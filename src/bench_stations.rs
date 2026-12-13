//! `--bench-stations [seconds]`: what the stations cost in memory, CPU and network,
//! against the real streams, as the bot runs them (one hub per station, 2 tokio workers).
//!
//! Phases, each `seconds` long: nothing listening; browsers (web listeners) on 1, 3 and
//! all stations; then guilds (subscribers, pulled every 20 ms as songbird does) on 1, 3
//! and all stations. Each phase reports the process's resident memory at its end, the
//! CPU it used (user + system, as a share of one core) and the bytes the browsers or
//! guilds received. Between the phases everybody leaves and the hubs close (grace).

use std::fmt::Write as _;
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_core::Stream;

use crate::hub::{self, Pull};
use crate::radios::Radios;
use crate::station;
use crate::upstream::{HttpMp3, OpusSettings};

pub fn run(secs: u64) -> ExitCode {
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    {
        Ok(r) => r,
        Err(e) => {
            eprintln!("runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    print!("{}", runtime.block_on(report(Duration::from_secs(secs))));
    ExitCode::SUCCESS
}

struct Sample {
    rss: u64,
    cpu: Duration,
    at: Instant,
}

fn sample() -> Sample {
    let (rss, cpu) = usage();
    Sample {
        rss,
        cpu,
        at: Instant::now(),
    }
}

async fn report(phase: Duration) -> String {
    let mut out = String::new();
    let client = match crate::player::http_client() {
        Ok(c) => c,
        Err(e) => return format!("client: {e}\n"),
    };
    let (radios, _events) = Radios::new(station::all(), 0, hub::IDLE_GRACE, |s| {
        Arc::new(HttpMp3::new(client.clone(), OpusSettings::default(), s)) as Arc<dyn hub::Source>
    });
    let radios = Arc::new(radios);
    let n = radios.len();
    let _ = writeln!(
        out,
        "stations: {n}, phase {} s, idle grace {} s",
        phase.as_secs(),
        hub::IDLE_GRACE.as_secs()
    );
    let _ = writeln!(
        out,
        "{:<26} {:>9} {:>8} {:>9} {:>11}",
        "phase", "RSS MiB", "CPU %", "active", "KiB/s out"
    );

    let mut line = |name: &str, start: &Sample, end: &Sample, active: usize, bytes: u64| {
        let wall = end.at.duration_since(start.at).as_secs_f64();
        let cpu = end.cpu.saturating_sub(start.cpu).as_secs_f64() / wall * 100.0;
        let _ = writeln!(
            out,
            "{name:<26} {:>9.1} {cpu:>8.2} {active:>9} {:>11.1}",
            end.rss as f64 / 1_048_576.0,
            bytes as f64 / 1024.0 / wall
        );
    };

    let start = sample();
    tokio::time::sleep(phase).await;
    line("idle", &start, &sample(), radios.active(), 0);

    for (kind, counts) in [("web", [1, 3, n]), ("guild", [1, 3, n])] {
        for count in counts {
            let bytes = Arc::new(AtomicU64::new(0));
            let mut tasks = Vec::new();
            for i in 0..count {
                let hub = radios.get(i).hub.clone();
                let bytes = bytes.clone();
                tasks.push(if kind == "web" {
                    let Some(listener) = hub.listen(usize::MAX) else {
                        continue;
                    };
                    tokio::spawn(async move {
                        let mut listener = std::pin::pin!(listener);
                        while let Some(Ok(b)) =
                            std::future::poll_fn(|cx| listener.as_mut().poll_next(cx)).await
                        {
                            bytes.fetch_add(b.len() as u64, Ordering::Relaxed);
                        }
                    })
                } else {
                    let mut sub = hub.subscribe();
                    tokio::spawn(async move {
                        let mut tick = tokio::time::interval(Duration::from_millis(20));
                        loop {
                            tick.tick().await;
                            match sub.pull() {
                                Pull::Audio(f) => {
                                    bytes.fetch_add(f.len() as u64, Ordering::Relaxed);
                                }
                                Pull::Silence => {}
                                Pull::Closed => break,
                            }
                        }
                    })
                });
            }
            // Connections and the decoders' start are part of the cost: measured from here.
            let start = sample();
            tokio::time::sleep(phase).await;
            let end = sample();
            let active = radios.active();
            line(
                &format!("{kind} on {count} station(s)"),
                &start,
                &end,
                active,
                bytes.load(Ordering::Relaxed),
            );
            for t in tasks {
                t.abort();
            }
            tokio::time::sleep(hub::IDLE_GRACE + Duration::from_secs(2)).await;
        }
    }
    let start = sample();
    tokio::time::sleep(Duration::from_secs(3)).await;
    line("idle again", &start, &sample(), radios.active(), 0);
    out
}

/// Resident memory in bytes and CPU time (user + system) of this process.
fn usage() -> (u64, Duration) {
    let cpu = crate::jitter::process_cpu().map_or(Duration::ZERO, |t| t.user + t.sys);
    (rss(), cpu)
}

#[cfg(target_os = "linux")]
fn rss() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find_map(|l| l.strip_prefix("VmRSS:"))
                .and_then(|v| v.trim().trim_end_matches("kB").trim().parse::<u64>().ok())
        })
        .unwrap_or(0)
        * 1024
}

#[cfg(windows)]
fn rss() -> u64 {
    use std::ffi::c_void;

    #[repr(C)]
    #[derive(Default)]
    struct Counters {
        cb: u32,
        page_fault_count: u32,
        peak_working_set: usize,
        working_set: usize,
        quota_peak_paged: usize,
        quota_paged: usize,
        quota_peak_non_paged: usize,
        quota_non_paged: usize,
        pagefile: usize,
        peak_pagefile: usize,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn K32GetProcessMemoryInfo(process: *mut c_void, counters: *mut Counters, cb: u32) -> i32;
    }
    let mut c = Counters {
        cb: std::mem::size_of::<Counters>() as u32,
        ..Counters::default()
    };
    // SAFETY: the current process's pseudo handle is always valid and `c` is a live,
    // correctly sized PROCESS_MEMORY_COUNTERS.
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    if ok != 0 {
        c.working_set as u64
    } else {
        0
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
fn rss() -> u64 {
    0
}

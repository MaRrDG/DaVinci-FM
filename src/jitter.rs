//! `davinci-fm --jitter-test [seconds]`: measures how late voice packets would leave
//! this host, with and without the UDP pacer (see README, "Jitter workaround").
//!
//! One thread plays songbird's mixer: it sleeps to a 20 ms deadline and "sends" right
//! after waking, catching up in a burst when it was held up. Its wake-up lateness is
//! (a). Each tick it also hands a packet to a real pacer, which sends it to a local
//! UDP socket; the pacer's send time minus the packet's due time is (b).
//!
//! `davinci-fm --bench-pacer [seconds]`: what the pacer itself costs (CPU time, sender
//! wake-ups) and how punctual it is with 1, 10 and 40 simulated streams.

use std::io::ErrorKind;
use std::net::UdpSocket;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use songbird::driver::pacer::{self, Pacer};

pub const DEFAULT_SECS: u64 = 30;
const MAX_SECS: u64 = 3600;
const TICK: Duration = pacer::SPACING;
/// Roughly the size of an encrypted 20 ms Opus voice packet.
const PACKET_LEN: usize = 200;

/// Parses the optional `[seconds]` argument.
pub fn parse_secs(arg: Option<&str>) -> Result<u64, String> {
    match arg {
        None => Ok(DEFAULT_SECS),
        Some(v) => v
            .parse::<u64>()
            .ok()
            .filter(|s| (1..=MAX_SECS).contains(s))
            .ok_or_else(|| format!("seconds must be a number from 1 to {MAX_SECS}, got {v:?}")),
    }
}

pub fn run(secs: u64) -> ExitCode {
    match measure(secs) {
        Ok(report) => {
            print!("{report}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("jitter test failed: {e}");
            ExitCode::FAILURE
        }
    }
}

/// What the local UDP receiver saw.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct Received {
    packets: u64,
    out_of_order: u64,
}

/// Counts packets (first four bytes: big-endian sequence number) until `stop` is set.
fn receive(socket: &UdpSocket, stop: &AtomicBool) -> Received {
    let mut seen = Received::default();
    let mut last: Option<u32> = None;
    let mut buf = [0u8; 2048];
    loop {
        match socket.recv(&mut buf) {
            Ok(n) if n >= 4 => {
                let seq = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]);
                seen.packets += 1;
                if last.is_some_and(|l| seq <= l) {
                    seen.out_of_order += 1;
                }
                last = Some(last.map_or(seq, |l| l.max(seq)));
            }
            Ok(_) => {}
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                if stop.load(Ordering::Relaxed) {
                    return seen;
                }
            }
            // Transient on Windows (ICMP-driven resets); keep listening.
            Err(_) => {
                if stop.load(Ordering::Relaxed) {
                    return seen;
                }
            }
        }
    }
}

fn local_pair() -> std::io::Result<(UdpSocket, UdpSocket)> {
    let rx = UdpSocket::bind("127.0.0.1:0")?;
    rx.set_read_timeout(Some(Duration::from_millis(100)))?;
    let tx = UdpSocket::bind("127.0.0.1:0")?;
    tx.connect(rx.local_addr()?)?;
    Ok((rx, tx))
}

fn packet(seq: u32) -> [u8; PACKET_LEN] {
    let mut p = [0u8; PACKET_LEN];
    p[..4].copy_from_slice(&seq.to_be_bytes());
    p
}

fn measure(secs: u64) -> std::io::Result<String> {
    let config = pacer::config().clone();
    let cores = thread::available_parallelism().map_or(1, usize::from);
    let ticks = secs * 1000 / TICK.as_millis() as u64;

    println!(
        "DaVinci FM jitter test: {secs} s, {ticks} packets at a {} ms cadence, please wait...",
        TICK.as_millis()
    );

    let (rx, tx) = local_pair()?;
    let stop = Arc::new(AtomicBool::new(false));
    let receiver = {
        let stop = stop.clone();
        thread::Builder::new()
            .name("jitter-rx".into())
            .spawn(move || receive(&rx, &stop))?
    };

    let pacer = Pacer::start(config.clone())?;
    let stream = pacer.stream(&tx)?;
    pacer.record_lateness(true);

    // The same loop as songbird's mixer thread (`march_deadline`, then send).
    let mut single = Vec::with_capacity(ticks as usize);
    let mut deadline = Instant::now();
    for seq in 0..ticks {
        thread::sleep(deadline.saturating_duration_since(Instant::now()));
        single.push(Instant::now().saturating_duration_since(deadline));
        deadline += TICK;
        stream.send(&packet(seq as u32));
    }

    // Let the pacer flush what is still queued.
    let flush_until = Instant::now() + config.delay + pacer::BACKLOG_SLACK + TICK * 10;
    while pacer.queued() > 0 && Instant::now() < flush_until {
        thread::sleep(TICK);
    }
    thread::sleep(Duration::from_millis(200));
    stop.store(true, Ordering::Relaxed);
    let received = receiver.join().unwrap_or_default();
    let hedged = pacer.take_lateness();
    let stats = pacer.stats();

    let mut out = String::new();
    out.push_str(&format!(
        "\nhost: {cores} cores available to this process\n\
         pacer: {} in the bot (DFM_PACER), delay {} ms, {} sender threads, pinned to CPUs: {}\n\n\
         Lateness = the moment a packet was actually sent minus the moment it was due.\n\
         0 is perfect; over 20 ms a whole packet slot is missed, over 60 ms is an audible stutter.\n\n",
        if config.enabled { "ON" } else { "OFF" },
        config.delay.as_millis(),
        config.threads,
        config.cpu_list(),
    ));
    out.push_str(&format!(
        "{:<34}{:>9}{:>10}{:>10}{:>10}{:>9}{:>9}{:>9}\n",
        "", "packets", "p50", "p99", "p99.9", "max", ">20 ms", ">60 ms"
    ));
    out.push_str(&row(
        "(a) one thread (stock songbird)",
        &Summary::of(&single),
    ));
    out.push_str(&row("(b) hedged pacer (this build)", &Summary::of(&hedged)));
    let underruns = stats.anchors.saturating_sub(1);
    out.push_str(&format!(
        "\npacer: {} queued, {} sent, {} received on the local socket ({} out of order), \
         {} underruns, {} overflows ({} dropped), {} send errors\n\n",
        stats.enqueued,
        stats.sent,
        received.packets,
        received.out_of_order,
        underruns,
        stats.overflows,
        stats.dropped,
        stats.send_errors,
    ));
    out.push_str(
        "How to read this:\n\
         - (a) is what listeners get without the pacer: every late packet is a gap, then a burst.\n\
         - (b) is what they get with it. The workaround helps when (b) has far fewer packets\n\
        \x20  over 20/60 ms and a much lower max than (a).\n\
         - An underrun means the producing thread itself was held up for longer than the delay,\n\
        \x20  so the queue ran dry (audible gap): raise DFM_PACER_DELAY_MS if you see any.\n\
         - If (b) is still late, all sender threads were frozen at once: try DFM_PACER_THREADS.\n",
    );
    Ok(out)
}

// ---------------------------------------------------------------------------------
// `--bench-pacer`
// ---------------------------------------------------------------------------------

pub const BENCH_DEFAULT_SECS: u64 = 10;
/// Simulated concurrent guilds per run.
const BENCH_STREAMS: [usize; 3] = [1, 10, 40];

/// Parses the optional `[seconds]` argument of `--bench-pacer`.
pub fn parse_bench_secs(arg: Option<&str>) -> Result<u64, String> {
    match arg {
        None => Ok(BENCH_DEFAULT_SECS),
        some => parse_secs(some),
    }
}

pub fn run_bench(secs: u64) -> ExitCode {
    match bench(secs) {
        Ok(report) => {
            print!("{report}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("pacer bench failed: {e}");
            ExitCode::FAILURE
        }
    }
}

/// CPU time used so far, split the way the OS reports it.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct CpuTimes {
    pub(crate) user: Duration,
    pub(crate) sys: Duration,
}

impl CpuTimes {
    fn since(self, earlier: Self) -> Self {
        Self {
            user: self.user.saturating_sub(earlier.user),
            sys: self.sys.saturating_sub(earlier.sys),
        }
    }
}

/// Parses `utime`/`stime` (fields 14 and 15, in 10 ms clock ticks) and the thread name
/// out of a Linux `/proc/.../stat` line.
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
fn parse_proc_stat(line: &str) -> Option<(&str, CpuTimes)> {
    // The name is in parentheses and may itself contain spaces or parentheses.
    let (open, close) = (line.find('(')?, line.rfind(')')?);
    let name = line.get(open + 1..close)?;
    let mut fields = line.get(close + 1..)?.split_ascii_whitespace();
    // `fields` starts at field 3 (state).
    let user: u64 = fields.nth(11)?.parse().ok()?;
    let sys: u64 = fields.next()?.parse().ok()?;
    // USER_HZ is 100 on every Linux ABI.
    let ticks = |n: u64| Duration::from_millis(n * 10);
    Some((
        name,
        CpuTimes {
            user: ticks(user),
            sys: ticks(sys),
        },
    ))
}

/// CPU time of the whole process.
#[cfg(target_os = "linux")]
pub(crate) fn process_cpu() -> Option<CpuTimes> {
    let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
    parse_proc_stat(&stat).map(|(_, times)| times)
}

/// CPU time of the pacer's sender threads only (`dfm-pacer-*`), where the OS tells.
#[cfg(target_os = "linux")]
fn pacer_threads_cpu() -> Option<CpuTimes> {
    let mut total = CpuTimes::default();
    for task in std::fs::read_dir("/proc/self/task").ok()?.flatten() {
        let Ok(stat) = std::fs::read_to_string(task.path().join("stat")) else {
            continue; // the thread just exited
        };
        if let Some((name, times)) = parse_proc_stat(&stat) {
            if name.starts_with("dfm-pacer") {
                total.user += times.user;
                total.sys += times.sys;
            }
        }
    }
    Some(total)
}

/// CPU time of the whole process.
#[cfg(windows)]
pub(crate) fn process_cpu() -> Option<CpuTimes> {
    use std::ffi::c_void;

    #[repr(C)]
    #[derive(Default)]
    struct FileTime {
        low: u32,
        high: u32,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn GetProcessTimes(
            process: *mut c_void,
            creation: *mut FileTime,
            exit: *mut FileTime,
            kernel: *mut FileTime,
            user: *mut FileTime,
        ) -> i32;
    }

    let (mut creation, mut exit) = (FileTime::default(), FileTime::default());
    let (mut kernel, mut user) = (FileTime::default(), FileTime::default());
    // SAFETY: the pseudo handle of the current process is always valid and the four
    // out-pointers point at live, writable FILETIME-layout structs.
    let ok = unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut creation,
            &mut exit,
            &mut kernel,
            &mut user,
        )
    };
    // A FILETIME counts 100 ns units.
    let time =
        |t: &FileTime| Duration::from_nanos(((u64::from(t.high) << 32) | u64::from(t.low)) * 100);
    (ok != 0).then(|| CpuTimes {
        user: time(&user),
        sys: time(&kernel),
    })
}

#[cfg(not(any(target_os = "linux", windows)))]
pub(crate) fn process_cpu() -> Option<CpuTimes> {
    None
}

#[cfg(not(target_os = "linux"))]
fn pacer_threads_cpu() -> Option<CpuTimes> {
    None
}

fn sleep_until(t: Instant) {
    thread::sleep(t.saturating_duration_since(Instant::now()));
}

/// First four bytes: sequence number; next four: stream index (both big-endian).
fn bench_packet(stream: u32, seq: u32) -> [u8; PACKET_LEN] {
    let mut p = packet(seq);
    p[4..8].copy_from_slice(&stream.to_be_bytes());
    p
}

/// Drains `socket` every few milliseconds until `stop` is set, checking the order of
/// each stream's packets separately. Polling keeps the receiver's own wake-ups (which
/// are part of the measured process) the same whatever the pacer does.
fn bench_receive(socket: &UdpSocket, streams: usize, stop: &AtomicBool) -> Received {
    let mut seen = Received::default();
    let mut last: Vec<Option<u32>> = vec![None; streams];
    let mut buf = [0u8; 2048];
    loop {
        let stopping = stop.load(Ordering::Relaxed);
        while let Ok(n) = socket.recv(&mut buf) {
            if n < 8 {
                continue;
            }
            let seq = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]);
            let stream = u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]) as usize;
            let Some(last) = last.get_mut(stream) else {
                continue;
            };
            seen.packets += 1;
            if last.is_some_and(|l| seq <= l) {
                seen.out_of_order += 1;
            }
            *last = Some(last.map_or(seq, |l| l.max(seq)));
        }
        if stopping {
            return seen;
        }
        thread::sleep(Duration::from_millis(5));
    }
}

/// One line of the bench table.
#[derive(Clone, Debug, Default)]
struct BenchRow {
    streams: usize,
    elapsed: Duration,
    cpu: Option<CpuTimes>,
    pacer_cpu: Option<CpuTimes>,
    wakeups: u64,
    sent: u64,
    received: Received,
    lateness: Summary,
    /// Packets sent by each sender thread over the whole run, primary first.
    sent_by: Vec<u64>,
}

/// Runs `streams` simulated voice connections through a fresh pacer for `secs` seconds.
///
/// One producer thread plays every mixer: once per 20 ms it hands each stream its next
/// packet. The streams were started a fraction of a tick apart, the way independent
/// voice connections are, so their packets fall due at different moments of the tick
/// unless the pacer itself aligns them.
fn bench_one(streams: usize, secs: u64, config: &pacer::Config) -> std::io::Result<BenchRow> {
    let rx = UdpSocket::bind("127.0.0.1:0")?;
    rx.set_nonblocking(true)?;
    let addr = rx.local_addr()?;
    let stop = Arc::new(AtomicBool::new(false));
    let receiver = {
        let stop = stop.clone();
        thread::Builder::new()
            .name("bench-rx".into())
            .spawn(move || bench_receive(&rx, streams, &stop))?
    };

    let pacer = Pacer::start(config.clone())?;
    let mut lanes = Vec::with_capacity(streams);
    for _ in 0..streams {
        let tx = UdpSocket::bind("127.0.0.1:0")?;
        tx.connect(addr)?;
        lanes.push(pacer.stream(&tx)?);
    }

    // Start (anchor) the streams spread over one tick.
    let start = Instant::now();
    for (i, lane) in lanes.iter().enumerate() {
        sleep_until(start + TICK * i as u32 / streams as u32);
        lane.send(&bench_packet(i as u32, 0));
    }

    // Measure only once the pacer is past its start-up delay and sending steadily.
    let warmup = (config.delay.as_millis() / TICK.as_millis()) as u32 + 10;
    let measured = (secs * 1000 / TICK.as_millis() as u64) as u32;
    let produce = |seq: u32| {
        sleep_until(start + TICK * seq);
        for (i, lane) in lanes.iter().enumerate() {
            lane.send(&bench_packet(i as u32, seq));
        }
    };
    (1..warmup).for_each(produce);
    pacer.record_lateness(true);
    let (t0, cpu0, pacer_cpu0, stats0) = (
        Instant::now(),
        process_cpu(),
        pacer_threads_cpu(),
        pacer.stats(),
    );
    (warmup..warmup + measured).for_each(produce);
    let elapsed = t0.elapsed();
    let cpu = process_cpu().zip(cpu0).map(|(now, then)| now.since(then));
    let pacer_cpu = pacer_threads_cpu()
        .zip(pacer_cpu0)
        .map(|(now, then)| now.since(then));
    let stats = pacer.stats();
    pacer.record_lateness(false);
    let lateness = Summary::of(&pacer.take_lateness());

    // Let the pacer flush what is still queued, then stop the receiver.
    let flush_until = Instant::now() + config.delay + pacer::BACKLOG_SLACK + TICK * 10;
    while pacer.queued() > 0 && Instant::now() < flush_until {
        thread::sleep(TICK);
    }
    thread::sleep(Duration::from_millis(100));
    stop.store(true, Ordering::Relaxed);
    let received = receiver.join().unwrap_or_default();

    Ok(BenchRow {
        streams,
        elapsed,
        cpu,
        pacer_cpu,
        wakeups: stats.wakeups - stats0.wakeups,
        sent: stats.sent - stats0.sent,
        received,
        lateness,
        sent_by: pacer.sent_by_thread(),
    })
}

fn bench(secs: u64) -> std::io::Result<String> {
    let config = pacer::config().clone();
    let cores = thread::available_parallelism().map_or(1, usize::from);
    println!(
        "DaVinci FM pacer bench: {} runs of {secs} s ({} streams), please wait...",
        BENCH_STREAMS.len(),
        BENCH_STREAMS.map(|n| n.to_string()).join(", "),
    );

    let mut out = format!(
        "\nhost: {cores} cores available to this process\n\
         pacer: delay {} ms, {} sender threads, pinned to CPUs: {}\n\n\
         {:>7}{:>10}{:>10}{:>11}{:>11}{:>10}{:>8}{:>10}{:>10}{:>10}\n",
        config.delay.as_millis(),
        config.threads,
        config.cpu_list(),
        "streams",
        "user ms/s",
        "sys ms/s",
        "pacer ms/s",
        "wakeups/s",
        "sent",
        "ooo",
        "late p50",
        "p99",
        "max",
    );
    let mut shares = String::new();
    for streams in BENCH_STREAMS {
        let row = bench_one(streams, secs, &config)?;
        out.push_str(&bench_row(&row));
        shares.push_str(&format!("{streams:>7}  {:?}\n", row.sent_by));
    }
    out.push_str(&format!(
        "\npackets sent by each sender thread (the primary first, then its backups):\n{shares}"
    ));
    out.push_str(
        "\nuser/sys ms/s: CPU time of this whole process per second of wall time (10 ms/s = 1 % of\n\
         one core). It includes the simulated mixers and the local receiver, which wake 50 and\n\
         200 times a second whatever the stream count.\n\
         pacer ms/s: CPU time of the dfm-pacer-* threads alone (Linux only).\n\
         wakeups/s: times a sender thread returned from a sleep. sent: packets sent while measuring.\n\
         ooo: packets the receiver got out of order within their stream (whole run).\n\
         late: the moment a packet was sent minus the moment it was due.\n",
    );
    Ok(out)
}

fn bench_row(r: &BenchRow) -> String {
    let secs = r.elapsed.as_secs_f64().max(f64::EPSILON);
    let per_sec = |d: Duration| format!("{:.2}", d.as_secs_f64() * 1000.0 / secs);
    let na = || "n/a".to_owned();
    format!(
        "{:>7}{:>10}{:>10}{:>11}{:>11.0}{:>10}{:>8}{:>10}{:>10}{:>10}\n",
        r.streams,
        r.cpu.map_or_else(na, |c| per_sec(c.user)),
        r.cpu.map_or_else(na, |c| per_sec(c.sys)),
        r.pacer_cpu.map_or_else(na, |c| per_sec(c.user + c.sys)),
        r.wakeups as f64 / secs,
        r.sent,
        r.received.out_of_order,
        ms(r.lateness.p50),
        ms(r.lateness.p99),
        ms(r.lateness.max),
    )
}

fn row(label: &str, s: &Summary) -> String {
    format!(
        "{:<34}{:>9}{:>10}{:>10}{:>10}{:>9}{:>9}{:>9}\n",
        label,
        s.count,
        ms(s.p50),
        ms(s.p99),
        ms(s.p999),
        ms(s.max),
        s.over_20ms,
        s.over_60ms
    )
}

fn ms(d: Duration) -> String {
    format!("{:.2} ms", d.as_secs_f64() * 1000.0)
}

/// Distribution of a set of lateness samples.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct Summary {
    count: usize,
    p50: Duration,
    p99: Duration,
    p999: Duration,
    max: Duration,
    over_20ms: usize,
    over_60ms: usize,
}

impl Summary {
    fn of(samples: &[Duration]) -> Self {
        let mut sorted = samples.to_vec();
        sorted.sort_unstable();
        let over = |limit_ms: u64| {
            let limit = Duration::from_millis(limit_ms);
            sorted.iter().filter(|d| **d > limit).count()
        };
        Self {
            count: sorted.len(),
            p50: percentile(&sorted, 0.50),
            p99: percentile(&sorted, 0.99),
            p999: percentile(&sorted, 0.999),
            max: sorted.last().copied().unwrap_or_default(),
            over_20ms: over(20),
            over_60ms: over(60),
        }
    }
}

/// Nearest-rank percentile of an ascending slice (zero when empty).
fn percentile(sorted: &[Duration], p: f64) -> Duration {
    if sorted.is_empty() {
        return Duration::ZERO;
    }
    let rank = (p * sorted.len() as f64).ceil() as usize;
    sorted[rank.clamp(1, sorted.len()) - 1]
}

#[cfg(test)]
mod tests {
    use super::*;
    use songbird::driver::pacer::{Config, Schedule, SlotKind, BACKLOG_SLACK, SPACING};

    const DELAY: Duration = Duration::from_millis(300);

    fn at(t0: Instant, ms: u64) -> Instant {
        t0 + Duration::from_millis(ms)
    }

    #[test]
    fn schedule_steady_flow_keeps_the_cadence() {
        let t0 = Instant::now();
        let mut s = Schedule::new();
        for k in 0..500u64 {
            let slot = s.next(at(t0, 20 * k), DELAY);
            assert_eq!(slot.due, at(t0, 300 + 20 * k), "packet {k}");
            let want = if k == 0 {
                SlotKind::Anchored
            } else {
                SlotKind::Paced
            };
            assert_eq!(slot.kind, want, "packet {k}");
        }
    }

    #[test]
    fn schedule_spreads_a_burst_after_a_stall() {
        let t0 = Instant::now();
        let mut s = Schedule::new();
        // Two packets on time, then the producer is frozen for 160 ms and catches up
        // with eight packets in the same instant, then is on time again.
        let produced = [0, 20, 180, 180, 180, 180, 180, 180, 180, 180, 200, 220];
        for (k, now_ms) in produced.into_iter().enumerate() {
            let slot = s.next(at(t0, now_ms), DELAY);
            assert_eq!(slot.due, at(t0, 300 + 20 * k as u64), "packet {k}");
            assert_eq!(slot.kind == SlotKind::Anchored, k == 0, "packet {k}");
        }
    }

    #[test]
    fn schedule_restarts_after_the_queue_ran_dry() {
        let t0 = Instant::now();
        let mut s = Schedule::new();
        assert_eq!(s.next(t0, DELAY).due, at(t0, 300));

        // Exactly at the next slot: still on the old grid.
        let slot = s.next(at(t0, 320), DELAY);
        assert_eq!((slot.due, slot.kind), (at(t0, 320), SlotKind::Paced));

        // The next slot (t0 + 340) has already passed: start over, a full delay out.
        let slot = s.next(at(t0, 341), DELAY);
        assert_eq!((slot.due, slot.kind), (at(t0, 641), SlotKind::Anchored));
        let slot = s.next(at(t0, 361), DELAY);
        assert_eq!((slot.due, slot.kind), (at(t0, 661), SlotKind::Paced));

        // A long pause (track ended, new one started later).
        let slot = s.next(at(t0, 60_000), DELAY);
        assert_eq!((slot.due, slot.kind), (at(t0, 60_300), SlotKind::Anchored));
    }

    #[test]
    fn schedule_caps_the_backlog() {
        let t0 = Instant::now();
        let mut s = Schedule::new();
        // Everything produced in the same instant: dues may run up to delay + slack.
        let within_cap = 1 + (BACKLOG_SLACK.as_millis() / SPACING.as_millis()) as u64;
        for k in 0..within_cap {
            let slot = s.next(t0, DELAY);
            assert_eq!(slot.due, at(t0, 300 + 20 * k), "packet {k}");
            assert_ne!(slot.kind, SlotKind::Overflow, "packet {k}");
        }
        // The last of them sits exactly on the cap.
        assert_eq!(
            at(t0, 300 + 20 * (within_cap - 1)) - t0,
            DELAY + BACKLOG_SLACK
        );

        // One more would be due beyond the cap: re-anchored to now + delay.
        let slot = s.next(t0, DELAY);
        assert_eq!((slot.due, slot.kind), (at(t0, 300), SlotKind::Overflow));
        // ...and the grid continues from there.
        let slot = s.next(t0, DELAY);
        assert_eq!((slot.due, slot.kind), (at(t0, 320), SlotKind::Paced));
    }

    fn pacer_config(pairs: &[(&str, &str)], cores: usize, allowed: &[usize]) -> Config {
        Config::from_lookup_with(
            |k| {
                pairs
                    .iter()
                    .find(|(key, _)| *key == k)
                    .map(|(_, v)| (*v).to_owned())
            },
            cores,
            allowed,
        )
    }

    #[test]
    fn pacer_config_defaults_and_overrides() {
        let all: Vec<usize> = (0..8).collect();
        let c = pacer_config(&[], 8, &all);
        assert!(c.enabled);
        assert_eq!(c.delay, Duration::from_millis(300));
        assert_eq!(c.threads, 4);
        assert_eq!(c.cpus, [Some(0), Some(2), Some(4), Some(6)]);
        assert_eq!(c.cpu_list(), "0,2,4,6");

        // Fewer cores than the default pool; only some CPUs allowed.
        let c = pacer_config(&[], 2, &[3, 5]);
        assert_eq!(c.cpus, [Some(3), Some(5)]);

        // No pinning support (non-Linux).
        let c = pacer_config(&[], 16, &[]);
        assert_eq!(c.cpus, [None; 4]);
        assert_eq!(c.cpu_list(), "none");

        let c = pacer_config(
            &[
                ("DFM_PACER", "0"),
                ("DFM_PACER_DELAY_MS", "500"),
                ("DFM_PACER_THREADS", "3"),
            ],
            8,
            &[0, 1],
        );
        assert!(!c.enabled);
        assert_eq!(c.delay, Duration::from_millis(500));
        // More threads than CPUs: CPUs are reused.
        assert_eq!(c.cpus, [Some(0), Some(1), Some(0)]);

        // Garbage falls back to the defaults, out-of-range values are clamped.
        let c = pacer_config(
            &[("DFM_PACER_DELAY_MS", "x"), ("DFM_PACER_THREADS", "-2")],
            8,
            &all,
        );
        assert_eq!((c.delay, c.threads), (Duration::from_millis(300), 4));
        let c = pacer_config(
            &[("DFM_PACER_DELAY_MS", "1"), ("DFM_PACER_THREADS", "999")],
            8,
            &all,
        );
        assert_eq!((c.delay, c.threads), (Duration::from_millis(20), 16));
        assert!(pacer_config(&[("DFM_PACER", "1")], 8, &all).enabled);
    }

    fn test_pacer(delay_ms: u64, threads: usize) -> Pacer {
        Pacer::start(Config {
            enabled: true,
            delay: Duration::from_millis(delay_ms),
            threads,
            cpus: vec![None; threads],
        })
        .unwrap()
    }

    /// Receives packets until `count` arrived or `timeout` passed.
    fn collect(rx: &UdpSocket, count: usize, timeout: Duration) -> Vec<(u32, Instant)> {
        let end = Instant::now() + timeout;
        let mut got = Vec::new();
        let mut buf = [0u8; 2048];
        while got.len() < count && Instant::now() < end {
            if let Ok(n) = rx.recv(&mut buf) {
                assert_eq!(n, PACKET_LEN);
                let seq = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]);
                got.push((seq, Instant::now()));
            }
        }
        got
    }

    #[test]
    fn pacer_turns_a_burst_into_an_even_ordered_stream() {
        let (rx, tx) = local_pair().unwrap();
        let pacer = test_pacer(60, 3);
        let stream = pacer.stream(&tx).unwrap();
        pacer.record_lateness(true);

        let start = Instant::now();
        let dues: Vec<Instant> = (0..20u32).map(|seq| stream.send(&packet(seq))).collect();
        // The stream and the caller's socket may go away; queued packets still flush.
        drop(stream);
        drop(tx);

        for pair in dues.windows(2) {
            assert_eq!(pair[1] - pair[0], SPACING);
        }
        assert!(dues[0] >= start + Duration::from_millis(60));

        let got = collect(&rx, 20, Duration::from_secs(10));
        let seqs: Vec<u32> = got.iter().map(|(seq, _)| *seq).collect();
        assert_eq!(seqs, (0..20).collect::<Vec<u32>>());
        // Never early: packet k cannot arrive before its due time.
        for ((_, arrived), due) in got.iter().zip(&dues) {
            assert!(arrived >= due);
        }

        let stats = pacer.stats();
        assert_eq!((stats.enqueued, stats.sent), (20, 20));
        assert_eq!((stats.anchors, stats.overflows, stats.dropped), (1, 0, 0));
        assert_eq!(pacer.take_lateness().len(), 20);
        assert_eq!(pacer.queued(), 0);
    }

    #[test]
    fn pacer_backlog_is_bounded_and_stays_in_order() {
        let (rx, tx) = local_pair().unwrap();
        let pacer = test_pacer(20, 2);
        let stream = pacer.stream(&tx).unwrap();
        // Largest number of packets one stream can have queued.
        let cap = 2 + (BACKLOG_SLACK.as_millis() / SPACING.as_millis()) as usize;

        // Far more than fits under the cap, all at once.
        for seq in 0..500u32 {
            stream.send(&packet(seq));
            assert!(pacer.queued() <= cap, "queue grew past the cap");
        }
        let stats = pacer.stats();
        assert!(stats.overflows >= 1);
        assert!(stats.dropped >= 400, "dropped {}", stats.dropped);

        // Whatever was not discarded arrives in strictly increasing order, ending
        // with the newest packet.
        let expected = (500 - stats.dropped) as usize;
        let got = collect(&rx, expected, Duration::from_secs(10));
        assert_eq!(got.len(), expected);
        assert!(got.windows(2).all(|w| w[0].0 < w[1].0));
        assert_eq!(got.last().unwrap().0, 499);
    }

    fn on_grid(t0: Instant, due: Instant) -> bool {
        (due - t0).as_nanos() % SPACING.as_nanos() == 0
    }

    #[test]
    fn grid_schedule_keeps_order_and_spacing() {
        let t0 = Instant::now();
        let mut s = Schedule::on_grid(t0);
        // The stream starts 7 ms into a grid period: its first packet is moved to the
        // next tick after now + delay (307 -> 320), the rest follow 20 ms apart.
        for k in 0..500u64 {
            let slot = s.next(at(t0, 7 + 20 * k), DELAY);
            assert_eq!(slot.due, at(t0, 320 + 20 * k), "packet {k}");
            assert!(on_grid(t0, slot.due), "packet {k}");
            assert_eq!(slot.kind == SlotKind::Anchored, k == 0, "packet {k}");
        }

        // Already on a tick: not moved. Never earlier than now + delay, never a whole
        // period later.
        assert_eq!(
            Schedule::on_grid(t0).next(at(t0, 40), DELAY).due,
            at(t0, 340)
        );
        for start_us in [1u64, 999, 19_999, 20_001, 123_456] {
            let now = t0 + Duration::from_micros(start_us);
            let due = Schedule::on_grid(t0).next(now, DELAY).due;
            assert!(on_grid(t0, due));
            assert!(due >= now + DELAY && due < now + DELAY + SPACING);
        }
    }

    #[test]
    fn grid_schedule_spreads_a_burst_and_reanchors_on_the_grid() {
        let t0 = Instant::now();
        let mut s = Schedule::on_grid(t0);
        // As in `schedule_spreads_a_burst_after_a_stall`, 3 ms off the grid.
        let produced = [3, 23, 183, 183, 183, 183, 183, 183, 183, 183, 203, 223];
        for (k, now_ms) in produced.into_iter().enumerate() {
            let slot = s.next(at(t0, now_ms), DELAY);
            assert_eq!(slot.due, at(t0, 320 + 20 * k as u64), "packet {k}");
            assert_eq!(slot.kind == SlotKind::Anchored, k == 0, "packet {k}");
        }

        // The queue ran dry (last due: 540): anchored again, on the grid.
        let slot = s.next(at(t0, 1003), DELAY);
        assert_eq!((slot.due, slot.kind), (at(t0, 1320), SlotKind::Anchored));

        // Backlog cap: a burst far beyond delay + slack is re-anchored on the grid.
        let mut kinds = Vec::new();
        for _ in 0..60 {
            let slot = s.next(at(t0, 1003), DELAY);
            assert!(on_grid(t0, slot.due));
            kinds.push(slot.kind);
        }
        assert_eq!(
            kinds.iter().filter(|k| **k == SlotKind::Overflow).count(),
            1
        );
        let slot = s.next(at(t0, 1003), DELAY);
        assert_eq!(slot.kind, SlotKind::Paced);
    }

    #[test]
    fn pacer_stagger_fits_into_one_tick() {
        for threads in 1..=16 {
            let c = pacer_config(&[("DFM_PACER_THREADS", &threads.to_string())], 16, &[]);
            assert!(c.stagger() <= pacer::STAGGER);
            assert!(c.stagger() * threads as u32 <= SPACING, "{threads} threads");
        }
        assert_eq!(pacer_config(&[], 8, &[]).stagger(), pacer::STAGGER);
    }

    /// Splits what `rx` got into one sequence list per stream.
    fn collect_lanes(
        rx: &UdpSocket,
        lanes: usize,
        count: usize,
        timeout: Duration,
    ) -> Vec<Vec<u32>> {
        let end = Instant::now() + timeout;
        let mut got = vec![Vec::new(); lanes];
        let mut total = 0;
        let mut buf = [0u8; 2048];
        while total < count && Instant::now() < end {
            if let Ok(n) = rx.recv(&mut buf) {
                assert_eq!(n, PACKET_LEN);
                let seq = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]);
                let lane = u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]) as usize;
                got[lane].push(seq);
                total += 1;
            }
        }
        got
    }

    #[test]
    fn pacer_wakes_once_per_tick_whatever_the_stream_count() {
        const LANES: usize = 20;
        const TICKS: u32 = 40;
        const THREADS: usize = 3;

        let (rx, tx) = local_pair().unwrap();
        // Received while the test runs: the socket buffer would not hold it all.
        let count = LANES * (TICKS as usize + 1);
        let receiver =
            thread::spawn(move || collect_lanes(&rx, LANES, count, Duration::from_secs(20)));
        let pacer = test_pacer(200, THREADS);
        let lanes: Vec<_> = (0..LANES).map(|_| pacer.stream(&tx).unwrap()).collect();

        // Start the streams spread over one tick, as unrelated voice connections are.
        let start = Instant::now();
        let mut dues = Vec::new();
        for (i, lane) in lanes.iter().enumerate() {
            sleep_until(start + TICK * i as u32 / LANES as u32);
            dues.push(lane.send(&bench_packet(i as u32, 0)));
        }
        // Whatever their phase, all of them were put on the one shared grid.
        for due in &dues {
            let apart = due.max(&dues[0]).duration_since(*due.min(&dues[0]));
            assert_eq!(apart.as_nanos() % SPACING.as_nanos(), 0);
        }

        let before = pacer.stats().wakeups;
        let t0 = Instant::now();
        for seq in 1..=TICKS {
            sleep_until(start + TICK * seq);
            for (i, lane) in lanes.iter().enumerate() {
                lane.send(&bench_packet(i as u32, seq));
            }
        }
        let wakeups = pacer.stats().wakeups - before;
        let ticks = (t0.elapsed().as_nanos() / TICK.as_nanos()) as u64;

        // One wake-up per thread and tick, not one per packet: per-packet wake-ups
        // would be up to LANES times as many.
        assert!(
            wakeups <= THREADS as u64 * (ticks + 3),
            "{wakeups} wake-ups in {ticks} ticks"
        );
        assert!(wakeups >= THREADS as u64 * ticks / 2, "{wakeups} wake-ups");

        // Every stream arrives complete and in order.
        let got = receiver.join().unwrap();
        for (i, seqs) in got.iter().enumerate() {
            assert_eq!(*seqs, (0..=TICKS).collect::<Vec<u32>>(), "stream {i}");
        }
        let stats = pacer.stats();
        assert_eq!(stats.sent, count as u64);
        assert_eq!(pacer.sent_by_thread().iter().sum::<u64>(), stats.sent);
        assert_eq!((stats.anchors, stats.dropped), (LANES as u64, 0));
    }

    #[test]
    fn pacer_backups_send_when_the_primary_is_stalled() {
        let (rx, tx) = local_pair().unwrap();
        let pacer = test_pacer(40, 3);
        let stream = pacer.stream(&tx).unwrap();
        pacer.record_lateness(true);

        // Thread 0, which wakes at the tick itself, plays dead (a frozen vCPU).
        let stall = Duration::from_secs(2);
        pacer.stall_thread(0, stall);
        thread::sleep(Duration::from_millis(100));
        let stalled_at = Instant::now();

        // Ten packets, due over the next 240 ms or so: well within the stall.
        for seq in 0..10u32 {
            stream.send(&packet(seq));
        }
        let got = collect(&rx, 10, Duration::from_secs(10));
        let done = stalled_at.elapsed();
        let seqs: Vec<u32> = got.iter().map(|(seq, _)| *seq).collect();
        assert_eq!(seqs, (0..10).collect::<Vec<u32>>());
        assert!(
            done < stall - Duration::from_millis(100),
            "took {done:?}: the backups did not cover for the stalled primary"
        );

        // The backups sent everything, and (typically) within their stagger rather
        // than a tick later.
        let by_thread = pacer.sent_by_thread();
        assert_eq!(by_thread[0], 0, "{by_thread:?}");
        assert_eq!(by_thread.iter().sum::<u64>(), 10);
        let late = Summary::of(&pacer.take_lateness());
        assert_eq!(late.count, 10);
        assert!(late.p50 < SPACING, "median lateness {:?}", late.p50);
    }

    #[test]
    fn pacer_sends_each_packet_once_when_all_threads_catch_up() {
        const LANES: usize = 16;
        const PACKETS: u32 = 12;
        const THREADS: usize = 4;

        let (rx, tx) = local_pair().unwrap();
        let count = LANES * PACKETS as usize;
        // Waits for one packet too many, to notice duplicates.
        let receiver =
            thread::spawn(move || collect_lanes(&rx, LANES, count + 1, Duration::from_secs(3)));
        let pacer = test_pacer(20, THREADS);
        let lanes: Vec<_> = (0..LANES).map(|_| pacer.stream(&tx).unwrap()).collect();

        // Every sender thread is held up while the packets fall due, then all of them
        // come back within a few milliseconds and race for the same packets.
        for t in 0..THREADS {
            pacer.stall_thread(t, Duration::from_millis(500));
        }
        thread::sleep(Duration::from_millis(100));
        for seq in 0..PACKETS {
            for (i, lane) in lanes.iter().enumerate() {
                lane.send(&bench_packet(i as u32, seq));
            }
        }
        assert_eq!(pacer.stats().sent, 0);

        let got = receiver.join().unwrap();
        for (i, seqs) in got.iter().enumerate() {
            assert_eq!(*seqs, (0..PACKETS).collect::<Vec<u32>>(), "stream {i}");
        }
        let stats = pacer.stats();
        assert_eq!((stats.sent, stats.dropped), (count as u64, 0));
        assert_eq!(pacer.queued(), 0);
    }

    #[test]
    fn pacer_restarts_after_idling() {
        // With nothing queued for a while the sender threads park; a new packet must
        // wake them in time.
        let (rx, tx) = local_pair().unwrap();
        let pacer = test_pacer(40, 2);
        let stream = pacer.stream(&tx).unwrap();
        stream.send(&packet(0));
        assert_eq!(collect(&rx, 1, Duration::from_secs(10)).len(), 1);

        thread::sleep(Duration::from_millis(1600));
        let idle = pacer.stats().wakeups;
        thread::sleep(Duration::from_millis(500));
        assert!(
            pacer.stats().wakeups - idle <= 4,
            "sender threads tick while idle"
        );

        pacer.record_lateness(true);
        let due = stream.send(&packet(1));
        let got = collect(&rx, 1, Duration::from_secs(10));
        assert_eq!(got.len(), 1);
        assert!(got[0].1 >= due);
        // The lateness is logged just after the send.
        thread::sleep(Duration::from_millis(100));
        assert!(pacer.take_lateness()[0] < Duration::from_millis(500));
        assert_eq!(pacer.stats().anchors, 2);
    }

    #[test]
    fn pacer_send_errors_do_not_panic() {
        // Nothing listens on the destination: sends may fail (ICMP port unreachable).
        let dead = UdpSocket::bind("127.0.0.1:0").unwrap();
        let addr = dead.local_addr().unwrap();
        drop(dead);
        let tx = UdpSocket::bind("127.0.0.1:0").unwrap();
        tx.connect(addr).unwrap();

        let pacer = test_pacer(20, 2);
        let stream = pacer.stream(&tx).unwrap();
        for seq in 0..10u32 {
            stream.send(&packet(seq));
        }
        let end = Instant::now() + Duration::from_secs(10);
        while pacer.stats().sent < 10 && Instant::now() < end {
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(pacer.stats().sent, 10);
    }

    #[test]
    fn summary_percentiles() {
        let samples: Vec<Duration> = (1..=1000).map(Duration::from_millis).collect();
        let s = Summary::of(&samples);
        assert_eq!(s.count, 1000);
        assert_eq!(s.p50, Duration::from_millis(500));
        assert_eq!(s.p99, Duration::from_millis(990));
        assert_eq!(s.p999, Duration::from_millis(999));
        assert_eq!(s.max, Duration::from_millis(1000));
        assert_eq!((s.over_20ms, s.over_60ms), (980, 940));
        assert_eq!(Summary::of(&[]), Summary::default());
    }

    #[test]
    fn parses_seconds_argument() {
        assert_eq!(parse_secs(None), Ok(DEFAULT_SECS));
        assert_eq!(parse_secs(Some("10")), Ok(10));
        assert!(parse_secs(Some("0")).is_err());
        assert!(parse_secs(Some("abc")).is_err());
    }

    #[test]
    fn parses_proc_stat_cpu_times() {
        // Fields 14 and 15 are utime and stime in 10 ms ticks; the name may hold ") ".
        let line = "1234 (dfm-pacer) 0) S 1 1 1 0 -1 4194560 100 0 0 0 250 75 0 0 20 0 9 0";
        let (name, times) = parse_proc_stat(line).unwrap();
        assert_eq!(name, "dfm-pacer) 0");
        assert_eq!(times.user, Duration::from_millis(2500));
        assert_eq!(times.sys, Duration::from_millis(750));
        assert_eq!(parse_proc_stat("1 (x) S 1 2"), None);
        assert_eq!(parse_bench_secs(None), Ok(BENCH_DEFAULT_SECS));
        assert_eq!(parse_bench_secs(Some("3")), Ok(3));
        assert!(parse_bench_secs(Some("0")).is_err());
    }
}

//! `davinci-fm --jitter-test [seconds]`: measures how late voice packets would leave
//! this host, with and without the UDP pacer (see README, "Jitter workaround").
//!
//! One thread plays songbird's mixer: it sleeps to a 20 ms deadline and "sends" right
//! after waking, catching up in a burst when it was held up. Its wake-up lateness is
//! (a). Each tick it also hands a packet to a real pacer, which sends it to a local
//! UDP socket; the pacer's send time minus the packet's due time is (b).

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
}

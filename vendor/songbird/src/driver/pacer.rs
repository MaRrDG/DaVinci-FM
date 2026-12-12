//! Delayed, hedged UDP pacer for voice packets.
//!
//! **This module is a DaVinci FM patch and is not part of upstream songbird**
//! (see `vendor/SONGBIRD_PATCH.md` in the bot repository).
//!
//! The mixer thread produces one RTP packet per 20 ms tick and, upstream, sends it
//! from that same thread. On hosts where the hypervisor freezes single vCPUs for
//! 50–170 ms, the packets leave late and then in a burst. The pacer decouples
//! *production* from *transmission*:
//!
//! * every packet handed to a [`Stream`] gets a due time on an even 20 ms grid,
//!   [`Config::delay`] in the future ([`Schedule`]), so a late burst from the mixer
//!   is spread back out as long as the mixer is not later than the delay;
//! * a small pool of sender threads, each pinned to a different CPU, all watch the
//!   same due-time ordered queue. Whichever thread is awake at the due time sends
//!   the packet, so a single frozen vCPU no longer delays transmission.

use crate::constants::TIMESTEP_LENGTH;
use parking_lot::Mutex;
use std::{
    cmp::Ordering as CmpOrdering,
    collections::BinaryHeap,
    io::{ErrorKind, Result as IoResult},
    net::UdpSocket,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
        OnceLock,
    },
    thread,
    time::{Duration, Instant},
};
use tracing::{debug, warn};

/// Environment variable which disables the pacer when set to `0`/`false`/`off`/`no`.
pub const ENV_ENABLED: &str = "DFM_PACER";
/// Environment variable holding the playout delay in milliseconds.
pub const ENV_DELAY_MS: &str = "DFM_PACER_DELAY_MS";
/// Environment variable holding the number of sender threads.
pub const ENV_THREADS: &str = "DFM_PACER_THREADS";

/// Default playout delay in milliseconds.
pub const DEFAULT_DELAY_MS: u64 = 300;
/// Smallest accepted playout delay in milliseconds (one sender sleep).
pub const MIN_DELAY_MS: u64 = 20;
/// Largest accepted playout delay in milliseconds.
pub const MAX_DELAY_MS: u64 = 5000;
/// Default upper bound on the number of sender threads.
pub const DEFAULT_MAX_THREADS: usize = 4;
/// Hard upper bound on the number of sender threads.
pub const MAX_THREADS: usize = 16;
/// Spacing between consecutive packets of one stream.
pub const SPACING: Duration = TIMESTEP_LENGTH;
/// A stream may run this far beyond the playout delay before it is re-anchored.
pub const BACKLOG_SLACK: Duration = Duration::from_secs(1);

/// Longest time a sender thread sleeps without looking at the queue again.
const MAX_SLEEP: Duration = Duration::from_millis(20);

/// Pacer settings.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Config {
    /// Whether voice packets go through the pacer at all.
    pub enabled: bool,
    /// How far in the future the first packet of a stream is scheduled.
    pub delay: Duration,
    /// Number of sender threads.
    pub threads: usize,
    /// CPU each sender thread is pinned to (`None`: not pinned).
    ///
    /// Has exactly [`Config::threads`] entries.
    pub cpus: Vec<Option<usize>>,
}

impl Config {
    /// Reads the settings from the process environment.
    #[must_use]
    pub fn from_env() -> Self {
        Self::from_lookup(|k| std::env::var(k).ok())
    }

    /// Builds the settings from any key lookup, pinning threads over the CPUs this
    /// process is allowed to run on.
    #[must_use]
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Self {
        let cores = thread::available_parallelism().map_or(1, usize::from);
        Self::from_lookup_with(get, cores, &allowed_cpus())
    }

    /// Like [`Config::from_lookup`], with an explicit core count and allowed CPU set.
    #[must_use]
    pub fn from_lookup_with(
        get: impl Fn(&str) -> Option<String>,
        available_cores: usize,
        allowed_cpus: &[usize],
    ) -> Self {
        let non_empty = |k: &str| {
            get(k)
                .map(|v| v.trim().to_ascii_lowercase())
                .filter(|v| !v.is_empty())
        };

        let enabled = !matches!(
            non_empty(ENV_ENABLED).as_deref(),
            Some("0" | "false" | "off" | "no")
        );

        let delay_ms = match non_empty(ENV_DELAY_MS) {
            Some(v) => v.parse::<u64>().map_or_else(
                |_| {
                    warn!("{ENV_DELAY_MS}={v:?} is not a number, using {DEFAULT_DELAY_MS}");
                    DEFAULT_DELAY_MS
                },
                |ms| ms.clamp(MIN_DELAY_MS, MAX_DELAY_MS),
            ),
            None => DEFAULT_DELAY_MS,
        };

        let default_threads = available_cores.clamp(1, DEFAULT_MAX_THREADS);
        let threads = match non_empty(ENV_THREADS) {
            Some(v) => v.parse::<usize>().map_or_else(
                |_| {
                    warn!("{ENV_THREADS}={v:?} is not a number, using {default_threads}");
                    default_threads
                },
                |n| n.clamp(1, MAX_THREADS),
            ),
            None => default_threads,
        };

        Self {
            enabled,
            delay: Duration::from_millis(delay_ms),
            threads,
            cpus: spread_cpus(threads, allowed_cpus),
        }
    }

    /// The CPUs the sender threads are pinned to, e.g. `0,2,4,6`, or `none`.
    #[must_use]
    pub fn cpu_list(&self) -> String {
        let pinned: Vec<String> = self
            .cpus
            .iter()
            .flatten()
            .map(ToString::to_string)
            .collect();
        if pinned.is_empty() {
            "none".to_owned()
        } else {
            pinned.join(",")
        }
    }
}

/// Picks one CPU per thread, spread evenly over `allowed`.
///
/// With more threads than CPUs the CPUs are reused round-robin; with no known CPU
/// set no thread is pinned.
#[must_use]
pub fn spread_cpus(threads: usize, allowed: &[usize]) -> Vec<Option<usize>> {
    let m = allowed.len();
    (0..threads)
        .map(|i| {
            if m == 0 {
                None
            } else if threads <= m {
                Some(allowed[i * m / threads])
            } else {
                Some(allowed[i % m])
            }
        })
        .collect()
}

/// The CPUs the calling thread may run on (empty where pinning is unsupported).
#[cfg(target_os = "linux")]
#[must_use]
pub fn allowed_cpus() -> Vec<usize> {
    // SAFETY: `cpu_set_t` is a plain bitmask for which all-zeroes is valid, and
    // `sched_getaffinity` writes at most `size_of::<cpu_set_t>()` bytes into it.
    unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        if libc::sched_getaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &raw mut set) != 0 {
            return Vec::new();
        }
        (0..libc::CPU_SETSIZE as usize)
            .filter(|&cpu| libc::CPU_ISSET(cpu, &set))
            .collect()
    }
}

/// The CPUs the calling thread may run on (empty where pinning is unsupported).
#[cfg(not(target_os = "linux"))]
#[must_use]
pub fn allowed_cpus() -> Vec<usize> {
    Vec::new()
}

#[cfg(target_os = "linux")]
fn pin_current_thread(cpu: usize) -> IoResult<()> {
    // SAFETY: as in `allowed_cpus`; `cpu` is bounds-checked against `CPU_SETSIZE`.
    unsafe {
        if cpu >= libc::CPU_SETSIZE as usize {
            return Err(ErrorKind::InvalidInput.into());
        }
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        libc::CPU_SET(cpu, &mut set);
        if libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &raw const set) != 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
#[allow(clippy::unnecessary_wraps)]
fn pin_current_thread(_cpu: usize) -> IoResult<()> {
    Ok(())
}

/// Why a packet got the due time it got.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SlotKind {
    /// One [`SPACING`] after the previous packet of the stream.
    Paced,
    /// The stream started, or its queue ran dry: scheduled a full delay from now.
    Anchored,
    /// The stream ran more than delay + [`BACKLOG_SLACK`] ahead of real time and was
    /// re-anchored a full delay from now. Its still-queued packets are discarded.
    Overflow,
}

/// The due time assigned to one packet.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Slot {
    /// When the packet should be sent.
    pub due: Instant,
    /// How `due` was chosen.
    pub kind: SlotKind,
}

/// Due-time assignment for the packets of one stream.
#[derive(Clone, Copy, Debug, Default)]
pub struct Schedule {
    prev_due: Option<Instant>,
}

impl Schedule {
    /// Creates a schedule with no packet assigned yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Assigns the due time of a packet which was produced at `now`.
    pub fn next(&mut self, now: Instant, delay: Duration) -> Slot {
        let slot = match self.prev_due.map(|prev| prev + SPACING) {
            Some(due) if due >= now =>
                if due - now > delay + BACKLOG_SLACK {
                    Slot {
                        due: now + delay,
                        kind: SlotKind::Overflow,
                    }
                } else {
                    Slot {
                        due,
                        kind: SlotKind::Paced,
                    }
                },
            _ => Slot {
                due: now + delay,
                kind: SlotKind::Anchored,
            },
        };
        self.prev_due = Some(slot.due);
        slot
    }
}

/// Counters of a [`Pacer`] since it started.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Stats {
    /// Packets handed to the pacer.
    pub enqueued: u64,
    /// Packets passed to the socket (whether or not the send succeeded).
    pub sent: u64,
    /// Times a stream was (re-)anchored: stream starts plus queue underruns.
    pub anchors: u64,
    /// Times a stream overflowed its backlog cap and was re-anchored.
    pub overflows: u64,
    /// Queued packets discarded by backlog overflows.
    pub dropped: u64,
    /// Sends which failed with an error other than `WouldBlock`.
    pub send_errors: u64,
    /// Times a sender thread woke up (returned from a sleep).
    pub wakeups: u64,
}

struct Item {
    due: Instant,
    /// Enqueue order, to keep equal due times first-in first-out.
    order: u64,
    stream: u64,
    socket: Arc<UdpSocket>,
    data: Vec<u8>,
}

impl PartialEq for Item {
    fn eq(&self, other: &Self) -> bool {
        self.due == other.due && self.order == other.order
    }
}

impl Eq for Item {}

impl PartialOrd for Item {
    fn partial_cmp(&self, other: &Self) -> Option<CmpOrdering> {
        Some(self.cmp(other))
    }
}

impl Ord for Item {
    // Reversed: `BinaryHeap` is a max-heap and the earliest due time must be on top.
    fn cmp(&self, other: &Self) -> CmpOrdering {
        (other.due, other.order).cmp(&(self.due, self.order))
    }
}

#[derive(Default)]
struct Queue {
    heap: BinaryHeap<Item>,
    next_order: u64,
}

struct Shared {
    delay: Duration,
    queue: Mutex<Queue>,
    shutdown: AtomicBool,
    next_stream: AtomicU64,
    recording: AtomicBool,
    lateness: Mutex<Vec<Duration>>,
    enqueued: AtomicU64,
    sent: AtomicU64,
    anchors: AtomicU64,
    overflows: AtomicU64,
    dropped: AtomicU64,
    send_errors: AtomicU64,
    wakeups: AtomicU64,
}

/// A pool of pinned sender threads sharing one due-time ordered packet queue.
///
/// Dropping a pacer stops its threads; packets still queued are then discarded.
/// The process-wide pacer used for voice connections ([`global`]) is never dropped.
pub struct Pacer {
    shared: Arc<Shared>,
    config: Config,
}

impl Pacer {
    /// Starts the sender threads described by `config` (`config.enabled` is not
    /// consulted here).
    ///
    /// # Errors
    /// Fails if a thread cannot be spawned.
    pub fn start(config: Config) -> IoResult<Self> {
        let shared = Arc::new(Shared {
            delay: config.delay,
            queue: Mutex::new(Queue::default()),
            shutdown: AtomicBool::new(false),
            next_stream: AtomicU64::new(0),
            recording: AtomicBool::new(false),
            lateness: Mutex::new(Vec::new()),
            enqueued: AtomicU64::new(0),
            sent: AtomicU64::new(0),
            anchors: AtomicU64::new(0),
            overflows: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
            send_errors: AtomicU64::new(0),
            wakeups: AtomicU64::new(0),
        });
        // Constructed first so an early return stops the threads already running.
        let pacer = Self { shared, config };

        for i in 0..pacer.config.threads.max(1) {
            let shared = pacer.shared.clone();
            let cpu = pacer.config.cpus.get(i).copied().flatten();
            thread::Builder::new()
                .name(format!("dfm-pacer-{i}"))
                .spawn(move || sender_loop(&shared, cpu))?;
        }

        Ok(pacer)
    }

    /// The settings this pacer was started with.
    #[must_use]
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// Registers a stream which sends through a clone of `socket`.
    ///
    /// # Errors
    /// Fails if the socket cannot be cloned.
    pub fn stream(&self, socket: &UdpSocket) -> IoResult<Stream> {
        Ok(Stream {
            shared: self.shared.clone(),
            id: self.shared.next_stream.fetch_add(1, Ordering::Relaxed),
            socket: Arc::new(socket.try_clone()?),
            schedule: Mutex::new(Schedule::new()),
        })
    }

    /// Current counters.
    #[must_use]
    pub fn stats(&self) -> Stats {
        let s = &self.shared;
        Stats {
            enqueued: s.enqueued.load(Ordering::Relaxed),
            sent: s.sent.load(Ordering::Relaxed),
            anchors: s.anchors.load(Ordering::Relaxed),
            overflows: s.overflows.load(Ordering::Relaxed),
            dropped: s.dropped.load(Ordering::Relaxed),
            send_errors: s.send_errors.load(Ordering::Relaxed),
            wakeups: s.wakeups.load(Ordering::Relaxed),
        }
    }

    /// Number of packets waiting for their due time.
    #[must_use]
    pub fn queued(&self) -> usize {
        self.shared.queue.lock().heap.len()
    }

    /// Turns recording of per-packet lateness on or off (diagnostics only: the log
    /// grows by one entry per packet while on).
    pub fn record_lateness(&self, on: bool) {
        self.shared.recording.store(on, Ordering::Relaxed);
    }

    /// Takes the lateness log: for every packet sent while recording, the time its
    /// `send` call returned minus its due time.
    #[must_use]
    pub fn take_lateness(&self) -> Vec<Duration> {
        std::mem::take(&mut *self.shared.lateness.lock())
    }
}

impl Drop for Pacer {
    fn drop(&mut self) {
        self.shared.shutdown.store(true, Ordering::Relaxed);
    }
}

/// One paced packet stream: a voice connection's socket plus its [`Schedule`].
///
/// Dropping a stream does not cancel its queued packets; they still go out at
/// their due times (at most delay + [`BACKLOG_SLACK`] later) through the stream's
/// own clone of the socket.
pub struct Stream {
    shared: Arc<Shared>,
    id: u64,
    socket: Arc<UdpSocket>,
    schedule: Mutex<Schedule>,
}

impl Stream {
    /// Registers a stream with the process-wide pacer.
    ///
    /// Returns `None` if the pacer is disabled or unavailable, in which case the
    /// caller must send directly.
    #[must_use]
    pub fn new(socket: &UdpSocket) -> Option<Self> {
        match global()?.stream(socket) {
            Ok(stream) => Some(stream),
            Err(e) => {
                warn!("pacer: cannot clone the UDP socket ({e}), sending directly");
                None
            },
        }
    }

    /// Queues a copy of `packet` for transmission and returns its due time.
    pub fn send(&self, packet: &[u8]) -> Instant {
        let shared = &*self.shared;
        let now = Instant::now();
        let slot = self.schedule.lock().next(now, shared.delay);

        let dropped = {
            let mut queue = shared.queue.lock();
            let dropped = if slot.kind == SlotKind::Overflow {
                // Everything of this stream still queued is due after the new
                // packet: discard it so that packets keep leaving in order.
                let before = queue.heap.len();
                queue.heap.retain(|item| item.stream != self.id);
                before - queue.heap.len()
            } else {
                0
            };
            let order = queue.next_order;
            queue.next_order += 1;
            queue.heap.push(Item {
                due: slot.due,
                order,
                stream: self.id,
                socket: self.socket.clone(),
                data: packet.to_vec(),
            });
            dropped
        };

        shared.enqueued.fetch_add(1, Ordering::Relaxed);
        match slot.kind {
            SlotKind::Paced => {},
            SlotKind::Anchored => {
                shared.anchors.fetch_add(1, Ordering::Relaxed);
                debug!(
                    stream = self.id,
                    "pacer: stream anchored (start, or queue ran dry)"
                );
            },
            SlotKind::Overflow => {
                shared.overflows.fetch_add(1, Ordering::Relaxed);
                shared.dropped.fetch_add(dropped as u64, Ordering::Relaxed);
                debug!(
                    stream = self.id,
                    dropped, "pacer: backlog cap exceeded, stream re-anchored"
                );
            },
        }

        slot.due
    }
}

fn sender_loop(shared: &Shared, cpu: Option<usize>) {
    if let Some(cpu) = cpu {
        if let Err(e) = pin_current_thread(cpu) {
            warn!("pacer: cannot pin sender thread to CPU {cpu}: {e}");
        }
    }

    let mut due: Vec<Item> = Vec::new();
    while !shared.shutdown.load(Ordering::Relaxed) {
        let now = Instant::now();

        // Keep this critical section tiny: the thread may be frozen at any point,
        // and the other sender threads need the lock to cover for it.
        let next_due = {
            let mut queue = shared.queue.lock();
            while queue.heap.peek().is_some_and(|item| item.due <= now) {
                due.extend(queue.heap.pop());
            }
            queue.heap.peek().map(|item| item.due)
        };

        if due.is_empty() {
            let wait = next_due.map_or(MAX_SLEEP, |t| {
                t.saturating_duration_since(now).min(MAX_SLEEP)
            });
            thread::sleep(wait);
            shared.wakeups.fetch_add(1, Ordering::Relaxed);
            continue;
        }

        for item in due.drain(..) {
            match item.socket.send(&item.data) {
                Ok(_) => {},
                Err(e) if e.kind() == ErrorKind::WouldBlock => {},
                Err(e) => {
                    shared.send_errors.fetch_add(1, Ordering::Relaxed);
                    debug!(stream = item.stream, "pacer: UDP send failed: {e}");
                },
            }
            shared.sent.fetch_add(1, Ordering::Relaxed);
            if shared.recording.load(Ordering::Relaxed) {
                let late = Instant::now().saturating_duration_since(item.due);
                shared.lateness.lock().push(late);
            }
        }
    }
}

/// The settings of the process-wide pacer, read from the environment once.
pub fn config() -> &'static Config {
    static CONFIG: OnceLock<Config> = OnceLock::new();
    CONFIG.get_or_init(Config::from_env)
}

/// The process-wide pacer used by voice connections, started on first use.
///
/// `None` if it is disabled ([`ENV_ENABLED`]) or its threads could not be started.
pub fn global() -> Option<&'static Pacer> {
    static GLOBAL: OnceLock<Option<Pacer>> = OnceLock::new();
    GLOBAL
        .get_or_init(|| {
            let config = config();
            if !config.enabled {
                return None;
            }
            match Pacer::start(config.clone()) {
                Ok(pacer) => Some(pacer),
                Err(e) => {
                    warn!("pacer: cannot start sender threads ({e}), sending directly");
                    None
                },
            }
        })
        .as_ref()
}

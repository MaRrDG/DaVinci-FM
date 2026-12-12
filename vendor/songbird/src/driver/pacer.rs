//! Delayed, hedged UDP pacer for voice packets.
//!
//! **This module is a DaVinci FM patch and is not part of upstream songbird**
//! (see `vendor/SONGBIRD_PATCH.md` in the bot repository).
//!
//! The mixer thread produces one RTP packet per 20 ms tick and, upstream, sends it
//! from that same thread. On hosts where the hypervisor freezes single vCPUs for
//! 50–650 ms, the packets leave late and then in a burst. The pacer decouples
//! *production* from *transmission*:
//!
//! * every packet handed to a [`Stream`] gets a due time [`Config::delay`] in the
//!   future ([`Schedule`]), so a late burst from the mixer is spread back out as long
//!   as the mixer is not later than the delay;
//! * all streams share **one 20 ms grid** (ticks counted from the pacer's start): a
//!   stream is moved onto it when it is anchored, so the packets of every stream fall
//!   due at the same instants and a sender thread wakes once per tick, however many
//!   streams there are;
//! * a small pool of sender threads, each pinned to a different CPU, wakes
//!   **staggered**: thread 0 at the tick, thread `k` [`Config::stagger`] × `k` later.
//!   Each one sends whatever is due and still unsent, so normally thread 0 sends
//!   everything and the others only look, but a frozen vCPU delays a packet by a few
//!   milliseconds at most.
//!
//! # Queues and claims
//!
//! Each stream owns a ring of packets (`Lane`) written only by its mixer thread.
//! A sender *claims* the oldest packet of a lane by advancing the lane's `head`
//! counter with a compare-and-swap, and only then sends it: every packet is sent
//! exactly once and no lock is held across the `send` system call. The sender threads
//! never wait for a lock at all (packet bytes are copied out under a shared read
//! lock, the stream list is refreshed with `try_lock`), so a thread frozen at any
//! point cannot hold up the others.

use crate::constants::TIMESTEP_LENGTH;
use parking_lot::{Mutex, RwLock};
use std::{
    io::{ErrorKind, Result as IoResult},
    net::UdpSocket,
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        Arc,
        OnceLock,
    },
    thread::{self, Thread},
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
/// Spacing between consecutive packets of one stream, and the period of the grid.
pub const SPACING: Duration = TIMESTEP_LENGTH;
/// A stream may run this far beyond the playout delay before it is re-anchored.
pub const BACKLOG_SLACK: Duration = Duration::from_secs(1);
/// Largest gap between the wake-ups of two consecutive sender threads in one tick
/// (see [`Config::stagger`]).
pub const STAGGER: Duration = Duration::from_micros(2500);

const SPACING_NS: u64 = SPACING.as_nanos() as u64;
/// With nothing queued for this long, a sender thread stops ticking and parks.
const IDLE_AFTER: Duration = Duration::from_secs(1);
/// Longest time a parked sender thread stays parked without looking around.
const IDLE_PARK: Duration = Duration::from_secs(1);
/// Extra ring cells per stream beyond the backlog cap, for packets which are past
/// due but not sent yet (all sender threads held up at once).
const LANE_HEADROOM: usize = 64;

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

    /// How long after sender thread `k` thread `k + 1` wakes within a tick:
    /// [`STAGGER`], or less when that many threads would not fit into one tick.
    #[must_use]
    pub fn stagger(&self) -> Duration {
        STAGGER.min(SPACING / self.threads.clamp(1, MAX_THREADS) as u32)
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

/// Number of whole grid periods between `epoch` and `t` (0 if `t` is earlier).
fn tick_floor(epoch: Instant, t: Instant) -> u64 {
    (t.saturating_duration_since(epoch).as_nanos() / u128::from(SPACING_NS)) as u64
}

/// The first grid tick which is not before `t`.
fn tick_ceil(epoch: Instant, t: Instant) -> u64 {
    t.saturating_duration_since(epoch)
        .as_nanos()
        .div_ceil(u128::from(SPACING_NS)) as u64
}

/// The instant of grid tick `tick`.
fn tick_time(epoch: Instant, tick: u64) -> Instant {
    epoch + Duration::from_nanos(tick.saturating_mul(SPACING_NS))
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
    /// Origin of the shared grid, if the stream is kept on one.
    grid: Option<Instant>,
}

impl Schedule {
    /// Creates a free-running schedule with no packet assigned yet: the stream is
    /// anchored exactly one delay after the packet which anchors it.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a schedule whose due times all lie on the grid `epoch + n × SPACING`.
    ///
    /// Whenever the stream is (re-)anchored, the due time is moved to the next grid
    /// tick, i.e. up to one [`SPACING`] later than a free-running schedule would put
    /// it. Between anchors packets stay exactly one [`SPACING`] apart as usual.
    #[must_use]
    pub fn on_grid(epoch: Instant) -> Self {
        Self {
            prev_due: None,
            grid: Some(epoch),
        }
    }

    /// Assigns the due time of a packet which was produced at `now`.
    pub fn next(&mut self, now: Instant, delay: Duration) -> Slot {
        let slot = match self.prev_due.map(|prev| prev + SPACING) {
            Some(due) if due >= now =>
                if due - now > delay + BACKLOG_SLACK {
                    Slot {
                        due: self.anchor(now, delay),
                        kind: SlotKind::Overflow,
                    }
                } else {
                    Slot {
                        due,
                        kind: SlotKind::Paced,
                    }
                },
            _ => Slot {
                due: self.anchor(now, delay),
                kind: SlotKind::Anchored,
            },
        };
        self.prev_due = Some(slot.due);
        slot
    }

    fn anchor(&self, now: Instant, delay: Duration) -> Instant {
        let due = now + delay;
        match self.grid {
            Some(epoch) => tick_time(epoch, tick_ceil(epoch, due)),
            None => due,
        }
    }
}

/// Counters of a [`Pacer`] since it started.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Stats {
    /// Packets handed to the pacer.
    pub enqueued: u64,
    /// Packets claimed by a sender thread and passed to the socket (whether or not
    /// the send succeeded).
    pub sent: u64,
    /// Times a stream was (re-)anchored: stream starts plus queue underruns.
    pub anchors: u64,
    /// Times a stream overflowed its backlog cap and was re-anchored.
    pub overflows: u64,
    /// Queued packets discarded: by backlog overflows, or (all sender threads held up
    /// for over a second) because the stream's ring was full.
    pub dropped: u64,
    /// Sends which failed with an error other than `WouldBlock`.
    pub send_errors: u64,
    /// Times a sender thread woke up (returned from a sleep).
    pub wakeups: u64,
}

/// One ring cell of a [`Lane`].
struct Cell {
    /// Grid tick at which the packet in this cell is due.
    tick: AtomicU64,
    /// Lane index of the packet in this cell, and its bytes. Written by the lane's
    /// producer, read (shared) by the sender threads.
    data: RwLock<(u64, Vec<u8>)>,
}

/// The packet queue of one stream: a ring written by one producer (the stream's
/// mixer thread) and drained, in order, by whichever sender thread claims first.
///
/// Packets are numbered from 0; packet `i` lives in cell `i % cells.len()`. `head`
/// is the next packet to send, `tail` the next to be produced. Due ticks never
/// decrease from `head` to `tail`, so looking at the head packet is enough.
struct Lane {
    id: u64,
    socket: UdpSocket,
    cells: Box<[Cell]>,
    head: AtomicU64,
    tail: AtomicU64,
    /// Set when the owning [`Stream`] is dropped: nothing more will be produced.
    closed: AtomicBool,
}

impl Lane {
    fn new(id: u64, socket: UdpSocket, len: usize) -> Self {
        debug_assert!(len.is_power_of_two());
        Self {
            id,
            socket,
            cells: (0..len)
                .map(|_| Cell {
                    tick: AtomicU64::new(0),
                    data: RwLock::new((u64::MAX, Vec::new())),
                })
                .collect(),
            head: AtomicU64::new(0),
            tail: AtomicU64::new(0),
            closed: AtomicBool::new(false),
        }
    }

    fn cell(&self, index: u64) -> &Cell {
        &self.cells[index as usize & (self.cells.len() - 1)]
    }

    fn is_empty(&self) -> bool {
        self.head.load(Ordering::Acquire) >= self.tail.load(Ordering::Acquire)
    }

    /// Closed and fully sent: can be forgotten.
    fn is_finished(&self) -> bool {
        self.closed.load(Ordering::Acquire) && self.is_empty()
    }

    /// Producer only. Discards everything still queued; returns how many packets.
    fn purge(&self, pending: &AtomicUsize) -> usize {
        let tail = self.tail.load(Ordering::Relaxed);
        let mut head = self.head.load(Ordering::Acquire);
        while head < tail {
            match self
                .head
                .compare_exchange(head, tail, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => {
                    let n = (tail - head) as usize;
                    pending.fetch_sub(n, Ordering::SeqCst);
                    return n;
                },
                // A sender claimed a packet in the meantime.
                Err(current) => head = current,
            }
        }
        0
    }

    /// Producer only. Appends a packet due at `tick`; returns how many packets
    /// (queued ones, or this one) had to be discarded, normally 0.
    fn push(&self, tick: u64, packet: &[u8], pending: &AtomicUsize) -> usize {
        let tail = self.tail.load(Ordering::Relaxed);
        let mut discarded = 0;

        // Ring full: the sender threads are more than a second behind. Give up the
        // oldest packet; if the claim fails a sender just took it, which also makes
        // room.
        let head = self.head.load(Ordering::Acquire);
        if tail - head >= self.cells.len() as u64
            && self
                .head
                .compare_exchange(head, head + 1, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        {
            pending.fetch_sub(1, Ordering::SeqCst);
            discarded += 1;
        }

        let cell = self.cell(tail);
        {
            // Only a sender still looking at the packet which lived here one ring
            // length ago can hold this lock; never wait for it (it may be frozen).
            let Some(mut slot) = cell.data.try_write() else {
                return discarded + 1;
            };
            slot.0 = tail;
            slot.1.clear();
            slot.1.extend_from_slice(packet);
        }
        cell.tick.store(tick, Ordering::Release);
        // Counted before it becomes claimable, so the counter never underflows.
        pending.fetch_add(1, Ordering::SeqCst);
        self.tail.store(tail + 1, Ordering::Release);
        discarded
    }
}

struct Shared {
    delay: Duration,
    /// Origin of the grid all streams are scheduled on.
    epoch: Instant,
    stagger: Duration,
    /// Ring length of every lane (a power of two).
    lane_len: usize,
    /// Every live lane. Sender threads work on their own copy of this list and only
    /// ever `try_lock` it.
    lanes: Mutex<Vec<Arc<Lane>>>,
    /// Bumped (under the `lanes` lock) whenever `lanes` changes.
    lanes_version: AtomicU64,
    /// Handles of the sender threads, for waking them when they are parked.
    threads: OnceLock<Vec<Thread>>,
    /// Sender threads currently parked (or about to park) because nothing is queued.
    parked: AtomicUsize,
    /// Packets queued in all lanes.
    pending: AtomicUsize,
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
    /// Packets sent by each sender thread.
    sent_by: Box<[AtomicU64]>,
    /// Test hook: nanoseconds each sender thread should play dead for.
    stall_ns: Box<[AtomicU64]>,
}

impl Shared {
    fn unpark_all(&self) {
        for thread in self.threads.get().into_iter().flatten() {
            thread.unpark();
        }
    }
}

/// A pool of pinned, staggered sender threads draining the packet queues of all
/// streams on one shared 20 ms grid.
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
        let threads = config.threads.max(1);
        let backlog = ((config.delay + BACKLOG_SLACK).as_nanos() / u128::from(SPACING_NS)) as usize;
        let counters = || (0..threads).map(|_| AtomicU64::new(0)).collect();
        let shared = Arc::new(Shared {
            delay: config.delay,
            epoch: Instant::now(),
            stagger: config.stagger(),
            lane_len: (backlog + 2 + LANE_HEADROOM).next_power_of_two(),
            lanes: Mutex::new(Vec::new()),
            lanes_version: AtomicU64::new(0),
            threads: OnceLock::new(),
            parked: AtomicUsize::new(0),
            pending: AtomicUsize::new(0),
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
            sent_by: counters(),
            stall_ns: counters(),
        });
        // Constructed first so an early return stops the threads already running.
        let pacer = Self { shared, config };

        let mut handles = Vec::with_capacity(threads);
        for i in 0..threads {
            let shared = pacer.shared.clone();
            let cpu = pacer.config.cpus.get(i).copied().flatten();
            let handle = thread::Builder::new()
                .name(format!("dfm-pacer-{i}"))
                .spawn(move || sender_loop(&shared, i, cpu))?;
            handles.push(handle.thread().clone());
        }
        // Cannot be set already: this is the only place which sets it.
        let _ = pacer.shared.threads.set(handles);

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
        let shared = &self.shared;
        let lane = Arc::new(Lane::new(
            shared.next_stream.fetch_add(1, Ordering::Relaxed),
            socket.try_clone()?,
            shared.lane_len,
        ));
        {
            let mut lanes = shared.lanes.lock();
            lanes.push(lane.clone());
            shared.lanes_version.fetch_add(1, Ordering::Release);
        }
        Ok(Stream {
            shared: shared.clone(),
            lane,
            schedule: Mutex::new(Schedule::on_grid(shared.epoch)),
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

    /// Packets sent so far by each sender thread (index 0 is the primary, which wakes
    /// at the tick; the others are its backups).
    #[must_use]
    pub fn sent_by_thread(&self) -> Vec<u64> {
        self.shared
            .sent_by
            .iter()
            .map(|n| n.load(Ordering::Relaxed))
            .collect()
    }

    /// Number of packets not sent yet.
    #[must_use]
    pub fn queued(&self) -> usize {
        self.shared.pending.load(Ordering::SeqCst)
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

    /// Test hook: makes sender thread `index` do nothing for `duration`, starting at
    /// its next wake-up, the way a frozen vCPU would.
    #[doc(hidden)]
    pub fn stall_thread(&self, index: usize, duration: Duration) {
        if let Some(stall) = self.shared.stall_ns.get(index) {
            stall.store(duration.as_nanos() as u64, Ordering::Relaxed);
            self.shared.unpark_all();
        }
    }
}

impl Drop for Pacer {
    fn drop(&mut self) {
        self.shared.shutdown.store(true, Ordering::SeqCst);
        self.shared.unpark_all();
    }
}

/// One paced packet stream: a voice connection's socket plus its [`Schedule`].
///
/// Dropping a stream does not cancel its queued packets; they still go out at
/// their due times (at most delay + [`BACKLOG_SLACK`] later) through the stream's
/// own clone of the socket.
pub struct Stream {
    shared: Arc<Shared>,
    lane: Arc<Lane>,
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

        let (slot, dropped) = {
            // Makes this the lane's only producer. Nothing but `send` on this very
            // stream takes the lock, so the sender threads never depend on it.
            let mut schedule = self.schedule.lock();
            let slot = schedule.next(Instant::now(), shared.delay);
            let mut dropped = 0;
            if slot.kind == SlotKind::Overflow {
                // Everything of this stream still queued is due after the new
                // packet: discard it so that packets keep leaving in order.
                dropped += self.lane.purge(&shared.pending);
            }
            // The due time lies on the grid; rounding only guards against clocks whose
            // arithmetic is not exact to the nanosecond.
            let tick = tick_floor(shared.epoch, slot.due + SPACING / 2);
            dropped += self.lane.push(tick, packet, &shared.pending);
            (slot, dropped)
        };

        // The sender threads stop ticking while nothing is queued.
        if shared.parked.load(Ordering::SeqCst) > 0 {
            shared.unpark_all();
        }

        shared.enqueued.fetch_add(1, Ordering::Relaxed);
        if dropped > 0 {
            shared.dropped.fetch_add(dropped as u64, Ordering::Relaxed);
        }
        match slot.kind {
            SlotKind::Paced => {},
            SlotKind::Anchored => {
                shared.anchors.fetch_add(1, Ordering::Relaxed);
                debug!(
                    stream = self.lane.id,
                    "pacer: stream anchored (start, or queue ran dry)"
                );
            },
            SlotKind::Overflow => {
                shared.overflows.fetch_add(1, Ordering::Relaxed);
                debug!(
                    stream = self.lane.id,
                    dropped, "pacer: backlog cap exceeded, stream re-anchored"
                );
            },
        }

        slot.due
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        // The sender threads forget the lane once it is empty.
        self.lane.closed.store(true, Ordering::Release);
    }
}

/// Per-thread scratch state of a sender thread.
struct Sender<'a> {
    shared: &'a Shared,
    index: usize,
    /// Copy of the packet being sent, so no lock is held during `send`.
    buf: Vec<u8>,
}

impl Sender<'_> {
    /// Sends every packet of `lane` which is due at `now_tick` and still unsent.
    fn flush(&mut self, lane: &Lane, now_tick: u64) {
        let shared = self.shared;
        loop {
            let head = lane.head.load(Ordering::Acquire);
            if head >= lane.tail.load(Ordering::Acquire) {
                return;
            }
            let cell = lane.cell(head);
            let tick = cell.tick.load(Ordering::Acquire);
            if tick > now_tick {
                return;
            }

            // Copy the packet out under a shared lock (other sender threads may read
            // it at the same time, and a reader frozen here blocks none of them)...
            {
                let Some(slot) = cell.data.try_read() else {
                    return; // the cell is being reused: `head` has moved on
                };
                if slot.0 != head {
                    return; // likewise; look again at the next wake-up
                }
                self.buf.clear();
                self.buf.extend_from_slice(&slot.1);
            }
            // ...then claim it. Whoever wins this sends the packet, exactly once.
            if lane
                .head
                .compare_exchange(head, head + 1, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
            {
                continue; // another thread has it; is the next one due as well?
            }
            shared.sent.fetch_add(1, Ordering::Relaxed);
            shared.sent_by[self.index].fetch_add(1, Ordering::Relaxed);

            match lane.socket.send(&self.buf) {
                Ok(_) => {},
                Err(e) if e.kind() == ErrorKind::WouldBlock => {},
                Err(e) => {
                    shared.send_errors.fetch_add(1, Ordering::Relaxed);
                    debug!(stream = lane.id, "pacer: UDP send failed: {e}");
                },
            }
            shared.pending.fetch_sub(1, Ordering::SeqCst);
            if shared.recording.load(Ordering::Relaxed) {
                // Diagnostics only (`--jitter-test`, `--bench-pacer`, tests).
                let late = Instant::now().saturating_duration_since(tick_time(shared.epoch, tick));
                shared.lateness.lock().push(late);
            }
        }
    }
}

fn sender_loop(shared: &Shared, index: usize, cpu: Option<usize>) {
    if let Some(cpu) = cpu {
        if let Err(e) = pin_current_thread(cpu) {
            warn!("pacer: cannot pin sender thread to CPU {cpu}: {e}");
        }
    }

    // This thread wakes at `phase + n × SPACING`: thread 0 on the grid ticks, the
    // others a little later each.
    let phase = shared.epoch + shared.stagger * index as u32;
    let mut sender = Sender {
        shared,
        index,
        buf: Vec::with_capacity(1500),
    };
    let mut lanes: Vec<Arc<Lane>> = Vec::new();
    let mut lanes_version = 0;
    let mut last_busy = Instant::now();

    while !shared.shutdown.load(Ordering::Relaxed) {
        if shared.stall_ns[index].load(Ordering::Relaxed) != 0 {
            let stall = shared.stall_ns[index].swap(0, Ordering::Relaxed);
            thread::sleep(Duration::from_nanos(stall));
            continue;
        }

        // Pick up new and forgotten streams. Never wait for the list: if it is
        // locked right now, the next wake-up will do.
        if shared.lanes_version.load(Ordering::Acquire) != lanes_version {
            if let Some(list) = shared.lanes.try_lock() {
                lanes_version = shared.lanes_version.load(Ordering::Acquire);
                lanes.clear();
                lanes.extend(list.iter().cloned());
            }
        }

        let now_tick = tick_floor(shared.epoch, Instant::now());
        let mut finished = false;
        for lane in &lanes {
            sender.flush(lane, now_tick);
            finished |= lane.is_finished();
        }

        if finished {
            if let Some(mut list) = shared.lanes.try_lock() {
                let before = list.len();
                list.retain(|lane| !lane.is_finished());
                if list.len() != before {
                    shared.lanes_version.fetch_add(1, Ordering::Release);
                }
            }
        }

        let now = Instant::now();
        if shared.pending.load(Ordering::SeqCst) != 0 {
            last_busy = now;
        }
        if now.saturating_duration_since(last_busy) >= IDLE_AFTER {
            // Nothing is playing: stop ticking until a packet is queued. `parked` is
            // raised before the last look at `pending`, and `Stream::send` raises
            // `pending` before it looks at `parked`, so a wake-up cannot be lost.
            shared.parked.fetch_add(1, Ordering::SeqCst);
            if shared.pending.load(Ordering::SeqCst) == 0
                && !shared.shutdown.load(Ordering::SeqCst)
                && shared.stall_ns[index].load(Ordering::Relaxed) == 0
            {
                thread::park_timeout(IDLE_PARK);
            }
            shared.parked.fetch_sub(1, Ordering::SeqCst);
        } else {
            let since = now.saturating_duration_since(phase).as_nanos() / u128::from(SPACING_NS);
            let next = phase + Duration::from_nanos((since as u64 + 1).saturating_mul(SPACING_NS));
            // `sleep` may return early on some platforms; a tick must not be missed.
            loop {
                let left = next.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break;
                }
                thread::sleep(left);
            }
        }
        shared.wakeups.fetch_add(1, Ordering::Relaxed);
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

//! Shared upstream hub: one connection to the station for every playing guild.
//!
//! A [`Source`] connects to a stream mirror, decodes it once and encodes it once into
//! 20 ms Opus frames. The hub fans those frames out to every [`Subscriber`]; each guild's
//! songbird track reads from its own subscriber ([`input`]), so songbird can pass the
//! frames through untouched (no per-guild decode or encode at 100% volume).
//!
//! * The hub starts with the first subscriber and stops [`IDLE_GRACE`] after the last one
//!   left, so nothing is downloaded while idle.
//! * A slow or dead subscriber never blocks the hub: its bounded queue overflows, it alone
//!   loses audio and resynchronises to live on its next read.
//! * A new subscriber starts from live with about one second of cushion.
//! * Mirror rotation, backoff and the give-up threshold live here (`station`).
//! * The web player (`/live`) taps the same connection before decoding: the raw MP3
//!   frames go to every [`WebListener`] (`live`). A web listener keeps the upstream open
//!   like a guild does; with web listeners only, the decoder and the Opus encoder pause
//!   (see [`Tap`]).

use std::collections::VecDeque;
use std::io::Cursor;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex, PoisonError};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use bytes::Bytes;

use serenity::async_trait;
use songbird::input::{Input, LiveInput, Parsed};
use symphonia::core::codecs::{CodecParameters, DecoderOptions, CODEC_TYPE_OPUS};
use symphonia::core::errors::{Error as SymphError, Result as SymphResult, SeekErrorKind};
use symphonia::core::formats::{
    Cue, FormatOptions, FormatReader, Packet, SeekMode, SeekTo, SeekedTo, Track,
};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::{Metadata, MetadataLog, MetadataOptions};
use symphonia::core::probe::Hint;
use symphonia::core::sample::SampleFormat;
use symphonia::core::units::TimeBase;
use tokio::sync::mpsc::error::{TryRecvError, TrySendError};
use tokio::sync::{mpsc, Notify};
use tracing::{debug, info, warn};

use crate::live::{Queue, Tee};
use crate::mp3::Framer;
use crate::station::{self, MAX_FAILURES};

/// Output sample rate (what Discord voice uses).
pub const SAMPLE_RATE: u32 = 48_000;
/// Samples per channel in one frame (20 ms).
pub const FRAME_SAMPLES: usize = 960;
/// One encoded 20 ms Opus frame (48 kHz stereo), shared by every subscriber.
pub type Frame = Arc<[u8]>;
/// The Opus frame Discord uses for silence.
pub const SILENCE: [u8; 3] = [0xF8, 0xFF, 0xFE];

/// Frames a subscriber collects before it starts playing (1 s).
pub const CUSHION_FRAMES: usize = 50;
/// Bound of a subscriber's queue (3 s). A subscriber which does not read for this long
/// loses audio and resynchronises.
pub const QUEUE_FRAMES: usize = 150;
/// A reading subscriber holding more than this (clock drift, or a burst after a stall)
/// skips ahead to the cushion.
const MAX_BUFFERED: usize = 150;
/// How long the upstream stays open after the last subscriber left.
pub const IDLE_GRACE: Duration = Duration::from_secs(10);
/// An upstream connection that lasted this long resets the failure counter.
pub const HEALTHY_AFTER: Duration = Duration::from_secs(60);

fn lock<T>(m: &StdMutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Where a [`Source`] delivers its encoded frames (and its raw bytes, see [`Tap`]).
pub struct Sink {
    emit: Box<dyn FnMut(Frame) -> bool + Send>,
    tap: Option<Tap>,
}

impl Sink {
    pub fn new(emit: impl FnMut(Frame) -> bool + Send + 'static) -> Self {
        Self {
            emit: Box::new(emit),
            tap: None,
        }
    }

    /// Hands one frame over. `false` means nobody wants this stream any more: stop.
    pub fn send(&mut self, frame: Frame) -> bool {
        (self.emit)(frame)
    }

    /// Where the raw upstream bytes go. A sink made outside a hub (tests, benches) gets
    /// a tap that feeds nobody and always wants decoded audio.
    pub fn take_tap(&mut self) -> Tap {
        self.tap.take().unwrap_or_else(|| Tap {
            target: None,
            framer: Framer::new(),
            grace: Duration::ZERO,
            decode_until: None,
        })
    }
}

/// The raw side of an upstream connection: the bytes as they come off the network, cut
/// into whole MP3 frames for the web listeners, plus the decision whether decoding (for
/// the guilds) is needed at all.
pub struct Tap {
    target: Option<(Arc<Shared>, u64)>,
    framer: Framer,
    grace: Duration,
    /// Decoding stays on until then: a guild listened less than `grace` ago.
    decode_until: Option<Instant>,
}

impl Tap {
    /// Takes one network chunk. `None`: this connection is stale, stop. Otherwise
    /// whether the decoded stream is wanted: a guild listens, or did within the grace
    /// period (so a guild switching channels does not restart the decoder).
    pub fn push(&mut self, chunk: &[u8]) -> Option<bool> {
        let frames = self.framer.push(chunk);
        let Some((shared, epoch)) = &self.target else {
            return Some(true);
        };
        let (guilds, dropped, web) = {
            let mut state = lock(&shared.state);
            if state.epoch != *epoch {
                return None;
            }
            let dropped = state.tee.publish(frames);
            (!state.subs.is_empty(), dropped, state.tee.len())
        };
        if dropped > 0 {
            info!(
                dropped,
                web_listeners = web,
                "web listener too slow, disconnected"
            );
            shared.changed.notify_waiters();
        }
        let now = Instant::now();
        if guilds {
            self.decode_until = Some(now + self.grace);
        }
        Some(self.decode_until.is_some_and(|t| now < t))
    }

    /// The song now playing, already cleaned (`title::clean`); `None` when the station
    /// sends nothing usable. Read by `/acum`, the Live messages and `/api/now`, from memory.
    pub fn set_title(&mut self, title: Option<String>) {
        let Some((shared, epoch)) = &self.target else {
            return;
        };
        let mut state = lock(&shared.state);
        if state.epoch == *epoch {
            state.title = title.map(Arc::from);
        }
    }

    /// Bytes skipped without finding MP3 frames, since the last frame.
    pub fn unsynced(&self) -> usize {
        self.framer.unsynced()
    }
}

/// An upstream: connects to one mirror and streams until it ends or fails.
#[async_trait]
pub trait Source: Send + Sync + 'static {
    /// Returns when the stream is over; an endless radio stream ending is always a failure.
    async fn run(&self, mirror: usize, sink: Sink) -> Result<(), String>;

    /// How many mirrors there are to rotate through.
    fn mirrors(&self) -> usize {
        1
    }

    /// The mirror as the logs name it.
    fn describe(&self, mirror: usize) -> String {
        format!("mirror {mirror}")
    }
}

/// Tells an initial or catch-up burst (audio arriving faster than real time) from live
/// flow. Subscribers do not start playing during a burst, so they start at the live edge.
///
/// A token bucket: credit accrues a little faster than real time and every frame spends
/// its duration. Live flow keeps the credit positive; a burst drives it negative, and it
/// takes about a second of live flow to recover.
#[derive(Debug)]
pub struct Pace {
    credit: f64,
    last: Option<Instant>,
}

impl Default for Pace {
    fn default() -> Self {
        Self::new()
    }
}

impl Pace {
    const RATE: f64 = 1.25;
    const DEPTH: f64 = 0.5;
    const FLOOR: f64 = -0.25;
    const FRAME: f64 = FRAME_SAMPLES as f64 / SAMPLE_RATE as f64;

    /// A new connection starts in debt: it is a burst until proven live.
    pub fn new() -> Self {
        Self {
            credit: Self::FLOOR,
            last: None,
        }
    }

    /// Accounts for one frame arriving at `now`; `true` while bursting.
    pub fn on_frame(&mut self, now: Instant) -> bool {
        if let Some(last) = self.last {
            let gained = now.saturating_duration_since(last).as_secs_f64() * Self::RATE;
            self.credit = (self.credit + gained).min(Self::DEPTH);
        }
        self.last = Some(now);
        self.credit = (self.credit - Self::FRAME).max(Self::FLOOR);
        self.credit < 0.0
    }
}

struct SubTx {
    id: u64,
    tx: mpsc::Sender<Frame>,
    overflowed: Arc<AtomicBool>,
}

#[derive(Default)]
struct State {
    subs: Vec<SubTx>,
    /// Web player listeners (`/live`).
    tee: Tee,
    next_id: u64,
    running: bool,
    /// Bumped per upstream connection; frames from an older connection are ignored.
    epoch: u64,
    /// The current song (ICY metadata of the running connection), cleaned.
    title: Option<Arc<str>>,
}

struct Shared {
    state: StdMutex<State>,
    bursting: AtomicBool,
    changed: Notify,
}

impl Shared {
    /// Fans one frame out. Never blocks: a full subscriber is flagged and skipped.
    fn publish(&self, epoch: u64, frame: &Frame) -> bool {
        let mut state = lock(&self.state);
        if state.epoch != epoch {
            return false;
        }
        state
            .subs
            .retain(|sub| match sub.tx.try_send(frame.clone()) {
                Ok(()) => true,
                Err(TrySendError::Full(_)) => {
                    sub.overflowed.store(true, Ordering::Relaxed);
                    true
                }
                Err(TrySendError::Closed(_)) => false,
            });
        true
    }

    /// Everybody who keeps the upstream open: guilds and web listeners.
    fn count(&self) -> usize {
        let state = lock(&self.state);
        state.subs.len() + state.tee.len()
    }
}

/// What a subscriber has for the next 20 ms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pull {
    Audio(Frame),
    /// Nothing to play yet (filling the cushion, or the upstream has a gap).
    Silence,
    /// The hub gave up; the stream is over.
    Closed,
}

/// One guild's end of the hub. Dropping it unsubscribes.
pub struct Subscriber {
    id: u64,
    shared: Arc<Shared>,
    rx: mpsc::Receiver<Frame>,
    overflowed: Arc<AtomicBool>,
    queue: VecDeque<Frame>,
    playing: bool,
    closed: bool,
}

impl Subscriber {
    /// The next frame. Never blocks; call it once per 20 ms.
    pub fn pull(&mut self) -> Pull {
        if self.overflowed.swap(false, Ordering::Relaxed) {
            // We were too slow and lost frames: drop the stale audio, start again at live.
            while self.rx.try_recv().is_ok() {}
            self.queue.clear();
            self.playing = false;
        }
        loop {
            match self.rx.try_recv() {
                Ok(frame) => self.queue.push_back(frame),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.closed = true;
                    break;
                }
            }
        }
        if self.closed {
            return Pull::Closed;
        }
        if !self.playing {
            // Keep only the newest second, and wait for live flow before starting.
            while self.queue.len() > CUSHION_FRAMES {
                self.queue.pop_front();
            }
            if self.queue.len() < CUSHION_FRAMES || self.shared.bursting.load(Ordering::Relaxed) {
                return Pull::Silence;
            }
            self.playing = true;
        }
        if self.queue.len() > MAX_BUFFERED {
            let skip = self.queue.len() - CUSHION_FRAMES;
            self.queue.drain(..skip);
        }
        match self.queue.pop_front() {
            Some(frame) => Pull::Audio(frame),
            None => {
                self.playing = false;
                Pull::Silence
            }
        }
    }
}

impl Drop for Subscriber {
    fn drop(&mut self) {
        lock(&self.shared.state).subs.retain(|s| s.id != self.id);
        self.shared.changed.notify_waiters();
    }
}

/// One browser on `/live`: the station's MP3 as an HTTP response body. Starts with about
/// two seconds of recent audio on a frame boundary, then follows live. Ends when the hub
/// gives up, or drops it for lagging. Dropping it (the browser went away) leaves.
pub struct WebListener {
    id: u64,
    shared: Arc<Shared>,
    queue: Arc<Queue>,
}

impl futures_core::Stream for WebListener {
    type Item = Result<Bytes, std::convert::Infallible>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.queue.poll_pop(cx).map(|batch| batch.map(Ok))
    }
}

impl Drop for WebListener {
    fn drop(&mut self) {
        let (left, web) = {
            let mut state = lock(&self.shared.state);
            (state.tee.remove(self.id), state.tee.len())
        };
        self.shared.changed.notify_waiters();
        if left {
            info!(web_listeners = web, "web listener left");
        }
    }
}

/// Hub notifications for the player.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HubEvent {
    /// The upstream stayed down past the give-up threshold; every subscriber was closed.
    GaveUp,
}

pub struct Hub {
    shared: Arc<Shared>,
    source: Arc<dyn Source>,
    events: mpsc::UnboundedSender<HubEvent>,
    grace: Duration,
    mirror: AtomicUsize,
    /// After giving up, no new connection before this instant.
    dead_until: StdMutex<Option<tokio::time::Instant>>,
}

impl Hub {
    pub fn new(
        source: Arc<dyn Source>,
        grace: Duration,
    ) -> (Arc<Self>, mpsc::UnboundedReceiver<HubEvent>) {
        let (events, rx) = mpsc::unbounded_channel();
        let hub = Arc::new(Self {
            shared: Arc::new(Shared {
                state: StdMutex::default(),
                bursting: AtomicBool::new(false),
                changed: Notify::new(),
            }),
            source,
            events,
            grace,
            mirror: AtomicUsize::new(0),
            dead_until: StdMutex::new(None),
        });
        (hub, rx)
    }

    /// Adds a subscriber, starting the upstream if it is not running.
    /// Must be called from within the tokio runtime.
    pub fn subscribe(self: &Arc<Self>) -> Subscriber {
        let (tx, rx) = mpsc::channel(QUEUE_FRAMES);
        let overflowed = Arc::new(AtomicBool::new(false));
        let (id, start) = {
            let mut state = lock(&self.shared.state);
            let id = state.next_id;
            state.next_id += 1;
            state.subs.push(SubTx {
                id,
                tx,
                overflowed: overflowed.clone(),
            });
            (id, Self::mark_running(&mut state))
        };
        self.started(start);
        Subscriber {
            id,
            shared: self.shared.clone(),
            rx,
            overflowed,
            queue: VecDeque::new(),
            playing: false,
            closed: false,
        }
    }

    /// Adds a web listener unless `max` are already listening (`None`), starting the
    /// upstream if it is not running. Must be called from within the tokio runtime.
    pub fn listen(self: &Arc<Self>, max: usize) -> Option<WebListener> {
        let (id, queue, start, web) = {
            let mut state = lock(&self.shared.state);
            if state.tee.len() >= max {
                return None;
            }
            let (id, queue) = state.tee.add();
            let start = Self::mark_running(&mut state);
            (id, queue, start, state.tee.len())
        };
        self.started(start);
        info!(web_listeners = web, "web listener joined");
        Some(WebListener {
            id,
            shared: self.shared.clone(),
            queue,
        })
    }

    /// Browsers on `/live` right now.
    pub fn web_listeners(&self) -> usize {
        lock(&self.shared.state).tee.len()
    }

    /// The song playing now, from the running connection's metadata; `None` while nobody
    /// listens (no connection) or when the station sends nothing usable. Never connects.
    pub fn title(&self) -> Option<String> {
        let state = lock(&self.shared.state);
        state
            .running
            .then(|| state.title.as_deref().map(str::to_owned))
            .flatten()
    }

    /// Whether the upstream task has to be started (it was not running).
    fn mark_running(state: &mut State) -> bool {
        let start = !state.running;
        state.running = true;
        start
    }

    fn started(self: &Arc<Self>, start: bool) {
        if start {
            tokio::spawn(Arc::clone(self).supervise());
        }
        self.shared.changed.notify_waiters();
    }

    /// Current subscribers (playing guilds).
    #[cfg(test)]
    pub fn subscribers(&self) -> usize {
        lock(&self.shared.state).subs.len()
    }

    /// Whether the upstream task is alive (somebody listens, or did within the grace).
    pub fn running(&self) -> bool {
        lock(&self.shared.state).running
    }

    async fn supervise(self: Arc<Self>) {
        let first = self.source.describe(self.mirror.load(Ordering::Relaxed));
        info!(upstream = %first, "hub: first listener, opening the upstream");
        tokio::select! {
            () = self.wait_idle() => info!(upstream = %first, "hub: no listeners left, upstream closed"),
            () = self.run_upstream() => {}
        }
    }

    /// Returns once there has been no subscriber for the whole grace period.
    async fn wait_idle(&self) {
        loop {
            let changed = self.shared.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if self.shared.count() > 0 {
                changed.await;
                continue;
            }
            if tokio::time::timeout(self.grace, changed).await.is_err() {
                let mut state = lock(&self.shared.state);
                if state.subs.is_empty() && state.tee.is_empty() {
                    state.running = false;
                    state.epoch += 1;
                    state.title = None;
                    state.tee.forget_recent();
                    return;
                }
            }
        }
    }

    /// Connects, reconnects with backoff over the mirrors, and returns after giving up.
    /// A station given up on less than [`station::DEAD_FOR`] ago is not contacted again
    /// before that time is up, however many listeners ask for it meanwhile.
    async fn run_upstream(&self) {
        let dead_until = *lock(&self.dead_until);
        if let Some(until) = dead_until.filter(|t| *t > tokio::time::Instant::now()) {
            info!(upstream = %self.source.describe(self.mirror.load(Ordering::Relaxed)),
                wait = ?until.saturating_duration_since(tokio::time::Instant::now()),
                "hub: station gave up recently, waiting before reconnecting");
            tokio::time::sleep_until(until).await;
        }
        let mut failures = 0u32;
        loop {
            let mirror = self.mirror.load(Ordering::Relaxed);
            let epoch = {
                let mut state = lock(&self.shared.state);
                state.epoch += 1;
                state.title = None;
                state.tee.forget_recent();
                state.epoch
            };
            self.shared.bursting.store(true, Ordering::Relaxed);
            let shared = self.shared.clone();
            let mut pace = Pace::new();
            let mut sink = Sink::new(move |frame| {
                let bursting = pace.on_frame(Instant::now());
                shared.bursting.store(bursting, Ordering::Relaxed);
                shared.publish(epoch, &frame)
            });
            sink.tap = Some(Tap {
                target: Some((self.shared.clone(), epoch)),
                framer: Framer::new(),
                grace: self.grace,
                decode_until: None,
            });

            let url = self.source.describe(mirror);
            debug!(%url, "hub: connecting");
            let started = tokio::time::Instant::now();
            let result = self.source.run(mirror, sink).await;
            let healthy = started.elapsed() >= HEALTHY_AFTER;

            failures = station::failures_after(failures, healthy);
            let reason = result.err().unwrap_or_else(|| "stream ended".to_owned());
            self.mirror.store(
                (mirror + 1) % self.source.mirrors().max(1),
                Ordering::Relaxed,
            );
            if failures >= MAX_FAILURES {
                warn!(%url, failures, %reason, "hub: stream unavailable, giving up");
                *lock(&self.dead_until) = Some(tokio::time::Instant::now() + station::DEAD_FOR);
                let mut state = lock(&self.shared.state);
                state.subs.clear(); // closes every subscriber
                state.tee.close_all(); // ends every web listener's response
                state.running = false;
                state.epoch += 1;
                state.title = None;
                drop(state);
                let _ = self.events.send(HubEvent::GaveUp);
                return;
            }
            let delay = station::backoff(failures, crate::i18n::random());
            warn!(%url, failures, %reason, retry_in = ?delay, "hub: upstream lost, reconnecting");
            tokio::time::sleep(delay).await;
        }
    }
}

/// Where an Opus feed takes its next 20 ms frame from: a hub subscriber (the radio), or
/// a sound effect held in memory (`effects`).
pub trait Frames: Send + Sync + 'static {
    /// The next frame. Must not block: songbird's mixer calls it once per 20 ms.
    fn pull(&mut self) -> Pull;
}

impl Frames for Subscriber {
    fn pull(&mut self) -> Pull {
        Subscriber::pull(self)
    }
}

/// Symphonia "container" over [`Frames`]: one Opus packet per 20 ms, never blocking.
struct OpusFeed<F> {
    frames: F,
    track: Track,
    meta: MetadataLog,
    ts: u64,
}

fn opus_params() -> CodecParameters {
    let mut params = CodecParameters::new();
    params
        .for_codec(CODEC_TYPE_OPUS)
        .with_max_frames_per_packet(1)
        .with_sample_rate(SAMPLE_RATE)
        .with_time_base(TimeBase::new(1, SAMPLE_RATE))
        .with_sample_format(SampleFormat::F32);
    params
}

impl<F: Frames> FormatReader for OpusFeed<F> {
    fn try_new(_source: MediaSourceStream, _options: &FormatOptions) -> SymphResult<Self> {
        Err(SymphError::Unsupported(
            "the hub feed is not read from a byte stream",
        ))
    }

    fn cues(&self) -> &[Cue] {
        &[]
    }

    fn metadata(&mut self) -> Metadata<'_> {
        self.meta.metadata()
    }

    fn seek(&mut self, _mode: SeekMode, _to: SeekTo) -> SymphResult<SeekedTo> {
        Err(SymphError::SeekError(SeekErrorKind::Unseekable))
    }

    fn tracks(&self) -> &[Track] {
        std::slice::from_ref(&self.track)
    }

    fn next_packet(&mut self) -> SymphResult<Packet> {
        let ts = self.ts;
        let dur = FRAME_SAMPLES as u64;
        let packet = match self.frames.pull() {
            Pull::Audio(frame) => Packet::new_from_slice(0, ts, dur, &frame),
            Pull::Silence => Packet::new_from_slice(0, ts, dur, &SILENCE),
            Pull::Closed => {
                return Err(SymphError::IoError(
                    std::io::ErrorKind::UnexpectedEof.into(),
                ))
            }
        };
        self.ts += dur;
        Ok(packet)
    }

    fn into_inner(self: Box<Self>) -> MediaSourceStream {
        MediaSourceStream::new(Box::new(Cursor::new(Vec::new())), Default::default())
    }
}

/// A songbird input playing a subscriber. It is Opus-coded with 20 ms frames, so songbird
/// forwards the hub's frames as they are while the track is alone at volume 1.0, and
/// decodes and re-encodes them itself otherwise (`/volum`, or a sound effect on top).
pub fn input(sub: Subscriber) -> Result<Input, String> {
    opus_input(sub)
}

/// A songbird input over any source of 20 ms Opus frames (48 kHz stereo). The track
/// ends (`TrackEvent::End`) once the source returns [`Pull::Closed`].
pub fn opus_input(frames: impl Frames) -> Result<Input, String> {
    use songbird::input::codecs::{get_codec_registry, get_probe};

    let params = opus_params();
    let decoder = get_codec_registry()
        .make(&params, &DecoderOptions::default())
        .map_err(|e| format!("opus decoder: {e}"))?;
    // `Parsed` needs a `ProbedMetadata`, which only a probe can create: probe an empty
    // raw stream and keep its (empty) metadata.
    let mut header = b"SbirdRaw".to_vec();
    header.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    header.extend_from_slice(&2u32.to_le_bytes());
    header.resize(1024, 0);
    let stream = MediaSourceStream::new(Box::new(Cursor::new(header)), Default::default());
    let meta = get_probe()
        .format(
            &Hint::new(),
            stream,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .map_err(|e| format!("metadata probe: {e}"))?
        .metadata;
    let parsed = Parsed {
        format: Box::new(OpusFeed {
            frames,
            track: Track::new(0, params),
            meta: MetadataLog::default(),
            ts: 0,
        }),
        decoder,
        track_id: 0,
        meta,
        supports_backseek: false,
    };
    Ok(Input::Live(LiveInput::Parsed(parsed), None))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;

    /// A source that streams nothing and never ends; counts starts and drops.
    #[derive(Default)]
    struct Idle {
        started: AtomicU32,
        dropped: Arc<AtomicU32>,
    }

    struct OnDrop(Arc<AtomicU32>);
    impl Drop for OnDrop {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[async_trait]
    impl Source for Idle {
        async fn run(&self, _mirror: usize, _sink: Sink) -> Result<(), String> {
            self.started.fetch_add(1, Ordering::SeqCst);
            let _guard = OnDrop(self.dropped.clone());
            std::future::pending().await
        }
    }

    /// A source that fails after `lasts` on every mirror, recording which it tried.
    struct Failing {
        lasts: Duration,
        tried: StdMutex<Vec<usize>>,
    }

    #[async_trait]
    impl Source for Failing {
        async fn run(&self, mirror: usize, _sink: Sink) -> Result<(), String> {
            lock(&self.tried).push(mirror);
            tokio::time::sleep(self.lasts).await;
            Err("boom".to_owned())
        }

        fn mirrors(&self) -> usize {
            3
        }
    }

    fn frame(n: usize) -> Frame {
        Arc::from((n as u32).to_le_bytes().to_vec())
    }

    fn index(pull: &Pull) -> Option<usize> {
        match pull {
            Pull::Audio(f) => Some(u32::from_le_bytes([f[0], f[1], f[2], f[3]]) as usize),
            _ => None,
        }
    }

    /// A hub with an idle source, plus a function publishing test frames as live flow.
    fn test_hub() -> (Arc<Hub>, impl Fn(usize)) {
        let (hub, _events) = Hub::new(Arc::new(Idle::default()), IDLE_GRACE);
        let shared = hub.shared.clone();
        let publish = move |n: usize| {
            let epoch = lock(&shared.state).epoch;
            assert!(shared.publish(epoch, &frame(n)));
        };
        (hub, publish)
    }

    #[tokio::test]
    async fn slow_subscriber_does_not_stall_the_others() {
        let (hub, publish) = test_hub();
        let mut slow = hub.subscribe();
        let mut fast = hub.subscribe();
        tokio::task::yield_now().await;
        hub.shared.bursting.store(false, Ordering::Relaxed);

        // Ten seconds of audio; `slow` never reads, `fast` reads every frame.
        let mut heard = Vec::new();
        for n in 0..500 {
            publish(n); // returns at once even though `slow` is full
            heard.extend(index(&fast.pull()));
        }
        // `fast` waited for its one-second cushion, then got every frame in order.
        assert_eq!(heard.first(), Some(&0));
        assert_eq!(heard.len(), 500 - (CUSHION_FRAMES - 1));
        assert!(heard.windows(2).all(|w| w[1] == w[0] + 1), "gap for fast");

        // `slow` lost audio: it resynchronises and continues from live, not from history.
        assert_eq!(slow.pull(), Pull::Silence);
        for n in 500..560 {
            publish(n);
        }
        let first = index(&slow.pull()).expect("slow plays again");
        assert!(first >= 500, "slow resumed at {first}, expected live");
    }

    #[tokio::test]
    async fn late_subscriber_starts_live_with_a_cushion() {
        let (hub, publish) = test_hub();
        let mut early = hub.subscribe();
        tokio::task::yield_now().await;
        hub.shared.bursting.store(false, Ordering::Relaxed);
        for n in 0..200 {
            publish(n);
            early.pull();
        }

        let mut late = hub.subscribe();
        for n in 200..(200 + CUSHION_FRAMES - 1) {
            publish(n);
            assert_eq!(late.pull(), Pull::Silence, "still filling the cushion");
        }
        publish(200 + CUSHION_FRAMES - 1);
        // Starts with the first frame published after it subscribed, a second behind live.
        assert_eq!(index(&late.pull()), Some(200));
        assert_eq!(late.queue.len(), CUSHION_FRAMES - 1);
    }

    #[tokio::test]
    async fn a_burst_is_skipped_so_playback_starts_at_the_live_edge() {
        let (hub, publish) = test_hub();
        let mut sub = hub.subscribe();
        tokio::task::yield_now().await;
        // Upstream burst on connect: 5 s of audio at once, the reader polling meanwhile.
        hub.shared.bursting.store(true, Ordering::Relaxed);
        for n in 0..250 {
            publish(n);
            if n % 4 == 0 {
                assert_eq!(sub.pull(), Pull::Silence);
            }
        }
        hub.shared.bursting.store(false, Ordering::Relaxed);
        publish(250);
        assert_eq!(index(&sub.pull()), Some(251 - CUSHION_FRAMES));
    }

    #[tokio::test]
    async fn underrun_plays_silence_then_refills_the_cushion() {
        let (hub, publish) = test_hub();
        let mut sub = hub.subscribe();
        tokio::task::yield_now().await;
        hub.shared.bursting.store(false, Ordering::Relaxed);
        for n in 0..CUSHION_FRAMES {
            publish(n);
        }
        for n in 0..CUSHION_FRAMES {
            assert_eq!(index(&sub.pull()), Some(n));
        }
        assert_eq!(sub.pull(), Pull::Silence, "upstream gap");
        publish(1000);
        assert_eq!(sub.pull(), Pull::Silence, "refilling");
        for n in 1001..(1000 + CUSHION_FRAMES) {
            publish(n);
        }
        assert_eq!(index(&sub.pull()), Some(1000));
    }

    #[tokio::test]
    async fn drift_overflow_skips_ahead_to_the_cushion() {
        let (hub, publish) = test_hub();
        let mut sub = hub.subscribe();
        tokio::task::yield_now().await;
        hub.shared.bursting.store(false, Ordering::Relaxed);
        for n in 0..CUSHION_FRAMES {
            publish(n);
        }
        assert_eq!(index(&sub.pull()), Some(0));
        // The station runs fast: three frames arrive for every one played.
        let mut last = 0;
        let mut n = CUSHION_FRAMES;
        for _ in 0..200 {
            for _ in 0..3 {
                publish(n);
                n += 1;
            }
            let got = index(&sub.pull()).expect("audio");
            assert!(got > last, "went backwards");
            last = got;
            assert!(sub.queue.len() <= MAX_BUFFERED, "unbounded buffer");
        }
        assert!(last + MAX_BUFFERED + 3 >= n, "fell behind live");
    }

    #[test]
    fn pace_tells_bursts_from_live_flow() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut pace = Pace::new();
        // Connect burst: 5 s of audio within 250 ms.
        for n in 0..250u64 {
            assert!(pace.on_frame(at(n)), "burst frame {n}");
        }
        // Then live flow: one frame every 20 ms. Settles within about a second and stays.
        let mut settled_at = None;
        for n in 0..500u64 {
            let bursting = pace.on_frame(at(250 + 20 * n));
            match settled_at {
                None if !bursting => settled_at = Some(n),
                Some(_) => assert!(!bursting, "flapped at live frame {n}"),
                None => {}
            }
        }
        let settled = settled_at.expect("never settled");
        assert!((40..=60).contains(&settled), "settled after {settled}");
        // Network jitter (four frames at once every 80 ms) is still live...
        let t = 250 + 20 * 500;
        for k in 0..100u64 {
            for _ in 0..4 {
                assert!(!pace.on_frame(at(t + 80 * k)), "jitter clump {k}");
            }
        }
        // ...but a two-second stall followed by a catch-up flood is a burst again.
        let t = t + 80 * 100 + 2000;
        let flood: Vec<bool> = (0..100).map(|_| pace.on_frame(at(t))).collect();
        assert!(flood[99]);
    }

    #[tokio::test(start_paused = true)]
    async fn hub_stops_after_the_last_unsubscribe_and_restarts_on_demand() {
        let source = Arc::new(Idle::default());
        let (hub, _events) = Hub::new(source.clone(), IDLE_GRACE);
        assert!(!hub.running());

        let a = hub.subscribe();
        let b = hub.subscribe();
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(hub.running());
        assert_eq!(hub.subscribers(), 2);
        assert_eq!(source.started.load(Ordering::SeqCst), 1, "one upstream");

        // One listener left: still running, long after the grace period.
        drop(a);
        tokio::time::sleep(IDLE_GRACE * 3).await;
        assert!(hub.running());

        // Last one leaves and comes back within the grace period: upstream kept.
        drop(b);
        tokio::time::sleep(IDLE_GRACE / 2).await;
        let c = hub.subscribe();
        tokio::time::sleep(IDLE_GRACE * 2).await;
        assert!(hub.running());
        assert_eq!(source.started.load(Ordering::SeqCst), 1);

        // Gone for good: the upstream is closed after the grace period.
        drop(c);
        tokio::time::sleep(IDLE_GRACE - Duration::from_secs(1)).await;
        assert!(hub.running(), "inside the grace period");
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(!hub.running());
        assert_eq!(
            source.dropped.load(Ordering::SeqCst),
            1,
            "connection closed"
        );

        // The next listener opens it again.
        let _d = hub.subscribe();
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(hub.running());
        assert_eq!(source.started.load(Ordering::SeqCst), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn hub_rotates_mirrors_then_gives_up_and_closes_subscribers() {
        let source = Arc::new(Failing {
            lasts: Duration::from_millis(100),
            tried: StdMutex::default(),
        });
        let (hub, mut events) = Hub::new(source.clone(), IDLE_GRACE);
        let mut sub = hub.subscribe();
        let mut web = hub.listen(10).unwrap();
        let started = tokio::time::Instant::now();

        assert_eq!(events.recv().await, Some(HubEvent::GaveUp));
        assert_eq!(web_read(&mut web), None, "web response ended");
        assert_eq!(hub.web_listeners(), 0);
        // Five attempts over all mirrors, with a doubling backoff between them (2, 4, 8,
        // 16 s, each with up to 25% jitter either way).
        assert_eq!(*lock(&source.tried), [0, 1, 2, 0, 1]);
        let took = started.elapsed();
        assert!(
            took >= Duration::from_millis(22_500 + 500)
                && took <= Duration::from_millis(37_500 + 500),
            "{took:?}"
        );
        assert!(!hub.running());
        assert_eq!(hub.subscribers(), 0);
        assert_eq!(sub.pull(), Pull::Closed);

        // A listener asking again at once: the hub runs (silence) but leaves the dead
        // station alone for a minute before the next attempt.
        let _again = hub.subscribe();
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(hub.running());
        tokio::time::sleep(station::DEAD_FOR - Duration::from_secs(5)).await;
        assert_eq!(lock(&source.tried).len(), 5, "no attempt while it is dead");
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert_eq!(lock(&source.tried).len(), 6, "tried again after a minute");
        assert_eq!(lock(&source.tried)[5], 2, "on the next mirror");
    }

    #[tokio::test(start_paused = true)]
    async fn hub_keeps_reconnecting_while_connections_stay_healthy() {
        let source = Arc::new(Failing {
            lasts: HEALTHY_AFTER + Duration::from_secs(1),
            tried: StdMutex::default(),
        });
        let (hub, mut events) = Hub::new(source.clone(), IDLE_GRACE);
        let mut sub = hub.subscribe();
        tokio::time::sleep(Duration::from_secs(20 * 60)).await;
        assert!(hub.running());
        assert!(events.try_recv().is_err(), "must not give up");
        assert!(lock(&source.tried).len() > 10);
        assert_eq!(sub.pull(), Pull::Silence, "a gap, not an ended track");
    }

    /// A source that hands its tap to the test and then waits forever.
    #[derive(Default)]
    struct Tapped(StdMutex<Option<Tap>>);

    #[async_trait]
    impl Source for Tapped {
        async fn run(&self, _mirror: usize, mut sink: Sink) -> Result<(), String> {
            *lock(&self.0) = Some(sink.take_tap());
            std::future::pending().await
        }
    }

    /// Everything a web listener has queued right now; `None` once its response ended.
    fn web_read(listener: &mut WebListener) -> Option<Vec<u8>> {
        use futures_core::Stream;
        let mut cx = Context::from_waker(std::task::Waker::noop());
        let mut got = Vec::new();
        loop {
            match Pin::new(&mut *listener).poll_next(&mut cx) {
                Poll::Ready(Some(Ok(b))) => got.extend_from_slice(&b),
                Poll::Ready(None) => return None,
                Poll::Pending => return Some(got),
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn web_listeners_keep_the_upstream_open_up_to_the_cap() {
        let source = Arc::new(Idle::default());
        let (hub, _events) = Hub::new(source.clone(), IDLE_GRACE);
        let a = hub.listen(2).expect("room");
        let b = hub.listen(2).expect("room");
        assert!(hub.listen(2).is_none(), "over the cap");
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(hub.running());
        assert_eq!((hub.web_listeners(), hub.subscribers()), (2, 0));
        assert_eq!(source.started.load(Ordering::SeqCst), 1, "one upstream");

        // A guild and the web share the one connection.
        let guild = hub.subscribe();
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(source.started.load(Ordering::SeqCst), 1);
        drop(guild);
        drop(a);
        assert!(hub.listen(2).is_some(), "room again");
        tokio::time::sleep(IDLE_GRACE * 3).await;
        assert!(hub.running(), "a web listener alone keeps it open");
        assert_eq!(hub.web_listeners(), 1);

        drop(b);
        tokio::time::sleep(IDLE_GRACE + Duration::from_secs(1)).await;
        assert!(!hub.running(), "nobody left anywhere");
        assert_eq!(source.dropped.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn the_tap_feeds_whole_frames_and_decodes_only_for_guilds() {
        use crate::mp3::{test_frame, Header};
        let grace = Duration::from_millis(300);
        let source = Arc::new(Tapped::default());
        let (hub, _events) = Hub::new(source.clone(), grace);
        let mut web = hub.listen(10).unwrap();
        let mut tap = loop {
            tokio::task::yield_now().await;
            if let Some(tap) = lock(&source.0).take() {
                break tap;
            }
        };

        // Half a frame from before the connection, then 40 frames in odd pieces.
        let mut bytes = test_frame(false, 9)[100..].to_vec();
        for i in 0..40u8 {
            bytes.extend_from_slice(&test_frame(i % 2 == 0, i));
        }
        for piece in bytes.chunks(700) {
            assert_eq!(tap.push(piece), Some(false), "web only: no decoding");
        }
        let got = web_read(&mut web).expect("still open");
        // From the first whole frame on; the last one waits for the next header.
        assert_eq!(got.len(), (418 + 417) * 20 - 417);
        let mut pos = 0;
        while pos < got.len() {
            let h = Header::parse(&got[pos..]).expect("frame boundary");
            pos += h.len;
        }
        assert_eq!(pos, got.len(), "whole frames only");

        // A guild arrives: decoding is wanted, and stays wanted for the grace period
        // after it left (a guild moving channels).
        let guild = hub.subscribe();
        assert_eq!(tap.push(&test_frame(false, 0)), Some(true));
        drop(guild);
        assert_eq!(tap.push(&test_frame(false, 0)), Some(true));
        tokio::time::sleep(grace + Duration::from_millis(50)).await;
        assert_eq!(tap.push(&test_frame(false, 0)), Some(false));

        // The song comes from the connection's metadata and is read from memory.
        assert_eq!(hub.title(), None);
        tap.set_title(Some("Nicolae Guta - Anii mei".to_owned()));
        assert_eq!(hub.title().as_deref(), Some("Nicolae Guta - Anii mei"));
        tap.set_title(None);
        assert_eq!(hub.title(), None, "a jingle clears it");
        tap.set_title(Some("A - B".to_owned()));

        // Nobody left: the upstream stops, the song is forgotten and this connection's
        // tap is stale.
        drop(web);
        tokio::time::sleep(grace * 2).await;
        assert!(!hub.running());
        assert_eq!(hub.title(), None);
        tap.set_title(Some("C - D".to_owned()));
        assert_eq!(hub.title(), None, "a stale connection cannot set it");
        assert_eq!(tap.push(&test_frame(false, 0)), None);
    }

    #[tokio::test]
    async fn songbird_input_reads_frames_without_blocking() {
        let (hub, publish) = test_hub();
        let sub = hub.subscribe();
        tokio::task::yield_now().await;
        hub.shared.bursting.store(false, Ordering::Relaxed);
        let Input::Live(LiveInput::Parsed(mut parsed), None) = input(sub).unwrap() else {
            panic!("not a parsed live input");
        };
        assert_eq!(parsed.decoder.codec_params().codec, CODEC_TYPE_OPUS);
        assert_eq!(parsed.track_id, 0);

        // Nothing published: silence frames, immediately.
        let packet = parsed.format.next_packet().unwrap();
        assert_eq!(packet.buf(), &SILENCE[..]);
        assert_eq!((packet.ts(), packet.dur()), (0, 960));
        parsed.decoder.decode(&packet).unwrap();

        for n in 0..CUSHION_FRAMES {
            publish(n);
        }
        let packet = parsed.format.next_packet().unwrap();
        assert_eq!(packet.buf(), &0u32.to_le_bytes());
        assert_eq!(packet.ts(), 960);

        // Hub gives up: the track ends.
        lock(&hub.shared.state).subs.clear();
        assert!(parsed.format.next_packet().is_err());
    }
}

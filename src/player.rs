//! Per-guild playback sessions: join, play the shared hub stream, the Live message,
//! volume, dedications, auto-leave and resuming after a restart. The upstream connection
//! itself (mirrors, reconnects) lives in `hub`.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serenity::all::{
    Cache, ChannelId, ChannelType, Colour, Context, CreateAllowedMentions, CreateEmbed,
    CreateEmbedFooter, CreateMessage, EditMessage, GuildId, Http, MessageId, Permissions, UserId,
};
use serenity::async_trait;
use songbird::driver::Bitrate;
use songbird::events::{Event, EventContext, EventHandler as VoiceEventHandler, TrackEvent};
use songbird::tracks::{Track, TrackHandle};
use songbird::{CoreEvent, Songbird};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::sync::{Mutex, MutexGuard};
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};

use crate::config::Config;
use crate::db::Db;
use crate::dedication::{self, Board, Dedication, Limited, Sent};
use crate::effects::{self, Cooldowns, Effect, Effects, Refusal, Request};
use crate::hub::{self, HubEvent};
use crate::i18n::{self, Key};
use crate::radios::Radios;
use crate::state::{Playing, Store};
use crate::station::{self, MAX_FAILURES};
use crate::voice::{self, AutoLeave, MuteTimer, Occupant, Resume};
use crate::web::Stats;

/// Interval of the per-guild housekeeping tick (song from memory, line rotation).
const POLL_EVERY: Duration = Duration::from_secs(15);
/// Playback time after which a guild's track failure counter is reset.
const HEALTHY_AFTER: Duration = hub::HEALTHY_AFTER;
/// Per-guild cooldown for /radio and /stop.
pub const COMMAND_COOLDOWN: Duration = Duration::from_secs(3);
/// How long one house "dedication" joke stays in the Live message. Together with the
/// dedication slot this keeps message edits to one every few minutes per guild.
pub const JOKE_EVERY: Duration = Duration::from_secs(300);
/// After an effect's length plus this, its end is assumed even without songbird's event
/// (covers the pacer's delay and a slow start).
const EFFECT_GRACE: Duration = Duration::from_secs(2);

/// Shared HTTP client for the stations' streams.
/// No total timeout (streams are endless); a read timeout catches stalled streams.
pub fn http_client() -> reqwest::Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(concat!("DaVinciFM/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(Duration::from_secs(30))
        .build()
}

/// One active radio session in a guild.
pub struct Session {
    id: u64,
    /// For work started by a timer or the hub rather than by a gateway event.
    ctx: Context,
    pub voice_channel: ChannelId,
    text_channel: ChannelId,
    can_post: bool,
    message_id: Option<MessageId>,
    /// Index of the station played (stations.txt order).
    station: usize,
    pub song: Option<String>,
    track: Option<TrackHandle>,
    failures: u32,
    attempt: u64,
    /// Which house joke line is up, and since when.
    joke: usize,
    joke_since: Instant,
    dedications: dedication::Queue,
    poller: Option<JoinHandle<()>>,
    leave_timer: Option<JoinHandle<()>>,
    mute_timer: Option<JoinHandle<()>>,
    /// The sound effect playing over the radio, if any (one at a time).
    effect: Option<PlayingEffect>,
}

/// A sound effect on a guild's call: a second songbird track next to the radio.
struct PlayingEffect {
    /// Tells this effect's end events from those of an earlier one.
    seq: u64,
    track: TrackHandle,
    /// The station-switch jingle rather than an `/efect` clip: its end starts no cooldown.
    jingle: bool,
}

#[derive(Default)]
pub struct Slot {
    pub session: Option<Session>,
}

#[derive(Debug)]
pub enum PlayError {
    AtCapacity,
    Join,
}

#[derive(Debug, PartialEq, Eq)]
pub enum PlayOutcome {
    /// Joined and started streaming.
    Started,
    /// Was already playing elsewhere in the guild; moved to the caller's channel.
    Moved,
    /// Was already playing in the caller's channel.
    AlreadyPlaying,
}

/// What `/radio` did: how it joined, and on which station.
#[derive(Debug, PartialEq, Eq)]
pub struct Played {
    pub outcome: PlayOutcome,
    /// Index of the station playing now.
    pub station: usize,
    /// It was playing another station a moment ago (`/radio cumetrie:` while playing).
    pub switched: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum VolumeOutcome {
    /// Applied to the playing track.
    Applied,
    /// Nothing is playing: remembered for next time.
    Stored,
    /// The caller is not in the bot's voice channel.
    NotInChannel(ChannelId),
}

#[derive(Debug, PartialEq, Eq)]
pub enum DedicateOutcome {
    /// On screen now.
    Shown,
    /// Waiting behind this many.
    Queued(usize),
    NotPlaying,
    NotInChannel(ChannelId),
    QueueFull,
    Limited(Limited),
}

#[derive(Debug, PartialEq, Eq)]
pub enum EffectOutcome {
    /// Playing now; the label of the effect.
    Started(String),
    Refused(Refusal),
    /// Not in the manifest.
    Unknown,
    /// Songbird would not take the track.
    Failed,
}

/// What `/acum` shows.
pub struct NowInfo {
    /// The station's name (from stations.txt).
    pub station: String,
    pub song: Option<String>,
    pub volume: u16,
}

/// What happens to a session's state and message when it ends.
#[derive(Clone, Copy, PartialEq, Eq)]
enum End {
    /// Really over: delete the Live message, forget the session.
    Over,
    /// Over, but the Live message stays (it now says why).
    OverKeepMessage,
    /// The process is restarting: delete the message, remember the session to resume it.
    Restart,
    /// The bot is no longer in the guild: touch nothing there.
    Removed,
}

pub struct Player {
    songbird: Arc<Songbird>,
    /// Every station's hub; a guild plays one of them.
    radios: Arc<Radios>,
    store: Arc<Store>,
    board: Arc<Board>,
    /// Dedication history (disabled when the database could not be opened).
    db: Arc<Db>,
    stats: Arc<Stats>,
    auto_leave: Duration,
    muted_leave: Duration,
    max_active: usize,
    opus_bitrate: u32,
    slots: StdMutex<HashMap<GuildId, Arc<Mutex<Slot>>>>,
    cooldowns: StdMutex<HashMap<GuildId, Instant>>,
    /// Where each session plays, for listener counts without taking session locks.
    channels: StdMutex<HashMap<GuildId, ChannelId>>,
    /// Guilds already offered a resume in this process.
    resumed: StdMutex<HashSet<GuildId>>,
    /// Last variant used per guild and message, so lines do not repeat back to back.
    last_lines: StdMutex<HashMap<(GuildId, Key), usize>>,
    cache: OnceLock<Arc<Cache>>,
    next_id: AtomicU64,
    /// Sound effects loaded at startup (`EFFECTS_DIR`).
    effects: Arc<Effects>,
    /// When each guild and user may have the next effect.
    effect_cooldowns: StdMutex<Cooldowns>,
    effect_seq: AtomicU64,
}

fn lock_std<T>(m: &StdMutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

impl Player {
    // One shared handle per subsystem; a builder would add nothing.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        songbird: Arc<Songbird>,
        radios: Arc<Radios>,
        store: Arc<Store>,
        board: Arc<Board>,
        db: Arc<Db>,
        stats: Arc<Stats>,
        effects: Arc<Effects>,
        config: &Config,
    ) -> Self {
        Self {
            songbird,
            radios,
            store,
            board,
            db,
            stats,
            auto_leave: config.auto_leave,
            muted_leave: config.muted_leave,
            max_active: config.max_active_guilds,
            opus_bitrate: config.opus.bitrate,
            slots: StdMutex::default(),
            cooldowns: StdMutex::default(),
            channels: StdMutex::default(),
            resumed: StdMutex::default(),
            last_lines: StdMutex::default(),
            cache: OnceLock::new(),
            next_id: AtomicU64::new(1),
            effects,
            effect_cooldowns: StdMutex::new(Cooldowns::new(config.effect_limits)),
            effect_seq: AtomicU64::new(1),
        }
    }

    pub fn effects(&self) -> &Arc<Effects> {
        &self.effects
    }

    /// Gives the player the gateway cache (listener counts for the website).
    pub fn set_cache(&self, cache: &Arc<Cache>) {
        let _ = self.cache.set(Arc::clone(cache));
    }

    pub fn board(&self) -> &Arc<Board> {
        &self.board
    }

    pub fn store(&self) -> &Arc<Store> {
        &self.store
    }

    pub fn db(&self) -> &Arc<Db> {
        &self.db
    }

    /// Reacts to station `station`'s hub notifications for as long as the hub lives.
    pub fn watch_hub(self: &Arc<Self>, station: usize, mut events: UnboundedReceiver<HubEvent>) {
        let player = Arc::clone(self);
        tokio::spawn(async move {
            while let Some(event) = events.recv().await {
                match event {
                    HubEvent::GaveUp => player.on_hub_gave_up(station).await,
                }
            }
        });
    }

    /// The station's upstream is down for good: tell every guild playing it and leave.
    async fn on_hub_gave_up(&self, station: usize) {
        let slots: Vec<(GuildId, Arc<Mutex<Slot>>)> = lock_std(&self.slots)
            .iter()
            .map(|(g, s)| (*g, Arc::clone(s)))
            .collect();
        for (guild_id, slot) in slots {
            let mut slot = slot.lock().await;
            if slot.session.as_ref().is_none_or(|s| s.station != station) {
                continue;
            }
            if let Some(mut session) = self.take(guild_id, &mut slot) {
                let id = &self.radios.get(station).station.id;
                warn!(%guild_id, station = %id, "stream unavailable, leaving");
                let http = session.ctx.http.clone();
                self.show_unavailable(&http, guild_id, &mut session).await;
                self.teardown(&http, guild_id, session, End::OverKeepMessage)
                    .await;
            }
        }
    }

    fn slot(&self, guild_id: GuildId) -> Arc<Mutex<Slot>> {
        lock_std(&self.slots).entry(guild_id).or_default().clone()
    }

    pub fn playing(&self) -> usize {
        self.stats.playing.load(Ordering::Relaxed)
    }

    /// Non-bot members currently in the bot's voice channels (from the gateway cache).
    pub fn listeners(&self) -> usize {
        let Some(cache) = self.cache.get() else {
            return 0;
        };
        let channels: Vec<(GuildId, ChannelId)> = lock_std(&self.channels)
            .iter()
            .map(|(g, c)| (*g, *c))
            .collect();
        channels
            .into_iter()
            .filter_map(|(g, c)| humans_in(cache, g, c))
            .sum()
    }

    /// A variant of `key` for `guild_id`, never the one used there last time.
    pub fn line(&self, guild_id: GuildId, key: Key, args: &[(&str, &str)]) -> String {
        let mut last = lock_std(&self.last_lines);
        let prev = last.get(&(guild_id, key)).copied();
        let (idx, text) = i18n::say_other(key, prev, args);
        last.insert((guild_id, key), idx);
        text
    }

    /// Returns the remaining cooldown, or records this command and returns `None`.
    pub fn check_cooldown(&self, guild_id: GuildId) -> Option<Duration> {
        let now = Instant::now();
        let mut map = lock_std(&self.cooldowns);
        let remaining =
            voice::cooldown_remaining(map.get(&guild_id).copied(), now, COMMAND_COOLDOWN);
        if remaining.is_none() {
            map.insert(guild_id, now);
            // Keep the map small on long-running bots.
            if map.len() > 1024 {
                map.retain(|_, t| now.saturating_duration_since(*t) < COMMAND_COOLDOWN);
            }
        }
        remaining
    }

    fn install(&self, guild_id: GuildId, slot: &mut Slot, session: Session) {
        lock_std(&self.channels).insert(guild_id, session.voice_channel);
        if slot.session.is_none() {
            let n = self.stats.playing.fetch_add(1, Ordering::Relaxed) + 1;
            info!(playing = n, "active voice connections changed");
        }
        slot.session = Some(session);
    }

    fn take(&self, guild_id: GuildId, slot: &mut Slot) -> Option<Session> {
        let s = slot.session.take();
        if s.is_some() {
            lock_std(&self.channels).remove(&guild_id);
            let n = self
                .stats
                .playing
                .fetch_sub(1, Ordering::Relaxed)
                .saturating_sub(1);
            info!(playing = n, "active voice connections changed");
        }
        s
    }

    /// Every station and its hub.
    pub fn radios(&self) -> &Radios {
        &self.radios
    }

    fn remember(&self, guild_id: GuildId, session: &Session) {
        lock_std(&self.channels).insert(guild_id, session.voice_channel);
        self.store.set_playing(
            guild_id.get(),
            Playing {
                voice_channel: session.voice_channel.get(),
                text_channel: session.text_channel.get(),
            },
        );
        let id = &self.radios.get(session.station).station.id;
        if self.store.station(guild_id.get()).as_ref() != Some(id) {
            self.store.set_station(guild_id.get(), id);
        }
    }

    /// For /acum: `None` when nothing is playing here.
    pub async fn now(&self, guild_id: GuildId) -> Option<NowInfo> {
        let slot = self.slot(guild_id);
        let slot = slot.lock().await;
        slot.session.as_ref().map(|s| NowInfo {
            station: self.radios.get(s.station).station.name.clone(),
            song: self.radios.get(s.station).hub.title(),
            volume: self.store.volume(guild_id.get()),
        })
    }

    /// Start playing, or move to the caller's channel if already playing in this guild.
    /// `station`: the one asked for (`/radio cumetrie:`); `None` keeps the one playing,
    /// else the guild's last choice, else the default. Asking for another station while
    /// playing switches to it without leaving the voice channel.
    pub async fn play(
        self: &Arc<Self>,
        ctx: &Context,
        guild_id: GuildId,
        voice_channel: ChannelId,
        text_channel: ChannelId,
        can_post: bool,
        station: Option<usize>,
    ) -> Result<Played, PlayError> {
        let slot_arc = self.slot(guild_id);
        let mut slot = slot_arc.lock().await;

        if slot.session.is_none() && self.max_active > 0 && self.playing() >= self.max_active {
            return Err(PlayError::AtCapacity);
        }
        let saved = self
            .store
            .station(guild_id.get())
            .and_then(|id| self.radios.find(&id));
        let station = choose_station(
            station,
            slot.session.as_ref().map(|s| s.station),
            saved,
            self.radios.default_index(),
        );

        let in_same_channel = slot
            .session
            .as_ref()
            .is_some_and(|s| s.voice_channel == voice_channel)
            && self.songbird.get(guild_id).is_some();

        if !in_same_channel {
            if let Err(e) = self.songbird.join(guild_id, voice_channel).await {
                warn!(%guild_id, %voice_channel, error = %e, "voice join failed");
                if let Some(old) = self.take(guild_id, &mut slot) {
                    self.teardown(&ctx.http, guild_id, old, End::Over).await;
                } else {
                    let _ = self.songbird.remove(guild_id).await;
                    self.store.clear_playing(guild_id.get());
                }
                return Err(PlayError::Join);
            }
            if let Some(call) = self.songbird.get(guild_id) {
                let mut call = call.lock().await;
                if let Err(e) = call.deafen(true).await {
                    debug!(%guild_id, error = %e, "self-deafen failed");
                }
                // Only used when songbird has to re-encode (volume other than 100%).
                call.set_bitrate(Bitrate::Bits(self.opus_bitrate as i32));
            }
        }

        if let Some(session) = slot.session.as_mut() {
            // Already streaming: keep the stream (or switch station), follow the caller.
            session.voice_channel = voice_channel;
            let switched = session.station != station;
            if switched {
                let from = &self.radios.get(session.station).station.id;
                let to = &self.radios.get(station).station.id;
                info!(%guild_id, %from, %to, "switching station");
                session.station = station;
                session.song = self.radios.get(station).hub.title();
                session.failures = 0;
                // The old station's hub closes its connection after its grace period
                // unless somebody else listens to it.
                self.start_stream(ctx, guild_id, session).await;
                // "Cumetrie schimbată" over the new station, once its track is in place.
                let g = guild_id.get();
                if effects::jingle_wanted(
                    switched,
                    self.effects.jingle().is_some(),
                    self.store.effects(g),
                    self.store.jingle(g),
                ) {
                    self.play_jingle(guild_id, session).await;
                }
            }
            if session.text_channel != text_channel && can_post {
                if let Some(old) = session.message_id.take() {
                    delete_message(&ctx.http, guild_id, session.text_channel, old).await;
                }
                session.text_channel = text_channel;
                session.can_post = true;
                self.show_message(&ctx.http, guild_id, session).await;
            } else if switched {
                self.show_message(&ctx.http, guild_id, session).await;
            }
            self.remember(guild_id, session);
            self.evaluate_auto_leave(ctx, guild_id, session);
            let outcome = if in_same_channel {
                PlayOutcome::AlreadyPlaying
            } else {
                PlayOutcome::Moved
            };
            info!(%guild_id, %voice_channel, ?outcome, switched, "radio requested while playing");
            return Ok(Played {
                outcome,
                station,
                switched,
            });
        }

        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        if let Some(call) = self.songbird.get(guild_id) {
            call.lock().await.add_global_event(
                Event::Core(CoreEvent::DriverDisconnect),
                DriverLost {
                    player: Arc::clone(self),
                    ctx: ctx.clone(),
                    guild_id,
                    session_id: id,
                },
            );
        }
        let mut session = Session {
            id,
            ctx: ctx.clone(),
            voice_channel,
            text_channel,
            can_post,
            message_id: None,
            station,
            song: None,
            track: None,
            failures: 0,
            attempt: 0,
            joke: i18n::pick_other(Key::JokeDedication.pool().len(), None, i18n::random()),
            joke_since: Instant::now(),
            dedications: dedication::Queue::default(),
            poller: None,
            leave_timer: None,
            mute_timer: None,
            effect: None,
        };
        info!(%guild_id, %voice_channel, station = %self.radios.get(station).station.id, "starting radio");
        self.start_stream(ctx, guild_id, &mut session).await;
        self.show_message(&ctx.http, guild_id, &mut session).await;
        session.poller = Some(tokio::spawn(poll_loop(
            Arc::clone(self),
            ctx.clone(),
            guild_id,
            id,
        )));
        self.evaluate_auto_leave(ctx, guild_id, &mut session);
        let muted = bot_server_muted(&ctx.cache, guild_id);
        self.evaluate_mute(guild_id, &mut session, muted);
        self.remember(guild_id, &session);
        self.install(guild_id, &mut slot, session);
        Ok(Played {
            outcome: PlayOutcome::Started,
            station,
            switched: false,
        })
    }

    /// Stop and leave. Returns false if nothing was playing.
    pub async fn stop(&self, http: &Http, guild_id: GuildId) -> bool {
        let slot = self.slot(guild_id);
        let mut slot = slot.lock().await;
        match self.take(guild_id, &mut slot) {
            Some(session) => {
                info!(%guild_id, "stopped by command");
                self.teardown(http, guild_id, session, End::Over).await;
                true
            }
            None => {
                // Not tracked, but songbird might still hold a stale call.
                let _ = self.songbird.remove(guild_id).await;
                self.store.clear_playing(guild_id.get());
                false
            }
        }
    }

    /// Bot was removed from the guild: drop all state without touching its channels.
    pub async fn forget_guild(&self, http: &Http, guild_id: GuildId) {
        let slot = self.slot(guild_id);
        {
            let mut slot = slot.lock().await;
            if let Some(session) = self.take(guild_id, &mut slot) {
                info!(%guild_id, "guild removed, cleaning up");
                self.teardown(http, guild_id, session, End::Removed).await;
            }
        }
        lock_std(&self.slots).remove(&guild_id);
        lock_std(&self.cooldowns).remove(&guild_id);
        lock_std(&self.last_lines).retain(|(g, _), _| *g != guild_id);
        self.store.remove_guild(guild_id.get());
        self.board.hide_guild(guild_id.get());
        self.db.delete_guild(guild_id.get());
    }

    /// Leave everywhere and delete Live messages (graceful shutdown). The sessions stay
    /// in the state file, so the next start resumes them.
    pub async fn shutdown(&self, http: &Http) {
        let slots: Vec<(GuildId, Arc<Mutex<Slot>>)> = lock_std(&self.slots)
            .iter()
            .map(|(g, s)| (*g, Arc::clone(s)))
            .collect();
        for (guild_id, slot) in slots {
            let Ok(mut slot) = tokio::time::timeout(Duration::from_secs(5), slot.lock()).await
            else {
                warn!(%guild_id, "shutdown: guild busy, skipping");
                continue;
            };
            if let Some(session) = self.take(guild_id, &mut slot) {
                self.teardown(http, guild_id, session, End::Restart).await;
            }
        }
    }

    /// Abort background tasks, leave voice, and settle the message and the saved state.
    async fn teardown(&self, http: &Http, guild_id: GuildId, mut session: Session, end: End) {
        for task in [
            session.poller.take(),
            session.leave_timer.take(),
            session.mute_timer.take(),
        ]
        .into_iter()
        .flatten()
        {
            task.abort();
        }
        if end != End::Restart {
            self.store.clear_playing(guild_id.get());
        }
        if let Err(e) = self.songbird.remove(guild_id).await {
            debug!(%guild_id, error = %e, "songbird remove");
        }
        if matches!(end, End::Over | End::Restart) {
            if let Some(id) = session.message_id.take() {
                delete_message(http, guild_id, session.text_channel, id).await;
            }
        }
    }

    /// Says why the bot is leaving, in the channel where `/radio` was used.
    /// Without permission to post there it leaves silently.
    async fn say_goodbye(&self, http: &Http, guild_id: GuildId, session: &Session, key: Key) {
        if !session.can_post {
            return;
        }
        let text = self.line(guild_id, key, &[]);
        if let Err(e) = session
            .text_channel
            .send_message(
                http,
                CreateMessage::new()
                    .content(text)
                    .allowed_mentions(CreateAllowedMentions::new()),
            )
            .await
        {
            debug!(%guild_id, error = %e, "cannot post the goodbye line");
        }
    }

    /// Play the hub stream on the guild's call, replacing any previous track.
    async fn start_stream(
        self: &Arc<Self>,
        ctx: &Context,
        guild_id: GuildId,
        session: &mut Session,
    ) {
        session.attempt += 1;
        let Some(call) = self.songbird.get(guild_id) else {
            warn!(%guild_id, "no voice call to play on");
            return;
        };
        let hub = &self.radios.get(session.station).hub;
        let input = match hub::input(hub.subscribe()) {
            Ok(input) => input,
            Err(e) => {
                warn!(%guild_id, error = %e, "cannot build the hub input");
                return;
            }
        };
        // At exactly 1.0 songbird forwards the hub's Opus frames untouched.
        let volume = voice::volume_factor(self.store.volume(guild_id.get()));
        let handle = call
            .lock()
            .await
            .play_only(Track::from(input).volume(volume));
        debug!(%guild_id, attempt = session.attempt, "track started");

        let ended = StreamEnded {
            player: Arc::clone(self),
            ctx: ctx.clone(),
            guild_id,
            session_id: session.id,
            attempt: session.attempt,
        };
        let healthy = StreamHealthy {
            player: Arc::clone(self),
            guild_id,
            session_id: session.id,
            attempt: session.attempt,
        };
        let results = [
            handle.add_event(Event::Track(TrackEvent::End), ended.clone()),
            handle.add_event(Event::Track(TrackEvent::Error), ended),
            handle.add_event(Event::Delayed(HEALTHY_AFTER), healthy),
        ];
        if results.iter().any(Result::is_err) {
            warn!(%guild_id, "could not attach track events");
        }
        session.track = Some(handle);
    }

    async fn on_stream_ended(
        self: Arc<Self>,
        ctx: Context,
        guild_id: GuildId,
        session_id: u64,
        attempt: u64,
    ) {
        let slot_arc = self.slot(guild_id);
        let mut slot = slot_arc.lock().await;
        let Some(session) = slot.session.as_mut() else {
            return;
        };
        if session.id != session_id || session.attempt != attempt {
            return; // stale track (replaced, or End after Error)
        }
        // Invalidate this attempt so a second event for the same track is ignored.
        session.attempt += 1;
        session.failures += 1;
        if session.failures >= MAX_FAILURES {
            warn!(%guild_id, failures = session.failures, "track keeps ending, giving up");
            if let Some(mut session) = self.take(guild_id, &mut slot) {
                self.show_unavailable(&ctx.http, guild_id, &mut session)
                    .await;
                self.teardown(&ctx.http, guild_id, session, End::OverKeepMessage)
                    .await;
            }
            return;
        }
        let delay = station::backoff(session.failures, i18n::random());
        let expected = session.attempt;
        warn!(%guild_id, failures = session.failures, retry_in = ?delay, "track ended, restarting it");
        drop(slot);

        let player = Arc::clone(&self);
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            let slot_arc = player.slot(guild_id);
            let mut slot = slot_arc.lock().await;
            if let Some(session) = slot.session.as_mut() {
                if session.id == session_id && session.attempt == expected {
                    player.start_stream(&ctx, guild_id, session).await;
                }
            }
        });
    }

    async fn on_stream_healthy(&self, guild_id: GuildId, session_id: u64, attempt: u64) {
        let slot = self.slot(guild_id);
        let mut slot = slot.lock().await;
        if let Some(s) = slot.session.as_mut() {
            if s.id == session_id && s.attempt == attempt && s.failures > 0 {
                debug!(%guild_id, "stream healthy, failure count reset");
                s.failures = 0;
            }
        }
    }

    async fn on_driver_lost(&self, http: &Http, guild_id: GuildId, session_id: u64) {
        let slot = self.slot(guild_id);
        let mut slot = slot.lock().await;
        if slot.session.as_ref().is_some_and(|s| s.id == session_id) {
            if let Some(session) = self.take(guild_id, &mut slot) {
                warn!(%guild_id, "voice connection lost, cleaning up");
                self.teardown(http, guild_id, session, End::Over).await;
            }
        }
    }

    /// React to a voice state change in a guild (bot moved/kicked/muted, listeners
    /// joining/leaving). `server_muted` is the `mute` flag of the changed state.
    pub async fn on_voice_update(
        self: &Arc<Self>,
        ctx: &Context,
        guild_id: GuildId,
        user_id: UserId,
        new_channel: Option<ChannelId>,
        server_muted: bool,
    ) {
        let slot_arc = {
            let slots = lock_std(&self.slots);
            match slots.get(&guild_id) {
                Some(s) => Arc::clone(s),
                None => return,
            }
        };
        let mut slot = slot_arc.lock().await;
        if slot.session.is_none() {
            return;
        }
        if user_id == ctx.cache.current_user().id {
            match new_channel {
                None => {
                    if let Some(session) = self.take(guild_id, &mut slot) {
                        info!(%guild_id, "disconnected externally, cleaning up");
                        self.say_goodbye(&ctx.http, guild_id, &session, Key::Kicked)
                            .await;
                        self.teardown(&ctx.http, guild_id, session, End::Over).await;
                    }
                    return;
                }
                Some(channel) => {
                    if let Some(s) = slot.session.as_mut() {
                        if s.voice_channel != channel {
                            info!(%guild_id, %channel, "moved to another voice channel");
                            s.voice_channel = channel;
                            self.remember(guild_id, s);
                        }
                        self.evaluate_mute(guild_id, s, server_muted);
                    }
                }
            }
        }
        if let Some(session) = slot.session.as_mut() {
            self.evaluate_auto_leave(ctx, guild_id, session);
        }
    }

    fn evaluate_auto_leave(
        self: &Arc<Self>,
        ctx: &Context,
        guild_id: GuildId,
        session: &mut Session,
    ) {
        let Some(humans) = humans_in(&ctx.cache, guild_id, session.voice_channel) else {
            return;
        };
        match voice::auto_leave_action(humans, session.leave_timer.is_some()) {
            AutoLeave::StartTimer => {
                debug!(%guild_id, secs = self.auto_leave.as_secs(), "channel empty, auto-leave timer started");
                let player = Arc::clone(self);
                let ctx = ctx.clone();
                let session_id = session.id;
                session.leave_timer = Some(tokio::spawn(async move {
                    tokio::time::sleep(player.auto_leave).await;
                    player.auto_leave_fire(&ctx, guild_id, session_id).await;
                }));
            }
            AutoLeave::CancelTimer => {
                debug!(%guild_id, "listener back, auto-leave cancelled");
                if let Some(t) = session.leave_timer.take() {
                    t.abort();
                }
            }
            AutoLeave::Nothing => {}
        }
    }

    async fn auto_leave_fire(&self, ctx: &Context, guild_id: GuildId, session_id: u64) {
        let slot = self.slot(guild_id);
        let mut slot = slot.lock().await;
        let Some(session) = slot.session.as_mut().filter(|s| s.id == session_id) else {
            return;
        };
        // This task is the timer: detach its handle so teardown does not abort us mid-way.
        drop(session.leave_timer.take());
        if humans_in(&ctx.cache, guild_id, session.voice_channel).unwrap_or(1) > 0 {
            return;
        }
        if let Some(session) = self.take(guild_id, &mut slot) {
            info!(%guild_id, "channel empty, auto-leaving");
            self.say_goodbye(&ctx.http, guild_id, &session, Key::AutoLeft)
                .await;
            self.teardown(&ctx.http, guild_id, session, End::Over).await;
        }
    }

    /// Starts or cancels the "muted by a moderator, leave soon" timer.
    fn evaluate_mute(self: &Arc<Self>, guild_id: GuildId, session: &mut Session, muted: bool) {
        match voice::mute_timer_action(muted, session.mute_timer.is_some()) {
            MuteTimer::Start => {
                debug!(%guild_id, secs = self.muted_leave.as_secs(), "server-muted, leave timer started");
                let player = Arc::clone(self);
                let session_id = session.id;
                session.mute_timer = Some(tokio::spawn(async move {
                    tokio::time::sleep(player.muted_leave).await;
                    player.muted_leave_fire(guild_id, session_id).await;
                }));
            }
            MuteTimer::Cancel => {
                debug!(%guild_id, "unmuted, leave timer cancelled");
                if let Some(t) = session.mute_timer.take() {
                    t.abort();
                }
            }
            MuteTimer::Nothing => {}
        }
    }

    async fn muted_leave_fire(&self, guild_id: GuildId, session_id: u64) {
        let slot = self.slot(guild_id);
        let mut slot = slot.lock().await;
        let Some(session) = slot.session.as_mut().filter(|s| s.id == session_id) else {
            return;
        };
        // This task is the timer (see `auto_leave_fire`).
        drop(session.mute_timer.take());
        let ctx = session.ctx.clone();
        if !bot_server_muted(&ctx.cache, guild_id) {
            return;
        }
        if let Some(session) = self.take(guild_id, &mut slot) {
            info!(%guild_id, "server-muted for too long, leaving");
            self.say_goodbye(&ctx.http, guild_id, &session, Key::MutedLeave)
                .await;
            self.teardown(&ctx.http, guild_id, session, End::Over).await;
        }
    }

    /// `/volum`: applies to the playing track at once and is remembered for the guild.
    pub async fn set_volume(
        &self,
        guild_id: GuildId,
        caller_channel: Option<ChannelId>,
        level: u16,
    ) -> VolumeOutcome {
        let slot = self.slot(guild_id);
        let slot = slot.lock().await;
        let outcome = match slot.session.as_ref() {
            Some(s) if caller_channel != Some(s.voice_channel) => {
                return VolumeOutcome::NotInChannel(s.voice_channel)
            }
            Some(s) => {
                apply_volumes(guild_id, s, level);
                VolumeOutcome::Applied
            }
            None => VolumeOutcome::Stored,
        };
        self.store.set_volume(guild_id.get(), level);
        info!(%guild_id, level, "volume changed");
        outcome
    }

    /// `/efect sunet:<id>`: plays a sound effect over the radio in this guild, with the
    /// radio ducked to [`effects::DUCK`] of the guild's volume until it ends.
    ///
    /// Cancel-safe up to the moment the track is added (the caller may time out): nothing
    /// is changed before both locks are held, and nothing is awaited after.
    pub async fn play_effect(
        self: &Arc<Self>,
        guild_id: GuildId,
        user: UserId,
        caller_channel: Option<ChannelId>,
        id: &str,
        owner: bool,
    ) -> EffectOutcome {
        let Some(effect) = self.effects.get(id) else {
            return EffectOutcome::Unknown;
        };
        let slot_arc = self.slot(guild_id);
        let mut slot = slot_arc.lock().await;
        let session = slot.session.as_mut();
        let request = Request {
            playing_in: session
                .as_ref()
                .filter(|s| s.track.is_some())
                .map(|s| s.voice_channel.get()),
            caller_in: caller_channel.map(ChannelId::get),
            busy: session.as_ref().is_some_and(|s| s.effect.is_some()),
            owner,
        };
        let admitted = lock_std(&self.effect_cooldowns).admit(
            guild_id.get(),
            user.get(),
            request,
            Instant::now(),
        );
        if let Err(refusal) = admitted {
            return EffectOutcome::Refused(refusal);
        }
        let (Some(session), Some(call)) = (session, self.songbird.get(guild_id)) else {
            return EffectOutcome::Refused(Refusal::NotPlaying);
        };
        let call = call.lock().await;
        // From here on nothing is awaited.
        if !self.start_clip(guild_id, session, call, effect, false) {
            return EffectOutcome::Failed;
        }
        let now = Instant::now();
        lock_std(&self.effect_cooldowns).started(
            guild_id.get(),
            user.get(),
            now,
            effect.duration(),
        );
        // The user's choice is the effect id from the manifest, never free text.
        info!(%guild_id, effect = %effect.id, owner, "effect playing");
        EffectOutcome::Started(effect.label.clone())
    }

    /// The "Cumetrie schimbată" jingle over the station `play` just switched to (the
    /// caller checked [`effects::jingle_wanted`]). An `/efect` clip still playing is
    /// stopped first: the switch is the newer request. No `/efect` cooldown is checked
    /// or started, and a stopped clip's guild cooldown counts from now.
    ///
    /// Same locking as [`Player::play_effect`]: the caller holds the slot lock, the only
    /// await is taking the call's lock, before anything is changed.
    async fn play_jingle(self: &Arc<Self>, guild_id: GuildId, session: &mut Session) {
        let (Some(jingle), Some(call)) = (self.effects.jingle(), self.songbird.get(guild_id))
        else {
            return;
        };
        if session.track.is_none() {
            return; // the new station's track did not start: nothing to play over
        }
        let call = call.lock().await;
        // From here on nothing is awaited.
        if let Some(old) = session.effect.take() {
            // Its end event and fallback timer carry its own `seq`, so they find the
            // jingle's in its place and leave the volumes alone.
            let _ = old.track.stop();
            if !old.jingle {
                lock_std(&self.effect_cooldowns).ended(guild_id.get(), Instant::now());
            }
        }
        if self.start_clip(guild_id, session, call, jingle, true) {
            info!(%guild_id, "jingle playing");
        }
    }

    /// Starts `clip` as a second track on the guild's call, with the radio ducked to
    /// [`effects::DUCK`] until [`Player::on_effect_ended`] (its end event, or a timer
    /// should that never come). `session.effect` must be empty.
    ///
    /// Synchronous: the caller holds the slot lock and hands over the call's lock, so
    /// nothing is awaited from the first change on. `false`: nothing started and the
    /// radio is at the guild's volume.
    fn start_clip(
        self: &Arc<Self>,
        guild_id: GuildId,
        session: &mut Session,
        mut call: MutexGuard<'_, songbird::Call>,
        clip: &Effect,
        jingle: bool,
    ) -> bool {
        let level = self.store.volume(guild_id.get());
        let input = match clip.input() {
            Ok(input) => input,
            Err(e) => {
                warn!(%guild_id, effect = %clip.id, error = %e, "cannot build the effect input");
                apply_volumes(guild_id, session, level);
                return false;
            }
        };
        let factor = voice::volume_factor(level);
        // Duck first, so the clip never starts over the radio at full volume.
        if let Some(radio) = &session.track {
            let _ = radio.set_volume(effects::radio_volume(factor, true));
        }
        // A second live track: songbird stops forwarding the hub's frames for this guild
        // and decodes, mixes and re-encodes both until the clip ends.
        let handle = call.play(Track::from(input).volume(factor));
        drop(call);
        let seq = self.effect_seq.fetch_add(1, Ordering::Relaxed);
        let ended = EffectEnded {
            player: Arc::clone(self),
            guild_id,
            session_id: session.id,
            seq,
        };
        let results = [
            handle.add_event(Event::Track(TrackEvent::End), ended.clone()),
            handle.add_event(Event::Track(TrackEvent::Error), ended),
        ];
        if results.iter().any(Result::is_err) {
            warn!(%guild_id, effect = %clip.id, "could not attach effect events");
            let _ = handle.stop();
            apply_volumes(guild_id, session, level);
            return false;
        }
        session.effect = Some(PlayingEffect {
            seq,
            track: handle,
            jingle,
        });
        apply_volumes(guild_id, session, level);
        // Should the end event never come (track stuck, events lost), the radio is
        // brought back up shortly after the clip's length anyway.
        let length = clip.duration();
        let player = Arc::clone(self);
        let session_id = session.id;
        tokio::spawn(async move {
            tokio::time::sleep(length + EFFECT_GRACE).await;
            player.on_effect_ended(guild_id, session_id, seq).await;
        });
        true
    }

    /// The effect `seq` ended, errored, was stopped, or its time ran out: the radio goes
    /// back to the guild's volume and, for an `/efect` clip, the guild's cooldown starts.
    async fn on_effect_ended(&self, guild_id: GuildId, session_id: u64, seq: u64) {
        let slot = self.slot(guild_id);
        let mut slot = slot.lock().await;
        let Some(session) = slot.session.as_mut().filter(|s| s.id == session_id) else {
            return;
        };
        if session.effect.as_ref().is_none_or(|e| e.seq != seq) {
            return; // handled already (End after Error, the fallback timer, or replaced)
        }
        let Some(effect) = session.effect.take() else {
            return;
        };
        // Nothing to do when it ended by itself; stops it when the timer fired first.
        let _ = effect.track.stop();
        apply_volumes(guild_id, session, self.store.volume(guild_id.get()));
        if !effect.jingle {
            lock_std(&self.effect_cooldowns).ended(guild_id.get(), Instant::now());
        }
        debug!(%guild_id, jingle = effect.jingle, "effect ended, radio volume restored");
    }

    /// `/setari jingle:on|off`. Turning it off stops the jingle if it is playing.
    pub async fn set_jingle(&self, guild_id: GuildId, on: bool) {
        self.store.set_jingle(guild_id.get(), on);
        info!(%guild_id, on, "jingle switched");
        if on {
            return;
        }
        let slot = self.slot(guild_id);
        let slot = slot.lock().await;
        if let Some(effect) = slot
            .session
            .as_ref()
            .and_then(|s| s.effect.as_ref())
            .filter(|e| e.jingle)
        {
            // Its end event restores the radio's volume.
            let _ = effect.track.stop();
        }
    }

    /// `/efect stare:on|off`. Turning them off stops an effect that is playing.
    pub async fn set_effects(&self, guild_id: GuildId, on: bool) {
        self.store.set_effects(guild_id.get(), on);
        info!(%guild_id, on, "effects switched");
        if on {
            return;
        }
        let slot = self.slot(guild_id);
        let slot = slot.lock().await;
        if let Some(effect) = slot.session.as_ref().and_then(|s| s.effect.as_ref()) {
            // Its end event restores the radio's volume.
            let _ = effect.track.stop();
        }
    }

    /// `/dedicatie`: checks where the caller is and the rate limits, then shows or queues.
    pub async fn dedicate(
        &self,
        guild_id: GuildId,
        author: UserId,
        target: UserId,
        caller_channel: Option<ChannelId>,
        dedication: Dedication,
        owner: bool,
    ) -> DedicateOutcome {
        let slot = self.slot(guild_id);
        let mut slot = slot.lock().await;
        let Some(session) = slot.session.as_mut() else {
            return DedicateOutcome::NotPlaying;
        };
        let now = Instant::now();
        // Owners (`OWNER_IDS`) skip the channel check, the limits and the queue cap,
        // and go next in line.
        if !owner && caller_channel != Some(session.voice_channel) {
            return DedicateOutcome::NotInChannel(session.voice_channel);
        }
        if let Err(limit) = self.board.admit(guild_id.get(), author.get(), now, owner) {
            return DedicateOutcome::Limited(limit);
        }
        if !owner && !session.dedications.has_room() {
            return DedicateOutcome::QueueFull;
        }
        let id = self.db.next_id();
        let dedication = dedication.with_id(id);
        let ahead = if owner {
            debug!(%guild_id, user_id = %author, "owner bypass");
            session.dedications.push_priority(dedication.clone(), now)
        } else {
            match session.dedications.push(dedication.clone(), now) {
                Some(ahead) => ahead,
                None => return DedicateOutcome::QueueFull,
            }
        };
        let sent = Sent {
            guild: guild_id.get(),
            from: author.get(),
            to: target.get(),
            unix: unix_now(),
            owner,
        };
        let public = self.board.accept_as(sent, id, &dedication.public, now);
        // Only accepted dedications are stored; a refused text never reaches this point.
        self.db.insert(dedication.record(sent, public));
        // The text is deliberately not logged.
        info!(%guild_id, user_id = %author, id, ahead, "dedication accepted");
        if ahead == 0 {
            let http = session.ctx.http.clone();
            self.show_message(&http, guild_id, session).await;
            DedicateOutcome::Shown
        } else {
            DedicateOutcome::Queued(ahead)
        }
    }

    /// The dedication on this server's Live message right now, as it is shown there.
    pub async fn current_dedication(&self, guild_id: GuildId) -> Option<String> {
        let slot = self.slot(guild_id);
        let slot = slot.lock().await;
        slot.session.as_ref().and_then(|s| {
            s.dedications
                .current()
                .map(dedication::Dedication::live_line)
        })
    }

    /// `/dedicatie stare:on|off`. Turning them off removes whatever is up or queued.
    pub async fn set_dedications(&self, guild_id: GuildId, on: bool) {
        self.store.set_dedications(guild_id.get(), on);
        info!(%guild_id, on, "dedications switched");
        if on {
            return;
        }
        let slot = self.slot(guild_id);
        let mut slot = slot.lock().await;
        let mut removed = false;
        if let Some(session) = slot.session.as_mut() {
            removed = session.dedications.clear();
            if removed {
                let http = session.ctx.http.clone();
                self.show_message(&http, guild_id, session).await;
            }
        }
        if removed && self.board.strike(guild_id.get(), Instant::now()) {
            info!(%guild_id, "dedications removed by admins twice: not shown publicly for a day");
        }
        self.board.hide_guild(guild_id.get());
        // Not back on the website after a restart either.
        self.db.unpublish_guild(guild_id.get());
    }

    /// An owner removed dedication `id` (`/sterge-dedicatie`): off the website and the
    /// status at once, and out of its guild's Live message and queue. `guild` is where
    /// it was sent, when known; otherwise every playing guild is looked at. Returns
    /// whether it was found anywhere in memory.
    pub async fn remove_dedication(&self, id: i64, guild: Option<u64>) -> bool {
        let board_guild = self.board.remove(id);
        let found = board_guild.is_some();
        let slots: Vec<(GuildId, Arc<Mutex<Slot>>)> = match guild.or(board_guild) {
            Some(g) => vec![(GuildId::new(g), self.slot(GuildId::new(g)))],
            None => lock_std(&self.slots)
                .iter()
                .map(|(g, s)| (*g, Arc::clone(s)))
                .collect(),
        };
        for (guild_id, slot) in slots {
            let mut slot = slot.lock().await;
            let Some(session) = slot.session.as_mut() else {
                continue;
            };
            if let Some(on_screen) = session.dedications.remove(id, Instant::now()) {
                if on_screen {
                    session.joke_since = Instant::now();
                    let http = session.ctx.http.clone();
                    self.show_message(&http, guild_id, session).await;
                }
                return true;
            }
        }
        found
    }

    /// After a restart: rejoin the channel this guild was playing in, if somebody is
    /// still listening there. Called when the guild's data arrives from the gateway.
    pub async fn resume_guild(self: &Arc<Self>, ctx: &Context, guild_id: GuildId) {
        let Some(saved) = self.store.playing(guild_id.get()) else {
            return;
        };
        if !lock_std(&self.resumed).insert(guild_id) {
            return;
        }
        if lock_std(&self.channels).contains_key(&guild_id) {
            return; // already playing (a gateway reconnect, not a restart)
        }
        let voice_channel = ChannelId::new(saved.voice_channel);
        let text_channel = ChannelId::new(saved.text_channel);
        let decision = {
            let (is_voice, can_join) = join_facts(&ctx.cache, guild_id, voice_channel);
            voice::resume_decision(
                is_voice,
                can_join,
                humans_in(&ctx.cache, guild_id, voice_channel),
            )
        };
        match decision {
            Resume::Rejoin => {
                // The guild's saved station (None: its last choice, else the default).
                info!(%guild_id, %voice_channel, "resuming after restart");
                // Posting is simply attempted; without permission it plays without the message.
                if let Err(e) = self
                    .play(ctx, guild_id, voice_channel, text_channel, true, None)
                    .await
                {
                    warn!(%guild_id, error = ?e, "could not resume");
                    self.store.clear_playing(guild_id.get());
                }
            }
            Resume::Forget(why) => {
                info!(%guild_id, %voice_channel, why, "not resuming");
                self.store.clear_playing(guild_id.get());
            }
        }
    }

    /// Some time after startup: sessions which could not be resumed (guild unavailable,
    /// bot removed meanwhile) are forgotten instead of waiting forever.
    pub fn forget_unresumed(&self) {
        let playing = lock_std(&self.channels).clone();
        for (guild, _) in self.store.all_playing() {
            if !playing.contains_key(&GuildId::new(guild)) {
                info!(
                    guild_id = guild,
                    "saved session was not resumed, forgetting it"
                );
                self.store.clear_playing(guild);
            }
        }
    }

    /// Post the Live message, or edit it if it already exists.
    async fn show_message(&self, http: &Http, guild_id: GuildId, session: &mut Session) {
        let station = &self.radios.get(session.station).station.name;
        let embed = live_embed(station, session.song.as_deref(), &live_line(session));
        self.upsert_message(http, guild_id, session, embed).await;
    }

    async fn show_unavailable(&self, http: &Http, guild_id: GuildId, session: &mut Session) {
        let embed = CreateEmbed::new()
            .title(i18n::plain(Key::LiveTitle))
            .description(self.line(guild_id, Key::Unavailable, &[]))
            .colour(Colour::new(0xE74C3C));
        self.upsert_message(http, guild_id, session, embed).await;
    }

    async fn upsert_message(
        &self,
        http: &Http,
        guild_id: GuildId,
        session: &mut Session,
        embed: CreateEmbed,
    ) {
        if let Some(id) = session.message_id {
            match session
                .text_channel
                .edit_message(
                    http,
                    id,
                    EditMessage::new()
                        .embed(embed)
                        .allowed_mentions(CreateAllowedMentions::new()),
                )
                .await
            {
                Ok(_) => {}
                Err(e) if is_gone(&e) => {
                    debug!(%guild_id, "Live message gone, no longer editing");
                    session.message_id = None;
                    session.can_post = false;
                    // Deleted while it showed a user's dedication: the admins removed it.
                    if session.dedications.clear() {
                        self.db.unpublish_guild(guild_id.get());
                        if self.board.strike(guild_id.get(), Instant::now()) {
                            info!(%guild_id, "dedications removed by admins twice: not shown publicly for a day");
                        }
                    }
                }
                Err(e) => warn!(%guild_id, error = %e, "edit Live message failed"),
            }
            return;
        }
        if !session.can_post {
            return;
        }
        match session
            .text_channel
            .send_message(
                http,
                CreateMessage::new()
                    .embed(embed)
                    .allowed_mentions(CreateAllowedMentions::new()),
            )
            .await
        {
            Ok(msg) => session.message_id = Some(msg.id),
            Err(e) => {
                debug!(%guild_id, error = %e, "cannot post the Live message, playing without it");
                session.can_post = false;
            }
        }
    }
}

impl crate::web::Live for Player {
    fn listeners(&self) -> usize {
        Player::listeners(self)
    }

    /// Guilds with dedications turned off, or kept out after admin removals, are not in
    /// the board's list to begin with.
    fn dedications(&self) -> Option<Vec<dedication::SiteEntry>> {
        self.board.site()
    }
}

/// Sets the radio's and the effect's track volume for `/volum` `level`: the radio is
/// ducked while an effect plays, the effect plays at the guild's level.
fn apply_volumes(guild_id: GuildId, session: &Session, level: u16) {
    let factor = voice::volume_factor(level);
    let ducked = effects::radio_volume(factor, session.effect.is_some());
    if let Some(track) = &session.track {
        if let Err(e) = track.set_volume(ducked) {
            debug!(%guild_id, error = %e, "set volume on track");
        }
    }
    if let Some(effect) = &session.effect {
        if let Err(e) = effect.track.set_volume(factor) {
            debug!(%guild_id, error = %e, "set volume on effect");
        }
    }
}

/// The rotating line of a session's Live message: a user's dedication, else a house joke.
fn live_line(session: &Session) -> String {
    match session.dedications.current() {
        Some(d) => d.live_line(),
        None => i18n::nth(Key::JokeDedication, session.joke, &[]),
    }
}

/// "Acum la cumetria <station>: <song>", or just the station while it sends no title.
fn station_line(station: &str, song: Option<&str>) -> String {
    match song {
        Some(s) => i18n::nth(Key::NowStation, 0, &[("r", station), ("s", s)]),
        None => i18n::nth(Key::StationOnly, 0, &[("r", station)]),
    }
}

/// The Live message: the station, the song when the station publishes one, and the
/// dedication line.
pub fn live_embed(station: &str, song: Option<&str>, line: &str) -> CreateEmbed {
    CreateEmbed::new()
        .title(i18n::plain(Key::LiveTitle))
        .description(format!("{}\n{line}", station_line(station, song)))
        .colour(Colour::new(0xF39C12))
        .footer(CreateEmbedFooter::new(i18n::plain(Key::Footer)))
}

/// The `/acum` answer.
pub fn now_embed(info: &NowInfo) -> CreateEmbed {
    let mut description = station_line(&info.station, info.song.as_deref());
    if info.song.is_none() {
        description = format!("{description}\n{}", i18n::say(Key::NowLine, &[]));
    }
    CreateEmbed::new()
        .title(i18n::plain(Key::LiveTitle))
        .description(description)
        .field(
            i18n::plain(Key::VolumeLabel),
            format!("{}%", info.volume),
            true,
        )
        .colour(Colour::new(0xF39C12))
        .footer(CreateEmbedFooter::new(i18n::plain(Key::Footer)))
}

/// The station `/radio` plays: the one asked for, else the one already playing, else the
/// guild's last choice, else the default.
fn choose_station(
    asked: Option<usize>,
    playing: Option<usize>,
    saved: Option<usize>,
    default: usize,
) -> usize {
    asked.or(playing).or(saved).unwrap_or(default)
}

/// 403/404 on a message means it was deleted or we lost access: stop touching it.
fn is_gone(e: &serenity::Error) -> bool {
    match e {
        serenity::Error::Http(serenity::http::HttpError::UnsuccessfulRequest(r)) => {
            matches!(r.status_code.as_u16(), 403 | 404)
        }
        _ => false,
    }
}

async fn delete_message(http: &Http, guild_id: GuildId, channel: ChannelId, id: MessageId) {
    if let Err(e) = channel.delete_message(http, id).await {
        if !is_gone(&e) {
            warn!(%guild_id, error = %e, "delete Live message failed");
        }
    }
}

/// Whether the bot is muted by a moderator in this guild (not self-mute).
fn bot_server_muted(cache: &Cache, guild_id: GuildId) -> bool {
    let bot_id = cache.current_user().id;
    cache
        .guild(guild_id)
        .and_then(|g| g.voice_states.get(&bot_id).map(|v| v.mute))
        .unwrap_or(false)
}

/// For resuming: is `channel` (still) a voice channel, and may the bot join and speak?
/// Unknown permissions count as allowed; the join itself then decides.
fn join_facts(cache: &Cache, guild_id: GuildId, channel: ChannelId) -> (bool, bool) {
    let bot_id = cache.current_user().id;
    let Some(guild) = cache.guild(guild_id) else {
        return (false, false);
    };
    let Some(ch) = guild.channels.get(&channel) else {
        return (false, false);
    };
    let needed = Permissions::VIEW_CHANNEL | Permissions::CONNECT | Permissions::SPEAK;
    let can_join = guild
        .members
        .get(&bot_id)
        .is_none_or(|m| guild.user_permissions_in(ch, m).contains(needed));
    (ch.kind == ChannelType::Voice, can_join)
}

/// Non-bot listeners in `channel` according to the cache (`None` if the guild is not cached).
fn humans_in(cache: &Cache, guild_id: GuildId, channel: ChannelId) -> Option<usize> {
    let bot_id = cache.current_user().id;
    let guild = cache.guild(guild_id)?;
    let occupants: Vec<Occupant> = guild
        .voice_states
        .values()
        .map(|vs| Occupant {
            user_id: vs.user_id.get(),
            channel_id: vs.channel_id.map(ChannelId::get),
            is_bot: vs
                .member
                .as_ref()
                .map(|m| m.user.bot)
                .or_else(|| guild.members.get(&vs.user_id).map(|m| m.user.bot)),
        })
        .collect();
    Some(voice::humans_in_channel(
        &occupants,
        channel.get(),
        bot_id.get(),
    ))
}

/// Per-session housekeeping every [`POLL_EVERY`]: one cached song lookup shared with all
/// guilds and the website, and the rotation of the Live message's line. Edits the message
/// only when its content changes (a few minutes apart).
async fn poll_loop(player: Arc<Player>, ctx: Context, guild_id: GuildId, session_id: u64) {
    let mut interval = tokio::time::interval(POLL_EVERY);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let slot_arc = player.slot(guild_id);
    loop {
        interval.tick().await;
        let mut slot = slot_arc.lock().await;
        let Some(session) = slot.session.as_mut().filter(|s| s.id == session_id) else {
            return;
        };
        let mut changed = false;
        // From the hub's memory (the stream's own metadata): no request. A jingle or ad
        // (no usable title) keeps the last song on screen.
        let song = player.radios.get(session.station).hub.title();
        if let Some(song) = song.filter(|s| session.song.as_deref() != Some(s.as_str())) {
            debug!(%guild_id, %song, "song changed");
            session.song = Some(song);
            changed = true;
        }
        let now = Instant::now();
        if session.dedications.tick(now) {
            // A dedication's slot ended: the next one, or back to the house jokes.
            session.joke_since = now;
            changed = true;
        } else if session.dedications.current().is_none()
            && now.saturating_duration_since(session.joke_since) >= JOKE_EVERY
        {
            let jokes = Key::JokeDedication.pool().len();
            session.joke = i18n::pick_other(jokes, Some(session.joke), i18n::random());
            session.joke_since = now;
            changed = true;
        }
        if changed {
            player.show_message(&ctx.http, guild_id, session).await;
        }
    }
}

#[derive(Clone)]
struct StreamEnded {
    player: Arc<Player>,
    ctx: Context,
    guild_id: GuildId,
    session_id: u64,
    attempt: u64,
}

#[async_trait]
impl VoiceEventHandler for StreamEnded {
    async fn act(&self, ctx: &EventContext<'_>) -> Option<Event> {
        if let EventContext::Track(tracks) = ctx {
            for (state, _) in *tracks {
                if let songbird::tracks::PlayMode::Errored(e) = &state.playing {
                    warn!(guild_id = %self.guild_id, error = %e, "track errored");
                }
            }
        }
        tokio::spawn(Arc::clone(&self.player).on_stream_ended(
            self.ctx.clone(),
            self.guild_id,
            self.session_id,
            self.attempt,
        ));
        None
    }
}

struct StreamHealthy {
    player: Arc<Player>,
    guild_id: GuildId,
    session_id: u64,
    attempt: u64,
}

#[async_trait]
impl VoiceEventHandler for StreamHealthy {
    async fn act(&self, _ctx: &EventContext<'_>) -> Option<Event> {
        let player = Arc::clone(&self.player);
        let (g, s, a) = (self.guild_id, self.session_id, self.attempt);
        tokio::spawn(async move { player.on_stream_healthy(g, s, a).await });
        None
    }
}

/// End or error of a sound effect's track.
#[derive(Clone)]
struct EffectEnded {
    player: Arc<Player>,
    guild_id: GuildId,
    session_id: u64,
    seq: u64,
}

#[async_trait]
impl VoiceEventHandler for EffectEnded {
    async fn act(&self, ctx: &EventContext<'_>) -> Option<Event> {
        if let EventContext::Track(tracks) = ctx {
            for (state, _) in *tracks {
                if let songbird::tracks::PlayMode::Errored(e) = &state.playing {
                    warn!(guild_id = %self.guild_id, error = %e, "effect track errored");
                }
            }
        }
        let player = Arc::clone(&self.player);
        let (g, s, q) = (self.guild_id, self.session_id, self.seq);
        tokio::spawn(async move { player.on_effect_ended(g, s, q).await });
        None
    }
}

struct DriverLost {
    player: Arc<Player>,
    ctx: Context,
    guild_id: GuildId,
    session_id: u64,
}

#[async_trait]
impl VoiceEventHandler for DriverLost {
    async fn act(&self, ctx: &EventContext<'_>) -> Option<Event> {
        use songbird::events::context_data::DisconnectReason as R;
        let EventContext::DriverDisconnect(data) = ctx else {
            return None;
        };
        // User-requested leaves/moves are handled elsewhere; only react to real failures.
        if matches!(
            data.reason,
            None | Some(R::Requested) | Some(R::AttemptDiscarded)
        ) {
            return None;
        }
        warn!(guild_id = %self.guild_id, kind = ?data.kind, reason = ?data.reason, "voice driver disconnected");
        let player = Arc::clone(&self.player);
        let ctx = self.ctx.clone();
        let (g, s) = (self.guild_id, self.session_id);
        tokio::spawn(async move { player.on_driver_lost(&ctx.http, g, s).await });
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_embed_shows_the_station_the_song_and_the_line() {
        let line = "Dedicație pentru toți cei de pe canal, să vă țină norocul.";
        let e = serde_json::to_value(live_embed("Radio X", None, line)).unwrap();
        assert_eq!(e["title"], "DaVinci FM · Live");
        assert_eq!(
            e["description"],
            format!("Acum la cumetria Radio X.\n{line}")
        );
        assert_eq!(e["footer"]["text"], "/acum · /stop · /volum");

        let e = serde_json::to_value(live_embed("Radio X", Some("A - B"), "l")).unwrap();
        assert_eq!(e["description"], "Acum la cumetria Radio X: A - B\nl");
    }

    #[test]
    fn now_embed_shows_the_station_and_the_volume() {
        let info = NowInfo {
            station: "Radio X".into(),
            song: None,
            volume: 135,
        };
        let e = serde_json::to_value(now_embed(&info)).unwrap();
        assert_eq!(e["fields"][0]["name"], "Volum");
        assert_eq!(e["fields"][0]["value"], "135%");
        let shown = e["description"].as_str().unwrap();
        let (first, rest) = shown.split_once('\n').unwrap();
        assert_eq!(first, "Acum la cumetria Radio X.");
        assert!(Key::NowLine.pool().contains(&rest));

        let info = NowInfo {
            station: "Radio Nebunya".into(),
            song: Some("Nicolae Guta - Anii mei".into()),
            volume: 100,
        };
        let e = serde_json::to_value(now_embed(&info)).unwrap();
        assert_eq!(
            e["description"],
            "Acum la cumetria Radio Nebunya: Nicolae Guta - Anii mei"
        );
        assert_eq!(e["footer"]["text"], "/acum · /stop · /volum");
    }

    #[test]
    fn station_choice_order() {
        // Asked for wins; else keep the one playing; else the guild's last; else default.
        assert_eq!(choose_station(Some(3), Some(1), Some(2), 0), 3);
        assert_eq!(choose_station(None, Some(1), Some(2), 0), 1);
        assert_eq!(choose_station(None, None, Some(2), 0), 2);
        assert_eq!(choose_station(None, None, None, 4), 4);
    }
}

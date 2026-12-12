//! Per-guild playback sessions: join, play the shared hub stream, now-playing message,
//! auto-leave. The upstream connection itself (mirrors, reconnects) lives in `hub`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, PoisonError};
use std::time::{Duration, Instant};

use serenity::all::{
    ChannelId, Colour, Context, CreateEmbed, CreateEmbedFooter, CreateMessage, EditMessage,
    GuildId, Http, MessageId, UserId,
};
use serenity::async_trait;
use songbird::events::{Event, EventContext, EventHandler as VoiceEventHandler, TrackEvent};
use songbird::tracks::Track;
use songbird::{CoreEvent, Songbird};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};

use crate::config::Config;
use crate::hub::{self, Hub, HubEvent};
use crate::nowplaying::NowCache;
use crate::station::{self, MAX_FAILURES};
use crate::voice::{self, AutoLeave, Occupant};
use crate::web::Stats;

/// Interval between `/currentsong` polls while playing.
const POLL_EVERY: Duration = Duration::from_secs(15);
/// Playback time after which a guild's track failure counter is reset.
const HEALTHY_AFTER: Duration = hub::HEALTHY_AFTER;
/// Per-guild cooldown for /radio and /stop.
pub const COMMAND_COOLDOWN: Duration = Duration::from_secs(3);

/// Shared HTTP client for streams and `/currentsong`.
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
    /// For work started by the hub rather than by a gateway event.
    ctx: Context,
    pub voice_channel: ChannelId,
    text_channel: ChannelId,
    can_post: bool,
    message_id: Option<MessageId>,
    pub song: Option<String>,
    failures: u32,
    attempt: u64,
    poller: Option<JoinHandle<()>>,
    leave_timer: Option<JoinHandle<()>>,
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

pub struct Player {
    songbird: Arc<Songbird>,
    hub: Arc<Hub>,
    now_cache: Arc<NowCache>,
    stats: Arc<Stats>,
    auto_leave: Duration,
    max_active: usize,
    slots: StdMutex<HashMap<GuildId, Arc<Mutex<Slot>>>>,
    cooldowns: StdMutex<HashMap<GuildId, Instant>>,
    next_id: AtomicU64,
}

fn lock_std<T>(m: &StdMutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Player {
    pub fn new(
        songbird: Arc<Songbird>,
        hub: Arc<Hub>,
        now_cache: Arc<NowCache>,
        stats: Arc<Stats>,
        config: &Config,
    ) -> Self {
        Self {
            songbird,
            hub,
            now_cache,
            stats,
            auto_leave: config.auto_leave,
            max_active: config.max_active_guilds,
            slots: StdMutex::default(),
            cooldowns: StdMutex::default(),
            next_id: AtomicU64::new(1),
        }
    }

    /// Reacts to hub notifications for as long as the hub lives.
    pub fn watch_hub(self: &Arc<Self>, mut events: UnboundedReceiver<HubEvent>) {
        let player = Arc::clone(self);
        tokio::spawn(async move {
            while let Some(event) = events.recv().await {
                match event {
                    HubEvent::GaveUp => player.on_hub_gave_up().await,
                }
            }
        });
    }

    /// The upstream is down for good: tell every playing guild and leave.
    async fn on_hub_gave_up(&self) {
        let slots: Vec<(GuildId, Arc<Mutex<Slot>>)> = lock_std(&self.slots)
            .iter()
            .map(|(g, s)| (*g, Arc::clone(s)))
            .collect();
        for (guild_id, slot) in slots {
            let mut slot = slot.lock().await;
            if let Some(mut session) = self.take(&mut slot) {
                warn!(%guild_id, "stream unavailable, leaving");
                let http = session.ctx.http.clone();
                self.show_unavailable(&http, guild_id, &mut session).await;
                self.teardown(&http, guild_id, session, false).await;
            }
        }
    }

    fn slot(&self, guild_id: GuildId) -> Arc<Mutex<Slot>> {
        lock_std(&self.slots).entry(guild_id).or_default().clone()
    }

    pub fn playing(&self) -> usize {
        self.stats.playing.load(Ordering::Relaxed)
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

    fn install(&self, slot: &mut Slot, session: Session) {
        if slot.session.is_none() {
            let n = self.stats.playing.fetch_add(1, Ordering::Relaxed) + 1;
            info!(playing = n, "active voice connections changed");
        }
        slot.session = Some(session);
    }

    fn take(&self, slot: &mut Slot) -> Option<Session> {
        let s = slot.session.take();
        if s.is_some() {
            let n = self
                .stats
                .playing
                .fetch_sub(1, Ordering::Relaxed)
                .saturating_sub(1);
            info!(playing = n, "active voice connections changed");
        }
        s
    }

    /// Current song for /now (`Some(None)` = playing, song not known yet).
    pub async fn now(&self, guild_id: GuildId) -> Option<Option<String>> {
        let slot = self.slot(guild_id);
        let slot = slot.lock().await;
        slot.session.as_ref().map(|s| s.song.clone())
    }

    /// Start playing, or move to the caller's channel if already playing in this guild.
    pub async fn play(
        self: &Arc<Self>,
        ctx: &Context,
        guild_id: GuildId,
        voice_channel: ChannelId,
        text_channel: ChannelId,
        can_post: bool,
    ) -> Result<PlayOutcome, PlayError> {
        let slot_arc = self.slot(guild_id);
        let mut slot = slot_arc.lock().await;

        if slot.session.is_none() && self.max_active > 0 && self.playing() >= self.max_active {
            return Err(PlayError::AtCapacity);
        }

        let in_same_channel = slot
            .session
            .as_ref()
            .is_some_and(|s| s.voice_channel == voice_channel)
            && self.songbird.get(guild_id).is_some();

        if !in_same_channel {
            if let Err(e) = self.songbird.join(guild_id, voice_channel).await {
                warn!(%guild_id, %voice_channel, error = %e, "voice join failed");
                if let Some(old) = self.take(&mut slot) {
                    self.teardown(&ctx.http, guild_id, old, true).await;
                } else {
                    let _ = self.songbird.remove(guild_id).await;
                }
                return Err(PlayError::Join);
            }
            if let Some(call) = self.songbird.get(guild_id) {
                let mut call = call.lock().await;
                if let Err(e) = call.deafen(true).await {
                    debug!(%guild_id, error = %e, "self-deafen failed");
                }
            }
        }

        if let Some(session) = slot.session.as_mut() {
            // Already streaming: keep the stream, just follow the caller.
            session.voice_channel = voice_channel;
            if session.text_channel != text_channel && can_post {
                if let Some(old) = session.message_id.take() {
                    delete_message(&ctx.http, guild_id, session.text_channel, old).await;
                }
                session.text_channel = text_channel;
                session.can_post = true;
                self.show_message(&ctx.http, guild_id, session).await;
            }
            self.evaluate_auto_leave(ctx, guild_id, session);
            let outcome = if in_same_channel {
                PlayOutcome::AlreadyPlaying
            } else {
                PlayOutcome::Moved
            };
            info!(%guild_id, %voice_channel, ?outcome, "radio requested while playing");
            return Ok(outcome);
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
            song: None,
            failures: 0,
            attempt: 0,
            poller: None,
            leave_timer: None,
        };
        info!(%guild_id, %voice_channel, "starting radio");
        self.start_stream(ctx, guild_id, &mut session).await;
        self.show_message(&ctx.http, guild_id, &mut session).await;
        session.poller = Some(tokio::spawn(poll_loop(
            Arc::clone(self),
            ctx.clone(),
            guild_id,
            id,
        )));
        self.evaluate_auto_leave(ctx, guild_id, &mut session);
        self.install(&mut slot, session);
        Ok(PlayOutcome::Started)
    }

    /// Stop and leave. Returns false if nothing was playing.
    pub async fn stop(&self, http: &Http, guild_id: GuildId) -> bool {
        let slot = self.slot(guild_id);
        let mut slot = slot.lock().await;
        match self.take(&mut slot) {
            Some(session) => {
                info!(%guild_id, "stopped by command");
                self.teardown(http, guild_id, session, true).await;
                true
            }
            None => {
                // Not tracked, but songbird might still hold a stale call.
                let _ = self.songbird.remove(guild_id).await;
                false
            }
        }
    }

    /// Bot was removed from the guild: drop all state without touching its channels.
    pub async fn forget_guild(&self, http: &Http, guild_id: GuildId) {
        let slot = self.slot(guild_id);
        {
            let mut slot = slot.lock().await;
            if let Some(session) = self.take(&mut slot) {
                info!(%guild_id, "guild removed, cleaning up");
                self.teardown(http, guild_id, session, false).await;
            }
        }
        lock_std(&self.slots).remove(&guild_id);
        lock_std(&self.cooldowns).remove(&guild_id);
    }

    /// Leave everywhere and delete now-playing messages (graceful shutdown).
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
            if let Some(session) = self.take(&mut slot) {
                self.teardown(http, guild_id, session, true).await;
            }
        }
    }

    /// Abort background tasks, leave voice and optionally delete the message.
    async fn teardown(&self, http: &Http, guild_id: GuildId, mut session: Session, delete: bool) {
        if let Some(t) = session.poller.take() {
            t.abort();
        }
        if let Some(t) = session.leave_timer.take() {
            t.abort();
        }
        if let Err(e) = self.songbird.remove(guild_id).await {
            debug!(%guild_id, error = %e, "songbird remove");
        }
        if delete {
            if let Some(id) = session.message_id.take() {
                delete_message(http, guild_id, session.text_channel, id).await;
            }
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
        let input = match hub::input(self.hub.subscribe()) {
            Ok(input) => input,
            Err(e) => {
                warn!(%guild_id, error = %e, "cannot build the hub input");
                return;
            }
        };
        let handle = call.lock().await.play_only(Track::from(input));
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
            if let Some(mut session) = self.take(&mut slot) {
                self.show_unavailable(&ctx.http, guild_id, &mut session)
                    .await;
                self.teardown(&ctx.http, guild_id, session, false).await;
            }
            return;
        }
        let delay = station::backoff(session.failures);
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
            if let Some(session) = self.take(&mut slot) {
                warn!(%guild_id, "voice connection lost, cleaning up");
                self.teardown(http, guild_id, session, true).await;
            }
        }
    }

    /// React to a voice state change in a guild (bot moved/kicked, listeners joining/leaving).
    pub async fn on_voice_update(
        self: &Arc<Self>,
        ctx: &Context,
        guild_id: GuildId,
        user_id: UserId,
        new_channel: Option<ChannelId>,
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
                    if let Some(session) = self.take(&mut slot) {
                        info!(%guild_id, "disconnected externally, cleaning up");
                        self.teardown(&ctx.http, guild_id, session, true).await;
                    }
                    return;
                }
                Some(channel) => {
                    if let Some(s) = slot.session.as_mut() {
                        if s.voice_channel != channel {
                            info!(%guild_id, %channel, "moved to another voice channel");
                            s.voice_channel = channel;
                        }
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
        let Some(humans) = humans_in(ctx, guild_id, session.voice_channel) else {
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
        if humans_in(ctx, guild_id, session.voice_channel).unwrap_or(1) > 0 {
            return;
        }
        if let Some(session) = self.take(&mut slot) {
            info!(%guild_id, "channel empty, auto-leaving");
            self.teardown(&ctx.http, guild_id, session, true).await;
        }
    }

    /// Post the now-playing message, or edit it if it already exists.
    async fn show_message(&self, http: &Http, guild_id: GuildId, session: &mut Session) {
        let embed = now_playing_embed(session.song.as_deref());
        self.upsert_message(http, guild_id, session, embed).await;
    }

    async fn show_unavailable(&self, http: &Http, guild_id: GuildId, session: &mut Session) {
        let embed = CreateEmbed::new()
            .title("DaVinci FM · Live")
            .description("Stream indisponibil. Încearcă din nou mai târziu cu `/radio`.")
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
                .edit_message(http, id, EditMessage::new().embed(embed))
                .await
            {
                Ok(_) => {}
                Err(e) if is_gone(&e) => {
                    debug!(%guild_id, "now-playing message gone, no longer editing");
                    session.message_id = None;
                    session.can_post = false;
                }
                Err(e) => warn!(%guild_id, error = %e, "edit now-playing message failed"),
            }
            return;
        }
        if !session.can_post {
            return;
        }
        match session
            .text_channel
            .send_message(http, CreateMessage::new().embed(embed))
            .await
        {
            Ok(msg) => session.message_id = Some(msg.id),
            Err(e) => {
                debug!(%guild_id, error = %e, "cannot post now-playing message, playing without it");
                session.can_post = false;
            }
        }
    }
}

pub fn now_playing_embed(song: Option<&str>) -> CreateEmbed {
    CreateEmbed::new()
        .title("DaVinci FM · Live")
        .description(match song {
            Some(s) => format!("Acum: {s}"),
            None => "Manele non-stop · LIVE".to_owned(),
        })
        .colour(Colour::new(0xF39C12))
        .footer(CreateEmbedFooter::new("/now · /stop"))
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
            warn!(%guild_id, error = %e, "delete now-playing message failed");
        }
    }
}

/// Non-bot listeners in `channel` according to the cache (`None` if the guild is not cached).
fn humans_in(ctx: &Context, guild_id: GuildId, channel: ChannelId) -> Option<usize> {
    let bot_id = ctx.cache.current_user().id;
    let guild = ctx.cache.guild(guild_id)?;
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

async fn poll_loop(player: Arc<Player>, ctx: Context, guild_id: GuildId, session_id: u64) {
    let mut interval = tokio::time::interval(POLL_EVERY);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let slot_arc = player.slot(guild_id);
    loop {
        interval.tick().await;
        // One shared, cached lookup for all guilds and the website.
        let song = player.now_cache.get().await;
        let mut slot = slot_arc.lock().await;
        let Some(session) = slot.session.as_mut().filter(|s| s.id == session_id) else {
            return;
        };
        let Some(song) = song.filter(|s| session.song.as_deref() != Some(s.as_str())) else {
            continue;
        };
        debug!(%guild_id, %song, "song changed");
        session.song = Some(song);
        player.show_message(&ctx.http, guild_id, session).await;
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

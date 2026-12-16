//! DaVinci FM: streams live manele radio stations into Discord voice channels and to the
//! website's player.

mod bench;
mod bench_stations;
mod commands;
mod config;
mod db;
mod dedication;
mod effects;
mod handler;
mod hub;
mod i18n;
mod icy;
mod jitter;
mod live;
mod moderation;
mod mp3;
mod player;
mod presence;
mod radios;
mod state;
mod station;
mod title;
mod upstream;
mod voice;
mod web;

use std::process::ExitCode;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use serenity::all::{ActivityData, GatewayIntents, ShardManager};
use serenity::Client;
use songbird::{SerenityInit, Songbird};
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;

use crate::config::Config;
use crate::db::Db;
use crate::dedication::Board;
use crate::handler::Handler;
use crate::i18n::PresenceKind;
use crate::player::Player;
use crate::state::Store;
use crate::web::Stats;

fn main() -> ExitCode {
    // Docker HEALTHCHECK probe: no runtime, no logging, just exit 0/1.
    if std::env::args().nth(1).as_deref() == Some("--healthcheck") {
        let bind =
            std::env::var("HTTP_BIND").unwrap_or_else(|_| config::DEFAULT_HTTP_BIND.to_owned());
        return if web::healthcheck(&bind) {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    // Diagnostic: how late packets leave this host, with and without the UDP pacer.
    if std::env::args().nth(1).as_deref() == Some("--jitter-test") {
        return match jitter::parse_secs(std::env::args().nth(2).as_deref()) {
            Ok(secs) => jitter::run(secs),
            Err(e) => {
                eprintln!("usage: davinci-fm --jitter-test [seconds]: {e}");
                ExitCode::FAILURE
            }
        };
    }

    // Diagnostic: what the UDP pacer costs with 1, 10 and 40 simulated streams.
    if std::env::args().nth(1).as_deref() == Some("--bench-pacer") {
        return match jitter::parse_bench_secs(std::env::args().nth(2).as_deref()) {
            Ok(secs) => jitter::run_bench(secs),
            Err(e) => {
                eprintln!("usage: davinci-fm --bench-pacer [seconds]: {e}");
                ExitCode::FAILURE
            }
        };
    }

    // Diagnostic: memory, CPU and network of the stations against the real streams.
    if std::env::args().nth(1).as_deref() == Some("--bench-stations") {
        return match bench::parse_secs(std::env::args().nth(2).as_deref()) {
            Ok(secs) => bench_stations::run(secs),
            Err(e) => {
                eprintln!("usage: davinci-fm --bench-stations [seconds]: {e}");
                ExitCode::FAILURE
            }
        };
    }

    // Diagnostic: CPU cost of decoding and of one Opus encode (README: "Scaling notes").
    if std::env::args().nth(1).as_deref() == Some("--bench-audio") {
        return match bench::parse_secs(std::env::args().nth(2).as_deref()) {
            Ok(secs) => bench::run(secs),
            Err(e) => {
                eprintln!("usage: davinci-fm --bench-audio [seconds]: {e}");
                ExitCode::FAILURE
            }
        };
    }

    let config = match Config::from_env() {
        Ok(c) => Arc::new(c),
        Err(e) => {
            error!("config error: {e}");
            return ExitCode::FAILURE;
        }
    };

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            error!(error = %e, "failed to start tokio runtime");
            return ExitCode::FAILURE;
        }
    };
    runtime.block_on(run(config))
}

async fn run(config: Arc<Config>) -> ExitCode {
    info!(
        version = web::VERSION,
        auto_leave_secs = config.auto_leave.as_secs(),
        muted_leave_secs = config.muted_leave.as_secs(),
        dedications = config.dedications.enabled,
        opus_bitrate = config.opus.bitrate,
        opus_complexity = config.opus.complexity,
        max_active_guilds = config.max_active_guilds,
        owners = config.owner_ids.len(),
        "starting DaVinci FM"
    );
    for entry in &config.owner_ids_invalid {
        warn!(entry = %entry, "OWNER_IDS entry is not a user id, ignored");
    }

    let http_client = match player::http_client() {
        Ok(c) => c,
        Err(e) => {
            error!(error = %e, "failed to build HTTP client");
            return ExitCode::FAILURE;
        }
    };
    let stats = Arc::new(Stats::default());
    // Same encoder cost when songbird has to re-encode (a guild's volume is not 100%).
    songbird::driver::set_opus_complexity(config.opus.complexity);
    let songbird = Songbird::serenity();
    // A hub per station (stations.txt): each opens one upstream connection, decoder and
    // Opus encoder for all its guilds and browsers, only while somebody listens to it
    // (README: "Scaling notes").
    let (radios, hub_events) = radios::Radios::new(
        station::all(),
        config.default_station,
        hub::IDLE_GRACE,
        |s| {
            Arc::new(upstream::HttpMp3::new(http_client.clone(), config.opus, s))
                as Arc<dyn hub::Source>
        },
    );
    let radios = Arc::new(radios);
    info!(
        stations = radios.len(),
        default = %station::all()[radios.default_index()].id,
        "stations (stations.txt, DEFAULT_STATION)"
    );
    // Sessions and per-guild settings survive restarts in a small JSON file. The website
    // alone has nothing to remember.
    let store = Arc::new(if config.web_only {
        Store::in_memory()
    } else {
        Store::open(&config.state_file)
    });
    let board = Arc::new(Board::new(config.dedications));
    // Dedication history (SQLite on its own thread). Never fatal: without it the bot
    // keeps dedications in memory only. The website alone has nothing to store.
    let db = Arc::new(if config.web_only {
        Db::disabled()
    } else {
        Db::open(&config.db_path).await
    });
    restore_dedications(&db, &board, &store, config.retention_days).await;
    tokio::spawn(purge_daily(
        db.clone(),
        board.clone(),
        config.retention_days,
    ));
    // Sound effects for /efect and the station-switch jingle, read once into memory
    // (about 1.2 MB). Never fatal. EFFECTS=0 loads neither.
    let effects = Arc::new(if config.web_only || !config.effects_enabled {
        effects::Effects::none()
    } else {
        effects::Effects::load(&config.effects_dir)
    });
    info!(
        enabled = config.effects_enabled,
        loaded = effects.list().len(),
        jingle = effects.jingle().is_some(),
        guild_cooldown_secs = config.effect_limits.guild.as_secs(),
        user_cooldown_secs = config.effect_limits.user.as_secs(),
        "sound effects (/efect, EFFECTS=0 disables)"
    );
    // The website's player taps the same hubs (README: "Web player").
    info!(
        enabled = config.web_player,
        max_listeners = config.web_listeners_max,
        "web player (/live, /live/<station>, WEB_PLAYER=0 disables)"
    );
    let player = Arc::new(Player::new(
        songbird.clone(),
        radios.clone(),
        store,
        board.clone(),
        db,
        stats.clone(),
        effects,
        &config,
    ));
    for (station, events) in hub_events {
        player.watch_hub(station, events);
    }

    {
        let config = config.clone();
        let stats = stats.clone();
        let radios = radios.clone();
        // Live numbers and dedications only exist where the bot runs.
        let live = (!config.web_only).then(|| player.clone() as Arc<dyn web::Live>);
        tokio::spawn(async move { web::serve(&config, stats, radios, live).await });
    }

    if config.web_only {
        info!("WEB_ONLY mode: serving the website only, no Discord connection");
        stats
            .ready
            .store(true, std::sync::atomic::Ordering::Relaxed);
        wait_for_shutdown().await;
        info!("bye");
        return ExitCode::SUCCESS;
    }

    // Voice packets are sent by songbird's pacer threads (README: "Jitter workaround").
    let pacer = songbird::driver::pacer::config();
    info!(
        enabled = pacer.enabled,
        delay_ms = pacer.delay.as_millis() as u64,
        threads = pacer.threads,
        pinned_cpus = %pacer.cpu_list(),
        "UDP pacer (jitter workaround, DFM_PACER=0 disables)"
    );

    let handler = Handler {
        player: player.clone(),
        config: config.clone(),
        stats: stats.clone(),
        commands_registered: AtomicBool::new(false),
        started: AtomicBool::new(false),
    };
    let intents = GatewayIntents::GUILDS | GatewayIntents::GUILD_VOICE_STATES;
    let mut client = match Client::builder(&config.token, intents)
        .event_handler(handler)
        .activity(activity(i18n::PRESENCE[0].0, i18n::PRESENCE[0].1))
        .register_songbird_with(songbird)
        .await
    {
        Ok(c) => c,
        Err(e) => {
            error!(error = %e, "failed to create Discord client");
            return ExitCode::FAILURE;
        }
    };

    let shard_manager = client.shard_manager.clone();
    let http = client.http.clone();
    tokio::spawn(rotate_presence(shard_manager.clone(), board));
    tokio::spawn(async move {
        wait_for_shutdown().await;
        info!("shutdown signal received, leaving voice channels");
        stats_not_ready(&stats);
        if tokio::time::timeout(Duration::from_secs(10), player.shutdown(&http))
            .await
            .is_err()
        {
            error!("shutdown cleanup timed out");
        }
        // Dedications accepted a moment ago are on disk before the process exits.
        if tokio::time::timeout(Duration::from_secs(5), player.db().flush())
            .await
            .is_err()
        {
            warn!("database flush timed out");
        }
        shard_manager.shutdown_all().await;
    });

    match client.start_autosharded().await {
        Ok(()) => {
            info!("bye");
            ExitCode::SUCCESS
        }
        Err(e) => {
            error!(error = %e, "Discord client stopped with an error");
            ExitCode::FAILURE
        }
    }
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Rows past `DEDICATION_RETENTION_DAYS` scanned for when restoring the website list:
/// some may be skipped (guild switched off, text refused by today's filter).
const RESTORE_SCAN: usize = 5 * dedication::SITE_MAX;

/// At startup: deletes rows past the retention, then puts the most recent public ones
/// back on the website list (not in the status, never as "La microfon").
async fn restore_dedications(db: &Db, board: &Board, store: &Store, retention_days: u64) {
    if !db.is_enabled() {
        return;
    }
    let cutoff = db::cutoff(unix_now(), retention_days);
    if let Some(n) = db.purge(cutoff).await {
        info!(deleted = n, retention_days, "old dedications deleted");
    }
    if let Some(rows) = db.recent_public(RESTORE_SCAN).await {
        let restored = board.restore(rows, |g| store.dedications(g));
        info!(restored, "website dedications restored");
    }
}

/// Retention while running: once a day, stored rows and website entries older than
/// `DEDICATION_RETENTION_DAYS` go.
async fn purge_daily(db: Arc<Db>, board: Arc<Board>, retention_days: u64) {
    let mut every = tokio::time::interval_at(
        tokio::time::Instant::now() + db::PURGE_EVERY,
        db::PURGE_EVERY,
    );
    every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        every.tick().await;
        let cutoff = db::cutoff(unix_now(), retention_days);
        board.purge_before(u64::try_from(cutoff).unwrap_or(0));
        if let Some(n) = db.purge(cutoff).await {
            info!(deleted = n, retention_days, "old dedications deleted");
        }
    }
}

fn activity(kind: PresenceKind, text: &str) -> ActivityData {
    match kind {
        PresenceKind::Listening => ActivityData::listening(text),
        PresenceKind::Playing => ActivityData::playing(text),
        PresenceKind::Watching => ActivityData::watching(text),
        PresenceKind::Custom => ActivityData::custom(text),
    }
}

/// Drives the bot's status (see `presence`): house lines every 5 minutes, never the same
/// twice in a row; a user's dedication (fixed template, sanitized names) as soon as it
/// may, for 2 minutes; at most one change a minute.
async fn rotate_presence(shard_manager: Arc<ShardManager>, board: Arc<Board>) {
    let mut line = 0; // the client starts with the first line
    let mut clock = presence::Clock::new(tokio::time::Instant::now().into_std());
    loop {
        let now = tokio::time::Instant::now().into_std();
        let next = match clock.next(now, board.has_pending(now), board.take_pulled()) {
            presence::Next::Dedication => match board.take_for_presence(now) {
                Some(d) => {
                    clock.shown_dedication(now);
                    ActivityData::custom(d.presence_text())
                }
                None => continue,
            },
            presence::Next::House => {
                clock.shown_house(now);
                board.off_air();
                line = i18n::pick_other(i18n::PRESENCE.len(), Some(line), i18n::random());
                activity(i18n::PRESENCE[line].0, i18n::PRESENCE[line].1)
            }
            presence::Next::WaitUntil(at) => {
                tokio::select! {
                    () = tokio::time::sleep_until(at.into()) => {}
                    () = board.news() => {}
                }
                continue;
            }
        };
        for runner in shard_manager.runners.lock().await.values() {
            runner.runner_tx.set_activity(Some(next.clone()));
        }
    }
}

fn stats_not_ready(stats: &Stats) {
    stats
        .ready
        .store(false, std::sync::atomic::Ordering::Relaxed);
}

async fn wait_for_shutdown() {
    let ctrl_c = async {
        if let Err(e) = tokio::signal::ctrl_c().await {
            error!(error = %e, "ctrl-c handler failed");
            std::future::pending::<()>().await;
        }
    };
    #[cfg(unix)]
    let term = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(e) => {
                error!(error = %e, "SIGTERM handler failed");
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! {
        () = ctrl_c => {},
        () = term => {},
    }
}

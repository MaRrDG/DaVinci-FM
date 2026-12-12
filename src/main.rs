//! DaVinci FM: streams live Radio Tequila into Discord voice channels.

mod commands;
mod config;
mod handler;
mod jitter;
mod nowplaying;
mod player;
mod station;
mod voice;
mod web;

use std::process::ExitCode;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use serenity::all::{ActivityData, GatewayIntents};
use serenity::Client;
use songbird::{SerenityInit, Songbird};
use tracing::{error, info};
use tracing_subscriber::EnvFilter;

use crate::config::Config;
use crate::handler::Handler;
use crate::player::Player;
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
        max_active_guilds = config.max_active_guilds,
        "starting DaVinci FM"
    );

    let http_client = match player::http_client() {
        Ok(c) => c,
        Err(e) => {
            error!(error = %e, "failed to build HTTP client");
            return ExitCode::FAILURE;
        }
    };
    let stats = Arc::new(Stats::default());
    let songbird = Songbird::serenity();
    let now_cache = Arc::new(nowplaying::NowCache::new(http_client.clone()));
    let player = Arc::new(Player::new(
        songbird.clone(),
        http_client,
        stats.clone(),
        &config,
    ));

    {
        let config = config.clone();
        let stats = stats.clone();
        tokio::spawn(async move { web::serve(&config, stats, now_cache).await });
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
    };
    let intents = GatewayIntents::GUILDS | GatewayIntents::GUILD_VOICE_STATES;
    let mut client = match Client::builder(&config.token, intents)
        .event_handler(handler)
        .activity(ActivityData::listening("/radio · DaVinci FM"))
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

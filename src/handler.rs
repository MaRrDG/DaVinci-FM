//! Serenity gateway event handler.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serenity::all::{
    Command, Context, EventHandler, Guild, GuildId, Interaction, Ready, UnavailableGuild,
    VoiceState,
};
use serenity::async_trait;
use tracing::{info, warn};

use crate::commands;
use crate::config::Config;
use crate::player::Player;
use crate::web::Stats;

/// How long after startup a saved session may still be resumed (its guild's data has to
/// arrive from the gateway first). After that it is forgotten.
const RESUME_WINDOW: Duration = Duration::from_secs(120);

pub struct Handler {
    pub player: Arc<Player>,
    pub config: Arc<Config>,
    pub stats: Arc<Stats>,
    pub commands_registered: AtomicBool,
    pub started: AtomicBool,
}

impl Handler {
    fn refresh_guild_count(&self, ctx: &Context) {
        self.stats
            .guilds
            .store(ctx.cache.guild_count(), Ordering::Relaxed);
    }

    async fn register_commands(&self, ctx: &Context) {
        if self.commands_registered.swap(true, Ordering::SeqCst) {
            return;
        }
        // Bulk overwrite: the registered set becomes exactly `definitions()`, so renamed
        // or removed commands disappear (globally and on the dev guild).
        match Command::set_global_commands(&ctx.http, commands::definitions(self.player.effects()))
            .await
        {
            Ok(cmds) => info!(count = cmds.len(), "global commands registered"),
            Err(e) => {
                warn!(error = %e, "global command registration failed");
                self.commands_registered.store(false, Ordering::SeqCst);
            }
        }
        // The full set on DEV_GUILD_ID, the owners' commands on OWNER_GUILD_ID only (one
        // overwrite per guild, merged when both are the same guild).
        for (id, set) in commands::guild_command_sets(
            self.config.dev_guild_id,
            self.config.owner_guild_id,
            self.player.effects(),
        ) {
            let guild_id = GuildId::new(id);
            match guild_id.set_commands(&ctx.http, set).await {
                Ok(cmds) => info!(%guild_id, count = cmds.len(), "guild commands registered"),
                Err(e) => warn!(%guild_id, error = %e, "guild command registration failed"),
            }
        }
    }

    /// Once per process, on the first READY.
    fn on_first_ready(&self, ready: &Ready) {
        if self.started.swap(true, Ordering::SeqCst) {
            return;
        }
        // With a single shard READY lists every guild the bot is in: state kept for any
        // other guild belongs to a server that removed the bot while it was offline.
        if ready.shard.is_none_or(|s| s.total == 1) {
            let present: HashSet<u64> = ready.guilds.iter().map(|g| g.id.get()).collect();
            for guild in self.player.store().guilds() {
                if !present.contains(&guild) {
                    info!(
                        guild_id = guild,
                        "no longer in this guild, forgetting its state"
                    );
                    self.player.store().remove_guild(guild);
                }
            }
            // Their stored dedications go too.
            self.player.board().retain_guilds(|g| present.contains(&g));
            self.player.db().delete_guilds_except(present);
        }
        // Saved sessions are resumed guild by guild in `guild_create`, when the cache has
        // that guild's voice states. Whatever has not come back by then is dropped.
        let player = self.player.clone();
        tokio::spawn(async move {
            tokio::time::sleep(RESUME_WINDOW).await;
            player.forget_unresumed();
        });
    }
}

#[async_trait]
impl EventHandler for Handler {
    async fn ready(&self, ctx: Context, ready: Ready) {
        info!(user = %ready.user.name, guilds = ready.guilds.len(), "gateway ready");
        self.player.set_cache(&ctx.cache);
        self.refresh_guild_count(&ctx);
        self.on_first_ready(&ready);
        self.register_commands(&ctx).await;
        self.stats.ready.store(true, Ordering::Relaxed);
    }

    async fn guild_create(&self, ctx: Context, guild: Guild, _is_new: Option<bool>) {
        self.refresh_guild_count(&ctx);
        // The cache now holds this guild's channels and voice states.
        if self.player.store().playing(guild.id.get()).is_some() {
            let player = self.player.clone();
            tokio::spawn(async move { player.resume_guild(&ctx, guild.id).await });
        }
    }

    async fn guild_delete(&self, ctx: Context, incomplete: UnavailableGuild, _full: Option<Guild>) {
        self.refresh_guild_count(&ctx);
        // `unavailable` means a Discord outage, not a removal: keep state then.
        if !incomplete.unavailable {
            self.player.forget_guild(&ctx.http, incomplete.id).await;
        }
    }

    async fn voice_state_update(&self, ctx: Context, _old: Option<VoiceState>, new: VoiceState) {
        let Some(guild_id) = new.guild_id else {
            return;
        };
        self.player
            .on_voice_update(&ctx, guild_id, new.user_id, new.channel_id, new.mute)
            .await;
    }

    async fn interaction_create(&self, ctx: Context, interaction: Interaction) {
        match interaction {
            Interaction::Command(cmd) => {
                commands::handle(&ctx, &cmd, &self.player, &self.config).await;
            }
            Interaction::Autocomplete(cmd) => {
                commands::autocomplete(&ctx, &cmd, &self.player, &self.config).await;
            }
            _ => {}
        }
    }
}

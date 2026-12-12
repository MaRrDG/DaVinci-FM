//! Serenity gateway event handler.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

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

pub struct Handler {
    pub player: Arc<Player>,
    pub config: Arc<Config>,
    pub stats: Arc<Stats>,
    pub commands_registered: AtomicBool,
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
        match Command::set_global_commands(&ctx.http, commands::definitions()).await {
            Ok(cmds) => info!(count = cmds.len(), "global commands registered"),
            Err(e) => {
                warn!(error = %e, "global command registration failed");
                self.commands_registered.store(false, Ordering::SeqCst);
            }
        }
        if let Some(id) = self.config.dev_guild_id {
            let guild_id = GuildId::new(id);
            match guild_id
                .set_commands(&ctx.http, commands::definitions())
                .await
            {
                Ok(cmds) => info!(%guild_id, count = cmds.len(), "dev guild commands registered"),
                Err(e) => warn!(%guild_id, error = %e, "dev guild command registration failed"),
            }
        }
    }
}

#[async_trait]
impl EventHandler for Handler {
    async fn ready(&self, ctx: Context, ready: Ready) {
        info!(user = %ready.user.name, guilds = ready.guilds.len(), "gateway ready");
        self.refresh_guild_count(&ctx);
        self.register_commands(&ctx).await;
        self.stats.ready.store(true, Ordering::Relaxed);
    }

    async fn guild_create(&self, ctx: Context, _guild: Guild, _is_new: Option<bool>) {
        self.refresh_guild_count(&ctx);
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
            .on_voice_update(&ctx, guild_id, new.user_id, new.channel_id)
            .await;
    }

    async fn interaction_create(&self, ctx: Context, interaction: Interaction) {
        if let Interaction::Command(cmd) = interaction {
            commands::handle(&ctx, &cmd, &self.player, &self.config).await;
        }
    }
}

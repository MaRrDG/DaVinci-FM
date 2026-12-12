//! Slash command definitions and handlers.

use std::sync::Arc;

use serenity::all::{
    ChannelId, ChannelType, Colour, CommandInteraction, Context, CreateCommand, CreateEmbed,
    CreateEmbedFooter, CreateInteractionResponse, CreateInteractionResponseMessage,
    EditInteractionResponse, GuildChannel, GuildId, InteractionContext, Permissions, UserId,
};
use tracing::{debug, warn};

use crate::config::{Config, INVITE_URL};
use crate::player::{now_playing_embed, PlayError, PlayOutcome, Player};
use crate::voice;

/// All slash commands, for registration.
pub fn definitions() -> Vec<CreateCommand> {
    let guild_only = || vec![InteractionContext::Guild];
    vec![
        CreateCommand::new("radio")
            .description("Intră în canalul tău de voce și pornește manelele, non-stop")
            .contexts(guild_only()),
        CreateCommand::new("stop")
            .description("Oprește radioul și iese din canalul de voce")
            .contexts(guild_only()),
        CreateCommand::new("now")
            .description("Arată melodia care se aude acum")
            .contexts(guild_only()),
        CreateCommand::new("help")
            .description("Ajutor: comenzi și linkuri")
            .contexts(guild_only()),
    ]
}

pub async fn handle(
    ctx: &Context,
    cmd: &CommandInteraction,
    player: &Arc<Player>,
    config: &Config,
) {
    let result = match cmd.data.name.as_str() {
        "radio" => radio(ctx, cmd, player).await,
        "stop" => stop(ctx, cmd, player).await,
        "now" => now(ctx, cmd, player).await,
        "help" => help(ctx, cmd, config).await,
        other => {
            debug!(command = other, "unknown command");
            Ok(())
        }
    };
    if let Err(e) = result {
        warn!(guild_id = ?cmd.guild_id, command = %cmd.data.name, error = %e, "command failed");
    }
}

async fn reply(ctx: &Context, cmd: &CommandInteraction, text: &str) -> serenity::Result<()> {
    cmd.create_response(
        &ctx.http,
        CreateInteractionResponse::Message(
            CreateInteractionResponseMessage::new()
                .content(text)
                .ephemeral(true),
        ),
    )
    .await
}

async fn defer(ctx: &Context, cmd: &CommandInteraction) -> serenity::Result<()> {
    cmd.create_response(
        &ctx.http,
        CreateInteractionResponse::Defer(CreateInteractionResponseMessage::new().ephemeral(true)),
    )
    .await
}

async fn edit(ctx: &Context, cmd: &CommandInteraction, text: &str) -> serenity::Result<()> {
    cmd.edit_response(&ctx.http, EditInteractionResponse::new().content(text))
        .await
        .map(|_| ())
}

/// Guild id, cooldown check and deferral shared by /radio and /stop.
/// Returns `None` when the interaction was already answered.
async fn begin_guarded(
    ctx: &Context,
    cmd: &CommandInteraction,
    player: &Player,
) -> serenity::Result<Option<GuildId>> {
    let Some(guild_id) = cmd.guild_id else {
        reply(ctx, cmd, "Comanda funcționează doar pe un server.").await?;
        return Ok(None);
    };
    if let Some(left) = player.check_cooldown(guild_id) {
        let secs = left.as_secs_f32().ceil().max(1.0);
        reply(ctx, cmd, &format!("Prea repede. Mai așteaptă {secs:.0}s.")).await?;
        return Ok(None);
    }
    defer(ctx, cmd).await?;
    Ok(Some(guild_id))
}

/// Why the bot cannot join a voice channel.
enum JoinCheck {
    Ok(ChannelId),
    NotInVoice,
    Stage(ChannelId),
    NoPermission(ChannelId),
    Full(ChannelId),
    Unknown,
}

/// Facts read from the cache in one synchronous pass (no awaits while holding the guild).
struct VoiceFacts {
    user_channel: Option<ChannelId>,
    channel: Option<GuildChannel>,
    occupied: usize,
    bot_in_channel: bool,
    bot_member_cached: bool,
}

fn voice_facts(
    ctx: &Context,
    guild_id: GuildId,
    user_id: UserId,
    bot_id: UserId,
) -> Option<VoiceFacts> {
    let guild = ctx.cache.guild(guild_id)?;
    let user_channel = guild.voice_states.get(&user_id).and_then(|v| v.channel_id);
    let channel = user_channel.and_then(|c| guild.channels.get(&c).cloned());
    let in_channel = |uid: &UserId| {
        guild
            .voice_states
            .get(uid)
            .is_some_and(|v| v.channel_id.is_some() && v.channel_id == user_channel)
    };
    let occupied = guild
        .voice_states
        .values()
        .filter(|v| v.channel_id.is_some() && v.channel_id == user_channel && v.user_id != bot_id)
        .count();
    Some(VoiceFacts {
        user_channel,
        channel,
        occupied,
        bot_in_channel: in_channel(&bot_id),
        bot_member_cached: guild.members.contains_key(&bot_id),
    })
}

fn bot_permissions(
    ctx: &Context,
    guild_id: GuildId,
    channel: &GuildChannel,
    member: Option<&serenity::all::Member>,
) -> Option<Permissions> {
    let guild = ctx.cache.guild(guild_id)?;
    let bot_id = ctx.cache.current_user().id;
    let member = member.or_else(|| guild.members.get(&bot_id))?;
    Some(guild.user_permissions_in(channel, member))
}

async fn check_join(ctx: &Context, guild_id: GuildId, user_id: UserId) -> JoinCheck {
    let bot_id = ctx.cache.current_user().id;
    let Some(facts) = voice_facts(ctx, guild_id, user_id, bot_id) else {
        return JoinCheck::Unknown;
    };
    let Some(channel_id) = facts.user_channel else {
        return JoinCheck::NotInVoice;
    };
    let Some(channel) = facts.channel else {
        return JoinCheck::Unknown;
    };
    if channel.kind == ChannelType::Stage {
        return JoinCheck::Stage(channel_id);
    }
    // The bot's own member is normally cached from GUILD_CREATE; fetch it otherwise.
    let fetched = if facts.bot_member_cached {
        None
    } else {
        match guild_id.member(&ctx.http, bot_id).await {
            Ok(m) => Some(m),
            Err(e) => {
                warn!(%guild_id, error = %e, "could not fetch own member");
                return JoinCheck::Unknown;
            }
        }
    };
    let Some(perms) = bot_permissions(ctx, guild_id, &channel, fetched.as_ref()) else {
        return JoinCheck::Unknown;
    };
    if !perms.contains(Permissions::VIEW_CHANNEL | Permissions::CONNECT | Permissions::SPEAK) {
        return JoinCheck::NoPermission(channel_id);
    }
    let can_bypass = perms.contains(Permissions::MOVE_MEMBERS) || facts.bot_in_channel;
    if voice::channel_full(channel.user_limit, facts.occupied, can_bypass) {
        return JoinCheck::Full(channel_id);
    }
    JoinCheck::Ok(channel_id)
}

/// Whether the now-playing embed can be posted in the interaction's channel.
fn can_post_embed(cmd: &CommandInteraction) -> bool {
    let needed = Permissions::VIEW_CHANNEL | Permissions::SEND_MESSAGES | Permissions::EMBED_LINKS;
    cmd.app_permissions.is_some_and(|p| p.contains(needed))
}

async fn radio(
    ctx: &Context,
    cmd: &CommandInteraction,
    player: &Arc<Player>,
) -> serenity::Result<()> {
    let Some(guild_id) = begin_guarded(ctx, cmd, player).await? else {
        return Ok(());
    };

    let voice_channel = match check_join(ctx, guild_id, cmd.user.id).await {
        JoinCheck::Ok(c) => c,
        JoinCheck::NotInVoice => {
            return edit(ctx, cmd, "Intră mai întâi într-un canal de voce, apoi folosește `/radio`.").await
        }
        JoinCheck::Stage(c) => {
            return edit(
                ctx,
                cmd,
                &format!("Canalele Stage (<#{c}>) nu sunt suportate încă. Folosește un canal de voce obișnuit."),
            )
            .await
        }
        JoinCheck::NoPermission(c) => {
            return edit(
                ctx,
                cmd,
                &format!("Nu am voie să intru sau să vorbesc în <#{c}>. Am nevoie de permisiunile **Connect** și **Speak**."),
            )
            .await
        }
        JoinCheck::Full(c) => return edit(ctx, cmd, &format!("Canalul <#{c}> este plin.")).await,
        JoinCheck::Unknown => {
            return edit(ctx, cmd, "Nu pot verifica acum canalul de voce. Încearcă din nou în câteva secunde.").await
        }
    };

    let can_post = can_post_embed(cmd);
    if !can_post {
        debug!(%guild_id, channel = %cmd.channel_id, "no send/embed permission, playing without now-playing message");
    }
    let text = match player
        .play(ctx, guild_id, voice_channel, cmd.channel_id, can_post)
        .await
    {
        Ok(PlayOutcome::Started) => format!("Am pornit manelele în <#{voice_channel}>."),
        Ok(PlayOutcome::Moved) => format!("M-am mutat în <#{voice_channel}>."),
        Ok(PlayOutcome::AlreadyPlaying) => format!("Deja cânt în <#{voice_channel}>."),
        Err(PlayError::AtCapacity) => {
            "DaVinci FM cântă pe prea multe servere acum. Încearcă din nou puțin mai târziu."
                .to_owned()
        }
        Err(PlayError::Join) => {
            "Nu am reușit să intru în canalul de voce. Încearcă din nou.".to_owned()
        }
    };
    edit(ctx, cmd, &text).await
}

async fn stop(
    ctx: &Context,
    cmd: &CommandInteraction,
    player: &Arc<Player>,
) -> serenity::Result<()> {
    let Some(guild_id) = begin_guarded(ctx, cmd, player).await? else {
        return Ok(());
    };
    let text = if player.stop(&ctx.http, guild_id).await {
        "Gata, am oprit. Pa!"
    } else {
        "Nu cânt nimic acum."
    };
    edit(ctx, cmd, text).await
}

async fn now(
    ctx: &Context,
    cmd: &CommandInteraction,
    player: &Arc<Player>,
) -> serenity::Result<()> {
    let Some(guild_id) = cmd.guild_id else {
        return reply(ctx, cmd, "Comanda funcționează doar pe un server.").await;
    };
    // The guild lock can be held by a voice join for a few seconds: defer first.
    defer(ctx, cmd).await?;
    match player.now(guild_id).await {
        Some(song) => {
            let embed = now_playing_embed(Some(song.as_deref().unwrap_or("încă nu știu melodia")));
            cmd.edit_response(&ctx.http, EditInteractionResponse::new().embed(embed))
                .await
                .map(|_| ())
        }
        None => {
            edit(
                ctx,
                cmd,
                "Nu cânt nimic acum. Pornește radioul cu `/radio`.",
            )
            .await
        }
    }
}

pub fn help_embed(config: &Config) -> CreateEmbed {
    let site = &config.site_url;
    CreateEmbed::new()
        .title("DaVinci FM · Ajutor")
        .description("Manele non-stop, direct în canalul tău de voce.")
        .field(
            "Comenzi",
            "`/radio` intră în canalul tău de voce și pornește manelele\n\
             `/stop` oprește muzica și iese din canal\n\
             `/now` melodia care se aude acum\n\
             `/help` acest mesaj",
            false,
        )
        .field(
            "Linkuri",
            format!(
                "[Site]({site}) · [Adaugă pe server]({INVITE_URL}) · [Termeni]({site}/terms) · [Confidențialitate]({site}/privacy)"
            ),
            false,
        )
        .colour(Colour::new(0xF39C12))
        .footer(CreateEmbedFooter::new("Botul iese singur când rămâne singur în canal."))
}

async fn help(ctx: &Context, cmd: &CommandInteraction, config: &Config) -> serenity::Result<()> {
    cmd.create_response(
        &ctx.http,
        CreateInteractionResponse::Message(
            CreateInteractionResponseMessage::new()
                .embed(help_embed(config))
                .ephemeral(true),
        ),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn definitions_cover_all_commands_without_options() {
        let json = serde_json::to_value(definitions()).unwrap();
        let cmds = json.as_array().unwrap();
        let names: Vec<&str> = cmds.iter().filter_map(|c| c["name"].as_str()).collect();
        assert_eq!(names, ["radio", "stop", "now", "help"]);
        for c in cmds {
            let opts = c["options"].as_array().map_or(0, Vec::len);
            assert_eq!(opts, 0, "{} should take no options", c["name"]);
            let desc = c["description"].as_str().unwrap_or_default();
            assert!(!desc.is_empty() && desc.chars().count() <= 100);
        }
    }

    #[test]
    fn help_links_to_site_terms_privacy() {
        let cfg = Config::from_lookup(|k| (k == "DISCORD_TOKEN").then(|| "t".to_owned())).unwrap();
        let json = serde_json::to_value(help_embed(&cfg)).unwrap();
        let links = json["fields"][1]["value"].as_str().unwrap();
        assert!(links.contains("https://davinci-fm.mario-theodor.ro/terms"));
        assert!(links.contains("https://davinci-fm.mario-theodor.ro/privacy"));
        assert!(links.contains(INVITE_URL));
        assert!(!json.to_string().contains("Posturi"));
    }

    #[test]
    fn user_facing_text_has_no_emoji_or_station_name() {
        let cfg = Config::from_lookup(|k| (k == "DISCORD_TOKEN").then(|| "t".to_owned())).unwrap();
        let texts = [
            serde_json::to_string(&help_embed(&cfg)).unwrap(),
            serde_json::to_string(&now_playing_embed(Some("Song"))).unwrap(),
            serde_json::to_string(&now_playing_embed(None)).unwrap(),
            serde_json::to_string(&definitions()).unwrap(),
            include_str!("commands.rs")
                .lines()
                .filter(|l| !l.trim_start().starts_with("//"))
                .collect::<Vec<_>>()
                .join("\n"),
        ];
        for t in &texts {
            assert!(
                !t.chars().any(|c| ('\u{1F000}'..='\u{1FAFF}').contains(&c)
                    || ('\u{2600}'..='\u{27BF}').contains(&c)),
                "emoji in {t:.80}"
            );
        }
        for t in &texts[..4] {
            assert!(
                !t.to_lowercase().contains("tequila"),
                "station named in {t:.80}"
            );
        }
        let np = serde_json::to_value(now_playing_embed(Some("X - Y"))).unwrap();
        assert_eq!(np["title"], "DaVinci FM · Live");
        assert_eq!(np["description"], "Acum: X - Y");
    }
}

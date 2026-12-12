//! Slash command definitions and handlers. The bot speaks Romanian only: command names,
//! descriptions and replies are Romanian, with no localizations. All wording comes from
//! `i18n`.

use std::sync::Arc;

use serenity::all::{
    AutocompleteChoice, ChannelId, ChannelType, Colour, CommandDataOptionValue, CommandInteraction,
    CommandOptionType, Context, CreateAutocompleteResponse, CreateCommand, CreateCommandOption,
    CreateEmbed, CreateEmbedFooter, CreateInteractionResponse, CreateInteractionResponseMessage,
    EditInteractionResponse, GuildChannel, GuildId, InteractionContext, Permissions, UserId,
};
use tracing::{debug, warn};

use crate::config::{Config, INVITE_URL};
use crate::dedication::{self, Dedication, Limited, Message};
use crate::i18n::{self, Key};
use crate::moderation;
use crate::player::{now_embed, DedicateOutcome, PlayError, PlayOutcome, Player, VolumeOutcome};
use crate::voice;

/// Command and option names, as registered and as dispatched.
pub mod names {
    pub const RADIO: &str = "radio";
    pub const STOP: &str = "stop";
    pub const NOW: &str = "acum";
    pub const HELP: &str = "ajutor";
    pub const VOLUME: &str = "volum";
    pub const LEVEL: &str = "nivel";
    pub const DEDICATION: &str = "dedicatie";
    pub const FOR: &str = "pentru";
    pub const MESSAGE: &str = "mesaj";
    pub const STATE: &str = "stare";
    /// Values of the `stare` choices.
    pub const ON: &str = "on";
    pub const OFF: &str = "off";
}

fn command(name: &str, description: Key) -> CreateCommand {
    CreateCommand::new(name)
        .description(i18n::plain(description))
        .contexts(vec![InteractionContext::Guild])
}

fn option(kind: CommandOptionType, name: &str, description: Key) -> CreateCommandOption {
    CreateCommandOption::new(kind, name, i18n::plain(description))
}

/// All slash commands, for registration. Registering them replaces the whole set (bulk
/// overwrite), so commands no longer listed here disappear.
pub fn definitions() -> Vec<CreateCommand> {
    vec![
        command(names::RADIO, Key::CmdRadio),
        command(names::STOP, Key::CmdStop),
        command(names::NOW, Key::CmdNow),
        command(names::HELP, Key::CmdHelp),
        command(names::VOLUME, Key::CmdVolume).add_option(
            option(CommandOptionType::Integer, names::LEVEL, Key::OptLevel)
                .min_int_value(u64::from(voice::MIN_VOLUME))
                .max_int_value(u64::from(voice::MAX_VOLUME))
                .required(true),
        ),
        command(names::DEDICATION, Key::CmdDedication)
            .add_option(option(CommandOptionType::User, names::FOR, Key::OptFor))
            .add_option(
                option(CommandOptionType::String, names::MESSAGE, Key::OptMessage)
                    .set_autocomplete(true)
                    .min_length(1)
                    // Owners may write up to 200; everyone else is held to 80 by the filter.
                    .max_length(moderation::OWNER_MAX_TEXT_CHARS as u16),
            )
            .add_option(
                option(CommandOptionType::String, names::STATE, Key::OptState)
                    .add_string_choice(i18n::plain(Key::StateOn), names::ON)
                    .add_string_choice(i18n::plain(Key::StateOff), names::OFF),
            ),
    ]
}

pub async fn handle(
    ctx: &Context,
    cmd: &CommandInteraction,
    player: &Arc<Player>,
    config: &Config,
) {
    let result = match cmd.data.name.as_str() {
        names::RADIO => radio(ctx, cmd, player).await,
        names::STOP => stop(ctx, cmd, player).await,
        names::NOW => now(ctx, cmd, player).await,
        names::HELP => help(ctx, cmd, config).await,
        names::VOLUME => volume(ctx, cmd, player).await,
        names::DEDICATION => dedicate(ctx, cmd, player, config).await,
        other => {
            debug!(command = other, "unknown command");
            Ok(())
        }
    };
    if let Err(e) = result {
        warn!(guild_id = ?cmd.guild_id, command = %cmd.data.name, error = %e, "command failed");
    }
}

/// The autocomplete answer for what has been typed so far (pure, for tests).
pub fn autocomplete_choices(command: &str, option: &str, typed: &str) -> Vec<AutocompleteChoice> {
    if command != names::DEDICATION || option != names::MESSAGE {
        return Vec::new();
    }
    dedication::suggest(typed, i18n::random())
        .into_iter()
        .map(|line| AutocompleteChoice::new(line, line))
        .collect()
}

/// Autocomplete requests: answered at once from memory (Discord allows 3 s).
pub async fn autocomplete(ctx: &Context, cmd: &CommandInteraction) {
    let Some(focused) = cmd.data.autocomplete() else {
        return;
    };
    let choices = autocomplete_choices(&cmd.data.name, focused.name, focused.value);
    let response = CreateInteractionResponse::Autocomplete(
        CreateAutocompleteResponse::new().set_choices(choices),
    );
    if let Err(e) = cmd.create_response(&ctx.http, response).await {
        debug!(guild_id = ?cmd.guild_id, error = %e, "autocomplete answer failed");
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
        reply(ctx, cmd, &i18n::say(Key::GuildOnly, &[])).await?;
        return Ok(None);
    };
    if let Some(left) = player.check_cooldown(guild_id) {
        let secs = format!("{:.0}", left.as_secs_f32().ceil().max(1.0));
        reply(ctx, cmd, &i18n::say(Key::Cooldown, &[("n", &secs)])).await?;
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

/// The voice channel the user is in, according to the cache.
fn user_voice_channel(ctx: &Context, guild_id: GuildId, user_id: UserId) -> Option<ChannelId> {
    ctx.cache
        .guild(guild_id)?
        .voice_states
        .get(&user_id)
        .and_then(|v| v.channel_id)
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

/// Whether the Live embed can be posted in the interaction's channel.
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
    let at = |key: Key, c: ChannelId| player.line(guild_id, key, &[("c", &c.to_string())]);

    let voice_channel = match check_join(ctx, guild_id, cmd.user.id).await {
        JoinCheck::Ok(c) => c,
        JoinCheck::NotInVoice => {
            return edit(ctx, cmd, &player.line(guild_id, Key::NotInVoice, &[])).await
        }
        JoinCheck::Stage(c) => return edit(ctx, cmd, &at(Key::Stage, c)).await,
        JoinCheck::NoPermission(c) => return edit(ctx, cmd, &at(Key::NoPermission, c)).await,
        JoinCheck::Full(c) => return edit(ctx, cmd, &at(Key::Full, c)).await,
        JoinCheck::Unknown => return edit(ctx, cmd, &i18n::say(Key::CannotCheck, &[])).await,
    };

    let can_post = can_post_embed(cmd);
    if !can_post {
        debug!(%guild_id, channel = %cmd.channel_id, "no send/embed permission, playing without the Live message");
    }
    let text = match player
        .play(ctx, guild_id, voice_channel, cmd.channel_id, can_post)
        .await
    {
        Ok(PlayOutcome::Started) => at(Key::Started, voice_channel),
        Ok(PlayOutcome::Moved) => at(Key::Moved, voice_channel),
        Ok(PlayOutcome::AlreadyPlaying) => at(Key::AlreadyPlaying, voice_channel),
        Err(PlayError::AtCapacity) => i18n::say(Key::AtCapacity, &[]),
        Err(PlayError::Join) => i18n::say(Key::JoinFailed, &[]),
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
    let key = if player.stop(&ctx.http, guild_id).await {
        Key::Stopped
    } else {
        Key::NothingPlaying
    };
    edit(ctx, cmd, &player.line(guild_id, key, &[])).await
}

async fn now(
    ctx: &Context,
    cmd: &CommandInteraction,
    player: &Arc<Player>,
) -> serenity::Result<()> {
    let Some(guild_id) = cmd.guild_id else {
        return reply(ctx, cmd, &i18n::say(Key::GuildOnly, &[])).await;
    };
    // The guild lock can be held by a voice join for a few seconds: defer first.
    defer(ctx, cmd).await?;
    match player.now(guild_id).await {
        Some(info) => cmd
            .edit_response(
                &ctx.http,
                EditInteractionResponse::new().embed(now_embed(&info)),
            )
            .await
            .map(|_| ()),
        None => edit(ctx, cmd, &i18n::say(Key::NothingPlayingHint, &[])).await,
    }
}

fn int_option(cmd: &CommandInteraction, name: &str) -> Option<i64> {
    cmd.data.options.iter().find_map(|o| match o.value {
        CommandDataOptionValue::Integer(v) if o.name == name => Some(v),
        _ => None,
    })
}

fn str_option<'a>(cmd: &'a CommandInteraction, name: &str) -> Option<&'a str> {
    cmd.data.options.iter().find_map(|o| match &o.value {
        CommandDataOptionValue::String(v) if o.name == name => Some(v.as_str()),
        _ => None,
    })
}

async fn volume(
    ctx: &Context,
    cmd: &CommandInteraction,
    player: &Arc<Player>,
) -> serenity::Result<()> {
    let Some(guild_id) = cmd.guild_id else {
        return reply(ctx, cmd, &i18n::say(Key::GuildOnly, &[])).await;
    };
    let Some(level) = int_option(cmd, names::LEVEL).and_then(voice::parse_volume) else {
        return reply(ctx, cmd, &i18n::say(Key::VolumeInvalid, &[])).await;
    };
    defer(ctx, cmd).await?;
    let caller_channel = user_voice_channel(ctx, guild_id, cmd.user.id);
    let n = level.to_string();
    let text = match player.set_volume(guild_id, caller_channel, level).await {
        VolumeOutcome::Applied => player.line(guild_id, i18n::volume_key(level), &[("n", &n)]),
        VolumeOutcome::Stored => i18n::say(Key::VolumeStored, &[("n", &n)]),
        VolumeOutcome::NotInChannel(c) => {
            i18n::say(Key::VolumeNotInChannel, &[("c", &c.to_string())])
        }
    };
    edit(ctx, cmd, &text).await
}

/// Server display name: nickname, else global display name, else username.
fn display_name(nick: Option<&str>, user: &serenity::all::User) -> String {
    nick.or(user.global_name.as_deref())
        .unwrap_or(&user.name)
        .to_owned()
}

async fn dedicate(
    ctx: &Context,
    cmd: &CommandInteraction,
    player: &Arc<Player>,
    config: &Config,
) -> serenity::Result<()> {
    let Some(guild_id) = cmd.guild_id else {
        return reply(ctx, cmd, &i18n::say(Key::GuildOnly, &[])).await;
    };
    let say = |key: Key| i18n::say(key, &[]);
    // `/dedicatie stare:on|off`: the server switch (admins and owners).
    if str_option(cmd, names::STATE).is_some() {
        return dedications(ctx, cmd, player, config).await;
    }
    let has_target = cmd.data.options.iter().any(|o| o.name == names::FOR);
    let has_message = str_option(cmd, names::MESSAGE).is_some();
    if !player.board().switches().enabled {
        return reply(ctx, cmd, &say(Key::DedicationsOffGlobal)).await;
    }
    if !player.store().dedications(guild_id.get()) {
        return reply(ctx, cmd, &say(Key::DedicationsOffHere)).await;
    }
    // Plain `/dedicatie`: what is being read out on this server right now.
    if !has_target && !has_message {
        let text = match player.current_dedication(guild_id).await {
            Some(line) => i18n::say(Key::DedicationNow, &[("d", &line)]),
            None => say(Key::DedicationNowNone),
        };
        return reply(ctx, cmd, &text).await;
    }
    if !has_target || !has_message {
        return reply(ctx, cmd, &say(Key::DedicationUsage)).await;
    }

    // Target: a human member of this guild.
    let target_id = cmd.data.options.iter().find_map(|o| match o.value {
        CommandDataOptionValue::User(id) if o.name == names::FOR => Some(id),
        _ => None,
    });
    let resolved = &cmd.data.resolved;
    let target =
        target_id.and_then(|id| Some((resolved.users.get(&id)?, resolved.members.get(&id)?)));
    let Some((target_user, target_member)) = target else {
        return reply(ctx, cmd, &say(Key::DedicationTargetMissing)).await;
    };
    if target_user.bot {
        return reply(ctx, cmd, &say(Key::DedicationTargetBot)).await;
    }
    // A preset line (typed or picked from the suggestions) or the user's own words,
    // which must pass the filter.
    let owner = config.is_owner(cmd.user.id.get());
    let raw = str_option(cmd, names::MESSAGE).unwrap_or_default();
    let classified = if owner {
        Message::classify_owner(raw)
    } else {
        Message::classify(raw)
    };
    let message = match classified {
        Ok(message) => {
            debug!(%guild_id, preset = message.is_preset(), "dedication message accepted");
            message
        }
        Err(refused) => {
            debug!(%guild_id, user_id = %cmd.user.id, why = ?refused.why, rule = refused.rule, "dedication text refused");
            return reply(ctx, cmd, &say(refused.why.key())).await;
        }
    };

    let author_nick = cmd.member.as_ref().and_then(|m| m.nick.as_deref());
    let dedication = Dedication::new(
        &display_name(author_nick, &cmd.user),
        &display_name(target_member.nick.as_deref(), target_user),
        message,
    );
    defer(ctx, cmd).await?;
    let caller_channel = user_voice_channel(ctx, guild_id, cmd.user.id);
    let text = match player
        .dedicate(guild_id, cmd.user.id, caller_channel, dedication, owner)
        .await
    {
        DedicateOutcome::Shown => player.line(guild_id, Key::DedicationAccepted, &[]),
        DedicateOutcome::Queued(n) => i18n::say(Key::DedicationQueued, &[("n", &n.to_string())]),
        DedicateOutcome::NotPlaying => say(Key::DedicationNotPlaying),
        DedicateOutcome::NotInChannel(c) => {
            i18n::say(Key::DedicationNotInChannel, &[("c", &c.to_string())])
        }
        DedicateOutcome::QueueFull => say(Key::DedicationQueueFull),
        DedicateOutcome::Limited(Limited::User(wait)) => i18n::say(
            Key::DedicationUserLimit,
            &[("n", &wait.as_secs().max(1).to_string())],
        ),
        DedicateOutcome::Limited(Limited::Guild) => say(Key::DedicationGuildLimit),
    };
    edit(ctx, cmd, &text).await
}

async fn dedications(
    ctx: &Context,
    cmd: &CommandInteraction,
    player: &Arc<Player>,
    config: &Config,
) -> serenity::Result<()> {
    let Some(guild_id) = cmd.guild_id else {
        return reply(ctx, cmd, &i18n::say(Key::GuildOnly, &[])).await;
    };
    // Server admins (Manage Server) and the bot owners may flip the switch.
    let allowed = config.is_owner(cmd.user.id.get())
        || cmd
            .member
            .as_ref()
            .and_then(|m| m.permissions)
            .is_some_and(|p| p.manage_guild());
    let on = match str_option(cmd, names::STATE) {
        Some(names::ON) if allowed => true,
        Some(names::OFF) if allowed => false,
        _ => return reply(ctx, cmd, &i18n::say(Key::DedicationsNeedPermission, &[])).await,
    };
    defer(ctx, cmd).await?;
    player.set_dedications(guild_id, on).await;
    let key = if on {
        Key::DedicationsTurnedOn
    } else {
        Key::DedicationsTurnedOff
    };
    edit(ctx, cmd, &i18n::say(key, &[])).await
}

/// `/ajutor`: the commands as the "Meniu VIP" price list, like the website.
pub fn help_embed(config: &Config) -> CreateEmbed {
    let menu = format!(
        "{}\n\n*{}*",
        i18n::plain(Key::HelpMenu),
        i18n::plain(Key::HelpBill)
    );
    CreateEmbed::new()
        .title(i18n::plain(Key::HelpTitle))
        .description(i18n::plain(Key::HelpIntro))
        .field(i18n::plain(Key::HelpMenuTitle), menu, false)
        .field(
            i18n::plain(Key::HelpLinksTitle),
            i18n::nth(
                Key::HelpLinks,
                0,
                &[("site", &config.site_url), ("invite", INVITE_URL)],
            ),
            false,
        )
        .colour(Colour::new(0xF39C12))
        .footer(CreateEmbedFooter::new(i18n::plain(Key::HelpFooter)))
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
    use crate::player::{live_embed, NowInfo};

    fn cfg() -> Config {
        Config::from_lookup(|k| (k == "DISCORD_TOKEN").then(|| "t".to_owned())).unwrap()
    }

    #[test]
    fn definitions_are_romanian_without_localizations() {
        let json = serde_json::to_value(definitions()).unwrap();
        let cmds = json.as_array().unwrap();
        let names: Vec<&str> = cmds.iter().filter_map(|c| c["name"].as_str()).collect();
        assert_eq!(
            names,
            ["radio", "stop", "acum", "ajutor", "volum", "dedicatie"]
        );
        // No localizations anywhere: every client sees the Romanian names.
        for c in cmds.iter().chain(
            cmds.iter()
                .flat_map(|c| c["options"].as_array().into_iter().flatten()),
        ) {
            for key in ["name_localizations", "description_localizations"] {
                assert!(
                    c.get(key)
                        .is_none_or(|l| l.as_object().is_none_or(serde_json::Map::is_empty)),
                    "{key} on {}",
                    c["name"]
                );
            }
        }
        for c in cmds {
            let name = c["name"].as_str().unwrap();
            // Discord: lower-case, no spaces, 1-32 characters.
            assert!(name
                .chars()
                .all(|ch| ch.is_ascii_lowercase() || ch == '-' || ch == '_'));
            let desc = c["description"].as_str().unwrap_or_default();
            assert!(!desc.is_empty() && desc.chars().count() <= 100, "{name}");
            let opts = c["options"].as_array().map_or(0, Vec::len);
            let expected = match name {
                "volum" => 1,
                "dedicatie" => 3,
                _ => 0,
            };
            assert_eq!(opts, expected, "{name} options");
            for o in c["options"].as_array().into_iter().flatten() {
                assert!(o["description"].as_str().unwrap().chars().count() <= 100);
            }
        }
        assert_eq!(
            cmds[0]["description"],
            "Intră în canalul tău de voce și pornește manelele, non-stop"
        );

        let level = &cmds[4]["options"][0];
        assert_eq!(level["name"], "nivel");
        assert_eq!(
            (level["min_value"].as_u64(), level["max_value"].as_u64()),
            (Some(1), Some(150))
        );
        assert_eq!(level["required"], true);

        let dedication = &cmds[5];
        assert_eq!(dedication["options"][0]["name"], "pentru");
        assert!(dedication["options"][0]
            .get("required")
            .is_none_or(|r| r == false));
        let message = &dedication["options"][1];
        assert_eq!(message["name"], "mesaj");
        assert_eq!(message["type"], 3, "free string");
        assert_eq!(message["autocomplete"], true);
        assert!(message.get("required").is_none_or(|r| r == false));
        assert_eq!(message["max_length"], 200);
        assert!(message
            .get("choices")
            .is_none_or(|c| c.as_array().is_none_or(Vec::is_empty)));

        assert!(dedication
            .get("default_member_permissions")
            .is_none_or(serde_json::Value::is_null));
        let state = &dedication["options"][2];
        assert_eq!(state["name"], "stare");
        let choices: Vec<(&str, &str)> = state["choices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| (c["name"].as_str().unwrap(), c["value"].as_str().unwrap()))
            .collect();
        assert_eq!(choices, [("on", "on"), ("off", "off")]);
    }

    #[test]
    fn autocomplete_suggests_presets_for_the_message_only() {
        let json = |c: Vec<AutocompleteChoice>| serde_json::to_value(c).unwrap();
        let hits = json(autocomplete_choices("dedicatie", "mesaj", "dusmani"));
        assert_eq!(hits.as_array().unwrap().len(), 1);
        assert_eq!(hits[0]["name"], "pentru dușmani, să moară de ciudă");
        assert_eq!(hits[0]["value"], "pentru dușmani, să moară de ciudă");
        let idle = autocomplete_choices("dedicatie", "mesaj", "");
        assert_eq!(idle.len(), dedication::IDLE_SUGGESTIONS);
        assert!(autocomplete_choices("dedicatie", "pentru", "a").is_empty());
        assert!(autocomplete_choices("volum", "mesaj", "a").is_empty());
        // Every suggestion, sent back as is, is a preset.
        for c in json(autocomplete_choices("dedicatie", "mesaj", "a"))
            .as_array()
            .unwrap()
        {
            let value = c["value"].as_str().unwrap();
            assert!(Message::classify(value).unwrap().is_preset(), "{value}");
        }
    }

    #[test]
    fn help_is_the_vip_menu_with_links() {
        let json = serde_json::to_value(help_embed(&cfg())).unwrap();
        assert_eq!(json["title"], "DaVinci FM · Meniu VIP");
        let menu = json["fields"][0]["value"].as_str().unwrap();
        for cmd in [
            "`/radio`",
            "`/stop`",
            "`/acum`",
            "`/ajutor`",
            "`/volum`",
            "`/dedicatie`",
            "`/dedicatie stare:on/off`",
        ] {
            assert!(menu.contains(cmd), "{cmd} missing");
        }
        for old in ["/now", "/help", "/volume", "/dedication`", "/dedications"] {
            assert!(!json.to_string().contains(old), "{old} still named");
        }
        assert!(menu.contains("Nota de plată: 0 lei"));
        let links = json["fields"][1]["value"].as_str().unwrap();
        assert!(links.contains("https://davinci-fm.mario-theodor.ro/terms"));
        assert!(links.contains("https://davinci-fm.mario-theodor.ro/privacy"));
        assert!(links.contains(INVITE_URL));
        assert!(!links.contains("{site}") && !links.contains("{invite}"));
    }

    #[test]
    fn user_facing_text_has_no_emoji_or_station_name() {
        let info = NowInfo {
            song: None,
            volume: 100,
        };
        let mut texts = vec![
            serde_json::to_string(&definitions()).unwrap(),
            serde_json::to_string(&help_embed(&cfg())).unwrap(),
            serde_json::to_string(&live_embed(Some("Song"), "line")).unwrap(),
            serde_json::to_string(&now_embed(&info)).unwrap(),
        ];
        let checked = texts.len();
        // Source files which hold or build user-facing text (comments aside).
        for source in [include_str!("commands.rs"), include_str!("i18n.rs")] {
            texts.push(
                source
                    .lines()
                    .filter(|l| !l.trim_start().starts_with("//"))
                    .collect::<Vec<_>>()
                    .join("\n"),
            );
        }
        for t in &texts {
            assert!(
                !t.chars().any(|c| ('\u{1F000}'..='\u{1FAFF}').contains(&c)
                    || ('\u{2600}'..='\u{27BF}').contains(&c)),
                "emoji in {t:.80}"
            );
        }
        for t in &texts[..checked] {
            assert!(
                !t.to_lowercase().contains("tequila"),
                "station named in {t:.80}"
            );
        }
    }

    #[test]
    fn display_name_prefers_the_server_nickname() {
        let mut user = serenity::all::User::default();
        user.name = "mario123".into();
        assert_eq!(display_name(None, &user), "mario123");
        user.global_name = Some("Mario".into());
        assert_eq!(display_name(None, &user), "Mario");
        assert_eq!(display_name(Some("Șefu"), &user), "Șefu");
    }
}

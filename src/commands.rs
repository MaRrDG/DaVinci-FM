//! Slash command definitions and handlers. All wording comes from `i18n`: replies follow
//! the invoking user's locale (`ro` -> Romanian, anything else -> English).

use std::sync::Arc;

use serenity::all::{
    ChannelId, ChannelType, Colour, CommandDataOptionValue, CommandInteraction, CommandOptionType,
    Context, CreateCommand, CreateCommandOption, CreateEmbed, CreateEmbedFooter,
    CreateInteractionResponse, CreateInteractionResponseMessage, EditInteractionResponse,
    GuildChannel, GuildId, InteractionContext, Permissions, UserId,
};
use tracing::{debug, warn};

use crate::config::{Config, INVITE_URL};
use crate::dedication::{self, Dedication, Limited};
use crate::i18n::{self, Key, Lang};
use crate::player::{now_embed, DedicateOutcome, PlayError, PlayOutcome, Player, VolumeOutcome};
use crate::voice;

/// Discord's locale code for Romanian.
const RO: &str = "ro";

fn command(name: &str, ro_name: Option<&str>, description: Key) -> CreateCommand {
    let cmd = CreateCommand::new(name)
        .description(i18n::plain(Lang::En, description))
        .description_localized(RO, i18n::plain(Lang::Ro, description))
        .contexts(vec![InteractionContext::Guild]);
    match ro_name {
        Some(ro) => cmd.name_localized(RO, ro),
        None => cmd,
    }
}

fn option(
    kind: CommandOptionType,
    name: &str,
    ro_name: &str,
    description: Key,
) -> CreateCommandOption {
    CreateCommandOption::new(kind, name, i18n::plain(Lang::En, description))
        .name_localized(RO, ro_name)
        .description_localized(RO, i18n::plain(Lang::Ro, description))
}

/// All slash commands, for registration: English by default, Romanian localizations.
pub fn definitions() -> Vec<CreateCommand> {
    let mut message = option(
        CommandOptionType::String,
        "message",
        "mesaj",
        Key::OptMessage,
    )
    .required(true);
    for preset in i18n::PRESETS {
        message = message.add_string_choice_localized(preset.en, preset.id, [(RO, preset.ro)]);
    }
    vec![
        command("radio", None, Key::CmdRadio),
        command("stop", None, Key::CmdStop),
        command("now", None, Key::CmdNow),
        command("help", None, Key::CmdHelp),
        command("volume", Some("volum"), Key::CmdVolume).add_option(
            option(CommandOptionType::Integer, "level", "nivel", Key::OptLevel)
                .min_int_value(u64::from(voice::MIN_VOLUME))
                .max_int_value(u64::from(voice::MAX_VOLUME))
                .required(true),
        ),
        command("dedication", Some("dedicatie"), Key::CmdDedication)
            .add_option(
                option(CommandOptionType::User, "for", "pentru", Key::OptFor).required(true),
            )
            .add_option(message)
            .add_option(
                option(CommandOptionType::String, "text", "text", Key::OptText)
                    .max_length(dedication::MAX_TEXT_CHARS as u16)
                    .required(false),
            ),
        command("dedications", Some("dedicatii"), Key::CmdDedications)
            .default_member_permissions(Permissions::MANAGE_GUILD)
            .add_option(
                option(CommandOptionType::String, "state", "stare", Key::OptState)
                    .add_string_choice_localized(
                        i18n::plain(Lang::En, Key::StateOn),
                        "on",
                        [(RO, i18n::plain(Lang::Ro, Key::StateOn))],
                    )
                    .add_string_choice_localized(
                        i18n::plain(Lang::En, Key::StateOff),
                        "off",
                        [(RO, i18n::plain(Lang::Ro, Key::StateOff))],
                    )
                    .required(true),
            ),
    ]
}

pub async fn handle(
    ctx: &Context,
    cmd: &CommandInteraction,
    player: &Arc<Player>,
    config: &Config,
) {
    let lang = Lang::from_locale(&cmd.locale);
    let result = match cmd.data.name.as_str() {
        "radio" => radio(ctx, cmd, player, lang).await,
        "stop" => stop(ctx, cmd, player, lang).await,
        "now" => now(ctx, cmd, player, lang).await,
        "help" => help(ctx, cmd, config, lang).await,
        "volume" => volume(ctx, cmd, player, lang).await,
        "dedication" => dedicate(ctx, cmd, player, lang).await,
        "dedications" => dedications(ctx, cmd, player, lang).await,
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
    lang: Lang,
) -> serenity::Result<Option<GuildId>> {
    let Some(guild_id) = cmd.guild_id else {
        reply(ctx, cmd, &i18n::say(lang, Key::GuildOnly, &[])).await?;
        return Ok(None);
    };
    if let Some(left) = player.check_cooldown(guild_id) {
        let secs = format!("{:.0}", left.as_secs_f32().ceil().max(1.0));
        reply(ctx, cmd, &i18n::say(lang, Key::Cooldown, &[("n", &secs)])).await?;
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
    lang: Lang,
) -> serenity::Result<()> {
    let Some(guild_id) = begin_guarded(ctx, cmd, player, lang).await? else {
        return Ok(());
    };
    let at = |key: Key, c: ChannelId| player.line(guild_id, lang, key, &[("c", &c.to_string())]);

    let voice_channel = match check_join(ctx, guild_id, cmd.user.id).await {
        JoinCheck::Ok(c) => c,
        JoinCheck::NotInVoice => {
            return edit(ctx, cmd, &player.line(guild_id, lang, Key::NotInVoice, &[])).await
        }
        JoinCheck::Stage(c) => return edit(ctx, cmd, &at(Key::Stage, c)).await,
        JoinCheck::NoPermission(c) => return edit(ctx, cmd, &at(Key::NoPermission, c)).await,
        JoinCheck::Full(c) => return edit(ctx, cmd, &at(Key::Full, c)).await,
        JoinCheck::Unknown => return edit(ctx, cmd, &i18n::say(lang, Key::CannotCheck, &[])).await,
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
        Err(PlayError::AtCapacity) => i18n::say(lang, Key::AtCapacity, &[]),
        Err(PlayError::Join) => i18n::say(lang, Key::JoinFailed, &[]),
    };
    edit(ctx, cmd, &text).await
}

async fn stop(
    ctx: &Context,
    cmd: &CommandInteraction,
    player: &Arc<Player>,
    lang: Lang,
) -> serenity::Result<()> {
    let Some(guild_id) = begin_guarded(ctx, cmd, player, lang).await? else {
        return Ok(());
    };
    let key = if player.stop(&ctx.http, guild_id).await {
        Key::Stopped
    } else {
        Key::NothingPlaying
    };
    edit(ctx, cmd, &player.line(guild_id, lang, key, &[])).await
}

async fn now(
    ctx: &Context,
    cmd: &CommandInteraction,
    player: &Arc<Player>,
    lang: Lang,
) -> serenity::Result<()> {
    let Some(guild_id) = cmd.guild_id else {
        return reply(ctx, cmd, &i18n::say(lang, Key::GuildOnly, &[])).await;
    };
    // The guild lock can be held by a voice join for a few seconds: defer first.
    defer(ctx, cmd).await?;
    match player.now(guild_id).await {
        Some(info) => cmd
            .edit_response(
                &ctx.http,
                EditInteractionResponse::new().embed(now_embed(lang, &info)),
            )
            .await
            .map(|_| ()),
        None => edit(ctx, cmd, &i18n::say(lang, Key::NothingPlayingHint, &[])).await,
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
    lang: Lang,
) -> serenity::Result<()> {
    let Some(guild_id) = cmd.guild_id else {
        return reply(ctx, cmd, &i18n::say(lang, Key::GuildOnly, &[])).await;
    };
    let Some(level) = int_option(cmd, "level").and_then(voice::parse_volume) else {
        return reply(ctx, cmd, &i18n::say(lang, Key::VolumeInvalid, &[])).await;
    };
    defer(ctx, cmd).await?;
    let caller_channel = user_voice_channel(ctx, guild_id, cmd.user.id);
    let n = level.to_string();
    let text = match player.set_volume(guild_id, caller_channel, level).await {
        VolumeOutcome::Applied => {
            player.line(guild_id, lang, i18n::volume_key(level), &[("n", &n)])
        }
        VolumeOutcome::Stored => i18n::say(lang, Key::VolumeStored, &[("n", &n)]),
        VolumeOutcome::NotInChannel(c) => {
            i18n::say(lang, Key::VolumeNotInChannel, &[("c", &c.to_string())])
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
    lang: Lang,
) -> serenity::Result<()> {
    let Some(guild_id) = cmd.guild_id else {
        return reply(ctx, cmd, &i18n::say(lang, Key::GuildOnly, &[])).await;
    };
    let say = |key: Key| i18n::say(lang, key, &[]);
    if !player.board().switches().enabled {
        return reply(ctx, cmd, &say(Key::DedicationsOffGlobal)).await;
    }
    if !player.store().dedications(guild_id.get()) {
        return reply(ctx, cmd, &say(Key::DedicationsOffHere)).await;
    }

    // Target: a human member of this guild.
    let target_id = cmd.data.options.iter().find_map(|o| match o.value {
        CommandDataOptionValue::User(id) if o.name == "for" => Some(id),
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
    let Some(preset) = str_option(cmd, "message").and_then(i18n::preset) else {
        return reply(ctx, cmd, &say(Key::DedicationTargetMissing)).await;
    };
    let text = match str_option(cmd, "text")
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        Some(raw) => match dedication::filter_text(raw) {
            Ok(text) => Some(text),
            Err(why) => {
                debug!(%guild_id, user_id = %cmd.user.id, ?why, "dedication text refused");
                return reply(ctx, cmd, &say(why.key())).await;
            }
        },
        None => None,
    };

    let author_nick = cmd.member.as_ref().and_then(|m| m.nick.as_deref());
    let dedication = Dedication::new(
        &display_name(author_nick, &cmd.user),
        &display_name(target_member.nick.as_deref(), target_user),
        preset,
        text,
    );
    defer(ctx, cmd).await?;
    let caller_channel = user_voice_channel(ctx, guild_id, cmd.user.id);
    let text = match player
        .dedicate(guild_id, cmd.user.id, caller_channel, dedication)
        .await
    {
        DedicateOutcome::Shown => player.line(guild_id, lang, Key::DedicationAccepted, &[]),
        DedicateOutcome::Queued(n) => {
            i18n::say(lang, Key::DedicationQueued, &[("n", &n.to_string())])
        }
        DedicateOutcome::NotPlaying => say(Key::DedicationNotPlaying),
        DedicateOutcome::NotInChannel(c) => {
            i18n::say(lang, Key::DedicationNotInChannel, &[("c", &c.to_string())])
        }
        DedicateOutcome::QueueFull => say(Key::DedicationQueueFull),
        DedicateOutcome::Limited(Limited::User(wait)) => i18n::say(
            lang,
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
    lang: Lang,
) -> serenity::Result<()> {
    let Some(guild_id) = cmd.guild_id else {
        return reply(ctx, cmd, &i18n::say(lang, Key::GuildOnly, &[])).await;
    };
    // Discord hides the command from members without Manage Server; check anyway, since
    // server admins can override command permissions.
    let allowed = cmd
        .member
        .as_ref()
        .and_then(|m| m.permissions)
        .is_some_and(|p| p.manage_guild());
    let on = match str_option(cmd, "state") {
        Some("on") if allowed => true,
        Some("off") if allowed => false,
        _ => {
            return reply(
                ctx,
                cmd,
                &i18n::say(lang, Key::DedicationsNeedPermission, &[]),
            )
            .await
        }
    };
    defer(ctx, cmd).await?;
    player.set_dedications(guild_id, on).await;
    let key = if on {
        Key::DedicationsTurnedOn
    } else {
        Key::DedicationsTurnedOff
    };
    edit(ctx, cmd, &i18n::say(lang, key, &[])).await
}

/// `/help`: the commands as the "Meniu VIP" price list, like the website.
pub fn help_embed(config: &Config, lang: Lang) -> CreateEmbed {
    let menu = format!(
        "{}\n\n*{}*",
        i18n::plain(lang, Key::HelpMenu),
        i18n::plain(lang, Key::HelpBill)
    );
    CreateEmbed::new()
        .title(i18n::plain(lang, Key::HelpTitle))
        .description(i18n::plain(lang, Key::HelpIntro))
        .field(i18n::plain(lang, Key::HelpMenuTitle), menu, false)
        .field(
            i18n::plain(lang, Key::HelpLinksTitle),
            i18n::nth(
                lang,
                Key::HelpLinks,
                0,
                &[("site", &config.site_url), ("invite", INVITE_URL)],
            ),
            false,
        )
        .colour(Colour::new(0xF39C12))
        .footer(CreateEmbedFooter::new(i18n::plain(lang, Key::HelpFooter)))
}

async fn help(
    ctx: &Context,
    cmd: &CommandInteraction,
    config: &Config,
    lang: Lang,
) -> serenity::Result<()> {
    cmd.create_response(
        &ctx.http,
        CreateInteractionResponse::Message(
            CreateInteractionResponseMessage::new()
                .embed(help_embed(config, lang))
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
    fn definitions_are_english_with_romanian_localizations() {
        let json = serde_json::to_value(definitions()).unwrap();
        let cmds = json.as_array().unwrap();
        let names: Vec<&str> = cmds.iter().filter_map(|c| c["name"].as_str()).collect();
        assert_eq!(
            names,
            [
                "radio",
                "stop",
                "now",
                "help",
                "volume",
                "dedication",
                "dedications"
            ]
        );
        for c in cmds {
            let desc = c["description"].as_str().unwrap_or_default();
            assert!(!desc.is_empty() && desc.chars().count() <= 100);
            let ro = c["description_localizations"]["ro"]
                .as_str()
                .unwrap_or_default();
            assert!(
                !ro.is_empty() && ro.chars().count() <= 100 && ro != desc,
                "{}",
                c["name"]
            );
            let opts = c["options"].as_array().map_or(0, Vec::len);
            let expected = match c["name"].as_str().unwrap() {
                "volume" | "dedications" => 1,
                "dedication" => 3,
                _ => 0,
            };
            assert_eq!(opts, expected, "{} options", c["name"]);
        }
        assert_eq!(
            cmds[0]["description"],
            "Join your voice channel and play manele, non-stop"
        );
        assert!(
            cmds[0]["name_localizations"].get("ro").is_none(),
            "radio keeps its name"
        );

        let volume = &cmds[4];
        assert_eq!(volume["name_localizations"]["ro"], "volum");
        let level = &volume["options"][0];
        assert_eq!(level["name"], "level");
        assert_eq!(level["name_localizations"]["ro"], "nivel");
        assert_eq!(
            (level["min_value"].as_u64(), level["max_value"].as_u64()),
            (Some(1), Some(150))
        );
        assert_eq!(level["required"], true);

        let dedication = &cmds[5];
        assert_eq!(dedication["name_localizations"]["ro"], "dedicatie");
        let message = &dedication["options"][1];
        let choices = message["choices"].as_array().unwrap();
        assert_eq!(choices.len(), i18n::PRESETS.len());
        assert!(choices.len() <= 25, "Discord allows 25 choices");
        for (choice, preset) in choices.iter().zip(i18n::PRESETS) {
            assert_eq!(choice["value"], preset.id);
            assert_eq!(choice["name"], preset.en);
            assert_eq!(choice["name_localizations"]["ro"], preset.ro);
        }
        assert_eq!(dedication["options"][2]["max_length"], 60);
        assert_eq!(dedication["options"][2]["required"], false);

        let admin = &cmds[6];
        assert_eq!(admin["name_localizations"]["ro"], "dedicatii");
        assert_eq!(
            admin["default_member_permissions"],
            Permissions::MANAGE_GUILD.bits().to_string()
        );
    }

    #[test]
    fn help_is_the_vip_menu_with_links_in_both_languages() {
        for lang in Lang::ALL {
            let json = serde_json::to_value(help_embed(&cfg(), lang)).unwrap();
            let menu = json["fields"][0]["value"].as_str().unwrap();
            for cmd in ["`/radio`", "`/stop`", "`/now`", "`/help`"] {
                assert!(menu.contains(cmd), "{cmd} missing ({lang:?})");
            }
            let links = json["fields"][1]["value"].as_str().unwrap();
            assert!(links.contains("https://davinci-fm.mario-theodor.ro/terms"));
            assert!(links.contains("https://davinci-fm.mario-theodor.ro/privacy"));
            assert!(links.contains(INVITE_URL));
            assert!(!json
                .to_string()
                .contains('{'.to_string().as_str().repeat(2).as_str()));
            assert!(!links.contains("{site}") && !links.contains("{invite}"));
        }
        let ro = serde_json::to_value(help_embed(&cfg(), Lang::Ro)).unwrap();
        assert_eq!(ro["title"], "DaVinci FM · Meniu VIP");
        let menu = ro["fields"][0]["value"].as_str().unwrap();
        assert!(menu.contains("`/volum`") && menu.contains("`/dedicatie`"));
        assert!(menu.contains("Nota de plată: 0 lei"));
        let en = serde_json::to_value(help_embed(&cfg(), Lang::En)).unwrap();
        assert_eq!(en["title"], "DaVinci FM · VIP Menu");
        let menu = en["fields"][0]["value"].as_str().unwrap();
        assert!(menu.contains("`/volume`") && menu.contains("`/dedication`"));
    }

    #[test]
    fn user_facing_text_has_no_emoji_or_station_name() {
        let info = NowInfo {
            song: None,
            volume: 100,
        };
        let mut texts = vec![serde_json::to_string(&definitions()).unwrap()];
        for lang in Lang::ALL {
            texts.push(serde_json::to_string(&help_embed(&cfg(), lang)).unwrap());
            texts.push(serde_json::to_string(&live_embed(lang, Some("Song"), "line")).unwrap());
            texts.push(serde_json::to_string(&now_embed(lang, &info)).unwrap());
        }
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

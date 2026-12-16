//! Slash command definitions and handlers. The bot speaks Romanian only: command names,
//! descriptions and replies are Romanian, with no localizations. All wording comes from
//! `i18n`.

use std::sync::Arc;
use std::time::Duration;

use serenity::all::{
    AutocompleteChoice, ChannelId, ChannelType, Colour, CommandDataOptionValue, CommandInteraction,
    CommandOptionType, Context, CreateAllowedMentions, CreateAutocompleteResponse, CreateCommand,
    CreateCommandOption, CreateEmbed, CreateEmbedFooter, CreateInteractionResponse,
    CreateInteractionResponseMessage, EditInteractionResponse, GuildChannel, GuildId,
    InteractionContext, Permissions, UserId,
};
use tracing::{debug, info, warn};

use crate::config::{Config, INVITE_URL};
use crate::db::Row;
use crate::dedication::{self, Dedication, Limited, Message, SiteEntry};
use crate::effects::{self, Effects, Refusal};
use crate::i18n::{self, Key};
use crate::moderation;
use crate::player::{
    now_embed, DedicateOutcome, EffectOutcome, PlayError, PlayOutcome, Played, Player,
    VolumeOutcome,
};
use crate::station;
use crate::voice;

/// Command and option names, as registered and as dispatched.
pub mod names {
    pub const RADIO: &str = "radio";
    /// `/radio`'s station option; its values are station ids from stations.txt.
    pub const STATION: &str = "cumetrie";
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
    /// Owners only, registered on `OWNER_GUILD_ID` alone.
    pub const REMOVE: &str = "sterge-dedicatie";
    pub const WHICH: &str = "care";
    pub const EFFECT: &str = "efect";
    pub const SOUND: &str = "sunet";
    /// Server settings, admins only.
    pub const SETTINGS: &str = "setari";
    /// `/setari`'s station-switch jingle switch (`on`/`off` choices).
    pub const JINGLE: &str = "jingle";
}

/// Stored dedications offered to `/sterge-dedicatie care:` (Discord takes 25 at most).
pub const REMOVE_CHOICES: usize = 25;
/// Discord's limit on an autocomplete choice's name.
const CHOICE_MAX_CHARS: usize = 100;

fn command(name: &str, description: Key) -> CreateCommand {
    CreateCommand::new(name)
        .description(i18n::plain(description))
        .contexts(vec![InteractionContext::Guild])
}

fn option(kind: CommandOptionType, name: &str, description: Key) -> CreateCommandOption {
    CreateCommandOption::new(kind, name, i18n::plain(description))
}

/// An on/off option named `name` (choices `on` and `off`).
fn switch_option(name: &str, description: Key) -> CreateCommandOption {
    option(CommandOptionType::String, name, description)
        .add_string_choice(i18n::plain(Key::StateOn), names::ON)
        .add_string_choice(i18n::plain(Key::StateOff), names::OFF)
}

/// The on/off option of a server switch (`/dedicatie stare:`, `/efect stare:`).
fn state_option(description: Key) -> CreateCommandOption {
    switch_option(names::STATE, description)
}

/// `/setari`: the server's settings, for its admins only. Discord hides it from members
/// without Manage Server (`default_member_permissions`; server admins can change that in
/// Integrations, so the handler checks again: [`can_change_settings`]).
fn settings_command() -> CreateCommand {
    command(names::SETTINGS, Key::CmdSettings)
        .default_member_permissions(Permissions::MANAGE_GUILD)
        .add_option(switch_option(names::JINGLE, Key::OptJingle))
}

/// `/efect`: `sunet` is a fixed list of the loaded effects (label shown, id sent back),
/// or autocomplete past 25 of them (or with none loaded).
fn effect_command(effects: &Effects) -> CreateCommand {
    let mut sound = option(CommandOptionType::String, names::SOUND, Key::OptSound);
    if effects.as_choices() {
        for e in effects.list() {
            sound = sound.add_string_choice(e.label.as_str(), e.id.as_str());
        }
    } else {
        sound = sound.set_autocomplete(true).max_length(100);
    }
    command(names::EFFECT, Key::CmdEffect)
        .add_option(sound)
        .add_option(state_option(Key::OptEffectState))
}

/// `/radio`: `cumetrie` lists every station of stations.txt (name shown, id sent back).
/// The file is checked to hold at most 25, Discord's limit on fixed choices.
fn radio_command() -> CreateCommand {
    let mut pick = option(CommandOptionType::String, names::STATION, Key::OptStation);
    for s in station::all() {
        pick = pick.add_string_choice(s.name.as_str(), s.id.as_str());
    }
    command(names::RADIO, Key::CmdRadio).add_option(pick)
}

/// All slash commands, for registration. Registering them replaces the whole set (bulk
/// overwrite), so commands no longer listed here disappear.
pub fn definitions(effects: &Effects) -> Vec<CreateCommand> {
    vec![
        radio_command(),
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
            .add_option(state_option(Key::OptState)),
        effect_command(effects),
        settings_command(),
    ]
}

/// The owners' commands. Registered only as guild commands on `OWNER_GUILD_ID`, never
/// in the global set.
pub fn owner_definitions() -> Vec<CreateCommand> {
    vec![command(names::REMOVE, Key::CmdRemoveDedication).add_option(
        option(CommandOptionType::String, names::WHICH, Key::OptWhich)
            .set_autocomplete(true)
            .required(true),
    )]
}

/// The guild command sets to register, each as one bulk overwrite: the full set on
/// `DEV_GUILD_ID`, the owners' commands on `OWNER_GUILD_ID`, both together when they are
/// the same guild (two overwrites of one guild would wipe each other). No owner guild:
/// the owners' commands are registered nowhere.
pub fn guild_command_sets(
    dev: Option<u64>,
    owner: Option<u64>,
    effects: &Effects,
) -> Vec<(u64, Vec<CreateCommand>)> {
    let mut sets: Vec<(u64, Vec<CreateCommand>)> = Vec::new();
    if let Some(dev) = dev {
        sets.push((dev, definitions(effects)));
    }
    if let Some(owner) = owner {
        match sets.iter_mut().find(|(g, _)| *g == owner) {
            Some((_, cmds)) => cmds.extend(owner_definitions()),
            None => sets.push((owner, owner_definitions())),
        }
    }
    sets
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
        names::REMOVE => remove(ctx, cmd, player, config).await,
        names::EFFECT => effect(ctx, cmd, player, config).await,
        names::SETTINGS => settings(ctx, cmd, player, config).await,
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

/// `/efect sunet:` autocomplete (only used past 25 effects): labels matching what was
/// typed, the id as the value.
pub fn effect_choices(effects: &Effects, option: &str, typed: &str) -> Vec<AutocompleteChoice> {
    if option != names::SOUND {
        return Vec::new();
    }
    effects
        .suggest(typed)
        .into_iter()
        .map(|e| AutocompleteChoice::new(e.label.as_str(), e.id.as_str()))
        .collect()
}

/// Autocomplete requests: answered at once from memory, or for the owners' removal
/// from the database thread (Discord allows 3 s).
pub async fn autocomplete(
    ctx: &Context,
    cmd: &CommandInteraction,
    player: &Arc<Player>,
    config: &Config,
) {
    let Some(focused) = cmd.data.autocomplete() else {
        return;
    };
    let choices = if cmd.data.name == names::REMOVE {
        // Nothing stored is shown to anyone but the owners.
        if removal_allowed(config, cmd.user.id.get()).is_err() {
            Vec::new()
        } else {
            let candidates: Vec<Candidate> = match player.db().latest(REMOVE_CHOICES).await {
                Some(rows) => rows.iter().map(Candidate::from_row).collect(),
                // No database: what the website shows.
                None => player
                    .board()
                    .site()
                    .unwrap_or_default()
                    .iter()
                    .map(Candidate::from_site)
                    .collect(),
            };
            removal_choices(&candidates, focused.value)
        }
    } else if cmd.data.name == names::EFFECT {
        effect_choices(player.effects(), focused.name, focused.value)
    } else {
        autocomplete_choices(&cmd.data.name, focused.name, focused.value)
    };
    let response = CreateInteractionResponse::Autocomplete(
        CreateAutocompleteResponse::new().set_choices(choices),
    );
    if let Err(e) = cmd.create_response(&ctx.http, response).await {
        debug!(guild_id = ?cmd.guild_id, error = %e, "autocomplete answer failed");
    }
}

/// One dedication an owner may remove, as the autocomplete shows it.
pub struct Candidate {
    pub id: i64,
    pub table: u64,
    pub from: String,
    pub to: String,
    pub text: Option<String>,
}

impl Candidate {
    pub fn from_row(row: &Row) -> Self {
        Self {
            id: row.id,
            table: row.table_no,
            from: row.from_name.clone(),
            to: row.to_name.clone(),
            text: row.text.clone(),
        }
    }

    pub fn from_site(entry: &SiteEntry) -> Self {
        Self {
            id: entry.id,
            table: entry.table,
            from: entry.from.clone(),
            to: entry.to.clone(),
            text: Some(entry.line.clone()),
        }
    }

    /// "#id Masa N, X pentru Y: text…", one line, at most 100 characters.
    pub fn label(&self) -> String {
        let clean = |s: &str| {
            s.split_whitespace()
                .map(|w| {
                    w.chars()
                        .filter(|c| !moderation::is_hidden(*c))
                        .collect::<String>()
                })
                .filter(|w| !w.is_empty())
                .collect::<Vec<_>>()
                .join(" ")
        };
        let mut label = format!(
            "#{} Masa {}, {} pentru {}",
            self.id,
            self.table,
            clean(&self.from),
            clean(&self.to)
        );
        if let Some(text) = &self.text {
            label.push_str(": ");
            label.push_str(&clean(text));
        }
        if label.chars().count() > CHOICE_MAX_CHARS {
            label = label.chars().take(CHOICE_MAX_CHARS - 1).collect::<String>();
            label = label.trim_end().to_owned();
            label.push('…');
        }
        label
    }
}

/// Only the bot owners (`OWNER_IDS`) may remove dedications.
pub fn removal_allowed(config: &Config, user: u64) -> Result<(), Key> {
    if config.is_owner(user) {
        Ok(())
    } else {
        Err(Key::RemoveNotOwner)
    }
}

/// The autocomplete answer for `/sterge-dedicatie care:`: the candidates whose label
/// contains what was typed (case-insensitive), at most 25; the value is the id.
pub fn removal_choices(candidates: &[Candidate], typed: &str) -> Vec<AutocompleteChoice> {
    let wanted = typed.trim().to_lowercase();
    candidates
        .iter()
        .map(|c| (c.id, c.label()))
        .filter(|(_, label)| label.to_lowercase().contains(&wanted))
        .take(REMOVE_CHOICES)
        .map(|(id, label)| AutocompleteChoice::new(label, id.to_string()))
        .collect()
}

/// The id in `care:` ("123", "#123", or a whole label picked from the list).
pub fn parse_removal(value: &str) -> Option<i64> {
    let digits: String = value
        .trim()
        .trim_start_matches('#')
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse().ok().filter(|id| *id > 0)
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

    // `cumetrie`: a station id from the choices; anything else (an old client, a station
    // since removed) is refused rather than guessed.
    let station = match str_option(cmd, names::STATION) {
        Some(id) => match player.radios().find(id) {
            Some(i) => Some(i),
            None => return edit(ctx, cmd, &player.line(guild_id, Key::StationUnknown, &[])).await,
        },
        None => None,
    };

    let can_post = can_post_embed(cmd);
    if !can_post {
        debug!(%guild_id, channel = %cmd.channel_id, "no send/embed permission, playing without the Live message");
    }
    let text = match player
        .play(
            ctx,
            guild_id,
            voice_channel,
            cmd.channel_id,
            can_post,
            station,
        )
        .await
    {
        Ok(played) => {
            let name = &player.radios().get(played.station).station.name;
            radio_reply(&played, voice_channel, name, |key, vars| {
                player.line(guild_id, key, vars)
            })
        }
        Err(PlayError::AtCapacity) => i18n::say(Key::AtCapacity, &[]),
        Err(PlayError::Join) => i18n::say(Key::JoinFailed, &[]),
    };
    edit(ctx, cmd, &text).await
}

/// `/radio`'s answer: how it joined, then the station ("Cumetria de azi: ..."), or only
/// the switch when it changed station in the same channel.
fn radio_reply(
    played: &Played,
    voice_channel: ChannelId,
    station: &str,
    line: impl Fn(Key, &[(&str, &str)]) -> String,
) -> String {
    let c = voice_channel.to_string();
    let joined = match played.outcome {
        PlayOutcome::Started => Some(Key::Started),
        PlayOutcome::Moved => Some(Key::Moved),
        PlayOutcome::AlreadyPlaying if !played.switched => Some(Key::AlreadyPlaying),
        PlayOutcome::AlreadyPlaying => None,
    };
    let station_key = if played.switched {
        Key::Switched
    } else {
        Key::StationPicked
    };
    let station_line = line(station_key, &[("r", station)]);
    match joined {
        Some(key) => format!("{}\n{station_line}", line(key, &[("c", &c)])),
        None => station_line,
    }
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
        .dedicate(
            guild_id,
            cmd.user.id,
            target_user.id,
            caller_channel,
            dedication,
            owner,
        )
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
    let Some(on) = switch_value(ctx, cmd, config) else {
        return reply(ctx, cmd, &i18n::say(Key::DedicationsNeedPermission, &[])).await;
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

/// `stare:on|off` of a server switch (`/efect stare:`, `/dedicatie stare:`), if the caller
/// may flip it: Administrator or Manage Server, the server's owner, and bot owners (the
/// same rule as `/setari`, [`may_change_switches`]).
fn switch_value(ctx: &Context, cmd: &CommandInteraction, config: &Config) -> Option<bool> {
    switch_state(
        str_option(cmd, names::STATE),
        may_change_switches(ctx, cmd, config),
    )
}

/// The pure part of [`switch_value`]: `on`/`off` when `allowed`, else nothing.
pub fn switch_state(state: Option<&str>, allowed: bool) -> Option<bool> {
    match state {
        Some(names::ON) if allowed => Some(true),
        Some(names::OFF) if allowed => Some(false),
        _ => None,
    }
}

/// Whether the caller may use `/setari` and flip `/efect stare:` and `/dedicatie stare:`:
/// [`can_change_settings`] with the interaction's permissions, and `owner` being a bot
/// owner (`OWNER_IDS`) or the server's owner (from the cache; not cached means not the
/// owner, so admins still get in by their permissions).
fn may_change_switches(ctx: &Context, cmd: &CommandInteraction, config: &Config) -> bool {
    let perms = cmd.member.as_ref().and_then(|m| m.permissions);
    let server_owner = cmd.guild_id.is_some_and(|guild_id| {
        ctx.cache
            .guild(guild_id)
            .is_some_and(|g| g.owner_id == cmd.user.id)
    });
    let owner = config.is_owner(cmd.user.id.get()) || server_owner;
    can_change_settings(perms, owner)
}

/// How long `/efect` may wait for the guild (a voice join can hold it for seconds)
/// before it answers "try again": Discord wants the answer within 3 s.
const EFFECT_WAIT: Duration = Duration::from_millis(2000);

/// `/efect sunet:<id>`: a sound effect over the radio. The success line is public (the
/// whole table hears it anyway), refusals are only for the caller.
async fn effect(
    ctx: &Context,
    cmd: &CommandInteraction,
    player: &Arc<Player>,
    config: &Config,
) -> serenity::Result<()> {
    let Some(guild_id) = cmd.guild_id else {
        return reply(ctx, cmd, &i18n::say(Key::GuildOnly, &[])).await;
    };
    let say = |key: Key| i18n::say(key, &[]);
    // `/efect stare:on|off`: the server switch (admins, the server's owner, bot owners).
    if str_option(cmd, names::STATE).is_some() {
        let Some(on) = switch_value(ctx, cmd, config) else {
            return reply(ctx, cmd, &say(Key::EffectsNeedPermission)).await;
        };
        defer(ctx, cmd).await?;
        player.set_effects(guild_id, on).await;
        let key = if on {
            Key::EffectsTurnedOn
        } else {
            Key::EffectsTurnedOff
        };
        return edit(ctx, cmd, &say(key)).await;
    }
    if !config.effects_enabled {
        return reply(ctx, cmd, &say(Key::EffectsOffGlobal)).await;
    }
    if !player.store().effects(guild_id.get()) {
        return reply(ctx, cmd, &say(Key::EffectsOffHere)).await;
    }
    let Some(id) = str_option(cmd, names::SOUND) else {
        return reply(ctx, cmd, &say(Key::EffectUsage)).await;
    };
    let caller_channel = user_voice_channel(ctx, guild_id, cmd.user.id);
    let owner = config.is_owner(cmd.user.id.get());
    let outcome = tokio::time::timeout(
        EFFECT_WAIT,
        player.play_effect(guild_id, cmd.user.id, caller_channel, id, owner),
    )
    .await;
    let refusal = match outcome {
        Ok(EffectOutcome::Started(label)) => {
            let table = dedication::table_number(guild_id.get()).to_string();
            let text = player.line(
                guild_id,
                Key::EffectPlaying,
                &[("t", &table), ("e", &label)],
            );
            return cmd
                .create_response(
                    &ctx.http,
                    CreateInteractionResponse::Message(
                        CreateInteractionResponseMessage::new()
                            .content(text)
                            .allowed_mentions(CreateAllowedMentions::new()),
                    ),
                )
                .await;
        }
        Ok(EffectOutcome::Refused(r)) => effect_refusal(r),
        Ok(EffectOutcome::Unknown) => say(Key::EffectUnknown),
        Ok(EffectOutcome::Failed) => say(Key::EffectFailed),
        Err(_) => {
            debug!(%guild_id, "effect: guild busy, asked to retry");
            say(Key::CannotCheck)
        }
    };
    reply(ctx, cmd, &refusal).await
}

/// The caller's line for a refused effect.
pub fn effect_refusal(refusal: Refusal) -> String {
    let secs = |d: Duration| effects::secs_left(d).to_string();
    match refusal {
        Refusal::NotPlaying => i18n::say(Key::EffectNotPlaying, &[]),
        Refusal::NotInChannel(c) => i18n::say(Key::EffectNotInChannel, &[("c", &c.to_string())]),
        Refusal::Busy => i18n::say(Key::EffectBusy, &[]),
        Refusal::GuildCooldown(d) => i18n::say(Key::EffectGuildCooldown, &[("n", &secs(d))]),
        Refusal::UserCooldown(d) => i18n::say(Key::EffectUserCooldown, &[("n", &secs(d))]),
    }
}

/// Who may use `/setari` (viewing included) and flip `/efect stare:` and
/// `/dedicatie stare:`: members with Administrator or Manage Server in the interaction's
/// permissions, and `owner` (a bot owner, `OWNER_IDS`, or the server's owner). Administrator
/// is checked on its own, not trusted to come with Manage Server. No permissions in the
/// payload (no member, a partial payload): refused.
pub fn can_change_settings(perms: Option<Permissions>, owner: bool) -> bool {
    owner
        || perms.is_some_and(|p| {
            p.contains(Permissions::ADMINISTRATOR) || p.contains(Permissions::MANAGE_GUILD)
        })
}

/// What `/setari` shows: this server's switches and whether the bot allows them at all.
#[derive(Debug, Clone, Copy)]
pub struct SettingsView {
    /// `/setari jingle:` here.
    pub jingle: bool,
    /// The jingle loaded (`EFFECTS` on and the file in `EFFECTS_DIR`).
    pub jingle_available: bool,
    /// `/efect stare:` here.
    pub effects: bool,
    /// `EFFECTS` (on unless `0`).
    pub effects_global: bool,
    /// `/dedicatie stare:` here.
    pub dedications: bool,
    /// `DEDICATIONS` (on unless `0`).
    pub dedications_global: bool,
    pub volume: u16,
}

/// The `/setari` answer.
pub fn settings_text(v: &SettingsView) -> String {
    let on_off = |on: bool| i18n::plain(if on { Key::StateOn } else { Key::StateOff });
    let switch = |here: bool, global: bool| {
        if global {
            on_off(here)
        } else {
            i18n::plain(Key::SettingOffEverywhere)
        }
    };
    let jingle = if !v.jingle_available {
        i18n::plain(Key::SettingOffEverywhere)
    } else if v.jingle && !v.effects {
        // It plays only with the server's effects on.
        i18n::plain(Key::SettingJingleNeedsEffects)
    } else {
        on_off(v.jingle)
    };
    i18n::say(
        Key::SettingsView,
        &[
            ("j", jingle),
            ("e", switch(v.effects, v.effects_global)),
            ("d", switch(v.dedications, v.dedications_global)),
            ("n", &v.volume.to_string()),
        ],
    )
}

/// `/setari`: shows this server's settings; `/setari jingle:on|off` switches the
/// station-switch jingle. Admins (Administrator or Manage Server), the server's owner and
/// the bot owners only, viewing included. Every answer is only for the caller.
async fn settings(
    ctx: &Context,
    cmd: &CommandInteraction,
    player: &Arc<Player>,
    config: &Config,
) -> serenity::Result<()> {
    let Some(guild_id) = cmd.guild_id else {
        return reply(ctx, cmd, &i18n::say(Key::GuildOnly, &[])).await;
    };
    if !may_change_switches(ctx, cmd, config) {
        debug!(%guild_id, user_id = %cmd.user.id, "settings refused: not an admin");
        return reply(ctx, cmd, &i18n::say(Key::SettingsNeedPermission, &[])).await;
    }
    let jingle = match str_option(cmd, names::JINGLE) {
        Some(names::ON) => Some(true),
        Some(names::OFF) => Some(false),
        _ => None,
    };
    if let Some(on) = jingle {
        // Turning it off may wait for the guild (a voice join holds it): defer first.
        defer(ctx, cmd).await?;
        player.set_jingle(guild_id, on).await;
        let key = if on {
            Key::JingleTurnedOn
        } else {
            Key::JingleTurnedOff
        };
        return edit(ctx, cmd, &i18n::say(key, &[])).await;
    }
    let g = guild_id.get();
    let store = player.store();
    let view = SettingsView {
        jingle: store.jingle(g),
        jingle_available: config.effects_enabled && player.effects().jingle().is_some(),
        effects: store.effects(g),
        effects_global: config.effects_enabled,
        dedications: store.dedications(g),
        dedications_global: player.board().switches().enabled,
        volume: store.volume(g),
    };
    reply(ctx, cmd, &settings_text(&view)).await
}

/// `/sterge-dedicatie care:<id>` (owners): the stored row is marked removed, and the
/// dedication leaves the website, the status and its guild's Live message at once.
async fn remove(
    ctx: &Context,
    cmd: &CommandInteraction,
    player: &Arc<Player>,
    config: &Config,
) -> serenity::Result<()> {
    if let Err(key) = removal_allowed(config, cmd.user.id.get()) {
        debug!(user_id = %cmd.user.id, "dedication removal refused: not an owner");
        return reply(ctx, cmd, &i18n::say(key, &[])).await;
    }
    let Some(id) = str_option(cmd, names::WHICH).and_then(parse_removal) else {
        return reply(ctx, cmd, &i18n::say(Key::RemoveInvalid, &[])).await;
    };
    defer(ctx, cmd).await?;
    // `None`: no database; `Some(None)`: no such row or removed already.
    let stored = player.db().remove(id).await;
    let guild = stored.flatten();
    let in_memory = player.remove_dedication(id, guild).await;
    let n = id.to_string();
    let key = if guild.is_some() || in_memory {
        info!(id, guild_id = ?guild, user_id = %cmd.user.id, "dedication removed by an owner");
        Key::RemoveDone
    } else {
        Key::RemoveNotFound
    };
    edit(ctx, cmd, &i18n::say(key, &[("n", &n)])).await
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

    /// The effects shipped in `effects/`.
    fn shipped() -> Effects {
        Effects::load(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("effects"))
    }

    #[test]
    fn effect_command_lists_the_sounds() {
        let json = serde_json::to_value(definitions(&shipped())).unwrap();
        let effect = json
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == "efect")
            .unwrap()
            .clone();
        assert!(effect
            .get("default_member_permissions")
            .is_none_or(serde_json::Value::is_null));
        let sound = &effect["options"][0];
        assert_eq!(
            (&sound["name"], &sound["type"]),
            (&"sunet".into(), &3.into())
        );
        assert!(sound.get("required").is_none_or(|r| r == false));
        assert!(sound.get("autocomplete").is_none_or(|a| a == false));
        let choices: Vec<(&str, &str)> = sound["choices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| (c["name"].as_str().unwrap(), c["value"].as_str().unwrap()))
            .collect();
        assert_eq!(choices.len(), 8);
        assert_eq!(choices[1], ("Avioanele americane", "avioanele-americane"));
        assert_eq!(choices[7], ("Romanian core", "romanian-core"));
        for (name, value) in &choices {
            assert!((1..=100).contains(&name.chars().count()), "{name}");
            assert!(shipped().get(value).is_some(), "{value}");
            assert!(effects::check_label(name).is_ok(), "{name}");
        }
        let state = &effect["options"][1];
        assert_eq!(state["name"], "stare");
        assert_eq!(state["choices"].as_array().unwrap().len(), 2);

        // Past 25 sounds (or none loaded): autocomplete instead of a fixed list.
        let none = serde_json::to_value(definitions(&Effects::none())).unwrap();
        let sound = &none[6]["options"][0];
        assert_eq!(sound["autocomplete"], true);
        assert!(sound
            .get("choices")
            .is_none_or(|c| c.as_array().is_none_or(Vec::is_empty)));
        let json = |c: Vec<AutocompleteChoice>| serde_json::to_value(c).unwrap();
        let hits = json(effect_choices(&shipped(), "sunet", "avioane"));
        assert_eq!(hits.as_array().unwrap().len(), 1);
        assert_eq!(hits[0]["name"], "Avioanele americane");
        assert_eq!(hits[0]["value"], "avioanele-americane");
        assert!(effect_choices(&shipped(), "stare", "o").is_empty());
    }

    #[test]
    fn settings_command_is_hidden_from_non_admins() {
        let json = serde_json::to_value(definitions(&shipped())).unwrap();
        let settings = json
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == "setari")
            .unwrap()
            .clone();
        // Discord shows it only to members with Manage Server (Administrator implies it).
        assert_eq!(
            settings["default_member_permissions"],
            Permissions::MANAGE_GUILD.bits().to_string()
        );
        assert_eq!(settings["default_member_permissions"], "32");
        // Servers only, never in DMs.
        assert_eq!(settings["contexts"], serde_json::json!([0]));
        let options = settings["options"].as_array().unwrap();
        assert_eq!(options.len(), 1);
        let jingle = &options[0];
        assert_eq!(
            (&jingle["name"], &jingle["type"]),
            (&"jingle".into(), &3.into())
        );
        // Optional: plain `/setari` shows the settings.
        assert!(jingle.get("required").is_none_or(|r| r == false));
        let choices: Vec<(&str, &str)> = jingle["choices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| (c["name"].as_str().unwrap(), c["value"].as_str().unwrap()))
            .collect();
        assert_eq!(choices, [("on", "on"), ("off", "off")]);
        assert_eq!(
            jingle["description"],
            "on sau off: cântecelul «Cumetrie schimbată» când schimbi postul"
        );
        // The other commands stay open to everyone, as before.
        for c in json.as_array().unwrap() {
            if c["name"] != "setari" {
                assert!(
                    c.get("default_member_permissions")
                        .is_none_or(serde_json::Value::is_null),
                    "{}",
                    c["name"]
                );
            }
        }
    }

    #[test]
    fn server_switches_flip_only_when_allowed() {
        // Allowed: `on`/`off` flip the switch.
        assert_eq!(switch_state(Some(names::ON), true), Some(true));
        assert_eq!(switch_state(Some(names::OFF), true), Some(false));
        // Not allowed: refused whatever was asked.
        assert_eq!(switch_state(Some(names::ON), false), None);
        assert_eq!(switch_state(Some(names::OFF), false), None);
        // No option, or neither on nor off: nothing to flip.
        assert_eq!(switch_state(None, true), None);
        assert_eq!(switch_state(None, false), None);
        assert_eq!(switch_state(Some("maybe"), true), None);
    }

    /// The rule behind `/setari`, `/efect stare:` and `/dedicatie stare:`.
    #[test]
    fn only_admins_and_owners_may_use_the_settings() {
        use Permissions as P;
        // Administrator alone (not trusted to come with Manage Server), Manage Server alone.
        assert!(can_change_settings(Some(P::ADMINISTRATOR), false));
        assert!(can_change_settings(Some(P::MANAGE_GUILD), false));
        assert!(can_change_settings(
            Some(P::MANAGE_GUILD | P::SEND_MESSAGES),
            false
        ));
        assert!(can_change_settings(Some(P::all()), false));
        // Bot owners (`OWNER_IDS`) and the server's owner, whatever the payload says.
        assert!(can_change_settings(None, true));
        assert!(can_change_settings(Some(P::empty()), true));
        // A plain member, other moderation rights, or no permissions in the payload: no.
        assert!(!can_change_settings(None, false));
        assert!(!can_change_settings(Some(P::empty()), false));
        assert!(!can_change_settings(
            Some(P::VIEW_CHANNEL | P::SEND_MESSAGES | P::CONNECT | P::SPEAK),
            false
        ));
        for other in [
            P::MANAGE_CHANNELS,
            P::MANAGE_MESSAGES,
            P::MANAGE_ROLES,
            P::MANAGE_WEBHOOKS,
            P::MANAGE_NICKNAMES,
            P::MANAGE_GUILD_EXPRESSIONS,
            P::MANAGE_EVENTS,
            P::MANAGE_THREADS,
            P::KICK_MEMBERS,
            P::BAN_MEMBERS,
            P::MODERATE_MEMBERS,
            P::MOVE_MEMBERS,
            P::MUTE_MEMBERS,
            P::VIEW_AUDIT_LOG,
        ] {
            assert!(!can_change_settings(Some(other), false), "{other:?}");
        }
        let everything_but = P::all() - P::ADMINISTRATOR - P::MANAGE_GUILD;
        assert!(!can_change_settings(Some(everything_but), false));
        // The refusal is Romanian and says who may.
        assert!(i18n::plain(Key::SettingsNeedPermission)
            .starts_with("Doar adminii serverului pot umbla la setări."));
    }

    #[test]
    fn settings_show_every_switch() {
        let all_on = SettingsView {
            jingle: true,
            jingle_available: true,
            effects: true,
            effects_global: true,
            dedications: true,
            dedications_global: true,
            volume: 100,
        };
        let text = settings_text(&all_on);
        assert!(
            text.contains("«Cumetrie schimbată» când schimbi postul: on\n"),
            "{text}"
        );
        assert!(text.contains("(`/efect`): on\n"), "{text}");
        assert!(text.contains("(`/dedicatie`): on\n"), "{text}");
        assert!(text.contains("Volum: 100%"), "{text}");
        assert!(text.contains("`/setari jingle:`"), "{text}");

        let off_here = SettingsView {
            jingle: false,
            dedications: false,
            volume: 70,
            ..all_on
        };
        let text = settings_text(&off_here);
        assert!(text.contains("postul: off\n"), "{text}");
        assert!(text.contains("(`/dedicatie`): off\n"), "{text}");
        assert!(text.contains("(`/efect`): on\n"), "{text}");
        assert!(text.contains("Volum: 70%"), "{text}");

        // The jingle plays only with the server's effects on: said so.
        let effects_off = SettingsView {
            effects: false,
            ..all_on
        };
        let text = settings_text(&effects_off);
        assert!(
            text.contains("postul: on, dar se aude doar cu efectele pornite\n"),
            "{text}"
        );
        assert!(text.contains("(`/efect`): off\n"), "{text}");

        // EFFECTS=0 (or no jingle file), DEDICATIONS=0: off everywhere.
        let global_off = SettingsView {
            jingle_available: false,
            effects_global: false,
            dedications_global: false,
            ..all_on
        };
        let text = settings_text(&global_off);
        assert_eq!(text.matches("off pe toate serverele").count(), 3, "{text}");
    }

    #[test]
    fn effect_refusals_say_why_and_how_long() {
        let line = effect_refusal(Refusal::GuildCooldown(Duration::from_millis(12_300)));
        assert!(line.contains("13s"), "{line}");
        let line = effect_refusal(Refusal::UserCooldown(Duration::from_secs(41)));
        assert!(line.contains("41s"), "{line}");
        let line = effect_refusal(Refusal::NotInChannel(42));
        assert!(line.contains("<#42>"), "{line}");
        assert!(effect_refusal(Refusal::NotPlaying).contains("`/radio`"));
        assert!(Key::EffectBusy
            .pool()
            .contains(&effect_refusal(Refusal::Busy).as_str()));
        // The public line names the effect and the table, nothing else.
        let line = i18n::say(
            Key::EffectPlaying,
            &[("t", "3"), ("e", "Avioanele americane")],
        );
        assert!(
            line.contains("«Avioanele americane»") && line.contains('3'),
            "{line}"
        );
    }

    #[test]
    fn definitions_are_romanian_without_localizations() {
        let json = serde_json::to_value(definitions(&shipped())).unwrap();
        let cmds = json.as_array().unwrap();
        let names: Vec<&str> = cmds.iter().filter_map(|c| c["name"].as_str()).collect();
        assert_eq!(
            names,
            [
                "radio",
                "stop",
                "acum",
                "ajutor",
                "volum",
                "dedicatie",
                "efect",
                "setari"
            ]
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
                "radio" | "volum" | "setari" => 1,
                "dedicatie" => 3,
                "efect" => 2,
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

        // `/radio cumetrie:`: optional, every station of stations.txt in its order.
        let pick = &cmds[0]["options"][0];
        assert_eq!(pick["name"], "cumetrie");
        assert_eq!(pick["description"], "La ce cumetrie mergem? Alege postul.");
        assert!(pick.get("required").is_none_or(|r| r == false));
        let choices = pick["choices"].as_array().unwrap();
        assert_eq!(choices.len(), station::all().len());
        assert!(choices.len() <= 25, "Discord's limit on fixed choices");
        for (c, s) in choices.iter().zip(station::all()) {
            assert_eq!(c["name"], s.name.as_str());
            assert_eq!(c["value"], s.id.as_str());
        }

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
        // The admins' on/off switches stay out of the menu.
        assert!(!menu.contains("stare"), "{menu}");
        for cmd in [
            "`/radio`",
            "`/stop`",
            "`/acum`",
            "`/ajutor`",
            "`/volum`",
            "`/dedicatie`",
            "`/efect`",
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
    fn radio_reply_says_how_it_joined_and_the_station() {
        let line = |key: Key, vars: &[(&str, &str)]| i18n::nth(key, 0, vars);
        let c = ChannelId::new(42);
        let played = |outcome, switched| Played {
            outcome,
            station: 1,
            switched,
        };
        let started = radio_reply(&played(PlayOutcome::Started, false), c, "Statia X", line);
        let (joined, station) = started.split_once('\n').unwrap();
        assert!(joined.contains("<#42>"), "{joined}");
        assert_eq!(station, "Cumetria de azi: Statia X.");

        // Same channel, other station: only the switch.
        let switched = radio_reply(
            &played(PlayOutcome::AlreadyPlaying, true),
            c,
            "Statia X",
            line,
        );
        assert_eq!(switched, "Am schimbat cumetria: acum suntem la Statia X.");
        // Other channel and other station: the move, then the switch.
        let both = radio_reply(&played(PlayOutcome::Moved, true), c, "Statia X", line);
        assert!(
            both.ends_with("\nAm schimbat cumetria: acum suntem la Statia X."),
            "{both}"
        );
        // Nothing changed: already playing, plus which station.
        let same = radio_reply(
            &played(PlayOutcome::AlreadyPlaying, false),
            c,
            "Statia X",
            line,
        );
        assert!(same.ends_with("\nCumetria de azi: Statia X."), "{same}");
    }

    #[test]
    fn user_facing_text_has_no_emoji_or_station_name() {
        let info = NowInfo {
            station: "Statia X".into(),
            song: None,
            volume: 100,
        };
        let mut texts = vec![
            serde_json::to_string(&definitions(&shipped())).unwrap(),
            serde_json::to_string(&help_embed(&cfg())).unwrap(),
            serde_json::to_string(&live_embed("Statia X", Some("Song"), "line")).unwrap(),
            serde_json::to_string(&now_embed(&info)).unwrap(),
            // The effect labels as shipped (also in the definitions above as choices).
            include_str!("../effects/effects.txt").to_owned(),
        ];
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
        // Station names come from stations.txt only: the command definitions carry them as
        // `cumetrie` choices (from the file); nothing else may name one, source included.
        for t in texts.iter().skip(1) {
            assert_eq!(station::named_in(t), None, "station named in {t:.80}");
        }
        let defs = &texts[0];
        for s in station::all() {
            assert_eq!(
                defs.matches(&format!("\"{}\"", s.name)).count(),
                1,
                "{}",
                s.name
            );
        }
    }

    fn command_names(cmds: &[CreateCommand]) -> Vec<String> {
        serde_json::to_value(cmds)
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["name"].as_str().unwrap().to_owned())
            .collect()
    }

    #[test]
    fn owner_command_only_on_the_owner_guild() {
        let global = command_names(&definitions(&shipped()));
        assert!(!global.contains(&names::REMOVE.to_owned()), "never global");
        // OWNER_GUILD_ID unset: registered nowhere.
        assert!(guild_command_sets(None, None, &shipped()).is_empty());
        let sets = guild_command_sets(Some(5), None, &shipped());
        assert_eq!(sets.len(), 1);
        assert_eq!((sets[0].0, command_names(&sets[0].1)), (5, global.clone()));
        // Its own guild: only the owners' command there.
        let sets = guild_command_sets(Some(5), Some(6), &shipped());
        let sets: Vec<(u64, Vec<String>)> =
            sets.iter().map(|(g, c)| (*g, command_names(c))).collect();
        assert_eq!(
            sets,
            [(5, global.clone()), (6, vec![names::REMOVE.to_owned()])]
        );
        assert_eq!(
            command_names(&guild_command_sets(None, Some(6), &shipped())[0].1),
            [names::REMOVE]
        );
        // Same guild as DEV_GUILD_ID: one merged overwrite, neither wipes the other.
        let sets = guild_command_sets(Some(7), Some(7), &shipped());
        assert_eq!(sets.len(), 1);
        let mut merged = global;
        merged.push(names::REMOVE.to_owned());
        assert_eq!((sets[0].0, command_names(&sets[0].1)), (7, merged));

        let json = serde_json::to_value(owner_definitions()).unwrap();
        let cmd = &json[0];
        assert_eq!(cmd["name"], "sterge-dedicatie");
        assert!(cmd["description"].as_str().unwrap().chars().count() <= 100);
        let care = &cmd["options"][0];
        assert_eq!(
            (
                &care["name"],
                &care["type"],
                &care["required"],
                &care["autocomplete"]
            ),
            (&"care".into(), &3.into(), &true.into(), &true.into())
        );
    }

    #[test]
    fn removal_is_for_owners_only() {
        let config = Config::from_lookup(|k| match k {
            "DISCORD_TOKEN" => Some("t".to_owned()),
            "OWNER_IDS" => Some("123456789012345678".to_owned()),
            _ => None,
        })
        .unwrap();
        assert_eq!(removal_allowed(&config, 123_456_789_012_345_678), Ok(()));
        assert_eq!(
            removal_allowed(&config, 999_999_999_999_999_999),
            Err(Key::RemoveNotOwner)
        );
        assert_eq!(
            removal_allowed(&cfg(), 123_456_789_012_345_678),
            Err(Key::RemoveNotOwner)
        );
        assert_eq!(
            i18n::plain(Key::RemoveNotOwner),
            "Comanda e rezervată proprietarilor botului."
        );
    }

    #[test]
    fn removal_choices_fit_discord() {
        let candidates = [
            Candidate {
                id: 12,
                table: 7,
                from: "Mario".into(),
                to: "Sorinel".into(),
                text: Some("ne vedem diseara".into()),
            },
            Candidate {
                id: 13,
                table: 40,
                from: "Un\nNume\u{200B} Lung".into(),
                to: "Ion".into(),
                text: Some("x ".repeat(120)),
            },
            Candidate {
                id: 14,
                table: 1,
                from: "A".into(),
                to: "B".into(),
                text: None,
            },
        ];
        assert_eq!(
            candidates[0].label(),
            "#12 Masa 7, Mario pentru Sorinel: ne vedem diseara"
        );
        let long = candidates[1].label();
        assert!(long.chars().count() <= 100);
        assert!(long.starts_with("#13 Masa 40, Un Nume Lung pentru Ion: x x"));
        assert!(long.ends_with('…'));
        assert_eq!(candidates[2].label(), "#14 Masa 1, A pentru B");
        let json = serde_json::to_value(removal_choices(&candidates, "")).unwrap();
        assert_eq!(json.as_array().unwrap().len(), 3);
        assert_eq!(json[0]["value"], "12");
        for c in json.as_array().unwrap() {
            let n = c["name"].as_str().unwrap().chars().count();
            assert!((1..=100).contains(&n));
        }
        let json = serde_json::to_value(removal_choices(&candidates, "SORINEL")).unwrap();
        assert_eq!(json.as_array().unwrap().len(), 1);
        assert_eq!(
            serde_json::to_value(removal_choices(&candidates, "#14")).unwrap()[0]["value"],
            "14"
        );
        let many: Vec<Candidate> = (1..=40)
            .map(|id| Candidate {
                id,
                table: 1,
                from: "A".into(),
                to: "B".into(),
                text: None,
            })
            .collect();
        assert_eq!(removal_choices(&many, "").len(), REMOVE_CHOICES);

        assert_eq!(parse_removal("12"), Some(12));
        assert_eq!(parse_removal(" #12 "), Some(12));
        assert_eq!(parse_removal("#12 Masa 7, Mario pentru Sorinel"), Some(12));
        for bad in ["", "#", "abc", "0", "-3"] {
            assert_eq!(parse_removal(bad), None, "{bad:?}");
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

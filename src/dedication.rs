//! User dedications (`/dedicatie`): message classification, autocomplete, public-safe
//! names, limits and queues. Content checks live in `moderation`.
//!
//! A dedication's message is either one of the house [`Preset`] lines (typed or picked
//! from the autocomplete suggestions) or the user's own text, which must pass
//! [`moderation::approve`]. It is shown in three places:
//! * the guild's own Live message: display names and the message;
//! * the bot's global presence and the website: only a [`PublicDedication`], which by
//!   construction holds two [`SafeName`]s and a [`PublicLine`]: a preset line, an
//!   [`Approved`] text (the only way user text gets out), or, with
//!   `DEDICATIONS_PUBLIC_TEXT=0`, the bare fact that there was a personal message.

use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::db::{Kind, Row};
use crate::i18n::{self, Key, Preset};
use crate::moderation::{self, Approved, Refused};

/// Discord shows at most this much of the bot's status here; longer gets the template.
pub const MAX_PRESENCE_CHARS: usize = 100;
/// Most suggestions Discord takes in one autocomplete answer.
pub const MAX_SUGGESTIONS: usize = 25;
/// Suggestions offered before anything is typed.
pub const IDLE_SUGGESTIONS: usize = 6;
/// Longest name shown publicly.
pub const MAX_PUBLIC_NAME_CHARS: usize = 20;
/// Longest display name shown in the guild's own message.
const MAX_GUILD_NAME_CHARS: usize = 32;
/// One dedication per user in this window.
pub const USER_WINDOW: Duration = Duration::from_secs(120);
/// At most [`GUILD_MAX`] dedications per guild in this window.
pub const GUILD_WINDOW: Duration = Duration::from_secs(600);
pub const GUILD_MAX: usize = 5;
/// Dedications waiting behind the one on screen, per guild.
pub const QUEUE_MAX: usize = 5;
/// How long one dedication stays in the Live message.
pub const SLOT: Duration = Duration::from_secs(120);
/// Two admin removals within this window...
pub const STRIKE_WINDOW: Duration = Duration::from_secs(3600);
/// ...keep a guild out of the presence and off the website for this long.
pub const SKIP_FOR: Duration = Duration::from_secs(24 * 3600);
/// A dedication not shown in the presence within this time is dropped.
const PRESENCE_STALE: Duration = Duration::from_secs(1800);
/// Dedications on the website (restored from the database at startup).
pub const SITE_MAX: usize = 10;
/// Longest display name kept in the database (Discord's are at most 32).
const MAX_STORED_NAME_CHARS: usize = 100;
/// "Tables" on the website: a guild is shown as "Masa N", never by name or id.
pub const TABLES: u64 = 40;

/// Text reduced for comparing messages: folded (case, diacritics, look-alikes), anything
/// but letters and digits read as a space, spaces collapsed, and letters held longer
/// ("văruleee", "varuleeeee") counted once.
fn normalize(text: &str) -> String {
    moderation::fold(text)
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .map(moderation::collapse_repeats)
        .collect::<Vec<_>>()
        .join(" ")
}

/// The preset whose line `text` is, ignoring case, diacritics, punctuation and spacing.
pub fn matching_preset(text: &str) -> Option<&'static Preset> {
    let wanted = normalize(text);
    if wanted.is_empty() {
        return None;
    }
    i18n::PRESETS.iter().find(|p| normalize(p.text()) == wanted)
}

/// Autocomplete for `/dedicatie mesaj:`: the preset lines containing what was typed so
/// far (accent-insensitive), those starting with it first, at most [`MAX_SUGGESTIONS`].
/// Nothing typed yet: a random handful. `rnd` picks the handful.
pub fn suggest(typed: &str, rnd: u64) -> Vec<&'static str> {
    let wanted = normalize(typed);
    if wanted.is_empty() {
        let mut all: Vec<&'static str> = i18n::PRESETS.iter().map(Preset::text).collect();
        // Fisher-Yates driven by a xorshift of `rnd`.
        let mut x = rnd | 1;
        for i in (1..all.len()).rev() {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            all.swap(i, (x % (i as u64 + 1)) as usize);
        }
        all.truncate(IDLE_SUGGESTIONS);
        return all;
    }
    let mut hits: Vec<(bool, &'static str)> = i18n::PRESETS
        .iter()
        .filter_map(|p| {
            let line = normalize(p.text());
            line.contains(&wanted)
                .then(|| (!line.starts_with(&wanted), p.text()))
        })
        .collect();
    // Stable: within each group the house order stays.
    hits.sort_by_key(|(later, _)| *later);
    hits.into_iter()
        .map(|(_, text)| text)
        .take(MAX_SUGGESTIONS)
        .collect()
}

/// A dedication's message, as submitted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message {
    /// One of the house lines.
    Preset(&'static Preset),
    /// The user's own words, approved by the filter.
    Own(Approved),
}

impl Message {
    /// A preset when the text is one (normalized), else own text through
    /// [`moderation::approve`].
    pub fn classify(raw: &str) -> Result<Self, Refused> {
        match matching_preset(raw) {
            Some(p) => Ok(Self::Preset(p)),
            None => moderation::approve(raw).map(Self::Own),
        }
    }

    /// [`Self::classify`] for a bot owner (`OWNER_IDS`): own text skips the content
    /// filter ([`Approved::owner`]).
    pub fn classify_owner(raw: &str) -> Result<Self, Refused> {
        match matching_preset(raw) {
            Some(p) => Ok(Self::Preset(p)),
            None => Approved::owner(raw).map(Self::Own),
        }
    }

    pub fn is_preset(&self) -> bool {
        matches!(self, Self::Preset(_))
    }

    /// What may be said about the message outside its guild.
    fn public(&self) -> PublicLine {
        match self {
            Self::Preset(p) => PublicLine::Preset(p),
            Self::Own(text) => PublicLine::Text(text.clone()),
        }
    }
}

/// A display name for the guild's own message: no mentions, no markdown, no hidden
/// characters, at most 32 characters. `None` if nothing is left.
pub fn guild_name(display: &str) -> Option<String> {
    let cleaned: String = display
        .chars()
        .filter(|c| !moderation::is_hidden(*c) && !matches!(c, '@' | '#' | '<' | '>'))
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let cut: String = collapsed.chars().take(MAX_GUILD_NAME_CHARS).collect();
    let cut = cut.trim();
    (!cut.is_empty()).then(|| moderation::escape_markdown(cut))
}

/// A name fit for the global presence and the website: letters, spaces and hyphens only,
/// at most 20 characters, clean of links, obscene words and slurs. Anything else is
/// "un fan".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SafeName(Option<String>);

impl SafeName {
    pub fn from_display(display: &str) -> Self {
        let kept: String = display
            .chars()
            .filter(|c| moderation::is_latin_letter(*c) || *c == ' ' || *c == '-')
            .collect();
        let collapsed = kept.split_whitespace().collect::<Vec<_>>().join(" ");
        let cut: String = collapsed.chars().take(MAX_PUBLIC_NAME_CHARS).collect();
        let name = cut.trim_matches(|c: char| c == ' ' || c == '-').to_owned();
        let folded = moderation::fold(&name);
        let letters = name.chars().filter(|c| c.is_alphabetic()).count();
        // The whole display name is checked too: digits and symbols dropped above may
        // have spelled a word ("p1zd@").
        if letters < 2
            || moderation::has_link(&folded)
            || moderation::bad_word(&name).is_some()
            || moderation::bad_word(display).is_some()
            || moderation::is_spam(&folded)
            || moderation::is_shouting(&name) && letters > 12
        {
            Self(None)
        } else {
            Self(Some(name))
        }
    }

    /// The name, or "un fan".
    pub fn show(&self) -> &str {
        self.0.as_deref().unwrap_or(i18n::plain(Key::Fan))
    }
}

/// What the public form says about the message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PublicLine {
    Preset(&'static Preset),
    /// Own text: only an [`Approved`] one can be put here.
    Text(Approved),
    /// Own text kept in its server (`DEDICATIONS_PUBLIC_TEXT=0`): only the fact that
    /// there was one.
    Personal,
}

impl PublicLine {
    /// The message as shown publicly.
    pub fn text(&self) -> &str {
        match self {
            Self::Preset(p) => p.text(),
            Self::Text(t) => t.plain(),
            Self::Personal => i18n::plain(Key::SitePersonal),
        }
    }
}

/// The only form of a dedication which may leave its guild (presence, website):
/// sanitized names and a [`PublicLine`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublicDedication {
    from: SafeName,
    to: SafeName,
    line: PublicLine,
}

impl PublicDedication {
    pub fn new(from_display: &str, to_display: &str, line: PublicLine) -> Self {
        Self {
            from: SafeName::from_display(from_display),
            to: SafeName::from_display(to_display),
            line,
        }
    }

    /// The same dedication with own text reduced to [`PublicLine::Personal`].
    fn without_text(&self) -> Cow<'_, Self> {
        match self.line {
            PublicLine::Text(_) => Cow::Owned(Self {
                line: PublicLine::Personal,
                ..self.clone()
            }),
            _ => Cow::Borrowed(self),
        }
    }

    /// Status text: "Dedicație pentru B de la A: <message>" when it fits in
    /// [`MAX_PRESENCE_CHARS`], else the template with the names only.
    pub fn presence_text(&self) -> String {
        let names = [("t", self.to.show()), ("a", self.from.show())];
        if !matches!(self.line, PublicLine::Personal) {
            let full = i18n::nth(
                Key::PresenceDedicationText,
                0,
                &[names[0], names[1], ("x", self.line.text())],
            );
            if full.chars().count() <= MAX_PRESENCE_CHARS {
                return full;
            }
        }
        i18n::nth(Key::PresenceDedication, 0, &names)
    }
}

/// A dedication as accepted in its guild.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dedication {
    pub public: PublicDedication,
    from: String,
    to: String,
    message: Message,
    /// The display names as given, for the database.
    from_display: String,
    to_display: String,
    /// Its id once accepted (0 before).
    id: i64,
}

fn stored_name(display: &str) -> String {
    display.chars().take(MAX_STORED_NAME_CHARS).collect()
}

/// Where, when and between whom a dedication was sent.
#[derive(Clone, Copy, Debug)]
pub struct Sent {
    pub guild: u64,
    pub from: u64,
    pub to: u64,
    /// Unix seconds.
    pub unix: u64,
    /// Sent by a bot owner (`OWNER_IDS`).
    pub owner: bool,
}

impl Dedication {
    pub fn new(from_display: &str, to_display: &str, message: Message) -> Self {
        Self {
            public: PublicDedication::new(from_display, to_display, message.public()),
            from: guild_name(from_display).unwrap_or_default(),
            to: guild_name(to_display).unwrap_or_default(),
            message,
            from_display: stored_name(from_display),
            to_display: stored_name(to_display),
            id: 0,
        }
    }

    /// The same dedication under its id.
    #[must_use]
    pub fn with_id(mut self, id: i64) -> Self {
        self.id = id;
        self
    }

    /// The database row for this accepted dedication. Only a [`Message`] can be stored,
    /// and only an approved text (or a bot owner's) makes one, so a text refused by the
    /// filter never gets here.
    pub fn record(&self, sent: Sent, public: bool) -> Row {
        let (kind, text) = match &self.message {
            Message::Preset(p) => (Kind::Preset, p.text()),
            Message::Own(t) if sent.owner => (Kind::Owner, t.plain()),
            Message::Own(t) => (Kind::Custom, t.plain()),
        };
        Row {
            id: self.id,
            created_at: i64::try_from(sent.unix).unwrap_or(i64::MAX),
            guild_id: sent.guild,
            table_no: table_number(sent.guild),
            from_user_id: sent.from,
            from_name: self.from_display.clone(),
            to_user_id: sent.to,
            to_name: self.to_display.clone(),
            text: Some(text.to_owned()),
            kind,
            public,
            removed: false,
        }
    }

    /// The line for the guild's Live message.
    pub fn live_line(&self) -> String {
        let fan = i18n::plain(Key::Fan);
        let name = |n: &'_ str| {
            if n.is_empty() {
                fan.to_owned()
            } else {
                n.to_owned()
            }
        };
        let (from, to) = (name(&self.from), name(&self.to));
        let args = [("a", from.as_str()), ("t", to.as_str())];
        match &self.message {
            Message::Preset(p) => {
                i18n::nth(Key::UserDedication, 0, &[args[0], args[1], ("m", p.text())])
            }
            Message::Own(text) => i18n::nth(
                Key::UserDedicationText,
                0,
                &[args[0], args[1], ("x", &text.markdown())],
            ),
        }
    }
}

/// A guild's dedications: the one on screen and those waiting, in order.
#[derive(Default)]
pub struct Queue {
    showing: Option<(Dedication, Instant)>,
    waiting: VecDeque<Dedication>,
}

impl Queue {
    pub fn current(&self) -> Option<&Dedication> {
        self.showing.as_ref().map(|(d, _)| d)
    }

    pub fn has_room(&self) -> bool {
        self.showing.is_none() || self.waiting.len() < QUEUE_MAX
    }

    /// Adds a dedication; returns how many are ahead of it (0: it is on screen now),
    /// or `None` when the queue is full.
    pub fn push(&mut self, dedication: Dedication, now: Instant) -> Option<usize> {
        if self.showing.is_none() {
            self.showing = Some((dedication, now));
            Some(0)
        } else if self.waiting.len() < QUEUE_MAX {
            self.waiting.push_back(dedication);
            Some(self.waiting.len())
        } else {
            None
        }
    }

    /// Adds a dedication ahead of those waiting, whatever the queue holds (owners).
    pub fn push_priority(&mut self, dedication: Dedication, now: Instant) -> usize {
        if self.showing.is_none() {
            self.showing = Some((dedication, now));
            0
        } else {
            self.waiting.push_front(dedication);
            1
        }
    }

    /// Moves on when the current slot is over; `true` if what is on screen changed.
    pub fn tick(&mut self, now: Instant) -> bool {
        match &self.showing {
            Some((_, since)) if now.saturating_duration_since(*since) >= SLOT => {
                self.showing = self.waiting.pop_front().map(|d| (d, now));
                true
            }
            _ => false,
        }
    }

    /// Drops the dedication with this id. `None` if it is not here; `Some(true)` when it
    /// was the one on screen (the next one, if any, takes the screen from `now`).
    pub fn remove(&mut self, id: i64, now: Instant) -> Option<bool> {
        if self.showing.as_ref().is_some_and(|(d, _)| d.id == id) {
            self.showing = self.waiting.pop_front().map(|d| (d, now));
            return Some(true);
        }
        let at = self.waiting.iter().position(|d| d.id == id)?;
        self.waiting.remove(at);
        Some(false)
    }

    /// Drops everything; `true` if there was anything.
    pub fn clear(&mut self) -> bool {
        let had = self.showing.is_some() || !self.waiting.is_empty();
        self.showing = None;
        self.waiting.clear();
        had
    }
}

/// Why a dedication was refused by the rate limits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Limited {
    /// The user has to wait this long.
    User(Duration),
    Guild,
}

/// One line of the website's "Dedicații de la mese".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SiteEntry {
    /// Database id (never shown).
    pub id: i64,
    guild: u64,
    pub table: u64,
    pub from: String,
    pub to: String,
    pub line: String,
    /// Unix seconds.
    pub at: u64,
    /// Loaded from the database at startup, not sent in this run.
    pub restored: bool,
}

impl SiteEntry {
    fn new(id: i64, guild: u64, dedication: &PublicDedication, at: u64, restored: bool) -> Self {
        Self {
            id,
            guild,
            table: table_number(guild),
            from: dedication.from.show().to_owned(),
            to: dedication.to.show().to_owned(),
            line: dedication.line.text().to_owned(),
            at,
            restored,
        }
    }

    /// Whether the website may show it as "La microfon": sent in this run, less than one
    /// Live slot ([`SLOT`]) ago. A restored entry never is, however recent.
    pub fn on_mic(&self, now: u64) -> bool {
        !self.restored && now.saturating_sub(self.at) < SLOT.as_secs()
    }
}

/// The public line of a stored dedication, through the same gates as when it was sent:
/// a preset line, else own text approved again by the filter (an owner's: only kept
/// technically safe). `None` when the filter refuses it now.
fn stored_line(kind: Kind, text: Option<&str>) -> Option<PublicLine> {
    let Some(text) = text else {
        return Some(PublicLine::Personal);
    };
    match kind {
        Kind::Preset => matching_preset(text)
            .map(PublicLine::Preset)
            .or_else(|| moderation::approve(text).ok().map(PublicLine::Text)),
        Kind::Custom => moderation::approve(text).ok().map(PublicLine::Text),
        Kind::Owner => Approved::owner(text).ok().map(PublicLine::Text),
    }
}

/// The table number a guild gets on the website: stable, and not reversible to the id.
pub fn table_number(guild: u64) -> u64 {
    // FNV-1a over a salted id; forty tables for any number of guilds.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in b"masa:".iter().chain(guild.to_le_bytes().iter()) {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash % TABLES + 1
}

/// Global switches (`DEDICATIONS`, `DEDICATIONS_IN_PRESENCE`, `DEDICATIONS_ON_SITE`,
/// `DEDICATIONS_PUBLIC_TEXT`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Switches {
    pub enabled: bool,
    pub presence: bool,
    pub site: bool,
    /// Own (approved) texts may appear in the presence and on the website.
    pub public_text: bool,
}

impl Default for Switches {
    fn default() -> Self {
        Self {
            enabled: true,
            presence: true,
            site: true,
            public_text: true,
        }
    }
}

struct Pending {
    id: i64,
    guild: u64,
    /// Sent by an owner: goes first.
    owner: bool,
    dedication: PublicDedication,
    at: Instant,
}

#[derive(Default)]
struct Inner {
    users: HashMap<u64, Instant>,
    guilds: HashMap<u64, VecDeque<Instant>>,
    strikes: HashMap<u64, Vec<Instant>>,
    skipped_until: HashMap<u64, Instant>,
    pending: VecDeque<Pending>,
    shown: HashMap<u64, Instant>,
    recent: VecDeque<SiteEntry>,
    /// The guild and id of the dedication in the presence now.
    on_air: Option<(u64, i64)>,
    /// That dedication was withdrawn by its guild and must leave the presence.
    pulled: bool,
}

/// Bot-wide dedication bookkeeping: rate limits, admin-removal strikes, the presence
/// queue and the website list. In memory; the website list is restored from the
/// database at startup ([`Self::restore`]).
pub struct Board {
    switches: Switches,
    inner: Mutex<Inner>,
    /// Wakes the presence loop: a dedication is waiting, or the one on air was pulled.
    news: tokio::sync::Notify,
}

impl Board {
    pub fn new(switches: Switches) -> Self {
        Self {
            switches,
            inner: Mutex::default(),
            news: tokio::sync::Notify::new(),
        }
    }

    pub fn switches(&self) -> Switches {
        self.switches
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether `user` may send a dedication in `guild` now; owners (`OWNER_IDS`) always may.
    pub fn admit(&self, guild: u64, user: u64, now: Instant, owner: bool) -> Result<(), Limited> {
        if owner {
            Ok(())
        } else {
            self.check(guild, user, now)
        }
    }

    /// Whether `user` may send a dedication in `guild` now.
    pub fn check(&self, guild: u64, user: u64, now: Instant) -> Result<(), Limited> {
        let inner = self.lock();
        if let Some(last) = inner.users.get(&user) {
            let since = now.saturating_duration_since(*last);
            if since < USER_WINDOW {
                return Err(Limited::User(USER_WINDOW - since));
            }
        }
        let recent = inner.guilds.get(&guild).map_or(0, |times| {
            times
                .iter()
                .filter(|t| now.saturating_duration_since(**t) < GUILD_WINDOW)
                .count()
        });
        if recent >= GUILD_MAX {
            return Err(Limited::Guild);
        }
        Ok(())
    }

    /// [`Self::accept_as`] for a regular user, under a fresh id (returned).
    #[cfg(test)]
    pub fn accept(
        &self,
        guild: u64,
        user: u64,
        dedication: &PublicDedication,
        now: Instant,
        unix: u64,
    ) -> i64 {
        static NEXT: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(1);
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let sent = Sent {
            guild,
            from: user,
            to: 0,
            unix,
            owner: false,
        };
        self.accept_as(sent, id, dedication, now);
        id
    }

    /// Records an accepted dedication and offers it to the presence and the website.
    /// An owner's (`OWNER_IDS`) does not count toward the limits, is not held back by
    /// the 24-hour skip and goes first in the presence queue. The switches still apply.
    /// Returns whether it went on the website's list.
    pub fn accept_as(
        &self,
        sent: Sent,
        id: i64,
        dedication: &PublicDedication,
        now: Instant,
    ) -> bool {
        let mut inner = self.lock();
        if !sent.owner {
            self.count(&mut inner, sent.guild, sent.from, now);
            if inner
                .skipped_until
                .get(&sent.guild)
                .is_some_and(|t| now < *t)
            {
                return false;
            }
        }
        self.publish(&mut inner, sent, id, dedication, now)
    }

    /// Rate-limit bookkeeping for an accepted dedication.
    fn count(&self, inner: &mut Inner, guild: u64, user: u64, now: Instant) {
        inner.users.insert(user, now);
        inner
            .users
            .retain(|_, t| now.saturating_duration_since(*t) < USER_WINDOW);
        let times = inner.guilds.entry(guild).or_default();
        times.push_back(now);
        while times
            .front()
            .is_some_and(|t| now.saturating_duration_since(*t) >= GUILD_WINDOW)
        {
            times.pop_front();
        }
    }

    /// Offers a dedication to the presence and the website, as the switches allow.
    /// Returns whether it went on the website's list.
    fn publish(
        &self,
        inner: &mut Inner,
        sent: Sent,
        id: i64,
        dedication: &PublicDedication,
        now: Instant,
    ) -> bool {
        let Sent { guild, owner, .. } = sent;
        let dedication = if self.switches.public_text {
            Cow::Borrowed(dedication)
        } else {
            dedication.without_text()
        };
        if self.switches.presence {
            // One pending dedication per guild (and one per guild from owners): the newest wins.
            inner
                .pending
                .retain(|p| p.guild != guild || p.owner != owner);
            inner.pending.push_back(Pending {
                id,
                guild,
                owner,
                dedication: dedication.clone().into_owned(),
                at: now,
            });
            self.news.notify_one();
        }
        if self.switches.site {
            inner
                .recent
                .push_front(SiteEntry::new(id, guild, &dedication, sent.unix, false));
            inner.recent.truncate(SITE_MAX);
        }
        self.switches.site
    }

    /// The dedication on air must leave the status at once.
    fn pull_on_air(&self, inner: &mut Inner) {
        inner.on_air = None;
        inner.pulled = true;
        self.news.notify_one();
    }

    fn drop_public(&self, inner: &mut Inner, guild: u64) {
        inner.pending.retain(|p| p.guild != guild);
        inner.recent.retain(|e| e.guild != guild);
        if inner.on_air.is_some_and(|(g, _)| g == guild) {
            self.pull_on_air(inner);
        }
    }

    /// An owner removed this dedication (`/sterge-dedicatie`): off the website, out of
    /// the presence queue, and out of the status at once if it is up. Returns its guild
    /// when it was found anywhere.
    pub fn remove(&self, id: i64) -> Option<u64> {
        let mut inner = self.lock();
        let mut guild = None;
        if let Some(i) = inner.recent.iter().position(|e| e.id == id) {
            guild = inner.recent.remove(i).map(|e| e.guild);
        }
        if let Some(i) = inner.pending.iter().position(|p| p.id == id) {
            guild = inner.pending.remove(i).map(|p| p.guild);
        }
        if let Some((g, _)) = inner.on_air.filter(|(_, on)| *on == id) {
            guild = Some(g);
            self.pull_on_air(&mut inner);
        }
        guild
    }

    /// Fills the website list from stored rows at startup: public ones not removed, of
    /// guilds whose dedications are on (`guild_on`), as the switches allow now, newest
    /// first, at most [`SITE_MAX`]. They never go to the presence and are never shown as
    /// "La microfon" ([`SiteEntry::on_mic`]). Returns how many were restored.
    pub fn restore(
        &self,
        rows: impl IntoIterator<Item = Row>,
        guild_on: impl Fn(u64) -> bool,
    ) -> usize {
        if !self.switches.enabled || !self.switches.site {
            return 0;
        }
        let mut entries: Vec<SiteEntry> = rows
            .into_iter()
            .filter(|r| r.public && !r.removed && guild_on(r.guild_id))
            .filter_map(|r| {
                let line = stored_line(r.kind, r.text.as_deref())?;
                let mut public = PublicDedication::new(&r.from_name, &r.to_name, line);
                if !self.switches.public_text {
                    public = public.without_text().into_owned();
                }
                let at = u64::try_from(r.created_at).unwrap_or(0);
                Some(SiteEntry::new(r.id, r.guild_id, &public, at, true))
            })
            .collect();
        entries.sort_by(|a, b| b.at.cmp(&a.at).then(b.id.cmp(&a.id)));
        let mut inner = self.lock();
        entries.retain(|e| inner.recent.iter().all(|r| r.id != e.id));
        let room = SITE_MAX.saturating_sub(inner.recent.len());
        let restored = entries.len().min(room);
        inner.recent.extend(entries.into_iter().take(restored));
        restored
    }

    /// Retention: forgets website entries sent before `cutoff` (unix seconds).
    pub fn purge_before(&self, cutoff: u64) {
        self.lock().recent.retain(|e| e.at >= cutoff);
    }

    /// Drops what belongs to guilds `keep` refuses (they removed the bot).
    pub fn retain_guilds(&self, keep: impl Fn(u64) -> bool) {
        let mut inner = self.lock();
        let mut gone: Vec<u64> = inner
            .recent
            .iter()
            .map(|e| e.guild)
            .chain(inner.pending.iter().map(|p| p.guild))
            .filter(|g| !keep(*g))
            .collect();
        gone.sort_unstable();
        gone.dedup();
        for guild in gone {
            self.drop_public(&mut inner, guild);
        }
    }

    /// The guild's admins removed a dedication (turned dedications off while some were up,
    /// or deleted the Live message showing one). Two within an hour: the guild is kept out
    /// of the presence and off the website for a day. Returns `true` when that happens.
    pub fn strike(&self, guild: u64, now: Instant) -> bool {
        let mut inner = self.lock();
        self.drop_public(&mut inner, guild);
        let strikes = inner.strikes.entry(guild).or_default();
        strikes.retain(|t| now.saturating_duration_since(*t) < STRIKE_WINDOW);
        strikes.push(now);
        if strikes.len() >= 2 {
            strikes.clear();
            inner.skipped_until.insert(guild, now + SKIP_FOR);
            true
        } else {
            false
        }
    }

    /// Dedications were turned off in the guild, or the bot left it: nothing of it stays public.
    pub fn hide_guild(&self, guild: u64) {
        self.drop_public(&mut self.lock(), guild);
    }

    /// The next dedication for the global presence, fairly across guilds: the guild whose
    /// last presence slot is oldest goes first.
    pub fn take_for_presence(&self, now: Instant) -> Option<PublicDedication> {
        let mut inner = self.lock();
        inner
            .pending
            .retain(|p| now.saturating_duration_since(p.at) < PRESENCE_STALE);
        let pick = (0..inner.pending.len()).min_by_key(|i| {
            let p = &inner.pending[*i];
            (!p.owner, inner.shown.get(&p.guild).copied(), p.at)
        })?;
        let pending = inner.pending.remove(pick)?;
        inner.shown.insert(pending.guild, now);
        inner.on_air = Some((pending.guild, pending.id));
        inner.pulled = false;
        Some(pending.dedication)
    }

    /// Whether a dedication waits for the presence (stale ones are dropped first).
    pub fn has_pending(&self, now: Instant) -> bool {
        let mut inner = self.lock();
        inner
            .pending
            .retain(|p| now.saturating_duration_since(p.at) < PRESENCE_STALE);
        !inner.pending.is_empty()
    }

    /// The presence went back to a house line: nothing of any guild is on air.
    pub fn off_air(&self) {
        let mut inner = self.lock();
        inner.on_air = None;
        inner.pulled = false;
    }

    /// Whether the dedication on air was withdrawn since the last call.
    pub fn take_pulled(&self) -> bool {
        std::mem::take(&mut self.lock().pulled)
    }

    /// Resolves when there is news for the presence loop (see [`Self::has_pending`],
    /// [`Self::take_pulled`]). A notification sent while nobody waits is kept for later.
    pub async fn news(&self) {
        self.news.notified().await;
    }

    /// The website list, newest first; `None` when the site part is switched off.
    pub fn site(&self) -> Option<Vec<SiteEntry>> {
        (self.switches.enabled && self.switches.site)
            .then(|| self.lock().recent.iter().cloned().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn preset() -> &'static Preset {
        &i18n::PRESETS[0]
    }

    #[test]
    fn public_names_keep_letters_only_or_fall_back() {
        let name = |s| SafeName::from_display(s).show().to_owned();
        assert_eq!(name("Mario"), "Mario");
        assert_eq!(name("Ștefan cel Mare"), "Ștefan cel Mare");
        assert_eq!(name("  Ana-Maria  "), "Ana-Maria");
        assert_eq!(name("xX_Sorinel_Xx 2007"), "xXSorinelXx");
        assert_eq!(name("Costel | discord.gg/abc"), "un fan");
        assert_eq!(name("www site ro"), "un fan");
        assert_eq!(name("12345"), "un fan");
        assert_eq!(name("X"), "un fan");
        assert_eq!(name(""), "un fan");
        assert_eq!(name("@everyone"), "everyone");
        assert_eq!(name("fuck you"), "un fan");
        assert_eq!(name("Ｐｕｌａ"), "un fan");
        assert_eq!(name("aaaaaaaaaa"), "un fan");
        assert_eq!(
            name("Un Nume Foarte Lung De Tot Aici"),
            "Un Nume Foarte Lung"
        );
        assert_eq!(name("Maximilian-Alexandru Popescu").chars().count(), 20);
        assert_eq!(SafeName::from_display("#1").show(), "un fan");
        for s in ["Mario", "xX_Sorinel_Xx 2007", "Ion 😀 Pop", "a.b/c d-e"] {
            let shown = name(s);
            assert!(
                shown
                    .chars()
                    .all(|c| c.is_alphabetic() || c == ' ' || c == '-'),
                "{shown}"
            );
        }
    }

    #[test]
    fn guild_names_cannot_mention_or_format() {
        assert_eq!(guild_name("Mario").as_deref(), Some("Mario"));
        assert_eq!(
            guild_name("<@123> **boss**").as_deref(),
            Some(r"123 \*\*boss\*\*")
        );
        assert_eq!(guild_name("@everyone").as_deref(), Some("everyone"));
        assert_eq!(guild_name("a\u{200B}b\n c").as_deref(), Some("ab c"));
        assert_eq!(guild_name("  \u{200B} "), None);
        assert_eq!(guild_name(&"x".repeat(80)).unwrap().chars().count(), 32);
    }

    fn preset_msg() -> Message {
        Message::Preset(preset())
    }

    #[test]
    fn free_text_goes_public_only_approved() {
        let mine = "ne vedem diseara la masa";
        let message = Message::classify(mine).unwrap();
        assert!(!message.is_preset());
        let d = Dedication::new("Mario", "Sorinel", message);
        // The guild sees it, markdown-escaped...
        assert_eq!(
            d.live_line(),
            "Dedicație de la Mario pentru Sorinel: „ne vedem diseara la masa”"
        );
        assert_eq!(
            Dedication::new("Mario", "Sorinel", preset_msg()).live_line(),
            "Dedicație de la Mario pentru Sorinel: să-ți meargă bine, valoare"
        );
        // ...and so do the status and the website: the approved text, plain.
        let PublicDedication { from, to, line } = d.public.clone();
        assert_eq!((from.show(), to.show()), ("Mario", "Sorinel"));
        assert_eq!(line.text(), mine);
        assert!(matches!(line, PublicLine::Text(_)));
        assert_eq!(
            d.public.presence_text(),
            "Dedicație pentru Sorinel de la Mario: ne vedem diseara la masa"
        );
        let board = Board::new(Switches::default());
        board.accept(1, 2, &d.public, Instant::now(), 1_700_000_000);
        assert_eq!(board.site().unwrap()[0].line, mine);
        assert_eq!(
            board
                .take_for_presence(Instant::now())
                .unwrap()
                .presence_text(),
            "Dedicație pentru Sorinel de la Mario: ne vedem diseara la masa"
        );

        // Markdown is escaped in the Live message only.
        let d = Dedication::new("Mario", "Ion", Message::classify("*gata* _acum_").unwrap());
        assert!(d.live_line().contains(r"„\*gata\* \_acum\_”"));
        assert_eq!(d.public.line.text(), "*gata* _acum_");

        // Too long for the status: the template, names only.
        let long = "o dedicatie lunga pentru toata lumea de la masa noastra, cu drag";
        let d = Dedication::new(
            "Maximilian Alexandru",
            "Sorinel Puiu",
            Message::classify(long).unwrap(),
        );
        let status = d.public.presence_text();
        assert_eq!(
            status,
            "Dedicație pentru Sorinel Puiu de la Maximilian Alexandru"
        );
        assert!(status.chars().count() <= MAX_PRESENCE_CHARS);

        // DEDICATIONS_PUBLIC_TEXT=0: own text stays in its server.
        let d = Dedication::new("Mario", "Sorinel", Message::classify(mine).unwrap());
        let local = Board::new(Switches {
            public_text: false,
            ..Switches::default()
        });
        local.accept(1, 2, &d.public, Instant::now(), 1_700_000_000);
        let site = local.site().unwrap();
        assert!(!format!("{site:?}").contains("diseara"));
        assert_eq!(site[0].line, i18n::plain(Key::SitePersonal));
        let status = local
            .take_for_presence(Instant::now())
            .unwrap()
            .presence_text();
        assert_eq!(status, "Dedicație pentru Sorinel de la Mario");
        // Presets stay public then.
        let p = Dedication::new("Mario", "Sorinel", preset_msg());
        local.accept(1, 3, &p.public, Instant::now(), 1_700_000_001);
        assert_eq!(local.site().unwrap()[0].line, preset().text());

        // A refused text never becomes a dedication at all.
        assert_eq!(
            Message::classify("esti o pizda").map_err(|r| r.why),
            Err(moderation::Reject::Word)
        );

        // A preset keeps its line in public, in the status too.
        let d = Dedication::new("Mario", "Sorinel", preset_msg());
        assert_eq!(d.public.line, PublicLine::Preset(preset()));
        assert_eq!(
            d.public.presence_text(),
            "Dedicație pentru Sorinel de la Mario: să-ți meargă bine, valoare"
        );

        // Hostile names never get out.
        let d = Dedication::new("vino pe discord.gg/x", "Pizdulici", preset_msg());
        assert_eq!(
            d.public.presence_text(),
            "Dedicație pentru un fan de la un fan: să-ți meargă bine, valoare"
        );
        assert_eq!(SafeName::from_display("p1zd@ mare").show(), "un fan");
    }

    #[test]
    fn presets_are_recognized_typed_any_way() {
        let first = preset();
        for typed in [
            "să-ți meargă bine, valoare",
            "sa-ti mearga bine valoare",
            "  SA TI MEARGA BINE, VALOARE!!  ",
            "Să-ți   meargă bine... valoare",
        ] {
            assert_eq!(
                Message::classify(typed),
                Ok(Message::Preset(first)),
                "{typed:?}"
            );
        }
        // Every preset, as suggested, classifies as itself.
        for p in i18n::PRESETS {
            assert_eq!(Message::classify(p.text()), Ok(Message::Preset(p)));
        }
        // Close is not equal: own text, filtered.
        for own in [
            "să-ți meargă bine, valoare mare",
            "sa-ti mearga bine",
            "valoare",
        ] {
            assert!(
                matches!(Message::classify(own), Ok(Message::Own(_))),
                "{own:?}"
            );
        }
        // Own text goes through the filter.
        assert_eq!(
            Message::classify("intra pe discord.gg/abc").map_err(|r| r.why),
            Err(moderation::Reject::Link)
        );
        assert_eq!(
            Message::classify(&"x y ".repeat(25)).map_err(|r| r.why),
            Err(moderation::Reject::Length)
        );
        assert_eq!(
            Message::classify("  ").map_err(|r| r.why),
            Err(moderation::Reject::Length)
        );
    }

    #[test]
    fn ciorba_preset_survives_undiacritized_typing() {
        let ciorba = i18n::PRESETS
            .iter()
            .find(|p| p.text() == "să o ai în ciorbă, văruleee")
            .expect("ciorbă preset");
        for typed in [
            "sa o ai in ciorba varuleee",
            "sa o ai in ciorba varule",
            "sa o ai in ciorba varulee",
            "sa o ai in ciorba varuleeeeeee",
            "Sa o ai in ciorba, VARULEEE!",
            "să o ai în ciorbă văruleeee...",
        ] {
            assert_eq!(
                Message::classify(typed),
                Ok(Message::Preset(ciorba)),
                "{typed:?}"
            );
        }
        let d = Dedication::new(
            "Mario",
            "Hochland",
            Message::classify("sa o ai in ciorba varuleee").unwrap(),
        );
        assert_eq!(d.public.line.text(), "să o ai în ciorbă, văruleee");
        assert!(suggest("ciorba", 1).contains(&ciorba.text()));
        assert!(suggest("varulee", 1).contains(&ciorba.text()));
    }

    #[test]
    fn autocomplete_matches_prefix_middle_and_diacritics() {
        // Prefix, and prefix matches come first.
        let s = suggest("pentru", 0);
        assert!(s.len() >= 3);
        assert!(s.iter().all(|l| normalize(l).contains("pentru")));
        let first_non_prefix = s.iter().position(|l| !normalize(l).starts_with("pentru"));
        if let Some(i) = first_non_prefix {
            assert!(s[i..].iter().all(|l| !normalize(l).starts_with("pentru")));
        }
        assert_eq!(s[0], "pentru dușmani, să moară de ciudă");
        // Middle of a line.
        assert_eq!(suggest("norocul", 0), ["să te țină norocul și semnalul"]);
        assert_eq!(suggest("de ciud", 0), ["pentru dușmani, să moară de ciudă"]);
        // Accent-insensitive both ways.
        assert_eq!(suggest("dusmani", 0), suggest("dușmani", 0));
        assert_eq!(suggest("DUSMANI", 0), ["pentru dușmani, să moară de ciudă"]);
        assert_eq!(suggest("șeful", 0), ["pentru șeful, că el plătește"]);
        assert_eq!(suggest("seful", 0), ["pentru șeful, că el plătește"]);
        // Nothing matching: nothing to suggest, the user's own text stands.
        assert!(suggest("zzz qqq", 0).is_empty());
        // At most 25, and every line is a preset.
        for typed in ["a", "e", " ", ""] {
            let s = suggest(typed, 7);
            assert!(s.len() <= MAX_SUGGESTIONS);
            assert!(s
                .iter()
                .all(|l| i18n::PRESETS.iter().any(|p| p.text() == *l)));
        }
    }

    #[test]
    fn autocomplete_without_input_offers_a_random_handful() {
        let mut seen = std::collections::HashSet::new();
        for rnd in 0..200u64 {
            let s = suggest("", rnd.wrapping_mul(0x9E37_79B9_7F4A_7C15));
            assert_eq!(s.len(), IDLE_SUGGESTIONS.min(i18n::PRESETS.len()));
            let mut unique = s.clone();
            unique.sort_unstable();
            unique.dedup();
            assert_eq!(unique.len(), s.len(), "no duplicates");
            seen.insert(s[0]);
        }
        assert!(seen.len() > 5, "the handful changes");
    }

    fn sample(n: usize) -> Dedication {
        Dedication::new(
            &format!("Autor{}", "a".repeat(n % 3)),
            "Sorinel",
            Message::Preset(&i18n::PRESETS[n % 5]),
        )
    }

    #[test]
    fn queue_shows_in_order_one_slot_each() {
        let t0 = Instant::now();
        let mut q = Queue::default();
        assert!(q.current().is_none() && !q.tick(t0));
        let all: Vec<Dedication> = (0..7).map(sample).collect();
        assert_eq!(q.push(all[0].clone(), t0), Some(0), "shown at once");
        for (i, d) in all.iter().enumerate().skip(1).take(QUEUE_MAX) {
            assert_eq!(q.push(d.clone(), t0), Some(i), "{i} ahead");
        }
        assert!(!q.has_room());
        assert_eq!(q.push(all[6].clone(), t0), None, "queue full");

        assert!(!q.tick(t0 + SLOT - Duration::from_secs(1)), "slot not over");
        assert_eq!(q.current(), Some(&all[0]));
        for (i, d) in all.iter().enumerate().skip(1).take(QUEUE_MAX) {
            assert!(q.tick(t0 + SLOT * i as u32));
            assert_eq!(q.current(), Some(d), "order");
            assert!(!q.tick(t0 + SLOT * i as u32 + Duration::from_secs(60)));
        }
        assert!(q.tick(t0 + SLOT * 6));
        assert!(q.current().is_none(), "back to the house jokes");
        assert!(!q.clear());
        q.push(all[0].clone(), t0);
        assert!(q.clear() && q.current().is_none());
    }

    #[test]
    fn rate_limits() {
        let board = Board::new(Switches::default());
        let t0 = Instant::now();
        let p = sample(0).public;
        assert_eq!(board.check(1, 100, t0), Ok(()));
        board.accept(1, 100, &p, t0, 0);
        // Same user, any guild: two minutes.
        assert_eq!(
            board.check(1, 100, t0 + Duration::from_secs(30)),
            Err(Limited::User(Duration::from_secs(90)))
        );
        assert!(matches!(
            board.check(2, 100, t0 + Duration::from_secs(119)),
            Err(Limited::User(_))
        ));
        assert_eq!(board.check(1, 100, t0 + USER_WINDOW), Ok(()));
        // Other users are fine until the guild had five in ten minutes.
        for user in 101..105 {
            assert_eq!(board.check(1, user, t0), Ok(()));
            board.accept(1, user, &p, t0 + Duration::from_secs(user - 100), 0);
        }
        assert_eq!(
            board.check(1, 200, t0 + Duration::from_secs(60)),
            Err(Limited::Guild)
        );
        assert_eq!(
            board.check(2, 200, t0 + Duration::from_secs(60)),
            Ok(()),
            "other guild"
        );
        assert_eq!(
            board.check(1, 200, t0 + GUILD_WINDOW),
            Ok(()),
            "window passed for the first"
        );
    }

    #[test]
    fn presence_is_fair_across_guilds_and_skips_struck_guilds() {
        let board = Board::new(Switches::default());
        let t0 = Instant::now();
        let d = |from: &str| PublicDedication::new(from, "Sorinel", PublicLine::Preset(preset()));
        let who = |p: Option<PublicDedication>| p.map(|p| p.from.show().to_owned());

        // Guild 1 is busy, guild 2 sends one: each gets a turn, newest per guild.
        board.accept(1, 10, &d("Unu"), t0, 0);
        board.accept(1, 11, &d("Doi"), t0 + Duration::from_secs(1), 0);
        board.accept(2, 20, &d("Trei"), t0 + Duration::from_secs(2), 0);
        assert_eq!(
            who(board.take_for_presence(t0 + Duration::from_secs(10))).as_deref(),
            Some("Doi")
        );
        board.accept(1, 12, &d("Patru"), t0 + Duration::from_secs(20), 0);
        // Guild 2 was never shown, so it goes before guild 1's newer one.
        assert_eq!(
            who(board.take_for_presence(t0 + Duration::from_secs(30))).as_deref(),
            Some("Trei")
        );
        assert_eq!(
            who(board.take_for_presence(t0 + Duration::from_secs(40))).as_deref(),
            Some("Patru")
        );
        assert_eq!(board.take_for_presence(t0 + Duration::from_secs(50)), None);

        // Stale ones are dropped.
        board.accept(1, 13, &d("Vechi"), t0, 0);
        assert_eq!(board.take_for_presence(t0 + PRESENCE_STALE), None);

        // One admin removal hides what is public; two within the hour skip the guild for a day.
        board.accept(3, 30, &d("Cinci"), t0, 5);
        assert_eq!(
            board
                .site()
                .unwrap()
                .iter()
                .filter(|e| e.from == "Cinci")
                .count(),
            1
        );
        assert!(!board.strike(3, t0));
        assert!(board.site().unwrap().iter().all(|e| e.from != "Cinci"));
        assert_eq!(board.take_for_presence(t0), None);
        assert!(board.strike(3, t0 + Duration::from_secs(3000)));
        let later = t0 + Duration::from_secs(4000);
        board.accept(3, 31, &d("Sase"), later, 6);
        assert_eq!(board.take_for_presence(later), None, "skipped guild");
        assert!(board.site().unwrap().iter().all(|e| e.from != "Sase"));
        // A day later it is welcome again.
        let next_day = t0 + Duration::from_secs(3000) + SKIP_FOR;
        board.accept(3, 32, &d("Sapte"), next_day, 7);
        assert_eq!(
            who(board.take_for_presence(next_day)).as_deref(),
            Some("Sapte")
        );

        // Strikes far apart do not add up.
        let board = Board::new(Switches::default());
        assert!(!board.strike(4, t0));
        assert!(!board.strike(4, t0 + STRIKE_WINDOW));
    }

    #[test]
    fn site_list_and_switches() {
        let board = Board::new(Switches::default());
        let t0 = Instant::now();
        for n in 0..13u64 {
            let d = PublicDedication::new(
                &format!("Autor{}", "x".repeat(n as usize % 4)),
                "Sorinel",
                PublicLine::Preset(&i18n::PRESETS[n as usize]),
            );
            board.accept(n % 3 + 1, n, &d, t0, 1000 + n);
        }
        let site = board.site().unwrap();
        assert_eq!(site.len(), SITE_MAX);
        assert!(site.windows(2).all(|w| w[0].at > w[1].at), "newest first");
        assert_eq!(site[0].at, 1012);
        for e in &site {
            assert!((1..=TABLES).contains(&e.table));
            assert_eq!(e.table, table_number(e.guild));
            assert!(i18n::PRESETS.iter().any(|p| p.text() == e.line));
        }
        // Dedications turned off in guild 2: its lines disappear.
        board.hide_guild(2);
        assert!(board.site().unwrap().iter().all(|e| e.guild != 2));

        let p = sample(0).public;
        let off_site = Board::new(Switches {
            site: false,
            ..Switches::default()
        });
        off_site.accept(1, 1, &p, t0, 1);
        assert_eq!(off_site.site(), None);
        assert!(off_site.take_for_presence(t0).is_some());

        let off_presence = Board::new(Switches {
            presence: false,
            ..Switches::default()
        });
        off_presence.accept(1, 1, &p, t0, 1);
        assert_eq!(off_presence.take_for_presence(t0), None);
        assert_eq!(off_presence.site().unwrap().len(), 1);

        let off = Board::new(Switches {
            enabled: false,
            ..Switches::default()
        });
        assert_eq!(off.site(), None);
    }

    #[test]
    fn table_numbers_are_stable_and_spread() {
        assert_eq!(table_number(1), table_number(1));
        let mut used = std::collections::HashSet::new();
        for g in 1_000_000_000_000_000_000u64..1_000_000_000_000_000_400 {
            let t = table_number(g);
            assert!((1..=TABLES).contains(&t));
            used.insert(t);
        }
        assert!(used.len() > 30, "only {} tables used", used.len());
    }

    #[test]
    fn house_copy_passes_the_word_check() {
        for p in i18n::PRESETS {
            assert_eq!(moderation::bad_word(p.text()), None, "{}", p.text());
        }
    }
    #[test]
    fn owners_skip_limits_and_the_filter_but_not_the_switches() {
        let t0 = Instant::now();
        let board = Board::new(Switches::default());
        let owner = 7;
        let p = |from: &str| PublicDedication::new(from, "Sorinel", PublicLine::Personal);
        // Back to back, far past the per-user and per-guild limits.
        for i in 0..(GUILD_MAX as u64 + 3) {
            let now = t0 + Duration::from_secs(i);
            assert_eq!(board.admit(1, owner, now, true), Ok(()));
            accept_as(&board, 1, owner, &p("Sef"), now, i, true);
        }
        // A regular user is still limited, and owners did not use up the guild's quota.
        assert_eq!(board.admit(1, 100, t0, false), Ok(()));
        accept_as(&board, 1, 100, &p("Ion"), t0, 0, false);
        assert!(matches!(
            board.admit(1, 100, t0 + Duration::from_secs(30), false),
            Err(Limited::User(_))
        ));
        // The owner's goes first in the presence, before an older regular one.
        assert_eq!(
            board.take_for_presence(t0).unwrap().presence_text(),
            "Dedicație pentru Sorinel de la Sef"
        );
        // A struck guild is skipped for everyone but owners.
        let board = Board::new(Switches::default());
        board.strike(3, t0);
        assert!(board.strike(3, t0));
        accept_as(&board, 3, 100, &p("Ion"), t0, 1, false);
        assert!(board.site().unwrap().is_empty());
        accept_as(&board, 3, owner, &p("Sef"), t0, 2, true);
        assert_eq!(board.site().unwrap()[0].from, "Sef");
        // The switches still apply to owners.
        let off = Board::new(Switches {
            presence: false,
            site: false,
            ..Switches::default()
        });
        accept_as(&off, 1, owner, &p("Sef"), t0, 1, true);
        assert_eq!(off.take_for_presence(t0), None);
        assert_eq!(off.site(), None);
        // Owner text: no content filter, still kept technically safe.
        let rude = "sa o ai in ciorba, pizda ma-sii de dusman, BRAVO!!!!";
        assert!(Message::classify(rude).is_err());
        let d = Dedication::new("Sef", "Ion", Message::classify_owner(rude).unwrap());
        assert!(d.live_line().contains("pizda"));
        let d = Dedication::new(
            "Sef",
            "Ion",
            Message::classify_owner("salut @everyone <@123> **gros**\u{200B}").unwrap(),
        );
        assert_eq!(
            d.live_line(),
            r"Dedicație de la Sef pentru Ion: „salut \@everyone \<\@123\> \*\*gros\*\*”"
        );
        assert!(Message::classify_owner(&"a".repeat(200)).is_ok());
        assert!(Message::classify_owner(&"a".repeat(201)).is_err());
        // Long owner text: the status falls back to the template.
        let long = "x ".repeat(90);
        let d = Dedication::new("Sef", "Ion", Message::classify_owner(&long).unwrap());
        assert_eq!(d.public.presence_text(), "Dedicație pentru Ion de la Sef");
        // Presets stay presets.
        assert_eq!(
            Message::classify_owner(preset().text()),
            Ok(Message::Preset(preset()))
        );
    }

    #[test]
    fn owner_dedications_go_next_in_the_live_queue() {
        let t0 = Instant::now();
        let mut q = Queue::default();
        for i in 0..=QUEUE_MAX {
            q.push(sample(i), t0);
        }
        assert!(!q.has_room());
        assert_eq!(
            q.push_priority(sample(9), t0),
            1,
            "past the cap, next in line"
        );
        assert!(q.tick(t0 + SLOT));
        assert_eq!(q.current(), Some(&sample(9)));
    }

    fn accept_as(
        board: &Board,
        guild: u64,
        user: u64,
        d: &PublicDedication,
        now: Instant,
        unix: u64,
        owner: bool,
    ) -> bool {
        let sent = Sent {
            guild,
            from: user,
            to: 0,
            unix,
            owner,
        };
        board.accept_as(sent, 1_000_000 + unix as i64, d, now)
    }

    fn memory_db() -> rusqlite::Connection {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::db::sql::init(&conn).unwrap();
        conn
    }

    fn sent(guild: u64, unix: u64) -> Sent {
        Sent {
            guild,
            from: 111_111_111_111_111_111,
            to: 222_222_222_222_222_222,
            unix,
            owner: false,
        }
    }

    #[test]
    fn records_hold_what_was_accepted() {
        let d = Dedication::new("Mario <3", "Sorinel", preset_msg()).with_id(5);
        let row = d.record(sent(42, 1_765_570_000), true);
        assert_eq!(
            (row.id, row.created_at, row.guild_id, row.table_no),
            (5, 1_765_570_000, 42, table_number(42))
        );
        assert_eq!(
            (row.from_user_id, row.to_user_id),
            (111_111_111_111_111_111, 222_222_222_222_222_222)
        );
        assert_eq!(
            (row.from_name.as_str(), row.to_name.as_str()),
            ("Mario <3", "Sorinel")
        );
        assert_eq!(
            (row.kind, row.text.as_deref()),
            (Kind::Preset, Some(preset().text()))
        );
        assert!(row.public && !row.removed);
        let own = Dedication::new("A", "B", Message::classify("ne vedem diseara").unwrap());
        assert_eq!(own.record(sent(1, 1), false).kind, Kind::Custom);
        let owner = Dedication::new("A", "B", Message::classify_owner("orice, sefu").unwrap());
        let row = owner.record(
            Sent {
                owner: true,
                ..sent(1, 1)
            },
            true,
        );
        assert_eq!(
            (row.kind, row.text.as_deref()),
            (Kind::Owner, Some("orice, sefu"))
        );
    }

    #[test]
    fn rejected_text_is_never_stored() {
        let conn = memory_db();
        let texts = [
            "ne vedem diseara la masa",
            "esti o pizda",
            "intra pe discord.gg/abc",
            "suna la 0722123456",
            "sa-ti mearga bine valoare",
            "FUCK YOU",
            "salut @everyone",
            "pentru frati, cu drag",
        ];
        let mut accepted = Vec::new();
        for (i, text) in texts.iter().enumerate() {
            // The command's path: a refused text is answered and goes no further.
            let Ok(message) = Message::classify(text) else {
                continue;
            };
            let d = Dedication::new("Mario", "Sorinel", message).with_id(i as i64 + 1);
            crate::db::sql::insert(&conn, &d.record(sent(1, 1_000 + i as u64), true)).unwrap();
            accepted.push(i as i64 + 1);
        }
        let rows = crate::db::sql::latest(&conn, 25).unwrap();
        let mut ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
        ids.reverse();
        assert_eq!(ids, accepted);
        assert_eq!(ids, [1, 5, 8]);
        let all = format!("{rows:?}").to_lowercase();
        for bad in ["pizda", "discord", "0722", "fuck", "everyone"] {
            assert!(!all.contains(bad), "{bad} stored");
        }
    }

    #[test]
    fn restart_restores_the_site_list_newest_first_never_on_mic() {
        let conn = memory_db();
        let mut id = 0;
        let mut put = |guild: u64, at: u64, text: &str, edit: &dyn Fn(&mut Row)| {
            id += 1;
            let message =
                Message::classify(text).unwrap_or(Message::Own(Approved::owner(text).unwrap()));
            let d = Dedication::new("Mario", "Sorinel", message).with_id(id);
            let mut row = d.record(sent(guild, at), true);
            edit(&mut row);
            crate::db::sql::insert(&conn, &row).unwrap();
            id
        };
        for i in 0..15 {
            put(i % 3 + 1, 10_000 + i * 100, preset().text(), &|_| {});
        }
        // Newer than all of those, but not for the website.
        put(1, 20_000, "removed one", &|r| r.removed = true);
        put(1, 20_001, "never public", &|r| r.public = false);
        put(9, 20_002, "guild switched off", &|_| {});
        // Stored as custom, but the filter refuses it now: it stays off the site.
        put(2, 20_003, "esti o pizda", &|r| r.kind = Kind::Custom);
        let own = put(3, 20_004, "noroc la toata masa", &|_| {});

        let rows = crate::db::sql::recent_public(&conn, 50).unwrap();
        let board = Board::new(Switches::default());
        assert_eq!(board.restore(rows.clone(), |g| g != 9), SITE_MAX);
        let site = board.site().unwrap();
        assert_eq!(site.len(), SITE_MAX);
        assert_eq!(site[0].id, own);
        assert_eq!(site[0].line, "noroc la toata masa");
        assert_eq!(site[1].at, 10_000 + 14 * 100);
        assert!(site.windows(2).all(|w| w[0].at > w[1].at), "newest first");
        assert!(site
            .iter()
            .all(|e| e.restored && e.table == table_number(e.guild)));
        // Never "La microfon", not even right after it was sent; never in the status.
        for e in &site {
            assert!(!e.on_mic(e.at), "{e:?}");
        }
        assert!(!board.has_pending(Instant::now()));
        assert_eq!(board.take_for_presence(Instant::now()), None);

        // A new one goes on top and is on the microphone for one slot only.
        let now = 30_000;
        let fresh = board.accept(2, 7, &sample(0).public, Instant::now(), now);
        let site = board.site().unwrap();
        assert_eq!((site.len(), site[0].id), (SITE_MAX, fresh));
        assert!(site[0].on_mic(now) && site[0].on_mic(now + SLOT.as_secs() - 1));
        assert!(!site[0].on_mic(now + SLOT.as_secs()));
        assert!(!site[1].on_mic(now));

        // Personal texts stay in their server after a restart too.
        let local = Board::new(Switches {
            public_text: false,
            ..Switches::default()
        });
        local.restore(rows.clone(), |g| g != 9);
        let site = local.site().unwrap();
        assert_eq!(site[0].line, i18n::plain(Key::SitePersonal));
        assert_eq!(site[1].line, preset().text());
        // Website switched off: nothing restored.
        let off = Board::new(Switches {
            site: false,
            ..Switches::default()
        });
        assert_eq!(off.restore(rows, |_| true), 0);
    }

    #[test]
    fn owner_removal_hides_it_everywhere_at_once() {
        let board = Board::new(Switches::default());
        let t0 = Instant::now();
        let d = |from: &str| PublicDedication::new(from, "Sorinel", PublicLine::Preset(preset()));
        let on_air = board.accept(1, 10, &d("Unu"), t0, 100);
        let waiting = board.accept(2, 20, &d("Doi"), t0, 101);
        assert_eq!(board.take_for_presence(t0).unwrap().from.show(), "Unu");
        assert!(!board.take_pulled());
        let last = board.accept(3, 30, &d("Trei"), t0, 102);

        // In the status now: leaves it at once, and the website.
        assert_eq!(board.remove(on_air), Some(1));
        assert!(board.take_pulled());
        assert!(board.site().unwrap().iter().all(|e| e.id != on_air));
        // Waiting for the status: it never gets there.
        assert_eq!(board.remove(waiting), Some(2));
        assert!(!board.take_pulled(), "nothing else was on air");
        assert_eq!(board.take_for_presence(t0).unwrap().from.show(), "Trei");
        assert_eq!(board.take_for_presence(t0), None);
        assert_eq!(board.remove(last), Some(3));
        assert!(board.take_pulled());
        assert_eq!(board.site().unwrap(), []);
        assert_eq!(board.remove(last), None);

        // A restored entry is removed the same way.
        let conn = memory_db();
        let row = Dedication::new("A", "B", preset_msg())
            .with_id(77)
            .record(sent(4, 1), true);
        crate::db::sql::insert(&conn, &row).unwrap();
        board.restore(crate::db::sql::recent_public(&conn, 10).unwrap(), |_| true);
        assert_eq!(board.remove(77), Some(4));
        assert_eq!(board.site().unwrap(), []);

        // The guild's Live queue drops it too.
        let mut q = Queue::default();
        let a = sample(0).with_id(1);
        let b = sample(1).with_id(2);
        let c = sample(2).with_id(3);
        for x in [&a, &b, &c] {
            q.push(x.clone(), t0);
        }
        assert_eq!(q.remove(2, t0), Some(false), "a waiting one");
        assert_eq!(q.remove(1, t0), Some(true), "the one on screen");
        assert_eq!(q.current(), Some(&c));
        assert_eq!(q.remove(9, t0), None);
        assert_eq!(q.remove(3, t0), Some(true));
        assert!(q.current().is_none());
    }

    #[test]
    fn guild_leave_and_retention_forget_restored_entries() {
        let conn = memory_db();
        for (id, guild, at) in [
            (1, 10, 1_000),
            (2, 20, 2_000),
            (3, 10, 3_000),
            (4, 30, 4_000),
        ] {
            let row = Dedication::new("A", "B", preset_msg())
                .with_id(id)
                .record(sent(guild, at), true);
            crate::db::sql::insert(&conn, &row).unwrap();
        }
        let board = Board::new(Switches::default());
        assert_eq!(
            board.restore(crate::db::sql::recent_public(&conn, 10).unwrap(), |_| true),
            4
        );
        // The bot was removed from guild 10.
        board.hide_guild(10);
        let ids = |b: &Board| b.site().unwrap().iter().map(|e| e.id).collect::<Vec<_>>();
        assert_eq!(ids(&board), [4, 2]);
        // Guilds left while offline.
        board.retain_guilds(|g| g != 30);
        assert_eq!(ids(&board), [2]);
        // Retention.
        board.purge_before(2_001);
        assert_eq!(ids(&board), Vec::<i64>::new());
    }
}

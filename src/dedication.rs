//! User dedications (`/dedication`): text filter, public-safe names, limits and queues.
//!
//! A dedication is shown in three places with different rules:
//! * the guild's own Live message: display names, the preset line and optionally a short
//!   free text which passed [`filter_text`];
//! * the bot's global presence and the website: only a [`PublicDedication`], which by
//!   construction holds nothing but two [`SafeName`]s and a preset line. There is no way
//!   to put user-written text into it.

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::i18n::{self, Key, Lang, Preset};

/// Longest accepted free text, in characters.
pub const MAX_TEXT_CHARS: usize = 60;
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
pub const SLOT: Duration = Duration::from_secs(180);
/// Two admin removals within this window...
pub const STRIKE_WINDOW: Duration = Duration::from_secs(3600);
/// ...keep a guild out of the presence and off the website for this long.
pub const SKIP_FOR: Duration = Duration::from_secs(24 * 3600);
/// A dedication not shown in the presence within this time is dropped.
const PRESENCE_STALE: Duration = Duration::from_secs(1800);
/// Dedications kept for the website (memory only).
pub const SITE_MAX: usize = 10;
/// "Tables" on the website: a guild is shown as "Masa N", never by name or id.
pub const TABLES: u64 = 40;

const BLOCKLIST: &str = include_str!("blocklist.txt");

fn blocked_words() -> impl Iterator<Item = &'static str> {
    BLOCKLIST
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
}

/// Why a free text was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reject {
    Length,
    Hidden,
    Mention,
    Link,
    Digits,
    Caps,
    Spam,
    Word,
}

impl Reject {
    pub fn key(self) -> Key {
        match self {
            Reject::Length => Key::RejectLength,
            Reject::Hidden => Key::RejectHidden,
            Reject::Mention => Key::RejectMention,
            Reject::Link => Key::RejectLink,
            Reject::Digits => Key::RejectDigits,
            Reject::Caps => Key::RejectCaps,
            Reject::Spam => Key::RejectSpam,
            Reject::Word => Key::RejectWord,
        }
    }
}

/// Lower-cases and folds diacritics and look-alike characters (Cyrillic, Greek,
/// full-width) to plain ASCII letters, so checks cannot be dodged with homoglyphs.
fn fold_char(c: char) -> char {
    let c = match c {
        '\u{FF01}'..='\u{FF5E}' => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
        _ => c,
    };
    let c = c.to_lowercase().next().unwrap_or(c);
    match c {
        'ă' | 'â' | 'á' | 'à' | 'ä' | 'ã' | 'å' | 'а' | 'α' => 'a',
        'î' | 'í' | 'ì' | 'ï' | 'і' | 'ι' | 'ı' => 'i',
        'ș' | 'ş' | 'ѕ' | 'ś' | 'š' => 's',
        'ț' | 'ţ' | 'т' | 'τ' => 't',
        'é' | 'è' | 'ë' | 'ê' | 'е' | 'ε' | 'ё' => 'e',
        'ó' | 'ò' | 'ö' | 'ô' | 'õ' | 'о' | 'ο' | 'ø' => 'o',
        'ú' | 'ù' | 'ü' | 'û' | 'υ' => 'u',
        'ç' | 'с' | 'ć' | 'č' => 'c',
        'ñ' | 'ń' => 'n',
        'р' | 'ρ' => 'p',
        'х' | 'χ' => 'x',
        'у' | 'ý' | 'ÿ' => 'y',
        'ј' => 'j',
        'к' | 'κ' => 'k',
        'м' => 'm',
        'н' => 'h',
        'в' | 'β' => 'b',
        'ԁ' | 'đ' => 'd',
        'ɡ' | 'ğ' => 'g',
        'ν' => 'v',
        'ѡ' | 'ω' => 'w',
        'ž' | 'ż' | 'ź' => 'z',
        'ł' => 'l',
        _ => c,
    }
}

fn fold(text: &str) -> String {
    text.chars().map(fold_char).collect()
}

/// Digits often written in place of letters.
fn unleet(c: char) -> char {
    match c {
        '0' => 'o',
        '1' | '!' => 'i',
        '3' => 'e',
        '4' => 'a',
        '5' | '$' => 's',
        '7' => 't',
        _ => c,
    }
}

fn collapse_repeats(word: &str) -> String {
    let mut out = String::with_capacity(word.len());
    for c in word.chars() {
        if !out.ends_with(c) {
            out.push(c);
        }
    }
    out
}

fn is_hidden(c: char) -> bool {
    c.is_control()
        || matches!(c,
            '\u{00AD}' | '\u{034F}' | '\u{061C}' | '\u{115F}' | '\u{1160}' | '\u{17B4}' | '\u{17B5}'
            | '\u{180B}'..='\u{180E}' | '\u{200B}'..='\u{200F}' | '\u{2028}'..='\u{202F}'
            | '\u{205F}'..='\u{2064}' | '\u{2066}'..='\u{206F}' | '\u{3164}' | '\u{FE00}'..='\u{FE0F}'
            | '\u{FEFF}' | '\u{FFA0}' | '\u{E0000}'..='\u{E0FFF}')
}

/// Top-level domains checked right after a dot ("site.ro").
const TLDS: &[&str] = &[
    "com", "ro", "gg", "net", "org", "io", "me", "tv", "ly", "co", "xyz", "info", "link", "app",
    "dev", "eu", "ru", "uk", "de", "fr", "md", "cc", "to", "gl", "st", "be", "fm", "online",
    "site", "store", "shop", "club", "top", "live", "biz", "us", "it", "es", "hu", "bg",
];
/// The ones still treated as a link when spaces surround the dot ("site . ro").
const STRONG_TLDS: &[&str] = &["com", "ro", "gg", "net", "org", "io", "tv", "xyz"];
/// Link and self-promotion markers, matched with everything but letters and digits removed.
const LINK_WORDS: &[&str] = &[
    "http",
    "www",
    "discordgg",
    "discordcom",
    "discordapp",
    "dotcom",
    "dotro",
    "dotgg",
    "punctcom",
    "punctro",
    "punctgg",
    "telegram",
    "whatsapp",
    "instagram",
    "tiktok",
    "onlyfans",
    "youtube",
    "twitch",
    "facebook",
    "snapchat",
];

/// `folded` must already be folded with [`fold`].
fn has_link(folded: &str) -> bool {
    if folded.contains(['/', '\\']) {
        return true;
    }
    let squashed: String = folded.chars().filter(|c| c.is_alphanumeric()).collect();
    if LINK_WORDS.iter().any(|w| squashed.contains(w)) {
        return true;
    }
    let chars: Vec<char> = folded.chars().collect();
    let letters_from = |start: usize| -> String {
        chars[start..]
            .iter()
            .take_while(|c| c.is_alphabetic())
            .collect()
    };
    for (i, c) in chars.iter().enumerate() {
        if *c != '.' {
            continue;
        }
        // "name.tld": a dot glued between a word and a known ending.
        if i > 0 && chars[i - 1].is_alphanumeric() && TLDS.contains(&letters_from(i + 1).as_str()) {
            return true;
        }
        // "name . tld" and "n a m e . t l d": spaces do not help.
        let before = chars[..i].iter().rev().find(|c| !c.is_whitespace());
        let mut after = String::new();
        for c in chars[i + 1..].iter().filter(|c| !c.is_whitespace()) {
            if !c.is_alphabetic() {
                break;
            }
            after.push(*c);
            if after.len() > 4 {
                break;
            }
        }
        let spaced_out = chars[i + 1..]
            .iter()
            .collect::<String>()
            .split_whitespace()
            .take(2)
            .all(|t| t.chars().count() == 1);
        let glued_next: String = chars[i + 1..]
            .iter()
            .skip_while(|c| c.is_whitespace())
            .take_while(|c| c.is_alphabetic())
            .collect();
        if before.is_some_and(|c| c.is_alphanumeric())
            && (STRONG_TLDS.contains(&glued_next.as_str())
                || (spaced_out && STRONG_TLDS.iter().any(|t| after.starts_with(t))))
        {
            return true;
        }
    }
    false
}

/// `folded` must already be folded with [`fold`].
fn has_blocked_word(folded: &str) -> bool {
    let plain: String = folded.chars().map(unleet).collect();
    let tokens: Vec<String> = plain
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
        .collect();
    let collapsed: Vec<String> = tokens.iter().map(|t| collapse_repeats(t)).collect();
    let squashed: String = tokens.concat();
    // "f u c k": runs of single letters, read as one word.
    let mut spelled: Vec<String> = vec![String::new()];
    for token in &tokens {
        if token.chars().count() == 1 {
            if let Some(run) = spelled.last_mut() {
                run.push_str(token);
            }
        } else {
            spelled.push(String::new());
        }
    }
    blocked_words().any(|word| {
        if word.chars().count() <= 4 {
            let short = collapse_repeats(word);
            tokens.iter().any(|t| t == word)
                || collapsed.contains(&short)
                || spelled.iter().any(|s| s.contains(word))
        } else {
            tokens.iter().any(|t| t.contains(word))
                || collapsed
                    .iter()
                    .any(|t| t.contains(&collapse_repeats(word)))
                || squashed.contains(word)
        }
    })
}

fn has_long_number(folded: &str) -> bool {
    let mut digits = 0;
    for c in folded.chars() {
        if c.is_numeric() {
            digits += 1;
            if digits >= 5 {
                return true;
            }
        } else if !matches!(c, ' ' | '-' | '.' | '(' | ')' | '+') {
            digits = 0;
        }
    }
    false
}

fn is_shouting(text: &str) -> bool {
    let letters = text.chars().filter(|c| c.is_alphabetic()).count();
    let upper = text.chars().filter(|c| c.is_uppercase()).count();
    letters >= 8 && upper * 10 > letters * 7
}

fn is_spam(folded: &str) -> bool {
    let run_of_four = |s: &str| {
        let chars: Vec<char> = s.chars().collect();
        chars.windows(4).any(|w| w.iter().all(|c| *c == w[0]))
    };
    let compact: String = folded.chars().filter(|c| !c.is_whitespace()).collect();
    let words: Vec<&str> = folded.split_whitespace().collect();
    run_of_four(&words.join(" "))
        || run_of_four(&compact)
        || words
            .windows(3)
            .any(|w| w[0] == w[1] && w[1] == w[2] && w[0].chars().count() > 1)
}

/// Letters of the Latin script (incl. Romanian diacritics).
fn is_latin_letter(c: char) -> bool {
    c.is_alphabetic() && (c as u32) < 0x250
}

const MARKDOWN: &[char] = &['\\', '*', '_', '~', '`', '|', '>', '[', ']', '(', ')'];

fn escape_markdown(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    for c in text.chars() {
        if MARKDOWN.contains(&c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// A user-written text which passed the filter, markdown-escaped. Shown only in the
/// author's own guild.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FreeText(String);

impl FreeText {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Checks a free dedication text. Strict on purpose: when in doubt, refuse with a reason.
pub fn filter_text(raw: &str) -> Result<FreeText, Reject> {
    let text = raw.trim();
    if text.is_empty() || text.chars().count() > MAX_TEXT_CHARS {
        return Err(Reject::Length);
    }
    if text.chars().any(is_hidden) {
        return Err(Reject::Hidden);
    }
    if text.contains(['@', '#', '\u{FF20}', '\u{FF03}', '\u{FE6B}', '\u{FE5F}']) {
        return Err(Reject::Mention);
    }
    let folded = fold(text);
    if has_link(&folded) {
        return Err(Reject::Link);
    }
    if has_long_number(&folded) {
        return Err(Reject::Digits);
    }
    if has_blocked_word(&folded) {
        return Err(Reject::Word);
    }
    if is_shouting(text) {
        return Err(Reject::Caps);
    }
    if is_spam(&folded) {
        return Err(Reject::Spam);
    }
    // Whatever is left must be plain writing: Latin letters, digits and common punctuation.
    let plain = |c: char| {
        is_latin_letter(c)
            || c.is_ascii_digit()
            || c == ' '
            || ".,!?'\"-:;„”’".contains(c)
            || MARKDOWN.contains(&c)
    };
    if !text.chars().all(plain) {
        return Err(Reject::Hidden);
    }
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    Ok(FreeText(escape_markdown(&collapsed)))
}

/// A display name for the guild's own message: no mentions, no markdown, no hidden
/// characters, at most 32 characters. `None` if nothing is left.
pub fn guild_name(display: &str) -> Option<String> {
    let cleaned: String = display
        .chars()
        .filter(|c| !is_hidden(*c) && !matches!(c, '@' | '#' | '<' | '>'))
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let cut: String = collapsed.chars().take(MAX_GUILD_NAME_CHARS).collect();
    let cut = cut.trim();
    (!cut.is_empty()).then(|| escape_markdown(cut))
}

/// A name fit for the global presence and the website: letters, spaces and hyphens only,
/// at most 20 characters, clean of links and blocked words. Anything else is "a fan".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SafeName(Option<String>);

impl SafeName {
    pub fn from_display(display: &str) -> Self {
        let kept: String = display
            .chars()
            .filter(|c| is_latin_letter(*c) || *c == ' ' || *c == '-')
            .collect();
        let collapsed = kept.split_whitespace().collect::<Vec<_>>().join(" ");
        let cut: String = collapsed.chars().take(MAX_PUBLIC_NAME_CHARS).collect();
        let name = cut.trim_matches(|c: char| c == ' ' || c == '-').to_owned();
        let folded = fold(&name);
        let letters = name.chars().filter(|c| c.is_alphabetic()).count();
        if letters < 2
            || has_link(&folded)
            || has_blocked_word(&folded)
            || is_spam(&folded)
            || is_shouting(&name) && letters > 12
        {
            Self(None)
        } else {
            Self(Some(name))
        }
    }

    /// The name, or "un fan" / "a fan".
    pub fn show(&self, lang: Lang) -> &str {
        self.0.as_deref().unwrap_or(i18n::plain(lang, Key::Fan))
    }
}

/// The only form of a dedication which may leave its guild (presence, website):
/// sanitized names and a preset line. It cannot carry free text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublicDedication {
    from: SafeName,
    to: SafeName,
    preset: &'static Preset,
}

impl PublicDedication {
    pub fn new(from_display: &str, to_display: &str, preset: &'static Preset) -> Self {
        Self {
            from: SafeName::from_display(from_display),
            to: SafeName::from_display(to_display),
            preset,
        }
    }

    /// Status text: fixed template and names only (the presence is global: Romanian).
    pub fn presence_text(&self) -> String {
        i18n::nth(
            Lang::Ro,
            Key::PresenceDedication,
            0,
            &[
                ("t", self.to.show(Lang::Ro)),
                ("a", self.from.show(Lang::Ro)),
            ],
        )
    }
}

/// A dedication as accepted in its guild.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dedication {
    pub public: PublicDedication,
    from: String,
    to: String,
    text: Option<FreeText>,
}

impl Dedication {
    pub fn new(
        from_display: &str,
        to_display: &str,
        preset: &'static Preset,
        text: Option<FreeText>,
    ) -> Self {
        Self {
            public: PublicDedication::new(from_display, to_display, preset),
            from: guild_name(from_display).unwrap_or_default(),
            to: guild_name(to_display).unwrap_or_default(),
            text,
        }
    }

    /// The line for the guild's Live message.
    pub fn live_line(&self, lang: Lang) -> String {
        let fan = i18n::plain(lang, Key::Fan);
        let name = |n: &'_ str| {
            if n.is_empty() {
                fan.to_owned()
            } else {
                n.to_owned()
            }
        };
        let (from, to) = (name(&self.from), name(&self.to));
        let mut args = vec![
            ("a", from.as_str()),
            ("t", to.as_str()),
            ("m", self.public.preset.text(lang)),
        ];
        match &self.text {
            Some(text) => {
                args.push(("x", text.as_str()));
                i18n::nth(lang, Key::UserDedicationText, 0, &args)
            }
            None => i18n::nth(lang, Key::UserDedication, 0, &args),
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
    guild: u64,
    pub table: u64,
    pub from: String,
    pub to: String,
    pub line: &'static str,
    /// Unix seconds.
    pub at: u64,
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

/// Global switches (`DEDICATIONS`, `DEDICATIONS_IN_PRESENCE`, `DEDICATIONS_ON_SITE`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Switches {
    pub enabled: bool,
    pub presence: bool,
    pub site: bool,
}

impl Default for Switches {
    fn default() -> Self {
        Self {
            enabled: true,
            presence: true,
            site: true,
        }
    }
}

struct Pending {
    guild: u64,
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
}

/// Bot-wide dedication bookkeeping: rate limits, admin-removal strikes, the presence
/// queue and the website list. Memory only.
pub struct Board {
    switches: Switches,
    inner: Mutex<Inner>,
}

impl Board {
    pub fn new(switches: Switches) -> Self {
        Self {
            switches,
            inner: Mutex::default(),
        }
    }

    pub fn switches(&self) -> Switches {
        self.switches
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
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

    /// Records an accepted dedication and offers it to the presence and the website.
    pub fn accept(
        &self,
        guild: u64,
        user: u64,
        dedication: &PublicDedication,
        now: Instant,
        unix: u64,
    ) {
        let mut inner = self.lock();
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
        if inner.skipped_until.get(&guild).is_some_and(|t| now < *t) {
            return;
        }
        if self.switches.presence {
            // One pending dedication per guild: the newest wins.
            inner.pending.retain(|p| p.guild != guild);
            inner.pending.push_back(Pending {
                guild,
                dedication: dedication.clone(),
                at: now,
            });
        }
        if self.switches.site {
            inner.recent.push_front(SiteEntry {
                guild,
                table: table_number(guild),
                from: dedication.from.show(Lang::Ro).to_owned(),
                to: dedication.to.show(Lang::Ro).to_owned(),
                line: dedication.preset.ro,
                at: unix,
            });
            inner.recent.truncate(SITE_MAX);
        }
    }

    fn drop_public(inner: &mut Inner, guild: u64) {
        inner.pending.retain(|p| p.guild != guild);
        inner.recent.retain(|e| e.guild != guild);
    }

    /// The guild's admins removed a dedication (turned dedications off while some were up,
    /// or deleted the Live message showing one). Two within an hour: the guild is kept out
    /// of the presence and off the website for a day. Returns `true` when that happens.
    pub fn strike(&self, guild: u64, now: Instant) -> bool {
        let mut inner = self.lock();
        Self::drop_public(&mut inner, guild);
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
        Self::drop_public(&mut self.lock(), guild);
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
            (inner.shown.get(&p.guild).copied(), p.at)
        })?;
        let pending = inner.pending.remove(pick)?;
        inner.shown.insert(pending.guild, now);
        Some(pending.dedication)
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
    fn filter_accepts_plain_dedications() {
        for ok in [
            "Sa traiesti, nasule!",
            "Pentru Sorinel, cu drag",
            "La mulți ani, frate. Să fii sănătos!",
            "te pup, valoare",
            "Respect pentru toata gasca, de la noi",
            "ne vedem la 8, la masa 3",
            "Best cousin ever, see you Saturday",
            "E ok, nu-i bai",
            "Bravo. De la noi toti",
            "Pentru Ana-Maria: esti cea mai tare",
        ] {
            assert!(filter_text(ok).is_ok(), "refused: {ok}");
        }
    }

    #[test]
    fn filter_rejects_links_handles_numbers_and_abuse() {
        use Reject::*;
        let cases: &[(&str, Reject)] = &[
            // Links and domains, plain and disguised.
            ("intra pe http://site.ro", Link),
            ("www.manele.ro", Link),
            ("vino pe discord.gg/abc", Link),
            ("discord.gg", Link),
            ("d i s c o r d . g g", Link),
            ("d i s c o r d g g slash abc", Link),
            ("site . ro vino", Link),
            ("manele.ro", Link),
            ("urmareste canalul t.me", Link),
            ("cauta-ma pe instagram", Link),
            ("server tare, discord punct gg, hai", Link),
            ("dіscord.gg", Link),             // Cyrillic і
            ("ｗｗｗ．ｓｉｔｅ．ｒｏ", Link), // full-width
            ("vizitati siteul meu dot com", Link),
            ("a/b", Link),
            // Mentions and channels.
            ("salut @everyone", Mention),
            ("#general e tare", Mention),
            ("mail la ion＠mail", Mention),
            // Phone-like numbers.
            ("suna la 0722123456", Digits),
            ("07 22 12 34 56", Digits),
            ("cod 1-2-3-4-5", Digits),
            // Hidden and control characters, emoji and other scripts.
            ("sal\u{200B}ut", Hidden),
            ("salut\nlume", Hidden),
            ("\u{202E}tulas", Hidden),
            ("bravo \u{1F600}", Hidden),
            ("привет всем", Hidden),
            // Shouting and spam.
            ("CUMPARATI ACUM DE LA NOI", Caps),
            ("heeeeey frate", Spam),
            ("bravo!!!!", Spam),
            ("hai hai hai hai", Spam),
            ("a a a a a a", Spam),
            // Blocklist, with the usual dodges.
            ("esti un retard", Word),
            ("f u c k you", Word),
            ("fuuck asta", Word),
            ("sh1t happens", Word),
            ("mare ρula", Word),
            // Length.
            ("", Length),
            ("   ", Length),
        ];
        for (text, why) in cases {
            assert_eq!(filter_text(text), Err(*why), "{text:?}");
        }
        let long = "a b ".repeat(16);
        assert_eq!(filter_text(&long), Err(Length));
    }

    #[test]
    fn filter_escapes_markdown() {
        for part in [
            "**gras**",
            "_italic_",
            "[link](x)",
            "`cod`",
            "~taiat~",
            ">citat",
            "|x|",
        ] {
            assert!(filter_text(part).is_ok(), "{part}: {:?}", filter_text(part));
        }
        let all = "**gras** _italic_ [link](x) `cod` ~taiat~ >citat |x|";
        let text = filter_text(all).unwrap();
        assert_eq!(
            text.as_str(),
            r"\*\*gras\*\* \_italic\_ \[link\]\(x\) \`cod\` \~taiat\~ \>citat \|x\|"
        );
        // Whitespace runs collapse.
        assert_eq!(
            filter_text("  salut    lume ").unwrap().as_str(),
            "salut lume"
        );
    }

    #[test]
    fn public_names_keep_letters_only_or_fall_back() {
        let name = |s| SafeName::from_display(s).show(Lang::Ro).to_owned();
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
        assert_eq!(SafeName::from_display("#1").show(Lang::En), "a fan");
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

    #[test]
    fn free_text_never_reaches_the_public_form() {
        let secret = "text liber secret";
        let text = filter_text(secret).ok();
        assert!(text.is_some());
        let d = Dedication::new("Mario", "Sorinel", preset(), text);
        // The guild sees it...
        assert!(d.live_line(Lang::Ro).contains(secret));
        assert_eq!(
            Dedication::new("Mario", "Sorinel", preset(), None).live_line(Lang::Ro),
            "Dedicație de la Mario pentru Sorinel: să-ți meargă bine, valoare"
        );
        // ...the presence and the website cannot: the public form has no field for it.
        let PublicDedication {
            from,
            to,
            preset: p,
        } = d.public.clone();
        assert_eq!(
            (from.show(Lang::Ro), to.show(Lang::Ro)),
            ("Mario", "Sorinel")
        );
        assert_eq!(p.id, preset().id);
        assert_eq!(
            d.public.presence_text(),
            "Dedicație pentru Sorinel de la Mario"
        );

        let board = Board::new(Switches::default());
        board.accept(1, 2, &d.public, Instant::now(), 1_700_000_000);
        let site = format!("{:?}", board.site());
        assert!(!site.contains(secret));
        let presence = board
            .take_for_presence(Instant::now())
            .unwrap()
            .presence_text();
        assert!(!presence.contains(secret));

        // Hostile names never get out either.
        let d = Dedication::new("vino pe discord.gg/x", "0722123456", preset(), None);
        assert_eq!(
            d.public.presence_text(),
            "Dedicație pentru un fan de la un fan"
        );
    }

    fn sample(n: usize) -> Dedication {
        Dedication::new(
            &format!("Autor{}", "a".repeat(n % 3)),
            "Sorinel",
            &i18n::PRESETS[n % 5],
            None,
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
        let d = |from: &str| PublicDedication::new(from, "Sorinel", preset());
        let who = |p: Option<PublicDedication>| p.map(|p| p.from.show(Lang::Ro).to_owned());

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
                &i18n::PRESETS[n as usize],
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
            assert!(i18n::PRESETS.iter().any(|p| p.ro == e.line));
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
    fn blocklist_file_is_well_formed() {
        let words: Vec<&str> = blocked_words().collect();
        assert!(words.len() >= 30);
        for w in &words {
            assert!(
                w.chars().all(|c| c.is_ascii_lowercase()),
                "blocklist entries are lower-case ASCII: {w}"
            );
            assert_eq!(fold(w), **w);
        }
        // The house copy itself must pass.
        for p in i18n::PRESETS {
            assert!(
                !has_blocked_word(&fold(p.ro)) && !has_blocked_word(&fold(p.en)),
                "{}",
                p.id
            );
        }
    }
}

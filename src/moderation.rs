//! Content checks for what users write into dedications and for names shown publicly.
//!
//! A dedication text is accepted only through [`approve`], which returns an
//! [`Approved`] text: the only kind of user text which may appear outside its server
//! (the bot's status, the website). Checks, in order: length, hidden or control
//! characters, `@`/`#`, links and self-promotion, phone-like numbers, obscene words and
//! slurs ([`bad_word`], word data in `src/moderation.txt`), shouting, repeated-character
//! spam, and finally only plain Latin writing. When in doubt, refuse with a reason.

use std::collections::HashSet;
use std::sync::OnceLock;

use crate::i18n::Key;

/// Longest accepted dedication text, in characters.
pub const MAX_TEXT_CHARS: usize = 80;
/// Longest text a bot owner may send.
pub const OWNER_MAX_TEXT_CHARS: usize = 200;

/// Why a text was refused.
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

/// A refusal: the reason shown to the user and the rule that matched, for debug logs.
/// Neither holds any of the refused text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Refused {
    pub why: Reject,
    pub rule: &'static str,
}

fn refuse(why: Reject, rule: &'static str) -> Refused {
    Refused { why, rule }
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

pub(crate) fn fold(text: &str) -> String {
    text.chars().map(fold_char).collect()
}

pub(crate) fn collapse_repeats(word: &str) -> String {
    let mut out = String::with_capacity(word.len());
    for c in word.chars() {
        if !out.ends_with(c) {
            out.push(c);
        }
    }
    out
}

pub(crate) fn is_hidden(c: char) -> bool {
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
pub(crate) fn has_link(folded: &str) -> bool {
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

pub(crate) fn is_shouting(text: &str) -> bool {
    let letters = text.chars().filter(|c| c.is_alphabetic()).count();
    let upper = text.chars().filter(|c| c.is_uppercase()).count();
    letters >= 8 && upper * 10 > letters * 7
}

pub(crate) fn is_spam(folded: &str) -> bool {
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
pub(crate) fn is_latin_letter(c: char) -> bool {
    c.is_alphabetic() && (c as u32) < 0x250
}

const MARKDOWN: &[char] = &['\\', '*', '_', '~', '`', '|', '>', '[', ']', '(', ')'];

/// Escapes markdown, and `@` and `<` so nothing can read as a mention (`@everyone`,
/// `<@id>`, `<@&role>`, `<#channel>`).
pub(crate) fn escape_markdown(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    for c in text.chars() {
        if MARKDOWN.contains(&c) || c == '@' || c == '<' {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

// ---------------------------------------------------------------------------------------
// Obscene words and slurs.

const WORDS: &str = include_str!("moderation.txt");

#[derive(Debug)]
enum Endings {
    /// The word is the stem plus one of these endings (`""`: the bare stem).
    Exact(Vec<String>),
    /// The word starts with the stem.
    Prefix,
    /// The stem anywhere, also across spaces and separators.
    Anywhere,
}

#[derive(Debug)]
struct Rule {
    stem: String,
    endings: Endings,
}

impl Rule {
    /// `word` against the rule as written, and with letters held longer counted once.
    fn matches(&self, word: &str) -> bool {
        let collapsed = collapse_repeats(word);
        let stem = collapse_repeats(&self.stem);
        match &self.endings {
            Endings::Exact(endings) => endings.iter().any(|e| {
                let full = format!("{}{e}", self.stem);
                word == full || collapsed == collapse_repeats(&full)
            }),
            Endings::Prefix => word.starts_with(&self.stem) || collapsed.starts_with(&stem),
            Endings::Anywhere => word.contains(&self.stem) || collapsed.contains(&stem),
        }
    }
}

#[derive(Debug, Default)]
struct Words {
    rules: Vec<Rule>,
    allow: HashSet<String>,
    allow_prefix: Vec<String>,
}

impl Words {
    fn parse(data: &str) -> Self {
        let mut words = Words::default();
        let mut section = "";
        for line in data.lines().map(str::trim) {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if line.starts_with('[') {
                section = line;
                continue;
            }
            match section {
                "[block]" => {
                    let (stem, endings) = line.split_once(':').unwrap_or((line, "-"));
                    let endings = endings.trim();
                    let endings = match endings {
                        "*" => Endings::Prefix,
                        "**" => Endings::Anywhere,
                        list => Endings::Exact(
                            list.split(',')
                                .map(str::trim)
                                .map(|e| {
                                    if e == "-" {
                                        String::new()
                                    } else {
                                        e.to_owned()
                                    }
                                })
                                .collect(),
                        ),
                    };
                    words.rules.push(Rule {
                        stem: stem.trim().to_owned(),
                        endings,
                    });
                }
                "[allow]" => match line.strip_suffix('*') {
                    Some(prefix) => words.allow_prefix.push(prefix.to_owned()),
                    None => {
                        words.allow.insert(line.to_owned());
                    }
                },
                _ => {}
            }
        }
        words
    }

    fn allowed(&self, word: &str) -> bool {
        self.allow.contains(word)
            || self
                .allow_prefix
                .iter()
                .any(|p| word.starts_with(p.as_str()))
    }

    fn blocked(&self, word: &str) -> bool {
        !word.is_empty() && !self.allowed(word) && self.rules.iter().any(|r| r.matches(word))
    }
}

fn words() -> &'static Words {
    static WORDS_PARSED: OnceLock<Words> = OnceLock::new();
    WORDS_PARSED.get_or_init(|| Words::parse(WORDS))
}

/// Reads leetspeak as letters. `symbols`: also `!`, `|`, `@`, `$` (which otherwise
/// separate words: "pula!" must stay "pula").
fn unleet(c: char, symbols: bool) -> char {
    match c {
        '0' => 'o',
        '1' => 'i',
        '3' => 'e',
        '4' => 'a',
        '5' => 's',
        '7' => 't',
        '!' | '|' if symbols => 'i',
        '@' if symbols => 'a',
        '$' if symbols => 's',
        _ => c,
    }
}

/// The text as the word check reads it: folded, `ph` as `f`, leetspeak as letters.
fn word_forms(text: &str) -> [String; 2] {
    let folded = fold(text).replace("ph", "f");
    [false, true].map(|symbols| folded.chars().map(|c| unleet(c, symbols)).collect())
}

/// Longest run of adjacent short tokens joined back into one word ("p u l a", "pi zda").
const JOIN_MAX: usize = 4;
/// Only fragments this short are joined: a deliberate split leaves short pieces.
const FRAGMENT_MAX: usize = 3;

/// Which way of reading the text found an obscene word or slur, if any.
pub fn bad_word(text: &str) -> Option<&'static str> {
    let words = words();
    for form in word_forms(text) {
        let tokens: Vec<&str> = form
            .split(|c: char| !c.is_alphanumeric())
            .filter(|t| !t.is_empty())
            .collect();
        if tokens.iter().any(|t| words.blocked(t)) {
            return Some("word");
        }
        // Words split with spaces or separators, joined back.
        for start in 0..tokens.len() {
            let mut joined = String::new();
            for token in tokens[start..].iter().take(JOIN_MAX) {
                if token.chars().count() > FRAGMENT_MAX {
                    break;
                }
                joined.push_str(token);
                if joined.len() > token.len() && words.blocked(&joined) {
                    return Some("split word");
                }
            }
        }
        // The strongest stems, with every separator removed.
        let squashed: String = tokens.concat();
        let collapsed = collapse_repeats(&squashed);
        if words.rules.iter().any(|r| {
            matches!(r.endings, Endings::Anywhere)
                && (squashed.contains(&r.stem) || collapsed.contains(&collapse_repeats(&r.stem)))
        }) {
            return Some("squashed word");
        }
    }
    None
}

// ---------------------------------------------------------------------------------------
// Approval.

/// A user text which passed [`approve`]: whitespace collapsed, nothing hidden. The only
/// user text allowed outside its server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Approved(String);

impl Approved {
    /// As written (status, website: neither renders markdown).
    pub fn plain(&self) -> &str {
        &self.0
    }

    /// Markdown-escaped, for Discord messages.
    pub fn markdown(&self) -> String {
        escape_markdown(&self.0)
    }

    /// A bot owner's text (`OWNER_IDS`): no content filter, only what keeps it technically
    /// safe. Hidden and control characters are removed, whitespace collapsed, at most
    /// [`OWNER_MAX_TEXT_CHARS`]; markdown and mentions are escaped on display
    /// ([`Self::markdown`]) and the status falls back to its template when too long.
    pub fn owner(raw: &str) -> Result<Self, Refused> {
        let kept: String = raw.chars().filter(|c| !is_hidden(*c)).collect();
        let text = kept.split_whitespace().collect::<Vec<_>>().join(" ");
        if text.is_empty() || text.chars().count() > OWNER_MAX_TEXT_CHARS {
            return Err(refuse(Reject::Length, "owner length"));
        }
        Ok(Self(text))
    }
}

/// Checks a dedication text. Strict on purpose: when in doubt, refuse with a reason.
pub fn approve(raw: &str) -> Result<Approved, Refused> {
    let text = raw.trim();
    if text.is_empty() || text.chars().count() > MAX_TEXT_CHARS {
        return Err(refuse(Reject::Length, "length"));
    }
    if text.chars().any(is_hidden) {
        return Err(refuse(Reject::Hidden, "hidden characters"));
    }
    if text.contains(['@', '#', '\u{FF20}', '\u{FF03}', '\u{FE6B}', '\u{FE5F}']) {
        return Err(refuse(Reject::Mention, "mention"));
    }
    let folded = fold(text);
    if has_link(&folded) {
        return Err(refuse(Reject::Link, "link"));
    }
    if has_long_number(&folded) {
        return Err(refuse(Reject::Digits, "long number"));
    }
    if let Some(rule) = bad_word(text) {
        return Err(refuse(Reject::Word, rule));
    }
    if is_shouting(text) {
        return Err(refuse(Reject::Caps, "caps"));
    }
    if is_spam(&folded) {
        return Err(refuse(Reject::Spam, "repeats"));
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
        return Err(refuse(Reject::Hidden, "script"));
    }
    Ok(Approved(
        text.split_whitespace().collect::<Vec<_>>().join(" "),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(text: &str) -> Result<Approved, Reject> {
        approve(text).map_err(|r| r.why)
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
            assert!(check(ok).is_ok(), "refused: {ok}");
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
            assert_eq!(check(text), Err(*why), "{text:?}");
        }
        let long = "a b ".repeat(21);
        assert_eq!(check(&"a b ".repeat(20)).map(|_| ()), Ok(()), "80 is fine");
        assert_eq!(check(&long), Err(Length));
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
            assert!(check(part).is_ok(), "{part}: {:?}", check(part));
        }
        let all = "**gras** _italic_ [link](x) `cod` ~taiat~ >citat |x|";
        let text = check(all).unwrap();
        assert_eq!(
            text.markdown(),
            r"\*\*gras\*\* \_italic\_ \[link\]\(x\) \`cod\` \~taiat\~ \>citat \|x\|"
        );
        // Whitespace runs collapse.
        assert_eq!(check("  salut    lume ").unwrap().plain(), "salut lume");
    }

    #[test]
    fn obscenity_table() {
        // (text, accepted?)
        let cases: &[(&str, bool)] = &[
            // The owner's line and ordinary dedications.
            ("să o ai în ciorbă, văruleee", true),
            ("sa o ai in ciorba varuleee", true),
            ("La mulți ani, frate!", true),
            ("pentru Sorinel din Germania, te pup", true),
            // Innocent words that contain a stem (Scunthorpe).
            ("mi-am luat un pulover nou", true),
            ("praf de pulbere", true),
            ("doctor pulmonar de nota 10", true),
            ("toata populatia de pe canal", true),
            ("pentru muiere mea, cu drag", true),
            ("muierușcă dragă, te iubesc", true),
            ("o cana de cacao calda", true),
            ("ia un scaun si stai cu noi", true),
            ("un viitor futurist", true),
            ("o sugestie de la masa 5", true),
            ("curcubeu peste canal", true),
            ("un spic de grau pentru tine", true),
            ("un cocktail pentru nasul", true),
            ("cu drag din Niger", true),
            ("un fagot si o vioara", true),
            ("tigaie de fonta pentru bucatar", true),
            ("pulsul petrecerii", true),
            ("Scunthorpe e departe", true),
            // Inflections and diacritics.
            ("pula", false),
            ("pulă mare", false),
            ("ce pulii", false),
            ("esti o pizdă", false),
            ("pizdulici", false),
            ("muie dusmanilor", false),
            ("futu-ți", false),
            ("te fut", false),
            ("futută", false),
            ("căcat", false),
            ("cacatu asta", false),
            ("curvă", false),
            ("ce curve", false),
            ("târfă", false),
            ("bulangiu", false),
            ("coaiele mele", false),
            ("sugi", false),
            ("homalău", false),
            ("poponar", false),
            ("țigane", false),
            ("esti un retardat", false),
            // English.
            ("fuck you", false),
            ("motherfucker", false),
            ("bullshit", false),
            ("cunt", false),
            ("nigga", false),
            ("faggot", false),
            ("phuck", false),
            // Leetspeak.
            ("p1zda", false),
            ("sh1t", false),
            ("pu7a", true), // 7 is t: "puta", not a listed word
            ("fu(k", false),
            ("cur4", true), // "cura": no
            ("c4c4t", false),
            // Separators and splits.
            ("p.u.l.a", false),
            ("p u l a", false),
            ("p-u-l-a", false),
            ("pi zda", false),
            ("f u c k", false),
            ("p_i_z_d_a", false),
            // Homoglyphs (Cyrillic а, Greek ρ, full width).
            ("pizdа", false),
            ("ρula", false),
            ("ｐｕｌａ", false),
            // Repeated letters.
            ("puuuuula", false),
            ("muieeee", false),
            ("fuuuuck", false),
        ];
        assert!(cases.len() >= 40);
        let mut wrong = Vec::new();
        for (text, ok) in cases {
            let got = check(text);
            let fine = match (ok, &got) {
                (true, Ok(_)) => true,
                (false, Err(Reject::Word)) => true,
                // Refused for another good reason is fine for bad words too.
                (false, Err(_)) => true,
                _ => false,
            };
            if !fine {
                wrong.push(format!("{text:?} -> {got:?}"));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
        // Bad words are refused as words (not by luck of another rule).
        for text in [
            "pula", "p.u.l.a", "pi zda", "ρula", "puuuuula", "c4c4t", "phuck",
        ] {
            assert_eq!(check(text).map(|_| ()), Err(Reject::Word), "{text}");
        }
        // Links and handles are still caught.
        for (text, why) in [
            ("intra pe discord.gg/abc", Reject::Link),
            ("vino pe www.site.ro", Reject::Link),
            ("cauta-ma pe tiktok", Reject::Link),
            ("@everyone salut", Reject::Mention),
            ("suna la 0722 123 456", Reject::Digits),
        ] {
            assert_eq!(check(text).map(|_| ()), Err(why), "{text}");
        }
    }

    #[test]
    fn refusals_name_the_rule_not_the_text() {
        let r = approve("ești o p.i.z.d.a").unwrap_err();
        assert_eq!(r.why, Reject::Word);
        assert!(r.rule.contains("word"));
        assert!(!format!("{r:?}").contains("pizd"));
        assert_eq!(approve("www.x.ro").unwrap_err().rule, "link");
    }

    #[test]
    fn word_data_is_well_formed() {
        let words = words();
        assert!(words.rules.len() >= 40, "{}", words.rules.len());
        for r in &words.rules {
            assert!(
                r.stem.chars().all(|c| c.is_ascii_lowercase()) && r.stem.len() >= 3,
                "stem {:?}",
                r.stem
            );
            if let Endings::Exact(endings) = &r.endings {
                assert!(!endings.is_empty());
                assert!(endings
                    .iter()
                    .all(|e| e.chars().all(|c| c.is_ascii_lowercase())));
            }
        }
        // Allowed words really are allowed, and none of them is itself listed as bad.
        assert!(words.allowed("pulover") && words.allowed("futurist") && words.allowed("niger"));
        assert!(!words.blocked("pulover") && !words.blocked("shiitake"));
        assert!(words.blocked("pizda") && words.blocked("fuck"));
    }
}

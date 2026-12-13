//! Song titles for display, from a station's ICY `StreamTitle` (see `icy`).
//!
//! Stations put all sorts of things in that field: slogans, phone numbers, "live @ ...",
//! their own name or domain, YouTube-style titles ("Channel - Artist - Song [video oficial]
//! 2026"). [`clean`] keeps a title only when it looks like a song and tidies it; anything
//! doubtful gives `None`, and then only the station's name is shown.
//!
//! Rules, in order:
//! 1. HTML entities decoded, control characters and repeated spaces removed, long dashes
//!    read as " - ", emoji dropped (a run of them between names reads as ", "), and
//!    anything after " | " (a show name) dropped.
//! 2. Rejected outright: links and domains (`www`, `http`, `name.ro`), `@`, a run of 6 or
//!    more digits or 9 digits in all (phone numbers), and the station's own name (its
//!    distinctive part, e.g. "tequila", "nebunya").
//! 3. Tags removed: `[...]` and `{...}` always, `(...)` unless it credits someone
//!    (`feat.`, `ft.`, `cu ...`, `remix`); standalone years (1900 to 2099); trailing "video
//!    oficial", "official video", "audio", "lyrics", "hd" and the like.
//! 4. Split on " - ". Any part that is station talk ("radio", "asculți", "difuzăm") rejects
//!    the whole title. Three or more parts whose first one is a channel or label ("Nek
//!    Music Tv", "... Records", "... Production") lose that first part.
//! 5. Two or more parts: "Artist - Song", kept. One part: kept only when it is two or more
//!    plain words with nothing promotional in them ("Narcisa Iubiiubirea mea"); a single
//!    word ("Nicoleta") could be a show, a DJ or a jingle, so it is not shown.

use crate::station::Station;

/// Longest title shown (well inside Discord's embed limits).
pub const MAX_CHARS: usize = 200;

/// Words that mark station talk anywhere in a title.
const STATION_TALK: &[&str] = &[
    "radio",
    "asculti",
    "ascultati",
    "asculți",
    "ascultați",
    "difuzam",
    "difuzăm",
    "www",
];
/// Words a one-part title may not contain: promotion rather than a song.
const PROMO: &[&str] = &[
    "manele",
    "manelele",
    "manelelor",
    "hit",
    "hituri",
    "hiturile",
    "hiturilor",
    "top",
    "fm",
    "muzica",
    "muzică",
    "nonstop",
    "non-stop",
    "live",
    "online",
    "program",
    "emisiune",
    "emisiunea",
    "reclama",
    "reclamă",
];
/// Words that make a first part a channel or label, not an artist.
const LABEL: &[&str] = &[
    "tv",
    "music",
    "muzica",
    "muzică",
    "records",
    "record",
    "media",
    "production",
    "productions",
    "prod",
    "official",
    "oficial",
    "channel",
    "studio",
    "studios",
    "entertainment",
    "events",
];
/// Trailing words that are upload tags, not part of the song.
const TAIL_TAGS: &[&str] = &[
    "oficial",
    "official",
    "video",
    "videoclip",
    "clip",
    "audio",
    "lyrics",
    "lyric",
    "versuri",
    "hd",
    "hq",
    "4k",
];
/// Top-level domains seen in station slogans.
const TLDS: &[&str] = &[
    "ro", "com", "net", "org", "eu", "fm", "info", "live", "show", "md", "tv", "biz", "io", "me",
];
/// Words of a station name that do not identify it.
const GENERIC_NAME_WORDS: &[&str] = &["radio", "manele", "fm", "ro", "hit"];

/// Decode the HTML entities some encoders emit (`&amp;`, `&#39;`, `&#x27;`, ...).
/// Unknown entities are kept verbatim.
pub fn decode_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(pos) = rest.find('&') {
        out.push_str(&rest[..pos]);
        rest = &rest[pos..];
        let decoded = rest
            .find(';')
            .filter(|&end| end > 1 && end <= 10)
            .and_then(|end| decode_one(&rest[1..end]).map(|c| (c, end)));
        match decoded {
            Some((c, end)) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn decode_one(entity: &str) -> Option<char> {
    match entity {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        "nbsp" => Some(' '),
        _ => {
            let num = entity.strip_prefix('#')?;
            let code = match num.strip_prefix(['x', 'X']) {
                Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                None => num.parse().ok()?,
            };
            char::from_u32(code)
        }
    }
}

/// Letters and digits only, lower case: "Radio DizoManele" -> "radiodizomanele".
fn compact(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// The words of `s`, lower case, without surrounding punctuation.
fn words(s: &str) -> impl Iterator<Item = String> + '_ {
    s.split_whitespace()
        .map(|w| {
            w.trim_matches(|c: char| !c.is_alphanumeric())
                .to_lowercase()
        })
        .filter(|w| !w.is_empty())
}

fn collapse(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A link or a domain name anywhere in the text.
fn has_domain(s: &str) -> bool {
    let lower = s.to_lowercase();
    if lower.contains("www") || lower.contains("http") || lower.contains("://") {
        return true;
    }
    lower.split_whitespace().any(|token| {
        let token = token.trim_matches(|c: char| !c.is_alphanumeric());
        token.rsplit_once('.').is_some_and(|(name, tld)| {
            TLDS.contains(&tld) && name.chars().filter(|c| c.is_alphanumeric()).count() >= 2
        })
    })
}

/// Phone numbers and other long numbers.
fn has_long_number(s: &str) -> bool {
    let mut run = 0;
    let mut total = 0;
    for c in s.chars() {
        if c.is_ascii_digit() {
            run += 1;
            total += 1;
            if run >= 6 {
                return true;
            }
        } else {
            run = 0;
        }
    }
    total >= 9
}

/// The parts of a station's name that identify it: the whole name, and what is left
/// without the generic words when that is distinctive (6+ characters: "tequila").
fn station_marks(station: &Station) -> Vec<String> {
    let mut marks = vec![compact(&station.name)];
    let own: String = words(&station.name)
        .filter(|w| !GENERIC_NAME_WORDS.contains(&w.as_str()))
        .collect();
    if own.chars().count() >= 6 {
        marks.push(own);
    }
    if station.id.len() >= 6 {
        marks.push(station.id.replace('-', ""));
    }
    marks
}

/// A parenthesised group worth keeping: it credits someone.
fn is_credit(inner: &str) -> bool {
    let lower = inner.trim().to_lowercase();
    ["feat", "ft.", "ft ", "featuring", "cu ", "remix", "rmx"]
        .iter()
        .any(|p| lower.starts_with(p))
        || lower.ends_with("remix")
}

/// Drops `[...]`, `{...}` and non-credit `(...)` groups. An unclosed group is dropped to
/// the end.
fn drop_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(pos) = rest.find(['[', '{', '(']) {
        out.push_str(&rest[..pos]);
        let open = rest[pos..].chars().next().unwrap_or('(');
        let close = match open {
            '[' => ']',
            '{' => '}',
            _ => ')',
        };
        let after = &rest[pos + 1..];
        match after.find(close) {
            Some(end) => {
                let inner = &after[..end];
                if open == '(' && is_credit(inner) {
                    out.push('(');
                    out.push_str(inner.trim());
                    out.push(')');
                } else {
                    out.push(' ');
                }
                rest = &after[end + 1..];
            }
            None => {
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

fn is_year(word: &str) -> bool {
    word.len() == 4
        && word.chars().all(|c| c.is_ascii_digit())
        && (word.starts_with("19") || word.starts_with("20"))
}

/// Removes standalone years and trailing upload tags.
fn drop_years_and_tail(s: &str) -> String {
    let mut kept: Vec<&str> = s
        .split_whitespace()
        .filter(|w| !is_year(w.trim_matches(|c: char| !c.is_alphanumeric())))
        .collect();
    while let Some(last) = kept.last() {
        let w = last
            .trim_matches(|c: char| !c.is_alphanumeric())
            .to_lowercase();
        if w.is_empty() || TAIL_TAGS.contains(&w.as_str()) {
            kept.pop();
        } else {
            break;
        }
    }
    kept.join(" ")
}

fn trim_part(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || "-|·•:,.;~*_/\\".contains(c))
}

/// The title to show for `raw` on `station`, or `None` when it does not look like a song.
pub fn clean(raw: &str, station: &Station) -> Option<String> {
    let decoded = decode_entities(raw);
    let text: String = decoded
        .chars()
        .map(|c| {
            if c.is_control() {
                ' '
            } else if matches!(c, '–' | '—' | '−') {
                '-'
            } else {
                c
            }
        })
        .collect();
    let text = collapse(&split_emoji(&text));
    // "Artist - Song | Show name": what follows the bar is about the show, not the song.
    let text = text
        .split(" | ")
        .next()
        .unwrap_or_default()
        .trim()
        .to_owned();
    if text.is_empty() || has_domain(&text) || text.contains('@') || has_long_number(&text) {
        return None;
    }
    let squeezed = compact(&text);
    if station_marks(station)
        .iter()
        .any(|m| !m.is_empty() && squeezed.contains(m.as_str()))
    {
        return None;
    }

    let text = collapse(&drop_tags(&text));
    let mut parts: Vec<String> = text
        .split(" - ")
        .map(|p| drop_years_and_tail(trim_part(p)))
        .map(|p| trim_part(&p).to_owned())
        .filter(|p| !p.is_empty())
        .collect();
    if parts
        .iter()
        .any(|p| words(p).any(|w| STATION_TALK.contains(&w.as_str())))
    {
        return None;
    }
    if parts.len() >= 3 && words(&parts[0]).any(|w| LABEL.contains(&w.as_str())) {
        parts.remove(0);
    }
    if !parts.iter().all(|p| p.chars().any(char::is_alphabetic)) {
        return None;
    }
    let title = match parts.len() {
        0 => return None,
        1 => {
            let part = &parts[0];
            let plain = part.split_whitespace().count() >= 2
                && part
                    .chars()
                    .all(|c| c.is_alphabetic() || c.is_whitespace() || "'’&.,!".contains(c))
                && !words(part).any(|w| PROMO.contains(&w.as_str()));
            if !plain {
                return None;
            }
            part.clone()
        }
        _ => parts.join(" - "),
    };
    if title.chars().count() > MAX_CHARS {
        let mut cut: String = title.chars().take(MAX_CHARS - 1).collect();
        cut = cut.trim_end().to_owned();
        cut.push('…');
        return Some(cut);
    }
    Some(title)
}

/// Emoji go (never shown); a run of them between names reads as a separator:
/// "Printesa💃🏻Jador❎Costi - Song" is "Printesa, Jador, Costi - Song".
fn split_emoji(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut pending = false;
    for c in text.chars() {
        if crate::effects::is_emoji(c) {
            pending = true;
            continue;
        }
        if pending {
            pending = false;
            let before = out.trim_end();
            let glue = !before.is_empty()
                && !before.ends_with(['-', ',', '(', '['])
                && !c.is_whitespace()
                && c != '-';
            let len = before.len();
            out.truncate(len);
            out.push_str(if glue { ", " } else { " " });
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::station;

    fn on(id: &str, raw: &str) -> Option<String> {
        let s = &station::all()[station::find(id).unwrap()];
        clean(raw, s)
    }

    #[test]
    fn the_samples_heard_on_the_stations() {
        let cases: &[(&str, &str, Option<&str>)] = &[
            ("tequila", "Iarna Manelelor ... by radiotequila.ro", None),
            // One word: an artist, a show or a jingle; not shown.
            ("nebunya", "Nicoleta", None),
            (
                "nebunya",
                "Narcisa  Iubiiubirea mea",
                Some("Narcisa Iubiiubirea mea"),
            ),
            ("hitfm", "0735751968 - Ovidiu live @ Radio Hit Fm", None),
            // "Nicolae Guta" alone is not a song: the whole slogan goes.
            (
                "stil",
                "Nicolae Guta - Radio Stil Romania - Asculti Hit dupa HIT pe",
                None,
            ),
            (
                "unu",
                "Raluka - Never Give Up (Radio Edit)",
                Some("Raluka - Never Give Up"),
            ),
            (
                "bubuiala",
                "Nicolae Guta si Modjo - Campionii cu machiala",
                Some("Nicolae Guta si Modjo - Campionii cu machiala"),
            ),
            ("vechi", "Radio Manele Vechi RO", None),
            ("trapanele", "RadioTrapanele.ro Manele Top", None),
            (
                "fm",
                "Nek Music Tv - Nicolae Guta - Anii mei [video oficial] 2026",
                Some("Nicolae Guta - Anii mei"),
            ),
            // Heard in the live check (2026-12-13).
            (
                "bubuiala",
                "Printesa💃🏻Jador❎Baboiash❎Nicu Paleru❎Costi - Asta Seara | Casa pe Dos",
                Some("Printesa, Jador, Baboiash, Nicu Paleru, Costi - Asta Seara"),
            ),
            ("nebunya", "Live Dj Nice", None),
            ("hitfm", "MC Green Live", None),
            ("fm", "FMRadioManele.Ro - Manele UNA si UNA", None),
            ("stil", "Radio Stil Romania - Asculti Hit dupa HIT pe www.radiostill.ro", None),
            (
                "unu",
                "Nicolae Guta  Susanu - Hai Saruta - Ma (KalashnikoFF Remix)",
                Some("Nicolae Guta Susanu - Hai Saruta - Ma (KalashnikoFF Remix)"),
            ),
            (
                "flo",
                "Guta, Printesa de Aur, Don Genove, Susanu si Brazilianu - Ma mananca palma stanga",
                Some("Guta, Printesa de Aur, Don Genove, Susanu si Brazilianu - Ma mananca palma stanga"),
            ),
            ("unu", "Song Bun 🔥🔥 - Artist", Some("Song Bun - Artist")),
            ("unu", "🔥 Artist - Song 🔥", Some("Artist - Song")),
        ];
        for (station, raw, want) in cases {
            assert_eq!(on(station, raw).as_deref(), *want, "{station}: {raw:?}");
        }
    }

    #[test]
    fn tags_years_and_credits() {
        let t = |raw| on("flo", raw);
        assert_eq!(
            t("Florin Salam - Saruta-ma (Official Video)").as_deref(),
            Some("Florin Salam - Saruta-ma")
        );
        assert_eq!(
            t("Florin Salam - Saruta-ma (feat. Costel Biju) [HD]").as_deref(),
            Some("Florin Salam - Saruta-ma (feat. Costel Biju)")
        );
        assert_eq!(
            t("Jador - Mama 2025 Videoclip Oficial").as_deref(),
            Some("Jador - Mama")
        );
        assert_eq!(
            t("Babi Minune - Bani (cu Bogdan DLP) (Audio 2024)").as_deref(),
            Some("Babi Minune - Bani (cu Bogdan DLP)")
        );
        assert_eq!(
            t("Tzanca Uraganu - Ce viata (").as_deref(),
            Some("Tzanca Uraganu - Ce viata")
        );
        assert_eq!(
            t("Asu - Cel mai tare – Remix").as_deref(),
            Some("Asu - Cel mai tare - Remix"),
            "long dashes are separators"
        );
        assert_eq!(
            t("Costi Ionita Records - Adi Minune - Iubirea mea").as_deref(),
            Some("Adi Minune - Iubirea mea")
        );
        assert_eq!(
            t("David Deejay &amp; Dony - Temptation").as_deref(),
            Some("David Deejay & Dony - Temptation")
        );
    }

    #[test]
    fn junk_is_rejected() {
        for raw in [
            "",
            "   ",
            " - ",
            "1234 - 5678",
            "Asculti Doar HITURI! - wWw.RadioTequila.Ro",
            "Radio Tequila - Live",
            "Florin Salam - Tequila Sunrise",
            "Suna la 0722 123 456 pentru dedicatii",
            "Dedicatii la 0722-123-456",
            "Manele Non-Stop",
            "Top Manele 2026",
            "http://example.com/stream",
            "Asculta-ne pe www.radio.ro",
            "Live @ Club",
            "Nicolae Guta - Asculti Radio",
        ] {
            assert_eq!(on("tequila", raw), None, "{raw:?}");
        }
        // The station's own name, on its own station only for the distinctive part.
        assert_eq!(on("nebunya", "Radio Nebunya"), None);
        assert_eq!(on("nebunya", "Nebunya Hits - Partea 2"), None);
        assert_eq!(on("bubuiala", "Bubuiala de Craciun - Mix"), None);
        // Generic words of another station's name are fine in a song.
        assert_eq!(
            on("vechi", "Prietenii vechi - Dani Mocanu").as_deref(),
            Some("Prietenii vechi - Dani Mocanu")
        );
    }

    #[test]
    fn long_titles_are_cut() {
        let long = format!("{} - {}", "a".repeat(150), "b".repeat(150));
        let t = on("tequila", &long).unwrap();
        assert_eq!(t.chars().count(), MAX_CHARS);
        assert!(t.ends_with('…'));
    }

    #[test]
    fn decodes_common_entities() {
        assert_eq!(
            decode_entities("David Deejay &amp; Dony - Temptation"),
            "David Deejay & Dony - Temptation"
        );
        assert_eq!(decode_entities("Rock &#39;n&#x27; Roll"), "Rock 'n' Roll");
        assert_eq!(decode_entities("&lt;b&gt;&quot;x&quot;"), "<b>\"x\"");
        assert_eq!(decode_entities("Ș&#259;"), "Șă");
        assert_eq!(decode_entities("A & B"), "A & B");
        assert_eq!(decode_entities("&bogus; x"), "&bogus; x");
        assert_eq!(decode_entities("tail &"), "tail &");
        assert_eq!(decode_entities("&#xZZ;"), "&#xZZ;");
    }
}

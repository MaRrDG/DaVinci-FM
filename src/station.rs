//! The stations DaVinci FM relays (`stations.txt`, compiled in), and the reconnect policy
//! every station's hub follows: mirrors in turn, exponential backoff with jitter, give up.
//!
//! Station names live only in `stations.txt`: every text that shows one (Discord, the
//! website, the Terms of Service) takes it from here.

use std::sync::LazyLock;
use std::time::Duration;

/// The station list as shipped (`id | name | url[, mirror...]` per line).
pub const STATIONS_TXT: &str = include_str!("../stations.txt");

/// Consecutive stream failures after which a station's hub gives up.
pub const MAX_FAILURES: u32 = 5;
/// First reconnect delay; it doubles with every failure.
pub const BACKOFF_BASE: Duration = Duration::from_secs(2);
/// Longest reconnect delay, jitter included.
pub const BACKOFF_MAX: Duration = Duration::from_secs(60);
/// After giving up, a station is left alone this long: a listener asking for it again
/// meanwhile waits (silence) instead of opening a connection at once.
pub const DEAD_FOR: Duration = Duration::from_secs(60);

const MAX_ID_CHARS: usize = 32;
const MAX_NAME_CHARS: usize = 100;

/// One station: its id (`/radio cumetrie:` value, `/live/<id>`, state file), its public
/// name and its stream URLs (the first, then the mirrors).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Station {
    pub id: String,
    pub name: String,
    pub urls: Vec<String>,
}

impl Station {
    /// Stream URL for `mirror` (wraps around).
    pub fn url(&self, mirror: usize) -> &str {
        &self.urls[mirror % self.urls.len()]
    }
}

/// Parses a station list. Blank lines and `#` comments are skipped; anything else must be
/// a valid station line, with unique ids and names.
pub fn parse(text: &str) -> Result<Vec<Station>, String> {
    let mut stations: Vec<Station> = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let at = |e: &str| format!("stations line {}: {e}", n + 1);
        let mut parts = line.splitn(3, '|').map(str::trim);
        let (Some(id), Some(name), Some(urls)) = (parts.next(), parts.next(), parts.next()) else {
            return Err(at("expected `id | name | url[, mirror...]`"));
        };
        let id_ok = (1..=MAX_ID_CHARS).contains(&id.len())
            && id
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if !id_ok {
            return Err(at(&format!(
                "id {id:?} must be 1 to {MAX_ID_CHARS} of a-z, 0-9, -"
            )));
        }
        let chars = name.chars().count();
        if !(1..=MAX_NAME_CHARS).contains(&chars) || name.chars().any(char::is_control) {
            return Err(at(&format!(
                "name {name:?} must be 1 to {MAX_NAME_CHARS} characters"
            )));
        }
        let urls: Vec<String> = urls
            .split(',')
            .map(str::trim)
            .filter(|u| !u.is_empty())
            .map(str::to_owned)
            .collect();
        if urls.is_empty() {
            return Err(at("no stream URL"));
        }
        if let Some(bad) = urls.iter().find(|u| {
            !(u.starts_with("http://") || u.starts_with("https://"))
                || u.contains(char::is_whitespace)
        }) {
            return Err(at(&format!("{bad:?} is not an http(s) URL")));
        }
        if stations.iter().any(|s| s.id == id) {
            return Err(at(&format!("duplicate id {id:?}")));
        }
        if stations.iter().any(|s| s.name.eq_ignore_ascii_case(name)) {
            return Err(at(&format!("duplicate name {name:?}")));
        }
        stations.push(Station {
            id: id.to_owned(),
            name: name.to_owned(),
            urls,
        });
    }
    if stations.is_empty() {
        return Err("no stations".to_owned());
    }
    Ok(stations)
}

static ALL: LazyLock<Vec<Station>> = LazyLock::new(|| {
    // The file is part of the build and checked by the tests: an error here is a bad edit.
    parse(STATIONS_TXT).unwrap_or_else(|e| panic!("stations.txt: {e}"))
});

/// Every station, in the file's order.
pub fn all() -> &'static [Station] {
    &ALL
}

/// Index of the station with this id.
pub fn find(id: &str) -> Option<usize> {
    all().iter().position(|s| s.id == id)
}

/// Delay before reconnect attempt number `failures` (1-based): 2 s doubling each time
/// (2, 4, 8, 16, 32 s), times a random 0.75 to 1.25 so stations and restarts do not retry
/// in step, never more than [`BACKOFF_MAX`]. `rnd` is any random number.
pub fn backoff(failures: u32, rnd: u64) -> Duration {
    let exp = BACKOFF_BASE.saturating_mul(1 << failures.clamp(1, 16).saturating_sub(1));
    let jitter = 0.75 + (rnd % 1_000_001) as f64 / 2_000_000.0;
    exp.mul_f64(jitter).min(BACKOFF_MAX)
}

/// Consecutive-failure count after one more upstream connection ended.
/// A connection that stayed up long enough (`healthy`) starts the count over.
pub fn failures_after(failures: u32, healthy: bool) -> u32 {
    if healthy {
        1
    } else {
        failures.saturating_add(1)
    }
}

/// A station named in `text`, if any: a whole name, or a distinctive id ("tequila"),
/// ignoring case. For the copy tests: names come from `stations.txt` only, never from a
/// text file of the bot or the site.
#[cfg(test)]
pub fn named_in(text: &str) -> Option<&'static str> {
    let lower = text.to_lowercase();
    all().iter().find_map(|s| {
        let named = lower.contains(&s.name.to_lowercase())
            || (s.id.len() >= 6 && lower.contains(s.id.as_str()));
        named.then_some(s.name.as_str())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_in_finds_names_and_distinctive_ids() {
        assert_eq!(named_in("Mergem la radio tequila"), Some("Radio Tequila"));
        assert_eq!(named_in("x NEBUNYA y"), Some("Radio Nebunya"));
        assert_eq!(named_in("FM Radio Manele"), Some("FM Radio Manele"));
        assert_eq!(named_in("manele vechi, radio, fm, stil"), None);
    }

    #[test]
    fn the_shipped_stations_file_is_valid() {
        let list = parse(STATIONS_TXT).unwrap();
        assert_eq!(all(), &list[..]);
        let ids: Vec<&str> = list.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "tequila",
                "nebunya",
                "unu",
                "hitfm",
                "stil",
                "bubuiala",
                "flo",
                "vechi",
                "trapanele",
                "fm"
            ]
        );
        // Discord takes at most 25 fixed choices.
        assert!(list.len() <= 25);
        // The first station keeps the old http mirrors as fallbacks.
        assert_eq!(list[0].urls.len(), 4);
        assert!(list[0].urls[0].starts_with("https://"));
        assert!(list[0].urls[1..]
            .iter()
            .all(|u| u.starts_with("http://") && u.ends_with(":7000/")));
        for s in &list {
            assert!(!s.urls.is_empty());
            assert!(!s.name.chars().any(crate::effects::is_emoji), "{}", s.name);
        }
        assert_eq!(find("nebunya"), Some(1));
        assert_eq!(find("Nebunya"), None);
        assert_eq!(find("nu-exista"), None);
    }

    #[test]
    fn parsing_rules() {
        let ok = parse(
            "# comment\n\n a | Radio A | https://a.example/stream , http://b.example:8000/ \n\
             b-2 | B | http://c.example/\n",
        )
        .unwrap();
        assert_eq!(ok.len(), 2);
        assert_eq!(ok[0].id, "a");
        assert_eq!(ok[0].name, "Radio A");
        assert_eq!(
            ok[0].urls,
            ["https://a.example/stream", "http://b.example:8000/"]
        );
        assert_eq!(ok[0].url(3), "http://b.example:8000/");
        for bad in [
            "",
            "# only comments\n",
            "a | A",
            "A | Upper | http://x/",
            "a b | Space | http://x/",
            "a | | http://x/",
            "a | A |",
            "a | A | ftp://x/",
            "a | A | http://x/\na | B | http://y/",
            "a | A | http://x/\nb | a | http://y/",
            &format!("{} | A | http://x/", "a".repeat(33)),
            &format!("a | {} | http://x/", "n".repeat(101)),
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn failure_count_resets_after_a_healthy_connection() {
        let mut f = 0;
        for expected in 1..=MAX_FAILURES {
            f = failures_after(f, false);
            assert_eq!(f, expected);
        }
        assert_eq!(failures_after(4, true), 1);
        assert_eq!(failures_after(u32::MAX, false), u32::MAX);
    }

    #[test]
    fn backoff_doubles_with_jitter_and_is_capped() {
        let secs = |f, r| backoff(f, r).as_secs_f64();
        for (failures, nominal) in [(0, 2.0), (1, 2.0), (2, 4.0), (3, 8.0), (4, 16.0), (5, 32.0)] {
            let lo = secs(failures, 0);
            let hi = secs(failures, 1_000_000);
            assert!((lo - nominal * 0.75).abs() < 1e-6, "{failures}: {lo}");
            assert!((hi - nominal * 1.25).abs() < 1e-6, "{failures}: {hi}");
        }
        // Spread: different random numbers give different delays.
        let mut seen: Vec<u128> = (0..50u64)
            .map(|r| backoff(3, r.wrapping_mul(0x9E37_79B9_7F4A_7C15)).as_millis())
            .collect();
        seen.sort_unstable();
        seen.dedup();
        assert!(seen.len() > 20);
        // Capped, never zero, whatever the count.
        for f in [6, 7, 10, 31, 32, u32::MAX] {
            for r in [0, 500_000, u64::MAX] {
                let d = backoff(f, r);
                assert!(
                    d <= BACKOFF_MAX && d >= Duration::from_secs(1),
                    "{f}: {d:?}"
                );
            }
        }
        assert_eq!(backoff(9, 1_000_000), BACKOFF_MAX);
    }
}

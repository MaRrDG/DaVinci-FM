//! The one stream DaVinci FM plays (Radio Tequila Manele, internal only): mirrors, rotation, backoff.

use std::time::Duration;

/// Manele stream mirrors (SHOUTcast v2, MP3 128 kbps at the root path).
pub const MIRRORS: &[&str] = &[
    "http://asculta.radiotequila.ro:7000/",
    "http://live.radiotequila.ro:7000/",
    "http://live2.radiotequila.ro:7000/",
];

/// Consecutive stream failures after which the bot gives up.
pub const MAX_FAILURES: u32 = 5;

/// Mirror URL at `idx` (wraps around).
pub fn mirror(idx: usize) -> &'static str {
    MIRRORS[idx % MIRRORS.len()]
}

/// Starting mirror for a guild, spreading guilds evenly across mirrors.
pub fn start_index(guild_id: u64) -> usize {
    // u64 % small len always fits in usize.
    (guild_id % MIRRORS.len() as u64) as usize
}

/// Next mirror after `current` (wraps around).
pub fn next_index(current: usize) -> usize {
    (current + 1) % MIRRORS.len()
}

/// `/currentsong` URL on the same host:port as the given stream URL.
pub fn currentsong_url(stream_url: &str) -> String {
    format!("{}/currentsong", stream_url.trim_end_matches('/'))
}

/// Delay before reconnect attempt number `failures` (1-based): 2 s, 5 s, then 10 s.
pub fn backoff(failures: u32) -> Duration {
    let secs = match failures {
        0 | 1 => 2,
        2 => 5,
        _ => 10,
    };
    Duration::from_secs(secs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mirrors_are_well_formed() {
        assert_eq!(MIRRORS.len(), 3);
        for u in MIRRORS {
            assert!(u.starts_with("http://") && u.ends_with(":7000/"), "{u}");
        }
    }

    #[test]
    fn start_index_spreads_guilds() {
        let mut hits = [0usize; 3];
        for g in 1_000_000_000_000_000u64..1_000_000_000_000_300 {
            hits[start_index(g)] += 1;
        }
        assert_eq!(hits, [100, 100, 100]);
        assert!(start_index(u64::MAX) < MIRRORS.len());
    }

    #[test]
    fn rotation_visits_every_mirror_then_wraps() {
        let start = start_index(1234567890123456789);
        let mut idx = start;
        let mut seen = vec![mirror(idx)];
        for _ in 1..MIRRORS.len() {
            idx = next_index(idx);
            seen.push(mirror(idx));
        }
        seen.sort_unstable();
        seen.dedup();
        assert_eq!(seen.len(), MIRRORS.len());
        assert_eq!(next_index(idx), start);
        assert_eq!(mirror(4), MIRRORS[1]);
    }

    #[test]
    fn currentsong_on_same_host() {
        assert_eq!(
            currentsong_url("http://live2.radiotequila.ro:7000/"),
            "http://live2.radiotequila.ro:7000/currentsong"
        );
        assert_eq!(
            currentsong_url("http://a.b:7000"),
            "http://a.b:7000/currentsong"
        );
    }

    #[test]
    fn backoff_schedule() {
        assert_eq!(backoff(1).as_secs(), 2);
        assert_eq!(backoff(2).as_secs(), 5);
        assert_eq!(backoff(3).as_secs(), 10);
        assert_eq!(backoff(9).as_secs(), 10);
    }
}

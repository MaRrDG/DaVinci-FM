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

/// Consecutive-failure count after one more upstream connection ended.
/// A connection that stayed up long enough (`healthy`) starts the count over.
pub fn failures_after(failures: u32, healthy: bool) -> u32 {
    if healthy {
        1
    } else {
        failures.saturating_add(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn mirrors_are_well_formed() {
        assert_eq!(MIRRORS.len(), 3);
        for u in MIRRORS {
            assert!(u.starts_with("http://") && u.ends_with(":7000/"), "{u}");
        }
    }

    #[test]
    fn rotation_visits_every_mirror_then_wraps() {
        let start = 1;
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

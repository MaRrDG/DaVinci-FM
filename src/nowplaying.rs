//! "Now playing" lookup via SHOUTcast `/currentsong`.

use std::future::Future;
use std::time::{Duration, Instant};

use crate::station::{currentsong_url, MIRRORS};

/// Max characters kept from a song title (well under Discord embed limits).
const MAX_SONG_CHARS: usize = 200;

/// Decode the HTML entities SHOUTcast may emit (`&amp;`, `&#39;`, `&#x27;`, ...).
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

/// Source-station branding that the stream metadata sometimes carries (e.g. jingles
/// like "Iarna Manelelor ... by radiotequila.ro"). The source is not named publicly.
const BRANDING: &[&str] = &[
    "by www.radiotequila.ro",
    "by radiotequila.ro",
    "www.radiotequila.ro",
    "radiotequila.ro",
    "radio tequila",
];

/// Remove station branding; `None` if nothing meaningful is left.
fn strip_branding(title: &str) -> Option<String> {
    // Station slogans ("Iarna Manelelor ... by radiotequila.ro", "Asculti Doar HITURI! -
    // wWw.RadioTequila.Ro") are not song titles: the Manele stream never publishes songs.
    if title.to_ascii_lowercase().contains("tequila") {
        return None;
    }
    let mut s = title.to_owned();
    for pat in BRANDING {
        // ASCII lowercasing keeps byte offsets identical to the original string.
        while let Some(pos) = s.to_ascii_lowercase().find(pat) {
            s.replace_range(pos..pos + pat.len(), " ");
        }
    }
    let trimmed = s
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_matches(|c: char| c.is_whitespace() || ".-–—|·…:,".contains(c))
        .to_owned();
    if trimmed.is_empty() || trimmed.to_ascii_lowercase().contains("tequila") {
        None
    } else {
        Some(trimmed)
    }
}

/// Parse a `/currentsong` body into a clean song title. Empty bodies yield `None`.
pub fn parse_currentsong(body: &str) -> Option<String> {
    let decoded = decode_entities(body.trim());
    let cleaned: String = decoded
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let collapsed = strip_branding(&cleaned.split_whitespace().collect::<Vec<_>>().join(" "))?;
    if collapsed.chars().count() > MAX_SONG_CHARS {
        let mut cut: String = collapsed.chars().take(MAX_SONG_CHARS - 1).collect();
        cut.push('…');
        return Some(cut);
    }
    Some(collapsed)
}

/// Fetch the current song from the same host:port as `stream_url`.
pub async fn fetch(client: &reqwest::Client, stream_url: &str) -> reqwest::Result<Option<String>> {
    let body = client
        .get(currentsong_url(stream_url))
        .timeout(Duration::from_secs(5))
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    Ok(parse_currentsong(&body))
}

/// How long a `/currentsong` answer is reused for website visitors.
pub const SITE_CACHE_TTL: Duration = Duration::from_secs(15);

/// Shared, single-flight cache of the current song for the website (`/api/now`).
/// Concurrent visitors wait on one upstream request; failures are cached too.
pub struct NowCache {
    client: reqwest::Client,
    ttl: Duration,
    state: tokio::sync::Mutex<Option<(Instant, Option<String>)>>,
}

impl NowCache {
    pub fn new(client: reqwest::Client) -> Self {
        Self {
            client,
            ttl: SITE_CACHE_TTL,
            state: tokio::sync::Mutex::new(None),
        }
    }

    /// Current song, fetched from the mirrors in order at most once per TTL.
    pub async fn get(&self) -> Option<String> {
        let client = self.client.clone();
        self.get_with(Instant::now(), || async move {
            for &url in MIRRORS {
                match fetch(&client, url).await {
                    Ok(Some(song)) => return Some(song),
                    Ok(None) => {}
                    Err(e) => tracing::debug!(url, error = %e, "currentsong fetch failed"),
                }
            }
            None
        })
        .await
    }

    /// Cache logic with an injectable clock and fetcher (unit tested).
    pub async fn get_with<F, Fut>(&self, now: Instant, fetcher: F) -> Option<String>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Option<String>>,
    {
        let mut state = self.state.lock().await;
        if let Some((at, song)) = state.as_ref() {
            if now.saturating_duration_since(*at) < self.ttl {
                return song.clone();
            }
        }
        let song = fetcher().await;
        *state = Some((now, song.clone()));
        song
    }
}

/// JSON body for `/api/now`: `{"song":"..."}`, or `{"song":null}` when unknown.
pub fn api_now_body(song: Option<&str>) -> String {
    serde_json::json!({ "song": song }).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_common_entities() {
        assert_eq!(
            decode_entities("David Deejay &amp; Dony - Temptation"),
            "David Deejay & Dony - Temptation"
        );
        assert_eq!(decode_entities("Rock &#39;n&#x27; Roll"), "Rock 'n' Roll");
        assert_eq!(decode_entities("&lt;b&gt;&quot;x&quot;"), "<b>\"x\"");
        assert_eq!(decode_entities("Ș&#259;"), "Șă");
    }

    #[test]
    fn keeps_unknown_or_broken_entities() {
        assert_eq!(decode_entities("A & B"), "A & B");
        assert_eq!(decode_entities("&bogus; x"), "&bogus; x");
        assert_eq!(decode_entities("tail &"), "tail &");
        assert_eq!(decode_entities("&#xZZ;"), "&#xZZ;");
    }

    #[test]
    fn parses_currentsong_body() {
        assert_eq!(
            parse_currentsong("  David Deejay &amp; Dony - Temptation\r\n").as_deref(),
            Some("David Deejay & Dony - Temptation")
        );
        assert_eq!(parse_currentsong("   \n"), None);
        assert_eq!(parse_currentsong("a\t\tb").as_deref(), Some("a b"));
    }

    #[test]
    fn truncates_long_titles() {
        let long = "x".repeat(500);
        let parsed = parse_currentsong(&long).unwrap();
        assert_eq!(parsed.chars().count(), MAX_SONG_CHARS);
        assert!(parsed.ends_with('…'));
    }

    #[test]
    fn strips_station_branding() {
        assert_eq!(
            parse_currentsong("Iarna Manelelor ... by radiotequila.ro").as_deref(),
            None,
            "station slogans are not songs"
        );
        assert_eq!(
            parse_currentsong("Asculti Doar HITURI! - wWw.RadioTequila.Ro").as_deref(),
            None
        );
        assert_eq!(
            parse_currentsong("Florin Salam - Tequila Sunrise").as_deref(),
            None,
            "anything still naming the source is hidden"
        );
        assert_eq!(parse_currentsong("www.RadioTequila.ro"), None);
        assert_eq!(parse_currentsong("Radio Tequila - Live"), None);
        assert_eq!(
            parse_currentsong("Akcent - Dragoste de inchiriat").as_deref(),
            Some("Akcent - Dragoste de inchiriat")
        );
    }

    #[test]
    fn api_now_json_decodes_entities() {
        let song = parse_currentsong("David Deejay &amp; Dony - Temptation\n");
        let v: serde_json::Value = serde_json::from_str(&api_now_body(song.as_deref())).unwrap();
        assert_eq!(v["song"], "David Deejay & Dony - Temptation");
        assert_eq!(v.as_object().map(|o| o.len()), Some(1));
        let v: serde_json::Value = serde_json::from_str(&api_now_body(None)).unwrap();
        assert!(v["song"].is_null());
    }

    #[tokio::test]
    async fn now_cache_reuses_within_ttl_and_refreshes_after() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let cache = NowCache::new(reqwest::Client::new());
        let calls = AtomicUsize::new(0);
        let fetcher = |song: Option<&'static str>| {
            let calls = &calls;
            move || async move {
                calls.fetch_add(1, Ordering::SeqCst);
                song.map(str::to_owned)
            }
        };
        let t0 = Instant::now();
        assert_eq!(
            cache.get_with(t0, fetcher(Some("A"))).await.as_deref(),
            Some("A")
        );
        let t1 = t0 + Duration::from_secs(14);
        assert_eq!(
            cache.get_with(t1, fetcher(Some("B"))).await.as_deref(),
            Some("A")
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1, "served from cache");
        let t2 = t0 + SITE_CACHE_TTL;
        assert_eq!(cache.get_with(t2, fetcher(None)).await, None);
        assert_eq!(calls.load(Ordering::SeqCst), 2, "refreshed after TTL");
        // A failed fetch is cached too, so a dead upstream is not hammered.
        let t3 = t2 + Duration::from_secs(1);
        assert_eq!(cache.get_with(t3, fetcher(Some("C"))).await, None);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    /// Hits the real Radio Tequila mirrors: checks `audio/mpeg`, decodes MP3 through
    /// songbird's own HTTP input + symphonia pipeline, and fetches `/currentsong`.
    /// Run with `cargo test -- --ignored --nocapture`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore]
    async fn live_stream_and_currentsong() {
        use songbird::input::{codecs, Input, LiveInput};

        let client = crate::player::http_client().unwrap();
        for &url in crate::station::MIRRORS {
            let resp = client.get(url).send().await.unwrap();
            assert!(resp.status().is_success(), "{url}: {}", resp.status());
            let ct = resp
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .to_owned();
            assert!(ct.contains("audio/mpeg"), "{url}: content-type {ct}");
            drop(resp);

            let input: Input =
                songbird::input::HttpRequest::new(client.clone(), url.to_owned()).into();
            let input = input
                .make_playable_async(codecs::get_codec_registry(), codecs::get_probe())
                .await
                .unwrap_or_else(|e| panic!("{url}: not playable: {e:?}"));
            let Input::Live(LiveInput::Parsed(mut parsed), _) = input else {
                panic!("{url}: input not parsed");
            };
            let (frames, rate) = tokio::task::spawn_blocking(move || {
                let mut frames = 0usize;
                let mut rate = 0u32;
                for _ in 0..50 {
                    let packet = parsed.format.next_packet().unwrap();
                    if packet.track_id() != parsed.track_id {
                        continue;
                    }
                    let decoded = parsed.decoder.decode(&packet).unwrap();
                    frames += decoded.frames();
                    rate = decoded.spec().rate;
                }
                (frames, rate)
            })
            .await
            .unwrap();
            assert!(frames > 0, "{url}: no audio decoded");

            let song = fetch(&client, url).await.unwrap();
            println!("{url}: decoded {frames} frames @ {rate} Hz, now playing {song:?}");
        }
    }
}

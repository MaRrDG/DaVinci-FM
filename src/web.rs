//! Tiny HTTP server: landing page, terms, privacy, logo, the site's stylesheet and scripts,
//! health and the web player's streams (`/live`, `/live/<station>`).

use std::convert::Infallible;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{header, HeaderName, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use bytes::Bytes;

use crate::config::{Config, INVITE_URL};
use crate::dedication::SiteEntry;
use crate::hub::WebListener;
use crate::radios::Radios;
use crate::station;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const TERMS_MD: &str = include_str!("../docs/terms.md");
const PRIVACY_MD: &str = include_str!("../docs/privacy.md");
const CONTACT_PLACEHOLDER: &str = "CONTACT_PLACEHOLDER";
/// In the terms: replaced by the list of stations (names from stations.txt).
const STATIONS_PLACEHOLDER: &str = "STATIONS_PLACEHOLDER";
const DEFAULT_CONTACT: &str = "Contact: see the bot's Discord profile";
/// How long `/api/now`, `/api/stats` and `/api/dedications` answers are reused.
const LIVE_TTL: Duration = Duration::from_secs(5);

/// What the website shows about the running bot. Absent in `WEB_ONLY` mode.
pub trait Live: Send + Sync {
    /// Non-bot members in the bot's voice channels.
    fn listeners(&self) -> usize;
    /// Recent dedications, newest first; `None` when they are not shown on the site.
    fn dedications(&self) -> Option<Vec<SiteEntry>>;
}

/// A JSON body kept for [`LIVE_TTL`], so page polls do not reach the bot's state each time.
#[derive(Default)]
struct Cached(Mutex<Option<(Instant, String)>>);

impl Cached {
    fn get(&self, fresh: impl FnOnce() -> String) -> String {
        let mut slot = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        match slot.as_ref() {
            Some((at, body)) if at.elapsed() < LIVE_TTL => body.clone(),
            _ => {
                let body = fresh();
                *slot = Some((Instant::now(), body.clone()));
                body
            }
        }
    }
}

/// Counters shared between the bot and the HTTP server.
#[derive(Default)]
pub struct Stats {
    pub ready: AtomicBool,
    pub guilds: AtomicUsize,
    pub playing: AtomicUsize,
}

/// Pages rendered once at startup.
struct Pages {
    index: String,
    terms: String,
    privacy: String,
    not_found: String,
}

/// The web player: `/live` (the default station) and `/live/<id>` stream a station's MP3
/// to browsers, at most `WEB_LISTENERS_MAX` over all stations together. Absent with
/// `WEB_PLAYER=0`.
struct WebPlayer {
    /// `WEB_LISTENERS_MAX`.
    max: usize,
    /// Browsers on any `/live` now (a seat is taken before the hub is asked).
    seats: AtomicUsize,
}

impl WebPlayer {
    /// Takes a seat unless the house is full.
    fn sit(&self) -> bool {
        let mut n = self.seats.load(Ordering::Acquire);
        while n < self.max {
            match self
                .seats
                .compare_exchange_weak(n, n + 1, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => return true,
                Err(now) => n = now,
            }
        }
        false
    }

    fn leave(&self) {
        self.seats.fetch_sub(1, Ordering::AcqRel);
    }
}

/// A browser's stream; gives its seat back when the browser goes.
struct Seated {
    listener: WebListener,
    player: Arc<WebPlayer>,
}

impl futures_core::Stream for Seated {
    type Item = Result<Bytes, Infallible>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Pin::new(&mut self.listener).poll_next(cx)
    }
}

impl Drop for Seated {
    fn drop(&mut self) {
        self.player.leave();
    }
}

#[derive(Clone)]
struct AppState {
    stats: Arc<Stats>,
    /// Every station's hub: read from memory only (titles, counts), except `/live`.
    radios: Arc<Radios>,
    pages: Arc<Pages>,
    live: Option<Arc<dyn Live>>,
    player: Option<Arc<WebPlayer>>,
    now_json: Arc<Cached>,
    stats_json: Arc<Cached>,
    dedications_json: Arc<Cached>,
}

fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

/// The stations as a markdown list, names from stations.txt (for the terms).
fn stations_markdown() -> String {
    station::all()
        .iter()
        .map(|s| format!("- {}\n", escape_html(&s.name)))
        .collect()
}

/// The landing page's station picker: a button per station, `default` pressed.
fn station_buttons(default: usize) -> String {
    station::all()
        .iter()
        .enumerate()
        .map(|(i, s)| {
            format!(
                "<li><button type=\"button\" class=\"cum-b js-cum\" data-id=\"{}\" aria-pressed=\"{}\">{}</button></li>\n",
                escape_html(&s.id),
                i == default,
                escape_html(&s.name)
            )
        })
        .collect()
}

/// Replace the contact and stations placeholders and render markdown to an HTML fragment.
pub fn render_markdown(md: &str, contact: Option<&str>) -> String {
    let contact = escape_html(contact.unwrap_or(DEFAULT_CONTACT));
    let md = md
        .replace(CONTACT_PLACEHOLDER, &contact)
        .replace(STATIONS_PLACEHOLDER, &stations_markdown());
    let mut opts = pulldown_cmark::Options::empty();
    opts.insert(pulldown_cmark::Options::ENABLE_TABLES);
    opts.insert(pulldown_cmark::Options::ENABLE_STRIKETHROUGH);
    let parser = pulldown_cmark::Parser::new_ext(&md, opts);
    let mut html = String::with_capacity(md.len() * 2);
    pulldown_cmark::html::push_html(&mut html, parser);
    html
}

const HEAD_HTML: &str = include_str!("site/head.html");
const FOOT_HTML: &str = include_str!("site/foot.html");
const LANDING_HTML: &str = include_str!("site/landing.html");
const MESE_HTML: &str = include_str!("site/mese.html");
const DOC_HTML: &str = include_str!("site/doc.html");
/// The whole site's stylesheet, one cached file for every page (`/site.css`).
const SITE_CSS: &str = concat!(
    include_str!("site/base.css"),
    include_str!("site/landing.css"),
    include_str!("site/doc.css"),
    include_str!("site/eggs.css"),
);
/// The landing page's script: player, live data, dedications, cars (`/site.js`).
const SITE_JS: &str = include_str!("site/site.js");
const EGGS_JS: &str = include_str!("site/eggs.js");
/// 404 body: the doc page frame with a lost guest's note; loads the eggs (it is egg 13).
const NOT_FOUND_HTML: &str =
    "<div class=\"lost\" data-egg404><p class=\"big-404\" aria-hidden=\"true\">404</p>\
<h1>Masa asta nu există.</h1><p>Ospătarul te duce înapoi.</p>\
<a class=\"pill pill-lg back\" href=\"/\">Înapoi la masă</a></div>\
<script src=\"{{EGGS_SRC}}\" defer></script>";
const LOGO_JPG: &[u8] = include_bytes!("../assets/logo.jpg");
const E60_PNG: &[u8] = include_bytes!("../assets/e60.png");
const E39_PNG: &[u8] = include_bytes!("../assets/e39.png");
const GOLF4_PNG: &[u8] = include_bytes!("../assets/golf4.png");
const LEU_JPG: &[u8] = include_bytes!("../assets/leu.jpg");

/// `path?v=<content hash>`: a new build is fetched at once and the file can be cached for good.
fn hashed(path: &str, text: &str) -> String {
    // FNV-1a, 64 bit: stable across builds and platforms, unlike std's hasher.
    let hash = text.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    });
    format!("{path}?v={:010x}", hash >> 24)
}

fn eggs_src() -> String {
    hashed("/eggs.js", EGGS_JS)
}

fn css_href() -> String {
    hashed("/site.css", SITE_CSS)
}

fn js_src() -> String {
    hashed("/site.js", SITE_JS)
}

/// Fill `{{KEY}}` placeholders in one pass (inserted values are never re-scanned).
fn fill(template: &str, vars: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len() + 256);
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        match after.find("}}") {
            Some(end) => {
                let key = &after[..end];
                match vars.iter().find(|(k, _)| *k == key) {
                    Some((_, v)) => out.push_str(v),
                    None => {
                        out.push_str("{{");
                        out.push_str(key);
                        out.push_str("}}");
                    }
                }
                rest = &after[end + 2..];
            }
            None => {
                out.push_str("{{");
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

struct PageSpec<'a> {
    lang: &'a str,
    title: &'a str,
    description: &'a str,
    path: &'a str,
    body: &'a str,
    /// Show the contact line in the footer (legal pages only, never the landing page).
    contact: bool,
}

fn page(site: &Site, spec: &PageSpec<'_>) -> String {
    let invite = escape_html(INVITE_URL);
    let site_url = escape_html(&site.url);
    let contact = if spec.contact {
        format!(
            "<p class=\"contact\">{}</p>
",
            escape_html(&site.contact)
        )
    } else {
        String::new()
    };
    let head = fill(
        HEAD_HTML,
        &[
            ("LANG", spec.lang),
            ("TITLE", &escape_html(spec.title)),
            ("DESCRIPTION", &escape_html(spec.description)),
            ("SITE_URL", &site_url),
            ("PATH", spec.path),
            ("CSS_HREF", &css_href()),
        ],
    );
    let (dedications, where_shown, nav_mese) = if site.dedications {
        (
            MESE_HTML,
            "Apare în statusul botului și aici, la Dedicații de la mese.",
            "<a href=\"#mese-h\">Dedicații</a>\n",
        )
    } else {
        ("", "Apare în statusul botului.", "")
    };
    let audio_src = if site.player { " src=\"/live\"" } else { "" };
    let default = site.default_station.min(station::all().len() - 1);
    let stations = station_buttons(default);
    let default_id = escape_html(&station::all()[default].id);
    let default_name = escape_html(&station::all()[default].name);
    let (eggs, js) = (eggs_src(), js_src());
    let body = fill(
        spec.body,
        &[
            ("INVITE", &invite),
            ("DEDICATIONS", dedications),
            ("WHERE_SHOWN", where_shown),
            ("NAV_MESE", nav_mese),
            ("AUDIO_SRC", audio_src),
            ("STATIONS", &stations),
            ("DEFAULT_STATION", &default_id),
            ("DEFAULT_STATION_NAME", &default_name),
            ("EGGS_SRC", &eggs),
            ("JS_SRC", &js),
        ],
    );
    let foot = fill(
        FOOT_HTML,
        &[("INVITE", &invite), ("CONTACT_LINE", &contact)],
    );
    format!("{head}{body}{foot}")
}

/// Site settings used when rendering pages.
pub struct Site {
    pub url: String,
    /// Contact line (already defaulted when unset).
    pub contact: String,
    /// Show the "Dedicații de la mese" section on the landing page.
    pub dedications: bool,
    /// The web player is on (`/live` exists): the landing page's play button uses it.
    pub player: bool,
    /// The station shown first (index into stations.txt), `DEFAULT_STATION`.
    pub default_station: usize,
}

impl Site {
    pub fn new(site_url: &str, contact: Option<&str>) -> Self {
        Self {
            url: site_url.trim_end_matches('/').to_owned(),
            contact: contact.unwrap_or(DEFAULT_CONTACT).to_owned(),
            dedications: true,
            player: true,
            default_station: 0,
        }
    }

    pub fn dedications(mut self, show: bool) -> Self {
        self.dedications = show;
        self
    }

    pub fn player(mut self, on: bool) -> Self {
        self.player = on;
        self
    }

    pub fn default_station(mut self, i: usize) -> Self {
        self.default_station = i;
        self
    }
}

const DESCRIPTION: &str =
    "Manele non-stop, direct pe Discord. Bagă botul pe server, intră pe voce și scrie /radio.";

impl Pages {
    fn render(site: &Site) -> Self {
        let doc = |title: &str, path: &str, md: &str| {
            let content = render_markdown(md, Some(&site.contact));
            let body = fill(DOC_HTML, &[("CONTENT", &content)]);
            page(
                site,
                &PageSpec {
                    lang: "en",
                    title,
                    description: DESCRIPTION,
                    path,
                    body: &body,
                    contact: true,
                },
            )
        };
        Self {
            index: page(
                site,
                &PageSpec {
                    lang: "ro",
                    title: "DaVinci FM · Manele non-stop pe Discord",
                    description: DESCRIPTION,
                    path: "/",
                    body: LANDING_HTML,
                    contact: false,
                },
            ),
            terms: doc("DaVinci FM · Terms of Service", "/terms", TERMS_MD),
            privacy: doc("DaVinci FM · Privacy Policy", "/privacy", PRIVACY_MD),
            not_found: page(
                site,
                &PageSpec {
                    lang: "ro",
                    title: "DaVinci FM · Masa asta nu există",
                    description: DESCRIPTION,
                    path: "/",
                    body: &fill(DOC_HTML, &[("CONTENT", NOT_FOUND_HTML)]),
                    contact: false,
                },
            ),
        }
    }
}

/// Health status code and JSON body.
pub fn health_body(ready: bool, guilds: usize, playing: usize) -> (u16, String) {
    let body = serde_json::json!({
        "status": if ready { "ok" } else { "starting" },
        "guilds": guilds,
        "playing": playing,
        "version": VERSION,
    });
    (if ready { 200 } else { 503 }, body.to_string())
}

async fn health(State(state): State<AppState>) -> Response {
    let s = &state.stats;
    let (code, body) = health_body(
        s.ready.load(Ordering::Relaxed),
        s.guilds.load(Ordering::Relaxed),
        s.playing.load(Ordering::Relaxed),
    );
    let status = StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (
        status,
        [
            (header::CONTENT_TYPE, "application/json"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        body,
    )
        .into_response()
}

fn html(status: StatusCode, body: &str) -> Response {
    (
        status,
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "public, max-age=300"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        body.to_owned(),
    )
        .into_response()
}

async fn index(State(state): State<AppState>) -> Response {
    html(StatusCode::OK, &state.pages.index)
}

async fn terms(State(state): State<AppState>) -> Response {
    html(StatusCode::OK, &state.pages.terms)
}

async fn privacy(State(state): State<AppState>) -> Response {
    html(StatusCode::OK, &state.pages.privacy)
}

async fn not_found(State(state): State<AppState>) -> Response {
    html(StatusCode::NOT_FOUND, &state.pages.not_found)
}

/// `/api/now`: every station's song, from memory (`Radios::now_body`). Never connects.
async fn api_now(State(state): State<AppState>) -> Response {
    json(state.now_json.get(|| state.radios.now_body()))
}

/// `/api/stats` body. Without a bot in this process (`WEB_ONLY`) the Discord numbers are
/// null and the page hides the line. `web_listeners` (browsers on `/live`) is always a
/// number: 0 with the player off.
pub fn stats_body(live: Option<(usize, usize, usize)>, web_listeners: usize) -> String {
    match live {
        Some((servers, playing, listeners)) => serde_json::json!({
            "servers": servers, "playing": playing, "listeners": listeners,
            "web_listeners": web_listeners,
        }),
        None => serde_json::json!({
            "servers": null, "playing": null, "listeners": null,
            "web_listeners": web_listeners,
        }),
    }
    .to_string()
}

/// `/api/dedications` body: newest first. Only what a [`SiteEntry`] holds can get here:
/// table number, sanitized names and the public line, never ids. `live` marks the one
/// the page may show "La microfon" ([`SiteEntry::on_mic`]: sent in this run, under two
/// minutes ago; never one restored after a restart).
pub fn dedications_body(entries: &[SiteEntry], now: u64) -> String {
    let list: Vec<serde_json::Value> = entries
        .iter()
        .map(|e| {
            serde_json::json!({
                "table": e.table, "from": e.from, "to": e.to, "line": e.line, "at": e.at,
                "live": e.on_mic(now),
            })
        })
        .collect();
    serde_json::Value::Array(list).to_string()
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn json(body: String) -> Response {
    (
        [
            (header::CONTENT_TYPE, "application/json"),
            (header::CACHE_CONTROL, "public, max-age=5"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        body,
    )
        .into_response()
}

async fn api_stats(State(state): State<AppState>) -> Response {
    json(state.stats_json.get(|| {
        stats_body(
            state.live.as_ref().map(|live| {
                (
                    state.stats.guilds.load(Ordering::Relaxed),
                    state.stats.playing.load(Ordering::Relaxed),
                    live.listeners(),
                )
            }),
            state.radios.web_listeners(),
        )
    }))
}

/// `/live` over `WEB_LISTENERS_MAX`: plain text, in the house's voice.
pub const LIVE_FULL: &str =
    "Sala e plină, toate mesele sunt ocupate. Mai încearcă peste câteva minute, ospătarul îți păstrează locul.\n";

/// Headers of the `/live` stream (GET and HEAD). No Content-Length: it never ends, so
/// HTTP/1.1 sends it chunked. Range requests get the same 200 and the stream from live
/// (README: "Web player").
fn live_headers() -> [(HeaderName, &'static str); 4] {
    [
        (header::CONTENT_TYPE, "audio/mpeg"),
        (header::CACHE_CONTROL, "no-store"),
        (HeaderName::from_static("x-accel-buffering"), "no"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    ]
}

fn live_full() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
            (header::RETRY_AFTER, "60"),
        ],
        LIVE_FULL,
    )
        .into_response()
}

/// A station as one endless MP3 response, while there is a seat (`WEB_LISTENERS_MAX`
/// over all stations).
async fn listen(state: AppState, station: usize) -> Response {
    let Some(player) = state.player.clone() else {
        return not_found(State(state)).await;
    };
    if !player.sit() {
        return live_full();
    }
    // The global seat is the limit; the hub only counts.
    match state.radios.get(station).hub.listen(usize::MAX) {
        Some(listener) => {
            let body = Body::from_stream(Seated { listener, player });
            (live_headers(), body).into_response()
        }
        None => {
            player.leave();
            live_full()
        }
    }
}

/// `GET /live`: the default station (the address older pages and players know).
async fn live_stream(State(state): State<AppState>) -> Response {
    let station = state.radios.default_index();
    listen(state, station).await
}

/// `GET /live/<id>`: that station; an unknown id is the 404 page.
async fn live_station(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    match state.radios.find(&id) {
        Some(station) => listen(state, station).await,
        None => not_found(State(state)).await,
    }
}

/// A body that ends at once without saying its length, so a HEAD answer carries the
/// same framing headers as the GET one.
struct NoBody;

impl futures_core::Stream for NoBody {
    type Item = Result<Bytes, Infallible>;

    fn poll_next(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Poll::Ready(None)
    }
}

/// `HEAD /live`: what a GET would answer, without becoming a listener (it neither
/// counts nor opens the upstream).
async fn live_head(State(state): State<AppState>) -> Response {
    let Some(player) = state.player.as_ref() else {
        return not_found(State(state)).await;
    };
    if player.seats.load(Ordering::Acquire) >= player.max {
        return live_full();
    }
    (live_headers(), Body::from_stream(NoBody)).into_response()
}

/// `HEAD /live/<id>`: as `HEAD /live`, for that station (404 for an unknown id).
async fn live_station_head(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    if state.radios.find(&id).is_none() {
        return not_found(State(state)).await;
    }
    live_head(State(state)).await
}

async fn api_dedications(State(state): State<AppState>) -> Response {
    json(state.dedications_json.get(|| {
        let entries = state.live.as_ref().and_then(|live| live.dedications());
        dedications_body(&entries.unwrap_or_default(), unix_now())
    }))
}

async fn logo() -> Response {
    (
        [
            (header::CONTENT_TYPE, "image/jpeg"),
            (header::CACHE_CONTROL, "public, max-age=31536000, immutable"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        LOGO_JPG,
    )
        .into_response()
}

/// Static pictures of the landing page (cars, the leu note), cached for good.
fn picture(kind: &'static str, bytes: &'static [u8]) -> Response {
    (
        [
            (header::CONTENT_TYPE, kind),
            (header::CACHE_CONTROL, "public, max-age=31536000, immutable"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        bytes,
    )
        .into_response()
}

async fn e60() -> Response {
    picture("image/png", E60_PNG)
}

async fn e39() -> Response {
    picture("image/png", E39_PNG)
}

async fn golf4() -> Response {
    picture("image/png", GOLF4_PNG)
}

async fn leu() -> Response {
    picture("image/jpeg", LEU_JPG)
}

/// The easter eggs' script; the pages ask for it by content hash ([`eggs_src`]).
async fn eggs() -> Response {
    picture("text/javascript; charset=utf-8", EGGS_JS.as_bytes())
}

/// The site's stylesheet, asked for by content hash ([`css_href`]).
async fn site_css() -> Response {
    picture("text/css; charset=utf-8", SITE_CSS.as_bytes())
}

/// The landing page's script, asked for by content hash ([`js_src`]).
async fn site_js() -> Response {
    picture("text/javascript; charset=utf-8", SITE_JS.as_bytes())
}

/// `player`: `WEB_LISTENERS_MAX` with the web player on, `None` with `WEB_PLAYER=0`.
pub fn router(
    stats: Arc<Stats>,
    radios: Arc<Radios>,
    site: &Site,
    live: Option<Arc<dyn Live>>,
    player: Option<usize>,
) -> Router {
    let state = AppState {
        stats,
        radios,
        pages: Arc::new(Pages::render(site)),
        live,
        player: player.map(|max| {
            Arc::new(WebPlayer {
                max,
                seats: AtomicUsize::new(0),
            })
        }),
        now_json: Arc::default(),
        stats_json: Arc::default(),
        dedications_json: Arc::default(),
    };
    // `WEB_PLAYER=0`: no route, so `/live` is the 404 page like any unknown path.
    let router = if player.is_some() {
        Router::new()
            .route("/live", get(live_stream).head(live_head))
            .route("/live/{id}", get(live_station).head(live_station_head))
    } else {
        Router::new()
    };
    router
        .route("/", get(index))
        .route("/terms", get(terms))
        .route("/privacy", get(privacy))
        .route("/health", get(health))
        .route("/logo.jpg", get(logo))
        .route("/e60.png", get(e60))
        .route("/e39.png", get(e39))
        .route("/golf4.png", get(golf4))
        .route("/leu.jpg", get(leu))
        .route("/eggs.js", get(eggs))
        .route("/site.css", get(site_css))
        .route("/site.js", get(site_js))
        .route("/api/now", get(api_now))
        .route("/api/stats", get(api_stats))
        .route("/api/dedications", get(api_dedications))
        .fallback(not_found)
        .with_state(state)
}

/// Bind and serve forever. Errors are logged; the bot keeps running without the site.
pub async fn serve(
    config: &Config,
    stats: Arc<Stats>,
    radios: Arc<Radios>,
    live: Option<Arc<dyn Live>>,
) {
    // The dedications section needs a bot in this process and both switches on.
    let show = live.is_some() && config.dedications.enabled && config.dedications.site;
    let site = Site::new(&config.site_url, config.contact.as_deref())
        .dedications(show)
        .player(config.web_player)
        .default_station(radios.default_index());
    let player = config.web_player.then_some(config.web_listeners_max);
    let app = router(stats, radios, &site, live, player);
    let listener = match tokio::net::TcpListener::bind(&config.http_bind).await {
        Ok(l) => l,
        Err(e) => {
            tracing::error!(bind = %config.http_bind, error = %e, "HTTP server failed to bind");
            return;
        }
    };
    tracing::info!(bind = %config.http_bind, "HTTP server listening");
    if let Err(e) = axum::serve(listener, app).await {
        tracing::error!(error = %e, "HTTP server stopped");
    }
}

/// Address to probe for a given bind address (wildcards become loopback).
pub fn probe_addr(bind: &str) -> String {
    match bind.rsplit_once(':') {
        Some(("0.0.0.0", port)) | Some(("", port)) => format!("127.0.0.1:{port}"),
        Some(("[::]", port)) => format!("[::1]:{port}"),
        _ => bind.to_owned(),
    }
}

/// Extract the status code from an HTTP status line.
pub fn parse_status(response: &str) -> Option<u16> {
    let line = response.lines().next()?;
    let mut parts = line.split_whitespace();
    if !parts.next()?.starts_with("HTTP/") {
        return None;
    }
    parts.next()?.parse().ok()
}

/// `--healthcheck`: GET /health on the local server; true when it answered 200.
pub fn healthcheck(bind: &str) -> bool {
    let addr = probe_addr(bind);
    let run = || -> std::io::Result<Option<u16>> {
        let sock = addr
            .to_socket_addrs()?
            .next()
            .ok_or_else(|| std::io::Error::other("no address"))?;
        let mut stream = TcpStream::connect_timeout(&sock, Duration::from_secs(3))?;
        stream.set_read_timeout(Some(Duration::from_secs(3)))?;
        stream.set_write_timeout(Some(Duration::from_secs(3)))?;
        stream
            .write_all(b"GET /health HTTP/1.0\r\nHost: localhost\r\nConnection: close\r\n\r\n")?;
        let mut buf = Vec::with_capacity(512);
        stream.take(4096).read_to_end(&mut buf)?;
        Ok(parse_status(&String::from_utf8_lossy(&buf)))
    };
    matches!(run(), Ok(Some(200)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dedication::{self, Board, Dedication, Switches};
    use crate::i18n;

    const BASE_CSS: &str = include_str!("site/base.css");
    const LANDING_CSS: &str = include_str!("site/landing.css");
    const DOC_CSS: &str = include_str!("site/doc.css");
    const EGGS_CSS: &str = include_str!("site/eggs.css");

    /// Every station of stations.txt on the test source; the counter sums the upstream
    /// connections opened over all of them.
    fn test_radios() -> (Arc<Radios>, Arc<AtomicUsize>) {
        let opened = Arc::new(AtomicUsize::new(0));
        let o = opened.clone();
        let (radios, _events) = Radios::new(station::all(), 0, crate::hub::IDLE_GRACE, move |s| {
            Arc::new(TestStation {
                opened: o.clone(),
                title: format!("Artist {} - Song", s.id),
            }) as Arc<dyn crate::hub::Source>
        });
        (Arc::new(radios), opened)
    }

    fn idle_radios() -> Arc<Radios> {
        test_radios().0
    }

    #[test]
    fn markdown_renders_and_substitutes_contact() {
        let html = render_markdown(
            "# Title\n\n## Contact\nCONTACT_PLACEHOLDER\n",
            Some("me@example.com"),
        );
        assert!(html.contains("<h1>Title</h1>"));
        assert!(html.contains("<h2>Contact</h2>"));
        assert!(html.contains("me@example.com"));
        assert!(!html.contains(CONTACT_PLACEHOLDER));
    }

    #[test]
    fn markdown_default_contact_and_escaping() {
        let html = render_markdown("CONTACT_PLACEHOLDER", None);
        assert!(
            html.contains("Contact: see the bot&#39;s Discord profile")
                || html.contains("Contact: see the bot's Discord profile")
        );
        let html = render_markdown("CONTACT_PLACEHOLDER", Some("<script>x</script>"));
        assert!(!html.contains("<script>"));
    }

    #[test]
    fn fill_is_single_pass() {
        let out = fill("a {{X}} b {{Y}} {{NOPE}} {{", &[("X", "{{Y}}"), ("Y", "2")]);
        assert_eq!(out, "a {{Y}} b 2 {{NOPE}} {{");
    }

    #[test]
    fn real_docs_render() {
        let pages = Pages::render(&Site::new("https://x.example/", Some("ops@example.com")));
        for p in [&pages.terms, &pages.privacy, &pages.index] {
            assert!(p.starts_with("<!DOCTYPE html>"));
            assert!(p.contains("<h1>") || p.contains("<h1 "));
            assert!(!p.contains(CONTACT_PLACEHOLDER));
            assert!(!p.contains("{{"), "unfilled placeholder");
            assert!(
                p.contains("<meta property=\"og:image\" content=\"https://x.example/logo.jpg\">")
            );
            assert!(p.contains("rel=\"icon\" type=\"image/jpeg\" href=\"/logo.jpg\""));
            assert!(p.contains("href=\"/terms\"") && p.contains("href=\"/privacy\""));
            assert!(p.contains("Făcut cu valoare în România"));
            // One cached stylesheet, asked for by content hash; no inline styles.
            let css = format!("<link rel=\"stylesheet\" href=\"{}\">", css_href());
            assert!(p.contains(&css) && !p.contains("<style>"));
        }
        assert_eq!(
            SITE_CSS,
            format!("{BASE_CSS}{LANDING_CSS}{DOC_CSS}{EGGS_CSS}")
        );
        // The contact is shown on the legal pages only.
        for p in [&pages.terms, &pages.privacy] {
            assert!(p.contains("ops@example.com"));
        }
        for p in [&pages.index, &pages.not_found] {
            assert!(
                !p.contains("ops@example.com"),
                "contact outside legal pages"
            );
        }
        // Stations are named, from stations.txt, in the terms (the list of relayed
        // streams) and the landing page's picker; nowhere else.
        for s in station::all() {
            let name = escape_html(&s.name);
            assert!(pages.terms.contains(&format!("<li>{name}</li>")), "{name}");
            assert!(pages.index.contains(&format!(">{name}</button>")), "{name}");
        }
        for p in [&pages.privacy, &pages.not_found] {
            assert_eq!(station::named_in(p), None, "station named publicly");
        }
        assert!(!pages.terms.contains(STATIONS_PLACEHOLDER));
        // No emoji anywhere on the site (pictographs live above U+2600).
        for p in [&pages.terms, &pages.privacy, &pages.index, &pages.not_found] {
            assert!(
                !p.chars().any(|c| ('\u{1F000}'..='\u{1FAFF}').contains(&c)),
                "emoji found"
            );
        }
        assert!(pages.terms.contains("Terms of Service"));
        assert!(pages.privacy.contains("Privacy Policy"));
        assert!(pages.index.contains(&escape_html(INVITE_URL)));
        assert!(pages.index.contains("Adaugă pe server"));
        assert!(SITE_CSS.contains("prefers-reduced-motion"));
        assert!(SITE_JS.contains("prefers-reduced-motion"));
        for cmd in [
            "/radio",
            "/stop",
            "/acum",
            "/ajutor",
            "/volum",
            "/dedicatie",
            "/efect",
        ] {
            assert!(
                pages.index.contains(&format!("<code>{cmd}</code>")),
                "{cmd}"
            );
        }
        // The effects' cooldowns are in the rules; their on/off switch is not on the page.
        assert!(pages.index.contains("30 de secunde de pauză pe server"));
        assert!(!pages.index.contains("stare:"));
    }

    #[test]
    fn default_contact_on_pages() {
        let pages = Pages::render(&Site::new("https://x.example", None));
        assert!(pages
            .privacy
            .contains("Contact: see the bot&#39;s Discord profile"));
        assert!(pages
            .terms
            .contains("Contact: see the bot&#39;s Discord profile"));
        assert!(!pages.index.contains("Contact:"));
        assert!(!pages.not_found.contains("Contact:"));
    }

    #[test]
    fn logo_is_jpeg() {
        assert_eq!(&LOGO_JPG[..3], &[0xFF, 0xD8, 0xFF]);
        assert!(LOGO_JPG.len() < 200 * 1024);
    }

    #[test]
    fn health_json_shape() {
        let (code, body) = health_body(true, 12, 3);
        assert_eq!(code, 200);
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["status"], "ok");
        assert_eq!(v["guilds"], 12);
        assert_eq!(v["playing"], 3);
        assert_eq!(v["version"], VERSION);
        assert_eq!(v.as_object().map(|o| o.len()), Some(4));

        let (code, body) = health_body(false, 0, 0);
        assert_eq!(code, 503);
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_ne!(v["status"], "ok");
    }

    #[test]
    fn probe_and_status_parsing() {
        assert_eq!(probe_addr("0.0.0.0:8080"), "127.0.0.1:8080");
        assert_eq!(probe_addr("[::]:9000"), "[::1]:9000");
        assert_eq!(probe_addr("127.0.0.1:3015"), "127.0.0.1:3015");
        assert_eq!(parse_status("HTTP/1.1 200 OK\r\n\r\n{}"), Some(200));
        assert_eq!(
            parse_status("HTTP/1.0 503 Service Unavailable\r\n"),
            Some(503)
        );
        assert_eq!(parse_status("garbage"), None);
        assert_eq!(parse_status(""), None);
    }

    #[tokio::test]
    async fn healthcheck_against_live_server() {
        let stats = Arc::new(Stats::default());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let app = router(
            stats.clone(),
            idle_radios(),
            &Site::new("http://localhost", None),
            None,
            None,
        );
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let a = addr.clone();
        let before = tokio::task::spawn_blocking(move || healthcheck(&a))
            .await
            .unwrap();
        assert!(!before, "503 before ready");
        stats.ready.store(true, Ordering::Relaxed);
        let after = tokio::task::spawn_blocking(move || healthcheck(&addr))
            .await
            .unwrap();
        assert!(after, "200 once ready");
    }

    struct FakeLive {
        listeners: usize,
        board: Board,
    }

    impl FakeLive {
        fn new(switches: Switches) -> Self {
            Self {
                listeners: 17,
                board: Board::new(switches),
            }
        }

        fn accept(&self, guild: u64, from: &str, to: &str, text: Option<&str>, unix: u64) {
            let message = match text {
                Some(t) => dedication::Message::classify(t).unwrap(),
                None => dedication::Message::Preset(&i18n::PRESETS[0]),
            };
            let d = Dedication::new(from, to, message);
            // Unique user per call: the rate limit is not what these tests are about.
            self.board
                .accept(guild, unix, &d.public, std::time::Instant::now(), unix);
        }

        fn demo() -> Self {
            let live = Self::new(Switches::default());
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            for (i, (from, to)) in [
                ("Costel", "Florinel"),
                ("Bombardieru", "Ionuț"),
                ("Mario", "Sorinel"),
            ]
            .iter()
            .enumerate()
            {
                live.accept(i as u64 + 1, from, to, None, now - 600 + i as u64 * 290);
            }
            live
        }
    }

    impl Live for FakeLive {
        fn listeners(&self) -> usize {
            self.listeners
        }
        fn dedications(&self) -> Option<Vec<SiteEntry>> {
            self.board.site()
        }
    }

    #[test]
    fn stats_json_shape() {
        let v: serde_json::Value = serde_json::from_str(&stats_body(Some((3, 2, 17)), 5)).unwrap();
        assert_eq!(
            (&v["servers"], &v["playing"], &v["listeners"]),
            (&3.into(), &2.into(), &17.into())
        );
        assert_eq!(v["web_listeners"], 5);
        assert_eq!(v.as_object().map(|o| o.len()), Some(4));
        // WEB_ONLY: no bot in this process, the page hides the line. The web player
        // still runs there, so its count is still a number.
        let v: serde_json::Value = serde_json::from_str(&stats_body(None, 0)).unwrap();
        assert!(v["servers"].is_null() && v["playing"].is_null() && v["listeners"].is_null());
        assert_eq!(v["web_listeners"], 0);
        assert_eq!(v.as_object().map(|o| o.len()), Some(4));
    }

    #[test]
    fn dedications_json_is_newest_first_with_safe_fields_only() {
        let live = FakeLive::new(Switches::default());
        live.accept(111, "Mario", "Sorinel", Some("textul meu liber"), 1_000);
        live.accept(
            222,
            "<script>alert(1)</script>",
            "@everyone \"x\"",
            None,
            2_000,
        );
        let body = dedications_body(&live.dedications().unwrap(), 2_030);
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        let list = v.as_array().unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0]["at"], 2_000, "newest first");
        assert_eq!(list[0]["live"], true, "sent 30 s ago: at the microphone");
        assert_eq!(list[1]["live"], false);
        assert_eq!(list[1]["from"], "Mario");
        assert_eq!(list[1]["to"], "Sorinel");
        assert_eq!(
            list[1]["line"], "textul meu liber",
            "approved own text is public"
        );
        assert_eq!(list[0]["line"], i18n::PRESETS[0].text());
        assert_eq!(list[1]["table"], dedication::table_number(111));
        for entry in list {
            let fields: Vec<&str> = entry
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect();
            assert_eq!(fields, ["at", "from", "line", "live", "table", "to"]);
            let table = entry["table"].as_u64().unwrap();
            assert!((1..=40).contains(&table));
        }
        // Markup, mentions and ids never get out.
        for bad in ["<", ">", "@", "\\\"", "111", "222"] {
            assert!(!body.contains(bad), "{bad} in {body}");
        }
    }

    #[test]
    fn dedications_can_be_switched_off() {
        for switches in [
            Switches {
                site: false,
                ..Switches::default()
            },
            Switches {
                enabled: false,
                ..Switches::default()
            },
        ] {
            let live = FakeLive::new(switches);
            live.accept(1, "Mario", "Sorinel", None, 1_000);
            assert_eq!(
                dedications_body(&live.dedications().unwrap_or_default(), 1_000),
                "[]"
            );
        }
        let shown = Pages::render(&Site::new("https://x.example", None));
        assert!(
            shown.index.contains("id=\"mese\"") && shown.index.contains("Dedicații de la mese")
        );
        assert!(shown.index.contains("Nicio dedicație încă."));
        assert!(shown.index.contains("Lăutarul își acordă vioara."));
        assert!(shown.index.contains("href=\"#mese-h\""));
        assert!(shown.index.contains("aici, la Dedicații de la mese."));
        let hidden = Pages::render(&Site::new("https://x.example", None).dedications(false));
        assert!(!hidden.index.contains("id=\"mese\"") && !hidden.index.contains("de la mese"));
        assert!(!hidden.index.contains("#mese-h") && !hidden.index.contains("id=\"mic\""));
        assert!(hidden.index.contains("Apare în statusul botului. Trece"));
        assert!(!hidden.index.contains("{{"));
    }

    #[test]
    fn page_script_inserts_text_never_markup() {
        let pages = Pages::render(&Site::new("https://x.example", None));
        // No inline script on any page: the landing page loads /site.js by content hash.
        for p in [&pages.index, &pages.terms, &pages.privacy, &pages.not_found] {
            assert!(!p.contains("<script>"));
        }
        let src = format!("<script src=\"{}\" defer></script>", js_src());
        assert!(pages.index.contains(&src));
        assert!(!pages.terms.contains("site.js") && !pages.not_found.contains("site.js"));
        for bad in [
            "innerHTML",
            "outerHTML",
            "insertAdjacentHTML",
            "document.write",
            "eval(",
        ] {
            assert!(!SITE_JS.contains(bad), "{bad} in site.js");
        }
        assert!(SITE_JS.contains("textContent") && SITE_JS.contains("createTextNode"));
        for api in ["\"/api/now\"", "\"/api/stats\"", "\"/api/dedications\""] {
            assert!(SITE_JS.contains(api), "{api}: same-origin");
        }
        // One timer for all polls; the other one is the microphone's countdown.
        assert_eq!(SITE_JS.matches("setInterval(poll,20000)").count(), 1);
        assert_eq!(SITE_JS.matches("setInterval(").count(), 2);
        // The player keeps the cars' hooks the easter eggs use.
        assert!(SITE_JS.contains("window.dfmCar") && SITE_JS.contains("\"dfm:tip\""));
        // Burnout passes: capped smoke, never two in a row, a switch to force one; the
        // puffs never take the click meant for the car.
        assert!(SITE_JS.contains("MAX_PUFFS=40") && SITE_JS.contains("HAZARD=[0,0,0,"));
        assert!(SITE_JS.contains("car=burnout") && SITE_JS.contains("wheel:["));
        assert!(LANDING_CSS.contains(".puff{position:absolute;pointer-events:none"));
        // The station picker: chosen station remembered, stream per station, one poll.
        assert!(SITE_JS.contains("\"dfm-station\"") && SITE_JS.contains("STREAM+\"/\""));
    }

    #[test]
    fn the_play_button_uses_live_only_with_the_player_on() {
        let on = Pages::render(&Site::new("https://x.example", None)).index;
        assert!(on.contains("<audio id=\"audio\" preload=\"none\" src=\"/live\"></audio>"));
        let off = Pages::render(&Site::new("https://x.example", None).player(false)).index;
        assert!(off.contains("<audio id=\"audio\" preload=\"none\"></audio>"));
        assert!(!off.contains("/live") && !off.contains("{{"));
        // The picker: heading, one button per station, the default pressed; hidden
        // without a stream.
        assert!(on.contains("Ce cumetrie vrei?"));
        assert!(on.contains("<ul class=\"cum\" id=\"cumetrii\" data-default=\"tequila\""));
        assert_eq!(
            on.matches("class=\"cum-b js-cum\"").count(),
            station::all().len()
        );
        assert_eq!(on.matches("aria-pressed=\"true\">").count(), 1);
        assert!(on.contains("data-id=\"tequila\" aria-pressed=\"true\">"));
        let other = Pages::render(&Site::new("https://x.example", None).default_station(1)).index;
        assert!(other.contains("data-id=\"nebunya\" aria-pressed=\"true\">"));
        assert!(other.contains("data-default=\"nebunya\""));
        assert!(SITE_CSS.contains(".no-radio .cumetrii{display:none}"));
        // Without a stream the page hides the player controls (site.js sets no-radio).
        assert!(SITE_JS.contains("no-radio") && SITE_CSS.contains(".no-radio .play"));
    }

    #[tokio::test]
    async fn live_endpoints_answer_with_and_without_a_bot() {
        async fn start(live: Option<Arc<dyn Live>>, stats: Arc<Stats>) -> String {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap().to_string();
            let app = router(
                stats,
                idle_radios(),
                &Site::new("http://localhost", None),
                live,
                None,
            );
            tokio::spawn(async move {
                let _ = axum::serve(listener, app).await;
            });
            addr
        }
        async fn get(addr: &str, path: &str) -> serde_json::Value {
            let text = reqwest::get(format!("http://{addr}{path}"))
                .await
                .unwrap()
                .text()
                .await
                .unwrap();
            serde_json::from_str(&text).unwrap()
        }
        let stats = Arc::new(Stats::default());
        stats.guilds.store(4, Ordering::Relaxed);
        stats.playing.store(2, Ordering::Relaxed);
        let with_bot = start(Some(Arc::new(FakeLive::demo())), stats.clone()).await;
        let v = get(&with_bot, "/api/stats").await;
        assert_eq!(
            v,
            serde_json::json!({"servers": 4, "playing": 2, "listeners": 17, "web_listeners": 0})
        );
        let v = get(&with_bot, "/api/dedications").await;
        assert_eq!(v.as_array().map(Vec::len), Some(3));
        assert_eq!(v[0]["from"], "Mario");
        assert_eq!(
            (&v[0]["live"], &v[1]["live"]),
            (&true.into(), &false.into())
        );

        let web_only = start(None, stats).await;
        let v = get(&web_only, "/api/stats").await;
        assert!(v["playing"].is_null());
        assert_eq!(
            get(&web_only, "/api/dedications").await,
            serde_json::json!([])
        );
    }

    /// Every file the site is built from, by name.
    const SITE_FILES: &[(&str, &str)] = &[
        ("head.html", HEAD_HTML),
        ("foot.html", FOOT_HTML),
        ("landing.html", LANDING_HTML),
        ("mese.html", MESE_HTML),
        ("doc.html", DOC_HTML),
        ("site.js", SITE_JS),
        ("base.css", BASE_CSS),
        ("landing.css", LANDING_CSS),
        ("doc.css", DOC_CSS),
        ("eggs.js", EGGS_JS),
        ("eggs.css", EGGS_CSS),
        ("404", NOT_FOUND_HTML),
    ];

    #[test]
    fn site_files_have_no_emoji_and_no_station() {
        for (name, text) in SITE_FILES {
            let bad = text.chars().find(|c| {
                ('\u{1F000}'..='\u{1FAFF}').contains(c)
                    || ('\u{2600}'..='\u{27BF}').contains(c)
                    || ('\u{2B00}'..='\u{2BFF}').contains(c)
                    || *c == '\u{FE0F}'
            });
            assert_eq!(bad, None, "emoji in {name}");
            // Names come from stations.txt only, filled in when the page is rendered.
            assert_eq!(station::named_in(text), None, "station in {name}");
        }
    }

    #[test]
    fn menu_lists_the_seven_public_commands_and_no_switches() {
        let index = Pages::render(&Site::new("https://x.example", None)).index;
        let start = index.find("id=\"menu-h\"").expect("menu heading");
        let menu = &index[start..start + index[start..].find("</ol>").unwrap()];
        let cmds: Vec<&str> = menu
            .split("<code>")
            .skip(1)
            .map(|s| &s[..s.find("</code>").unwrap()])
            .collect();
        assert_eq!(
            cmds,
            [
                "/radio",
                "/stop",
                "/acum",
                "/volum",
                "/dedicatie",
                "/efect",
                "/ajutor"
            ]
        );
        assert!(!index.contains("stare"), "admin switches on the site");
        // The secret menu says it is not real, and borrows no real command.
        assert!(EGGS_JS.contains("nu sunt comenzi adevărate"));
        for cmd in cmds {
            assert!(!EGGS_JS.contains(&format!("\"{cmd}\"")), "{cmd} in eggs");
        }
    }

    #[test]
    fn eggs_are_numbered_and_counted_right() {
        let total: usize = EGGS_JS
            .split("TOTAL=")
            .nth(1)
            .and_then(|s| s.split(',').next())
            .and_then(|s| s.parse().ok())
            .expect("TOTAL");
        assert_eq!(total, 15);
        for n in 1..=total {
            assert_eq!(
                EGGS_JS.matches(&format!("found({n})")).count(),
                1,
                "egg {n} found once"
            );
        }
        assert!(!EGGS_JS.contains(&format!("found({})", total + 1)));
        // Text only, never markup; nothing reaches the clipboard or blocks a copy.
        for bad in [
            "innerHTML",
            "outerHTML",
            "insertAdjacentHTML",
            "document.write",
            "clipboardData",
            "preventDefault",
            "eval(",
        ] {
            assert!(!EGGS_JS.contains(bad), "{bad} in eggs.js");
        }
        assert!(EGGS_JS.contains("prefers-reduced-motion"));
        assert!(EGGS_CSS.contains("prefers-reduced-motion"));
        // The page loads the script by its content hash.
        let pages = Pages::render(&Site::new("https://x.example", None));
        let src = format!("<script src=\"{}\" defer></script>", eggs_src());
        assert!(pages.index.contains(&src) && pages.not_found.contains(&src));
        assert!(!pages.terms.contains("eggs.js") && !pages.privacy.contains("eggs.js"));
        assert_eq!(eggs_src().len(), "/eggs.js?v=".len() + 10);
    }

    #[tokio::test]
    async fn unknown_paths_get_the_404_page_and_routes_still_answer() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let app = router(
            Arc::new(Stats::default()),
            idle_radios(),
            &Site::new("http://localhost", None),
            None,
            None,
        );
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let get = |path: &str| reqwest::get(format!("http://{addr}{path}"));
        for path in ["/nu-exista", "/masa/99", "/logo.png", "/eggs"] {
            let r = get(path).await.unwrap();
            assert_eq!(r.status(), 404, "{path}");
            let body = r.text().await.unwrap();
            assert!(body.contains("<h1>Masa asta nu există.</h1>"), "{path}");
            assert!(body.contains("Ospătarul te duce înapoi."));
            assert!(body.contains("href=\"/\"") && body.contains("data-egg404"));
            assert!(body.contains("Făcut cu valoare în România"));
        }
        for path in [
            "/",
            "/terms",
            "/privacy",
            "/logo.jpg",
            "/e60.png",
            "/e39.png",
        ] {
            assert_eq!(get(path).await.unwrap().status(), 200, "{path}");
        }
        for path in ["/golf4.png", "/leu.jpg", "/api/stats", "/api/dedications"] {
            assert_eq!(get(path).await.unwrap().status(), 200, "{path}");
        }
        assert_eq!(get("/health").await.unwrap().status(), 503, "not ready yet");
        let r = get(&eggs_src()).await.unwrap();
        assert_eq!(r.status(), 200);
        let head = r.headers();
        assert_eq!(head[header::CONTENT_TYPE], "text/javascript; charset=utf-8");
        assert!(head[header::CACHE_CONTROL]
            .to_str()
            .unwrap()
            .contains("immutable"));
        assert_eq!(r.text().await.unwrap(), EGGS_JS);
        for (src, kind, body) in [
            (css_href(), "text/css; charset=utf-8", SITE_CSS),
            (js_src(), "text/javascript; charset=utf-8", SITE_JS),
        ] {
            let r = get(&src).await.unwrap();
            assert_eq!(r.status(), 200, "{src}");
            assert_eq!(r.headers()[header::CONTENT_TYPE], kind);
            assert!(r.headers()[header::CACHE_CONTROL]
                .to_str()
                .unwrap()
                .contains("immutable"));
            assert_eq!(r.text().await.unwrap(), body);
        }
        assert_eq!(css_href().len(), "/site.css?v=".len() + 10);
    }

    /// A station for the web player tests: the test MP3 frame, in real time, through
    /// the hub's tap (as the real upstream does), and a song title as its metadata.
    struct TestStation {
        opened: Arc<AtomicUsize>,
        title: String,
    }

    #[serenity::async_trait]
    impl crate::hub::Source for TestStation {
        async fn run(&self, _mirror: usize, mut sink: crate::hub::Sink) -> Result<(), String> {
            self.opened.fetch_add(1, Ordering::SeqCst);
            let mut tap = sink.take_tap();
            tap.set_title(Some(self.title.clone()));
            for n in 0u32.. {
                let frame = crate::mp3::test_frame(n % 3 == 0, n as u8);
                if tap.push(&frame).is_none() {
                    return Ok(());
                }
                tokio::time::sleep(Duration::from_millis(26)).await;
            }
            Ok(())
        }
    }

    /// Serves the site; `player`: `WEB_LISTENERS_MAX`, or `None` for `WEB_PLAYER=0`.
    async fn serve_test(radios: Arc<Radios>, player: Option<usize>) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let app = router(
            Arc::new(Stats::default()),
            radios,
            &Site::new("http://localhost", None),
            None,
            player,
        );
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        addr
    }

    /// Waits up to 5 s for `f` to hold.
    async fn eventually(mut f: impl FnMut() -> bool) -> bool {
        for _ in 0..100 {
            if f() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        f()
    }

    /// Reads from a `/live` response until `n` bytes came in.
    async fn read_live(r: &mut reqwest::Response, n: usize) -> Vec<u8> {
        let mut got = Vec::new();
        while got.len() < n {
            let chunk = tokio::time::timeout(Duration::from_secs(5), r.chunk())
                .await
                .expect("audio in time")
                .unwrap()
                .expect("stream still open");
            got.extend_from_slice(&chunk);
        }
        got
    }

    fn assert_live_headers(r: &reqwest::Response) {
        let h = r.headers();
        assert_eq!(h[header::CONTENT_TYPE], "audio/mpeg");
        assert_eq!(h[header::CACHE_CONTROL], "no-store");
        assert_eq!(h["x-accel-buffering"], "no");
        assert!(h.get(header::CONTENT_LENGTH).is_none(), "{h:?}");
        assert!(h.get(header::ACCESS_CONTROL_ALLOW_ORIGIN).is_none());
    }

    #[tokio::test]
    async fn live_streams_whole_mp3_frames_with_stream_headers() {
        let (radios, _) = test_radios();
        let hub = radios.get(radios.default_index()).hub.clone();
        let addr = serve_test(radios, Some(10)).await;
        let client = reqwest::Client::new();
        let mut r = client
            .get(format!("http://{addr}/live"))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        assert_live_headers(&r);
        assert_eq!(r.headers()[header::TRANSFER_ENCODING], "chunked");
        let got = read_live(&mut r, 20 * 418).await;
        // Starts on a frame header and is made of whole frames, in order.
        let mut pos = 0;
        let mut tags = Vec::new();
        while pos + 4 <= got.len() {
            let h = crate::mp3::Header::parse(&got[pos..]).expect("frame boundary");
            tags.push(got[pos + 4]);
            pos += h.len;
        }
        assert!(
            tags.windows(2).all(|w| w[1] == w[0].wrapping_add(1)),
            "{tags:?}"
        );
        assert_eq!(hub.web_listeners(), 1);

        // Safari's probe asks for two bytes: it gets the stream, 200, from live.
        let mut ranged = client
            .get(format!("http://{addr}/live"))
            .header(header::RANGE, "bytes=0-1")
            .send()
            .await
            .unwrap();
        assert_eq!(ranged.status(), 200);
        assert_live_headers(&ranged);
        assert!(ranged.headers().get(header::CONTENT_RANGE).is_none());
        let got = read_live(&mut ranged, 1000).await;
        assert!(crate::mp3::Header::parse(&got).is_some());
        assert_eq!(hub.web_listeners(), 2);

        // A browser closing the tab leaves (noticed at the next write).
        drop(r);
        drop(ranged);
        for _ in 0..100 {
            if hub.web_listeners() == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(hub.web_listeners(), 0);
    }

    #[tokio::test]
    async fn live_answers_503_over_the_cap_and_head_never_listens() {
        let (radios, opened) = test_radios();
        let hub = radios.get(radios.default_index()).hub.clone();
        let addr = serve_test(radios, Some(2)).await;
        let client = reqwest::Client::new();
        let url = format!("http://{addr}/live");

        // HEAD: the GET's headers, no body, no listener, no upstream.
        let r = client.head(&url).send().await.unwrap();
        assert_eq!(r.status(), 200);
        assert_live_headers(&r);
        assert!(r.bytes().await.unwrap().is_empty());
        assert_eq!(hub.web_listeners(), 0);
        assert!(!hub.running(), "HEAD opened the upstream");
        assert_eq!(opened.load(Ordering::SeqCst), 0);

        let mut a = client.get(&url).send().await.unwrap();
        let mut b = client.get(&url).send().await.unwrap();
        read_live(&mut a, 400).await;
        read_live(&mut b, 400).await;
        let v: serde_json::Value = client
            .get(format!("http://{addr}/api/stats"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .map(|t| serde_json::from_str(&t).unwrap())
            .unwrap();
        assert_eq!(v["web_listeners"], 2);

        let full = client.get(&url).send().await.unwrap();
        assert_eq!(full.status(), 503);
        assert_eq!(
            full.headers()[header::CONTENT_TYPE],
            "text/plain; charset=utf-8"
        );
        assert_eq!(full.headers()[header::CACHE_CONTROL], "no-store");
        assert!(full.headers().contains_key(header::RETRY_AFTER));
        let text = full.text().await.unwrap();
        assert_eq!(text, LIVE_FULL);
        assert!(text.contains("mesele sunt ocupate"));
        assert_eq!(station::named_in(&text), None);
        assert!(text.chars().all(|c| (c as u32) < 0x2000), "no emoji");
        let head = client.head(&url).send().await.unwrap();
        assert_eq!(head.status(), 503);
        assert_eq!(hub.web_listeners(), 2, "refused requests do not count");
    }

    #[tokio::test]
    async fn live_is_a_404_when_the_player_is_off() {
        let (radios, opened) = test_radios();
        let addr = serve_test(radios, None).await;
        let client = reqwest::Client::new();
        let r = client
            .get(format!("http://{addr}/live"))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 404);
        assert!(r.text().await.unwrap().contains("Masa asta nu există."));
        let r = client
            .head(format!("http://{addr}/live"))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 404);
        let v: serde_json::Value = client
            .get(format!("http://{addr}/api/stats"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .map(|t| serde_json::from_str(&t).unwrap())
            .unwrap();
        assert_eq!(v["web_listeners"], 0);
        for path in ["/live/nebunya", "/live/nu-exista"] {
            let r = client
                .get(format!("http://{addr}{path}"))
                .send()
                .await
                .unwrap();
            assert_eq!(r.status(), 404, "{path}");
        }
        assert_eq!(opened.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn live_per_station_with_one_cap_over_all_and_unknown_ids_404() {
        let (radios, opened) = test_radios();
        let addr = serve_test(radios.clone(), Some(2)).await;
        let client = reqwest::Client::new();
        let url = |path: &str| format!("http://{addr}{path}");
        let nebunya = radios.find("nebunya").unwrap();
        let fm = radios.find("fm").unwrap();

        for path in ["/live/nu-exista", "/live/TEQUILA", "/live/", "/live/a/b"] {
            let r = client.get(url(path)).send().await.unwrap();
            assert_eq!(r.status(), 404, "{path}");
            assert!(r.text().await.unwrap().contains("Masa asta nu există."));
            let r = client.head(url(path)).send().await.unwrap();
            assert_eq!(r.status(), 404, "HEAD {path}");
        }
        let r = client.head(url("/live/fm")).send().await.unwrap();
        assert_eq!(r.status(), 200);
        assert_live_headers(&r);
        assert_eq!(
            opened.load(Ordering::SeqCst),
            0,
            "HEAD and 404s open nothing"
        );

        // One browser on Nebunya: only Nebunya's hub connects.
        let mut a = client.get(url("/live/nebunya")).send().await.unwrap();
        assert_eq!(a.status(), 200);
        assert_live_headers(&a);
        let got = read_live(&mut a, 2000).await;
        assert!(crate::mp3::Header::parse(&got).is_some());
        assert_eq!(radios.get(nebunya).hub.web_listeners(), 1);
        assert_eq!(radios.get(radios.default_index()).hub.web_listeners(), 0);
        assert_eq!(radios.active(), 1);
        assert_eq!(opened.load(Ordering::SeqCst), 1);

        // `/live` is the default station; the cap counts both.
        let mut b = client.get(url("/live")).send().await.unwrap();
        read_live(&mut b, 400).await;
        assert_eq!(radios.web_listeners(), 2);
        let full = client.get(url("/live/fm")).send().await.unwrap();
        assert_eq!(full.status(), 503, "WEB_LISTENERS_MAX is over all stations");
        assert_eq!(
            client.head(url("/live/fm")).send().await.unwrap().status(),
            503
        );
        assert_eq!(radios.get(fm).hub.web_listeners(), 0);
        assert!(
            !radios.get(fm).hub.running(),
            "a refused browser opens nothing"
        );
        assert_eq!(opened.load(Ordering::SeqCst), 2);

        // A browser leaving gives its seat back.
        drop(a);
        assert!(eventually(|| radios.web_listeners() == 1).await);
        let mut c = client.get(url("/live/fm")).send().await.unwrap();
        assert_eq!(c.status(), 200);
        read_live(&mut c, 400).await;
        assert_eq!(radios.get(fm).hub.web_listeners(), 1);
    }

    #[tokio::test]
    async fn api_now_reads_memory_only_and_never_connects() {
        let (radios, opened) = test_radios();
        let addr = serve_test(radios.clone(), Some(10)).await;
        let client = reqwest::Client::new();
        // Nobody listens: every station null, and no request opens anything.
        for _ in 0..50 {
            for path in ["/api/now", "/api/stats", "/api/dedications", "/"] {
                let r = client
                    .get(format!("http://{addr}{path}"))
                    .send()
                    .await
                    .unwrap();
                assert_eq!(r.status(), 200, "{path}");
            }
        }
        let v: serde_json::Value = client
            .get(format!("http://{addr}/api/now"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .map(|t| serde_json::from_str(&t).unwrap())
            .unwrap();
        assert!(v["song"].is_null());
        let all = v["stations"].as_object().unwrap();
        assert_eq!(all.len(), station::all().len());
        assert!(all.values().all(serde_json::Value::is_null));
        assert_eq!(opened.load(Ordering::SeqCst), 0);
        assert_eq!(radios.active(), 0);

        // A browser on Nebunya: its song shows (from the stream's metadata), the others
        // stay null, the default station's `song` too.
        let mut r = client
            .get(format!("http://{addr}/live/nebunya"))
            .send()
            .await
            .unwrap();
        read_live(&mut r, 400).await;
        let v: serde_json::Value = serde_json::from_str(&radios.now_body()).unwrap();
        assert_eq!(v["stations"]["nebunya"], "Artist nebunya - Song");
        assert!(v["stations"]["tequila"].is_null() && v["song"].is_null());
        assert_eq!(opened.load(Ordering::SeqCst), 1);
    }

    /// Dev preview of the site, with the real stations on `/live` and `/live/<id>`:
    /// `PREVIEW_SECS=120 cargo test preview_site -- --ignored`, then open
    /// http://127.0.0.1:18080/ (`PREVIEW_PORT` picks another port). Every answer carries
    /// `Access-Control-Allow-Origin: *` here, and only here: a page served from another
    /// origin (a designer's dev server) may then use the stream with Web Audio
    /// (`crossorigin="anonymous"`, for a visualiser) and fetch the APIs. Production is
    /// same-origin and sends no CORS header; a plain `<audio src>` never needs one.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore]
    async fn preview_site() {
        let secs = std::env::var("PREVIEW_SECS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(60);
        let port: u16 = std::env::var("PREVIEW_PORT")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(18080);
        let stats = Arc::new(Stats::default());
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
            .await
            .unwrap();
        let client = crate::player::http_client().unwrap();
        // Every station on its real stream, as in production (one connection each, only
        // while a browser plays it).
        let (radios, _events) = Radios::new(station::all(), 0, crate::hub::IDLE_GRACE, |s| {
            Arc::new(crate::upstream::HttpMp3::new(
                client.clone(),
                crate::upstream::OpusSettings::default(),
                s,
            )) as Arc<dyn crate::hub::Source>
        });
        let app = router(
            stats,
            Arc::new(radios),
            &Site::new(&format!("http://127.0.0.1:{port}"), None),
            Some(Arc::new(FakeLive::demo())),
            Some(100),
        )
        .layer(axum::middleware::map_response(|mut r: Response| async {
            r.headers_mut().insert(
                header::ACCESS_CONTROL_ALLOW_ORIGIN,
                header::HeaderValue::from_static("*"),
            );
            r
        }));
        println!("preview on http://127.0.0.1:{port}/ (radio: /live, /live/<id>) for {secs} s");
        let _ = tokio::time::timeout(Duration::from_secs(secs), axum::serve(listener, app)).await;
    }
}

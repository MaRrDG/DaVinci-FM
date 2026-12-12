# DaVinci FM

Discord bot that streams live manele, non-stop (audio only), into a voice channel.

- Rust: serenity 0.12 + songbird 0.6 (Discord DAVE end-to-end encrypted voice). Plays a SHOUTcast MP3 stream (128 kbps) through songbird's HTTP input and symphonia's MP3 decoder. No ffmpeg, no yt-dlp.
- Leaves on its own when the voice channel is empty. It keeps a single "now playing" message, updates it as songs change and deletes it when leaving.
- Runs in Docker on contabo-vps (`/opt/davinci-fm`). The token lives only in `/opt/davinci-fm/.env` on the VPS.

Application ID: `1581330677645705361`

Invite: <https://discord.com/oauth2/authorize?client_id=1581330677645705361&scope=bot+applications.commands&permissions=3230720>
(View Channel, Send Messages, Embed Links, Read Message History, Connect, Speak)

## Web

| URL | What |
|---|---|
| <https://davinci-fm.mario-theodor.ro> | Landing page |
| <https://davinci-fm.mario-theodor.ro/terms> | Terms of Service (`docs/terms.md`) |
| <https://davinci-fm.mario-theodor.ro/privacy> | Privacy Policy (`docs/privacy.md`) |
| <https://davinci-fm.mario-theodor.ro/health> | `{"status":"ok","guilds":N,"playing":M,"version":"x.y.z"}`, 200 when the gateway is ready, 503 before |
| <https://davinci-fm.mario-theodor.ro/api/now> | `{"song":"..."}` (or `null`), current song, cached 15 s server-side for all visitors; the landing page polls it every 20 s |
| <https://davinci-fm.mario-theodor.ro/logo.jpg> | Logo (`assets/logo.jpg`, also favicon and og:image), cached for a year |

The bot serves these itself on `HTTP_BIND` (container port 8080, published on the host as `127.0.0.1:3015`), behind nginx/Cloudflare. `CONTACT_PLACEHOLDER` in the docs is replaced with the `CONTACT` env var. Page templates and CSS live in `src/site/` and are compiled into the binary; preview them locally with `PREVIEW_SECS=120 cargo test preview_site -- --ignored` and open <http://127.0.0.1:18080/>.

## Commands

| Command | What it does |
|---|---|
| `/radio` | Joins your voice channel and plays the manele stream. If already playing in the server, moves to your channel. |
| `/stop` | Stops, leaves the voice channel and deletes the now-playing message. |
| `/now` | Shows the current song (only to you). |
| `/help` | Commands and links to the site, terms and privacy (only to you). |

Commands are registered globally on startup (can take up to an hour to show up the first time). Set `DEV_GUILD_ID` to also register them instantly on one test server.

Behavior:
- Checks Connect + Speak permissions and the channel user limit before joining; stage channels are not supported yet.
- Without Send Messages / Embed Links in the command channel it still plays, just without the now-playing message.
- 3 s per-server cooldown on `/radio` and `/stop`. Optional global cap with `MAX_ACTIVE_GUILDS`.
- Stream drops reconnect with backoff (2 s, 5 s, 10 s), rotating through the three Manele mirrors (each server starts on mirror `guild_id % 3`). After 5 consecutive failures it posts "Stream indisponibil" and leaves. The counter resets after 60 s of good playback.
- Leaves after `AUTO_LEAVE_SECS` (default 90) with no listeners; cleans up when kicked/disconnected or removed from the server.
- Presence: "Listening to /radio · DaVinci FM".

## Configuration

See [`.env.example`](.env.example).

| Variable | Default | |
|---|---|---|
| `DISCORD_TOKEN` | (required) | Bot token. Never logged. |
| `AUTO_LEAVE_SECS` | `90` | Seconds alone before leaving. |
| `DEV_GUILD_ID` | unset | Extra instant command registration on this guild. |
| `HTTP_BIND` | `0.0.0.0:8080` | Web server bind address. |
| `SITE_URL` | `https://davinci-fm.mario-theodor.ro` | Used in `/help` links. |
| `CONTACT` | unset | Contact line on `/terms` and `/privacy`. |
| `MAX_ACTIVE_GUILDS` | `0` | Max servers playing at once (0 = unlimited). |
| `DFM_PACER` | `1` | `0` turns the UDP pacer off (see [Jitter workaround](#jitter-workaround)). |
| `DFM_PACER_DELAY_MS` | `300` | Pacer playout delay in ms (20 to 5000). |
| `DFM_PACER_THREADS` | `min(4, cores)` | Pacer sender threads (1 to 16). |
| `RUST_LOG` | `info` | tracing filter. |

## Jitter workaround

The VPS hypervisor freezes single vCPUs for 50 to 170 ms at a time. Stock songbird sends every voice packet from one thread, so each freeze was heard as a stutter followed by sped-up audio while it caught up. This build uses a patched songbird (`vendor/songbird`, see [`vendor/SONGBIRD_PATCH.md`](vendor/SONGBIRD_PATCH.md)): finished packets go to a pacer that sends them `DFM_PACER_DELAY_MS` (default 300 ms) later on an even 20 ms grid, from a small pool of threads pinned to different CPUs. All vCPUs are rarely frozen at the same moment, so whichever thread is awake sends on time; the price is 300 ms of extra latency, which a radio stream does not notice.

The bot logs the pacer settings at startup (`UDP pacer ...`). To measure the gain on a host, run the built-in test (no Discord token needed); it prints the lateness distribution of one thread versus the pacer:

```sh
docker compose run --rm --no-deps davinci-fm --jitter-test 30
```

All servers share one 20 ms send grid, so the pacer's cost does not grow with the number of servers playing: each sender thread wakes 50 times a second, the first one sends, the others (2.5 ms apart) only step in when it is held up. To see what the pacer costs on a host (CPU time, wake-ups and lateness with 1, 10 and 40 simulated streams):

```sh
docker compose run --rm --no-deps davinci-fm --bench-pacer 10
```

`DFM_PACER=0` restores stock behaviour.

## Deploy (contabo-vps)

```sh
cd /opt/davinci-fm            # git checkout of this repo
cp .env.example .env          # then put the real DISCORD_TOKEN (and CONTACT) in .env
chmod 600 .env
docker compose up -d --build
docker compose logs -f
curl -s http://127.0.0.1:3015/health
```

nginx proxies `davinci-fm.mario-theodor.ro` to `http://127.0.0.1:3015`. The container has a `HEALTHCHECK` (`davinci-fm --healthcheck`, no curl in the image). Memory limit 512 MB, logs rotated at 3 × 10 MB.

## Development

```sh
cargo test                              # unit tests
cargo test -- --ignored --nocapture     # live check: stream mirrors decode as MP3, /currentsong parses
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

libopus is built from source by `libopus_sys` and needs **cmake**. On Windows without a cmake on PATH, point it at the one bundled with VS Build Tools, e.g.
`CMAKE="C:/Program Files (x86)/Microsoft Visual Studio/18/BuildTools/Common7/IDE/CommonExtensions/Microsoft/CMake/CMake/bin/cmake.exe" cargo build`.

## Scaling notes

- Source (internal, not shown to users): Radio Tequila Manele, SHOUTcast mirrors `asculta`/`live`/`live2.radiotequila.ro:7000`. The station is named publicly only in the Terms of Service; branding in song metadata is stripped before display.
- Target: about 40 concurrent voice streams. Each playing server opens its **own** HTTP connection to a stream mirror (128 kbps each, about 5 Mbit/s for 40) and decodes MP3 separately; songbird then re-encodes Opus per call. Starting mirrors are spread by `guild_id % 3`.
- The active voice connection count is logged at info level whenever it changes and is exposed as `playing` in `/health`.
- Planned optimization (not implemented): one shared upstream connection + MP3 decode for Manele, fanned out to all playing servers.

## Verification checklist (Discord app verification)

- [ ] Terms of Service URL (`https://davinci-fm.mario-theodor.ro/terms`) and Privacy Policy URL (`https://davinci-fm.mario-theodor.ro/privacy`) set in the Developer Portal → General Information.
- [x] No privileged intents: only `GUILDS` and `GUILD_VOICE_STATES` (no Message Content, no Server Members, no Presence).
- [ ] Developer Team + identity verification done by the owner.
- [ ] Bot in 76+ servers to be eligible.

## Roadmap
- v1: live manele stream (this).
- Shared upstream connection (see Scaling notes).
- v2 (idea): its own radio built from the Tequila Music TV library (`https://tequilamusic.net/rsslib.xml`, 1087 titles). Audio sourced and compressed ahead of time, then played on shuffle.

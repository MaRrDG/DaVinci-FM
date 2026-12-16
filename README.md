# DaVinci FM

Discord bot that streams live manele, non-stop (audio only), into a voice channel.

- Rust: serenity 0.12 + songbird 0.6 (Discord DAVE end-to-end encrypted voice). Ten manele stations (`stations.txt`, compiled in), chosen per server with `/radio cumetrie:` and on the website. One shared connection per station, only while somebody listens to it, decoded with symphonia and encoded to Opus once for all servers on that station (see [Stations](#stations) and [Scaling notes](#scaling-notes)). No ffmpeg, no yt-dlp.
- Leaves on its own when the voice channel is empty. It keeps a single "Live" message per server, updates it and deletes it when leaving.
- Romanian only: command names, replies, the Live message, the status and the leave lines, whatever language the user's Discord client or the server uses. Remembers playing servers and their volume across restarts.
- Runs in Docker on contabo-vps (`/opt/davinci-fm`). The token lives only in `/opt/davinci-fm/.env` on the VPS.

Application ID: `1581330677645705361`

Invite: <https://discord.com/oauth2/authorize?client_id=1581330677645705361&scope=bot+applications.commands&permissions=3230720>
(View Channel, Send Messages, Embed Links, Read Message History, Connect, Speak)

## Web

| URL | What |
|---|---|
| <https://davinci-fm.mario-theodor.ro> | Landing page: the radio player (`/live`) as the hero, a mini-player bar once play was pressed, "Dedicații de la mese" on a Persian-style rug, the commands as a tracklist, the rules |
| <https://davinci-fm.mario-theodor.ro/terms> | Terms of Service (`docs/terms.md`) |
| <https://davinci-fm.mario-theodor.ro/privacy> | Privacy Policy (`docs/privacy.md`) |
| <https://davinci-fm.mario-theodor.ro/health> | `{"status":"ok","guilds":N,"playing":M,"version":"x.y.z"}`, 200 when the gateway is ready, 503 before |
| <https://davinci-fm.mario-theodor.ro/api/now> | `{"song":<default station's song or null>,"stations":{"<id>":"<song>" or null,...}}`: every station's song in one answer, from memory (the songs come in the streams' own metadata; a station nobody listens to is `null`). Never opens a connection to a station. Cached 5 s; the landing page polls it every 20 s, plus once 6 s after play or a station switch |
| <https://davinci-fm.mario-theodor.ro/live/tequila> | `/live/<id>`: a station for the browser (`/live` alone is the default station, for older pages); an unknown id is the 404 page. One endless MP3 response (`audio/mpeg`, 128 kbps), for `<audio src="/live">`. 503 with a short Romanian line when `WEB_LISTENERS_MAX` browsers are already listening; the 404 page with `WEB_PLAYER=0`. See [Web player](#web-player) |
| <https://davinci-fm.mario-theodor.ro/api/stats> | `{"servers":N,"playing":M,"listeners":L,"web_listeners":W}`: servers the bot is in, servers playing, non-bot members in the bot's voice channels (from the gateway cache), browsers on `/live`. Cached 5 s. `servers`, `playing` and `listeners` are `null` in `WEB_ONLY` mode, and the page hides the line; `web_listeners` is always a number (0 with the player off) |
| <https://davinci-fm.mario-theodor.ro/api/dedications> | `[{"table":7,"from":"Mario","to":"Sorinel","line":"...","at":1765570000,"live":true}]`, the last 10 user dedications, newest first, kept across restarts (see [Dedication history](#dedication-history)). `live` is true only for one sent in this run less than 2 minutes ago: the page shows that one as "La microfon", the others in the list below it. Cached 5 s. `[]` when switched off or in `WEB_ONLY` mode |
| <https://davinci-fm.mario-theodor.ro/logo.jpg> | Logo (`assets/logo.jpg`, also favicon and og:image), cached for a year |
| `/site.css?v=<hash>` | The whole site's stylesheet, one file for every page (`src/site/base.css` + `landing.css` + `doc.css` + `eggs.css`, joined at compile time). Asked for by content hash, cached for a year |
| `/site.js?v=<hash>` | The landing page's script (`src/site/site.js`): the player, the mini-player, one 20 s poll of `/api/now`, `/api/stats` and `/api/dedications`, the dedications on the rug, copy-a-command, the passing cars (about one pass in 6, never two in a row, is a burnout: the car stops, spins its rear wheel in CSS tyre smoke, at most 40 puffs, then launches; `?car=burnout` forces one, `?car=now` a plain pass). Text from the server is only set with `textContent`. Content hash, cached for a year |
| `/eggs.js?v=<hash>` | The landing page's easter eggs (`src/site/eggs.js`, 15 of them, numbered in its header; progress in `localStorage`). Asked for by content hash, cached for a year |
| any other path | The 404 page ("Masa asta nu există."), status 404 |

The bot serves these itself on `HTTP_BIND` (container port 8080, published on the host as `127.0.0.1:3015`), behind nginx/Cloudflare. `CONTACT_PLACEHOLDER` in the docs is replaced with the `CONTACT` env var. Page templates, CSS and scripts live in `src/site/` and are compiled into the binary; pages carry no inline CSS or JS. The rug is CSS only (SVG tiles and data-URI backgrounds in `landing.css`), no images. With `WEB_PLAYER=0` the page has no `/live` and hides the player controls; with `DEDICATIONS=0`, `DEDICATIONS_ON_SITE=0` or in `WEB_ONLY` mode the rug section, its nav link and the "aici, la Dedicații de la mese" line are left out (with `DEDICATIONS_PUBLIC_TEXT=0` the card shows the public form's generic line instead of own text); preview them locally with `PREVIEW_SECS=120 cargo test preview_site -- --ignored` and open <http://127.0.0.1:18080/> (`PREVIEW_PORT` picks another port). The preview serves the real radio on <http://127.0.0.1:18080/live> (it opens the station's stream while someone listens) and, in the preview only, adds `Access-Control-Allow-Origin: *` to every answer, so a page on another origin (a designer's dev server) can use the stream with Web Audio (`crossorigin="anonymous"`, a visualiser) and fetch the APIs. Production sends no CORS header: the site and `/live` are same-origin, and a plain `<audio src>` never needs one.

## Commands

| Command | What it does |
|---|---|
| `/radio [cumetrie:<station>]` | Joins your voice channel and plays a station: the one chosen in `cumetrie` (a fixed list of the stations), else the server's last choice, else the default. If already playing in the server, moves to your channel; with another `cumetrie` it switches station without leaving the channel, and plays the "Cumetrie schimbată" jingle over the new station (see [Sound effects](#sound-effects)). The choice is remembered per server. |
| `/stop` | Stops, leaves the voice channel and deletes the Live message. |
| `/acum` | Shows the station, its current song and the volume (only to you): "Acum la cumetria <station>: <song>". |
| `/volum nivel:<1-150>` | Sets the volume for the server, at once, and remembers it. You must be in the bot's voice channel; with nothing playing it is stored for next time. |
| `/dedicatie pentru:<member> mesaj:<text>` | Puts a dedication in the server's Live message for about 2 minutes. `mesaj` is one free field with autocomplete: typing suggests the matching house lines (accent-insensitive, up to 25; a random handful before anything is typed); pick one or send your own words (up to 80 characters). See [Dedications](#dedications). |
| `/dedicatie` (no options) | Shows the dedication being read out on this server right now (only to the caller). |
| `/dedicatie stare:<on|off>` | Administrator or Manage Server, the server's owner, and bot owners: turns dedications on or off for the server. Default on. |
| `/efect sunet:<sound>` | Plays a short sound effect over the radio for everyone in the voice channel; the radio is turned down while it plays. See [Sound effects](#sound-effects). |
| `/efect stare:<on|off>` | Administrator or Manage Server, the server's owner, and bot owners: turns sound effects on or off for the server. Default on. |
| `/setari [jingle:<on|off>]` | Admins only (Manage Server or Administrator), the server's owner and bot owners. Without options shows the server's settings (station-switch jingle, sound effects, dedications, volume); `jingle` turns the station-switch jingle on or off for the server (default on). Answers only to the caller. Registered with `default_member_permissions` Manage Server, so Discord hides it from other members, and checked again by the bot (fail closed: no permissions in the payload means refused). |
| `/ajutor` | The commands as the "Meniu VIP" and links to the site, terms and privacy (only to you). |

Language: Romanian only. Command names and descriptions are registered in Romanian with no localizations, so every Discord client shows the same names; replies, `/ajutor`, the Live message, the status and the lines the bot posts when it leaves are Romanian whatever the user's or the server's locale. All texts live in `src/i18n.rs`.

Commands are registered globally on startup with a bulk overwrite (`set_global_commands`): the registered set becomes exactly the list in `src/commands.rs`, so renamed or removed commands (the old English `/now`, `/help`, `/volume`, `/dedication`, `/dedications`) disappear. Discord can take a while to refresh clients (up to about an hour; restarting the client helps). Set `DEV_GUILD_ID` to also register them instantly on one test server, also as a bulk overwrite.

The owners' command `/sterge-dedicatie` is never in the global set: it is registered only as a guild command on `OWNER_GUILD_ID` (bulk overwrite of that guild's set). Without `OWNER_GUILD_ID` it is not registered anywhere. When `DEV_GUILD_ID` and `OWNER_GUILD_ID` are the same guild, that guild gets one overwrite with both sets merged, so neither registration wipes the other.

| Owner command | What it does |
|---|---|
| `/sterge-dedicatie care:<dedicație>` | Only for `OWNER_IDS` (anyone else gets a refusal, and the autocomplete shows them nothing). `care` autocompletes over the last 25 stored dedications not removed yet, as `#id Masa N, X pentru Y: text…` (cut to Discord's 100 characters); typing filters them. The chosen one is marked removed in the database and leaves the website list, the status queue and the status itself (at once if it is up) and its server's Live message and queue. Without a database it works on what is in memory (the website list). |

Behavior:
- Checks Connect + Speak permissions and the channel user limit before joining; stage channels are not supported yet.
- Without Send Messages / Embed Links in the command channel it still plays, just without the now-playing message.
- 3 s per-server cooldown on `/radio` and `/stop`. Optional global cap with `MAX_ACTIVE_GUILDS`.
- Stream drops reconnect with exponential backoff and jitter (2, 4, 8, 16 s, each ±25%, capped at 60 s), rotating through the station's mirrors. This happens once per station, in its hub, for all servers and browsers on it. After 5 consecutive failures every server playing that station gets a "stream unavailable" Live message and the bot leaves, and the station is not contacted again for 60 s, whoever asks. The counter resets after 60 s of good playback.
- Leaves after `AUTO_LEAVE_SECS` (default 90) with no listeners, and after `MUTED_LEAVE_SECS` (default 120) of being server-muted by a moderator (unmuting in time cancels it). In both cases, and when a moderator disconnects it, it posts one line in the channel where `/radio` was used, if it may post there. Cleans up when removed from the server.
- The Live message shows a rotating house "dedication" joke (a new one every 5 minutes), the song when the station publishes one, and users' dedications. Replies come from small pools of variants and do not repeat back to back in a server.
- Presence: a rotating set of Romanian status lines, changed every 5 minutes (one gateway update per shard), never the same twice in a row. A user dedication takes over the status as soon as it may and holds it for 2 minutes; queued ones follow back to back, then the house lines come back and their 5-minute timer starts over. Never more than one status change a minute (`src/presence.rs`).

### State and restarts

The bot keeps a small JSON file (`STATE_FILE`, default `/data/state.json`, written atomically: temp file, fsync, rename) with, per server: the voice and text channel of the running session, the volume, and whether dedications, sound effects and the station-switch jingle are off. In Docker it lives on the named volume `davinci-data` mounted at `/data`, which the image creates writable for the bot's user (uid 10001).

- On a graceful shutdown (SIGTERM, `docker compose up -d --build`) the bot leaves voice and deletes its Live messages but keeps the sessions in the file. On the next start, as each server's data arrives from the gateway, it rejoins the saved voice channel if at least one non-bot member is still there, and posts a fresh Live message. Otherwise (channel empty or deleted, no permission to join, server not back within 2 minutes) the saved session is dropped.
- `/stop`, auto-leave, being kicked or a stream failure end the session and remove it from the file; the volume and the chosen station (`station`, a `stations.txt` id) stay, so the next `/radio` and a restart play the same station. Files from before stations existed load as "no choice", i.e. the default station; an id no longer in `stations.txt` also falls back to the default. Removing the bot from a server deletes its whole entry.
- If the file is missing it is created. If it is corrupt it is moved aside to `state.corrupt` and the bot starts empty. If it cannot be read or written (for example no `/data` volume), the bot logs a warning and keeps running without persistence. It never fails to start because of it.

### Dedications

`/dedicatie pentru:<member> mesaj:<text>` shows "Dedicație de la A pentru B: <message>" in the server's Live message for about 2 minutes; more wait in a queue of at most 5. The sender must be in the bot's voice channel while it plays, the target must be a non-bot member. Limits: one per user every 2 minutes, 5 per server every 10 minutes (so one every 2 minutes per server can keep going).

- `mesaj` is a free text field with autocomplete. While typing, the bot suggests the house lines (`PRESETS` in `src/i18n.rs`) that contain what was typed, ignoring case, diacritics and punctuation, prefix matches first, up to 25; before anything is typed, a random handful. The user can pick one or send their own words. Answers are computed in memory, far inside Discord's 3 s autocomplete limit.
- A message equal to a house line (same normalization; letters held longer, like "văruleee", count once) is a preset dedication. Anything else is the user's own text: at most 80 characters, and only if it passes the filter in `src/moderation.rs` (word data in `src/moderation.txt`): no links, domains or social-network names (also spaced out or disguised), no `@`/`#`, no runs of 5+ digits, no invisible or control characters, no emoji or other scripts, no shouting, no repeated-character spam, and no obscene words, sexual terms, slurs or insults, Romanian and English. Words are listed as stems with their endings (Romanian inflects: `pul: a,e,ii,...`, `fut: *`) and matched after normalization: lower case, diacritics and Cyrillic/Greek/full-width look-alikes folded, leetspeak read as letters (0 o, 1 ! \| i, 3 e, 4 @ a, 5 $ s, 7 t, ph f), letters held longer counted once (puuuula), words split with separators or spaces joined back (p.u.l.a, p u l a, pi zda), the strongest stems also matched with every separator removed. An allow list keeps innocent words that contain a stem (pulover, pulbere, pulmonar, futurist, cacao, fagot, ...). A refused text gets a reply saying what to change, never echoing the word; the refusal is logged at debug level with the rule that matched, never the text.
- Outside the server a dedication exists only as `PublicDedication`: the two display names reduced to letters, spaces and hyphens, at most 20 characters, checked by the same word filter, or "un fan"; plus the preset line or the approved own text. The public form can only hold own text that came out of the filter (`moderation::Approved`). With `DEDICATIONS_PUBLIC_TEXT=0` own text stays in its server and the public form says only "o dedicație cu mesaj personal, citit doar la masa lor".
- Status: "Dedicație pentru B de la A: <message>" when it fits in 100 characters, else "Dedicație pentru B de la A". It goes in for 2 minutes, at once when the status is free, otherwise after the ones before it (servers taking turns, one waiting per server, the newest wins, dropped after 30 minutes unshown). A dedication withdrawn by its server (dedications turned off, Live message deleted) leaves the status at once.
- Website: "Dedicații de la mese" shows the last 10, kept across restarts (see [Dedication history](#dedication-history)), each server as "Masa N" (a salted hash of the server id, modulo 40, plus 1; never the name or id). The newest is shown as "La microfon" only while it is less than 2 minutes old and was sent in this run; otherwise all of them are in the list.
- Administrator or Manage Server, the server's owner, and bot owners switch dedications per server with `/dedicatie stare:on|off`. A server whose dedications were removed by its admins twice within an hour (turned off while some were showing, or the Live message deleted while it showed one) is left out of the status and the website for 24 hours.
- Owners (`OWNER_IDS`): their `/dedicatie` skips the rate limits, the queue cap (it goes next in line), the voice channel check and the content filter (own text up to 200 characters), and is always eligible for the status and the website, strikes and the 24-hour skip notwithstanding. Still applied: hidden and control characters removed, markdown and mentions escaped (`@`, `<`), no pings (`allowed_mentions` empty on every bot message), the 100-character status fallback, the server's own `/dedicatii stare:oprite` and the env switches. Logged at debug level as "owner bypass", without the text.
- Accepted dedications are logged at info level with the server id and the user id, never the text.
- Global switches: `DEDICATIONS=0` (feature off), `DEDICATIONS_IN_PRESENCE=0`, `DEDICATIONS_ON_SITE=0`, `DEDICATIONS_PUBLIC_TEXT=0` (own text local only, preset lines still public).

### Dedication history

Accepted dedications are stored in SQLite (`DB_PATH`, default `davinci.db` next to `STATE_FILE`, so `/data/davinci.db` on the `davinci-data` volume; `rusqlite` with the bundled SQLite, WAL mode). The connection lives on one dedicated thread fed by a channel, so disk work never runs on the tokio workers. Writes are fire-and-forget; queued writes are flushed on a graceful shutdown.

- Table `dedications`: `id`, `created_at` (UTC unix seconds), `guild_id`, `table_no`, `from_user_id`, `from_name`, `to_user_id`, `to_name` (display names as in the server), `text` (the preset line or the approved own text), `kind` (`preset`, `custom`, `owner`), `public` (put on the website list), `removed` (by an owner). Indexes on `created_at` and `guild_id`. A text refused by the filter is never stored: only an accepted dedication makes a row.
- Startup: rows older than `DEDICATION_RETENTION_DAYS` (default 90) are deleted (again every 24 hours while running), then the most recent public, not removed rows of servers whose dedications are on go back on the website list (up to 10, newest first, passed through the current switches and filter again). They never go back into the status queue and are never shown as "La microfon".
- Dedications turned off by a server's admins, or removed by them (strike), are taken off the public list in the database too, so a restart does not bring them back.
- The bot removed from a server (guild delete event that is not an outage): all of that server's rows are deleted. On startup with a single shard, rows of servers missing from READY (removed while offline) are deleted too.
- If the database cannot be opened (no `/data` volume, permissions), the bot logs a warning and keeps dedications in memory only, as before. It never fails to start because of it.
- Deletion on request (privacy policy, section 7): there is no in-bot command for a hard delete; on the VPS, `sqlite3 /var/lib/docker/volumes/davinci-fm_davinci-data/_data/davinci.db "DELETE FROM dedications WHERE from_user_id = <id> OR to_user_id = <id>;"` (needs `sqlite3` on the host; check the volume path with `docker volume inspect davinci-fm_davinci-data`; WAL lets it run while the bot is up).

### Sound effects

`/efect sunet:<sound>` plays a short clip (at most 15 s) over the radio in that server only. The radio keeps playing underneath, turned down to 35% of the server's `/volum` level while the clip plays (the clip itself plays at the server's level), and goes back up when it ends, fails or is stopped.

- The caller must be in the bot's voice channel while the radio plays (same check and wording style as `/dedicatie`). One effect at a time per server: a second `/efect` while one plays is refused, not queued and not replacing it.
- Cooldowns: per server `EFFECT_COOLDOWN_SECS` (30) after an effect ends, per user `EFFECT_USER_COOLDOWN_SECS` (60) from the start of their last one (in any server). `OWNER_IDS` skip both cooldowns, not the other checks. Refusals tell the caller how many seconds are left. Cooldowns are kept in memory only.
- The success line ("Masa N a cerut: «...»", N being the server's table number as on the website) is a public reply; refusals are only shown to the caller. No mentions are ever pinged. Logged at info level as `effect playing` with the server id, the effect id and whether it was an owner; never any user text.
- `/efect stare:on|off`: Administrator or Manage Server, the server's owner, and bot owners switch effects for the server, saved in `STATE_FILE`. Turning them off stops an effect that is playing. `EFFECTS=0` switches the command off everywhere.
- The clips: `effects/effects.txt` lists `id | file | label`, one per line; the files are Ogg Opus, 48 kHz, mono or stereo, 20 ms frames, normalised to about -16 LUFS (the header of `effects.txt` has the ffmpeg line). To add one, drop the file in `effects/`, add its line, rebuild the image (the folder is copied to `/usr/local/share/davinci-fm/effects`) and restart: no code changes. They are read once at startup into memory (about 1.2 MB for the 8 shipped clips and the jingle); a bad line or file is logged and skipped, a missing folder means no effects, never a failed start. Labels must be 1 to 100 characters, without emoji or the station's name (checked at load and by the tests). Up to 25 clips the option is a fixed choice list; past that it switches to autocomplete.
- Station-switch jingle: when `/radio cumetrie:` switches station in a running session, the bot plays "Cumetrie schimbată" (7 s, `effects/cumetrie-schimbata.ogg`, loaded at startup like the clips but not in `effects.txt`, so `/efect` never offers it) over the new station, ducked the same way. Not on the first `/radio`, a move without a station change, or the same station. No cooldown is checked or started; an `/efect` clip still playing is stopped and the jingle takes its place, and while the jingle plays `/efect` waits like for any clip. Off with `/setari jingle:off` (per server, saved in `STATE_FILE`; turning it off stops a jingle that is playing), with `/efect stare:off`, or with `EFFECTS=0`. A missing or bad file only means no jingle. Logged at info level as `jingle playing` with the server id.
- How it plays: the clip is a second songbird track on the server's call, fed by the same non-blocking Opus feed as the radio (`hub::opus_input`), so nothing touches the shared hub or any other server. Songbird forwards the hub's frames untouched only while exactly one track plays at volume 1.0; with the clip on top it decodes both tracks, mixes them and encodes the result with its own encoder (bitrate `DFM_OPUS_BITRATE`, complexity `DFM_OPUS_COMPLEXITY`), and goes back to passthrough on the first 20 ms after the clip ends with the radio back at 100%. CPU: see [Scaling notes](#scaling-notes).

### Stations

The stations live in `stations.txt` (`id | name | url[, mirror...]`, one per line, the first is the default unless `DEFAULT_STATION` names another), compiled into the binary and checked by the tests and again at startup (unique ids and names, HTTP(S) URLs, at most 25: Discord's limit on fixed choices). Station names appear nowhere else: Discord's `cumetrie` choices, `/acum`, the Live message, the website's picker and the Terms of Service all read them from that file, and copy tests check that no other text names one. Only MP3 streams play (DizoManele is in the file but commented out: its server only sends AAC).

- **One connection per station, only while somebody listens.** Each station has its own hub (`src/radios.rs`, `src/hub.rs`). A hub with nobody on it has no task, no connection, no decoder: a few hundred bytes. The first server or browser on a station opens its one connection; the hub closes it 10 s (`IDLE_GRACE`) after the last one left. Ten servers and fifty browsers on one station are still one connection to it. A station nobody listens to is never contacted.
- **Song titles come in-band.** The connection asks for ICY metadata (`Icy-MetaData: 1`); `src/icy.rs` cuts the metadata blocks out of the byte stream (any chunking, blocks split across reads) and reads `StreamTitle`, so the decoder and `/live` get pure MP3 and no second request is ever made for the song. `src/title.rs` decides what is shown: links, phone numbers, `@`, the station's own name, slogans ("radio", "asculți"), one-word titles, jingles are dropped (then only the station's name is shown); "[video oficial]", years, "(Radio Edit)", a leading channel name and a " | show" tail are removed; emoji go. The rules and real samples are in its tests.
- **`/api/now`, `/api/stats`, the pages and `HEAD /live...` never connect**: they read the hubs' memory.
- **Switching** (`/radio cumetrie:` while playing): the server's track is replaced by one on the new station's hub, in the same voice channel; the old hub closes after its grace if nobody else is on it. The website switches the `<audio>` to `/live/<id>` (one new request; the old response is dropped).
- **Failures**: per station, exponential backoff with jitter over its mirrors, at most 5 attempts, then the servers on that station are told and left, its browsers' responses end, and the station rests 60 s before anyone can make the bot try it again.
- **Measured**: see `--bench-stations` in [Scaling notes](#scaling-notes).

### Web player

`GET /live/<id>` streams a station to the browser, for the play button on the site (`GET /live` is the default station, kept for older pages). The page's picker ("Ce cumetrie vrei?") sets the `<audio>`'s address; the choice is kept in the browser's `localStorage` (`dfm-station`).

- **No new upstream connection, no re-encode.** The hub's one connection to the station is tapped before decoding (`src/hub.rs` `Tap`): the network task cuts the raw bytes into whole MP3 frames (`src/mp3.rs`, sync word and header, a frame only counts when the next frame's header follows it, so false syncs and cut frames are dropped) and hands each batch to every web listener (`src/live.rs`). The bytes are the station's own 128 kbps MP3, which every browser plays (iOS Safari included); a batch is one shared buffer (`bytes::Bytes`) referenced by every listener's queue, never copied per listener.
- **Clean start**: a new listener gets the last 2 s of audio at once, starting on a frame header, then follows live, so playback starts quickly and the decoder never sees half a frame. The first frame may lean on the previous frame's bit reservoir; decoders skip that one frame.
- **Lifetime**: a web listener keeps the hub's upstream open exactly like a playing server does; the hub closes it `IDLE_GRACE` (10 s) after the last listener of either kind left. While only browsers listen, the MP3 decoder and Opus encoder are stopped (no server needs them); they start again, on fresh state, when a server plays, and keep running for 10 s after the last server left (a server switching channels does not restart them). Discord's idle behaviour is unchanged. If the hub gives up on the station (5 failures), every `/live` response ends.
- **Slow listeners never stall anything**: each listener has its own queue, bounded at 256 KiB (about 16 s of audio). The hub only appends and never waits; a listener that falls further behind (a paused tab, a connection slower than 128 kbps) is disconnected and its queue freed at once. The browser can simply reconnect.
- **Cap**: `WEB_LISTENERS_MAX` (default 100) browsers at once, over all stations together; the next one gets `503` with `Retry-After: 60` and "Sala e plină, toate mesele sunt ocupate. Mai încearcă peste câteva minute, ospătarul îți păstrează locul." (`text/plain`). `WEB_PLAYER=0` removes the route: `/live` is then the 404 page (GET and HEAD), and `web_listeners` stays 0.
- **Headers**: `Content-Type: audio/mpeg`, `Cache-Control: no-store`, `X-Accel-Buffering: no` (nginx must not buffer it), `X-Content-Type-Options: nosniff`, no `Content-Length` (HTTP/1.1 sends it chunked). `HEAD /live` answers the same headers (or the 503) without becoming a listener and without opening the upstream.
- **Range requests / Safari**: a `Range` header is ignored and answered `200` with the stream from live, no `Content-Range`, no `Accept-Ranges`. That is what Icecast and SHOUTcast do (Icecast's `format.c` builds every listener response as `200` and never reads `Range`), and it is how Safari, desktop and iOS, plays every Icecast MP3 radio: with no length and no range support it treats the resource as a live broadcast (no seek bar). The `206` answer to the `Range: bytes=0-1` probe that iOS AVPlayer is known to need applies to files with a length (podcasts, video), not to endless streams. Not verified on a real iPhone here: check once on the deployed site.
- **Logs**: `web listener joined` / `web listener left` / `web listener too slow, disconnected` at info level, with the current count (`web_listeners`); never an IP or any other request data. Nothing is stored.
- **Cost**: see [Scaling notes](#scaling-notes).

## Configuration

See [`.env.example`](.env.example).

| Variable | Default | |
|---|---|---|
| `DISCORD_TOKEN` | (required) | Bot token. Never logged. |
| `AUTO_LEAVE_SECS` | `90` | Seconds alone before leaving. |
| `MUTED_LEAVE_SECS` | `120` | Seconds server-muted before leaving. |
| `STATE_FILE` | `/data/state.json` | Sessions to resume and per-server settings (see [State and restarts](#state-and-restarts)). |
| `DEDICATIONS` | `1` | `0` turns user dedications off everywhere. |
| `DEDICATIONS_IN_PRESENCE` | `1` | `0` keeps dedications out of the bot's status. |
| `DEDICATIONS_ON_SITE` | `1` | `0` removes the dedications section from the website. |
| `DEDICATIONS_PUBLIC_TEXT` | `1` | `0` keeps users' own dedication texts in their server (status and website show names only, preset lines stay). |
| `WEB_ONLY` | unset | `1` serves only the website (no token, no Discord connection). |
| `DB_PATH` | `davinci.db` next to `STATE_FILE` | SQLite dedication history (see [Dedication history](#dedication-history)). |
| `DEDICATION_RETENTION_DAYS` | `90` | Stored dedications older than this are deleted (at startup and daily). 1 or more. |
| `EFFECTS` | `1` | `0` turns `/efect` off everywhere (it answers that effects are off; the clips are not loaded). |
| `EFFECTS_DIR` | `effects` (image: `/usr/local/share/davinci-fm/effects`) | Folder with `effects.txt` and the clips (see [Sound effects](#sound-effects)). |
| `EFFECT_COOLDOWN_SECS` | `30` | Per server: seconds after an effect ends before the next one (0 to 86400). |
| `EFFECT_USER_COOLDOWN_SECS` | `60` | Per user: seconds between two effects of the same person, counted from the start (0 to 86400). |
| `DEV_GUILD_ID` | unset | Extra instant command registration on this guild. |
| `OWNER_IDS` | empty | Comma-separated Discord user ids of the bot owners (see [Dedications](#dedications)). Entries that are not ids are logged at startup and ignored. |
| `OWNER_GUILD_ID` | unset | Guild where the owners' `/sterge-dedicatie` is registered (guild command only). Unset: not registered. |
| `HTTP_BIND` | `0.0.0.0:8080` | Web server bind address. |
| `WEB_PLAYER` | `1` | `0` turns the website's radio stream (`/live`) off: the route answers the 404 page. |
| `WEB_LISTENERS_MAX` | `100` | Browsers on `/live` and `/live/<id>` at once, all stations together (1 to 10000); the next one gets a 503. |
| `DEFAULT_STATION` | first line of `stations.txt` | Id of the station `/radio` plays for a server that never chose one, `/live` streams and the website shows first (e.g. `nebunya`). An unknown id stops the bot at startup with the list of ids. |
| `SITE_URL` | `https://davinci-fm.mario-theodor.ro` | Used in `/ajutor` links. |
| `CONTACT` | unset | Contact line on `/terms` and `/privacy`. |
| `MAX_ACTIVE_GUILDS` | `0` | Max servers playing at once (0 = unlimited). |
| `DFM_OPUS_BITRATE` | `96000` | Opus bitrate of the shared stream, bits per second (16000 to 256000). |
| `DFM_OPUS_COMPLEXITY` | `10` | Opus encoder complexity, 0 to 10 (see [Scaling notes](#scaling-notes)). |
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

nginx proxies `davinci-fm.mario-theodor.ro` to `http://127.0.0.1:3015`. The web player's `/live` and `/live/<id>` must not be buffered or cut off by nginx; the response already says `X-Accel-Buffering: no`, but a dedicated location makes it explicit and lifts the read timeout (the stream never ends, and the default 60 s `proxy_read_timeout` only bites during an upstream outage, but then it would cut every listener):

```nginx
location ^~ /live {
    proxy_pass http://127.0.0.1:3015;
    proxy_http_version 1.1;
    proxy_set_header Connection "";
    proxy_buffering off;
    proxy_cache off;
    proxy_read_timeout 1h;
    gzip off;
}
```

nginx's `send_timeout` (default 60 s) stays: it closes a browser that stopped reading, which also closes its connection to the bot. Cloudflare passes an endless response through as it comes (no Content-Length), like server-sent events. The container has a `HEALTHCHECK` (`davinci-fm --healthcheck`, no curl in the image). Memory limit 512 MB, logs rotated at 3 × 10 MB.

## Development

```sh
cargo test                              # unit tests
cargo test -- --ignored --nocapture     # live check: every station once (5 s, metadata cut out, whole MP3 frames that decode, titles printed; LIVE_DUMP_DIR=<dir> writes <id>.mp3 for ffprobe), the default station's mirrors decode at real-time rate, a web-only hub starts its decoder when a guild joins (also starts the site preview: filter it out or set PREVIEW_SECS)
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

libopus is built from source by `libopus_sys` and needs **cmake**. On Windows without a cmake on PATH, point it at the one bundled with VS Build Tools, e.g.
`CMAKE="C:/Program Files (x86)/Microsoft Visual Studio/18/BuildTools/Common7/IDE/CommonExtensions/Microsoft/CMake/CMake/bin/cmake.exe" cargo build`.

## Scaling notes

- Sources: the stations in `stations.txt` (see [Stations](#stations)), SHOUTcast/Icecast MP3 at 128 kbps (one at 320). Named publicly in the Discord choices, the site's picker and the Terms of Service, all from that file.
- Target: about 40 concurrent voice streams.
- **One upstream for everybody** (`src/hub.rs`, `src/upstream.rs`). The hub holds a single HTTP connection to a mirror, decodes the MP3 once, resamples 44.1 to 48 kHz once (rubato `FftFixedInOut`, 882 frames in, 960 out: the exact 147:160 ratio, so pitch and speed are untouched) and encodes Opus once (20 ms frames, 96 kbps by default). Every playing server subscribes and gets the same encoded frames (`Arc<[u8]>`, no copies).
- **Fan-out**: each subscriber has its own bounded queue (150 frames, 3 s). The hub never waits for a subscriber: a full queue marks that subscriber as overflowed and it jumps to the live position; the others are not affected. A new subscriber starts from live audio with about 1 s of cushion (50 frames), not from the start of the station's connect burst. The audio queued for a server is at most 150 shared frames of about 240 bytes (roughly 40 kB of references into buffers all servers share).
- **Lifetime**: a station's hub connects when the first server or browser on that station arrives and disconnects about 10 s after the last one leaves. Mirror failover, backoff and giving up live in the hub, per station.
- **No per-server encode**: songbird forwards the hub's Opus frames untouched (its passthrough path) while a server's volume is 100%. At any other volume songbird decodes, scales and re-encodes that server's audio itself, which costs about one Opus decode and one encode per such server.
- **Sound effects** (`/efect`): while a clip plays, that server alone leaves passthrough: songbird decodes the radio and the clip, mixes them and encodes the result. `--bench-audio` section (c) measures exactly that (two Opus decodes, the mix, one encode at the default settings): about 33 to 35 ms/s on the development PC, on a busy run where one encode alone measured about 22 ms/s, so roughly one and a half encodes, 3.5% of one core, per server playing an effect and only for the clip's length (at most 15 s). Worst case, 40 servers each playing a 15 s clip as soon as the 30 s cooldown allows (mixing a third of the time): about half a core on that PC. In practice effects are rare; while one lasts, its server costs what a server at a volume other than 100% costs, plus about 10 ms/s for the second decode and the mix.
- **Measured cost** (`davinci-fm --bench-audio [seconds]`, no token needed; figures are ms of CPU per second of audio on the development PC, release build): MP3 decode + resample about 2 ms/s; one Opus encode at 96 kbps about 15 ms/s at complexity 10, about 12 at 7, about 9 to 10 at 5 or 6; at songbird's former 128 kbps default about 16. Before the hub, 40 servers paid decode + encode 40 times (about 740 ms/s, three quarters of a core); now it is paid once (about 17 ms/s).
- **Opus settings**: `DFM_OPUS_BITRATE` (default 96000; the source is 128 kbps MP3, and 96 kbps Opus stereo is above the point where music is generally considered transparent) and `DFM_OPUS_COMPLEXITY` (default 10, the libopus default and best quality). The encoder runs once for the whole bot, so lowering the complexity saves at most a few ms/s there; it only pays off when many servers use a volume other than 100%, because the same value is given to songbird's own encoder. 6 or 7 is then a reasonable choice: lower values make the encoder skip part of its analysis, which costs some quality on dense music.
- **Web player** (`/live`, see [Web player](#web-player)): no decode, no encode, no extra upstream connection. Per listener the bot appends a reference to a shared buffer to a queue and writes it to the socket, a few times a second. Measured with the release build in `WEB_ONLY` mode on the development PC (Windows, real station, `curl` clients on loopback, 30 s per step, CPU of the bot process only): idle 0 ms/s; 1 listener 2.1 ms/s (that is the upstream connection itself: HTTP read plus frame sync; the decoder stays off without servers); 10 listeners 3.1 ms/s; 100 listeners 17.7 ms/s, under 2% of one core, so about 0.16 ms/s per listener. Memory: 21 MB idle, 23 MB with one listener, 25 MB with 100 (queues hold references to shared buffers; a listener's queue is capped at 256 KiB and normally holds a few KB). With servers playing, the decoder and Opus encoder run anyway (about 17 ms/s, above) and web listeners add only their own share. **Bandwidth is the real cost**: each listener is the station's 128 kbit/s, about 16 kB/s or 58 MB an hour; 100 listeners (the default cap) need about 13 Mbit/s of upload and 5.8 GB an hour, plus whatever Cloudflare/nginx add. Size `WEB_LISTENERS_MAX` to the VPS's port and traffic allowance.
- The tokio runtime has 2 worker threads; nothing polls in a busy loop (per-server housekeeping ticks every 15 s, songs are read from the hubs' memory, website answers are cached 5 s).
- The active voice connection count is logged at info level whenever it changes and is exposed as `playing` in `/health`.

## Verification checklist (Discord app verification)

- [ ] Terms of Service URL (`https://davinci-fm.mario-theodor.ro/terms`) and Privacy Policy URL (`https://davinci-fm.mario-theodor.ro/privacy`) set in the Developer Portal → General Information.
- [x] No privileged intents: only `GUILDS` and `GUILD_VOICE_STATES` (no Message Content, no Server Members, no Presence).
- [ ] Developer Team + identity verification done by the owner.
- [ ] Bot in 76+ servers to be eligible.

## Roadmap
- v1: live manele stream (this).
- v2 (idea): its own radio built from a manele music TV library (about 1087 titles). Audio sourced and compressed ahead of time, then played on shuffle.

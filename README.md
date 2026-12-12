# DaVinci FM

Discord bot that streams Radio Tequila (audio only) into a voice channel.

- Rust: serenity + songbird. Plays the Radio Tequila SHOUTcast MP3 streams (128 kbps).
- Slash commands: `/radio <station>`, `/stop`, `/now`.
- Leaves on its own when the voice channel is empty. It keeps a single "now playing" message, updates it as songs change and deletes it when leaving.
- Runs in Docker on contabo-vps (`/opt/davinci-fm`). The token lives only in `/opt/davinci-fm/.env` on the VPS.

Application ID: `1581330677645705361`

## Roadmap
- v1: live radio (this).
- v2 (idea): its own radio built from the Tequila Music TV library (`https://tequilamusic.net/rsslib.xml`, 1087 titles). Audio sourced and compressed ahead of time, then played on shuffle.

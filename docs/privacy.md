# DaVinci FM — Privacy Policy

_Last updated: 2026-12-16_

DaVinci FM ("the bot") is designed to collect as little as possible.

## 1. Data the bot processes
To work, the bot processes the following. Unless section 2 says otherwise, it stays **in memory only**:
- **Voice state**: whether members are present in the bot's voice channel (to leave automatically when it is empty, and to count listeners), and whether the bot itself was muted by a moderator. The bot does not know who is speaking and never receives voice audio from users.
- **Command interactions**: the slash command used and its options, including what you type in `/dedicatie mesaj:` while the bot suggests house lines (autocomplete; not stored). The bot always answers in Romanian.
- **Dedications** (`/dedicatie`): the display names and user IDs of the sender and of the person it is for, and the message: one of the house lines or a short text of your own (up to 80 characters). See sections 2 and 3.
- **Website radio player**: when you press play on the website, your browser receives the chosen station's stream directly from the bot's server. The station you pick there is remembered only in your own browser (local storage), never sent to the bot except as the stream address you play. Nothing about you is recorded for it: the bot only counts how many browsers are listening at that moment (shown as a number on the website), and its logs say when a listener joined or left, without your IP address or anything else about you.
- **Sound effects** (`/efect`): which effect was chosen (from a fixed list) and who asked for it. Nothing about it is stored: to space effects out, the bot remembers in memory only, for about a minute, which user ID played one and when (cooldown). The bot's reply in the channel names the server's table number and the effect; Discord itself shows who used the command, as for any slash command.

## 2. Data the bot stores
The bot keeps two things on its server.

**Settings file**, one entry per Discord server that uses it:
- the **server ID**;
- while the radio is playing there: the **voice channel ID** and the **text channel ID** of that session, so the bot can come back after a restart;
- the server's **volume** setting, and whether **dedications** or **sound effects** were turned off by its admins;
- whether the **"Cumetrie schimbată" jingle** (played when the station is switched) was turned off by its admins (`/setari`);
- the **station** last chosen there with `/radio cumetrie:` (its short name from the bot's station list), so the next `/radio` and a restart play the same one.

The channel IDs are deleted when the session ends (`/stop`, the bot leaving an empty channel, being disconnected, a stream failure); the volume, switches and station stay until the bot leaves the server. The whole entry is deleted when the bot is removed from the server. No user IDs, names or message texts are written to this file.

**Dedication history**, a small database with one record per **accepted** dedication:
- the **server ID** and the table number shown for it on the website;
- the **sender's** and the **recipient's** Discord **user IDs** and **display names** (as they were in that server);
- the **message**: the house line, or your own text after it passed the filter;
- whether it was a house line, your own text or a bot owner's text, whether it was put on the public list, and whether a bot owner removed it;
- the **time** it was sent (UTC).

A text refused by the filter is never stored, anywhere.

**Why**: so the public list of recent dedications on the website (section 3) survives a restart of the bot, and to handle abuse: the bot owners can find a dedication that should not have been shown and take it down.

**For how long**: **90 days**. Older records are deleted automatically, when the bot starts and once a day.

**Who sees what**: the public list shows only the reduced names, the message and a table number (section 3), never user IDs, server IDs, server names or times beyond "how long ago". The full records are seen only by the bot operator and the bot owners (who see the most recent ones when they remove a dedication).

**Deletion**: records are deleted automatically after 90 days; all records of a server are deleted when the bot is removed from that server (also when that happened while the bot was offline: on its next start); and on request, through the contact below. The bot owners take a single dedication down with an owner-only command: it leaves the website, the bot's status and its server's Live message at once, is never shown again, and its record is deleted with the others after 90 days.

## 3. Dedications
A dedication is shown in the "Live" message of the server it was sent in, for a few minutes. A message of your own (anything other than one of the house lines) is first checked by an automatic filter (no obscene words, insults, links, advertising or phone numbers); a refused text is not shown anywhere and not kept.

Outside that server, only a reduced form can appear: the two display names cut down to letters, spaces and hyphens and checked by the same filter (or "un fan" when nothing usable is left), and the message: the house line, or your own text once it passed the filter. This form may be shown publicly:
- in the bot's Discord status, for about 2 minutes;
- on the bot's website, in a list of the last 10 dedications. The website shows a **table number** derived from the server, never the server's name or ID.

The website list is kept across restarts from the dedication history (section 2), for at most 90 days. Server admins can turn dedications off with `/dedicatie stare:off`, which also removes that server's entries from the status and the website, for good. The bot operator can turn own texts off for public display (`DEDICATIONS_PUBLIC_TEXT=0`), in which case only the names and a neutral note appear outside the server. To prevent abuse, the bot remembers in memory for a few minutes which user ID sent a dedication (rate limit).

## 4. Data the bot does NOT collect
- It does not read message content (no Message Content intent).
- It does not record, receive or store voice audio from users.
- It keeps no other history: besides the settings file and the dedication history described in section 2, nothing is stored. Listening on the website stores nothing.
- It does not sell or share data with anyone, and it does not use data for advertising or tracking.

## 5. Logs
Technical logs (errors, connection events) may include server and channel IDs. They are kept on the bot's server for troubleshooting, are rotated automatically (about 30 MB maximum), and are never shared. An accepted dedication is logged with the server ID and the sender's user ID, without its text or names; a dedication removed by an owner is logged with its number and server ID. A sound effect is logged with the server ID and the effect's name, without the user.

## 6. Third parties
Audio and song titles are fetched from third-party public radio streams (listed in the Terms of Service), by the bot's server, one connection per station and only while somebody listens to it. No user data is sent to them: the stations see the bot's server, never your IP address or your Discord account. Your use of Discord is governed by [Discord's Privacy Policy](https://discord.com/privacy).

## 7. Removing data
Removing the bot from your server deletes its entry from the settings file, deletes all of its dedication records, and discards all related in-memory state. Stopping the radio deletes the stored channel IDs. Dedication records are deleted after 90 days in any case. For any request, for example to have your dedications deleted earlier, use the contact below.

## 8. Changes
This policy may be updated. Changes are published on this page.

## 9. Contact
CONTACT_PLACEHOLDER

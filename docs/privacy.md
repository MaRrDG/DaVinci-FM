# DaVinci FM — Privacy Policy

_Last updated: 2026-12-12_

DaVinci FM ("the bot") is designed to collect as little as possible.

## 1. Data the bot processes
To work, the bot processes, **in memory only**:
- **Voice state**: whether members are present in the bot's voice channel (to leave automatically when it is empty, and to count listeners), and whether the bot itself was muted by a moderator. The bot does not know who is speaking and never receives voice audio from users.
- **Command interactions**: the slash command used and its options, including what you type in `/dedicatie mesaj:` while the bot suggests house lines (autocomplete; not stored). The bot always answers in Romanian.
- **Dedications** (`/dedicatie`): the display names of the sender and of the person it is for, and the message: one of the house lines or a short text of your own (up to 80 characters). See section 3.

## 2. Data the bot stores
The bot keeps one small file on its server, with one entry per Discord server that uses it:
- the **server ID**;
- while the radio is playing there: the **voice channel ID** and the **text channel ID** of that session, so the bot can come back after a restart;
- the server's **volume** setting, and whether **dedications** were turned off by its admins.

The channel IDs are deleted when the session ends (`/stop`, the bot leaving an empty channel, being disconnected, a stream failure). The whole entry is deleted when the bot is removed from the server. No user IDs, names or message texts are written to this file.

## 3. Dedications
A dedication is shown in the "Live" message of the server it was sent in, for a few minutes. A message of your own (anything other than one of the house lines) is first checked by an automatic filter (no obscene words, insults, links, advertising or phone numbers); a refused text is not shown anywhere and not kept.

Outside that server, only a reduced form can appear: the two display names cut down to letters, spaces and hyphens and checked by the same filter (or "un fan" when nothing usable is left), and the message: the house line, or your own text once it passed the filter. This form may be shown publicly:
- in the bot's Discord status, for about 2 minutes;
- on the bot's website, in a list of the last 10 dedications. The website shows a **table number** derived from the server, never the server's name or ID.

This list exists in memory only: an entry disappears when 10 newer ones arrive or when the bot restarts. Server admins can turn dedications off with `/dedicatie stare:off`, which also removes that server's entries from the status and the website. The bot operator can turn own texts off for public display (`DEDICATIONS_PUBLIC_TEXT=0`), in which case only the names and a neutral note appear outside the server. To prevent abuse, the bot remembers in memory for a few minutes which user ID sent a dedication (rate limit).

## 4. Data the bot does NOT collect
- It does not read message content (no Message Content intent).
- It does not record, receive or store voice audio from users.
- It does not use a database and keeps no history: besides the file described in section 2, nothing is stored.
- It does not sell or share data with anyone, and it does not use data for advertising or tracking.

## 5. Logs
Technical logs (errors, connection events) may include server and channel IDs. They are kept on the bot's server for troubleshooting, are rotated automatically (about 30 MB maximum), and are never shared. An accepted dedication is logged with the server ID and the sender's user ID, without its text or names.

## 6. Third parties
Audio is fetched from a third-party public radio stream (see the Terms of Service). No user data is sent to it. Your use of Discord is governed by [Discord's Privacy Policy](https://discord.com/privacy).

## 7. Removing data
Removing the bot from your server deletes its entry from the file described in section 2 and discards all related in-memory state. Stopping the radio deletes the stored channel IDs. For any request, use the contact below.

## 8. Changes
This policy may be updated. Changes are published on this page.

## 9. Contact
CONTACT_PLACEHOLDER

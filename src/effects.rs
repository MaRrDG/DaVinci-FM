//! Sound effects (`/efect`): short clips mixed over the radio in one guild.
//!
//! The clips are Ogg Opus files listed in `effects.txt` in `EFFECTS_DIR` (see that file
//! for the format). They are read once at startup and kept in memory as 20 ms Opus
//! packets (about 1 MB for a dozen clips). Playing one adds a second songbird track on
//! that guild's call, fed by [`hub::opus_input`] like the radio itself; songbird then
//! decodes, mixes and re-encodes that guild's audio until the clip ends, and goes back to
//! forwarding the hub's frames untouched afterwards. The shared hub and other guilds are
//! never involved.
//!
//! The admission rules (radio playing, caller in the bot's channel, one clip at a time,
//! guild and user cooldowns, owners skip the cooldowns) are pure functions here, so they
//! are tested without Discord.
//!
//! One more clip lives in the same folder but not in the manifest: the jingle
//! ([`JINGLE_FILE`], "Cumetrie schimbată") played when `/radio cumetrie:` switches station
//! in a running session. `/efect` never offers it and it has no cooldown.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use songbird::input::Input;
use tracing::{info, warn};

use crate::hub::{self, Frame, Frames, Pull, FRAME_SAMPLES};
use crate::moderation;

/// The manifest's file name inside `EFFECTS_DIR`.
pub const MANIFEST: &str = "effects.txt";
/// Longest clip accepted. A little slack for the encoder's padding at both ends.
pub const MAX_LENGTH: Duration = Duration::from_millis(15_200);
/// Up to this many clips the option is a fixed choice list; past it, autocomplete.
pub const MAX_CHOICES: usize = 25;
/// Discord's limits on a choice's name and value.
const LABEL_MAX_CHARS: usize = 100;
const ID_MAX_CHARS: usize = 50;
/// The radio's volume while a clip plays, as a share of the guild's `/volum` level.
pub const DUCK: f32 = 0.35;
/// One 20 ms frame.
pub const FRAME: Duration = Duration::from_millis(20);
/// The station-switch jingle's file in `EFFECTS_DIR` (not listed in the manifest).
pub const JINGLE_FILE: &str = "cumetrie-schimbata.ogg";
/// The jingle's id, for the logs only.
pub const JINGLE_ID: &str = "cumetrie-schimbata";
const JINGLE_LABEL: &str = "Cumetrie schimbată";

/// Whether a `/radio` plays the station-switch jingle: only when it switched station in
/// a running session, the jingle loaded (never with `EFFECTS=0`, which loads nothing),
/// and the server has both its sound effects (`/efect stare:`) and the jingle
/// (`/setari jingle:`) on.
pub fn jingle_wanted(switched: bool, loaded: bool, effects_here: bool, jingle_here: bool) -> bool {
    switched && loaded && effects_here && jingle_here
}

/// The radio track's volume for a guild volume `factor`: ducked while an effect plays,
/// exactly `factor` otherwise (at 1.0 songbird goes back to passthrough).
pub fn radio_volume(factor: f32, effect_playing: bool) -> f32 {
    if effect_playing {
        factor * DUCK
    } else {
        factor
    }
}

/// One clip, ready to play.
pub struct Effect {
    pub id: String,
    pub label: String,
    frames: Arc<[Frame]>,
}

impl Effect {
    pub fn new(id: &str, label: &str, frames: Vec<Frame>) -> Self {
        Self {
            id: id.to_owned(),
            label: label.to_owned(),
            frames: frames.into(),
        }
    }

    pub fn duration(&self) -> Duration {
        FRAME * u32::try_from(self.frames.len()).unwrap_or(u32::MAX)
    }

    pub fn frames(&self) -> &[Frame] {
        &self.frames
    }

    /// A songbird input playing this clip once (its frames are shared, not copied).
    pub fn input(&self) -> Result<Input, String> {
        hub::opus_input(Clip {
            frames: Arc::clone(&self.frames),
            pos: 0,
        })
    }
}

/// A clip being played: its frames in order, then the end.
struct Clip {
    frames: Arc<[Frame]>,
    pos: usize,
}

impl Frames for Clip {
    fn pull(&mut self) -> Pull {
        match self.frames.get(self.pos) {
            Some(frame) => {
                self.pos += 1;
                Pull::Audio(Arc::clone(frame))
            }
            None => Pull::Closed,
        }
    }
}

/// Every clip listed in the manifest that loaded, in the manifest's order, and the
/// station-switch jingle if it loaded.
#[derive(Default)]
pub struct Effects {
    list: Vec<Effect>,
    jingle: Option<Effect>,
}

impl Effects {
    pub fn none() -> Self {
        Self::default()
    }

    #[cfg(test)]
    pub fn from_list(list: Vec<Effect>) -> Self {
        Self { list, jingle: None }
    }

    /// Reads `dir/effects.txt` and the files it names, and the jingle. Never fails: a
    /// missing manifest means no effects, a bad line or file is logged and skipped, a
    /// missing or bad jingle means no jingle.
    pub fn load(dir: &Path) -> Self {
        let jingle = load_jingle(dir);
        let manifest = dir.join(MANIFEST);
        let text = match std::fs::read_to_string(&manifest) {
            Ok(t) => t,
            Err(e) => {
                warn!(path = %manifest.display(), error = %e, "no sound effects: cannot read the manifest");
                return Self {
                    list: Vec::new(),
                    jingle,
                };
            }
        };
        let (entries, errors) = parse_manifest(&text);
        for e in errors {
            warn!(path = %manifest.display(), "sound effects: {e}");
        }
        let mut list = Vec::with_capacity(entries.len());
        for entry in entries {
            let path = dir.join(&entry.file);
            let loaded = std::fs::read(&path)
                .map_err(|e| format!("cannot read it: {e}"))
                .and_then(|bytes| parse_ogg_opus(&bytes));
            match loaded {
                Ok(frames) => {
                    let effect = Effect::new(&entry.id, &entry.label, frames);
                    if effect.duration() > MAX_LENGTH {
                        warn!(id = %entry.id, secs = effect.duration().as_secs_f32(), "sound effect longer than 15 s, skipped");
                    } else if effect.frames.is_empty() {
                        warn!(id = %entry.id, "sound effect has no audio, skipped");
                    } else {
                        list.push(effect);
                    }
                }
                Err(e) => {
                    warn!(id = %entry.id, file = %path.display(), "sound effect skipped: {e}");
                }
            }
        }
        let bytes: usize = list
            .iter()
            .chain(&jingle)
            .flat_map(|e| e.frames.iter())
            .map(|f| f.len())
            .sum();
        info!(
            count = list.len(),
            jingle = jingle.is_some(),
            kb = bytes / 1024,
            dir = %dir.display(),
            "sound effects loaded"
        );
        Self { list, jingle }
    }

    pub fn list(&self) -> &[Effect] {
        &self.list
    }

    /// The station-switch jingle, if it loaded. Never part of [`Effects::list`].
    pub fn jingle(&self) -> Option<&Effect> {
        self.jingle.as_ref()
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    pub fn get(&self, id: &str) -> Option<&Effect> {
        self.list.iter().find(|e| e.id == id)
    }

    /// Whether `/efect sunet:` is a fixed choice list (else autocomplete).
    pub fn as_choices(&self) -> bool {
        (1..=MAX_CHOICES).contains(&self.list.len())
    }

    /// Autocomplete: the clips whose label or id contains what was typed (case and
    /// diacritics ignored), at most 25, in the manifest's order.
    pub fn suggest(&self, typed: &str) -> Vec<&Effect> {
        let wanted = fold(typed);
        self.list
            .iter()
            .filter(|e| fold(&e.label).contains(&wanted) || e.id.contains(&wanted))
            .take(MAX_CHOICES)
            .collect()
    }
}

fn fold(text: &str) -> String {
    moderation::fold(text.trim())
}

/// Reads `dir/cumetrie-schimbata.ogg`. Missing, unreadable, empty or too long: a warning
/// and no jingle.
fn load_jingle(dir: &Path) -> Option<Effect> {
    let path = dir.join(JINGLE_FILE);
    let frames = std::fs::read(&path)
        .map_err(|e| format!("cannot read it: {e}"))
        .and_then(|bytes| parse_ogg_opus(&bytes));
    match frames {
        Ok(frames) => {
            let jingle = Effect::new(JINGLE_ID, JINGLE_LABEL, frames);
            if jingle.frames.is_empty() {
                warn!(file = %path.display(), "station-switch jingle has no audio, none played");
                None
            } else if jingle.duration() > MAX_LENGTH {
                warn!(file = %path.display(), secs = jingle.duration().as_secs_f32(), "station-switch jingle longer than 15 s, none played");
                None
            } else {
                Some(jingle)
            }
        }
        Err(e) => {
            warn!(file = %path.display(), "no station-switch jingle: {e}");
            None
        }
    }
}

/// One manifest line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub id: String,
    pub file: String,
    pub label: String,
}

/// Parses the manifest: `id | file | label` per line, `#` comments, blank lines ignored.
/// Returns the valid entries and one message per refused line.
pub fn parse_manifest(text: &str) -> (Vec<Entry>, Vec<String>) {
    let mut entries: Vec<Entry> = Vec::new();
    let mut errors = Vec::new();
    let mut ids = HashSet::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let n = n + 1;
        let parts: Vec<&str> = line.splitn(3, '|').map(str::trim).collect();
        let [id, file, label] = parts[..] else {
            errors.push(format!("line {n}: expected `id | file | label`"));
            continue;
        };
        if let Err(e) = check_id(id) {
            errors.push(format!("line {n}: {e}"));
        } else if let Err(e) = check_file(file) {
            errors.push(format!("line {n}: {e}"));
        } else if let Err(e) = check_label(label) {
            errors.push(format!("line {n}: {e}"));
        } else if !ids.insert(id.to_owned()) {
            errors.push(format!("line {n}: id {id:?} is used twice"));
        } else {
            entries.push(Entry {
                id: id.to_owned(),
                file: file.to_owned(),
                label: label.to_owned(),
            });
        }
    }
    (entries, errors)
}

fn check_id(id: &str) -> Result<(), String> {
    let ok = (1..=ID_MAX_CHARS).contains(&id.len())
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if ok {
        Ok(())
    } else {
        Err(format!(
            "id {id:?} must be 1 to {ID_MAX_CHARS} lower-case letters, digits or hyphens"
        ))
    }
}

fn check_file(file: &str) -> Result<(), String> {
    let plain = !file.is_empty()
        && !file.contains(['/', '\\', ':'])
        && !file.starts_with('.')
        && file.to_ascii_lowercase().ends_with(".ogg");
    if plain {
        Ok(())
    } else {
        Err(format!(
            "file {file:?} must be a plain .ogg file name in the effects folder"
        ))
    }
}

/// A label as Discord's choice list shows it: 1 to 100 characters, no emoji, no control
/// characters, and never a station's name.
pub fn check_label(label: &str) -> Result<(), String> {
    let n = label.chars().count();
    if !(1..=LABEL_MAX_CHARS).contains(&n) {
        return Err(format!("label must be 1 to {LABEL_MAX_CHARS} characters"));
    }
    if label
        .chars()
        .any(|c| c.is_control() || moderation::is_hidden(c) || is_emoji(c))
    {
        return Err(format!("label {label:?} has emoji or hidden characters"));
    }
    let lower = label.to_lowercase();
    if crate::station::all()
        .iter()
        .any(|s| lower.contains(&s.name.to_lowercase()))
    {
        return Err("label names a station".to_owned());
    }
    Ok(())
}

/// Pictographs and the symbol blocks emoji come from (as in the copy tests).
pub fn is_emoji(c: char) -> bool {
    ('\u{1F000}'..='\u{1FAFF}').contains(&c)
        || ('\u{2600}'..='\u{27BF}').contains(&c)
        || ('\u{2190}'..='\u{21FF}').contains(&c)
        || ('\u{2B00}'..='\u{2BFF}').contains(&c)
        || c == '\u{FE0F}'
        || c == '\u{200D}'
}

/// Samples (at 48 kHz) in one Opus packet, from its TOC byte (RFC 6716, 3.1).
pub fn opus_samples(packet: &[u8]) -> Option<usize> {
    let toc = *packet.first()?;
    let config = usize::from(toc >> 3);
    let per_frame = match config {
        0..=11 => [480, 960, 1920, 2880][config % 4],
        12..=15 => [480, 960][config % 2],
        _ => [120, 240, 480, 960][config % 4],
    };
    let count = match toc & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => usize::from(*packet.get(1)? & 0x3F),
    };
    (count > 0).then_some(per_frame * count)
}

/// The audio packets of an Ogg Opus file (one logical stream, mono or stereo, every
/// packet 20 ms). Header pages are checked and dropped.
pub fn parse_ogg_opus(bytes: &[u8]) -> Result<Vec<Frame>, String> {
    let mut packets: Vec<Vec<u8>> = Vec::new();
    let mut partial: Vec<u8> = Vec::new();
    let mut serial = None;
    let mut pos = 0;
    while pos < bytes.len() {
        let header = bytes
            .get(pos..pos + 27)
            .ok_or("truncated Ogg page header")?;
        if &header[..4] != b"OggS" || header[4] != 0 {
            return Err(format!("not an Ogg page at byte {pos}"));
        }
        let page_serial = u32::from_le_bytes([header[14], header[15], header[16], header[17]]);
        if *serial.get_or_insert(page_serial) != page_serial {
            return Err("more than one stream in the file".to_owned());
        }
        let segments = usize::from(header[26]);
        let table = bytes
            .get(pos + 27..pos + 27 + segments)
            .ok_or("truncated Ogg segment table")?;
        let mut data = pos + 27 + segments;
        for &lacing in table {
            let len = usize::from(lacing);
            let chunk = bytes
                .get(data..data + len)
                .ok_or("truncated Ogg page data")?;
            partial.extend_from_slice(chunk);
            data += len;
            if lacing < 255 {
                packets.push(std::mem::take(&mut partial));
            }
        }
        pos = data;
    }
    if !partial.is_empty() {
        packets.push(partial);
    }

    let mut packets = packets.into_iter();
    let head = packets.next().ok_or("empty file")?;
    if !head.starts_with(b"OpusHead") || head.len() < 19 {
        return Err("not an Opus file (no OpusHead)".to_owned());
    }
    let channels = head[9];
    let mapping = head[18];
    if !(1..=2).contains(&channels) || mapping != 0 {
        return Err(format!(
            "{channels} channels with mapping {mapping}: only mono or stereo is supported"
        ));
    }
    let tags = packets.next().ok_or("no OpusTags")?;
    if !tags.starts_with(b"OpusTags") {
        return Err("no OpusTags header".to_owned());
    }
    let mut frames = Vec::new();
    for (i, packet) in packets.filter(|p| !p.is_empty()).enumerate() {
        match opus_samples(&packet) {
            Some(FRAME_SAMPLES) => frames.push(Frame::from(packet)),
            other => {
                return Err(format!(
                    "packet {i} lasts {} samples: re-encode with 20 ms frames (-frame_duration 20)",
                    other.map_or_else(|| "?".to_owned(), |n| n.to_string())
                ))
            }
        }
    }
    Ok(frames)
}

/// What a guild looks like when someone asks for an effect.
#[derive(Debug, Clone, Copy)]
pub struct Request {
    /// The bot's voice channel while the radio plays there (`None`: not playing).
    pub playing_in: Option<u64>,
    /// The caller's voice channel.
    pub caller_in: Option<u64>,
    /// An effect is playing in this guild right now.
    pub busy: bool,
    /// `OWNER_IDS`: no cooldowns.
    pub owner: bool,
}

/// Why an effect was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    NotPlaying,
    /// The caller is not in the bot's channel (this one).
    NotInChannel(u64),
    /// One effect at a time: the next waits until this one ends.
    Busy,
    /// The guild had an effect less than `EFFECT_COOLDOWN_SECS` ago; this much is left.
    GuildCooldown(Duration),
    /// This user played one less than `EFFECT_USER_COOLDOWN_SECS` ago.
    UserCooldown(Duration),
}

/// Cooldown lengths.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Per guild, counted from the end of its last effect.
    pub guild: Duration,
    /// Per user, counted from their last effect's start.
    pub user: Duration,
}

/// When each guild and user may have the next effect. In memory only.
#[derive(Debug)]
pub struct Cooldowns {
    limits: Limits,
    guilds: HashMap<u64, Instant>,
    users: HashMap<u64, Instant>,
}

/// Maps are pruned of expired entries once they grow past this.
const PRUNE_AT: usize = 1024;

impl Cooldowns {
    pub fn new(limits: Limits) -> Self {
        Self {
            limits,
            guilds: HashMap::new(),
            users: HashMap::new(),
        }
    }

    /// Whether `user` may play an effect in `guild` now. Records nothing.
    pub fn admit(&self, guild: u64, user: u64, req: Request, now: Instant) -> Result<(), Refusal> {
        let Some(channel) = req.playing_in else {
            return Err(Refusal::NotPlaying);
        };
        if req.caller_in != Some(channel) {
            return Err(Refusal::NotInChannel(channel));
        }
        if req.busy {
            return Err(Refusal::Busy);
        }
        if req.owner {
            return Ok(());
        }
        let left = |at: Option<&Instant>| {
            at.map(|at| at.saturating_duration_since(now))
                .filter(|d| !d.is_zero())
        };
        if let Some(d) = left(self.guilds.get(&guild)) {
            return Err(Refusal::GuildCooldown(d));
        }
        if let Some(d) = left(self.users.get(&user)) {
            return Err(Refusal::UserCooldown(d));
        }
        Ok(())
    }

    /// An effect of `length` started: the guild waits until it ends plus its cooldown
    /// (corrected by [`Cooldowns::ended`]), the user for their cooldown.
    pub fn started(&mut self, guild: u64, user: u64, now: Instant, length: Duration) {
        self.prune(now);
        self.guilds.insert(guild, now + length + self.limits.guild);
        self.users.insert(user, now + self.limits.user);
    }

    /// The guild's effect ended (or was stopped) at `now`.
    pub fn ended(&mut self, guild: u64, now: Instant) {
        self.guilds.insert(guild, now + self.limits.guild);
    }

    fn prune(&mut self, now: Instant) {
        for map in [&mut self.guilds, &mut self.users] {
            if map.len() > PRUNE_AT {
                map.retain(|_, at| *at > now);
            }
        }
    }
}

/// Whole seconds left, rounded up, at least 1 (for the refusal lines).
pub fn secs_left(d: Duration) -> u64 {
    d.as_millis().div_ceil(1000).max(1) as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn shipped_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("effects")
    }

    /// An Ogg page with this lacing table and data (no CRC: the parser does not check it).
    fn raw_page(serial: u32, table: &[u8], data: &[u8]) -> Vec<u8> {
        let mut out = b"OggS\0\0".to_vec();
        out.extend_from_slice(&[0; 8]);
        out.extend_from_slice(&serial.to_le_bytes());
        out.extend_from_slice(&[0; 8]);
        out.push(table.len() as u8);
        out.extend_from_slice(table);
        out.extend_from_slice(data);
        out
    }

    /// An Ogg page holding whole `packets`.
    fn page(serial: u32, packets: &[&[u8]]) -> Vec<u8> {
        let mut table = Vec::new();
        let mut data = Vec::new();
        for p in packets {
            let mut left = p.len();
            loop {
                let n = left.min(255);
                table.push(n as u8);
                left -= n;
                if n < 255 {
                    break;
                }
            }
            data.extend_from_slice(p);
        }
        raw_page(serial, &table, &data)
    }

    fn opus_head(channels: u8) -> Vec<u8> {
        let mut h = b"OpusHead".to_vec();
        h.extend_from_slice(&[1, channels, 0x38, 0x01, 0x80, 0xBB, 0, 0, 0, 0, 0]);
        h
    }

    #[test]
    fn shipped_manifest_loads_every_effect() {
        let effects = Effects::load(&shipped_dir());
        let got: Vec<(&str, &str)> = effects
            .list()
            .iter()
            .map(|e| (e.id.as_str(), e.label.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                ("am-pofta-de-baut", "Am poftă de băut"),
                ("avioanele-americane", "Avioanele americane"),
                ("lumea-perversa", "Ce perversă e lumea și rea"),
                ("zece-mii-de-euro", "10.000 de euro pe o dedicație"),
                ("dedicatie-fara-numar", "Dedicație fără număr"),
                ("mireasa-si-amanta", "Pentru mireasă și amantă"),
                ("gagicar", "Gagicar, că așa vreau eu"),
                ("romanian-core", "Romanian core"),
            ]
        );
        assert!(effects.as_choices());
        for e in effects.list() {
            // 48 kHz stereo 20 ms frames, between 5 and 15 s (ffprobe: 5.7 to 15.0 s).
            let secs = e.duration().as_secs_f32();
            assert!((5.0..=15.2).contains(&secs), "{}: {secs} s", e.id);
            assert!(e.frames().iter().all(|f| opus_samples(f) == Some(960)));
            assert!(check_label(&e.label).is_ok());
        }
        // Every file in the folder is listed, and nothing else is in it.
        let mut files: Vec<String> = std::fs::read_dir(shipped_dir())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n != MANIFEST && n != JINGLE_FILE)
            .collect();
        files.sort();
        let (entries, errors) =
            parse_manifest(&std::fs::read_to_string(shipped_dir().join(MANIFEST)).unwrap());
        assert!(errors.is_empty(), "{errors:?}");
        let mut listed: Vec<String> = entries.into_iter().map(|e| e.file).collect();
        listed.sort();
        assert_eq!(files, listed);
    }

    #[test]
    fn shipped_jingle_loads_and_is_not_an_effect() {
        let effects = Effects::load(&shipped_dir());
        let jingle = effects.jingle().expect("jingle loads from effects/");
        assert_eq!(jingle.id, JINGLE_ID);
        // 48 kHz stereo 20 ms frames, 7 s (ffprobe: 7.0 s), at most 15 s.
        let secs = jingle.duration().as_secs_f32();
        assert!((6.5..=7.5).contains(&secs), "{secs} s");
        assert!(jingle.duration() <= MAX_LENGTH);
        assert!(jingle.frames().iter().all(|f| opus_samples(f) == Some(960)));
        // Never offered by /efect: not in the manifest, the list, the lookup or autocomplete.
        let manifest = std::fs::read_to_string(shipped_dir().join(MANIFEST)).unwrap();
        assert!(!manifest.contains(JINGLE_FILE) && !manifest.contains(JINGLE_ID));
        assert!(effects.list().iter().all(|e| e.id != JINGLE_ID));
        assert!(effects.get(JINGLE_ID).is_none());
        assert!(effects.suggest("cumetrie").is_empty());
        assert!(effects.suggest("schimbata").is_empty());
        // EFFECTS=0 loads nothing: no jingle either.
        assert!(Effects::none().jingle().is_none());
    }

    #[test]
    fn jingle_only_on_a_switch_with_everything_on() {
        assert!(jingle_wanted(true, true, true, true));
        // First /radio, a move or the same station: no switch, no jingle.
        assert!(!jingle_wanted(false, true, true, true));
        // EFFECTS=0 or a missing file: nothing loaded.
        assert!(!jingle_wanted(true, false, true, true));
        // `/efect stare:off` on the server.
        assert!(!jingle_wanted(true, true, false, true));
        // `/setari jingle:off` on the server.
        assert!(!jingle_wanted(true, true, true, false));
        assert!(!jingle_wanted(false, false, false, false));
    }

    #[test]
    fn missing_or_bad_jingle_means_no_jingle_not_a_crash() {
        let dir = std::env::temp_dir().join(format!(
            "davinci-fm-jingle-{}-{:x}",
            std::process::id(),
            crate::i18n::random()
        ));
        // No folder at all.
        assert!(Effects::load(&dir).jingle().is_none());
        std::fs::create_dir_all(&dir).unwrap();
        // A folder with a manifest but no jingle: the effects load, no jingle.
        let mut good = page(7, &[&opus_head(2)]);
        good.extend(page(7, &[b"OpusTags\0\0\0\0\0\0\0\0"]));
        good.extend(page(7, &[&[0xFC, 1, 2, 3], &[0xFC, 4, 5]]));
        std::fs::write(dir.join("good.ogg"), &good).unwrap();
        std::fs::write(dir.join(MANIFEST), "good | good.ogg | Bun\n").unwrap();
        let effects = Effects::load(&dir);
        assert_eq!(effects.list().len(), 1);
        assert!(effects.jingle().is_none());
        // A broken jingle file: skipped.
        std::fs::write(dir.join(JINGLE_FILE), b"not ogg at all").unwrap();
        assert!(Effects::load(&dir).jingle().is_none());
        // Headers but no audio: skipped.
        let mut empty = page(7, &[&opus_head(2)]);
        empty.extend(page(7, &[b"OpusTags\0\0\0\0\0\0\0\0"]));
        std::fs::write(dir.join(JINGLE_FILE), &empty).unwrap();
        assert!(Effects::load(&dir).jingle().is_none());
        // A good one loads even without a manifest.
        std::fs::write(dir.join(JINGLE_FILE), &good).unwrap();
        std::fs::remove_file(dir.join(MANIFEST)).unwrap();
        let effects = Effects::load(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(effects.list().is_empty());
        assert_eq!(
            effects.jingle().unwrap().duration(),
            Duration::from_millis(40)
        );
    }

    #[test]
    fn effect_labels_follow_the_copy_rules() {
        let effects = Effects::load(&shipped_dir());
        for e in effects.list() {
            assert!(!e.label.chars().any(is_emoji), "emoji in {}", e.label);
            assert_eq!(crate::station::named_in(&e.label), None, "{}", e.label);
            assert!((1..=100).contains(&e.label.chars().count()));
            assert!(e.id.len() <= 50);
        }
        assert!(check_label("Avioane \u{2708}").is_err());
        assert!(check_label("Cu \u{1F600}").is_err());
        assert!(check_label("Jingle Radio TEQUILA").is_err());
        assert!(check_label("").is_err());
        assert!(check_label(&"a".repeat(101)).is_err());
        assert!(check_label("Zero\u{200B}width").is_err());
        assert!(check_label("Gagicar, că așa vreau eu").is_ok());
    }

    #[test]
    fn manifest_lines_are_checked() {
        let text = "\
# comment

ok-1 | a.ogg | Primul
ok-2|b.ogg|Al doilea | cu bară
bad id | c.ogg | X
ok-3 | ../x.ogg | X
ok-4 | d.mp3 | X
ok-1 | e.ogg | Dublura
ok-5 | f.ogg
ok-6 | g.ogg | Cu \u{1F600}
";
        let (entries, errors) = parse_manifest(text);
        assert_eq!(
            entries,
            [
                Entry {
                    id: "ok-1".into(),
                    file: "a.ogg".into(),
                    label: "Primul".into()
                },
                Entry {
                    id: "ok-2".into(),
                    file: "b.ogg".into(),
                    label: "Al doilea | cu bară".into()
                },
            ]
        );
        assert_eq!(errors.len(), 6, "{errors:?}");
        assert!(errors[0].starts_with("line 5:"), "{errors:?}");
    }

    #[test]
    fn missing_folder_or_bad_files_mean_fewer_effects_not_a_crash() {
        let dir = std::env::temp_dir().join(format!(
            "davinci-fm-effects-{}-{:x}",
            std::process::id(),
            crate::i18n::random()
        ));
        assert!(Effects::load(&dir).is_empty());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(MANIFEST),
            "gone | gone.ogg | Lipsă\njunk | junk.ogg | Gunoi\ngood | good.ogg | Bun\n",
        )
        .unwrap();
        std::fs::write(dir.join("junk.ogg"), b"not ogg at all").unwrap();
        let mut good = page(7, &[&opus_head(2)]);
        good.extend(page(7, &[b"OpusTags\0\0\0\0\0\0\0\0"]));
        good.extend(page(7, &[&[0xFC, 1, 2, 3], &[0xFC, 4, 5]]));
        std::fs::write(dir.join("good.ogg"), good).unwrap();
        let effects = Effects::load(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(effects.list().len(), 1);
        let e = effects.get("good").unwrap();
        assert_eq!(e.duration(), Duration::from_millis(40));
        assert!(effects.get("gone").is_none());
    }

    #[test]
    fn ogg_pages_and_packets() {
        // A 300-byte packet spans two lacing values; one packet continues on the next page.
        let big = vec![0xFCu8; 300];
        let mut file = page(1, &[&opus_head(2)]);
        file.extend(page(1, &[b"OpusTags"]));
        file.extend(page(1, &[&big, &[0xFC, 9]]));
        let frames = parse_ogg_opus(&file).unwrap();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].len(), 300);
        assert_eq!(&frames[1][..], &[0xFC, 9]);

        // Split across pages: a 255 lacing value ends the first page, the rest follows.
        let mut first = page(1, &[&opus_head(1)]);
        first.extend(page(1, &[b"OpusTags"]));
        first.extend(raw_page(1, &[255], &big[..255]));
        first.extend(raw_page(1, &[45], &big[255..]));
        let frames = parse_ogg_opus(&first).unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].len(), 300);

        let mut wrong_size = page(1, &[&opus_head(2)]);
        wrong_size.extend(page(1, &[b"OpusTags"]));
        wrong_size.extend(page(1, &[&[0xF0, 0]])); // 10 ms CELT frame
        assert!(parse_ogg_opus(&wrong_size)
            .unwrap_err()
            .contains("20 ms frames"));
        let mut two_streams = page(1, &[&opus_head(2)]);
        two_streams.extend(page(2, &[b"OpusTags"]));
        assert!(parse_ogg_opus(&two_streams).is_err());
        assert!(parse_ogg_opus(&page(1, &[&opus_head(6)])).is_err());
        assert!(parse_ogg_opus(b"OggS").is_err());
        assert!(parse_ogg_opus(b"RIFF....WAVEfmt ").is_err());
    }

    #[test]
    fn opus_packet_lengths() {
        assert_eq!(opus_samples(&[0xFC]), Some(960)); // CELT FB 20 ms
        assert_eq!(opus_samples(&[0xF0]), Some(480)); // CELT FB 10 ms
        assert_eq!(opus_samples(&[0xFD]), Some(1920)); // two 20 ms frames
        assert_eq!(opus_samples(&[0xFB, 0x03]), Some(2880)); // code 3, three 20 ms
        assert_eq!(opus_samples(&[0x08]), Some(960)); // SILK NB 20 ms
        assert_eq!(opus_samples(&[0x18]), Some(2880)); // SILK NB 60 ms
        assert_eq!(opus_samples(&[0x68]), Some(960)); // hybrid SWB 20 ms
        assert_eq!(opus_samples(&hub::SILENCE), Some(960));
        assert_eq!(opus_samples(&[]), None);
        assert_eq!(opus_samples(&[0xFB]), None);
    }

    #[test]
    fn suggestions_ignore_case_and_diacritics() {
        let effects = Effects::load(&shipped_dir());
        let ids = |typed: &str| -> Vec<String> {
            effects
                .suggest(typed)
                .iter()
                .map(|e| e.id.clone())
                .collect()
        };
        assert_eq!(ids("PERVERSA"), ["lumea-perversa"]);
        assert_eq!(
            ids("dedicatie"),
            ["zece-mii-de-euro", "dedicatie-fara-numar"]
        );
        assert_eq!(ids("").len(), effects.list().len());
        assert!(ids("nimic de genul").is_empty());
        let many = Effects::from_list(
            (0..40)
                .map(|i| Effect::new(&format!("e{i}"), &format!("Efect {i}"), vec![]))
                .collect(),
        );
        assert!(!many.as_choices());
        assert_eq!(many.suggest("efect").len(), MAX_CHOICES);
        assert!(!Effects::none().as_choices());
    }

    #[tokio::test]
    async fn a_clip_plays_once_then_ends() {
        let effect = Effect::new("x", "X", vec![Frame::from(vec![0xFC, 1]); 3]);
        let songbird::input::Input::Live(songbird::input::LiveInput::Parsed(mut parsed), None) =
            effect.input().unwrap()
        else {
            panic!("not a parsed live input");
        };
        for _ in 0..3 {
            assert_eq!(parsed.format.next_packet().unwrap().buf(), &[0xFC, 1]);
        }
        assert!(parsed.format.next_packet().is_err(), "ends after the clip");
    }

    const LIMITS: Limits = Limits {
        guild: Duration::from_secs(30),
        user: Duration::from_secs(60),
    };

    fn req(owner: bool) -> Request {
        Request {
            playing_in: Some(10),
            caller_in: Some(10),
            busy: false,
            owner,
        }
    }

    #[test]
    fn refused_unless_playing_and_in_the_bots_channel() {
        let c = Cooldowns::new(LIMITS);
        let now = Instant::now();
        let not_playing = Request {
            playing_in: None,
            ..req(false)
        };
        assert_eq!(c.admit(1, 2, not_playing, now), Err(Refusal::NotPlaying));
        // Owners too: there is nothing to play over.
        let owner_not_playing = Request {
            playing_in: None,
            ..req(true)
        };
        assert_eq!(
            c.admit(1, 2, owner_not_playing, now),
            Err(Refusal::NotPlaying)
        );
        for caller_in in [None, Some(11)] {
            let elsewhere = Request {
                caller_in,
                ..req(false)
            };
            assert_eq!(
                c.admit(1, 2, elsewhere, now),
                Err(Refusal::NotInChannel(10))
            );
        }
        let busy = Request {
            busy: true,
            ..req(true)
        };
        assert_eq!(c.admit(1, 2, busy, now), Err(Refusal::Busy));
        assert_eq!(c.admit(1, 2, req(false), now), Ok(()));
    }

    #[test]
    fn guild_and_user_cooldowns() {
        let mut c = Cooldowns::new(LIMITS);
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let length = Duration::from_secs(10);
        c.started(1, 100, t0, length);
        // While it plays and for 30 s after its end: the guild waits.
        assert_eq!(
            c.admit(1, 200, req(false), at(5)),
            Err(Refusal::GuildCooldown(Duration::from_secs(35)))
        );
        c.ended(1, at(10));
        assert_eq!(
            c.admit(1, 200, req(false), at(25)),
            Err(Refusal::GuildCooldown(Duration::from_secs(15)))
        );
        assert_eq!(c.admit(1, 200, req(false), at(40)), Ok(()));
        // The same user waits 60 s from their start, in any guild.
        assert_eq!(
            c.admit(1, 100, req(false), at(40)),
            Err(Refusal::UserCooldown(Duration::from_secs(20)))
        );
        assert_eq!(
            c.admit(2, 100, req(false), at(59)),
            Err(Refusal::UserCooldown(Duration::from_secs(1)))
        );
        assert_eq!(c.admit(2, 100, req(false), at(60)), Ok(()));
        // Another guild is not affected by guild 1.
        assert_eq!(c.admit(2, 300, req(false), at(1)), Ok(()));
        // Stopped early: the guild's cooldown counts from the stop.
        c.started(3, 400, at(100), Duration::from_secs(15));
        c.ended(3, at(102));
        assert_eq!(
            c.admit(3, 500, req(false), at(120)),
            Err(Refusal::GuildCooldown(Duration::from_secs(12)))
        );
    }

    #[test]
    fn owners_skip_the_cooldowns_only() {
        let mut c = Cooldowns::new(LIMITS);
        let t0 = Instant::now();
        c.started(1, 100, t0, Duration::from_secs(10));
        c.ended(1, t0 + Duration::from_secs(10));
        let soon = t0 + Duration::from_secs(11);
        assert!(c.admit(1, 100, req(false), soon).is_err());
        assert_eq!(c.admit(1, 100, req(true), soon), Ok(()));
        let elsewhere = Request {
            caller_in: Some(99),
            ..req(true)
        };
        assert_eq!(
            c.admit(1, 100, elsewhere, soon),
            Err(Refusal::NotInChannel(10))
        );
        // Zero cooldowns (EFFECT_COOLDOWN_SECS=0) never refuse.
        let mut free = Cooldowns::new(Limits {
            guild: Duration::ZERO,
            user: Duration::ZERO,
        });
        free.started(1, 100, t0, Duration::from_secs(10));
        free.ended(1, t0 + Duration::from_secs(10));
        assert_eq!(
            free.admit(1, 100, req(false), t0 + Duration::from_secs(10)),
            Ok(())
        );
    }

    #[test]
    fn radio_is_ducked_then_restored_exactly() {
        assert!((radio_volume(1.0, true) - 0.35).abs() < 1e-6);
        assert!((radio_volume(0.5, true) - 0.175).abs() < 1e-6);
        // Back to exactly the guild's level: 1.0 means passthrough again.
        assert_eq!(radio_volume(1.0, false).to_bits(), 1.0f32.to_bits());
        assert_eq!(radio_volume(1.3, false).to_bits(), 1.3f32.to_bits());
    }

    #[test]
    fn seconds_left_round_up() {
        assert_eq!(secs_left(Duration::from_millis(1)), 1);
        assert_eq!(secs_left(Duration::from_millis(1000)), 1);
        assert_eq!(secs_left(Duration::from_millis(1001)), 2);
        assert_eq!(secs_left(Duration::from_secs(29)), 29);
        assert_eq!(secs_left(Duration::ZERO), 1);
    }
}

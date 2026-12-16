//! Small persistent state (`STATE_FILE`, a JSON file): what survives a restart.
//!
//! Per guild: where the bot was playing (voice and text channel), the volume and whether
//! dedications, sound effects and the station-switch jingle are on, and the station
//! (`/radio cumetrie:`) it last chose.
//! Written atomically (temp file + rename) on every change. A missing, corrupt or unwritable
//! file only costs persistence: the bot logs a warning and carries on with what it has in
//! memory.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use tracing::{info, warn};

pub const DEFAULT_VOLUME: u16 = 100;
const VERSION: u32 = 1;

/// Where a guild was playing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Playing {
    pub voice_channel: u64,
    pub text_channel: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct GuildState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    playing: Option<Playing>,
    #[serde(default = "default_volume")]
    volume: u16,
    #[serde(default = "yes")]
    dedications: bool,
    #[serde(default = "yes")]
    effects: bool,
    /// `/setari jingle:`: the "Cumetrie schimbată" jingle on a station switch.
    #[serde(default = "yes")]
    jingle: bool,
    /// The station last chosen here (an id from stations.txt).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    station: Option<String>,
}

fn default_volume() -> u16 {
    DEFAULT_VOLUME
}

fn yes() -> bool {
    true
}

impl Default for GuildState {
    fn default() -> Self {
        Self {
            playing: None,
            volume: DEFAULT_VOLUME,
            dedications: true,
            effects: true,
            jingle: true,
            station: None,
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
struct FileData {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    guilds: BTreeMap<u64, GuildState>,
}

struct Inner {
    guilds: BTreeMap<u64, GuildState>,
    /// The last write failed (warn once, not on every change).
    failing: bool,
}

pub struct Store {
    path: Option<PathBuf>,
    inner: Mutex<Inner>,
}

impl Store {
    /// State kept in memory only.
    pub fn in_memory() -> Self {
        Self {
            path: None,
            inner: Mutex::new(Inner {
                guilds: BTreeMap::new(),
                failing: false,
            }),
        }
    }

    /// Loads `path`. Never fails: problems are logged and the state starts empty.
    pub fn open(path: &Path) -> Self {
        let mut guilds = BTreeMap::new();
        match std::fs::read(path) {
            Ok(bytes) => match serde_json::from_slice::<FileData>(&bytes) {
                Ok(data) => {
                    guilds = data.guilds;
                    info!(path = %path.display(), guilds = guilds.len(), "state loaded");
                }
                Err(e) => {
                    let aside = path.with_extension("corrupt");
                    let kept = std::fs::rename(path, &aside).is_ok();
                    warn!(path = %path.display(), error = %e, kept_as = %aside.display(), kept,
                        "state file is corrupt, starting with empty state");
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                info!(path = %path.display(), "no state file yet");
            }
            Err(e) => {
                warn!(path = %path.display(), error = %e, "cannot read the state file, starting with empty state");
            }
        }
        let store = Self {
            path: Some(path.to_owned()),
            inner: Mutex::new(Inner {
                guilds,
                failing: false,
            }),
        };
        // Find out now, not at the first /radio, whether the file can be written.
        let mut inner = store.lock();
        store.save(&mut inner);
        drop(inner);
        store
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn save(&self, inner: &mut Inner) {
        let Some(path) = &self.path else {
            return;
        };
        let data = FileData {
            version: VERSION,
            guilds: inner.guilds.clone(),
        };
        let result = serde_json::to_vec_pretty(&data)
            .map_err(std::io::Error::other)
            .and_then(|json| write_atomic(path, &json));
        match result {
            Ok(()) => {
                if inner.failing {
                    info!(path = %path.display(), "state file is writable again");
                }
                inner.failing = false;
            }
            Err(e) => {
                if !inner.failing {
                    warn!(path = %path.display(), error = %e,
                        "cannot write the state file: running without persistence (sessions and volumes will not survive a restart)");
                }
                inner.failing = true;
            }
        }
    }

    fn update(&self, guild: u64, change: impl FnOnce(&mut GuildState)) {
        let mut inner = self.lock();
        let before = inner.guilds.get(&guild).cloned().unwrap_or_default();
        let mut after = before.clone();
        change(&mut after);
        if after == before {
            return;
        }
        if after == GuildState::default() {
            inner.guilds.remove(&guild);
        } else {
            inner.guilds.insert(guild, after);
        }
        self.save(&mut inner);
    }

    fn get(&self, guild: u64) -> GuildState {
        self.lock().guilds.get(&guild).cloned().unwrap_or_default()
    }

    pub fn volume(&self, guild: u64) -> u16 {
        self.get(guild).volume
    }

    pub fn set_volume(&self, guild: u64, volume: u16) {
        self.update(guild, |g| g.volume = volume);
    }

    pub fn dedications(&self, guild: u64) -> bool {
        self.get(guild).dedications
    }

    pub fn set_dedications(&self, guild: u64, on: bool) {
        self.update(guild, |g| g.dedications = on);
    }

    /// `/efect stare:on|off` (on unless the server's admins turned it off).
    pub fn effects(&self, guild: u64) -> bool {
        self.get(guild).effects
    }

    pub fn set_effects(&self, guild: u64, on: bool) {
        self.update(guild, |g| g.effects = on);
    }

    /// `/setari jingle:on|off`: the station-switch jingle (on unless the server's admins
    /// turned it off).
    pub fn jingle(&self, guild: u64) -> bool {
        self.get(guild).jingle
    }

    pub fn set_jingle(&self, guild: u64, on: bool) {
        self.update(guild, |g| g.jingle = on);
    }

    /// The station (`stations.txt` id) this guild last chose; `None` before its first
    /// choice (and in files from before there were several stations).
    pub fn station(&self, guild: u64) -> Option<String> {
        self.get(guild).station
    }

    pub fn set_station(&self, guild: u64, id: &str) {
        self.update(guild, |g| g.station = Some(id.to_owned()));
    }

    pub fn playing(&self, guild: u64) -> Option<Playing> {
        self.get(guild).playing
    }

    /// Every guild anything is stored for.
    pub fn guilds(&self) -> Vec<u64> {
        self.lock().guilds.keys().copied().collect()
    }

    /// Every guild with a session to resume.
    pub fn all_playing(&self) -> Vec<(u64, Playing)> {
        self.lock()
            .guilds
            .iter()
            .filter_map(|(g, s)| s.playing.map(|p| (*g, p)))
            .collect()
    }

    pub fn set_playing(&self, guild: u64, playing: Playing) {
        self.update(guild, |g| g.playing = Some(playing));
    }

    /// The session ended (stop, auto-leave, kick, failure). Settings are kept.
    pub fn clear_playing(&self, guild: u64) {
        self.update(guild, |g| g.playing = None);
    }

    /// The bot was removed from the guild: forget everything about it.
    pub fn remove_guild(&self, guild: u64) {
        let mut inner = self.lock();
        if inner.guilds.remove(&guild).is_some() {
            self.save(&mut inner);
        }
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    let mut file = std::fs::File::create(&tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh directory under the system temp dir, removed on drop.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "davinci-fm-state-{tag}-{}-{:x}",
                std::process::id(),
                crate::i18n::random()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn file(&self) -> PathBuf {
            self.0.join("state.json")
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const P: Playing = Playing {
        voice_channel: 1_234_567_890_123_456_789,
        text_channel: 987_654_321_098_765_432,
    };

    #[test]
    fn round_trip() {
        let dir = TempDir::new("roundtrip");
        let store = Store::open(&dir.file());
        assert_eq!(store.volume(1), 100);
        assert!(store.dedications(1));
        assert_eq!(store.playing(1), None);

        store.set_playing(1, P);
        store.set_volume(1, 135);
        store.set_volume(2, 40);
        store.set_dedications(3, false);
        store.set_playing(4, P);
        store.clear_playing(4);
        drop(store);

        let store = Store::open(&dir.file());
        assert_eq!(store.playing(1), Some(P));
        assert_eq!(store.volume(1), 135);
        assert_eq!(store.volume(2), 40);
        assert_eq!(store.playing(2), None);
        assert!(!store.dedications(3));
        assert_eq!(store.all_playing(), [(1, P)]);
        // No temp file left behind, and snowflakes survive exactly.
        assert!(!dir.file().with_extension("tmp").exists());
        let json = std::fs::read_to_string(dir.file()).unwrap();
        assert!(json.contains("1234567890123456789"));
        assert!(!json.contains("\"4\""), "default entries are not stored");
    }

    #[test]
    fn stop_keeps_the_volume_and_removal_forgets_everything() {
        let dir = TempDir::new("stop");
        let store = Store::open(&dir.file());
        store.set_playing(7, P);
        store.set_volume(7, 80);
        store.clear_playing(7);
        let store = Store::open(&dir.file());
        assert_eq!((store.playing(7), store.volume(7)), (None, 80));

        store.set_playing(7, P);
        store.remove_guild(7);
        let store = Store::open(&dir.file());
        assert_eq!((store.playing(7), store.volume(7)), (None, 100));
        assert!(store.all_playing().is_empty());
    }

    #[test]
    fn corrupt_file_is_set_aside_and_state_starts_empty() {
        let dir = TempDir::new("corrupt");
        for garbage in ["{ not json", "", "[1,2,3]", "{\"guilds\":{\"x\":1}}"] {
            std::fs::write(dir.file(), garbage).unwrap();
            let store = Store::open(&dir.file());
            assert!(store.all_playing().is_empty(), "{garbage:?}");
            assert_eq!(store.volume(1), 100);
            // Still usable, and the next write replaces the bad file.
            store.set_volume(1, 50);
            assert_eq!(Store::open(&dir.file()).volume(1), 50);
        }
        assert!(dir.file().with_extension("corrupt").exists());
    }

    #[test]
    fn older_or_partial_files_load_with_defaults() {
        let dir = TempDir::new("partial");
        std::fs::write(
            dir.file(),
            r#"{"guilds":{"5":{"playing":{"voice_channel":10,"text_channel":11}},"6":{"volume":20,"future":true}}}"#,
        )
        .unwrap();
        let store = Store::open(&dir.file());
        assert_eq!(
            store.playing(5),
            Some(Playing {
                voice_channel: 10,
                text_channel: 11
            })
        );
        assert_eq!((store.volume(5), store.dedications(5)), (100, true));
        // Files from before /efect: effects on. From before /setari: the jingle on.
        assert!(store.effects(5) && store.effects(6));
        assert!(store.jingle(5) && store.jingle(6));
        assert_eq!(store.volume(6), 20);
    }

    #[test]
    fn station_choice_persists_and_old_files_have_none() {
        let dir = TempDir::new("station");
        // A file from before stations could be chosen.
        std::fs::write(
            dir.file(),
            r#"{"version":1,"guilds":{"5":{"playing":{"voice_channel":10,"text_channel":11},"volume":70}}}"#,
        )
        .unwrap();
        let store = Store::open(&dir.file());
        assert_eq!(store.station(5), None, "old files: the default station");
        assert_eq!(store.volume(5), 70);
        store.set_station(5, "nebunya");
        store.set_station(6, "fm");
        store.clear_playing(5);
        drop(store);
        let store = Store::open(&dir.file());
        // Kept across a restart and after the session ended, like the volume.
        assert_eq!(store.station(5).as_deref(), Some("nebunya"));
        assert_eq!(store.station(6).as_deref(), Some("fm"));
        assert_eq!(store.playing(5), None);
        let json = std::fs::read_to_string(dir.file()).unwrap();
        assert!(json.contains("\"station\": \"nebunya\""), "{json}");
        store.remove_guild(6);
        assert_eq!(Store::open(&dir.file()).station(6), None);
    }

    #[test]
    fn effects_switch_persists() {
        let dir = TempDir::new("effects");
        let store = Store::open(&dir.file());
        assert!(store.effects(8), "on by default");
        store.set_effects(8, false);
        store.set_volume(9, 70);
        drop(store);
        let store = Store::open(&dir.file());
        assert!(!store.effects(8));
        assert!(store.effects(9) && store.dedications(8));
        // Back on: the guild's entry is back to defaults and dropped from the file.
        store.set_effects(8, true);
        let json = std::fs::read_to_string(dir.file()).unwrap();
        assert!(!json.contains("\"8\""), "{json}");
        assert!(Store::open(&dir.file()).effects(8));
        // Leaving the guild forgets the switch.
        store.set_effects(8, false);
        store.remove_guild(8);
        assert!(Store::open(&dir.file()).effects(8));
    }

    #[test]
    fn jingle_switch_persists() {
        let dir = TempDir::new("jingle");
        // A file from before /setari: no `jingle` field.
        std::fs::write(
            dir.file(),
            r#"{"version":1,"guilds":{"5":{"volume":70,"effects":false}}}"#,
        )
        .unwrap();
        let store = Store::open(&dir.file());
        assert!(store.jingle(5), "old files: on");
        assert!(store.jingle(8), "on by default");
        assert!(!store.effects(5));
        store.set_jingle(8, false);
        store.set_volume(9, 70);
        drop(store);
        let store = Store::open(&dir.file());
        assert!(!store.jingle(8));
        // Independent of the other switches.
        assert!(store.effects(8) && store.dedications(8));
        assert!(store.jingle(9) && store.jingle(5));
        let json = std::fs::read_to_string(dir.file()).unwrap();
        assert!(json.contains("\"jingle\": false"), "{json}");
        // Back on: the guild's entry is back to defaults and dropped from the file.
        store.set_jingle(8, true);
        let json = std::fs::read_to_string(dir.file()).unwrap();
        assert!(!json.contains("\"8\""), "{json}");
        assert!(Store::open(&dir.file()).jingle(8));
        // Leaving the guild forgets the switch.
        store.set_jingle(8, false);
        store.remove_guild(8);
        assert!(Store::open(&dir.file()).jingle(8));
    }

    #[test]
    fn unwritable_location_never_fails() {
        let dir = TempDir::new("unwritable");
        // The directory does not exist (like a missing /data volume).
        let path = dir.0.join("missing").join("state.json");
        let store = Store::open(&path);
        store.set_volume(1, 60);
        store.set_playing(1, P);
        // Works from memory for this run.
        assert_eq!(store.volume(1), 60);
        assert_eq!(store.playing(1), Some(P));
        store.clear_playing(1);
        store.remove_guild(1);
        assert!(!path.exists());

        let memory = Store::in_memory();
        memory.set_volume(9, 10);
        assert_eq!(memory.volume(9), 10);
    }
}

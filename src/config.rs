//! Configuration from environment variables.

use std::collections::HashSet;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::dedication::Switches;
use crate::effects::Limits;
use crate::station;

use crate::upstream::{OpusSettings, MAX_OPUS_BITRATE, MIN_OPUS_BITRATE};

pub const DEFAULT_SITE_URL: &str = "https://davinci-fm.mario-theodor.ro";
pub const DEFAULT_HTTP_BIND: &str = "0.0.0.0:8080";
pub const DEFAULT_AUTO_LEAVE_SECS: u64 = 90;
pub const DEFAULT_MUTED_LEAVE_SECS: u64 = 120;
pub const DEFAULT_STATE_FILE: &str = "/data/state.json";
/// File name of the dedication database, next to the state file unless `DB_PATH` is set.
pub const DEFAULT_DB_FILE: &str = "davinci.db";
pub const DEFAULT_RETENTION_DAYS: u64 = 90;
/// Sound effects: the folder with `effects.txt` (relative to the working directory).
pub const DEFAULT_EFFECTS_DIR: &str = "effects";
pub const DEFAULT_EFFECT_COOLDOWN_SECS: u64 = 30;
pub const DEFAULT_EFFECT_USER_COOLDOWN_SECS: u64 = 60;
/// Cooldowns longer than a day are surely a typo.
const MAX_COOLDOWN_SECS: u64 = 86_400;
/// Browsers on `/live` at once (`WEB_LISTENERS_MAX`).
pub const DEFAULT_WEB_LISTENERS_MAX: usize = 100;
/// 10 000 listeners at 128 kbps is 1.3 Gbit/s: more is surely a typo.
const MAX_WEB_LISTENERS: usize = 10_000;
pub const INVITE_URL: &str = "https://discord.com/oauth2/authorize?client_id=1581330677645705361&scope=bot+applications.commands&permissions=3230720";

#[derive(Clone)]
pub struct Config {
    pub token: String,
    pub auto_leave: Duration,
    pub dev_guild_id: Option<u64>,
    pub http_bind: String,
    pub contact: Option<String>,
    pub site_url: String,
    /// 0 = unlimited.
    pub max_active_guilds: usize,
    /// Serve only the website (no Discord connection); the bot runs elsewhere.
    pub web_only: bool,
    /// Encoder settings for the shared stream (and songbird's own encoder).
    pub opus: OpusSettings,
    /// Leave after being server-muted for this long.
    pub muted_leave: Duration,
    /// Where sessions and per-guild settings are kept across restarts.
    pub state_file: PathBuf,
    /// `DEDICATIONS`, `DEDICATIONS_IN_PRESENCE`, `DEDICATIONS_ON_SITE` (all on by default).
    pub dedications: Switches,
    /// `OWNER_IDS`: Discord user ids whose dedications skip limits and the content filter.
    pub owner_ids: HashSet<u64>,
    /// `OWNER_IDS` entries which are not user ids (ignored; logged at startup).
    pub owner_ids_invalid: Vec<String>,
    /// `DB_PATH`: the dedication database (default `davinci.db` next to the state file).
    pub db_path: PathBuf,
    /// `DEDICATION_RETENTION_DAYS`: stored dedications older than this are deleted.
    pub retention_days: u64,
    /// `OWNER_GUILD_ID`: the guild where the owners' commands are registered.
    pub owner_guild_id: Option<u64>,
    /// `EFFECTS`: `/efect` on (default) or off everywhere.
    pub effects_enabled: bool,
    /// `EFFECTS_DIR`: where `effects.txt` and the clips are.
    pub effects_dir: PathBuf,
    /// `EFFECT_COOLDOWN_SECS` / `EFFECT_USER_COOLDOWN_SECS`.
    pub effect_limits: Limits,
    /// `WEB_PLAYER`: the website's radio stream, `/live` (on by default).
    pub web_player: bool,
    /// `WEB_LISTENERS_MAX`: browsers on `/live` at once.
    pub web_listeners_max: usize,
    /// `DEFAULT_STATION`: index (stations.txt order) of the station `/radio`, `/live` and
    /// the website use when nothing else was chosen.
    pub default_station: usize,
}

// Never print the token.
impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("token", &"<redacted>")
            .field("auto_leave", &self.auto_leave)
            .field("dev_guild_id", &self.dev_guild_id)
            .field("http_bind", &self.http_bind)
            .field("contact", &self.contact)
            .field("site_url", &self.site_url)
            .field("max_active_guilds", &self.max_active_guilds)
            .field("web_only", &self.web_only)
            .field("opus", &self.opus)
            .field("muted_leave", &self.muted_leave)
            .field("state_file", &self.state_file)
            .field("dedications", &self.dedications)
            .field("owner_ids", &self.owner_ids.len())
            .field("db_path", &self.db_path)
            .field("retention_days", &self.retention_days)
            .field("owner_guild_id", &self.owner_guild_id)
            .field("effects_enabled", &self.effects_enabled)
            .field("effects_dir", &self.effects_dir)
            .field("effect_limits", &self.effect_limits)
            .field("web_player", &self.web_player)
            .field("web_listeners_max", &self.web_listeners_max)
            .field("default_station", &self.default_station)
            .finish()
    }
}

impl Config {
    pub fn from_env() -> Result<Self, String> {
        Self::from_lookup(|k| std::env::var(k).ok())
    }

    /// Build the config from any key lookup (testable without touching the process env).
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let non_empty = |k: &str| {
            get(k)
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
        };

        let web_only = matches!(
            non_empty("WEB_ONLY")
                .map(|v| v.to_ascii_lowercase())
                .as_deref(),
            Some("1" | "true" | "yes")
        );
        let token = match non_empty("DISCORD_TOKEN") {
            Some(t) => t,
            None if web_only => String::new(),
            None => return Err("DISCORD_TOKEN is required".into()),
        };
        let auto_leave_secs = match non_empty("AUTO_LEAVE_SECS") {
            Some(v) => v.parse::<u64>().map_err(|_| {
                format!("AUTO_LEAVE_SECS must be a whole number of seconds, got {v:?}")
            })?,
            None => DEFAULT_AUTO_LEAVE_SECS,
        };
        let guild_id = |key: &str| match non_empty(key) {
            Some(v) => v
                .parse::<u64>()
                .ok()
                .filter(|id| *id != 0)
                .map(Some)
                .ok_or_else(|| format!("{key} must be a guild id, got {v:?}")),
            None => Ok(None),
        };
        let dev_guild_id = guild_id("DEV_GUILD_ID")?;
        let owner_guild_id = guild_id("OWNER_GUILD_ID")?;
        let retention_days = match non_empty("DEDICATION_RETENTION_DAYS") {
            Some(v) => v
                .parse::<u64>()
                .ok()
                .filter(|d| (1..=36_500).contains(d))
                .ok_or_else(|| {
                    format!("DEDICATION_RETENTION_DAYS must be a number of days from 1, got {v:?}")
                })?,
            None => DEFAULT_RETENTION_DAYS,
        };
        let max_active_guilds = match non_empty("MAX_ACTIVE_GUILDS") {
            Some(v) => v
                .parse::<usize>()
                .map_err(|_| format!("MAX_ACTIVE_GUILDS must be a number, got {v:?}"))?,
            None => 0,
        };
        let mut opus = OpusSettings::default();
        if let Some(v) = non_empty("DFM_OPUS_BITRATE") {
            opus.bitrate = v
                .parse::<u32>()
                .ok()
                .filter(|b| (MIN_OPUS_BITRATE..=MAX_OPUS_BITRATE).contains(b))
                .ok_or_else(|| {
                    format!(
                        "DFM_OPUS_BITRATE must be bits per second from {MIN_OPUS_BITRATE} to {MAX_OPUS_BITRATE}, got {v:?}"
                    )
                })?;
        }
        if let Some(v) = non_empty("DFM_OPUS_COMPLEXITY") {
            opus.complexity = v
                .parse::<u8>()
                .ok()
                .filter(|c| *c <= 10)
                .ok_or_else(|| format!("DFM_OPUS_COMPLEXITY must be 0 to 10, got {v:?}"))?;
        }
        let muted_leave_secs = match non_empty("MUTED_LEAVE_SECS") {
            Some(v) => v.parse::<u64>().map_err(|_| {
                format!("MUTED_LEAVE_SECS must be a whole number of seconds, got {v:?}")
            })?,
            None => DEFAULT_MUTED_LEAVE_SECS,
        };
        // A switch is on unless set to 0/false/no/off.
        let switch = |k: &str| {
            !matches!(
                non_empty(k).map(|v| v.to_ascii_lowercase()).as_deref(),
                Some("0" | "false" | "no" | "off")
            )
        };
        let dedications = Switches {
            enabled: switch("DEDICATIONS"),
            presence: switch("DEDICATIONS_IN_PRESENCE"),
            site: switch("DEDICATIONS_ON_SITE"),
            public_text: switch("DEDICATIONS_PUBLIC_TEXT"),
        };
        let (owner_ids, owner_ids_invalid) = parse_ids(non_empty("OWNER_IDS").as_deref());
        let cooldown = |key: &str, default: u64| {
            match non_empty(key) {
            Some(v) => v
                .parse::<u64>()
                .ok()
                .filter(|s| *s <= MAX_COOLDOWN_SECS)
                .map(Duration::from_secs)
                .ok_or_else(|| {
                    format!("{key} must be a whole number of seconds from 0 to {MAX_COOLDOWN_SECS}, got {v:?}")
                }),
            None => Ok(Duration::from_secs(default)),
        }
        };
        let effect_limits = Limits {
            guild: cooldown("EFFECT_COOLDOWN_SECS", DEFAULT_EFFECT_COOLDOWN_SECS)?,
            user: cooldown(
                "EFFECT_USER_COOLDOWN_SECS",
                DEFAULT_EFFECT_USER_COOLDOWN_SECS,
            )?,
        };
        let web_listeners_max = match non_empty("WEB_LISTENERS_MAX") {
            Some(v) => v
                .parse::<usize>()
                .ok()
                .filter(|n| (1..=MAX_WEB_LISTENERS).contains(n))
                .ok_or_else(|| {
                    format!(
                        "WEB_LISTENERS_MAX must be a number from 1 to {MAX_WEB_LISTENERS} (WEB_PLAYER=0 turns the player off), got {v:?}"
                    )
                })?,
            None => DEFAULT_WEB_LISTENERS_MAX,
        };
        // `DEFAULT_STATION`: an id from stations.txt; the first station when unset.
        let default_station = match non_empty("DEFAULT_STATION") {
            Some(v) => station::find(&v).ok_or_else(|| {
                let ids: Vec<&str> = station::all().iter().map(|s| s.id.as_str()).collect();
                format!(
                    "DEFAULT_STATION must be one of {}, got {v:?}",
                    ids.join(", ")
                )
            })?,
            None => 0,
        };
        let state_file =
            PathBuf::from(non_empty("STATE_FILE").unwrap_or_else(|| DEFAULT_STATE_FILE.to_owned()));
        let site_url = non_empty("SITE_URL")
            .unwrap_or_else(|| DEFAULT_SITE_URL.to_owned())
            .trim_end_matches('/')
            .to_owned();

        Ok(Self {
            token,
            auto_leave: Duration::from_secs(auto_leave_secs),
            dev_guild_id,
            http_bind: non_empty("HTTP_BIND").unwrap_or_else(|| DEFAULT_HTTP_BIND.to_owned()),
            contact: non_empty("CONTACT"),
            site_url,
            max_active_guilds,
            web_only,
            opus,
            muted_leave: Duration::from_secs(muted_leave_secs),
            db_path: non_empty("DB_PATH")
                .map_or_else(|| default_db_path(&state_file), PathBuf::from),
            state_file,
            dedications,
            owner_ids,
            owner_ids_invalid,
            retention_days,
            owner_guild_id,
            effects_enabled: switch("EFFECTS"),
            effects_dir: PathBuf::from(
                non_empty("EFFECTS_DIR").unwrap_or_else(|| DEFAULT_EFFECTS_DIR.to_owned()),
            ),
            effect_limits,
            web_player: switch("WEB_PLAYER"),
            web_listeners_max,
            default_station,
        })
    }

    pub fn is_owner(&self, user_id: u64) -> bool {
        self.owner_ids.contains(&user_id)
    }
}

/// `davinci.db` in the state file's directory.
fn default_db_path(state_file: &Path) -> PathBuf {
    state_file.parent().map_or_else(
        || PathBuf::from(DEFAULT_DB_FILE),
        |dir| dir.join(DEFAULT_DB_FILE),
    )
}

/// A comma-separated list of Discord ids: the valid ones, and the entries which are not.
fn parse_ids(list: Option<&str>) -> (HashSet<u64>, Vec<String>) {
    let mut ids = HashSet::new();
    let mut invalid = Vec::new();
    for entry in list
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|e| !e.is_empty())
    {
        match entry.parse::<u64>() {
            Ok(id) if id >= 1_000_000 => {
                ids.insert(id);
            }
            _ => invalid.push(entry.to_owned()),
        }
    }
    (ids, invalid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn cfg(pairs: &[(&str, &str)]) -> Result<Config, String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        Config::from_lookup(|k| map.get(k).cloned())
    }

    #[test]
    fn defaults() {
        let c = cfg(&[("DISCORD_TOKEN", "abc")]).unwrap();
        assert_eq!(c.auto_leave, Duration::from_secs(90));
        assert_eq!(c.dev_guild_id, None);
        assert_eq!(c.http_bind, "0.0.0.0:8080");
        assert_eq!(c.site_url, DEFAULT_SITE_URL);
        assert_eq!(c.max_active_guilds, 0);
        assert_eq!(c.contact, None);
        assert_eq!(c.opus, OpusSettings::default());
        assert_eq!(c.muted_leave, Duration::from_secs(120));
        assert_eq!(c.state_file, PathBuf::from("/data/state.json"));
        assert_eq!(c.dedications, Switches::default());
    }

    #[test]
    fn state_mute_and_dedication_switches() {
        let c = cfg(&[
            ("DISCORD_TOKEN", "t"),
            ("STATE_FILE", "/tmp/s.json"),
            ("MUTED_LEAVE_SECS", "30"),
            ("DEDICATIONS_IN_PRESENCE", "0"),
            ("DEDICATIONS_ON_SITE", "false"),
        ])
        .unwrap();
        assert_eq!(c.state_file, PathBuf::from("/tmp/s.json"));
        assert_eq!(c.muted_leave, Duration::from_secs(30));
        assert!(c.dedications.enabled && !c.dedications.presence && !c.dedications.site);
        assert!(c.dedications.public_text);
        let c = cfg(&[("DISCORD_TOKEN", "t"), ("DEDICATIONS_PUBLIC_TEXT", "0")]).unwrap();
        assert!(!c.dedications.public_text && c.dedications.presence && c.dedications.site);
        let c = cfg(&[("DISCORD_TOKEN", "t"), ("DEDICATIONS", "0")]).unwrap();
        assert!(!c.dedications.enabled);
        assert!(cfg(&[("DISCORD_TOKEN", "t"), ("MUTED_LEAVE_SECS", "x")]).is_err());
    }

    #[test]
    fn opus_settings() {
        let c = cfg(&[
            ("DISCORD_TOKEN", "t"),
            ("DFM_OPUS_BITRATE", "64000"),
            ("DFM_OPUS_COMPLEXITY", "5"),
        ])
        .unwrap();
        assert_eq!((c.opus.bitrate, c.opus.complexity), (64_000, 5));
        assert!(cfg(&[("DISCORD_TOKEN", "t"), ("DFM_OPUS_BITRATE", "96")]).is_err());
        assert!(cfg(&[("DISCORD_TOKEN", "t"), ("DFM_OPUS_COMPLEXITY", "11")]).is_err());
    }

    #[test]
    fn token_required_and_redacted() {
        assert!(cfg(&[]).is_err());
        assert!(cfg(&[("DISCORD_TOKEN", "  ")]).is_err());
        let c = cfg(&[("DISCORD_TOKEN", "supersecret")]).unwrap();
        assert!(!format!("{c:?}").contains("supersecret"));
        assert!(!c.web_only);
    }

    #[test]
    fn web_only_needs_no_token() {
        let c = cfg(&[("WEB_ONLY", "1")]).unwrap();
        assert!(c.web_only);
        assert!(cfg(&[("WEB_ONLY", "true")]).unwrap().web_only);
        assert!(
            cfg(&[("WEB_ONLY", "0")]).is_err(),
            "no token and not web-only"
        );
    }

    #[test]
    fn parses_overrides() {
        let c = cfg(&[
            ("DISCORD_TOKEN", "t"),
            ("AUTO_LEAVE_SECS", "30"),
            ("DEV_GUILD_ID", "123456789012345678"),
            ("SITE_URL", "https://x.example/"),
            ("MAX_ACTIVE_GUILDS", "50"),
            ("CONTACT", "a@b.c"),
        ])
        .unwrap();
        assert_eq!(c.auto_leave, Duration::from_secs(30));
        assert_eq!(c.dev_guild_id, Some(123456789012345678));
        assert_eq!(c.site_url, "https://x.example");
        assert_eq!(c.max_active_guilds, 50);
        assert_eq!(c.contact.as_deref(), Some("a@b.c"));
    }

    #[test]
    fn owner_ids() {
        let c = cfg(&[("DISCORD_TOKEN", "t")]).unwrap();
        assert!(c.owner_ids.is_empty() && c.owner_ids_invalid.is_empty());
        let c = cfg(&[
            ("DISCORD_TOKEN", "t"),
            (
                "OWNER_IDS",
                " 123456789012345678, abc ,,987654321098765432 , 5, -1",
            ),
        ])
        .unwrap();
        assert!(c.is_owner(123_456_789_012_345_678) && c.is_owner(987_654_321_098_765_432));
        assert!(!c.is_owner(5) && !c.is_owner(1));
        assert_eq!(c.owner_ids.len(), 2);
        assert_eq!(c.owner_ids_invalid, ["abc", "5", "-1"]);
        // Ids are not printed with the config.
        assert!(!format!("{c:?}").contains("123456789012345678"));
    }

    #[test]
    fn database_retention_and_owner_guild() {
        let c = cfg(&[("DISCORD_TOKEN", "t")]).unwrap();
        assert_eq!(c.db_path, PathBuf::from("/data/davinci.db"));
        assert_eq!(c.retention_days, 90);
        assert_eq!(c.owner_guild_id, None);
        // Next to the state file by default.
        let c = cfg(&[("DISCORD_TOKEN", "t"), ("STATE_FILE", "/srv/x/state.json")]).unwrap();
        assert_eq!(c.db_path, PathBuf::from("/srv/x/davinci.db"));
        let c = cfg(&[("DISCORD_TOKEN", "t"), ("STATE_FILE", "state.json")]).unwrap();
        assert_eq!(c.db_path, PathBuf::from("davinci.db"));
        let c = cfg(&[
            ("DISCORD_TOKEN", "t"),
            ("DB_PATH", "/tmp/d.db"),
            ("DEDICATION_RETENTION_DAYS", "30"),
            ("OWNER_GUILD_ID", "123456789012345678"),
        ])
        .unwrap();
        assert_eq!(c.db_path, PathBuf::from("/tmp/d.db"));
        assert_eq!(c.retention_days, 30);
        assert_eq!(c.owner_guild_id, Some(123_456_789_012_345_678));
        for bad in ["0", "-1", "x"] {
            assert!(cfg(&[("DISCORD_TOKEN", "t"), ("DEDICATION_RETENTION_DAYS", bad)]).is_err());
        }
        assert!(cfg(&[("DISCORD_TOKEN", "t"), ("OWNER_GUILD_ID", "abc")]).is_err());
    }

    #[test]
    fn sound_effects() {
        let c = cfg(&[("DISCORD_TOKEN", "t")]).unwrap();
        assert!(c.effects_enabled);
        assert_eq!(c.effects_dir, PathBuf::from("effects"));
        assert_eq!(
            c.effect_limits,
            Limits {
                guild: Duration::from_secs(30),
                user: Duration::from_secs(60)
            }
        );
        let c = cfg(&[
            ("DISCORD_TOKEN", "t"),
            ("EFFECTS", "0"),
            ("EFFECTS_DIR", "/usr/local/share/davinci-fm/effects"),
            ("EFFECT_COOLDOWN_SECS", "0"),
            ("EFFECT_USER_COOLDOWN_SECS", "120"),
        ])
        .unwrap();
        assert!(!c.effects_enabled);
        assert_eq!(
            c.effects_dir,
            PathBuf::from("/usr/local/share/davinci-fm/effects")
        );
        assert_eq!(c.effect_limits.guild, Duration::ZERO);
        assert_eq!(c.effect_limits.user, Duration::from_secs(120));
        for bad in ["-1", "x", "86401", "1.5"] {
            assert!(cfg(&[("DISCORD_TOKEN", "t"), ("EFFECT_COOLDOWN_SECS", bad)]).is_err());
            assert!(cfg(&[("DISCORD_TOKEN", "t"), ("EFFECT_USER_COOLDOWN_SECS", bad)]).is_err());
        }
    }

    #[test]
    fn web_player() {
        let c = cfg(&[("DISCORD_TOKEN", "t")]).unwrap();
        assert!(c.web_player);
        assert_eq!(c.web_listeners_max, 100);
        let c = cfg(&[
            ("DISCORD_TOKEN", "t"),
            ("WEB_PLAYER", "0"),
            ("WEB_LISTENERS_MAX", "250"),
        ])
        .unwrap();
        assert!(!c.web_player);
        assert_eq!(c.web_listeners_max, 250);
        assert!(cfg(&[("WEB_ONLY", "1")]).unwrap().web_player);
        for bad in ["0", "-1", "x", "10001"] {
            assert!(cfg(&[("DISCORD_TOKEN", "t"), ("WEB_LISTENERS_MAX", bad)]).is_err());
        }
    }

    #[test]
    fn default_station() {
        let c = cfg(&[("DISCORD_TOKEN", "t")]).unwrap();
        assert_eq!(station::all()[c.default_station].id, "tequila");
        let c = cfg(&[("DISCORD_TOKEN", "t"), ("DEFAULT_STATION", " nebunya ")]).unwrap();
        assert_eq!(station::all()[c.default_station].id, "nebunya");
        let e = cfg(&[("DISCORD_TOKEN", "t"), ("DEFAULT_STATION", "Nebunya")]).unwrap_err();
        assert!(e.contains("tequila, nebunya"), "{e}");
    }

    #[test]
    fn rejects_garbage() {
        assert!(cfg(&[("DISCORD_TOKEN", "t"), ("AUTO_LEAVE_SECS", "x")]).is_err());
        assert!(cfg(&[("DISCORD_TOKEN", "t"), ("DEV_GUILD_ID", "abc")]).is_err());
        assert!(cfg(&[("DISCORD_TOKEN", "t"), ("MAX_ACTIVE_GUILDS", "-1")]).is_err());
    }
}

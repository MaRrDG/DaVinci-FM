//! Dedication history in SQLite (`DB_PATH`, default `davinci.db` next to the state file).
//!
//! Only accepted dedications are written; a text refused by the filter never gets here.
//! The website list is rebuilt from the most recent public rows at startup, rows older
//! than `DEDICATION_RETENTION_DAYS` are deleted at startup and daily, and a guild's rows
//! go when the bot is removed from it.
//!
//! The connection lives on one dedicated thread fed by a channel, so disk work never runs
//! on a tokio worker. Writes are fire-and-forget; reads answer through a oneshot. If the
//! database cannot be opened the handle is disabled: every write is dropped, every read
//! answers `None`, and the bot carries on with its in-memory board.

use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use rusqlite::{params, Connection, OptionalExtension};
use tracing::{info, warn};

/// How a dedication's message came about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// One of the house lines.
    Preset,
    /// A user's own text, approved by the filter.
    Custom,
    /// A bot owner's own text (`OWNER_IDS`, no content filter).
    Owner,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Preset => "preset",
            Self::Custom => "custom",
            Self::Owner => "owner",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        match s {
            "preset" => Some(Self::Preset),
            "custom" => Some(Self::Custom),
            "owner" => Some(Self::Owner),
            _ => None,
        }
    }
}

/// One accepted dedication.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub id: i64,
    /// Unix seconds, UTC.
    pub created_at: i64,
    pub guild_id: u64,
    /// "Masa N" on the website.
    pub table_no: u64,
    pub from_user_id: u64,
    /// Display names as they were in the guild.
    pub from_name: String,
    pub to_user_id: u64,
    pub to_name: String,
    /// The preset line or the approved own text.
    pub text: Option<String>,
    pub kind: Kind,
    /// It was put on the website's public list.
    pub public: bool,
    /// An owner removed it (`/sterge-dedicatie`).
    pub removed: bool,
}

/// SQL on a connection, synchronous. Only the database thread (and tests) call these.
pub mod sql {
    use super::{params, Connection, HashSet, Kind, OptionalExtension, Row};

    const SCHEMA: &str = "
        CREATE TABLE IF NOT EXISTS dedications (
            id           INTEGER PRIMARY KEY,
            created_at   INTEGER NOT NULL,
            guild_id     INTEGER NOT NULL,
            table_no     INTEGER NOT NULL,
            from_user_id INTEGER NOT NULL,
            from_name    TEXT    NOT NULL,
            to_user_id   INTEGER NOT NULL,
            to_name      TEXT    NOT NULL,
            text         TEXT,
            kind         TEXT    NOT NULL CHECK (kind IN ('preset', 'custom', 'owner')),
            public       INTEGER NOT NULL DEFAULT 0,
            removed      INTEGER NOT NULL DEFAULT 0
        );
        CREATE INDEX IF NOT EXISTS dedications_created_at ON dedications (created_at);
        CREATE INDEX IF NOT EXISTS dedications_guild_id ON dedications (guild_id);
        PRAGMA user_version = 1;
    ";

    const COLUMNS: &str = "id, created_at, guild_id, table_no, from_user_id, from_name, \
                           to_user_id, to_name, text, kind, public, removed";

    // Snowflakes are below 2^63, so they fit SQLite's signed integers unchanged.
    fn int(v: u64) -> i64 {
        v as i64
    }

    fn uint(v: i64) -> u64 {
        v as u64
    }

    /// WAL, a busy timeout, the table and its indexes. Returns the highest id so far.
    pub fn init(conn: &Connection) -> rusqlite::Result<i64> {
        let mode: String = conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
        if !mode.eq_ignore_ascii_case("wal") && !mode.eq_ignore_ascii_case("memory") {
            tracing::warn!(mode, "database is not in WAL mode");
        }
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.execute_batch(SCHEMA)?;
        conn.query_row("SELECT COALESCE(MAX(id), 0) FROM dedications", [], |r| {
            r.get(0)
        })
    }

    fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Row> {
        let kind: String = r.get(9)?;
        Ok(Row {
            id: r.get(0)?,
            created_at: r.get(1)?,
            guild_id: uint(r.get(2)?),
            table_no: uint(r.get(3)?),
            from_user_id: uint(r.get(4)?),
            from_name: r.get(5)?,
            to_user_id: uint(r.get(6)?),
            to_name: r.get(7)?,
            text: r.get(8)?,
            kind: Kind::parse(&kind).ok_or_else(|| {
                rusqlite::Error::FromSqlConversionFailure(
                    9,
                    rusqlite::types::Type::Text,
                    format!("unknown kind {kind:?}").into(),
                )
            })?,
            public: r.get(10)?,
            removed: r.get(11)?,
        })
    }

    pub fn insert(conn: &Connection, d: &Row) -> rusqlite::Result<()> {
        conn.execute(
            &format!(
                "INSERT INTO dedications ({COLUMNS}) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)"
            ),
            params![
                d.id,
                d.created_at,
                int(d.guild_id),
                int(d.table_no),
                int(d.from_user_id),
                d.from_name,
                int(d.to_user_id),
                d.to_name,
                d.text,
                d.kind.as_str(),
                d.public,
                d.removed,
            ],
        )
        .map(|_| ())
    }

    fn select(conn: &Connection, filter: &str, limit: usize) -> rusqlite::Result<Vec<Row>> {
        let mut stmt = conn.prepare(&format!(
            "SELECT {COLUMNS} FROM dedications WHERE {filter} \
             ORDER BY created_at DESC, id DESC LIMIT ?1"
        ))?;
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let rows = stmt.query_map([limit], row)?;
        rows.collect()
    }

    /// The newest rows on the public list, newest first.
    pub fn recent_public(conn: &Connection, limit: usize) -> rusqlite::Result<Vec<Row>> {
        select(conn, "public = 1 AND removed = 0", limit)
    }

    /// The newest rows not removed yet, public or not, newest first.
    pub fn latest(conn: &Connection, limit: usize) -> rusqlite::Result<Vec<Row>> {
        select(conn, "removed = 0", limit)
    }

    /// Marks a row removed (and off the public list). Returns its guild, or `None` when
    /// there is no such row or it was removed already.
    pub fn remove(conn: &Connection, id: i64) -> rusqlite::Result<Option<u64>> {
        conn.query_row(
            "UPDATE dedications SET removed = 1, public = 0 \
             WHERE id = ?1 AND removed = 0 RETURNING guild_id",
            [id],
            |r| r.get::<_, i64>(0),
        )
        .optional()
        .map(|g| g.map(uint))
    }

    /// The guild's dedications were taken down (turned off, admin removal): none of its
    /// rows goes back on the public list after a restart.
    pub fn unpublish_guild(conn: &Connection, guild: u64) -> rusqlite::Result<usize> {
        conn.execute(
            "UPDATE dedications SET public = 0 WHERE guild_id = ?1 AND public = 1",
            [int(guild)],
        )
    }

    /// The bot was removed from the guild: its rows go.
    pub fn delete_guild(conn: &Connection, guild: u64) -> rusqlite::Result<usize> {
        conn.execute("DELETE FROM dedications WHERE guild_id = ?1", [int(guild)])
    }

    /// Deletes the rows of every guild not in `keep` (removed while the bot was offline).
    pub fn delete_guilds_except(conn: &Connection, keep: &HashSet<u64>) -> rusqlite::Result<usize> {
        let guilds: Vec<i64> = conn
            .prepare("SELECT DISTINCT guild_id FROM dedications")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let mut deleted = 0;
        for guild in guilds.into_iter().filter(|g| !keep.contains(&uint(*g))) {
            deleted += conn.execute("DELETE FROM dedications WHERE guild_id = ?1", [guild])?;
        }
        Ok(deleted)
    }

    /// Deletes rows created before `cutoff` (unix seconds).
    pub fn purge(conn: &Connection, cutoff: i64) -> rusqlite::Result<usize> {
        conn.execute("DELETE FROM dedications WHERE created_at < ?1", [cutoff])
    }
}

type Job = Box<dyn FnOnce(&mut Connection) + Send>;

/// Handle to the database thread. Cheap to share; a disabled one does nothing.
pub struct Db {
    jobs: Option<mpsc::Sender<Job>>,
    next_id: AtomicI64,
}

impl Db {
    /// No database: the bot keeps dedications in memory only.
    pub fn disabled() -> Self {
        Self {
            jobs: None,
            next_id: AtomicI64::new(1),
        }
    }

    /// Opens (or creates) the database at `path` on its own thread. Never fails: a
    /// database that cannot be opened is logged and the handle is disabled.
    pub async fn open(path: &Path) -> Self {
        let shown = path.display().to_string();
        let owned = path.to_owned();
        let db = Self::start(move || Connection::open(owned)).await;
        match &db.jobs {
            Some(_) => info!(path = %shown, "dedication database open"),
            None => warn!(path = %shown,
                "cannot open the dedication database: dedications are kept in memory only (the website list will not survive a restart)"),
        }
        db
    }

    /// A private in-memory database (tests).
    #[cfg(test)]
    pub async fn open_in_memory() -> Self {
        Self::start(Connection::open_in_memory).await
    }

    async fn start(open: impl FnOnce() -> rusqlite::Result<Connection> + Send + 'static) -> Self {
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        let (jobs, rx) = mpsc::channel::<Job>();
        let spawned = std::thread::Builder::new()
            .name("davinci-db".into())
            .spawn(move || {
                let opened = open().and_then(|conn| sql::init(&conn).map(|max| (max, conn)));
                let mut conn = match opened {
                    Ok((max, conn)) => {
                        let _ = ready_tx.send(Ok(max));
                        conn
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                        return;
                    }
                };
                // Ends when the last handle is dropped.
                while let Ok(job) = rx.recv() {
                    job(&mut conn);
                }
            });
        if let Err(e) = spawned {
            warn!(error = %e, "cannot start the database thread");
            return Self::disabled();
        }
        match ready_rx.await {
            Ok(Ok(max)) => Self {
                jobs: Some(jobs),
                next_id: AtomicI64::new(max + 1),
            },
            Ok(Err(e)) => {
                warn!(error = %e, "database open failed");
                Self::disabled()
            }
            Err(_) => Self::disabled(),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.jobs.is_some()
    }

    /// The id for the next accepted dedication (also used in memory when disabled).
    pub fn next_id(&self) -> i64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    /// Runs `job` on the database thread without waiting for it.
    fn run(
        &self,
        what: &'static str,
        job: impl FnOnce(&Connection) -> rusqlite::Result<usize> + Send + 'static,
    ) {
        let Some(jobs) = &self.jobs else {
            return;
        };
        let sent = jobs.send(Box::new(move |conn: &mut Connection| {
            if let Err(e) = job(conn) {
                warn!(what, error = %e, "database write failed");
            }
        }));
        if sent.is_err() {
            warn!(what, "database thread is gone");
        }
    }

    /// Runs `query` on the database thread and waits for the answer. `None` when the
    /// database is disabled or the query failed (logged).
    async fn ask<T: Send + 'static>(
        &self,
        what: &'static str,
        query: impl FnOnce(&Connection) -> rusqlite::Result<T> + Send + 'static,
    ) -> Option<T> {
        let jobs = self.jobs.as_ref()?;
        let (tx, rx) = tokio::sync::oneshot::channel();
        jobs.send(Box::new(move |conn: &mut Connection| {
            let _ = tx.send(query(conn));
        }))
        .ok()?;
        match rx.await.ok()? {
            Ok(v) => Some(v),
            Err(e) => {
                warn!(what, error = %e, "database query failed");
                None
            }
        }
    }

    pub fn insert(&self, row: Row) {
        self.run("insert", move |conn| sql::insert(conn, &row).map(|()| 1));
    }

    pub fn unpublish_guild(&self, guild: u64) {
        self.run("unpublish guild", move |conn| {
            sql::unpublish_guild(conn, guild)
        });
    }

    pub fn delete_guild(&self, guild: u64) {
        self.run("delete guild", move |conn| {
            let n = sql::delete_guild(conn, guild)?;
            if n > 0 {
                info!(
                    guild_id = guild,
                    rows = n,
                    "guild removed: its dedications deleted"
                );
            }
            Ok(n)
        });
    }

    pub fn delete_guilds_except(&self, keep: HashSet<u64>) {
        self.run("delete departed guilds", move |conn| {
            let n = sql::delete_guilds_except(conn, &keep)?;
            if n > 0 {
                info!(rows = n, "dedications of guilds left while offline deleted");
            }
            Ok(n)
        });
    }

    /// Waits until every write queued so far is done (shutdown).
    pub async fn flush(&self) {
        let _ = self.ask("flush", |_| Ok(())).await;
    }

    /// Deletes rows created before `cutoff` (unix seconds); the number deleted.
    pub async fn purge(&self, cutoff: i64) -> Option<usize> {
        self.ask("purge", move |conn| sql::purge(conn, cutoff))
            .await
    }

    pub async fn recent_public(&self, limit: usize) -> Option<Vec<Row>> {
        self.ask("recent public", move |conn| sql::recent_public(conn, limit))
            .await
    }

    pub async fn latest(&self, limit: usize) -> Option<Vec<Row>> {
        self.ask("latest", move |conn| sql::latest(conn, limit))
            .await
    }

    /// Marks a row removed. `None`: database unavailable; `Some(None)`: no such row (or
    /// removed already); `Some(Some(guild))`: done.
    pub async fn remove(&self, id: i64) -> Option<Option<u64>> {
        self.ask("remove", move |conn| sql::remove(conn, id)).await
    }
}

/// Unix seconds `days` before `now`.
pub fn cutoff(now: u64, days: u64) -> i64 {
    let secs = days.saturating_mul(86_400);
    i64::try_from(now.saturating_sub(secs)).unwrap_or(i64::MAX)
}

/// How often old rows are deleted while running.
pub const PURGE_EVERY: Duration = Duration::from_secs(24 * 3600);

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(id: i64, created_at: i64, guild: u64) -> Row {
        Row {
            id,
            created_at,
            guild_id: guild,
            table_no: 7,
            from_user_id: 1_000_000_000_000_000_001,
            from_name: "Mario".into(),
            to_user_id: 1_000_000_000_000_000_002,
            to_name: "Sorinel".into(),
            text: Some(format!("mesaj {id}")),
            kind: Kind::Custom,
            public: true,
            removed: false,
        }
    }

    fn conn() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        assert_eq!(sql::init(&conn).unwrap(), 0);
        conn
    }

    #[test]
    fn roundtrip_keeps_every_field() {
        let conn = conn();
        let mut row = sample(1, 1_765_570_000, u64::MAX >> 1);
        row.kind = Kind::Owner;
        row.text = None;
        row.public = false;
        sql::insert(&conn, &row).unwrap();
        let mut preset = sample(2, 1_765_570_001, 5);
        preset.kind = Kind::Preset;
        sql::insert(&conn, &preset).unwrap();
        assert_eq!(sql::latest(&conn, 25).unwrap(), [preset.clone(), row]);
        // Public only, newest first.
        assert_eq!(sql::recent_public(&conn, 25).unwrap(), [preset]);
        // The highest id comes back on the next open.
        assert_eq!(sql::init(&conn).unwrap(), 2);
        // Ids are unique.
        assert!(sql::insert(&conn, &sample(2, 0, 1)).is_err());
    }

    #[test]
    fn recent_public_is_newest_first_and_limited() {
        let conn = conn();
        for i in 0..15 {
            // Inserted out of order on purpose.
            let id = (i * 7) % 15 + 1;
            sql::insert(&conn, &sample(id, 1_000 + id, 1)).unwrap();
        }
        let mut hidden = sample(100, 5_000, 1);
        hidden.public = false;
        sql::insert(&conn, &hidden).unwrap();
        let mut gone = sample(101, 5_001, 1);
        gone.removed = true;
        sql::insert(&conn, &gone).unwrap();
        let rows = sql::recent_public(&conn, 10).unwrap();
        assert_eq!(rows.len(), 10);
        let ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
        assert_eq!(ids, (6..=15).rev().collect::<Vec<_>>());
        assert_eq!(
            sql::latest(&conn, 25).unwrap()[0].id,
            100,
            "latest: public or not"
        );
        assert_eq!(
            sql::latest(&conn, 25).unwrap().len(),
            16,
            "never removed ones"
        );
    }

    #[test]
    fn retention_purge_deletes_old_rows_only() {
        let conn = conn();
        let now = 1_800_000_000u64;
        let cut = cutoff(now, 90);
        assert_eq!(cut, 1_800_000_000 - 90 * 86_400);
        sql::insert(&conn, &sample(1, cut - 1, 1)).unwrap();
        sql::insert(&conn, &sample(2, cut, 1)).unwrap();
        sql::insert(&conn, &sample(3, cut + 86_400, 1)).unwrap();
        assert_eq!(sql::purge(&conn, cut).unwrap(), 1);
        let ids: Vec<i64> = sql::latest(&conn, 25)
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect();
        assert_eq!(ids, [3, 2]);
        assert_eq!(cutoff(10, 90), 0, "no underflow");
    }

    #[test]
    fn removal_and_guild_deletion() {
        let conn = conn();
        for (id, guild) in [(1, 10), (2, 10), (3, 20), (4, 30)] {
            sql::insert(&conn, &sample(id, 1_000 + id, guild)).unwrap();
        }
        assert_eq!(sql::remove(&conn, 1).unwrap(), Some(10));
        assert_eq!(sql::remove(&conn, 1).unwrap(), None, "already removed");
        assert_eq!(sql::remove(&conn, 99).unwrap(), None, "no such row");
        assert!(sql::recent_public(&conn, 10)
            .unwrap()
            .iter()
            .all(|r| r.id != 1));
        assert!(sql::latest(&conn, 10).unwrap().iter().all(|r| r.id != 1));

        assert_eq!(sql::unpublish_guild(&conn, 20).unwrap(), 1);
        assert!(sql::recent_public(&conn, 10)
            .unwrap()
            .iter()
            .all(|r| r.guild_id != 20));

        // The bot left guild 10: every row of it goes, removed ones too.
        assert_eq!(sql::delete_guild(&conn, 10).unwrap(), 2);
        let left: Vec<u64> = sql::latest(&conn, 10)
            .unwrap()
            .iter()
            .map(|r| r.guild_id)
            .collect();
        assert_eq!(left, [30, 20]);
        // Removed while offline: only guilds still present keep their rows.
        assert_eq!(
            sql::delete_guilds_except(&conn, &HashSet::from([30])).unwrap(),
            1
        );
        assert_eq!(sql::latest(&conn, 10).unwrap().len(), 1);
    }

    #[tokio::test]
    async fn thread_handle_writes_and_reads() {
        let db = Db::open_in_memory().await;
        assert!(db.is_enabled());
        let (a, b) = (db.next_id(), db.next_id());
        assert_eq!((a, b), (1, 2));
        db.insert(sample(a, 1_000, 1));
        db.insert(sample(b, 2_000, 2));
        // Jobs run in order: the reads see the writes.
        let rows = db.recent_public(10).await.unwrap();
        assert_eq!(rows.iter().map(|r| r.id).collect::<Vec<_>>(), [2, 1]);
        assert_eq!(db.remove(2).await, Some(Some(2)));
        assert_eq!(db.remove(2).await, Some(None));
        db.delete_guild(1);
        assert_eq!(db.latest(10).await, Some(vec![]));
        db.insert(sample(db.next_id(), 10, 3));
        assert_eq!(db.purge(11).await, Some(1));
    }

    #[tokio::test]
    async fn open_failure_falls_back_to_memory() {
        let dir = std::env::temp_dir().join(format!(
            "davinci-fm-db-missing-{}-{:x}",
            std::process::id(),
            crate::i18n::random()
        ));
        // The directory does not exist (like a missing /data volume).
        let db = Db::open(&dir.join("sub").join("davinci.db")).await;
        assert!(!db.is_enabled());
        // Everything is a no-op, nothing blocks, ids still count up for the board.
        db.insert(sample(1, 1, 1));
        db.unpublish_guild(1);
        db.delete_guild(1);
        db.delete_guilds_except(HashSet::new());
        assert_eq!(db.recent_public(10).await, None);
        assert_eq!(db.latest(10).await, None);
        assert_eq!(db.remove(1).await, None);
        assert_eq!(db.purge(0).await, None);
        assert_eq!((db.next_id(), db.next_id()), (1, 2));
        assert!(!dir.exists());
    }

    #[tokio::test]
    async fn file_database_survives_reopen_in_wal_mode() {
        let dir = std::env::temp_dir().join(format!(
            "davinci-fm-db-{}-{:x}",
            std::process::id(),
            crate::i18n::random()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("davinci.db");
        {
            let db = Db::open(&path).await;
            assert!(db.is_enabled());
            let id = db.next_id();
            db.insert(sample(id, 1_000, 1));
            assert_eq!(db.latest(1).await.unwrap()[0].id, id);
        }
        let db = Db::open(&path).await;
        assert_eq!(db.next_id(), 2, "ids continue after a restart");
        assert_eq!(db.recent_public(10).await.unwrap().len(), 1);
        let mode = db
            .ask("mode", |c| {
                c.query_row("PRAGMA journal_mode", [], |r| r.get::<_, String>(0))
            })
            .await;
        assert_eq!(mode.as_deref(), Some("wal"));
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

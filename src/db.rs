use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use anyhow::{Context, Result};
use geo::LineString;
use geo_types::Coord;
use r2d2_sqlite::SqliteConnectionManager;
use rusqlite::{ToSql, params};
use serde::Serialize;
use time::{Date, Duration, OffsetDateTime};

use crate::date::YYYY_MM_DD;
use crate::filter::PropertyFilter;
use crate::tile::Tile;

/// The whole schema, as a new database is created. It's only ever run on an
/// empty file, so every statement is a plain `CREATE`.
///
/// To change the schema, change it here, and append a step to `MIGRATIONS`
/// which makes the same change to an existing database.
const SCHEMA: &str = "\
CREATE TABLE config (
      key   TEXT NOT NULL PRIMARY KEY
    , value TEXT NOT NULL
);

-- `properties` is JSONB, which needs less parsing than JSON text, so is
-- faster for unindexed lookups such as the property filters. Requires sqlite
-- 3.45.0+ (2024-01-15).
--
-- Two ways to spot a duplicate. `content_hash` is a hash of each activity's
-- points, to spot the same activity under another key (see
-- `dedup::content_hash`). `track_signature` is a summary of each recording,
-- to spot the same one after another program has re-exported it (see
-- `dedup::Signature`). It starts with the time of the first point, so the
-- index finds what started at the same moment. `content_hash` is NULL for
-- an activity with fewer than two distinct points, and `track_signature` for
-- one whose points have no times.
CREATE TABLE activities (
      id              INTEGER PRIMARY KEY
    , file            TEXT     NOT NULL
    , title           TEXT
    , start_time      TEXT
    , properties      BLOB     NOT NULL DEFAULT '{}'
    , created_at      TEXT
    , content_hash    TEXT
    , track_signature BLOB
);

CREATE UNIQUE INDEX activities_file ON activities (file);
CREATE INDEX activities_content_hash ON activities (content_hash);
CREATE INDEX activities_track_signature ON activities (track_signature);

-- WITHOUT ROWID keeps the rows themselves in the order of the primary key, so
-- the lines of a tile are beside each other, with the activity each is from.
-- An index on (z, x, y) would have to hold a second copy of `coords` to draw
-- a tile as quickly. `part` counts an activity's lines in one tile from 0.
CREATE TABLE activity_tiles (
      z           INTEGER NOT NULL
    , x           INTEGER NOT NULL
    , y           INTEGER NOT NULL
    , activity_id INTEGER NOT NULL
    , part        INTEGER NOT NULL
    , coords      BLOB    NOT NULL
    , PRIMARY KEY (z, x, y, activity_id, part)
) WITHOUT ROWID;

-- For removing an activity, and for showing the ones at a point.
CREATE INDEX activity_tiles_activity_id ON activity_tiles (activity_id);

-- Keys of activities which were not stored, because the same activity was
-- already stored under the key `duplicate_of`. `kind` is how the two were
-- matched (see `dedup::MatchKind`).
CREATE TABLE duplicate_activities (
      file         TEXT NOT NULL PRIMARY KEY
    , duplicate_of TEXT NOT NULL
    , kind         TEXT NOT NULL DEFAULT 'exact'
    , created_at   TEXT
);

CREATE INDEX duplicate_activities_duplicate_of ON duplicate_activities (duplicate_of);

-- Keys of activities which a fetch downloaded and found no track in (eg: an
-- indoor workout), so that later fetches don't download them again.
CREATE TABLE fetched_without_track (
    file TEXT NOT NULL PRIMARY KEY
);

-- The web page's layers, as saved for every visitor (see `layers`). The
-- first, at position 0, is drawn on top. Empty if none were ever saved.
CREATE TABLE saved_layers (
      position INTEGER NOT NULL PRIMARY KEY
    , id       TEXT    NOT NULL UNIQUE
    , name     TEXT    NOT NULL
    , filter   TEXT
    , color    TEXT
    , gradient TEXT
    , shown    INTEGER NOT NULL
);

-- One row, once the layers are first saved: the version of the saved list,
-- one more after each save.
CREATE TABLE saved_layers_version (
      id      INTEGER NOT NULL PRIMARY KEY CHECK (id = 1)
    , version INTEGER NOT NULL
);

-- One row per file which `induction import` has read, so that the next
-- import can tell whether the file has changed since, and `--prune` can
-- tell which activities came from a file which is gone. See `sync`.
--
-- `path` is the canonical path of the file. `key` is the `activities.file`
-- key of its first track (the path, or `strava:<id>`). `kept` is a JSON
-- array of the one-based numbers of the tracks which are stored or recorded
-- as duplicates. `mtime_ns` is NULL when the modification time can't be
-- trusted to show a later change.
CREATE TABLE import_files (
      path         TEXT    NOT NULL PRIMARY KEY
    , key          TEXT    NOT NULL
    , size         INTEGER NOT NULL
    , mtime_ns     INTEGER
    , sha256       BLOB    NOT NULL
    , join_row     TEXT
    , tracks       INTEGER NOT NULL
    , kept         TEXT    NOT NULL
    , failed       INTEGER NOT NULL DEFAULT 0
    , keep_virtual INTEGER NOT NULL DEFAULT 0
    , stored_at    TEXT
);
";

/// Marks a database as induction's, in SQLite's `application_id`. It spells
/// "INDU": the format released with induction 1.0, whose schema versions
/// count from 1.
const APPLICATION_ID: i32 = 0x494e_4455;

/// The marks of databases made by development builds before the first
/// release: "INDC" and "IND1". Their schema isn't brought forward: they're
/// refused, and the activity files are imported again.
///
/// Until 1.0 is released, a change to `SCHEMA` takes a new `APPLICATION_ID`,
/// and the one before it is added here. The version stays at 1.
const DEVELOPMENT_APPLICATION_IDS: [i32; 2] = [0x494e_4443, 0x494e_4431];

/// The schema version, in `PRAGMA user_version`, of a database made by the
/// first released `SCHEMA`.
const BASELINE_VERSION: usize = 1;

/// One step in bringing an existing database up to date: a name for the
/// log, and the change. Each runs in the same transaction as the others.
type Migration = (&'static str, fn(&rusqlite::Connection) -> Result<()>);

/// The changes made to `SCHEMA` since the baseline, in order. Step `n`
/// (counting from zero) takes a database from version `BASELINE_VERSION + n`
/// to the next, so the first step added takes version 1 to 2. Existing steps
/// are never reordered or edited: append.
///
/// A step which needs a VACUUM afterwards (eg: one which drops a lot of
/// data) has to ask for one here: it can't run inside the transaction, and
/// on a large database it takes a while, so it isn't done after every step.
const MIGRATIONS: &[Migration] = &[];

/// The schema version of a database which is up to date.
const SCHEMA_VERSION: usize = BASELINE_VERSION + MIGRATIONS.len();

pub struct Database {
    pool: r2d2::Pool<SqliteConnectionManager>,
    /// A connection which is only ever read from, to ask SQLite whether
    /// anything else has changed the database. See [`Database::data_version`].
    watcher: std::sync::Mutex<Option<r2d2::PooledConnection<SqliteConnectionManager>>>,
    /// For an in-memory database, how many times it was committed to. Its
    /// connections share one cache, so SQLite can't tell them apart.
    commits: Option<Arc<AtomicI64>>,
}

impl Database {
    pub fn new(path: &Path) -> Result<Self> {
        let manager = SqliteConnectionManager::file(path).with_init(|conn| {
            // In WAL mode this syncs at checkpoints only, not at each commit.
            // A power cut can lose the last commits, but it can't damage the
            // database, as OFF could.
            conn.pragma_update(None, "synchronous", "NORMAL")?;
            Ok(())
        });

        Self::from_connection(manager, None)
            .with_context(|| format!("can't use the database {}", path.display()))
    }

    pub fn memory() -> Result<Self> {
        let commits = Arc::new(AtomicI64::new(0));
        let counter = commits.clone();
        let manager = SqliteConnectionManager::memory().with_init(move |conn| {
            let counter = counter.clone();
            conn.commit_hook(Some(move || {
                counter.fetch_add(1, Ordering::SeqCst);
                // Go on with the commit
                false
            }))
        });
        Self::from_connection(manager, Some(commits))
    }

    fn from_connection(
        manager: SqliteConnectionManager,
        commits: Option<Arc<AtomicI64>>,
    ) -> Result<Self> {
        // Recent(ish) sqlite features we rely on:
        //   - JSON extraction with `->>` (3.38.0 released 2022)
        //   - JSONB support (3.45.0 released 2024)
        if rusqlite::version_number() < 3_045_000 {
            anyhow::bail!(
                "insufficient sqlite3 version {}, need >= 3.45.0",
                rusqlite::version()
            );
        }

        // Open one connection by hand first. If the pool is asked to open a
        // database that can't be opened, it keeps retrying for 30 seconds
        // before it gives up.
        Self::check_connection(&manager)?;

        let pool = r2d2::Pool::new(manager)?;
        let mut conn = pool.get()?;

        // Before anything is changed, down to the journal mode: is this a
        // database to work on at all?
        check_ownership(&read_ownership(&conn)?)?;

        // Another process can be starting on the same database, and SQLite
        // doesn't wait out the busy timeout for everything done here: not
        // for the change of journal mode, nor for a VACUUM. Every step can
        // be done again, so try again for a while before giving up.
        retry_while_busy(|| {
            // We support concurrent writes during imports. Ensure DB is in
            // WAL mode to avoid locking errors
            let mode: String = conn.pragma_query_value(None, "journal_mode", |r| r.get(0))?;
            if !mode.eq_ignore_ascii_case("wal") && !mode.eq_ignore_ascii_case("memory") {
                conn.pragma_update(None, "journal_mode", "WAL")?;
            }

            apply_schema(&mut conn)?;

            // Load config to ensure defaults are saved
            let config = Config::load_from(&conn)?;
            config.save(&mut conn)
        })?;
        drop(conn);

        Ok(Database {
            pool,
            watcher: Default::default(),
            commits,
        })
    }

    /// A number which is different after anything has been committed to the
    /// database, by this process or another.
    ///
    /// For keeping the answer to a slow query until the data changes. It
    /// costs no more than a look at the file's header.
    pub fn data_version(&self) -> Result<i64> {
        if let Some(commits) = &self.commits {
            return Ok(commits.load(Ordering::SeqCst));
        }
        let mut watcher = self.watcher.lock().unwrap_or_else(|err| err.into_inner());
        // `PRAGMA data_version` only counts what other connections commit,
        // so this one is kept out of the pool and never written with.
        let conn = match watcher.take() {
            Some(conn) => conn,
            None => self.pool.get()?,
        };
        let version = conn.pragma_query_value(None, "data_version", |r| r.get(0))?;
        *watcher = Some(conn);
        Ok(version)
    }

    fn check_connection(manager: &SqliteConnectionManager) -> Result<()> {
        use r2d2::ManageConnection;

        let conn = manager.connect()?;
        // Opening is lazy, so read something to find out now whether this is
        // a database at all.
        conn.query_row("SELECT count(*) FROM sqlite_master", [], |_| Ok(()))?;
        Ok(())
    }

    /// Open an existing database, fail if it doesn't exist
    pub fn open(path: &Path) -> Result<Self> {
        if !path.exists() {
            anyhow::bail!("database does not exist: {}", path.display());
        }

        Self::new(path)
    }

    pub fn reset_activities(&self) -> Result<()> {
        let mut conn = self.connection()?;

        // All five or none: stopped part way, this would leave tiles with
        // no activity, or records of files whose activities are gone.
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute_batch(
            "DELETE FROM activities; \
             DELETE FROM activity_tiles; \
             DELETE FROM duplicate_activities; \
             DELETE FROM fetched_without_track; \
             DELETE FROM import_files;",
        )?;
        tx.commit()?;

        conn.execute_batch("VACUUM;")?;
        tracing::info!("database reset");

        Ok(())
    }

    /// After activities were stored one by one (a fetch or an upload): have
    /// SQLite work out the statistics its query planner goes by, for any
    /// table which has none, or which has grown or shrunk a lot since. Most
    /// times there is nothing to do. What was stored stands either way, so a
    /// failure is only logged.
    pub fn refresh_statistics(&self) {
        // 0x10000: every table, not only the ones this connection has read.
        // 0x00002: run ANALYZE where it's needed.
        if let Err(err) = self
            .connection()
            .and_then(|conn| Ok(conn.execute_batch("PRAGMA optimize = 0x10002;")?))
        {
            tracing::warn!("failed to update the database's statistics: {err:?}");
        }
    }

    pub fn load_config(&self) -> Result<Config> {
        let conn = self.connection()?;
        Config::load_from(&conn)
    }

    /// Set one configuration key to `value`, as it's written on the command
    /// line, or back to its default with `None`. See [`Config::set`] for the
    /// keys and what each takes. Returns the configuration as it's saved.
    ///
    /// `zoom_levels` and `tile_extent` are how the stored tile data was
    /// made, so they can only change while there is none. The check and the
    /// change are one transaction, so an import can't start in between.
    pub fn set_config(&self, key: &str, value: Option<&str>) -> Result<Config> {
        let mut conn = self.connection()?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut config = Config::load_from(&tx)?;
        let before = config.get(key)?;

        match value {
            Some(value) => config.set(key, value)?,
            None => config.unset(key)?,
        }

        if config_key_is_baked_in(key) && config.get(key)? != before {
            let stored: i64 = tx.query_row(
                "SELECT (SELECT count(*) FROM activities) + (SELECT count(*) FROM activity_tiles)",
                [],
                |row| row.get(0),
            )?;
            if stored > 0 {
                anyhow::bail!(
                    "{key} can't change while the database holds activities: their tile data \
                     was stored with the {key} it has now, and the two must match. Set it in \
                     a new database (eg: `induction --db new.sqlite3 config set {key} ...`) \
                     before importing into it"
                );
            }
        }

        config.save_in(&tx)?;
        tx.commit()?;
        Ok(config)
    }

    pub fn save_config(&self, config: &Config) -> Result<()> {
        let mut conn = self.connection()?;
        config.save(&mut conn)
    }

    pub fn connection(&self) -> Result<r2d2::PooledConnection<SqliteConnectionManager>> {
        let conn = self.pool.get()?;
        Ok(conn)
    }
}

/// The condition which keeps the rows of `activity_tiles` that `filter`
/// selects, and the join it needs. The filter's parameters go after those
/// already in `params`.
fn tile_filter<'a>(
    filter: &'a ActivityFilter,
    params: &mut Vec<&'a dyn ToSql>,
) -> (String, &'static str) {
    if filter.is_empty() {
        (String::from("true"), "")
    } else {
        (
            filter.to_query(params),
            "JOIN activities ON activities.id = activity_tiles.activity_id ",
        )
    }
}

/// How long to keep trying to set a database up while another process has
/// it locked.
const BUSY_RETRY: std::time::Duration = std::time::Duration::from_secs(20);

fn is_busy(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        matches!(
            cause.downcast_ref::<rusqlite::Error>(),
            Some(rusqlite::Error::SqliteFailure(failure, _))
                if matches!(
                    failure.code,
                    rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
                )
        )
    })
}

/// Run `step` until it works, fails for a reason other than the database
/// being locked, or `BUSY_RETRY` has passed. `step` must be safe to run again
/// after it failed part way.
fn retry_while_busy<T>(mut step: impl FnMut() -> Result<T>) -> Result<T> {
    let started = std::time::Instant::now();
    let mut wait = std::time::Duration::from_millis(10);
    loop {
        match step() {
            Err(err) if is_busy(&err) && started.elapsed() < BUSY_RETRY => {
                tracing::trace!("database is locked by another process, trying again");
                std::thread::sleep(wait);
                wait = (wait * 2).min(std::time::Duration::from_millis(250));
            }
            result => return result,
        }
    }
}

/// What says whose a database is, as it is at one moment. Read one after
/// the other, another process which is setting the database up can change
/// these in between.
struct Ownership {
    application_id: i32,
    version: usize,
    /// How many tables, indexes, and so on there are.
    objects: i64,
    /// Whether it has both `activities` and `activity_tiles`, as a database
    /// made by hotpot, the program induction grew out of, does.
    hotpot_tables: bool,
}

fn read_ownership(conn: &rusqlite::Connection) -> Result<Ownership> {
    Ok(conn.query_row(
        "SELECT a.application_id, v.user_version, \
                (SELECT count(*) FROM sqlite_master), \
                (SELECT count(*) FROM sqlite_master \
                 WHERE type = 'table' AND name IN ('activities', 'activity_tiles')) = 2 \
         FROM pragma_application_id AS a, pragma_user_version AS v",
        [],
        |row| {
            Ok(Ownership {
                application_id: row.get(0)?,
                version: row.get(1)?,
                objects: row.get(2)?,
                hotpot_tables: row.get(3)?,
            })
        },
    )?)
}

/// Whether this database is one to work on: induction's own, at a schema
/// version this build knows, or an empty file to make into one. Anything
/// else is refused before it's changed in any way.
fn check_ownership(owner: &Ownership) -> Result<()> {
    let Ownership {
        application_id,
        version,
        objects,
        hotpot_tables,
    } = *owner;

    if application_id == APPLICATION_ID {
        if version > SCHEMA_VERSION {
            anyhow::bail!(
                "this database was written by a newer induction (schema {version}, and this \
                 one knows up to {SCHEMA_VERSION})"
            );
        }
        // Every induction which marks a database also sets its version, in
        // the same transaction, so something else has changed this one.
        if version < BASELINE_VERSION {
            anyhow::bail!(
                "this database has no usable schema version ({version}), and isn't opened. \
                 Import the activity files again into a new database"
            );
        }
        return Ok(());
    }

    if DEVELOPMENT_APPLICATION_IDS.contains(&application_id) {
        anyhow::bail!(
            "this database was made by a development build of induction from before its \
             first release, and isn't opened. Import the activity files again into a new \
             database"
        );
    }

    if application_id != 0 {
        anyhow::bail!("this is not an induction database (application id {application_id:#x})");
    }

    // No mark, and nothing in it: a new database.
    if objects == 0 {
        return Ok(());
    }

    if hotpot_tables {
        anyhow::bail!(
            "this looks like a hotpot database, which induction doesn't open. Import the \
             activity files again into a new induction database"
        );
    }

    anyhow::bail!("this is not an induction database: it holds something else")
}

fn apply_schema(conn: &mut rusqlite::Connection) -> Result<()> {
    // Take the write lock before reading anything. Started as a read, the
    // transaction fails with "database is locked" at its first write if
    // another process has written since, which is what two processes
    // starting on a new database at once do to each other.
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;

    let owner = read_ownership(&tx)?;
    check_ownership(&owner)?;

    if owner.application_id != APPLICATION_ID {
        // An empty file: create everything at once.
        tx.execute_batch(SCHEMA)?;
        tx.pragma_update(None, "application_id", APPLICATION_ID)?;
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        tx.commit()?;
        return Ok(());
    }

    let version = owner.version;
    if version == SCHEMA_VERSION {
        return Ok(());
    }

    for (name, migrate) in &MIGRATIONS[version - BASELINE_VERSION..] {
        tracing::info!("applying migration: `{name}`");
        migrate(&tx)?;
    }
    tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    tx.commit()?;
    Ok(())
}

const DEFAULT_TILE_EXTENT: u32 = 2048;
const DEFAULT_ZOOM_LEVELS: [u8; 5] = [2, 6, 10, 14, 16];
const DEFAULT_TRIM_DIST: f64 = 0.0;

pub use crate::mask::{ActivityMask, MaskArea};

#[derive(Debug)]
pub struct Config {
    /// Zoom levels that we store activity tiles for.
    pub zoom_levels: Vec<u8>,
    /// Width of the stored tiles, in pixels.
    pub tile_extent: u32,
    /// Distance to trim start/end of activities, in meters.
    pub trim_dist: f64,
    /// Areas to hide activity data.
    pub activity_mask: Vec<ActivityMask>,
    /// Never fetch activities occurring before this date.
    pub fetch_cutoff: Option<Date>,
    /// Also skip an activity which isn't a point for point copy of one
    /// already stored, but is the same recording by `dedup::Signature`.
    pub fuzzy_duplicates: bool,
}

/// Every key of the `config` table, in the order `config list` shows them.
pub const CONFIG_KEYS: [&str; 6] = [
    "zoom_levels",
    "tile_extent",
    "trim_dist",
    "fuzzy_duplicates",
    "fetch_cutoff",
    "activity_masks",
];

/// Whether a key is part of how the stored tile data was made.
pub fn config_key_is_baked_in(key: &str) -> bool {
    matches!(key, "zoom_levels" | "tile_extent")
}

/// The smallest `tile_extent` which `config set` takes: the widest tile the
/// web server draws (`@2x`). A tile is never drawn wider than the extent.
const MIN_SET_TILE_EXTENT: u32 = 1024;

const MASKS_ELSEWHERE: &str =
    "activity_masks is changed with `induction mask` (see `induction mask --help`)";

fn unknown_config_key(key: &str) -> anyhow::Error {
    anyhow::anyhow!(
        "there is no configuration key {key:?}. The keys are {}",
        CONFIG_KEYS.join(", ")
    )
}

/// How many zoom levels past the deepest stored one tiles are drawn for.
/// Each level halves the stored units a tile covers, so at 4 a tile of the
/// default 2048 unit extent covers 128 of them.
pub const OVERZOOM_LEVELS: u8 = 4;

/// The longest a fetch can look back, in days: 100 years, so longer than
/// anyone has recorded tracks.
pub const MAX_FETCH_LOOKBACK_DAYS: u32 = 36500;

/// How far back a fetch looks, in days, from what was asked for: a number of
/// days, or `all`.
pub fn parse_fetch_lookback(text: &str) -> Result<u32, String> {
    if text == "all" {
        return Ok(MAX_FETCH_LOOKBACK_DAYS);
    }
    text.parse()
        .ok()
        .filter(|days| (1..=MAX_FETCH_LOOKBACK_DAYS).contains(days))
        .ok_or_else(|| format!("lookback must be from 1 to {MAX_FETCH_LOOKBACK_DAYS} days, or all"))
}

impl Config {
    /// Earliest date a fetch should look at: `lookback_days` ago, but never
    /// before `fetch_cutoff`.
    pub fn fetch_window_start(&self, lookback_days: u32) -> Date {
        // More days than this, and the subtraction can leave the range of
        // dates there are, which is a panic.
        let lookback_days = lookback_days.min(MAX_FETCH_LOOKBACK_DAYS);
        let start = OffsetDateTime::now_utc().date() - Duration::days(lookback_days.into());
        self.fetch_cutoff.map_or(start, |cutoff| cutoff.max(start))
    }

    fn load_from(conn: &rusqlite::Connection) -> Result<Self> {
        let mut cfg = Config::default();

        let mut stmt = conn.prepare("SELECT key, value FROM config")?;
        let mut rows = stmt.query([])?;

        while let Some(row) = rows.next()? {
            let key: String = row.get(0)?;
            let value: String = row.get(1)?;

            match key.as_str() {
                "zoom_levels" => cfg.zoom_levels = serde_json::from_str(&value)?,
                "tile_extent" => cfg.tile_extent = value.parse()?,
                "trim_dist" => cfg.trim_dist = value.parse()?,
                "activity_masks" => {
                    cfg.activity_mask = serde_json::from_str(&value)
                        .map_err(|e| anyhow::anyhow!("config: activity_masks: {e}"))?;
                }
                "fuzzy_duplicates" => cfg.fuzzy_duplicates = value.parse()?,
                "fetch_cutoff" => {
                    cfg.fetch_cutoff = Some(Date::parse(&value, YYYY_MM_DD)?);
                }
                key => tracing::warn!("Ignoring unknown config key: {}", key),
            }
        }

        cfg.validate()?;
        Ok(cfg)
    }

    /// Reject values which the renderer can't work with. These come from the
    /// `config` table, which people edit by hand.
    fn validate(&self) -> Result<()> {
        let Some(max_zoom) = self.zoom_levels.iter().max() else {
            anyhow::bail!("config: zoom_levels is empty");
        };

        // `source_level` takes the first stored zoom at or past the one
        // asked for, so the list must go up.
        if !self.zoom_levels.is_sorted_by(|a, b| a < b) {
            anyhow::bail!(
                "config: zoom_levels {:?} must go up, with no level twice",
                self.zoom_levels
            );
        }

        // Tiles are drawn smaller by shifting the stored coordinates.
        if !self.tile_extent.is_power_of_two() {
            anyhow::bail!(
                "config: tile_extent {} is not a power of two",
                self.tile_extent
            );
        }

        if !self.trim_dist.is_finite() || self.trim_dist < 0.0 {
            anyhow::bail!(
                "config: trim_dist {} is not a distance of 0 meters or more",
                self.trim_dist
            );
        }

        // Pixel positions at the deepest stored zoom are computed as u32.
        let fits = 1u32
            .checked_shl(u32::from(*max_zoom))
            .and_then(|tiles| tiles.checked_mul(self.tile_extent))
            .is_some();
        if self.tile_extent == 0 || !fits {
            anyhow::bail!(
                "config: tile_extent {} is not usable with zoom level {}",
                self.tile_extent,
                max_zoom
            );
        }

        // A polygon the renderer can't trust would hide nothing, silently.
        for mask in &self.activity_mask {
            mask.validate()
                .map_err(|e| anyhow::anyhow!("config: {e}"))?;
        }

        Ok(())
    }

    fn save(&self, conn: &mut rusqlite::Connection) -> Result<()> {
        // All of it or none, and one wait for the write lock.
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        self.save_in(&tx)?;
        tx.commit()?;
        Ok(())
    }

    fn save_in(&self, tx: &rusqlite::Connection) -> Result<()> {
        let zoom_levels = serde_json::to_string(&self.zoom_levels)?;
        let activity_masks = serde_json::to_string(&self.activity_mask)?;

        let mut stmt = tx.prepare(
            // A value which is already there isn't written again. Every
            // command saves the config as it opens the database, and a
            // commit makes open pages draw the map again.
            "\
            INSERT INTO config (key, value) VALUES (?, ?) \
            ON CONFLICT (key) DO UPDATE SET value = excluded.value \
            WHERE value IS NOT excluded.value",
        )?;
        stmt.execute(params!["zoom_levels", &zoom_levels])?;
        stmt.execute(params!["tile_extent", &self.tile_extent])?;
        stmt.execute(params!["trim_dist", &self.trim_dist])?;
        stmt.execute(params!["activity_masks", &activity_masks])?;
        stmt.execute(params![
            "fuzzy_duplicates",
            self.fuzzy_duplicates.to_string()
        ])?;
        match self.fetch_cutoff {
            Some(cutoff) => {
                stmt.execute(params!["fetch_cutoff", cutoff.format(YYYY_MM_DD)?])?;
            }
            None => {
                tx.execute("DELETE FROM config WHERE key = 'fetch_cutoff'", [])?;
            }
        }
        Ok(())
    }

    /// The value of a key, as `config get` prints it and the `config` table
    /// holds it. An unset `fetch_cutoff` is an empty string.
    pub fn get(&self, key: &str) -> Result<String> {
        Ok(match key {
            "zoom_levels" => serde_json::to_string(&self.zoom_levels)?,
            "tile_extent" => self.tile_extent.to_string(),
            "trim_dist" => self.trim_dist.to_string(),
            "fuzzy_duplicates" => self.fuzzy_duplicates.to_string(),
            "fetch_cutoff" => match self.fetch_cutoff {
                Some(cutoff) => cutoff.format(YYYY_MM_DD)?,
                None => String::new(),
            },
            "activity_masks" => serde_json::to_string(&self.activity_mask)?,
            _ => return Err(unknown_config_key(key)),
        })
    }

    /// Whether a key has its default value.
    pub fn is_default(&self, key: &str) -> Result<bool> {
        Ok(self.get(key)? == Config::default().get(key)?)
    }

    /// Set a key from its value as it's written on the command line:
    ///
    /// - `zoom_levels`: zoom levels, as a JSON array or separated by commas
    ///   (eg: `2,6,10,14,16`). Stored in order, each once.
    /// - `tile_extent`: a power of two from 1024 (the widest tile the web
    ///   server draws) up.
    /// - `trim_dist`: meters, 0 or more.
    /// - `fuzzy_duplicates`: `true` or `false`.
    /// - `fetch_cutoff`: a date, as YYYY-MM-DD.
    ///
    /// `activity_masks` is changed with `induction mask`, not here. The
    /// result is checked as one read from the database is.
    pub fn set(&mut self, key: &str, value: &str) -> Result<()> {
        let value = value.trim();
        match key {
            "zoom_levels" => {
                let mut levels = value
                    .trim_start_matches('[')
                    .trim_end_matches(']')
                    .split(',')
                    .map(|level| {
                        level.trim().parse::<u8>().map_err(|_| {
                            anyhow::anyhow!("zoom_levels: {level:?} is not a zoom level")
                        })
                    })
                    .collect::<Result<Vec<_>>>()?;
                levels.sort_unstable();
                levels.dedup();
                self.zoom_levels = levels;
            }
            "tile_extent" => {
                let extent: u32 = value
                    .parse()
                    .map_err(|_| anyhow::anyhow!("tile_extent: {value:?} is not a number"))?;
                if extent < MIN_SET_TILE_EXTENT {
                    anyhow::bail!(
                        "tile_extent must be at least {MIN_SET_TILE_EXTENT}, as the web server \
                         draws tiles up to that wide"
                    );
                }
                self.tile_extent = extent;
            }
            "trim_dist" => {
                self.trim_dist = value
                    .parse()
                    .map_err(|_| anyhow::anyhow!("trim_dist: {value:?} is not a number"))?;
            }
            "fuzzy_duplicates" => {
                self.fuzzy_duplicates = value.parse().map_err(|_| {
                    anyhow::anyhow!("fuzzy_duplicates: {value:?} is not true or false")
                })?;
            }
            "fetch_cutoff" => {
                let cutoff = Date::parse(value, YYYY_MM_DD).map_err(|_| {
                    anyhow::anyhow!("fetch_cutoff: {value:?} is not a date as YYYY-MM-DD")
                })?;
                self.fetch_cutoff = Some(cutoff);
            }
            "activity_masks" => anyhow::bail!(MASKS_ELSEWHERE),
            _ => return Err(unknown_config_key(key)),
        }
        self.validate()
    }

    /// Set a key back to its default.
    pub fn unset(&mut self, key: &str) -> Result<()> {
        let default = Config::default();
        match key {
            "zoom_levels" => self.zoom_levels = default.zoom_levels,
            "tile_extent" => self.tile_extent = default.tile_extent,
            "trim_dist" => self.trim_dist = default.trim_dist,
            "fuzzy_duplicates" => self.fuzzy_duplicates = default.fuzzy_duplicates,
            "fetch_cutoff" => self.fetch_cutoff = default.fetch_cutoff,
            "activity_masks" => anyhow::bail!(MASKS_ELSEWHERE),
            _ => return Err(unknown_config_key(key)),
        }
        self.validate()
    }

    /// The deepest zoom level activity tiles are stored for.
    pub fn max_stored_zoom(&self) -> u8 {
        // `validate` refuses an empty list.
        self.zoom_levels.iter().max().copied().unwrap_or(0)
    }

    /// The deepest zoom level a tile is drawn for. Past the deepest stored
    /// zoom, tiles are drawn from that zoom's lines, for `OVERZOOM_LEVELS`
    /// more levels. The tile endpoint and the web page both go by this.
    pub fn max_tile_zoom(&self) -> u8 {
        // A tile number past zoom 31 doesn't fit in a `u32`.
        self.max_stored_zoom()
            .saturating_add(OVERZOOM_LEVELS)
            .min(31)
    }

    /// The deepest zoom level a tile is drawn for on a 256 pixel grid
    /// (`grid=256`), one more than [`Config::max_tile_zoom`]. A 256 pixel
    /// tile one zoom deeper shows the ground at the same resolution as a
    /// quarter of a 512 pixel tile, so it's no more detailed than what the
    /// web page gets at `max_tile_zoom`. This is the deepest any tile goes.
    pub fn max_tile_zoom_256(&self) -> u8 {
        self.max_tile_zoom().saturating_add(1).min(31)
    }

    pub fn source_level(&self, target_zoom: u8) -> Option<u8> {
        for z in &self.zoom_levels {
            if *z >= target_zoom {
                return Some(*z);
            }
        }
        None
    }
}

impl Default for Config {
    fn default() -> Self {
        Config {
            zoom_levels: DEFAULT_ZOOM_LEVELS.to_vec(),
            tile_extent: DEFAULT_TILE_EXTENT,
            trim_dist: DEFAULT_TRIM_DIST,
            activity_mask: vec![],
            fetch_cutoff: None,
            fuzzy_duplicates: true,
        }
    }
}

pub fn encode_line(line: &LineString<f64>) -> Result<Vec<u8>> {
    let mut w = Vec::with_capacity(line.0.len() * 2 * size_of::<u16>());
    for pt in line.coords() {
        w.extend_from_slice(&(pt.x as u16).to_le_bytes());
        w.extend_from_slice(&(pt.y as u16).to_le_bytes());
    }
    Ok(w)
}

pub fn decode_line(bytes: &[u8]) -> impl Iterator<Item = Coord<u32>> + '_ {
    bytes
        .as_chunks::<{ size_of::<u16>() * 2 }>()
        .0
        .iter()
        .map(|c| Coord {
            x: u16::from_le_bytes([c[0], c[1]]) as u32,
            y: u16::from_le_bytes([c[2], c[3]]) as u32,
        })
}

#[derive(Serialize)]
pub struct PropertyStats {
    pub count: usize,
    pub types: Vec<String>,
}

/// One distinct value of a property, and how many activities have it.
#[derive(Debug, PartialEq, Serialize)]
pub struct PropertyValue {
    pub value: serde_json::Value,
    pub count: usize,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct PropertyValues {
    pub values: Vec<PropertyValue>,
    /// How many distinct values the property has, returned or not.
    pub distinct: usize,
}

/// What one property holds, across every activity: its most common values
/// if it has text or boolean values, and its range if it has numbers.
#[derive(Debug, Default, PartialEq, Serialize)]
pub struct PropertySummary {
    /// The most common text and boolean values, most common first.
    pub values: Vec<PropertyValue>,
    /// How many distinct text and boolean values there are.
    pub distinct: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
}

#[derive(Default)]
pub struct ActivityFilter {
    before: Option<OffsetDateTime>,
    after: Option<OffsetDateTime>,
    props: Option<PropertyFilter>,
}

impl ActivityFilter {
    /// Activities which started before one date and on or after another,
    /// each the start of its day in UTC.
    pub fn new(before: Option<Date>, after: Option<Date>, props: Option<PropertyFilter>) -> Self {
        let midnight = |date: Date| date.midnight().assume_utc();
        Self::between(before.map(midnight), after.map(midnight), props)
    }

    /// As [`ActivityFilter::new`], between two times. They must be in UTC,
    /// as `date::try_parse_time` gives them: start times are stored in UTC
    /// and compared as text.
    pub fn between(
        before: Option<OffsetDateTime>,
        after: Option<OffsetDateTime>,
        props: Option<PropertyFilter>,
    ) -> Self {
        debug_assert!(before.iter().chain(&after).all(|t| t.offset().is_utc()));
        Self {
            props,
            before,
            after,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.before.is_none() && self.after.is_none() && self.props.is_none()
    }

    pub fn to_query<'a>(&'a self, params: &mut Vec<&'a dyn ToSql>) -> String {
        let mut clauses = String::from("true");

        if let Some(ref before) = self.before {
            clauses.push_str(" AND start_time < ?");
            params.push(before);
        }

        if let Some(ref after) = self.after {
            clauses.push_str(" AND start_time >= ?");
            params.push(after);
        }

        if let Some(ref props) = self.props {
            let (prop_sql, prop_params) = props.to_sql();

            clauses.push_str(" AND ");
            clauses.push_str(&prop_sql);
            params.extend(prop_params);
        }

        clauses
    }
}

#[derive(Debug, serde::Serialize)]
pub struct ActivityInfo {
    file_name: String,
    title: Option<String>,
    #[serde(with = "time::serde::rfc3339::option")]
    start_time: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339::option")]
    created_at: Option<OffsetDateTime>,
    properties: serde_json::Map<String, serde_json::Value>,
    tile_count: usize,
}

/// A key which was not imported, and the activity it's a copy of.
#[derive(Debug, serde::Serialize)]
pub struct DuplicateInfo {
    pub file_name: String,
    pub duplicate_of: String,
    /// How the two were matched: `exact` for the same points, `fuzzy` for the
    /// same recording with slightly different points.
    pub kind: String,
    #[serde(with = "time::serde::rfc3339::option")]
    pub created_at: Option<OffsetDateTime>,
    /// Title and start time of the activity which was kept.
    pub title: Option<String>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub start_time: Option<OffsetDateTime>,
}

impl Database {
    pub fn activity_count(&self, filter: &ActivityFilter) -> Result<usize, anyhow::Error> {
        let mut params = vec![];

        let count = self.connection()?.query_row(
            &format!(
                "SELECT count(*) FROM activities WHERE {};",
                filter.to_query(&mut params)
            ),
            &params[..],
            |row| row.get(0),
        )?;
        Ok(count)
    }

    /// The box which holds every activity `filter` selects, as `[west,
    /// south, east, north]` in degrees, or `None` if it selects nothing
    /// which was stored at `zoom`.
    ///
    /// The box is made of whole tiles at `zoom`, so it's a little larger
    /// than the activities: by up to one tile on each side. Tracks which
    /// cross the antimeridian give a box which spans the world.
    ///
    /// What the masks of `config` hide doesn't count. The box would
    /// otherwise say where a hidden place is, to within a tile.
    pub fn activity_bounds(
        &self,
        filter: &ActivityFilter,
        zoom: u8,
        config: &Config,
    ) -> Result<Option<[f64; 4]>> {
        let tiles = if config.activity_mask.is_empty() {
            self.stored_tile_bounds(filter, zoom)?
        } else {
            self.visible_tile_bounds(filter, zoom, config)?
        };
        let Some([xmin, xmax, ymin, ymax]) = tiles else {
            return Ok(None);
        };

        let num_tiles = 2f64.powi(zoom.into());
        let lon = |x: f64| (x / num_tiles * 360.0 - 180.0).clamp(-180.0, 180.0);
        let lat = |y: f64| {
            (std::f64::consts::PI * (1.0 - 2.0 * y / num_tiles))
                .sinh()
                .atan()
                .to_degrees()
        };
        Ok(Some([
            lon(xmin.into()),
            lat(f64::from(ymax) + 1.0),
            lon(f64::from(xmax) + 1.0),
            lat(ymin.into()),
        ]))
    }

    /// The first and last column and row of the stored tiles at `zoom`, as
    /// `[xmin, xmax, ymin, ymax]`.
    fn stored_tile_bounds(&self, filter: &ActivityFilter, zoom: u8) -> Result<Option<[u32; 4]>> {
        let mut params: Vec<&dyn ToSql> = vec![&zoom];
        let (expr, join) = tile_filter(filter, &mut params);

        let (xmin, xmax, ymin, ymax): (Option<u32>, Option<u32>, Option<u32>, Option<u32>) =
            self.connection()?.query_row(
                &format!(
                    "SELECT min(x), max(x), min(y), max(y) \
                     FROM activity_tiles {join}\
                     WHERE z = ? AND {expr};"
                ),
                &params[..],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )?;
        Ok((|| Some([xmin?, xmax?, ymin?, ymax?]))())
    }

    /// As [`Database::stored_tile_bounds`], of the tiles which have a line
    /// left to see once the masks are applied.
    fn visible_tile_bounds(
        &self,
        filter: &ActivityFilter,
        zoom: u8,
        config: &Config,
    ) -> Result<Option<[u32; 4]>> {
        let conn = self.connection()?;

        let mut params: Vec<&dyn ToSql> = vec![&zoom];
        let (expr, join) = tile_filter(filter, &mut params);
        let mut tiles = conn.prepare(&format!(
            "SELECT DISTINCT x, y FROM activity_tiles {join}WHERE z = ? AND {expr};"
        ))?;
        let mut tiles = tiles.query(&params[..])?;

        let mut bounds: Option<[u32; 4]> = None;
        while let Some(row) = tiles.next()? {
            let (x, y): (u32, u32) = (row.get(0)?, row.get(1)?);
            // Most tiles are within the box so far, and can't change it.
            if bounds.is_some_and(|[xmin, xmax, ymin, ymax]| {
                (xmin..=xmax).contains(&x) && (ymin..=ymax).contains(&y)
            }) {
                continue;
            }

            let tile = Tile { x, y, z: zoom };
            let mask = tile.build_mask(&config.activity_mask, config.tile_extent as i32);
            if !mask.is_empty() {
                let mut params: Vec<&dyn ToSql> = vec![&zoom, &x, &y];
                let (expr, join) = tile_filter(filter, &mut params);
                let mut lines = conn.prepare_cached(&format!(
                    "SELECT coords FROM activity_tiles {join}\
                     WHERE z = ? AND x = ? AND y = ? AND {expr};"
                ))?;
                let mut lines = lines.query(&params[..])?;
                let mut visible = false;
                while let Some(row) = lines.next()? {
                    let coords: Vec<u8> = row.get(0)?;
                    if crate::inspect::is_any_visible(tile, &coords, config) {
                        visible = true;
                        break;
                    }
                }
                if !visible {
                    continue;
                }
            }

            bounds = Some(match bounds {
                None => [x, x, y, y],
                Some([xmin, xmax, ymin, ymax]) => {
                    [xmin.min(x), xmax.max(x), ymin.min(y), ymax.max(y)]
                }
            });
        }
        Ok(bounds)
    }

    pub fn activity_info(
        &self,
        filter: &ActivityFilter,
    ) -> Result<Vec<ActivityInfo>, anyhow::Error> {
        let mut params = vec![];
        let conn = self.connection()?;
        let mut stmt = conn.prepare(&format!(
            "
               SELECT
                   a.file,
                   a.title,
                   a.start_time,
                   JSON(a.properties) as properties,
                   a.created_at,
                   COALESCE(
                      COUNT(DISTINCT format('%d/%d/%d', z, x, y)),
                      0
                   ) as cnt_tiles
                FROM activities a
                LEFT JOIN activity_tiles t ON (a.id = t.activity_id)
                WHERE {}
                GROUP BY 1, 2, 3, 4, 5
                ORDER BY COALESCE(a.created_at, a.start_time, a.id) ASC
            ",
            filter.to_query(&mut params)
        ))?;

        let mut info = vec![];
        let mut rows = stmt.query(&params[..])?;
        while let Some(row) = rows.next()? {
            info.push(ActivityInfo {
                file_name: row.get(0)?,
                title: row.get(1)?,
                start_time: row.get(2)?,
                properties: serde_json::from_str(&row.get::<_, String>(3)?)
                    .context("activity `properties` is not a JSON object")?,
                created_at: row.get(4)?,
                tile_count: row.get(5)?,
            });
        }

        Ok(info)
    }

    /// Every key which was skipped as a duplicate, oldest first.
    pub fn duplicate_info(&self) -> Result<Vec<DuplicateInfo>> {
        let conn = self.connection()?;
        let mut stmt = conn.prepare(
            "SELECT d.file, d.duplicate_of, d.kind, d.created_at, a.title, a.start_time \
             FROM duplicate_activities d \
             LEFT JOIN activities a ON (a.file = d.duplicate_of) \
             ORDER BY d.created_at, d.file",
        )?;

        let info = stmt
            .query_map([], |row| {
                Ok(DuplicateInfo {
                    file_name: row.get(0)?,
                    duplicate_of: row.get(1)?,
                    kind: row.get(2)?,
                    created_at: row.get(3)?,
                    title: row.get(4)?,
                    start_time: row.get(5)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(info)
    }

    pub fn count_properties(&self) -> Result<HashMap<String, PropertyStats>> {
        let conn = self.connection()?;
        let mut stmt = conn.prepare(
            "SELECT
                p.key,
                COUNT(DISTINCT a.id),
                GROUP_CONCAT(DISTINCT
                    CASE p.type
                        WHEN 'text'    THEN 'string'
                        WHEN 'integer' THEN 'number'
                        WHEN 'real'    THEN 'number'
                        WHEN 'true'    THEN 'bool'
                        WHEN 'false'   THEN 'bool'
                    END
                )
            FROM activities a, json_each(a.properties) p
            -- exclude types that aren't currently useful for filtering
            WHERE p.type NOT IN ('null', 'object', 'array')
            GROUP BY 1;",
        )?;

        let mut properties = HashMap::new();

        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let count: usize = row.get(1)?;
            let types_raw: String = row.get(2)?;
            let mut types: Vec<_> = types_raw.split(',').map(String::from).collect();
            types.sort();
            properties.insert(row.get(0)?, PropertyStats { count, types });
        }

        Ok(properties)
    }

    /// The earliest and latest activity start times, or `None` if no
    /// activity has a start time.
    ///
    /// The comparison is the one the `before` and `after` filters make, so
    /// the range is the range of times those filters can tell apart.
    pub fn activity_date_range(&self) -> Result<Option<(OffsetDateTime, OffsetDateTime)>> {
        let range: (Option<OffsetDateTime>, Option<OffsetDateTime>) =
            self.connection()?.query_row(
                "SELECT MIN(start_time), MAX(start_time) FROM activities \
                 WHERE start_time IS NOT NULL;",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;

        Ok(match range {
            (Some(first), Some(last)) => Some((first, last)),
            _ => None,
        })
    }

    /// A summary of every property, for showing what there is to filter on:
    /// the `top` most common text and boolean values of each, and the range
    /// of its numbers.
    pub fn property_summaries(&self, top: usize) -> Result<HashMap<String, PropertySummary>> {
        let conn = self.connection()?;
        let mut summaries: HashMap<String, PropertySummary> = HashMap::new();

        // Most common first within each key, so the first `top` rows of a
        // key are the ones to keep.
        let mut stmt = conn.prepare(
            "SELECT p.key, p.type, p.atom, COUNT(*)
            FROM activities a, json_each(a.properties) p
            WHERE p.type IN ('text', 'true', 'false')
            GROUP BY 1, 2, 3
            ORDER BY 1, 4 DESC, 3;",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let summary = summaries.entry(row.get(0)?).or_default();
            summary.distinct += 1;
            if summary.values.len() < top {
                let value = match row.get::<_, String>(1)?.as_str() {
                    "true" => serde_json::Value::Bool(true),
                    "false" => serde_json::Value::Bool(false),
                    _ => row.get::<_, String>(2)?.into(),
                };
                summary.values.push(PropertyValue {
                    value,
                    count: row.get(3)?,
                });
            }
        }

        let mut stmt = conn.prepare(
            "SELECT p.key, MIN(p.atom), MAX(p.atom)
            FROM activities a, json_each(a.properties) p
            WHERE p.type IN ('integer', 'real')
            GROUP BY 1;",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let summary = summaries.entry(row.get(0)?).or_default();
            summary.min = row.get(1)?;
            summary.max = row.get(2)?;
        }

        Ok(summaries)
    }

    /// The distinct values of one property among the activities matching
    /// `filter`, most common first, and at most `limit` of them.
    pub fn property_values(
        &self,
        key: &str,
        filter: &ActivityFilter,
        limit: usize,
    ) -> Result<PropertyValues> {
        let fetch_limit = limit as i64;
        let mut params: Vec<&dyn ToSql> = vec![&key];
        let clauses = filter.to_query(&mut params);
        params.push(&fetch_limit);

        let conn = self.connection()?;
        let mut stmt = conn.prepare(&format!(
            "SELECT p.atom, p.type, COUNT(*),
              -- of the groups, before the limit
              COUNT(*) OVER ()
            FROM activities a, json_each(a.properties) p
            WHERE p.key = ?
              -- the same types `count_properties` leaves out
              AND p.type NOT IN ('null', 'object', 'array')
              AND {clauses}
            GROUP BY 1, 2
            ORDER BY 3 DESC, 1
            LIMIT ?;"
        ))?;

        let mut values = Vec::new();
        let mut distinct = 0;
        let mut rows = stmt.query(&params[..])?;
        while let Some(row) = rows.next()? {
            distinct = row.get(3)?;
            let value = match row.get::<_, String>(1)?.as_str() {
                "true" => serde_json::Value::Bool(true),
                "false" => serde_json::Value::Bool(false),
                "integer" => row.get::<_, i64>(0)?.into(),
                "real" => row.get::<_, f64>(0)?.into(),
                _ => row.get::<_, String>(0)?.into(),
            };
            values.push(PropertyValue {
                value,
                count: row.get(2)?,
            });
        }

        Ok(PropertyValues { values, distinct })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    #[test]
    fn test_fetch_window_start_is_limited() {
        let today = OffsetDateTime::now_utc().date();
        let mut config = Config::default();

        assert_eq!(config.fetch_window_start(0), today);
        assert_eq!(config.fetch_window_start(30), today - Duration::days(30));

        // Far enough back to leave the range of dates, without the limit.
        let earliest = today - Duration::days(MAX_FETCH_LOOKBACK_DAYS.into());
        assert_eq!(config.fetch_window_start(u32::MAX), earliest);
        assert_eq!(config.fetch_window_start(3_000_000), earliest);

        config.fetch_cutoff = Some(today - Duration::days(3));
        assert_eq!(
            config.fetch_window_start(u32::MAX),
            today - Duration::days(3)
        );
        assert_eq!(config.fetch_window_start(1), today - Duration::days(1));
    }

    fn insert(conn: &rusqlite::Connection, file: &str, properties: &Value) {
        conn.execute(
            "INSERT INTO activities (file, properties) VALUES (?, jsonb(?))",
            params![file, properties.to_string()],
        )
        .unwrap();
    }

    fn properties(conn: &rusqlite::Connection, file: &str) -> Value {
        let text: String = conn
            .query_row(
                "SELECT json(properties) FROM activities WHERE file = ?",
                params![file],
                |r| r.get(0),
            )
            .unwrap();
        serde_json::from_str(&text).unwrap()
    }

    /// Every row as stored, byte for byte.
    fn dump(conn: &rusqlite::Connection) -> Vec<(String, Vec<u8>)> {
        let mut stmt = conn
            .prepare("SELECT file, CAST(properties AS BLOB) FROM activities ORDER BY id")
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
    }

    fn version(conn: &rusqlite::Connection) -> usize {
        conn.pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn test_refresh_statistics_fills_in_what_is_missing() {
        // A file, as a fetch has: its connections don't share what they know.
        let dir = tempfile::tempdir().unwrap();
        let db = Database::new(&dir.path().join("test.sqlite3")).unwrap();
        for n in 0..3 {
            insert(
                &db.connection().unwrap(),
                &format!("garmin:{n}"),
                &json!({}),
            );
        }
        let analyzed = || -> i64 {
            let conn = db.connection().unwrap();
            let any: bool = conn
                .query_row(
                    "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE name = 'sqlite_stat1')",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            if !any {
                return 0;
            }
            conn.query_row(
                "SELECT count(*) FROM sqlite_stat1 WHERE tbl = 'activities'",
                [],
                |r| r.get(0),
            )
            .unwrap()
        };
        assert_eq!(analyzed(), 0);
        db.refresh_statistics();
        assert!(analyzed() > 0);

        // With nothing to do, nothing is written: an open page would take
        // a change to the database for new activities.
        let before = db.data_version().unwrap();
        db.refresh_statistics();
        assert_eq!(db.data_version().unwrap(), before);
    }

    #[test]
    fn test_new_database_is_at_the_current_version() {
        assert_eq!(BASELINE_VERSION, 1, "the baseline never changes");
        assert_eq!(&APPLICATION_ID.to_be_bytes(), b"INDU");
        assert_eq!(
            DEVELOPMENT_APPLICATION_IDS.map(|id| id.to_be_bytes()),
            [*b"INDC", *b"IND1"]
        );
        let db = Database::memory().unwrap();
        let conn = db.connection().unwrap();
        assert_eq!(version(&conn), SCHEMA_VERSION);
        assert_eq!(application_id(&conn), APPLICATION_ID);
    }

    /// Every table with its columns, and every index with what it covers,
    /// in a stable order.
    fn schema_shape(conn: &rusqlite::Connection) -> Vec<String> {
        let mut stmt = conn
            .prepare(
                "SELECT s.type, s.name, \
                        (SELECT group_concat(name || ' ' || type || ' ' || \"notnull\" || ' ' || \
                                             coalesce(dflt_value, '-') || ' ' || pk, ', ') \
                         FROM pragma_table_info(s.name)), \
                        (SELECT group_concat(name, ', ') FROM pragma_index_info(s.name)) \
                 FROM sqlite_schema AS s \
                 WHERE s.name NOT LIKE 'sqlite_%' \
                 ORDER BY s.type, s.name",
            )
            .unwrap();
        stmt.query_map([], |r| {
            let (kind, name): (String, String) = (r.get(0)?, r.get(1)?);
            let columns: Option<String> = r.get(if kind == "table" { 2 } else { 3 })?;
            Ok(format!("{kind} {name}: {}", columns.unwrap_or_default()))
        })
        .unwrap()
        .map(|r| r.unwrap())
        .collect()
    }

    #[test]
    fn test_new_database_has_the_whole_schema() {
        let db = Database::memory().unwrap();
        let shape = schema_shape(&db.connection().unwrap());
        let expected = [
            "index activities_content_hash: content_hash",
            "index activities_file: file",
            "index activities_track_signature: track_signature",
            "index activity_tiles_activity_id: activity_id",
            "index duplicate_activities_duplicate_of: duplicate_of",
            "table activities: id INTEGER 0 - 1, file TEXT 1 - 0, title TEXT 0 - 0, \
             start_time TEXT 0 - 0, properties BLOB 1 '{}' 0, created_at TEXT 0 - 0, \
             content_hash TEXT 0 - 0, track_signature BLOB 0 - 0",
            "table activity_tiles: z INTEGER 1 - 1, x INTEGER 1 - 2, y INTEGER 1 - 3, \
             activity_id INTEGER 1 - 4, part INTEGER 1 - 5, coords BLOB 1 - 0",
            "table config: key TEXT 1 - 1, value TEXT 1 - 0",
            "table duplicate_activities: file TEXT 1 - 1, duplicate_of TEXT 1 - 0, \
             kind TEXT 1 'exact' 0, created_at TEXT 0 - 0",
            "table fetched_without_track: file TEXT 1 - 1",
            "table import_files: path TEXT 1 - 1, key TEXT 1 - 0, size INTEGER 1 - 0, \
             mtime_ns INTEGER 0 - 0, sha256 BLOB 1 - 0, join_row TEXT 0 - 0, \
             tracks INTEGER 1 - 0, kept TEXT 1 - 0, failed INTEGER 1 0 0, \
             keep_virtual INTEGER 1 0 0, stored_at TEXT 0 - 0",
            "table saved_layers: position INTEGER 1 - 1, id TEXT 1 - 0, name TEXT 1 - 0, \
             filter TEXT 0 - 0, color TEXT 0 - 0, gradient TEXT 0 - 0, shown INTEGER 1 - 0",
            "table saved_layers_version: id INTEGER 1 - 1, version INTEGER 1 - 0",
        ];
        assert_eq!(shape, expected);
    }

    fn value_counts(values: &PropertyValues) -> Vec<(Value, usize)> {
        values
            .values
            .iter()
            .map(|v| (v.value.clone(), v.count))
            .collect()
    }

    #[test]
    fn test_property_values_most_common_first() {
        let db = Database::memory().unwrap();
        let conn = db.connection().unwrap();
        for (i, kind) in [
            "walking", "cycling", "cycling", "hiking", "cycling", "hiking",
        ]
        .iter()
        .enumerate()
        {
            insert(&conn, &format!("a{i}"), &json!({"activity_type": kind}));
        }
        // Activities without the property, or without a usable value for it.
        insert(&conn, "none", &json!({"other": "cycling"}));
        insert(&conn, "null", &json!({"activity_type": null}));
        insert(&conn, "list", &json!({"activity_type": ["cycling"]}));
        conn.execute("INSERT INTO activities (file) VALUES ('bare')", [])
            .unwrap();

        let values = db
            .property_values("activity_type", &ActivityFilter::default(), 100)
            .unwrap();

        assert_eq!(
            value_counts(&values),
            [
                (json!("cycling"), 3),
                (json!("hiking"), 2),
                (json!("walking"), 1)
            ]
        );
        assert_eq!(values.distinct, 3);

        let missing = db
            .property_values("missing", &ActivityFilter::default(), 100)
            .unwrap();
        assert!(missing.values.is_empty());
        assert_eq!(missing.distinct, 0);
    }

    #[test]
    fn test_property_values_keeps_value_types() {
        let db = Database::memory().unwrap();
        let conn = db.connection().unwrap();
        insert(&conn, "a", &json!({"k": true}));
        insert(&conn, "b", &json!({"k": 1}));
        insert(&conn, "c", &json!({"k": 1.5}));
        insert(&conn, "d", &json!({"k": "1"}));
        insert(&conn, "e", &json!({"k": false}));
        insert(&conn, "f", &json!({"k": "1"}));

        let values = db
            .property_values("k", &ActivityFilter::default(), 100)
            .unwrap();

        let mut found = value_counts(&values);
        assert_eq!(found.remove(0), (json!("1"), 2));
        for expected in [json!(true), json!(false), json!(1), json!(1.5)] {
            assert!(found.contains(&(expected.clone(), 1)), "{expected}");
        }
        assert_eq!(found.len(), 4);
    }

    #[test]
    fn test_property_values_limit() {
        let db = Database::memory().unwrap();
        let conn = db.connection().unwrap();
        for i in 0..5 {
            for n in 0..=i {
                insert(&conn, &format!("{i}-{n}"), &json!({"k": format!("v{i}")}));
            }
        }

        let all = ActivityFilter::default();

        let values = db.property_values("k", &all, 3).unwrap();
        assert_eq!(
            value_counts(&values),
            [(json!("v4"), 5), (json!("v3"), 4), (json!("v2"), 3)]
        );
        assert_eq!(values.distinct, 5);

        let values = db.property_values("k", &all, 5).unwrap();
        assert_eq!(values.values.len(), 5);
        assert_eq!(values.distinct, 5);
    }

    #[test]
    fn test_property_values_honors_filter() {
        let db = Database::memory().unwrap();
        let conn = db.connection().unwrap();
        let rows = [
            ("2020-06-01T00:00:00Z", "cycling", 10),
            ("2021-06-01T00:00:00Z", "cycling", 50),
            ("2021-07-01T00:00:00Z", "walking", 5),
            ("2022-06-01T00:00:00Z", "walking", 60),
        ];
        for (i, (start, kind, distance)) in rows.iter().enumerate() {
            conn.execute(
                "INSERT INTO activities (file, start_time, properties) VALUES (?, ?, jsonb(?))",
                params![
                    format!("a{i}"),
                    start,
                    json!({"activity_type": kind, "total_distance": distance}).to_string()
                ],
            )
            .unwrap();
        }

        let date = |s: &str| Date::parse(s, &YYYY_MM_DD).unwrap();

        let filter = ActivityFilter::new(Some(date("2022-01-01")), Some(date("2021-01-01")), None);
        let values = db.property_values("activity_type", &filter, 100).unwrap();
        assert_eq!(
            value_counts(&values),
            [(json!("cycling"), 1), (json!("walking"), 1)]
        );

        let filter = ActivityFilter::new(None, None, "total_distance > 20".parse().ok());
        let values = db.property_values("activity_type", &filter, 100).unwrap();
        assert_eq!(
            value_counts(&values),
            [(json!("cycling"), 1), (json!("walking"), 1)]
        );

        let filter = ActivityFilter::new(
            None,
            Some(date("2021-01-01")),
            "activity_type = walking".parse().ok(),
        );
        let values = db.property_values("activity_type", &filter, 100).unwrap();
        assert_eq!(value_counts(&values), [(json!("walking"), 2)]);
    }

    #[test]
    fn test_property_values_key_is_not_sql() {
        let db = Database::memory().unwrap();
        let conn = db.connection().unwrap();
        let odd_key = "it's \"odd\"; DROP TABLE activities; --";
        insert(&conn, "a", &json!({odd_key: "x", "k": "y"}));

        let all = ActivityFilter::default();

        let values = db.property_values(odd_key, &all, 100).unwrap();
        assert_eq!(value_counts(&values), [(json!("x"), 1)]);

        // Not a path either: `$` and `.` are only characters in a key.
        for key in ["$", "$.k", "k' OR '1'='1", "%"] {
            let values = db.property_values(key, &all, 100).unwrap();
            assert!(values.values.is_empty(), "{key}");
        }

        assert_eq!(db.activity_count(&all).unwrap(), 1);
    }

    fn application_id(conn: &rusqlite::Connection) -> i32 {
        conn.pragma_query_value(None, "application_id", |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn test_new_database_opened_from_many_places_at_once() {
        // As `serve` and `import` started together on a database which
        // doesn't exist yet. Each used to fail the others with "database is
        // locked", or take the half made database for some other program's.
        for _ in 0..10 {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("test.sqlite3");
            let barrier = std::sync::Barrier::new(6);

            std::thread::scope(|scope| {
                let opened: Vec<_> = (0..6)
                    .map(|_| {
                        scope.spawn(|| {
                            barrier.wait();
                            Database::new(&path).map(|db| {
                                db.connection()
                                    .unwrap()
                                    .query_row("SELECT count(*) FROM activities", [], |r| {
                                        r.get::<_, i64>(0)
                                    })
                                    .unwrap()
                            })
                        })
                    })
                    .collect();
                for handle in opened {
                    assert_eq!(handle.join().unwrap().map_err(|e| format!("{e:#}")), Ok(0));
                }
            });

            let conn = rusqlite::Connection::open(&path).unwrap();
            assert_eq!(application_id(&conn), APPLICATION_ID);
            assert_eq!(version(&conn), SCHEMA_VERSION);
        }
    }

    #[test]
    fn test_data_version_changes_with_the_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.sqlite3");
        let db = Database::new(&path).unwrap();

        let before = db.data_version().unwrap();
        assert_eq!(db.data_version().unwrap(), before);

        // A change from this process, on a connection of the pool.
        insert(&db.connection().unwrap(), "a", &json!({}));
        let after = db.data_version().unwrap();
        assert_ne!(after, before);

        // And one from elsewhere.
        let other = rusqlite::Connection::open(&path).unwrap();
        insert(&other, "b", &json!({}));
        let last = db.data_version().unwrap();
        assert_ne!(last, after);

        // Opening it again, as every command does, changes nothing.
        drop(Database::open(&path).unwrap());
        assert_eq!(db.data_version().unwrap(), last);
    }

    #[test]
    fn test_data_version_in_memory() {
        let db = Database::memory().unwrap();
        let before = db.data_version().unwrap();
        db.activity_count(&ActivityFilter::default()).unwrap();
        assert_eq!(db.data_version().unwrap(), before);

        let conn = db.connection().unwrap();
        insert(&conn, "a", &json!({}));
        let after = db.data_version().unwrap();
        assert_ne!(after, before);

        // A change which leaves the number of activities as it was.
        conn.execute("UPDATE activities SET title = 'b'", [])
            .unwrap();
        assert_ne!(db.data_version().unwrap(), after);
    }

    #[test]
    fn test_filter_keys_are_names_not_paths() {
        let db = Database::memory().unwrap();
        let conn = db.connection().unwrap();
        // What `$.k`, `$`, and `[0]` would find, taken as paths.
        insert(&conn, "decoy", &json!({"k": "v", "a": ["v"]}));

        let count = |filter: &str| {
            let filter = ActivityFilter::new(None, None, Some(filter.parse().unwrap()));
            db.activity_count(&filter).unwrap()
        };
        for key in [
            "$", "$foo", "$.k", "$[0]", "[0]", "a[0]", "a\"b", "a\\b", "a.b", "a b", "\u{e9}", "5",
        ] {
            let quote = if key.contains('"') { '\'' } else { '"' };
            let name = format!("{quote}{key}{quote}");
            let absent = format!("has? {name}");
            assert_eq!(count(&absent), 0, "{key}");

            insert(&conn, key, &json!({key: "v"}));
            insert(&conn, "number", &json!({key: 3, "n": true}));
            for (filter, expected) in [
                (format!("has? {name}"), 2),
                (format!("{name} = v"), 1),
                (format!("{name} != v"), 2),
                (format!("{name} in [v, w]"), 1),
                (format!("{name} like \"v%\""), 1),
                (format!("{name} < 4"), 1),
            ] {
                assert_eq!(count(&filter), expected, "{filter}");
            }
            conn.execute("DELETE FROM activities WHERE file != 'decoy'", [])
                .unwrap();
        }
    }

    #[test]
    fn test_activity_bounds_leave_out_what_masks_hide() {
        let db = Database::memory().unwrap();
        let mut config = db.load_config().unwrap();
        let zoom = config.max_stored_zoom();

        // North from the place, for about 5 km.
        let (lat, lon) = (52.5, 13.4);
        let line: LineString = (0..100)
            .map(|i| (lon, lat + f64::from(i) * 0.00045))
            .collect();
        let store = |file: &str, line: LineString| {
            crate::activity::upsert(
                &mut db.connection().unwrap(),
                file,
                crate::activity::RawActivity {
                    title: None,
                    start_time: None,
                    tracks: geo_types::MultiLineString::new(vec![line]),
                    point_times: None,
                    properties: Default::default(),
                },
                &config,
            )
            .unwrap();
        };
        store("out", line);
        store(
            "home",
            (0..10)
                .map(|i| (lon, lat + f64::from(i) * 0.00045))
                .collect(),
        );

        let all = ActivityFilter::default();
        let [west, south, east, north] = db.activity_bounds(&all, zoom, &config).unwrap().unwrap();
        assert!(south < lat && west < lon && east > lon);

        config.activity_mask = vec![ActivityMask::circle("home", lat, lon, 1500.0)];
        let masked = db.activity_bounds(&all, zoom, &config).unwrap().unwrap();
        // 1500 m is 0.0135 degrees. The box may reach into the mask by the
        // part of a tile, which is under 0.004 degrees here.
        assert!(masked[1] > lat + 0.0135 - 0.004, "{masked:?}");
        assert!(masked[1] < lat + 0.0135, "{masked:?}");
        assert_eq!(masked[3], north);

        // Nothing is left of one which never leaves the mask.
        db.connection()
            .unwrap()
            .execute_batch(
                "DELETE FROM activity_tiles WHERE activity_id = \
                 (SELECT id FROM activities WHERE file = 'out'); \
                 DELETE FROM activities WHERE file = 'out';",
            )
            .unwrap();
        assert_eq!(db.activity_bounds(&all, zoom, &config).unwrap(), None);
        config.activity_mask.clear();
        assert!(db.activity_bounds(&all, zoom, &config).unwrap().is_some());
    }

    #[test]
    fn test_new_database_is_marked() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.sqlite3");
        let db = Database::new(&path).unwrap();
        assert_eq!(application_id(&db.connection().unwrap()), APPLICATION_ID);
        drop(db);

        let db = Database::open(&path).unwrap();
        assert_eq!(application_id(&db.connection().unwrap()), APPLICATION_ID);
    }

    /// A database file made by hand, for the tests of which files are
    /// opened.
    fn sqlite_file(dir: &Path, name: &str, sql: &str) -> std::path::PathBuf {
        let path = dir.join(name);
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute_batch(sql)
            .unwrap();
        path
    }

    /// Open `path`, which is expected to be refused without being changed.
    /// Returns the error.
    fn refused(path: &Path) -> String {
        let before = std::fs::read(path).unwrap();
        let err = format!("{:#}", Database::new(path).err().expect("refused"));
        assert_eq!(std::fs::read(path).unwrap(), before, "{err}");
        err
    }

    #[test]
    fn test_empty_file_is_a_new_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("empty.sqlite3");
        std::fs::write(&path, "").unwrap();

        let db = Database::new(&path).unwrap();
        let conn = db.connection().unwrap();
        assert_eq!(application_id(&conn), APPLICATION_ID);
        assert_eq!(version(&conn), SCHEMA_VERSION);
    }

    #[test]
    fn test_database_at_the_baseline_opens_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.sqlite3");
        {
            let db = Database::new(&path).unwrap();
            insert(
                &db.connection().unwrap(),
                "a",
                &json!({"activity_type": "hiking"}),
            );
        }
        let conn = rusqlite::Connection::open(&path).unwrap();
        assert_eq!(version(&conn), SCHEMA_VERSION);
        let schema = |conn: &rusqlite::Connection| -> Vec<(String, Option<String>)> {
            let mut stmt = conn
                .prepare("SELECT name, sql FROM sqlite_schema ORDER BY name")
                .unwrap();
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .map(|r| r.unwrap())
                .collect()
        };
        let before = (schema(&conn), dump(&conn));
        drop(conn);

        let db = Database::open(&path).unwrap();
        let conn = db.connection().unwrap();
        assert_eq!((schema(&conn), dump(&conn)), before);
        assert_eq!(version(&conn), SCHEMA_VERSION);
        assert_eq!(properties(&conn, "a")["activity_type"], "hiking");
    }

    #[test]
    fn test_negated_filters_match_activities_without_the_property() {
        let db = Database::memory().unwrap();
        let conn = db.connection().unwrap();
        insert(&conn, "walk", &json!({"activity_type": "walking", "n": 1}));
        insert(
            &conn,
            "ride",
            &json!({"activity_type": "cycling", "virtual": true, "n": 5}),
        );
        insert(&conn, "bare", &json!({}));

        for (filter, expected) in [
            ("!(activity_type in [walking, hiking])", 2),
            ("!(virtual = true)", 2),
            ("!(n > 3)", 2),
            ("!(activity_type like \"walk%\")", 2),
            ("!(has? n)", 1),
            ("!(!(activity_type = walking))", 1),
            ("!(activity_type = walking && n = 1)", 2),
            ("!(activity_type = walking || n > 3)", 1),
            ("!(activity_type != walking)", 1),
        ] {
            let parsed = ActivityFilter::new(None, None, Some(filter.parse().unwrap()));
            assert_eq!(db.activity_count(&parsed).unwrap(), expected, "{filter}");
        }
    }

    #[test]
    fn test_hotpot_database_is_refused_untouched() {
        let dir = tempfile::tempdir().unwrap();
        // The tables every version of hotpot has made, with its migrations
        // applied (3, as of hotpot 0.5.2) or none.
        let hotpot = "\
            CREATE TABLE config (key TEXT NOT NULL PRIMARY KEY, value TEXT NOT NULL); \
            CREATE TABLE activities (id INTEGER PRIMARY KEY, file TEXT NOT NULL, title TEXT, \
                start_time TEXT, properties BLOB NOT NULL DEFAULT '{}'); \
            CREATE TABLE activity_tiles (id INTEGER PRIMARY KEY, activity_id INTEGER NOT NULL, \
                z INTEGER NOT NULL, x INTEGER NOT NULL, y INTEGER NOT NULL, \
                coords BLOB NOT NULL); \
            INSERT INTO activities (file) VALUES ('/data/a.gpx');";
        for (name, user_version) in [("new.sqlite3", 3), ("old.sqlite3", 0)] {
            let path = sqlite_file(
                dir.path(),
                name,
                &format!("{hotpot} PRAGMA user_version = {user_version};"),
            );
            let err = refused(&path);
            assert!(err.contains("looks like a hotpot database"), "{err}");
            assert!(err.contains("Import the activity files again"), "{err}");
        }
    }

    #[test]
    fn test_another_programs_database_is_refused_untouched() {
        let dir = tempfile::tempdir().unwrap();

        // Most SQLite databases have no application id and no user
        // version. This one even has a table called `activities`.
        let path = sqlite_file(
            dir.path(),
            "photos.sqlite3",
            "CREATE TABLE photos (id INTEGER PRIMARY KEY, name TEXT); \
             CREATE TABLE activities (what TEXT); \
             INSERT INTO activities VALUES ('theirs');",
        );
        let err = refused(&path);
        assert!(err.contains("not an induction database"), "{err}");
        assert!(!err.contains("hotpot"), "{err}");

        // One which marks itself as another program's, even with nothing in.
        let path = sqlite_file(
            dir.path(),
            "marked.sqlite3",
            "PRAGMA application_id = 4660; CREATE TABLE t (x);",
        );
        let err = refused(&path);
        assert!(
            err.contains("not an induction database (application id 0x1234)"),
            "{err}"
        );
    }

    /// A database made by hand, not through `Database`, so it isn't in WAL
    /// mode and the file holds everything: the schema, with `mark` and
    /// `user_version` set as given, and an activity.
    fn marked_database(path: &Path, mark: i32, user_version: usize) {
        let mut conn = rusqlite::Connection::open(path).unwrap();
        apply_schema(&mut conn).unwrap();
        insert(&conn, "a", &json!({"activity_type": "hiking"}));
        conn.pragma_update(None, "application_id", mark).unwrap();
        conn.pragma_update(None, "user_version", user_version)
            .unwrap();
    }

    #[test]
    fn test_older_and_newer_induction_databases_are_refused_untouched() {
        let development = "made by a development build of induction from before its first release";
        for (mark, user_version, expected) in [
            // Before the first release, any version.
            (DEVELOPMENT_APPLICATION_IDS[0], 0, development),
            (DEVELOPMENT_APPLICATION_IDS[0], 1, development),
            (DEVELOPMENT_APPLICATION_IDS[0], 7, development),
            (DEVELOPMENT_APPLICATION_IDS[1], 1, development),
            (DEVELOPMENT_APPLICATION_IDS[1], 3, development),
            (DEVELOPMENT_APPLICATION_IDS[1], 4, development),
            (APPLICATION_ID, 0, "no usable schema version"),
            (APPLICATION_ID, SCHEMA_VERSION + 1, "newer induction"),
            (APPLICATION_ID, SCHEMA_VERSION + 40, "newer induction"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("test.sqlite3");
            marked_database(&path, mark, user_version);

            let err = refused(&path);
            assert!(err.contains(expected), "{mark:#x} {user_version}: {err}");
            if DEVELOPMENT_APPLICATION_IDS.contains(&mark) {
                assert!(err.contains("Import the activity files again"), "{err}");
            }
            let conn = rusqlite::Connection::open(&path).unwrap();
            assert_eq!(version(&conn), user_version);
            assert_eq!(application_id(&conn), mark);
        }

        // At the current version, it opens.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.sqlite3");
        marked_database(&path, APPLICATION_ID, SCHEMA_VERSION);
        let db = Database::open(&path).unwrap();
        let conn = db.connection().unwrap();
        assert_eq!(version(&conn), SCHEMA_VERSION);
        assert_eq!(properties(&conn, "a")["activity_type"], "hiking");
    }

    #[test]
    fn test_fuzzy_duplicates_config_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.sqlite3");

        let db = Database::new(&path).unwrap();
        let mut config = db.load_config().unwrap();
        assert!(config.fuzzy_duplicates, "on unless turned off");

        config.fuzzy_duplicates = false;
        db.save_config(&config).unwrap();
        drop(db);

        let db = Database::open(&path).unwrap();
        assert!(!db.load_config().unwrap().fuzzy_duplicates);
    }

    #[test]
    fn test_unopenable_database_fails_without_waiting() {
        let dir = tempfile::tempdir().unwrap();

        let not_a_database = dir.path().join("garbage.sqlite3");
        std::fs::write(&not_a_database, vec![0xAB; 8192]).unwrap();

        let paths = [
            dir.path().join("missing").join("test.sqlite3"),
            dir.path().to_path_buf(),
            not_a_database,
        ];
        for path in paths {
            let started = std::time::Instant::now();
            assert!(Database::new(&path).is_err(), "{}", path.display());

            // The connection pool's own timeout is 30 seconds.
            let elapsed = started.elapsed();
            assert!(elapsed.as_secs() < 10, "{}: {elapsed:?}", path.display());
        }
    }

    #[test]
    fn test_unreadable_rows_are_errors() {
        // Each statement leaves a row that some reader can't make sense of.
        // That used to be a panic.
        let damage = [
            "UPDATE activities SET start_time = 'not a date'",
            "UPDATE activities SET start_time = 1600000000",
            "UPDATE activities SET title = x'fffe'",
            "UPDATE activities SET file = x'fffe'",
            "UPDATE activities SET properties = jsonb('[1, 2]')",
            "UPDATE activities SET properties = jsonb('\"text\"')",
            "UPDATE config SET key = x'fffe' WHERE key = 'trim_dist'",
        ];

        for sql in damage {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("test.sqlite3");
            let db = Database::new(&path).unwrap();

            let conn = db.connection().unwrap();
            insert(&conn, "a.gpx", &json!({"activity_type": "cycling"}));
            assert_eq!(
                db.activity_info(&ActivityFilter::default()).unwrap().len(),
                1
            );
            assert_eq!(conn.execute(sql, []).unwrap(), 1, "{sql}");

            let results = [
                db.activity_info(&ActivityFilter::default()).is_err(),
                db.count_properties().is_err(),
                db.load_config().is_err(),
            ];
            assert!(results.contains(&true), "{sql}: {results:?}");
        }
    }

    #[test]
    fn test_unusable_config_is_an_error() {
        let bad = [
            ("zoom_levels", "[]"),
            ("zoom_levels", "[2, 6, 40]"),
            ("zoom_levels", "[2, 6, 22]"),
            ("zoom_levels", "[6, 2]"),
            ("zoom_levels", "[2, 2]"),
            ("tile_extent", "0"),
            ("tile_extent", "3000"),
            ("tile_extent", "65536"),
            ("trim_dist", "-1"),
            ("tile_extent", "4294967295"),
            (
                "activity_masks",
                r#"[{"name": "a", "polygon": [[1, 1], [1, 2]]}]"#,
            ),
            (
                "activity_masks",
                r#"[{"name": "a", "polygon": [[0, 0], [1, 1], [1, 0], [0, 1]]}]"#,
            ),
            ("activity_masks", r#"[{"name": "a"}]"#),
        ];
        for (key, value) in bad {
            let mut conn = rusqlite::Connection::open_in_memory().unwrap();
            apply_schema(&mut conn).unwrap();
            conn.execute(
                "INSERT OR REPLACE INTO config (key, value) VALUES (?, ?)",
                params![key, value],
            )
            .unwrap();

            assert!(Config::load_from(&conn).is_err(), "{key} = {value}");
        }

        let good = [
            ("zoom_levels", "[16]"),
            ("zoom_levels", "[2, 6, 10, 14, 16, 18]"),
            ("tile_extent", "512"),
            ("tile_extent", "4096"),
            (
                "activity_masks",
                r#"[{"name": "a", "lat": 1, "lon": 2, "radius": 3}, {"name": "b", "polygon": [[1, 1], [1, 2], [2, 2]]}]"#,
            ),
        ];
        for (key, value) in good {
            let mut conn = rusqlite::Connection::open_in_memory().unwrap();
            apply_schema(&mut conn).unwrap();
            conn.execute(
                "INSERT OR REPLACE INTO config (key, value) VALUES (?, ?)",
                params![key, value],
            )
            .unwrap();

            assert!(Config::load_from(&conn).is_ok(), "{key} = {value}");
        }
    }

    #[test]
    fn test_config_get_set_and_unset() {
        let db = Database::memory().unwrap();
        let config = db.load_config().unwrap();
        for key in CONFIG_KEYS {
            assert!(config.is_default(key).unwrap(), "{key}");
        }
        assert_eq!(config.get("zoom_levels").unwrap(), "[2,6,10,14,16]");
        assert_eq!(config.get("fetch_cutoff").unwrap(), "");

        for (key, value, shown) in [
            ("trim_dist", "250.5", "250.5"),
            ("fuzzy_duplicates", "false", "false"),
            ("fetch_cutoff", "2024-03-01", "2024-03-01"),
            ("zoom_levels", "16, 2,10,10", "[2,10,16]"),
            ("zoom_levels", "[4,8]", "[4,8]"),
            ("tile_extent", "4096", "4096"),
        ] {
            let config = db.set_config(key, Some(value)).unwrap();
            assert_eq!(config.get(key).unwrap(), shown, "{key}");
            let loaded = db.load_config().unwrap();
            assert_eq!(loaded.get(key).unwrap(), shown, "{key}");
            assert!(!loaded.is_default(key).unwrap(), "{key}");

            db.set_config(key, None).unwrap();
            assert!(db.load_config().unwrap().is_default(key).unwrap(), "{key}");
        }

        // An unset `fetch_cutoff` has no row.
        db.set_config("fetch_cutoff", Some("2024-03-01")).unwrap();
        db.set_config("fetch_cutoff", None).unwrap();
        let rows: i64 = db
            .connection()
            .unwrap()
            .query_row(
                "SELECT count(*) FROM config WHERE key = 'fetch_cutoff'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(rows, 0);
    }

    #[test]
    fn test_config_set_refuses() {
        let db = Database::memory().unwrap();
        for (key, value, expected) in [
            (
                "bogus",
                "1",
                "no configuration key \"bogus\". The keys are zoom_levels",
            ),
            ("activity_masks", "[]", "induction mask"),
            ("trim_dist", "-1", "0 meters or more"),
            ("trim_dist", "NaN", "0 meters or more"),
            ("trim_dist", "far", "not a number"),
            ("fuzzy_duplicates", "yes", "not true or false"),
            ("fetch_cutoff", "2024-13-01", "YYYY-MM-DD"),
            ("zoom_levels", "", "not a zoom level"),
            ("zoom_levels", "2,x", "not a zoom level"),
            ("zoom_levels", "2,300", "not a zoom level"),
            ("zoom_levels", "2,30", "not usable with zoom level 30"),
            ("tile_extent", "3000", "not a power of two"),
            ("tile_extent", "512", "at least 1024"),
            ("tile_extent", "big", "not a number"),
        ] {
            let err = format!("{:#}", db.set_config(key, Some(value)).unwrap_err());
            assert!(err.contains(expected), "{key} = {value}: {err}");
        }
        for key in ["bogus", "activity_masks"] {
            assert!(db.set_config(key, None).is_err(), "{key}");
        }
        let config = db.load_config().unwrap();
        for key in CONFIG_KEYS {
            assert!(config.is_default(key).unwrap(), "{key} is unchanged");
        }
    }

    #[test]
    fn test_tile_settings_only_change_with_no_activities() {
        let db = Database::memory().unwrap();
        db.set_config("zoom_levels", Some("4,12")).unwrap();
        insert(&db.connection().unwrap(), "a", &json!({}));

        for (key, value) in [
            ("zoom_levels", Some("4,14")),
            ("tile_extent", Some("4096")),
            ("zoom_levels", None),
        ] {
            let err = db.set_config(key, value).unwrap_err().to_string();
            assert!(
                err.contains("can't change while the database holds activities"),
                "{err}"
            );
        }
        assert_eq!(db.load_config().unwrap().zoom_levels, [4, 12]);

        // The same value again changes nothing, so it's fine. Other keys are
        // fine too.
        db.set_config("zoom_levels", Some("12,4")).unwrap();
        db.set_config("tile_extent", None).unwrap();
        db.set_config("trim_dist", Some("100")).unwrap();

        // Once nothing is stored, they can change.
        db.reset_activities().unwrap();
        db.set_config("zoom_levels", None).unwrap();
        assert_eq!(db.load_config().unwrap().zoom_levels, DEFAULT_ZOOM_LEVELS);
    }
}

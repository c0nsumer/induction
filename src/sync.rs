//! `induction import`: keeping the database in step with a directory of
//! activity files.
//!
//! Every file which is read gets a row in `import_files`: its size,
//! modification time, a SHA-256 of its bytes, the `--join` CSV row it was
//! stored with, and which of its tracks are stored. The next import uses
//! those to tell, for each file it finds:
//!
//! 1. A file with no row is new, or has activities stored with no row: by
//!    a run which was stopped before it finished the file, or by another
//!    source under the same key (`strava:<id>`). A new one is read. So is
//!    the other kind, once, in place: there's no telling whether what is
//!    stored for it is what the file holds now.
//! 2. A file whose key or CSV row differs from the recorded one is read
//!    again. Rows are only compared when a CSV was given.
//! 3. A file whose stored tracks have gone missing from the database is
//!    read again. That's how the copy of an activity gets imported once the
//!    activity it was a duplicate of is gone.
//! 4. A file with the recorded size and modification time is unchanged, and
//!    isn't opened.
//! 5. Otherwise its bytes are hashed. With the recorded hash, only the new
//!    size and time are recorded. With another, it's read again.
//!
//! Reading a file again replaces what is stored for it, track by track, and
//! removes the tracks it no longer has. Until that's done, what is stored
//! for it is "stale": it is not matched against when looking for duplicates,
//! since it says nothing about what the file holds now. Without that, two
//! files which swapped contents would each be skipped as a duplicate of the
//! other's old copy.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{File, Metadata};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use rayon::iter::{IntoParallelIterator, IntoParallelRefIterator, ParallelIterator};
use rusqlite::{OptionalExtension, params};
use serde_json::Value;
use sha2::{Digest, Sha256};
use walkdir::WalkDir;

use crate::activity::{
    ImportOptions, PropertySource, RawActivity, Upserted, delete_tx, get_file_type, known_files,
    read_all, track_key, upsert_unique_with, write_transaction,
};
use crate::activity_type;
use crate::db::{Config, Database};
use crate::dedup::MatchKind;

/// What one run of [`import_path`] did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ImportSummary {
    /// Activities stored which weren't stored before.
    pub imported: u32,
    /// Activities stored again, in place of what was stored for them,
    /// because their file or its CSV row changed.
    pub updated: u32,
    /// Files passed over because they haven't changed, or aren't activity
    /// files, and tracks with nothing to import.
    pub skipped: u32,
    /// Activities not stored, because the same activity is already stored
    /// under another key. Not included in `skipped`.
    pub duplicates: u32,
    /// Files and tracks which couldn't be read.
    pub failed: u32,
    /// Activities removed by `--prune`, because their file is gone.
    pub pruned: u32,
}

/// A CSV row, without its empty cells. Ordered, so that it has one spelling
/// as JSON.
type Row = BTreeMap<String, Value>;

/// How long a file must have been left alone before its modification time is
/// trusted to show the next change. A file written twice within the clock's
/// resolution keeps its time, and can keep its size.
const SETTLE_NS: i64 = 2_000_000_000;

/// A row of `import_files`.
#[derive(Debug, Clone, PartialEq)]
struct FileRecord {
    path: String,
    /// Key of the first track.
    key: String,
    size: i64,
    /// `None` if the time can't be trusted, so the file is hashed next time.
    mtime_ns: Option<i64>,
    sha256: Vec<u8>,
    /// The CSV row the file was stored with, as JSON.
    join_row: Option<String>,
    /// How many tracks the file has.
    tracks: usize,
    /// One-based numbers of the tracks which are stored, or are recorded as
    /// duplicates.
    kept: Vec<usize>,
    /// How many tracks couldn't be read.
    failed: u32,
    /// Whether virtual activities were kept when the file was read, which
    /// they are unless `--skip-virtual` is given.
    keep_virtual: bool,
    /// `created_at` of the first track's activity as this import stored it.
    stored_at: Option<String>,
}

impl FileRecord {
    fn keys(&self) -> impl Iterator<Item = String> + '_ {
        self.kept.iter().map(|n| track_key(&self.key, n - 1))
    }
}

fn load_records(conn: &rusqlite::Connection) -> Result<HashMap<String, FileRecord>> {
    let mut stmt = conn.prepare(
        "SELECT path, key, size, mtime_ns, sha256, join_row, tracks, kept, failed, \
                keep_virtual, stored_at \
         FROM import_files",
    )?;
    let mut rows = stmt.query([])?;
    let mut records = HashMap::new();
    while let Some(row) = rows.next()? {
        let kept: String = row.get(7)?;
        let mut kept: Vec<usize> = serde_json::from_str(&kept).unwrap_or_default();
        kept.retain(|n| *n >= 1);
        let record = FileRecord {
            path: row.get(0)?,
            key: row.get(1)?,
            size: row.get(2)?,
            mtime_ns: row.get(3)?,
            sha256: row.get(4)?,
            join_row: row.get(5)?,
            tracks: row.get::<_, i64>(6)?.try_into().unwrap_or(0),
            kept,
            failed: row.get::<_, i64>(8)?.try_into().unwrap_or(0),
            keep_virtual: row.get(9)?,
            stored_at: row.get(10)?,
        };
        records.insert(record.path.clone(), record);
    }
    Ok(records)
}

fn save_record(tx: &rusqlite::Transaction, record: &FileRecord) -> Result<()> {
    tx.prepare_cached(
        "INSERT OR REPLACE INTO import_files \
            (path, key, size, mtime_ns, sha256, join_row, tracks, kept, failed, keep_virtual, \
             stored_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )?
    .execute(params![
        record.path,
        record.key,
        record.size,
        record.mtime_ns,
        record.sha256,
        record.join_row,
        record.tracks as i64,
        serde_json::to_string(&record.kept)?,
        record.failed,
        record.keep_virtual,
        record.stored_at,
    ])?;
    Ok(())
}

/// Size and modification time of a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stat {
    size: i64,
    /// Nanoseconds since 1970, negative before. `None` if the file system
    /// doesn't say, or it doesn't fit.
    mtime_ns: Option<i64>,
}

impl Stat {
    fn of(meta: &Metadata) -> Self {
        let mtime_ns = meta.modified().ok().and_then(|time| {
            let ns = match time.duration_since(UNIX_EPOCH) {
                Ok(since) => i128::try_from(since.as_nanos()).ok()?,
                Err(before) => -i128::try_from(before.duration().as_nanos()).ok()?,
            };
            i64::try_from(ns).ok()
        });
        Stat {
            size: i64::try_from(meta.len()).unwrap_or(i64::MAX),
            mtime_ns,
        }
    }

    /// The modification time, if a later change to the file is sure to
    /// change it: it's well before `now_ns`, which is before the file was
    /// read. A time in the future is never trusted.
    fn settled_mtime(&self, now_ns: i64) -> Option<i64> {
        self.mtime_ns
            .filter(|mtime| *mtime < now_ns.saturating_sub(SETTLE_NS))
    }
}

fn now_ns() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_nanos()).ok())
        .unwrap_or(0)
}

fn hash_file(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    hash_rest(&mut file, &mut hasher)?;
    Ok(hasher.finalize().to_vec())
}

fn hash_rest(file: &mut File, hasher: &mut Sha256) -> std::io::Result<()> {
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        match file.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(n) => hasher.update(&buf[..n]),
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
}

/// Hashes the bytes of a file as a parser reads them, so that the hash which
/// is recorded is of exactly the bytes which were parsed, even if the file
/// is being written to.
struct HashingReader {
    file: File,
    hasher: Arc<Mutex<Sha256>>,
}

impl Read for HashingReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.file.read(buf)?;
        if let Ok(mut hasher) = self.hasher.lock() {
            hasher.update(&buf[..n]);
        }
        Ok(n)
    }
}

/// `(base, n)` if `key` is the key of track `n` of a multi-track file (see
/// [`track_key`]). The key of an activity file itself never is: it ends in
/// the file's extension.
pub(crate) fn split_track_key(key: &str) -> Option<(&str, usize)> {
    let (base, n) = key.rsplit_once('#')?;
    if n.is_empty() || n.starts_with('0') || !n.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: usize = n.parse().ok()?;
    (n >= 2).then_some((base, n))
}

/// The id in an `activity_id` column, which marks a Strava export.
fn strava_activity_id(row: &Row) -> Option<String> {
    match row.get("activity_id")? {
        Value::Number(n) => Some(n.to_string()),
        Value::String(s) => Some(s.clone()),
        _ => None,
    }
}

/// Why a file is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Reason {
    /// Never seen.
    New,
    /// Stored with no record: by a run which was stopped before it
    /// finished the file, or by another source under the same key.
    NoRecord,
    /// Its bytes changed.
    Content,
    /// Its CSV row changed, appeared, or went.
    Row,
    /// Some of what was stored for it is no longer in the database.
    MissingKeys,
    /// It has activities which may have been skipped as virtual (by
    /// `--skip-virtual`, or by an older induction which skipped them
    /// always), and they're wanted now.
    KeepVirtual,
    /// It holds a duplicate of an activity whose file changed or is gone.
    DuplicateOfChanged,
    /// It holds an activity which was skipped as a fuzzy duplicate, and
    /// those aren't skipped anymore.
    NearDuplicate,
}

#[derive(Debug)]
enum Verdict {
    Unchanged,
    /// The same bytes with another size or time, which is to be recorded.
    Touched(Stat),
    Read(Reason),
    /// It couldn't be opened or read to see whether it changed.
    Unreadable,
}

/// One activity file found under the import path, and what to do with it.
struct Planned {
    path: PathBuf,
    path_str: String,
    stat: Stat,
    /// The CSV row to store it with.
    row: Option<Row>,
    row_json: Option<String>,
    /// Key of its first track, as it will be stored now.
    key: String,
    /// Key of its first track as it is stored, if it is.
    old_key: Option<String>,
    /// One-based numbers of the tracks stored under `old_key`.
    old_tracks: Vec<usize>,
    /// Unreadable tracks, as recorded.
    old_failed: u32,
    verdict: Verdict,
}

impl Planned {
    fn old_keys(&self) -> impl Iterator<Item = String> + '_ {
        self.old_key
            .iter()
            .flat_map(|key| self.old_tracks.iter().map(|n| track_key(key, n - 1)))
    }

    fn is_read(&self) -> bool {
        matches!(self.verdict, Verdict::Read(_))
    }
}

/// What the reader threads send to the one thread which writes.
enum Message {
    Activity {
        key: String,
        activity: Box<RawActivity>,
        /// Keep the properties which are stored for this key, over the ones
        /// read from the file.
        keep_stored_properties: bool,
    },
    /// A file has been read to its end, and all its activities sent.
    Done {
        /// What to record for it. `None` if nothing in it could be read: then
        /// what is stored and recorded for it stays as it is.
        record: Option<Box<FileRecord>>,
        old_key: Option<String>,
        old_tracks: Vec<usize>,
    },
}

#[derive(Default)]
struct Counters {
    imported: AtomicU32,
    updated: AtomicU32,
    skipped: AtomicU32,
    duplicates: AtomicU32,
    failed: AtomicU32,
    /// Files with activities in the database which were not read, as they
    /// haven't changed.
    unchanged: AtomicU32,
    /// Activities which were stored, and are duplicates now.
    became_duplicates: AtomicU32,
    /// Parts of `skipped`, by reason: files which aren't activity files.
    skipped_not_activity: AtomicU32,
    /// Files whose name isn't valid UTF-8.
    skipped_bad_name: AtomicU32,
    /// Files which haven't changed since they were imported.
    skipped_unchanged: AtomicU32,
    /// Files and tracks with nothing to import.
    skipped_no_track: AtomicU32,
    /// Files read so far, for `--progress`.
    files_read: AtomicU32,
}

fn add(counter: &AtomicU32, n: u32) {
    counter.fetch_add(n, Ordering::Relaxed);
}

/// Bring the database in step with the activity files under `path`: import
/// the new ones, read the changed ones again, and, if `options.prune` is
/// set, remove what came from files which are gone. See the module
/// documentation.
///
/// `path` must be canonical: it's what the keys of the activities are made
/// from.
pub fn import_path(
    path: &Path,
    db: &Database,
    config: &Config,
    prop_source: &PropertySource,
    options: &ImportOptions,
) -> Result<ImportSummary> {
    // One connection for everything: in an in-memory database, each
    // connection is a database of its own.
    let mut conn = db.connection()?;

    let known = known_files(&conn)?;
    let records = load_records(&conn)?;
    let scan_start_ns = now_ns();

    tracing::debug!(
        path = ?path,
        count_known_files = known.len(),
        "starting activity import"
    );

    let counters = Counters::default();

    // With `--fuzzy-duplicates=false`, what was skipped as a fuzzy duplicate
    // is wanted after all.
    let mut fuzzy_duplicates: HashSet<String> = HashSet::new();
    if !config.fuzzy_duplicates {
        let mut stmt = conn.prepare("SELECT file FROM duplicate_activities WHERE kind = ?")?;
        let mut rows = stmt.query(params![MatchKind::Fuzzy.as_str()])?;
        while let Some(row) = rows.next()? {
            fuzzy_duplicates.insert(row.get(0)?);
        }
    }

    // Tracks beyond the first which are stored for each first-track key.
    let mut later_tracks: HashMap<&str, Vec<usize>> = HashMap::new();
    for key in &known {
        if let Some((base, n)) = split_track_key(key) {
            later_tracks.entry(base).or_default().push(n);
        }
    }

    // Find the files.
    let mut found: Vec<(PathBuf, String, Stat)> = vec![];
    for entry in WalkDir::new(path) {
        let entry = match entry {
            Ok(entry) => entry,
            Err(err) => {
                tracing::warn!(%err, "couldn't look at everything under the import path");
                continue;
            }
        };
        // Symbolic links are not followed: not to a file, not into a
        // directory.
        if !entry.file_type().is_file() {
            continue;
        }
        let file_path = entry.path();
        let Some(path_str) = file_path.to_str() else {
            tracing::warn!(path = ?file_path, "skipping, file name is not valid UTF-8");
            add(&counters.skipped, 1);
            add(&counters.skipped_bad_name, 1);
            continue;
        };
        let is_activity_file = file_path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| get_file_type(name).is_some());
        if !is_activity_file {
            tracing::trace!(path = ?file_path, "skipping, not an activity file");
            add(&counters.skipped, 1);
            add(&counters.skipped_not_activity, 1);
            continue;
        }
        match entry.metadata() {
            Ok(meta) => found.push((file_path.to_owned(), path_str.to_owned(), Stat::of(&meta))),
            Err(err) => {
                tracing::error!(path = ?file_path, %err, "failed to read activity");
                add(&counters.failed, 1);
            }
        }
    }

    // Decide what to do with each. This reads the files whose size or time
    // changed, to hash them, and no others.
    let mut plans: Vec<Planned> = found
        .into_par_iter()
        .map(|(file_path, path_str, stat)| {
            plan_file(
                file_path,
                path_str,
                stat,
                &records,
                &known,
                &later_tracks,
                &fuzzy_duplicates,
                prop_source,
                options,
            )
        })
        .collect();
    drop(later_tracks);

    // As it is before anything is removed: removing an activity forgets
    // what was a duplicate of it.
    let mut duplicates: Vec<(String, String)> = vec![];
    {
        let mut stmt = conn.prepare("SELECT file, duplicate_of FROM duplicate_activities")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            duplicates.push((row.get(0)?, row.get(1)?));
        }
    }

    let mut pruned = 0;
    let mut gone_keys = HashSet::new();
    if options.prune {
        // Before anything is written.
        if plans.is_empty() {
            bail!(no_activity_files(path));
        }
        (pruned, gone_keys) = prune(&mut conn, path, &plans, &records, &known)?;
    }

    // An unchanged file holding a duplicate of an activity whose file has
    // changed, or is gone, has to be looked at again: it may be the only
    // copy now. Looking at it can in turn make its other tracks stale.
    reread_duplicates_of_stale(&duplicates, &mut plans, &gone_keys);

    // Record the new size and time of files whose bytes are the same.
    let touched: Vec<(&str, Stat)> = plans
        .iter()
        .filter_map(|plan| match &plan.verdict {
            Verdict::Touched(stat) => Some((plan.path_str.as_str(), *stat)),
            _ => None,
        })
        .collect();
    if !touched.is_empty() {
        let tx = write_transaction(&mut conn)?;
        for (path_str, stat) in &touched {
            tx.prepare_cached("UPDATE import_files SET size = ?, mtime_ns = ? WHERE path = ?")?
                .execute(params![
                    stat.size,
                    stat.settled_mtime(scan_start_ns),
                    path_str
                ])?;
        }
        tx.commit()?;
    }

    let mut reasons: HashMap<Reason, u32> = HashMap::new();
    for plan in &plans {
        match &plan.verdict {
            Verdict::Unchanged | Verdict::Touched(_) => {
                tracing::trace!(path = ?plan.path, "skipping, unchanged since it was imported");
                add(&counters.skipped, 1);
                add(&counters.skipped_unchanged, 1);
                if !plan.old_tracks.is_empty() {
                    add(&counters.unchanged, 1);
                }
                if plan.old_failed > 0 {
                    tracing::warn!(
                        path = ?plan.path,
                        tracks = plan.old_failed,
                        "part of this file couldn't be read when it was imported, and it \
                         hasn't changed since"
                    );
                    add(&counters.failed, plan.old_failed);
                }
            }
            Verdict::Unreadable => add(&counters.failed, 1),
            Verdict::Read(reason) => *reasons.entry(*reason).or_default() += 1,
        }
    }

    // What is stored from the files about to be read again. See the module
    // documentation.
    let stale: HashSet<String> = plans
        .iter()
        .filter(|plan| plan.is_read())
        .flat_map(|plan| plan.old_keys())
        .collect();
    let wrote = !stale.is_empty() || pruned > 0 || plans.iter().any(|plan| plan.is_read());

    let (tx, rx) = mpsc::sync_channel::<Message>(64);
    let to_read = plans.iter().filter(|plan| plan.is_read()).count();

    // Read activity files in parallel, but write to DB sequentially to avoid
    // lock contention.
    std::thread::scope(|scope| {
        let write_thread = scope.spawn(|| write_all(&mut conn, rx, config, stale, &counters));

        // The reporter only reads the counters, which the readers and the
        // writer bump as they go.
        let (stop_progress, stopped) = mpsc::channel::<()>();
        let progress_thread = options.progress.then(|| {
            let counters = &counters;
            let total = u32::try_from(to_read).unwrap_or(u32::MAX);
            scope.spawn(move || {
                crate::progress::report(stopped, |elapsed| crate::progress::Snapshot {
                    done: counters.files_read.load(Ordering::Relaxed),
                    total,
                    imported: counters.imported.load(Ordering::Relaxed)
                        + counters.updated.load(Ordering::Relaxed),
                    failed: counters.failed.load(Ordering::Relaxed),
                    elapsed,
                })
            })
        });

        let read_result = plans
            .par_iter()
            .filter(|plan| plan.is_read())
            .try_for_each_with(tx, |tx, plan| {
                let result = read_planned(plan, tx, prop_source, options, scan_start_ns, &counters);
                add(&counters.files_read, 1);
                result
            });

        let write_result = write_thread.join().expect("db writer thread panicked");
        drop(stop_progress);
        if let Some(thread) = progress_thread {
            thread.join().expect("progress thread panicked");
        }
        write_result.and(read_result)
    })?;

    // Update table statistics post-import
    if wrote {
        conn.execute_batch("ANALYZE;")?;
    }

    let summary = ImportSummary {
        imported: counters.imported.into_inner(),
        updated: counters.updated.into_inner(),
        skipped: counters.skipped.into_inner(),
        duplicates: counters.duplicates.into_inner(),
        failed: counters.failed.into_inner(),
        pruned,
    };

    tracing::info!(
        imported = summary.imported,
        updated = summary.updated,
        skipped = summary.skipped,
        duplicates = summary.duplicates,
        failed = summary.failed,
        pruned = summary.pruned,
        "finished import from {:?}",
        path
    );

    // What `skipped` is made of. `-v` names each file.
    let skipped_parts: Vec<String> = [
        (
            counters.skipped_unchanged.into_inner(),
            "files unchanged since they were imported",
        ),
        (
            counters.skipped_not_activity.into_inner(),
            "files which aren't activity files",
        ),
        (
            counters.skipped_no_track.into_inner(),
            // A virtual activity is only skipped when it's asked for.
            if options.skip_virtual {
                "files or tracks with nothing to import (no positions, or a virtual activity)"
            } else {
                "files or tracks with nothing to import (no positions)"
            },
        ),
        (
            counters.skipped_bad_name.into_inner(),
            "files with a name which isn't valid UTF-8",
        ),
    ]
    .into_iter()
    .filter(|(n, _)| *n > 0)
    .map(|(n, what)| format!("{n} {what}"))
    .collect();
    if !skipped_parts.is_empty() {
        tracing::info!("skipped: {}", skipped_parts.join("; "));
    }

    let count = |reason| reasons.get(&reason).copied().unwrap_or(0);
    if count(Reason::NoRecord) > 0 {
        tracing::info!(
            "{} files were read again, as they had activities stored but no record of the \
             file (from an import which was stopped, or stored under the same key by another \
             source). This happens once",
            count(Reason::NoRecord)
        );
    }
    if count(Reason::Content) > 0 {
        tracing::info!(
            "{} files were read again, as they have changed since they were imported",
            count(Reason::Content)
        );
    }
    if count(Reason::Row) > 0 {
        tracing::info!(
            "{} files were read again, as their --join row has changed",
            count(Reason::Row)
        );
    }
    if count(Reason::KeepVirtual) > 0 {
        tracing::info!(
            "{} files were read again, as they may hold virtual activities, which are kept \
             now",
            count(Reason::KeepVirtual)
        );
    }
    let recheck = count(Reason::MissingKeys)
        + count(Reason::DuplicateOfChanged)
        + count(Reason::NearDuplicate);
    if recheck > 0 {
        tracing::info!(
            "{recheck} unchanged files were read again, as what was stored for them, or the \
             activity they were a duplicate of, has changed or is gone, or they were \
             fuzzy duplicates and those are no longer skipped"
        );
    }

    if summary.duplicates > 0 {
        tracing::info!(
            "{} activities were not imported, as the same activity is already stored under \
             another name. `induction activities --duplicates` lists them",
            summary.duplicates
        );
    }
    let became_duplicates = counters.became_duplicates.into_inner();
    if became_duplicates > 0 {
        tracing::info!(
            "{became_duplicates} of those were stored before. Their files changed into copies \
             of other activities, so what was stored for them was removed"
        );
    }

    // Files which haven't changed aren't read again, so their activities
    // keep the type they have.
    let unchanged = counters.unchanged.into_inner();
    if let Some(ty) = &options.activity_type
        && unchanged > 0
    {
        tracing::warn!(
            "skipped {unchanged} files which were already imported and haven't changed, \
             so --activity-type {ty:?} was not applied to them"
        );
    }
    if let Some(ty) = &options.activity_type
        && summary.duplicates > 0
    {
        tracing::warn!(
            "skipped {} duplicate activities, so --activity-type {ty:?} was not \
             applied to them. The activities they duplicate keep the type they have",
            summary.duplicates
        );
    }

    Ok(summary)
}

fn no_activity_files(path: &Path) -> String {
    format!(
        "no activity files found under {path:?}, so --prune or --reset would remove \
         activities and import none. Nothing was removed. Is the path right, and is the disk it's \
         on mounted?"
    )
}

/// Fail if `--prune` or `--reset` would refuse `path`: there is no file under it with an
/// extension which is imported. For checking before anything else is done
/// to the database, such as `--reset`.
pub fn check_prune_path(path: &Path) -> Result<()> {
    let has_activity_file = WalkDir::new(path).into_iter().flatten().any(|entry| {
        entry.file_type().is_file()
            && entry
                .file_name()
                .to_str()
                .is_some_and(|name| get_file_type(name).is_some())
    });
    if !has_activity_file {
        bail!(no_activity_files(path));
    }
    Ok(())
}

/// Decide what to do with one file. See the module documentation for the
/// order.
#[allow(clippy::too_many_arguments)]
fn plan_file(
    path: PathBuf,
    path_str: String,
    stat: Stat,
    records: &HashMap<String, FileRecord>,
    known: &HashSet<String>,
    later_tracks: &HashMap<&str, Vec<usize>>,
    fuzzy_duplicates: &HashSet<String>,
    prop_source: &PropertySource,
    options: &ImportOptions,
) -> Planned {
    let record = records.get(&path_str);

    // Without a CSV, a file keeps the row it was stored with: leaving
    // `--join` off once doesn't take its properties away.
    let row: Option<Row> = if prop_source.is_given() {
        prop_source
            .row(&path)
            .map(|row| row.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
    } else {
        record
            .and_then(|record| record.join_row.as_deref())
            .and_then(|json| serde_json::from_str(json).ok())
    };
    let row_json = row.as_ref().and_then(|row| serde_json::to_string(row).ok());

    // When we're importing from a Strava activity export, normalize the
    // file names so that we can de-dupe imports more effectively later (via
    // API or some such).
    let key = match row.as_ref().and_then(strava_activity_id) {
        Some(id) => format!("strava:{id}"),
        None => path_str.clone(),
    };

    // What is stored for this file, going by its record, or without one by
    // its key. Tracks which the record doesn't list can be left over from
    // a run which was stopped.
    let old_key = record.map(|record| record.key.clone()).or_else(|| {
        (known.contains(&key) || later_tracks.contains_key(key.as_str())).then(|| key.clone())
    });
    let mut old_tracks: Vec<usize> = vec![];
    if let Some(old_key) = &old_key {
        if let Some(record) = record {
            old_tracks.extend(&record.kept);
        }
        if known.contains(old_key) {
            old_tracks.push(1);
        }
        if let Some(later) = later_tracks.get(old_key.as_str()) {
            old_tracks.extend(later);
        }
        old_tracks.sort_unstable();
        old_tracks.dedup();
    }

    let verdict = match record {
        None if old_key.is_some() => Verdict::Read(Reason::NoRecord),
        None => Verdict::Read(Reason::New),
        Some(record) if record.key != key => Verdict::Read(Reason::Row),
        Some(record) if prop_source.is_given() && record.join_row != row_json => {
            Verdict::Read(Reason::Row)
        }
        Some(record)
            if !options.skip_virtual
                && !record.keep_virtual
                && record.tracks > record.kept.len() + record.failed as usize =>
        {
            Verdict::Read(Reason::KeepVirtual)
        }
        Some(record) if record.keys().any(|key| !known.contains(&key)) => {
            Verdict::Read(Reason::MissingKeys)
        }
        Some(record)
            if !fuzzy_duplicates.is_empty()
                && record.keys().any(|key| fuzzy_duplicates.contains(&key)) =>
        {
            Verdict::Read(Reason::NearDuplicate)
        }
        Some(record)
            if record.mtime_ns.is_some()
                && record.mtime_ns == stat.mtime_ns
                && record.size == stat.size =>
        {
            Verdict::Unchanged
        }
        Some(record) => match hash_file(&path) {
            Ok(hash) if hash == record.sha256 => Verdict::Touched(stat),
            Ok(_) => Verdict::Read(Reason::Content),
            Err(err) => {
                tracing::error!(?path, %err, "failed to read activity");
                Verdict::Unreadable
            }
        },
    };

    Planned {
        path,
        path_str,
        stat,
        row,
        row_json,
        key,
        old_key,
        old_tracks,
        old_failed: record.map_or(0, |record| record.failed),
        verdict,
    }
}

/// Mark for reading the unchanged files which hold a duplicate of something
/// stale or gone.
fn reread_duplicates_of_stale(
    duplicates: &[(String, String)],
    plans: &mut [Planned],
    gone_keys: &HashSet<String>,
) {
    let mut stale: HashSet<String> = gone_keys.clone();
    stale.extend(
        plans
            .iter()
            .filter(|plan| plan.is_read())
            .flat_map(|plan| plan.old_keys()),
    );
    if stale.is_empty() || duplicates.is_empty() {
        return;
    }

    let mut owner: HashMap<String, usize> = HashMap::new();
    for (index, plan) in plans.iter().enumerate() {
        if !plan.is_read() {
            owner.extend(plan.old_keys().map(|key| (key, index)));
        }
    }

    loop {
        let mut changed = false;
        for (file, duplicate_of) in duplicates {
            if !stale.contains(duplicate_of) {
                continue;
            }
            let Some(&index) = owner.get(file) else {
                continue;
            };
            let plan = &mut plans[index];
            if matches!(plan.verdict, Verdict::Unchanged | Verdict::Touched(_)) {
                plan.verdict = Verdict::Read(Reason::DuplicateOfChanged);
                stale.extend(plan.old_keys());
                changed = true;
            }
        }
        if !changed {
            return;
        }
    }
}

/// Whether the file a record or key was made from is gone: not there, or
/// something other than a file now.
fn is_gone(path: &Path) -> bool {
    match std::fs::symlink_metadata(path) {
        // Still a file, though the walk didn't come across it: it's below
        // a symbolic link, or a directory which couldn't be listed.
        Ok(meta) if meta.is_file() => false,
        Ok(_) => true,
        Err(err) => matches!(
            err.kind(),
            std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
        ),
    }
}

/// Remove what was imported from files under `root` which are gone. Returns
/// how many activities that was, and every key which was removed.
fn prune(
    conn: &mut rusqlite::Connection,
    root: &Path,
    plans: &[Planned],
    records: &HashMap<String, FileRecord>,
    known: &HashSet<String>,
) -> Result<(u32, HashSet<String>)> {
    let seen: HashSet<&str> = plans.iter().map(|plan| plan.path_str.as_str()).collect();

    // Keys which belong to a file that is there. Two files can share a
    // key, if a CSV gives both the same `activity_id`.
    let mut claimed: HashSet<String> = HashSet::new();
    for plan in plans {
        claimed.insert(plan.key.clone());
        claimed.extend(plan.old_keys());
    }

    // Keys which a file under another path accounts for.
    let mut recorded: HashSet<String> = HashSet::new();
    for record in records.values() {
        recorded.insert(record.key.clone());
        recorded.extend(record.keys());
    }

    // Each key to remove. With a time, only an activity which was stored
    // at that time is removed.
    let mut doomed: Vec<(String, Option<Option<String>>)> = vec![];
    let mut doomed_records: Vec<&str> = vec![];

    for record in records.values() {
        let record_path = Path::new(&record.path);
        if !record_path.starts_with(root) || seen.contains(record.path.as_str()) {
            continue;
        }
        if !is_gone(record_path) {
            tracing::warn!(
                path = ?record_path,
                "not pruned: the file is still there, but it wasn't found under the import \
                 path (is it below a symbolic link, or a directory which can't be read?)"
            );
            continue;
        }
        doomed_records.push(&record.path);

        let mut keys: Vec<String> = record.keys().collect();
        // And tracks left over from a run which was stopped.
        if record.key == record.path {
            keys.extend(
                known
                    .iter()
                    .filter(|key| split_track_key(key).is_some_and(|(base, _)| base == record.key))
                    .cloned(),
            );
        }
        for key in keys {
            if claimed.contains(&key) {
                continue;
            }
            // A key which isn't a path (`strava:<id>`) can have been
            // stored again since by something else. Then it's not this file's to remove.
            let guard =
                (key == record.key && record.key != record.path).then(|| record.stored_at.clone());
            doomed.push((key, guard));
        }
    }

    // Activities stored from files under `root` with no record, by a run
    // which was stopped. Their keys are their paths.
    for key in known {
        let base = split_track_key(key).map_or(key.as_str(), |(base, _)| base);
        let base_path = Path::new(base);
        if !base_path.is_absolute()
            || !base_path.starts_with(root)
            || seen.contains(base)
            || claimed.contains(key)
            || recorded.contains(key)
            || records.contains_key(base)
        {
            continue;
        }
        if is_gone(base_path) {
            doomed.push((key.clone(), None));
        }
    }

    doomed.sort();
    doomed.dedup();

    let tx = write_transaction(conn)?;
    let mut pruned = 0;
    let mut gone = HashSet::new();
    for (key, guard) in doomed {
        let stored: Option<(Option<String>, Option<String>)> = tx
            .prepare_cached("SELECT title, created_at FROM activities WHERE file = ?")?
            .query_row(params![key], |row| Ok((row.get(0)?, row.get(1)?)))
            .optional()?;

        if let Some((title, created_at)) = stored {
            if let Some(stored_at) = guard
                && (stored_at.is_none() || stored_at != created_at)
            {
                tracing::warn!(
                    file = key,
                    "not pruned: this activity was stored again by something else after \
                     it was imported from a file"
                );
                continue;
            }
            tracing::info!(
                file = key,
                title = title.as_deref().unwrap_or(""),
                "pruned, its file no longer exists"
            );
            pruned += 1;
        }

        delete_tx(&tx, &key)?;
        tx.prepare_cached("DELETE FROM duplicate_activities WHERE file = ?")?
            .execute(params![key])?;
        gone.insert(key);
    }
    for path in doomed_records {
        tx.prepare_cached("DELETE FROM import_files WHERE path = ?")?
            .execute(params![path])?;
    }
    tx.commit()?;

    Ok((pruned, gone))
}

/// Read one file, and send what's in it to the writer.
fn read_planned(
    plan: &Planned,
    tx: &mut mpsc::SyncSender<Message>,
    prop_source: &PropertySource,
    options: &ImportOptions,
    scan_start_ns: i64,
    counters: &Counters,
) -> Result<()> {
    let path = &plan.path;
    let send = |tx: &mpsc::SyncSender<Message>, message: Message| {
        tx.send(message)
            .map_err(|_| anyhow!("DB writer finished before activity reader"))
    };
    // Nothing could be read: what is stored stays, and so does the record,
    // so the file is tried again next time.
    let nothing_read = |tx: &mpsc::SyncSender<Message>| {
        send(
            tx,
            Message::Done {
                record: None,
                old_key: plan.old_key.clone(),
                old_tracks: plan.old_tracks.clone(),
            },
        )
    };

    let Some((media_type, comp)) = path
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(get_file_type)
    else {
        return Ok(());
    };

    let opened = File::open(path).and_then(|file| Ok((file.try_clone()?, file)));
    let (mut rest, file) = match opened {
        Ok(files) => files,
        Err(err) => {
            tracing::error!(?path, %err, "failed to read activity");
            add(&counters.failed, 1);
            return nothing_read(tx);
        }
    };

    let hasher = Arc::new(Mutex::new(Sha256::new()));
    let activities = read_all(
        HashingReader {
            file,
            hasher: hasher.clone(),
        },
        media_type,
        comp,
        !options.skip_virtual,
    );

    // A file stored with no record, read without a CSV, may have been
    // stored with one. There's no telling which of its properties came
    // from it, so they all stay.
    let keep_stored_properties =
        matches!(plan.verdict, Verdict::Read(Reason::NoRecord)) && !prop_source.is_given();

    // The first activity is stored under the plain file key. Hold it back
    // until the rest of the file is in, so that of two identical tracks in
    // one file, the same one is kept every time.
    let mut first = None;
    let mut count = 0;
    let mut kept: Vec<usize> = vec![];
    let mut failed_tracks: Vec<usize> = vec![];

    for (index, activity) in activities.enumerate() {
        count += 1;
        let key = track_key(&plan.key, index);

        let mut activity = match activity {
            Ok(Some(activity)) => activity,
            Ok(None) => {
                tracing::trace!(?path, track = index + 1, "skipping, no track data");
                add(&counters.skipped, 1);
                add(&counters.skipped_no_track, 1);
                continue;
            }
            Err(err) => {
                tracing::error!(
                    ?path,
                    track = index + 1,
                    err = %format_args!("{err:#}"),
                    "failed to read activity"
                );
                add(&counters.failed, 1);
                failed_tracks.push(index + 1);
                continue;
            }
        };

        tracing::trace!(?path, track = index + 1, "importing activity");

        // Merge with activity properties
        let mut has_csv_type = false;
        if let Some(row) = &plan.row {
            for (k, v) in row {
                activity.properties.insert(k.clone(), v.clone());
            }
            has_csv_type = row.contains_key(activity_type::ACTIVITY_TYPE);
        }

        // The type given for the whole run overrides what the file says,
        // but not the CSV, which is about this file.
        if let Some(ty) = &options.activity_type
            && !has_csv_type
        {
            activity_type::set(&mut activity.properties, ty);
        }

        kept.push(index + 1);
        let message = Message::Activity {
            key,
            activity: Box::new(activity),
            keep_stored_properties,
        };
        if index == 0 {
            first = Some(message);
        } else {
            send(tx, message)?;
        }
    }

    if count == 0 {
        tracing::trace!(?path, "skipping, no track data");
        add(&counters.skipped, 1);
        add(&counters.skipped_no_track, 1);
    }

    // The parsers stop where the activity ends, which can be short of the
    // end of the file. Hash what's left.
    let sha256 = {
        let mut hasher = hasher.lock().map_err(|_| anyhow!("hasher poisoned"))?;
        match hash_rest(&mut rest, &mut hasher) {
            Ok(()) => Some(hasher.clone().finalize().to_vec()),
            Err(err) => {
                tracing::error!(?path, %err, "failed to read activity to its end");
                None
            }
        }
    };

    if let Some(first) = first {
        send(tx, first)?;
    }

    let Some(sha256) = sha256 else {
        if kept.is_empty() {
            add(&counters.failed, 1);
        }
        return nothing_read(tx);
    };
    if kept.is_empty() && !failed_tracks.is_empty() {
        return nothing_read(tx);
    }

    // After a partial read, what is stored for the tracks which couldn't be
    // read, and for any there may be after where reading stopped, stays.
    if !failed_tracks.is_empty() && plan.old_key.as_deref() == Some(plan.key.as_str()) {
        kept.extend(
            plan.old_tracks
                .iter()
                .filter(|n| failed_tracks.contains(n) || **n > count),
        );
        kept.sort_unstable();
        kept.dedup();
    }

    // If the file was written to while it was being read, its time isn't
    // recorded, so that it's hashed next time whatever its time says.
    let stat_now = std::fs::metadata(path).map(|meta| Stat::of(&meta)).ok();
    let mtime_ns = match stat_now {
        Some(now) if now == plan.stat => plan.stat.settled_mtime(scan_start_ns),
        _ => None,
    };

    send(
        tx,
        Message::Done {
            record: Some(Box::new(FileRecord {
                path: plan.path_str.clone(),
                key: plan.key.clone(),
                size: plan.stat.size,
                mtime_ns,
                sha256,
                join_row: plan.row_json.clone(),
                tracks: count,
                kept,
                failed: failed_tracks.len().try_into().unwrap_or(u32::MAX),
                keep_virtual: !options.skip_virtual,
                stored_at: None,
            })),
            old_key: plan.old_key.clone(),
            old_tracks: plan.old_tracks.clone(),
        },
    )
}

/// Which count an activity stored in this run went to.
#[derive(Clone, Copy)]
enum Counted {
    Imported,
    Updated,
}

/// The one thread which writes: stores the activities as they're read, and
/// finishes each file off once all of it is in.
fn write_all(
    conn: &mut rusqlite::Connection,
    rx: mpsc::Receiver<Message>,
    config: &Config,
    mut stale: HashSet<String>,
    counters: &Counters,
) -> Result<()> {
    // Files are read in parallel, so identical ones arrive in any order. Of
    // the copies stored in this run, keep the one whose key sorts first, so
    // that the outcome is the same every time.
    let mut stored_in_this_run: HashMap<String, Counted> = HashMap::new();

    let count = |counted: Counted, by: i32| {
        let counter = match counted {
            Counted::Imported => &counters.imported,
            Counted::Updated => &counters.updated,
        };
        if by > 0 {
            counter.fetch_add(1, Ordering::Relaxed);
        } else {
            counter.fetch_sub(1, Ordering::Relaxed);
        }
    };

    for message in rx {
        match message {
            Message::Activity {
                key,
                mut activity,
                keep_stored_properties,
            } => {
                let stored: Option<Option<String>> = conn
                    .prepare_cached(
                        "SELECT iif(?2, json(properties), NULL) FROM activities WHERE file = ?1",
                    )?
                    .query_row(params![key, keep_stored_properties], |row| row.get(0))
                    .optional()?;
                let counted = match stored {
                    Some(_) => Counted::Updated,
                    None => Counted::Imported,
                };
                if let Some(Some(json)) = stored
                    && let Ok(properties) = serde_json::from_str::<HashMap<String, Value>>(&json)
                {
                    activity.properties.extend(properties);
                }

                let prefer_new = |existing: &str| {
                    stored_in_this_run.contains_key(existing) && key.as_str() < existing
                };
                let is_stale = |existing: &str| stale.contains(existing);
                let upserted =
                    upsert_unique_with(conn, &key, *activity, config, prefer_new, is_stale)
                        .with_context(|| format!("failed to import {key}"))?;

                // Whatever became of it, this key is up to date now.
                stale.remove(&key);

                match upserted {
                    Upserted::Stored(_) => {
                        count(counted, 1);
                        stored_in_this_run.insert(key, counted);
                    }
                    Upserted::Displaced {
                        displaced, kind, ..
                    } => {
                        tracing::trace!(
                            file = displaced,
                            duplicate_of = key,
                            kind = kind.as_str(),
                            "skipping, duplicate of another activity"
                        );
                        if let Some(was) = stored_in_this_run.remove(&displaced) {
                            count(was, -1);
                        }
                        add(&counters.duplicates, 1);
                        count(counted, 1);
                        stored_in_this_run.insert(key, counted);
                    }
                    Upserted::Duplicate { of, kind } => {
                        add(&counters.duplicates, 1);
                        if matches!(counted, Counted::Updated) {
                            // Not silently: something which was stored is
                            // gone.
                            tracing::info!(
                                file = key,
                                duplicate_of = of,
                                kind = kind.as_str(),
                                "this file changed into a copy of another activity, so what \
                                 was stored for it was removed, and it's counted as a duplicate"
                            );
                            add(&counters.became_duplicates, 1);
                        } else {
                            tracing::trace!(
                                file = key,
                                duplicate_of = of,
                                kind = kind.as_str(),
                                "skipping, duplicate of another activity"
                            );
                        }
                    }
                }
            }

            Message::Done {
                record,
                old_key,
                old_tracks,
            } => {
                let Some(mut record) = record else {
                    continue;
                };

                let new_keys: HashSet<String> = record.keys().collect();
                let tx = write_transaction(conn)?;

                // What the file no longer has: tracks which are gone or
                // empty now, and everything under a key it no longer goes
                // by. Not a key which another file has stored since.
                if let Some(old_key) = &old_key {
                    for n in &old_tracks {
                        let key = track_key(old_key, n - 1);
                        if new_keys.contains(&key) || !stale.remove(&key) {
                            continue;
                        }
                        tracing::trace!(file = key, "removing, no longer in its file");
                        delete_tx(&tx, &key)?;
                        tx.prepare_cached("DELETE FROM duplicate_activities WHERE file = ?")?
                            .execute(params![key])?;
                    }
                }

                record.stored_at = tx
                    .prepare_cached("SELECT created_at FROM activities WHERE file = ?")?
                    .query_row(params![record.key], |row| row.get(0))
                    .optional()?
                    .flatten();
                save_record(&tx, &record)?;
                tx.commit()?;
            }
        }
    }

    Ok(())
}

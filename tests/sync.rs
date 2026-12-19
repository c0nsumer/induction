//! `induction import` keeps a directory in step with the database.
//!
//! The oracle for nearly everything here: after `import <dir> --prune`, what
//! is stored must be what a fresh import of the directory, as it is now, into
//! a new database gives. See `World::check`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use induction::activity::{self, ImportOptions, ImportSummary, PropertySource, RawActivity};
use induction::db::{ActivityFilter, Database};
use induction::raster;
use induction::tile::Tile;
use serde_json::{Value, json};

// Generating files

/// One `<trk>`: its points come from `seed`, everything else is metadata.
#[derive(Clone, Debug, PartialEq)]
struct Trk {
    seed: u32,
    name: String,
    ty: Option<String>,
    /// Shifts every point by about a third of a meter: another recording of
    /// the same ride, as a re-export through another program gives.
    jitter: bool,
}

fn trk(seed: u32) -> Trk {
    Trk {
        seed,
        name: format!("Ride {seed}"),
        ty: None,
        jitter: false,
    }
}

impl Trk {
    fn named(mut self, name: &str) -> Self {
        self.name = name.to_owned();
        self
    }

    fn typed(mut self, ty: &str) -> Self {
        self.ty = Some(ty.to_owned());
        self
    }

    fn jittered(mut self) -> Self {
        self.jitter = true;
        self
    }

    fn points(&self) -> Vec<(f64, f64, String)> {
        (0..30)
            .map(|i| {
                let jitter = if self.jitter && i % 2 == 1 { 3e-6 } else { 0.0 };
                let lat = 42.40 + f64::from(self.seed % 20) * 0.004 + f64::from(i) * 0.0005;
                let lon = -83.20 + f64::from(self.seed / 20) * 0.004 + f64::from(i) * 0.0003;
                let time = format!(
                    "2024-{:02}-{:02}T10:{:02}:{:02}Z",
                    1 + (self.seed / 28) % 12,
                    1 + self.seed % 28,
                    i / 6,
                    (i % 6) * 10
                );
                (lat + jitter, lon + jitter, time)
            })
            .collect()
    }
}

/// How a GPX file is written.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Shape {
    /// Nothing but points and times.
    Plain,
    /// As `rubitrack-export` writes them: its name and version in `creator`,
    /// and heart rate, cadence, temperature, and power on every point.
    Export(&'static str),
}

fn gpx(tracks: &[Trk], shape: Shape) -> String {
    let mut xml = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    match shape {
        Shape::Plain => xml.push_str("<gpx version=\"1.1\" creator=\"test\">\n"),
        Shape::Export(version) => xml.push_str(&format!(
            "<gpx version=\"1.1\" creator=\"rubitrack-export {version}\" \
             xmlns=\"http://www.topografix.com/GPX/1/1\" \
             xmlns:gpxtpx=\"http://www.garmin.com/xmlschemas/TrackPointExtension/v1\">\n"
        )),
    }
    for track in tracks {
        xml.push_str(&format!("<trk><name>{}</name>", track.name));
        if let Some(ty) = &track.ty {
            xml.push_str(&format!("<type>{ty}</type>"));
        }
        xml.push_str("<trkseg>\n");
        for (i, (lat, lon, time)) in track.points().iter().enumerate() {
            xml.push_str(&format!(
                "<trkpt lat=\"{lat:.7}\" lon=\"{lon:.7}\"><ele>{}</ele><time>{time}</time>",
                200 + i
            ));
            if let Shape::Export(_) = shape {
                xml.push_str(&format!(
                    "<extensions><gpxtpx:TrackPointExtension><gpxtpx:hr>{}</gpxtpx:hr>\
                     <gpxtpx:cad>{}</gpxtpx:cad><gpxtpx:atemp>21.5</gpxtpx:atemp>\
                     </gpxtpx:TrackPointExtension><power>{}</power></extensions>",
                    120 + i,
                    80 + i % 7,
                    180 + i * 3
                ));
            }
            xml.push_str("</trkpt>\n");
        }
        xml.push_str("</trkseg></trk>\n");
    }
    xml.push_str("</gpx>\n");
    xml
}

fn plain(seed: u32) -> String {
    gpx(&[trk(seed)], Shape::Plain)
}

/// A TCX file with no positions in it, as an indoor ride is exported.
fn tcx_without_positions(seed: u32) -> String {
    let mut xml = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <TrainingCenterDatabase xmlns=\"http://www.garmin.com/xmlschemas/TrainingCenterDatabase/v2\">\n\
         <Activities><Activity Sport=\"Biking\">\n",
    );
    xml.push_str(&format!(
        "<Id>2024-02-{:02}T08:00:00Z</Id><Lap StartTime=\"2024-02-{:02}T08:00:00Z\"><Track>\n",
        1 + seed % 28,
        1 + seed % 28
    ));
    for i in 0..10 {
        xml.push_str(&format!(
            "<Trackpoint><Time>2024-02-{:02}T08:00:{:02}Z</Time>\
             <HeartRateBpm><Value>{}</Value></HeartRateBpm></Trackpoint>\n",
            1 + seed % 28,
            i * 5,
            130 + i
        ));
    }
    xml.push_str("</Track></Lap></Activity></Activities></TrainingCenterDatabase>\n");
    xml
}

fn gzip(content: &[u8]) -> Vec<u8> {
    let mut encoder = flate2::write::GzEncoder::new(vec![], flate2::Compression::default());
    encoder.write_all(content).unwrap();
    encoder.finish().unwrap()
}

fn fixture(name: &str) -> Vec<u8> {
    fs::read(Path::new("tests/fixtures/activities").join(name)).unwrap()
}

// What is stored

#[derive(Debug, Clone, PartialEq)]
struct Stored {
    title: Option<String>,
    start_time: Option<String>,
    properties: Value,
    content_hash: Option<String>,
    tiles: Vec<(i64, i64, i64, Vec<u8>)>,
}

#[derive(Debug, Clone, PartialEq)]
struct Snapshot {
    activities: BTreeMap<String, Stored>,
    duplicates: BTreeMap<String, String>,
    /// A few rendered tiles, as PNGs.
    rendered: Vec<Option<Vec<u8>>>,
}

fn snapshot(db: &Database) -> Snapshot {
    let conn = db.connection().unwrap();
    let mut activities = BTreeMap::new();
    let mut stmt = conn
        .prepare(
            "SELECT id, file, title, start_time, json(properties), content_hash \
             FROM activities",
        )
        .unwrap();
    let mut rows = stmt.query([]).unwrap();
    while let Some(row) = rows.next().unwrap() {
        let id: i64 = row.get(0).unwrap();
        let properties: String = row.get(4).unwrap();
        let mut tiles_stmt = conn
            .prepare_cached("SELECT z, x, y, coords FROM activity_tiles WHERE activity_id = ?")
            .unwrap();
        let mut tiles: Vec<(i64, i64, i64, Vec<u8>)> = tiles_stmt
            .query_map([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        tiles.sort();
        activities.insert(
            row.get::<_, String>(1).unwrap(),
            Stored {
                title: row.get(2).unwrap(),
                start_time: row.get(3).unwrap(),
                properties: serde_json::from_str(&properties).unwrap(),
                content_hash: row.get(5).unwrap(),
                tiles,
            },
        );
    }

    // No tile belongs to an activity which isn't there.
    let orphans: i64 = conn
        .query_row(
            "SELECT count(*) FROM activity_tiles \
             WHERE activity_id NOT IN (SELECT id FROM activities)",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(orphans, 0, "tiles left behind");

    drop(rows);
    drop(stmt);
    let duplicates = {
        let mut stmt = conn
            .prepare("SELECT file, duplicate_of FROM duplicate_activities")
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
    };
    drop(conn);

    let config = db.load_config().unwrap();
    let filter = ActivityFilter::new(None, None, None);
    // The world, the region, and where the tracks are.
    let rendered = [
        Tile::new(1, 1, 2),
        Tile::new(17, 23, 6),
        Tile::new(275, 377, 10),
        Tile::new(275, 378, 10),
    ]
    .into_iter()
    .map(|tile| {
        raster::rasterize_tile(tile, 512, &filter, db, &config)
            .unwrap()
            .map(|raster| raster.encode_png(&raster::PINKISH.gradient))
    })
    .collect();

    Snapshot {
        activities,
        duplicates,
        rendered,
    }
}

/// Compare what an import into an existing database left with what a fresh
/// import gives.
///
/// Where the same activity is in two files, which of them is stored and
/// which is recorded as the duplicate can legitimately differ: a fresh
/// import keeps the copy whose name sorts first, while an existing database
/// keeps the copy it already has. So: the same keys are accounted for
/// (stored or duplicate), the same tracks are stored and render the same,
/// and every key which is stored in both is stored the same.
///
/// With fuzzy duplicates skipped, the two copies aren't point for point the
/// same, so `near` leaves out comparing the tracks themselves: the same
/// number are stored.
fn assert_same(synced: &Snapshot, fresh: &Snapshot, near: bool, what: &str) {
    let keys = |s: &Snapshot| -> BTreeSet<String> {
        s.activities
            .keys()
            .chain(s.duplicates.keys())
            .cloned()
            .collect()
    };
    assert_eq!(keys(synced), keys(fresh), "{what}: keys accounted for");

    let contents = |s: &Snapshot| {
        let mut contents: Vec<_> = s
            .activities
            .values()
            .map(|a| (a.content_hash.clone(), a.tiles.clone()))
            .collect();
        contents.sort();
        contents
    };
    if near {
        assert_eq!(
            synced.activities.len(),
            fresh.activities.len(),
            "{what}: how many are stored"
        );
    } else {
        assert_eq!(contents(synced), contents(fresh), "{what}: stored tracks");
        assert!(
            synced.rendered == fresh.rendered,
            "{what}: rendered tiles differ"
        );
    }

    for (key, stored) in &synced.activities {
        if let Some(expected) = fresh.activities.get(key) {
            assert_eq!(stored, expected, "{what}: {key}");
        }
    }

    if synced.duplicates.is_empty() && fresh.duplicates.is_empty() {
        assert_eq!(synced.activities, fresh.activities, "{what}");
    }
}

// A directory, and a database kept in step with it

#[derive(Clone, Default)]
struct Opts {
    fuzzy_duplicates: bool,
    skip_virtual: bool,
    activity_type: Option<String>,
}

/// The columns, and each file's cells.
type Csv = (Vec<&'static str>, BTreeMap<String, Vec<String>>);

struct World {
    tmp: tempfile::TempDir,
    /// The directory which is imported.
    dir: PathBuf,
    db: Database,
    /// `(columns, rows by file name)` of the `--join` CSV, if there is one.
    csv: Option<Csv>,
    opts: Opts,
    /// Directories which are imported before `dir`, without `--prune`.
    others: Vec<PathBuf>,
    /// A database to do every fresh import into, emptied before each,
    /// rather than a new one each time. For the tests which do hundreds:
    /// every database has a pool of threads of its own.
    scratch: Option<Database>,
}

fn import(
    db: &Database,
    dir: &Path,
    csv: Option<&Path>,
    opts: &Opts,
    prune: bool,
) -> anyhow::Result<ImportSummary> {
    let mut config = db.load_config()?;
    config.fuzzy_duplicates = opts.fuzzy_duplicates;
    db.save_config(&config)?;

    let source = match csv {
        Some(csv) => PropertySource::from_csv(csv)?,
        None => PropertySource::default(),
    };
    let options = ImportOptions {
        skip_virtual: opts.skip_virtual,
        activity_type: opts.activity_type.clone(),
        prune,
        progress: false,
    };
    activity::import_path(dir, db, &config, &source, &options)
}

fn summary(imported: u32, updated: u32, skipped: u32) -> ImportSummary {
    ImportSummary {
        imported,
        updated,
        skipped,
        ..ImportSummary::default()
    }
}

impl World {
    fn new() -> World {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let dir = root.join("acts");
        fs::create_dir(&dir).unwrap();
        let db = Database::new(&root.join("db.sqlite3")).unwrap();
        World {
            tmp,
            dir,
            db,
            csv: None,
            opts: Opts::default(),
            others: vec![],
            scratch: None,
        }
    }

    fn root(&self) -> PathBuf {
        self.tmp.path().canonicalize().unwrap()
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    fn key(&self, name: &str) -> String {
        self.path(name).to_str().unwrap().to_owned()
    }

    /// Write a file, and make it look as if that was a while ago, so that
    /// its time is trusted. See `settle`.
    fn write(&self, name: &str, content: impl AsRef<[u8]>) {
        let path = self.path(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, content).unwrap();
        self.settle(name, 3600);
    }

    /// Write a file and leave its time at now, as a file which was only
    /// just written has it.
    fn write_now(&self, name: &str, content: impl AsRef<[u8]>) {
        let path = self.path(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, content).unwrap();
    }

    /// Set a file's modification time to `seconds` ago.
    fn settle(&self, name: &str, seconds: u64) {
        let time = SystemTime::now() - Duration::from_secs(seconds);
        fs::File::options()
            .write(true)
            .open(self.path(name))
            .unwrap()
            .set_modified(time)
            .unwrap();
    }

    fn remove(&self, name: &str) {
        fs::remove_file(self.path(name)).unwrap();
    }

    fn csv_path(&self) -> PathBuf {
        self.dir.join("induction.csv")
    }

    fn set_columns(&mut self, columns: &[&'static str]) {
        self.csv = Some((columns.to_vec(), BTreeMap::new()));
        self.write_csv();
    }

    fn set_row(&mut self, name: &str, cells: &[&str]) {
        let (columns, rows) = self.csv.as_mut().unwrap();
        assert_eq!(columns.len(), cells.len());
        rows.insert(
            name.to_owned(),
            cells.iter().map(|c| c.to_string()).collect(),
        );
        self.write_csv();
    }

    fn remove_row(&mut self, name: &str) {
        self.csv.as_mut().unwrap().1.remove(name);
        self.write_csv();
    }

    fn write_csv(&self) {
        let (columns, rows) = self.csv.as_ref().unwrap();
        let mut writer = csv::Writer::from_path(self.csv_path()).unwrap();
        let mut header = vec!["filename"];
        header.extend(columns);
        writer.write_record(&header).unwrap();
        for (name, cells) in rows {
            let mut record = vec![name.clone()];
            record.extend(cells.iter().cloned());
            writer.write_record(&record).unwrap();
        }
        writer.flush().unwrap();
    }

    fn join(&self) -> Option<PathBuf> {
        self.csv.as_ref().map(|_| self.csv_path())
    }

    /// `import <dir> [--join csv] --prune`
    fn sync(&self) -> ImportSummary {
        import(
            &self.db,
            &self.dir,
            self.join().as_deref(),
            &self.opts,
            true,
        )
        .unwrap()
    }

    /// The same without `--prune`.
    fn sync_without_prune(&self) -> ImportSummary {
        import(
            &self.db,
            &self.dir,
            self.join().as_deref(),
            &self.opts,
            false,
        )
        .unwrap()
    }

    /// What a fresh import of everything, as it is now, gives.
    fn fresh(&self) -> Snapshot {
        let dir = tempfile::tempdir().unwrap();
        let new;
        let db = match &self.scratch {
            Some(scratch) => {
                scratch.reset_activities().unwrap();
                scratch
            }
            None => {
                new = Database::new(&dir.path().join("fresh.sqlite3")).unwrap();
                &new
            }
        };
        for other in &self.others {
            import(db, other, None, &self.opts, false).unwrap();
        }
        import(db, &self.dir, self.join().as_deref(), &self.opts, false).unwrap();
        snapshot(db)
    }

    /// Sync, and compare with a fresh import.
    fn check(&self, what: &str) -> ImportSummary {
        let summary = self.sync();
        assert_same(
            &snapshot(&self.db),
            &self.fresh(),
            self.opts.fuzzy_duplicates,
            what,
        );

        // And once more: nothing is left to do.
        let again = self.sync();
        assert_eq!(
            (again.imported, again.updated, again.pruned),
            (0, 0, 0),
            "{what}: a second run finds nothing to do, {again:?}"
        );
        summary
    }

    fn stored(&self) -> Snapshot {
        snapshot(&self.db)
    }

    fn property(&self, name: &str, property: &str) -> Value {
        let snapshot = self.stored();
        let stored = snapshot
            .activities
            .get(&self.key(name))
            .unwrap_or_else(|| panic!("{name} is not stored"));
        stored
            .properties
            .get(property)
            .cloned()
            .unwrap_or(Value::Null)
    }

    /// `(key, created_at)`, to tell whether anything was stored again.
    fn created(&self) -> Vec<(String, String)> {
        let conn = self.db.connection().unwrap();
        let mut stmt = conn
            .prepare("SELECT file, created_at FROM activities ORDER BY file")
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
    }

    fn records(&self) -> i64 {
        self.db
            .connection()
            .unwrap()
            .query_row("SELECT count(*) FROM import_files", [], |r| r.get(0))
            .unwrap()
    }
}

// Changed files

#[test]
fn test_unchanged_files_are_not_stored_again() {
    let w = World::new();
    for seed in 0..5 {
        w.write(&format!("{seed}.gpx"), plain(seed));
    }
    assert_eq!(w.check("first import"), summary(5, 0, 0));
    let created = w.created();
    let rendered = w.stored().rendered;
    // The tracks are less than a pixel long on the world's tile, so nothing
    // is drawn there, and it's as empty as one without activities.
    assert!(rendered[0].is_none());
    assert!(
        rendered[2].is_some() || rendered[3].is_some(),
        "tiles have something in them"
    );

    assert_eq!(w.sync(), summary(0, 0, 5));
    assert_eq!(w.created(), created);
}

#[test]
fn test_edited_points_are_imported_again() {
    let w = World::new();
    w.write("a.gpx", plain(1));
    w.write("b.gpx", plain(2));
    w.check("first import");
    let before = w.stored();

    w.write("a.gpx", plain(3));
    assert_eq!(w.check("edited points"), summary(0, 1, 1));

    let after = w.stored();
    assert_ne!(
        before.activities[&w.key("a.gpx")].content_hash,
        after.activities[&w.key("a.gpx")].content_hash
    );
    assert_eq!(
        before.activities[&w.key("b.gpx")],
        after.activities[&w.key("b.gpx")]
    );
}

#[test]
fn test_edited_metadata_is_imported_again() {
    let w = World::new();
    w.write(
        "a.gpx",
        gpx(&[trk(1).named("Before").typed("running")], Shape::Plain),
    );
    w.check("first import");
    assert_eq!(w.property("a.gpx", "activity_type"), "running");

    w.write(
        "a.gpx",
        gpx(&[trk(1).named("After").typed("hiking")], Shape::Plain),
    );
    assert_eq!(w.check("edited metadata"), summary(0, 1, 0));
    let stored = &w.stored().activities[&w.key("a.gpx")];
    assert_eq!(stored.title.as_deref(), Some("After"));
    assert_eq!(w.property("a.gpx", "activity_type"), "hiking");
}

#[test]
fn test_touched_file_is_hashed_not_imported() {
    let w = World::new();
    w.write("a.gpx", plain(1));
    w.check("first import");
    let created = w.created();

    // Another time, the same bytes.
    w.settle("a.gpx", 1800);
    assert_eq!(w.check("touched"), summary(0, 0, 1));
    assert_eq!(w.created(), created);

    // The same size and another time, other bytes.
    w.write("a.gpx", plain(1).replace("Ride 1", "Ride 9"));
    w.settle("a.gpx", 900);
    assert_eq!(w.check("same size"), summary(0, 1, 0));
}

#[test]
fn test_odd_modification_times() {
    let w = World::new();
    w.write("epoch.gpx", plain(1));
    w.write("future.gpx", plain(2));
    w.write_now("now.gpx", plain(3));

    let set = |name: &str, time: SystemTime| {
        fs::File::options()
            .write(true)
            .open(w.path(name))
            .unwrap()
            .set_modified(time)
            .unwrap();
    };
    let future = SystemTime::now() + Duration::from_secs(86400 * 365);
    set("epoch.gpx", SystemTime::UNIX_EPOCH);
    set("future.gpx", future);
    assert_eq!(w.check("first import"), summary(3, 0, 0));
    assert_eq!(w.sync(), summary(0, 0, 3));

    // A file whose time is in the future, or is right now, can change
    // without its time or size changing. It's hashed every time.
    for name in ["future.gpx", "now.gpx", "epoch.gpx"] {
        let content = fs::read_to_string(w.path(name)).unwrap();
        fs::write(w.path(name), content.replace("Ride", "Walk")).unwrap();
    }
    set("future.gpx", future);
    assert_eq!(w.check("changed in place"), summary(0, 3, 0));

    // Before 1970.
    set(
        "epoch.gpx",
        SystemTime::UNIX_EPOCH - Duration::from_secs(1000),
    );
    assert_eq!(w.check("before the epoch"), summary(0, 0, 3));
}

#[test]
fn test_rewriting_every_file_updates_without_changing_tracks() {
    let mut w = World::new();
    w.set_columns(&["activity_type", "notes"]);
    for seed in 0..12 {
        let name = format!("{seed:08X}-AAAA.gpx");
        w.write(&name, gpx(&[trk(seed)], Shape::Export("0.2.0")));
        w.set_row(&name, &["cycling", &format!("note {seed}")]);
        // What the exporter writes beside it.
        w.write(&format!("{seed:08X}-AAAA.json"), "{}");
    }
    // Rides with no positions are exported as TCX.
    w.write("FFFF0001-AAAA.tcx", tcx_without_positions(1));
    w.write("activities.csv", "id,name\n1,x\n");

    // 12 rides. The TCX has nothing in it, and 14 files aren't activities.
    assert_eq!(w.check("first import"), summary(12, 0, 15));
    let before = w.stored();
    assert_eq!(w.sync(), summary(0, 0, 27));

    // After an upgrade the exporter writes every file again, with one
    // attribute different. The points and times are the same.
    for seed in 0..12 {
        let name = format!("{seed:08X}-AAAA.gpx");
        w.write(&name, gpx(&[trk(seed)], Shape::Export("0.2.1")));
    }
    assert_eq!(w.check("rewritten"), summary(0, 12, 15));

    let after = w.stored();
    assert_eq!(before, after, "nothing about the activities changed");
    assert!(after.duplicates.is_empty());
}

#[test]
fn test_extensions_do_not_change_what_is_parsed() {
    let parse = |xml: String| -> RawActivity {
        activity::read(
            std::io::Cursor::new(xml.into_bytes()),
            activity::MediaType::Gpx,
            activity::Compression::None,
        )
        .unwrap()
        .unwrap()
    };
    let track = trk(7).typed("cycling");
    let plain = parse(gpx(std::slice::from_ref(&track), Shape::Plain));
    let exported = parse(gpx(&[track], Shape::Export("0.2.0")));

    assert_eq!(plain.tracks, exported.tracks);
    assert_eq!(plain.point_times, exported.point_times);
    assert_eq!(plain.start_time, exported.start_time);
    assert_eq!(plain.title, exported.title);
    assert_eq!(plain.tracks.0[0].0.len(), 30);
}

#[test]
fn test_files_with_nothing_to_store_are_remembered() {
    let mut w = World::new();
    w.opts.skip_virtual = true;
    w.write("indoor.tcx", tcx_without_positions(1));
    w.write("virtual.fit", fixture("virtual/virtual-ride.fit"));
    w.write("ride.gpx", plain(1));
    w.write("broken.gpx", "<gpx><trk><trkseg><trkpt lat=\"1\"");

    let first = w.check("first import");
    assert_eq!((first.imported, first.skipped, first.failed), (1, 2, 1));
    // The broken one isn't remembered: it's tried every time.
    assert_eq!(w.records(), 3);

    let again = w.sync();
    assert_eq!((again.imported, again.skipped, again.failed), (0, 3, 1));

    // A remembered file which changes is read again.
    w.write("indoor.tcx", tcx_without_positions(2));
    let changed = w.check("changed");
    assert_eq!(
        (changed.imported, changed.updated, changed.skipped),
        (0, 0, 3)
    );

    // And so is one which was skipped as virtual, once those are kept.
    w.opts.skip_virtual = false;
    let kept = w.check("keep virtual");
    assert_eq!((kept.imported, kept.updated), (1, 0));
    assert_eq!(w.property("virtual.fit", "virtual"), true);

    // Skipping them later doesn't take it away again.
    w.opts.skip_virtual = true;
    let later = w.sync();
    assert_eq!((later.imported, later.updated, later.pruned), (0, 0, 0));
    assert!(w.stored().activities.contains_key(&w.key("virtual.fit")));
}

#[test]
fn test_unparseable_replacement_keeps_what_is_stored() {
    let w = World::new();
    w.write("a.gpx", plain(1));
    w.write("b.fit", fixture("sample.fit"));
    w.write("c.gpx", plain(3));
    w.check("first import");
    let before = w.stored();

    w.write(
        "a.gpx",
        "<gpx><trk><name>cut off</name><trkseg><trkpt lat=\"1\"",
    );
    w.write("b.fit", "nor is this a FIT file");
    for _ in 0..2 {
        let result = w.sync();
        assert_eq!((result.imported, result.updated), (0, 0), "{result:?}");
        assert_eq!((result.skipped, result.failed, result.pruned), (1, 2, 0));
        assert_eq!(w.stored(), before, "what was stored is kept");
    }

    // This is where a fresh import differs: it has nothing for them.
    let fresh = w.fresh();
    assert_eq!(fresh.activities.len(), 1);

    // Once they're fixed, they're read again. One comes back as it was
    // when it was stored, so there's nothing to do for it.
    w.write("a.gpx", plain(5));
    w.write("b.fit", fixture("sample.fit"));
    assert_eq!(w.check("fixed"), summary(0, 1, 2));

    // A well-formed file which has no tracks in it is not a file which
    // can't be read. It holds nothing now, so nothing is stored for it, as
    // after a fresh import.
    w.write(
        "a.gpx",
        "<?xml version=\"1.0\"?>\n<gpx version=\"1.1\"></gpx>\n",
    );
    w.write(
        "c.gpx",
        "<gpx><wpt lat=\"1\" lon=\"2\"/><trk><name>Empty</name><trkseg></trkseg></trk></gpx>",
    );
    let emptied = w.check("no tracks");
    assert_eq!((emptied.updated, emptied.failed), (0, 0));
    assert_eq!(w.stored().activities.len(), 1);
}

#[test]
fn test_swapped_and_identical_files() {
    let w = World::new();
    w.write("a.gpx", plain(1));
    w.write("b.gpx", plain(2));
    w.write("c.gpx", plain(3));
    w.check("first import");

    // Each now holds what the other did. Neither is a duplicate of the
    // other's old copy.
    w.write("a.gpx", plain(2));
    w.write("b.gpx", plain(1));
    assert_eq!(w.check("swapped"), summary(0, 2, 1));
    assert!(w.stored().duplicates.is_empty());

    // Two files become the same.
    w.write("b.gpx", plain(2));
    let same = w.check("identical");
    assert_eq!((same.imported, same.updated, same.duplicates), (0, 0, 1));
    assert_eq!(w.stored().duplicates[&w.key("b.gpx")], w.key("a.gpx"));
    assert_eq!(w.stored().activities.len(), 2);

    // And stop being the same: from either side.
    w.write("b.gpx", plain(4));
    assert_eq!(w.check("b differs again"), summary(1, 0, 2));
    w.write("b.gpx", plain(2));
    w.check("identical again");
    w.write("a.gpx", plain(5));
    let apart = w.check("a differs");
    assert_eq!((apart.imported, apart.updated, apart.skipped), (1, 1, 1));
    assert!(w.stored().duplicates.is_empty());
    assert_eq!(w.stored().activities.len(), 3);

    // Three the same, then all different, all at once.
    for name in ["a.gpx", "b.gpx", "c.gpx"] {
        w.write(name, plain(9));
    }
    let all_same = w.check("three identical");
    assert_eq!(all_same.duplicates, 2);
    assert_eq!(w.stored().activities.len(), 1);
    for (seed, name) in ["a.gpx", "b.gpx", "c.gpx"].iter().enumerate() {
        w.write(name, plain(20 + seed as u32));
    }
    w.check("three different");
    assert_eq!(w.stored().activities.len(), 3);
}

#[test]
fn test_moved_file() {
    let w = World::new();
    w.write("2023/a.gpx", plain(1));
    w.write("b.gpx", plain(2));
    w.check("first import");

    fs::create_dir(w.path("2024")).unwrap();
    fs::rename(w.path("2023/a.gpx"), w.path("2024/a.gpx")).unwrap();
    let moved = w.check("moved");
    assert_eq!((moved.imported, moved.pruned, moved.skipped), (1, 1, 1));
    let keys: Vec<_> = w.stored().activities.into_keys().collect();
    assert_eq!(keys, [w.key("2024/a.gpx"), w.key("b.gpx")]);

    // Without --prune the old name stays, and the new one is its duplicate.
    fs::rename(w.path("2024/a.gpx"), w.path("c.gpx")).unwrap();
    let kept = w.sync_without_prune();
    assert_eq!((kept.imported, kept.duplicates, kept.pruned), (0, 1, 0));
    assert!(w.stored().activities.contains_key(&w.key("2024/a.gpx")));

    // A later --prune sorts it out: the duplicate is all that's left of
    // the activity, so it's imported.
    let pruned = w.check("pruned later");
    assert_eq!((pruned.imported, pruned.pruned), (1, 1));
}

#[test]
fn test_empty_or_foreign_file_keeps_what_is_stored() {
    // What a copy which was cut short, or a failing disk, leaves behind:
    // nothing, or something which isn't the file at all. That's a file
    // which can't be read, not a file which holds no activity.
    let tcx = String::from_utf8(fixture("sample.tcx")).unwrap();
    let html = "<!DOCTYPE html>\n<html><body><p>503 Service Unavailable</p></body></html>\n";
    let cases: [(&str, Vec<u8>); 9] = [
        ("empty", vec![]),
        ("whitespace", b"  \n\t\n".to_vec()),
        ("text", b"this is not an activity file".to_vec()),
        ("zeroes", vec![0u8; 4096]),
        ("html", html.as_bytes().to_vec()),
        (
            "xml declaration only",
            b"<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n".to_vec(),
        ),
        ("another format", b"<kml><Document/></kml>".to_vec()),
        ("json", b"{\"activity\": 1}".to_vec()),
        (
            "binary",
            (0..2048u32).map(|i| (i * 37 % 251) as u8).collect(),
        ),
    ];

    for (what, bytes) in &cases {
        let w = World::new();
        w.write("ride.gpx", plain(1));
        w.write("zipped.gpx.gz", gzip(plain(2).as_bytes()));
        w.write("lap.tcx", &tcx);
        w.write("device.fit", fixture("sample.fit"));
        w.write("other.gpx", plain(3));
        assert_eq!(w.check("first import"), summary(5, 0, 0));
        let before = w.stored();

        w.write("ride.gpx", bytes);
        w.write("zipped.gpx.gz", gzip(bytes));
        w.write("lap.tcx", bytes);
        w.write("device.fit", bytes);
        for run in 0..2 {
            let result = w.sync();
            assert_eq!(
                (result.imported, result.updated, result.pruned),
                (0, 0, 0),
                "{what}, run {run}: {result:?}"
            );
            assert_eq!((result.skipped, result.failed), (1, 4), "{what}, run {run}");
            assert_eq!(
                w.stored(),
                before,
                "{what}, run {run}: what was stored is kept"
            );
        }
        assert_eq!(w.records(), 5, "{what}: the records are as they were");

        // A first import counts them as failed too, and stores nothing
        // for them.
        let fresh = w.fresh();
        assert_eq!(fresh.activities.len(), 1, "{what}");

        // Once the files are back, so is everything else.
        w.write("ride.gpx", plain(1));
        w.write("zipped.gpx.gz", gzip(plain(2).as_bytes()));
        w.write("lap.tcx", &tcx);
        w.write("device.fit", fixture("sample.fit"));
        let result = w.check("restored");
        assert_eq!(
            (result.imported, result.updated, result.failed),
            (0, 0, 0),
            "{what}"
        );
        assert_eq!(w.stored(), before, "{what}");
    }
}

#[test]
fn test_new_empty_or_foreign_file_is_failed_not_skipped() {
    let w = World::new();
    w.write("empty.gpx", "");
    w.write("empty.tcx", "");
    w.write("empty.fit", "");
    w.write("page.gpx", "<html><body>not found</body></html>");
    w.write("page.tcx", "<html><body>not found</body></html>");
    w.write("real.gpx", plain(1));
    // These are what they say they are, with nothing to import.
    w.write("no-tracks.gpx", "<gpx></gpx>");
    w.write("indoor.tcx", tcx_without_positions(1));

    for _ in 0..2 {
        let result = w.sync();
        assert_eq!(result.failed, 5, "tried every time: {result:?}");
    }
    assert_eq!(w.stored().activities.len(), 1);
    // The three which could be read are remembered. The others aren't.
    assert_eq!(w.records(), 3);
    assert_eq!(w.sync().skipped, 3);
}

// Multi-track files

#[test]
fn test_multi_track_file_gains_and_loses_tracks() {
    let w = World::new();
    let all = |seeds: &[u32]| {
        let tracks: Vec<Trk> = seeds.iter().map(|s| trk(*s)).collect();
        gpx(&tracks, Shape::Plain)
    };
    w.write("all.gpx", all(&[1, 2, 3]));
    w.write("one.gpx", plain(10));
    assert_eq!(w.check("first import"), summary(4, 0, 0));

    w.write("all.gpx", all(&[1, 2, 3, 4, 5]));
    assert_eq!(w.check("two more tracks"), summary(2, 3, 1));

    // The first goes, so every track moves up one.
    w.write("all.gpx", all(&[2, 3, 4, 5]));
    assert_eq!(w.check("first track removed"), summary(0, 4, 1));
    let keys: Vec<_> = w.stored().activities.into_keys().collect();
    assert_eq!(
        keys,
        [
            w.key("all.gpx"),
            format!("{}#2", w.key("all.gpx")),
            format!("{}#3", w.key("all.gpx")),
            format!("{}#4", w.key("all.gpx")),
            w.key("one.gpx")
        ]
    );

    // One from the middle, and the order turned around.
    w.write("all.gpx", all(&[5, 2]));
    assert_eq!(w.check("reordered"), summary(0, 2, 1));

    // A track with nothing in it, where there was one.
    let empty = "<trk><name>Empty</name><trkseg></trkseg></trk>\n</gpx>";
    w.write("all.gpx", all(&[5, 2, 6]).replace("</gpx>", empty));
    w.check("empty track added");
    w.write("all.gpx", all(&[5]).replace("</gpx>", empty));
    w.check("second track is empty now");
    assert_eq!(w.stored().activities.len(), 2);

    // A track which is the same as another file's, and then isn't.
    w.write("all.gpx", all(&[5, 10, 7]));
    let dup = w.check("track duplicates another file");
    assert_eq!(dup.duplicates, 1);
    w.write("one.gpx", plain(11));
    w.check("other file changed");
    assert!(w.stored().duplicates.is_empty());
    assert_eq!(w.stored().activities.len(), 4);

    // Down to one track, and then gone.
    w.write("all.gpx", all(&[7]));
    w.check("one track");
    w.remove("all.gpx");
    let gone = w.check("removed");
    assert_eq!(gone.pruned, 1);
}

#[test]
fn test_multi_track_file_with_a_broken_track() {
    let w = World::new();
    let whole = gpx(&[trk(1), trk(2), trk(3)], Shape::Plain);
    w.write("all.gpx", &whole);
    w.check("first import");
    let before = w.stored();

    // Cut off in the middle of the second track: the first is read, the
    // second fails, and whether there's a third can't be known. What was
    // stored for the second and third stays.
    let cut = whole.find("Ride 2").unwrap() + 400;
    w.write("all.gpx", whole[..cut].replace("Ride 1", "Ride one"));
    let result = w.sync();
    assert_eq!((result.updated, result.failed), (1, 1), "{result:?}");
    let after = w.stored();
    assert_eq!(after.activities.len(), 3);
    assert_eq!(
        after.activities[&w.key("all.gpx")].title.as_deref(),
        Some("Ride one")
    );
    for n in [2, 3] {
        let key = format!("{}#{n}", w.key("all.gpx"));
        assert_eq!(after.activities[&key], before.activities[&key]);
    }

    // It isn't read again until it changes, and is reported each time.
    let again = w.sync();
    assert_eq!((again.updated, again.skipped, again.failed), (0, 1, 1));

    w.write("all.gpx", gpx(&[trk(1), trk(4)], Shape::Plain));
    assert_eq!(w.check("whole again"), summary(0, 2, 0));
}

// --join

#[test]
fn test_csv_rows_are_compared() {
    let mut w = World::new();
    w.set_columns(&["activity_type", "notes", "rating"]);
    for seed in 0..4 {
        let name = format!("{seed}.gpx");
        w.write(&name, gpx(&[trk(seed).typed("running")], Shape::Plain));
        w.set_row(&name, &["cycling", "first", "3"]);
    }
    w.settle("induction.csv", 3600);
    assert_eq!(w.check("first import"), summary(4, 0, 1));
    assert_eq!(w.property("0.gpx", "notes"), "first");
    assert_eq!(w.property("0.gpx", "rating"), 3);
    assert_eq!(w.sync(), summary(0, 0, 5));

    // A cell changes.
    w.set_row("0.gpx", &["cycling", "second", "3"]);
    assert_eq!(w.check("cell changed"), summary(0, 1, 4));
    assert_eq!(w.property("0.gpx", "notes"), "second");

    // A cell is emptied: the property goes, and what was derived from it
    // is worked out again.
    w.set_row("0.gpx", &["", "second", ""]);
    assert_eq!(w.check("cells emptied"), summary(0, 1, 4));
    assert_eq!(w.property("0.gpx", "rating"), Value::Null);
    assert_eq!(w.property("0.gpx", "activity_type"), "running");

    // A row goes.
    w.remove_row("1.gpx");
    assert_eq!(w.check("row removed"), summary(0, 1, 4));
    assert_eq!(w.property("1.gpx", "notes"), Value::Null);
    assert_eq!(w.property("1.gpx", "activity_type"), "running");

    // And comes back.
    w.set_row("1.gpx", &["hiking", "back", "5"]);
    assert_eq!(w.check("row added"), summary(0, 1, 4));
    assert_eq!(w.property("1.gpx", "activity_type"), "hiking");

    // A new column changes every row. An empty one changes none.
    w.csv.as_mut().unwrap().0.push("bike");
    for cells in w.csv.as_mut().unwrap().1.values_mut() {
        cells.push(String::new());
    }
    w.write_csv();
    assert_eq!(w.check("empty column added"), summary(0, 0, 5));
    w.set_row("2.gpx", &["cycling", "first", "3", "Fargo"]);
    assert_eq!(w.check("column filled in"), summary(0, 1, 4));

    // The file and its row change together.
    w.write("3.gpx", plain(30));
    w.set_row("3.gpx", &["walking", "both", "1", ""]);
    assert_eq!(w.check("file and row"), summary(0, 1, 4));
    assert_eq!(w.property("3.gpx", "activity_type"), "walking");
}

#[test]
fn test_import_without_join_leaves_csv_properties() {
    let mut w = World::new();
    w.set_columns(&["activity_type", "notes"]);
    w.write("a.gpx", plain(1));
    w.write("b.gpx", plain(2));
    w.set_row("a.gpx", &["cycling", "kept"]);
    w.set_row("b.gpx", &["hiking", "kept too"]);
    w.check("first import");
    let before = w.stored();

    // The flag is forgotten: nothing is taken away.
    let csv = w.csv.take();
    assert_eq!(w.sync(), summary(0, 0, 3));
    assert_eq!(w.stored(), before);

    // Not even from a file which has changed in the meantime: it's stored
    // again with the row it had.
    w.write("a.gpx", plain(5));
    w.write("c.gpx", plain(3));
    assert_eq!(w.sync(), summary(1, 1, 2));
    assert_eq!(w.property("a.gpx", "notes"), "kept");
    assert_eq!(w.property("a.gpx", "activity_type"), "cycling");
    assert_eq!(w.property("c.gpx", "notes"), Value::Null);
    assert_eq!(
        w.stored().activities[&w.key("b.gpx")],
        before.activities[&w.key("b.gpx")]
    );

    // With the flag again, all is as a fresh import has it.
    w.csv = csv;
    w.set_row("c.gpx", &["running", "new"]);
    assert_eq!(w.check("joined again"), summary(0, 1, 3));
}

#[test]
fn test_strava_export_csv() {
    let mut w = World::new();
    w.set_columns(&["activity_id", "activity_type"]);
    w.write("a.gpx", plain(1));
    w.write("b.gpx.gz", gzip(plain(2).as_bytes()));
    w.write("c.gpx", plain(3));
    w.set_row("a.gpx", &["101", "ride"]);
    w.set_row("b.gpx.gz", &["102", "run"]);
    w.check("first import");
    let keys = |w: &World| {
        w.stored()
            .activities
            .into_keys()
            .filter(|key| key != "strava:999")
            .collect::<Vec<_>>()
    };
    assert_eq!(
        keys(&w),
        [w.key("c.gpx"), "strava:101".into(), "strava:102".into()]
    );
    assert_eq!(w.sync().skipped, 4);

    // Something else in the database with a Strava key, which no file
    // under here accounts for.
    let other = activity::read(
        std::io::Cursor::new(plain(50).into_bytes()),
        activity::MediaType::Gpx,
        activity::Compression::None,
    )
    .unwrap()
    .unwrap();
    let config = w.db.load_config().unwrap();
    activity::upsert_unique(
        &mut w.db.connection().unwrap(),
        "strava:999",
        other,
        &config,
    )
    .unwrap();
    let has_other = |w: &World| w.stored().activities.contains_key("strava:999");

    // The file changes: it's still that Strava activity.
    w.write("a.gpx", plain(4));
    assert_eq!(w.sync(), summary(0, 1, 3));
    assert_eq!(keys(&w)[1], "strava:101");

    // The id changes: the old key goes.
    w.set_row("a.gpx", &["201", "ride"]);
    assert_eq!(w.sync(), summary(1, 0, 3));
    assert_eq!(keys(&w)[1..], ["strava:102", "strava:201"]);

    // Two files trade ids.
    w.set_row("a.gpx", &["102", "ride"]);
    w.set_row("b.gpx.gz", &["201", "run"]);
    let traded = w.sync();
    // Whichever is read first takes the other's old key away with its own.
    assert_eq!(traded.imported + traded.updated, 2);
    assert_eq!(keys(&w)[1..], ["strava:102", "strava:201"]);
    let stored = w.stored();
    assert_eq!(
        stored.activities["strava:102"].properties["activity_type"],
        "cycling"
    );
    assert_eq!(
        stored.activities["strava:201"].properties["activity_type"],
        "running"
    );

    // The row goes: it's keyed by its path, as any other file.
    w.remove_row("b.gpx.gz");
    assert_eq!(w.sync(), summary(1, 0, 3));
    assert!(keys(&w).contains(&w.key("b.gpx.gz")));
    assert!(!keys(&w).contains(&"strava:201".to_owned()));

    // The file goes: so does its Strava-keyed activity, and only that.
    w.remove("a.gpx");
    let pruned = w.sync();
    assert_eq!(pruned.pruned, 1);
    assert!(!keys(&w).contains(&"strava:102".to_owned()));
    assert!(has_other(&w), "not from a file here, so not pruned");

    // Compare with a fresh import, less the activity no file accounts for.
    w.db.connection()
        .unwrap()
        .execute_batch(
            "DELETE FROM activity_tiles WHERE activity_id IN \
                (SELECT id FROM activities WHERE file = 'strava:999'); \
             DELETE FROM activities WHERE file = 'strava:999';",
        )
        .unwrap();
    w.check("at the end");
}

#[test]
fn test_strava_activity_stored_again_by_something_else_is_not_pruned() {
    let mut w = World::new();
    w.set_columns(&["activity_id"]);
    w.write("a.gpx", plain(1));
    w.write("b.gpx", plain(2));
    w.set_row("a.gpx", &["101"]);
    w.check("first import");

    // Something else stores the activity again, under the same key.
    let update = activity::read(
        std::io::Cursor::new(plain(1).into_bytes()),
        activity::MediaType::Gpx,
        activity::Compression::None,
    )
    .unwrap()
    .unwrap();
    let config = w.db.load_config().unwrap();
    std::thread::sleep(Duration::from_millis(5));
    activity::upsert_unique(
        &mut w.db.connection().unwrap(),
        "strava:101",
        update,
        &config,
    )
    .unwrap();

    w.remove("a.gpx");
    assert_eq!(w.sync().pruned, 0);
    assert!(w.stored().activities.contains_key("strava:101"));
}

// Duplicates

#[test]
fn test_duplicate_is_imported_when_the_kept_copy_is_pruned() {
    let w = World::new();
    w.write("a.gpx", plain(1));
    w.write("b.gpx", plain(1));
    w.write("c.gpx", plain(2));
    let first = w.check("first import");
    assert_eq!((first.imported, first.duplicates), (2, 1));
    assert_eq!(w.stored().duplicates[&w.key("b.gpx")], w.key("a.gpx"));
    assert_eq!(w.sync(), summary(0, 0, 3));

    // The copy which was kept goes. Its duplicate hasn't changed, and is
    // all that's left of the activity now.
    w.remove("a.gpx");
    let pruned = w.check("kept copy pruned");
    assert_eq!((pruned.imported, pruned.pruned, pruned.skipped), (1, 1, 1));
    assert!(w.stored().activities.contains_key(&w.key("b.gpx")));
    assert!(w.stored().duplicates.is_empty());

    // The same when the kept copy changes rather than goes.
    w.write("d.gpx", plain(1));
    w.check("another copy");
    assert_eq!(w.stored().duplicates[&w.key("d.gpx")], w.key("b.gpx"));
    w.write("b.gpx", plain(7));
    let changed = w.check("kept copy changed");
    assert_eq!((changed.imported, changed.updated), (1, 1));
    assert!(w.stored().duplicates.is_empty());

    // The duplicate itself goes: only the note of it does.
    w.write("e.gpx", plain(7));
    w.check("a copy again");
    w.remove("e.gpx");
    let gone = w.check("duplicate removed");
    assert_eq!((gone.pruned, gone.imported, gone.updated), (0, 0, 0));
    assert!(w.stored().duplicates.is_empty());
}

#[test]
fn test_changed_file_matching_an_activity_from_another_directory() {
    let mut w = World::new();
    let other = w.root().join("other");
    fs::create_dir(&other).unwrap();
    fs::write(other.join("ride.gpx"), plain(1)).unwrap();
    let other_key = other.join("ride.gpx").to_str().unwrap().to_owned();
    w.others.push(other.clone());
    import(&w.db, &other, None, &w.opts, false).unwrap();

    w.write("a.gpx", plain(2));
    w.write("b.gpx", plain(3));
    assert_eq!(w.check("first import"), summary(2, 0, 0));

    // A file here turns into the ride which is already stored from over
    // there. What was stored for it goes, and it's counted as a duplicate.
    w.write("a.gpx", plain(1));
    let result = w.check("became a duplicate");
    assert_eq!(
        result,
        ImportSummary {
            duplicates: 1,
            ..summary(0, 0, 1)
        }
    );
    let stored = w.stored();
    assert!(!stored.activities.contains_key(&w.key("a.gpx")));
    assert_eq!(stored.duplicates[&w.key("a.gpx")], other_key);
    assert_eq!(w.sync(), summary(0, 0, 2));

    // And back: it's a ride of its own again, so it's imported.
    w.write("a.gpx", plain(4));
    assert_eq!(w.check("unique again"), summary(1, 0, 1));
    assert!(w.stored().duplicates.is_empty());

    // Pruning here never touches what came from there.
    w.remove("a.gpx");
    w.remove("b.gpx");
    w.write("c.gpx", plain(9));
    assert_eq!(w.check("others left alone").pruned, 2);
    assert!(w.stored().activities.contains_key(&other_key));
}

#[test]
fn test_fuzzy_duplicates() {
    let mut w = World::new();
    w.opts.fuzzy_duplicates = true;
    w.write("a.gpx", plain(1));
    w.write("b.gpx", gpx(&[trk(1).jittered()], Shape::Plain));
    w.write("c.gpx", plain(2));
    let first = w.check("first import");
    assert_eq!((first.imported, first.duplicates), (2, 1));

    // The original changes, so the re-export is the only copy.
    w.write("a.gpx", plain(3));
    let changed = w.check("original changed");
    assert_eq!((changed.imported, changed.updated), (1, 1));
    assert!(w.stored().duplicates.is_empty());

    // A file changes into a fuzzy duplicate of another.
    w.write("c.gpx", gpx(&[trk(3).jittered()], Shape::Plain));
    let near = w.check("became a fuzzy duplicate");
    assert_eq!((near.imported, near.updated, near.duplicates), (0, 0, 1));
    assert_eq!(w.stored().activities.len(), 2);

    // Turned off, what was skipped as one is imported.
    w.opts.fuzzy_duplicates = false;
    let off = w.check("turned off");
    assert_eq!((off.imported, off.updated, off.skipped), (1, 0, 2));
    assert_eq!(w.stored().activities.len(), 3);

    // Turned on again, what is stored stays: only files which are read
    // are compared.
    w.opts.fuzzy_duplicates = true;
    assert_eq!(w.sync(), summary(0, 0, 3));
    assert_eq!(w.stored().activities.len(), 3);
}

// Options

#[test]
fn test_activity_type_option() {
    let mut w = World::new();
    w.opts.activity_type = Some("racing".to_owned());
    w.write("a.gpx", gpx(&[trk(1).typed("running")], Shape::Plain));
    w.write("b.gpx", plain(2));
    w.check("first import");
    assert_eq!(w.property("a.gpx", "activity_type"), "racing");

    // Changed files get the type of the run which reads them. The others
    // keep the one they have.
    w.opts.activity_type = Some("hiking".to_owned());
    w.write("a.gpx", gpx(&[trk(3).typed("running")], Shape::Plain));
    assert_eq!(w.sync(), summary(0, 1, 1));
    assert_eq!(w.property("a.gpx", "activity_type"), "hiking");
    assert_eq!(w.property("b.gpx", "activity_type"), "racing");

    w.opts.activity_type = None;
    w.write("a.gpx", gpx(&[trk(4).typed("running")], Shape::Plain));
    w.sync();
    assert_eq!(w.property("a.gpx", "activity_type"), "running");
    assert_eq!(w.property("b.gpx", "activity_type"), "racing");
}

#[test]
fn test_reset() {
    let mut w = World::new();
    w.set_columns(&["notes"]);
    w.write("a.gpx", plain(1));
    w.write("b.gpx", plain(1));
    w.write("empty.tcx", tcx_without_positions(1));
    w.set_row("a.gpx", &["x"]);
    w.check("first import");
    assert_eq!(w.records(), 3);

    // --reset forgets the files too, so everything is imported afresh.
    w.db.reset_activities().unwrap();
    assert_eq!(w.records(), 0);
    let again = w.check("after reset");
    assert_eq!((again.imported, again.updated, again.duplicates), (1, 0, 1));
}

// --prune

#[test]
fn test_prune_removes_only_what_came_from_missing_files_here() {
    let w = World::new();
    let other = w.root().join("acts-other");
    fs::create_dir(&other).unwrap();
    fs::write(other.join("x.gpx"), plain(40)).unwrap();
    import(&w.db, &other, None, &w.opts, false).unwrap();

    // What other sources store.
    let config = w.db.load_config().unwrap();
    for (seed, key) in [
        "upload:a.gpx",
        "upload:a.gpx#2",
        "strava:1",
        "garmin:2",
        "intervals_icu:3",
    ]
    .iter()
    .enumerate()
    {
        let activity = activity::read(
            std::io::Cursor::new(plain(60 + seed as u32).into_bytes()),
            activity::MediaType::Gpx,
            activity::Compression::None,
        )
        .unwrap()
        .unwrap();
        activity::upsert_unique(&mut w.db.connection().unwrap(), key, activity, &config).unwrap();
    }

    w.write("a.gpx", gpx(&[trk(1), trk(2)], Shape::Plain));
    w.write("sub/b.gpx", plain(3));
    w.write("sub/c.gpx", plain(3));
    w.write("d.gpx", plain(4));
    w.sync();
    assert_eq!(w.stored().activities.len(), 6 + 4);
    assert_eq!(w.stored().duplicates.len(), 1);

    // Without the flag, nothing is removed.
    w.remove("a.gpx");
    fs::remove_dir_all(w.path("sub")).unwrap();
    let kept = w.sync_without_prune();
    assert_eq!((kept.pruned, kept.skipped), (0, 1));
    assert_eq!(w.stored().activities.len(), 10);

    // With it: both tracks of the one file, the other, and the note of
    // its duplicate.
    let pruned = w.sync();
    assert_eq!((pruned.pruned, pruned.skipped), (3, 1));
    let stored = w.stored();
    let mut keys: Vec<_> = stored.activities.keys().cloned().collect();
    keys.sort();
    let mut expected = vec![
        other.join("x.gpx").to_str().unwrap().to_owned(),
        w.key("d.gpx"),
        "garmin:2".to_owned(),
        "intervals_icu:3".to_owned(),
        "strava:1".to_owned(),
        "upload:a.gpx".to_owned(),
        "upload:a.gpx#2".to_owned(),
    ];
    expected.sort();
    assert_eq!(keys, expected);
    assert!(stored.duplicates.is_empty());
    assert_eq!(
        w.records(),
        2,
        "the files which are left: one here, one there"
    );
}

#[test]
fn test_prune_leaves_a_directory_whose_name_starts_the_same() {
    // `acts2` and `acts-other` are not under `acts`, though their paths
    // start with its path.
    let w = World::new();
    let mut gone = vec![];
    for (seed, name) in ["acts2", "acts-other", "act"].into_iter().enumerate() {
        let other = w.root().join(name);
        fs::create_dir(&other).unwrap();
        fs::write(other.join("x.gpx"), plain(40 + seed as u32)).unwrap();
        fs::write(other.join("stays.gpx"), plain(50 + seed as u32)).unwrap();
        import(&w.db, &other, None, &w.opts, false).unwrap();
        fs::remove_file(other.join("x.gpx")).unwrap();
        gone.push(other.join("x.gpx").to_str().unwrap().to_owned());
    }

    w.write("a.gpx", plain(1));
    w.write("b.gpx", plain(2));
    w.sync();
    assert_eq!(w.stored().activities.len(), 6 + 2);

    w.remove("a.gpx");
    let pruned = w.sync();
    assert_eq!(pruned.pruned, 1);
    let stored = w.stored();
    assert_eq!(stored.activities.len(), 6 + 1);
    for key in &gone {
        assert!(stored.activities.contains_key(key), "{key} was pruned");
    }

    // Each is pruned by an import of its own directory.
    let pruned = import(&w.db, &w.root().join("acts2"), None, &w.opts, true).unwrap();
    assert_eq!(pruned.pruned, 1);
    assert_eq!(w.stored().activities.len(), 6);
}

#[test]
fn test_prune_refuses_a_directory_without_activity_files() {
    let w = World::new();
    w.write("a.gpx", plain(1));
    w.write("b.gpx", plain(2));
    w.write("notes.json", "{}");
    w.sync();
    let before = w.stored();

    // As a disk which isn't mounted leaves its mount point: empty, or
    // with something else in it.
    w.remove("a.gpx");
    w.remove("b.gpx");
    for _ in 0..2 {
        let err = import(&w.db, &w.dir, None, &w.opts, true).unwrap_err();
        assert!(err.to_string().contains("no activity files found"), "{err}");
        assert_eq!(w.stored(), before, "nothing was removed");
        w.remove("notes.json");
        w.write("notes.json", "{}");
    }
    assert_eq!(w.records(), 2);

    // One file with an extension which is imported is enough, even one
    // with nothing in it to store.
    w.write("indoor.tcx", tcx_without_positions(1));
    assert_eq!(w.check("only a TCX without positions").pruned, 2);
}

#[test]
fn test_prune_of_activities_stored_without_records() {
    let w = World::new();
    w.write("a.gpx", gpx(&[trk(1), trk(2)], Shape::Plain));
    w.write("b.gpx", plain(3));
    w.write("c.gpx", plain(3));
    w.write("d.gpx", plain(4));
    w.sync();

    // As runs which were stopped before they recorded the files leave it.
    w.db.connection()
        .unwrap()
        .execute("DELETE FROM import_files", [])
        .unwrap();

    w.remove("a.gpx");
    w.remove("b.gpx");
    let result = w.check("no records");
    // Both tracks of a, and b. c was b's duplicate, so it's stored now. d
    // is read again, as every file without a record is, once.
    assert_eq!(result.pruned, 3);
    assert_eq!((result.imported, result.updated), (1, 1));
    assert_eq!(w.sync(), summary(0, 0, 2));
}

// Files with activities stored but no record

#[test]
fn test_files_without_a_record_are_read_again_once() {
    let mut w = World::new();
    w.set_columns(&["notes"]);
    for seed in 0..6 {
        w.write(&format!("{seed}.gpx"), plain(seed));
        w.set_row(&format!("{seed}.gpx"), &["from the csv"]);
    }
    w.write("multi.gpx", gpx(&[trk(10), trk(11), trk(12)], Shape::Plain));
    w.check("first import");

    // As runs which were stopped before they recorded the files leave it.
    // And since then, the files changed.
    w.db.connection()
        .unwrap()
        .execute("DELETE FROM import_files", [])
        .unwrap();
    w.write("0.gpx", plain(20));
    w.write("multi.gpx", gpx(&[trk(10), trk(13)], Shape::Plain));

    let result = w.check("first import with no records");
    assert_eq!((result.imported, result.updated, result.skipped), (0, 8, 1));
    assert_eq!(w.records(), 7);
    assert_eq!(w.sync(), summary(0, 0, 8));
}

#[test]
fn test_files_without_a_record_keep_their_properties_without_join() {
    let mut w = World::new();
    w.set_columns(&["activity_type", "notes"]);
    w.write("a.gpx", gpx(&[trk(1).typed("running")], Shape::Plain));
    w.set_row("a.gpx", &["cycling", "from the csv"]);
    w.sync();
    w.db.connection()
        .unwrap()
        .execute("DELETE FROM import_files", [])
        .unwrap();

    // There's no record of the row it was stored with, and no CSV is
    // given. Its properties aren't taken away.
    let csv = w.csv.take();
    assert_eq!(w.sync(), summary(0, 1, 1));
    assert_eq!(w.property("a.gpx", "notes"), "from the csv");
    assert_eq!(w.property("a.gpx", "activity_type"), "cycling");

    w.csv = csv;
    w.check("with the csv");
}

#[test]
fn test_file_written_while_it_is_imported() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let w = World::new();
    for seed in 0..4 {
        w.write_now(&format!("{seed}.gpx"), plain(seed));
    }
    w.sync();

    // Something keeps writing the files, whole or cut short, while
    // imports run. Whatever those make of it, once the writing stops, one
    // more import has to leave what the files hold at the end.
    let stop = AtomicBool::new(false);
    let dir = w.dir.clone();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let mut n: u32 = 0;
            while !stop.load(Ordering::Relaxed) {
                n += 1;
                let name = dir.join(format!("{}.gpx", n % 4));
                // The same length every time for one of them, so that only
                // its bytes say it changed.
                let content = match n % 4 {
                    0 => plain(10 + n % 3),
                    _ => plain(n % 50),
                };
                if n.is_multiple_of(7) {
                    let _ = fs::write(&name, &content[..content.len() / 2]);
                }
                let _ = fs::write(&name, content);
            }
        });

        let started = std::time::Instant::now();
        let mut runs = 0;
        while started.elapsed() < Duration::from_millis(1500) {
            import(&w.db, &w.dir, None, &w.opts, true).unwrap();
            runs += 1;
        }
        stop.store(true, Ordering::Relaxed);
        assert!(runs > 3, "{runs} imports ran");
    });

    w.check("after the writing stopped");
    assert_eq!(w.stored().activities.len() + w.stored().duplicates.len(), 4);
}

// Odd names and odd files

#[test]
fn test_odd_file_names() {
    let w = World::new();
    let multi = gpx(&[trk(1), trk(2)], Shape::Plain);
    w.write("a.gpx", &multi);
    // Not an activity file, whatever it looks like next to `a.gpx`.
    w.write("a.gpx#2", plain(3));
    // Activity files with a `#` in their names.
    w.write("a.gpx#2.gpx", plain(4));
    w.write("b#2.gpx", plain(5));
    w.write("c#2/ride.gpx", plain(6));
    w.write("with space/été à vélo 🚲.gpx", plain(7));
    w.write("percent%20&'\"quote;--.gpx", plain(8));
    w.write("UPPER.GPX", plain(9));

    let first = w.check("first import");
    assert_eq!((first.imported, first.skipped), (8, 1));
    let stored = w.stored();
    assert!(
        stored
            .activities
            .contains_key(&format!("{}#2", w.key("a.gpx")))
    );

    // Each can change and go without the others being touched.
    w.write("a.gpx", gpx(&[trk(1)], Shape::Plain));
    assert_eq!(w.check("second track removed"), summary(0, 1, 7));
    assert!(w.stored().activities.contains_key(&w.key("a.gpx#2.gpx")));

    w.remove("a.gpx#2.gpx");
    w.remove("with space/été à vélo 🚲.gpx");
    w.write("b#2.gpx", plain(15));
    let result = w.check("removed and changed");
    assert_eq!((result.updated, result.pruned), (1, 2));

    w.remove("a.gpx");
    assert_eq!(w.check("multi-track file removed").pruned, 1);
    assert!(w.stored().activities.contains_key(&w.key("b#2.gpx")));
}

#[test]
fn test_file_replaced_by_a_directory() {
    let w = World::new();
    w.write("a.gpx", plain(1));
    w.write("b.gpx", plain(2));
    w.check("first import");

    w.remove("a.gpx");
    w.write("a.gpx/inner.gpx", plain(3));
    let result = w.check("now a directory");
    assert_eq!((result.imported, result.pruned), (1, 1));
    let keys: Vec<_> = w.stored().activities.into_keys().collect();
    assert_eq!(keys, [w.key("a.gpx/inner.gpx"), w.key("b.gpx")]);

    // And a directory replaced by a file.
    fs::remove_dir_all(w.path("a.gpx")).unwrap();
    w.write("a.gpx", plain(4));
    let result = w.check("a file again");
    assert_eq!((result.imported, result.pruned), (1, 1));
}

#[cfg(unix)]
#[test]
fn test_symlinks_are_not_followed_and_not_pruned_through() {
    use std::os::unix::fs::symlink;

    let w = World::new();
    let outside = w.root().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("far.gpx"), plain(30)).unwrap();
    fs::write(outside.join("single.gpx"), plain(31)).unwrap();

    w.write("a.gpx", plain(1));
    w.write("sub/b.gpx", plain(2));
    symlink(&outside, w.path("linked-dir")).unwrap();
    symlink(outside.join("single.gpx"), w.path("linked.gpx")).unwrap();
    symlink(w.path("nowhere"), w.path("dangling.gpx")).unwrap();

    // Links aren't followed, to a file or into a directory.
    assert_eq!(w.check("first import"), summary(2, 0, 0));

    // A directory which was imported becomes a link to one somewhere
    // else, which has a file of the same name. The file is "still there"
    // going by its path, so what was stored for it is left alone.
    fs::rename(w.path("sub"), w.root().join("moved")).unwrap();
    symlink(w.root().join("moved"), w.path("sub")).unwrap();
    let result = w.sync();
    assert_eq!((result.pruned, result.skipped), (0, 1));
    assert!(w.stored().activities.contains_key(&w.key("sub/b.gpx")));

    // A file which becomes a link is gone, as far as an import goes.
    w.remove("a.gpx");
    symlink(outside.join("single.gpx"), w.path("a.gpx")).unwrap();
    w.write("c.gpx", plain(3));
    let result = w.sync();
    assert_eq!((result.imported, result.pruned), (1, 1));
    assert!(!w.stored().activities.contains_key(&w.key("a.gpx")));

    // Importing a path which is itself a link imports what it points at,
    // under its real name.
    let link = w.root().join("link-to-acts");
    symlink(&w.dir, &link).unwrap();
    let result = import(&w.db, &link.canonicalize().unwrap(), None, &w.opts, true).unwrap();
    assert_eq!((result.imported, result.updated, result.pruned), (0, 0, 0));
}

#[cfg(unix)]
#[test]
fn test_unreadable_files() {
    use std::os::unix::fs::PermissionsExt;

    let w = World::new();
    w.write("a.gpx", plain(1));
    w.write("b.gpx", plain(2));
    w.write("sub/c.gpx", plain(3));
    w.check("first import");
    let before = w.stored();

    let chmod = |name: &str, mode: u32| {
        fs::set_permissions(w.path(name), fs::Permissions::from_mode(mode)).unwrap();
    };
    chmod("a.gpx", 0o000);
    if fs::read(w.path("a.gpx")).is_ok() {
        // Running as root: nothing is unreadable.
        return;
    }

    // Unchanged, so it isn't opened, and it doesn't matter.
    assert_eq!(w.sync(), summary(0, 0, 3));

    // Changed going by its time: it can't be hashed. What's stored stays.
    chmod("a.gpx", 0o644);
    w.settle("a.gpx", 60);
    chmod("a.gpx", 0o000);
    let result = w.sync();
    assert_eq!((result.failed, result.updated, result.pruned), (1, 0, 0));
    assert_eq!(w.stored(), before);

    // A new file which can't be read is tried again every time.
    w.write("d.gpx", plain(4));
    chmod("d.gpx", 0o000);
    for _ in 0..2 {
        let result = w.sync();
        assert_eq!((result.failed, result.imported), (2, 0));
    }

    // A directory which can't be listed: its files aren't found, but
    // they aren't gone, so they aren't pruned.
    chmod("sub", 0o000);
    let result = w.sync();
    assert_eq!(result.pruned, 0);
    assert_eq!(w.stored(), before);

    chmod("sub", 0o755);
    chmod("a.gpx", 0o644);
    chmod("d.gpx", 0o644);
    assert_eq!(w.check("readable again").imported, 1);
}

// Everything at once

/// A small deterministic generator, so a failure can be run again.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u32 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 33) as u32
    }

    fn below(&mut self, n: u32) -> u32 {
        self.next() % n
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> Option<&'a T> {
        if items.is_empty() {
            None
        } else {
            Some(&items[self.below(items.len() as u32) as usize])
        }
    }
}

fn random_walk(seed: u64, rounds: usize, fuzzy_duplicates: bool) {
    let mut rng = Rng(seed);
    let mut w = World::new();
    w.scratch = Some(Database::new(&w.root().join("fresh.sqlite3")).unwrap());
    w.opts.fuzzy_duplicates = fuzzy_duplicates;
    w.set_columns(&["activity_type", "notes"]);

    // What each file holds: its tracks, or `None` for something else.
    let mut files: BTreeMap<String, Option<Vec<Trk>>> = BTreeMap::new();
    let mut next_name = 0;
    w.write("first.gpx", plain(0));
    files.insert("first.gpx".to_owned(), Some(vec![trk(0)]));
    // Few seeds, so that files often hold the same tracks as each other.
    let random_trk = |rng: &mut Rng| {
        let mut t = trk(rng.below(12));
        if rng.below(4) == 0 {
            t = t.named(&format!("Named {}", rng.below(5)));
        }
        if rng.below(4) == 0 {
            t = t.typed(["running", "cycling", "hiking"][rng.below(3) as usize]);
        }
        if fuzzy_duplicates && rng.below(4) == 0 {
            t = t.jittered();
        }
        t
    };
    let write = |w: &World, rng: &mut Rng, name: &str, tracks: &[Trk]| {
        let shape = if rng.below(2) == 0 {
            Shape::Plain
        } else {
            Shape::Export("0.2.0")
        };
        let content = gpx(tracks, shape);
        let content = if name.ends_with(".gz") {
            gzip(content.as_bytes())
        } else {
            content.into_bytes()
        };
        // Sometimes just written, sometimes a while ago.
        if rng.below(3) == 0 {
            w.write_now(name, content);
        } else {
            w.write(name, content);
        }
    };

    for round in 0..rounds {
        for _ in 0..1 + rng.below(4) {
            let names: Vec<String> = files.keys().cloned().collect();
            let tracked: Vec<String> = files
                .iter()
                .filter(|(_, tracks)| tracks.is_some())
                .map(|(name, _)| name.clone())
                .collect();
            match rng.below(16) {
                // A new file.
                0..=2 => {
                    next_name += 1;
                    let dir = ["", "sub/", "sub/deeper/"][rng.below(3) as usize];
                    let ext = ["gpx", "gpx", "gpx.gz"][rng.below(3) as usize];
                    let name = format!("{dir}file {next_name}.{ext}");
                    let tracks: Vec<Trk> = (0..1 + rng.below(3) / 2)
                        .map(|_| random_trk(&mut rng))
                        .collect();
                    write(&w, &mut rng, &name, &tracks);
                    files.insert(name, Some(tracks));
                }
                // Other points.
                3 | 4 => {
                    if let Some(name) = rng.pick(&tracked) {
                        let tracks = vec![random_trk(&mut rng)];
                        write(&w, &mut rng, name, &tracks);
                        files.insert(name.clone(), Some(tracks));
                    }
                }
                // Other metadata, the same points.
                5 => {
                    if let Some(name) = rng.pick(&tracked) {
                        let mut tracks = files[name].clone().unwrap();
                        tracks[0] = tracks[0].clone().named(&format!("Renamed {round}"));
                        write(&w, &mut rng, name, &tracks);
                        files.insert(name.clone(), Some(tracks));
                    }
                }
                // Only its time.
                6 => {
                    if let Some(name) = rng.pick(&names) {
                        w.settle(name, 100 + u64::from(rng.below(5000)));
                    }
                }
                // Gone.
                7 | 8 => {
                    // Not the last one: --prune refuses an empty directory.
                    if names.len() > 1
                        && let Some(name) = rng.pick(&names)
                    {
                        w.remove(name);
                        files.remove(name);
                        if rng.below(2) == 0 && w.csv.as_ref().unwrap().1.contains_key(name) {
                            w.remove_row(name);
                        }
                    }
                }
                // A track more, or a track fewer.
                9 => {
                    if let Some(name) = rng.pick(&tracked) {
                        let mut tracks = files[name].clone().unwrap();
                        if tracks.len() > 1 && rng.below(2) == 0 {
                            tracks.remove(rng.below(tracks.len() as u32) as usize);
                        } else {
                            let at = rng.below(tracks.len() as u32 + 1) as usize;
                            tracks.insert(at, random_trk(&mut rng));
                        }
                        write(&w, &mut rng, name, &tracks);
                        files.insert(name.clone(), Some(tracks));
                    }
                }
                // Two files trade contents.
                10 => {
                    if let (Some(a), Some(b)) = (rng.pick(&tracked), rng.pick(&tracked))
                        && a != b
                    {
                        let (ta, tb) = (files[a].clone().unwrap(), files[b].clone().unwrap());
                        write(&w, &mut rng, a, &tb);
                        write(&w, &mut rng, b, &ta);
                        files.insert(a.clone(), Some(tb));
                        files.insert(b.clone(), Some(ta));
                    }
                }
                // One file becomes a copy of another.
                11 => {
                    if let (Some(a), Some(b)) = (rng.pick(&tracked), rng.pick(&tracked))
                        && a != b
                    {
                        let tracks = files[b].clone().unwrap();
                        write(&w, &mut rng, a, &tracks);
                        files.insert(a.clone(), Some(tracks));
                    }
                }
                // Moved.
                12 => {
                    if let Some(name) = rng.pick(&tracked) {
                        next_name += 1;
                        let ext = if name.ends_with(".gz") {
                            "gpx.gz"
                        } else {
                            "gpx"
                        };
                        let to = format!("moved/file {next_name}.{ext}");
                        fs::create_dir_all(w.path("moved")).unwrap();
                        fs::rename(w.path(name), w.path(&to)).unwrap();
                        let tracks = files.remove(name).unwrap();
                        files.insert(to, tracks);
                    }
                }
                // A row is set, changed, emptied, or removed.
                13 | 14 => {
                    if let Some(name) = rng.pick(&names) {
                        match rng.below(4) {
                            0 => {
                                if w.csv.as_ref().unwrap().1.contains_key(name) {
                                    w.remove_row(name);
                                }
                            }
                            1 => w.set_row(name, &["", ""]),
                            2 => w.set_row(name, &["", &format!("note {round}")]),
                            _ => {
                                let ty = ["Ride", "walking", "racing"][rng.below(3) as usize];
                                w.set_row(name, &[ty, &format!("note {}", rng.below(3))]);
                            }
                        }
                    }
                }
                // A file with nothing to store.
                _ => {
                    next_name += 1;
                    let name = format!("indoor {next_name}.tcx");
                    w.write(&name, tcx_without_positions(rng.below(20)));
                    files.insert(name, None);
                }
            }
        }

        w.check(&format!("seed {seed}, round {round}"));

        // What's stored is what the files hold: one activity or duplicate
        // per track.
        let stored = w.stored();
        let expected: usize = files.values().flatten().map(|tracks| tracks.len()).sum();
        assert_eq!(
            stored.activities.len() + stored.duplicates.len(),
            expected,
            "seed {seed}, round {round}"
        );
    }
}

/// How many seeds to walk from. `SYNC_WALK_SEEDS=200 cargo test --test sync
/// random` looks harder.
fn walk_seeds(default: u64) -> u64 {
    std::env::var("SYNC_WALK_SEEDS")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(default)
}

#[test]
fn test_random_changes_match_a_fresh_import() {
    for seed in 1..=walk_seeds(6) {
        random_walk(seed, 25, false);
    }
}

#[test]
fn test_random_changes_match_a_fresh_import_with_fuzzy_duplicates() {
    for seed in 1..=walk_seeds(4) {
        random_walk(1000 + seed, 25, true);
    }
}

#[test]
fn test_many_unchanged_files_are_quick() {
    let w = World::new();
    for seed in 0..400 {
        w.write(&format!("{}/{seed}.gpx", seed % 7), plain(seed));
    }
    assert_eq!(w.sync(), summary(400, 0, 0));

    // Unreadable now: if any is opened, it fails.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for seed in 0..400 {
            let path = w.path(&format!("{}/{seed}.gpx", seed % 7));
            fs::set_permissions(path, fs::Permissions::from_mode(0o000)).unwrap();
        }
    }
    let start = std::time::Instant::now();
    assert_eq!(w.sync(), summary(0, 0, 400));
    let took = start.elapsed();
    assert!(took < Duration::from_secs(2), "took {took:?}");
}

#[test]
fn test_json_shape_of_a_stored_row() {
    // What `--join` stores is the row itself, so a later import without
    // the CSV can use it.
    let mut w = World::new();
    w.set_columns(&["notes", "rating"]);
    w.write("a.gpx", plain(1));
    w.set_row("a.gpx", &["x", "4"]);
    w.sync();
    let row: String =
        w.db.connection()
            .unwrap()
            .query_row("SELECT join_row FROM import_files", [], |r| r.get(0))
            .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&row).unwrap(),
        json!({"notes": "x", "rating": 4})
    );
}

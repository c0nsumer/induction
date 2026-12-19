//! `induction import` as a program: what it prints, what it refuses, and
//! how it behaves when it's stopped half way or has a server reading beside
//! it.

mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use support::*;
use tempfile::tempdir;

fn import(db: &Path, args: &[&str]) -> (bool, String) {
    let mut cmd = induction(db, &[]);
    cmd.arg("import").args(args);
    let (out, finished) = run(cmd, Duration::from_secs(300));
    assert!(finished, "import didn't finish");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stderr).into_owned() + &String::from_utf8_lossy(&out.stdout),
    )
}

/// The summary line, without colors: `imported=1 updated=2 ...`.
fn summary_line(output: &str) -> String {
    let plain = strip_ansi(output);
    let line = plain
        .lines()
        .find(|line| line.contains("finished import from"))
        .unwrap_or_else(|| panic!("no summary in: {output}"));
    line[line.find("imported=").unwrap()..].to_owned()
}

fn strip_ansi(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// A ride no other `n` gives, long enough that importing it takes a moment.
fn ride(n: usize, points: usize) -> String {
    gpx(
        40.0 + n as f64 * 0.01,
        -83.0 - (n % 7) as f64 * 0.01,
        points,
        &format!("2026-03-{:02}T{:02}:00:00Z", 1 + n % 28, n % 24),
    )
}

/// Everything stored, less what differs from one import to the next (ids
/// and when a row was written).
type Row = (
    String,
    Option<String>,
    Option<String>,
    String,
    Option<String>,
    Option<i64>,
    Option<i64>,
    Option<i64>,
    Option<Vec<u8>>,
);

fn stored(db: &Path) -> (Vec<Row>, Vec<(String, String)>) {
    let conn = rusqlite::Connection::open(db).unwrap();
    let mut stmt = conn
        .prepare(
            "SELECT a.file, a.title, a.start_time, json(a.properties), a.content_hash, \
                    t.z, t.x, t.y, t.coords \
             FROM activities a LEFT JOIN activity_tiles t ON t.activity_id = a.id \
             ORDER BY a.file, t.z, t.x, t.y, t.coords",
        )
        .unwrap();
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                // Keys in one order, whatever order they were stored in.
                serde_json::from_str::<serde_json::Value>(&r.get::<_, String>(3)?)
                    .unwrap()
                    .to_string(),
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
                r.get(8)?,
            ))
        })
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    let orphans: i64 = conn
        .query_row(
            "SELECT count(*) FROM activity_tiles \
             WHERE activity_id NOT IN (SELECT id FROM activities)",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(orphans, 0);
    (rows, duplicate_files(db))
}

fn fresh(dir: &Path, scratch: &Path, name: &str) -> (Vec<Row>, Vec<(String, String)>) {
    let db = scratch.join(name);
    let (ok, out) = import(&db, &[dir.to_str().unwrap()]);
    assert!(ok, "{out}");
    stored(&db)
}

/// As `assert_eq!`, but for which of two identical files is the one stored:
/// a fresh import keeps the one whose name sorts first, and an import which
/// was stopped and started again keeps whichever it had stored when it was
/// stopped. The same names are accounted for, and the same activities are
/// stored, under one name or the other. Every name which isn't one of a
/// pair is stored the same.
fn assert_same_but_for_which_copy(
    left: &(Vec<Row>, Vec<(String, String)>),
    right: &(Vec<Row>, Vec<(String, String)>),
    what: &str,
) {
    type Stored = (Vec<Row>, Vec<(String, String)>);
    let names = |stored: &Stored| {
        let mut names: Vec<String> = stored.0.iter().map(|row| row.0.clone()).collect();
        names.extend(stored.1.iter().map(|(file, _)| file.clone()));
        names.sort();
        names.dedup();
        names
    };
    assert_eq!(names(left), names(right), "{what}: names accounted for");

    let unnamed = |stored: &Stored| {
        let mut rows: Vec<Row> = stored.0.clone();
        for row in &mut rows {
            row.0.clear();
        }
        rows.sort();
        rows
    };
    assert!(
        unnamed(left) == unnamed(right),
        "{what}: stored activities differ"
    );
    assert_eq!(left.1.len(), right.1.len(), "{what}: duplicates");

    // The names in a pair, on either side.
    let paired: Vec<&String> = left
        .1
        .iter()
        .chain(&right.1)
        .flat_map(|(file, of)| [file, of])
        .collect();
    let others = |stored: &Stored| -> Vec<Row> {
        stored
            .0
            .iter()
            .filter(|row| !paired.contains(&&row.0))
            .cloned()
            .collect()
    };
    assert!(
        others(left) == others(right),
        "{what}: other activities differ"
    );
}

#[test]
fn test_import_summary_lines() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path().join("acts");
    fs::create_dir(&dir).unwrap();
    let db = tmp.path().join("db.sqlite3");
    for n in 0..4 {
        fs::write(dir.join(format!("{n}.gpx")), ride(n, 50)).unwrap();
    }

    let (ok, out) = import(&db, &[dir.to_str().unwrap()]);
    assert!(ok, "{out}");
    assert_eq!(
        summary_line(&out),
        "imported=4 updated=0 skipped=0 duplicates=0 failed=0 pruned=0"
    );

    // One new, one changed, one gone, one a copy, and two as they were.
    fs::write(dir.join("4.gpx"), ride(4, 50)).unwrap();
    fs::write(dir.join("1.gpx"), ride(11, 50)).unwrap();
    fs::remove_file(dir.join("0.gpx")).unwrap();
    fs::write(dir.join("copy.gpx"), ride(2, 50)).unwrap();
    let (ok, out) = import(&db, &[dir.to_str().unwrap(), "--prune"]);
    assert!(ok, "{out}");
    assert_eq!(
        summary_line(&out),
        "imported=1 updated=1 skipped=2 duplicates=1 failed=0 pruned=1"
    );
    let plain = strip_ansi(&out);
    assert!(
        plain.contains("pruned, its file no longer exists") && plain.contains("0.gpx"),
        "each pruned activity is named: {plain}"
    );
    assert!(
        plain.contains("1 files were read again, as they have changed since they were imported"),
        "{plain}"
    );
    // Results, but not the routine lines, without `-v`.
    assert!(!plain.contains("starting activity import"), "{plain}");
    assert_eq!(stored(&db), fresh(&dir, tmp.path(), "fresh.sqlite3"));

    let (ok, out) = import(&db, &[dir.to_str().unwrap(), "--prune"]);
    assert!(ok, "{out}");
    assert_eq!(
        summary_line(&out),
        "imported=0 updated=0 skipped=5 duplicates=0 failed=0 pruned=0"
    );
}

#[test]
fn test_prune_refuses_a_missing_or_empty_directory() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path().join("acts");
    fs::create_dir(&dir).unwrap();
    let db = tmp.path().join("db.sqlite3");
    for n in 0..3 {
        fs::write(dir.join(format!("{n}.gpx")), ride(n, 50)).unwrap();
    }
    let (ok, out) = import(&db, &[dir.to_str().unwrap()]);
    assert!(ok, "{out}");
    let before = stored(&db);
    assert_eq!(before.0.iter().filter(|r| r.5 == Some(2)).count(), 3);

    // The directory is gone, as when the disk it's on isn't there.
    let away = tmp.path().join("away");
    fs::rename(&dir, &away).unwrap();
    let (ok, out) = import(&db, &[dir.to_str().unwrap(), "--prune"]);
    assert!(!ok, "{out}");
    assert!(out.contains("No such file or directory"), "{out}");
    assert_eq!(stored(&db), before);

    // It's there, with nothing in it: a mount point without its disk.
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("readme.txt"), "not an activity").unwrap();
    let (ok, out) = import(&db, &[dir.to_str().unwrap(), "--prune"]);
    assert!(!ok, "{out}");
    assert!(out.contains("no activity files found"), "{out}");
    assert_eq!(stored(&db), before);

    // Without --prune that's an import with nothing to do.
    let (ok, out) = import(&db, &[dir.to_str().unwrap()]);
    assert!(ok, "{out}");
    assert_eq!(stored(&db), before);

    // The disk is back.
    fs::remove_dir_all(&dir).unwrap();
    fs::rename(&away, &dir).unwrap();
    let (ok, out) = import(&db, &[dir.to_str().unwrap(), "--prune"]);
    assert!(ok, "{out}");
    assert_eq!(
        summary_line(&out),
        "imported=0 updated=0 skipped=3 duplicates=0 failed=0 pruned=0"
    );
}

/// Start an import and kill it once it has written `after` more rows than
/// there were. Returns whether it was still running when it was killed.
fn import_and_kill(db: &Path, dir: &Path, table: &str, after: i64) -> bool {
    let count = |db: &Path| -> i64 {
        rusqlite::Connection::open(db)
            .and_then(|conn| {
                conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
            })
            .unwrap_or(0)
    };
    let at_start = if db.exists() { count(db) } else { 0 };

    let mut cmd = induction(db, &[]);
    cmd.arg("import")
        .arg(dir)
        .arg("--prune")
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = cmd.spawn().unwrap();
    let started = Instant::now();
    loop {
        if child.try_wait().unwrap().is_some() {
            return false;
        }
        if db.exists() && (count(db) - at_start).abs() >= after {
            child.kill().unwrap();
            child.wait().unwrap();
            return true;
        }
        assert!(started.elapsed() < Duration::from_secs(120));
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn test_interrupted_import_is_finished_by_the_next_one() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path().join("acts");
    fs::create_dir(&dir).unwrap();
    let files = 120;
    let write_all = |offset: usize| {
        for n in 0..files {
            fs::write(dir.join(format!("{n}.gpx")), ride(n + offset, 1500)).unwrap();
        }
        // Two tracks in one file, and a copy of another file.
        let two = ride(500 + offset, 800).replace("</gpx>", "")
            + ride(600 + offset, 800)
                .split_once("<trk>")
                .map(|(_, rest)| format!("<trk>{rest}"))
                .unwrap()
                .as_str();
        fs::write(dir.join("two.gpx"), two).unwrap();
        fs::write(dir.join("copy.gpx"), ride(3 + offset, 1500)).unwrap();
    };
    write_all(0);

    let mut killed = 0;
    for (round, after) in [5, 40, 90].into_iter().enumerate() {
        // A first import, stopped part of the way through.
        let db = tmp.path().join(format!("first-{round}.sqlite3"));
        if import_and_kill(&db, &dir, "activities", after) {
            killed += 1;
        }
        let (ok, out) = import(&db, &[dir.to_str().unwrap(), "--prune"]);
        assert!(ok, "{out}");
        let expected = fresh(&dir, tmp.path(), &format!("fresh-first-{round}.sqlite3"));
        assert_eq!(
            expected.0.iter().filter(|r| r.5 == Some(2)).count(),
            files + 2
        );
        assert_same_but_for_which_copy(
            &stored(&db),
            &expected,
            &format!("after a first import killed at {after}"),
        );

        // Every file changes, some go, and the import of that is stopped.
        write_all(1000 * (round + 1));
        for n in 0..10 {
            fs::remove_file(dir.join(format!("{}.gpx", n * 7 + round))).unwrap();
        }
        if import_and_kill(&db, &dir, "import_files", after / 2) {
            killed += 1;
        }
        let (ok, out) = import(&db, &[dir.to_str().unwrap(), "--prune"]);
        assert!(ok, "{out}");
        let expected = fresh(&dir, tmp.path(), &format!("fresh-second-{round}.sqlite3"));
        assert_same_but_for_which_copy(
            &stored(&db),
            &expected,
            &format!("after an update killed at {after}"),
        );

        let (ok, out) = import(&db, &[dir.to_str().unwrap(), "--prune"]);
        assert!(ok, "{out}");
        assert!(
            summary_line(&out).starts_with("imported=0 updated=0 "),
            "{out}"
        );
        write_all(0);
    }
    assert!(
        killed >= 4,
        "only {killed} of 6 imports were stopped while running"
    );
}

#[test]
fn test_server_reads_while_an_import_runs() {
    let tmp = tempdir().unwrap();
    let dir: PathBuf = tmp.path().join("acts");
    fs::create_dir(&dir).unwrap();
    let db = tmp.path().join("db.sqlite3");
    let files = 150;
    for n in 0..files {
        fs::write(dir.join(format!("{n}.gpx")), ride(n, 1000)).unwrap();
    }
    let (ok, out) = import(&db, &[dir.to_str().unwrap()]);
    assert!(ok, "{out}");

    let mut server = Server::start(&db, &["serve"], &[]).unwrap();
    let low = "/tile/2/1/1";
    let near = format!("/tile/{}", tile_at(40.3, -83.0, 10));
    assert_eq!(server.get(low).status, 200);

    // Every file changes and a third of them go, while tiles are read.
    for n in 0..files {
        if n % 3 == 0 {
            fs::remove_file(dir.join(format!("{n}.gpx"))).unwrap();
        } else {
            fs::write(dir.join(format!("{n}.gpx")), ride(n + 2000, 1000)).unwrap();
        }
    }
    let mut cmd = induction(&db, &[]);
    cmd.arg("import")
        .arg(&dir)
        .arg("--prune")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().unwrap();

    let mut requests = 0;
    let mut during = 0;
    loop {
        let running = child.try_wait().unwrap().is_none();
        for target in [low, near.as_str(), "/"] {
            let status = server.get(target).status;
            assert!(
                status == 200 || status == 204,
                "{target} gave {status}\n{}",
                server.log()
            );
            requests += 1;
            if running {
                during += 1;
            }
        }
        if !running {
            break;
        }
    }
    let out = child.wait_with_output().unwrap();
    let text = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(out.status.success(), "{text}");
    assert_eq!(
        summary_line(&text),
        format!(
            "imported=0 updated={} skipped=0 duplicates=0 failed=0 pruned={}",
            files - files / 3,
            files / 3
        )
    );
    assert!(
        during > 0,
        "no request was made while the import ran ({requests} in all)"
    );
    assert!(server.is_running());
    assert!(!server.log().contains("panicked"), "{}", server.log());

    assert_eq!(stored(&db), fresh(&dir, tmp.path(), "fresh.sqlite3"));
}

#[test]
fn test_reset_with_prune_checks_the_directory_first() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path().join("acts");
    fs::create_dir(&dir).unwrap();
    let db = tmp.path().join("db.sqlite3");
    for n in 0..3 {
        fs::write(dir.join(format!("{n}.gpx")), ride(n, 50)).unwrap();
    }
    let (ok, out) = import(&db, &[dir.to_str().unwrap()]);
    assert!(ok, "{out}");
    let before = stored(&db);
    assert!(!before.0.is_empty());

    // Missing: nothing is reset, with or without --prune.
    let away = tmp.path().join("away");
    fs::rename(&dir, &away).unwrap();
    for args in [&["--reset", "--prune"][..], &["--reset"][..]] {
        let mut all = vec![dir.to_str().unwrap()];
        all.extend(args);
        let (ok, out) = import(&db, &all);
        assert!(!ok, "{out}");
        assert!(out.contains("No such file or directory"), "{out}");
        assert_eq!(stored(&db), before, "{args:?}");
    }

    // There, with no activity files in it: refused before anything is removed
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("readme.txt"), "not an activity").unwrap();
    for args in [&["--reset", "--prune"][..], &["--reset"][..]] {
        let (ok, out) = import(&db, &[&[dir.to_str().unwrap()], args].concat());
        assert!(!ok, "{out}");
        assert!(out.contains("no activity files found"), "{out}");
        assert!(!strip_ansi(&out).contains("database reset"), "{out}");
        assert_eq!(stored(&db), before, "{args:?}");
    }

    // Back again: reset, then everything is imported afresh.
    fs::remove_dir_all(&dir).unwrap();
    fs::rename(&away, &dir).unwrap();
    let (ok, out) = import(&db, &[dir.to_str().unwrap(), "--reset", "--prune"]);
    assert!(ok, "{out}");
    assert!(strip_ansi(&out).contains("database reset"), "{out}");
    assert_eq!(
        summary_line(&out),
        "imported=3 updated=0 skipped=0 duplicates=0 failed=0 pruned=0"
    );
    assert_eq!(stored(&db), before);
}

#[test]
fn test_upload_of_an_empty_or_foreign_file_is_refused() {
    let tmp = tempdir().unwrap();
    let db = tmp.path().join("db.sqlite3");
    init_db(&db);
    let server = Server::start(&db, &["serve", "--upload"], &[]).unwrap();

    let upload = |name: &str, content: &str| {
        let body = format!(
            "--XX\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\n\
             Content-Type: application/octet-stream\r\n\r\n{content}\r\n--XX--\r\n"
        );
        let resp = server.request(
            "POST",
            "/upload",
            &[("Content-Type", "multipart/form-data; boundary=XX")],
            body.as_bytes(),
        );
        (resp.status, resp.text())
    };

    assert_eq!(upload("a.gpx", &ride(1, 50)).0, 200);
    for (name, content) in [
        ("a.gpx", ""),
        ("a.gpx", "   "),
        ("a.gpx", "not a GPX file"),
        ("a.gpx", "<html><body>503</body></html>"),
        ("b.tcx", ""),
        ("b.tcx", "<html><body>503</body></html>"),
        ("c.fit", ""),
        ("c.fit", "not a FIT file"),
    ] {
        let (status, text) = upload(name, content);
        assert_eq!(
            (status, text.as_str()),
            (422, "couldn't read file"),
            "{name}: {content:?}"
        );
    }

    // The upload which went before under that name is still there.
    assert_eq!(stored_files(&db), ["upload:a.gpx"]);
}

/// Each `serve --write-access` mode, as a running server says it in its log
/// and answers a write.
#[test]
fn test_serve_write_access_modes() {
    let tmp = tempdir().unwrap();
    let db = tmp.path().join("db.sqlite3");
    init_db(&db);
    let layers = r#"{"layers": [{"id": "all", "name": "All", "filter": null,
        "color": null, "gradient": null, "shown": true}]}"#;

    // `(mode, passphrase, log line, PUT /api/layers without and with it)`.
    // The tests' servers listen on 127.0.0.1.
    let cases = [
        (
            None,
            None,
            "write access: open, as INDUCTION_PASSPHRASE is not set",
            200,
            200,
        ),
        (
            Some("auto"),
            Some("pw"),
            "write access: passphrase, as the passphrase is set",
            401,
            200,
        ),
        (
            Some("passphrase"),
            Some("pw"),
            "write access: passphrase, chosen with",
            401,
            200,
        ),
        (
            Some("open"),
            None,
            "write access: open, chosen with --write-access",
            200,
            200,
        ),
        (
            Some("off"),
            Some("pw"),
            "write access: off, chosen with --write-access",
            403,
            403,
        ),
        (
            Some("off"),
            None,
            "write access: off, chosen with --write-access",
            403,
            403,
        ),
    ];
    for (mode, passphrase, logged, without, with) in cases {
        let mut args = vec!["serve"];
        if let Some(mode) = mode {
            args.extend(["--write-access", mode]);
        }
        let env: Vec<(&str, &str)> = passphrase
            .map(|p| ("INDUCTION_PASSPHRASE", p))
            .into_iter()
            .collect();
        let server = Server::start(&db, &args, &env).unwrap();
        let log = server.log();
        assert!(log.contains(logged), "{mode:?}: {log}");
        // Only chosen `open` is a warning.
        let warned = log
            .lines()
            .any(|l| l.contains("WARN") && l.contains("write access"));
        assert_eq!(warned, mode == Some("open"), "{mode:?}: {log}");

        let put = |headers: &[(&str, &str)]| {
            let mut all = vec![("Content-Type", "application/json")];
            all.extend_from_slice(headers);
            server
                .request("PUT", "/api/layers", &all, layers.as_bytes())
                .status
        };
        assert_eq!(put(&[]), without, "{mode:?}");
        assert_eq!(put(&[("Authorization", "Bearer pw")]), with, "{mode:?}");
        assert_eq!(server.get("/api/layers").status, 200, "{mode:?}");
    }
}

/// The log lines about requests: none for a request which went well, one
/// each with `-v`, and always one for a server error.
#[test]
fn test_server_logs_requests_only_when_asked() {
    let tmp = tempdir().unwrap();
    let db = tmp.path().join("db.sqlite3");
    init_db(&db);
    let requests = |log: &str| {
        log.lines()
            .filter(|line| line.contains("uri=/api/activity-count"))
            .count()
    };

    let server = Server::start(&db, &["serve"], &[]).unwrap();
    assert_eq!(server.get("/api/activity-count").status, 200);
    assert_eq!(server.get("/api/activity-count").status, 200);
    let log = strip_ansi(&server.log());
    assert_eq!(requests(&log), 0, "{log}");
    // What someone starting it needs: where it listens, and who can write.
    assert!(log.contains("listening on http://127.0.0.1:"), "{log}");
    assert!(log.contains("write access: open"), "{log}");
    assert!(log.contains("optional endpoints: none"), "{log}");
    assert!(!log.contains("starting server"), "{log}");
    drop(server);

    let server = Server::start(&db, &["serve", "-v"], &[]).unwrap();
    assert_eq!(server.get("/api/activity-count").status, 200);
    assert_eq!(server.get("/api/activity-count").status, 200);
    let log = strip_ansi(&server.log());
    assert_eq!(requests(&log), 2, "{log}");
    assert!(log.contains("starting server"), "{log}");
    assert!(!log.contains("TRACE"), "-vv only: {log}");
    drop(server);

    // A server error is logged without `-v`, with what was asked for.
    let server = Server::start(&db, &["serve", "--upload"], &[]).unwrap();
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute_batch("DROP TABLE saved_layers")
        .unwrap();
    assert_eq!(server.get("/api/layers").status, 500);
    let log = strip_ansi(&server.log());
    let failed: Vec<&str> = log
        .lines()
        .filter(|line| line.contains("request failed"))
        .collect();
    assert_eq!(failed.len(), 1, "{log}");
    assert!(
        failed[0].contains("ERROR") && failed[0].contains("uri=/api/layers"),
        "{log}"
    );
    assert!(log.contains("optional endpoints: /upload"), "{log}");
}

/// A wrong passphrase gets a warning without `-v`, which never has the
/// passphrase in it. Other refusals don't.
#[test]
fn test_wrong_passphrase_is_logged() {
    let tmp = tempdir().unwrap();
    let db = tmp.path().join("db.sqlite3");
    init_db(&db);
    let server =
        Server::start(&db, &["serve"], &[("INDUCTION_PASSPHRASE", "open sesame")]).unwrap();

    assert_eq!(server.post("/api/unlock", &[], "").status, 401);
    assert!(!strip_ansi(&server.log()).contains("refused"));

    let wrong = [("Authorization", "Bearer guess-one")];
    assert_eq!(server.post("/api/unlock", &wrong, "").status, 401);
    let log = strip_ansi(&server.log());
    let warned: Vec<&str> = log
        .lines()
        .filter(|line| line.contains("wrong passphrase"))
        .collect();
    assert_eq!(warned.len(), 1, "{log}");
    assert!(warned[0].contains("WARN"), "{log}");
    assert!(
        !log.contains("guess-one") && !log.contains("open sesame"),
        "{log}"
    );
}

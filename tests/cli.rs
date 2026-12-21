use assert_cmd::assert::Assert;
use assert_cmd::cargo_bin;
use assert_cmd::prelude::*;
use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::tempdir;

fn build_subcommand(db_path: &Path, subcommand: &str, args: &[&str]) -> Assert {
    Command::new(cargo_bin!())
        .arg("--db")
        .arg(db_path)
        .arg(subcommand)
        .args(args)
        .assert()
}

fn get_activity_count(db_path: &Path) -> usize {
    let assert = build_subcommand(db_path, "activities", &["--count"]);
    let result = assert.success();
    let output = result.get_output();
    let count = String::from_utf8_lossy(&output.stdout);
    count.trim().parse().expect("valid count")
}

const TEST_DATA_DIR: &str = "tests/fixtures/";

#[test]
fn test_import_and_activities_count() {
    let temp_dir = tempdir().unwrap();
    let db_path = temp_dir.path().join("test.sqlite3");

    build_subcommand(
        &db_path,
        "import",
        &[
            TEST_DATA_DIR,
            "--join",
            &format!("{}/metadata.csv", TEST_DATA_DIR),
        ],
    )
    .success();

    // Of the six fixture files, no_track_data.tcx has no positions.
    assert_eq!(get_activity_count(&db_path), 5);

    let filtered_assert = build_subcommand(
        &db_path,
        "activities",
        &[
            "--filter",
            // The CSV has `ride` and `run`, stored as `cycling` and `running`.
            // virtual_ride.gpx is a ride too, so it's left out by `virtual`.
            "activity_type in [cycling, running] && virtual != true",
            "--before=2025-09-01",
        ],
    );
    let filtered_result = filtered_assert.success();
    let filtered_output = filtered_result.get_output();

    let filtered_output_str = String::from_utf8_lossy(&filtered_output.stdout);
    let lines: Vec<&str> = filtered_output_str.lines().collect();
    assert_eq!(lines.len(), 1, "Should match only one activity");
    assert!(lines[0].contains("sample.gpx"));
}

#[test]
fn test_import_fit_file() {
    let temp_dir = tempdir().unwrap();
    let db_path = temp_dir.path().join("test.sqlite3");

    build_subcommand(
        &db_path,
        "import",
        &[&format!("{}activities/sample.fit", TEST_DATA_DIR)],
    )
    .success();

    assert_eq!(get_activity_count(&db_path), 1);

    let filtered_assert = build_subcommand(&db_path, "activities", &[]);
    let filtered_result = filtered_assert.success();
    let filtered_output = filtered_result.get_output();

    let filtered_output_str = String::from_utf8_lossy(&filtered_output.stdout);
    let lines: Vec<&str> = filtered_output_str.lines().collect();

    // Not a great test, but check that we've pulled something out of both the
    // FileId/Session blocks
    assert!(lines[0].contains(r#""manufacturer":"garmin","#));
    assert!(lines[0].contains(r#""total_calories":1188,"#));
}

#[test]
fn test_strava_export_keys_by_activity_id() {
    let temp_dir = tempdir().unwrap();
    let db_path = temp_dir.path().join("test.sqlite3");

    // A metadata CSV with an `Activity ID` column marks a Strava export, so
    // activities are stored keyed by `strava:{id}` rather than their file path.
    build_subcommand(
        &db_path,
        "import",
        &[
            TEST_DATA_DIR,
            "--join",
            &format!("{}/strava_export.csv", TEST_DATA_DIR),
        ],
    )
    .success();

    let assert = build_subcommand(&db_path, "activities", &[]);
    let result = assert.success();
    let output = String::from_utf8_lossy(&result.get_output().stdout);

    assert!(
        output.contains("strava:19387121985"),
        "expected strava-keyed file, got: {output}"
    );
    assert!(
        !output.contains("sample.gpx"),
        "file path should not be used as the key: {output}"
    );
}

#[test]
fn test_import_deduplication() {
    let temp_dir = tempdir().unwrap();
    let db_path = temp_dir.path().join("test.sqlite3");

    // Import the activities twice
    build_subcommand(&db_path, "import", &[TEST_DATA_DIR]).success();
    build_subcommand(&db_path, "import", &[TEST_DATA_DIR]).success();

    assert_eq!(
        get_activity_count(&db_path),
        5,
        "Should deduplicate identical imports"
    );
}

#[test]
fn test_import_multi_track_gpx() {
    let temp_dir = tempdir().unwrap();
    let db_path = temp_dir.path().join("test.sqlite3");

    // Five tracks: one is unreadable, and one of the other four is virtual.
    let file = "tests/fixtures_multitrack/multi_track.gpx";
    // The unreadable track makes the exit status a failure. The rest is in.
    build_subcommand(&db_path, "import", &[file]).failure();
    assert_eq!(get_activity_count(&db_path), 4);

    let assert = build_subcommand(&db_path, "activities", &[]);
    let result = assert.success();
    let output = String::from_utf8_lossy(&result.get_output().stdout);
    let lines: Vec<_> = output.lines().collect();

    // The first track is keyed by the file alone, later ones by position.
    assert!(lines.iter().any(|l| l.contains("multi_track.gpx\"")));
    assert!(lines.iter().any(|l| l.contains("multi_track.gpx#2\"")));
    assert!(lines.iter().any(|l| l.contains("multi_track.gpx#4\"")));
    assert!(lines.iter().any(|l| l.contains("multi_track.gpx#5\"")));
    assert!(output.contains("Spring R&R <fast> ---- Racing"), "{output}");

    // Importing again doesn't duplicate anything.
    build_subcommand(&db_path, "import", &[file]).failure();
    build_subcommand(&db_path, "import", &["tests/fixtures_multitrack/"]).failure();
    assert_eq!(get_activity_count(&db_path), 4);
}

#[test]
fn test_tile_rendering_with_empty_db() {
    let temp_dir = tempdir().unwrap();
    let db_path = temp_dir.path().join("test.sqlite3");
    let output_file = temp_dir.path().join("tile.png");

    // Ensure the DB exists, but doesn't actually contain any activities.
    build_subcommand(
        &db_path,
        "import",
        &[&format!("{}activities/no_track_data.tcx", TEST_DATA_DIR)],
    )
    .success();

    build_subcommand(
        &db_path,
        "tile",
        &[
            "0/0/0",
            "--width=256",
            "--output",
            output_file.to_str().unwrap(),
        ],
    )
    .success();

    assert!(
        output_file.exists(),
        "Tile should be rendered even with empty DB"
    );
}

#[test]
fn test_import_and_tile_rendering() {
    let temp_dir = tempdir().unwrap();
    let db_path = temp_dir.path().join("test.sqlite3");
    let output_file = temp_dir.path().join("tile.png");

    build_subcommand(&db_path, "import", &[TEST_DATA_DIR]).success();

    build_subcommand(
        &db_path,
        "tile",
        &[
            "0/0/0",
            "--width=256",
            "--output",
            output_file.to_str().unwrap(),
        ],
    )
    .success();

    assert!(output_file.exists(), "Tile should be rendered");
    let metadata = fs::metadata(&output_file).unwrap();
    assert!(metadata.len() > 0, "Tile should have content");
}

#[test]
fn test_filter_by_date_after() {
    let temp_dir = tempdir().unwrap();
    let db_path = temp_dir.path().join("test.sqlite3");

    build_subcommand(&db_path, "import", &[TEST_DATA_DIR]).success();

    let assert = build_subcommand(&db_path, "activities", &["--before", "2023-07-01"]);
    let result = assert.success();
    let output = result.get_output();

    let activities = String::from_utf8_lossy(&output.stdout);
    assert_eq!(activities.lines().count(), 1);
    assert!(activities.contains("sample.fit"));
}

#[test]
fn test_virtual_activities_skipped_when_asked() {
    let temp_dir = tempdir().unwrap();
    let db_path = temp_dir.path().join("test.sqlite3");
    let virtual_dir = format!("{}/activities/virtual/", TEST_DATA_DIR);

    let assert = build_subcommand(&db_path, "import", &[&virtual_dir, "--skip-virtual"]).success();
    assert_eq!(get_activity_count(&db_path), 0);
    let stderr = String::from_utf8_lossy(&assert.get_output().stderr).into_owned();
    assert!(
        stderr.contains("2 files or tracks with nothing to import (no positions, or a virtual"),
        "{stderr}"
    );

    // The old flag is gone.
    build_subcommand(&db_path, "import", &[&virtual_dir, "--keep-virtual"]).failure();
}

#[test]
fn test_add_mask() {
    let temp_dir = tempdir().unwrap();
    let db_path = temp_dir.path().join("test.sqlite3");

    let assert = build_subcommand(
        &db_path,
        "mask",
        &["add", "home", "--circle=52.5200,13.4050", "--radius=500"],
    );
    let result = assert.success();
    let output = result.get_output();

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("home - circle, 52.52000,13.40500 (radius: 500m)"));
}

#[test]
fn test_remove_mask() {
    let temp_dir = tempdir().unwrap();
    let db_path = temp_dir.path().join("test.sqlite3");

    build_subcommand(&db_path, "mask", &["add", "home", "--circle=10,10"]).success();
    build_subcommand(&db_path, "mask", &["add", "work", "--circle=0,0"]).success();

    build_subcommand(&db_path, "mask", &["remove", "home"]).success();

    let list_assert = build_subcommand(&db_path, "mask", &["list"]);
    let list_result = list_assert.success();
    let list_output = list_result.get_output();
    let list_stdout = String::from_utf8_lossy(&list_output.stdout);

    assert!(list_stdout.contains("work"));
    assert!(!list_stdout.contains("home"));
}

#[test]
fn test_mask_duplicate_name_updates() {
    let temp_dir = tempdir().unwrap();
    let db_path = temp_dir.path().join("test.sqlite3");

    build_subcommand(
        &db_path,
        "mask",
        &["add", "home", "--circle=52.5200,13.4050"],
    )
    .success();

    // Add same name with different coordinates - should replace
    build_subcommand(
        &db_path,
        "mask",
        &["add", "home", "--circle=51.5074,0.1278", "--radius=1000"],
    )
    .success();

    // List masks - should only have one
    let list_result = build_subcommand(&db_path, "mask", &["list"]).success();
    let list_output = String::from_utf8_lossy(&list_result.get_output().stdout);
    assert_eq!(list_output.matches("home").count(), 1);
    assert!(list_output.contains("home - circle, 51.50740,0.12780 (radius: 1000m)"));
}

#[test]
fn test_polygon_masks() {
    let temp_dir = tempdir().unwrap();
    let db = temp_dir.path().join("test.sqlite3");
    let square = "42.0,-83.0 42.0,-82.99 42.01,-82.99 42.01,-83.0";
    let ring = "[[-83.0,42.0],[-82.99,42.0],[-82.99,42.01],[-83.0,42.01],[-83.0,42.0]]";

    let out =
        stdout(build_subcommand(&db, "mask", &["add", "square", "--polygon", square]).success());
    assert!(
        out.contains("square - polygon, 4 points (about 827 m by 1.1 km)"),
        "{out}"
    );

    // GeoJSON from a file, and from standard input.
    let file = temp_dir.path().join("area.geojson");
    std::fs::write(
        &file,
        format!(r#"{{"type":"Feature","properties":{{}},"geometry":{{"type":"Polygon","coordinates":[{ring}]}}}}"#),
    )
    .unwrap();
    build_subcommand(
        &db,
        "mask",
        &["add", "file", "--geojson", file.to_str().unwrap()],
    )
    .success();
    assert_cmd::Command::new(cargo_bin!())
        .arg("--db")
        .arg(&db)
        .args(["mask", "add", "stdin", "--geojson", "-"])
        .write_stdin(format!(r#"{{"type":"Polygon","coordinates":[{ring}]}}"#))
        .assert()
        .success();
    build_subcommand(&db, "mask", &["add", "circle", "--circle", "42.5,-83.5"]).success();

    let list = stdout(build_subcommand(&db, "mask", &["list"]).success());
    for line in [
        "square - polygon, 4 points",
        "file - polygon, 4 points",
        "stdin - polygon, 4 points",
        "circle - circle, 42.50000,-83.50000 (radius: 500m)",
    ] {
        assert!(list.contains(line), "{list}");
    }

    // As stored.
    let json: serde_json::Value = serde_json::from_str(&stdout(
        build_subcommand(&db, "mask", &["list", "--json"]).success(),
    ))
    .unwrap();
    assert_eq!(json[0]["polygon"][1], serde_json::json!([42.0, -82.99]));
    assert_eq!(
        json[3],
        serde_json::json!({"name": "circle", "lat": 42.5, "lon": -83.5, "radius": 500.0})
    );
    assert_eq!(json[1]["polygon"], json[2]["polygon"]);
    assert_eq!(json[0]["polygon"], json[1]["polygon"]);

    let show = stdout(build_subcommand(&db, "mask", &["show", "square"]).success());
    assert!(show.contains("  42.01,-82.99\n"), "{show}");
    let feature: serde_json::Value = serde_json::from_str(&stdout(
        build_subcommand(&db, "mask", &["show", "square", "--geojson"]).success(),
    ))
    .unwrap();
    assert_eq!(
        feature["geometry"]["coordinates"][0],
        serde_json::from_str::<serde_json::Value>(ring).unwrap()
    );
    build_subcommand(&db, "mask", &["show", "nothing"]).failure();

    // The names, as before.
    let config = stdout(build_subcommand(&db, "config", &["list"]).success());
    assert!(
        config.contains("4 areas: square, file, stdin, circle"),
        "{config}"
    );

    // Refusals.
    for (args, expected) in [
        (
            vec!["--polygon", "42.0,-83.0 42.0,-82.99"],
            "at least 3 points",
        ),
        (vec!["--polygon", "42.0,-83.0 42.0 -82.99"], "point 2"),
        (vec!["--polygon", "0,0 1,1 1,0 0,1"], "edges cross"),
        (
            vec!["--polygon", square, "--radius", "5"],
            "cannot be used with",
        ),
        (
            vec!["--polygon", square, "--circle", "1,1"],
            "cannot be used with",
        ),
        (vec![], "required"),
    ] {
        let mut all = vec!["add", "bad"];
        all.extend(args);
        let err = stderr(build_subcommand(&db, "mask", &all).failure());
        assert!(err.contains(expected), "{all:?}: {err}");
    }
    for (geojson, expected) in [
        (
            format!(r#"{{"type":"Polygon","coordinates":[{ring},{ring}]}}"#),
            "holes",
        ),
        (
            format!(r#"{{"type":"MultiPolygon","coordinates":[[{ring}]]}}"#),
            "add each as its own mask",
        ),
    ] {
        let err = stderr(
            assert_cmd::Command::new(cargo_bin!())
                .arg("--db")
                .arg(&db)
                .args(["mask", "add", "bad", "--geojson", "-"])
                .write_stdin(geojson)
                .assert()
                .failure(),
        );
        assert!(err.contains(expected), "{err}");
    }
    let list = stdout(build_subcommand(&db, "mask", &["list"]).success());
    assert!(!list.contains("bad"));
}

#[test]
fn test_generated_mask_keeps_no_trace_of_the_place() {
    let temp_dir = tempdir().unwrap();
    let db = temp_dir.path().join("test.sqlite3");
    let (lat, lon) = ("42.123456", "-83.654321");

    let assert = Command::new(cargo_bin!())
        .arg("--db")
        .arg(&db)
        .args([
            "-vv",
            "mask",
            "add",
            "home",
            "--generated",
            &format!("{lat},{lon}"),
            "--radius",
            "300",
        ])
        .assert()
        .success();
    let (out, err) = (
        String::from_utf8_lossy(&assert.get_output().stdout).into_owned(),
        String::from_utf8_lossy(&assert.get_output().stderr).into_owned(),
    );
    assert!(out.contains("home - polygon, "), "{out}");
    for text in [&out, &err] {
        assert!(!text.contains("42.12") && !text.contains("83.65"), "{text}");
    }

    let json: serde_json::Value = serde_json::from_str(&stdout(
        build_subcommand(&db, "mask", &["list", "--json"]).success(),
    ))
    .unwrap();
    let points = json[0]["polygon"].as_array().unwrap();
    assert!((12..=20).contains(&points.len()), "{json}");
    assert_eq!(
        json[0].as_object().unwrap().len(),
        2,
        "only a name and a polygon: {json}"
    );

    // Nowhere in the database's files.
    for entry in std::fs::read_dir(temp_dir.path()).unwrap() {
        let bytes = std::fs::read(entry.unwrap().path()).unwrap();
        let text = String::from_utf8_lossy(&bytes);
        assert!(!text.contains(lat) && !text.contains(&lon[1..]));
    }

    // A value which isn't a place is refused without being repeated.
    for bad in [
        "42.123456",
        "42.123456,-83.654321,1",
        "142.123456,-83.654321",
    ] {
        let err =
            stderr(build_subcommand(&db, "mask", &["add", "x", "--generated", bad]).failure());
        assert!(err.contains("the place must be LAT,LON"), "{err}");
        assert!(!err.contains("123456"), "{err}");
    }

    // Each run makes another shape.
    build_subcommand(
        &db,
        "mask",
        &["add", "home", "--generated", &format!("{lat},{lon}")],
    )
    .success();
    let again: serde_json::Value = serde_json::from_str(&stdout(
        build_subcommand(&db, "mask", &["list", "--json"]).success(),
    ))
    .unwrap();
    assert_ne!(again[0], json[0]);
}

#[test]
fn test_filter_not_equal() {
    let temp_dir = tempdir().unwrap();
    let db_path = temp_dir.path().join("test.sqlite3");

    // Import without metadata join - activities won't have activity_type
    build_subcommand(&db_path, "import", &[TEST_DATA_DIR]).success();

    let assert = build_subcommand(
        &db_path,
        "activities",
        &["--filter", "manufacturer != garmin"],
    );
    let result = assert.success();
    let output = result.get_output();

    let activities = String::from_utf8_lossy(&output.stdout);
    let lines: Vec<&str> = activities.lines().collect();

    // Should return the GPX and TCX files and the virtual ones (no
    // manufacturer property, or not Garmin's), but not sample.fit
    // (manufacturer=garmin)
    assert_eq!(
        lines.len(),
        4,
        "Should match activities without the property"
    );
    assert!(
        activities.contains("sample.gpx"),
        "Should contain gpx (no manufacturer)"
    );
    assert!(
        activities.contains("sample.tcx"),
        "Should contain tcx (no manufacturer)"
    );
    assert!(
        !activities.contains("sample.fit"),
        "Should not contain fit (manufacturer=garmin)"
    );
}

#[test]
fn test_export_pmtiles() {
    use pmtiles::{PmTilesReader, TileCoord, TileType};

    let temp_dir = tempdir().unwrap();
    let db_path = temp_dir.path().join("test.sqlite3");
    let output_file = temp_dir.path().join("heatmap.pmtiles");
    let tile_file = temp_dir.path().join("tile.png");

    build_subcommand(&db_path, "import", &[TEST_DATA_DIR]).success();

    let assert = build_subcommand(
        &db_path,
        "export",
        &[
            output_file.to_str().unwrap(),
            "--max-zoom=11",
            "--tile-size=256",
            "--gradient=orange",
            "--name=Test heatmap",
            "--attribution=me",
        ],
    );
    let result = assert.success();
    let stdout = String::from_utf8_lossy(&result.get_output().stdout);
    assert!(stdout.starts_with("Exported "), "got: {stdout}");

    let reader = PmTilesReader::new_with_path(&output_file).unwrap();

    let header = reader.get_header();
    assert_eq!(header.spec_version(), 3);
    assert_eq!(header.tile_type, TileType::Png);
    // The fixture activities are too short to draw anything below zoom 2 at
    // this size, and blank tiles are left out.
    assert_eq!((header.min_zoom, header.max_zoom), (2, 11));
    assert!(header.clustered());
    assert!(header.min_longitude < header.max_longitude);
    assert!(header.min_latitude < header.max_latitude);
    assert!((header.min_longitude..=header.max_longitude).contains(&header.center_longitude));
    assert!((header.min_latitude..=header.max_latitude).contains(&header.center_latitude));
    assert_eq!(header.n_addressed_tiles().map(|n| n.get()), Some(34));
    assert_ne!(header.leaf_offset(), 0);

    let metadata: serde_json::Value =
        serde_json::from_str(&reader.get_metadata().unwrap()).unwrap();
    assert_eq!(metadata["name"], "Test heatmap");
    assert_eq!(metadata["attribution"], "me");
    assert_eq!(metadata["format"], "png");
    assert_eq!(metadata.get("description"), None);

    // The archived tile should be identical to one rendered directly.
    let archived = reader
        .get_tile(TileCoord::new(10, 174, 408).unwrap())
        .unwrap()
        .expect("tile with activity data");
    assert_eq!(
        reader.get_tile(TileCoord::new(0, 0, 0).unwrap()).unwrap(),
        None
    );

    let decoder = png::Decoder::new(std::io::Cursor::new(&archived));
    let mut png_reader = decoder.read_info().unwrap();
    assert_eq!(png_reader.info().width, 256);
    assert_eq!(png_reader.info().color_type, png::ColorType::Indexed);
    let mut pixels = vec![0; png_reader.output_buffer_size().unwrap()];
    png_reader.next_frame(&mut pixels).unwrap();
    assert!(pixels.iter().any(|&px| px > 0), "tile should have data");

    build_subcommand(
        &db_path,
        "tile",
        &[
            "10/174/408",
            "--width=256",
            "--gradient=1:fc4a1a;10:f7b733;50:fdedce",
            "--output",
            tile_file.to_str().unwrap(),
        ],
    )
    .success();
    assert_eq!(archived.as_ref(), fs::read(&tile_file).unwrap().as_slice());
}

#[test]
fn test_export_pmtiles_invalid_options() {
    let temp_dir = tempdir().unwrap();
    let db_path = temp_dir.path().join("test.sqlite3");
    let output_file = temp_dir.path().join("heatmap.pmtiles");
    let output = output_file.to_str().unwrap();

    build_subcommand(&db_path, "import", &[TEST_DATA_DIR]).success();

    for args in [
        // Above the highest stored zoom
        &[output, "--max-zoom=17"][..],
        &[output, "--min-zoom=9", "--max-zoom=8"],
        &[output, "--tile-size=300"],
        &[output, "--gradient=nope"],
        // Inverted, then out of range
        &[output, "--bounds=10,10,-10,-10"],
        &[output, "--bounds=-10,-95,10,10"],
        // Matches nothing
        &[output, "--before=1990-01-01"],
        &[output, "--bounds=-1,-1,1,1", "--min-zoom=10"],
    ] {
        build_subcommand(&db_path, "export", args).failure();
        assert!(!output_file.exists(), "{args:?} left a file behind");
    }

    // An archive that is already there survives an export that fails, and
    // nothing else is left in the directory.
    fs::write(&output_file, b"an earlier export").unwrap();
    for args in [
        &[output, "--tile-size=300"][..],
        &[output, "--before=1990-01-01"],
    ] {
        build_subcommand(&db_path, "export", args).failure();
        assert_eq!(fs::read(&output_file).unwrap(), b"an earlier export");
    }
    let partial = fs::read_dir(temp_dir.path())
        .unwrap()
        .filter_map(|entry| entry.ok())
        .any(|entry| entry.file_name().to_string_lossy().ends_with(".partial"));
    assert!(!partial, "a partial archive was left behind");

    // And a good export replaces it.
    build_subcommand(&db_path, "export", &[output]).success();
    assert_ne!(fs::read(&output_file).unwrap(), b"an earlier export");

    // A directory can't be replaced by the archive. That is refused before
    // anything is rendered, not when the finished archive is moved there.
    let dir = temp_dir.path().join("a-directory");
    fs::create_dir(&dir).unwrap();
    let result = build_subcommand(&db_path, "export", &[dir.to_str().unwrap()]).failure();
    let stderr = String::from_utf8_lossy(&result.get_output().stderr);
    assert!(stderr.contains("output path is a directory"), "{stderr}");
    assert!(!stderr.contains("starting PMTiles export"), "{stderr}");
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
}

#[cfg(unix)]
#[test]
fn test_export_pmtiles_writes_through_a_symlink() {
    let temp_dir = tempdir().unwrap();
    let db_path = temp_dir.path().join("test.sqlite3");
    let real = temp_dir.path().join("real.pmtiles");
    let link = temp_dir.path().join("link.pmtiles");

    build_subcommand(&db_path, "import", &[TEST_DATA_DIR]).success();
    fs::write(&real, b"an earlier export").unwrap();
    std::os::unix::fs::symlink("real.pmtiles", &link).unwrap();

    // The archive goes to the file the link names, and the link stays one.
    build_subcommand(&db_path, "export", &[link.to_str().unwrap()]).success();
    assert!(
        fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(&fs::read(&real).unwrap()[..7], b"PMTiles");
}

#[test]
fn test_export_pmtiles_with_empty_db() {
    let temp_dir = tempdir().unwrap();
    let db_path = temp_dir.path().join("test.sqlite3");
    let output_file = temp_dir.path().join("heatmap.pmtiles");

    // Ensure the DB exists, but doesn't actually contain any activities.
    build_subcommand(
        &db_path,
        "import",
        &[&format!("{}activities/no_track_data.tcx", TEST_DATA_DIR)],
    )
    .success();

    let assert = build_subcommand(&db_path, "export", &[output_file.to_str().unwrap()]);
    let result = assert.failure();
    let stderr = String::from_utf8_lossy(&result.get_output().stderr);
    assert!(stderr.contains("no activity data to export"), "{stderr}");
    assert!(!output_file.exists());
}

#[test]
fn test_render_derived_height_is_limited() {
    let temp_dir = tempdir().unwrap();
    let db_path = temp_dir.path().join("test.sqlite3");
    let output = temp_dir.path().join("view.png");

    build_subcommand(&db_path, "import", &[TEST_DATA_DIR]).success();

    // A sliver of a viewport: the height that keeps its aspect ratio at this
    // width is billions of pixels, which used to abort on allocation.
    build_subcommand(
        &db_path,
        "render",
        &[
            "--bounds=0,-85,0.0001,85",
            "--width=4",
            "--output",
            output.to_str().unwrap(),
        ],
    )
    .success();

    let png = fs::read(&output).unwrap();
    let height = u32::from_be_bytes(png[20..24].try_into().unwrap());
    assert_eq!(height, 65536);
}

#[test]
fn test_output_over_the_database_is_refused() {
    let temp_dir = tempdir().unwrap();
    let db_path = temp_dir.path().join("test.sqlite3");
    let db = db_path.to_str().unwrap();

    build_subcommand(&db_path, "import", &[TEST_DATA_DIR]).success();
    let count = get_activity_count(&db_path);
    assert!(count > 0);

    // Each of these used to empty or delete the database file.
    let commands: [(&str, &[&str]); 3] = [
        ("export", &[db, "--max-zoom", "4"]),
        ("tile", &["0/0/0", "--output", db]),
        ("render", &["--bounds=-180,-85,180,85", "--output", db]),
    ];
    for (subcommand, args) in commands {
        let result = build_subcommand(&db_path, subcommand, args).failure();
        let stderr = String::from_utf8_lossy(&result.get_output().stderr);
        assert!(stderr.contains("output path is the database"), "{stderr}");

        assert_eq!(get_activity_count(&db_path), count, "after {subcommand}");
    }

    // Nor are the files SQLite keeps beside it, which usually aren't there
    // until the command itself opens the database.
    for suffix in ["-wal", "-shm", "-journal"] {
        let output = format!("{db}{suffix}");
        let result = build_subcommand(&db_path, "tile", &["0/0/0", "--output", &output]).failure();
        let stderr = String::from_utf8_lossy(&result.get_output().stderr);
        assert!(stderr.contains("output path is the database"), "{stderr}");
    }
    assert_eq!(get_activity_count(&db_path), count);
}

/// `file name => properties` for every activity, from `induction activities`.
fn get_properties(db_path: &Path) -> std::collections::HashMap<String, serde_json::Value> {
    let assert = build_subcommand(db_path, "activities", &[]);
    let result = assert.success();
    let output = String::from_utf8_lossy(&result.get_output().stdout).into_owned();

    output
        .lines()
        .map(|line| {
            let info: serde_json::Value = serde_json::from_str(line).expect("valid JSON");
            let file = info["file_name"].as_str().unwrap();
            let name = file.rsplit('/').next().unwrap().to_owned();
            (name, info["properties"].clone())
        })
        .collect()
}

#[test]
fn test_import_sets_activity_type() {
    let temp_dir = tempdir().unwrap();
    let db_path = temp_dir.path().join("test.sqlite3");

    build_subcommand(&db_path, "import", &[TEST_DATA_DIR]).success();

    let props = get_properties(&db_path);
    assert_eq!(props.len(), 5);
    assert_eq!(props["sample.fit"]["activity_type"], "cycling");
    assert_eq!(props["sample.fit"]["sport"], "cycling");
    assert_eq!(props["sample.tcx"]["activity_type"], "cycling");
    assert_eq!(props["sample.tcx"]["source_activity_type"], "Biking");
    assert_eq!(props["sample.gpx"]["activity_type"], "cycling");
    assert_eq!(props["sample.gpx"]["source_activity_type"], "ride");

    let count = |filter: &str| {
        let assert = build_subcommand(&db_path, "activities", &["--count", "--filter", filter]);
        let result = assert.success();
        let stdout = String::from_utf8_lossy(&result.get_output().stdout).into_owned();
        stdout.trim().parse::<usize>().expect("valid count")
    };
    assert_eq!(count("activity_type = cycling"), 5);
    assert_eq!(count("activity_type = cycling && virtual != true"), 3);
    assert_eq!(count("activity_type in [cycling, mountain_biking]"), 5);
    assert_eq!(count("source_activity_type = Biking"), 1);
}

#[test]
fn test_import_activity_type_option() {
    let temp_dir = tempdir().unwrap();
    let db_path = temp_dir.path().join("test.sqlite3");

    // One type for the whole run, including every track of a GPX file.
    build_subcommand(
        &db_path,
        "import",
        &[TEST_DATA_DIR, "--activity-type", "racing"],
    )
    .success();
    build_subcommand(
        &db_path,
        "import",
        &["tests/fixtures_multitrack/", "--activity-type", "Trail Run"],
    )
    // One of its tracks can't be read
    .failure();

    let props = get_properties(&db_path);
    assert_eq!(props.len(), 9);
    for name in [
        "sample.fit",
        "sample.gpx",
        "sample.tcx",
        "virtual-ride.fit",
        "virtual_ride.gpx",
    ] {
        assert_eq!(props[name]["activity_type"], "racing", "{name}");
    }
    for name in [
        "multi_track.gpx",
        "multi_track.gpx#2",
        "multi_track.gpx#4",
        "multi_track.gpx#5",
    ] {
        assert_eq!(props[name]["activity_type"], "trail_running", "{name}");
    }

    // The type found in the file is kept.
    assert_eq!(props["sample.fit"]["source_activity_type"], "cycling");
    assert_eq!(props["sample.tcx"]["source_activity_type"], "Biking");

    // Already imported activities are skipped, with a warning saying so.
    let rerun = build_subcommand(
        &db_path,
        "import",
        &[TEST_DATA_DIR, "--activity-type", "hiking"],
    )
    .success();
    let stderr = String::from_utf8_lossy(&rerun.get_output().stderr).into_owned();
    assert!(
        stderr.contains("skipped 5 files which were already imported and haven't changed"),
        "{stderr}"
    );
    assert_eq!(get_properties(&db_path), props);
}

#[test]
fn test_import_activity_type_option_loses_to_csv() {
    let temp_dir = tempdir().unwrap();
    let db_path = temp_dir.path().join("test.sqlite3");

    // strava_export.csv gives each sample file a type. The virtual ones
    // aren't in it.
    build_subcommand(
        &db_path,
        "import",
        &[
            TEST_DATA_DIR,
            "--join",
            &format!("{}/strava_export.csv", TEST_DATA_DIR),
            "--activity-type",
            "racing",
        ],
    )
    .success();

    let assert = build_subcommand(&db_path, "activities", &[]);
    let result = assert.success();
    let output = String::from_utf8_lossy(&result.get_output().stdout).into_owned();
    assert_eq!(output.matches(r#""activity_type":"cycling""#).count(), 1);
    assert_eq!(output.matches(r#""activity_type":"running""#).count(), 1);
    assert_eq!(output.matches(r#""activity_type":"workout""#).count(), 1);
    assert_eq!(output.matches(r#""activity_type":"racing""#).count(), 2);
}

#[test]
fn test_import_activity_type_option_rejects_empty() {
    let temp_dir = tempdir().unwrap();
    let db_path = temp_dir.path().join("test.sqlite3");

    for value in ["", "  "] {
        let assert = build_subcommand(
            &db_path,
            "import",
            &[TEST_DATA_DIR, "--activity-type", value],
        )
        .failure();
        let stderr = String::from_utf8_lossy(&assert.get_output().stderr).into_owned();
        assert!(stderr.contains("activity type can't be empty"), "{stderr}");
    }
    assert!(!db_path.exists(), "nothing should have been imported");
}

#[test]
fn test_virtual_activities_kept() {
    let temp_dir = tempdir().unwrap();
    let db_path = temp_dir.path().join("test.sqlite3");
    let virtual_dir = format!("{}/activities/virtual/", TEST_DATA_DIR);

    // Skipped with `--skip-virtual`, then picked up by a plain import of
    // the same directory. Only no_track_data.tcx is left out: it has no
    // positions. It's read again too, as there's no telling from its
    // record whether what was skipped in it was virtual.
    build_subcommand(&db_path, "import", &[TEST_DATA_DIR, "--skip-virtual"]).success();
    assert_eq!(get_activity_count(&db_path), 3);

    let assert = build_subcommand(&db_path, "import", &[TEST_DATA_DIR]).success();
    assert_eq!(get_activity_count(&db_path), 5);
    let stderr = String::from_utf8_lossy(&assert.get_output().stderr).into_owned();
    assert!(
        stderr.contains("3 files were read again, as they may hold virtual activities"),
        "{stderr}"
    );

    let props = get_properties(&db_path);
    assert_eq!(props["virtual-ride.fit"]["virtual"], true);
    assert_eq!(props["virtual-ride.fit"]["activity_type"], "cycling");
    assert_eq!(props["virtual_ride.gpx"]["virtual"], true);
    assert_eq!(props["virtual_ride.gpx"]["activity_type"], "cycling");
    assert_eq!(
        props["virtual_ride.gpx"]["source_activity_type"],
        "VirtualRide"
    );
    assert!(props["sample.fit"].get("virtual").is_none());

    let count = |filter: &str| {
        let assert = build_subcommand(&db_path, "activities", &["--count", "--filter", filter]);
        let result = assert.success();
        let stdout = String::from_utf8_lossy(&result.get_output().stdout).into_owned();
        stdout.trim().parse::<usize>().expect("valid count")
    };
    assert_eq!(count("virtual = true"), 2);
    assert_eq!(count("virtual != true"), 3);

    // They stay when a later import skips virtual activities.
    build_subcommand(&db_path, "import", &[&virtual_dir, "--skip-virtual"]).success();
    assert_eq!(get_activity_count(&db_path), 5);

    // A fresh import keeps them, and says only what it skipped.
    let fresh = temp_dir.path().join("fresh.sqlite3");
    let assert = build_subcommand(&fresh, "import", &[TEST_DATA_DIR]).success();
    assert_eq!(get_activity_count(&fresh), 5);
    let stderr = String::from_utf8_lossy(&assert.get_output().stderr).into_owned();
    assert!(
        stderr.contains("1 files or tracks with nothing to import (no positions)"),
        "{stderr}"
    );
}

#[test]
fn test_import_skips_duplicate_content() {
    let temp_dir = tempdir().unwrap();
    let db_path = temp_dir.path().join("test.sqlite3");

    // The same three files under other names, and in another directory.
    let data = temp_dir.path().join("data");
    fs::create_dir_all(data.join("copies")).unwrap();
    for name in ["sample.fit", "sample.gpx", "sample.tcx"] {
        let source = Path::new(TEST_DATA_DIR).join("activities").join(name);
        fs::copy(&source, data.join(name)).unwrap();
        fs::copy(&source, data.join("copies").join(format!("renamed-{name}"))).unwrap();
    }
    let data = data.to_str().unwrap();

    let import = || {
        let assert = build_subcommand(&db_path, "import", &[data]).success();
        let output = assert.get_output();
        let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
        text.push_str(&String::from_utf8_lossy(&output.stderr));

        // Drop the color codes the log lines are full of.
        let mut plain = String::new();
        let mut chars = text.chars();
        while let Some(c) = chars.next() {
            if c == '\u{1b}' {
                chars.by_ref().find(|c| *c == 'm');
            } else {
                plain.push(c);
            }
        }
        plain
    };

    let output = import();
    assert!(output.contains("imported=3"), "{output}");
    assert!(output.contains("duplicates=3"), "{output}");
    assert!(output.contains("failed=0"), "{output}");
    assert!(output.contains("activities --duplicates"), "{output}");
    assert_eq!(get_activity_count(&db_path), 3);

    // Which copy is kept doesn't depend on the order the files were read in:
    // it's the one whose path sorts first.
    let assert = build_subcommand(&db_path, "activities", &["--duplicates"]).success();
    let listing = String::from_utf8_lossy(&assert.get_output().stdout).into_owned();
    let lines: Vec<serde_json::Value> = listing
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(lines.len(), 3, "{listing}");
    for line in &lines {
        let skipped = line["file_name"].as_str().unwrap();
        let kept = line["duplicate_of"].as_str().unwrap();
        assert!(skipped.contains("/data/sample."), "{skipped}");
        assert!(kept.contains("/data/copies/renamed-sample."), "{kept}");
        assert_eq!(
            skipped.rsplit('.').next().unwrap(),
            kept.rsplit('.').next().unwrap()
        );
    }

    let assert = build_subcommand(&db_path, "activities", &["--duplicates", "--count"]);
    let count = String::from_utf8_lossy(&assert.success().get_output().stdout).into_owned();
    assert_eq!(count.trim(), "3");

    // Later runs skip all six, and change nothing.
    for _ in 0..3 {
        let output = import();
        assert!(output.contains("imported=0"), "{output}");
        assert!(output.contains("duplicates=0"), "{output}");
        assert_eq!(get_activity_count(&db_path), 3);
    }

    // `--reset` forgets the duplicates along with the activities.
    build_subcommand(&db_path, "import", &[data, "--reset"]).success();
    let assert = build_subcommand(&db_path, "activities", &["--duplicates", "--count"]);
    let count = String::from_utf8_lossy(&assert.success().get_output().stdout).into_owned();
    assert_eq!(count.trim(), "3");
    assert_eq!(get_activity_count(&db_path), 3);
}

#[test]
fn test_import_fuzzy_duplicates_option() {
    let temp_dir = tempdir().unwrap();
    let db_path = temp_dir.path().join("test.sqlite3");

    // A recording, and what another program's export of it looks like:
    // coordinates a hair off, and a point missing.
    let track = |scale: f64, skip: usize| {
        let mut xml = String::from("<gpx><trk><trkseg>\n");
        for i in 0..300 {
            if i == skip {
                continue;
            }
            let lat = (52.5 + i as f64 * 0.0001) * scale;
            let lon = 13.4 * scale;
            xml.push_str(&format!(
                "<trkpt lat=\"{lat:.8}\" lon=\"{lon:.8}\"><time>2024-05-01T10:{:02}:{:02}Z</time></trkpt>\n",
                i / 60,
                i % 60
            ));
        }
        xml.push_str("</trkseg></trk></gpx>\n");
        xml
    };

    let data = temp_dir.path().join("data");
    for dir in ["one", "two", "three"] {
        fs::create_dir_all(data.join(dir)).unwrap();
    }
    fs::write(data.join("one/original.gpx"), track(1.0, usize::MAX)).unwrap();
    fs::write(data.join("two/export.gpx"), track(1.0 + 4.7e-10, 150)).unwrap();
    fs::write(data.join("three/export.gpx"), track(1.0 + 4.7e-10, 100)).unwrap();
    let dir = |name: &str| data.join(name).to_str().unwrap().to_owned();
    let duplicate_count = || {
        let assert = build_subcommand(&db_path, "activities", &["--duplicates", "--count"]);
        let count = String::from_utf8_lossy(&assert.success().get_output().stdout).into_owned();
        count.trim().parse::<usize>().unwrap()
    };

    // On unless it's turned off: the export is the same activity.
    let default_db = temp_dir.path().join("default.sqlite3");
    build_subcommand(&default_db, "import", &[&dir("one")]).success();
    build_subcommand(&default_db, "import", &[&dir("two")]).success();
    assert_eq!(get_activity_count(&default_db), 1);

    // Turned off, the export is another activity. It stays off for the runs
    // after.
    build_subcommand(
        &db_path,
        "import",
        &["--fuzzy-duplicates=false", &dir("one")],
    )
    .success();
    build_subcommand(&db_path, "import", &[&dir("two")]).success();
    assert_eq!(get_activity_count(&db_path), 2);
    assert_eq!(duplicate_count(), 0);

    // On, and it stays on for the runs after.
    build_subcommand(&db_path, "import", &["--fuzzy-duplicates", &dir("three")]).success();
    assert_eq!(get_activity_count(&db_path), 2);
    assert_eq!(duplicate_count(), 1);

    let assert = build_subcommand(&db_path, "activities", &["--duplicates"]).success();
    let listing = String::from_utf8_lossy(&assert.get_output().stdout).into_owned();
    let line: serde_json::Value = serde_json::from_str(listing.trim()).unwrap();
    assert_eq!(line["kind"], "fuzzy");
    assert!(
        line["file_name"]
            .as_str()
            .unwrap()
            .ends_with("three/export.gpx")
    );
    assert!(
        line["duplicate_of"]
            .as_str()
            .unwrap()
            .ends_with("one/original.gpx")
    );

    build_subcommand(&db_path, "import", &[&dir("one"), "--reset"]).success();
    build_subcommand(&db_path, "import", &[&dir("two")]).success();
    assert_eq!(get_activity_count(&db_path), 1);
    assert_eq!(duplicate_count(), 1);

    // And off again.
    build_subcommand(
        &db_path,
        "import",
        &[&dir("three"), "--fuzzy-duplicates=false"],
    )
    .success();
    assert_eq!(get_activity_count(&db_path), 2);
    assert_eq!(duplicate_count(), 1);
}

const VIEWER_FILES: [&str; 4] = ["index.html", "viewer.css", "viewer.js", "basemap.js"];

fn file_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// The `basemap` and `name` an archive's metadata holds.
fn archive_basemap_and_name(path: &Path) -> (String, String) {
    let reader = pmtiles::PmTilesReader::new_with_path(path).unwrap();
    let metadata: serde_json::Value =
        serde_json::from_str(&reader.get_metadata().unwrap()).unwrap();
    (
        metadata["basemap"].as_str().unwrap().to_owned(),
        metadata["name"].as_str().unwrap().to_owned(),
    )
}

#[test]
fn test_export_layer_and_basemap() {
    let dir = tempdir().unwrap();
    let db = dir.path().join("test.sqlite3");
    build_subcommand(&db, "import", &[TEST_DATA_DIR]).success();
    let out = |name: &str| dir.path().join(name);
    let export = |name: &str, args: &[&str]| {
        let path = out(name);
        let mut all = vec![path.to_str().unwrap(), "--max-zoom=6"];
        all.extend_from_slice(args);
        build_subcommand(&db, "export", &all)
    };

    // Nothing is saved yet: the page's one layer is `all`.
    export("all.pmtiles", &["--layer", "all"]).success();
    assert_eq!(
        archive_basemap_and_name(&out("all.pmtiles")),
        ("dark".to_owned(), "All activities".to_owned())
    );
    let err = stderr(export("x.pmtiles", &["--layer", "rides"]).failure());
    assert!(err.contains("no shared layer has the id 'rides'"), "{err}");

    build_subcommand(
        &db,
        "layers",
        &[
            "add",
            "Nothing",
            "--id",
            "none",
            "--filter",
            "has? total_distance",
            "--color",
            "ink",
        ],
    )
    .success();
    build_subcommand(
        &db,
        "layers",
        &["add", "Empty", "--id", "empty", "--filter", "no_such = 1"],
    )
    .success();
    build_subcommand(&db, "layers", &["add", "Plain", "--id", "plain"]).success();

    // The layer's filter, color, and name. `ink` is made for light maps.
    export("none.pmtiles", &["--layer", "none"]).success();
    let err = stderr(export("x.pmtiles", &["--layer", "empty"]).failure());
    assert!(err.contains("no activity data to export"), "{err}");
    assert_eq!(
        archive_basemap_and_name(&out("none.pmtiles")),
        ("light".to_owned(), "Nothing".to_owned())
    );

    // What's given wins over the layer and over what suits the colors.
    let out_text = stdout(
        export(
            "named.pmtiles",
            &[
                "--layer=none",
                "--name=Mine",
                "--basemap=dark-blank",
                "--viewer",
            ],
        )
        .success(),
    );
    assert!(
        out_text.contains("opens on the dark-blank basemap"),
        "{out_text}"
    );
    assert_eq!(
        archive_basemap_and_name(&out("named.pmtiles")),
        ("dark-blank".to_owned(), "Mine".to_owned())
    );

    // A layer with no color is drawn as the page draws it on that basemap:
    // `rust` on a light one, `orange` on a dark one.
    export(
        "light.pmtiles",
        &["--layer=plain", "--basemap=light", "--name=x"],
    )
    .success();
    export("rust.pmtiles", &["--gradient=rust", "--name=x"]).success();
    export("dark.pmtiles", &["--layer=plain", "--name=x"]).success();
    export("orange.pmtiles", &["--gradient=orange", "--name=x"]).success();
    export("default.pmtiles", &[]).success();
    let tiles = |name: &str| fs::read(out(name)).unwrap();
    assert_eq!(tiles("light.pmtiles"), tiles("rust.pmtiles"));
    assert_eq!(tiles("dark.pmtiles"), tiles("orange.pmtiles"));
    assert_ne!(tiles("dark.pmtiles"), tiles("light.pmtiles"));
    assert_eq!(
        archive_basemap_and_name(&out("default.pmtiles")).1,
        "Heatmap"
    );

    // The layer is the filter. Dates still narrow it.
    let err = stderr(export("x.pmtiles", &["--layer=plain", "--filter=a = 1"]).failure());
    assert!(err.contains("cannot be used with"), "{err}");
    let err = stderr(export("x.pmtiles", &["--layer=plain", "--before=1990-01-01"]).failure());
    assert!(err.contains("no activity data to export"), "{err}");

    // `render` and `tile` take a layer too.
    let image = out("r.png");
    build_subcommand(
        &db,
        "render",
        &[
            "--bounds=-180,-80,180,80",
            "--width=64",
            "--layer=plain",
            "-o",
            image.to_str().unwrap(),
        ],
    )
    .success();
    build_subcommand(
        &db,
        "tile",
        &["0/0/0", "--layer=nope", "-o", image.to_str().unwrap()],
    )
    .failure();
}

#[test]
fn test_export_viewer() {
    let temp_dir = tempdir().unwrap();
    let db_path = temp_dir.path().join("test.sqlite3");
    let plain = temp_dir.path().join("plain");
    let site = temp_dir.path().join("site");
    let again = temp_dir.path().join("again");
    for dir in [&plain, &site, &again] {
        fs::create_dir(dir).unwrap();
    }

    build_subcommand(&db_path, "import", &[TEST_DATA_DIR]).success();

    let export = |dir: &Path, viewer: bool| {
        let output = dir.join("heatmap.pmtiles");
        let mut args = vec![
            output.to_str().unwrap(),
            "--max-zoom=11",
            "--name=<b>Test</b>",
        ];
        if viewer {
            args.push("--viewer");
        }
        let result = build_subcommand(&db_path, "export", &args).success();
        String::from_utf8_lossy(&result.get_output().stdout).into_owned()
    };

    // Without the flag, only the archive is written.
    let stdout = export(&plain, false);
    assert!(!stdout.contains("viewer"), "{stdout}");
    assert_eq!(file_names(&plain), ["heatmap.pmtiles"]);

    let stdout = export(&site, true);
    assert!(stdout.starts_with("Exported "), "{stdout}");
    assert!(stdout.contains("Wrote the viewer to "), "{stdout}");
    assert!(stdout.contains("HTTP range requests"), "{stdout}");
    for name in VIEWER_FILES {
        assert!(stdout.contains(name), "{name} isn't in: {stdout}");
    }
    assert!(!stdout.contains("earlier export"), "{stdout}");

    // The viewer's files and the archive, with nothing left over.
    let mut expected: Vec<String> = VIEWER_FILES.map(String::from).to_vec();
    expected.push("heatmap.pmtiles".into());
    expected.push("vendor".into());
    expected.sort();
    assert_eq!(file_names(&site), expected);

    // The archive is the same with and without the viewer.
    assert_eq!(
        fs::read(site.join("heatmap.pmtiles")).unwrap(),
        fs::read(plain.join("heatmap.pmtiles")).unwrap()
    );

    // The page names the archive, and nothing else from the export.
    let index = fs::read_to_string(site.join("index.html")).unwrap();
    assert!(
        index.contains(r#"<meta name="induction-archive" content="heatmap.pmtiles" />"#),
        "{index}"
    );
    assert!(!index.contains("Test"), "{index}");
    assert!(!index.contains("$ARCHIVE$"), "{index}");

    for name in VIEWER_FILES {
        let contents = fs::read_to_string(site.join(name)).unwrap();
        assert!(
            contents.contains("GNU General Public License, version 3"),
            "{name}"
        );
        assert!(
            contents.contains("https://github.com/c0nsumer/induction"),
            "{name}"
        );
    }

    // The basemap loader is the web UI's file, after the notice.
    let loader = fs::read_to_string(site.join("basemap.js")).unwrap();
    let source = fs::read_to_string("src/web/static/basemap.js").unwrap();
    assert!(loader.ends_with(&source));
    assert!(loader.len() - source.len() < 400);

    // Another run writes the same files, here and elsewhere.
    let before: Vec<Vec<u8>> = file_names(&site)
        .iter()
        .filter(|name| *name != "vendor")
        .map(|name| fs::read(site.join(name)).unwrap())
        .collect();
    export(&site, true);
    export(&again, true);
    for dir in [&site, &again] {
        let after: Vec<Vec<u8>> = file_names(dir)
            .iter()
            .filter(|name| *name != "vendor")
            .map(|name| fs::read(dir.join(name)).unwrap())
            .collect();
        assert_eq!(file_names(dir), expected);
        assert!(before == after, "files differ in {dir:?}");
    }
}

#[test]
fn test_export_viewer_does_not_replace_other_files() {
    let temp_dir = tempdir().unwrap();
    let db_path = temp_dir.path().join("test.sqlite3");
    let site = temp_dir.path().join("site");
    let output = site.join("heatmap.pmtiles");
    let args = [output.to_str().unwrap(), "--max-zoom=6", "--viewer"];
    fs::create_dir(&site).unwrap();

    build_subcommand(&db_path, "import", &[TEST_DATA_DIR]).success();

    for name in VIEWER_FILES {
        fs::write(site.join(name), "my own page").unwrap();

        let result = build_subcommand(&db_path, "export", &args).failure();
        let stderr = String::from_utf8_lossy(&result.get_output().stderr);
        assert!(stderr.contains(name), "{stderr}");
        assert!(stderr.contains("is already there"), "{stderr}");
        // It stops before the archive is started on.
        assert!(!stderr.contains("starting PMTiles export"), "{stderr}");

        // Nothing was written, and the file is as it was.
        assert_eq!(file_names(&site), [name]);
        assert_eq!(fs::read(site.join(name)).unwrap(), b"my own page");

        fs::remove_file(site.join(name)).unwrap();
    }

    // Nor a directory, or a link to a file elsewhere.
    fs::create_dir(site.join("viewer.css")).unwrap();
    build_subcommand(&db_path, "export", &args).failure();
    fs::remove_dir(site.join("viewer.css")).unwrap();

    #[cfg(unix)]
    {
        let elsewhere = temp_dir.path().join("elsewhere.html");
        build_subcommand(&db_path, "export", &args).success();
        fs::rename(site.join("index.html"), &elsewhere).unwrap();
        let ours = fs::read(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, site.join("index.html")).unwrap();

        build_subcommand(&db_path, "export", &args).failure();
        assert_eq!(fs::read(&elsewhere).unwrap(), ours);
        fs::remove_file(site.join("index.html")).unwrap();
    }

    // With those out of the way it's written, and written over after that.
    build_subcommand(&db_path, "export", &args).success();
    build_subcommand(&db_path, "export", &args).success();
    assert_eq!(file_names(&site).len(), 6);

    // A page that showed another archive is replaced, and the output says so.
    let other = site.join("it's <other>.pmtiles");
    let result = build_subcommand(
        &db_path,
        "export",
        &[other.to_str().unwrap(), "--max-zoom=6", "--viewer"],
    )
    .success();
    let stdout = String::from_utf8_lossy(&result.get_output().stdout);
    assert!(
        stdout.contains("showed heatmap.pmtiles. It now shows it's <other>.pmtiles."),
        "{stdout}"
    );
    let index = fs::read_to_string(site.join("index.html")).unwrap();
    assert!(
        index.contains(r#"content="it&#39;s &lt;other&gt;.pmtiles""#),
        "{index}"
    );
}

#[test]
fn test_export_viewer_refusals() {
    let temp_dir = tempdir().unwrap();
    let db_path = temp_dir.path().join("test.sqlite3");
    let site = temp_dir.path().join("site");
    fs::create_dir(&site).unwrap();

    build_subcommand(&db_path, "import", &[TEST_DATA_DIR]).success();

    // An archive can't have the name of one of the viewer's files.
    for name in ["index.html", "INDEX.html", "viewer.js"] {
        let output = site.join(name);
        let result =
            build_subcommand(&db_path, "export", &[output.to_str().unwrap(), "--viewer"]).failure();
        let stderr = String::from_utf8_lossy(&result.get_output().stderr);
        assert!(stderr.contains("needs another name"), "{stderr}");
    }
    assert_eq!(file_names(&site), [] as [&str; 0]);

    // An export with nothing in it writes no viewer.
    let output = site.join("heatmap.pmtiles");
    let result = build_subcommand(
        &db_path,
        "export",
        &[
            output.to_str().unwrap(),
            "--viewer",
            "--filter",
            "no_such_key = 1",
        ],
    )
    .failure();
    let stderr = String::from_utf8_lossy(&result.get_output().stderr);
    assert!(stderr.contains("no activity data to export"), "{stderr}");
    assert_eq!(file_names(&site), [] as [&str; 0]);

    // A directory that isn't there: no archive, so no viewer either.
    let missing = temp_dir.path().join("missing/heatmap.pmtiles");
    build_subcommand(&db_path, "export", &[missing.to_str().unwrap(), "--viewer"]).failure();
    assert!(!temp_dir.path().join("missing").exists());
}

#[test]
fn test_coordinates_west_and_south_of_zero() {
    let temp_dir = tempdir().unwrap();
    let db_path = temp_dir.path().join("test.sqlite3");
    let out = temp_dir.path().join("out.png");
    let out = out.to_str().unwrap();
    build_subcommand(&db_path, "import", &[TEST_DATA_DIR]).success();

    // A value starting with `-` used to be taken for an option.
    build_subcommand(
        &db_path,
        "render",
        &["--bounds", "-83.2,42.2,-83.0,42.4", "-w", "64", "-o", out],
    )
    .success();
    build_subcommand(
        &db_path,
        "mask",
        &["add", "south", "--circle", "-33.8568,151.2153"],
    )
    .success();
}

fn stderr_of(assert: Assert) -> String {
    String::from_utf8_lossy(&assert.get_output().stderr).into_owned()
}

#[test]
fn test_tile_and_render_take_gradient_presets() {
    let temp_dir = tempdir().unwrap();
    let db_path = temp_dir.path().join("test.sqlite3");
    let out = temp_dir.path().join("out.png");
    let out = out.to_str().unwrap();
    build_subcommand(&db_path, "import", &[TEST_DATA_DIR]).success();

    for gradient in ["orange", "0:001122;25:789"] {
        build_subcommand(&db_path, "tile", &["0/0/0", "-g", gradient, "-o", out]).success();
        build_subcommand(
            &db_path,
            "render",
            &["--bounds=0,0,1,1", "-w", "64", "-g", gradient, "-o", out],
        )
        .success();
    }
    let stderr = stderr_of(
        build_subcommand(&db_path, "tile", &["0/0/0", "-g", "nope", "-o", out]).failure(),
    );
    assert!(stderr.contains("no preset has this name"), "{stderr}");
}
#[test]
fn test_join_csv_named_without_a_directory() {
    let temp_dir = tempdir().unwrap();
    let db_path = temp_dir.path().join("test.sqlite3");
    let fixtures = fs::canonicalize(TEST_DATA_DIR).unwrap();

    // Run from the directory the CSV is in, as `--join metadata.csv`. The
    // parent of that path is empty, which used to fail as "No such file".
    Command::new(cargo_bin!())
        .current_dir(&fixtures)
        .arg("--db")
        .arg(&db_path)
        .args(["import", "activities", "--join", "metadata.csv"])
        .assert()
        .success();

    let properties = get_properties(&db_path);
    assert_eq!(properties.len(), 5);
    assert!(
        properties.values().any(|p| p["activity_type"] == "cycling"),
        "{properties:?}"
    );
}

#[test]
fn test_join_csv_mistakes_are_named() {
    let temp_dir = tempdir().unwrap();
    let db_path = temp_dir.path().join("test.sqlite3");
    let join = |csv: &Path| {
        build_subcommand(
            &db_path,
            "import",
            &[TEST_DATA_DIR, "--join", csv.to_str().unwrap()],
        )
    };

    join(Path::new("tests/fixtures/metadata.csv")).success();
    let before = get_properties(&db_path);

    // A CSV which can't say which file a row is for must not take the
    // properties away from every file.
    for content in ["", "file,activity_type\nactivities/sample.gpx,run\n"] {
        let csv = temp_dir.path().join("wrong.csv");
        fs::write(&csv, content).unwrap();
        let stderr = stderr_of(join(&csv).failure());
        assert!(stderr.contains("has no `filename` column"), "{stderr}");
        assert!(stderr.contains("wrong.csv"), "{stderr}");
        assert_eq!(get_properties(&db_path), before);
    }

    let missing = temp_dir.path().join("missing.csv");
    let stderr = stderr_of(join(&missing).failure());
    assert!(stderr.contains("missing.csv"), "{stderr}");
    assert_eq!(get_properties(&db_path), before);
}

#[test]
fn test_import_of_a_file_which_is_not_an_activity() {
    let temp_dir = tempdir().unwrap();
    let db_path = temp_dir.path().join("test.sqlite3");

    let stderr =
        stderr_of(build_subcommand(&db_path, "import", &["tests/fixtures/metadata.csv"]).failure());
    assert!(
        stderr.contains("isn't a .gpx, .tcx, or .fit file"),
        "{stderr}"
    );

    let stderr = stderr_of(build_subcommand(&db_path, "import", &["no/such/dir"]).failure());
    assert!(stderr.contains("can't import no/such/dir"), "{stderr}");

    let stderr = stderr_of(
        build_subcommand(&db_path, "tile", &["0/0/0", "--after", "2024-13-01"]).failure(),
    );
    assert!(stderr.contains("expected a date as YYYY-MM-DD"), "{stderr}");

    let stderr = stderr_of(
        build_subcommand(&db_path, "tile", &["0/0/0", "-o", "no/such/dir/t.png"]).failure(),
    );
    assert!(stderr.contains("can't write no/such/dir/t.png"), "{stderr}");

    // In a directory, other files are passed over.
    build_subcommand(&db_path, "import", &[TEST_DATA_DIR]).success();
    assert_eq!(get_activity_count(&db_path), 5);
}

/// `--db`, `--in-memory`, and `-v` are accepted after the subcommand too.
#[test]
fn global_options_after_subcommand() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("after.sqlite3");

    Command::new(cargo_bin!())
        .args(["import", "tests/fixtures/activities/", "-v", "-D"])
        .arg(&db_path)
        .assert()
        .success();
    assert!(db_path.exists());

    let out = Command::new(cargo_bin!())
        .args(["activities", "--count", "--db"])
        .arg(&db_path)
        .assert()
        .success();
    let count = String::from_utf8_lossy(&out.get_output().stdout)
        .trim()
        .to_owned();
    assert_eq!(count, get_activity_count(&db_path).to_string());
    assert_ne!(count, "0");

    Command::new(cargo_bin!())
        .args(["import", "tests/fixtures/activities/", "--in-memory"])
        .assert()
        .success();

    Command::new(cargo_bin!())
        .args([
            "import",
            "tests/fixtures/activities/",
            "--in-memory",
            "--db",
        ])
        .arg(&db_path)
        .assert()
        .failure();
}

/// What the container image relies on: INDUCTION_DB and INDUCTION_HOST change
/// the defaults, and the options still come first.
#[test]
fn defaults_from_the_environment() {
    let dir = tempdir().unwrap();
    let from_env = dir.path().join("env.sqlite3");
    let from_option = dir.path().join("option.sqlite3");
    let induction = |db: &std::path::Path| {
        let mut cmd = Command::new(cargo_bin!());
        cmd.current_dir(dir.path())
            .env("INDUCTION_DB", db)
            .env("INDUCTION_HOST", "0.0.0.0");
        cmd
    };
    let fixtures = std::fs::canonicalize("tests/fixtures/activities").unwrap();

    // It isn't taken as `--db`, which --in-memory can't be used with
    induction(&from_env)
        .arg("import")
        .arg(&fixtures)
        .arg("--in-memory")
        .assert()
        .success();
    assert!(!from_env.exists());

    induction(&from_env)
        .args(["config", "set", "trim_dist", "100", "--db"])
        .arg(&from_option)
        .assert()
        .success();
    assert!(from_option.exists() && !from_env.exists());

    induction(&from_env)
        .arg("import")
        .arg(&fixtures)
        .assert()
        .success();
    assert_ne!(get_activity_count(&from_env), 0);

    // Set but empty is the same as not set
    induction(std::path::Path::new(""))
        .args(["config", "set", "trim_dist", "100"])
        .assert()
        .success();
    assert!(dir.path().join("induction.sqlite3").exists());

    let help = induction(&from_env)
        .args(["serve", "--help"])
        .assert()
        .success();
    let help = String::from_utf8_lossy(&help.get_output().stdout).into_owned();
    assert!(help.contains("[default: 0.0.0.0]"), "{help}");

    // Neither on nor off: refused, not guessed at
    for name in ["UPLOAD", "RENDER", "INSPECT", "FETCH"] {
        let refused = induction(&from_env)
            .env(format!("INDUCTION_{name}"), "maybe")
            .arg("serve")
            .assert()
            .failure();
        let said = String::from_utf8_lossy(&refused.get_output().stderr).into_owned();
        let option = format!("--{}", name.to_lowercase());
        assert!(
            said.contains(&option) && said.contains("use 1 for on"),
            "{said}"
        );
    }
}

/// The import says what its `skipped` count is made of, and the parts add up
/// to it.
#[test]
fn import_breaks_skipped_down_by_reason() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("skipped.sqlite3");
    let import = || {
        let assert = Command::new(cargo_bin!())
            .env("NO_COLOR", "1")
            .arg("--db")
            .arg(&db_path)
            .args(["import", TEST_DATA_DIR])
            .assert()
            .success();
        let out = assert.get_output();
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    };
    // The reasons given, after checking that their counts add up to the
    // summary's `skipped`.
    let breakdown = |log: &str| -> String {
        let after = |marker: &str| {
            let line = log
                .lines()
                .find(|line| line.contains(marker))
                .unwrap_or_else(|| panic!("no {marker:?} in {log}"));
            line[line.find(marker).unwrap() + marker.len()..].to_owned()
        };
        let leading_number = |text: &str| -> u32 {
            let digits: String = text.chars().take_while(char::is_ascii_digit).collect();
            digits
                .parse()
                .unwrap_or_else(|_| panic!("no count in {text:?}"))
        };
        let skipped = leading_number(&after("skipped="));
        let parts = after("skipped: ");
        let total: u32 = parts.split("; ").map(leading_number).sum();
        assert_eq!(total, skipped, "{log}");
        parts
    };

    let first = breakdown(&import());
    assert!(
        first.contains("files which aren't activity files"),
        "{first}"
    );
    assert!(first.contains("nothing to import"), "{first}");
    assert!(!first.contains("unchanged"), "{first}");

    let second = breakdown(&import());
    assert!(
        second.contains("files unchanged since they were imported"),
        "{second}"
    );
    assert!(
        second.contains("files which aren't activity files"),
        "{second}"
    );
}

/// `render` without `--output` writes induction.png, not the tile.png which
/// `tile` writes.
#[test]
fn render_default_output_is_induction_png() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("render.sqlite3");
    build_subcommand(&db_path, "import", &["tests/fixtures/activities/"]).success();

    Command::new(cargo_bin!())
        .current_dir(dir.path())
        .arg("--db")
        .arg(&db_path)
        .args(["render", "--bounds", "-180,-85,180,85", "--width", "64"])
        .assert()
        .success();
    assert!(dir.path().join("induction.png").exists());
    assert!(!dir.path().join("tile.png").exists());
}

/// A file which can't be read doesn't stop the rest from being imported,
/// but the import says so in its exit status.
#[test]
fn import_with_a_failed_file_exits_nonzero() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("failed.sqlite3");

    let assert = build_subcommand(&db_path, "import", &["tests/fixtures_corrupted/"]).failure();
    let stderr = String::from_utf8_lossy(&assert.get_output().stderr).into_owned();
    assert_eq!(assert.get_output().status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("error: 1 file or track couldn't be read"),
        "{stderr}"
    );
    // The file beside it was imported all the same.
    assert_eq!(get_activity_count(&db_path), 1);

    // It still can't be read the next time, and the import still says so.
    build_subcommand(&db_path, "import", &["tests/fixtures_corrupted/"]).failure();
    assert_eq!(get_activity_count(&db_path), 1);
}

/// `import --progress` reports on stderr as it goes. Here stderr isn't a
/// terminal, so the line is printed plainly, at the end if not before, and
/// everything else the import prints is as it is without the flag.
#[test]
fn import_with_progress() {
    let dir = tempdir().unwrap();
    let import = |name: &str, path: &str, progress: bool| {
        let mut command = Command::new(cargo_bin!());
        command
            .env("NO_COLOR", "1")
            .arg("--db")
            .arg(dir.path().join(name))
            .args(["import", path]);
        if progress {
            command.arg("--progress");
        }
        command.assert()
    };
    // The progress lines, eg: "3/3 files (100%), ...", and the other lines
    // without the time each starts with.
    let lines = |assert: &Assert| -> (Vec<String>, Vec<String>) {
        let stderr = String::from_utf8_lossy(&assert.get_output().stderr).into_owned();
        let (progress, rest): (Vec<&str>, Vec<&str>) = stderr.lines().partition(|line| {
            line.split_once(" files (")
                .is_some_and(|(count, _)| count.split('/').all(|n| n.parse::<u32>().is_ok()))
        });
        let rest = rest
            .iter()
            .map(|line| {
                line.split_once(' ')
                    .map_or(*line, |(_, rest)| rest)
                    .to_owned()
            })
            .collect();
        (progress.iter().map(|line| line.to_string()).collect(), rest)
    };

    let with = import("with.sqlite3", "tests/fixtures/activities/", true).success();
    let without = import("without.sqlite3", "tests/fixtures/activities/", false).success();
    let ((progress, with), (none, without)) = (lines(&with), lines(&without));
    assert!(none.is_empty(), "{none:#?}");
    // The first line names the database, which each run makes
    assert!(with[0].contains("making a new one"), "{with:#?}");
    assert_eq!(with[1..], without[1..]);
    let progress = progress.last().expect("a progress line");
    assert!(
        progress.contains(" files (100%), 5 imported, 0 failed,"),
        "{progress}"
    );
    assert!(
        with.iter().any(|line| line.contains("finished import")),
        "{with:#?}"
    );

    // A file which can't be read is counted, and the import still fails.
    let failed = import("failed.sqlite3", "tests/fixtures_corrupted/", true).failure();
    assert_eq!(failed.get_output().status.code(), Some(1));
    let (progress, failed) = lines(&failed);
    assert!(
        progress
            .last()
            .is_some_and(|line| line.contains(" files (100%), 1 imported, 1 failed,")),
        "{progress:#?}"
    );
    assert!(
        failed
            .last()
            .unwrap()
            .contains("1 file or track couldn't be read"),
        "{failed:#?}"
    );

    let help = Command::new(cargo_bin!())
        .args(["import", "--help"])
        .assert()
        .success();
    let help = String::from_utf8_lossy(&help.get_output().stdout).into_owned();
    assert!(help.contains("--progress"), "{help}");
    assert!(help.contains("Show how far the import is"), "{help}");
}

/// `serve --write-access` refuses to start when it can't do what was asked,
/// before the database is created.
#[test]
fn test_write_access_choices_which_cant_be_kept() {
    let dir = tempdir().unwrap();
    let db = dir.path().join("test.sqlite3");
    let serve = |mode: &str, passphrase: Option<&str>| {
        let mut command = assert_cmd::Command::new(cargo_bin!());
        command
            .env_remove("INDUCTION_PASSPHRASE")
            .timeout(std::time::Duration::from_secs(30))
            .arg("--db")
            .arg(&db)
            .args(["serve", "--port", "0", "--write-access", mode]);
        if let Some(passphrase) = passphrase {
            command.env("INDUCTION_PASSPHRASE", passphrase);
        }
        let output = command.output().unwrap();
        assert!(!output.status.success(), "{mode} {passphrase:?}");
        String::from_utf8_lossy(&output.stderr).into_owned()
    };

    for passphrase in [None, Some("")] {
        let stderr = serve("passphrase", passphrase);
        assert!(
            stderr.contains("--write-access passphrase needs a passphrase"),
            "{stderr}"
        );
    }
    let stderr = serve("open", Some("secret"));
    assert!(
        stderr.contains("but INDUCTION_PASSPHRASE is set too"),
        "{stderr}"
    );
    assert!(!stderr.contains("secret"), "{stderr}");
    let stderr = serve("sometimes", None);
    assert!(stderr.contains("invalid value 'sometimes'"), "{stderr}");
    assert!(!db.exists(), "stopped before anything was created");

    let help = Command::new(cargo_bin!())
        .args(["serve", "--help"])
        .assert()
        .success();
    let help = String::from_utf8_lossy(&help.get_output().stdout).into_owned();
    assert!(help.contains("--write-access <MODE>"), "{help}");
    for value in ["auto:", "passphrase:", "open:", "off:", "[default: auto]"] {
        assert!(help.contains(value), "{value} in {help}");
    }
}

/// `induction` on its own prints the summary, not only an error, and the
/// top help ends with how to get a command's help.
#[test]
fn test_help_with_no_command() {
    let dir = tempdir().unwrap();
    let alone = Command::new(cargo_bin!())
        .current_dir(dir.path())
        .assert()
        .failure()
        .code(2);
    let alone = stderr(alone);
    assert!(alone.contains("Commands:"), "{alone}");
    assert!(alone.contains("induction help <command>"), "{alone}");

    for flag in ["-h", "--help"] {
        let help = stdout(Command::new(cargo_bin!()).arg(flag).assert().success());
        assert!(help.contains("induction <command> -h"), "{flag}: {help}");
    }
    // Only the top help says it; each command's has clap's own hint.
    let import = stdout(
        Command::new(cargo_bin!())
            .args(["import", "-h"])
            .assert()
            .success(),
    );
    assert!(!import.contains("induction <command> -h"), "{import}");
    assert!(import.contains("--trim <METERS>"), "{import}");
    assert!(!dir.path().join("induction.sqlite3").exists());
}

#[test]
fn test_man_writes_a_page_for_every_command() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("man");

    Command::new(cargo_bin!())
        .arg("man")
        .arg(&out)
        .assert()
        .success();

    let top = std::fs::read_to_string(out.join("induction.1")).unwrap();
    assert!(
        top.starts_with(".ie"),
        "not roff: {}",
        &top[..40.min(top.len())]
    );
    assert!(top.contains(r"induction\-import"));

    for cmd in [
        "activities",
        "import",
        "tile",
        "render",
        "export",
        "serve",
        "fetch",
        "mask",
        "mask-add",
        "mask-show",
        "fetch-garmin",
        "fetch-ridewithgps",
        "layers",
        "layers-add",
        "layers-import",
        "config",
        "config-set",
    ] {
        let page = out.join(format!("induction-{cmd}.1"));
        assert!(page.is_file(), "no page for {cmd}");
    }

    // The import page carries the option text which --help shows.
    let import = std::fs::read_to_string(out.join("induction-import.1")).unwrap();
    assert!(import.contains(r"fuzzy\-duplicates"));
    // No database is made for this.
    assert!(!dir.path().join("induction.sqlite3").exists());
}

fn stdout(assert: Assert) -> String {
    String::from_utf8_lossy(&assert.get_output().stdout).into_owned()
}

fn stderr(assert: Assert) -> String {
    String::from_utf8_lossy(&assert.get_output().stderr).into_owned()
}

fn saved_layers(db: &Path) -> serde_json::Value {
    let json = stdout(build_subcommand(db, "layers", &["list", "--json"]).success());
    serde_json::from_str(&json).unwrap()
}

fn layer_ids(db: &Path) -> Vec<String> {
    saved_layers(db)["layers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|layer| layer["id"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn test_layers_commands() {
    let dir = tempdir().unwrap();
    let db = dir.path().join("test.sqlite3");

    // No database, no layers: it isn't made for this.
    let err = stderr(build_subcommand(&db, "layers", &["add", "Rides"]).failure());
    assert!(err.contains("database does not exist"), "{err}");
    assert!(!db.exists());

    build_subcommand(&db, "import", &[TEST_DATA_DIR]).success();
    let out = stdout(build_subcommand(&db, "layers", &[]).success());
    assert!(out.contains("No layers have been shared"), "{out}");
    assert_eq!(
        saved_layers(&db),
        serde_json::json!({"layers": null, "version": 0})
    );

    // The first: on top of "All activities", with an id made up.
    let out = stdout(
        build_subcommand(
            &db,
            "layers",
            &[
                "add",
                "Rides",
                "--filter",
                "activity_type = cycling",
                "--color",
                "blue-red",
            ],
        )
        .success(),
    );
    assert!(out.contains("version 1"), "{out}");
    let saved = saved_layers(&db);
    let ids = layer_ids(&db);
    assert_eq!(ids.len(), 2);
    assert_eq!(ids[1], "all");
    assert!(ids[0].starts_with('l'), "{ids:?}");
    assert_eq!(saved["layers"][0]["filter"], "activity_type = cycling");
    assert_eq!(saved["layers"][0]["shown"], false);
    assert_eq!(saved["layers"][1]["name"], "All activities");
    assert_eq!(saved["layers"][1]["shown"], true);

    build_subcommand(
        &db,
        "layers",
        &[
            "add",
            "Hikes",
            "--id",
            "hikes",
            "--gradient",
            "1:00ff00;20:fff",
            "--position",
            "2",
        ],
    )
    .success();
    assert_eq!(layer_ids(&db)[1..], ["all", "hikes"]);

    build_subcommand(
        &db,
        "layers",
        &[
            "set",
            "hikes",
            "--name",
            "Hiking",
            "--filter",
            "activity_type = hiking",
            "--color",
            "ember",
        ],
    )
    .success();
    let hikes = &saved_layers(&db)["layers"][2];
    assert_eq!(hikes["name"], "Hiking");
    assert_eq!(hikes["filter"], "activity_type = hiking");
    assert_eq!(
        (hikes["color"].as_str(), hikes["gradient"].as_str()),
        (Some("ember"), None)
    );
    build_subcommand(&db, "layers", &["set", "hikes", "--no-filter"]).success();
    assert_eq!(
        saved_layers(&db)["layers"][2]["filter"],
        serde_json::Value::Null
    );

    build_subcommand(&db, "layers", &["move", "hikes", "0"]).success();
    assert_eq!(layer_ids(&db)[0], "hikes");
    let out = stdout(build_subcommand(&db, "layers", &["list"]).success());
    assert!(out.contains("top first (version 5)"), "{out}");
    assert!(out.lines().nth(2).unwrap().contains("Hiking"), "{out}");

    // Refused, and nothing changes.
    let before = saved_layers(&db);
    for (args, expected) in [
        (
            &["add", "Bad", "--filter", "a ="][..],
            "the filter can't be read",
        ),
        (
            &["add", "Bad", "--color", "nope"],
            "no color named \"nope\"",
        ),
        (
            &["add", "Bad", "--gradient", "zz"],
            "gradient can't be read",
        ),
        (&["add", "Bad", "--id", "hikes"], "same id"),
        (&["add", "Bad", "--id", "a b"], "an id is"),
        (
            &["add", "Bad", "--position", "4"],
            "position 4 is past the end",
        ),
        (&["add", " "], "a name is"),
        (
            &["set", "nope", "--name", "x"],
            "no shared layer with the id \"nope\"",
        ),
        (&["set", "all", "--filter", "a = 1"], "can't have a filter"),
        (&["set", "all", "--name", "Everything"], "keeps its name"),
        (&["move", "hikes", "3"], "past the end"),
        (&["remove", "all"], "can't be removed"),
        (&["remove", "nope"], "no shared layer"),
    ] {
        let err = stderr(build_subcommand(&db, "layers", args).failure());
        assert!(err.contains(expected), "{args:?}: {err}");
    }
    let err = stderr(
        build_subcommand(
            &db,
            "layers",
            &["add", "Bad", "--color", "orange", "--gradient", "1:f00"],
        )
        .failure(),
    );
    assert!(err.contains("cannot be used with"), "{err}");
    assert_eq!(saved_layers(&db), before);

    // No more than 32 besides "All activities".
    for i in 0..30 {
        build_subcommand(&db, "layers", &["add", &format!("L{i}")]).success();
    }
    let err = stderr(build_subcommand(&db, "layers", &["add", "One too many"]).failure());
    assert!(err.contains("at most 33"), "{err}");

    build_subcommand(&db, "layers", &["remove", "hikes"]).success();
    assert!(!layer_ids(&db).contains(&"hikes".to_owned()));
}

#[test]
fn test_layers_list_json_and_import_round_trip() {
    let dir = tempdir().unwrap();
    let db = dir.path().join("test.sqlite3");
    build_subcommand(&db, "import", &[TEST_DATA_DIR]).success();
    build_subcommand(
        &db,
        "layers",
        &["add", "Rides", "--id", "rides", "--color", "orange"],
    )
    .success();
    build_subcommand(
        &db,
        "layers",
        &[
            "add",
            "Walks",
            "--id",
            "walks",
            "--filter",
            "activity_type = walking",
        ],
    )
    .success();
    let exported = stdout(build_subcommand(&db, "layers", &["list", "--json"]).success());

    // Into another database, through standard input.
    let other = dir.path().join("other.sqlite3");
    build_subcommand(&other, "import", &[TEST_DATA_DIR]).success();
    assert_cmd::Command::new(cargo_bin!())
        .arg("--db")
        .arg(&other)
        .args(["layers", "import", "-"])
        .write_stdin(exported.clone())
        .assert()
        .success();
    let mut copied = saved_layers(&other);
    let mut original: serde_json::Value = serde_json::from_str(&exported).unwrap();
    assert_eq!(copied["version"], 1, "the file's version is ignored");
    copied["version"] = 0.into();
    original["version"] = 0.into();
    assert_eq!(copied, original);

    // From a file, over what's there: the whole list is replaced.
    let file = dir.path().join("layers.json");
    fs::write(&file, r#"{"layers": [{"id": "all", "name": "All activities", "filter": null, "color": "red", "gradient": null, "shown": true}], "version": 99}"#).unwrap();
    build_subcommand(&other, "layers", &["import", file.to_str().unwrap()]).success();
    assert_eq!(layer_ids(&other), ["all"]);
    assert_eq!(saved_layers(&other)["version"], 2);

    // A wrong list changes nothing.
    fs::write(&file, r#"{"layers": []}"#).unwrap();
    let err =
        stderr(build_subcommand(&other, "layers", &["import", file.to_str().unwrap()]).failure());
    assert!(err.contains("no layer with the id \"all\""), "{err}");
    let err = stderr(build_subcommand(&other, "layers", &["import", "missing.json"]).failure());
    assert!(err.contains("can't read missing.json"), "{err}");
    assert_eq!(saved_layers(&other)["version"], 2);
}

#[test]
fn test_config_commands() {
    let dir = tempdir().unwrap();
    let db = dir.path().join("test.sqlite3");

    // Reading needs a database. Setting makes one, so that the tile
    // settings can be chosen before the first import.
    let err = stderr(build_subcommand(&db, "config", &[]).failure());
    assert!(err.contains("database does not exist"), "{err}");
    let out = stdout(build_subcommand(&db, "config", &["set", "zoom_levels", "16,2,10"]).success());
    assert!(out.starts_with("zoom_levels is [2,10,16]\n"), "{out}");
    build_subcommand(&db, "config", &["set", "tile_extent", "4096"]).success();

    let out = stdout(build_subcommand(&db, "config", &[]).success());
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 6, "{out}");
    assert!(
        lines[0].starts_with("zoom_levels") && lines[0].ends_with("[2,10,16]"),
        "{out}"
    );
    assert!(lines[2].ends_with("0 (default)"), "{out}");
    assert!(lines[4].ends_with("not set (default)"), "{out}");
    assert!(
        lines[5].contains("none (change with `induction mask`)"),
        "{out}"
    );

    // `import --trim` and `config set trim_dist` are the same setting.
    build_subcommand(&db, "import", &[TEST_DATA_DIR, "--trim", "150"]).success();
    let get = |key: &str| stdout(build_subcommand(&db, "config", &["get", key]).success());
    assert_eq!(get("trim_dist"), "150\n");
    assert_eq!(get("zoom_levels"), "[2,10,16]\n");
    assert_eq!(get("fetch_cutoff"), "\n");

    let out = stdout(build_subcommand(&db, "config", &["set", "trim_dist", "500"]).success());
    assert!(out.contains("import --reset"), "{out}");
    assert_eq!(get("trim_dist"), "500\n");
    build_subcommand(&db, "config", &["set", "fuzzy_duplicates", "true"]).success();
    build_subcommand(&db, "config", &["set", "fetch_cutoff", "2024-05-01"]).success();
    assert_eq!(get("fetch_cutoff"), "2024-05-01\n");
    build_subcommand(&db, "config", &["unset", "fetch_cutoff"]).success();
    build_subcommand(&db, "config", &["unset", "trim_dist"]).success();
    assert_eq!(get("trim_dist"), "0\n");
    build_subcommand(&db, "mask", &["add", "home", "--circle", "42.3,-83.0"]).success();
    let out = stdout(build_subcommand(&db, "config", &["list"]).success());
    assert!(out.contains("1 areas: home"), "{out}");

    for (args, expected) in [
        (
            &["set", "zoom_levels", "2,10"][..],
            "can't change while the database holds activities",
        ),
        (
            &["unset", "tile_extent"],
            "can't change while the database holds activities",
        ),
        (&["set", "activity_masks", "[]"], "induction mask"),
        (&["unset", "activity_masks"], "induction mask"),
        (
            &["set", "bogus", "1"],
            "The keys are zoom_levels, tile_extent",
        ),
        (&["get", "bogus"], "no configuration key"),
        (&["set", "trim_dist", "-5"], "0 meters or more"),
        (&["set", "fuzzy_duplicates", "maybe"], "not true or false"),
        (&["set", "fetch_cutoff", "May 1"], "YYYY-MM-DD"),
    ] {
        let err = stderr(build_subcommand(&db, "config", args).failure());
        assert!(err.contains(expected), "{args:?}: {err}");
    }
    assert_eq!(get("zoom_levels"), "[2,10,16]\n");
    assert_eq!(get("tile_extent"), "4096\n");

    // In a database with nothing stored, they can change.
    let empty = dir.path().join("empty.sqlite3");
    build_subcommand(&empty, "config", &["set", "tile_extent", "1024"]).success();
    build_subcommand(&empty, "config", &["unset", "tile_extent"]).success();
}

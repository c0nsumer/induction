//! End-to-end tests of `induction fetch ridewithgps` and
//! `POST /fetch/ridewithgps`, with the induction binary talking to a mock of
//! the Ride with GPS API on 127.0.0.1.

mod support;

use std::path::Path;
use std::process::Output;
use std::time::Duration;

use serde_json::{Value, json};
use support::*;
use tempfile::tempdir;

const API_KEY: &str = "fake-rwgps-key-1234";
const AUTH_TOKEN: &str = "fake-rwgps-token-5678";
/// `API_KEY:AUTH_TOKEN`, as Basic authentication sends it.
const BASIC: &str = "Basic ZmFrZS1yd2dwcy1rZXktMTIzNDpmYWtlLXJ3Z3BzLXRva2VuLTU2Nzg=";

const SYNC_PATH: &str = "/api/v1/sync.json";
const FIT: &[u8] = include_bytes!("fixtures/activities/sample.fit");
const OTHER_FIT: &[u8] = include_bytes!("fixtures/activities/virtual/virtual-ride.fit");

fn item(id: u64, action: &str) -> Value {
    json!({
        "item_type": "trip", "item_id": id, "item_user_id": 5, "action": action,
        "item_url": format!("https://ridewithgps.com/api/v1/trips/{id}.json"),
        "datetime": "2026-03-01T00:00:00+00:00", "collection": null,
    })
}

fn trip(id: u64) -> Value {
    json!({ "trip": {
        "id": id, "user_id": 5, "name": format!("Trip {id}"),
        "departed_at": "2026-03-01T08:00:00-08:00", "time_zone": "America/Los_Angeles",
        "locality": "Portland", "activity_type": "cycling:gravel", "stationary": false,
        "distance": 40237, "first_lat": 45.5, "first_lng": -122.6, "device": "Garmin Edge 840",
        "visibility": "private", "gear": null, "track_points": [{ "x": -122.6, "y": 45.5 }],
    }})
}

type Answer = Box<dyn Fn(u64) -> Reply + Send + Sync>;

/// `trip` answers for a trip's record, and `file` for its FIT file.
fn mock(items: Vec<Value>, trip: Answer, file: Answer) -> Mock {
    Mock::start(move |req| {
        if req.header("authorization") != Some(BASIC) {
            return Reply::status(
                401,
                r#"{"errors":["Authentication is required and has failed"]}"#,
            );
        }
        if req.path() == SYNC_PATH {
            return Reply::json(json!({
                "items": items,
                "meta": { "rwgps_datetime": "2026-03-02T00:00:00+00:00", "next_sync_url": "x" },
            }));
        }
        let Some((id, ext)) = req
            .path()
            .strip_prefix("/api/v1/trips/")
            .and_then(|it| it.split_once('.'))
        else {
            return Reply::status(404, "not mocked");
        };
        let id = id.parse().unwrap();
        match ext {
            "json" => trip(id),
            "fit" => file(id),
            _ => Reply::status(404, "not mocked"),
        }
    })
}

/// Trip 2 has another track than the rest.
fn fit(id: u64) -> Reply {
    Reply::bytes(if id == 2 { OTHER_FIT } else { FIT }.to_vec())
}

fn fetch_as(db: &Path, mock: &Mock, token: &str, args: &[&str]) -> Output {
    let url = mock.url();
    let mut cmd = induction(
        db,
        &[
            ("RIDEWITHGPS_API_KEY", API_KEY),
            ("RIDEWITHGPS_AUTH_TOKEN", token),
            ("INDUCTION_RIDEWITHGPS_URL", &url),
        ],
    );
    cmd.args(["-v", "fetch", "ridewithgps"]).args(args);
    let (out, finished) = run(cmd, Duration::from_secs(60));
    assert!(finished);
    for secret in [API_KEY, AUTH_TOKEN, &BASIC[6..]] {
        assert!(!text(&out).contains(secret), "{}", text(&out));
    }
    out
}

fn fetch(db: &Path, mock: &Mock, args: &[&str]) -> Output {
    fetch_as(db, mock, AUTH_TOKEN, args)
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// The paths of the requests from `from` on, less the query.
fn paths(mock: &Mock, from: usize) -> Vec<String> {
    mock.requests()[from..]
        .iter()
        .map(|r| r.path().to_string())
        .collect()
}

#[test]
fn new_trips_are_stored_once() {
    let dir = tempdir().unwrap();
    let db = dir.path().join("db.sqlite3");
    let mut route = item(9, "created");
    route["item_type"] = json!("route");
    let mock = mock(
        vec![
            item(1, "created"),
            item(1, "updated"),
            route,
            item(2, "updated"),
            item(3, "created"),
            item(3, "deleted"),
            // Somebody else's, pinned
            item(4, "added"),
            // The same recording as trip 1
            item(5, "created"),
            // Nothing recorded
            item(6, "created"),
        ],
        Box::new(|id| {
            let mut trip = trip(id);
            if id == 6 {
                trip["trip"]["first_lat"] = Value::Null;
                trip["trip"]["stationary"] = json!(true);
            }
            Reply::json(trip)
        }),
        Box::new(fit),
    );

    let out = fetch(&db, &mock, &["--lookback", "7"]);
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(stdout(&out), "Fetched 2 new activities from Ride with GPS");
    assert_eq!(stored_files(&db), ["ridewithgps:1", "ridewithgps:2"]);
    assert_eq!(
        duplicate_files(&db),
        [("ridewithgps:5".to_string(), "ridewithgps:1".to_string())]
    );
    assert_eq!(
        paths(&mock, 0),
        [
            SYNC_PATH,
            "/api/v1/trips/1.json",
            "/api/v1/trips/1.fit",
            "/api/v1/trips/2.json",
            "/api/v1/trips/2.fit",
            "/api/v1/trips/5.json",
            "/api/v1/trips/5.fit",
            "/api/v1/trips/6.json",
        ]
    );

    let week_ago = time::OffsetDateTime::now_utc().date() - time::Duration::days(7);
    let sync = &mock.requests()[0];
    assert_eq!(sync.query("assets").as_deref(), Some("trips"));
    assert_eq!(
        sync.query("since"),
        Some(format!("{week_ago}T00%3A00%3A00Z")),
        "{}",
        sync.target
    );

    let conn = rusqlite::Connection::open(&db).unwrap();
    let (title, start, props): (String, String, String) = conn
        .query_row(
            "SELECT title, start_time, json(properties) FROM activities \
             WHERE file = 'ridewithgps:1'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(title, "Trip 1");
    assert!(start.starts_with("2026-03-01 16:00:00"), "{start}");
    let props: Value = serde_json::from_str(&props).unwrap();
    assert_eq!(props["activity_type"], "gravel_cycling");
    assert_eq!(props["source_activity_type"], "cycling:gravel");
    assert_eq!(props["device"], "Garmin Edge 840");
    assert!(props.get("locality").is_none());
    assert!(props.get("first_lat").is_none());

    // Again: the duplicate and the one with no track aren't asked for either.
    let before = mock.requests().len();
    let out = fetch(&db, &mock, &[]);
    assert_eq!(stdout(&out), "Fetched 0 new activities from Ride with GPS");
    assert_eq!(paths(&mock, before), [SYNC_PATH]);
}

#[test]
fn a_failed_trip_is_tried_again() {
    let dir = tempdir().unwrap();
    let db = dir.path().join("db.sqlite3");
    let items = || vec![item(1, "created"), item(2, "created"), item(3, "created")];

    for (name, broken) in [
        ("500", Reply::status(500, "oops")),
        ("not a FIT file", Reply::bytes(b"<html></html>".to_vec())),
    ] {
        let mock = mock(
            items(),
            Box::new(|id| match id {
                // Deleted since the list was made, which isn't a failure
                3 => Reply::status(404, r#"{"errors":["Trip not found"]}"#),
                id => Reply::json(trip(id)),
            }),
            Box::new(move |id| if id == 1 { broken.clone() } else { fit(id) }),
        );
        let out = fetch(&db, &mock, &[]);
        assert_eq!(out.status.code(), Some(1), "{name}: {}", text(&out));
        assert!(
            text(&out).contains("1 activities from Ride with GPS could not be fetched"),
            "{name}: {}",
            text(&out)
        );
        assert_eq!(stored_files(&db), ["ridewithgps:2"], "{name}");
    }

    let good = mock(items(), Box::new(|id| Reply::json(trip(id))), Box::new(fit));
    let out = fetch(&db, &good, &[]);
    assert_eq!(stdout(&out), "Fetched 1 new activities from Ride with GPS");
}

#[test]
fn too_many_requests_stops_the_fetch() {
    let dir = tempdir().unwrap();
    let db = dir.path().join("db.sqlite3");
    let mock = mock(
        vec![item(1, "created"), item(2, "created"), item(3, "created")],
        Box::new(|id| match id {
            1 => Reply::json(trip(id)),
            _ => Reply::status(429, "slow down"),
        }),
        Box::new(fit),
    );
    let out = fetch(&db, &mock, &[]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out).contains("2 trips are left"), "{}", text(&out));
    assert_eq!(stored_files(&db), ["ridewithgps:1"]);
    assert_eq!(mock.requests().len(), 4, "nothing is asked for after a 429");
}

#[test]
fn the_cutoff_goes_by_when_a_trip_was_ridden() {
    let dir = tempdir().unwrap();
    let db = dir.path().join("db.sqlite3");
    let mock = mock(
        vec![item(1, "updated"), item(2, "created")],
        Box::new(|id| {
            let mut trip = trip(id);
            if id == 1 {
                trip["trip"]["departed_at"] = json!("2019-05-01T08:00:00Z");
            }
            Reply::json(trip)
        }),
        Box::new(fit),
    );
    init_db(&db);
    let mut cmd = induction(&db, &[]);
    cmd.args(["config", "set", "fetch_cutoff", "2026-01-01"]);
    assert!(run(cmd, Duration::from_secs(60)).0.status.success());

    let out = fetch(&db, &mock, &[]);
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(stored_files(&db), ["ridewithgps:2"]);
    assert_eq!(mock.count("/api/v1/trips/1.fit"), 0);
}

#[test]
fn bad_credentials_and_answers_are_errors() {
    let dir = tempdir().unwrap();
    let db = dir.path().join("db.sqlite3");
    let good = mock(vec![], Box::new(|id| Reply::json(trip(id))), Box::new(fit));

    let out = fetch_as(&db, &good, "wrong", &[]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out).contains("refused the credentials"),
        "{}",
        text(&out)
    );

    // One of the two isn't enough, and nothing is asked without them.
    for only in ["RIDEWITHGPS_API_KEY", "RIDEWITHGPS_AUTH_TOKEN"] {
        let mut cmd = induction(&db, &[(only, "x")]);
        cmd.args(["fetch", "ridewithgps"]);
        let (out, _) = run(cmd, Duration::from_secs(60));
        assert!(text(&out).contains("are not both set"), "{}", text(&out));
    }

    for body in ["[]", "{", "<html></html>", r#"{"items": 1}"#] {
        let odd = Mock::start(move |_| Reply::status(200, body));
        let out = fetch(&db, &odd, &[]);
        assert_eq!(out.status.code(), Some(1), "{body}");
        assert!(!text(&out).contains("panicked"), "{body}: {}", text(&out));
    }
}

#[test]
fn the_server_fetches_too() {
    let dir = tempdir().unwrap();
    let db = dir.path().join("db.sqlite3");
    let mock = mock(
        vec![item(1, "created")],
        Box::new(|id| Reply::json(trip(id))),
        Box::new(fit),
    );
    let url = mock.url();
    let server = Server::start(
        &db,
        &["serve", "--fetch"],
        &[
            ("RIDEWITHGPS_API_KEY", API_KEY),
            ("RIDEWITHGPS_AUTH_TOKEN", AUTH_TOKEN),
            ("INDUCTION_RIDEWITHGPS_URL", &url),
            ("INDUCTION_PASSPHRASE", "fake-passphrase"),
        ],
    )
    .unwrap();
    assert_eq!(server.post("/fetch/ridewithgps", &[], "").status, 401);
    assert_eq!(mock.requests().len(), 0);
    let res = server.post(
        "/fetch/ridewithgps",
        &[("Authorization", "Bearer fake-passphrase")],
        "",
    );
    assert_eq!(
        (res.status, res.text().as_str()),
        (200, "ingested 1 activities")
    );
    assert!(!server.log().contains(AUTH_TOKEN));
}

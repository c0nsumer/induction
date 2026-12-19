//! Poll-based activity ingestion from the Ride with GPS API.
//!
//! API docs: <https://ridewithgps.com/api/v1/doc>

use std::collections::{HashMap, HashSet};
use std::io::Cursor;

use anyhow::{Result, anyhow};
use reqwest::{RequestBuilder, StatusCode};
use serde::Deserialize;
use serde_json::{Map, Value};
use time::format_description::well_known::Rfc3339;
use time::{Date, OffsetDateTime};

use crate::activity::{self, Compression, MediaType, RawActivity, Upserted};
use crate::activity_type;
use crate::date::YYYY_MM_DD;
use crate::db::{self, Database};
use crate::external::{
    FetchSummary, HttpError, base_url, check_status, http_client, read_body, unwrap_response,
};

const BASE_URL: &str = "https://ridewithgps.com";

/// Overrides [`BASE_URL`], for tests.
const BASE_URL_ENV: &str = "INDUCTION_RIDEWITHGPS_URL";

/// What's kept of a trip's record, beside its name, type, and gear. The rest
/// is worked out from the track, or says where the trip was (eg: its start,
/// or the town), which masks don't cover.
const KEPT_PROPERTIES: &[&str] = &[
    "device",
    "visibility",
    "calories",
    "avg_hr",
    "max_hr",
    "avg_watts",
    "max_watts",
    "avg_cad",
    "max_cad",
];

#[derive(Clone)]
pub struct RideWithGpsAuth {
    api_key: String,
    auth_token: String,
    base_url: String,
}

impl RideWithGpsAuth {
    /// `None` unless both the API key and the authentication token are set.
    pub fn from_env() -> Option<Self> {
        let var = |key| std::env::var(key).ok().filter(|it: &String| !it.is_empty());

        Some(Self {
            api_key: var("RIDEWITHGPS_API_KEY")?,
            auth_token: var("RIDEWITHGPS_AUTH_TOKEN")?,
            base_url: base_url(BASE_URL_ENV, BASE_URL),
        })
    }
}

#[derive(Debug, Deserialize)]
struct SyncResponse {
    items: Vec<Value>,
}

/// Something the user did: made, changed, or deleted a trip, or added one to
/// a collection, which can be somebody else's.
#[derive(Debug, Deserialize)]
struct SyncItem {
    item_type: String,
    item_id: u64,
    action: String,
}

#[derive(Debug, Deserialize)]
struct TripResponse {
    trip: Trip,
}

#[derive(Debug, Deserialize)]
struct Trip {
    name: Option<String>,
    departed_at: Option<String>,
    activity_type: Option<String>,
    stationary: Option<bool>,
    first_lat: Option<f64>,
    gear: Option<Gear>,

    /// The points are in here too. They're read from the file instead: it's
    /// the recording as it was made, so it matches the same ride had from
    /// elsewhere.
    #[serde(default, rename = "track_points")]
    _track_points: serde::de::IgnoredAny,

    #[serde(flatten)]
    properties: Map<String, Value>,
}

#[derive(Debug, Deserialize)]
struct Gear {
    id: u64,
    make: Option<String>,
    model: Option<String>,
    description: Option<String>,
}

impl Gear {
    fn name(&self) -> Option<String> {
        let filled = |it: &Option<String>| {
            it.as_deref()
                .map(str::trim)
                .filter(|it| !it.is_empty())
                .map(str::to_string)
        };
        let made: Vec<String> = [filled(&self.make), filled(&self.model)]
            .into_iter()
            .flatten()
            .collect();

        if made.is_empty() {
            filled(&self.description)
        } else {
            Some(made.join(" "))
        }
    }
}

/// The activity type of `<category>:<subcategory>`, and whether it was
/// virtual or indoors. `None` if it says nothing.
fn trip_type(raw: &str) -> Option<(String, bool)> {
    let (category, sub) = raw.split_once(':').unwrap_or((raw, "generic"));

    let name = match (category, sub) {
        ("unknown", _) => return None,
        // Induction's own names for these are a walk and a ride, or aren't
        // made of the pair
        ("walking", "hiking") => "hiking",
        ("cycling", "gravel") => "gravel_cycling",
        ("training", "generic") => "workout",
        ("snow" | "training", sub) if sub != "generic" => sub,
        _ => {
            let ty = activity_type::from_fit(category, Some(sub))?;
            return Some((ty.name, ty.is_virtual));
        }
    };
    Some((name.to_string(), false))
}

impl Trip {
    fn start_time(&self) -> Option<OffsetDateTime> {
        OffsetDateTime::parse(self.departed_at.as_deref()?, &Rfc3339).ok()
    }

    fn properties(&self) -> HashMap<String, Value> {
        let mut map: HashMap<String, Value> = KEPT_PROPERTIES
            .iter()
            .filter_map(|key| {
                let value = self.properties.get(*key)?;
                (value.is_string() || value.is_number()).then(|| (key.to_string(), value.clone()))
            })
            .collect();

        let mut is_virtual = self.stationary == Some(true);
        if let Some(raw) = self.activity_type.as_deref()
            && let Some((name, indoors)) = trip_type(raw)
        {
            is_virtual |= indoors;
            map.insert(activity_type::ACTIVITY_TYPE.into(), name.into());
            map.insert(activity_type::SOURCE_ACTIVITY_TYPE.into(), raw.into());
        }
        if is_virtual {
            map.insert(activity_type::VIRTUAL.into(), true.into());
        }

        if let Some(gear) = &self.gear {
            map.insert("gear_id".into(), gear.id.to_string().into());
            if let Some(name) = gear.name() {
                map.insert("activity_gear".into(), name.into());
            }
        }

        map
    }
}

pub struct RideWithGpsClient {
    http: reqwest::Client,
    auth: RideWithGpsAuth,
}

impl RideWithGpsClient {
    pub fn new(auth: &RideWithGpsAuth) -> Self {
        Self {
            http: http_client(),
            auth: auth.clone(),
        }
    }

    fn get(&self, path: &str) -> RequestBuilder {
        self.http
            .get(format!("{}/api/v1/{path}", self.auth.base_url))
            .basic_auth(&self.auth.api_key, Some(&self.auth.auth_token))
    }

    /// The user's own trips which were added or changed since `oldest`, and
    /// still exist, with how many entries of the list couldn't be read.
    ///
    /// The list of trips has no dates to ask for, and no order it promises.
    /// This one answers with everything since a date, at once.
    async fn list(&self, oldest: Date) -> Result<(Vec<u64>, usize)> {
        let since = format!("{}T00:00:00Z", oldest.format(YYYY_MM_DD)?);
        let res = self
            .get("sync.json")
            .query(&[("since", since.as_str()), ("assets", "trips")])
            .send()
            .await?;

        let SyncResponse { items } =
            unwrap_response(res)
                .await
                .map_err(|e| match e.downcast_ref::<HttpError>() {
                    Some(HttpError { status, .. }) if *status == StatusCode::UNAUTHORIZED => {
                        anyhow!(
                            "Ride with GPS refused the credentials (check RIDEWITHGPS_API_KEY and \
                     RIDEWITHGPS_AUTH_TOKEN): {e}"
                        )
                    }
                    _ => e,
                })?;

        Ok(own_trips(items))
    }

    async fn trip(&self, id: u64) -> Result<Trip> {
        let res = self.get(&format!("trips/{id}.json")).send().await?;
        let TripResponse { trip } = unwrap_response(res).await?;
        Ok(trip)
    }

    /// The trip as a FIT file: the one which was uploaded, if it was a FIT
    /// file and the trip wasn't edited since.
    async fn download(&self, id: u64) -> Result<Vec<u8>> {
        let res = self.get(&format!("trips/{id}.fit")).send().await?;
        let res = check_status(res).await?;
        read_body(res, activity::MAX_ACTIVITY_BYTES as usize).await
    }

    /// Poll Ride with GPS and ingest any new trips.
    ///
    /// A trip which can't be had doesn't stop the others. It's counted in
    /// the summary instead. Being told to slow down does stop them: they're
    /// counted as failed, and left for the next fetch.
    pub async fn fetch(
        &self,
        db: &Database,
        db_config: &db::Config,
        lookback_days: u32,
    ) -> Result<FetchSummary> {
        let (trips, unreadable) = self
            .list(db_config.fetch_window_start(lookback_days))
            .await?;
        let known = {
            let conn = db.connection()?;
            activity::known_files(&conn)?
        };
        let listed = trips.len();
        let trips: Vec<u64> = trips
            .into_iter()
            .filter(|id| !known.contains(&key(*id)))
            .collect();
        super::log_listed(
            "Ride with GPS",
            "trips",
            listed,
            &[(listed - trips.len(), "already seen")],
            trips.len(),
        );

        let mut summary = FetchSummary {
            added: 0,
            failed: unreadable,
        };
        for (done, &id) in trips.iter().enumerate() {
            match self.ingest(db, db_config, id).await {
                Ok(true) => {
                    tracing::debug!("imported Ride with GPS trip {id}");
                    summary.added += 1;
                }
                Ok(false) => {
                    // skipped (a duplicate, or nothing to import)
                }
                Err(e) => match e.downcast_ref::<HttpError>().map(|e| e.status) {
                    Some(StatusCode::TOO_MANY_REQUESTS) => {
                        let left = trips.len() - done;
                        tracing::error!(
                            "Ride with GPS asked for fewer requests. {left} trips are left for \
                             the next fetch"
                        );
                        summary.failed += left;
                        break;
                    }
                    Some(StatusCode::NOT_FOUND) => {
                        // Deleted while this ran
                        tracing::warn!("Ride with GPS has no trip {id}");
                    }
                    _ => {
                        tracing::error!("failed to ingest Ride with GPS trip {id}: {e}");
                        summary.failed += 1;
                    }
                },
            }
        }

        Ok(summary)
    }

    async fn ingest(&self, db: &Database, db_config: &db::Config, id: u64) -> Result<bool> {
        let trip = self.trip(id).await?;

        // The list goes by when a trip was added or changed. The cutoff is
        // about when it was ridden.
        if let (Some(cutoff), Some(start)) = (db_config.fetch_cutoff, trip.start_time())
            && start.date() < cutoff
        {
            tracing::debug!("skipping Ride with GPS trip {id}, before fetch_cutoff");
            return Ok(false);
        }

        let file = match trip.first_lat {
            Some(_) => Some(self.download(id).await?),
            None => None,
        };
        store(db, db_config, id, trip, file)
    }
}

/// What a trip is stored under.
fn key(id: u64) -> String {
    format!("ridewithgps:{id}")
}

/// The trips in the sync list which the user made or changed, and didn't then
/// delete, each once, and how many entries couldn't be read.
fn own_trips(items: Vec<Value>) -> (Vec<u64>, usize) {
    let mut trips = Vec::new();
    let mut seen = HashSet::new();
    let mut deleted = HashSet::new();
    let mut unreadable = 0;

    for item in items {
        match serde_json::from_value::<SyncItem>(item) {
            Ok(item) if item.item_type != "trip" => {}
            Ok(item) => match item.action.as_str() {
                "created" | "updated" => {
                    if seen.insert(item.item_id) {
                        trips.push(item.item_id);
                    }
                }
                "deleted" => {
                    deleted.insert(item.item_id);
                }
                // Into or out of a collection
                _ => {}
            },
            Err(e) => {
                tracing::error!("unreadable entry in Ride with GPS's sync list: {e}");
                unreadable += 1;
            }
        }
    }

    trips.retain(|id| !deleted.contains(id));
    (trips, unreadable)
}

/// Store a trip, given its record and its FIT file, if it has positions.
fn store(
    db: &Database,
    db_config: &db::Config,
    id: u64,
    trip: Trip,
    file: Option<Vec<u8>>,
) -> Result<bool> {
    let parsed = match file {
        Some(bytes) => activity::read(Cursor::new(bytes), MediaType::Fit, Compression::None)?,
        None => None,
    };
    let Some(parsed) = parsed else {
        // No track. That's not a failure.
        tracing::debug!("skipping Ride with GPS trip {id}, no positions");
        activity::record_without_track(&*db.connection()?, &key(id))?;
        return Ok(false);
    };

    let mut properties = parsed.properties;
    properties.extend(trip.properties());

    let raw = RawActivity {
        start_time: trip.start_time().or(parsed.start_time),
        title: trip.name.or(parsed.title),
        tracks: parsed.tracks,
        properties,
        point_times: parsed.point_times,
    };

    let mut conn = db.connection()?;
    let upserted = activity::upsert_unique(&mut conn, &key(id), raw, db_config)?;
    if let Upserted::Duplicate { of, .. } = upserted {
        tracing::debug!("skipping Ride with GPS trip {id}, duplicate of {of}");
        return Ok(false);
    }

    Ok(true)
}

/// Entry points for the fuzz targets in `fuzz/`. Only built by `cargo fuzz`.
#[cfg(fuzzing)]
pub mod fuzzing {
    use super::*;

    /// What a fetch does with the sync list, one trip's record, and its
    /// file, without the network.
    pub fn ingest(
        db: &Database,
        db_config: &db::Config,
        sync_json: &[u8],
        trip_json: &[u8],
        file: &[u8],
    ) -> Result<()> {
        if let Ok(SyncResponse { items }) = serde_json::from_slice(sync_json) {
            let _ = own_trips(items);
        }
        let TripResponse { trip } = serde_json::from_slice(trip_json)?;
        store(db, db_config, 1, trip, Some(file.to_vec()))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn test_own_trips() {
        let item = |kind: &str, id: u64, action: &str| {
            json!({ "item_type": kind, "item_id": id, "item_user_id": 5, "action": action,
                    "item_url": "https://example.com", "datetime": "2026-03-01T00:00:00Z" })
        };
        let (trips, unreadable) = own_trips(vec![
            item("trip", 1, "created"),
            item("trip", 1, "updated"),
            item("route", 2, "created"),
            item("trip", 3, "created"),
            item("trip", 3, "deleted"),
            // Somebody else's, pinned
            item("trip", 4, "added"),
            item("trip", 5, "updated"),
            json!({ "item_type": "trip" }),
        ]);
        assert_eq!(trips, [1, 5]);
        assert_eq!(unreadable, 1);
    }

    #[test]
    fn test_trip_types() {
        for (raw, name, is_virtual) in [
            ("cycling:generic", "cycling", false),
            ("cycling:road", "road_cycling", false),
            ("cycling:gravel", "gravel_cycling", false),
            ("cycling:mountain", "mountain_biking", false),
            ("cycling:cyclocross", "cyclocross", false),
            ("cycling:recumbent", "recumbent_cycling", false),
            ("cycling:hand_cycling", "handcycling", false),
            ("cycling:commute", "cycling", false),
            ("cycling:virtual", "cycling", true),
            ("cycling:indoor", "cycling", true),
            ("e_biking:generic", "e_biking", false),
            ("e_biking:road", "e_biking", false),
            ("e_biking:mountain", "e_mountain_biking", false),
            ("running:trail", "trail_running", false),
            ("running:road", "running", false),
            ("walking:generic", "walking", false),
            ("walking:hiking", "hiking", false),
            ("swimming:open_water", "open_water_swimming", false),
            ("snow:snowshoeing", "snowshoeing", false),
            ("snow:cross_country_skiing", "cross_country_skiing", false),
            ("snow:generic", "snow", false),
            ("training:yoga", "yoga", false),
            ("training:generic", "workout", false),
            ("motorcycling:generic", "motorcycling", false),
            ("other:generic", "other", false),
            // Not one of theirs
            ("cycling", "cycling", false),
        ] {
            assert_eq!(trip_type(raw), Some((name.into(), is_virtual)), "{raw}");
        }
        assert_eq!(trip_type("unknown:generic"), None);
        assert_eq!(trip_type(""), None);
    }

    #[test]
    fn test_trip_properties() {
        let trip: Trip = serde_json::from_value(json!({
            "id": 7, "user_id": 5, "name": "Loop", "departed_at": "2026-03-01T08:00:00-08:00",
            "activity_type": "cycling:gravel", "stationary": false, "device": "Garmin Edge 840",
            "visibility": "private", "distance": 40237, "avg_speed": 24.5, "avg_hr": 140,
            "max_watts": null, "locality": "Portland", "first_lat": 45.5, "first_lng": -122.6,
            "description": "x", "html_url": "https://example.com",
            "gear": { "id": 3, "make": "Salsa", "model": "Warbird", "description": "" },
            "track_points": [{ "x": -122.6, "y": 45.5 }],
        }))
        .unwrap();

        assert_eq!(
            trip.start_time().unwrap(),
            time::macros::datetime!(2026-03-01 16:00 UTC)
        );
        let expected: HashMap<String, Value> = [
            ("activity_type", json!("gravel_cycling")),
            ("source_activity_type", json!("cycling:gravel")),
            ("device", json!("Garmin Edge 840")),
            ("visibility", json!("private")),
            ("avg_hr", json!(140)),
            ("gear_id", json!("3")),
            ("activity_gear", json!("Salsa Warbird")),
        ]
        .map(|(k, v)| (k.to_string(), v))
        .into();
        assert_eq!(trip.properties(), expected);
    }
}

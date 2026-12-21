use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Cursor;
use std::net::SocketAddr;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, anyhow};
use axum::Router;
use axum::body::{Body, HttpBody};
use axum::extract::Request;
use axum::extract::{DefaultBodyLimit, FromRequest, Multipart, Path, Query, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::serve::ListenerExt;
use rust_embed::Embed;
use serde::{Deserialize, Deserializer};
use time::OffsetDateTime;
use tokio::runtime::Runtime;
use tower_http::cors::{Any, CorsLayer};
use tower_http::trace::{DefaultOnFailure, TraceLayer};
use tracing::Level;

use crate::access::{Refused, WriteAccess};
use crate::db::{ActivityFilter, Config as DbConfig, Database, parse_fetch_lookback};
use crate::external::FetchSummary;
use crate::external::garmin::{GarminAuth, GarminClient};
use crate::external::intervals_icu::{IntervalsIcuAuth, IntervalsIcuClient};
use crate::external::ridewithgps::{RideWithGpsAuth, RideWithGpsClient};
use crate::filter::PropertyFilter;
use crate::raster::LinearGradient;
use crate::tile::{LonLat, Tile, WebMercatorViewport, mercator_pixel_scale};
use crate::{activity, inspect, layers, raster};

#[derive(Clone)]
pub struct Config {
    pub cors: bool,
    /// Who may upload, fetch, and save layers. See [`crate::access`].
    pub write_access: WriteAccess,
    pub routes: RouteConfig,
}

#[derive(Clone)]
pub struct RouteConfig {
    pub tiles: bool,
    pub upload: bool,
    pub render: bool,
    pub fetch: bool,
    pub inspect: bool,
}

#[derive(Embed)]
#[folder = "src/web/"]
struct StaticAsset;

/// A file of the web UI, by its path under `src/web/`.
pub(crate) fn static_asset(path: &str) -> Option<std::borrow::Cow<'static, [u8]>> {
    StaticAsset::get(path).map(|file| file.data)
}

#[derive(Clone)]
pub struct AppState {
    pub db: Arc<Database>,
    pub db_config: Arc<LiveConfig>,
    pub intervals_icu: Option<IntervalsIcuAuth>,
    pub garmin: Option<GarminAuth>,
    pub ridewithgps: Option<RideWithGpsAuth>,
    pub config: Config,
    /// Held by the one fetch which is running. See [`fetch_source`].
    pub fetch_lock: Arc<tokio::sync::Mutex<()>>,
    /// Answers which take a read of every activity to work out.
    pub kept: Arc<KeptAnswers>,
    /// Limits how many requests which read every activity run at once. See
    /// [`limited_response`].
    pub scans: Arc<tokio::sync::Semaphore>,
    /// Limits how many images `/render` draws at once.
    pub renders: Arc<tokio::sync::Semaphore>,
}

/// The settings and masks in the database, as they are now.
///
/// A mask which is added while the server runs has to hide its place at once,
/// so they're read again whenever the database has changed.
pub struct LiveConfig {
    db: Arc<Database>,
    /// With `Database::data_version` from before they were read.
    kept: std::sync::Mutex<Option<(i64, Arc<DbConfig>)>>,
}

impl LiveConfig {
    fn new(db: Arc<Database>) -> Self {
        Self {
            db,
            kept: std::sync::Mutex::default(),
        }
    }

    /// Fails if they can't be read: the ones from before might be missing a
    /// mask.
    ///
    /// For an answer with an ETag, call this after [`check_etag`]. The other
    /// way around, a mask added between the two would be missing from an
    /// answer marked as having it, which browsers would keep.
    pub fn get(&self) -> Result<Arc<DbConfig>> {
        let mut kept = self.kept.lock().unwrap_or_else(|err| err.into_inner());
        let version = self.db.data_version()?;
        if let Some((known, config)) = kept.as_ref()
            && *known == version
        {
            return Ok(config.clone());
        }
        let config = Arc::new(self.db.load_config()?);
        *kept = Some((version, config.clone()));
        Ok(config)
    }

    /// As [`LiveConfig::get`], for a request: with the answer to give if they
    /// can't be read.
    fn for_request(&self) -> Result<Arc<DbConfig>, StatusCode> {
        self.get().map_err(|err| {
            tracing::error!("failed to read the settings and masks: {err:?}");
            StatusCode::INTERNAL_SERVER_ERROR
        })
    }
}

/// How many requests which read every activity can run at once. Each holds
/// one of the ten database connections for as long as it runs, and tiles
/// need the rest.
const MAX_SCANS: usize = 4;

/// How many images `/render` draws at once. A large one is put together from
/// up to 16 stored tiles of 4 MB each, all in memory, and drawing it uses
/// every processor core.
const MAX_RENDERS: usize = 2;

/// The answer to a query which reads every activity, kept until the database
/// changes. Each of these takes seconds on a large database, and the web UI
/// asks for them on every page load.
#[derive(Default)]
pub struct Kept(std::sync::Mutex<Option<KeptAnswer>>);

pub struct KeptAnswer {
    /// `Database::data_version` from before the query ran.
    version: Option<i64>,
    /// When the query was started.
    started: std::time::Instant,
    /// How long the query took.
    took: Duration,
    answer: Arc<str>,
}

/// A query which takes this long is not run again at every change to the
/// database. See [`Kept::get`].
const SLOW_ANSWER: Duration = Duration::from_secs(1);

#[derive(Default)]
pub struct KeptAnswers {
    properties: Kept,
    dates: Kept,
    summary: Kept,
}

impl Kept {
    /// The kept answer if the database hasn't changed since it was worked
    /// out, or else what `work` returns, which is kept in its place.
    ///
    /// Only one caller works at a time. The others wait and take its answer,
    /// so that any number of requests cost one query, and hold one database
    /// connection.
    ///
    /// An answer which took `SLOW_ANSWER` or longer to work out is kept for
    /// ten times as long as it took, even if the database changes. An import
    /// changes the database many times a second for minutes, and without
    /// this every page load in that time would wait for a query of its own.
    /// These answers are hints for the web UI (which properties and dates
    /// there are), so one which is a few seconds old does no harm. On a
    /// database small enough to answer quickly, answers are never out of
    /// date.
    fn get(&self, db: &Database, work: impl FnOnce() -> Result<String>) -> Result<Arc<str>> {
        let arrived = std::time::Instant::now();
        let mut kept = self.0.lock().unwrap_or_else(|err| err.into_inner());

        // Read before the query runs: a change during it makes the answer
        // out of date at once, not current.
        let version = db.data_version().map(Some).unwrap_or_else(|err| {
            tracing::warn!("failed to check whether the database has changed: {err:?}");
            None
        });
        if let Some(kept) = kept.as_ref() {
            let unchanged = version.is_some() && version == kept.version;
            // An answer worked out while this caller waited is as new as
            // one it could have had by asking the database itself. Without
            // this, callers queue up behind each other for as long as an
            // import keeps changing the database.
            let recent = kept.took >= SLOW_ANSWER && kept.started.elapsed() < kept.took * 10;
            if unchanged || kept.started >= arrived || recent {
                return Ok(kept.answer.clone());
            }
        }

        let started = std::time::Instant::now();
        let answer: Arc<str> = work()?.into();
        *kept = Some(KeptAnswer {
            version,
            started,
            took: started.elapsed(),
            answer: answer.clone(),
        });
        Ok(answer)
    }
}

impl Config {
    fn build_router<S>(&self, db: Database) -> Result<Router<S>> {
        let span = tracing::span!(Level::INFO, "build_router");
        let _guard = span.enter();

        let trace = TraceLayer::new_for_http()
            .on_response(trace_request)
            // `trace_request` logs a server error with its URI. This one
            // says only "response failed", so it's kept for `-vv`.
            .on_failure(DefaultOnFailure::new().level(Level::DEBUG));

        // The routes which are only there when asked for, in one line.
        let optional: Vec<&str> = [
            (self.routes.upload, "/upload"),
            (self.routes.render, "/render"),
            (self.routes.inspect, "/api/activities/inspect"),
            (self.routes.fetch, "/fetch/{source}"),
        ]
        .into_iter()
        .filter_map(|(on, route)| on.then_some(route))
        .collect();
        if optional.is_empty() {
            tracing::info!("optional endpoints: none");
        } else {
            tracing::info!("optional endpoints: {}", optional.join(", "));
        }

        let mut router = Router::new();
        if self.routes.tiles {
            router = router
                .route("/", get(index))
                .route("/static/{*path}", get(static_file))
                .route("/tile/{z}/{x}/{y}", get(render_tile))
                .route("/api/activity-count", get(get_activity_count))
                .route("/api/activity-dates", get(get_activity_dates))
                .route("/api/activity-bounds", get(get_activity_bounds))
                .route("/api/property-values", get(get_property_values))
                .route("/api/property-summary", get(get_property_summary))
                .route("/api/layers", get(get_layers).put(put_layers))
                .route("/api/unlock", post(unlock))
                .route("/api/server", get(get_server));
        }

        if self.routes.upload {
            // The limit is for this route alone. Set on the router, it would
            // be for every route added so far.
            router = router.route(
                "/upload",
                post(upload_activity).layer(DefaultBodyLimit::max(15 * 1024 * 1024)),
            );
        }

        if self.routes.render {
            router = router.route("/render", get(render_viewport));
        }

        if self.routes.inspect {
            router = router.route("/api/activities/inspect", get(get_activities_inspect));
        }

        if self.routes.fetch {
            router = router.route("/fetch/{source}", post(fetch_source));
        }

        if self.cors {
            let cors = CorsLayer::new()
                .allow_methods([Method::GET])
                .allow_origin(Any);

            router = router.layer(cors);
        }

        let db = Arc::new(db);
        let db_config = Arc::new(LiveConfig::new(db.clone()));
        // Settings which can't be read stop the server from starting.
        db_config.get()?;

        let router = router
            .layer(axum::middleware::map_response(no_sniffing))
            .layer(axum::middleware::from_fn(store_request_data))
            .layer(trace)
            .with_state(AppState {
                config: self.clone(),
                intervals_icu: IntervalsIcuAuth::from_env(),
                garmin: GarminAuth::from_env(),
                ridewithgps: RideWithGpsAuth::from_env(),
                fetch_lock: Arc::default(),
                kept: Arc::default(),
                scans: Arc::new(tokio::sync::Semaphore::new(MAX_SCANS)),
                renders: Arc::new(tokio::sync::Semaphore::new(MAX_RENDERS)),
                db,
                db_config,
            });

        Ok(router)
    }
}

async fn run_async(addr: SocketAddr, db: Database, config: Config) -> Result<()> {
    tracing::debug!("starting server on http://{}", addr);
    if config.write_access.is_open_to_all() {
        tracing::warn!("{}", config.write_access.describe());
    } else {
        tracing::info!("{}", config.write_access.describe());
    }
    let router = config.build_router(db)?;
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|err| anyhow!("can't listen on {addr}: {err}"))?;
    // With `--port 0` the system picks the port, and this is where it's said.
    tracing::info!("listening on http://{}", listener.local_addr()?);
    // Send the end of each answer at once. Otherwise the system can hold a
    // small last piece back until the browser has confirmed the one before.
    let listener = listener.tap_io(|stream| {
        if let Err(err) = stream.set_nodelay(true) {
            tracing::debug!("failed to set TCP_NODELAY: {err}");
        }
    });
    axum::serve(listener, router).await?;

    Ok(())
}

pub fn run_blocking(addr: SocketAddr, db: Database, config: Config) -> Result<()> {
    let rt = Runtime::new()?;
    let fut = run_async(addr, db, config);
    rt.block_on(fut)?;
    Ok(())
}

/// Make JSON safe to put inside a `<script>` element. A `</script>` or
/// `<!--` in a string (eg: a property name from an imported CSV) would
/// otherwise end the script or change how the rest of it is read.
fn script_json(json: &str) -> String {
    json.replace('<', "\\u003c")
}

async fn index(State(state): State<AppState>) -> impl IntoResponse {
    let fetch_sources = state.fetch_sources();
    let AppState {
        config,
        db,
        db_config,
        kept,
        ..
    } = state;
    // The queries read every activity. Off the async worker threads with
    // them, as with everything else which reads the database.
    blocking_response(move || match db_config.for_request() {
        Ok(db_config) => {
            index_html(&config, &db, &db_config, &kept, &fetch_sources).into_response()
        }
        Err(status) => status.into_response(),
    })
    .await
}

/// The services `/fetch/{source}` takes, with the name each goes by on the
/// page.
const FETCH_SOURCES: [(&str, &str); 3] = [
    ("intervals.icu", "intervals.icu"),
    ("garmin", "Garmin"),
    ("ridewithgps", "Ride with GPS"),
];

impl AppState {
    /// The services the page can ask for new activities: those with keys in
    /// the environment, if `serve --fetch` is on. As `(source, name)`.
    fn fetch_sources(&self) -> Vec<(&'static str, &'static str)> {
        if !self.config.routes.fetch {
            return Vec::new();
        }
        let has_keys = [
            self.intervals_icu.is_some(),
            self.garmin.is_some(),
            self.ridewithgps.is_some(),
        ];
        FETCH_SOURCES
            .into_iter()
            .zip(has_keys)
            .filter_map(|(source, has_keys)| has_keys.then_some(source))
            .collect()
    }
}

fn index_html(
    config: &Config,
    db: &Database,
    db_config: &DbConfig,
    kept: &KeptAnswers,
    fetch_sources: &[(&str, &str)],
) -> impl IntoResponse + use<> {
    let index_file = StaticAsset::get("index.html").expect("missing file");
    let html = std::str::from_utf8(&index_file.data).expect("valid utf8");
    let properties = kept
        .properties
        .get(db, || Ok(serde_json::to_string(&db.count_properties()?)?))
        .unwrap_or_else(|err| {
            tracing::error!("failed to generate activity properties: {:?}", err);
            "{}".into()
        });

    let activity_dates = activity_dates_json(db, kept);

    let gradient_presets = serde_json::to_string(
        &raster::PRESETS
            .iter()
            .map(|p| {
                serde_json::json!({
                    "name": p.name,
                    "theme": p.theme,
                    "stops": p.stops_string(),
                })
            })
            .collect::<Vec<_>>(),
    )
    .expect("serializable");

    // Dynamically inject config
    let html = html.replace(
        "// $INJECT$",
        format!(
            "\
            globalThis.UPLOADS_ENABLED = {};
            globalThis.RENDER_ENABLED = {};
            globalThis.INSPECT_ENABLED = {};
            globalThis.ACTIVITY_PROPERTIES = {};
            globalThis.ACTIVITY_DATES = {};
            globalThis.GRADIENT_PRESETS = {};
            globalThis.INDUCTION_VERSION = {};
            globalThis.COMPONENTS = {};
            globalThis.MAX_ZOOM = {};
            globalThis.WRITE_ACCESS = {};
            globalThis.SERVER_STARTED = {};
            globalThis.FETCH_SOURCES = {};
        ",
            config.routes.upload,
            config.routes.render,
            config.routes.inspect,
            script_json(&properties),
            script_json(&activity_dates),
            script_json(&gradient_presets),
            script_json(&serde_json::Value::from(env!("VERSION_STRING")).to_string()),
            // What Help -> About lists.
            script_json(&serde_json::to_string(&crate::components::all()).expect("serializable")),
            // Tiles past this zoom level are a 404.
            db_config.max_tile_zoom(),
            // "passphrase", "open", or "off". See `access`.
            serde_json::Value::from(config.write_access.name()),
            // See `server_started`.
            serde_json::Value::from(server_started()),
            // What "Fetch new activities" asks, if anything. Never a key.
            serde_json::Value::from(
                fetch_sources
                    .iter()
                    .map(|(source, name)| serde_json::json!({ "source": source, "name": name }))
                    .collect::<Vec<_>>()
            ),
        )
        .as_str(),
    );

    let csp = content_security_policy(&html);
    (
        [(header::CONTENT_SECURITY_POLICY, csp)],
        axum::response::Html(html),
    )
}

/// What the page may load and run. Text from the database, the page address,
/// and files the user opens is only ever put in the page as text, and this
/// is the second line of defense should that ever go wrong: the only scripts
/// that run are the files this server sends (the map library is one) and the
/// inline scripts of `html` as they are right now, which are named by hash.
///
/// Images and connections are left open to any address, since a custom
/// basemap can come from anywhere, and JOSM is reached over plain http.
fn content_security_policy(html: &str) -> String {
    use sha2::{Digest, Sha256};

    let hashes: Vec<String> = inline_scripts(html)
        .map(|script| {
            // A browser reads every line ending as LF before it makes the
            // hash, so a page with CRLF (eg: a Windows checkout) needs the same
            let script = script.replace("\r\n", "\n");
            format!("'sha256-{}'", base64(&Sha256::digest(script.as_bytes())))
        })
        .collect();

    format!(
        "default-src 'none'; \
         script-src 'self' {}; \
         style-src 'self' 'unsafe-inline'; \
         font-src 'self'; \
         img-src * data: blob:; \
         connect-src *; \
         worker-src blob:; \
         child-src blob:; \
         base-uri 'none'; \
         form-action 'none'",
        hashes.join(" ")
    )
}

/// The text of each `<script>` element of `html` that has no `src`.
fn inline_scripts(html: &str) -> impl Iterator<Item = &str> {
    const OPEN: &str = "<script>";
    const CLOSE: &str = "</script>";

    let mut rest = html;
    std::iter::from_fn(move || {
        let start = rest.find(OPEN)? + OPEN.len();
        let len = rest[start..].find(CLOSE)?;
        let script = &rest[start..start + len];
        rest = &rest[start + len + CLOSE.len()..];
        Some(script)
    })
}

/// Standard base64, with padding.
fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | (u32::from(*b) << (16 - 8 * i)));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[(n >> (18 - 6 * i)) as usize & 63] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

async fn static_file(uri: Uri) -> impl IntoResponse {
    let path = uri.path().trim_start_matches('/');
    let mime = match path.rsplit_once('.') {
        Some((_, "js")) => "text/javascript",
        Some((_, "css")) => "text/css",
        Some((_, "woff2")) => "font/woff2",
        Some((_, "txt")) => "text/plain; charset=utf-8",
        _ if path.ends_with("/LICENSE") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    };

    if let Some(path) = path.strip_prefix("static/vendor/") {
        return match crate::vendor::get(path) {
            // The path has the version in it, so the file never changes
            Some(data) => (
                [
                    (header::CONTENT_TYPE, mime),
                    (header::CACHE_CONTROL, "public, max-age=31536000, immutable"),
                ],
                data,
            )
                .into_response(),
            None => (StatusCode::NOT_FOUND, "404 Not Found").into_response(),
        };
    }

    if let Some(text) = path
        .strip_prefix("static/licenses/")
        .and_then(crate::components::license_text)
    {
        return ([(header::CONTENT_TYPE, mime)], text).into_response();
    }

    match static_asset(path) {
        Some(data) => ([(header::CONTENT_TYPE, mime)], data).into_response(),
        None => (StatusCode::NOT_FOUND, "404 Not Found").into_response(),
    }
}

/// Shared filter params
#[derive(Debug, Deserialize)]
struct FilterParams {
    #[serde(default, with = "crate::date::parse")]
    before: Option<OffsetDateTime>,
    #[serde(default, with = "crate::date::parse")]
    after: Option<OffsetDateTime>,
    #[serde(default)]
    filter: Option<PropertyFilter>,
}

impl From<FilterParams> for ActivityFilter {
    fn from(params: FilterParams) -> Self {
        ActivityFilter::between(params.before, params.after, params.filter)
    }
}

#[derive(Debug, Deserialize)]
struct StyleParams {
    #[serde(default)]
    color: Option<String>,
    #[serde(default)]
    gradient: Option<LinearGradient>,
    /// What to answer for a tile with nothing in it. The default is a 204
    /// with no body.
    #[serde(default)]
    empty: Option<EmptyTile>,
    /// How many pixels wide lines are drawn: 1 (the default) to
    /// [`raster::MAX_LINE_WIDTH`].
    #[serde(default)]
    line: Option<u8>,
}

/// An answer for a tile with nothing in it, for clients which don't take a
/// 204 as "nothing here". JOSM shows such a tile as still loading, and iD as
/// failed.
#[derive(Debug, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum EmptyTile {
    /// A 200 with a fully transparent PNG of the tile's size.
    Png,
}

impl StyleParams {
    fn line(&self) -> Result<u8, &'static str> {
        match self.line {
            None => Ok(1),
            Some(line) if (1..=raster::MAX_LINE_WIDTH).contains(&line) => Ok(line),
            Some(_) => Err("line must be a whole number from 1 to 4"),
        }
    }

    fn gradient(&self) -> Result<&LinearGradient, &'static str> {
        match (&self.gradient, self.color.as_deref()) {
            (Some(gradient), None) => Ok(gradient),
            (Some(_), Some(_)) => Err("cannot specify both gradient and color"),
            (None, None) => Ok(&*raster::ORANGE.gradient),
            (None, Some(name)) => raster::preset(name)
                .map(|p| &*p.gradient)
                .ok_or("invalid color name"),
        }
    }
}

#[derive(Debug, Deserialize)]
struct RenderViewQueryParams {
    bounds: String,
    width: u32,
    height: u32,
}

#[derive(Debug, Deserialize)]
struct InspectQueryParams {
    lat: f64,
    lon: f64,
    radius: f64,
    zoom: u8,
    /// Only look at these, and answer with their tracks. At most
    /// [`inspect::MAX_FEATURES`] of them.
    ids: Option<String>,
}

/// Handle the `y` part of an `/z/x/y` or `/z/x/y@2x` URL
struct TileYParam {
    y: u32,
    size: TileSuffix,
}

/// The size suffix of a tile URL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TileSuffix {
    /// `@small`
    Small,
    /// No suffix.
    Plain,
    /// `@2x`
    Double,
}

impl<'de> Deserialize<'de> for TileYParam {
    fn deserialize<D>(deserializer: D) -> Result<TileYParam, D::Error>
    where
        D: Deserializer<'de>,
    {
        let param = String::deserialize(deserializer)?;
        let (y_str, size) = param.split_once('@').unwrap_or((&param, "1x"));

        let y = u32::from_str(y_str).map_err(serde::de::Error::custom)?;
        let size = match size {
            "small" => TileSuffix::Small,
            "1x" => TileSuffix::Plain,
            "2x" => TileSuffix::Double,
            _ => {
                return Err(serde::de::Error::custom(format!(
                    "invalid tile size: {}",
                    size
                )));
            }
        };

        Ok(TileYParam { y, size })
    }
}

/// `grid`: the tile grid of the program asking. JOSM and iD lay tiles out
/// 256 pixels apart, and iD's `{r}` adds `@2x` on a high density screen. So
/// with `grid=256`, no suffix is a 256 pixel tile and `@2x` is 512. The
/// default, `grid=512`, is this server's own page's grid.
#[derive(Debug, Deserialize)]
struct GridParams {
    #[serde(default)]
    grid: Option<u32>,
}

impl GridParams {
    /// Width of the tile asked for, in pixels.
    fn tile_size(&self, suffix: TileSuffix) -> Result<u32, &'static str> {
        match (self.grid, suffix) {
            (None | Some(512), TileSuffix::Small) => Ok(256),
            (None | Some(512), TileSuffix::Plain) => Ok(512),
            (None | Some(512), TileSuffix::Double) => Ok(1024),
            // A 256 pixel grid's own size is already the small one.
            (Some(256), TileSuffix::Small) => Err("@small can't be used with grid=256"),
            (Some(256), TileSuffix::Plain) => Ok(256),
            (Some(256), TileSuffix::Double) => Ok(512),
            (Some(_), _) => Err("grid must be 256 or 512"),
        }
    }
}

async fn get_activity_count(
    State(AppState { db, scans, .. }): State<AppState>,
    Query(filter): Query<FilterParams>,
    Query(_style): Query<StyleParams>,
) -> impl IntoResponse {
    // With a property filter this reads every activity.
    limited_response(&scans, move || match db.activity_count(&filter.into()) {
        Ok(num_activities) => (StatusCode::OK, num_activities.to_string()).into_response(),
        Err(err) => {
            tracing::error!("failed to count activities: {:?}", err);
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    })
    .await
}

/// When the first and the last activity started, as the JSON the web UI
/// limits its date inputs with:
/// `{"first": "2019-04-01T14:03:11Z", "last": "2024-11-25T21:40:02Z"}`, or
/// `null` when there are no dated activities (or the lookup fails, which only
/// means the inputs go without limits). They are times, not dates, as which
/// days they are depends on where the browser is.
fn activity_dates_json(db: &Database, kept: &KeptAnswers) -> Arc<str> {
    kept.dates
        .get(db, || {
            let Some((first, last)) = db.activity_date_range()? else {
                return Ok(serde_json::Value::Null.to_string());
            };
            // Whole seconds, in UTC
            let rfc3339 = |time: OffsetDateTime| {
                time.to_offset(time::UtcOffset::UTC)
                    .replace_nanosecond(0)?
                    .format(&time::format_description::well_known::Rfc3339)
                    .map_err(anyhow::Error::from)
            };
            Ok(serde_json::json!({
                "first": rfc3339(first)?,
                "last": rfc3339(last)?,
            })
            .to_string())
        })
        .unwrap_or_else(|err| {
            tracing::error!("failed to find the range of activity dates: {:?}", err);
            "null".into()
        })
}

/// A JSON answer which is worked out from the stored activities. The browser
/// is to ask again each time, as an import or an upload changes it.
fn json_response(body: Arc<str>) -> Response {
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "application/json"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        body.to_string(),
    )
        .into_response()
}

async fn get_activity_dates(
    State(AppState { db, kept, .. }): State<AppState>,
) -> impl IntoResponse {
    blocking_response(move || json_response(activity_dates_json(&db, &kept))).await
}

/// The box which holds the activities a filter selects, for the web UI to
/// move the map to: `{"west": -83.4, "south": 42.1, "east": -82.9, "north":
/// 42.7}`, or `null` when the filter selects nothing.
async fn get_activity_bounds(
    State(AppState {
        db,
        db_config,
        scans,
        ..
    }): State<AppState>,
    Query(filter): Query<FilterParams>,
    Query(_style): Query<StyleParams>,
) -> impl IntoResponse {
    limited_response(&scans, move || {
        let db_config = match db_config.for_request() {
            Ok(db_config) => db_config,
            Err(status) => return status.into_response(),
        };
        // The deepest stored zoom has the smallest tiles, so the tightest box.
        let zoom = db_config.max_stored_zoom();
        match db.activity_bounds(&filter.into(), zoom, &db_config) {
            Ok(bounds) => json_response(
                match bounds {
                    Some([west, south, east, north]) => serde_json::json!({
                        "west": west, "south": south, "east": east, "north": north,
                    }),
                    None => serde_json::Value::Null,
                }
                .to_string()
                .into(),
            ),
            Err(err) => {
                tracing::error!("failed to find the bounds of activities: {:?}", err);
                StatusCode::INTERNAL_SERVER_ERROR.into_response()
            }
        }
    })
    .await
}

/// Most values `/api/property-summary` returns for each property.
const SUMMARY_VALUES: usize = 5;

async fn get_property_summary(
    State(AppState { db, kept, .. }): State<AppState>,
) -> impl IntoResponse {
    blocking_response(move || {
        match kept.summary.get(&db, || {
            Ok(serde_json::to_string(
                &db.property_summaries(SUMMARY_VALUES)?,
            )?)
        }) {
            Ok(body) => json_response(body),
            Err(err) => {
                tracing::error!("failed to summarize properties: {:?}", err);
                StatusCode::INTERNAL_SERVER_ERROR.into_response()
            }
        }
    })
    .await
}

/// Most distinct values `/api/property-values` returns for a property. The page
/// lists a few and searches the rest.
const MAX_PROPERTY_VALUES: usize = 1000;

#[derive(Debug, Deserialize)]
struct PropertyValuesQueryParams {
    key: String,
}

async fn get_property_values(
    State(AppState { db, scans, .. }): State<AppState>,
    Query(params): Query<PropertyValuesQueryParams>,
    Query(filter): Query<FilterParams>,
) -> impl IntoResponse {
    limited_response(&scans, move || {
        match db
            .property_values(&params.key, &filter.into(), MAX_PROPERTY_VALUES)
            .and_then(|values| Ok(serde_json::to_vec(&values)?))
        {
            Ok(body) => (
                StatusCode::OK,
                [(header::CONTENT_TYPE, "application/json")],
                body,
            )
                .into_response(),
            Err(err) => {
                tracing::error!("failed to list property values: {:?}", err);
                StatusCode::INTERNAL_SERVER_ERROR.into_response()
            }
        }
    })
    .await
}

/// Activity ids, separated by commas.
fn parse_ids(ids: &str) -> Result<Vec<i64>, &'static str> {
    if ids.split(',').count() > inspect::MAX_FEATURES {
        return Err("too many ids");
    }
    ids.split(',')
        .map(|id| id.parse().map_err(|_| "invalid ids"))
        .collect()
}

async fn get_activities_inspect(
    State(AppState { db, db_config, .. }): State<AppState>,
    Query(params): Query<InspectQueryParams>,
    Query(filter): Query<FilterParams>,
) -> impl IntoResponse {
    const MAX_ZOOM: u8 = 22;
    const MAX_RADIUS_PX: f64 = 64.0;

    if !params.lon.is_finite() || !params.lat.is_finite() {
        return (StatusCode::BAD_REQUEST, "lat/lon out of bounds").into_response();
    }

    if params.zoom > MAX_ZOOM {
        return (StatusCode::BAD_REQUEST, "zoom out of bounds").into_response();
    }

    let Some(center) = LonLat::new(params.lon, params.lat).xy() else {
        return (StatusCode::BAD_REQUEST, "lat/lon out of bounds").into_response();
    };

    let radius_px = params.radius * center.meter_scale() * mercator_pixel_scale(params.zoom, 256);
    if params.radius <= 0.0 || !params.radius.is_finite() || radius_px > MAX_RADIUS_PX {
        return (StatusCode::BAD_REQUEST, "radius out of bounds").into_response();
    }

    let ids = match params.ids.as_deref().map(parse_ids).transpose() {
        Ok(ids) => ids,
        Err(err) => return (StatusCode::BAD_REQUEST, err).into_response(),
    };

    blocking_response(move || {
        let db_config = match db_config.for_request() {
            Ok(db_config) => db_config,
            Err(status) => return status.into_response(),
        };
        match inspect::activities_at(
            &db,
            &db_config,
            &filter.into(),
            center,
            params.radius,
            params.zoom,
            ids.as_deref(),
        )
        .and_then(|geojson| Ok(serde_json::to_vec(&geojson)?))
        {
            Ok(body) => (
                StatusCode::OK,
                [(header::CONTENT_TYPE, "application/geo+json")],
                body,
            )
                .into_response(),
            Err(err) => {
                tracing::error!("error looking up activities: {:?}", err);
                StatusCode::INTERNAL_SERVER_ERROR.into_response()
            }
        }
    })
    .await
}

async fn render_viewport(
    State(AppState {
        db,
        db_config,
        renders,
        ..
    }): State<AppState>,
    Query(params): Query<RenderViewQueryParams>,
    Query(filter): Query<FilterParams>,
    Query(style): Query<StyleParams>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let viewport = match WebMercatorViewport::from_str(&params.bounds) {
        Ok(viewport) => viewport,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                format!("invalid viewport given: {:?}", err),
            )
                .into_response();
        }
    };

    if params.height == 0 || params.height > 3000 || params.width == 0 || params.width > 3000 {
        return (
            StatusCode::BAD_REQUEST,
            "width/height must be in bounds [1, 3000]",
        )
            .into_response();
    }

    let filter = ActivityFilter::from(filter);

    limited_response(&renders, move || {
        let etag = match check_etag(&db, &headers) {
            Ok(etag) => etag,
            Err(status) => return status.into_response(),
        };
        let db_config = match db_config.for_request() {
            Ok(db_config) => db_config,
            Err(status) => return status.into_response(),
        };

        let gradient = match style.gradient() {
            Ok(value) => value,
            Err(err) => return (StatusCode::BAD_REQUEST, err).into_response(),
        };

        raster::render_view(
            viewport,
            gradient,
            params.width,
            params.height,
            &filter,
            &db,
            &db_config,
        )
        .and_then(|png| {
            Ok(cached_response(StatusCode::OK, &etag)
                .header(header::CONTENT_TYPE, "image/png")
                .body(png)?
                .into_parts()
                .into_response())
        })
        .unwrap_or_else(|err| {
            tracing::error!("error rendering tile: {:?}", err);
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        })
    })
    .await
}

async fn render_tile(
    State(AppState { db, db_config, .. }): State<AppState>,
    Path((z, x, y_param)): Path<(u8, u32, TileYParam)>,
    Query(filter): Query<FilterParams>,
    Query(style): Query<StyleParams>,
    Query(grid): Query<GridParams>,
    headers: HeaderMap,
) -> impl IntoResponse {
    blocking_response(move || {
        // Before the masks are read. See `LiveConfig::get`.
        let etag = check_etag(&db, &headers);
        let db_config = match db_config.for_request() {
            Ok(db_config) => db_config,
            Err(status) => return status.into_response(),
        };

        // Fail fast when the tile is deeper than tiles are drawn for. That's
        // one zoom deeper on the 256 pixel grid.
        let max_zoom = if grid.grid == Some(256) {
            db_config.max_tile_zoom_256()
        } else {
            db_config.max_tile_zoom()
        };
        if z > max_zoom {
            return StatusCode::NOT_FOUND.into_response();
        }

        let tile = Tile { x, y: y_param.y, z };
        if !tile.is_valid() {
            return (StatusCode::BAD_REQUEST, "tile out of bounds").into_response();
        }

        let tile_size = match grid.tile_size(y_param.size) {
            Ok(size) => size,
            Err(err) => return (StatusCode::BAD_REQUEST, err).into_response(),
        };

        let etag = match etag {
            Ok(etag) => etag,
            Err(status) => return status.into_response(),
        };

        let gradient = match style.gradient() {
            Ok(value) => value,
            Err(err) => return (StatusCode::BAD_REQUEST, err).into_response(),
        };

        let line = match style.line() {
            Ok(value) => value,
            Err(err) => return (StatusCode::BAD_REQUEST, err).into_response(),
        };

        raster::rasterize_tile_with(tile, tile_size, &filter.into(), &db, &db_config, line)
            .and_then(|raster| match raster {
                Some(raster) => Ok(cached_response(StatusCode::OK, &etag)
                    .header(header::CONTENT_TYPE, "image/png")
                    .body(raster.encode_png(gradient))?
                    .into_parts()
                    .into_response()),
                None if style.empty == Some(EmptyTile::Png) => {
                    Ok(cached_response(StatusCode::OK, &etag)
                        .header(header::CONTENT_TYPE, "image/png")
                        .body(raster::encode_empty_png(tile_size, tile_size, gradient))?
                        .into_parts()
                        .into_response())
                }
                None => Ok(cached_response(StatusCode::NO_CONTENT, &etag)
                    .body(Body::empty())
                    .unwrap()
                    .into_response()),
            })
            .unwrap_or_else(|err| {
                tracing::error!("error rendering tile: {:?}", err);
                StatusCode::INTERNAL_SERVER_ERROR.into_response()
            })
    })
    .await
}

/// Run blocking work (SQLite queries, rasterizing, PNG encoding) on tokio's
/// blocking thread pool, so it doesn't stall the async worker threads that
/// every other connection shares.
async fn blocking_response<F>(work: F) -> Response
where
    F: FnOnce() -> Response + Send + 'static,
{
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|err| {
            tracing::error!("request handler failed: {:?}", err);
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        })
}

/// As [`blocking_response`], for work of which only so many may run at once:
/// what reads every activity (`MAX_SCANS`), and what draws a whole image
/// (`MAX_RENDERS`). The rest wait their turn. Without the limit, a dozen
/// scans at once took every database connection, and tiles waited behind
/// them.
async fn limited_response<F>(limit: &Arc<tokio::sync::Semaphore>, work: F) -> Response
where
    F: FnOnce() -> Response + Send + 'static,
{
    // The semaphore is never closed, so this can't fail.
    let permit = limit.clone().acquire_owned().await;
    // The permit goes with the work. If the client hangs up, this function is
    // dropped at once, but work which has started runs to its end.
    blocking_response(move || {
        let _permit = permit;
        work()
    })
    .await
}

/// Keep browsers from guessing at what a response is: it's what its
/// `Content-Type` says.
async fn no_sniffing(mut response: Response) -> Response {
    response.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        axum::http::HeaderValue::from_static("nosniff"),
    );
    response
}

// Build a partial response with Cache-Control and Etag headers set.
//
// `no-cache` lets a browser keep its copy, but has it ask before each use
// whether that copy is still good. The answer is a 304, with nothing drawn,
// for as long as the database hasn't changed. With `stale-while-revalidate`,
// as this once had, the old copy was shown first: tiles of a database since
// replaced, or from before a mask was added.
fn cached_response(status: StatusCode, etag: &str) -> axum::http::response::Builder {
    Response::builder()
        .status(status)
        .header(header::ETAG, etag)
        .header(header::CACHE_CONTROL, "no-cache")
}

/// Says which state of the database a tile was drawn from.
///
/// It changes whenever anything is committed (a mask too), and when the server
/// is started again. The count of
/// activities alone, which this used to be, stays the same when a changed
/// file is imported again, so browsers kept showing the tiles they had.
fn generate_etag(db: &Database) -> Result<String, StatusCode> {
    static STARTED: std::sync::OnceLock<u128> = std::sync::OnceLock::new();

    let mut hasher = DefaultHasher::new();
    match db.data_version() {
        Ok(version) => {
            // The version counts from the same number in every process.
            STARTED
                .get_or_init(|| {
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |since| since.as_nanos())
                })
                .hash(&mut hasher);
            version.hash(&mut hasher);
        }
        // Without it, the count has to do.
        Err(_) => db
            .activity_count(&ActivityFilter::default())
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
            .hash(&mut hasher),
    }

    Ok(hasher.finish().to_string())
}

// Check if the request's ETag matches the current content
fn check_etag(db: &Database, headers: &HeaderMap) -> Result<String, StatusCode> {
    let client_etag = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|s| s.to_str().ok())
        .map(|s| s.trim_matches('"'));

    let etag = generate_etag(db)?;
    if let Some(t) = client_etag
        && t == etag
    {
        return Err(StatusCode::NOT_MODIFIED);
    }

    Ok(etag)
}

/// The answer to a write which `access` refused.
fn refused_response(refused: Refused) -> Response {
    // Whole seconds, rounded up, as `Retry-After` takes.
    let seconds = |wait: Duration| wait.as_secs() + u64::from(wait.subsec_nanos() > 0);
    match refused {
        Refused::Off => (
            StatusCode::FORBIDDEN,
            "writing through the web is off. Set INDUCTION_PASSPHRASE where the server \
             runs, and send it as \"Authorization: Bearer <passphrase>\"",
        )
            .into_response(),
        Refused::OtherSite => (
            StatusCode::FORBIDDEN,
            "without INDUCTION_PASSPHRASE, writes are only taken from a page on this \
             computer (localhost)",
        )
            .into_response(),
        Refused::OffChosen => (
            StatusCode::FORBIDDEN,
            "writing through the web is turned off by --write-access off",
        )
            .into_response(),
        Refused::CrossSite => (
            StatusCode::FORBIDDEN,
            "writes from a page on another site are refused",
        )
            .into_response(),
        Refused::NoPassphrase => (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Bearer")],
            "a passphrase is needed",
        )
            .into_response(),
        Refused::Malformed => (
            StatusCode::BAD_REQUEST,
            "expected \"Authorization: Bearer <passphrase>\"",
        )
            .into_response(),
        Refused::Wrong(wait) => {
            // The one refusal worth a line without `-v`: someone may be
            // guessing. What they sent is never logged.
            tracing::warn!(
                "a write was refused: wrong passphrase. The next attempt waits {} s",
                seconds(wait)
            );
            (
                StatusCode::UNAUTHORIZED,
                [
                    (header::WWW_AUTHENTICATE, "Bearer".to_string()),
                    (header::RETRY_AFTER, seconds(wait).to_string()),
                ],
                "wrong passphrase",
            )
                .into_response()
        }
        Refused::Waiting(wait) => {
            let seconds = seconds(wait);
            (
                StatusCode::TOO_MANY_REQUESTS,
                [(header::RETRY_AFTER, seconds.to_string())],
                format!("too many wrong passphrases. Try again in {seconds} s"),
            )
                .into_response()
        }
    }
}

/// `POST /api/unlock`: whether the passphrase in the request is right, for
/// the page to check one before it keeps it. Writes nothing, and counts as
/// an attempt like any write.
async fn unlock(State(AppState { config, .. }): State<AppState>, headers: HeaderMap) -> Response {
    match &config.write_access {
        // No passphrase to check, and the page asks nothing.
        WriteAccess::Open | WriteAccess::OpenChosen => StatusCode::NO_CONTENT.into_response(),
        access => match access.check(&headers) {
            Ok(()) => StatusCode::NO_CONTENT.into_response(),
            Err(refused) => refused_response(refused),
        },
    }
}

/// A value which is different each time the server is started. The page is
/// given it, and asks for it again later (`GET /api/server`): a different
/// answer means the server was started again since, so what the page was
/// given then (masks, settings, the properties) may be out of date. It says
/// nothing else: it's random, not a time.
fn server_started() -> &'static str {
    static STARTED: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    STARTED.get_or_init(|| {
        // Random so that two starts never match. If the system has no
        // random numbers to give, the time does nearly as well.
        let value = getrandom::u64().unwrap_or_else(|_| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |since| since.as_nanos() as u64)
        });
        format!("{value:016x}")
    })
}

/// `GET /api/server`: `{"started": "...", "data": N}`, never gated, for
/// the page to learn whether the server is there, whether it is the one
/// which gave the page, and whether the database has changed since the page
/// last asked. `data` is a number which is different after anything is
/// committed (`Database::data_version`), or null if it can't be read.
/// It reads no table, so the page can ask it often.
async fn get_server(State(AppState { db, .. }): State<AppState>) -> Response {
    blocking_response(move || {
        let data = db.data_version().map(Some).unwrap_or_else(|err| {
            tracing::warn!("failed to check whether the database has changed: {err:?}");
            None
        });
        (
            [
                (header::CONTENT_TYPE, "application/json"),
                (header::CACHE_CONTROL, "no-store"),
            ],
            serde_json::json!({ "started": server_started(), "data": data }).to_string(),
        )
            .into_response()
    })
    .await
}

/// `GET /api/layers`: the shared layers, never gated.
async fn get_layers(State(AppState { db, .. }): State<AppState>) -> Response {
    blocking_response(move || match layers::load(&db) {
        Ok(saved) => layers_response(StatusCode::OK, saved),
        Err(err) => {
            tracing::error!("failed to read the shared layers: {:?}", err);
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    })
    .await
}

/// `{"layers": [...] or null, "version": N}`, as GET answers, and PUT does
/// with what it saved, or with what is saved when it refuses.
fn layers_response(status: StatusCode, saved: layers::Saved) -> Response {
    let body = saved.to_json();
    (
        status,
        [
            (header::CONTENT_TYPE, "application/json"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        body,
    )
        .into_response()
}

/// The largest body `PUT /api/layers` takes. 33 layers with long filters
/// fit in a few KiB.
const MAX_LAYERS_BODY: usize = 16 * 1024;

/// `PUT /api/layers`: replace the shared layers. Needs write access.
///
/// The order: write access, then the body's size, then everything in the
/// body (a 400), and only then the version (a 409). A 400 depends on the
/// request alone, whatever is saved. The 409 tells only what any visitor
/// can read with GET.
async fn put_layers(
    State(AppState { db, config, .. }): State<AppState>,
    request: Request,
) -> Response {
    if let Err(refused) = config.write_access.check(request.headers()) {
        return refused_response(refused);
    }

    let body = match axum::body::to_bytes(request.into_body(), MAX_LAYERS_BODY).await {
        Ok(body) => body,
        Err(_) => {
            return (
                StatusCode::PAYLOAD_TOO_LARGE,
                format!("the layers can be at most {MAX_LAYERS_BODY} bytes"),
            )
                .into_response();
        }
    };
    let layers::Put { layers, version } = match layers::parse(&body) {
        Ok(put) => put,
        Err(message) => return (StatusCode::BAD_REQUEST, message).into_response(),
    };

    blocking_response(move || match layers::save(&db, &layers, version) {
        Ok(layers::Outcome::Saved(version)) => layers_response(
            StatusCode::OK,
            layers::Saved {
                layers: Some(layers),
                version,
            },
        ),
        Ok(layers::Outcome::Conflict(saved)) => layers_response(StatusCode::CONFLICT, saved),
        Err(err) => {
            tracing::error!("failed to save the layers: {:?}", err);
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    })
    .await
}

async fn upload_activity(State(state): State<AppState>, request: Request) -> Response {
    // Before the body is read.
    if let Err(refused) = state.config.write_access.check(request.headers()) {
        return refused_response(refused);
    }
    let multipart = match Multipart::from_request(request, &state).await {
        Ok(multipart) => multipart,
        Err(rejection) => return rejection.into_response(),
    };
    store_uploads(state.db, state.db_config, multipart)
        .await
        .into_response()
}

/// Store each file of an upload.
async fn store_uploads(
    db: Arc<Database>,
    db_config: Arc<LiveConfig>,
    mut multipart: Multipart,
) -> (StatusCode, &'static str) {
    let mut any_added = false;
    let mut have_file = false;

    loop {
        let field = match multipart.next_field().await {
            Ok(Some(field)) => field,
            Ok(None) => break,
            Err(err) => return (err.status(), "invalid multipart request"),
        };

        if field.name() != Some("file") {
            continue;
        }
        have_file = true;

        let file_name = match field.file_name() {
            Some(f) => f.to_string(),
            None => return (StatusCode::BAD_REQUEST, "no filename"),
        };

        let Some((media_type, comp)) = activity::get_file_type(&file_name) else {
            return (StatusCode::UNSUPPORTED_MEDIA_TYPE, "unrecognized file type");
        };

        tracing::debug!(
            "uploading file: {} (type: {:?}, compression: {:?})",
            file_name,
            media_type,
            comp
        );

        let bytes = match field.bytes().await {
            Ok(bytes) => bytes,
            Err(err) => {
                tracing::warn!("failed to read uploaded file: {}", err);
                return (err.status(), "invalid multipart request");
            }
        };

        // Reading and storing a file is CPU and SQLite work, tens of
        // milliseconds for a long activity and far more for a file made to be
        // slow. On an async worker thread that would hold up every other
        // connection the thread serves.
        let (db, db_config) = (db.clone(), db_config.clone());
        let stored = tokio::task::spawn_blocking(move || {
            let db_config = db_config
                .for_request()
                .map_err(|status| (status, "something went wrong"))?;
            store_upload(&db, &db_config, &file_name, media_type, comp, bytes)
        })
        .await;

        match stored {
            Ok(Ok(added)) => any_added |= added,
            Ok(Err(response)) => return response,
            Err(err) => {
                tracing::error!("upload failed: {:?}", err);
                return (StatusCode::INTERNAL_SERVER_ERROR, "something went wrong");
            }
        }
    }

    if !have_file {
        return (StatusCode::BAD_REQUEST, "no file");
    }

    // A file which is already here under another name isn't an error: what
    // was asked for is true, the activity is on the map.
    if any_added {
        (StatusCode::OK, "activity added")
    } else {
        (StatusCode::OK, "duplicate activity, not added")
    }
}

/// Read the activities in an uploaded file and store them. Returns whether
/// any was added (rather than all being duplicates), or the response to give
/// if the file couldn't be stored.
fn store_upload(
    db: &Database,
    db_config: &DbConfig,
    file_name: &str,
    media_type: activity::MediaType,
    comp: activity::Compression,
    bytes: axum::body::Bytes,
) -> Result<bool, (StatusCode, &'static str)> {
    // One at a time: two files with the same name, uploaded at once, must not
    // be given the same key.
    static STORING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _storing = STORING.lock().unwrap_or_else(|err| err.into_inner());

    // Read once to see which activities these are, without keeping them all
    // in memory. Errors are for the second time.
    let identities: Vec<_> = activity::read_all(Cursor::new(bytes.clone()), media_type, comp, true)
        .filter_map(|activity| activity.ok().flatten())
        .map(|activity| activity::UploadIdentity::of(&activity))
        .collect();

    // A GPX file can hold several tracks, each stored as its own activity.
    let file_key = db
        .connection()
        .and_then(|conn| activity::upload_key(&conn, file_name, identities.iter()))
        .map_err(|err| {
            tracing::error!("failed to look up earlier uploads: {:?}", err);
            (StatusCode::INTERNAL_SERVER_ERROR, "something went wrong")
        })?;
    let reader = Cursor::new(bytes);
    let mut added = 0;
    let mut duplicates = 0;
    let mut tracks = 0;
    let mut read_whole_file = true;
    // Keys of the tracks with nothing in them to store
    let mut empty = vec![];
    // Virtual activities are kept, as they are by `induction import`.
    for (index, activity) in activity::read_all(reader, media_type, comp, true).enumerate() {
        tracks = index + 1;
        let activity = match activity {
            Ok(Some(activity)) => activity,
            Ok(None) => {
                empty.push(activity::track_key(&file_key, index));
                continue;
            }
            Err(err) => {
                tracing::error!(track = index + 1, "failed to read activity: {:?}", err);
                read_whole_file = false;
                continue;
            }
        };

        let activity_id = activity::track_key(&file_key, index);

        match db.connection().and_then(|mut conn| {
            // What is stored for the tracks still to come is from before. If
            // the file lost its first track, the second is now under the
            // first's key, and isn't a duplicate of its own old copy.
            let is_stale = |key: &str| {
                crate::sync::split_track_key(key)
                    .is_some_and(|(base, n)| base == file_key && n > index + 1)
            };
            activity::upsert_unique_with(
                &mut conn,
                &activity_id,
                activity,
                db_config,
                |_| false,
                is_stale,
            )
        }) {
            Ok(activity::Upserted::Duplicate { of, .. }) => {
                tracing::debug!(
                    file = activity_id,
                    duplicate_of = of,
                    "not added, duplicate of another activity"
                );
                duplicates += 1;
            }
            Ok(_) => added += 1,
            Err(err) => {
                tracing::error!("failed to insert activity: {:?}", err);
                return Err((StatusCode::INTERNAL_SERVER_ERROR, "something went wrong"));
            }
        }
    }

    if added == 0 && duplicates == 0 {
        return Err((StatusCode::UNPROCESSABLE_ENTITY, "couldn't read file"));
    }

    // The same name again replaces what was there. If the file now has
    // fewer tracks, the tracks it no longer has go too. (Not after a read
    // error: then how many tracks the file has isn't known.) So does
    // what was stored for a track which is still there but is empty now.
    if let Err(err) = db.connection().and_then(|mut conn| {
        activity::delete_keys(&mut conn, &empty)?;
        if read_whole_file {
            activity::delete_tracks_beyond(&mut conn, &file_key, tracks)?;
        }
        Ok(())
    }) {
        tracing::error!("failed to remove old tracks: {:?}", err);
        return Err((StatusCode::INTERNAL_SERVER_ERROR, "something went wrong"));
    }
    db.refresh_statistics();

    Ok(added > 0)
}

/// Number of days a fetch looks back for new activities when `?lookback` is not
/// given.
const DEFAULT_FETCH_LOOKBACK_DAYS: u32 = 30;

#[derive(Debug, Deserialize)]
struct FetchQueryParams {
    lookback: Option<String>,
}

/// Fetch a single named source, ingesting any new activities. Returns `None` if
/// the source is unknown or has no credentials configured.
async fn run_fetch(state: &AppState, source: &str, lookback: u32) -> Option<Result<FetchSummary>> {
    // One fetch at a time. A fetch decides what's new before it downloads
    // anything, so two which run together both download everything, and both
    // count it as theirs. The second to arrive waits here, and then finds
    // what the first one stored.
    let _running = state.fetch_lock.lock().await;

    let db_config = match state.db_config.get() {
        Ok(db_config) => db_config,
        Err(err) => return Some(Err(err)),
    };
    let fetched = match source {
        "intervals.icu" => {
            let auth = state.intervals_icu.as_ref()?;
            let client = IntervalsIcuClient::new(auth);
            Some(client.fetch(&state.db, &db_config, lookback).await)
        }
        "garmin" => {
            let auth = state.garmin.as_ref()?;
            Some(GarminClient::fetch_with(auth, &state.db, &db_config, lookback).await)
        }
        "ridewithgps" => {
            let auth = state.ridewithgps.as_ref()?;
            let client = RideWithGpsClient::new(auth);
            Some(client.fetch(&state.db, &db_config, lookback).await)
        }
        _ => None,
    };
    if let Some(Ok(summary)) = &fetched
        && summary.added > 0
    {
        state.db.refresh_statistics();
    }
    fetched
}

/// Whether whoever asked wants the answer as JSON (the page does). Anything
/// else, a script with `curl` say, gets a line of text.
fn wants_json(headers: &HeaderMap) -> bool {
    headers
        .get(header::ACCEPT)
        .and_then(|accept| accept.to_str().ok())
        .is_some_and(|accept| accept.contains("application/json"))
}

async fn fetch_source(
    State(state): State<AppState>,
    Path(source): Path<String>,
    Query(params): Query<FetchQueryParams>,
    headers: HeaderMap,
) -> Response {
    if let Err(refused) = state.config.write_access.check(&headers) {
        return refused_response(refused);
    }

    let lookback_days = match params.lookback.as_deref().map(parse_fetch_lookback) {
        None => DEFAULT_FETCH_LOOKBACK_DAYS,
        Some(Ok(days)) => days,
        Some(Err(message)) => return (StatusCode::BAD_REQUEST, message).into_response(),
    };

    // A fetch can take minutes, and whoever asked may be gone before it's
    // done (eg: the page was closed). On a task of its own it runs to its
    // end all the same, where a request which is dropped would stop partway.
    let task = {
        let state = state.clone();
        let source = source.clone();
        tokio::spawn(async move { run_fetch(&state, &source, lookback_days).await })
    };
    let fetched = match task.await {
        Ok(fetched) => fetched,
        Err(err) => Some(Err(anyhow::anyhow!("the fetch stopped: {err}"))),
    };

    if wants_json(&headers) {
        let (status, body) = match &fetched {
            Some(Ok(FetchSummary { added, failed })) => (
                if *failed == 0 {
                    StatusCode::OK
                } else {
                    StatusCode::INTERNAL_SERVER_ERROR
                },
                serde_json::json!({ "added": added, "failed": failed }),
            ),
            Some(Err(e)) => {
                tracing::error!("{source} fetch failed: {e}");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    serde_json::json!({ "error": "fetch failed" }),
                )
            }
            None => (
                StatusCode::NOT_FOUND,
                serde_json::json!({ "error": "unknown or unconfigured source" }),
            ),
        };
        if let Some(Ok(FetchSummary { failed, .. })) = &fetched
            && *failed > 0
        {
            tracing::error!("{source} fetch failed for {failed} activities");
        }
        return (status, axum::Json(body)).into_response();
    }

    let answer = match fetched {
        Some(Ok(FetchSummary { added, failed: 0 })) => {
            (StatusCode::OK, format!("ingested {added} activities"))
        }
        Some(Ok(FetchSummary { added, failed })) => {
            tracing::error!("{source} fetch failed for {failed} activities");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("ingested {added} activities, {failed} failed"),
            )
        }
        Some(Err(e)) => {
            tracing::error!("{source} fetch failed: {e}");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "fetch failed".to_string(),
            )
        }
        None => (
            StatusCode::NOT_FOUND,
            format!("unknown or unconfigured source: {source}"),
        ),
    };
    answer.into_response()
}

#[derive(Clone)]
struct RequestData {
    method: Method,
    uri: Uri,
}

async fn store_request_data(req: Request, next: Next) -> Response {
    let data = RequestData {
        method: req.method().clone(),
        uri: req.uri().clone(),
    };

    let mut res = next.run(req).await;
    res.extensions_mut().insert(data);

    res
}

/// One line per request, at DEBUG, so only with `-v`: a map being panned
/// asks for hundreds of tiles. A server error is always logged.
fn trace_request(res: &Response, latency: Duration, _span: &tracing::Span) {
    let data = res.extensions().get::<RequestData>().unwrap();
    let status = res.status();
    let uri = &data.uri;

    if status.is_server_error() {
        tracing::error!(
            status = %status.as_u16(),
            method = %data.method,
            uri = %uri,
            latency = ?latency,
            "request failed"
        );
    } else {
        tracing::debug!(
            status = %status.as_u16(),
            method = %data.method,
            uri = %uri,
            latency = ?latency,
            size = res.size_hint().exact(),
            "response"
        );
    }
}

/// Entry points for the fuzz targets in `fuzz/`. Only built by `cargo fuzz`.
#[cfg(fuzzing)]
pub mod fuzzing {
    use super::*;

    /// A router with every route that needs no outside service.
    pub fn router(db: Database) -> Router {
        Config {
            cors: false,
            write_access: WriteAccess::Open,
            routes: RouteConfig {
                tiles: true,
                upload: true,
                render: true,
                fetch: false,
                inspect: true,
            },
        }
        .build_router(db)
        .unwrap()
    }
}

#[cfg(test)]
mod tests {
    use tower::ServiceExt;

    use super::*;

    #[test]
    fn test_base64() {
        let cases = [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ];
        for (input, expected) in cases {
            assert_eq!(base64(input.as_bytes()), expected);
        }
        assert_eq!(base64(&[0xfb, 0xff, 0xfe]), "+//+");
    }

    #[test]
    fn test_content_security_policy_names_each_inline_script() {
        let html = "<head><script src=\"/a.js\"></script><script>one()</script></head>\
                    <body><script>\ntwo();\n</script></body>";
        assert_eq!(
            inline_scripts(html).collect::<Vec<_>>(),
            ["one()", "\ntwo();\n"]
        );

        let csp = content_security_policy("<script>alert(1)</script>");
        // The well-known hash of `alert(1)`.
        assert!(csp.contains("'sha256-bhHHL3z2vDgxUt0W3dWQOrprscmda2Y5pLsLg4GF+pI='"));
        assert!(!csp.contains("unsafe-eval"));
        assert_eq!(
            content_security_policy("<script>\r\na();\r\n</script>"),
            content_security_policy("<script>\na();\n</script>")
        );
        let script_src = csp
            .split("; ")
            .find(|directive| directive.starts_with("script-src"))
            .unwrap();
        assert!(!script_src.contains("unsafe-inline"));
    }

    /// The page is given the value which `GET /api/server` answers with,
    /// so that it can tell a server started again from the one it has.
    #[tokio::test]
    async fn test_page_and_server_endpoint_agree_on_when_it_started() {
        let db = Database::memory().unwrap();
        let router = Config {
            cors: false,
            // Never gated: it answers where writes are off
            write_access: WriteAccess::Off,
            routes: RouteConfig {
                tiles: true,
                upload: false,
                render: false,
                fetch: false,
                inspect: false,
            },
        }
        .build_router(db)
        .unwrap();

        let get = |uri: &'static str| {
            let router = router.clone();
            async move {
                let request = axum::http::Request::builder()
                    .uri(uri)
                    .body(Body::empty())
                    .unwrap();
                let response = router.oneshot(request).await.unwrap();
                assert_eq!(response.status(), StatusCode::OK);
                let cache = response
                    .headers()
                    .get(header::CACHE_CONTROL)
                    .map(|value| value.to_str().unwrap().to_owned());
                let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                    .await
                    .unwrap();
                (String::from_utf8(body.to_vec()).unwrap(), cache)
            }
        };

        let (answer, cache) = get("/api/server").await;
        assert_eq!(cache.as_deref(), Some("no-store"));
        let answer: serde_json::Value = serde_json::from_str(&answer).unwrap();
        let started = answer["started"].as_str().unwrap();
        assert!(answer["data"].is_i64());
        assert_eq!(started.len(), 16);
        assert!(started.chars().all(|c| c.is_ascii_hexdigit()));

        let (page, _) = get("/").await;
        assert!(page.contains(&format!("globalThis.SERVER_STARTED = \"{started}\";")));
    }

    /// The page as served has two inline scripts: the settings from the
    /// server, and the page's own. Both must be allowed to run, whatever is
    /// in the database.
    #[tokio::test]
    async fn test_every_response_says_not_to_sniff() {
        let db = Database::memory().unwrap();
        let router = Config {
            cors: false,
            write_access: WriteAccess::Open,
            routes: RouteConfig {
                tiles: true,
                upload: true,
                render: true,
                fetch: false,
                inspect: true,
            },
        }
        .build_router(db)
        .unwrap();
        for path in [
            "/",
            "/static/main.js",
            "/static/licenses/COPYING.txt",
            "/tile/0/0/0",
            "/api/server",
            "/nothing-here",
        ] {
            let request = Request::builder().uri(path).body(Body::empty()).unwrap();
            let response = router.clone().oneshot(request).await.unwrap();
            assert_eq!(
                response
                    .headers()
                    .get(header::X_CONTENT_TYPE_OPTIONS)
                    .unwrap(),
                "nosniff",
                "{path}"
            );
        }
    }

    /// Work which has started keeps its place until it ends, even if the
    /// client hangs up. Otherwise a client could start any amount of it.
    #[tokio::test]
    async fn test_limited_work_keeps_its_permit_after_a_hangup() {
        let limit = Arc::new(tokio::sync::Semaphore::new(1));
        let (started, is_started) = std::sync::mpsc::channel();
        let (finish, finished) = std::sync::mpsc::channel::<()>();

        let task = tokio::spawn({
            let limit = limit.clone();
            async move {
                limited_response(&limit, move || {
                    started.send(()).unwrap();
                    let _ = finished.recv();
                    StatusCode::OK.into_response()
                })
                .await
            }
        });
        tokio::task::spawn_blocking(move || is_started.recv().unwrap())
            .await
            .unwrap();

        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert_eq!(limit.available_permits(), 0);

        finish.send(()).unwrap();
        let _permit = limit.acquire().await.unwrap();
    }

    #[tokio::test]
    async fn test_index_sends_a_policy_for_its_own_scripts() {
        let db = Database::memory().unwrap();
        let router = Config {
            cors: false,
            write_access: WriteAccess::Open,
            routes: RouteConfig {
                tiles: true,
                upload: true,
                render: true,
                fetch: false,
                inspect: true,
            },
        }
        .build_router(db)
        .unwrap();

        let request = axum::http::Request::builder()
            .uri("/")
            .body(Body::empty())
            .unwrap();
        let response = router.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let csp = response.headers()[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap()
            .to_owned();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let html = std::str::from_utf8(&body).unwrap();

        assert_eq!(html.matches("<script>").count(), 2);
        assert_eq!(inline_scripts(html).count(), 2);
        assert_eq!(csp.matches("'sha256-").count(), 2);
        assert!(inline_scripts(html).any(|script| script.contains("globalThis.MAX_ZOOM")));
        // The deepest stored zoom is 16, and tiles are drawn 4 past it.
        assert!(html.contains("globalThis.MAX_ZOOM = 20;"));
    }

    #[test]
    fn test_script_json_escapes_markup() {
        let json = serde_json::json!({ "</script><script>alert(1)</script>": "<!--" }).to_string();
        let escaped = script_json(&json);

        assert!(!escaped.contains('<'));
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&escaped).unwrap(),
            serde_json::from_str::<serde_json::Value>(&json).unwrap(),
        );
    }

    #[tokio::test]
    async fn test_activity_count_database_error_is_500() {
        let db = Database::memory().expect("db create");
        let conn = db.connection().expect("db connection");
        let router = Config {
            cors: false,
            write_access: WriteAccess::Open,
            routes: RouteConfig {
                tiles: true,
                upload: false,
                render: false,
                fetch: false,
                inspect: false,
            },
        }
        .build_router(db)
        .unwrap();

        let count = || async {
            let request = axum::http::Request::builder()
                .uri("/api/activity-count")
                .body(Body::empty())
                .unwrap();
            router.clone().oneshot(request).await.unwrap().status()
        };

        assert_eq!(count().await, StatusCode::OK);

        // Make every query fail.
        conn.execute("DROP TABLE activities", []).unwrap();
        assert_eq!(count().await, StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[tokio::test]
    async fn test_malformed_upload_is_rejected() {
        let router = Config {
            cors: false,
            write_access: WriteAccess::Open,
            routes: RouteConfig {
                tiles: false,
                upload: true,
                render: false,
                fetch: false,
                inspect: false,
            },
        }
        .build_router(Database::memory().expect("db create"))
        .unwrap();

        let file_field = "--X\r\nContent-Disposition: form-data; name=\"file\"; \
                          filename=\"a.fit\"\r\n\r\n";

        let mut too_large = file_field.as_bytes().to_vec();
        too_large.resize(16 * 1024 * 1024, 0);
        too_large.extend_from_slice(b"\r\n--X--\r\n");

        let cases: [(&str, Vec<u8>, StatusCode); 4] = [
            ("no parts", b"garbage".to_vec(), StatusCode::BAD_REQUEST),
            (
                "truncated in a field",
                format!("{file_field}truncated").into_bytes(),
                StatusCode::BAD_REQUEST,
            ),
            ("over body limit", too_large, StatusCode::PAYLOAD_TOO_LARGE),
            (
                "not an activity",
                format!("{file_field}junk\r\n--X--\r\n").into_bytes(),
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
        ];

        for (name, body, expected) in cases {
            let request = axum::http::Request::builder()
                .method(Method::POST)
                .uri("/upload")
                .header(header::CONTENT_TYPE, "multipart/form-data; boundary=X")
                .body(Body::from(body))
                .unwrap();

            let response = router.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), expected, "{name}");
        }
    }

    #[tokio::test]
    async fn test_tile_caching() {
        let db = Database::memory().expect("db create");
        let conn = db.connection().expect("db connection");
        let router = Config {
            cors: false,
            write_access: WriteAccess::Open,
            routes: RouteConfig {
                tiles: true,
                upload: false,
                render: true,
                fetch: false,
                inspect: false,
            },
        }
        .build_router(db)
        .unwrap();

        let request = axum::http::Request::builder()
            .uri("/tile/0/0/0")
            .body(Body::empty())
            .expect("tile request");

        let response = router.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);

        // A browser asks before it shows a tile it has, so it never shows
        // one from before the database changed.
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-cache");
        let etag = response.headers().get(header::ETAG).expect("to see etag");

        let request = axum::http::Request::builder()
            .uri("/tile/0/0/0")
            .header(header::IF_NONE_MATCH, etag.clone())
            .body(Body::empty())
            .expect("tile request w/ if-none-match");

        let response = router.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_MODIFIED);

        // now, modify the database and ensure we get a new etag
        conn.execute("INSERT INTO activities (file) VALUES (?)", ["foo"])
            .expect("to insert dummy activity");

        let request = axum::http::Request::builder()
            .uri("/tile/0/0/0")
            .header(header::IF_NONE_MATCH, etag.clone())
            .body(Body::empty())
            .expect("tile request");

        let response = router.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);

        let etag2 = response.headers().get(header::ETAG).unwrap().clone();
        assert_ne!(etag, etag2);
    }

    #[tokio::test]
    async fn test_tile_etag_changes_when_an_activity_is_stored_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.sqlite3");
        let db = Database::new(&path).unwrap();
        let router = tiles_router(db);
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute("INSERT INTO activities (file) VALUES ('a.gpx')", [])
            .unwrap();

        let etag = |router: Router| async move {
            let request = axum::http::Request::builder()
                .uri("/tile/0/0/0")
                .body(Body::empty())
                .unwrap();
            let response = router.oneshot(request).await.unwrap();
            response.headers().get(header::ETAG).unwrap().clone()
        };
        let first = etag(router.clone()).await;
        assert_eq!(etag(router.clone()).await, first);

        // As a changed file imported again: the same activities, of which
        // one has other tiles now.
        conn.execute(
            "UPDATE activities SET title = 'moved' WHERE file = 'a.gpx'",
            [],
        )
        .unwrap();
        assert_ne!(etag(router.clone()).await, first);
    }

    /// `induction mask` is another process, and the server is running.
    #[tokio::test]
    async fn test_a_mask_hides_its_place_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.sqlite3");
        let cli = Database::new(&path).unwrap();

        let points: String = (0..50)
            .map(|i| {
                format!(
                    "<trkpt lat=\"42.3\" lon=\"{:.4}\"/>",
                    -83.0 + f64::from(i) * 0.0002
                )
            })
            .collect();
        let gpx = format!("<gpx><trk><trkseg>{points}</trkseg></trk></gpx>");
        let activity = activity::read_all(
            Cursor::new(gpx.into_bytes()),
            activity::MediaType::Gpx,
            activity::Compression::None,
            true,
        )
        .next()
        .unwrap()
        .unwrap()
        .unwrap();
        let mut config = cli.load_config().unwrap();
        activity::upsert(&mut cli.connection().unwrap(), "a.gpx", activity, &config).unwrap();

        let router = Config {
            cors: false,
            write_access: WriteAccess::Off,
            routes: RouteConfig {
                tiles: true,
                upload: false,
                render: true,
                fetch: false,
                inspect: true,
            },
        }
        .build_router(Database::new(&path).unwrap())
        .unwrap();

        let tile = LonLat::new(-82.995, 42.3).xy().unwrap().tile(14);
        let tile = format!("/tile/14/{}/{}", tile.x, tile.y);
        let render = "/render?bounds=-83.1,42.2,-82.9,42.4&width=64&height=64";
        let get = async |uri: &str, etag: Option<&axum::http::HeaderValue>| {
            let mut request = Request::builder().uri(uri);
            if let Some(etag) = etag {
                request = request.header(header::IF_NONE_MATCH, etag);
            }
            let request = request.body(Body::empty()).unwrap();
            let response = router.clone().oneshot(request).await.unwrap();
            let (parts, body) = response.into_parts();
            let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
            (parts.status, parts.headers.get(header::ETAG).cloned(), body)
        };
        let found = async || {
            let uri = "/api/activities/inspect?lat=42.3&lon=-82.995&radius=20&zoom=14";
            let (status, _, body) = get(uri, None).await;
            assert_eq!(status, StatusCode::OK);
            let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
            body["found"].as_array().unwrap().len()
        };

        let (status, etag, _) = get(&tile, None).await;
        assert_eq!(status, StatusCode::OK);
        let (_, _, drawn) = get(render, None).await;
        assert_eq!(found().await, 1);

        config.activity_mask.push(crate::mask::ActivityMask::circle(
            "home", 42.3, -82.995, 3000.0,
        ));
        cli.save_config(&config).unwrap();

        // The browser's copy is out of date, and the place is gone.
        assert_eq!(get(&tile, etag.as_ref()).await.0, StatusCode::NO_CONTENT);
        assert_ne!(get(render, None).await.2, drawn);
        assert_eq!(found().await, 0);

        config.activity_mask.clear();
        cli.save_config(&config).unwrap();
        assert_eq!(get(&tile, None).await.0, StatusCode::OK);
        assert_eq!(found().await, 1);

        // Masks which can't be read: nothing is drawn without them.
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute(
                "INSERT OR REPLACE INTO config (key, value) VALUES ('activity_masks', 'broken')",
                [],
            )
            .unwrap();
        for uri in [tile.as_str(), render] {
            let (status, ..) = get(uri, None).await;
            assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{uri}");
        }
    }

    #[tokio::test]
    async fn test_empty_tile_as_png() {
        let router = Config {
            cors: false,
            write_access: WriteAccess::Open,
            routes: RouteConfig {
                tiles: true,
                upload: false,
                render: false,
                fetch: false,
                inspect: false,
            },
        }
        .build_router(Database::memory().expect("db create"))
        .unwrap();

        let get = async |uri: &str| {
            let request = Request::builder().uri(uri).body(Body::empty()).unwrap();
            router.clone().oneshot(request).await.unwrap()
        };

        // Nothing is stored, so every tile is empty.
        assert_eq!(get("/tile/2/1/1").await.status(), StatusCode::NO_CONTENT);

        for (uri, width) in [
            ("/tile/2/1/1?empty=png", 512),
            ("/tile/2/1/1@small?empty=png&color=blue-red", 256),
        ] {
            let response = get(uri).await;
            assert_eq!(response.status(), StatusCode::OK, "{uri}");
            assert_eq!(response.headers()[header::CONTENT_TYPE], "image/png");
            assert!(response.headers().contains_key(header::ETAG));

            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            let mut reader = png::Decoder::new(std::io::Cursor::new(&body[..]))
                .read_info()
                .unwrap();
            assert_eq!(reader.info().width, width, "{uri}");
            assert_eq!(reader.info().height, width, "{uri}");

            // Every pixel is palette entry 0, which is fully transparent.
            assert_eq!(reader.info().trns.as_ref().unwrap()[0], 0);
            let mut pixels = vec![0; (width * width) as usize];
            reader.next_frame(&mut pixels).unwrap();
            assert!(pixels.iter().all(|px| *px == 0), "{uri}");
        }

        // Still an error for anything else that's wrong with the request.
        for uri in ["/tile/2/1/1?empty=gif", "/tile/2/4/0?empty=png"] {
            assert_eq!(get(uri).await.status(), StatusCode::BAD_REQUEST, "{uri}");
        }
        assert_eq!(
            get("/tile/21/1/1?empty=png").await.status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(get("/tile/20/1/1?empty=png").await.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_out_of_range_tile_is_rejected() {
        let router = Config {
            cors: false,
            write_access: WriteAccess::Open,
            routes: RouteConfig {
                tiles: true,
                upload: false,
                render: false,
                fetch: false,
                inspect: false,
            },
        }
        .build_router(Database::memory().expect("db create"))
        .unwrap();

        // `(uri, expected status)`. Stored zoom levels stop at 16, and
        // tiles are drawn to 20.
        let cases = [
            ("/tile/2/3/3", StatusCode::NO_CONTENT),
            ("/tile/2/4/0", StatusCode::BAD_REQUEST),
            ("/tile/2/0/4", StatusCode::BAD_REQUEST),
            ("/tile/0/1/0", StatusCode::BAD_REQUEST),
            ("/tile/16/4294967295/4294967295", StatusCode::BAD_REQUEST),
            ("/tile/17/0/0", StatusCode::NO_CONTENT),
            ("/tile/20/1048575/1048575@2x", StatusCode::NO_CONTENT),
            ("/tile/20/1048576/0", StatusCode::BAD_REQUEST),
            ("/tile/20/0/4294967295", StatusCode::BAD_REQUEST),
            ("/tile/21/0/0", StatusCode::NOT_FOUND),
            ("/tile/31/0/0", StatusCode::NOT_FOUND),
            ("/tile/255/0/0", StatusCode::NOT_FOUND),
            ("/tile/2/0/0@2x", StatusCode::NO_CONTENT),
            ("/tile/2/0/4@2x", StatusCode::BAD_REQUEST),
            ("/tile/2/0/0@3x", StatusCode::BAD_REQUEST),
            ("/tile/2/0/-1", StatusCode::BAD_REQUEST),
            ("/tile/256/0/0", StatusCode::BAD_REQUEST),
        ];

        for (uri, expected) in cases {
            let request = axum::http::Request::builder()
                .uri(uri)
                .body(Body::empty())
                .unwrap();

            let response = router.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), expected, "{uri}");
        }
    }

    #[tokio::test]
    async fn test_property_values() {
        let db = Database::memory().expect("db create");
        let conn = db.connection().expect("db connection");
        let insert = |n: usize, start: &str, kind: &str| {
            for i in 0..n {
                conn.execute(
                    "INSERT INTO activities (file, start_time, properties) \
                     VALUES (?, ?, jsonb(?))",
                    rusqlite::params![
                        format!("{kind}-{start}-{i}"),
                        start,
                        serde_json::json!({ "activity_type": kind }).to_string()
                    ],
                )
                .unwrap();
            }
        };
        insert(2, "2021-06-01T00:00:00Z", "cycling");
        insert(3, "2022-06-01T00:00:00Z", "walking");
        insert(2, "2022-06-01T00:00:00Z", "cycling");
        for i in 0..MAX_PROPERTY_VALUES + 5 {
            conn.execute(
                "INSERT INTO activities (file, properties) VALUES (?, jsonb(?))",
                rusqlite::params![
                    format!("many-{i}"),
                    serde_json::json!({ "many": format!("v{i}") }).to_string()
                ],
            )
            .unwrap();
        }

        let router = Config {
            cors: false,
            write_access: WriteAccess::Open,
            routes: RouteConfig {
                tiles: true,
                upload: false,
                render: false,
                fetch: false,
                inspect: false,
            },
        }
        .build_router(db)
        .unwrap();

        let get = |query: &'static str| {
            let router = router.clone();
            async move {
                let request = axum::http::Request::builder()
                    .uri(format!("/api/property-values?{query}"))
                    .body(Body::empty())
                    .unwrap();
                let response = router.oneshot(request).await.unwrap();
                let status = response.status();
                let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                    .await
                    .unwrap();
                (
                    status,
                    serde_json::from_slice::<serde_json::Value>(&body).ok(),
                )
            }
        };

        let (status, body) = get("key=activity_type").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body.unwrap(),
            serde_json::json!({
                "values": [
                    { "value": "cycling", "count": 4 },
                    { "value": "walking", "count": 3 },
                ],
                "distinct": 2,
            })
        );

        // The same date and filter params as the tile endpoints.
        let (status, body) = get("key=activity_type&after=2022-01-01").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body.unwrap()["values"],
            serde_json::json!([
                { "value": "walking", "count": 3 },
                { "value": "cycling", "count": 2 },
            ])
        );

        let (status, body) = get("key=activity_type&filter=activity_type%20%3D%20walking").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body.unwrap()["values"],
            serde_json::json!([{ "value": "walking", "count": 3 }])
        );

        let (status, body) = get("key=many").await;
        let body = body.unwrap();
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body["values"].as_array().unwrap().len(),
            MAX_PROPERTY_VALUES
        );
        assert_eq!(body["distinct"], MAX_PROPERTY_VALUES + 5);

        let (status, body) = get("key=missing").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body.unwrap(),
            serde_json::json!({ "values": [], "distinct": 0 })
        );

        // The key is a bound parameter, so SQL in it matches nothing.
        let (status, body) = get("key=x%27%20OR%20%271%27%3D%271").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body.unwrap()["values"], serde_json::json!([]));

        let (status, _) = get("").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        let (status, _) = get("key=activity_type&filter=%28").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    /// A database with one line stored in zoom 16 tile 17000/23000, from
    /// stored unit (100, 700) to (1900, 800), y down.
    fn db_with_a_z16_line() -> Database {
        let db = Database::memory().unwrap();
        let conn = db.connection().unwrap();
        let mut coords = vec![];
        for (x, y) in [(100u16, 700u16), (1900, 800)] {
            coords.extend_from_slice(&x.to_le_bytes());
            coords.extend_from_slice(&(2048 - y).to_le_bytes());
        }
        conn.execute(
            "INSERT INTO activities (id, file, title, start_time, properties) \
             VALUES (1, 'a.gpx', 'a', '2020-06-01T12:00:00Z', jsonb('{}'))",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO activity_tiles (activity_id, part, z, x, y, coords) \
             VALUES (1, 0, 16, 17000, 23000, ?)",
            [&coords],
        )
        .unwrap();
        drop(conn);
        db
    }

    async fn get_tile(router: &Router, uri: &str) -> (StatusCode, Option<u32>) {
        let request = Request::builder().uri(uri).body(Body::empty()).unwrap();
        let response = router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let width = png::Decoder::new(std::io::Cursor::new(&body[..]))
            .read_info()
            .ok()
            .map(|reader| {
                assert_eq!(reader.info().width, reader.info().height);
                reader.info().width
            });
        (status, width)
    }

    #[tokio::test]
    async fn test_tiles_past_the_deepest_stored_zoom() {
        let router = tiles_router(db_with_a_z16_line());

        // The line crosses the top-left child's row of each deeper zoom,
        // a little below the top: stored y 700 to 800 of 2048.
        for z in 17..=20u32 {
            let steps = z - 16;
            let (x, y) = (17000 << steps, 23000 << steps);
            let row = (750 << steps) / 2048;
            for (uri, status) in [
                (format!("/tile/{z}/{x}/{}", y + row), StatusCode::OK),
                (format!("/tile/{z}/{x}/{}@2x", y + row), StatusCode::OK),
                (format!("/tile/{z}/{x}/{}@small", y + row), StatusCode::OK),
                // Below the line, and a tile with nothing stored at all.
                (
                    format!("/tile/{z}/{x}/{}", y + (1 << steps) - 1),
                    StatusCode::NO_CONTENT,
                ),
                (format!("/tile/{z}/0/0"), StatusCode::NO_CONTENT),
            ] {
                assert_eq!(get_tile(&router, &uri).await.0, status, "{uri}");
            }
            let uri = format!("/tile/{z}/{x}/{}?empty=png", y + (1 << steps) - 1);
            assert_eq!(get_tile(&router, &uri).await, (StatusCode::OK, Some(512)));
        }

        // A filter applies as at any zoom.
        let uri = format!("/tile/17/34000/{}?after=2021-01-01", 46000);
        assert_eq!(get_tile(&router, &uri).await.0, StatusCode::NO_CONTENT);
        let uri = format!("/tile/17/34000/{}?after=2019-01-01", 46000);
        assert_eq!(get_tile(&router, &uri).await.0, StatusCode::OK);

        // Zoom 21 is for the 256 pixel grid only, and 22 for nothing.
        // Stored x 640 to 704, where the line is at y ~732: row 11.
        let (x, y) = ((17000 << 5) + 10, 23000 << 5);
        let row = 11;
        for (uri, status) in [
            (format!("/tile/21/{x}/{}", y + row), StatusCode::NOT_FOUND),
            (
                format!("/tile/21/{x}/{}@2x", y + row),
                StatusCode::NOT_FOUND,
            ),
            (
                format!("/tile/21/{x}/{}@small", y + row),
                StatusCode::NOT_FOUND,
            ),
            (
                format!("/tile/21/{x}/{}?grid=512", y + row),
                StatusCode::NOT_FOUND,
            ),
            (format!("/tile/21/{x}/{}?grid=256", y + row), StatusCode::OK),
            (
                format!("/tile/21/{x}/{}@2x?grid=256", y + row),
                StatusCode::OK,
            ),
            (
                format!("/tile/21/{x}/{}?grid=256", y + 31),
                StatusCode::NO_CONTENT,
            ),
            ("/tile/21/0/0?grid=256".into(), StatusCode::NO_CONTENT),
            (
                format!("/tile/22/{}/{}?grid=256", x * 2, (y + row) * 2),
                StatusCode::NOT_FOUND,
            ),
            ("/tile/22/0/0?grid=256".into(), StatusCode::NOT_FOUND),
            ("/tile/22/0/0@2x?grid=256".into(), StatusCode::NOT_FOUND),
        ] {
            assert_eq!(get_tile(&router, &uri).await.0, status, "{uri}");
        }
        let uri = format!("/tile/21/{x}/{}?grid=256", y + row);
        assert_eq!(get_tile(&router, &uri).await.1, Some(256));
        let uri = format!("/tile/21/{x}/{}@2x?grid=256", y + row);
        assert_eq!(get_tile(&router, &uri).await.1, Some(512));
    }

    #[tokio::test]
    async fn test_tile_grid() {
        let router = tiles_router(db_with_a_z16_line());

        // `(query and suffix, status, width)`, for an empty tile, a tile
        // with a line at a stored zoom, and one past it.
        let cases = [
            ("", StatusCode::OK, Some(512)),
            ("@small", StatusCode::OK, Some(256)),
            ("@2x", StatusCode::OK, Some(1024)),
            ("?grid=512", StatusCode::OK, Some(512)),
            ("@small?grid=512", StatusCode::OK, Some(256)),
            ("@2x?grid=512", StatusCode::OK, Some(1024)),
            ("?grid=256", StatusCode::OK, Some(256)),
            ("@2x?grid=256", StatusCode::OK, Some(512)),
            ("@small?grid=256", StatusCode::BAD_REQUEST, None),
            ("?grid=1024", StatusCode::BAD_REQUEST, None),
            ("?grid=0", StatusCode::BAD_REQUEST, None),
            ("?grid=", StatusCode::BAD_REQUEST, None),
            ("?grid=abc", StatusCode::BAD_REQUEST, None),
            ("@2x?grid=-256", StatusCode::BAD_REQUEST, None),
        ];
        for tile in ["/tile/16/17000/23000", "/tile/17/34000/46000"] {
            for (rest, status, width) in cases {
                let uri = format!("{tile}{rest}");
                assert_eq!(get_tile(&router, &uri).await, (status, width), "{uri}");
            }
        }

        // With the other parameters.
        let empty = "/tile/2/1/1";
        for (uri, width) in [
            (format!("{empty}?grid=256&empty=png"), Some(256)),
            (
                format!("{empty}@2x?empty=png&grid=256&color=red"),
                Some(512),
            ),
            (
                format!("{empty}?grid=256&after=2020-01-01&empty=png"),
                Some(256),
            ),
        ] {
            assert_eq!(
                get_tile(&router, &uri).await,
                (StatusCode::OK, width),
                "{uri}"
            );
        }
        assert_eq!(
            get_tile(&router, &format!("{empty}?grid=256")).await,
            (StatusCode::NO_CONTENT, None)
        );
        assert_eq!(
            get_tile(&router, &format!("{empty}?grid=256&color=nope"))
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
    }

    /// A router with every endpoint which writes, and the page.
    fn write_router(db: Database, write_access: WriteAccess) -> Router {
        Config {
            cors: false,
            write_access,
            routes: RouteConfig {
                tiles: true,
                upload: true,
                render: false,
                fetch: true,
                inspect: false,
            },
        }
        .build_router(db)
        .unwrap()
    }

    fn passphrase_access() -> WriteAccess {
        WriteAccess::new(Some("open sesame"), "0.0.0.0:8080".parse().unwrap())
    }

    fn open_access() -> WriteAccess {
        WriteAccess::new(None, "127.0.0.1:8080".parse().unwrap())
    }

    fn off_access() -> WriteAccess {
        WriteAccess::new(None, "0.0.0.0:8080".parse().unwrap())
    }

    async fn send(
        router: &Router,
        method: &str,
        uri: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> (StatusCode, HeaderMap, String) {
        let mut request = Request::builder().method(method).uri(uri);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let response = router
            .clone()
            .oneshot(request.body(Body::from(body.to_owned())).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, headers, String::from_utf8_lossy(&body).into_owned())
    }

    const LAYERS: &str = r#"{"layers": [
        {"id": "rides", "name": "Rides", "filter": "activity_type = cycling",
         "color": "blue-red", "gradient": null, "shown": true},
        {"id": "all", "name": "All activities", "filter": null, "color": null,
         "gradient": "1:ff0000;50:ffffff", "shown": false}
    ]}"#;

    /// Each endpoint which writes, as `(method, uri, content type, body)`,
    /// and what it answers once it's let through with nothing to do.
    const WRITES: [(&str, &str, &str, &str, StatusCode); 3] = [
        (
            "POST",
            "/upload",
            "multipart/form-data; boundary=X",
            "--X--\r\n",
            // "no file"
            StatusCode::BAD_REQUEST,
        ),
        (
            "POST",
            "/fetch/garmin",
            "text/plain",
            "",
            // No Garmin key in a test.
            StatusCode::NOT_FOUND,
        ),
        (
            "PUT",
            "/api/layers",
            "application/json",
            LAYERS,
            StatusCode::OK,
        ),
    ];

    async fn write(
        router: &Router,
        (method, uri, content_type, body, _): (&str, &str, &str, &str, StatusCode),
        headers: &[(&str, &str)],
    ) -> (StatusCode, HeaderMap, String) {
        let mut all = vec![("content-type", content_type)];
        all.extend_from_slice(headers);
        send(router, method, uri, &all, body).await
    }

    #[tokio::test]
    async fn test_writes_when_off() {
        let router = write_router(Database::memory().unwrap(), off_access());
        for endpoint in WRITES {
            for headers in [&[][..], &[("authorization", "Bearer open sesame")]] {
                let (status, _, body) = write(&router, endpoint, headers).await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{endpoint:?}");
                assert!(body.contains("Set INDUCTION_PASSPHRASE"), "{body}");
            }
        }
        let (status, _, body) = send(&router, "POST", "/api/unlock", &[], "").await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(body.contains("INDUCTION_PASSPHRASE"), "{body}");
    }

    #[tokio::test]
    async fn test_writes_when_open() {
        let router = write_router(Database::memory().unwrap(), open_access());
        for endpoint in WRITES {
            let through = endpoint.4;
            for headers in [
                &[][..],
                &[("host", "localhost:8080")],
                &[
                    ("host", "127.0.0.1:8080"),
                    ("origin", "http://127.0.0.1:8080"),
                ],
                // Nothing to check it against, and nothing needed.
                &[("authorization", "Bearer anything")],
            ] {
                let (status, _, body) = write(&router, endpoint, headers).await;
                assert_eq!(status, through, "{endpoint:?} {headers:?}: {body}");
            }
            for headers in [
                &[("host", "example.com")][..],
                &[
                    ("host", "localhost:8080"),
                    ("origin", "https://example.com"),
                ],
            ] {
                let (status, _, _) = write(&router, endpoint, headers).await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{endpoint:?} {headers:?}");
            }
        }
        let (status, _, _) = send(&router, "POST", "/api/unlock", &[], "").await;
        assert_eq!(status, StatusCode::NO_CONTENT);
    }

    #[tokio::test]
    async fn test_writes_with_a_passphrase() {
        for endpoint in WRITES {
            // The wait is shared by every endpoint, so a router each.
            let router = write_router(Database::memory().unwrap(), passphrase_access());
            let right = [("authorization", "Bearer open sesame")];
            let wrong = [("authorization", "Bearer open sesame!")];

            let (status, headers, _) = write(&router, endpoint, &[]).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{endpoint:?}");
            assert_eq!(headers[header::WWW_AUTHENTICATE], "Bearer");
            let malformed = [("authorization", "Basic b3BlbiBzZXNhbWU=")];
            let (status, _, _) = write(&router, endpoint, &malformed).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{endpoint:?}");

            let (status, _, body) = write(&router, endpoint, &right).await;
            assert_eq!(status, endpoint.4, "{endpoint:?}: {body}");

            let (status, headers, body) = write(&router, endpoint, &wrong).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{endpoint:?}");
            assert_eq!(headers[header::RETRY_AFTER], "1");
            assert!(!body.contains("sesame"));

            // During the wait, the right one too, and unlock as well.
            let (status, headers, body) = write(&router, endpoint, &right).await;
            assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{endpoint:?}");
            assert_eq!(headers[header::RETRY_AFTER], "1");
            assert!(body.contains("Try again in 1 s"), "{body}");
            let (status, _, _) = send(&router, "POST", "/api/unlock", &right, "").await;
            assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        }

        let router = write_router(Database::memory().unwrap(), passphrase_access());
        let unlock = |authorization: &'static str| {
            let router = router.clone();
            async move {
                let headers: Vec<(&str, &str)> = match authorization {
                    "" => vec![],
                    a => vec![("authorization", a)],
                };
                send(&router, "POST", "/api/unlock", &headers, "").await.0
            }
        };
        assert_eq!(unlock("").await, StatusCode::UNAUTHORIZED);
        assert_eq!(unlock("Bearer open sesame").await, StatusCode::NO_CONTENT);
        assert_eq!(unlock("Bearer nope").await, StatusCode::UNAUTHORIZED);
        assert_eq!(
            unlock("Bearer open sesame").await,
            StatusCode::TOO_MANY_REQUESTS
        );
    }

    #[tokio::test]
    async fn test_saved_layers() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("layers.sqlite3");
        let writer = write_router(Database::new(&path).unwrap(), passphrase_access());
        // Reading is never gated, whatever the mode.
        let readers = [
            write_router(Database::new(&path).unwrap(), off_access()),
            write_router(Database::new(&path).unwrap(), passphrase_access()),
            writer.clone(),
        ];
        let right = [
            ("authorization", "Bearer open sesame"),
            ("content-type", "application/json"),
        ];

        for reader in &readers {
            let (status, headers, body) = send(reader, "GET", "/api/layers", &[], "").await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(headers[header::CONTENT_TYPE], "application/json");
            assert_eq!(body, r#"{"layers":null,"version":0}"#);
        }

        let (status, _, stored) = send(&writer, "PUT", "/api/layers", &right, LAYERS).await;
        assert_eq!(status, StatusCode::OK, "{stored}");
        let mut expected: serde_json::Value = serde_json::from_str(LAYERS).unwrap();
        expected["version"] = 1.into();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&stored).unwrap(),
            expected
        );
        // At once, for every visitor.
        for reader in &readers {
            let (_, _, body) = send(reader, "GET", "/api/layers", &[], "").await;
            assert_eq!(body, stored);
        }

        // A mistake names the layer, and leaves the saved list as it was.
        let bad = LAYERS.replace("blue-red", "plaid");
        let (status, _, body) = send(&writer, "PUT", "/api/layers", &right, &bad).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(
            body,
            r#"layer 1 ("rides"): there is no color named "plaid""#
        );
        let too_big = format!("{}{}", " ".repeat(16 * 1024), LAYERS);
        let (status, _, _) = send(&writer, "PUT", "/api/layers", &right, &too_big).await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
        let (_, _, body) = send(&readers[0], "GET", "/api/layers", &[], "").await;
        assert_eq!(body, stored);

        // Without the passphrase, nothing is read from the body.
        let json = [("content-type", "application/json")];
        let (status, _, _) = send(&writer, "PUT", "/api/layers", &json, "{").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, _, _) = send(&readers[0], "PUT", "/api/layers", &json, LAYERS).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn test_saved_layers_version() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("layers.sqlite3");
        let router = || write_router(Database::new(&path).unwrap(), open_access());
        let tab = router();
        let json = [("content-type", "application/json")];
        let layers = |name: &str, version: Option<i64>| {
            let mut body: serde_json::Value = serde_json::from_str(LAYERS).unwrap();
            body["layers"][0]["name"] = name.into();
            if let Some(version) = version {
                body["version"] = version.into();
            }
            body.to_string()
        };
        let put = |body: String| {
            let tab = tab.clone();
            async move {
                let (status, headers, body) = send(&tab, "PUT", "/api/layers", &json, &body).await;
                assert_eq!(headers[header::CONTENT_TYPE], "application/json", "{body}");
                let body: serde_json::Value = serde_json::from_str(&body).unwrap();
                (status, body)
            }
        };
        let get = |router: Router| async move {
            let (_, _, body) = send(&router, "GET", "/api/layers", &[], "").await;
            serde_json::from_str::<serde_json::Value>(&body).unwrap()
        };

        assert_eq!(get(tab.clone()).await["version"], 0);

        // From version 0, as a tab which has seen nothing saved.
        let (status, body) = put(layers("One", Some(0))).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["version"], 1);
        assert_eq!(body["layers"][0]["name"], "One");
        let (status, body) = put(layers("Two", Some(1))).await;
        assert_eq!(
            (status, body["version"].clone()),
            (StatusCode::OK, 2.into())
        );

        // A tab which still has version 1 is told what's saved now, and
        // nothing changes.
        for stale in [0, 1, 3, i64::MAX] {
            let (status, body) = put(layers("Stale", Some(stale))).await;
            assert_eq!(status, StatusCode::CONFLICT, "{stale}");
            assert_eq!(body, get(tab.clone()).await);
            assert_eq!(body["version"], 2);
            assert_eq!(body["layers"][0]["name"], "Two");
        }

        // Without a version, as a script, it's replaced.
        let (status, body) = put(layers("Script", None)).await;
        assert_eq!(
            (status, body["version"].clone()),
            (StatusCode::OK, 3.into())
        );

        // A wrong version is a 400, and the version isn't looked at when
        // the list is wrong.
        for version in ["-1", "1.5", "\"3\"", "null", "9223372036854775808"] {
            let body = LAYERS.replacen('{', &format!("{{\"version\": {version},"), 1);
            let (status, _, _) = send(&tab, "PUT", "/api/layers", &json, &body).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{version}");
        }
        let bad = layers("", Some(0));
        let (status, _, _) = send(&tab, "PUT", "/api/layers", &json, &bad).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        // Two tabs save from the same version at once: one wins.
        let (a, b) = tokio::join!(put(layers("A", Some(3))), put(layers("B", Some(3))));
        let mut statuses = [a.0, b.0];
        statuses.sort();
        assert_eq!(statuses, [StatusCode::OK, StatusCode::CONFLICT]);
        let now = get(tab.clone()).await;
        assert_eq!(now["version"], 4);
        let winner = if a.0 == StatusCode::OK { a.1 } else { b.1 };
        assert_eq!(now, winner);

        // Kept in the database, past a restart.
        drop(tab);
        assert_eq!(get(router()).await, now);
    }

    #[tokio::test]
    async fn test_saved_layers_changed_from_the_command_line() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("layers.sqlite3");
        let tab = write_router(Database::new(&path).unwrap(), open_access());
        let json = [("content-type", "application/json")];

        let (status, _, body) = send(&tab, "PUT", "/api/layers", &json, LAYERS).await;
        assert_eq!(status, StatusCode::OK, "{body}");

        // `induction layers add`, as another process does it.
        let cli = Database::open(&path).unwrap();
        let layer = layers::Layer {
            id: "from-cli".to_owned(),
            name: "From the command line".to_owned(),
            filter: Some("activity_type = hiking".to_owned()),
            color: Some("ember".to_owned()),
            gradient: None,
            shown: false,
        };
        let saved = layers::edit(&cli, |saved| layers::add(saved, layer, 0)).unwrap();
        assert_eq!(saved.version, 2);

        // The running server answers with it, with no restart.
        let (_, _, body) = send(&tab, "GET", "/api/layers", &[], "").await;
        assert_eq!(body, saved.to_json());

        // A page which made its changes from version 1 is told to merge.
        let stale = LAYERS.replacen('{', "{\"version\": 1,", 1);
        let (status, _, body) = send(&tab, "PUT", "/api/layers", &json, &stale).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body, saved.to_json());
    }

    use crate::access::WriteAccessChoice as Choice;

    /// A mode chosen with `--write-access`, on a server which listens on
    /// every address.
    fn chosen(choice: Choice, passphrase: Option<&str>) -> WriteAccess {
        WriteAccess::choose(choice, passphrase, "0.0.0.0:8080".parse().unwrap()).unwrap()
    }

    #[tokio::test]
    async fn test_writes_when_chosen_off() {
        let router = write_router(
            Database::memory().unwrap(),
            chosen(Choice::Off, Some("open sesame")),
        );
        for endpoint in WRITES {
            for headers in [
                &[][..],
                &[("authorization", "Bearer open sesame")],
                &[("host", "localhost")],
            ] {
                let (status, _, body) = write(&router, endpoint, headers).await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{endpoint:?}");
                assert_eq!(
                    body,
                    "writing through the web is turned off by --write-access off"
                );
            }
        }
        let right = [("authorization", "Bearer open sesame")];
        let (status, _, _) = send(&router, "POST", "/api/unlock", &right, "").await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, _, _) = send(&router, "GET", "/api/layers", &[], "").await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn test_writes_when_chosen_open() {
        let router = write_router(Database::memory().unwrap(), chosen(Choice::Open, None));
        for endpoint in WRITES {
            let through = endpoint.4;
            for headers in [
                &[][..],
                // Any host, unlike the open mode which is worked out.
                &[("host", "heat.example.com")],
                &[
                    ("host", "heat.example.com"),
                    ("origin", "https://heat.example.com"),
                ],
                &[
                    ("host", "127.0.0.1:8080"),
                    ("x-forwarded-host", "heat.example.com"),
                    ("origin", "https://heat.example.com"),
                ],
            ] {
                let (status, _, body) = write(&router, endpoint, headers).await;
                assert_eq!(status, through, "{endpoint:?} {headers:?}: {body}");
            }
            for headers in [
                &[
                    ("host", "heat.example.com"),
                    ("origin", "https://evil.example"),
                ][..],
                &[
                    ("host", "heat.example.com:8080"),
                    ("origin", "http://heat.example.com:8081"),
                ],
                &[("origin", "https://heat.example.com")],
            ] {
                let (status, _, body) = write(&router, endpoint, headers).await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{endpoint:?} {headers:?}");
                assert_eq!(body, "writes from a page on another site are refused");
            }
        }
        let (status, _, _) = send(&router, "POST", "/api/unlock", &[], "").await;
        assert_eq!(status, StatusCode::NO_CONTENT);
    }

    #[tokio::test]
    async fn test_page_is_told_the_write_access() {
        // Chosen or worked out, the page is told one of the three.
        for (access, expected) in [
            (passphrase_access(), "passphrase"),
            (open_access(), "open"),
            (off_access(), "off"),
            (
                chosen(Choice::Passphrase, Some("open sesame")),
                "passphrase",
            ),
            (chosen(Choice::Open, None), "open"),
            (chosen(Choice::Off, Some("open sesame")), "off"),
        ] {
            let router = write_router(Database::memory().unwrap(), access);
            let (status, _, html) = send(&router, "GET", "/", &[], "").await;
            assert_eq!(status, StatusCode::OK);
            let line = format!("globalThis.WRITE_ACCESS = \"{expected}\";");
            assert!(
                inline_scripts(&html).any(|script| script.contains(&line)),
                "{expected}"
            );
            assert!(!html.contains("sesame"));
        }
    }

    #[tokio::test]
    async fn test_page_is_told_which_services_can_be_fetched() {
        // No keys in a test: there is nothing to ask, fetch route or not.
        let router = write_router(Database::memory().unwrap(), open_access());
        let (_, _, html) = send(&router, "GET", "/", &[], "").await;
        assert!(inline_scripts(&html).any(|s| s.contains("globalThis.FETCH_SOURCES = [];")));

        // With keys, the page gets the names, and nothing of the keys.
        let db = Database::memory().unwrap();
        let config = Config {
            cors: false,
            write_access: open_access(),
            routes: RouteConfig {
                tiles: true,
                upload: false,
                render: false,
                fetch: true,
                inspect: false,
            },
        };
        let db_config = db.load_config().unwrap();
        let response = index_html(
            &config,
            &db,
            &db_config,
            &KeptAnswers::default(),
            &[("garmin", "Garmin")],
        )
        .into_response();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let html = String::from_utf8_lossy(&body);
        let line = r#"globalThis.FETCH_SOURCES = [{"name":"Garmin","source":"garmin"}];"#;
        assert!(inline_scripts(&html).any(|s| s.contains(line)), "{html}");
    }

    #[tokio::test]
    async fn test_fetch_answers_json_when_asked() {
        let router = write_router(Database::memory().unwrap(), open_access());
        let (status, headers, body) = send(
            &router,
            "POST",
            "/fetch/garmin",
            &[("accept", "application/json")],
            "",
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(headers["content-type"], "application/json");
        assert_eq!(body, r#"{"error":"unknown or unconfigured source"}"#);

        // A script which asks for nothing gets the line of text it always did.
        let (status, _, body) = send(&router, "POST", "/fetch/garmin", &[], "").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body, "unknown or unconfigured source: garmin");
    }

    fn tiles_router(db: Database) -> Router {
        Config {
            cors: false,
            write_access: WriteAccess::Open,
            routes: RouteConfig {
                tiles: true,
                upload: false,
                render: false,
                fetch: false,
                inspect: false,
            },
        }
        .build_router(db)
        .unwrap()
    }

    async fn get_json(router: &Router, uri: &str) -> (StatusCode, serde_json::Value) {
        let request = axum::http::Request::builder()
            .uri(uri)
            .body(Body::empty())
            .unwrap();
        let response = router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (
            status,
            serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null),
        )
    }

    #[tokio::test]
    async fn test_activity_bounds() {
        let db = Database::memory().expect("db create");
        let conn = db.connection().expect("db connection");
        let zoom = *crate::db::Config::default()
            .zoom_levels
            .iter()
            .max()
            .unwrap();
        let router = tiles_router(db);

        // Nothing stored, so nowhere to go.
        let (status, body) = get_json(&router, "/api/activity-bounds").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, serde_json::Value::Null);

        let insert = |id: u32, kind: &str, tiles: &[(u8, u32, u32)]| {
            conn.execute(
                "INSERT INTO activities (id, file, properties) VALUES (?, ?, jsonb(?))",
                rusqlite::params![id, format!("file-{id}"), format!(r#"{{"kind":"{kind}"}}"#)],
            )
            .unwrap();
            for (z, x, y) in tiles {
                conn.execute(
                    "INSERT INTO activity_tiles (activity_id, part, z, x, y, coords) \
                     VALUES (?, 0, ?, ?, ?, x'')",
                    rusqlite::params![id, z, x, y],
                )
                .unwrap();
            }
        };

        // The tile north west of where the equator meets the prime
        // meridian, and its neighbour to the south east. Tiles at another
        // zoom don't count.
        let mid = 1u32 << (zoom - 1);
        insert(1, "ride", &[(zoom, mid - 1, mid - 1), (2, 0, 0)]);
        insert(2, "walk", &[(zoom, mid, mid)]);

        let bounds = |body: &serde_json::Value| {
            ["west", "south", "east", "north"].map(|side| body[side].as_f64().unwrap())
        };
        let tile = 360.0 / f64::from(1u32 << zoom);
        let close = |a: f64, b: f64| (a - b).abs() < tile / 100.0;

        let (_, body) = get_json(&router, "/api/activity-bounds").await;
        let [west, south, east, north] = bounds(&body);
        assert!(close(west, -tile) && close(east, tile), "{body}");
        // This near the equator a tile is as tall as it is wide.
        assert!(close(south, -tile) && close(north, tile), "{body}");

        let (_, body) = get_json(&router, "/api/activity-bounds?filter=kind%20%3D%20walk").await;
        let [west, south, east, north] = bounds(&body);
        assert!(close(west, 0.0) && close(east, tile), "{body}");
        assert!(close(south, -tile) && close(north, 0.0), "{body}");

        let (_, body) = get_json(&router, "/api/activity-bounds?filter=kind%20%3D%20swim").await;
        assert_eq!(body, serde_json::Value::Null);

        let (status, _) = get_json(&router, "/api/activity-bounds?filter=%28").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    /// Only `/upload` takes a large body.
    #[tokio::test]
    async fn test_body_limit_is_for_uploads_alone() {
        let router = Config {
            cors: false,
            write_access: WriteAccess::Open,
            routes: RouteConfig {
                tiles: true,
                upload: true,
                render: false,
                fetch: false,
                inspect: false,
            },
        }
        .build_router(Database::memory().unwrap())
        .unwrap();

        // Over axum's own limit of 2 MB, and under the one for uploads.
        let padding = " ".repeat(3 * 1024 * 1024);
        let send = async |method: &str, uri: &str, kind: &str, body: String| {
            let request = axum::http::Request::builder()
                .method(method)
                .uri(uri)
                .header(header::CONTENT_TYPE, kind)
                .body(Body::from(body))
                .unwrap();
            router.clone().oneshot(request).await.unwrap().status()
        };

        let status = send("PUT", "/api/layers", "application/json", padding.clone()).await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);

        let form = |padding: &str| {
            format!(
                "--x\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.gpx\"\r\n\r\n\
                 <gpx>{padding}</gpx>\r\n--x--\r\n"
            )
        };
        let kind = "multipart/form-data; boundary=x";
        let status = send("POST", "/upload", kind, form(&padding)).await;
        assert_ne!(status, StatusCode::PAYLOAD_TOO_LARGE);
        let status = send("POST", "/upload", kind, form(&padding.repeat(6))).await;
        assert!(status.is_client_error(), "{status}");
    }

    #[tokio::test]
    async fn test_activity_dates() {
        let db = Database::memory().expect("db create");
        let conn = db.connection().expect("db connection");
        let router = tiles_router(db);

        // No activities, so no dates.
        let (status, body) = get_json(&router, "/api/activity-dates").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, serde_json::Value::Null);

        let insert = |file: &str, start: Option<time::OffsetDateTime>| {
            conn.execute(
                "INSERT INTO activities (file, start_time) VALUES (?, ?)",
                rusqlite::params![file, start],
            )
            .unwrap();
        };

        // An activity with no start time doesn't make a range either.
        insert("undated", None);
        let (_, body) = get_json(&router, "/api/activity-dates").await;
        assert_eq!(body, serde_json::Value::Null);

        insert(
            "only",
            Some(time::macros::datetime!(2021-06-01 23:59:59 UTC)),
        );
        let (_, body) = get_json(&router, "/api/activity-dates").await;
        assert_eq!(
            body,
            serde_json::json!({ "first": "2021-06-01T23:59:59Z", "last": "2021-06-01T23:59:59Z" })
        );

        insert(
            "early",
            Some(time::macros::datetime!(2019-01-02 00:00:00 UTC)),
        );
        insert(
            "late",
            Some(time::macros::datetime!(2024-12-31 12:00:00 UTC)),
        );
        let (_, body) = get_json(&router, "/api/activity-dates").await;
        assert_eq!(
            body,
            serde_json::json!({ "first": "2019-01-02T00:00:00Z", "last": "2024-12-31T12:00:00Z" })
        );

        // The range is what the date filters can select: `after` the first
        // date and `before` the day following the last has everything dated.
        let count = |query: &'static str| {
            let router = router.clone();
            async move {
                let request = axum::http::Request::builder()
                    .uri(format!("/api/activity-count?{query}"))
                    .body(Body::empty())
                    .unwrap();
                let response = router.oneshot(request).await.unwrap();
                let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                    .await
                    .unwrap();
                String::from_utf8(body.to_vec()).unwrap()
            }
        };
        assert_eq!(count("after=2019-01-02&before=2025-01-01").await, "3");
        assert_eq!(count("before=2024-12-31").await, "2");

        // A time with an offset, as the page sends for a day where it is
        assert_eq!(count("before=2024-12-31T07:00:00-05:00").await, "2");
        assert_eq!(count("before=2024-12-31T07:00:01-05:00").await, "3");
        assert_eq!(count("after=2021-06-01T23:59:59Z").await, "2");
        assert_eq!(count("after=2021-06-02T00:00:00%2B00:00").await, "1");
        assert_eq!(
            count("after=2021-06-02T01:00:00%2B01:00&before=2025-01-01").await,
            "1"
        );
    }

    #[tokio::test]
    async fn test_slow_answers_are_kept_until_the_database_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.sqlite3");
        let db = Database::new(&path).unwrap();
        let router = tiles_router(db);

        // Another connection, as an import or another request would use.
        let conn = rusqlite::Connection::open(&path).unwrap();
        let insert = |file: &str, day: u8| {
            conn.execute(
                "INSERT INTO activities (file, start_time, properties) VALUES (?, ?, jsonb(?))",
                rusqlite::params![
                    file,
                    time::macros::datetime!(2021-06-01 12:00 UTC)
                        .replace_day(day)
                        .unwrap(),
                    serde_json::json!({ "activity_type": file }).to_string()
                ],
            )
            .unwrap();
        };

        insert("first", 1);
        for _ in 0..2 {
            let (_, body) = get_json(&router, "/api/property-summary").await;
            assert_eq!(body["activity_type"]["distinct"], 1);
            let (_, body) = get_json(&router, "/api/activity-dates").await;
            assert_eq!(body["last"], "2021-06-01T12:00:00Z");
        }

        // What's kept is dropped at the first change, whoever makes it.
        insert("second", 2);
        let (_, body) = get_json(&router, "/api/property-summary").await;
        assert_eq!(body["activity_type"]["distinct"], 2);
        let (_, body) = get_json(&router, "/api/activity-dates").await;
        assert_eq!(body["last"], "2021-06-02T12:00:00Z");

        // The page is given the same answers.
        let page = |router: Router| async move {
            let request = axum::http::Request::builder()
                .uri("/")
                .body(Body::empty())
                .unwrap();
            let response = router.oneshot(request).await.unwrap();
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            String::from_utf8(body.to_vec()).unwrap()
        };
        assert!(
            page(router.clone())
                .await
                .contains("\"last\":\"2021-06-02T12:00:00Z\"")
        );
        insert("third", 3);
        let html = page(router.clone()).await;
        assert!(html.contains("\"last\":\"2021-06-03T12:00:00Z\""));
        assert!(html.contains("\"activity_type\":{\"count\":3"), "{html}");
    }

    #[test]
    fn test_slow_answer_is_not_worked_out_at_every_change() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.sqlite3");
        let db = Database::new(&path).unwrap();
        let conn = rusqlite::Connection::open(&path).unwrap();
        let change = |file: &str| {
            conn.execute("INSERT INTO activities (file) VALUES (?)", [file])
                .unwrap();
        };
        let answer = |kept: &Kept, text: &str, takes: Duration| {
            let answer = kept.get(&db, || {
                std::thread::sleep(takes);
                Ok(text.to_owned())
            });
            answer.unwrap().to_string()
        };

        // A quick answer is worked out again as soon as anything changes.
        let quick = Kept::default();
        assert_eq!(answer(&quick, "one", Duration::ZERO), "one");
        assert_eq!(answer(&quick, "two", Duration::ZERO), "one");
        change("a");
        assert_eq!(answer(&quick, "three", Duration::ZERO), "three");

        // A slow one is kept for a while even so.
        let slow = Kept::default();
        assert_eq!(answer(&slow, "one", SLOW_ANSWER), "one");
        change("b");
        assert_eq!(answer(&slow, "two", Duration::ZERO), "one");
    }

    #[tokio::test]
    async fn test_property_summary() {
        let db = Database::memory().expect("db create");
        let conn = db.connection().expect("db connection");
        let router = tiles_router(db);

        let (status, body) = get_json(&router, "/api/property-summary").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, serde_json::json!({}));

        let insert = |file: String, properties: serde_json::Value| {
            conn.execute(
                "INSERT INTO activities (file, properties) VALUES (?, jsonb(?))",
                rusqlite::params![file, properties.to_string()],
            )
            .unwrap();
        };
        for i in 0..4 {
            insert(
                format!("ride-{i}"),
                serde_json::json!({
                    "activity_type": "cycling",
                    "total_distance": 10.5 + f64::from(i),
                    "commute": i % 2 == 0,
                    "ignored": null,
                    "nested": { "a": 1 },
                }),
            );
        }
        insert(
            "walk".to_string(),
            serde_json::json!({ "activity_type": "walking", "total_distance": -2, "mixed": 7 }),
        );
        insert(
            "odd".to_string(),
            serde_json::json!({ "mixed": "seven", "<b>key</b>": "</script>" }),
        );
        for i in 0..SUMMARY_VALUES + 3 {
            insert(
                format!("many-{i}"),
                serde_json::json!({ "many": format!("v{i}") }),
            );
        }

        let (status, body) = get_json(&router, "/api/property-summary").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body["activity_type"],
            serde_json::json!({
                "values": [
                    { "value": "cycling", "count": 4 },
                    { "value": "walking", "count": 1 },
                ],
                "distinct": 2,
            })
        );
        assert_eq!(
            body["total_distance"],
            serde_json::json!({ "values": [], "distinct": 0, "min": -2.0, "max": 13.5 })
        );
        assert_eq!(
            body["commute"],
            serde_json::json!({
                "values": [
                    { "value": false, "count": 2 },
                    { "value": true, "count": 2 },
                ],
                "distinct": 2,
            })
        );
        // A property with both text and numbers has both parts.
        assert_eq!(
            body["mixed"],
            serde_json::json!({
                "values": [{ "value": "seven", "count": 1 }],
                "distinct": 1,
                "min": 7.0,
                "max": 7.0,
            })
        );
        assert_eq!(
            body["many"]["values"].as_array().unwrap().len(),
            SUMMARY_VALUES
        );
        assert_eq!(body["many"]["distinct"], SUMMARY_VALUES + 3);
        assert_eq!(body["<b>key</b>"]["values"][0]["value"], "</script>");
        // Nulls, objects, and arrays can't be filtered on.
        assert_eq!(body.get("ignored"), None);
        assert_eq!(body.get("nested"), None);
    }

    fn upload_router(db: Database) -> Router {
        Config {
            cors: false,
            write_access: WriteAccess::Open,
            routes: RouteConfig {
                tiles: true,
                upload: true,
                render: false,
                fetch: false,
                inspect: false,
            },
        }
        .build_router(db)
        .unwrap()
    }

    fn gpx(tracks: &[u32]) -> String {
        let mut xml = String::from("<gpx>");
        for seed in tracks {
            xml.push_str("<trk><trkseg>");
            for i in 0..10 {
                let lat = 52.5 + f64::from(*seed) * 0.01 + f64::from(i) * 0.0003;
                xml.push_str(&format!("<trkpt lat=\"{lat}\" lon=\"13.4\"></trkpt>"));
            }
            xml.push_str("</trkseg></trk>");
        }
        xml.push_str("</gpx>");
        xml
    }

    async fn upload(router: &Router, file_name: &str, content: &str) -> (StatusCode, String) {
        let body = format!(
            "--XX\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{file_name}\"\r\n\
             Content-Type: application/octet-stream\r\n\r\n{content}\r\n--XX--\r\n"
        );
        let request = axum::http::Request::builder()
            .method(Method::POST)
            .uri("/upload")
            .header(header::CONTENT_TYPE, "multipart/form-data; boundary=XX")
            .body(Body::from(body))
            .unwrap();

        let response = router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, String::from_utf8(bytes.to_vec()).unwrap())
    }

    #[tokio::test]
    async fn test_upload_of_a_duplicate() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.sqlite3");
        let router = upload_router(Database::new(&path).unwrap());
        let db = Database::open(&path).unwrap();

        let files = || -> Vec<String> {
            let conn = db.connection().unwrap();
            let mut stmt = conn
                .prepare("SELECT file FROM activities ORDER BY file")
                .unwrap();
            stmt.query_map([], |r| r.get(0))
                .unwrap()
                .map(|r| r.unwrap())
                .collect()
        };
        let duplicates = || db.duplicate_info().unwrap();
        let ok = |message: &str| (StatusCode::OK, message.to_owned());

        assert_eq!(
            upload(&router, "a.gpx", &gpx(&[1])).await,
            ok("activity added")
        );

        // The same name again replaces it, as it always has.
        assert_eq!(
            upload(&router, "a.gpx", &gpx(&[1])).await,
            ok("activity added")
        );
        assert_eq!(files(), ["upload:a.gpx"]);
        assert!(duplicates().is_empty());

        // The same activity under another name is fine by the client, but
        // isn't stored.
        assert_eq!(
            upload(&router, "b.gpx", &gpx(&[1])).await,
            ok("duplicate activity, not added")
        );
        assert_eq!(files(), ["upload:a.gpx"]);
        let dups = duplicates();
        assert_eq!(dups.len(), 1);
        assert_eq!(dups[0].file_name, "upload:b.gpx");
        assert_eq!(dups[0].duplicate_of, "upload:a.gpx");
        assert_eq!(dups[0].kind, "exact");

        // A file with something new in it counts as added.
        assert_eq!(
            upload(&router, "c.gpx", &gpx(&[1, 2])).await,
            ok("activity added")
        );
        assert_eq!(files(), ["upload:a.gpx", "upload:c.gpx#2"]);
        assert_eq!(duplicates().len(), 2);

        // A file with nothing readable is still an error.
        assert_eq!(
            upload(&router, "d.gpx", "<gpx></gpx>").await.0,
            StatusCode::UNPROCESSABLE_ENTITY
        );
    }

    #[tokio::test]
    async fn test_uploads_with_the_same_name() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.sqlite3");
        let router = upload_router(Database::new(&path).unwrap());
        let db = Database::open(&path).unwrap();

        // One activity per (place, day)
        let ride = |tracks: &[(u32, u32)]| {
            let mut xml = String::from("<gpx>");
            for (seed, day) in tracks {
                xml.push_str("<trk><trkseg>");
                for i in 0..10 {
                    let lat = 52.5 + f64::from(*seed) * 0.01 + f64::from(i) * 0.0003;
                    xml.push_str(&format!(
                        "<trkpt lat=\"{lat}\" lon=\"13.4\">\
                         <time>2024-03-{day:02}T10:00:{i:02}Z</time></trkpt>"
                    ));
                }
                xml.push_str("</trkseg></trk>");
            }
            xml + "</gpx>"
        };
        let files = || -> Vec<String> {
            let mut files: Vec<_> = db
                .activity_info(&ActivityFilter::default())
                .unwrap()
                .into_iter()
                .map(|info| serde_json::to_value(info).unwrap()["file_name"].clone())
                .map(|name| name.as_str().unwrap().to_owned())
                .collect();
            files.sort();
            files
        };
        let send = async |name: &str, content: String| {
            let (status, message) = upload(&router, name, &content).await;
            assert_eq!(status, StatusCode::OK, "{message}");
            message
        };

        // Another ride with the same name is kept beside the first
        send("ride.gpx", ride(&[(1, 1)])).await;
        send("ride.gpx", ride(&[(2, 2)])).await;
        send("ride.gpx", ride(&[(3, 3)])).await;
        let three = [
            "upload:ride.gpx",
            "upload:ride.gpx (2)",
            "upload:ride.gpx (3)",
        ];
        assert_eq!(files(), three);

        // The same ride again, edited or not, replaces its own copy
        assert_eq!(send("ride.gpx", ride(&[(2, 2)])).await, "activity added");
        send("ride.gpx", ride(&[(5, 2)])).await;
        assert_eq!(files(), three);

        // A file with several is the same one if any of them is, and loses the
        // ones it no longer has
        send("all.gpx", ride(&[(10, 10), (11, 11), (12, 12)])).await;
        assert_eq!(files().len(), 6);
        send("all.gpx", ride(&[(11, 11), (12, 12)])).await;
        assert_eq!(files()[..2], ["upload:all.gpx", "upload:all.gpx#2"]);
        assert_eq!(files().len(), 5);

        // Without times, only the same points are the same activity
        send("route.gpx", gpx(&[20])).await;
        send("route.gpx", gpx(&[20])).await;
        send("route.gpx", gpx(&[21])).await;
        assert_eq!(files()[5..], ["upload:route.gpx", "upload:route.gpx (2)"]);

        // At the same moment
        let same_time: Vec<_> = (0..6)
            .map(|n| {
                let (router, content) = (router.clone(), ride(&[(30 + n, 20 + n)]));
                tokio::spawn(async move { upload(&router, "now.gpx", &content).await.0 })
            })
            .collect();
        for upload in same_time {
            assert_eq!(upload.await.unwrap(), StatusCode::OK);
        }
        let now = files().iter().filter(|f| f.contains("now.gpx")).count();
        assert_eq!(now, 6);
    }

    #[tokio::test]
    async fn test_upload_keeps_a_virtual_activity() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.sqlite3");
        let router = upload_router(Database::new(&path).unwrap());
        let db = Database::open(&path).unwrap();

        let content =
            std::fs::read_to_string("tests/fixtures/activities/virtual/virtual_ride.gpx").unwrap();
        assert_eq!(
            upload(&router, "zwift.gpx", &content).await,
            (StatusCode::OK, "activity added".to_owned())
        );
        let (ty, is_virtual): (String, bool) = db
            .connection()
            .unwrap()
            .query_row(
                "SELECT properties ->> 'activity_type', properties ->> 'virtual' \
                 FROM activities WHERE file = 'upload:zwift.gpx'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((ty.as_str(), is_virtual), ("cycling", true));
    }

    #[tokio::test]
    async fn test_upload_with_fewer_tracks_removes_the_old_ones() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.sqlite3");
        let router = upload_router(Database::new(&path).unwrap());
        let db = Database::open(&path).unwrap();

        let files = || -> Vec<String> {
            let conn = db.connection().unwrap();
            let mut stmt = conn
                .prepare("SELECT file FROM activities ORDER BY file")
                .unwrap();
            stmt.query_map([], |r| r.get(0))
                .unwrap()
                .map(|r| r.unwrap())
                .collect()
        };
        let tile_rows = || -> usize {
            let conn = db.connection().unwrap();
            conn.query_row(
                "SELECT count(*) FROM activity_tiles \
                 WHERE activity_id NOT IN (SELECT id FROM activities)",
                [],
                |r| r.get(0),
            )
            .unwrap()
        };

        // Another file whose name starts the same way must be left alone.
        upload(&router, "a.gpx.gpx", &gpx(&[8, 9])).await;
        upload(&router, "a.gpx", &gpx(&[1, 2, 3, 1])).await;
        assert_eq!(
            files(),
            [
                "upload:a.gpx",
                "upload:a.gpx#2",
                "upload:a.gpx#3",
                "upload:a.gpx.gpx",
                "upload:a.gpx.gpx#2",
            ]
        );
        assert_eq!(db.duplicate_info().unwrap().len(), 1);

        // Two tracks now: the third goes, and so does the note that the
        // fourth was a duplicate.
        upload(&router, "a.gpx", &gpx(&[3, 5])).await;
        assert_eq!(
            files(),
            [
                "upload:a.gpx",
                "upload:a.gpx#2",
                "upload:a.gpx.gpx",
                "upload:a.gpx.gpx#2",
            ]
        );
        assert!(db.duplicate_info().unwrap().is_empty());

        upload(&router, "a.gpx", &gpx(&[5])).await;
        assert_eq!(
            files(),
            ["upload:a.gpx", "upload:a.gpx.gpx", "upload:a.gpx.gpx#2"]
        );
        assert_eq!(tile_rows(), 0, "no tile rows left without an activity");
    }

    #[tokio::test]
    async fn test_upload_leaves_the_worker_thread_free() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::new(&dir.path().join("test.sqlite3")).unwrap();
        let router = upload_router(db);

        // This test's runtime has one thread, so the two requests take turns
        // on it. The upload is given the first turn. If it reads and stores
        // the file there, it's finished before the other request is looked
        // at. If it hands that work off, the other request is answered first.
        let order = std::sync::Mutex::new(vec![]);
        let content = gpx(&[1]);
        let upload = async {
            let (status, _) = upload(&router, "a.gpx", &content).await;
            order.lock().unwrap().push("upload");
            status
        };
        let other = async {
            let request = axum::http::Request::builder()
                .uri("/static/style.css")
                .body(Body::empty())
                .unwrap();
            let status = router.clone().oneshot(request).await.unwrap().status();
            order.lock().unwrap().push("other");
            status
        };

        let (upload_status, other_status) = tokio::join!(upload, other);
        assert_eq!(upload_status, StatusCode::OK);
        assert_eq!(other_status, StatusCode::OK);
        assert_eq!(*order.lock().unwrap(), ["other", "upload"]);
    }

    #[tokio::test]
    async fn test_upload_with_an_emptied_track_removes_the_old_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.sqlite3");
        let router = upload_router(Database::new(&path).unwrap());
        let db = Database::open(&path).unwrap();

        let files = || -> Vec<String> {
            let conn = db.connection().unwrap();
            let mut stmt = conn
                .prepare("SELECT file FROM activities ORDER BY file")
                .unwrap();
            stmt.query_map([], |r| r.get(0))
                .unwrap()
                .map(|r| r.unwrap())
                .collect()
        };

        upload(&router, "a.gpx", &gpx(&[1, 2, 3])).await;
        assert_eq!(
            files(),
            ["upload:a.gpx", "upload:a.gpx#2", "upload:a.gpx#3"]
        );

        // The same three tracks, but the first two have no points now. The
        // file has nothing for those keys any more, so neither does the
        // database. Track 3 keeps its key.
        let third = gpx(&[3]);
        let emptied = third.replacen(
            "<gpx>",
            "<gpx><trk><trkseg></trkseg></trk><trk><trkseg></trkseg></trk>",
            1,
        );
        let (status, _) = upload(&router, "a.gpx", &emptied).await;
        assert_eq!(status, StatusCode::OK, "{emptied}");
        assert_eq!(files(), ["upload:a.gpx#3"]);

        let orphans: usize = db
            .connection()
            .unwrap()
            .query_row(
                "SELECT count(*) FROM activity_tiles \
                 WHERE activity_id NOT IN (SELECT id FROM activities)",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(orphans, 0, "no tile rows left without an activity");
    }

    #[tokio::test]
    async fn test_upload_malformed() {
        let router: Router = Config {
            cors: false,
            write_access: WriteAccess::Open,
            routes: RouteConfig {
                tiles: false,
                upload: true,
                render: false,
                fetch: false,
                inspect: false,
            },
        }
        .build_router(Database::memory().expect("db create"))
        .unwrap();

        let oversized_file = format!(
            "--XX\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.gpx\"\r\n\r\n{}\r\n--XX--\r\n",
            "x".repeat(16 * 1024 * 1024)
        );
        let cases = [
            (
                "--XX\r\nContent-Disposition: form-data; name=\"other\"\r\n\r\nx\r\n--XX--\r\n".to_string(),
                StatusCode::BAD_REQUEST,
            ),
            (
                "--XX\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.gpx\"\r\n\r\npartial".to_string(),
                StatusCode::BAD_REQUEST,
            ),
            (oversized_file, StatusCode::PAYLOAD_TOO_LARGE),
        ];

        for (body, expected_status) in cases {
            let request = axum::http::Request::builder()
                .method("POST")
                .uri("/upload")
                .header(header::CONTENT_TYPE, "multipart/form-data; boundary=XX")
                .body(Body::from(body))
                .expect("upload request");

            let response = router.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), expected_status);
        }
    }
}

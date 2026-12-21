// No `unsafe` in this crate, and the compiler holds it to that.
#![forbid(unsafe_code)]

use std::fmt::{Debug, Display};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::ops::RangeBounds;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use anyhow::{Context, Result, anyhow};
use clap::{Args, Parser, Subcommand};
use time::OffsetDateTime;

use induction::activity::{ImportOptions, PropertySource};

use induction::db::{ActivityFilter, Database, parse_fetch_lookback};
use induction::export::ExportOptions;
use induction::external::garmin::{GarminAuth, GarminClient};
use induction::external::intervals_icu::{IntervalsIcuAuth, IntervalsIcuClient};
use induction::external::ridewithgps::{RideWithGpsAuth, RideWithGpsClient};
use induction::filter::PropertyFilter;
use induction::raster::{LinearGradient, ORANGE, PresetTheme, RUST};
use induction::tile::WebMercatorViewport;
use induction::tile::{LonLat, Tile};
use induction::viewer::Viewer;

pub use induction::*;

/// Largest width or height, in pixels, of an image from `tile` or `render`.
const MAX_RENDER_SIZE: u32 = 1 << 16;

#[derive(Subcommand)]
enum Commands {
    /// Query information about activities currently stored in the database.
    Activities(ActivitiesCmdArgs),

    /// Import activities from GPX, TCX, and FIT files.
    ///
    /// Importing the same directory again brings the database up to date
    /// with it: new files are imported, changed files are read again, and
    /// unchanged files are skipped. `--prune` also removes the activities
    /// whose files are gone.
    Import(ImportCmdArgs),

    /// Render a single XYZ tile as a PNG.
    Tile(TileCmdArgs),

    /// Render an arbitrary region, defined by a bounding box.
    Render(RenderCmdArgs),

    /// Export the heatmap as a PMTiles archive of raster tiles.
    ///
    /// The archive is a single static file which can be hosted anywhere or
    /// opened by PMTiles-aware map viewers, without running a tile server.
    Export(ExportCmdArgs),

    /// Start the web server: the map UI and XYZ raster tiles.
    Serve(ServeCmdArgs),

    /// Fetch new activities from an external service into the database.
    Fetch(FetchCmdArgs),

    /// Add or remove areas to hide from rendered heatmaps.
    Mask(MaskCmdArgs),

    /// List and change the shared layers of the web page.
    ///
    /// These are the layers which `induction serve` shows to every visitor,
    /// as the page's layer list saves them. A running server sees a change
    /// at once, and a page which is open merges it at its next save.
    Layers(LayersCmdArgs),

    /// Show and change the settings stored in the database.
    ///
    /// These are the `config` table: zoom_levels, tile_extent, trim_dist,
    /// fuzzy_duplicates, fetch_cutoff, and activity_masks. A running
    /// `induction serve` uses a change at once, with no restart.
    Config(ConfigCmdArgs),

    /// Write the manual pages (man pages) to a directory.
    ///
    /// One page for `induction`, and one for each command and subcommand
    /// (eg: `induction-import.1`, `induction-mask-add.1`). They are made
    /// from the same text as `--help`. Read one with `man ./induction.1`,
    /// or copy them to a directory on your `MANPATH` (eg:
    /// `~/.local/share/man/man1`).
    Man {
        /// Directory to write the pages to. It is made if it's missing.
        dir: PathBuf,
    },
}

#[derive(Args)]
struct ActivitiesCmdArgs {
    /// Select activities which started before this date (YYYY-MM-DD, UTC).
    /// The date itself is left out. A time with an offset is taken as well
    /// (2026-12-20T00:00:00-05:00), for days somewhere other than UTC.
    #[arg(short, long, value_name = "DATE", value_parser = date::try_parse_time)]
    before: Option<OffsetDateTime>,

    /// Select activities which started on or after this date (YYYY-MM-DD,
    /// UTC), or this time (2026-12-20T00:00:00-05:00).
    #[arg(short, long, value_name = "DATE", value_parser = date::try_parse_time)]
    after: Option<OffsetDateTime>,

    /// Filter activities by arbitrary metadata properties.
    ///
    /// Examples:
    ///   activity_type in [cycling, gravel_cycling]
    ///   elevation_gain > 1000 || total_distance > 200km
    ///   elapsed_time > 3600 && has? avg_heart_rate
    #[arg(short = 'f', long = "filter", verbatim_doc_comment)]
    filter: Option<PropertyFilter>,

    /// Print count of matching activities rather than printing them out.
    #[arg(short = 'c', long = "count", default_value = "false")]
    print_count: bool,

    /// List what was skipped at import as a duplicate, rather than activities.
    ///
    /// One JSON object per line: the name which was skipped, how it was
    /// matched (`exact` or `fuzzy`), and the name, title, and start time
    /// of the activity which was kept. Filters do not apply; `--count`
    /// prints the count instead.
    #[arg(long, default_value = "false")]
    duplicates: bool,
}

#[derive(Args)]
struct ImportCmdArgs {
    /// Path to activity data.
    ///
    /// Can also pass a path to a single file.
    ///
    /// Importing the same path again brings the database up to date with
    /// it. New files are imported. A file which has changed since it was
    /// imported is read again, and replaces what was stored for it. A file
    /// which hasn't changed is skipped without being read. Activities from
    /// files which are gone stay, unless `--prune` is given.
    path: PathBuf,

    /// Remove all existing activity data before importing.
    ///
    /// This removes every stored activity, including those from uploads,
    /// Garmin Connect, intervals.icu, and Ride with GPS (which this import
    /// doesn't bring back). If PATH is missing or has no activity files in
    /// it, nothing is removed and the import fails.
    #[arg(long, default_value = "false")]
    reset: bool,

    /// Cut the start and end of each activity, up to this distance (meters).
    ///
    /// A later pass by the same place isn't cut. Use a mask for that.
    ///
    /// The distance is stored, and applies to later imports, uploads, and
    /// fetches. It's applied as a file is read, so files which are already
    /// imported and haven't changed keep the trim they were read with.
    /// `--reset` reads everything again.
    #[arg(short, long, value_name = "METERS", value_parser = clamped(0.0..))]
    trim: Option<f64>,

    /// Path to a CSV with additional activity metadata.
    ///
    /// The `filename` column contains paths (relative to the CSV file)
    /// which will assign properties to each parsed activity.
    ///
    /// A file which is already imported is read again if its row has
    /// changed, and gets exactly the properties of the new row. If its row
    /// is gone from the CSV, it loses the properties the row gave it.
    /// Without `--join`, every imported file keeps the row it has.
    #[arg(long, value_name = "CSV")]
    join: Option<PathBuf>,

    /// Set the activity type of every activity imported in this run.
    ///
    /// This overrides the type found in the files, which is kept in the
    /// `source_activity_type` property. A `--join` CSV row with its own
    /// `activity_type` wins over this. Known spellings are stored under
    /// their standard name (`Ride` as `cycling`), anything else as given.
    ///
    /// Files which are already imported and haven't changed are skipped,
    /// and their activities keep the type they have.
    #[arg(long, value_name = "TYPE", value_parser = parse_activity_type)]
    activity_type: Option<String>,

    /// Skip activities which are the same recording, even if not point for
    /// point (on by default).
    ///
    /// Catches copies whose points differ slightly (eg: a FIT file and a GPX
    /// export made from it, or a ride which is in an export and is fetched
    /// too). Turn it off with `--fuzzy-duplicates=false`.
    ///
    /// Two activities match if they start and end at the same second and
    /// place, are the same length, and pass through the same places. So
    /// two devices which recorded the same ride from start to finish match
    /// too, and only one is kept. Exact copies are always skipped, with or
    /// without this.
    ///
    /// Like `--trim`, the choice is stored, and applies to later imports,
    /// uploads, and fetches.
    #[arg(
        long,
        value_name = "BOOL",
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "true"
    )]
    fuzzy_duplicates: Option<bool>,

    /// Skip virtual and indoor activities rather than importing them.
    ///
    /// Without this they're imported with the property `virtual: true`, so
    /// a filter can select them (`virtual = true`) or leave them out
    /// (`virtual != true`). Activities which this skipped are imported by
    /// the next run without it.
    #[arg(long)]
    skip_virtual: bool,

    /// Also remove the activities which were imported from files under
    /// PATH that no longer exist.
    ///
    /// Only activities which came from files under PATH are removed.
    /// Uploads, and activities from Garmin, intervals.icu, and Ride with GPS,
    /// are left alone. Each removed activity is logged.
    ///
    /// Nothing is removed, and the import fails, if PATH is missing or
    /// has no activity files in it (eg: a disk which isn't mounted).
    #[arg(long, default_value = "false")]
    prune: bool,

    /// Show how far the import is while it runs, on stderr.
    ///
    /// The files to read are counted first. Then the line shows how many
    /// are read, the activities imported and the failures so far, the time
    /// taken, and an estimate of the time left. On a terminal, the line is
    /// updated in place. Otherwise, a line is printed every 10 seconds.
    #[arg(long, default_value = "false")]
    progress: bool,
}

fn parse_activity_type(value: &str) -> Result<String, String> {
    match value.trim() {
        "" => Err("activity type can't be empty".to_owned()),
        ty => Ok(ty.to_owned()),
    }
}

#[derive(Args)]
struct TileCmdArgs {
    /// Tile to render, in "z/x/y" format.
    zxy: Tile,

    /// Select activities which started before this date (YYYY-MM-DD, UTC).
    /// The date itself is left out. A time with an offset is taken as well
    /// (2026-12-20T00:00:00-05:00), for days somewhere other than UTC.
    #[arg(short, long, value_name = "DATE", value_parser = date::try_parse_time)]
    before: Option<OffsetDateTime>,

    /// Select activities which started on or after this date (YYYY-MM-DD,
    /// UTC), or this time (2026-12-20T00:00:00-05:00).
    #[arg(short, long, value_name = "DATE", value_parser = date::try_parse_time)]
    after: Option<OffsetDateTime>,

    /// Filter activities by arbitrary metadata properties.
    ///
    /// Examples:
    ///   activity_type in [cycling, gravel_cycling]
    ///   elevation_gain > 1000 || total_distance > 200km
    ///   elapsed_time > 3600 && has? avg_heart_rate
    #[arg(short, long, verbatim_doc_comment)]
    filter: Option<PropertyFilter>,

    /// Draw one of the shared layers, by its id (`induction layers list`
    /// shows them): its filter and its color.
    ///
    /// --gradient still picks another color. --before and --after narrow it
    /// further, as the dates on the web page do.
    #[arg(short, long, value_name = "ID", conflicts_with = "filter")]
    layer: Option<String>,

    /// Color gradient to use for heatmap.
    ///
    /// Either the name of a preset (such as `orange` or `ink`), or a
    /// string of threshold values and colors, separated by `;`. Colors may be
    /// written as `RGB`, `RRGGBB`, or `RRGGBBAA`. The default is the
    /// `--layer`'s color, or `orange`.
    ///
    /// For example: `0:001122;25:789;50:334455;75:ffffff33`
    #[arg(short, long, value_parser = parse_gradient_or_preset)]
    gradient: Option<PickedGradient>,

    /// Width of output image in pixels (a power of two, and no more than the
    /// stored tile_extent, 2048 by default).
    #[arg(short, long, value_name = "PIXELS", default_value = "1024", value_parser = clamped(1u32..=MAX_RENDER_SIZE))]
    width: u32,

    /// Path to output image.
    #[arg(short, long, value_name = "FILE", default_value = "tile.png")]
    output: PathBuf,
}

#[derive(Args)]
struct RenderCmdArgs {
    /// Coordinates in order of "west,south,east,north".
    ///
    /// Use a tool like https://boundingbox.klokantech.com/ to generate.
    #[arg(long = "bounds", value_name = "BOUNDS", allow_hyphen_values = true)]
    viewport: WebMercatorViewport,

    /// Width of output image in pixels.
    #[arg(short, long, value_name = "PIXELS", default_value = "2048", value_parser = clamped(1u32..=MAX_RENDER_SIZE))]
    width: u32,

    /// Height of output image in pixels. If unset, will be derived from aspect
    /// ratio of given bounds.
    #[arg(short = 'H', long, value_name = "PIXELS", value_parser = clamped(1u32..=MAX_RENDER_SIZE))]
    height: Option<u32>,

    /// Select activities which started before this date (YYYY-MM-DD, UTC).
    /// The date itself is left out. A time with an offset is taken as well
    /// (2026-12-20T00:00:00-05:00), for days somewhere other than UTC.
    #[arg(short, long, value_name = "DATE", value_parser = date::try_parse_time)]
    before: Option<OffsetDateTime>,

    /// Select activities which started on or after this date (YYYY-MM-DD,
    /// UTC), or this time (2026-12-20T00:00:00-05:00).
    #[arg(short, long, value_name = "DATE", value_parser = date::try_parse_time)]
    after: Option<OffsetDateTime>,

    /// Filter activities by arbitrary metadata properties.
    ///
    /// Examples:
    ///   activity_type in [cycling, gravel_cycling]
    ///   elevation_gain > 1000 || total_distance > 200km
    ///   elapsed_time > 3600 && has? avg_heart_rate
    #[arg(short = 'f', long = "filter", verbatim_doc_comment)]
    filter: Option<PropertyFilter>,

    /// Draw one of the shared layers, by its id (`induction layers list`
    /// shows them): its filter and its color.
    ///
    /// --gradient still picks another color. --before and --after narrow it
    /// further, as the dates on the web page do.
    #[arg(short, long, value_name = "ID", conflicts_with = "filter")]
    layer: Option<String>,

    /// Color gradient to use for heatmap.
    ///
    /// Either the name of a preset (such as `orange` or `ink`), or a
    /// string of threshold values and colors, separated by `;`. Colors may be
    /// written as `RGB`, `RRGGBB`, or `RRGGBBAA`. The default is the
    /// `--layer`'s color, or `orange`.
    ///
    /// For example: `0:001122;25:789;50:334455;75:ffffff33`
    #[arg(short, long, value_parser = parse_gradient_or_preset)]
    gradient: Option<PickedGradient>,

    /// Path to output image.
    #[arg(short, long, value_name = "FILE", default_value = "induction.png")]
    output: PathBuf,
}

#[derive(Args)]
struct ExportCmdArgs {
    /// Path to output PMTiles archive.
    output: PathBuf,

    /// Lowest zoom level to export.
    #[arg(long, value_name = "ZOOM", default_value = "0")]
    min_zoom: u8,

    /// Highest zoom level to export. Defaults to the highest zoom level
    /// stored in the database.
    #[arg(long, value_name = "ZOOM")]
    max_zoom: Option<u8>,

    /// Only export tiles within these coordinates, in order of
    /// "west,south,east,north". Defaults to everything.
    #[arg(long = "bounds", value_name = "BOUNDS", allow_hyphen_values = true)]
    viewport: Option<WebMercatorViewport>,

    /// Width of each tile in pixels (256, 512, or 1024).
    #[arg(short = 's', long, value_name = "PIXELS", default_value = "512")]
    tile_size: u32,

    /// Select activities which started before this date (YYYY-MM-DD, UTC).
    /// The date itself is left out. A time with an offset is taken as well
    /// (2026-12-20T00:00:00-05:00), for days somewhere other than UTC.
    #[arg(short, long, value_name = "DATE", value_parser = date::try_parse_time)]
    before: Option<OffsetDateTime>,

    /// Select activities which started on or after this date (YYYY-MM-DD,
    /// UTC), or this time (2026-12-20T00:00:00-05:00).
    #[arg(short, long, value_name = "DATE", value_parser = date::try_parse_time)]
    after: Option<OffsetDateTime>,

    /// Filter activities by arbitrary metadata properties.
    ///
    /// Examples:
    ///   activity_type in [cycling, gravel_cycling]
    ///   elevation_gain > 1000 || total_distance > 200km
    ///   elapsed_time > 3600 && has? avg_heart_rate
    #[arg(short = 'f', long = "filter", verbatim_doc_comment)]
    filter: Option<PropertyFilter>,

    /// Export one of the shared layers, by its id (`induction layers list`
    /// shows them): its filter and its color, with its name as the default
    /// `--name`.
    ///
    /// --gradient still picks another color. --before and --after narrow it
    /// further, as the dates on the web page do.
    #[arg(short, long, value_name = "ID", conflicts_with = "filter")]
    layer: Option<String>,

    /// Color gradient to use for heatmap.
    ///
    /// Either the name of a preset (such as `orange` or `ink`), or a
    /// string of threshold values and colors, separated by `;`. Colors may be
    /// written as `RGB`, `RRGGBB`, or `RRGGBBAA`. The default is the
    /// `--layer`'s color, or `orange` (`rust` on a light `--basemap`).
    ///
    /// For example: `0:001122;25:789;50:334455;75:ffffff33`
    #[arg(short, long, value_parser = parse_gradient_or_preset)]
    gradient: Option<PickedGradient>,

    /// The basemap the --viewer page opens on. Whoever looks at the page
    /// can pick another.
    ///
    /// The colors are fixed in the tiles, and suit a dark map or a light
    /// one. Without this, it's `light` for a preset made for light maps
    /// (such as `ink`), and `dark` for anything else. The blank ones are a
    /// plain background, so the page asks no other server for anything.
    #[arg(long, value_enum, value_name = "BASEMAP")]
    basemap: Option<Basemap>,

    /// Title of the --viewer page, stored in the archive's metadata. The
    /// default is the name of the --layer, or "Heatmap".
    #[arg(long)]
    name: Option<String>,

    /// Text shown in the --viewer page's panel, stored in the archive's
    /// metadata.
    #[arg(long, value_name = "TEXT")]
    description: Option<String>,

    /// Credit for the heatmap itself, shown on the map and stored in the
    /// archive's metadata. The basemap's own credit is always shown.
    #[arg(long, value_name = "TEXT")]
    attribution: Option<String>,

    /// Also write a web page which shows the archive on a map.
    ///
    /// The page is written beside the archive, as index.html, viewer.css,
    /// viewer.js, basemap.js, and a folder named vendor. To share the
    /// heatmap, copy those and the archive to a web server which answers
    /// HTTP range requests. No induction server is needed.
    ///
    /// If a file with one of those names is already there and an earlier
    /// export didn't write it, nothing is exported and the file is left
    /// alone. Export to a directory of its own to avoid this.
    #[arg(long)]
    viewer: bool,
}

/// The address to listen on. `host` is an IP address, or a name such as
/// `localhost`.
fn listen_address(host: &str, port: u16) -> Result<std::net::SocketAddr> {
    use std::net::ToSocketAddrs;

    let host = host.trim_start_matches('[').trim_end_matches(']');
    (host, port)
        .to_socket_addrs()
        .ok()
        .and_then(|mut addrs| addrs.next())
        .ok_or_else(|| anyhow!("can't listen on host {host:?}: it isn't an IP address or a name which resolves to one"))
}

/// The value of a switch which is set by a variable. Set but empty is off.
/// Anything which is neither on nor off is refused, rather than guessed at.
fn switch(value: &str) -> Result<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "" | "0" | "false" | "no" | "off" => Ok(false),
        _ => Err(anyhow!("use 1 for on, or 0 for off")),
    }
}

/// A gradient, and which maps it was made for if it's a preset.
#[derive(Clone)]
struct PickedGradient {
    gradient: LinearGradient,
    theme: Option<PresetTheme>,
}

fn parse_gradient_or_preset(value: &str) -> Result<PickedGradient> {
    match raster::preset(value) {
        Some(preset) => Ok(PickedGradient {
            gradient: preset.gradient.clone(),
            theme: Some(preset.theme),
        }),
        None => LinearGradient::from_str(value)
            .map(|gradient| PickedGradient {
                gradient,
                theme: None,
            })
            .map_err(|err| anyhow!("{err}, and no preset has this name")),
    }
}

/// The basemaps the `export --viewer` page has. The names are the ones
/// `viewer.js` knows them by.
#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum Basemap {
    Dark,
    DarkNoLabels,
    DarkBlank,
    Fiord,
    Light,
    LightNoLabels,
    LightBlank,
    Bright,
}

impl Basemap {
    fn theme(self) -> PresetTheme {
        match self {
            Basemap::Dark | Basemap::DarkNoLabels | Basemap::DarkBlank | Basemap::Fiord => {
                PresetTheme::Dark
            }
            Basemap::Light | Basemap::LightNoLabels | Basemap::LightBlank | Basemap::Bright => {
                PresetTheme::Light
            }
        }
    }

    fn name(self) -> String {
        use clap::ValueEnum;
        self.to_possible_value()
            .expect("no basemap is skipped")
            .get_name()
            .to_owned()
    }
}

/// What to draw: from `--layer`, or from `--filter` and `--gradient`.
struct Drawn {
    filter: Option<PropertyFilter>,
    gradient: Option<PickedGradient>,
    /// The layer's name.
    name: Option<String>,
}

/// Looks up `--layer` among the shared layers. `--gradient` wins over the
/// layer's color. clap has already refused `--layer` with `--filter`.
fn drawn(
    db: &Database,
    layer: Option<String>,
    filter: Option<PropertyFilter>,
    gradient: Option<PickedGradient>,
) -> Result<Drawn> {
    let Some(id) = layer else {
        return Ok(Drawn {
            filter,
            gradient,
            name: None,
        });
    };

    let saved = induction::layers::load(db)?.layers;
    let layer = match &saved {
        Some(layers) => layers.iter().find(|layer| layer.id == id).cloned(),
        // Nothing was saved yet, and the page shows this one layer.
        None if id == "all" => Some(induction::layers::Layer {
            id: id.clone(),
            name: "All activities".into(),
            filter: None,
            color: None,
            gradient: None,
            shown: true,
        }),
        None => None,
    };
    let Some(layer) = layer else {
        anyhow::bail!(
            "--layer: no shared layer has the id '{id}'. `induction layers list` shows them"
        );
    };

    let filter = match layer.filter.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(text) => Some(
            PropertyFilter::from_str(text)
                .map_err(|err| anyhow!("--layer: the filter of '{id}' can't be read: {err}"))?,
        ),
    };
    let gradient = match (gradient, &layer.gradient, &layer.color) {
        (Some(given), ..) => Some(given),
        (None, Some(custom), _) => Some(PickedGradient {
            gradient: LinearGradient::from_str(custom)
                .map_err(|err| anyhow!("--layer: the gradient of '{id}' can't be read: {err}"))?,
            theme: None,
        }),
        (None, None, Some(color)) => Some(parse_gradient_or_preset(color).map_err(|_| {
            anyhow!("--layer: '{id}' has the color '{color}', which isn't a preset")
        })?),
        (None, None, None) => None,
    };

    Ok(Drawn {
        filter,
        gradient,
        name: Some(layer.name),
    })
}

#[derive(Args)]
struct ServeCmdArgs {
    /// Host to listen on. INDUCTION_HOST changes the default.
    #[arg(
        short = 'H',
        long,
        default_value_t = default_from_env("INDUCTION_HOST", "127.0.0.1").to_string_lossy().into_owned()
    )]
    host: String,

    /// Port to listen on.
    #[arg(short, long, default_value = "8080")]
    port: u16,

    /// Allow uploading new activities via `/upload` endpoint.
    ///
    /// Like every write, an upload needs write access. See `--write-access`.
    #[arg(long, env = "INDUCTION_UPLOAD", hide_env_values = true, value_parser = switch)]
    upload: bool,

    /// Allow exporting arbitrary viewports as images via `/render`
    /// endpoint.
    #[arg(long, env = "INDUCTION_RENDER", hide_env_values = true, value_parser = switch)]
    render: bool,

    /// Allow looking up activities near a point via `/api/activities/inspect`
    /// endpoint.
    #[arg(long, env = "INDUCTION_INSPECT", hide_env_values = true, value_parser = switch)]
    inspect: bool,

    /// Allow pulling new activities from configured external sources via
    /// `/fetch/{source}` endpoint.
    #[arg(long, env = "INDUCTION_FETCH", hide_env_values = true, value_parser = switch)]
    fetch: bool,

    /// Let pages of any website read from this server.
    ///
    /// Any site you visit can then read the heatmap, the activities'
    /// properties, and with --inspect their tracks, even if the server only
    /// listens on this computer.
    #[arg(long, default_value = "false")]
    cors: bool,

    /// Who may upload, fetch, and save layers through the web.
    ///
    /// Viewing is never gated. `open` is for a server behind a proxy which
    /// controls who gets in. It still refuses writes from a page on another
    /// site. `passphrase` won't start without INDUCTION_PASSPHRASE, and
    /// `open` won't start with it.
    #[arg(long, value_enum, value_name = "MODE", default_value_t = access::WriteAccessChoice::Auto)]
    write_access: access::WriteAccessChoice,
}

#[derive(Args)]
struct FetchCmdArgs {
    /// Number of days to look back for new activities, from 1 to 36500, or
    /// `all` for everything there is.
    ///
    /// Nothing from before the `fetch_cutoff` setting is fetched either way.
    #[arg(short, long, value_name = "DAYS", default_value = "30", global = true, value_parser = parse_fetch_lookback)]
    lookback: u32,

    #[command(subcommand)]
    source: FetchSource,
}

#[derive(Subcommand)]
enum FetchSource {
    /// Fetch new activities from intervals.icu.
    ///
    /// Requires the `INTERVALS_ICU_API_KEY` environment variable.
    IntervalsIcu,

    /// Fetch new activities from the Garmin Connect Personal API.
    ///
    /// Requires the `GARMIN_API_KEY` environment variable.
    Garmin,

    /// Fetch new activities (trips) from Ride with GPS.
    ///
    /// Requires the `RIDEWITHGPS_API_KEY` and `RIDEWITHGPS_AUTH_TOKEN`
    /// environment variables. `--lookback` goes by when a trip was added or
    /// changed there, not by when it was ridden.
    #[command(name = "ridewithgps")]
    RideWithGps,
}

#[derive(Args)]
struct MaskCmdArgs {
    #[command(subcommand)]
    action: Option<MaskAction>,
}

#[derive(Subcommand)]
enum MaskAction {
    /// Add a hidden (masked) area: a circle, a polygon, or a generated
    /// shape.
    ///
    /// No activity is drawn or returned inside a mask. Lines are cut at its
    /// edge, and the parts outside are kept. A running server uses a
    /// changed mask at once, with no restart.
    #[command(group(clap::ArgGroup::new("area").required(true)))]
    Add {
        /// Name for this area. A mask with the same name is replaced.
        name: String,

        /// A circle around "latitude,longitude" in decimal degrees.
        ///
        /// The circle's center is the middle of the gap it leaves in the
        /// heatmap, so a circle around a place gives that place away. To
        /// hide a place, use --generated instead.
        #[arg(short, long, group = "area", value_name = "LAT,LON", value_parser = LonLat::from_latlon_str, allow_hyphen_values = true)]
        circle: Option<LonLat>,

        /// A polygon: "lat,lon lat,lon ...", 3 to 256 points in order
        /// around the outline. The last point joins the first.
        #[arg(
            long,
            group = "area",
            value_name = "POINTS",
            allow_hyphen_values = true
        )]
        polygon: Option<String>,

        /// A polygon from a GeoJSON file, or - for standard input: a
        /// Polygon, a Feature holding one, or a FeatureCollection with
        /// exactly one Polygon feature. Only the outline is used; holes
        /// and MultiPolygons are refused.
        #[arg(long, group = "area", value_name = "FILE")]
        geojson: Option<PathBuf>,

        /// A generated shape: an irregular polygon which hides everything
        /// within --radius of "latitude,longitude", but isn't centered on it.
        ///
        /// Only the polygon is stored. The place itself isn't written to
        /// the database, the log, or the output. Each run makes a different
        /// shape.
        // Read as text and checked by `command_mask`: clap's own error
        // would repeat the value.
        #[arg(
            long,
            group = "area",
            value_name = "LAT,LON",
            allow_hyphen_values = true
        )]
        generated: Option<String>,

        /// Radius in meters, for --circle and --generated [default: 500]
        #[arg(short, long, value_name = "METERS", value_parser = clamped(1.0..), conflicts_with_all = ["polygon", "geojson"])]
        radius: Option<f64>,
    },

    /// List the masked areas. This is what `mask` alone does.
    List {
        /// Print the masks as JSON, in the form they're stored.
        #[arg(long)]
        json: bool,
    },

    /// Show one masked area.
    ///
    /// A polygon's points are listed as "latitude,longitude", one per
    /// line.
    Show {
        /// Name of the area to show.
        name: String,

        /// Print the area as a GeoJSON Feature. A circle is given as a
        /// 64-sided polygon which covers it.
        #[arg(long)]
        geojson: bool,
    },

    /// Remove a masked area by name.
    Remove {
        /// Name of the area to remove.
        name: String,
    },
}

#[derive(Args)]
struct LayersCmdArgs {
    #[command(subcommand)]
    action: Option<LayersAction>,
}

#[derive(Subcommand)]
enum LayersAction {
    /// List the shared layers, top first. This is what `layers` alone does.
    List {
        /// Print the list as JSON, in the form `GET /api/layers` answers
        /// with and `layers import` reads.
        #[arg(long)]
        json: bool,
    },

    /// Add a shared layer.
    ///
    /// A new layer goes on top, as on the web page. If no layers were shared
    /// before, the list starts with "All activities" below it, as the
    /// page's first save does.
    Add {
        /// What the layer list calls it.
        name: String,

        /// Show only the activities this filter selects (eg:
        /// "activity_type = cycling"). Without it, the layer shows every
        /// activity.
        #[arg(short, long)]
        filter: Option<String>,

        #[command(flatten)]
        look: LayerLookArgs,

        /// The layer's id: 1 to 64 of A-Z, a-z, 0-9, `_`, and `-`. Without
        /// it, one is made up as the web page does.
        #[arg(long)]
        id: Option<String>,

        /// Where it goes in the list: 0 is the top.
        #[arg(long, value_name = "N", default_value_t = 0)]
        position: usize,
    },

    /// Change a shared layer. Only what's given changes.
    Set {
        /// The id of the layer, as `layers list` shows it.
        id: String,

        /// A new name.
        #[arg(long)]
        name: Option<String>,

        /// A new filter.
        #[arg(short, long, conflicts_with = "no_filter")]
        filter: Option<String>,

        /// Remove the filter, so the layer shows every activity.
        #[arg(long)]
        no_filter: bool,

        #[command(flatten)]
        look: LayerLookArgs,
    },

    /// Move a shared layer to another place in the list.
    Move {
        /// The id of the layer.
        id: String,

        /// Where it goes: 0 is the top.
        position: usize,
    },

    /// Remove a shared layer. "All activities" (`all`) can't be removed.
    Remove {
        /// The id of the layer.
        id: String,
    },

    /// Replace every shared layer with the list in a JSON file.
    ///
    /// The file is in the form `layers list --json` prints. Its `version`
    /// is ignored. The list is checked as `PUT /api/layers` checks it, and
    /// if anything is wrong, nothing is saved.
    Import {
        /// The file to read, or `-` for standard input.
        file: PathBuf,
    },
}

#[derive(Args)]
struct LayerLookArgs {
    /// Draw the layer with this built-in palette (eg: orange, blue-red).
    #[arg(short, long, value_name = "PRESET", conflicts_with = "gradient")]
    color: Option<String>,

    /// Draw the layer with this gradient (eg: "1:ff0000;50:ffffff"). See
    /// `--gradient` under `induction tile --help`.
    #[arg(short, long, value_name = "GRADIENT")]
    gradient: Option<String>,
}

impl LayerLookArgs {
    /// The color and gradient to set, if either is given. Giving one takes
    /// away the other.
    fn chosen(self) -> Option<(Option<String>, Option<String>)> {
        match (self.color, self.gradient) {
            (None, None) => None,
            pair => Some(pair),
        }
    }
}

#[derive(Args)]
struct ConfigCmdArgs {
    #[command(subcommand)]
    action: Option<ConfigAction>,
}

#[derive(Subcommand)]
enum ConfigAction {
    /// List every setting, with its value, and whether that's the default.
    /// This is what `config` alone does.
    List,

    /// Print the value of one setting, and nothing else.
    Get {
        /// The setting, eg: trim_dist.
        key: String,
    },

    /// Change a setting.
    ///
    /// trim_dist (meters, 0 or more), fuzzy_duplicates (true or false), and
    /// fetch_cutoff (YYYY-MM-DD) can change at any time. The first two
    /// apply to activities stored from then on.
    ///
    /// zoom_levels (eg: 2,6,10,14,16) and tile_extent (a power of two, 1024
    /// or more) are how the tile data is stored, so they can only change
    /// while the database holds no activities. Set them in a new database,
    /// before importing.
    ///
    /// activity_masks is changed with `induction mask`.
    Set {
        /// The setting.
        key: String,

        /// Its new value.
        #[arg(allow_hyphen_values = true)]
        value: String,
    },

    /// Set a setting back to its default.
    Unset {
        /// The setting.
        key: String,
    },
}

/// The options every command takes are listed apart from its own.
const GLOBAL_OPTIONS: &str = "Global options";

/// The default of an option which the environment can set. The options
/// themselves come first. The container image sets these, so a command run
/// in it needs neither.
fn default_from_env(variable: &str, fallback: &str) -> std::ffi::OsString {
    std::env::var_os(variable)
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| fallback.into())
}

/// `--help` for `induction` itself starts with the name and version, and
/// ends with how to get the help of a command.
const TOP_HELP: &str = "\
{name} {version}
{about-with-newline}
{usage-heading} {usage}

{all-args}{after-help}";

/// The three ways to ask for help, said once, at the end of the top help.
const HELP_FOR_COMMANDS: &str = "\
`induction <command> -h` gives a summary of a command's options.
`induction <command> --help`, or `induction help <command>`, gives the full text.
`induction man <dir>` writes the full text as man pages.";

#[derive(Args)]
struct GlobalOpts {
    /// Path to database. INDUCTION_DB changes the default.
    // Not clap's own `env`: a value from there counts as given, and would
    // conflict with --in-memory
    #[arg(
        short = 'D',
        long = "db",
        default_value_os_t = PathBuf::from(default_from_env("INDUCTION_DB", "./induction.sqlite3")),
        conflicts_with = "in_memory",
        value_name = "FILE",
        global = true,
        help_heading = GLOBAL_OPTIONS
    )]
    db_path: PathBuf,

    /// Create an in-memory database (data won't be persisted).
    #[arg(
        action,
        long,
        conflicts_with = "db_path",
        global = true,
        help_heading = GLOBAL_OPTIONS
    )]
    in_memory: bool,

    /// Log more. Without it, only results, warnings, and errors are logged.
    ///
    /// `-v` adds the routine messages, among them a line for each request
    /// the server answers. `-vv` adds the details, from the libraries
    /// Induction is built on too.
    #[arg(short, long, action = clap::ArgAction::Count, global = true, help_heading = GLOBAL_OPTIONS)]
    verbose: u8,
}

#[derive(Parser)]
#[command(
    author,
    version = env!("VERSION_STRING"),
    about,
    help_template = TOP_HELP,
    after_help = HELP_FOR_COMMANDS,
    arg_required_else_help = true
)]
struct Opts {
    #[clap(flatten)]
    global: GlobalOpts,

    /// Subcommand
    #[command(subcommand)]
    cmd: Commands,
}

impl GlobalOpts {
    fn database_ro(&self) -> anyhow::Result<Database> {
        if self.in_memory {
            Err(anyhow!(
                "in-memory database is not supported for read-only operations"
            ))
        } else {
            Database::open(&self.db_path)
        }
    }

    /// Refuse to write a command's output over the database. The output file
    /// is created (and so emptied) before anything is written to it.
    fn check_output_path(&self, output: &Path) -> anyhow::Result<()> {
        // The output may not exist yet, and still be a name which SQLite is
        // about to use: the `-wal` file comes and goes with the database
        // being open.
        let resolved = std::fs::canonicalize(output).or_else(|_| {
            let dir = match output.parent() {
                Some(dir) if !dir.as_os_str().is_empty() => dir,
                _ => Path::new("."),
            };
            let name = output.file_name().unwrap_or_default();
            std::fs::canonicalize(dir).map(|dir| dir.join(name))
        });
        let (Ok(db), Ok(output)) = (std::fs::canonicalize(&self.db_path), resolved) else {
            // No database, or no directory to write in. Either is an error
            // of its own later.
            return Ok(());
        };

        let is_database_file = ["", "-wal", "-shm", "-journal"].iter().any(|suffix| {
            let mut path = db.clone().into_os_string();
            path.push(suffix);
            output.as_os_str() == path
        });
        if is_database_file {
            anyhow::bail!("output path is the database: {}", output.display());
        }

        Ok(())
    }

    fn database(&self) -> anyhow::Result<Database> {
        if self.in_memory {
            tracing::warn!("using empty in-memory DB, data will not be persisted");
            Database::memory()
        } else {
            // Said, as it may be a wrong folder or a mistyped --db: a mask
            // added there hides nothing on the real map
            if !self.db_path.exists() {
                tracing::info!(
                    "no database at {}, making a new one",
                    self.db_path.display()
                );
            }
            Database::new(&self.db_path)
        }
    }
}

fn clamped<T, R>(range: R) -> impl Fn(&str) -> Result<T, String> + Clone + Send + Sync + 'static
where
    T: FromStr<Err: Display> + PartialOrd + Into<f64> + Copy + Send + Sync + 'static,
    R: RangeBounds<T> + Debug + Clone + Send + Sync + 'static,
{
    move |input| {
        let value: T = input.parse().map_err(|err: T::Err| err.to_string())?;
        if !value.into().is_finite() {
            return Err("must be finite".to_string());
        }
        if !range.contains(&value) {
            return Err(format!("must be in range {range:?}"));
        }
        Ok(value)
    }
}

fn main() {
    if let Err(err) = run() {
        // As clap starts its own errors
        // This form has the causes, and the backtrace if one was captured
        eprintln!("error: {:?}", err);
        std::process::exit(1);
    }
}

/// Log to stderr, at the level `-v` asks for. Induction's own messages go
/// by their level: INFO is a result, or something the person running it
/// needs to know, DEBUG is routine, and TRACE is detail. The libraries it's
/// built on are kept a step quieter, so that each `-v` adds to what was
/// shown before.
fn init_logging(verbose: u8) {
    use tracing::level_filters::LevelFilter;
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;

    let (own, others) = match verbose {
        0 => (LevelFilter::INFO, LevelFilter::WARN),
        1 => (LevelFilter::DEBUG, LevelFilter::INFO),
        _ => (LevelFilter::TRACE, LevelFilter::DEBUG),
    };
    let filter = tracing_subscriber::filter::Targets::new()
        .with_default(others)
        .with_target("induction", own);

    tracing_subscriber::registry()
        .with(
            tracing_subscriber::fmt::layer()
                .compact()
                // Stderr, but a log line clears an `import --progress` line
                // first.
                .with_writer(induction::progress::LogWriter::new),
        )
        .with(filter)
        .init();
}

fn run() -> Result<()> {
    let opts = Opts::parse();

    init_logging(opts.global.verbose);

    match opts.cmd {
        Commands::Activities(args) => command_activity_info(opts.global, args)?,
        Commands::Export(args) => command_export(opts.global, args)?,
        Commands::Fetch(args) => command_fetch(opts.global, args)?,
        Commands::Import(args) => command_import_activities(opts.global, args)?,
        Commands::Man { dir } => command_man(&dir)?,
        Commands::Mask(args) => command_mask(opts.global, args)?,
        Commands::Layers(args) => command_layers(opts.global, args)?,
        Commands::Config(args) => command_config(opts.global, args)?,
        Commands::Render(args) => command_render_view(opts.global, args)?,
        Commands::Serve(args) => command_serve(opts.global, args)?,
        Commands::Tile(args) => command_render_tile(opts.global, args)?,
    };

    Ok(())
}

fn command_activity_info(global: GlobalOpts, args: ActivitiesCmdArgs) -> Result<()> {
    let ActivitiesCmdArgs {
        before,
        after,
        filter,
        print_count,
        duplicates,
    } = args;
    let db = global.database_ro()?;

    if duplicates {
        let info = db.duplicate_info()?;
        if print_count {
            println!("{}", info.len());
        } else {
            for dup in info {
                println!("{}", serde_json::to_string(&dup)?);
            }
        }
        return Ok(());
    }

    let filter = ActivityFilter::between(before, after, filter);

    if print_count {
        let num_activities = db.activity_count(&filter)?;
        println!("{}", num_activities);
    } else {
        for info in db.activity_info(&filter)? {
            println!("{}", serde_json::to_string(&info)?);
        }
    }
    Ok(())
}

fn command_import_activities(global: GlobalOpts, args: ImportCmdArgs) -> Result<()> {
    let ImportCmdArgs {
        path,
        reset,
        join,
        trim,
        activity_type,
        skip_virtual,
        fuzzy_duplicates,
        prune,
        progress,
    } = args;
    let db = global.database()?;

    let prop_source = join
        .map(|csv| PropertySource::from_csv(&csv))
        .transpose()?
        .unwrap_or_default();

    // Use absolute path for imports to dedupe more effectively
    let path = path
        .canonicalize()
        .map_err(|err| anyhow!("can't import {}: {err}", path.display()))?;

    // A directory is searched for activity files, and whatever else is in
    // it is passed over. A single file which isn't one is a mistake.
    let is_activity_file = path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| activity::get_file_type(name).is_some());
    if path.is_file() && !is_activity_file {
        anyhow::bail!(
            "can't import {}: it isn't a .gpx, .tcx, or .fit file (each optionally .gz), \
             or a directory of them",
            path.display()
        );
    }

    // Before `--reset`: a path which is missing, or which has no
    // activity files (eg: a disk which isn't mounted), must not cost the
    // activities which are stored.
    if prune || reset {
        induction::sync::check_prune_path(&path)?;
    }

    // The same as `induction config set`.
    if let Some(trim) = trim {
        db.set_config("trim_dist", Some(&trim.to_string()))?;
    }
    if let Some(fuzzy_duplicates) = fuzzy_duplicates {
        db.set_config("fuzzy_duplicates", Some(&fuzzy_duplicates.to_string()))?;
    }
    let config = db.load_config()?;

    if reset {
        db.reset_activities()?;
    }

    let options = ImportOptions {
        skip_virtual,
        activity_type,
        prune,
        progress,
    };
    let summary = activity::import_path(&path, &db, &config, &prop_source, &options)?;

    // Everything which could be read is stored by now. The exit status still
    // says that something wasn't, for a script to act on.
    if summary.failed > 0 {
        anyhow::bail!(
            "{} {} couldn't be read, and {} not imported. Everything else was. \
             Each is logged above as \"failed to read activity\"",
            summary.failed,
            if summary.failed == 1 {
                "file or track"
            } else {
                "files or tracks"
            },
            if summary.failed == 1 { "was" } else { "were" },
        );
    }
    Ok(())
}

fn command_render_tile(global: GlobalOpts, args: TileCmdArgs) -> Result<()> {
    let TileCmdArgs {
        zxy,
        width,
        output,
        filter,
        layer,
        before,
        after,
        gradient,
    } = args;
    global.check_output_path(&output)?;
    let db = global.database_ro()?;
    let config = db.load_config()?;
    let Drawn {
        filter, gradient, ..
    } = drawn(&db, layer, filter, gradient)?;
    let mut file = BufWriter::new(
        File::create(&output).map_err(|err| anyhow!("can't write {}: {err}", output.display()))?,
    );

    // The 256 pixel grid's extra zoom is for the tile endpoint only.
    if zxy.z > config.max_tile_zoom() {
        anyhow::bail!("no source level for tile: {zxy:?}");
    }

    let filter = ActivityFilter::between(before, after, filter);
    let gradient = gradient.map_or_else(|| ORANGE.gradient.clone(), |picked| picked.gradient);
    let png = match raster::rasterize_tile(zxy, width, &filter, &db, &config)? {
        Some(raster) => raster.encode_png(&gradient),
        None => raster::encode_empty_png(width, width, &gradient),
    };
    file.write_all(&png)?;

    Ok(())
}

fn command_render_view(global: GlobalOpts, args: RenderCmdArgs) -> Result<()> {
    let RenderCmdArgs {
        viewport,
        width,
        height,
        before,
        after,
        filter,
        layer,
        gradient,
        output,
    } = args;
    global.check_output_path(&output)?;
    let db = global.database_ro()?;
    let config = db.load_config()?;
    let Drawn {
        filter, gradient, ..
    } = drawn(&db, layer, filter, gradient)?;
    let filter = ActivityFilter::between(before, after, filter);
    let gradient = gradient.map_or_else(|| ORANGE.gradient.clone(), |picked| picked.gradient);
    let mut file = BufWriter::new(
        File::create(&output).map_err(|err| anyhow!("can't write {}: {err}", output.display()))?,
    );

    // If height isn't given, maintain the viewport's aspect ratio
    let height = height.unwrap_or_else(|| {
        let aspect_ratio = viewport.height() / viewport.width();
        let scaled_height = aspect_ratio * width as f64;

        // Ensure extreme aspect ratios don't end up with a zero-height image,
        // or one taller than `--height` itself allows.
        scaled_height.clamp(1.0, MAX_RENDER_SIZE as f64) as u32
    });

    let png = raster::render_view(viewport, &gradient, width, height, &filter, &db, &config)?;
    file.write_all(&png)?;
    Ok(())
}

fn command_export(global: GlobalOpts, args: ExportCmdArgs) -> Result<()> {
    let ExportCmdArgs {
        output,
        min_zoom,
        max_zoom,
        viewport,
        tile_size,
        before,
        after,
        filter,
        layer,
        gradient,
        basemap,
        name,
        description,
        attribution,
        viewer,
    } = args;
    global.check_output_path(&output)?;
    // Find out now, not after every tile is rendered, that the page can't
    // be written.
    let viewer = viewer.then(|| Viewer::plan(&output)).transpose()?;
    let db = global.database_ro()?;
    let config = db.load_config()?;
    let Drawn {
        filter,
        gradient,
        name: layer_name,
    } = drawn(&db, layer, filter, gradient)?;
    let filter = ActivityFilter::between(before, after, filter);
    // The basemap is the one the colors suit, and with no colors given they
    // are the ones the web page starts with on that basemap.
    let basemap = basemap.unwrap_or(match gradient.as_ref().and_then(|picked| picked.theme) {
        Some(PresetTheme::Light) => Basemap::Light,
        _ => Basemap::Dark,
    });
    let gradient = match gradient {
        Some(picked) => picked.gradient,
        None if basemap.theme() == PresetTheme::Light => RUST.gradient.clone(),
        None => ORANGE.gradient.clone(),
    };
    let opts = ExportOptions {
        min_zoom: Some(min_zoom),
        max_zoom,
        tile_size,
        bounds: viewport,
        gradient,
        basemap: Some(basemap.name()),
        name: name.or(layer_name).unwrap_or_else(|| "Heatmap".into()),
        description,
        attribution,
    };

    let summary = export::export_pmtiles(&output, &opts, &filter, &db, &config)?;
    println!(
        "Exported {} tiles to {}",
        summary.tile_count(),
        output.display()
    );

    if let Some(viewer) = viewer {
        viewer.write()?;
        println!("The page opens on the {} basemap.", basemap.name());

        let archive = output.file_name().unwrap_or_default().to_string_lossy();
        println!(
            "Wrote the viewer to {}: {}",
            viewer.dir().display(),
            induction::viewer::FILES_BY_NAME.join(", ")
        );
        if let Some(earlier) = viewer.replaces_archive() {
            println!(
                "index.html was there from an earlier export and showed {earlier}. It now shows {archive}."
            );
        }
        println!(
            "To share the heatmap, copy those files and {archive} to a web server which \
             answers HTTP range requests. (`python3 -m http.server` does not.)"
        );
    }
    Ok(())
}

fn command_serve(global: GlobalOpts, args: ServeCmdArgs) -> Result<()> {
    let ServeCmdArgs {
        host,
        port,
        upload,
        render,
        inspect,
        fetch,
        cors,
        write_access,
    } = args;

    // Before the database is opened (and maybe created): a mode which
    // can't be kept stops everything.
    let addr = listen_address(&host, port)?;
    let write_access = access::WriteAccess::choose(
        write_access,
        std::env::var(access::PASSPHRASE_VARIABLE).ok().as_deref(),
        addr,
    )?;
    let db = global.database()?;

    let routes = web::RouteConfig {
        upload,
        render,
        inspect,
        fetch,
        tiles: true,
    };

    let config = web::Config {
        cors,
        routes,
        write_access,
    };

    web::run_blocking(addr, db, config)
}

fn command_fetch(global: GlobalOpts, args: FetchCmdArgs) -> Result<()> {
    let db = global.database()?;
    let db_config = db.load_config()?;
    let rt = tokio::runtime::Runtime::new()?;

    let lookback = args.lookback;
    let (summary, source) = match args.source {
        FetchSource::IntervalsIcu => {
            let auth = IntervalsIcuAuth::from_env()
                .ok_or_else(|| anyhow!("INTERVALS_ICU_API_KEY environment variable is not set"))?;
            let client = IntervalsIcuClient::new(&auth);
            let summary = rt.block_on(client.fetch(&db, &db_config, lookback))?;
            (summary, "intervals.icu")
        }
        FetchSource::Garmin => {
            let auth = GarminAuth::from_env()
                .ok_or_else(|| anyhow!("GARMIN_API_KEY environment variable is not set"))?;
            let summary =
                rt.block_on(GarminClient::fetch_with(&auth, &db, &db_config, lookback))?;
            (summary, "Garmin")
        }
        FetchSource::RideWithGps => {
            let auth = RideWithGpsAuth::from_env().ok_or_else(|| {
                anyhow!(
                    "RIDEWITHGPS_API_KEY and RIDEWITHGPS_AUTH_TOKEN environment variables \
                     are not both set"
                )
            })?;
            let client = RideWithGpsClient::new(&auth);
            let summary = rt.block_on(client.fetch(&db, &db_config, lookback))?;
            (summary, "Ride with GPS")
        }
    };

    if summary.added > 0 {
        db.refresh_statistics();
    }
    println!("Fetched {} new activities from {source}", summary.added);

    // What was fetched is stored, and the rest is tried again next time. But
    // whoever runs this from cron should hear that there is a rest.
    if summary.failed > 0 {
        return Err(anyhow!(
            "{} activities from {source} could not be fetched",
            summary.failed
        ));
    }
    Ok(())
}

fn command_man(dir: &Path) -> Result<()> {
    use clap::CommandFactory;

    std::fs::create_dir_all(dir)
        .with_context(|| format!("couldn't make the directory {}", dir.display()))?;
    clap_mangen::generate_to(Opts::command(), dir)
        .with_context(|| format!("couldn't write the manual pages to {}", dir.display()))?;

    println!("Wrote the manual pages to {}", dir.display());
    Ok(())
}

fn command_mask(global: GlobalOpts, args: MaskCmdArgs) -> Result<()> {
    use induction::mask::{self, ActivityMask, MaskArea};

    match args.action.unwrap_or(MaskAction::List { json: false }) {
        MaskAction::Add {
            name,
            circle,
            polygon,
            geojson,
            generated,
            radius,
        } => {
            let radius = radius.unwrap_or(500.0);
            let was_generated = generated.is_some();
            let mask = if let Some(center) = circle {
                ActivityMask::circle(name.clone(), center.0.y(), center.0.x(), radius)
            } else if let Some(points) = polygon {
                mask::parse_polygon_arg(&points)
                    .and_then(|points| ActivityMask::polygon(name.clone(), points))
                    .map_err(|e| anyhow!("--polygon: {e}"))?
            } else if let Some(path) = geojson {
                let text = if path.as_os_str() == "-" {
                    std::io::read_to_string(std::io::stdin())?
                } else {
                    std::fs::read_to_string(&path)
                        .with_context(|| format!("reading {}", path.display()))?
                };
                mask::polygon_from_geojson(&text)
                    .and_then(|points| ActivityMask::polygon(name.clone(), points))
                    .map_err(|e| anyhow!("--geojson: {e}"))?
            } else if let Some(place) = generated {
                // The error doesn't repeat what was typed: it's the place.
                let place = LonLat::from_latlon_str(&place).map_err(|_| {
                    anyhow!("--generated: the place must be LAT,LON in decimal degrees")
                })?;
                let points = mask::polygon_around(place, radius, &mut mask::OsRandom)?;
                ActivityMask::polygon(name.clone(), points)?
            } else {
                unreachable!("clap requires one of the area options");
            };

            let db = global.database()?;
            let mut config = db.load_config()?;

            // Overwrite existing mask with same name if one exists
            if let Some(existing) = config.activity_mask.iter_mut().find(|m| m.name == name) {
                println!("Replaced masked area: {}", existing);
                *existing = mask.clone();
            } else {
                config.activity_mask.push(mask.clone());
            }

            db.save_config(&config)?;
            println!("Created masked area: {}", mask);
            if was_generated {
                println!("Only the polygon is stored, not the place it hides.");
            }
        }

        MaskAction::Remove { name } => {
            let db = global.database()?;
            let mut config = db.load_config()?;
            let index = config
                .activity_mask
                .iter()
                .position(|m| m.name == name)
                .ok_or_else(|| anyhow::anyhow!("no masked area named '{}'", name))?;
            config.activity_mask.remove(index);
            db.save_config(&config)?;
            println!("Removed masked area '{}'", name);
        }

        MaskAction::List { json } => {
            let db = global.database_ro()?;
            let config = db.load_config()?;

            if json {
                println!("{}", serde_json::to_string(&config.activity_mask)?);
                return Ok(());
            }

            if config.activity_mask.is_empty() {
                println!("No masked areas added yet");
            }

            for m in config.activity_mask.iter() {
                println!("  {}", m);
            }
        }

        MaskAction::Show { name, geojson } => {
            let db = global.database_ro()?;
            let config = db.load_config()?;
            let mask = config
                .activity_mask
                .iter()
                .find(|m| m.name == name)
                .ok_or_else(|| anyhow::anyhow!("no masked area named '{}'", name))?;

            if geojson {
                println!("{}", mask.to_geojson());
                return Ok(());
            }

            println!("{mask}");
            if let MaskArea::Polygon { polygon } = &mask.area {
                for [lat, lon] in polygon {
                    println!("  {lat},{lon}");
                }
            }
        }
    }

    Ok(())
}

fn command_layers(global: GlobalOpts, args: LayersCmdArgs) -> Result<()> {
    use induction::layers::{self, Layer};

    // Every command here needs a database which exists: there is nothing
    // to list in a new one, and layers are for a map of what's imported.
    let db = global.database_ro()?;

    let saved = match args.action.unwrap_or(LayersAction::List { json: false }) {
        LayersAction::List { json } => {
            let saved = layers::load(&db)?;
            if json {
                println!("{}", saved.to_json());
            } else {
                print_layers(&saved);
            }
            return Ok(());
        }

        LayersAction::Add {
            name,
            filter,
            look,
            id,
            position,
        } => {
            let (color, gradient) = look.chosen().unwrap_or_default();
            let layer = Layer {
                id: id.unwrap_or_else(layers::new_id),
                name,
                filter,
                color,
                gradient,
                shown: false,
            };
            layers::edit(&db, |saved| layers::add(saved, layer, position))?
        }

        LayersAction::Set {
            id,
            name,
            filter,
            no_filter,
            look,
        } => {
            let changes = layers::Changes {
                name,
                filter: if no_filter {
                    Some(None)
                } else {
                    filter.map(Some)
                },
                look: look.chosen(),
            };
            layers::edit(&db, |saved| layers::change(saved, &id, changes))?
        }

        LayersAction::Move { id, position } => {
            layers::edit(&db, |saved| layers::move_to(saved, &id, position))?
        }

        LayersAction::Remove { id } => layers::edit(&db, |saved| layers::remove(saved, &id))?,

        LayersAction::Import { file } => {
            let bytes = if file == Path::new("-") {
                let mut bytes = vec![];
                std::io::Read::read_to_end(&mut std::io::stdin(), &mut bytes)?;
                bytes
            } else {
                std::fs::read(&file).with_context(|| format!("can't read {}", file.display()))?
            };
            // The file's version is left out: this replaces whatever is saved.
            let put = layers::parse(&bytes).map_err(anyhow::Error::msg)?;
            layers::edit(&db, |_| Ok(put.layers))?
        }
    };

    print_layers(&saved);
    Ok(())
}

fn print_layers(saved: &induction::layers::Saved) {
    let Some(layers) = &saved.layers else {
        println!(
            "No layers have been shared. The web page shows only \"All activities\" until one is."
        );
        return;
    };

    let rows: Vec<[String; 5]> = layers
        .iter()
        .enumerate()
        .map(|(position, layer)| {
            let look = match (&layer.color, &layer.gradient) {
                (Some(color), _) => color.clone(),
                (None, Some(gradient)) => gradient.clone(),
                (None, None) => "(theme default)".to_owned(),
            };
            [
                position.to_string(),
                layer.id.clone(),
                layer.name.clone(),
                layer.filter.clone().unwrap_or_else(|| "-".to_owned()),
                look,
            ]
        })
        .collect();
    let header = ["POSITION", "ID", "NAME", "FILTER", "COLOR"].map(str::to_owned);

    let mut widths = header.clone().map(|cell| cell.chars().count());
    for row in &rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.chars().count());
        }
    }

    println!("Shared layers, top first (version {}):", saved.version);
    for row in std::iter::once(&header).chain(&rows) {
        let line: Vec<String> = row
            .iter()
            .zip(widths)
            .map(|(cell, width)| format!("{cell:width$}"))
            .collect();
        println!("{}", line.join("  ").trim_end());
    }
}

fn command_config(global: GlobalOpts, args: ConfigCmdArgs) -> Result<()> {
    use induction::db::{CONFIG_KEYS, config_key_is_baked_in};

    match args.action.unwrap_or(ConfigAction::List) {
        ConfigAction::List => {
            let config = global.database_ro()?.load_config()?;
            let width = CONFIG_KEYS.iter().map(|key| key.len()).max().unwrap_or(0);
            for key in CONFIG_KEYS {
                let value = match key {
                    "activity_masks" if config.activity_mask.is_empty() => "none".to_owned(),
                    "activity_masks" => {
                        let names: Vec<&str> = config
                            .activity_mask
                            .iter()
                            .map(|m| m.name.as_str())
                            .collect();
                        format!("{} areas: {}", names.len(), names.join(", "))
                    }
                    "fetch_cutoff" if config.fetch_cutoff.is_none() => "not set".to_owned(),
                    _ => config.get(key)?,
                };
                let note = if key == "activity_masks" {
                    " (change with `induction mask`)"
                } else if config.is_default(key)? {
                    " (default)"
                } else {
                    ""
                };
                println!("{key:width$}  {value}{note}");
            }
        }

        ConfigAction::Get { key } => {
            let config = global.database_ro()?.load_config()?;
            println!("{}", config.get(&key)?);
        }

        ConfigAction::Set { key, value } => {
            // Made if it's missing: zoom_levels and tile_extent are set in a
            // new database, before anything is imported.
            let config = global.database()?.set_config(&key, Some(&value))?;
            config_changed(&config, &key)?;
        }

        ConfigAction::Unset { key } => {
            let config = global.database_ro()?.set_config(&key, None)?;
            config_changed(&config, &key)?;
        }
    }

    fn config_changed(config: &db::Config, key: &str) -> Result<()> {
        let value = match config.get(key)? {
            value if value.is_empty() => "not set".to_owned(),
            value => value,
        };
        println!("{key} is {value}");
        if matches!(key, "trim_dist" | "fuzzy_duplicates") {
            println!(
                "This applies to activities imported, uploaded, or fetched from now on. To \
                 apply it to the ones already stored, import them again with \
                 `induction import --reset` (which first removes every stored activity, \
                 uploaded and fetched ones included)."
            );
        }
        if config_key_is_baked_in(key) {
            println!("This applies to the tile data stored from now on.");
        }
        Ok(())
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_switch() {
        for on in ["1", "true", "Yes", " on "] {
            assert!(switch(on).unwrap(), "{on:?}");
        }
        for off in ["", "0", "false", "No", "off"] {
            assert!(!switch(off).unwrap(), "{off:?}");
        }
        assert!(switch("2").is_err() && switch("maybe").is_err());
    }

    /// A switch is on if either the variable or the option says so
    #[test]
    fn test_serve_switches_name_their_variables() {
        let command = <Opts as clap::CommandFactory>::command();
        let serve = command.find_subcommand("serve").unwrap();
        for name in ["upload", "render", "inspect", "fetch"] {
            let arg = serve.get_arguments().find(|arg| arg.get_id() == name);
            let variable = format!("INDUCTION_{}", name.to_uppercase());
            assert_eq!(arg.unwrap().get_env().unwrap(), variable.as_str());
        }
    }
}

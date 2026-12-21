# induction(1)

> This documentation is AI-generated. Claude, an AI tool from Anthropic, wrote it during Induction's development, directed by the project's author.

This is the reference for the `induction` command, as of Induction 1.2.0.
`induction help` and `induction <command> --help` print the same from the
program itself, and are always current. `induction <command> -h` prints a
summary of a command's options, and `induction` on its own prints the summary
of the whole program.

Induction also writes real man pages, made from the same text as `--help`:

```bash
induction man ~/.local/share/man/man1
man induction
man induction-import
```

There is one page for `induction` and one for each command and subcommand. The
Linux and macOS release archives have them in `man/`. Read one in place with
`man ./man/induction.1`.

## Name

induction -- render activity heatmaps from GPS tracks, with a web UI and tile
server

## Synopsis

```
induction [OPTIONS] <COMMAND>

induction import [OPTIONS] <PATH>
induction activities [OPTIONS]
induction serve [OPTIONS]
induction tile [OPTIONS] <ZXY>
induction render [OPTIONS] --bounds <BOUNDS>
induction export [OPTIONS] <OUTPUT>
induction mask [add | list | show | remove]
induction layers [list | add | set | move | remove | import]
induction config [list | get | set | unset]
induction fetch [OPTIONS] <intervals-icu | garmin | ridewithgps>
induction man <DIR>
```

## Description

Induction reads GPX, TCX, and FIT files (each optionally gzipped, as `.gz`),
stores the tracks in one SQLite file, and draws heatmaps from them: as map
tiles from its own web server, as PNG images, or as a PMTiles archive.

The guides cover each area in full: [Adding activities](importing.md),
[Heatmaps, filters, and privacy](heatmaps.md),
[Activity types](activity-types.md), [Web server](web.md),
[Docker](docker.md), and [Database](database.md).

## Global options

These go before or after the command.

- `-D`, `--db <FILE>`: path to the database, default `./induction.sqlite3`.
  Commands that write (`import`, `serve`, `mask add`, `config set`, and the
  like) create it if it's missing and say so; commands that only read need it
  to exist.
- `--in-memory`: use a database in memory (nothing is kept; useful for trying
  things out).
- `-v`, `--verbose`: log more. Without it, Induction logs results (eg: the
  import summary), what the server needs you to know when it starts, and
  warnings and errors. `-v` adds the routine messages, among them a line for
  each request the server answers. `-vv` (or `-v -v`) adds the details, from
  the libraries Induction is built on too.
- `-h`, `--help`: print help. `-h` gives a summary, `--help` the whole text.
- `-V`, `--version`: print the version and the commit it was built from.

## induction import

`induction import [OPTIONS] <PATH>`

Imports the activity files under `PATH`, a directory or one file. Importing
the same path again brings the database up to date with it: new files are
imported, changed files are read again, and unchanged files are skipped. See
[Adding activities](importing.md).

- `--reset`: remove all stored activities first, including those from uploads,
  Garmin Connect, intervals.icu, and Ride with GPS (which this import doesn't
  bring back). If `PATH` is missing or has no activity files in it, nothing is
  removed and the import fails.
- `-t`, `--trim <METERS>`: cut the start and end of each activity, up to this
  distance away. A later pass by the same place isn't cut; use a mask for that.
  The setting is stored and applies to later imports, uploads, and fetches.
  Unchanged files that were already imported keep the trim they were read with;
  import with `--reset` to trim those too.
- `--join <CSV>`: a CSV of extra properties with a `filename` column of paths
  relative to the CSV (eg: `activities.csv` from a Strava bulk export, or one
  you made). Column names are stored in lowercase with underscores for spaces.
  See [Extra properties from a CSV](importing.md#extra-properties-from-a-csv).
- `--activity-type <TYPE>`: set the activity type of everything imported in
  this run. Any type found in a file is kept as `source_activity_type`, and a
  `--join` row with its own `activity_type` wins. See
  [Activity types](activity-types.md).
- `--fuzzy-duplicates[=<BOOL>]`: skip an activity that's the same recording as
  a stored one, even if not point for point. On unless turned off with
  `--fuzzy-duplicates=false`. Stored like `--trim`. See
  [Duplicates](importing.md#duplicates).
- `--skip-virtual`: skip virtual and indoor activities in this run. Without it,
  they're imported with `virtual: true`, and the next run without it imports
  what this run skipped.
- `--prune`: also remove activities imported from files under `PATH` that no
  longer exist. If `PATH` is missing or has no activity files in it, nothing is
  removed and the import fails.
- `--progress`: show how far the import is, on stderr.

The summary line counts `imported`, `updated`, `skipped`, `duplicates`,
`failed`, and `pruned`.

## induction activities

`induction activities [OPTIONS]`

Prints the stored activities, one JSON object per line.

- `-a`, `--after <DATE>`: only activities which started on or after this date
  (`YYYY-MM-DD`, UTC).
- `-b`, `--before <DATE>`: only activities which started before this date (the
  date itself is left out).
- A date is the start of that day in UTC. For days somewhere else, `--after`
  and `--before` also take a time with an offset (eg:
  `2026-12-20T00:00:00-05:00`).
- `-f`, `--filter <FILTER>`: only activities whose properties match. See
  [Filters](#filters).
- `-c`, `--count`: print the count of matching activities instead (also works
  with `--duplicates`).
- `--duplicates`: list what was skipped at import as a duplicate, how it was
  matched (`exact` or `fuzzy`), and what each matched (filters don't apply).

## induction serve

`induction serve [OPTIONS]`

Starts the web server: the map page and XYZ raster tiles. See
[Web server](web.md).

- `-H`, `--host <HOST>`: address to listen on, default `127.0.0.1` (this
  computer only; `0.0.0.0` listens on every address).
- `-p`, `--port <PORT>`: port to listen on, default `8080`.
- `--upload`: allow uploading activities, at `/upload`.
- `--render`: allow rendering a view as one image, at `/render`.
- `--inspect`: allow looking up the activities near a point, at
  `/api/activities/inspect`.
- `--fetch`: allow pulling from intervals.icu, Garmin Connect, and Ride with
  GPS, at `/fetch/{source}`.
- `--cors`: let pages of any website read from this server. Any site you visit
  can then read the heatmap, the activities' properties, and with `--inspect`
  their tracks, even if the server only listens on this computer.
- `--write-access <MODE>`: who may upload, fetch, and save layers through the
  web, default `auto`. Viewing is never gated; see
  [Write access](web.md#write-access).

The modes of `--write-access`:

- `auto`: `passphrase` if `INDUCTION_PASSPHRASE` is set. If not, `open` when
  listening on localhost only, and `off` otherwise.
- `passphrase`: writes need the passphrase (the server won't start without
  `INDUCTION_PASSPHRASE`).
- `open`: writes need nothing, on any address, for a server behind a proxy that
  controls access. The server won't start if `INDUCTION_PASSPHRASE` is set too.
- `off`: no writes through the web, even with a passphrase set.

## induction tile

`induction tile [OPTIONS] <ZXY>`

Renders one XYZ tile, given as `z/x/y`, to a PNG.

- `-w`, `--width <PIXELS>`: width of the image, default `1024` (a power of
  two, and no more than the stored tile extent, 2048 by default).
- `-o`, `--output <FILE>`: default `tile.png`.
- `-a`, `--after`, `-b`, `--before`, `-f`, `--filter`: as for `activities`.
- `-l`, `--layer <ID>`: draw a shared layer, as for `export`.
- `-g`, `--gradient <GRADIENT>`: see [Gradients](#gradients).

## induction render

`induction render [OPTIONS] --bounds <BOUNDS>`

Renders any region to a PNG.

- `--bounds <BOUNDS>`: `west,south,east,north`, in degrees.
- `-w`, `--width <PIXELS>`: default `2048`.
- `-H`, `--height <PIXELS>`: if unset, it follows from the width and the shape
  of the bounds.
- `-o`, `--output <FILE>`: default `induction.png`.
- `-a`, `--after`, `-b`, `--before`, `-f`, `--filter`: as for `activities`.
- `-l`, `--layer <ID>`: draw a shared layer, as for `export`.
- `-g`, `--gradient <GRADIENT>`: see [Gradients](#gradients).

## induction export

`induction export [OPTIONS] <OUTPUT>`

Writes the heatmap as a PMTiles archive of raster tiles: one static file,
which can be hosted anywhere without a tile server. See
[Static viewer](heatmaps.md#static-viewer).

- `--min-zoom <ZOOM>`: default `0`.
- `--max-zoom <ZOOM>`: default the highest zoom stored in the database.
- `--bounds <BOUNDS>`: only tiles within `west,south,east,north`. Default
  everything.
- `-s`, `--tile-size <PIXELS>`: 256, 512, or 1024. Default `512`.
- `-a`, `--after`, `-b`, `--before`, `-f`, `--filter`: as for `activities`.
- `-l`, `--layer <ID>`: export a shared layer, by the id `induction layers list`
  shows. Its filter and color are used, and its name is the default `--name`.
  It can't be given with `--filter`. `--after` and `--before` narrow it, and
  `--gradient` picks another color.
- `-g`, `--gradient <GRADIENT>`: see [Gradients](#gradients).
- `--viewer`: also write a web page beside the archive that shows it on a map
  (`index.html`, `viewer.css`, `viewer.js`, `basemap.js`, and a `vendor`
  folder).
- `--basemap <BASEMAP>`: the basemap the `--viewer` page opens on: `dark`,
  `dark-no-labels`, `dark-blank`, `fiord`, `light`, `light-no-labels`,
  `light-blank`, or `bright`. The default is
  `light` for a preset gradient made for light maps, and `dark` for anything
  else.
- `--name <NAME>`: the page's title. The default is the layer's name, or
  `Heatmap`.
- `--description <TEXT>`: shown in the page's panel.
- `--attribution <TEXT>`: credit for the heatmap, shown on the map beside the
  basemap's own.

The name, description, attribution, and basemap are stored in the archive's
metadata.

## induction mask

`induction mask [COMMAND]`

Adds or removes areas where tracks are left out of everything Induction draws or
returns. A mask is a circle, a polygon, or a generated shape.
Lines are cut at a mask's edge: what's inside is left out, and what's outside
is kept. Masks apply when a tile is drawn, so they can change
without importing again. A running server uses a change
at once, with no restart. See [Privacy](heatmaps.md#privacy).

- `mask add <NAME> --circle <LAT,LON> [--radius <METERS>]`: a circle. The
  radius defaults to 500 (`-c` and `-r` are the short forms). A circle's
  center is the middle of the gap it leaves, so it gives the place away.
- `mask add <NAME> --polygon "<LAT,LON> <LAT,LON> ..."`: a polygon of 3 to
  256 points, in order around the outline. The last point joins the first.
- `mask add <NAME> --geojson <FILE>`: a polygon from GeoJSON, or from
  standard input with `-`. The file holds a Polygon, a Feature holding one,
  or a FeatureCollection with exactly one Polygon feature. Holes and
  MultiPolygons are refused.
- `mask add <NAME> --generated <LAT,LON> [--radius <METERS>]`: an irregular
  polygon which hides everything within the radius (default 500) of the
  place, but isn't centered on it. Only the polygon is stored. Each run makes
  a different shape.
- `mask list [--json]`: list the areas, with each one's kind. A circle shows
  its center and radius; a polygon shows its point count and rough size.
  `mask` alone does the same. `--json` prints them as they're stored.
- `mask show <NAME> [--geojson]`: show one area, with a polygon's points.
  `--geojson` prints it as a GeoJSON Feature; a circle is given as a
  64-sided polygon which covers it.
- `mask remove <NAME>`

Adding a mask with a name already in use replaces it. A polygon is refused
if it has fewer than 3 or more than 256 points, repeats a point, has a point
off the Web Mercator map (past 85.05113 degrees north or south), has edges
which cross, has no area, or spans more than 180 degrees of longitude.

## induction layers

`induction layers [COMMAND]`

Lists and changes the shared layers, which everyone who opens the web page
gets. See [Shared layers](web.md#shared-layers). The database must exist. Every change
is checked as `PUT /api/layers` checks a list, and if anything is wrong,
nothing is saved. A running server sees a change at once, with no restart. A
page which is open merges it the next time it saves.

- `layers list [--json]`: the layers, top first. `layers` alone does the same.
  With `--json`, the list is printed as `GET /api/layers` answers.
- `layers add <NAME> [-f|--filter <FILTER>] [-c|--color <PRESET> |
  -g|--gradient <GRADIENT>] [--id <ID>] [--position <N>]`: adds a layer. It
  goes on top (position 0) unless `--position` says otherwise. Without `--id`,
  an id is made up as the page makes them. If no layers were shared before, the
  list starts with "All activities" below the new one, as the page's first
  save does. Without `--color` or `--gradient`, the page draws it in its
  theme's default color.
- `layers set <ID> [--name <NAME>] [-f|--filter <FILTER> | --no-filter]
  [-c|--color <PRESET> | -g|--gradient <GRADIENT>]`: changes what's given, and
  nothing else. Setting a color takes away the gradient, and the other way
  around.
- `layers move <ID> <POSITION>`: 0 is the top.
- `layers remove <ID>`: `all` ("All activities") can't be removed.
- `layers import <FILE>`: replaces every shared layer with the list in `FILE`
  (`-` for standard input), in the form `layers list --json` prints. Its
  `version` is ignored.

## induction config

`induction config [COMMAND]`

Shows and changes the settings in the database's `config` table. See
[config](database.md#config) for what each one is. A running server uses a
change at once, with no restart.

- `config list`: every setting, its value, and whether that's the default.
  `config` alone does the same.
- `config get <KEY>`: the value alone, for scripts. An unset `fetch_cutoff` is
  an empty line.
- `config set <KEY> <VALUE>`: makes the database if it doesn't exist.
- `config unset <KEY>`: back to the default.

The keys and what `set` takes:

- `trim_dist`: meters, 0 or more (same as `import --trim`; applies to
  activities stored from then on).
- `fuzzy_duplicates`: `true` or `false`, `true` unless set (same as
  `import --fuzzy-duplicates`; applies to activities stored from then on).
- `fetch_cutoff`: a date as `YYYY-MM-DD`.
- `zoom_levels`: zoom levels, separated by commas (eg: `2,6,10,14,16`), or as
  a JSON array (stored in order, each once).
- `tile_extent`: a power of two, 1024 or more (1024 is the widest tile the web
  server draws).
- `activity_masks`: shown by `list`, and changed with `induction mask`.

`zoom_levels` and `tile_extent` are how the tile data is stored, so they can
only change while the database holds no activities. To use other values, set
them in a new database before importing into it:

```bash
induction --db new.sqlite3 config set zoom_levels 2,6,10,14,16,17
induction --db new.sqlite3 import path/to/activities/
```

## induction fetch

`induction fetch [OPTIONS] <intervals-icu | garmin | ridewithgps>`

Pulls new activities from intervals.icu, the Garmin Connect Personal API, or
Ride with GPS. See [Adding activities](importing.md), and
[Scheduled fetches](importing.md#scheduled-fetches) for running it regularly.

- `-l`, `--lookback <DAYS>`: how far back to look, default `30`, from `1` to
  `36500`, or `all` for everything there is. Nothing from before `fetch_cutoff`
  is fetched either way. For Ride with GPS, this goes by when a trip was added
  or changed there, not by when it was ridden.

`fetch intervals-icu` needs `INTERVALS_ICU_API_KEY`, `fetch garmin` needs
`GARMIN_API_KEY`, and `fetch ridewithgps` needs both `RIDEWITHGPS_API_KEY` and
`RIDEWITHGPS_AUTH_TOKEN`.

## induction man

`induction man <DIR>`

Writes the man pages to `DIR`, making it if it's missing: `induction.1`, and
one page per command and subcommand (eg: `induction-import.1`,
`induction-mask-add.1`).

## Filters

A filter selects activities by their properties. The full description is in
[Filters](heatmaps.md#filters).

```
activity_type in [cycling, gravel_cycling]
elevation_gain > 1000 || total_distance > 200km
elapsed_time > 3600 && has? avg_heart_rate
```

## Gradients

A gradient is the name of a preset (eg: `orange`, `pinkish`), or a list of
`threshold:color` pairs separated by `;`. A color is `RGB`, `RRGGBB`, or
`RRGGBBAA`. The default is the `--layer`'s color, or `orange` (`rust` for
`export` with a light `--basemap`). The full description is in
[Gradients](heatmaps.md#gradients).

```
0:001122;25:789;50:334455;75:ffffff33
```

## Environment

- `INDUCTION_PASSPHRASE`: the passphrase for uploads, fetches, and saving
  layers. See [Write access](web.md#write-access).
- `INDUCTION_DB`: the default of `--db`.
- `INDUCTION_HOST`: the default of `serve --host`.
- `INDUCTION_UPLOAD`, `INDUCTION_RENDER`, `INDUCTION_INSPECT`,
  `INDUCTION_FETCH`: `1` turns on the `serve` option of the same name. `0`, or
  nothing, leaves it to the command line: an option given there is on either way.
- `INDUCTION_HTTP_TIMEOUT`: seconds to wait on Garmin, intervals.icu, and
  Ride with GPS before giving up. Without it, Induction gives up after 30
  seconds with no data, or 300 seconds in all.
- `INTERVALS_ICU_API_KEY`, `GARMIN_API_KEY`, `RIDEWITHGPS_API_KEY`,
  `RIDEWITHGPS_AUTH_TOKEN`: credentials for the services which are fetched from.
- `INDUCTION_GARMIN_URL`, `INDUCTION_INTERVALS_ICU_URL`,
  `INDUCTION_RIDEWITHGPS_URL`: point a client at another host. These exist for
  the tests.

## Files

- `./induction.sqlite3`: the default database. See [Database](database.md).
- `induction.sqlite3-wal`, `induction.sqlite3-shm`: SQLite's own files beside
  the database, while it's open.

Induction has no configuration file. Settings which last (trim, masks,
fuzzy duplicates) are in the database's `config` table. `induction config`
shows and changes them.

## Exit status

- 0: the command did what was asked.
- 1: something failed. This includes an import in which any file couldn't be
  read; the files that could be read are still imported.
- 2: the command line couldn't be understood.

## See also

`sqlite3(1)`, the [PMTiles](https://docs.protomaps.com/pmtiles/) format, and
[erik/hotpot](https://github.com/erik/hotpot), which Induction is a fork of.

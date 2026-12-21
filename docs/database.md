# Database

> This documentation is AI-generated. Claude, an AI tool from Anthropic, wrote it during Induction's development, directed by the project's author.

Induction keeps everything in one SQLite file: the activities, their
pre-clipped tile data, the configuration, and the shared layers. The default is
`./induction.sqlite3`, and `--db` points at another.

This describes schema version 1. It's defined in `src/db.rs`.

## Opening the file

Induction needs SQLite 3.45.0 or later, as `activities.properties` is stored as
JSONB. The release binaries and the Docker image have SQLite compiled in.

The file is in WAL mode, so there are `-wal` and `-shm` files beside it while
it's open. To take a backup while Induction runs, use SQLite's own command:

```bash
sqlite3 induction.sqlite3 ".backup backup.sqlite3"
```

Copy the file itself only when nothing has it open. A copy made during a write
can be damaged.

It's fine to read the database with `sqlite3` or another program while
Induction runs. To change the settings or the shared layers, use
`induction config` and `induction layers`: they check what they write. Writing
to the file by hand is possible too, but nothing checks what you write. If the server
can't read a mask or setting, its requests fail until it's put right.

Several copies of Induction can use the database at once on the same computer.
For example, `induction fetch` and `induction import` can run while the server
does. The map can be read during a write, and if two of them want to write, one
waits for the other.

> [!WARNING]
>
> Everything that uses the database has to run on the same computer. SQLite's
> locking doesn't work reliably beyond that, and the database can be damaged.
>
> - Network drives: don't keep the database on one.
> - Docker on macOS or Windows: the container runs in a virtual machine, which
>   counts as another computer. While the server runs in a container, don't open
>   its database from outside. Run other commands
>   [in the container](docker.md#commands-while-the-server-runs) instead.

Two values in the file's header mark it:

- `PRAGMA application_id`: `0x494e4455`, which spells "INDU" and marks the file
  as Induction's. A file with another program's mark is refused.
- `PRAGMA user_version`: the schema version, 1 as of this writing. A file with
  a higher version was written by a newer Induction, and is refused.

A file marked `0x494e4443` ("INDC") or `0x494e4431` ("IND1") was made by a
development build from before the first release. Induction refuses it, whatever
its version, and says to import the activity files again into a new database.

Induction opens two kinds of file: an empty one, which it makes into a new
database, and one with its mark. Anything else that holds tables is refused
and left as it is. That includes a database made by hotpot: to move from
hotpot, import the activity files again into a new database. See
[Relationship to hotpot](../README.md#relationship-to-hotpot).

## config

One row per setting. Both columns are text.

```sql
CREATE TABLE config (
      key   TEXT NOT NULL PRIMARY KEY
    , value TEXT NOT NULL
);
```

A key with no row has its default. `induction config` lists and changes
these, and checks each value (see the [manual](manual.md#induction-config)).

- `zoom_levels`: a JSON array, default `[2, 6, 10, 14, 16]`. The zoom levels
  tile data is stored at, in order. Because this is baked into the stored
  tiles, `induction config` only changes it while there are no activities.
- `tile_extent`: an integer, default `2048`. The width of a stored tile in its
  own units (a power of two), also baked into stored tiles.
- `trim_dist`: meters, default `0`. How much to cut from the start and end of
  each activity at import (set by `import --trim`). Changes apply to activities
  imported from then on.
- `fuzzy_duplicates`: `true` or `false`, default `true` (set by
  `import --fuzzy-duplicates`).
- `activity_masks`: a JSON array of masks, set by `induction mask`. Masks are
  applied when a tile is drawn, so they can change freely. Each mask's fields
  tell its kind:
  - A circle is `{"name", "lat", "lon", "radius"}`, with the radius in ground
    meters.
  - A polygon is `{"name", "polygon"}`, where `polygon` is a list of 3 to 256
    `[latitude, longitude]` pairs in order around the outline. The outline
    isn't closed: the last point joins the first. Edges are straight on the Web
    Mercator map. A mask made with `--generated` is a plain polygon.

  If a stored polygon is one that `induction mask add` would refuse, the
  config doesn't load, and the error names the mask. A broken polygon might
  hide nothing, so it isn't skipped.
- `fetch_cutoff`: a date as `YYYY-MM-DD`, unset by default (fetches from
  intervals.icu, Garmin Connect, and Ride with GPS never go further back than
  this).

An unknown key is ignored, with a warning in the log.

## activities

One row per activity.

```sql
CREATE TABLE activities (
      id              INTEGER PRIMARY KEY
    , file            TEXT NOT NULL
    , title           TEXT
    , start_time      TEXT
    , properties      BLOB NOT NULL DEFAULT '{}'
    , created_at      TEXT
    , content_hash    TEXT
    , track_signature BLOB
);
```

- `file`: the activity's unique name. For an imported file, this is its
  canonical path, with `#<n>` added for each activity after the first in a
  multi-activity GPX or TCX file. Other sources use `upload:<file name>` (with
  ` (2)` and so on for distinct uploads sharing a name), `strava:<id>`,
  `intervals_icu:<id>`, `garmin:<id>`, or `ridewithgps:<id>`.
- `title`: from the file or the source, if it has one.
- `start_time`: when the activity started, in UTC, as the file or the source
  says.
- `properties`: a JSONB object, which filters query. Read it with
  `json(properties)` or `properties ->> 'key'`.
- `created_at`: when the row was stored.
- `content_hash`: a hash of the activity's points, used to spot the same
  activity under another name (`NULL` if it has fewer than two distinct
  points).
- `track_signature`: a summary of the recording for `--fuzzy-duplicates`
  (`NULL` if the points have no timestamps). It holds the first and last points
  as recorded, before `--trim`. Masks don't change what's stored either, so
  treat the database file as private.

These are the [computed properties](heatmaps.md#computed-properties), which
Induction works out from the points, where the file has what is needed:

- `total_distance`: km
- `elapsed_time`, `moving_time`: seconds
- `elevation_gain`, `elevation_loss`, `min_elevation`, `max_elevation`: meters
- `average_speed`, `max_speed`: km/h

It also sets `activity_type` (eg: `cycling`, `hiking`), under one spelling
whatever the source called it. If that replaced another spelling, the original
is in `source_activity_type`. A virtual or indoor activity has `virtual` set to
`true`. Everything else comes from the source: the file, a `--join` CSV, or the
Garmin Connect, intervals.icu, or Ride with GPS record. Coordinates in a file's
or a service's properties (eg: the start position in a FIT file) are left out,
as masks and `--trim` don't cover properties.

To see what is in use:

```bash
sqlite3 induction.sqlite3 \
    "SELECT file, title, start_time, json(properties) FROM activities LIMIT 5"
```

## activity_tiles

The pre-clipped lines that tiles are drawn from. One row per piece of an
activity, per tile, per stored zoom level.

```sql
CREATE TABLE activity_tiles (
      z           INTEGER NOT NULL
    , x           INTEGER NOT NULL
    , y           INTEGER NOT NULL
    , activity_id INTEGER NOT NULL
    , part        INTEGER NOT NULL
    , coords      BLOB    NOT NULL
    , PRIMARY KEY (z, x, y, activity_id, part)
) WITHOUT ROWID;
```

`z`, `x`, and `y` name an XYZ tile. `coords` is a line within that tile: a run
of points, each a pair of little-endian unsigned 16-bit integers, x then y,
from 0 up to `tile_extent`. The y in `coords` counts up from the bottom of the
tile, the opposite of a pixel row.

Rows are stored in the order of the primary key (`WITHOUT ROWID`), so a tile's
lines are read together, along with the activity each is from. `part` counts an
activity's lines in one tile, from 0.

`activity_id` is `activities.id`. There's no foreign key constraint; Induction
removes an activity's rows itself.

The original points aren't kept. Lines are simplified as they're stored
(to about 1 m at zoom 16), so this table can't give back the file that was
imported.

## duplicate_activities

Names that weren't stored because the same activity was already there.
`induction activities --duplicates` lists them.

```sql
CREATE TABLE duplicate_activities (
      file         TEXT NOT NULL PRIMARY KEY
    , duplicate_of TEXT NOT NULL
    , kind         TEXT NOT NULL DEFAULT 'exact'
    , created_at   TEXT
);
```

`duplicate_of` is the `activities.file` of the one that was kept. `kind` is
how the two were matched: `exact` for the same points, or `fuzzy` for a
`--fuzzy-duplicates` match.

## fetched_without_track

Names of activities that `induction fetch` downloaded and found no track in (eg:
an indoor workout). Later fetches skip them.

```sql
CREATE TABLE fetched_without_track (
    file TEXT NOT NULL PRIMARY KEY
);
```

`import --reset` empties it, so the next fetch looks at them again.

## import_files

One row per file `induction import` has read, so the next import can tell
whether the file has changed, and `--prune` can tell which activities came
from a file that is gone.

```sql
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
```

- `path`: the file's canonical path.
- `key`: the `activities.file` of its first track.
- `size`, `mtime_ns`, `sha256`: the file as it was when read (`mtime_ns` is
  `NULL` when the modification time can't be trusted to show a later change).
- `join_row`: the file's row in the `--join` CSV, if there was one.
- `tracks`: how many tracks the file had.
- `kept`: a JSON array of the one-based numbers of the tracks that are stored
  or recorded as duplicates.
- `failed`: how many of its tracks couldn't be read (a file in which nothing
  could be read gets no row, or keeps the row it had).
- `keep_virtual`: 1 if virtual activities were kept when the file was read,
  which they are unless `--skip-virtual` is given. A file with 0 here, and
  fewer tracks kept or failed than `tracks`, is read again by the next import
  without `--skip-virtual`.

## saved_layers and saved_layers_version

The web page's shared layers, which every visitor gets. See
[Shared layers](web.md#shared-layers).

```sql
CREATE TABLE saved_layers (
      position INTEGER NOT NULL PRIMARY KEY
    , id       TEXT    NOT NULL UNIQUE
    , name     TEXT    NOT NULL
    , filter   TEXT
    , color    TEXT
    , gradient TEXT
    , shown    INTEGER NOT NULL
);

CREATE TABLE saved_layers_version (
      id      INTEGER NOT NULL PRIMARY KEY CHECK (id = 1)
    , version INTEGER NOT NULL
);
```

The layer at position 0 is drawn on top. `saved_layers` is empty if no layers
were ever shared. `saved_layers_version` holds one row once they have been: a
count which goes up by one with each save. The server refuses a save made
against an older count. `induction layers` changes the list and adds one to
the count. If you edit `saved_layers` by hand, add one to `version` too.

## Indexes

```sql
CREATE UNIQUE INDEX activities_file ON activities (file);
CREATE INDEX activities_content_hash ON activities (content_hash);
CREATE INDEX activities_track_signature ON activities (track_signature);
CREATE INDEX activity_tiles_activity_id ON activity_tiles (activity_id);
CREATE INDEX duplicate_activities_duplicate_of ON duplicate_activities (duplicate_of);
```

Drawing a tile uses the primary key of `activity_tiles`, which needs no index
of its own.

## Schema changes

A new database is created whole, at the current schema version. Version 1 is the
first release's.

Any later change is a numbered migration, applied once when Induction opens the
file, and counted in `user_version`. There are none yet.

An older Induction refuses a file with a higher version, so upgrading is
one-way: keep a copy if you might go back.

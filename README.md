# <img src="docs/images/logo.svg" alt="" width="36" height="36" align="top"> Induction

Induction is personal, self-hosted activity heatmap software. It renders
activity heatmaps from the GNSS (GPS) data in GPX, TCX, and FIT files while
keeping other properties from the source files in the database, so you can
build customizable layered views. Want a heatmap that shows your gravel biking in
orange, mountain biking in green, your favorite road bike in red, and hikes in
blue? Induction does that.

<p align="center">
  <img src="docs/images/hero.jpg" alt="The Induction web UI: four heatmap layers in four colors over a dark map of a trail system">
  <br>
  <sub><em>Four bikes, each a separate heatmap, at Shelden Trails in Stony Creek Metropark.</em></sub>
</p>

There are three ways to use Induction for making heatmaps with your data:

- Web UI: a map page in the browser, which works on desktop and mobile.
- XYZ tile server: the heatmap as a layer in GIS applications such as
  [JOSM](https://josm.openstreetmap.de/), OpenStreetMap's
  [iD Editor](https://github.com/openstreetmap/iD), and
  [QGIS](https://qgis.org/).
- Command line: PNG images of any area, or a PMTiles archive with an
  optional stand-alone web page to view it.

Induction is a single command line program with a built-in web server, written
in memory-safe [Rust](https://en.wikipedia.org/wiki/Rust_(programming_language)).

Induction is designed to run locally, from its single binary, or to be
self-hosted with Docker. All data is kept in one SQLite file and is under your
control. Tiles render in a few milliseconds, even with 100,000 km of activity
data.

Induction works offline. Everything the web UI needs is in the binary,
including its map library and fonts. Only the basemap (the map under the
heatmap) comes from the internet. Without a connection, the heatmap is drawn
on a plain background.

## Quick start

Download the archive for your computer from the
[Releases](https://github.com/c0nsumer/induction/releases) page, and unpack
it. There's nothing to install: the archive holds the `induction` binary, this
documentation, and the license files (plus man pages on Linux and macOS).

- Linux: `x86_64-unknown-linux-gnu` (Intel or AMD) or
  `aarch64-unknown-linux-gnu` (ARM)
- macOS: `aarch64-apple-darwin` (Apple silicon) or `x86_64-apple-darwin`
  (Intel)
- Windows: `x86_64-pc-windows-msvc`

Then:

```bash
# Import a folder of GPX, TCX, and FIT files
induction import --progress path/to/activities/

# Start the server
induction serve --upload --render --inspect

# Visit http://localhost:8080 to browse the map
```

The commands are written as `induction`, which works once the program is in a
folder on your `PATH`. To run it from the unpacked folder, type `./induction`
on Linux and macOS, and `.\induction` in Windows PowerShell.

The database defaults to `induction.sqlite3` in the current folder, unless
`--db` is set. The server listens on loopback unless `--host` is set.

On macOS, a downloaded program is restricted until you allow it to run. If macOS
refuses to open `induction`, clear the mark with
`xattr -d com.apple.quarantine induction`.

## Documentation

- [Adding activities](docs/importing.md): importing files, duplicates, uploads
  from the browser, and the intervals.icu, Garmin Connect, and Ride with GPS
  integrations.
- [Heatmaps, filters, and privacy](docs/heatmaps.md): rendering images, the
  static viewer, gradients, the filter language, and masking places.
- [Activity types](docs/activity-types.md): which names are stored as one type.
- [Web server](docs/web.md): the map page, tile URLs for other programs, write
  access and the passphrase, and the shared layers API.
- [Docker](docs/docker.md): running the published image
  (`stevevigneau/induction`), or building it.
- [Manual](docs/manual.md): every command and option, environment variables,
  and exit statuses.
- [Database](docs/database.md): the SQLite schema.

## Building from source

Building needs Rust 1.95 or later, and SQLite 3.45.0 or later.

```bash
cargo build --release
```

The program is then `target/release/induction`.

To compile SQLite in so it doesn't need to be installed separately, add
`--features bundled-sqlite`. The release binaries are built that way.

## Relationship to hotpot

Induction is a fork of [hotpot](https://github.com/erik/hotpot) 0.5.2, which was written by Erik Price. Induction is maintained by Steve Vigneau
([nuxx.net](https://nuxx.net/)).

## AI disclosure

AI assistance was used for development, testing, code auditing, and
documentation review. Documentation in [docs/](docs) has been auto-generated, but most in-app user-facing documentation and this README have been manually reviewed with the goal of maintaining a human-written tone in my (Steve's) voice for places where it's most important.

## License

Induction is licensed under the GNU General Public License, version 3 or
later, the same as hotpot. See [COPYING](COPYING). Copyright for the original
work remains with Erik Price and the hotpot contributors.

The licenses of the Rust libraries in the program are in
[licenses/rust-libraries.txt](licenses/rust-libraries.txt). Induction also
includes these, unchanged, in `src/vendor/`, each with its license beside it:

- [MapLibre GL JS](https://github.com/maplibre/maplibre-gl-js) and
  [PMTiles](https://github.com/protomaps/PMTiles): BSD 3-Clause.
- [Noto Sans and Noto Sans Mono](https://github.com/notofonts/latin-greek-cyrillic),
  as packaged by [Fontsource](https://fontsource.org/): SIL Open Font License
  1.1.

A release archive has all of these in its `licenses` folder. Help -> About in
the web UI lists the main components.

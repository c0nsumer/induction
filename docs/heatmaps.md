# Heatmaps, filters, and privacy

> This documentation is AI-generated. Claude, an AI tool from Anthropic, wrote it during Induction's development, directed by the project's author.

This covers rendering heatmaps to image files, exporting one as a static web
page, the gradient and filter syntax used everywhere in Induction, and hiding
sensitive places.

## Create heatmaps

After the initial import, you have a database with all your activities and can
start visualizing them.

To run a tile server and web UI on `http://localhost:8080`:

```bash
induction serve
```

To generate a static image instead:

```bash
induction render \
    --bounds='-120.7196,32.2459,-116.9234,35.1454' \
    --width 2000 \
    --height 2000 \
    --output heatmap.png
```

To construct the bounds, use a tool such as
[Klokantech bounding box](https://boundingbox.klokantech.com/).

To export the whole heatmap as a single
[PMTiles](https://docs.protomaps.com/pmtiles/) archive of raster tiles, which
can be hosted as a static file and viewed without running the tile server:

```bash
induction export heatmap.pmtiles

# Or only part of it
induction export heatmap.pmtiles \
    --bounds='-120.7196,32.2459,-116.9234,35.1454' \
    --min-zoom 6 \
    --max-zoom 14 \
    --filter 'activity_type = cycling' \
    --gradient orange

# Or a layer shared in the web page: its filter and its color
induction layers list
induction export rides.pmtiles --layer <ID>
```

`--layer` takes the place of `--filter`. `--after` and `--before` still narrow
it, as the dates on the web page do, and `--gradient` picks another color.
`render` and `tile` take `--layer` too.

Only tiles containing activity data are written, and hidden areas are applied
the same way as with the tile server.

For full details about the CLI, run `induction --help`.

## Static viewer

`induction export --viewer` writes a web page beside the archive which shows
the heatmap on a map. Nothing but a web server for static files is needed to
look at it, so a heatmap can be shared by copying one directory.

<p align="center">
  <img src="images/viewer.jpg" alt="An exported heatmap in the viewer page, with its menu of basemaps open">
  <br>
  <sub><em>An exported heatmap of the Shelden Trails in the viewer page, with the basemap menu open.</em></sub>
</p>

```bash
mkdir heatmap
induction export heatmap/rides.pmtiles --viewer \
    --name 'Rides' \
    --description 'Everything since 2019.'
```

The colors are fixed in the tiles when they're exported, and a gradient suits
a dark map or a light one. So the page opens on a basemap which suits them,
whatever the visitor's device prefers: `light` for a preset made for light maps
(eg: `ink`), and `dark` for anything else. `--basemap` picks one: `dark`,
`dark-no-labels`, `dark-blank`, `fiord`, `light`, `light-no-labels`,
`light-blank`, or `bright`. These are the basemaps the web page has. With no gradient
given, the colors are the ones the web page starts with on that basemap
(`orange`, or `rust` on a light one).

This writes `index.html`, `viewer.css`, `viewer.js`, `basemap.js`, and a
folder named `vendor` into the archive's directory. Copy those and the archive
to a web host, and open `index.html` there.

The web server must answer HTTP range requests, as the page reads only the
parts of the archive it needs. nginx, Apache, Caddy, and most static hosts do.
`python3 -m http.server` doesn't, and the page can't be opened straight from
disk (a `file://` URL) either. In each case, the page says what's wrong.

Export to a directory of its own. If something with one of those names is
already there, and an earlier export didn't write it, nothing is exported and
the file is left alone. Files from an earlier export are replaced. The page
shows one archive, the last one exported with `--viewer` in that directory.

The page has:

- The heatmap over the basemap the export chose. It opens on the area the
  archive covers, and zooms in past the archive's highest zoom level by
  enlarging those tiles.
- A basemap button at the top right, which opens a list to pick another one.
  The `--name` and `--description` given to `export` are at the top of that
  list. The name is also the page's title: the layer's name by default, or
  "Heatmap".
- A credit line at the bottom of the map. It holds the `--attribution` given to
  `export` (a credit for the heatmap itself), a link to Induction, and the
  basemap's own credit.
- A button to show your location.
- The map position in the URL, so a view can be linked.

The page loads the basemap from OpenFreeMap (the two without labels come from
CARTO), and everything else from the directory it's in. The blank basemaps are a plain background, so with one of
those the page asks no other server for anything. The `vendor` folder (about 1.3 MB) holds MapLibre GL JS, the
PMTiles library, and a font. If the basemap can't be loaded, the page says so
and shows the heatmap on a plain background. It makes no other requests, and
has a content security policy which allows no others. What it shows of your
activities is what is in the archive: the tiles, with the filter and hidden
areas already applied, and the three texts above.

Each export holds one heatmap. For several layers, export each to a directory
of its own.

The viewer is a part of Induction, so it's under the same license. Its files
say so, and the credit line links to the source. A copy of the license is in
the `vendor` folder, in `induction/COPYING.txt`.

## Gradients

Several built-in palettes are available in the web UI to control the colors used
in the rendered heatmap. On the command line, give one by name (eg:
`--gradient viridis`).

Each bar runs from 1 visit at the left to 255 at the right. It's logarithmic, as
most counts are small, so 16 visits is in the middle.

These suit dark maps:

| Preset     | 1 to 255 visits                            |
| ---------- | ------------------------------------------ |
| `orange`   | ![orange](images/gradients/orange.svg)     |
| `pinkish`  | ![pinkish](images/gradients/pinkish.svg)   |
| `blue-red` | ![blue-red](images/gradients/blue-red.svg) |
| `red`      | ![red](images/gradients/red.svg)           |
| `glacier`  | ![glacier](images/gradients/glacier.svg)   |
| `ember`    | ![ember](images/gradients/ember.svg)       |
| `viridis`  | ![viridis](images/gradients/viridis.svg)   |
| `inferno`  | ![inferno](images/gradients/inferno.svg)   |

These suit light maps:

| Preset          | 1 to 255 visits                                      |
| --------------- | ---------------------------------------------------- |
| `ink`           | ![ink](images/gradients/ink.svg)                     |
| `berry`         | ![berry](images/gradients/berry.svg)                 |
| `rust`          | ![rust](images/gradients/rust.svg)                   |
| `graphite`      | ![graphite](images/gradients/graphite.svg)           |
| `viridis-light` | ![viridis-light](images/gradients/viridis-light.svg) |
| `magma-light`   | ![magma-light](images/gradients/magma-light.svg)     |

You can also define a custom color gradient by specifying a sequence of
threshold values (how many times a particular pixel was visited) along with an
associated color. Induction interpolates values that fall between the thresholds to
a reasonable color.

Colors between two thresholds are blended in the Oklab color space, so a blend
between two hues (eg: blue to yellow) passes through colors in between and not
through grey. If a threshold's color is partly transparent, its color counts
for less in the blend, so a fully transparent one only fades the next color in.

A threshold is a whole number from 0 to 255. One of 0 colors the pixels with no
visits, which are otherwise transparent, but only on tiles which have some
activity. The gradient editor on the web page starts at 1. The default gradient
of `render`, `tile`, and `export` is `orange` (or `rust` for `export` with a
light `--basemap`), which the web page starts with too (`rust` in its light
theme).

For example, to display pure red for a pixel visited once and white for a pixel
visited 255 times or more, use `1:FF0000;255:FFFFFF`.

Color codes are given as hex RGBA values in `RGB`, `RRGGBB`, or `RRGGBBAA`
format. If you omit the alpha value, it's assumed to be fully opaque.

## Filters

You can choose which activities are visualized with filter expressions.

For example, you can generate different tiles for cycling and hiking, exclude
commutes, only select activities above a certain average speed, and so on.

```python
# Comparisons: =, !=, <, <=, >, >=
elevation_gain > 1000

# A number with a unit, for the computed properties
total_distance >= 50mi

# A column of a --join CSV, here "Average Temperature"
average_temperature < 5

# Use quotes for keys and values with spaces or punctuation
"avg._power" > 200

# Double a quote to have it in a value: this is 29" wheels
gear = "29"" wheels"

# Match multiple values
activity_type in [cycling, gravel_cycling]

# Pattern matching (% is wildcard, as with SQL's `LIKE`)
activity_type like "%cycling"

# Check if property exists
has? avg_heart_rate

# Combine multiple expressions
elapsed_time < 2h && elevation_gain > 1000ft
elevation_gain > 1000 || (average_speed > 30 && commute = true)
```

You can use any property key that was included when the activity was imported, but
the exact names vary based on your data. Columns of a `--join` CSV are stored in
lowercase with underscores for spaces, so "Average Temperature" is
`average_temperature`.

Strings can be in double or single quotes. Typographic quotes around a string
(eg: pasted from a document) are changed to plain ones. Inside a string they're
kept, as they're part of the text to look for.

`=` compares text exactly, including upper and lower case. `like` ignores case
for the letters A to Z.

An activity's title isn't a property, so a filter can't select by it.

`!(...)` selects every activity the part in parentheses doesn't. That includes
activities without the property: `!(activity_type in [walking])` also selects
the ones with no activity type. `!=` works the same way.

## Computed properties

Induction computes these properties from the GPS data, however an activity was
imported, so they always have the same names and units. If a file has no times or
no elevations, the properties that need them are left out.

A computed property replaces one with the same name in the file. A column of a
`--join` CSV with that name replaces the computed one.

| Property         | Stored in | Units in a filter     | Description                 |
| ---------------- | --------- | --------------------- | --------------------------- |
| `total_distance` | km        | `km`, `mi`, `m`, `ft` | Total activity distance     |
| `elapsed_time`   | seconds   | `s`, `min`, `h`       | Total time including pauses |
| `moving_time`    | seconds   | `s`, `min`, `h`       | Time spent moving           |
| `elevation_gain` | meters    | `m`, `ft`, `km`, `mi` | Total ascent                |
| `elevation_loss` | meters    | `m`, `ft`, `km`, `mi` | Total descent               |
| `min_elevation`  | meters    | `m`, `ft`, `km`, `mi` | Lowest elevation            |
| `max_elevation`  | meters    | `m`, `ft`, `km`, `mi` | Highest elevation           |
| `average_speed`  | km/h      | `kmh`, `mph`          | Average speed while moving  |
| `max_speed`      | km/h      | `kmh`, `mph`          | Maximum instantaneous speed |

In a filter, a number can have one of these units after it, eg:
`moving_time > 90min`. A number without a unit is in the one the property is
stored in, so `total_distance > 50` is 50 km. Units work with the comparisons,
but not inside `in [...]`. Other properties take plain numbers only, as Induction
doesn't know what they're in.

## Activity type and virtual activities

These are set from what the source says about the activity, when it says
anything:

| Property               | Description                                                            |
| ---------------------- | ---------------------------------------------------------------------- |
| `activity_type`        | What kind of activity it was, eg: `cycling`, `trail_running`, `hiking` |
| `source_activity_type` | The source's own spelling, if `activity_type` replaced it              |
| `virtual`              | `true` for a virtual or indoor activity                                |

Each source spells activity types its own way (`Ride`, `Biking`, `cycling`), so
Induction stores the ones it knows under one name. A type Induction doesn't know
(eg: "Dog Walking") is stored as it is. See [Activity types](activity-types.md)
for the whole list, and for what is kept apart.

To set the type yourself for everything in one import, use `--activity-type`:

```bash
induction import path/to/races/ --activity-type racing
```

Virtual and indoor activities are imported like any other, as long as they
have positions. They get the property `virtual: true`. To leave them out of a
heatmap, use the filter `virtual != true`:

```bash
induction render \
    --bounds='-120.7196,32.2459,-116.9234,35.1454' \
    --filter 'virtual != true' \
    --output heatmap.png
```

To keep them out of the database altogether, use `import --skip-virtual`.

## Privacy

If you run an internet-facing tile server or render heatmaps to share with
others, you might want to hide activities near sensitive locations such as your
home or work.

Use the `mask` command to define areas that Induction leaves out of
everything it draws or returns: tiles, `render`, `export`, and the tracks the
web page shows when you click the map. A mask is a circle, a polygon, or a
generated shape.

Every line is cut at a mask's edge. The part inside is left out, and the
parts outside are kept. That holds whether one end of the line is inside,
both are, or neither is (a long, straight stretch of a simplified track can
pass through a mask with both ends outside it). On a drawn tile, a pixel the
edge passes through counts as inside, so no lit pixel touches a mask.

Area masks are dynamic, and can be repositioned, added, or removed without
needing to re-import data. Run `mask` from the folder your database is in, or
give `--db`. If there's no database there, `mask add` makes a new one and says
so -- leaving your real database unmasked.

A running server uses a changed mask at once, with no restart. A page which is
already open draws the map again within about a minute, or when it's reloaded.

A circle is a center and a radius in meters, with the coordinates as
`latitude,longitude`:

```bash
induction mask add "home" --circle 52.5200,13.4050 --radius 500
induction mask list
induction mask remove "home"
```

A circle gives its center away. Tracks stop at its edge, and the round gap
they leave points at the middle. If the middle is the place to hide, use
`--generated` instead.

<p align="center">
  <img src="images/mask.jpg" alt="A heatmap with a generated mask: tracks stop at the edge of an irregular gap">
  <br>
  <sub><em>A generated mask in Rochester, Michigan. Tracks stop at its edge.</em></sub>
</p>

A polygon is an outline of 3 to 256 points, as `latitude,longitude` pairs in
order around it. The last point joins the first. It can also come from a
GeoJSON file (`-` reads standard input), where positions are
`[longitude, latitude]`:

```bash
induction mask add "work" --polygon "52.510,13.400 52.512,13.420 52.525,13.415"
induction mask add "work" --geojson work.geojson
```

The GeoJSON can be a Polygon, a Feature holding one, or a FeatureCollection
with exactly one Polygon feature. Only the outline is used. A polygon with
holes is refused, and so is a MultiPolygon (add each part as its own mask).
So is a polygon whose edges cross, which has no area, or which spans more
than 180 degrees of longitude.

A shape made with `--generated` is a polygon which hides everything within
`--radius` meters (default 500) of a place, without being centered on it:

```bash
induction mask add "home" --generated 52.5200,13.4050 --radius 500
```

Only the polygon is stored. The place isn't written to the database, the
log, or the output, which gives only the polygon's point count and rough
size. The coordinates you type after `--generated` do stay in your shell's
history. The polygon has 12 to 20 points around a center which is the place
moved in a random direction, by a random distance of up to 1.2 times the
radius. Given the shape, the place is equally likely to be anywhere within
that distance of the center. So that the shape says nothing more, its points
are placed without regard to where the place is in that range. That makes it
about 5 to 8 times as wide as the radius: 2.5 to 4 km across for 500 m. The
random numbers come from the operating system.

`induction mask show "home"` lists a polygon's points, and `--geojson`
prints the mask as GeoJSON for a map tool. `induction mask list --json`
prints every mask as it's stored.

What masks can't do:

- Tracks still lead up to a mask's edge, so the roads into a mask say
  something about what's inside. Make masks generous: larger than seems
  needed, and over more than one road where you can.
- Each `--generated` makes a new shape. If a heatmap with one shape has been
  shared, and a second shape is made and shared too, the place is in the
  overlap of the two, which is smaller than either. Remove and add the mask
  again only before sharing anything.
- Masks and trimming cover tracks, not properties. The web server tells every
  visitor which properties the activities have, and their values (eg: gear or
  tags). With `--inspect`, it also gives the title, start time, distance, and
  elevation gain of any activity that can be clicked. Coordinates in the
  properties of a file or an API are left out at import. Columns of a `--join`
  CSV aren't, so keep places out of those. To share only the drawn map, use a
  [static export](#static-viewer) instead.
- Masks hide; they don't delete. The activities in the database are
  unchanged, and anyone with the database file can see them.
- A mask only covers the places you list. Trimming (below) is the other
  tool: it cuts the start and end of every activity, wherever it starts.

`import --trim N` trims the first and last `N` meters from an activity. It only
cuts the two ends: from the start up to the first point at least `N` meters
away in a straight line, and the same at the finish. If an activity passes the
same place again in between (eg: laps past your house), that part is still
drawn. To hide a place however often you pass it, use a mask.

The `--trim` value is stored, and applies to later imports, uploads, and
fetches as well. It can also be set without importing:

```bash
induction config set trim_dist 500
```

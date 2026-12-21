# Web server

> This documentation is AI-generated. Claude, an AI tool from Anthropic, wrote it during Induction's development, directed by the project's author.

`induction serve` starts the web server. This covers the map page, the tile
URLs for other programs, who may write through the web, and the shared layers
API. See [Docker](docker.md) to run the server in a container.

## Web UI

`induction serve` shows the heatmap over a basemap at `http://localhost:8080`.

<p align="center">
  <img src="images/light-theme.jpg" alt="The web UI with a light basemap">
  <br>
  <sub><em>All activities over the Light basemap, at Stony Creek Metropark.</em></sub>
</p>

- Layers: several heatmaps at once, each with its own filter and gradient.
  "All activities" is always in the list. "Add layer" starts one from an empty
  filter, or from a premade one. There are premade filters for the activity
  types and gear in the database, for virtual or indoor activities, and for long
  ones (eg: over 100 km, or over 4 hours). Up to 32 layers can be added. The
  list is in drawing order, with the first on top. Drag a layer by its handle or name to
  move it, or use the up and down arrow keys on the handle. Click a layer's
  name, color bar, or eye icon to hide or show it.

  <p align="center">
    <img src="images/add-layer.png" alt="The Add layer window, with premade filters by activity type" width="500">
    <br>
    <sub><em>Add layer, with the premade filters for activity types open.</em></sub>
  </p>
- Edit layer: the pencil button on a layer opens a window with its name,
  gradient, and filter. The filter can be typed, or built from rows of property,
  comparison, and value, with a unit for distances, elevations, speeds, and
  times. "Filterable properties" lists the properties in the database and what
  each holds (the most common values, or the range of the numbers). The value
  box lists the property's values, and anything else can be typed. The count of
  activities follows the filter as it's edited. The map changes on Save, and
  Cancel leaves the layer as it was. "Remove layer" is in this window too, and
  asks before it removes anything.

  <p align="center">
    <img src="images/edit-layer.png" alt="The Edit layer window: a name, a gradient, and a filter built from two conditions" width="560">
    <br>
    <sub><em>A layer for walks and dog walks, with its own gradient and a filter of two conditions.</em></sub>
  </p>
- Shared and local layers: a shared layer is stored in the database (see
  [Shared layers](#shared-layers)), and everyone who opens the Web UI gets
  it. It starts hidden in a browser which hasn't had it before, other than "All
  activities". Whether a layer is hidden is each browser's own, and is never
  saved. A local layer, marked with one person (an icon), is stored in that
  browser. It isn't shown to anyone else, or on your other devices.
  With write access, the button says "Add layer", and "Sharing" in the window a
  layer is edited in chooses between "Shared" and "Local". A new layer starts as
  shared, and changes to shared layers are saved as they're made. To share a
  local layer, edit it and choose "Shared". Without write access, the button
  says "Add local layer", and so do the windows it opens: new layers are local,
  and shared layers can be hidden and moved for that browser, but not changed
  or removed. If the server has a passphrase, the window has a button to unlock.
- Unlock: the lock button at the top of the panel, shown if the server has
  a passphrase (see [Write access](#write-access)). It asks for the
  passphrase, which also covers uploads from the page. The page stays unlocked
  until the tab is closed, or until the lock button is clicked again.
- Zoom to visible layers: moves the map to hold everything in the layers and
  GPX files that are shown.
- Dates: which days to show activities from, in every layer. Pick a range from
  the list (eg: "Last 30 days", "This year"), or "All dates". A range such as
  "Last 30 days" moves along with the days, and is still the last 30 when the
  page is opened again. Days are your browser's, in its time zone. An activity
  done somewhere else is counted on the day it was where the browser is.
- Custom range: "Custom range..." in the list of dates shows a start date and an
  end date. They offer the days from the first activity to the last. Both
  dates are inclusive: the range takes in the whole of its start day and the
  whole of its end day. On a computer, a date is typed as `YYYY-MM-DD` or picked from a
  calendar which dims the days outside that range. A phone or tablet uses its own
  date picker.
- Basemap: the built-in basemaps, and your own. "Add a raster basemap..." in
  the list opens a window for a name and a raster tile URL, which is saved in
  that browser. A saved basemap in use has a pencil button beside the list, to
  change or remove it.
- Copy link: the share button at the top of the panel (or under its menu with
  `serve --render`). Copies a link which opens the page at this part of the
  map. The link looks like `http://localhost:8080/#map=12.5/45.1/-93.2`. It
  names the place only, not the layers or dates.
- Export heatmap image: under the share button too, with `serve --render`.
  Drag a box over the part of the map to have in the image, or click "Use
  visible area". The image is downloaded as `induction.png`. It holds the
  heatmap layers that are shown, for the same dates, without the basemap or
  GPX files. Its longer side is 2000 pixels.

  <p align="center">
    <img src="images/export-image-bar.png" alt="The bar shown while picking the area to export" width="480">
  </p>
- View GPX files: pick "GPX file..." under "Add layer" to draw the tracks,
  routes, and waypoints of `.gpx` or `.gpx.gz` files. This is for viewing only:
  the files are read in the browser, and aren't uploaded or stored. Each file is
  a row in the layer list, marked `GPX`. It can be dragged
  above or below the heatmap layers, and is drawn in that order. Its row has a
  button to zoom to it, a pencil button for its name and color, and an X button
  to remove it. The files are gone when the page is reloaded. Up to 100 files of
  24 MiB each, and 500,000 points in all, can be shown at once.

If the page can't reach the server, a line at the bottom of the map says so,
and the page keeps trying. When the server answers again, the line goes away
and the map is drawn again. If the server was restarted since the page was
opened, the line says so and offers "Reload", as the page may be from another
version or have other options. The page never reloads by itself.

It learns both from `GET /api/server`, which is never gated and answers
`{"started": "...", "data": 123}`. `started` is a random value made when the
server starts. `data` is a number which changes when anything in the database
changes.

If activities are added while the page is open (eg: with `induction import`, a
fetch, or an upload from another browser), the page notices within about a
minute, or when its tab is shown again, and draws the map again with them. The
count and the dates follow. During a long import it does so no more often than
once in 30 seconds. The same goes for a mask or setting which is changed (eg:
with `induction mask`): the server uses it at once, and an open page draws the
map again within about a minute.

The gear button at the top of the panel opens the Settings window. Each change
takes effect as it's made:

- Theme: Auto, Light, or Dark (the default basemap and gradient follow it).
- Zoom buttons: On or Off (Off takes the + and - buttons off the map. The mouse
  wheel, a pinch, and the keyboard still zoom).
- Tilt and rotate: On or Off (Off keeps the map flat and north up).
- Starting view: Last view or All activities. Sets where the map opens: Last
  view returns to where it was left, and All activities fits every activity.
- Units: Metric or Imperial. Sets what distance and elevation gain are shown in
  when the map is clicked (with `--inspect`). It also sets the unit which a
  new condition in the filter builder starts with, the unit of the numbers
  under "Filterable properties", and whether the premade climbing filter is in
  meters or feet. It starts as Imperial if the browser's language is US
  English. A typed filter can name a unit (eg: `mi`, `ft`, `mph`). A number
  without one is in the stored unit (`km`, `m`, `kmh`, or `s`).
- Editor links: On or Off (On gives each layer a button for using it in the
  JOSM or iD OpenStreetMap editors, or for copying its tile URL).

<p align="center">
  <img src="images/settings.png" alt="The Settings window" width="416">
</p>

With Editor links on, the other program gets the layer's filter and gradient,
and the view's dates. JOSM has to be running on the same computer with remote
control enabled. iD records the tile URL in each changeset, which is public.
That URL holds this server's address, and the layer's filter and dates. Because
`openstreetmap.org` is HTTPS, browsers only let iD load tiles when Induction is
served over HTTPS or on `localhost` (`127.0.0.1` / `[::1]`). At any other
address "Open in iD" is turned off.

If Induction runs on another computer (eg: a NAS) over plain HTTP, there are
three ways around that:

- Use JOSM. It isn't a web page, so it loads tiles from any address.
- Open the Web UI through an SSH tunnel, so that its address is `localhost`:

  ```bash
  ssh -L 8080:127.0.0.1:8080 user@server
  ```

  Then open `http://localhost:8080`. To the browser this is another site, so
  the view, local layers, and settings stored for the server's own address
  aren't there.
- Put HTTPS in front of Induction: a reverse proxy with a certificate that
  browsers trust. The Web UI builds tile URLs from the address it was opened
  at, so nothing in Induction needs to be set. The tile URL which iD records in
  public changesets then holds that HTTPS name.

The view (map position, layers, dates, and basemap) is stored in the browser's
local storage, and comes back when the page is opened again. So are the
settings and the saved basemaps. The page address doesn't change as the map
moves. If two tabs are open, the view that changed last is
the one that's stored.

If two tabs or two browsers change the shared layers at once, both changes are
kept: each sends only what it changed, on top of what the server has by then. A
layer removed in one isn't put back by the other. If it was being edited there,
it stays in that browser, and isn't shared. If the server has no shared layers at
all (eg: a new database), the ones a browser had stay stored there, not shared,
and All activities goes back to its default gradient.

The view also holds which layers are shared ones, whether each is hidden, and
the order of the list once a browser has the layers (reordering shared layers
with write access saves the default order for new visitors). A browser asks for
the shared layers when the page opens and when you return to its tab. The page
ignores `shown` in the shared records, and always sends it as `true` for
"All activities" and `false` for the rest. The
passphrase is stored in the tab's session storage, and nowhere else.

These `serve` flags turn on optional parts:

- `--upload`: the upload dialog and the `/upload` endpoint.
- `--render`: "Export heatmap image", under the share button, and the
  `/render` endpoint, for an image of any bounds. See [Images](#images).
- `--inspect`: click the map to list the activities at that point.
- `--fetch`: the `/fetch/{source}` endpoints for Garmin, intervals.icu, and Ride
  with GPS. With write access and the keys of at least one of them, the page
  also has a "Fetch new activities" button. See
  [Fetching from the page](importing.md#fetching-from-the-page).
- `--cors`: let pages of other websites read from this server. Reading only;
  any site you visit can then read the heatmap, the activities' properties, and
  with `--inspect` their tracks, even from a server that listens on this
  computer only.

The first four can also be turned on with variables. See
[Environment](manual.md#environment).

With `--inspect`, a click on the map lists the activities at that point, and
draws them over the heatmap:

<p align="center">
  <img src="images/inspect.png" alt="A list of the activities at a clicked point, with their tracks drawn over the heatmap" width="286">
  <br>
  <sub><em>The activities through one point on the Shelden Trails, with their tracks drawn in blue.</em></sub>
</p>

Uploads, fetches, and saving layers need write access. See
[Write access](#write-access).

## Offline use

The page works with no internet connection. Its map library (MapLibre GL JS)
and fonts are in the `induction` binary, and come from the same server as the
heatmap.

The basemap is the exception. Its style, tiles, and labels come from its
provider: OpenFreeMap, CARTO, or the address of a raster basemap you added.
The browser asks for them directly, so the provider sees which area you're
looking at. "Dark (Blank)" and "Light (Blank)" ask for nothing.

If the basemap can't be loaded, the page says so at the bottom of the map. The
heatmap is still shown, and everything else keeps working:

- If the basemap's style doesn't arrive within 5 seconds, the heatmap is drawn
  on a plain black or white background, to match the theme.
- If only its tiles are missing, the parts of the map which did load stay.

The page tries again after 5 seconds, then waits longer each time, up to a
minute. The basemap appears when it can be reached again.

Fetching activities from intervals.icu, Garmin Connect, or Ride with GPS needs a
connection. Importing files doesn't.

## Tiles

Tiles are served at `/tile/{z}/{x}/{y}` as 512 px PNGs. Add `@small` for 256 px
or `@2x` for 1024 px, eg: `/tile/12/1090/1503@2x`.

JOSM and iD lay tiles out on a 256 px grid, and iD's `{r}` token adds `@2x` on a
high-density screen. For programs like these, add `?grid=256`. With it, no
suffix is a 256 px tile and `@2x` is 512 px. `@small` can't be used with
`grid=256`, and is a `400 Bad Request`. `grid=512` is the default, and any
other value is a `400 Bad Request`.

Tiles go 4 zoom levels deeper than the deepest stored zoom level, which is 16
by default. So tiles are served up to zoom 20. A tile past the deepest stored
zoom is drawn from that zoom's data, as lines one pixel wide, not as an
enlarged image. Each level deeper shows the stored data at twice the size, so
the lines get no more detailed than what was stored. With `grid=256`, tiles go
one zoom level deeper (zoom 21 by default), as a 256 px tile there shows the
same detail as a quarter of a 512 px tile one level up. A tile deeper than that
is a `404 Not Found`.

A tile with no activity data is a `204 No Content`. Some clients (eg: JOSM)
show that as a failed tile. Add `?empty=png` to get a transparent PNG instead.

The query parameters `filter`, `before`, and `after` select which activities
are drawn. `color` takes the name of a built-in palette, and `gradient` takes a
custom gradient.

Lines are one pixel wide. `line` draws them wider: a whole number from 1 to 4,
in pixels of the tile (anything else is a `400 Bad Request`). It's for programs
which don't show a tile pixel for pixel. JOSM scales tiles to fit its own zoom,
and a line one pixel wide fades or loses pixels when it's scaled down, so the
layer the page sends to JOSM has `line=2`. A wider line takes the highest count
of the lines it covers, and is never drawn into a [mask](heatmaps.md#privacy). At
a tile's edge a line isn't widened into the next tile.

## Images

With `serve --render`, `/render` draws one PNG of any part of the map:

- `bounds`: the edges, as `west,south,east,north` in degrees.
- `width` and `height`: the size in pixels, from 1 to 3000 each.
- `filter`, `before`, `after`, and `color` or `gradient`: as for tiles.

## Write access

Looking at the map is never gated. Everything that writes through the web
server is: uploads (`/upload`), fetches (`/fetch/{source}`), and saving layers
(`PUT /api/layers`). Induction is for one person, so there are no accounts. One
passphrase, in the environment variable `INDUCTION_PASSPHRASE`, covers all of
it.

By default (`serve --write-access auto`), the server works out one of three
modes when it starts, and logs it in one line:

- passphrase: `INDUCTION_PASSPHRASE` is set (and not empty). A write needs the
  header `Authorization: Bearer <passphrase>`.
- open: `INDUCTION_PASSPHRASE` isn't set, and the server listens on a loopback
  address only (`127.0.0.1`, the default, or `::1`, or `localhost`). Writes need
  nothing. From a browser, they're only taken from a page on this computer, so
  that another website can't write through your browser.
- off: `INDUCTION_PASSPHRASE` isn't set, and the server listens on any other
  address. Writes are refused with `403 Forbidden`.

The Docker image runs `serve --host 0.0.0.0`, so it starts with writes off.
Set `INDUCTION_PASSPHRASE` (eg: `docker run -e INDUCTION_PASSPHRASE=...`) to
turn them on.

To choose the mode rather than have it worked out, use `--write-access`. The
log line then says the mode was chosen.

- `--write-access auto`: the default (the mode is worked out as above).
- `--write-access passphrase`: writes always need the passphrase (if
  `INDUCTION_PASSPHRASE` isn't set or is empty, the server stops with an
  error, rather than starting with writes open).
- `--write-access open`: writes need nothing, on any listen address (for a
  server behind a reverse proxy which has its own login, so that the proxy
  decides who gets in). The server logs a warning when it starts. If
  `INDUCTION_PASSPHRASE` is also set, the server stops with an error, since
  the two ask for different things.
- `--write-access off`: no writes through the web, even with a passphrase set
  (for a read-only server). `--upload` and `--fetch` still add their endpoints,
  but they answer `403 Forbidden`.

A wrong passphrase is logged as a warning, without what was sent. Other
refused writes aren't logged unless `-v` is given.

Chosen `open` still refuses a write that another web site makes your browser
send. If a request has an `Origin` header, its host and port must match the
request's `Host` header, or the `X-Forwarded-Host` header that a proxy adds.
Otherwise the answer is `403 Forbidden`. A request without an `Origin` header
(eg: from `curl` or a script) is taken. Caddy passes the browser's `Host` on as
it is. nginx doesn't by default, so add `proxy_set_header Host $http_host;` or
`proxy_set_header X-Forwarded-Host $http_host;` to its `location` block.

After a wrong passphrase, every write with a passphrase is refused with `429
Too Many Requests` until a wait has passed. The `Retry-After` header says how
many seconds are left. The wait is 1 second after the first wrong passphrase,
and doubles with each one after that, up to 5 minutes. An attempt during the
wait isn't checked, and doesn't make the wait longer. A right passphrase after
the wait starts it over at 1 second. The wait is held in memory, so a restart
clears it.

`POST /api/unlock` checks a passphrase, and does nothing else. It answers `204
No Content` if the passphrase is right (or the mode is open), `401
Unauthorized` if it's wrong or missing, `429 Too Many Requests` during a wait,
and `403 Forbidden` if writes are off. The web page uses it to check a
passphrase before keeping it.

The server speaks plain HTTP only, so a passphrase sent over the internet can
be read along the way. If the server is reachable from outside your network,
put a proxy which handles TLS in front of it, such as Caddy or nginx.

With a proxy in front of a server which listens on `127.0.0.1`, always set a
passphrase, or choose a mode with `--write-access`. Otherwise the server works
out that it's open, as every request the proxy passes on comes from this
computer. If the proxy then doesn't pass on the browser's `Host` (nginx doesn't
by default), anyone who can reach the proxy can write, with a program such as
`curl`.

## Shared layers

The web page stores local layers in the browser. Shared layers are
the same records, stored in the database and shown to every visitor. Reading
them is never gated, and saving them needs write access.

- `GET /api/layers`: `{"layers": [...], "version": 3}`. The layers are in list
  order (the first is drawn on top). They are `null` if no layers were ever
  shared.
- `PUT /api/layers`: replaces the whole list with the one in the body, which
  has the same form. It answers with the list as it was stored, and its new
  version.

The version is 0 until the layers are first saved, and goes up by one with
each save. It's stored in the database, so it survives a restart. It lets two
tabs (or two people) save without one quietly undoing the other:

- If the body has a `version`, the list is saved only if that's the version
  saved now. If it isn't, someone else saved in between. Nothing is saved, and
  the answer is `409 Conflict` with the list and version that are saved now,
  in the same form as `GET`. Merge, and send it again with that version.
- If the body has no `version`, the list is replaced whatever the version is
  (eg: from a script).
- `version` must be a whole number from 0 up. Anything else is a
  `400 Bad Request`.

Each layer is:

```json
{"id": "rides", "name": "Rides", "filter": "activity_type = cycling",
 "color": "blue-red", "gradient": null, "shown": true}
```

- `id`: 1 to 64 of the letters, digits, `_`, and `-`. Each is used once. The
  layer `all` ("All activities") must be in the list, with no filter.
- `name`: 1 to 100 characters, with no control characters. Spaces at either end
  are removed.
- `filter`: a [filter](heatmaps.md#filters) of up to 4096 bytes and 32
  conditions, or `null`.
- `color`: the name of a built-in palette, or `null`.
- `gradient`: a custom gradient of up to 1024 bytes, or `null`. Only one of
  `color` and `gradient` can be set. With neither, the page uses the default
  for the theme.
- `shown`: `true` or `false`. The page doesn't use it: whether a layer is
  shown is each visitor's own choice, stored in their browser. It's here for
  other programs that read the list.

Every field of a layer must be there, and no others. A list has at most 33
layers, and the body at most 16 KiB. If anything is wrong, nothing is saved,
and the answer is `400 Bad Request` with a message that names the layer (or
`413 Payload Too Large`, if the body is too long). The body is checked before
the version, so a body with a mistake in it is a `400`, never a `409`.

The shared layers can also be listed and changed from the command line, with
`induction layers` (see the [manual](manual.md#induction-layers)). Each change
counts as a save, so a running server sees it at once, and an open page merges
it at its next save:

```bash
induction layers add Rides --filter "activity_type = cycling" --color blue-red
induction layers list --json > layers.json
induction layers import layers.json
```

# Adding activities

> This documentation is AI-generated. Claude, an AI tool from Anthropic, wrote it during Induction's development, directed by the project's author.

This covers every way to get activities into an Induction database: importing
files from the command line, uploading them from the browser, and pulling them
from intervals.icu, Garmin Connect, and Ride with GPS. It also covers how
duplicates are handled. See the [manual](manual.md) for every option of each
command.

## Import activities

To import an entire directory of activities in parallel, run the following
command:

```bash
induction import path/to/activities/
```

If you're pulling from a [Strava bulk data export], include metadata such as the
gear you used and the weather with `--join`:

```bash
induction import \
    strava_export/activities/ \
    --join strava_export/activities.csv
```

`--join` takes any CSV laid out the same way, not only Strava's. See
[Extra properties from a CSV](#extra-properties-from-a-csv).

Run the same command again whenever the directory changes. Induction imports
the new files, reads the changed ones again, and skips the rest. To also remove
activities whose files are gone, add `--prune`. See
[Importing a directory again](#importing-a-directory-again) for the details.

A large import can take a while. To see how far it is, add `--progress`:

```bash
induction import --progress path/to/activities/
```

The files to read are counted first. Files that haven't changed since they
were imported are skipped, and aren't in the count. Then a line on stderr
shows the files read out of that count, the percent done, the activities
imported, the failures, the time taken, and an estimate of the time left. On a
terminal, the line is updated in place. If stderr isn't a terminal (eg: a log
file), a line is printed every 10 seconds instead.

By default, the database is called `induction.sqlite3`. Change the name or location
with `--db`:

```bash
induction --db /somewhere/else/heatmap.db import ...
```

To add properties from a CSV to activities, import them from the command line.
Uploads don't take a CSV.

You can also import activities from your browser. This doesn't run in parallel,
so it's much slower than importing from the command line:

1. If the server can be reached from other computers, set a passphrase. See
   [Write access](web.md#write-access).

   ```bash
   export INDUCTION_PASSPHRASE=xyz123...
   ```

2. Uploads are disabled by default. To enable them, start the server with
   `--upload`:

   ```bash
   induction serve --upload
   ```

3. Go to `http://localhost:8080`, click "Add activity files", and drag files
   into the window. If a passphrase is set, the page asks for it first.

An upload is stored under its file name. If another file with that name was
uploaded before, the start times decide. If an activity in it starts at the same
time as a stored one, it's the same file, and replaces the earlier one. If not,
both are kept, and the new one is stored as `upload:<file name> (2)`. An
activity with no start time is only the same if its points are. (Two with no
start time and no track to speak of, a single point each, count as the same.)

Induction reads GPX, TCX, and FIT files, each optionally gzipped (eg:
`ride.fit.gz`). For anything else (eg: KML, KMZ, GeoJSON, NMEA logs), convert
it to GPX first. [GPSBabel](https://www.gpsbabel.org/) handles most formats.

```bash
gpsbabel -i kml -f track.kml -o gpx -F track.gpx
```

A file can be up to 64 MiB, measured uncompressed. A `.gpx` that isn't gzipped
has no limit, so unpack a `.gpx.gz` that is larger than that first.

[Strava bulk data export]: https://support.strava.com/en-us/articles/15401919-exporting-your-data-and-bulk-export

## Extra properties from a CSV

`--join <CSV>` adds properties to activities from a CSV file. The CSV can come
from anywhere:

- A Strava bulk export, which has an `activities.csv`.
- Another program's export. For example, [rubitrack-export] writes an
  `induction.csv` when it's run with `--induction`.
- A spreadsheet or script of your own, with whatever you want to filter by (eg:
  which bike, who you rode with, or which event it was).

The CSV needs a header row, and a column named `filename`. Every other column
becomes a property. For example, with the CSV at `rides/extra.csv`:

```csv
filename,Bike,Ridden With,Race,Tire Width
2026/morning.gpx,Gravel bike,Alex,false,45
2026/race-day.fit,Road bike,,true,28
```

```bash
induction import rides/ --join rides/extra.csv
```

Then [filters](heatmaps.md#filters) can use the new properties:

```bash
induction activities --filter 'bike = "Gravel bike" && tire_width > 40'
```

If the CSV has a column named `Activity Gear` or `Equipment`, "Add layer" on the
page offers a filter for each value in it.

Activities fetched from intervals.icu or Ride with GPS carry their gear's name
as `activity_gear` (and its id as `gear_id`). Garmin Connect gives no gear. So
if your bikes come from a CSV column named `Equipment` and from a fetch, the
same bike is in `equipment` on some activities and in `activity_gear` on
others. "Add layer" covers that: where the name is the same in both, it offers
one filter over the two properties. Where the names differ (eg: "Gravel bike"
in the CSV, "Salsa Warbird" at the service), write the filter with both:

```
equipment = "Gravel bike" || activity_gear = "Salsa Warbird"
```

Or name the CSV column `Activity Gear` and use the service's names in it, so
that there is one property.

How the CSV is read:

- `filename`: the activity file's path, relative to the directory the CSV is in.
  The files must be in that directory or below it. Write the path as it's named
  on disk, including upper and lower case and any `.gz`, with no `./` in front.
- Column names: stored in lowercase, with underscores for spaces ("Average
  Temperature" becomes `average_temperature`).
- Values: numbers, `true`, and `false` are stored as such, and other text as
  text.
- Empty cells: left out, so the activity doesn't get that property from the CSV.
- A column with the name of a property the file already has (eg:
  `total_distance`): the CSV's value replaces the file's.
- `activity_type`: sets the activity's type, and wins over `--activity-type`
  (known spellings are stored under their standard name, eg: `Ride` as
  `cycling`; see [Activity types](activity-types.md)).
- `activity_id`: only for Strava's IDs. The activity is stored as `strava:<id>`,
  so importing a newer export from another folder doesn't add it again. Give an
  ID of your own another column name, eg: `my_id`.

A CSV doesn't need a row for every file. A file without a row is imported
without extra properties. A row which matches no file is ignored without a
message, so if a property is missing, check the `filename` first. If a file has
more than one activity in it, they all get the properties of its row.

One import takes one CSV. To use several, combine them into one first.

After editing the CSV, run the same import again with `--join`. The files whose
rows changed are read again, even if the files themselves didn't change. See
[Importing a directory again](#importing-a-directory-again) for what happens
when a cell or row is removed.

[rubitrack-export]: https://github.com/c0nsumer/rubitrack-export

## Importing a directory again

To add new activities to the database with the CLI, use the `import` command:

```bash
induction import path/to/activities/
```

A GPX file with more than one track (eg: a full history exported from another
app) imports as one activity per track. A TCX file with more than one activity,
or a multi-sport session (eg: a triathlon), imports as one per activity. Each
one after the first is stored as `<file>#<n>`, where `n` is its position in the
file.

Running `import` again on the same directory brings the database up to date
with it:

- A new file is imported.
- A file that has changed is read again. What it holds now replaces everything
  that was stored for it, including tracks that a file no longer has.
- A file that hasn't changed is skipped without being opened.
- A file that is gone keeps its activities, unless you add `--prune`.

Induction records the size, modification time, and SHA-256 hash of every file
it reads. If the size and time of a file are as recorded, the file is
unchanged. If not, Induction hashes the file. If the hash is as recorded, only
the new time is recorded. If not, the file is read again. A file whose time is
in the future, or within two seconds of the import, is hashed again by the next
import, since it could change again without its time changing.

Files with nothing to import are recorded too (eg: a TCX file of an indoor ride
with no positions), so they aren't parsed on every import. A file that can't be
read is tried again on every import. If a file that was imported can't be read
anymore, what is stored for it is kept, and the file is counted under `failed`.
That includes a file that is empty, or isn't the kind of file its name says
(eg: a `.gpx` file with no `<gpx>` element), as an interrupted copy can leave.
A real GPX, TCX, or FIT file that has no tracks in it is different: it isn't
an error, and if it was imported before, its activities are removed.

With `--join`, the CSV row of each file is compared as well. If the row has
changed, the file is read again, and its activities get exactly the properties
of the new row: a cell that is now empty removes that property. If the row is
gone from the CSV, the activities lose the properties the row gave them.
Without `--join`, no rows are compared, and every file keeps the row it was
last imported with. So leaving `--join` off once doesn't remove any properties.
A CSV with no `filename` column is an error, and nothing is imported or changed.

`--activity-type` and `--trim` apply to the files an import reads. Activities
from unchanged files keep the type and trim they have.

Virtual and indoor activities are imported, with the property `virtual: true`.
`--skip-virtual` skips them for one run. The next import without it re-reads any
files that may have had a virtual activity skipped, and imports those
activities. Giving `--skip-virtual` later doesn't remove virtual activities that
are already imported.

```bash
induction import path/to/activities/ --prune
```

`--prune` removes the activities that were imported from files under the given
directory, if those files no longer exist. Each one is logged. It never removes
uploads, or activities fetched from Garmin, intervals.icu, or Ride with GPS.
Files from a Strava export are files like any other, and are pruned. It never
removes activities imported from another directory. To keep an unmounted disk or
a mistyped path from emptying the database, if the directory is missing or has
no activity files (`.gpx`, `.tcx`, `.fit`, or those with `.gz`) in it, `--prune`
stops with an error and removes nothing. `--reset` does the same check before it
removes anything.

Symbolic links aren't followed, to a file or into a directory. If a directory
that was imported is replaced by a link, its files look unchanged to `--prune`,
and their activities are kept.

The import ends with a summary:

```
finished import from "/path/to/activities" imported=3 updated=2 skipped=120 duplicates=1 failed=0 pruned=4
```

- `imported`: activities stored that weren't stored before.
- `updated`: activities stored again, because their file or its CSV row changed.
- `skipped`: unchanged files, files that aren't activities, and tracks with
  nothing to import.
- `duplicates`: activities not stored, because the same activity is already
  stored under another name.
- `failed`: files and tracks that couldn't be read.
- `pruned`: activities removed by `--prune`.

If anything was skipped, a second line says why, with a count for each reason:

```
skipped: 4387 files which aren't activity files; 1148 files or tracks with nothing to import (no positions)
```

With `--skip-virtual`, the last reason reads "(no positions, or a virtual
activity)", as the two aren't counted apart.

If `failed` is more than 0, the import exits with status 1. Everything that
could be read is still imported first. A file that stays unreadable fails
every run, so a script should expect status 1 until the file is fixed or
removed.

## Duplicates

Each activity is stored under a name: the file's path, `upload:<file name>`,
`strava:<id>`, and so on. Importing a name that's already stored replaces it or
skips it, so every source is safe to run again (two different activities
uploaded with the same file name are both kept; see
[above](#import-activities)). `induction import` replaces it if the file has
changed, and skips it if not.

Induction also notices the same activity under another name (a copy at another
path, a renamed file, or the same recording from two sources). Two checks run
when an activity is stored. The exact one always runs, and the fuzzy one is on
unless you turn it off:

- **Exact**: the activity's points are rounded to 6 decimal places and hashed.
  If an activity with the same hash is already stored, the new one is skipped.
  An activity with fewer than two distinct points has no hash, and is never
  matched this way.
- **Fuzzy**: catches the same recording exported by two programs (eg: the
  original FIT file and a GPX made from it), which usually differs slightly at
  every point. An activity is skipped if it matches a stored one on all of
  these:
  - The first and last points were recorded within 2 seconds of the other's.
  - The first points are within 5 m, and the last within 25 m.
  - The track lengths are within 0.5% (or 25 m).
  - The points a quarter, half, and three quarters of the way along are within
    100 m.

  Activities without timestamps are never matched this way.

A match from either check isn't imported, and is counted under `duplicates` in
the import summary. To see what was skipped, which check matched each one
(`exact` or `fuzzy`), and which activity was kept:

```bash
induction activities --duplicates
```

Of two matching files that are new in the same import, the one whose path sorts
first is kept. Otherwise, the one that was imported first is kept.

`induction import` keeps this up to date as files change. If a file changes
into a duplicate of another activity, what was stored for it is removed, and it
is counted under `duplicates`. If a file was skipped as a duplicate, and the
activity it matched then changes or is removed, the file is imported.

Two devices recording the same ride from start to finish match the fuzzy check
too, so only one is kept. To keep both, turn the fuzzy check off:

```bash
induction import --fuzzy-duplicates=false path/to/activities/
```

Like `--trim`, the setting is stored and applies to later imports, uploads, and
fetches. It can also be changed without importing, with
`induction config set fuzzy_duplicates false`. Turn it on again with
`--fuzzy-duplicates` (or `induction config set fuzzy_duplicates true`).

When the fuzzy check is turned off, `induction import` reads the files which
were skipped as fuzzy duplicates, and imports them. Turning it back on never
removes activities which are already stored: it applies to files as they are
read, and an import doesn't read unchanged files again.

## HTTP upload

To enable HTTP uploads, run the server with the `--upload` flag. You can then `POST`
any file that Induction imports on the command line to the `/upload` endpoint,
using `multipart/form-data` encoding. The limit is 15 MiB for each request.

```bash
# Needed unless the server listens on localhost only. See Write access.
export INDUCTION_PASSPHRASE=xyz123...

induction serve --upload

curl -X POST \
  http://induction.example.com/upload \
  --header "Authorization: Bearer $INDUCTION_PASSPHRASE" \
  --form file=@activity.gpx
```

## intervals.icu API integration

[intervals.icu](https://intervals.icu) aggregates activity data from sources
such as Garmin, Wahoo, and Strava, and exposes it through a single API. To get
an API key, go to intervals.icu and select Settings -> Developer Settings.
For more information, see
[API access to intervals.icu](https://forum.intervals.icu/t/api-access-to-intervals-icu/609).

This is a pull-based source: trigger a fetch on the command line or over HTTP to
pull new activities. Both paths deduplicate imported activities and are safe to
re-run.

```bash
export INTERVALS_ICU_API_KEY=API_KEY \
       INDUCTION_PASSPHRASE=PASSPHRASE

# Import activities from the last 30 days (or use "all" for everything)
induction fetch intervals-icu --lookback 30

# Start the server with the fetch endpoint enabled
induction serve --fetch

# Trigger an import of the last 30 days
# (note the dot in /fetch/intervals.icu, versus intervals-icu on the CLI)
curl -X POST \
  "https://induction.example.com/fetch/intervals.icu?lookback=30" \
  --header "Authorization: Bearer $INDUCTION_PASSPHRASE"
```

Due to Strava API limitations, activities sourced _solely_ from Strava aren't
available for import through intervals.icu. An activity that was uploaded to
both Garmin and Strava is accessible.

To configure the earliest date to pull activities, set `fetch_cutoff`. This can
be helpful if you want to first import from local files, and then set up the
intervals API for future activities.

```bash
induction config set fetch_cutoff 2026-01-01
```

A running server uses the change at once.

## Garmin Connect API integration

Garmin offers a [Personal API](https://developer.garmin.com/gc-developer-program/personal/personal-api/)
for accessing your own data. Create a key on the Personal API Key page in Garmin
Connect.

API keys have an expiration (between 30 days and 1 year) and can't be refreshed,
so you'll need to create a new one when it expires.

```bash
export GARMIN_API_KEY=API_KEY \
       INDUCTION_PASSPHRASE=PASSPHRASE

# Import activities from the last 30 days
induction fetch garmin --lookback 30

# Start the server with the fetch endpoint enabled
induction serve --fetch

# Trigger an import of the last 30 days
curl -X POST \
  "https://induction.example.com/fetch/garmin?lookback=30" \
  --header "Authorization: Bearer $INDUCTION_PASSPHRASE"
```

Activities without GPS data are skipped. Virtual and indoor activities that
have positions are imported, with the property `virtual: true`. Activities
already imported via intervals.icu are deduplicated. Those from a Strava export
are caught if their points are the same, or by the
[fuzzy check](#duplicates) if they're the same recording. To skip the
downloads as well, use `fetch_cutoff` if your history overlaps.

## Ride with GPS API integration

[Ride with GPS](https://ridewithgps.com) has an API which anyone with an account
can use. It needs no paid plan. Only the trips you've recorded are fetched.
Planned routes aren't, as they haven't been ridden.

As of this writing (2026-Dec-18), this is built from the
[Ride with GPS API documentation](https://ridewithgps.com/api/v1/doc), and
works with the service.

You'll need an API key and an authentication token. Both come from the
[API clients page](https://ridewithgps.com/api/api_clients) of your account:
create an API client to get the key, and then create a token for it. The page
also shows an API secret. Induction doesn't use it, and it isn't the token.

```bash
export RIDEWITHGPS_API_KEY=API_KEY \
       RIDEWITHGPS_AUTH_TOKEN=AUTH_TOKEN \
       INDUCTION_PASSPHRASE=PASSPHRASE

# Import trips added or changed in the last 30 days
induction fetch ridewithgps --lookback 30

# Start the server with the fetch endpoint enabled
induction serve --fetch

# Trigger an import of the last 30 days
curl -X POST \
  "https://induction.example.com/fetch/ridewithgps?lookback=30" \
  --header "Authorization: Bearer $INDUCTION_PASSPHRASE"
```

`--lookback` goes by when a trip was added or changed on Ride with GPS, not by
when it was ridden. So an old ride which was uploaded late is still found. To
bring in your whole library the first time, use `--lookback all`.

`fetch_cutoff` goes by when the trip was ridden. If it's set, older trips are
left out.

A trip is imported once. Editing or deleting it on Ride with GPS later doesn't
change what's in Induction.

Each trip is downloaded as a FIT file. If it was uploaded as a FIT file and
hasn't been edited, that's the file your device recorded. So if the same
recording also came from Garmin Connect or your own files, it's recognized as a
duplicate. Other copies of the recording are caught by the
[fuzzy check](#duplicates).

The title, activity type, device, visibility, gear, calories, and the heart
rate, power, and cadence figures come from Ride with GPS.

> [!IMPORTANT]
>
> As the trips are your own, they include the parts inside your Ride with GPS
> privacy zones. To hide places in Induction, use
> [masks](heatmaps.md#privacy) or `--trim`.

## Fetching from the page

With `serve --fetch`, write access, and the keys of at least one service in the
server's environment, the page has a "Fetch new activities" button at the top
of the panel.
It asks each service which has keys for the last 30 days, one service after
another, and says what each one gave. The page is told which services have
keys, and never a key.

A fetch which has started is finished by the server, whether or not the page
(or the `curl` which asked) waits for it. From the page, the other services are
only asked while the page stays open.

`POST /fetch/{source}` answers a line of text (eg: `ingested 3 activities`). To
a request with `Accept: application/json` it answers
`{"added": 3, "failed": 0}`, or `{"error": "..."}`. The status codes are the
same either way.

## Scheduled fetches

Induction doesn't have a scheduler. To fetch regularly, have your operating
system run `induction fetch`. It's fine to do this while the server is running,
and an open page shows the new activities within about a minute.

Once a day is plenty for most people. The default lookback of 30 days is a good
fit, as activities which are already stored aren't downloaded again. So if the
computer is off for a week, the next fetch catches up.

Put the fetch in a script. A scheduler doesn't read your shell's settings, so
the script has the credentials and full paths in it. For example, as
`/home/me/bin/induction-fetch`:

```bash
#!/bin/sh
export GARMIN_API_KEY=API_KEY
export RIDEWITHGPS_API_KEY=API_KEY
export RIDEWITHGPS_AUTH_TOKEN=AUTH_TOKEN

status=0
for source in garmin ridewithgps; do
    /usr/local/bin/induction --db /home/me/induction.sqlite3 fetch "$source" || status=1
done
exit $status
```

As it holds your credentials, make it readable only by you:

```bash
chmod 700 /home/me/bin/induction-fetch
```

Run it once by hand, and then schedule it with one of these.

Linux, with cron: run `crontab -e`, and add a line. This one runs at 04:30 every
day, and keeps the output in a log. If the computer is off at that time, cron
skips that day.

```
30 4 * * * /home/me/bin/induction-fetch >> /home/me/induction-fetch.log 2>&1
```

Linux, with a systemd timer: this catches up after the computer was off. Make
`~/.config/systemd/user/induction-fetch.service`:

```ini
[Unit]
Description=Fetch activities into Induction

[Service]
Type=oneshot
ExecStart=/home/me/bin/induction-fetch
```

Then make `~/.config/systemd/user/induction-fetch.timer`:

```ini
[Unit]
Description=Fetch activities into Induction every day

[Timer]
OnCalendar=*-*-* 04:30
Persistent=true

[Install]
WantedBy=timers.target
```

Turn it on with the first command here. The second lets it run when you aren't
logged in, and the third shows what it did:

```bash
systemctl --user enable --now induction-fetch.timer
loginctl enable-linger
journalctl --user -u induction-fetch
```

macOS, with launchd: if the Mac is asleep at that time, this runs when it wakes.
Make `~/Library/LaunchAgents/local.induction-fetch.plist`:

```xml
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>local.induction-fetch</string>
    <key>ProgramArguments</key>
    <array>
        <string>/Users/me/bin/induction-fetch</string>
    </array>
    <key>StartCalendarInterval</key>
    <dict>
        <key>Hour</key>
        <integer>4</integer>
        <key>Minute</key>
        <integer>30</integer>
    </dict>
    <key>StandardOutPath</key>
    <string>/Users/me/Library/Logs/induction-fetch.log</string>
    <key>StandardErrorPath</key>
    <string>/Users/me/Library/Logs/induction-fetch.log</string>
</dict>
</plist>
```

Then load it, and run it once to check it:

```bash
launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/local.induction-fetch.plist
launchctl kickstart gui/$(id -u)/local.induction-fetch
```

Keep the script and the database out of Documents, Desktop, and Downloads. macOS
guards those folders, and can refuse a job which runs in the background.

Windows, with Task Scheduler: make a batch file which sets the same variables
with `set` and runs `induction.exe`, and then make a basic task which starts it
every day. To catch up after the computer was off, turn on "Run task as soon as
possible after a scheduled start is missed" in the task's settings.

Docker: schedule a [command in the running
container](docker.md#commands-while-the-server-runs) from the host. For example,
with cron:

```
30 4 * * * docker exec induction induction fetch garmin
```

If the scheduler can't run commands where the server is (eg: it's on another
computer or in another container), start the server with `--fetch` and a
passphrase. Then anything which can send a POST request can trigger a fetch, as
in the `curl` examples above. See also
[Fetching activities](docker.md#fetching-activities) in Docker.

When a fetch fails, the command ends with a status other than 0 and prints what
went wrong. Activities which couldn't be fetched are tried again by the next
fetch, as long as they're still within the lookback. A failure every time is
often an expired key (Garmin Connect's last a year at most).

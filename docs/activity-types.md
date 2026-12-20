# Activity types

> This documentation is AI-generated. Claude, an AI tool from Anthropic, wrote it during Induction's development, directed by the project's author.

Every source names activity types its own way. The same bike ride is `Ride` from
Strava, `Biking` in a TCX file, and `cycling` in a FIT file. Induction stores all
three as `cycling`, so one filter or layer finds them all.

This page covers what is merged, what isn't, and how to see or change the
result.

## What is merged

Only different names for the same kind of activity are merged. `MTB`, `Mountain
Bike Ride`, and `MountainBikeRide` are all stored as `mountain_biking`.

Different kinds of activity stay apart. `mountain_biking` isn't merged into
`cycling`, and neither are `road_cycling`, `gravel_cycling`, or `e_biking`. If a
source only says `Ride`, the type is `cycling`, as nothing more is known. So
`cycling` can hold mountain bike rides from a source which doesn't tell them
apart.

Upper and lower case, spaces, and punctuation don't matter when names are
compared. `E-Bike Ride`, `EBikeRide`, and `e_bike_ride` are the same.

A type which isn't in the list below is stored as the source wrote it (eg: "Dog
Walking").

## Finding every kind of ride

As the types stay apart, a filter for `cycling` doesn't find `mountain_biking`.
To have several types in one layer, list them:

```
activity_type in [cycling, road_cycling, gravel_cycling, mountain_biking]
```

## Where the type comes from

- GPX: the track's `<type>`.
- TCX: the `Sport` of the activity.
- FIT: the `sport` and `sub_sport` fields. If the pair isn't in the list, the
  `sport` alone is used. A `generic` sport has no type.
- Garmin Connect, intervals.icu, and Ride with GPS: the service's own type.
- `--join`: if the CSV has an `activity_type` column, its value replaces what
  the file says.
- `--activity-type`: replaces what the files say for one import, but not what
  the CSV says.

All of them go through the list below.

## What is kept

If the name was changed, `source_activity_type` holds the original. For a FIT
file, the `sport` and `sub_sport` properties are kept as they were. Both can be
used in a filter:

```
source_activity_type = "Downhill Skiing"
sub_sport = downhill
```

"Add layer" on the page lists the types in the database, with their counts. Hover
over one for the name a filter uses. To see the original names as well, use [jq](https://jqlang.org/):

```bash
induction activities |
    jq -r '.properties | [.activity_type, .source_activity_type] | @tsv' |
    sort | uniq -c
```

## Virtual and indoor activities

A known type prefixed with "virtual" or "indoor" gets the type without that
word, and the property `virtual: true`. `VirtualRide` and `indoor_cycling` are
both `cycling`. An unknown name with that prefix (eg: "Indoor Climbing") keeps
its original spelling and still gets `virtual: true`. `Treadmill` is `running`,
also with `virtual: true`. To leave these out, filter with `virtual != true`.

## The list

A few names cover more than one activity at the source (eg: Garmin's "resort
skiing and snowboarding", or rubiTrack's "Walking/Hiking"). They're stored
as one type (`alpine_skiing` and `walking` here), as the source doesn't say which
it was.

Cycling:

| Stored as | Other spellings | FIT `sport` and `sub_sport` |
| --- | --- | --- |
| `cycling` | ride, bike, bike ride, biking, bicycling |  |
| `road_cycling` | road ride, road bike, road biking | `cycling` + `road` |
| `mountain_biking` | mountain bike ride, mountain bike, mtb, enduro mtb, downhill biking | `cycling` + `mountain`, or `cycling` + `downhill` |
| `gravel_cycling` | gravel ride, gravel, gravel bike, gravel biking | `cycling` + `gravel_cycling` |
| `cyclocross` | cx | `cycling` + `cyclocross` |
| `e_biking` | e-bike ride, e-bike, e-bike fitness, electric bike | `cycling` + `e_bike_fitness` |
| `e_mountain_biking` | e-mountain bike ride, e-mountain bike, e-bike mountain, e-mtb | `cycling` + `e_bike_mountain`, or `e_biking` + `mountain` |
| `bmx` |  | `cycling` + `bmx` |
| `track_cycling` |  | `cycling` + `track_cycling` |
| `recumbent_cycling` | recumbent | `cycling` + `recumbent` |
| `handcycling` | handcycle | `cycling` + `hand_cycling` |

On foot:

| Stored as | Other spellings | FIT `sport` and `sub_sport` |
| --- | --- | --- |
| `running` | run, jog, jogging, street running | `running` + `street` |
| `trail_running` | trail run | `running` + `trail` |
| `track_running` | track run | `running` + `track` |
| `walking` | walk, casual walking, speed walking, walking/hiking |  |
| `hiking` | hike |  |
| `mountaineering` |  |  |
| `rock_climbing` | rock climb |  |
| `snowshoeing` | snowshoe |  |

Snow and ice:

| Stored as | Other spellings | FIT `sport` and `sub_sport` |
| --- | --- | --- |
| `alpine_skiing` | alpine ski, downhill skiing, resort skiing, resort_skiing_snowboarding_ws |  |
| `backcountry_skiing` | backcountry ski, backcountry_skiing_snowboarding_ws | `alpine_skiing` + `backcountry` |
| `cross_country_skiing` | nordic ski, nordic skiing, xc ski, xc skiing, cross_country_skiing_ws, skate_skiing_ws |  |
| `snowboarding` | snowboard |  |
| `ice_skating` | ice skate |  |

Wheels:

| Stored as | Other spellings | FIT `sport` and `sub_sport` |
| --- | --- | --- |
| `inline_skating` | inline skate, rollerblading |  |
| `roller_skiing` | roller ski |  |
| `skateboarding` | skateboard |  |
| `wheelchair` |  |  |

Water:

| Stored as | Other spellings | FIT `sport` and `sub_sport` |
| --- | --- | --- |
| `swimming` | swim, lap swimming | `swimming` + `lap_swimming` |
| `open_water_swimming` | open water, open water swim | `swimming` + `open_water` |
| `rowing` | row |  |
| `kayaking` | kayak |  |
| `canoeing` | canoe |  |
| `stand_up_paddleboarding` | stand up paddling, sup, stand_up_paddleboarding_v2 |  |
| `sailing` | sail, sailing_v2 |  |
| `boating` | boat, boating_v2 |  |
| `surfing` | surf, surfing_v2 |  |
| `windsurfing` | windsurf |  |
| `kitesurfing` | kitesurf, kiteboarding |  |

Everything else:

| Stored as | Other spellings | FIT `sport` and `sub_sport` |
| --- | --- | --- |
| `golf` |  |  |
| `horseback_riding` | horse riding |  |
| `workout` |  |  |
| `other` |  |  |

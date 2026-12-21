use std::collections::HashSet;

use anyhow::{Result, anyhow};
use geo::{Distance, Euclidean};
use geo_types::{Line, Point};
use rusqlite::{Connection, params};
use serde::Serialize;
use time::OffsetDateTime;

use crate::db::{ActivityFilter, Config, Database, decode_line};
use crate::tile::{LonLat, Tile, TileActivityMask, TileBounds, WebMercator, mercator_pixel_scale};

#[derive(Serialize)]
pub struct FeatureCollection {
    #[serde(rename = "type")]
    kind: &'static str,
    /// Every activity at the place, newest first.
    found: Vec<Found>,
    /// The tracks of some of them: the first [`MAX_FEATURES`], or those which
    /// were asked for.
    features: Vec<Feature>,
}

/// Most activities whose tracks are in one answer.
pub const MAX_FEATURES: usize = 25;

/// An activity at the place, without its track.
#[derive(Serialize)]
struct Found {
    id: i64,
    activity_type: Option<String>,
    #[serde(with = "time::serde::rfc3339::option")]
    start_time: Option<OffsetDateTime>,
}

#[derive(Serialize)]
struct Feature {
    #[serde(rename = "type")]
    kind: &'static str,
    id: i64,
    geometry: MultiLineString,
    properties: FeatureProperties,
}

#[derive(Serialize)]
struct MultiLineString {
    #[serde(rename = "type")]
    kind: &'static str,
    coordinates: Vec<Vec<[f64; 2]>>,
}

#[derive(Serialize)]
struct FeatureProperties {
    title: Option<String>,
    #[serde(with = "time::serde::rfc3339::option")]
    start_time: Option<OffsetDateTime>,
    activity_type: Option<String>,
    total_distance: Option<f64>,
    elevation_gain: Option<f64>,
}

impl FeatureCollection {
    fn new(found: Vec<Found>, features: Vec<Feature>) -> Self {
        Self {
            kind: "FeatureCollection",
            found,
            features,
        }
    }
}

/// Whether any of a stored line is left once the masks are applied.
pub(crate) fn is_any_visible(tile: Tile, bytes: &[u8], config: &Config) -> bool {
    masked_coords(tile, bytes, config).any(|pt| pt.is_some())
}

fn masked_coords<'a>(
    tile: Tile,
    bytes: &'a [u8],
    config: &Config,
) -> impl Iterator<Item = Option<Point<f64>>> + 'a {
    let extent = config.tile_extent;
    let mask = tile.build_mask(&config.activity_mask, extent as i32);
    cut_at_masks(tile, extent, bytes, mask)
}

/// The points of a stored line, in pixels of the whole map at its zoom,
/// with the line cut where it meets `mask`. `None` is a break.
fn cut_at_masks(
    tile: Tile,
    extent: u32,
    bytes: &[u8],
    mask: TileActivityMask,
) -> impl Iterator<Item = Option<Point<f64>>> + '_ {
    let (x_offset, y_offset) = (tile.x * extent, tile.y * extent);

    let to_point =
        move |(x, y): (f64, f64)| Point::new(x + f64::from(x_offset), y + f64::from(y_offset));

    // The last point, and whether the line drawn so far reaches it (it may
    // be inside a mask, or the line may stop at a mask's edge before it).
    let mut prev: Option<(f64, f64)> = None;
    let mut reached = false;

    decode_line(bytes).flat_map(move |c| {
        // A point past the edge of its tile is from a damaged database.
        let Some(y) = extent.checked_sub(c.y) else {
            prev = None;
            reached = false;
            return vec![None];
        };
        let p = (f64::from(c.x), f64::from(y));

        let mut points = vec![];
        if let Some(q) = prev {
            if q == p {
                return points;
            }

            // Each line is cut where it crosses a mask's edge. The parts
            // outside are kept, as separate pieces where a mask splits it.
            let at = |t: f64| (q.0 + (p.0 - q.0) * t, q.1 + (p.1 - q.1) * t);
            let continues = std::mem::take(&mut reached);
            for (t0, t1) in mask.visible_parts(q, p) {
                if !(continues && t0 == 0.0) {
                    points.push(None);
                    points.push(Some(to_point(at(t0))));
                }
                points.push(Some(to_point(at(t1))));
                reached = t1 == 1.0;
            }
        }
        prev = Some(p);
        points
    })
}

/// The activities which pass within `radius_meters` of `center`. With `ids`,
/// only those are looked at: a list is first asked for without, and then for
/// the tracks of the activities further down it.
pub fn activities_at(
    db: &Database,
    config: &Config,
    filter: &ActivityFilter,
    center: WebMercator,
    radius_meters: f64,
    zoom: u8,
    ids: Option<&[i64]>,
) -> Result<FeatureCollection> {
    let Some(z) = config
        .source_level(zoom)
        .or_else(|| config.zoom_levels.last().copied())
    else {
        return Ok(FeatureCollection::new(vec![], vec![]));
    };

    let conn = db.connection()?;
    let radius = radius_meters * center.meter_scale();
    let found = find_nearby_activities(&conn, config, filter, center, radius, z, ids)?;
    if found.is_empty() {
        return Ok(FeatureCollection::new(vec![], vec![]));
    }

    let first: Vec<i64> = found.iter().take(MAX_FEATURES).map(|f| f.id).collect();
    let features = load_activity_geojson(&conn, config, z, &first)?;
    Ok(FeatureCollection::new(found, features))
}

fn find_nearby_activities(
    conn: &Connection,
    config: &Config,
    filter: &ActivityFilter,
    center: WebMercator,
    radius: f64,
    z: u8,
    ids: Option<&[i64]>,
) -> Result<Vec<Found>> {
    // Bound our activity tile search to just the tiles in/near the click.
    let bounds = {
        let (cx, cy) = (center.0.x(), center.0.y());
        let sw = WebMercator(Point::new(cx - radius, cy - radius)).tile(z);
        let ne = WebMercator(Point::new(cx + radius, cy + radius)).tile(z);
        TileBounds {
            z,
            xmin: sw.x,
            xmax: ne.x + 1,
            ymin: ne.y,
            ymax: sw.y + 1,
        }
    };

    let mut params = params![bounds.z, bounds.xmin, bounds.xmax, bounds.ymin, bounds.ymax].to_vec();
    let filter_expr = filter.to_query(&mut params);
    let ids = ids.map(serde_json::to_string).transpose()?;
    let ids_expr = match &ids {
        Some(ids) => {
            params.push(ids);
            "t0.id IN (SELECT value FROM json_each(?))"
        }
        None => "true",
    };

    let mut stmt = conn.prepare(&format!(
        "\
        SELECT
            t1.x,
            t1.y,
            t1.coords,
            t1.activity_id,
            t0.start_time,
            CAST(t0.properties ->> 'activity_type' AS TEXT)
        FROM activity_tiles t1
        JOIN activities t0 ON t0.id = t1.activity_id
        WHERE t1.z = ?
            AND (t1.x >= ? AND t1.x < ?)
            AND (t1.y >= ? AND t1.y < ?)
            AND {filter_expr}
            AND {ids_expr}
        ORDER BY t0.start_time DESC, t0.id DESC;",
    ))?;

    let center_px: Point<f64> = center.to_mercator_pixel(z, config.tile_extent).into();
    let radius_px = radius * mercator_pixel_scale(z, config.tile_extent);

    let mut found: Vec<Found> = vec![];
    let mut seen: HashSet<i64> = HashSet::new();
    let mut rows = stmt.query(params.as_slice())?;

    while let Some(row) = rows.next()? {
        let tile = Tile::new(row.get(0)?, row.get(1)?, z);
        let encoded_coords = row
            .get_ref(2)?
            .as_bytes()
            .map_err(|_| anyhow!("expected blob for tile coordinates"))?;
        let activity_id = row.get(3)?;

        if seen.contains(&activity_id) {
            continue;
        }

        let mut prev = None;
        for pt in masked_coords(tile, encoded_coords, config) {
            if let (Some(a), Some(b)) = (prev, pt)
                && Euclidean.distance(&center_px, &Line::new(a, b)) <= radius_px
            {
                seen.insert(activity_id);
                found.push(Found {
                    id: activity_id,
                    start_time: row.get(4)?,
                    activity_type: row.get(5)?,
                });
                break;
            }
            prev = pt;
        }
    }

    Ok(found)
}

fn load_activity_geojson(
    conn: &Connection,
    config: &Config,
    zoom: u8,
    activity_ids: &[i64],
) -> Result<Vec<Feature>> {
    // Low zooms are too coarse for route data. Past zoom 14 the heatmap is
    // drawn from the level above it (16, as the levels are by default), so
    // the tracks come from there too: taken from 14 they'd be visibly
    // coarser than the lines they lie on. That's ~2.5 times the points.
    const MIN_ZOOM: u8 = 10;
    const MAX_ZOOM: u8 = 16;

    let tile_zoom = config
        .source_level(zoom.clamp(MIN_ZOOM, MAX_ZOOM))
        .unwrap_or_else(|| *config.zoom_levels.last().expect("no stored zoom levels"));

    let mut stmt = conn.prepare_cached(
        "\
        SELECT
            t0.id,
            t0.title,
            t0.start_time,
            CAST(t0.properties ->> 'total_distance' AS REAL),
            CAST(t0.properties ->> 'elevation_gain' AS REAL),
            CAST(t0.properties ->> 'activity_type' AS TEXT),
            t1.x,
            t1.y,
            t1.coords
        FROM activities t0
        LEFT JOIN activity_tiles t1 ON (
            t1.activity_id = t0.id AND t1.z = ?
        )
        WHERE t0.id IN (SELECT value FROM json_each(?))
        ORDER BY t0.start_time DESC, t0.id DESC;",
    )?;

    let mut features: Vec<Feature> = vec![];
    let mut curr: Option<Feature> = None;

    let ids = serde_json::to_string(activity_ids)?;
    let mut rows = stmt.query(params![tile_zoom, ids])?;

    while let Some(row) = rows.next()? {
        let activity_id: i64 = row.get(0)?;

        // Moving to next activity, commit current one
        if let Some(ref feat) = curr
            && feat.id != activity_id
        {
            features.extend(curr.take_if(|f| !f.geometry.coordinates.is_empty()));
        }

        let feature = match curr {
            Some(ref mut feature) => feature,
            None => curr.insert(Feature {
                kind: "Feature",
                id: activity_id,
                geometry: MultiLineString {
                    kind: "MultiLineString",
                    coordinates: vec![],
                },
                properties: FeatureProperties {
                    title: row.get(1)?,
                    start_time: row.get(2)?,
                    total_distance: row.get(3)?,
                    elevation_gain: row.get(4)?,
                    activity_type: row.get(5)?,
                },
            }),
        };

        let Some(encoded_coords) = row
            .get_ref(8)?
            .as_bytes_or_null()
            .map_err(|_| anyhow!("expected blob for tile coordinates"))?
        else {
            continue;
        };

        let tile = Tile::new(row.get(6)?, row.get(7)?, tile_zoom);
        let coordinates = &mut feature.geometry.coordinates;

        let mut seg = vec![];
        for pt in masked_coords(tile, encoded_coords, config) {
            match pt {
                Some(pt) => {
                    let ll =
                        LonLat::from_mercator_pixel(pt.into(), tile_zoom, config.tile_extent).0;
                    seg.push([round_6dp(ll.x()), round_6dp(ll.y())]);
                }

                // The line breaks: at a mask, or a damaged point.
                None => {
                    if seg.len() >= 2 {
                        coordinates.push(std::mem::take(&mut seg));
                    } else {
                        seg.clear();
                    }
                }
            }
        }

        if seg.len() >= 2 {
            coordinates.push(seg);
        }
    }

    features.extend(curr.take_if(|f| !f.geometry.coordinates.is_empty()));

    Ok(features)
}

/// Avoid sending back floating point numbers with unnecessary precision
fn round_6dp(v: f64) -> f64 {
    (v * 1e6).round() / 1e6
}

#[cfg(test)]
mod tests {
    use time::{Date, Month};

    use super::*;
    use crate::activity::{self, RawActivity};
    use crate::db::ActivityMask;

    const CENTER_POINT: (f64, f64) = (13.41, 52.53);

    fn insert_test_activity(
        db: &Database,
        config: &Config,
        name: &str,
        start_ts: i64,
        ends: [(f64, f64); 2],
    ) {
        let [(x0, y0), (x1, y1)] = ends;
        let coords: Vec<(f64, f64)> = (0..=100)
            .map(|i| {
                let t = i as f64 / 100.0;
                let dy = if i % 2 == 0 { 0.0001 } else { -0.0001 };
                (x0 + (x1 - x0) * t, y0 + (y1 - y0) * t + dy)
            })
            .collect();

        let activity = RawActivity {
            title: Some(name.to_string()),
            start_time: Some(OffsetDateTime::from_unix_timestamp(start_ts).unwrap()),
            properties: [
                ("total_distance".to_string(), 2.6.into()),
                ("activity_type".to_string(), "MountainBikeRide".into()),
            ]
            .into(),
            tracks: geo_types::MultiLineString::from(geo_types::LineString::from(coords)),
            point_times: None,
        };
        let mut conn = db.connection().unwrap();
        activity::upsert(&mut conn, name, activity, config).unwrap();
    }

    fn inspect(
        db: &Database,
        config: &Config,
        filter: &ActivityFilter,
        (lon, lat): (f64, f64),
        radius: f64,
        zoom: u8,
    ) -> Vec<Feature> {
        let center = LonLat::new(lon, lat).xy().unwrap();
        activities_at(db, config, filter, center, radius, zoom, None)
            .unwrap()
            .features
    }

    #[test]
    fn test_every_activity_is_found_and_tracks_come_in_parts() {
        let (db, config) = setup();
        let count = MAX_FEATURES + 5;
        for i in 0..count {
            let name = format!("a{i}");
            let start = 1_600_000_000 + i as i64 * 86_400;
            let ends = [(13.40, 52.52), (13.42, 52.54)];
            insert_test_activity(&db, &config, &name, start, ends);
        }
        insert_test_activity(
            &db,
            &config,
            "too far",
            1_800_000_000,
            [(13.60, 52.70), (13.62, 52.72)],
        );

        let center = LonLat::new(CENTER_POINT.0, CENTER_POINT.1).xy().unwrap();
        let all = ActivityFilter::default();
        let at = |filter, ids: Option<&[i64]>| {
            activities_at(&db, &config, filter, center, 25.0, 14, ids).unwrap()
        };
        let ids = |features: &[Feature]| features.iter().map(|f| f.id).collect::<Vec<_>>();

        let first = at(&all, None);
        let found: Vec<i64> = first.found.iter().map(|f| f.id).collect();
        assert_eq!(found.len(), count);
        assert!(first.found.is_sorted_by(|a, b| a.start_time > b.start_time));
        assert_eq!(
            first.found[0].activity_type.as_deref(),
            Some("mountain_biking")
        );
        assert_eq!(ids(&first.features), found[..MAX_FEATURES]);

        // The rest, by id. One which isn't at the place isn't given.
        let mut rest = found[MAX_FEATURES..].to_vec();
        let far = db
            .connection()
            .unwrap()
            .query_row(
                "SELECT id FROM activities WHERE title = 'too far'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        rest.push(far);
        assert_eq!(ids(&at(&all, Some(&rest)).features), found[MAX_FEATURES..]);
        // Nor one which the filter leaves out
        let before = Date::from_calendar_date(2000, Month::January, 1).unwrap();
        let none = ActivityFilter::new(Some(before), None, None);
        assert!(at(&none, Some(&rest)).features.is_empty());
        assert!(at(&all, Some(&[])).found.is_empty());
    }

    fn points(feature: &Feature) -> impl Iterator<Item = (f64, f64)> + '_ {
        feature
            .geometry
            .coordinates
            .iter()
            .flatten()
            .map(|&[lon, lat]| (lon, lat))
    }

    fn setup() -> (Database, Config) {
        let db = Database::memory().unwrap();
        let config = db.load_config().unwrap();
        (db, config)
    }

    #[test]
    fn test_matches_within_radius_newest_first() {
        let (db, config) = setup();
        insert_test_activity(
            &db,
            &config,
            "older",
            1_600_000_000,
            [(13.40, 52.5201), (13.42, 52.5401)],
        );
        insert_test_activity(
            &db,
            &config,
            "newer",
            1_700_000_000,
            [(13.40, 52.52), (13.42, 52.54)],
        );
        insert_test_activity(
            &db,
            &config,
            "too far",
            1_800_000_000,
            [(13.60, 52.70), (13.62, 52.72)],
        );

        let features = inspect(
            &db,
            &config,
            &ActivityFilter::default(),
            CENTER_POINT,
            25.0,
            14,
        );
        let titles: Vec<_> = features
            .iter()
            .map(|f| f.properties.title.as_deref().unwrap())
            .collect();
        assert_eq!(titles, ["newer", "older"]);

        let props = &features[0].properties;
        assert_eq!(props.total_distance, Some(2.6));
        assert_eq!(props.elevation_gain, None);
        assert_eq!(props.activity_type.as_deref(), Some("mountain_biking"));
        assert_eq!(
            props.start_time,
            Some(OffsetDateTime::from_unix_timestamp(1_700_000_000).unwrap())
        );
    }

    #[test]
    fn test_respects_filter() {
        let (db, config) = setup();
        insert_test_activity(
            &db,
            &config,
            "activity title",
            1_700_000_000,
            [(13.40, 52.52), (13.42, 52.54)],
        );

        let before = Date::from_calendar_date(2000, Month::January, 1).unwrap();
        let filter = ActivityFilter::new(Some(before), None, None);
        assert!(inspect(&db, &config, &filter, CENTER_POINT, 25.0, 14).is_empty());
    }

    #[test]
    fn test_respects_masks() {
        let (db, mut config) = setup();
        insert_test_activity(
            &db,
            &config,
            "activity title",
            0,
            [(13.40, 52.52), (13.42, 52.54)],
        );
        config.activity_mask.push(ActivityMask::circle(
            "home",
            CENTER_POINT.1,
            CENTER_POINT.0,
            300.0,
        ));

        let filter = ActivityFilter::default();
        assert!(inspect(&db, &config, &filter, CENTER_POINT, 6.0, 16).is_empty());

        let features = inspect(&db, &config, &filter, (13.40, 52.5201), 6.0, 16);
        assert_eq!(features.len(), 1);

        for (lon, lat) in points(&features[0]) {
            let dx = (lon - CENTER_POINT.0) * 111_320.0 * CENTER_POINT.1.to_radians().cos();
            let dy = (lat - CENTER_POINT.1) * 110_574.0;
            // This distance is ~0.5% off the map's, and points where the
            // line is cut are on the mask's edge.
            assert!(
                (dx * dx + dy * dy).sqrt() > 297.0,
                "masked point leaked: {lon},{lat}"
            );
        }
    }

    #[test]
    fn test_line_between_visible_points_does_not_cross_a_mask() {
        let (db, mut config) = setup();

        // Dead straight, so that it is stored as a few long lines whose ends
        // are far from the mask in the middle.
        let (start, end) = ((13.40, 52.52), (13.42, 52.54));
        let coords: Vec<(f64, f64)> = (0..=1000)
            .map(|i| {
                let t = f64::from(i) / 1000.0;
                (
                    start.0 + (end.0 - start.0) * t,
                    start.1 + (end.1 - start.1) * t,
                )
            })
            .collect();
        let activity = RawActivity {
            title: None,
            start_time: None,
            properties: Default::default(),
            tracks: geo_types::MultiLineString::from(geo_types::LineString::from(coords)),
            point_times: None,
        };
        let mut conn = db.connection().unwrap();
        activity::upsert(&mut conn, "straight", activity, &config).unwrap();

        let radius = 100.0;
        let meters_from_center = |lon: f64, lat: f64| {
            let dx = (lon - CENTER_POINT.0) * 111_320.0 * CENTER_POINT.1.to_radians().cos();
            let dy = (lat - CENTER_POINT.1) * 110_574.0;
            (dx * dx + dy * dy).sqrt()
        };
        // A square, 200 m a side, around the same center.
        let half_lat = radius / 110_574.0;
        let half_lon = radius / (111_320.0 * CENTER_POINT.1.to_radians().cos());
        let (lon, lat) = CENTER_POINT;
        let square = vec![
            [lat - half_lat, lon - half_lon],
            [lat - half_lat, lon + half_lon],
            [lat + half_lat, lon + half_lon],
            [lat + half_lat, lon - half_lon],
        ];
        // Well inside it: more than ~0.5 m from the edge.
        let in_square = |x: f64, y: f64| {
            (x - lon).abs() < half_lon * 0.995 && (y - lat).abs() < half_lat * 0.995
        };

        let masks = [
            ActivityMask::circle("home", lat, lon, radius),
            ActivityMask::polygon("home", square).unwrap(),
        ];
        let filter = ActivityFilter::default();
        for mask in masks {
            let is_circle = matches!(mask.area, crate::mask::MaskArea::Circle { .. });
            config.activity_mask = vec![mask];
            for zoom in [10, 14, 16] {
                let features = inspect(&db, &config, &filter, (13.4001, 52.5201), 50.0, zoom);
                assert_eq!(features.len(), 1, "z{zoom}");
                // Cut in two where it passes through the mask.
                let pieces = &features[0].geometry.coordinates;
                assert!(pieces.len() >= 2, "z{zoom}: {pieces:?}");

                for line in features.iter().flat_map(|f| &f.geometry.coordinates) {
                    for pair in line.windows(2) {
                        let ([x0, y0], [x1, y1]) = (pair[0], pair[1]);
                        for i in 0..=200 {
                            let t = f64::from(i) / 200.0;
                            let (x, y) = (x0 + (x1 - x0) * t, y0 + (y1 - y0) * t);
                            // The distance here is ~0.5% off the map's.
                            let dist = meters_from_center(x, y);
                            let inside = if is_circle {
                                dist < radius * 0.99
                            } else {
                                in_square(x, y)
                            };
                            assert!(
                                !inside,
                                "z{zoom}: a line passes {dist:.1} m from the center"
                            );
                        }
                    }
                }

                // The pieces end at the mask's edge.
                if is_circle {
                    let ends = pieces.iter().flat_map(|p| [p[0], p[p.len() - 1]]);
                    let at_edge = ends
                        .filter(|[x, y]| (meters_from_center(*x, *y) - radius).abs() < 2.0)
                        .count();
                    assert_eq!(at_edge, 2, "z{zoom}: {pieces:?}");
                }
            }
        }
    }

    /// The pieces `cut_at_masks` makes of a line given in pixels, in a z16
    /// tile 2048 across.
    fn pieces(line: &[(u16, u16)], mask: TileActivityMask) -> Vec<Vec<(f64, f64)>> {
        let mut bytes = vec![];
        for &(x, y) in line {
            bytes.extend_from_slice(&x.to_le_bytes());
            bytes.extend_from_slice(&(2048 - y).to_le_bytes());
        }
        let tile = Tile::new(0, 0, 16);
        let mut pieces = vec![vec![]];
        for point in cut_at_masks(tile, 2048, &bytes, mask) {
            match point {
                Some(p) => pieces.last_mut().unwrap().push((p.x(), p.y())),
                None => pieces.push(vec![]),
            }
        }
        pieces.retain(|piece| !piece.is_empty());
        pieces
    }

    #[test]
    fn test_lines_are_cut_exactly_at_mask_edges() {
        let circle = || TileActivityMask::circle_in_pixels(1024.0, 1024.0, 100.0);

        // Through, with neither end inside.
        assert_eq!(
            pieces(&[(800, 1024), (1300, 1024)], circle()),
            vec![
                vec![(800.0, 1024.0), (924.0, 1024.0)],
                vec![(1124.0, 1024.0), (1300.0, 1024.0)]
            ]
        );
        // One end inside.
        assert_eq!(
            pieces(&[(1024, 1024), (1300, 1024)], circle()),
            vec![vec![(1124.0, 1024.0), (1300.0, 1024.0)]]
        );
        // Both inside.
        assert!(pieces(&[(1000, 1000), (1050, 1060)], circle()).is_empty());
        // Touching the edge only: left whole.
        assert_eq!(
            pieces(&[(800, 1124), (1300, 1124)], circle()),
            vec![vec![(800.0, 1124.0), (1300.0, 1124.0)]]
        );
        // A stored point inside: the outside parts on either side are kept.
        assert_eq!(
            pieces(&[(800, 1024), (1024, 1024), (1024, 1300)], circle()),
            vec![
                vec![(800.0, 1024.0), (924.0, 1024.0)],
                vec![(1024.0, 1124.0), (1024.0, 1300.0)]
            ]
        );
        // Lines which miss are kept as they are, in one piece.
        assert_eq!(
            pieces(&[(100, 100), (200, 300), (400, 300)], circle()),
            vec![vec![(100.0, 100.0), (200.0, 300.0), (400.0, 300.0)]]
        );

        let square = || {
            TileActivityMask::polygon_in_pixels(vec![
                (900.0, 900.0),
                (1100.0, 900.0),
                (1100.0, 1100.0),
                (900.0, 1100.0),
            ])
        };
        assert_eq!(
            pieces(&[(800, 1000), (1300, 1000)], square()),
            vec![
                vec![(800.0, 1000.0), (900.0, 1000.0)],
                vec![(1100.0, 1000.0), (1300.0, 1000.0)]
            ]
        );
        assert_eq!(
            pieces(&[(1000, 1000), (1000, 1300)], square()),
            vec![vec![(1000.0, 1100.0), (1000.0, 1300.0)]]
        );
        assert!(pieces(&[(950, 950), (1050, 1050)], square()).is_empty());
        // Touching a corner only.
        assert_eq!(
            pieces(&[(1000, 1200), (1200, 1000)], square()),
            vec![vec![(1000.0, 1200.0), (1200.0, 1000.0)]]
        );
    }
}

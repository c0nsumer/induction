//! Masked areas: parts of the map where no activity is drawn or returned.
//!
//! A mask is a circle (a center and a radius) or a polygon (an outline of
//! 3 to 256 points). Both are stored in the `activity_masks` config key, as
//! a JSON array:
//!
//! ```json
//! [
//!   {"name": "home", "lat": 42.1, "lon": -83.2, "radius": 500},
//!   {"name": "work", "polygon": [[42.0, -83.0], [42.1, -83.0], [42.1, -83.1]]}
//! ]
//! ```
//!
//! Polygon points are `[latitude, longitude]`, as `--circle` takes them.
//! The outline is not closed: the last point joins the first. Edges are
//! straight on the Web Mercator map, as tiles are drawn.
//!
//! Masks are applied when a tile is drawn or activities are inspected, by
//! [`TileActivityMask`]. Every line is cut at a mask's edge: what's inside
//! is left out and what's outside is kept, whether one end, both ends, or
//! neither end of the line is inside. A drawn pixel is hidden if any of its
//! square touches a mask, so a lit pixel is wholly outside every mask.
//! Inspected geometry is cut exactly, where the line meets the edge.
//!
//! [`polygon_around`] makes a polygon which hides a place without being
//! centered on it.

use std::f64::consts::PI;

use anyhow::{Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::tile::{BBox, EARTH_RADIUS_METERS, LonLat, Tile, WebMercator};

/// The most points a polygon mask can have. Each drawn pixel near a mask
/// is tested against every edge, so this keeps that test short.
pub const MAX_POLYGON_POINTS: usize = 256;

/// The latitude where the Web Mercator map ends, north and south.
pub const MAX_LATITUDE: f64 = 85.051_128_779_806_59;

/// An area where no activity is shown.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ActivityMask {
    pub name: String,
    #[serde(flatten)]
    pub area: MaskArea,
}

/// The shape of a mask, told apart by its fields when stored.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum MaskArea {
    /// Everything within `radius` ground meters of the center.
    Circle {
        lat: f64,
        // As it was stored before 2026-Dec-17.
        #[serde(alias = "lng")]
        lon: f64,
        radius: f64,
    },
    /// Everything inside the outline, and on it. Points are
    /// `[latitude, longitude]`, and the last joins the first.
    Polygon { polygon: Vec<[f64; 2]> },
}

impl ActivityMask {
    pub fn circle(name: impl Into<String>, lat: f64, lon: f64, radius: f64) -> Self {
        Self {
            name: name.into(),
            area: MaskArea::Circle { lat, lon, radius },
        }
    }

    /// A polygon mask, once [`check_polygon`] accepts the points.
    pub fn polygon(name: impl Into<String>, points: Vec<[f64; 2]>) -> Result<Self> {
        Ok(Self {
            name: name.into(),
            area: MaskArea::Polygon {
                polygon: check_polygon(points)?,
            },
        })
    }

    /// Refuses a stored polygon which `induction mask add` wouldn't take.
    /// A circle is taken as it is: one which can't be placed hides nothing,
    /// as it always has.
    pub fn validate(&self) -> Result<()> {
        if let MaskArea::Polygon { polygon } = &self.area {
            check_polygon(polygon.clone())
                .map_err(|e| anyhow!("masked area '{}': {e}", self.name))?;
        }
        Ok(())
    }

    /// The mask as a GeoJSON Feature. A circle is given as a 64 sided
    /// polygon around it, which covers all of it.
    pub fn to_geojson(&self) -> Value {
        let (kind, ring, mut properties) = match &self.area {
            MaskArea::Circle { lat, lon, radius } => {
                let ring = circle_outline(*lat, *lon, *radius, 64);
                let props = json!({"center": [lon, lat], "radius": radius});
                ("circle", ring, props)
            }
            MaskArea::Polygon { polygon } => ("polygon", polygon.clone(), json!({})),
        };
        properties["name"] = json!(self.name);
        properties["kind"] = json!(kind);

        let mut coordinates: Vec<[f64; 2]> = ring.iter().map(|&[lat, lon]| [lon, lat]).collect();
        if let Some(&first) = coordinates.first() {
            coordinates.push(first);
        }
        json!({
            "type": "Feature",
            "properties": properties,
            "geometry": {"type": "Polygon", "coordinates": [coordinates]},
        })
    }
}

impl std::fmt::Display for ActivityMask {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.area {
            MaskArea::Circle { lat, lon, radius } => write!(
                f,
                "{} - circle, {lat:.5},{lon:.5} (radius: {radius}m)",
                self.name
            ),
            MaskArea::Polygon { polygon } => {
                let (width, height) = ground_size(polygon);
                write!(
                    f,
                    "{} - polygon, {} points (about {} by {})",
                    self.name,
                    polygon.len(),
                    distance(width),
                    distance(height)
                )
            }
        }
    }
}

/// East-west and north-south size of the points' bounding box, in ground
/// meters (east-west measured at the middle latitude).
pub fn ground_size(points: &[[f64; 2]]) -> (f64, f64) {
    let fold = |i: usize| {
        points
            .iter()
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), p| {
                (lo.min(p[i]), hi.max(p[i]))
            })
    };
    let (south, north) = fold(0);
    let (west, east) = fold(1);
    let meters_per_degree = EARTH_RADIUS_METERS * PI / 180.0;
    let middle = ((south + north) / 2.0).to_radians();
    (
        (east - west) * meters_per_degree * middle.cos(),
        (north - south) * meters_per_degree,
    )
}

/// A distance, rounded for reading: "850 m" or "3.2 km".
pub fn distance(meters: f64) -> String {
    if meters < 1000.0 {
        format!("{:.0} m", meters)
    } else {
        format!("{:.1} km", meters / 1000.0)
    }
}

/// `n` points around a circle mask, far enough out that the edges between
/// them don't cut into it.
fn circle_outline(lat: f64, lon: f64, radius: f64, n: usize) -> Vec<[f64; 2]> {
    let Some(center) = LonLat::new(lon, lat).xy() else {
        return vec![];
    };
    let r = radius * center.meter_scale() / (PI / n as f64).cos();
    (0..n)
        .map(|i| {
            let a = 2.0 * PI * i as f64 / n as f64;
            to_latlon(center.0.x() + r * a.cos(), center.0.y() + r * a.sin())
        })
        .collect()
}

/// Mercator meters to `[latitude, longitude]`.
fn to_latlon(x: f64, y: f64) -> [f64; 2] {
    let lon = (x / EARTH_RADIUS_METERS).to_degrees();
    let lat = (y / EARTH_RADIUS_METERS).sinh().atan().to_degrees();
    [lat, lon]
}

/// `[latitude, longitude]` to Mercator meters, for a point already checked
/// to be on the map.
fn to_mercator([lat, lon]: [f64; 2]) -> (f64, f64) {
    let p = LonLat::new(lon, lat)
        .xy()
        .expect("a checked point is on the map");
    (p.0.x(), p.0.y())
}

/// Checks a polygon's points, `[latitude, longitude]`, and returns them
/// without a last point which repeats the first.
pub fn check_polygon(mut points: Vec<[f64; 2]>) -> Result<Vec<[f64; 2]>> {
    if points.len() > 1 && points.first() == points.last() {
        points.pop();
    }

    let n = points.len();
    if n > MAX_POLYGON_POINTS {
        bail!("a polygon can have at most {MAX_POLYGON_POINTS} points, this one has {n}");
    }
    if n < 3 {
        bail!("a polygon needs at least 3 points, this one has {n}");
    }

    for (i, &[lat, lon]) in points.iter().enumerate() {
        let i = i + 1;
        if !lat.is_finite() || !lon.is_finite() {
            bail!("point {i} is not a finite latitude and longitude");
        }
        if lat.abs() > MAX_LATITUDE {
            bail!(
                "point {i}: latitude {lat} is off the Web Mercator map, \
                 which ends at {MAX_LATITUDE:.5} north and south"
            );
        }
        if lon.abs() > 180.0 {
            bail!("point {i}: longitude {lon} is not between -180 and 180");
        }
    }

    for i in 0..n {
        for j in i + 1..n {
            if points[i] == points[j] {
                bail!("points {} and {} are the same place", i + 1, j + 1);
            }
        }
    }

    let (west, east) = points.iter().fold((180f64, -180f64), |(lo, hi), p| {
        (lo.min(p[1]), hi.max(p[1]))
    });
    if east - west > 180.0 {
        bail!(
            "the polygon is more than 180 degrees of longitude wide; \
             a mask can't cross the 180th meridian"
        );
    }

    let merc: Vec<(f64, f64)> = points.iter().map(|&p| to_mercator(p)).collect();

    let on_one_line = merc.iter().all(|&p| orient(merc[0], merc[1], p) == 0.0);
    if on_one_line {
        bail!("the polygon has no area: its points are on one line");
    }

    let edge = |i: usize| (merc[i], merc[(i + 1) % n]);
    for i in 0..n {
        for j in i + 1..n {
            let (a, b) = (edge(i), edge(j));
            let crosses = if j == i + 1 {
                // `a` ends where `b` starts. They only overlap if they run
                // back along each other.
                on_segment(a.0, a.1, b.1) || on_segment(b.0, b.1, a.0)
            } else if i == 0 && j == n - 1 {
                // `b` ends where `a` starts.
                on_segment(a.0, a.1, b.0) || on_segment(b.0, b.1, a.1)
            } else {
                segments_meet(a.0, a.1, b.0, b.1)
            };
            if crosses {
                bail!(
                    "the polygon's edges cross (the edge from point {} and the \
                     edge from point {}); list the points in order around the outline",
                    i + 1,
                    j + 1
                );
            }
        }
    }

    // Shoelace area, in square Mercator meters, then in ground meters at
    // the polygon's middle. Taken from the first point, as the map's
    // coordinates are large next to a small polygon.
    let twice_area: f64 = (1..n - 1)
        .map(|i| orient(merc[0], merc[i], merc[i + 1]))
        .sum();
    let middle_y = merc.iter().map(|p| p.1).sum::<f64>() / n as f64;
    let scale = (middle_y / EARTH_RADIUS_METERS).cosh();
    if (twice_area / 2.0).abs() / (scale * scale) < 1.0 {
        bail!("the polygon has no area: its points are on one line, or nearly");
    }

    Ok(points)
}

/// Reads `--polygon`'s points: "lat,lon lat,lon ...". A space after a
/// comma is allowed.
pub fn parse_polygon_arg(value: &str) -> Result<Vec<[f64; 2]>> {
    let mut tokens: Vec<String> = vec![];
    for word in value.split_whitespace() {
        match tokens.last_mut() {
            Some(last) if last.ends_with(',') => last.push_str(word),
            _ => tokens.push(word.to_owned()),
        }
    }

    tokens
        .iter()
        .enumerate()
        .map(|(i, token)| {
            let parse = || -> Option<[f64; 2]> {
                let (lat, lon) = token.split_once(',')?;
                Some([lat.trim().parse().ok()?, lon.trim().parse().ok()?])
            };
            parse().ok_or_else(|| {
                anyhow!(
                    "point {}: expected \"latitude,longitude\", got \"{token}\"",
                    i + 1
                )
            })
        })
        .collect()
}

/// Reads a polygon's points from GeoJSON: a Polygon, a Feature holding
/// one, or a FeatureCollection with exactly one Polygon feature (other
/// features, eg: points, are ignored). GeoJSON positions are
/// `[longitude, latitude]`; the result is `[latitude, longitude]`.
pub fn polygon_from_geojson(text: &str) -> Result<Vec<[f64; 2]>> {
    let value: Value = serde_json::from_str(text).map_err(|e| anyhow!("not valid GeoJSON: {e}"))?;

    const EXPECTED: &str = "expected a GeoJSON Polygon, a Feature holding one, or a FeatureCollection \
         with exactly one Polygon feature";

    let geometry = match value["type"].as_str() {
        Some("FeatureCollection") => {
            let features = value["features"]
                .as_array()
                .ok_or_else(|| anyhow!("the FeatureCollection has no \"features\" list"))?;
            let mut polygons = vec![];
            for feature in features {
                match feature["geometry"]["type"].as_str() {
                    Some("Polygon") => polygons.push(&feature["geometry"]),
                    Some("MultiPolygon") => bail!(multipolygon()),
                    _ => {}
                }
            }
            match polygons.as_slice() {
                [one] => *one,
                [] => bail!("the FeatureCollection has no Polygon feature; {EXPECTED}"),
                many => bail!(
                    "the FeatureCollection has {} Polygon features, and a mask is one \
                     polygon; add each as its own mask",
                    many.len()
                ),
            }
        }
        Some("Feature") => &value["geometry"],
        _ => &value,
    };

    match geometry["type"].as_str() {
        Some("Polygon") => {}
        Some("MultiPolygon") => bail!(multipolygon()),
        Some(other) => bail!("got a {other}; {EXPECTED}"),
        None => bail!(EXPECTED),
    }

    let rings = geometry["coordinates"]
        .as_array()
        .ok_or_else(|| anyhow!("the Polygon has no \"coordinates\" list"))?;
    match rings.len() {
        0 => bail!("the Polygon has no outline"),
        1 => {}
        n => bail!(
            "the Polygon has {} holes, and a mask is a plain outline; \
             remove the holes first",
            n - 1
        ),
    }

    rings[0]
        .as_array()
        .ok_or_else(|| anyhow!("the Polygon's outline is not a list of positions"))?
        .iter()
        .enumerate()
        .map(|(i, position)| {
            let number = |k: usize| position.get(k).and_then(Value::as_f64);
            match (number(0), number(1)) {
                (Some(lon), Some(lat)) => Ok([lat, lon]),
                _ => Err(anyhow!(
                    "position {} is not [longitude, latitude]: {position}",
                    i + 1
                )),
            }
        })
        .collect()
}

fn multipolygon() -> String {
    "a MultiPolygon is more than one area; add each as its own mask".to_owned()
}

type Px = (f64, f64);

/// Twice the signed area of triangle a, b, c: > 0 if they turn left.
#[inline]
fn orient(a: Px, b: Px, c: Px) -> f64 {
    (b.0 - a.0) * (c.1 - a.1) - (b.1 - a.1) * (c.0 - a.0)
}

/// True if `p`, already on the line through `a` and `b`, is between them.
#[inline]
fn within(a: Px, b: Px, p: Px) -> bool {
    p.0 >= a.0.min(b.0) && p.0 <= a.0.max(b.0) && p.1 >= a.1.min(b.1) && p.1 <= a.1.max(b.1)
}

/// True if `p` is on the segment from `a` to `b`.
#[inline]
fn on_segment(a: Px, b: Px, p: Px) -> bool {
    orient(a, b, p) == 0.0 && within(a, b, p)
}

/// True if the segments from `p1` to `p2` and from `q1` to `q2` have any
/// point in common.
fn segments_meet(p1: Px, p2: Px, q1: Px, q2: Px) -> bool {
    let d1 = orient(q1, q2, p1);
    let d2 = orient(q1, q2, p2);
    let d3 = orient(p1, p2, q1);
    let d4 = orient(p1, p2, q2);
    if ((d1 > 0.0 && d2 < 0.0) || (d1 < 0.0 && d2 > 0.0))
        && ((d3 > 0.0 && d4 < 0.0) || (d3 < 0.0 && d4 > 0.0))
    {
        return true;
    }
    (d1 == 0.0 && within(q1, q2, p1))
        || (d2 == 0.0 && within(q1, q2, p2))
        || (d3 == 0.0 && within(p1, p2, q1))
        || (d4 == 0.0 && within(p1, p2, q2))
}

/// Square of the distance from `p` to the segment from `a` to `b`.
fn segment_distance_sq(a: Px, b: Px, p: Px) -> f64 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let length_sq = dx * dx + dy * dy;
    let t = if length_sq == 0.0 {
        0.0
    } else {
        (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / length_sq).clamp(0.0, 1.0)
    };
    let (x, y) = (a.0 + t * dx - p.0, a.1 + t * dy - p.1);
    x * x + y * y
}

/// True if `p` is inside the polygon or on its outline.
#[inline]
fn polygon_contains(points: &[Px], p: Px) -> bool {
    let mut inside = false;
    let mut j = points.len() - 1;
    for (i, &a) in points.iter().enumerate() {
        let b = points[j];
        j = i;
        if (a.1 > p.1) != (b.1 > p.1) {
            // The edge crosses the row `p` is on. Count it if it's to the
            // right of `p`.
            let x = (b.0 - a.0) * (p.1 - a.1) / (b.1 - a.1) + a.0;
            if p.0 == x {
                return true;
            }
            inside ^= p.0 < x;
        } else if a.1 == p.1 && (a.0 == p.0 || (b.1 == p.1 && within(a, b, p))) {
            // On a vertex, or on a level edge.
            return true;
        }
    }
    inside
}

/// True if the segment from `a` to `b` has any point in the closed box
/// from `min` to `max`.
fn segment_meets_box(a: Px, b: Px, min: Px, max: Px) -> bool {
    if max_of(a, b).0 < min.0
        || min_of(a, b).0 > max.0
        || max_of(a, b).1 < min.1
        || min_of(a, b).1 > max.1
    {
        return false;
    }
    // The boxes overlap; the segment misses only if every corner is on the
    // same side of its line.
    let sides = [min, (max.0, min.1), max, (min.0, max.1)].map(|c| orient(a, b, c));
    !(sides.iter().all(|&s| s > 0.0) || sides.iter().all(|&s| s < 0.0))
}

/// The parameters, in [0, 1], where the segment from `a` to `b` meets the
/// polygon's outline.
fn outline_crossings(points: &[Px], a: Px, b: Px, ts: &mut Vec<f64>) {
    let d = (b.0 - a.0, b.1 - a.1);
    let length_sq = d.0 * d.0 + d.1 * d.1;
    let cross = |u: Px, v: Px| u.0 * v.1 - u.1 * v.0;
    let mut j = points.len() - 1;
    for (i, &q1) in points.iter().enumerate() {
        let q2 = points[j];
        j = i;
        let e = (q2.0 - q1.0, q2.1 - q1.1);
        let w = (q1.0 - a.0, q1.1 - a.1);
        let denominator = cross(d, e);
        if denominator != 0.0 {
            let t = cross(w, e) / denominator;
            let u = cross(w, d) / denominator;
            if (0.0..=1.0).contains(&t) && (0.0..=1.0).contains(&u) {
                ts.push(t);
            }
        } else if cross(w, d) == 0.0 && length_sq > 0.0 {
            // Along the same line: where the edge's ends are on the segment.
            for q in [q1, q2] {
                let t = ((q.0 - a.0) * d.0 + (q.1 - a.1) * d.1) / length_sq;
                if (0.0..=1.0).contains(&t) {
                    ts.push(t);
                }
            }
        }
    }
}

enum Shape {
    Circle { x: f64, y: f64, radius_sq: f64 },
    Polygon(Vec<Px>),
}

/// One mask, in a tile's pixels.
struct PixelMask {
    /// Bounding box: left, top, right, bottom (y grows down).
    min: Px,
    max: Px,
    shape: Shape,
}

impl PixelMask {
    #[inline]
    fn boxes(&self, min: Px, max: Px) -> bool {
        min.0 <= self.max.0 && max.0 >= self.min.0 && min.1 <= self.max.1 && max.1 >= self.min.1
    }

    #[inline]
    fn contains(&self, p: Px) -> bool {
        if !self.boxes(p, p) {
            return false;
        }
        match &self.shape {
            Shape::Circle { x, y, radius_sq } => {
                let (dx, dy) = (p.0 - x, p.1 - y);
                dx * dx + dy * dy <= *radius_sq
            }
            Shape::Polygon(points) => polygon_contains(points, p),
        }
    }

    /// True if any of the pixel square from `min` to `max` (closed) is in
    /// the mask.
    fn meets_box(&self, min: Px, max: Px) -> bool {
        if !self.boxes(min, max) {
            return false;
        }
        match &self.shape {
            Shape::Circle { x, y, radius_sq } => {
                let (dx, dy) = (x.clamp(min.0, max.0) - x, y.clamp(min.1, max.1) - y);
                dx * dx + dy * dy <= *radius_sq
            }
            Shape::Polygon(points) => {
                let center = ((min.0 + max.0) / 2.0, (min.1 + max.1) / 2.0);
                if polygon_contains(points, center) {
                    return true;
                }
                let mut j = points.len() - 1;
                for (i, &q) in points.iter().enumerate() {
                    if segment_meets_box(q, points[j], min, max) {
                        return true;
                    }
                    j = i;
                }
                false
            }
        }
    }

    /// Adds the stretches of the segment from `a` to `b` which are inside
    /// the mask, as parameters in [0, 1].
    fn inside(&self, a: Px, b: Px, spans: &mut Vec<(f64, f64)>) {
        if !self.boxes(min_of(a, b), max_of(a, b)) {
            return;
        }
        let d = (b.0 - a.0, b.1 - a.1);
        match &self.shape {
            Shape::Circle { x, y, radius_sq } => {
                let f = (a.0 - x, a.1 - y);
                let qa = d.0 * d.0 + d.1 * d.1;
                let qb = 2.0 * (f.0 * d.0 + f.1 * d.1);
                let qc = f.0 * f.0 + f.1 * f.1 - radius_sq;
                if qa == 0.0 {
                    if qc <= 0.0 {
                        spans.push((0.0, 1.0));
                    }
                    return;
                }
                let discriminant = qb * qb - 4.0 * qa * qc;
                if discriminant < 0.0 {
                    return;
                }
                let root = discriminant.sqrt();
                let (t0, t1) = ((-qb - root) / (2.0 * qa), (-qb + root) / (2.0 * qa));
                if t0 <= 1.0 && t1 >= 0.0 {
                    spans.push((t0.max(0.0), t1.min(1.0)));
                }
            }
            Shape::Polygon(points) => {
                let mut ts = vec![0.0, 1.0];
                outline_crossings(points, a, b, &mut ts);
                ts.sort_by(f64::total_cmp);
                ts.dedup();
                for pair in ts.windows(2) {
                    let t = (pair[0] + pair[1]) / 2.0;
                    if polygon_contains(points, (a.0 + d.0 * t, a.1 + d.1 * t)) {
                        spans.push((pair[0], pair[1]));
                    }
                }
            }
        }
    }
}

fn min_of(a: Px, b: Px) -> Px {
    (a.0.min(b.0), a.1.min(b.1))
}

fn max_of(a: Px, b: Px) -> Px {
    (a.0.max(b.0), a.1.max(b.1))
}

/// The masks which can hide something in one tile, in that tile's pixels.
/// Built once per tile; masks whose bounding box misses the tile are left
/// out, so a tile far from every mask pays nothing.
pub struct TileActivityMask {
    masks: Vec<PixelMask>,
    grid: Grid,
}

/// Cells across (and down) the grid.
const GRID: usize = 32;

/// A coarse grid over the masks' bounding boxes, saying which masks each
/// cell can hit. A point or line in a cell with none (most of them, as
/// masks are small next to a tile) is passed after one lookup, however
/// many masks there are.
struct Grid {
    min: Px,
    /// Cells per pixel, across and down.
    scale: Px,
    /// Bit `i` is mask `i`. Past 64 masks, every bit is set, and a cell
    /// with any mask is tested against all of them.
    cells: Vec<u64>,
}

impl Grid {
    fn new(masks: &[PixelMask]) -> Self {
        let min = masks
            .iter()
            .fold((f64::INFINITY, f64::INFINITY), |m, k| min_of(m, k.min));
        let max = masks
            .iter()
            .fold((f64::NEG_INFINITY, f64::NEG_INFINITY), |m, k| {
                max_of(m, k.max)
            });
        // A little short of `GRID` cells from `min` to `max`, so that `max`
        // is in the last cell, not past it.
        let scale = |lo: f64, hi: f64| {
            let scale = (GRID as f64 - 0.5) / (hi - lo);
            if scale.is_finite() { scale } else { 1.0 }
        };
        let mut grid = Grid {
            min,
            scale: (scale(min.0, max.0), scale(min.1, max.1)),
            cells: vec![0; GRID * GRID],
        };
        for (i, mask) in masks.iter().enumerate() {
            let bit = if masks.len() <= 64 { 1 << i } else { u64::MAX };
            let (x0, y0) = grid.cell_of(mask.min);
            let (x1, y1) = grid.cell_of(mask.max);
            for y in y0..=y1 {
                for x in x0..=x1 {
                    grid.cells[y * GRID + x] |= bit;
                }
            }
        }
        grid
    }

    /// The cell `p` is in, as fractional cells from the grid's corner.
    #[inline]
    fn position(&self, p: Px) -> Px {
        (
            (p.0 - self.min.0) * self.scale.0,
            (p.1 - self.min.1) * self.scale.1,
        )
    }

    /// The cell holding `p`, or the nearest one.
    #[inline]
    fn cell_of(&self, p: Px) -> (usize, usize) {
        let (x, y) = self.position(p);
        let index = |v: f64| (v.max(0.0) as usize).min(GRID - 1);
        (index(x), index(y))
    }

    /// The masks which can hit the point `p`.
    #[inline]
    fn at(&self, p: Px) -> u64 {
        let (x, y) = self.position(p);
        let size = GRID as f64;
        if x >= 0.0 && x < size && y >= 0.0 && y < size {
            self.cells[y as usize * GRID + x as usize]
        } else {
            0
        }
    }

    /// The masks which can hit anything in the box from `min` to `max`.
    #[inline]
    fn over(&self, min: Px, max: Px) -> u64 {
        let (lo, hi) = (self.position(min), self.position(max));
        let size = GRID as f64;
        if hi.0 < 0.0 || hi.1 < 0.0 || lo.0 >= size || lo.1 >= size {
            return 0;
        }
        let (x0, y0) = self.cell_of(min);
        let (x1, y1) = self.cell_of(max);
        let mut bits = 0;
        for row in self.cells[y0 * GRID..(y1 + 1) * GRID].as_chunks::<GRID>().0 {
            for cell in &row[x0..=x1] {
                bits |= cell;
            }
        }
        bits
    }
}

impl TileActivityMask {
    fn new(masks: Vec<PixelMask>) -> Self {
        let grid = Grid::new(&masks);
        Self { masks, grid }
    }

    /// The masks marked in `bits`, from [`Grid`].
    #[inline]
    fn marked(&self, bits: u64) -> impl Iterator<Item = &PixelMask> {
        let every = self.masks.len() > 64;
        let all: &[PixelMask] = if every && bits != 0 { &self.masks } else { &[] };
        let mut bits = if every { 0 } else { bits };
        std::iter::from_fn(move || {
            if bits == 0 {
                return None;
            }
            let i = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            Some(&self.masks[i])
        })
        .chain(all)
    }

    /// `masks` in the pixels of `tile`, drawn `pixels` across. Masks which
    /// miss `tile` are left out.
    pub(crate) fn build(tile: &Tile, masks: &[ActivityMask], pixels: f64) -> Self {
        let bbox = tile.xy_bounds();
        let scale = pixels / (bbox.right - bbox.left);
        let to_pixel = |x: f64, y: f64| ((x - bbox.left) * scale, (bbox.top - y) * scale);

        let masks = masks
            .iter()
            .filter_map(|mask| match &mask.area {
                MaskArea::Circle { lat, lon, radius } => {
                    let center = LonLat::new(*lon, *lat).xy()?;
                    let radius = radius * center.meter_scale();
                    if !radius.is_finite()
                        || !bbox.intersects_circle(center.0.x(), center.0.y(), radius)
                    {
                        return None;
                    }
                    let (x, y) = to_pixel(center.0.x(), center.0.y());
                    let r = radius * scale;
                    Some(PixelMask {
                        min: (x - r, y - r),
                        max: (x + r, y + r),
                        shape: Shape::Circle {
                            x,
                            y,
                            radius_sq: r * r,
                        },
                    })
                }
                MaskArea::Polygon { polygon } => {
                    let merc: Vec<WebMercator> = polygon
                        .iter()
                        .map(|&[lat, lon]| LonLat::new(lon, lat).xy())
                        .collect::<Option<_>>()?;
                    let outline = BBox {
                        left: merc.iter().map(|p| p.0.x()).fold(f64::INFINITY, f64::min),
                        right: merc
                            .iter()
                            .map(|p| p.0.x())
                            .fold(f64::NEG_INFINITY, f64::max),
                        bot: merc.iter().map(|p| p.0.y()).fold(f64::INFINITY, f64::min),
                        top: merc
                            .iter()
                            .map(|p| p.0.y())
                            .fold(f64::NEG_INFINITY, f64::max),
                    };
                    if outline.left > bbox.right
                        || outline.right < bbox.left
                        || outline.bot > bbox.top
                        || outline.top < bbox.bot
                    {
                        return None;
                    }
                    let points: Vec<Px> = merc.iter().map(|p| to_pixel(p.0.x(), p.0.y())).collect();
                    Some(PixelMask {
                        min: to_pixel(outline.left, outline.top),
                        max: to_pixel(outline.right, outline.bot),
                        shape: Shape::Polygon(points),
                    })
                }
            })
            .collect();

        TileActivityMask::new(masks)
    }

    /// True if there is nothing to hide in this tile's view.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.masks.is_empty()
    }

    /// True if any of pixel `x`, `y` is in a mask: the square from (x, y)
    /// to (x + 1, y + 1), edges included. A pixel the edge of a mask passes
    /// through is hidden, so a lit pixel is wholly outside every mask.
    #[inline]
    pub fn is_hidden(&self, x: i32, y: i32) -> bool {
        let min = (f64::from(x), f64::from(y));
        let max = (min.0 + 1.0, min.1 + 1.0);
        match self.grid.over(min, max) {
            0 => false,
            bits => self.marked(bits).any(|m| m.meets_box(min, max)),
        }
    }

    /// True if the position `x`, `y` is in a mask, or on its edge.
    #[inline]
    pub fn contains(&self, x: f64, y: f64) -> bool {
        let p = (x, y);
        match self.grid.at(p) {
            0 => false,
            bits => self.marked(bits).any(|m| m.contains(p)),
        }
    }

    /// True if a pixel drawn for the line from `a` to `b` might be in a mask:
    /// one is within a pixel of the line's bounding box. Otherwise the line
    /// can be drawn without testing its pixels.
    #[inline]
    pub fn near(&self, a: Px, b: Px) -> bool {
        let (min, max) = (min_of(a, b), max_of(a, b));
        let (min, max) = ((min.0 - 1.0, min.1 - 1.0), (max.0 + 1.0, max.1 + 1.0));
        self.marked(self.grid.over(min, max))
            .any(|m| m.boxes(min, max))
    }

    /// The parts of the segment from `a` to `b` outside every mask, as
    /// parameters along it in [0, 1]. Masks include their edges, so each
    /// part ends on a mask's edge or at `a` or `b`. A line which only
    /// touches a mask's edge, at a single point, is left whole.
    pub fn visible_parts(&self, a: Px, b: Px) -> Vec<(f64, f64)> {
        let mut spans = vec![];
        for mask in self.marked(self.grid.over(min_of(a, b), max_of(a, b))) {
            mask.inside(a, b, &mut spans);
        }
        spans.retain(|(t0, t1)| t1 > t0);
        spans.sort_by(|x, y| x.0.total_cmp(&y.0));

        let mut parts = vec![];
        let mut from = 0.0;
        for (t0, t1) in spans {
            if t0 > from {
                parts.push((from, t0));
            }
            from = f64::max(from, t1);
        }
        if from < 1.0 {
            parts.push((from, 1.0));
        }
        parts
    }

    #[cfg(test)]
    pub(crate) fn polygon_in_pixels(points: Vec<Px>) -> Self {
        let min = points
            .iter()
            .fold((f64::INFINITY, f64::INFINITY), |m, p| min_of(m, *p));
        let max = points
            .iter()
            .fold((f64::NEG_INFINITY, f64::NEG_INFINITY), |m, p| max_of(m, *p));
        TileActivityMask::new(vec![PixelMask {
            min,
            max,
            shape: Shape::Polygon(points),
        }])
    }

    #[cfg(test)]
    pub(crate) fn circle_in_pixels(x: f64, y: f64, radius: f64) -> Self {
        TileActivityMask::new(vec![PixelMask {
            min: (x - radius, y - radius),
            max: (x + radius, y + radius),
            shape: Shape::Circle {
                x,
                y,
                radius_sq: radius * radius,
            },
        }])
    }
}

/// Where `polygon_around` gets its random numbers.
pub trait RandomSource {
    fn next_u64(&mut self) -> Result<u64>;

    /// A number in [0, 1).
    fn unit(&mut self) -> Result<f64> {
        Ok((self.next_u64()? >> 11) as f64 / (1u64 << 53) as f64)
    }
}

/// The operating system's random number source, through `getrandom`.
pub struct OsRandom;

impl RandomSource for OsRandom {
    fn next_u64(&mut self) -> Result<u64> {
        getrandom::u64().map_err(|e| anyhow!("the system's random number source failed: {e}"))
    }
}

/// How far the shape's center can be from the place, as a multiple of the
/// radius. The place is anywhere in a disc this size around the center,
/// with every spot in it equally likely.
pub const AROUND_SHIFT: f64 = 1.2;

/// Vertex distances run from the smallest which keeps the guarantee to
/// this much more than it (0.6 is 1.6 times).
const AROUND_SPREAD: f64 = 0.6;

/// How far each vertex's angle can move from even spacing, as a share of
/// the spacing.
const AROUND_JITTER: f64 = 0.3;

/// An irregular polygon which hides everything within `radius` ground
/// meters of `place`, without being centered on it. Returns the points as
/// `[latitude, longitude]`; nothing else about `place` is kept.
///
/// The shape is a star of 12 to 20 points around a center `c`, which is
/// `place` moved in a random direction by `AROUND_SHIFT * radius * sqrt(u)`
/// (`u` uniform in [0, 1)). So `place` is equally likely to be anywhere
/// within `AROUND_SHIFT * radius` of `c`.
///
/// Every vertex is far enough from `c` that the polygon holds the disc of
/// `(AROUND_SHIFT + 1) * radius` around `c`, which holds the disc to be
/// hidden wherever in its range `place` is. How far out each vertex is
/// then depends only on the random numbers, never on where `place` is
/// within that range. Given the shape, every position of `place` within
/// `AROUND_SHIFT * radius` of `c` is as likely as any other, and nothing
/// measured from the shape (its centroid, bounding box, or the center of
/// the largest circle it holds) is any closer to `place` than `c` is.
///
/// Work is in Web Mercator meters, where tiles are drawn and edges are
/// straight. The radius is turned into Mercator meters with the scale at
/// the disc's latitude furthest from the equator, so the disc is covered in
/// ground meters too. The guarantee is checked exactly on the points as
/// they'll be stored (`place` inside, and every edge at least the radius
/// from it), and a shape which fails is drawn again.
pub fn polygon_around(
    place: LonLat,
    radius: f64,
    rng: &mut impl RandomSource,
) -> Result<Vec<[f64; 2]>> {
    if !radius.is_finite() || radius <= 0.0 {
        bail!("the radius must be a distance of more than 0 meters");
    }
    let (lon, lat) = (place.0.x(), place.0.y());
    if !lat.is_finite() || !lon.is_finite() {
        bail!("--generated must be a latitude and longitude");
    }

    // Ground meters to Mercator meters grows away from the equator. Use the
    // largest scale anywhere in the disc.
    let furthest = lat.abs().to_radians() + radius / EARTH_RADIUS_METERS;
    if furthest >= MAX_LATITUDE.to_radians() {
        bail!("--generated is too near the edge of the Web Mercator map for a mask");
    }
    let hide = radius / furthest.cos();
    let shift = AROUND_SHIFT * hide;

    let p = to_mercator([lat, lon]);

    for _ in 0..100 {
        let angle = 2.0 * PI * rng.unit()?;
        let d = shift * rng.unit()?.sqrt();
        let c = (p.0 + d * angle.cos(), p.1 + d * angle.sin());

        let n = 12 + (rng.next_u64()? % 9) as usize;
        let step = 2.0 * PI / n as f64;
        let start = 2.0 * PI * rng.unit()?;
        let mut angles = Vec::with_capacity(n);
        for i in 0..n {
            let jitter = AROUND_JITTER * (2.0 * rng.unit()? - 1.0);
            angles.push(start + (i as f64 + jitter) * step);
        }

        // Between two vertices at least `r` from `c`, with a gap of `g`
        // between them, the edge is at least `r * cos(g / 2)` from `c`.
        let widest = (0..n)
            .map(|i| {
                let next = if i + 1 < n {
                    angles[i + 1]
                } else {
                    angles[0] + 2.0 * PI
                };
                next - angles[i]
            })
            .fold(0.0, f64::max);
        let least = (shift + hide) / (widest / 2.0).cos();

        let mut points = Vec::with_capacity(n);
        for &a in &angles {
            let r = least * (1.0 + AROUND_SPREAD * rng.unit()?);
            points.push(to_latlon(c.0 + r * a.cos(), c.1 + r * a.sin()));
        }

        let points = check_polygon(points).map_err(|_| {
            anyhow!(
                "--generated is too near the edge of the map, or the 180th meridian, for a mask"
            )
        })?;
        if hides(&points, p, hide) {
            return Ok(points);
        }
    }

    bail!("couldn't make a shape which hides the place")
}

/// True if the polygon, as stored, holds `p` (Mercator meters) with every
/// edge at least `distance` (Mercator meters) from it.
fn hides(points: &[[f64; 2]], p: Px, distance: f64) -> bool {
    let merc: Vec<Px> = points.iter().map(|&q| to_mercator(q)).collect();
    if !polygon_contains(&merc, p) {
        return false;
    }
    let mut j = merc.len() - 1;
    for (i, &a) in merc.iter().enumerate() {
        if segment_distance_sq(a, merc[j], p) < distance * distance {
            return false;
        }
        j = i;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// SplitMix64, for repeatable tests.
    pub struct Seeded(pub u64);

    impl RandomSource for Seeded {
        fn next_u64(&mut self) -> Result<u64> {
            self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            Ok(z ^ (z >> 31))
        }
    }

    fn square() -> Vec<[f64; 2]> {
        vec![
            [42.0, -83.0],
            [42.0, -82.99],
            [42.01, -82.99],
            [42.01, -83.0],
        ]
    }

    #[test]
    fn test_old_circle_entries_still_load() {
        let stored = r#"[{"name":"home","lat":42.5,"lng":-83.25,"radius":500.0}]"#;
        let masks: Vec<ActivityMask> = serde_json::from_str(stored).unwrap();
        assert_eq!(
            masks,
            vec![ActivityMask::circle("home", 42.5, -83.25, 500.0)]
        );
        // And are written back under the name in use now.
        assert_eq!(
            serde_json::to_string(&masks).unwrap(),
            stored.replace("lng", "lon")
        );
    }

    #[test]
    fn test_polygon_round_trips() {
        let mask = ActivityMask::polygon("work", square()).unwrap();
        let json = serde_json::to_string(&mask).unwrap();
        assert_eq!(
            json,
            r#"{"name":"work","polygon":[[42.0,-83.0],[42.0,-82.99],[42.01,-82.99],[42.01,-83.0]]}"#
        );
        assert_eq!(serde_json::from_str::<ActivityMask>(&json).unwrap(), mask);
        assert!(mask.validate().is_ok());
        assert_eq!(
            mask.to_string(),
            "work - polygon, 4 points (about 827 m by 1.1 km)"
        );
    }

    #[test]
    fn test_stored_bad_polygon_is_refused() {
        let stored = r#"{"name":"bad","polygon":[[42.0,-83.0],[42.0,-82.99]]}"#;
        let mask: ActivityMask = serde_json::from_str(stored).unwrap();
        let err = mask.validate().unwrap_err().to_string();
        assert!(err.contains("'bad'") && err.contains("at least 3"), "{err}");
    }

    #[test]
    fn test_polygon_refusals() {
        let refused = |points: Vec<[f64; 2]>, expected: &str| {
            let err = check_polygon(points).unwrap_err().to_string();
            assert!(err.contains(expected), "{err:?} lacks {expected:?}");
        };

        refused(
            vec![[1.0, 1.0], [1.0, 2.0]],
            "at least 3 points, this one has 2",
        );
        // The closing point doesn't count.
        refused(
            vec![[1.0, 1.0], [1.0, 2.0], [1.0, 1.0]],
            "at least 3 points, this one has 2",
        );
        let many: Vec<[f64; 2]> = (0..257)
            .map(|i| {
                let a = 2.0 * PI * f64::from(i) / 257.0;
                [a.sin(), a.cos()]
            })
            .collect();
        refused(many, "at most 256 points, this one has 257");
        refused(
            vec![[1.0, 1.0], [f64::NAN, 2.0], [2.0, 2.0]],
            "point 2 is not",
        );
        refused(
            vec![[1.0, 1.0], [1.0, f64::INFINITY], [2.0, 2.0]],
            "point 2 is not",
        );
        refused(
            vec![[1.0, 1.0], [86.0, 2.0], [2.0, 2.0]],
            "point 2: latitude 86",
        );
        refused(
            vec![[1.0, 1.0], [1.0, 181.0], [2.0, 2.0]],
            "point 2: longitude 181",
        );
        refused(
            vec![[1.0, 1.0], [2.0, 2.0], [1.0, 2.0], [2.0, 2.0]],
            "points 2 and 4 are the same",
        );
        refused(
            vec![[1.0, -170.0], [2.0, 170.0], [3.0, -170.0]],
            "more than 180 degrees",
        );
        refused(vec![[1.0, 1.0], [1.0, 2.0], [1.0, 3.0]], "no area");
        // A bow tie.
        refused(
            vec![[0.0, 0.0], [1.0, 1.0], [1.0, 0.0], [0.0, 1.0]],
            "edges cross (the edge from point 1 and the edge from point 3)",
        );
        // An edge which runs back along the one before it.
        refused(
            vec![[0.0, 0.0], [0.0, 2.0], [0.0, 1.0], [1.0, 1.0]],
            "edges cross",
        );
        // A point on another edge.
        refused(
            vec![[0.0, 0.0], [0.0, 2.0], [1.0, 2.0], [0.0, 1.0], [1.0, 0.0]],
            "edges cross",
        );

        // These are all fine.
        assert_eq!(check_polygon(square()).unwrap(), square());
        let mut closed = square();
        closed.push(closed[0]);
        assert_eq!(check_polygon(closed).unwrap(), square());
        // Concave.
        assert!(
            check_polygon(vec![
                [0.0, 0.0],
                [0.0, 2.0],
                [1.0, 1.0],
                [2.0, 2.0],
                [2.0, 0.0]
            ])
            .is_ok()
        );
    }

    #[test]
    fn test_polygon_arg() {
        assert_eq!(
            parse_polygon_arg("42.0,-83.0 42.0,-82.99  42.01, -82.99\n42.01,-83.0").unwrap(),
            square()
        );
        let err = parse_polygon_arg("42.0,-83.0 42.0 -82.99").unwrap_err();
        assert!(err.to_string().contains("point 2"), "{err}");
    }

    #[test]
    fn test_geojson_forms() {
        let ring = "[[-83.0,42.0],[-82.99,42.0],[-82.99,42.01],[-83.0,42.01],[-83.0,42.0]]";
        let polygon = format!(r#"{{"type":"Polygon","coordinates":[{ring}]}}"#);
        let feature = format!(r#"{{"type":"Feature","properties":{{}},"geometry":{polygon}}}"#);
        let point = r#"{"type":"Feature","geometry":{"type":"Point","coordinates":[1,2]}}"#;
        let collection =
            format!(r#"{{"type":"FeatureCollection","features":[{point},{feature}]}}"#);

        for text in [&polygon, &feature, &collection] {
            let points = polygon_from_geojson(text).unwrap();
            assert_eq!(check_polygon(points).unwrap(), square(), "{text}");
        }

        let refused = |text: &str, expected: &str| {
            let err = polygon_from_geojson(text).unwrap_err().to_string();
            assert!(err.contains(expected), "{err:?} lacks {expected:?}");
        };
        refused(
            &format!(r#"{{"type":"Polygon","coordinates":[{ring},{ring}]}}"#),
            "has 1 holes",
        );
        let multi = format!(r#"{{"type":"MultiPolygon","coordinates":[[{ring}]]}}"#);
        refused(&multi, "add each as its own mask");
        refused(
            &format!(r#"{{"type":"Feature","geometry":{multi}}}"#),
            "add each as its own mask",
        );
        refused(
            &format!(r#"{{"type":"FeatureCollection","features":[{feature},{feature}]}}"#),
            "has 2 Polygon features",
        );
        refused(
            &format!(r#"{{"type":"FeatureCollection","features":[{point}]}}"#),
            "no Polygon feature",
        );
        refused(point, "got a Point");
        refused("not json", "not valid GeoJSON");
        refused(
            r#"{"type":"Polygon","coordinates":[[[1,2],["a",3]]]}"#,
            "position 2",
        );
    }

    #[test]
    fn test_geojson_output() {
        let mask = ActivityMask::polygon("work", square()).unwrap();
        let feature = mask.to_geojson();
        assert_eq!(feature["properties"]["name"], "work");
        assert_eq!(feature["properties"]["kind"], "polygon");
        let back = polygon_from_geojson(&feature.to_string()).unwrap();
        assert_eq!(check_polygon(back).unwrap(), square());

        // A circle's outline goes around all of it.
        let circle = ActivityMask::circle("home", 42.0, -83.0, 500.0);
        let feature = circle.to_geojson();
        assert_eq!(feature["properties"]["radius"], 500.0);
        let outline = check_polygon(polygon_from_geojson(&feature.to_string()).unwrap()).unwrap();
        assert_eq!(outline.len(), 64);
        let center = to_mercator([42.0, -83.0]);
        let scale = (center.1 / EARTH_RADIUS_METERS).cosh();
        assert!(hides(&outline, center, 500.0 * scale * 0.999_999));
    }

    /// Ground meters between two places, on the sphere the map uses.
    fn haversine(a: [f64; 2], b: [f64; 2]) -> f64 {
        let (la, lb) = (a[0].to_radians(), b[0].to_radians());
        let dlat = lb - la;
        let dlon = (b[1] - a[1]).to_radians();
        let h = (dlat / 2.0).sin().powi(2) + la.cos() * lb.cos() * (dlon / 2.0).sin().powi(2);
        2.0 * EARTH_RADIUS_METERS * h.sqrt().asin()
    }

    /// The place `meters` from `from` in direction `bearing` (radians).
    fn destination(from: [f64; 2], bearing: f64, meters: f64) -> [f64; 2] {
        let d = meters / EARTH_RADIUS_METERS;
        let (lat, lon) = (from[0].to_radians(), from[1].to_radians());
        let lat2 = (lat.sin() * d.cos() + lat.cos() * d.sin() * bearing.cos()).asin();
        let lon2 =
            lon + (bearing.sin() * d.sin() * lat.cos()).atan2(d.cos() - lat.sin() * lat2.sin());
        [lat2.to_degrees(), lon2.to_degrees()]
    }

    #[test]
    fn test_around_hides_the_radius_in_ground_meters() {
        let mut rng = Seeded(1);
        for lat in [0.0, 45.0, 70.0] {
            let place = [lat, 10.0];
            for radius in [200.0, 500.0, 5000.0] {
                for _ in 0..1000 {
                    let points =
                        polygon_around(LonLat::new(place[1], place[0]), radius, &mut rng).unwrap();
                    assert!((12..=20).contains(&points.len()));
                    check_polygon(points.clone()).unwrap();

                    // Every edge, as drawn (straight in Mercator), stays at
                    // least the radius from the place, in ground meters.
                    let merc: Vec<Px> = points.iter().map(|&q| to_mercator(q)).collect();
                    for i in 0..merc.len() {
                        let (a, b) = (merc[i], merc[(i + 1) % merc.len()]);
                        for k in 0..=16 {
                            let t = f64::from(k) / 16.0;
                            let q = to_latlon(a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t);
                            let d = haversine(place, q);
                            assert!(d >= radius, "{lat}: an edge is {d} m from the place");
                        }
                    }
                    // And the places at the radius are inside.
                    for k in 0..16 {
                        let bearing = 2.0 * PI * f64::from(k) / 16.0;
                        let q = to_mercator(destination(place, bearing, radius));
                        assert!(polygon_contains(&merc, q));
                    }
                }
            }
        }
    }

    #[test]
    fn test_around_refuses_the_map_edge() {
        let err = polygon_around(LonLat::new(0.0, 85.0), 50_000.0, &mut Seeded(1)).unwrap_err();
        assert!(
            err.to_string().contains("edge of the Web Mercator map"),
            "{err}"
        );
        let err = polygon_around(LonLat::new(179.99, 0.0), 500.0, &mut Seeded(1)).unwrap_err();
        assert!(err.to_string().contains("180th meridian"), "{err}");
    }

    /// Ways to guess the place from a shape.
    fn estimates(merc: &[Px]) -> [Px; 4] {
        let n = merc.len();

        // Area centroid.
        let (mut area, mut cx, mut cy) = (0.0, 0.0, 0.0);
        for i in 0..n {
            let (a, b) = (merc[i], merc[(i + 1) % n]);
            let cross = a.0 * b.1 - b.0 * a.1;
            area += cross;
            cx += (a.0 + b.0) * cross;
            cy += (a.1 + b.1) * cross;
        }
        let centroid = (cx / (3.0 * area), cy / (3.0 * area));

        let min = merc
            .iter()
            .fold((f64::INFINITY, f64::INFINITY), |m, p| min_of(m, *p));
        let max = merc
            .iter()
            .fold((f64::NEG_INFINITY, f64::NEG_INFINITY), |m, p| max_of(m, *p));
        let bbox_center = ((min.0 + max.0) / 2.0, (min.1 + max.1) / 2.0);

        let vertex_mean = (
            merc.iter().map(|p| p.0).sum::<f64>() / n as f64,
            merc.iter().map(|p| p.1).sum::<f64>() / n as f64,
        );

        // Center of the largest circle inside: a grid search, then finer
        // grids around the best point.
        let clearance = |p: Px| {
            if !polygon_contains(merc, p) {
                return -1.0;
            }
            (0..n)
                .map(|i| segment_distance_sq(merc[i], merc[(i + 1) % n], p))
                .fold(f64::INFINITY, f64::min)
        };
        let mut best = bbox_center;
        let mut half = ((max.0 - min.0).max(max.1 - min.1)) / 2.0;
        for _ in 0..6 {
            let around = best;
            for i in -8..=8 {
                for j in -8..=8 {
                    let p = (
                        around.0 + half * f64::from(i) / 8.0,
                        around.1 + half * f64::from(j) / 8.0,
                    );
                    if clearance(p) > clearance(best) {
                        best = p;
                    }
                }
            }
            half /= 4.0;
        }

        [centroid, best, bbox_center, vertex_mean]
    }

    #[test]
    fn test_around_does_not_give_the_place_away() {
        const NAMES: [&str; 4] = [
            "centroid",
            "largest inscribed circle",
            "bounding box",
            "vertex mean",
        ];
        const SHAPES: usize = 3000;
        let radius = 500.0;
        let place = [42.3, -83.7];
        let p = to_mercator(place);
        let scale = 1.0 / (place[0].to_radians() + radius / EARTH_RADIUS_METERS).cos();
        let shift = AROUND_SHIFT * radius * scale;

        let mut rng = Seeded(42);
        let mut distance = [0.0; 4];
        let mut direction = [(0.0, 0.0); 4];
        let mut octants = [[0usize; 8]; 4];
        for _ in 0..SHAPES {
            let points = polygon_around(LonLat::new(place[1], place[0]), radius, &mut rng).unwrap();
            let merc: Vec<Px> = points.iter().map(|&q| to_mercator(q)).collect();
            for (k, e) in estimates(&merc).into_iter().enumerate() {
                let (dx, dy) = (p.0 - e.0, p.1 - e.1);
                let d = dx.hypot(dy);
                distance[k] += d;
                direction[k].0 += dx / d;
                direction[k].1 += dy / d;
                let octant = ((dy.atan2(dx) + PI) / (PI / 4.0)) as usize % 8;
                octants[k][octant] += 1;
            }
        }

        for k in 0..4 {
            let mean = distance[k] / SHAPES as f64 / shift;
            // How far the mean direction is from nothing: about
            // 1 / sqrt(SHAPES) (0.018) if directions are even.
            let resultant = direction[k].0.hypot(direction[k].1) / SHAPES as f64;
            println!(
                "{}: mean distance {mean:.3} D, mean direction {resultant:.3}, octants {:?}",
                NAMES[k], octants[k]
            );
            // Uniform in the disc gives 2/3.
            assert!(mean > 0.6, "{}: {mean:.3} of D", NAMES[k]);
            assert!(resultant < 0.06, "{}: {resultant:.3}", NAMES[k]);
            for &count in &octants[k] {
                let expected = SHAPES as f64 / 8.0;
                assert!(
                    (count as f64 - expected).abs() < 0.25 * expected,
                    "{}: {:?}",
                    NAMES[k],
                    octants[k]
                );
            }
        }
    }

    #[test]
    fn test_os_random() {
        let mut rng = OsRandom;
        let points = polygon_around(LonLat::new(-83.0, 42.0), 500.0, &mut rng).unwrap();
        assert!((12..=20).contains(&points.len()));
        assert_ne!(rng.next_u64().unwrap(), rng.next_u64().unwrap());
    }

    #[test]
    fn test_pixel_mask_tests() {
        let triangle = vec![(0.0, 0.0), (10.0, 0.0), (0.0, 10.0)];
        let mask = TileActivityMask::new(vec![PixelMask {
            min: (0.0, 0.0),
            max: (10.0, 10.0),
            shape: Shape::Polygon(triangle),
        }]);

        // A pixel is the square from (x, y) to (x + 1, y + 1), and is
        // hidden if any of it, edges included, is in the mask.
        assert!(mask.is_hidden(1, 1));
        assert!(mask.is_hidden(0, 5), "on the edge");
        assert!(mask.is_hidden(5, 5), "a corner on the slanted edge");
        assert!(mask.is_hidden(-1, 1), "its side on the edge");
        assert!(mask.is_hidden(9, -1), "over the corner");
        assert!(!mask.is_hidden(6, 6));
        assert!(!mask.is_hidden(-2, 1));
        assert!(!mask.is_hidden(5, -2));

        let parts = |mask: &TileActivityMask, a: Px, b: Px| mask.visible_parts(a, b);
        let close = |got: Vec<(f64, f64)>, expected: &[(f64, f64)]| {
            assert_eq!(got.len(), expected.len(), "{got:?}");
            for (g, e) in got.iter().zip(expected) {
                assert!(
                    (g.0 - e.0).abs() < 1e-12 && (g.1 - e.1).abs() < 1e-12,
                    "{got:?}"
                );
            }
        };
        // Through, with neither end inside: the two outside parts.
        close(
            parts(&mask, (-5.0, 2.0), (20.0, 2.0)),
            &[(0.0, 0.2), (0.52, 1.0)],
        );
        // One end inside: from the edge on.
        close(parts(&mask, (1.0, 1.0), (20.0, 1.0)), &[(8.0 / 19.0, 1.0)]);
        // Both inside: nothing.
        close(parts(&mask, (1.0, 1.0), (2.0, 2.0)), &[]);
        // Touching a corner only: all of it.
        close(parts(&mask, (-5.0, 10.0), (5.0, 10.0)), &[(0.0, 1.0)]);
        // Along an edge, which is part of the mask.
        close(parts(&mask, (-5.0, 15.0), (5.0, 5.0)), &[(0.0, 0.5)]);
        // Missing it.
        close(parts(&mask, (-5.0, -1.0), (20.0, -1.0)), &[(0.0, 1.0)]);
        assert!(mask.near((-5.0, -1.0), (20.0, -1.0)));
        assert!(!mask.near((-5.0, -2.5), (20.0, -2.5)));

        let circle = TileActivityMask::circle_in_pixels(0.0, 0.0, 10.0);
        let edge = 19f64.sqrt();
        close(
            parts(&circle, (-20.0, 9.0), (20.0, 9.0)),
            &[(0.0, (20.0 - edge) / 40.0), ((20.0 + edge) / 40.0, 1.0)],
        );
        close(parts(&circle, (-20.0, 10.0), (20.0, 10.0)), &[(0.0, 1.0)]);
        close(parts(&circle, (-20.0, 0.0), (0.0, 0.0)), &[(0.0, 0.5)]);

        // Two masks on one line.
        let both = TileActivityMask::new(vec![
            PixelMask {
                min: (-1.0, -1.0),
                max: (1.0, 1.0),
                shape: Shape::Circle {
                    x: 0.0,
                    y: 0.0,
                    radius_sq: 1.0,
                },
            },
            PixelMask {
                min: (9.0, -1.0),
                max: (11.0, 1.0),
                shape: Shape::Circle {
                    x: 10.0,
                    y: 0.0,
                    radius_sq: 1.0,
                },
            },
        ]);
        close(
            parts(&both, (-5.0, 0.0), (15.0, 0.0)),
            &[(0.0, 0.2), (0.3, 0.7), (0.8, 1.0)],
        );

        // Past 64 masks, every one is tested in a cell with any.
        for count in [3, 64, 65, 200] {
            let masks: Vec<PixelMask> = (0..count)
                .map(|i| {
                    let x = f64::from(i) * 10.0;
                    PixelMask {
                        min: (x - 2.0, -2.0),
                        max: (x + 2.0, 2.0),
                        shape: Shape::Circle {
                            x,
                            y: 0.0,
                            radius_sq: 4.0,
                        },
                    }
                })
                .collect();
            let mask = TileActivityMask::new(masks);
            for i in 0..count {
                let x = i * 10;
                assert!(
                    mask.is_hidden(x, 0) && mask.is_hidden(x + 2, 0),
                    "{count}: {i}"
                );
                assert!(mask.is_hidden(x - 3, 0), "{count}: {i}");
                assert!(
                    !mask.is_hidden(x + 3, 0) && !mask.is_hidden(x, 3),
                    "{count}: {i}"
                );
                assert!(mask.contains(f64::from(x) + 2.0, 0.0), "{count}: {i}");
                assert!(!mask.contains(f64::from(x) + 2.1, 0.0), "{count}: {i}");
            }
            let last = f64::from(count - 1) * 10.0;
            close(
                parts(&mask, (last, -5.0), (last, 5.0)),
                &[(0.0, 0.3), (0.7, 1.0)],
            );
            assert!(!mask.near((last + 5.0, -5.0), (last + 5.0, 5.0)));
            assert!(mask.near((last + 2.5, -5.0), (last + 2.5, 5.0)));
        }
    }
}

use std::error::Error;
use std::fmt::Display;
use std::str::FromStr;

use anyhow::{Result, anyhow};
use geo_types::Coord;
use rayon::prelude::*;
use rusqlite::{ToSql, params};
use serde::{Deserialize, Deserializer};

use crate::db::{ActivityFilter, Config, Database, decode_line};
use crate::tile::{Tile, TileActivityMask, TileBounds, WebMercatorViewport};

#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PresetTheme {
    Dark,
    Light,
}

pub struct GradientPreset {
    pub name: &'static str,
    pub theme: PresetTheme,
    pub stops: &'static [(u8, [u8; 4])],
    pub gradient: PresetGradient,
}

/// A preset's palette, built from its stops the first time it's used. The
/// blending (see [`LinearGradient::from_stops`]) can't be done in a `const`,
/// so a preset, which is a `static`, can't hold the palette itself. Derefs to
/// the [`LinearGradient`].
pub struct PresetGradient {
    stops: &'static [(u8, [u8; 4])],
    built: std::sync::OnceLock<LinearGradient>,
}

impl std::ops::Deref for PresetGradient {
    type Target = LinearGradient;

    fn deref(&self) -> &LinearGradient {
        self.built
            .get_or_init(|| LinearGradient::from_stops(self.stops))
    }
}

impl GradientPreset {
    const fn new(name: &'static str, theme: PresetTheme, stops: &'static [(u8, [u8; 4])]) -> Self {
        GradientPreset {
            name,
            theme,
            stops,
            gradient: PresetGradient {
                stops,
                built: std::sync::OnceLock::new(),
            },
        }
    }

    pub fn stops_string(&self) -> String {
        self.stops
            .iter()
            .map(|(t, [r, g, b, a])| match a {
                0xff => format!("{t}:{r:02x}{g:02x}{b:02x}"),
                _ => format!("{t}:{r:02x}{g:02x}{b:02x}{a:02x}"),
            })
            .collect::<Vec<_>>()
            .join(";")
    }
}

pub static ORANGE: GradientPreset = GradientPreset::new(
    "orange",
    PresetTheme::Dark,
    &[
        (1, [0xfc, 0x4a, 0x1a, 0xff]),
        (10, [0xf7, 0xb7, 0x33, 0xff]),
        (50, [0xfd, 0xed, 0xce, 0xff]),
    ],
);

pub static PINKISH: GradientPreset = GradientPreset::new(
    "pinkish",
    PresetTheme::Dark,
    &[
        (1, [0xff, 0xb1, 0xff, 0x7f]),
        (10, [0xff, 0xb1, 0xff, 0xff]),
        (50, [0xff, 0xff, 0xff, 0xff]),
    ],
);

pub static BLUE_RED: GradientPreset = GradientPreset::new(
    "blue-red",
    PresetTheme::Dark,
    &[
        (1, [0x3f, 0x5e, 0xfb, 0xff]),
        (10, [0xfc, 0x46, 0x6b, 0xff]),
        (50, [0xff, 0xff, 0xff, 0xff]),
    ],
);

pub static RED: GradientPreset = GradientPreset::new(
    "red",
    PresetTheme::Dark,
    &[
        (1, [0xb2, 0x0a, 0x2c, 0xff]),
        (10, [0xff, 0xfb, 0xd5, 0xff]),
        (50, [0xff, 0xff, 0xff, 0xff]),
    ],
);

// Presets from here on derive from the Tailwind CSS color palette.
pub static GLACIER: GradientPreset = GradientPreset::new(
    "glacier",
    PresetTheme::Dark,
    &[
        (1, [0x1e, 0x40, 0xaf, 0xff]),
        (6, [0x38, 0xbd, 0xf8, 0xff]),
        (25, [0xa5, 0xf3, 0xfc, 0xff]),
        (60, [0xf0, 0xfd, 0xff, 0xff]),
    ],
);

pub static EMBER: GradientPreset = GradientPreset::new(
    "ember",
    PresetTheme::Dark,
    &[
        (1, [0x7c, 0x1d, 0x6f, 0xff]),
        (6, [0xdb, 0x27, 0x77, 0xff]),
        (20, [0xfb, 0x92, 0x3c, 0xff]),
        (60, [0xfe, 0xf0, 0x8a, 0xff]),
    ],
);

pub static INK: GradientPreset = GradientPreset::new(
    "ink",
    PresetTheme::Light,
    &[
        (1, [0x3b, 0x82, 0xf6, 0xff]),
        (8, [0x1d, 0x4e, 0xd8, 0xff]),
        (30, [0x1e, 0x1b, 0x4b, 0xff]),
    ],
);

pub static BERRY: GradientPreset = GradientPreset::new(
    "berry",
    PresetTheme::Light,
    &[
        (1, [0xf4, 0x72, 0xb6, 0xff]),
        (6, [0xdb, 0x27, 0x77, 0xff]),
        (20, [0x9d, 0x17, 0x4d, 0xff]),
        (60, [0x4a, 0x04, 0x4e, 0xff]),
    ],
);

pub static RUST: GradientPreset = GradientPreset::new(
    "rust",
    PresetTheme::Light,
    &[
        (1, [0xfb, 0x92, 0x3c, 0xff]),
        (6, [0xea, 0x58, 0x0c, 0xff]),
        (25, [0x9a, 0x34, 0x12, 0xff]),
        (60, [0x45, 0x0a, 0x0a, 0xff]),
    ],
);

pub static GRAPHITE: GradientPreset = GradientPreset::new(
    "graphite",
    PresetTheme::Light,
    &[
        (1, [0x64, 0x74, 0x8b, 0xff]),
        (8, [0x33, 0x41, 0x55, 0xff]),
        (30, [0x0f, 0x17, 0x2a, 0xff]),
    ],
);

// Presets from here on take their colors from matplotlib's colormaps (CC0).
// Those for light maps run the other way, so more visits are darker there.
pub static VIRIDIS: GradientPreset = GradientPreset::new(
    "viridis",
    PresetTheme::Dark,
    &[
        (1, [0x41, 0x44, 0x87, 0xff]),
        (3, [0x2a, 0x78, 0x8e, 0xff]),
        (8, [0x22, 0xa8, 0x84, 0xff]),
        (20, [0x7a, 0xd1, 0x51, 0xff]),
        (60, [0xfd, 0xe7, 0x25, 0xff]),
    ],
);

pub static INFERNO: GradientPreset = GradientPreset::new(
    "inferno",
    PresetTheme::Dark,
    &[
        (1, [0x93, 0x26, 0x67, 0xff]),
        (4, [0xdd, 0x51, 0x3a, 0xff]),
        (15, [0xfc, 0xa5, 0x0a, 0xff]),
        (60, [0xfc, 0xff, 0xa4, 0xff]),
    ],
);

pub static VIRIDIS_LIGHT: GradientPreset = GradientPreset::new(
    "viridis-light",
    PresetTheme::Light,
    &[
        (1, [0x7a, 0xd1, 0x51, 0xff]),
        (3, [0x22, 0xa8, 0x84, 0xff]),
        (8, [0x2a, 0x78, 0x8e, 0xff]),
        (20, [0x41, 0x44, 0x87, 0xff]),
        (60, [0x44, 0x01, 0x54, 0xff]),
    ],
);

pub static MAGMA_LIGHT: GradientPreset = GradientPreset::new(
    "magma-light",
    PresetTheme::Light,
    &[
        (1, [0xfe, 0x9f, 0x6d, 0xff]),
        (4, [0xde, 0x49, 0x68, 0xff]),
        (15, [0x8c, 0x29, 0x81, 0xff]),
        (60, [0x3b, 0x0f, 0x70, 0xff]),
    ],
);

pub static PRESETS: [&GradientPreset; 14] = [
    &ORANGE,
    &PINKISH,
    &BLUE_RED,
    &RED,
    &GLACIER,
    &EMBER,
    &VIRIDIS,
    &INFERNO,
    &INK,
    &BERRY,
    &RUST,
    &GRAPHITE,
    &VIRIDIS_LIGHT,
    &MAGMA_LIGHT,
];

pub fn preset(name: &str) -> Option<&'static GradientPreset> {
    PRESETS.iter().copied().find(|p| p.name == name)
}

pub struct TileRaster {
    bounds: TileBounds,
    scale: u32,
    width: u32,
    tile_extent: u32,
    pixels: Vec<u8>,
    /// Set for a tile deeper than the deepest stored zoom.
    overzoom: Option<Overzoom>,
}

/// Where a tile deeper than the deepest stored zoom sits in the one stored
/// tile it's drawn from.
#[derive(Clone, Copy, Debug)]
struct Overzoom {
    /// How many zoom levels the tile is past its source tile. The tile is
    /// `tile_extent >> steps` stored units across.
    steps: u32,
    /// The tile's origin within its source tile, in stored units multiplied
    /// by `1 << steps`, so that the tile is `tile_extent` of them across.
    origin_x: i64,
    origin_y: i64,
}

impl TileRaster {
    fn new(tile: Tile, source: TileBounds, width: u32, tile_extent: u32) -> Self {
        // A tile drawn larger than it's stored is drawn by `overzoomed`.
        debug_assert!(width <= tile_extent, "Upscaling not supported");
        debug_assert!(width.is_power_of_two(), "width must be power of two");
        debug_assert!(source.z >= tile.z, "source zoom must be >= target zoom");

        let zoom_steps = (source.z - tile.z) as u32;
        let width_steps = tile_extent.ilog2() - width.ilog2();

        Self {
            width,
            tile_extent,
            pixels: vec![0; (width * width) as usize],
            bounds: source,
            scale: zoom_steps + width_steps,
            overzoom: None,
        }
    }

    /// A raster for `tile`, which is deeper than the deepest stored zoom, to
    /// be drawn from the lines of `source`, the one stored tile which holds
    /// it.
    fn overzoomed(tile: Tile, source: Tile, width: u32, tile_extent: u32) -> Self {
        debug_assert!(tile.z > source.z, "source zoom must be < target zoom");
        debug_assert!(width.is_power_of_two(), "width must be power of two");

        let steps = u32::from(tile.z - source.z);
        let extent = i64::from(tile_extent);
        Self {
            width,
            tile_extent,
            pixels: vec![0; (width * width) as usize],
            bounds: TileBounds::from(source.z, &source),
            scale: 0,
            overzoom: Some(Overzoom {
                steps,
                origin_x: i64::from(tile.x - (source.x << steps)) * extent,
                origin_y: i64::from(tile.y - (source.y << steps)) * extent,
            }),
        }
    }

    fn add_activity(
        &mut self,
        source_tile: &Tile,
        coords: impl IntoIterator<Item = Coord<u32>>,
        mask: &TileActivityMask,
    ) {
        debug_assert_eq!(source_tile.z, self.bounds.z);

        if let Some(overzoom) = self.overzoom {
            self.add_overzoomed(overzoom, coords, mask);
            return;
        }

        // Origin of source tile within target tile
        let x_offset = self.tile_extent * (source_tile.x - self.bounds.xmin);
        let y_offset = self.tile_extent * (source_tile.y - self.bounds.ymin);

        let tile_bbox = crate::tile::BBox::square(self.width as f64 - 1.0);

        let mut prev = None;
        for Coord { x, y } in coords {
            // Translate (x,y) to location in target tile.
            // [0..(width * STORED_TILE_WIDTH)]
            // A point past the edge of its tile is from a damaged database,
            // or from one stored with another `tile_extent`.
            let Some(y) = self.tile_extent.checked_sub(y) else {
                prev = None;
                continue;
            };
            let x = x + x_offset;
            let y = y + y_offset;

            // Scale the coordinates back down to [0..width]
            let x = x >> self.scale;
            let y = y >> self.scale;

            let Some(Coord { x: px, y: py }) = prev else {
                prev = Some(Coord { x, y });
                continue;
            };

            if x == px && y == py {
                continue;
            }
            prev = Some(Coord { x, y });

            // Pre-clamp the coordinates to the target tile bounds so we can
            // avoid a bounds check in the loop
            let Some((start, end)) = tile_bbox.clip_line(
                &geo::Point::new(px as f64, py as f64).into(),
                &geo::Point::new(x as f64, y as f64).into(),
            ) else {
                continue;
            };

            self.draw_line(
                (start.0.x() as i32, start.0.y() as i32),
                (end.0.x() as i32, end.0.y() as i32),
                mask,
            );
        }
    }

    /// As `add_activity`, for a tile deeper than the deepest stored zoom.
    /// The lines are the source tile's, moved and scaled up to this tile,
    /// and drawn one pixel wide as at any other zoom. Most of them miss
    /// this tile, which is a small part of the source tile.
    fn add_overzoomed(
        &mut self,
        overzoom: Overzoom,
        coords: impl IntoIterator<Item = Coord<u32>>,
        mask: &TileActivityMask,
    ) {
        let extent = i64::from(self.tile_extent);
        let width = i64::from(self.width);
        let last = width - 1;
        // The tile's pixels, out to their outer edges. Cut at the pixel
        // centers instead, the bit of a line between the last row of one
        // tile and the first of the next would be drawn by neither.
        let tile_bbox = crate::tile::BBox {
            left: -0.5,
            bot: -0.5,
            right: last as f64 + 0.5,
            top: last as f64 + 0.5,
        };

        // Stored units to this tile's pixels. The pixel is the one the
        // point is in, as `>>` picks when scaling down. Far outside the
        // tile is a large number, not a wrapped one.
        let to_pixel = |unit: u32, origin: i64| {
            (((i64::from(unit) << overzoom.steps) - origin) * width).div_euclid(extent)
        };
        let mut prev: Option<(i64, i64)> = None;
        for Coord { x, y } in coords {
            // As in `add_activity`.
            let Some(y) = self.tile_extent.checked_sub(y) else {
                prev = None;
                continue;
            };
            let x = to_pixel(x, overzoom.origin_x);
            let y = to_pixel(y, overzoom.origin_y);

            let Some((px, py)) = prev else {
                prev = Some((x, y));
                continue;
            };
            if (x, y) == (px, py) {
                continue;
            }
            prev = Some((x, y));

            // Most segments are nowhere near this tile.
            if px.max(x) < 0 || px.min(x) > last || py.max(y) < 0 || py.min(y) > last {
                continue;
            }

            // The rest are cut to the tile, so that a long one isn't walked
            // pixel by pixel across the source tile. One which only passes
            // by a corner is left out here.
            let Some((start, end)) = tile_bbox.clip_line(
                &geo::Point::new(px as f64, py as f64).into(),
                &geo::Point::new(x as f64, y as f64).into(),
            ) else {
                continue;
            };

            // Where a line is cut, the nearest pixel is the one the whole
            // line would have been drawn through. On the outer edge, that's
            // the edge pixel.
            let pixel = |v: f64| (v.round() as i64).clamp(0, last) as i32;
            self.draw_line(
                (pixel(start.0.x()), pixel(start.0.y())),
                (pixel(end.0.x()), pixel(end.0.y())),
                mask,
            );
        }
    }

    /// Count each pixel of a line which is within the tile, and outside
    /// every mask. A line which passes through a mask, or has an end in
    /// one, is drawn up to the mask's edge. Pixels are only tested if a mask
    /// is near the line, so the rest of the tile costs nothing.
    #[inline]
    fn draw_line(&mut self, start: (i32, i32), end: (i32, i32), mask: &TileActivityMask) {
        let line_iter = line_drawing::Bresenham::<i32>::new(start, end);
        let near_mask = !mask.is_empty()
            && mask.near(
                (f64::from(start.0), f64::from(start.1)),
                (f64::from(end.0), f64::from(end.1)),
            );

        for (ix, iy) in line_iter {
            if near_mask && mask.is_hidden(ix, iy) {
                continue;
            }
            let idx = (iy as u32 * self.width + ix as u32) as usize;
            self.pixels[idx] = self.pixels[idx].saturating_add(1);
        }
    }

    /// Widen every line to `line` pixels: each pixel takes the highest count
    /// among those the wider line would cover, so a place two lines cross
    /// still counts two. A pixel under a mask stays empty, as the rule for
    /// masks is about what is drawn, and not only where a line runs.
    ///
    /// Only this tile's pixels are known here. A line which ends its run at
    /// the tile's edge is not widened into the next tile, so at a width of 2
    /// it is one pixel wide for the pixel on the far side of the seam.
    fn thicken(&mut self, line: u8, mask: &TileActivityMask) {
        if line < 2 {
            return;
        }
        let width = self.width as i32;
        // The pixels a line's pixel spreads to: itself, and those after it
        // for an even width, or to both sides for an odd one.
        let before = (i32::from(line) - 1) / 2;
        let after = i32::from(line) / 2;
        let thin = std::mem::take(&mut self.pixels);
        let mut wide = thin.clone();
        for y in 0..width {
            for x in 0..width {
                let count = thin[(y * width + x) as usize];
                if count == 0 {
                    continue;
                }
                for to_y in (y - before).max(0)..=(y + after).min(width - 1) {
                    for to_x in (x - before).max(0)..=(x + after).min(width - 1) {
                        let to = &mut wide[(to_y * width + to_x) as usize];
                        if *to < count {
                            *to = count;
                        }
                    }
                }
            }
        }
        if !mask.is_empty() {
            for y in 0..width {
                for x in 0..width {
                    let at = (y * width + x) as usize;
                    // Only what the widening added: the lines themselves
                    // were cut at the masks as they were drawn.
                    if thin[at] == 0 && wide[at] > 0 && mask.is_hidden(x, y) {
                        wide[at] = 0;
                    }
                }
            }
        }
        self.pixels = wide;
    }

    pub fn encode_png(&self, gradient: &LinearGradient) -> Vec<u8> {
        encode_indexed_png(&self.pixels, self.width, self.width, gradient)
    }

    /// True if no pixel was drawn, eg: when a mask hides every point.
    pub fn is_empty(&self) -> bool {
        self.pixels.iter().all(|&px| px == 0)
    }
}

fn encode_indexed_png(
    pixels: &[u8],
    width: u32,
    height: u32,
    gradient: &LinearGradient,
) -> Vec<u8> {
    debug_assert_eq!(pixels.len(), width as usize * height as usize);

    let (palette, trns) = gradient.as_png_palette();

    let mut bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut bytes, width, height);
        encoder.set_color(png::ColorType::Indexed);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_palette(palette.as_slice());
        encoder.set_trns(trns.as_slice());
        encoder.set_compression(png::Compression::Fast);
        encoder.set_filter(png::Filter::NoFilter);

        let mut writer = encoder.write_header().expect("write png header");
        writer.write_image_data(pixels).expect("write png data");
    }

    bytes
}

/// Encode an image of the given size with no activity data, i.e. every pixel at
/// palette index 0.
pub fn encode_empty_png(width: u32, height: u32, gradient: &LinearGradient) -> Vec<u8> {
    let pixels = vec![0; width as usize * height as usize];
    encode_indexed_png(&pixels, width, height, gradient)
}

// Colors between two stops are blended in Oklab, a color space in which a
// straight line between two colors looks like an even blend: the hue turns
// steadily and the lightness changes evenly. Blending the sRGB bytes instead
// takes blue to yellow, or red to green, through grey and brown.
//
// The conversions are Erik Price's, from his hotpot pull request "Use oklab
// for gradient color interpolation" (erik/hotpot#19), which takes the
// matrices from Björn Ottosson's definition of Oklab
// (https://bottosson.github.io/posts/oklab/). They're done in f64 here, so
// that every 8-bit color converts there and back to itself.

/// An sRGB color as Oklab L, a, b. Alpha is left out: see [`blend`].
fn srgb_to_oklab([r, g, b]: [u8; 3]) -> [f64; 3] {
    let linear = |c: u8| {
        let c = c as f64 / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    let (r, g, b) = (linear(r), linear(g), linear(b));

    let l = (0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b).cbrt();
    let m = (0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b).cbrt();
    let s = (0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b).cbrt();

    [
        0.2104542553 * l + 0.7936177850 * m - 0.0040720468 * s,
        1.9779984951 * l - 2.4285922050 * m + 0.4505937099 * s,
        0.0259040371 * l + 0.7827717662 * m - 0.8086757660 * s,
    ]
}

/// Oklab L, a, b as the nearest sRGB color. A color outside what sRGB can
/// show is clipped to it, channel by channel.
fn oklab_to_srgb([l, a, b]: [f64; 3]) -> [u8; 3] {
    let m = (l - 0.1055613458 * a - 0.0638541728 * b).powi(3);
    let s = (l - 0.0894841775 * a - 1.2914855480 * b).powi(3);
    let l = (l + 0.3963377774 * a + 0.2158037573 * b).powi(3);

    let r = 4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s;
    let g = -1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s;
    let b = -0.0041960863 * l - 0.7034186147 * m + 1.7076147010 * s;

    let encode = |c: f64| {
        let c = c.clamp(0.0, 1.0);
        let c = if c <= 0.0031308 {
            12.92 * c
        } else {
            1.055 * c.powf(1.0 / 2.4) - 0.055
        };
        (c * 255.0).round() as u8
    };
    [encode(r), encode(g), encode(b)]
}

/// The color a fraction `t` of the way from `from` to `to`, both RGBA.
///
/// Alpha is blended linearly. The colors are blended premultiplied: each
/// one's L, a, and b are weighted by its alpha, and the result divided by
/// the blended alpha. A color which is barely there then barely counts, so
/// a ramp from a fully transparent stop to an opaque one keeps the opaque
/// one's color the whole way, and only fades in. Without that, the
/// transparent stop's RGB (which nobody sees) would tint the ramp. CSS
/// gradients blend the same way.
fn blend(from: [u8; 4], to: [u8; 4], t: f64) -> [u8; 4] {
    let alpha_from = from[3] as f64 / 255.0;
    let alpha_to = to[3] as f64 / 255.0;
    let alpha = alpha_from + (alpha_to - alpha_from) * t;
    let alpha_byte = (alpha * 255.0).round() as u8;

    // The same color at both ends stays exactly that color.
    if from[..3] == to[..3] {
        return [from[0], from[1], from[2], alpha_byte];
    }

    let lab_from = srgb_to_oklab([from[0], from[1], from[2]]);
    let lab_to = srgb_to_oklab([to[0], to[1], to[2]]);
    let lab: [f64; 3] = if alpha > 0.0 {
        std::array::from_fn(|i| {
            let from = lab_from[i] * alpha_from;
            let to = lab_to[i] * alpha_to;
            (from + (to - from) * t) / alpha
        })
    } else {
        // Both ends are fully transparent, so the color can't be seen.
        // Blend it plainly, so it's still well defined.
        std::array::from_fn(|i| lab_from[i] + (lab_to[i] - lab_from[i]) * t)
    };

    let [r, g, b] = oklab_to_srgb(lab);
    [r, g, b, alpha_byte]
}

#[derive(Clone, Debug)]
pub struct LinearGradient {
    rgb: [u8; 768],
    alpha: [u8; 256],
}

impl LinearGradient {
    /// The palette for these stops, each a visit count and the RGBA color for
    /// it. Each pair of stops in turn is blended (see [`blend`]) over the
    /// entries from the first's count to the second's, unless the second's is
    /// lower. A later pair overwrites an earlier one's entries. The entries
    /// below the first stop are transparent black, and those from the last
    /// stop on are its color. Each stop's own entry is exactly its color.
    pub fn from_stops(stops: &[(u8, [u8; 4])]) -> Self {
        let mut gradient = LinearGradient {
            rgb: [0; 768],
            alpha: [0; 256],
        };

        for pair in stops.windows(2) {
            let [(start_idx, start_color), (end_idx, end_color)] = [pair[0], pair[1]];
            if start_idx > end_idx {
                continue;
            }
            let span = (end_idx - start_idx) as f64;
            for i in start_idx..=end_idx {
                let color = if i == start_idx {
                    start_color
                } else if i == end_idx {
                    end_color
                } else {
                    blend(start_color, end_color, (i - start_idx) as f64 / span)
                };
                gradient.set(i, color);
            }
        }

        // Copy the last color to the end of the palette
        if let Some(&(last_idx, color)) = stops.last() {
            for i in last_idx..=u8::MAX {
                gradient.set(i, color);
            }
        }

        gradient
    }

    #[inline]
    fn set(&mut self, idx: u8, color: [u8; 4]) {
        let i = idx as usize;
        self.rgb[i * 3] = color[0];
        self.rgb[i * 3 + 1] = color[1];
        self.rgb[i * 3 + 2] = color[2];
        self.alpha[i] = color[3];
    }

    pub fn as_png_palette(&self) -> (&[u8; 768], &[u8; 256]) {
        (&self.rgb, &self.alpha)
    }
}

#[derive(Debug, Eq, PartialEq)]
pub struct LinearGradientParseError;
impl Display for LinearGradientParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_fmt(format_args!("invalid linear gradient"))
    }
}
impl Error for LinearGradientParseError {}

impl FromStr for LinearGradient {
    type Err = LinearGradientParseError;

    /// Parse a string containing a list of stop points and colors, separated by
    /// a `;`.
    ///
    /// Colors may be written as `RGB`, `RRGGBB`, or `RRGGBBAA`
    ///
    /// For example: `0:001122;25:789;50:334455;75:ffffff33`
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let stops: Vec<(u8, [u8; 4])> = s
            .split(';')
            .map(|part| {
                let (threshold, color) = part.split_once(':').ok_or(LinearGradientParseError)?;
                let threshold = threshold
                    .parse::<u8>()
                    .map_err(|_| LinearGradientParseError)?;
                let color = {
                    let rgba = match color.len() {
                        3 => {
                            let rgb: String = color.chars().flat_map(|ch| [ch, ch]).collect();
                            format!("{}FF", rgb)
                        }
                        6 => format!("{color}FF"),
                        8 => color.to_string(),
                        _ => return Err(LinearGradientParseError),
                    };

                    u32::from_str_radix(&rgba, 16).map_err(|_| LinearGradientParseError)?
                };

                Ok((threshold, color.to_be_bytes()))
            })
            .collect::<Result<Vec<_>, _>>()?;

        Ok(LinearGradient::from_stops(&stops))
    }
}

impl<'de> Deserialize<'de> for LinearGradient {
    fn deserialize<D>(deserializer: D) -> Result<LinearGradient, D::Error>
    where
        D: Deserializer<'de>,
    {
        let s = String::deserialize(deserializer)?;
        LinearGradient::from_str(&s).map_err(|_| serde::de::Error::custom("invalid gradient"))
    }
}

/// Render an arbitrary viewport composed of many subtiles.
pub fn render_view(
    viewport: WebMercatorViewport,
    gradient: &LinearGradient,
    out_width: u32,
    out_height: u32,
    filter: &ActivityFilter,
    db: &Database,
    config: &Config,
) -> Result<Vec<u8>> {
    if out_width == 0 || out_height == 0 {
        anyhow::bail!("render width and height must be at least 1");
    }

    let tile_size = config.tile_extent;
    let max_zoom = *config
        .zoom_levels
        .last()
        .expect("empty list of stored zoom levels");

    // Viewport corners in z0 pixels.
    let sw = viewport.sw.to_mercator_pixel(0, tile_size);
    let ne = viewport.ne.to_mercator_pixel(0, tile_size);

    // How much the z0 viewport would need to be scaled to fit in the requested
    // output image.
    let target_scale = f64::min(
        out_width as f64 / (ne.x - sw.x),
        out_height as f64 / (sw.y - ne.y),
    );

    // Pick the lowest zoom level which contains the full stored tile data at
    // full resolution for this image.
    let source_zoom = target_scale.log2().ceil().clamp(0.0, max_zoom as f64) as u8;

    // Source pixels per output pixel. Since the source data is chosen to always
    // be at least full resolution, this only ever downsamples.
    let zoom_scale = (1 << source_zoom) as f64;
    let out_scale = (zoom_scale / target_scale).max(1.0);

    let margin_width = out_width as f64 * out_scale;
    let margin_height = out_height as f64 * out_scale;

    // Region of source-zoom pixels to render, centered on the viewport.
    let margin_left = (((sw.x + ne.x) * zoom_scale - margin_width) / 2.0).round() as i64;
    let margin_top = (((sw.y + ne.y) * zoom_scale - margin_height) / 2.0).round() as i64;

    let max_tile = (1 << source_zoom) - 1;
    let tile_at = |px: i64| (px / tile_size as i64).clamp(0, max_tile) as u32;

    let margin_width = margin_width.round() as i64;
    let margin_height = margin_height.round() as i64;
    let bounds = TileBounds {
        z: source_zoom,
        xmin: tile_at(margin_left),
        ymin: tile_at(margin_top),
        xmax: tile_at(margin_left + margin_width - 1),
        ymax: tile_at(margin_top + margin_height - 1),
    };

    tracing::trace!(
        num_tiles = (bounds.xmax - bounds.xmin + 1) * (bounds.ymax - bounds.ymin + 1),
        source_zoom,
        "rendering subtiles"
    );

    let mut out_pixels = vec![0u8; out_width as usize * out_height as usize];
    for (tile, raster) in rasterize_tiles(&bounds, tile_size, filter, db, config)? {
        let offset_x = (tile.x * tile_size) as i64 - margin_left;
        let offset_y = (tile.y * tile_size) as i64 - margin_top;

        draw_tile(
            &mut out_pixels,
            &raster,
            (out_width as i64, out_height as i64),
            (margin_width, margin_height),
            (offset_x, offset_y),
        );
    }

    Ok(encode_indexed_png(
        &out_pixels,
        out_width,
        out_height,
        gradient,
    ))
}

fn rasterize_tiles(
    tiles: &TileBounds,
    tile_size: u32,
    filter: &ActivityFilter,
    db: &Database,
    config: &Config,
) -> Result<Vec<(Tile, TileRaster)>> {
    let tiles: Vec<_> = (tiles.ymin..=tiles.ymax)
        .flat_map(|y| (tiles.xmin..=tiles.xmax).map(move |x| Tile::new(x, y, tiles.z)))
        .collect();

    tiles
        .par_iter()
        .filter_map(
            |&tile| match rasterize_tile(tile, tile_size, filter, db, config) {
                Ok(Some(raster)) => Some(Ok((tile, raster))),
                Ok(None) => None,
                Err(err) => Some(Err(err)),
            },
        )
        .collect()
}

/// Render `raster` into larger composite mosaic `dst_pixels`, scaling down the
/// output where necessary.
fn draw_tile(
    dst_pixels: &mut [u8],
    raster: &TileRaster,
    (dst_w, dst_h): (i64, i64),
    (src_w, src_h): (i64, i64),
    (offset_x, offset_y): (i64, i64),
) {
    let size = raster.width as i64;

    // Overlap of the tile with the source region, in source region pixels.
    let min_x = offset_x.max(0);
    let max_x = (offset_x + size).min(src_w);
    let min_y = offset_y.max(0);
    let max_y = (offset_y + size).min(src_h);

    if min_x >= max_x {
        return;
    }

    for y in min_y..max_y {
        let dst_start = (y * dst_h / src_h * dst_w) as usize;
        let src_start = ((y - offset_y) * size + (min_x - offset_x)) as usize;

        let dst_row = &mut dst_pixels[dst_start..dst_start + dst_w as usize];
        let src_row = &raster.pixels[src_start..src_start + (max_x - min_x) as usize];

        for (src_x, &px) in (min_x..max_x).zip(src_row) {
            let dst_x = (src_x * dst_w / src_w) as usize;
            dst_row[dst_x] = dst_row[dst_x].max(px);
        }
    }
}

/// The widest a line can be asked for, in pixels. See [`rasterize_tile_with`].
pub const MAX_LINE_WIDTH: u8 = 4;

pub fn rasterize_tile(
    tile: Tile,
    width: u32,
    filter: &ActivityFilter,
    db: &Database,
    config: &Config,
) -> Result<Option<TileRaster>> {
    rasterize_tile_with(tile, width, filter, db, config, 1)
}

/// As [`rasterize_tile`], with lines `line` pixels wide (1 to
/// [`MAX_LINE_WIDTH`]). Wider than 1 is for a program which doesn't show a
/// tile pixel for pixel (eg: JOSM, which scales tiles between zoom levels):
/// scaled down, a line one pixel wide fades or loses pixels.
pub fn rasterize_tile_with(
    tile: Tile,
    width: u32,
    filter: &ActivityFilter,
    db: &Database,
    config: &Config,
    line: u8,
) -> Result<Option<TileRaster>> {
    if !(1..=MAX_LINE_WIDTH).contains(&line) {
        anyhow::bail!("line width must be from 1 to {MAX_LINE_WIDTH}, got {line}");
    }

    // A tile is never drawn wider than it's stored (at the deepest stored
    // zoom, that is). Deeper tiles are drawn larger than that, as lines.
    if !width.is_power_of_two() || width > config.tile_extent {
        anyhow::bail!(
            "tile width must be a power of two no larger than {}, got {width}",
            config.tile_extent
        );
    }

    // A database whose `tile_extent` was set by hand can allow a width
    // whose square is past what a `u32` holds.
    if width.checked_mul(width).is_none() {
        anyhow::bail!("tile width {width} is too large");
    }

    // The 256 pixel grid's limit is the deepest of all. The tile endpoint
    // keeps other sizes to `max_tile_zoom`.
    if !tile.is_valid() || tile.z > config.max_tile_zoom_256() {
        anyhow::bail!("no source level for tile: {:?}", tile);
    }

    let masks = &config.activity_mask;
    let (bounds, mut raster, mask) = match config.source_level(tile.z) {
        Some(zoom_level) => {
            let bounds = TileBounds::from(zoom_level, &tile);
            let raster = TileRaster::new(tile, bounds, width, config.tile_extent);
            (bounds, raster, tile.build_mask(masks, width as i32))
        }
        // Deeper than the deepest stored zoom: drawn from the one stored
        // tile which holds this one.
        None => {
            let stored = config.max_stored_zoom();
            let steps = tile.z - stored;
            let source = Tile::new(tile.x >> steps, tile.y >> steps, stored);
            let raster = TileRaster::overzoomed(tile, source, width, config.tile_extent);
            // Only pixels in this tile are tested, so only masks which
            // touch it matter.
            let mask = tile.build_mask(masks, width as i32);
            (raster.bounds, raster, mask)
        }
    };

    let mut have_activity = false;

    let conn = db.connection()?;
    let (mut stmt, params) = prepare_activities_query(&conn, filter, &bounds)?;
    let mut rows = stmt.query(params.as_slice())?;
    while let Some(row) = rows.next()? {
        let source_tile = Tile::new(row.get(0)?, row.get(1)?, row.get(2)?);

        let bytes = row
            .get_ref(3)?
            .as_bytes()
            .map_err(|_| anyhow!("expected blob for tile coordinates"))?;
        let coords = decode_line(bytes);

        raster.add_activity(&source_tile, coords, &mask);

        have_activity = true;
    }

    if !have_activity {
        return Ok(None);
    }

    // Lines, but nothing drawn: masks hide all of it, or it's a deeper tile
    // which the lines of its source tile miss. Both have to look like a tile
    // with no lines at all. An answer of their own would say which tiles
    // under a mask have activities.
    if raster.is_empty() {
        return Ok(None);
    }

    raster.thicken(line, &mask);

    Ok(Some(raster))
}

/// Most columns of stored tiles which are named one by one in
/// [`prepare_activities_query`].
const MAX_LISTED_COLUMNS: u32 = 64;

fn prepare_activities_query<'a>(
    conn: &'a rusqlite::Connection,
    filter: &'a ActivityFilter,
    bounds: &'a TileBounds,
) -> Result<(rusqlite::Statement<'a>, Vec<&'a dyn ToSql>)> {
    let mut params = params![bounds.z, bounds.ymin, bounds.ymax].to_vec();

    // The primary key starts with z, x, y. With a range of x, SQLite reads
    // every y of those columns. With each x named, it reads only the rows in
    // the range of y. Stored zooms which are far apart can make for too many
    // to name.
    let columns = bounds.xmax - bounds.xmin;
    let x = if columns <= MAX_LISTED_COLUMNS {
        let columns: Vec<_> = (bounds.xmin..bounds.xmax).map(|x| x.to_string()).collect();
        format!("x IN ({})", columns.join(","))
    } else {
        format!("x >= {} AND x < {}", bounds.xmin, bounds.xmax)
    };

    let (expr, join) = if filter.is_empty() {
        (String::from("true"), "")
    } else {
        (
            filter.to_query(&mut params),
            "JOIN activities ON activities.id = activity_tiles.activity_id ",
        )
    };

    let stmt = conn.prepare(&format!(
        "\
        SELECT x, y, z, coords \
        FROM activity_tiles \
        {join}\
        WHERE z = ? \
            AND (y >= ? AND y < ?) \
            AND {x} \
            AND {expr};",
    ))?;

    Ok((stmt, params))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tile::LonLat;

    fn palette_color(gradient: &LinearGradient, idx: u8) -> [u8; 4] {
        let (palette, trns) = gradient.as_png_palette();
        let i = idx as usize;
        [
            palette[i * 3],
            palette[i * 3 + 1],
            palette[i * 3 + 2],
            trns[i],
        ]
    }

    #[test]
    fn test_linear_gradient_parse() {
        let gradient = "1:001122;10:789;100:334455;200:ffffff33"
            .parse::<LinearGradient>()
            .unwrap();
        assert_eq!(palette_color(&gradient, 0), [0x00, 0x00, 0x00, 0x00]);
        assert_eq!(palette_color(&gradient, 1), [0x00, 0x11, 0x22, 0xff]);
        assert_eq!(palette_color(&gradient, 10), [0x77, 0x88, 0x99, 0xff]);
        assert_eq!(palette_color(&gradient, 100), [0x33, 0x44, 0x55, 0xff]);
        // Last value should be copied to end
        assert_eq!(palette_color(&gradient, 255), [0xff, 0xff, 0xff, 0x33]);
    }

    #[test]
    fn test_linear_gradient_parse_out_of_order_stops() {
        let gradient = "50:ff0000;10:00ff00".parse::<LinearGradient>().unwrap();
        assert_eq!(palette_color(&gradient, 0), [0x00, 0x00, 0x00, 0x00]);
        assert_eq!(palette_color(&gradient, 9), [0x00, 0x00, 0x00, 0x00]);
        assert_eq!(palette_color(&gradient, 10), [0x00, 0xff, 0x00, 0xff]);
        assert_eq!(palette_color(&gradient, 50), [0x00, 0xff, 0x00, 0xff]);
        assert_eq!(palette_color(&gradient, 255), [0x00, 0xff, 0x00, 0xff]);
    }

    #[test]
    fn test_oklab_conversion_matches_reference() {
        // Reference values from colorjs.io, as in erik/hotpot#19.
        let cases: [([u8; 3], [f64; 3]); 8] = [
            ([0, 0, 0], [0.0, 0.0, 0.0]),
            ([255, 255, 255], [1.0, 0.0, 0.0]),
            ([255, 0, 0], [0.627955, 0.224863, 0.125846]),
            ([0, 255, 0], [0.86644, -0.233888, 0.179498]),
            ([0, 0, 255], [0.452014, -0.032457, -0.311528]),
            ([0, 255, 255], [0.905399, -0.149444, -0.039398]),
            ([255, 0, 255], [0.701674, 0.274566, -0.169156]),
            ([255, 255, 0], [0.967983, -0.071369, 0.198570]),
        ];
        for (rgb, expected) in cases {
            let lab = srgb_to_oklab(rgb);
            for (got, want) in lab.iter().zip(expected) {
                assert!((got - want).abs() < 1e-4, "{rgb:?}: {lab:?}");
            }
            assert_eq!(oklab_to_srgb(lab), rgb);
        }
    }

    #[test]
    fn test_oklab_round_trip_is_exact() {
        let levels: Vec<u8> = (0..=255u8)
            .step_by(5)
            .chain([1, 2, 3, 4, 127, 128, 253, 254])
            .collect();
        for &r in &levels {
            for &g in &levels {
                for &b in &levels {
                    assert_eq!(oklab_to_srgb(srgb_to_oklab([r, g, b])), [r, g, b]);
                }
            }
        }
    }

    /// Every 8-bit color, which takes a while. Run with `--ignored`.
    #[test]
    #[ignore]
    fn test_oklab_round_trip_is_exact_for_every_color() {
        (0..=255u8).into_par_iter().for_each(|r| {
            for g in 0..=255u8 {
                for b in 0..=255u8 {
                    assert_eq!(oklab_to_srgb(srgb_to_oklab([r, g, b])), [r, g, b]);
                }
            }
        });
    }

    #[test]
    fn test_gradient_stops_keep_their_exact_colors() {
        let mut seed = 0x2545_f491_u32;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        for _ in 0..500 {
            let mut idx = 0u8;
            let mut stops = vec![];
            for _ in 0..4 {
                idx = idx.saturating_add(1 + (next() % 60) as u8);
                stops.push((idx, next().to_be_bytes()));
            }
            let gradient = LinearGradient::from_stops(&stops);
            for (idx, color) in &stops {
                assert_eq!(palette_color(&gradient, *idx), *color, "{stops:?}");
            }
            assert_eq!(palette_color(&gradient, 0), [0, 0, 0, 0]);
            assert_eq!(palette_color(&gradient, 255), stops[3].1);
        }

        // Stops next to each other, and two at the same count.
        let gradient = "1:0000ff;2:ffff00;2:00ff00;3:ff0000"
            .parse::<LinearGradient>()
            .unwrap();
        assert_eq!(palette_color(&gradient, 1), [0, 0, 0xff, 0xff]);
        assert_eq!(palette_color(&gradient, 2), [0, 0xff, 0, 0xff]);
        assert_eq!(palette_color(&gradient, 3), [0xff, 0, 0, 0xff]);
    }

    fn oklab_of(color: [u8; 4]) -> [f64; 3] {
        srgb_to_oklab([color[0], color[1], color[2]])
    }

    #[test]
    fn test_blue_to_yellow_does_not_go_grey() {
        let gradient = "1:0000ff;101:ffff00".parse::<LinearGradient>().unwrap();
        let middle = palette_color(&gradient, 51);
        let [_, a, b] = oklab_of(middle);
        let chroma = a.hypot(b);
        // Blending the sRGB bytes gives 7f7f7f here: chroma 0.
        assert!(chroma > 0.05, "{middle:?} has chroma {chroma}");
        assert_eq!(middle, [0x6c, 0xab, 0xc7, 0xff]);
    }

    #[test]
    fn test_dark_to_light_gets_steadily_lighter() {
        for stops in [
            "1:000000;255:ffffff",
            "1:1e1b4b;60:38bdf8;120:f0fdff",
            "1:0000ff;50:ffff00",
        ] {
            let gradient = stops.parse::<LinearGradient>().unwrap();
            let lightness: Vec<f64> = (1..=255u8)
                .map(|i| oklab_of(palette_color(&gradient, i))[0])
                .collect();
            for pair in lightness.windows(2) {
                assert!(pair[1] >= pair[0] - 1e-3, "{stops}: {lightness:?}");
            }
        }
    }

    #[test]
    fn test_transparent_stop_does_not_tint_the_ramp() {
        // Fully transparent red, to opaque blue: the red is never seen.
        let gradient = "1:ff000000;11:0000ff".parse::<LinearGradient>().unwrap();
        let mut last_alpha = 0;
        for i in 2..=11 {
            let [r, g, b, a] = palette_color(&gradient, i);
            assert_eq!([r, g, b], [0, 0, 0xff], "entry {i}");
            assert!(a > last_alpha, "entry {i}");
            last_alpha = a;
        }
        assert_eq!(palette_color(&gradient, 6)[3], 0x80);

        // Half transparent and opaque in the same color, as `pinkish`
        // starts: only the alpha changes.
        let pinkish = &*PINKISH.gradient;
        for i in 1..=10 {
            let [r, g, b, a] = palette_color(pinkish, i);
            assert_eq!([r, g, b], [0xff, 0xb1, 0xff], "entry {i}");
            let expected = (127.0 + 128.0 * (i - 1) as f64 / 9.0).round() as u8;
            assert_eq!(a, expected, "entry {i}");
        }
    }

    #[test]
    fn test_one_color_gradient_tiles_are_unchanged() {
        // The palette these always had: transparent black, then the color.
        let mut rgb = [0; 768];
        let mut alpha = [0; 256];
        for i in 1..256 {
            rgb[i * 3..i * 3 + 3].copy_from_slice(&[0x12, 0x9a, 0xfe]);
            alpha[i] = 0xc0;
        }
        let expected = LinearGradient { rgb, alpha };

        let pixels: Vec<u8> = (0..64 * 64).map(|i| (i % 7 * 40) as u8).collect();
        let png = |gradient: &LinearGradient| encode_indexed_png(&pixels, 64, 64, gradient);
        for stops in ["1:129afec0", "1:129afec0;10:129afec0;200:129afec0"] {
            let gradient = stops.parse::<LinearGradient>().unwrap();
            assert_eq!(png(&gradient), png(&expected), "{stops}");
        }
    }

    #[test]
    fn test_presets_keep_their_stops() {
        for preset in PRESETS {
            for (idx, color) in preset.stops {
                assert_eq!(
                    palette_color(&preset.gradient, *idx),
                    *color,
                    "{}",
                    preset.name
                );
            }
            assert_eq!(palette_color(&preset.gradient, 0), [0, 0, 0, 0]);
        }
    }

    #[test]
    fn test_render_view_rejects_empty_image() {
        let db = Database::memory().unwrap();
        let config = db.load_config().unwrap();
        let filter = ActivityFilter::default();
        let render = |width, height| {
            let viewport: WebMercatorViewport = "-10,40,10,50".parse().unwrap();
            render_view(
                viewport,
                &ORANGE.gradient,
                width,
                height,
                &filter,
                &db,
                &config,
            )
        };

        assert!(render(16, 16).is_ok());
        assert!(render(1, 1).is_ok());
        assert!(render(0, 16).is_err());
        assert!(render(16, 0).is_err());
        assert!(render(0, 0).is_err());
    }

    #[test]
    fn test_indexed_png_palette_round_trips_indices_and_colors() {
        let gradient = "1:001122;10:789;100:334455;200:ffffff33"
            .parse::<LinearGradient>()
            .unwrap();

        let pixels: Vec<u8> = (0..=255u8).collect();
        let encoded = encode_indexed_png(&pixels, 256, 1, &gradient);

        assert_eq!(
            &encoded[..8],
            &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]
        );

        let decoder = png::Decoder::new(std::io::Cursor::new(&encoded));
        let mut reader = decoder.read_info().unwrap();
        let info = reader.info();
        assert_eq!(info.color_type, png::ColorType::Indexed);
        assert_eq!(info.bit_depth, png::BitDepth::Eight);

        let decoded_palette = info.palette.clone().unwrap().into_owned();
        let decoded_trns = info.trns.clone().unwrap().into_owned();

        let mut buf = vec![0; reader.output_buffer_size().unwrap()];
        let frame = reader.next_frame(&mut buf).unwrap();
        let indices = &buf[..frame.buffer_size()];

        assert_eq!(indices, pixels.as_slice());

        for (i, &idx) in indices.iter().enumerate() {
            let idx = idx as usize;
            assert_eq!(
                [
                    decoded_palette[idx * 3],
                    decoded_palette[idx * 3 + 1],
                    decoded_palette[idx * 3 + 2],
                    decoded_trns[idx]
                ],
                palette_color(&gradient, i as u8)
            );
        }
    }

    fn raster_4x4() -> TileRaster {
        let bounds = TileBounds {
            z: 0,
            xmin: 0,
            ymin: 0,
            xmax: 0,
            ymax: 0,
        };
        let mut raster = TileRaster::new(Tile::new(0, 0, 0), bounds, 4, 4);
        raster.pixels = (1..=16).collect();
        raster
    }

    #[test]
    fn test_point_past_the_edge_of_its_tile_is_left_out() {
        let tile = Tile::new(0, 0, 0);
        let bounds = TileBounds {
            z: 0,
            xmin: 0,
            ymin: 0,
            xmax: 0,
            ymax: 0,
        };
        let mask = tile.build_mask(&[], 256);
        let mut raster = TileRaster::new(tile, bounds, 256, 256);

        // 300 and 60,000 are past a tile which is 256 across.
        let coords = [(10, 10), (20, 300), (30, 30), (40, 40), (50, 60_000)];
        raster.add_activity(&tile, coords.map(|(x, y)| Coord { x, y }), &mask);

        let drawn = raster.pixels.iter().filter(|count| **count > 0).count();
        assert_eq!(drawn, 11, "only the line from (30, 30) to (40, 40)");
    }

    #[test]
    fn test_line_between_visible_points_is_not_drawn_through_a_mask() {
        let tile = Tile::new(0, 0, 0);
        let bounds = TileBounds {
            z: 0,
            xmin: 0,
            ymin: 0,
            xmax: 0,
            ymax: 0,
        };
        let mask = tile.build_mask(
            &[crate::db::ActivityMask::circle(
                "middle",
                0.0,
                0.0,
                1_000_000.0,
            )],
            256,
        );

        // Both ends are well outside the mask, which lies between them.
        for line in [[(10, 128), (246, 128)], [(20, 30), (236, 226)]] {
            let mut raster = TileRaster::new(tile, bounds, 256, 256);
            let coords = line.map(|(x, y)| Coord { x, y });
            assert!(
                coords
                    .iter()
                    .all(|c| !mask.is_hidden(c.x as i32, 256 - c.y as i32))
            );
            raster.add_activity(&tile, coords, &mask);

            let drawn: Vec<(i32, i32)> = (0..256 * 256)
                .filter(|i| raster.pixels[*i as usize] > 0)
                .map(|i| (i % 256, i / 256))
                .collect();
            assert!(drawn.len() > 100, "the parts outside are drawn");
            assert!(drawn.len() < 230, "the part inside is left out");
            for (x, y) in drawn {
                assert!(!mask.is_hidden(x, y), "({x}, {y}) is in the mask");
            }
        }
    }

    /// A position in `source`, as fractions of its width from its top left
    /// corner, as `[latitude, longitude]`.
    fn place_in(source: Tile, fx: f64, fy: f64) -> [f64; 2] {
        let ll = LonLat::from_mercator_pixel(
            Coord {
                x: source.x as f64 + fx,
                y: source.y as f64 + fy,
            },
            source.z,
            1,
        );
        [ll.0.y(), ll.0.x()]
    }

    /// `pixels` with every pixel `mask` hides cleared.
    fn without(mut pixels: Vec<u8>, width: u32, mask: &TileActivityMask) -> Vec<u8> {
        for (i, px) in pixels.iter_mut().enumerate() {
            let (x, y) = ((i as u32 % width) as i32, (i as u32 / width) as i32);
            if mask.is_hidden(x, y) {
                *px = 0;
            }
        }
        pixels
    }

    /// Mercator position of the middle of pixel `x`, `y` of `tile`.
    fn pixel_middle(tile: Tile, width: u32, x: u32, y: u32) -> (f64, f64) {
        let bbox = tile.xy_bounds();
        let size = bbox.right - bbox.left;
        (
            bbox.left + (f64::from(x) + 0.5) / f64::from(width) * size,
            bbox.top - (f64::from(y) + 0.5) / f64::from(width) * size,
        )
    }

    #[test]
    fn test_lines_are_cut_at_mask_edges_at_every_zoom() {
        use geo::Contains;

        let source = Tile::new(17_000, 23_000, 16);
        let [lat, lon] = place_in(source, 0.5, 0.5);
        // ~120 m across, at ~47 degrees north: a z16 tile is ~410 m.
        let circle = crate::db::ActivityMask::circle("circle", lat, lon, 60.0);
        let corners = [
            (0.42, 0.40),
            (0.60, 0.44),
            (0.57, 0.58),
            (0.50, 0.54),
            (0.41, 0.60),
        ];
        let polygon = crate::db::ActivityMask::polygon(
            "polygon",
            corners
                .iter()
                .map(|&(fx, fy)| place_in(source, fx, fy))
                .collect(),
        )
        .unwrap();

        // In stored units, 2048 across. Through the middle with both ends
        // outside either mask; through it with a stored point in the
        // middle; ending inside it; and missing it.
        let lines: [&[(u16, u16)]; 4] = [
            &[(200, 1024), (1800, 1030)],
            &[(300, 300), (1024, 1024), (1700, 1750)],
            &[(1900, 100), (1030, 1000)],
            &[(200, 300), (1800, 320), (1790, 1900)],
        ];
        let (db, mut config) = db_with_lines(source, &lines);

        // At the stored zoom, at full size and smaller; a tile which holds
        // the stored one; and deeper tiles, drawn from it.
        let views = [
            (source, 2048),
            (source, 512),
            (source, 256),
            (Tile::new(source.x / 2, source.y / 2, 15), 512),
            (Tile::new(source.x * 2 + 1, source.y * 2 + 1, 17), 512),
            (Tile::new(source.x * 4 + 1, source.y * 4 + 2, 18), 1024),
        ];

        for mask in [circle, polygon] {
            for (tile, width) in views {
                let what = format!("{} at {tile:?} {width}", mask.name);
                config.activity_mask = vec![];
                let plain = draw(tile, width, &db, &config).unwrap().pixels;
                config.activity_mask = vec![mask.clone()];
                let masked = draw(tile, width, &db, &config).unwrap().pixels;

                // Exactly the pixels in the mask are gone, and some were.
                let own = tile.build_mask(std::slice::from_ref(&mask), width as i32);
                assert_eq!(masked, without(plain.clone(), width, &own), "{what}");
                assert_ne!(masked, plain, "{what}");

                // Checked another way: the middle of every lit pixel is
                // outside the mask.
                let merc = |[lat, lon]: [f64; 2]| LonLat::new(lon, lat).xy().unwrap().0;
                let outline = geo::Polygon::new(
                    geo::LineString::from(
                        corners
                            .iter()
                            .map(|&(fx, fy)| merc(place_in(source, fx, fy)))
                            .collect::<Vec<_>>(),
                    ),
                    vec![],
                );
                let center = LonLat::new(lon, lat).xy().unwrap();
                let radius = 60.0 * center.meter_scale();
                for (x, y) in lit(&TileRaster {
                    pixels: masked.clone(),
                    ..TileRaster::new(tile, TileBounds::from(tile.z, &tile), width, 2048)
                }) {
                    let (mx, my) = pixel_middle(tile, width, x, y);
                    let inside = if mask.name == "circle" {
                        (mx - center.0.x()).hypot(my - center.0.y()) <= radius
                    } else {
                        outline.contains(&geo::Point::new(mx, my))
                    };
                    assert!(!inside, "{what}: ({x}, {y})");
                }
            }
        }

        // A stored point inside a mask doesn't take the outside parts of
        // the lines on either side of it with it.
        let (db, mut config) = db_with_lines(source, &[lines[1]]);
        let plain = lit(&draw(source, 512, &db, &config).unwrap()).len();
        config.activity_mask = vec![circle_at(source)];
        let masked = lit(&draw(source, 512, &db, &config).unwrap()).len();
        assert!(
            masked > plain * 6 / 10 && masked < plain,
            "{masked} of {plain}"
        );
    }

    fn circle_at(source: Tile) -> crate::db::ActivityMask {
        let [lat, lon] = place_in(source, 0.5, 0.5);
        crate::db::ActivityMask::circle("circle", lat, lon, 60.0)
    }

    #[test]
    fn test_a_tiny_mask_at_a_low_zoom_hides_only_its_pixels() {
        // A z2 tile is ~10,000 km across, so at 512 a pixel is ~20 km. A
        // 1 km mask on a line hides the pixel or two it's in, no more.
        let source = Tile::new(1, 1, 2);
        let line: &[(u16, u16)] = &[(100, 1000), (1900, 1100)];
        let (db, mut config) = db_with_lines(source, &[line]);
        let plain = draw(source, 512, &db, &config).unwrap().pixels;

        // On the line, at stored (1000, 1050).
        let [lat, lon] = place_in(source, 1000.0 / 2048.0, 1050.0 / 2048.0);
        let mask = crate::db::ActivityMask::circle("tiny", lat, lon, 1000.0);
        config.activity_mask = vec![mask.clone()];
        let masked = draw(source, 512, &db, &config).unwrap().pixels;

        let own = source.build_mask(&[mask], 512);
        assert_eq!(masked, without(plain.clone(), 512, &own));
        let gone = plain.iter().zip(&masked).filter(|(a, b)| a != b).count();
        assert!((1..=2).contains(&gone), "{gone}");
    }

    fn draw_wide(tile: Tile, db: &Database, config: &Config, line: u8) -> Vec<u8> {
        rasterize_tile_with(tile, 512, &ActivityFilter::default(), db, config, line)
            .unwrap()
            .unwrap()
            .pixels
    }

    #[test]
    fn test_wider_lines() {
        // Two lines which cross, well inside the tile.
        let source = Tile::new(1, 1, 2);
        let across: &[(u16, u16)] = &[(400, 1000), (1600, 1000)];
        let down: &[(u16, u16)] = &[(1000, 400), (1000, 1600)];
        let (db, config) = db_with_lines(source, &[across, down]);
        let at = |pixels: &[u8], x: usize, y: usize| pixels[y * 512 + x];

        let thin = draw_wide(source, &db, &config, 1);
        assert_eq!(thin, draw(source, 512, &db, &config).unwrap().pixels);
        // Stored 1000 is pixel 250 of 512.
        assert_eq!(
            [
                at(&thin, 200, 249),
                at(&thin, 200, 250),
                at(&thin, 200, 251)
            ],
            [0, 1, 0]
        );
        assert_eq!(at(&thin, 250, 250), 2);

        // Two wide: the pixel after it, across and down. Three wide: one to
        // each side. The count is the line's, not a sum.
        let two = draw_wide(source, &db, &config, 2);
        assert_eq!([249, 250, 251, 252].map(|y| at(&two, 200, y)), [0, 1, 1, 0]);
        let three = draw_wide(source, &db, &config, 3);
        assert_eq!(
            [248, 249, 250, 251, 252].map(|y| at(&three, 200, y)),
            [0, 1, 1, 1, 0]
        );
        let four = draw_wide(source, &db, &config, 4);
        assert_eq!(
            [248, 249, 250, 251, 252, 253].map(|y| at(&four, 200, y)),
            [0, 1, 1, 1, 1, 0]
        );
        // Where the lines cross, the count of both spreads as far.
        assert_eq!(
            [at(&two, 250, 250), at(&two, 251, 251), at(&two, 252, 252)],
            [2, 2, 0]
        );
        // Beside the crossing, each line has its own count again.
        assert_eq!([at(&two, 252, 251), at(&two, 251, 252)], [1, 1]);
        // Nothing is lost by widening.
        for wide in [&two, &three, &four] {
            assert!(thin.iter().zip(wide.iter()).all(|(a, b)| b >= a));
        }

        for line in [0, MAX_LINE_WIDTH + 1] {
            let filter = ActivityFilter::default();
            assert!(rasterize_tile_with(source, 512, &filter, &db, &config, line).is_err());
        }
    }

    #[test]
    fn test_wider_lines_stay_out_of_masks_and_in_the_tile() {
        let source = Tile::new(1, 1, 2);
        // One along the bottom and right edges, one through the middle.
        let edge: &[(u16, u16)] = &[(100, 2047), (2047, 2047), (2047, 100)];
        let line: &[(u16, u16)] = &[(100, 1000), (1900, 1100)];
        let (db, mut config) = db_with_lines(source, &[edge, line]);
        // At the edge there is nowhere to widen to, and nothing wraps round.
        let wide = draw_wide(source, &db, &config, MAX_LINE_WIDTH);
        assert_eq!(wide.len(), 512 * 512);
        assert!(wide[..512 * 20].iter().all(|&px| px == 0));
        assert!((0..512).all(|y| wide[y * 512] == 0));

        // A mask a long way across, over the middle of the line: no pixel
        // under it is drawn, at any width.
        let [lat, lon] = place_in(source, 1000.0 / 2048.0, 1050.0 / 2048.0);
        let mask = crate::db::ActivityMask::circle("wide", lat, lon, 300_000.0);
        config.activity_mask = vec![mask.clone()];
        let own = source.build_mask(&[mask], 512);
        for width in 1..=MAX_LINE_WIDTH {
            let masked = draw_wide(source, &db, &config, width);
            let hidden = (0..512 * 512)
                .filter(|i| own.is_hidden((i % 512) as i32, (i / 512) as i32))
                .collect::<Vec<_>>();
            assert!(hidden.len() > 100, "{}", hidden.len());
            assert!(hidden.iter().all(|&i| masked[i] == 0), "width {width}");
            // Outside it the line is as wide as without the mask.
            config.activity_mask = vec![];
            let plain = draw_wide(source, &db, &config, width);
            config.activity_mask =
                vec![crate::db::ActivityMask::circle("wide", lat, lon, 300_000.0)];
            // Never more than that, and less only right at the mask's
            // edge: a pixel there which the widening would have filled from
            // a pixel under the mask stays empty.
            let open = without(plain, 512, &own);
            assert!(masked.iter().zip(&open).all(|(a, b)| a <= b));
            let fewer = masked.iter().zip(&open).filter(|(a, b)| a != b).count();
            assert!(fewer <= 4 * usize::from(width), "width {width}: {fewer}");
            if width == 1 {
                assert_eq!(fewer, 0);
            }
        }
    }

    #[test]
    fn test_draw_tile_full_resolution() {
        let raster = raster_4x4();
        let mut out = vec![0; 16];
        draw_tile(&mut out, &raster, (4, 4), (4, 4), (0, 0));
        // No dimension change => pixels copied directly
        assert_eq!(out, raster.pixels);
    }

    #[test]
    fn test_draw_tile_clips_to_region() {
        // 1   2   3   4
        // 5   6 [ 7   8 x ]
        // 9  10 [ 11 12 x ]
        // 13 14 [ 15 16 x ]
        let raster = raster_4x4();
        let mut out = vec![0; 9];
        draw_tile(&mut out, &raster, (3, 3), (3, 3), (-2, -1));
        #[rustfmt::skip]
        assert_eq!(out, [
            7, 8, 0,
            11, 12, 0,
            15, 16, 0,
        ]);
    }

    #[test]
    fn test_draw_tile_downsample_keeps_max() {
        let raster = raster_4x4();
        let mut out = vec![10, 0, 0, 20];
        draw_tile(&mut out, &raster, (2, 2), (4, 4), (0, 0));
        assert_eq!(out, [10, 8, 14, 20]);
    }

    #[test]
    fn test_rasterize_tile_rejects_unsupported_widths() {
        let db = Database::memory().unwrap();
        let config = db.load_config().unwrap();
        let filter = ActivityFilter::default();
        let tile = Tile::new(0, 0, 0);

        for width in [256, 1024, config.tile_extent] {
            assert!(rasterize_tile(tile, width, &filter, &db, &config).is_ok());
        }

        for width in [0, 3, 1000, config.tile_extent * 2] {
            assert!(
                rasterize_tile(tile, width, &filter, &db, &config).is_err(),
                "width {width}"
            );
        }
    }

    /// A database with each of `lines` stored as an activity of its own, in
    /// `tile`. Points are `(x, y)` with `y` down, as a tile's pixels are;
    /// they're stored flipped, as import stores them.
    fn db_with_lines(tile: Tile, lines: &[&[(u16, u16)]]) -> (Database, Config) {
        let db = Database::memory().unwrap();
        let config = db.load_config().unwrap();
        let conn = db.connection().unwrap();
        for (id, line) in lines.iter().enumerate() {
            let mut coords = vec![];
            for &(x, y) in line.iter() {
                coords.extend_from_slice(&x.to_le_bytes());
                coords.extend_from_slice(&(config.tile_extent as u16 - y).to_le_bytes());
            }
            conn.execute(
                "INSERT INTO activities (id, file, title, start_time, properties) \
                 VALUES (?, ?, 'test', '2020-06-01T12:00:00Z', jsonb('{}'))",
                params![id, format!("{id}.gpx")],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO activity_tiles (activity_id, part, z, x, y, coords) VALUES (?, 0, ?, ?, ?, ?)",
                params![id, tile.z, tile.x, tile.y, &coords],
            )
            .unwrap();
        }
        drop(conn);
        (db, config)
    }

    fn lit(raster: &TileRaster) -> Vec<(u32, u32)> {
        (0..raster.width * raster.width)
            .filter(|i| raster.pixels[*i as usize] > 0)
            .map(|i| (i % raster.width, i / raster.width))
            .collect()
    }

    fn draw(tile: Tile, width: u32, db: &Database, config: &Config) -> Option<TileRaster> {
        rasterize_tile(tile, width, &ActivityFilter::default(), db, config).unwrap()
    }

    /// A stored tile at the default deepest zoom, 16, and the tile at `z`
    /// whose origin is `(sub_x, sub_y)` tiles in from its corner.
    fn source_and_sub(z: u8, sub_x: u32, sub_y: u32) -> (Tile, Tile) {
        let source = Tile::new(17_000, 23_000, 16);
        let steps = z - 16;
        let tile = Tile::new((source.x << steps) + sub_x, (source.y << steps) + sub_y, z);
        (source, tile)
    }

    #[test]
    fn test_overzoom_zoom_limits() {
        let config = Config::default();
        assert_eq!(config.max_stored_zoom(), 16);
        assert_eq!(config.max_tile_zoom(), 16 + crate::db::OVERZOOM_LEVELS);

        let (source, _) = source_and_sub(17, 0, 0);
        let (db, config) = db_with_lines(source, &[&[(0, 0), (2047, 2047)]]);
        assert_eq!(config.max_tile_zoom_256(), 21);
        // 21 is for the 256 pixel grid. The tile endpoint keeps other sizes
        // to 20.
        for z in 17..=21 {
            let (_, tile) = source_and_sub(z, 0, 0);
            for width in [256, 512, 1024] {
                assert!(draw(tile, width, &db, &config).is_some(), "z{z} {width}");
            }
        }
        let (_, too_deep) = source_and_sub(22, 0, 0);
        assert!(rasterize_tile(too_deep, 256, &ActivityFilter::default(), &db, &config).is_err());
    }

    /// A 256 pixel tile at zoom 21 is drawn at the same scale as a 512 pixel
    /// tile at zoom 20 (4 pixels per stored unit), and a 512 pixel one as a
    /// 1024 pixel one (8). So the four children are their parent, cut in
    /// four, but for where a line is cut at a child's edge.
    #[test]
    fn test_256_grid_zoom_21_matches_its_parent() {
        let source = Tile::new(17_000, 23_000, 16);
        let lines = scribble(40, 6);
        let lines: Vec<&[(u16, u16)]> = lines.iter().map(|l| l.as_slice()).collect();
        let (db, mut config) = db_with_lines(source, &lines);

        // The z20 tile at the middle of the source tile, under a mask
        // around its middle.
        let parent = Tile::new((source.x << 4) + 8, (source.y << 4) + 8, 20);
        let middle = LonLat::from_mercator_pixel(
            Coord {
                x: parent.x as f64 + 0.5,
                y: parent.y as f64 + 0.5,
            },
            parent.z,
            1,
        );
        for masked in [false, true] {
            config.activity_mask = if masked {
                vec![crate::db::ActivityMask::circle(
                    "middle",
                    middle.0.y(),
                    middle.0.x(),
                    5.0,
                )]
            } else {
                vec![]
            };

            for child_width in [256, 512] {
                let width = child_width * 2;
                let parent_raster = draw(parent, width, &db, &config).unwrap();
                let mut children = vec![0u8; (width * width) as usize];
                for (cx, cy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                    let child = Tile::new(parent.x * 2 + cx, parent.y * 2 + cy, 21);
                    let Some(raster) = draw(child, child_width, &db, &config) else {
                        continue;
                    };
                    for (x, y) in lit(&raster) {
                        let at = (cy * child_width + y) * width + cx * child_width + x;
                        children[at as usize] = 1;
                    }
                }

                // Where a line is cut at an edge, `line_drawing`'s Bresenham
                // starts again from there, and can land a pixel to one side
                // of where the parent's went.
                let near = |pixels: &[u8], x: i64, y: i64| {
                    let size = i64::from(width);
                    (y - 1..=y + 1).any(|y| {
                        (x - 1..=x + 1).any(|x| {
                            (0..size).contains(&x)
                                && (0..size).contains(&y)
                                && pixels[(y * size + x) as usize] > 0
                        })
                    })
                };
                let at = |i: usize| ((i as u32 % width) as i64, (i as u32 / width) as i64);
                let parent_pixels = &parent_raster.pixels;
                let drawn = parent_pixels.iter().filter(|p| **p > 0).count();
                assert!(drawn > 500, "{drawn}");
                for (i, _) in parent_pixels.iter().enumerate().filter(|(_, p)| **p > 0) {
                    let (x, y) = at(i);
                    assert!(near(&children, x, y), "parent ({x}, {y}) {child_width}");
                }
                for (i, _) in children.iter().enumerate().filter(|(_, p)| **p > 0) {
                    let (x, y) = at(i);
                    assert!(near(parent_pixels, x, y), "child ({x}, {y}) {child_width}");
                }
                let lit_children: Vec<bool> = children.iter().map(|p| *p > 0).collect();
                if masked {
                    // Nothing is drawn in the mask, as the parent sees it.
                    let mask = parent.build_mask(&config.activity_mask, width as i32);
                    assert!(!mask.is_empty());
                    for (i, _) in lit_children.iter().enumerate().filter(|(_, p)| **p) {
                        let (x, y) = ((i as u32 % width) as i32, (i as u32 / width) as i32);
                        assert!(!mask.is_hidden(x, y), "({x}, {y}) {child_width}");
                    }
                }
            }
        }
    }

    #[test]
    fn test_overzoom_line_with_both_ends_outside_the_tile() {
        // z18 tile (1, 1) of the source covers stored units 512 to 1024 on
        // each axis, drawn at one pixel per unit at width 512.
        let (source, tile) = source_and_sub(18, 1, 1);
        let (db, config) = db_with_lines(source, &[&[(100, 700), (1900, 800)]]);

        let raster = draw(tile, 512, &db, &config).expect("line crosses the tile");
        let pixels = lit(&raster);
        for x in 0..512 {
            assert!(pixels.iter().any(|p| p.0 == x), "column {x}");
        }
        // Each pixel of a mostly flat line is in a column of its own.
        assert_eq!(pixels.len(), 512);
        // The line is at y = 700 + 100 * (x - 100) / 1800, less the 512 the
        // tile starts at. `line_drawing`'s Bresenham can be up to a pixel
        // off the true line, at any zoom.
        for &(x, y) in &pixels {
            let expected = 700.0 + 100.0 * (x as f64 + 512.0 - 100.0) / 1800.0 - 512.0;
            assert!((y as f64 - expected).abs() < 1.5, "({x}, {y})");
        }

        // A neighbor the line passes over, and one it misses, which is as
        // empty as a tile with nothing stored.
        let (_, below) = source_and_sub(18, 1, 2);
        assert!(draw(below, 512, &db, &config).is_none());
        let (_, beside) = source_and_sub(18, 3, 1);
        assert!(draw(beside, 512, &db, &config).is_some());
    }

    #[test]
    fn test_overzoom_point_on_the_tile_edge() {
        // z18 tile (1, 1) covers stored units 512 (in) to 1024 (out).
        let (source, tile) = source_and_sub(18, 1, 1);
        let (_, right) = source_and_sub(18, 2, 1);
        let (db, config) = db_with_lines(
            source,
            &[
                // Ends on the left edge.
                &[(600, 600), (512, 600)],
                // Ends on the right edge, which is the next tile's left.
                &[(1000, 700), (1024, 700)],
            ],
        );

        let pixels = lit(&draw(tile, 512, &db, &config).unwrap());
        assert!(pixels.contains(&(0, 88)));
        assert!(pixels.contains(&(88, 88)));
        assert_eq!(pixels.iter().filter(|p| p.1 == 88).count(), 89);
        assert!(pixels.contains(&(488, 188)));
        assert!(pixels.contains(&(511, 188)));
        assert_eq!(pixels.iter().filter(|p| p.1 == 188).count(), 24);

        let pixels = lit(&draw(right, 512, &db, &config).unwrap());
        assert_eq!(pixels, [(0, 188)]);
    }

    #[test]
    fn test_overzoom_widths() {
        // z17 tile (0, 0) covers stored units 0 to 1024, so a width of W
        // is W / 1024 pixels per unit.
        let (source, tile) = source_and_sub(17, 0, 0);
        let (db, config) = db_with_lines(source, &[&[(100, 300), (900, 300)]]);

        for (width, from, to, y) in [
            (256, 25, 225, 75),
            (512, 50, 450, 150),
            (1024, 100, 900, 300),
        ] {
            let raster = draw(tile, width, &db, &config).unwrap();
            assert_eq!(raster.width, width);
            assert_eq!(raster.pixels.len(), (width * width) as usize);
            let pixels = lit(&raster);
            assert_eq!(pixels.len(), to - from + 1, "width {width}");
            assert!(pixels.iter().all(|p| p.1 == y), "width {width}");
            assert_eq!(pixels.first(), Some(&(from as u32, y)), "width {width}");
            assert_eq!(pixels.last(), Some(&(to as u32, y)), "width {width}");
        }
    }

    #[test]
    fn test_overzoom_deepest_at_2x() {
        // z20 is 4 levels past z16: a tile covers 2048 >> 4 = 128 stored
        // units, so at 1024 pixels a unit is 8 pixels. Tile (3, 5) of the
        // source starts at unit (384, 640).
        let (source, tile) = source_and_sub(20, 3, 5);
        let (db, config) = db_with_lines(source, &[&[(400, 650), (410, 650), (410, 660)]]);

        let pixels = lit(&draw(tile, 1024, &db, &config).unwrap());
        let flat: Vec<_> = pixels.iter().filter(|p| p.1 == 80).collect();
        assert_eq!(flat.len(), 81);
        assert_eq!(flat.first(), Some(&&(128, 80)));
        assert_eq!(flat.last(), Some(&&(208, 80)));
        let down: Vec<_> = pixels.iter().filter(|p| p.0 == 208).collect();
        assert_eq!(down.len(), 81);
        assert_eq!(down.last(), Some(&&(208, 160)));
        // Still one pixel wide.
        assert_eq!(pixels.len(), 81 + 80);
    }

    /// Lines all over one stored tile, from a fixed seed.
    fn scribble(lines: usize, points: usize) -> Vec<Vec<(u16, u16)>> {
        let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % 2049) as u16
        };
        (0..lines)
            .map(|_| (0..points).map(|_| (next(), next())).collect())
            .collect()
    }

    /// Times a busy tile with and without masks. Run it with
    /// `cargo test --release --lib -- --ignored --nocapture time_masks`.
    #[test]
    #[ignore]
    fn time_masks() {
        let source = Tile::new(17_000, 23_000, 16);

        // 2,000 wandering tracks of 200 points, all in the one tile.
        let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
        let mut next = move |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        let lines: Vec<Vec<(u16, u16)>> = (0..2000)
            .map(|_| {
                let (mut x, mut y) = (next(2048) as i32, next(2048) as i32);
                (0..200)
                    .map(|_| {
                        x = (x + next(33) as i32 - 16).clamp(0, 2047);
                        y = (y + next(33) as i32 - 16).clamp(0, 2047);
                        (x as u16, y as u16)
                    })
                    .collect()
            })
            .collect();
        let lines: Vec<&[(u16, u16)]> = lines.iter().map(|l| l.as_slice()).collect();
        let (db, mut config) = db_with_lines(source, &lines);

        // Shapes about a tenth of the tile across, `dx` tiles to the east.
        let polygon = |name: &str, fx: f64, fy: f64, dx: u32| {
            let tile = Tile::new(source.x + dx, source.y, source.z);
            let points = (0..16)
                .map(|i| {
                    let a = 2.0 * std::f64::consts::PI * f64::from(i) / 16.0;
                    let r = if i % 2 == 0 { 0.05 } else { 0.035 };
                    place_in(tile, fx + r * a.cos(), fy + r * a.sin())
                })
                .collect();
            crate::db::ActivityMask::polygon(name, points).unwrap()
        };
        let circle = |dx: u32| {
            let [lat, lon] = place_in(Tile::new(source.x + dx, source.y, source.z), 0.3, 0.3);
            crate::db::ActivityMask::circle("circle", lat, lon, 20.0)
        };
        let eight = |dx: u32| {
            (0..8)
                .map(|i| {
                    let f = 0.1 + 0.1 * f64::from(i);
                    polygon("p", f, 1.0 - f, dx)
                })
                .collect::<Vec<_>>()
        };

        let cases = [
            ("no masks", vec![]),
            ("1 circle", vec![circle(0)]),
            ("1 polygon of 16", vec![polygon("p", 0.6, 0.6, 0)]),
            ("8 polygons of 16", eight(0)),
            ("1 circle, far away", vec![circle(5)]),
            ("1 polygon of 16, far away", vec![polygon("p", 0.6, 0.6, 5)]),
            ("8 polygons of 16, far away", eight(5)),
        ];
        // Round after round of every case, so that a slow spell on the
        // machine hits them all alike; the fastest of each is kept.
        let views = [
            (source, 512),
            (Tile::new(source.x * 4, source.y * 4, 18), 512),
        ];
        let mut best = vec![f64::INFINITY; cases.len() * views.len()];
        for _ in 0..30 {
            for (i, (_, masks)) in cases.iter().enumerate() {
                config.activity_mask = masks.clone();
                for (j, &(tile, width)) in views.iter().enumerate() {
                    let start = std::time::Instant::now();
                    std::hint::black_box(draw(tile, width, &db, &config));
                    let ms = start.elapsed().as_secs_f64() * 1000.0;
                    let k = i * views.len() + j;
                    best[k] = best[k].min(ms);
                }
            }
        }
        for (i, (name, _)) in cases.iter().enumerate() {
            for (j, (tile, _)) in views.iter().enumerate() {
                println!("z{} {name}: {:.2} ms", tile.z, best[i * views.len() + j]);
            }
        }
    }

    #[test]
    fn test_overzoom_children_match_their_parent() {
        let source = Tile::new(17_000, 23_000, 16);
        let lines = scribble(20, 6);
        let lines: Vec<&[(u16, u16)]> = lines.iter().map(|l| l.as_slice()).collect();
        let (db, config) = db_with_lines(source, &lines);

        // The parent at 512, and its four children at 512 each, put
        // together as one picture at 1024.
        let parent = draw(source, 512, &db, &config).unwrap();
        let mut children = vec![0u8; 1024 * 1024];
        for (cx, cy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
            let child = Tile::new(source.x * 2 + cx, source.y * 2 + cy, 17);
            let Some(raster) = draw(child, 512, &db, &config) else {
                continue;
            };
            for (x, y) in lit(&raster) {
                children[((cy * 512 + y) * 1024 + cx * 512 + x) as usize] = 1;
            }
        }
        let lit_near = |pixels: &[u8], size: i64, x: i64, y: i64, reach: i64| {
            (y - reach..=y + reach).any(|y| {
                (x - reach..=x + reach).any(|x| {
                    (0..size).contains(&x)
                        && (0..size).contains(&y)
                        && pixels[(y * size + x) as usize] > 0
                })
            })
        };

        // Each pixel of the parent is drawn in the children, near the 2 by
        // 2 block it becomes. Not exactly: `line_drawing`'s Bresenham can be
        // up to a pixel off the true line, which is 2 pixels of a child.
        let parent_lit = lit(&parent);
        assert!(parent_lit.len() > 1000);
        for &(x, y) in &parent_lit {
            let (x, y) = (2 * x as i64, 2 * y as i64);
            assert!(
                lit_near(&children, 1024, x, y, 2) || lit_near(&children, 1024, x + 1, y + 1, 2),
                "parent pixel ({}, {}) is missing from the children",
                x / 2,
                y / 2
            );
        }
        // And the other way.
        let parent_pixels: Vec<u8> = parent.pixels.clone();
        for (i, _) in children.iter().enumerate().filter(|(_, px)| **px > 0) {
            let (x, y) = ((i % 1024) as i64 / 2, (i / 1024) as i64 / 2);
            assert!(lit_near(&parent_pixels, 512, x, y, 2), "child pixel {i}");
        }
    }

    /// A tile whose lines are all hidden can't be told from one with none.
    #[test]
    fn test_a_fully_masked_tile_is_as_empty_as_one_without_lines() {
        let (source, _) = source_and_sub(18, 1, 1);
        let (db, mut config) = db_with_lines(source, &[&[(300, 768), (1300, 768)]]);
        assert!(draw(source, 512, &db, &config).is_some());

        let middle = LonLat::from_mercator_pixel(
            Coord {
                x: source.x as f64 + 0.5,
                y: source.y as f64 + 0.5,
            },
            source.z,
            1,
        );
        config.activity_mask = vec![crate::db::ActivityMask::circle(
            "all",
            middle.0.y(),
            middle.0.x(),
            5000.0,
        )];
        assert!(draw(source, 512, &db, &config).is_none());
    }

    #[test]
    fn test_overzoom_masks() {
        // The source tile is at ~47 degrees north, where a z18 tile is
        // ~104 m across. A mask of 20 m is ~100 pixels at 512, in the
        // middle of the tile.
        let (source, tile) = source_and_sub(18, 1, 1);
        let middle = |tile: Tile| {
            LonLat::from_mercator_pixel(
                Coord {
                    x: tile.x as f64 + 0.5,
                    y: tile.y as f64 + 0.5,
                },
                tile.z,
                1,
            )
        };
        let center = middle(tile);
        let mask = crate::db::ActivityMask::circle("middle", center.0.y(), center.0.x(), 20.0);

        // Across the middle of the tile, both ends outside it.
        let (db, mut config) = db_with_lines(source, &[&[(300, 768), (1300, 768)]]);
        let unmasked = lit(&draw(tile, 512, &db, &config).unwrap());
        assert_eq!(unmasked.len(), 512);

        // With the mask, the line is drawn up to its edge on both sides.
        config.activity_mask = vec![mask.clone()];
        let masked = lit(&draw(tile, 512, &db, &config).unwrap());
        let own_mask = tile.build_mask(std::slice::from_ref(&mask), 512);
        assert!(!own_mask.is_empty());
        for &(x, y) in &masked {
            assert!(!own_mask.is_hidden(x as i32, y as i32), "({x}, {y})");
        }
        // About 200 of the 512 pixels are in the mask.
        assert!(masked.len() > 250 && masked.len() < 380, "{}", masked.len());
        assert!(masked.contains(&(0, 256)) && masked.contains(&(511, 256)));

        // A mask which is outside this tile, but in the source tile,
        // changes nothing here, even for a line with a point inside it.
        let (_, far) = source_and_sub(18, 3, 1);
        let center = middle(far);
        config.activity_mask = vec![crate::db::ActivityMask::circle(
            "far",
            center.0.y(),
            center.0.x(),
            20.0,
        )];
        assert!(tile.build_mask(&config.activity_mask, 512).is_empty());
        let (db, _) = db_with_lines(source, &[&[(1792, 768), (600, 768)]]);
        let with_far = lit(&draw(tile, 512, &db, &config).unwrap());
        config.activity_mask = vec![];
        assert_eq!(with_far, lit(&draw(tile, 512, &db, &config).unwrap()));
    }

    #[test]
    fn test_stored_zooms_are_drawn_as_before() {
        // At zoom 16 and width 512, a pixel is 4 stored units.
        let source = Tile::new(17_000, 23_000, 16);
        let (db, config) = db_with_lines(source, &[&[(100, 300), (900, 300), (900, 1300)]]);
        let pixels = lit(&draw(source, 512, &db, &config).unwrap());
        assert!(
            pixels
                .iter()
                .filter(|p| p.1 == 75)
                .all(|p| (25..=225).contains(&p.0))
        );
        assert_eq!(pixels.iter().filter(|p| p.1 == 75).count(), 201);
        assert_eq!(pixels.iter().filter(|p| p.0 == 225).count(), 251);
        // The corner is counted by both lines.
        let corner = (75 * 512 + 225) as usize;
        let raster = draw(source, 512, &db, &config).unwrap();
        assert_eq!(raster.pixels[corner], 2);
        assert_eq!(pixels.len(), 201 + 250);

        // Its parent at zoom 15 is drawn from the same tile.
        let parent = Tile::new(source.x / 2, source.y / 2, 15);
        let pixels = lit(&draw(parent, 512, &db, &config).unwrap());
        assert!(pixels.contains(&(12, 37)));
        assert!(pixels.contains(&(112, 37)));
    }

    #[test]
    fn test_unfiltered_query_matches_filtered_query_raster() {
        let db = Database::memory().unwrap();
        let config = db.load_config().unwrap();

        let tile = Tile::new(511, 340, 10);
        let source_zoom = config.source_level(tile.z).unwrap();
        let bounds = TileBounds::from(source_zoom, &tile);

        let points: [(u16, u16); 5] = [(10, 10), (900, 400), (1500, 1900), (300, 1700), (60, 25)];
        let mut coords = Vec::with_capacity(points.len() * 4);
        for (x, y) in points {
            coords.extend_from_slice(&x.to_le_bytes());
            coords.extend_from_slice(&y.to_le_bytes());
        }

        {
            let conn = db.connection().unwrap();
            conn.execute(
                "INSERT INTO activities (id, file, title, start_time, properties) \
                 VALUES (1, 'test.gpx', 'test', '2020-06-01T12:00:00Z', jsonb('{}'))",
                [],
            )
            .unwrap();

            conn.execute(
                "INSERT INTO activity_tiles (activity_id, part, z, x, y, coords) VALUES (1, 0, ?, ?, ?, ?)",
                params![bounds.z, bounds.xmin, bounds.ymin, &coords],
            )
            .unwrap();
        }

        let unfiltered = ActivityFilter::default();
        assert!(unfiltered.is_empty());

        let matches_everything = ActivityFilter::new(
            None,
            time::Date::from_calendar_date(2000, time::Month::January, 1).ok(),
            None,
        );
        assert!(!matches_everything.is_empty());

        let without_join = rasterize_tile(tile, 256, &unfiltered, &db, &config)
            .unwrap()
            .expect("expected activity data");
        let with_join = rasterize_tile(tile, 256, &matches_everything, &db, &config)
            .unwrap()
            .expect("expected activity data");

        assert!(without_join.pixels.iter().any(|&p| p > 0));
        assert_eq!(without_join.pixels, with_join.pixels);
    }

    #[test]
    fn test_tile_query_finds_the_lines_in_bounds() {
        let db = Database::memory().unwrap();
        let conn = db.connection().unwrap();
        for id in 0..20i64 {
            conn.execute(
                "INSERT INTO activities (id, file, start_time, properties) \
                 VALUES (?, ?, ?, jsonb(?))",
                params![
                    id,
                    format!("a{id}"),
                    format!("20{:02}-06-01T00:00:00Z", 10 + id),
                    format!(r#"{{"total_distance": {id}}}"#)
                ],
            )
            .unwrap();
            for n in 0..400i64 {
                // Scattered, over a bit more than the bounds below
                let (x, y) = ((id * 31 + n * 17) % 300, (id * 13 + n * 29) % 300);
                conn.execute(
                    "INSERT OR IGNORE INTO activity_tiles (z, x, y, activity_id, part, coords) \
                     VALUES (10, ?, ?, ?, 0, ?)",
                    params![x, y, id, (id * 1000 + n).to_le_bytes()],
                )
                .unwrap();
            }
        }

        let filters = [
            (ActivityFilter::default(), "true"),
            (
                ActivityFilter::new(None, None, "total_distance >= 12".parse().ok()),
                "activity_id >= 12",
            ),
            (
                ActivityFilter::new(
                    time::Date::from_calendar_date(2026, time::Month::January, 1).ok(),
                    time::Date::from_calendar_date(2015, time::Month::January, 1).ok(),
                    "total_distance != 9".parse().ok(),
                ),
                "activity_id BETWEEN 5 AND 15 AND activity_id != 9",
            ),
        ];
        // From one stored tile to more columns than are listed
        for (z, x, y) in [(10, 40, 50), (9, 20, 25), (7, 5, 6), (4, 1, 1), (3, 0, 0)] {
            let bounds = TileBounds::from(10, &Tile::new(x, y, z));
            for (filter, expected) in &filters {
                let rows = |stmt: &mut rusqlite::Statement, params: &[&dyn ToSql]| {
                    let mut rows = stmt
                        .query_map(params, |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
                        .unwrap()
                        .collect::<rusqlite::Result<Vec<(u32, u32, u8, Vec<u8>)>>>()
                        .unwrap();
                    rows.sort();
                    rows
                };
                let (mut stmt, query_params) =
                    prepare_activities_query(&conn, filter, &bounds).unwrap();
                let found = rows(&mut stmt, &query_params);
                let mut plain = conn
                    .prepare(&format!(
                        "SELECT x, y, z, coords FROM activity_tiles \
                         WHERE z = 10 AND x >= ? AND x < ? AND y >= ? AND y < ? AND {expected}"
                    ))
                    .unwrap();
                let wanted = rows(
                    &mut plain,
                    params![bounds.xmin, bounds.xmax, bounds.ymin, bounds.ymax],
                );
                assert!(z > 7 || !wanted.is_empty(), "z{z} {expected}");
                assert_eq!(found, wanted, "z{z} {expected}");
            }
        }
    }
}

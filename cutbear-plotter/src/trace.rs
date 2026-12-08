//! Raster and selection outline tracing for CutBear.
//!
//! The tracer uses marching squares on a thresholded raster mask. It returns
//! closed polylines in document pixels, including holes, so CutBear can cut
//! imported artwork that has no editable vector paths.

use std::collections::HashMap;

use editor_core::{
    ColorRgba8, Layer, LayerKind, RasterLayer, SelectionMask, raster_non_empty_bounds,
};

use crate::PlotterError;
use crate::flatten::{Point, Polyline};

/// Maximum raster area accepted by the tracer, in pixels.
pub const MAX_TRACE_PIXELS: usize = 16_000_000;

/// Which pixels become the foreground of a raster trace.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RasterTraceMode {
    /// Dark pixels on a lighter background, useful for scanned or exported text.
    #[default]
    Dark,
    /// Light pixels on a darker background.
    Light,
    /// Any pixel with enough opacity, useful for transparent PNG artwork.
    Alpha,
}

impl RasterTraceMode {
    /// Modes offered in the CutBear source selector.
    pub const ALL: [Self; 3] = [Self::Dark, Self::Light, Self::Alpha];

    /// Short label for the panel.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Dark => "Dark pixels",
            Self::Light => "Light pixels",
            Self::Alpha => "Opacity",
        }
    }
}

/// Threshold settings for a raster trace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RasterTraceSettings {
    /// Which channel or luminance rule selects foreground pixels.
    pub mode: RasterTraceMode,
    /// Threshold from 0 to 255. Dark traces keep values at or below it;
    /// light traces keep values at or above it; opacity keeps alpha above it.
    pub threshold: u8,
}

impl Default for RasterTraceSettings {
    fn default() -> Self {
        Self {
            mode: RasterTraceMode::Dark,
            threshold: 128,
        }
    }
}

/// Traces a raster layer into closed document-space polylines.
pub fn trace_raster_layer(
    layer: &RasterLayer,
    settings: RasterTraceSettings,
) -> Result<Vec<Polyline>, PlotterError> {
    trace_raster_layer_region(layer, settings, None)
}

/// Traces the pixel content of a raster, text, or smart-object layer.
pub fn trace_layer_pixels(
    layer: &Layer,
    settings: RasterTraceSettings,
    selection: Option<&SelectionMask>,
) -> Result<Vec<Polyline>, PlotterError> {
    if selection.is_some_and(SelectionMask::is_empty) {
        return Err(PlotterError::NoSelection);
    }
    match &layer.kind {
        LayerKind::Raster(raster) => trace_raster_layer_region(raster, settings, selection),
        LayerKind::Text(text) => trace_cached_tiles(&text.cached_tiles, settings, selection),
        LayerKind::SmartObject(smart) => {
            trace_cached_tiles(&smart.cached_tiles, settings, selection)
        }
        LayerKind::Vector(vector) => trace_cached_tiles(&vector.cached_tiles, settings, selection),
        _ => Err(PlotterError::NoRasterLayer),
    }
}

fn trace_cached_tiles(
    tiles: &editor_core::TileGrid,
    settings: RasterTraceSettings,
    selection: Option<&SelectionMask>,
) -> Result<Vec<Polyline>, PlotterError> {
    let layer = RasterLayer {
        tiles: tiles.clone(),
        offset_x: 0,
        offset_y: 0,
    };
    trace_raster_layer_region(&layer, settings, selection)
}

/// Traces only the foreground pixels inside a selection.
///
/// The selection clips both the sampled area and the foreground mask, so
/// selecting one word or letter cuts its outline instead of the selection
/// rectangle.
pub fn trace_raster_layer_in_selection(
    layer: &RasterLayer,
    settings: RasterTraceSettings,
    selection: &SelectionMask,
) -> Result<Vec<Polyline>, PlotterError> {
    if selection.is_empty() {
        return Err(PlotterError::NoSelection);
    }
    trace_raster_layer_region(layer, settings, Some(selection))
}

/// Fewest colours a colour trace may ask for.
pub const MIN_TRACE_COLOURS: usize = 2;
/// Most colours a colour trace may ask for.
pub const MAX_TRACE_COLOURS: usize = 8;
/// How far apart two colours must be to become separate groups, squared RGB.
const MIN_COLOUR_SEPARATION: u32 = 40;
/// Colour value treated as the page rather than artwork, by luminance.
const PAGE_LUMINANCE: u32 = 240;
/// How close a colour must be to a blend of another artwork colour and the
/// white page to be treated as that edge's antialiasing, squared RGB.
const PAGE_BLEND_DISTANCE2: u32 = 12 * 12;
/// Smallest contour worth cutting, as a share of the traced area. Speckles left
/// by an antialiased edge are far below this, while real details are above it.
const MIN_CONTOUR_AREA_FRACTION: f32 = 1.0e-5;

/// One colour found in a raster artwork, with the outlines that enclose it.
#[derive(Clone, Debug)]
pub struct ColourTrace {
    /// The dominant shade of the pixels in this group.
    pub color: ColorRgba8,
    /// Closed document-space outlines around those pixels.
    pub polylines: Vec<Polyline>,
}

/// Traces every distinct colour of a raster layer into its own outlines.
///
/// White and transparent pixels are the page, not artwork, because a sign is
/// cut from blank or coloured vinyl. Everything else is grouped by colour, so
/// a black-and-gold decal comes back as two editable layers with their fills
/// instead of one thresholded silhouette.
pub fn trace_raster_layer_colours(
    layer: &RasterLayer,
    max_colours: usize,
    selection: Option<&SelectionMask>,
) -> Result<Vec<ColourTrace>, PlotterError> {
    if selection.is_some_and(SelectionMask::is_empty) {
        return Err(PlotterError::NoSelection);
    }
    let max_colours = max_colours.clamp(MIN_TRACE_COLOURS, MAX_TRACE_COLOURS);
    let Some(content_bounds) = raster_non_empty_bounds(layer) else {
        return Err(PlotterError::NoCutLayers);
    };
    let bounds = selection.map_or(content_bounds, |selection| {
        content_bounds.intersect(selection.bounds())
    });
    if bounds.is_empty() {
        return Err(PlotterError::NoCutLayers);
    }
    let w = bounds.w as usize;
    let h = bounds.h as usize;
    if w.saturating_mul(h) > MAX_TRACE_PIXELS {
        return Err(PlotterError::TraceAreaTooLarge {
            width: bounds.w,
            height: bounds.h,
            max: MAX_TRACE_PIXELS,
        });
    }

    let pixel = |i: usize, j: usize| {
        let x = bounds.x + i as i32;
        let y = bounds.y + j as i32;
        layer
            .tiles
            .get_pixel(x - layer.offset_x, y - layer.offset_y)
    };
    let in_selection = |i: usize, j: usize| {
        selection.is_none_or(|selection| {
            selection.sample(bounds.x + i as i32, bounds.y + j as i32) >= 128
        })
    };

    // Dominant colours, coarsely binned so antialiased edges do not become a
    // colour of their own. The fifth slot counts a bin's solid interior, the
    // pixels whose four neighbours share the bin, which an edge blend has none
    // of.
    let bin_key = |color: ColorRgba8| {
        (u32::from(color.r >> 3) << 10) | (u32::from(color.g >> 3) << 5) | u32::from(color.b >> 3)
    };
    let mut bins: HashMap<u32, [u64; 5]> = HashMap::new();
    for j in 0..h {
        for i in 0..w {
            if !in_selection(i, j) {
                continue;
            }
            let color = pixel(i, j);
            if !is_ink(color) {
                continue;
            }
            let bin = bins.entry(bin_key(color)).or_insert([0; 5]);
            bin[0] += u64::from(color.r);
            bin[1] += u64::from(color.g);
            bin[2] += u64::from(color.b);
            bin[3] += 1;
        }
    }
    for j in 0..h {
        for i in 0..w {
            if !in_selection(i, j) {
                continue;
            }
            let color = pixel(i, j);
            if !is_ink(color) {
                continue;
            }
            let key = bin_key(color);
            let same = |x: usize, y: usize| !in_selection(x, y) || bin_key(pixel(x, y)) == key;
            let solid = (i == 0 || same(i - 1, j))
                && (i + 1 >= w || same(i + 1, j))
                && (j == 0 || same(i, j - 1))
                && (j + 1 >= h || same(i, j + 1));
            if solid && let Some(bin) = bins.get_mut(&key) {
                bin[4] += 1;
            }
        }
    }
    let mut bins: Vec<[u64; 5]> = bins.into_values().collect();
    bins.sort_by(|a, b| b[3].cmp(&a[3]));
    let mut palette: Vec<(ColorRgba8, u64, u64)> = Vec::new();
    for bin in &bins {
        let count = bin[3].max(1);
        let color = ColorRgba8::from_rgba(
            (bin[0] / count) as u8,
            (bin[1] / count) as u8,
            (bin[2] / count) as u8,
            255,
        );
        if palette
            .iter()
            .all(|(chosen, _, _)| colour_distance2(*chosen, color) > MIN_COLOUR_SEPARATION.pow(2))
        {
            palette.push((color, bin[3], bin[4]));
            if palette.len() == max_colours {
                break;
            }
        }
    }
    if palette.is_empty() {
        return Err(PlotterError::NoCutLayers);
    }
    // A colour that is a blend between another palette colour and the white
    // page is antialiasing, not artwork: asking for more colours than the
    // image holds would otherwise cut thin grey edges as their own layer. A
    // real grey is neither a small share of the ink nor a thin band, so the
    // two guards keep it in a black-and-grey sign.
    let mut index = 0;
    while index < palette.len() && palette.len() > 1 {
        let candidate = palette[index];
        let is_blend = palette.iter().enumerate().any(|(other, ink)| {
            other != index
                && (candidate.1.saturating_mul(4) < ink.1 || candidate.2 == 0)
                && is_page_blend(candidate.0, ink.0)
        });
        if is_blend {
            palette.remove(index);
        } else {
            index += 1;
        }
    }
    let palette: Vec<ColorRgba8> = palette.into_iter().map(|(color, _, _)| color).collect();

    // Give every artwork pixel to its nearest palette colour, then trace each
    // group on its own so the colours never share one silhouette.
    let mut labels = vec![u8::MAX; w * h];
    let mut counts = vec![0u64; palette.len()];
    for j in 0..h {
        for i in 0..w {
            if !in_selection(i, j) {
                continue;
            }
            let color = pixel(i, j);
            if !is_ink(color) {
                continue;
            }
            let mut best = 0usize;
            let mut best_distance = u32::MAX;
            for (index, chosen) in palette.iter().enumerate() {
                let distance = colour_distance2(*chosen, color);
                if distance < best_distance {
                    best_distance = distance;
                    best = index;
                }
            }
            labels[j * w + i] = best as u8;
            counts[best] += 1;
        }
    }

    let mw = w + 2;
    let mh = h + 2;
    let mut traces = Vec::new();
    for (index, count) in counts.iter().enumerate() {
        if *count == 0 {
            continue;
        }
        let mut mask = vec![false; mw.saturating_mul(mh)];
        for j in 0..h {
            for i in 0..w {
                if labels[j * w + i] == index as u8 {
                    mask[(j + 1) * mw + (i + 1)] = true;
                }
            }
        }
        let mut polylines = trace_mask(&mask, mw, mh, bounds.x - 1, bounds.y - 1);
        // Drop specks too small to be a cut shape; an antialiased edge scatters
        // hundreds of them across the artwork.
        let min_area = (w * h) as f32 * MIN_CONTOUR_AREA_FRACTION;
        let min_area = min_area.max(4.0);
        polylines.retain(|polyline| loop_area(&polyline.points) >= min_area);
        if polylines.is_empty() {
            continue;
        }
        // The palette colour is the dominant shade of the group. Averaging the
        // pixels instead would lighten every fill with the edge blends that
        // were folded into it.
        traces.push(ColourTrace {
            color: palette[index],
            polylines,
        });
    }
    if traces.is_empty() {
        Err(PlotterError::NoCutLayers)
    } else {
        Ok(traces)
    }
}

/// Whether `candidate` lies between `ink` and the white page, close enough to
/// the straight blend that it is the edge's antialiasing rather than a colour
/// of its own. A point near either end is not a blend: it is one of the two
/// colours with rounding error.
fn is_page_blend(candidate: ColorRgba8, ink: ColorRgba8) -> bool {
    let channels = [
        (candidate.r, ink.r),
        (candidate.g, ink.g),
        (candidate.b, ink.b),
    ];
    let mut dot = 0.0_f32;
    let mut length2 = 0.0_f32;
    for (value, base) in channels {
        let toward_page = f32::from(u8::MAX - base);
        dot += (f32::from(value) - f32::from(base)) * toward_page;
        length2 += toward_page * toward_page;
    }
    if length2 < 1.0 {
        return false;
    }
    let t = dot / length2;
    if !(0.1..=0.97).contains(&t) {
        return false;
    }
    let mut distance2 = 0.0_f32;
    for (value, base) in channels {
        let blend = f32::from(base) + t * f32::from(u8::MAX - base);
        distance2 += (f32::from(value) - blend).powi(2);
    }
    distance2 <= PAGE_BLEND_DISTANCE2 as f32
}

/// Absolute area of a closed contour, by the shoelace formula.
fn loop_area(points: &[Point]) -> f32 {
    if points.len() < 3 {
        return 0.0;
    }
    let mut sum = 0.0_f32;
    for (index, point) in points.iter().enumerate() {
        let next = points[(index + 1) % points.len()];
        sum += point.x * next.y - next.x * point.y;
    }
    sum.abs() * 0.5
}

/// Squared RGB distance, enough to tell vinyl colours apart.
fn colour_distance2(a: ColorRgba8, b: ColorRgba8) -> u32 {
    let dr = i32::from(a.r) - i32::from(b.r);
    let dg = i32::from(a.g) - i32::from(b.g);
    let db = i32::from(a.b) - i32::from(b.b);
    (dr * dr + dg * dg + db * db) as u32
}

/// Whether a pixel is artwork rather than the page: opaque, and not white.
fn is_ink(pixel: ColorRgba8) -> bool {
    pixel.a >= 32 && luminance(pixel) < PAGE_LUMINANCE
}

fn trace_raster_layer_region(
    layer: &RasterLayer,
    settings: RasterTraceSettings,
    selection: Option<&SelectionMask>,
) -> Result<Vec<Polyline>, PlotterError> {
    let Some(content_bounds) = raster_non_empty_bounds(layer) else {
        return Err(PlotterError::NoCutLayers);
    };
    let bounds = selection.map_or(content_bounds, |selection| {
        content_bounds.intersect(selection.bounds())
    });
    if bounds.is_empty() {
        return Err(PlotterError::NoCutLayers);
    }
    let w = bounds.w as usize;
    let h = bounds.h as usize;
    let area = w.saturating_mul(h);
    if area > MAX_TRACE_PIXELS {
        return Err(PlotterError::TraceAreaTooLarge {
            width: bounds.w,
            height: bounds.h,
            max: MAX_TRACE_PIXELS,
        });
    }

    // One-pixel background border makes every contour close at the trace edge.
    let mw = w + 2;
    let mh = h + 2;
    let mut mask = vec![false; mw.saturating_mul(mh)];
    for j in 0..mh {
        let gy = bounds.y - 1 + j as i32;
        for i in 0..mw {
            let gx = bounds.x - 1 + i as i32;
            if gx < bounds.x || gy < bounds.y || gx >= bounds.right() || gy >= bounds.bottom() {
                continue;
            }
            let pixel = layer
                .tiles
                .get_pixel(gx - layer.offset_x, gy - layer.offset_y);
            mask[j * mw + i] = selection.is_none_or(|selection| selection.sample(gx, gy) >= 128)
                && is_foreground(pixel, settings);
        }
    }

    Ok(trace_mask(&mask, mw, mh, bounds.x - 1, bounds.y - 1))
}

/// Traces a padded boolean mask into closed document-space polylines.
///
/// `origin_x` and `origin_y` are the document pixel the mask's first cell
/// sits on, one pixel outside the traced area, so every contour closes at the
/// trace edge instead of running off the artwork.
fn trace_mask(mask: &[bool], mw: usize, mh: usize, origin_x: i32, origin_y: i32) -> Vec<Polyline> {
    let mut segments = Vec::new();
    for j in 0..mh.saturating_sub(1) {
        for i in 0..mw.saturating_sub(1) {
            let top_left = mask[j * mw + i];
            let top_right = mask[j * mw + i + 1];
            let bottom_right = mask[(j + 1) * mw + i + 1];
            let bottom_left = mask[(j + 1) * mw + i];
            let case = u8::from(top_left)
                | (u8::from(top_right) << 1)
                | (u8::from(bottom_right) << 2)
                | (u8::from(bottom_left) << 3);

            let top = (2 * i as i32 + 2, 2 * j as i32 + 1);
            let right = (2 * i as i32 + 3, 2 * j as i32 + 2);
            let bottom = (2 * i as i32 + 2, 2 * j as i32 + 3);
            let left = (2 * i as i32 + 1, 2 * j as i32 + 2);
            match case {
                1 => segments.push((left, top)),
                2 => segments.push((top, right)),
                3 => segments.push((left, right)),
                4 => segments.push((right, bottom)),
                5 => {
                    segments.push((left, bottom));
                    segments.push((top, right));
                }
                6 => segments.push((top, bottom)),
                7 => segments.push((left, bottom)),
                8 => segments.push((bottom, left)),
                9 => segments.push((top, bottom)),
                10 => {
                    segments.push((top, left));
                    segments.push((right, bottom));
                }
                11 => segments.push((right, bottom)),
                12 => segments.push((left, right)),
                13 => segments.push((top, right)),
                14 => segments.push((left, top)),
                _ => {}
            }
        }
    }

    let origin_x = origin_x as f32;
    let origin_y = origin_y as f32;
    stitch_segments(segments)
        .into_iter()
        .filter_map(|loop_points| {
            let points: Vec<Point> = loop_points
                .into_iter()
                .map(|(x, y)| Point::new(origin_x + x as f32 * 0.5, origin_y + y as f32 * 0.5))
                .collect();
            (points.len() >= 3).then_some(Polyline {
                points,
                closed: true,
            })
        })
        .collect()
}

/// Converts a selection's boundary into closed document-space polylines.
pub fn trace_selection(selection: &SelectionMask) -> Result<Vec<Polyline>, PlotterError> {
    if selection.is_empty() {
        return Err(PlotterError::NoSelection);
    }
    let segments: Vec<((i32, i32), (i32, i32))> = selection
        .contour_runs()
        .iter()
        .map(|(a, b)| ((a[0], a[1]), (b[0], b[1])))
        .collect();
    let loops: Vec<Polyline> = stitch_segments(segments)
        .into_iter()
        .filter_map(|loop_points| {
            let points: Vec<Point> = loop_points
                .into_iter()
                .map(|(x, y)| Point::new(x as f32, y as f32))
                .collect();
            (points.len() >= 3).then_some(Polyline {
                points,
                closed: true,
            })
        })
        .collect();
    if loops.is_empty() {
        return Err(PlotterError::NoSelection);
    }
    Ok(loops)
}

fn is_foreground(pixel: ColorRgba8, settings: RasterTraceSettings) -> bool {
    match settings.mode {
        RasterTraceMode::Alpha => pixel.a > settings.threshold,
        RasterTraceMode::Dark => pixel.a > 0 && luminance(pixel) <= u32::from(settings.threshold),
        RasterTraceMode::Light => pixel.a > 0 && luminance(pixel) >= u32::from(settings.threshold),
    }
}

fn luminance(pixel: ColorRgba8) -> u32 {
    (77 * u32::from(pixel.r) + 150 * u32::from(pixel.g) + 29 * u32::from(pixel.b)) >> 8
}

/// Joins undirected segments into closed loops. Segment endpoints are keyed
/// exactly because marching-squares vertices always land on half-pixel edges.
fn stitch_segments(segments: Vec<((i32, i32), (i32, i32))>) -> Vec<Vec<(i32, i32)>> {
    let mut adjacency: HashMap<(i32, i32), Vec<usize>> = HashMap::new();
    for (index, (a, b)) in segments.iter().enumerate() {
        if a == b {
            continue;
        }
        adjacency.entry(*a).or_default().push(index);
        adjacency.entry(*b).or_default().push(index);
    }

    let mut used = vec![false; segments.len()];
    let mut loops = Vec::new();
    for start_index in 0..segments.len() {
        if used[start_index] {
            continue;
        }
        let (start, mut current) = segments[start_index];
        used[start_index] = true;
        let mut points = vec![start, current];
        let mut closed = false;
        while let Some(next_index) = adjacency
            .get(&current)
            .and_then(|incident| incident.iter().copied().find(|index| !used[*index]))
        {
            used[next_index] = true;
            let (a, b) = segments[next_index];
            let next = if a == current { b } else { a };
            if next == start {
                closed = true;
                break;
            }
            points.push(next);
            current = next;
        }
        if !closed || points.len() < 3 {
            continue;
        }
        let simplified = simplify_collinear(&points);
        if simplified.len() >= 3 {
            loops.push(simplified);
        }
    }
    loops
}

/// Removes vertices that lie on a straight run of a closed loop.
fn simplify_collinear(points: &[(i32, i32)]) -> Vec<(i32, i32)> {
    let mut out = Vec::with_capacity(points.len());
    for index in 0..points.len() {
        let previous = points[(index + points.len() - 1) % points.len()];
        let current = points[index];
        let next = points[(index + 1) % points.len()];
        let cross = (current.0 - previous.0) * (next.1 - current.1)
            - (current.1 - previous.1) * (next.0 - current.0);
        if cross != 0 {
            out.push(current);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use editor_core::{Layer, LayerId, PixelRect, SelectionOp, TileGrid};

    fn raster_with_block() -> RasterLayer {
        let mut tiles = TileGrid::new();
        for y in 1..3 {
            for x in 1..3 {
                tiles.set_pixel(x, y, ColorRgba8::BLACK);
            }
        }
        RasterLayer {
            tiles,
            offset_x: 0,
            offset_y: 0,
        }
    }

    #[test]
    fn alpha_trace_returns_a_closed_outline() {
        let polylines = trace_raster_layer(
            &raster_with_block(),
            RasterTraceSettings {
                mode: RasterTraceMode::Alpha,
                threshold: 128,
            },
        )
        .expect("trace should run");

        assert_eq!(polylines.len(), 1);
        assert!(polylines[0].closed);
        assert_eq!(polylines[0].points.len(), 8);
        let min_x = polylines[0]
            .points
            .iter()
            .map(|point| point.x)
            .fold(f32::INFINITY, f32::min);
        let max_x = polylines[0]
            .points
            .iter()
            .map(|point| point.x)
            .fold(f32::NEG_INFINITY, f32::max);
        assert_eq!(min_x, 1.0);
        assert_eq!(max_x, 3.0);
    }

    #[test]
    fn dark_trace_ignores_a_white_background() {
        let mut tiles = TileGrid::new();
        for y in 0..4 {
            for x in 0..4 {
                tiles.set_pixel(x, y, ColorRgba8::WHITE);
            }
        }
        for y in 1..3 {
            for x in 1..3 {
                tiles.set_pixel(x, y, ColorRgba8::BLACK);
            }
        }
        let layer = RasterLayer {
            tiles,
            offset_x: 0,
            offset_y: 0,
        };

        let polylines =
            trace_raster_layer(&layer, RasterTraceSettings::default()).expect("trace should run");
        assert_eq!(polylines.len(), 1);
        assert_eq!(polylines[0].points.len(), 8);
    }

    #[test]
    fn open_segments_are_not_closed_into_a_cut() {
        let segments = vec![((0, 0), (1, 0)), ((1, 0), (2, 0)), ((2, 0), (3, 0))];

        assert!(stitch_segments(segments).is_empty());
    }

    #[test]
    fn a_rectangular_selection_traces_four_edges() {
        let mut selection = SelectionMask::empty();
        selection.apply_marquee(
            editor_core::MarqueeMode::Rectangular,
            PixelRect::new(2, 3, 5, 4),
            SelectionOp::Replace,
            20,
            20,
        );

        let loops = trace_selection(&selection).expect("selection should trace");
        assert_eq!(loops.len(), 1);
        assert_eq!(loops[0].points.len(), 4);
        assert!(loops[0].closed);
    }

    #[test]
    fn empty_selection_is_rejected() {
        let error = trace_selection(&SelectionMask::empty()).expect_err("selection should fail");
        assert_eq!(error, PlotterError::NoSelection);
    }

    #[test]
    fn a_selection_limits_a_raster_trace_to_its_artwork() {
        let mut tiles = TileGrid::new();
        for (x, y) in [
            (1, 1),
            (2, 1),
            (1, 2),
            (2, 2),
            (6, 6),
            (7, 6),
            (6, 7),
            (7, 7),
        ] {
            tiles.set_pixel(x, y, ColorRgba8::BLACK);
        }
        let layer = RasterLayer {
            tiles,
            offset_x: 0,
            offset_y: 0,
        };
        let mut selection = SelectionMask::empty();
        selection.apply_marquee(
            editor_core::MarqueeMode::Rectangular,
            PixelRect::new(0, 0, 4, 4),
            SelectionOp::Replace,
            10,
            10,
        );

        let polylines = trace_raster_layer_in_selection(
            &layer,
            RasterTraceSettings {
                mode: RasterTraceMode::Alpha,
                threshold: 128,
            },
            &selection,
        )
        .expect("selection trace should run");

        assert_eq!(polylines.len(), 1);
        assert!(polylines[0].points.iter().all(|point| point.x < 4.0));
        assert!(polylines[0].points.iter().all(|point| point.y < 4.0));
    }

    fn raster_with_two_colours() -> RasterLayer {
        let mut tiles = TileGrid::new();
        for y in 0..8 {
            for x in 0..8 {
                let color = if x < 4 {
                    ColorRgba8::from_rgba(5, 5, 5, 255)
                } else {
                    ColorRgba8::from_rgba(230, 169, 0, 255)
                };
                tiles.set_pixel(x, y, color);
            }
        }
        RasterLayer {
            tiles,
            offset_x: 0,
            offset_y: 0,
        }
    }

    #[test]
    fn a_colour_trace_keeps_each_colour_apart() {
        let traces = trace_raster_layer_colours(&raster_with_two_colours(), 4, None)
            .expect("both colours should trace");

        assert_eq!(traces.len(), 2, "one trace per colour");
        for trace in &traces {
            assert!(!trace.polylines.is_empty());
            assert!(trace.polylines.iter().all(|line| line.closed));
        }
        assert!(
            traces
                .iter()
                .any(|trace| trace.color.r < 20 && trace.color.g < 20 && trace.color.b < 20),
            "the black group keeps black: {:?}",
            traces.iter().map(|trace| trace.color).collect::<Vec<_>>()
        );
        assert!(
            traces
                .iter()
                .any(|trace| trace.color.r > 200 && trace.color.g > 140 && trace.color.b < 40),
            "the gold group keeps gold: {:?}",
            traces.iter().map(|trace| trace.color).collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_colour_trace_treats_white_as_the_page() {
        let mut tiles = TileGrid::new();
        for y in 0..8 {
            for x in 0..8 {
                tiles.set_pixel(x, y, ColorRgba8::WHITE);
            }
        }
        for y in 2..6 {
            for x in 2..6 {
                tiles.set_pixel(x, y, ColorRgba8::BLACK);
            }
        }
        let layer = RasterLayer {
            tiles,
            offset_x: 0,
            offset_y: 0,
        };

        let traces =
            trace_raster_layer_colours(&layer, 8, None).expect("the black block should trace");

        assert_eq!(traces.len(), 1, "white is the page, not artwork");
        assert!(traces[0].color.r < 20);
    }

    #[test]
    fn a_colour_trace_drops_the_antialias_between_ink_and_the_page() {
        let mut tiles = TileGrid::new();
        for y in 0..12 {
            for x in 0..12 {
                tiles.set_pixel(x, y, ColorRgba8::WHITE);
            }
        }
        for y in 2..10 {
            for x in 2..10 {
                let color = if (2..9).contains(&x) && (2..9).contains(&y) {
                    ColorRgba8::BLACK
                } else {
                    // A grey edge halfway between the ink and the page.
                    ColorRgba8::from_rgba(128, 128, 128, 255)
                };
                tiles.set_pixel(x, y, color);
            }
        }
        let layer = RasterLayer {
            tiles,
            offset_x: 0,
            offset_y: 0,
        };

        let traces =
            trace_raster_layer_colours(&layer, 4, None).expect("the black square should trace");

        assert_eq!(traces.len(), 1, "the grey edge is not its own colour");
        assert!(traces[0].color.r < 20);
    }

    #[test]
    fn a_colour_trace_drops_a_near_white_halo() {
        let mut tiles = TileGrid::new();
        for y in 0..12 {
            for x in 0..12 {
                tiles.set_pixel(x, y, ColorRgba8::WHITE);
            }
        }
        for y in 2..10 {
            for x in 2..10 {
                let color = if (3..9).contains(&x) && (3..9).contains(&y) {
                    ColorRgba8::BLACK
                } else {
                    // The light halo of an upscaled edge, just under white.
                    ColorRgba8::from_rgba(237, 237, 237, 255)
                };
                tiles.set_pixel(x, y, color);
            }
        }
        let layer = RasterLayer {
            tiles,
            offset_x: 0,
            offset_y: 0,
        };

        let traces =
            trace_raster_layer_colours(&layer, 4, None).expect("the black square should trace");

        assert_eq!(traces.len(), 1, "a near-white halo is not a colour");
        assert!(traces[0].color.r < 20);
    }

    #[test]
    fn a_colour_trace_keeps_a_real_grey() {
        let mut tiles = TileGrid::new();
        for y in 0..8 {
            for x in 0..8 {
                let color = if x < 4 {
                    ColorRgba8::BLACK
                } else {
                    ColorRgba8::from_rgba(128, 128, 128, 255)
                };
                tiles.set_pixel(x, y, color);
            }
        }
        let layer = RasterLayer {
            tiles,
            offset_x: 0,
            offset_y: 0,
        };

        let traces = trace_raster_layer_colours(&layer, 4, None).expect("both halves should trace");

        assert_eq!(traces.len(), 2, "a real grey is not antialiasing");
    }

    #[test]
    fn a_colour_trace_ignores_speckles() {
        let mut tiles = TileGrid::new();
        for y in 0..12 {
            for x in 0..12 {
                tiles.set_pixel(x, y, ColorRgba8::WHITE);
            }
        }
        for y in 3..9 {
            for x in 3..9 {
                tiles.set_pixel(x, y, ColorRgba8::BLACK);
            }
        }
        for (x, y) in [(0, 0), (11, 0), (0, 11), (11, 11)] {
            tiles.set_pixel(x, y, ColorRgba8::BLACK);
        }
        let layer = RasterLayer {
            tiles,
            offset_x: 0,
            offset_y: 0,
        };

        let traces = trace_raster_layer_colours(&layer, 4, None).expect("the square should trace");

        assert_eq!(traces.len(), 1);
        assert_eq!(traces[0].polylines.len(), 1, "the four specks are dropped");
    }

    #[test]
    fn a_colour_trace_stops_at_the_requested_count() {
        let mut tiles = TileGrid::new();
        for y in 0..6 {
            for x in 0..9 {
                let color = match x / 3 {
                    0 => ColorRgba8::from_rgba(220, 20, 20, 255),
                    1 => ColorRgba8::from_rgba(20, 180, 40, 255),
                    _ => ColorRgba8::from_rgba(20, 40, 200, 255),
                };
                tiles.set_pixel(x, y, color);
            }
        }
        let layer = RasterLayer {
            tiles,
            offset_x: 0,
            offset_y: 0,
        };

        let traces = trace_raster_layer_colours(&layer, 2, None).expect("two colours trace");

        assert_eq!(traces.len(), 2, "the count caps the palette");
    }

    #[test]
    fn a_raster_layer_traces_through_the_layer_entry_point() {
        let mut layer = Layer::new_raster(LayerId(1), "Artwork");
        if let Some(raster) = layer.as_raster_mut() {
            raster.tiles.set_pixel(2, 2, ColorRgba8::BLACK);
        }

        let polylines = trace_layer_pixels(
            &layer,
            RasterTraceSettings {
                mode: RasterTraceMode::Alpha,
                threshold: 128,
            },
            None,
        )
        .expect("raster layer should trace");

        assert_eq!(polylines.len(), 1);
        assert!(polylines[0].closed);
    }
}

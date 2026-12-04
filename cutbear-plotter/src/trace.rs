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

    let origin_x = (bounds.x - 1) as f32;
    let origin_y = (bounds.y - 1) as f32;
    Ok(stitch_segments(segments)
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
        .collect())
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

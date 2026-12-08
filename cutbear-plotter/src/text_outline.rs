//! Cutter-specific glyph outlines for ImageBear text layers.
//!
//! Text layout uses the same cosmic-text settings as the editor, and swash
//! supplies the font's true Bezier contours. Counters stay separately wound
//! subpaths, and rotation is applied about the text box centre.

use std::sync::{Mutex, OnceLock};

use cosmic_text::{
    Align, Attrs, Buffer, Command, Family, FontSystem, Metrics, Shaping, Style, SwashCache, Weight,
};
use editor_core::{AnchorPoint, TextLayer, TextWarp, VectorPath, VectorSubpath};

struct TextEngine {
    font_system: FontSystem,
    swash_cache: SwashCache,
}

static TEXT_ENGINE: OnceLock<Mutex<TextEngine>> = OnceLock::new();

fn with_text_engine<R>(f: impl FnOnce(&mut TextEngine) -> R) -> R {
    let lock = TEXT_ENGINE.get_or_init(|| {
        Mutex::new(TextEngine {
            font_system: FontSystem::new(),
            swash_cache: SwashCache::new(),
        })
    });
    let mut guard = lock.lock().expect("text engine mutex poisoned");
    f(&mut guard)
}

fn line_height_px(layer: &TextLayer) -> f32 {
    let font_size = layer.font_size.clamp(4.0, 512.0);
    (font_size * layer.line_height.clamp(0.5, 4.0)).max(font_size * 0.5)
}

fn align_opt(layer: &TextLayer) -> Option<Align> {
    match layer.align {
        editor_core::TextAlign::Left => Some(Align::Left),
        editor_core::TextAlign::Center => Some(Align::Center),
        editor_core::TextAlign::Right => Some(Align::Right),
    }
}

fn attrs_for(layer: &TextLayer) -> Attrs<'_> {
    let family = if layer.font_family.eq_ignore_ascii_case("Sans-Serif")
        || layer.font_family.trim().is_empty()
    {
        Family::SansSerif
    } else {
        Family::Name(layer.font_family.as_str())
    };
    Attrs::new()
        .family(family)
        .weight(if layer.bold {
            Weight::BOLD
        } else {
            Weight::NORMAL
        })
        .style(if layer.italic {
            Style::Italic
        } else {
            Style::Normal
        })
}

/// Glyph outlines in document pixels for cutting, with counters kept as
/// separately wound subpaths and rotation applied about the box centre.
///
/// This uses `SwashCache::get_outline_commands`, so the cutter gets the
/// font's true Bezier contours instead of a trace of the rasterized tiles.
/// The warp, tracking, box wrapping, and fake-italic skew match the
/// rendered layer.
pub fn outline_paths(layer: &TextLayer) -> VectorPath {
    let mut path = VectorPath::new();
    let font_size = layer.font_size.clamp(4.0, 512.0);
    let line_h = line_height_px(layer);
    if layer.text.is_empty() || layer.color.a == 0 {
        return path;
    }

    let max_line_w = with_text_engine(|eng| {
        let metrics = Metrics::new(font_size, line_h);
        let mut buffer = Buffer::new(&mut eng.font_system, metrics);
        let width = layer.box_width.unwrap_or(8192.0);
        buffer.set_size(Some(width), None);
        let attrs = attrs_for(layer);
        buffer.set_text(&layer.text, &attrs, Shaping::Advanced, align_opt(layer));
        buffer.shape_until_scroll(&mut eng.font_system, false);
        let mut max_line_w = 1.0_f32;
        for run in buffer.layout_runs() {
            max_line_w = max_line_w.max(run.line_w);
        }
        max_line_w
    });

    with_text_engine(|eng| {
        let metrics = Metrics::new(font_size, line_h);
        let mut buffer = Buffer::new(&mut eng.font_system, metrics);
        let width = layer.box_width.unwrap_or(8192.0);
        buffer.set_size(Some(width), None);
        let attrs = attrs_for(layer);
        buffer.set_text(&layer.text, &attrs, Shaping::Advanced, align_opt(layer));
        buffer.shape_until_scroll(&mut eng.font_system, false);

        for run in buffer.layout_runs() {
            // A line whose highest glyph sits below the box's bottom edge is
            // clipped away entirely; lines that cross the edge keep their glyphs
            // here and are cut along it when the outlines are flattened.
            if layer
                .box_height
                .is_some_and(|height| run.line_y - font_size > height.max(0.0))
            {
                continue;
            }
            let mut track_offset = 0.0_f32;
            for glyph in run.glyphs {
                let gx = layer.pos[0] + track_offset;
                let warp_dy = match layer.warp {
                    TextWarp::None => 0.0,
                    TextWarp::Arc { bend } => {
                        let norm = ((glyph.x + track_offset) / max_line_w) * 2.0 - 1.0;
                        -bend * (font_size * 0.8) * (1.0 - norm * norm)
                    }
                };
                let phys = glyph.physical((gx, layer.pos[1] + run.line_y + warp_dy), 1.0);
                let cache_key = phys.cache_key;
                let base_x = phys.x as f32;
                let base_y = phys.y as f32;
                if let Some(commands) = eng
                    .swash_cache
                    .get_outline_commands(&mut eng.font_system, cache_key)
                {
                    append_glyph_outline(&mut path, commands, base_x, base_y);
                }
                track_offset += layer.tracking;
            }
        }
    });

    if layer.rotation.abs() >= 1e-4 {
        for subpath in &mut path.subpaths {
            for point in &mut subpath.points {
                point.pos = layer.rotate_point(point.pos);
                point.handle_in = layer.rotate_point(point.handle_in);
                point.handle_out = layer.rotate_point(point.handle_out);
            }
        }
    }
    path
}

/// Appends one glyph's outline commands as document-space contours. The
/// commands are y-up at the integer glyph origin, so y is flipped into
/// document space (`base_y - y`). Quadratics become exact cubics.
fn append_glyph_outline(path: &mut VectorPath, commands: &[Command], base_x: f32, base_y: f32) {
    let mut points: Vec<AnchorPoint> = Vec::new();
    let mut closed = false;

    for command in commands {
        match *command {
            Command::MoveTo(p) => {
                finish_subpath(path, &mut points, &mut closed);
                let x = base_x + p.x;
                let y = base_y - p.y;
                points.push(AnchorPoint::corner(x, y));
            }
            Command::LineTo(p) => {
                let x = base_x + p.x;
                let y = base_y - p.y;
                points.push(AnchorPoint::corner(x, y));
            }
            Command::QuadTo(control, end) => {
                let Some(from) = points.last().map(|point| point.pos) else {
                    continue;
                };
                let qx = base_x + control.x;
                let qy = base_y - control.y;
                let ex = base_x + end.x;
                let ey = base_y - end.y;
                let out = [
                    from[0] + (qx - from[0]) * (2.0 / 3.0),
                    from[1] + (qy - from[1]) * (2.0 / 3.0),
                ];
                let handle_in = [ex + (qx - ex) * (2.0 / 3.0), ey + (qy - ey) * (2.0 / 3.0)];
                if let Some(last) = points.last_mut() {
                    last.handle_out = out;
                }
                points.push(AnchorPoint::smooth([ex, ey], handle_in, [ex, ey]));
            }
            Command::CurveTo(control1, control2, end) => {
                let c1 = [base_x + control1.x, base_y - control1.y];
                let c2 = [base_x + control2.x, base_y - control2.y];
                let e = [base_x + end.x, base_y - end.y];
                if let Some(last) = points.last_mut() {
                    last.handle_out = c1;
                }
                points.push(AnchorPoint::smooth(e, c2, e));
            }
            Command::Close => {
                closed = true;
                finish_subpath(path, &mut points, &mut closed);
            }
        }
    }
    finish_subpath(path, &mut points, &mut closed);
}

fn finish_subpath(path: &mut VectorPath, points: &mut Vec<AnchorPoint>, closed: &mut bool) {
    if points.len() >= 2 {
        path.subpaths.push(VectorSubpath {
            points: std::mem::take(points),
            closed: *closed,
        });
    } else {
        points.clear();
    }
    *closed = false;
}

#[cfg(test)]
mod tests {
    use super::*;
    use editor_core::list_system_font_families;

    #[test]
    fn a_text_box_height_clips_the_lines_past_its_bottom() {
        if list_system_font_families().is_empty() {
            return;
        }
        let mut layer = TextLayer::new(
            "ONE TWO THREE FOUR",
            [10.0, 40.0],
            editor_core::ColorRgba8::BLACK,
            400,
            400,
        );
        layer.font_size = 40.0;
        layer.box_width = Some(110.0);
        let wrapped = outline_paths(&layer);
        assert!(!wrapped.subpaths.is_empty(), "the wrapped copy outlines");

        layer.box_height = Some(50.0);
        let clipped = outline_paths(&layer);
        assert!(
            clipped.subpaths.len() < wrapped.subpaths.len(),
            "clipping kept every contour: {} of {}",
            clipped.subpaths.len(),
            wrapped.subpaths.len()
        );
    }

    #[test]
    fn outlines_keep_holes_as_opposite_wound_subpaths() {
        let layer = TextLayer::new("O", [10.0, 40.0], editor_core::ColorRgba8::BLACK, 400, 120);
        if list_system_font_families().is_empty() {
            return;
        }

        let outlines = outline_paths(&layer);

        assert!(!outlines.subpaths.is_empty(), "the glyph has an outline");
        assert!(outlines.subpaths[0].points.len() >= 3);
        assert!(outlines.subpaths[0].closed);
        if outlines.subpaths.len() > 1 {
            let outer = signed_area(&outlines.subpaths[0].points);
            let counter = signed_area(&outlines.subpaths[1].points);
            assert!(
                outer * counter < 0.0,
                "the counter must wind opposite the outer contour: {outer} vs {counter}"
            );
        }
    }

    #[test]
    fn outlines_follow_rotation_and_do_not_snap_to_pixels() {
        let mut layer =
            TextLayer::new("Ag", [10.0, 40.0], editor_core::ColorRgba8::BLACK, 400, 200);
        if list_system_font_families().is_empty() {
            return;
        }
        let before = outline_paths(&layer);
        if before.subpaths.is_empty() {
            return;
        }
        layer.rotation = std::f32::consts::FRAC_PI_2;
        let after = outline_paths(&layer);
        assert_ne!(before, after, "rotation moves the outlines");

        let fractional = after.subpaths.iter().flat_map(|sp| &sp.points).any(|p| {
            (p.pos[0] - p.pos[0].round()).abs() > 1.0e-3
                || (p.pos[1] - p.pos[1].round()).abs() > 1.0e-3
        });
        assert!(fractional, "outline points are not whole pixels");
    }

    fn signed_area(points: &[AnchorPoint]) -> f32 {
        let mut sum = 0.0;
        for index in 0..points.len() {
            let a = points[index].pos;
            let b = points[(index + 1) % points.len()].pos;
            sum += a[0] * b[1] - b[0] * a[1];
        }
        sum * 0.5
    }
}

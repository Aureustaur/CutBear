//! Cutter-specific direct-cut extraction from imported SVG artwork.
//!
//! Element and group transforms are baked into every point. Filled paths are
//! closed to match how the fill is drawn, while stroke-only paths stay open.
//! Zero-opacity groups and fills are skipped, and unsupported features are
//! reported once each.

use editor_core::{AnchorPoint, VectorPath, VectorSubpath};
use resvg::{tiny_skia, usvg};

/// SVG features that direct cutting cannot apply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SvgCutFeature {
    /// Text nodes are not converted to cutter paths.
    Text,
    /// Group masks are ignored.
    Masks,
    /// Group clip paths are ignored.
    ClipPaths,
    /// Embedded images have no cutter geometry.
    Images,
    /// Filter effects are ignored.
    Filters,
}

impl SvgCutFeature {
    /// Operator-facing description of how the feature affects the cut.
    pub const fn message(self) -> &'static str {
        match self {
            Self::Text => "text is not cut; outline the text to paths first",
            Self::Masks => "masks are ignored; unclipped geometry is cut",
            Self::ClipPaths => "clip paths are ignored; unclipped geometry is cut",
            Self::Images => "embedded images are not cut",
            Self::Filters => "filters are ignored",
        }
    }
}

/// Bezier cut geometry extracted from an imported SVG layer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SvgCutGeometry {
    /// Visible path contours in SVG user units with transforms baked in.
    /// Subpath order and direction are preserved, so filled holes stay holes.
    pub path: VectorPath,
    /// Number of SVG path elements that contributed geometry.
    pub path_count: usize,
    /// Unsupported features found while extracting, each reported once.
    pub warnings: Vec<SvgCutFeature>,
}

/// Extracts direct-cut Bezier geometry from an imported SVG document.
///
/// Element and group transforms are baked into every point. Filled paths have
/// their open subpaths closed to match how the fill is drawn, while
/// stroke-only paths stay open. Zero-opacity groups and fill or stroke styles
/// are skipped. Masks, clips, filters, text, and images cannot be represented
/// as cutter geometry; the visible path geometry is still returned and each
/// unsupported feature is reported for the operator.
pub fn svg_cut_geometry(raw_svg: &str) -> Result<SvgCutGeometry, String> {
    let opts = usvg::Options::default();
    let tree = usvg::Tree::from_str(raw_svg, &opts).map_err(|e| format!("SVG parse error: {e}"))?;
    let mut geometry = SvgCutGeometry::default();
    // usvg converts text to paths and drops it when no font can be resolved.
    // Keep the warning available for text-only imports instead of reporting a
    // generic empty cut.
    if raw_svg.contains("<text") {
        note_svg_feature(&mut geometry, SvgCutFeature::Text);
    }
    collect_svg_group(tree.root(), &mut geometry);
    Ok(geometry)
}

fn collect_svg_group(group: &usvg::Group, out: &mut SvgCutGeometry) {
    if group.opacity().get() <= 0.0 {
        return;
    }
    if group.clip_path().is_some() {
        note_svg_feature(out, SvgCutFeature::ClipPaths);
    }
    if group.mask().is_some() {
        note_svg_feature(out, SvgCutFeature::Masks);
    }
    if !group.filters().is_empty() {
        note_svg_feature(out, SvgCutFeature::Filters);
    }
    for node in group.children() {
        match node {
            usvg::Node::Group(child) => collect_svg_group(child, out),
            usvg::Node::Path(path) => {
                let fill_visible = path.fill().is_some_and(|fill| fill.opacity().get() > 0.0);
                let stroke_visible = path
                    .stroke()
                    .is_some_and(|stroke| stroke.opacity().get() > 0.0);
                if !path.is_visible() || (!fill_visible && !stroke_visible) {
                    continue;
                }
                let extracted =
                    svg_path_to_vector_path(path.data(), path.abs_transform(), fill_visible);
                if extracted.subpaths.is_empty() {
                    continue;
                }
                out.path_count += 1;
                out.path.subpaths.extend(extracted.subpaths);
            }
            usvg::Node::Text(_) => note_svg_feature(out, SvgCutFeature::Text),
            usvg::Node::Image(_) => note_svg_feature(out, SvgCutFeature::Images),
        }
    }
}

fn note_svg_feature(out: &mut SvgCutGeometry, feature: SvgCutFeature) {
    if !out.warnings.contains(&feature) {
        out.warnings.push(feature);
    }
}

/// Converts one `usvg` path, in absolute coordinates, into editable Bezier
/// subpaths. Quadratics become exact cubics and affine transforms apply to
/// every control point, so curves survive the conversion unchanged.
fn svg_path_to_vector_path(
    path: &tiny_skia::Path,
    transform: tiny_skia::Transform,
    close_open_subpaths: bool,
) -> VectorPath {
    let mut subpaths = Vec::new();
    let mut current: Option<VectorSubpath> = None;
    let mut start = [0.0f32; 2];
    let mut last = [0.0f32; 2];

    for segment in path.segments() {
        match segment {
            tiny_skia::PathSegment::MoveTo(point) => {
                finish_svg_subpath(current.take(), &mut subpaths, close_open_subpaths);
                last = map_svg_point(transform, point);
                start = last;
                current = Some(VectorSubpath {
                    points: vec![AnchorPoint::corner(last[0], last[1])],
                    closed: false,
                });
            }
            tiny_skia::PathSegment::LineTo(point) => {
                let point = map_svg_point(transform, point);
                let subpath = current.get_or_insert_with(|| VectorSubpath {
                    points: vec![AnchorPoint::corner(last[0], last[1])],
                    closed: false,
                });
                subpath.points.push(AnchorPoint::corner(point[0], point[1]));
                last = point;
            }
            tiny_skia::PathSegment::QuadTo(control, point) => {
                let control = map_svg_point(transform, control);
                let point = map_svg_point(transform, point);
                let control_in = [
                    last[0] + (control[0] - last[0]) * 2.0 / 3.0,
                    last[1] + (control[1] - last[1]) * 2.0 / 3.0,
                ];
                let control_out = [
                    point[0] + (control[0] - point[0]) * 2.0 / 3.0,
                    point[1] + (control[1] - point[1]) * 2.0 / 3.0,
                ];
                let subpath = current.get_or_insert_with(|| VectorSubpath {
                    points: vec![AnchorPoint::corner(last[0], last[1])],
                    closed: false,
                });
                if let Some(anchor) = subpath.points.last_mut() {
                    anchor.handle_out = control_in;
                }
                subpath
                    .points
                    .push(AnchorPoint::smooth(point, control_out, point));
                last = point;
            }
            tiny_skia::PathSegment::CubicTo(control1, control2, point) => {
                let control1 = map_svg_point(transform, control1);
                let control2 = map_svg_point(transform, control2);
                let point = map_svg_point(transform, point);
                let subpath = current.get_or_insert_with(|| VectorSubpath {
                    points: vec![AnchorPoint::corner(last[0], last[1])],
                    closed: false,
                });
                if let Some(anchor) = subpath.points.last_mut() {
                    anchor.handle_out = control1;
                }
                subpath
                    .points
                    .push(AnchorPoint::smooth(point, control2, point));
                last = point;
            }
            tiny_skia::PathSegment::Close => {
                if let Some(mut subpath) = current.take() {
                    if let Some(anchor) = subpath.points.last_mut() {
                        anchor.handle_out = anchor.pos;
                    }
                    if let Some(first) = subpath.points.first_mut() {
                        first.handle_in = first.pos;
                    }
                    subpath.closed = true;
                    finish_svg_subpath(Some(subpath), &mut subpaths, close_open_subpaths);
                }
                last = start;
            }
        }
    }
    finish_svg_subpath(current, &mut subpaths, close_open_subpaths);

    VectorPath { subpaths }
}

fn finish_svg_subpath(
    subpath: Option<VectorSubpath>,
    subpaths: &mut Vec<VectorSubpath>,
    close_open_subpaths: bool,
) {
    let Some(mut subpath) = subpath else {
        return;
    };
    if subpath.points.len() < 2 {
        return;
    }
    if close_open_subpaths {
        subpath.closed = true;
    }
    subpaths.push(subpath);
}

fn map_svg_point(transform: tiny_skia::Transform, point: tiny_skia::Point) -> [f32; 2] {
    [
        transform.sx * point.x + transform.kx * point.y + transform.tx,
        transform.ky * point.x + transform.sy * point.y + transform.ty,
    ]
}

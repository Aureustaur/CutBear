//! Cutter-specific direct-cut extraction from imported SVG artwork.
//!
//! Element and group transforms are baked into every point. Filled paths are
//! cut at their fill, while a stroke-only path is expanded into the band the
//! artwork actually shows, so both edges of the stroke are cut rather than a
//! single line down its middle. Text is outlined through the installed fonts,
//! and zero-opacity groups and fills are skipped. A clip path that is a single
//! convex shape trims the geometry under it, so the cut follows the visible
//! artwork; anything more involved is reported instead of guessed at. Missing
//! fonts and unsupported features are reported once each.

use editor_core::{Affine2D, AnchorPoint, VectorPath, VectorSubpath};
use resvg::{tiny_skia, usvg};

use crate::flatten::{Point, Polyline, flatten_path};

/// Flattening error for clipped geometry, in SVG user units.
const CLIP_TOLERANCE: f32 = 0.1;
/// Most points a clip region may have before it is left unapplied. The clip is
/// tested against every cut segment, so a pathological region is refused.
const MAX_CLIP_POINTS: usize = 1_024;

/// SVG features that direct cutting cannot apply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SvgCutFeature {
    /// Text had no usable font, so its glyphs could not be outlined.
    MissingTextFont,
    /// Group masks are ignored.
    Masks,
    /// Group clip paths that are not a single convex shape are ignored.
    ClipPaths,
    /// A stroke could not be expanded, so its centre line is cut.
    Stroke,
    /// Embedded images have no cutter geometry.
    Images,
    /// Filter effects are ignored.
    Filters,
}

impl SvgCutFeature {
    /// Operator-facing description of how the feature affects the cut.
    pub const fn message(self) -> &'static str {
        match self {
            Self::MissingTextFont => {
                "text was skipped because its font is not available; install the font or outline the text"
            }
            Self::Masks => "masks are ignored; unclipped geometry is cut",
            Self::ClipPaths => {
                "a clip path that is not a single convex shape is ignored; unclipped geometry is cut"
            }
            Self::Stroke => "a stroke could not be outlined; its centre line is cut instead",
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
    /// Filled paths keep their curves; a stroke-only path becomes its expanded
    /// outline, which is straight segments.
    pub path: VectorPath,
    /// Number of SVG path elements that contributed geometry.
    pub path_count: usize,
    /// Unsupported features found while extracting, each reported once.
    pub warnings: Vec<SvgCutFeature>,
}

/// Extracts direct-cut Bezier geometry from an imported SVG document.
///
/// Element and group transforms are baked into every point. A filled path is
/// cut at its fill, which defines the piece even when it also carries a
/// stroke. A stroke-only path is expanded to its visible band, because a
/// vinyl cutter follows the silhouette rather than the line down its middle.
/// Zero-opacity groups and fill or stroke styles are skipped. Masks, filters,
/// text, and images cannot be represented as cutter geometry; the visible
/// geometry is still returned and each unsupported feature is reported for the
/// operator.
pub fn svg_cut_geometry(raw_svg: &str) -> Result<SvgCutGeometry, String> {
    svg_cut_geometry_with_fonts(raw_svg, true)
}

fn svg_cut_geometry_with_fonts(
    raw_svg: &str,
    load_system_fonts: bool,
) -> Result<SvgCutGeometry, String> {
    let mut opts = usvg::Options::default();
    opts.font_resolver.select_font = Box::new(no_fallback_font_selector);
    if load_system_fonts {
        opts.fontdb_mut().load_system_fonts();
    }
    let missing_text_font =
        has_svg_text(raw_svg) && (!load_system_fonts || text_font_missing(raw_svg, &opts));
    svg_cut_geometry_with_options(raw_svg, &opts, missing_text_font)
}

fn svg_cut_geometry_with_options(
    raw_svg: &str,
    opts: &usvg::Options<'_>,
    missing_text_font: bool,
) -> Result<SvgCutGeometry, String> {
    let tree = usvg::Tree::from_str(raw_svg, opts).map_err(|e| format!("SVG parse error: {e}"))?;
    let mut geometry = SvgCutGeometry::default();
    if missing_text_font {
        note_svg_feature(&mut geometry, SvgCutFeature::MissingTextFont);
    }
    collect_svg_group(tree.root(), &mut geometry, &[]);
    Ok(geometry)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SvgTextTag {
    Text,
    Tspan,
}

/// Whether the source contains any opening `<text>` or `<tspan>` tag.
fn has_svg_text(raw_svg: &str) -> bool {
    visit_svg_text_tags(raw_svg, |_, _| true)
}

/// Whether any text tag asks for a font that is not in `opts`.
///
/// `usvg` drops unresolvable text before it reaches the flattened tree, so the
/// missing-font warning has to be decided from the source markup first. Only
/// `<text>` falls back to `Options::font_family`; a `<tspan>` without an
/// explicit family inherits from its parent and is checked there.
fn text_font_missing(raw_svg: &str, opts: &usvg::Options<'_>) -> bool {
    visit_svg_text_tags(raw_svg, |kind, tag| {
        let family = style_font_family(tag)
            .or_else(|| attribute_value(tag, "font-family"))
            .or_else(|| (kind == SvgTextTag::Text).then_some(opts.font_family.as_str()));
        family.is_some_and(|family| !font_family_available(&opts.fontdb, family))
    })
}

/// Visits opening SVG text tags, stopping when `visit` returns true.
///
/// This is deliberately a small tag scanner rather than an XML parser. It still
/// skips comments, CDATA, processing instructions, declarations, and closing
/// tags, and it finds `>` only outside quoted attribute values.
fn visit_svg_text_tags<'a>(
    raw_svg: &'a str,
    mut visit: impl FnMut(SvgTextTag, &'a str) -> bool,
) -> bool {
    let mut cursor = 0;
    while cursor < raw_svg.len() {
        let Some(offset) = raw_svg[cursor..].find('<') else {
            return false;
        };
        let start = cursor + offset;
        let rest = &raw_svg[start..];

        if let Some(body) = rest.strip_prefix("<!--") {
            let Some(end) = body.find("-->") else {
                return false;
            };
            cursor = start + "<!--".len() + end + "-->".len();
            continue;
        }
        if let Some(body) = rest.strip_prefix("<![CDATA[") {
            let Some(end) = body.find("]]>") else {
                return false;
            };
            cursor = start + "<![CDATA[".len() + end + "]]>".len();
            continue;
        }
        if let Some(body) = rest.strip_prefix("<?") {
            let Some(end) = body.find("?>") else {
                return false;
            };
            cursor = start + "<?".len() + end + "?>".len();
            continue;
        }

        let Some(tag_end) = find_tag_end(raw_svg, start + 1) else {
            return false;
        };
        let tag = &raw_svg[start + 1..tag_end];
        cursor = tag_end + 1;

        let tag = tag.trim_start();
        if tag.is_empty() || tag.starts_with(['!', '?', '/']) {
            continue;
        }
        let name_end = tag
            .find(|c: char| c.is_ascii_whitespace() || c == '/' || c == '>')
            .unwrap_or(tag.len());
        let name = &tag[..name_end];
        let local_name = name.rsplit(':').next().unwrap_or(name);
        let kind = match local_name {
            "text" => SvgTextTag::Text,
            "tspan" => SvgTextTag::Tspan,
            _ => continue,
        };
        if visit(kind, tag) {
            return true;
        }
    }
    false
}

/// Finds the closing `>` of a start tag, skipping quoted attribute values.
fn find_tag_end(raw_svg: &str, start: usize) -> Option<usize> {
    let bytes = raw_svg.as_bytes();
    let mut quote = None;
    for (offset, byte) in bytes[start..].iter().copied().enumerate() {
        match quote {
            Some(open) if byte == open => quote = None,
            Some(_) => {}
            None if byte == b'\'' || byte == b'"' => quote = Some(byte),
            None if byte == b'>' => return Some(start + offset),
            None => {}
        }
    }
    None
}

fn style_font_family(tag: &str) -> Option<&str> {
    let style = attribute_value(tag, "style")?;
    style.split(';').find_map(|declaration| {
        let (name, value) = declaration.split_once(':')?;
        if !name.trim().eq_ignore_ascii_case("font-family") {
            return None;
        }
        let value = value.trim();
        Some(value.strip_suffix("!important").unwrap_or(value).trim_end())
    })
}

fn attribute_value<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let bytes = tag.as_bytes();
    let mut cursor = 0;
    while let Some(offset) = tag[cursor..].find(name) {
        let index = cursor + offset;
        let after_name = index + name.len();
        let before_ok = index == 0 || bytes[index - 1].is_ascii_whitespace();
        let after = bytes.get(after_name).copied().unwrap_or(b' ');
        let after_ok = after.is_ascii_whitespace() || after == b'=';
        if !before_ok || !after_ok {
            cursor = after_name;
            continue;
        }
        let rest = tag[after_name..].trim_start();
        let Some(rest) = rest.strip_prefix('=') else {
            cursor = after_name;
            continue;
        };
        let rest = rest.trim_start();
        let quote = rest.chars().next().filter(|c| *c == '"' || *c == '\'')?;
        let value = &rest[quote.len_utf8()..];
        let end = value.find(quote)?;
        return Some(&value[..end]);
    }
    None
}

fn font_family_available(db: &usvg::fontdb::Database, family_list: &str) -> bool {
    family_list.split(',').any(|family| {
        let family = family.trim().trim_matches(['\'', '"']);
        let generic = match family.to_ascii_lowercase().as_str() {
            "serif" => Some(usvg::fontdb::Family::Serif),
            "sans-serif" => Some(usvg::fontdb::Family::SansSerif),
            "cursive" => Some(usvg::fontdb::Family::Cursive),
            "fantasy" => Some(usvg::fontdb::Family::Fantasy),
            "monospace" => Some(usvg::fontdb::Family::Monospace),
            _ => None,
        };
        let families = [generic.unwrap_or(usvg::fontdb::Family::Name(family))];
        let query = usvg::fontdb::Query {
            families: &families,
            weight: usvg::fontdb::Weight::NORMAL,
            stretch: usvg::fontdb::Stretch::Normal,
            style: usvg::fontdb::Style::Normal,
        };
        db.query(&query).is_some()
    })
}

/// Selects a font only from the requested families.
///
/// `usvg`'s default selector appends a serif font, so a missing family is
/// silently outlined with an unrelated face. Text that asks for a font we do not
/// have should be reported as missing instead.
fn no_fallback_font_selector(
    font: &usvg::Font,
    db: &mut std::sync::Arc<usvg::fontdb::Database>,
) -> Option<usvg::fontdb::ID> {
    let families: Vec<_> = font
        .families()
        .iter()
        .map(|family| match family {
            usvg::FontFamily::Serif => usvg::fontdb::Family::Serif,
            usvg::FontFamily::SansSerif => usvg::fontdb::Family::SansSerif,
            usvg::FontFamily::Cursive => usvg::fontdb::Family::Cursive,
            usvg::FontFamily::Fantasy => usvg::fontdb::Family::Fantasy,
            usvg::FontFamily::Monospace => usvg::fontdb::Family::Monospace,
            usvg::FontFamily::Named(name) => usvg::fontdb::Family::Name(name),
        })
        .collect();
    let stretch = match font.stretch() {
        usvg::FontStretch::UltraCondensed => usvg::fontdb::Stretch::UltraCondensed,
        usvg::FontStretch::ExtraCondensed => usvg::fontdb::Stretch::ExtraCondensed,
        usvg::FontStretch::Condensed => usvg::fontdb::Stretch::Condensed,
        usvg::FontStretch::SemiCondensed => usvg::fontdb::Stretch::SemiCondensed,
        usvg::FontStretch::Normal => usvg::fontdb::Stretch::Normal,
        usvg::FontStretch::SemiExpanded => usvg::fontdb::Stretch::SemiExpanded,
        usvg::FontStretch::Expanded => usvg::fontdb::Stretch::Expanded,
        usvg::FontStretch::ExtraExpanded => usvg::fontdb::Stretch::ExtraExpanded,
        usvg::FontStretch::UltraExpanded => usvg::fontdb::Stretch::UltraExpanded,
    };
    let style = match font.style() {
        usvg::FontStyle::Normal => usvg::fontdb::Style::Normal,
        usvg::FontStyle::Italic => usvg::fontdb::Style::Italic,
        usvg::FontStyle::Oblique => usvg::fontdb::Style::Oblique,
    };
    let query = usvg::fontdb::Query {
        families: &families,
        weight: usvg::fontdb::Weight(font.weight()),
        stretch,
        style,
    };
    db.query(&query)
}

#[cfg(test)]
fn test_font_options() -> usvg::Options<'static> {
    let mut opts = usvg::Options::default();
    opts.font_resolver.select_font = Box::new(no_fallback_font_selector);
    opts.fontdb_mut()
        .load_font_data(include_bytes!("../tests/fixtures/CutBearTestSans.ttf").to_vec());
    opts
}

#[cfg(test)]
fn svg_cut_geometry_with_test_font(raw_svg: &str) -> Result<SvgCutGeometry, String> {
    let opts = test_font_options();
    let missing_text_font = has_svg_text(raw_svg) && text_font_missing(raw_svg, &opts);
    svg_cut_geometry_with_options(raw_svg, &opts, missing_text_font)
}

fn collect_svg_group(group: &usvg::Group, out: &mut SvgCutGeometry, clips: &[ClipRegion]) {
    if group.opacity().get() <= 0.0 {
        return;
    }
    let mut clips: Vec<ClipRegion> = clips.to_vec();
    if let Some(clip) = group.clip_path() {
        match supported_clip_region(clip) {
            Some(region) => clips.push(region),
            None => note_svg_feature(out, SvgCutFeature::ClipPaths),
        }
    }
    if group.mask().is_some() {
        note_svg_feature(out, SvgCutFeature::Masks);
    }
    if !group.filters().is_empty() {
        note_svg_feature(out, SvgCutFeature::Filters);
    }
    for node in group.children() {
        match node {
            usvg::Node::Group(child) => collect_svg_group(child, out, &clips),
            usvg::Node::Path(path) => {
                let fill_visible = path.fill().is_some_and(|fill| fill.opacity().get() > 0.0);
                let stroke = path
                    .stroke()
                    .filter(|stroke| stroke.opacity().get() > 0.0 && stroke.width().get() > 0.0);
                if !path.is_visible() || (!fill_visible && stroke.is_none()) {
                    continue;
                }
                let mut extracted = if fill_visible {
                    // A filled path is cut at its fill; a stroke on the same
                    // path only thickens the drawn edge, it is not the piece.
                    svg_path_to_vector_path(path.data(), path.abs_transform(), true)
                } else {
                    let Some(stroke) = stroke else {
                        continue;
                    };
                    stroke_outline(path, stroke).unwrap_or_else(|| {
                        note_svg_feature(out, SvgCutFeature::Stroke);
                        svg_path_to_vector_path(path.data(), path.abs_transform(), false)
                    })
                };
                if !clips.is_empty() {
                    extracted = clip_vector_path(&extracted, &clips);
                }
                if extracted.subpaths.is_empty() {
                    continue;
                }
                out.path_count += 1;
                out.path.subpaths.extend(extracted.subpaths);
            }
            usvg::Node::Text(text) => {
                let before = out.path_count;
                collect_svg_group(text.flattened(), out, &clips);
                if out.path_count == before {
                    note_svg_feature(out, SvgCutFeature::MissingTextFont);
                }
            }
            usvg::Node::Image(_) => note_svg_feature(out, SvgCutFeature::Images),
        }
    }
}

/// One clip region flattened to a single counter-clockwise convex polygon, in
/// absolute SVG user units.
#[derive(Clone, Debug, PartialEq)]
struct ClipRegion {
    points: Vec<Point>,
}

/// Expands a stroke into the band the artwork shows, so both of its edges are
/// cut. The width, caps, joins, and dashes are the file's own, and the element
/// transform is applied afterwards, the way the stroke is drawn.
fn stroke_outline(path: &usvg::Path, stroke: &usvg::Stroke) -> Option<VectorPath> {
    let mut tiny_stroke = stroke.to_tiny_skia();
    // The stroker used here does not dash on its own, so the dashes are cut
    // into the path first and the stroke is expanded afterwards.
    let dashes = stroke
        .dasharray()
        .and_then(|array| tiny_skia::StrokeDash::new(array.to_vec(), stroke.dashoffset()));
    tiny_stroke.dash = None;
    let data = match dashes {
        Some(dash) => path.data().dash(&dash, 1.0)?,
        None => path.data().clone(),
    };
    let outline = tiny_skia::PathStroker::new().stroke(&data, &tiny_stroke, 1.0)?;
    let vector = svg_path_to_vector_path(&outline, path.abs_transform(), true);
    (!vector.subpaths.is_empty()).then_some(vector)
}

/// The clip as one convex region, or `None` when it needs more than the cut
/// path can honour: several contours, an open contour, a non-convex shape, a
/// nested clip, or more points than the clip test accepts.
fn supported_clip_region(clip: &usvg::ClipPath) -> Option<ClipRegion> {
    if clip.clip_path().is_some() {
        return None;
    }
    let mut contours = Vec::new();
    collect_clip_contours(clip.root(), clip.transform(), &mut contours);
    if contours.len() != 1 {
        return None;
    }
    let mut points = contours.remove(0);
    if points.len() < 3 || points.len() > MAX_CLIP_POINTS {
        return None;
    }
    if signed_area(&points) < 0.0 {
        points.reverse();
    }
    if !is_convex(&points) {
        return None;
    }
    Some(ClipRegion { points })
}

/// Collects every closed contour of a clip path, with the clip's own transform
/// applied; `usvg` leaves that transform off the children it builds.
fn collect_clip_contours(
    group: &usvg::Group,
    clip_transform: tiny_skia::Transform,
    out: &mut Vec<Vec<Point>>,
) {
    for node in group.children() {
        match node {
            usvg::Node::Group(child) => collect_clip_contours(child, clip_transform, out),
            usvg::Node::Path(path) => {
                let path = svg_path_to_vector_path(path.data(), path.abs_transform(), true);
                let transform = Affine2D {
                    sx: clip_transform.sx,
                    kx: clip_transform.kx,
                    ky: clip_transform.ky,
                    sy: clip_transform.sy,
                    tx: clip_transform.tx,
                    ty: clip_transform.ty,
                };
                for polyline in flatten_path(&path, transform, CLIP_TOLERANCE) {
                    if polyline.closed && polyline.points.len() >= 3 {
                        out.push(polyline.points);
                    }
                }
            }
            _ => {}
        }
    }
}

fn signed_area(points: &[Point]) -> f32 {
    let mut area = 0.0;
    for (index, current) in points.iter().enumerate() {
        let next = points[(index + 1) % points.len()];
        area += current.x * next.y - next.x * current.y;
    }
    area * 0.5
}

fn is_convex(points: &[Point]) -> bool {
    let length = points.len();
    for index in 0..length {
        let a = points[index];
        let b = points[(index + 1) % length];
        let c = points[(index + 2) % length];
        if cross(a, b, c) < -1.0e-4 {
            return false;
        }
    }
    true
}

/// Cross product of `b - a` and `c - b`; positive turns left.
fn cross(a: Point, b: Point, c: Point) -> f32 {
    (b.x - a.x) * (c.y - b.y) - (b.y - a.y) * (c.x - b.x)
}

/// Trims one path onto every clip region in turn, which is their intersection.
///
/// Clipped geometry is flattened first, because a cut follows straight
/// segments anyway and clipping a curve exactly would need a curve Boolean.
fn clip_vector_path(path: &VectorPath, clips: &[ClipRegion]) -> VectorPath {
    let mut polylines = flatten_path(path, Affine2D::IDENTITY, CLIP_TOLERANCE);
    let mut trimmed = false;
    for clip in clips {
        if polylines
            .iter()
            .flat_map(|polyline| &polyline.points)
            .all(|point| inside(*point, &clip.points))
        {
            continue;
        }
        trimmed = true;
        polylines = polylines
            .iter()
            .flat_map(|polyline| clip_polyline(polyline, &clip.points))
            .collect();
        if polylines.is_empty() {
            break;
        }
    }
    if !trimmed {
        return path.clone();
    }
    VectorPath {
        subpaths: polylines
            .into_iter()
            .map(|polyline| VectorSubpath {
                points: polyline
                    .points
                    .into_iter()
                    .map(|point| AnchorPoint::corner(point.x, point.y))
                    .collect(),
                closed: polyline.closed,
            })
            .collect(),
    }
}

fn clip_polyline(polyline: &Polyline, region: &[Point]) -> Vec<Polyline> {
    let edges = region_edges(region);
    if polyline.closed {
        let points = clip_closed(&polyline.points, &edges);
        if points.len() >= 3 {
            vec![Polyline {
                points,
                closed: true,
            }]
        } else {
            Vec::new()
        }
    } else {
        clip_open(&polyline.points, &edges)
            .into_iter()
            .filter(|points| points.len() >= 2)
            .map(|points| Polyline {
                points,
                closed: false,
            })
            .collect()
    }
}

/// Sutherland-Hodgman: keep the part of a filled contour inside a convex
/// region, closing it along the region's edges.
fn clip_closed(contour: &[Point], edges: &[(Point, Point)]) -> Vec<Point> {
    let mut output = contour.to_vec();
    for &edge in edges {
        output = clip_half_plane(&output, edge);
        if output.is_empty() {
            break;
        }
    }
    output
}

fn clip_half_plane(input: &[Point], edge: (Point, Point)) -> Vec<Point> {
    let (from, to) = edge;
    let side = |point: Point| -> f32 {
        (to.x - from.x) * (point.y - from.y) - (to.y - from.y) * (point.x - from.x)
    };
    let mut output = Vec::with_capacity(input.len() + 2);
    for (index, current) in input.iter().enumerate() {
        let previous = input[(index + input.len() - 1) % input.len()];
        let current_side = side(*current);
        let previous_side = side(previous);
        if (current_side >= 0.0) != (previous_side >= 0.0) {
            let span = previous_side - current_side;
            let t = if span.abs() > f32::EPSILON {
                previous_side / span
            } else {
                0.0
            };
            output.push(Point::new(
                previous.x + (current.x - previous.x) * t,
                previous.y + (current.y - previous.y) * t,
            ));
        }
        if current_side >= 0.0 {
            output.push(*current);
        }
    }
    output
}

/// Keeps the stretches of an open polyline that lie inside the region, which
/// is how a stroke's centreline is cut.
fn clip_open(points: &[Point], edges: &[(Point, Point)]) -> Vec<Vec<Point>> {
    let mut runs: Vec<Vec<Point>> = Vec::new();
    let mut run: Vec<Point> = Vec::new();
    for pair in points.windows(2) {
        match clip_segment(pair[0], pair[1], edges) {
            Some((start, end)) => {
                if run.last().is_some_and(|last: &Point| last.approx_eq(start)) {
                    run.push(end);
                } else {
                    if run.len() >= 2 {
                        runs.push(std::mem::take(&mut run));
                    } else {
                        run.clear();
                    }
                    run = vec![start, end];
                }
            }
            None => {
                if run.len() >= 2 {
                    runs.push(std::mem::take(&mut run));
                } else {
                    run.clear();
                }
            }
        }
    }
    if run.len() >= 2 {
        runs.push(run);
    }
    runs
}

/// The part of one straight segment inside a counter-clockwise convex region.
fn clip_segment(a: Point, b: Point, edges: &[(Point, Point)]) -> Option<(Point, Point)> {
    let d = Point::new(b.x - a.x, b.y - a.y);
    let (mut start, mut end) = (0.0f32, 1.0f32);
    for &(from, to) in edges {
        let (ex, ey) = (to.x - from.x, to.y - from.y);
        let side = ex * (a.y - from.y) - ey * (a.x - from.x);
        let slope = ex * d.y - ey * d.x;
        if slope.abs() < f32::EPSILON {
            if side < 0.0 {
                return None;
            }
            continue;
        }
        let t = -side / slope;
        if slope > 0.0 {
            start = start.max(t);
        } else {
            end = end.min(t);
        }
        if start > end {
            return None;
        }
    }
    let start = Point::new(a.x + d.x * start, a.y + d.y * start);
    let end = Point::new(a.x + d.x * end, a.y + d.y * end);
    if start.approx_eq(end) {
        None
    } else {
        Some((start, end))
    }
}

/// Whether a point lies inside a counter-clockwise convex region.
fn inside(point: Point, region: &[Point]) -> bool {
    (0..region.len()).all(|index| {
        let from = region[index];
        let to = region[(index + 1) % region.len()];
        (to.x - from.x) * (point.y - from.y) - (to.y - from.y) * (point.x - from.x) >= 0.0
    })
}

fn region_edges(region: &[Point]) -> Vec<(Point, Point)> {
    (0..region.len())
        .map(|index| (region[index], region[(index + 1) % region.len()]))
        .collect()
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

#[cfg(test)]
mod tests {
    use super::*;

    fn text_svg(attributes: &str) -> String {
        format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" viewBox="0 0 100 100">
                <text x="10" y="30" font-family="CutBearTestSans" font-size="12" {attributes}>A</text>
            </svg>"##
        )
    }

    #[test]
    fn outlines_svg_text_with_its_rotation() {
        let upright =
            svg_cut_geometry_with_test_font(&text_svg("")).expect("upright text outlines");
        let rotated = svg_cut_geometry_with_test_font(&text_svg("transform=\"rotate(30 10 30)\""))
            .expect("rotated text outlines");

        assert_eq!(upright.path_count, 1);
        assert_eq!(rotated.path_count, 1);
        assert!(!upright.path.subpaths.is_empty());
        assert_eq!(upright.path.subpaths.len(), rotated.path.subpaths.len());
        let upright_points: Vec<_> = upright.path.subpaths[0]
            .points
            .iter()
            .map(|point| point.pos)
            .collect();
        let rotated_points: Vec<_> = rotated.path.subpaths[0]
            .points
            .iter()
            .map(|point| point.pos)
            .collect();
        assert_ne!(upright_points, rotated_points, "rotation moves the glyphs");
        assert!(upright.warnings.is_empty(), "{:?}", upright.warnings);
        assert!(rotated.warnings.is_empty(), "{:?}", rotated.warnings);
    }

    #[test]
    fn missing_svg_font_warns_and_leaves_paths_untouched() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" viewBox="0 0 100 100">
            <rect x="0" y="0" width="10" height="10" fill="#000"/>
            <text x="10" y="30" font-family="sans-serif" font-size="12">A</text>
        </svg>"##;
        let geometry = svg_cut_geometry_with_fonts(svg, false).expect("the path still imports");

        assert_eq!(geometry.path_count, 1);
        assert_eq!(geometry.path.subpaths.len(), 1);
        assert!(
            geometry.warnings.contains(&SvgCutFeature::MissingTextFont),
            "{:?}",
            geometry.warnings
        );
    }

    fn svg_with_text(text: &str) -> String {
        format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" viewBox="0 0 100 100">{text}</svg>"##
        )
    }

    #[test]
    fn missing_tspan_font_is_reported() {
        let svg = svg_with_text(
            r##"<text x="10" y="30" font-family="CutBearTestSans" font-size="12">A<tspan font-family="CutBearMissing">B</tspan></text>"##,
        );
        let geometry = svg_cut_geometry_with_test_font(&svg).expect("the path still imports");

        assert!(
            geometry.warnings.contains(&SvgCutFeature::MissingTextFont),
            "{:?}",
            geometry.warnings
        );
    }

    #[test]
    fn missing_style_font_is_reported() {
        let svg = svg_with_text(
            r##"<text x="10" y="30" style="font-family: 'CutBearMissing'" font-size="12">A</text>"##,
        );
        let geometry = svg_cut_geometry_with_test_font(&svg).expect("the path still imports");

        assert!(
            geometry.warnings.contains(&SvgCutFeature::MissingTextFont),
            "{:?}",
            geometry.warnings
        );
    }

    #[test]
    fn one_available_family_in_a_fallback_list_outlines_the_text() {
        let svg = svg_with_text(
            r##"<text x="10" y="30" font-family='CutBearMissing, CutBearTestSans' font-size="12">A</text>"##,
        );
        let geometry = svg_cut_geometry_with_test_font(&svg).expect("the text outlines");

        assert_eq!(geometry.path_count, 1);
        assert!(!geometry.warnings.contains(&SvgCutFeature::MissingTextFont));
    }

    #[test]
    fn available_test_font_text_outlines_and_ignores_unrelated_attributes() {
        let svg = svg_with_text(
            r##"<text x="10" y="30" font-family="CutBearTestSans" data-font-family="CutBearMissing" style="fill: black" font-size="12">A</text>"##,
        );
        let geometry = svg_cut_geometry_with_test_font(&svg).expect("the text outlines");

        assert_eq!(geometry.path_count, 1);
        assert!(geometry.warnings.is_empty(), "{:?}", geometry.warnings);
    }

    #[test]
    fn text_without_a_family_uses_the_default_font() {
        let svg = svg_with_text(r##"<text x="10" y="30" font-size="12">A</text>"##);
        let mut opts = test_font_options();
        opts.font_family = "CutBearTestSans".to_string();
        assert!(!text_font_missing(&svg, &opts));
        let geometry =
            svg_cut_geometry_with_options(&svg, &opts, false).expect("the text outlines");
        assert_eq!(geometry.path_count, 1);
        assert!(geometry.warnings.is_empty(), "{:?}", geometry.warnings);

        opts.font_family = "CutBearMissingDefault".to_string();
        assert!(text_font_missing(&svg, &opts));
        let geometry = svg_cut_geometry_with_options(&svg, &opts, true).expect("the path imports");
        assert_eq!(geometry.path_count, 0);
        assert!(geometry.warnings.contains(&SvgCutFeature::MissingTextFont));
    }

    fn subpath_bounds(subpath: &VectorSubpath) -> (f32, f32, f32, f32) {
        let mut bounds = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for point in &subpath.points {
            bounds.0 = bounds.0.min(point.pos[0]);
            bounds.1 = bounds.1.min(point.pos[1]);
            bounds.2 = bounds.2.max(point.pos[0]);
            bounds.3 = bounds.3.max(point.pos[1]);
        }
        bounds
    }

    fn clipped_svg(element: &str, clip: &str) -> String {
        format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100"><defs><clipPath id="c">{clip}</clipPath></defs>{element}</svg>"##
        )
    }

    #[test]
    fn a_clipped_shape_is_cut_to_its_clip() {
        let svg = clipped_svg(
            r##"<rect x="0" y="0" width="40" height="40" fill="#000" clip-path="url(#c)"/>"##,
            r##"<rect x="5" y="5" width="10" height="10"/>"##,
        );

        let geometry = svg_cut_geometry(&svg).expect("the clipped path imports");

        assert_eq!(geometry.path_count, 1);
        assert!(geometry.warnings.is_empty(), "{:?}", geometry.warnings);
        assert_eq!(geometry.path.subpaths.len(), 1);
        let subpath = &geometry.path.subpaths[0];
        assert!(subpath.closed, "a clipped fill stays closed");
        let (min_x, min_y, max_x, max_y) = subpath_bounds(subpath);
        assert!((min_x - 5.0).abs() < 0.01, "{min_x}");
        assert!((min_y - 5.0).abs() < 0.01, "{min_y}");
        assert!((max_x - 15.0).abs() < 0.01, "{max_x}");
        assert!((max_y - 15.0).abs() < 0.01, "{max_y}");
    }

    #[test]
    fn a_round_clip_rounds_the_cut() {
        let svg = clipped_svg(
            r##"<rect x="0" y="0" width="40" height="40" fill="#000" clip-path="url(#c)"/>"##,
            r##"<circle cx="20" cy="20" r="10"/>"##,
        );

        let geometry = svg_cut_geometry(&svg).expect("the clipped path imports");

        assert!(geometry.warnings.is_empty(), "{:?}", geometry.warnings);
        let subpath = &geometry.path.subpaths[0];
        let (min_x, min_y, max_x, max_y) = subpath_bounds(subpath);
        assert!((min_x - 10.0).abs() < 0.05, "{min_x}");
        assert!((max_x - 30.0).abs() < 0.05, "{max_x}");
        assert!((min_y - 10.0).abs() < 0.05, "{min_y}");
        assert!((max_y - 30.0).abs() < 0.05, "{max_y}");
        assert!(
            subpath.points.len() > 8,
            "the circle stays curved, got {} points",
            subpath.points.len()
        );
    }

    #[test]
    fn a_stroke_on_an_open_path_is_clipped() {
        let svg = clipped_svg(
            r##"<line x1="0" y1="20" x2="40" y2="20" stroke="#000" stroke-width="1" fill="none" clip-path="url(#c)"/>"##,
            r##"<rect x="10" y="10" width="20" height="20"/>"##,
        );

        let geometry = svg_cut_geometry(&svg).expect("the clipped stroke imports");

        assert!(geometry.warnings.is_empty(), "{:?}", geometry.warnings);
        assert_eq!(geometry.path.subpaths.len(), 1);
        let subpath = &geometry.path.subpaths[0];
        let (min_x, min_y, max_x, max_y) = subpath_bounds(subpath);
        assert!((min_x - 10.0).abs() < 0.01, "{min_x}");
        assert!((max_x - 30.0).abs() < 0.01, "{max_x}");
        assert!((min_y - 19.5).abs() < 0.01, "{min_y}");
        assert!((max_y - 20.5).abs() < 0.01, "{max_y}");
    }

    #[test]
    fn a_group_clip_applies_to_every_child() {
        let svg = clipped_svg(
            r##"<g clip-path="url(#c)"><rect x="0" y="0" width="40" height="40" fill="#000"/><rect x="20" y="20" width="20" height="20" fill="#000"/></g>"##,
            r##"<rect x="0" y="0" width="30" height="30"/>"##,
        );

        let geometry = svg_cut_geometry(&svg).expect("the group imports");

        assert!(geometry.warnings.is_empty(), "{:?}", geometry.warnings);
        assert_eq!(geometry.path_count, 2);
        for subpath in &geometry.path.subpaths {
            let (_, _, max_x, max_y) = subpath_bounds(subpath);
            assert!(max_x <= 30.01, "{max_x}");
            assert!(max_y <= 30.01, "{max_y}");
        }
    }

    #[test]
    fn a_clip_transform_moves_the_clip() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100"><defs><clipPath id="c" transform="translate(20 0)"><rect x="0" y="0" width="10" height="10"/></clipPath></defs><rect x="0" y="0" width="40" height="40" fill="#000" clip-path="url(#c)"/></svg>"##;

        let geometry = svg_cut_geometry(svg).expect("the clipped path imports");

        let (min_x, _, max_x, _) = subpath_bounds(&geometry.path.subpaths[0]);
        assert!((min_x - 20.0).abs() < 0.01, "{min_x}");
        assert!((max_x - 30.0).abs() < 0.01, "{max_x}");
    }

    #[test]
    fn a_clip_that_contains_the_artwork_keeps_its_curves() {
        let svg = clipped_svg(
            r##"<circle cx="20" cy="20" r="10" fill="#000" clip-path="url(#c)"/>"##,
            r##"<rect x="0" y="0" width="100" height="100"/>"##,
        );

        let geometry = svg_cut_geometry(&svg).expect("the clipped path imports");

        let subpath = &geometry.path.subpaths[0];
        assert!(
            subpath
                .points
                .iter()
                .any(|point| point.handle_out != point.pos),
            "an enclosing clip keeps the Bezier handles"
        );
    }

    #[test]
    fn a_clip_that_is_not_one_convex_shape_is_reported() {
        let svg = clipped_svg(
            r##"<rect x="0" y="0" width="40" height="40" fill="#000" clip-path="url(#c)"/>"##,
            r##"<rect x="0" y="0" width="10" height="10"/><rect x="20" y="0" width="10" height="10"/>"##,
        );

        let geometry = svg_cut_geometry(&svg).expect("the path still imports");

        assert!(
            geometry.warnings.contains(&SvgCutFeature::ClipPaths),
            "{:?}",
            geometry.warnings
        );
        let (_, _, max_x, max_y) = subpath_bounds(&geometry.path.subpaths[0]);
        assert!(
            (max_x - 40.0).abs() < 0.01,
            "geometry is left alone: {max_x}"
        );
        assert!((max_y - 40.0).abs() < 0.01, "{max_y}");
    }

    fn stroke_svg(element: &str) -> String {
        format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100">{element}</svg>"##
        )
    }

    #[test]
    fn a_stroke_only_line_cuts_the_band_the_artwork_shows() {
        let svg = stroke_svg(
            r##"<line x1="10" y1="50" x2="90" y2="50" stroke="#000" stroke-width="4" fill="none"/>"##,
        );

        let geometry = svg_cut_geometry(&svg).expect("the stroke imports");

        assert_eq!(geometry.path_count, 1);
        assert!(geometry.warnings.is_empty(), "{:?}", geometry.warnings);
        let subpath = &geometry.path.subpaths[0];
        assert!(subpath.closed, "a stroke becomes a closed band");
        let (min_x, min_y, max_x, max_y) = subpath_bounds(subpath);
        assert!((min_x - 10.0).abs() < 0.01, "{min_x}");
        assert!((max_x - 90.0).abs() < 0.01, "{max_x}");
        assert!((min_y - 48.0).abs() < 0.01, "{min_y}");
        assert!((max_y - 52.0).abs() < 0.01, "{max_y}");
    }

    #[test]
    fn a_round_cap_extends_the_stroke_past_its_end() {
        let svg = stroke_svg(
            r##"<line x1="10" y1="50" x2="90" y2="50" stroke="#000" stroke-width="4" stroke-linecap="round" fill="none"/>"##,
        );

        let geometry = svg_cut_geometry(&svg).expect("the stroke imports");

        let (min_x, _, max_x, _) = subpath_bounds(&geometry.path.subpaths[0]);
        assert!((min_x - 8.0).abs() < 0.05, "{min_x}");
        assert!((max_x - 92.0).abs() < 0.05, "{max_x}");
    }

    #[test]
    fn a_filled_path_is_cut_at_its_fill_even_with_a_wide_stroke() {
        let svg = stroke_svg(
            r##"<rect x="10" y="10" width="20" height="20" fill="#000" stroke="#000" stroke-width="10"/>"##,
        );

        let geometry = svg_cut_geometry(&svg).expect("the filled path imports");

        let (min_x, min_y, max_x, max_y) = subpath_bounds(&geometry.path.subpaths[0]);
        assert!((min_x - 10.0).abs() < 0.01, "{min_x}");
        assert!((min_y - 10.0).abs() < 0.01, "{min_y}");
        assert!((max_x - 30.0).abs() < 0.01, "{max_x}");
        assert!((max_y - 30.0).abs() < 0.01, "{max_y}");
    }

    #[test]
    fn a_zero_width_stroke_is_not_cut() {
        let svg = stroke_svg(
            r##"<line x1="10" y1="50" x2="90" y2="50" stroke="#000" stroke-width="0" fill="none"/>"##,
        );

        let geometry = svg_cut_geometry(&svg).expect("the file still imports");

        assert_eq!(geometry.path_count, 0);
        assert!(geometry.warnings.is_empty(), "{:?}", geometry.warnings);
    }

    #[test]
    fn a_dashed_stroke_is_cut_in_pieces() {
        let svg = stroke_svg(
            r##"<line x1="0" y1="10" x2="40" y2="10" stroke="#000" stroke-width="2" stroke-dasharray="4 4" fill="none"/>"##,
        );

        let geometry = svg_cut_geometry(&svg).expect("the dashed stroke imports");

        assert!(
            geometry.path.subpaths.len() > 2,
            "dashes cut as separate pieces, got {}",
            geometry.path.subpaths.len()
        );
        assert!(
            geometry.path.subpaths.iter().all(|subpath| subpath.closed),
            "every dash is a closed band"
        );
    }

    #[test]
    fn a_transformed_stroke_scales_with_its_element() {
        let svg = stroke_svg(
            r##"<line x1="0" y1="0" x2="10" y2="0" stroke="#000" stroke-width="1" transform="scale(2)" fill="none"/>"##,
        );

        let geometry = svg_cut_geometry(&svg).expect("the stroke imports");

        let (min_x, min_y, max_x, max_y) = subpath_bounds(&geometry.path.subpaths[0]);
        assert!((min_x - 0.0).abs() < 0.01, "{min_x}");
        assert!((max_x - 20.0).abs() < 0.01, "{max_x}");
        assert!((min_y + 1.0).abs() < 0.01, "{min_y}");
        assert!((max_y - 1.0).abs() < 0.01, "{max_y}");
    }

    #[test]
    fn a_symbol_instance_is_not_reported_as_clipped() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100"><defs><symbol id="s" viewBox="0 0 10 10"><rect x="0" y="0" width="10" height="10"/></symbol></defs><use href="#s" x="20" y="20" width="10" height="10"/></svg>"##;

        let geometry = svg_cut_geometry(svg).expect("the instance imports");

        assert_eq!(geometry.path_count, 1);
        assert!(geometry.warnings.is_empty(), "{:?}", geometry.warnings);
    }

    #[test]
    fn outlining_text_does_not_change_path_geometry() {
        let path_only = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" viewBox="0 0 100 100">
            <rect x="0" y="0" width="10" height="10" fill="#000"/>
        </svg>"##;
        let with_text = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" viewBox="0 0 100 100">
            <rect x="0" y="0" width="10" height="10" fill="#000"/>
            <text x="20" y="30" font-family="CutBearTestSans" font-size="12">B</text>
        </svg>"##;
        let path_only = svg_cut_geometry_with_test_font(path_only).expect("path imports");
        let with_text = svg_cut_geometry_with_test_font(with_text).expect("text outlines");

        assert_eq!(path_only.path_count, 1);
        assert_eq!(with_text.path_count, 2);
        assert_eq!(
            path_only.path.subpaths[0].points, with_text.path.subpaths[0].points,
            "the existing path keeps its exact anchors"
        );
    }
}

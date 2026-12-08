//! Cutter-specific direct-cut extraction from imported SVG artwork.
//!
//! Element and group transforms are baked into every point. Filled paths are
//! cut at their fill, while a stroke-only path is expanded into the band the
//! artwork actually shows, so both edges of the stroke are cut rather than a
//! single line down its middle. Text is outlined through the installed fonts,
//! and zero-opacity groups and fills are skipped. A clip path trims the
//! geometry under it, so the cut follows the visible artwork: any number of
//! contours, concave shapes, holes, and even-odd clip children are honoured,
//! and only a clip the cut cannot intersect, such as a nested one, is reported
//! instead of guessed at.
//! Missing fonts and unsupported features are reported once each.

use cutbear_core::{
    BooleanOp, ImportTimer, MAX_IMPORT_PATHS, MAX_IMPORT_POINTS, boolean, check_import_byte_len,
    check_import_path_points, import_path_limit_error, import_point_limit_error,
};
use editor_core::{Affine2D, AnchorPoint, ColorRgba8, VectorPath, VectorSubpath};
use resvg::{tiny_skia, usvg};

use crate::flatten::{Point, Polyline, flatten_path};

/// Flattening error for clipped geometry, in SVG user units.
const CLIP_TOLERANCE: f32 = 0.1;
/// Most points a clip region may have before it is left unapplied, because it
/// is intersected with the cut geometry as closed contours and a pathological
/// region would cost more than the cut is worth.
const MAX_CLIP_POINTS: usize = 1_024;

/// SVG features that direct cutting cannot apply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SvgCutFeature {
    /// Text had no usable font, so its glyphs could not be outlined.
    MissingTextFont,
    /// Group masks that blend or paint with partial alpha are ignored.
    Masks,
    /// An external stylesheet is not read, so shapes it alone styles may be
    /// cut without their styling.
    ExternalStyles,
    /// Group clip paths that cannot be intersected with the cut are ignored.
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
            Self::Masks => {
                "a mask that is not made of fully opaque shapes is ignored; unmasked geometry is cut"
            }
            Self::ExternalStyles => {
                "an external stylesheet is not read; shapes it alone styles may be cut unstyled"
            }
            Self::ClipPaths => {
                "a clip path that cannot be intersected with the cut is ignored; unclipped geometry is cut"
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
    /// outline, and geometry cut by a clip path becomes flattened contours,
    /// both of which are straight segments.
    pub path: VectorPath,
    /// Number of SVG path elements that contributed geometry.
    pub path_count: usize,
    /// Unsupported features found while extracting, each reported once.
    pub warnings: Vec<SvgCutFeature>,
    /// The visible geometry split by its solid fill colour, so a sign keeps
    /// its black and gold as editable layers instead of one silhouette. A
    /// gradient or pattern fill has no single colour and leaves its path out.
    pub colours: Vec<SvgColourPath>,
    /// Whether a visible path paints with a gradient, pattern, or partial
    /// opacity, so the artwork cannot be split into solid colour layers.
    pub has_non_solid_fill: bool,
}

/// One solid fill colour's share of an SVG's cut geometry.
#[derive(Clone, Debug, PartialEq)]
pub struct SvgColourPath {
    /// The fill colour the paths were painted with.
    pub color: ColorRgba8,
    /// Those paths' contours, with transforms baked in.
    pub path: VectorPath,
    /// How many SVG path elements contributed to this colour.
    pub path_count: usize,
}

/// Extracts direct-cut Bezier geometry from an imported SVG document.
///
/// Element and group transforms are baked into every point. A filled path is
/// cut at its fill, which defines the piece even when it also carries a
/// stroke. A stroke-only path is expanded to its visible band, because a
/// vinyl cutter follows the silhouette rather than the line down its middle.
/// Zero-opacity groups and fill or stroke styles are skipped. A mask made of
/// fully opaque shapes trims the cut like a clip path, rectangle included; a
/// mask that blends, changes opacity, or paints with a gradient cannot be
/// represented as cutter geometry and is reported, as are filters, text,
/// images, and a stylesheet the document only links to. The visible geometry is
/// still returned for the operator.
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
    svg_cut_geometry_limited(
        raw_svg,
        opts,
        missing_text_font,
        SvgCutBudget::import(),
        ImportTimer::new("SVG"),
    )
}

/// The extraction itself, with the caps and deadline it must respect.
///
/// The document is checked against the import byte limit before it is parsed,
/// every visited group re-checks the deadline, and geometry is counted as it is
/// collected, so a hostile file fails with a clear error instead of exhausting
/// memory.
fn svg_cut_geometry_limited(
    raw_svg: &str,
    opts: &usvg::Options<'_>,
    missing_text_font: bool,
    mut budget: SvgCutBudget,
    timer: ImportTimer,
) -> Result<SvgCutGeometry, String> {
    check_import_byte_len(raw_svg.len(), "SVG")?;
    let tree = usvg::Tree::from_str(raw_svg, opts).map_err(|e| format!("SVG parse error: {e}"))?;
    let mut geometry = SvgCutGeometry::default();
    if missing_text_font {
        note_svg_feature(&mut geometry, SvgCutFeature::MissingTextFont);
    }
    if has_external_stylesheet(raw_svg) {
        note_svg_feature(&mut geometry, SvgCutFeature::ExternalStyles);
    }
    collect_svg_group(tree.root(), &mut geometry, &[], &mut budget, &timer)?;
    Ok(geometry)
}

/// Running totals that stop one import from producing unbounded geometry.
///
/// A file can stay under the byte limit and still describe millions of cut
/// paths, so the collected contours and their points are counted as they are
/// added and refused before the next one is kept.
struct SvgCutBudget {
    max_paths: usize,
    max_points: usize,
    paths: usize,
    points: usize,
}

impl SvgCutBudget {
    fn import() -> Self {
        Self::new(MAX_IMPORT_PATHS, MAX_IMPORT_POINTS)
    }

    fn new(max_paths: usize, max_points: usize) -> Self {
        Self {
            max_paths,
            max_points,
            paths: 0,
            points: 0,
        }
    }

    fn add(&mut self, subpaths: &[VectorSubpath]) -> Result<(), String> {
        self.paths += subpaths.len();
        if self.paths > self.max_paths {
            return Err(import_path_limit_error("SVG"));
        }
        self.points += subpaths
            .iter()
            .map(|subpath| subpath.points.len())
            .sum::<usize>();
        if self.points > self.max_points {
            return Err(import_point_limit_error("SVG"));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SvgTextTag {
    Text,
    Tspan,
}

/// Whether the source points at a stylesheet the importer will not read: an
/// `<?xml-stylesheet?>` instruction, a `<link>` whose `rel` names a stylesheet,
/// or an `@import` inside a style block.
///
/// Resolving one would mean following a file or network reference out of an
/// untrusted document, and honouring it faithfully would need a CSS cascade
/// over the mark-up. Neither belongs in a local, offline import, so a document
/// that relies on one is reported instead of silently cut unstyled. Style
/// blocks inside the document are read by the parser and need no warning.
fn has_external_stylesheet(raw_svg: &str) -> bool {
    let lower = raw_svg.to_ascii_lowercase();
    lower.contains("xml-stylesheet") || links_a_stylesheet(&lower) || style_blocks_import(&lower)
}

/// Whether any `<link>` tag's `rel` token list names a stylesheet.
///
/// The value is split on whitespace, so `rel="alternate stylesheet"` and
/// `rel="preload stylesheet"` count as well as a bare `rel="stylesheet"`.
fn links_a_stylesheet(lower: &str) -> bool {
    let mut cursor = 0;
    while let Some(offset) = lower[cursor..].find("<link") {
        let start = cursor + offset;
        let Some(end) = find_tag_end(lower, start + "<link".len()) else {
            return false;
        };
        let tag = &lower[start + "<link".len()..end];
        let quoted = attribute_value(tag, "rel").is_some_and(|rel| {
            rel.split_ascii_whitespace()
                .any(|token| token == "stylesheet")
        });
        // An unquoted value cannot contain a space, so a bare stylesheet rel
        // is still recognised without the token split.
        if quoted || tag.contains("rel=stylesheet") {
            return true;
        }
        cursor = end;
    }
    false
}

/// Whether any `<style>` block's CSS contains an `@import` rule.
///
/// Only the text between `<style>` and its closing tag is searched, so artwork
/// text or an attribute value that merely mentions `@import` stays silent.
fn style_blocks_import(lower: &str) -> bool {
    let mut cursor = 0;
    while let Some(offset) = lower[cursor..].find("<style") {
        let start = cursor + offset;
        let Some(open_end) = find_tag_end(lower, start + "<style".len()) else {
            return false;
        };
        let body = &lower[open_end + 1..];
        let Some(close) = body.find("</style") else {
            return false;
        };
        if body[..close].contains("@import") {
            return true;
        }
        cursor = open_end + 1 + close;
    }
    false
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

/// The single solid colour a path is painted with, or `None` for a gradient,
/// pattern, or translucent paint, which cannot become a solid vinyl layer.
/// The caller still cuts such a path; `has_non_solid_fill` stops the artwork
/// from being split by colour.
fn solid_paint_colour(
    path: &usvg::Path,
    fill_visible: bool,
    stroke: Option<&usvg::Stroke>,
    out: &mut SvgCutGeometry,
) -> Option<ColorRgba8> {
    let paint = if fill_visible {
        path.fill().map(|fill| (fill.paint(), fill.opacity().get()))
    } else {
        stroke.map(|stroke| (stroke.paint(), stroke.opacity().get()))
    };
    let (paint, opacity) = paint?;
    if opacity < 0.999 {
        out.has_non_solid_fill = true;
        return None;
    }
    match paint {
        usvg::Paint::Color(color) => Some(ColorRgba8::from_rgba(
            color.red,
            color.green,
            color.blue,
            255,
        )),
        _ => {
            out.has_non_solid_fill = true;
            None
        }
    }
}

fn collect_svg_group(
    group: &usvg::Group,
    out: &mut SvgCutGeometry,
    clips: &[ClipRegion],
    budget: &mut SvgCutBudget,
    timer: &ImportTimer,
) -> Result<(), String> {
    timer.check()?;
    if group.opacity().get() <= 0.0 {
        return Ok(());
    }
    let mut clips: Vec<ClipRegion> = clips.to_vec();
    if let Some(clip) = group.clip_path() {
        match supported_clip_region(clip) {
            Some(region) => clips.push(region),
            None => note_svg_feature(out, SvgCutFeature::ClipPaths),
        }
    }
    if let Some(mask) = group.mask() {
        match supported_mask_regions(mask, group.abs_transform()) {
            Some(regions) => clips.extend(regions),
            None => note_svg_feature(out, SvgCutFeature::Masks),
        }
    }
    if !group.filters().is_empty() {
        note_svg_feature(out, SvgCutFeature::Filters);
    }
    for node in group.children() {
        match node {
            usvg::Node::Group(child) => collect_svg_group(child, out, &clips, budget, timer)?,
            usvg::Node::Path(path) => {
                let fill_visible = path.fill().is_some_and(|fill| fill.opacity().get() > 0.0);
                let stroke = path
                    .stroke()
                    .filter(|stroke| stroke.opacity().get() > 0.0 && stroke.width().get() > 0.0);
                if !path.is_visible() || (!fill_visible && stroke.is_none()) {
                    continue;
                }
                // Counted before the Bezier path is built, so a path that
                // alone exceeds the per-path ceiling never allocates.
                check_import_path_points(path.data().segments().count(), "SVG")?;
                let paint_colour = solid_paint_colour(path, fill_visible, stroke, out);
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
                    match clip_vector_path(&extracted, &clips) {
                        Some(clipped) => extracted = clipped,
                        None => note_svg_feature(out, SvgCutFeature::ClipPaths),
                    }
                }
                if extracted.subpaths.is_empty() {
                    continue;
                }
                budget.add(&extracted.subpaths)?;
                out.path_count += 1;
                out.path.subpaths.extend(extracted.subpaths.clone());
                if let Some(color) = paint_colour {
                    if let Some(entry) = out.colours.iter_mut().find(|entry| entry.color == color) {
                        entry.path.subpaths.extend(extracted.subpaths);
                        entry.path_count += 1;
                    } else {
                        out.colours.push(SvgColourPath {
                            color,
                            path: extracted,
                            path_count: 1,
                        });
                    }
                }
            }
            usvg::Node::Text(text) => {
                let before = out.path_count;
                collect_svg_group(text.flattened(), out, &clips, budget, timer)?;
                if out.path_count == before {
                    note_svg_feature(out, SvgCutFeature::MissingTextFont);
                }
            }
            usvg::Node::Image(_) => note_svg_feature(out, SvgCutFeature::Images),
        }
    }
    Ok(())
}

/// A clip region flattened to closed contours, in absolute SVG user units.
///
/// Several contours make a union and a contour wound against its parent cuts a
/// hole: a point is inside when the nonzero winding number of the contours is
/// not zero, the rule SVG fills and clips use.
#[derive(Clone, Debug, PartialEq)]
struct ClipRegion {
    contours: Vec<Vec<Point>>,
    /// Whether the region is one convex contour, which the half-plane clipper
    /// can apply without the Boolean's arrangement cost.
    convex: bool,
}

impl ClipRegion {
    /// The single convex contour, when the region is one convex shape such as
    /// an artboard rectangle or a rounded frame.
    fn convex_outline(&self) -> Option<&[Point]> {
        self.convex.then(|| self.contours[0].as_slice())
    }

    fn inside(&self, point: Point) -> bool {
        self.contours
            .iter()
            .map(|contour| winding_number(point, contour))
            .sum::<i32>()
            != 0
    }

    fn polylines(&self) -> Vec<Polyline> {
        self.contours
            .iter()
            .map(|points| Polyline {
                points: points.clone(),
                closed: true,
            })
            .collect()
    }
}

/// Nonzero winding number of one contour around a point.
fn winding_number(point: Point, contour: &[Point]) -> i32 {
    let mut winding = 0;
    for index in 0..contour.len() {
        let a = contour[index];
        let b = contour[(index + 1) % contour.len()];
        if a.y <= point.y {
            if b.y > point.y && cross(a, b, point) > 0.0 {
                winding += 1;
            }
        } else if b.y <= point.y && cross(a, b, point) < 0.0 {
            winding -= 1;
        }
    }
    winding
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

/// The clip as a region the cut can be trimmed onto, or `None` when it needs
/// more than the intersection can honour: a nested clip, or more points than
/// the region accepts. Several contours and concave shapes are fine.
fn supported_clip_region(clip: &usvg::ClipPath) -> Option<ClipRegion> {
    if clip.clip_path().is_some() {
        return None;
    }
    let mut contours = Vec::new();
    if !collect_clip_contours(clip.root(), clip.transform(), &mut contours) {
        return None;
    }
    region_from_contours(contours)
}

/// Wraps collected contours as a clip region, or `None` when there are none or
/// more points than the region accepts.
fn region_from_contours(mut contours: Vec<Vec<Point>>) -> Option<ClipRegion> {
    let points: usize = contours.iter().map(Vec::len).sum();
    if contours.is_empty() || points > MAX_CLIP_POINTS {
        return None;
    }
    let convex = if contours.len() == 1 {
        if signed_area(&contours[0]) < 0.0 {
            contours[0].reverse();
        }
        is_convex(&contours[0])
    } else {
        false
    };
    Some(ClipRegion { contours, convex })
}

/// A mask of fully opaque shapes shows exactly the geometry under those shapes,
/// so it trims the cut like a clip path. Returns the mask's shapes and its
/// rectangle as clip regions, or `None` when the mask needs blending the cut
/// cannot honour.
fn supported_mask_regions(
    mask: &usvg::Mask,
    element_transform: tiny_skia::Transform,
) -> Option<Vec<ClipRegion>> {
    if mask.mask().is_some() || !mask_is_opaque(mask.root(), mask.kind()) {
        return None;
    }
    let mut contours = Vec::new();
    if !collect_clip_contours(mask.root(), element_transform, &mut contours) {
        return None;
    }
    let shapes = region_from_contours(contours)?;
    let rect = mask.rect();
    let corners = [
        Point::new(rect.left(), rect.top()),
        Point::new(rect.right(), rect.top()),
        Point::new(rect.right(), rect.bottom()),
        Point::new(rect.left(), rect.bottom()),
    ]
    .map(|corner| transformed_point(element_transform, corner));
    let rectangle = region_from_contours(vec![corners.to_vec()])?;
    Some(vec![shapes, rectangle])
}

/// Whether a mask paints opaquely everywhere, so what it shows can be treated
/// as a region rather than a blend. The mask's own transform is applied by the
/// caller, because `usvg` leaves it off the content it builds.
fn mask_is_opaque(group: &usvg::Group, kind: usvg::MaskType) -> bool {
    group.opacity().get() >= 1.0
        && group.filters().is_empty()
        && group.clip_path().is_none()
        && group.mask().is_none()
        && group.blend_mode() == usvg::BlendMode::Normal
        && group.children().iter().all(|node| match node {
            usvg::Node::Group(child) => mask_is_opaque(child, kind),
            usvg::Node::Path(path) => mask_path_is_opaque(path, kind),
            _ => false,
        })
}

fn mask_path_is_opaque(path: &usvg::Path, kind: usvg::MaskType) -> bool {
    let stroked = path
        .stroke()
        .is_some_and(|stroke| stroke.opacity().get() > 0.0 && stroke.width().get() > 0.0);
    if stroked {
        return false;
    }
    let Some(fill) = path.fill() else {
        return false;
    };
    if fill.opacity().get() < 1.0 {
        return false;
    }
    match (kind, fill.paint()) {
        // A luminance mask shows what is white; an alpha mask shows any opaque
        // colour and only its alpha matters.
        (usvg::MaskType::Luminance, usvg::Paint::Color(color)) => {
            color.red == 255 && color.green == 255 && color.blue == 255
        }
        (usvg::MaskType::Alpha, usvg::Paint::Color(_)) => true,
        _ => false,
    }
}

fn transformed_point(transform: tiny_skia::Transform, point: Point) -> Point {
    Point::new(
        transform.sx * point.x + transform.kx * point.y + transform.tx,
        transform.ky * point.x + transform.sy * point.y + transform.ty,
    )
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

/// Collects every closed contour of a clip path, with the clip's own transform
/// applied; `usvg` leaves that transform off the children it builds. A child
/// filled with the even-odd rule has its contours folded to the same region
/// under the nonzero rule the cut uses. Returns `false` when a child's
/// even-odd region cannot be folded, so the whole clip is reported instead of
/// cut by an approximation.
fn collect_clip_contours(
    group: &usvg::Group,
    clip_transform: tiny_skia::Transform,
    out: &mut Vec<Vec<Point>>,
) -> bool {
    for node in group.children() {
        match node {
            usvg::Node::Group(child) => {
                if !collect_clip_contours(child, clip_transform, out) {
                    return false;
                }
            }
            usvg::Node::Path(path) => {
                let transformed = svg_path_to_vector_path(path.data(), path.abs_transform(), true);
                let transform = Affine2D {
                    sx: clip_transform.sx,
                    kx: clip_transform.kx,
                    ky: clip_transform.ky,
                    sy: clip_transform.sy,
                    tx: clip_transform.tx,
                    ty: clip_transform.ty,
                };
                let mut contours: Vec<Vec<Point>> =
                    flatten_path(&transformed, transform, CLIP_TOLERANCE)
                        .into_iter()
                        .filter(|polyline| polyline.closed && polyline.points.len() >= 3)
                        .map(|polyline| polyline.points)
                        .collect();
                let even_odd = path
                    .fill()
                    .is_some_and(|fill| fill.rule() == usvg::FillRule::EvenOdd);
                if even_odd {
                    match even_odd_contours(&contours) {
                        Some(folded) => contours = folded,
                        None => return false,
                    }
                }
                out.extend(contours);
            }
            _ => {}
        }
    }
    true
}

/// Folds contours filled by the even-odd rule into the same region under the
/// nonzero rule: even-odd fills a point covered an odd number of times, which
/// is what exclusive-oring the contours in turn produces. Returns `None` when
/// the Boolean cannot combine them.
fn even_odd_contours(contours: &[Vec<Point>]) -> Option<Vec<Vec<Point>>> {
    if contours.len() < 2 {
        return Some(contours.to_vec());
    }
    let mut folded = vec![Polyline {
        points: contours[0].clone(),
        closed: true,
    }];
    for contour in &contours[1..] {
        let result = boolean(
            BooleanOp::Exclude,
            &folded,
            &[Polyline {
                points: contour.clone(),
                closed: true,
            }],
        );
        if !result.warnings.is_empty() {
            return None;
        }
        folded = result.polylines;
    }
    Some(
        folded
            .into_iter()
            .filter(|polyline| polyline.points.len() >= 3)
            .map(|polyline| polyline.points)
            .collect(),
    )
}

/// Cross product of `b - a` and `c - b`; positive turns left.
fn cross(a: Point, b: Point, c: Point) -> f32 {
    (b.x - a.x) * (c.y - b.y) - (b.y - a.y) * (c.x - b.x)
}

/// Trims one path onto every clip region in turn, which is their intersection.
///
/// A path that already lies inside a region keeps its Bezier curves. A path a
/// convex region cuts is trimmed with the half-plane clipper, which stays
/// linear in the point count and cannot refuse; a concave or multi-contour
/// region is intersected as closed contours through the workspace Boolean,
/// because a cut follows straight segments anyway. Open strokes are split at
/// the region's edges instead. Returns `None` when a region cannot be
/// intersected, so the caller reports it and cuts the untrimmed geometry
/// rather than a guess.
fn clip_vector_path(path: &VectorPath, clips: &[ClipRegion]) -> Option<VectorPath> {
    let mut polylines = flatten_path(path, Affine2D::IDENTITY, CLIP_TOLERANCE);
    let mut trimmed = false;
    for clip in clips {
        if polylines
            .iter()
            .flat_map(|polyline| &polyline.points)
            .all(|point| clip.inside(*point))
        {
            continue;
        }
        trimmed = true;
        let mut closed = Vec::new();
        let mut open = Vec::new();
        for polyline in polylines {
            if polyline.closed {
                closed.push(polyline);
            } else {
                open.push(polyline);
            }
        }
        if !closed.is_empty() {
            closed = match clip.convex_outline() {
                Some(outline) => closed
                    .iter()
                    .map(|polyline| Polyline {
                        points: clip_convex(&polyline.points, outline),
                        closed: true,
                    })
                    .filter(|polyline| polyline.points.len() >= 3)
                    .collect(),
                None => {
                    let intersected = boolean(BooleanOp::Intersect, &closed, &clip.polylines());
                    if !intersected.warnings.is_empty() {
                        return None;
                    }
                    intersected.polylines
                }
            };
        }
        polylines = closed.into_iter().chain(clip_open(&open, clip)).collect();
        if polylines.is_empty() {
            break;
        }
    }
    if trimmed {
        Some(polylines_to_vector_path(polylines))
    } else {
        Some(path.clone())
    }
}

fn polylines_to_vector_path(polylines: Vec<Polyline>) -> VectorPath {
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

/// Sutherland-Hodgman: keeps the part of a filled contour inside a convex
/// region, closing it along the region's edges. Every edge is tested against
/// each region edge once, so the cost is linear in both point counts.
fn clip_convex(contour: &[Point], region: &[Point]) -> Vec<Point> {
    let mut output = contour.to_vec();
    for index in 0..region.len() {
        output = clip_half_plane(&output, region[index], region[(index + 1) % region.len()]);
        if output.is_empty() {
            break;
        }
    }
    output
}

fn clip_half_plane(input: &[Point], from: Point, to: Point) -> Vec<Point> {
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

/// Keeps the stretches of open polylines that lie inside the region, which is
/// how a stroke's centre line is cut when its outline is unavailable.
fn clip_open(polylines: &[Polyline], clip: &ClipRegion) -> Vec<Polyline> {
    let mut runs = Vec::new();
    for polyline in polylines {
        let mut run: Vec<Point> = Vec::new();
        for pair in polyline.points.windows(2) {
            for (start, end) in clip_segment(pair[0], pair[1], clip) {
                if run.last().is_some_and(|last: &Point| last.approx_eq(start)) {
                    run.push(end);
                } else {
                    if run.len() >= 2 {
                        runs.push(Polyline {
                            points: std::mem::take(&mut run),
                            closed: false,
                        });
                    } else {
                        run.clear();
                    }
                    run = vec![start, end];
                }
            }
        }
        if run.len() >= 2 {
            runs.push(Polyline {
                points: run,
                closed: false,
            });
        }
    }
    runs
}

/// The parts of one straight segment inside the region, split at every crossing
/// of the region's edges.
fn clip_segment(a: Point, b: Point, clip: &ClipRegion) -> Vec<(Point, Point)> {
    let d = Point::new(b.x - a.x, b.y - a.y);
    let mut cuts = vec![0.0f32, 1.0];
    for contour in &clip.contours {
        for index in 0..contour.len() {
            let from = contour[index];
            let to = contour[(index + 1) % contour.len()];
            if let Some(t) = segment_hit(a, b, from, to) {
                cuts.push(t);
            }
        }
    }
    cuts.sort_by(f32::total_cmp);
    cuts.dedup_by(|first, second| (*first - *second).abs() < 1.0e-5);
    let mut pieces = Vec::new();
    for window in cuts.windows(2) {
        let (start, end) = (window[0], window[1]);
        if end - start <= 1.0e-5 {
            continue;
        }
        let middle = (start + end) * 0.5;
        let point = Point::new(a.x + d.x * middle, a.y + d.y * middle);
        if clip.inside(point) {
            pieces.push((
                Point::new(a.x + d.x * start, a.y + d.y * start),
                Point::new(a.x + d.x * end, a.y + d.y * end),
            ));
        }
    }
    pieces
}

/// Where segment `a`-`b` crosses segment `from`-`to`, as a fraction along
/// `a`-`b`, when the crossing lies in both segments.
fn segment_hit(a: Point, b: Point, from: Point, to: Point) -> Option<f32> {
    let r = Point::new(b.x - a.x, b.y - a.y);
    let s = Point::new(to.x - from.x, to.y - from.y);
    let denominator = r.x * s.y - r.y * s.x;
    if denominator.abs() < 1.0e-9 {
        return None;
    }
    let offset = Point::new(from.x - a.x, from.y - a.y);
    let t = (offset.x * s.y - offset.y * s.x) / denominator;
    let u = (offset.x * r.y - offset.y * r.x) / denominator;
    if (0.0..=1.0).contains(&t) && (0.0..=1.0).contains(&u) {
        Some(t.clamp(0.0, 1.0))
    } else {
        None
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_two_colour_svg_keeps_a_path_per_fill() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100">
            <g fill="#050505"><rect x="0" y="0" width="10" height="10"/></g>
            <rect x="20" y="0" width="10" height="10" fill="#E6A900"/>
        </svg>"##;

        let geometry = svg_cut_geometry(svg).expect("the sign imports");

        assert!(!geometry.has_non_solid_fill);
        assert_eq!(geometry.colours.len(), 2, "{:?}", geometry.colours);
        assert_eq!(geometry.path.subpaths.len(), 2, "the cut is unchanged");
        assert_eq!(geometry.colours[0].color.r, 5);
        assert_eq!(geometry.colours[0].path_count, 1);
        assert_eq!(geometry.colours[1].color.g, 169);
        assert_eq!(geometry.colours[1].path_count, 1);
    }

    #[test]
    fn a_gradient_svg_is_not_split_by_colour() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100">
            <defs><linearGradient id="g"><stop stop-color="#050505"/><stop offset="1" stop-color="#E6A900"/></linearGradient></defs>
            <rect x="0" y="0" width="10" height="10" fill="url(#g)"/>
        </svg>"##;

        let geometry = svg_cut_geometry(svg).expect("the gradient imports");

        assert!(
            geometry.has_non_solid_fill,
            "a gradient has no single colour"
        );
        assert!(geometry.colours.is_empty());
        assert_eq!(geometry.path.subpaths.len(), 1, "the cut is unchanged");
    }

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

    fn overall_bounds(path: &VectorPath) -> (f32, f32, f32, f32) {
        let mut bounds = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for subpath in &path.subpaths {
            let (min_x, min_y, max_x, max_y) = subpath_bounds(subpath);
            bounds.0 = bounds.0.min(min_x);
            bounds.1 = bounds.1.min(min_y);
            bounds.2 = bounds.2.max(max_x);
            bounds.3 = bounds.3.max(max_y);
        }
        bounds
    }

    fn subpath_area(subpath: &VectorSubpath) -> f32 {
        let points: Vec<[f32; 2]> = subpath.points.iter().map(|point| point.pos).collect();
        let mut area = 0.0;
        for index in 0..points.len() {
            let next = points[(index + 1) % points.len()];
            area += points[index][0] * next[1] - next[0] * points[index][1];
        }
        area * 0.5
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
    fn a_complex_path_crossing_its_artboard_clip_is_still_clipped() {
        // A traced bitmap flattens to one long contour like this: thousands of
        // points, much of the drawing outside the artboard.
        let mut path = String::from("M");
        for index in 0..2_000 {
            let angle = index as f32 * std::f32::consts::TAU / 2_000.0;
            let radius = 90.0 + 25.0 * (7.0 * angle).sin();
            let x = 50.0 + radius * angle.cos();
            let y = 50.0 + radius * angle.sin();
            if index > 0 {
                path.push(' ');
            }
            path.push_str(&format!("{x:.3} {y:.3}"));
            if index + 1 < 2_000 {
                path.push_str(" L");
            }
        }
        path.push_str(" Z");
        let svg = clipped_svg(
            &format!(r##"<path d="{path}" fill="#000" clip-path="url(#c)"/>"##),
            r##"<rect x="0" y="0" width="60" height="100"/>"##,
        );

        let geometry = svg_cut_geometry(&svg).expect("the clipped path imports");

        assert!(geometry.warnings.is_empty(), "{:?}", geometry.warnings);
        let (min_x, min_y, max_x, max_y) = overall_bounds(&geometry.path);
        assert!(min_x >= -0.01, "{min_x}");
        assert!(min_y >= -0.01, "{min_y}");
        assert!(max_x <= 60.01, "{max_x}");
        assert!(max_y <= 100.01, "{max_y}");
    }

    #[test]
    fn a_clip_with_several_contours_keeps_only_the_covered_parts() {
        let svg = clipped_svg(
            r##"<rect x="0" y="0" width="40" height="40" fill="#000" clip-path="url(#c)"/>"##,
            r##"<rect x="0" y="0" width="10" height="10"/><rect x="20" y="0" width="10" height="10"/>"##,
        );

        let geometry = svg_cut_geometry(&svg).expect("the clipped path imports");

        assert!(geometry.warnings.is_empty(), "{:?}", geometry.warnings);
        assert_eq!(geometry.path.subpaths.len(), 2);
        let area: f32 = geometry.path.subpaths.iter().map(subpath_area).sum();
        assert!((area.abs() - 200.0).abs() < 1.0, "{area}");
        let (min_x, _, max_x, max_y) = overall_bounds(&geometry.path);
        assert!((min_x - 0.0).abs() < 0.01, "{min_x}");
        assert!((max_x - 30.0).abs() < 0.01, "{max_x}");
        assert!((max_y - 10.0).abs() < 0.01, "{max_y}");
    }

    #[test]
    fn a_concave_clip_keeps_its_notch() {
        let svg = clipped_svg(
            r##"<rect x="0" y="0" width="40" height="40" fill="#000" clip-path="url(#c)"/>"##,
            r##"<path d="M0 0 H30 V10 H10 V30 H0 Z"/>"##,
        );

        let geometry = svg_cut_geometry(&svg).expect("the clipped path imports");

        assert!(geometry.warnings.is_empty(), "{:?}", geometry.warnings);
        let area: f32 = geometry.path.subpaths.iter().map(subpath_area).sum();
        assert!(
            (area.abs() - 500.0).abs() < 1.0,
            "the notch is removed: {area}"
        );
        let (min_x, min_y, max_x, max_y) = overall_bounds(&geometry.path);
        assert!((min_x - 0.0).abs() < 0.01, "{min_x}");
        assert!((min_y - 0.0).abs() < 0.01, "{min_y}");
        assert!((max_x - 30.0).abs() < 0.01, "{max_x}");
        assert!((max_y - 30.0).abs() < 0.01, "{max_y}");
    }

    #[test]
    fn an_even_odd_clip_cuts_a_counter_through_the_fill() {
        // Both subpaths are wound the same way, so the nonzero rule would cut
        // a solid square; the even-odd rule cuts the counter out of it.
        let svg = clipped_svg(
            r##"<rect x="0" y="0" width="40" height="40" fill="#000" clip-path="url(#c)"/>"##,
            r##"<path clip-rule="evenodd" d="M0 0 H40 V40 H0 Z M10 10 H30 V30 H10 Z"/>"##,
        );

        let geometry = svg_cut_geometry(&svg).expect("the clipped path imports");

        assert!(geometry.warnings.is_empty(), "{:?}", geometry.warnings);
        assert_eq!(geometry.path.subpaths.len(), 2);
        let area: f32 = geometry.path.subpaths.iter().map(subpath_area).sum();
        assert!((area.abs() - 1_200.0).abs() < 1.0, "{area}");
    }

    #[test]
    fn an_even_odd_clip_set_in_style_cuts_the_same_counter() {
        let svg = clipped_svg(
            r##"<rect x="0" y="0" width="40" height="40" fill="#000" clip-path="url(#c)"/>"##,
            r##"<path style="clip-rule:evenodd" d="M0 0 H40 V40 H0 Z M10 10 H30 V30 H10 Z"/>"##,
        );

        let geometry = svg_cut_geometry(&svg).expect("the clipped path imports");

        assert!(geometry.warnings.is_empty(), "{:?}", geometry.warnings);
        let area: f32 = geometry.path.subpaths.iter().map(subpath_area).sum();
        assert!((area.abs() - 1_200.0).abs() < 1.0, "{area}");
    }

    #[test]
    fn a_clip_with_the_default_rule_stays_solid() {
        let svg = clipped_svg(
            r##"<rect x="0" y="0" width="40" height="40" fill="#000" clip-path="url(#c)"/>"##,
            r##"<path d="M0 0 H40 V40 H0 Z M10 10 H30 V30 H10 Z"/>"##,
        );

        let geometry = svg_cut_geometry(&svg).expect("the clipped path imports");

        assert!(geometry.warnings.is_empty(), "{:?}", geometry.warnings);
        assert_eq!(geometry.path.subpaths.len(), 1);
        let area: f32 = geometry.path.subpaths.iter().map(subpath_area).sum();
        assert!((area.abs() - 1_600.0).abs() < 1.0, "{area}");
    }

    #[test]
    fn an_even_odd_clip_removes_where_two_shapes_overlap() {
        let svg = clipped_svg(
            r##"<rect x="0" y="0" width="70" height="40" fill="#000" clip-path="url(#c)"/>"##,
            r##"<path clip-rule="evenodd" d="M0 0 H40 V40 H0 Z M20 0 H60 V40 H20 Z"/>"##,
        );

        let geometry = svg_cut_geometry(&svg).expect("the clipped path imports");

        assert!(geometry.warnings.is_empty(), "{:?}", geometry.warnings);
        assert_eq!(geometry.path.subpaths.len(), 2, "the overlap is removed");
        let area: f32 = geometry.path.subpaths.iter().map(subpath_area).sum();
        assert!((area.abs() - 1_600.0).abs() < 1.0, "{area}");
    }

    #[test]
    fn a_clip_contour_wound_the_other_way_cuts_a_hole() {
        let svg = clipped_svg(
            r##"<rect x="0" y="0" width="40" height="40" fill="#000" clip-path="url(#c)"/>"##,
            r##"<path d="M0 0 H40 V40 H0 Z"/><path d="M10 10 V30 H30 V10 Z"/>"##,
        );

        let geometry = svg_cut_geometry(&svg).expect("the clipped path imports");

        assert!(geometry.warnings.is_empty(), "{:?}", geometry.warnings);
        assert_eq!(
            geometry.path.subpaths.len(),
            2,
            "the hole is its own contour"
        );
        let area: f32 = geometry.path.subpaths.iter().map(subpath_area).sum();
        assert!((area.abs() - 1_200.0).abs() < 1.0, "{area}");
    }

    #[test]
    fn a_clip_that_misses_the_artwork_drops_it() {
        let svg = clipped_svg(
            r##"<rect x="50" y="50" width="10" height="10" fill="#000" clip-path="url(#c)"/>"##,
            r##"<rect x="0" y="0" width="10" height="10"/>"##,
        );

        let geometry = svg_cut_geometry(&svg).expect("the path imports");

        assert_eq!(geometry.path_count, 0);
        assert!(geometry.path.subpaths.is_empty());
        assert!(geometry.warnings.is_empty(), "{:?}", geometry.warnings);
    }

    #[test]
    fn a_clip_with_too_much_geometry_is_reported() {
        let mut clip = String::new();
        for index in 0..400 {
            let x = (index % 20) * 5;
            let y = (index / 20) * 5;
            clip.push_str(&format!(
                r##"<rect x="{x}" y="{y}" width="2" height="2"/>"##
            ));
        }
        let svg = clipped_svg(
            r##"<rect x="0" y="0" width="40" height="40" fill="#000" clip-path="url(#c)"/>"##,
            &clip,
        );

        let geometry = svg_cut_geometry(&svg).expect("the path still imports");

        assert!(
            geometry.warnings.contains(&SvgCutFeature::ClipPaths),
            "{:?}",
            geometry.warnings
        );
        let (_, _, max_x, max_y) = overall_bounds(&geometry.path);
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

    /// Imports with a chosen budget, so the ceilings are reachable in a test.
    fn limited(
        raw_svg: &str,
        max_paths: usize,
        max_points: usize,
    ) -> Result<SvgCutGeometry, String> {
        svg_cut_geometry_limited(
            raw_svg,
            &usvg::Options::default(),
            false,
            SvgCutBudget::new(max_paths, max_points),
            ImportTimer::new("SVG"),
        )
    }

    #[test]
    fn an_svg_over_the_path_ceiling_is_refused() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><rect width="5" height="5" fill="#000"/><rect x="5" y="5" width="5" height="5" fill="#000"/></svg>"##;
        let paths = limited(svg, 100, 100_000)
            .expect("the control import succeeds")
            .path
            .subpaths
            .len();
        assert!(paths >= 2, "{paths}");

        let error = limited(svg, paths - 1, 100_000).expect_err("one path is over the ceiling");

        assert!(error.contains("path import limit"), "{error}");
        assert!(limited(svg, paths, 100_000).is_ok());
    }

    #[test]
    fn an_svg_over_the_total_point_ceiling_is_refused() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><rect width="5" height="5" fill="#000"/></svg>"##;
        let points: usize = limited(svg, 100, 100_000)
            .expect("the control import succeeds")
            .path
            .subpaths
            .iter()
            .map(|subpath| subpath.points.len())
            .sum();
        assert!(points >= 4, "{points}");

        let error = limited(svg, 100, points - 1).expect_err("the path is over the ceiling");

        assert!(error.contains("point import limit"), "{error}");
        assert!(limited(svg, 100, points).is_ok());
    }

    #[test]
    fn an_svg_past_its_deadline_is_refused() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><rect width="5" height="5" fill="#000"/></svg>"##;

        let error = svg_cut_geometry_limited(
            svg,
            &usvg::Options::default(),
            false,
            SvgCutBudget::import(),
            ImportTimer::with_timeout("SVG", std::time::Duration::ZERO),
        )
        .expect_err("the deadline has already passed");

        assert!(error.contains("longer than"), "{error}");
    }

    #[test]
    fn an_oversized_svg_is_refused_before_it_is_parsed() {
        let raw = " ".repeat(cutbear_core::MAX_IMPORT_BYTES as usize + 1);

        let error = svg_cut_geometry(&raw).expect_err("the document is above the import limit");

        assert!(error.contains("import limit"), "{error}");
    }

    const FUZZ_CORPUS: &[&str] = &[
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20"><path d="M0 0 L10 0 L10 10 Z" fill="#000"/></svg>"##,
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20"><defs><clipPath id="c"><rect x="5" y="5" width="10" height="10"/></clipPath></defs><path d="M0 0 H20 V20 H0 Z" fill="#000" clip-path="url(#c)"/>"##,
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20"><line x1="0" y1="10" x2="20" y2="10" stroke="#000" stroke-width="3" fill="none"/></svg>"##,
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20"><defs><mask id="m"><rect width="10" height="10" fill="#fff"/></mask></defs><rect width="20" height="20" fill="#000" mask="url(#m)"/></svg>"##,
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20"><style>.a { fill: #000; }</style><path class="a" d="M0 0 L20 0 L20 20 Z"/></svg>"##,
        r##"<svg xmlns="http://www.w3.org/2000/svg"><path d="M0 0 L"##,
        r##"<svg"##,
        "",
    ];

    const FUZZ_SPLICES: &[&str] = &[
        r##"<use href="#a"/>"##,
        r##"<g transform="scale(0)">"##,
        "</svg>",
        r##"<style>@import url(x)</style>"##,
        r##"<path d="M0 0 L1e38 1e38"/>"##,
        r##"<mask id="m"><rect fill="url(#g)"/></mask>"##,
        "\u{0}",
    ];

    /// A well-formed document with a random number of odd shapes.
    fn generated_svg(state: &mut u64) -> String {
        let mut body = String::new();
        for _ in 0..next_random(state) % 6 {
            match next_random(state) % 3 {
                0 => {
                    let x = next_random(state) % 200;
                    body.push_str(&format!(
                        r##"<rect x="{x}" y="0" width="30" height="30" fill="#000"/>"##
                    ));
                }
                1 => {
                    let width = next_random(state) % 20;
                    body.push_str(&format!(
                        r##"<line x1="0" y1="10" x2="40" y2="10" stroke="#000" stroke-width="{width}" fill="none"/>"##
                    ));
                }
                _ => {
                    let mut path = String::from("M0 0");
                    for _ in 0..next_random(state) % 40 {
                        let x = (next_random(state) % 200) as i64 - 100;
                        let y = (next_random(state) % 200) as i64 - 100;
                        path.push_str(&format!(" L{x} {y}"));
                    }
                    path.push_str(" Z");
                    body.push_str(&format!(r##"<path d="{path}" fill="#000"/>"##));
                }
            }
        }
        format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="200">{body}</svg>"##
        )
    }

    /// xorshift64*, so a failing case is reproducible from its seed.
    fn next_random(state: &mut u64) -> u64 {
        let mut value = *state;
        value ^= value >> 12;
        value ^= value << 25;
        value ^= value >> 27;
        *state = value;
        value.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn mutate(seed: &str, state: &mut u64) -> Vec<u8> {
        let mut bytes = seed.as_bytes().to_vec();
        if bytes.is_empty() {
            bytes.extend_from_slice(b"<svg/>");
        }
        for _ in 0..1 + (next_random(state) % 8) {
            match next_random(state) % 4 {
                0 => {
                    let index = (next_random(state) as usize) % bytes.len();
                    bytes[index] = (next_random(state) & 0xff) as u8;
                }
                1 => {
                    let index = (next_random(state) as usize) % bytes.len();
                    bytes.truncate(index.max(1));
                }
                2 => {
                    let splice = FUZZ_SPLICES[(next_random(state) as usize) % FUZZ_SPLICES.len()];
                    let index = (next_random(state) as usize) % (bytes.len() + 1);
                    let tail = bytes.split_off(index);
                    bytes.extend_from_slice(splice.as_bytes());
                    bytes.extend_from_slice(&tail);
                }
                _ => {
                    let index = (next_random(state) as usize) % bytes.len();
                    let length = 1 + (next_random(state) as usize) % 32;
                    let end = (index + length).min(bytes.len());
                    let copy = bytes[index..end].to_vec();
                    bytes.extend_from_slice(&copy);
                }
            }
        }
        bytes
    }

    #[test]
    fn mutated_svg_documents_never_panic_and_stay_within_the_caps() {
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut refused = 0usize;
        for _ in 0..1_000 {
            let seed = FUZZ_CORPUS[(next_random(&mut state) as usize) % FUZZ_CORPUS.len()];
            let text = String::from_utf8_lossy(&mutate(seed, &mut state)).into_owned();
            let started = std::time::Instant::now();
            match svg_cut_geometry_with_test_font(&text) {
                Ok(geometry) => {
                    assert!(geometry.path.subpaths.len() <= MAX_IMPORT_PATHS);
                    let points: usize = geometry
                        .path
                        .subpaths
                        .iter()
                        .map(|subpath| subpath.points.len())
                        .sum();
                    assert!(points <= MAX_IMPORT_POINTS);
                }
                Err(error) => {
                    refused += 1;
                    assert!(!error.is_empty());
                }
            }
            assert!(
                started.elapsed() < std::time::Duration::from_secs(5),
                "one import must stay bounded"
            );
        }
        assert!(refused > 0, "corrupted documents must be refused");
    }

    #[test]
    fn generated_svg_documents_import_within_the_caps() {
        let mut state = 0x2545_f491_4f6c_dd1d_u64;
        let mut accepted = 0usize;
        for _ in 0..300 {
            let svg = generated_svg(&mut state);
            let started = std::time::Instant::now();
            match svg_cut_geometry_with_test_font(&svg) {
                Ok(geometry) => {
                    accepted += 1;
                    assert!(geometry.path.subpaths.len() <= MAX_IMPORT_PATHS);
                    let points: usize = geometry
                        .path
                        .subpaths
                        .iter()
                        .map(|subpath| subpath.points.len())
                        .sum();
                    assert!(points <= MAX_IMPORT_POINTS);
                }
                Err(error) => assert!(!error.is_empty()),
            }
            assert!(
                started.elapsed() < std::time::Duration::from_secs(5),
                "one import must stay bounded"
            );
        }
        assert!(accepted > 0, "generated documents must import");
    }

    #[test]
    fn hostile_svg_documents_are_stopped_by_the_caps() {
        let mut path = String::from("M0 0");
        for index in 0..300_000 {
            path.push_str(&format!(" L{} {}", index % 1_000, index / 1_000));
        }
        let svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="1000" height="1000"><path d="{path}" fill="#000"/></svg>"##
        );
        let error = svg_cut_geometry_with_test_font(&svg)
            .expect_err("one path is over the per-path ceiling");
        assert!(error.contains("point per path import limit"), "{error}");

        let mut path = String::new();
        for index in 0..60_000 {
            path.push_str(&format!("M{} 0 h1 v1 h-1 Z", index % 1_000));
        }
        let svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="1000" height="1000"><path d="{path}" fill="#000"/></svg>"##
        );
        let error =
            svg_cut_geometry_with_test_font(&svg).expect_err("the contours are over the ceiling");
        assert!(error.contains("path import limit"), "{error}");

        // Deep nesting and a self-referencing instance stay finite.
        let nested = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20">{}<rect width="20" height="20" fill="#000"/>{}<use href="#a" id="a"/></svg>"##,
            "<g>".repeat(200),
            "</g>".repeat(200)
        );
        let started = std::time::Instant::now();
        let geometry = svg_cut_geometry_with_test_font(&nested).expect("the drawing still imports");
        assert!(!geometry.path.subpaths.is_empty());
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }

    fn masked_svg(mask: &str, element: &str) -> String {
        format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100"><defs>{mask}</defs>{element}</svg>"##
        )
    }

    #[test]
    fn a_mask_of_opaque_white_shapes_trims_the_cut() {
        let svg = masked_svg(
            r##"<mask id="m"><rect x="10" y="10" width="20" height="20" fill="#fff"/></mask>"##,
            r##"<rect x="0" y="0" width="40" height="40" fill="#000" mask="url(#m)"/>"##,
        );

        let geometry = svg_cut_geometry(&svg).expect("the masked path imports");

        assert!(geometry.warnings.is_empty(), "{:?}", geometry.warnings);
        let (min_x, min_y, max_x, max_y) = overall_bounds(&geometry.path);
        assert!((min_x - 10.0).abs() < 0.01, "{min_x}");
        assert!((min_y - 10.0).abs() < 0.01, "{min_y}");
        assert!((max_x - 30.0).abs() < 0.01, "{max_x}");
        assert!((max_y - 30.0).abs() < 0.01, "{max_y}");
    }

    #[test]
    fn a_mask_rectangle_limits_the_cut() {
        // `maskUnits` defaults to the object bounding box, so half the 40 x 40
        // element is 20 x 20 at its origin, however far the mask shapes reach.
        let svg = masked_svg(
            r##"<mask id="m" x="0" y="0" width="0.5" height="0.5"><rect x="0" y="0" width="40" height="40" fill="#fff"/></mask>"##,
            r##"<rect x="0" y="0" width="40" height="40" fill="#000" mask="url(#m)"/>"##,
        );

        let geometry = svg_cut_geometry(&svg).expect("the masked path imports");

        assert!(geometry.warnings.is_empty(), "{:?}", geometry.warnings);
        let (min_x, min_y, max_x, max_y) = overall_bounds(&geometry.path);
        assert!((min_x - 0.0).abs() < 0.01, "{min_x}");
        assert!((min_y - 0.0).abs() < 0.01, "{min_y}");
        assert!((max_x - 20.0).abs() < 0.01, "{max_x}");
        assert!((max_y - 20.0).abs() < 0.01, "{max_y}");
    }

    #[test]
    fn a_mask_follows_the_masked_element_transform() {
        let svg = masked_svg(
            r##"<mask id="m"><rect x="0" y="0" width="20" height="20" fill="#fff"/></mask>"##,
            r##"<g transform="translate(10 20)" mask="url(#m)"><rect x="0" y="0" width="40" height="40" fill="#000"/></g>"##,
        );

        let geometry = svg_cut_geometry(&svg).expect("the masked path imports");

        assert!(geometry.warnings.is_empty(), "{:?}", geometry.warnings);
        let (min_x, min_y, max_x, max_y) = overall_bounds(&geometry.path);
        assert!((min_x - 10.0).abs() < 0.01, "{min_x}");
        assert!((min_y - 20.0).abs() < 0.01, "{min_y}");
        assert!((max_x - 30.0).abs() < 0.01, "{max_x}");
        assert!((max_y - 40.0).abs() < 0.01, "{max_y}");
    }

    #[test]
    fn an_alpha_mask_keeps_any_opaque_colour() {
        let svg = masked_svg(
            r##"<mask id="m" mask-type="alpha"><rect x="10" y="10" width="20" height="20" fill="#202020"/></mask>"##,
            r##"<rect x="0" y="0" width="40" height="40" fill="#000" mask="url(#m)"/>"##,
        );

        let geometry = svg_cut_geometry(&svg).expect("the masked path imports");

        assert!(geometry.warnings.is_empty(), "{:?}", geometry.warnings);
        let (min_x, _, max_x, _) = overall_bounds(&geometry.path);
        assert!((min_x - 10.0).abs() < 0.01, "{min_x}");
        assert!((max_x - 30.0).abs() < 0.01, "{max_x}");
    }

    #[test]
    fn a_luminance_mask_of_a_dark_shape_is_reported() {
        let svg = masked_svg(
            r##"<mask id="m"><rect x="10" y="10" width="20" height="20" fill="#202020"/></mask>"##,
            r##"<rect x="0" y="0" width="40" height="40" fill="#000" mask="url(#m)"/>"##,
        );

        let geometry = svg_cut_geometry(&svg).expect("the path still imports");

        assert!(
            geometry.warnings.contains(&SvgCutFeature::Masks),
            "{:?}",
            geometry.warnings
        );
        let (_, _, max_x, _) = overall_bounds(&geometry.path);
        assert!(
            (max_x - 40.0).abs() < 0.01,
            "geometry is left alone: {max_x}"
        );
    }

    #[test]
    fn a_mask_with_partial_alpha_is_reported() {
        let svg = masked_svg(
            r##"<mask id="m"><rect x="10" y="10" width="20" height="20" fill="#fff" fill-opacity="0.5"/></mask>"##,
            r##"<rect x="0" y="0" width="40" height="40" fill="#000" mask="url(#m)"/>"##,
        );

        let geometry = svg_cut_geometry(&svg).expect("the path still imports");

        assert!(
            geometry.warnings.contains(&SvgCutFeature::Masks),
            "{:?}",
            geometry.warnings
        );
        let (_, _, max_x, _) = overall_bounds(&geometry.path);
        assert!(
            (max_x - 40.0).abs() < 0.01,
            "geometry is left alone: {max_x}"
        );
    }

    #[test]
    fn a_mask_painted_with_a_gradient_is_reported() {
        let svg = masked_svg(
            r##"<linearGradient id="g"><stop offset="0" stop-color="#fff"/><stop offset="1" stop-color="#000"/></linearGradient><mask id="m"><rect x="10" y="10" width="20" height="20" fill="url(#g)"/></mask>"##,
            r##"<rect x="0" y="0" width="40" height="40" fill="#000" mask="url(#m)"/>"##,
        );

        let geometry = svg_cut_geometry(&svg).expect("the path still imports");

        assert!(
            geometry.warnings.contains(&SvgCutFeature::Masks),
            "{:?}",
            geometry.warnings
        );
        let (_, _, max_x, _) = overall_bounds(&geometry.path);
        assert!(
            (max_x - 40.0).abs() < 0.01,
            "geometry is left alone: {max_x}"
        );
    }

    #[test]
    fn an_xml_stylesheet_instruction_is_reported() {
        let svg = r##"<?xml-stylesheet href="cut.css" type="text/css"?><svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><rect width="10" height="10" fill="#000"/></svg>"##;

        let geometry = svg_cut_geometry(svg).expect("the drawing imports");

        assert!(
            geometry.warnings.contains(&SvgCutFeature::ExternalStyles),
            "{:?}",
            geometry.warnings
        );
        assert_eq!(geometry.path_count, 1, "the geometry is still cut");
    }

    #[test]
    fn a_linked_stylesheet_is_reported() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><defs><link rel="stylesheet" href="cut.css"/></defs><rect width="10" height="10" fill="#000"/></svg>"##;

        let geometry = svg_cut_geometry(svg).expect("the drawing imports");

        assert!(
            geometry.warnings.contains(&SvgCutFeature::ExternalStyles),
            "{:?}",
            geometry.warnings
        );
    }

    #[test]
    fn a_stylesheet_import_is_reported() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><style>@import url(cut.css);</style><rect width="10" height="10" fill="#000"/></svg>"##;

        let geometry = svg_cut_geometry(svg).expect("the drawing imports");

        assert!(
            geometry.warnings.contains(&SvgCutFeature::ExternalStyles),
            "{:?}",
            geometry.warnings
        );
    }

    #[test]
    fn an_alternate_stylesheet_is_reported() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><defs><link rel="alternate stylesheet" href="cut.css"/></defs><rect width="10" height="10" fill="#000"/></svg>"##;

        let geometry = svg_cut_geometry(svg).expect("the drawing imports");

        assert!(
            geometry.warnings.contains(&SvgCutFeature::ExternalStyles),
            "{:?}",
            geometry.warnings
        );
    }

    #[test]
    fn a_link_that_is_not_a_stylesheet_is_not_reported() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><defs><link rel="icon" href="cut.png"/></defs><rect width="10" height="10" fill="#000"/></svg>"##;

        let geometry = svg_cut_geometry(svg).expect("the drawing imports");

        assert!(
            !geometry.warnings.contains(&SvgCutFeature::ExternalStyles),
            "{:?}",
            geometry.warnings
        );
    }

    #[test]
    fn artwork_text_that_mentions_an_import_is_not_reported() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100"><text x="10" y="20" font-family="CutBearTestSans" font-size="8">@import url(cut.css)</text><rect width="10" height="10" fill="#000"/></svg>"##;

        let geometry = svg_cut_geometry_with_test_font(svg).expect("the drawing imports");

        assert!(
            !geometry.warnings.contains(&SvgCutFeature::ExternalStyles),
            "{:?}",
            geometry.warnings
        );
    }

    #[test]
    fn a_style_block_inside_the_document_is_not_reported() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><style>.cut { fill: #000; }</style><rect width="10" height="10" class="cut"/></svg>"##;

        let geometry = svg_cut_geometry(svg).expect("the drawing imports");

        assert!(
            !geometry.warnings.contains(&SvgCutFeature::ExternalStyles),
            "{:?}",
            geometry.warnings
        );
        assert_eq!(geometry.path_count, 1, "an inline style block still cuts");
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

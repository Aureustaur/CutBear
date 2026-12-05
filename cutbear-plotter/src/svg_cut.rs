//! Cutter-specific direct-cut extraction from imported SVG artwork.
//!
//! Element and group transforms are baked into every point. Filled paths are
//! closed to match how the fill is drawn, while stroke-only paths stay open.
//! Text is outlined through the installed fonts, and zero-opacity groups and
//! fills are skipped. Missing fonts and unsupported features are reported once
//! each.

use editor_core::{AnchorPoint, VectorPath, VectorSubpath};
use resvg::{tiny_skia, usvg};

/// SVG features that direct cutting cannot apply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SvgCutFeature {
    /// Text had no usable font, so its glyphs could not be outlined.
    MissingTextFont,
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
            Self::MissingTextFont => {
                "text was skipped because its font is not available; install the font or outline the text"
            }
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
    collect_svg_group(tree.root(), &mut geometry);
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
            usvg::Node::Text(text) => {
                let before = out.path_count;
                collect_svg_group(text.flattened(), out);
                if out.path_count == before {
                    note_svg_feature(out, SvgCutFeature::MissingTextFont);
                }
            }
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

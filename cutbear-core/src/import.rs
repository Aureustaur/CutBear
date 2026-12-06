//! Deterministic importers for cutter-friendly vector formats.
//!
//! DXF is read directly from the ASCII group-code format. Unsupported entities
//! are reported instead of being dropped silently, and the resulting document
//! uses one millimetre per pixel so the existing cut pipeline needs no special
//! case.

use std::f32::consts::TAU;
use std::io::Read;
use std::path::Path;

use flate2::read::{DeflateDecoder, ZlibDecoder};

use crate::limits::{
    ImportTimer, MAX_IMPORT_POINTS_PER_PATH, check_import_byte_len, check_import_path_points,
    check_import_points, check_import_size, import_path_limit_error, import_path_point_limit_error,
    push_import_path,
};

use editor_core::{
    Affine2D, AnchorPoint, CanvasDoc, ColorRgba8, HistoryStack, PaintTarget, StrokeCap, StrokeJoin,
    VectorContent, VectorFill, VectorPath, VectorStroke, VectorSubpath,
};

const MAX_PDF_STREAM_BYTES: u64 = 64 * 1024 * 1024;

/// A DXF import and the warnings collected while reading it.
#[derive(Clone, Debug)]
pub struct DxfImport {
    /// Ready-to-cut document in millimetre-scaled document pixels.
    pub doc: CanvasDoc,
    /// Unsupported or approximated features found in the file.
    pub warnings: Vec<String>,
}

/// A PDF import and the warnings collected while reading it.
#[derive(Clone, Debug)]
pub struct PdfImport {
    /// Ready-to-cut document in millimetre-scaled document pixels.
    pub doc: CanvasDoc,
    /// Text with a missing font, plus image, clipping, or filter features that
    /// were skipped.
    pub warnings: Vec<String>,
}

/// Reads an ASCII DXF file and builds a vector-only document.
pub fn load_dxf(path: &Path) -> Result<DxfImport, String> {
    check_import_size(path, "DXF")?;
    let text = std::fs::read_to_string(path)
        .map_err(|error| format!("failed to read DXF file: {error}"))?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("Untitled.dxf")
        .to_string();
    import_dxf_str(&text, &name)
}

/// Reads a PDF file and extracts its vector path and text operators.
///
/// This is deliberately a vector importer, not a full PDF renderer. Text is
/// outlined through the installed fonts, while text with a missing font,
/// images, shadings, and unsupported filters are reported and skipped; path
/// curves are flattened at import time because the cutter needs polylines
/// anyway.
pub fn load_pdf(path: &Path) -> Result<PdfImport, String> {
    check_import_size(path, "PDF")?;
    let bytes = std::fs::read(path).map_err(|error| format!("failed to read PDF file: {error}"))?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("Untitled.pdf")
        .to_string();
    import_pdf_bytes(&bytes, &name)
}

/// Parses PDF bytes. Exposed for tests and callers that already have the file
/// contents in memory.
pub fn import_pdf_bytes(bytes: &[u8], name: &str) -> Result<PdfImport, String> {
    check_import_byte_len(bytes.len(), "PDF")?;
    if !bytes.starts_with(b"%PDF-") {
        return Err("the file does not start with a PDF header".to_string());
    }
    let timer = ImportTimer::new("PDF");
    let (streams, skipped_streams) = pdf_content_streams(bytes, &timer)?;
    let mut warnings = Vec::new();
    if skipped_streams > 0 {
        warnings.push(format!(
            "{skipped_streams} PDF stream(s) used an unsupported filter and were skipped"
        ));
    }
    if pdf_has_rotation(bytes) {
        warnings.push("PDF page rotation is ignored; check the cut orientation".to_string());
    }

    let mut paths = Vec::new();
    let mut text_seen = false;
    let mut image_seen = false;
    let mut clipping_seen = false;
    let mut shading_seen = false;
    let mut form_seen = false;
    for content in streams {
        let remaining = crate::limits::MAX_IMPORT_PATHS.saturating_sub(paths.len());
        let parsed = parse_pdf_content(&content, remaining, &timer)?;
        paths.extend(parsed.paths);
        text_seen |= parsed.text;
        image_seen |= parsed.images;
        clipping_seen |= parsed.clipping;
        shading_seen |= parsed.shading;
        form_seen |= parsed.forms;
    }
    if text_seen {
        warnings.push(
            "PDF text could not be outlined because a font was unavailable; that text was skipped"
                .to_string(),
        );
    }
    if image_seen {
        warnings.push("PDF images are not cuttable and were skipped".to_string());
    }
    if form_seen {
        warnings.push(
            "PDF form XObjects are not expanded in this version; check that no artwork is missing"
                .to_string(),
        );
    }
    if clipping_seen {
        warnings.push(
            "PDF clipping paths were ignored; clipped artwork may extend past its clip".to_string(),
        );
    }
    if shading_seen {
        warnings.push("PDF shadings are not cuttable and were skipped".to_string());
    }
    if paths.is_empty() {
        return Err("the PDF contains no supported vector paths".to_string());
    }
    let doc = build_vector_document(name, "PDF Artwork", paths, 25.4 / 72.0, "PDF")?;
    Ok(PdfImport { doc, warnings })
}

/// Parses ASCII DXF text. Exposed for tests and callers that already have the
/// file contents in memory.
pub fn import_dxf_str(text: &str, name: &str) -> Result<DxfImport, String> {
    check_import_byte_len(text.len(), "DXF")?;
    if text
        .trim_start_matches('\u{feff}')
        .starts_with("AutoCAD Binary DXF")
    {
        return Err("binary DXF is not supported; export an ASCII DXF".to_string());
    }
    let timer = ImportTimer::new("DXF");
    timer.check()?;
    let pairs = read_pairs(text, &timer)?;
    let (unit_scale, unit_warning) = dxf_unit_scale(&pairs);
    let entities = entities_in_section(&pairs, &timer)?;

    let mut warnings = Vec::new();
    if let Some(warning) = unit_warning {
        warnings.push(warning);
    }
    let mut paths = Vec::new();
    let mut approximated_splines = 0usize;
    let mut approximated_bulges = 0usize;

    let mut index = 0;
    while index < entities.len() {
        if index.is_multiple_of(1024) {
            timer.check()?;
        }
        let entity = &entities[index];
        match entity.kind.as_str() {
            "LINE" => {
                if let (Some(a), Some(b)) =
                    (point(&entity.fields, 10, 20), point(&entity.fields, 11, 21))
                {
                    push_import_path(&mut paths, PathShape::open(vec![a, b]), "DXF")?;
                }
            }
            "LWPOLYLINE" => {
                let closed = flag(&entity.fields, 70) & 1 != 0;
                let vertices = lwpolyline_vertices(&entity.fields, &mut approximated_bulges)?;
                if let Some(shape) = shape_from_vertices(vertices, closed)? {
                    push_import_path(&mut paths, shape, "DXF")?;
                }
            }
            "POLYLINE" => {
                let closed = flag(&entity.fields, 70) & 1 != 0;
                let mut vertices = Vec::new();
                let mut next = index + 1;
                while next < entities.len() && entities[next].kind == "VERTEX" {
                    if vertices.len() >= MAX_IMPORT_POINTS_PER_PATH {
                        return Err(import_path_point_limit_error("DXF"));
                    }
                    if let Some(vertex) = vertex(&entities[next].fields) {
                        vertices.push(vertex);
                    }
                    next += 1;
                }
                if next < entities.len() && entities[next].kind == "SEQEND" {
                    next += 1;
                }
                if let Some(shape) = shape_from_vertices(vertices, closed)? {
                    push_import_path(&mut paths, shape, "DXF")?;
                }
                index = next;
                continue;
            }
            "CIRCLE" => {
                if let (Some(center), Some(radius)) =
                    (point(&entity.fields, 10, 20), number(&entity.fields, 40))
                {
                    let points = arc_points(center, radius, 0.0, TAU, 64);
                    push_import_path(&mut paths, PathShape::closed(points), "DXF")?;
                }
            }
            "ARC" => {
                if let (Some(center), Some(radius), Some(start), Some(end)) = (
                    point(&entity.fields, 10, 20),
                    number(&entity.fields, 40),
                    number(&entity.fields, 50),
                    number(&entity.fields, 51),
                ) {
                    let mut end = end;
                    if end <= start {
                        end += 360.0;
                    }
                    let points =
                        arc_points(center, radius, start.to_radians(), end.to_radians(), 48);
                    push_import_path(&mut paths, PathShape::open(points), "DXF")?;
                }
            }
            "ELLIPSE" => {
                if let (Some(center), Some(major), Some(ratio)) = (
                    point(&entity.fields, 10, 20),
                    point(&entity.fields, 11, 21),
                    number(&entity.fields, 40),
                ) {
                    let start = number(&entity.fields, 41).unwrap_or(0.0);
                    let mut end = number(&entity.fields, 42).unwrap_or(TAU);
                    if end <= start {
                        end += TAU;
                    }
                    let points = ellipse_points(center, major, ratio, start, end, 64);
                    push_import_path(
                        &mut paths,
                        if (end - start - TAU).abs() < 1e-4 {
                            PathShape::closed(points)
                        } else {
                            PathShape::open(points)
                        },
                        "DXF",
                    )?;
                }
            }
            "SPLINE" => {
                let declared = integer(&entity.fields, 72).max(integer(&entity.fields, 73));
                if let Some(count) = declared {
                    check_import_path_points(count, "DXF")?;
                }
                let controls = points(&entity.fields, 10, 20)?;
                if controls.len() >= 2 {
                    approximated_splines += 1;
                    let closed = flag(&entity.fields, 70) & 1 != 0;
                    push_import_path(
                        &mut paths,
                        if closed {
                            PathShape::closed(controls)
                        } else {
                            PathShape::open(controls)
                        },
                        "DXF",
                    )?;
                }
            }
            "SEQEND" | "POINT" | "ENDBLK" => {}
            other => {
                if !warnings.iter().any(|warning| warning.contains(other)) {
                    warnings.push(format!(
                        "DXF entity {other} is not cuttable in this version and was skipped"
                    ));
                }
            }
        }
        index += 1;
    }

    if approximated_splines > 0 {
        warnings.push(format!(
            "{approximated_splines} DXF spline(s) were approximated through their control points"
        ));
    }
    if approximated_bulges > 0 {
        warnings.push(format!(
            "{approximated_bulges} DXF polyline bulge(s) were approximated as curves"
        ));
    }
    if paths.is_empty() {
        return Err("the DXF contains no supported cut paths".to_string());
    }
    let doc = build_vector_document(name, "DXF Artwork", paths, unit_scale, "DXF")?;
    Ok(DxfImport { doc, warnings })
}

#[derive(Clone, Debug)]
struct Pair {
    code: i32,
    value: String,
}

#[derive(Clone, Debug)]
struct Entity {
    kind: String,
    fields: Vec<Pair>,
}

#[derive(Clone, Copy, Debug)]
struct P {
    x: f32,
    y: f32,
}

#[derive(Clone, Debug)]
struct PathShape {
    points: Vec<P>,
    closed: bool,
}

impl PathShape {
    fn open(points: Vec<P>) -> Self {
        Self {
            points,
            closed: false,
        }
    }

    fn closed(points: Vec<P>) -> Self {
        Self {
            points,
            closed: true,
        }
    }
}

fn build_vector_document(
    name: &str,
    layer_name: &str,
    paths: Vec<PathShape>,
    unit_scale: f32,
    format: &str,
) -> Result<CanvasDoc, String> {
    check_import_points(paths.iter().map(|path| path.points.len()).sum(), format)?;
    let mut bounds = Bounds2::new();
    for path in &paths {
        for point in &path.points {
            bounds.include(*point);
        }
    }
    let (min_x, max_y, width, height) = bounds.finish()?;

    // Keep the document under the 16K raster limit while preserving the
    // physical size through the adjusted DPI.
    let scale = (16_384.0 / width.max(height)).min(1.0);
    let mut subpaths = Vec::with_capacity(paths.len());
    for path in paths {
        let points: Vec<AnchorPoint> = path
            .points
            .iter()
            .map(|point| {
                AnchorPoint::corner(
                    (point.x - min_x) * unit_scale * scale,
                    (max_y - point.y) * unit_scale * scale,
                )
            })
            .collect();
        if points.len() >= 2 {
            subpaths.push(VectorSubpath {
                points,
                closed: path.closed,
            });
        }
    }
    if subpaths.is_empty() {
        return Err("the import contains no drawable paths".to_string());
    }

    let document_width = (width * unit_scale * scale).ceil().max(1.0) as u32;
    let document_height = (height * unit_scale * scale).ceil().max(1.0) as u32;
    let mut doc = CanvasDoc::new_blank(name, document_width, document_height, None);
    doc.dpi = 25.4 * scale;
    let first_layer = doc.active_layer_id;
    let id = doc.add_vector_layer(
        layer_name,
        VectorContent::Path {
            path: VectorPath { subpaths },
            fill: VectorFill::None,
            stroke: Some(VectorStroke {
                color: ColorRgba8::BLACK,
                width: 1.0,
                cap: StrokeCap::Round,
                join: StrokeJoin::Miter,
                dash: Vec::new(),
            }),
        },
        Affine2D::IDENTITY,
    );
    doc.delete_layer(first_layer);
    doc.select_layer(id, PaintTarget::LayerContent);
    doc.history = HistoryStack::default();
    doc.dirty.mark_full();
    Ok(doc)
}

#[derive(Clone, Copy, Debug)]
struct Bounds2 {
    min_x: f32,
    min_y: f32,
    max_x: f32,
    max_y: f32,
    any: bool,
}

impl Bounds2 {
    fn new() -> Self {
        Self {
            min_x: f32::INFINITY,
            min_y: f32::INFINITY,
            max_x: f32::NEG_INFINITY,
            max_y: f32::NEG_INFINITY,
            any: false,
        }
    }

    fn include(&mut self, point: P) {
        if !point.x.is_finite() || !point.y.is_finite() {
            return;
        }
        self.any = true;
        self.min_x = self.min_x.min(point.x);
        self.min_y = self.min_y.min(point.y);
        self.max_x = self.max_x.max(point.x);
        self.max_y = self.max_y.max(point.y);
    }

    fn finish(self) -> Result<(f32, f32, f32, f32), String> {
        if !self.any {
            return Err("the DXF contains no usable coordinates".to_string());
        }
        let width = (self.max_x - self.min_x).max(1.0);
        let height = (self.max_y - self.min_y).max(1.0);
        Ok((self.min_x, self.max_y, width, height))
    }
}

fn read_pairs(text: &str, timer: &ImportTimer) -> Result<Vec<Pair>, String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = text.lines();
    let mut pairs = Vec::new();
    let mut line_number = 0usize;
    while let Some(code_line) = lines.next() {
        line_number += 1;
        if line_number.is_multiple_of(1024) {
            timer.check()?;
        }
        let code_line = code_line.trim();
        if code_line.is_empty() {
            continue;
        }
        let code = code_line
            .parse::<i32>()
            .map_err(|_| format!("DXF line {line_number}: '{code_line}' is not a group code"))?;
        let value = lines
            .next()
            .ok_or_else(|| format!("DXF line {line_number}: group code {code} has no value"))?;
        pairs.push(Pair {
            code,
            value: value.trim_end_matches('\r').to_string(),
        });
    }
    Ok(pairs)
}

fn dxf_unit_scale(pairs: &[Pair]) -> (f32, Option<String>) {
    let mut units = 0i32;
    for window in pairs.windows(2) {
        if window[0].code == 9 && window[0].value.trim() == "$INSUNITS" && window[1].code == 70 {
            units = window[1].value.trim().parse().unwrap_or(0);
            break;
        }
    }
    let scale = match units {
        1 => 25.4,
        2 => 304.8,
        4 => 1.0,
        5 => 10.0,
        6 => 1_000.0,
        8 => 0.000_025_4,
        9 => 0.025_4,
        10 => 914.4,
        13 => 0.001,
        14 => 100.0,
        _ => 1.0,
    };
    let warning = (units == 0).then(|| {
        "DXF has no unit declaration; coordinates were assumed to be millimetres".to_string()
    });
    (scale, warning)
}

fn entities_in_section(pairs: &[Pair], timer: &ImportTimer) -> Result<Vec<Entity>, String> {
    let mut entities = Vec::new();
    let mut in_entities = false;
    let mut index = 0;
    while index < pairs.len() {
        if index.is_multiple_of(1024) {
            timer.check()?;
        }
        if pairs[index].code == 0
            && pairs[index].value == "SECTION"
            && pairs.get(index + 1).is_some_and(|pair| {
                pair.code == 2 && pair.value.trim().eq_ignore_ascii_case("ENTITIES")
            })
        {
            in_entities = true;
            index += 2;
            continue;
        }
        if in_entities && pairs[index].code == 0 && pairs[index].value == "ENDSEC" {
            in_entities = false;
        }
        if in_entities
            && pairs[index].code == 0
            && !pairs[index].value.is_empty()
            && pairs[index].value != "ENDSEC"
        {
            let kind = pairs[index].value.trim().to_string();
            index += 1;
            let mut fields = Vec::new();
            while index < pairs.len() && pairs[index].code != 0 {
                fields.push(pairs[index].clone());
                index += 1;
            }
            entities.push(Entity { kind, fields });
            continue;
        }
        index += 1;
    }
    Ok(entities)
}

fn number(fields: &[Pair], code: i32) -> Option<f32> {
    fields
        .iter()
        .find(|pair| pair.code == code)
        .and_then(|pair| pair.value.trim().parse::<f32>().ok())
        .filter(|value| value.is_finite())
}

fn flag(fields: &[Pair], code: i32) -> i32 {
    fields
        .iter()
        .find(|pair| pair.code == code)
        .and_then(|pair| pair.value.trim().parse::<i32>().ok())
        .unwrap_or(0)
}

fn integer(fields: &[Pair], code: i32) -> Option<usize> {
    let value = fields
        .iter()
        .find(|pair| pair.code == code)?
        .value
        .trim()
        .parse::<i64>()
        .ok()?;
    usize::try_from(value.max(0)).ok()
}

fn point(fields: &[Pair], x_code: i32, y_code: i32) -> Option<P> {
    Some(P {
        x: number(fields, x_code)?,
        y: number(fields, y_code)?,
    })
}

fn points(fields: &[Pair], x_code: i32, y_code: i32) -> Result<Vec<P>, String> {
    let mut out = Vec::new();
    let mut x = None;
    for pair in fields {
        if pair.code == x_code {
            x = pair.value.trim().parse::<f32>().ok();
        } else if pair.code == y_code
            && let Some(x) = x.take()
            && let Ok(y) = pair.value.trim().parse::<f32>()
        {
            if out.len() >= MAX_IMPORT_POINTS_PER_PATH {
                return Err(import_path_point_limit_error("DXF"));
            }
            out.push(P { x, y });
        }
    }
    Ok(out)
}

fn lwpolyline_vertices(
    fields: &[Pair],
    approximated_bulges: &mut usize,
) -> Result<Vec<Vertex>, String> {
    if let Some(declared) = integer(fields, 90) {
        check_import_path_points(declared, "DXF")?;
    }
    let mut vertices = Vec::new();
    let mut x = None;
    let mut y = None;
    let mut bulge: f32 = 0.0;
    for pair in fields {
        match pair.code {
            10 => {
                if let (Some(x), Some(y)) = (x, y) {
                    if vertices.len() >= MAX_IMPORT_POINTS_PER_PATH {
                        return Err(import_path_point_limit_error("DXF"));
                    }
                    if bulge.abs() > 1e-6 {
                        *approximated_bulges += 1;
                    }
                    vertices.push(Vertex {
                        point: P { x, y },
                        bulge,
                    });
                }
                x = pair.value.trim().parse::<f32>().ok();
                y = None;
                bulge = 0.0;
            }
            20 => y = pair.value.trim().parse::<f32>().ok(),
            42 => bulge = pair.value.trim().parse::<f32>().unwrap_or(0.0),
            _ => continue,
        }
    }
    if let (Some(x), Some(y)) = (x, y) {
        if vertices.len() >= MAX_IMPORT_POINTS_PER_PATH {
            return Err(import_path_point_limit_error("DXF"));
        }
        if bulge.abs() > 1e-6 {
            *approximated_bulges += 1;
        }
        vertices.push(Vertex {
            point: P { x, y },
            bulge,
        });
    }
    Ok(vertices)
}

#[derive(Clone, Copy, Debug)]
struct Vertex {
    point: P,
    bulge: f32,
}

fn vertex(fields: &[Pair]) -> Option<Vertex> {
    Some(Vertex {
        point: point(fields, 10, 20)?,
        bulge: number(fields, 42).unwrap_or(0.0),
    })
}

fn shape_from_vertices(vertices: Vec<Vertex>, closed: bool) -> Result<Option<PathShape>, String> {
    if vertices.len() < 2 {
        return Ok(None);
    }
    let mut points = Vec::new();
    push_path_point(&mut points, vertices[0].point)?;
    for pair in vertices.windows(2) {
        append_segment(&mut points, pair[0], pair[1].point)?;
    }
    if closed {
        append_segment(
            &mut points,
            *vertices.last().expect("vertices is not empty"),
            vertices[0].point,
        )?;
    }
    Ok(Some(PathShape { points, closed }))
}

fn push_path_point(points: &mut Vec<P>, point: P) -> Result<(), String> {
    if points.len() >= MAX_IMPORT_POINTS_PER_PATH {
        return Err(import_path_point_limit_error("DXF"));
    }
    points.push(point);
    Ok(())
}

fn append_segment(points: &mut Vec<P>, start: Vertex, end: P) -> Result<(), String> {
    if start.bulge.abs() <= 1e-6 {
        return push_path_point(points, end);
    }
    let dx = end.x - start.point.x;
    let dy = end.y - start.point.y;
    let chord = (dx * dx + dy * dy).sqrt();
    if chord <= 1e-6 {
        return Ok(());
    }
    let perp = P {
        x: -dy / chord,
        y: dx / chord,
    };
    let control = P {
        x: (start.point.x + end.x) * 0.5 - perp.x * start.bulge * chord * 0.5,
        y: (start.point.y + end.y) * 0.5 - perp.y * start.bulge * chord * 0.5,
    };
    for step in 1..=16 {
        let t = step as f32 / 16.0;
        let one_minus = 1.0 - t;
        push_path_point(
            points,
            P {
                x: one_minus * one_minus * start.point.x
                    + 2.0 * one_minus * t * control.x
                    + t * t * end.x,
                y: one_minus * one_minus * start.point.y
                    + 2.0 * one_minus * t * control.y
                    + t * t * end.y,
            },
        )?;
    }
    Ok(())
}

fn arc_points(center: P, radius: f32, start: f32, end: f32, steps: usize) -> Vec<P> {
    let radius = radius.abs().max(0.0001);
    let mut points = Vec::with_capacity(steps + 1);
    for step in 0..=steps {
        let angle = start + (end - start) * step as f32 / steps as f32;
        points.push(P {
            x: center.x + radius * angle.cos(),
            y: center.y + radius * angle.sin(),
        });
    }
    points
}

fn ellipse_points(center: P, major: P, ratio: f32, start: f32, end: f32, steps: usize) -> Vec<P> {
    let major_angle = major.y.atan2(major.x);
    let major_length = (major.x * major.x + major.y * major.y).sqrt().max(0.0001);
    let minor_length = major_length * ratio.abs().max(0.0001);
    let mut points = Vec::with_capacity(steps + 1);
    for step in 0..=steps {
        let param = start + (end - start) * step as f32 / steps as f32;
        let x = major_length * param.cos();
        let y = minor_length * param.sin();
        points.push(P {
            x: center.x + x * major_angle.cos() - y * major_angle.sin(),
            y: center.y + x * major_angle.sin() + y * major_angle.cos(),
        });
    }
    points
}

fn pdf_content_streams(bytes: &[u8], timer: &ImportTimer) -> Result<(Vec<Vec<u8>>, usize), String> {
    let mut streams = Vec::new();
    let mut skipped = 0usize;
    let mut index = 0usize;
    while let Some(position) = find_bytes(bytes, b"stream", index) {
        timer.check()?;
        if position >= 3 && &bytes[position - 3..position] == b"end" {
            index = position + 6;
            continue;
        }
        let dictionary_start = position.saturating_sub(800);
        let dictionary = &bytes[dictionary_start..position];
        let mut start = position + 6;
        while start < bytes.len() && matches!(bytes[start], b'\r' | b'\n' | b' ' | b'\t') {
            start += 1;
        }
        let Some(end) = find_bytes(bytes, b"endstream", start) else {
            break;
        };
        let raw = &bytes[start..end];
        index = end + 9;
        if contains_bytes(dictionary, b"/Image") {
            continue;
        }
        let decoded = if contains_bytes(dictionary, b"FlateDecode") {
            match decode_flate(raw) {
                Some(decoded) => decoded,
                None => {
                    skipped += 1;
                    continue;
                }
            }
        } else if contains_bytes(dictionary, b"Filter") {
            skipped += 1;
            continue;
        } else {
            raw.to_vec()
        };
        if looks_like_pdf_content(&decoded) {
            streams.push(decoded);
        }
    }
    Ok((streams, skipped))
}

fn decode_flate(raw: &[u8]) -> Option<Vec<u8>> {
    let mut output = Vec::new();
    if ZlibDecoder::new(raw)
        .take(MAX_PDF_STREAM_BYTES)
        .read_to_end(&mut output)
        .is_ok()
    {
        return Some(output);
    }
    output.clear();
    if DeflateDecoder::new(raw)
        .take(MAX_PDF_STREAM_BYTES)
        .read_to_end(&mut output)
        .is_ok()
    {
        return Some(output);
    }
    None
}

fn looks_like_pdf_content(bytes: &[u8]) -> bool {
    [b" m".as_slice(), b" l", b" c", b" re", b" S"]
        .iter()
        .any(|needle| contains_bytes(bytes, needle))
}

fn pdf_has_rotation(bytes: &[u8]) -> bool {
    let Some(position) = find_bytes(bytes, b"/Rotate", 0) else {
        return false;
    };
    let tail = &bytes[position + 7..bytes.len().min(position + 40)];
    let value = String::from_utf8_lossy(tail);
    value
        .split_whitespace()
        .next()
        .and_then(|value| value.parse::<i32>().ok())
        .is_some_and(|value| value % 360 != 0)
}

fn find_bytes(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if from >= haystack.len() || needle.is_empty() {
        return None;
    }
    haystack[from..]
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|position| position + from)
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    find_bytes(haystack, needle, 0).is_some()
}

#[derive(Clone, Copy, Debug)]
struct PdfMatrix {
    a: f32,
    b: f32,
    c: f32,
    d: f32,
    e: f32,
    f: f32,
}

impl PdfMatrix {
    fn identity() -> Self {
        Self {
            a: 1.0,
            b: 0.0,
            c: 0.0,
            d: 1.0,
            e: 0.0,
            f: 0.0,
        }
    }

    fn translation(x: f32, y: f32) -> Self {
        Self {
            a: 1.0,
            b: 0.0,
            c: 0.0,
            d: 1.0,
            e: x,
            f: y,
        }
    }

    fn transform(self, point: P) -> P {
        P {
            x: self.a * point.x + self.c * point.y + self.e,
            y: self.b * point.x + self.d * point.y + self.f,
        }
    }

    fn concat(self, next: Self) -> Self {
        Self {
            a: self.a * next.a + self.c * next.b,
            b: self.b * next.a + self.d * next.b,
            c: self.a * next.c + self.c * next.d,
            d: self.b * next.c + self.d * next.d,
            e: self.a * next.e + self.c * next.f + self.e,
            f: self.b * next.e + self.d * next.f + self.f,
        }
    }
}

#[derive(Debug)]
struct PdfParsed {
    paths: Vec<PathShape>,
    max_paths: usize,
    limit_hit: bool,
    text: bool,
    images: bool,
    clipping: bool,
    shading: bool,
    forms: bool,
}

impl PdfParsed {
    fn new(max_paths: usize) -> Self {
        Self {
            paths: Vec::new(),
            max_paths,
            limit_hit: false,
            text: false,
            images: false,
            clipping: false,
            shading: false,
            forms: false,
        }
    }

    fn push_path(&mut self, path: PathShape) {
        if self.paths.len() >= self.max_paths {
            self.limit_hit = true;
            return;
        }
        self.paths.push(path);
    }
}

struct PdfPathState {
    current: Option<PdfSubpath>,
    out: Vec<PathShape>,
    max_paths: usize,
    limit_hit: bool,
}

impl PdfPathState {
    fn new(max_paths: usize) -> Self {
        Self {
            current: None,
            out: Vec::new(),
            max_paths,
            limit_hit: false,
        }
    }

    fn push(&mut self, path: PathShape) {
        if self.out.len() >= self.max_paths {
            self.limit_hit = true;
            return;
        }
        self.out.push(path);
    }
}

struct PdfSubpath {
    points: Vec<P>,
    closed: bool,
}

impl PdfPathState {
    fn start(&mut self, point: P) {
        self.finish_current();
        self.current = Some(PdfSubpath {
            points: vec![point],
            closed: false,
        });
    }

    fn line(&mut self, point: P) {
        if let Some(current) = &mut self.current {
            current.points.push(point);
        } else {
            self.start(point);
        }
    }

    fn close(&mut self) {
        if let Some(current) = &mut self.current {
            current.closed = true;
        }
    }

    fn rectangle(&mut self, points: [P; 4]) {
        self.finish_current();
        self.push(PathShape::closed(points.to_vec()));
    }

    fn paint(&mut self) {
        self.finish_current();
    }

    fn finish_current(&mut self) {
        if let Some(current) = self.current.take()
            && current.points.len() >= 2
        {
            self.push(PathShape {
                points: current.points,
                closed: current.closed,
            });
        }
    }

    fn take(self) -> Vec<PathShape> {
        self.out
    }
}

fn parse_pdf_content(
    content: &[u8],
    max_paths: usize,
    timer: &ImportTimer,
) -> Result<PdfParsed, String> {
    timer.check()?;
    let mut parsed = PdfParsed::new(max_paths);
    let mut path = PdfPathState::new(max_paths);
    let mut operands = Vec::new();
    let mut ctm = PdfMatrix::identity();
    let mut stack = Vec::new();
    let mut index = 0usize;
    let mut steps = 0usize;
    while index < content.len() {
        steps += 1;
        if steps.is_multiple_of(4096) {
            timer.check()?;
        }
        let byte = content[index];
        match byte {
            b'\0' | b'\t' | b'\n' | b'\r' | b' ' | b'\x0c' => index += 1,
            b'%' => {
                while index < content.len() && content[index] != b'\n' {
                    index += 1;
                }
            }
            b'(' => {
                index = skip_pdf_string(content, index);
                operands.clear();
            }
            b'<' => {
                index = if content.get(index + 1) == Some(&b'<') {
                    skip_pdf_dictionary(content, index)
                } else {
                    skip_pdf_hex(content, index)
                };
                operands.clear();
            }
            b'/' => {
                index += 1;
                while index < content.len() && !pdf_delimiter(content[index]) {
                    index += 1;
                }
                operands.clear();
            }
            b'[' => {
                index = skip_pdf_array(content, index);
                operands.clear();
            }
            b']' => {
                index += 1;
                operands.clear();
            }
            b'+' | b'-' | b'.' | b'0'..=b'9' => {
                let start = index;
                index += 1;
                while index < content.len()
                    && matches!(
                        content[index],
                        b'0'..=b'9' | b'.' | b'+' | b'-' | b'e' | b'E'
                    )
                {
                    index += 1;
                }
                if let Some(value) = std::str::from_utf8(&content[start..index])
                    .ok()
                    .and_then(|value| value.parse::<f32>().ok())
                {
                    operands.push(value);
                }
            }
            b'a'..=b'z' | b'A'..=b'Z' | b'*' | b'\'' | b'"' => {
                let start = index;
                index += 1;
                while index < content.len()
                    && matches!(
                        content[index],
                        b'a'..=b'z' | b'A'..=b'Z' | b'*' | b'\'' | b'"'
                    )
                {
                    index += 1;
                }
                let operator = String::from_utf8_lossy(&content[start..index]);
                apply_pdf_operator(
                    &operator,
                    &operands,
                    &mut ctm,
                    &mut stack,
                    &mut path,
                    &mut parsed,
                    content,
                    &mut index,
                );
                operands.clear();
                if path.limit_hit {
                    return Err(import_path_limit_error("PDF"));
                }
            }
            _ => index += 1,
        }
    }
    parsed.paths = path.take();
    outline_pdf_text(content, &mut parsed, timer)?;
    if parsed.limit_hit {
        return Err(import_path_limit_error("PDF"));
    }
    Ok(parsed)
}

#[derive(Clone, Copy, Debug)]
struct PdfTextState {
    matrix: PdfMatrix,
    line_matrix: PdfMatrix,
    font_size: f32,
    leading: f32,
}

impl Default for PdfTextState {
    fn default() -> Self {
        Self {
            matrix: PdfMatrix::identity(),
            line_matrix: PdfMatrix::identity(),
            font_size: 12.0,
            leading: 0.0,
        }
    }
}

impl PdfTextState {
    fn reset(&mut self) {
        self.matrix = PdfMatrix::identity();
        self.line_matrix = PdfMatrix::identity();
    }

    fn next_line(&mut self) {
        self.line_matrix = self
            .line_matrix
            .concat(PdfMatrix::translation(0.0, -self.leading));
        self.matrix = self.line_matrix;
    }
}

fn outline_pdf_text(
    content: &[u8],
    parsed: &mut PdfParsed,
    timer: &ImportTimer,
) -> Result<(), String> {
    let mut numbers = Vec::new();
    let mut names = Vec::new();
    let mut strings = Vec::new();
    let mut ctm = PdfMatrix::identity();
    let mut stack = Vec::new();
    let mut text = PdfTextState::default();
    let mut font = "Helvetica".to_string();
    let mut index = 0usize;
    let mut steps = 0usize;

    while index < content.len() {
        steps += 1;
        if steps.is_multiple_of(4096) {
            timer.check()?;
        }
        let byte = content[index];
        match byte {
            b'\0' | b'\t' | b'\n' | b'\r' | b' ' | b'\x0c' => index += 1,
            b'%' => {
                while index < content.len() && content[index] != b'\n' {
                    index += 1;
                }
            }
            b'(' => {
                let (value, end) = read_pdf_string(content, index);
                strings.push(value);
                index = end;
            }
            b'<' => {
                if content.get(index + 1) == Some(&b'<') {
                    index = skip_pdf_dictionary(content, index);
                } else {
                    let (value, end) = read_pdf_hex_string(content, index);
                    strings.push(value);
                    index = end;
                }
            }
            b'/' => {
                let (value, end) = read_pdf_name(content, index);
                names.push(value);
                index = end;
            }
            b'[' => {
                index = read_pdf_array_strings(content, index, &mut strings);
            }
            b']' => index += 1,
            b'+' | b'-' | b'.' | b'0'..=b'9' => {
                let start = index;
                index += 1;
                while index < content.len()
                    && matches!(
                        content[index],
                        b'0'..=b'9' | b'.' | b'+' | b'-' | b'e' | b'E'
                    )
                {
                    index += 1;
                }
                if let Some(value) = std::str::from_utf8(&content[start..index])
                    .ok()
                    .and_then(|value| value.parse::<f32>().ok())
                {
                    numbers.push(value);
                }
            }
            b'a'..=b'z' | b'A'..=b'Z' | b'*' | b'\'' | b'"' => {
                let start = index;
                index += 1;
                while index < content.len()
                    && matches!(
                        content[index],
                        b'a'..=b'z' | b'A'..=b'Z' | b'*' | b'\'' | b'"'
                    )
                {
                    index += 1;
                }
                let operator = String::from_utf8_lossy(&content[start..index]);
                apply_pdf_text_operator(
                    &operator, &numbers, &names, &strings, &mut font, &mut text, &mut ctm,
                    &mut stack, parsed,
                );
                if parsed.limit_hit {
                    return Ok(());
                }
                numbers.clear();
                names.clear();
                strings.clear();
            }
            _ => index += 1,
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn apply_pdf_text_operator(
    operator: &str,
    numbers: &[f32],
    names: &[String],
    strings: &[String],
    font: &mut String,
    text: &mut PdfTextState,
    ctm: &mut PdfMatrix,
    stack: &mut Vec<PdfMatrix>,
    parsed: &mut PdfParsed,
) {
    let last = |count: usize| -> Option<&[f32]> {
        (numbers.len() >= count).then(|| &numbers[numbers.len() - count..])
    };
    match operator {
        "q" => stack.push(*ctm),
        "Q" => {
            if let Some(saved) = stack.pop() {
                *ctm = saved;
            }
        }
        "cm" => {
            if let Some(values) = last(6) {
                *ctm = ctm.concat(PdfMatrix {
                    a: values[0],
                    b: values[1],
                    c: values[2],
                    d: values[3],
                    e: values[4],
                    f: values[5],
                });
            }
        }
        "BT" => text.reset(),
        "Tf" => {
            if let Some(name) = names.last() {
                *font = name.clone();
            }
            if let Some(size) = numbers.last() {
                text.font_size = size.abs();
            }
        }
        "Td" => {
            if let Some(values) = last(2) {
                text.line_matrix = text
                    .line_matrix
                    .concat(PdfMatrix::translation(values[0], values[1]));
                text.matrix = text.line_matrix;
            }
        }
        "TD" => {
            if let Some(values) = last(2) {
                text.leading = -values[1];
                text.line_matrix = text
                    .line_matrix
                    .concat(PdfMatrix::translation(values[0], values[1]));
                text.matrix = text.line_matrix;
            }
        }
        "Tm" => {
            if let Some(values) = last(6) {
                text.line_matrix = PdfMatrix {
                    a: values[0],
                    b: values[1],
                    c: values[2],
                    d: values[3],
                    e: values[4],
                    f: values[5],
                };
                text.matrix = text.line_matrix;
            }
        }
        "T*" => text.next_line(),
        "Tj" => show_pdf_text(text, *ctm, strings, font, parsed),
        "'" => {
            text.next_line();
            show_pdf_text(text, *ctm, strings, font, parsed);
        }
        "\"" => {
            text.next_line();
            show_pdf_text(text, *ctm, strings, font, parsed);
        }
        "TJ" => show_pdf_text(text, *ctm, strings, font, parsed),
        _ => {}
    }
}

fn show_pdf_text(
    text: &mut PdfTextState,
    ctm: PdfMatrix,
    strings: &[String],
    font: &str,
    parsed: &mut PdfParsed,
) {
    for value in strings {
        if value.is_empty() {
            continue;
        }
        let family = pdf_font_family(font);
        if !crate::eps::font_available(family) {
            parsed.text = true;
            continue;
        }
        let Some((subpaths, advance)) = crate::eps::outline_text(value, family, text.font_size)
        else {
            parsed.text = true;
            continue;
        };
        let transform = text.matrix.concat(ctm);
        for subpath in subpaths {
            if subpath.points.len() < 2 {
                continue;
            }
            let points = subpath
                .points
                .iter()
                .map(|anchor| {
                    transform.transform(P {
                        x: anchor.pos[0],
                        y: anchor.pos[1],
                    })
                })
                .collect();
            parsed.push_path(PathShape {
                points,
                closed: subpath.closed,
            });
            if parsed.limit_hit {
                return;
            }
        }
        text.matrix = text.matrix.concat(PdfMatrix::translation(advance, 0.0));
    }
}

fn pdf_font_family(resource: &str) -> &str {
    let name = resource.trim_start_matches('/');
    if name.is_empty()
        || (name.len() > 1
            && name.starts_with('F')
            && name[1..].chars().all(|c| c.is_ascii_digit()))
    {
        "Helvetica"
    } else {
        name
    }
}

fn read_pdf_string(content: &[u8], start: usize) -> (String, usize) {
    let mut bytes = Vec::new();
    let mut depth = 0usize;
    let mut index = start + 1;
    while index < content.len() {
        match content[index] {
            b'\\' => {
                index += 1;
                if index >= content.len() {
                    break;
                }
                let escaped = content[index];
                match escaped {
                    b'n' => bytes.push(b'\n'),
                    b'r' => bytes.push(b'\r'),
                    b't' => bytes.push(b'\t'),
                    b'b' => bytes.push(8),
                    b'f' => bytes.push(12),
                    b'(' | b')' | b'\\' => bytes.push(escaped),
                    b'\n' => {}
                    b'0'..=b'7' => {
                        let mut value = escaped - b'0';
                        for _ in 0..2 {
                            let Some(next) = content.get(index + 1) else {
                                break;
                            };
                            if !(b'0'..=b'7').contains(next) {
                                break;
                            }
                            value = value.saturating_mul(8) + (next - b'0');
                            index += 1;
                        }
                        bytes.push(value);
                    }
                    _ => bytes.push(escaped),
                }
                index += 1;
            }
            b'(' => {
                depth += 1;
                bytes.push(b'(');
                index += 1;
            }
            b')' => {
                if depth == 0 {
                    return (String::from_utf8_lossy(&bytes).into_owned(), index + 1);
                }
                depth -= 1;
                bytes.push(b')');
                index += 1;
            }
            byte => {
                bytes.push(byte);
                index += 1;
            }
        }
    }
    (String::from_utf8_lossy(&bytes).into_owned(), index)
}

fn read_pdf_hex_string(content: &[u8], start: usize) -> (String, usize) {
    let mut nibbles = Vec::new();
    let mut index = start + 1;
    while index < content.len() && content[index] != b'>' {
        if let Some(value) = (content[index] as char).to_digit(16) {
            nibbles.push(value as u8);
        }
        index += 1;
    }
    let mut bytes = Vec::with_capacity(nibbles.len() / 2);
    for pair in nibbles.chunks(2) {
        let high = pair[0];
        let low = pair.get(1).copied().unwrap_or(0);
        bytes.push(high * 16 + low);
    }
    (
        String::from_utf8_lossy(&bytes).into_owned(),
        (index + 1).min(content.len()),
    )
}

fn read_pdf_name(content: &[u8], start: usize) -> (String, usize) {
    let mut index = start + 1;
    while index < content.len() && !pdf_delimiter(content[index]) {
        index += 1;
    }
    (
        String::from_utf8_lossy(&content[start + 1..index]).into_owned(),
        index,
    )
}

fn read_pdf_array_strings(content: &[u8], start: usize, strings: &mut Vec<String>) -> usize {
    let mut index = start + 1;
    while index < content.len() {
        match content[index] {
            b']' => return index + 1,
            b'(' => {
                let (value, end) = read_pdf_string(content, index);
                strings.push(value);
                index = end;
            }
            b'<' => {
                if content.get(index + 1) == Some(&b'<') {
                    index = skip_pdf_dictionary(content, index);
                } else {
                    let (value, end) = read_pdf_hex_string(content, index);
                    strings.push(value);
                    index = end;
                }
            }
            b'[' => index = read_pdf_array_strings(content, index, strings),
            _ => index += 1,
        }
    }
    index
}

#[allow(clippy::too_many_arguments)]
fn apply_pdf_operator(
    operator: &str,
    operands: &[f32],
    ctm: &mut PdfMatrix,
    stack: &mut Vec<PdfMatrix>,
    path: &mut PdfPathState,
    parsed: &mut PdfParsed,
    content: &[u8],
    index: &mut usize,
) {
    let last = |count: usize| -> Option<&[f32]> {
        (operands.len() >= count).then(|| &operands[operands.len() - count..])
    };
    match operator {
        "q" => stack.push(*ctm),
        "Q" => {
            if let Some(saved) = stack.pop() {
                *ctm = saved;
            }
        }
        "cm" => {
            if let Some(values) = last(6) {
                *ctm = ctm.concat(PdfMatrix {
                    a: values[0],
                    b: values[1],
                    c: values[2],
                    d: values[3],
                    e: values[4],
                    f: values[5],
                });
            }
        }
        "m" => {
            if let Some(values) = last(2) {
                path.start(ctm.transform(P {
                    x: values[0],
                    y: values[1],
                }));
            }
        }
        "l" => {
            if let Some(values) = last(2) {
                path.line(ctm.transform(P {
                    x: values[0],
                    y: values[1],
                }));
            }
        }
        "c" => {
            if let Some(values) = last(6) {
                let p0 = path
                    .current
                    .as_ref()
                    .and_then(|current| current.points.last().copied());
                let Some(p0) = p0 else { return };
                let p1 = ctm.transform(P {
                    x: values[0],
                    y: values[1],
                });
                let p2 = ctm.transform(P {
                    x: values[2],
                    y: values[3],
                });
                let p3 = ctm.transform(P {
                    x: values[4],
                    y: values[5],
                });
                for step in 1..=16 {
                    let t = step as f32 / 16.0;
                    let one_minus = 1.0 - t;
                    path.line(P {
                        x: one_minus.powi(3) * p0.x
                            + 3.0 * one_minus.powi(2) * t * p1.x
                            + 3.0 * one_minus * t * t * p2.x
                            + t.powi(3) * p3.x,
                        y: one_minus.powi(3) * p0.y
                            + 3.0 * one_minus.powi(2) * t * p1.y
                            + 3.0 * one_minus * t * t * p2.y
                            + t.powi(3) * p3.y,
                    });
                }
            }
        }
        "v" => {
            if let Some(values) = last(4) {
                let Some(p0) = path
                    .current
                    .as_ref()
                    .and_then(|current| current.points.last().copied())
                else {
                    return;
                };
                let p1 = ctm.transform(P {
                    x: values[0],
                    y: values[1],
                });
                let p2 = ctm.transform(P {
                    x: values[2],
                    y: values[3],
                });
                for step in 1..=16 {
                    let t = step as f32 / 16.0;
                    let one_minus = 1.0 - t;
                    path.line(P {
                        x: one_minus.powi(3) * p0.x
                            + 3.0 * one_minus.powi(2) * t * p0.x
                            + 3.0 * one_minus * t * t * p1.x
                            + t.powi(3) * p2.x,
                        y: one_minus.powi(3) * p0.y
                            + 3.0 * one_minus.powi(2) * t * p0.y
                            + 3.0 * one_minus * t * t * p1.y
                            + t.powi(3) * p2.y,
                    });
                }
            }
        }
        "y" => {
            if let Some(values) = last(4) {
                let Some(p0) = path
                    .current
                    .as_ref()
                    .and_then(|current| current.points.last().copied())
                else {
                    return;
                };
                let p1 = ctm.transform(P {
                    x: values[0],
                    y: values[1],
                });
                let p2 = ctm.transform(P {
                    x: values[2],
                    y: values[3],
                });
                for step in 1..=16 {
                    let t = step as f32 / 16.0;
                    let one_minus = 1.0 - t;
                    path.line(P {
                        x: one_minus.powi(3) * p0.x
                            + 3.0 * one_minus.powi(2) * t * p1.x
                            + 3.0 * one_minus * t * t * p2.x
                            + t.powi(3) * p2.x,
                        y: one_minus.powi(3) * p0.y
                            + 3.0 * one_minus.powi(2) * t * p1.y
                            + 3.0 * one_minus * t * t * p2.y
                            + t.powi(3) * p2.y,
                    });
                }
            }
        }
        "re" => {
            if let Some(values) = last(4) {
                let x = values[0];
                let y = values[1];
                let w = values[2];
                let h = values[3];
                path.rectangle([
                    ctm.transform(P { x, y }),
                    ctm.transform(P { x: x + w, y }),
                    ctm.transform(P { x: x + w, y: y + h }),
                    ctm.transform(P { x, y: y + h }),
                ]);
            }
        }
        "h" => path.close(),
        "S" | "n" => path.paint(),
        "f" | "F" | "f*" | "B" | "B*" => {
            path.close();
            path.paint();
        }
        "s" | "b" | "b*" => {
            path.close();
            path.paint();
        }
        "W" | "W*" => parsed.clipping = true,
        "BT" | "Tj" | "TJ" | "'" | "\"" => {}
        "Do" => {
            parsed.images = true;
            parsed.forms = true;
        }
        "sh" => parsed.shading = true,
        "BI" => {
            parsed.images = true;
            if let Some(end) = find_bytes(content, b"EI", *index) {
                *index = end + 2;
            }
        }
        _ => {}
    }
}

fn pdf_delimiter(byte: u8) -> bool {
    matches!(
        byte,
        b'\0'
            | b'\t'
            | b'\n'
            | b'\r'
            | b' '
            | b'('
            | b')'
            | b'<'
            | b'>'
            | b'['
            | b']'
            | b'{'
            | b'}'
            | b'/'
            | b'%'
    )
}

fn skip_pdf_string(bytes: &[u8], start: usize) -> usize {
    let mut depth = 0usize;
    let mut index = start;
    while index < bytes.len() {
        match bytes[index] {
            b'\\' => index += 2,
            b'(' => {
                depth += 1;
                index += 1;
            }
            b')' => {
                depth = depth.saturating_sub(1);
                index += 1;
                if depth == 0 {
                    return index;
                }
            }
            _ => index += 1,
        }
    }
    index
}

fn skip_pdf_hex(bytes: &[u8], start: usize) -> usize {
    let mut index = start + 1;
    while index < bytes.len() {
        if bytes[index] == b'>' {
            return index + 1;
        }
        index += 1;
    }
    index
}

fn skip_pdf_dictionary(bytes: &[u8], start: usize) -> usize {
    let mut depth = 0usize;
    let mut index = start;
    while index < bytes.len() {
        if bytes.get(index..index + 2) == Some(b"<<") {
            depth += 1;
            index += 2;
        } else if bytes.get(index..index + 2) == Some(b">>") {
            depth = depth.saturating_sub(1);
            index += 2;
            if depth == 0 {
                return index;
            }
        } else {
            index += 1;
        }
    }
    index
}

fn skip_pdf_array(bytes: &[u8], start: usize) -> usize {
    let mut depth = 0usize;
    let mut index = start;
    while index < bytes.len() {
        match bytes[index] {
            b'(' => index = skip_pdf_string(bytes, index),
            b'<' => {
                index = if bytes.get(index + 1) == Some(&b'<') {
                    skip_pdf_dictionary(bytes, index)
                } else {
                    skip_pdf_hex(bytes, index)
                }
            }
            b'[' => {
                depth += 1;
                index += 1;
            }
            b']' => {
                depth = depth.saturating_sub(1);
                index += 1;
                if depth == 0 {
                    return index;
                }
            }
            _ => index += 1,
        }
    }
    index
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADER: &str = "0\nSECTION\n2\nHEADER\n9\n$INSUNITS\n70\n4\n0\nENDSEC\n";

    fn pdf_path(doc: &CanvasDoc) -> &VectorPath {
        let id = doc.active_layer_id;
        let layer = doc.layer(id).expect("layer");
        let editor_core::LayerKind::Vector(vector) = &layer.kind else {
            panic!("expected vector layer");
        };
        let VectorContent::Path { path, .. } = &vector.content else {
            panic!("expected path");
        };
        path
    }

    fn square_dxf() -> String {
        format!(
            "{HEADER}0\nSECTION\n2\nENTITIES\n0\nLWPOLYLINE\n8\n0\n90\n4\n70\n1\n10\n0\n20\n0\n10\n10\n20\n0\n10\n10\n20\n10\n10\n0\n20\n10\n0\nENDSEC\n0\nEOF\n"
        )
    }

    #[test]
    fn reads_a_closed_lwpolyline() {
        let imported = import_dxf_str(&square_dxf(), "square.dxf").expect("import");
        assert_eq!(imported.warnings.len(), 0);
        assert_eq!(imported.doc.width, 10);
        assert_eq!(imported.doc.height, 10);
        assert_eq!(imported.doc.dpi, 25.4);
        let id = imported.doc.active_layer_id;
        let layer = imported.doc.layer(id).expect("layer");
        let editor_core::LayerKind::Vector(vector) = &layer.kind else {
            panic!("expected vector layer");
        };
        let VectorContent::Path { path, .. } = &vector.content else {
            panic!("expected path");
        };
        assert_eq!(path.subpaths.len(), 1);
        assert!(path.subpaths[0].closed);
    }

    #[test]
    fn converts_inches_to_millimetres() {
        let dxf = square_dxf().replace("70\n4", "70\n1");
        let imported = import_dxf_str(&dxf, "inches.dxf").expect("import");
        assert_eq!(imported.doc.width, 254);
        assert_eq!(imported.doc.height, 254);
    }

    #[test]
    fn reads_lines_and_reports_unsupported_entities() {
        let dxf = format!(
            "{HEADER}0\nSECTION\n2\nENTITIES\n0\nLINE\n10\n0\n20\n0\n11\n20\n21\n0\n0\nTEXT\n10\n1\n20\n1\n1\nhello\n0\nENDSEC\n0\nEOF\n"
        );
        let imported = import_dxf_str(&dxf, "line.dxf").expect("import");
        assert_eq!(imported.warnings.len(), 1);
        assert!(imported.warnings[0].contains("TEXT"));
        assert!(imported.doc.width >= 20);
    }

    #[test]
    fn reads_circles_and_arcs() {
        let dxf = format!(
            "{HEADER}0\nSECTION\n2\nENTITIES\n0\nCIRCLE\n10\n10\n20\n10\n40\n5\n0\nARC\n10\n10\n20\n10\n40\n5\n50\n0\n51\n90\n0\nENDSEC\n0\nEOF\n"
        );
        let imported = import_dxf_str(&dxf, "circle.dxf").expect("import");
        let id = imported.doc.active_layer_id;
        let layer = imported.doc.layer(id).expect("layer");
        let editor_core::LayerKind::Vector(vector) = &layer.kind else {
            panic!("expected vector layer");
        };
        let VectorContent::Path { path, .. } = &vector.content else {
            panic!("expected path");
        };
        assert_eq!(path.subpaths.len(), 2);
        assert!(path.subpaths[0].closed);
        assert!(!path.subpaths[1].closed);
    }

    #[test]
    fn rejects_an_empty_entities_section() {
        let dxf = format!("{HEADER}0\nSECTION\n2\nENTITIES\n0\nENDSEC\n");
        assert!(import_dxf_str(&dxf, "empty.dxf").is_err());
    }

    fn pdf_with_stream(dictionary: &str, stream: &[u8]) -> Vec<u8> {
        let mut out = b"%PDF-1.4\n4 0 obj\n".to_vec();
        out.extend_from_slice(dictionary.as_bytes());
        out.extend_from_slice(b"\nstream\n");
        out.extend_from_slice(stream);
        out.extend_from_slice(b"\nendstream\nendobj\n%%EOF\n");
        out
    }

    #[test]
    fn malformed_pdf_streams_are_skipped_without_panicking() {
        let cases: &[&[u8]] = &[
            b"(unterminated string",
            b"<00ff",
            b"[1 2 3",
            b"<< /Length 4 /Kids [1 0 R",
            b"BT (unterminated) Tj",
            b"0 0 m 1 1 l 2 2 l S",
            b"\xff\xfe\x00garbage",
            b"<< /Filter /FlateDecode >> stream not-zlib endstream",
        ];
        let timer = ImportTimer::new("PDF");
        for content in cases {
            let _ = parse_pdf_content(content, crate::limits::MAX_IMPORT_PATHS, &timer);
            let pdf = pdf_with_stream(&format!("<< /Length {} >>", content.len()), content);
            let _ = import_pdf_bytes(&pdf, "fuzz.pdf");
        }

        let truncated = b"%PDF-1.4\n4 0 obj\n<< /Length 999 >>\nstream\n(truncated".to_vec();
        assert!(import_pdf_bytes(&truncated, "truncated.pdf").is_err());
    }

    #[test]
    fn a_compact_dxf_stops_at_the_path_limit_while_collecting() {
        let mut text = String::from("0\nSECTION\n2\nENTITIES\n");
        for _ in 0..=crate::limits::MAX_IMPORT_PATHS {
            text.push_str("0\nLINE\n8\n0\n10\n0\n20\n0\n11\n1\n21\n1\n");
        }
        text.push_str("0\nENDSEC\n0\nEOF\n");

        let error = import_dxf_str(&text, "many.dxf").expect_err("the path limit stops the import");

        assert!(error.contains("path import limit"), "{error}");
    }

    #[test]
    fn a_compact_dxf_polyline_stops_at_the_point_limit_before_the_path_limit() {
        let dxf = format!(
            "{HEADER}0\nSECTION\n2\nENTITIES\n0\nLWPOLYLINE\n90\n{}\n70\n0\n10\n0\n20\n0\n10\n1\n20\n1\n0\nENDSEC\n0\nEOF\n",
            crate::limits::MAX_IMPORT_POINTS_PER_PATH + 1
        );

        let error = import_dxf_str(&dxf, "long-polyline.dxf")
            .expect_err("the per-path point limit stops the import");

        assert!(error.contains("point per path import limit"), "{error}");
    }

    #[test]
    fn a_compact_dxf_spline_stops_at_the_point_limit_before_the_path_limit() {
        let dxf = format!(
            "{HEADER}0\nSECTION\n2\nENTITIES\n0\nSPLINE\n72\n{}\n10\n0\n20\n0\n10\n1\n20\n1\n0\nENDSEC\n0\nEOF\n",
            crate::limits::MAX_IMPORT_POINTS_PER_PATH + 1
        );

        let error = import_dxf_str(&dxf, "long-spline.dxf")
            .expect_err("the per-path point limit stops the import");

        assert!(error.contains("point per path import limit"), "{error}");
    }

    #[test]
    fn an_expired_pdf_timer_stops_the_parser() {
        let timer = ImportTimer::with_timeout("PDF", std::time::Duration::ZERO);

        let error = parse_pdf_content(b"0 0 m 1 1 l S", crate::limits::MAX_IMPORT_PATHS, &timer)
            .expect_err("the deadline has passed");

        assert!(error.contains("longer than"), "{error}");
    }

    #[test]
    fn a_compact_pdf_stops_at_the_path_limit_while_collecting() {
        let mut stream = String::new();
        for _ in 0..=crate::limits::MAX_IMPORT_PATHS {
            stream.push_str("0 0 1 1 re f\n");
        }
        let pdf = pdf_with_stream(
            &format!("<< /Length {} >>", stream.len()),
            stream.as_bytes(),
        );

        let error =
            import_pdf_bytes(&pdf, "many.pdf").expect_err("the path limit stops the import");

        assert!(error.contains("path import limit"), "{error}");
    }

    #[test]
    fn malformed_dxf_inputs_are_rejected_without_panicking() {
        let cases = [
            "",
            "0\n",
            "0\nSECTION\n",
            "0\nSECTION\n2\nENTITIES\n0\nLINE\n10\nnot-a-number\n",
            "0\nSECTION\n2\nENTITIES\n0\nCIRCLE\n40\n-5\n0\nENDSEC\n",
            "0\nSECTION\n2\nENTITIES\n0\nARC\n50\n0\n51\n0\n0\nENDSEC\n",
        ];
        for dxf in cases {
            let _ = import_dxf_str(dxf, "fuzz.dxf");
        }
    }

    #[test]
    fn reads_pdf_path_operators_and_converts_points_to_millimetres() {
        let pdf = pdf_with_stream("<< /Length 34 >>", b"0 0 m 100 0 l 100 50 l 0 50 l h S");
        let imported = import_pdf_bytes(&pdf, "square.pdf").expect("import");
        assert_eq!(imported.doc.width, 36);
        assert_eq!(imported.doc.height, 18);
        let id = imported.doc.active_layer_id;
        let layer = imported.doc.layer(id).expect("layer");
        let editor_core::LayerKind::Vector(vector) = &layer.kind else {
            panic!("expected vector layer");
        };
        let VectorContent::Path { path, .. } = &vector.content else {
            panic!("expected path");
        };
        assert_eq!(path.subpaths.len(), 1);
        assert!(path.subpaths[0].closed);
    }

    #[test]
    fn reads_flate_compressed_pdf_content_streams() {
        use flate2::Compression;
        use flate2::write::ZlibEncoder;
        use std::io::Write;

        let content = b"0 0 m 100 0 l 100 50 l 0 50 l h S";
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(content).expect("compress");
        let compressed = encoder.finish().expect("finish");
        let pdf = pdf_with_stream(
            &format!("<< /Length {} /Filter /FlateDecode >>", compressed.len()),
            &compressed,
        );
        let imported = import_pdf_bytes(&pdf, "compressed.pdf").expect("import");
        assert_eq!(imported.doc.width, 36);
    }

    #[test]
    fn outlines_pdf_text_without_dropping_paths() {
        if editor_core::list_system_font_families().is_empty() {
            return;
        }
        let pdf = pdf_with_stream(
            "<< /Length 50 >>",
            b"BT /F1 12 Tf 10 10 Td (hello) Tj ET 0 0 m 20 0 l 20 20 l 0 20 l h S",
        );
        let imported = import_pdf_bytes(&pdf, "text.pdf").expect("import");

        assert!(
            !imported
                .warnings
                .iter()
                .any(|warning| warning.contains("text")),
            "{:?}",
            imported.warnings
        );
        let subpaths = &pdf_path(&imported.doc).subpaths;
        assert!(subpaths.len() > 1, "the rectangle and outlined text");
    }

    #[test]
    fn outlines_pdf_text_with_its_rotation() {
        if editor_core::list_system_font_families().is_empty() {
            return;
        }
        let upright_content =
            b"BT /F1 20 Tf 0 0 0 1 10 20 Tm (H) Tj ET 0 0 m 20 0 l 20 20 l 0 20 l h S";
        let upright = pdf_with_stream(
            &format!("<< /Length {} >>", upright_content.len()),
            upright_content,
        );
        let rotated_content =
            b"BT /F1 20 Tf 0.866 0.5 -0.5 0.866 10 20 Tm (H) Tj ET 0 0 m 20 0 l 20 20 l 0 20 l h S";
        let rotated = pdf_with_stream(
            &format!("<< /Length {} >>", rotated_content.len()),
            rotated_content,
        );
        let upright = import_pdf_bytes(&upright, "upright.pdf").expect("upright text");
        let rotated = import_pdf_bytes(&rotated, "rotated.pdf").expect("rotated text");
        let upright_path = pdf_path(&upright.doc);
        let rotated_path = pdf_path(&rotated.doc);

        assert!(upright_path.subpaths.len() > 1, "the path and the glyph");
        assert_eq!(upright_path.subpaths.len(), rotated_path.subpaths.len());
        let upright_points: Vec<_> = upright_path.subpaths[1]
            .points
            .iter()
            .map(|point| point.pos)
            .collect();
        let rotated_points: Vec<_> = rotated_path.subpaths[1]
            .points
            .iter()
            .map(|point| point.pos)
            .collect();
        assert_ne!(upright_points, rotated_points, "rotation moves the glyphs");
    }

    #[test]
    fn missing_pdf_font_warns_and_keeps_the_path() {
        let pdf = pdf_with_stream(
            "<< /Length 48 >>",
            b"BT /DefinitelyMissingFont 20 Tf 10 20 Td (H) Tj ET 0 0 m 20 0 l 20 20 l 0 20 l h S",
        );
        let imported = import_pdf_bytes(&pdf, "missing-font.pdf").expect("the path imports");

        assert!(
            imported
                .warnings
                .iter()
                .any(|warning| warning.contains("font")),
            "{:?}",
            imported.warnings
        );
        let subpaths = &pdf_path(&imported.doc).subpaths;
        assert_eq!(subpaths.len(), 1, "the rectangle is still cut");
        assert!(subpaths[0].closed);
    }

    #[test]
    fn pdf_text_does_not_replace_the_existing_path() {
        if editor_core::list_system_font_families().is_empty() {
            return;
        }
        let pdf = pdf_with_stream(
            "<< /Length 52 >>",
            b"BT /F1 20 Tf 0 0 0 1 30 20 Tm (H) Tj ET 0 0 m 20 0 l 20 20 l 0 20 l h S",
        );
        let imported = import_pdf_bytes(&pdf, "path-and-text.pdf").expect("import");
        let subpaths = &pdf_path(&imported.doc).subpaths;

        assert!(subpaths.len() > 1, "the path and outlined text");
        assert!(subpaths[0].closed);
        assert_eq!(subpaths[0].points.len(), 4, "the path keeps its corners");
    }
}

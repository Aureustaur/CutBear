//! EPS and PostScript path import.
//!
//! A PostScript file is a program, not a data format, so this reads the
//! subset that cutter artwork uses: the path builders, the graphics-state
//! transforms, and the paint operators that decide which subpaths the blade
//! follows. Cubic curves stay exact Bezier anchors, so an EPS cut follows the
//! artwork's true curves instead of tracing a raster companion.
//!
//! Page setup and procedure aliases are followed, paint colours split the
//! artwork into one layer per colour so each can be cut on its own vinyl, and
//! operators this build does not draw are skipped. Images, shadings, and clipping cannot be represented as
//! cutter geometry and are reported once each; `arc`, `arcn`, `arct`, and
//! `arcto` become cubic Bezier curves, so circles and rounded corners keep
//! their shape. `findfont`, `scalefont`, and `setfont` select a font, and
//! `show` outlines its string as the font's true glyph curves.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

use cosmic_text::{
    Attrs, Buffer, Command as GlyphCommand, Family, FontSystem, Metrics, Shaping, Style,
    SwashCache, Weight,
};

use editor_core::{
    Affine2D, AnchorPoint, CanvasDoc, ColorRgba8, HistoryStack, PaintTarget, VectorContent,
    VectorFill, VectorPath, VectorSubpath,
};

use crate::limits::{
    ImportTimer, MAX_IMPORT_POINTS_PER_PATH, check_import_byte_len, check_import_points,
    check_import_size, import_path_limit_error, import_path_point_limit_error,
};

/// PostScript points per millimetre: the format measures in 1/72 inch.
const MM_PER_POINT: f32 = 25.4 / 72.0;

/// Largest document dimension, matching the importer's raster limit.
const MAX_DOCUMENT_DIM: f32 = 16_384.0;

/// An EPS or PostScript import and the warnings collected while reading it.
#[derive(Clone, Debug)]
pub struct EpsImport {
    /// Ready-to-cut document in millimetre-scaled document pixels.
    pub doc: CanvasDoc,
    /// Images, clipping, or shadings that were skipped.
    pub warnings: Vec<String>,
}

/// Reads an EPS or PostScript file and builds a document whose curves stay
/// exactly as the file describes them.
pub fn load_eps(path: &Path) -> Result<EpsImport, String> {
    check_import_size(path, "PostScript")?;
    let text = std::fs::read_to_string(path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::InvalidData {
            format!(
                "failed to read the PostScript file: {error}; binary EPS is not supported, save it as PostScript text"
            )
        } else {
            format!("failed to read the PostScript file: {error}")
        }
    })?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("Untitled.eps")
        .to_string();
    import_eps_str(&text, &name)
}

/// Parses PostScript text. Exposed for tests and callers that already have
/// the file contents in memory.
///
/// The page from `%%BoundingBox` or `%%HiResBoundingBox` is used when it is
/// present, so an imported sheet keeps the artwork's place on the page. Only
/// painted paths are imported: a path that is never filled or stroked would
/// not print either.
pub fn import_eps_str(text: &str, name: &str) -> Result<EpsImport, String> {
    check_import_byte_len(text.len(), "PostScript")?;
    if !text.starts_with("%!") {
        return Err("the file does not start with a PostScript header".to_string());
    }
    let page = page_bounds(text);
    let timer = ImportTimer::new("PostScript");
    let mut parser = Parser::new();
    parser.run(text, &timer)?;
    if parser.limit_hit {
        return Err(import_path_limit_error("PostScript"));
    }
    if parser.point_limit_hit {
        return Err(import_path_point_limit_error("PostScript"));
    }
    check_import_points(
        parser
            .paints
            .iter()
            .flat_map(|paint| &paint.parts)
            .map(|part| part.points.len())
            .sum(),
        "PostScript",
    )?;
    if parser.paints.is_empty() {
        return Err(
            "the PostScript file contains no supported vector paths; outline text and flatten images first"
                .to_string(),
        );
    }
    let (shapes, skipped_page_background) = strip_page_background(parser.paints, page);
    if shapes.is_empty() {
        return Err(
            "the PostScript file only paints its white page background, so there is no artwork to cut"
                .to_string(),
        );
    }
    let mut warnings = parser.warnings;
    if skipped_page_background {
        warnings.push("The white page background was skipped; it is not cut".to_string());
    }
    let doc = build_document(name, shapes, page)?;
    Ok(EpsImport { doc, warnings })
}

/// One scanned token. Numbers feed the operand stack; words are operators.
#[derive(Clone, Debug, PartialEq)]
enum Token {
    Number(f32),
    /// A literal name such as `/m`.
    Name(String),
    /// An operator or a bare word such as `moveto`.
    Word(String),
    /// A decoded string operand, which `show` outlines as glyph curves.
    Text(String),
    /// An array, dictionary, or other operand this build does not use.
    Other,
    ProcStart,
    ProcEnd,
}

/// A PostScript font selected by `findfont`, `scalefont`, and `setfont`.
#[derive(Clone, Debug)]
struct Font {
    family: String,
    size: f32,
}

/// One painted subpath with the colour that painted it.
struct PaintedShape {
    subpath: VectorSubpath,
    color: ColorRgba8,
}

/// The subpaths of one paint operation, all painted with the same colour.
struct PaintGroup {
    color: ColorRgba8,
    parts: Vec<VectorSubpath>,
}

impl PaintGroup {
    /// The group's subpaths as independently coloured shapes.
    fn into_shapes(self) -> Vec<PaintedShape> {
        let color = self.color;
        self.parts
            .into_iter()
            .map(|subpath| PaintedShape { subpath, color })
            .collect()
    }
}

struct Parser {
    /// Current transformation matrix, applied to every point as it is added.
    ctm: Affine2D,
    /// Saved matrix and paint colour for `gsave` and `grestore`.
    saved: Vec<(Affine2D, ColorRgba8)>,
    /// Paint colour set by the most recent `setgray` or `setrgbcolor`.
    color: ColorRgba8,
    /// Open subpath of the current path.
    current: Option<VectorSubpath>,
    /// First point of the current subpath, for `closepath`.
    start: [f32; 2],
    /// Current point, which a new subpath starts from.
    last: [f32; 2],
    /// Subpaths of the path being built, painted by the next `fill` or
    /// `stroke` with whatever colour is set then.
    path_parts: Vec<VectorSubpath>,
    /// Paint operations with their colours, in file order.
    paints: Vec<PaintGroup>,
    /// Set when the path ceiling stopped further shapes from being stored.
    limit_hit: bool,
    /// Set when one subpath reached the per-path point ceiling.
    point_limit_hit: bool,
    warnings: Vec<String>,
    /// Single-operator procedure names from the file's own prolog.
    aliases: HashMap<String, String>,
    /// Recent literal names, used by `findfont` and font definitions.
    names: Vec<String>,
    /// Fonts defined in the file, as `/F1 /Helvetica findfont 12 scalefont def`.
    fonts: HashMap<String, Font>,
    /// Font built by `findfont` and `scalefont`, waiting for `setfont`.
    pending_font: Option<Font>,
    /// Font selected by `setfont`.
    font: Option<Font>,
    /// String operand waiting for `show`.
    pending_text: Option<String>,
}

impl Parser {
    fn new() -> Self {
        Self {
            ctm: Affine2D::IDENTITY,
            saved: Vec::new(),
            color: ColorRgba8::BLACK,
            path_parts: Vec::new(),
            paints: Vec::new(),
            current: None,
            start: [0.0, 0.0],
            last: [0.0, 0.0],
            limit_hit: false,
            point_limit_hit: false,
            warnings: Vec::new(),
            aliases: HashMap::new(),
            names: Vec::new(),
            fonts: HashMap::new(),
            pending_font: None,
            font: None,
            pending_text: None,
        }
    }

    fn run(&mut self, text: &str, timer: &ImportTimer) -> Result<(), String> {
        let tokens = tokenize(text, timer)?;
        self.collect_aliases(&tokens);
        let mut stack: Vec<f32> = Vec::new();
        for (step, token) in tokens.iter().enumerate() {
            if step.is_multiple_of(4096) {
                timer.check()?;
            }
            if self.limit_hit {
                return Ok(());
            }
            match token {
                Token::Number(value) => stack.push(*value),
                Token::Text(text) => self.pending_text = Some(text.clone()),
                // Names stack as operands for findfont and font
                // definitions; arrays and procedure delimiters are never
                // executed.
                Token::Name(name) => {
                    self.names.push(name.clone());
                    if self.names.len() > 4 {
                        self.names.remove(0);
                    }
                }
                Token::Other | Token::ProcStart | Token::ProcEnd => {}
                Token::Word(word) => {
                    let operator = self
                        .aliases
                        .get(word)
                        .cloned()
                        .unwrap_or_else(|| word.clone());
                    self.operator(&operator, &mut stack);
                    if self.limit_hit {
                        return Ok(());
                    }
                }
            }
        }
        Ok(())
    }

    /// Records `/m { moveto } bind def` style aliases. Illustrator writes
    /// its paths through these one-operator procedures.
    fn collect_aliases(&mut self, tokens: &[Token]) {
        let mut index = 0;
        while index + 3 < tokens.len() {
            let Token::Name(name) = &tokens[index] else {
                index += 1;
                continue;
            };
            if tokens[index + 1] != Token::ProcStart {
                index += 1;
                continue;
            }
            let Token::Word(operator) = &tokens[index + 2] else {
                index += 1;
                continue;
            };
            if tokens[index + 3] != Token::ProcEnd {
                index += 1;
                continue;
            }
            let mut next = index + 4;
            if matches!(tokens.get(next), Some(Token::Word(word)) if word == "bind") {
                next += 1;
            }
            if matches!(tokens.get(next), Some(Token::Word(word)) if word == "def") {
                self.aliases.insert(name.clone(), operator.clone());
                index = next + 1;
            } else {
                index += 1;
            }
        }
    }

    fn operator(&mut self, name: &str, stack: &mut Vec<f32>) {
        if let Some(font) = self.fonts.get(name).cloned() {
            self.pending_font = Some(font);
            return;
        }
        match name {
            "moveto" => {
                if let Some(values) = take(stack, 2) {
                    self.move_to([values[0], values[1]]);
                }
            }
            "rmoveto" => {
                if let Some(values) = take(stack, 2) {
                    let last = self.last;
                    self.move_to([last[0] + values[0], last[1] + values[1]]);
                }
            }
            "lineto" => {
                if let Some(values) = take(stack, 2) {
                    self.line_to([values[0], values[1]]);
                }
            }
            "rlineto" => {
                if let Some(values) = take(stack, 2) {
                    let last = self.last;
                    self.line_to([last[0] + values[0], last[1] + values[1]]);
                }
            }
            "curveto" => {
                if let Some(values) = take(stack, 6) {
                    self.curve_to(
                        [values[0], values[1]],
                        [values[2], values[3]],
                        [values[4], values[5]],
                    );
                }
            }
            "rcurveto" => {
                if let Some(values) = take(stack, 6) {
                    let last = self.last;
                    self.curve_to(
                        [last[0] + values[0], last[1] + values[1]],
                        [last[0] + values[2], last[1] + values[3]],
                        [last[0] + values[4], last[1] + values[5]],
                    );
                }
            }
            "closepath" => self.close(),
            "newpath" => {
                self.current = None;
                self.path_parts.clear();
            }
            // `fill` closes each open subpath the way the paint operator
            // does; `b` is the same with a stroke, which does not change
            // the cut.
            "fill" | "eofill" | "f" | "F" | "b" | "B" => self.paint(true),
            "stroke" | "S" | "s" => self.paint(false),
            // A no-paint path never marks the page.
            "n" | "N" => {
                self.current = None;
                self.path_parts.clear();
            }
            "gsave" => self.saved.push((self.ctm, self.color)),
            "grestore" => {
                if let Some((ctm, color)) = self.saved.pop() {
                    self.ctm = ctm;
                    self.color = color;
                }
            }
            "translate" => {
                if let Some(values) = take(stack, 2) {
                    self.concat(Affine2D {
                        tx: values[0],
                        ty: values[1],
                        ..Affine2D::IDENTITY
                    });
                }
            }
            "scale" => {
                if let Some(values) = take(stack, 2) {
                    self.concat(Affine2D {
                        sx: values[0],
                        sy: values[1],
                        ..Affine2D::IDENTITY
                    });
                }
            }
            "rotate" => {
                if let Some(values) = take(stack, 1) {
                    let (sin, cos) = values[0].to_radians().sin_cos();
                    self.concat(Affine2D {
                        sx: cos,
                        ky: sin,
                        kx: -sin,
                        sy: cos,
                        ..Affine2D::IDENTITY
                    });
                }
            }
            "concat" => {
                if let Some(values) = take(stack, 6) {
                    self.concat(postscript_matrix(&values));
                }
            }
            "setmatrix" => {
                if let Some(values) = take(stack, 6) {
                    self.ctm = postscript_matrix(&values);
                }
            }
            // Paint colours select the layer a shape joins, so one colour can
            // be cut from one vinyl and the next from another.
            "setgray" => {
                if let Some(values) = take(stack, 1) {
                    self.color = gray_color(values[0]);
                }
            }
            "setrgbcolor" => {
                if let Some(values) = take(stack, 3) {
                    self.color = rgb_color(values[0], values[1], values[2]);
                }
            }
            "setcmykcolor" => {
                if let Some(values) = take(stack, 4) {
                    self.color = cmyk_color(values[0], values[1], values[2], values[3]);
                }
            }
            "sethsbcolor" => self.warn("PostScript hsb colours are read as their grey value"),
            "findfont" => {
                if let Some(family) = self.names.last() {
                    self.pending_font = Some(Font {
                        family: family.clone(),
                        size: 1.0,
                    });
                }
            }
            "scalefont" => {
                if let (Some(font), Some(values)) = (self.pending_font.as_mut(), take(stack, 1)) {
                    font.size = values[0];
                }
            }
            "setfont" => {
                if let Some(font) = self.pending_font.take() {
                    self.font = Some(font);
                }
            }
            "def" => {
                if let Some(font) = self.pending_font.clone()
                    && self.names.len() >= 2
                {
                    let defined = self.names[self.names.len() - 2].clone();
                    self.fonts.insert(defined, font);
                }
                self.names.clear();
            }
            "show" => {
                if let Some(text) = self.pending_text.take() {
                    self.show_text(&text);
                }
            }
            "ashow" | "widthshow" | "awidthshow" | "kshow" | "xshow" | "yshow" | "xyshow"
            | "glyphshow" => {
                self.warn(
                    "PostScript ashow, widthshow, kshow, and show-variants are not converted; use show",
                );
            }
            "image" | "colorimage" | "imagemask" => {
                self.warn("PostScript images are not cuttable and were skipped");
            }
            "shfill" => self.warn("PostScript shadings are not cuttable and were skipped"),
            "clip" | "eoclip" => {
                self.warn("PostScript clipping paths were ignored; clipped artwork may extend past its clip");
            }
            "arc" | "arcn" => {
                if let Some(values) = take(stack, 5) {
                    let clockwise = name == "arcn";
                    let mut sweep = values[4] - values[3];
                    // An end angle past the start angle adds a turn the
                    // other way; an equal angle is a full circle.
                    if if clockwise {
                        sweep >= 0.0
                    } else {
                        sweep <= 0.0
                    } {
                        sweep += if clockwise { -360.0 } else { 360.0 };
                    }
                    self.draw_arc([values[0], values[1]], values[2], values[3], sweep);
                }
            }
            "arct" | "arcto" => {
                if let Some(values) = take(stack, 5) {
                    let tangents =
                        self.arct_arc([values[0], values[1]], [values[2], values[3]], values[4]);
                    if name == "arcto"
                        && let Some((first, second)) = tangents
                    {
                        stack.extend([first[0], first[1], second[0], second[1]]);
                    }
                }
            }
            _ => {}
        }
    }

    /// Outlines `show` text in the current font at the current point and
    /// advances past it, the way PostScript paints the glyphs.
    fn show_text(&mut self, text: &str) {
        let Some(font) = self.font.clone() else {
            self.warn(
                "PostScript text needs a font: use findfont, scalefont, and setfont before show",
            );
            return;
        };
        let Some((subpaths, advance)) = outline_text(text, &font.family, font.size) else {
            self.warn(&format!(
                "PostScript font {} was not found; its text was skipped",
                font.family
            ));
            return;
        };
        let origin = self.last;
        // `show` paints the glyphs immediately, with the colour set now.
        let mut parts = Vec::new();
        for subpath in subpaths {
            let points = subpath
                .points
                .iter()
                .map(|anchor| {
                    let pos = self.map([origin[0] + anchor.pos[0], origin[1] + anchor.pos[1]]);
                    let mut mapped = AnchorPoint::corner(pos[0], pos[1]);
                    mapped.handle_in = self.map([
                        origin[0] + anchor.handle_in[0],
                        origin[1] + anchor.handle_in[1],
                    ]);
                    mapped.handle_out = self.map([
                        origin[0] + anchor.handle_out[0],
                        origin[1] + anchor.handle_out[1],
                    ]);
                    mapped
                })
                .collect();
            parts.push(VectorSubpath {
                points,
                closed: subpath.closed,
            });
        }
        if !parts.is_empty() {
            if self.paints.len() >= crate::limits::MAX_IMPORT_PATHS {
                self.limit_hit = true;
                return;
            }
            self.paints.push(PaintGroup {
                color: self.color,
                parts,
            });
        }
        // Text advances along its baseline in user space.
        self.last = [origin[0] + advance, origin[1]];
    }

    fn warn(&mut self, message: &str) {
        if !self.warnings.iter().any(|existing| existing == message) {
            self.warnings.push(message.to_string());
        }
    }

    fn concat(&mut self, matrix: Affine2D) {
        self.ctm = then(self.ctm, matrix);
    }

    fn map(&self, point: [f32; 2]) -> [f32; 2] {
        let ctm = self.ctm;
        [
            ctm.sx * point[0] + ctm.kx * point[1] + ctm.tx,
            ctm.ky * point[0] + ctm.sy * point[1] + ctm.ty,
        ]
    }

    fn move_to(&mut self, point: [f32; 2]) {
        let point = self.map(point);
        self.finish_current(false);
        self.current = Some(VectorSubpath {
            points: vec![AnchorPoint::corner(point[0], point[1])],
            closed: false,
        });
        self.start = point;
        self.last = point;
    }

    fn line_to(&mut self, point: [f32; 2]) {
        let point = self.map(point);
        let last = self.last;
        let subpath = self.current.get_or_insert_with(|| VectorSubpath {
            points: vec![AnchorPoint::corner(last[0], last[1])],
            closed: false,
        });
        if subpath.points.len() >= MAX_IMPORT_POINTS_PER_PATH {
            self.point_limit_hit = true;
            return;
        }
        subpath.points.push(AnchorPoint::corner(point[0], point[1]));
        self.last = point;
    }

    fn curve_to(&mut self, control1: [f32; 2], control2: [f32; 2], point: [f32; 2]) {
        let control1 = self.map(control1);
        let control2 = self.map(control2);
        let point = self.map(point);
        let last = self.last;
        let subpath = self.current.get_or_insert_with(|| VectorSubpath {
            points: vec![AnchorPoint::corner(last[0], last[1])],
            closed: false,
        });
        if subpath.points.len() >= MAX_IMPORT_POINTS_PER_PATH {
            self.point_limit_hit = true;
            return;
        }
        if let Some(anchor) = subpath.points.last_mut() {
            anchor.handle_out = control1;
        }
        subpath
            .points
            .push(AnchorPoint::smooth(point, control2, point));
        self.last = point;
    }

    /// Appends a circular arc as cubic Bezier segments. Each 90 degree or
    /// smaller piece is one exact-in-out curve, and the CTM is baked into the
    /// handles, so a transformed circle still becomes the right ellipse.
    fn draw_arc(&mut self, center: [f32; 2], radius: f32, start: f32, sweep: f32) {
        let start_point = polar(center, radius, start);
        if self.current.is_none() {
            self.move_to(start_point);
        } else if distance(self.last, start_point) > 1.0e-4 {
            self.line_to(start_point);
        }
        if radius <= 0.0 || sweep.abs() < 1.0e-4 {
            self.last = start_point;
            return;
        }
        let segments = (sweep.abs() / 90.0).ceil() as usize;
        let step = sweep / segments as f32;
        let handle = 4.0 / 3.0 * (step.to_radians() / 4.0).tan();
        let mut angle = start;
        for _ in 0..segments {
            let next = angle + step;
            let (sin, cos) = angle.to_radians().sin_cos();
            let (next_sin, next_cos) = next.to_radians().sin_cos();
            let from = polar(center, radius, angle);
            let to = polar(center, radius, next);
            let control1 = [
                from[0] - radius * handle * sin,
                from[1] + radius * handle * cos,
            ];
            let control2 = [
                to[0] + radius * handle * next_sin,
                to[1] - radius * handle * next_cos,
            ];
            self.curve_to(control1, control2, to);
            angle = next;
        }
        self.last = polar(center, radius, start + sweep);
    }

    /// Appends the tangent arc of a rounded corner: a line to the first
    /// tangent point, the arc around the corner, and the current point at
    /// the second tangent point. Returns both points for `arcto`.
    fn arct_arc(
        &mut self,
        corner: [f32; 2],
        end: [f32; 2],
        radius: f32,
    ) -> Option<([f32; 2], [f32; 2])> {
        let start = self.last;
        let first_ray = normalize(sub(start, corner))?;
        let second_ray = normalize(sub(end, corner))?;
        let angle = (first_ray[0] * second_ray[0] + first_ray[1] * second_ray[1])
            .clamp(-1.0, 1.0)
            .acos();
        let cross = first_ray[0] * second_ray[1] - first_ray[1] * second_ray[0];
        if angle.sin().abs() < 1.0e-4 || cross.abs() < 1.0e-6 || radius <= 0.0 {
            // Collinear lines have no tangent circle; join the corner.
            self.line_to(end);
            return Some((end, end));
        }
        let tangent = radius / (angle / 2.0).tan();
        let first = add(corner, scale(first_ray, tangent));
        let second = add(corner, scale(second_ray, tangent));
        let bisector = normalize(add(first_ray, second_ray))?;
        let center = add(corner, scale(bisector, radius / (angle / 2.0).sin()));
        self.line_to(first);
        let start_angle = angle_of(sub(first, center));
        let sweep = -cross.signum() * (std::f32::consts::PI - angle).to_degrees();
        self.draw_arc(center, radius, start_angle, sweep);
        Some((first, second))
    }

    fn close(&mut self) {
        let start = self.start;
        if let Some(mut subpath) = self.current.take()
            && subpath.points.len() >= 2
        {
            if let Some(first) = subpath.points.first_mut() {
                first.handle_in = first.pos;
            }
            if let Some(last) = subpath.points.last_mut() {
                last.handle_out = last.pos;
            }
            subpath.closed = true;
            self.push_part(subpath);
        }
        // The current point returns to the start of the closed subpath.
        self.last = start;
    }

    /// Paints the path built since the last `newpath` as one paint operation.
    ///
    /// The colour belongs to the paint operation, not to the path builders, so
    /// every subpath of one compound path joins the same colour layer even
    /// when the file sets the colour just before `fill`.
    fn paint(&mut self, close: bool) {
        self.finish_current(close);
        if self.path_parts.is_empty() {
            return;
        }
        if self.paints.len() >= crate::limits::MAX_IMPORT_PATHS {
            self.limit_hit = true;
            return;
        }
        let parts = std::mem::take(&mut self.path_parts);
        self.paints.push(PaintGroup {
            color: self.color,
            parts,
        });
    }

    fn finish_current(&mut self, close: bool) {
        if let Some(mut subpath) = self.current.take()
            && subpath.points.len() >= 2
        {
            subpath.closed = close;
            self.push_part(subpath);
        }
    }

    /// Adds one unpainted subpath to the path being built.
    fn push_part(&mut self, subpath: VectorSubpath) {
        if self.path_parts.len() >= crate::limits::MAX_IMPORT_PATHS {
            self.limit_hit = true;
            return;
        }
        self.path_parts.push(subpath);
    }
}

/// Returns `b` applied after `a`.
fn then(a: Affine2D, b: Affine2D) -> Affine2D {
    Affine2D {
        sx: b.sx * a.sx + b.kx * a.ky,
        ky: b.ky * a.sx + b.sy * a.ky,
        kx: b.sx * a.kx + b.kx * a.sy,
        sy: b.ky * a.kx + b.sy * a.sy,
        tx: b.sx * a.tx + b.kx * a.ty + b.tx,
        ty: b.ky * a.tx + b.sy * a.ty + b.ty,
    }
}

/// Converts a PostScript `[a b c d e f]` matrix, where
/// `x' = a x + c y + e` and `y' = b x + d y + f`.
fn postscript_matrix(values: &[f32]) -> Affine2D {
    Affine2D {
        sx: values[0],
        ky: values[1],
        kx: values[2],
        sy: values[3],
        tx: values[4],
        ty: values[5],
    }
}

fn add(a: [f32; 2], b: [f32; 2]) -> [f32; 2] {
    [a[0] + b[0], a[1] + b[1]]
}

fn sub(a: [f32; 2], b: [f32; 2]) -> [f32; 2] {
    [a[0] - b[0], a[1] - b[1]]
}

fn scale(vector: [f32; 2], factor: f32) -> [f32; 2] {
    [vector[0] * factor, vector[1] * factor]
}

fn normalize(vector: [f32; 2]) -> Option<[f32; 2]> {
    let length = (vector[0] * vector[0] + vector[1] * vector[1]).sqrt();
    (length > 1.0e-6).then(|| [vector[0] / length, vector[1] / length])
}

fn distance(a: [f32; 2], b: [f32; 2]) -> f32 {
    let difference = sub(a, b);
    (difference[0] * difference[0] + difference[1] * difference[1]).sqrt()
}

fn polar(center: [f32; 2], radius: f32, degrees: f32) -> [f32; 2] {
    let (sin, cos) = degrees.to_radians().sin_cos();
    [center[0] + radius * cos, center[1] + radius * sin]
}

fn angle_of(vector: [f32; 2]) -> f32 {
    vector[1].atan2(vector[0]).to_degrees()
}

fn take(stack: &mut Vec<f32>, count: usize) -> Option<Vec<f32>> {
    if stack.len() < count {
        return None;
    }
    Some(stack.split_off(stack.len() - count))
}

/// Reads the page size from either bounding-box comment, preferring the
/// high-resolution one. A deferred `%%BoundingBox: (atend)` is ignored and
/// the real box later in the file is used instead.
fn page_bounds(text: &str) -> Option<[f32; 4]> {
    let mut plain = None;
    for line in text.lines() {
        let line = line.trim();
        let rest = if let Some(rest) = line.strip_prefix("%%HiResBoundingBox:") {
            return parse_box(rest);
        } else if let Some(rest) = line.strip_prefix("%%BoundingBox:") {
            rest
        } else {
            continue;
        };
        if let Some(bounds) = parse_box(rest) {
            plain = Some(bounds);
        }
    }
    plain
}

fn parse_box(rest: &str) -> Option<[f32; 4]> {
    let values: Vec<f32> = rest
        .split_whitespace()
        .filter_map(|value| value.parse::<f32>().ok())
        .collect();
    if values.len() != 4 {
        return None;
    }
    let [llx, lly, urx, ury] = [values[0], values[1], values[2], values[3]];
    if !values.iter().all(|value| value.is_finite()) || urx <= llx || ury <= lly {
        return None;
    }
    Some([llx, lly, urx, ury])
}

/// Builds the document in millimetre-scaled pixels, flipped from the
/// PostScript y-up page into the document's y-down space. Each paint colour
/// becomes its own layer, so the colour groups in the cutter panel match the
/// vinyl the file calls for.
fn build_document(
    name: &str,
    shapes: Vec<PaintedShape>,
    page: Option<[f32; 4]>,
) -> Result<CanvasDoc, String> {
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    let mut include = |point: [f32; 2]| {
        min_x = min_x.min(point[0]);
        min_y = min_y.min(point[1]);
        max_x = max_x.max(point[0]);
        max_y = max_y.max(point[1]);
    };
    for shape in &shapes {
        for anchor in &shape.subpath.points {
            include(anchor.pos);
            // Control points may reach past their anchors, so the page must
            // cover them too or the curve would be clipped.
            include(anchor.handle_in);
            include(anchor.handle_out);
        }
    }
    if let Some([llx, lly, urx, ury]) = page {
        include([llx, lly]);
        include([urx, ury]);
    }
    if !min_x.is_finite() || !min_y.is_finite() || !max_x.is_finite() || !max_y.is_finite() {
        return Err("the artwork has no finite coordinates".to_string());
    }
    // A single straight line has no extent across its own axis; the page
    // still needs a positive size.
    let width = (max_x - min_x).max(1.0);
    let height = (max_y - min_y).max(1.0);

    // Keep the document under the raster limit while preserving the
    // physical size through the adjusted DPI.
    let scale = (MAX_DOCUMENT_DIM / width.max(height)).min(1.0);
    let unit_scale = MM_PER_POINT * scale;
    let map = |point: [f32; 2]| {
        [
            (point[0] - min_x) * unit_scale,
            (max_y - point[1]) * unit_scale,
        ]
    };

    // Group in file order so the layer stack keeps the artwork's paint order.
    let mut groups: Vec<(ColorRgba8, Vec<VectorSubpath>)> = Vec::new();
    for shape in shapes {
        let points = shape
            .subpath
            .points
            .iter()
            .map(|anchor| {
                let pos = map(anchor.pos);
                let mut mapped = AnchorPoint::corner(pos[0], pos[1]);
                mapped.handle_in = map(anchor.handle_in);
                mapped.handle_out = map(anchor.handle_out);
                mapped
            })
            .collect();
        let subpath = VectorSubpath {
            points,
            closed: shape.subpath.closed,
        };
        match groups.iter_mut().find(|(color, _)| *color == shape.color) {
            Some((_, subpaths)) => subpaths.push(subpath),
            None => groups.push((shape.color, vec![subpath])),
        }
    }

    let document_width = (width * unit_scale).ceil().max(1.0) as u32;
    let document_height = (height * unit_scale).ceil().max(1.0) as u32;
    let mut doc = CanvasDoc::new_blank(name, document_width, document_height, None);
    doc.dpi = 25.4 * scale;
    let first_layer = doc.active_layer_id;
    let mut last_layer = None;
    for (color, subpaths) in groups {
        let name = format!("EPS {}", crate::color_label(color));
        last_layer = Some(doc.add_vector_layer(
            &name,
            VectorContent::Path {
                path: VectorPath { subpaths },
                fill: VectorFill::Solid(color),
                stroke: None,
            },
            Affine2D::IDENTITY,
        ));
    }
    doc.delete_layer(first_layer);
    if let Some(id) = last_layer {
        doc.select_layer(id, PaintTarget::LayerContent);
    }
    doc.history = HistoryStack::default();
    doc.dirty.mark_full();
    Ok(doc)
}

/// Splits the painted artwork into cut shapes, dropping a white paint that is
/// the page background.
///
/// The page is the declared `%%BoundingBox` or, for a file that declares none,
/// the extent of the painted artwork itself. Print artwork usually starts with
/// a white background rectangle, and a cutter must not follow it: it would add
/// a page-sized outline and its margins would swallow any trim to the artwork.
/// Only a white paint that covers the reference almost entirely counts, so
/// white shapes that are real artwork stay. The flag reports whether one was
/// dropped.
fn strip_page_background(
    paints: Vec<PaintGroup>,
    page: Option<[f32; 4]>,
) -> (Vec<PaintedShape>, bool) {
    let reference = page.or_else(|| union_bounds(paints.iter().filter_map(paint_bounds)));
    let Some([llx, lly, urx, ury]) = reference else {
        return (
            paints
                .into_iter()
                .flat_map(PaintGroup::into_shapes)
                .collect(),
            false,
        );
    };
    let width = urx - llx;
    let height = ury - lly;
    if width <= 0.0 || height <= 0.0 {
        return (
            paints
                .into_iter()
                .flat_map(PaintGroup::into_shapes)
                .collect(),
            false,
        );
    }
    let mut skipped = false;
    let mut shapes = Vec::new();
    for paint in paints {
        let covers = is_white(paint.color)
            && paint_bounds(&paint).is_some_and(|[x0, y0, x1, y1]| {
                x1 - x0 >= width * 0.98 && y1 - y0 >= height * 0.98
            });
        if covers {
            skipped = true;
            continue;
        }
        shapes.extend(paint.into_shapes());
    }
    (shapes, skipped)
}

fn paint_bounds(paint: &PaintGroup) -> Option<[f32; 4]> {
    union_bounds(paint.parts.iter().filter_map(subpath_bounds))
}

fn union_bounds(mut bounds: impl Iterator<Item = [f32; 4]>) -> Option<[f32; 4]> {
    let mut union = bounds.next()?;
    for [x0, y0, x1, y1] in bounds {
        union[0] = union[0].min(x0);
        union[1] = union[1].min(y0);
        union[2] = union[2].max(x1);
        union[3] = union[3].max(y1);
    }
    Some(union)
}

fn is_white(color: ColorRgba8) -> bool {
    color.r >= 250 && color.g >= 250 && color.b >= 250
}

fn subpath_bounds(subpath: &VectorSubpath) -> Option<[f32; 4]> {
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for anchor in &subpath.points {
        min_x = min_x.min(anchor.pos[0]);
        min_y = min_y.min(anchor.pos[1]);
        max_x = max_x.max(anchor.pos[0]);
        max_y = max_y.max(anchor.pos[1]);
    }
    (min_x.is_finite() && min_y.is_finite() && max_x.is_finite() && max_y.is_finite())
        .then_some([min_x, min_y, max_x, max_y])
}

/// One colour channel from its PostScript `0..1` value.
fn channel(value: f32) -> u8 {
    (value.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn gray_color(value: f32) -> ColorRgba8 {
    let level = channel(value);
    ColorRgba8::from_rgba(level, level, level, 255)
}

fn rgb_color(red: f32, green: f32, blue: f32) -> ColorRgba8 {
    ColorRgba8::from_rgba(channel(red), channel(green), channel(blue), 255)
}

fn cmyk_color(cyan: f32, magenta: f32, yellow: f32, black: f32) -> ColorRgba8 {
    let black = black.clamp(0.0, 1.0);
    let mix = |value: f32| 1.0 - (value.clamp(0.0, 1.0) * (1.0 - black) + black);
    rgb_color(mix(cyan), mix(magenta), mix(yellow))
}

/// Fonts used to outline `show` text, shared so the system font list is read
/// once.
struct GlyphEngine {
    font_system: FontSystem,
    swash_cache: SwashCache,
}

static GLYPH_ENGINE: OnceLock<Mutex<GlyphEngine>> = OnceLock::new();

fn with_glyph_engine<R>(f: impl FnOnce(&mut GlyphEngine) -> R) -> R {
    let engine = GLYPH_ENGINE.get_or_init(|| {
        Mutex::new(GlyphEngine {
            font_system: FontSystem::new(),
            swash_cache: SwashCache::new(),
        })
    });
    let mut engine = engine.lock().expect("glyph engine mutex poisoned");
    f(&mut engine)
}

/// Outlines a PostScript string in text space: the baseline is at the origin
/// and y points up. Returns the contours and the advance width in the same
/// units as `size`.
pub(crate) fn outline_text(
    text: &str,
    family_name: &str,
    size: f32,
) -> Option<(Vec<VectorSubpath>, f32)> {
    if size <= 0.0 {
        return None;
    }
    with_glyph_engine(|engine| {
        let family = font_family(engine, family_name);
        let attrs = Attrs::new()
            .family(family)
            .weight(weight_of(family_name))
            .style(style_of(family_name));
        let metrics = Metrics::new(size, size * 1.2);
        let mut buffer = Buffer::new(&mut engine.font_system, metrics);
        buffer.set_size(Some(16_384.0), None);
        buffer.set_text(text, &attrs, Shaping::Advanced, None);
        buffer.shape_until_scroll(&mut engine.font_system, false);
        let mut subpaths = Vec::new();
        let mut advance = 0.0_f32;
        for run in buffer.layout_runs() {
            for glyph in run.glyphs {
                let physical = glyph.physical((glyph.x, 0.0), 1.0);
                if let Some(commands) = engine
                    .swash_cache
                    .get_outline_commands(&mut engine.font_system, physical.cache_key)
                {
                    append_glyph(&mut subpaths, commands, glyph.x);
                }
                advance = advance.max(glyph.x + glyph.w);
            }
        }
        (!subpaths.is_empty()).then_some((subpaths, advance))
    })
}

/// Whether a font name maps to a usable installed family.
pub(crate) fn font_available(name: &str) -> bool {
    with_glyph_engine(|engine| match font_family(engine, name) {
        Family::Name(base) => engine.font_system.db().faces().any(|face| {
            face.families
                .iter()
                .any(|(family, _)| family.eq_ignore_ascii_case(base))
        }),
        _ => true,
    })
}

/// Maps a PostScript font name to an installed family, preferring an exact
/// match and falling back to the generic style of the standard fonts.
fn font_family<'a>(engine: &GlyphEngine, name: &'a str) -> Family<'a> {
    let base = name.split(['-', ',']).next().unwrap_or(name);
    let installed = engine.font_system.db().faces().any(|face| {
        face.families
            .iter()
            .any(|(family, _)| family.eq_ignore_ascii_case(base))
    });
    if installed {
        return Family::Name(base);
    }
    match base.to_ascii_lowercase().as_str() {
        "helvetica" | "arial" | "helveticaneue" => Family::SansSerif,
        "times" | "timesroman" | "timesnewroman" | "roman" | "georgia" => Family::Serif,
        "courier" | "couriernew" | "monaco" => Family::Monospace,
        _ => Family::Name(base),
    }
}

fn weight_of(name: &str) -> Weight {
    let narrow = name.to_ascii_lowercase();
    if narrow.contains("bold") || narrow.contains("black") || narrow.contains("heavy") {
        Weight::BOLD
    } else {
        Weight::NORMAL
    }
}

fn style_of(name: &str) -> Style {
    let narrow = name.to_ascii_lowercase();
    if narrow.contains("italic") || narrow.contains("oblique") {
        Style::Italic
    } else {
        Style::Normal
    }
}

/// Appends one glyph's outline as closed text-space contours with `x` as the
/// glyph origin. Quadratics become exact cubics.
fn append_glyph(subpaths: &mut Vec<VectorSubpath>, commands: &[GlyphCommand], x: f32) {
    let mut points: Vec<AnchorPoint> = Vec::new();
    let mut closed = false;
    for command in commands {
        match *command {
            GlyphCommand::MoveTo(p) => {
                finish_glyph(subpaths, &mut points, &mut closed);
                points.push(AnchorPoint::corner(x + p.x, p.y));
            }
            GlyphCommand::LineTo(p) => points.push(AnchorPoint::corner(x + p.x, p.y)),
            GlyphCommand::QuadTo(control, end) => {
                let Some(from) = points.last().map(|point| point.pos) else {
                    continue;
                };
                let q = [x + control.x, control.y];
                let e = [x + end.x, end.y];
                let out = [
                    from[0] + (q[0] - from[0]) * (2.0 / 3.0),
                    from[1] + (q[1] - from[1]) * (2.0 / 3.0),
                ];
                let handle_in = [
                    e[0] + (q[0] - e[0]) * (2.0 / 3.0),
                    e[1] + (q[1] - e[1]) * (2.0 / 3.0),
                ];
                if let Some(last) = points.last_mut() {
                    last.handle_out = out;
                }
                points.push(AnchorPoint::smooth(e, handle_in, e));
            }
            GlyphCommand::CurveTo(control1, control2, end) => {
                let c1 = [x + control1.x, control1.y];
                let c2 = [x + control2.x, control2.y];
                let e = [x + end.x, end.y];
                if let Some(last) = points.last_mut() {
                    last.handle_out = c1;
                }
                points.push(AnchorPoint::smooth(e, c2, e));
            }
            GlyphCommand::Close => {
                closed = true;
                finish_glyph(subpaths, &mut points, &mut closed);
            }
        }
    }
    finish_glyph(subpaths, &mut points, &mut closed);
}

fn finish_glyph(
    subpaths: &mut Vec<VectorSubpath>,
    points: &mut Vec<AnchorPoint>,
    closed: &mut bool,
) {
    if points.len() >= 2 {
        subpaths.push(VectorSubpath {
            points: std::mem::take(points),
            closed: *closed,
        });
    } else {
        points.clear();
    }
    *closed = false;
}

/// Splits PostScript source into tokens, skipping comments and dictionaries.
fn tokenize(text: &str, timer: &ImportTimer) -> Result<Vec<Token>, String> {
    timer.check()?;
    let bytes = text.as_bytes();
    let mut tokens = Vec::new();
    let mut index = 0;
    let mut steps = 0usize;
    while index < bytes.len() {
        steps += 1;
        if steps.is_multiple_of(4096) {
            timer.check()?;
        }
        let byte = bytes[index];
        match byte {
            b' ' | b'\t' | b'\r' | b'\n' | 0x0c | 0x00 => index += 1,
            b'%' => {
                while index < bytes.len() && bytes[index] != b'\n' {
                    index += 1;
                }
            }
            b'(' => {
                let (value, next) = read_string(bytes, index + 1);
                tokens.push(Token::Text(value));
                index = next;
            }
            b'<' => {
                if bytes.get(index + 1) == Some(&b'<') {
                    index += 2;
                } else {
                    let (value, next) = read_hex_string(bytes, index + 1);
                    tokens.push(Token::Text(value));
                    index = next;
                }
            }
            b'>' => index += 1,
            b'[' | b']' => {
                index += 1;
                tokens.push(Token::Other);
            }
            b'{' => {
                index += 1;
                tokens.push(Token::ProcStart);
            }
            b'}' => {
                index += 1;
                tokens.push(Token::ProcEnd);
            }
            b'/' => {
                index += 1;
                let start = index;
                while index < bytes.len() && is_name_byte(bytes[index]) {
                    index += 1;
                }
                tokens.push(Token::Name(text[start..index].to_string()));
            }
            _ if is_number_start(byte) => {
                let start = index;
                index += 1;
                while index < bytes.len() && is_number_byte(bytes[index]) {
                    index += 1;
                }
                let value = &text[start..index];
                match parse_number(value) {
                    Some(number) => tokens.push(Token::Number(number)),
                    None => tokens.push(Token::Word(value.to_string())),
                }
            }
            _ => {
                let start = index;
                while index < bytes.len() && is_word_byte(bytes[index]) {
                    index += 1;
                }
                if index == start {
                    index += 1;
                    continue;
                }
                tokens.push(Token::Word(text[start..index].to_string()));
            }
        }
    }
    Ok(tokens)
}

/// Decodes a PostScript string starting after its opening parenthesis and
/// returns the text and the index just past its closing parenthesis.
fn read_string(bytes: &[u8], mut index: usize) -> (String, usize) {
    let mut text = String::new();
    let mut depth = 1;
    while index < bytes.len() {
        let byte = bytes[index];
        match byte {
            b'(' => {
                depth += 1;
                text.push('(');
                index += 1;
            }
            b')' => {
                depth -= 1;
                index += 1;
                if depth == 0 {
                    return (text, index);
                }
                text.push(')');
            }
            b'\\' => {
                index = read_escape(bytes, index + 1, &mut text);
            }
            _ => {
                text.push(char::from(byte));
                index += 1;
            }
        }
    }
    (text, index)
}

/// Appends one PostScript escape sequence to `text` and returns the index
/// after it.
fn read_escape(bytes: &[u8], mut index: usize, text: &mut String) -> usize {
    let Some(&byte) = bytes.get(index) else {
        return index;
    };
    index += 1;
    match byte {
        b'n' => text.push('\n'),
        b'r' => text.push('\r'),
        b't' => text.push('\t'),
        b'b' => text.push('\u{8}'),
        b'f' => text.push('\u{c}'),
        // An escaped newline continues the line without adding a byte.
        b'\n' => {}
        b'\r' => {
            if bytes.get(index) == Some(&b'\n') {
                index += 1;
            }
        }
        b'0'..=b'7' => {
            let mut value = u32::from(byte - b'0');
            for _ in 0..2 {
                match bytes.get(index) {
                    Some(digit @ b'0'..=b'7') => {
                        value = value * 8 + u32::from(*digit - b'0');
                        index += 1;
                    }
                    _ => break,
                }
            }
            text.push(char::from((value & 0xff) as u8));
        }
        other => text.push(char::from(other)),
    }
    index
}

/// Decodes a PostScript hex string starting after `<` and returns the text
/// and the index just past `>`.
fn read_hex_string(bytes: &[u8], mut index: usize) -> (String, usize) {
    let mut digits = Vec::new();
    while index < bytes.len() {
        let byte = bytes[index];
        index += 1;
        if byte == b'>' {
            break;
        }
        if let Some(digit) = (byte as char).to_digit(16) {
            digits.push(digit as u8);
        }
    }
    let text = digits
        .chunks(2)
        .map(|pair| {
            let value = pair[0] * 16 + pair.get(1).copied().unwrap_or(0);
            char::from(value)
        })
        .collect();
    (text, index)
}

fn is_name_byte(byte: u8) -> bool {
    !byte.is_ascii_whitespace() && !b"()<>[]{}/%".contains(&byte)
}

fn is_word_byte(byte: u8) -> bool {
    !byte.is_ascii_whitespace() && !b"()<>[]{}/%{}".contains(&byte)
}

fn is_number_start(byte: u8) -> bool {
    byte.is_ascii_digit() || byte == b'-' || byte == b'+' || byte == b'.'
}

fn is_number_byte(byte: u8) -> bool {
    byte.is_ascii_digit() || matches!(byte, b'.' | b'-' | b'+' | b'e' | b'E')
}

fn parse_number(text: &str) -> Option<f32> {
    text.parse::<f32>()
        .ok()
        .or_else(|| {
            text.strip_suffix('.')
                .and_then(|text| text.parse::<f32>().ok())
        })
        .filter(|value| value.is_finite())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_subpath_stops_at_the_per_path_point_ceiling() {
        let mut parser = Parser::new();
        parser.move_to([0.0, 0.0]);
        for index in 0..MAX_IMPORT_POINTS_PER_PATH + 8 {
            parser.line_to([index as f32, index as f32]);
        }

        assert!(parser.point_limit_hit, "the ceiling is reported");
        let points = parser
            .current
            .as_ref()
            .map(|subpath| subpath.points.len())
            .unwrap_or(0);
        assert_eq!(points, MAX_IMPORT_POINTS_PER_PATH);
    }

    fn import(source: &str) -> EpsImport {
        import_eps_str(source, "Test.eps").expect("the PostScript parses")
    }

    fn path(doc: &CanvasDoc) -> &VectorPath {
        doc.active_layer()
            .and_then(|layer| layer.as_vector())
            .and_then(|vector| match &vector.content {
                VectorContent::Path { path, .. } => Some(path),
                VectorContent::Svg { .. } => None,
            })
            .expect("the imported layer is a path")
    }

    const CURVE: &str = "%!PS-Adobe-3.0 EPSF-3.0
%%BoundingBox: 0 0 100 100
newpath
10 10 moveto
40 90 60 90 90 10 curveto
closepath
fill
";

    #[test]
    fn a_cubic_stays_two_exact_bezier_anchors() {
        let imported = import(CURVE);
        let doc = imported.doc;
        let path = path(&doc);

        assert_eq!(path.subpaths.len(), 1);
        let points = &path.subpaths[0].points;
        assert_eq!(points.len(), 2, "the curve is not flattened");
        let scale = MM_PER_POINT;
        let top = 100.0 * scale;
        assert!((points[0].pos[0] - 10.0 * scale).abs() < 1.0e-3);
        assert!((points[0].pos[1] - top + 10.0 * scale).abs() < 1.0e-3);
        assert!((points[0].handle_out[0] - 40.0 * scale).abs() < 1.0e-3);
        assert!((points[1].pos[0] - 90.0 * scale).abs() < 1.0e-3);
        assert!((points[1].handle_in[0] - 60.0 * scale).abs() < 1.0e-3);
        assert!(path.subpaths[0].closed);
        let width = doc.width as f32;
        assert!(width >= 100.0 * scale && width < 100.0 * scale + 1.0);
        assert!(imported.warnings.is_empty(), "{:?}", imported.warnings);
    }

    #[test]
    fn fill_closes_open_subpaths_and_stroke_leaves_them_open() {
        let filled = import("%!PS\n0 0 moveto 10 0 lineto 10 10 lineto fill\n");
        assert!(path(&filled.doc).subpaths[0].closed);

        let stroked = import("%!PS\n0 0 moveto 10 0 lineto 10 10 lineto stroke\n");
        assert!(!path(&stroked.doc).subpaths[0].closed);
    }

    #[test]
    fn relative_operators_follow_the_current_point() {
        let imported = import(
            "%!PS\n%%BoundingBox: 0 0 100 100\n10 10 rmoveto 10 0 rlineto 0 10 rlineto fill\n",
        );

        let points = &path(&imported.doc).subpaths[0].points;
        assert_eq!(points.len(), 3);
        let scale = MM_PER_POINT;
        assert!((points[1].pos[0] - 20.0 * scale).abs() < 1.0e-3);
        assert!((points[1].pos[1] - 90.0 * scale).abs() < 1.0e-3);
        assert!((points[2].pos[1] - 80.0 * scale).abs() < 1.0e-3);
    }

    #[test]
    fn transforms_apply_to_every_later_point_and_gsave_restores_them() {
        let scaled =
            import("%!PS\n%%BoundingBox: 0 0 100 100\n2 2 scale 0 0 moveto 10 0 lineto fill\n");
        let points = &path(&scaled.doc).subpaths[0].points;
        assert!((points[1].pos[0] - 20.0 * MM_PER_POINT).abs() < 1.0e-3);

        let saved = import(
            "%!PS\n%%BoundingBox: 0 0 100 100\ngsave 2 2 scale 0 0 moveto 10 0 lineto fill\ngrestore\n0 0 moveto 10 0 lineto fill\n",
        );
        let subpaths = &path(&saved.doc).subpaths;
        assert_eq!(subpaths.len(), 2);
        assert!((subpaths[0].points[1].pos[0] - 20.0 * MM_PER_POINT).abs() < 1.0e-3);
        assert!((subpaths[1].points[1].pos[0] - 10.0 * MM_PER_POINT).abs() < 1.0e-3);
    }

    #[test]
    fn a_rotation_turns_the_axis() {
        let imported =
            import("%!PS\n%%BoundingBox: 0 0 100 100\n90 rotate 0 0 moveto 10 0 lineto fill\n");

        let points = &path(&imported.doc).subpaths[0].points;
        assert!(points[1].pos[0].abs() < 1.0e-3);
        assert!((points[1].pos[1] - 90.0 * MM_PER_POINT).abs() < 1.0e-3);
    }

    #[test]
    fn a_prolog_alias_is_followed() {
        let imported = import(
            "%!PS\n/m { moveto } bind def\n/l { lineto } bind def\n0 0 m 10 0 l 10 10 l fill\n",
        );

        assert_eq!(path(&imported.doc).subpaths[0].points.len(), 3);
    }

    #[test]
    fn an_unpainted_path_is_not_imported() {
        let error = import_eps_str("%!PS\n0 0 moveto 10 0 lineto\n", "Test.eps")
            .expect_err("a path without paint is not artwork");

        assert!(error.contains("no supported vector paths"));
    }

    #[test]
    fn strings_decode_escapes_and_hex() {
        let tokens = tokenize(
            "(a\\(b\\)c\\\\d\\101) <41 42>",
            &ImportTimer::new("PostScript"),
        )
        .expect("the PostScript tokenizes");

        assert_eq!(
            tokens,
            vec![
                Token::Text("a(b)c\\dA".to_string()),
                Token::Text("AB".to_string()),
            ]
        );
    }

    #[test]
    fn images_are_reported_without_text() {
        let imported = import(
            "%!PS\n%%BoundingBox: 0 0 100 100\n0 0 moveto 10 0 lineto fill\n(hi) show\n8 8 8 [8 0 0 8 0 0] image\n",
        );

        // Showing text without selecting a font still needs one.
        assert_eq!(imported.warnings.len(), 2, "{:?}", imported.warnings);
        assert!(imported.warnings[0].contains("font"));
        assert!(imported.warnings[1].contains("images"));
    }

    #[test]
    fn show_outlines_the_current_font() {
        if editor_core::list_system_font_families().is_empty() {
            return;
        }
        let imported = import(
            "%!PS\n%%BoundingBox: 0 0 100 100\n0 0 moveto 10 0 lineto fill\n/Times-Roman findfont 20 scalefont setfont\n10 40 moveto (H) show fill\n",
        );

        assert!(imported.warnings.is_empty(), "{:?}", imported.warnings);
        let subpaths = &path(&imported.doc).subpaths;
        assert_eq!(subpaths.len(), 2, "the line and the outlined H");
        let glyph = &subpaths[1];
        assert!(glyph.closed, "glyph contours close");
        let scale = MM_PER_POINT;
        // The H sits just above its baseline at (10, 40) in points.
        for point in &glyph.points {
            assert!(
                point.pos[0] > 8.0 * scale && point.pos[0] < 30.0 * scale,
                "{:?}",
                point.pos
            );
            // The page flip puts the baseline at 60 mm and the glyph top
            // near 45 mm.
            assert!(
                point.pos[1] > 43.0 * scale && point.pos[1] < 61.0 * scale,
                "{:?}",
                point.pos
            );
        }
    }

    #[test]
    fn a_defined_font_is_selected_by_name() {
        if editor_core::list_system_font_families().is_empty() {
            return;
        }
        let imported = import(
            "%!PS\n%%BoundingBox: 0 0 100 100\n0 0 moveto 10 0 lineto fill\n/F1 /Helvetica findfont 20 scalefont def\nF1 setfont\n10 40 moveto (H) show fill\n",
        );

        assert!(imported.warnings.is_empty(), "{:?}", imported.warnings);
        assert_eq!(path(&imported.doc).subpaths.len(), 2);
    }

    #[test]
    fn a_missing_header_is_refused() {
        assert!(import_eps_str("0 0 moveto 10 0 lineto fill\n", "Test.eps").is_err());
    }

    const ARCS_ONLY: &str = "%!PS-Adobe-3.0 EPSF-3.0
%%BoundingBox: 0 0 100 100
newpath
50 50 40 0 360 arc
fill
";

    fn assert_close(actual: [f32; 2], expected: [f32; 2]) {
        assert!(
            (actual[0] - expected[0]).abs() < 1.0e-2 && (actual[1] - expected[1]).abs() < 1.0e-2,
            "expected {expected:?}, got {actual:?}"
        );
    }

    /// A white page background, a red shape, and a black shape.
    const THREE_COLOURS: &str = "%!PS-Adobe-3.0 EPSF-3.0
%%BoundingBox: 0 0 100 100
newpath 0 0 moveto 100 0 lineto 100 100 lineto 0 100 lineto closepath
1 1 1 setrgbcolor fill
newpath 10 10 moveto 40 10 lineto 40 40 lineto closepath
1 0 0 setrgbcolor fill
newpath 60 10 moveto 90 10 lineto 90 40 lineto closepath
0 0 0 setrgbcolor fill
";

    type LayerFill = (String, Option<(u8, u8, u8)>);

    fn layer_fills(doc: &CanvasDoc) -> Vec<LayerFill> {
        doc.layers
            .iter()
            .filter_map(|layer| {
                let vector = layer.as_vector()?;
                match &vector.content {
                    VectorContent::Path {
                        fill: VectorFill::Solid(color),
                        ..
                    } => Some((layer.name.clone(), Some((color.r, color.g, color.b)))),
                    VectorContent::Path { .. } => Some((layer.name.clone(), None)),
                    VectorContent::Svg { .. } => None,
                }
            })
            .collect()
    }

    #[test]
    fn each_paint_colour_becomes_its_own_layer() {
        let imported = import(THREE_COLOURS);

        assert_eq!(
            layer_fills(&imported.doc),
            vec![
                ("EPS Red".to_string(), Some((255, 0, 0))),
                ("EPS Black".to_string(), Some((0, 0, 0))),
            ],
            "one layer per colour, in paint order"
        );
    }

    #[test]
    fn the_white_page_background_is_skipped() {
        let imported = import(THREE_COLOURS);

        assert_eq!(
            imported.doc.layers.len(),
            2,
            "the page rectangle is not a layer"
        );
        assert!(
            imported
                .warnings
                .iter()
                .any(|warning| warning.contains("white page background")),
            "{:?}",
            imported.warnings
        );
        // A white shape that does not span the page is still real artwork.
        let small = import(
            "%!PS\n%%BoundingBox: 0 0 100 100\n0 0 moveto 10 0 lineto 10 10 lineto fill\n1 1 1 setrgbcolor 20 20 moveto 30 20 lineto 30 30 lineto fill\n",
        );
        assert_eq!(
            small.doc.layers.len(),
            2,
            "a white shape inside the page stays"
        );
    }

    #[test]
    fn a_white_background_is_skipped_without_a_bounding_box() {
        // No %%BoundingBox: the artwork's own extent is the reference.
        let imported = import(
            "%!PS\n0 0 moveto 100 0 lineto 100 100 lineto 0 100 lineto closepath\n1 1 1 setrgbcolor fill\n10 10 moveto 30 10 lineto 30 30 lineto closepath\n0 0 0 setrgbcolor fill\n",
        );

        assert_eq!(
            layer_fills(&imported.doc),
            vec![("EPS Black".to_string(), Some((0, 0, 0)))]
        );
        assert!(
            imported
                .warnings
                .iter()
                .any(|warning| warning.contains("white page background")),
            "{:?}",
            imported.warnings
        );
        assert!(
            imported.doc.width < 30,
            "the canvas is the artwork, not the page"
        );
    }

    #[test]
    fn a_white_shape_without_a_page_stays_when_the_artwork_extends_past_it() {
        let imported = import(
            "%!PS\n0 0 moveto 40 0 lineto 40 40 lineto 0 40 lineto closepath\n1 1 1 setrgbcolor fill\n60 0 moveto 100 0 lineto 100 40 lineto 60 40 lineto closepath\n0 0 0 setrgbcolor fill\n",
        );

        assert_eq!(
            imported.doc.layers.len(),
            2,
            "the white shape is real artwork"
        );
        assert!(imported.warnings.is_empty(), "{:?}", imported.warnings);
    }

    #[test]
    fn setgray_paints_the_matching_grey_layer() {
        let imported = import(
            "%!PS\n%%BoundingBox: 0 0 100 100\n0.5 setgray 0 0 moveto 10 0 lineto 10 10 lineto fill\n",
        );

        assert_eq!(
            layer_fills(&imported.doc),
            vec![("EPS Gray 128".to_string(), Some((128, 128, 128)))]
        );
    }

    #[test]
    fn setcmykcolor_converts_to_rgb() {
        let imported = import(
            "%!PS\n%%BoundingBox: 0 0 100 100\n0 1 1 0 setcmykcolor 0 0 moveto 10 0 lineto 10 10 lineto fill\n",
        );

        assert_eq!(
            layer_fills(&imported.doc),
            vec![("EPS Red".to_string(), Some((255, 0, 0)))]
        );
    }

    #[test]
    fn a_compound_path_paints_with_the_colour_set_before_fill() {
        // The page rectangle comes first and the white colour is set after it,
        // the way Illustrator writes a background with knocked-out artwork.
        let imported = import(THREE_COLOURS);

        assert!(
            imported
                .doc
                .layers
                .iter()
                .all(|layer| layer.name != "EPS White")
        );
        assert_eq!(imported.warnings.len(), 1, "{:?}", imported.warnings);
    }

    #[test]
    fn grestore_restores_the_paint_colour() {
        let imported = import(
            "%!PS\n%%BoundingBox: 0 0 100 100\ngsave 1 0 0 setrgbcolor 0 0 moveto 10 0 lineto 10 10 lineto fill grestore\n20 0 moveto 30 0 lineto 30 10 lineto fill\n",
        );

        assert_eq!(
            layer_fills(&imported.doc),
            vec![
                ("EPS Red".to_string(), Some((255, 0, 0))),
                ("EPS Black".to_string(), Some((0, 0, 0))),
            ]
        );
    }

    #[test]
    fn a_file_of_only_arcs_imports_as_curves() {
        let imported = import(ARCS_ONLY);

        assert!(imported.warnings.is_empty(), "{:?}", imported.warnings);
        let subpath = &path(&imported.doc).subpaths[0];
        assert!(subpath.closed, "fill closes the full circle");
        assert_eq!(
            subpath.points.len(),
            5,
            "four quarter curves and the duplicate end point"
        );
        let scale = MM_PER_POINT;
        assert_close(subpath.points[0].pos, [90.0 * scale, 50.0 * scale]);
        assert_close(subpath.points[1].pos, [50.0 * scale, 10.0 * scale]);
        assert_close(subpath.points[2].pos, [10.0 * scale, 50.0 * scale]);
        assert_close(subpath.points[3].pos, [50.0 * scale, 90.0 * scale]);
        assert_close(subpath.points[4].pos, [90.0 * scale, 50.0 * scale]);
        // The first quarter's controls follow the circle's tangents.
        assert_close(
            subpath.points[0].handle_out,
            [90.0 * scale, (100.0 - 72.0914) * scale],
        );
        assert_close(
            subpath.points[1].handle_in,
            [(50.0 + 22.0914) * scale, 10.0 * scale],
        );
    }

    #[test]
    fn a_clockwise_arc_sweeps_the_short_way() {
        let imported = import("%!PS\n%%BoundingBox: 0 0 100 100\n50 50 40 90 0 arcn fill\n");

        assert!(imported.warnings.is_empty(), "{:?}", imported.warnings);
        let points = &path(&imported.doc).subpaths[0].points;
        assert_eq!(points.len(), 2, "one quarter curve");
        let scale = MM_PER_POINT;
        assert_close(points[0].pos, [50.0 * scale, 10.0 * scale]);
        assert_close(points[1].pos, [90.0 * scale, 50.0 * scale]);
    }

    #[test]
    fn an_expired_postscript_timer_stops_the_parser() {
        let timer = ImportTimer::with_timeout("PostScript", std::time::Duration::ZERO);
        let mut parser = Parser::new();

        let error = parser
            .run("%!PS\n0 0 moveto 1 1 lineto stroke", &timer)
            .expect_err("the deadline has passed");

        assert!(error.contains("longer than"), "{error}");
    }

    #[test]
    fn a_compact_postscript_stops_at_the_path_limit_while_collecting() {
        let mut source = String::from("%!PS\n%%BoundingBox: 0 0 100 100\n");
        for _ in 0..=crate::limits::MAX_IMPORT_PATHS {
            source.push_str("0 0 moveto 1 1 lineto stroke\n");
        }

        let error =
            import_eps_str(&source, "many.eps").expect_err("the path limit stops the import");

        assert!(error.contains("path import limit"), "{error}");
    }

    #[test]
    fn a_tangent_arc_rounds_a_corner() {
        let imported =
            import("%!PS\n%%BoundingBox: 0 0 100 100\n10 60 moveto 60 60 60 10 10 arct fill\n");

        assert!(imported.warnings.is_empty(), "{:?}", imported.warnings);
        let points = &path(&imported.doc).subpaths[0].points;
        assert_eq!(
            points.len(),
            3,
            "the start, the tangent point, and the arc end"
        );
        let scale = MM_PER_POINT;
        assert_close(points[0].pos, [10.0 * scale, 40.0 * scale]);
        assert_close(points[1].pos, [50.0 * scale, 40.0 * scale]);
        assert_close(points[2].pos, [60.0 * scale, 50.0 * scale]);
    }

    #[test]
    fn arcto_draws_the_arc_and_leaves_its_tangents_on_the_stack() {
        let imported = import(
            "%!PS\n%%BoundingBox: 0 0 100 100\n10 60 moveto 60 60 60 10 10 arcto moveto 10 0 lineto fill\n",
        );

        assert!(imported.warnings.is_empty(), "{:?}", imported.warnings);
        // The moveto uses the two pushed tangent points as its operands.
        let subpaths = &path(&imported.doc).subpaths;
        assert_eq!(subpaths.len(), 2);
        assert_close(
            subpaths[1].points[0].pos,
            [60.0 * MM_PER_POINT, 50.0 * MM_PER_POINT],
        );
        assert_eq!(subpaths[0].points.len(), 3);
    }
}

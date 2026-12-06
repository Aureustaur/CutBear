//! On-canvas type and path design tools, so a design is finished in CutBear
//! instead of being typeset in ImageBear and imported back.
//!
//! The Type section adds a live text layer that keeps editing like any other
//! layer, offers every font installed on this machine, and converts to the
//! font's true cutter outlines when the words are final. The Offset section
//! grows or shrinks the active vector layer so a stroke can become an outline
//! and a background can gain a welded border.
//!
//! Sizes and offsets are entered in millimetres on the vinyl and converted to
//! document pixels at the project resolution, so a 12 mm letter stays 12 mm on
//! the sheet at every dpi.

use std::path::Path;

use cutbear_core::{
    BooleanOp, Bounds, MIN_MARK_SPACING_MM, Point, ScanImage, boolean, check_print, detect_marks,
    lower_marks, offset_polylines, registration_marks,
};
use cutbear_plotter::flatten_path;
use cutbear_plotter::text_outline::outline_paths;
use cutbear_plotter::{build_cut_plan, cut_layers};
use cutbear_ui::CutBearState;
use editor_core::{
    Affine2D, CanvasDoc, ColorRgba8, LayerId, LayerKind, StrokeCap, StrokeJoin, TextAlign,
    TextLayer, VectorContent, VectorFill, VectorStroke, list_system_font_families,
};
use egui::RichText;

use crate::app::{ERROR, polylines_to_vector_path};
use cutbear_ui::theme as look;

/// Text size of a new type layer, in millimetres on the vinyl.
const DEFAULT_TEXT_MM: f32 = 12.0;
/// Distance from the project edge to a new type layer, in millimetres.
const TEXT_MARGIN_MM: f32 = 20.0;
/// Longest type layer name built from the words themselves.
const MAX_NAME_CHARS: usize = 24;
/// Fonts listed by the picker before the font search narrows them.
const MAX_FONT_OPTIONS: usize = 60;
/// Corner limit for offset corners, as a multiple of the distance.
const OFFSET_MITER_LIMIT: f32 = 4.0;
/// Largest difference between the typed mark gap and the printed gap before
/// the two are called inconsistent, in millimetres.
const MAX_MARK_MISMATCH_MM: f32 = 1.0;

/// Type and offset state for the Design panel.
pub(crate) struct DesignTools {
    /// Font families installed on this machine, loaded on first use.
    fonts: Vec<String>,
    /// Font search text, matched against the family names.
    filter: String,
    /// Words typed for the next layer, or the active type layer's words.
    text: String,
    /// Chosen font family.
    font_family: String,
    /// Text size in millimetres on the vinyl.
    size_mm: f32,
    /// Extra space between glyphs in millimetres.
    tracking_mm: f32,
    /// Offset distance in millimetres on the vinyl.
    offset_mm: f32,
    /// Type layer the controls are bound to.
    bound: Option<LayerId>,
    /// Type layer as it was before a live drag, so the drag is one undo step.
    before: Option<TextLayer>,
    type_message: Option<String>,
    type_error: Option<String>,
    offset_message: Option<String>,
    offset_error: Option<String>,
    /// Second vector path layer for a Boolean operation.
    boolean_operand: Option<LayerId>,
    boolean_message: Option<String>,
    boolean_error: Option<String>,
    mark_message: Option<String>,
    mark_error: Option<String>,
    scan_message: Option<String>,
    scan_warning: Option<String>,
    scan_error: Option<String>,
}

impl Default for DesignTools {
    fn default() -> Self {
        Self {
            fonts: Vec::new(),
            filter: String::new(),
            text: String::new(),
            font_family: "Sans-Serif".to_string(),
            size_mm: DEFAULT_TEXT_MM,
            tracking_mm: 0.0,
            offset_mm: 1.0,
            bound: None,
            before: None,
            type_message: None,
            type_error: None,
            offset_message: None,
            offset_error: None,
            boolean_operand: None,
            boolean_message: None,
            boolean_error: None,
            mark_message: None,
            mark_error: None,
            scan_message: None,
            scan_warning: None,
            scan_error: None,
        }
    }
}

impl DesignTools {
    /// Shows the Design panel and applies edits to `doc` as they are made.
    /// Print marks read the cutter setup, so the panel takes the cut state too.
    pub(crate) fn show(&mut self, ui: &mut egui::Ui, doc: &mut CanvasDoc, cut: &mut CutBearState) {
        self.ensure_fonts();
        self.sync(doc);

        section(ui, "Type");
        if let Some(error) = &self.type_error {
            ui.label(RichText::new(error).small().color(ERROR));
        }
        if let Some(message) = &self.type_message {
            ui.label(RichText::new(message).small().color(look::muted(ui)));
        }
        let changed = self.show_type_fields(ui);
        let editing = self.bound;
        ui.horizontal_wrapped(|ui| {
            if let Some(id) = editing {
                if ui.button("Convert to outlines").clicked() {
                    match convert_to_outlines(doc, id) {
                        Ok((contours, subpaths)) => {
                            self.type_error = None;
                            self.bound = None;
                            self.before = None;
                            self.type_message = Some(format!(
                                "Converted the type into {contours} contour(s) and {subpaths} editable path(s)"
                            ));
                        }
                        Err(error) => {
                            self.type_message = None;
                            self.type_error = Some(error);
                        }
                    }
                }
            } else if ui
                .add_enabled(!self.text.trim().is_empty(), egui::Button::new("Add text layer"))
                .clicked()
            {
                match add_text_layer(doc, &self.text, &self.font_family, self.size_mm, self.tracking_mm) {
                    Ok(_) => {
                        self.type_error = None;
                        self.type_message =
                            Some("Added a live type layer; edit the fields to change it".to_string());
                        self.sync(doc);
                    }
                    Err(error) => {
                        self.type_message = None;
                        self.type_error = Some(error);
                    }
                }
            }
        });
        if editing.is_some() {
            if changed && let Some(id) = editing {
                self.apply_live(doc, id);
            }
            if self.before.is_some() && ui.input(|input| input.pointer.any_released()) {
                self.commit_live(doc);
            }
            ui.label(
                RichText::new(
                    "The type cuts from the font's outlines. Convert it to outlines to edit the letters as paths.",
                )
                .small()
                .color(look::muted(ui)),
            );
        } else {
            ui.label(
                RichText::new(
                    "Pick a font, size, and tracking, then add the words. Select the type layer again to edit it.",
                )
                .small()
                .color(look::muted(ui)),
            );
        }

        ui.add_space(6.0);
        section(ui, "Offset & Inset");
        if let Some(error) = &self.offset_error {
            ui.label(RichText::new(error).small().color(ERROR));
        }
        if let Some(message) = &self.offset_message {
            ui.label(RichText::new(message).small().color(look::muted(ui)));
        }
        ui.horizontal(|ui| {
            ui.label("Distance");
            ui.add(
                egui::DragValue::new(&mut self.offset_mm)
                    .range(0.05..=25.0)
                    .speed(0.05)
                    .max_decimals(2)
                    .suffix(" mm"),
            );
        });
        ui.horizontal(|ui| {
            if ui.button("Outset").clicked() {
                self.offset_active(doc, 1.0);
            }
            if ui.button("Inset").clicked() {
                self.offset_active(doc, -1.0);
            }
        });
        ui.label(
            RichText::new(
                "Offsets the active vector layer into a new layer, so the original stays editable. Select a traced image or type outline first.",
            )
            .small()
            .color(look::muted(ui)),
        );

        ui.add_space(6.0);
        section(ui, "Boolean");
        if let Some(error) = &self.boolean_error {
            ui.label(RichText::new(error).small().color(ERROR));
        }
        if let Some(message) = &self.boolean_message {
            ui.label(RichText::new(message).small().color(look::muted(ui)));
        }
        let subject = doc.active_layer_id;
        let subject_is_path = doc
            .active_layer()
            .is_some_and(|layer| layer.visible && layer.as_vector().is_some());
        let options: Vec<(LayerId, String)> = doc
            .layers
            .iter()
            .filter(|layer| layer.id != subject && layer.visible)
            .filter(|layer| layer.as_vector().is_some())
            .map(|layer| (layer.id, layer.name.clone()))
            .collect();
        if self
            .boolean_operand
            .is_some_and(|id| !options.iter().any(|(candidate, _)| *candidate == id))
        {
            self.boolean_operand = None;
        }
        let operand_name = self
            .boolean_operand
            .and_then(|id| options.iter().find(|(candidate, _)| *candidate == id))
            .map(|(_, name)| name.clone())
            .unwrap_or_else(|| "Second layer".to_string());
        let mut operand = self.boolean_operand;
        ui.horizontal_wrapped(|ui| {
            ui.label("With");
            egui::ComboBox::from_id_salt("cutbear_boolean_operand")
                .selected_text(operand_name)
                .show_ui(ui, |ui| {
                    for (id, name) in &options {
                        ui.selectable_value(&mut operand, Some(*id), name.as_str());
                    }
                });
        });
        self.boolean_operand = operand;
        let can_apply = subject_is_path && self.boolean_operand.is_some();
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(can_apply, egui::Button::new("Subtract"))
                .clicked()
            {
                self.apply_boolean(doc, BooleanOp::Subtract);
            }
            if ui
                .add_enabled(can_apply, egui::Button::new("Intersect"))
                .clicked()
            {
                self.apply_boolean(doc, BooleanOp::Intersect);
            }
            if ui
                .add_enabled(can_apply, egui::Button::new("Exclude"))
                .clicked()
            {
                self.apply_boolean(doc, BooleanOp::Exclude);
            }
        });
        ui.label(
            RichText::new(
                "Combines the active vector layer with the chosen layer and replaces both with the result. Only closed editable paths can be combined.",
            )
            .small()
            .color(look::muted(ui)),
        );

        ui.add_space(6.0);
        section(ui, "Print marks");
        if let Some(error) = &self.mark_error {
            ui.label(RichText::new(error).small().color(ERROR));
        }
        if let Some(message) = &self.mark_message {
            ui.label(RichText::new(message).small().color(look::muted(ui)));
        }
        if ui.button("Add print marks").clicked() {
            match add_print_marks(doc, cut) {
                Ok(count) => {
                    self.mark_error = None;
                    self.mark_message = Some(format!(
                        "Added {count} registration cross(es); the marks are left out of the cut",
                    ));
                }
                Err(error) => {
                    self.mark_message = None;
                    self.mark_error = Some(error);
                }
            }
        }
        ui.label(
            RichText::new(
                "Mark size and inset come from Print & Cut. Print the project, then measure the two bottom marks in the cutter.",
            )
            .small()
            .color(look::muted(ui)),
        );

        ui.add_space(6.0);
        section(ui, "Printed sheet check");
        if let Some(error) = &self.scan_error {
            ui.label(RichText::new(error).small().color(ERROR));
        }
        if let Some(warning) = &self.scan_warning {
            ui.label(RichText::new(warning).small().color(ERROR));
        }
        if let Some(message) = &self.scan_message {
            ui.label(RichText::new(message).small().color(look::muted(ui)));
        }
        ui.horizontal(|ui| {
            ui.label("Resolution");
            ui.add(
                egui::DragValue::new(&mut cut.scan_dpi)
                    .range(30.0..=1200.0)
                    .speed(10.0)
                    .max_decimals(0)
                    .suffix(" dpi"),
            );
        });
        if ui.button("Check print").clicked()
            && let Some(path) = rfd::FileDialog::new()
                .add_filter("Scans", &["png", "jpg", "jpeg", "tif", "tiff"])
                .pick_file()
        {
            match read_scan(doc, cut, &path) {
                Ok(report) => {
                    self.scan_error = None;
                    self.scan_message = Some(report.message);
                    self.scan_warning = report.warning;
                }
                Err(error) => {
                    self.scan_message = None;
                    self.scan_warning = None;
                    self.scan_error = Some(error);
                }
            }
        }
        ui.label(
            RichText::new(
                "Scan the printed sheet at the resolution above. The check compares the print's own size and shape with the artwork; it cannot tell where the sheet sits on the cutter, so the two typed marks in Print & Cut stay the machine measurement.",
            )
            .small()
            .color(look::muted(ui)),
        );
    }

    fn ensure_fonts(&mut self) {
        if self.fonts.is_empty() {
            self.fonts = list_system_font_families();
            if self.fonts.is_empty() {
                self.fonts.push("Sans-Serif".to_string());
            }
            if !self.fonts.iter().any(|name| name == &self.font_family) {
                self.font_family = self.fonts[0].clone();
            }
        }
    }

    /// Binds the fields to the active type layer, or unbinds them when the
    /// active layer is not type. Values are only taken from the layer when it
    /// is newly bound, so the operator's edits are never overwritten.
    fn sync(&mut self, doc: &CanvasDoc) {
        let active = doc.active_layer_id;
        let text = doc.layer(active).and_then(|layer| layer.as_text()).cloned();
        match text {
            Some(text) => {
                if self.bound == Some(active) {
                    return;
                }
                let mm = mm_per_px(doc);
                self.bound = Some(active);
                self.before = None;
                self.text = text.text.clone();
                self.font_family = text.font_family.clone();
                self.size_mm = px_to_mm(text.font_size, mm).clamp(1.0, 500.0);
                self.tracking_mm = px_to_mm(text.tracking, mm);
            }
            None => {
                self.bound = None;
                self.before = None;
            }
        }
    }

    /// Shows the shared text fields and returns whether anything changed.
    fn show_type_fields(&mut self, ui: &mut egui::Ui) -> bool {
        let mut changed = false;
        changed |= ui
            .add(
                egui::TextEdit::multiline(&mut self.text)
                    .hint_text("Words to cut")
                    .desired_rows(2)
                    .desired_width(f32::INFINITY),
            )
            .changed();
        changed |= ui
            .add(
                egui::TextEdit::singleline(&mut self.filter)
                    .hint_text("Find a font")
                    .desired_width(120.0),
            )
            .changed();

        let needle = self.filter.trim().to_ascii_lowercase();
        let mut choices: Vec<String> = Vec::new();
        for name in &self.fonts {
            if needle.is_empty() || name.to_ascii_lowercase().contains(&needle) {
                choices.push(name.clone());
                if choices.len() >= MAX_FONT_OPTIONS {
                    break;
                }
            }
        }
        if !choices.iter().any(|name| name == &self.font_family) {
            choices.insert(0, self.font_family.clone());
        }
        ui.horizontal(|ui| {
            ui.label("Font");
            // Leave the label room, so a narrow panel shows the whole name.
            let font_width = (ui.available_width() - 56.0).clamp(110.0, 190.0);
            egui::ComboBox::from_id_salt("cutbear_font_family")
                .width(font_width)
                .selected_text(if self.font_family.is_empty() {
                    "Sans-Serif"
                } else {
                    &self.font_family
                })
                .show_ui(ui, |ui| {
                    for name in &choices {
                        if ui
                            .selectable_value(&mut self.font_family, name.clone(), name)
                            .changed()
                        {
                            changed = true;
                        }
                    }
                });
        });
        // One field per row: two of these at 17 px do not fit a narrow panel,
        // and wrapping between two fields reads as a broken row.
        ui.horizontal(|ui| {
            ui.label("Size");
            changed |= ui
                .add(
                    egui::DragValue::new(&mut self.size_mm)
                        .range(1.0..=500.0)
                        .speed(0.2)
                        .max_decimals(1)
                        .suffix(" mm"),
                )
                .changed();
        });
        ui.horizontal(|ui| {
            ui.label("Tracking");
            changed |= ui
                .add(
                    egui::DragValue::new(&mut self.tracking_mm)
                        .range(-5.0..=50.0)
                        .speed(0.05)
                        .max_decimals(2)
                        .suffix(" mm"),
                )
                .changed();
        });
        changed
    }

    /// Applies the fields to the bound type layer without recording history,
    /// so a slider drag repaints live and commits once on release.
    fn apply_live(&mut self, doc: &mut CanvasDoc, id: LayerId) {
        if self.before.is_none() {
            self.before = doc.layer(id).and_then(|layer| layer.as_text()).cloned();
        }
        let mm = mm_per_px(doc);
        let size = mm_to_px(self.size_mm, mm).clamp(4.0, 512.0);
        let tracking = mm_to_px(self.tracking_mm, mm);
        let (width, height) = (doc.width, doc.height);
        let (text, family) = (self.text.clone(), self.font_family.clone());
        if let Some(layer) = doc.layer_mut(id).and_then(|layer| layer.as_text_mut()) {
            layer.text = text;
            layer.font_family = family;
            layer.font_size = size;
            layer.tracking = tracking;
            layer.rasterize(width, height);
        }
    }

    /// Records the live drag as one history step by restoring the layer first,
    /// so undo returns to the text before the drag rather than its last frame.
    fn commit_live(&mut self, doc: &mut CanvasDoc) {
        let Some(before) = self.before.take() else {
            return;
        };
        let Some(id) = self.bound else {
            return;
        };
        let Some(after) = doc.layer(id).and_then(|layer| layer.as_text()).cloned() else {
            return;
        };
        if after.text == before.text
            && after.font_family == before.font_family
            && after.font_size == before.font_size
            && after.tracking == before.tracking
        {
            return;
        }
        if let Some(layer) = doc.layer_mut(id) {
            layer.kind = LayerKind::Text(before);
        }
        doc.update_text_layer(id, "Edit Type", |text| *text = after);
    }

    fn offset_active(&mut self, doc: &mut CanvasDoc, sign: f32) {
        match offset_active_layer(doc, self.offset_mm.abs(), sign) {
            Ok((contours, warnings)) => {
                self.offset_error = None;
                let action = if sign > 0.0 { "Grew" } else { "Shrank" };
                self.offset_message = Some(if warnings.is_empty() {
                    format!(
                        "{action} the active layer by {:.2} mm into {contours} contour(s)",
                        self.offset_mm.abs()
                    )
                } else {
                    format!(
                        "{action} the active layer into {contours} contour(s) with {} warning(s): {}",
                        warnings.len(),
                        warnings.join("; ")
                    )
                });
            }
            Err(error) => {
                self.offset_message = None;
                self.offset_error = Some(error);
            }
        }
    }

    fn apply_boolean(&mut self, doc: &mut CanvasDoc, op: BooleanOp) {
        let Some(operand) = self.boolean_operand else {
            self.boolean_message = None;
            self.boolean_error = Some("Choose the second vector layer".to_string());
            return;
        };
        let subject = doc.active_layer_id;
        match boolean_layers(doc, op, subject, operand) {
            Ok((contours, warnings)) => {
                self.boolean_error = None;
                let mut message = format!("{} left {contours} contour(s)", op.label());
                if !warnings.is_empty() {
                    message.push_str(&format!(
                        " with {} warning(s): {}",
                        warnings.len(),
                        warnings.join("; ")
                    ));
                }
                self.boolean_message = Some(message);
                self.boolean_operand = None;
            }
            Err(error) => {
                self.boolean_message = None;
                self.boolean_error = Some(error);
            }
        }
    }
}

fn section(ui: &mut egui::Ui, label: &str) {
    ui.add_space(5.0);
    ui.label(RichText::new(label).strong().color(look::text(ui)));
    ui.separator();
}

/// What checking a scanned print produced.
struct ScanReport {
    /// What the scan measured, in the operator's terms.
    message: String,
    /// Why the print is worth a second look, if it is.
    warning: Option<String>,
}

/// Decodes a scan of the printed sheet and checks the print against the
/// artwork.
fn read_scan(doc: &CanvasDoc, cut: &CutBearState, path: &Path) -> Result<ScanReport, String> {
    let scanned = scanned_marks(path, cut.scan_dpi)?;
    check_scan(doc, cut, scanned)
}

/// Compares the printed marks with the artwork's own marks.
///
/// A scan knows where the marks sit on the sheet, not where the sheet sits in
/// the cutter, so this reports the print's size and shape and never machine
/// coordinates. The typed marks stay the machine measurement.
fn check_scan(
    doc: &CanvasDoc,
    cut: &CutBearState,
    scanned: [Point; 4],
) -> Result<ScanReport, String> {
    let artwork = printed_marks(doc, cut)?;
    let check = check_print(artwork, scanned).map_err(|error| error.to_string())?;
    let mut message = format!(
        "Read four marks at {:.0} dpi; the print is {:.1}% of the artwork",
        cut.scan_dpi,
        check.scale * 100.0
    );
    let mut warning = None;
    if check.is_within_tolerance() {
        message.push_str(&format!(
            ", within {:.1} mm of its shape",
            check.deviation_mm
        ));
    } else {
        warning = Some(format!(
            "The printed marks are {:.1} mm out of shape; two-point alignment can drift at the far corners",
            check.deviation_mm
        ));
    }
    let (left, right) = lower_marks(scanned);
    let printed_gap = ((right.x - left.x).powi(2) + (right.y - left.y).powi(2)).sqrt();
    let typed_gap = {
        let [first, second] = cut.measured_marks;
        ((second[0] - first[0]).powi(2) + (second[1] - first[1]).powi(2)).sqrt()
    };
    if typed_gap >= MIN_MARK_SPACING_MM {
        let mismatch = (typed_gap - printed_gap).abs();
        if mismatch > MAX_MARK_MISMATCH_MM {
            let mismatch_note = format!(
                "the typed marks are {typed_gap:.1} mm apart but the print measures {printed_gap:.1} mm; check the jog or the scan resolution"
            );
            warning = Some(match warning {
                Some(existing) => format!("{existing}; {mismatch_note}"),
                None => format!("The {mismatch_note}"),
            });
        } else {
            message.push_str(&format!(
                "; the typed {typed_gap:.1} mm gap matches the print"
            ));
        }
    } else {
        message.push_str("; the two typed marks stay the machine measurement");
    }
    Ok(ScanReport { message, warning })
}

/// The four mark centres the printed sheet carries, in millimetres, measured
/// from the artwork's own corner.
fn printed_marks(doc: &CanvasDoc, cut: &CutBearState) -> Result<[Point; 4], String> {
    let selected: Vec<LayerId> = cut_layers(doc)
        .into_iter()
        .filter(|layer| layer.visible && layer.cuttable)
        .map(|layer| layer.id)
        .collect();
    if selected.is_empty() {
        return Err(
            "The project has no visible vector, type, or traced artwork to check".to_string(),
        );
    }
    let plan = build_cut_plan(doc, &selected, cut.layout, cut.settings)
        .map_err(|error| format!("The print check needs a cut preview: {error}"))?;
    let bounds = Bounds::from_polylines(&plan.preview_polylines)
        .ok_or_else(|| "The artwork has no drawable geometry to check".to_string())?;
    let mm = mm_per_px(doc);
    let width = px_to_mm(bounds.max_x - bounds.min_x, mm).max(1.0);
    let height = px_to_mm(bounds.max_y - bounds.min_y, mm).max(1.0);
    let inset = cut.mark_inset_mm.clamp(0.0, 0.25 * width.min(height));
    Ok([
        Point::new(inset, inset),
        Point::new(width - inset, inset),
        Point::new(width - inset, height - inset),
        Point::new(inset, height - inset),
    ])
}

/// Decodes a scan and finds its registration marks, in millimetres.
fn scanned_marks(path: &Path, dpi: f32) -> Result<[Point; 4], String> {
    let image = image::ImageReader::open(path)
        .map_err(|error| format!("Could not open the scan: {error}"))?
        .with_guessed_format()
        .map_err(|error| format!("Could not read the scan: {error}"))?
        .decode()
        .map_err(|error| format!("Could not decode the scan: {error}"))?;
    let grey = image.into_luma8();
    let (width, height) = grey.dimensions();
    detect_marks(&ScanImage {
        width: width as usize,
        height: height as usize,
        pixels: grey.as_raw(),
        dpi,
    })
    .map_err(|error| error.to_string())
}

/// Adds registration crosses inside the cut artwork bounds and leaves them
/// out of the cut, so the printed sheet can be aligned back in the cutter.
fn add_print_marks(doc: &mut CanvasDoc, cut: &mut CutBearState) -> Result<usize, String> {
    let selected: Vec<LayerId> = cut_layers(doc)
        .into_iter()
        .filter(|layer| layer.visible && layer.cuttable)
        .map(|layer| layer.id)
        .collect();
    if selected.is_empty() {
        return Err(
            "The project has no visible vector, type, or traced artwork to mark".to_string(),
        );
    }
    let bounds = {
        let plan = build_cut_plan(doc, &selected, cut.layout, cut.settings)
            .map_err(|error| format!("Marks need a cut preview: {error}"))?;
        Bounds::from_polylines(&plan.preview_polylines)
            .ok_or_else(|| "The artwork has no drawable geometry to mark".to_string())?
    };
    let mm = mm_per_px(doc);
    let marks = registration_marks(
        bounds,
        mm_to_px(cut.mark_mm, mm),
        mm_to_px(cut.mark_inset_mm, mm),
    );
    let path = polylines_to_vector_path(&marks);
    let contours = path.subpaths.len();
    let id = doc.add_vector_layer(
        "Registration marks",
        VectorContent::Path {
            path,
            fill: VectorFill::None,
            stroke: Some(VectorStroke {
                color: ColorRgba8::BLACK,
                width: 1.0,
                cap: StrokeCap::Round,
                join: StrokeJoin::Round,
                dash: Vec::new(),
            }),
        },
        Affine2D::IDENTITY,
    );
    cut.ignore_layer(id);
    cut.print_cut_enabled = true;
    Ok(contours)
}

/// Millimetres on the vinyl per document pixel at the project resolution.
fn mm_per_px(doc: &CanvasDoc) -> f32 {
    if doc.dpi.is_finite() && doc.dpi > 0.0 {
        25.4 / doc.dpi
    } else {
        1.0
    }
}

fn mm_to_px(mm: f32, mm_per_px: f32) -> f32 {
    (mm / mm_per_px.max(f32::MIN_POSITIVE)).max(0.0)
}

fn px_to_mm(px: f32, mm_per_px: f32) -> f32 {
    px * mm_per_px
}

/// Adds a live text layer with the chosen font, size, and tracking, centred
/// across the project.
fn add_text_layer(
    doc: &mut CanvasDoc,
    text: &str,
    font_family: &str,
    size_mm: f32,
    tracking_mm: f32,
) -> Result<LayerId, String> {
    let words = text.trim();
    if words.is_empty() {
        return Err("Type the words to cut first".to_string());
    }
    let mm = mm_per_px(doc);
    let size = mm_to_px(size_mm, mm).clamp(4.0, 512.0);
    let tracking = mm_to_px(tracking_mm, mm);
    let margin = mm_to_px(TEXT_MARGIN_MM, mm);
    let (width, height) = (doc.width, doc.height);
    if width == 0 || height == 0 {
        return Err("The project has no drawable area".to_string());
    }
    let mut layer = TextLayer::new(words, [margin, margin], ColorRgba8::BLACK, width, height);
    layer.font_family = if font_family.trim().is_empty() {
        "Sans-Serif".to_string()
    } else {
        font_family.to_string()
    };
    layer.font_size = size;
    layer.tracking = tracking;
    layer.align = TextAlign::Left;
    layer.rasterize(width, height);
    layer.pos[0] = ((width as f32 - layer.bounds[2]) * 0.5).max(0.0);
    layer.rasterize(width, height);
    let name: String = words.chars().take(MAX_NAME_CHARS).collect();
    Ok(doc.add_text_layer(format!("Type: {name}"), layer))
}

/// Replaces a live text layer with an editable path layer of the font's true
/// glyph outlines, so the letters can be node-edited and cut like vector art.
fn convert_to_outlines(doc: &mut CanvasDoc, id: LayerId) -> Result<(usize, usize), String> {
    let (name, color, path) = {
        let layer = doc
            .layer(id)
            .ok_or_else(|| "The type layer disappeared".to_string())?;
        if !layer.visible {
            return Err("Show the type layer before converting it".to_string());
        }
        let text = layer
            .as_text()
            .ok_or_else(|| "Select a type layer to convert it".to_string())?;
        if text.text.trim().is_empty() {
            return Err("Type the words before converting them to outlines".to_string());
        }
        (layer.name.clone(), text.color, outline_paths(text))
    };
    if path.subpaths.is_empty() {
        return Err("This font has no cutter outline for the text".to_string());
    }
    let contours = path.subpaths.len();
    let subpaths = path
        .subpaths
        .iter()
        .filter(|sp| sp.points.len() >= 2)
        .count();
    doc.add_vector_layer(
        format!("{name} (outlines)"),
        VectorContent::Path {
            path,
            fill: VectorFill::Solid(color),
            stroke: None,
        },
        Affine2D::IDENTITY,
    );
    doc.delete_layer(id);
    Ok((contours, subpaths))
}

/// Offsets the active vector layer into a new layer without changing the
/// original, so the offset can be adjusted or discarded.
fn offset_active_layer(
    doc: &mut CanvasDoc,
    distance_mm: f32,
    sign: f32,
) -> Result<(usize, Vec<String>), String> {
    let active = doc.active_layer_id;
    let layer = doc
        .layer(active)
        .ok_or_else(|| "Select the layer to offset first".to_string())?;
    let vector = layer.as_vector().ok_or_else(|| {
        "Select an editable vector layer; traced images and converted type are vector layers"
            .to_string()
    })?;
    let VectorContent::Path { path, fill, stroke } = &vector.content else {
        return Err(
            "Imported SVG layers cannot be offset; add the artwork as a path first".to_string(),
        );
    };
    if !path.subpaths.iter().any(|subpath| subpath.closed) {
        return Err("Offset needs at least one closed path".to_string());
    }
    let name = layer.name.clone();
    let (path, fill, stroke) = (path.clone(), fill.clone(), stroke.clone());
    let transform = vector.transform;
    let mm = mm_per_px(doc);
    let distance = mm_to_px(distance_mm, mm) * sign.signum();
    let tolerance = mm_to_px(0.05, mm).max(0.01);
    let polylines = flatten_path(&path, transform, tolerance);
    let result = offset_polylines(&polylines, distance, OFFSET_MITER_LIMIT)
        .map_err(|error| error.to_string())?;
    let new_path = polylines_to_vector_path(&result.polylines);
    let contours = new_path.subpaths.len();
    if contours == 0 {
        return Err("The offset left no drawable path".to_string());
    }
    let label = if sign > 0.0 { "outset" } else { "inset" };
    doc.add_vector_layer(
        format!("{name} ({label} {distance_mm:.2} mm)"),
        VectorContent::Path {
            path: new_path,
            fill,
            stroke,
        },
        Affine2D::IDENTITY,
    );
    Ok((contours, result.warnings))
}

/// Applies a Boolean operation to two editable vector path layers, adds the
/// result, and removes both inputs so the canvas has one combined layer.
fn boolean_layers(
    doc: &mut CanvasDoc,
    op: BooleanOp,
    subject: LayerId,
    operand: LayerId,
) -> Result<(usize, Vec<String>), String> {
    if subject == operand {
        return Err("Choose a different layer for the second shape".to_string());
    }
    let (subject_name, subject_path, fill, stroke, subject_transform) = {
        let layer = doc
            .layer(subject)
            .ok_or_else(|| "The active layer disappeared".to_string())?;
        if !layer.visible {
            return Err("Show the active layer before combining it".to_string());
        }
        let vector = layer.as_vector().ok_or_else(|| {
            "Select an editable vector layer; traced images and converted type are vector layers"
                .to_string()
        })?;
        let VectorContent::Path { path, fill, stroke } = &vector.content else {
            return Err(
                "Imported SVG layers cannot be combined; add the artwork as a path first"
                    .to_string(),
            );
        };
        if !path.subpaths.iter().any(|subpath| subpath.closed) {
            return Err("Boolean needs at least one closed path".to_string());
        }
        (
            layer.name.clone(),
            path.clone(),
            fill.clone(),
            stroke.clone(),
            vector.transform,
        )
    };
    let (operand_name, operand_path, operand_transform) = {
        let layer = doc
            .layer(operand)
            .ok_or_else(|| "The second layer disappeared".to_string())?;
        if !layer.visible {
            return Err("Show the second layer before combining it".to_string());
        }
        let vector = layer
            .as_vector()
            .ok_or_else(|| "Choose an editable vector layer as the second shape".to_string())?;
        let VectorContent::Path { path, .. } = &vector.content else {
            return Err("The second layer is an imported SVG; add it as a path first".to_string());
        };
        (layer.name.clone(), path.clone(), vector.transform)
    };
    let mm = mm_per_px(doc);
    let tolerance = mm_to_px(0.05, mm).max(0.01);
    let subject_polylines = flatten_path(&subject_path, subject_transform, tolerance);
    let operand_polylines = flatten_path(&operand_path, operand_transform, tolerance);
    let result = boolean(op, &subject_polylines, &operand_polylines);
    if result.polylines.is_empty() {
        let mut message = format!("{} left no drawable contour", op.label());
        if !result.warnings.is_empty() {
            message.push_str(&format!(": {}", result.warnings.join("; ")));
        }
        return Err(message);
    }
    let path = polylines_to_vector_path(&result.polylines);
    let contours = path.subpaths.len();
    let id = doc.add_vector_layer(
        format!("{subject_name} {} {operand_name}", op.label()),
        VectorContent::Path { path, fill, stroke },
        Affine2D::IDENTITY,
    );
    doc.delete_layer(subject);
    doc.delete_layer(operand);
    doc.active_layer_id = id;
    Ok((contours, result.warnings))
}

#[cfg(test)]
mod tests {
    use super::*;
    use editor_core::VectorPath;

    fn doc() -> CanvasDoc {
        let mut doc = CanvasDoc::new_blank("Design", 300, 500, None);
        doc.dpi = 25.4;
        doc
    }

    fn tool(text: &str) -> DesignTools {
        DesignTools {
            text: text.to_string(),
            ..DesignTools::default()
        }
    }

    #[test]
    fn millimetres_and_pixels_follow_the_project_resolution() {
        let mut doc = doc();
        assert!((mm_per_px(&doc) - 1.0).abs() < 1.0e-6);
        assert!((mm_to_px(12.0, mm_per_px(&doc)) - 12.0).abs() < 1.0e-6);
        doc.dpi = 50.8;
        assert!((mm_per_px(&doc) - 0.5).abs() < 1.0e-6);
        assert!((mm_to_px(12.0, mm_per_px(&doc)) - 24.0).abs() < 1.0e-6);
        assert!((px_to_mm(24.0, mm_per_px(&doc)) - 12.0).abs() < 1.0e-6);
    }

    #[test]
    fn a_text_layer_uses_the_chosen_size_and_is_centred() {
        let mut doc = doc();

        let id = add_text_layer(&mut doc, "  OH GEEZ  ", "Sans-Serif", 20.0, 2.0)
            .expect("the type layer should be added");

        let layer = doc.layer(id).expect("the layer exists");
        let text = layer.as_text().expect("the layer is type");
        assert_eq!(text.text, "OH GEEZ");
        assert!((text.font_size - 20.0).abs() < 1.0e-4);
        assert!((text.tracking - 2.0).abs() < 1.0e-4);
        let left = text.bounds[0];
        let right = left + text.bounds[2];
        let centre = doc.width as f32 * 0.5;
        assert!(
            ((left + right) * 0.5 - centre).abs() < 2.0,
            "text box should be centred: {left}..{right}"
        );
        assert!(layer.name.starts_with("Type: "));
    }

    #[test]
    fn empty_type_is_refused() {
        let mut doc = doc();

        assert!(add_text_layer(&mut doc, "   ", "Sans-Serif", 12.0, 0.0).is_err());
        assert!(doc.layer(doc.active_layer_id).is_some());
        assert!(!doc.active_layer().is_some_and(|layer| layer.is_text()));
    }

    #[test]
    fn editing_type_live_and_committing_is_one_undo_step() {
        let mut doc = doc();
        let id = add_text_layer(&mut doc, "Aa", "Sans-Serif", 12.0, 0.0).expect("type added");
        let mut tool = tool("Aa");
        tool.bound = Some(id);
        tool.sync(&doc);
        assert_eq!(tool.bound, Some(id));

        tool.text = "AaBb".to_string();
        tool.size_mm = 18.0;
        tool.apply_live(&mut doc, id);
        assert_eq!(
            doc.layer(id)
                .and_then(|layer| layer.as_text())
                .map(|text| text.text.as_str()),
            Some("AaBb")
        );

        let before_index = doc.history.current_index();
        tool.commit_live(&mut doc);
        assert!(tool.before.is_none());
        assert_eq!(
            doc.history.current_index(),
            before_index + 1,
            "the drag is recorded once"
        );
    }

    #[test]
    fn converting_type_replaces_it_with_editable_outlines() {
        let mut doc = doc();
        if list_system_font_families().is_empty() {
            return;
        }
        let id = add_text_layer(&mut doc, "O", "Sans-Serif", 40.0, 0.0).expect("type added");

        let (contours, subpaths) = convert_to_outlines(&mut doc, id).expect("the type converts");

        assert!(contours >= 1);
        assert!(subpaths >= 1);
        assert!(doc.layer(id).is_none(), "the live type layer is replaced");
        let active = doc.active_layer().expect("the outlines are active");
        assert!(active.is_vector());
        assert!(active.name.ends_with("(outlines)"));
    }

    #[test]
    fn the_active_vector_layer_is_offset_into_a_new_layer() {
        let mut doc = doc();
        let id = doc.add_vector_layer(
            "Square",
            VectorContent::Path {
                path: VectorPath::rectangle(10.0, 10.0, 20.0, 20.0, 0.0),
                fill: VectorFill::Solid(ColorRgba8::BLACK),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );

        let (contours, warnings) =
            offset_active_layer(&mut doc, 2.0, 1.0).expect("the square outsets");

        assert_eq!(contours, 1);
        assert!(warnings.is_empty());
        assert!(doc.layer(id).is_some(), "the original layer is kept");
        let offset_id = doc.active_layer_id;
        assert_ne!(offset_id, id);
        let layer = doc.layer(offset_id).expect("the offset layer exists");
        assert!(layer.name.contains("outset"));
        let Some(VectorContent::Path { path, .. }) = layer.as_vector().map(|v| &v.content) else {
            panic!("the offset layer is a path");
        };
        let xs: Vec<f32> = path
            .subpaths
            .iter()
            .flat_map(|subpath| subpath.points.iter().map(|point| point.pos[0]))
            .collect();
        let min = xs.iter().copied().fold(f32::INFINITY, f32::min);
        let max = xs.iter().copied().fold(f32::NEG_INFINITY, f32::max);
        assert!((min - 8.0).abs() < 0.2, "left edge moved out: {min}");
        assert!((max - 32.0).abs() < 0.2, "right edge moved out: {max}");
    }

    #[test]
    fn offsetting_a_type_layer_requires_a_vector_layer() {
        let mut doc = doc();
        if list_system_font_families().is_empty() {
            return;
        }
        add_text_layer(&mut doc, "Aa", "Sans-Serif", 20.0, 0.0).expect("type added");

        let error = offset_active_layer(&mut doc, 1.0, 1.0).expect_err("type is not a path");

        assert!(error.contains("vector layer"));
    }

    fn add_square(doc: &mut CanvasDoc, name: &str, x: f32, y: f32, size: f32) -> LayerId {
        doc.add_vector_layer(
            name,
            VectorContent::Path {
                path: VectorPath::rectangle(x, y, size, size, 0.0),
                fill: VectorFill::Solid(ColorRgba8::BLACK),
                stroke: None,
            },
            Affine2D::IDENTITY,
        )
    }

    #[test]
    fn boolean_controls_replace_both_layers_with_the_result() {
        for op in [
            BooleanOp::Subtract,
            BooleanOp::Intersect,
            BooleanOp::Exclude,
        ] {
            let mut doc = doc();
            let subject = add_square(&mut doc, "Subject", 0.0, 0.0, 20.0);
            let operand = add_square(&mut doc, "Operand", 10.0, 0.0, 20.0);
            doc.active_layer_id = subject;

            let (contours, warnings) =
                boolean_layers(&mut doc, op, subject, operand).expect("the squares combine");

            assert!(contours >= 1, "{op:?} left no contour");
            assert!(warnings.is_empty(), "{op:?}: {warnings:?}");
            assert!(doc.layer(subject).is_none(), "the subject is consumed");
            assert!(doc.layer(operand).is_none(), "the operand is consumed");
            let result = doc.active_layer().expect("the result is active");
            assert!(result.is_vector());
            assert!(result.name.contains(op.label()));
        }
    }

    #[test]
    fn boolean_needs_two_different_layers() {
        let mut doc = doc();
        let subject = add_square(&mut doc, "Subject", 0.0, 0.0, 20.0);
        let operand = add_square(&mut doc, "Operand", 10.0, 0.0, 20.0);
        doc.active_layer_id = subject;

        assert!(boolean_layers(&mut doc, BooleanOp::Subtract, subject, subject).is_err());
        assert!(boolean_layers(&mut doc, BooleanOp::Subtract, subject, operand).is_ok());
    }

    fn scan_mark_raster(width: u32, height: u32) -> image::GrayImage {
        let mut image = image::GrayImage::from_pixel(width, height, image::Luma([255]));
        for (x, y) in [(100i32, 100i32), (500, 100), (100, 700), (500, 700)] {
            for offset in -35..=35 {
                for shift in -1..=1 {
                    for (px, py) in [(x + offset, y + shift), (x + shift, y + offset)] {
                        image.put_pixel(px as u32, py as u32, image::Luma([0]));
                    }
                }
            }
        }
        image
    }

    #[test]
    fn a_scan_yields_the_lower_marks() {
        let path = std::env::temp_dir().join(format!("cutbear-scan-{}.png", std::process::id()));
        scan_mark_raster(600, 800)
            .save(&path)
            .expect("the scan is written");

        let marks = scanned_marks(&path, 300.0).expect("the four crosses are read");
        let _ = std::fs::remove_file(&path);

        let (left, right) = lower_marks(marks);
        assert!(left.x < right.x, "the pair is left then right");
        assert!((left.y - right.y).abs() < 0.2, "both marks sit on one row");
        assert!(
            (right.x - left.x - 400.0 * 25.4 / 300.0).abs() < 0.3,
            "the marks are 400 px apart at 300 dpi, got {}",
            right.x - left.x
        );
    }

    #[test]
    fn a_scanned_print_reports_its_size_and_shape() {
        let mut doc = doc();
        add_square(&mut doc, "Art", 0.0, 0.0, 60.0);
        let cut = CutBearState::default();
        let artwork = printed_marks(&doc, &cut).expect("the artwork has marks");

        let report = check_scan(&doc, &cut, artwork).expect("the print matches");

        assert!(report.warning.is_none(), "{:?}", report.warning);
        assert!(report.message.contains("100.0%"), "{}", report.message);
        assert!(
            report.message.contains("machine measurement"),
            "{}",
            report.message
        );
    }

    #[test]
    fn a_stretched_print_is_flagged() {
        let mut doc = doc();
        add_square(&mut doc, "Art", 0.0, 0.0, 60.0);
        let cut = CutBearState::default();
        let artwork = printed_marks(&doc, &cut).expect("the artwork has marks");
        let scanned = artwork.map(|point| Point::new(point.x * 1.06, point.y));

        let report = check_scan(&doc, &cut, scanned).expect("the marks are measured");

        let warning = report.warning.expect("a stretched print is flagged");
        assert!(warning.contains("out of shape"), "{warning}");
    }

    #[test]
    fn typed_marks_that_disagree_with_the_print_are_flagged() {
        let mut doc = doc();
        add_square(&mut doc, "Art", 0.0, 0.0, 60.0);
        let mut cut = CutBearState::default();
        let artwork = printed_marks(&doc, &cut).expect("the artwork has marks");
        cut.measured_marks = [[0.0, 0.0], [artwork[1].x + 6.0, 0.0]];

        let report = check_scan(&doc, &cut, artwork).expect("the marks are measured");

        let warning = report.warning.expect("the gap is flagged");
        assert!(warning.contains("typed marks"), "{warning}");
    }
}

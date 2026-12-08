//! Builds cutter jobs from ImageBear's editable vector layers, imported SVG
//! layers, a raster trace, or a selection outline.
//!
//! Editable [`VectorContent::Path`] layers and imported
//! [`VectorContent::Svg`] layers are cut directly. SVG path elements are
//! extracted from the parsed tree in `editor-core` with their transforms baked
//! in, and text is outlined through the installed fonts. Missing fonts, clip
//! paths, masks, filters, and images are reported on the plan. Raster artwork
//! and selections are traced to closed outlines before the shared placement and
//! validation pass.

use std::collections::HashMap;

use cutbear_core::{
    Calibration, NestOptions, WeedingSettings, add_weeding, nest_copies, offset_polylines,
};
use editor_core::{
    Affine2D, CanvasDoc, ColorRgba8, Layer, LayerId, LayerKind, LayerStyles, PixelRect,
    StrokePosition, TextLayer, VectorContent, VectorFill,
};
use serde::{Deserialize, Serialize};

use crate::svg_cut::svg_cut_geometry;
use crate::text_outline;

use crate::flatten::{Point, Polyline, flatten_path};
use crate::profile::CutterProfile;
use crate::trace::{RasterTraceSettings, trace_layer_pixels, trace_selection};
use crate::{CutJob, CutterSettings, PlotterError};

/// Maximum flattened points accepted for one cut job.
pub const MAX_CUT_POINTS: usize = 500_000;

/// Maximum number of sheets one tiled layout may produce.
pub const MAX_TILES: usize = 100;

/// What a layer contributes to a cut.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum LayerRole {
    /// Cut the layer through the media.
    #[default]
    Through,
    /// Score the layer as a fold line before the outline is cut.
    Score,
    /// Leave the layer out of the job.
    Ignore,
}

impl LayerRole {
    /// Every role, in the order the layer control cycles through them.
    pub const ALL: [Self; 3] = [Self::Through, Self::Score, Self::Ignore];

    /// Short label for the layer control and CLI.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Through => "Through cut",
            Self::Score => "Score",
            Self::Ignore => "Ignore",
        }
    }

    /// Whether the layer contributes geometry at all.
    pub const fn cuts(self) -> bool {
        !matches!(self, Self::Ignore)
    }
}

/// Flattening error allowed when smoothing curves, in millimetres.
pub const CUT_TOLERANCE_MM: f32 = 0.05;

/// Where and how a document is placed on the cutter media.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct CutLayout {
    /// Lower-left job origin on the media, in millimetres.
    pub origin_x_mm: f32,
    /// Lower-left job origin on the media, in millimetres.
    pub origin_y_mm: f32,
    /// Scale applied to the document's width.
    pub scale_percent: f32,
    /// Scale applied to the document's height. Zero follows `scale_percent`, so
    /// the artwork keeps its proportions unless this is set.
    #[serde(default)]
    pub scale_y_percent: f32,
    /// Mirrors the job around its horizontal centre for cutters that need the
    /// artwork reversed (for example, cutting on the back of the media).
    pub mirror_horizontal: bool,
    /// Rotation applied to the whole job before placement, in degrees clockwise
    /// on screen. Zero leaves the artwork upright.
    #[serde(default)]
    pub rotation_degrees: f32,
    /// Usable media width in millimetres.
    pub media_width_mm: f32,
    /// Usable media length in millimetres.
    pub media_height_mm: f32,
    /// Number of copies placed across the media.
    pub copies_x: u32,
    /// Number of copies placed down the media.
    pub copies_y: u32,
    /// Space between repeated copies, in millimetres.
    pub gap_mm: f32,
    /// Place copies with true-shape nesting instead of a row/column grid.
    #[serde(default)]
    pub nest_copies: bool,
    /// Split artwork that is larger than the media into numbered sheets.
    pub tile_oversized: bool,
    /// Shared cut band between adjacent sheets, in millimetres.
    pub tile_overlap_mm: f32,
    /// Add registration crosses to every tiled sheet.
    pub registration_marks: bool,
    /// Per-machine scale and origin correction. It is applied after the job
    /// is placed on the media and before copies are made, so a corrected job
    /// is validated against the same media it is cut on.
    #[serde(default)]
    pub calibration: Calibration,
    /// Weeding aids added to the artwork before its copies are repeated, so
    /// every copy gets its own box and easy-weed splits.
    #[serde(default)]
    pub weeding: WeedingSettings,
}

impl Default for CutLayout {
    fn default() -> Self {
        Self {
            origin_x_mm: 0.0,
            origin_y_mm: 0.0,
            scale_percent: 100.0,
            scale_y_percent: 0.0,
            weeding: WeedingSettings::default(),
            mirror_horizontal: false,
            rotation_degrees: 0.0,
            media_width_mm: 584.0,
            media_height_mm: 1_000.0,
            copies_x: 1,
            copies_y: 1,
            gap_mm: 3.0,
            nest_copies: false,
            tile_oversized: true,
            tile_overlap_mm: 5.0,
            registration_marks: true,
            calibration: Calibration::identity(),
        }
    }
}

impl CutLayout {
    /// The horizontal scale as a multiplier.
    pub fn scale_x(&self) -> f32 {
        self.scale_percent / 100.0
    }

    /// The vertical scale as a multiplier. Zero in `scale_y_percent` follows the
    /// horizontal scale, which keeps the artwork proportional.
    pub fn scale_y(&self) -> f32 {
        if self.scale_y_percent.is_finite() && self.scale_y_percent > 0.0 {
            self.scale_y_percent / 100.0
        } else {
            self.scale_x()
        }
    }

    /// Fits the media size to the document's physical dimensions, capped to
    /// the cutter's limits. Origin and scale are left at their defaults.
    pub fn for_document(doc: &CanvasDoc, profile: CutterProfile) -> Self {
        let (width, height) = document_size_mm(doc);
        Self {
            media_width_mm: width.min(profile.max_media_width_mm),
            media_height_mm: height.min(profile.max_media_length_mm),
            ..Self::default()
        }
    }
}

/// One layer's cut suitability and display metadata.
#[derive(Clone, Debug, PartialEq)]
pub struct CutLayerInfo {
    /// Stable layer identifier.
    pub id: LayerId,
    /// Layer name as shown in the Layers pane.
    pub name: String,
    /// Nesting depth inside groups, starting at zero.
    pub depth: usize,
    /// Fill or stroke colour, when the path has one.
    pub color: Option<ColorRgba8>,
    /// Number of subpaths in the layer.
    pub path_count: usize,
    /// Whether the layer and all its parent groups are visible.
    pub visible: bool,
    /// Whether the layer is an editable path or imported SVG that can be cut directly.
    pub cuttable: bool,
    /// Whether the layer is an imported SVG tree rather than an ImageBear path.
    pub is_svg: bool,
    /// Whether the layer is live editable text cut from its glyph outlines.
    pub is_text: bool,
}

/// A validated cut ready for encoding and sending.
#[derive(Clone, Debug, PartialEq)]
pub struct CutPlan {
    /// Flattened geometry already placed on the media.
    pub job: CutJob,
    /// Bounding width of the cut, in millimetres.
    pub width_mm: f32,
    /// Bounding height of the cut, in millimetres.
    pub height_mm: f32,
    /// Total travelled cutting distance, in millimetres.
    pub cut_length_mm: f32,
    /// Number of flattened polylines.
    pub path_count: usize,
    /// Number of source layers that contributed geometry.
    pub layer_count: usize,
    /// Flattened geometry in document pixels for the on-canvas cut preview.
    pub preview_polylines: Vec<Polyline>,
    /// Imported SVG features that direct cutting could not apply.
    pub warnings: Vec<String>,
}

/// Outline and score jobs built from the same document in one pass.
///
/// A mixed sign puts fold lines on a [`LayerRole::Score`] layer and the
/// outline on a [`LayerRole::Through`] layer. Both plans share the placement,
/// so the score job runs first on the loaded media and the outline is cut on
/// the same origin. Either side is absent when no layer has that role.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CutFlow {
    /// Fold-line job, scored before the outline is cut.
    pub score: Option<CutPlan>,
    /// Outline job cut through the media.
    pub cut: Option<CutPlan>,
}

impl CutFlow {
    /// Whether neither role contributed geometry.
    pub fn is_empty(&self) -> bool {
        self.score.is_none() && self.cut.is_none()
    }

    /// Jobs in the order they are sent: score first, then cut through.
    pub fn jobs(&self) -> Vec<CutJob> {
        self.score
            .iter()
            .chain(self.cut.iter())
            .map(|plan| plan.job.clone())
            .collect()
    }
}

/// One fill or stroke colour in a color-separated job queue.
#[derive(Clone, Debug, PartialEq)]
pub struct ColorGroup {
    /// Fill or stroke colour, or `None` for paths without one.
    pub color: Option<ColorRgba8>,
    /// Number of through-cut layers in this group.
    pub layer_count: usize,
}

/// One through-cut job for a single vinyl colour.
#[derive(Clone, Debug, PartialEq)]
pub struct ColorCutPlan {
    /// Fill or stroke colour, or `None` for paths without one.
    pub color: Option<ColorRgba8>,
    /// Number of through-cut layers in this job.
    pub layer_count: usize,
    /// Geometry and settings for this colour.
    pub plan: CutPlan,
}

/// One numbered sheet produced by splitting oversized artwork.
#[derive(Clone, Debug, PartialEq)]
pub struct CutSheet {
    /// One-based sheet number, in left-to-right then bottom-to-top order.
    pub index: u32,
    /// One-based column in the tile grid.
    pub column: u32,
    /// One-based row in the tile grid.
    pub row: u32,
    /// Flattened geometry translated so this sheet starts at zero.
    pub job: CutJob,
    /// Media width for this sheet, in millimetres.
    pub width_mm: f32,
    /// Media length for this sheet, in millimetres.
    pub height_mm: f32,
    /// Number of paths on this sheet, including registration marks.
    pub path_count: usize,
    /// Cutting distance on this sheet, in millimetres.
    pub cut_length_mm: f32,
}

impl CutSheet {
    /// Estimated cutting time for this sheet at its job speed.
    pub fn estimated_seconds(&self) -> f32 {
        self.cut_length_mm * f32::from(self.job.passes.max(1))
            / f32::from(self.job.settings.speed_mm_s.max(1))
    }
}

/// Why a repeated copy grid needed more than one sheet.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CopyPaging {
    /// Copies placed across one sheet.
    pub copies_across: u32,
    /// Width the copies need on the media, origin included, in millimetres.
    pub needed_width_mm: f32,
    /// Width the cutter can cut on one sheet, in millimetres.
    pub available_width_mm: f32,
    /// Largest weed margin whose rebuild fits every copy on one sheet, if any.
    pub margin_to_fit_mm: Option<f32>,
}

/// A full artwork split into overlapping, numbered media sheets.
#[derive(Clone, Debug, PartialEq)]
pub struct TiledCutPlan {
    /// Number of tile columns.
    pub columns: u32,
    /// Number of tile rows.
    pub rows: u32,
    /// Shared band between adjacent tiles, in millimetres.
    pub overlap_mm: f32,
    /// Overall artwork width before tiling, in millimetres.
    pub artwork_width_mm: f32,
    /// Overall artwork height before tiling, in millimetres.
    pub artwork_height_mm: f32,
    /// Number of source layers that contributed geometry.
    pub layer_count: usize,
    /// Numbered sheets, ordered left-to-right and bottom-to-top.
    pub sheets: Vec<CutSheet>,
    /// Full artwork in document pixels for the canvas overlay.
    pub preview_polylines: Vec<Polyline>,
    /// Imported SVG features that direct cutting could not apply.
    pub warnings: Vec<String>,
    /// Why a repeated copy grid paged instead of fitting one sheet.
    pub paging: Option<CopyPaging>,
}

impl CutPlan {
    /// Estimated cutting time at the job's speed, excluding acceleration and
    /// tool-up travel.
    pub fn estimated_seconds(&self) -> f32 {
        self.cut_length_mm * f32::from(self.job.passes.max(1))
            / f32::from(self.job.settings.speed_mm_s.max(1))
    }
}

/// Lists vector and text layers in document order, bottom to top, including
/// hidden layers and imported SVG layers.
pub fn cut_layers(doc: &CanvasDoc) -> Vec<CutLayerInfo> {
    let mut out = Vec::new();
    collect_layers(&doc.layers, 0, true, &mut out);
    out
}

fn collect_layers(
    layers: &[Layer],
    depth: usize,
    parent_visible: bool,
    out: &mut Vec<CutLayerInfo>,
) {
    for layer in layers {
        let visible = parent_visible && layer.visible;
        match &layer.kind {
            LayerKind::Vector(vector) => {
                let (color, path_count, cuttable, is_svg) = match &vector.content {
                    VectorContent::Path { path, fill, stroke } => (
                        path_color(fill, stroke.as_ref()),
                        path.subpaths.len(),
                        true,
                        false,
                    ),
                    VectorContent::Svg { .. } => (None, 0, true, true),
                };
                out.push(CutLayerInfo {
                    id: layer.id,
                    name: layer.name.clone(),
                    depth,
                    color,
                    path_count,
                    visible,
                    cuttable,
                    is_svg,
                    is_text: false,
                });
            }
            LayerKind::Text(text) => {
                out.push(CutLayerInfo {
                    id: layer.id,
                    name: layer.name.clone(),
                    depth,
                    color: Some(text.color),
                    path_count: 0,
                    visible,
                    cuttable: true,
                    is_svg: false,
                    is_text: true,
                });
            }
            LayerKind::Group(group) => {
                collect_layers(&group.children, depth + 1, visible, out);
            }
            _ => {}
        }
    }
}

fn path_color(fill: &VectorFill, stroke: Option<&editor_core::VectorStroke>) -> Option<ColorRgba8> {
    if let Some(stroke) = stroke {
        return Some(stroke.color);
    }
    match fill {
        VectorFill::None => None,
        VectorFill::Solid(color) => Some(*color),
        VectorFill::LinearGradient { stops, .. } | VectorFill::RadialGradient { stops, .. } => {
            stops.first().map(|(_, color)| *color)
        }
    }
}

/// Builds a cut from the selected visible editable path layers.
///
/// Layer transforms are applied first, then the document's physical scale and
/// the user's percentage scale. The finished job is mirrored (when requested),
/// translated to the lower-left media origin, and flipped vertically because
/// document Y grows down while cutter Y grows up.
pub fn build_cut_plan(
    doc: &CanvasDoc,
    selected: &[LayerId],
    layout: CutLayout,
    settings: CutterSettings,
) -> Result<CutPlan, PlotterError> {
    build_plan_for(doc, selected, layout, settings)
}

fn build_plan_for(
    doc: &CanvasDoc,
    selected: &[LayerId],
    layout: CutLayout,
    settings: CutterSettings,
) -> Result<CutPlan, PlotterError> {
    let mm_per_px = validate_layout(doc, layout)?;
    let scale = layout.scale_x();
    let scale_y = layout.scale_y();
    let doc_to_mm = Affine2D::scale(mm_per_px * scale, mm_per_px * scale_y);
    let mut polylines = Vec::new();
    let mut warnings = Vec::new();
    let mut layer_count = 0usize;

    for info in cut_layers(doc) {
        if !selected.contains(&info.id) || !info.visible || !info.cuttable {
            continue;
        }
        let Some(layer) = doc.layer(info.id) else {
            continue;
        };

        let flattened = match &layer.kind {
            LayerKind::Vector(vector) => {
                let transform = then(vector.transform, doc_to_mm);
                match &vector.content {
                    VectorContent::Path { path, .. } => {
                        flatten_path(path, transform, CUT_TOLERANCE_MM)
                    }
                    VectorContent::Svg { raw_svg, .. } => match svg_cut_geometry(raw_svg) {
                        Ok(geometry) => {
                            warnings.extend(geometry.warnings.iter().map(|feature| {
                                format!("SVG layer \"{}\": {}", info.name, feature.message())
                            }));
                            flatten_path(&geometry.path, transform, CUT_TOLERANCE_MM)
                        }
                        Err(error) => {
                            warnings.push(format!(
                                "SVG layer \"{}\" could not be read and was not cut: {error}",
                                info.name
                            ));
                            Vec::new()
                        }
                    },
                }
            }
            // Text cuts the font's true Bezier outlines, not traced pixels,
            // with its stroke and shadow expanded into cut paths.
            LayerKind::Text(text) => {
                let (polylines, style_warnings) = styled_text_polylines(
                    text,
                    &layer.styles,
                    doc_to_mm,
                    CUT_TOLERANCE_MM,
                    mm_per_px * scale,
                );
                warnings.extend(style_warnings);
                polylines
            }
            _ => continue,
        };
        if !flattened.is_empty() {
            layer_count += 1;
            polylines.extend(flattened);
        }
    }

    finish_plan(
        polylines,
        layer_count,
        layout,
        settings,
        mm_per_px * scale,
        warnings,
    )
}

/// The largest canvas edge the document model accepts.
const MAX_CANVAS_PX: i32 = 16_384;

/// The tight document-pixel rectangle around the cut artwork.
///
/// Flattens the selected layers exactly as a cut does — imported SVG, text
/// glyph outlines, and layer transforms — and grows the result to whole pixels,
/// so cropping the canvas to this rectangle keeps every cut line on the sheet.
/// Returns `None` when nothing on those layers would cut.
pub fn cut_artwork_bounds(doc: &CanvasDoc, selected: &[LayerId]) -> Option<PixelRect> {
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    let mut found = false;
    for info in cut_layers(doc) {
        if !selected.contains(&info.id) || !info.visible || !info.cuttable {
            continue;
        }
        let Some(polylines) = layer_polylines_px(doc, &info) else {
            continue;
        };
        for polyline in &polylines {
            for point in &polyline.points {
                if !point.x.is_finite() || !point.y.is_finite() {
                    continue;
                }
                min_x = min_x.min(point.x);
                min_y = min_y.min(point.y);
                max_x = max_x.max(point.x);
                max_y = max_y.max(point.y);
                found = true;
            }
        }
    }
    if !found {
        return None;
    }
    let x = min_x.floor() as i32;
    let y = min_y.floor() as i32;
    let right = max_x.ceil() as i32;
    let bottom = max_y.ceil() as i32;
    Some(PixelRect::new(
        x,
        y,
        (right - x).clamp(1, MAX_CANVAS_PX) as u32,
        (bottom - y).clamp(1, MAX_CANVAS_PX) as u32,
    ))
}

/// Builds the outline and score jobs selected by the per-layer roles.
///
/// [`LayerRole::Through`] layers build the outline plan with `settings`, and
/// [`LayerRole::Score`] layers build the fold-line plan with
/// `score_settings`. Both plans share `layout`, so the score job can run first
/// and the outline then follows the same origin. [`LayerRole::Ignore`] layers
/// contribute nothing. When no role contributes geometry, the result is
/// [`PlotterError::NoCutLayers`].
pub fn build_cut_flow(
    doc: &CanvasDoc,
    roles: &HashMap<LayerId, LayerRole>,
    layout: CutLayout,
    settings: CutterSettings,
    score_settings: CutterSettings,
) -> Result<CutFlow, PlotterError> {
    let mut outline = Vec::new();
    let mut score = Vec::new();
    for info in cut_layers(doc) {
        match roles.get(&info.id).copied().unwrap_or_default() {
            LayerRole::Through => outline.push(info.id),
            LayerRole::Score => score.push(info.id),
            LayerRole::Ignore => {}
        }
    }
    if outline.is_empty() && score.is_empty() {
        return Err(PlotterError::NoCutLayers);
    }
    let cut = if outline.is_empty() {
        None
    } else {
        Some(build_plan_for(doc, &outline, layout, settings)?)
    };
    let score = if score.is_empty() {
        None
    } else {
        Some(build_plan_for(doc, &score, layout, score_settings)?)
    };
    Ok(CutFlow { score, cut })
}

/// Groups visible through-cut layers by fill or stroke colour.
///
/// Groups keep the first layer order, so a color-separated queue is stable
/// between previews. Score and ignored layers are not included; use
/// [`build_cut_flow`] for a mixed score and through-cut flow.
pub fn color_groups(doc: &CanvasDoc, roles: &HashMap<LayerId, LayerRole>) -> Vec<ColorGroup> {
    collect_color_layers(doc, roles)
        .into_iter()
        .map(|(color, layers)| ColorGroup {
            color,
            layer_count: layers.len(),
        })
        .collect()
}

/// Builds one through-cut job per fill or stroke colour.
///
/// Each job shares the same layout and settings, so changing vinyl and cutting
/// the next colour starts from the same origin. The returned order follows the
/// first layer in each colour group.
pub fn build_color_cut_plan(
    doc: &CanvasDoc,
    roles: &HashMap<LayerId, LayerRole>,
    layout: CutLayout,
    settings: CutterSettings,
    color: Option<(u8, u8, u8)>,
) -> Result<ColorCutPlan, PlotterError> {
    let groups = collect_color_layers(doc, roles);
    let (color, layers) = groups
        .into_iter()
        .find(|(group_color, _)| group_color.map(|color| (color.r, color.g, color.b)) == color)
        .ok_or(PlotterError::NoCutLayers)?;
    let plan = build_plan_for(doc, &layers, layout, settings)?;
    Ok(ColorCutPlan {
        color,
        layer_count: layers.len(),
        plan,
    })
}

pub fn build_color_cut_plans(
    doc: &CanvasDoc,
    roles: &HashMap<LayerId, LayerRole>,
    layout: CutLayout,
    settings: CutterSettings,
) -> Result<Vec<ColorCutPlan>, PlotterError> {
    let groups = collect_color_layers(doc, roles);
    if groups.is_empty() {
        return Err(PlotterError::NoCutLayers);
    }
    let mut plans = Vec::with_capacity(groups.len());
    for (color, layers) in groups {
        let plan = build_plan_for(doc, &layers, layout, settings)?;
        plans.push(ColorCutPlan {
            color,
            layer_count: layers.len(),
            plan,
        });
    }
    Ok(plans)
}

fn collect_color_layers(
    doc: &CanvasDoc,
    roles: &HashMap<LayerId, LayerRole>,
) -> Vec<(Option<ColorRgba8>, Vec<LayerId>)> {
    let mut groups: Vec<(Option<ColorRgba8>, Vec<LayerId>)> = Vec::new();
    for info in cut_layers(doc) {
        if !info.visible
            || !info.cuttable
            || roles.get(&info.id).copied().unwrap_or_default() != LayerRole::Through
        {
            continue;
        }
        let key = info.color.map(|color| (color.r, color.g, color.b));
        if let Some((_, layers)) = groups
            .iter_mut()
            .find(|(color, _)| color.map(|color| (color.r, color.g, color.b)) == key)
        {
            layers.push(info.id);
        } else {
            groups.push((info.color, vec![info.id]));
        }
    }
    groups
}

/// Builds a cut from the active raster layer's traced outline.
///
/// The trace uses the layer's non-empty bounds and document pixels, including
/// any raster offset. When `trace_inside_selection` is set, the current
/// selection clips the trace so only selected artwork is cut. The result then
/// follows the same scale, mirror, origin, and media validation as vector cuts.
pub fn build_raster_cut_plan(
    doc: &CanvasDoc,
    layer_id: LayerId,
    trace: RasterTraceSettings,
    trace_inside_selection: bool,
    layout: CutLayout,
    settings: CutterSettings,
) -> Result<CutPlan, PlotterError> {
    let mm_per_px = validate_layout(doc, layout)?;
    let scale = layout.scale_percent / 100.0;
    let Some(layer) = doc.layer(layer_id) else {
        return Err(PlotterError::NoRasterLayer);
    };
    if !layer.visible {
        return Err(PlotterError::NoCutLayers);
    }
    let doc_to_mm = Affine2D::scale(mm_per_px * scale, mm_per_px * scale);
    let selection = trace_inside_selection.then_some(&doc.selection);
    let traced = trace_layer_pixels(layer, trace, selection)?;
    let polylines = transform_polylines(traced, doc_to_mm);
    finish_plan(
        polylines,
        1,
        layout,
        settings,
        mm_per_px * scale,
        Vec::new(),
    )
}

/// Builds a cut from the current selection.
///
/// When the selection covers every cuttable vector layer completely, the true
/// flattened geometry is cut instead of the pixel selection boundary. That
/// keeps curves smooth and cuts a stroke once along its centreline rather than
/// outlining both sides. A partial selection, or any selection without vector
/// layers under it, falls back to the pixel mask, which is what a partial
/// selection actually covers.
pub fn build_selection_cut_plan(
    doc: &CanvasDoc,
    layout: CutLayout,
    settings: CutterSettings,
) -> Result<CutPlan, PlotterError> {
    let mm_per_px = validate_layout(doc, layout)?;
    let scale = layout.scale_x();
    let scale_y = layout.scale_y();
    let doc_to_mm = Affine2D::scale(mm_per_px * scale, mm_per_px * scale_y);

    if let Some((covered, layer_count)) = covered_vector_selection(doc) {
        let polylines = transform_polylines(covered, doc_to_mm);
        return finish_plan(
            polylines,
            layer_count,
            layout,
            settings,
            mm_per_px * scale,
            Vec::new(),
        );
    }

    let polylines = transform_polylines(trace_selection(&doc.selection)?, doc_to_mm);
    finish_plan(
        polylines,
        1,
        layout,
        settings,
        mm_per_px * scale,
        Vec::new(),
    )
}

/// The largest corner multiple a stroke or shadow offset may reach.
const STYLE_OFFSET_MITER_LIMIT: f32 = 4.0;

/// The cut geometry of a type layer with its layer effects expanded.
///
/// The canvas draws a stroke and a drop shadow over the letters; the blade has
/// to follow them, so the stroke grows the letters' filled region and the
/// shadow adds an offset copy of them. Style sizes are document pixels, and
/// `style_to_unit` converts them into the units of `transform` (millimetres for
/// a job, pixels for a preview), so the cut is the same width the canvas draws.
/// A stroke too wide to expand is reported and the plain outlines are kept
/// instead of dropping the letters from the job.
fn styled_text_polylines(
    text: &TextLayer,
    styles: &LayerStyles,
    transform: Affine2D,
    tolerance: f32,
    style_to_unit: f32,
) -> (Vec<Polyline>, Vec<String>) {
    let base = flatten_path(&text_outline::outline_paths(text), transform, tolerance);
    if base.is_empty() {
        return (base, Vec::new());
    }
    // The canvas clips a text box's copy at its bottom edge, mid-glyph where
    // the edge crosses one; the cut has to follow that edge rather than keep
    // the whole glyph or drop it.
    // The canvas clips area text to the whole box rectangle, so outlines have
    // to be cut on all four edges: a glyph with a negative bearing, an italic
    // overhang, or a word too wide for the box spills past the left, top, and
    // right edges as well as the bottom one.
    // The canvas starts its clip rectangle at the text origin as soon as either
    // dimension is set, so the left and top edges always apply; the right and
    // bottom edges only close the box in the dimension that was dragged.
    let mut base = base;
    if text.box_width.is_some() || text.box_height.is_some() {
        let left = transform.transform_point([text.pos[0], 0.0])[0];
        let top = transform.transform_point([0.0, text.pos[1]])[1];
        base = clip_to(base, ClipEdge::Left(left));
        base = clip_to(base, ClipEdge::Top(top));
    }
    if let Some(height) = text.box_height {
        let bottom = transform.transform_point([0.0, text.pos[1] + height.max(0.0)])[1];
        base = clip_to(base, ClipEdge::Bottom(bottom));
    }
    if let Some(width) = text.box_width {
        let right = transform.transform_point([text.pos[0] + width.max(0.0), 0.0])[0];
        base = clip_to(base, ClipEdge::Right(right));
    }
    if base.is_empty() {
        return (base, Vec::new());
    }

    let mut warnings = Vec::new();
    let mut polylines = base;
    let stroke = styles.stroke;
    if stroke.enabled && stroke.size > 0.0 {
        // A stroke straddles the letter's edge: outside widens the silhouette
        // by the whole width, centre by half of it, and inside leaves the
        // silhouette on the letters themselves.
        let width = stroke.size * style_to_unit;
        let grow = match stroke.position {
            StrokePosition::Outside => width,
            StrokePosition::Center => width * 0.5,
            StrokePosition::Inside => 0.0,
        };
        if grow > 0.0 {
            let (grown, expanded) = grow_filled_region(&polylines, grow);
            if !expanded {
                warnings.push(format!(
                    "a {grow:.1} mm stroke is wider than the letters can take, so the plain outlines were cut"
                ));
            }
            polylines = grown;
        }
    }

    let shadow = styles.drop_shadow;
    if shadow.enabled && (shadow.distance.abs() > f32::EPSILON || shadow.spread > 0.0) {
        let spread = shadow.spread.max(0.0) * style_to_unit;
        let silhouette = if spread > 0.0 {
            let (grown, expanded) = grow_filled_region(&polylines, spread);
            if !expanded {
                warnings.push(format!(
                    "a {spread:.1} mm shadow spread is wider than the letters can take, so the shadow cuts from the plain outlines"
                ));
            }
            grown
        } else {
            polylines.clone()
        };
        let distance = shadow.distance * style_to_unit;
        let angle = shadow.angle_deg.to_radians();
        let (dx, dy) = (distance * angle.cos(), distance * angle.sin());
        polylines.extend(silhouette.into_iter().map(|polyline| {
            Polyline {
                points: polyline
                    .points
                    .iter()
                    .map(|point| Point::new(point.x + dx, point.y + dy))
                    .collect(),
                closed: polyline.closed,
            }
        }));
    }

    (polylines, warnings)
}

/// Grows the filled region bounded by `polylines` by `distance`: outer contours
/// move out and holes move in by the same amount, so a stroke thickens a letter
/// instead of inflating its counters. A counter the stroke closes over is left
/// out of the cut, which is where the blade would find no path. The flag is
/// `false` when the offset failed and the input came back unchanged.
fn grow_filled_region(polylines: &[Polyline], distance: f32) -> (Vec<Polyline>, bool) {
    if polylines.is_empty() || distance <= 0.0 {
        return (polylines.to_vec(), true);
    }
    let outer_sign = polylines
        .iter()
        .filter(|polyline| polyline.closed && polyline.points.len() >= 3)
        .max_by(|a, b| {
            contour_area(&a.points)
                .abs()
                .total_cmp(&contour_area(&b.points).abs())
        })
        .map_or(1.0, |polyline| contour_area(&polyline.points).signum());

    let mut outer = Vec::new();
    let mut holes = Vec::new();
    for polyline in polylines {
        if polyline.closed && contour_area(&polyline.points) * outer_sign < 0.0 {
            holes.push(polyline.clone());
        } else {
            outer.push(polyline.clone());
        }
    }

    let mut grown = Vec::new();
    let mut expanded = true;
    if !outer.is_empty() {
        match offset_polylines(&outer, distance, STYLE_OFFSET_MITER_LIMIT) {
            Ok(result) => grown.extend(result.polylines),
            // A stroke wider than the letter can carry keeps the plain
            // outlines rather than cutting nothing at all.
            Err(_) => {
                expanded = false;
                grown.extend(outer);
            }
        }
    }
    if !holes.is_empty()
        && let Ok(result) = offset_polylines(&holes, -distance, STYLE_OFFSET_MITER_LIMIT)
    {
        grown.extend(result.polylines);
    }

    if grown.is_empty() {
        (polylines.to_vec(), false)
    } else {
        (grown, expanded)
    }
}

/// One edge of a text box that the canvas clips its copy against, in the
/// coordinates of the geometry being cut.
#[derive(Clone, Copy)]
enum ClipEdge {
    /// Keep everything at or above this y; document y runs downward.
    Bottom(f32),
    /// Keep everything at or to the left of this x.
    Right(f32),
    /// Keep everything at or below this y.
    Top(f32),
    /// Keep everything at or to the right of this x.
    Left(f32),
}

impl ClipEdge {
    fn inside(self, point: &Point) -> bool {
        match self {
            Self::Bottom(limit) => point.y <= limit,
            Self::Right(limit) => point.x <= limit,
            Self::Top(limit) => point.y >= limit,
            Self::Left(limit) => point.x >= limit,
        }
    }

    /// Where the segment from `a` to `b` meets the edge.
    fn meet(self, a: &Point, b: &Point) -> Point {
        match self {
            Self::Bottom(limit) => {
                let t = (limit - a.y) / (b.y - a.y);
                Point::new(a.x + (b.x - a.x) * t, limit)
            }
            Self::Right(limit) => {
                let t = (limit - a.x) / (b.x - a.x);
                Point::new(limit, a.y + (b.y - a.y) * t)
            }
            Self::Top(limit) => {
                let t = (limit - a.y) / (b.y - a.y);
                Point::new(a.x + (b.x - a.x) * t, limit)
            }
            Self::Left(limit) => {
                let t = (limit - a.x) / (b.x - a.x);
                Point::new(limit, a.y + (b.y - a.y) * t)
            }
        }
    }
}

/// Cuts polylines at one edge of a text box, the way the canvas clips the copy
/// that runs past it. Each crossing edge gets a vertex on the box line, so a
/// glyph that straddles the edge keeps its visible part with a straight cut,
/// and a contour entirely past the edge disappears.
fn clip_to(polylines: Vec<Polyline>, edge: ClipEdge) -> Vec<Polyline> {
    let mut clipped = Vec::with_capacity(polylines.len());
    for polyline in polylines {
        let points = &polyline.points;
        if points.is_empty() {
            continue;
        }
        let mut kept: Vec<Point> = Vec::with_capacity(points.len() + 2);
        for (index, current) in points.iter().enumerate() {
            let previous = if index == 0 {
                points[points.len() - 1]
            } else {
                points[index - 1]
            };
            let current_inside = edge.inside(current);
            let previous_inside = edge.inside(&previous);
            if current_inside != previous_inside {
                kept.push(edge.meet(&previous, current));
            }
            if current_inside {
                kept.push(*current);
            }
        }
        if kept.len() >= 3 {
            clipped.push(Polyline {
                points: kept,
                closed: polyline.closed,
            });
        }
    }
    clipped
}

/// Twice the signed area of a closed contour; the sign is its winding.
fn contour_area(points: &[Point]) -> f32 {
    let mut area = 0.0;
    for (index, point) in points.iter().enumerate() {
        let next = points[(index + 1) % points.len()];
        area += point.x * next.y - next.x * point.y;
    }
    area * 0.5
}

/// Flattens one cuttable layer's geometry in document pixels, with the layer
/// transform applied and no physical scale yet.
fn layer_polylines_px(doc: &CanvasDoc, info: &CutLayerInfo) -> Option<Vec<Polyline>> {
    let layer = doc.layer(info.id)?;
    match &layer.kind {
        LayerKind::Vector(vector) => {
            let transform = then(vector.transform, Affine2D::IDENTITY);
            match &vector.content {
                VectorContent::Path { path, .. } => {
                    Some(flatten_path(path, transform, CUT_TOLERANCE_MM))
                }
                VectorContent::Svg { raw_svg, .. } => svg_cut_geometry(raw_svg)
                    .ok()
                    .map(|geometry| flatten_path(&geometry.path, transform, CUT_TOLERANCE_MM)),
            }
        }
        LayerKind::Text(text) => Some(
            styled_text_polylines(
                text,
                &layer.styles,
                Affine2D::IDENTITY,
                CUT_TOLERANCE_MM,
                1.0,
            )
            .0,
        ),
        _ => None,
    }
}

/// Returns the true geometry of every cuttable vector layer when the selection
/// covers all of it.
fn covered_vector_selection(doc: &CanvasDoc) -> Option<(Vec<Polyline>, usize)> {
    if doc.selection.is_empty() {
        return None;
    }
    let mut polylines = Vec::new();
    let mut layer_count = 0usize;
    for info in cut_layers(doc) {
        if !info.visible || !info.cuttable {
            continue;
        }
        let layer = layer_polylines_px(doc, &info)?;
        if layer.is_empty() {
            continue;
        }
        if !selection_covers(doc, &layer) {
            return None;
        }
        layer_count += 1;
        polylines.extend(layer);
    }
    (!polylines.is_empty()).then_some((polylines, layer_count))
}

fn selection_covers(doc: &CanvasDoc, polylines: &[Polyline]) -> bool {
    for polyline in polylines {
        for point in &polyline.points {
            let x = point.x.round() as i32;
            let y = point.y.round() as i32;
            if doc.selection.sample(x, y) < 128 {
                return false;
            }
        }
    }
    true
}

/// Splits already-placed millimetre geometry into overlapping media sheets.
///
/// `artwork_width_mm` and `artwork_height_mm` describe the full geometry before
/// tiling. Every sheet is translated to its own zero point, and registration
/// crosses are added when `layout.registration_marks` is set. The overlap is
/// shared by adjacent sheets so the cut edges can be aligned after trimming.
pub fn tile_cut_plan(
    polylines: &[Polyline],
    artwork_width_mm: f32,
    artwork_height_mm: f32,
    preview_polylines: Vec<Polyline>,
    layer_count: usize,
    layout: CutLayout,
    settings: CutterSettings,
) -> Result<TiledCutPlan, PlotterError> {
    if !artwork_width_mm.is_finite()
        || !artwork_height_mm.is_finite()
        || artwork_width_mm < 0.0
        || artwork_height_mm < 0.0
        || artwork_width_mm == 0.0 && artwork_height_mm == 0.0
    {
        return Err(PlotterError::NoCutLayers);
    }
    if !layout.media_width_mm.is_finite()
        || !layout.media_height_mm.is_finite()
        || layout.media_width_mm <= 0.0
        || layout.media_height_mm <= 0.0
    {
        return Err(PlotterError::InvalidMedia);
    }
    if !layout.origin_x_mm.is_finite()
        || !layout.origin_y_mm.is_finite()
        || layout.origin_x_mm < 0.0
        || layout.origin_y_mm < 0.0
    {
        return Err(PlotterError::InvalidOrigin);
    }
    if !layout.tile_overlap_mm.is_finite()
        || layout.tile_overlap_mm < 0.0
        || layout.tile_overlap_mm >= layout.media_width_mm
        || layout.tile_overlap_mm >= layout.media_height_mm
    {
        return Err(PlotterError::InvalidOverlap);
    }
    let step_x = layout.media_width_mm - layout.tile_overlap_mm;
    let step_y = layout.media_height_mm - layout.tile_overlap_mm;
    if !step_x.is_finite() || !step_y.is_finite() || step_x <= 0.0 || step_y <= 0.0 {
        return Err(PlotterError::InvalidOverlap);
    }
    let columns = tile_count(artwork_width_mm, layout.media_width_mm, step_x);
    let rows = tile_count(artwork_height_mm, layout.media_height_mm, step_y);
    let count = (columns as usize).saturating_mul(rows as usize);
    if count > MAX_TILES {
        return Err(PlotterError::TooManyTiles {
            count,
            max: MAX_TILES,
        });
    }

    let mut sheets = Vec::with_capacity(count);
    for row in 0..rows {
        for column in 0..columns {
            let start_x = column as f32 * step_x;
            let start_y = row as f32 * step_y;
            let rect = ClipRect {
                min_x: start_x,
                min_y: start_y,
                max_x: start_x + layout.media_width_mm,
                max_y: start_y + layout.media_height_mm,
            };
            let mut sheet_polylines = Vec::new();
            for polyline in polylines {
                for mut clipped in clip_polyline_to_rect(polyline, rect) {
                    let mut max_x = 0.0f32;
                    let mut max_y = 0.0f32;
                    for point in &mut clipped.points {
                        point.x = point.x - start_x + layout.origin_x_mm;
                        point.y = point.y - start_y + layout.origin_y_mm;
                        max_x = max_x.max(point.x);
                        max_y = max_y.max(point.y);
                    }
                    if max_x > layout.media_width_mm + 1.0e-4
                        || max_y > layout.media_height_mm + 1.0e-4
                    {
                        return Err(PlotterError::DoesNotFitMedia {
                            width_mm: max_x.ceil() as u32,
                            height_mm: max_y.ceil() as u32,
                            media_width_mm: layout.media_width_mm.floor() as u32,
                            media_height_mm: layout.media_height_mm.floor() as u32,
                        });
                    }
                    if clipped.points.len() >= 2 {
                        sheet_polylines.push(clipped);
                    }
                }
            }
            if sheet_polylines.is_empty() {
                continue;
            }
            // The correction belongs to the machine, so it is applied to the
            // artwork only. Registration crosses stay in raw media
            // coordinates so tiled panels still align after trimming.
            layout.calibration.apply(&mut sheet_polylines);
            for polyline in &sheet_polylines {
                for point in &polyline.points {
                    if point.x < -1.0e-4
                        || point.y < -1.0e-4
                        || point.x > layout.media_width_mm + 1.0e-4
                        || point.y > layout.media_height_mm + 1.0e-4
                    {
                        return Err(PlotterError::DoesNotFitMedia {
                            width_mm: point.x.max(0.0).ceil() as u32,
                            height_mm: point.y.max(0.0).ceil() as u32,
                            media_width_mm: layout.media_width_mm.floor() as u32,
                            media_height_mm: layout.media_height_mm.floor() as u32,
                        });
                    }
                }
            }
            if layout.registration_marks {
                add_registration_marks(
                    &mut sheet_polylines,
                    layout.media_width_mm,
                    layout.media_height_mm,
                    layout.tile_overlap_mm,
                );
            }
            let cut_length_mm = sheet_polylines.iter().map(polyline_length).sum();
            let path_count = sheet_polylines.len();
            sheets.push(CutSheet {
                index: sheets.len() as u32 + 1,
                column: column + 1,
                row: row + 1,
                job: CutJob::new(sheet_polylines, settings),
                width_mm: layout.media_width_mm,
                height_mm: layout.media_height_mm,
                path_count,
                cut_length_mm,
            });
        }
    }
    if sheets.is_empty() {
        return Err(PlotterError::NoCutLayers);
    }

    Ok(TiledCutPlan {
        columns,
        rows,
        overlap_mm: layout.tile_overlap_mm,
        artwork_width_mm,
        artwork_height_mm,
        layer_count,
        sheets,
        preview_polylines,
        warnings: Vec::new(),
        paging: None,
    })
}

fn tile_count(length_mm: f32, tile_mm: f32, step_mm: f32) -> u32 {
    if length_mm <= tile_mm + 1.0e-4 {
        1
    } else {
        (((length_mm - tile_mm) / step_mm).ceil() as u32).saturating_add(1)
    }
}

#[derive(Clone, Copy)]
struct ClipRect {
    min_x: f32,
    min_y: f32,
    max_x: f32,
    max_y: f32,
}

impl ClipRect {
    fn contains(self, point: Point) -> bool {
        point.x >= self.min_x
            && point.x <= self.max_x
            && point.y >= self.min_y
            && point.y <= self.max_y
    }
}

fn clip_polyline_to_rect(polyline: &Polyline, rect: ClipRect) -> Vec<Polyline> {
    if polyline.points.len() < 2 {
        return Vec::new();
    }
    if polyline.points.iter().all(|point| rect.contains(*point)) {
        return vec![polyline.clone()];
    }

    let mut out = Vec::new();
    let mut run: Vec<Point> = Vec::new();
    let segment_count = if polyline.closed {
        polyline.points.len()
    } else {
        polyline.points.len() - 1
    };
    for index in 0..segment_count {
        let a = polyline.points[index];
        let b = polyline.points[(index + 1) % polyline.points.len()];
        let Some((start, end)) = clip_segment(a, b, rect) else {
            flush_run(&mut run, &mut out);
            continue;
        };
        if distance(start, end) < 1.0e-5 {
            continue;
        }
        if let Some(last) = run.last().copied()
            && distance(last, start) > 1.0e-4
        {
            flush_run(&mut run, &mut out);
        }
        if run.is_empty() {
            run.push(start);
        }
        if distance(*run.last().expect("run has a start"), end) > 1.0e-5 {
            run.push(end);
        }
        if !rect.contains(b) {
            flush_run(&mut run, &mut out);
        }
    }
    flush_run(&mut run, &mut out);
    out
}

fn flush_run(run: &mut Vec<Point>, out: &mut Vec<Polyline>) {
    if run.len() >= 2 {
        out.push(Polyline {
            points: std::mem::take(run),
            closed: false,
        });
    } else {
        run.clear();
    }
}

fn clip_segment(a: Point, b: Point, rect: ClipRect) -> Option<(Point, Point)> {
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let mut t0 = 0.0f32;
    let mut t1 = 1.0f32;
    for (p, q) in [
        (-dx, a.x - rect.min_x),
        (dx, rect.max_x - a.x),
        (-dy, a.y - rect.min_y),
        (dy, rect.max_y - a.y),
    ] {
        if p.abs() < 1.0e-6 {
            if q < 0.0 {
                return None;
            }
        } else {
            let ratio = q / p;
            if p < 0.0 {
                if ratio > t1 {
                    return None;
                }
                t0 = t0.max(ratio);
            } else {
                if ratio < t0 {
                    return None;
                }
                t1 = t1.min(ratio);
            }
        }
    }
    if t0 > t1 {
        return None;
    }
    Some((
        Point::new(a.x + dx * t0, a.y + dy * t0),
        Point::new(a.x + dx * t1, a.y + dy * t1),
    ))
}

fn add_registration_marks(
    polylines: &mut Vec<Polyline>,
    width_mm: f32,
    height_mm: f32,
    overlap_mm: f32,
) {
    let inset = (overlap_mm + 2.0).max(2.0);
    let x0 = inset.min(width_mm * 0.25);
    let y0 = inset.min(height_mm * 0.25);
    let x1 = (width_mm - x0).max(x0);
    let y1 = (height_mm - y0).max(y0);
    let arm = (x0.min(y0) * 0.4).clamp(0.5, 3.0);
    for (x, y) in [(x0, y0), (x1, y0), (x0, y1), (x1, y1)] {
        polylines.push(Polyline {
            points: vec![Point::new(x - arm, y), Point::new(x + arm, y)],
            closed: false,
        });
        polylines.push(Polyline {
            points: vec![Point::new(x, y - arm), Point::new(x, y + arm)],
            closed: false,
        });
    }
}

fn validate_layout(doc: &CanvasDoc, layout: CutLayout) -> Result<f32, PlotterError> {
    if !doc.dpi.is_finite() || doc.dpi <= 0.0 {
        return Err(PlotterError::InvalidDpi);
    }
    let scale = layout.scale_percent / 100.0;
    if !scale.is_finite() || scale <= 0.0 {
        return Err(PlotterError::InvalidScale);
    }
    if !layout.media_width_mm.is_finite()
        || !layout.media_height_mm.is_finite()
        || layout.media_width_mm <= 0.0
        || layout.media_height_mm <= 0.0
    {
        return Err(PlotterError::InvalidMedia);
    }
    if !layout.origin_x_mm.is_finite()
        || !layout.origin_y_mm.is_finite()
        || layout.origin_x_mm < 0.0
        || layout.origin_y_mm < 0.0
    {
        return Err(PlotterError::InvalidOrigin);
    }
    if !(1..=50).contains(&layout.copies_x) || !(1..=50).contains(&layout.copies_y) {
        return Err(PlotterError::InvalidCopies);
    }
    if !layout.gap_mm.is_finite() || layout.gap_mm < 0.0 {
        return Err(PlotterError::InvalidGap);
    }
    Ok(25.4 / doc.dpi)
}

fn transform_polylines(mut polylines: Vec<Polyline>, transform: Affine2D) -> Vec<Polyline> {
    for polyline in &mut polylines {
        for point in &mut polyline.points {
            let transformed = transform.transform_point([point.x, point.y]);
            *point = Point::new(transformed[0], transformed[1]);
        }
    }
    polylines
}

fn no_cut_layers(warnings: Vec<String>) -> PlotterError {
    if warnings.is_empty() {
        PlotterError::NoCutLayers
    } else {
        PlotterError::NoCutGeometry { warnings }
    }
}

fn finish_plan(
    mut polylines: Vec<Polyline>,
    layer_count: usize,
    layout: CutLayout,
    settings: CutterSettings,
    doc_scale: f32,
    warnings: Vec<String>,
) -> Result<CutPlan, PlotterError> {
    let point_count: usize = polylines.iter().map(|polyline| polyline.points.len()).sum();
    let copies = layout.copies_x as usize * layout.copies_y as usize;
    let repeated_points = point_count.saturating_mul(copies);
    if repeated_points > MAX_CUT_POINTS {
        return Err(PlotterError::TooManyPoints {
            count: repeated_points,
            max: MAX_CUT_POINTS,
        });
    }
    if polylines.is_empty() {
        return Err(no_cut_layers(warnings));
    }

    // Rotation happens before placement, so the copies, the fit check, and the
    // preview all see the turned artwork.
    rotate_polylines(&mut polylines, layout.rotation_degrees);

    // Weeding belongs to the artwork, not the sheet: adding it before the copies
    // are placed gives every copy its own box and easy-weed splits, and keeps the
    // copies the gap apart instead of boxing them in together.
    if layout.weeding.box_enabled
        || layout.weeding.horizontal_split
        || layout.weeding.vertical_split
        || layout.weeding.section_splits
    {
        add_weeding(&mut polylines, layout.weeding);
    }

    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for polyline in &polylines {
        for point in &polyline.points {
            min_x = min_x.min(point.x);
            min_y = min_y.min(point.y);
            max_x = max_x.max(point.x);
            max_y = max_y.max(point.y);
        }
    }
    if !min_x.is_finite() || !min_y.is_finite() || !max_x.is_finite() || !max_y.is_finite() {
        return Err(PlotterError::NonFiniteCoordinate);
    }

    let art_width_mm = max_x - min_x;
    let art_height_mm = max_y - min_y;
    if art_width_mm == 0.0 && art_height_mm == 0.0 {
        return Err(no_cut_layers(warnings));
    }
    // The bounds already include the weeding box, so the gap is the clear sheet
    // between neighbouring boxes.
    let grid_width_mm = art_width_mm * layout.copies_x as f32
        + layout.gap_mm * (layout.copies_x.saturating_sub(1)) as f32;
    let grid_height_mm = art_height_mm * layout.copies_y as f32
        + layout.gap_mm * (layout.copies_y.saturating_sub(1)) as f32;
    if !layout.nest_copies {
        let right = layout.origin_x_mm + grid_width_mm;
        let top = layout.origin_y_mm + grid_height_mm;
        if right > layout.media_width_mm || top > layout.media_height_mm {
            return Err(PlotterError::DoesNotFitMedia {
                width_mm: right.ceil() as u32,
                height_mm: top.ceil() as u32,
                media_width_mm: layout.media_width_mm.floor() as u32,
                media_height_mm: layout.media_height_mm.floor() as u32,
            });
        }
    }

    let preview_polylines = preview_polylines(&polylines, doc_scale);
    let path_count = polylines.len() * copies;
    let mirror_sum = if layout.mirror_horizontal {
        min_x + max_x
    } else {
        0.0
    };
    let width_mm;
    let height_mm;
    let mut repeated = Vec::with_capacity(path_count);
    if layout.nest_copies {
        let mut base = polylines;
        for polyline in &mut base {
            for point in &mut polyline.points {
                if layout.mirror_horizontal {
                    point.x = mirror_sum - point.x;
                }
                point.x -= min_x;
                point.y = max_y - point.y;
            }
        }
        let available_width = layout.media_width_mm - layout.origin_x_mm;
        let available_length = layout.media_height_mm - layout.origin_y_mm;
        let nested = nest_copies(
            &base,
            copies,
            NestOptions {
                media_width_mm: available_width,
                media_length_mm: available_length,
                gap_mm: layout.gap_mm,
                rotate: true,
            },
        )
        .map_err(|error| PlotterError::Nesting(error.to_string()))?;
        width_mm = nested.width_mm;
        height_mm = nested.length_mm;
        for part in nested.parts {
            for mut polyline in part.polylines {
                for point in &mut polyline.points {
                    point.x += layout.origin_x_mm;
                    point.y += layout.origin_y_mm;
                }
                repeated.push(polyline);
            }
        }
    } else {
        for polyline in &mut polylines {
            for point in &mut polyline.points {
                if layout.mirror_horizontal {
                    point.x = mirror_sum - point.x;
                }
                point.x = layout.origin_x_mm + (point.x - min_x);
                point.y = layout.origin_y_mm + (max_y - point.y);
            }
        }

        for copy_y in 0..layout.copies_y {
            for copy_x in 0..layout.copies_x {
                let dx = copy_x as f32 * (art_width_mm + layout.gap_mm);
                let dy = copy_y as f32 * (art_height_mm + layout.gap_mm);
                for polyline in &polylines {
                    let mut copy = polyline.clone();
                    for point in &mut copy.points {
                        point.x += dx;
                        point.y += dy;
                    }
                    repeated.push(copy);
                }
            }
        }
        width_mm = grid_width_mm;
        height_mm = grid_height_mm;
    }

    layout.calibration.apply(&mut repeated);
    let mut final_min_x = f32::INFINITY;
    let mut final_min_y = f32::INFINITY;
    let mut final_max_x = f32::NEG_INFINITY;
    let mut final_max_y = f32::NEG_INFINITY;
    for polyline in &repeated {
        for point in &polyline.points {
            final_min_x = final_min_x.min(point.x);
            final_min_y = final_min_y.min(point.y);
            final_max_x = final_max_x.max(point.x);
            final_max_y = final_max_y.max(point.y);
        }
    }
    if final_min_x < -1.0e-4
        || final_min_y < -1.0e-4
        || final_max_x > layout.media_width_mm + 1.0e-4
        || final_max_y > layout.media_height_mm + 1.0e-4
    {
        return Err(PlotterError::DoesNotFitMedia {
            width_mm: final_max_x.max(0.0).ceil() as u32,
            height_mm: final_max_y.max(0.0).ceil() as u32,
            media_width_mm: layout.media_width_mm.floor() as u32,
            media_height_mm: layout.media_height_mm.floor() as u32,
        });
    }
    let cut_length_mm = repeated.iter().map(polyline_length).sum::<f32>();

    Ok(CutPlan {
        job: CutJob::new(repeated, settings),
        width_mm,
        height_mm,
        cut_length_mm,
        path_count,
        layer_count,
        preview_polylines,
        warnings,
    })
}

/// Turns flattened geometry about its own centre. A positive angle is
/// clockwise on screen, where document y grows down. Anything that is not a
/// finite angle, or a whole turn, is left alone.
fn rotate_polylines(polylines: &mut [Polyline], degrees: f32) {
    if !degrees.is_finite() {
        return;
    }
    let angle = degrees.rem_euclid(360.0);
    if angle <= 1.0e-3 {
        return;
    }
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for point in polylines.iter().flat_map(|polyline| &polyline.points) {
        if !point.x.is_finite() || !point.y.is_finite() {
            return;
        }
        min_x = min_x.min(point.x);
        min_y = min_y.min(point.y);
        max_x = max_x.max(point.x);
        max_y = max_y.max(point.y);
    }
    if !min_x.is_finite() || !min_y.is_finite() {
        return;
    }
    let center_x = (min_x + max_x) * 0.5;
    let center_y = (min_y + max_y) * 0.5;
    let (sin, cos) = angle.to_radians().sin_cos();
    for point in polylines
        .iter_mut()
        .flat_map(|polyline| polyline.points.iter_mut())
    {
        let dx = point.x - center_x;
        let dy = point.y - center_y;
        point.x = center_x + dx * cos - dy * sin;
        point.y = center_y + dx * sin + dy * cos;
    }
}

fn preview_polylines(polylines: &[Polyline], doc_scale: f32) -> Vec<Polyline> {
    let inv = 1.0 / doc_scale;
    polylines
        .iter()
        .map(|polyline| Polyline {
            points: polyline
                .points
                .iter()
                .map(|point| Point::new(point.x * inv, point.y * inv))
                .collect(),
            closed: polyline.closed,
        })
        .collect()
}

fn polyline_length(polyline: &Polyline) -> f32 {
    let mut length = 0.0;
    for pair in polyline.points.windows(2) {
        length += distance(pair[0], pair[1]);
    }
    if polyline.closed
        && let (Some(first), Some(last)) = (polyline.points.first(), polyline.points.last())
    {
        length += distance(*last, *first);
    }
    length
}

fn distance(a: Point, b: Point) -> f32 {
    ((b.x - a.x).powi(2) + (b.y - a.y).powi(2)).sqrt()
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

fn document_size_mm(doc: &CanvasDoc) -> (f32, f32) {
    if !doc.dpi.is_finite() || doc.dpi <= 0.0 {
        return (1.0, 1.0);
    }
    let mm_per_px = 25.4 / doc.dpi;
    (
        (doc.width as f32 * mm_per_px).max(1.0),
        (doc.height as f32 * mm_per_px).max(1.0),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RasterTraceSettings;
    use editor_core::{AnchorPoint, MarqueeMode, PixelRect, SelectionOp, VectorPath};

    fn path_doc(width: u32, height: u32) -> CanvasDoc {
        let mut doc = CanvasDoc::new_blank("Cut test", width, height, None);
        doc.dpi = 25.4;
        doc
    }

    /// The box clip cuts a contour at every edge, not only the bottom one.
    #[test]
    fn clip_to_cuts_a_contour_at_each_box_edge() {
        let square = |x0: f32, y0: f32, x1: f32, y1: f32| Polyline {
            points: vec![
                Point::new(x0, y0),
                Point::new(x1, y0),
                Point::new(x1, y1),
                Point::new(x0, y1),
            ],
            closed: true,
        };
        let clipped = |edge: ClipEdge| {
            let out = clip_to(vec![square(10.0, 10.0, 30.0, 30.0)], edge);
            assert_eq!(out.len(), 1, "the square straddles every edge");
            out.into_iter().next().expect("the clipped contour")
        };

        let bottom = clipped(ClipEdge::Bottom(20.0));
        assert!(bottom.points.iter().all(|point| point.y <= 20.0 + 0.01));
        assert!(
            bottom
                .points
                .iter()
                .any(|point| (point.y - 20.0).abs() < 0.01)
        );

        let right = clipped(ClipEdge::Right(20.0));
        assert!(right.points.iter().all(|point| point.x <= 20.0 + 0.01));
        assert!(
            right
                .points
                .iter()
                .any(|point| (point.x - 20.0).abs() < 0.01)
        );

        let left = clipped(ClipEdge::Left(15.0));
        assert!(left.points.iter().all(|point| point.x >= 15.0 - 0.01));
        assert!(
            left.points
                .iter()
                .any(|point| (point.x - 15.0).abs() < 0.01)
        );

        let top = clipped(ClipEdge::Top(15.0));
        assert!(top.points.iter().all(|point| point.y >= 15.0 - 0.01));
        assert!(top.points.iter().any(|point| (point.y - 15.0).abs() < 0.01));

        // A contour entirely past an edge is dropped, not squashed onto it.
        assert!(clip_to(vec![square(40.0, 40.0, 50.0, 50.0)], ClipEdge::Right(20.0)).is_empty());
        assert!(clip_to(vec![square(40.0, 40.0, 50.0, 50.0)], ClipEdge::Bottom(20.0)).is_empty());
    }

    /// A text box's height cuts the glyph outlines at its bottom edge, mid
    /// glyph, the way the canvas clips the copy — not by dropping whole lines.
    #[test]
    fn a_text_box_clips_glyph_outlines_at_its_bottom_edge() {
        if editor_core::list_system_font_families().is_empty() {
            return;
        }
        let mut doc = path_doc(200, 200);
        let mut text = TextLayer::new("HELLO", [10.0, 90.0], ColorRgba8::BLACK, 200, 200);
        text.font_size = 80.0;
        text.box_width = Some(180.0);
        text.box_height = Some(40.0);
        let id = doc.add_text_layer("Type", text);
        let layer = doc.layer(id).expect("the text layer");
        let text = layer.as_text().expect("text");

        let polylines = styled_text_polylines(
            text,
            &layer.styles,
            Affine2D::IDENTITY,
            CUT_TOLERANCE_MM,
            1.0,
        )
        .0;

        assert!(!polylines.is_empty(), "part of the glyphs remains");
        let bottom = text.pos[1] + 40.0;
        for polyline in &polylines {
            for point in &polyline.points {
                assert!(
                    point.y <= bottom + 0.01,
                    "a cut point at {} is below the box bottom {bottom}",
                    point.y
                );
            }
        }
        assert!(
            polylines.iter().any(|polyline| polyline
                .points
                .iter()
                .any(|point| (point.y - bottom).abs() < 0.01)),
            "no contour follows the box's bottom edge"
        );
        // The other two edges hold too: nothing spills left of the box or
        // above its top.
        let left = text.pos[0];
        let top = text.pos[1];
        for polyline in &polylines {
            for point in &polyline.points {
                assert!(
                    point.x >= left - 0.01,
                    "a cut point at {} is left of the box edge {left}",
                    point.x
                );
                assert!(
                    point.y >= top - 0.01,
                    "a cut point at {} is above the box top {top}",
                    point.y
                );
            }
        }

        // Glyphs that overflow a narrow box are clipped at its right edge too.
        // One 120 px W in a 64 px box cannot wrap, so it overflows the width.
        let mut wide = TextLayer::new("WW", [10.0, 90.0], ColorRgba8::BLACK, 200, 200);
        wide.font_size = 120.0;
        wide.box_width = Some(64.0);
        wide.box_height = Some(200.0);
        let wide_id = doc.add_text_layer("Wide", wide);
        let wide_layer = doc.layer(wide_id).expect("the wide text layer");
        let wide_text = wide_layer.as_text().expect("text");
        let clipped = styled_text_polylines(
            wide_text,
            &wide_layer.styles,
            Affine2D::IDENTITY,
            CUT_TOLERANCE_MM,
            1.0,
        )
        .0;

        assert!(!clipped.is_empty(), "part of the overflow remains");
        let right = wide_text.pos[0] + 64.0;
        let wide_left = wide_text.pos[0];
        for polyline in &clipped {
            for point in &polyline.points {
                assert!(
                    point.x >= wide_left - 0.01,
                    "a cut point at {} is left of the narrow box",
                    point.x
                );
            }
        }
        for polyline in &clipped {
            for point in &polyline.points {
                assert!(
                    point.x <= right + 0.01,
                    "a cut point at {} runs past the box's right edge {right}",
                    point.x
                );
            }
        }
        assert!(
            clipped.iter().any(|polyline| polyline
                .points
                .iter()
                .any(|point| (point.x - right).abs() < 0.01)),
            "no contour follows the box's right edge"
        );
    }

    /// Type effects reach the blade. Outside stroke widens the cut by its full
    /// width, centre by half of it, and inside leaves the letters' silhouette;
    /// a drop shadow adds an offset copy of the letters. At 25.4 dpi one
    /// document pixel is one millimetre, so the sizes read directly.
    #[test]
    fn layer_styles_change_the_cut_geometry() {
        if editor_core::list_system_font_families().is_empty() {
            return;
        }
        let mut doc = path_doc(600, 300);
        let text = TextLayer::new("O", [120.0, 220.0], ColorRgba8::BLACK, 600, 300);
        let id = doc.add_text_layer("Type", text);
        let layout = CutLayout {
            media_width_mm: 800.0,
            media_height_mm: 800.0,
            origin_x_mm: 0.0,
            origin_y_mm: 0.0,
            ..CutLayout::default()
        };
        let cut = |doc: &CanvasDoc| {
            build_cut_plan(doc, &[id], layout, CutterSettings::new(80, 100))
                .expect("the letters fit the media")
        };

        let plain = cut(&doc);
        assert!(plain.width_mm > 0.0, "the letter cuts");

        let stroke = |position| LayerStyles {
            stroke: editor_core::StrokeStyle {
                enabled: true,
                size: 2.0,
                position,
                ..Default::default()
            },
            ..LayerStyles::default()
        };

        doc.set_layer_styles(id, stroke(StrokePosition::Outside));
        assert!(
            doc.layer(id)
                .is_some_and(|layer| layer.styles.stroke.enabled),
            "the stroke style did not reach the layer"
        );
        let outside = cut(&doc);
        assert!(
            (outside.width_mm - (plain.width_mm + 4.0)).abs() < 0.6,
            "outside stroke grew {} to {} mm instead of {} mm",
            plain.width_mm,
            outside.width_mm,
            plain.width_mm + 4.0
        );

        doc.set_layer_styles(id, stroke(StrokePosition::Center));
        let centre = cut(&doc);
        assert!(
            (centre.width_mm - (plain.width_mm + 2.0)).abs() < 0.6,
            "centre stroke grew {} to {} mm instead of {} mm",
            plain.width_mm,
            centre.width_mm,
            plain.width_mm + 2.0
        );

        doc.set_layer_styles(id, stroke(StrokePosition::Inside));
        let inside = cut(&doc);
        assert!(
            (inside.width_mm - plain.width_mm).abs() < 0.01,
            "inside stroke moved the silhouette from {} to {} mm",
            plain.width_mm,
            inside.width_mm
        );
        assert_eq!(
            inside.path_count, plain.path_count,
            "inside stroke added cut paths"
        );

        // A shadow to the right of the letters is a second silhouette that
        // reaches further than the letters themselves.
        doc.set_layer_styles(
            id,
            LayerStyles {
                drop_shadow: editor_core::DropShadowStyle {
                    enabled: true,
                    distance: 8.0,
                    angle_deg: 0.0,
                    spread: 0.0,
                    ..Default::default()
                },
                ..LayerStyles::default()
            },
        );
        let shadow = cut(&doc);
        assert!(
            (shadow.width_mm - (plain.width_mm + 8.0)).abs() < 0.6,
            "the shadow extended the cut to {} instead of {} mm",
            shadow.width_mm,
            plain.width_mm + 8.0
        );
        assert!(
            shadow.path_count > plain.path_count,
            "the shadow added no cut path: {} vs {}",
            shadow.path_count,
            plain.path_count
        );
    }

    fn add_square(
        doc: &mut CanvasDoc,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        color: ColorRgba8,
    ) -> LayerId {
        doc.add_vector_layer(
            "Square",
            VectorContent::Path {
                path: VectorPath::rectangle(x, y, w, h, 0.0),
                fill: VectorFill::Solid(color),
                stroke: None,
            },
            Affine2D::IDENTITY,
        )
    }

    #[test]
    fn weeding_is_added_before_the_copies_so_each_copy_gets_a_box() {
        let mut doc = path_doc(100, 80);
        let red = ColorRgba8::from_rgba(255, 0, 0, 255);
        let id = add_square(&mut doc, 10.0, 20.0, 30.0, 15.0, red);
        let layout = CutLayout {
            scale_percent: 100.0,
            scale_y_percent: 0.0,
            copies_x: 2,
            copies_y: 1,
            gap_mm: 5.0,
            origin_x_mm: 0.0,
            origin_y_mm: 0.0,
            media_width_mm: 200.0,
            media_height_mm: 200.0,
            weeding: WeedingSettings {
                box_enabled: true,
                margin_mm: 2.0,
                ..WeedingSettings::default()
            },
            ..CutLayout::default()
        };

        let plan = build_cut_plan(&doc, &[id], layout, CutterSettings::new(80, 100))
            .expect("the two copies fit");

        let mut boxes: Vec<(f32, f32)> = plan
            .job
            .polylines
            .iter()
            .filter(|path| path.closed)
            .filter_map(|path| {
                let min_x = path
                    .points
                    .iter()
                    .map(|point| point.x)
                    .fold(f32::INFINITY, f32::min);
                let max_x = path
                    .points
                    .iter()
                    .map(|point| point.x)
                    .fold(f32::NEG_INFINITY, f32::max);
                let min_y = path
                    .points
                    .iter()
                    .map(|point| point.y)
                    .fold(f32::INFINITY, f32::min);
                let max_y = path
                    .points
                    .iter()
                    .map(|point| point.y)
                    .fold(f32::NEG_INFINITY, f32::max);
                // The 30 x 15 mm artwork with its 2 mm weeding margin.
                ((max_x - min_x - 34.0).abs() < 0.01 && (max_y - min_y - 19.0).abs() < 0.01)
                    .then_some((min_x, min_y))
            })
            .collect();
        boxes.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));

        assert_eq!(boxes.len(), 2, "one weeding box per copy");
        // The 5 mm gap is the clear sheet between the two boxes.
        assert!(
            (boxes[1].0 - boxes[0].0 - 39.0).abs() < 0.01,
            "the copies are a gap apart: {boxes:?}"
        );
    }

    #[test]
    fn artwork_bounds_cover_every_selected_layer() {
        let mut doc = path_doc(100, 80);
        let red = ColorRgba8::from_rgba(255, 0, 0, 255);
        let first = add_square(&mut doc, 10.0, 20.0, 30.0, 15.0, red);
        let second = add_square(&mut doc, 50.0, 5.0, 10.0, 10.0, red);

        let bounds = cut_artwork_bounds(&doc, &[first, second]).expect("both squares");

        assert_eq!(bounds, PixelRect::new(10, 5, 50, 30));
    }

    #[test]
    fn artwork_bounds_ignore_layers_that_are_not_selected() {
        let mut doc = path_doc(100, 80);
        let red = ColorRgba8::from_rgba(255, 0, 0, 255);
        let kept = add_square(&mut doc, 10.0, 20.0, 30.0, 15.0, red);
        let _other = add_square(&mut doc, 60.0, 60.0, 20.0, 15.0, red);

        let bounds = cut_artwork_bounds(&doc, &[kept]).expect("the selected square");

        assert_eq!(bounds, PixelRect::new(10, 20, 30, 15));
    }

    #[test]
    fn artwork_bounds_are_empty_without_selected_geometry() {
        let doc = path_doc(100, 80);

        assert_eq!(cut_artwork_bounds(&doc, &[]), None);
    }

    #[test]
    fn path_layers_are_listed_with_colors_and_path_counts() {
        let mut doc = path_doc(100, 100);
        let id = add_square(
            &mut doc,
            0.0,
            0.0,
            10.0,
            5.0,
            ColorRgba8::from_rgba(20, 40, 60, 255),
        );

        let layers = cut_layers(&doc);
        assert_eq!(layers.len(), 1);
        assert_eq!(layers[0].id, id);
        assert_eq!(layers[0].path_count, 1);
        assert_eq!(
            layers[0].color,
            Some(ColorRgba8::from_rgba(20, 40, 60, 255))
        );
        assert!(layers[0].cuttable);
    }

    #[test]
    fn a_rotated_job_is_turned_before_it_is_placed() {
        let mut doc = path_doc(100, 100);
        let id = add_square(&mut doc, 10.0, 10.0, 40.0, 20.0, ColorRgba8::BLACK);

        // A cut area too narrow for the upright 40 mm square, but wide enough
        // once it is turned on its side.
        let narrow = CutLayout {
            media_width_mm: 30.0,
            media_height_mm: 60.0,
            ..CutLayout::default()
        };
        assert!(build_cut_plan(&doc, &[id], narrow, CutterSettings::new(80, 100)).is_err());

        let turned = build_cut_plan(
            &doc,
            &[id],
            CutLayout {
                rotation_degrees: 90.0,
                ..narrow
            },
            CutterSettings::new(80, 100),
        )
        .expect("the turned job fits the narrow cut area");
        assert!((turned.width_mm - 20.0).abs() < 0.01, "{}", turned.width_mm);
        assert!(
            (turned.height_mm - 40.0).abs() < 0.01,
            "{}",
            turned.height_mm
        );
    }

    #[test]
    fn dpi_conversion_places_the_job_at_the_media_origin() {
        let mut doc = path_doc(100, 100);
        let id = add_square(&mut doc, 10.0, 10.0, 20.0, 10.0, ColorRgba8::BLACK);

        let plan = build_cut_plan(
            &doc,
            &[id],
            CutLayout::default(),
            CutterSettings::new(80, 100),
        )
        .expect("plan should build");

        assert!((plan.width_mm - 20.0).abs() < 1e-4);
        assert!((plan.height_mm - 10.0).abs() < 1e-4);
        assert_eq!(plan.path_count, 1);
        assert_eq!(plan.layer_count, 1);
        let points = &plan.job.polylines[0].points;
        assert!((points[0].x - 0.0).abs() < 1e-4);
        assert!((points[0].y - 10.0).abs() < 1e-4);
        assert!((points[1].x - 20.0).abs() < 1e-4);
        assert!((points[1].y - 10.0).abs() < 1e-4);
        assert!((plan.cut_length_mm - 60.0).abs() < 1e-4);
    }

    #[test]
    fn mirror_reverses_the_job_horizontally() {
        let mut doc = path_doc(100, 100);
        let id = doc.add_vector_layer(
            "Line",
            VectorContent::Path {
                path: VectorPath::line([0.0, 0.0], [10.0, 0.0]),
                fill: VectorFill::None,
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        let layout = CutLayout {
            mirror_horizontal: true,
            ..CutLayout::default()
        };

        let plan = build_cut_plan(&doc, &[id], layout, CutterSettings::new(80, 100))
            .expect("plan should build");
        let points = &plan.job.polylines[0].points;
        assert!((points[0].x - 10.0).abs() < 1e-4);
        assert!((points[1].x - 0.0).abs() < 1e-4);
    }

    #[test]
    fn selected_layers_limit_the_job() {
        let mut doc = path_doc(100, 100);
        let first = add_square(&mut doc, 0.0, 0.0, 10.0, 10.0, ColorRgba8::BLACK);
        add_square(&mut doc, 20.0, 20.0, 10.0, 10.0, ColorRgba8::WHITE);

        let plan = build_cut_plan(
            &doc,
            &[first],
            CutLayout::default(),
            CutterSettings::new(80, 100),
        )
        .expect("plan should build");
        assert_eq!(plan.layer_count, 1);
        assert!((plan.width_mm - 10.0).abs() < 1e-4);
    }

    #[test]
    fn one_colour_plan_repeats_only_its_own_layers() {
        let mut doc = path_doc(100, 100);
        add_square(&mut doc, 0.0, 0.0, 10.0, 10.0, ColorRgba8::BLACK);
        add_square(&mut doc, 40.0, 0.0, 10.0, 10.0, ColorRgba8::WHITE);
        let roles = HashMap::new();
        let layout = CutLayout {
            copies_x: 3,
            ..CutLayout::default()
        };

        let separated = build_color_cut_plan(
            &doc,
            &roles,
            layout,
            CutterSettings::new(80, 100),
            Some((0, 0, 0)),
        )
        .expect("the black plan should build");
        assert_eq!(separated.color, Some(ColorRgba8::BLACK));
        assert_eq!(separated.layer_count, 1);
        assert_eq!(separated.plan.path_count, 3);
    }

    #[test]
    fn through_layers_are_split_into_one_job_per_color() {
        let mut doc = path_doc(100, 100);
        add_square(&mut doc, 0.0, 0.0, 10.0, 10.0, ColorRgba8::BLACK);
        add_square(&mut doc, 20.0, 0.0, 10.0, 10.0, ColorRgba8::BLACK);
        add_square(&mut doc, 40.0, 0.0, 10.0, 10.0, ColorRgba8::WHITE);
        let score = add_square(&mut doc, 60.0, 0.0, 10.0, 10.0, ColorRgba8::BLACK);
        let roles = HashMap::from([(score, LayerRole::Score)]);

        let groups = color_groups(&doc, &roles);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].color, Some(ColorRgba8::BLACK));
        assert_eq!(groups[0].layer_count, 2);
        assert_eq!(groups[1].color, Some(ColorRgba8::WHITE));
        assert_eq!(groups[1].layer_count, 1);

        let plans = build_color_cut_plans(
            &doc,
            &roles,
            CutLayout::default(),
            CutterSettings::new(80, 100),
        )
        .expect("colour plans should build");
        assert_eq!(plans.len(), 2);
        assert_eq!(plans[0].color, Some(ColorRgba8::BLACK));
        assert_eq!(plans[0].layer_count, 2);
        assert_eq!(plans[0].plan.path_count, 2);
        assert!(plans.iter().all(|plan| plan.plan.layer_count > 0));
        assert_eq!(plans[1].color, Some(ColorRgba8::WHITE));
    }

    #[test]
    fn through_and_score_roles_build_two_jobs_in_one_flow() {
        let mut doc = path_doc(100, 100);
        let outline = add_square(&mut doc, 0.0, 0.0, 10.0, 10.0, ColorRgba8::BLACK);
        let fold = add_square(&mut doc, 20.0, 0.0, 20.0, 10.0, ColorRgba8::BLACK);
        let roles = HashMap::from([(outline, LayerRole::Through), (fold, LayerRole::Score)]);

        let flow = build_cut_flow(
            &doc,
            &roles,
            CutLayout::default(),
            CutterSettings::new(80, 100),
            CutterSettings::new(30, 60),
        )
        .expect("flow should build");

        let cut = flow.cut.as_ref().expect("an outline job");
        let score = flow.score.as_ref().expect("a score job");
        assert_eq!(cut.path_count, 1);
        assert_eq!(score.path_count, 1);
        assert_eq!(cut.job.settings.force_gf, 80);
        assert_eq!(score.job.settings.force_gf, 30);
        assert_eq!(score.job.settings.speed_mm_s, 60);
        assert!((cut.width_mm - 10.0).abs() < 1e-4);
        assert!((score.width_mm - 20.0).abs() < 1e-4);

        let jobs = flow.jobs();
        assert_eq!(jobs.len(), 2);
        assert_eq!(jobs[0].settings.force_gf, 30, "the score job runs first");
        assert_eq!(jobs[1].settings.force_gf, 80);
    }

    #[test]
    fn ignored_layers_are_left_out_of_the_flow() {
        let mut doc = path_doc(100, 100);
        let outline = add_square(&mut doc, 0.0, 0.0, 10.0, 10.0, ColorRgba8::BLACK);
        let fold = add_square(&mut doc, 20.0, 0.0, 10.0, 10.0, ColorRgba8::BLACK);
        let roles = HashMap::from([(outline, LayerRole::Through), (fold, LayerRole::Ignore)]);

        let flow = build_cut_flow(
            &doc,
            &roles,
            CutLayout::default(),
            CutterSettings::new(80, 100),
            CutterSettings::new(30, 60),
        )
        .expect("flow should build");

        assert!(flow.score.is_none());
        assert_eq!(flow.cut.expect("an outline job").path_count, 1);
    }

    #[test]
    fn a_flow_with_only_score_layers_has_no_outline_job() {
        let mut doc = path_doc(100, 100);
        let fold = add_square(&mut doc, 20.0, 0.0, 10.0, 10.0, ColorRgba8::BLACK);
        let roles = HashMap::from([(fold, LayerRole::Score)]);

        let flow = build_cut_flow(
            &doc,
            &roles,
            CutLayout::default(),
            CutterSettings::new(80, 100),
            CutterSettings::new(30, 60),
        )
        .expect("a score-only flow should build");

        assert!(flow.cut.is_none());
        assert_eq!(flow.score.as_ref().expect("a score job").path_count, 1);
        assert_eq!(flow.jobs().len(), 1);
    }

    #[test]
    fn a_flow_with_every_layer_ignored_is_refused() {
        let mut doc = path_doc(100, 100);
        let outline = add_square(&mut doc, 0.0, 0.0, 10.0, 10.0, ColorRgba8::BLACK);
        let roles = HashMap::from([(outline, LayerRole::Ignore)]);

        let result = build_cut_flow(
            &doc,
            &roles,
            CutLayout::default(),
            CutterSettings::new(80, 100),
            CutterSettings::new(30, 60),
        );

        assert!(matches!(result, Err(PlotterError::NoCutLayers)));
    }

    #[test]
    fn layer_roles_have_operator_labels() {
        assert_eq!(LayerRole::Through.label(), "Through cut");
        assert_eq!(LayerRole::Score.label(), "Score");
        assert_eq!(LayerRole::Ignore.label(), "Ignore");
        assert!(LayerRole::Through.cuts());
        assert!(LayerRole::Score.cuts());
        assert!(!LayerRole::Ignore.cuts());
    }

    #[test]
    fn hidden_layers_are_not_cut() {
        let mut doc = path_doc(100, 100);
        let id = add_square(&mut doc, 0.0, 0.0, 10.0, 10.0, ColorRgba8::BLACK);
        doc.layer_mut(id).expect("layer").visible = false;

        let error = build_cut_plan(
            &doc,
            &[id],
            CutLayout::default(),
            CutterSettings::new(80, 100),
        )
        .expect_err("hidden layer should not cut");
        assert_eq!(error, PlotterError::NoCutLayers);
    }

    #[test]
    fn a_job_larger_than_the_media_is_rejected() {
        let mut doc = path_doc(100, 100);
        let id = add_square(&mut doc, 0.0, 0.0, 80.0, 10.0, ColorRgba8::BLACK);
        let layout = CutLayout {
            media_width_mm: 20.0,
            ..CutLayout::default()
        };

        let error = build_cut_plan(&doc, &[id], layout, CutterSettings::new(80, 100))
            .expect_err("oversized job should fail");
        assert!(matches!(error, PlotterError::DoesNotFitMedia { .. }));
    }

    #[test]
    fn transform_composition_applies_the_first_transform_first() {
        let transform = then(Affine2D::scale(2.0, 2.0), Affine2D::scale(0.5, 0.5));
        assert_eq!(transform.transform_point([3.0, 4.0]), [3.0, 4.0]);
    }

    #[test]
    fn curve_points_use_the_layer_transform_and_scale() {
        let mut doc = path_doc(100, 100);
        let path = VectorPath {
            subpaths: vec![editor_core::VectorSubpath {
                points: vec![
                    AnchorPoint::smooth([0.0, 0.0], [0.0, 0.0], [0.0, 10.0]),
                    AnchorPoint::smooth([10.0, 0.0], [10.0, 10.0], [10.0, 0.0]),
                ],
                closed: false,
            }],
        };
        let id = doc.add_vector_layer(
            "Curve",
            VectorContent::Path {
                path,
                fill: VectorFill::None,
                stroke: None,
            },
            Affine2D::translate(5.0, 5.0),
        );
        let layout = CutLayout {
            scale_percent: 200.0,
            scale_y_percent: 0.0,
            weeding: WeedingSettings::default(),
            ..CutLayout::default()
        };

        let plan = build_cut_plan(&doc, &[id], layout, CutterSettings::new(80, 100))
            .expect("plan should build");
        assert!((plan.width_mm - 20.0).abs() < 1e-4);
        assert!(plan.job.polylines[0].points.len() > 2);
    }

    #[test]
    fn raster_trace_builds_a_plan_from_the_active_layer() {
        let mut doc = path_doc(40, 40);
        let id = doc.add_raster_layer("Artwork");
        let raster = doc
            .layer_mut(id)
            .and_then(|layer| layer.as_raster_mut())
            .expect("raster layer");
        for y in 2..4 {
            for x in 2..4 {
                raster.tiles.set_pixel(x, y, ColorRgba8::BLACK);
            }
        }

        let plan = build_raster_cut_plan(
            &doc,
            id,
            RasterTraceSettings::default(),
            false,
            CutLayout::default(),
            CutterSettings::new(80, 100),
        )
        .expect("raster trace should build");

        assert_eq!(plan.path_count, 1);
        assert_eq!(plan.layer_count, 1);
        assert!((plan.width_mm - 2.0).abs() < 1e-4);
        assert!((plan.height_mm - 2.0).abs() < 1e-4);
    }

    #[test]
    fn raster_tracing_ignores_display_opacity_and_blend_mode() {
        let mut doc = path_doc(40, 40);
        let id = doc.add_raster_layer("Artwork");
        let raster = doc
            .layer_mut(id)
            .and_then(|layer| layer.as_raster_mut())
            .expect("raster layer");
        for y in 2..4 {
            for x in 2..4 {
                raster.tiles.set_pixel(x, y, ColorRgba8::BLACK);
            }
        }
        let build = |doc: &CanvasDoc| {
            build_raster_cut_plan(
                doc,
                id,
                RasterTraceSettings::default(),
                false,
                CutLayout::default(),
                CutterSettings::new(80, 100),
            )
            .expect("raster trace should build")
        };
        let opaque = build(&doc);
        assert_eq!(opaque.path_count, 1, "the opaque raster must trace a path");
        assert_eq!(opaque.job.polylines.len(), 1);
        assert!(!opaque.preview_polylines.is_empty());

        let layer = doc.layer_mut(id).expect("raster layer");
        layer.opacity = 0.15;
        layer.blend_mode = editor_core::BlendMode::Multiply;
        let display_changed = build(&doc);

        assert_eq!(
            display_changed.job, opaque.job,
            "opacity and blend must not change the cut geometry"
        );
        assert_eq!(
            display_changed.preview_polylines, opaque.preview_polylines,
            "the canvas cut preview must stay on the raw active-layer pixels"
        );
    }

    #[test]
    fn selection_outline_builds_a_plan() {
        let mut doc = path_doc(40, 40);
        doc.apply_marquee(
            MarqueeMode::Rectangular,
            PixelRect::new(5, 6, 10, 8),
            SelectionOp::Replace,
        );

        let plan =
            build_selection_cut_plan(&doc, CutLayout::default(), CutterSettings::new(80, 100))
                .expect("selection should build");

        assert_eq!(plan.path_count, 1);
        assert_eq!(plan.layer_count, 1);
        assert!((plan.width_mm - 10.0).abs() < 1e-4);
        assert!((plan.height_mm - 8.0).abs() < 1e-4);
    }

    #[test]
    fn a_selection_covering_a_whole_layer_cuts_its_true_geometry() {
        let mut doc = path_doc(40, 40);
        add_square(&mut doc, 10.0, 10.0, 10.0, 10.0, ColorRgba8::BLACK);
        doc.selection.select_all(40, 40);

        let plan =
            build_selection_cut_plan(&doc, CutLayout::default(), CutterSettings::new(80, 100))
                .expect("selection should build");

        assert_eq!(plan.layer_count, 1);
        assert_eq!(plan.job.polylines.len(), 1);
        assert_eq!(plan.job.polylines[0].points.len(), 4);
        assert!((plan.width_mm - 10.0).abs() < 1e-4);
    }

    #[test]
    fn imported_svg_layers_are_listed_and_cut_directly() {
        let mut doc = path_doc(100, 100);
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" viewBox="0 0 100 100">
            <g transform="translate(5 5)">
                <path d="M0 0 H20 V20 H0 Z M5 5 H15 V15 H5 Z" fill="#000"/>
            </g>
        </svg>"##;
        let id = doc.add_vector_layer(
            "Logo",
            VectorContent::Svg {
                raw_svg: svg.to_string(),
                intrinsic_size: [100.0, 100.0],
            },
            Affine2D::IDENTITY,
        );

        let layers = cut_layers(&doc);
        assert_eq!(layers.len(), 1);
        assert!(layers[0].cuttable);
        assert!(layers[0].is_svg);

        let plan = build_cut_plan(
            &doc,
            &[id],
            CutLayout::default(),
            CutterSettings::new(80, 100),
        )
        .expect("SVG layer should cut");

        assert_eq!(plan.layer_count, 1);
        assert_eq!(plan.path_count, 2, "outer contour and hole should both cut");
        assert!((plan.width_mm - 20.0).abs() < 1e-4);
        assert!((plan.height_mm - 20.0).abs() < 1e-4);
        assert!(plan.warnings.is_empty());
        let min_x = |polyline: &Polyline| {
            polyline
                .points
                .iter()
                .map(|point| point.x)
                .fold(f32::INFINITY, f32::min)
        };
        assert!((min_x(&plan.job.polylines[0]) - 0.0).abs() < 1e-4);
        assert!(
            (min_x(&plan.job.polylines[1]) - 5.0).abs() < 1e-4,
            "hole offset from the group transform was not preserved"
        );
    }

    #[test]
    fn svg_clip_paths_trim_the_cut_geometry() {
        let mut doc = path_doc(100, 100);
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" viewBox="0 0 100 100">
            <defs><clipPath id="clip"><rect width="5" height="5"/></clipPath></defs>
            <g clip-path="url(#clip)">
                <path d="M0 0 H20 V20 H0 Z" fill="#000"/>
            </g>
        </svg>"##;
        let id = doc.add_vector_layer(
            "Logo",
            VectorContent::Svg {
                raw_svg: svg.to_string(),
                intrinsic_size: [100.0, 100.0],
            },
            Affine2D::IDENTITY,
        );

        let plan = build_cut_plan(
            &doc,
            &[id],
            CutLayout::default(),
            CutterSettings::new(80, 100),
        )
        .expect("SVG layer should cut");

        assert!((plan.width_mm - 5.0).abs() < 1e-4, "{}", plan.width_mm);
        assert!((plan.height_mm - 5.0).abs() < 1e-4, "{}", plan.height_mm);
        assert!(plan.warnings.is_empty(), "{:?}", plan.warnings);
    }

    #[test]
    fn text_only_svg_with_a_missing_font_is_reported() {
        let mut doc = path_doc(100, 100);
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100">
            <text x="10" y="20" font-family="CutBearMissingFont">Outline me</text>
        </svg>"##;
        let id = doc.add_vector_layer(
            "Text logo",
            VectorContent::Svg {
                raw_svg: svg.to_string(),
                intrinsic_size: [100.0, 100.0],
            },
            Affine2D::IDENTITY,
        );

        let result = build_cut_plan(
            &doc,
            &[id],
            CutLayout::default(),
            CutterSettings::new(80, 100),
        );
        match result.expect_err("text without a font should not produce a cut") {
            PlotterError::NoCutGeometry { warnings } => assert!(
                warnings
                    .iter()
                    .any(|warning| warning.contains("font is not available")),
                "missing font warning: {warnings:?}"
            ),
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn copies_repeat_the_job_and_include_the_gap() {
        let mut doc = path_doc(100, 100);
        let id = add_square(&mut doc, 0.0, 0.0, 10.0, 10.0, ColorRgba8::BLACK);
        let layout = CutLayout {
            copies_x: 2,
            copies_y: 2,
            gap_mm: 5.0,
            ..CutLayout::default()
        };

        let plan = build_cut_plan(&doc, &[id], layout, CutterSettings::new(80, 100))
            .expect("copies should build");

        assert_eq!(plan.path_count, 4);
        assert_eq!(plan.job.polylines.len(), 4);
        assert!((plan.width_mm - 25.0).abs() < 1e-4);
        assert!((plan.height_mm - 25.0).abs() < 1e-4);
        assert!((plan.cut_length_mm - 160.0).abs() < 1e-4);
    }

    #[test]
    fn nested_copies_fit_where_the_grid_cannot() {
        let mut doc = path_doc(100, 100);
        let id = add_square(&mut doc, 0.0, 0.0, 4.0, 2.0, ColorRgba8::BLACK);
        let layout = CutLayout {
            copies_x: 2,
            gap_mm: 0.5,
            media_width_mm: 5.0,
            media_height_mm: 5.0,
            nest_copies: true,
            ..CutLayout::default()
        };

        let plan = build_cut_plan(&doc, &[id], layout, CutterSettings::new(80, 100))
            .expect("nested copies should fit");

        assert_eq!(plan.path_count, 2);
        assert_eq!(plan.job.polylines.len(), 2);
        assert!(plan.width_mm <= 5.0 + 1e-4, "{}", plan.width_mm);
        assert!(plan.height_mm <= 5.0 + 1e-4, "{}", plan.height_mm);
    }

    #[test]
    fn copies_that_do_not_fit_are_rejected() {
        let mut doc = path_doc(100, 100);
        let id = add_square(&mut doc, 0.0, 0.0, 10.0, 10.0, ColorRgba8::BLACK);
        let layout = CutLayout {
            copies_x: 2,
            gap_mm: 5.0,
            media_width_mm: 20.0,
            ..CutLayout::default()
        };

        let error = build_cut_plan(&doc, &[id], layout, CutterSettings::new(80, 100))
            .expect_err("copies should not fit");
        assert!(matches!(error, PlotterError::DoesNotFitMedia { .. }));
    }

    #[test]
    fn preview_paths_remain_in_document_coordinates() {
        let mut doc = path_doc(100, 100);
        let id = add_square(&mut doc, 10.0, 10.0, 20.0, 10.0, ColorRgba8::BLACK);
        let layout = CutLayout {
            scale_percent: 200.0,
            scale_y_percent: 0.0,
            weeding: WeedingSettings::default(),
            origin_x_mm: 5.0,
            origin_y_mm: 7.0,
            mirror_horizontal: true,
            ..CutLayout::default()
        };

        let plan = build_cut_plan(&doc, &[id], layout, CutterSettings::new(80, 100))
            .expect("plan should build");
        let points: Vec<Point> = plan
            .preview_polylines
            .iter()
            .flat_map(|polyline| polyline.points.iter().copied())
            .collect();
        let min_x = points.iter().map(|p| p.x).fold(f32::INFINITY, f32::min);
        let max_x = points.iter().map(|p| p.x).fold(f32::NEG_INFINITY, f32::max);
        let min_y = points.iter().map(|p| p.y).fold(f32::INFINITY, f32::min);
        let max_y = points.iter().map(|p| p.y).fold(f32::NEG_INFINITY, f32::max);

        assert!((min_x - 10.0).abs() < 1e-4);
        assert!((max_x - 30.0).abs() < 1e-4);
        assert!((min_y - 10.0).abs() < 1e-4);
        assert!((max_y - 20.0).abs() < 1e-4);
    }

    #[test]
    fn tiling_splits_artwork_into_numbered_overlapping_sheets() {
        let diagonal = Polyline {
            points: vec![
                Point::new(0.0, 0.0),
                Point::new(20.0, 20.0),
                Point::new(0.0, 20.0),
            ],
            closed: false,
        };
        let cross = Polyline {
            points: vec![Point::new(0.0, 20.0), Point::new(20.0, 0.0)],
            closed: false,
        };
        let layout = CutLayout {
            media_width_mm: 10.0,
            media_height_mm: 10.0,
            tile_overlap_mm: 2.0,
            registration_marks: false,
            ..CutLayout::default()
        };

        let tiled = tile_cut_plan(
            &[diagonal, cross],
            20.0,
            20.0,
            Vec::new(),
            1,
            layout,
            CutterSettings::new(80, 100),
        )
        .expect("tiled plan");

        assert_eq!(tiled.columns, 3);
        assert_eq!(tiled.rows, 3);
        assert_eq!(tiled.overlap_mm, 2.0);
        assert_eq!(tiled.sheets.len(), 9);
        assert_eq!(tiled.sheets[0].index, 1);
        assert_eq!(tiled.sheets[8].index, 9);
        assert_eq!(tiled.sheets[1].column, 2);
        assert_eq!(tiled.sheets[3].row, 2);
        let first_max_x = tiled.sheets[0]
            .job
            .polylines
            .iter()
            .flat_map(|path| path.points.iter())
            .map(|point| point.x)
            .fold(f32::NEG_INFINITY, f32::max);
        assert!(first_max_x <= 10.0 + 1e-4);
        let second_min_x = tiled.sheets[1]
            .job
            .polylines
            .iter()
            .flat_map(|path| path.points.iter())
            .map(|point| point.x)
            .fold(f32::INFINITY, f32::min);
        assert!(second_min_x >= -1e-4);
        assert!(second_min_x < 1.0);
    }

    #[test]
    fn tiled_sheets_honor_the_layout_origin() {
        let path = Polyline {
            points: vec![Point::new(0.0, 0.0), Point::new(5.0, 5.0)],
            closed: false,
        };
        let layout = CutLayout {
            media_width_mm: 10.0,
            media_height_mm: 10.0,
            tile_overlap_mm: 0.0,
            registration_marks: false,
            origin_x_mm: 2.0,
            origin_y_mm: 3.0,
            ..CutLayout::default()
        };

        let tiled = tile_cut_plan(
            &[path],
            5.0,
            5.0,
            Vec::new(),
            1,
            layout,
            CutterSettings::new(80, 100),
        )
        .expect("tiled plan");

        assert_eq!(tiled.sheets.len(), 1);
        assert_eq!(
            tiled.sheets[0].job.polylines[0].points[0],
            Point::new(2.0, 3.0)
        );
    }

    #[test]
    fn a_tiled_origin_that_pushes_geometry_off_the_sheet_is_rejected() {
        let path = Polyline {
            points: vec![Point::new(0.0, 0.0), Point::new(10.0, 10.0)],
            closed: false,
        };
        let layout = CutLayout {
            media_width_mm: 10.0,
            media_height_mm: 10.0,
            tile_overlap_mm: 0.0,
            registration_marks: false,
            origin_x_mm: 1.0,
            ..CutLayout::default()
        };

        let error = tile_cut_plan(
            &[path],
            10.0,
            10.0,
            Vec::new(),
            1,
            layout,
            CutterSettings::new(80, 100),
        )
        .expect_err("tile should not fit after the origin shift");

        assert!(matches!(error, PlotterError::DoesNotFitMedia { .. }));
    }

    #[test]
    fn tiled_sheets_get_registration_crosses() {
        let first = Polyline {
            points: vec![Point::new(0.0, 0.0), Point::new(12.0, 12.0)],
            closed: false,
        };
        let second = Polyline {
            points: vec![Point::new(0.0, 12.0), Point::new(12.0, 0.0)],
            closed: false,
        };
        let layout = CutLayout {
            media_width_mm: 10.0,
            media_height_mm: 10.0,
            tile_overlap_mm: 0.0,
            registration_marks: true,
            ..CutLayout::default()
        };

        let tiled = tile_cut_plan(
            &[first, second],
            12.0,
            12.0,
            Vec::new(),
            1,
            layout,
            CutterSettings::new(80, 100),
        )
        .expect("tiled plan");

        assert_eq!(tiled.sheets.len(), 4);
        let counts: Vec<usize> = tiled.sheets.iter().map(|sheet| sheet.path_count).collect();
        for sheet in &tiled.sheets {
            assert!(
                sheet.path_count >= 9,
                "registration marks are missing: {counts:?}"
            );
        }
    }

    #[test]
    fn tiling_skips_grid_cells_without_geometry() {
        let outline = Polyline {
            points: vec![
                Point::new(0.0, 0.0),
                Point::new(20.0, 0.0),
                Point::new(20.0, 20.0),
                Point::new(0.0, 20.0),
            ],
            closed: true,
        };
        let layout = CutLayout {
            media_width_mm: 10.0,
            media_height_mm: 10.0,
            tile_overlap_mm: 2.0,
            registration_marks: true,
            ..CutLayout::default()
        };

        let tiled = tile_cut_plan(
            std::slice::from_ref(&outline),
            20.0,
            20.0,
            Vec::new(),
            1,
            layout,
            CutterSettings::new(80, 100),
        )
        .expect("tiled plan should build");

        assert_eq!(tiled.sheets.len(), 8);
        assert!(
            tiled
                .sheets
                .iter()
                .all(|sheet| sheet.column != 2 || sheet.row != 2)
        );
    }
}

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
    AdjustmentOp, Affine2D, AnchorPoint, BUILTIN_BRUSH_PRESETS, BlendMode, BrushPreset,
    BrushSettings, BrushTipShape, CanvasDoc, ColorRgba8, EyedropperSampleSize, FilterOp,
    FreeTransformQuad, HistoryAction, HistoryEntry, HistoryStack, Layer, LayerId, LayerKind,
    LayerStyles, MarqueeMode, PixelRect, ResampleFilter, SelectionMask, SelectionOp, StrokeCap,
    StrokeJoin, StrokePosition, TextAlign, TextLayer, TextWarp, TileGrid, VectorContent,
    VectorFill, VectorPath, VectorStroke, VectorSubpath, apply_adjustment_commit,
    apply_adjustment_preview, apply_filter_commit, apply_filter_preview, list_system_font_families,
    raster_non_empty_bounds, resize_rgba8,
};
use egui::{Color32, Pos2, RichText, Shape, Stroke, pos2, vec2};

use crate::app::{ERROR, compose_affine, polylines_to_vector_path};
use cutbear_ui::theme as look;

/// Text size of a new type layer, in millimetres on the vinyl.
const DEFAULT_TEXT_MM: f32 = 12.0;
/// Distance from the project edge to a new type layer, in millimetres.
const TEXT_MARGIN_MM: f32 = 20.0;
/// Longest type layer name built from the words themselves.
const MAX_NAME_CHARS: usize = 24;
const LAYER_COMPOSITE_ONLY_DETAIL: &str = "Opacity and blend affect the canvas composite only. Raster tracing uses the active layer's raw pixels, so the cut outline does not change.";
/// Fonts listed by the picker before the font search narrows them.
const MAX_FONT_OPTIONS: usize = 160;
/// Corner limit for offset corners, as a multiple of the distance.
const OFFSET_MITER_LIMIT: f32 = 4.0;
/// Largest difference between the typed mark gap and the printed gap before
/// the two are called inconsistent, in millimetres.
const MAX_MARK_MISMATCH_MM: f32 = 1.0;

/// One page of the object inspector, so a sign maker can work on an object,
/// its layer stack, live type, or its path operations without scrolling a
/// single long form. The tabs follow ImageBear's dock, with the type and cut
/// workflow kept in front.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum InspectorTab {
    /// The layer stack and its visibility, history, and delete controls.
    #[default]
    Layers,
    /// The selected object and its move, scale, and rotate controls.
    Object,
    /// Live type: words, font, size, tracking, and outline conversion.
    Type,
    /// Pixel editing: light, colour, filters, selections, image transforms,
    /// and canvas size.
    Image,
    /// Offset and Boolean operations on the active path object.
    Paths,
    /// Registration marks and the printed-sheet check.
    Print,
}

impl InspectorTab {
    /// Every tab, in display order.
    pub(crate) const ALL: [Self; 6] = [
        Self::Layers,
        Self::Object,
        Self::Type,
        Self::Image,
        Self::Paths,
        Self::Print,
    ];

    /// The short label on the tab.
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Layers => "Layers",
            Self::Object => "Object",
            Self::Type => "Type",
            Self::Image => "Image",
            Self::Paths => "Paths",
            Self::Print => "Print",
        }
    }

    /// The one-line explanation in the options bar.
    pub(crate) const fn hint(self) -> &'static str {
        match self {
            Self::Layers => "The object stack: pick a layer, hide it, reorder it, or delete it.",
            Self::Object => "The selected object: nudge, scale, or rotate it by millimetres.",
            Self::Type => "Live text: set the words and font, then outline it for the cutter.",
            Self::Image => {
                "Image pixels: light, colour, filters, selections, transforms, and the sheet itself."
            }
            Self::Paths => "Path operations: grow or shrink an outline, or combine two objects.",
            Self::Print => "Registration marks and a printed-sheet check before cutting.",
        }
    }
}

/// One raster adjustment in the Image page. The full engine operation is held
/// separately so its own parameters drive the sliders, and the preset only
/// supplies sensible starting values when the operator switches tools.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ImageAdjustment {
    #[default]
    BrightnessContrast,
    Exposure,
    HueSaturation,
    Vibrance,
    BlackAndWhite,
    ShadowsHighlights,
    Threshold,
    Posterize,
    Invert,
    Desaturate,
}

impl ImageAdjustment {
    pub(crate) const ALL: [Self; 10] = [
        Self::BrightnessContrast,
        Self::Exposure,
        Self::HueSaturation,
        Self::Vibrance,
        Self::BlackAndWhite,
        Self::ShadowsHighlights,
        Self::Threshold,
        Self::Posterize,
        Self::Invert,
        Self::Desaturate,
    ];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::BrightnessContrast => "Brightness / Contrast",
            Self::Exposure => "Exposure",
            Self::HueSaturation => "Hue / Saturation",
            Self::Vibrance => "Vibrance",
            Self::BlackAndWhite => "Black & White",
            Self::ShadowsHighlights => "Shadows / Highlights",
            Self::Threshold => "Threshold",
            Self::Posterize => "Posterize",
            Self::Invert => "Invert",
            Self::Desaturate => "Desaturate",
        }
    }

    fn default_op(self) -> AdjustmentOp {
        match self {
            Self::BrightnessContrast => AdjustmentOp::BrightnessContrast {
                brightness: 0.0,
                contrast: 0.0,
            },
            Self::Exposure => AdjustmentOp::Exposure {
                exposure: 0.0,
                offset: 0.0,
                gamma: 1.0,
            },
            Self::HueSaturation => AdjustmentOp::HueSaturation {
                hue_deg: 0.0,
                saturation: 0.0,
                lightness: 0.0,
            },
            Self::Vibrance => AdjustmentOp::Vibrance {
                vibrance: 0.0,
                saturation: 0.0,
            },
            Self::BlackAndWhite => AdjustmentOp::BlackAndWhite {
                r: 0.3,
                g: 0.59,
                b: 0.11,
            },
            Self::ShadowsHighlights => AdjustmentOp::ShadowsHighlights {
                shadows: 0.0,
                highlights: 0.0,
                tonal_width: 0.5,
            },
            Self::Threshold => AdjustmentOp::Threshold { level: 128 },
            Self::Posterize => AdjustmentOp::Posterize { levels: 6 },
            Self::Invert => AdjustmentOp::Invert,
            Self::Desaturate => AdjustmentOp::Desaturate,
        }
    }
}

/// A section of the Image page a menu command can scroll to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ImageSection {
    Adjust,
    Filter,
}

/// The tools on the artwork canvas. ImageBear's toolbar is narrowed to the
/// operations this standalone editor can make undoable against a raster layer:
/// marquee selection, brush, eraser, eyedropper, and paint bucket. The cutter
/// tools stay on the Cut screen, so this column is deliberately about
/// pixels rather than blades.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ImageTool {
    /// Drag a rectangular marquee; Shift adds and Alt subtracts.
    #[default]
    Select,
    Brush,
    Eraser,
    Eyedropper,
    Fill,
    /// Fills the area bounded by the visible artwork, not just the active
    /// layer, so line art on another layer holds the fill in place.
    SmartFill,
}

impl ImageTool {
    pub(crate) const ALL: [Self; 6] = [
        Self::Select,
        Self::Brush,
        Self::Eraser,
        Self::Eyedropper,
        Self::Fill,
        Self::SmartFill,
    ];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Select => "Marquee",
            Self::Brush => "Brush",
            Self::Eraser => "Eraser",
            Self::Eyedropper => "Eyedropper",
            Self::Fill => "Fill",
            Self::SmartFill => "Smart fill",
        }
    }

    pub(crate) const fn shortcut(self) -> &'static str {
        match self {
            Self::Select => "M",
            Self::Brush => "B",
            Self::Eraser => "E",
            Self::Eyedropper => "I",
            Self::Fill => "G",
            Self::SmartFill => "H",
        }
    }

    pub(crate) const fn hint(self) -> &'static str {
        match self {
            Self::Select => "Drag a rectangular selection; Shift adds and Alt subtracts.",
            Self::Brush => "Paint on the active image layer with the chosen brush and colour.",
            Self::Eraser => "Rub pixels out of the active image layer.",
            Self::Eyedropper => "Click the canvas to make the pixel under it the paint colour.",
            Self::Fill => "Click to flood-fill a matching area with the paint colour.",
            Self::SmartFill => {
                "Click inside line art to fill it, using all the visible layers as the boundary."
            }
        }
    }

    pub(crate) const fn paints(self) -> bool {
        matches!(self, Self::Brush | Self::Eraser)
    }
}

/// A vector or object tool in the ImageBear-style tool column. Raster tools
/// keep their own [`ImageTool`] state; this enum is the other half of the rail.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum CanvasTool {
    /// Pick an object and show its transform controls.
    #[default]
    Select,
    /// Click points to build a cut path; double-click finishes it.
    Pen,
    /// Drag a filled rectangle.
    Rectangle,
    /// Drag a filled ellipse.
    Ellipse,
    /// Click to place live type.
    Type,
}

impl CanvasTool {
    pub(crate) const ALL: [Self; 5] = [
        Self::Select,
        Self::Pen,
        Self::Rectangle,
        Self::Ellipse,
        Self::Type,
    ];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Select => "Select",
            Self::Pen => "Pen",
            Self::Rectangle => "Rectangle",
            Self::Ellipse => "Ellipse",
            Self::Type => "Type",
        }
    }

    pub(crate) const fn shortcut(self) -> &'static str {
        match self {
            Self::Select => "V",
            Self::Pen => "P",
            Self::Rectangle => "R",
            Self::Ellipse => "O",
            Self::Type => "T",
        }
    }

    pub(crate) const fn hint(self) -> &'static str {
        match self {
            Self::Select => "Click an object on the sheet to select it.",
            Self::Pen => "Click to add corners; double-click or click the first point to finish.",
            Self::Rectangle => "Drag on the sheet to draw a filled rectangle.",
            Self::Ellipse => "Drag on the sheet to draw a filled ellipse.",
            Self::Type => "Click the sheet to place live type, then edit it in Type.",
        }
    }
}

/// Pending pointer work for the vector tools. Kept outside the document so a
/// half-drawn path is not saved or undone until it becomes a layer.
#[derive(Clone, Debug, Default)]
pub(crate) struct CanvasToolState {
    pub(crate) tool: CanvasTool,
    pub(crate) pen_points: Vec<[f32; 2]>,
    pub(crate) shape_start: Option<[f32; 2]>,
}

impl CanvasToolState {
    pub(crate) fn set_tool(&mut self, tool: CanvasTool) {
        if self.tool != tool {
            self.pen_points.clear();
            self.shape_start = None;
        }
        self.tool = tool;
    }

    pub(crate) fn clear_pending(&mut self) {
        self.pen_points.clear();
        self.shape_start = None;
    }
}

/// Everything the canvas needs to perform one drawing action. Copied out of
/// the inspector before the canvas borrows the document, so the canvas never
/// reaches back into the panel while painting.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ImagePaintContext {
    pub(crate) tool: ImageTool,
    pub(crate) color: ColorRgba8,
    pub(crate) brush: BrushSettings,
    pub(crate) sample_size: EyedropperSampleSize,
    pub(crate) fill_tolerance: u8,
    pub(crate) fill_contiguous: bool,
    pub(crate) fill_opacity: f32,
    /// How many pixels of break in an outline the smart fill closes before it
    /// spreads, so a fill does not leak through a hairline gap.
    pub(crate) smart_gap: u32,
}

impl Default for ImagePaintContext {
    fn default() -> Self {
        Self {
            tool: ImageTool::Select,
            color: ColorRgba8::BLACK,
            brush: BrushSettings::default(),
            sample_size: EyedropperSampleSize::Point1x1,
            fill_tolerance: 32,
            fill_contiguous: true,
            fill_opacity: 1.0,
            smart_gap: 2,
        }
    }
}

/// The small fixed palette under the colour picker. It deliberately starts
/// with black and white, then runs a spectrum, so a marker or vinyl colour is
/// usually one click away.
const PAINT_SWATCHES: [ColorRgba8; 12] = [
    ColorRgba8::from_rgba(0, 0, 0, 255),
    ColorRgba8::from_rgba(255, 255, 255, 255),
    ColorRgba8::from_rgba(127, 127, 127, 255),
    ColorRgba8::from_rgba(220, 38, 38, 255),
    ColorRgba8::from_rgba(249, 115, 22, 255),
    ColorRgba8::from_rgba(250, 204, 21, 255),
    ColorRgba8::from_rgba(34, 197, 94, 255),
    ColorRgba8::from_rgba(6, 182, 212, 255),
    ColorRgba8::from_rgba(37, 99, 235, 255),
    ColorRgba8::from_rgba(124, 58, 237, 255),
    ColorRgba8::from_rgba(219, 39, 119, 255),
    ColorRgba8::from_rgba(120, 53, 15, 255),
];

/// One raster filter in the Image page.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ImageFilter {
    #[default]
    GaussianBlur,
    Sharpen,
    UnsharpMask,
    Vignette,
    Mosaic,
    AddNoise,
    Emboss,
    FindEdges,
}

impl ImageFilter {
    pub(crate) const ALL: [Self; 8] = [
        Self::GaussianBlur,
        Self::Sharpen,
        Self::UnsharpMask,
        Self::Vignette,
        Self::Mosaic,
        Self::AddNoise,
        Self::Emboss,
        Self::FindEdges,
    ];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::GaussianBlur => "Gaussian Blur",
            Self::Sharpen => "Sharpen",
            Self::UnsharpMask => "Unsharp Mask",
            Self::Vignette => "Vignette",
            Self::Mosaic => "Mosaic",
            Self::AddNoise => "Add Noise",
            Self::Emboss => "Emboss",
            Self::FindEdges => "Find Edges",
        }
    }

    fn default_op(self) -> FilterOp {
        match self {
            Self::GaussianBlur => FilterOp::GaussianBlur { radius: 4.0 },
            Self::Sharpen => FilterOp::Sharpen { amount: 1.0 },
            Self::UnsharpMask => FilterOp::UnsharpMask {
                amount: 0.6,
                radius: 2.0,
                threshold: 0,
            },
            Self::Vignette => FilterOp::Vignette {
                amount: -0.5,
                midpoint: 0.5,
            },
            Self::Mosaic => FilterOp::PixelateMosaic { cell_size: 8 },
            Self::AddNoise => FilterOp::AddNoise {
                amount: 0.15,
                monochrome: true,
                seed: 1,
            },
            Self::Emboss => FilterOp::Emboss {
                angle_deg: 135.0,
                height: 1,
                amount: 1.0,
            },
            Self::FindEdges => FilterOp::FindEdges,
        }
    }
}

/// Whether an adjustment would leave every pixel exactly as it was. The engine
/// still records a tile diff for a neutral operation, so the page rejects it
/// before it can mark the document dirty or claim a false success.
fn adjustment_is_identity(op: &AdjustmentOp) -> bool {
    const EPSILON: f32 = 1.0e-4;
    let zero = |value: f32| value.abs() <= EPSILON;
    match op {
        AdjustmentOp::BrightnessContrast {
            brightness,
            contrast,
        } => zero(*brightness) && zero(*contrast),
        AdjustmentOp::Exposure {
            exposure,
            offset,
            gamma,
        } => zero(*exposure) && zero(*offset) && (*gamma - 1.0).abs() <= EPSILON,
        AdjustmentOp::HueSaturation {
            hue_deg,
            saturation,
            lightness,
        } => zero(*hue_deg) && zero(*saturation) && zero(*lightness),
        AdjustmentOp::Vibrance {
            vibrance,
            saturation,
        } => zero(*vibrance) && zero(*saturation),
        AdjustmentOp::ShadowsHighlights {
            shadows,
            highlights,
            ..
        } => zero(*shadows) && zero(*highlights),
        _ => false,
    }
}

/// Whether the selection is a solid rectangle over the whole document, as
/// Select all and a full-sheet marquee produce. Such a selection changes no
/// pixel, so a full-image preview can keep using the reduced proxy.
fn selection_is_whole_image(doc: &CanvasDoc) -> bool {
    let full = PixelRect::new(0, 0, doc.width, doc.height);
    let selection = &doc.selection;
    if selection.is_empty() || selection.bounds() != full {
        return false;
    }
    let runs = selection.contour_runs();
    if runs.len() != 4 {
        return false;
    }
    let right = doc.width as i32;
    let bottom = doc.height as i32;
    let on_border = runs.iter().all(|([x0, y0], [x1, y1])| {
        (*x0 == 0 && *x1 == 0)
            || (*x0 == right && *x1 == right)
            || (*y0 == 0 && *y1 == 0)
            || (*y0 == bottom && *y1 == bottom)
    });
    if !on_border {
        return false;
    }
    let w = right.max(1);
    let h = bottom.max(1);
    [
        (0, 0),
        (w - 1, 0),
        (0, h - 1),
        (w - 1, h - 1),
        (w / 2, h / 2),
    ]
    .iter()
    .all(|&(x, y)| selection.sample(x, y) == 255)
}

/// The axis-aligned rectangle a hard rectangular selection covers, if the
/// mask is a simple four-edge rectangle rather than a lasso or wand shape.
fn selection_rectangle(doc: &CanvasDoc) -> Option<PixelRect> {
    let selection = &doc.selection;
    if selection.is_empty() {
        return None;
    }
    let b = selection.bounds();
    let runs = selection.contour_runs();
    if runs.len() != 4 {
        return None;
    }
    for &([x0, y0], [x1, y1]) in runs {
        let on_horizontal_edge = y0 == y1
            && (y0 == b.y || y0 == b.bottom())
            && (x0 >= b.x && x0 <= b.right() && x1 >= b.x && x1 <= b.right());
        let on_vertical_edge = x0 == x1
            && (x0 == b.x || x0 == b.right())
            && (y0 >= b.y && y0 <= b.bottom() && y1 >= b.y && y1 <= b.bottom());
        if !on_horizontal_edge && !on_vertical_edge {
            return None;
        }
    }
    let xs = [b.x, b.x + b.w as i32 / 2, b.right() - 1];
    let ys = [b.y, b.y + b.h as i32 / 2, b.bottom() - 1];
    for y in ys {
        for x in xs {
            if selection.sample(x, y) != 255 {
                return None;
            }
        }
    }
    Some(b)
}

/// A large rectangular selection whose preview can be scaled with the image.
/// Small selections stay at full resolution, where their edges are exact and
/// the edit is cheap.
fn preview_large_selection_rect(doc: &CanvasDoc, content: PixelRect) -> Option<PixelRect> {
    let rect = selection_rectangle(doc)?;
    let doc_full = PixelRect::new(0, 0, doc.width, doc.height);
    if rect == doc_full {
        // A feathered or partial full-sheet mask needs the exact path.
        return None;
    }
    let rect = rect.intersect(content);
    if rect.is_empty() {
        return None;
    }
    let selected = rect.w as u64 * rect.h as u64;
    let total = content.w.max(1) as u64 * content.h.max(1) as u64;
    (selected * 4 >= total).then_some(rect)
}

/// Scales a document-space selection rectangle onto the reduced preview.
fn preview_selection_rect(
    rect: PixelRect,
    content: PixelRect,
    width: u32,
    height: u32,
) -> PixelRect {
    let map_x =
        |x: i32| (((x - content.x) as f64 / content.w.max(1) as f64) * width as f64).floor() as i32;
    let map_y = |y: i32| {
        (((y - content.y) as f64 / content.h.max(1) as f64) * height as f64).floor() as i32
    };
    let x0 = map_x(rect.x).clamp(0, width.saturating_sub(1) as i32);
    let y0 = map_y(rect.y).clamp(0, height.saturating_sub(1) as i32);
    let x1 = map_x(rect.right()).clamp(0, width as i32);
    let y1 = map_y(rect.bottom()).clamp(0, height as i32);
    PixelRect::new(x0, y0, (x1 - x0).max(1) as u32, (y1 - y0).max(1) as u32)
}

/// Whether everything that happened since `source_index` only changed the
/// selection. The preview's committed pixels are still valid in that case;
/// any real edit, undo, or redo makes them stale.
fn history_change_is_selection_only(doc: &CanvasDoc, source_index: usize) -> bool {
    let current = doc.history.current_index();
    current >= source_index
        && doc
            .history
            .entries()
            .get(source_index..current)
            .is_some_and(|entries| {
                entries
                    .iter()
                    .all(|entry| matches!(entry.action, HistoryAction::SelectionChange { .. }))
            })
}

/// The reduced size for a full-image preview, or `None` when the image is
/// already small enough to preview at native resolution.
fn preview_proxy_dimensions(bounds: PixelRect) -> Option<(u32, u32)> {
    let longest = bounds.w.max(bounds.h);
    if longest <= LIVE_PREVIEW_MAX_DIM {
        return None;
    }
    let scale = LIVE_PREVIEW_MAX_DIM as f32 / longest as f32;
    Some((
        ((bounds.w as f32 * scale).round() as u32).max(1),
        ((bounds.h as f32 * scale).round() as u32).max(1),
    ))
}

/// Builds a one-layer document holding a downsampled copy of the active image.
/// It keeps the edit preview off the full-resolution pixel buffers while a
/// slider moves; Apply always uses the real document.
/// Whether any visible pixels from this layer can reach the composite. A
/// transparent scratch layer should not force a full-resolution adjustment
/// preview; a layer with actual paint, vectors, or effects should.
fn layer_may_affect_composite(layer: &Layer) -> bool {
    if !layer.visible || layer.opacity <= 0.001 || layer.fill_opacity <= 0.001 {
        return false;
    }
    match &layer.kind {
        LayerKind::Raster(raster) => raster_non_empty_bounds(raster).is_some(),
        LayerKind::Group(group) => group.children.iter().any(layer_may_affect_composite),
        _ => true,
    }
}

fn preview_proxy_base(
    doc: &CanvasDoc,
    layer: LayerId,
    content_bounds: PixelRect,
    width: u32,
    height: u32,
) -> Option<CanvasDoc> {
    let raster = doc.layer(layer).and_then(|layer| layer.as_raster())?;
    let source_width = content_bounds.w as usize;
    let source_height = content_bounds.h as usize;
    let mut rgba = Vec::with_capacity(source_width * source_height * 4);
    for y in 0..content_bounds.h {
        for x in 0..content_bounds.w {
            let pixel = raster.tiles.get_pixel(
                content_bounds.x + x as i32 - raster.offset_x,
                content_bounds.y + y as i32 - raster.offset_y,
            );
            rgba.extend_from_slice(&[pixel.r, pixel.g, pixel.b, pixel.a]);
        }
    }
    let resized = resize_rgba8(
        &rgba,
        content_bounds.w,
        content_bounds.h,
        width,
        height,
        ResampleFilter::Bilinear,
    )
    .ok()?;
    let mut tiles = TileGrid::new();
    for y in 0..height {
        for x in 0..width {
            let index = ((y as usize * width as usize) + x as usize) * 4;
            tiles.set_pixel(
                x as i32,
                y as i32,
                ColorRgba8::from_rgba(
                    resized[index],
                    resized[index + 1],
                    resized[index + 2],
                    resized[index + 3],
                ),
            );
        }
    }
    let active = layer;
    let mut layer = doc.layer(active)?.clone();
    let raster = layer.as_raster_mut()?;
    raster.tiles = tiles;
    raster.offset_x = 0;
    raster.offset_y = 0;
    let mut base = doc.clone();
    base.history = HistoryStack::new(1);
    base.width = width;
    base.height = height;
    base.layers = vec![layer];
    base.active_layer_id = active;
    base.selected_layer_ids = vec![active];
    base.selection = SelectionMask::empty();
    base.background_locked = false;
    base.solo_mask_layer = None;
    Some(base)
}

/// Spatial filter settings are in image pixels, so a reduced-size preview has
/// to scale them to show the same effect. Point operations and normalized
/// settings are left alone.
fn scaled_filter_op(op: FilterOp, scale: f32) -> FilterOp {
    if (scale - 1.0).abs() < f32::EPSILON {
        return op;
    }
    match op {
        FilterOp::GaussianBlur { radius } => FilterOp::GaussianBlur {
            radius: (radius * scale).max(0.1),
        },
        FilterOp::UnsharpMask {
            amount,
            radius,
            threshold,
        } => FilterOp::UnsharpMask {
            amount,
            radius: (radius * scale).max(0.1),
            threshold,
        },
        FilterOp::PixelateMosaic { cell_size } => FilterOp::PixelateMosaic {
            cell_size: ((cell_size as f32 * scale).round() as u32).max(2),
        },
        FilterOp::Emboss {
            angle_deg,
            height,
            amount,
        } => FilterOp::Emboss {
            angle_deg,
            height: ((height as f32 * scale).round() as u32).max(1),
            amount,
        },
        other => other,
    }
}

/// Whether a filter is a no-op at its current settings.
fn filter_is_identity(op: &FilterOp) -> bool {
    const EPSILON: f32 = 1.0e-4;
    match op {
        FilterOp::GaussianBlur { radius } => *radius <= EPSILON,
        FilterOp::Sharpen { amount } => amount.abs() <= EPSILON,
        FilterOp::UnsharpMask { amount, .. } => amount.abs() <= EPSILON,
        FilterOp::Vignette { amount, .. } => amount.abs() <= EPSILON,
        FilterOp::PixelateMosaic { cell_size } => *cell_size <= 1,
        FilterOp::AddNoise { amount, .. } => amount.abs() <= EPSILON,
        FilterOp::Emboss { amount, .. } => amount.abs() <= EPSILON,
        _ => false,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ImageBoundsKey {
    document: u64,
    layer: LayerId,
    revision: u64,
}

/// One cached layer thumbnail. History revisions move when pixels do, so the
/// strip is redrawn only after an edit instead of once per frame.
struct LayerThumb {
    document: u64,
    layer: LayerId,
    revision: u64,
    size: egui::Vec2,
    texture: egui::TextureHandle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ImagePreviewKind {
    Adjustment,
    Filter,
}

#[derive(Clone)]
enum ImagePreviewOp {
    Adjustment(AdjustmentOp),
    Filter(FilterOp),
}

impl ImagePreviewOp {
    fn kind(&self) -> ImagePreviewKind {
        match self {
            Self::Adjustment(_) => ImagePreviewKind::Adjustment,
            Self::Filter(_) => ImagePreviewKind::Filter,
        }
    }
}

/// Longest edge of the reduced-resolution preview used for full-image edits.
/// Apply still runs at full resolution; this only keeps the slider responsive.
const LIVE_PREVIEW_MAX_DIM: u32 = 1600;

/// The committed pixels a preview is built from, plus how they are scaled.
#[derive(Clone)]
struct PreviewBase {
    doc: CanvasDoc,
    proxy: bool,
    preview_bounds: PixelRect,
    scale: f32,
}

/// A live image edit rendered into a throwaway document clone. Keeping the
/// open project untouched is what makes Undo, Save, the cut preview, and
/// switching tools safe until Apply commits the edit for real.
struct ImageLivePreview {
    document: u64,
    layer: LayerId,
    op: ImagePreviewOp,
    source_revision: u64,
    /// History cursor the committed base came from. Only selection entries may
    /// be added since then while the base stays reusable.
    source_index: usize,
    label: String,
    /// Whether the preview is a reduced-resolution stand-in. Full-image and
    /// large rectangular-selection edits use it; other selections stay at
    /// full resolution.
    proxy: bool,
    preview_bounds: PixelRect,
    /// Committed pixels and selection the preview is derived from, with the
    /// undo history dropped so slider frames do not clone it.
    base_doc: CanvasDoc,
    /// The last reduced-size base, kept through an exact settle so the next
    /// drag does not pay to build it again.
    proxy_base: Option<PreviewBase>,
    preview_doc: CanvasDoc,
}

/// Inspector state for the Image screen: type, paths, transforms, and the
/// Image page's tool settings.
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
    /// Bold and italic faces of the chosen family.
    bold: bool,
    italic: bool,
    /// Line spacing as a multiple of the font size.
    line_height: f32,
    /// Horizontal alignment inside a text box.
    align: TextAlign,
    /// Parabolic arc warp, `-1.0..=1.0`; zero is straight text.
    warp_bend: f32,
    /// Fill colour for type: the selected layer's colour, and the colour the
    /// next layer gets.
    type_color: ColorRgba8,
    /// Clockwise rotation of the selected type layer, in degrees.
    type_rotation: f32,
    /// Wrap width of the selected type layer in millimetres; `None` is point
    /// text that runs as wide as the line needs.
    type_wrap_mm: Option<f32>,
    /// Height of the selected type layer's text box in millimetres, so copy
    /// past the bottom is clipped; `None` lets the box grow with the copy.
    type_box_mm: Option<f32>,
    /// Layer styles of the selected type layer: stroke, drop shadow, and outer
    /// glow. The engine composites them, so they stay editable.
    fx: LayerStyles,
    /// Styles as they were before a live edit, so a drag is one undo step.
    fx_before: Option<LayerStyles>,
    /// Document millimetres per pixel, so effect sizes are entered in
    /// millimetres on the vinyl like every other measurement in the panel.
    doc_mm: f32,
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
    /// Distance the Move button shifts the active layer, in millimetres.
    move_x_mm: f32,
    move_y_mm: f32,
    /// Scale and rotation the Transform buttons apply, relative values.
    scale_percent: f32,
    rotate_degrees: f32,
    /// Whether the Transform controls act on every visible layer, so a traced
    /// multi-colour logo keeps its colours aligned when it is resized.
    transform_all_layers: bool,
    transform_message: Option<String>,
    transform_error: Option<String>,
    /// The inspector page currently shown.
    tab: InspectorTab,
    /// Set when a menu or toolbar asks for the type field to take focus.
    type_focus: bool,
    /// The active artwork tool and the brush/fill settings it shares with the
    /// canvas. These stay live across inspector pages, so switching to Layers
    /// to choose a target and back does not lose the colour or brush size.
    image_tool: ImageTool,
    brush_preset: usize,
    brush: BrushSettings,
    paint_color: ColorRgba8,
    eyedropper_sample: EyedropperSampleSize,
    fill_tolerance: u8,
    fill_contiguous: bool,
    fill_opacity: f32,
    /// Break in the visible outlines the smart fill closes before it spreads.
    smart_gap: u32,
    /// The adjustment tool chosen in the Image page, and its live parameters.
    image_adjustment: ImageAdjustment,
    image_adjustment_op: AdjustmentOp,
    /// The filter tool chosen in the Image page, and its live parameters.
    image_filter: ImageFilter,
    image_filter_op: FilterOp,
    image_message: Option<String>,
    image_error: Option<String>,
    /// Where a right-click on the image canvas asked for the floating tool
    /// settings, so the brush can be tuned without leaving the canvas.
    tool_settings_at: Option<egui::Pos2>,
    /// Layer the image feedback belongs to, so selecting another image does
    /// not leave a message about the previous one on screen.
    image_feedback_layer: Option<LayerId>,
    /// The loaded document, so the bounds cache cannot collide across files.
    image_document_epoch: u64,
    /// A menu command asked to reveal the adjustment or filter controls, which
    /// can sit below the fold in a short inspector.
    image_scroll_to: Option<ImageSection>,
    /// Tight pixel bounds for the active image. The inspector, canvas, menu,
    /// and status bar all need the same bounds; scanning a 12 MP image once per
    /// widget would stall the frame.
    image_bounds: Option<(ImageBoundsKey, Option<PixelRect>)>,
    /// The pending adjustment or filter, rendered into a clone of the open
    /// document so it can be judged without committing pixels.
    image_live_preview: Option<ImageLivePreview>,
    /// Bumped whenever the preview changes, so the canvas texture refreshes
    /// even though document history has not moved.
    image_preview_revision: u64,
    /// Slider frames are coalesced so a heavy filter repaints at a readable
    /// rate instead of queueing one full-resolution pass per frame.
    image_preview_pending: Option<ImagePreviewKind>,
    image_preview_last_at: f64,
    /// A slider changed since the last pointer release. The next release
    /// settles a reduced-size preview on exact full-resolution pixels.
    image_preview_dragging: bool,
    /// Layer and opacity at the start of a drag, so the whole drag is one
    /// undo step and the canvas can follow every intermediate value.
    layer_opacity_drag: Option<(LayerId, f32)>,
    /// Thumbnails for the layer rows, with the revision they were drawn at.
    layer_thumbs: Vec<LayerThumb>,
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
            bold: false,
            italic: false,
            line_height: 1.25,
            align: TextAlign::Left,
            warp_bend: 0.0,
            type_color: ColorRgba8::BLACK,
            type_rotation: 0.0,
            type_wrap_mm: None,
            type_box_mm: None,
            fx: LayerStyles::default(),
            fx_before: None,
            doc_mm: 25.4 / 96.0,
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
            move_x_mm: 0.0,
            move_y_mm: 10.0,
            scale_percent: 100.0,
            rotate_degrees: 90.0,
            transform_all_layers: false,
            transform_message: None,
            transform_error: None,
            tab: InspectorTab::default(),
            type_focus: false,
            image_tool: ImageTool::default(),
            brush_preset: 0,
            brush: BUILTIN_BRUSH_PRESETS
                .first()
                .map_or_else(BrushSettings::default, |preset| preset.settings),
            paint_color: ColorRgba8::BLACK,
            eyedropper_sample: EyedropperSampleSize::Point1x1,
            fill_tolerance: 32,
            fill_contiguous: true,
            fill_opacity: 1.0,
            smart_gap: 2,
            image_adjustment: ImageAdjustment::default(),
            image_adjustment_op: ImageAdjustment::default().default_op(),
            image_filter: ImageFilter::default(),
            image_filter_op: ImageFilter::default().default_op(),
            image_message: None,
            image_error: None,
            tool_settings_at: None,
            image_feedback_layer: None,
            image_document_epoch: 0,
            image_scroll_to: None,
            image_bounds: None,
            image_live_preview: None,
            image_preview_revision: 0,
            image_preview_pending: None,
            image_preview_last_at: 0.0,
            image_preview_dragging: false,
            layer_opacity_drag: None,
            layer_thumbs: Vec::new(),
        }
    }
}

impl DesignTools {
    /// Opens an inspector page, used by the tool rail and the Layer and Type
    /// menus.
    pub(crate) fn open_tab(&mut self, tab: InspectorTab) {
        if tab != InspectorTab::Image {
            self.clear_image_preview();
        }
        self.tab = tab;
    }

    /// The active artwork tool, so the rail, options bar, and canvas agree.
    pub(crate) fn image_tool(&self) -> ImageTool {
        self.image_tool
    }

    /// Switches artwork tools. A pending adjustment preview belongs to the old
    /// tool, so it is dropped before the canvas starts painting.
    pub(crate) fn set_image_tool(&mut self, tool: ImageTool) {
        if self.image_tool != tool {
            self.clear_image_preview();
            self.image_error = None;
            self.image_message = None;
            self.image_scroll_to = None;
        }
        self.image_tool = tool;
    }

    /// The tool and settings the pixel canvas should use this frame.
    pub(crate) fn paint_context(&self) -> ImagePaintContext {
        ImagePaintContext {
            tool: self.image_tool,
            color: self.paint_color,
            brush: self.brush,
            sample_size: self.eyedropper_sample,
            fill_tolerance: self.fill_tolerance,
            fill_contiguous: self.fill_contiguous,
            fill_opacity: self.fill_opacity,
            smart_gap: self.smart_gap,
        }
    }

    /// Makes a sampled canvas colour the current paint colour.
    pub(crate) fn set_paint_color(&mut self, color: ColorRgba8) {
        self.paint_color = color;
    }

    fn text_spec(&self, words: &str) -> TextSpec {
        TextSpec {
            words: words.to_string(),
            font_family: self.font_family.clone(),
            size_mm: self.size_mm,
            tracking_mm: self.tracking_mm,
            bold: self.bold,
            italic: self.italic,
            line_height: self.line_height,
            align: self.align,
            warp_bend: self.warp_bend,
            color: self.type_color,
            rotation_deg: self.type_rotation,
            wrap_mm: self.type_wrap_mm,
            box_h_mm: self.type_box_mm,
        }
    }

    /// Drags out a text box on the canvas: the drag's rectangle becomes the
    /// box's width and height, so long copy wraps and clips inside it.
    pub(crate) fn place_text_box(
        &mut self,
        doc: &mut CanvasDoc,
        origin: [f32; 2],
        size: [f32; 2],
    ) -> Result<LayerId, String> {
        let mm = mm_per_px(doc).max(f32::MIN_POSITIVE);
        let font_px = mm_to_px(self.size_mm, mm).max(1.0);
        let line_px = font_px * self.line_height.max(0.5);
        // A box shorter than one line, or narrower than a couple of glyphs,
        // clips the text into unreadable fragments. Treat that small drag as a
        // point-text placement instead, the way a click already does.
        if size[0] < font_px * 1.5 || size[1] < line_px * 1.05 {
            self.type_wrap_mm = None;
            self.type_box_mm = None;
            return self.place_text_at(doc, origin);
        }
        self.type_wrap_mm = Some(px_to_mm(size[0].max(8.0), mm).max(5.0));
        self.type_box_mm = Some(px_to_mm(size[1].max(8.0), mm).max(5.0));
        self.place_text_at(doc, origin)
    }

    /// Places a new live type layer at a point on the sheet. The Type tool
    /// calls this from the canvas; the fields then edit the layer it created.
    pub(crate) fn place_text_at(
        &mut self,
        doc: &mut CanvasDoc,
        pos: [f32; 2],
    ) -> Result<LayerId, String> {
        let words = if self.text.trim().is_empty() {
            "Text".to_string()
        } else {
            self.text.trim().to_string()
        };
        self.text = words.clone();
        let spec = self.text_spec(&words);
        let id = add_text_layer(doc, &spec, Some(pos))?;
        self.bound = Some(id);
        self.before = None;
        self.type_focus = true;
        self.open_tab(InspectorTab::Type);
        Ok(id)
    }

    /// The tool rail's colour well. It is the same picker as the options bar,
    /// so the square in the rail is a live control rather than a decoration.
    pub(crate) fn show_paint_color_button(&mut self, ui: &mut egui::Ui) -> egui::Response {
        let mut color = self.paint_color;
        let response = paint_color_button(ui, &mut color);
        if response.changed() {
            self.set_paint_color(color);
        }
        response
    }

    /// The `[` and `]` shortcuts move through brush sizes proportionally, so a
    /// 2 px detail brush and a 200 px fill brush both change usefully.
    pub(crate) fn nudge_brush_size(&mut self, larger: bool) {
        let factor = if larger { 1.1 } else { 1.0 / 1.1 };
        self.brush.diameter = (self.brush.diameter * factor).clamp(1.0, 5000.0);
    }

    /// Asks for the floating tool settings at a screen position. The Image
    /// canvas calls this on a right-click, the way ImageBear's brush popup works.
    pub(crate) fn open_tool_settings(&mut self, at: egui::Pos2) {
        self.tool_settings_at = Some(at);
    }

    /// The floating tool settings a right-click opens over the canvas: size,
    /// hardness, opacity, flow, spacing, and colour for the brush and eraser,
    /// or tolerance, contiguity, opacity, and colour for the fill. Escape or
    /// the window's close button puts it away.
    fn show_tool_settings(&mut self, ctx: &egui::Context) {
        let brush_before = self.brush;
        let preset_before = self.brush_preset;
        let Some(at) = self.tool_settings_at else {
            return;
        };
        let mut open = true;
        egui::Window::new(format!("{} settings", self.image_tool.label()))
            .default_pos(at)
            .current_pos(at)
            .collapsible(false)
            .resizable(false)
            .open(&mut open)
            .show(ctx, |ui| {
                ui.set_min_width(240.0);
                match self.image_tool {
                    ImageTool::Brush | ImageTool::Eraser => {
                        ui.add(
                            egui::Slider::new(&mut self.brush.diameter, 1.0..=5000.0)
                                .logarithmic(true)
                                .suffix(" px")
                                .text("Size"),
                        );
                        percent_slider(ui, "Hardness", &mut self.brush.hardness, 0.0, 100.0);
                        percent_slider(ui, "Opacity", &mut self.brush.opacity, 0.0, 100.0);
                        percent_slider(ui, "Flow", &mut self.brush.flow, 0.0, 100.0);
                        percent_slider(ui, "Spacing", &mut self.brush.spacing, 1.0, 400.0);
                        blend_mode_combo(
                            ui,
                            &mut self.brush.blend_mode,
                            "cutbear_tool_settings_blend",
                        );
                        if self.image_tool == ImageTool::Brush {
                            ui.horizontal(|ui| {
                                ui.label("Colour");
                                paint_color_button(ui, &mut self.paint_color)
                                    .on_hover_text("The brush colour");
                            });
                        }
                    }
                    ImageTool::Fill => {
                        ui.add(
                            egui::Slider::new(&mut self.fill_tolerance, 0..=255)
                                .text("Tolerance")
                                .max_decimals(0),
                        );
                        ui.checkbox(&mut self.fill_contiguous, "Contiguous")
                            .on_hover_text("Fill only the connected area under the click");
                        percent_slider(ui, "Opacity", &mut self.fill_opacity, 0.0, 100.0);
                        ui.horizontal(|ui| {
                            ui.label("Colour");
                            paint_color_button(ui, &mut self.paint_color)
                                .on_hover_text("The fill colour");
                        });
                    }
                    ImageTool::SmartFill => {
                        ui.add(
                            egui::Slider::new(&mut self.fill_tolerance, 0..=255)
                                .text("Tolerance")
                                .max_decimals(0),
                        )
                        .on_hover_text("How far a colour may differ from the click and still fill");
                        ui.add(
                            egui::DragValue::new(&mut self.smart_gap)
                                .range(0..=40)
                                .speed(1)
                                .suffix(" px gap"),
                        )
                        .on_hover_text("Close breaks up to this wide in the outlines before filling");
                        percent_slider(ui, "Opacity", &mut self.fill_opacity, 0.0, 100.0);
                        ui.horizontal(|ui| {
                            ui.label("Colour");
                            paint_color_button(ui, &mut self.paint_color)
                                .on_hover_text("The fill colour");
                        });
                    }
                    _ => {
                        ui.label(
                            RichText::new(
                                "Pick the brush, eraser, or fill to tune it here. The popup follows the active tool.",
                            )
                            .small()
                            .color(look::muted(ui)),
                        );
                    }
                }
            });
        if !open || ctx.input(|input| input.key_pressed(egui::Key::Escape)) {
            self.tool_settings_at = None;
        }
        self.mark_custom_brush_if_changed(brush_before, preset_before);
    }

    /// Editing any brush value by hand means the selected preset no longer
    /// describes the brush. ImageBear labels that state Custom instead of
    /// leaving a preset name over different settings.
    fn mark_custom_brush_if_changed(&mut self, before: BrushSettings, preset_before: usize) {
        if self.brush != before && self.brush_preset == preset_before {
            self.brush_preset = BUILTIN_BRUSH_PRESETS.len();
        }
    }

    /// The compact tool controls that sit in the options bar while the Image
    /// page is open. It mirrors ImageBear's preset / size / hardness / opacity /
    /// flow / spacing strip without taking space from the canvas.
    pub(crate) fn show_paint_options(&mut self, ui: &mut egui::Ui) {
        let brush_before = self.brush;
        let preset_before = self.brush_preset;
        ui.label(
            RichText::new(self.image_tool.label())
                .size(15.0)
                .strong()
                .color(look::text(ui)),
        );
        match self.image_tool {
            ImageTool::Select => {
                ui.label(
                    RichText::new("Drag to select · Shift adds · Alt subtracts")
                        .small()
                        .color(look::muted(ui)),
                );
            }
            ImageTool::Brush | ImageTool::Eraser => {
                brush_preset_combo(ui, &mut self.brush_preset, &mut self.brush);
                if self.image_tool == ImageTool::Brush {
                    ui.label("Mode");
                    blend_mode_combo(ui, &mut self.brush.blend_mode, "cutbear_top_brush_mode");
                }
                ui.label("Size");
                ui.add(
                    egui::DragValue::new(&mut self.brush.diameter)
                        .range(1.0..=5000.0)
                        .speed(1.0)
                        .max_decimals(1)
                        .suffix(" px"),
                )
                .on_hover_text("Brush diameter in image pixels; [ and ] also resize it");
                percent_drag(ui, "Hardness", &mut self.brush.hardness, 0.0, 100.0);
                percent_drag(ui, "Opacity", &mut self.brush.opacity, 0.0, 100.0);
                percent_drag(ui, "Flow", &mut self.brush.flow, 0.0, 100.0);
                percent_drag(ui, "Spacing", &mut self.brush.spacing, 1.0, 400.0);
                paint_color_button(ui, &mut self.paint_color)
                    .on_hover_text("Paint colour; click to open the colour picker");
            }
            ImageTool::Eyedropper => {
                ui.label(
                    RichText::new("Click the canvas to sample its colour")
                        .small()
                        .color(look::muted(ui)),
                );
                sample_size_combo(ui, &mut self.eyedropper_sample, "cutbear_top_sample");
            }
            ImageTool::Fill => {
                ui.label("Tolerance");
                ui.add(
                    egui::DragValue::new(&mut self.fill_tolerance)
                        .range(0..=255)
                        .speed(1),
                )
                .on_hover_text("How far a colour may differ and still be filled");
                ui.checkbox(&mut self.fill_contiguous, "Contiguous")
                    .on_hover_text("Fill only the connected area under the click");
                percent_drag(ui, "Opacity", &mut self.fill_opacity, 0.0, 100.0);
                paint_color_button(ui, &mut self.paint_color)
                    .on_hover_text("Fill colour; click to open the colour picker");
            }
            ImageTool::SmartFill => {
                ui.label("Tolerance");
                ui.add(
                    egui::DragValue::new(&mut self.fill_tolerance)
                        .range(0..=255)
                        .speed(1),
                )
                .on_hover_text("How far a colour may differ from the click and still fill");
                ui.label("Gap");
                ui.add(
                    egui::DragValue::new(&mut self.smart_gap)
                        .range(0..=40)
                        .speed(1)
                        .suffix(" px"),
                )
                .on_hover_text("Close breaks in the outlines up to this wide");
                percent_drag(ui, "Opacity", &mut self.fill_opacity, 0.0, 100.0);
                paint_color_button(ui, &mut self.paint_color)
                    .on_hover_text("Fill colour; click to open the colour picker");
            }
        }
        self.mark_custom_brush_if_changed(brush_before, preset_before);
    }

    /// The full Draw section on the Image page: the same tools as the rail,
    /// the colour picker and swatches, and every brush parameter the engine
    /// exposes for the selected tool.
    fn show_draw_controls(&mut self, ui: &mut egui::Ui) {
        let brush_before = self.brush;
        let preset_before = self.brush_preset;
        section(ui, "Draw");
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            for tool in ImageTool::ALL {
                if ui
                    .selectable_label(
                        self.image_tool == tool,
                        RichText::new(tool.label()).size(13.0),
                    )
                    .on_hover_text(format!("{} ({})", tool.hint(), tool.shortcut()))
                    .clicked()
                {
                    self.set_image_tool(tool);
                }
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.label("Colour");
            paint_color_button(ui, &mut self.paint_color)
                .on_hover_text("Open the colour picker for the brush or fill");
            ui.label(
                RichText::new(format!(
                    "#{:02X}{:02X}{:02X}  ·  {}% alpha",
                    self.paint_color.r,
                    self.paint_color.g,
                    self.paint_color.b,
                    (self.paint_color.a as f32 / 2.55).round()
                ))
                .small()
                .color(look::muted(ui)),
            );
        });
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 3.0;
            for swatch in PAINT_SWATCHES {
                let response = ui
                    .add_sized(
                        [17.0, 17.0],
                        egui::Button::new("").fill(Color32::from_rgba_unmultiplied(
                            swatch.r, swatch.g, swatch.b, swatch.a,
                        )),
                    )
                    .on_hover_text(format!("#{:02X}{:02X}{:02X}", swatch.r, swatch.g, swatch.b));
                if response.clicked() {
                    self.paint_color = swatch;
                }
            }
        });
        if self.image_tool.paints() {
            if self.image_tool == ImageTool::Brush {
                ui.horizontal_wrapped(|ui| {
                    ui.label("Mode");
                    blend_mode_combo(ui, &mut self.brush.blend_mode, "cutbear_brush_mode");
                    ui.label("Tip");
                    tip_shape_combo(ui, &mut self.brush.tip_shape);
                });
            } else {
                ui.label(
                    RichText::new("The eraser lifts pixels; hardness and opacity soften its edge.")
                        .small()
                        .color(look::muted(ui)),
                );
            }
            ui.add(
                egui::Slider::new(&mut self.brush.diameter, 1.0..=5000.0)
                    .logarithmic(true)
                    .suffix(" px")
                    .text("Size"),
            )
            .on_hover_text("Diameter in image pixels; [ and ] also resize it");
            percent_slider(ui, "Hardness", &mut self.brush.hardness, 0.0, 100.0);
            percent_slider(ui, "Opacity", &mut self.brush.opacity, 0.0, 100.0);
            percent_slider(ui, "Flow", &mut self.brush.flow, 0.0, 100.0);
            percent_slider(ui, "Spacing", &mut self.brush.spacing, 1.0, 400.0);
            ui.add(
                egui::Slider::new(&mut self.brush.smoothing, 0.0..=0.92)
                    .text("Smoothing")
                    .max_decimals(2),
            )
            .on_hover_text("Steadies the stroke; higher values trail the pointer more");
            ui.add(
                egui::Slider::new(&mut self.brush.scatter, 0.0..=1.0)
                    .text("Scatter")
                    .max_decimals(2),
            )
            .on_hover_text("Spreads dabs around the stroke, like a textured brush");
        } else if self.image_tool == ImageTool::Eyedropper {
            ui.horizontal_wrapped(|ui| {
                ui.label("Sample");
                sample_size_combo(ui, &mut self.eyedropper_sample, "cutbear_sample_size");
            });
            ui.label(
                RichText::new("Click the canvas to make that colour the brush and fill colour.")
                    .small()
                    .color(look::muted(ui)),
            );
        } else if self.image_tool == ImageTool::Fill {
            ui.add(
                egui::Slider::new(&mut self.fill_tolerance, 0..=255)
                    .text("Tolerance")
                    .max_decimals(0),
            )
            .on_hover_text("How far a colour may differ and still be filled");
            ui.checkbox(&mut self.fill_contiguous, "Contiguous")
                .on_hover_text(
                    "Fill only the connected area under the click; off fills every match",
                );
            percent_slider(ui, "Fill opacity", &mut self.fill_opacity, 0.0, 100.0);
        } else if self.image_tool == ImageTool::SmartFill {
            ui.add(
                egui::Slider::new(&mut self.fill_tolerance, 0..=255)
                    .text("Tolerance")
                    .max_decimals(0),
            )
            .on_hover_text("How far a colour may differ from the click and still fill");
            ui.add(
                egui::DragValue::new(&mut self.smart_gap)
                    .range(0..=40)
                    .speed(1)
                    .suffix(" px gap"),
            )
            .on_hover_text(
                "Close breaks up to this wide in the visible outlines before the fill spreads",
            );
            percent_slider(ui, "Fill opacity", &mut self.fill_opacity, 0.0, 100.0);
        }
        if self.image_live_preview.is_some() {
            ui.label(
                RichText::new(
                    "Apply or cancel the live adjustment preview before painting; the canvas is showing throwaway pixels until then.",
                )
                .small()
                .color(look::accent(ui)),
            );
        }
        self.mark_custom_brush_if_changed(brush_before, preset_before);
    }

    /// Opens the type page and puts the caret in the words field, so the Type
    /// tool or Type > New Text can be used without another click.
    pub(crate) fn focus_type(&mut self) {
        self.open_tab(InspectorTab::Type);
        self.type_focus = true;
    }

    /// Opens the Image page on a particular adjustment, used by the Image
    /// menu so its submenu items do more than duplicate a page link.
    pub(crate) fn open_image_adjustment(&mut self, adjustment: ImageAdjustment) {
        self.clear_image_preview();
        self.tab = InspectorTab::Image;
        self.image_adjustment = adjustment;
        self.image_adjustment_op = adjustment.default_op();
        if !adjustment_is_identity(&self.image_adjustment_op) {
            self.image_preview_pending = Some(ImagePreviewKind::Adjustment);
        }
        self.image_scroll_to = Some(ImageSection::Adjust);
        self.clear_image_feedback();
    }

    /// Opens the Image page on a particular filter.
    pub(crate) fn open_image_filter(&mut self, filter: ImageFilter) {
        self.clear_image_preview();
        self.tab = InspectorTab::Image;
        self.image_filter = filter;
        self.image_filter_op = filter.default_op();
        if !filter_is_identity(&self.image_filter_op) {
            self.image_preview_pending = Some(ImagePreviewKind::Filter);
        }
        self.image_scroll_to = Some(ImageSection::Filter);
        self.clear_image_feedback();
    }

    /// Drops the pending preview without touching the open document.
    pub(crate) fn clear_image_preview(&mut self) {
        self.image_preview_pending = None;
        self.image_preview_last_at = 0.0;
        self.image_preview_dragging = false;
        if self.image_live_preview.take().is_some() {
            self.image_preview_revision = self.image_preview_revision.wrapping_add(1);
        }
    }

    /// Runs the newest pending slider value once the preview interval has
    /// passed, or immediately when the pointer is released. Repainting is
    /// requested while a value waits, so a keyboard change cannot be stranded.
    fn flush_image_preview(&mut self, ui: &egui::Ui, doc: &CanvasDoc) {
        let now = ui.input(|input| input.time);
        let released = ui.input(|input| input.pointer.any_released());
        let Some(kind) = self.image_preview_pending else {
            // The final slider frame was already shown as a proxy before the
            // pointer came up. Reach for exact pixels now rather than leaving
            // the user judged on the reduced stand-in.
            if released && self.image_preview_dragging {
                self.image_preview_dragging = false;
                let settle_op = self
                    .image_live_preview
                    .as_ref()
                    .filter(|preview| preview.proxy)
                    .map(|preview| preview.op.clone());
                if let Some(op) = settle_op {
                    self.image_preview_last_at = now;
                    match op {
                        ImagePreviewOp::Adjustment(op) => {
                            self.preview_image_adjustment_exact(doc, &op, true);
                        }
                        ImagePreviewOp::Filter(op) => {
                            self.preview_image_filter_exact(doc, op, true);
                        }
                    }
                }
            }
            return;
        };
        if !released && now - self.image_preview_last_at < 0.075 {
            ui.ctx().request_repaint();
            return;
        }
        self.image_preview_pending = None;
        self.image_preview_last_at = now;
        if released {
            self.image_preview_dragging = false;
        }
        match kind {
            ImagePreviewKind::Adjustment => {
                let op = self.image_adjustment_op.clone();
                self.preview_image_adjustment_exact(doc, &op, released);
            }
            ImagePreviewKind::Filter => {
                let op = self.image_filter_op;
                self.preview_image_filter_exact(doc, op, released);
            }
        }
    }

    /// The pending preview shown by the canvas, if any.
    pub(crate) fn image_preview_document(&self) -> Option<&CanvasDoc> {
        self.image_live_preview
            .as_ref()
            .map(|preview| &preview.preview_doc)
    }

    pub(crate) fn image_preview_revision(&self) -> u64 {
        self.image_preview_revision
    }

    pub(crate) fn image_preview_bounds(&self) -> Option<PixelRect> {
        self.image_live_preview
            .as_ref()
            .map(|preview| preview.preview_bounds)
    }

    pub(crate) fn image_preview_active(&self) -> bool {
        self.image_live_preview.is_some() || self.image_preview_pending.is_some()
    }

    /// Whether the preview belongs to the other tool, so its Apply button can
    /// wait for the preview to be canceled instead of committing pixels the
    /// canvas is not showing. A queued value counts too, so a click cannot
    /// slip in before the throttled preview catches up.
    fn image_preview_blocks(&self, kind: ImagePreviewKind) -> bool {
        let visible_other = self
            .image_live_preview
            .as_ref()
            .map(|preview| preview.op.kind())
            .is_some_and(|visible| visible != kind);
        // Even a queued value of the same tool must reach the canvas before
        // Apply can commit it; otherwise Apply could outrun the preview.
        visible_other || self.image_preview_pending.is_some()
    }

    /// Clears or refreshes a preview when the page, layer, selection, or
    /// committed pixels change. A selection change rebuilds from the same
    /// committed pixels; any real edit cancels the preview outright.
    pub(crate) fn maintain_image_preview(&mut self, doc: &CanvasDoc, image_page: bool) {
        if !image_page {
            self.clear_image_preview();
            return;
        }
        let Some(preview) = self.image_live_preview.as_ref() else {
            return;
        };
        let valid = image_page
            && preview.document == self.image_document_epoch
            && preview.layer == doc.active_layer_id
            && doc
                .layer(preview.layer)
                .is_some_and(|layer| matches!(layer.kind, LayerKind::Raster(_)));
        if !valid {
            self.clear_image_preview();
            return;
        }
        if preview.source_revision == doc.history.revision() {
            return;
        }
        let op = preview.op.clone();
        let source_index = preview.source_index;
        let exact = !preview.proxy;
        if !history_change_is_selection_only(doc, source_index) {
            self.clear_image_preview();
            return;
        }
        match op {
            ImagePreviewOp::Adjustment(op) => self.preview_image_adjustment_exact(doc, &op, exact),
            ImagePreviewOp::Filter(op) => self.preview_image_filter_exact(doc, op, exact),
        }
    }

    #[cfg(test)]
    fn preview_image_adjustment(&mut self, doc: &CanvasDoc, op: &AdjustmentOp) {
        self.preview_image_adjustment_exact(doc, op, false);
    }

    fn preview_image_adjustment_exact(&mut self, doc: &CanvasDoc, op: &AdjustmentOp, exact: bool) {
        if adjustment_is_identity(op) {
            self.clear_image_preview();
            return;
        }
        let id = doc.active_layer_id;
        let Some(base) = self.preview_base(doc, id, exact) else {
            self.clear_image_preview();
            return;
        };
        let Some(base_tiles) = base
            .doc
            .layer(id)
            .and_then(|layer| layer.as_raster())
            .map(|raster| raster.tiles.clone())
        else {
            self.clear_image_preview();
            return;
        };
        let mut preview_doc = base.doc.clone();
        apply_adjustment_preview(&mut preview_doc, id, &base_tiles, op);
        self.install_image_preview(
            doc,
            id,
            ImagePreviewOp::Adjustment(op.clone()),
            self.image_adjustment.label().to_string(),
            base,
            preview_doc,
        );
    }

    #[cfg(test)]
    fn preview_image_filter(&mut self, doc: &CanvasDoc, op: FilterOp) {
        self.preview_image_filter_exact(doc, op, false);
    }

    fn preview_image_filter_exact(&mut self, doc: &CanvasDoc, op: FilterOp, exact: bool) {
        if filter_is_identity(&op) {
            self.clear_image_preview();
            return;
        }
        let id = doc.active_layer_id;
        let Some(base) = self.preview_base(doc, id, exact) else {
            self.clear_image_preview();
            return;
        };
        let Some(base_tiles) = base
            .doc
            .layer(id)
            .and_then(|layer| layer.as_raster())
            .map(|raster| raster.tiles.clone())
        else {
            self.clear_image_preview();
            return;
        };
        let mut preview_doc = base.doc.clone();
        apply_filter_preview(
            &mut preview_doc,
            id,
            &base_tiles,
            scaled_filter_op(op, base.scale),
        );
        self.install_image_preview(
            doc,
            id,
            ImagePreviewOp::Filter(op),
            self.image_filter.label().to_string(),
            base,
            preview_doc,
        );
    }

    /// Reuses the committed base while a slider moves, and rebuilds it when the
    /// preview changes tool or the document has moved on. A full-image edit on
    /// a large picture is previewed at a reduced size so a slider stays
    /// responsive; releasing the slider settles on exact full-resolution
    /// pixels. Large rectangular selections are scaled with it; small or
    /// free-form selections stay at full resolution so their edges are exact.
    fn preview_base(&self, doc: &CanvasDoc, layer: LayerId, exact: bool) -> Option<PreviewBase> {
        let raster = doc.layer(layer).and_then(|layer| layer.as_raster())?;
        let content_bounds = raster_non_empty_bounds(raster)?;
        let proxy_dims = preview_proxy_dimensions(content_bounds);
        let whole_selection = selection_is_whole_image(doc);
        // None means this selection is not a scalable rectangle, so it must
        // use the exact full-resolution mask.
        let proxy_selection = if doc.selection.is_empty() || whole_selection {
            Some(None)
        } else {
            preview_large_selection_rect(doc, content_bounds).map(Some)
        };
        // The reduced preview scales the active raster alone. That is faithful
        // only when no other layer contributes visible pixels; otherwise use
        // the exact document and keep the whole composite on screen during the
        // drag instead of making every other layer disappear.
        let proxy_is_faithful = !doc
            .layers
            .iter()
            .any(|other| other.id != layer && layer_may_affect_composite(other));
        let use_proxy =
            !exact && proxy_is_faithful && proxy_selection.is_some() && proxy_dims.is_some();
        let source_valid = self.image_live_preview.as_ref().is_some_and(|preview| {
            preview.document == self.image_document_epoch
                && preview.layer == layer
                && (preview.source_revision == doc.history.revision()
                    || (preview.source_index <= doc.history.current_index()
                        && history_change_is_selection_only(doc, preview.source_index)))
        });
        if use_proxy && let Some((width, height)) = proxy_dims {
            let cached = if source_valid {
                self.image_live_preview.as_ref().and_then(|preview| {
                    if preview.proxy {
                        Some(preview.base_doc.clone())
                    } else {
                        preview.proxy_base.as_ref().map(|cached| cached.doc.clone())
                    }
                })
            } else {
                None
            };
            let mut base = match cached {
                Some(base) => base,
                None => preview_proxy_base(doc, layer, content_bounds, width, height)?,
            };
            base.selection = SelectionMask::empty();
            if let Some(rect) = proxy_selection.flatten() {
                let scaled = preview_selection_rect(rect, content_bounds, width, height);
                base.selection.apply_marquee(
                    MarqueeMode::Rectangular,
                    scaled,
                    SelectionOp::Replace,
                    width,
                    height,
                );
            }
            return Some(PreviewBase {
                doc: base,
                proxy: true,
                preview_bounds: PixelRect::new(0, 0, width, height),
                scale: (width as f32 / content_bounds.w.max(1) as f32)
                    .min(height as f32 / content_bounds.h.max(1) as f32),
            });
        }
        let reusable_full = source_valid
            && self
                .image_live_preview
                .as_ref()
                .is_some_and(|preview| !preview.proxy);
        let mut base = if reusable_full {
            self.image_live_preview
                .as_ref()
                .map(|preview| preview.base_doc.clone())?
        } else {
            let mut base = doc.clone();
            base.history = HistoryStack::new(1);
            base
        };
        base.selection = doc.selection.clone();
        base.active_layer_id = layer;
        Some(PreviewBase {
            doc: base,
            proxy: false,
            preview_bounds: content_bounds,
            scale: 1.0,
        })
    }

    fn install_image_preview(
        &mut self,
        doc: &CanvasDoc,
        layer: LayerId,
        op: ImagePreviewOp,
        label: String,
        base: PreviewBase,
        preview_doc: CanvasDoc,
    ) {
        let proxy_base = if base.proxy {
            Some(base.clone())
        } else {
            self.image_live_preview
                .as_ref()
                .and_then(|preview| preview.proxy_base.clone())
        };
        self.image_live_preview = Some(ImageLivePreview {
            document: self.image_document_epoch,
            layer,
            op,
            source_revision: doc.history.revision(),
            source_index: doc.history.current_index(),
            label,
            proxy: base.proxy,
            preview_bounds: base.preview_bounds,
            base_doc: base.doc,
            proxy_base,
            preview_doc,
        });
        self.image_preview_revision = self.image_preview_revision.wrapping_add(1);
    }

    /// Forgets success and failure text that no longer describes the pixels on
    /// screen, after an undo, a reload, or a new document.
    pub(crate) fn clear_image_feedback(&mut self) {
        self.image_message = None;
        self.image_error = None;
        self.image_feedback_layer = None;
        // Bounds are keyed by document, layer, and revision, so they expire on
        // their own. Dropping them here made opening a menu rescan a large
        // image even though no pixel changed.
    }

    /// Tells the bounds cache which document is open. A reload can reuse the
    /// same layer id, revision, and dimensions, so the document itself is part
    /// of the key.
    pub(crate) fn set_document_epoch(&mut self, epoch: u64) {
        if self.image_document_epoch != epoch {
            self.image_document_epoch = epoch;
            self.image_bounds = None;
            self.clear_image_preview();
        }
    }

    /// Tight non-transparent bounds of the active image, computed once per
    /// document revision and shared by every widget that needs its size.
    pub(crate) fn active_image_bounds(&mut self, doc: &CanvasDoc) -> Option<PixelRect> {
        let key = ImageBoundsKey {
            document: self.image_document_epoch,
            layer: doc.active_layer_id,
            revision: doc.history.revision(),
        };
        let stale = self
            .image_bounds
            .as_ref()
            .is_none_or(|(cached, _)| *cached != key);
        if stale {
            let bounds = doc
                .layer(doc.active_layer_id)
                .and_then(|layer| layer.as_raster())
                .and_then(raster_non_empty_bounds);
            self.image_bounds = Some((key, bounds));
        }
        self.image_bounds.as_ref().and_then(|(_, bounds)| *bounds)
    }

    /// The page currently shown, so the tool rail can mark it active.
    pub(crate) fn current_tab(&self) -> InspectorTab {
        self.tab
    }

    /// Shows the inspector and applies edits to `doc` as they are made.
    /// Print marks read the cutter setup, so the panel takes the cut state too.
    pub(crate) fn show(&mut self, ui: &mut egui::Ui, doc: &mut CanvasDoc, cut: &mut CutBearState) {
        self.ensure_fonts();
        self.sync(doc);

        ui.add_space(4.0);
        self.show_color_dock(ui);
        ui.add_space(2.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            ui.spacing_mut().button_padding = egui::vec2(3.0, 2.0);
            for tab in InspectorTab::ALL {
                if ui
                    .selectable_label(self.tab == tab, RichText::new(tab.label()).size(11.5))
                    .on_hover_text(tab.hint())
                    .clicked()
                {
                    if tab != InspectorTab::Image {
                        self.clear_image_preview();
                    }
                    self.tab = tab;
                }
            }
        });
        ui.separator();

        match self.tab {
            InspectorTab::Layers => {
                ui.add_space(6.0);
                self.show_layer_list(ui, doc, cut);
            }
            InspectorTab::Object => {
                ui.add_space(6.0);
                section(ui, "Transform");
                self.show_transform(ui, doc, cut);
            }
            InspectorTab::Type => {
                ui.add_space(6.0);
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
                            cut.layout_changed();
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
                let spec = self.text_spec(&self.text);
                match add_text_layer(doc, &spec, None) {
                    Ok(_) => {
                        self.type_error = None;
                        self.type_message =
                            Some("Added a live type layer; edit the fields to change it".to_string());
                        self.sync(doc);
                        cut.layout_changed();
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
                        self.apply_fx(doc, id);
                        cut.layout_changed();
                    }
                    if (self.before.is_some() || self.fx_before.is_some())
                        && ui.input(|input| input.pointer.any_released())
                    {
                        self.commit_live(doc);
                        self.commit_fx(doc);
                        cut.layout_changed();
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
                    "Pick a font, size, fill, and tracking, then add the words. Select the type layer again to edit it.",
                )
                .small()
                .color(look::muted(ui)),
            );
                }
            }
            InspectorTab::Image => {
                ui.add_space(6.0);
                self.show_image(ui, doc, cut);
            }
            InspectorTab::Paths => {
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
            }
            InspectorTab::Print => {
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
        }
    }

    /// Every layer, with a visibility toggle and a click to make it active,
    /// so traced artwork, imported SVG, and type can all be chosen and edited.
    /// The colour and swatch block at the top of the right dock, matching
    /// ImageBear's dock so the current paint colour is always visible instead
    /// of living only in the options strip.
    fn show_color_dock(&mut self, ui: &mut egui::Ui) {
        section(ui, "Color");
        let mut color = self.paint_color;
        ui.horizontal(|ui| {
            // A full-size well, not a 16 px chip: it is the colour the brush,
            // fill, and new shapes use, so it has to be findable.
            ui.scope(|ui| {
                ui.spacing_mut().interact_size.y = 26.0;
                paint_color_button(ui, &mut color)
                    .on_hover_text("Choose the colour for brushes, fills, and new vector shapes");
            });
            ui.label(
                RichText::new(format!("#{:02X}{:02X}{:02X}", color.r, color.g, color.b))
                    .size(13.0)
                    .color(look::text(ui)),
            );
            ui.menu_button("Picker…", |ui| {
                ui.set_min_width(250.0);
                let mut rgba = color.to_array();
                let mut pick = Color32::from_rgba_unmultiplied(rgba[0], rgba[1], rgba[2], rgba[3]);
                if egui::color_picker::color_picker_color32(
                    ui,
                    &mut pick,
                    egui::color_picker::Alpha::OnlyBlend,
                ) {
                    rgba = pick.to_srgba_unmultiplied();
                    color = ColorRgba8::from_rgba(rgba[0], rgba[1], rgba[2], rgba[3]);
                }
            })
            .response
            .on_hover_text("Open the full colour picker: hue, saturation, value, and alpha");
        });
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Swatches").small().color(look::muted(ui)));
            ui.spacing_mut().item_spacing.x = 3.0;
            for swatch in PAINT_SWATCHES {
                let response = ui
                    .add_sized(
                        [17.0, 17.0],
                        egui::Button::new("").fill(Color32::from_rgba_unmultiplied(
                            swatch.r, swatch.g, swatch.b, swatch.a,
                        )),
                    )
                    .on_hover_text(format!("#{:02X}{:02X}{:02X}", swatch.r, swatch.g, swatch.b));
                if response.clicked() {
                    color = swatch;
                }
            }
        });
        self.paint_color = color;
    }

    fn show_layer_list(&mut self, ui: &mut egui::Ui, doc: &mut CanvasDoc, cut: &mut CutBearState) {
        let mut rows = Vec::new();
        collect_layer_rows(&doc.layers, 0, &mut rows);
        if rows.is_empty() {
            ui.label(
                RichText::new("No layers yet. Add artwork or type to start.")
                    .small()
                    .color(look::muted(ui)),
            );
            return;
        }
        let mut changed = false;
        let active = doc.active_layer_id;
        let active_name = doc
            .layer(active)
            .map(|layer| layer.name.clone())
            .unwrap_or_default();
        let mut blend_mode = doc
            .layer(active)
            .map_or(BlendMode::Normal, |layer| layer.blend_mode);
        let opacity_before = doc.layer(active).map_or(1.0, |layer| layer.opacity);
        ui.horizontal(|ui| {
            ui.add(
                egui::Label::new(RichText::new(short_layer_name(&active_name)).small()).truncate(),
            )
            .on_hover_text(&active_name);
            let blend = egui::ComboBox::from_id_salt("cutbear_layer_blend_mode")
                .width(104.0)
                .selected_text(blend_mode.display_name())
                .show_ui(ui, |ui| {
                    for mode in BlendMode::ALL {
                        ui.selectable_value(&mut blend_mode, mode, mode.display_name());
                    }
                });
            blend.response.on_hover_text(LAYER_COMPOSITE_ONLY_DETAIL);
        });
        if blend_mode
            != doc
                .layer(active)
                .map(|layer| layer.blend_mode)
                .unwrap_or(blend_mode)
            && doc.set_layer_blend_mode(active, blend_mode)
        {
            self.clear_image_preview();
            self.image_preview_revision = self.image_preview_revision.wrapping_add(1);
            changed = true;
        }
        ui.horizontal(|ui| {
            ui.label("Opacity");
            let mut percent = opacity_before * 100.0;
            let response = ui
                .add(
                    egui::Slider::new(&mut percent, 0.0..=100.0)
                        .fixed_decimals(0)
                        .suffix("%"),
                )
                .on_hover_text(LAYER_COMPOSITE_ONLY_DETAIL);
            if response.drag_started() {
                self.layer_opacity_drag = Some((active, opacity_before));
            }
            if response.changed() {
                self.layer_opacity_drag
                    .get_or_insert((active, opacity_before));
                if let Some(layer) = doc.layer_mut(active) {
                    layer.opacity = (percent / 100.0).clamp(0.0, 1.0);
                }
                self.clear_image_preview();
                self.image_preview_revision = self.image_preview_revision.wrapping_add(1);
                changed = true;
            }
            let release = response.drag_stopped() || (response.changed() && !response.dragged());
            if release && let Some((id, before)) = self.layer_opacity_drag.take() {
                doc.set_layer_opacity_commit(id, before, percent / 100.0);
            }
        });
        let revision = doc.history.revision();
        let epoch = self.image_document_epoch;
        egui::ScrollArea::vertical()
            .id_salt("cutbear_design_layers")
            .max_height(190.0)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                for row in &rows {
                    let selected = doc.active_layer_id == row.id;
                    let (texture, size) = self.layer_thumbnail(ui, doc, row.id, revision, epoch);
                    egui::Frame::NONE
                        .fill(if selected {
                            look::well_bg(ui)
                        } else {
                            Color32::TRANSPARENT
                        })
                        .corner_radius(4)
                        .inner_margin(egui::Margin::symmetric(4, 2))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.add_space(row.depth as f32 * 12.0);
                                ui.add(egui::Image::new((texture, size)).corner_radius(2));
                                if visibility_button(ui, row.visible).clicked() {
                                    doc.toggle_layer_visible(row.id);
                                    changed = true;
                                }
                                // A long name must not widen the panel; the
                                // hover text still carries it whole.
                                let detail = match (row.path_count, row.color) {
                                    (Some(count), Some(color)) => format!(
                                        "{count} paths · #{:02X}{:02X}{:02X}",
                                        color.r, color.g, color.b
                                    ),
                                    (Some(count), None) => format!("{count} paths"),
                                    (None, Some(color)) => format!(
                                        "{} · #{:02X}{:02X}{:02X}",
                                        row.kind, color.r, color.g, color.b
                                    ),
                                    (None, None) => row.kind.to_string(),
                                };
                                let name_color = if selected {
                                    look::text(ui)
                                } else {
                                    look::muted(ui)
                                };
                                let name = ui
                                    .add_sized(
                                        [(ui.available_width() - 2.0).max(40.0), 18.0],
                                        egui::Button::new(
                                            RichText::new(short_layer_name(&row.name))
                                                .size(12.5)
                                                .color(name_color),
                                        )
                                        .frame(false)
                                        .truncate(),
                                    )
                                    .on_hover_text(format!("{} · {detail}", row.name));
                                if name.clicked() {
                                    doc.active_layer_id = row.id;
                                }
                            });
                        });
                }
            });
        self.layer_thumbs
            .retain(|thumb| thumb.document == epoch && thumb.revision == revision);
        ui.horizontal(|ui| {
            if ui
                .button("+ Paint")
                .on_hover_text("Add a transparent raster layer for drawing or retouching")
                .clicked()
            {
                let next = doc
                    .layers
                    .iter()
                    .filter_map(|layer| layer.name.strip_prefix("Paint "))
                    .filter_map(|number| number.parse::<usize>().ok())
                    .max()
                    .unwrap_or(0)
                    + 1;
                let id = doc.add_raster_layer(format!("Paint {next}"));
                doc.active_layer_id = id;
                self.clear_image_preview();
                self.clear_image_feedback();
                self.transform_error = None;
                self.transform_message = Some(format!(
                    "Added Paint {next} · draw on it or choose another cut source before finishing"
                ));
                cut.layout_changed();
            }
            let can_duplicate = doc.layer(active).is_some();
            if ui
                .add_enabled(can_duplicate, egui::Button::new("Duplicate"))
                .on_hover_text("Copy the active layer above it")
                .clicked()
                && let Some(copy) = doc.duplicate_layer(active)
            {
                doc.active_layer_id = copy;
                self.clear_image_feedback();
                self.clear_image_preview();
                self.transform_error = None;
                self.transform_message = Some("Duplicated the active layer".to_string());
                cut.layout_changed();
            }
            let can_delete = doc.layer(active).is_some()
                && doc.layers.len() > 1
                && !doc.is_background_locked(active);
            if ui
                .add_enabled(can_delete, egui::Button::new("Delete"))
                .on_hover_text("Delete the active layer; it can be undone")
                .clicked()
            {
                let name = doc
                    .layer(active)
                    .map(|layer| layer.name.clone())
                    .unwrap_or_default();
                if doc.delete_layer(active) {
                    self.transform_error = None;
                    self.transform_message = Some(format!("Deleted {name}"));
                    cut.layout_changed();
                }
            }
        });
        if changed {
            cut.layout_changed();
        }
    }

    /// The cached thumbnail for one layer, rendered when the layer or the
    /// document revision is new.
    fn layer_thumbnail(
        &mut self,
        ui: &egui::Ui,
        doc: &CanvasDoc,
        layer: LayerId,
        revision: u64,
        epoch: u64,
    ) -> (egui::TextureId, egui::Vec2) {
        if let Some(thumb) = self.layer_thumbs.iter().find(|thumb| {
            thumb.document == epoch && thumb.layer == layer && thumb.revision == revision
        }) {
            return (thumb.texture.id(), thumb.size);
        }
        let (width, height, bytes) = doc.render_layer_thumbnail_rgba8(layer, 36, 26);
        let image =
            egui::ColorImage::from_rgba_unmultiplied([width as usize, height as usize], &bytes);
        let texture = ui.ctx().load_texture(
            format!("cutbear_layer_thumb_{layer:?}"),
            image,
            egui::TextureOptions::LINEAR,
        );
        let size = egui::vec2(width as f32, height as f32);
        let texture_id = texture.id();
        self.layer_thumbs.push(LayerThumb {
            document: epoch,
            layer,
            revision,
            size,
            texture,
        });
        (texture_id, size)
    }

    /// Moves, scales, or rotates the active layer. Values are relative, so a
    /// button press is one deliberate edit.
    fn show_transform(&mut self, ui: &mut egui::Ui, doc: &mut CanvasDoc, cut: &mut CutBearState) {
        let id = doc.active_layer_id;
        let Some(layer) = doc.layer(id) else {
            ui.label(
                RichText::new("Pick a layer in Layers to move, scale, or rotate it.")
                    .small()
                    .color(look::muted(ui)),
            );
            return;
        };
        let name = layer.name.clone();
        let kind = layer_kind_label(&layer.kind);
        let is_vector = matches!(layer.kind, LayerKind::Vector(_));
        let is_raster = matches!(layer.kind, LayerKind::Raster(_));
        ui.add(
            egui::Label::new(
                RichText::new(format!("{name} · {kind}"))
                    .small()
                    .color(look::muted(ui)),
            )
            .truncate(),
        )
        .on_hover_text(format!("{name} · {kind}"));
        ui.checkbox(&mut self.transform_all_layers, "All visible layers")
            .on_hover_text(
                "Move, scale, or rotate every visible layer, so a traced multi-colour logo stays aligned",
            );
        let targets = transform_targets(doc, self.transform_all_layers);
        let total_targets = targets.len();
        let can_scale_vector = targets
            .iter()
            .any(|id| doc.layer(*id).is_some_and(|layer| layer.is_vector()));
        if let Some(error) = &self.transform_error {
            ui.label(RichText::new(error).small().color(ERROR));
        }
        if let Some(message) = &self.transform_message {
            ui.label(RichText::new(message).small().color(look::muted(ui)));
        }
        ui.horizontal_wrapped(|ui| {
            ui.label("Move");
            ui.add(
                egui::DragValue::new(&mut self.move_x_mm)
                    .range(-1000.0..=1000.0)
                    .speed(0.5)
                    .max_decimals(1)
                    .suffix(" mm"),
            )
            .on_hover_text("Across the sheet, in millimetres");
            ui.add(
                egui::DragValue::new(&mut self.move_y_mm)
                    .range(-1000.0..=1000.0)
                    .speed(0.5)
                    .max_decimals(1)
                    .suffix(" mm"),
            )
            .on_hover_text("Down the sheet, in millimetres");
            if ui
                .button("Move")
                .on_hover_text("Move the layer; positive Y is down the sheet")
                .clicked()
            {
                let (x, y) = (self.move_x_mm, self.move_y_mm);
                let result = if total_targets == 1 {
                    move_layer(doc, targets[0], x, y).map(|()| 1)
                } else {
                    move_layers(doc, &targets, x, y)
                };
                let result = result.map(|moved| {
                    format!(
                        "Moved {} by {x:.1} × {y:.1} mm",
                        layer_subject(&name, moved, total_targets)
                    )
                });
                self.report_transform(result, cut);
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.label("Scale");
            ui.add(
                egui::DragValue::new(&mut self.scale_percent)
                    .range(1.0..=1000.0)
                    .speed(1.0)
                    .max_decimals(1)
                    .suffix(" %"),
            );
            if ui
                .add_enabled(
                    (!self.transform_all_layers && (is_vector || is_raster))
                        || (self.transform_all_layers && can_scale_vector),
                    egui::Button::new("Scale"),
                )
                .on_hover_text("Scale about the document centre, so the edit stays on the sheet")
                .clicked()
            {
                let percent = self.scale_percent;
                let result = if total_targets == 1 {
                    scale_layer(doc, targets[0], percent).map(|()| 1)
                } else {
                    scale_layers(doc, &targets, percent)
                };
                let result = result.map(|scaled| {
                    format!(
                        "Scaled {} by {percent:.0}%",
                        layer_subject(&name, scaled, total_targets)
                    )
                });
                self.report_transform(result, cut);
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.label("Rotate");
            ui.add(
                egui::DragValue::new(&mut self.rotate_degrees)
                    .range(-360.0..=360.0)
                    .speed(1.0)
                    .max_decimals(1)
                    .suffix("°"),
            );
            if ui
                .add_enabled(
                    (!self.transform_all_layers && (is_vector || is_raster))
                        || (self.transform_all_layers && can_scale_vector),
                    egui::Button::new("Rotate"),
                )
                .on_hover_text("Rotate about the document centre")
                .clicked()
            {
                let degrees = self.rotate_degrees;
                let result = if total_targets == 1 {
                    rotate_layer(doc, targets[0], degrees).map(|()| 1)
                } else {
                    rotate_layers(doc, &targets, degrees)
                };
                let result = result.map(|rotated| {
                    format!(
                        "Rotated {} by {degrees:.1}°",
                        layer_subject(&name, rotated, total_targets)
                    )
                });
                self.report_transform(result, cut);
            }
        });
        if is_raster {
            ui.label(
                RichText::new(
                    "An image layer moves, scales, and rotates as pixels. Its cut shape stays the traced vector until you trace again.",
                )
                .small()
                .color(look::muted(ui)),
            );
        } else if !is_vector {
            ui.label(
                RichText::new(
                    "Type moves here; its words are edited in the Type page. Convert it to outlines to scale or rotate.",
                )
                .small()
                .color(look::muted(ui)),
            );
        }
    }

    fn report_transform(&mut self, result: Result<String, String>, cut: &mut CutBearState) {
        match result {
            Ok(message) => {
                self.clear_image_preview();
                self.transform_error = None;
                self.transform_message = Some(message);
                cut.layout_changed();
            }
            Err(error) => {
                self.transform_message = None;
                self.transform_error = Some(error);
            }
        }
    }

    /// The Image page: real raster edits through the bundled ImageBear engine.
    /// The centre canvas swaps to the pixels while this page is open, so a
    /// light or filter change is visible before it is traced for the cutter.
    fn show_image(&mut self, ui: &mut egui::Ui, doc: &mut CanvasDoc, cut: &mut CutBearState) {
        self.maintain_image_preview(doc, true);
        self.show_tool_settings(ui.ctx());
        let id = doc.active_layer_id;
        if self.image_feedback_layer.is_some_and(|layer| layer != id) {
            self.clear_image_feedback();
        }
        if self.image_feedback_layer.is_none()
            && (self.image_message.is_some() || self.image_error.is_some())
        {
            self.image_feedback_layer = Some(id);
        }
        if let Some(error) = &self.image_error {
            ui.label(RichText::new(error).small().color(ERROR));
        }
        if let Some(message) = &self.image_message {
            ui.label(RichText::new(message).small().color(look::muted(ui)));
        }
        let raster = doc
            .layer(id)
            .is_some_and(|layer| matches!(layer.kind, LayerKind::Raster(_)));
        if !raster {
            self.clear_image_preview();
            ui.label(
                RichText::new(
                    "Select an image layer in Layers to edit its pixels. The canvas keeps showing the cut preview until an image is active.",
                )
                .small()
                .color(look::muted(ui)),
            );
            if ui
                .button("Rasterize layer")
                .on_hover_text(
                    "Turn this text, vector, or smart layer into pixels you can paint on. Layer effects are not baked.",
                )
                .clicked()
                && doc.rasterize_layer(id)
            {
                self.image_error = None;
                self.image_message = Some("Rasterized the layer to pixels".to_string());
                cut.layout_changed();
            }
            self.show_canvas_controls(ui, doc, cut);
            return;
        }

        let name = doc
            .layer(id)
            .map(|layer| layer.name.clone())
            .unwrap_or_else(|| "Image".to_string());
        // A transparent layer has no tight content bounds yet, but its sheet
        // is still a valid surface for the first brush dab.
        let bounds = self
            .active_image_bounds(doc)
            .unwrap_or_else(|| PixelRect::new(0, 0, doc.width, doc.height));
        let info = format!(
            "{name} · {} × {} px · {:.0} dpi",
            bounds.w, bounds.h, doc.dpi
        );
        ui.horizontal_wrapped(|ui| {
            ui.add(
                egui::Label::new(RichText::new(&info).small().color(look::muted(ui)))
                    .truncate(),
            )
            .on_hover_text(&info);
            if ui
                .button("Vectorize")
                .on_hover_text(
                    "Trace this image into editable vector layers, one per colour, in one step",
                )
                .clicked()
            {
                match crate::app::trace_raster_colours_to_layers(doc, id, 6) {
                    Ok((layers, contours)) => {
                        self.image_error = None;
                        self.image_message = Some(format!(
                            "Vectorized into {layers} vector layer(s) with {contours} outlined shape(s)"
                        ));
                        cut.layout_changed();
                    }
                    Err(error) => {
                        self.image_message = None;
                        self.image_error = Some(error);
                    }
                }
            }
        });
        self.show_draw_controls(ui);
        if doc.selection.is_empty() {
            ui.horizontal_wrapped(|ui| {
                if ui.small_button("Select all").clicked() {
                    doc.select_all();
                    self.image_error = None;
                    self.image_message = Some("Selected the whole image".to_string());
                    cut.layout_changed();
                }
                if ui.small_button("Deselect").clicked() && doc.deselect() {
                    self.image_error = None;
                    self.image_message =
                        Some("Deselected; edits now cover the whole image".to_string());
                    cut.layout_changed();
                }
            });
        } else {
            let selected = doc.selection.bounds();
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(format!(
                        "Selection {} × {} px",
                        selected.w, selected.h
                    ))
                    .small()
                    .color(look::accent(ui)),
                )
                .on_hover_text(
                    "Adjustments, filters, brush strokes, and fills apply inside the selection; scale, rotate, flip, and crop act on the whole image.",
                );
                if ui.small_button("Select all").clicked() {
                    doc.select_all();
                    self.image_error = None;
                    self.image_message = Some("Selected the whole image".to_string());
                    cut.layout_changed();
                }
                if ui.small_button("Deselect").clicked() && doc.deselect() {
                    self.image_error = None;
                    self.image_message =
                        Some("Deselected; edits now cover the whole image".to_string());
                    cut.layout_changed();
                }
                let full_sheet = selected.x == 0
                    && selected.y == 0
                    && selected.w == doc.width
                    && selected.h == doc.height;
                if ui
                    .add_enabled(!full_sheet, egui::Button::new("Crop to selection"))
                    .on_hover_text("Crop the sheet to this selection; Ctrl+Z restores it")
                    .clicked()
                {
                    let result = if doc.crop_document(selected, true) {
                        Ok(format!(
                            "Cropped the canvas to the {} × {} px selection",
                            selected.w, selected.h
                        ))
                    } else {
                        Err("The canvas could not be cropped to the selection".to_string())
                    };
                    self.report_image(result, cut);
                }
            });
        }

        let live_preview = self
            .image_live_preview
            .as_ref()
            .map(|preview| (preview.label.clone(), preview.proxy));
        if let Some((label, proxy)) = live_preview {
            ui.horizontal_wrapped(|ui| {
                let suffix = if proxy { " · reduced size" } else { "" };
                ui.label(
                    RichText::new(format!("Live preview · {label}{suffix}"))
                        .small()
                        .color(look::accent(ui)),
                );
                if ui.small_button("Cancel").clicked() {
                    self.clear_image_preview();
                }
            });
            let detail = if proxy {
                "Fast preview at reduced size; release the slider to settle on exact pixels. Apply runs on the full pixels as one undo step. Leaving the page or changing the tool cancels it without changing pixels."
            } else {
                "Apply commits this preview as one undo step. Leaving the page or changing the tool cancels it without changing pixels."
            };
            ui.label(RichText::new(detail).small().color(look::muted(ui)));
        }

        section(ui, "Image transform");
        ui.horizontal_wrapped(|ui| {
            ui.label("Scale");
            ui.add(
                egui::DragValue::new(&mut self.scale_percent)
                    .range(1.0..=1000.0)
                    .speed(1.0)
                    .max_decimals(1)
                    .suffix(" %"),
            );
            if ui.button("Scale image").clicked() {
                let percent = self.scale_percent;
                let result = scale_layer(doc, id, percent)
                    .map(|()| format!("Scaled {name} by {percent:.0}%"));
                self.report_image(result, cut);
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.label("Rotate");
            ui.add(
                egui::DragValue::new(&mut self.rotate_degrees)
                    .range(-360.0..=360.0)
                    .speed(1.0)
                    .max_decimals(1)
                    .suffix("°"),
            );
            if ui.button("Rotate image").clicked() {
                let degrees = self.rotate_degrees;
                let result = rotate_layer(doc, id, degrees)
                    .map(|()| format!("Rotated {name} by {degrees:.1}°"));
                self.report_image(result, cut);
            }
        });
        ui.horizontal_wrapped(|ui| {
            if ui
                .button("Flip H")
                .on_hover_text("Mirror the image left to right")
                .clicked()
            {
                let flipped = flip_image_layer(doc, id, true);
                let result = flipped
                    .then(|| format!("Flipped {name} horizontally"))
                    .ok_or_else(|| "The image has no pixels to flip".to_string());
                self.report_image(result, cut);
            }
            if ui
                .button("Flip V")
                .on_hover_text("Mirror the image top to bottom")
                .clicked()
            {
                let flipped = flip_image_layer(doc, id, false);
                let result = flipped
                    .then(|| format!("Flipped {name} vertically"))
                    .ok_or_else(|| "The image has no pixels to flip".to_string());
                self.report_image(result, cut);
            }
            if ui
                .button("Crop to image")
                .on_hover_text(
                    "Crop the whole sheet to this image's pixels; other layers are cropped too",
                )
                .clicked()
            {
                let already_full = bounds.x == 0
                    && bounds.y == 0
                    && bounds.w == doc.width
                    && bounds.h == doc.height;
                let result = if already_full {
                    Err("The canvas already matches this image".to_string())
                } else if doc.crop_document(bounds, true) {
                    Ok(format!(
                        "Cropped the canvas to {} × {} px; Ctrl+Z restores the sheet",
                        bounds.w, bounds.h
                    ))
                } else {
                    Err("The canvas could not be cropped to the image".to_string())
                };
                self.report_image(result, cut);
            }
        });

        section(ui, "Adjust");
        if self.image_scroll_to == Some(ImageSection::Adjust) {
            ui.scroll_to_cursor(Some(egui::Align::TOP));
            self.image_scroll_to = None;
        }
        let mut adjustment = self.image_adjustment;
        egui::ComboBox::from_id_salt("cutbear_image_adjustment")
            .width(ui.available_width().clamp(120.0, 230.0))
            .selected_text(adjustment.label())
            .show_ui(ui, |ui| {
                for candidate in ImageAdjustment::ALL {
                    ui.selectable_value(&mut adjustment, candidate, candidate.label());
                }
            });
        if adjustment != self.image_adjustment {
            self.clear_image_preview();
            self.image_adjustment = adjustment;
            self.image_adjustment_op = adjustment.default_op();
            if !adjustment_is_identity(&self.image_adjustment_op) {
                self.image_preview_pending = Some(ImagePreviewKind::Adjustment);
            }
            self.image_error = None;
            self.image_message = None;
        }
        if self.show_adjustment_parameters(ui) {
            self.image_preview_pending = Some(ImagePreviewKind::Adjustment);
            self.image_preview_dragging = true;
        }
        let adjustment_identity = adjustment_is_identity(&self.image_adjustment_op);
        let adjustment_blocked = self.image_preview_blocks(ImagePreviewKind::Adjustment);
        if ui
            .add_enabled(
                !adjustment_identity && !adjustment_blocked,
                egui::Button::new("Apply adjustment"),
            )
            .on_disabled_hover_text(if adjustment_blocked {
                "Wait for the current live preview to finish or cancel it"
            } else {
                "Move a slider or choose a colour operation first"
            })
            .on_hover_text("Apply this adjustment to the image as one undo step")
            .clicked()
        {
            let op = self.image_adjustment_op.clone();
            let label = self.image_adjustment.label();
            let applied = apply_adjustment_commit(doc, id, &op);
            if applied {
                self.clear_image_preview();
            }
            let result = applied
                .then(|| format!("Applied {label} to {name}"))
                .ok_or_else(|| "There are no pixels in the editable area to adjust".to_string());
            self.report_image(result, cut);
        }

        section(ui, "Filter");
        if self.image_scroll_to == Some(ImageSection::Filter) {
            ui.scroll_to_cursor(Some(egui::Align::TOP));
            self.image_scroll_to = None;
        }
        let mut filter = self.image_filter;
        egui::ComboBox::from_id_salt("cutbear_image_filter")
            .width(ui.available_width().clamp(120.0, 230.0))
            .selected_text(filter.label())
            .show_ui(ui, |ui| {
                for candidate in ImageFilter::ALL {
                    ui.selectable_value(&mut filter, candidate, candidate.label());
                }
            });
        if filter != self.image_filter {
            self.clear_image_preview();
            self.image_filter = filter;
            self.image_filter_op = filter.default_op();
            if !filter_is_identity(&self.image_filter_op) {
                self.image_preview_pending = Some(ImagePreviewKind::Filter);
            }
            self.image_error = None;
            self.image_message = None;
        }
        if self.show_filter_parameters(ui) {
            self.image_preview_pending = Some(ImagePreviewKind::Filter);
            self.image_preview_dragging = true;
        }
        let filter_identity = filter_is_identity(&self.image_filter_op);
        let filter_blocked = self.image_preview_blocks(ImagePreviewKind::Filter);
        if ui
            .add_enabled(
                !filter_identity && !filter_blocked,
                egui::Button::new("Apply filter"),
            )
            .on_disabled_hover_text(if filter_blocked {
                "Wait for the current live preview to finish or cancel it"
            } else {
                "Raise the amount or radius first"
            })
            .on_hover_text("Apply this filter to the image as one undo step")
            .clicked()
        {
            let op = self.image_filter_op;
            let label = self.image_filter.label();
            let applied = apply_filter_commit(doc, id, op);
            if applied {
                self.clear_image_preview();
            }
            let result = applied
                .then(|| format!("Applied {label} to {name}"))
                .ok_or_else(|| "There are no pixels in the editable area to filter".to_string());
            self.report_image(result, cut);
        }
        // Run after Apply so clicking Apply does not settle an exact preview
        // only to throw it away in the same frame.
        self.flush_image_preview(ui, doc);

        self.show_canvas_controls(ui, doc, cut);
        ui.label(
            RichText::new(
                "The canvas shows these pixels while the Image page is open. When they are final, use Cut → Source → Active layer trace to send the cutter its paths.",
            )
            .small()
            .color(look::muted(ui)),
        );
    }

    /// Shows the adjustment fields and reports whether a setting changed, so
    /// the caller can refresh the live preview.
    fn show_adjustment_parameters(&mut self, ui: &mut egui::Ui) -> bool {
        let mut changed = false;
        match &mut self.image_adjustment_op {
            AdjustmentOp::BrightnessContrast {
                brightness,
                contrast,
            } => {
                changed |= ui
                    .add(egui::Slider::new(brightness, -1.0..=1.0).text("Brightness"))
                    .changed();
                changed |= ui
                    .add(egui::Slider::new(contrast, -1.0..=1.0).text("Contrast"))
                    .changed();
            }
            AdjustmentOp::Exposure {
                exposure,
                offset,
                gamma,
            } => {
                changed |= ui
                    .add(egui::Slider::new(exposure, -4.0..=4.0).text("Exposure EV"))
                    .changed();
                changed |= ui
                    .add(egui::Slider::new(offset, -0.5..=0.5).text("Offset"))
                    .changed();
                changed |= ui
                    .add(egui::Slider::new(gamma, 0.1..=5.0).text("Gamma"))
                    .changed();
            }
            AdjustmentOp::HueSaturation {
                hue_deg,
                saturation,
                lightness,
            } => {
                changed |= ui
                    .add(egui::Slider::new(hue_deg, -180.0..=180.0).text("Hue °"))
                    .changed();
                changed |= ui
                    .add(egui::Slider::new(saturation, -1.0..=1.0).text("Saturation"))
                    .changed();
                changed |= ui
                    .add(egui::Slider::new(lightness, -1.0..=1.0).text("Lightness"))
                    .changed();
            }
            AdjustmentOp::Vibrance {
                vibrance,
                saturation,
            } => {
                changed |= ui
                    .add(egui::Slider::new(vibrance, -1.0..=1.0).text("Vibrance"))
                    .changed();
                changed |= ui
                    .add(egui::Slider::new(saturation, -1.0..=1.0).text("Saturation"))
                    .changed();
            }
            AdjustmentOp::BlackAndWhite { r, g, b } => {
                changed |= ui
                    .add(egui::Slider::new(r, 0.0..=1.0).text("Red mix"))
                    .changed();
                changed |= ui
                    .add(egui::Slider::new(g, 0.0..=1.0).text("Green mix"))
                    .changed();
                changed |= ui
                    .add(egui::Slider::new(b, 0.0..=1.0).text("Blue mix"))
                    .changed();
            }
            AdjustmentOp::ShadowsHighlights {
                shadows,
                highlights,
                tonal_width,
            } => {
                changed |= ui
                    .add(egui::Slider::new(shadows, -1.0..=1.0).text("Shadows"))
                    .changed();
                changed |= ui
                    .add(egui::Slider::new(highlights, -1.0..=1.0).text("Highlights"))
                    .changed();
                changed |= ui
                    .add(egui::Slider::new(tonal_width, 0.1..=1.0).text("Tonal width"))
                    .changed();
            }
            AdjustmentOp::Threshold { level } => {
                changed |= ui
                    .add(egui::Slider::new(level, 0..=255).text("Level"))
                    .changed();
            }
            AdjustmentOp::Posterize { levels } => {
                changed |= ui
                    .add(egui::Slider::new(levels, 2..=32).text("Levels"))
                    .changed();
            }
            AdjustmentOp::Invert | AdjustmentOp::Desaturate => {
                ui.label(
                    RichText::new("No settings; apply the adjustment directly.")
                        .small()
                        .color(look::muted(ui)),
                );
            }
            _ => {}
        }
        changed
    }

    /// Shows the filter fields and reports whether a setting changed.
    fn show_filter_parameters(&mut self, ui: &mut egui::Ui) -> bool {
        let mut changed = false;
        match &mut self.image_filter_op {
            FilterOp::GaussianBlur { radius } => {
                changed |= ui
                    .add(egui::Slider::new(radius, 0.1..=32.0).text("Radius"))
                    .changed();
            }
            FilterOp::Sharpen { amount } => {
                changed |= ui
                    .add(egui::Slider::new(amount, 0.0..=5.0).text("Amount"))
                    .changed();
            }
            FilterOp::UnsharpMask {
                amount,
                radius,
                threshold,
            } => {
                changed |= ui
                    .add(egui::Slider::new(amount, 0.0..=5.0).text("Amount"))
                    .changed();
                changed |= ui
                    .add(egui::Slider::new(radius, 0.1..=32.0).text("Radius"))
                    .changed();
                changed |= ui
                    .add(egui::Slider::new(threshold, 0..=255).text("Threshold"))
                    .changed();
            }
            FilterOp::Vignette { amount, midpoint } => {
                changed |= ui
                    .add(egui::Slider::new(amount, -1.0..=1.0).text("Amount"))
                    .changed();
                changed |= ui
                    .add(egui::Slider::new(midpoint, 0.1..=1.0).text("Midpoint"))
                    .changed();
            }
            FilterOp::PixelateMosaic { cell_size } => {
                changed |= ui
                    .add(egui::Slider::new(cell_size, 2..=64).text("Cell size"))
                    .changed();
            }
            FilterOp::AddNoise {
                amount,
                monochrome,
                seed,
            } => {
                changed |= ui
                    .add(egui::Slider::new(amount, 0.0..=1.0).text("Amount"))
                    .changed();
                changed |= ui.checkbox(monochrome, "Monochrome").changed();
                changed |= ui
                    .add(egui::Slider::new(seed, 0..=9_999).text("Seed"))
                    .changed();
            }
            FilterOp::Emboss {
                angle_deg,
                height,
                amount,
            } => {
                changed |= ui
                    .add(egui::Slider::new(angle_deg, 0.0..=360.0).text("Angle °"))
                    .changed();
                changed |= ui
                    .add(egui::Slider::new(height, 1..=10).text("Height"))
                    .changed();
                changed |= ui
                    .add(egui::Slider::new(amount, 0.1..=5.0).text("Amount"))
                    .changed();
            }
            FilterOp::FindEdges => {
                ui.label(
                    RichText::new("No settings; apply the filter directly.")
                        .small()
                        .color(look::muted(ui)),
                );
            }
            _ => {}
        }
        changed
    }

    fn show_canvas_controls(
        &mut self,
        ui: &mut egui::Ui,
        doc: &mut CanvasDoc,
        cut: &mut CutBearState,
    ) {
        section(ui, "Canvas");
        ui.horizontal_wrapped(|ui| {
            if ui.button("Rotate 90° left").clicked() {
                let changed = doc.rotate_canvas(-1);
                let result = changed
                    .then(|| "Rotated the canvas 90° left".to_string())
                    .ok_or_else(|| "The canvas could not be rotated".to_string());
                self.report_image(result, cut);
            }
            if ui.button("Rotate 90° right").clicked() {
                let changed = doc.rotate_canvas(1);
                let result = changed
                    .then(|| "Rotated the canvas 90° right".to_string())
                    .ok_or_else(|| "The canvas could not be rotated".to_string());
                self.report_image(result, cut);
            }
            if ui.button("180°").clicked() {
                let changed = doc.rotate_canvas(2);
                let result = changed
                    .then(|| "Rotated the canvas 180°".to_string())
                    .ok_or_else(|| "The canvas could not be rotated".to_string());
                self.report_image(result, cut);
            }
        });
        ui.horizontal_wrapped(|ui| {
            if ui.button("Flip canvas H").clicked() {
                let changed = doc.flip_canvas(true);
                let result = changed
                    .then(|| "Flipped the canvas horizontally".to_string())
                    .ok_or_else(|| "The canvas could not be flipped".to_string());
                self.report_image(result, cut);
            }
            if ui.button("Flip canvas V").clicked() {
                let changed = doc.flip_canvas(false);
                let result = changed
                    .then(|| "Flipped the canvas vertically".to_string())
                    .ok_or_else(|| "The canvas could not be flipped".to_string());
                self.report_image(result, cut);
            }
        });
        ui.label(
            RichText::new(
                "Canvas turns change every layer and can swap the sheet size; flips mirror every layer. Ctrl+Z restores them.",
            )
            .small()
            .color(look::muted(ui)),
        );
    }

    fn report_image(&mut self, result: Result<String, String>, cut: &mut CutBearState) {
        match result {
            Ok(message) => {
                self.clear_image_preview();
                self.image_error = None;
                self.image_message = Some(message);
                cut.layout_changed();
            }
            Err(error) => {
                self.image_message = None;
                self.image_error = Some(error);
            }
        }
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
        self.doc_mm = mm_per_px(doc).max(f32::MIN_POSITIVE);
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
                self.bold = text.bold;
                self.italic = text.italic;
                self.line_height = text.line_height.clamp(0.5, 4.0);
                self.align = text.align;
                self.warp_bend = match text.warp {
                    TextWarp::None => 0.0,
                    TextWarp::Arc { bend } => bend.clamp(-1.0, 1.0),
                };
                self.type_color = text.color;
                self.type_rotation = normalise_degrees(text.rotation.to_degrees());
                self.type_wrap_mm = text.box_width.map(|width| px_to_mm(width, mm));
                self.type_box_mm = text.box_height.map(|height| px_to_mm(height, mm));
                self.fx = doc
                    .layer(active)
                    .map(|layer| layer.styles)
                    .unwrap_or_default();
                self.fx_before = None;
            }
            None => {
                self.bound = None;
                self.before = None;
                self.fx_before = None;
            }
        }
    }

    /// Shows the shared text fields and returns whether anything changed.
    fn show_type_fields(&mut self, ui: &mut egui::Ui) -> bool {
        let mut changed = false;
        let words = ui.add(
            egui::TextEdit::multiline(&mut self.text)
                .id_salt("cutbear_type_words")
                .hint_text("Words to cut")
                .desired_rows(2)
                .desired_width(f32::INFINITY),
        );
        if self.type_focus {
            words.request_focus();
            self.type_focus = false;
        }
        changed |= words.changed();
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
        ui.horizontal(|ui| {
            ui.label("Fill");
            changed |= paint_color_button(ui, &mut self.type_color)
                .on_hover_text("Fill colour of the selected type, and of the next type layer")
                .changed();
            ui.label(
                RichText::new(format!(
                    "#{:02X}{:02X}{:02X}",
                    self.type_color.r, self.type_color.g, self.type_color.b
                ))
                .size(13.0)
                .color(look::text(ui)),
            );
        });
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 3.0;
            for swatch in PAINT_SWATCHES {
                let response = ui
                    .add_sized(
                        [17.0, 17.0],
                        egui::Button::new("").fill(Color32::from_rgba_unmultiplied(
                            swatch.r, swatch.g, swatch.b, swatch.a,
                        )),
                    )
                    .on_hover_text(format!("#{:02X}{:02X}{:02X}", swatch.r, swatch.g, swatch.b));
                if response.clicked() {
                    self.type_color = swatch;
                    changed = true;
                }
            }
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
        ui.horizontal(|ui| {
            changed |= ui
                .toggle_value(&mut self.bold, "Bold")
                .on_hover_text("Use the bold face of the chosen font")
                .changed();
            changed |= ui
                .toggle_value(&mut self.italic, "Italic")
                .on_hover_text("Use the italic face of the chosen font")
                .changed();
        });
        ui.horizontal(|ui| {
            ui.label("Align");
            for (align, label) in [
                (TextAlign::Left, "Left"),
                (TextAlign::Center, "Center"),
                (TextAlign::Right, "Right"),
            ] {
                changed |= ui
                    .selectable_value(&mut self.align, align, label)
                    .on_hover_text(format!("Align the text {}", label.to_ascii_lowercase()))
                    .changed();
            }
        });
        ui.horizontal(|ui| {
            ui.label("Rotation");
            changed |= ui
                .add(
                    egui::DragValue::new(&mut self.type_rotation)
                        .range(-180.0..=180.0)
                        .speed(1.0)
                        .max_decimals(1)
                        .suffix("°"),
                )
                .on_hover_text("Turn the selected type about its centre")
                .changed();
        });
        ui.horizontal(|ui| {
            ui.label("Line height");
            changed |= ui
                .add(
                    egui::DragValue::new(&mut self.line_height)
                        .range(0.5..=4.0)
                        .speed(0.01)
                        .max_decimals(2)
                        .suffix("×"),
                )
                .on_hover_text("Line spacing as a multiple of the font size")
                .changed();
        });
        ui.horizontal(|ui| {
            let mut boxed = self.type_wrap_mm.is_some();
            if ui
                .checkbox(&mut boxed, "Text box")
                .on_hover_text("Keep the type inside a text box so long copy wraps")
                .changed()
            {
                (self.type_wrap_mm, self.type_box_mm) = if boxed {
                    (Some(100.0), Some(40.0))
                } else {
                    (None, None)
                };
                changed = true;
            }
            if let Some(width) = &mut self.type_wrap_mm {
                changed |= ui
                    .add(
                        egui::DragValue::new(width)
                            .range(5.0..=2_000.0)
                            .speed(0.5)
                            .max_decimals(1)
                            .suffix(" mm wide"),
                    )
                    .on_hover_text("Width of the text box; longer lines wrap inside it")
                    .changed();
                let mut clip = self.type_box_mm.is_some();
                if ui
                    .checkbox(&mut clip, "Clip")
                    .on_hover_text("Give the box a height so copy past its bottom is cut off")
                    .changed()
                {
                    self.type_box_mm = clip.then_some(40.0);
                    changed = true;
                }
                if let Some(height) = &mut self.type_box_mm {
                    changed |= ui
                        .add(
                            egui::DragValue::new(height)
                                .range(5.0..=2_000.0)
                                .speed(0.5)
                                .max_decimals(1)
                                .suffix(" mm tall"),
                        )
                        .on_hover_text("Height of the text box; lines past it are clipped")
                        .changed();
                }
            }
        });
        changed |= ui
            .add(
                egui::Slider::new(&mut self.warp_bend, -1.0..=1.0)
                    .text("Arc")
                    .show_value(false),
            )
            .on_hover_text("Bend the baseline into an arc, like a badge or sign top")
            .changed();
        changed |= self.show_type_effects(ui);
        changed
    }

    /// Stroke, drop shadow, and outer glow on the selected type, driven by the
    /// engine's non-destructive layer styles. Sizes are shown in millimetres
    /// on the vinyl and handed to the engine in document pixels.
    fn show_type_effects(&mut self, ui: &mut egui::Ui) -> bool {
        let mm = self.doc_mm.max(f32::MIN_POSITIVE);
        let mut changed = false;
        section(ui, "Effects");

        let mut stroke = self.fx.stroke;
        let mut stroke_color = style_color(stroke.color);
        let mut stroke_changed = ui
            .horizontal(|ui| {
                let mut row = ui
                    .checkbox(&mut stroke.enabled, "Stroke")
                    .on_hover_text("Draw a line around the letters")
                    .changed();
                row |= paint_color_button(ui, &mut stroke_color)
                    .on_hover_text("Stroke colour")
                    .changed();
                row
            })
            .inner;
        if stroke.enabled {
            ui.indent("cutbear_fx_stroke", |ui| {
                let mut width_mm = px_to_mm(stroke.size, mm).max(0.1);
                if ui
                    .horizontal(|ui| {
                        ui.label("Width");
                        ui.add(
                            egui::DragValue::new(&mut width_mm)
                                .range(0.1..=20.0)
                                .speed(0.05)
                                .max_decimals(1)
                                .suffix(" mm"),
                        )
                        .on_hover_text("Stroke width on the vinyl")
                        .changed()
                    })
                    .inner
                {
                    stroke.size = mm_to_px(width_mm, mm);
                    stroke_changed = true;
                }
                ui.horizontal(|ui| {
                    ui.label("Edge");
                    for position in StrokePosition::ALL {
                        if ui
                            .selectable_label(stroke.position == position, position.label())
                            .on_hover_text("Where the stroke sits against the letter edge")
                            .clicked()
                        {
                            stroke.position = position;
                            stroke_changed = true;
                        }
                    }
                });
            });
        }
        if stroke_changed {
            stroke.color = style_bytes(stroke_color);
            self.fx.stroke = stroke;
            changed = true;
        }

        let mut shadow = self.fx.drop_shadow;
        let mut shadow_color = style_color(shadow.color);
        let mut shadow_changed = ui
            .horizontal(|ui| {
                let mut row = ui
                    .checkbox(&mut shadow.enabled, "Shadow")
                    .on_hover_text("Drop a soft shadow behind the letters")
                    .changed();
                row |= paint_color_button(ui, &mut shadow_color)
                    .on_hover_text("Shadow colour")
                    .changed();
                row
            })
            .inner;
        if shadow.enabled {
            ui.indent("cutbear_fx_shadow", |ui| {
                let mut distance_mm = px_to_mm(shadow.distance.abs(), mm);
                let mut blur_mm = px_to_mm(shadow.size, mm).max(0.1);
                let mut row = ui
                    .horizontal(|ui| {
                        ui.label("Offset");
                        ui.add(
                            egui::DragValue::new(&mut distance_mm)
                                .range(0.0..=40.0)
                                .speed(0.1)
                                .max_decimals(1)
                                .suffix(" mm"),
                        )
                        .on_hover_text("How far the shadow falls from the letters")
                        .changed()
                    })
                    .inner;
                row |= ui
                    .horizontal(|ui| {
                        ui.label("Blur");
                        ui.add(
                            egui::DragValue::new(&mut blur_mm)
                                .range(0.1..=25.0)
                                .speed(0.05)
                                .max_decimals(1)
                                .suffix(" mm"),
                        )
                        .on_hover_text("How soft the shadow is")
                        .changed()
                    })
                    .inner;
                if row {
                    shadow.distance = mm_to_px(distance_mm, mm);
                    shadow.size = mm_to_px(blur_mm, mm);
                    shadow_changed = true;
                }
            });
        }
        if shadow_changed {
            shadow.color = style_bytes(shadow_color);
            self.fx.drop_shadow = shadow;
            changed = true;
        }

        let mut glow = self.fx.outer_glow;
        let mut glow_color = style_color(glow.color);
        let mut glow_changed = ui
            .horizontal(|ui| {
                let mut row = ui
                    .checkbox(&mut glow.enabled, "Glow")
                    .on_hover_text("A soft halo outside the letters")
                    .changed();
                row |= paint_color_button(ui, &mut glow_color)
                    .on_hover_text("Glow colour")
                    .changed();
                row
            })
            .inner;
        if glow.enabled {
            ui.indent("cutbear_fx_glow", |ui| {
                let mut size_mm = px_to_mm(glow.size, mm).max(0.1);
                if ui
                    .horizontal(|ui| {
                        ui.label("Size");
                        ui.add(
                            egui::DragValue::new(&mut size_mm)
                                .range(0.1..=25.0)
                                .speed(0.05)
                                .max_decimals(1)
                                .suffix(" mm"),
                        )
                        .on_hover_text("How far the glow reaches")
                        .changed()
                    })
                    .inner
                {
                    glow.size = mm_to_px(size_mm, mm);
                    glow_changed = true;
                }
            });
        }
        if glow_changed {
            glow.color = style_bytes(glow_color);
            self.fx.outer_glow = glow;
            changed = true;
        }
        if self.fx.has_any_effect() {
            ui.label(
                RichText::new(
                    "Stroke and shadow cut too: the stroke widens the cut outline and the shadow adds an offset one. Glow stays on the canvas.",
                )
                .small()
                .color(look::muted(ui)),
            );
        }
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
            layer.bold = self.bold;
            layer.italic = self.italic;
            layer.line_height = self.line_height.clamp(0.5, 4.0);
            layer.align = self.align;
            layer.warp = if self.warp_bend.abs() <= 0.005 {
                TextWarp::None
            } else {
                TextWarp::Arc {
                    bend: self.warp_bend.clamp(-1.0, 1.0),
                }
            };
            layer.color = self.type_color;
            layer.rotation = self.type_rotation.to_radians();
            layer.box_width = self.type_wrap_mm.map(|width| mm_to_px(width, mm).max(8.0));
            layer.box_height = self.type_box_mm.map(|height| mm_to_px(height, mm).max(8.0));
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
            && after.bold == before.bold
            && after.italic == before.italic
            && after.line_height == before.line_height
            && after.align == before.align
            && warp_bend(after.warp) == warp_bend(before.warp)
            && after.color == before.color
            && (after.rotation - before.rotation).abs() <= 1.0e-6
            && after.box_width == before.box_width
            && after.box_height == before.box_height
        {
            return;
        }
        if let Some(layer) = doc.layer_mut(id) {
            layer.kind = LayerKind::Text(before);
        }
        doc.update_text_layer(id, "Edit Type", |text| *text = after);
    }

    /// Applies the effects to the bound type layer without recording history,
    /// so a drag previews live and commits once on release.
    fn apply_fx(&mut self, doc: &mut CanvasDoc, id: LayerId) {
        if self.fx_before.is_none() {
            self.fx_before = doc.layer(id).map(|layer| layer.styles);
        }
        if let Some(layer) = doc.layer_mut(id) {
            layer.styles = self.fx;
        }
    }

    /// Records an effect edit as one history step by putting the layer back the
    /// way it was and letting the engine set the new styles, so undo returns
    /// to the style before the edit rather than its last frame.
    fn commit_fx(&mut self, doc: &mut CanvasDoc) {
        let Some(before) = self.fx_before.take() else {
            return;
        };
        let Some(id) = self.bound else {
            return;
        };
        let Some(after) = doc.layer(id).map(|layer| layer.styles) else {
            return;
        };
        if after == before {
            return;
        }
        if let Some(layer) = doc.layer_mut(id) {
            layer.styles = before;
        }
        doc.set_layer_styles(id, after);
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

/// A small painted sample of a brush tip, ported from ImageBear's preset
/// picker. The same preview sits in the options bar and in every library row,
/// so a preset can be recognised by its edge and texture, not only its name.
fn draw_brush_preview(
    painter: &egui::Painter,
    rect: egui::Rect,
    settings: BrushSettings,
    color: Color32,
) {
    let radius =
        (rect.width().min(rect.height()) * 0.38).clamp(2.0, rect.width().min(rect.height()) * 0.42);
    let center = rect.center();
    let roundness = settings.roundness.clamp(0.15, 1.0);
    let angle = settings.angle_deg.to_radians();
    let (sa, ca) = angle.sin_cos();
    let soft = 1.0 - settings.hardness.clamp(0.0, 1.0);
    let rings = if soft > 0.15 && settings.tip_shape == BrushTipShape::Round {
        3
    } else {
        1
    };

    match settings.tip_shape {
        BrushTipShape::Square => {
            let hw = radius * 0.85;
            let hh = hw * roundness;
            let corners = [(-hw, -hh), (hw, -hh), (hw, hh), (-hw, hh)];
            let points: Vec<Pos2> = corners
                .into_iter()
                .map(|(x, y)| pos2(center.x + x * ca - y * sa, center.y + x * sa + y * ca))
                .collect();
            painter.add(Shape::convex_polygon(points, color, Stroke::NONE));
        }
        BrushTipShape::Spatter => {
            for (ox, oy, sr) in [
                (-0.45, -0.25, 0.28),
                (0.30, -0.45, 0.24),
                (0.05, 0.05, 0.34),
                (-0.30, 0.45, 0.22),
                (0.50, 0.32, 0.26),
            ] {
                painter.circle_filled(
                    pos2(center.x + ox * radius, center.y + oy * radius),
                    (radius * sr).max(1.2),
                    color,
                );
            }
        }
        BrushTipShape::Chalk | BrushTipShape::Charcoal => {
            let fill = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 190);
            painter.circle_filled(center, radius * 0.82, fill);
            for (sx, sy) in [(-0.4, -0.3), (0.35, -0.2), (-0.15, 0.4), (0.4, 0.35)] {
                painter.circle_filled(
                    pos2(center.x + sx * radius, center.y + sy * radius),
                    (radius * 0.2).max(1.0),
                    Color32::from_rgba_unmultiplied(20, 20, 20, 140),
                );
            }
        }
        BrushTipShape::WetEdge => {
            let inner = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 110);
            painter.circle_filled(center, radius, inner);
            painter.circle_stroke(center, radius * 0.88, Stroke::new(1.5, color));
        }
        BrushTipShape::Round => {
            for ring in (0..rings).rev() {
                let fraction = (ring + 1) as f32 / rings as f32;
                let ring_radius = radius * (1.0 - (rings - 1 - ring) as f32 * 0.22);
                let alpha = if rings == 1 {
                    245
                } else {
                    (230.0 * (1.0 - fraction * 0.55 * soft)) as u8
                };
                let fill = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), alpha);
                if (roundness - 1.0).abs() < 0.05 {
                    painter.circle_filled(center, ring_radius, fill);
                } else {
                    let steps = 16;
                    let points: Vec<Pos2> = (0..steps)
                        .map(|index| {
                            let theta = (index as f32 / steps as f32) * std::f32::consts::TAU;
                            let local_x = theta.cos() * ring_radius;
                            let local_y = theta.sin() * ring_radius * roundness;
                            pos2(
                                center.x + local_x * ca - local_y * sa,
                                center.y + local_x * sa + local_y * ca,
                            )
                        })
                        .collect();
                    painter.add(Shape::convex_polygon(points, fill, Stroke::NONE));
                }
            }
        }
    }
}

/// The named brush presets from the engine. Choosing one replaces the full
/// brush configuration, including tip shape and spacing, so the options bar
/// and inspector never disagree about what "Hard Round" means.
fn brush_preset_combo(ui: &mut egui::Ui, selected: &mut usize, brush: &mut BrushSettings) {
    if BUILTIN_BRUSH_PRESETS.is_empty() {
        return;
    }
    let current = BUILTIN_BRUSH_PRESETS
        .get(*selected)
        .map_or("Custom", |preset| preset.name);
    let (preview, _) = ui.allocate_exact_size(vec2(26.0, 24.0), egui::Sense::hover());
    ui.painter().rect_filled(
        preview,
        egui::CornerRadius::same(2),
        Color32::from_rgb(38, 38, 38),
    );
    ui.painter().rect_stroke(
        preview,
        egui::CornerRadius::same(2),
        Stroke::new(1.0, look::border(ui)),
        egui::StrokeKind::Inside,
    );
    draw_brush_preview(ui.painter(), preview.shrink(2.0), *brush, look::text(ui));
    ui.menu_button(format!("{current} ({:.0} px) ▾", brush.diameter), |ui| {
        ui.set_width(300.0);
        ui.strong("Brush Presets");
        ui.separator();
        egui::ScrollArea::vertical()
            .id_salt("cutbear_brush_preset_scroll")
            .max_height(300.0)
            .show(ui, |ui| {
                let mut category = "";
                for (index, preset) in BUILTIN_BRUSH_PRESETS.iter().enumerate() {
                    if preset.category != category {
                        category = preset.category;
                        ui.add_space(2.0);
                        ui.label(RichText::new(category).small().color(look::muted(ui)));
                    }
                    if brush_preset_row(ui, preset, *selected == index) {
                        *selected = index;
                        *brush = preset.settings;
                        ui.close();
                    }
                }
            });
        ui.separator();
        let mut diameter = brush.diameter;
        if ui
            .add(
                egui::Slider::new(&mut diameter, 1.0..=5000.0)
                    .logarithmic(true)
                    .suffix(" px")
                    .text("Size"),
            )
            .changed()
        {
            brush.diameter = diameter;
            *selected = BUILTIN_BRUSH_PRESETS.len();
        }
        let mut hardness = brush.hardness * 100.0;
        if ui
            .add(
                egui::Slider::new(&mut hardness, 0.0..=100.0)
                    .fixed_decimals(0)
                    .suffix("%")
                    .text("Hardness"),
            )
            .changed()
        {
            brush.hardness = hardness / 100.0;
            *selected = BUILTIN_BRUSH_PRESETS.len();
        }
    });
}

/// One preview row shared by the options-bar picker and the dock library.
fn brush_preset_row(ui: &mut egui::Ui, preset: &BrushPreset, selected: bool) -> bool {
    let (rect, response) = ui.allocate_exact_size(
        vec2(ui.available_width().max(80.0), 28.0),
        egui::Sense::click(),
    );
    let painter = ui.painter_at(rect);
    painter.rect_filled(
        rect,
        egui::CornerRadius::same(3),
        if selected {
            look::well_bg(ui)
        } else if response.hovered() {
            look::bar_bg(ui)
        } else {
            Color32::TRANSPARENT
        },
    );
    if selected {
        painter.rect_stroke(
            rect,
            egui::CornerRadius::same(3),
            Stroke::new(1.0, look::accent(ui).gamma_multiply(0.6)),
            egui::StrokeKind::Inside,
        );
        painter.rect_filled(
            egui::Rect::from_min_max(rect.min, pos2(rect.min.x + 2.0, rect.max.y)),
            egui::CornerRadius::ZERO,
            look::accent(ui),
        );
    }
    let preview = egui::Rect::from_min_size(rect.min + vec2(3.0, 2.0), vec2(28.0, 24.0));
    painter.rect_filled(
        preview,
        egui::CornerRadius::same(2),
        Color32::from_rgb(38, 38, 38),
    );
    painter.rect_stroke(
        preview,
        egui::CornerRadius::same(2),
        Stroke::new(1.0, look::border(ui)),
        egui::StrokeKind::Inside,
    );
    draw_brush_preview(
        &painter,
        preview.shrink(2.0),
        preset.settings,
        look::text(ui),
    );
    painter.text(
        pos2(rect.min.x + 38.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        preset.name,
        egui::FontId::proportional(12.0),
        look::text(ui),
    );
    painter.text(
        pos2(rect.max.x - 5.0, rect.center().y),
        egui::Align2::RIGHT_CENTER,
        format!("{:.0}px", preset.settings.diameter),
        egui::FontId::proportional(9.5),
        look::muted(ui),
    );
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response
        .on_hover_text(format!(
            "{} · {} px · {}% hardness · {} flow{}",
            preset.category,
            preset.settings.diameter.round(),
            (preset.settings.hardness * 100.0).round(),
            (preset.settings.flow * 100.0).round(),
            if preset.settings.scatter > 0.0 {
                format!(" · {:.0}% scatter", preset.settings.scatter * 100.0)
            } else {
                String::new()
            }
        ))
        .clicked()
}

/// A percentage control backed by a `0.0..=1.0` engine value, with its own
/// display range so brush spacing can run to 400%.
fn percent_drag(
    ui: &mut egui::Ui,
    label: &str,
    value: &mut f32,
    min_percent: f32,
    max_percent: f32,
) -> egui::Response {
    ui.label(label);
    let mut percent = (*value * 100.0).clamp(min_percent, max_percent);
    let response = ui.add(
        egui::DragValue::new(&mut percent)
            .range(min_percent..=max_percent)
            .speed(1.0)
            .max_decimals(0)
            .suffix(" %"),
    );
    if response.changed() {
        *value = (percent / 100.0).clamp(min_percent / 100.0, max_percent / 100.0);
    }
    response
}

fn percent_slider(
    ui: &mut egui::Ui,
    label: &str,
    value: &mut f32,
    min_percent: f32,
    max_percent: f32,
) -> egui::Response {
    let mut percent = (*value * 100.0).clamp(min_percent, max_percent);
    let response = ui.add(
        egui::Slider::new(&mut percent, min_percent..=max_percent)
            .max_decimals(0)
            .suffix(" %")
            .text(label),
    );
    if response.changed() {
        *value = (percent / 100.0).clamp(min_percent / 100.0, max_percent / 100.0);
    }
    response
}

fn style_color(bytes: [u8; 4]) -> ColorRgba8 {
    ColorRgba8::from_array(bytes)
}

fn style_bytes(color: ColorRgba8) -> [u8; 4] {
    color.to_array()
}

fn paint_color_button(ui: &mut egui::Ui, color: &mut ColorRgba8) -> egui::Response {
    let mut rgba = color.to_array();
    let response = ui.color_edit_button_srgba_unmultiplied(&mut rgba);
    if response.changed() {
        *color = ColorRgba8::from_array(rgba);
    }
    response
}

/// A small eye toggle for a layer row: filled pupil when visible, slash when
/// hidden. A bare checkbox reads as "selected", not "visible".
fn visibility_button(ui: &mut egui::Ui, visible: bool) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::click());
    let painter = ui.painter();
    let center = rect.center();
    let color = if visible {
        look::text(ui)
    } else {
        look::muted(ui).gamma_multiply(0.5)
    };
    let stroke = egui::Stroke::new(1.3, color);
    let half_width = 6.0;
    let height = 3.6;
    let mut top = Vec::with_capacity(9);
    let mut bottom = Vec::with_capacity(9);
    for step in 0..=8 {
        let t = step as f32 / 8.0;
        let x = -half_width + 2.0 * half_width * t;
        let y = height * (std::f32::consts::PI * t).sin();
        top.push(center + egui::vec2(x, -y));
        bottom.push(center + egui::vec2(x, y));
    }
    painter.add(egui::Shape::line(top, stroke));
    painter.add(egui::Shape::line(bottom, stroke));
    if visible {
        painter.circle_filled(center, 1.8, color);
    } else {
        painter.line_segment(
            [
                center + egui::vec2(-6.0, 6.0),
                center + egui::vec2(6.0, -6.0),
            ],
            egui::Stroke::new(1.4, color),
        );
    }
    response.on_hover_text(if visible {
        "Hide this layer"
    } else {
        "Show this layer"
    })
}

fn blend_mode_combo(ui: &mut egui::Ui, mode: &mut BlendMode, id: &str) {
    egui::ComboBox::from_id_salt(id)
        .width(118.0)
        .selected_text(mode.display_name())
        .show_ui(ui, |ui| {
            for candidate in BlendMode::ALL {
                ui.selectable_value(mode, candidate, candidate.display_name());
            }
        });
}

fn tip_shape_combo(ui: &mut egui::Ui, shape: &mut BrushTipShape) {
    egui::ComboBox::from_id_salt("cutbear_brush_tip")
        .width(108.0)
        .selected_text(shape.label())
        .show_ui(ui, |ui| {
            for candidate in BrushTipShape::ALL {
                ui.selectable_value(shape, candidate, candidate.label());
            }
        });
}

fn sample_size_combo(ui: &mut egui::Ui, sample: &mut EyedropperSampleSize, id: &str) {
    egui::ComboBox::from_id_salt(id)
        .width(150.0)
        .selected_text(sample.label())
        .show_ui(ui, |ui| {
            for candidate in [
                EyedropperSampleSize::Point1x1,
                EyedropperSampleSize::Avg3x3,
                EyedropperSampleSize::Avg5x5,
            ] {
                ui.selectable_value(sample, candidate, candidate.label());
            }
        });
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
/// One row of the Design layer list.
#[derive(Debug)]
struct LayerRow {
    id: LayerId,
    name: String,
    kind: &'static str,
    /// Editable path count for a path layer, shown beside the name.
    path_count: Option<usize>,
    depth: usize,
    visible: bool,
    /// The layer's solid fill, shown as a swatch so two traced colours are
    /// told apart even when their names are similar.
    color: Option<ColorRgba8>,
}

/// The fill a layer is painted with, when it has one solid colour.
fn layer_fill_colour(kind: &LayerKind) -> Option<ColorRgba8> {
    match kind {
        LayerKind::Vector(vector) => match &vector.content {
            VectorContent::Path {
                fill: VectorFill::Solid(color),
                ..
            } => Some(*color),
            _ => None,
        },
        LayerKind::Text(text) => Some(text.color),
        _ => None,
    }
}

/// Keeps the start and end of a layer name, so `Traced Background #050505`
/// still shows its colour in a narrow panel.
pub(crate) fn short_layer_name(name: &str) -> String {
    let count = name.chars().count();
    if count <= 18 {
        return name.to_string();
    }
    let head: String = name.chars().take(10).collect();
    let tail: String = name.chars().skip(count - 7).collect();
    format!("{head}…{tail}")
}

fn collect_layer_rows(layers: &[Layer], depth: usize, out: &mut Vec<LayerRow>) {
    // The document stack is bottom-to-top; the panel shows the top layer first,
    // as every layer-based editor does.
    for layer in layers.iter().rev() {
        out.push(LayerRow {
            id: layer.id,
            name: layer.name.clone(),
            kind: layer_kind_label(&layer.kind),
            path_count: match &layer.kind {
                LayerKind::Vector(vector) => match &vector.content {
                    VectorContent::Path { path, .. } => Some(path.subpaths.len()),
                    VectorContent::Svg { .. } => None,
                },
                _ => None,
            },
            depth,
            visible: layer.visible,
            color: layer_fill_colour(&layer.kind),
        });
        if let LayerKind::Group(group) = &layer.kind {
            collect_layer_rows(&group.children, depth + 1, out);
        }
    }
}

fn layer_kind_label(kind: &LayerKind) -> &'static str {
    match kind {
        LayerKind::Raster(_) => "image",
        LayerKind::Vector(vector) => match &vector.content {
            VectorContent::Svg { .. } => "SVG",
            VectorContent::Path { .. } => "paths",
        },
        LayerKind::Text(_) => "type",
        LayerKind::SmartObject(_) => "smart object",
        LayerKind::Group(_) => "group",
        _ => "layer",
    }
}

/// Shifts a layer by millimetres on the document. Vectors and type keep the
/// exact fraction of a pixel; an image moves by whole pixels. Each kind is one
/// undo step, so the move counts as an unsaved change and is never lost.
fn move_layer(doc: &mut CanvasDoc, id: LayerId, x_mm: f32, y_mm: f32) -> Result<(), String> {
    let mm = mm_per_px(doc);
    // `mm_to_px` clamps to a distance for offsets; a move needs the sign.
    let dx = x_mm / mm.max(f32::MIN_POSITIVE);
    let dy = y_mm / mm.max(f32::MIN_POSITIVE);
    let Some(layer) = doc.layer(id) else {
        return Err("The active layer disappeared".to_string());
    };
    let name = layer.name.clone();
    let is_raster = layer.is_raster();
    let is_vector = layer.is_vector();
    let is_text = layer.is_text();
    let moved = if is_vector {
        doc.update_vector_layer(id, format!("Move Layer ({name})"), |vector| {
            vector.transform.tx += dx;
            vector.transform.ty += dy;
        })
    } else if is_text {
        doc.update_text_layer(id, format!("Move Layer ({name})"), |text| {
            text.pos[0] += dx;
            text.pos[1] += dy;
        })
    } else {
        doc.nudge_layer(id, dx.round() as i32, dy.round() as i32)
    };
    if moved {
        // A pixel marquee describes document coordinates. Moving the image
        // under it would leave every later adjustment on the wrong pixels.
        if is_raster {
            doc.selection.clear();
        }
        Ok(())
    } else {
        Err("This layer cannot be moved".to_string())
    }
}

/// Mirrors an image layer and clears the document selection, which describes
/// the old pixel positions.
fn flip_image_layer(doc: &mut CanvasDoc, id: LayerId, horizontal: bool) -> bool {
    let flipped = doc.flip_layer(id, horizontal);
    if flipped {
        doc.selection.clear();
    }
    flipped
}

/// Scales a layer about the document centre, so its edit stays on the sheet
/// and the operator does not have to find the layer's own origin. Vectors keep
/// their editable transform; image pixels are resampled through the engine's
/// free transform so a photo or scan can be sized like any other object.
fn scale_layer(doc: &mut CanvasDoc, id: LayerId, percent: f32) -> Result<(), String> {
    if !percent.is_finite() || percent <= 0.0 {
        return Err("Scale must be greater than zero".to_string());
    }
    let scale = percent / 100.0;
    if (scale - 1.0).abs() <= 1.0e-4 {
        return Err("Scale is already 100%; enter a different percentage".to_string());
    }
    let (cx, cy) = (doc.width as f32 * 0.5, doc.height as f32 * 0.5);
    let about = Affine2D {
        sx: scale,
        ky: 0.0,
        kx: 0.0,
        sy: scale,
        tx: cx * (1.0 - scale),
        ty: cy * (1.0 - scale),
    };
    let Some(layer) = doc.layer(id) else {
        return Err("The active layer disappeared".to_string());
    };
    if matches!(layer.kind, LayerKind::Raster(_)) {
        let Some(bounds) = layer.as_raster().and_then(raster_non_empty_bounds) else {
            return Err("This image has no pixels to scale".to_string());
        };
        let mut quad = FreeTransformQuad::from_rect(bounds);
        for corner in &mut quad.corners {
            corner[0] = cx + (corner[0] - cx) * scale;
            corner[1] = cy + (corner[1] - cy) * scale;
        }
        if !doc.apply_free_transform(id, bounds, quad, ResampleFilter::Bicubic) {
            return Err("The image could not be resampled".to_string());
        }
        // The pixels moved out from under a document-space selection. Clearing
        // it avoids the next adjustment sampling a region that no longer
        // matches what the operator sees as selected.
        doc.selection.clear();
        return Ok(());
    }
    if !matches!(layer.kind, LayerKind::Vector(_)) {
        return Err(
            "Only vector and image layers scale; convert type to outlines first".to_string(),
        );
    }
    let name = layer.name.clone();
    if !doc.update_vector_layer(id, format!("Scale Layer ({name})"), |vector| {
        vector.transform = compose_affine(vector.transform, about);
    }) {
        return Err("The active layer disappeared".to_string());
    }
    Ok(())
}

/// Rotates a vector or image layer about the document centre.
fn rotate_layer(doc: &mut CanvasDoc, id: LayerId, degrees: f32) -> Result<(), String> {
    if !degrees.is_finite() {
        return Err("Rotation must be a number".to_string());
    }
    let turns = degrees.rem_euclid(360.0);
    if turns <= 1.0e-4 || (360.0 - turns) <= 1.0e-4 {
        return Err("Rotation is 0°; enter a different angle".to_string());
    }
    let (sin, cos) = degrees.to_radians().sin_cos();
    let (cx, cy) = (doc.width as f32 * 0.5, doc.height as f32 * 0.5);
    let about = Affine2D {
        sx: cos,
        ky: sin,
        kx: -sin,
        sy: cos,
        tx: cx - cos * cx + sin * cy,
        ty: cy - sin * cx - cos * cy,
    };
    let Some(layer) = doc.layer(id) else {
        return Err("The active layer disappeared".to_string());
    };
    if matches!(layer.kind, LayerKind::Raster(_)) {
        let Some(bounds) = layer.as_raster().and_then(raster_non_empty_bounds) else {
            return Err("This image has no pixels to rotate".to_string());
        };
        let mut quad = FreeTransformQuad::from_rect(bounds);
        for corner in &mut quad.corners {
            let rx = corner[0] - cx;
            let ry = corner[1] - cy;
            corner[0] = cx + rx * cos - ry * sin;
            corner[1] = cy + rx * sin + ry * cos;
        }
        if !doc.apply_free_transform(id, bounds, quad, ResampleFilter::Bicubic) {
            return Err("The image could not be resampled".to_string());
        }
        doc.selection.clear();
        return Ok(());
    }
    if !matches!(layer.kind, LayerKind::Vector(_)) {
        return Err(
            "Only vector and image layers rotate; convert type to outlines first".to_string(),
        );
    }
    let name = layer.name.clone();
    if !doc.update_vector_layer(id, format!("Rotate Layer ({name})"), |vector| {
        vector.transform = compose_affine(vector.transform, about);
    }) {
        return Err("The active layer disappeared".to_string());
    }
    Ok(())
}

/// Edits every target and records the whole edit as one undo step, so an
/// all-layers transform cannot leave half a logo moved or scaled after Ctrl+Z.
/// `edit` returns whether it changed the layer it was given.
fn edit_layers<F>(doc: &mut CanvasDoc, targets: &[LayerId], label: &str, mut edit: F) -> usize
where
    F: FnMut(&mut Layer) -> bool,
{
    let before_layers = doc.layers.clone();
    let before_active = doc.active_layer_id;
    let before_target = doc.paint_target;
    let (width, height) = (doc.width, doc.height);
    let mut changed = 0usize;
    for id in targets {
        let Some(layer) = doc.layer_mut(*id) else {
            continue;
        };
        if !edit(layer) {
            continue;
        }
        if let Some(vector) = layer.as_vector_mut() {
            vector.rasterize(width, height);
        }
        if let Some(text) = layer.as_text_mut() {
            text.rasterize(width, height);
        }
        changed += 1;
    }
    if changed > 0 {
        doc.dirty.mark_full();
        doc.history.push(HistoryEntry {
            label: label.to_string(),
            action: HistoryAction::TreeSnapshot {
                before_layers,
                before_active,
                before_target,
                after_layers: doc.layers.clone(),
                after_active: doc.active_layer_id,
                after_target: doc.paint_target,
            },
            dirty_rect: PixelRect::new(0, 0, width, height),
        });
    }
    changed
}

/// Moves several layers by exact document distances in one undo step. Type and
/// vectors keep their place; an image has no sub-pixel transform, so it is
/// moved on its own instead.
fn move_layers(
    doc: &mut CanvasDoc,
    targets: &[LayerId],
    x_mm: f32,
    y_mm: f32,
) -> Result<usize, String> {
    let mm = mm_per_px(doc);
    let dx = x_mm / mm.max(f32::MIN_POSITIVE);
    let dy = y_mm / mm.max(f32::MIN_POSITIVE);
    let moved = edit_layers(doc, targets, "Move Layers", |layer| {
        if let Some(vector) = layer.as_vector_mut() {
            vector.transform.tx += dx;
            vector.transform.ty += dy;
            true
        } else if let Some(text) = layer.as_text_mut() {
            text.pos[0] += dx;
            text.pos[1] += dy;
            true
        } else {
            false
        }
    });
    if moved == 0 {
        Err("Images move on their own; select one image to move it by pixels".to_string())
    } else {
        Ok(moved)
    }
}

/// Scales every vector target about the document centre in one undo step.
fn scale_layers(doc: &mut CanvasDoc, targets: &[LayerId], percent: f32) -> Result<usize, String> {
    if !percent.is_finite() || percent <= 0.0 {
        return Err("Scale must be greater than zero".to_string());
    }
    let scale = percent / 100.0;
    if (scale - 1.0).abs() <= 1.0e-4 {
        return Err("Scale is already 100%; enter a different percentage".to_string());
    }
    let (cx, cy) = (doc.width as f32 * 0.5, doc.height as f32 * 0.5);
    let about = Affine2D {
        sx: scale,
        ky: 0.0,
        kx: 0.0,
        sy: scale,
        tx: cx * (1.0 - scale),
        ty: cy * (1.0 - scale),
    };
    let scaled = edit_layers(doc, targets, "Scale Layers", |layer| {
        let Some(vector) = layer.as_vector_mut() else {
            return false;
        };
        vector.transform = compose_affine(vector.transform, about);
        true
    });
    if scaled == 0 {
        Err("Only vector layers scale; convert type to outlines first".to_string())
    } else {
        Ok(scaled)
    }
}

/// Rotates every vector target about the document centre in one undo step.
fn rotate_layers(doc: &mut CanvasDoc, targets: &[LayerId], degrees: f32) -> Result<usize, String> {
    if !degrees.is_finite() {
        return Err("Rotation must be a number".to_string());
    }
    let turns = degrees.rem_euclid(360.0);
    if turns <= 1.0e-4 || (360.0 - turns) <= 1.0e-4 {
        return Err("Rotation is 0°; enter a different angle".to_string());
    }
    let (sin, cos) = degrees.to_radians().sin_cos();
    let (cx, cy) = (doc.width as f32 * 0.5, doc.height as f32 * 0.5);
    let about = Affine2D {
        sx: cos,
        ky: sin,
        kx: -sin,
        sy: cos,
        tx: cx - cos * cx + sin * cy,
        ty: cy - sin * cx - cos * cy,
    };
    let rotated = edit_layers(doc, targets, "Rotate Layers", |layer| {
        let Some(vector) = layer.as_vector_mut() else {
            return false;
        };
        vector.transform = compose_affine(vector.transform, about);
        true
    });
    if rotated == 0 {
        Err("Only vector layers rotate; convert type to outlines first".to_string())
    } else {
        Ok(rotated)
    }
}

/// Names what an all-layers edit changed, without claiming layers it skipped.
fn layer_subject(name: &str, changed: usize, total: usize) -> String {
    if total == 1 {
        name.to_string()
    } else if changed == total {
        format!("{changed} layers")
    } else {
        format!("{changed} of {total} layers")
    }
}

/// The layers a Transform control acts on: every visible top-level layer when
/// the operator asked for all, or the active one.
fn transform_targets(doc: &CanvasDoc, all_layers: bool) -> Vec<LayerId> {
    if all_layers {
        doc.layers
            .iter()
            .filter(|layer| layer.visible && !doc.is_background_locked(layer.id))
            .map(|layer| layer.id)
            .collect()
    } else {
        vec![doc.active_layer_id]
    }
}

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

#[derive(Clone, Debug)]
struct TextSpec {
    words: String,
    font_family: String,
    size_mm: f32,
    tracking_mm: f32,
    bold: bool,
    italic: bool,
    line_height: f32,
    align: TextAlign,
    warp_bend: f32,
    color: ColorRgba8,
    rotation_deg: f32,
    wrap_mm: Option<f32>,
    box_h_mm: Option<f32>,
}

/// The same angle folded into `-180..=180`, so a stored rotation reads as the
/// shortest turn when it is shown in the panel.
fn normalise_degrees(degrees: f32) -> f32 {
    if !degrees.is_finite() {
        return 0.0;
    }
    let turns = degrees.rem_euclid(360.0);
    if turns > 180.0 { turns - 360.0 } else { turns }
}

fn text_warp(bend: f32) -> TextWarp {
    if bend.abs() <= 0.005 {
        TextWarp::None
    } else {
        TextWarp::Arc {
            bend: bend.clamp(-1.0, 1.0),
        }
    }
}

fn warp_bend(warp: TextWarp) -> f32 {
    match warp {
        TextWarp::None => 0.0,
        TextWarp::Arc { bend } => bend.clamp(-1.0, 1.0),
    }
}

/// Adds a live text layer with the chosen style. `pos` is a point on the
/// sheet; `None` centres the first line across the project, which is what the
/// Type panel's Add button does.
fn add_text_layer(
    doc: &mut CanvasDoc,
    spec: &TextSpec,
    pos: Option<[f32; 2]>,
) -> Result<LayerId, String> {
    let words = spec.words.trim();
    if words.is_empty() {
        return Err("Type the words to cut first".to_string());
    }
    let mm = mm_per_px(doc);
    let size = mm_to_px(spec.size_mm, mm).clamp(4.0, 512.0);
    let tracking = mm_to_px(spec.tracking_mm, mm);
    let margin = mm_to_px(TEXT_MARGIN_MM, mm);
    let (width, height) = (doc.width, doc.height);
    if width == 0 || height == 0 {
        return Err("The project has no drawable area".to_string());
    }
    let at = pos.unwrap_or([margin, margin]);
    let mut layer = TextLayer::new(words, at, spec.color, width, height);
    layer.font_family = if spec.font_family.trim().is_empty() {
        "Sans-Serif".to_string()
    } else {
        spec.font_family.clone()
    };
    layer.font_size = size;
    layer.tracking = tracking;
    layer.bold = spec.bold;
    layer.italic = spec.italic;
    layer.line_height = spec.line_height.clamp(0.5, 4.0);
    layer.align = spec.align;
    layer.warp = text_warp(spec.warp_bend);
    layer.color = spec.color;
    layer.rotation = spec.rotation_deg.to_radians();
    layer.box_width = spec.wrap_mm.map(|wrap| mm_to_px(wrap, mm).max(8.0));
    layer.box_height = spec.box_h_mm.map(|height| mm_to_px(height, mm).max(8.0));
    layer.rasterize(width, height);
    if pos.is_none() {
        layer.pos[0] = ((width as f32 - layer.bounds[2]) * 0.5).max(0.0);
        layer.rasterize(width, height);
    }
    let name: String = words.chars().take(MAX_NAME_CHARS).collect();
    Ok(doc.add_text_layer(format!("Type: {name}"), layer))
}

/// Adds a filled rectangle or ellipse from two opposite drag corners.
pub(crate) fn add_shape_layer(
    doc: &mut CanvasDoc,
    start: [f32; 2],
    end: [f32; 2],
    ellipse: bool,
    color: ColorRgba8,
) -> Result<LayerId, String> {
    let x = start[0].min(end[0]);
    let y = start[1].min(end[1]);
    let w = (end[0] - start[0]).abs();
    let h = (end[1] - start[1]).abs();
    if w < 0.5 || h < 0.5 {
        return Err("Drag a larger shape".to_string());
    }
    let path = if ellipse {
        VectorPath::ellipse(x + w * 0.5, y + h * 0.5, w * 0.5, h * 0.5)
    } else {
        VectorPath::rectangle(x, y, w, h, 0.0)
    };
    let name = if ellipse { "Ellipse" } else { "Rectangle" };
    Ok(doc.add_vector_layer(
        name,
        VectorContent::Path {
            path,
            fill: VectorFill::Solid(color),
            stroke: None,
        },
        Affine2D::IDENTITY,
    ))
}

/// Adds the path the Pen tool built. A closed path is filled and cut as a
/// shape; an open path stays stroked so a line or fold rule still cuts.
pub(crate) fn add_pen_layer(
    doc: &mut CanvasDoc,
    points: &[[f32; 2]],
    closed: bool,
    color: ColorRgba8,
) -> Result<LayerId, String> {
    if points.len() < 2 || (closed && points.len() < 3) {
        return Err("Add another point before finishing the path".to_string());
    }
    let mm = mm_per_px(doc);
    let width = mm_to_px(0.5, mm).max(1.0);
    let anchors: Vec<AnchorPoint> = points
        .iter()
        .map(|point| AnchorPoint::corner(point[0], point[1]))
        .collect();
    let path = VectorPath {
        subpaths: vec![VectorSubpath {
            points: anchors,
            closed,
        }],
    };
    let (fill, stroke) = if closed {
        (VectorFill::Solid(color), None)
    } else {
        (
            VectorFill::None,
            Some(VectorStroke {
                color,
                width,
                cap: StrokeCap::Round,
                join: StrokeJoin::Round,
                dash: Vec::new(),
            }),
        )
    };
    Ok(doc.add_vector_layer(
        "Pen path",
        VectorContent::Path { path, fill, stroke },
        Affine2D::IDENTITY,
    ))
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
    use editor_core::{MarqueeMode, SelectionOp, VectorPath};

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

    fn spec(words: &str, size_mm: f32, tracking_mm: f32) -> TextSpec {
        let mut design = tool(words);
        design.size_mm = size_mm;
        design.tracking_mm = tracking_mm;
        design.text_spec(words)
    }

    /// A small, colourful raster on a larger sheet, so bounds changes are
    /// visible and every adjustment has real pixels to work with.
    fn image_doc() -> (CanvasDoc, LayerId) {
        let mut doc = doc();
        let id = doc.add_raster_layer("Photo");
        let raster = doc
            .layer_mut(id)
            .and_then(|layer| layer.as_raster_mut())
            .expect("a raster layer");
        for y in 0..40 {
            for x in 0..30 {
                raster.tiles.set_pixel(
                    10 + x,
                    20 + y,
                    ColorRgba8::from_rgba((x * 8) as u8, (y * 6) as u8, 120, 255),
                );
            }
        }
        (doc, id)
    }

    #[test]
    fn adjustments_and_filters_commit_and_undo() {
        let (mut doc, id) = image_doc();
        let before = doc
            .layer(id)
            .and_then(|layer| layer.as_raster())
            .expect("the image")
            .tiles
            .get_pixel(20, 30);

        assert!(apply_adjustment_commit(&mut doc, id, &AdjustmentOp::Invert));
        let inverted = doc
            .layer(id)
            .and_then(|layer| layer.as_raster())
            .expect("the image")
            .tiles
            .get_pixel(20, 30);
        assert_eq!(inverted.r, 255 - before.r);
        assert!(doc.undo());
        let restored = doc
            .layer(id)
            .and_then(|layer| layer.as_raster())
            .expect("the image")
            .tiles
            .get_pixel(20, 30);
        assert_eq!(restored, before, "undo must restore the pixels");

        doc.layer_mut(id)
            .and_then(|layer| layer.as_raster_mut())
            .expect("the image")
            .tiles
            .set_pixel(20, 30, ColorRgba8::from_rgba(255, 255, 255, 255));
        assert!(apply_filter_commit(
            &mut doc,
            id,
            FilterOp::GaussianBlur { radius: 3.0 }
        ));
        let blurred = doc
            .layer(id)
            .and_then(|layer| layer.as_raster())
            .expect("the image")
            .tiles
            .get_pixel(20, 30);
        assert_ne!(
            blurred,
            ColorRgba8::from_rgba(255, 255, 255, 255),
            "a blur must change the pixels"
        );
        assert!(doc.undo());
    }

    fn large_image_doc(width: u32, height: u32) -> (CanvasDoc, LayerId) {
        let mut doc = CanvasDoc::new_blank("Large", width, height, None);
        let id = doc.add_raster_layer("Photo");
        doc.layer_mut(id)
            .and_then(|layer| layer.as_raster_mut())
            .expect("a raster layer")
            .tiles
            .fill_rect(
                PixelRect::new(0, 0, width, height),
                ColorRgba8::from_rgba(80, 120, 160, 255),
            );
        doc.active_layer_id = id;
        (doc, id)
    }

    fn preview_pixel(design: &DesignTools, id: LayerId, x: i32, y: i32) -> ColorRgba8 {
        design
            .image_preview_document()
            .expect("a live preview")
            .layer(id)
            .and_then(|layer| layer.as_raster())
            .expect("the preview image")
            .tiles
            .get_pixel(x, y)
    }

    fn image_pixel(doc: &CanvasDoc, id: LayerId, x: i32, y: i32) -> ColorRgba8 {
        doc.layer(id)
            .and_then(|layer| layer.as_raster())
            .expect("the image")
            .tiles
            .get_pixel(x, y)
    }

    #[test]
    fn adjustment_preview_does_not_touch_pixels_or_history() {
        let (doc, id) = image_doc();
        let before = image_pixel(&doc, id, 20, 30);
        let revision = doc.history.revision();
        let mut design = DesignTools::default();
        design.set_document_epoch(1);

        design.preview_image_adjustment(&doc, &AdjustmentOp::Invert);

        assert!(design.image_preview_active());
        assert_eq!(image_pixel(&doc, id, 20, 30), before);
        assert_eq!(doc.history.revision(), revision);
        assert_eq!(preview_pixel(&design, id, 20, 30).r, 255 - before.r);
        assert!(
            design
                .image_preview_document()
                .expect("a live preview")
                .history
                .entries()
                .is_empty(),
            "the preview must not clone the undo history"
        );
    }

    #[test]
    fn filter_preview_does_not_touch_pixels_or_history() {
        let (doc, id) = image_doc();
        let before = image_pixel(&doc, id, 10, 20);
        let revision = doc.history.revision();
        let mut design = DesignTools::default();
        design.set_document_epoch(1);

        design.preview_image_filter(&doc, FilterOp::GaussianBlur { radius: 4.0 });

        assert!(design.image_preview_active());
        assert_eq!(image_pixel(&doc, id, 10, 20), before);
        assert_eq!(doc.history.revision(), revision);
        assert_ne!(preview_pixel(&design, id, 10, 20), before);
    }

    #[test]
    fn a_large_full_image_preview_uses_reduced_size_without_touching_the_document() {
        let (doc, id) = large_image_doc(2400, 1200);
        let before = image_pixel(&doc, id, 1200, 600);
        let revision = doc.history.revision();
        let mut design = DesignTools::default();
        design.set_document_epoch(1);

        design.preview_image_adjustment(&doc, &AdjustmentOp::Invert);

        let preview = design.image_preview_document().expect("a live preview");
        assert_eq!((preview.width, preview.height), (1600, 800));
        assert_eq!(
            design.image_preview_bounds(),
            Some(PixelRect::new(0, 0, 1600, 800))
        );
        assert!(preview.history.entries().is_empty());
        assert_eq!(image_pixel(&doc, id, 1200, 600), before);
        assert_eq!(doc.history.revision(), revision);
        assert_eq!(preview_pixel(&design, id, 800, 400).r, 255 - before.r);
    }

    #[test]
    fn releasing_a_large_preview_settles_on_exact_full_pixels() {
        let (doc, id) = large_image_doc(2400, 1200);
        let before = image_pixel(&doc, id, 1200, 600);
        let mut design = DesignTools::default();
        design.set_document_epoch(1);

        design.preview_image_adjustment_exact(&doc, &AdjustmentOp::Invert, false);
        assert_eq!(
            design.image_preview_document().map(|preview| preview.width),
            Some(1600)
        );

        design.preview_image_adjustment_exact(&doc, &AdjustmentOp::Invert, true);

        let preview = design.image_preview_document().expect("a live preview");
        assert_eq!((preview.width, preview.height), (2400, 1200));
        assert_eq!(
            design.image_preview_bounds(),
            Some(PixelRect::new(0, 0, 2400, 1200))
        );
        assert_eq!(preview_pixel(&design, id, 1200, 600).r, 255 - before.r);
        assert!(
            !design
                .image_live_preview
                .as_ref()
                .expect("the preview")
                .proxy,
            "a released slider must settle on the exact pixels"
        );
        assert!(
            design
                .image_live_preview
                .as_ref()
                .expect("the exact preview")
                .proxy_base
                .is_some(),
            "the exact settle must keep the reduced base for the next drag"
        );
    }

    #[test]
    fn a_pointer_release_settles_an_already_shown_proxy() {
        let (doc, _id) = large_image_doc(2400, 1200);
        let mut design = DesignTools::default();
        design.set_document_epoch(1);
        design.preview_image_adjustment_exact(&doc, &AdjustmentOp::Invert, false);
        design.image_preview_dragging = true;

        let ctx = egui::Context::default();
        let input = egui::RawInput {
            time: Some(1.0),
            events: vec![egui::Event::PointerButton {
                pos: egui::pos2(10.0, 10.0),
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        };
        ctx.begin_pass(input);
        let ui = egui::Ui::new(
            ctx.clone(),
            egui::Id::unique("preview release"),
            egui::UiBuilder::new().max_rect(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(300.0, 200.0),
            )),
        );
        design.flush_image_preview(&ui, &doc);
        let mut output = ctx.end_pass();
        output.textures_delta.clear();

        assert_eq!(
            design.image_preview_document().map(|preview| preview.width),
            Some(2400),
            "lifting the pointer must replace the proxy with exact pixels"
        );
        assert!(!design.image_preview_dragging);
    }

    #[test]
    fn a_large_marquee_scales_the_selection_onto_the_proxy() {
        let (mut doc, id) = large_image_doc(2400, 1200);
        let before = image_pixel(&doc, id, 1200, 600);
        doc.apply_marquee(
            MarqueeMode::Rectangular,
            PixelRect::new(0, 0, 2000, 1000),
            SelectionOp::Replace,
        );
        assert!(selection_rectangle(&doc).is_some());
        let mut design = DesignTools::default();
        design.set_document_epoch(1);

        design.preview_image_adjustment(&doc, &AdjustmentOp::Invert);

        let preview = design.image_preview_document().expect("a live preview");
        assert_eq!((preview.width, preview.height), (1600, 800));
        assert_ne!(
            preview_pixel(&design, id, 100, 100),
            before,
            "inside the scaled marquee the adjustment applies"
        );
        assert_eq!(
            preview_pixel(&design, id, 1500, 700),
            before,
            "outside the scaled marquee the committed pixels remain"
        );
    }

    #[test]
    fn selecting_the_whole_large_image_keeps_the_preview_reduced() {
        let (mut doc, _id) = large_image_doc(2400, 1200);
        doc.select_all();
        assert!(selection_is_whole_image(&doc));
        let mut design = DesignTools::default();
        design.set_document_epoch(1);

        design.preview_image_adjustment(&doc, &AdjustmentOp::Invert);

        let preview = design.image_preview_document().expect("a live preview");
        assert_eq!((preview.width, preview.height), (1600, 800));
        assert!(
            design
                .image_live_preview
                .as_ref()
                .expect("the preview")
                .proxy,
            "a whole-sheet selection needs no per-pixel mask work"
        );
    }

    #[test]
    fn a_preview_only_allows_its_own_apply_button() {
        let (doc, _id) = large_image_doc(2400, 1200);
        let mut design = DesignTools::default();
        design.set_document_epoch(1);

        design.preview_image_adjustment(&doc, &AdjustmentOp::Invert);
        assert!(!design.image_preview_blocks(ImagePreviewKind::Adjustment));
        assert!(design.image_preview_blocks(ImagePreviewKind::Filter));

        design.clear_image_preview();
        assert!(!design.image_preview_blocks(ImagePreviewKind::Adjustment));
        assert!(!design.image_preview_blocks(ImagePreviewKind::Filter));

        design.image_preview_pending = Some(ImagePreviewKind::Filter);
        assert!(design.image_preview_active());
        assert!(
            design.image_preview_blocks(ImagePreviewKind::Filter),
            "a queued value must not be applied before the canvas shows it"
        );
        assert!(design.image_preview_blocks(ImagePreviewKind::Adjustment));
        design.clear_image_preview();
    }

    #[test]
    fn choosing_a_preset_without_sliders_schedules_a_preview() {
        let mut design = DesignTools::default();
        design.open_image_adjustment(ImageAdjustment::Invert);
        assert!(
            design.image_preview_active(),
            "Invert has no sliders but still needs a preview"
        );
        assert!(design.image_preview_blocks(ImagePreviewKind::Adjustment));
        design.clear_image_preview();

        design.open_image_filter(ImageFilter::FindEdges);
        assert!(design.image_preview_active());
        assert!(design.image_preview_blocks(ImagePreviewKind::Filter));
    }

    #[test]
    fn a_selection_preview_stays_at_full_resolution_and_respects_the_marquee() {
        let (mut doc, id) = large_image_doc(2400, 1200);
        let original = image_pixel(&doc, id, 1200, 600);
        doc.apply_marquee(
            MarqueeMode::Rectangular,
            PixelRect::new(0, 0, 100, 100),
            SelectionOp::Replace,
        );
        let mut design = DesignTools::default();
        design.set_document_epoch(1);

        design.preview_image_adjustment(&doc, &AdjustmentOp::Invert);

        let preview = design.image_preview_document().expect("a live preview");
        assert_eq!((preview.width, preview.height), (2400, 1200));
        assert_eq!(
            design.image_preview_bounds(),
            Some(PixelRect::new(0, 0, 2400, 1200))
        );
        assert_eq!(
            preview_pixel(&design, id, 1200, 600),
            original,
            "outside the marquee the committed pixels remain"
        );
        assert_ne!(
            preview_pixel(&design, id, 50, 50),
            image_pixel(&doc, id, 50, 50)
        );
    }

    #[test]
    fn spatial_filter_parameters_follow_the_preview_scale() {
        match scaled_filter_op(FilterOp::GaussianBlur { radius: 8.0 }, 0.4) {
            FilterOp::GaussianBlur { radius } => assert!((radius - 3.2).abs() < 1.0e-4),
            _ => panic!("blur stayed a blur"),
        }
        match scaled_filter_op(FilterOp::PixelateMosaic { cell_size: 8 }, 0.4) {
            FilterOp::PixelateMosaic { cell_size } => assert_eq!(cell_size, 3),
            _ => panic!("mosaic stayed a mosaic"),
        }
        match scaled_filter_op(
            FilterOp::Emboss {
                angle_deg: 135.0,
                height: 5,
                amount: 1.0,
            },
            0.4,
        ) {
            FilterOp::Emboss { height, .. } => assert_eq!(height, 2),
            _ => panic!("emboss stayed embossed"),
        }
        assert!(matches!(
            scaled_filter_op(
                FilterOp::Vignette {
                    amount: -0.5,
                    midpoint: 0.5,
                },
                0.4
            ),
            FilterOp::Vignette { amount, midpoint }
                if (amount + 0.5).abs() < 1.0e-4 && (midpoint - 0.5).abs() < 1.0e-4
        ));
    }

    #[test]
    fn preview_follows_a_selection_change() {
        let (mut doc, id) = image_doc();
        let original = image_pixel(&doc, id, 30, 35);
        let mut design = DesignTools::default();
        design.set_document_epoch(1);
        design.preview_image_adjustment(&doc, &AdjustmentOp::Invert);
        assert_eq!(preview_pixel(&design, id, 30, 35).r, 255 - original.r);

        doc.apply_marquee(
            MarqueeMode::Rectangular,
            PixelRect::new(10, 20, 5, 5),
            SelectionOp::Replace,
        );
        design.maintain_image_preview(&doc, true);

        assert!(design.image_preview_active());
        assert_eq!(
            preview_pixel(&design, id, 30, 35),
            original,
            "outside the marquee the preview keeps the committed pixels"
        );
        assert_ne!(
            preview_pixel(&design, id, 11, 21),
            image_pixel(&doc, id, 11, 21),
            "inside the marquee the preview applies the adjustment"
        );
    }

    #[test]
    fn a_committed_edit_or_page_change_cancels_the_preview() {
        let (mut doc, id) = image_doc();
        let mut design = DesignTools::default();
        design.set_document_epoch(1);
        design.preview_image_adjustment(&doc, &AdjustmentOp::Invert);
        assert!(design.image_preview_active());

        design.open_tab(InspectorTab::Layers);
        assert!(!design.image_preview_active());

        design.open_tab(InspectorTab::Image);
        design.preview_image_adjustment(&doc, &AdjustmentOp::Invert);
        assert!(design.image_preview_active());
        assert!(apply_adjustment_commit(&mut doc, id, &AdjustmentOp::Invert));
        design.maintain_image_preview(&doc, true);
        assert!(
            !design.image_preview_active(),
            "real pixels moving on invalidates the preview"
        );

        design.preview_image_adjustment(&doc, &AdjustmentOp::Invert);
        assert!(design.image_preview_active());
        assert!(apply_adjustment_commit(
            &mut doc,
            id,
            &AdjustmentOp::Threshold { level: 100 }
        ));
        doc.select_all();
        design.maintain_image_preview(&doc, true);
        assert!(
            !design.image_preview_active(),
            "a real edit followed by a selection change must not reuse stale pixels"
        );
    }

    #[test]
    fn applying_after_a_reduced_preview_uses_the_full_image_and_one_undo_step() {
        let (mut doc, id) = large_image_doc(2400, 1200);
        let before = image_pixel(&doc, id, 1200, 600);
        let revision = doc.history.revision();
        let mut design = DesignTools::default();
        design.set_document_epoch(1);
        let op = AdjustmentOp::Invert;
        design.preview_image_adjustment(&doc, &op);
        assert_eq!(
            design.image_preview_document().map(|preview| preview.width),
            Some(1600)
        );

        assert!(apply_adjustment_commit(&mut doc, id, &op));
        design.clear_image_preview();
        assert_eq!(doc.history.revision(), revision + 1);
        assert_eq!(
            image_pixel(&doc, id, 1200, 600).r,
            255 - before.r,
            "Apply must edit the full-resolution document, not the proxy"
        );
        assert!(doc.undo());
        assert_eq!(image_pixel(&doc, id, 1200, 600), before);
    }

    #[test]
    fn a_reduced_preview_is_not_used_when_other_layers_would_disappear() {
        let (doc, id) = large_image_doc(2400, 1200);
        let design = DesignTools::default();
        assert!(
            design
                .preview_base(&doc, id, false)
                .is_some_and(|base| base.proxy),
            "a single raster image can preview at reduced resolution"
        );

        let (mut doc, id) = large_image_doc(2400, 1200);
        let overlay = doc.add_raster_layer("Overlay");
        doc.layer_mut(overlay)
            .and_then(|layer| layer.as_raster_mut())
            .expect("the overlay")
            .tiles
            .set_pixel(10, 10, ColorRgba8::from_rgba(20, 20, 20, 255));
        assert!(
            design
                .preview_base(&doc, id, false)
                .is_some_and(|base| !base.proxy),
            "a second layer must stay on screen, so the preview cannot be cropped to the active layer"
        );
    }

    #[test]
    fn applying_a_previewed_adjustment_is_one_undo_step() {
        let (mut doc, id) = image_doc();
        let before = image_pixel(&doc, id, 20, 30);
        let revision = doc.history.revision();
        let mut design = DesignTools::default();
        design.set_document_epoch(1);
        let op = AdjustmentOp::Invert;
        design.preview_image_adjustment(&doc, &op);

        assert!(apply_adjustment_commit(&mut doc, id, &op));
        design.clear_image_preview();
        assert_eq!(doc.history.revision(), revision + 1);
        assert!(!design.image_preview_active());
        assert_eq!(image_pixel(&doc, id, 20, 30).r, 255 - before.r);

        assert!(doc.undo());
        assert_eq!(image_pixel(&doc, id, 20, 30), before);
    }

    #[test]
    fn every_image_tool_has_a_usable_default() {
        for preset in ImageAdjustment::ALL {
            let (mut doc, id) = image_doc();
            assert!(
                apply_adjustment_commit(&mut doc, id, &preset.default_op()),
                "{} could not be applied",
                preset.label()
            );
        }
        for preset in ImageFilter::ALL {
            let (mut doc, id) = image_doc();
            assert!(
                apply_filter_commit(&mut doc, id, preset.default_op()),
                "{} could not be applied",
                preset.label()
            );
        }
    }

    #[test]
    fn image_layers_scale_and_rotate_as_pixels() {
        let (mut doc, id) = image_doc();
        let before = doc.layer_bounds(id);
        assert_eq!((before.w, before.h), (30, 40));

        scale_layer(&mut doc, id, 200.0).expect("the image scales");
        let scaled = doc.layer_bounds(id);
        assert!(
            (scaled.w as i32 - 60).abs() <= 2 && (scaled.h as i32 - 80).abs() <= 2,
            "expected about 60x80, got {scaled:?}"
        );
        assert!(doc.undo());
        assert_eq!(doc.layer_bounds(id), before, "undo restores the image");

        rotate_layer(&mut doc, id, 90.0).expect("the image rotates");
        let rotated = doc.layer_bounds(id);
        assert!(
            (rotated.w as i32 - 40).abs() <= 2 && (rotated.h as i32 - 30).abs() <= 2,
            "a quarter turn swaps the bounds, got {rotated:?}"
        );
        assert!(doc.undo());
        assert_eq!(doc.layer_bounds(id), before);
    }

    #[test]
    fn neutral_image_operations_are_identities() {
        assert!(adjustment_is_identity(
            &ImageAdjustment::BrightnessContrast.default_op()
        ));
        assert!(adjustment_is_identity(
            &ImageAdjustment::Exposure.default_op()
        ));
        assert!(adjustment_is_identity(
            &ImageAdjustment::HueSaturation.default_op()
        ));
        assert!(adjustment_is_identity(
            &ImageAdjustment::Vibrance.default_op()
        ));
        assert!(adjustment_is_identity(
            &ImageAdjustment::ShadowsHighlights.default_op()
        ));
        assert!(!adjustment_is_identity(&AdjustmentOp::Invert));
        assert!(!adjustment_is_identity(
            &ImageAdjustment::BlackAndWhite.default_op()
        ));

        assert!(filter_is_identity(&FilterOp::GaussianBlur { radius: 0.0 }));
        assert!(filter_is_identity(&FilterOp::Sharpen { amount: 0.0 }));
        assert!(filter_is_identity(&FilterOp::AddNoise {
            amount: 0.0,
            monochrome: true,
            seed: 1,
        }));
        assert!(!filter_is_identity(&FilterOp::GaussianBlur { radius: 3.0 }));
        assert!(!filter_is_identity(&FilterOp::FindEdges));
    }

    #[test]
    fn image_menu_tools_open_their_section() {
        let mut design = DesignTools::default();
        design.open_image_adjustment(ImageAdjustment::Threshold);
        assert_eq!(design.current_tab(), InspectorTab::Image);
        assert_eq!(design.image_scroll_to, Some(ImageSection::Adjust));
        assert_eq!(design.image_adjustment, ImageAdjustment::Threshold);

        design.open_image_filter(ImageFilter::Vignette);
        assert_eq!(design.current_tab(), InspectorTab::Image);
        assert_eq!(design.image_scroll_to, Some(ImageSection::Filter));
        assert_eq!(design.image_filter, ImageFilter::Vignette);
    }

    #[test]
    fn scaling_an_image_clears_a_selection_that_no_longer_matches_the_pixels() {
        let (mut doc, id) = image_doc();
        doc.selection.select_all(doc.width, doc.height);
        assert!(!doc.selection.is_empty());

        scale_layer(&mut doc, id, 150.0).expect("the image scales");

        assert!(doc.selection.is_empty());
    }

    #[test]
    fn flipping_an_image_clears_a_selection_that_no_longer_matches_the_pixels() {
        let (mut doc, id) = image_doc();
        doc.selection.select_all(doc.width, doc.height);

        assert!(flip_image_layer(&mut doc, id, true));

        assert!(doc.selection.is_empty());
    }

    #[test]
    fn moving_an_image_clears_a_selection_that_stays_behind() {
        let (mut doc, id) = image_doc();
        doc.selection.select_all(doc.width, doc.height);

        move_layer(&mut doc, id, 2.0, 1.0).expect("the image moves");

        assert!(doc.selection.is_empty());
    }

    #[test]
    fn image_bounds_cache_follows_the_document_layer_and_revision() {
        let (mut doc, id) = image_doc();
        let mut design = DesignTools::default();
        design.set_document_epoch(1);
        let first = design.active_image_bounds(&doc).expect("the image bounds");
        let first_key = design.image_bounds.as_ref().expect("a cached entry").0;
        assert_eq!(
            first,
            raster_non_empty_bounds(doc.layer(id).unwrap().as_raster().unwrap()).unwrap()
        );

        doc.select_all();
        design.active_image_bounds(&doc);
        let second_key = design.image_bounds.as_ref().expect("a cached entry").0;
        assert_eq!(second_key.document, 1);
        assert_ne!(second_key.revision, first_key.revision);

        design.set_document_epoch(2);
        assert!(design.image_bounds.is_none());
        design.active_image_bounds(&doc);
        assert_eq!(
            design
                .image_bounds
                .as_ref()
                .expect("a cached entry")
                .0
                .document,
            2
        );
    }

    #[test]
    fn no_op_image_transforms_do_not_touch_pixels_or_history() {
        let (mut doc, id) = image_doc();
        let before = doc.layer_bounds(id);
        let revision = doc.history.revision();

        assert!(scale_layer(&mut doc, id, 100.0).is_err());
        assert!(rotate_layer(&mut doc, id, 0.0).is_err());
        assert!(rotate_layer(&mut doc, id, 360.0).is_err());
        assert_eq!(doc.history.revision(), revision);
        assert_eq!(doc.layer_bounds(id), before);
    }

    #[test]
    fn every_inspector_page_has_a_distinct_label() {
        let mut labels: Vec<&str> = InspectorTab::ALL.iter().map(|tab| tab.label()).collect();
        assert!(labels.contains(&"Image"));
        labels.sort_unstable();
        labels.dedup();
        assert_eq!(labels.len(), InspectorTab::ALL.len());
    }

    #[test]
    fn a_transform_is_an_unsaved_change() {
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
        doc.history.mark_saved();
        assert!(!doc.history.is_modified(), "the document is saved");

        move_layer(&mut doc, id, 10.0, 0.0).expect("the layer moves");

        assert!(
            doc.history.is_modified(),
            "a move must count as an unsaved change, or it is lost on close"
        );
        assert!(doc.history.can_undo(), "the move is one undo step");
    }

    #[test]
    fn all_visible_layers_scale_together() {
        let mut doc = doc();
        let ids: Vec<LayerId> = (0..2)
            .map(|index| {
                doc.add_vector_layer(
                    format!("Colour {index}"),
                    VectorContent::Path {
                        path: VectorPath::rectangle(
                            10.0 + index as f32 * 60.0,
                            20.0,
                            30.0,
                            30.0,
                            0.0,
                        ),
                        fill: VectorFill::Solid(ColorRgba8::BLACK),
                        stroke: None,
                    },
                    Affine2D::IDENTITY,
                )
            })
            .collect();
        let targets = transform_targets(&doc, true);
        assert!(targets.len() >= 2, "{targets:?}");
        assert!(targets.contains(&ids[0]) && targets.contains(&ids[1]));

        for id in &targets {
            if matches!(
                doc.layer(*id).map(|layer| &layer.kind),
                Some(LayerKind::Vector(_))
            ) {
                scale_layer(&mut doc, *id, 200.0).expect("the layer scales");
            }
        }

        let transforms: Vec<Affine2D> = ids
            .iter()
            .filter_map(|id| doc.layer(*id)?.as_vector().map(|vector| vector.transform))
            .collect();
        assert_eq!(transforms.len(), 2);
        assert!((transforms[0].sx - transforms[1].sx).abs() < 1.0e-4);
        assert!((transforms[0].tx - transforms[1].tx).abs() < 1.0e-3);
        assert!((transforms[0].ty - transforms[1].ty).abs() < 1.0e-3);
    }

    #[test]
    fn a_long_layer_name_keeps_its_colour_visible() {
        let short = short_layer_name("Traced Background #050505");

        assert!(short.ends_with("#050505"), "{short}");
        assert!(short.chars().count() <= 18, "{short}");
        assert_eq!(short_layer_name("Short"), "Short");
    }

    #[test]
    fn layer_rows_carry_their_fill_colour() {
        let mut doc = doc();
        let colour = ColorRgba8::from_rgba(230, 169, 0, 255);
        doc.add_vector_layer(
            "Gold #E6A900",
            VectorContent::Path {
                path: VectorPath::rectangle(10.0, 10.0, 20.0, 20.0, 0.0),
                fill: VectorFill::Solid(colour),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        let mut rows = Vec::new();

        collect_layer_rows(&doc.layers, 0, &mut rows);

        assert!(rows.iter().any(|row| row.color == Some(colour)), "{rows:?}");
    }

    #[test]
    fn a_new_paint_layer_is_transparent_and_undoable() {
        let mut doc = doc();
        let before = doc.layers.len();

        let id = doc.add_raster_layer("Paint 1");
        doc.active_layer_id = id;

        assert_eq!(doc.layers.len(), before + 1);
        assert!(
            doc.layer(id)
                .and_then(|layer| layer.as_raster())
                .and_then(raster_non_empty_bounds)
                .is_none(),
            "a new paint layer has no opaque pixels yet"
        );
        assert!(doc.history.can_undo(), "adding a layer is an undoable edit");
        assert!(doc.undo());
        assert_eq!(doc.layers.len(), before, "Undo removes the new layer");
    }

    #[test]
    fn layer_rows_list_the_top_layer_first() {
        let mut doc = doc();
        let add = |doc: &mut CanvasDoc, name: &str| {
            doc.add_vector_layer(
                name,
                VectorContent::Path {
                    path: VectorPath::rectangle(10.0, 10.0, 20.0, 20.0, 0.0),
                    fill: VectorFill::None,
                    stroke: None,
                },
                Affine2D::IDENTITY,
            )
        };
        let _bottom = add(&mut doc, "Bottom");
        let _top = add(&mut doc, "Top");
        let mut rows = Vec::new();

        collect_layer_rows(&doc.layers, 0, &mut rows);

        assert_eq!(rows.first().map(|row| row.name.as_str()), Some("Top"));
    }

    #[test]
    fn moving_a_layer_uses_document_millimetres() {
        let mut doc = doc();
        let id = doc.add_vector_layer(
            "Square",
            VectorContent::Path {
                path: VectorPath::rectangle(10.0, 10.0, 20.0, 20.0, 0.0),
                fill: VectorFill::None,
                stroke: None,
            },
            Affine2D::IDENTITY,
        );

        move_layer(&mut doc, id, 5.0, -3.0).expect("the layer moves");

        let transform = doc
            .layer(id)
            .and_then(|layer| layer.as_vector())
            .map(|vector| vector.transform)
            .expect("the layer is vector");
        assert!((transform.tx - 5.0).abs() < 1.0e-3, "{transform:?}");
        assert!((transform.ty + 3.0).abs() < 1.0e-3, "{transform:?}");
    }

    #[test]
    fn a_move_keeps_its_fraction_of_a_pixel() {
        let mut doc = CanvasDoc::new_blank("Low resolution", 300, 500, None);
        doc.dpi = 72.0;
        let id = doc.add_vector_layer(
            "Square",
            VectorContent::Path {
                path: VectorPath::rectangle(10.0, 10.0, 20.0, 20.0, 0.0),
                fill: VectorFill::None,
                stroke: None,
            },
            Affine2D::IDENTITY,
        );

        move_layer(&mut doc, id, 0.1, 0.0).expect("the layer moves a fraction");

        let transform = doc
            .layer(id)
            .and_then(|layer| layer.as_vector())
            .map(|vector| vector.transform)
            .expect("the layer is vector");
        let expected = 0.1 / (25.4 / 72.0);
        assert!((transform.tx - expected).abs() < 1.0e-3, "{transform:?}");
        assert!(transform.ty.abs() < 1.0e-6);
    }

    /// A stroke and a shadow reach the layer's engine styles, preview without
    /// history, and become one undo step on release.
    #[test]
    fn type_effects_apply_live_and_commit_as_one_step() {
        let mut doc = CanvasDoc::new_blank("Effects", 400, 300, None);
        let mut design = DesignTools::default();
        design.set_document_epoch(1);
        let id = add_text_layer(&mut doc, &design.text_spec("STROKE"), None).expect("type added");
        design.sync(&doc);
        let before = doc.layer(id).expect("the layer").styles;
        let history = doc.history.current_index();

        design.fx.stroke.enabled = true;
        design.fx.stroke.size = 6.0;
        design.fx.drop_shadow.enabled = true;
        design.fx.drop_shadow.distance = 5.0;
        design.apply_fx(&mut doc, id);
        let live = doc.layer(id).expect("the layer").styles;
        assert!(live.stroke.enabled && live.drop_shadow.enabled);
        assert_eq!(
            doc.history.current_index(),
            history,
            "a live effect edit records no history"
        );

        design.commit_fx(&mut doc);
        let committed = doc.layer(id).expect("the layer").styles;
        assert!(committed.stroke.enabled && committed.drop_shadow.enabled);
        assert_eq!(
            doc.history.current_index(),
            history + 1,
            "releasing records one undo step"
        );

        assert!(doc.undo());
        assert_eq!(
            doc.layer(id).expect("the layer").styles,
            before,
            "undo returns to the styles before the edit"
        );
    }

    #[test]
    fn an_all_layers_transform_is_one_undo_step() {
        let mut doc = CanvasDoc::new_blank("Logo", 300, 300, None);
        let mut ids = Vec::new();
        for name in ["Black", "Gold"] {
            ids.push(doc.add_vector_layer(
                name,
                VectorContent::Path {
                    path: VectorPath::rectangle(10.0, 10.0, 20.0, 20.0, 0.0),
                    fill: VectorFill::None,
                    stroke: None,
                },
                Affine2D::IDENTITY,
            ));
        }
        let before = doc.history.current_index();

        let scaled = scale_layers(&mut doc, &ids, 200.0).expect("both colours scale");
        assert_eq!(scaled, 2);
        assert_eq!(doc.history.current_index(), before + 1, "one history step");
        assert!(doc.history.is_modified());

        assert!(doc.undo(), "the whole transform undoes");
        for id in &ids {
            let transform = doc
                .layer(*id)
                .and_then(|layer| layer.as_vector())
                .map(|vector| vector.transform)
                .expect("vector layer");
            assert!(transform.tx.abs() < 1.0e-4, "{transform:?}");
            assert!(transform.ty.abs() < 1.0e-4, "{transform:?}");
        }
    }

    #[test]
    fn scaling_a_layer_uses_the_document_centre() {
        let mut doc = doc();
        let id = doc.add_vector_layer(
            "Square",
            VectorContent::Path {
                path: VectorPath::rectangle(40.0, 40.0, 20.0, 20.0, 0.0),
                fill: VectorFill::None,
                stroke: None,
            },
            Affine2D::IDENTITY,
        );

        scale_layer(&mut doc, id, 200.0).expect("the layer scales");

        let transform = doc
            .layer(id)
            .and_then(|layer| layer.as_vector())
            .map(|vector| vector.transform)
            .expect("the layer is vector");
        assert!((transform.sx - 2.0).abs() < 1.0e-4, "{transform:?}");
        assert!((transform.tx + 150.0).abs() < 1.0e-3, "{transform:?}");
        assert!((transform.ty + 250.0).abs() < 1.0e-3, "{transform:?}");
    }

    #[test]
    fn rotating_a_layer_turns_it_a_quarter_turn() {
        let mut doc = doc();
        let id = doc.add_vector_layer(
            "Square",
            VectorContent::Path {
                path: VectorPath::rectangle(40.0, 40.0, 20.0, 20.0, 0.0),
                fill: VectorFill::None,
                stroke: None,
            },
            Affine2D::IDENTITY,
        );

        rotate_layer(&mut doc, id, 90.0).expect("the layer rotates");

        let transform = doc
            .layer(id)
            .and_then(|layer| layer.as_vector())
            .map(|vector| vector.transform)
            .expect("the layer is vector");
        assert!(transform.sx.abs() < 1.0e-4, "{transform:?}");
        assert!((transform.ky - 1.0).abs() < 1.0e-4, "{transform:?}");
        assert!((transform.kx + 1.0).abs() < 1.0e-4, "{transform:?}");
        assert!(transform.sy.abs() < 1.0e-4, "{transform:?}");
    }

    #[test]
    fn an_empty_image_layer_moves_but_has_no_pixels_to_scale() {
        let mut doc = doc();
        let id = doc.add_raster_layer("Image");
        if let Some(raster) = doc.layer_mut(id).and_then(|layer| layer.as_raster_mut()) {
            raster.offset_x = 3;
            raster.offset_y = 4;
        }

        move_layer(&mut doc, id, 10.0, -2.0).expect("the image moves");

        let raster = doc
            .layer(id)
            .and_then(|layer| layer.as_raster())
            .expect("the layer is an image");
        assert_eq!((raster.offset_x, raster.offset_y), (13, 2));
        assert!(
            scale_layer(&mut doc, id, 150.0).is_err(),
            "pixels cannot be scaled by a transform"
        );
    }

    fn layers_panel_text(width: f32, mut doc: CanvasDoc) -> Vec<(egui::Rect, String)> {
        let height = 500.0;
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, height));
        let ctx = egui::Context::default();
        ctx.begin_pass(egui::RawInput {
            screen_rect: Some(rect),
            ..Default::default()
        });
        let mut ui = egui::Ui::new(
            ctx.clone(),
            egui::Id::unique("layers panel probe"),
            egui::UiBuilder::new().max_rect(rect),
        );
        let mut design = DesignTools::default();
        design.open_tab(InspectorTab::Layers);
        let mut cut = CutBearState::default();
        design.show(&mut ui, &mut doc, &mut cut);
        let mut output = ctx.end_pass();
        let text = output
            .shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                egui::Shape::Text(shape) => Some((
                    clipped.shape.visual_bounding_rect(),
                    shape.galley.text().to_string(),
                )),
                _ => None,
            })
            .collect();
        output.textures_delta.clear();
        text
    }

    /// The layer panel is controls, not a paragraph: the cut note lives on the
    /// blend and opacity hover text, and every row still fits the narrowest
    /// inspector.
    #[test]
    fn the_layers_panel_fits_without_a_paragraph_of_instructions() {
        use crate::app::DESIGN_PANEL_MIN_WIDTH;

        let mut doc = doc();
        doc.add_raster_layer("Photo");

        let text = layers_panel_text(DESIGN_PANEL_MIN_WIDTH, doc);
        assert!(
            !text
                .iter()
                .any(|(_, label)| label.contains("Canvas composite only")),
            "the layer panel should keep the cut note on hover, not in prose: {text:?}"
        );
        assert!(
            text.iter().any(|(_, label)| label == "Photo"),
            "the layer row is missing: {text:?}"
        );
        for (rect, label) in &text {
            // Colour swatch buttons carry an empty label, whose galley has no
            // measurable bounds.
            if label.is_empty() {
                continue;
            }
            assert!(
                rect.min.x >= -0.5 && rect.max.x <= DESIGN_PANEL_MIN_WIDTH + 0.5,
                "{label:?} must fit the {DESIGN_PANEL_MIN_WIDTH} point panel: {rect:?}"
            );
            assert!(
                rect.min.y >= 0.0 && rect.max.y <= 500.0,
                "{label:?} must stay inside the panel height: {rect:?}"
            );
        }
    }

    #[test]
    fn the_layer_list_includes_images_and_paths() {
        let mut doc = doc();
        doc.add_raster_layer("Image");
        doc.add_vector_layer(
            "Paths",
            VectorContent::Path {
                path: VectorPath::rectangle(10.0, 10.0, 20.0, 20.0, 0.0),
                fill: VectorFill::None,
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        let mut rows = Vec::new();

        collect_layer_rows(&doc.layers, 0, &mut rows);

        assert!(rows.len() >= 2, "{rows:?}");
        assert!(rows.iter().any(|row| row.kind == "image"));
        assert!(rows.iter().any(|row| row.kind == "paths"));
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

        let id = add_text_layer(&mut doc, &spec("  OH GEEZ  ", 20.0, 2.0), None)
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
    fn a_text_box_too_small_for_one_line_places_point_text() {
        let mut doc = doc();
        let mut design = tool("Bears!");
        design.size_mm = 12.0;
        design.line_height = 1.25;
        design.type_wrap_mm = Some(40.0);
        design.type_box_mm = Some(40.0);

        design
            .place_text_box(&mut doc, [10.0, 10.0], [15.0, 8.0])
            .expect("the point text is added");

        assert!(design.type_wrap_mm.is_none(), "a tiny box must not clip");
        assert!(design.type_box_mm.is_none());
        let text = doc
            .layer(doc.active_layer_id)
            .and_then(|layer| layer.as_text())
            .expect("a text layer");
        assert_eq!(text.text, "Bears!");
    }

    #[test]
    fn a_text_box_that_fits_a_line_keeps_its_wrap() {
        let mut doc = doc();
        let mut design = tool("Bears!");
        design.size_mm = 12.0;
        design.line_height = 1.25;

        design
            .place_text_box(&mut doc, [10.0, 10.0], [60.0, 30.0])
            .expect("the text box is added");

        assert!((design.type_wrap_mm.unwrap_or_default() - 60.0).abs() < 1.0e-4);
        assert!((design.type_box_mm.unwrap_or_default() - 30.0).abs() < 1.0e-4);
    }

    #[test]
    fn empty_type_is_refused() {
        let mut doc = doc();

        assert!(add_text_layer(&mut doc, &spec("   ", 12.0, 0.0), None).is_err());
        assert!(doc.layer(doc.active_layer_id).is_some());
        assert!(!doc.active_layer().is_some_and(|layer| layer.is_text()));
    }

    #[test]
    fn text_effects_reach_the_live_type_layer() {
        let mut doc = doc();
        let mut design = tool("ARC");
        design.bold = true;
        design.italic = true;
        design.line_height = 1.6;
        design.align = TextAlign::Center;
        design.warp_bend = 0.55;
        let spec = design.text_spec("ARC");
        let id = add_text_layer(&mut doc, &spec, None).expect("type added");

        let text = doc
            .layer(id)
            .and_then(|layer| layer.as_text())
            .expect("a text layer");
        assert!(text.bold);
        assert!(text.italic);
        assert!((text.line_height - 1.6).abs() < 1.0e-5);
        assert_eq!(text.align, TextAlign::Center);
        assert!(matches!(text.warp, TextWarp::Arc { bend } if (bend - 0.55).abs() < 1.0e-5));
    }

    /// Fill, rotation, and wrap are style fields of the live text layer, not
    /// just panel state: they reach the layer on creation and again when the
    /// fields are edited on a selected layer.
    #[test]
    fn type_style_reaches_the_live_type_layer() {
        let mut doc = doc();
        let mut design = tool("STYLE");
        let colour = ColorRgba8::from_rgba(220, 38, 38, 255);
        design.type_color = colour;
        design.type_rotation = -30.0;
        design.type_wrap_mm = Some(40.0);

        let id = add_text_layer(&mut doc, &design.text_spec("STYLE"), None).expect("type added");
        let text = doc
            .layer(id)
            .and_then(|layer| layer.as_text())
            .expect("a text layer")
            .clone();
        assert_eq!(text.color, colour);
        assert!((text.rotation.to_degrees() + 30.0).abs() < 1.0e-4);
        assert!((text.box_width.expect("a text box") - 40.0).abs() < 1.0e-4);

        // The panel binds to the layer and shows its style back.
        let mut design = tool("STYLE");
        design.sync(&doc);
        assert_eq!(design.bound, Some(id));
        assert_eq!(design.type_color, colour);
        assert!((design.type_rotation + 30.0).abs() < 1.0e-4);
        assert!((design.type_wrap_mm.expect("a text box") - 40.0).abs() < 1.0e-4);

        // Editing the style live reaches the layer without a second history
        // step, and turning wrap off returns to point text.
        let history = doc.history.current_index();
        design.type_color = ColorRgba8::BLACK;
        design.type_rotation = 0.0;
        design.type_wrap_mm = None;
        design.apply_live(&mut doc, id);
        let text = doc
            .layer(id)
            .and_then(|layer| layer.as_text())
            .expect("a text layer");
        assert_eq!(text.color, ColorRgba8::BLACK);
        assert_eq!(text.rotation, 0.0);
        assert_eq!(text.box_width, None);
        assert_eq!(doc.history.current_index(), history);

        design.commit_live(&mut doc);
        assert_eq!(doc.history.current_index(), history + 1);
    }

    /// A text box narrows the line extent and lets the words wrap, while point
    /// text keeps the full line width.
    #[test]
    fn a_text_box_wraps_longer_lines() {
        let mut wide = doc();
        let id = add_text_layer(&mut wide, &spec("ONE TWO THREE FOUR FIVE", 12.0, 0.0), None)
            .expect("type added");
        let point_height = wide
            .layer(id)
            .and_then(|layer| layer.as_text())
            .expect("a text layer")
            .bounds[3];

        let mut boxed = doc();
        let mut design = tool("ONE TWO THREE FOUR FIVE");
        design.size_mm = 12.0;
        design.type_wrap_mm = Some(45.0);
        let id = add_text_layer(
            &mut boxed,
            &design.text_spec("ONE TWO THREE FOUR FIVE"),
            None,
        )
        .expect("type added");
        let text = boxed
            .layer(id)
            .and_then(|layer| layer.as_text())
            .expect("a text layer");

        assert!(
            text.bounds[3] > point_height,
            "the box should wrap the line and grow taller: {} vs {point_height}",
            text.bounds[3]
        );
        assert!((text.bounds[2] - 45.0).abs() < 1.0e-4);
    }

    /// Dragging a rectangle with the Type tool gives the layer a box whose
    /// width wraps the copy and whose height clips it, and the panel reads the
    /// box back in millimetres.
    #[test]
    fn a_dragged_text_box_wraps_and_clips_to_its_rectangle() {
        let mut doc = doc();
        let mut design = tool("ONE TWO THREE FOUR FIVE SIX");
        design.size_mm = 12.0;

        let id = design
            .place_text_box(&mut doc, [40.0, 40.0], [90.0, 60.0])
            .expect("the text box is placed");

        let text = doc
            .layer(id)
            .and_then(|layer| layer.as_text())
            .expect("a text layer")
            .clone();
        let width = text.box_width.expect("a box width");
        let height = text.box_height.expect("a box height");
        assert!(width > 0.0 && height > 0.0);
        assert!(
            text.bounds[2] - text.pos[0] <= width + 1.0,
            "the copy runs past the box's right edge: {} > {width}",
            text.bounds[2] - text.pos[0]
        );
        assert!(
            text.bounds[3] - text.pos[1] <= height + 1.0,
            "the copy runs past the box's bottom: {} > {height}",
            text.bounds[3] - text.pos[1]
        );

        // The panel shows the dragged box, and a live edit can turn the height
        // off again for a box that grows downwards.
        let mut design = tool("ONE TWO THREE FOUR FIVE SIX");
        design.sync(&doc);
        assert_eq!(design.bound, Some(id));
        assert!(design.type_wrap_mm.is_some());
        assert!(design.type_box_mm.is_some());
        design.type_box_mm = None;
        design.apply_live(&mut doc, id);
        let text = doc
            .layer(id)
            .and_then(|layer| layer.as_text())
            .expect("a text layer");
        assert_eq!(text.box_height, None);
        assert!(text.box_width.is_some(), "the width stays a box");
    }

    #[test]
    fn the_type_tool_places_a_live_layer_at_the_click_and_binds_its_fields() {
        let mut doc = doc();
        let mut design = tool("SIGN");
        design.size_mm = 18.0;

        let id = design
            .place_text_at(&mut doc, [120.0, 80.0])
            .expect("the type layer is placed");

        let text = doc
            .layer(id)
            .and_then(|layer| layer.as_text())
            .expect("a text layer");
        assert_eq!(text.pos, [120.0, 80.0]);
        assert_eq!(design.bound, Some(id));
        assert_eq!(design.current_tab(), InspectorTab::Type);
    }

    #[test]
    fn shape_tools_add_filled_rectangles_and_ellipses() {
        let mut doc = doc();
        let colour = ColorRgba8::from_rgba(20, 40, 60, 255);

        let rect = add_shape_layer(&mut doc, [10.0, 20.0], [70.0, 90.0], false, colour)
            .expect("the rectangle is added");
        let ellipse = add_shape_layer(&mut doc, [100.0, 20.0], [160.0, 70.0], true, colour)
            .expect("the ellipse is added");

        let Some(VectorContent::Path { path, fill, stroke }) = doc
            .layer(rect)
            .and_then(|layer| layer.as_vector())
            .map(|v| &v.content)
        else {
            panic!("the rectangle is a vector path");
        };
        assert_eq!(path.subpaths.len(), 1);
        assert_eq!(*fill, VectorFill::Solid(colour));
        assert!(stroke.is_none());
        let Some(VectorContent::Path { path, fill, .. }) = doc
            .layer(ellipse)
            .and_then(|layer| layer.as_vector())
            .map(|v| &v.content)
        else {
            panic!("the ellipse is a vector path");
        };
        assert_eq!(path.subpaths.len(), 1);
        assert_eq!(*fill, VectorFill::Solid(colour));
        assert!(add_shape_layer(&mut doc, [5.0, 5.0], [5.0, 5.0], false, colour).is_err());
    }

    #[test]
    fn pen_paths_cut_open_lines_and_closed_shapes() {
        let mut doc = doc();
        let colour = ColorRgba8::BLACK;

        let open = add_pen_layer(
            &mut doc,
            &[[10.0, 10.0], [50.0, 10.0], [50.0, 40.0]],
            false,
            colour,
        )
        .expect("the open path is added");
        let closed = add_pen_layer(
            &mut doc,
            &[[80.0, 10.0], [120.0, 10.0], [120.0, 50.0]],
            true,
            colour,
        )
        .expect("the closed path is added");

        let Some(VectorContent::Path { path, fill, stroke }) = doc
            .layer(open)
            .and_then(|layer| layer.as_vector())
            .map(|v| &v.content)
        else {
            panic!("the pen path is a vector path");
        };
        assert!(!path.subpaths[0].closed);
        assert_eq!(*fill, VectorFill::None);
        assert!(stroke.is_some(), "an open line keeps its cut stroke");

        let Some(VectorContent::Path { path, fill, stroke }) = doc
            .layer(closed)
            .and_then(|layer| layer.as_vector())
            .map(|v| &v.content)
        else {
            panic!("the closed path is a vector path");
        };
        assert!(path.subpaths[0].closed);
        assert_eq!(*fill, VectorFill::Solid(colour));
        assert!(stroke.is_none());
        assert!(add_pen_layer(&mut doc, &[[1.0, 1.0]], false, colour).is_err());
    }

    #[test]
    fn editing_type_live_and_committing_is_one_undo_step() {
        let mut doc = doc();
        let id = add_text_layer(&mut doc, &spec("Aa", 12.0, 0.0), None).expect("type added");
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
        let id = add_text_layer(&mut doc, &spec("O", 40.0, 0.0), None).expect("type added");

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
        add_text_layer(&mut doc, &spec("Aa", 20.0, 0.0), None).expect("type added");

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

    #[test]
    fn vector_and_raster_tools_are_distinct_and_select_is_the_default() {
        assert_eq!(CanvasTool::default(), CanvasTool::Select);
        assert_eq!(ImageTool::default(), ImageTool::Select);
        let mut labels = Vec::new();
        let mut shortcuts = Vec::new();
        for tool in CanvasTool::ALL {
            assert!(!tool.label().is_empty());
            assert!(!tool.hint().is_empty());
            assert!(!tool.shortcut().is_empty());
            labels.push(tool.label());
            shortcuts.push(tool.shortcut());
        }
        for tool in ImageTool::ALL {
            assert!(!tool.label().is_empty());
            assert!(!tool.hint().is_empty());
            labels.push(tool.label());
            shortcuts.push(tool.shortcut());
            assert_eq!(
                tool.paints(),
                matches!(tool, ImageTool::Brush | ImageTool::Eraser)
            );
        }
        labels.sort_unstable();
        labels.dedup();
        shortcuts.sort_unstable();
        shortcuts.dedup();
        assert_eq!(labels.len(), CanvasTool::ALL.len() + ImageTool::ALL.len());
        assert_eq!(
            shortcuts.len(),
            CanvasTool::ALL.len() + ImageTool::ALL.len(),
            "every rail tool needs its own key"
        );
    }

    #[test]
    fn the_canvas_paint_context_carries_every_chosen_setting() {
        let mut design = DesignTools::default();
        design.set_image_tool(ImageTool::Fill);
        design.set_paint_color(ColorRgba8::from_rgba(10, 20, 30, 255));
        design.brush.diameter = 42.0;
        design.brush.hardness = 0.25;
        design.fill_tolerance = 17;
        design.fill_contiguous = false;
        design.fill_opacity = 0.4;

        let paint = design.paint_context();

        assert_eq!(paint.tool, ImageTool::Fill);
        assert_eq!(paint.color, ColorRgba8::from_rgba(10, 20, 30, 255));
        assert_eq!(paint.brush.diameter, 42.0);
        assert_eq!(paint.brush.hardness, 0.25);
        assert_eq!(paint.fill_tolerance, 17);
        assert!(!paint.fill_contiguous);
        assert_eq!(paint.fill_opacity, 0.4);
    }

    #[test]
    fn switching_artwork_tools_cancels_a_pending_adjustment_preview() {
        let mut design = DesignTools::default();
        design.open_image_adjustment(ImageAdjustment::Invert);
        assert!(design.image_preview_pending.is_some());

        design.set_image_tool(ImageTool::Brush);

        assert_eq!(design.image_tool(), ImageTool::Brush);
        assert!(
            design.image_preview_pending.is_none(),
            "a painting tool must not leave throwaway preview pixels on the canvas"
        );
    }
}

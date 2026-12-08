//! Standalone CutBear shell: project loading, the shared cutter panel, a large
//! vinyl preview, and serial cut jobs.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use cutbear_core::{
    CaptureFlow, CutJob, CutterCondition, CutterProfile, CutterSettings, MAX_SAVED_VINYL, Point,
    Polyline, SavedVinyl, SessionCapture, VinylStock, check_import_file, encode_protocol, load_dxf,
    load_eps, load_machine_profiles, load_pdf, machines_directory, polyline_length,
};
use cutbear_plotter::{
    CutLayout, JobHandle, MAX_TRACE_COLOURS, MIN_TRACE_COLOURS, RasterTraceMode,
    RasterTraceSettings, SerialTransport, cut_artwork_bounds, cut_layers, spawn_flow,
    spawn_job_from, svg_cut::svg_cut_geometry, trace_layer_pixels, trace_raster_layer_colours,
};
use cutbear_ui::theme as look;
use cutbear_ui::{
    CutBearAction, CutBearState, CutJobPreset, CutSourceMode, CutUnits, MAX_VINYL_WIDTH_MM,
    PaletteId, SavedQueue, show_cutbear_panel,
};

use crate::autosave::AutosaveState;
use crate::design_tools::{
    CanvasTool, CanvasToolState, DesignTools, ImageAdjustment, ImageFilter, ImagePaintContext,
    ImageTool, InspectorTab, add_pen_layer, add_shape_layer, short_layer_name,
};
use crate::print_endpoint::PrintEndpoint;
use crate::queue_store::QueueStore;
use crate::spool_watch::SpoolWatcher;
use crate::ui_store::UiStore;
use editor_core::{
    Affine2D, AnchorPoint, CanvasDoc, ColorRgba8, EraserMode, GradientSettings, GuideAxis,
    HistoryAction, HistoryEntry, Layer, LayerId, LayerKind, MarqueeMode, PixelRect, ResampleFilter,
    SelectionOp, StrokeCap, StrokeJoin, StrokeMode, StrokeSession, TileCoord, VectorContent,
    VectorFill, VectorPath, VectorStroke, VectorSubpath, apply_paint_bucket,
    composite_tiles_parallel, load_image_file, load_rpsd_file, raster_non_empty_bounds,
    save_rpsd_file,
};
use egui::{Align2, Color32, CornerRadius, FontId, RichText, Sense, Stroke, pos2, vec2};
use serde::{Deserialize, Serialize};

/// The app's look: which palette is active and how large the interface is.
/// Saved to the user's config directory, so the next launch opens the same way.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct UiSettings {
    #[serde(default)]
    pub(crate) palette: PaletteId,
    /// Interface scale, applied as egui's zoom factor.
    #[serde(default = "default_scale")]
    pub(crate) scale: f32,
    /// Units for every measurement, speed, and new project.
    #[serde(default)]
    pub(crate) units: CutUnits,
    /// The loaded vinyl stock, once one has been chosen in the cutter panel.
    #[serde(default)]
    pub(crate) vinyl: Option<VinylStock>,
    /// Vinyl sizes saved from the cutter panel, kept in its picker.
    #[serde(default)]
    pub(crate) saved_vinyl: Vec<SavedVinyl>,
    /// Named layouts saved from the cutter panel, kept across launches.
    #[serde(default)]
    pub(crate) saved_jobs: Vec<CutJobPreset>,
}

fn default_scale() -> f32 {
    1.0
}

impl Default for UiSettings {
    fn default() -> Self {
        Self {
            palette: PaletteId::default(),
            scale: default_scale(),
            units: CutUnits::default(),
            vinyl: None,
            saved_vinyl: Vec::new(),
            saved_jobs: Vec::new(),
        }
    }
}

impl UiSettings {
    /// Keeps a hand-edited or older settings file inside what the slider offers.
    fn clamp(&mut self) {
        if !self.scale.is_finite() {
            self.scale = default_scale();
        }
        self.scale = self.scale.clamp(MIN_SCALE, MAX_SCALE);
    }
}

/// The size the window opens at, before it checks the screen it is on.
pub(crate) const WINDOW_DEFAULT_WIDTH: f32 = 1500.0;
pub(crate) const WINDOW_DEFAULT_HEIGHT: f32 = 950.0;

/// The interface scale the settings slider offers.
const MIN_SCALE: f32 = 0.8;
const MAX_SCALE: f32 = 1.6;

/// Points egui, the panels, and the app's own colours at one look.
fn apply_look(ctx: &egui::Context, settings: &UiSettings) {
    let palette = settings.palette.palette();
    look::set(ctx, palette);
    ctx.set_theme(if palette.dark {
        egui::Theme::Dark
    } else {
        egui::Theme::Light
    });
    look::apply(ctx);
    ctx.all_styles_mut(apply_text_styles);
    ctx.set_zoom_factor(settings.scale);
}
const SERIAL_OPEN_ATTEMPTS: usize = 3;
const SERIAL_RETRY_DELAY: Duration = Duration::from_millis(150);
pub(crate) const ERROR: Color32 = Color32::from_rgb(225, 120, 120);
const MAX_NEW_PROJECT_MM: f32 = 10_000.0;
/// Longest canvas edge the document model accepts, in pixels.
const MAX_CANVAS_EDGE: u64 = 16_384;
/// Largest canvas a new document may allocate: the same 24 MP the Image screen
/// previews at native size, so a canvas never opens larger than the editor can
/// paint at full detail.
const MAX_NEW_CANVAS_PIXELS: u64 = IMAGE_PREVIEW_MAX_PIXELS;

/// A starting canvas for sign and decal work. The sizes are the trade sizes
/// of the inch stock (4 × 6 in decal, 18 × 24 in yard sign, and so on) held in
/// millimetres, so a preset keeps its real size in either unit system.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum CanvasPreset {
    /// Whatever size the operator types.
    #[default]
    Custom,
    /// A 4 × 6 in window or product decal.
    Decal,
    /// A 3 × 8 in bumper sticker.
    BumperSticker,
    /// A 12 × 18 in sign board.
    SmallSign,
    /// An 18 × 24 in coroplast yard sign.
    YardSign,
    /// A 24 × 36 in storefront sign.
    StorefrontSign,
    /// A 24 × 48 in vinyl banner.
    Banner,
}

impl CanvasPreset {
    /// Every preset, in the order the picker lists them.
    const ALL: [Self; 7] = [
        Self::Custom,
        Self::Decal,
        Self::BumperSticker,
        Self::SmallSign,
        Self::YardSign,
        Self::StorefrontSign,
        Self::Banner,
    ];

    /// The name on the preset picker and on a canvas named after it.
    const fn label(self) -> &'static str {
        match self {
            Self::Custom => "Custom",
            Self::Decal => "Decal",
            Self::BumperSticker => "Bumper sticker",
            Self::SmallSign => "Small sign",
            Self::YardSign => "Yard sign",
            Self::StorefrontSign => "Storefront sign",
            Self::Banner => "Banner",
        }
    }

    /// Width and height in millimetres, or `None` for a custom canvas.
    const fn size_mm(self) -> Option<(f32, f32)> {
        match self {
            Self::Custom => None,
            Self::Decal => Some((101.6, 152.4)),
            Self::BumperSticker => Some((76.2, 203.2)),
            Self::SmallSign => Some((304.8, 457.2)),
            Self::YardSign => Some((457.2, 609.6)),
            Self::StorefrontSign => Some((609.6, 914.4)),
            Self::Banner => Some((609.6, 1219.2)),
        }
    }
}

/// How many document pixels a new canvas gets per millimetre of its physical
/// size. The cut size is exact at every setting; this only decides how much
/// detail painting and photo tracing have to work with.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum CanvasResolution {
    /// 1 px/mm: the smallest canvas, enough for vector-only sign work.
    Cut,
    /// 2 px/mm: comfortable drawing and simple artwork tracing.
    Standard,
    /// 4 px/mm: photos, gradients, and fine detail.
    #[default]
    Detail,
    /// 8 px/mm: maximum detail for small decals and photos.
    Photo,
}

impl CanvasResolution {
    /// Every resolution, from the smallest canvas to the largest.
    const ALL: [Self; 4] = [Self::Cut, Self::Standard, Self::Detail, Self::Photo];

    /// The label on the picker.
    const fn label(self) -> &'static str {
        match self {
            Self::Cut => "Cut · 1 px/mm",
            Self::Standard => "Standard · 2 px/mm",
            Self::Detail => "Detail · 4 px/mm",
            Self::Photo => "Photo · 8 px/mm",
        }
    }

    /// What the setting is for, in one line.
    const fn hint(self) -> &'static str {
        match self {
            Self::Cut => "One pixel per millimetre: the smallest canvas, exact for vector signs.",
            Self::Standard => "Two pixels per millimetre: comfortable drawing and simple tracing.",
            Self::Detail => "Four pixels per millimetre: photos, gradients, and fine detail.",
            Self::Photo => {
                "Eight pixels per millimetre: maximum detail for small decals and photos."
            }
        }
    }

    /// Pixels per millimetre of the physical canvas.
    const fn px_per_mm(self) -> f32 {
        match self {
            Self::Cut => 1.0,
            Self::Standard => 2.0,
            Self::Detail => 4.0,
            Self::Photo => 8.0,
        }
    }

    /// The engine's dots per inch for this setting.
    const fn dpi(self) -> f32 {
        self.px_per_mm() * 25.4
    }
}

#[derive(Clone)]
struct NewProjectDialog {
    open: bool,
    name: String,
    preset: CanvasPreset,
    width: f32,
    height: f32,
    units: CutUnits,
    resolution: CanvasResolution,
    error: Option<String>,
}

impl Default for NewProjectDialog {
    /// Opens on an 18 × 12 in sign board, so a new document starts as a real
    /// canvas instead of an arbitrary size. Signs are usually wider than tall,
    /// so the board's stock 12 × 18 is turned to landscape.
    fn default() -> Self {
        let (width, height) = CanvasPreset::SmallSign
            .size_mm()
            .expect("the default preset has a size");
        let (width, height) = (height, width);
        Self {
            open: false,
            name: CanvasPreset::SmallSign.label().to_string(),
            preset: CanvasPreset::SmallSign,
            width,
            height,
            units: CutUnits::Millimeters,
            resolution: CanvasResolution::default(),
            error: None,
        }
    }
}

impl NewProjectDialog {
    /// Applies a preset's size in the dialog's units. A name that is still
    /// generic follows the preset, so a new yard sign is named for its canvas;
    /// a name the operator typed is kept.
    fn apply_preset(&mut self, preset: CanvasPreset) {
        self.preset = preset;
        let Some((width_mm, height_mm)) = preset.size_mm() else {
            return;
        };
        self.width = self.units.from_mm(width_mm);
        self.height = self.units.from_mm(height_mm);
        let name = self.name.trim();
        let generic = name.is_empty()
            || name == "Untitled"
            || CanvasPreset::ALL
                .iter()
                .any(|candidate| candidate.label() == name);
        if generic {
            self.name = preset.label().to_string();
        }
    }

    /// The canvas in pixels at the chosen resolution, rounded to whole pixels.
    /// `None` when the typed size cannot be measured yet.
    fn canvas_px(&self) -> Option<(u64, u64)> {
        let width_mm = f64::from(self.units.to_mm(self.width));
        let height_mm = f64::from(self.units.to_mm(self.height));
        if !width_mm.is_finite() || !height_mm.is_finite() || width_mm <= 0.0 || height_mm <= 0.0 {
            return None;
        }
        let px = f64::from(self.resolution.px_per_mm());
        Some((
            (width_mm * px).round().max(1.0) as u64,
            (height_mm * px).round().max(1.0) as u64,
        ))
    }

    /// Why this canvas at this resolution cannot be created, or `None` when it
    /// fits. The millimetre entry is validated separately; this is the pixel
    /// budget that stops a large preset from allocating an enormous document.
    fn resolution_error(&self) -> Option<String> {
        let (width, height) = self.canvas_px()?;
        if width > MAX_CANVAS_EDGE || height > MAX_CANVAS_EDGE {
            return Some(format!(
                "That canvas is {} px on the long side; the limit is {MAX_CANVAS_EDGE} px. Choose a lower resolution or a smaller size.",
                width.max(height)
            ));
        }
        let pixels = width.saturating_mul(height);
        if pixels > MAX_NEW_CANVAS_PIXELS {
            return Some(format!(
                "That canvas is {:.1} MP at {:.0} px/mm; the limit is {:.0} MP. Choose a lower resolution or a smaller size.",
                pixels as f64 / 1_000_000.0,
                self.resolution.px_per_mm(),
                MAX_NEW_CANVAS_PIXELS as f64 / 1_000_000.0
            ));
        }
        None
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum RasterImportAction {
    /// Convert the image into one editable vector layer per colour.
    #[default]
    TraceColours,
    /// Convert the image into a single thresholded vector cut path.
    Trace,
    /// Add the image as a raster layer without creating cut paths.
    KeepRaster,
}

#[derive(Clone)]
struct RasterImportDialog {
    open: bool,
    path: PathBuf,
    /// Which cell of a multi-file pick the image belongs to, so a batch of
    /// images is placed side by side instead of in one pile.
    slot: usize,
    slots: usize,
    /// PostScript companion next to the image, which cuts its true curves.
    companion: Option<PathBuf>,
    action: RasterImportAction,
    trace: RasterTraceSettings,
    /// Colours a colour trace keeps, from two to eight.
    colours: usize,
    hide_source: bool,
    /// The image is already in the document, opened as its own project, so the
    /// dialog traces that layer instead of placing another copy of it.
    source_layer: Option<LayerId>,
    error: Option<String>,
}

impl Default for RasterImportDialog {
    fn default() -> Self {
        Self {
            open: false,
            path: PathBuf::new(),
            companion: None,
            action: RasterImportAction::TraceColours,
            trace: RasterTraceSettings::default(),
            colours: 4,
            hide_source: true,
            source_layer: None,
            error: None,
            slot: 0,
            slots: 1,
        }
    }
}

/// The slot layout of a multi-file pick: which cell each file goes to, so a
/// batch of logos lands across the sheet instead of in one pile.
#[derive(Clone, Copy, Debug)]
struct ArtworkBatch {
    total: usize,
    next_slot: usize,
}

/// A file waiting for the import dialog before it can be added.
struct QueuedArtwork {
    path: PathBuf,
    slot: usize,
    slots: usize,
}

/// The two drawings the Image screen can show: pixels or editable objects.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ArtworkFamily {
    /// Marquee, brush, eraser, eyedropper, fill, and the Image adjustments.
    #[default]
    Raster,
    /// Select, pen, shapes, and type.
    Vector,
}

pub struct CutBearApp {
    doc: Option<CanvasDoc>,
    doc_path: Option<PathBuf>,
    doc_sequence: u64,
    autosave: AutosaveState,
    cut: CutBearState,
    status: Option<String>,
    new_project: NewProjectDialog,
    raster_import: RasterImportDialog,
    /// Images from a multi-file pick that wait for the open import dialog, so
    /// adding a folder of artwork asks the trace-or-keep question only once
    /// per file instead of importing the rest silently.
    pending_artwork: Vec<QueuedArtwork>,
    /// The layout of a multi-file pick while its files are being added.
    artwork_batch: Option<ArtworkBatch>,
    design: DesignTools,
    /// Pending vector-tool work (pen points and a shape's drag start).
    canvas_tools: CanvasToolState,
    queue: QueueStore,
    spool: SpoolWatcher,
    print: PrintEndpoint,
    recent: crate::recent::RecentFiles,
    connect: Option<Receiver<ConnectEvent>>,
    ui: UiStore,
    settings: UiSettings,
    settings_open: bool,
    /// Whether the About window is showing.
    about_open: bool,
    /// Bumped to forget the saved side-panel widths and lay them out again.
    panel_epoch: u32,
    /// Whether the window has already been fitted to the screen it opened on.
    sized_to_screen: bool,
    /// Which screen the main canvas shows.
    view: AppView,
    /// Which family of tool the Image canvas is serving. The rail's pixel
    /// tools show the pixel editor, its vector tools show the object canvas.
    /// This follows the tool the operator chose, not the inspector tab, so a
    /// brush never lands on a canvas that cannot paint.
    artwork_family: ArtworkFamily,
    /// The decoded image shown by the Image page, rebuilt only when the
    /// document revision, layer, or its bounds change.
    image_preview: ImagePreview,
    /// Rulers, grid, and paper colour for the artwork canvas.
    canvas_view: CanvasViewOptions,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ImagePreviewKey {
    /// Which loaded document the texture belongs to. Layer ids and history
    /// revisions restart with every document, so without this a reload that
    /// keeps the same dimensions would show the previous file's pixels.
    document: u64,
    layer: LayerId,
    revision: u64,
    /// Bumped for each live brush or eraser dab before the stroke reaches the
    /// undo stack.
    paint: u64,
    /// Whether the paint texture is a reduced-size live proxy that must be
    /// settled at native resolution when the stroke ends.
    paint_proxy: bool,
    /// Bumped by a live adjustment or filter preview. Those pixels live in a
    /// throwaway document clone, so the document history revision stays put.
    preview: u64,
    bounds: PixelRect,
}

/// One uploaded texture for the image workspace. A document can hold many
/// raster layers, but only the active one is being edited, so one cache entry
/// is enough and large images never allocate a texture per layer.
#[derive(Clone, Copy, Default)]
struct LiveImagePreview<'a> {
    document: Option<&'a CanvasDoc>,
    bounds: Option<PixelRect>,
    revision: u64,
}

/// What the artwork canvas draws around and over the sheet. Rulers are on by
/// default, as a measured sign workspace expects; the grid and the transparent
/// checkerboard are opt-in from the View menu or the canvas menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CanvasViewOptions {
    pub(crate) rulers: bool,
    pub(crate) grid: bool,
    /// Cyan guides dragged out of the rulers.
    pub(crate) guides: bool,
    /// Draw the sheet as white vinyl instead of a transparent checkerboard.
    pub(crate) white_paper: bool,
}

impl Default for CanvasViewOptions {
    fn default() -> Self {
        Self {
            rulers: true,
            grid: false,
            guides: true,
            white_paper: true,
        }
    }
}

/// A view tool that moves the canvas instead of the artwork.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum CanvasNav {
    #[default]
    None,
    /// Drag the sheet around; the same as holding Space or the middle button.
    Hand,
    /// Click to zoom in, Alt-click to zoom out.
    Zoom,
}

/// A zoom asked for from the View menu, the keyboard, or the canvas menu. The
/// canvas applies it where the current fit scale is known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CanvasZoom {
    In,
    Out,
    Fit,
    Actual,
}

#[derive(Default)]
struct ImagePreview {
    /// A right-click on the canvas asked for the floating tool settings here.
    tool_settings_request: Option<egui::Pos2>,
    /// The active view tool, or `None` for the artwork tool.
    nav: CanvasNav,
    /// A menu or keyboard zoom waiting for the canvas to compute its scale.
    zoom_request: Option<CanvasZoom>,
    key: Option<ImagePreviewKey>,
    texture: Option<egui::TextureHandle>,
    /// `None` follows the window size; `Some` is display points per image pixel.
    zoom: Option<f32>,
    /// Offset from the centre of the viewport, in screen points.
    pan: egui::Vec2,
    /// The drag in progress, in image pixel coordinates.
    marquee: Option<ImageMarquee>,
    /// The live brush or eraser stroke. The engine mutates the layer for
    /// immediate feedback and pushes one undo diff when the stroke finishes.
    stroke: Option<StrokeSession>,
    /// Bumped for every live dab. History only moves when the stroke ends, so
    /// the texture cache needs its own revision to repaint during a drag.
    live_revision: u64,
    /// The last display scale the canvas drew at, for the status bar's zoom
    /// readout. Fit mode has no fixed zoom until the canvas measures itself.
    last_scale: Option<f32>,
    /// The guide being dragged out of a ruler, or moved with Alt.
    guide_drag: Option<GuideDrag>,
}

#[derive(Clone, Copy)]
struct ImageMarquee {
    start: [f32; 2],
    current: [f32; 2],
    op: SelectionOp,
}

#[derive(Clone, Copy)]
struct GuideDrag {
    id: u64,
    axis: GuideAxis,
}

/// What one frame on the artwork canvas changed. A picked colour updates the
/// inspector, while painted or selected pixels invalidate the cutter preview.
#[derive(Clone, Debug, Default)]
struct ImageEditOutcome {
    /// Pixels reached the undo history. Live brush dabs do not count until the
    /// stroke ends, so the cutter preview is not invalidated on every frame.
    committed: bool,
    picked_color: Option<ColorRgba8>,
    /// A refusal or no-op worth telling the operator about, such as a click
    /// outside an active pixel selection.
    notice: Option<String>,
}

impl ImagePreview {
    /// Commits the in-flight stroke as one undo step. Called on pointer release,
    /// and before any command that could leave the canvas mid-stroke.
    fn finish_stroke(&mut self, doc: &mut CanvasDoc) -> bool {
        let Some(stroke) = self.stroke.take() else {
            return false;
        };
        stroke.finish(doc);
        self.live_revision = self.live_revision.wrapping_add(1);
        true
    }
}

/// The main canvas: the Image artwork editor, or the Cut sheet.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum AppView {
    /// The artwork on its own canvas, with the design tools and inspector.
    #[default]
    Image,
    /// The whole vinyl sheet with the repeated job on it, at true proportions.
    Cut,
}

impl AppView {
    /// The name on the screen tab, in the View menu, and in the status strip.
    const fn label(self) -> &'static str {
        match self {
            Self::Image => "Image",
            Self::Cut => "Cut",
        }
    }

    /// What the screen is for, in one sentence.
    const fn hint(self) -> &'static str {
        match self {
            Self::Image => "Edit the artwork, its objects, and its pixels",
            Self::Cut => "Lay the artwork on the vinyl sheet and set up the cut",
        }
    }
}

enum ConnectEvent {
    Status(String),
    Connected {
        job: JobHandle,
        port: String,
        resumed: Option<(usize, usize)>,
    },
    Queried {
        port: String,
        condition: CutterCondition,
    },
    Failed {
        message: String,
        query: bool,
    },
}

/// The app's text ramp. Shared with the layout check below, so the panels are
/// measured at the sizes they are drawn at.
fn apply_text_styles(style: &mut egui::Style) {
    style.spacing.item_spacing = vec2(6.0, 3.0);
    style.spacing.button_padding = vec2(8.0, 4.0);
    // egui's 14 px body is a touch small on a wide desktop, but 17 px stacked
    // the panels up; 16 px reads at arm's length without crowding the rows.
    style.text_styles = [
        (egui::TextStyle::Heading, FontId::proportional(22.0)),
        (egui::TextStyle::Body, FontId::proportional(16.0)),
        (egui::TextStyle::Button, FontId::proportional(15.0)),
        (egui::TextStyle::Small, FontId::proportional(13.0)),
        (egui::TextStyle::Monospace, FontId::monospace(14.0)),
    ]
    .into();
}

/// What the welcome screen asked for this frame.
#[derive(Default)]
struct WelcomeRequest {
    open: bool,
    new: bool,
    image: bool,
    recent: Option<PathBuf>,
}

impl WelcomeRequest {
    fn merge(&mut self, other: Self) {
        self.open |= other.open;
        self.new |= other.new;
        self.image |= other.image;
        if other.recent.is_some() {
            self.recent = other.recent;
        }
    }
}

/// One large, clickable start card. The frame supplies the card surface and
/// the whole card is the hit target, so the first screen works like a button
/// rather than a paragraph of links.
fn welcome_action(ui: &mut egui::Ui, title: &str, detail: &str, width: f32) -> bool {
    let frame = egui::Frame::NONE
        .fill(look::well_bg(ui))
        .stroke(Stroke::new(1.0, look::border(ui)))
        .corner_radius(6)
        .inner_margin(egui::Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.vertical(|ui| {
                ui.set_width((width - 24.0).max(120.0));
                ui.set_min_height(50.0);
                ui.label(
                    RichText::new(title)
                        .size(15.0)
                        .strong()
                        .color(look::text(ui)),
                );
                ui.add_space(2.0);
                ui.label(RichText::new(detail).small().color(look::muted(ui)));
            });
        });
    let response = frame
        .response
        .interact(egui::Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    if response.hovered() || response.has_focus() {
        ui.painter().rect_stroke(
            response.rect,
            CornerRadius::same(6),
            Stroke::new(1.0, look::accent(ui)),
            egui::StrokeKind::Inside,
        );
    }
    activate_response(ui, &response)
}

/// A frame can be the whole hit target for a start card without being an
/// egui Button. Preserve the keyboard path those buttons would have had:
/// click requests focus, and Enter or Space activates the focused card.
fn activate_response(ui: &mut egui::Ui, response: &egui::Response) -> bool {
    if response.clicked() {
        response.request_focus();
        return true;
    }
    if !response.has_focus() {
        return false;
    }
    ui.input_mut(|input| {
        input.consume_key(egui::Modifiers::NONE, egui::Key::Enter)
            || input.consume_key(egui::Modifiers::NONE, egui::Key::Space)
    })
}

/// One screen tab in the document row. The selected tab uses the theme's own
/// selection colour, so the pair matches every other selected control.
fn screen_tab(ui: &mut egui::Ui, view: AppView, current: AppView) -> bool {
    ui.add(egui::Button::selectable(
        view == current,
        RichText::new(view.label()).size(15.0).strong(),
    ))
    .on_hover_text(view.hint())
    .clicked()
}

/// The Image screen's handoff to cutting. It stays disabled while a live
/// adjustment or filter preview would be discarded by leaving the canvas, and
/// says what to do instead.
fn send_to_cut_button(ui: &mut egui::Ui, enabled: bool) -> bool {
    let hint = if enabled {
        "Lay the artwork on the vinyl sheet, then set up and send the cut"
    } else {
        "Apply or Cancel the adjustment or filter preview before leaving the artwork canvas"
    };
    ui.add_enabled(
        enabled,
        egui::Button::new(
            RichText::new("Send to cut →")
                .strong()
                .color(look::text(ui)),
        )
        .fill(look::accent(ui).gamma_multiply(0.22)),
    )
    .on_hover_text(hint)
    .clicked()
}

/// Draws a new canvas at its real proportions, so a decal and a banner are
/// told apart before the project exists.
fn canvas_preview(ui: &mut egui::Ui, width_mm: f32, height_mm: f32, units: CutUnits) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 104.0), egui::Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(4), look::well_bg(ui));
    let inner = rect.shrink(12.0);
    let scale = (inner.width() / width_mm.max(1.0)).min(inner.height() / height_mm.max(1.0));
    let canvas = egui::Rect::from_center_size(
        rect.center(),
        vec2((width_mm * scale).max(6.0), (height_mm * scale).max(6.0)),
    );
    painter.rect_filled(canvas, CornerRadius::same(2), look::canvas_bg(ui));
    painter.rect_stroke(
        canvas,
        CornerRadius::same(2),
        Stroke::new(1.0, look::border(ui)),
        egui::StrokeKind::Inside,
    );
    painter.text(
        canvas.center(),
        Align2::CENTER_CENTER,
        units.format_pair(width_mm, height_mm),
        FontId::proportional(12.0),
        look::muted(ui),
    );
}

/// What the editor shell (menus, options bar, tabs, and tool rail) asked for
/// this frame. The requests are collected while drawing and applied once, so
/// no menu item edits the document through a borrowed menu closure.
#[derive(Clone, Copy, Debug, Default)]
struct ShellRequest {
    open: bool,
    new: bool,
    image: bool,
    save: bool,
    save_as: bool,
    add_artwork: bool,
    reload: bool,
    trim: bool,
    export: bool,
    export_svg: bool,
    export_artwork_svg: bool,
    settings: bool,
    undo: bool,
    redo: bool,
    duplicate: bool,
    forward: bool,
    backward: bool,
    delete: bool,
    about: bool,
    fit_sheet: bool,
    reset_panels: bool,
    tab: Option<InspectorTab>,
    image_adjustment: Option<ImageAdjustment>,
    image_filter: Option<ImageFilter>,
    focus_type: bool,
    canvas_rotate: Option<i32>,
    canvas_flip: Option<bool>,
    crop_to_image: bool,
    select_all: bool,
    deselect: bool,
    crop_to_selection: bool,
    view: Option<AppView>,
}

impl ShellRequest {
    /// Folds one bar's requests into the frame's list. The last explicit
    /// inspector page or workspace wins when two controls ask at once.
    fn merge(&mut self, other: Self) {
        self.open |= other.open;
        self.new |= other.new;
        self.image |= other.image;
        self.save |= other.save;
        self.save_as |= other.save_as;
        self.add_artwork |= other.add_artwork;
        self.reload |= other.reload;
        self.trim |= other.trim;
        self.export |= other.export;
        self.export_svg |= other.export_svg;
        self.export_artwork_svg |= other.export_artwork_svg;
        self.settings |= other.settings;
        self.undo |= other.undo;
        self.redo |= other.redo;
        self.duplicate |= other.duplicate;
        self.forward |= other.forward;
        self.backward |= other.backward;
        self.delete |= other.delete;
        self.about |= other.about;
        self.fit_sheet |= other.fit_sheet;
        self.reset_panels |= other.reset_panels;
        self.tab = other.tab.or(self.tab);
        self.image_adjustment = other.image_adjustment.or(self.image_adjustment);
        self.image_filter = other.image_filter.or(self.image_filter);
        self.focus_type |= other.focus_type;
        self.canvas_rotate = other.canvas_rotate.or(self.canvas_rotate);
        self.canvas_flip = other.canvas_flip.or(self.canvas_flip);
        self.crop_to_image |= other.crop_to_image;
        self.select_all |= other.select_all;
        self.deselect |= other.deselect;
        self.crop_to_selection |= other.crop_to_selection;
        self.view = other.view.or(self.view);
    }
}

/// A project command reachable from the keyboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProjectShortcut {
    Open,
    Save,
    SaveAs,
}

/// The project command a key press asks for, or `None` for a key the app leaves
/// alone. Only a command chord counts, so typing in a field never saves.
fn project_shortcut_for(key: egui::Key, modifiers: egui::Modifiers) -> Option<ProjectShortcut> {
    if !modifiers.command || modifiers.alt {
        return None;
    }
    match (key, modifiers.shift) {
        (egui::Key::O, false) => Some(ProjectShortcut::Open),
        (egui::Key::S, false) => Some(ProjectShortcut::Save),
        (egui::Key::S, true) => Some(ProjectShortcut::SaveAs),
        _ => None,
    }
}

/// The first project chord pressed this frame.
fn project_shortcut(ctx: &egui::Context) -> Option<ProjectShortcut> {
    ctx.input(|input| {
        input.events.iter().find_map(|event| match event {
            egui::Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } => project_shortcut_for(*key, *modifiers),
            _ => None,
        })
    })
}

/// A document command reachable from the keyboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DocShortcut {
    Undo,
    Redo,
}

/// The undo or redo chord, or `None` for a key the app leaves alone.
fn doc_shortcut_for(key: egui::Key, modifiers: egui::Modifiers) -> Option<DocShortcut> {
    if !modifiers.command || modifiers.alt {
        return None;
    }
    match (key, modifiers.shift) {
        (egui::Key::Z, false) => Some(DocShortcut::Undo),
        (egui::Key::Z, true) | (egui::Key::Y, false) => Some(DocShortcut::Redo),
        _ => None,
    }
}

/// The first undo or redo chord pressed this frame. A focused text field owns
/// the chords itself, so typing there does not rewrite the whole document.
fn doc_shortcut(ctx: &egui::Context) -> Option<DocShortcut> {
    if ctx.memory(|memory| memory.focused().is_some()) {
        return None;
    }
    ctx.input(|input| {
        input.events.iter().find_map(|event| match event {
            egui::Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } => doc_shortcut_for(*key, *modifiers),
            _ => None,
        })
    })
}

impl CutBearApp {
    pub fn new(cc: &eframe::CreationContext<'_>, initial_files: Vec<PathBuf>) -> Self {
        let ui = UiStore::system();
        let mut settings = ui.load();
        settings.clamp();
        apply_look(&cc.egui_ctx, &settings);

        let mut cut = CutBearState::standalone();
        cut.set_units(settings.units);
        if let Some(vinyl) = settings.vinyl {
            cut.set_vinyl(vinyl);
        }
        cut.saved_vinyl = settings
            .saved_vinyl
            .iter()
            .filter_map(|saved| SavedVinyl::sanitized(&saved.name, saved.stock))
            .take(MAX_SAVED_VINYL)
            .collect();
        cut.set_saved_jobs(settings.saved_jobs.clone());
        if let Some(directory) = machines_directory() {
            let (machines, warnings) = load_machine_profiles(&directory);
            let warning = (!warnings.is_empty()).then(|| warnings.join("; "));
            cut.set_machines(machines, warning);
        }
        let spool = SpoolWatcher::system();
        let print = PrintEndpoint::system(spool.directory().map(Path::to_path_buf));
        let mut app = Self {
            doc: None,
            doc_path: None,
            doc_sequence: 0,
            autosave: AutosaveState::system(),
            cut,
            status: Some(
                "Create a new project, open an ImageBear project, or drop in SVG, PDF, AI, DXF, EPS, or image artwork."
                    .to_string(),
            ),
            new_project: NewProjectDialog::default(),
            raster_import: RasterImportDialog::default(),
            pending_artwork: Vec::new(),
            artwork_batch: None,
            design: DesignTools::default(),
            canvas_tools: CanvasToolState::default(),
            queue: QueueStore::system(),
            spool,
            print,
            recent: crate::recent::RecentFiles::system(),
            connect: None,
            ui,
            settings,
            settings_open: false,
            about_open: false,
            panel_epoch: 0,
            sized_to_screen: false,
            view: AppView::Image,
            artwork_family: ArtworkFamily::default(),
            image_preview: ImagePreview::default(),
            canvas_view: CanvasViewOptions::default(),
        };
        if let Some(error) = app.spool.take_error() {
            app.status = Some(error);
        }
        if let Some(error) = app.print.take_error() {
            app.status = Some(error);
        }
        if let Some(path) = initial_files.first() {
            app.open_path(path);
        } else {
            app.restore_recovery();
        }
        app.restore_send_queue();
        // A window that could not claim an autosave slot still works; say so
        // rather than leaving the operator to find out after a crash.
        if let Some(reason) = app.autosave.disabled_reason() {
            app.status = Some(reason.to_string());
        }
        app
    }

    /// Restores the persisted batch checkpoint and recent-job ledger. A
    /// `Sending` sheet returns as `Pending`, so its saved path count is the
    /// point the next send resumes from.
    fn restore_send_queue(&mut self) {
        match self.queue.load() {
            Ok(Some(mut saved)) => {
                if let Some(owner) = saved.batch.as_ref().and_then(|batch| batch.owner)
                    && self.autosave.foreign_slot_is_live(owner)
                {
                    // Another window confirmed this batch and is still open, so
                    // it keeps the batch; restoring it here would send it twice.
                    saved.batch = None;
                    self.status = Some(
                        "Another CutBear window owns the unfinished send queue, so it stays with that window."
                            .to_string(),
                    );
                }
                let restored = self.cut.restore_queue(saved).is_some();
                if restored {
                    // Claim the batch now, so a second window that opens while
                    // this one is still running does not restore it too.
                    let snapshot = self.queue_snapshot();
                    if let Err(error) = self.queue.save(&snapshot, self.autosave.slot()) {
                        self.status = Some(error);
                    }
                }
            }
            Ok(None) => {}
            Err(error) => self.status = Some(error),
        }
    }

    /// The queue snapshot this window would write, stamped with the slot that
    /// owns its unfinished batch so another window can tell whose it is.
    fn queue_snapshot(&self) -> SavedQueue {
        let mut snapshot = self.cut.queue_snapshot();
        if let (Some(batch), Some(slot)) = (snapshot.batch.as_mut(), self.autosave.slot()) {
            batch.owner = Some(slot);
        }
        snapshot
    }

    /// Initializes the cutter layout while the document opens, so the Design
    /// canvas and the cutter panel agree before Layout is ever shown.
    fn prepare_cut_for_document(&mut self) {
        if let Some(doc) = self.doc.as_ref() {
            self.cut.prepare_document(doc, self.doc_sequence);
        }
    }

    /// An empty active raster cannot produce cut geometry when Selected
    /// artwork falls back to tracing the active layer. Layout says so instead
    /// of presenting a blank cut as if it were ready to send.
    fn active_raster_cut_is_empty(&self) -> bool {
        let Some(doc) = self.doc.as_ref() else {
            return false;
        };
        doc.active_layer()
            .is_some_and(|layer| layer.as_raster().is_some())
            && doc
                .active_layer()
                .and_then(|layer| layer.as_raster())
                .and_then(raster_non_empty_bounds)
                .is_none()
    }

    /// Whether the artwork pixel canvas is on screen with a raster target.
    fn image_editor_open(&self) -> bool {
        self.view == AppView::Image
            && self.artwork_family == ArtworkFamily::Raster
            && self.doc.as_ref().is_some_and(|doc| {
                doc.layer(doc.active_layer_id)
                    .is_some_and(|layer| matches!(layer.kind, LayerKind::Raster(_)))
            })
    }

    /// Ends a live brush or eraser stroke when a command takes focus away from
    /// the canvas, so its mutated pixels become one proper undo step instead of
    /// being mistaken for an uncommitted preview.
    fn finish_paint_stroke(&mut self) -> bool {
        let Self {
            doc,
            image_preview,
            cut,
            design,
            ..
        } = self;
        let Some(doc) = doc.as_mut() else {
            return false;
        };
        if !image_preview.finish_stroke(doc) {
            return false;
        }
        cut.layout_changed();
        design.clear_image_feedback();
        true
    }

    /// Switches to one of the raster tools and opens the Image page, the same
    /// path the rail and keyboard shortcuts use.
    fn choose_image_tool(&mut self, tool: ImageTool) {
        self.finish_paint_stroke();
        self.canvas_tools.clear_pending();
        self.image_preview.nav = CanvasNav::None;
        self.design.set_image_tool(tool);
        self.design.open_tab(InspectorTab::Image);
        self.artwork_family = ArtworkFamily::Raster;
        self.ensure_paint_layer();
    }

    /// Switches the artwork canvas between the hand, the zoom tool, and the
    /// normal artwork tool. Clicking the active view tool again puts it away.
    fn toggle_canvas_nav(&mut self, nav: CanvasNav) {
        if self.image_preview.nav == nav {
            self.image_preview.nav = CanvasNav::None;
            return;
        }
        self.finish_paint_stroke();
        self.canvas_tools.clear_pending();
        self.image_preview.nav = nav;
        self.image_preview.marquee = None;
        // The view tools act on the pixel canvas, so bring it back when an
        // object tool was showing the vector editor.
        let has_raster = self.doc.as_ref().is_some_and(|doc| {
            doc.active_layer()
                .is_some_and(|layer| matches!(layer.kind, LayerKind::Raster(_)))
        });
        if !has_raster {
            self.image_preview.nav = CanvasNav::None;
            self.status = Some(
                "Choose an image layer, or add a Paint layer, to pan or zoom the pixel canvas"
                    .to_string(),
            );
            return;
        }
        self.artwork_family = ArtworkFamily::Raster;
        self.design.open_tab(InspectorTab::Image);
    }

    /// Gives the pixel tools a raster layer to work on. Choosing the brush with
    /// type or a vector shape selected used to leave the canvas on the object
    /// editor, so a drag painted nothing and said nothing; now a paint layer is
    /// added above the artwork and selected instead.
    fn ensure_paint_layer(&mut self) -> bool {
        let Some(doc) = self.doc.as_mut() else {
            return false;
        };
        if doc
            .active_layer()
            .is_some_and(|layer| matches!(layer.kind, LayerKind::Raster(_)))
        {
            return false;
        }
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
        self.design.clear_image_preview();
        self.status = Some(format!(
            "Added Paint {next} above the artwork so the brush has pixels to paint"
        ));
        true
    }

    /// Switches to a vector/object tool. The inspector opens the page that
    /// owns the next decision: Layers for selecting, Object for shapes, and
    /// Type for new text.
    fn choose_canvas_tool(&mut self, tool: CanvasTool) {
        self.finish_paint_stroke();
        self.image_preview.nav = CanvasNav::None;
        self.canvas_tools.set_tool(tool);
        self.artwork_family = ArtworkFamily::Vector;
        let tab = match tool {
            CanvasTool::Select => InspectorTab::Layers,
            CanvasTool::Type => InspectorTab::Type,
            CanvasTool::Pen | CanvasTool::Rectangle | CanvasTool::Ellipse => InspectorTab::Object,
        };
        self.design.open_tab(tab);
    }

    /// ImageBear-style tool keys while the design canvas is focused. V selects
    /// objects, M is the pixel marquee, and the raster and vector tools share
    /// the rest of the row. Text fields keep their own keystrokes.
    fn handle_artwork_tool_shortcuts(&mut self, ctx: &egui::Context) {
        enum ViewShortcut {
            Rulers,
            Grid,
            Guides,
            Zoom(CanvasZoom),
        }
        if self.view != AppView::Image
            || self.new_project.open
            || self.raster_import.open
            || ctx.memory(|memory| memory.focused().is_some())
        {
            return;
        }
        if ctx.input(|input| input.key_pressed(egui::Key::Escape)) {
            self.canvas_tools.clear_pending();
            self.image_preview.nav = CanvasNav::None;
            return;
        }
        let view_shortcut = ctx.input(|input| {
            if !input.modifiers.command {
                return None;
            }
            if input.key_pressed(egui::Key::R) {
                Some(ViewShortcut::Rulers)
            } else if input.key_pressed(egui::Key::Quote) {
                Some(ViewShortcut::Grid)
            } else if input.key_pressed(egui::Key::Semicolon) {
                Some(ViewShortcut::Guides)
            } else if input.key_pressed(egui::Key::Plus) || input.key_pressed(egui::Key::Equals) {
                Some(ViewShortcut::Zoom(CanvasZoom::In))
            } else if input.key_pressed(egui::Key::Minus) {
                Some(ViewShortcut::Zoom(CanvasZoom::Out))
            } else if input.key_pressed(egui::Key::Num0) {
                Some(ViewShortcut::Zoom(CanvasZoom::Fit))
            } else if input.key_pressed(egui::Key::Num1) {
                Some(ViewShortcut::Zoom(CanvasZoom::Actual))
            } else {
                None
            }
        });
        match view_shortcut {
            Some(ViewShortcut::Rulers) => self.canvas_view.rulers = !self.canvas_view.rulers,
            Some(ViewShortcut::Grid) => self.canvas_view.grid = !self.canvas_view.grid,
            Some(ViewShortcut::Guides) => self.canvas_view.guides = !self.canvas_view.guides,
            Some(ViewShortcut::Zoom(request)) => {
                self.image_preview.zoom_request = Some(request);
            }
            None => {}
        }
        if ctx.input(|input| !input.modifiers.command && input.key_pressed(egui::Key::Z)) {
            self.toggle_canvas_nav(CanvasNav::Zoom);
        }
        enum Choice {
            Vector(CanvasTool),
            Raster(ImageTool),
        }
        let action = ctx.input(|input| {
            if input.modifiers.command || input.modifiers.alt {
                return None;
            }
            for (key, tool) in [
                (egui::Key::V, Choice::Vector(CanvasTool::Select)),
                (egui::Key::P, Choice::Vector(CanvasTool::Pen)),
                (egui::Key::R, Choice::Vector(CanvasTool::Rectangle)),
                (egui::Key::O, Choice::Vector(CanvasTool::Ellipse)),
                (egui::Key::T, Choice::Vector(CanvasTool::Type)),
                (egui::Key::M, Choice::Raster(ImageTool::Select)),
                (egui::Key::B, Choice::Raster(ImageTool::Brush)),
                (egui::Key::E, Choice::Raster(ImageTool::Eraser)),
                (egui::Key::I, Choice::Raster(ImageTool::Eyedropper)),
                (egui::Key::G, Choice::Raster(ImageTool::Fill)),
                (egui::Key::H, Choice::Raster(ImageTool::SmartFill)),
            ] {
                if input.key_pressed(key) {
                    return Some(tool);
                }
            }
            None
        });
        match action {
            Some(Choice::Vector(tool)) => self.choose_canvas_tool(tool),
            Some(Choice::Raster(tool)) => self.choose_image_tool(tool),
            None => {}
        }
        if self.image_editor_open() && self.design.image_tool().paints() {
            let size = ctx.input(|input| {
                if input.key_pressed(egui::Key::OpenBracket) {
                    Some(false)
                } else if input.key_pressed(egui::Key::CloseBracket) {
                    Some(true)
                } else {
                    None
                }
            });
            if let Some(larger) = size {
                self.design.nudge_brush_size(larger);
            }
        }
    }

    /// Restores an autosave left by an unclean shutdown.
    fn restore_recovery(&mut self) -> bool {
        let snapshot = match self.autosave.load_recovery() {
            Ok(snapshot) => snapshot,
            Err(error) => {
                self.autosave.discard_recovery();
                self.status = Some(format!("Could not restore autosave: {error}"));
                return false;
            }
        };
        let Some(snapshot) = snapshot else {
            return false;
        };
        self.doc = Some(snapshot.doc);
        self.doc_path = snapshot.source_path;
        self.view = AppView::Image;
        self.doc_sequence = self.doc_sequence.saturating_add(1);
        self.image_preview = ImagePreview::default();
        self.design.clear_image_feedback();
        self.cut.reset_for_document();
        self.prepare_cut_for_document();
        if let Some(doc) = self.doc.as_mut() {
            self.autosave.begin_recovered();
            self.status = Some(format!(
                "Recovered {} after an unexpected shutdown; autosave is active",
                doc.name
            ));
        }
        true
    }

    fn open_project_dialog(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .add_filter(
                "Projects, vector & images",
                &[
                    "rpsd", "psd", "svg", "pdf", "ai", "dxf", "eps", "ps", "png", "jpg", "jpeg",
                    "webp", "gif", "tif", "tiff", "bmp", "tga", "ico",
                ],
            )
            .pick_file()
        else {
            return;
        };
        self.open_path(&path);
    }

    /// Opens an image as a project of its own, for a fast start from a photo
    /// or a scan without filling in the New Project form first.
    fn load_image_dialog(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .add_filter(
                "Images and artwork",
                &[
                    "png", "jpg", "jpeg", "webp", "gif", "tif", "tiff", "bmp", "tga", "ico", "svg",
                    "pdf", "ai", "dxf", "eps", "ps", "psd", "rpsd",
                ],
            )
            .pick_file()
        else {
            return;
        };
        if is_raster_path(&path) {
            if self.open_path(&path) {
                self.offer_trace_for_loaded_image(&path);
            }
        } else {
            self.open_path(&path);
        }
    }

    /// Offers the same trace-or-keep choice as Add Artwork for an image that
    /// was just opened as its own project.
    fn offer_trace_for_loaded_image(&mut self, path: &Path) {
        let Some(source) = self.doc.as_ref().and_then(first_raster_layer_id) else {
            return;
        };
        self.raster_import = RasterImportDialog {
            open: true,
            path: path.to_path_buf(),
            companion: vector_companion(path),
            // The Image screen edits vectors, so a loaded image opens on a
            // colour trace that becomes one editable layer per colour; keeping
            // the raw pixels stays one radio click away.
            action: RasterImportAction::TraceColours,
            source_layer: Some(source),
            ..RasterImportDialog::default()
        };
    }

    fn add_artwork_dialog(&mut self) {
        let Some(paths) = rfd::FileDialog::new()
            .add_filter(
                "Vector & images",
                &[
                    "svg", "pdf", "ai", "dxf", "eps", "ps", "rpsd", "png", "jpg", "jpeg", "webp",
                    "gif", "tif", "tiff", "bmp", "tga", "ico",
                ],
            )
            .pick_files()
        else {
            return;
        };
        if paths.is_empty() {
            return;
        }
        self.artwork_batch = Some(ArtworkBatch {
            total: paths.len(),
            next_slot: 0,
        });
        for path in paths {
            self.add_artwork(path);
        }
        self.pump_pending_artwork();
    }

    /// Opens the next image from a multi-file pick once the previous import
    /// dialog is done.
    fn pump_pending_artwork(&mut self) {
        if self.raster_import.open {
            return;
        }
        if !self.pending_artwork.is_empty() {
            let next = self.pending_artwork.remove(0);
            self.add_artwork_in_slot(next.path, next.slot, next.slots);
            return;
        }
        self.artwork_batch = None;
    }

    fn add_artwork(&mut self, path: PathBuf) {
        let (slot, slots) = match self.artwork_batch.as_mut() {
            Some(batch) => {
                let slot = batch.next_slot;
                batch.next_slot += 1;
                (slot, batch.total)
            }
            None => (0, 1),
        };
        self.add_artwork_in_slot(path, slot, slots);
    }

    /// Adds one file as the `slot`-th cell of a pick of `slots` files. A single
    /// file fills the sheet in the middle, exactly as before.
    fn add_artwork_in_slot(&mut self, path: PathBuf, slot: usize, slots: usize) {
        if self.doc.is_none() {
            self.status = Some("Create or open a project before adding artwork".to_string());
            self.pending_artwork.clear();
            self.artwork_batch = None;
            return;
        }
        // One import dialog at a time: the rest of a multi-file pick waits for
        // it, so every image gets the same trace-or-keep choice.
        if self.raster_import.open {
            self.pending_artwork
                .push(QueuedArtwork { path, slot, slots });
            return;
        }
        if is_raster_path(&path) {
            self.raster_import = RasterImportDialog {
                open: true,
                companion: vector_companion(&path),
                path,
                slot,
                slots,
                ..RasterImportDialog::default()
            };
            return;
        }
        let Some(doc) = self.doc.as_mut() else {
            return;
        };
        match add_artwork_to_doc(doc, &path, slot, slots) {
            Ok((count, warnings)) => {
                self.status = Some(if warnings.is_empty() {
                    format!("Added {count} artwork layer(s) from {}", path.display())
                } else {
                    format!(
                        "Added {count} layer(s) with {} warning(s): {}",
                        warnings.len(),
                        warnings.join("; ")
                    )
                });
            }
            Err(error) => self.status = Some(format!("Add artwork failed: {error}")),
        }
    }

    fn commit_raster_import(&mut self) {
        let Some(doc) = self.doc.as_mut() else {
            self.status = Some("Create or open a project before adding artwork".to_string());
            return;
        };
        let path = self.raster_import.path.clone();
        let action = self.raster_import.action;
        let trace = self.raster_import.trace;
        let colours = self.raster_import.colours;
        let hide_source = self.raster_import.hide_source;
        // A previous failure must not keep the dialog open after a successful
        // retry.
        self.raster_import.error = None;
        let already_open = self.raster_import.source_layer;
        let slot = self.raster_import.slot;
        let slots = self.raster_import.slots;
        let source = match already_open {
            Some(id) => id,
            None => match place_image_in_cell(doc, &path, slot, slots) {
                Ok(id) => id,
                Err(error) => {
                    self.raster_import.error = Some(format!("Could not place image: {error}"));
                    return;
                }
            },
        };
        if action == RasterImportAction::KeepRaster {
            self.design.open_tab(InspectorTab::Image);
            self.view = AppView::Image;
            self.status = Some(if already_open.is_some() {
                format!("Kept {} as a raster layer", path.display())
            } else {
                format!("Added raster artwork from {}", path.display())
            });
            return;
        }
        if action == RasterImportAction::TraceColours {
            match trace_raster_colours_to_layers(doc, source, colours) {
                Ok((layers, contours)) => {
                    self.cut.ignore_layer(source);
                    if hide_source && let Some(layer) = doc.layer_mut(source) {
                        layer.visible = false;
                    }
                    self.status = Some(format!(
                        "Traced {} into {layers} colour layer(s) with {contours} contour(s)",
                        path.display()
                    ));
                    self.view = AppView::Image;
                    self.design.open_tab(InspectorTab::Layers);
                }
                Err(error) => {
                    // An image opened as its own project is the operator's
                    // artwork, not a copy this dialog made, so it stays.
                    if already_open.is_none() {
                        doc.delete_layer(source);
                    }
                    self.raster_import.error = Some(error);
                    self.raster_import.open = true;
                }
            }
            return;
        }
        match trace_raster_to_vector(doc, source, trace) {
            Ok((id, contours, subpaths)) => {
                self.cut.ignore_layer(source);
                if hide_source && let Some(layer) = doc.layer_mut(source) {
                    layer.visible = false;
                }
                if let Some(layer) = doc.layer_mut(id) {
                    layer.name = format!("Traced {}", layer.name.trim_start_matches("Traced "));
                }
                self.status = Some(format!(
                    "Traced {} into {contours} contour(s), {subpaths} path(s) at {:.0} on {}",
                    path.display(),
                    trace.threshold,
                    trace.mode.label()
                ));
                self.view = AppView::Image;
                self.design.open_tab(InspectorTab::Layers);
            }
            Err(error) => {
                if already_open.is_none() {
                    doc.delete_layer(source);
                }
                self.raster_import.error = Some(error);
                self.raster_import.open = true;
            }
        }
    }

    fn show_raster_import_dialog(&mut self, ctx: &egui::Context) {
        if !self.raster_import.open {
            return;
        }
        let mut dialog = self.raster_import.clone();
        let file_name = dialog
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("Image artwork")
            .to_string();
        let mut import = false;
        let mut cancel = false;
        let mut use_companion = false;
        let mut window_open = dialog.open;
        let title = if dialog.slots > 1 {
            format!(
                "Import raster artwork · image {} of {}",
                dialog.slot + 1,
                dialog.slots
            )
        } else {
            "Import raster artwork".to_string()
        };
        egui::Window::new(title)
            .open(&mut window_open)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.set_min_width(450.0);
                ui.label(RichText::new(file_name).size(16.0).strong().color(look::text(ui)));
                let loaded = dialog.source_layer.is_some();
                ui.label(
                    RichText::new(if loaded {
                        "The image is open as a raster layer. Trace it into cut paths now, or keep it as pixels."
                    } else {
                        "This file has pixels, not cutter paths. CutBear can convert it here before adding it to the project."
                    })
                    .small()
                    .color(look::muted(ui)),
                );
                if let Some(companion) = &dialog.companion {
                    let name = companion
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or("the vector file");
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(format!("Vector companion: {name}"))
                            .strong()
                            .color(look::accent(ui)),
                    );
                    ui.label(
                        RichText::new(
                            "The companion holds the artwork's true curves. Import it to cut those curves instead of tracing this image.",
                        )
                        .small()
                        .color(look::muted(ui)),
                    );
                    if ui.button("Use the vector file").clicked() {
                        use_companion = true;
                    }
                    ui.separator();
                }
                ui.add_space(8.0);
                ui.label(RichText::new("Conversion").strong());
                ui.radio_value(
                    &mut dialog.action,
                    RasterImportAction::Trace,
                    "Trace one silhouette",
                );
                ui.radio_value(
                    &mut dialog.action,
                    RasterImportAction::TraceColours,
                    "Trace each colour to its own layer",
                );
                ui.radio_value(
                    &mut dialog.action,
                    RasterImportAction::KeepRaster,
                    "Keep as a raster layer (edit pixels)",
                );
                if dialog.action == RasterImportAction::Trace {
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label("Color");
                        egui::ComboBox::from_id_salt("cutbear_import_trace_mode")
                            .width(150.0)
                            .selected_text(dialog.trace.mode.label())
                            .show_ui(ui, |ui| {
                                for mode in RasterTraceMode::ALL {
                                    ui.selectable_value(
                                        &mut dialog.trace.mode,
                                        mode,
                                        mode.label(),
                                    );
                                }
                            });
                    });
                    ui.add(
                        egui::Slider::new(&mut dialog.trace.threshold, 0..=255)
                            .text("Threshold"),
                    );
                    ui.label(
                        RichText::new(match dialog.trace.mode {
                            RasterTraceMode::Dark => {
                                "Keeps dark pixels. Use for black artwork on light or transparent media."
                            }
                            RasterTraceMode::Light => {
                                "Keeps light pixels. Use for white or pale artwork on dark media."
                            }
                            RasterTraceMode::Alpha => {
                                "Keeps opaque pixels. Use for transparent PNGs and logos."
                            }
                        })
                        .small()
                        .color(look::muted(ui)),
                    );
                    ui.label(
                        RichText::new(
                            "The source image is fitted to the project first, then traced at document resolution.",
                        )
                        .small()
                        .color(look::muted(ui)),
                    );
                } else if dialog.action == RasterImportAction::TraceColours {
                    ui.add_space(4.0);
                    ui.add(
                        egui::Slider::new(
                            &mut dialog.colours,
                            MIN_TRACE_COLOURS..=MAX_TRACE_COLOURS,
                        )
                        .text("Colours"),
                    );
                    ui.label(
                        RichText::new(
                            "Each colour becomes its own editable layer with that fill, so black and gold cut as separate vinyl jobs. White and transparent pixels are treated as the page.",
                        )
                        .small()
                        .color(look::muted(ui)),
                    );
                } else {
                    ui.label(
                        RichText::new(
                            "The image stays editable on the Image page, where you can select, light, filter, zoom, scale, rotate, and crop its pixels. When it is final, use Cut → Source → Active layer trace to cut its paths.",
                        )
                        .small()
                        .color(look::muted(ui)),
                    );
                }
                if dialog.action != RasterImportAction::KeepRaster {
                    ui.add_space(6.0);
                    ui.checkbox(
                        &mut dialog.hide_source,
                        "Hide the source image after tracing",
                    );
                    ui.label(
                        RichText::new(
                            "The source image stays in the project and is ignored by the cut.",
                        )
                        .small()
                        .color(look::muted(ui)),
                    );
                }
                if let Some(error) = &dialog.error {
                    ui.label(RichText::new(error).color(ERROR));
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui
                        .button(if dialog.source_layer.is_some() {
                            "Apply"
                        } else {
                            "Import"
                        })
                        .clicked()
                    {
                        import = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            });
        if cancel {
            dialog.open = false;
        }
        if !window_open {
            dialog.open = false;
        }
        if use_companion {
            dialog.open = false;
            let companion = dialog.companion.take();
            let loaded_image = dialog.source_layer.take();
            let slot = dialog.slot;
            let slots = dialog.slots;
            self.raster_import = dialog;
            if let Some(companion) = companion {
                if loaded_image.is_some() {
                    // The image was opened as this project; the companion
                    // holds the curves, so it becomes the project instead.
                    self.open_path(&companion);
                } else {
                    self.add_artwork_in_slot(companion, slot, slots);
                }
            }
            self.pump_pending_artwork();
            return;
        }
        self.raster_import = dialog;
        if import {
            self.commit_raster_import();
            if self.raster_import.error.is_none() {
                self.raster_import.open = false;
            }
        }
        if !self.raster_import.open {
            self.pump_pending_artwork();
        }
    }

    /// Opens the New Project dialog with its existing size converted into the
    /// units currently chosen in Settings. The dialog stores its numbers in
    /// whatever unit is selected, so switching the app to inches and opening
    /// it must not reinterpret 300 x 500 mm as 300 x 500 inches.
    fn open_new_project_dialog(&mut self) {
        let units = self.settings.units;
        let previous = self.new_project.units;
        if previous != units {
            let width_mm = previous
                .to_mm(self.new_project.width)
                .clamp(1.0, MAX_VINYL_WIDTH_MM.min(MAX_NEW_PROJECT_MM));
            let height_mm = previous
                .to_mm(self.new_project.height)
                .clamp(1.0, MAX_NEW_PROJECT_MM);
            self.new_project.width = units.from_mm(width_mm);
            self.new_project.height = units.from_mm(height_mm);
            self.new_project.units = units;
        }
        self.new_project.open = true;
        self.new_project.error = None;
    }

    fn create_new_project(&mut self) {
        let name = self.new_project.name.trim().to_string();
        let width_mm = self.new_project.units.to_mm(self.new_project.width);
        let height_mm = self.new_project.units.to_mm(self.new_project.height);
        if name.is_empty() {
            self.new_project.error = Some("Give the project a name".to_string());
            return;
        }
        if !width_mm.is_finite()
            || !height_mm.is_finite()
            || !(1.0..=MAX_VINYL_WIDTH_MM.min(MAX_NEW_PROJECT_MM)).contains(&width_mm)
            || !(1.0..=MAX_NEW_PROJECT_MM).contains(&height_mm)
        {
            let units = self.new_project.units;
            self.new_project.error = Some(format!(
                "Use a width from 1 to {} and a height from 1 to {}",
                units.format_length(MAX_VINYL_WIDTH_MM.min(MAX_NEW_PROJECT_MM)),
                units.format_length(MAX_NEW_PROJECT_MM)
            ));
            return;
        }

        if let Some(error) = self.new_project.resolution_error() {
            self.new_project.error = Some(error);
            return;
        }
        // The guard above proves both edges fit the canvas model, so the
        // pixel size converts without a silent clamp.
        let (width, height) = self
            .new_project
            .canvas_px()
            .expect("a validated canvas has a pixel size");
        let mut doc = CanvasDoc::new_blank(name.clone(), width as u32, height as u32, None);
        doc.dpi = self.new_project.resolution.dpi();
        self.doc = Some(doc);
        self.doc_path = None;
        self.doc_sequence = self.doc_sequence.saturating_add(1);
        self.view = AppView::Image;
        self.artwork_family = ArtworkFamily::Raster;
        // Open ready to draw: the brush is chosen, so the first drag on the new
        // sheet paints instead of selecting, while the inspector still shows
        // the layer stack.
        self.design.set_image_tool(ImageTool::Brush);
        self.image_preview = ImagePreview::default();
        self.design.clear_image_feedback();
        self.design.open_tab(InspectorTab::Layers);
        self.autosave
            .begin_new(self.doc.as_ref().expect("new project"));
        self.cut.reset_for_document();
        let vinyl = self.cut.vinyl;
        self.cut.set_vinyl(vinyl);
        self.prepare_cut_for_document();
        self.new_project.open = false;
        self.new_project.error = None;
        let units = self.new_project.units;
        let px_per_mm = self.new_project.resolution.px_per_mm();
        self.status = Some(format!(
            "Created {name}: {} at {px_per_mm:.0} px/mm ({width} × {height} px)",
            units.format_pair(width_mm, height_mm)
        ));
    }

    fn show_new_project_dialog(&mut self, ctx: &egui::Context) {
        if !self.new_project.open {
            return;
        }
        let mut dialog = self.new_project.clone();
        let mut window_open = dialog.open;
        let old_units = dialog.units;
        let mut create = false;
        let mut cancel = false;
        egui::Window::new("New Project")
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .open(&mut window_open)
            .show(ctx, |ui| {
                ui.set_min_width(360.0);
                ui.label("Name");
                ui.text_edit_singleline(&mut dialog.name);
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label("Preset");
                    egui::ComboBox::from_id_salt("cutbear_new_project_preset")
                        .width(220.0)
                        .selected_text(dialog.preset.label())
                        .show_ui(ui, |ui| {
                            for preset in CanvasPreset::ALL {
                                let text = match preset.size_mm() {
                                    Some((width_mm, height_mm)) => format!(
                                        "{} — {}",
                                        preset.label(),
                                        dialog.units.format_pair(width_mm, height_mm)
                                    ),
                                    None => preset.label().to_string(),
                                };
                                if ui
                                    .selectable_label(dialog.preset == preset, text)
                                    .clicked()
                                {
                                    dialog.apply_preset(preset);
                                    ui.close();
                                }
                            }
                        });
                });
                canvas_preview(
                    ui,
                    dialog.units.to_mm(dialog.width),
                    dialog.units.to_mm(dialog.height),
                    dialog.units,
                );
                ui.add_space(2.0);
                ui.horizontal(|ui| {
                    let max_width = dialog
                        .units
                        .from_mm(MAX_VINYL_WIDTH_MM.min(MAX_NEW_PROJECT_MM));
                    let max_height = dialog.units.from_mm(MAX_NEW_PROJECT_MM);
                    let speed = if dialog.units == CutUnits::Inches {
                        0.1
                    } else {
                        1.0
                    };
                    ui.label("Width");
                    let width = ui.add(
                        egui::DragValue::new(&mut dialog.width)
                            .range(dialog.units.from_mm(1.0)..=max_width)
                            .speed(speed)
                            .max_decimals(if dialog.units == CutUnits::Inches { 3 } else { 1 })
                            .suffix(dialog.units.suffix()),
                    );
                    ui.label("x");
                    let height = ui.add(
                        egui::DragValue::new(&mut dialog.height)
                            .range(dialog.units.from_mm(1.0)..=max_height)
                            .speed(speed)
                            .max_decimals(if dialog.units == CutUnits::Inches { 3 } else { 1 })
                            .suffix(dialog.units.suffix()),
                    );
                    if width.changed() || height.changed() {
                        dialog.preset = CanvasPreset::Custom;
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("Detail");
                    egui::ComboBox::from_id_salt("cutbear_new_project_resolution")
                        .width(170.0)
                        .selected_text(dialog.resolution.label())
                        .show_ui(ui, |ui| {
                            for resolution in CanvasResolution::ALL {
                                ui.selectable_value(
                                    &mut dialog.resolution,
                                    resolution,
                                    resolution.label(),
                                );
                            }
                        });
                    if let Some((width, height)) = dialog.canvas_px() {
                        ui.label(
                            RichText::new(format!(
                                "{width} × {height} px · {:.1} MP",
                                (width as f64 * height as f64) / 1_000_000.0
                            ))
                            .small()
                            .color(look::muted(ui)),
                        );
                    }
                });
                if let Some(error) = dialog.resolution_error() {
                    ui.label(RichText::new(error).small().color(ERROR));
                } else {
                    ui.label(
                        RichText::new(dialog.resolution.hint())
                            .small()
                            .color(look::muted(ui)),
                    );
                }
                ui.horizontal(|ui| {
                    ui.label("Units");
                    egui::ComboBox::from_id_salt("cutbear_new_project_units")
                        .selected_text(dialog.units.label())
                        .show_ui(ui, |ui| {
                            ui.selectable_value(
                                &mut dialog.units,
                                CutUnits::Millimeters,
                                "Millimetres",
                            );
                            ui.selectable_value(
                                &mut dialog.units,
                                CutUnits::Inches,
                                "Inches",
                            );
                        });
                    ui.add_space(8.0);
                    ui.label("Orientation");
                    let portrait = dialog.height > dialog.width;
                    let mut flip = None;
                    if ui.selectable_label(portrait, "Portrait").clicked() && !portrait {
                        flip = Some(true);
                    }
                    if ui.selectable_label(!portrait, "Landscape").clicked() && portrait {
                        flip = Some(false);
                    }
                    if let Some(portrait) = flip {
                        let long = dialog.width.max(dialog.height);
                        let short = dialog.width.min(dialog.height);
                        (dialog.width, dialog.height) = if portrait {
                            (short, long)
                        } else {
                            (long, short)
                        };
                        dialog.preset = CanvasPreset::Custom;
                    }
                });
                ui.horizontal(|ui| {
                    let width_mm = self.cut.layout.media_width_mm;
                    let height_mm = self.cut.layout.media_height_mm;
                    if ui
                        .button(format!(
                            "Match vinyl cut area ({})",
                            dialog.units.format_pair(width_mm, height_mm)
                        ))
                        .on_hover_text(
                            "Fill the canvas with the vinyl cut area from the cutter panel, so artwork is arranged on the sheet itself",
                        )
                        .clicked()
                    {
                        dialog.width = dialog.units.from_mm(width_mm);
                        dialog.height = dialog.units.from_mm(height_mm);
                        dialog.preset = CanvasPreset::Custom;
                    }
                });
                if let Some(error) = &dialog.error {
                    ui.label(RichText::new(error).color(ERROR));
                }
                ui.label(
                    RichText::new(
                        "Creates a transparent canvas at the size shown. Draw with the vector tools, or add artwork from the header.",
                    )
                    .small()
                    .color(look::muted(ui)),
                );
                ui.add_space(8.0);
                let ready = dialog.resolution_error().is_none();
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(ready, egui::Button::new("Create"))
                        .clicked()
                    {
                        create = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            });
        if cancel {
            window_open = false;
        }
        if dialog.units != old_units {
            let width_mm = old_units.to_mm(dialog.width);
            let height_mm = old_units.to_mm(dialog.height);
            dialog.width = dialog.units.from_mm(width_mm);
            dialog.height = dialog.units.from_mm(height_mm);
        }
        dialog.open = window_open;
        self.new_project = dialog;
        if create {
            self.create_new_project();
        }
    }

    /// Opens `path` and reports whether it became the current document.
    fn open_path(&mut self, path: &Path) -> bool {
        let extension = path
            .extension()
            .and_then(|value| value.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        if let Err(error) = check_import_file(path, "artwork") {
            self.status = Some(format!("Open failed: {error}"));
            return false;
        }
        let mut import_warnings = Vec::new();
        let result = match extension.as_str() {
            "rpsd" => load_rpsd_file(path),
            "psd" | "svg" => import_svg_or_psd_with_timeout(path),
            "dxf" => load_dxf(path).map(|imported| {
                import_warnings = imported.warnings;
                imported.doc
            }),
            "pdf" | "ai" => load_pdf(path).map(|imported| {
                import_warnings = imported.warnings;
                imported.doc
            }),
            "eps" | "ps" => load_eps(path).map(|imported| {
                import_warnings = imported.warnings;
                imported.doc
            }),
            _ => load_image_file(path),
        };
        if is_raster_path(path)
            && let Some(companion) = vector_companion(path)
        {
            import_warnings.push(format!(
                "{} has a vector companion; open {} to cut its true curves",
                path.display(),
                companion.display()
            ));
        }
        match result {
            Ok(mut doc) => {
                let colour_layers = if extension == "svg" {
                    split_svg_colour_layers(&mut doc)
                } else {
                    0
                };
                self.doc = Some(doc);
                self.doc_path = Some(path.to_path_buf());
                self.doc_sequence = self.doc_sequence.saturating_add(1);
                self.view = AppView::Image;
                self.image_preview = ImagePreview::default();
                self.design.clear_image_feedback();
                self.autosave
                    .begin_saved(self.doc.as_mut().expect("opened document"));
                self.cut.reset_for_document();
                self.prepare_cut_for_document();
                let mut status = if import_warnings.is_empty() {
                    format!("Opened {}", path.display())
                } else {
                    format!(
                        "Opened {} with {} warning(s): {}",
                        path.display(),
                        import_warnings.len(),
                        import_warnings.join("; ")
                    )
                };
                if colour_layers > 0 {
                    status.push_str(&format!(" · {colour_layers} colour layers"));
                }
                if let Err(error) = self.recent.record(path) {
                    status = format!("{status}; {error}");
                }
                if is_raster_path(path)
                    && self.doc.as_ref().is_some_and(|doc| {
                        doc.layer(doc.active_layer_id)
                            .is_some_and(|layer| matches!(layer.kind, LayerKind::Raster(_)))
                    })
                {
                    self.design.open_tab(InspectorTab::Image);
                } else {
                    self.design.open_tab(InspectorTab::Layers);
                }
                self.status = Some(status);
                true
            }
            Err(error) => {
                self.status = Some(format!("Open failed: {error}"));
                false
            }
        }
    }

    /// Polls the watched spool and opens a stable file when the project is
    /// clean. A dirty project, an open dialog, or a running cut keeps the
    /// file waiting instead of discarding the operator's work.
    fn poll_spool_at(&mut self, now: Instant) -> bool {
        if let Some(error) = self.spool.take_error() {
            self.status = Some(error);
        }
        let Some(path) = self.spool.poll(now) else {
            return false;
        };
        let reason = if self.new_project.open || self.raster_import.open {
            Some("close the open dialog")
        } else if self.cut.is_running() {
            Some("wait for the current cut to finish")
        } else if self
            .doc
            .as_ref()
            .is_some_and(|doc| self.autosave.is_dirty(doc))
        {
            Some("save the current project")
        } else {
            None
        };
        if let Some(reason) = reason {
            let waiting = format!(
                "Spooled {} is waiting; {reason} to open it.",
                path.display()
            );
            if self.status.as_deref() != Some(waiting.as_str()) {
                self.status = Some(waiting);
            }
            self.spool.defer(path, now);
            return false;
        }

        let opened = self.open_path(&path);
        match self.spool.finish(&path, opened) {
            Ok(moved) => {
                if opened {
                    self.doc_path = Some(moved);
                } else {
                    let previous = self.status.take();
                    self.status = Some(match previous {
                        Some(status) => {
                            format!("{status}; spooled file moved to {}", moved.display())
                        }
                        None => format!("Spooled file moved to {}", moved.display()),
                    });
                }
            }
            Err(error) => {
                let previous = self.status.take();
                self.status = Some(match previous {
                    Some(status) => format!("{status}; {error}"),
                    None => error,
                });
            }
        }
        opened
    }

    fn reload_document(&mut self) {
        if let Some(path) = self.doc_path.clone() {
            self.open_path(&path);
        }
    }

    /// Retries a disappearing serial port on a worker thread, then starts
    /// the encoded job. The panel stays responsive and receives progress
    /// events; the job handle is adopted on the UI thread.
    fn start_serial_connect<F>(
        &mut self,
        port: PathBuf,
        profile: CutterProfile,
        resumed: Option<(usize, usize)>,
        query: bool,
        build: F,
    ) where
        F: FnOnce(SerialTransport, &str) -> Result<ConnectEvent, String> + Send + 'static,
    {
        let port_label = port.display().to_string();
        let initial = match resumed {
            Some((completed, total)) => {
                format!("Reopening {port_label} to resume after path {completed} of {total}...")
            }
            None => format!("Opening {port_label}..."),
        };
        self.cut.set_connecting(initial.clone());
        self.status = Some(initial);
        let serial = profile.serial;
        let thread_port = port.clone();
        let thread_label = port_label.clone();
        let (tx, rx) = mpsc::channel();
        let spawn = std::thread::Builder::new()
            .name("cutbear-connect".to_string())
            .spawn(move || {
                let mut last_error = String::new();
                for attempt in 1..=SERIAL_OPEN_ATTEMPTS {
                    let opening = format!(
                        "Opening {thread_label} (attempt {attempt} of {SERIAL_OPEN_ATTEMPTS})..."
                    );
                    if tx.send(ConnectEvent::Status(opening)).is_err() {
                        return;
                    }
                    match SerialTransport::open(&thread_port, serial) {
                        Ok(transport) => {
                            if attempt > 1
                                && tx
                                    .send(ConnectEvent::Status(format!(
                                        "Reconnected to {thread_label}"
                                    )))
                                    .is_err()
                            {
                                return;
                            }
                            match build(transport, &thread_label) {
                                Ok(event) => {
                                    let _ = tx.send(event);
                                }
                                Err(message) => {
                                    let _ = tx.send(ConnectEvent::Failed { message, query });
                                }
                            }
                            return;
                        }
                        Err(error) => {
                            last_error = error.to_string();
                            if attempt < SERIAL_OPEN_ATTEMPTS {
                                if tx
                                    .send(ConnectEvent::Status(format!(
                                        "Waiting for {thread_label} (attempt {attempt} of {SERIAL_OPEN_ATTEMPTS}): {error}"
                                    )))
                                    .is_err()
                                {
                                    return;
                                }
                                std::thread::sleep(SERIAL_RETRY_DELAY);
                            }
                        }
                    }
                }
                let _ = tx.send(ConnectEvent::Failed {
                    message: format!(
                        "Could not open {thread_label} after {SERIAL_OPEN_ATTEMPTS} attempts: {last_error}"
                    ),
                    query,
                });
            });
        match spawn {
            Ok(_) => self.connect = Some(rx),
            Err(error) => {
                let message = format!("Could not start the connection worker: {error}");
                if query {
                    self.cut.set_cutter_status_error(message.clone());
                    self.cut.finish_status_query();
                } else {
                    self.cut.set_error(&message);
                }
                self.status = Some(message);
            }
        }
    }

    fn poll_connect(&mut self) {
        let Some(rx) = self.connect.take() else {
            return;
        };
        let event = match rx.try_recv() {
            Ok(event) => event,
            Err(TryRecvError::Empty) => {
                self.connect = Some(rx);
                return;
            }
            Err(TryRecvError::Disconnected) => {
                let message = "The cutter connection worker stopped without a result".to_string();
                self.cut.set_error(&message);
                self.status = Some(message);
                return;
            }
        };
        match event {
            ConnectEvent::Status(message) => {
                self.cut.set_connecting(message.clone());
                self.status = Some(message);
                self.connect = Some(rx);
            }
            ConnectEvent::Connected { job, port, resumed } => {
                if let Some((completed, total)) = resumed {
                    self.cut.set_resumed_job(job, completed, total);
                    self.status = Some(format!(
                        "Resumed after path {completed} of {total}; sending to {port}"
                    ));
                } else {
                    self.cut.set_job(job);
                    self.status = Some(format!("Sending cut to {port}"));
                }
            }
            ConnectEvent::Queried { port, condition } => {
                let label = condition.label().to_string();
                self.cut.set_cutter_condition(condition);
                self.cut.finish_status_query();
                self.status = Some(format!("Cutter is {label} ({port})"));
            }
            ConnectEvent::Failed { message, query } => {
                if query {
                    self.cut.set_cutter_status_error(message.clone());
                    self.cut.finish_status_query();
                } else {
                    self.cut.set_error(&message);
                }
                self.status = Some(message);
            }
        }
    }

    fn start_cut_job(
        &mut self,
        port: PathBuf,
        profile: CutterProfile,
        job: CutJob,
        completed_paths: usize,
    ) {
        if self.cut.is_running() || self.connect.is_some() {
            self.status = Some("A cut is already running".to_string());
            return;
        }
        self.start_serial_connect(port, profile, None, false, move |transport, port| {
            spawn_job_from(profile, job, completed_paths, transport)
                .map(|job| ConnectEvent::Connected {
                    job,
                    port: port.to_string(),
                    resumed: None,
                })
                .map_err(|error| format!("Could not start cut: {error}"))
        });
    }

    fn start_status_query(&mut self, port: PathBuf, profile: CutterProfile) {
        if self.cut.is_running() || self.connect.is_some() {
            self.status = Some("A cut or status query is already running".to_string());
            return;
        }
        let Some(query) = profile.status_query else {
            self.cut
                .set_cutter_status_error("no supported status query for this machine".to_string());
            return;
        };
        self.start_serial_connect(port, profile, None, true, move |mut transport, port| {
            transport
                .query_status(query)
                .map(|condition| ConnectEvent::Queried {
                    port: port.to_string(),
                    condition,
                })
                .map_err(|error| format!("Could not query cutter status: {error}"))
        });
    }

    fn poll_auto_resume(&mut self) {
        if self.connect.is_some() {
            return;
        }
        let Some(resume) = self.cut.take_resume_request() else {
            return;
        };
        let port = resume.port;
        let profile = resume.profile;
        let job = resume.job;
        let completed_paths = resume.completed_paths;
        let total_paths = resume.total_paths;
        self.start_serial_connect(
            port,
            profile,
            Some((completed_paths, total_paths)),
            false,
            move |transport, port| {
                spawn_job_from(profile, job, completed_paths, transport)
                    .map(|job| ConnectEvent::Connected {
                        job,
                        port: port.to_string(),
                        resumed: Some((completed_paths, total_paths)),
                    })
                    .map_err(|error| format!("Could not resume cut: {error}"))
            },
        );
    }

    fn start_cut_flow(&mut self, port: PathBuf, profile: CutterProfile, jobs: Vec<CutJob>) {
        if self.cut.is_running() || self.connect.is_some() {
            self.status = Some("A cut is already running".to_string());
            return;
        }
        self.start_serial_connect(port, profile, None, false, move |transport, port| {
            spawn_flow(profile, jobs, transport)
                .map(|job| ConnectEvent::Connected {
                    job,
                    port: port.to_string(),
                    resumed: None,
                })
                .map_err(|error| format!("Could not start cut: {error}"))
        });
    }

    fn export_selected_job(&mut self) {
        if !self.preview_ready_for_export() {
            return;
        }
        let Some(job) = self.cut.selected_job().cloned() else {
            self.status = Some("There is no cut job to export".to_string());
            return;
        };
        if self
            .cut
            .preflight
            .as_ref()
            .is_some_and(|report| report.has_errors())
        {
            self.status = Some("Resolve the preflight errors before exporting".to_string());
            return;
        }
        let profile = self.cut.profile();
        let encoded = match encode_protocol(profile.protocol, &profile, &job) {
            Ok(encoded) => encoded,
            Err(error) => {
                self.status = Some(format!("Export failed: {error}"));
                return;
            }
        };
        let extension = profile.protocol.key();
        let Some(path) = rfd::FileDialog::new()
            .add_filter(profile.protocol.short_label(), &[extension])
            .set_file_name(format!("cut.{extension}"))
            .save_file()
        else {
            return;
        };
        match fs::write(&path, encoded.as_bytes()) {
            Ok(()) => self.status = Some(format!("Exported {}", path.display())),
            Err(error) => self.status = Some(format!("Could not write export: {error}")),
        }
    }

    /// Whether a command that reads the document may run. A live adjustment or
    /// filter preview is throwaway pixels, so export waits for it to be
    /// applied or cancelled.
    fn preview_ready_for_export(&mut self) -> bool {
        if !self.design.image_preview_active() {
            return true;
        }
        self.status = Some("Apply or cancel the live image preview before exporting".to_string());
        false
    }

    /// Asks where to write an SVG and reports the result. Both exports share
    /// the dialog, the default name, and the status messages.
    fn save_svg(&mut self, svg: Result<String, String>) {
        let svg = match svg {
            Ok(svg) => svg,
            Err(error) => {
                self.status = Some(format!("Export failed: {error}"));
                return;
            }
        };
        let Some(path) = rfd::FileDialog::new()
            .add_filter("SVG vector", &["svg"])
            .set_file_name("artwork.svg")
            .save_file()
        else {
            return;
        };
        match fs::write(&path, svg.as_bytes()) {
            Ok(()) => self.status = Some(format!("Exported SVG {}", path.display())),
            Err(error) => self.status = Some(format!("Could not write SVG: {error}")),
        }
    }

    /// Saves the laid-out job's cut outlines as an editable SVG in millimetres,
    /// copies included. This is the sheet hand-off; no web or raster export is
    /// offered.
    fn export_selected_svg(&mut self) {
        if !self.preview_ready_for_export() {
            return;
        }
        let svg = self
            .cut
            .selected_job()
            .ok_or_else(|| "There is no vector artwork to export".to_string())
            .and_then(job_to_svg);
        self.save_svg(svg);
    }

    /// Saves the artwork itself as editable vector paths: one copy at its true
    /// size, without the sheet's copies, rotation, mirroring, tiling, or
    /// weeding. **Export Cut Job SVG...** is the export that keeps the layout.
    fn export_artwork_svg(&mut self) {
        if !self.preview_ready_for_export() {
            return;
        }
        let svg = match self.doc.as_ref() {
            Some(doc) => self
                .cut
                .artwork_plan(doc)
                .map_err(|error| error.to_string())
                .and_then(|plan| job_to_svg(&plan.job)),
            None => Err("Open or create a project before exporting artwork".to_string()),
        };
        self.save_svg(svg);
    }

    fn save_capture(
        &mut self,
        profile: CutterProfile,
        jobs: Vec<CutJob>,
        score: Option<CutterSettings>,
    ) {
        if self.design.image_preview_active() {
            self.status =
                Some("Apply or cancel the live image preview before capturing".to_string());
            return;
        }
        if jobs.is_empty() {
            self.status = Some("There is no cut job to capture".to_string());
            return;
        }
        if self
            .cut
            .preflight
            .as_ref()
            .is_some_and(|report| report.has_errors())
        {
            self.status = Some("Resolve the preflight errors before capturing".to_string());
            return;
        }
        let Some(path) = rfd::FileDialog::new()
            .add_filter("CutBear capture", &["capture"])
            .set_file_name("session.capture")
            .save_file()
        else {
            return;
        };
        match write_capture(&profile, &jobs, score, &path) {
            Ok(capture) => {
                let flow = match capture.flow {
                    CaptureFlow::Cut => "cut",
                    CaptureFlow::ScoreThenCut => "score + cut",
                };
                self.status = Some(format!(
                    "Saved {} ({}, {} bytes, {flow})",
                    path.display(),
                    capture.protocol.label(),
                    capture.stream.len()
                ));
            }
            Err(error) => self.status = Some(error),
        }
    }

    /// Saves the open project, asking for a path when there is none yet or the
    /// operator asked for another location.
    fn save_project(&mut self, choose_path: bool) {
        let Some(doc) = self.doc.as_ref() else {
            self.status = Some("Nothing is open to save".to_string());
            return;
        };
        let path = match self.doc_path.clone() {
            Some(path) if !choose_path => path,
            _ => {
                let chosen = rfd::FileDialog::new()
                    .add_filter("CutBear project", &["rpsd"])
                    .set_file_name(format!("{}.rpsd", doc.name))
                    .save_file();
                let Some(path) = chosen else {
                    return;
                };
                path
            }
        };
        if let Err(error) = self.save_project_to(&path) {
            self.status = Some(format!("Save failed: {error}"));
        }
    }

    /// Writes the open project to `path` and marks it saved, so the recovery
    /// slot for this instance is released rather than restored later.
    fn save_project_to(&mut self, path: &Path) -> Result<(), String> {
        let Some(doc) = self.doc.as_mut() else {
            return Err("nothing is open to save".to_string());
        };
        save_rpsd_file(doc, path)?;
        let discarded_preview = self.design.image_preview_active();
        if discarded_preview {
            self.design.clear_image_preview();
        }
        self.autosave.begin_saved(doc);
        self.doc_path = Some(path.to_path_buf());
        let mut status = format!("Saved {}", path.display());
        if discarded_preview {
            status.push_str("; the live preview was not applied");
        }
        if let Err(error) = self.recent.record(path) {
            status = format!("{status}; {error}");
        }
        self.status = Some(status);
        Ok(())
    }

    /// Crops the canvas around the artwork the job will cut or score, so a
    /// project with wide margins becomes a sheet that matches its job. Layers
    /// marked Ignore in the cutter panel keep their margins, exactly as they stay
    /// out of the cut. The cut geometry is unchanged; only the canvas and every
    /// layer's offset move.
    fn trim_canvas_to_artwork(&mut self) {
        let Some(doc) = self.doc.as_mut() else {
            self.status = Some("Open or create a project before trimming".to_string());
            return;
        };
        // The panel's roles decide what the job contains, so they decide what
        // the sheet is trimmed around: an ignored layer keeps its margins, a
        // scored one is part of the artwork.
        let selected: Vec<LayerId> = cut_layers(doc)
            .into_iter()
            .filter(|layer| layer.visible && layer.cuttable && self.cut.layer_role(layer.id).cuts())
            .map(|layer| layer.id)
            .collect();
        let Some(rect) = cut_artwork_bounds(doc, &selected) else {
            self.status = Some("There is no artwork on the cut layers to trim to".to_string());
            return;
        };
        if rect.x == 0 && rect.y == 0 && rect.w == doc.width && rect.h == doc.height {
            self.status = Some("The canvas already matches the artwork".to_string());
            return;
        }
        let before_width = doc.width;
        let before_height = doc.height;
        if doc.crop_document(rect, false) {
            self.status = Some(format!(
                "Trimmed the canvas from {before_width}×{before_height} to {}×{} px",
                doc.width, doc.height
            ));
        } else {
            self.status = Some("The canvas could not be trimmed".to_string());
        }
    }

    /// Turns every layer and the sheet itself, from the Image menu or page.
    fn rotate_canvas(&mut self, quarter_turns: i32) {
        let Some(doc) = self.doc.as_mut() else {
            self.status = Some("Open or create a project before rotating the canvas".to_string());
            return;
        };
        let before = (doc.width, doc.height);
        if doc.rotate_canvas(quarter_turns) {
            self.cut.layout_changed();
            self.view = AppView::Image;
            self.status = Some(format!(
                "Rotated the canvas from {}×{} to {}×{} px",
                before.0, before.1, doc.width, doc.height
            ));
        } else {
            self.status = Some("The canvas could not be rotated".to_string());
        }
    }

    /// Mirrors every layer and the sheet itself.
    fn flip_canvas(&mut self, horizontal: bool) {
        let Some(doc) = self.doc.as_mut() else {
            self.status = Some("Open or create a project before flipping the canvas".to_string());
            return;
        };
        if doc.flip_canvas(horizontal) {
            self.cut.layout_changed();
            self.view = AppView::Image;
            self.status = Some(if horizontal {
                "Flipped the canvas horizontally".to_string()
            } else {
                "Flipped the canvas vertically".to_string()
            });
        } else {
            self.status = Some("The canvas could not be flipped".to_string());
        }
    }

    /// Crops the sheet to the active image's own pixels, a quick way to remove
    /// the transparent border around a placed logo or scan. Undo restores it.
    fn crop_canvas_to_selected_image(&mut self) {
        let Some(doc) = self.doc.as_mut() else {
            self.status = Some("Open or create a project before cropping".to_string());
            return;
        };
        let id = doc.active_layer_id;
        if doc
            .layer(id)
            .is_none_or(|layer| !matches!(layer.kind, LayerKind::Raster(_)))
        {
            self.status = Some("Select an image layer to crop the canvas to it".to_string());
            return;
        }
        let Some(bounds) = doc
            .layer(id)
            .and_then(|layer| layer.as_raster())
            .and_then(raster_non_empty_bounds)
        else {
            self.status = Some("This image has no pixels to crop to".to_string());
            return;
        };
        if bounds.x == 0 && bounds.y == 0 && bounds.w == doc.width && bounds.h == doc.height {
            self.status = Some("The canvas already matches this image".to_string());
            return;
        }
        if doc.crop_document(bounds, true) {
            self.cut.layout_changed();
            self.design.open_tab(InspectorTab::Image);
            self.view = AppView::Image;
            self.status = Some(format!(
                "Cropped the canvas to {}×{} px; Ctrl+Z restores the sheet",
                doc.width, doc.height
            ));
        } else {
            self.status = Some("The canvas could not be cropped to the image".to_string());
        }
    }

    fn handle_action(&mut self, action: CutBearAction) {
        match action {
            CutBearAction::None | CutBearAction::OpenInCutBear => {}
            CutBearAction::AddArtwork => self.add_artwork_dialog(),
            CutBearAction::QueryStatus { port, profile } => {
                self.start_status_query(port, profile);
            }
            CutBearAction::Send { port, profile, job } => {
                self.start_cut_job(port, profile, job, 0);
            }
            CutBearAction::Resume {
                port,
                profile,
                job,
                completed_paths,
            } => {
                self.start_cut_job(port, profile, job, completed_paths);
            }
            CutBearAction::SendFlow {
                port,
                profile,
                jobs,
            } => {
                self.start_cut_flow(port, profile, jobs);
            }
            CutBearAction::Capture {
                profile,
                jobs,
                score,
            } => self.save_capture(profile, jobs, score),
            CutBearAction::Pause => self.cut.pause(),
            CutBearAction::ContinueJob => self.cut.resume(),
            CutBearAction::Cancel => self.cut.cancel(),
            CutBearAction::CancelBatch => self.cut.cancel_batch(),
            CutBearAction::SelectArea => {
                let raster = self.doc.as_ref().is_some_and(|doc| {
                    doc.layer(doc.active_layer_id)
                        .is_some_and(|layer| matches!(layer.kind, LayerKind::Raster(_)))
                });
                if raster {
                    self.view = AppView::Image;
                    self.design.open_tab(InspectorTab::Image);
                    self.status = Some(
                        "Drag on the image to select an area; Shift adds and Alt subtracts"
                            .to_string(),
                    );
                } else {
                    self.status =
                        Some("Select an image layer to make a pixel selection".to_string());
                }
            }
            CutBearAction::SelectArtwork => {
                self.status = Some(
                    "Select a layer in Layers; image pixels support a dragged marquee selection"
                        .to_string(),
                );
            }
            CutBearAction::ClearSelection => {
                let changed = self.doc.as_mut().is_some_and(|doc| doc.deselect());
                if changed {
                    self.cut.layout_changed();
                    self.status = Some("Cleared the selection".to_string());
                } else {
                    self.status = Some("There is no selection to clear".to_string());
                }
            }
            CutBearAction::ShowEssentials => {}
            CutBearAction::OpenSettings => {
                self.settings_open = true;
            }
        }
    }

    /// The top menu row is the map of the app: every file, object, type, view,
    /// and help command sits here, so the toolbars can stay short and quiet.
    fn show_menu_bar(&mut self, ui: &mut egui::Ui) -> ShellRequest {
        let mut request = ShellRequest::default();
        let has_doc = self.doc.is_some();
        let can_crop = match (&self.doc, &mut self.design) {
            (Some(doc), design) => design.active_image_bounds(doc).is_some_and(|bounds| {
                !(bounds.x == 0 && bounds.y == 0 && bounds.w == doc.width && bounds.h == doc.height)
            }),
            _ => false,
        };
        let can_object = self.doc.as_ref().is_some_and(|doc| {
            let id = doc.active_layer_id;
            doc.layer(id).is_some() && !doc.is_background_locked(id)
        });
        let can_delete = can_object && self.doc.as_ref().is_some_and(|doc| doc.layers.len() > 1);
        let has_selection = self
            .doc
            .as_ref()
            .is_some_and(|doc| !doc.selection.is_empty());
        ui.horizontal(|ui| {
            ui.spacing_mut().button_padding = vec2(7.0, 3.0);
            ui.label(
                RichText::new("CutBear")
                    .size(17.0)
                    .strong()
                    .color(look::accent(ui)),
            );
            ui.add_space(4.0);
            ui.menu_button("File", |ui| {
                if ui.button("New Project...").clicked() {
                    request.new = true;
                    ui.close();
                }
                if ui
                    .add(egui::Button::new("Open Project...").shortcut_text("Ctrl+O"))
                    .clicked()
                {
                    request.open = true;
                    ui.close();
                }
                if ui
                    .button("Load Image...")
                    .on_hover_text("Open an image to edit pixels and trace it into cut paths")
                    .clicked()
                {
                    request.image = true;
                    ui.close();
                }
                ui.separator();
                if ui
                    .add_enabled(
                        has_doc,
                        egui::Button::new("Save Project").shortcut_text("Ctrl+S"),
                    )
                    .clicked()
                {
                    request.save = true;
                    ui.close();
                }
                if ui
                    .add_enabled(
                        has_doc,
                        egui::Button::new("Save As...").shortcut_text("Ctrl+Shift+S"),
                    )
                    .clicked()
                {
                    request.save_as = true;
                    ui.close();
                }
                if ui
                    .add_enabled(has_doc, egui::Button::new("Add Artwork..."))
                    .clicked()
                {
                    request.add_artwork = true;
                    ui.close();
                }
                if ui
                    .add_enabled(
                        has_doc && self.doc_path.is_some(),
                        egui::Button::new("Reload from Disk"),
                    )
                    .clicked()
                {
                    request.reload = true;
                    ui.close();
                }
                ui.separator();
                if ui
                    .add_enabled(has_doc, egui::Button::new("Trim to Artwork"))
                    .clicked()
                {
                    request.trim = true;
                    ui.close();
                }
                if ui
                    .add_enabled(has_doc, egui::Button::new("Export Artwork SVG..."))
                    .on_hover_text(
                        "Save the artwork itself as editable vector paths, one copy at its true size",
                    )
                    .clicked()
                {
                    request.export_artwork_svg = true;
                    ui.close();
                }
                if ui
                    .add_enabled(has_doc, egui::Button::new("Export Cut Job SVG..."))
                    .on_hover_text("Save the laid-out cut outlines, copies included")
                    .clicked()
                {
                    request.export_svg = true;
                    ui.close();
                }
                if ui
                    .add_enabled(has_doc, egui::Button::new("Export Cutter File..."))
                    .on_hover_text("Save HPGL, GPGL, or DMPL for the cutter")
                    .clicked()
                {
                    request.export = true;
                    ui.close();
                }
                ui.separator();
                if ui.button("Settings...").clicked() {
                    request.settings = true;
                    ui.close();
                }
            });
            ui.menu_button("Edit", |ui| {
                let undo = self.doc.as_ref().is_some_and(|doc| doc.history.can_undo());
                let redo = self.doc.as_ref().is_some_and(|doc| doc.history.can_redo());
                if ui
                    .add_enabled(undo, egui::Button::new("Undo").shortcut_text("Ctrl+Z"))
                    .clicked()
                {
                    request.undo = true;
                    ui.close();
                }
                if ui
                    .add_enabled(
                        redo,
                        egui::Button::new("Redo").shortcut_text("Ctrl+Shift+Z"),
                    )
                    .clicked()
                {
                    request.redo = true;
                    ui.close();
                }
            });
            ui.menu_button("Image", |ui| {
                if ui
                    .add_enabled(has_doc, egui::Button::new("Image Editor..."))
                    .on_hover_text("Open the Image page for the active raster layer")
                    .clicked()
                {
                    request.tab = Some(InspectorTab::Image);
                    ui.close();
                }
                ui.menu_button("Adjustments", |ui| {
                    for adjustment in ImageAdjustment::ALL {
                        if ui
                            .add_enabled(has_doc, egui::Button::new(adjustment.label()))
                            .clicked()
                        {
                            request.image_adjustment = Some(adjustment);
                            request.tab = Some(InspectorTab::Image);
                            ui.close();
                        }
                    }
                });
                ui.separator();
                if ui
                    .add_enabled(has_doc, egui::Button::new("Rotate Canvas 90° Left"))
                    .clicked()
                {
                    request.canvas_rotate = Some(-1);
                    ui.close();
                }
                if ui
                    .add_enabled(has_doc, egui::Button::new("Rotate Canvas 90° Right"))
                    .clicked()
                {
                    request.canvas_rotate = Some(1);
                    ui.close();
                }
                if ui
                    .add_enabled(has_doc, egui::Button::new("Rotate Canvas 180°"))
                    .clicked()
                {
                    request.canvas_rotate = Some(2);
                    ui.close();
                }
                ui.separator();
                if ui
                    .add_enabled(has_doc, egui::Button::new("Flip Canvas Horizontal"))
                    .clicked()
                {
                    request.canvas_flip = Some(true);
                    ui.close();
                }
                if ui
                    .add_enabled(has_doc, egui::Button::new("Flip Canvas Vertical"))
                    .clicked()
                {
                    request.canvas_flip = Some(false);
                    ui.close();
                }
                if ui
                    .add_enabled(can_crop, egui::Button::new("Crop Canvas to Image"))
                    .on_hover_text("Crop the sheet to the active image layer's pixels")
                    .clicked()
                {
                    request.crop_to_image = true;
                    ui.close();
                }
            });
            ui.menu_button("Layer", |ui| {
                if ui
                    .add_enabled(can_object, egui::Button::new("Duplicate"))
                    .on_hover_text("Copy the selected object above it")
                    .clicked()
                {
                    request.duplicate = true;
                    ui.close();
                }
                if ui
                    .add_enabled(can_object, egui::Button::new("Bring Forward"))
                    .clicked()
                {
                    request.forward = true;
                    ui.close();
                }
                if ui
                    .add_enabled(can_object, egui::Button::new("Send Backward"))
                    .clicked()
                {
                    request.backward = true;
                    ui.close();
                }
                ui.separator();
                if ui
                    .add_enabled(can_delete, egui::Button::new("Delete Object"))
                    .clicked()
                {
                    request.delete = true;
                    ui.close();
                }
                ui.separator();
                if ui
                    .add_enabled(has_doc, egui::Button::new("Type Tool..."))
                    .on_hover_text("Open the Type inspector and put the caret in the words field")
                    .clicked()
                {
                    request.focus_type = true;
                    ui.close();
                }
                if ui
                    .add_enabled(has_doc, egui::Button::new("Type Inspector"))
                    .clicked()
                {
                    request.tab = Some(InspectorTab::Type);
                    ui.close();
                }
            });
            ui.menu_button("Select", |ui| {
                if ui
                    .add_enabled(has_doc, egui::Button::new("Select All Pixels"))
                    .on_hover_text(
                        "Select the whole image for adjustments, filters, brush, and fill",
                    )
                    .clicked()
                {
                    request.select_all = true;
                    request.tab = Some(InspectorTab::Image);
                    ui.close();
                }
                if ui
                    .add_enabled(has_selection, egui::Button::new("Deselect"))
                    .clicked()
                {
                    request.deselect = true;
                    ui.close();
                }
                if ui
                    .add_enabled(has_selection, egui::Button::new("Crop Canvas to Selection"))
                    .on_hover_text("Crop the sheet to the selected pixels; Ctrl+Z restores it")
                    .clicked()
                {
                    request.crop_to_selection = true;
                    ui.close();
                }
            });
            ui.menu_button("Filter", |ui| {
                for filter in ImageFilter::ALL {
                    if ui
                        .add_enabled(has_doc, egui::Button::new(filter.label()))
                        .clicked()
                    {
                        request.image_filter = Some(filter);
                        request.tab = Some(InspectorTab::Image);
                        ui.close();
                    }
                }
            });
            ui.menu_button("View", |ui| {
                for view in [AppView::Image, AppView::Cut] {
                    if ui
                        .selectable_label(self.view == view, view.label())
                        .clicked()
                    {
                        request.view = Some(view);
                        ui.close();
                    }
                }
                ui.separator();
                if ui
                    .add(egui::Button::new("Zoom In").shortcut_text("Ctrl++"))
                    .clicked()
                {
                    self.image_preview.zoom_request = Some(CanvasZoom::In);
                    ui.close();
                }
                if ui
                    .add(egui::Button::new("Zoom Out").shortcut_text("Ctrl+-"))
                    .clicked()
                {
                    self.image_preview.zoom_request = Some(CanvasZoom::Out);
                    ui.close();
                }
                if ui
                    .add(egui::Button::new("Fit on Screen").shortcut_text("Ctrl+0"))
                    .clicked()
                {
                    self.image_preview.zoom_request = Some(CanvasZoom::Fit);
                    ui.close();
                }
                if ui
                    .add(egui::Button::new("Actual Pixels (100%)").shortcut_text("Ctrl+1"))
                    .clicked()
                {
                    self.image_preview.zoom_request = Some(CanvasZoom::Actual);
                    ui.close();
                }
                ui.separator();
                if ui
                    .checkbox(&mut self.canvas_view.rulers, "Rulers")
                    .on_hover_text("Measured edges around the artwork canvas (Ctrl+R)")
                    .changed()
                {
                    ui.close();
                }
                if ui
                    .checkbox(&mut self.canvas_view.grid, "Grid")
                    .on_hover_text("Alignment grid over the sheet (Ctrl+')")
                    .changed()
                {
                    ui.close();
                }
                if ui
                    .checkbox(&mut self.canvas_view.guides, "Guides")
                    .on_hover_text(
                        "Drag from a ruler to add a cyan guide; Alt-drag it to move it (Ctrl+;)",
                    )
                    .changed()
                {
                    ui.close();
                }
                if ui
                    .checkbox(&mut self.canvas_view.white_paper, "White canvas")
                    .on_hover_text(
                        "Show the sheet as white vinyl; turn it off for the transparency checkerboard",
                    )
                    .changed()
                {
                    ui.close();
                }
                ui.menu_button("Ruler Units", |ui| {
                    for (units, label) in [
                        (CutUnits::Millimeters, "Millimetres"),
                        (CutUnits::Inches, "Inches"),
                    ] {
                        if ui
                            .selectable_label(self.settings.units == units, label)
                            .clicked()
                        {
                            self.settings.units = units;
                            self.cut.set_units(units);
                            if let Err(error) = self.ui.save(&self.settings) {
                                self.status = Some(error);
                            }
                            ui.close();
                        }
                    }
                });
                ui.separator();
                if ui
                    .button("Reset Panel Widths")
                    .on_hover_text("Lay the tool rail and inspector out again for this window")
                    .clicked()
                {
                    request.reset_panels = true;
                    ui.close();
                }
            });
            ui.menu_button("Help", |ui| {
                if ui.button("About CutBear").clicked() {
                    request.about = true;
                    ui.close();
                }
            });
        });
        request
    }

    /// The context row under the menus. It names the inspector page in focus,
    /// explains it in one line, and keeps Add Artwork, text, fit, and the cut
    /// preview within one click of any object.
    fn show_options_bar(&mut self, ui: &mut egui::Ui) -> ShellRequest {
        let mut request = ShellRequest::default();
        let has_doc = self.doc.is_some();
        let in_cut = self.view == AppView::Cut;
        let image_editor = self.image_editor_open();
        let active_image_is_hidden = image_editor
            && self
                .doc
                .as_ref()
                .is_some_and(|doc| doc.active_layer().is_some_and(|layer| !layer.visible));
        let (scope, scope_hint) = if in_cut {
            (
                "Cut",
                "The whole vinyl sheet, its colour jobs, and the cutter.",
            )
        } else if image_editor {
            (
                "Artwork",
                "Paint the visible stack; Cut traces the active layer unless you choose another source.",
            )
        } else {
            let tab = self.design.current_tab();
            (tab.label(), tab.hint())
        };
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(scope)
                    .size(15.0)
                    .strong()
                    .color(look::text(ui)),
            );
            let action_width = if in_cut { 86.0 } else { 128.0 };
            let hint_width = (ui.available_width() - action_width - 24.0).max(80.0);
            ui.add_sized(
                [hint_width, 18.0],
                egui::Label::new(RichText::new(scope_hint).small().color(look::muted(ui)))
                    .truncate(),
            )
            .on_hover_text(scope_hint);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if in_cut {
                    if ui
                        .button("← Image")
                        .on_hover_text("Return to the artwork, its tools, and its inspector")
                        .clicked()
                    {
                        request.view = Some(AppView::Image);
                    }
                } else if send_to_cut_button(ui, !self.design.image_preview_active()) {
                    request.view = Some(AppView::Cut);
                }
            });
        });
        if image_editor {
            ui.horizontal_wrapped(|ui| {
                self.design.show_paint_options(ui);
                if active_image_is_hidden {
                    ui.label(
                        RichText::new("Active layer hidden — show it in Layers to see edits")
                            .small()
                            .color(look::accent(ui)),
                    );
                }
            });
        } else {
            ui.horizontal_wrapped(|ui| {
                if ui
                    .button("+ Artwork...")
                    .on_hover_text("Place an SVG, PDF, EPS, DXF, image, or layered document")
                    .clicked()
                {
                    request.add_artwork = true;
                }
                if ui
                    .button("T Text")
                    .on_hover_text("Add or edit live text, then outline it for the cutter")
                    .clicked()
                {
                    request.focus_type = true;
                }
                if ui
                    .add_enabled(has_doc, egui::Button::new("Fit sheet"))
                    .on_hover_text("Scale the artwork down so the whole job fits the loaded vinyl")
                    .clicked()
                {
                    request.fit_sheet = true;
                }
                if !in_cut
                    && ui
                        .add_enabled(has_doc, egui::Button::new("Export SVG..."))
                        .on_hover_text("Save the artwork as editable vector paths at its true size")
                        .clicked()
                {
                    request.export_artwork_svg = true;
                }
            });
        }
        request
    }

    /// The context row before a project exists. It keeps the same shape as the
    /// editor's options bar so the start surface reads as part of the shell,
    /// and offers the three ways to begin without opening a menu.
    fn show_start_options(&mut self, ui: &mut egui::Ui, request: &mut WelcomeRequest) {
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new("Start")
                    .size(15.0)
                    .strong()
                    .color(look::text(ui)),
            );
            ui.label(
                RichText::new("Open artwork, start a blank sheet, or drop a file anywhere.")
                    .small()
                    .color(look::muted(ui)),
            );
            ui.separator();
            if ui
                .button("New Project...")
                .on_hover_text("Choose the media and physical sheet size")
                .clicked()
            {
                request.new = true;
            }
            if ui
                .button("Open Project...")
                .on_hover_text("Open an ImageBear project, SVG, PDF, DXF, EPS, or image")
                .clicked()
            {
                request.open = true;
            }
            if ui
                .button("Load Image...")
                .on_hover_text("Open an image to edit pixels and trace it into cut paths")
                .clicked()
            {
                request.image = true;
            }
        });
    }

    /// The document tab row. It carries the project identity and the two
    /// screens, Image and Cut, like ImageBear's document tabs and Essentials
    /// switch. Switching a tab changes both the canvas and the tools beside it.
    fn show_document_tabs(&mut self, ui: &mut egui::Ui) -> ShellRequest {
        let mut request = ShellRequest::default();
        let has_doc = self.doc.is_some();
        let document = self.doc.as_ref().map(|doc| {
            let width_mm = doc.width as f32 * 25.4 / doc.dpi.max(1.0);
            let height_mm = doc.height as f32 * 25.4 / doc.dpi.max(1.0);
            (
                doc.name.clone(),
                self.cut.units.format_pair(width_mm, height_mm),
                self.autosave.is_dirty(doc),
            )
        });
        ui.horizontal(|ui| {
            if let Some((name, size, dirty)) = document {
                // Leave the two workspace switches their width on the right and
                // clip a long project name rather than pushing them off-screen.
                let name_budget = (ui.available_width() - 210.0).max(120.0);
                let full = format!("{}{}  ·  {size}", name, if dirty { " *" } else { "" });
                egui::Frame::NONE
                    .fill(look::well_bg(ui))
                    .inner_margin(egui::Margin::symmetric(10, 5))
                    .corner_radius(4)
                    .show(ui, |ui| {
                        ui.set_max_width(name_budget - 20.0);
                        ui.add(
                            egui::Label::new(RichText::new(&full).size(14.0).color(look::text(ui)))
                                .truncate(),
                        )
                        .on_hover_text(&full);
                    });
            } else {
                egui::Frame::NONE
                    .fill(look::well_bg(ui))
                    .inner_margin(egui::Margin::symmetric(10, 5))
                    .corner_radius(4)
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new("Start")
                                .size(14.0)
                                .strong()
                                .color(look::text(ui)),
                        );
                    });
                ui.label(
                    RichText::new("No project open")
                        .size(14.0)
                        .color(look::muted(ui)),
                );
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if has_doc {
                    // Right to left, so Image sits left of Cut on screen.
                    for view in [AppView::Cut, AppView::Image] {
                        if screen_tab(ui, view, self.view) {
                            request.view = Some(view);
                        }
                    }
                } else {
                    ui.label(
                        RichText::new(format!("CutBear {}", env!("CARGO_PKG_VERSION")))
                            .small()
                            .color(look::muted(ui)),
                    );
                }
            });
        });
        request
    }

    /// ImageBear's tool column: a real icon for every drawing tool, separated
    /// into vector and raster groups, with the live colour well at the bottom.
    /// Inspector pages live in the right dock instead of sharing these slots.
    fn show_tool_rail(&mut self, ui: &mut egui::Ui) {
        let image_page =
            self.view == AppView::Image && self.design.current_tab() == InspectorTab::Image;
        ui.add_space(6.0);
        ui.vertical_centered(|ui| {
            for tool in CanvasTool::ALL {
                let icon = match tool {
                    CanvasTool::Select => RailIcon::Select,
                    CanvasTool::Pen => RailIcon::Pen,
                    CanvasTool::Rectangle => RailIcon::Rectangle,
                    CanvasTool::Ellipse => RailIcon::Ellipse,
                    CanvasTool::Type => RailIcon::Type,
                };
                let selected = !image_page && self.canvas_tools.tool == tool;
                if tool_button(
                    ui,
                    icon,
                    selected,
                    format!("{} ({}) — {}", tool.label(), tool.shortcut(), tool.hint()),
                )
                .clicked()
                {
                    self.choose_canvas_tool(tool);
                }
                ui.add_space(2.0);
            }
            ui.add_space(3.0);
            ui.separator();
            ui.add_space(3.0);
            for (tool, icon) in [
                (ImageTool::Select, RailIcon::Marquee),
                (ImageTool::Brush, RailIcon::Brush),
                (ImageTool::Eraser, RailIcon::Eraser),
                (ImageTool::Eyedropper, RailIcon::Eyedropper),
                (ImageTool::Fill, RailIcon::Fill),
                (ImageTool::SmartFill, RailIcon::SmartFill),
            ] {
                let selected = image_page && self.design.image_tool() == tool;
                if tool_button(
                    ui,
                    icon,
                    selected,
                    format!("{} ({}) — {}", tool.label(), tool.shortcut(), tool.hint()),
                )
                .clicked()
                {
                    self.choose_image_tool(tool);
                }
                ui.add_space(2.0);
            }
            ui.add_space(3.0);
            ui.separator();
            ui.add_space(3.0);
            for (nav, icon, hint) in [
                (
                    CanvasNav::Hand,
                    RailIcon::Hand,
                    "Hand — drag the artwork canvas to scroll it",
                ),
                (
                    CanvasNav::Zoom,
                    RailIcon::Zoom,
                    "Zoom (Z) — click to zoom in, Alt-click to zoom out",
                ),
            ] {
                let selected = image_page && self.image_preview.nav == nav;
                if tool_button(ui, icon, selected, hint.to_string()).clicked() {
                    self.toggle_canvas_nav(nav);
                }
                ui.add_space(2.0);
            }
            ui.add_space(4.0);
            ui.separator();
            ui.add_space(5.0);
            let color = self.design.paint_context().color;
            self.design
                .show_paint_color_button(ui)
                .on_hover_text(format!(
                    "Paint colour #{:02X}{:02X}{:02X} — click to change it",
                    color.r, color.g, color.b
                ));
        });
    }

    /// The bottom strip keeps the selected object, physical size, job count,
    /// and save state visible while the canvas changes.
    fn show_status_bar(&mut self, ui: &mut egui::Ui) {
        let units = self.cut.units;
        let active_raster_bounds = match (&self.doc, &mut self.design) {
            (Some(doc), design) => design.active_image_bounds(doc),
            _ => None,
        };
        let project = self.doc.as_ref().map(|doc| {
            let width_mm = doc.width as f32 * 25.4 / doc.dpi.max(1.0);
            let height_mm = doc.height as f32 * 25.4 / doc.dpi.max(1.0);
            let active = doc
                .layer(doc.active_layer_id)
                .map(|layer| layer.name.clone())
                .unwrap_or_else(|| "No object".to_string());
            let object_size = object_bounds(doc, doc.active_layer_id)
                .and_then(|bounds| {
                    let mm = 25.4 / doc.dpi.max(1.0);
                    let width = (bounds[2] - bounds[0]) * mm;
                    let height = (bounds[3] - bounds[1]) * mm;
                    (width > 0.0 && height > 0.0).then_some((width, height))
                })
                .or_else(|| {
                    let bounds = active_raster_bounds?;
                    let mm = 25.4 / doc.dpi.max(1.0);
                    let width = bounds.w as f32 * mm;
                    let height = bounds.h as f32 * mm;
                    (width > 0.0 && height > 0.0).then_some((width, height))
                });
            let dirty = self.autosave.is_dirty(doc);
            (active, width_mm, height_mm, object_size, dirty)
        });
        let paths = self.cut.preview.as_ref().map_or_else(
            || {
                self.cut.tiling.as_ref().map(|tiling| {
                    (
                        tiling.layer_count,
                        tiling.sheets.iter().map(|sheet| sheet.path_count).sum(),
                    )
                })
            },
            |plan| Some((plan.layer_count, plan.path_count)),
        );
        let cut_size = self
            .cut
            .tiling
            .as_ref()
            .map(|tiling| (tiling.artwork_width_mm, tiling.artwork_height_mm))
            .or_else(|| {
                self.cut
                    .preview
                    .as_ref()
                    .map(|plan| (plan.width_mm, plan.height_mm))
            });
        let sheets = self.cut.tiling.as_ref().map(|tiling| tiling.sheets.len());
        let view = self.view;
        ui.horizontal(|ui| {
            if let Some((active, width_mm, height_mm, object_size, dirty)) = project {
                let subject = match view {
                    AppView::Image => active.as_str(),
                    AppView::Cut => "Cut job",
                };
                ui.add_sized(
                    [180.0, 18.0],
                    egui::Label::new(
                        RichText::new(subject)
                            .small()
                            .strong()
                            .color(look::text(ui)),
                    )
                    .truncate(),
                )
                .on_hover_text(subject);
                ui.separator();
                let (scope, width, height) = match view {
                    AppView::Cut => cut_size
                        .map(|(width, height)| ("Artwork", width, height))
                        .unwrap_or((
                            "Sheet",
                            self.cut.layout.media_width_mm,
                            self.cut.layout.media_height_mm,
                        )),
                    AppView::Image => match object_size {
                        Some((width, height)) => ("Object", width, height),
                        None => ("Canvas", width_mm, height_mm),
                    },
                };
                ui.label(
                    RichText::new(format!("{scope} {}", units.format_pair(width, height)))
                        .small()
                        .color(look::muted(ui)),
                );
                ui.separator();
                if let Some((layers, paths)) = paths {
                    ui.label(
                        RichText::new(format!("{layers} layer(s), {paths} path(s)"))
                            .small()
                            .color(look::muted(ui)),
                    );
                }
                if let Some(sheets) = sheets.filter(|sheets| *sheets > 1) {
                    ui.label(
                        RichText::new(format!(
                            "Sheet {} of {sheets}",
                            self.cut.sheet_index.min(sheets - 1) + 1
                        ))
                        .small()
                        .color(Color32::from_rgb(225, 160, 80)),
                    );
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if view == AppView::Image {
                        let percent = self.image_preview.last_scale.unwrap_or(1.0) * 100.0;
                        let zoom = if percent < 1.0 {
                            format!("{percent:.1}%")
                        } else {
                            format!("{percent:.0}%")
                        };
                        ui.label(RichText::new(zoom).small().color(look::muted(ui)));
                        if ui.small_button("100%").clicked() {
                            self.image_preview.zoom_request = Some(CanvasZoom::Actual);
                        }
                        if ui.small_button("Fit").clicked() {
                            self.image_preview.zoom_request = Some(CanvasZoom::Fit);
                        }
                        ui.separator();
                    }
                    let state = if dirty { "Unsaved changes" } else { "Saved" };
                    ui.label(RichText::new(state).small().color(look::muted(ui)));
                    ui.separator();
                    ui.label(RichText::new(view.label()).small().color(look::muted(ui)));
                    if let Some(status) = &self.status {
                        ui.separator();
                        let color = if status_is_error(status) {
                            ERROR
                        } else {
                            look::muted(ui)
                        };
                        let width = (ui.available_width() - 8.0).max(80.0);
                        ui.add_sized(
                            [width, 16.0],
                            egui::Label::new(RichText::new(status).small().color(color)).truncate(),
                        )
                        .on_hover_text(status);
                    }
                });
            } else {
                ui.label(
                    RichText::new(
                        "Start — New Project, Open Project, or drop artwork on the window",
                    )
                    .small()
                    .color(look::muted(ui)),
                );
            }
        });
    }

    /// A 1500 x 950 window hangs off a 1024 x 600 laptop panel, so the first
    /// frame that knows the monitor shrinks the window to fit it.
    fn fit_window_to_screen(&mut self, ctx: &egui::Context) {
        if self.sized_to_screen {
            return;
        }
        let Some(monitor) = ctx.input(|input| input.viewport().monitor_size) else {
            return;
        };
        if monitor.x <= 0.0 || monitor.y <= 0.0 {
            return;
        }
        self.sized_to_screen = true;
        let target = vec2(
            WINDOW_DEFAULT_WIDTH.min(monitor.x * 0.94),
            WINDOW_DEFAULT_HEIGHT.min(monitor.y * 0.90),
        );
        if target.x < WINDOW_DEFAULT_WIDTH - 1.0 || target.y < WINDOW_DEFAULT_HEIGHT - 1.0 {
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(target));
        }
    }

    /// Palette, interface scale, and the panel widths, applied as they change
    /// and saved straight away so the next launch opens the same way.
    fn show_settings(&mut self, ctx: &egui::Context) {
        let mut open = self.settings_open;
        if open {
            let mut apply = false;
            egui::Window::new("Settings")
                .open(&mut open)
                .resizable(false)
                .default_width(380.0)
                .show(ctx, |ui| {
                    ui.label(RichText::new("Appearance").strong().color(look::text(ui)));
                    ui.label(
                        RichText::new(
                            "The palette repaints the panels, the canvas surround, and every control at once.",
                        )
                        .small()
                        .color(look::muted(ui)),
                    );
                    egui::ComboBox::from_id_salt("cutbear_palette")
                        .selected_text(self.settings.palette.label())
                        .width(180.0)
                        .show_ui(ui, |ui| {
                            for id in PaletteId::ALL {
                                apply |= ui
                                    .selectable_value(&mut self.settings.palette, id, id.label())
                                    .changed();
                            }
                        });
                    ui.add_space(8.0);
                    ui.label(RichText::new("Interface scale").strong().color(look::text(ui)));
                    apply |= ui
                        .add(
                            egui::Slider::new(&mut self.settings.scale, MIN_SCALE..=MAX_SCALE)
                                .step_by(0.05)
                                .suffix(" x"),
                        )
                        .on_hover_text(
                            "Scales the text and every control together, for a small laptop screen or a wall display",
                        )
                        .changed();
                    ui.label(
                        RichText::new(
                            "1.0 x leaves the layout alone; raise it on a small screen and lower it on a large one.",
                        )
                        .small()
                        .color(look::muted(ui)),
                    );
                    ui.add_space(8.0);
                    ui.label(RichText::new("Units").strong().color(look::text(ui)));
                    ui.horizontal(|ui| {
                        apply |= ui
                            .selectable_value(
                                &mut self.settings.units,
                                CutUnits::Millimeters,
                                "Millimetres",
                            )
                            .changed();
                        apply |= ui
                            .selectable_value(&mut self.settings.units, CutUnits::Inches, "Inches")
                            .changed();
                    });
                    ui.label(
                        RichText::new(
                            "Every measurement, speed, and new project uses these units; the cutter panel follows the choice.",
                        )
                        .small()
                        .color(look::muted(ui)),
                    );
                    ui.add_space(8.0);
                    ui.label(RichText::new("Window").strong().color(look::text(ui)));
                    if ui
                        .button("Reset side panel widths")
                        .on_hover_text("Lay the design and cutter panels out again for this window")
                        .clicked()
                    {
                        self.panel_epoch = self.panel_epoch.wrapping_add(1);
                    }
                    ui.label(
                        RichText::new("Settings are saved as you change them.")
                            .small()
                            .color(look::muted(ui)),
                    );
                });
            if apply {
                self.settings.clamp();
                apply_look(ctx, &self.settings);
                self.cut.set_units(self.settings.units);
                if let Err(error) = self.ui.save(&self.settings) {
                    self.status = Some(error);
                }
            }
        }
        self.settings_open = open;
    }

    /// Version and build identity, kept out of the working canvas until asked
    /// for from Help > About CutBear.
    fn show_about(&mut self, ctx: &egui::Context) {
        let mut open = self.about_open;
        if open {
            egui::Window::new("About CutBear")
                .open(&mut open)
                .resizable(false)
                .default_width(420.0)
                .show(ctx, |ui| {
                    ui.label(
                        RichText::new("Local vinyl cutting for signs, decals, and apparel")
                            .strong()
                            .color(look::text(ui)),
                    );
                    ui.add_space(4.0);
                    cutbear_ui::show_about_facts(ui, false);
                });
        }
        self.about_open = open;
    }

    fn show_welcome(&mut self, ui: &mut egui::Ui) -> WelcomeRequest {
        let mut request = WelcomeRequest::default();
        // Scrolls only when the window is shorter than the start page. The
        // content is capped and centred, so a wide monitor does not turn the
        // start surface into a line of text across the whole window.
        egui::ScrollArea::vertical()
            .id_salt("cutbear_welcome_scroll")
            .auto_shrink([false, false])
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
            .show(ui, |ui| {
                let content_width = (ui.available_width() - 40.0).clamp(0.0, 1060.0);
                let outer = ((ui.available_width() - content_width) * 0.5).max(20.0);
                ui.add_space(24.0);
                ui.horizontal_top(|ui| {
                    ui.add_space(outer);
                    ui.vertical(|ui| {
                        ui.set_width(content_width.min(ui.available_width()));
                        self.show_start_home(ui, &mut request);
                    });
                });
                ui.add_space(24.0);
            });
        request
    }

    /// The start surface is an editor home, not a splash page: the same
    /// headline-and-workspace rhythm, recent files as selectable rows, and the
    /// handoff details kept in a side column.
    fn show_start_home(&mut self, ui: &mut egui::Ui, request: &mut WelcomeRequest) {
        ui.label(
            RichText::new("Start a sign")
                .size(28.0)
                .strong()
                .color(look::text(ui)),
        );
        ui.label(
            RichText::new(
                "Edit pixels and live type, then lay the artwork out on the vinyl sheet. Artwork, text, and the cutter stay on this machine.",
            )
            .size(14.0)
            .color(look::muted(ui)),
        );
        ui.add_space(16.0);

        ui.horizontal_wrapped(|ui| {
            let gap = 8.0;
            ui.spacing_mut().item_spacing.x = gap;
            let width = ((ui.available_width() - 2.0 * gap) / 3.0).clamp(170.0, 240.0);
            if welcome_action(ui, "New project", "Choose a sheet and start blank", width) {
                request.new = true;
            }
            if welcome_action(
                ui,
                "Open project",
                "SVG, PDF, DXF, EPS, PSD, or RPSD",
                width,
            ) {
                request.open = true;
            }
            if welcome_action(
                ui,
                "Load image",
                "Edit pixels, then trace for cutting",
                width,
            ) {
                request.image = true;
            }
        });

        ui.add_space(24.0);
        if ui.available_width() < 1000.0 {
            self.show_start_recent(ui, request);
            ui.add_space(18.0);
            self.show_start_side(ui);
        } else {
            let side_width = 280.0;
            let left_width = (ui.available_width() - side_width - 28.0).max(360.0);
            ui.horizontal_top(|ui| {
                ui.vertical(|ui| {
                    ui.set_width(left_width);
                    self.show_start_recent(ui, request);
                });
                ui.add_space(28.0);
                ui.vertical(|ui| {
                    ui.set_width(side_width);
                    self.show_start_side(ui);
                });
            });
        }
        ui.add_space(22.0);
        ui.separator();
        ui.add_space(10.0);
        ui.label(
            RichText::new("About CutBear")
                .size(16.0)
                .strong()
                .color(look::text(ui)),
        );
        ui.label(
            RichText::new(
                "Completely local vinyl cutting: artwork in, HPGL out, no account and no cloud calls.",
            )
            .small()
            .color(look::muted(ui)),
        );
        ui.add_space(6.0);
        egui::Grid::new("cutbear_start_about")
            .num_columns(2)
            .spacing([16.0, 2.0])
            .show(ui, |ui| {
                for (label, value) in cutbear_ui::about_facts(false) {
                    ui.label(RichText::new(label).small().color(look::muted(ui)));
                    ui.label(RichText::new(value).small().color(look::text(ui)));
                    ui.end_row();
                }
            });
        ui.add_space(6.0);
        ui.hyperlink_to(
            RichText::new("github.com/Aureustaur/CutBear"),
            "https://github.com/Aureustaur/CutBear",
        );
    }

    fn show_start_recent(&mut self, ui: &mut egui::Ui, request: &mut WelcomeRequest) {
        ui.label(
            RichText::new("Recent work")
                .size(18.0)
                .strong()
                .color(look::text(ui)),
        );
        ui.add_space(4.0);
        let recent: Vec<PathBuf> = self.recent.existing().cloned().collect();
        if recent.is_empty() {
            egui::Frame::NONE
                .fill(look::bar_bg(ui))
                .stroke(Stroke::new(1.0, look::border(ui)))
                .corner_radius(6)
                .inner_margin(egui::Margin::symmetric(14, 12))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width().max(120.0));
                    ui.label(
                        RichText::new("Nothing open recently")
                            .strong()
                            .color(look::text(ui)),
                    );
                    ui.label(
                        RichText::new(
                            "Open a project above, or drop a file anywhere in the window.",
                        )
                        .small()
                        .color(look::muted(ui)),
                    );
                });
            return;
        }
        for path in recent {
            let name = path
                .file_name()
                .and_then(|value| value.to_str())
                .unwrap_or("Untitled");
            let folder = path
                .parent()
                .map(|parent| parent.display().to_string())
                .unwrap_or_default();
            let frame = egui::Frame::NONE
                .fill(look::bar_bg(ui))
                .stroke(Stroke::new(1.0, look::border(ui)))
                .corner_radius(5)
                .inner_margin(egui::Margin::symmetric(12, 8))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width().max(120.0));
                    ui.add(
                        egui::Label::new(
                            RichText::new(name)
                                .size(14.0)
                                .strong()
                                .color(look::text(ui)),
                        )
                        .truncate(),
                    );
                    ui.add(
                        egui::Label::new(RichText::new(&folder).small().color(look::muted(ui)))
                            .truncate(),
                    )
                    .on_hover_text(path.display().to_string());
                });
            let response = frame
                .response
                .interact(egui::Sense::click())
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            if response.hovered() || response.has_focus() {
                ui.painter().rect_stroke(
                    response.rect,
                    CornerRadius::same(5),
                    Stroke::new(1.0, look::accent(ui)),
                    egui::StrokeKind::Inside,
                );
            }
            if activate_response(ui, &response) {
                request.recent = Some(path);
            }
            ui.add_space(5.0);
        }
    }

    fn show_start_side(&mut self, ui: &mut egui::Ui) {
        egui::Frame::NONE
            .fill(look::bar_bg(ui))
            .stroke(Stroke::new(1.0, look::border(ui)))
            .corner_radius(6)
            .inner_margin(egui::Margin::symmetric(14, 12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width().max(120.0));
                ui.label(
                    RichText::new("Handoff & output")
                        .size(16.0)
                        .strong()
                        .color(look::text(ui)),
                );
                ui.add_space(4.0);
                ui.label(
                    RichText::new(
                        "Drop an ImageBear .rpsd, PSD, SVG, PDF, AI, DXF, EPS, or image anywhere in this window.",
                    )
                    .small()
                    .color(look::muted(ui)),
                );
                if let Some(directory) = self.spool.directory() {
                    ui.add_space(8.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!("Watched spool: {}", directory.display()))
                                .small()
                                .color(look::muted(ui)),
                        )
                        .truncate(),
                    )
                    .on_hover_text(
                        "Save an RPSD, SVG, PDF, AI, DXF, EPS, PS, or PSD here from another app; CutBear opens it when the current project is clean.",
                    );
                }
                if let Some(uri) = self.print.uri() {
                    ui.add_space(6.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!("Print endpoint: {uri}"))
                                .small()
                                .color(look::muted(ui)),
                        )
                        .truncate(),
                    )
                    .on_hover_text(
                        "Add this URI as an IPP printer in a design app; a print job is stored in the spool and opened when the current project is clean.",
                    );
                }
                ui.add_space(10.0);
                ui.label(
                    RichText::new(
                        "From ImageBear, use File > Open in CutBear to hand off the current project. RPSD handoffs keep editable vector, text, and raster layers; the Image page lights, filters, and transforms image pixels before tracing.",
                    )
                    .small()
                    .color(look::muted(ui)),
                );
            });
    }
}

#[derive(Clone, Copy)]
enum RailIcon {
    Select,
    Marquee,
    Brush,
    Eraser,
    Eyedropper,
    Fill,
    SmartFill,
    Hand,
    Zoom,
    Pen,
    Rectangle,
    Ellipse,
    Type,
}

/// A compact rail button whose face is painted line art rather than a letter.
fn tool_button(ui: &mut egui::Ui, icon: RailIcon, selected: bool, hint: String) -> egui::Response {
    let response = ui.add_sized([36.0, 32.0], egui::Button::new("").selected(selected));
    let color = if selected {
        look::text(ui)
    } else if response.hovered() {
        look::accent(ui)
    } else {
        look::muted(ui)
    };
    paint_rail_icon(ui.painter(), response.rect.shrink(8.0), icon, color);
    response.on_hover_text(hint)
}

fn paint_rail_icon(painter: &egui::Painter, rect: egui::Rect, icon: RailIcon, color: Color32) {
    let at = |x: f32, y: f32| rect.min + vec2(rect.width() * x, rect.height() * y);
    let stroke = Stroke::new(1.6, color);
    let faint = color.gamma_multiply(0.22);
    match icon {
        RailIcon::Select => {
            let points = vec![
                at(0.24, 0.1),
                at(0.24, 0.82),
                at(0.43, 0.65),
                at(0.57, 0.92),
                at(0.7, 0.85),
                at(0.56, 0.59),
                at(0.8, 0.56),
            ];
            painter.add(egui::Shape::convex_polygon(
                points.clone(),
                faint,
                Stroke::NONE,
            ));
            painter.add(egui::Shape::closed_line(points, stroke));
        }
        RailIcon::Marquee => {
            for (a, b) in [
                ((0.2, 0.2), (0.4, 0.2)),
                ((0.6, 0.2), (0.8, 0.2)),
                ((0.8, 0.2), (0.8, 0.4)),
                ((0.8, 0.6), (0.8, 0.8)),
                ((0.8, 0.8), (0.6, 0.8)),
                ((0.4, 0.8), (0.2, 0.8)),
                ((0.2, 0.8), (0.2, 0.6)),
                ((0.2, 0.4), (0.2, 0.2)),
            ] {
                painter.line_segment([at(a.0, a.1), at(b.0, b.1)], stroke);
            }
        }
        RailIcon::Brush => {
            painter.line_segment([at(0.72, 0.12), at(0.43, 0.52)], Stroke::new(2.4, color));
            painter.add(egui::Shape::convex_polygon(
                vec![at(0.43, 0.5), at(0.6, 0.68), at(0.18, 0.88)],
                faint,
                stroke,
            ));
        }
        RailIcon::Eraser => {
            painter.add(egui::Shape::convex_polygon(
                vec![
                    at(0.22, 0.62),
                    at(0.56, 0.22),
                    at(0.8, 0.42),
                    at(0.46, 0.82),
                ],
                faint,
                stroke,
            ));
            painter.line_segment([at(0.35, 0.49), at(0.68, 0.69)], stroke);
        }
        RailIcon::Eyedropper => {
            painter.line_segment([at(0.2, 0.84), at(0.62, 0.34)], Stroke::new(2.0, color));
            painter.circle_stroke(at(0.73, 0.2), rect.width() * 0.13, stroke);
            painter.line_segment([at(0.16, 0.88), at(0.28, 0.76)], Stroke::new(2.6, color));
        }
        RailIcon::Fill => {
            painter.add(egui::Shape::convex_polygon(
                vec![at(0.22, 0.45), at(0.52, 0.16), at(0.8, 0.44), at(0.5, 0.72)],
                faint,
                stroke,
            ));
            painter.line_segment([at(0.52, 0.16), at(0.63, 0.1)], stroke);
            painter.circle_filled(at(0.78, 0.82), rect.width() * 0.09, color);
        }
        RailIcon::SmartFill => {
            // A wand, so the smart fill is not a second paint bucket.
            painter.line_segment([at(0.2, 0.82), at(0.68, 0.34)], Stroke::new(2.2, color));
            painter.line_segment([at(0.58, 0.4), at(0.7, 0.52)], stroke);
            for (x, y) in [(0.78, 0.16), (0.86, 0.3), (0.66, 0.18)] {
                painter.line_segment(
                    [at(x, y) + vec2(-2.5, 0.0), at(x, y) + vec2(2.5, 0.0)],
                    Stroke::new(1.3, color),
                );
                painter.line_segment(
                    [at(x, y) + vec2(0.0, -2.5), at(x, y) + vec2(0.0, 2.5)],
                    Stroke::new(1.3, color),
                );
            }
        }
        RailIcon::Hand => {
            painter.add(egui::Shape::convex_polygon(
                vec![
                    at(0.3, 0.86),
                    at(0.2, 0.6),
                    at(0.26, 0.56),
                    at(0.34, 0.7),
                    at(0.34, 0.24),
                    at(0.42, 0.24),
                    at(0.42, 0.66),
                    at(0.46, 0.66),
                    at(0.46, 0.16),
                    at(0.54, 0.16),
                    at(0.54, 0.66),
                    at(0.58, 0.66),
                    at(0.58, 0.22),
                    at(0.66, 0.22),
                    at(0.66, 0.72),
                    at(0.74, 0.58),
                    at(0.8, 0.64),
                    at(0.66, 0.9),
                ],
                faint,
                stroke,
            ));
        }
        RailIcon::Zoom => {
            painter.circle_stroke(at(0.44, 0.42), rect.width() * 0.26, stroke);
            painter.line_segment([at(0.63, 0.63), at(0.84, 0.84)], Stroke::new(2.2, color));
            painter.line_segment([at(0.32, 0.42), at(0.56, 0.42)], stroke);
            painter.line_segment([at(0.44, 0.3), at(0.44, 0.54)], stroke);
        }
        RailIcon::Pen => {
            painter.add(egui::Shape::convex_polygon(
                vec![at(0.5, 0.08), at(0.78, 0.72), at(0.5, 0.92), at(0.22, 0.72)],
                faint,
                stroke,
            ));
            painter.line_segment([at(0.5, 0.42), at(0.5, 0.74)], stroke);
            painter.circle_filled(at(0.5, 0.82), rect.width() * 0.045, color);
        }
        RailIcon::Rectangle => {
            painter.rect_stroke(
                egui::Rect::from_min_max(at(0.18, 0.26), at(0.82, 0.74)),
                CornerRadius::same(1),
                stroke,
                egui::StrokeKind::Inside,
            );
        }
        RailIcon::Ellipse => {
            painter.circle_stroke(at(0.5, 0.5), rect.width() * 0.31, stroke);
        }
        RailIcon::Type => {
            painter.line_segment([at(0.22, 0.18), at(0.78, 0.18)], stroke);
            painter.line_segment([at(0.5, 0.18), at(0.5, 0.82)], stroke);
            painter.line_segment([at(0.34, 0.82), at(0.66, 0.82)], stroke);
        }
    }
}

impl CutBearApp {
    /// Draws the canvas for the current screen. This is the routing that
    /// decides whether a drag paints the active raster or moves an object, so
    /// the shell and its tests take the same path.
    fn show_canvas_panel(&mut self, ui: &mut egui::Ui) -> WelcomeRequest {
        let mut welcome = WelcomeRequest::default();
        // Choosing the Image page in the right dock is a request for pixels, so
        // it turns the canvas back to the pixel editor.
        if self.view == AppView::Image
            && self.design.current_tab() == InspectorTab::Image
            && self.doc.as_ref().is_some_and(|doc| {
                doc.active_layer()
                    .is_some_and(|layer| matches!(layer.kind, LayerKind::Raster(_)))
            })
        {
            self.artwork_family = ArtworkFamily::Raster;
        }
        let image_editor = self.image_editor_open();
        let document_epoch = self.doc_sequence;
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(look::canvas_bg(ui)))
            .show(ui, |ui| {
                let view = self.view;
                if let Some(doc) = self.doc.as_mut() {
                    let picked = match view {
                        AppView::Image if image_editor => {
                            let bounds = self.design.active_image_bounds(doc);
                            let preview = LiveImagePreview {
                                document: self.design.image_preview_document(),
                                bounds: self.design.image_preview_bounds(),
                                revision: self.design.image_preview_revision(),
                            };
                            let paint = self.design.paint_context();
                            let outcome = paint_image_editor(
                                ui,
                                doc,
                                ImageCanvasFrame {
                                    document_epoch,
                                    content_bounds: bounds,
                                    preview,
                                    units: self.cut.units,
                                    view: &mut self.canvas_view,
                                },
                                paint,
                                &mut self.image_preview,
                            );
                            if outcome.committed {
                                self.cut.layout_changed();
                            }
                            if let Some(notice) = outcome.notice {
                                self.status = Some(notice);
                            }
                            if let Some(at) = self.image_preview.tool_settings_request.take() {
                                self.design.open_tool_settings(at);
                            }
                            if let Some(color) = outcome.picked_color {
                                self.design.set_paint_color(color);
                                self.status = Some(format!(
                                    "Picked #{:02X}{:02X}{:02X} from the canvas",
                                    color.r, color.g, color.b
                                ));
                            }
                            None
                        }
                        AppView::Image => {
                            let color = self.design.paint_context().color;
                            let outcome = paint_document(
                                ui,
                                doc,
                                &mut self.cut,
                                &mut self.status,
                                &mut self.canvas_tools,
                                color,
                            );
                            if outcome.changed {
                                self.cut.layout_changed();
                                self.design.clear_image_preview();
                            }
                            if let Some(at) = outcome.type_at {
                                match self.design.place_text_at(doc, at) {
                                    Ok(_) => {
                                        self.canvas_tools.set_tool(CanvasTool::Select);
                                        self.cut.layout_changed();
                                        self.status = Some(
                                            "Type layer added — set the words and style in the Type panel"
                                                .to_string(),
                                        );
                                    }
                                    Err(error) => self.status = Some(error),
                                }
                            }
                            if let Some((origin, size)) = outcome.type_box {
                                match self.design.place_text_box(doc, origin, size) {
                                    Ok(_) => {
                                        self.canvas_tools.set_tool(CanvasTool::Select);
                                        self.cut.layout_changed();
                                        self.status = Some(
                                            "Text box added — long copy wraps and clips inside it"
                                                .to_string(),
                                        );
                                    }
                                    Err(error) => self.status = Some(error),
                                }
                            }
                            if let Some(notice) = outcome.notice {
                                self.status = Some(notice);
                            }
                            outcome.picked
                        }
                        AppView::Cut => {
                            paint_layout(ui, doc, &mut self.cut, &mut self.status);
                            None
                        }
                    };
                    if let Some(id) = picked {
                        if id != doc.active_layer_id {
                            self.design.clear_image_preview();
                        }
                        doc.active_layer_id = id;
                        if let Some(name) = doc.layer(id).map(|layer| layer.name.clone()) {
                            self.status = Some(format!("Selected {name} on the canvas"));
                        }
                    }
                } else {
                    welcome.merge(self.show_welcome(ui));
                }
            });
        welcome
    }
}

impl eframe::App for CutBearApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.design.set_document_epoch(self.doc_sequence);
        self.handle_artwork_tool_shortcuts(&ctx);
        if let Some(doc) = self.doc.as_ref() {
            let image_page =
                self.view == AppView::Image && self.design.current_tab() == InspectorTab::Image;
            self.design.maintain_image_preview(doc, image_page);
        } else {
            self.design.clear_image_preview();
        }
        self.fit_window_to_screen(&ctx);
        if let Some(error) = self.print.take_error() {
            self.status = Some(error);
        }
        if self.spool.directory().is_some() {
            ctx.request_repaint_after(crate::spool_watch::SCAN_INTERVAL);
        }
        self.cut.poll();
        self.poll_connect();
        self.poll_auto_resume();
        if self.connect.is_some() {
            ctx.request_repaint_after(Duration::from_millis(50));
        }
        if self.cut.take_queue_dirty()
            && let Err(error) = self
                .queue
                .save(&self.queue_snapshot(), self.autosave.slot())
        {
            self.status = Some(error);
        }
        if self.cut.simulating {
            self.cut
                .advance_simulation(ctx.input(|input| input.stable_dt.min(0.25)));
            if self.cut.simulating {
                ctx.request_repaint_after(Duration::from_millis(16));
            }
        }
        if self.cut.is_running() {
            ctx.request_repaint_after(Duration::from_millis(50));
        }

        self.poll_spool_at(Instant::now());

        let dropped = ctx.input(|input| input.raw.dropped_files.clone());
        if let Some(path) = dropped.first().map(|file| file.path()) {
            self.open_path(path);
        }

        let mut shell = ShellRequest::default();
        let mut welcome = WelcomeRequest::default();
        egui::Panel::top("cutbear_menu")
            .frame(
                egui::Frame::NONE
                    .fill(look::bar_bg(ui))
                    .stroke(Stroke::new(1.0, look::border(ui)))
                    .inner_margin(egui::Margin::symmetric(10, 3)),
            )
            .show(ui, |ui| shell.merge(self.show_menu_bar(ui)));
        egui::Panel::top("cutbear_options")
            .frame(
                egui::Frame::NONE
                    .fill(look::bar_bg(ui))
                    .inner_margin(egui::Margin::symmetric(10, 5)),
            )
            .show(ui, |ui| {
                if self.doc.is_some() {
                    shell.merge(self.show_options_bar(ui));
                } else {
                    self.show_start_options(ui, &mut welcome);
                }
            });
        egui::Panel::top("cutbear_document_tabs")
            .frame(
                egui::Frame::NONE
                    .fill(look::bar_bg(ui))
                    .stroke(Stroke::new(1.0, look::border(ui)))
                    .inner_margin(egui::Margin::symmetric(10, 4)),
            )
            .show(ui, |ui| shell.merge(self.show_document_tabs(ui)));
        egui::Panel::bottom("cutbear_status")
            .exact_size(26.0)
            .resizable(false)
            .frame(
                egui::Frame::NONE
                    .fill(look::bar_bg(ui))
                    .stroke(Stroke::new(1.0, look::border(ui)))
                    .inner_margin(egui::Margin::symmetric(10, 3)),
            )
            .show(ui, |ui| self.show_status_bar(ui));

        if let Some(tab) = shell.tab {
            self.finish_paint_stroke();
            self.design.open_tab(tab);
            // The inspector is docked in Design, so a Type or Paths command
            // from the Layout screen must bring that workspace back rather
            // than change a panel the user cannot see.
            self.view = AppView::Image;
        }
        if let Some(adjustment) = shell.image_adjustment {
            self.finish_paint_stroke();
            self.design.open_image_adjustment(adjustment);
            self.view = AppView::Image;
        }
        if let Some(filter) = shell.image_filter {
            self.finish_paint_stroke();
            self.design.open_image_filter(filter);
            self.view = AppView::Image;
        }
        if shell.focus_type {
            self.design.focus_type();
            self.view = AppView::Image;
        }
        if let Some(quarter_turns) = shell.canvas_rotate {
            self.rotate_canvas(quarter_turns);
        }
        if let Some(horizontal) = shell.canvas_flip {
            self.flip_canvas(horizontal);
        }
        if shell.crop_to_image {
            self.finish_paint_stroke();
            self.crop_canvas_to_selected_image();
        }
        if shell.select_all || shell.deselect || shell.crop_to_selection {
            self.finish_paint_stroke();
            let mut status = None;
            let mut cropped = false;
            if let Some(doc) = self.doc.as_mut() {
                if shell.select_all {
                    doc.select_all();
                    self.cut.layout_changed();
                    self.design.clear_image_feedback();
                    status = Some("Selected the whole image for pixel edits".to_string());
                } else if shell.deselect {
                    if doc.deselect() {
                        self.cut.layout_changed();
                        self.design.clear_image_feedback();
                        status = Some("Deselected; pixel edits cover the whole image".to_string());
                    }
                } else if shell.crop_to_selection {
                    let selected = doc.selection.bounds();
                    let full_sheet = selected.x == 0
                        && selected.y == 0
                        && selected.w == doc.width
                        && selected.h == doc.height;
                    if selected.is_empty() {
                        status = Some("Select an area before cropping the canvas".to_string());
                    } else if full_sheet {
                        status = Some("The canvas already matches the selection".to_string());
                    } else if doc.crop_document(selected, true) {
                        cropped = true;
                        status = Some(format!(
                            "Cropped the canvas to the {} × {} px selection",
                            selected.w, selected.h
                        ));
                    } else {
                        status =
                            Some("The canvas could not be cropped to the selection".to_string());
                    }
                }
            }
            if cropped {
                self.cut.layout_changed();
                self.design.clear_image_feedback();
            }
            if let Some(status) = status {
                self.status = Some(status);
            }
        }
        if let Some(view) = shell.view
            && view != self.view
        {
            self.finish_paint_stroke();
            if self.design.image_preview_active() {
                self.status = Some(
                    "Apply or Cancel the adjustment/filter preview before leaving the artwork canvas"
                        .to_string(),
                );
            } else {
                self.view = view;
                if view == AppView::Cut
                    && self.cut.source == CutSourceMode::SelectedArtwork
                    && self.active_raster_cut_is_empty()
                {
                    self.status = Some(
                        "The active paint layer is empty. Draw on it or choose another cut source before sending."
                            .to_string(),
                    );
                }
            }
        }
        if shell.reset_panels {
            self.panel_epoch = self.panel_epoch.wrapping_add(1);
        }
        if shell.settings {
            self.settings_open = true;
        }
        if shell.about {
            self.about_open = true;
        }
        if shell.new {
            self.open_new_project_dialog();
        }
        if shell.open {
            self.open_project_dialog();
        }
        if shell.image {
            self.load_image_dialog();
        }
        if shell.save_as || shell.save {
            self.finish_paint_stroke();
            self.save_project(shell.save_as);
        }
        if shell.add_artwork {
            self.add_artwork_dialog();
        }
        if shell.reload {
            self.reload_document();
        }
        if shell.trim {
            self.trim_canvas_to_artwork();
        }
        if shell.export {
            self.export_selected_job();
        }
        if shell.export_svg {
            self.export_selected_svg();
        }
        if shell.export_artwork_svg {
            self.export_artwork_svg();
        }
        if shell.fit_sheet
            && let Some(doc) = self.doc.as_ref()
        {
            let changed = self.cut.fit_to_media(doc);
            self.cut.layout_changed();
            self.status = Some(if changed {
                "Fitted the artwork to the loaded vinyl".to_string()
            } else {
                "The artwork already fills the loaded vinyl".to_string()
            });
        }
        if shell.undo || shell.redo {
            self.finish_paint_stroke();
            let changed = self
                .doc
                .as_mut()
                .is_some_and(|doc| if shell.undo { doc.undo() } else { doc.redo() });
            if changed {
                self.cut.layout_changed();
                self.design.clear_image_feedback();
                self.design.clear_image_preview();
            }
        }
        if shell.duplicate {
            let mut message = None;
            let mut error = None;
            if let Some(doc) = self.doc.as_mut() {
                let id = doc.active_layer_id;
                if doc.is_background_locked(id) {
                    error = Some("The background is locked".to_string());
                } else if let Some(copy) = doc.duplicate_layer(id) {
                    doc.active_layer_id = copy;
                    message = Some("Duplicated the selected object".to_string());
                }
            }
            if message.is_some() {
                self.cut.layout_changed();
            }
            self.status = error.or(message);
        }
        if shell.forward || shell.backward {
            let mut moved = false;
            if let Some(doc) = self.doc.as_mut() {
                let id = doc.active_layer_id;
                moved = if shell.forward {
                    doc.move_layer_up(id)
                } else {
                    doc.move_layer_down(id)
                };
            }
            if moved {
                self.cut.layout_changed();
                self.status = Some(if shell.forward {
                    "Brought the object forward".to_string()
                } else {
                    "Sent the object backward".to_string()
                });
            } else if self.doc.is_some() {
                self.status = Some("The object is already at the edge of the stack".to_string());
            }
        }
        if shell.delete
            && let Some(doc) = self.doc.as_mut()
        {
            let id = doc.active_layer_id;
            if doc.is_background_locked(id) {
                self.status = Some("The background is locked".to_string());
            } else if doc.layers.len() <= 1 {
                self.status = Some("The project needs at least one layer".to_string());
            } else if doc.delete_layer(id) {
                self.cut.layout_changed();
                self.status = Some("Deleted the selected object".to_string());
            }
        }

        self.show_settings(&ctx);
        self.show_about(&ctx);

        let shortcuts_allowed = !self.new_project.open && !self.raster_import.open;
        if shortcuts_allowed && let Some(shortcut) = project_shortcut(&ctx) {
            match shortcut {
                ProjectShortcut::Open => self.open_project_dialog(),
                ProjectShortcut::Save => {
                    self.finish_paint_stroke();
                    self.save_project(false);
                }
                ProjectShortcut::SaveAs => {
                    self.finish_paint_stroke();
                    self.save_project(true);
                }
            }
        }
        if shortcuts_allowed && let Some(shortcut) = doc_shortcut(&ctx) {
            self.finish_paint_stroke();
            let changed = self.doc.as_mut().is_some_and(|doc| match shortcut {
                DocShortcut::Undo => doc.undo(),
                DocShortcut::Redo => doc.redo(),
            });
            if changed {
                self.cut.layout_changed();
                self.design.clear_image_feedback();
                self.design.clear_image_preview();
            }
        }

        // Screens differ, so the panels open at a share of the window rather
        // than a fixed width, and keep a floor and a ceiling for that share.
        let window_width = ui.available_width();
        let design_default = (window_width * DESIGN_PANEL_FRACTION)
            .clamp(DESIGN_PANEL_MIN_WIDTH, DESIGN_PANEL_MAX_DEFAULT);
        let cutter_default = (window_width * CUTTER_PANEL_FRACTION)
            .clamp(CUTTER_PANEL_MIN_WIDTH, CUTTER_PANEL_MAX_DEFAULT);
        let design_id = format!("cutbear_design{}", self.panel_epoch);
        let cutter_id = format!("cutbear_panel{}", self.panel_epoch);
        let design_scroll = format!("cutbear_design_scroll{}", self.panel_epoch);

        if self.doc.is_some() && self.view == AppView::Image {
            egui::Panel::left(format!("cutbear_tools{}", self.panel_epoch))
                .exact_size(TOOL_RAIL_WIDTH)
                .resizable(false)
                .frame(
                    egui::Frame::NONE
                        .fill(look::bar_bg(ui))
                        .stroke(Stroke::new(1.0, look::border(ui))),
                )
                .show(ui, |ui| self.show_tool_rail(ui));
            egui::Panel::right(design_id)
                .default_size(design_default)
                .min_size(DESIGN_PANEL_MIN_WIDTH)
                .resizable(true)
                .show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt(design_scroll)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            let (doc, design, cut) =
                                (&mut self.doc, &mut self.design, &mut self.cut);
                            if let Some(doc) = doc.as_mut() {
                                design.show(ui, doc, cut);
                            }
                        });
                });
        }

        if self.doc.is_some() && (self.view == AppView::Cut || self.cut.is_running()) {
            let doc_sequence = self.doc_sequence;
            let mut action = CutBearAction::None;
            {
                let doc = self.doc.as_ref();
                let cut = &mut self.cut;
                egui::Panel::right(cutter_id)
                    .default_size(cutter_default)
                    .min_size(CUTTER_PANEL_MIN_WIDTH)
                    .resizable(true)
                    .show(ui, |ui| {
                        // The panel owns its scrolling: the frame and the footer
                        // stay put and only the stage body scrolls.
                        if let Some(doc) = doc {
                            action = show_cutbear_panel(ui, doc, doc_sequence, cut);
                        }
                    });
            }
            self.handle_action(action);
            if self.cut.units != self.settings.units
                || self.settings.vinyl != Some(self.cut.vinyl)
                || self.settings.saved_vinyl != self.cut.saved_vinyl
                || self.settings.saved_jobs.as_slice() != self.cut.saved_jobs()
            {
                self.settings.units = self.cut.units;
                self.settings.vinyl = Some(self.cut.vinyl);
                self.settings.saved_vinyl = self.cut.saved_vinyl.clone();
                self.settings.saved_jobs = self.cut.saved_jobs().to_vec();
                if let Err(error) = self.ui.save(&self.settings) {
                    self.status = Some(error);
                }
            }
        }

        if self.view == AppView::Image
            && let Some(doc) = self.doc.as_ref()
        {
            let cut = &mut self.cut;
            cut.ensure_preview(doc);
        }

        welcome.merge(self.show_canvas_panel(ui));
        if welcome.open {
            self.open_project_dialog();
        }
        if welcome.new {
            self.open_new_project_dialog();
        }
        if welcome.image {
            self.load_image_dialog();
        }
        if let Some(path) = welcome.recent {
            self.open_path(&path);
        }
        self.show_new_project_dialog(&ctx);
        self.show_raster_import_dialog(&ctx);

        // Never snapshot the document halfway through a mouse stroke: the
        // engine's undo entry only exists when the stroke is finished.
        let autosave_result = if self.image_preview.stroke.is_some() {
            None
        } else {
            self.doc
                .as_mut()
                .and_then(|doc| self.autosave.poll(doc, self.doc_path.as_deref()))
        };
        if let Some(Err(error)) = autosave_result {
            self.status = Some(format!("Autosave failed: {error}"));
        }
        if self
            .doc
            .as_ref()
            .is_some_and(|doc| self.autosave.is_dirty(doc))
        {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }

    fn on_exit(&mut self) {
        let snapshot = self.queue_snapshot();
        let slot = self.autosave.slot();
        self.autosave.shutdown();
        self.queue.save_quietly(&snapshot, slot);
    }
}

/// Shortens a long status for the header. The full message stays on hover,
/// and a bounded label cannot run left over the project name.
/// A PostScript companion next to a raster file, such as `ohgeeze.eps` for
/// `ohgeeze.jpg`. The vector file cuts the artwork's true curves, so the
/// image is only a preview when the companion exists.
fn vector_companion(path: &Path) -> Option<PathBuf> {
    let stem = path.file_stem()?;
    let parent = path.parent()?;
    ["eps", "EPS", "ps", "PS"].iter().find_map(|extension| {
        let candidate = parent.join(format!("{}.{extension}", stem.to_string_lossy()));
        candidate.is_file().then_some(candidate)
    })
}

/// The bottom-most raster layer, which is what an opened image becomes.
fn first_raster_layer_id(doc: &CanvasDoc) -> Option<LayerId> {
    doc.layers
        .iter()
        .find(|layer| layer.as_raster().is_some())
        .map(|layer| layer.id)
}

fn is_raster_path(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|value| value.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("png" | "jpg" | "jpeg" | "webp" | "gif" | "tif" | "tiff" | "bmp" | "tga" | "ico")
    )
}

/// Converts traced, document-space polylines into a vector path with corner anchors.
pub(crate) fn polylines_to_vector_path(polylines: &[Polyline]) -> VectorPath {
    VectorPath {
        subpaths: polylines
            .iter()
            .filter_map(|polyline| {
                if polyline.points.len() < 2 {
                    return None;
                }
                Some(VectorSubpath {
                    points: polyline
                        .points
                        .iter()
                        .map(|point| AnchorPoint::corner(point.x, point.y))
                        .collect(),
                    closed: polyline.closed,
                })
            })
            .collect(),
    }
}

/// Traces a raster layer and adds the result as an editable vector cut layer.
fn trace_raster_to_vector(
    doc: &mut CanvasDoc,
    source: LayerId,
    settings: RasterTraceSettings,
) -> Result<(LayerId, usize, usize), String> {
    let (name, polylines) = {
        let layer = doc
            .layer(source)
            .ok_or_else(|| "the raster layer disappeared".to_string())?;
        let name = layer.name.clone();
        let polylines = trace_layer_pixels(layer, settings, None)
            .map_err(|error| format!("Trace failed: {error}"))?;
        (name, polylines)
    };
    if polylines.is_empty() {
        return Err(format!(
            "No pixels matched {} at threshold {}. Adjust the color or threshold and try again.",
            settings.mode.label(),
            settings.threshold
        ));
    }
    let path = polylines_to_vector_path(&polylines);
    let subpaths = path.subpaths.len();
    let id = doc.add_vector_layer(
        format!("Traced {name}"),
        VectorContent::Path {
            path,
            fill: VectorFill::None,
            stroke: Some(VectorStroke {
                color: ColorRgba8::from_rgba(30, 30, 28, 255),
                width: 1.0,
                cap: StrokeCap::Round,
                join: StrokeJoin::Round,
                dash: Vec::new(),
            }),
        },
        Affine2D::IDENTITY,
    );
    Ok((id, polylines.len(), subpaths))
}

/// Traces a raster layer into one editable fill layer per distinct colour, so
/// a multi-colour decal keeps its colours instead of flattening to one outline.
pub(crate) fn trace_raster_colours_to_layers(
    doc: &mut CanvasDoc,
    source: LayerId,
    max_colours: usize,
) -> Result<(usize, usize), String> {
    let (name, traces) = {
        let layer = doc
            .layer(source)
            .ok_or_else(|| "the raster layer disappeared".to_string())?;
        let name = layer
            .name
            .trim_start_matches("Place Image (")
            .trim_end_matches(')')
            .to_string();
        let raster = layer
            .as_raster()
            .ok_or_else(|| "Colour tracing needs an image layer".to_string())?;
        let traces = trace_raster_layer_colours(raster, max_colours, None)
            .map_err(|error| format!("Colour trace failed: {error}"))?;
        (name, traces)
    };
    if traces.is_empty() {
        return Err(
            "No ink was found: white and transparent pixels are treated as the page".to_string(),
        );
    }
    let layers = traces.len();
    let mut contours = 0usize;
    for trace in traces {
        let path = polylines_to_vector_path(&trace.polylines);
        contours += path.subpaths.len();
        doc.add_vector_layer(
            format!(
                "Traced {name} #{:02X}{:02X}{:02X}",
                trace.color.r, trace.color.g, trace.color.b
            ),
            VectorContent::Path {
                path,
                fill: VectorFill::Solid(trace.color),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
    }
    Ok((layers, contours))
}

#[cfg(not(test))]
fn import_svg_or_psd_with_timeout(path: &Path) -> Result<CanvasDoc, String> {
    let program = std::env::current_exe()
        .map_err(|error| format!("failed to find the CutBear executable: {error}"))?;
    cutbear_core::import_through_child(&program, path)
}

#[cfg(test)]
fn import_svg_or_psd_with_timeout(path: &Path) -> Result<CanvasDoc, String> {
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    match extension.as_str() {
        "svg" => editor_core::open_svg_file(path),
        "psd" => editor_core::load_psd_file(path),
        other => Err(format!("{other} is not an SVG or PSD file")),
    }
}

/// Adds the visible vector layers of `path` to `target`, fitted into the cell
/// that `slot` of `slots` picks on the sheet.
fn add_artwork_to_doc(
    target: &mut CanvasDoc,
    path: &Path,
    slot: usize,
    slots: usize,
) -> Result<(usize, Vec<String>), String> {
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    let supported = matches!(
        extension.as_str(),
        "png"
            | "jpg"
            | "jpeg"
            | "webp"
            | "gif"
            | "tif"
            | "tiff"
            | "bmp"
            | "tga"
            | "ico"
            | "svg"
            | "pdf"
            | "ai"
            | "dxf"
            | "eps"
            | "ps"
            | "psd"
            | "rpsd"
    );
    if !supported {
        return Err(format!(
            "{extension} is not a vector or image format; use Open Project for layered documents"
        ));
    }
    check_import_file(path, "artwork")?;
    if matches!(
        extension.as_str(),
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "tif" | "tiff" | "bmp" | "tga" | "ico"
    ) {
        place_image_in_cell(target, path, slot, slots)?;
        return Ok((1, Vec::new()));
    }

    let (source, warnings) = match extension.as_str() {
        "svg" | "psd" => (import_svg_or_psd_with_timeout(path)?, Vec::new()),
        "pdf" | "ai" => {
            let imported = load_pdf(path)?;
            (imported.doc, imported.warnings)
        }
        "dxf" => {
            let imported = load_dxf(path)?;
            (imported.doc, imported.warnings)
        }
        "eps" | "ps" => {
            let imported = load_eps(path)?;
            (imported.doc, imported.warnings)
        }
        "rpsd" => (load_rpsd_file(path)?, Vec::new()),
        other => {
            return Err(format!(
                "{other} is not a vector or image format; use Open Project for layered documents"
            ));
        }
    };

    let source_dpi = source.dpi.max(1.0);
    let target_dpi = target.dpi.max(1.0);
    let source_width_mm = source.width as f32 * 25.4 / source_dpi;
    let source_height_mm = source.height as f32 * 25.4 / source_dpi;
    if source_width_mm <= 0.0 || source_height_mm <= 0.0 {
        return Err("the source artwork has no drawable area".to_string());
    }
    let (cell_x, cell_y, cell_w, cell_h) = artwork_cell(target, slot, slots);
    let cell_width_mm = cell_w * 25.4 / target_dpi;
    let cell_height_mm = cell_h * 25.4 / target_dpi;
    let fit = (cell_width_mm / source_width_mm)
        .min(cell_height_mm / source_height_mm)
        .max(0.01);
    let scale = fit * target_dpi / source_dpi;
    let offset_x = cell_x + (cell_w - source.width as f32 * scale) * 0.5;
    let offset_y = cell_y + (cell_h - source.height as f32 * scale) * 0.5;
    let base = Affine2D {
        sx: scale,
        ky: 0.0,
        kx: 0.0,
        sy: scale,
        tx: offset_x,
        ty: offset_y,
    };

    let mut count = 0usize;
    for info in cut_layers(&source) {
        if !info.visible {
            continue;
        }
        let Some(layer) = source.layer(info.id) else {
            continue;
        };
        let LayerKind::Vector(vector) = &layer.kind else {
            continue;
        };
        let transform = compose_affine(vector.transform, base);
        if let VectorContent::Svg { raw_svg, .. } = &vector.content {
            let added = add_svg_colour_layers(target, &layer.name, raw_svg, transform);
            if !added.is_empty() {
                count += added.len();
                continue;
            }
        }
        target.add_vector_layer(layer.name.clone(), vector.content.clone(), transform);
        count += 1;
    }
    if count == 0 {
        return Err(
            "the file has no visible vector layers; use Open Project for a raster-only document"
                .to_string(),
        );
    }
    Ok((count, warnings))
}

/// Replaces every imported SVG layer in `doc` with one editable fill layer per
/// solid colour, so a one- or two-colour sign keeps every colour as a layer
/// and as its own colour job. An artwork with a gradient or pattern paint has
/// no single colour per path and stays a live SVG layer.
fn split_svg_colour_layers(doc: &mut CanvasDoc) -> usize {
    let sources: Vec<(LayerId, String, String, Affine2D, bool)> = doc
        .layers
        .iter()
        .filter_map(|layer| {
            let vector = layer.as_vector()?;
            let VectorContent::Svg { raw_svg, .. } = &vector.content else {
                return None;
            };
            Some((
                layer.id,
                layer.name.clone(),
                raw_svg.clone(),
                vector.transform,
                layer.visible,
            ))
        })
        .collect();
    let mut split = 0;
    for (id, name, raw_svg, transform, visible) in sources {
        let added = add_svg_colour_layers(doc, &name, &raw_svg, transform);
        if added.is_empty() {
            continue;
        }
        for layer_id in &added {
            if let Some(layer) = doc.layer_mut(*layer_id) {
                layer.visible = visible;
            }
        }
        doc.delete_layer(id);
        doc.active_layer_id = added[added.len() - 1];
        split += added.len();
    }
    split
}

/// Adds one fill layer per solid colour in an SVG. Returns the new layers, or
/// none when the artwork cannot be split faithfully and should stay an SVG.
fn add_svg_colour_layers(
    doc: &mut CanvasDoc,
    name: &str,
    raw_svg: &str,
    transform: Affine2D,
) -> Vec<LayerId> {
    let Ok(geometry) = svg_cut_geometry(raw_svg) else {
        return Vec::new();
    };
    if geometry.has_non_solid_fill {
        return Vec::new();
    }
    let colours = &geometry.colours;
    if colours.is_empty() {
        return Vec::new();
    }
    colours
        .iter()
        .map(|entry| {
            doc.add_vector_layer(
                format!("{name} #{}", hex_colour(entry.color)),
                VectorContent::Path {
                    path: entry.path.clone(),
                    fill: VectorFill::Solid(entry.color),
                    stroke: None,
                },
                transform,
            )
        })
        .collect()
}

fn hex_colour(color: ColorRgba8) -> String {
    format!("{:02X}{:02X}{:02X}", color.r, color.g, color.b)
}

/// The cell a file goes in when several are picked at once: up to three
/// across, then a new row, so six logos land as two rows of three rather than
/// one pile in the middle of the sheet.
fn artwork_cell(target: &CanvasDoc, slot: usize, slots: usize) -> (f32, f32, f32, f32) {
    let slots = slots.max(1);
    let columns = slots.min(3);
    let rows = slots.div_ceil(columns);
    let cell_w = target.width as f32 / columns as f32;
    let cell_h = target.height as f32 / rows as f32;
    let column = slot % columns;
    let row = (slot / columns).min(rows.saturating_sub(1));
    (column as f32 * cell_w, row as f32 * cell_h, cell_w, cell_h)
}

/// Places one raster image into its cell, scaled down to fit. A single file
/// fills the sheet, exactly as the one-layer placement does.
fn place_image_in_cell(
    target: &mut CanvasDoc,
    path: &Path,
    slot: usize,
    slots: usize,
) -> Result<LayerId, String> {
    let mut image = load_image_file(path)?;
    let (cell_x, cell_y, cell_w, cell_h) = artwork_cell(target, slot, slots);
    let fit = (cell_w / image.width as f32)
        .min(cell_h / image.height as f32)
        .min(1.0);
    if fit < 1.0 {
        let width = ((image.width as f32 * fit).round() as u32).max(1);
        let height = ((image.height as f32 * fit).round() as u32).max(1);
        image.resize_image(width, height, ResampleFilter::Bicubic);
    }
    let (width, height) = (image.width, image.height);
    let mut pixels = vec![ColorRgba8::from_rgba(0, 0, 0, 0); width as usize * height as usize];
    for layer in &image.layers {
        if !layer.visible {
            continue;
        }
        let Some(raster) = layer.as_raster() else {
            continue;
        };
        for y in 0..height as i32 {
            for x in 0..width as i32 {
                let color = raster.tiles.get_pixel(x, y);
                if color.a != 0 {
                    let index = y as usize * width as usize + x as usize;
                    pixels[index] = over_color(color, pixels[index]);
                }
            }
        }
    }
    let name = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("Image")
        .to_string();
    let offset_x = (cell_x + (cell_w - width as f32) * 0.5).round() as i32;
    let offset_y = (cell_y + (cell_h - height as f32) * 0.5).round() as i32;
    let id = target.add_raster_layer(format!("Place Image ({name})"));
    if let Some(raster) = target.layer_mut(id).and_then(|layer| layer.as_raster_mut()) {
        raster.offset_x = offset_x;
        raster.offset_y = offset_y;
        for y in 0..height as i32 {
            for x in 0..width as i32 {
                let color = pixels[y as usize * width as usize + x as usize];
                if color.a != 0 {
                    raster.tiles.set_pixel(x, y, color);
                }
            }
        }
    }
    Ok(id)
}

/// Source-over compositing for the flat image a placed layer carries.
fn over_color(source: ColorRgba8, destination: ColorRgba8) -> ColorRgba8 {
    let sa = f32::from(source.a) / 255.0;
    let da = f32::from(destination.a) / 255.0;
    let alpha = sa + da * (1.0 - sa);
    if alpha <= 0.0 {
        return ColorRgba8::from_rgba(0, 0, 0, 0);
    }
    let channel = |src: u8, dst: u8| {
        ((f32::from(src) * sa + f32::from(dst) * da * (1.0 - sa)) / alpha)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    ColorRgba8::from_rgba(
        channel(source.r, destination.r),
        channel(source.g, destination.g),
        channel(source.b, destination.b),
        (alpha * 255.0).round().clamp(0.0, 255.0) as u8,
    )
}

pub(crate) fn compose_affine(first: Affine2D, second: Affine2D) -> Affine2D {
    Affine2D {
        sx: second.sx * first.sx + second.kx * first.ky,
        ky: second.ky * first.sx + second.sy * first.ky,
        kx: second.sx * first.kx + second.kx * first.sy,
        sy: second.ky * first.kx + second.sy * first.sy,
        tx: second.sx * first.tx + second.kx * first.ty + second.tx,
        ty: second.ky * first.tx + second.sy * first.ty + second.ty,
    }
}

/// The Cut screen: the vinyl sheet at true proportions, the job repeated across
/// it, and the instance count and spacing that control the repeat.
fn paint_layout(
    ui: &mut egui::Ui,
    doc: &CanvasDoc,
    cut: &mut CutBearState,
    status: &mut Option<String>,
) {
    ui.add_space(6.0);
    let units = cut.units;
    let vinyl = cut.vinyl;
    let feed = if vinyl.pin_feed { "pin feed" } else { "roll" };
    ui.horizontal_wrapped(|ui| {
        ui.heading(RichText::new("Cut").color(look::text(ui)));
        ui.label(
            RichText::new(format!(
                "{feed} · full {} · usable {}",
                layout_dimension(units, vinyl.full_width_mm),
                layout_dimension(units, vinyl.usable_width_mm())
            ))
            .size(13.0)
            .color(look::muted(ui)),
        );
    });
    ui.label(
        RichText::new("The sheet is drawn to scale, so a 10 cm shape measures 10 cm on the vinyl.")
            .size(13.0)
            .color(look::muted(ui)),
    );
    ui.add_space(2.0);

    let mut changed = false;
    ui.horizontal_wrapped(|ui| {
        ui.label("Instances");
        changed |= stepped_count(ui, &mut cut.layout.copies_x, 1..=20);
        ui.label("across");
        changed |= stepped_count(ui, &mut cut.layout.copies_y, 1..=20);
        ui.label("along");
        ui.separator();
        ui.label("Gap");
        let mut gap = units.from_mm(cut.layout.gap_mm);
        let max_gap = units.from_mm(100.0);
        if stepped_value(
            ui,
            &mut gap,
            0.5,
            0.0..=max_gap,
            &format!(" {}", units.suffix()),
        ) {
            cut.layout.gap_mm = units.to_mm(gap);
            changed = true;
        }
        ui.label(
            RichText::new(format!(
                "{} instance(s)",
                cut.layout.copies_x * cut.layout.copies_y
            ))
            .small()
            .color(look::muted(ui)),
        );
        if ui
            .button("Fit artwork to sheet")
            .on_hover_text("Scale the artwork so it fills the cut area")
            .clicked()
        {
            let fitted = cut.fit_to_media(doc);
            *status = Some(if fitted {
                "Fitted the artwork to the loaded vinyl".to_string()
            } else {
                "The artwork already fills the loaded vinyl".to_string()
            });
            changed = true;
        }
        if (cut.layout.copies_x > 1 || cut.layout.copies_y > 1)
            && ui.small_button("Single copy").clicked()
        {
            cut.layout.copies_x = 1;
            cut.layout.copies_y = 1;
            changed = true;
        }
    });
    ui.horizontal_wrapped(|ui| {
        changed |= cutbear_ui::artwork_size_fields(ui, doc, cut);
        ui.label("Rotation");
        changed |= stepped_value(
            ui,
            &mut cut.layout.rotation_degrees,
            1.0,
            -360.0..=360.0,
            "°",
        );
        if ui.small_button("90°").clicked() {
            cut.layout.rotation_degrees =
                (cut.layout.rotation_degrees + 90.0).rem_euclid(360.0);
            changed = true;
        }
        if ui.small_button("-90°").clicked() {
            cut.layout.rotation_degrees =
                (cut.layout.rotation_degrees - 90.0).rem_euclid(360.0);
            changed = true;
        }
        if ui.small_button("0°").clicked() {
            cut.layout.rotation_degrees = 0.0;
            changed = true;
        }
        changed |= ui
            .checkbox(&mut cut.layout.mirror_horizontal, "Mirror")
            .on_hover_text("Reverse the job for cutting on the back of the media")
            .changed();
        changed |= ui
            .checkbox(&mut cut.layout.nest_copies, "True-shape copies")
            .on_hover_text("Pack the copies by their real outline instead of a grid")
            .changed();
        changed |= ui
            .checkbox(&mut cut.layout.tile_oversized, "Tile oversized")
            .on_hover_text("Split artwork larger than the sheet into numbered sheets")
            .changed();
        if cut.layout.tile_oversized {
            ui.label("Overlap");
            let mut overlap = units.from_mm(cut.layout.tile_overlap_mm);
            if stepped_value(
                ui,
                &mut overlap,
                0.5,
                0.0..=units.from_mm(100.0),
                &format!(" {}", units.suffix()),
            ) {
                cut.layout.tile_overlap_mm = units.to_mm(overlap);
                changed = true;
            }
        }
        ui.separator();
        changed |= ui
            .checkbox(&mut cut.production.weed_box, "Weed box")
            .on_hover_text("Box the artwork in with a margin for weeding")
            .changed();
        changed |= ui
            .checkbox(&mut cut.production.weed_sections, "Easy-weed sections")
            .on_hover_text(
                "Cut a split line through every empty band, so a large waste web lifts in smaller pieces",
            )
            .changed();
        if cut.production.weed_box || cut.production.weed_sections {
            ui.label("Weed margin");
            let mut margin = units.from_mm(cut.production.weed_margin_mm);
            if stepped_value(
                ui,
                &mut margin,
                0.5,
                0.0..=units.from_mm(50.0),
                &format!(" {}", units.suffix()),
            ) {
                cut.production.weed_margin_mm = units.to_mm(margin);
                changed = true;
            }
        }
    });
    if changed && cut.fit_cut_area_to_job {
        cutbear_ui::fit_cut_area_to_job(doc, cut);
    }
    if changed {
        cut.layout_changed();
    }

    let sheet_count = cut.tiling.as_ref().map_or(0, |tiling| tiling.sheets.len());
    if sheet_count > 1 {
        ui.horizontal_wrapped(|ui| {
            if ui
                .small_button("Previous sheet")
                .on_hover_text("The sheet before this one")
                .clicked()
            {
                cut.sheet_index = cut.sheet_index.saturating_sub(1);
            }
            ui.label(format!(
                "Sheet {} of {}",
                cut.sheet_index.min(sheet_count - 1) + 1,
                sheet_count
            ));
            if ui
                .small_button("Next sheet")
                .on_hover_text("The next sheet in the tiled job")
                .clicked()
            {
                cut.sheet_index = (cut.sheet_index + 1).min(sheet_count - 1);
            }
        });
        cutbear_ui::paging_note_widget(ui, doc, cut);
    }

    let fit_error = if cut.preview.is_none() && cut.tiling.is_none() {
        cut.preview_error.clone()
    } else {
        None
    };
    if let Some(error) = &fit_error {
        let mut fit_now = false;
        egui::Frame::NONE
            .fill(Color32::from_rgb(54, 32, 32))
            .inner_margin(egui::Margin::same(8))
            .corner_radius(CornerRadius::same(4))
            .show(ui, |ui| {
                ui.label(
                    RichText::new("The job does not fit the sheet")
                        .strong()
                        .color(ERROR),
                );
                ui.label(RichText::new(error).color(ERROR));
                ui.label(
                    RichText::new(
                        "Or set Origin to 0, widen the cut area in Placement, or tick Tile \
                         oversized.",
                    )
                    .small()
                    .color(look::muted(ui)),
                );
                fit_now = ui
                    .button("Scale to fit cut area")
                    .on_hover_text(
                        "Scale the artwork down so it fits inside the cut area after the origin",
                    )
                    .clicked();
            });
        if fit_now {
            cut.fit_to_media(doc);
            cut.layout_changed();
            cut.ensure_preview(doc);
        }
        ui.add_space(4.0);
    }

    let margin = if vinyl.pin_feed {
        vinyl.edge_margin_mm
    } else {
        0.0
    };
    // A colour preview carries that colour's own, smaller cut area, so the
    // sheet drawn here is the piece of vinyl the colour job really feeds.
    let area = cut.preview_layout();
    let full_width = vinyl.full_width_mm.max(1.0);
    let sheet_height = area.media_height_mm.max(1.0);
    let cut_width = area.media_width_mm.max(1.0);

    let available = ui.available_size();
    let (outer, _) = ui.allocate_exact_size(available, Sense::hover());
    let sheet_rect = fit_rect(outer.shrink2(vec2(30.0, 54.0)), full_width, sheet_height);
    let painter = ui.painter_at(outer);
    painter.rect_filled(
        sheet_rect.expand(2.0),
        CornerRadius::same(2),
        Color32::from_rgb(198, 197, 191),
    );
    painter.rect_filled(
        sheet_rect,
        CornerRadius::same(2),
        Color32::from_rgb(232, 231, 226),
    );

    let strip = sheet_rect.width() * (margin / full_width);
    // The cut area is the job's own media width, which can be narrower than the
    // loaded stock. Projecting millimetres across the whole stock would stretch
    // the job, so the cut area keeps its share of the sheet and the spare vinyl
    // stays visible beside it.
    let cut_fraction = cut_area_fraction(cut_width, full_width);
    let spare = (sheet_rect.width() - 2.0 * strip - sheet_rect.width() * cut_fraction).max(0.0);
    let cut_rect = egui::Rect::from_min_size(
        pos2(sheet_rect.left() + strip, sheet_rect.top()),
        vec2(sheet_rect.width() * cut_fraction, sheet_rect.height()),
    );
    if strip > 0.0 {
        for strip_rect in [
            egui::Rect::from_min_max(
                sheet_rect.left_top(),
                pos2(cut_rect.left(), sheet_rect.bottom()),
            ),
            egui::Rect::from_min_max(
                pos2(cut_rect.right(), sheet_rect.top()),
                sheet_rect.right_bottom(),
            ),
        ] {
            painter.rect_filled(
                strip_rect,
                CornerRadius::same(2),
                Color32::from_rgb(203, 201, 194),
            );
        }
        painter.text(
            pos2(sheet_rect.left() + strip * 0.5, sheet_rect.center().y),
            Align2::CENTER_CENTER,
            "pins",
            FontId::proportional(12.0),
            Color32::from_rgb(96, 94, 88),
        );
        painter.text(
            pos2(sheet_rect.right() - strip * 0.5, sheet_rect.center().y),
            Align2::CENTER_CENTER,
            "pins",
            FontId::proportional(12.0),
            Color32::from_rgb(96, 94, 88),
        );
    }
    if spare > 1.0 {
        painter.rect_filled(
            egui::Rect::from_min_max(
                pos2(cut_rect.right(), sheet_rect.top()),
                pos2(cut_rect.right() + spare, sheet_rect.bottom()),
            ),
            CornerRadius::ZERO,
            Color32::from_rgb(222, 220, 214),
        );
        painter.text(
            pos2(cut_rect.right() + spare * 0.5, sheet_rect.top() + 8.0),
            Align2::CENTER_TOP,
            "spare",
            FontId::proportional(12.0),
            Color32::from_rgb(120, 118, 112),
        );
    }
    painter.rect_stroke(
        cut_rect,
        CornerRadius::ZERO,
        Stroke::new(1.0, look::accent(ui)),
        egui::StrokeKind::Inside,
    );

    let project = |x: f32, y: f32| {
        pos2(
            cut_rect.min.x + cut_rect.width() * (x / cut_width),
            cut_rect.max.y - cut_rect.height() * (y / sheet_height),
        )
    };

    // A tiled job has no single-sheet preview, so the sheet shows the selected
    // tile; the pager above the sheet moves between them.
    let drawn_paths: &[cutbear_plotter::Polyline] = if let Some(tiling) = cut.tiling.as_ref() {
        let index = cut.sheet_index.min(tiling.sheets.len().saturating_sub(1));
        &tiling.sheets[index].job.polylines
    } else if let Some(plan) = cut.preview.as_ref() {
        &plan.job.polylines
    } else {
        &[]
    };
    for path in drawn_paths {
        let mut points: Vec<egui::Pos2> = path.points.iter().map(|p| project(p.x, p.y)).collect();
        if points.len() < 2 {
            continue;
        }
        if path.closed {
            points.push(points[0]);
        }
        painter.add(egui::Shape::line(
            points,
            Stroke::new(1.2, Color32::from_rgb(32, 32, 30)),
        ));
    }

    let (art_width_mm, art_height_mm) = cut
        .preview
        .as_ref()
        .filter(|_| cut.color_preview.is_some())
        .map_or_else(
            || artwork_size_mm(doc, area),
            |plan| (plan.width_mm, plan.height_mm),
        );
    let artwork_fits = art_width_mm <= cut_width + 0.05 && art_height_mm <= sheet_height + 0.05;
    painter.text(
        pos2(sheet_rect.center().x, sheet_rect.bottom() + 6.0),
        Align2::CENTER_TOP,
        {
            let sheet = cut
                .tiling
                .as_ref()
                .filter(|tiling| tiling.sheets.len() > 1)
                .map(|tiling| {
                    format!(
                        "sheet {} of {} · ",
                        cut.sheet_index.min(tiling.sheets.len().saturating_sub(1)) + 1,
                        tiling.sheets.len()
                    )
                })
                .unwrap_or_default();
            format!(
                "{sheet}{} vinyl · {} cut area",
                layout_dimension(units, full_width),
                layout_dimension(units, cut_width)
            )
        },
        FontId::proportional(14.0),
        look::text(ui),
    );
    painter.text(
        pos2(sheet_rect.center().x, sheet_rect.bottom() + 26.0),
        Align2::CENTER_TOP,
        format!("artwork {}", units.format_pair(art_width_mm, art_height_mm)),
        FontId::proportional(14.0),
        if artwork_fits { look::text(ui) } else { ERROR },
    );
}

/// One measurement in the chosen units, e.g. `14.00 in`.
fn layout_dimension(units: CutUnits, mm: f32) -> String {
    format!("{:.2} {}", units.from_mm(mm), units.suffix())
}

/// A numeric field with - and + buttons, so the mouse alone can change it.
fn stepped_value(
    ui: &mut egui::Ui,
    value: &mut f32,
    step: f32,
    range: std::ops::RangeInclusive<f32>,
    suffix: &str,
) -> bool {
    let (low, high) = (*range.start(), *range.end());
    let mut changed = false;
    if ui.small_button("-").on_hover_text("Decrease").clicked() {
        *value = (*value - step).clamp(low, high);
        changed = true;
    }
    changed |= ui
        .add(
            egui::DragValue::new(value)
                .range(range)
                .speed(step)
                .update_while_editing(false)
                .suffix(suffix),
        )
        .changed();
    if ui.small_button("+").on_hover_text("Increase").clicked() {
        *value = (*value + step).clamp(low, high);
        changed = true;
    }
    changed
}

/// The same stepper for a whole-number count.
fn stepped_count(ui: &mut egui::Ui, value: &mut u32, range: std::ops::RangeInclusive<u32>) -> bool {
    let (low, high) = (*range.start(), *range.end());
    let mut changed = false;
    if ui.small_button("-").on_hover_text("One fewer").clicked() {
        *value = (*value).saturating_sub(1).max(low);
        changed = true;
    }
    changed |= ui
        .add(
            egui::DragValue::new(value)
                .range(range)
                .speed(1.0)
                .update_while_editing(false),
        )
        .changed();
    if ui.small_button("+").on_hover_text("One more").clicked() {
        *value = (*value + 1).min(high);
        changed = true;
    }
    changed
}

/// The artwork's own footprint in millimetres at the current scale and
/// rotation, so the sheet can show whether a given size will fit.
fn artwork_size_mm(doc: &CanvasDoc, layout: CutLayout) -> (f32, f32) {
    let dpi = if doc.dpi.is_finite() && doc.dpi > 0.0 {
        doc.dpi
    } else {
        96.0
    };
    let mm_per_px = 25.4 / dpi;
    let scale = if layout.scale_percent.is_finite() {
        (layout.scale_percent / 100.0).max(0.0)
    } else {
        1.0
    };
    let scale_y = layout.scale_y();
    let width = doc.width as f32 * mm_per_px * scale;
    let height = doc.height as f32 * mm_per_px * scale_y;
    let angle = if layout.rotation_degrees.is_finite() {
        layout.rotation_degrees.to_radians()
    } else {
        0.0
    };
    let (sin, cos) = angle.sin_cos();
    (
        width * cos.abs() + height * sin.abs(),
        width * sin.abs() + height * cos.abs(),
    )
}

/// The cut area's share of the full vinyl width. A narrow cut area on a wide
/// roll must not be stretched across the stock.
fn cut_area_fraction(media_width_mm: f32, full_width_mm: f32) -> f32 {
    if !full_width_mm.is_finite() || full_width_mm <= 0.0 {
        return 1.0;
    }
    (media_width_mm / full_width_mm).clamp(0.0, 1.0)
}

/// Draws the document heading and a large vinyl preview of the selected cut.
/// Whether a status line reports a failure rather than routine progress, so
/// the header can draw it in the error colour instead of muted grey.
fn status_is_error(status: &str) -> bool {
    status.contains(" failed:") || status.starts_with("Could not")
}

/// Maps document pixels to the placed millimetres the canvas draws. The
/// placement mirrors `artwork_fills`: scale, mirror, copies, and the flip from
/// document y-down to vinyl y-up. A tiled job maps the current sheet when it
/// has one copy. Rotated, nested, calibrated and tiled multi-copy jobs have no
/// one-to-one sheet mapping, so they return none and keep selection in the
/// Layers panel.
#[derive(Clone, Copy)]
struct Placement {
    min_x: f32,
    max_y: f32,
    mm_per_px_x: f32,
    mm_per_px_y: f32,
    mirror_sum: f32,
    copies_x: u32,
    copies_y: u32,
    gap_mm: f32,
    origin_x_mm: f32,
    origin_y_mm: f32,
    copy_width_mm: f32,
    copy_height_mm: f32,
    mirror_horizontal: bool,
    /// Offset from the full job's millimetres to the current tiled sheet's
    /// local millimetres. Zero for an untiled job.
    sheet_shift_x_mm: f32,
    sheet_shift_y_mm: f32,
}

/// Maps document pixels to the millimetres shown in the canvas. An oversized
/// job is split into sheets, so the visible millimetres are the current
/// sheet's local coordinates rather than the full job's.
fn canvas_placement(doc: &CanvasDoc, cut: &CutBearState) -> Option<Placement> {
    if let Some(tiling) = cut.tiling.as_ref() {
        let art = cut_bounds(&tiling.preview_polylines);
        tiling.sheets.get(cut.sheet_index).and_then(|sheet| {
            let step_x = (sheet.width_mm - tiling.overlap_mm).max(0.0);
            let step_y = (sheet.height_mm - tiling.overlap_mm).max(0.0);
            let shift = [
                sheet.column.saturating_sub(1) as f32 * step_x - cut.layout.origin_x_mm,
                sheet.row.saturating_sub(1) as f32 * step_y - cut.layout.origin_y_mm,
            ];
            art.and_then(|art| Placement::new(doc, cut.layout, art, Some(shift)))
        })
    } else {
        cut.preview
            .as_ref()
            .and_then(|plan| cut_bounds(&plan.preview_polylines))
            .and_then(|bounds| Placement::new(doc, cut.layout, bounds, None))
    }
}

impl Placement {
    fn new(
        doc: &CanvasDoc,
        layout: CutLayout,
        art: [f32; 4],
        sheet_shift: Option<[f32; 2]>,
    ) -> Option<Self> {
        if layout.nest_copies
            || !layout.calibration.is_identity()
            || (layout.rotation_degrees.is_finite()
                && layout.rotation_degrees.rem_euclid(360.0) > 1.0e-3)
        {
            return None;
        }
        let scale_x = layout.scale_percent / 100.0;
        let scale_y = layout.scale_y();
        if !scale_x.is_finite()
            || !scale_y.is_finite()
            || scale_x <= 0.0
            || scale_y <= 0.0
            || !doc.dpi.is_finite()
            || doc.dpi <= 0.0
        {
            return None;
        }
        let [min_x, _, max_x, max_y] = art;
        let mm_per_px_x = 25.4 / doc.dpi * scale_x;
        let mm_per_px_y = 25.4 / doc.dpi * scale_y;
        let copy_width_mm = (max_x - min_x) * mm_per_px_x;
        let copy_height_mm = (max_y - art[1]) * mm_per_px_y;
        if !copy_width_mm.is_finite() || !copy_height_mm.is_finite() {
            return None;
        }
        if sheet_shift.is_some() && (layout.copies_x > 1 || layout.copies_y > 1) {
            return None;
        }
        let sheet_shift = sheet_shift.unwrap_or([0.0, 0.0]);
        Some(Self {
            min_x,
            max_y,
            mm_per_px_x,
            mm_per_px_y,
            mirror_sum: min_x + max_x,
            copies_x: layout.copies_x.max(1),
            copies_y: layout.copies_y.max(1),
            gap_mm: layout.gap_mm.max(0.0),
            origin_x_mm: layout.origin_x_mm,
            origin_y_mm: layout.origin_y_mm,
            copy_width_mm,
            copy_height_mm,
            mirror_horizontal: layout.mirror_horizontal,
            sheet_shift_x_mm: sheet_shift[0],
            sheet_shift_y_mm: sheet_shift[1],
        })
    }

    /// Document point to placed millimetres for one copy.
    fn forward(self, point: [f32; 2], copy_x: u32, copy_y: u32) -> [f32; 2] {
        let x = if self.mirror_horizontal {
            self.mirror_sum - point[0]
        } else {
            point[0]
        };
        [
            self.origin_x_mm
                + copy_x as f32 * (self.copy_width_mm + self.gap_mm)
                + (x - self.min_x) * self.mm_per_px_x
                - self.sheet_shift_x_mm,
            self.origin_y_mm
                + copy_y as f32 * (self.copy_height_mm + self.gap_mm)
                + (self.max_y - point[1]) * self.mm_per_px_y
                - self.sheet_shift_y_mm,
        ]
    }

    /// Placed millimetres back to a document point for one copy.
    fn inverse(self, point: [f32; 2], copy_x: u32, copy_y: u32) -> [f32; 2] {
        let point = [
            point[0] + self.sheet_shift_x_mm,
            point[1] + self.sheet_shift_y_mm,
        ];
        let x = self.min_x
            + (point[0] - self.origin_x_mm - copy_x as f32 * (self.copy_width_mm + self.gap_mm))
                / self.mm_per_px_x;
        [
            if self.mirror_horizontal {
                self.mirror_sum - x
            } else {
                x
            },
            self.max_y
                - (point[1]
                    - self.origin_y_mm
                    - copy_y as f32 * (self.copy_height_mm + self.gap_mm))
                    / self.mm_per_px_y,
        ]
    }
}

/// Renders cut polylines as an editable SVG. Coordinates stay in millimetres,
/// and the Y axis is flipped because cutter geometry is bottom-up while SVG
/// drawing is top-down.
fn job_to_svg(job: &CutJob) -> Result<String, String> {
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for point in job.polylines.iter().flat_map(|polyline| &polyline.points) {
        if !point.x.is_finite() || !point.y.is_finite() {
            return Err("the cut geometry has a non-finite point".to_string());
        }
        min_x = min_x.min(point.x);
        min_y = min_y.min(point.y);
        max_x = max_x.max(point.x);
        max_y = max_y.max(point.y);
    }
    if job.polylines.is_empty() || !min_x.is_finite() {
        return Err("the cut job has no paths to save".to_string());
    }
    let margin = 1.0_f32;
    let width = (max_x - min_x + margin * 2.0).max(0.1);
    let height = (max_y - min_y + margin * 2.0).max(0.1);
    let mut svg = String::new();
    svg.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    svg.push_str(&format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width:.3}mm\" height=\"{height:.3}mm\" viewBox=\"{:.3} {:.3} {width:.3} {height:.3}\" data-units=\"mm\">\n",
        min_x - margin,
        min_y - margin
    ));
    svg.push_str("  <g fill=\"none\" stroke=\"#111111\" stroke-width=\"0.15\" stroke-linecap=\"round\" stroke-linejoin=\"round\">\n");
    svg.push_str(&format!(
        "    <g transform=\"translate(0 {:.4}) scale(1 -1)\">\n",
        min_y + max_y
    ));
    for polyline in &job.polylines {
        if polyline.points.len() < 2 {
            continue;
        }
        let mut d = String::new();
        for (index, point) in polyline.points.iter().enumerate() {
            if index == 0 {
                d.push_str(&format!("M {:.4} {:.4}", point.x, point.y));
            } else {
                d.push_str(&format!(" L {:.4} {:.4}", point.x, point.y));
            }
        }
        if polyline.closed {
            d.push_str(" Z");
        }
        svg.push_str(&format!("      <path d=\"{d}\" />\n"));
    }
    svg.push_str("    </g>\n  </g>\n</svg>\n");
    Ok(svg)
}

#[derive(Default)]
struct CanvasOutcome {
    picked: Option<LayerId>,
    type_at: Option<[f32; 2]>,
    /// A text box dragged out on the canvas: its top-left corner and its size
    /// in document pixels.
    type_box: Option<([f32; 2], [f32; 2])>,
    changed: bool,
    notice: Option<String>,
}

fn paint_document(
    ui: &mut egui::Ui,
    doc: &mut CanvasDoc,
    cut: &mut CutBearState,
    status: &mut Option<String>,
    canvas_tools: &mut CanvasToolState,
    color: ColorRgba8,
) -> CanvasOutcome {
    ui.add_space(8.0);

    // The sheet is the placement the preview was built with, so a colour
    // preview shows that colour's own cut area rather than the whole layout's.
    let area = cut.preview_layout();
    let (sheet_width, sheet_height, paths) = if let Some(tiling) = cut.tiling.as_ref() {
        if let Some(sheet) = tiling.sheets.get(cut.sheet_index) {
            (
                sheet.width_mm,
                sheet.height_mm,
                Some(sheet.job.polylines.as_slice()),
            )
        } else {
            (area.media_width_mm, area.media_height_mm, None)
        }
    } else {
        (
            area.media_width_mm,
            area.media_height_mm,
            cut.preview
                .as_ref()
                .map(|plan| plan.job.polylines.as_slice()),
        )
    };

    if let Some(error) = &cut.preview_error {
        ui.label(RichText::new(error).color(ERROR));
    }
    // A document larger than the loaded sheet is tiled, which the Design view
    // otherwise shows as one unexplained sheet: say so and offer the one-click
    // way back to a single piece.
    let mut fit_to_sheet = false;
    if let Some(sheets) = cut
        .tiling
        .as_ref()
        .map(|tiling| tiling.sheets.len())
        .filter(|sheets| *sheets > 1)
    {
        let shown = cut.sheet_index.min(sheets - 1) + 1;
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(format!(
                    "Larger than the sheet, so it is tiled: showing sheet {shown} of {sheets}."
                ))
                .color(Color32::from_rgb(225, 160, 80)),
            );
            if ui
                .button("Fit to sheet")
                .on_hover_text("Scale the artwork down so the whole job cuts as one piece")
                .clicked()
            {
                fit_to_sheet = true;
            }
        });
    }

    // The view follows the job, not the whole sheet: a small design on a big
    // vinyl would otherwise be a speck in empty space.
    let art_bounds = paths.and_then(cut_bounds);
    let view = content_view(art_bounds, sheet_width, sheet_height);
    let view_width = (view[2] - view[0]).max(1.0);
    let view_height = (view[3] - view[1]).max(1.0);
    let placement = canvas_placement(doc, cut);

    let available = ui.available_size();
    let (outer, canvas) = ui.allocate_exact_size(available, Sense::click_and_drag());
    let plot = egui::Rect::from_min_max(outer.min + vec2(RULER_WIDTH, RULER_HEIGHT), outer.max);
    let sheet_rect = fit_rect(plot.shrink2(vec2(24.0, 20.0)), view_width, view_height);
    let tool = canvas_tools.tool;
    let clicked = canvas.clicked();
    if clicked
        && tool == CanvasTool::Select
        && placement.is_none()
        && paths.is_some_and(|paths| !paths.is_empty())
    {
        *status =
            Some("Canvas picking is off for this layout; choose the object in Layers".to_string());
    }
    let pointer_on_sheet = canvas
        .interact_pointer_pos()
        .filter(|pos| sheet_rect.contains(*pos));
    let document_point = pointer_on_sheet.map(|pos| {
        [
            view[0] + (pos.x - sheet_rect.min.x) / sheet_rect.width().max(1.0) * view_width,
            view[1] + (sheet_rect.max.y - pos.y) / sheet_rect.height().max(1.0) * view_height,
        ]
    });
    let picked = if tool == CanvasTool::Select {
        placement.and_then(|placement| {
            clicked
                .then_some(document_point)
                .flatten()
                .and_then(|point| pick_object(doc, point, placement))
        })
    } else {
        None
    };
    draw_rulers(ui, outer, sheet_rect, view, cut.units);
    let painter = ui.painter_at(sheet_rect.expand(12.0));
    painter.rect_filled(
        sheet_rect.expand(2.0),
        CornerRadius::same(2),
        Color32::from_rgb(215, 214, 208),
    );
    painter.rect_stroke(
        sheet_rect,
        CornerRadius::same(2),
        Stroke::new(1.0, Color32::from_rgb(80, 80, 76)),
        egui::StrokeKind::Inside,
    );

    let project = |x: f32, y: f32| {
        pos2(
            sheet_rect.min.x + sheet_rect.width() * ((x - view[0]) / view_width),
            sheet_rect.max.y - sheet_rect.height() * ((y - view[1]) / view_height),
        )
    };

    // The artwork itself, in its paint colours, so the colours being cut are
    // visible instead of only their outlines. It shares the preview's units so
    // the fill sits exactly under the blade lines.
    for fill in preview_fills(doc, cut) {
        let color = Color32::from_rgba_unmultiplied(fill.color.r, fill.color.g, fill.color.b, 150);
        for polygon in &fill.polygons {
            let points: Vec<[f32; 2]> = polygon
                .iter()
                .map(|[x, y]| {
                    let point = project(*x, *y);
                    [point.x, point.y]
                })
                .collect();
            if let Some(mesh) = fill_mesh(&points, color) {
                painter.add(egui::Shape::mesh(mesh));
            }
        }
    }

    let step = if view_width.max(view_height) <= 700.0 {
        10.0
    } else {
        50.0
    };
    let grid = Stroke::new(0.5, Color32::from_rgb(190, 189, 182));
    let mut x = (view[0] / step).ceil() * step;
    while x < view[2] {
        let screen_x = project(x, 0.0).x;
        painter.line_segment(
            [
                pos2(screen_x, sheet_rect.min.y),
                pos2(screen_x, sheet_rect.max.y),
            ],
            grid,
        );
        x += step;
    }
    let mut y = (view[1] / step).ceil() * step;
    while y < view[3] {
        let screen_y = project(0.0, y).y;
        painter.line_segment(
            [
                pos2(sheet_rect.min.x, screen_y),
                pos2(sheet_rect.max.x, screen_y),
            ],
            grid,
        );
        y += step;
    }

    if let Some(polylines) = paths {
        let project_point = |point: &Point| project(point.x, point.y);
        let simulating = cut.simulating || cut.simulation_mm > 0.0;
        let base_stroke = if simulating {
            Stroke::new(1.3, Color32::from_rgb(165, 162, 150))
        } else {
            Stroke::new(1.6, Color32::from_rgb(30, 30, 28))
        };
        for polyline in polylines {
            let points: Vec<egui::Pos2> =
                display_points(polyline).iter().map(project_point).collect();
            if points.len() >= 2 {
                painter.add(egui::Shape::line(points, base_stroke));
            }
        }

        if simulating {
            let cutter = Color32::from_rgb(232, 146, 74);
            let done_stroke = Stroke::new(2.0, cutter);
            let mut remaining = cut.simulation_mm.max(0.0);
            for polyline in polylines {
                let (prefix, head) = polyline_prefix(polyline, remaining);
                if prefix.len() >= 2 {
                    let points: Vec<egui::Pos2> = prefix.iter().map(project_point).collect();
                    painter.add(egui::Shape::line(points, done_stroke));
                }
                if let Some(head) = head {
                    painter.circle_filled(project_point(&head), 4.0, cutter);
                }
                remaining -= polyline_length(polyline);
            }
        }

        if cut.show_cut_order {
            let travel = Stroke::new(1.0, Color32::from_rgb(90, 160, 225));
            let badge = Color32::from_rgb(70, 140, 210);
            let mut previous_end = None;
            for (index, polyline) in polylines.iter().enumerate() {
                let Some(first) = polyline.points.first() else {
                    continue;
                };
                let start = project_point(first);
                if let Some(previous) = previous_end {
                    painter.line_segment([previous, start], travel);
                }
                previous_end = if polyline.closed {
                    Some(start)
                } else {
                    polyline.points.last().map(project_point)
                };
                if index < 200 {
                    painter.circle_filled(start, 7.0, badge);
                    painter.text(
                        start,
                        Align2::CENTER_CENTER,
                        (index + 1).to_string(),
                        FontId::proportional(11.0),
                        Color32::WHITE,
                    );
                }
            }
        }
    }

    if let Some(placement) = placement
        && let Some(bounds) = object_bounds(doc, doc.active_layer_id)
        && doc
            .layer(doc.active_layer_id)
            .is_some_and(|layer| layer.visible)
    {
        for copy_y in 0..placement.copies_y {
            for copy_x in 0..placement.copies_x {
                let a = placement.forward([bounds[0], bounds[1]], copy_x, copy_y);
                let b = placement.forward([bounds[2], bounds[3]], copy_x, copy_y);
                let rect = egui::Rect::from_two_pos(project(a[0], a[1]), project(b[0], b[1]));
                painter.rect_stroke(
                    rect,
                    CornerRadius::same(1),
                    Stroke::new(1.3, look::accent(ui)),
                    egui::StrokeKind::Outside,
                );
            }
        }
    }

    let units = cut.units;
    let labels = ui.painter();
    let footer = format!(
        "Stock {} wide  -  sheet {}",
        units.format_length(cut.vinyl.full_width_mm),
        units.format_pair(sheet_width, sheet_height)
    );
    let footer_width = labels
        .layout_no_wrap(footer.clone(), FontId::proportional(13.0), look::muted(ui))
        .size()
        .x;
    let footer_size = if footer_width > sheet_rect.width() {
        11.0
    } else {
        13.0
    };
    labels.text(
        pos2(sheet_rect.min.x, sheet_rect.max.y + 6.0),
        Align2::LEFT_TOP,
        footer,
        FontId::proportional(footer_size),
        look::muted(ui),
    );

    let mut outcome = CanvasOutcome {
        picked,
        ..CanvasOutcome::default()
    };
    match tool {
        CanvasTool::Select => {}
        CanvasTool::Type => {
            if canvas.drag_started_by(egui::PointerButton::Primary) {
                canvas_tools.shape_start = document_point;
            }
            // The box being dragged out is previewed as the rectangle it will
            // become, so the width and height are visible before the release.
            if canvas.dragged_by(egui::PointerButton::Primary)
                && let (Some(start), Some(end)) = (canvas_tools.shape_start, document_point)
            {
                let preview =
                    egui::Rect::from_two_pos(project(start[0], start[1]), project(end[0], end[1]));
                painter.rect_stroke(
                    preview,
                    CornerRadius::ZERO,
                    Stroke::new(1.3, look::accent(ui)),
                    egui::StrokeKind::Inside,
                );
            }
            if canvas.drag_stopped_by(egui::PointerButton::Primary) {
                if let (Some(start), Some(end)) = (canvas_tools.shape_start.take(), document_point)
                {
                    let (width, height) = (end[0] - start[0], end[1] - start[1]);
                    if width.abs() >= 6.0 && height.abs() >= 6.0 {
                        // A real drag draws a text box; anything smaller is a
                        // click that misplaced the pointer.
                        outcome.type_box = Some((
                            [start[0].min(end[0]), start[1].min(end[1])],
                            [width.abs(), height.abs()],
                        ));
                    } else {
                        outcome.type_at = Some(start);
                    }
                }
            } else if clicked {
                outcome.type_at = document_point;
            }
        }
        CanvasTool::Rectangle | CanvasTool::Ellipse => {
            if canvas.drag_started_by(egui::PointerButton::Primary) {
                canvas_tools.shape_start = document_point;
            }
            if let (Some(start), Some(end)) = (canvas_tools.shape_start, document_point) {
                let preview =
                    egui::Rect::from_two_pos(project(start[0], start[1]), project(end[0], end[1]));
                painter.rect_stroke(
                    preview,
                    CornerRadius::ZERO,
                    Stroke::new(1.3, look::accent(ui)),
                    egui::StrokeKind::Inside,
                );
            }
            if canvas.drag_stopped_by(egui::PointerButton::Primary) {
                if let (Some(start), Some(end)) = (canvas_tools.shape_start, document_point) {
                    match add_shape_layer(doc, start, end, tool == CanvasTool::Ellipse, color) {
                        Ok(id) => {
                            outcome.picked = Some(id);
                            outcome.changed = true;
                            outcome.notice = Some(format!(
                                "Added a {}",
                                if tool == CanvasTool::Ellipse {
                                    "ellipse"
                                } else {
                                    "rectangle"
                                }
                            ));
                        }
                        Err(notice) => outcome.notice = Some(notice),
                    }
                }
                canvas_tools.shape_start = None;
            }
        }
        CanvasTool::Pen => {
            if canvas.double_clicked_by(egui::PointerButton::Primary) {
                if canvas_tools.pen_points.len() >= 2 {
                    let points = std::mem::take(&mut canvas_tools.pen_points);
                    match add_pen_layer(doc, &points, false, color) {
                        Ok(id) => {
                            outcome.picked = Some(id);
                            outcome.changed = true;
                            outcome.notice = Some("Added the pen path".to_string());
                        }
                        Err(notice) => outcome.notice = Some(notice),
                    }
                }
            } else if clicked && let Some(point) = document_point {
                let closes = canvas_tools.pen_points.len() >= 3
                    && canvas_tools.pen_points.first().is_some_and(|first| {
                        project(first[0], first[1]).distance(project(point[0], point[1])) <= 9.0
                    });
                if closes {
                    let points = std::mem::take(&mut canvas_tools.pen_points);
                    match add_pen_layer(doc, &points, true, color) {
                        Ok(id) => {
                            outcome.picked = Some(id);
                            outcome.changed = true;
                            outcome.notice = Some("Closed the pen path".to_string());
                        }
                        Err(notice) => outcome.notice = Some(notice),
                    }
                } else {
                    canvas_tools.pen_points.push(point);
                }
            }
            if !canvas_tools.pen_points.is_empty() {
                let mut preview: Vec<egui::Pos2> = canvas_tools
                    .pen_points
                    .iter()
                    .map(|point| project(point[0], point[1]))
                    .collect();
                if let Some(point) = document_point {
                    preview.push(project(point[0], point[1]));
                }
                if preview.len() >= 2 {
                    painter.add(egui::Shape::line(
                        preview.clone(),
                        Stroke::new(1.3, look::accent(ui)),
                    ));
                }
                for point in preview {
                    painter.circle_filled(point, 2.6, look::accent(ui));
                }
            }
        }
    }

    // The button above only sets a flag: the sheet geometry borrows `cut` for
    // the whole paint, so the fit is applied once that borrow has ended.
    if fit_to_sheet {
        let fitted = cut.fit_to_media(doc);
        *status = Some(if fitted {
            "Fitted the artwork to the loaded vinyl".to_string()
        } else {
            "The artwork already fills the loaded vinyl".to_string()
        });
        cut.layout_changed();
        cut.ensure_preview(doc);
    }

    outcome
}

/// Largest texture edge the image workspace uploads. A phone photo is often
/// wider than the screen, and downsampling once is far cheaper than asking the
/// GPU for a texture it may not accept.
// A full-resolution texture keeps 100% an actual pixel view for ordinary
// camera and scan sizes. Only very large images are sampled, and then by an
// integer step so every texel still lands on a source pixel.
const IMAGE_PREVIEW_MAX_DIMENSION: u32 = 8192;
const IMAGE_PREVIEW_MAX_PIXELS: u64 = 24_000_000;
/// A brush stroke changes pixels every frame, so a very large photo is decoded
/// through a smaller live proxy and settled at native size on release. Four
/// megapixels keeps the stroke responsive without visibly pixelating ordinary
/// artwork.
const PAINT_PREVIEW_MAX_PIXELS: u64 = 4_000_000;
const MIN_IMAGE_ZOOM: f32 = 0.001;
const MAX_IMAGE_ZOOM: f32 = 32.0;

fn image_source_pos(
    pointer: egui::Pos2,
    image_rect: egui::Rect,
    bounds: PixelRect,
    scale: f32,
) -> [f32; 2] {
    let max_x = (bounds.x + bounds.w as i32) as f32;
    let max_y = (bounds.y + bounds.h as i32) as f32;
    [
        (bounds.x as f32 + (pointer.x - image_rect.min.x) / scale).clamp(bounds.x as f32, max_x),
        (bounds.y as f32 + (pointer.y - image_rect.min.y) / scale).clamp(bounds.y as f32, max_y),
    ]
}

/// The screen rectangle a sub-rect of the sheet occupies under the image
/// viewport transform. Used to place a live preview over the pixels it replaces
/// without losing the stable full-sheet mapping around it.
fn image_sub_rect(
    sub: PixelRect,
    sheet: PixelRect,
    image_rect: egui::Rect,
    scale: f32,
) -> egui::Rect {
    egui::Rect::from_min_max(
        image_rect.min
            + vec2(
                (sub.x - sheet.x) as f32 * scale,
                (sub.y - sheet.y) as f32 * scale,
            ),
        image_rect.min
            + vec2(
                (sub.x - sheet.x + sub.w as i32) as f32 * scale,
                (sub.y - sheet.y + sub.h as i32) as f32 * scale,
            ),
    )
}

fn image_screen_pos(
    point: [f32; 2],
    image_rect: egui::Rect,
    bounds: PixelRect,
    scale: f32,
) -> egui::Pos2 {
    pos2(
        image_rect.min.x + (point[0] - bounds.x as f32) * scale,
        image_rect.min.y + (point[1] - bounds.y as f32) * scale,
    )
}

/// Starts a brush or eraser stroke on the active raster. Returns `None` when
/// the tool is not a stroke tool, the point is off the sheet, or a pixel
/// selection excludes the point (so an accidental click outside a marquee does
/// not leave an empty undo step).
fn begin_image_stroke(
    doc: &mut CanvasDoc,
    point: (f32, f32),
    paint: &ImagePaintContext,
) -> Option<StrokeSession> {
    if !paint.tool.paints() {
        return None;
    }
    let x = point.0.floor() as i32;
    let y = point.1.floor() as i32;
    if x < 0 || y < 0 || x >= doc.width as i32 || y >= doc.height as i32 {
        return None;
    }
    if !doc.selection.is_empty() && doc.selection.sample(x, y) == 0 {
        return None;
    }
    let mode = if paint.tool == ImageTool::Brush {
        StrokeMode::Brush(paint.color)
    } else {
        StrokeMode::Eraser(EraserMode::Brush)
    };
    StrokeSession::begin(doc, point, mode, paint.brush.sanitized())
}

/// Fills the area under the pointer using the visible artwork as the boundary
/// and writes the result into the active raster layer.
///
/// The engine's bucket works on the active layer alone, so on line art in a
/// separate layer it floods the whole transparent surface. This reads the
/// composited image instead: the pixel under the pointer is the seed, pixels
/// whose colour differs from it beyond `fill_tolerance` are the boundary, and
/// the fill spreads only over matching pixels. `smart_gap` closes hairline
/// breaks in the outlines first, so a fill does not leak through a gap.
fn smart_fill_at(
    doc: &mut CanvasDoc,
    id: LayerId,
    point: (f32, f32),
    paint: &ImagePaintContext,
) -> Result<usize, String> {
    if !doc
        .layer(id)
        .is_some_and(|layer| matches!(layer.kind, LayerKind::Raster(_)))
    {
        return Err("Select an image layer for the fill to land in".to_string());
    }
    let x0 = point.0.floor() as i32;
    let y0 = point.1.floor() as i32;
    let selection_empty = doc.selection.is_empty();
    if !selection_empty && doc.selection.sample(x0, y0) == 0 {
        return Err("The click is outside the pixel selection".to_string());
    }
    let bounds = if selection_empty {
        PixelRect::new(0, 0, doc.width, doc.height)
    } else {
        doc.selection.bounds()
    };
    let image = raster_preview_image_with_limit(doc, id, bounds, IMAGE_PREVIEW_MAX_PIXELS)
        .ok_or_else(|| "The visible artwork could not be read".to_string())?;
    let (width, height) = (bounds.w as usize, bounds.h as usize);
    if width == 0 || height == 0 || image.resolution() != [width, height] {
        return Err("The visible artwork is too large for a smart fill at this size".to_string());
    }
    let pixels = image.pixels();
    let sx = x0 - bounds.x;
    let sy = y0 - bounds.y;
    if sx < 0 || sy < 0 || sx >= bounds.w as i32 || sy >= bounds.h as i32 {
        return Err("The click is outside the artwork".to_string());
    }
    let seed = pixels[sy as usize * width + sx as usize];
    let tolerance = i32::from(paint.fill_tolerance);
    let mut barrier: Vec<bool> = pixels
        .iter()
        .map(|color| {
            let diff = |a: u8, b: u8| (i32::from(a) - i32::from(b)).abs();
            diff(color.r(), seed.r())
                .max(diff(color.g(), seed.g()))
                .max(diff(color.b(), seed.b()))
                .max(diff(color.a(), seed.a()))
                > tolerance
        })
        .collect();
    if paint.smart_gap > 0 {
        // Closing the boundary before the flood is what turns a hairline break
        // in a drawing into a wall: dilate to swallow the gap, erode back so
        // the outlines keep their width.
        let radius = (paint.smart_gap as usize).div_ceil(2).max(1);
        let dilated = spread_mask(&barrier, width, height, radius, true);
        barrier = spread_mask(&dilated, width, height, radius, false);
    }
    let index = sy as usize * width + sx as usize;
    if barrier[index] {
        return Err("That pixel is part of an outline; click inside an enclosed area".to_string());
    }

    let before_layers = doc.layers.clone();
    let before_active = doc.active_layer_id;
    let before_target = doc.paint_target;

    let mut filled = vec![false; width * height];
    let mut stack = vec![index];
    filled[index] = true;
    while let Some(at) = stack.pop() {
        let (x, y) = ((at % width) as i32, (at / width) as i32);
        for (nx, ny) in [(x - 1, y), (x + 1, y), (x, y - 1), (x, y + 1)] {
            if nx < 0 || ny < 0 || nx >= width as i32 || ny >= height as i32 {
                continue;
            }
            let next = ny as usize * width + nx as usize;
            if filled[next] || barrier[next] {
                continue;
            }
            if !selection_empty && doc.selection.sample(bounds.x + nx, bounds.y + ny) == 0 {
                continue;
            }
            filled[next] = true;
            stack.push(next);
        }
    }

    let source = paint.color;
    let opacity = paint.fill_opacity.clamp(0.0, 1.0);
    let mut changed = 0usize;
    let mut dirty: Option<(i32, i32, i32, i32)> = None;
    if let Some(raster) = doc.layer_mut(id).and_then(|layer| layer.as_raster_mut()) {
        for (at, seen) in filled.iter().enumerate() {
            if !seen {
                continue;
            }
            let x = bounds.x + (at % width) as i32;
            let y = bounds.y + (at / width) as i32;
            let existing = raster.tiles.get_pixel(x, y);
            let blended = fill_over(source, opacity, existing);
            if blended == existing {
                continue;
            }
            raster.tiles.set_pixel(x, y, blended);
            changed += 1;
            dirty = Some(match dirty {
                Some((min_x, min_y, max_x, max_y)) => {
                    (min_x.min(x), min_y.min(y), max_x.max(x), max_y.max(y))
                }
                None => (x, y, x, y),
            });
        }
    }
    let Some((min_x, min_y, max_x, max_y)) = dirty else {
        return Ok(0);
    };

    let rect = PixelRect::new(
        min_x,
        min_y,
        (max_x - min_x + 1) as u32,
        (max_y - min_y + 1) as u32,
    );
    doc.dirty.mark_rect(rect);
    doc.history.push(HistoryEntry {
        label: "Smart fill".to_string(),
        action: HistoryAction::TreeSnapshot {
            before_layers,
            before_active,
            before_target,
            after_layers: doc.layers.clone(),
            after_active: doc.active_layer_id,
            after_target: doc.paint_target,
        },
        dirty_rect: rect,
    });
    Ok(changed)
}

/// Grows (`dilate`) or shrinks (`erode`) a one-byte mask by a square radius,
/// horizontally then vertically. Used to close gaps in the fill boundary.
fn spread_mask(
    mask: &[bool],
    width: usize,
    height: usize,
    radius: usize,
    dilate: bool,
) -> Vec<bool> {
    let pass = |input: &[bool], across: usize, lines: usize, stride: usize| {
        let mut out = vec![false; input.len()];
        for line in 0..lines {
            for step in 0..across {
                let at = line * stride + step;
                let mut value = input[at];
                for offset in 1..=radius {
                    if step >= offset {
                        let other = input[line * stride + step - offset];
                        value = if dilate {
                            value || other
                        } else {
                            value && other
                        };
                    }
                    if step + offset < across {
                        let other = input[line * stride + step + offset];
                        value = if dilate {
                            value || other
                        } else {
                            value && other
                        };
                    }
                }
                out[at] = value;
            }
        }
        out
    };
    let horizontal = pass(mask, width, height, width);
    let mut vertical = vec![false; mask.len()];
    for x in 0..width {
        for y in 0..height {
            let at = y * width + x;
            let mut value = horizontal[at];
            for offset in 1..=radius {
                if y >= offset {
                    let other = horizontal[(y - offset) * width + x];
                    value = if dilate {
                        value || other
                    } else {
                        value && other
                    };
                }
                if y + offset < height {
                    let other = horizontal[(y + offset) * width + x];
                    value = if dilate {
                        value || other
                    } else {
                        value && other
                    };
                }
            }
            vertical[at] = value;
        }
    }
    vertical
}

/// Source-over compositing of a fill colour at `opacity` onto one pixel.
fn fill_over(source: ColorRgba8, opacity: f32, under: ColorRgba8) -> ColorRgba8 {
    let source_alpha = (f32::from(source.a) / 255.0) * opacity;
    if source_alpha <= 0.0 {
        return under;
    }
    let under_alpha = f32::from(under.a) / 255.0;
    let out_alpha = source_alpha + under_alpha * (1.0 - source_alpha);
    if out_alpha <= 0.0 {
        return ColorRgba8::TRANSPARENT;
    }
    let channel = |top: u8, bottom: u8| {
        (((f32::from(top) * source_alpha)
            + (f32::from(bottom) * under_alpha) * (1.0 - source_alpha))
            / out_alpha)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    ColorRgba8::from_rgba(
        channel(source.r, under.r),
        channel(source.g, under.g),
        channel(source.b, under.b),
        (out_alpha * 255.0).round().clamp(0.0, 255.0) as u8,
    )
}

/// Flood-fills the active raster at a document point with the chosen colour.
/// The engine clips the fill to the current pixel selection and records one
/// undo step itself.
fn fill_image_at(doc: &mut CanvasDoc, point: (f32, f32), paint: &ImagePaintContext) -> bool {
    let x = point.0.floor() as i32;
    let y = point.1.floor() as i32;
    doc.foreground = paint.color;
    apply_paint_bucket(
        doc,
        x,
        y,
        GradientSettings {
            bucket_tolerance: paint.fill_tolerance,
            bucket_contiguous: paint.fill_contiguous,
            opacity: paint.fill_opacity.clamp(0.0, 1.0),
            ..GradientSettings::default()
        },
    )
}

fn apply_image_marquee(
    doc: &mut CanvasDoc,
    start: [f32; 2],
    current: [f32; 2],
    op: SelectionOp,
    bounds: PixelRect,
) -> bool {
    let rect = marquee_pixel_rect(start, current, bounds);
    if rect.is_empty() {
        return false;
    }
    doc.apply_marquee(MarqueeMode::Rectangular, rect, op);
    true
}

fn marquee_pixel_rect(start: [f32; 2], current: [f32; 2], bounds: PixelRect) -> PixelRect {
    let left = start[0].min(current[0]).floor() as i32;
    let top = start[1].min(current[1]).floor() as i32;
    let right = start[0].max(current[0]).ceil() as i32;
    let bottom = start[1].max(current[1]).ceil() as i32;
    let x = left.max(bounds.x);
    let y = top.max(bounds.y);
    let right = right.min(bounds.x + bounds.w as i32);
    let bottom = bottom.min(bounds.y + bounds.h as i32);
    if right <= x || bottom <= y {
        PixelRect::EMPTY
    } else {
        PixelRect::new(x, y, (right - x) as u32, (bottom - y) as u32)
    }
}

fn clamp_image_pan(pan: egui::Vec2, image_size: egui::Vec2, area: egui::Rect) -> egui::Vec2 {
    let max_x = ((image_size.x + area.width()) * 0.5 - 40.0).max(0.0);
    let max_y = ((image_size.y + area.height()) * 0.5 - 40.0).max(0.0);
    vec2(pan.x.clamp(-max_x, max_x), pan.y.clamp(-max_y, max_y))
}

/// Draws the active image layer as pixels, rather than the cutter paths, while
/// the Image page is open. This is what makes an adjustment visible before the
/// image is traced.
/// Size of the ruler strips around the artwork canvas, in points.
const IMAGE_RULER_TOP: f32 = 20.0;
const IMAGE_RULER_LEFT: f32 = 34.0;
/// White vinyl, not pure white, so a white brush stroke and the paper can be
/// told apart at a glance.
const PAPER_COLOR: Color32 = Color32::from_rgb(250, 249, 245);
/// The cyan ImageBear uses for guides and the ruler cursor marks.
const IMAGE_GUIDE: Color32 = Color32::from_rgb(0, 216, 255);

/// The document preview and view state the artwork canvas draws. Bundled so
/// the renderer keeps one argument per concern instead of a long tail of
/// scalars that are easy to transpose.
struct ImageCanvasFrame<'a> {
    document_epoch: u64,
    content_bounds: Option<PixelRect>,
    preview: LiveImagePreview<'a>,
    units: CutUnits,
    view: &'a mut CanvasViewOptions,
}

fn paint_image_editor(
    ui: &mut egui::Ui,
    doc: &mut CanvasDoc,
    frame: ImageCanvasFrame<'_>,
    paint: ImagePaintContext,
    cache: &mut ImagePreview,
) -> ImageEditOutcome {
    let ImageCanvasFrame {
        document_epoch,
        content_bounds,
        preview,
        units,
        view: canvas_view,
    } = frame;
    let id = doc.active_layer_id;
    let Some(layer) = doc.layer(id) else {
        paint_image_message(ui, "No image layer is selected.");
        return ImageEditOutcome::default();
    };
    if !matches!(layer.kind, LayerKind::Raster(_)) {
        paint_image_message(ui, "Select an image layer to edit its pixels.");
        return ImageEditOutcome::default();
    }
    let (outer, response) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
    let painter = ui.painter_at(outer);
    painter.rect_filled(outer, 0, look::canvas_bg(ui));
    let name = short_layer_name(&layer.name);
    if preview.document.is_some() {
        let reduced = preview
            .bounds
            .zip(content_bounds)
            .is_some_and(|(preview, real)| preview != real);
        painter.text(
            pos2(outer.max.x - 12.0, outer.min.y + 10.0),
            Align2::RIGHT_TOP,
            if reduced {
                "LIVE PREVIEW · REDUCED"
            } else {
                "LIVE PREVIEW"
            },
            FontId::proportional(11.0),
            look::accent(ui),
        );
    }

    // The canvas is the whole sheet, not the tight non-transparent bounds of
    // the active layer. A stable document-space viewport lets a stroke paint
    // into transparent margins, keeps the view still across the first dab, and
    // stops erasing the edge from re-fitting the artwork on release.
    let bounds = PixelRect::new(0, 0, doc.width, doc.height);
    let preview_display_bounds = content_bounds.unwrap_or(bounds);
    // Like ImageBear, the canvas fills the workspace and the rulers overlay its
    // top and left edges; no title or hint strip pushes the sheet down.
    let panel = outer;
    let ruler_left = if canvas_view.rulers {
        IMAGE_RULER_LEFT
    } else {
        0.0
    };
    let ruler_top = if canvas_view.rulers {
        IMAGE_RULER_TOP
    } else {
        0.0
    };
    let area = egui::Rect::from_min_max(panel.min + vec2(ruler_left, ruler_top), panel.max);
    if area.width() <= 1.0 || area.height() <= 1.0 {
        return ImageEditOutcome::default();
    }
    let top_ruler = egui::Rect::from_min_max(panel.min, pos2(panel.max.x, area.min.y));
    let left_ruler = egui::Rect::from_min_max(panel.min, pos2(area.min.x, panel.max.y));
    if cache
        .key
        .as_ref()
        .is_some_and(|key| key.layer != id || key.document != document_epoch)
    {
        cache.finish_stroke(doc);
        cache.zoom = None;
        cache.pan = egui::Vec2::ZERO;
        cache.marquee = None;
    }
    if paint.tool != ImageTool::Select {
        cache.marquee = None;
    }
    // ImageBear fits with a 36 point pad, so the sheet reads as a sheet on the
    // table instead of touching the rulers.
    let fit_scale = ((area.width() - 36.0).max(32.0) / bounds.w.max(1) as f32)
        .min((area.height() - 36.0).max(32.0) / bounds.h.max(1) as f32)
        .clamp(MIN_IMAGE_ZOOM, MAX_IMAGE_ZOOM);
    // A View-menu, keyboard, or canvas-menu zoom is applied here, where the
    // current fit scale is known.
    if let Some(request) = cache.zoom_request.take() {
        match request {
            CanvasZoom::Fit => {
                cache.zoom = None;
                cache.pan = egui::Vec2::ZERO;
            }
            CanvasZoom::Actual => {
                cache.zoom = Some(1.0);
                cache.pan = egui::Vec2::ZERO;
            }
            CanvasZoom::In | CanvasZoom::Out => {
                let factor = if request == CanvasZoom::In { 1.25 } else { 0.8 };
                let base = cache.zoom.unwrap_or(fit_scale);
                cache.zoom = Some((base * factor).clamp(MIN_IMAGE_ZOOM, MAX_IMAGE_ZOOM));
            }
        }
        cache.marquee = None;
    }

    // The canvas menu carries the commands a sign editor expects on a
    // right-click, plus the view switches that used to live only in the View
    // menu.
    let menu_at = ui
        .ctx()
        .pointer_latest_pos()
        .unwrap_or_else(|| area.center());
    let mut menu_committed = false;
    let mut menu_tool_settings = None;
    response.context_menu(|ui| {
        ui.set_min_width(200.0);
        ui.label(
            RichText::new(format!("{} · {}", paint.tool.label(), name))
                .small()
                .color(look::muted(ui)),
        );
        ui.separator();
        if ui
            .add_enabled(
                doc.history.can_undo(),
                egui::Button::new("Undo").shortcut_text("Ctrl+Z"),
            )
            .clicked()
        {
            cache.finish_stroke(doc);
            if doc.undo() {
                menu_committed = true;
            }
            ui.close();
        }
        if ui
            .add_enabled(
                doc.history.can_redo(),
                egui::Button::new("Redo").shortcut_text("Ctrl+Shift+Z"),
            )
            .clicked()
        {
            cache.finish_stroke(doc);
            if doc.redo() {
                menu_committed = true;
            }
            ui.close();
        }
        ui.separator();
        if ui.button("Select all").clicked() {
            doc.select_all();
            menu_committed = true;
            ui.close();
        }
        if ui
            .add_enabled(!doc.selection.is_empty(), egui::Button::new("Deselect"))
            .clicked()
        {
            if doc.deselect() {
                menu_committed = true;
            }
            ui.close();
        }
        ui.separator();
        if ui.button("Fit on screen").clicked() {
            cache.zoom = None;
            cache.pan = egui::Vec2::ZERO;
            ui.close();
        }
        if ui.button("Actual pixels (100%)").clicked() {
            cache.zoom = Some(1.0);
            cache.pan = egui::Vec2::ZERO;
            ui.close();
        }
        if ui.button("Zoom in").clicked() {
            let base = cache.zoom.unwrap_or(fit_scale);
            cache.zoom = Some((base * 1.25).clamp(MIN_IMAGE_ZOOM, MAX_IMAGE_ZOOM));
            ui.close();
        }
        if ui.button("Zoom out").clicked() {
            let base = cache.zoom.unwrap_or(fit_scale);
            cache.zoom = Some((base * 0.8).clamp(MIN_IMAGE_ZOOM, MAX_IMAGE_ZOOM));
            ui.close();
        }
        ui.separator();
        ui.checkbox(&mut canvas_view.rulers, "Rulers");
        ui.checkbox(&mut canvas_view.grid, "Grid");
        ui.checkbox(&mut canvas_view.guides, "Guides");
        if ui
            .add_enabled(
                !doc.guides.is_empty(),
                egui::Button::new(format!("Clear guides ({})", doc.guides.len())),
            )
            .clicked()
        {
            doc.clear_guides();
            ui.close();
        }
        ui.checkbox(&mut canvas_view.white_paper, "White canvas");
        ui.separator();
        if ui.button("Tool settings...").clicked() {
            menu_tool_settings = Some(menu_at);
            ui.close();
        }
    });
    if let Some(at) = menu_tool_settings {
        cache.tool_settings_request = Some(at);
    }

    let pointer_over_canvas = ui
        .input(|input| input.pointer.hover_pos())
        .is_some_and(|pointer| area.contains(pointer));
    if response.hovered() && pointer_over_canvas {
        let (pinch, wheel) = ui.input(|input| {
            (
                input.zoom_delta(),
                input.smooth_scroll_delta.y + input.smooth_scroll_delta.x * 0.25,
            )
        });
        let factor = if (pinch - 1.0).abs() > 1.0e-3 {
            pinch
        } else {
            (wheel * 0.0025).exp()
        };
        if (factor - 1.0).abs() > 1.0e-4 {
            let pointer = ui
                .input(|input| input.pointer.hover_pos())
                .unwrap_or(area.center());
            zoom_image_at_pointer(cache, area, bounds, fit_scale, pointer, factor);
        }
    }
    let space_down = ui.input(|input| input.key_down(egui::Key::Space));
    let nav = cache.nav;
    // A press on a ruler belongs to the guide, not to the Hand tool.
    let over_ruler = ui
        .input(|input| input.pointer.interact_pos())
        .is_some_and(|pos| {
            canvas_view.rulers
                && ((pos.y < area.min.y && pos.x >= area.min.x)
                    || (pos.x < area.min.x && pos.y >= area.min.y))
        });
    let panning = cache.guide_drag.is_none()
        && !over_ruler
        && (response.dragged_by(egui::PointerButton::Middle)
            || (space_down && response.dragged_by(egui::PointerButton::Primary))
            || (nav == CanvasNav::Hand && response.dragged_by(egui::PointerButton::Primary)));
    if panning {
        cache.zoom.get_or_insert(fit_scale);
        cache.pan += response.drag_delta();
        cache.marquee = None;
    }
    if cache.zoom.is_none() {
        cache.pan = egui::Vec2::ZERO;
    }
    let scale = cache
        .zoom
        .unwrap_or(fit_scale)
        .clamp(MIN_IMAGE_ZOOM, MAX_IMAGE_ZOOM);
    let image_size = vec2(bounds.w as f32, bounds.h as f32) * scale;
    if cache.zoom.is_some() {
        cache.pan = clamp_image_pan(cache.pan, image_size, area);
    }
    let image_rect = egui::Rect::from_center_size(area.center() + cache.pan, image_size);
    let pointer = ui.input(|input| input.pointer.interact_pos());
    let primary_pressed = ui.input(|input| input.pointer.primary_pressed());
    let primary_released = ui.input(|input| input.pointer.primary_released());
    let primary_down = ui.input(|input| input.pointer.primary_down());
    let alt_held = ui.input(|input| input.modifiers.alt);

    // Rulers are not just a scale: dragging out of one drops a guide, exactly
    // as ImageBear does. Alt-drag an existing guide to move it, and drag it
    // back into the ruler to remove it.
    let mut guide_activity = false;
    if primary_pressed
        && !space_down
        && !panning
        && let Some(pos) = pointer
    {
        let doc_value = |axis: GuideAxis, pos: egui::Pos2| match axis {
            GuideAxis::Horizontal => ((pos.y - image_rect.min.y) / scale)
                .round()
                .clamp(0.0, bounds.h as f32),
            GuideAxis::Vertical => ((pos.x - image_rect.min.x) / scale)
                .round()
                .clamp(0.0, bounds.w as f32),
        };
        if canvas_view.rulers && pos.y < area.min.y && pos.x >= area.min.x {
            let id = doc.add_guide(GuideAxis::Horizontal, doc_value(GuideAxis::Horizontal, pos));
            cache.guide_drag = Some(GuideDrag {
                id,
                axis: GuideAxis::Horizontal,
            });
            canvas_view.guides = true;
            guide_activity = true;
        } else if canvas_view.rulers && pos.x < area.min.x && pos.y >= area.min.y {
            let id = doc.add_guide(GuideAxis::Vertical, doc_value(GuideAxis::Vertical, pos));
            cache.guide_drag = Some(GuideDrag {
                id,
                axis: GuideAxis::Vertical,
            });
            canvas_view.guides = true;
            guide_activity = true;
        } else if alt_held
            && canvas_view.guides
            && area.contains(pos)
            && let Some(drag) = guide_near(doc, pos, image_rect, scale)
        {
            cache.guide_drag = Some(drag);
            guide_activity = true;
        }
    }
    if let Some(drag) = cache.guide_drag {
        guide_activity = true;
        if primary_down && let Some(pos) = pointer {
            let value = match drag.axis {
                GuideAxis::Horizontal => (pos.y - image_rect.min.y) / scale,
                GuideAxis::Vertical => (pos.x - image_rect.min.x) / scale,
            };
            doc.move_guide(drag.id, value);
        }
        if primary_released {
            let removed = pointer.is_some_and(|pos| match drag.axis {
                GuideAxis::Horizontal => pos.y < area.min.y,
                GuideAxis::Vertical => pos.x < area.min.x,
            });
            if removed {
                doc.remove_guide(drag.id);
            }
            cache.guide_drag = None;
        }
    }

    let area_painter = ui.painter_at(area);
    if canvas_view.white_paper {
        // A sign sheet is white vinyl, so the artwork sits on paper rather than
        // on a transparency checkerboard. The shadow lifts the sheet off the
        // dark workspace the way a real sheet does on the table.
        area_painter.rect_filled(
            image_rect.translate(vec2(3.0, 4.0)),
            CornerRadius::same(2),
            Color32::from_black_alpha(90),
        );
        area_painter.rect_filled(image_rect, CornerRadius::same(1), PAPER_COLOR);
    } else {
        paint_checkerboard(&area_painter, image_rect, area);
    }

    // Keep the bytes moving under the cursor, not the blank window around it.
    if let Some(drag) = cache.guide_drag {
        ui.ctx().set_cursor_icon(match drag.axis {
            GuideAxis::Horizontal => egui::CursorIcon::ResizeVertical,
            GuideAxis::Vertical => egui::CursorIcon::ResizeHorizontal,
        });
    } else if response.hovered()
        && canvas_view.rulers
        && pointer.is_some_and(|pos| top_ruler.contains(pos) && pos.x >= area.min.x)
    {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
    } else if response.hovered()
        && canvas_view.rulers
        && pointer.is_some_and(|pos| left_ruler.contains(pos) && pos.y >= area.min.y)
    {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
    } else if response.hovered()
        && alt_held
        && canvas_view.guides
        && pointer.is_some_and(|pos| {
            area.contains(pos) && guide_near(doc, pos, image_rect, scale).is_some()
        })
    {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
    } else if response.hovered() && nav == CanvasNav::Hand {
        ui.ctx().set_cursor_icon(if panning {
            egui::CursorIcon::Grabbing
        } else {
            egui::CursorIcon::Grab
        });
    } else if response.hovered() && panning {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
    } else if response.hovered() && space_down {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
    } else if response.hovered() && nav == CanvasNav::Zoom {
        ui.ctx()
            .set_cursor_icon(if ui.input(|input| input.modifiers.alt) {
                egui::CursorIcon::ZoomOut
            } else {
                egui::CursorIcon::ZoomIn
            });
    } else if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
    }

    // The zoom tool: a click zooms around the pointer, Alt-click zooms out.
    if nav == CanvasNav::Zoom
        && !panning
        && !guide_activity
        && response.clicked_by(egui::PointerButton::Primary)
        && let Some(pointer) = ui.input(|input| input.pointer.interact_pos())
        && area.contains(pointer)
    {
        let factor = if ui.input(|input| input.modifiers.alt) {
            0.8
        } else {
            1.25
        };
        zoom_image_at_pointer(cache, area, bounds, scale, pointer, factor);
        cache.marquee = None;
    }

    let paint_proxy = cache.stroke.is_some();
    // A full-size preview document can be composited across the whole sheet; a
    // reduced proxy only covers the active layer's content and is mapped there.
    let preview_full_sheet = preview.document.is_some_and(|preview_doc| {
        preview_doc.width == doc.width && preview_doc.height == doc.height
    });
    let texture_bounds = if preview_full_sheet {
        bounds
    } else {
        preview.bounds.unwrap_or(bounds)
    };
    let key = ImagePreviewKey {
        document: document_epoch,
        layer: id,
        // While a preview is up, its own revision drives the texture. Selection
        // changes bump the real history and must not decode the old preview a
        // second time before the next preview frame arrives. A live stroke
        // mutates tiles before it reaches history, so it carries its own
        // revision as well.
        revision: if preview.document.is_some() {
            0
        } else {
            doc.history.revision()
        },
        paint: cache.live_revision,
        paint_proxy,
        preview: preview.revision,
        // The base texture covers the whole sheet. A proxy preview covers only
        // the content rectangle it replaces; a full preview covers the sheet.
        bounds: texture_bounds,
    };
    if cache.key != Some(key) {
        cache.key = Some(key);
        let pixels_doc = preview.document.unwrap_or(doc);
        let pixels_bounds = texture_bounds;
        let preview_image = if paint_proxy {
            raster_preview_image_with_limit(pixels_doc, id, pixels_bounds, PAINT_PREVIEW_MAX_PIXELS)
        } else {
            raster_preview_image(pixels_doc, id, pixels_bounds)
        };
        match preview_image {
            Some(image) => {
                if let Some(texture) = cache.texture.as_mut() {
                    texture.set(image, egui::TextureOptions::LINEAR);
                } else {
                    cache.texture = Some(ui.ctx().load_texture(
                        "cutbear_image_editor",
                        image,
                        egui::TextureOptions::LINEAR,
                    ));
                }
            }
            None => {
                cache.texture = None;
            }
        }
    }
    if let Some(texture) = &cache.texture {
        // The base texture is the full sheet. A live adjustment preview is a
        // different document (and often a reduced proxy), so it belongs over
        // the layer's content rectangle rather than stretched over the sheet.
        let mesh_rect = if preview.document.is_some() && !preview_full_sheet {
            image_sub_rect(preview_display_bounds, bounds, image_rect, scale)
        } else {
            image_rect
        };
        let mut mesh = egui::Mesh::with_texture(texture.id());
        mesh.add_rect_with_uv(
            mesh_rect,
            egui::Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
            Color32::WHITE,
        );
        area_painter.add(egui::Shape::mesh(mesh));
    }
    area_painter.rect_stroke(
        image_rect,
        CornerRadius::same(1),
        Stroke::new(1.0, look::border(ui)),
        egui::StrokeKind::Inside,
    );
    if scale >= 4.0 {
        draw_image_pixel_grid(&area_painter, image_rect, bounds, scale);
    }
    if canvas_view.grid {
        draw_image_grid(&area_painter, image_rect, bounds, scale, doc.dpi, units);
    }
    if canvas_view.guides && !doc.guides.is_empty() {
        let guide_stroke = Stroke::new(1.0, IMAGE_GUIDE);
        // Keep guides inside the sheet: the canvas painter is wider than the
        // viewport, and a guide must not run across the inspector.
        let guide_painter = area_painter.with_clip_rect(image_rect);
        for guide in &doc.guides {
            match guide.axis {
                GuideAxis::Horizontal => {
                    let y = image_rect.min.y + guide.position * scale;
                    if y >= image_rect.min.y && y <= image_rect.max.y {
                        guide_painter.line_segment(
                            [pos2(image_rect.min.x, y), pos2(image_rect.max.x, y)],
                            guide_stroke,
                        );
                    }
                }
                GuideAxis::Vertical => {
                    let x = image_rect.min.x + guide.position * scale;
                    if x >= image_rect.min.x && x <= image_rect.max.x {
                        guide_painter.line_segment(
                            [pos2(x, image_rect.min.y), pos2(x, image_rect.max.y)],
                            guide_stroke,
                        );
                    }
                }
            }
        }
    }

    if !doc.selection.is_empty() {
        // Draw the real contour, not its bounding box: an added or subtracted
        // marquee can be L-shaped or have islands, and the outline must show
        // exactly which pixels the next edit will affect.
        let runs = doc.selection.contour_runs();
        if runs.is_empty() {
            let selection = doc.selection.bounds();
            let selected = egui::Rect::from_min_max(
                image_screen_pos(
                    [selection.x as f32, selection.y as f32],
                    image_rect,
                    bounds,
                    scale,
                ),
                image_screen_pos(
                    [
                        (selection.x + selection.w as i32) as f32,
                        (selection.y + selection.h as i32) as f32,
                    ],
                    image_rect,
                    bounds,
                    scale,
                ),
            );
            area_painter.rect_stroke(
                selected,
                CornerRadius::ZERO,
                Stroke::new(1.5, look::accent(ui)),
                egui::StrokeKind::Inside,
            );
        } else {
            for ([x1, y1], [x2, y2]) in runs {
                let from = image_screen_pos([*x1 as f32, *y1 as f32], image_rect, bounds, scale);
                let to = image_screen_pos([*x2 as f32, *y2 as f32], image_rect, bounds, scale);
                area_painter
                    .line_segment([from, to], Stroke::new(3.0, Color32::from_black_alpha(140)));
                area_painter.line_segment([from, to], Stroke::new(1.5, look::accent(ui)));
            }
        }
        let selection = doc.selection.bounds();
        let label_at = image_screen_pos(
            [selection.x as f32, selection.y as f32],
            image_rect,
            bounds,
            scale,
        );
        area_painter.text(
            label_at + vec2(4.0, 4.0),
            Align2::LEFT_TOP,
            "selection",
            FontId::proportional(11.0),
            look::accent(ui),
        );
    }

    let mut outcome = ImageEditOutcome {
        committed: menu_committed,
        ..Default::default()
    };
    let painting_allowed = preview.document.is_none()
        && nav == CanvasNav::None
        && !guide_activity
        && cache.guide_drag.is_none();
    if primary_pressed
        && !space_down
        && painting_allowed
        && pointer.is_some_and(|pointer| area.contains(pointer) && image_rect.contains(pointer))
    {
        let pointer = pointer.expect("the pointer is inside the canvas");
        let point = image_source_pos(pointer, image_rect, bounds, scale);
        match paint.tool {
            ImageTool::Select => {
                let op = ui.input(|input| {
                    if input.modifiers.shift {
                        SelectionOp::Add
                    } else if input.modifiers.alt {
                        SelectionOp::Subtract
                    } else {
                        SelectionOp::Replace
                    }
                });
                cache.marquee = Some(ImageMarquee {
                    start: point,
                    current: point,
                    op,
                });
            }
            ImageTool::Brush | ImageTool::Eraser => {
                // A previous stroke should already have ended on release; if
                // focus was stolen mid-stroke, commit it before starting anew.
                cache.finish_stroke(doc);
                cache.stroke = begin_image_stroke(doc, (point[0], point[1]), &paint);
                if cache.stroke.is_some() {
                    cache.live_revision = cache.live_revision.wrapping_add(1);
                } else {
                    outcome.notice = Some(if doc.selection.is_empty() {
                        "The brush could not paint here — choose a raster layer and try again"
                            .to_string()
                    } else {
                        "No pixels changed: the pixel selection does not cover that point"
                            .to_string()
                    });
                }
            }
            ImageTool::Eyedropper => {
                let x = point[0].floor() as i32;
                let y = point[1].floor() as i32;
                if let Some(color) = doc.sample_composite_color(x, y, paint.sample_size.radius()) {
                    outcome.picked_color = Some(color);
                }
            }
            ImageTool::Fill => {
                if fill_image_at(doc, (point[0], point[1]), &paint) {
                    cache.live_revision = cache.live_revision.wrapping_add(1);
                    outcome.committed = true;
                } else {
                    outcome.notice = Some(
                        "No pixels changed: check the pixel selection and tolerance, or pick a different fill colour"
                            .to_string(),
                    );
                }
            }
            ImageTool::SmartFill => match smart_fill_at(doc, id, (point[0], point[1]), &paint) {
                Ok(0) => {
                    outcome.notice = Some(
                        "No pixels changed: that area is already the fill colour, or nothing else matched"
                            .to_string(),
                    );
                }
                Ok(filled) => {
                    cache.live_revision = cache.live_revision.wrapping_add(1);
                    outcome.committed = true;
                    outcome.notice = Some(format!("Smart fill covered {filled} pixels"));
                }
                Err(error) => outcome.notice = Some(error),
            },
        }
    }

    if paint.tool == ImageTool::Select && painting_allowed {
        if let Some(marquee) = &mut cache.marquee {
            if !space_down
                && response.dragged_by(egui::PointerButton::Primary)
                && let Some(pointer) = pointer
            {
                marquee.current = image_source_pos(pointer, image_rect, bounds, scale);
            }
            let preview_rect = egui::Rect::from_two_pos(
                image_screen_pos(marquee.start, image_rect, bounds, scale),
                image_screen_pos(marquee.current, image_rect, bounds, scale),
            );
            area_painter.rect_filled(
                preview_rect.intersect(area),
                CornerRadius::ZERO,
                look::accent(ui).gamma_multiply(0.18),
            );
            area_painter.rect_stroke(
                preview_rect.intersect(area),
                CornerRadius::ZERO,
                Stroke::new(1.0, look::accent(ui)),
                egui::StrokeKind::Inside,
            );
        }
        if !space_down
            && response.drag_stopped_by(egui::PointerButton::Primary)
            && let Some(marquee) = cache.marquee.take()
        {
            apply_image_marquee(doc, marquee.start, marquee.current, marquee.op, bounds);
        }
        if response.clicked_by(egui::PointerButton::Primary)
            && !space_down
            && pointer.is_some_and(|pointer| area.contains(pointer))
        {
            cache.marquee = None;
            doc.deselect();
        }
    }

    if let Some(stroke) = cache.stroke.as_mut()
        && !space_down
        && painting_allowed
        && response.dragged_by(egui::PointerButton::Primary)
        && let Some(pointer) = pointer
    {
        let point = image_source_pos(pointer, image_rect, bounds, scale);
        stroke.continue_to(doc, (point[0], point[1]));
        cache.live_revision = cache.live_revision.wrapping_add(1);
    }
    if (primary_released || !primary_down || space_down) && cache.stroke.is_some() {
        cache.finish_stroke(doc);
        outcome.committed = true;
    }

    cache.last_scale = Some(scale);
    if canvas_view.rulers {
        draw_image_rulers(
            ui, panel, area, image_rect, bounds, scale, doc.dpi, units, pointer,
        );
    }

    if paint.tool.paints()
        && painting_allowed
        && !panning
        && preview.document.is_none()
        && let Some(pointer) = ui.input(|input| input.pointer.hover_pos())
        && area.contains(pointer)
        && image_rect.contains(pointer)
    {
        let radius = (paint.brush.diameter * scale * 0.5).max(1.0);
        area_painter.circle_stroke(
            pointer,
            radius + 1.0,
            Stroke::new(2.0, Color32::from_rgba_unmultiplied(0, 0, 0, 190)),
        );
        area_painter.circle_stroke(pointer, radius, Stroke::new(1.0, Color32::WHITE));
        area_painter.circle_filled(pointer, 1.0, Color32::WHITE);
    }

    outcome
}

/// The guide within five points of the pointer, if any. Used by Alt-drag and
/// by the cursor so a guide feels like an object, not a painted line.
fn guide_near(
    doc: &CanvasDoc,
    pointer: egui::Pos2,
    image_rect: egui::Rect,
    scale: f32,
) -> Option<GuideDrag> {
    let mut best: Option<(f32, GuideDrag)> = None;
    for guide in &doc.guides {
        let distance = match guide.axis {
            GuideAxis::Horizontal => (image_rect.min.y + guide.position * scale - pointer.y).abs(),
            GuideAxis::Vertical => (image_rect.min.x + guide.position * scale - pointer.x).abs(),
        };
        if distance <= 5.0 && best.is_none_or(|(nearest, _)| distance < nearest) {
            best = Some((
                distance,
                GuideDrag {
                    id: guide.id,
                    axis: guide.axis,
                },
            ));
        }
    }
    best.map(|(_, drag)| drag)
}

/// Zooms around the pointer, so the pixel under it stays under it.
fn zoom_image_at_pointer(
    cache: &mut ImagePreview,
    area: egui::Rect,
    bounds: PixelRect,
    base_scale: f32,
    pointer: egui::Pos2,
    factor: f32,
) {
    let old_scale = cache.zoom.unwrap_or(base_scale);
    let image_size = vec2(bounds.w as f32, bounds.h as f32) * old_scale;
    let old_rect = egui::Rect::from_center_size(area.center() + cache.pan, image_size);
    let source = (pointer - old_rect.min) / old_scale;
    let new_scale = (old_scale * factor).clamp(MIN_IMAGE_ZOOM, MAX_IMAGE_ZOOM);
    if (new_scale - old_scale).abs() <= f32::EPSILON {
        return;
    }
    let desired_min = pointer - source * new_scale;
    let desired_center = desired_min + vec2(bounds.w as f32, bounds.h as f32) * new_scale * 0.5;
    cache.zoom = Some(new_scale);
    cache.pan = desired_center - area.center();
}

/// A grid step in display units that is at least `minimum` and reads as a
/// round number: 1, 2, 5, 10, 20, or 50 in the project's unit.
fn round_grid_step(minimum: f32) -> f32 {
    const STEPS: [f32; 10] = [0.05, 0.1, 0.2, 0.5, 1.0, 2.0, 5.0, 10.0, 20.0, 50.0];
    STEPS
        .into_iter()
        .find(|step| *step >= minimum)
        .unwrap_or(50.0)
}

/// The single-pixel grid ImageBear shows from 400% up, so a brush dab can be
/// placed against the pixel it will change.
fn draw_image_pixel_grid(
    painter: &egui::Painter,
    image_rect: egui::Rect,
    bounds: PixelRect,
    scale: f32,
) {
    let stroke = Stroke::new(1.0, Color32::from_rgba_unmultiplied(128, 128, 128, 55));
    let painter = painter.with_clip_rect(image_rect.intersect(painter.clip_rect()));
    let first_x = (((painter.clip_rect().min.x - image_rect.min.x) / scale).floor() as i32)
        .clamp(0, bounds.w as i32);
    let last_x = (((painter.clip_rect().max.x - image_rect.min.x) / scale).ceil() as i32)
        .clamp(0, bounds.w as i32);
    for x in first_x..=last_x {
        let screen = image_rect.min.x + x as f32 * scale;
        painter.line_segment(
            [
                pos2(screen, image_rect.min.y),
                pos2(screen, image_rect.max.y),
            ],
            stroke,
        );
    }
    let first_y = (((painter.clip_rect().min.y - image_rect.min.y) / scale).floor() as i32)
        .clamp(0, bounds.h as i32);
    let last_y = (((painter.clip_rect().max.y - image_rect.min.y) / scale).ceil() as i32)
        .clamp(0, bounds.h as i32);
    for y in first_y..=last_y {
        let screen = image_rect.min.y + y as f32 * scale;
        painter.line_segment(
            [
                pos2(image_rect.min.x, screen),
                pos2(image_rect.max.x, screen),
            ],
            stroke,
        );
    }
}

/// Paints the optional alignment grid over the sheet. The lines are physical,
/// not pixel-shaped, so the same grid reads correctly at every zoom.
fn draw_image_grid(
    painter: &egui::Painter,
    image_rect: egui::Rect,
    bounds: PixelRect,
    scale: f32,
    dpi: f32,
    units: CutUnits,
) {
    let mm_per_px = 25.4 / dpi.max(1.0);
    let units_per_px = units.from_mm(mm_per_px);
    // A 10 mm (or half-inch) grid is the coarsest useful one; zooming out keeps
    // at least 18 points between lines.
    let base = if units == CutUnits::Inches { 0.5 } else { 10.0 };
    let minimum = ((18.0 / scale) * units_per_px).max(base);
    let step_px = units.to_mm(round_grid_step(minimum)) / mm_per_px;
    let step_screen = step_px * scale;
    if !step_screen.is_finite() || step_screen < 4.0 {
        return;
    }
    let painter = painter.with_clip_rect(image_rect.intersect(painter.clip_rect()));
    let stroke = Stroke::new(0.6, Color32::from_rgba_unmultiplied(70, 78, 90, 70));
    let mut x = step_px;
    while x < bounds.w as f32 {
        let screen = image_rect.min.x + x * scale;
        painter.line_segment(
            [
                pos2(screen, image_rect.min.y),
                pos2(screen, image_rect.max.y),
            ],
            stroke,
        );
        x += step_px;
    }
    let mut y = step_px;
    while y < bounds.h as f32 {
        let screen = image_rect.min.y + y * scale;
        painter.line_segment(
            [
                pos2(image_rect.min.x, screen),
                pos2(image_rect.max.x, screen),
            ],
            stroke,
        );
        y += step_px;
    }
}

/// Draws measured rulers along the top and left of the artwork canvas. Ticks
/// read in the project's unit and follow the sheet as it pans and zooms.
#[allow(clippy::too_many_arguments)]
fn draw_image_rulers(
    ui: &egui::Ui,
    panel: egui::Rect,
    area: egui::Rect,
    image_rect: egui::Rect,
    bounds: PixelRect,
    scale: f32,
    dpi: f32,
    units: CutUnits,
    pointer: Option<egui::Pos2>,
) {
    let top = egui::Rect::from_min_max(panel.min, pos2(panel.max.x, area.min.y));
    let left = egui::Rect::from_min_max(panel.min, pos2(area.min.x, panel.max.y));
    let ruler_bg = look::bar_bg(ui).gamma_multiply(0.94);
    let painter = ui.painter_at(panel);
    painter.rect_filled(top, 0.0, ruler_bg);
    painter.rect_filled(left, 0.0, ruler_bg);
    let border = Stroke::new(1.0, look::border(ui));
    painter.line_segment([top.left_bottom(), top.right_bottom()], border);
    painter.line_segment([left.right_top(), left.right_bottom()], border);
    let corner = egui::Rect::from_min_max(panel.min, area.min);
    painter.rect_filled(corner, 0.0, look::bar_bg(ui));
    painter.rect_stroke(corner, 0.0, border, egui::StrokeKind::Inside);
    painter.text(
        corner.center(),
        Align2::CENTER_CENTER,
        units.label(),
        FontId::proportional(9.0),
        look::muted(ui),
    );

    let mm_per_px = 25.4 / dpi.max(1.0);
    let units_per_px = units.from_mm(mm_per_px);
    // ImageBear's continuous 1/2/5 picker, not a short fixed list: at a fit
    // zoom this lands on 20 mm where the old list jumped to 50 mm and left the
    // ruler almost empty.
    let step_units = ruler_step_units(scale / units_per_px.max(1.0e-4));
    let step_px = units.to_mm(step_units) / mm_per_px;
    if !step_px.is_finite() || step_px <= 0.0 {
        return;
    }
    let tick = Stroke::new(1.0, look::muted(ui).gamma_multiply(0.75));
    let label_color = look::muted(ui);
    let font = FontId::proportional(9.5);

    let first_x = (((area.min.x - image_rect.min.x) / scale) / step_px).floor() * step_px;
    let mut x = first_x.max(0.0);
    while x <= bounds.w as f32 {
        let screen = image_rect.min.x + x * scale;
        if screen >= area.min.x - 0.5 && screen <= area.max.x + 0.5 {
            painter.line_segment(
                [pos2(screen, top.max.y - 6.0), pos2(screen, top.max.y)],
                tick,
            );
            painter.text(
                pos2(screen + 2.0, top.min.y + 1.0),
                Align2::LEFT_TOP,
                units.format_length_value(x * mm_per_px),
                font.clone(),
                label_color,
            );
        }
        let mid = x + step_px * 0.5;
        let mid_screen = image_rect.min.x + mid * scale;
        if mid <= bounds.w as f32
            && mid_screen >= area.min.x - 0.5
            && mid_screen <= area.max.x + 0.5
        {
            painter.line_segment(
                [
                    pos2(mid_screen, top.max.y - 3.5),
                    pos2(mid_screen, top.max.y),
                ],
                tick,
            );
        }
        x += step_px;
    }

    let first_y = (((area.min.y - image_rect.min.y) / scale) / step_px).floor() * step_px;
    let mut y = first_y.max(0.0);
    while y <= bounds.h as f32 {
        let screen = image_rect.min.y + y * scale;
        if screen >= area.min.y - 0.5 && screen <= area.max.y + 0.5 {
            painter.line_segment(
                [pos2(left.max.x - 6.0, screen), pos2(left.max.x, screen)],
                tick,
            );
            painter.text(
                pos2(left.min.x + 2.0, screen + 1.0),
                Align2::LEFT_TOP,
                units.format_length_value(y * mm_per_px),
                font.clone(),
                label_color,
            );
        }
        let mid = y + step_px * 0.5;
        let mid_screen = image_rect.min.y + mid * scale;
        if mid <= bounds.h as f32
            && mid_screen >= area.min.y - 0.5
            && mid_screen <= area.max.y + 0.5
        {
            painter.line_segment(
                [
                    pos2(left.max.x - 3.5, mid_screen),
                    pos2(left.max.x, mid_screen),
                ],
                tick,
            );
        }
        y += step_px;
    }

    // The cursor marks in both rulers make the scale usable while painting.
    if let Some(pointer) = pointer.filter(|pointer| area.contains(*pointer)) {
        let marker = Stroke::new(1.0, IMAGE_GUIDE);
        painter.line_segment(
            [pos2(pointer.x, top.min.y), pos2(pointer.x, top.max.y)],
            marker,
        );
        painter.line_segment(
            [pos2(left.min.x, pointer.y), pos2(left.max.x, pointer.y)],
            marker,
        );
    }
}

/// ImageBear's 1/2/5 ruler step: a round unit value that keeps major labels
/// about 70 points apart at the current zoom.
fn ruler_step_units(point_per_unit: f32) -> f32 {
    let raw = 70.0 / point_per_unit.max(1.0e-4);
    let pow10 = 10_f32.powf(raw.log10().floor());
    let norm = raw / pow10;
    let nice = if norm < 1.5 {
        1.0
    } else if norm < 3.5 {
        2.0
    } else if norm < 7.5 {
        5.0
    } else {
        10.0
    };
    (nice * pow10).max(0.1)
}

fn paint_image_message(ui: &mut egui::Ui, message: &str) {
    let (outer, _) = ui.allocate_exact_size(ui.available_size(), Sense::hover());
    let painter = ui.painter_at(outer);
    painter.rect_filled(outer, 0, look::canvas_bg(ui));
    painter.text(
        outer.center(),
        Align2::CENTER_CENTER,
        message,
        FontId::proportional(15.0),
        look::muted(ui),
    );
}

fn paint_checkerboard(painter: &egui::Painter, rect: egui::Rect, clip: egui::Rect) {
    const TILE: f32 = 16.0;
    let visible = rect.intersect(clip);
    if visible.width() <= 0.0 || visible.height() <= 0.0 {
        return;
    }
    // Start at the visible corner, not the image corner: a 32x zoom would
    // otherwise queue millions of off-screen squares every frame.
    let first_column = ((visible.min.x - rect.min.x) / TILE).floor() as i64;
    let last_column = ((visible.max.x - rect.min.x) / TILE).ceil() as i64;
    let first_row = ((visible.min.y - rect.min.y) / TILE).floor() as i64;
    let last_row = ((visible.max.y - rect.min.y) / TILE).ceil() as i64;
    for row in first_row..last_row {
        for column in first_column..last_column {
            let tile = egui::Rect::from_min_size(
                rect.min + vec2(column as f32 * TILE, row as f32 * TILE),
                vec2(TILE, TILE),
            )
            .intersect(visible);
            if tile.width() <= 0.0 || tile.height() <= 0.0 {
                continue;
            }
            let color = if (row + column).rem_euclid(2) == 0 {
                Color32::from_rgb(62, 62, 66)
            } else {
                Color32::from_rgb(45, 45, 49)
            };
            painter.rect_filled(tile, 0, color);
        }
    }
}

fn preview_step_for(width: u32, height: u32, max_pixels: u64) -> u32 {
    let width = width.max(1);
    let height = height.max(1);
    let mut step = width
        .max(height)
        .div_ceil(IMAGE_PREVIEW_MAX_DIMENSION)
        .max(1);
    loop {
        let pixels = width.div_ceil(step) as u64 * height.div_ceil(step) as u64;
        if pixels <= max_pixels {
            return step;
        }
        step += 1;
    }
}

/// The Image page shows the engine's real composite, not just the active
/// raster: visibility, opacity, blend modes, masks, groups, vector layers and
/// adjustment layers all match what the cutter and eyedropper see. A
/// transparent Paint layer therefore reveals the photo beneath it.
fn raster_preview_image(
    doc: &CanvasDoc,
    id: LayerId,
    bounds: PixelRect,
) -> Option<egui::ColorImage> {
    raster_preview_image_with_limit(doc, id, bounds, IMAGE_PREVIEW_MAX_PIXELS)
}

fn raster_preview_image_with_limit(
    doc: &CanvasDoc,
    id: LayerId,
    bounds: PixelRect,
    max_pixels: u64,
) -> Option<egui::ColorImage> {
    doc.layer(id)?;
    if bounds.w == 0 || bounds.h == 0 {
        return None;
    }

    // The compositor works tile by tile, so request every tile the preview
    // covers and assemble their clamped sub-rects into one straight-alpha
    // image. A reduced preview samples that composite instead of duplicating
    // the layer stack at a smaller size; that is what keeps opacity, masks and
    // blend modes in the live canvas.
    let mut requests = Vec::new();
    let first = TileCoord::from_pixel(bounds.x, bounds.y);
    let last = TileCoord::from_pixel(
        bounds.x + bounds.w as i32 - 1,
        bounds.y + bounds.h as i32 - 1,
    );
    for ty in first.ty..=last.ty {
        for tx in first.tx..=last.tx {
            let coord = TileCoord::new(tx, ty);
            let tile = coord.pixel_rect();
            let clipped = tile.intersect(bounds);
            if clipped.is_empty() {
                continue;
            }
            let (origin_x, origin_y) = coord.pixel_origin();
            requests.push((
                coord,
                PixelRect::new(
                    clipped.x - origin_x,
                    clipped.y - origin_y,
                    clipped.w,
                    clipped.h,
                ),
            ));
        }
    }
    let results = composite_tiles_parallel(doc, &requests);
    let stride = bounds.w as usize * 4;
    let mut composite = vec![0u8; stride * bounds.h as usize];
    for (coord, local, bytes) in results {
        let (origin_x, origin_y) = coord.pixel_origin();
        let dest_x = (origin_x + local.x - bounds.x) as usize;
        let dest_y = (origin_y + local.y - bounds.y) as usize;
        let row_bytes = local.w as usize * 4;
        for row in 0..local.h as usize {
            let source = row * row_bytes;
            let destination = (dest_y + row) * stride + dest_x * 4;
            if let (Some(source), Some(destination)) = (
                bytes.get(source..source + row_bytes),
                composite.get_mut(destination..destination + row_bytes),
            ) {
                destination.copy_from_slice(source);
            }
        }
    }

    let step = preview_step_for(bounds.w, bounds.h, max_pixels);
    if step == 1 {
        return Some(egui::ColorImage::from_rgba_unmultiplied(
            [bounds.w as usize, bounds.h as usize],
            &composite,
        ));
    }
    let width = bounds.w.div_ceil(step) as usize;
    let height = bounds.h.div_ceil(step) as usize;
    let mut rgba = Vec::with_capacity(width * height * 4);
    for y in 0..height as u32 {
        for x in 0..width as u32 {
            let source_x = (x * step + step / 2).min(bounds.w - 1) as usize;
            let source_y = (y * step + step / 2).min(bounds.h - 1) as usize;
            let index = source_y * stride + source_x * 4;
            rgba.extend_from_slice(&composite[index..index + 4]);
        }
    }
    Some(egui::ColorImage::from_rgba_unmultiplied(
        [width, height],
        &rgba,
    ))
}

/// The drawn bounds of a path or type layer, in document pixels. The bounds
/// follow the vector transform and use the Bezier control hull, which is close
/// enough to pick an object without flattening every curve on each frame.
fn object_bounds(doc: &CanvasDoc, id: LayerId) -> Option<[f32; 4]> {
    object_layer_bounds(doc.layer(id)?)
}

fn object_layer_bounds(layer: &Layer) -> Option<[f32; 4]> {
    if let Some(text) = layer.as_text() {
        let [x, y] = text.pos;
        let [_, _, width, height] = text.bounds;
        if width <= 0.0 || height <= 0.0 {
            return None;
        }
        return Some([x, y, x + width, y + height]);
    }
    let vector = layer.as_vector()?;
    let VectorContent::Path { path, .. } = &vector.content else {
        return None;
    };
    let mut bounds = [
        f32::INFINITY,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::NEG_INFINITY,
    ];
    for subpath in &path.subpaths {
        for anchor in &subpath.points {
            for point in [anchor.pos, anchor.handle_in, anchor.handle_out] {
                let point = vector.transform.transform_point(point);
                bounds[0] = bounds[0].min(point[0]);
                bounds[1] = bounds[1].min(point[1]);
                bounds[2] = bounds[2].max(point[0]);
                bounds[3] = bounds[3].max(point[1]);
            }
        }
    }
    (bounds[0] <= bounds[2]).then_some(bounds)
}

/// Picks the topmost visible path or type object under a document point. The
/// layer stack is top-first, and groups are searched before their siblings so
/// a click selects the actual shape rather than its folder.
fn pick_object(doc: &CanvasDoc, point: [f32; 2], placement: Placement) -> Option<LayerId> {
    /// Whether the layer paints the pixel under the pointer. Vector, type and
    /// image layers all keep rendered tiles, so this respects holes, letter
    /// shapes and transparent margins instead of selecting a whole bounding
    /// box.
    fn paints_at(layer: &Layer, x: f32, y: f32) -> Option<bool> {
        if let Some(raster) = layer.as_raster() {
            return Some(
                raster
                    .tiles
                    .get_pixel(
                        x.round() as i32 - raster.offset_x,
                        y.round() as i32 - raster.offset_y,
                    )
                    .a
                    > 0,
            );
        }
        if let Some(vector) = layer.as_vector() {
            return Some(
                vector
                    .cached_tiles
                    .get_pixel(x.round() as i32, y.round() as i32)
                    .a
                    > 0,
            );
        }
        if let Some(text) = layer.as_text() {
            return Some(
                text.cached_tiles
                    .get_pixel(x.round() as i32, y.round() as i32)
                    .a
                    > 0,
            );
        }
        None
    }

    fn pick_in(layers: &[Layer], point: [f32; 2], placement: Placement) -> Option<LayerId> {
        // The document stack is bottom-to-top, so the last matching layer is
        // the one drawn on top.
        for layer in layers.iter().rev() {
            if !layer.visible {
                continue;
            }
            if let LayerKind::Group(group) = &layer.kind {
                if let Some(id) = pick_in(&group.children, point, placement) {
                    return Some(id);
                }
                continue;
            }
            let bounds = object_layer_bounds(layer);
            for copy_y in 0..placement.copies_y {
                for copy_x in 0..placement.copies_x {
                    let [x, y] = placement.inverse(point, copy_x, copy_y);
                    match paints_at(layer, x, y) {
                        Some(true) => return Some(layer.id),
                        Some(false) => continue,
                        // Layer kinds without a rendered surface keep the
                        // bounding-box fallback.
                        None => {}
                    }
                    if let Some(bounds) = bounds
                        && x >= bounds[0]
                        && x <= bounds[2]
                        && y >= bounds[1]
                        && y <= bounds[3]
                    {
                        return Some(layer.id);
                    }
                }
            }
        }
        None
    }
    pick_in(&doc.layers, point, placement)
}

/// Vertices to draw for the full path, with the closing edge included for a
/// closed loop. The encoder adds that edge itself, so the preview must too.
fn display_points(polyline: &Polyline) -> Vec<Point> {
    let mut points = polyline.points.clone();
    if polyline.closed && points.len() > 1 && points.first() != points.last() {
        points.push(points[0]);
    }
    points
}

/// The part of `polyline` reached by `distance_mm` of cutting, plus the cutter
/// head when it stops inside the path. Closed loops include their closing edge.
fn polyline_prefix(polyline: &Polyline, distance_mm: f32) -> (Vec<Point>, Option<Point>) {
    let points = &polyline.points;
    if distance_mm <= 0.0 || points.len() < 2 {
        return (Vec::new(), None);
    }

    let mut done = vec![points[0]];
    let mut travelled = 0.0_f32;
    let segments = if polyline.closed {
        points.len()
    } else {
        points.len() - 1
    };
    for index in 0..segments {
        let a = points[index];
        let b = points[(index + 1) % points.len()];
        let dx = b.x - a.x;
        let dy = b.y - a.y;
        let length = (dx * dx + dy * dy).sqrt();
        if travelled + length <= distance_mm {
            done.push(b);
            travelled += length;
            continue;
        }
        let t = ((distance_mm - travelled) / length.max(1.0e-6)).clamp(0.0, 1.0);
        let head = Point::new(a.x + dx * t, a.y + dy * t);
        if t > 0.0 {
            done.push(head);
        }
        return (done, Some(head));
    }
    (done, None)
}

/// Encodes the jobs a send would run, writes their `.capture` file, and
/// returns the recorded session.
fn write_capture(
    profile: &CutterProfile,
    jobs: &[CutJob],
    score: Option<CutterSettings>,
    path: &Path,
) -> Result<SessionCapture, String> {
    let capture = SessionCapture::from_jobs(profile, jobs, score)
        .map_err(|error| format!("Capture failed: {error}"))?;
    fs::write(path, capture.write())
        .map_err(|error| format!("Could not write capture: {error}"))?;
    Ok(capture)
}

/// Fits `width_mm` by `height_mm` inside `available`, preserving the aspect.
/// The millimetre bounds of the cut geometry, with the handles folded in.
fn cut_bounds(polylines: &[Polyline]) -> Option<[f32; 4]> {
    let mut bounds: Option<[f32; 4]> = None;
    for polyline in polylines {
        for point in &polyline.points {
            if !point.x.is_finite() || !point.y.is_finite() {
                continue;
            }
            bounds = Some(match bounds {
                None => [point.x, point.y, point.x, point.y],
                Some([x0, y0, x1, y1]) => [
                    x0.min(point.x),
                    y0.min(point.y),
                    x1.max(point.x),
                    y1.max(point.y),
                ],
            });
        }
    }
    bounds
}

/// The view rectangle in millimetres: the artwork with a small margin, or the
/// whole sheet when there is nothing to draw.
fn content_view(art: Option<[f32; 4]>, sheet_width: f32, sheet_height: f32) -> [f32; 4] {
    match art {
        Some([x0, y0, x1, y1]) if x1 > x0 && y1 > y0 => {
            let margin = ((x1 - x0).max(y1 - y0) * 0.06).max(1.0);
            [x0 - margin, y0 - margin, x1 + margin, y1 + margin]
        }
        _ => [0.0, 0.0, sheet_width, sheet_height],
    }
}

/// One layer's outlines in millimetres, ready to fill in its paint colour.
struct ArtworkFill {
    color: ColorRgba8,
    polygons: Vec<Vec<[f32; 2]>>,
}

/// Flattens the visible cut layers into preview polygons with their paint
/// colours, so the canvas can show the artwork as drawn instead of only the
/// lines the blade follows.
fn artwork_fills(doc: &CanvasDoc, layout: CutLayout, art_bounds: [f32; 4]) -> Vec<ArtworkFill> {
    // `art_bounds` is the cut geometry in document pixels before the job is
    // flipped onto the media, which is what `CutPlan::preview_polylines`
    // holds. Placing the fills from the same corner keeps them under the blade
    // lines the canvas draws in placed millimetres.
    let scale = layout.scale_percent.max(0.0) / 100.0;
    if !scale.is_finite() || scale <= 0.0 || !doc.dpi.is_finite() || doc.dpi <= 0.0 {
        return Vec::new();
    }
    let mm_per_px = 25.4 / doc.dpi * scale;
    let mm_per_px_y = 25.4 / doc.dpi * layout.scale_y();
    let [min_x, _, max_x, max_y] = art_bounds;
    // Mirroring happens around the artwork's centre, before it is offset onto
    // the media, exactly as `finish_plan` does it.
    let mirror_sum = min_x + max_x;
    let copies_x = layout.copies_x.max(1);
    let copies_y = layout.copies_y.max(1);
    let gap_mm = layout.gap_mm.max(0.0);
    let copy_width_mm = (max_x - min_x) * mm_per_px;
    let copy_height_mm = (max_y - art_bounds[1]) * mm_per_px_y;
    // Preview geometry only: cap the work so a very dense file still paints.
    let mut budget = 60_000usize;
    let mut fills = Vec::new();
    for info in cut_layers(doc) {
        if !info.visible || !info.cuttable {
            continue;
        }
        let Some(color) = info.color else {
            continue;
        };
        let Some(layer) = doc.layer(info.id) else {
            continue;
        };
        let LayerKind::Vector(vector) = &layer.kind else {
            continue;
        };
        let VectorContent::Path { path, .. } = &vector.content else {
            continue;
        };
        let mut contours = Vec::new();
        for subpath in &path.subpaths {
            let polygon = flatten_subpath(&subpath.points, subpath.closed, vector.transform, 1.0);
            if polygon.len() >= 3 && polygon.len() <= budget {
                budget -= polygon.len();
                contours.push(polygon);
            }
        }
        // A counter, such as the hole in an A, is a contour wound the other
        // way; its area is cut out of the shape that contains it instead of
        // being filled, so the letter keeps its hole.
        let solid_sign = contours
            .iter()
            .map(|contour| polygon_area(contour))
            .max_by(|left, right| left.abs().total_cmp(&right.abs()))
            .unwrap_or(0.0)
            .signum();
        let mut solids: Vec<Vec<[f32; 2]>> = Vec::new();
        let mut counters: Vec<&Vec<[f32; 2]>> = Vec::new();
        for contour in &contours {
            if solid_sign != 0.0 && polygon_area(contour).signum() == solid_sign {
                solids.push(contour.clone());
            } else {
                counters.push(contour);
            }
        }
        for counter in counters {
            if let Some(solid) = solids
                .iter_mut()
                .find(|solid| contains_point(solid, counter[0]))
            {
                *solid = punch_hole(std::mem::take(solid), counter);
            }
        }
        if solids.is_empty() {
            continue;
        }
        for copy_y in 0..copies_y {
            for copy_x in 0..copies_x {
                let offset_x = layout.origin_x_mm + copy_x as f32 * (copy_width_mm + gap_mm);
                let offset_y = layout.origin_y_mm + copy_y as f32 * (copy_height_mm + gap_mm);
                let polygons = solids
                    .iter()
                    .map(|contour| {
                        contour
                            .iter()
                            .map(|[x, y]| {
                                let x = if layout.mirror_horizontal {
                                    mirror_sum - x
                                } else {
                                    *x
                                };
                                [
                                    offset_x + (x - min_x) * mm_per_px,
                                    offset_y + (max_y - y) * mm_per_px,
                                ]
                            })
                            .collect()
                    })
                    .collect();
                fills.push(ArtworkFill { color, polygons });
            }
        }
    }
    fills
}

/// Whether `point` is inside the closed polygon, by the even-odd rule.
fn contains_point(polygon: &[[f32; 2]], point: [f32; 2]) -> bool {
    let mut inside = false;
    for index in 0..polygon.len() {
        let a = polygon[index];
        let b = polygon[(index + 1) % polygon.len()];
        if (a[1] > point[1]) != (b[1] > point[1]) {
            let x = (b[0] - a[0]) * (point[1] - a[1]) / (b[1] - a[1]) + a[0];
            if point[0] < x {
                inside = !inside;
            }
        }
    }
    inside
}

/// Splices a counter into its outline through a zero-width bridge. One ring is
/// easier to fill than a ring with a hole, and walking the counter the other
/// way keeps its inside out of the fill.
fn punch_hole(ring: Vec<[f32; 2]>, hole: &[[f32; 2]]) -> Vec<[f32; 2]> {
    if hole.len() < 3 || ring.len() < 3 {
        return ring;
    }
    // The rightmost point of the counter can always see the outline.
    let mut start = 0;
    for (index, point) in hole.iter().enumerate() {
        if point[0] > hole[start][0] {
            start = index;
        }
    }
    let anchor = hole[start];
    // The nearest outline edge the ray running right from it crosses.
    let mut crossing: Option<(f32, usize)> = None;
    for index in 0..ring.len() {
        let a = ring[index];
        let b = ring[(index + 1) % ring.len()];
        if (a[1] > anchor[1]) == (b[1] > anchor[1]) {
            continue;
        }
        let x = (b[0] - a[0]) * (anchor[1] - a[1]) / (b[1] - a[1]) + a[0];
        if x >= anchor[0] && crossing.is_none_or(|(nearest, _)| x < nearest) {
            crossing = Some((x, index));
        }
    }
    let Some((x, edge)) = crossing else {
        return ring;
    };
    let bridge = [x, anchor[1]];
    let mut punched = Vec::with_capacity(ring.len() + hole.len() + 3);
    punched.extend_from_slice(&ring[..=edge]);
    punched.push(bridge);
    punched.push(anchor);
    punched.extend(hole[start + 1..].iter().copied());
    punched.extend(hole[..start].iter().copied());
    punched.push(anchor);
    punched.push(bridge);
    punched.extend_from_slice(&ring[edge + 1..]);
    punched
}

/// The signed area of a closed polygon, whose sign gives its winding.
fn polygon_area(points: &[[f32; 2]]) -> f32 {
    let mut area = 0.0;
    for pair in points.windows(2) {
        area += pair[0][0] * pair[1][1] - pair[1][0] * pair[0][1];
    }
    if let (Some(first), Some(last)) = (points.first(), points.last()) {
        area += last[0] * first[1] - first[0] * last[1];
    }
    area * 0.5
}

/// A filled mesh for one polygon. egui fills a path with a triangle fan, which
/// only covers a convex outline; a concave glyph would overlap itself and show
/// darker wedges where the triangles double up, so the fill is triangulated
/// here instead.
fn fill_mesh(points: &[[f32; 2]], color: Color32) -> Option<egui::Mesh> {
    let ring = simple_ring(points);
    if ring.len() < 3 || polygon_area(&ring).abs() <= 1.0e-6 {
        return None;
    }
    let triangles = ear_clip(&ring);
    if triangles.is_empty() {
        return None;
    }
    let mut mesh = egui::Mesh::default();
    for [x, y] in ring {
        mesh.colored_vertex(pos2(x, y), color);
    }
    for [a, b, c] in triangles {
        mesh.add_triangle(a, b, c);
    }
    Some(mesh)
}

/// A closed polygon without repeated points, wound counter-clockwise so the
/// corners can be tested with one sign.
fn simple_ring(points: &[[f32; 2]]) -> Vec<[f32; 2]> {
    let mut ring: Vec<[f32; 2]> = Vec::with_capacity(points.len());
    for point in points {
        if ring.last() != Some(point) {
            ring.push(*point);
        }
    }
    if ring.len() >= 2 && ring.first() == ring.last() {
        ring.pop();
    }
    if ring.len() >= 3 && polygon_area(&ring) < 0.0 {
        ring.reverse();
    }
    ring
}

/// Splits a simple polygon into triangles by clipping ears. The triangles never
/// overlap, so a translucent fill has the same density everywhere.
fn ear_clip(ring: &[[f32; 2]]) -> Vec<[u32; 3]> {
    if ring.len() < 3 {
        return Vec::new();
    }
    let mut order: Vec<u32> = (0..ring.len() as u32).collect();
    let mut triangles = Vec::with_capacity(ring.len().saturating_sub(2));
    // A degenerate ring with no ear left ends the loop instead of spinning.
    let mut attempts = 0usize;
    while order.len() > 3 && attempts <= ring.len() * ring.len() {
        attempts += 1;
        let mut clipped = false;
        for index in 0..order.len() {
            let previous = order[(index + order.len() - 1) % order.len()];
            let current = order[index];
            let next = order[(index + 1) % order.len()];
            let (a, b, c) = (
                ring[previous as usize],
                ring[current as usize],
                ring[next as usize],
            );
            if corner_cross(a, b, c) <= 0.0 {
                continue;
            }
            let blocks = order.iter().any(|&other| {
                other != previous
                    && other != current
                    && other != next
                    && inside_triangle(ring[other as usize], a, b, c)
            });
            if blocks {
                continue;
            }
            triangles.push([previous, current, next]);
            order.remove(index);
            clipped = true;
            break;
        }
        if !clipped {
            break;
        }
    }
    if order.len() == 3 {
        triangles.push([order[0], order[1], order[2]]);
    }
    triangles
}

/// Twice the signed area of the triangle `a`, `b`, `c`; positive for a
/// left turn on a counter-clockwise ring.
fn corner_cross(a: [f32; 2], b: [f32; 2], c: [f32; 2]) -> f32 {
    (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
}

/// Whether `point` is strictly inside the counter-clockwise triangle.
fn inside_triangle(point: [f32; 2], a: [f32; 2], b: [f32; 2], c: [f32; 2]) -> bool {
    corner_cross(a, b, point) > 0.0
        && corner_cross(b, c, point) > 0.0
        && corner_cross(c, a, point) > 0.0
}

/// The artwork fills for the canvas, or nothing when the job is placed per
/// sheet or copy and one placement would put them somewhere else.
fn preview_fills(doc: &CanvasDoc, cut: &CutBearState) -> Vec<ArtworkFill> {
    // The fills are built from unrotated document geometry, so a rotated job
    // shows its blade lines only rather than a fill that would not line up.
    if cut.tiling.is_some()
        || cut.layout.nest_copies
        || cut.print_cut_enabled
        || (cut.layout.rotation_degrees.is_finite()
            && cut.layout.rotation_degrees.rem_euclid(360.0) > 1.0e-3)
    {
        return Vec::new();
    }
    let Some(plan) = cut.preview.as_ref() else {
        return Vec::new();
    };
    let Some(bounds) = cut_bounds(&plan.preview_polylines) else {
        return Vec::new();
    };
    let mut fills = artwork_fills(doc, cut.layout, bounds);
    if let Some(Some(rgb)) = cut.color_preview {
        fills.retain(|fill| (fill.color.r, fill.color.g, fill.color.b) == rgb);
    }
    fills
}

/// Samples one path's cubic segments into one preview polygon.
fn flatten_subpath(
    points: &[AnchorPoint],
    closed: bool,
    transform: Affine2D,
    factor: f32,
) -> Vec<[f32; 2]> {
    const STEPS: usize = 12;
    let map = |x: f32, y: f32| {
        let mapped = transform.transform_point([x, y]);
        [mapped[0] * factor, mapped[1] * factor]
    };
    let mut polygon = Vec::new();
    for pair in points.windows(2) {
        let from = pair[0];
        let to = pair[1];
        polygon.push(map(from.pos[0], from.pos[1]));
        for step in 1..STEPS {
            let t = step as f32 / STEPS as f32;
            let point = cubic_at(from.pos, from.handle_out, to.handle_in, to.pos, t);
            polygon.push(map(point[0], point[1]));
        }
    }
    if let Some(last) = points.last() {
        polygon.push(map(last.pos[0], last.pos[1]));
        if closed && let Some(first) = points.first() {
            for step in 1..STEPS {
                let t = step as f32 / STEPS as f32;
                let point = cubic_at(last.pos, last.handle_out, first.handle_in, first.pos, t);
                polygon.push(map(point[0], point[1]));
            }
        }
    }
    polygon
}

/// Size of the ruler strips along the top and left of the design canvas, in
/// points. They turn the blank surround into a measured sign surface.
const RULER_HEIGHT: f32 = 22.0;
const RULER_WIDTH: f32 = 36.0;

/// Draws physical rulers around the design canvas. Ticks follow the same
/// mapping as the sheet, so the labels read in the project's unit even when
/// the view is cropped around the artwork.
fn draw_rulers(
    ui: &egui::Ui,
    outer: egui::Rect,
    sheet_rect: egui::Rect,
    view: [f32; 4],
    units: CutUnits,
) {
    let painter = ui.painter();
    let ruler_bg = look::bar_bg(ui).gamma_multiply(0.92);
    let top = egui::Rect::from_min_max(outer.min, pos2(outer.max.x, outer.min.y + RULER_HEIGHT));
    let left = egui::Rect::from_min_max(outer.min, pos2(outer.min.x + RULER_WIDTH, outer.max.y));
    painter.rect_filled(top, 0.0, ruler_bg);
    painter.rect_filled(left, 0.0, ruler_bg);
    painter.line_segment(
        [top.left_bottom(), top.right_bottom()],
        Stroke::new(1.0, look::border(ui)),
    );
    painter.line_segment(
        [left.right_top(), left.right_bottom()],
        Stroke::new(1.0, look::border(ui)),
    );
    painter.text(
        pos2(outer.min.x + 4.0, outer.min.y + 3.0),
        Align2::LEFT_TOP,
        units.label(),
        FontId::proportional(10.0),
        look::muted(ui),
    );

    let view_width = (view[2] - view[0]).max(0.001);
    let view_height = (view[3] - view[1]).max(0.001);
    let span = units.from_mm(view_width.min(view_height));
    let target = span / 6.0;
    let steps = [
        0.1_f32, 0.2, 0.5, 1.0, 2.0, 5.0, 10.0, 20.0, 50.0, 100.0, 200.0, 500.0, 1000.0,
    ];
    let step_display = steps
        .into_iter()
        .find(|step| *step >= target)
        .unwrap_or(1000.0);
    let step_mm = units.to_mm(step_display);
    let tick = Stroke::new(1.0, look::muted(ui).gamma_multiply(0.8));
    let label_color = look::muted(ui);
    let x_screen = |x: f32| sheet_rect.min.x + sheet_rect.width() * ((x - view[0]) / view_width);
    let y_screen = |y: f32| sheet_rect.max.y - sheet_rect.height() * ((y - view[1]) / view_height);

    let mut x = (view[0] / step_mm).ceil() * step_mm;
    while x <= view[2] {
        let screen_x = x_screen(x);
        if screen_x >= outer.min.x + RULER_WIDTH && screen_x <= outer.max.x {
            painter.line_segment(
                [
                    pos2(screen_x, outer.min.y + RULER_HEIGHT - 5.0),
                    pos2(screen_x, outer.min.y + RULER_HEIGHT),
                ],
                tick,
            );
            painter.text(
                pos2(screen_x + 2.0, outer.min.y + 2.0),
                Align2::LEFT_TOP,
                units.format_length_value(if x.abs() < 1e-3 { 0.0 } else { x }),
                FontId::proportional(10.0),
                label_color,
            );
        }
        x += step_mm;
    }
    let mut y = (view[1] / step_mm).ceil() * step_mm;
    while y <= view[3] {
        let screen_y = y_screen(y);
        if screen_y >= outer.min.y + RULER_HEIGHT && screen_y <= outer.max.y {
            painter.line_segment(
                [
                    pos2(outer.min.x + RULER_WIDTH - 5.0, screen_y),
                    pos2(outer.min.x + RULER_WIDTH, screen_y),
                ],
                tick,
            );
            painter.text(
                pos2(outer.min.x + RULER_WIDTH - 6.0, screen_y),
                Align2::RIGHT_CENTER,
                units.format_length_value(if y.abs() < 1e-3 { 0.0 } else { y }),
                FontId::proportional(10.0),
                label_color,
            );
        }
        y += step_mm;
    }
}

/// The point at `t` along one cubic Bezier segment.
fn cubic_at(
    start: [f32; 2],
    control_out: [f32; 2],
    control_in: [f32; 2],
    end: [f32; 2],
    t: f32,
) -> [f32; 2] {
    let u = 1.0 - t;
    [
        u * u * u * start[0]
            + 3.0 * u * u * t * control_out[0]
            + 3.0 * u * t * t * control_in[0]
            + t * t * t * end[0],
        u * u * u * start[1]
            + 3.0 * u * u * t * control_out[1]
            + 3.0 * u * t * t * control_in[1]
            + t * t * t * end[1],
    ]
}

fn fit_rect(available: egui::Rect, width_mm: f32, height_mm: f32) -> egui::Rect {
    let scale = (available.width() / width_mm).min(available.height() / height_mm);
    let size = vec2(width_mm * scale, height_mm * scale);
    egui::Rect::from_center_size(available.center(), size)
}

/// Narrowest the side panels can be dragged to, in points. The layout tests in
/// this file keep every row inside these widths.
pub(crate) const DESIGN_PANEL_MIN_WIDTH: f32 = 250.0;
const CUTTER_PANEL_MIN_WIDTH: f32 = 330.0;
/// The fixed left rail that opens the inspector pages, in points.
const TOOL_RAIL_WIDTH: f32 = 46.0;
/// Share of the window the panels open at, and the width that share is held to
/// so the canvas keeps room on a wide display.
const DESIGN_PANEL_FRACTION: f32 = 0.19;
const CUTTER_PANEL_FRACTION: f32 = 0.25;
const DESIGN_PANEL_MAX_DEFAULT: f32 = 340.0;
const CUTTER_PANEL_MAX_DEFAULT: f32 = 470.0;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_project_opens_landscape_because_signs_are_wide() {
        let dialog = NewProjectDialog::default();
        assert_eq!(dialog.preset, CanvasPreset::SmallSign);
        assert!(
            dialog.width > dialog.height,
            "a new project opens {} × {} rather than landscape",
            dialog.width,
            dialog.height
        );
        assert!((dialog.width - 457.2).abs() < 0.01, "{}", dialog.width);
        assert!((dialog.height - 304.8).abs() < 0.01, "{}", dialog.height);
    }

    /// A 60 × 60 sheet with a 3 px square outline on its own layer and an
    /// empty paint layer above it, ready for a smart fill. `gap` breaks the
    /// left wall between y 27 and 30.
    fn line_art_doc(gap: bool) -> (CanvasDoc, LayerId) {
        let mut doc = CanvasDoc::new_blank("Line art", 60, 60, None);
        doc.dpi = 25.4;
        let lines = doc.add_raster_layer("Lines");
        if let Some(raster) = doc.layer_mut(lines).and_then(|layer| layer.as_raster_mut()) {
            for step in 10..50 {
                let broken = gap && (27..30).contains(&step);
                for width in 0..3 {
                    if !broken {
                        raster.tiles.set_pixel(10 + width, step, ColorRgba8::BLACK);
                    }
                    raster.tiles.set_pixel(step, 10 + width, ColorRgba8::BLACK);
                    raster.tiles.set_pixel(step, 46 + width, ColorRgba8::BLACK);
                    raster.tiles.set_pixel(46 + width, step, ColorRgba8::BLACK);
                }
            }
        }
        let paint = doc.add_raster_layer("Paint");
        doc.active_layer_id = paint;
        (doc, paint)
    }

    /// The visible artwork is the boundary: a fill inside line art on another
    /// layer lands only inside the outline, not over the whole paint layer.
    #[test]
    fn a_smart_fill_stays_inside_line_art_on_another_layer() {
        let (mut doc, paint) = line_art_doc(false);
        let context = ImagePaintContext {
            tool: ImageTool::SmartFill,
            color: ColorRgba8::from_rgba(20, 120, 220, 255),
            fill_tolerance: 12,
            smart_gap: 0,
            ..ImagePaintContext::default()
        };

        let filled = smart_fill_at(&mut doc, paint, (30.0, 30.0), &context)
            .expect("the inside of the outline fills");

        assert!(filled > 500, "filled only {filled} pixels");
        let raster = doc
            .layer(paint)
            .and_then(|layer| layer.as_raster())
            .expect("the paint layer");
        assert_eq!(raster.tiles.get_pixel(30, 30), context.color);
        assert_eq!(
            raster.tiles.get_pixel(2, 2).a,
            0,
            "outside the outline was filled"
        );
        assert_eq!(
            raster.tiles.get_pixel(11, 30).a,
            0,
            "the outline itself was painted over"
        );
        assert!(doc.history.can_undo(), "the fill is one undo step");
    }

    /// Gap tolerance closes a break in the outline before the fill spreads.
    #[test]
    fn smart_fill_gap_tolerance_closes_a_break_in_the_outline() {
        let outside_alpha = |gap: u32| {
            let (mut doc, paint) = line_art_doc(true);
            let context = ImagePaintContext {
                tool: ImageTool::SmartFill,
                color: ColorRgba8::from_rgba(10, 160, 90, 255),
                fill_tolerance: 12,
                smart_gap: gap,
                ..ImagePaintContext::default()
            };
            smart_fill_at(&mut doc, paint, (30.0, 30.0), &context).expect("the fill runs");
            doc.layer(paint)
                .and_then(|layer| layer.as_raster())
                .map(|raster| raster.tiles.get_pixel(2, 30).a)
                .expect("the paint layer")
        };

        assert_ne!(
            outside_alpha(0),
            0,
            "without gap tolerance the fill leaks through the break"
        );
        assert_eq!(
            outside_alpha(6),
            0,
            "closing a 6 px gap keeps the fill inside the outline"
        );
    }

    fn app_for_new_project(name: &str, width: f32, height: f32, units: CutUnits) -> CutBearApp {
        CutBearApp {
            doc: None,
            doc_path: None,
            doc_sequence: 0,
            autosave: AutosaveState::disabled(),
            cut: CutBearState::standalone(),
            status: None,
            new_project: NewProjectDialog {
                open: true,
                name: name.to_string(),
                preset: CanvasPreset::Custom,
                width,
                height,
                units,
                resolution: CanvasResolution::Cut,
                error: None,
            },
            raster_import: RasterImportDialog::default(),
            pending_artwork: Vec::new(),
            artwork_batch: None,
            design: DesignTools::default(),
            canvas_tools: CanvasToolState::default(),
            queue: QueueStore::new(PathBuf::new()),
            spool: SpoolWatcher::new(None),
            print: PrintEndpoint::disabled(),
            recent: crate::recent::RecentFiles::disabled(),
            connect: None,
            ui: UiStore::disabled(),
            settings: UiSettings::default(),
            settings_open: false,
            about_open: false,
            panel_epoch: 0,
            sized_to_screen: true,
            view: AppView::Image,
            artwork_family: ArtworkFamily::default(),
            image_preview: ImagePreview::default(),
            canvas_view: CanvasViewOptions::default(),
        }
    }

    struct TempArtwork {
        dir: PathBuf,
        path: PathBuf,
    }

    impl TempArtwork {
        fn svg(label: &str, contents: &str) -> Self {
            Self::file(label, "svg", contents)
        }

        fn file(label: &str, extension: &str, contents: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "cutbear-add-artwork-{label}-{}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("create artwork test directory");
            let path = dir.join(format!("artwork.{extension}"));
            fs::write(&path, contents).expect("write artwork test file");
            Self { dir, path }
        }
    }

    impl Drop for TempArtwork {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn assert_close(actual: f32, expected: f32) {
        assert!(
            (actual - expected).abs() < 1.0e-3,
            "expected {expected}, got {actual}"
        );
    }

    #[test]
    fn opening_a_file_remembers_it_on_the_welcome_screen() {
        let artwork = TempArtwork::svg(
            "recent-open",
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="30"><rect width="40" height="30"/></svg>"#,
        );
        let root = std::env::temp_dir().join(format!("cutbear-recent-open-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let mut app = app_for_new_project("Recent", 4.0, 4.0, CutUnits::Inches);
        app.recent = crate::recent::RecentFiles::at(root.clone());

        assert!(app.open_path(&artwork.path));

        let remembered = app.recent.files();
        assert_eq!(remembered.len(), 1);
        assert!(
            remembered[0].ends_with("artwork.svg"),
            "the opened file leads the list: {remembered:?}"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn the_start_page_offers_the_three_ways_to_begin() {
        // 960 is the narrow panel the app is sized to on a 1024-wide display.
        for width in [960.0_f32, 1400.0] {
            let mut app = app_for_new_project("Start", 4.0, 4.0, CutUnits::Inches);
            let drawn = bar_text(width, |ui| {
                let _ = app.show_welcome(ui);
            });
            let text = drawn
                .iter()
                .map(|(_, text)| text.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            for expected in [
                "Start a sign",
                "New project",
                "Open project",
                "Load image",
                "Recent work",
                "Handoff & output",
            ] {
                assert!(
                    text.contains(expected),
                    "the start page at {width} is missing {expected:?}: {text}"
                );
            }
            for (rect, text) in &drawn {
                // The start page keeps a 20-point gutter on both sides.
                assert!(
                    rect.max.x <= width - 19.5,
                    "{text:?} runs past the right gutter at {width}: x {}..{}",
                    rect.min.x,
                    rect.max.x
                );
            }
        }
    }

    #[test]
    fn the_new_project_dialog_converts_its_size_into_the_current_units() {
        let mut app = app_for_new_project("Start", 4.0, 4.0, CutUnits::Inches);
        app.new_project = NewProjectDialog::default();
        app.settings.units = CutUnits::Inches;

        app.open_new_project_dialog();

        assert!(app.new_project.open);
        assert_eq!(app.new_project.units, CutUnits::Inches);
        assert!(
            (app.new_project.width - 18.0).abs() < 0.01,
            "457.2 mm is 18 in, got {}",
            app.new_project.width
        );
        assert!(
            (app.new_project.height - 12.0).abs() < 0.01,
            "304.8 mm is 12 in, got {}",
            app.new_project.height
        );

        // Opening the dialog again must not convert the already-inch values.
        let (width, height) = (app.new_project.width, app.new_project.height);
        app.new_project.open = false;
        app.open_new_project_dialog();
        assert_eq!(app.new_project.width, width);
        assert_eq!(app.new_project.height, height);
    }

    /// Picking a preset fills the canvas in the dialog's units and names a new
    /// canvas after it; a name the operator typed is kept.
    #[test]
    fn a_canvas_preset_sets_its_size_and_name() {
        let mut dialog = NewProjectDialog::default();
        assert_eq!(dialog.preset, CanvasPreset::SmallSign);
        assert_eq!(dialog.name, "Small sign");

        dialog.apply_preset(CanvasPreset::YardSign);
        assert_eq!(dialog.preset, CanvasPreset::YardSign);
        assert!((dialog.width - 457.2).abs() < 0.01, "{}", dialog.width);
        assert!((dialog.height - 609.6).abs() < 0.01, "{}", dialog.height);
        assert_eq!(dialog.name, "Yard sign");

        dialog.name = "Shop front".to_string();
        dialog.apply_preset(CanvasPreset::Decal);
        assert_eq!(dialog.name, "Shop front");
        assert!((dialog.width - 101.6).abs() < 0.01, "{}", dialog.width);

        // The same preset in inches keeps the real size.
        dialog.units = CutUnits::Inches;
        dialog.apply_preset(CanvasPreset::Banner);
        assert!((dialog.width - 24.0).abs() < 0.01, "{}", dialog.width);
        assert!((dialog.height - 48.0).abs() < 0.01, "{}", dialog.height);

        // Custom leaves the size alone.
        let (width, height) = (dialog.width, dialog.height);
        dialog.apply_preset(CanvasPreset::Custom);
        assert_eq!(dialog.preset, CanvasPreset::Custom);
        assert_eq!((dialog.width, dialog.height), (width, height));
    }

    /// The New Project window is a canvas setup: a preset picker, the live
    /// canvas, its size, the orientation, and the create actions.
    #[test]
    fn the_new_project_window_shows_the_canvas_setup() {
        let ctx = egui::Context::default();
        ctx.all_styles_mut(apply_text_styles);
        let rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), vec2(900.0, 900.0));
        let mut app = app_for_new_project("Start", 4.0, 4.0, CutUnits::Millimeters);
        app.new_project = NewProjectDialog::default();
        app.new_project.open = true;
        let input = egui::RawInput {
            screen_rect: Some(rect),
            ..Default::default()
        };
        // A window learns its size on its first frame, so measure it twice.
        let mut warmup = ctx.run_pass(input.clone(), |ctx| app.show_new_project_dialog(ctx));
        warmup.textures_delta.clear();
        let mut output = ctx.run_pass(input, |ctx| app.show_new_project_dialog(ctx));
        let labels: Vec<String> = output
            .shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                egui::Shape::Text(shape) => Some(shape.galley.text().to_string()),
                _ => None,
            })
            .collect();
        output.textures_delta.clear();

        for expected in [
            "Name",
            "Preset",
            "Width",
            "Detail",
            "Orientation",
            "Create",
            "Cancel",
        ] {
            assert!(
                labels.iter().any(|label| label == expected),
                "the canvas setup is missing {expected:?}: {labels:?}"
            );
        }
        assert!(
            labels.iter().any(|label| label.contains("Small sign")),
            "the canvas setup does not name its preset: {labels:?}"
        );
        assert!(
            labels
                .iter()
                .any(|label| label.contains("457.2 x 304.8 mm")),
            "the canvas preview does not show its size: {labels:?}"
        );
    }

    /// A new canvas is created at the preset's physical size and opens on the
    /// Image screen with the inspector on Layers.
    #[test]
    fn a_new_canvas_is_created_at_the_preset_size_on_the_image_screen() {
        let mut app = app_for_new_project("Start", 4.0, 4.0, CutUnits::Millimeters);
        app.new_project = NewProjectDialog::default();
        app.new_project.resolution = CanvasResolution::Cut;

        app.create_new_project();

        let doc = app.doc.as_ref().expect("a canvas");
        assert_eq!((doc.width, doc.height), (457, 305));
        assert_eq!(doc.dpi, 25.4);
        assert_eq!(doc.name, "Small sign");
        assert_eq!(app.view, AppView::Image);
        assert_eq!(app.design.current_tab(), InspectorTab::Layers);
    }

    /// The default canvas carries four pixels per millimetre, so photo detail
    /// survives the physical size instead of being shrunk to one pixel a
    /// millimetre.
    #[test]
    fn the_default_canvas_keeps_photo_detail() {
        let mut app = app_for_new_project("Start", 4.0, 4.0, CutUnits::Millimeters);
        app.new_project = NewProjectDialog::default();
        assert_eq!(app.new_project.resolution, CanvasResolution::Detail);

        app.create_new_project();

        let doc = app.doc.as_ref().expect("a canvas");
        assert_eq!((doc.width, doc.height), (1829, 1219));
        assert!((doc.dpi - 101.6).abs() < 0.01, "dpi {}", doc.dpi);
    }

    /// Every preset fits the default detail, so the picker never offers a
    /// canvas the guard would refuse.
    #[test]
    fn every_preset_fits_the_default_resolution() {
        for preset in CanvasPreset::ALL {
            let mut dialog = NewProjectDialog::default();
            dialog.apply_preset(preset);
            assert!(
                dialog.resolution_error().is_none(),
                "{} does not fit {}: {:?}",
                preset.label(),
                dialog.resolution.label(),
                dialog.resolution_error()
            );
        }
    }

    /// A large preset at a high resolution is refused instead of allocating an
    /// enormous canvas, and the dialog says why.
    #[test]
    fn a_canvas_beyond_the_pixel_budget_is_refused() {
        let mut dialog = NewProjectDialog::default();
        dialog.apply_preset(CanvasPreset::Banner);
        dialog.resolution = CanvasResolution::Photo;
        assert_eq!(dialog.canvas_px(), Some((4877, 9754)));
        assert!(
            dialog
                .resolution_error()
                .is_some_and(|error| error.contains("MP")),
            "unexpected error: {:?}",
            dialog.resolution_error()
        );

        // The same banner at the default detail fits.
        dialog.resolution = CanvasResolution::Detail;
        assert!(dialog.resolution_error().is_none());

        // The guard also refuses an edge past the canvas model's limit.
        dialog.apply_preset(CanvasPreset::Custom);
        dialog.width = 200.0;
        dialog.height = 3_000.0;
        dialog.resolution = CanvasResolution::Photo;
        assert!(
            dialog
                .resolution_error()
                .is_some_and(|error| error.contains("16384")),
            "unexpected error: {:?}",
            dialog.resolution_error()
        );

        let mut app = app_for_new_project("Start", 4.0, 4.0, CutUnits::Millimeters);
        app.new_project = dialog;
        app.create_new_project();
        assert!(app.doc.is_none());
        assert!(app.new_project.error.is_some());
    }

    /// A new project opens on the pixel canvas with the brush chosen, so the
    /// first drag paints instead of selecting or doing nothing.
    #[test]
    fn a_new_project_opens_ready_to_paint() {
        let mut app = app_for_new_project("Draw", 4.0, 4.0, CutUnits::Millimeters);
        app.create_new_project();

        assert_eq!(app.view, AppView::Image);
        assert_eq!(app.design.image_tool(), ImageTool::Brush);
        assert!(app.image_editor_open(), "the pixel canvas is up");

        let mut doc = app.doc.take().expect("a canvas");
        let mut paint = app.design.paint_context();
        paint.tool = ImageTool::Brush;
        let (x, y) = (doc.width as f32 * 0.5, doc.height as f32 * 0.5);
        let stroke = begin_image_stroke(&mut doc, (x, y), &paint)
            .expect("the new sheet is paintable without adding a layer first");
        stroke.finish(&mut doc);
        let pixel = doc
            .active_layer()
            .and_then(|layer| layer.as_raster())
            .expect("the raster layer")
            .tiles
            .get_pixel(x as i32, y as i32);
        assert_eq!(
            pixel.a, 255,
            "the first stroke leaves paint on the new sheet"
        );
        app.doc = Some(doc);
    }

    /// The rectangle the artwork canvas drew its texture into, read back from
    /// the frame so a test can press where the pixels actually are instead of
    /// guessing at the central panel's width.
    fn canvas_mesh_rect(output: &egui::FullOutput) -> Option<egui::Rect> {
        output
            .shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                egui::Shape::Mesh(mesh) => Some(mesh.calc_bounds()),
                _ => None,
            })
            .reduce(|a, b| a.union(b))
    }

    fn pointer_button(pos: egui::Pos2, pressed: bool) -> egui::Event {
        egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        }
    }

    /// Painting was dead because the shell sent the drag to the object canvas:
    /// the Image page showed pixels but the pointer hit the vector editor. This
    /// drives a real press, move, and release through the shell's canvas
    /// routing on a project that has just been created, and checks the active
    /// raster's pixels move.
    #[test]
    fn a_press_move_release_on_a_new_project_paints_the_active_raster() {
        let mut app = app_for_new_project("Paint", 20.0, 20.0, CutUnits::Millimeters);
        app.new_project.resolution = CanvasResolution::Detail;
        app.create_new_project();
        assert!(
            app.image_editor_open(),
            "a new project must open on the pixel canvas"
        );
        let colour = ColorRgba8::from_rgba(230, 40, 60, 255);
        app.design.set_paint_color(colour);
        let before_revision = app.doc.as_ref().expect("a canvas").history.revision();

        let ctx = egui::Context::default();
        ctx.all_styles_mut(apply_text_styles);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(1200.0, 900.0));
        let frame = |app: &mut CutBearApp, events: Vec<egui::Event>, time: f64| {
            ctx.begin_pass(egui::RawInput {
                screen_rect: Some(screen),
                time: Some(time),
                focused: true,
                events,
                ..Default::default()
            });
            let mut ui = egui::Ui::new(
                ctx.clone(),
                // The same id on every pass, so the canvas widget keeps its
                // drag state between the press, the move and the release.
                egui::Id::unique("cutbear canvas routing probe"),
                egui::UiBuilder::new().max_rect(screen),
            );
            let _ = app.show_canvas_panel(&mut ui);
            let mut output = ctx.end_pass();
            output.textures_delta.clear();
            canvas_mesh_rect(&output)
        };

        // The first frame lays the canvas out; the drag then hits that widget.
        let image_rect = frame(&mut app, Vec::new(), 1.0)
            .expect("the shell must draw the Image canvas's pixels, not the object canvas");
        let press = image_rect.center();
        let release = press + image_rect.size() * 0.2;
        frame(
            &mut app,
            vec![
                egui::Event::PointerMoved(press),
                pointer_button(press, true),
            ],
            2.0,
        );
        frame(&mut app, vec![egui::Event::PointerMoved(release)], 3.0);
        frame(&mut app, vec![pointer_button(release, false)], 4.0);

        let doc = app.doc.as_ref().expect("the canvas");
        let scale = image_rect.width() / doc.width as f32;
        let pixel_at = |at: egui::Pos2| {
            let x = ((at.x - image_rect.min.x) / scale).floor() as i32;
            let y = ((at.y - image_rect.min.y) / scale).floor() as i32;
            doc.layer(doc.active_layer_id)
                .and_then(|layer| layer.as_raster())
                .expect("the active raster")
                .tiles
                .get_pixel(x, y)
        };
        assert_eq!(
            pixel_at(press),
            colour,
            "the press must paint the active raster in the brush colour"
        );
        assert_eq!(
            pixel_at(release),
            colour,
            "the move must keep painting along the drag"
        );
        assert_eq!(
            pixel_at(image_rect.min + vec2(2.0, 2.0)).a,
            0,
            "the drag must not flood the rest of the sheet"
        );
        assert!(
            doc.history.revision() > before_revision,
            "the release must commit the stroke as one undo step"
        );
        assert!(
            app.image_preview.stroke.is_none(),
            "the released stroke must not stay live"
        );
    }

    /// Choosing the brush while type is selected gives the brush pixels to
    /// paint on rather than leaving the object canvas in place.
    #[test]
    fn choosing_the_brush_with_type_selected_adds_a_paint_layer() {
        let mut app = app_for_new_project("Draw", 4.0, 4.0, CutUnits::Millimeters);
        app.create_new_project();
        let doc = app.doc.as_mut().expect("a canvas");
        app.design
            .place_text_at(doc, [40.0, 40.0])
            .expect("type placed");
        app.choose_canvas_tool(CanvasTool::Type);
        assert_eq!(app.artwork_family, ArtworkFamily::Vector);
        assert!(!app.image_editor_open(), "type gets the object canvas");

        let before = app.doc.as_ref().expect("a canvas").layers.len();
        app.choose_image_tool(ImageTool::Brush);

        let doc = app.doc.as_ref().expect("a canvas");
        assert_eq!(app.artwork_family, ArtworkFamily::Raster);
        assert!(app.image_editor_open(), "the brush shows the pixel canvas");
        assert_eq!(doc.layers.len(), before + 1, "a paint layer was added");
        assert!(doc.active_layer().is_some_and(|layer| layer.is_raster()));
        assert!(
            app.status
                .as_deref()
                .is_some_and(|status| status.contains("pixels to paint")),
            "status: {:?}",
            app.status
        );
    }

    #[test]
    fn the_start_bar_names_the_three_ways_to_begin() {
        let mut app = app_for_new_project("Start", 4.0, 4.0, CutUnits::Inches);
        let mut request = WelcomeRequest::default();
        let drawn = bar_text(900.0, |ui| app.show_start_options(ui, &mut request));
        let text = drawn
            .iter()
            .map(|(_, text)| text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        for expected in [
            "Start",
            "New Project...",
            "Open Project...",
            "Load Image...",
        ] {
            assert!(text.contains(expected), "missing {expected:?}: {text}");
        }
    }

    /// A document with artwork and a text layer, so the layout probes exercise
    /// the rows that grow when the panels are narrow.
    fn probe_doc() -> CanvasDoc {
        let mut doc = CanvasDoc::new_blank("Panels", 120, 90, None);
        doc.dpi = 25.4;
        doc.add_vector_layer(
            "Square",
            VectorContent::Path {
                path: VectorPath::rectangle(10.0, 10.0, 40.0, 30.0, 0.0),
                fill: VectorFill::Solid(ColorRgba8::from_rgba(0, 0, 0, 255)),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        doc
    }

    /// A black square and a small red square: two colour jobs of very
    /// different sizes, so a shared cut area and a fitted one differ visibly.
    fn two_colour_probe_doc() -> CanvasDoc {
        let mut doc = CanvasDoc::new_blank("Two colours", 120, 120, None);
        doc.dpi = 25.4;
        doc.add_vector_layer(
            "Square",
            VectorContent::Path {
                path: VectorPath::rectangle(10.0, 10.0, 40.0, 30.0, 0.0),
                fill: VectorFill::Solid(ColorRgba8::from_rgba(0, 0, 0, 255)),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        doc.add_vector_layer(
            "Heart",
            VectorContent::Path {
                path: VectorPath::rectangle(70.0, 70.0, 20.0, 20.0, 0.0),
                fill: VectorFill::Solid(ColorRgba8::from_rgba(220, 30, 40, 255)),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        doc
    }

    /// Lays a panel out at `width` in a headless egui pass and returns whatever
    /// was drawn past that width. A row that does not fit shows up here either
    /// as clipped content or as a panel that widened itself to avoid wrapping.
    ///
    /// The panel is measured on the left edge even for the right-hand panel: a
    /// right panel would grow to the left, where this check cannot see it.
    fn panel_overflow(
        panel: egui::Panel,
        width: f32,
        content: impl FnOnce(&mut egui::Ui),
    ) -> Vec<String> {
        let ctx = egui::Context::default();
        ctx.all_styles_mut(apply_text_styles);
        let rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), vec2(width, 4000.0));
        ctx.begin_pass(egui::RawInput {
            screen_rect: Some(rect),
            ..Default::default()
        });
        let mut root = egui::Ui::new(
            ctx.clone(),
            egui::Id::unique("panel layout probe"),
            egui::UiBuilder::new().max_rect(rect),
        );
        panel
            .default_size(width)
            .min_size(width)
            .resizable(false)
            .show(&mut root, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("panel layout probe scroll")
                    .auto_shrink([false, false])
                    .show(ui, content);
            });
        let mut output = ctx.end_pass();
        assert!(
            output
                .shapes
                .iter()
                .any(|clipped| matches!(clipped.shape, egui::Shape::Text(_))),
            "the panel drew no text, so this probe measured nothing"
        );
        let mut overflow = Vec::new();
        for clipped in &output.shapes {
            let drawn = clipped.shape.visual_bounding_rect();
            if !drawn.is_finite() || drawn.max.x <= width + 0.5 {
                continue;
            }
            let what = match &clipped.shape {
                egui::Shape::Text(text) => format!("text {:?}", text.galley.text()),
                egui::Shape::LineSegment { .. } => "line".to_string(),
                other => format!("{other:?}").chars().take(60).collect(),
            };
            overflow.push(format!(
                "x {:.0}..{:.0} y {:.0}..{:.0}: {what}",
                drawn.min.x, drawn.max.x, drawn.min.y, drawn.max.y
            ));
        }
        overflow.sort();
        overflow.dedup();
        output.textures_delta.clear();
        overflow
    }

    /// Draws `bar` at `width` and returns every piece of text it painted, so a
    /// row that overlaps or runs out of the window is caught without a screen.
    fn bar_text(width: f32, mut bar: impl FnMut(&mut egui::Ui)) -> Vec<(egui::Rect, String)> {
        let ctx = egui::Context::default();
        ctx.all_styles_mut(apply_text_styles);
        let rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), vec2(width, 400.0));
        ctx.begin_pass(egui::RawInput {
            screen_rect: Some(rect),
            ..Default::default()
        });
        let mut root = egui::Ui::new(
            ctx.clone(),
            egui::Id::unique("shell bar probe"),
            egui::UiBuilder::new().max_rect(rect),
        );
        bar(&mut root);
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

    /// The menu row must stay inside the window and must never stack its labels
    /// on top of each other, including the right-aligned document readout.
    #[test]
    fn the_menu_bar_fits_and_never_stacks() {
        for width in [860.0_f32, 1400.0] {
            let mut app = app_for_new_project("Header", 4.0, 4.0, CutUnits::Inches);
            app.doc = Some(probe_doc());
            app.doc_path = Some(PathBuf::from("/tmp/uranus.rpsd"));
            let drawn = bar_text(width, |ui| {
                let _ = app.show_menu_bar(ui);
            });
            assert!(!drawn.is_empty(), "the menu bar drew no text at {width}");
            let labels: Vec<&str> = drawn.iter().map(|(_, text)| text.as_str()).collect();
            for expected in [
                "File", "Edit", "Image", "Layer", "Select", "Filter", "View", "Help",
            ] {
                assert!(
                    labels.iter().any(|label| label.starts_with(expected)),
                    "the {expected} menu is missing at {width}: {labels:?}"
                );
            }
            for (index, (left, left_text)) in drawn.iter().enumerate() {
                assert!(
                    left.max.x <= width + 0.5,
                    "{left_text:?} runs past {width}: x {}..{}",
                    left.min.x,
                    left.max.x
                );
                for (right, right_text) in drawn.iter().skip(index + 1) {
                    let overlap = left.intersect(*right);
                    assert!(
                        overlap.width() <= 2.0 || overlap.height() <= 2.0,
                        "{left_text:?} overlaps {right_text:?} at {width}: {:?}",
                        overlap
                    );
                }
            }
        }
    }

    /// The options row carries a full sentence, four actions, and a truncated
    /// status at laptop width; none of it may leave the row or overlap.
    #[test]
    fn the_options_bar_fits_and_never_stacks() {
        for view in [AppView::Image, AppView::Cut] {
            for width in [960.0_f32, 1400.0] {
                let mut app = app_for_new_project("Options", 4.0, 4.0, CutUnits::Inches);
                app.doc = Some(probe_doc());
                app.view = view;
                app.status = Some(format!(
                    "Opened {}.eps with a companion PostScript file and two layers; the cutter path \
                     covers every visible vector layer.",
                    "a".repeat(40)
                ));
                let drawn = bar_text(width, |ui| {
                    let _ = app.show_options_bar(ui);
                });
                assert!(
                    !drawn.is_empty(),
                    "the options bar drew no text at {width} in {view:?}"
                );
                for (left, left_text) in &drawn {
                    assert!(
                        left.max.x <= width + 0.5,
                        "{left_text:?} runs past {width}: x {}..{}",
                        left.min.x,
                        left.max.x
                    );
                }
            }
        }
    }

    /// The artwork options row must show the actual brush controls and the
    /// deliberate exit into cutting, not a generic editor row.
    #[test]
    fn the_artwork_options_show_brush_controls_and_finish_to_cut() {
        let mut app = app_for_new_project("Brush bar", 4.0, 4.0, CutUnits::Inches);
        let mut doc = probe_doc();
        let id = doc.add_raster_layer("Photo");
        doc.active_layer_id = id;
        app.doc = Some(doc);
        app.view = AppView::Image;
        app.design.open_tab(InspectorTab::Image);
        app.design
            .set_image_tool(crate::design_tools::ImageTool::Brush);

        for width in [960.0_f32, 1400.0] {
            let drawn = bar_text(width, |ui| {
                let _ = app.show_options_bar(ui);
            });
            let labels: Vec<&str> = drawn.iter().map(|(_, text)| text.as_str()).collect();
            for expected in [
                "Artwork",
                "Brush",
                "Hard Round",
                "Hardness",
                "Opacity",
                "Send to cut →",
            ] {
                assert!(
                    labels.iter().any(|label| label.starts_with(expected)),
                    "the artwork options are missing {expected:?} at {width}: {labels:?}"
                );
            }
            for (rect, text) in &drawn {
                assert!(
                    rect.max.x <= width + 0.5,
                    "{text:?} runs past {width}: x {}..{}",
                    rect.min.x,
                    rect.max.x
                );
            }
        }
    }

    /// The Image screen hands the design to the Cut screen from every inspector
    /// page, not only the pixel canvas.
    #[test]
    fn every_image_page_sends_the_design_to_cut() {
        for tab in InspectorTab::ALL {
            let mut app = app_for_new_project("Handoff", 4.0, 4.0, CutUnits::Inches);
            app.doc = Some(probe_doc());
            app.view = AppView::Image;
            app.design.open_tab(tab);
            let drawn = bar_text(1400.0, |ui| {
                let _ = app.show_options_bar(ui);
            });
            let labels: Vec<&str> = drawn.iter().map(|(_, text)| text.as_str()).collect();
            assert!(
                labels
                    .iter()
                    .any(|label| label.starts_with("Send to cut →")),
                "the {} page has no handoff to Cut: {labels:?}",
                tab.label()
            );
        }
    }

    /// A long project name may clip, but the Image and Cut screen tabs must stay
    /// on-screen and readable.
    #[test]
    fn the_document_tab_keeps_its_switches_visible() {
        for width in [760.0_f32, 960.0, 1400.0] {
            let mut app = app_for_new_project("Tabs", 4.0, 4.0, CutUnits::Inches);
            let mut doc = probe_doc();
            doc.name = format!("{}.svg", "very-long-sign-name-".repeat(8));
            app.doc = Some(doc);
            let drawn = bar_text(width, |ui| {
                let _ = app.show_document_tabs(ui);
            });
            let labels: Vec<&str> = drawn.iter().map(|(_, text)| text.as_str()).collect();
            for expected in ["Image", "Cut"] {
                assert!(
                    labels.contains(&expected),
                    "the {expected} switch is missing at {width}: {labels:?}"
                );
            }
            for (left, left_text) in &drawn {
                assert!(
                    left.max.x <= width + 0.5,
                    "{left_text:?} runs past {width}: x {}..{}",
                    left.min.x,
                    left.max.x
                );
            }
        }
    }

    #[test]
    fn every_inspector_tab_fits_the_minimum_width() {
        for tab in InspectorTab::ALL {
            let mut doc = probe_doc();
            let mut cut = CutBearState::default();
            let mut design = DesignTools::default();
            design.open_tab(tab);
            let overflow = panel_overflow(
                egui::Panel::left(format!("probe_design_{}", tab.label())),
                DESIGN_PANEL_MIN_WIDTH,
                |ui| {
                    design.show(ui, &mut doc, &mut cut);
                },
            );
            assert!(
                overflow.is_empty(),
                "the {} inspector does not fit {DESIGN_PANEL_MIN_WIDTH} points: {overflow:#?}",
                tab.label()
            );
        }
    }

    #[test]
    fn the_inspector_tabs_have_distinct_labels_and_hints() {
        let mut labels = Vec::new();
        for tab in InspectorTab::ALL {
            assert!(!tab.label().is_empty());
            assert!(!tab.hint().is_empty());
            labels.push(tab.label());
        }
        labels.sort_unstable();
        labels.dedup();
        assert_eq!(labels.len(), InspectorTab::ALL.len());
    }

    /// The Image page is the widest set of controls, so it gets its own fit
    /// probe with a real raster active rather than the vector-only probe.
    #[test]
    fn the_image_page_fits_the_minimum_width() {
        let mut doc = probe_doc();
        let id = doc.add_raster_layer("Photo");
        let raster = doc
            .layer_mut(id)
            .and_then(|layer| layer.as_raster_mut())
            .expect("a raster layer");
        for y in 0..30 {
            for x in 0..30 {
                raster
                    .tiles
                    .set_pixel(x, y, ColorRgba8::from_rgba(220, 120, 40, 255));
            }
        }
        doc.active_layer_id = id;
        let mut cut = CutBearState::default();
        let mut design = DesignTools::default();
        design.open_tab(InspectorTab::Image);
        let overflow = panel_overflow(
            egui::Panel::left("probe_image_page"),
            DESIGN_PANEL_MIN_WIDTH,
            |ui| {
                design.show(ui, &mut doc, &mut cut);
            },
        );
        assert!(
            overflow.is_empty(),
            "the Image inspector does not fit {DESIGN_PANEL_MIN_WIDTH} points: {overflow:#?}"
        );
    }

    #[test]
    fn the_image_preview_decodes_transparent_pixels() {
        let mut doc = CanvasDoc::new_blank("Preview", 40, 30, None);
        let id = doc.add_raster_layer("Photo");
        let raster = doc
            .layer_mut(id)
            .and_then(|layer| layer.as_raster_mut())
            .expect("a raster layer");
        for y in 4..7 {
            for x in 5..9 {
                let color = if x == 6 && y == 5 {
                    ColorRgba8::TRANSPARENT
                } else {
                    ColorRgba8::from_rgba(240, 20, 10, 255)
                };
                raster.tiles.set_pixel(x, y, color);
            }
        }

        let bounds = raster_non_empty_bounds(
            doc.layer(id)
                .and_then(|layer| layer.as_raster())
                .expect("the raster layer"),
        )
        .expect("the image has pixels");
        let image = raster_preview_image(&doc, id, bounds).expect("the preview decodes");

        assert_eq!(image.resolution(), [4, 3]);
        let opaque = image.pixels()[0];
        assert_eq!((opaque.r(), opaque.g(), opaque.b()), (240, 20, 10));
        let clear = image.pixels()[5];
        assert_eq!(clear.a(), 0);
        assert!(raster_preview_image(&doc, id, bounds).is_some());
    }

    #[test]
    fn an_ordinary_photo_keeps_native_pixels_in_the_editor_preview() {
        assert_eq!(preview_step_for(4000, 3000, IMAGE_PREVIEW_MAX_PIXELS), 1);
        assert_eq!(
            preview_step_for(6000, 4000, IMAGE_PREVIEW_MAX_PIXELS),
            1,
            "24 MP still fits native"
        );
        assert_eq!(
            preview_step_for(6000, 4000, PAINT_PREVIEW_MAX_PIXELS),
            3,
            "a live stroke reduces a 24 MP photo before uploading it"
        );
        assert_eq!(
            preview_step_for(4000, 3000, PAINT_PREVIEW_MAX_PIXELS),
            2,
            "a 12 MP photo paints through a 3 MP proxy"
        );
        assert_eq!(
            preview_step_for(8000, 6000, IMAGE_PREVIEW_MAX_PIXELS),
            2,
            "larger images use a whole step"
        );
        assert_eq!(
            preview_step_for(20_000, 10_000, IMAGE_PREVIEW_MAX_PIXELS),
            3
        );
    }

    #[test]
    fn ruler_steps_are_readable_at_fit_and_native_zoom() {
        // 4 px/mm at 102 dpi, fitted at 0.63 and at 100%.
        assert_eq!(
            ruler_step_units(2.53),
            20.0,
            "a fitted mm ruler labels 20 mm"
        );
        assert_eq!(ruler_step_units(4.02), 20.0, "100% still reads 20 mm");
        // 102 px/in, fitted and native. The old fixed list jumped to 2 in and
        // left the ruler with almost no labels.
        assert_eq!(
            ruler_step_units(64.3),
            1.0,
            "a fitted inch ruler labels 1 in"
        );
        assert!(
            (ruler_step_units(102.0) - 0.5).abs() < 1.0e-4,
            "100% labels every half inch"
        );

        for points_per_unit in [2.53, 4.02, 64.3, 102.0, 12.0, 250.0] {
            let spacing = ruler_step_units(points_per_unit) * points_per_unit;
            assert!(
                (35.0..=105.0).contains(&spacing),
                "labels stay between 35 and 105 points apart, got {spacing} for {points_per_unit}"
            );
        }
    }

    #[test]
    fn a_guide_is_found_only_near_its_line() {
        let mut doc = CanvasDoc::new_blank("Guides", 100, 80, None);
        let horizontal = doc.add_guide(GuideAxis::Horizontal, 30.0);
        let vertical = doc.add_guide(GuideAxis::Vertical, 50.0);
        let image_rect = egui::Rect::from_min_size(pos2(10.0, 20.0), vec2(200.0, 160.0));
        let scale = 2.0;

        let near = guide_near(&doc, pos2(120.0, 20.0 + 60.0 + 3.0), image_rect, scale)
            .expect("three points below the horizontal guide");
        assert_eq!(near.id, horizontal);
        let near = guide_near(&doc, pos2(10.0 + 100.0 - 4.0, 100.0), image_rect, scale)
            .expect("four points left of the vertical guide");
        assert_eq!(near.id, vertical);
        assert!(
            guide_near(&doc, pos2(120.0, 100.0), image_rect, scale).is_none(),
            "a point away from both guides must not grab one"
        );
        assert!(CanvasViewOptions::default().guides);
    }

    #[test]
    fn an_image_drag_becomes_a_rectangular_selection() {
        let mut doc = CanvasDoc::new_blank("Selection", 120, 90, None);
        let bounds = PixelRect::new(0, 0, 120, 90);

        let changed = apply_image_marquee(
            &mut doc,
            [10.2, 20.6],
            [40.1, 60.2],
            SelectionOp::Replace,
            bounds,
        );

        assert!(changed);
        let selected = doc.selection.bounds();
        assert_eq!(
            (selected.x, selected.y, selected.w, selected.h),
            (10, 20, 31, 41)
        );
        assert!(doc.undo(), "the selection is one undo step");
        assert!(doc.selection.is_empty());
    }

    #[test]
    fn a_brush_stroke_paints_live_and_finishes_as_one_undo_step() {
        let mut doc = CanvasDoc::new_blank("Brush", 64, 48, None);
        let id = doc.active_layer_id;
        let mut paint = ImagePaintContext {
            tool: ImageTool::Brush,
            color: ColorRgba8::from_rgba(230, 40, 20, 255),
            ..ImagePaintContext::default()
        };
        paint.brush.diameter = 12.0;
        paint.brush.hardness = 1.0;
        paint.brush.opacity = 1.0;
        paint.brush.flow = 1.0;

        let mut stroke = begin_image_stroke(&mut doc, (24.0, 24.0), &paint)
            .expect("the brush starts on the raster layer");
        stroke.continue_to(&mut doc, (40.0, 24.0));
        let mut preview = ImagePreview {
            stroke: Some(stroke),
            live_revision: 3,
            ..ImagePreview::default()
        };
        assert!(preview.finish_stroke(&mut doc));

        let pixel = doc
            .layer(id)
            .and_then(|layer| layer.as_raster())
            .expect("the raster layer")
            .tiles
            .get_pixel(24, 24);
        assert_eq!(pixel, ColorRgba8::from_rgba(230, 40, 20, 255));
        assert_eq!(preview.live_revision, 4);
        assert_eq!(doc.history.revision(), 1);
        assert!(doc.undo());
        let cleared = doc
            .layer(id)
            .and_then(|layer| layer.as_raster())
            .expect("the raster layer")
            .tiles
            .get_pixel(24, 24);
        assert_eq!(cleared, ColorRgba8::TRANSPARENT);
    }

    #[test]
    fn a_transparent_layer_can_take_its_first_brush_dab() {
        let mut doc = CanvasDoc::new_blank("First dab", 64, 48, None);
        let id = doc.active_layer_id;
        assert!(
            doc.layer(id)
                .and_then(|layer| layer.as_raster())
                .and_then(raster_non_empty_bounds)
                .is_none(),
            "the new layer starts with no content bounds"
        );
        let paint = ImagePaintContext {
            tool: ImageTool::Brush,
            color: ColorRgba8::from_rgba(240, 120, 20, 255),
            ..ImagePaintContext::default()
        };

        let stroke = begin_image_stroke(&mut doc, (24.0, 24.0), &paint)
            .expect("the empty sheet is still paintable");
        stroke.finish(&mut doc);

        assert!(
            doc.layer(id)
                .and_then(|layer| layer.as_raster())
                .and_then(raster_non_empty_bounds)
                .is_some(),
            "the first dab gives the layer a content bound"
        );
    }

    #[test]
    fn a_stroke_outside_the_selection_is_refused() {
        let mut doc = CanvasDoc::new_blank("Selection brush", 64, 48, None);
        doc.apply_marquee(
            MarqueeMode::Rectangular,
            PixelRect::new(0, 0, 16, 16),
            SelectionOp::Replace,
        );
        let paint = ImagePaintContext {
            tool: ImageTool::Brush,
            ..ImagePaintContext::default()
        };

        assert!(
            begin_image_stroke(&mut doc, (32.0, 24.0), &paint).is_none(),
            "a click outside the selection must not create an empty brush step"
        );
        assert!(
            begin_image_stroke(&mut doc, (8.0, 8.0), &paint).is_some(),
            "the brush still starts inside the selection"
        );
    }

    #[test]
    fn fill_and_eraser_edit_the_active_raster_in_undoable_steps() {
        let mut doc = CanvasDoc::new_blank(
            "Fill and erase",
            32,
            24,
            Some(ColorRgba8::from_rgba(250, 250, 250, 255)),
        );
        let id = doc.active_layer_id;
        let mut paint = ImagePaintContext {
            tool: ImageTool::Fill,
            color: ColorRgba8::from_rgba(20, 90, 220, 255),
            ..ImagePaintContext::default()
        };
        assert!(fill_image_at(&mut doc, (16.0, 12.0), &paint));
        assert_eq!(
            doc.layer(id)
                .and_then(|layer| layer.as_raster())
                .expect("the raster layer")
                .tiles
                .get_pixel(16, 12),
            ColorRgba8::from_rgba(20, 90, 220, 255)
        );
        assert!(doc.undo());

        paint.tool = ImageTool::Eraser;
        paint.brush.diameter = 8.0;
        paint.brush.hardness = 1.0;
        let stroke = begin_image_stroke(&mut doc, (16.0, 12.0), &paint)
            .expect("the eraser starts on the raster layer");
        stroke.finish(&mut doc);
        assert_eq!(
            doc.layer(id)
                .and_then(|layer| layer.as_raster())
                .expect("the raster layer")
                .tiles
                .get_pixel(16, 12)
                .a,
            0,
            "the eraser lifted the pixel's alpha"
        );
        assert!(doc.undo());
        assert_eq!(
            doc.layer(id)
                .and_then(|layer| layer.as_raster())
                .expect("the raster layer")
                .tiles
                .get_pixel(16, 12),
            ColorRgba8::from_rgba(250, 250, 250, 255)
        );
    }

    #[test]
    fn marquee_points_and_zoom_pan_stay_inside_the_image() {
        let bounds = PixelRect::new(20, 30, 100, 80);
        let image = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(200.0, 160.0));

        assert_eq!(
            image_source_pos(pos2(0.0, 0.0), image, bounds, 2.0),
            [20.0, 30.0]
        );
        assert_eq!(
            image_source_pos(pos2(40.0, 60.0), image, bounds, 2.0),
            [40.0, 60.0]
        );
        assert_eq!(
            image_screen_pos([40.0, 60.0], image, bounds, 2.0),
            pos2(40.0, 60.0)
        );
        assert_eq!(
            marquee_pixel_rect([20.0, 30.0], [120.0, 110.0], bounds),
            PixelRect::new(20, 30, 100, 80)
        );
        let area = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 300.0));
        let pan = clamp_image_pan(vec2(10_000.0, 10_000.0), vec2(200.0, 100.0), area);
        assert_eq!(pan, vec2(260.0, 160.0));
    }

    #[test]
    fn the_image_page_paints_an_uploaded_pixel_texture() {
        let mut doc = probe_doc();
        let id = doc.add_raster_layer("Photo");
        let raster = doc
            .layer_mut(id)
            .and_then(|layer| layer.as_raster_mut())
            .expect("a raster layer");
        for y in 0..30 {
            for x in 0..30 {
                raster
                    .tiles
                    .set_pixel(x, y, ColorRgba8::from_rgba(20, 160, 220, 255));
            }
        }
        doc.active_layer_id = id;

        let ctx = egui::Context::default();
        ctx.all_styles_mut(apply_text_styles);
        let rect = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(600.0, 420.0));
        ctx.begin_pass(egui::RawInput {
            screen_rect: Some(rect),
            ..Default::default()
        });
        let mut root = egui::Ui::new(
            ctx.clone(),
            egui::Id::unique("image page probe"),
            egui::UiBuilder::new().max_rect(rect),
        );
        let mut preview = ImagePreview::default();
        let bounds = doc
            .layer(id)
            .and_then(|layer| layer.as_raster())
            .and_then(raster_non_empty_bounds);
        paint_image_editor(
            &mut root,
            &mut doc,
            ImageCanvasFrame {
                document_epoch: 1,
                content_bounds: bounds,
                preview: LiveImagePreview::default(),
                units: CutUnits::Millimeters,
                view: &mut CanvasViewOptions::default(),
            },
            ImagePaintContext::default(),
            &mut preview,
        );
        let mut output = ctx.end_pass();

        assert!(
            output
                .shapes
                .iter()
                .any(|clipped| matches!(clipped.shape, egui::Shape::Mesh(_))),
            "the image page drew no texture mesh"
        );
        assert!(
            !output.textures_delta.set.is_empty(),
            "the image page uploaded no texture"
        );
        output.textures_delta.clear();
        assert!(preview.texture.is_some());
        assert_eq!(
            preview.key.as_ref().map(|key| key.bounds),
            Some(PixelRect::new(0, 0, 120, 90)),
            "the artwork canvas covers the whole sheet, not just the painted square"
        );
    }

    /// Painting must not change the canvas rectangle when the layer's tight
    /// content bounds appear or disappear. Both frames build their texture from
    /// the same document rectangle.
    #[test]
    fn the_artwork_canvas_includes_vectors_and_layer_opacity() {
        let mut doc = CanvasDoc::new_blank("Composite features", 64, 48, None);
        let photo = doc.add_raster_layer("Photo");
        let raster = doc
            .layer_mut(photo)
            .and_then(|layer| layer.as_raster_mut())
            .expect("the photo layer");
        for y in 0..48 {
            for x in 0..64 {
                raster
                    .tiles
                    .set_pixel(x, y, ColorRgba8::from_rgba(220, 30, 30, 255));
            }
        }
        let vector = doc.add_vector_layer(
            "Square",
            VectorContent::Path {
                path: VectorPath::rectangle(8.0, 8.0, 20.0, 20.0, 0.0),
                fill: VectorFill::Solid(ColorRgba8::from_rgba(20, 60, 220, 255)),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        doc.active_layer_id = photo;
        let sheet = PixelRect::new(0, 0, 64, 48);

        let image = raster_preview_image(&doc, photo, sheet).expect("a vector composite");
        let square = image.pixels()[(16 * 64 + 16) as usize];
        assert_eq!(
            (square.r(), square.g(), square.b()),
            (20, 60, 220),
            "the Image page must show vector layers above the active raster"
        );

        let behind = image.pixels()[(40 * 64 + 50) as usize];
        assert_eq!((behind.r(), behind.g(), behind.b()), (220, 30, 30));
        if let Some(layer) = doc.layer_mut(vector) {
            layer.opacity = 0.5;
        }
        let image = raster_preview_image(&doc, photo, sheet).expect("a translucent composite");
        let square = image.pixels()[(16 * 64 + 16) as usize];
        assert!(
            square.r() > 20 && square.r() < 220 && square.b() > 20 && square.b() < 220,
            "layer opacity must blend the vector over the photo, got {square:?}"
        );
    }

    #[test]
    fn an_empty_active_paint_layer_is_called_out_before_layout() {
        let mut app = app_for_new_project("Paint warning", 4.0, 4.0, CutUnits::Inches);
        let mut doc = CanvasDoc::new_blank("Paint warning", 64, 48, None);
        let photo = doc.add_raster_layer("Photo");
        let raster = doc
            .layer_mut(photo)
            .and_then(|layer| layer.as_raster_mut())
            .expect("the photo layer");
        raster
            .tiles
            .set_pixel(10, 10, ColorRgba8::from_rgba(10, 10, 10, 255));
        let paint_layer = doc.add_raster_layer("Paint 1");
        doc.active_layer_id = paint_layer;
        app.doc = Some(doc);
        app.design.open_tab(InspectorTab::Image);

        assert!(
            app.active_raster_cut_is_empty(),
            "a new blank paint layer cannot trace into a cut"
        );
        let raster = app
            .doc
            .as_mut()
            .and_then(|doc| doc.layer_mut(paint_layer))
            .and_then(|layer| layer.as_raster_mut())
            .expect("the paint layer");
        raster
            .tiles
            .set_pixel(10, 10, ColorRgba8::from_rgba(10, 10, 10, 255));
        assert!(
            !app.active_raster_cut_is_empty(),
            "once the paint layer has pixels the warning goes away"
        );
    }

    #[test]
    fn the_artwork_canvas_shows_a_paint_layer_over_the_photo_beneath_it() {
        let mut doc = CanvasDoc::new_blank("Composite", 64, 48, None);
        let photo = doc.add_raster_layer("Photo");
        let raster = doc
            .layer_mut(photo)
            .and_then(|layer| layer.as_raster_mut())
            .expect("the photo layer");
        for y in 0..48 {
            for x in 0..64 {
                raster
                    .tiles
                    .set_pixel(x, y, ColorRgba8::from_rgba(220, 30, 30, 255));
            }
        }
        let paint_layer = doc.add_raster_layer("Paint 1");
        doc.active_layer_id = paint_layer;
        let sheet = PixelRect::new(0, 0, 64, 48);

        let image = raster_preview_image(&doc, paint_layer, sheet).expect("a composite texture");
        let center = image.pixels()[(24 * 64 + 32) as usize];
        assert_eq!(
            (center.r(), center.g(), center.b(), center.a()),
            (220, 30, 30, 255),
            "the empty paint layer must reveal the photo beneath it, not a checkerboard"
        );

        let paint = ImagePaintContext {
            tool: ImageTool::Brush,
            color: ColorRgba8::from_rgba(20, 80, 230, 255),
            ..ImagePaintContext::default()
        };
        begin_image_stroke(&mut doc, (32.0, 24.0), &paint)
            .expect("a paint dab")
            .finish(&mut doc);
        let image = raster_preview_image(&doc, paint_layer, sheet).expect("a painted texture");
        let center = image.pixels()[(24 * 64 + 32) as usize];
        assert_eq!(
            (center.r(), center.g(), center.b(), center.a()),
            (20, 80, 230, 255),
            "the stroke paints over the photo in the composite canvas"
        );
        let corner = image.pixels()[0];
        assert_eq!(
            (corner.r(), corner.g(), corner.b(), corner.a()),
            (220, 30, 30, 255),
            "untouched pixels still show the photo"
        );
    }

    #[test]
    fn a_live_preview_maps_over_the_content_inside_the_full_sheet() {
        let sheet = PixelRect::new(0, 0, 120, 90);
        let image = egui::Rect::from_min_size(pos2(10.0, 20.0), vec2(240.0, 180.0));
        let content = PixelRect::new(20, 10, 40, 30);

        assert_eq!(
            image_sub_rect(content, sheet, image, 2.0),
            egui::Rect::from_min_max(pos2(50.0, 40.0), pos2(130.0, 100.0)),
            "content pixels keep their document-space position under the sheet"
        );
    }

    #[test]
    fn the_artwork_viewport_stays_on_the_whole_sheet_across_the_first_dab() {
        let mut doc = CanvasDoc::new_blank("Viewport", 120, 90, None);
        let id = doc.add_raster_layer("Paint");
        doc.active_layer_id = id;

        let rect = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(600.0, 420.0));
        let ctx = egui::Context::default();
        ctx.all_styles_mut(apply_text_styles);
        let mut cache = ImagePreview::default();

        ctx.begin_pass(egui::RawInput {
            screen_rect: Some(rect),
            ..Default::default()
        });
        let mut root = egui::Ui::new(
            ctx.clone(),
            egui::Id::unique("empty artwork viewport"),
            egui::UiBuilder::new().max_rect(rect),
        );
        paint_image_editor(
            &mut root,
            &mut doc,
            ImageCanvasFrame {
                document_epoch: 1,
                content_bounds: None,
                preview: LiveImagePreview::default(),
                units: CutUnits::Millimeters,
                view: &mut CanvasViewOptions::default(),
            },
            ImagePaintContext {
                tool: ImageTool::Brush,
                ..ImagePaintContext::default()
            },
            &mut cache,
        );
        let mut output = ctx.end_pass();
        output.textures_delta.clear();
        assert_eq!(
            cache.key.as_ref().map(|key| key.bounds),
            Some(PixelRect::new(0, 0, 120, 90))
        );

        let paint = ImagePaintContext {
            tool: ImageTool::Brush,
            ..ImagePaintContext::default()
        };
        let stroke = begin_image_stroke(&mut doc, (60.0, 45.0), &paint).expect("a first dab");
        stroke.finish(&mut doc);
        let content = doc
            .layer(id)
            .and_then(|layer| layer.as_raster())
            .and_then(raster_non_empty_bounds);
        assert!(content.is_some(), "the dab created tight content bounds");

        ctx.begin_pass(egui::RawInput {
            screen_rect: Some(rect),
            ..Default::default()
        });
        let mut root = egui::Ui::new(
            ctx.clone(),
            egui::Id::unique("painted artwork viewport"),
            egui::UiBuilder::new().max_rect(rect),
        );
        paint_image_editor(
            &mut root,
            &mut doc,
            ImageCanvasFrame {
                document_epoch: 1,
                content_bounds: content,
                preview: LiveImagePreview::default(),
                units: CutUnits::Millimeters,
                view: &mut CanvasViewOptions::default(),
            },
            paint,
            &mut cache,
        );
        let mut output = ctx.end_pass();
        output.textures_delta.clear();
        assert_eq!(
            cache.key.as_ref().map(|key| key.bounds),
            Some(PixelRect::new(0, 0, 120, 90)),
            "the first dab must not re-fit the canvas to the new ink bounds"
        );
    }

    #[test]
    fn the_image_page_draws_the_live_preview_document() {
        let mut doc = probe_doc();
        let id = doc.add_raster_layer("Photo");
        let raster = doc
            .layer_mut(id)
            .and_then(|layer| layer.as_raster_mut())
            .expect("a raster layer");
        for y in 0..30 {
            for x in 0..30 {
                raster
                    .tiles
                    .set_pixel(x, y, ColorRgba8::from_rgba(200, 20, 20, 255));
            }
        }
        doc.active_layer_id = id;
        let mut preview_doc = doc.clone();
        let raster = preview_doc
            .layer_mut(id)
            .and_then(|layer| layer.as_raster_mut())
            .expect("the preview raster");
        for y in 0..30 {
            for x in 0..30 {
                raster
                    .tiles
                    .set_pixel(x, y, ColorRgba8::from_rgba(20, 20, 200, 255));
            }
        }

        let ctx = egui::Context::default();
        ctx.all_styles_mut(apply_text_styles);
        let rect = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(600.0, 420.0));
        let mut cache = ImagePreview::default();
        let bounds = doc
            .layer(id)
            .and_then(|layer| layer.as_raster())
            .and_then(raster_non_empty_bounds);

        ctx.begin_pass(egui::RawInput {
            screen_rect: Some(rect),
            ..Default::default()
        });
        let mut root = egui::Ui::new(
            ctx.clone(),
            egui::Id::unique("live image preview"),
            egui::UiBuilder::new().max_rect(rect),
        );
        paint_image_editor(
            &mut root,
            &mut doc,
            ImageCanvasFrame {
                document_epoch: 1,
                content_bounds: bounds,
                preview: LiveImagePreview::default(),
                units: CutUnits::Millimeters,
                view: &mut CanvasViewOptions::default(),
            },
            ImagePaintContext::default(),
            &mut cache,
        );
        let mut first = ctx.end_pass();
        first.textures_delta.clear();
        // A marquee pushes a history entry. While the preview document is on
        // screen that must not re-decode the old texture before the next
        // preview frame arrives.
        doc.select_all();
        assert!(doc.history.revision() > 0);

        ctx.begin_pass(egui::RawInput {
            screen_rect: Some(rect),
            ..Default::default()
        });
        let mut root = egui::Ui::new(
            ctx.clone(),
            egui::Id::unique("live image preview"),
            egui::UiBuilder::new().max_rect(rect),
        );
        paint_image_editor(
            &mut root,
            &mut doc,
            ImageCanvasFrame {
                document_epoch: 1,
                content_bounds: bounds,
                preview: LiveImagePreview {
                    document: Some(&preview_doc),
                    bounds: Some(PixelRect::new(0, 0, 15, 15)),
                    revision: 1,
                },
                units: CutUnits::Millimeters,
                view: &mut CanvasViewOptions::default(),
            },
            ImagePaintContext::default(),
            &mut cache,
        );
        let mut output = ctx.end_pass();
        assert_eq!(cache.key.as_ref().map(|key| key.preview), Some(1));
        assert_eq!(
            cache.key.as_ref().map(|key| key.revision),
            Some(0),
            "a preview texture is keyed by its own revision, not the selection history"
        );
        let texture = cache.texture.as_ref().expect("the preview texture");
        assert_eq!(
            texture.resolution(),
            [120, 90],
            "a full-size preview document is composited across the whole sheet"
        );
        let delta = output
            .textures_delta
            .set
            .iter()
            .find(|(id, _)| **id == texture.id())
            .map(|(_, deltas)| &deltas[0])
            .expect("the preview upload");
        #[allow(irrefutable_let_patterns)]
        let egui::ImageData::Color(image) = &delta.image;
        assert_eq!(
            image.pixels().first().map(|pixel| pixel.to_array()),
            Some([20, 20, 200, 255]),
            "the canvas must upload the preview document's composite, not the committed one"
        );
        output.textures_delta.clear();
    }

    #[test]
    fn the_image_preview_is_scoped_to_its_document() {
        let mut doc = probe_doc();
        let id = doc.add_raster_layer("Photo");
        let raster = doc
            .layer_mut(id)
            .and_then(|layer| layer.as_raster_mut())
            .expect("a raster layer");
        for y in 0..30 {
            for x in 0..30 {
                raster
                    .tiles
                    .set_pixel(x, y, ColorRgba8::from_rgba(200, 20, 20, 255));
            }
        }
        doc.active_layer_id = id;

        let ctx = egui::Context::default();
        ctx.all_styles_mut(apply_text_styles);
        let rect = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(600.0, 420.0));
        let mut preview = ImagePreview::default();
        let mut first_texture = None;
        for (epoch, color) in [
            (1, ColorRgba8::from_rgba(200, 20, 20, 255)),
            (2, ColorRgba8::from_rgba(20, 20, 200, 255)),
        ] {
            if epoch == 2 {
                let raster = doc
                    .layer_mut(id)
                    .and_then(|layer| layer.as_raster_mut())
                    .expect("a raster layer");
                for y in 0..30 {
                    for x in 0..30 {
                        raster.tiles.set_pixel(x, y, color);
                    }
                }
            }
            ctx.begin_pass(egui::RawInput {
                screen_rect: Some(rect),
                ..Default::default()
            });
            let mut root = egui::Ui::new(
                ctx.clone(),
                egui::Id::unique("document-scoped image preview"),
                egui::UiBuilder::new().max_rect(rect),
            );
            let bounds = doc
                .layer(id)
                .and_then(|layer| layer.as_raster())
                .and_then(raster_non_empty_bounds);
            paint_image_editor(
                &mut root,
                &mut doc,
                ImageCanvasFrame {
                    document_epoch: epoch,
                    content_bounds: bounds,
                    preview: LiveImagePreview::default(),
                    units: CutUnits::Millimeters,
                    view: &mut CanvasViewOptions::default(),
                },
                ImagePaintContext::default(),
                &mut preview,
            );
            let mut output = ctx.end_pass();
            assert_eq!(
                preview.key.as_ref().map(|key| key.document),
                Some(epoch),
                "the preview must remember which document it belongs to"
            );
            let texture = preview.texture.as_ref().map(|texture| texture.id());
            if epoch == 1 {
                first_texture = texture;
            } else {
                assert_eq!(
                    texture, first_texture,
                    "repainting reuses the canvas texture instead of allocating a new one per edit"
                );
                assert!(
                    !output.textures_delta.set.is_empty(),
                    "a new document epoch must upload fresh pixels"
                );
            }
            output.textures_delta.clear();
        }
    }

    #[test]
    fn the_canvas_can_be_turned_and_cropped_to_an_image() {
        let mut app = app_for_new_project("Image ops", 4.0, 4.0, CutUnits::Inches);
        let mut doc = CanvasDoc::new_blank("Image ops", 120, 90, None);
        let id = doc.add_raster_layer("Photo");
        let raster = doc
            .layer_mut(id)
            .and_then(|layer| layer.as_raster_mut())
            .expect("a raster layer");
        for y in 20..50 {
            for x in 30..60 {
                raster
                    .tiles
                    .set_pixel(x, y, ColorRgba8::from_rgba(10, 10, 10, 255));
            }
        }
        doc.active_layer_id = id;
        app.doc = Some(doc);

        app.rotate_canvas(1);
        let doc = app.doc.as_mut().expect("rotated canvas");
        assert_eq!((doc.width, doc.height), (90, 120));
        assert!(doc.history.can_undo());
        assert!(doc.undo());
        let doc = app.doc.as_ref().expect("restored canvas");
        assert_eq!((doc.width, doc.height), (120, 90));

        app.crop_canvas_to_selected_image();
        let doc = app.doc.as_ref().expect("cropped canvas");
        assert_eq!((doc.width, doc.height), (30, 30));
    }

    /// A palette is only useful if the drawing actually reads it; this renders
    /// the same panel under two palettes and compares the colours it drew.
    #[test]
    fn switching_the_palette_changes_the_colours_the_panel_draws() {
        fn text_colours(palette: cutbear_ui::theme::Palette) -> Vec<Color32> {
            let doc = probe_doc();
            let mut cut = CutBearState::default();
            cut.host_is_imagebear = false;
            let ctx = egui::Context::default();
            ctx.all_styles_mut(apply_text_styles);
            look::set(&ctx, palette);
            look::apply(&ctx);
            let rect = egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                vec2(CUTTER_PANEL_MIN_WIDTH, 4000.0),
            );
            ctx.begin_pass(egui::RawInput {
                screen_rect: Some(rect),
                ..Default::default()
            });
            let mut root = egui::Ui::new(
                ctx.clone(),
                egui::Id::unique("palette probe root"),
                egui::UiBuilder::new().max_rect(rect),
            );
            egui::Panel::left("palette_probe")
                .default_size(CUTTER_PANEL_MIN_WIDTH)
                .min_size(CUTTER_PANEL_MIN_WIDTH)
                .resizable(false)
                .show(&mut root, |ui| {
                    show_cutbear_panel(ui, &doc, 1, &mut cut);
                });
            let mut output = ctx.end_pass();
            let colours = output
                .shapes
                .iter()
                .flat_map(|clipped| match &clipped.shape {
                    egui::Shape::Text(text) => {
                        let mut colours = vec![text.fallback_color];
                        for section in &text.galley.job.sections {
                            colours.push(section.format.color);
                        }
                        colours
                    }
                    _ => Vec::new(),
                })
                .collect();
            output.textures_delta.clear();
            colours
        }

        let dark = text_colours(cutbear_ui::theme::DARK);
        let light = text_colours(cutbear_ui::theme::LIGHT);

        assert!(!dark.is_empty(), "the panel drew no text");
        assert_eq!(
            dark.len(),
            light.len(),
            "the two palettes drew different rows"
        );
        assert_ne!(dark, light, "the panel ignored the palette");
    }

    /// Draws the cutter panel offscreen once and returns the text it laid out.
    fn panel_text(doc: &CanvasDoc, cut: &mut CutBearState, width: f32) -> Vec<String> {
        let ctx = egui::Context::default();
        ctx.all_styles_mut(apply_text_styles);
        let rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), vec2(width, 4000.0));
        ctx.begin_pass(egui::RawInput {
            screen_rect: Some(rect),
            ..Default::default()
        });
        let mut root = egui::Ui::new(
            ctx.clone(),
            egui::Id::unique("panel text probe"),
            egui::UiBuilder::new().max_rect(rect),
        );
        egui::Panel::left("panel text probe")
            .default_size(width)
            .min_size(width)
            .resizable(false)
            .show(&mut root, |ui| {
                show_cutbear_panel(ui, doc, 1, cut);
            });
        let mut output = ctx.end_pass();
        let drawn = output
            .shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                egui::Shape::Text(text) => Some(text.galley.text().to_string()),
                _ => None,
            })
            .collect();
        output.textures_delta.clear();
        drawn
    }

    /// With the fit flag off, the Send colour list quotes the previewed
    /// colour's own sheet, not the whole job's.
    #[test]
    fn the_send_colour_list_quotes_each_colour_sheet() {
        let doc = two_colour_probe_doc();
        let mut cut = CutBearState::default();
        cut.host_is_imagebear = false;
        cut.fit_cut_area_to_job = false;
        // The first frame settles the document and measures both colour jobs.
        panel_text(&doc, &mut cut, CUTTER_PANEL_MIN_WIDTH);
        cut.preview_color(&doc, Some((220, 30, 40)))
            .expect("the red preview should build");
        cut.review_send();
        let drawn = panel_text(&doc, &mut cut, CUTTER_PANEL_MIN_WIDTH);

        let layout = cut.preview_layout();
        assert!(
            layout.media_width_mm < cut.layout.media_width_mm,
            "the colour sheet is not smaller than the whole-job sheet"
        );
        let sheet =
            CutUnits::Millimeters.format_pair(layout.media_width_mm, layout.media_height_mm);
        assert!(
            drawn
                .iter()
                .any(|text| text.contains(&format!("sheet {sheet}"))),
            "the red sheet {sheet} is not quoted: {drawn:#?}"
        );
        assert!(
            drawn
                .iter()
                .any(|text| text.starts_with("Summary · Colour")),
            "the colour summary is not named: {drawn:#?}"
        );
    }

    #[test]
    fn cutter_panel_fits_its_minimum_width() {
        let doc = probe_doc();
        for review_send in [false, true] {
            let mut cut = CutBearState::default();
            cut.host_is_imagebear = false;
            if review_send {
                cut.review_send();
            }
            let stage = cut.stage();
            let overflow = panel_overflow(
                egui::Panel::left("probe_cutter"),
                CUTTER_PANEL_MIN_WIDTH,
                |ui| {
                    show_cutbear_panel(ui, &doc, 1, &mut cut);
                },
            );
            assert!(
                overflow.is_empty(),
                "cutter panel {stage:?} does not fit {CUTTER_PANEL_MIN_WIDTH} points: {overflow:#?}"
            );
        }
    }

    /// Set up holds the controls; Send holds the summary, the checks and the
    /// destination. The split is the point of the stage, so it is checked in
    /// the drawn text rather than by reading the code.
    #[test]
    fn only_the_send_stage_shows_the_summary_preflight_and_destination() {
        fn drawn(width: f32, review_send: bool) -> Vec<String> {
            let doc = probe_doc();
            let mut cut = CutBearState::default();
            cut.host_is_imagebear = false;
            if review_send {
                cut.review_send();
            }
            panel_text(&doc, &mut cut, width)
        }

        for width in [CUTTER_PANEL_MIN_WIDTH, 400.0] {
            let setup = drawn(width, false);
            let send = drawn(width, true);
            for heading in ["Summary", "Preflight", "Destination"] {
                assert!(
                    send.iter().any(|line| line == heading),
                    "the Send stage does not show {heading} at {width}"
                );
                assert!(
                    !setup.iter().any(|line| line == heading),
                    "Set up still shows {heading} at {width}"
                );
            }
            for tab in ["Job", "Cutter", "Material", "More"] {
                assert!(
                    setup.iter().any(|line| line == tab),
                    "Set up lost its {tab} tab at {width}"
                );
            }
        }
    }

    /// The frame and the footer are the two parts that must never scroll away:
    /// however short the panel, the send button and its note stay on screen and
    /// only the stage body between them scrolls.
    #[test]
    fn the_footer_stays_on_screen_in_a_short_panel() {
        let doc = probe_doc();
        let mut cut = CutBearState::default();
        cut.host_is_imagebear = false;
        let note = "Hardware output is unverified until tested on the selected cutter.";
        for height in [420.0_f32, 560.0, 900.0] {
            let ctx = egui::Context::default();
            ctx.all_styles_mut(apply_text_styles);
            let rect = egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                vec2(CUTTER_PANEL_MIN_WIDTH, height),
            );
            ctx.begin_pass(egui::RawInput {
                screen_rect: Some(rect),
                ..Default::default()
            });
            let mut root = egui::Ui::new(
                ctx.clone(),
                egui::Id::unique("footer probe"),
                egui::UiBuilder::new().max_rect(rect),
            );
            egui::Panel::left(format!("footer probe {height}"))
                .default_size(CUTTER_PANEL_MIN_WIDTH)
                .min_size(CUTTER_PANEL_MIN_WIDTH)
                .resizable(false)
                .show(&mut root, |ui| {
                    show_cutbear_panel(ui, &doc, 1, &mut cut);
                });
            let mut output = ctx.end_pass();
            let note_rect = output
                .shapes
                .iter()
                .find_map(|clipped| match &clipped.shape {
                    egui::Shape::Text(text) if text.galley.text() == note => {
                        Some(clipped.shape.visual_bounding_rect())
                    }
                    _ => None,
                });
            output.textures_delta.clear();
            let note_rect =
                note_rect.unwrap_or_else(|| panic!("the footer drew no note at {height}"));
            assert!(
                note_rect.max.y <= height + 0.5,
                "the footer ran past the bottom of a {height} panel: y {:.1}",
                note_rect.max.y
            );
        }
    }

    #[test]
    fn undo_and_redo_have_their_own_chords() {
        assert_eq!(
            doc_shortcut_for(egui::Key::Z, egui::Modifiers::COMMAND),
            Some(DocShortcut::Undo)
        );
        assert_eq!(
            doc_shortcut_for(
                egui::Key::Z,
                egui::Modifiers::COMMAND | egui::Modifiers::SHIFT
            ),
            Some(DocShortcut::Redo)
        );
        assert_eq!(
            doc_shortcut_for(egui::Key::Y, egui::Modifiers::COMMAND),
            Some(DocShortcut::Redo)
        );
        assert_eq!(doc_shortcut_for(egui::Key::Z, egui::Modifiers::NONE), None);
        assert_eq!(doc_shortcut_for(egui::Key::Z, egui::Modifiers::ALT), None);
    }

    #[test]
    fn project_chords_open_save_and_save_as() {
        assert_eq!(
            project_shortcut_for(egui::Key::O, egui::Modifiers::COMMAND),
            Some(ProjectShortcut::Open)
        );
        assert_eq!(
            project_shortcut_for(egui::Key::S, egui::Modifiers::COMMAND),
            Some(ProjectShortcut::Save)
        );
        assert_eq!(
            project_shortcut_for(
                egui::Key::S,
                egui::Modifiers::COMMAND | egui::Modifiers::SHIFT
            ),
            Some(ProjectShortcut::SaveAs)
        );
        assert_eq!(
            project_shortcut_for(egui::Key::S, egui::Modifiers::NONE),
            None
        );
        assert_eq!(
            project_shortcut_for(egui::Key::O, egui::Modifiers::ALT),
            None
        );
    }

    #[test]
    fn saving_writes_the_project_and_marks_it_saved() {
        let dir = std::env::temp_dir().join(format!("cutbear-save-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create save test directory");

        let mut app = app_for_new_project("Saved", 2.0, 2.0, CutUnits::Inches);
        app.create_new_project();
        app.doc.as_mut().expect("new project").name = "Saved edit".to_string();

        let path = dir.join("saved.rpsd");
        app.save_project_to(&path).expect("save the project");

        assert!(path.is_file(), "the project file is written");
        assert_eq!(app.doc_path.as_deref(), Some(path.as_path()));
        assert!(
            !app.autosave
                .is_dirty(app.doc.as_ref().expect("saved project")),
            "a saved project has no pending changes"
        );
        let reloaded = load_rpsd_file(&path).expect("reload the saved project");
        assert_eq!(reloaded.name, "Saved edit");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn closed_paths_draw_their_closing_edge() {
        let square = Polyline {
            points: vec![
                Point::new(0.0, 0.0),
                Point::new(10.0, 0.0),
                Point::new(10.0, 10.0),
                Point::new(0.0, 10.0),
            ],
            closed: true,
        };

        let points = display_points(&square);

        assert_eq!(points.len(), 5);
        assert_eq!(points.first(), points.last());
    }

    #[test]
    fn simulation_prefix_stops_at_the_cutter_head() {
        let line = Polyline {
            points: vec![
                Point::new(0.0, 0.0),
                Point::new(10.0, 0.0),
                Point::new(10.0, 10.0),
            ],
            closed: false,
        };

        let (done, head) = polyline_prefix(&line, 15.0);

        assert_eq!(
            done,
            vec![
                Point::new(0.0, 0.0),
                Point::new(10.0, 0.0),
                Point::new(10.0, 5.0)
            ]
        );
        assert_eq!(head, Some(Point::new(10.0, 5.0)));
    }

    #[test]
    fn completed_simulation_reaches_the_end_of_closed_paths() {
        let square = Polyline {
            points: vec![
                Point::new(0.0, 0.0),
                Point::new(10.0, 0.0),
                Point::new(10.0, 10.0),
                Point::new(0.0, 10.0),
            ],
            closed: true,
        };

        let (done, head) = polyline_prefix(&square, 40.0);

        assert_eq!(head, None);
        assert_eq!(done.first(), done.last());
        assert_eq!(done.len(), 5);
    }

    #[test]
    fn new_project_converts_inches_to_millimetre_dimensions() {
        let mut app = app_for_new_project("  Sticker  ", 10.0, 20.0, CutUnits::Inches);

        app.create_new_project();

        let doc = app.doc.as_ref().expect("project should be created");
        assert_eq!(doc.name, "Sticker");
        assert_eq!(doc.width, 254);
        assert_eq!(doc.height, 508);
        assert_eq!(doc.dpi, 25.4);
        assert_eq!(app.doc_path, None);
        assert_eq!(app.doc_sequence, 1);
        assert_eq!(
            app.status.as_deref(),
            Some("Created Sticker: 10 x 20 in at 1 px/mm (254 × 508 px)")
        );
        assert!(!app.new_project.open);
        assert_eq!(app.new_project.error, None);
        assert!(!app.cut.host_is_imagebear);
    }

    #[test]
    fn raster_import_is_detected_by_extension() {
        assert!(is_raster_path(Path::new("ohgeeze.jpg")));
        assert!(is_raster_path(Path::new("logo.PNG")));
        assert!(!is_raster_path(Path::new("logo.svg")));
        assert!(!is_raster_path(Path::new("logo.pdf")));
    }

    #[test]
    fn a_vector_companion_is_found_next_to_the_image() {
        let dir = std::env::temp_dir().join(format!("cutbear-companion-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create the companion directory");
        let image = dir.join("ohgeeze.jpg");
        fs::write(&image, b"jpeg").expect("write the image");
        assert_eq!(vector_companion(&image), None, "no companion yet");

        fs::write(dir.join("ohgeeze.eps"), b"%!PS").expect("write the companion");

        assert_eq!(vector_companion(&image), Some(dir.join("ohgeeze.eps")));
        assert_eq!(vector_companion(&dir.join("other.jpg")), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn raster_import_defaults_to_tracing_and_hiding_the_source() {
        let dialog = RasterImportDialog::default();

        assert_eq!(dialog.action, RasterImportAction::TraceColours);
        assert_eq!(dialog.colours, 4);
        assert!(dialog.hide_source);
        assert_eq!(dialog.trace.mode, RasterTraceMode::Dark);
        assert_eq!(dialog.trace.threshold, 128);
    }

    /// A loaded image opens in the Image screen, where the first conversion
    /// offered is the colour trace that turns it into editable vector layers.
    #[test]
    fn an_image_opened_for_editing_starts_on_the_colour_trace() {
        let mut app = app_for_new_project("Image edit", 4.0, 4.0, CutUnits::Inches);
        let mut doc = CanvasDoc::new_blank("Image edit", 120, 90, None);
        doc.add_raster_layer("Photo");
        app.doc = Some(doc);

        app.offer_trace_for_loaded_image(Path::new("photo.png"));

        assert!(app.raster_import.open);
        assert_eq!(app.raster_import.action, RasterImportAction::TraceColours);
        assert_eq!(app.view, AppView::Image);
    }

    #[test]
    fn a_pixel_selection_cannot_change_the_standalone_shell_cut() {
        let mut app = app_for_new_project("Cut", 4.0, 4.0, CutUnits::Inches);
        let mut doc = CanvasDoc::new_blank("Cut", 100, 20, None);
        doc.dpi = 25.4;
        for x in [0.0, 30.0, 60.0] {
            doc.add_vector_layer(
                "Piece",
                VectorContent::Path {
                    path: VectorPath::rectangle(x, 0.0, 10.0, 10.0, 0.0),
                    fill: VectorFill::Solid(ColorRgba8::BLACK),
                    stroke: None,
                },
                Affine2D::IDENTITY,
            );
        }
        app.doc = Some(doc);
        assert!(!app.cut.host_is_imagebear);
        app.cut.layout_changed();
        app.cut.ensure_preview(app.doc.as_ref().unwrap());
        let baseline = app.cut.preview.as_ref().expect("the whole source");
        assert!((baseline.width_mm - 70.0).abs() < 0.1);
        assert_eq!(baseline.path_count, 3);

        let doc = app.doc.as_mut().expect("the document");
        doc.selection.select_all(doc.width, doc.height);
        app.cut.layout_changed();
        app.cut.ensure_preview(doc);

        let plan = app.cut.preview.as_ref().expect("the selection is ignored");
        assert!((plan.width_mm - 70.0).abs() < 0.1);
        assert_eq!(plan.path_count, 3);
    }

    #[test]
    fn keeping_a_raster_from_the_layout_screen_opens_the_image_editor() {
        let mut app = app_for_new_project("Image edit", 4.0, 4.0, CutUnits::Inches);
        let mut doc = CanvasDoc::new_blank("Image edit", 120, 90, None);
        let id = doc.add_raster_layer("Photo");
        doc.active_layer_id = id;
        app.doc = Some(doc);
        app.view = AppView::Cut;
        app.raster_import.open = true;
        app.raster_import.path = PathBuf::from("photo.png");
        app.raster_import.action = RasterImportAction::KeepRaster;
        app.raster_import.source_layer = Some(id);

        app.commit_raster_import();

        assert_eq!(app.view, AppView::Image);
        assert_eq!(app.design.current_tab(), InspectorTab::Image);
    }

    /// A pick with several images opens one import dialog and holds the rest,
    /// so every image gets the same trace-or-keep choice instead of importing
    /// the others silently.
    #[test]
    fn a_multi_file_pick_imports_one_image_at_a_time() {
        let mut app = app_for_new_project("Batch", 4.0, 4.0, CutUnits::Inches);
        app.create_new_project();
        let first = TempArtwork::file("first", "png", "first image");
        let second = TempArtwork::file("second", "png", "second image");

        app.add_artwork(first.path.clone());
        assert!(
            app.raster_import.open,
            "the first image has no import dialog"
        );
        app.add_artwork(second.path.clone());
        assert!(app.raster_import.open, "the second image stole the dialog");
        assert_eq!(app.pending_artwork.len(), 1);
        assert_eq!(
            app.raster_import.path, first.path,
            "the dialog is not showing the first image"
        );

        // Dismissing the first dialog does not drop the image picked with it.
        app.raster_import.open = false;
        app.pump_pending_artwork();
        assert!(app.raster_import.open);
        assert!(app.pending_artwork.is_empty());
        assert_eq!(
            app.raster_import.path, second.path,
            "the queued image never opened"
        );
    }

    #[test]
    fn tracing_a_raster_import_creates_an_editable_vector_layer() {
        let mut doc = CanvasDoc::new_blank("Trace", 40, 40, None);
        doc.dpi = 25.4;
        let source = doc.add_raster_layer("Artwork");
        {
            let raster = doc
                .layer_mut(source)
                .and_then(|layer| layer.as_raster_mut())
                .expect("raster layer");
            for y in 10..30 {
                for x in 10..30 {
                    raster
                        .tiles
                        .set_pixel(x, y, ColorRgba8::from_rgba(0, 0, 0, 255));
                }
            }
        }

        let (id, contours, subpaths) = trace_raster_to_vector(
            &mut doc,
            source,
            RasterTraceSettings {
                mode: RasterTraceMode::Dark,
                threshold: 128,
            },
        )
        .expect("the black square should trace");

        assert_eq!(contours, 1);
        assert_eq!(subpaths, 1);
        assert!(doc.layer(id).is_some_and(|layer| layer.is_vector()));
        assert_eq!(doc.active_layer_id, id);
    }

    #[test]
    fn canvas_picking_finds_the_top_path_under_the_pointer() {
        let mut doc = CanvasDoc::new_blank("Pick", 100, 100, None);
        let square = |size: f32| Polyline {
            points: vec![
                Point::new(0.0, 0.0),
                Point::new(size, 0.0),
                Point::new(size, size),
                Point::new(0.0, size),
            ],
            closed: true,
        };
        let add = |doc: &mut CanvasDoc, size: f32| {
            doc.add_vector_layer(
                format!("Square {size}"),
                VectorContent::Path {
                    path: polylines_to_vector_path(&[square(size)]),
                    fill: VectorFill::Solid(ColorRgba8::BLACK),
                    stroke: None,
                },
                Affine2D::IDENTITY,
            )
        };
        let first = add(&mut doc, 20.0);
        let bounds = object_bounds(&doc, first).expect("the path has bounds");
        assert_eq!(bounds, [0.0, 0.0, 20.0, 20.0]);
        let placement = Placement::new(&doc, CutLayout::default(), [0.0, 0.0, 100.0, 100.0], None)
            .expect("the default layout is mappable");
        let inside = placement.forward([10.0, 10.0], 0, 0);
        let outside = placement.forward([50.0, 50.0], 0, 0);
        assert_eq!(pick_object(&doc, inside, placement), Some(first));
        assert_eq!(pick_object(&doc, outside, placement), None);

        // A tiled sheet offsets the job into its own local millimetres; the
        // inverse must undo that shift before finding the document point.
        let shifted = Placement::new(
            &doc,
            CutLayout::default(),
            [0.0, 0.0, 100.0, 100.0],
            Some([5.0, 7.0]),
        )
        .expect("a one-copy tiled sheet is mappable");
        let local = shifted.forward([10.0, 10.0], 0, 0);
        assert_eq!(shifted.inverse(local, 0, 0), [10.0, 10.0]);

        // New layers join the top of the stack; hiding one reveals the other.
        let second = add(&mut doc, 30.0);
        assert_eq!(pick_object(&doc, inside, placement), Some(second));

        doc.layer_mut(second).expect("the layer").visible = false;
        assert_eq!(pick_object(&doc, inside, placement), Some(first));
    }

    #[test]
    fn canvas_picking_ignores_an_unpainted_part_of_a_top_layer() {
        let mut doc = CanvasDoc::new_blank("Pick", 100, 100, None);
        let lower = doc.add_vector_layer(
            "Lower",
            VectorContent::Path {
                path: VectorPath::rectangle(0.0, 0.0, 100.0, 100.0, 0.0),
                fill: VectorFill::Solid(ColorRgba8::BLACK),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        // An L shape whose bounding box covers the whole canvas but whose
        // lower right corner is empty: clicking there must reach the layer
        // underneath, not stop at the top layer's bounds.
        let mut upper_path = VectorPath {
            subpaths: Vec::new(),
        };
        upper_path.subpaths.push(editor_core::VectorSubpath {
            points: vec![
                AnchorPoint::corner(0.0, 0.0),
                AnchorPoint::corner(100.0, 0.0),
                AnchorPoint::corner(100.0, 20.0),
                AnchorPoint::corner(20.0, 20.0),
                AnchorPoint::corner(20.0, 100.0),
                AnchorPoint::corner(0.0, 100.0),
            ],
            closed: true,
        });
        let upper = doc.add_vector_layer(
            "Upper",
            VectorContent::Path {
                path: upper_path,
                fill: VectorFill::Solid(ColorRgba8::BLACK),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        let placement = Placement::new(&doc, CutLayout::default(), [0.0, 0.0, 100.0, 100.0], None)
            .expect("the default layout is mappable");

        let in_upper_arm = placement.forward([10.0, 10.0], 0, 0);
        assert_eq!(pick_object(&doc, in_upper_arm, placement), Some(upper));
        let in_lower_only = placement.forward([60.0, 60.0], 0, 0);
        assert_eq!(pick_object(&doc, in_lower_only, placement), Some(lower));
    }

    #[test]
    fn traced_polylines_become_closed_and_open_vector_subpaths() {
        let square = Polyline {
            points: vec![
                Point::new(0.0, 0.0),
                Point::new(10.0, 0.0),
                Point::new(10.0, 10.0),
                Point::new(0.0, 10.0),
            ],
            closed: true,
        };
        let line = Polyline {
            points: vec![Point::new(20.0, 0.0), Point::new(30.0, 0.0)],
            closed: false,
        };

        let path = polylines_to_vector_path(&[square, line]);

        assert_eq!(path.subpaths.len(), 2);
        assert!(path.subpaths[0].closed);
        assert_eq!(path.subpaths[0].points.len(), 4);
        assert_eq!(path.subpaths[0].points[0].pos, [0.0, 0.0]);
        assert!(!path.subpaths[1].closed);
        assert_eq!(path.subpaths[1].points[1].pos, [30.0, 0.0]);
    }

    #[test]
    fn new_project_rejects_empty_names_and_out_of_range_dimensions() {
        let mut unnamed = app_for_new_project("   ", 300.0, 500.0, CutUnits::Millimeters);
        unnamed.create_new_project();

        assert!(unnamed.doc.is_none());
        assert_eq!(
            unnamed.new_project.error.as_deref(),
            Some("Give the project a name")
        );

        let mut too_wide = app_for_new_project("Wide", 2_001.0, 500.0, CutUnits::Millimeters);
        too_wide.create_new_project();

        assert!(too_wide.doc.is_none());
        assert!(
            too_wide
                .new_project
                .error
                .as_deref()
                .is_some_and(|error| error.contains("width from 1 to 2000 mm")),
            "unexpected error: {:?}",
            too_wide.new_project.error
        );
    }

    #[test]
    fn a_stable_spool_file_opens_a_clean_project() {
        let artwork = TempArtwork::svg(
            "spool-open",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="50" viewBox="0 0 100 50">
                <rect x="0" y="0" width="100" height="50" fill="#000"/>
            </svg>"##,
        );
        let mut app = app_for_new_project("Spool", 2.0, 2.0, CutUnits::Inches);
        app.new_project.open = false;
        app.spool = SpoolWatcher::new(Some(artwork.dir.clone()));
        let start = Instant::now();

        assert!(!app.poll_spool_at(start));
        assert!(!app.poll_spool_at(start + Duration::from_millis(600)));
        assert!(app.poll_spool_at(start + Duration::from_millis(2_000)));

        assert!(app.doc.is_some());
        let processed = artwork.dir.join("processed").join("artwork.svg");
        assert!(processed.exists());
        assert!(!artwork.path.exists());
        assert_eq!(app.doc_path.as_deref(), Some(processed.as_path()));
    }

    #[test]
    fn an_unreadable_spool_file_moves_into_failed() {
        let artwork = TempArtwork::file("spool-failed", "pdf", "not a PDF");
        let mut app = app_for_new_project("Spool", 2.0, 2.0, CutUnits::Inches);
        app.new_project.open = false;
        app.spool = SpoolWatcher::new(Some(artwork.dir.clone()));
        let start = Instant::now();

        assert!(!app.poll_spool_at(start));
        assert!(!app.poll_spool_at(start + Duration::from_millis(2_000)));

        assert!(app.doc.is_none());
        assert!(app.doc_path.is_none());
        assert!(!artwork.path.exists());
        assert!(artwork.dir.join("failed").join("artwork.pdf").exists());
        assert!(!artwork.dir.join("processed").join("artwork.pdf").exists());
        assert!(
            app.status
                .as_deref()
                .is_some_and(|status| status.contains("Open failed"))
        );
    }

    #[test]
    fn svg_export_writes_millimetre_cut_paths_with_a_flipped_y_axis() {
        let job = CutJob::new(
            vec![Polyline {
                points: vec![
                    Point::new(0.0, 0.0),
                    Point::new(40.0, 0.0),
                    Point::new(40.0, 40.0),
                    Point::new(0.0, 40.0),
                ],
                closed: true,
            }],
            CutterSettings::new(80, 100),
        );

        let svg = job_to_svg(&job).expect("the job exports");

        assert!(svg.contains("width=\"42.000mm\""), "{svg}");
        assert!(
            svg.contains("viewBox=\"-1.000 -1.000 42.000 42.000\""),
            "{svg}"
        );
        assert!(svg.contains("translate(0 40.0000) scale(1 -1)"), "{svg}");
        assert!(svg.contains("M 0.0000 0.0000 L 40.0000 0.0000"), "{svg}");
        assert!(svg.contains(" Z"), "a closed contour is closed in the SVG");
        assert!(!svg.contains("<image"), "only vector paths are exported");
        assert!(job_to_svg(&CutJob::new(Vec::new(), CutterSettings::new(80, 100))).is_err());
    }

    #[test]
    fn a_missing_serial_port_is_retried_without_blocking_the_panel() {
        let mut app = app_for_new_project("Port", 2.0, 2.0, CutUnits::Inches);
        let profile = app.cut.profile();
        let job = CutJob::new(Vec::new(), CutterSettings::new(80, 100));
        let start = Instant::now();

        app.start_cut_job(
            PathBuf::from("/dev/cutbear-no-such-cutter"),
            profile,
            job,
            0,
        );

        assert!(app.connect.is_some());
        assert!(
            app.status
                .as_deref()
                .is_some_and(|status| status.starts_with("Opening"))
        );
        let mut saw_waiting = false;
        while app.connect.is_some() && start.elapsed() < Duration::from_secs(2) {
            app.poll_connect();
            saw_waiting |= app
                .status
                .as_deref()
                .is_some_and(|status| status.contains("Waiting for"));
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(saw_waiting);
        assert!(app.connect.is_none());
        assert!(
            app.status
                .as_deref()
                .is_some_and(|status| status.contains("after 3 attempts"))
        );
    }

    #[test]
    fn a_dirty_project_defers_a_spool_file_until_it_is_saved() {
        let artwork = TempArtwork::svg(
            "spool-dirty",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="50" viewBox="0 0 100 50">
                <rect x="0" y="0" width="100" height="50" fill="#000"/>
            </svg>"##,
        );
        let mut app = app_for_new_project("Spool", 2.0, 2.0, CutUnits::Inches);
        app.create_new_project();
        app.new_project.open = false;
        app.autosave = AutosaveState::with_store(
            crate::autosave::RecoveryStore::new(artwork.dir.join("autosave")),
            Duration::ZERO,
        );
        let active = app.doc.as_ref().expect("new project").active_layer_id;
        assert!(
            app.doc
                .as_mut()
                .expect("new project")
                .duplicate_layer(active)
                .is_some()
        );
        assert!(
            app.autosave
                .is_dirty(app.doc.as_ref().expect("new project"))
        );
        let before_name = app.doc.as_ref().expect("new project").name.clone();
        let before_sequence = app.doc_sequence;
        app.spool = SpoolWatcher::new(Some(artwork.dir.clone()));
        let start = Instant::now();

        assert!(!app.poll_spool_at(start));
        assert!(!app.poll_spool_at(start + Duration::from_millis(2_000)));

        assert!(artwork.path.exists());
        assert_eq!(app.doc.as_ref().expect("dirty project").name, before_name);
        assert_eq!(app.doc_sequence, before_sequence);
        assert!(app.doc_path.is_none());
        assert!(
            app.status
                .as_deref()
                .is_some_and(|status| status.contains("save the current project"))
        );

        app.autosave
            .save_now(app.doc.as_mut().expect("dirty project"), None)
            .expect("save the dirty project");
        assert!(
            !app.autosave
                .is_dirty(app.doc.as_ref().expect("saved project"))
        );

        assert!(app.poll_spool_at(start + Duration::from_millis(3_000)));

        let processed = artwork.dir.join("processed").join("artwork.svg");
        assert!(processed.exists());
        assert!(!artwork.path.exists());
        assert_eq!(app.doc_path.as_deref(), Some(processed.as_path()));
        assert!(app.doc_sequence > before_sequence);
    }

    #[test]
    fn add_artwork_fits_and_centres_svg_on_the_project() {
        let artwork = TempArtwork::svg(
            "fit",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="50" viewBox="0 0 100 50">
                <rect x="0" y="0" width="100" height="50" fill="#000"/>
            </svg>"##,
        );
        let mut target = CanvasDoc::new_blank("Project", 300, 100, None);
        target.dpi = 25.4;

        let (count, warnings) =
            add_artwork_to_doc(&mut target, &artwork.path, 0, 1).expect("artwork should be added");

        assert_eq!(count, 1);
        assert!(warnings.is_empty());
        let layer = target
            .layer(target.active_layer_id)
            .expect("added layer should be active");
        assert!(
            layer.name.starts_with("SVG Artwork"),
            "the colour layer keeps the artwork's name: {}",
            layer.name
        );
        let LayerKind::Vector(vector) = &layer.kind else {
            panic!("added artwork should be a vector layer");
        };

        let top_left = vector.transform.transform_point([0.0, 0.0]);
        let bottom_right = vector.transform.transform_point([100.0, 50.0]);
        assert_close(top_left[0], 50.0);
        assert_close(top_left[1], 0.0);
        assert_close(bottom_right[0], 250.0);
        assert_close(bottom_right[1], 100.0);
    }

    /// A pick of several files lays them out in cells, so a batch of logos
    /// lands side by side instead of piled in the middle of the sheet.
    #[test]
    fn a_batch_of_artwork_is_laid_out_side_by_side() {
        let artwork = TempArtwork::svg(
            "batch",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="50" viewBox="0 0 100 50">
                <rect x="0" y="0" width="100" height="50" fill="#000"/>
            </svg>"##,
        );
        let mut target = CanvasDoc::new_blank("Project", 300, 100, None);
        target.dpi = 25.4;

        add_artwork_to_doc(&mut target, &artwork.path, 0, 2).expect("first artwork");
        add_artwork_to_doc(&mut target, &artwork.path, 1, 2).expect("second artwork");

        let mut spans = Vec::new();
        for info in cut_layers(&target) {
            let layer = target.layer(info.id).expect("added layer");
            let LayerKind::Vector(vector) = &layer.kind else {
                panic!("added artwork should be a vector layer");
            };
            let left = vector.transform.transform_point([0.0, 0.0])[0];
            let right = vector.transform.transform_point([100.0, 0.0])[0];
            spans.push((left, right));
        }
        spans.sort_by(|a, b| a.0.total_cmp(&b.0));
        assert_eq!(spans.len(), 2, "both files should be in the project");
        assert_close(spans[0].0, 0.0);
        assert_close(spans[1].0, 150.0);
        assert!(
            spans[0].1 <= spans[1].0 + 0.01,
            "the two files overlap: {spans:?}"
        );
    }

    /// The cells a pick is laid out in: one file fills the sheet, two or three
    /// sit across it, and a fourth starts a second row.
    #[test]
    fn artwork_cells_tile_the_sheet() {
        let doc = CanvasDoc::new_blank("Sheet", 300, 100, None);
        assert_eq!(artwork_cell(&doc, 0, 1), (0.0, 0.0, 300.0, 100.0));
        assert_eq!(artwork_cell(&doc, 0, 2), (0.0, 0.0, 150.0, 100.0));
        assert_eq!(artwork_cell(&doc, 1, 2), (150.0, 0.0, 150.0, 100.0));
        assert_eq!(artwork_cell(&doc, 2, 3), (200.0, 0.0, 100.0, 100.0));
        assert_eq!(artwork_cell(&doc, 3, 4), (0.0, 50.0, 100.0, 50.0));
    }

    #[test]
    fn autosave_recovers_a_crashed_project_on_the_next_launch() {
        let dir =
            std::env::temp_dir().join(format!("cutbear-launch-recovery-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let store = crate::autosave::RecoveryStore::new(dir.clone());
        let source = dir.join("crashed-project.rpsd");

        let mut first = app_for_new_project("Before crash", 2.0, 2.0, CutUnits::Inches);
        first.create_new_project();
        first.autosave = AutosaveState::with_store(store.clone(), Duration::ZERO);
        first.doc_path = Some(source.clone());
        let doc = first.doc.as_mut().expect("first project");
        doc.name = "Recovered draft".to_string();
        first.autosave.begin_new(doc);
        first
            .autosave
            .save_now(doc, Some(&source))
            .expect("save crash snapshot");
        drop(first);

        let mut next_launch = app_for_new_project("Untitled", 2.0, 2.0, CutUnits::Inches);
        next_launch.autosave = AutosaveState::with_store(store, Duration::ZERO);
        assert!(next_launch.restore_recovery());
        let recovered = next_launch.doc.as_ref().expect("recovered project");
        assert_eq!(recovered.name, "Recovered draft");
        assert_eq!(next_launch.doc_path.as_deref(), Some(source.as_path()));
        assert!(next_launch.autosave.is_dirty(recovered));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn oversized_artwork_is_refused_before_an_importer_runs() {
        let path =
            std::env::temp_dir().join(format!("cutbear-app-oversize-{}.svg", std::process::id()));
        let file = fs::File::create(&path).expect("create the sparse file");
        file.set_len(cutbear_core::MAX_IMPORT_BYTES + 1)
            .expect("make the file too large");
        let mut app = app_for_new_project("Oversize", 2.0, 2.0, CutUnits::Inches);

        app.open_path(&path);

        let status = app.status.as_deref().expect("the open reports a failure");
        assert!(status.contains("import limit"), "{status}");
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn a_persisted_batch_resumes_from_its_path_checkpoint_on_launch() {
        let dir = std::env::temp_dir().join(format!("cutbear-app-queue-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let store = QueueStore::new(dir.clone());
        let job = CutJob::new(
            vec![
                Polyline {
                    points: vec![Point::new(0.0, 0.0), Point::new(10.0, 0.0)],
                    closed: false,
                },
                Polyline {
                    points: vec![Point::new(10.0, 10.0), Point::new(20.0, 10.0)],
                    closed: false,
                },
            ],
            CutterSettings::new(80, 100),
        );
        let saved = cutbear_ui::SavedQueue {
            version: cutbear_ui::SEND_QUEUE_VERSION,
            batch: Some(cutbear_ui::SavedBatch {
                sheets: vec![cutbear_ui::SavedSheet {
                    index: 1,
                    column: 1,
                    row: 1,
                    label: "Sheet 1".to_string(),
                    job: job.clone(),
                    height_mm: 10.0,
                    status: cutbear_ui::BatchSheetStatus::Sending,
                    completed_paths: 1,
                }],
                current: Some(0),
                cancelled: false,
                owner: None,
                profile: cutbear_core::CAMM1_CM24.into(),
                port: Some(PathBuf::from("/dev/ttyUSB0")),
            }),
            ledger: vec![cutbear_ui::JobLedgerEntry::new(
                "Earlier job",
                "Roland CAMM-1 CM-24",
                cutbear_ui::LedgerStatus::Finished,
                2,
                2,
                None,
            )],
            roll: Some(
                cutbear_core::RollStock::with_used(584.0, 750.0, 250.0).expect("saved roll"),
            ),
        };
        store.save(&saved, Some(0)).expect("save the queue");

        let mut app = app_for_new_project("Queue", 2.0, 2.0, CutUnits::Inches);
        app.queue = store;
        app.restore_send_queue();

        let batch = app.cut.batch.as_ref().expect("restored batch");
        assert_eq!(
            batch.sheets[0].status,
            cutbear_ui::BatchSheetStatus::Pending
        );
        assert_eq!(batch.sheets[0].completed_paths, 1);
        assert_eq!(batch.sheets[0].job, job);
        assert_eq!(app.cut.ledger.len(), 1);
        assert_eq!(
            app.cut.roll,
            cutbear_core::RollStock::with_used(584.0, 750.0, 250.0).expect("saved roll")
        );
        assert!(app.cut.continue_batch().is_some());
        assert_eq!(app.cut.batch_resume_from(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_opened_image_is_the_layer_the_welcome_dialog_traces() {
        let mut pixels = vec![255u8; 40 * 40 * 4];
        for y in 10..30 {
            for x in 10..30 {
                let i = (y * 40 + x) * 4;
                pixels[i..i + 4].copy_from_slice(&[0, 0, 0, 255]);
            }
        }
        let mut doc = CanvasDoc::from_rgba_image("Photo", 40, 40, &pixels).expect("image document");
        doc.dpi = 25.4;

        // The welcome screen opens the image as a project, then offers to trace
        // it, so the dialog has to find the layer that is already in the file.
        let found = first_raster_layer_id(&doc).expect("a raster layer to trace");
        assert!(
            doc.layer(found)
                .is_some_and(|layer| layer.as_raster().is_some()),
            "the dialog traces the opened image, not a vector layer"
        );

        let (id, contours, _) = trace_raster_to_vector(
            &mut doc,
            found,
            RasterTraceSettings {
                mode: RasterTraceMode::Dark,
                threshold: 128,
            },
        )
        .expect("the black square should trace");
        assert_eq!(contours, 1);
        assert!(doc.layer(id).is_some_and(|layer| layer.is_vector()));
        assert_eq!(
            doc.layers
                .iter()
                .filter(|layer| layer.as_raster().is_some())
                .count(),
            1,
            "no second copy of the image is placed"
        );
    }

    #[test]
    fn a_failed_import_is_drawn_as_an_error() {
        assert!(status_is_error("Open failed: unsupported file"));
        assert!(status_is_error("Add artwork failed: no vector layers"));
        assert!(status_is_error("Autosave failed: disk full"));
        assert!(status_is_error("Capture failed: no camera"));
        assert!(status_is_error("Could not write export: no space left"));
        assert!(!status_is_error("Opened /tmp/artwork.svg"));
        assert!(!status_is_error("Created Sticker: 10 x 20 in"));
    }

    #[test]
    fn tracing_a_two_colour_image_keeps_both_colours() {
        let mut pixels = vec![255u8; 40 * 40 * 4];
        for y in 8..32 {
            for x in 4..20 {
                let i = (y * 40 + x) * 4;
                pixels[i..i + 4].copy_from_slice(&[5, 5, 5, 255]);
            }
            for x in 20..36 {
                let i = (y * 40 + x) * 4;
                pixels[i..i + 4].copy_from_slice(&[230, 169, 0, 255]);
            }
        }
        let mut doc =
            CanvasDoc::from_rgba_image("Two colours", 40, 40, &pixels).expect("image document");
        doc.dpi = 25.4;
        let source = first_raster_layer_id(&doc).expect("a raster layer to trace");

        let (layers, contours) =
            trace_raster_colours_to_layers(&mut doc, source, 4).expect("both colours trace");

        assert_eq!(layers, 2, "one editable layer per colour");
        assert!(contours >= 2, "{contours} contours");
        let fills: Vec<[u8; 3]> = doc
            .layers
            .iter()
            .filter_map(|layer| layer.as_vector())
            .filter_map(|vector| match &vector.content {
                VectorContent::Path {
                    fill: VectorFill::Solid(color),
                    ..
                } => Some([color.r, color.g, color.b]),
                _ => None,
            })
            .collect();
        assert_eq!(fills.len(), 2, "both traced layers carry a fill");
        assert!(
            fills.iter().any(|[r, g, b]| *r < 20 && *g < 20 && *b < 20),
            "the black group keeps black: {fills:?}"
        );
        assert!(
            fills
                .iter()
                .any(|[r, g, b]| *r > 200 && *g > 140 && *b < 40),
            "the gold group keeps gold: {fills:?}"
        );
    }

    #[test]
    fn the_canvas_view_follows_the_artwork() {
        let view = content_view(Some([28.0, 14.0, 400.0, 195.0]), 310.0, 510.0);
        assert!(
            view[0] < 28.0 && view[1] < 14.0,
            "a margin is added: {view:?}"
        );
        assert!(view[2] > 400.0 && view[3] > 195.0, "{view:?}");
        assert!(
            view[3] - view[1] < 250.0,
            "the view is the artwork, not the 510 mm sheet: {view:?}"
        );

        assert_eq!(
            content_view(None, 310.0, 510.0),
            [0.0, 0.0, 310.0, 510.0],
            "an empty sheet keeps the whole media in view"
        );
    }

    /// The bounding box of every polygon in a fill.
    fn fill_bounds(polygons: &[Vec<[f32; 2]>]) -> [f32; 4] {
        let mut bounds = [
            f32::INFINITY,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NEG_INFINITY,
        ];
        for polygon in polygons {
            for [x, y] in polygon {
                bounds[0] = bounds[0].min(*x);
                bounds[1] = bounds[1].min(*y);
                bounds[2] = bounds[2].max(*x);
                bounds[3] = bounds[3].max(*y);
            }
        }
        bounds
    }

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 0.01
    }

    #[test]
    fn the_artwork_size_follows_scale_and_rotation() {
        let mut doc = CanvasDoc::new_blank("Art", 100, 50, None);
        doc.dpi = 25.4;

        let (width, height) = artwork_size_mm(
            &doc,
            CutLayout {
                scale_percent: 50.0,
                scale_y_percent: 0.0,
                weeding: cutbear_plotter::CutLayout::default().weeding,
                ..CutLayout::default()
            },
        );
        assert!((width - 50.0).abs() < 0.01, "{width}");
        assert!((height - 25.0).abs() < 0.01, "{height}");

        let (width, height) = artwork_size_mm(
            &doc,
            CutLayout {
                scale_percent: 50.0,
                scale_y_percent: 0.0,
                weeding: cutbear_plotter::CutLayout::default().weeding,
                rotation_degrees: 90.0,
                ..CutLayout::default()
            },
        );
        assert!((width - 25.0).abs() < 0.01, "{width}");
        assert!((height - 50.0).abs() < 0.01, "{height}");
    }

    #[test]
    fn the_cut_area_keeps_its_share_of_a_wider_vinyl() {
        // A 17 in cut area on a 24 in roll must occupy 17/24 of the sheet, never
        // the whole roll.
        let fraction = cut_area_fraction(434.0, 609.6);
        assert!((fraction - 0.7119).abs() < 0.001, "{fraction}");

        // Pin-feed stock: the usable middle is the cut area.
        let fraction = cut_area_fraction(355.6, 381.0);
        assert!((fraction - 0.9333).abs() < 0.001, "{fraction}");

        assert_eq!(cut_area_fraction(100.0, 0.0), 1.0);
    }

    #[test]
    fn artwork_fills_follow_the_job_placement() {
        let mut doc = CanvasDoc::new_blank("Fills", 100, 100, None);
        doc.dpi = 25.4;
        let red = ColorRgba8::from_rgba(254, 0, 2, 255);
        doc.add_vector_layer(
            "Red",
            VectorContent::Path {
                path: VectorPath::rectangle(10.0, 20.0, 30.0, 40.0, 0.0),
                fill: VectorFill::Solid(red),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );

        // The only cut geometry sits at 10..40 by 20..60 in document pixels, so
        // the job is flipped and placed from that corner.
        let fills = artwork_fills(&doc, CutLayout::default(), [10.0, 20.0, 40.0, 60.0]);

        assert_eq!(fills.len(), 1);
        assert_eq!((fills[0].color.r, fills[0].color.g), (254, 0));
        let [min_x, min_y, max_x, max_y] = fill_bounds(&fills[0].polygons);
        assert!(close(min_x, 0.0), "{min_x}");
        assert!(close(min_y, 0.0), "{min_y}");
        assert!(close(max_x, 30.0), "{max_x}");
        assert!(close(max_y, 40.0), "{max_y}");
    }

    #[test]
    fn fills_line_up_with_the_blade_lines() {
        let mut doc = CanvasDoc::new_blank("Fills", 100, 100, None);
        doc.dpi = 25.4;
        doc.add_vector_layer(
            "Square",
            VectorContent::Path {
                path: VectorPath::rectangle(10.0, 20.0, 30.0, 40.0, 0.0),
                fill: VectorFill::Solid(ColorRgba8::from_rgba(20, 40, 60, 255)),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        let selected: Vec<LayerId> = cut_layers(&doc).iter().map(|layer| layer.id).collect();
        let plan = cutbear_plotter::build_cut_plan(
            &doc,
            &selected,
            CutLayout::default(),
            CutterSettings::new(80, 100),
        )
        .expect("a plan for the square");
        let bounds = cut_bounds(&plan.preview_polylines).expect("preview bounds");
        let placed = cut_bounds(&plan.job.polylines).expect("blade bounds");

        let fills = artwork_fills(&doc, CutLayout::default(), bounds);

        let [min_x, min_y, max_x, max_y] = fill_bounds(&fills[0].polygons);
        assert!(
            close(min_x, placed[0])
                && close(min_y, placed[1])
                && close(max_x, placed[2])
                && close(max_y, placed[3]),
            "fill {min_x} {min_y} {max_x} {max_y} vs blades {placed:?}"
        );
    }

    #[test]
    fn a_concave_fill_is_triangulated_without_overlap() {
        // A U: the notch makes the outline concave, which a triangle fan would
        // cover twice in places.
        let u = [
            [0.0, 0.0],
            [100.0, 0.0],
            [100.0, 100.0],
            [70.0, 100.0],
            [70.0, 30.0],
            [30.0, 30.0],
            [30.0, 100.0],
            [0.0, 100.0],
        ];
        let ring = simple_ring(&u);
        let triangles = ear_clip(&ring);

        assert_eq!(triangles.len(), ring.len() - 2);
        let covered: f32 = triangles
            .iter()
            .map(|[a, b, c]| {
                polygon_area(&[ring[*a as usize], ring[*b as usize], ring[*c as usize]]).abs()
            })
            .sum();
        // 100 by 100 less the 40 by 70 notch.
        assert!(close(covered, 7200.0), "covered {covered}");
        assert!(close(polygon_area(&ring).abs(), 7200.0));
    }

    #[test]
    fn a_degenerate_fill_draws_nothing() {
        assert!(fill_mesh(&[[0.0, 0.0], [10.0, 10.0]], Color32::WHITE).is_none());
        assert!(fill_mesh(&[[0.0, 0.0], [10.0, 0.0], [20.0, 0.0]], Color32::WHITE).is_none());
        assert!(fill_mesh(&[[5.0, 5.0], [5.0, 5.0], [5.0, 5.0]], Color32::WHITE).is_none());
    }

    #[test]
    fn a_counter_inside_a_filled_shape_stays_open() {
        let mut doc = CanvasDoc::new_blank("Ring", 100, 100, None);
        doc.dpi = 25.4;
        let square = |points: [[f32; 2]; 4]| VectorSubpath {
            points: points
                .iter()
                .map(|[x, y]| AnchorPoint::corner(*x, *y))
                .collect(),
            closed: true,
        };
        // A ring: the outer contour one way, its hole wound the other way.
        let mut path = VectorPath::new();
        path.subpaths.push(square([
            [0.0, 0.0],
            [100.0, 0.0],
            [100.0, 100.0],
            [0.0, 100.0],
        ]));
        path.subpaths.push(square([
            [25.0, 25.0],
            [25.0, 75.0],
            [75.0, 75.0],
            [75.0, 25.0],
        ]));
        doc.add_vector_layer(
            "Ring",
            VectorContent::Path {
                path,
                fill: VectorFill::Solid(ColorRgba8::from_rgba(0, 0, 0, 255)),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );

        let fills = artwork_fills(&doc, CutLayout::default(), [0.0, 0.0, 100.0, 100.0]);

        assert_eq!(
            fills[0].polygons.len(),
            1,
            "the hole is not filled in as a shape"
        );
        let [_, _, max_x, _] = fill_bounds(&fills[0].polygons);
        assert!(close(max_x, 100.0), "the outer contour is the filled one");

        // The ring is bridged into one polygon, and the fill leaves the hole
        // empty instead of drawing over it.
        let mesh = fill_mesh(&fills[0].polygons[0], Color32::BLACK).expect("a fill mesh");
        let points: Vec<[f32; 2]> = mesh
            .vertices
            .iter()
            .map(|vertex| [vertex.pos.x, vertex.pos.y])
            .collect();
        let mut covered = 0.0;
        for triangle in mesh.indices.as_chunks::<3>().0 {
            let [a, b, c] = [
                points[triangle[0] as usize],
                points[triangle[1] as usize],
                points[triangle[2] as usize],
            ];
            covered += polygon_area(&[a, b, c]).abs();
            assert!(
                !inside_triangle([50.0, 50.0], a, b, c),
                "no triangle covers the hole"
            );
        }
        // A 100 by 100 square less its 50 by 50 hole.
        assert!(close(covered, 7500.0), "covered {covered}");
    }

    #[test]
    fn cut_bounds_cover_every_polyline() {
        let polyline = |points: [Point; 2]| Polyline {
            points: points.to_vec(),
            closed: false,
        };
        let polylines = vec![
            polyline([Point::new(5.0, 7.0), Point::new(9.0, 3.0)]),
            polyline([Point::new(2.0, 8.0), Point::new(6.0, 1.0)]),
        ];

        assert_eq!(cut_bounds(&polylines), Some([2.0, 1.0, 9.0, 8.0]));
        assert_eq!(cut_bounds(&[]), None);
    }

    #[test]
    fn trimming_aligns_the_canvas_to_the_artwork() {
        let mut app = app_for_new_project("Trim", 4.0, 4.0, CutUnits::Inches);
        app.create_new_project();
        let doc = app.doc.as_mut().expect("new project");
        assert!(doc.width > 60, "a 4 inch canvas is 102 px");
        doc.add_vector_layer(
            "Square",
            VectorContent::Path {
                path: VectorPath::rectangle(20.0, 30.0, 40.0, 25.0, 0.0),
                fill: VectorFill::Solid(ColorRgba8::from_rgba(20, 40, 60, 255)),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );

        app.trim_canvas_to_artwork();

        let doc = app.doc.as_ref().expect("trimmed project");
        assert_eq!((doc.width, doc.height), (40, 25));
        // The artwork moved with the canvas: the cut geometry now fills it.
        let selected: Vec<LayerId> = cut_layers(doc).iter().map(|layer| layer.id).collect();
        let bounds = cut_artwork_bounds(doc, &selected).expect("the trimmed square");
        assert_eq!((bounds.x, bounds.y), (0, 0), "{bounds:?}");
        assert_eq!((bounds.w, bounds.h), (doc.width, doc.height), "{bounds:?}");
        let status = app.status.as_deref().expect("a status");
        assert!(status.contains("Trimmed the canvas"), "{status}");
    }

    #[test]
    fn trimming_an_empty_canvas_says_what_is_missing() {
        let mut app = app_for_new_project("Empty", 2.0, 2.0, CutUnits::Inches);
        app.create_new_project();

        app.trim_canvas_to_artwork();

        let doc = app.doc.as_ref().expect("unchanged project");
        assert_eq!((doc.width, doc.height), (51, 51));
        let status = app.status.as_deref().expect("a status");
        assert!(status.contains("no artwork"), "{status}");
    }

    use cutbear_plotter::LayerRole;

    /// A 40 by 25 px square path at `x`, `y`, the unit the trim tests measure.
    fn test_square(x: f32, y: f32) -> VectorContent {
        VectorContent::Path {
            path: VectorPath::rectangle(x, y, 40.0, 25.0, 0.0),
            fill: VectorFill::Solid(ColorRgba8::from_rgba(20, 40, 60, 255)),
            stroke: None,
        }
    }

    #[test]
    fn trimming_leaves_out_layers_marked_ignore() {
        let mut app = app_for_new_project("Roles", 4.0, 4.0, CutUnits::Inches);
        app.create_new_project();
        let doc = app.doc.as_mut().expect("new project");
        let kept = doc.add_vector_layer("Cut", test_square(20.0, 30.0), Affine2D::IDENTITY);
        let ignored = doc.add_vector_layer("Ignored", test_square(70.0, 10.0), Affine2D::IDENTITY);
        app.cut.set_layer_role(ignored, LayerRole::Ignore);

        app.trim_canvas_to_artwork();

        // The ignored layer kept its margins instead of widening the sheet.
        let doc = app.doc.as_ref().expect("trimmed project");
        assert_eq!((doc.width, doc.height), (40, 25));
        let bounds = cut_artwork_bounds(doc, &[kept]).expect("the kept square");
        assert_eq!((bounds.x, bounds.y, bounds.w, bounds.h), (0, 0, 40, 25));
    }

    #[test]
    fn trimming_counts_layers_marked_score() {
        let mut app = app_for_new_project("Score", 4.0, 4.0, CutUnits::Inches);
        app.create_new_project();
        let doc = app.doc.as_mut().expect("new project");
        let scored = doc.add_vector_layer("Fold", test_square(55.0, 10.0), Affine2D::IDENTITY);
        doc.add_vector_layer("Cut", test_square(20.0, 30.0), Affine2D::IDENTITY);
        app.cut.set_layer_role(scored, LayerRole::Score);

        app.trim_canvas_to_artwork();

        let doc = app.doc.as_ref().expect("trimmed project");
        assert_eq!((doc.width, doc.height), (75, 45));
        let status = app.status.as_deref().expect("a status");
        assert!(status.contains("Trimmed the canvas"), "{status}");
    }

    /// A parked batch, optionally stamped with the slot that confirmed it.
    fn shared_queue(owner: Option<usize>) -> SavedQueue {
        let job = CutJob::new(
            vec![Polyline {
                points: vec![Point::new(0.0, 0.0), Point::new(10.0, 0.0)],
                closed: false,
            }],
            CutterSettings::new(80, 100),
        );
        SavedQueue {
            version: cutbear_ui::SEND_QUEUE_VERSION,
            batch: Some(cutbear_ui::SavedBatch {
                sheets: vec![cutbear_ui::SavedSheet {
                    index: 1,
                    column: 1,
                    row: 1,
                    label: "Sheet 1".to_string(),
                    job,
                    height_mm: 10.0,
                    status: cutbear_ui::BatchSheetStatus::Sending,
                    completed_paths: 1,
                }],
                current: Some(0),
                cancelled: false,
                owner,
                profile: cutbear_core::CAMM1_CM24.into(),
                port: None,
            }),
            ledger: Vec::new(),
            roll: None,
        }
    }

    #[test]
    fn a_batch_owned_by_another_live_window_is_left_alone() {
        let dir = std::env::temp_dir().join(format!("cutbear-shared-owner-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        // Two windows on one machine: the first holds slot 0 while this one
        // takes the next free slot.
        let first = AutosaveState::for_root(dir.join("autosave"), Duration::ZERO);
        assert_eq!(first.slot(), Some(0));
        let second = AutosaveState::for_root(dir.join("autosave"), Duration::ZERO);
        assert_eq!(second.slot(), Some(1));

        let store = QueueStore::new(dir.join("send"));
        store
            .save(&shared_queue(Some(0)), Some(0))
            .expect("save the first window's batch");

        let mut app = app_for_new_project("Shared", 2.0, 2.0, CutUnits::Inches);
        app.queue = store.clone();
        app.autosave = second;
        app.restore_send_queue();

        assert!(
            app.cut.batch.is_none(),
            "a live window keeps its unfinished batch"
        );
        let status = app.status.as_deref().expect("the panel says why");
        assert!(status.contains("Another CutBear window"), "{status}");
        let owner = store
            .load()
            .expect("the queue loads")
            .and_then(|queue| queue.batch)
            .and_then(|batch| batch.owner);
        assert_eq!(owner, Some(0), "the batch stays with its owner");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_restored_batch_is_claimed_for_this_window() {
        let dir = std::env::temp_dir().join(format!("cutbear-claim-batch-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let autosave = AutosaveState::for_root(dir.join("autosave"), Duration::ZERO);
        let slot = autosave.slot().expect("a slot");
        let store = QueueStore::new(dir.join("send"));
        store
            .save(&shared_queue(None), Some(0))
            .expect("save a queue with no owner");

        let mut app = app_for_new_project("Claim", 2.0, 2.0, CutUnits::Inches);
        app.queue = store.clone();
        app.autosave = autosave;
        app.restore_send_queue();

        assert!(
            app.cut.batch.is_some(),
            "no live window owns it, so this one restores it"
        );
        let owner = store
            .load()
            .expect("the queue loads")
            .and_then(|queue| queue.batch)
            .and_then(|batch| batch.owner);
        assert_eq!(owner, Some(slot), "the batch now belongs to this window");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_capture_saves_the_exact_stream_a_send_would_use() {
        let dir =
            std::env::temp_dir().join(format!("cutbear-app-capture-cut-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("create the capture directory");
        let path = dir.join("square.capture");
        let settings = CutterSettings::new(80, 100);
        let job = CutJob::new(
            vec![Polyline {
                points: vec![
                    Point::new(10.0, 10.0),
                    Point::new(20.0, 10.0),
                    Point::new(20.0, 20.0),
                    Point::new(10.0, 20.0),
                ],
                closed: true,
            }],
            settings,
        );

        let written = write_capture(
            &cutbear_core::CAMM1_CM24,
            std::slice::from_ref(&job),
            None,
            &path,
        )
        .expect("the capture writes");
        let source = fs::read_to_string(&path).expect("read the capture");
        let parsed = SessionCapture::parse(&source).expect("the capture parses");

        assert_eq!(parsed, written);
        assert_eq!(parsed.flow, CaptureFlow::Cut);
        assert_eq!(parsed.settings, settings);
        assert_eq!(
            parsed.stream,
            encode_protocol(
                cutbear_core::Protocol::Hpgl,
                &cutbear_core::CAMM1_CM24,
                &job
            )
            .expect("the job encodes")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_capture_keeps_the_score_before_the_outline() {
        let dir =
            std::env::temp_dir().join(format!("cutbear-app-capture-flow-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("create the capture directory");
        let path = dir.join("flow.capture");
        let score = CutJob::new(
            vec![Polyline {
                points: vec![Point::new(0.0, 10.0), Point::new(30.0, 10.0)],
                closed: false,
            }],
            CutterSettings::new(30, 60),
        );
        let outline = CutJob::new(
            vec![Polyline {
                points: vec![
                    Point::new(10.0, 10.0),
                    Point::new(20.0, 10.0),
                    Point::new(20.0, 20.0),
                    Point::new(10.0, 20.0),
                ],
                closed: true,
            }],
            CutterSettings::new(80, 100),
        );

        let written = write_capture(
            &cutbear_core::CAMM1_CM24,
            &[score.clone(), outline.clone()],
            Some(score.settings),
            &path,
        )
        .expect("the capture writes");
        let source = fs::read_to_string(&path).expect("read the capture");
        let parsed = SessionCapture::parse(&source).expect("the capture parses");

        assert_eq!(parsed, written);
        assert_eq!(parsed.flow, CaptureFlow::ScoreThenCut);
        assert_eq!(parsed.score, Some(score.settings));
        assert_eq!(parsed.settings, outline.settings);
        assert_eq!(
            parsed.stream,
            encode_protocol(
                cutbear_core::Protocol::Hpgl,
                &cutbear_core::CAMM1_CM24,
                &score
            )
            .expect("the score encodes")
                + &encode_protocol(
                    cutbear_core::Protocol::Hpgl,
                    &cutbear_core::CAMM1_CM24,
                    &outline
                )
                .expect("the outline encodes")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn illustrator_files_keep_pdf_path_behavior() {
        let source =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../compatibility/fixtures/artwork.pdf");
        let path =
            std::env::temp_dir().join(format!("cutbear-ai-import-{}.ai", std::process::id()));
        std::fs::copy(&source, &path).expect("copy the shared PDF fixture");
        let mut target = CanvasDoc::new_blank("Project", 300, 100, None);
        target.dpi = 25.4;

        let result = add_artwork_to_doc(&mut target, &path, 0, 1);
        let _ = std::fs::remove_file(&path);
        let (count, warnings) = result.expect("AI should import through the PDF path reader");

        assert!(count > 0);
        assert!(
            !warnings
                .iter()
                .any(|warning| warning.contains("not a vector")),
            "{:?}",
            warnings
        );
    }

    #[test]
    fn malformed_svg_is_rejected_without_panicking() {
        let cases = [
            "<svg",
            "<svg xmlns=\"http://www.w3.org/2000/svg\"><path d=\"M",
            "<svg><path d=\"M0 0 L",
            "<svg><rect width=\"-1\" height=\"0\" fill=\"url(#missing)\"/></svg>",
            "<svg><g><path d=\"Z\"/></g></svg>",
        ];
        for (index, source) in cases.iter().enumerate() {
            let artwork = TempArtwork::svg(&format!("fuzz-{index}"), source);
            let mut target = CanvasDoc::new_blank("Project", 300, 100, None);
            target.dpi = 25.4;

            let _ = add_artwork_to_doc(&mut target, &artwork.path, 0, 1);
        }
    }

    #[test]
    fn an_oversized_import_is_tiled_instead_of_vanishing() {
        let artwork = TempArtwork::svg(
            "oversized",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="2000" height="1000"><rect width="2000" height="1000" fill="#050505"/></svg>"##,
        );
        let mut app = app_for_new_project("Wide", 24.0, 24.0, CutUnits::Inches);

        assert!(app.open_path(&artwork.path));

        let doc = app.doc.as_ref().expect("the SVG opened");
        app.cut.ensure_preview(doc);
        assert!(
            app.cut
                .tiling
                .as_ref()
                .is_some_and(|tiling| tiling.sheets.len() > 1),
            "a 2000 px SVG is wider than the 584 mm sheet, so it tiles"
        );
        assert_eq!(app.cut.preview_error, None);

        let placement = canvas_placement(doc, &app.cut).expect("the tiled sheet is mappable");
        let sheet = &app.cut.tiling.as_ref().expect("tiling").sheets[app.cut.sheet_index];
        // Choose a document point inside the artwork; the sheet itself can be
        // taller than the artwork, and a click in that blank area should miss.
        let doc_point = [doc.width as f32 * 0.25, doc.height as f32 * 0.5];
        let local = placement.forward(doc_point, 0, 0);
        assert!(local[0] >= 0.0 && local[0] <= sheet.width_mm);
        assert!(local[1] >= 0.0 && local[1] <= sheet.height_mm);
        let round_trip = placement.inverse(local, 0, 0);
        assert!((round_trip[0] - doc_point[0]).abs() < 1.0e-3);
        assert!((round_trip[1] - doc_point[1]).abs() < 1.0e-3);
        assert!(pick_object(doc, local, placement).is_some());
    }

    #[test]
    fn a_two_colour_svg_becomes_editable_colour_layers() {
        let artwork = TempArtwork::svg(
            "two-colour",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100">
                <g fill="#050505"><rect x="0" y="0" width="10" height="10"/></g>
                <rect x="20" y="0" width="10" height="10" fill="#E6A900"/>
            </svg>"##,
        );
        let mut app = app_for_new_project("Sign", 24.0, 24.0, CutUnits::Inches);

        assert!(app.open_path(&artwork.path));

        let doc = app.doc.as_ref().expect("the SVG opened");
        let fills: Vec<(u8, u8, u8)> = doc
            .layers
            .iter()
            .filter_map(|layer| layer.as_vector())
            .filter_map(|vector| match &vector.content {
                VectorContent::Path {
                    fill: VectorFill::Solid(color),
                    ..
                } => Some((color.r, color.g, color.b)),
                _ => None,
            })
            .collect();
        assert!(fills.contains(&(5, 5, 5)), "{fills:?}");
        assert!(fills.contains(&(230, 169, 0)), "{fills:?}");
        assert!(
            !doc.layers.iter().any(|layer| {
                layer
                    .as_vector()
                    .is_some_and(|vector| matches!(vector.content, VectorContent::Svg { .. }))
            }),
            "the SVG is replaced by editable colour layers"
        );
    }

    #[test]
    fn a_one_colour_svg_becomes_an_editable_colour_layer() {
        let artwork = TempArtwork::svg(
            "one-colour",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100"><rect x="0" y="0" width="10" height="10" fill="#E6A900"/></svg>"##,
        );
        let mut app = app_for_new_project("Badge", 24.0, 24.0, CutUnits::Inches);

        assert!(app.open_path(&artwork.path));

        let doc = app.doc.as_ref().expect("the SVG opened");
        assert!(
            doc.layers
                .iter()
                .any(|layer| layer.as_vector().is_some_and(|vector| {
                    matches!(
                        vector.content,
                        VectorContent::Path {
                            fill: VectorFill::Solid(color),
                            ..
                        } if (color.r, color.g, color.b) == (230, 169, 0)
                    )
                })),
            "the one solid fill is kept as a colour layer"
        );
        assert!(!doc.layers.iter().any(|layer| {
            layer
                .as_vector()
                .is_some_and(|vector| matches!(vector.content, VectorContent::Svg { .. }))
        }));
    }

    #[test]
    fn fitting_an_oversized_import_makes_it_one_sheet() {
        let artwork = TempArtwork::svg(
            "oversized-fit",
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="2000" height="1000"><rect width="2000" height="1000" fill="#050505"/></svg>"##,
        );
        let mut app = app_for_new_project("Wide", 24.0, 24.0, CutUnits::Inches);
        assert!(app.open_path(&artwork.path));
        let doc = app.doc.take().expect("the SVG opened");
        app.cut.ensure_preview(&doc);
        assert!(app.cut.tiling.is_some());

        app.cut.fit_to_media(&doc);
        app.cut.layout_changed();
        app.cut.ensure_preview(&doc);

        assert!(app.cut.tiling.is_none(), "the fitted job is one sheet");
        assert!(app.cut.preview.is_some());
    }

    #[test]
    fn add_artwork_rejects_unsupported_files_without_changing_the_project() {
        let mut target = CanvasDoc::new_blank("Project", 300, 100, None);
        let before = target.layers.len();

        let error = add_artwork_to_doc(&mut target, Path::new("notes.txt"), 0, 1)
            .expect_err("text files should be rejected");

        assert!(error.contains("not a vector or image format"));
        assert_eq!(target.layers.len(), before);
    }
}

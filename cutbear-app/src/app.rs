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
    CutLayout, JobHandle, RasterTraceMode, RasterTraceSettings, SerialTransport,
    cut_artwork_bounds, cut_layers, spawn_flow, spawn_job_from, trace_layer_pixels,
};
use cutbear_ui::theme as look;
use cutbear_ui::{
    CutBearAction, CutBearState, CutJobPreset, CutUnits, MAX_VINYL_WIDTH_MM, PaletteId, SavedQueue,
    show_cutbear_panel,
};

use crate::autosave::AutosaveState;
use crate::design_tools::DesignTools;
use crate::print_endpoint::PrintEndpoint;
use crate::queue_store::QueueStore;
use crate::spool_watch::SpoolWatcher;
use crate::ui_store::UiStore;
use editor_core::{
    Affine2D, AnchorPoint, CanvasDoc, ColorRgba8, LayerId, LayerKind, StrokeCap, StrokeJoin,
    VectorContent, VectorFill, VectorPath, VectorStroke, VectorSubpath, load_image_file,
    load_rpsd_file, place_image_layer_from_file, save_rpsd_file,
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

#[derive(Clone)]
struct NewProjectDialog {
    open: bool,
    name: String,
    width: f32,
    height: f32,
    units: CutUnits,
    error: Option<String>,
}

impl Default for NewProjectDialog {
    fn default() -> Self {
        Self {
            open: false,
            name: "Untitled".to_string(),
            width: 300.0,
            height: 500.0,
            units: CutUnits::Millimeters,
            error: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum RasterImportAction {
    /// Convert the image into editable vector cut paths.
    #[default]
    Trace,
    /// Add the image as a raster layer without creating cut paths.
    KeepRaster,
}

#[derive(Clone)]
struct RasterImportDialog {
    open: bool,
    path: PathBuf,
    /// PostScript companion next to the image, which cuts its true curves.
    companion: Option<PathBuf>,
    action: RasterImportAction,
    trace: RasterTraceSettings,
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
            action: RasterImportAction::Trace,
            trace: RasterTraceSettings::default(),
            hide_source: true,
            source_layer: None,
            error: None,
        }
    }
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
    design: DesignTools,
    queue: QueueStore,
    spool: SpoolWatcher,
    print: PrintEndpoint,
    recent: crate::recent::RecentFiles,
    connect: Option<Receiver<ConnectEvent>>,
    ui: UiStore,
    settings: UiSettings,
    settings_open: bool,
    /// Bumped to forget the saved side-panel widths and lay them out again.
    panel_epoch: u32,
    /// Whether the window has already been fitted to the screen it opened on.
    sized_to_screen: bool,
    /// Which screen the main canvas shows.
    view: AppView,
}

/// The main canvas: the design workspace, or the vinyl sheet being laid out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum AppView {
    /// The artwork on its own canvas.
    #[default]
    Design,
    /// The whole vinyl sheet with the repeated job on it, at true proportions.
    Layout,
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

/// What the top bar asked for this frame.
#[derive(Clone, Copy, Debug, Default)]
struct HeaderRequest {
    open: bool,
    new: bool,
    save: bool,
    save_as: bool,
    add_artwork: bool,
    reload: bool,
    trim: bool,
    export: bool,
    settings: bool,
}

/// A project command reachable from the keyboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProjectShortcut {
    Open,
    Save,
    SaveAs,
}

impl ProjectShortcut {
    /// The chord shown in hover text.
    const fn label(self) -> &'static str {
        match self {
            Self::Open => "Ctrl+O",
            Self::Save => "Ctrl+S",
            Self::SaveAs => "Ctrl+Shift+S",
        }
    }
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

impl CutBearApp {
    pub fn new(cc: &eframe::CreationContext<'_>, initial_files: Vec<PathBuf>) -> Self {
        let ui = UiStore::system();
        let mut settings = ui.load();
        settings.clamp();
        apply_look(&cc.egui_ctx, &settings);

        let mut cut = CutBearState::default();
        cut.host_is_imagebear = false;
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
            design: DesignTools::default(),
            queue: QueueStore::system(),
            spool,
            print,
            recent: crate::recent::RecentFiles::system(),
            connect: None,
            ui,
            settings,
            settings_open: false,
            panel_epoch: 0,
            sized_to_screen: false,
            view: AppView::Design,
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
        self.view = AppView::Design;
        self.doc_sequence = self.doc_sequence.saturating_add(1);
        self.cut.reset_for_document();
        self.cut.host_is_imagebear = false;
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
            return;
        }
        self.open_path(&path);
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
            source_layer: Some(source),
            ..RasterImportDialog::default()
        };
    }

    fn add_artwork_dialog(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .add_filter(
                "Vector & images",
                &[
                    "svg", "pdf", "ai", "dxf", "eps", "ps", "png", "jpg", "jpeg", "webp", "gif",
                    "tif", "tiff", "bmp", "tga", "ico",
                ],
            )
            .pick_file()
        else {
            return;
        };
        self.add_artwork(path);
    }

    fn add_artwork(&mut self, path: PathBuf) {
        if self.doc.is_none() {
            self.status = Some("Create or open a project before adding artwork".to_string());
            return;
        }
        if is_raster_path(&path) {
            self.raster_import = RasterImportDialog {
                open: true,
                companion: vector_companion(&path),
                path,
                ..RasterImportDialog::default()
            };
            return;
        }
        let Some(doc) = self.doc.as_mut() else {
            return;
        };
        match add_artwork_to_doc(doc, &path) {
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
        let hide_source = self.raster_import.hide_source;
        // A previous failure must not keep the dialog open after a successful
        // retry.
        self.raster_import.error = None;
        let already_open = self.raster_import.source_layer;
        let source = match already_open {
            Some(id) => id,
            None => match place_image_layer_from_file(doc, &path) {
                Ok(id) => id,
                Err(error) => {
                    self.raster_import.error = Some(format!("Could not place image: {error}"));
                    return;
                }
            },
        };
        if action == RasterImportAction::KeepRaster {
            self.status = Some(if already_open.is_some() {
                format!("Kept {} as a raster layer", path.display())
            } else {
                format!("Added raster artwork from {}", path.display())
            });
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
            }
            Err(error) => {
                doc.delete_layer(source);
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
        egui::Window::new("Import raster artwork")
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
                    "Trace to vector cut paths",
                );
                ui.radio_value(
                    &mut dialog.action,
                    RasterImportAction::KeepRaster,
                    "Keep as a raster layer",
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
                } else {
                    ui.label(
                        RichText::new(
                            "The image stays editable as a raster layer and can be traced later from Cut Source.",
                        )
                        .small()
                        .color(look::muted(ui)),
                    );
                }
                if dialog.action == RasterImportAction::Trace {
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
            self.raster_import = dialog;
            if let Some(companion) = companion {
                if loaded_image.is_some() {
                    // The image was opened as this project; the companion
                    // holds the curves, so it becomes the project instead.
                    self.open_path(&companion);
                } else {
                    self.add_artwork(companion);
                }
            }
            return;
        }
        self.raster_import = dialog;
        if import {
            self.commit_raster_import();
            if self.raster_import.error.is_none() {
                self.raster_import.open = false;
            }
        }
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

        let width = width_mm.round().clamp(1.0, 16_384.0) as u32;
        let height = height_mm.round().clamp(1.0, 16_384.0) as u32;
        let mut doc = CanvasDoc::new_blank(name.clone(), width, height, None);
        doc.dpi = 25.4;
        self.doc = Some(doc);
        self.doc_path = None;
        self.doc_sequence = self.doc_sequence.saturating_add(1);
        self.view = AppView::Design;
        self.autosave
            .begin_new(self.doc.as_ref().expect("new project"));
        self.cut.reset_for_document();
        self.cut.host_is_imagebear = false;
        let vinyl = self.cut.vinyl;
        self.cut.set_vinyl(vinyl);
        self.new_project.open = false;
        self.new_project.error = None;
        let units = self.new_project.units;
        self.status = Some(format!(
            "Created {name}: {}",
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
                    ui.add(
                        egui::DragValue::new(&mut dialog.width)
                            .range(dialog.units.from_mm(1.0)..=max_width)
                            .speed(speed)
                            .max_decimals(if dialog.units == CutUnits::Inches { 3 } else { 1 })
                            .suffix(dialog.units.suffix()),
                    );
                    ui.label("x");
                    ui.add(
                        egui::DragValue::new(&mut dialog.height)
                            .range(dialog.units.from_mm(1.0)..=max_height)
                            .speed(speed)
                            .max_decimals(if dialog.units == CutUnits::Inches { 3 } else { 1 })
                            .suffix(dialog.units.suffix()),
                    );
                });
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
                    }
                });
                if let Some(error) = &dialog.error {
                    ui.label(RichText::new(error).color(ERROR));
                }
                ui.label(
                    RichText::new(
                        "Creates a transparent project at 25.4 dpi. Add SVG, PDF, AI, DXF, or image artwork from the header.",
                    )
                    .small()
                    .color(look::muted(ui)),
                );
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("Create").clicked() {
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
            Ok(doc) => {
                self.doc = Some(doc);
                self.doc_path = Some(path.to_path_buf());
                self.doc_sequence = self.doc_sequence.saturating_add(1);
                self.view = AppView::Design;
                self.autosave
                    .begin_saved(self.doc.as_mut().expect("opened document"));
                self.cut.reset_for_document();
                self.cut.host_is_imagebear = false;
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
                if let Err(error) = self.recent.record(path) {
                    status = format!("{status}; {error}");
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

    fn save_capture(
        &mut self,
        profile: CutterProfile,
        jobs: Vec<CutJob>,
        score: Option<CutterSettings>,
    ) {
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
        self.autosave.begin_saved(doc);
        self.doc_path = Some(path.to_path_buf());
        let mut status = format!("Saved {}", path.display());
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

    fn handle_action(&mut self, action: CutBearAction) {
        match action {
            CutBearAction::None | CutBearAction::OpenInCutBear => {}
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
            CutBearAction::SelectArea
            | CutBearAction::SelectArtwork
            | CutBearAction::ClearSelection => {
                self.status = Some(
                    "Selections are made in ImageBear; open the project there, select the artwork, then use File > Open in CutBear."
                        .to_string(),
                );
            }
            CutBearAction::ShowEssentials => {}
            CutBearAction::OpenSettings => {
                self.settings_open = true;
            }
        }
    }

    fn show_header(&mut self, ui: &mut egui::Ui) -> HeaderRequest {
        let mut open_requested = false;
        let mut new_requested = false;
        let mut save_requested = false;
        let mut save_as_requested = false;
        let mut add_artwork_requested = false;
        let mut reload_requested = false;
        let mut trim_requested = false;
        let mut export_requested = false;
        let mut settings_requested = false;
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("CutBear").size(22.0).strong().color(look::accent(ui)));
            ui.label(
                RichText::new("standalone cutter workspace")
                    .small()
                    .color(look::muted(ui)),
            );
            ui.separator();
            if self.doc.is_some() {
                if ui
                    .selectable_label(self.view == AppView::Design, "Design")
                    .on_hover_text("Edit the artwork")
                    .clicked()
                {
                    self.view = AppView::Design;
                }
                if ui
                    .selectable_label(
                        self.view == AppView::Layout,
                        RichText::new("Layout & cut").strong(),
                    )
                    .on_hover_text("The vinyl sheet with the job on it, at true scale")
                    .clicked()
                {
                    self.view = AppView::Layout;
                }
                ui.separator();
            }
            if ui.button("New Project...").clicked() {
                new_requested = true;
            }
            if ui
                .button("Open Project...")
                .on_hover_text(format!("Open a project ({})", ProjectShortcut::Open.label()))
                .clicked()
            {
                open_requested = true;
            }
            if self.doc.is_some() {
                if ui
                    .button("Save Project")
                    .on_hover_text(format!(
                        "Write the open project ({})",
                        ProjectShortcut::Save.label()
                    ))
                    .clicked()
                {
                    save_requested = true;
                }
                if ui
                    .button("Save As...")
                    .on_hover_text(format!(
                        "Write the open project to a new file ({})",
                        ProjectShortcut::SaveAs.label()
                    ))
                    .clicked()
                {
                    save_as_requested = true;
                }
            }
            if let Some(directory) = self.spool.directory() {
                ui.label(RichText::new("Spool").small().color(look::muted(ui)))
                    .on_hover_text(format!(
                        "Watching {}\nSave an RPSD, SVG, PDF, AI, DXF, EPS, PS, or PSD there from another app.",
                        directory.display()
                    ));
            }
            if let Some(uri) = self.print.uri() {
                ui.label(RichText::new("Print").small().color(look::muted(ui)))
                    .on_hover_text(format!(
                        "Add {uri} as an IPP printer. A print job is stored in the spool and opened when the project is clean."
                    ));
            }
            if self.doc.is_some() && ui.button("Add Artwork...").clicked() {
                add_artwork_requested = true;
            }
            if self.doc_path.is_some() && ui.button("Reload").clicked() {
                reload_requested = true;
            }
            if ui
                .add_enabled(self.doc.is_some(), egui::Button::new("Trim to Artwork"))
                .on_hover_text(
                    "Crop the canvas around the layers the panel cuts or scores, so the sheet \
                     matches the job",
                )
                .clicked()
            {
                trim_requested = true;
            }
            if self.cut.selected_job().is_some() && ui.button("Export HPGL...").clicked() {
                export_requested = true;
            }
            if let Some(doc) = &self.doc {
                ui.separator();
                let dirty = self.autosave.is_dirty(doc);
                ui.label(
                    RichText::new(format!(
                        "{}{}  {} x {} px",
                        doc.name,
                        if dirty { " *" } else { "" },
                        doc.width,
                        doc.height
                    ))
                    .color(look::text(ui)),
                );
            }
            if ui
                .button("Settings")
                .on_hover_text("Palette, interface scale, and the side-panel widths")
                .clicked()
            {
                settings_requested = true;
            }
        });
        // The status gets a line of its own and wraps, so warnings are readable
        // rather than cut off part way through.
        if let Some(status) = &self.status {
            ui.add(egui::Label::new(RichText::new(status).small().color(look::muted(ui))).wrap());
        }
        HeaderRequest {
            open: open_requested,
            new: new_requested,
            save: save_requested,
            save_as: save_as_requested,
            add_artwork: add_artwork_requested,
            reload: reload_requested,
            trim: trim_requested,
            export: export_requested,
            settings: settings_requested,
        }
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

    fn show_welcome(&mut self, ui: &mut egui::Ui) -> WelcomeRequest {
        let mut request = WelcomeRequest::default();
        // Scrolls only when the window is shorter than the welcome content,
        // which now carries the About details as well.
        egui::ScrollArea::vertical()
            .id_salt("cutbear_welcome_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
        ui.vertical_centered(|ui| {
            ui.add_space((ui.available_height() * 0.18).clamp(20.0, 140.0));
            ui.label(RichText::new("CutBear").size(46.0).strong().color(look::accent(ui)));
            ui.label(
                RichText::new("Standalone vinyl cutting for ImageBear projects")
                    .size(17.0)
                    .color(look::text(ui)),
            );
            ui.add_space(18.0);
            if ui
                .add_sized(
                    [270.0, 42.0],
                    egui::Button::new(RichText::new("New Project...").size(16.0)),
                )
                .clicked()
            {
                request.new = true;
            }
            ui.add_space(8.0);
            if ui
                .add_sized(
                    [270.0, 36.0],
                    egui::Button::new(RichText::new("Open Project...").size(16.0)),
                )
                .clicked()
            {
                request.open = true;
            }
            ui.add_space(8.0);
            if ui
                .add_sized(
                    [270.0, 36.0],
                    egui::Button::new(RichText::new("Load Image...").size(16.0)),
                )
                .on_hover_text(
                    "Open an image, or a vector file such as SVG or EPS, as a new project; images can be traced straight away",
                )
                .clicked()
            {
                request.image = true;
            }
            let recent: Vec<PathBuf> = self.recent.existing().cloned().collect();
            if !recent.is_empty() {
                ui.add_space(16.0);
                ui.label(RichText::new("Recent files").size(18.0).strong());
                ui.add_space(4.0);
                for path in recent {
                    let name = path
                        .file_name()
                        .and_then(|value| value.to_str())
                        .unwrap_or("Untitled");
                    if ui
                        .add_sized(
                            [270.0, 32.0],
                            egui::Button::new(RichText::new(name).size(15.0)),
                        )
                        .on_hover_text(path.display().to_string())
                        .clicked()
                    {
                        request.recent = Some(path);
                    }
                    ui.add_space(4.0);
                }
            }
            ui.add_space(12.0);
            ui.label(
                RichText::new(
                    "Drop an ImageBear .rpsd, PSD, SVG, PDF, AI, DXF, EPS, or image into this window.",
                )
                    .color(look::muted(ui)),
            );
            if let Some(directory) = self.spool.directory() {
                ui.add_space(6.0);
                ui.label(
                    RichText::new(format!("Watched spool: {}", directory.display()))
                        .size(15.0)
                        .color(look::muted(ui)),
                )
                .on_hover_text(
                    "Save an RPSD, SVG, PDF, AI, DXF, EPS, PS, or PSD here from another app; CutBear opens it when the current project is clean.",
                );
            }
            if let Some(uri) = self.print.uri() {
                ui.add_space(6.0);
                ui.label(
                    RichText::new(format!("Print endpoint: {uri}"))
                        .size(15.0)
                        .color(look::muted(ui)),
                )
                .on_hover_text(
                    "Add this URI as an IPP printer in a design app; a print job is stored in the spool and opened when the current project is clean.",
                );
            }
            ui.add_space(20.0);
            ui.label(
                RichText::new(
                    "From ImageBear, use File > Open in CutBear to hand off the current project in one click.",
                )
                .size(15.0)
                .color(look::muted(ui)),
            );
            ui.add_space(6.0);
            ui.label(
                RichText::new(
                    "RPSD handoffs keep editable vector, text, and raster layers for tracing.",
                )
                .size(15.0)
                .color(look::muted(ui)),
            );

            // Version and build identity before any project is open.
            ui.add_space(26.0);
            ui.label(RichText::new("About").size(18.0).strong());
            ui.add_space(2.0);
            cutbear_ui::show_about_facts(ui, false);
            ui.add_space(18.0);
        });
            });
        request
    }
}

impl eframe::App for CutBearApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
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

        let mut open_requested = false;
        let mut new_requested = false;
        let mut save_requested = false;
        let mut save_as_requested = false;
        let mut add_artwork_requested = false;
        let mut reload_requested = false;
        let mut trim_requested = false;
        let mut export_requested = false;
        egui::Panel::top("cutbear_header")
            .frame(
                egui::Frame::NONE
                    .fill(look::bar_bg(ui))
                    .stroke(Stroke::new(1.0, look::border(ui)))
                    .inner_margin(egui::Margin::symmetric(10, 6)),
            )
            .show(ui, |ui| {
                let header = self.show_header(ui);
                open_requested |= header.open;
                new_requested |= header.new;
                save_requested |= header.save;
                save_as_requested |= header.save_as;
                add_artwork_requested |= header.add_artwork;
                reload_requested |= header.reload;
                trim_requested |= header.trim;
                export_requested |= header.export;
                self.settings_open |= header.settings;
            });
        if new_requested {
            self.new_project.open = true;
            self.new_project.error = None;
            self.new_project.units = self.settings.units;
        }
        if open_requested {
            self.open_project_dialog();
        }
        if save_as_requested {
            self.save_project(true);
        } else if save_requested {
            self.save_project(false);
        }
        if add_artwork_requested {
            self.add_artwork_dialog();
        }
        if reload_requested {
            self.reload_document();
        }
        if trim_requested {
            self.trim_canvas_to_artwork();
        }
        if export_requested {
            self.export_selected_job();
        }

        self.show_settings(&ctx);

        let shortcuts_allowed = !self.new_project.open && !self.raster_import.open;
        if shortcuts_allowed && let Some(shortcut) = project_shortcut(&ctx) {
            match shortcut {
                ProjectShortcut::Open => self.open_project_dialog(),
                ProjectShortcut::Save => self.save_project(false),
                ProjectShortcut::SaveAs => self.save_project(true),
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

        if self.doc.is_some() && self.view == AppView::Design {
            egui::Panel::left(design_id)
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

        if self.doc.is_some() && (self.view == AppView::Layout || self.cut.is_running()) {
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

        if self.view == AppView::Design
            && let Some(doc) = self.doc.as_ref()
        {
            let cut = &mut self.cut;
            cut.ensure_preview(doc);
        }

        let mut welcome = WelcomeRequest::default();
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(look::canvas_bg(ui)))
            .show(ui, |ui| {
                if self.doc.is_some() {
                    let doc = self.doc.as_ref();
                    let cut = &mut self.cut;
                    let view = self.view;
                    if let Some(doc) = doc {
                        match view {
                            AppView::Design => paint_document(ui, doc, cut),
                            AppView::Layout => paint_layout(ui, doc, cut),
                        }
                    }
                } else {
                    welcome = self.show_welcome(ui);
                }
            });
        if welcome.open {
            self.open_project_dialog();
        }
        if welcome.new {
            self.new_project.open = true;
            self.new_project.error = None;
            self.new_project.units = self.settings.units;
        }
        if welcome.image {
            self.load_image_dialog();
        }
        if let Some(path) = welcome.recent {
            self.open_path(&path);
        }
        self.show_new_project_dialog(&ctx);
        self.show_raster_import_dialog(&ctx);

        let autosave_result = self
            .doc
            .as_mut()
            .and_then(|doc| self.autosave.poll(doc, self.doc_path.as_deref()));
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

/// Adds the visible vector layers of `path` to `target`, fitted and centred on the project.
fn add_artwork_to_doc(target: &mut CanvasDoc, path: &Path) -> Result<(usize, Vec<String>), String> {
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
        place_image_layer_from_file(target, path)?;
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
    let target_width_mm = target.width as f32 * 25.4 / target_dpi;
    let target_height_mm = target.height as f32 * 25.4 / target_dpi;
    if source_width_mm <= 0.0 || source_height_mm <= 0.0 {
        return Err("the source artwork has no drawable area".to_string());
    }
    let fit = (target_width_mm / source_width_mm)
        .min(target_height_mm / source_height_mm)
        .max(0.01);
    let scale = fit * target_dpi / source_dpi;
    let offset_x = (target.width as f32 - source.width as f32 * scale) * 0.5;
    let offset_y = (target.height as f32 - source.height as f32 * scale) * 0.5;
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

fn compose_affine(first: Affine2D, second: Affine2D) -> Affine2D {
    Affine2D {
        sx: second.sx * first.sx + second.kx * first.ky,
        ky: second.ky * first.sx + second.sy * first.ky,
        kx: second.sx * first.kx + second.kx * first.sy,
        sy: second.ky * first.kx + second.sy * first.sy,
        tx: second.sx * first.tx + second.kx * first.ty + second.tx,
        ty: second.ky * first.tx + second.sy * first.ty + second.ty,
    }
}

/// The Layout & cut screen: the vinyl sheet at true proportions, the job repeated
/// across it, and the instance count and spacing that control the repeat.
fn paint_layout(ui: &mut egui::Ui, doc: &CanvasDoc, cut: &mut CutBearState) {
    ui.add_space(6.0);
    let units = cut.units;
    let vinyl = cut.vinyl;
    let feed = if vinyl.pin_feed { "pin feed" } else { "roll" };
    ui.horizontal_wrapped(|ui| {
        ui.heading(RichText::new("Layout & cut").color(look::text(ui)));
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
            cut.fit_to_media(doc);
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
    let full_width = vinyl.full_width_mm.max(1.0);
    let sheet_height = cut.layout.media_height_mm.max(1.0);
    let cut_width = cut.layout.media_width_mm.max(1.0);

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

    let (art_width_mm, art_height_mm) = artwork_size_mm(doc, cut.layout);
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
fn paint_document(ui: &mut egui::Ui, doc: &CanvasDoc, cut: &CutBearState) {
    ui.add_space(8.0);
    ui.horizontal(|ui| {
        ui.heading(RichText::new(&doc.name).color(look::text(ui)));
        ui.label(
            RichText::new(format!("{} x {} px", doc.width, doc.height))
                .small()
                .color(look::muted(ui)),
        );
        if let Some(plan) = &cut.preview {
            ui.label(
                RichText::new(format!(
                    "{} layer(s), {} path(s)",
                    plan.layer_count, plan.path_count
                ))
                .small()
                .color(look::muted(ui)),
            );
        }
        if let Some(color) = cut.color_preview {
            let label = match color {
                Some((r, g, b)) => format!("Colour preview #{r:02X}{g:02X}{b:02X}"),
                None => "Uncoloured preview".to_string(),
            };
            ui.label(RichText::new(label).small().color(look::muted(ui)));
        }
    });
    ui.add_space(4.0);

    let (sheet_width, sheet_height, paths) = if let Some(tiling) = cut.tiling.as_ref() {
        if let Some(sheet) = tiling.sheets.get(cut.sheet_index) {
            (
                sheet.width_mm,
                sheet.height_mm,
                Some(sheet.job.polylines.as_slice()),
            )
        } else {
            (cut.layout.media_width_mm, cut.layout.media_height_mm, None)
        }
    } else {
        (
            cut.layout.media_width_mm,
            cut.layout.media_height_mm,
            cut.preview
                .as_ref()
                .map(|plan| plan.job.polylines.as_slice()),
        )
    };

    if let Some(error) = &cut.preview_error {
        ui.label(RichText::new(error).color(ERROR));
    }

    // The view follows the job, not the whole sheet: a small design on a big
    // vinyl would otherwise be a speck in empty space.
    let art_bounds = paths.and_then(cut_bounds);
    let view = content_view(art_bounds, sheet_width, sheet_height);
    let view_width = (view[2] - view[0]).max(1.0);
    let view_height = (view[3] - view[1]).max(1.0);

    let available = ui.available_size();
    let (outer, _) = ui.allocate_exact_size(available, Sense::hover());
    let sheet_rect = fit_rect(outer.shrink2(vec2(36.0, 24.0)), view_width, view_height);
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

    let units = cut.units;
    let labels = ui.painter();
    labels.text(
        pos2(sheet_rect.min.x, sheet_rect.max.y + 6.0),
        Align2::LEFT_TOP,
        format!(
            "Vinyl {}  -  cut area {}",
            units.format_pair(sheet_width, sheet_height),
            units.format_pair(cut.layout.media_width_mm, cut.layout.media_height_mm)
        ),
        FontId::proportional(13.0),
        look::muted(ui),
    );
    if cut.tiling.is_some() {
        labels.text(
            pos2(sheet_rect.max.x, sheet_rect.max.y + 6.0),
            Align2::RIGHT_TOP,
            format!(
                "Sheet {} of {}",
                cut.sheet_index + 1,
                cut.tiling.as_ref().map_or(0, |tiling| tiling.sheets.len())
            ),
            FontId::proportional(13.0),
            look::muted(ui),
        );
    }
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
const DESIGN_PANEL_MIN_WIDTH: f32 = 250.0;
const CUTTER_PANEL_MIN_WIDTH: f32 = 330.0;
/// Share of the window the panels open at, and the width that share is held to
/// so the canvas keeps room on a wide display.
const DESIGN_PANEL_FRACTION: f32 = 0.17;
const CUTTER_PANEL_FRACTION: f32 = 0.25;
const DESIGN_PANEL_MAX_DEFAULT: f32 = 340.0;
const CUTTER_PANEL_MAX_DEFAULT: f32 = 470.0;

#[cfg(test)]
mod tests {
    use super::*;

    fn app_for_new_project(name: &str, width: f32, height: f32, units: CutUnits) -> CutBearApp {
        CutBearApp {
            doc: None,
            doc_path: None,
            doc_sequence: 0,
            autosave: AutosaveState::disabled(),
            cut: CutBearState::default(),
            status: None,
            new_project: NewProjectDialog {
                open: true,
                name: name.to_string(),
                width,
                height,
                units,
                error: None,
            },
            raster_import: RasterImportDialog::default(),
            design: DesignTools::default(),
            queue: QueueStore::new(PathBuf::new()),
            spool: SpoolWatcher::new(None),
            print: PrintEndpoint::disabled(),
            recent: crate::recent::RecentFiles::disabled(),
            connect: None,
            ui: UiStore::disabled(),
            settings: UiSettings::default(),
            settings_open: false,
            panel_epoch: 0,
            sized_to_screen: true,
            view: AppView::Design,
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

    /// The bar used to lay its status over the buttons from the right, which
    /// stacked two pieces of text on top of each other once the window was
    /// narrower than the whole row; every piece of its text must stay clear of
    /// every other.
    #[test]
    fn the_top_bar_never_stacks_its_text() {
        fn drawn_text(width: f32) -> Vec<(egui::Rect, String)> {
            let mut app = app_for_new_project("Header", 4.0, 4.0, CutUnits::Inches);
            app.doc = Some(probe_doc());
            app.doc_path = Some(PathBuf::from("/tmp/uranus.rpsd"));
            app.status = Some(format!(
                "Opened {}.eps with a companion PostScript file and two layers; the cutter path \
                 covers every visible vector layer.",
                "a".repeat(40)
            ));
            let ctx = egui::Context::default();
            ctx.all_styles_mut(apply_text_styles);
            let rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), vec2(width, 400.0));
            ctx.begin_pass(egui::RawInput {
                screen_rect: Some(rect),
                ..Default::default()
            });
            let mut root = egui::Ui::new(
                ctx.clone(),
                egui::Id::unique("header probe"),
                egui::UiBuilder::new().max_rect(rect),
            );
            let _ = app.show_header(&mut root);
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

        for width in [860.0_f32, 1400.0] {
            let drawn = drawn_text(width);
            assert!(!drawn.is_empty(), "the bar drew no text at {width}");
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

    #[test]
    fn design_panel_fits_its_minimum_width() {
        let mut doc = probe_doc();
        let mut cut = CutBearState::default();
        let mut design = DesignTools::default();
        let overflow = panel_overflow(
            egui::Panel::left("probe_design"),
            DESIGN_PANEL_MIN_WIDTH,
            |ui| {
                design.show(ui, &mut doc, &mut cut);
            },
        );
        assert!(
            overflow.is_empty(),
            "design panel does not fit {DESIGN_PANEL_MIN_WIDTH} points: {overflow:#?}"
        );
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
            let ctx = egui::Context::default();
            ctx.all_styles_mut(apply_text_styles);
            let rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), vec2(width, 900.0));
            ctx.begin_pass(egui::RawInput {
                screen_rect: Some(rect),
                ..Default::default()
            });
            let mut root = egui::Ui::new(
                ctx.clone(),
                egui::Id::unique("stage probe"),
                egui::UiBuilder::new().max_rect(rect),
            );
            egui::Panel::left(format!("stage probe {review_send}"))
                .default_size(width)
                .min_size(width)
                .resizable(false)
                .show(&mut root, |ui| {
                    show_cutbear_panel(ui, &doc, 1, &mut cut);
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
            assert!(
                setup.iter().any(|line| line == "Production"),
                "Set up lost its controls at {width}"
            );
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
        assert_eq!(app.status.as_deref(), Some("Created Sticker: 10 x 20 in"));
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

        assert_eq!(dialog.action, RasterImportAction::Trace);
        assert!(dialog.hide_source);
        assert_eq!(dialog.trace.mode, RasterTraceMode::Dark);
        assert_eq!(dialog.trace.threshold, 128);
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
            add_artwork_to_doc(&mut target, &artwork.path).expect("artwork should be added");

        assert_eq!(count, 1);
        assert!(warnings.is_empty());
        let layer = target
            .layer(target.active_layer_id)
            .expect("added layer should be active");
        assert_eq!(layer.name, "SVG Artwork");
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

        let result = add_artwork_to_doc(&mut target, &path);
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

            let _ = add_artwork_to_doc(&mut target, &artwork.path);
        }
    }

    #[test]
    fn add_artwork_rejects_unsupported_files_without_changing_the_project() {
        let mut target = CanvasDoc::new_blank("Project", 300, 100, None);
        let before = target.layers.len();

        let error = add_artwork_to_doc(&mut target, Path::new("notes.txt"))
            .expect_err("text files should be rejected");

        assert!(error.contains("not a vector or image format"));
        assert_eq!(target.layers.len(), before);
    }
}

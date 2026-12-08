//! CutBear: the cutter workspace for placing and sending cut jobs. This is
//! shared by ImageBear's right dock and the standalone CutBear application.

pub mod theme;
pub use theme::PaletteId;

use std::collections::{HashMap, HashSet};
use std::ops::RangeInclusive;
use std::path::PathBuf;

use cutbear_core::{
    BladeOffset, Bounds, CUSTOM_CUTTER_ID, CUTTER_PROFILES, Calibration as CutBearCalibration,
    CustomCutter, CutJob, CutterCondition, CutterProfile, CutterSelection, CutterSettings,
    MATERIAL_PRESETS, MAX_SAVED_VINYL, MachineProfile, MaterialPreset, PlotterError, Point,
    Polyline, PreflightOptions, PreflightReport, PrintCutCorrection, ProductionSettings, Protocol,
    RollStock, SavedVinyl, SerialFlowControl, SerialParity, Severity, UsbDevice, VINYL_PRESETS,
    VinylStock, WeedingSettings, apply_production, color_label, cutter_profile,
    discover_usb_serial_ports, inspect, material, polyline_length,
};
use cutbear_plotter::{
    ColorGroup, CopyPaging, CutFlow, CutLayerInfo, CutLayout, CutPlan, CutSheet, JobEvent,
    JobHandle, JobProgress, LayerRole, RasterTraceMode, RasterTraceSettings, TiledCutPlan,
    available_ports, build_color_cut_plan, build_cut_flow, build_cut_plan, build_raster_cut_plan,
    build_selection_cut_plan, color_groups, cut_layers, tile_cut_plan,
};
use editor_core::{CanvasDoc, ColorRgba8, Layer, LayerId};
use egui::{Color32, CornerRadius, RichText, Sense, Stroke, vec2};
use serde::{Deserialize, Serialize};

use crate::theme::{accent, border, muted, text, well_bg};

mod queue;
pub use queue::{
    JobLedgerEntry, LedgerStatus, MAX_LEDGER_ENTRIES, SEND_QUEUE_VERSION, SavedBatch, SavedProfile,
    SavedQueue, SavedSheet,
};

pub use cutbear_core::CutUnits;

/// Largest physical vinyl width accepted by the CutBear controls, in millimetres.
pub const MAX_VINYL_WIDTH_MM: f32 = 2_000.0;
/// Largest physical vinyl length accepted by the CutBear controls, in millimetres.
pub const MAX_VINYL_LENGTH_MM: f32 = 200_000.0;
const MAX_SAVED_JOBS: usize = 32;
/// Most automatic resumes attempted for one batch sheet.
const MAX_BATCH_RESUME_ATTEMPTS: u8 = 2;
/// Most copies one colour can cut in a single colour job.
const MAX_COLOR_COPIES: u32 = 50;
/// How often the detached port list is scanned again.
const PORT_SCAN_INTERVAL: std::time::Duration = std::time::Duration::from_secs(2);

/// Saved jobs and new jobs size the cut area with its ratio locked unless the
/// operator turns it off.
fn lock_cut_ratio_default() -> bool {
    true
}

/// The cut area follows the job until the operator sizes it by hand.
fn fit_cut_area_default() -> bool {
    true
}

/// A named CutBear setup saved for repeat cuts. It stores placement, the
/// physical vinyl size, the machine, and the force/speed pair, but no
/// document-specific layer selection or geometry.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CutJobPreset {
    /// Operator-visible name, unique in the saved list.
    pub name: String,
    /// Stable cutter profile id.
    pub profile_id: String,
    /// Placement, tiling, copy, and cut-area settings.
    pub layout: CutLayout,
    /// Force and speed used by the job.
    pub settings: CutterSettings,
    /// Physical vinyl width, in millimetres.
    pub vinyl_width_mm: f32,
    /// Physical vinyl length, in millimetres.
    pub vinyl_length_mm: f32,
    /// Whether width and length were locked together when the job was saved.
    #[serde(default = "lock_cut_ratio_default")]
    pub lock_cut_ratio: bool,
    /// Whether the cut area is grown and shrunk to hold every copy. Sizing the
    /// cut area by hand turns this off.
    #[serde(default = "fit_cut_area_default")]
    pub fit_cut_area_to_job: bool,
    /// Blade, pass, cleanup, and weeding settings for the job.
    #[serde(default)]
    pub production: ProductionSettings,
    /// Last selected material preset, or empty for a custom setup.
    #[serde(default)]
    pub material_id: String,
}

impl CutJobPreset {
    /// Trims the name and clamps every numeric field to a usable range.
    fn sanitized(mut self) -> Option<Self> {
        self.name = self.name.trim().to_string();
        if self.name.is_empty() {
            return None;
        }
        let fallback = CutLayout::default();
        self.layout.media_width_mm =
            finite_dimension(self.layout.media_width_mm, fallback.media_width_mm)
                .clamp(1.0, MAX_VINYL_WIDTH_MM);
        self.layout.media_height_mm =
            finite_dimension(self.layout.media_height_mm, fallback.media_height_mm)
                .clamp(1.0, MAX_VINYL_LENGTH_MM);
        self.layout.origin_x_mm = finite_dimension(self.layout.origin_x_mm, 0.0).max(0.0);
        self.layout.origin_y_mm = finite_dimension(self.layout.origin_y_mm, 0.0).max(0.0);
        self.layout.scale_percent =
            finite_dimension(self.layout.scale_percent, 100.0).clamp(1.0, 1_000.0);
        self.layout.copies_x = self.layout.copies_x.clamp(1, 20);
        self.layout.copies_y = self.layout.copies_y.clamp(1, 20);
        self.layout.gap_mm =
            finite_dimension(self.layout.gap_mm, fallback.gap_mm).clamp(0.0, 100.0);
        self.layout.rotation_degrees = if self.layout.rotation_degrees.is_finite() {
            self.layout.rotation_degrees.rem_euclid(360.0)
        } else {
            0.0
        };
        self.layout.tile_overlap_mm =
            finite_dimension(self.layout.tile_overlap_mm, fallback.tile_overlap_mm)
                .clamp(0.0, 100.0);
        self.layout.calibration = self.layout.calibration.sanitized();
        self.vinyl_width_mm =
            finite_dimension(self.vinyl_width_mm, 584.0).clamp(1.0, MAX_VINYL_WIDTH_MM);
        self.vinyl_length_mm =
            finite_dimension(self.vinyl_length_mm, 24_998.0).clamp(1.0, MAX_VINYL_LENGTH_MM);
        self.settings.normalize_speed(2_000);
        self.production.sanitize();
        Some(self)
    }
}

/// Which of the three stages the cutter panel is showing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelStage {
    /// Machine, material, artwork and layout: everything a job needs.
    Setup,
    /// The job summary, its preflight, and where it is sent. Arrives next.
    Send,
    /// What the machine is doing now, and the wait between batched sheets.
    Cut,
}

impl PanelStage {
    /// The name shown in the stepper.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Setup => "Set up",
            Self::Send => "Send",
            Self::Cut => "Cut",
        }
    }

    /// How far along the flow the stage is, so the stepper can tell an earlier
    /// stage (clickable) from a later one (not there yet).
    const fn order(self) -> u8 {
        match self {
            Self::Setup => 0,
            Self::Send => 1,
            Self::Cut => 2,
        }
    }
}

/// A fill or stroke colour, keyed the way the colour queue keys it.
type ColorKey = Option<(u8, u8, u8)>;

/// One copy of a colour's job, width and height in millimetres.
type ColorSize = (f32, f32);

/// Which group of controls the Set up stage is showing. Splitting the stage
/// into four short screens keeps every setting within a screen or two of the
/// top instead of one long scroll of everything.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SetupTab {
    /// What to cut, its size, and the copies.
    #[default]
    Job,
    /// The machine, its port, force, and speed.
    Cutter,
    /// Vinyl, material preset, blade, and weeding.
    Material,
    /// Print and cut, calibration, saved layouts, and About.
    More,
}

impl SetupTab {
    /// Every tab, in display order.
    const ALL: [Self; 4] = [Self::Job, Self::Cutter, Self::Material, Self::More];

    /// The tab's own label.
    const fn label(self) -> &'static str {
        match self {
            Self::Job => "Job",
            Self::Cutter => "Cutter",
            Self::Material => "Material",
            Self::More => "More",
        }
    }
}

/// One command produced by the CutBear panel.
pub enum CutBearAction {
    /// Nothing was requested.
    None,
    /// Open the app's Settings window.
    OpenSettings,
    /// Open the cutter port and start sending this job.
    Send {
        /// Native serial port path.
        port: PathBuf,
        /// Cutter model and its serial settings.
        profile: CutterProfile,
        /// Validated job in millimetres.
        job: CutJob,
    },
    /// Open the port and send a score job first, then the outline, on one
    /// transport so a mixed sign stays on the same loaded media.
    SendFlow {
        /// Native serial port path.
        port: PathBuf,
        /// Cutter model and its serial settings.
        profile: CutterProfile,
        /// Jobs in send order: score first, then cut through.
        jobs: Vec<CutJob>,
    },
    /// Save the exact stream the Send action would use as a `.capture` file,
    /// without opening the serial port or touching the cutter.
    Capture {
        /// Cutter model and its serial settings.
        profile: CutterProfile,
        /// Jobs in send order: score first, then cut through.
        jobs: Vec<CutJob>,
        /// Score settings when the first job scores before the outline.
        score: Option<CutterSettings>,
    },
    /// Query the selected cutter's live status without starting a job.
    QueryStatus {
        /// Native serial port path.
        port: PathBuf,
        /// Cutter model and its serial settings.
        profile: CutterProfile,
    },
    /// Resume a batch sheet after the listed number of flushed paths.
    Resume {
        /// Native serial port path.
        port: PathBuf,
        /// Machine captured when the batch started.
        profile: CutterProfile,
        /// Sheet geometry from the saved queue.
        job: CutJob,
        /// Paths the worker already flushed before the checkpoint.
        completed_paths: usize,
    },
    /// Hold the job between paths until resumed.
    Pause,
    /// Let a paused job continue.
    ContinueJob,
    /// Stop after the path currently being written.
    Cancel,
    /// Cancel every remaining sheet in the active batch.
    CancelBatch,
    /// Put the canvas into rectangular selection mode for choosing a cut area.
    SelectArea,
    /// Put the canvas into click-selection mode for choosing artwork regions.
    SelectArtwork,
    /// Remove the current selection so the trace covers the whole active layer.
    ClearSelection,
    /// Add one or more files as artwork in the current project.
    AddArtwork,
    /// Leave CutBear and return to the Essentials panels.
    ShowEssentials,
    /// Save a handoff copy of the current project and open it in the standalone
    /// CutBear application.
    OpenInCutBear,
}

/// A CutBear panel command reachable from the keyboard.
///
/// The panel is a side panel, so its chords use the platform's command key
/// (`Ctrl` elsewhere, `Cmd` on macOS) and never take a bare key from a text
/// field or a dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CutBearShortcut {
    /// Start the job the Send button would start.
    Send,
    /// Pause or resume the running job.
    Pause,
    /// Cancel the running job or its batch.
    Cancel,
    /// Recompute the cut preview.
    RefreshPreview,
}

impl CutBearShortcut {
    /// Every shortcut the panel accepts, in display order.
    pub const ALL: [Self; 4] = [Self::Send, Self::Pause, Self::Cancel, Self::RefreshPreview];

    /// The key this command listens for, with the command modifier.
    pub const fn key(self) -> egui::Key {
        match self {
            Self::Send => egui::Key::Enter,
            Self::Pause => egui::Key::P,
            Self::Cancel => egui::Key::Period,
            Self::RefreshPreview => egui::Key::R,
        }
    }

    /// The chord shown in hover text.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Send => "Ctrl+Enter",
            Self::Pause => "Ctrl+P",
            Self::Cancel => "Ctrl+.",
            Self::RefreshPreview => "Ctrl+R",
        }
    }
}

/// The command a key press asks for, or `None` for a key the panel leaves alone.
///
/// Only an unmodified command chord counts, so typing `p` in a name field or
/// pressing `Enter` in a dialog never starts or stops a cut.
pub fn shortcut_for(key: egui::Key, modifiers: egui::Modifiers) -> Option<CutBearShortcut> {
    if !modifiers.command || modifiers.alt || modifiers.shift {
        return None;
    }
    CutBearShortcut::ALL
        .into_iter()
        .find(|shortcut| shortcut.key() == key)
}

/// Consumes the first panel chord pressed this frame.
fn take_shortcut(ui: &egui::Ui) -> Option<CutBearShortcut> {
    ui.input(|input| {
        input.events.iter().find_map(|event| match event {
            egui::Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } => shortcut_for(*key, *modifiers),
            _ => None,
        })
    })
}

/// What the panel is currently doing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum CutStatus {
    /// No job has been started in this session.
    #[default]
    Idle,
    /// The job is being opened, encoded, or sent.
    Working(String),
    /// The cutter accepted every path.
    Finished(String),
    /// The job failed before or during sending.
    Failed(String),
    /// The operator cancelled the job.
    Cancelled(String),
}

/// The live condition reported by the cutter.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum CutterStatusReading {
    /// No status query has run for this machine.
    #[default]
    Unknown,
    /// A status query is in flight.
    Querying,
    /// The cutter buffer is empty and the machine is not paused.
    Ready,
    /// The cutter still has data in its buffer.
    Cutting,
    /// The cutter reported an error or is paused.
    Fault(String),
}

impl CutterStatusReading {
    fn label(&self) -> String {
        match self {
            Self::Unknown => "Cutter status: not queried".to_string(),
            Self::Querying => "Cutter status: querying...".to_string(),
            Self::Ready => "Cutter status: ready".to_string(),
            Self::Cutting => "Cutter status: cutting".to_string(),
            Self::Fault(message) => format!("Cutter status: fault — {message}"),
        }
    }

    fn color(&self, ui: &egui::Ui) -> Color32 {
        match self {
            Self::Ready => Color32::from_rgb(130, 205, 135),
            Self::Fault(_) => Color32::from_rgb(225, 120, 120),
            Self::Querying | Self::Cutting | Self::Unknown => muted(ui),
        }
    }
}

/// What CutBear turns into cutter geometry.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CutSourceMode {
    /// Click-selected artwork across all visible layers. With no selection,
    /// falls back to the active traceable layer or every visible vector path.
    #[default]
    SelectedArtwork,
    /// Visible editable vector path layers.
    VectorLayers,
    /// The active raster layer, traced at a luminance or opacity threshold.
    RasterTrace,
    /// The current selection boundary.
    Selection,
}

impl CutSourceMode {
    /// Label shown in the source picker.
    pub const fn label(self) -> &'static str {
        match self {
            Self::SelectedArtwork => "Selected artwork",
            Self::VectorLayers => "Vector layers",
            Self::RasterTrace => "Active layer trace",
            Self::Selection => "Selection outline",
        }
    }

    /// One-line explanation shown on the picker's own entries.
    pub const fn hint(self) -> &'static str {
        match self {
            Self::SelectedArtwork => {
                "Cut the clicked artwork, or every visible path when nothing is selected"
            }
            Self::VectorLayers => "Cut every visible vector, text, and SVG layer",
            Self::RasterTrace => "Trace the active raster layer and cut the trace",
            Self::Selection => "Cut the outline of the current selection",
        }
    }
}

impl CutStatus {
    fn label(&self) -> &str {
        match self {
            Self::Idle => "Idle",
            Self::Working(label) | Self::Finished(label) | Self::Failed(label) => label,
            Self::Cancelled(label) => label,
        }
    }

    fn is_error(&self) -> bool {
        matches!(self, Self::Failed(_))
    }

    fn is_finished(&self) -> bool {
        matches!(self, Self::Finished(_))
    }
}

/// Status of one sheet in an operator-confirmed batch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum BatchSheetStatus {
    /// Waiting for the operator to load the next sheet and confirm.
    #[default]
    Pending,
    /// The sheet is currently being written to the cutter.
    Sending,
    /// The cutter accepted the sheet.
    Sent,
    /// The sheet failed and can be retried without rebuilding the queue.
    Failed,
    /// The batch was cancelled before this sheet finished.
    Cancelled,
}

impl BatchSheetStatus {
    /// Short label shown in the per-sheet list.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Pending => "Waiting",
            Self::Sending => "Sending",
            Self::Sent => "Sent",
            Self::Failed => "Failed",
            Self::Cancelled => "Cancelled",
        }
    }

    fn is_terminal(self) -> bool {
        matches!(self, Self::Sent | Self::Failed | Self::Cancelled)
    }
}

/// One captured sheet in a batch.
#[derive(Clone, Debug, PartialEq)]
pub struct BatchSheet {
    /// One-based job number in the queue.
    pub index: u32,
    /// One-based tile column.
    pub column: u32,
    /// One-based tile row or color position.
    pub row: u32,
    /// Operator-facing job or vinyl prompt.
    pub label: String,
    /// Geometry captured when the batch started.
    pub job: CutJob,
    /// Sheet length along the roll, in millimetres.
    pub height_mm: f32,
    /// Current send status.
    pub status: BatchSheetStatus,
    /// Paths the worker flushed before the current attempt stopped.
    pub completed_paths: usize,
}

impl BatchSheet {
    /// Label shown for this job, with a fallback for restored old queues.
    pub fn display_label(&self) -> String {
        if self.label.is_empty() {
            format!("Sheet {}", self.index)
        } else {
            self.label.clone()
        }
    }

    /// Paths the worker will send, including every pass.
    pub fn total_paths(&self) -> usize {
        self.job.polylines.len() * usize::from(self.job.passes.max(1))
    }
}

/// What a batch queues between its operator confirmations.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BatchKind {
    /// Sheets of one oversized, tiled job.
    #[default]
    Sheets,
    /// One job per through-cut colour, in colour order.
    Colours,
    /// A score job followed by the outline after the tool change.
    ToolQueue,
}

/// A job sent one piece at a time, with an explicit confirmation between pieces
/// so the operator can load fresh media, swap vinyl, or change the tool.
#[derive(Clone, Debug, PartialEq)]
pub struct CutBatch {
    /// What the queue holds, which decides how its prompts read.
    pub kind: BatchKind,
    /// Sheets in layout order, with geometry fixed when the batch started.
    pub sheets: Vec<BatchSheet>,
    /// Position of the sheet currently sending or awaiting a result.
    pub current: Option<usize>,
    /// Whether the operator cancelled the rest of the queue.
    pub cancelled: bool,
    /// Machine and serial settings captured when the batch started.
    pub profile: CutterProfile,
    /// Serial port captured when the batch started.
    pub port: Option<PathBuf>,
}

/// A resume request for a batch sheet that lost its serial port after at
/// least one flushed path.
#[derive(Clone, Debug, PartialEq)]
pub struct CutResumeRequest {
    /// Port captured when the batch started.
    pub port: PathBuf,
    /// Machine and serial settings captured when the batch started.
    pub profile: CutterProfile,
    /// Sheet geometry captured when the batch started.
    pub job: CutJob,
    /// Last path the worker flushed before the port was lost.
    pub completed_paths: usize,
    /// Total paths in the sheet, including every pass.
    pub total_paths: usize,
}

impl CutBatch {
    /// Number of sheets the cutter accepted.
    pub fn sent_count(&self) -> usize {
        self.sheets
            .iter()
            .filter(|sheet| sheet.status == BatchSheetStatus::Sent)
            .count()
    }

    /// Position of the next sheet that still needs sending.
    pub fn next_pending(&self) -> Option<usize> {
        if self.cancelled {
            return None;
        }
        self.sheets
            .iter()
            .position(|sheet| sheet.status == BatchSheetStatus::Pending)
    }

    /// Whether every sheet reached a terminal status.
    pub fn is_finished(&self) -> bool {
        self.sheets.iter().all(|sheet| sheet.status.is_terminal())
    }
}

/// How the active batch sheet ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BatchOutcome {
    Finished,
    Failed,
    Cancelled,
}

/// What the Send button does with the current layer roles and machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SendPath {
    /// One sheet of a tiled job, sent on its own.
    TiledSheet,
    /// Score first, then wait for the operator to change the tool.
    ToolQueue,
    /// Score and outline in one stream with automatic tool stations.
    AutomaticTools,
    /// A score-only or plain outline job, sent directly.
    Direct,
}

/// Persistent cutter setup, layer selection, preview, and active job state.
pub struct CutBearState {
    /// Ports reported by the operating system and USB discovery.
    pub ports: Vec<PathBuf>,
    /// USB identity for ports that expose one.
    pub usb_devices: Vec<UsbDevice>,
    /// Last port-enumeration error, if any.
    pub ports_error: Option<String>,
    /// Port chosen from the list.
    pub selected_port: Option<PathBuf>,
    /// Manual device path used when the list is empty or the cutter is unusual.
    pub manual_port: String,
    /// Whether `manual_port` should be used instead of `selected_port`.
    pub manual_port_enabled: bool,
    /// Active machine and the custom settings that back it.
    selection: CutterSelection,
    /// Force and speed for the next job.
    pub settings: CutterSettings,
    /// Media and placement for the next job.
    pub layout: CutLayout,
    /// The loaded roll: width, remaining vinyl, and consumed vinyl.
    pub roll: RollStock,
    /// Units used by the linear controls and readouts.
    pub units: CutUnits,
    /// The loaded vinyl: full width, feed type, and the margin its pins take.
    pub vinyl: VinylStock,
    /// Vinyl sizes the user named, shown after the presets in the picker.
    pub saved_vinyl: Vec<SavedVinyl>,
    /// Name typed in the save-size dialog.
    vinyl_save_name: String,
    /// Whether the save-size dialog is open.
    vinyl_save_open: bool,
    /// Blade, pass, cleanup, and weeding settings for the next job.
    pub production: ProductionSettings,
    /// Selected material preset id, or empty for a custom setup.
    pub material_id: String,
    /// Preflight findings for the currently selected job.
    pub preflight: Option<PreflightReport>,
    /// Sheet index the current preflight report describes.
    preflight_sheet: usize,
    /// Whether this panel is hosted inside ImageBear and can offer the
    /// Essentials workspace and the standalone CutBear handoff.
    pub host_is_imagebear: bool,
    /// Whether the panel is showing the Send stage's review of the job.
    reviewing_send: bool,
    /// Named layouts saved for repeat cuts.
    saved_jobs: Vec<CutJobPreset>,
    /// Name typed for the next saved job.
    job_name: String,
    /// Highlighted entry in the saved-job picker.
    selected_saved_job: Option<usize>,
    /// Keep the cut width and length proportional when either one changes.
    pub lock_cut_ratio: bool,
    /// Keep the artwork's width and height proportional while sizing it.
    pub lock_artwork_ratio: bool,
    /// Whether the cut area is grown and shrunk to hold every copy. Sizing the
    /// cut area by hand turns this off.
    pub fit_cut_area_to_job: bool,
    /// Which document content becomes cutter geometry.
    pub source: CutSourceMode,
    /// Threshold used when `source` is `RasterTrace`.
    pub trace: RasterTraceSettings,
    /// Whether a raster trace is clipped to the current selection.
    pub trace_inside_selection: bool,
    /// Per-layer cut roles. A layer without an entry is cut through.
    layer_roles: HashMap<LayerId, LayerRole>,
    /// Force and speed for fold lines scored before the outline.
    pub score_settings: CutterSettings,
    /// Copies requested for each colour before its job is queued.
    color_quantities: HashMap<Option<(u8, u8, u8)>, u32>,
    /// Colours unticked in the Send panel, left out of the colour queue.
    color_excluded: HashSet<Option<(u8, u8, u8)>>,
    /// The pending colour whose "next colour" prompt was closed for now.
    batch_prompt_hidden: Option<usize>,
    /// Colour currently shown in the large preview, if a colour preview is active.
    pub color_preview: Option<Option<(u8, u8, u8)>>,
    /// Placement the colour preview was built with. Each colour job is sized to
    /// its own artwork, so the sheet shows what that colour really needs.
    color_layout: Option<CutLayout>,
    /// Whether the Send preview was deliberately left on the whole job, so the
    /// automatic colour focus does not take it over again.
    color_preview_off: bool,
    /// One copy of every colour job, measured on the last preview rebuild so
    /// the colour list can quote each colour's own size.
    color_sizes: HashMap<ColorKey, ColorSize>,
    /// Which group of controls the Set up stage is showing.
    setup_tab: SetupTab,
    /// Machines loaded from the machines directory, in file order.
    machines: Vec<MachineProfile>,
    /// Index of the loaded machine that is active, if one is.
    pub active_machine: Option<usize>,
    /// Why a machine profile file could not be used.
    pub machines_warning: Option<String>,
    /// Manual print-and-cut correction from two measured marks.
    pub print_cut: PrintCutCorrection,
    /// Whether the next job is aligned to a printed sheet.
    pub print_cut_enabled: bool,
    /// Why the print-and-cut correction could not be solved.
    pub print_cut_error: Option<String>,
    /// Registration cross arm, in millimetres.
    pub mark_mm: f32,
    /// Distance from the artwork corner to a mark centre, in millimetres.
    pub mark_inset_mm: f32,
    /// Measured mark positions on the loaded sheet, in millimetres.
    pub measured_marks: [[f32; 2]; 2],
    /// Resolution of a scanned sheet, in dots per inch.
    pub scan_dpi: f32,
    /// Current preview, rebuilt when the document or settings change.
    pub preview: Option<CutPlan>,
    /// Tiled sheets when the artwork is larger than the media.
    pub tiling: Option<TiledCutPlan>,
    /// Zero-based index of the selected tiled sheet.
    pub sheet_index: usize,
    /// Why the current preview could not be built.
    pub preview_error: Option<String>,
    /// Set when an input changed and the preview needs rebuilding.
    preview_dirty: bool,
    /// Last document and edit signature used to invalidate the preview.
    last_signature: Option<(usize, usize, u64, u64, u32, u32, u32)>,
    /// Last tab the panel was shown for; changing tabs resets layer selection.
    last_doc: Option<u64>,
    /// Whether a port scan has run.
    ports_scanned: bool,
    /// When the port list was last scanned.
    ports_refreshed_at: Option<std::time::Instant>,
    /// Operator-confirmed sheet queue, when one is running or being reviewed.
    pub batch: Option<CutBatch>,
    /// Whether the batch confirmation is showing.
    pub batch_confirm: bool,
    /// Last status shown to the operator.
    pub status: CutStatus,
    /// Latest live condition reported by the selected cutter.
    pub cutter_status: CutterStatusReading,
    /// Latest worker progress.
    pub progress: Option<JobProgress>,
    /// Distance already drawn by the cut simulation, in millimetres.
    pub simulation_mm: f32,
    /// Whether the cut simulation is advancing on each frame.
    pub simulating: bool,
    /// Whether the preview draws path order, starts, and travel moves.
    pub show_cut_order: bool,
    /// Most recent terminal jobs, newest first.
    pub ledger: Vec<JobLedgerEntry>,
    /// Set when the queue or ledger changed and should be persisted.
    queue_dirty: bool,
    /// Last progress checkpoint write, which throttles persistence.
    last_queue_checkpoint: std::time::Instant,
    /// Automatic resumes already used for each batch-sheet position.
    resume_attempts: HashMap<usize, u8>,
    /// A resume the application shell should start after a port loss.
    auto_resume: Option<CutResumeRequest>,
    /// The active worker, if a job is running.
    job: Option<JobHandle>,
}

impl Default for CutBearState {
    fn default() -> Self {
        let selection = CutterSelection::default();
        Self {
            ports: Vec::new(),
            usb_devices: Vec::new(),
            ports_error: None,
            selected_port: None,
            manual_port: String::new(),
            manual_port_enabled: false,
            selection,
            settings: selection.profile().default_settings(),
            layout: CutLayout::default(),
            roll: RollStock {
                width_mm: selection.profile().max_media_width_mm,
                remaining_mm: 24_998.0,
                used_mm: 0.0,
            },
            units: CutUnits::Millimeters,
            vinyl: VinylStock::plain(selection.profile().max_media_width_mm),
            saved_vinyl: Vec::new(),
            vinyl_save_name: String::new(),
            vinyl_save_open: false,
            production: ProductionSettings::default(),
            material_id: String::new(),
            preflight: None,
            preflight_sheet: 0,
            host_is_imagebear: true,
            reviewing_send: false,
            saved_jobs: Vec::new(),
            job_name: String::new(),
            selected_saved_job: None,
            lock_cut_ratio: true,
            lock_artwork_ratio: true,
            fit_cut_area_to_job: true,
            source: CutSourceMode::SelectedArtwork,
            trace: RasterTraceSettings::default(),
            trace_inside_selection: true,
            layer_roles: HashMap::new(),
            color_quantities: HashMap::new(),
            color_excluded: HashSet::new(),
            batch_prompt_hidden: None,
            color_preview: None,
            color_layout: None,
            color_preview_off: false,
            color_sizes: HashMap::new(),
            setup_tab: SetupTab::default(),
            score_settings: CutterSettings::new(30, 60),
            machines: Vec::new(),
            active_machine: None,
            machines_warning: None,
            print_cut: PrintCutCorrection::identity(),
            print_cut_enabled: false,
            print_cut_error: None,
            mark_mm: cutbear_core::DEFAULT_MARK_MM,
            mark_inset_mm: cutbear_core::DEFAULT_MARK_INSET_MM,
            measured_marks: [[0.0; 2]; 2],
            scan_dpi: cutbear_core::DEFAULT_SCAN_DPI,
            preview: None,
            tiling: None,
            sheet_index: 0,
            preview_error: None,
            preview_dirty: true,
            last_signature: None,
            last_doc: None,
            ports_scanned: false,
            ports_refreshed_at: None,
            batch: None,
            batch_confirm: false,
            status: CutStatus::Idle,
            cutter_status: CutterStatusReading::Unknown,
            progress: None,
            simulation_mm: 0.0,
            simulating: false,
            show_cut_order: false,
            ledger: Vec::new(),
            queue_dirty: false,
            last_queue_checkpoint: std::time::Instant::now(),
            resume_attempts: HashMap::new(),
            auto_resume: None,
            job: None,
        }
    }
}

impl CutBearState {
    /// State for the standalone CutBear app, where the document selection
    /// belongs to the pixel editor and never selects cutter geometry.
    pub fn standalone() -> Self {
        Self {
            host_is_imagebear: false,
            ..Self::default()
        }
    }

    /// Clears document-specific state while keeping the send queue and ledger.
    /// Opening another project must not discard a parked queue; a sheet that
    /// was sending is marked failed so its checkpoint can be retried.
    pub fn reset_for_document(&mut self) {
        // The host is a property of this embedding, not of the document. A
        // reset must not quietly restore ImageBear's cut-selection semantics.
        let host_is_imagebear = self.host_is_imagebear;
        let batch = self.batch.take();
        let ledger = std::mem::take(&mut self.ledger);
        let dirty = self.queue_dirty;
        let checkpoint = self.last_queue_checkpoint;
        let roll = self.roll;
        let vinyl = self.vinyl;
        let saved_vinyl = self.saved_vinyl.clone();
        let units = self.units;
        *self = Self::default();
        self.host_is_imagebear = host_is_imagebear;
        if let Some(mut batch) = batch {
            if let Some(position) = batch.current.take()
                && let Some(sheet) = batch.sheets.get_mut(position)
            {
                sheet.status = BatchSheetStatus::Failed;
            }
            self.batch = Some(batch);
        }
        self.ledger = ledger;
        self.queue_dirty = dirty;
        self.last_queue_checkpoint = checkpoint;
        self.roll = roll;
        self.vinyl = vinyl;
        self.saved_vinyl = saved_vinyl;
        self.units = units;
        self.roll.width_mm = self.vinyl.usable_width_mm();
        self.resume_attempts.clear();
        self.auto_resume = None;
    }

    /// Restores an unfinished batch and the recent-job ledger. A `Sending`
    /// sheet becomes pending again, and its saved path checkpoint is kept.
    pub fn restore_queue(&mut self, saved: SavedQueue) -> Option<usize> {
        self.ledger = saved.ledger;
        self.ledger.truncate(MAX_LEDGER_ENTRIES);
        self.queue_dirty = false;
        if let Some(roll) = saved.roll
            && let Ok(roll) = RollStock::with_used(roll.width_mm, roll.remaining_mm, roll.used_mm)
        {
            self.roll = roll;
            self.clamp_layout_to_profile();
            self.preview_dirty = true;
        }
        let batch = saved.batch?.into_batch();
        if batch.is_finished() {
            return None;
        }
        let pending = batch
            .sheets
            .iter()
            .filter(|sheet| sheet.status == BatchSheetStatus::Pending)
            .count();
        self.batch = Some(batch);
        self.batch_confirm = false;
        self.resume_attempts.clear();
        self.auto_resume = None;
        self.status = CutStatus::Working(format!(
            "Restored {pending} pending sheet(s); confirm the next sheet"
        ));
        Some(pending)
    }

    /// The persistent queue and ledger record for this state.
    pub fn queue_snapshot(&self) -> SavedQueue {
        SavedQueue {
            version: SEND_QUEUE_VERSION,
            batch: self.batch.as_ref().map(CutBatch::saved),
            ledger: self.ledger.clone(),
            roll: Some(self.roll),
        }
    }

    /// Returns whether the queue or ledger changed since the last save.
    pub fn take_queue_dirty(&mut self) -> bool {
        std::mem::take(&mut self.queue_dirty)
    }

    /// Takes a resume request produced by a lost batch-sheet port.
    pub fn take_resume_request(&mut self) -> Option<CutResumeRequest> {
        self.auto_resume.take()
    }

    /// Number of paths already flushed for the sheet the batch is sending.
    pub fn batch_resume_from(&self) -> usize {
        self.batch
            .as_ref()
            .and_then(|batch| {
                batch
                    .current
                    .and_then(|position| batch.sheets.get(position))
            })
            .map_or(0, |sheet| sheet.completed_paths)
    }

    fn push_ledger(&mut self, entry: JobLedgerEntry) {
        self.ledger.insert(0, entry);
        self.ledger.truncate(MAX_LEDGER_ENTRIES);
        self.queue_dirty = true;
    }

    /// Plans a resume from the saved checkpoint after a serial failure.
    ///
    /// A resume is only safe at a path boundary: the failed path is not
    /// counted, the worker header is rewritten, and every path up to the
    /// checkpoint is skipped. With no flushed path, a completed sheet, or no
    /// captured port, the sheet fails normally.
    fn plan_batch_resume(
        &mut self,
        position: usize,
        completed_paths: usize,
    ) -> Option<CutResumeRequest> {
        let batch = self.batch.as_ref()?;
        if batch.cancelled || batch.current != Some(position) {
            return None;
        }
        let sheet = batch.sheets.get(position)?;
        if sheet.status != BatchSheetStatus::Sending {
            return None;
        }
        let total_paths = sheet.total_paths();
        if completed_paths == 0 || completed_paths >= total_paths {
            return None;
        }
        let port = batch.port.clone()?;
        let profile = batch.profile;
        let job = sheet.job.clone();
        let attempt = self.resume_attempts.get(&position).copied().unwrap_or(0);
        if attempt >= MAX_BATCH_RESUME_ATTEMPTS {
            return None;
        }
        self.resume_attempts.insert(position, attempt + 1);
        self.status = CutStatus::Working(format!(
            "Port lost after path {completed_paths} of {total_paths}; reconnecting (attempt {} of {MAX_BATCH_RESUME_ATTEMPTS})...",
            attempt + 1
        ));
        Some(CutResumeRequest {
            port,
            profile,
            job,
            completed_paths,
            total_paths,
        })
    }

    fn update_batch_progress(&mut self, completed_paths: usize, terminal: bool) {
        let Some(batch) = self.batch.as_mut() else {
            return;
        };
        let Some(position) = batch.current else {
            return;
        };
        let Some(sheet) = batch.sheets.get_mut(position) else {
            return;
        };
        sheet.completed_paths = completed_paths.min(sheet.total_paths());
        if terminal || self.last_queue_checkpoint.elapsed() >= std::time::Duration::from_millis(500)
        {
            self.last_queue_checkpoint = std::time::Instant::now();
            self.queue_dirty = true;
        }
    }

    fn record_single_job(&mut self, outcome: BatchOutcome) {
        let Some(progress) = self.progress else {
            return;
        };
        let status = match outcome {
            BatchOutcome::Finished => LedgerStatus::Finished,
            BatchOutcome::Failed => LedgerStatus::Failed,
            BatchOutcome::Cancelled => LedgerStatus::Cancelled,
        };
        let message = match &self.status {
            CutStatus::Failed(message) | CutStatus::Cancelled(message) => Some(message.clone()),
            _ => None,
        };
        self.push_ledger(JobLedgerEntry::new(
            "Cut job",
            self.profile().display_name,
            status,
            progress.completed_paths,
            progress.total_paths,
            message,
        ));
    }

    /// The active cutter profile, derived from the current selection.
    pub fn profile(&self) -> CutterProfile {
        self.selection.profile()
    }

    /// Editable custom cutter settings.
    pub fn custom(&self) -> &CustomCutter {
        self.selection.custom()
    }

    /// Editable custom cutter settings.
    pub fn custom_mut(&mut self) -> &mut CustomCutter {
        self.selection.custom_mut()
    }

    /// Whether the custom cutter is selected.
    pub fn is_custom(&self) -> bool {
        self.selection.is_custom()
    }

    /// Machines loaded from the machines directory.
    pub fn machines(&self) -> &[MachineProfile] {
        &self.machines
    }

    /// Replaces the loaded machines, keeping the active one when it is still
    /// installed. A directory problem is shown in Setup.
    pub fn set_machines(&mut self, machines: Vec<MachineProfile>, warning: Option<String>) {
        self.active_machine = self.active_machine.filter(|index| *index < machines.len());
        self.machines = machines;
        self.machines_warning = warning;
    }

    /// Name of the active machine, or the built-in or custom cutter.
    pub fn machine_name(&self) -> &str {
        match self.machine() {
            Some(machine) => machine.name.as_str(),
            None => self.selection.display_name(),
        }
    }

    fn machine(&self) -> Option<&MachineProfile> {
        self.active_machine
            .and_then(|index| self.machines.get(index))
    }

    /// Selects an installed machine and applies its limits, serial settings,
    /// and default force and speed.
    pub fn select_machine(&mut self, index: usize) -> bool {
        let Some(machine) = self.machines.get(index).cloned() else {
            return false;
        };
        self.selection.select_custom();
        self.selection.set_custom(machine.cutter());
        self.active_machine = Some(index);
        self.cutter_status = CutterStatusReading::Unknown;
        self.settings = self.profile().default_settings();
        self.clamp_layout_to_profile();
        self.preview_dirty = true;
        true
    }

    /// Saved repeat-job layouts, newest first.
    pub fn saved_jobs(&self) -> &[CutJobPreset] {
        &self.saved_jobs
    }

    /// Restores the saved-job list loaded from preferences.
    pub fn set_saved_jobs(&mut self, jobs: Vec<CutJobPreset>) {
        self.saved_jobs = jobs
            .into_iter()
            .filter_map(CutJobPreset::sanitized)
            .take(MAX_SAVED_JOBS)
            .collect();
        self.selected_saved_job = self
            .selected_saved_job
            .filter(|index| *index < self.saved_jobs.len());
    }

    /// Sets the display units used by the linear controls.
    pub fn set_units(&mut self, units: CutUnits) {
        if self.units != units {
            self.units = units;
            // Placement errors carry sizes, so rebuild them in the new units.
            self.preview_dirty = true;
        }
    }

    /// A plotter error written in the operator's display units, so a message
    /// never mixes inches with millimetres.
    fn describe_error(&self, error: &PlotterError) -> String {
        match error {
            PlotterError::DoesNotFitMedia {
                width_mm,
                height_mm,
                media_width_mm,
                media_height_mm,
            } => {
                let placed = format!(
                    "The cut is {} and does not fit the {} cut area",
                    self.units.format_pair(*width_mm as f32, *height_mm as f32),
                    self.units
                        .format_pair(*media_width_mm as f32, *media_height_mm as f32)
                );
                // The placed size already includes the origin, so name it when
                // it is the reason the job runs past the cut area.
                if self.layout.origin_x_mm > 0.05 || self.layout.origin_y_mm > 0.05 {
                    format!(
                        "{placed}; it starts at origin {} across and {} down",
                        self.units.format_length(self.layout.origin_x_mm),
                        self.units.format_length(self.layout.origin_y_mm)
                    )
                } else {
                    placed
                }
            }
            other => other.to_string(),
        }
    }

    /// Sets the loaded vinyl and keeps the roll and cut area inside its usable
    /// width, so pin-feed margins are never treated as cuttable.
    pub fn set_vinyl(&mut self, vinyl: VinylStock) {
        self.vinyl = vinyl.clamped();
        let usable = self.vinyl.usable_width_mm();
        self.roll.width_mm = usable;
        self.layout.media_width_mm = self.layout.media_width_mm.min(usable);
        self.clamp_layout_to_profile();
        self.preview_dirty = true;
    }

    /// Keeps the loaded vinyl under a name in the picker, replacing a matching
    /// name so re-saving updates it. An empty name is refused.
    pub fn save_vinyl(&mut self, name: &str) -> bool {
        let Some(saved) = SavedVinyl::sanitized(name, self.vinyl) else {
            return false;
        };
        if let Some(existing) = self
            .saved_vinyl
            .iter_mut()
            .find(|item| item.name.eq_ignore_ascii_case(&saved.name))
        {
            *existing = saved;
        } else {
            if self.saved_vinyl.len() >= MAX_SAVED_VINYL {
                self.saved_vinyl.pop();
            }
            self.saved_vinyl.insert(0, saved);
        }
        true
    }

    /// Marks the layout as edited outside the panel: the next frame rebuilds
    /// the preview, and the layout stays inside the machine and the vinyl.
    pub fn layout_changed(&mut self) {
        self.clamp_layout_to_profile();
        self.preview_dirty = true;
    }

    /// Drops the saved vinyl size at `index` from the picker.
    pub fn forget_saved_vinyl(&mut self, index: usize) -> bool {
        if index >= self.saved_vinyl.len() {
            return false;
        }
        self.saved_vinyl.remove(index);
        true
    }

    /// Stores the current layout under the typed name, replacing a matching
    /// name so a re-save updates the existing job instead of duplicating it.
    pub fn save_current_job(&mut self) -> bool {
        let name = self.job_name.trim();
        if name.is_empty() {
            return false;
        }
        let preset = CutJobPreset {
            name: name.to_string(),
            profile_id: self.profile().id.to_string(),
            layout: self.layout,
            settings: self.settings,
            vinyl_width_mm: self.roll.width_mm,
            vinyl_length_mm: self.roll.total_mm(),
            lock_cut_ratio: self.lock_cut_ratio,
            fit_cut_area_to_job: self.fit_cut_area_to_job,
            production: self.production,
            material_id: self.material_id.clone(),
        };
        let position = self
            .saved_jobs
            .iter()
            .position(|job| job.name.eq_ignore_ascii_case(name));
        if let Some(position) = position {
            self.saved_jobs[position] = preset;
        } else {
            self.saved_jobs.insert(0, preset);
            self.saved_jobs.truncate(MAX_SAVED_JOBS);
        }
        self.selected_saved_job = self
            .saved_jobs
            .iter()
            .position(|job| job.name.eq_ignore_ascii_case(name));
        self.job_name.clear();
        true
    }

    /// Removes one saved job and keeps the selection inside the list.
    pub fn delete_saved_job(&mut self, index: usize) {
        if index >= self.saved_jobs.len() {
            return;
        }
        self.saved_jobs.remove(index);
        self.selected_saved_job = if self.saved_jobs.is_empty() {
            None
        } else {
            Some(index.min(self.saved_jobs.len() - 1))
        };
    }

    /// Applies a saved job, including its machine, vinyl size, placement, and
    /// force/speed pair. The layout is clamped to the selected machine.
    pub fn apply_saved_job(&mut self, index: usize) -> bool {
        let Some(preset) = self.saved_jobs.get(index).cloned() else {
            return false;
        };
        if let Some(index) = self
            .machines
            .iter()
            .position(|machine| machine.id == preset.profile_id)
        {
            self.select_machine(index);
        } else if preset.profile_id == CUSTOM_CUTTER_ID {
            if !self.is_custom() {
                self.select_custom();
            }
        } else if let Some(profile) = cutter_profile(&preset.profile_id)
            && self.selection.id() != profile.id
        {
            self.select_profile(*profile);
        }
        self.layout = preset.layout;
        self.settings = preset.settings;
        let mut roll = self.roll;
        roll.width_mm = preset.vinyl_width_mm;
        let _ = roll.set_length_mm(preset.vinyl_length_mm);
        self.roll = roll;
        self.lock_cut_ratio = preset.lock_cut_ratio;
        self.fit_cut_area_to_job = preset.fit_cut_area_to_job;
        self.production = preset.production;
        self.production.sanitize();
        self.material_id = preset.material_id;
        self.job_name = preset.name.clone();
        let profile = self.profile();
        self.settings.force_gf = self
            .settings
            .force_gf
            .clamp(profile.min_force_gf, profile.max_force_gf);
        self.settings.normalize_speed(profile.max_speed_mm_s);
        self.clamp_layout_to_profile();
        self.preview_dirty = true;
        true
    }

    /// Whether a cut is currently being sent.
    pub fn is_running(&self) -> bool {
        self.job.is_some()
    }

    /// The stage the panel shows: a running job is the Cut stage, a job under
    /// review is Send, and everything else is Set up.
    pub fn stage(&self) -> PanelStage {
        if self.is_running() {
            PanelStage::Cut
        } else if self.reviewing_send {
            PanelStage::Send
        } else {
            PanelStage::Setup
        }
    }

    /// Shows the Send stage so the job can be looked over before it is sent,
    /// focused on the first ticked colour when the artwork holds several.
    pub fn review_send(&mut self) {
        self.reviewing_send = true;
        self.color_preview_off = false;
    }

    /// Returns to the Set up stage without sending anything, leaving any colour
    /// preview behind so the sheet is the whole job again.
    pub fn close_review(&mut self) {
        self.reviewing_send = false;
        if self.color_preview.take().is_some() {
            self.color_layout = None;
            self.color_preview_off = false;
            self.preview_dirty = true;
        }
    }

    /// Applies a material preset's starting force, speed, blade, pass, and
    /// mirror values without changing the operator's weeding or layout choices.
    pub fn apply_material(&mut self, preset: &MaterialPreset) {
        self.material_id = preset.id.to_string();
        self.settings = preset.settings();
        self.production.passes = preset.passes;
        self.production.blade_offset_mm = preset.blade_offset_mm;
        self.production.overcut_mm = preset.overcut_mm;
        self.layout.mirror_horizontal = preset.mirror_horizontal;
        let profile = self.profile();
        self.settings.force_gf = self
            .settings
            .force_gf
            .clamp(profile.min_force_gf, profile.max_force_gf);
        self.settings.normalize_speed(profile.max_speed_mm_s);
        self.preview_dirty = true;
    }

    /// Whether the running cut belongs to a batch sheet rather than a test or
    /// single-sheet job.
    fn is_batch_sheet_running(&self) -> bool {
        self.batch
            .as_ref()
            .is_some_and(|batch| batch.current.is_some())
    }

    /// Selects a cutter and brings the layout and settings within its limits.
    ///
    /// The machine limits are authoritative: switching from a wide cutter to a
    /// narrow one clamps the media and origin instead of producing a preview
    /// that the selected machine cannot cut.
    pub fn select_profile(&mut self, profile: CutterProfile) {
        if self.selection.id() == profile.id {
            return;
        }
        self.selection.select_built_in(profile);
        self.active_machine = None;
        self.cutter_status = CutterStatusReading::Unknown;
        self.settings = self.profile().default_settings();
        self.clamp_layout_to_profile();
        self.preview_dirty = true;
    }

    /// Selects the editable custom cutter and applies its defaults.
    pub fn select_custom(&mut self) {
        self.selection.select_custom();
        self.active_machine = None;
        self.cutter_status = CutterStatusReading::Unknown;
        self.settings = self.profile().default_settings();
        self.clamp_layout_to_profile();
        self.preview_dirty = true;
    }

    /// Restores saved custom settings, clamping the job if it is active.
    pub fn set_custom(&mut self, custom: CustomCutter) {
        self.selection.set_custom(custom);
        if self.selection.is_custom() {
            self.clamp_job_to_profile();
            self.preview_dirty = true;
        }
    }

    /// Applies edits from the custom controls without replacing the current job force or speed.
    pub fn apply_custom_edits(&mut self) {
        self.selection.sanitize_custom();
        if self.selection.is_custom() {
            self.clamp_job_to_profile();
            self.preview_dirty = true;
        }
    }

    fn clamp_job_to_profile(&mut self) {
        let profile = self.profile();
        self.settings.force_gf = self
            .settings
            .force_gf
            .clamp(profile.min_force_gf, profile.max_force_gf);
        self.settings.normalize_speed(profile.max_speed_mm_s);
        self.clamp_layout_to_profile();
    }

    fn clamp_layout_to_profile(&mut self) {
        let profile = self.profile();
        let width_mm = finite_dimension(self.roll.width_mm, profile.max_media_width_mm)
            .clamp(1.0, MAX_VINYL_WIDTH_MM);
        let max_total_mm = profile.max_media_length_mm.clamp(1.0, MAX_VINYL_LENGTH_MM);
        let used_mm = finite_dimension(self.roll.used_mm, 0.0).clamp(0.0, max_total_mm);
        let remaining_mm = finite_dimension(self.roll.remaining_mm, max_total_mm - used_mm)
            .clamp(0.0, max_total_mm - used_mm);
        self.roll = RollStock {
            width_mm,
            remaining_mm,
            used_mm,
        };
        let max_cut_width = profile.max_media_width_mm.min(self.roll.width_mm);
        let max_cut_length = profile.max_media_length_mm.min(self.roll.remaining_mm);
        self.layout.media_width_mm = self
            .layout
            .media_width_mm
            .clamp(1.0, max_cut_width.max(1.0));
        if max_cut_length >= 1.0 {
            self.layout.media_height_mm = self.layout.media_height_mm.clamp(1.0, max_cut_length);
            self.layout.origin_y_mm = self.layout.origin_y_mm.clamp(0.0, max_cut_length);
        } else {
            // Keep the cut area while the roll is empty so loading a new roll
            // can restore the preview without re-entering the job length.
            let profile_length_mm = profile.max_media_length_mm.clamp(1.0, MAX_VINYL_LENGTH_MM);
            self.layout.media_height_mm = self.layout.media_height_mm.clamp(1.0, profile_length_mm);
            self.layout.origin_y_mm = self.layout.origin_y_mm.clamp(0.0, profile_length_mm);
        }
        self.layout.origin_x_mm = self.layout.origin_x_mm.clamp(0.0, max_cut_width.max(0.0));
        self.layout.rotation_degrees = if self.layout.rotation_degrees.is_finite() {
            self.layout.rotation_degrees.rem_euclid(360.0)
        } else {
            0.0
        };
    }

    /// Loads a fresh roll of the currently loaded length.
    ///
    /// Consumed vinyl is cleared and the remaining length is refilled. The
    /// cut area is kept, so a job that emptied the roll can be previewed
    /// again without editing the vinyl length and remaining controls.
    pub fn load_new_roll(&mut self) -> bool {
        let length_mm = self.roll.total_mm();
        if !length_mm.is_finite() || length_mm <= 0.0 {
            return false;
        }
        self.roll.used_mm = 0.0;
        self.roll.remaining_mm = length_mm;
        self.clamp_layout_to_profile();
        self.preview_dirty = true;
        self.queue_dirty = true;
        true
    }

    /// The device path that will be opened for the next job.
    pub fn effective_port(&self) -> Option<PathBuf> {
        if self.manual_port_enabled {
            let manual = self.manual_port.trim();
            return (!manual.is_empty()).then(|| PathBuf::from(manual));
        }
        self.selected_port
            .clone()
            .or_else(|| self.ports.first().cloned())
    }

    /// Shows a connection attempt while a reopen retry is running on a
    /// worker thread.
    pub fn set_connecting(&mut self, message: impl Into<String>) {
        self.status = CutStatus::Working(message.into());
    }

    /// Records a worker resumed from a saved path checkpoint.
    pub fn set_resumed_job(&mut self, job: JobHandle, completed_paths: usize, total_paths: usize) {
        self.progress = Some(JobProgress {
            completed_paths,
            total_paths,
            bytes_written: 0,
            total_bytes: 0,
        });
        self.status = CutStatus::Working(format!(
            "Resumed after path {completed_paths} of {total_paths}"
        ));
        self.job = Some(job);
    }

    /// Records a live condition returned by a status query.
    pub fn set_cutter_condition(&mut self, condition: CutterCondition) {
        self.cutter_status = match condition {
            CutterCondition::Ready => CutterStatusReading::Ready,
            CutterCondition::Cutting => CutterStatusReading::Cutting,
            CutterCondition::Fault(message) => CutterStatusReading::Fault(message),
        };
    }

    /// Records a status-query failure, separate from the cut job.
    pub fn set_cutter_status_error(&mut self, message: String) {
        self.cutter_status = CutterStatusReading::Fault(message);
    }

    /// Returns the job line to idle after a status query finishes.
    pub fn finish_status_query(&mut self) {
        self.status = CutStatus::Idle;
    }

    /// Records a started worker and resets progress.
    pub fn set_job(&mut self, job: JobHandle) {
        self.progress = Some(JobProgress::default());
        let sheet_label = self.batch.as_ref().and_then(|batch| {
            batch
                .current
                .map(|position| format!("Sending job {} of {}", position + 1, batch.sheets.len()))
        });
        self.status =
            CutStatus::Working(sheet_label.unwrap_or_else(|| "Sending cut job".to_string()));
        self.job = Some(job);
    }

    /// Reports a failure that happened before a worker could start.
    pub fn set_error(&mut self, message: impl Into<String>) {
        let message = message.into();
        self.status = CutStatus::Failed(message.clone());
        let entry = if let Some(batch) = self.batch.as_mut() {
            let total = batch.sheets.len();
            if let Some(position) = batch.current.take()
                && let Some(sheet) = batch.sheets.get_mut(position)
            {
                sheet.status = BatchSheetStatus::Failed;
                Some(JobLedgerEntry::new(
                    format!("Job {} of {total}", position + 1),
                    batch.profile.display_name,
                    LedgerStatus::Failed,
                    sheet.completed_paths,
                    sheet.total_paths(),
                    Some(message),
                ))
            } else {
                None
            }
        } else {
            None
        };
        if let Some(entry) = entry {
            self.push_ledger(entry);
        } else {
            self.queue_dirty = true;
        }
    }

    /// Holds the running job between paths. The cutter keeps cutting what it
    /// has already buffered, so this stops new paths rather than the machine.
    pub fn pause(&mut self) {
        if let Some(job) = &self.job {
            job.pause();
            self.status = CutStatus::Working("Pausing after the current path".to_string());
        }
    }

    /// Lets a paused job continue.
    pub fn resume(&mut self) {
        if let Some(job) = &self.job {
            job.resume();
            self.status = CutStatus::Working("Resuming cut job".to_string());
        }
    }

    /// Whether the operator has paused the running job.
    pub fn is_paused(&self) -> bool {
        self.job.as_ref().is_some_and(JobHandle::is_paused)
    }

    /// Requests cancellation without dropping the worker before its last path.
    pub fn cancel(&mut self) {
        if let Some(job) = &self.job {
            job.cancel();
            self.status = CutStatus::Working("Cancelling after current path".to_string());
        }
    }

    /// Starts an operator-confirmed batch from the tiled sheets and returns
    /// the first job to send. Geometry is captured now, so later preview edits
    /// cannot change sheets that were already confirmed.
    pub fn start_batch(&mut self) -> Option<CutJob> {
        if self.is_running() {
            return None;
        }
        let tiling = self.tiling.as_ref()?;
        if tiling.sheets.len() < 2 {
            return None;
        }
        let sheets = tiling
            .sheets
            .iter()
            .map(|sheet| BatchSheet {
                index: sheet.index,
                column: sheet.column,
                row: sheet.row,
                label: format!(
                    "Sheet {} · col {}, row {}",
                    sheet.index, sheet.column, sheet.row
                ),
                job: sheet.job.clone(),
                height_mm: sheet.height_mm,
                status: BatchSheetStatus::Pending,
                completed_paths: 0,
            })
            .collect();
        self.clear_colour_preview();
        self.batch = Some(CutBatch {
            kind: BatchKind::Sheets,
            sheets,
            current: None,
            cancelled: false,
            profile: self.profile(),
            port: self.effective_port(),
        });
        self.batch_confirm = false;
        self.resume_attempts.clear();
        self.auto_resume = None;
        self.queue_dirty = true;
        self.send_batch_sheet(0)
    }

    /// Starts a color-separated queue and returns the first job to send.
    ///
    /// Each through-cut color becomes one operator-confirmed job. The jobs
    /// share the current layout and cut settings, so changing vinyl and
    /// confirming the next job cuts the next color from the same origin.
    pub fn start_color_batch(&mut self, doc: &CanvasDoc) -> Result<Option<CutJob>, PlotterError> {
        if self.tiling.is_some() {
            return Err(PlotterError::TiledColorQueue);
        }
        if self.is_running() || self.batch.is_some() {
            return Ok(None);
        }
        let all_groups = color_groups(doc, &self.layer_roles);
        if all_groups.is_empty() {
            return Err(PlotterError::NoCutLayers);
        }
        let groups: Vec<_> = all_groups
            .into_iter()
            .filter(|group| {
                self.color_selected(group.color.map(|color| (color.r, color.g, color.b)))
            })
            .collect();
        if groups.is_empty() {
            return Ok(None);
        }
        let total = groups.len();
        let mut sheets = Vec::with_capacity(total);
        for (position, group) in groups.into_iter().enumerate() {
            let color = group.color.map(|color| (color.r, color.g, color.b));
            let layout = self.color_cut_layout(doc, color);
            let copies = layout
                .copies_x
                .max(1)
                .saturating_mul(layout.copies_y.max(1));
            let mut separated =
                build_color_cut_plan(doc, &self.layer_roles, layout, self.settings, color)?;
            self.apply_print_cut(&mut separated.plan, layout);
            self.apply_production_to_plan(&mut separated.plan);
            sheets.push(BatchSheet {
                index: position as u32 + 1,
                column: 1,
                row: position as u32 + 1,
                label: color_job_label(
                    separated.color,
                    separated.layer_count,
                    copies,
                    position + 1,
                    total,
                ),
                height_mm: separated.plan.height_mm,
                job: separated.plan.job,
                status: BatchSheetStatus::Pending,
                completed_paths: 0,
            });
        }
        self.clear_colour_preview();
        self.batch = Some(CutBatch {
            kind: BatchKind::Colours,
            sheets,
            current: None,
            cancelled: false,
            profile: self.profile(),
            port: self.effective_port(),
        });
        self.batch_confirm = false;
        self.batch_prompt_hidden = None;
        self.resume_attempts.clear();
        self.auto_resume = None;
        self.queue_dirty = true;
        Ok(self.send_batch_sheet(0))
    }

    /// Starts an explicit score-then-cut queue with a confirmation between
    /// the two tools and returns the score job to send first.
    ///
    /// The score job and the outline job are captured together. After the
    /// score finishes, the queue waits for the operator to change the blade or
    /// tool before the outline is sent from the same origin. Returns
    /// `Ok(None)` when the artwork has no score or no through cut to pair.
    pub fn start_flow_batch(&mut self, doc: &CanvasDoc) -> Result<Option<CutJob>, PlotterError> {
        if self.is_running() || self.batch.is_some() {
            return Ok(None);
        }
        let flow = self.build_flow_for_layout(doc, self.build_layout())?;
        let (Some(score), Some(cut)) = (flow.score, flow.cut) else {
            return Ok(None);
        };
        let automatic_tool = self.profile().tool_stations >= 2;
        let cut_label = if automatic_tool {
            format!("Tool 2 · cut {} path(s)", cut.path_count)
        } else {
            format!("Change tool · cut {} path(s)", cut.path_count)
        };
        let sheets = vec![
            BatchSheet {
                index: 1,
                column: 1,
                row: 1,
                label: format!("Score first · {} path(s)", score.path_count),
                height_mm: score.height_mm,
                job: score.job,
                status: BatchSheetStatus::Pending,
                completed_paths: 0,
            },
            BatchSheet {
                index: 2,
                column: 1,
                row: 2,
                label: cut_label,
                height_mm: cut.height_mm,
                job: cut.job,
                status: BatchSheetStatus::Pending,
                completed_paths: 0,
            },
        ];
        self.clear_colour_preview();
        self.batch = Some(CutBatch {
            kind: BatchKind::ToolQueue,
            sheets,
            current: None,
            cancelled: false,
            profile: self.profile(),
            port: self.effective_port(),
        });
        self.batch_confirm = false;
        self.resume_attempts.clear();
        self.auto_resume = None;
        self.queue_dirty = true;
        Ok(self.send_batch_sheet(0))
    }

    /// Sends the next pending sheet after the operator loads its media.
    pub fn continue_batch(&mut self) -> Option<CutJob> {
        if self.is_running() {
            return None;
        }
        let position = self.batch.as_ref()?.next_pending()?;
        self.queue_dirty = true;
        self.send_batch_sheet(position)
    }

    /// Re-sends a sheet that failed.
    pub fn retry_batch_sheet(&mut self, position: usize) -> Option<CutJob> {
        if self.is_running() {
            return None;
        }
        let batch = self.batch.as_mut()?;
        if batch.cancelled || batch.current.is_some() {
            return None;
        }
        let sheet = batch.sheets.get_mut(position)?;
        if sheet.status != BatchSheetStatus::Failed {
            return None;
        }
        sheet.status = BatchSheetStatus::Pending;
        self.resume_attempts.remove(&position);
        self.queue_dirty = true;
        self.send_batch_sheet(position)
    }

    /// Stops the running sheet and cancels every sheet still in the queue.
    pub fn cancel_batch(&mut self) {
        let Some(batch) = self.batch.as_mut() else {
            return;
        };
        if batch.cancelled {
            return;
        }
        batch.cancelled = true;
        self.resume_attempts.clear();
        self.auto_resume = None;
        self.queue_dirty = true;
        let cancelling_sheet = batch.current.is_some();
        for sheet in &mut batch.sheets {
            if !sheet.status.is_terminal() {
                sheet.status = BatchSheetStatus::Cancelled;
            }
        }
        batch.current = None;
        if cancelling_sheet && self.is_running() {
            self.cancel();
            self.status = CutStatus::Working("Cancelling batch after current path".to_string());
        } else {
            // A Test Cut can run while the queue is open; cancelling the queue
            // must not stop that unrelated job.
            self.status = CutStatus::Cancelled("Batch cancelled".to_string());
        }
    }

    fn send_batch_sheet(&mut self, position: usize) -> Option<CutJob> {
        let batch = self.batch.as_mut()?;
        if batch.cancelled || batch.current.is_some() {
            return None;
        }
        let total = batch.sheets.len();
        let sheet = batch.sheets.get_mut(position)?;
        if sheet.status != BatchSheetStatus::Pending {
            return None;
        }
        sheet.status = BatchSheetStatus::Sending;
        batch.current = Some(position);
        let job = sheet.job.clone();
        self.queue_dirty = true;
        self.status = CutStatus::Working(format!("Sending job {} of {total}", position + 1));
        Some(job)
    }

    /// Records the result of the sheet that just finished. The next sheet is
    /// left pending so the operator can load media and confirm it.
    fn finish_batch_sheet(&mut self, outcome: BatchOutcome) {
        let Some(batch) = self.batch.as_mut() else {
            return;
        };
        let Some(position) = batch.current.take() else {
            return;
        };
        self.resume_attempts.remove(&position);
        let cancelled = batch.cancelled;
        if let Some(sheet) = batch.sheets.get_mut(position) {
            sheet.status = match outcome {
                BatchOutcome::Finished => BatchSheetStatus::Sent,
                BatchOutcome::Failed => BatchSheetStatus::Failed,
                BatchOutcome::Cancelled => BatchSheetStatus::Cancelled,
            };
            if outcome == BatchOutcome::Finished {
                sheet.completed_paths = sheet.total_paths();
            }
        }
        let total = batch.sheets.len();
        let sent = batch.sent_count();
        let failed = batch
            .sheets
            .iter()
            .filter(|sheet| sheet.status == BatchSheetStatus::Failed)
            .count();
        let next = batch.next_pending();
        match outcome {
            BatchOutcome::Finished if cancelled => {
                self.status =
                    CutStatus::Cancelled(format!("Batch cancelled after {sent} of {total} sheets"));
            }
            BatchOutcome::Finished if next.is_some() => {
                self.status = CutStatus::Finished(format!(
                    "Job {} of {total} finished; prepare the next job",
                    position + 1
                ));
            }
            BatchOutcome::Finished if failed > 0 => {
                self.status = CutStatus::Failed(format!(
                    "Batch finished: {sent} sent, {failed} failed; retry the failed sheet"
                ));
            }
            BatchOutcome::Finished => {
                self.status =
                    CutStatus::Finished(format!("Batch complete: {sent} of {total} jobs cut"));
            }
            BatchOutcome::Cancelled => {
                self.status = CutStatus::Cancelled(format!("Job {} cancelled", position + 1));
            }
            BatchOutcome::Failed => {}
        }

        let message = match &self.status {
            CutStatus::Failed(message) | CutStatus::Cancelled(message) => Some(message.clone()),
            _ => None,
        };
        let entry = self.batch.as_ref().and_then(|batch| {
            batch.sheets.get(position).map(|sheet| {
                JobLedgerEntry::new(
                    sheet.display_label(),
                    batch.profile.display_name,
                    match outcome {
                        BatchOutcome::Finished => LedgerStatus::Finished,
                        BatchOutcome::Failed => LedgerStatus::Failed,
                        BatchOutcome::Cancelled => LedgerStatus::Cancelled,
                    },
                    sheet.completed_paths,
                    sheet.total_paths(),
                    message,
                )
            })
        });
        if let Some(entry) = entry {
            self.push_ledger(entry);
        }
    }

    /// Drains worker events. Called once per frame by the application shell.
    pub fn poll(&mut self) {
        let mut events = Vec::new();
        let mut disconnected = false;
        if let Some(job) = &self.job {
            loop {
                match job.try_recv() {
                    Ok(event) => {
                        let terminal = event.is_terminal();
                        events.push(event);
                        if terminal {
                            break;
                        }
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }

        let mut terminal = false;
        let mut outcome = None;
        let mut resume_request = None;
        let batch_position = self.batch.as_ref().and_then(|batch| batch.current);
        for event in events {
            let event_terminal = event.is_terminal();
            terminal |= event_terminal;
            let progress = match &event {
                JobEvent::Progress(progress)
                | JobEvent::Paused(progress)
                | JobEvent::Resumed(progress)
                | JobEvent::Finished(progress)
                | JobEvent::Cancelled(progress)
                | JobEvent::Failed { progress, .. } => progress,
            };
            self.update_batch_progress(progress.completed_paths, event_terminal);
            match event {
                JobEvent::Progress(progress) => {
                    self.progress = Some(progress);
                    self.status = CutStatus::Working(format!(
                        "Cutting path {} of {}",
                        progress.completed_paths, progress.total_paths
                    ));
                }
                JobEvent::Paused(progress) => {
                    self.progress = Some(progress);
                    self.status = CutStatus::Working(format!(
                        "Paused after {} of {} paths",
                        progress.completed_paths, progress.total_paths
                    ));
                }
                JobEvent::Resumed(progress) => {
                    self.progress = Some(progress);
                    self.status = CutStatus::Working(format!(
                        "Resuming after path {} of {}",
                        progress.completed_paths, progress.total_paths
                    ));
                }
                JobEvent::Finished(progress) => {
                    self.progress = Some(progress);
                    self.status = CutStatus::Finished(format!(
                        "Cut finished: {} paths",
                        progress.completed_paths
                    ));
                    outcome = Some(BatchOutcome::Finished);
                }
                JobEvent::Cancelled(progress) => {
                    self.progress = Some(progress);
                    self.status = CutStatus::Cancelled(format!(
                        "Cancelled after {} of {} paths",
                        progress.completed_paths, progress.total_paths
                    ));
                    outcome = Some(BatchOutcome::Cancelled);
                }
                JobEvent::Failed { message, progress } => {
                    self.progress = Some(progress);
                    let resume = batch_position.and_then(|position| {
                        self.plan_batch_resume(position, progress.completed_paths)
                    });
                    if let Some(request) = resume {
                        resume_request = Some(request);
                    } else {
                        self.status = CutStatus::Failed(message);
                        outcome = Some(BatchOutcome::Failed);
                    }
                }
            }
        }
        if let Some(request) = resume_request {
            self.job = None;
            self.auto_resume = Some(request);
            return;
        }
        if disconnected && !terminal {
            self.status = CutStatus::Failed("cut worker stopped without a result".to_string());
            outcome = Some(BatchOutcome::Failed);
            terminal = true;
        }
        if matches!(outcome, Some(BatchOutcome::Finished)) {
            let height_mm = self.active_cut_height_mm();
            self.consume_roll(height_mm);
        }
        if let Some(outcome) = outcome {
            if self.batch.is_some() {
                self.finish_batch_sheet(outcome);
            } else {
                self.record_single_job(outcome);
            }
        }
        if terminal && self.batch.as_ref().is_some_and(|batch| batch.cancelled) {
            self.status = CutStatus::Cancelled("Batch cancelled".to_string());
        }
        if terminal {
            self.job = None;
        }
    }

    fn active_cut_height_mm(&self) -> f32 {
        if let Some(batch) = &self.batch
            && let Some(position) = batch.current
            && let Some(sheet) = batch.sheets.get(position)
        {
            return sheet.height_mm;
        }
        if let Some(tiling) = &self.tiling
            && let Some(sheet) = tiling.sheets.get(self.sheet_index)
        {
            return sheet.height_mm;
        }
        self.preview.as_ref().map_or(0.0, |plan| plan.height_mm)
    }

    fn consume_roll(&mut self, height_mm: f32) {
        if self
            .roll
            .consume(self.layout.media_width_mm, height_mm)
            .is_ok()
        {
            self.preview_dirty = true;
            self.queue_dirty = true;
        }
    }

    fn refresh_ports(&mut self) {
        self.ports_scanned = true;
        self.ports_refreshed_at = Some(std::time::Instant::now());
        let usb_devices = discover_usb_serial_ports();
        match available_ports() {
            Ok(ports) => {
                self.apply_ports(ports);
                self.ports_error = None;
            }
            Err(error) => {
                self.ports_error = Some(format!("Could not list serial ports: {error}"));
                self.apply_ports(Vec::new());
            }
        }
        self.usb_devices = usb_devices;
        let mut merged = self.ports.clone();
        for device in &self.usb_devices {
            if !merged.contains(&device.port) {
                merged.push(device.port.clone());
            }
        }
        self.apply_ports(merged);
    }

    /// Applies a scanned port list without dropping a selected port that
    /// disappeared. Keeping it lets the next send retry the same device
    /// instead of silently switching to another cutter.
    fn apply_ports(&mut self, mut ports: Vec<PathBuf>) {
        ports.sort();
        ports.dedup();
        self.ports = ports;
        if self.selected_port.is_none() {
            self.selected_port = self.ports.first().cloned();
        }
    }

    fn ports_need_refresh(&self, now: std::time::Instant) -> bool {
        !self.ports_scanned
            || self
                .ports_refreshed_at
                .is_none_or(|last| now.saturating_duration_since(last) >= PORT_SCAN_INTERVAL)
    }

    /// USB identity for a serial port, when discovery found one.
    pub fn usb_device(&self, port: &std::path::Path) -> Option<&UsbDevice> {
        self.usb_devices.iter().find(|device| device.port == port)
    }

    /// Label for the port picker, including a USB identity when present.
    pub fn port_label(&self, port: &std::path::Path) -> String {
        let path = port.to_string_lossy();
        match self.usb_device(port) {
            Some(device) => format!("{path} — {}", device.label()),
            None => path.into_owned(),
        }
    }

    fn ensure_current(&mut self, doc: &CanvasDoc, tab_id: u64) {
        if self.ports_need_refresh(std::time::Instant::now()) {
            self.refresh_ports();
        }
        if self.last_doc != Some(tab_id) {
            self.last_doc = Some(tab_id);
            self.layer_roles.clear();
            self.color_quantities.clear();
            self.color_excluded.clear();
            self.batch_prompt_hidden = None;
            self.clear_colour_preview();
            let profile = self.profile();
            self.layout = CutLayout::for_document(doc, profile);
            let doc_width_mm = doc.width as f32 * 25.4 / doc.dpi.max(0.001);
            let doc_height_mm = doc.height as f32 * 25.4 / doc.dpi.max(0.001);
            if doc_width_mm <= profile.max_media_width_mm
                && doc_height_mm <= profile.max_media_length_mm
            {
                // Leave a small production margin for blade offset and a
                // weeding box when the artwork fits on one sheet.
                self.layout.media_width_mm =
                    (self.layout.media_width_mm + 10.0).min(profile.max_media_width_mm);
                self.layout.media_height_mm =
                    (self.layout.media_height_mm + 10.0).min(profile.max_media_length_mm);
                self.layout.origin_x_mm = 5.0;
                self.layout.origin_y_mm = 5.0;
            }
            self.clamp_layout_to_profile();
            self.source = CutSourceMode::SelectedArtwork;
            // Captured batch jobs are self-contained, so keep the queue when the
            // operator switches tabs. Only the start confirmation is tied to the
            // tiling shown for this document.
            self.batch_confirm = false;
            self.preview_dirty = true;
        }
        let signature = (
            doc.history.current_index(),
            doc.layers.len(),
            doc.active_layer_id.0,
            if self.selection_drives_cut()
                && (matches!(
                    self.source,
                    CutSourceMode::SelectedArtwork | CutSourceMode::Selection
                ) || (self.source == CutSourceMode::RasterTrace && self.trace_inside_selection))
            {
                doc.selection.revision()
            } else {
                0
            },
            doc.width,
            doc.height,
            doc.dpi.to_bits(),
        );
        if self.last_signature != Some(signature) {
            self.last_signature = Some(signature);
            self.preview_dirty = true;
        }
    }

    fn selected_ids(&self, doc: &CanvasDoc) -> Vec<LayerId> {
        cut_layers(doc)
            .into_iter()
            .filter(|layer| {
                layer.visible && layer.cuttable && self.layer_role(layer.id) == LayerRole::Through
            })
            .map(|layer| layer.id)
            .collect()
    }

    /// Whether a visible, cuttable layer is set to score.
    fn has_score_geometry(&self, doc: &CanvasDoc) -> bool {
        cut_layers(doc).into_iter().any(|layer| {
            layer.visible && layer.cuttable && self.layer_role(layer.id) == LayerRole::Score
        })
    }

    /// Whether a visible, cuttable layer is cut through.
    fn has_through_geometry(&self, doc: &CanvasDoc) -> bool {
        !self.selected_ids(doc).is_empty()
    }

    /// How the Send button delivers the current roles on this machine. The
    /// tool change is queued only when there is both a score and an outline
    /// to send and the machine cannot change tools on its own.
    fn send_path(&self, doc: &CanvasDoc) -> SendPath {
        if self.tiling.is_some() {
            return SendPath::TiledSheet;
        }
        if !self.has_score_geometry(doc) || !self.has_through_geometry(doc) {
            return SendPath::Direct;
        }
        if self.profile().tool_stations >= 2 {
            SendPath::AutomaticTools
        } else {
            SendPath::ToolQueue
        }
    }

    /// Label for the Send button, matching what a click will send.
    fn send_label(&self, doc: &CanvasDoc) -> String {
        match self.send_path(doc) {
            SendPath::TiledSheet => self.tiling.as_ref().map_or_else(
                || "Send Cut".to_string(),
                |tiling| {
                    format!(
                        "Send sheet {} of {}",
                        self.sheet_index.min(tiling.sheets.len().saturating_sub(1)) + 1,
                        tiling.sheets.len()
                    )
                },
            ),
            SendPath::AutomaticTools => "Score + Cut (auto tool)".to_string(),
            SendPath::ToolQueue => "Score, then change tool...".to_string(),
            SendPath::Direct if self.has_score_geometry(doc) => "Send Score".to_string(),
            SendPath::Direct => "Send Cut".to_string(),
        }
    }

    /// The role the cutter panel shows for a layer; layers without an entry
    /// are cut through.
    pub fn layer_role(&self, id: LayerId) -> LayerRole {
        self.layer_roles.get(&id).copied().unwrap_or_default()
    }

    /// Sets the role the cutter panel shows for a layer.
    pub fn set_layer_role(&mut self, id: LayerId, role: LayerRole) {
        if role == LayerRole::Through {
            self.layer_roles.remove(&id);
        } else {
            self.layer_roles.insert(id, role);
        }
        self.preview_dirty = true;
    }

    fn color_quantity(&self, color: Option<(u8, u8, u8)>) -> u32 {
        self.color_quantities
            .get(&color)
            .copied()
            .unwrap_or_else(|| self.layout_copy_count())
            .clamp(1, MAX_COLOR_COPIES)
    }

    /// Total copies the current layout places. A colour job defaults to this
    /// many copies, so its preview and batch start from the same sheet.
    fn layout_copy_count(&self) -> u32 {
        self.layout
            .copies_x
            .max(1)
            .saturating_mul(self.layout.copies_y.max(1))
    }

    /// The copy layout a colour job will use. The layout's own grid is kept
    /// while the requested quantity matches its copy count; an explicit
    /// per-colour quantity lays that many copies in one row, and the preview
    /// uses the same helper so it always shows what would be queued.
    ///
    /// A colour job's cut area is always fitted to that colour's own artwork
    /// when the artwork holds several colours. A two-colour sign cuts each
    /// colour on its own piece of vinyl, so the red heart must not claim the
    /// tall sheet the black lettering needs, even when the whole job's cut area
    /// was sized by hand. A single-colour job is the whole job, so it follows
    /// **Cut area follows the artwork** like the shared layout does.
    fn color_cut_layout(&self, doc: &CanvasDoc, color: Option<(u8, u8, u8)>) -> CutLayout {
        let mut layout = self.color_job_layout(color);
        let several_colours = color_groups(doc, &self.layer_roles).len() > 1;
        if (self.fit_cut_area_to_job || several_colours)
            && let Some((cell_width_mm, cell_height_mm)) = self.color_cell_mm(doc, color)
        {
            let (width, height) = self.fit_color_sheet(layout, cell_width_mm, cell_height_mm);
            layout.media_width_mm = width;
            layout.media_height_mm = height;
        }
        layout
    }

    /// One copy of a colour's own cut, weed margin and rotation included,
    /// measured by building just that colour's plan. `None` when the colour
    /// would not cut, which leaves the shared layout in place.
    fn color_cell_mm(&self, doc: &CanvasDoc, color: Option<(u8, u8, u8)>) -> Option<(f32, f32)> {
        let mut probe = self.build_layout();
        probe.copies_x = 1;
        probe.copies_y = 1;
        probe.origin_x_mm = 0.0;
        probe.origin_y_mm = 0.0;
        probe.media_width_mm = 1_000_000.0;
        probe.media_height_mm = 1_000_000.0;
        let plan =
            build_color_cut_plan(doc, &self.layer_roles, probe, self.settings, color).ok()?;
        (plan.plan.width_mm > 0.0 && plan.plan.height_mm > 0.0)
            .then_some((plan.plan.width_mm, plan.plan.height_mm))
    }

    /// Measures one copy of every colour job for the colour list. Runs with the
    /// preview rebuild, so the list never measures plans while it is drawn.
    fn refresh_color_sizes(&mut self, doc: &CanvasDoc) {
        self.color_sizes.clear();
        if self.tiling.is_some() {
            return;
        }
        for group in color_groups(doc, &self.layer_roles) {
            let color = group.color.map(|color| (color.r, color.g, color.b));
            if let Some(size) = self.color_cell_mm(doc, color) {
                self.color_sizes.insert(color, size);
            }
        }
    }

    /// The colour job's copy layout before any fitting: the requested copies in
    /// one row when they differ from the whole job's grid.
    fn color_job_layout(&self, color: Option<(u8, u8, u8)>) -> CutLayout {
        let mut layout = self.build_layout();
        let copies = self.color_quantity(color);
        if copies != self.layout_copy_count() {
            layout.copies_x = copies;
            layout.copies_y = 1;
        }
        layout
    }

    /// The size of one copy of a colour's job, as last measured.
    fn color_job_size(&self, color: Option<(u8, u8, u8)>) -> Option<(f32, f32)> {
        self.color_sizes.get(&color).copied()
    }

    /// The vinyl a fitted colour job needs, clamped to the loaded roll and the
    /// selected cutter so an oversized colour is reported, not queued.
    ///
    /// The clamp mirrors [`Self::clamp_layout_to_profile`]: a sheet wider than
    /// the machine or the roll cannot be cut. While the roll is empty the
    /// unclamped length is kept up to the machine's limit, so loading a new
    /// roll can restore the same preview.
    fn fit_color_sheet(
        &self,
        layout: CutLayout,
        cell_width_mm: f32,
        cell_height_mm: f32,
    ) -> (f32, f32) {
        let (width_mm, height_mm) = cut_area_for_cell(layout, cell_width_mm, cell_height_mm);
        let profile = self.profile();
        let max_width_mm = profile
            .max_media_width_mm
            .min(self.roll.width_mm)
            .clamp(1.0, MAX_VINYL_WIDTH_MM);
        let max_length_mm = if profile.max_media_length_mm.min(self.roll.remaining_mm) >= 1.0 {
            profile.max_media_length_mm.min(self.roll.remaining_mm)
        } else {
            profile.max_media_length_mm.clamp(1.0, MAX_VINYL_LENGTH_MM)
        };
        (
            width_mm.clamp(1.0, max_width_mm),
            height_mm.clamp(1.0, max_length_mm),
        )
    }

    /// The piece of vinyl one colour job needs: its copies, the gaps and the
    /// origin margins around its own artwork, clamped to what the loaded roll
    /// and the selected cutter can take.
    fn color_sheet_size(&self, color: Option<(u8, u8, u8)>) -> Option<(f32, f32)> {
        let (cell_width_mm, cell_height_mm) = self.color_job_size(color)?;
        Some(self.fit_color_sheet(self.color_job_layout(color), cell_width_mm, cell_height_mm))
    }

    /// Drops the preview and the colour sheet it was built from, so the canvas,
    /// the panel and the queue cannot describe different vinyl. The next frame
    /// rebuilds the preview for the shared sheet.
    fn clear_colour_preview(&mut self) {
        self.preview = None;
        self.color_preview = None;
        self.color_layout = None;
        self.preview_dirty = true;
    }

    /// The placement the large preview was built with. A colour preview keeps
    /// that colour's own cut area, so the sheet and the canvas show the vinyl
    /// the colour really needs instead of the whole artwork's sheet.
    pub fn preview_layout(&self) -> CutLayout {
        self.color_layout.unwrap_or(self.layout)
    }

    /// Leaves a colour preview and shows every colour on the shared sheet, the
    /// way the job would look cut in one pass.
    pub fn show_whole_job(&mut self, doc: &CanvasDoc) {
        self.color_preview = None;
        self.color_layout = None;
        self.color_preview_off = true;
        self.refresh_preview(doc);
    }

    fn set_color_quantity(&mut self, color: Option<(u8, u8, u8)>, copies: u32) {
        let copies = copies.clamp(1, MAX_COLOR_COPIES);
        if copies == 1 {
            self.color_quantities.remove(&color);
        } else {
            self.color_quantities.insert(color, copies);
        }
        self.preview_dirty = true;
    }

    /// Whether Send would queue colours but cannot: the artwork holds several
    /// colours and none of them is ticked. Tiled artwork is sent as its
    /// numbered sheets, so its ticks do not matter.
    fn no_colour_ticked(&self, doc: &CanvasDoc) -> bool {
        self.tiling.is_none()
            && self.batch.is_none()
            && color_groups(doc, &self.layer_roles).len() > 1
            && self.selected_color_count(doc) == 0
    }

    /// Whether a colour is ticked for the colour queue.
    pub fn color_selected(&self, color: Option<(u8, u8, u8)>) -> bool {
        !self.color_excluded.contains(&color)
    }

    /// Ticks or unticks one colour in the colour queue.
    pub fn set_color_selected(&mut self, color: Option<(u8, u8, u8)>, selected: bool) {
        if selected {
            self.color_excluded.remove(&color);
        } else {
            self.color_excluded.insert(color);
        }
    }

    /// How many colours the colour queue would send with the current ticks.
    fn selected_color_count(&self, doc: &CanvasDoc) -> usize {
        color_groups(doc, &self.layer_roles)
            .iter()
            .filter(|group| {
                self.color_selected(group.color.map(|color| (color.r, color.g, color.b)))
            })
            .count()
    }

    /// Previews one colour with its requested copies in the large canvas.
    pub fn preview_color(
        &mut self,
        doc: &CanvasDoc,
        color: Option<(u8, u8, u8)>,
    ) -> Result<(), PlotterError> {
        if self.tiling.is_some() {
            return Err(PlotterError::TiledColorQueue);
        }
        // The same layout the colour batch builds, so Simulate shows exactly
        // what would be queued for this colour.
        let layout = self.color_cut_layout(doc, color);
        let copies = layout
            .copies_x
            .max(1)
            .saturating_mul(layout.copies_y.max(1));
        let mut separated =
            match build_color_cut_plan(doc, &self.layer_roles, layout, self.settings, color) {
                Ok(plan) => plan,
                Err(error) => {
                    self.preview = None;
                    self.color_preview = None;
                    self.color_layout = None;
                    self.preview_error = Some(self.describe_error(&error));
                    self.preview_dirty = false;
                    self.reset_simulation();
                    self.refresh_preflight();
                    return Err(error);
                }
            };
        self.apply_print_cut(&mut separated.plan, layout);
        self.apply_production_to_plan(&mut separated.plan);
        if self.print_cut_enabled && self.outside_media(&separated.plan) {
            self.preview = None;
            self.color_preview = None;
            self.color_layout = None;
            self.preview_error = Some(
                "The aligned colour job would run off the media; check the two marks".to_string(),
            );
            self.preview_dirty = false;
            self.reset_simulation();
            self.refresh_preflight();
            return Ok(());
        }
        let size = self
            .units
            .format_pair(separated.plan.width_mm, separated.plan.height_mm);
        self.preview = Some(separated.plan);
        self.color_preview = Some(color);
        self.color_layout = Some(layout);
        self.color_preview_off = false;
        self.tiling = None;
        self.sheet_index = 0;
        self.preview_error = None;
        self.preview_dirty = false;
        self.status = CutStatus::Working(format!(
            "Previewing colour job · {size} · {copies} copy/copies"
        ));
        self.reset_simulation();
        self.refresh_preflight();
        Ok(())
    }

    /// Keeps a layer visible for editing but excludes it from the cut preview
    /// and job. Use this for a raster source after it has been traced.
    pub fn ignore_layer(&mut self, id: LayerId) {
        self.set_layer_role(id, LayerRole::Ignore);
    }

    /// Builds the outline and score jobs for the current roles. Print-and-cut
    /// alignment moves both jobs onto the printed sheet, then production
    /// applies to the outline only: blade compensation, overcut, and the
    /// weeding box belong to the through cut, not to a dragged score line.
    fn build_flow_for_layout(
        &mut self,
        doc: &CanvasDoc,
        layout: CutLayout,
    ) -> Result<CutFlow, PlotterError> {
        let mut flow = build_cut_flow(
            doc,
            &self.layer_roles,
            layout,
            self.settings,
            self.score_settings,
        )?;
        let correction = flow
            .cut
            .as_mut()
            .and_then(|plan| self.apply_print_cut(plan, layout));
        if let (Some(correction), Some(plan)) = (correction, flow.score.as_mut()) {
            correction.apply(&mut plan.job.polylines);
        }
        let automatic_tool = self.profile().tool_stations >= 2 && flow.score.is_some();
        if let Some(score) = flow.score.as_mut() {
            score.job.tool_station = 1;
        }
        if let Some(cut) = flow.cut.as_mut() {
            cut.job.tool_station = if automatic_tool { 2 } else { 1 };
            self.apply_production_to_plan(cut);
        }
        Ok(flow)
    }

    /// Moves the job onto the printed sheet and records the correction for
    /// the panel. Marks are derived from the job bounds, so a copied or
    /// mirrored layout has no single printed pair to measure.
    fn apply_print_cut(
        &mut self,
        plan: &mut CutPlan,
        layout: CutLayout,
    ) -> Option<PrintCutCorrection> {
        self.print_cut = PrintCutCorrection::identity();
        self.print_cut_error = None;
        if !self.print_cut_enabled {
            return None;
        }
        if layout.copies_x > 1 || layout.copies_y > 1 || layout.mirror_horizontal {
            self.print_cut_error =
                Some("Print and cut aligns one sheet, so use one copy and no mirror".to_string());
            return None;
        }
        let bounds = Bounds::from_polylines(&plan.job.polylines)?;
        let inset = self.mark_inset_mm * (self.layout.scale_percent / 100.0);
        let artwork_a = Point::new(bounds.min_x + inset, bounds.min_y + inset);
        let artwork_b = Point::new(bounds.max_x - inset, bounds.min_y + inset);
        let measured = self.measured_marks;
        let correction = match PrintCutCorrection::from_marks(
            artwork_a,
            artwork_b,
            Point::new(measured[0][0], measured[0][1]),
            Point::new(measured[1][0], measured[1][1]),
        ) {
            Ok(correction) => correction,
            Err(error) => {
                self.print_cut_error = Some(error.to_string());
                return None;
            }
        };
        correction.apply(&mut plan.job.polylines);
        self.print_cut = correction;
        if let Some(bounds) = Bounds::from_polylines(&plan.job.polylines) {
            plan.width_mm = bounds.width();
            plan.height_mm = bounds.height();
        }
        plan.cut_length_mm = plan.job.polylines.iter().map(polyline_length).sum();
        Some(correction)
    }

    /// Whether the job now runs past the loaded media.
    fn outside_media(&self, plan: &CutPlan) -> bool {
        plan.job.polylines.iter().any(|polyline| {
            polyline.points.iter().any(|point| {
                point.x < -1.0e-4
                    || point.y < -1.0e-4
                    || point.x > self.layout.media_width_mm + 1.0e-4
                    || point.y > self.layout.media_height_mm + 1.0e-4
            })
        })
    }

    /// The layout the planners use: the placed layout plus the weeding aids, so
    /// weeding lands on the artwork before its copies are repeated.
    fn build_layout(&self) -> CutLayout {
        let mut layout = self.layout;
        layout.weeding = WeedingSettings {
            box_enabled: self.production.weed_box,
            margin_mm: self.production.weed_margin_mm,
            horizontal_split: self.production.weed_split_horizontal,
            vertical_split: self.production.weed_split_vertical,
            section_splits: self.production.weed_sections,
        };
        layout
    }

    fn refresh_preview(&mut self, doc: &CanvasDoc) {
        self.rebuild_preview(doc);
        self.refresh_color_sizes(doc);
    }

    /// Builds the shared preview, the tiled sheets, or the error that explains
    /// why neither could be built.
    fn rebuild_preview(&mut self, doc: &CanvasDoc) {
        self.color_preview = None;
        self.color_layout = None;
        if self.roll.remaining_mm <= 1.0e-4 {
            self.preview = None;
            self.tiling = None;
            self.preview_error =
                Some("No vinyl remains on the roll; load a new roll to cut.".into());
            self.preview_dirty = false;
            self.reset_simulation();
            self.refresh_preflight();
            return;
        }
        let result = self.build_for_layout(doc, self.build_layout());
        match result {
            Ok(mut plan) => {
                self.apply_print_cut(&mut plan, self.layout);
                self.apply_production_to_plan(&mut plan);
                if self.print_cut_enabled && self.outside_media(&plan) {
                    self.preview = None;
                    self.tiling = None;
                    self.preview_error = Some(
                        "The aligned cut would run off the media; check the two marks".to_string(),
                    );
                } else {
                    self.preview = Some(plan);
                    self.color_preview = None;
                    self.tiling = None;
                    self.sheet_index = 0;
                    self.preview_error = None;
                }
            }
            Err(error)
                if matches!(&error, PlotterError::DoesNotFitMedia { .. })
                    && self.layout.tile_oversized =>
            {
                match self.build_tiled_for_layout(doc) {
                    Ok(mut tiled) if tiled.sheets.len() > 1 => {
                        self.apply_production_to_tiled(&mut tiled);
                        self.preview = None;
                        self.color_preview = None;
                        self.sheet_index =
                            self.sheet_index.min(tiled.sheets.len().saturating_sub(1));
                        self.tiling = Some(tiled);
                        self.preview_error = None;
                    }
                    // A one-sheet result usually means only the origin pushed a job
                    // that fits off the sheet. Keep the placement error instead of
                    // silently moving the cut to zero.
                    Ok(_) => {
                        self.preview = None;
                        self.tiling = None;
                        self.preview_error = Some(self.describe_error(&error));
                    }
                    Err(tile_error) => {
                        self.preview = None;
                        self.tiling = None;
                        self.preview_error = Some(self.describe_error(&tile_error));
                    }
                }
            }
            Err(error) => {
                self.preview = None;
                self.tiling = None;
                self.preview_error = Some(self.describe_error(&error));
            }
        }
        self.preview_dirty = false;
        self.reset_simulation();
        self.refresh_preflight();
    }

    fn apply_production_to_plan(&self, plan: &mut CutPlan) {
        // Weeding is already in the geometry: the planners add it to the artwork
        // before its copies are repeated (see `build_layout`).
        let mut settings = self.production;
        settings.weed_box = false;
        settings.weed_split_horizontal = false;
        settings.weed_split_vertical = false;
        settings.weed_sections = false;
        let report = apply_production(&mut plan.job, settings);
        plan.warnings.extend(report.warnings);
        plan.path_count = plan.job.polylines.len();
        plan.cut_length_mm = plan.job.polylines.iter().map(polyline_length).sum();
        if let Some(bounds) = Bounds::from_polylines(&plan.job.polylines) {
            plan.width_mm = bounds.width();
            plan.height_mm = bounds.height();
        }
    }

    fn apply_production_to_tiled(&self, tiled: &mut TiledCutPlan) {
        let mut warnings = Vec::new();
        let mut settings = self.production;
        settings.weed_box = false;
        settings.weed_split_horizontal = false;
        settings.weed_split_vertical = false;
        settings.weed_sections = false;
        for sheet in &mut tiled.sheets {
            let report = apply_production(&mut sheet.job, settings);
            warnings.extend(report.warnings);
            sheet.path_count = sheet.job.polylines.len();
            sheet.cut_length_mm = sheet.job.polylines.iter().map(polyline_length).sum();
        }
        tiled.warnings.extend(warnings);
    }

    fn refresh_preflight(&mut self) {
        let options = PreflightOptions {
            media: Some(Bounds {
                min_x: 0.0,
                min_y: 0.0,
                max_x: self.layout.media_width_mm,
                max_y: self.layout.media_height_mm,
            }),
            units: self.units,
            ..PreflightOptions::default()
        };
        let job = self.selected_job().cloned();
        self.preflight = job.map(|job| inspect(&job, options));
        self.preflight_sheet = self.sheet_index;
    }

    /// Recomputes the selected sheet's preflight when the operator changes
    /// sheets or when no report exists yet.
    pub fn ensure_preflight(&mut self) {
        if self.preflight.is_none() || self.preflight_sheet != self.sheet_index {
            self.refresh_preflight();
        }
    }

    fn build_tiled_for_layout(&self, doc: &CanvasDoc) -> Result<TiledCutPlan, PlotterError> {
        let mut probe = self.build_layout();
        probe.origin_x_mm = 0.0;
        probe.origin_y_mm = 0.0;
        probe.media_width_mm = 1_000_000.0;
        probe.media_height_mm = 1_000_000.0;
        let full = self.build_for_layout(doc, probe)?;
        // A repeated grid pages whole copies; only artwork wider than a sheet is
        // split through its geometry.
        if let Some(paged) = self.paginate_copies(doc, &full) {
            return Ok(paged);
        }
        // Each tiled sheet is a fresh piece of vinyl, so the single-sheet origin
        // would only push the rightmost tile past the edge of every sheet.
        let mut sheet_layout = self.layout;
        sheet_layout.origin_x_mm = 0.0;
        sheet_layout.origin_y_mm = 0.0;
        let mut tiled = tile_cut_plan(
            &full.job.polylines,
            full.width_mm,
            full.height_mm,
            full.preview_polylines,
            full.layer_count,
            sheet_layout,
            self.settings,
        )?;
        tiled.warnings = full.warnings;
        Ok(tiled)
    }

    /// Pages a repeated grid of copies sheet by sheet so no copy is sliced at a
    /// sheet edge: as many whole copies as fit go on each sheet and the rest move
    /// to the next one. Returns `None` when a single copy is already wider than
    /// the sheet, where splitting the artwork is the only option.
    fn paginate_copies(&self, doc: &CanvasDoc, full: &CutPlan) -> Option<TiledCutPlan> {
        let layout = self.layout;
        let across = layout.copies_x.max(1);
        let along = layout.copies_y.max(1);
        if across as u64 * along as u64 <= 1 {
            return None;
        }
        let gap_mm = layout.gap_mm.max(0.0);
        let pitch_x = if across > 1 {
            (full.width_mm + gap_mm) / across as f32
        } else {
            full.width_mm
        };
        let pitch_y = if along > 1 {
            (full.height_mm + gap_mm) / along as f32
        } else {
            full.height_mm
        };
        if !pitch_x.is_finite() || pitch_x <= 0.0 || !pitch_y.is_finite() || pitch_y <= 0.0 {
            return None;
        }
        let media_width_mm = layout.media_width_mm;
        let media_height_mm = layout.media_height_mm;
        let origin_x_mm = layout.origin_x_mm;
        let origin_y_mm = layout.origin_y_mm;
        let per_sheet = |pitch: f32, gap: f32, count: u32, origin: f32, media: f32| -> u32 {
            let mut fits = ((media - origin + gap) / pitch).floor() as u32;
            fits = fits.clamp(1, count);
            while fits > 1 && fits as f32 * pitch - gap + origin > media + 1.0e-4 {
                fits -= 1;
            }
            fits
        };
        let across_per_sheet = per_sheet(pitch_x, gap_mm, across, origin_x_mm, media_width_mm);
        let along_per_sheet = per_sheet(pitch_y, gap_mm, along, origin_y_mm, media_height_mm);
        // One copy alone already overflows: fall back to clipping the artwork.
        if (across > 1 && pitch_x - gap_mm + origin_x_mm > media_width_mm + 1.0e-4)
            || (along > 1 && pitch_y - gap_mm + origin_y_mm > media_height_mm + 1.0e-4)
        {
            return None;
        }
        if across_per_sheet >= across && along_per_sheet >= along {
            return None;
        }
        let columns = across.div_ceil(across_per_sheet);
        let rows = along.div_ceil(along_per_sheet);
        // Guess the margin from the copy cell, then rebuild at it: a suggestion
        // is kept only when that build fits every copy on one sheet. This also
        // covers aids that do not widen the cut (a vertical split) or are
        // skipped (no empty band), so no margin is offered that is not in it.
        let margin_to_fit_mm = (across_per_sheet < across)
            .then(|| {
                let cell_width_mm = (full.width_mm - (across - 1) as f32 * gap_mm) / across as f32;
                let base_width_mm = cell_width_mm - 2.0 * self.production.weed_margin_mm;
                (((media_width_mm
                    - origin_x_mm
                    - across as f32 * base_width_mm
                    - (across - 1) as f32 * gap_mm)
                    / (2.0 * across as f32))
                    - 0.01)
                    .max(0.0)
            })
            .filter(|margin| {
                *margin > 0.0
                    && *margin + 1.0e-4 < self.production.weed_margin_mm
                    && self.margin_fits_one_sheet(doc, *margin)
            });
        let paging = (across_per_sheet < across).then(|| {
            let needed_width_mm = origin_x_mm + full.width_mm;
            CopyPaging {
                copies_across: across,
                needed_width_mm,
                available_width_mm: media_width_mm,
                margin_to_fit_mm,
            }
        });
        let copy_index = |value: f32, pitch: f32, count: u32| -> u32 {
            if count <= 1 {
                0
            } else {
                ((value / pitch).floor() as u32).min(count - 1)
            }
        };
        let mut sheets = Vec::with_capacity((columns * rows) as usize);
        for row in 0..rows {
            for column in 0..columns {
                let first_x = column * across_per_sheet;
                let first_y = row * along_per_sheet;
                let mut polylines = Vec::new();
                for polyline in &full.job.polylines {
                    let Some(bounds) = Bounds::from_polylines(std::slice::from_ref(polyline))
                    else {
                        continue;
                    };
                    let x = copy_index(bounds.min_x, pitch_x, across);
                    let y = copy_index(bounds.min_y, pitch_y, along);
                    if x < first_x
                        || x >= first_x + across_per_sheet
                        || y < first_y
                        || y >= first_y + along_per_sheet
                    {
                        continue;
                    }
                    let mut placed = polyline.clone();
                    for point in &mut placed.points {
                        point.x += origin_x_mm - first_x as f32 * pitch_x;
                        point.y += origin_y_mm - first_y as f32 * pitch_y;
                    }
                    polylines.push(placed);
                }
                if polylines.is_empty() {
                    continue;
                }
                let cut_length_mm = polylines.iter().map(polyline_length).sum();
                let path_count = polylines.len();
                sheets.push(CutSheet {
                    index: sheets.len() as u32 + 1,
                    column: column + 1,
                    row: row + 1,
                    job: CutJob::new(polylines, self.settings),
                    width_mm: media_width_mm,
                    height_mm: media_height_mm,
                    path_count,
                    cut_length_mm,
                });
            }
        }
        if sheets.is_empty() {
            return None;
        }
        Some(TiledCutPlan {
            columns,
            rows,
            overlap_mm: 0.0,
            artwork_width_mm: full.width_mm,
            artwork_height_mm: full.height_mm,
            layer_count: full.layer_count,
            sheets,
            preview_polylines: full.preview_polylines.clone(),
            warnings: full.warnings.clone(),
            paging,
        })
    }

    /// Whether rebuilding the job at `margin_mm` keeps every copy on the sheet.
    fn margin_fits_one_sheet(&self, doc: &CanvasDoc, margin_mm: f32) -> bool {
        let mut layout = self.build_layout();
        layout.weeding.margin_mm = margin_mm;
        self.build_for_layout(doc, layout).is_ok()
    }

    /// The paging explanation, if a repeated grid needed another sheet. The
    /// margin is present only when rebuilding at it fits every copy on one
    /// sheet.
    pub fn paging_note_parts(&self) -> Option<PagingNote> {
        let paging = self.tiling.as_ref()?.paging?;
        let units = self.units;
        let lead = format!(
            "{} copies need {} across; this cutter cuts {}.",
            paging.copies_across,
            units.format_length(paging.needed_width_mm),
            units.format_length(paging.available_width_mm)
        );
        Some(match paging.margin_to_fit_mm {
            Some(margin) => PagingNote {
                lead: format!("{lead} A weed margin of"),
                margin_mm: Some(margin),
                tail: "or less fits them on one sheet.".to_string(),
            },
            None => PagingNote {
                lead: format!("{lead} Reduce the copies or the gap to fit them on one sheet."),
                margin_mm: None,
                tail: String::new(),
            },
        })
    }

    /// The paging explanation, if a repeated grid needed another sheet.
    pub fn copy_paging(&self) -> Option<CopyPaging> {
        self.tiling.as_ref()?.paging
    }

    /// Applies the paging suggestion: sets the weed margin, refits the cut area,
    /// and rebuilds so the copies return to one sheet.
    pub fn set_weed_margin(&mut self, doc: &CanvasDoc, margin_mm: f32) {
        self.production.weed_margin_mm = margin_mm.clamp(0.0, 50.0);
        fit_cut_area_to_job(doc, self);
        self.refresh_preview(doc);
    }

    /// Total cutting distance of the selected job, in millimetres.
    pub fn simulation_total_mm(&self) -> f32 {
        self.selected_job()
            .map_or(0.0, |job| job.polylines.iter().map(polyline_length).sum())
    }

    /// Estimated time to cut the whole selected job at its speed.
    pub fn simulation_total_seconds(&self) -> f32 {
        let Some(job) = self.selected_job() else {
            return 0.0;
        };
        self.simulation_total_mm() * f32::from(job.passes.max(1))
            / f32::from(job.settings.speed_mm_s.max(1))
    }

    /// Advances the cut simulation by `dt` seconds at the selected job's
    /// speed. It stops at the end of the job and returns whether it moved.
    pub fn advance_simulation(&mut self, dt: f32) -> bool {
        if !self.simulating {
            return false;
        }
        let total = self.simulation_total_mm();
        if total <= 0.0 {
            self.simulating = false;
            return false;
        }
        let speed_mm_s = self
            .selected_job()
            .map_or(0.0, |job| f32::from(job.settings.speed_mm_s.max(1)));
        let step = dt.max(0.0) * speed_mm_s;
        if step <= 0.0 {
            return false;
        }
        self.simulation_mm = (self.simulation_mm + step).min(total);
        if self.simulation_mm >= total - 0.001 {
            self.simulation_mm = total;
            self.simulating = false;
        }
        true
    }

    /// Returns the cutter to the start of the job and pauses the simulation.
    pub fn reset_simulation(&mut self) {
        self.simulation_mm = 0.0;
        self.simulating = false;
    }

    /// The job for the selected sheet, or the single-sheet preview job.
    pub fn selected_job(&self) -> Option<&CutJob> {
        if let Some(tiling) = &self.tiling {
            return tiling.sheets.get(self.sheet_index).map(|sheet| &sheet.job);
        }
        self.preview.as_ref().map(|plan| &plan.job)
    }

    /// Only the ImageBear host exposes cut-selection controls. In standalone
    /// CutBear the same document selection belongs to the pixel editor and
    /// must never become cutter geometry.
    fn selection_drives_cut(&self) -> bool {
        self.host_is_imagebear
    }

    fn cut_selection_active(&self, doc: &CanvasDoc) -> bool {
        self.selection_drives_cut() && !doc.selection.is_empty()
    }

    fn build_for_layout(
        &self,
        doc: &CanvasDoc,
        layout: CutLayout,
    ) -> Result<CutPlan, PlotterError> {
        match self.source {
            CutSourceMode::SelectedArtwork => {
                // CutBear owns its selection for pixel editing. Only the
                // ImageBear host shows the cut-selection controls, so only it
                // may turn a marquee into the cutter's job.
                if self.cut_selection_active(doc) {
                    return build_selection_cut_plan(doc, layout, self.settings);
                }
                if doc.active_layer().is_some_and(layer_is_traceable) {
                    return build_raster_cut_plan(
                        doc,
                        doc.active_layer_id,
                        self.trace,
                        false,
                        layout,
                        self.settings,
                    );
                }
                let selected = self.selected_ids(doc);
                build_cut_plan(doc, &selected, layout, self.settings)
            }
            CutSourceMode::VectorLayers => {
                let selected = self.selected_ids(doc);
                build_cut_plan(doc, &selected, layout, self.settings)
            }
            CutSourceMode::RasterTrace => build_raster_cut_plan(
                doc,
                doc.active_layer_id,
                self.trace,
                self.trace_inside_selection && self.cut_selection_active(doc),
                layout,
                self.settings,
            ),
            CutSourceMode::Selection if self.selection_drives_cut() => {
                build_selection_cut_plan(doc, layout, self.settings)
            }
            // The Selection source is hidden outside ImageBear. If an old
            // state still names it, never let a pixel marquee become the job.
            CutSourceMode::Selection => {
                let selected = self.selected_ids(doc);
                build_cut_plan(doc, &selected, layout, self.settings)
            }
        }
    }

    /// The artwork's cut geometry as one copy at its true size, for the Image
    /// screen's vector export. Every sheet setting — copies, gap, rotation,
    /// mirroring, tiling, marks, weeding, and calibration — keeps its default,
    /// and the media is unbounded so a large design still exports.
    pub fn artwork_plan(&self, doc: &CanvasDoc) -> Result<CutPlan, PlotterError> {
        let layout = CutLayout {
            scale_percent: 100.0,
            media_width_mm: 1_000_000.0,
            media_height_mm: 1_000_000.0,
            ..CutLayout::default()
        };
        self.build_for_layout(doc, layout)
    }

    /// Scales the cut up or down so it fills the configured media. Returns
    /// whether the scale actually changed, so the caller can report a fit that
    /// was already in place instead of claiming a new one.
    pub fn fit_to_media(&mut self, doc: &CanvasDoc) -> bool {
        let mut probe = self.build_layout();
        probe.origin_x_mm = 0.0;
        probe.origin_y_mm = 0.0;
        probe.media_width_mm = 1_000_000.0;
        probe.media_height_mm = 1_000_000.0;
        let Ok(plan) = self.build_for_layout(doc, probe) else {
            return false;
        };
        if plan.width_mm <= 0.0 || plan.height_mm <= 0.0 {
            return false;
        }
        let available_width = (self.layout.media_width_mm - self.layout.origin_x_mm).max(1.0);
        let available_height = (self.layout.media_height_mm - self.layout.origin_y_mm).max(1.0);
        let fit = (available_width / plan.width_mm).min(available_height / plan.height_mm);
        if !fit.is_finite() || fit <= 0.0 {
            return false;
        }
        let before = self.layout.scale_percent;
        let scaled = (before * fit).clamp(1.0, 1_000.0);
        self.layout.scale_percent = (scaled * 10.0).floor() / 10.0;
        self.layout.scale_y_percent = 0.0;
        let changed = (self.layout.scale_percent - before).abs() > 0.05;
        if changed {
            self.preview_dirty = true;
        }
        changed
    }

    /// Prepares the cutter state for a freshly opened document while keeping
    /// the loaded sheet. The Design canvas and the cutter panel both read this
    /// state, so claiming the document now keeps the panel from replacing the
    /// sheet with a document-sized one merely because Layout was opened first.
    pub fn prepare_document(&mut self, doc: &CanvasDoc, tab_id: u64) {
        let layout = self.layout;
        self.ensure_current(doc, tab_id);
        self.layout = layout;
        self.preview_dirty = true;
        self.ensure_preview(doc);
    }

    /// Focuses the Send stage on one colour when the artwork holds several,
    /// so the summary, layout, simulation and preflight describe the job the
    /// colour queue will send next instead of every colour at once.
    fn ensure_colour_preview(&mut self, doc: &CanvasDoc) {
        if self.color_preview_off
            || self.tiling.is_some()
            || self.batch.is_some()
            || self.preview.is_none()
        {
            return;
        }
        let groups = color_groups(doc, &self.layer_roles);
        if groups.len() < 2 {
            return;
        }
        if self
            .color_preview
            .is_some_and(|current| self.color_selected(current))
        {
            return;
        }
        let first = groups.iter().find_map(|group| {
            let color = group.color.map(|color| (color.r, color.g, color.b));
            self.color_selected(color).then_some(color)
        });
        match first {
            Some(color) => {
                let _ = self.preview_color(doc, color);
            }
            None if self.color_preview.is_some() => {
                self.refresh_preview(doc);
            }
            None => {}
        }
    }

    /// Rebuilds the cut preview when the document, layout, or settings changed,
    /// so a canvas shown without the cutter panel still paints the current job.
    pub fn ensure_preview(&mut self, doc: &CanvasDoc) {
        if self.preview_dirty
            || self.preview.is_none() && self.tiling.is_none() && self.preview_error.is_none()
        {
            self.refresh_preview(doc);
        }
    }

    fn select_all(&mut self) {
        self.layer_roles.clear();
        self.preview_dirty = true;
    }

    fn select_none(&mut self, doc: &CanvasDoc) {
        self.layer_roles = cut_layers(doc)
            .into_iter()
            .filter(|layer| layer.cuttable)
            .map(|layer| (layer.id, LayerRole::Ignore))
            .collect();
        self.preview_dirty = true;
    }
}

/// Shows the complete CutBear workspace. The caller owns serial I/O so the UI
/// only produces a validated job or a cancel request.
pub fn show_cutbear_panel(
    ui: &mut egui::Ui,
    doc: &CanvasDoc,
    tab_id: u64,
    state: &mut CutBearState,
) -> CutBearAction {
    state.ensure_current(doc, tab_id);
    state.ensure_preview(doc);
    let mut action = CutBearAction::None;

    // The footer is laid out first, in a bottom-up pass, so however long the
    // stage body is the send button stays on screen.
    ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
        show_panel_footer(ui, doc, state, &mut action);
        ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
            show_panel_frame(ui, state, &mut action);
            ui.add_space(4.0);
            let height = ui.available_height();
            egui::ScrollArea::vertical()
                .id_salt("cutbear_stage_scroll")
                .max_height(height)
                .auto_shrink([false, false])
                .show(ui, |ui| show_stage_body(ui, doc, state, &mut action));
        });
    });

    show_next_colour_prompt(ui.ctx(), state, &mut action);

    action
}

/// The stage body. The Cut stage's own body comes next; until then a running
/// job keeps the Send summary, which is still what is being cut.
fn show_stage_body(
    ui: &mut egui::Ui,
    doc: &CanvasDoc,
    state: &mut CutBearState,
    action: &mut CutBearAction,
) {
    match state.stage() {
        PanelStage::Setup => show_setup_stage(ui, doc, state, action),
        PanelStage::Send | PanelStage::Cut => show_send_stage(ui, doc, state, action),
    }
}

/// The frame above every stage: the machine and its port, the cutter's own
/// status, where the job is in the set-up → send → cut flow, and what the
/// machine is doing right now.
fn show_panel_frame(ui: &mut egui::Ui, state: &mut CutBearState, action: &mut CutBearAction) {
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new("CutBear").heading().color(text(ui)));
        if state.host_is_imagebear && ui.small_button("Essentials").clicked() {
            *action = CutBearAction::ShowEssentials;
        }
    });
    show_machine_chip(ui, state, action);
    show_status_pill(ui, state, action);
    show_stage_tabs(ui, state);
    show_cut_strip(ui, state);
}

/// The machine and the port in one place. It is a button because choosing
/// either lives in Settings, not in the stage.
fn show_machine_chip(ui: &mut egui::Ui, state: &CutBearState, action: &mut CutBearAction) {
    let port = state.effective_port();
    let port_label = port
        .as_ref()
        .map(|port| port.display().to_string())
        .unwrap_or_else(|| "no port".to_string());
    let mut text = RichText::new(format!("{} · {}", state.machine_name(), port_label));
    if port.is_none() {
        text = text.color(Color32::from_rgb(225, 160, 80));
    }
    if ui
        .button(text)
        .on_hover_text("The machine and port this panel sends to. Click to open Settings.")
        .clicked()
    {
        *action = CutBearAction::OpenSettings;
    }
}

/// The cutter's own condition, with the query that refreshes it.
fn show_status_pill(ui: &mut egui::Ui, state: &mut CutBearState, action: &mut CutBearAction) {
    let profile = state.profile();
    ui.horizontal_wrapped(|ui| {
        if profile.status_query.is_none() {
            ui.label(
                RichText::new("Cutter status: no supported status query for this machine")
                    .small()
                    .color(muted(ui)),
            );
        } else {
            ui.label(
                RichText::new(state.cutter_status.label())
                    .small()
                    .color(state.cutter_status.color(ui)),
            );
            let port = state.effective_port();
            let can_query = port.is_some()
                && state.batch.is_none()
                && !state.is_running()
                && !matches!(state.cutter_status, CutterStatusReading::Querying);
            if ui
                .add_enabled(can_query, egui::Button::new("Query status"))
                .on_hover_text(
                    "Ask the cutter for its buffer and error status; this does not start a cut",
                )
                .clicked()
                && let Some(port) = port
            {
                state.cutter_status = CutterStatusReading::Querying;
                *action = CutBearAction::QueryStatus { port, profile };
            }
        }
    });
}

/// Where the work is: Set up, Send, Cut, drawn as tabs. The current stage is
/// selected, an earlier stage is a way back without sending anything, and a
/// later one says what is coming.
fn show_stage_tabs(ui: &mut egui::Ui, state: &mut CutBearState) {
    let current = state.stage();
    let running = state.is_running();
    ui.horizontal_wrapped(|ui| {
        for step in [PanelStage::Setup, PanelStage::Send, PanelStage::Cut] {
            let step_text = RichText::new(step.label());
            if step == current {
                ui.label(step_text.strong().color(accent(ui)));
                continue;
            }
            if step.order() < current.order() && !running {
                if ui
                    .add(egui::Button::new(step_text.color(text(ui))).frame(false))
                    .on_hover_text("Go back to this stage without sending anything")
                    .clicked()
                {
                    match step {
                        PanelStage::Setup => state.close_review(),
                        PanelStage::Send => state.review_send(),
                        PanelStage::Cut => {}
                    }
                }
                continue;
            }
            ui.add(egui::Label::new(step_text.color(muted(ui))).sense(Sense::hover()))
                .on_hover_text(match step {
                    PanelStage::Setup => "What to cut, the machine, the vinyl and the copies",
                    PanelStage::Send => "The job, its checks, and where it goes",
                    PanelStage::Cut => "Progress, pause and cancel while the machine runs",
                });
        }
    });
}

/// What the cutter is doing right now, and how the last job ended. This is the
/// only place either is shown.
fn show_cut_strip(ui: &mut egui::Ui, state: &CutBearState) {
    let show_status = state.is_running() || state.status.is_finished() || state.status.is_error();
    if show_status {
        ui.add_space(4.0);
    }
    if state.is_running()
        && let Some(progress) = state.progress
    {
        ui.label(
            RichText::new(format!("Cutting on {}", state.machine_name()))
                .strong()
                .color(accent(ui)),
        );
        ui.add(
            egui::ProgressBar::new(progress.path_fraction()).text(format!(
                "{} / {} paths",
                progress.completed_paths, progress.total_paths
            )),
        );
        if let Some(plan) = state.preview.as_ref() {
            let left = plan.estimated_seconds().max(0.0) * (1.0 - progress.path_fraction());
            ui.label(
                RichText::new(format!("About {left:.0} s left at this speed"))
                    .small()
                    .color(muted(ui)),
            );
        }
    }
    if show_status {
        let status_color = if state.status.is_error() {
            Color32::from_rgb(225, 120, 120)
        } else if state.status.is_finished() {
            Color32::from_rgb(130, 205, 135)
        } else {
            muted(ui)
        };
        ui.label(
            RichText::new(state.status.label())
                .small()
                .color(status_color),
        );
        ui.add_space(4.0);
    }
}

/// Whether the job as it stands can be sent: a port, something selected, no
/// batch in flight, and a preflight without errors.
fn job_can_send(state: &CutBearState) -> bool {
    state.batch.is_none()
        && !state.is_running()
        && state.effective_port().is_some()
        && state.selected_job().is_some()
        && !state
            .preflight
            .as_ref()
            .is_some_and(PreflightReport::has_errors)
}

/// Whether the job can be written to a `.capture` file, which needs no port.
fn job_can_capture(state: &CutBearState) -> bool {
    state.batch.is_none()
        && !state.is_running()
        && state.selected_job().is_some()
        && !state
            .preflight
            .as_ref()
            .is_some_and(PreflightReport::has_errors)
}

/// The request Send makes: the next colour in an open queue, the colour queue
/// itself when the artwork holds several, or the plain job. The button and the
/// keyboard chord share it, so unticking a colour cannot send it anyway.
fn start_send(doc: &CanvasDoc, state: &mut CutBearState) -> Option<CutBearAction> {
    if let Some(batch) = state.batch.as_ref() {
        if batch.kind != BatchKind::Colours || batch.cancelled || batch.next_pending().is_none() {
            return None;
        }
        state.batch_prompt_hidden = None;
        let profile = batch.profile;
        let port = batch.port.clone()?;
        let job = state.continue_batch()?;
        return Some(CutBearAction::Resume {
            port,
            profile,
            job,
            completed_paths: state.batch_resume_from(),
        });
    }
    // Nothing ticked means nothing to queue: the plain job would put every
    // colour on one sheet, which is the confusion the queue exists to end.
    // Tiled artwork is sent as its numbered sheets, so its ticks do not matter.
    if state.no_colour_ticked(doc) {
        return None;
    }
    if state.tiling.is_none() && color_groups(doc, &state.layer_roles).len() > 1 {
        return start_colour_batch(doc, state);
    }
    let port = state.effective_port();
    send_request(state, doc, port, state.send_path(doc))
}

/// Starts a colour batch if the panel offers one.
fn start_colour_batch(doc: &CanvasDoc, state: &mut CutBearState) -> Option<CutBearAction> {
    let port = state.effective_port()?;
    match state.start_color_batch(doc) {
        Ok(Some(job)) => Some(CutBearAction::Resume {
            port,
            profile: state.profile(),
            job,
            completed_paths: 0,
        }),
        Ok(None) => None,
        Err(error) => {
            state.preview_error = Some(state.describe_error(&error));
            None
        }
    }
}

/// Starts the score-then-cut flow if the artwork has both roles.
fn start_score_cut(doc: &CanvasDoc, state: &mut CutBearState) -> Option<CutBearAction> {
    let port = state.effective_port()?;
    match state.start_flow_batch(doc) {
        Ok(Some(job)) => Some(CutBearAction::Resume {
            port,
            profile: state.profile(),
            job,
            completed_paths: 0,
        }),
        Ok(None) => None,
        Err(error) => {
            state.preview_error = Some(state.describe_error(&error));
            None
        }
    }
}

/// Writes the same stream Send would use to a capture file.
fn capture_stream(doc: &CanvasDoc, state: &mut CutBearState) -> Option<CutBearAction> {
    state.refresh_preview(doc);
    if state.tiling.is_some() {
        let job = state.selected_job().cloned()?;
        return Some(CutBearAction::Capture {
            profile: state.profile(),
            jobs: vec![job],
            score: None,
        });
    }
    let layout = state.layout;
    match state.build_flow_for_layout(doc, layout) {
        Ok(flow) => {
            let score = flow.score.as_ref().map(|plan| plan.job.settings);
            let jobs = flow.jobs();
            (!jobs.is_empty()).then(|| CutBearAction::Capture {
                profile: state.profile(),
                jobs,
                score,
            })
        }
        Err(error) => {
            state.preview_error = Some(state.describe_error(&error));
            None
        }
    }
}

/// The one place a job is started, paused or cancelled, and where everything
/// infrequent lives: one primary button and one More… menu.
fn show_panel_footer(
    ui: &mut egui::Ui,
    doc: &CanvasDoc,
    state: &mut CutBearState,
    action: &mut CutBearAction,
) {
    ui.separator();
    let port = state.effective_port();
    let has_port = port.is_some();
    let can_send = job_can_send(state);
    let can_capture = job_can_capture(state);
    let running = state.is_running();
    let send_label = state.send_label(doc);
    let selected_colors = state.selected_color_count(doc);
    let colour_groups = color_groups(doc, &state.layer_roles).len();
    let plain_job = state.tiling.is_none() && state.batch.is_none();
    // The queue leads whenever the artwork holds several colours, so unticking
    // one colour can never send it anyway through the plain job.
    let colour_queue = colour_groups > 1 && selected_colors > 0 && plain_job;
    let colour_none = state.no_colour_ticked(doc);
    let colour_resume = state.batch.as_ref().and_then(|batch| {
        if batch.kind != BatchKind::Colours || batch.cancelled {
            return None;
        }
        batch.next_pending().map(|next| (next, batch.sheets.len()))
    });
    let colour_done = state.batch.as_ref().is_some_and(|batch| {
        batch.kind == BatchKind::Colours && !batch.cancelled && batch.next_pending().is_none()
    });
    let can_queue_tools = state.has_score_geometry(doc)
        && state.has_through_geometry(doc)
        && state.tiling.is_none()
        && state.batch.is_none()
        && !running
        && has_port;
    let problem_count = state.preflight.as_ref().map_or(0, |report| {
        report
            .issues
            .iter()
            .filter(|issue| issue.severity == Severity::Error)
            .count()
    });
    let review_label = if problem_count > 0 {
        format!(
            "Fix {problem_count} problem{}",
            if problem_count == 1 { "" } else { "s" }
        )
    } else {
        "Review and send".to_string()
    };
    let review_ready = state.selected_job().is_some() || problem_count > 0;

    ui.horizontal_wrapped(|ui| {
        if running {
            if ui
                .button("Cancel")
                .on_hover_text(format!(
                    "Stop after the current path ({})",
                    CutBearShortcut::Cancel.label()
                ))
                .clicked()
            {
                *action = if state.is_batch_sheet_running() {
                    CutBearAction::CancelBatch
                } else {
                    CutBearAction::Cancel
                };
            }
            let pause_label = if state.is_paused() { "Resume" } else { "Pause" };
            if ui
                .button(pause_label)
                .on_hover_text(format!(
                    "Hold the job between paths ({}); the cutter finishes what it has buffered",
                    CutBearShortcut::Pause.label()
                ))
                .clicked()
            {
                *action = if state.is_paused() {
                    CutBearAction::ContinueJob
                } else {
                    CutBearAction::Pause
                };
            }
        } else {
            match state.stage() {
                PanelStage::Setup => {
                    if ui
                        .add_enabled(review_ready, egui::Button::new(review_label))
                        .on_hover_text(
                            "Look over the job summary, its preflight and where it goes before anything moves",
                        )
                        .clicked()
                    {
                        state.review_send();
                    }
                }
                PanelStage::Send | PanelStage::Cut => {
                    let (primary, enabled, hint) = if let Some((next, total)) = colour_resume {
                        (
                            format!("Send colour {} of {total}", next + 1),
                            !running && has_port,
                            "Load this colour's vinyl, then send it from the same origin"
                                .to_string(),
                        )
                    } else if colour_queue {
                        (
                            if selected_colors > 1 {
                                format!("Cut colour 1 of {selected_colors}")
                            } else {
                                "Cut this colour".to_string()
                            },
                            can_send,
                            "Send the ticked colours one at a time from the same origin, asking before each swap".to_string(),
                        )
                    } else if colour_none {
                        (
                            "No colour ticked".to_string(),
                            false,
                            "Tick at least one colour in the Colours list above".to_string(),
                        )
                    } else if colour_done {
                        (
                            "Colour queue complete".to_string(),
                            false,
                            "Every ticked colour has been sent; the queue stays open for retries"
                                .to_string(),
                        )
                    } else {
                        (
                            send_label.clone(),
                            can_send,
                            format!("Start this job ({})", CutBearShortcut::Send.label()),
                        )
                    };
                    let primary = egui::Button::new(RichText::new(&primary).strong())
                        .min_size(vec2(120.0, 30.0));
                    if ui
                        .add_enabled(enabled, primary)
                        .on_hover_text(hint)
                        .clicked()
                        && let Some(request) = start_send(doc, state)
                    {
                        *action = request;
                        // A started job is the Cut stage's business; coming
                        // back afterwards should land on Set up.
                        state.close_review();
                    }
                    if ui
                        .button("Done")
                        .on_hover_text("Return to the controls without sending anything")
                        .clicked()
                    {
                        state.close_review();
                    }
                }
            }
            ui.menu_button("More…", |ui| {
                if ui
                    .add_enabled(can_capture, egui::Button::new("Save Capture..."))
                    .on_hover_text(
                        "Save the exact stream this Send would use as a .capture file; no cutter is opened",
                    )
                    .clicked()
                {
                    if let Some(request) = capture_stream(doc, state) {
                        *action = request;
                    }
                    ui.close();
                }
                if ui
                    .add_enabled(can_queue_tools, egui::Button::new("Queue score + cut..."))
                    .on_hover_text(
                        "Send the score, wait while the blade or tool is changed, then cut the outline from the same origin",
                    )
                    .clicked()
                {
                    if let Some(request) = start_score_cut(doc, state) {
                        *action = request;
                    }
                    ui.close();
                }
                if ui
                    .add_enabled(
                        !running && has_port,
                        egui::Button::new("Cut a test square"),
                    )
                    .on_hover_text(format!(
                        "Cut a {} square to check force, blade depth, and alignment",
                        format_dimension(10.0, state.units)
                    ))
                    .clicked()
                    && let Some(port) = state.effective_port()
                {
                    *action = CutBearAction::Send {
                        port,
                        profile: state.profile(),
                        job: test_job(state.settings),
                    };
                    ui.close();
                }
                if state.host_is_imagebear
                    && ui
                        .button("Open in CutBear")
                        .on_hover_text(
                            "Save a handoff copy of this project and open it in the standalone CutBear app",
                        )
                        .clicked()
                {
                    *action = CutBearAction::OpenInCutBear;
                    ui.close();
                }
                ui.separator();
                if ui
                    .small_button("Refresh preview")
                    .on_hover_text(format!(
                        "Recompute the cut preview ({})",
                        CutBearShortcut::RefreshPreview.label()
                    ))
                    .clicked()
                {
                    state.preview_dirty = true;
                    state.ensure_preview(doc);
                }
            });
        }
        if let Some(shortcut) = take_shortcut(ui) {
            match shortcut {
                CutBearShortcut::Send => {
                    if state.stage() == PanelStage::Setup {
                        // Two chords, unchanged: this one moves to Send and the
                        // next one sends from there.
                        state.review_send();
                    } else if can_send
                        && let Some(request) = start_send(doc, state)
                    {
                        *action = request;
                        state.close_review();
                    }
                }
                CutBearShortcut::Pause if running => {
                    *action = if state.is_paused() {
                        CutBearAction::ContinueJob
                    } else {
                        CutBearAction::Pause
                    };
                }
                CutBearShortcut::Cancel if running => {
                    *action = if state.is_batch_sheet_running() {
                        CutBearAction::CancelBatch
                    } else {
                        CutBearAction::Cancel
                    };
                }
                CutBearShortcut::RefreshPreview => {
                    state.preview_dirty = true;
                    state.ensure_preview(doc);
                }
                _ => {}
            }
        }
    });
    if !has_port {
        ui.label(
            RichText::new("Select a port or enter a manual device path to send.")
                .small()
                .color(muted(ui)),
        );
    }
    // The job's size at a glance, the way a cut dialog reads: the footprint the
    // preview draws, copies included, whether that is one colour's own sheet or
    // the whole job. A tiled job is cut sheet by sheet, so it quotes the sheet.
    let total = state
        .preview
        .as_ref()
        .map(|plan| ("Total size", plan.width_mm, plan.height_mm))
        .or_else(|| {
            state.tiling.as_ref().and_then(|tiling| {
                tiling
                    .sheets
                    .get(state.sheet_index)
                    .map(|sheet| ("Sheet size", sheet.width_mm, sheet.height_mm))
            })
        });
    if let Some((label, width_mm, height_mm)) = total {
        ui.label(
            RichText::new(format!(
                "{label} {}",
                state.units.format_pair(width_mm, height_mm)
            ))
            .small()
            .color(text(ui)),
        );
    }
    ui.label(
        RichText::new("Hardware output is unverified until tested on the selected cutter.")
            .small()
            .color(muted(ui)),
    );
}

/// The Set up stage: everything a job needs before it is sent, split into four
/// short screens so the controls a job changes sit one click away instead of a
/// long scroll of every setting.
fn show_setup_stage(
    ui: &mut egui::Ui,
    doc: &CanvasDoc,
    state: &mut CutBearState,
    action: &mut CutBearAction,
) {
    state.ensure_preview(doc);
    show_setup_tabs(ui, state);
    ui.add_space(2.0);
    let mut changed = false;
    match state.setup_tab {
        SetupTab::Job => changed |= show_job_tab(ui, doc, state, action),
        SetupTab::Cutter => changed |= show_setup(ui, state),
        SetupTab::Material => {
            changed |= show_production(ui, state);
            if changed {
                // The weeding margin is part of the job, so the cut area follows it.
                fit_cut_area_to_job(doc, state);
            }
        }
        SetupTab::More => changed |= show_more_tab(ui, state),
    }
    if changed {
        state.preview_dirty = true;
    }
    state.ensure_preview(doc);
}

/// The Set up tab strip: Job, Cutter, Material, More.
fn show_setup_tabs(ui: &mut egui::Ui, state: &mut CutBearState) {
    ui.horizontal_wrapped(|ui| {
        for tab in SetupTab::ALL {
            if ui
                .selectable_label(state.setup_tab == tab, tab.label())
                .clicked()
            {
                state.setup_tab = tab;
            }
        }
    });
}

/// What to cut, its size, and its copies: the controls a job is changed with
/// between cuts.
fn show_job_tab(
    ui: &mut egui::Ui,
    doc: &CanvasDoc,
    state: &mut CutBearState,
    action: &mut CutBearAction,
) -> bool {
    let mut changed = false;
    section(ui, "What to cut");
    changed |= show_source(ui, doc, state, action);
    match state.source {
        CutSourceMode::SelectedArtwork if state.cut_selection_active(doc) => {
            show_selection_source(ui, doc);
        }
        CutSourceMode::SelectedArtwork if doc.active_layer().is_some_and(layer_is_traceable) => {
            changed |= show_raster_trace(ui, doc, state);
        }
        CutSourceMode::SelectedArtwork | CutSourceMode::VectorLayers => {
            changed |= show_layers(ui, doc, state);
            show_colors(ui, doc, state, action);
        }
        CutSourceMode::RasterTrace => {
            changed |= show_raster_trace(ui, doc, state);
        }
        CutSourceMode::Selection if state.selection_drives_cut() => {
            show_selection_source(ui, doc);
        }
        CutSourceMode::Selection => {
            changed |= show_layers(ui, doc, state);
            show_colors(ui, doc, state, action);
        }
    }

    section(ui, "Size & copies");
    changed |= show_placement(ui, doc, state);

    collapsible_section(ui, "cutbear_vinyl_layout", "Vinyl sheet", false, |ui| {
        show_media_layout(ui, doc, state);
    });
    changed
}

/// The settings a job rarely changes: print-and-cut alignment, machine
/// calibration, saved layouts, recent jobs, and About.
fn show_more_tab(ui: &mut egui::Ui, state: &mut CutBearState) -> bool {
    let mut changed = false;
    section(ui, "Print & cut");
    changed |= show_print_cut(ui, state);
    section(ui, "Machine calibration");
    show_calibration(ui, state, &mut changed);
    section(ui, "Saved layouts");
    changed |= show_saved_jobs(ui, state);
    show_ledger(ui, state);
    section(ui, "About");
    show_about(ui, state);
    changed
}

/// The Send stage: what is about to be sent, what the checks found, and where
/// it goes. Nothing here changes the job — the machine and port are chosen in
/// Settings — so this screen only reads.
fn show_send_stage(
    ui: &mut egui::Ui,
    doc: &CanvasDoc,
    state: &mut CutBearState,
    action: &mut CutBearAction,
) {
    state.ensure_preview(doc);
    state.ensure_colour_preview(doc);
    state.ensure_preflight();

    let caption = active_colour_caption(doc, state);
    let summary = colour_section("Summary", caption.as_deref());
    collapsible_section(ui, "cutbear_summary", &summary, true, |ui| {
        show_job(ui, doc, state);
    });

    let several_colours = color_groups(doc, &state.layer_roles).len() > 1;
    collapsible_section(
        ui,
        "cutbear_colour_split",
        "Colours",
        several_colours,
        |ui| show_color_split_body(ui, doc, state),
    );

    if state.tiling.is_some() || state.batch.is_some() {
        collapsible_section(ui, "cutbear_batch", "Batch & colour queue", false, |ui| {
            show_batch_body(ui, state, action);
        });
    }

    let preflight = colour_section("Preflight", active_colour_caption(doc, state).as_deref());
    collapsible_section(ui, "cutbear_preflight", &preflight, true, |ui| {
        show_preflight_body(ui, state);
    });

    collapsible_section(ui, "cutbear_destination", "Destination", false, |ui| {
        show_destination_body(ui, state, action);
    });
}

/// Where the job goes: the machine, the port, and the settings that will reach
/// the cutter. Changing any of it is Settings' job, so these rows only read.
fn show_destination_body(ui: &mut egui::Ui, state: &CutBearState, action: &mut CutBearAction) {
    let port = state.effective_port();
    let profile = state.profile();
    let mut settings = state.settings;
    settings.normalize_speed(profile.max_speed_mm_s);
    egui::Grid::new("cutbear_destination")
        .num_columns(2)
        .spacing([8.0, 3.0])
        .show(ui, |ui| {
            ui.label(RichText::new("Machine").small().color(muted(ui)));
            ui.label(RichText::new(state.machine_name()).small().color(text(ui)));
            ui.end_row();

            ui.label(RichText::new("Port").small().color(muted(ui)));
            match &port {
                Some(port) => {
                    ui.label(
                        RichText::new(port.display().to_string())
                            .small()
                            .color(text(ui)),
                    );
                }
                None => {
                    ui.label(
                        RichText::new("no port selected")
                            .small()
                            .color(Color32::from_rgb(225, 120, 120)),
                    );
                }
            }
            ui.end_row();

            ui.label(RichText::new("Force").small().color(muted(ui)));
            ui.label(
                RichText::new(format!("{} gf", settings.force_gf))
                    .small()
                    .color(text(ui)),
            );
            ui.end_row();

            ui.label(RichText::new("Speed").small().color(muted(ui)));
            ui.label(
                RichText::new(state.units.format_speed(f32::from(settings.speed_mm_s)))
                    .small()
                    .color(text(ui)),
            );
            ui.end_row();

            ui.label(RichText::new("Passes").small().color(muted(ui)));
            ui.label(
                RichText::new(state.production.passes.to_string())
                    .small()
                    .color(text(ui)),
            );
            ui.end_row();
        });
    if port.is_none() {
        ui.label(
            RichText::new("Choose a port before sending.")
                .small()
                .color(Color32::from_rgb(225, 160, 80)),
        );
    }
    if ui
        .button(if port.is_none() {
            "Choose a port"
        } else {
            "Change machine or port"
        })
        .on_hover_text("The machine and port are chosen in Settings")
        .clicked()
    {
        *action = CutBearAction::OpenSettings;
    }
}

/// Version and provenance, so anyone can quote the running build in a bug
/// report without leaving the app.
fn show_about(ui: &mut egui::Ui, state: &CutBearState) {
    ui.label(RichText::new("CutBear").strong().color(text(ui)));
    show_about_facts(ui, state.host_is_imagebear);
}

/// The About details on their own, for a screen that already names CutBear.
pub fn show_about_facts(ui: &mut egui::Ui, host_is_imagebear: bool) {
    ui.label(
        RichText::new(
            "Completely local vinyl cutting: artwork in, HPGL out, no account and no cloud calls.",
        )
        .color(muted(ui)),
    );
    let facts = about_facts(host_is_imagebear);
    // The grid lays itself out from the left edge of the space it is given, so
    // on the centred welcome screen it needs an offset to sit under the title.
    // Measure the widest row to find one, which also keeps the two columns
    // lined up on every row.
    let font_id = egui::TextStyle::Body.resolve(ui.style());
    let spacing = 14.0;
    let width = |line: &str| {
        ui.painter()
            .layout_no_wrap(line.to_owned(), font_id.clone(), text(ui))
            .size()
            .x
    };
    let label_width = facts
        .iter()
        .map(|(label, _)| width(label))
        .fold(0.0f32, f32::max);
    let value_width = facts
        .iter()
        .map(|(_, value)| width(value))
        .fold(0.0f32, f32::max);
    let offset = centered_offset(ui.available_width(), label_width + spacing + value_width);
    ui.horizontal(|ui| {
        ui.add_space(offset);
        egui::Grid::new("cutbear_about_facts")
            .num_columns(2)
            .spacing([spacing, 2.0])
            .show(ui, |ui| {
                for (label, value) in facts {
                    ui.label(RichText::new(label).color(muted(ui)));
                    ui.label(RichText::new(value).color(text(ui)));
                    ui.end_row();
                }
            });
    });
    ui.hyperlink_to(
        RichText::new("github.com/morganlowe/CutBear"),
        "https://github.com/morganlowe/CutBear",
    );
}

/// The left padding that centres a row `row_width` wide in `available` space,
/// clamped at zero so a narrow panel keeps its rows against the left edge.
fn centered_offset(available: f32, row_width: f32) -> f32 {
    ((available - row_width) * 0.5).max(0.0)
}

/// The commit and build time stamped when this crate was compiled.
mod build_info {
    include!(concat!(env!("OUT_DIR"), "/build_info.rs"));
}

/// The facts listed under About, in display order.
pub fn about_facts(host_is_imagebear: bool) -> Vec<(&'static str, String)> {
    vec![
        ("Version", env!("CARGO_PKG_VERSION").to_string()),
        ("Commit", build_info::GIT_COMMIT.to_string()),
        ("Built", utc_timestamp(build_info::BUILD_EPOCH)),
        ("License", "Apache-2.0".to_string()),
        (
            "Runs in",
            if host_is_imagebear {
                "ImageBear panel"
            } else {
                "Standalone app"
            }
            .to_string(),
        ),
        ("Cutter language", "CAMM-GL III".to_string()),
        (
            "Imports",
            "RPSD, PSD, SVG, PDF, DXF, EPS, images".to_string(),
        ),
    ]
}

/// `YYYY-MM-DD HH:MM UTC` for a Unix timestamp, so the About section can date
/// the build without a date crate.
fn utc_timestamp(seconds: u64) -> String {
    let (year, month, day) = civil_from_days((seconds / 86_400) as i64);
    let of_day = seconds % 86_400;
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02} UTC",
        of_day / 3_600,
        (of_day % 3_600) / 60
    )
}

/// Turns days since 1970-01-01 into a calendar date (Howard Hinnant's
/// civil-from-days algorithm).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u32;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = i64::from(yoe) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (if month <= 2 { year + 1 } else { year }, month, day)
}

fn section(ui: &mut egui::Ui, label: &str) {
    ui.add_space(5.0);
    ui.label(RichText::new(label).strong().color(text(ui)));
    ui.separator();
}

/// A small muted note that wraps inside the panel instead of widening the row
/// past the space it has.
fn note(ui: &mut egui::Ui, text: impl Into<String>) {
    ui.add(egui::Label::new(RichText::new(text.into()).small().color(muted(ui))).wrap());
}

/// A right-panel section that folds away, so the panel opens on the controls a
/// job changes rather than every setting at once.
fn collapsible_section(
    ui: &mut egui::Ui,
    id: &str,
    label: &str,
    default_open: bool,
    body: impl FnOnce(&mut egui::Ui),
) {
    egui::CollapsingHeader::new(RichText::new(label).strong().color(text(ui)))
        .id_salt(id)
        .default_open(default_open)
        .show(ui, body);
}

fn layer_is_traceable(layer: &Layer) -> bool {
    layer.as_raster().is_some() || layer.is_smart_object()
}

/// Where the cutter geometry comes from, what that includes right now, and the
/// actions that change it. One line says what the next cut will contain, so the
/// source never needs a paragraph to explain itself.
fn show_source(
    ui: &mut egui::Ui,
    doc: &CanvasDoc,
    state: &mut CutBearState,
    action: &mut CutBearAction,
) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.label("Source");
        egui::ComboBox::from_id_salt("cutbear_source")
            .width(180.0)
            .selected_text(state.source.label())
            .show_ui(ui, |ui| {
                let mut sources = vec![
                    CutSourceMode::SelectedArtwork,
                    CutSourceMode::VectorLayers,
                    CutSourceMode::RasterTrace,
                ];
                if state.host_is_imagebear {
                    sources.push(CutSourceMode::Selection);
                }
                for source in sources {
                    if ui
                        .selectable_value(&mut state.source, source, source.label())
                        .on_hover_text(source.hint())
                        .changed()
                    {
                        changed = true;
                    }
                }
            });
    });
    ui.label(
        RichText::new(source_summary(doc, state))
            .small()
            .color(muted(ui)),
    );

    ui.horizontal_wrapped(|ui| {
        if ui
            .button("Add artwork…")
            .on_hover_text("Add files to this project; choose several at once")
            .clicked()
        {
            *action = CutBearAction::AddArtwork;
        }
        if state.host_is_imagebear {
            if ui
                .button("Click select")
                .on_hover_text(
                    "Click artwork to select it; Shift-click adds and Ctrl-click subtracts",
                )
                .clicked()
            {
                *action = CutBearAction::SelectArtwork;
            }
            if ui
                .button("Box select")
                .on_hover_text("Drag a rectangle to select the artwork inside it")
                .clicked()
            {
                *action = CutBearAction::SelectArea;
            }
            if !doc.selection.is_empty()
                && ui
                    .small_button("Clear")
                    .on_hover_text("Drop the selection and cut the whole source")
                    .clicked()
            {
                *action = CutBearAction::ClearSelection;
            }
        }
    });
    changed
}

/// What the current source resolves to, in one line.
fn source_summary(doc: &CanvasDoc, state: &CutBearState) -> String {
    match state.source {
        CutSourceMode::SelectedArtwork => {
            if state.cut_selection_active(doc) {
                let bounds = doc.selection.bounds();
                format!(
                    "Selected artwork: {} × {} px across all visible layers",
                    bounds.w, bounds.h
                )
            } else if let Some(layer) = doc.active_layer().filter(|layer| layer_is_traceable(layer))
            {
                format!("No selection; tracing the active layer {}", layer.name)
            } else {
                let count = cut_layers(doc)
                    .iter()
                    .filter(|layer| layer.visible && layer.cuttable)
                    .count();
                if count == 0 {
                    "No visible vector paths; add artwork to cut.".to_string()
                } else {
                    format!("Whole artwork: {count} visible path layer(s)")
                }
            }
        }
        CutSourceMode::VectorLayers => {
            let count = cut_layers(doc)
                .iter()
                .filter(|layer| layer.visible && layer.cuttable)
                .count();
            if count == 0 {
                "No visible editable vector paths.".to_string()
            } else {
                format!("{count} visible path layer(s), all of them cut")
            }
        }
        CutSourceMode::RasterTrace => {
            match doc.active_layer().filter(|layer| layer_is_traceable(layer)) {
                Some(layer) => format!("Tracing {}", layer.name),
                None => "Select a raster, text, smart-object, or SVG layer first.".to_string(),
            }
        }
        CutSourceMode::Selection => {
            if !state.selection_drives_cut() {
                "Selection outline is not available here; cutting all visible paths".to_string()
            } else if doc.selection.is_empty() {
                "No selection; drag a marquee or lasso in the design.".to_string()
            } else {
                let bounds = doc.selection.bounds();
                format!("Selection outline: {} × {} px", bounds.w, bounds.h)
            }
        }
    }
}

/// Manual print-and-cut: the operator adds the registration marks to the
/// artwork, prints it, loads the sheet, and types where the two bottom marks
/// ended up on the cutter.
fn show_print_cut(ui: &mut egui::Ui, state: &mut CutBearState) -> bool {
    let mut changed = false;
    if ui
        .checkbox(&mut state.print_cut_enabled, "Cut a printed sheet")
        .changed()
    {
        changed = true;
    }
    if !state.print_cut_enabled {
        ui.label(
            RichText::new(
                "Print the artwork, load the sheet, then measure two marks. Add the marks from Design > Print marks in the standalone app.",
            )
            .small()
            .color(muted(ui)),
        );
        return changed;
    }

    ui.horizontal(|ui| {
        ui.label("Mark");
        changed |= ui
            .add(
                egui::DragValue::new(&mut state.mark_mm)
                    .range(0.5..=20.0)
                    .speed(0.1)
                    .max_decimals(1)
                    .suffix(" mm"),
            )
            .changed();
        ui.label("Inset");
        changed |= ui
            .add(
                egui::DragValue::new(&mut state.mark_inset_mm)
                    .range(0.0..=50.0)
                    .speed(0.1)
                    .max_decimals(1)
                    .suffix(" mm"),
            )
            .changed();
    });
    ui.label(
        RichText::new(
            "The marks are the crosses at the corners of the cut artwork; the two bottom ones set the rotation and scale.",
        )
        .small()
        .color(muted(ui)),
    );

    egui::Grid::new("cutbear_print_cut_marks")
        .num_columns(3)
        .spacing([6.0, 4.0])
        .show(ui, |ui| {
            ui.label("");
            ui.label("X");
            ui.label("Y");
            ui.end_row();
            for (index, label) in ["Lower left", "Lower right"].into_iter().enumerate() {
                ui.label(label);
                for slot in &mut state.measured_marks[index] {
                    changed |= ui
                        .add(
                            egui::DragValue::new(slot)
                                .range(0.0..=MAX_VINYL_LENGTH_MM)
                                .speed(1.0)
                                .max_decimals(1)
                                .suffix(" mm"),
                        )
                        .changed();
                }
                ui.end_row();
            }
        });
    ui.label(
        RichText::new(
            "Jog the blade to each cross and type the cutter's position; a scan in Design > Printed sheet check tests the print but cannot place it on the cutter.",
        )
        .small()
        .color(muted(ui)),
    );
    if let Some(error) = &state.print_cut_error {
        ui.label(
            RichText::new(error)
                .small()
                .color(Color32::from_rgb(225, 120, 120)),
        );
    } else {
        ui.label(
            RichText::new(state.print_cut.describe())
                .small()
                .color(muted(ui)),
        );
    }
    changed
}

fn show_raster_trace(ui: &mut egui::Ui, doc: &CanvasDoc, state: &mut CutBearState) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.label("Trace");
        egui::ComboBox::from_id_salt("cutbear_trace_mode")
            .width(130.0)
            .selected_text(state.trace.mode.label())
            .show_ui(ui, |ui| {
                for mode in RasterTraceMode::ALL {
                    if ui
                        .selectable_value(&mut state.trace.mode, mode, mode.label())
                        .changed()
                    {
                        changed = true;
                    }
                }
            });
    });
    if ui
        .add(egui::Slider::new(&mut state.trace.threshold, 0..=255).text("Threshold"))
        .changed()
    {
        changed = true;
    }
    let selection_available = state.cut_selection_active(doc);
    let mut inside_selection = state.trace_inside_selection;
    let selection_checkbox = ui.add_enabled(
        selection_available,
        egui::Checkbox::new(&mut inside_selection, "Only inside selection"),
    );
    if selection_checkbox.changed() {
        state.trace_inside_selection = inside_selection;
        changed = true;
    }
    if selection_available {
        ui.label(
            RichText::new("Select an area to cut only the artwork inside it.")
                .small()
                .color(muted(ui)),
        );
    } else {
        ui.label(
            RichText::new("No active selection; the whole active layer will be traced.")
                .small()
                .color(muted(ui)),
        );
    }
    ui.label(
        RichText::new(match state.trace.mode {
            RasterTraceMode::Dark => {
                "Cuts pixels darker than the threshold; use this for dark artwork on white."
            }
            RasterTraceMode::Light => {
                "Cuts pixels lighter than the threshold; use this for light artwork on dark."
            }
            RasterTraceMode::Alpha => {
                "Cuts pixels with more opacity than the threshold; use this for transparent PNGs."
            }
        })
        .small()
        .color(muted(ui)),
    );
    if !doc.active_layer().is_some_and(layer_is_traceable) {
        ui.label(
            RichText::new("The active layer has no pixel content to trace.")
                .small()
                .color(Color32::from_rgb(225, 120, 120)),
        );
    }
    ui.label(
        RichText::new(
            "Tracing samples the active layer at document resolution; everything else is ignored.",
        )
        .small()
        .color(muted(ui)),
    );
    changed
}

fn show_selection_source(ui: &mut egui::Ui, doc: &CanvasDoc) {
    if doc.selection.is_empty() {
        ui.label(
            RichText::new("Drag a marquee or lasso to select the artwork to cut.")
                .small()
                .color(muted(ui)),
        );
        return;
    }
    let bounds = doc.selection.bounds();
    ui.label(
        RichText::new(format!(
            "Selection {} × {} px; the cutter follows its edge, holes included.",
            bounds.w, bounds.h
        ))
        .small()
        .color(muted(ui)),
    );
}

fn show_setup(ui: &mut egui::Ui, state: &mut CutBearState) -> bool {
    let mut changed = false;

    ui.horizontal(|ui| {
        ui.label("Machine");
        let mut selected = state.profile();
        let mut selected_custom = false;
        let mut selected_machine = None;
        egui::ComboBox::from_id_salt("cutbear_machine")
            .width(210.0)
            .selected_text(state.machine_name())
            .show_ui(ui, |ui| {
                for profile in CUTTER_PROFILES {
                    if ui
                        .selectable_label(state.selection.id() == profile.id, profile.display_name)
                        .clicked()
                    {
                        selected = *profile;
                    }
                }
                if !state.machines.is_empty() {
                    ui.separator();
                    ui.label(RichText::new("Installed profiles").small().color(muted(ui)));
                    for (index, machine) in state.machines.iter().enumerate() {
                        if ui
                            .selectable_label(
                                state.active_machine == Some(index),
                                format!("{} ({})", machine.name, machine.protocol.short_label()),
                            )
                            .clicked()
                        {
                            selected_machine = Some(index);
                        }
                    }
                }
                ui.separator();
                if ui
                    .selectable_label(state.is_custom(), "Custom cutter")
                    .clicked()
                {
                    selected_custom = true;
                }
            });
        if let Some(index) = selected_machine
            && state.select_machine(index)
        {
            changed = true;
        }
        if selected_custom {
            if !state.is_custom() {
                state.select_custom();
                changed = true;
            }
        } else if selected.id != state.selection.id() {
            state.select_profile(selected);
            changed = true;
        }
    });
    let profile = state.profile();
    ui.label(
        RichText::new(format!(
            "{}, {} units/mm, cut area up to {}, {} baud serial",
            profile.protocol.short_label(),
            profile.units_per_mm,
            state
                .units
                .format_pair(profile.max_media_width_mm, profile.max_media_length_mm),
            profile.serial.baud_rate
        ))
        .small()
        .color(muted(ui)),
    );
    if !profile.setup_note.is_empty() {
        ui.label(
            RichText::new(profile.setup_note)
                .small()
                .color(Color32::from_rgb(225, 160, 80)),
        );
    }
    if state.is_running() {
        ui.label(
            RichText::new(
                "Changes apply to the next cut; the running job keeps its captured settings.",
            )
            .small()
            .color(muted(ui)),
        );
    }
    if let Some(warning) = &state.machines_warning {
        ui.label(
            RichText::new(warning)
                .small()
                .color(Color32::from_rgb(225, 160, 80)),
        );
    }
    if state.machines.is_empty()
        && let Some(directory) = cutbear_core::machines_directory()
    {
        ui.label(
            RichText::new(format!(
                "Add a machine with a profile file in {}",
                directory.display()
            ))
            .small()
            .color(muted(ui)),
        );
    }
    if state.is_custom() && show_custom_cutter(ui, state) {
        changed = true;
    }

    ui.horizontal_wrapped(|ui| {
        ui.label("Port");
        let selected = state
            .selected_port
            .as_ref()
            .map(|port| state.port_label(port))
            .unwrap_or_else(|| "Select port".to_string());
        let labels = state
            .ports
            .iter()
            .map(|port| (port.clone(), state.port_label(port)))
            .collect::<Vec<_>>();
        // Keep the Refresh button on the same line in a narrow panel instead of
        // letting the combo push it out of the panel.
        let combo_width = (ui.available_width() - 84.0).clamp(120.0, 260.0);
        egui::ComboBox::from_id_salt("cutbear_port")
            .width(combo_width)
            .selected_text(selected)
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut state.selected_port, None, "Select port");
                for (port, label) in labels {
                    ui.selectable_value(&mut state.selected_port, Some(port), label);
                }
            });
        if ui.small_button("Refresh").clicked() {
            state.refresh_ports();
        }
        ui.ctx().request_repaint_after(PORT_SCAN_INTERVAL);
    });
    if let Some(port) = state.selected_port.clone() {
        if !state.ports.contains(&port) {
            ui.label(
                RichText::new(format!(
                    "{} is not detected; the next send will retry it.",
                    port.display()
                ))
                .small()
                .color(Color32::from_rgb(225, 160, 100)),
            );
        }
        if let Some(device) = state.usb_device(&port) {
            ui.label(RichText::new(device.details()).small().color(muted(ui)));
        }
    }
    if let Some(error) = &state.ports_error {
        ui.label(
            RichText::new(error)
                .small()
                .color(Color32::from_rgb(225, 120, 120)),
        );
    }
    if ui
        .checkbox(&mut state.manual_port_enabled, "Manual port")
        .changed()
    {
        changed = true;
    }
    if state.manual_port_enabled {
        ui.add(
            egui::TextEdit::singleline(&mut state.manual_port)
                .hint_text("/dev/ttyUSB0")
                .desired_width(f32::INFINITY),
        );
    }

    let active = state.profile();
    let units = state.units;
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.label("Force");
        if ui
            .add(
                egui::DragValue::new(&mut state.settings.force_gf)
                    .range(active.min_force_gf..=active.max_force_gf)
                    .speed(1.0)
                    .update_while_editing(false)
                    .suffix(" gf"),
            )
            .changed()
        {
            changed = true;
        }
        ui.label("Speed");
        let speed = speed_drag(
            ui,
            &mut state.settings.speed_mm_s,
            active.max_speed_mm_s,
            units,
        )
        .on_hover_text(format!(
            "Sent in whole centimetres per second; the value snaps to {}",
            format_dimension(10.0, units)
        ));
        if speed.changed() {
            state.settings.normalize_speed(active.max_speed_mm_s);
            changed = true;
        }
    });
    egui::CollapsingHeader::new(RichText::new("Machine notes").small().color(muted(ui)))
        .id_salt("cutbear_machine_notes")
        .default_open(false)
        .show(ui, |ui| {
            show_dialect_tool_note(ui, &active);
            show_machine_setup_notes(ui, &active);
        });
    changed
}

/// Explains a tool setting the active profile cannot transmit. GP-GL sends a
/// speed level only, DMPL sends neither, and a CAMM-GL III profile leaves the
/// force on the machine, so an operator should not expect the force or speed
/// control to have an effect.
fn show_dialect_tool_note(ui: &mut egui::Ui, profile: &CutterProfile) {
    let note = if !profile.protocol.sends_speed() {
        "This dialect sends neither force nor speed; set both on the cutter."
    } else if !profile.protocol.sends_force() {
        "GP-GL sends the speed level only; set the cutting force on the cutter."
    } else if !profile.tool_commands.sends_force() {
        "CAMM-GL III !ST selects the tool and the cutter keeps its own force setting; set the cutting force there."
    } else {
        return;
    };
    ui.label(
        RichText::new(note)
            .small()
            .color(Color32::from_rgb(225, 160, 80)),
    );
}

/// Tells the operator what a job changes on the machine itself: the blade
/// compensation it turns off, and the motors it holds until the job ends.
fn show_machine_setup_notes(ui: &mut egui::Ui, profile: &CutterProfile) {
    let notes = [
        (
            profile.blade_offset_command(),
            "This job turns the machine's own blade-offset compensation off (!ZO 0); the path already carries the offset.",
        ),
        (
            profile.motor_hold_command(),
            "This machine holds its motors for the job and releases them when it ends (!MC).",
        ),
    ];
    for (command, note) in notes {
        if command.is_some() {
            ui.label(RichText::new(note).small().color(muted(ui)));
        }
    }
}

fn show_custom_cutter(ui: &mut egui::Ui, state: &mut CutBearState) -> bool {
    let mut changed = false;
    ui.add_space(4.0);
    section(ui, "Custom Cutter");
    ui.label(
        RichText::new("Editable limits and command dialect for a machine that is not built in.")
            .small()
            .color(muted(ui)),
    );

    {
        let limits = state.profile();
        let units = state.units;
        let custom = state.custom_mut();
        let min_force = limits.min_force_gf;
        let max_force = limits.max_force_gf;
        let max_speed = limits.max_speed_mm_s;
        egui::Grid::new("cutbear_custom_cutter")
            .num_columns(2)
            .spacing([8.0, 4.0])
            .show(ui, |ui| {
                ui.label("Cut width");
                changed |= dimension_drag(
                    ui,
                    &mut custom.max_media_width_mm,
                    CustomCutter::MIN_MEDIA_MM..=CustomCutter::MAX_MEDIA_MM,
                    1.0,
                    units,
                )
                .changed();
                ui.end_row();

                ui.label("Cut length");
                changed |= dimension_drag(
                    ui,
                    &mut custom.max_media_length_mm,
                    CustomCutter::MIN_MEDIA_MM..=CustomCutter::MAX_MEDIA_MM,
                    10.0,
                    units,
                )
                .changed();
                ui.end_row();

                ui.label("Units");
                changed |= ui
                    .add(
                        egui::DragValue::new(&mut custom.units_per_mm)
                            .range(CustomCutter::MIN_UNITS_PER_MM..=CustomCutter::MAX_UNITS_PER_MM)
                            .speed(1.0)
                            .update_while_editing(false)
                            .suffix(" units/mm"),
                    )
                    .changed();
                ui.end_row();

                ui.label("Command");
                ui.horizontal_wrapped(|ui| {
                    for protocol in [Protocol::Hpgl, Protocol::Gpgl, Protocol::Dmpl] {
                        changed |= ui
                            .selectable_value(
                                &mut custom.protocol,
                                protocol,
                                protocol.short_label(),
                            )
                            .on_hover_text(protocol.label())
                            .changed();
                    }
                });
                ui.end_row();

                ui.label("Blade offset");
                let hpgl = custom.protocol == Protocol::Hpgl;
                ui.horizontal(|ui| {
                    ui.add_enabled_ui(hpgl, |ui| {
                        changed |= ui
                            .selectable_value(
                                &mut custom.blade_offset,
                                BladeOffset::Firmware,
                                "Cutter",
                            )
                            .on_hover_text(
                                "The cutter compensates for its own blade; no offset command is sent.",
                            )
                            .changed();
                        changed |= ui
                            .selectable_value(&mut custom.blade_offset, BladeOffset::Host, "Host")
                            .on_hover_text(
                                "The host compensates the path, so each job turns the cutter's own compensation off with !ZO 0. Only third-party CM-24 notes document !ZO.",
                            )
                            .changed();
                    })
                    .response
                    .on_disabled_hover_text("Only an HP-GL stream carries !ZO");
                });
                ui.end_row();

                ui.label("Tool stations");
                changed |= ui
                    .add_enabled(
                        custom.protocol == Protocol::Hpgl,
                        egui::DragValue::new(&mut custom.tool_stations)
                            .range(
                                CustomCutter::MIN_TOOL_STATIONS..=CustomCutter::MAX_TOOL_STATIONS,
                            )
                            .speed(1.0)
                            .update_while_editing(false)
                            .suffix(" stations"),
                    )
                    .on_disabled_hover_text("Only CAMM-GL III selects tool stations")
                    .changed();
                ui.end_row();

                ui.label("Min force");
                changed |= ui
                    .add(
                        egui::DragValue::new(&mut custom.min_force_gf)
                            .range(CustomCutter::MIN_FORCE_GF..=max_force)
                            .speed(1.0)
                            .update_while_editing(false)
                            .suffix(" gf"),
                    )
                    .changed();
                ui.end_row();

                ui.label("Max force");
                changed |= ui
                    .add(
                        egui::DragValue::new(&mut custom.max_force_gf)
                            .range(min_force..=CustomCutter::MAX_FORCE_GF)
                            .speed(1.0)
                            .update_while_editing(false)
                            .suffix(" gf"),
                    )
                    .changed();
                ui.end_row();

                ui.label("Default force");
                changed |= ui
                    .add(
                        egui::DragValue::new(&mut custom.default_force_gf)
                            .range(min_force..=max_force)
                            .speed(1.0)
                            .update_while_editing(false)
                            .suffix(" gf"),
                    )
                    .changed();
                ui.end_row();

                ui.label("Max speed");
                changed |= speed_drag(
                    ui,
                    &mut custom.max_speed_mm_s,
                    CustomCutter::MAX_SPEED_MM_S,
                    units,
                )
                .changed();
                ui.end_row();

                ui.label("Default speed");
                changed |=
                    speed_drag(ui, &mut custom.default_speed_mm_s, max_speed, units).changed();
                ui.end_row();

                ui.label("Baud");
                changed |= ui
                    .add(
                        egui::DragValue::new(&mut custom.serial.baud_rate)
                            .range(CustomCutter::MIN_BAUD_RATE..=CustomCutter::MAX_BAUD_RATE)
                            .speed(100.0)
                            .update_while_editing(false)
                            .suffix(" baud"),
                    )
                    .changed();
                ui.end_row();

                ui.label("Parity");
                ui.horizontal(|ui| {
                    changed |= ui
                        .selectable_value(&mut custom.serial.parity, SerialParity::None, "None")
                        .changed();
                    changed |= ui
                        .selectable_value(&mut custom.serial.parity, SerialParity::Even, "Even")
                        .changed();
                    changed |= ui
                        .selectable_value(&mut custom.serial.parity, SerialParity::Odd, "Odd")
                        .changed();
                });
                ui.end_row();

                ui.label("Stop bits");
                ui.horizontal(|ui| {
                    changed |= ui
                        .selectable_value(&mut custom.serial.stop_bits, 1, "1")
                        .changed();
                    changed |= ui
                        .selectable_value(&mut custom.serial.stop_bits, 2, "2")
                        .changed();
                });
                ui.end_row();

                ui.label("Flow");
                ui.horizontal(|ui| {
                    changed |= ui
                        .selectable_value(
                            &mut custom.serial.flow_control,
                            SerialFlowControl::None,
                            "None",
                        )
                        .changed();
                    changed |= ui
                        .selectable_value(
                            &mut custom.serial.flow_control,
                            SerialFlowControl::XonXoff,
                            "XON/XOFF",
                        )
                        .changed();
                    changed |= ui
                        .selectable_value(
                            &mut custom.serial.flow_control,
                            SerialFlowControl::RtsCts,
                            "RTS/CTS",
                        )
                        .changed();
                });
                ui.end_row();
            });
    }

    ui.label(
        RichText::new(
            "Serial always uses 8 data bits; parity, stop bits, and flow control are configurable.",
        )
        .small()
        .color(muted(ui)),
    );
    let custom_profile = state.profile();
    show_dialect_tool_note(ui, &custom_profile);
    if changed {
        state.apply_custom_edits();
    }
    changed
}

fn show_layers(ui: &mut egui::Ui, doc: &CanvasDoc, state: &mut CutBearState) -> bool {
    let layers = cut_layers(doc);
    if layers.is_empty() {
        ui.label(
            RichText::new(
                "No vector path layers. Import an SVG or choose Active layer trace for raster artwork.",
            )
                .small()
                .color(muted(ui)),
        );
        if doc.active_layer().is_some_and(layer_is_traceable)
            && ui.button("Trace active layer").clicked()
        {
            state.source = CutSourceMode::RasterTrace;
            state.preview_dirty = true;
            return true;
        }
        return false;
    }

    let mut changed = false;
    ui.horizontal(|ui| {
        if ui.small_button("All").clicked() {
            state.select_all();
            changed = true;
        }
        if ui.small_button("None").clicked() {
            state.select_none(doc);
            changed = true;
        }
        let selected = state.selected_ids(doc).len();
        ui.label(
            RichText::new(format!("{selected} selected"))
                .small()
                .color(muted(ui)),
        );
    });
    ui.label(
        RichText::new("Cut order follows bottom-to-top layer order.")
            .small()
            .color(muted(ui)),
    );
    ui.add_space(2.0);

    for (index, layer) in layers.iter().enumerate() {
        show_layer_row(ui, layer, index + 1, state, &mut changed);
    }
    if layers
        .iter()
        .any(|layer| state.layer_role(layer.id) == LayerRole::Score)
    {
        ui.horizontal(|ui| {
            ui.label(RichText::new("Score force").small().color(muted(ui)));
            ui.add(
                egui::DragValue::new(&mut state.score_settings.force_gf)
                    .range(1..=500)
                    .suffix(" gf"),
            );
            ui.label(RichText::new("Speed").small().color(muted(ui)));
            ui.add(
                egui::DragValue::new(&mut state.score_settings.speed_mm_s)
                    .range(10..=500)
                    .suffix(state.units.speed_suffix()),
            );
        });
    }
    changed
}

fn show_layer_row(
    ui: &mut egui::Ui,
    layer: &CutLayerInfo,
    order: usize,
    state: &mut CutBearState,
    changed: &mut bool,
) {
    ui.horizontal(|ui| {
        ui.add_space(layer.depth as f32 * 10.0);
        ui.label(
            RichText::new(format!("{order:02}"))
                .small()
                .color(muted(ui)),
        );
        let mut role = state.layer_role(layer.id);
        ui.add_enabled_ui(layer.visible && layer.cuttable, |ui| {
            egui::ComboBox::from_id_salt(("layer-role", layer.id))
                .selected_text(role.label())
                .width(96.0)
                .show_ui(ui, |ui| {
                    for option in LayerRole::ALL {
                        if ui
                            .selectable_value(&mut role, option, option.label())
                            .clicked()
                        {
                            state.set_layer_role(layer.id, option);
                            *changed = true;
                        }
                    }
                });
        });
        draw_swatch(ui, layer.color);
        let tail = if !layer.cuttable {
            "unsupported".to_string()
        } else if !layer.visible {
            "hidden".to_string()
        } else if layer.is_svg {
            "SVG".to_string()
        } else if layer.is_text {
            "text".to_string()
        } else {
            format!("{} paths", layer.path_count)
        };
        // Reserve the tail's width so a long layer name truncates instead of
        // pushing the path count out of the row.
        let tail_width = 10.0 + tail.chars().count() as f32 * 6.5;
        let name_width = (ui.available_width() - tail_width).max(48.0);
        ui.add_sized(
            [name_width, 18.0],
            egui::Label::new(RichText::new(&layer.name).color(if layer.visible {
                text(ui)
            } else {
                muted(ui)
            }))
            .truncate(),
        )
        .on_hover_text(&layer.name);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(RichText::new(tail).small().color(muted(ui)));
        });
    });
    if layer.is_svg {
        ui.label(
            RichText::new(
                "Imported SVG paths cut directly; text, clips, masks, filters, and images are reported as warnings.",
            )
            .small()
            .color(muted(ui)),
        );
    } else if !layer.cuttable {
        ui.label(
            RichText::new("This layer cannot be cut directly.")
                .small()
                .color(muted(ui)),
        );
    }
}

/// Per-machine scale and origin correction. The correction is stored with the
/// job preset and applied after placement, so a measured error is corrected
/// for every job sent to that machine.
fn show_calibration(ui: &mut egui::Ui, state: &mut CutBearState, changed: &mut bool) {
    ui.add_space(2.0);
    ui.label(
        RichText::new("Machine calibration")
            .small()
            .color(muted(ui)),
    );
    let units = state.units;
    egui::Grid::new("cutbear_calibration")
        .num_columns(2)
        .spacing([6.0, 3.0])
        .show(ui, |ui| {
            let mut scale_x_percent = state.layout.calibration.scale_x * 100.0;
            ui.label("Scale X");
            if ui
                .add(
                    egui::DragValue::new(&mut scale_x_percent)
                        .range(90.0..=110.0)
                        .speed(0.05)
                        .suffix("%"),
                )
                .on_hover_text(format!(
                    "Measured width of the {} calibration square, as a percentage of nominal",
                    format_dimension(100.0, units)
                ))
                .changed()
            {
                state.layout.calibration.scale_x = scale_x_percent / 100.0;
                *changed = true;
            }
            ui.end_row();

            let mut scale_y_percent = state.layout.calibration.scale_y * 100.0;
            ui.label("Scale Y");
            if ui
                .add(
                    egui::DragValue::new(&mut scale_y_percent)
                        .range(90.0..=110.0)
                        .speed(0.05)
                        .suffix("%"),
                )
                .on_hover_text(format!(
                    "Measured height of the {} calibration square, as a percentage of nominal",
                    format_dimension(100.0, units)
                ))
                .changed()
            {
                state.layout.calibration.scale_y = scale_y_percent / 100.0;
                *changed = true;
            }
            ui.end_row();

            ui.label("Origin X");
            *changed |= dimension_drag(
                ui,
                &mut state.layout.calibration.origin_x_mm,
                -5.0..=5.0,
                0.01,
                units,
            )
            .changed();
            ui.end_row();

            ui.label("Origin Y");
            *changed |= dimension_drag(
                ui,
                &mut state.layout.calibration.origin_y_mm,
                -5.0..=5.0,
                0.01,
                units,
            )
            .changed();
            ui.end_row();
        });
    ui.horizontal(|ui| {
        if ui
            .small_button("Reset correction")
            .on_hover_text("Return the scale to 100 percent and the origin to zero")
            .clicked()
        {
            state.layout.calibration = CutBearCalibration::identity();
            *changed = true;
        }
    });
    ui.label(
        RichText::new(format!(
            "Cut the pattern, measure the {} square and the cross, then enter the correction; re-cut before trusting it.",
            format_dimension(100.0, units)
        ))
        .small()
        .color(muted(ui)),
    );
}

fn draw_swatch(ui: &mut egui::Ui, color: Option<ColorRgba8>) {
    let (rect, _) = ui.allocate_exact_size(vec2(12.0, 12.0), Sense::hover());
    ui.painter()
        .rect_filled(rect, CornerRadius::same(2), well_bg(ui));
    if let Some(color) = color {
        ui.painter().rect_filled(
            rect.shrink(2.0),
            CornerRadius::same(1),
            Color32::from_rgb(color.r, color.g, color.b),
        );
    }
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(2),
        Stroke::new(1.0, border(ui)),
        egui::StrokeKind::Inside,
    );
}

/// Label for one colour job in the queue: its place in the order, then the
/// colour's name, so the operator knows which vinyl to load next.
fn color_job_label(
    color: Option<ColorRgba8>,
    layer_count: usize,
    copies: u32,
    position: usize,
    total: usize,
) -> String {
    let color = match color {
        Some(color) => color_label(color),
        None => "uncoloured".to_string(),
    };
    let mut label = format!("Colour {position} of {total} · {color}");
    if copies > 1 {
        label.push_str(&format!(" · {copies} copies · {layer_count} layer(s)"));
    } else {
        label.push_str(&format!(" · {layer_count} layer(s)"));
    }
    label
}

/// The colour the Send preview is showing, as "Colour 1 of 2 · Red", so the
/// sections around it can say whose numbers they are reporting.
fn active_colour_caption(doc: &CanvasDoc, state: &CutBearState) -> Option<String> {
    let color = state.color_preview?;
    let groups = color_groups(doc, &state.layer_roles);
    let (position, group) = groups
        .iter()
        .enumerate()
        .find(|(_, group)| group.color.map(|color| (color.r, color.g, color.b)) == color)?;
    let name = group
        .color
        .map_or_else(|| "uncoloured".to_string(), color_label);
    Some(format!(
        "Colour {} of {} · {name}",
        position + 1,
        groups.len()
    ))
}

/// A section header that names the colour being shown, when one is.
fn colour_section(base: &str, caption: Option<&str>) -> String {
    match caption {
        Some(caption) => format!("{base} · {caption}"),
        None => base.to_string(),
    }
}

/// One colour row, shared by the Send list and the Job tab so the two cannot
/// drift: the tick, the swatch, the job's label, and a preview button, plus the
/// copies field where the row is the one that changes the job.
fn show_color_row(
    ui: &mut egui::Ui,
    doc: &CanvasDoc,
    state: &mut CutBearState,
    position: usize,
    group: &ColorGroup,
    groups: usize,
    with_copies: bool,
) {
    let color = group.color.map(|color| (color.r, color.g, color.b));
    let copies = state.color_quantity(color);
    let name = group
        .color
        .map_or_else(|| "uncoloured".to_string(), color_label);
    ui.horizontal_wrapped(|ui| {
        if groups > 1 {
            let mut selected = state.color_selected(color);
            if ui
                .checkbox(&mut selected, "")
                .on_hover_text("Cut this colour; unticked colours stay out of the queue")
                .changed()
            {
                state.set_color_selected(color, selected);
            }
            draw_swatch(ui, group.color);
            let label = if with_copies {
                format!("{}. {name}", position + 1)
            } else {
                color_job_label(group.color, group.layer_count, copies, position + 1, groups)
            };
            ui.label(RichText::new(label).small().color(text(ui)));
        } else {
            draw_swatch(ui, group.color);
            ui.label(RichText::new(name).small().color(text(ui)));
        }
        if with_copies {
            let mut requested = copies;
            if ui
                .add(
                    egui::DragValue::new(&mut requested)
                        .range(1..=MAX_COLOR_COPIES)
                        .speed(0.1)
                        .prefix("× "),
                )
                .on_hover_text("Copies to cut for this colour")
                .changed()
            {
                state.set_color_quantity(color, requested);
            }
        }
        let can_preview = state.tiling.is_none() && state.batch.is_none() && !state.is_running();
        let active = state.color_preview == Some(color);
        if ui
            .add_enabled(
                can_preview && !active,
                egui::Button::new(if active { "Showing" } else { "Preview" }).small(),
            )
            .on_hover_text("Show this colour and its copies in the large preview")
            .clicked()
            && let Err(error) = state.preview_color(doc, color)
        {
            state.preview_error = Some(state.describe_error(&error));
        }
    });
}

/// The colour split the footer's "Cut colour 1 of N" button works through: one
/// job per fill or stroke colour, in cut order. Each colour is listed with the
/// size of its own job, because each is cut on its own piece of vinyl.
fn show_color_split_body(ui: &mut egui::Ui, doc: &CanvasDoc, state: &mut CutBearState) {
    if state.tiling.is_some() {
        note(
            ui,
            "Oversized artwork is tiled: colour jobs are unavailable, and Send cuts the numbered sheets.",
        );
        return;
    }
    let groups = color_groups(doc, &state.layer_roles);
    if groups.is_empty() {
        ui.label(
            RichText::new("No cut layer has a fill or stroke colour.")
                .small()
                .color(muted(ui)),
        );
        return;
    }
    let units = state.units;
    let mut ticked = 0usize;
    if groups.len() > 1 {
        let whole = state.color_preview.is_none();
        if ui
            .add_enabled(
                !whole,
                egui::Button::new(if whole {
                    "Showing whole job"
                } else {
                    "Show whole job"
                })
                .small(),
            )
            .on_hover_text("Preview every colour on the shared sheet")
            .clicked()
        {
            state.show_whole_job(doc);
        }
    }
    for (position, group) in groups.iter().enumerate() {
        let color = group.color.map(|color| (color.r, color.g, color.b));
        show_color_row(ui, doc, state, position, group, groups.len(), false);
        if state.color_selected(color) {
            ticked += 1;
        }
        let mut facts = Vec::new();
        if let Some((width_mm, height_mm)) = state.color_job_size(color) {
            facts.push(format!(
                "one copy {}",
                units.format_pair(width_mm, height_mm)
            ));
        }
        // The sheet is what this colour will be cut from, so it is quoted next
        // to the job it holds.
        if groups.len() > 1
            && let Some((width_mm, height_mm)) = state.color_sheet_size(color)
        {
            facts.push(format!("sheet {}", units.format_pair(width_mm, height_mm)));
        }
        // A colour job in a multi-colour queue is always fitted to its own
        // artwork, so only a single-colour job can sit on a shared cut area.
        if !state.fit_cut_area_to_job && groups.len() == 1 {
            facts.push("on the shared cut area".to_string());
        }
        if !facts.is_empty() {
            ui.label(RichText::new(facts.join(" · ")).small().color(muted(ui)));
        }
    }
    if groups.len() == 1 {
        ui.label(
            RichText::new("One colour, so the whole job cuts at once.")
                .small()
                .color(muted(ui)),
        );
    } else if ticked == 0 {
        ui.label(
            RichText::new("No colour is ticked, so nothing would be queued.")
                .small()
                .color(Color32::from_rgb(225, 160, 80)),
        );
    } else {
        ui.label(
            RichText::new(
                "Ticked colours queue in this order, one job each. Simulate shows the colour you pick.",
            )
            .small()
            .color(muted(ui)),
        );
    }
}

/// The colour editor under Set up: tick a colour for the queue, set its copies,
/// and preview one colour on its own. Each row stays short enough for the
/// narrow panel, and the note under the list wraps instead of widening it.
fn show_colors(
    ui: &mut egui::Ui,
    doc: &CanvasDoc,
    state: &mut CutBearState,
    _action: &mut CutBearAction,
) {
    let groups = color_groups(doc, &state.layer_roles);
    if groups.is_empty() {
        note(ui, "Cut paths have no fill or stroke colour.");
        return;
    }
    let several = groups.len() > 1;
    // A colour preview can be started here too, so the way back to the whole
    // job belongs here as well as in Send.
    if state.color_preview.is_some()
        && ui
            .button("Show whole job")
            .on_hover_text("Preview every colour on the shared sheet again")
            .clicked()
    {
        state.show_whole_job(doc);
    }
    for (position, group) in groups.iter().enumerate() {
        show_color_row(ui, doc, state, position, group, groups.len(), true);
    }
    note(
        ui,
        if several {
            "Ticked colours queue in this order, one job each; each is fitted to its own artwork."
        } else {
            "One colour, so the whole job cuts at once."
        },
    );
    if several && state.tiling.is_some() {
        note(
            ui,
            "Colour jobs are unavailable while oversized artwork is tiled; cut the tiled sheets instead.",
        );
    }
}

fn finite_dimension(value: f32, fallback: f32) -> f32 {
    if value.is_finite() { value } else { fallback }
}

/// Formats a number in the selected display units, without the unit suffix.
fn format_dimension_value(millimetres: f32, units: CutUnits) -> String {
    units.format_length_value(millimetres)
}

/// Formats a millimetre value with the selected unit suffix.
pub fn format_dimension(millimetres: f32, units: CutUnits) -> String {
    units.format_length(millimetres)
}

/// Parses a typed value in the selected units and returns millimetres.
fn parse_dimension(text: &str, units: CutUnits) -> Option<f32> {
    units.parse_length(text)
}

/// A speed field that displays the selected units but stores millimetres per
/// second. The encoder sends whole centimetres per second, so the caller
/// normalizes a typed value to the nearest 10 mm/s.
fn speed_drag(
    ui: &mut egui::Ui,
    speed_mm_s: &mut u16,
    max_speed_mm_s: u16,
    units: CutUnits,
) -> egui::Response {
    let max = f32::from(max_speed_mm_s.max(10));
    let mut displayed = units.from_mm(f32::from(*speed_mm_s));
    let response = ui.add(
        egui::DragValue::new(&mut displayed)
            .range(units.from_mm(10.0)..=units.from_mm(max))
            .speed(if units == CutUnits::Inches { 0.1 } else { 1.0 })
            .max_decimals(if units == CutUnits::Inches { 2 } else { 0 })
            .update_while_editing(false)
            .suffix(units.speed_suffix()),
    );
    if response.changed() {
        let millimetres = units.to_mm(displayed).round().clamp(10.0, max);
        *speed_mm_s = millimetres as u16;
    }
    response
}

/// A millimetre-backed drag field that displays and accepts the selected units.
fn dimension_drag(
    ui: &mut egui::Ui,
    value: &mut f32,
    range: RangeInclusive<f32>,
    speed_mm: f32,
    units: CutUnits,
) -> egui::Response {
    let formatter_units = units;
    let parser_units = units;
    ui.add(
        egui::DragValue::new(value)
            .range(range)
            .speed(if units == CutUnits::Inches {
                (speed_mm / CutUnits::MM_PER_INCH).max(0.01)
            } else {
                speed_mm
            })
            .update_while_editing(false)
            .custom_formatter(move |value, _| format_dimension_value(value as f32, formatter_units))
            .custom_parser(move |text| parse_dimension(text, parser_units).map(f64::from))
            .suffix(units.suffix()),
    )
}

/// The document's physical size in millimetres, the 100 % reference for a
/// size entry.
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

/// Sizes the artwork so it is `width_mm` wide, and resizes the cut area to hold
/// it, so sizing the artwork sizes the sheet with it.
pub fn apply_artwork_width(
    state: &mut CutBearState,
    native_width_mm: f32,
    native_height_mm: f32,
    width_mm: f32,
) -> bool {
    if native_width_mm <= 0.0 {
        return false;
    }
    state.layout.scale_percent = (width_mm / native_width_mm * 100.0).clamp(1.0, 1_000.0);
    if state.lock_artwork_ratio {
        state.layout.scale_y_percent = 0.0;
    }
    fit_cut_area_to_native(state, native_width_mm, native_height_mm);
    true
}

/// Sizes the artwork so it is `height_mm` tall; the width follows.
pub fn apply_artwork_height(
    state: &mut CutBearState,
    native_width_mm: f32,
    native_height_mm: f32,
    height_mm: f32,
) -> bool {
    if native_height_mm <= 0.0 {
        return false;
    }
    let percent = (height_mm / native_height_mm * 100.0).clamp(1.0, 1_000.0);
    if state.lock_artwork_ratio {
        state.layout.scale_percent = percent;
        state.layout.scale_y_percent = 0.0;
    } else {
        state.layout.scale_y_percent = percent;
    }
    fit_cut_area_to_native(state, native_width_mm, native_height_mm);
    true
}

/// Turns the artwork's ratio lock on or off. Turning it off keeps the current
/// height so the two fields can then be sized on their own.
pub fn set_artwork_ratio_lock(state: &mut CutBearState, locked: bool) {
    state.lock_artwork_ratio = locked;
    if locked {
        state.layout.scale_y_percent = 0.0;
    } else if state.layout.scale_y_percent <= 0.0 {
        state.layout.scale_y_percent = state.layout.scale_x() * 100.0;
    }
}

/// The artwork's size after rotation, in millimetres.
fn rotated_artwork_size(state: &CutBearState, width_mm: f32, height_mm: f32) -> (f32, f32) {
    let quarter_turn = (state.layout.rotation_degrees.rem_euclid(180.0) - 90.0).abs() < 0.01;
    if quarter_turn {
        (height_mm, width_mm)
    } else {
        (width_mm, height_mm)
    }
}

/// The paging explanation split around its clickable margin.
#[derive(Clone, Debug)]
pub struct PagingNote {
    /// Text before the margin; when there is none it carries the advice.
    pub lead: String,
    /// The verified weed margin that fits on one sheet, if there is one.
    pub margin_mm: Option<f32>,
    /// Text after the margin.
    pub tail: String,
}

/// Draws the paging explanation with its suggested weed margin as a link. A
/// click applies that margin and rebuilds, returning the copies to one sheet.
pub fn paging_note_widget(ui: &mut egui::Ui, doc: &CanvasDoc, state: &mut CutBearState) {
    let Some(note) = state.paging_note_parts() else {
        return;
    };
    let units = state.units;
    let color = Color32::from_rgb(225, 160, 80);
    let mut apply = None;
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(&note.lead).small().color(color));
        if let Some(margin) = note.margin_mm {
            if ui
                .link(RichText::new(units.format_length(margin)).small())
                .on_hover_text("Set this weed margin and fit the copies on one sheet")
                .clicked()
            {
                apply = Some(margin);
            }
            ui.label(RichText::new(&note.tail).small().color(color));
        }
    });
    if let Some(margin) = apply {
        state.set_weed_margin(doc, margin);
    }
}

/// Grows or shrinks the cut area to hold every copy, its gap, and the origin
/// margins, so adding a copy widens the sheet instead of pushing it into tiles.
///
/// The size comes from the cut geometry's real bounds, not the document canvas:
/// an imported drawing often has transparent padding, and sizing from the
/// canvas left a strip of empty cut area beside every copy.
pub fn fit_cut_area_to_job(doc: &CanvasDoc, state: &mut CutBearState) {
    if !state.fit_cut_area_to_job {
        return;
    }
    let (cell_width_mm, cell_height_mm) =
        artwork_cell_size_mm(state, doc).unwrap_or_else(|| canvas_cell_size_mm(state, doc));
    fit_cut_area_to_cell(state, cell_width_mm, cell_height_mm);
}

/// One copy's cut bounds, weed margin included, measured by building the job at
/// the current scale and rotation. `None` when nothing would cut.
fn artwork_cell_size_mm(state: &CutBearState, doc: &CanvasDoc) -> Option<(f32, f32)> {
    let mut probe = state.build_layout();
    probe.copies_x = 1;
    probe.copies_y = 1;
    probe.origin_x_mm = 0.0;
    probe.origin_y_mm = 0.0;
    probe.media_width_mm = 1_000_000.0;
    probe.media_height_mm = 1_000_000.0;
    let plan = state.build_for_layout(doc, probe).ok()?;
    (plan.width_mm > 0.0 && plan.height_mm > 0.0).then_some((plan.width_mm, plan.height_mm))
}

/// The weed margin only widens a copy when a weeding aid is in the cut.
fn weed_margin_mm(state: &CutBearState) -> f32 {
    if state.production.weed_box
        || state.production.weed_split_horizontal
        || state.production.weed_split_vertical
        || state.production.weed_sections
    {
        state.production.weed_margin_mm.max(0.0)
    } else {
        0.0
    }
}

/// Fallback for a document with no buildable cut: the canvas size plus margin.
fn canvas_cell_size_mm(state: &CutBearState, doc: &CanvasDoc) -> (f32, f32) {
    let (native_width_mm, native_height_mm) = document_size_mm(doc);
    let (art_width_mm, art_height_mm) = rotated_artwork_size(
        state,
        native_width_mm * state.layout.scale_x(),
        native_height_mm * state.layout.scale_y(),
    );
    let margin_mm = weed_margin_mm(state);
    (
        art_width_mm + 2.0 * margin_mm,
        art_height_mm + 2.0 * margin_mm,
    )
}

/// Canvas-sized fit used while the artwork's own size is being typed; the
/// caller refits from the built cut once the document can be measured.
fn fit_cut_area_to_native(state: &mut CutBearState, native_width_mm: f32, native_height_mm: f32) {
    if !state.fit_cut_area_to_job {
        return;
    }
    let (art_width_mm, art_height_mm) = rotated_artwork_size(
        state,
        native_width_mm * state.layout.scale_x(),
        native_height_mm * state.layout.scale_y(),
    );
    let margin_mm = weed_margin_mm(state);
    fit_cut_area_to_cell(
        state,
        art_width_mm + 2.0 * margin_mm,
        art_height_mm + 2.0 * margin_mm,
    );
}

fn fit_cut_area_to_cell(state: &mut CutBearState, cell_width_mm: f32, cell_height_mm: f32) {
    let (width, height) = cut_area_for_cell(state.layout, cell_width_mm, cell_height_mm);
    state.layout.media_width_mm = width;
    state.layout.media_height_mm = height;
}

/// The cut area that holds a copy grid of `cell_width_mm` by `cell_height_mm`,
/// with the gap and the origin margins included.
fn cut_area_for_cell(layout: CutLayout, cell_width_mm: f32, cell_height_mm: f32) -> (f32, f32) {
    let copies_x = layout.copies_x.max(1) as f32;
    let copies_y = layout.copies_y.max(1) as f32;
    let gap_mm = layout.gap_mm;
    let across_mm = copies_x * cell_width_mm + (copies_x - 1.0) * gap_mm + 2.0 * layout.origin_x_mm;
    let along_mm = copies_y * cell_height_mm + (copies_y - 1.0) * gap_mm + 2.0 * layout.origin_y_mm;
    (across_mm.clamp(1.0, MAX_VINYL_WIDTH_MM), along_mm.max(1.0))
}

/// The Cut toolbar's artwork size: width and height are both editable,
/// and a ratio lock keeps them proportional.
pub fn artwork_size_fields(ui: &mut egui::Ui, doc: &CanvasDoc, state: &mut CutBearState) -> bool {
    let (native_width_mm, native_height_mm) = document_size_mm(doc);
    if native_width_mm <= 0.0 || native_height_mm <= 0.0 {
        return false;
    }
    let units = state.units;
    let mut changed = false;
    ui.label("Artwork size");
    let mut width_mm = native_width_mm * state.layout.scale_x();
    if sized_dimension_drag(
        ui,
        &mut width_mm,
        1.0..=10_000.0,
        1.0,
        units,
        native_width_mm,
    )
    .on_hover_text("The artwork's width; type 4in, 100mm, or a percentage")
    .changed()
    {
        changed |= apply_artwork_width(state, native_width_mm, native_height_mm, width_mm);
    }
    ui.label("×");
    let mut height_mm = native_height_mm * state.layout.scale_y();
    if sized_dimension_drag(
        ui,
        &mut height_mm,
        1.0..=10_000.0,
        1.0,
        units,
        native_height_mm,
    )
    .on_hover_text("The artwork's height; unlock the ratio to change it on its own")
    .changed()
    {
        changed |= apply_artwork_height(state, native_width_mm, native_height_mm, height_mm);
    }
    let mut locked = state.lock_artwork_ratio;
    if ui
        .checkbox(&mut locked, "Lock ratio")
        .on_hover_text("Keep the artwork's width and height proportional while sizing it")
        .changed()
    {
        set_artwork_ratio_lock(state, locked);
        changed = true;
    }
    changed
}

/// Parses a size entry. `4in` and `101.6mm` are lengths, while `150%` is one and
/// a half times the artwork's own size in that direction.
fn parse_size_entry(text: &str, units: CutUnits, native_mm: f32) -> Option<f32> {
    let text = text.trim();
    if let Some(percent) = text.strip_suffix('%') {
        let percent = percent.trim().parse::<f32>().ok()?;
        if !percent.is_finite() || percent <= 0.0 || native_mm <= 0.0 {
            return None;
        }
        return Some(native_mm * percent / 100.0);
    }
    parse_dimension(text, units)
}

/// Parses the scale field. `150%` is that percentage, while `4in` or `100mm` is
/// the artwork width wanted, converted back into a percentage of its own size.
fn parse_scale_entry(text: &str, units: CutUnits, native_width_mm: f32) -> Option<f32> {
    let text = text.trim();
    if let Some(percent) = text.strip_suffix('%') {
        let percent = percent.trim().parse::<f32>().ok()?;
        if !percent.is_finite() || percent <= 0.0 {
            return None;
        }
        return Some(percent);
    }
    let millimetres = parse_dimension(text, units)?;
    if millimetres <= 0.0 || native_width_mm <= 0.0 {
        return None;
    }
    Some(millimetres / native_width_mm * 100.0)
}

/// A millimetre-backed size field that accepts millimetres, inches, or a
/// percentage of the artwork's own size.
fn sized_dimension_drag(
    ui: &mut egui::Ui,
    value: &mut f32,
    range: RangeInclusive<f32>,
    speed_mm: f32,
    units: CutUnits,
    native_mm: f32,
) -> egui::Response {
    let formatter_units = units;
    let parser_units = units;
    ui.add(
        egui::DragValue::new(value)
            .range(range)
            .speed(if units == CutUnits::Inches {
                (speed_mm / CutUnits::MM_PER_INCH).max(0.01)
            } else {
                speed_mm
            })
            .update_while_editing(false)
            .custom_formatter(move |value, _| format_dimension_value(value as f32, formatter_units))
            .custom_parser(move |text| {
                parse_size_entry(text, parser_units, native_mm).map(f64::from)
            })
            .suffix(units.suffix()),
    )
}

/// Blade, pass, cleanup, and weeding controls. Returns whether the preview
/// needs rebuilding.
/// The vinyl itself: size, feed, and pin margin, kept beside the material it is
/// cut from so a shop stock is chosen in one place.
fn show_vinyl_stock(ui: &mut egui::Ui, state: &mut CutBearState) -> bool {
    let mut changed = false;
    let units = state.units;
    let mut vinyl = state.vinyl;
    let mut save_open = state.vinyl_save_open;
    let mut forget: Option<usize> = None;

    ui.horizontal_wrapped(|ui| {
        ui.label("Vinyl size");
        let stock_label = VINYL_PRESETS
            .iter()
            .find(|preset| preset.stock == vinyl)
            .map(|preset| preset.label.to_string())
            .or_else(|| {
                state
                    .saved_vinyl
                    .iter()
                    .find(|saved| saved.stock == vinyl)
                    .map(|saved| saved.name.clone())
            })
            .unwrap_or_else(|| "Custom size".to_string());
        egui::ComboBox::from_id_salt("cutbear_vinyl_preset")
            .selected_text(stock_label)
            .width(170.0)
            .show_ui(ui, |ui| {
                for preset in VINYL_PRESETS {
                    if ui
                        .selectable_label(vinyl == preset.stock, preset.label)
                        .clicked()
                    {
                        vinyl = preset.stock;
                    }
                }
                if !state.saved_vinyl.is_empty() {
                    ui.separator();
                    ui.label(RichText::new("Saved sizes").small().color(muted(ui)));
                    for (index, saved) in state.saved_vinyl.iter().enumerate() {
                        ui.horizontal(|ui| {
                            if ui
                                .selectable_label(vinyl == saved.stock, &saved.name)
                                .clicked()
                            {
                                vinyl = saved.stock;
                            }
                            if ui
                                .small_button("✕")
                                .on_hover_text("Remove this size from the list")
                                .clicked()
                            {
                                forget = Some(index);
                            }
                        });
                    }
                }
            });
        if ui
            .button("Save size…")
            .on_hover_text("Keep this width and pin margin in the picker")
            .clicked()
        {
            save_open = true;
            if state.vinyl_save_name.trim().is_empty() {
                state.vinyl_save_name = default_vinyl_name(vinyl, units);
            }
        }
    });
    if let Some(index) = forget {
        state.forget_saved_vinyl(index);
    }

    if save_open {
        egui::Modal::new(egui::Id::unique("cutbear_save_vinyl")).show(ui.ctx(), |ui| {
            ui.set_width(320.0);
            ui.label(RichText::new("Save vinyl size").strong().color(text(ui)));
            ui.label(
                RichText::new("Name it and it joins the vinyl list on every launch.")
                    .small()
                    .color(muted(ui)),
            );
            ui.add_space(4.0);
            let response = ui.text_edit_singleline(&mut state.vinyl_save_name);
            let enter = response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            let named = !state.vinyl_save_name.trim().is_empty();
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let save = ui
                    .add_enabled(named, egui::Button::new("Save size"))
                    .on_hover_text("Add this width, feed, and pin margin to the picker")
                    .clicked()
                    || (enter && named);
                if save {
                    let name = state.vinyl_save_name.trim().to_string();
                    if state.save_vinyl(&name) {
                        save_open = false;
                    }
                }
                if ui.button("Cancel").clicked() {
                    save_open = false;
                }
            });
        });
    }
    state.vinyl_save_open = save_open;

    ui.horizontal(|ui| {
        ui.label("Feed");
        let mut pin_feed = vinyl.pin_feed;
        ui.selectable_value(&mut pin_feed, true, "Pin feed");
        ui.selectable_value(&mut pin_feed, false, "Plain");
        if pin_feed != vinyl.pin_feed {
            vinyl.pin_feed = pin_feed;
            if pin_feed && vinyl.edge_margin_mm <= 0.0 {
                vinyl.edge_margin_mm = 12.7;
            }
        }
        if vinyl.pin_feed && ui.small_button("1/2 in each side").clicked() {
            vinyl.edge_margin_mm = 12.7;
        }
    });

    egui::Grid::new("cutbear_vinyl_stock")
        .num_columns(2)
        .spacing([6.0, 3.0])
        .show(ui, |ui| {
            ui.label("Full width");
            if dimension_drag(
                ui,
                &mut vinyl.full_width_mm,
                1.0..=MAX_VINYL_WIDTH_MM,
                1.0,
                units,
            )
            .changed()
            {
                changed = true;
            }
            ui.end_row();

            if vinyl.pin_feed {
                ui.label("Pin margin each side");
                if dimension_drag(ui, &mut vinyl.edge_margin_mm, 0.0..=50.0, 0.5, units).changed() {
                    changed = true;
                }
                ui.end_row();
            }
        });

    if vinyl.pin_feed {
        ui.label(
            RichText::new(format!(
                "Usable width {}, with {} kept for the pins on each side.",
                format_dimension(vinyl.usable_width_mm(), units),
                format_dimension(vinyl.edge_margin_mm, units)
            ))
            .small()
            .color(muted(ui)),
        );
    }

    if vinyl != state.vinyl {
        state.set_vinyl(vinyl);
        changed = true;
    }
    changed
}

fn show_production(ui: &mut egui::Ui, state: &mut CutBearState) -> bool {
    let mut changed = false;
    let selected_name = material(&state.material_id).map_or("Custom", |preset| preset.name);
    let mut selected = state.material_id.clone();
    ui.horizontal(|ui| {
        ui.label("Material");
        egui::ComboBox::from_id_salt("cutbear_material")
            .width(210.0)
            .selected_text(selected_name)
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut selected, String::new(), "Custom");
                for preset in MATERIAL_PRESETS {
                    ui.selectable_value(&mut selected, preset.id.to_string(), preset.name);
                }
            });
    });
    if selected != state.material_id {
        if let Some(preset) = material(&selected) {
            state.apply_material(preset);
        } else {
            state.material_id.clear();
        }
        changed = true;
    }
    if let Some(preset) = material(&state.material_id) {
        ui.label(RichText::new(preset.note).small().color(muted(ui)));
    }
    changed |= show_vinyl_stock(ui, state);

    let units = state.units;
    egui::Grid::new("cutbear_production")
        .num_columns(2)
        .spacing([6.0, 3.0])
        .show(ui, |ui| {
            ui.label("Passes");
            changed |= ui
                .add(
                    egui::DragValue::new(&mut state.production.passes)
                        .range(1..=10)
                        .speed(1.0),
                )
                .changed();
            ui.end_row();

            ui.label("Blade offset").on_hover_text(
                "Compensates for the pivot-to-tip distance between the blade holder and its tip",
            );
            changed |= dimension_drag(
                ui,
                &mut state.production.blade_offset_mm,
                0.0..=2.0,
                0.01,
                units,
            )
            .changed();
            ui.end_row();

            ui.label("Overcut").on_hover_text(
                "Extends each closed path past its start so the slug drops out cleanly",
            );
            changed |= dimension_drag(ui, &mut state.production.overcut_mm, 0.0..=5.0, 0.01, units)
                .changed();
            ui.end_row();
        });

    changed |= ui
        .checkbox(&mut state.production.optimize_order, "Inside-out cut order")
        .on_hover_text(
            "Cut small and contained details before outer borders and start each path nearby",
        )
        .changed();
    changed |= ui
        .checkbox(&mut state.production.weld_paths, "Weld overlapping paths")
        .on_hover_text(
            "Merge overlapping closed paths into one contour so script lettering cuts once; review the preview before sending",
        )
        .changed();
    changed |= ui
        .checkbox(&mut state.production.weed_box, "Weeding box")
        .changed();
    changed |= ui
        .checkbox(
            &mut state.production.weed_split_horizontal,
            "Horizontal weed split",
        )
        .changed();
    changed |= ui
        .checkbox(
            &mut state.production.weed_split_vertical,
            "Vertical weed split",
        )
        .changed();
    changed |= ui
        .checkbox(&mut state.production.weed_sections, "Easy-weed sections")
        .on_hover_text(
            "Cut a split line through every empty band, so a large waste web lifts in smaller pieces instead of one sheet-sized piece; lines never cross the artwork",
        )
        .changed();
    if state.production.weed_box
        || state.production.weed_split_horizontal
        || state.production.weed_split_vertical
        || state.production.weed_sections
    {
        ui.horizontal(|ui| {
            ui.label("Weed margin");
            changed |= dimension_drag(
                ui,
                &mut state.production.weed_margin_mm,
                0.0..=50.0,
                1.0,
                units,
            )
            .changed();
        });
    }

    ui.collapsing("Cleanup", |ui| {
        changed |= ui
            .checkbox(
                &mut state.production.cleanup.remove_degenerate,
                "Remove zero-length paths",
            )
            .changed();
        changed |= ui
            .checkbox(
                &mut state.production.cleanup.remove_duplicate_paths,
                "Remove duplicate paths",
            )
            .changed();
        changed |= ui
            .checkbox(
                &mut state.production.cleanup.remove_duplicate_points,
                "Remove duplicate points",
            )
            .changed();
        ui.horizontal(|ui| {
            ui.label("Simplify");
            changed |= dimension_drag(
                ui,
                &mut state.production.cleanup.simplify_tolerance_mm,
                0.0..=2.0,
                0.01,
                units,
            )
            .on_hover_text(
                "Zero keeps every flattened point; a small value removes redundant nodes",
            )
            .changed();
        });
    });

    if changed {
        state.production.sanitize();
    }
    changed
}

fn show_preflight_body(ui: &mut egui::Ui, state: &CutBearState) {
    let Some(report) = &state.preflight else {
        ui.label(
            RichText::new("No prepared job to inspect.")
                .small()
                .color(muted(ui)),
        );
        return;
    };
    ui.label(
        RichText::new(format!(
            "{} path(s), {} open, {} closed, {} pass(es), {:.0} s at {}",
            report.path_count,
            report.open_paths,
            report.closed_paths,
            report.passes,
            report.estimated_seconds(),
            state.units.format_speed(f32::from(report.speed_mm_s))
        ))
        .small()
        .color(muted(ui)),
    );
    if report.issues.is_empty() {
        ui.label(
            RichText::new("No preflight findings. Check the preview before sending.")
                .small()
                .color(Color32::from_rgb(130, 205, 135)),
        );
        return;
    }
    // Open-path notes are informational: an open path cuts as a line. Keep them
    // available but behind a count so the warnings that need a decision lead.
    let (notes, findings): (Vec<_>, Vec<_>) = report
        .issues
        .iter()
        .partition(|issue| issue.severity == Severity::Info);
    if findings.is_empty() {
        ui.label(
            RichText::new("No warnings to fix; the notes below are informational.")
                .small()
                .color(Color32::from_rgb(130, 205, 135)),
        );
    }
    for issue in findings.iter().take(8) {
        let color = match issue.severity {
            Severity::Error => Color32::from_rgb(225, 120, 120),
            Severity::Warning => Color32::from_rgb(225, 160, 80),
            Severity::Info => muted(ui),
        };
        ui.label(RichText::new(&issue.message).small().color(color));
    }
    if findings.len() > 8 {
        ui.label(
            RichText::new(format!("...and {} more warning(s)", findings.len() - 8))
                .small()
                .color(muted(ui)),
        );
    }
    if notes.is_empty() {
        return;
    }
    let all_open = notes.len() == report.open_paths;
    let label = if all_open {
        format!("{} open-path note(s) — lines, not errors", notes.len())
    } else {
        format!("{} informational note(s)", notes.len())
    };
    egui::CollapsingHeader::new(RichText::new(label).small().color(muted(ui)))
        .id_salt("cutbear_preflight_open_notes")
        .default_open(false)
        .show(ui, |ui| {
            for issue in &notes {
                ui.label(RichText::new(&issue.message).small().color(muted(ui)));
            }
        });
}

/// Save, load, and delete named CutBear repeat jobs. Returns whether a job was
/// loaded, which requires a preview rebuild.
fn show_saved_jobs(ui: &mut egui::Ui, state: &mut CutBearState) -> bool {
    let mut loaded = false;
    ui.horizontal(|ui| {
        ui.add(
            egui::TextEdit::singleline(&mut state.job_name)
                .hint_text("Job name")
                .desired_width(150.0),
        );
        let can_save = !state.job_name.trim().is_empty();
        if ui
            .add_enabled(can_save, egui::Button::new("Save layout"))
            .on_hover_text("Save the current layout, vinyl size, machine, force, and speed for the next launch")
            .clicked()
        {
            state.save_current_job();
        }
    });
    if state.saved_jobs.is_empty() {
        ui.label(
            RichText::new(
                "Save a layout to reuse it for repeat cuts; saved layouts are kept between launches.",
            )
            .small()
            .color(muted(ui)),
        );
        return false;
    }

    let selected_name = state
        .selected_saved_job
        .and_then(|index| state.saved_jobs.get(index))
        .map(|job| job.name.clone())
        .unwrap_or_else(|| "Select saved job".to_string());
    let mut selected = state.selected_saved_job;
    ui.horizontal(|ui| {
        egui::ComboBox::from_id_salt("cutbear_saved_jobs")
            .width(150.0)
            .selected_text(selected_name)
            .show_ui(ui, |ui| {
                for (index, job) in state.saved_jobs.iter().enumerate() {
                    if ui
                        .selectable_label(state.selected_saved_job == Some(index), &job.name)
                        .clicked()
                    {
                        selected = Some(index);
                    }
                }
            });
        if ui
            .add_enabled(selected.is_some(), egui::Button::new("Load"))
            .clicked()
            && let Some(index) = selected
        {
            loaded = state.apply_saved_job(index);
        }
        if ui
            .add_enabled(selected.is_some(), egui::Button::new("Delete"))
            .clicked()
            && let Some(index) = selected
        {
            state.delete_saved_job(index);
            selected = state.selected_saved_job;
        }
    });
    state.selected_saved_job = selected;
    loaded
}

/// Names a stock after its width and feed, the default in the save dialog.
fn default_vinyl_name(vinyl: VinylStock, units: CutUnits) -> String {
    format!(
        "{} {}",
        format_dimension(vinyl.full_width_mm, units),
        if vinyl.pin_feed { "pin feed" } else { "roll" }
    )
}

fn show_placement(ui: &mut egui::Ui, doc: &CanvasDoc, state: &mut CutBearState) -> bool {
    let mut changed = false;
    let profile = state.profile();
    let units = state.units;
    ui.horizontal_wrapped(|ui| {
        ui.label("Units");
        ui.selectable_value(&mut state.units, CutUnits::Millimeters, "mm");
        ui.selectable_value(&mut state.units, CutUnits::Inches, "in");
    });

    let previous_roll = state.roll;
    let mut length_mm = state.roll.total_mm();
    let mut length_changed = false;
    egui::Grid::new("cutbear_vinyl")
        .num_columns(2)
        .spacing([6.0, 3.0])
        .show(ui, |ui| {
            ui.label("Vinyl length");
            length_changed =
                dimension_drag(ui, &mut length_mm, 1.0..=MAX_VINYL_LENGTH_MM, 10.0, units)
                    .changed();
            ui.end_row();

            ui.label("Roll remaining");
            ui.horizontal(|ui| {
                if dimension_drag(
                    ui,
                    &mut state.roll.remaining_mm,
                    0.0..=MAX_VINYL_LENGTH_MM,
                    10.0,
                    units,
                )
                .changed()
                {
                    changed = true;
                }
                if ui
                    .small_button("New roll")
                    .on_hover_text(
                        "Clears the used length and refills this roll's loaded length. The remaining vinyl is discarded.",
                    )
                    .clicked()
                    && state.load_new_roll()
                {
                    changed = true;
                }
            });
            ui.end_row();
        });
    if length_changed {
        let _ = state.roll.set_length_mm(length_mm);
    }
    if state.roll != previous_roll {
        state.clamp_layout_to_profile();
        changed = true;
    }
    if state.vinyl.pin_feed {
        ui.label(
            RichText::new(format!(
                "Usable width {}, with {} reserved for the pins on each side.",
                format_dimension(state.vinyl.usable_width_mm(), units),
                format_dimension(state.vinyl.edge_margin_mm, units)
            ))
            .small()
            .color(muted(ui)),
        );
    }
    let max_cut_width = profile.max_media_width_mm.min(state.roll.width_mm).max(1.0);
    let max_cut_length = profile
        .max_media_length_mm
        .min(state.roll.remaining_mm)
        .max(0.0);
    if max_cut_length < 1.0 {
        ui.label(
            RichText::new("No vinyl remains on the roll; load a new roll to cut.")
                .small()
                .color(Color32::from_rgb(225, 120, 120)),
        );
    } else {
        let percent = state.roll.utilization_percent();
        ui.label(
            RichText::new(format!(
                "Roll use: {} used, {} left ({percent:.0}%)",
                format_dimension(state.roll.used_mm, units),
                format_dimension(state.roll.remaining_mm, units)
            ))
            .small()
            .color(muted(ui)),
        );
    }
    let several_colours = color_groups(doc, &state.layer_roles).len() > 1;
    ui.label(
        RichText::new(format!(
            "{} {}",
            if several_colours {
                "Whole-job cut area"
            } else {
                "Cut area"
            },
            units.format_pair(state.layout.media_width_mm, state.layout.media_height_mm)
        ))
        .small()
        .color(muted(ui)),
    );
    // A colour preview carries the piece of vinyl that colour job will use,
    // which is smaller than the whole job's sheet whenever its artwork is.
    if let Some((width_mm, height_mm)) = state
        .color_preview
        .filter(|_| several_colours)
        .and_then(|color| state.color_sheet_size(color))
    {
        ui.label(
            RichText::new(format!(
                "Colour sheet {} fitted to this colour's artwork",
                units.format_pair(width_mm, height_mm)
            ))
            .small()
            .color(accent(ui)),
        );
    }
    if state.roll.width_mm > profile.max_media_width_mm + 0.05 {
        ui.label(
            RichText::new(format!(
                "The cutter can cut up to {} across; the outer vinyl margin is not used.",
                format_dimension(profile.max_media_width_mm, units)
            ))
            .small()
            .color(Color32::from_rgb(225, 160, 80)),
        );
    }
    let previous_width_mm = state.layout.media_width_mm;
    let previous_length_mm = state.layout.media_height_mm;
    let (native_width_mm, native_height_mm) = document_size_mm(doc);
    let max_cut_length = max_cut_length.max(1.0);
    let mut width_changed = false;
    let mut length_changed = false;
    egui::Grid::new("cutbear_placement")
        .num_columns(2)
        .spacing([6.0, 3.0])
        .show(ui, |ui| {
            ui.label("Artwork width");
            let mut art_width_mm = native_width_mm * state.layout.scale_x();
            if sized_dimension_drag(
                ui,
                &mut art_width_mm,
                1.0..=10_000.0,
                1.0,
                units,
                native_width_mm,
            )
            .on_hover_text(
                "The artwork's width: type 4in, 100mm, or a percentage. The height follows to keep its proportions",
            )
            .changed()
            {
                changed |= apply_artwork_width(state, native_width_mm, native_height_mm, art_width_mm);
            }
            ui.end_row();

            ui.label("Artwork height");
            let mut art_height_mm = native_height_mm * state.layout.scale_y();
            if sized_dimension_drag(
                ui,
                &mut art_height_mm,
                1.0..=10_000.0,
                1.0,
                units,
                native_height_mm,
            )
            .on_hover_text("The artwork's height; the width follows to keep its proportions")
            .changed()
            {
                changed |=
                    apply_artwork_height(state, native_width_mm, native_height_mm, art_height_mm);
            }
            ui.end_row();

            ui.label("Artwork ratio");
            let mut locked = state.lock_artwork_ratio;
            if ui
                .checkbox(&mut locked, "Lock ratio")
                .on_hover_text(
                    "Keep the artwork's width and height proportional; untick to size them on their own",
                )
                .changed()
            {
                set_artwork_ratio_lock(state, locked);
                changed = true;
            }
            ui.end_row();

            ui.label("Cut area width");
            width_changed = sized_dimension_drag(
                ui,
                &mut state.layout.media_width_mm,
                1.0..=max_cut_width,
                1.0,
                units,
                native_width_mm,
            )
            .changed();
            changed |= width_changed;
            if width_changed {
                state.fit_cut_area_to_job = false;
            }
            ui.end_row();

            ui.label("Cut area length");
            length_changed = sized_dimension_drag(
                ui,
                &mut state.layout.media_height_mm,
                1.0..=max_cut_length,
                10.0,
                units,
                native_height_mm,
            )
            .changed();
            changed |= length_changed;
            if length_changed {
                state.fit_cut_area_to_job = false;
            }
            ui.end_row();

            ui.label("Origin X");
            if dimension_drag(
                ui,
                &mut state.layout.origin_x_mm,
                0.0..=max_cut_width,
                1.0,
                units,
            )
            .changed()
            {
                changed = true;
            }
            ui.end_row();

            ui.label("Origin Y");
            if dimension_drag(
                ui,
                &mut state.layout.origin_y_mm,
                0.0..=max_cut_length,
                1.0,
                units,
            )
            .changed()
            {
                changed = true;
            }
            ui.end_row();

            ui.label("Scale %");
            let parser_units = units;
            if ui
                .add(
                    egui::DragValue::new(&mut state.layout.scale_percent)
                        .range(1.0..=1_000.0)
                        .speed(1.0)
                        .update_while_editing(false)
                        .custom_parser(move |text| {
                            parse_scale_entry(text, parser_units, native_width_mm).map(f64::from)
                        })
                        .suffix(" %"),
                )
                .on_hover_text(
                    "Type a percentage, or a width such as 4in or 100mm to scale the artwork to it",
                )
                .changed()
            {
                state.layout.scale_y_percent = 0.0;
                changed = true;
            }
            ui.end_row();

            ui.label("Copies across");
            if ui
                .add(
                    egui::DragValue::new(&mut state.layout.copies_x)
                        .range(1..=20)
                        .speed(1.0)
                        .update_while_editing(false),
                )
                .changed()
            {
                changed = true;
            }
            ui.end_row();

            ui.label("Copies along length");
            if ui
                .add(
                    egui::DragValue::new(&mut state.layout.copies_y)
                        .range(1..=20)
                        .speed(1.0)
                        .update_while_editing(false),
                )
                .changed()
            {
                changed = true;
            }
            ui.end_row();

            ui.label("Copy gap");
            if dimension_drag(ui, &mut state.layout.gap_mm, 0.0..=100.0, 0.5, units).changed() {
                changed = true;
            }
            ui.end_row();

            ui.label("Nesting");
            if ui
                .checkbox(&mut state.layout.nest_copies, "True-shape copies")
                .changed()
            {
                changed = true;
            }
            ui.end_row();

            ui.label("Sheet overlap");
            if dimension_drag(
                ui,
                &mut state.layout.tile_overlap_mm,
                0.0..=100.0,
                0.5,
                units,
            )
            .changed()
            {
                changed = true;
            }
            ui.end_row();
        });
    if state.lock_cut_ratio {
        if width_changed && !length_changed {
            let (width, length) = linked_cut_size(
                state.layout.media_width_mm,
                state.layout.media_height_mm,
                previous_width_mm,
                previous_length_mm,
                LinkedDimension::Width,
                max_cut_width,
                max_cut_length,
            );
            state.layout.media_width_mm = width;
            state.layout.media_height_mm = length;
        } else if length_changed && !width_changed {
            let (width, length) = linked_cut_size(
                state.layout.media_width_mm,
                state.layout.media_height_mm,
                previous_width_mm,
                previous_length_mm,
                LinkedDimension::Length,
                max_cut_width,
                max_cut_length,
            );
            state.layout.media_width_mm = width;
            state.layout.media_height_mm = length;
        }
    }
    if ui
        .checkbox(
            &mut state.fit_cut_area_to_job,
            "Cut area follows the artwork",
        )
        .on_hover_text(
            "Size the cut area to the artwork, every copy, the gaps and the origin margins, so a bigger artwork or another copy widens the sheet. Typing a cut area size turns this off.",
        )
        .changed()
    {
        changed = true;
    }
    if color_groups(doc, &state.layer_roles).len() > 1 {
        note(
            ui,
            "This area sizes the whole job's sheet; each colour job is fitted to its own artwork.",
        );
    }
    ui.checkbox(&mut state.lock_cut_ratio, "Lock cut area ratio")
        .on_hover_text(
            "Keep the cut area's length proportional when its width is sized by hand, and the reverse",
        );
    if ui
        .checkbox(
            &mut state.layout.tile_oversized,
            "Tile artwork larger than the sheet",
        )
        .changed()
    {
        changed = true;
    }
    if ui
        .checkbox(
            &mut state.layout.registration_marks,
            "Registration crosses on tiled sheets",
        )
        .changed()
    {
        changed = true;
    }
    if ui
        .checkbox(&mut state.layout.mirror_horizontal, "Mirror horizontally")
        .changed()
    {
        changed = true;
    }
    ui.horizontal_wrapped(|ui| {
        if ui
            .button("Fit artwork to sheet")
            .on_hover_text("Scale the artwork down so it fills the cut area")
            .clicked()
        {
            state.fit_to_media(doc);
            changed = true;
        }
        if ui
            .button("Actual size")
            .on_hover_text("Set the cut back to 100 percent")
            .clicked()
        {
            state.layout.scale_percent = 100.0;
            state.layout.scale_y_percent = 0.0;
            changed = true;
        }
    });
    if state.layout.copies_x > 1 || state.layout.copies_y > 1 {
        if ui.small_button("Single copy").clicked() {
            state.layout.copies_x = 1;
            state.layout.copies_y = 1;
            changed = true;
        }
        ui.label(
            RichText::new("Copies repeat the whole cut job across the sheet.")
                .small()
                .color(muted(ui)),
        );
    }
    if state.preview.is_none()
        && state
            .preview_error
            .as_deref()
            .is_some_and(|error| error.contains("does not fit"))
    {
        ui.label(
            RichText::new(
                "Cut does not fit this sheet: check the origin, use Fit artwork to sheet, or enable tiling for oversized artwork.",
            )
            .small()
            .color(Color32::from_rgb(225, 160, 80)),
        );
    }
    if changed && state.fit_cut_area_to_job {
        fit_cut_area_to_job(doc, state);
    }
    changed
}

/// Which side of a locked width/length pair the operator changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LinkedDimension {
    Width,
    Length,
}

/// Rescales the linked dimension so a locked cut width/length pair keeps the
/// ratio it had before the edit. Returns `(width_mm, length_mm)`.
fn linked_cut_size(
    width_mm: f32,
    length_mm: f32,
    previous_width_mm: f32,
    previous_length_mm: f32,
    changed: LinkedDimension,
    max_width_mm: f32,
    max_length_mm: f32,
) -> (f32, f32) {
    if previous_width_mm <= 0.0 || previous_length_mm <= 0.0 {
        return (width_mm, length_mm);
    }
    let round_tenth = |value: f32| (value * 10.0).round() / 10.0;
    match changed {
        LinkedDimension::Width => (
            width_mm,
            round_tenth(
                (width_mm * previous_length_mm / previous_width_mm).clamp(1.0, max_length_mm),
            ),
        ),
        LinkedDimension::Length => (
            round_tenth(
                (length_mm * previous_width_mm / previous_length_mm).clamp(1.0, max_width_mm),
            ),
            length_mm,
        ),
    }
}

fn show_media_layout(ui: &mut egui::Ui, doc: &CanvasDoc, state: &mut CutBearState) {
    let sheet_count = state
        .tiling
        .as_ref()
        .map_or(0, |tiling| tiling.sheets.len());
    let mut selected = state.sheet_index.min(sheet_count.saturating_sub(1));
    if sheet_count > 1 {
        ui.horizontal_wrapped(|ui| {
            if ui.small_button("Previous sheet").clicked() {
                selected = selected.saturating_sub(1);
            }
            ui.label(format!("Sheet {} of {}", selected + 1, sheet_count));
            if ui.small_button("Next sheet").clicked() {
                selected = (selected + 1).min(sheet_count - 1);
            }
        });
        paging_note_widget(ui, doc, state);
    }
    if selected != state.sheet_index {
        state.reset_simulation();
        state.sheet_index = selected;
    }

    let tiled = state.tiling.as_ref();
    let selected_sheet = tiled.and_then(|tiling| tiling.sheets.get(selected));
    // A colour preview shows that colour's own piece of vinyl, so the sheet is
    // the previewed layout rather than the whole job's.
    let area = state.preview_layout();
    let sheet_width = selected_sheet
        .map_or(area.media_width_mm, |sheet| sheet.width_mm)
        .max(1.0);
    let sheet_height = selected_sheet
        .map_or(area.media_height_mm, |sheet| sheet.height_mm)
        .max(1.0);
    let max_width = ui.available_width().clamp(120.0, 230.0);
    let max_height = 170.0;
    let scale = (max_width / sheet_width).min(max_height / sheet_height);
    let width = sheet_width * scale;
    let height = sheet_height * scale;
    let (rect, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 2.0, Color32::from_rgb(215, 214, 208));
    painter.rect_stroke(
        rect,
        2.0,
        Stroke::new(1.0, Color32::from_rgb(80, 80, 76)),
        egui::StrokeKind::Inside,
    );

    let map = |point: &Point| {
        egui::pos2(
            rect.min.x + (point.x / sheet_width) * rect.width(),
            rect.max.y - (point.y / sheet_height) * rect.height(),
        )
    };
    let paths = selected_sheet
        .map(|sheet| sheet.job.polylines.as_slice())
        .or_else(|| {
            state
                .preview
                .as_ref()
                .map(|plan| plan.job.polylines.as_slice())
        });
    if let Some(polylines) = paths {
        let stroke = Stroke::new(1.2, Color32::from_rgb(30, 30, 28));
        for polyline in polylines {
            // Sample long paths down to a few dozen points instead of stopping
            // at a total budget: a 25-copy sheet used to hit the old cap partway
            // through and show only the first row.
            let points = layout_points(polyline);
            if points.len() < 2 {
                continue;
            }
            let step = points.len().div_ceil(96);
            let mut screen: Vec<egui::Pos2> = points.iter().step_by(step).map(map).collect();
            let last = map(&points[points.len() - 1]);
            if screen.last().copied() != Some(last) {
                screen.push(last);
            }
            painter.add(egui::Shape::line(screen, stroke));
        }
    } else {
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            "No cut preview",
            egui::FontId::proportional(11.0),
            Color32::from_rgb(80, 80, 76),
        );
    }

    // Lower-left media origin, the point the cutter treats as zero.
    painter.circle_filled(
        rect.left_bottom() + vec2(5.0, -5.0),
        2.5,
        Color32::from_rgb(25, 90, 150),
    );
    painter.text(
        rect.left_bottom() + vec2(9.0, -7.0),
        egui::Align2::LEFT_BOTTOM,
        "origin",
        egui::FontId::proportional(9.0),
        Color32::from_rgb(25, 90, 150),
    );

    ui.label(
        RichText::new(format!(
            "Sheet {}",
            state.units.format_pair(sheet_width, sheet_height)
        ))
        .small()
        .color(muted(ui)),
    );
    ui.label(
        RichText::new("Origin is lower-left; length grows up the sheet.")
            .small()
            .color(muted(ui)),
    );
    if let Some(tiling) = tiled {
        ui.label(
            RichText::new(format!(
                "Tiled layout: {} x {} grid, {} sheet(s), {} overlap",
                tiling.columns,
                tiling.rows,
                tiling.sheets.len(),
                format_dimension(tiling.overlap_mm, state.units)
            ))
            .small()
            .color(muted(ui)),
        );
        if let Some(sheet) = selected_sheet {
            ui.label(
                RichText::new(format!(
                    "Sheet {} of {} (column {}, row {})",
                    sheet.index,
                    tiling.sheets.len(),
                    sheet.column,
                    sheet.row
                ))
                .small()
                .color(text(ui)),
            );
            ui.label(
                RichText::new(format!(
                    "{} artwork, {} path(s), {} travel",
                    state
                        .units
                        .format_pair(tiling.artwork_width_mm, tiling.artwork_height_mm),
                    sheet.path_count,
                    format_dimension(sheet.cut_length_mm, state.units)
                ))
                .small()
                .color(muted(ui)),
            );
        }
        ui.label(
            RichText::new("Registration crosses are inset from the four sheet corners.")
                .small()
                .color(muted(ui)),
        );
        ui.label(
            RichText::new("Canvas shows the full artwork; this preview shows the selected sheet.")
                .small()
                .color(muted(ui)),
        );
    } else if let Some(plan) = &state.preview {
        ui.label(
            RichText::new(format!(
                "Layout {}, {} path(s)",
                state.units.format_pair(plan.width_mm, plan.height_mm),
                plan.path_count
            ))
            .small()
            .color(muted(ui)),
        );
        if plan.width_mm > sheet_width || plan.height_mm > sheet_height {
            ui.label(
                RichText::new(
                    "Layout is larger than the sheet; use Fit artwork to sheet or fewer copies.",
                )
                .small()
                .color(Color32::from_rgb(225, 160, 80)),
            );
        }
    }
}

/// A small, to-scale picture of the job, so the Send panel shows what the
/// machine is about to cut without leaving it.
///
/// The view follows the artwork rather than the whole vinyl: a small design on
/// a long roll would otherwise be a speck. The blade marker follows the cut
/// simulation slider, and the optional cut-order marks match the canvas.
fn show_layout(ui: &mut egui::Ui, doc: &CanvasDoc, state: &CutBearState) {
    let paths: &[Polyline] = if let Some(sheet) = state
        .tiling
        .as_ref()
        .and_then(|tiling| tiling.sheets.get(state.sheet_index))
    {
        sheet.job.polylines.as_slice()
    } else if let Some(plan) = state.preview.as_ref() {
        plan.job.polylines.as_slice()
    } else {
        return;
    };
    let Some(bounds) = preview_bounds(paths) else {
        return;
    };

    section(
        ui,
        &colour_section("Layout", active_colour_caption(doc, state).as_deref()),
    );
    let height = 148.0;
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    ui.painter()
        .rect_filled(rect, CornerRadius::same(3), well_bg(ui));

    let view_width = (bounds[2] - bounds[0]).max(1.0);
    let view_height = (bounds[3] - bounds[1]).max(1.0);
    let inner = rect.shrink(10.0);
    let scale = (inner.width() / view_width).min(inner.height() / view_height);
    let sheet = egui::Rect::from_center_size(
        inner.center(),
        vec2(view_width * scale, view_height * scale),
    );
    let project = |point: &Point| {
        egui::pos2(
            sheet.min.x + sheet.width() * ((point.x - bounds[0]) / view_width),
            sheet.max.y - sheet.height() * ((point.y - bounds[1]) / view_height),
        )
    };

    let painter = ui.painter_at(rect);
    let stroke = Stroke::new(1.2, text(ui));
    for polyline in paths {
        let points: Vec<egui::Pos2> = layout_points(polyline).iter().map(project).collect();
        if points.len() >= 2 {
            painter.add(egui::Shape::line(points, stroke));
        }
    }

    if state.show_cut_order {
        let travel = Stroke::new(1.0, Color32::from_rgb(90, 160, 225));
        let badge = Color32::from_rgb(70, 140, 210);
        let mut previous_end = None;
        for (index, polyline) in paths.iter().enumerate() {
            let Some(first) = polyline.points.first() else {
                continue;
            };
            let start = project(first);
            if let Some(previous) = previous_end {
                painter.line_segment([previous, start], travel);
            }
            previous_end = if polyline.closed {
                Some(start)
            } else {
                polyline.points.last().map(project)
            };
            if index < 200 {
                painter.circle_filled(start, 6.0, badge);
                painter.text(
                    start,
                    egui::Align2::CENTER_CENTER,
                    (index + 1).to_string(),
                    egui::FontId::proportional(9.0),
                    Color32::WHITE,
                );
            }
        }
    }

    if (state.simulating || state.simulation_mm > 0.0)
        && let Some(head) = point_along(paths, state.simulation_mm)
    {
        painter.circle_filled(project(&head), 4.0, accent(ui));
    }

    ui.add_space(2.0);
    ui.label(
        RichText::new(format!(
            "{} of artwork, drawn to scale.",
            state.units.format_pair(view_width, view_height)
        ))
        .small()
        .color(muted(ui)),
    );
}

/// Smallest rectangle around every point, as `[min_x, min_y, max_x, max_y]`.
fn preview_bounds(polylines: &[Polyline]) -> Option<[f32; 4]> {
    let mut bounds: Option<[f32; 4]> = None;
    for point in polylines.iter().flat_map(|polyline| &polyline.points) {
        bounds = Some(match bounds {
            Some([min_x, min_y, max_x, max_y]) => [
                min_x.min(point.x),
                min_y.min(point.y),
                max_x.max(point.x),
                max_y.max(point.y),
            ],
            None => [point.x, point.y, point.x, point.y],
        });
    }
    bounds
}

/// The vertices to draw, with the closing edge included for a closed loop.
fn layout_points(polyline: &Polyline) -> Vec<Point> {
    let mut points = polyline.points.clone();
    if polyline.closed && points.len() > 1 && points.first() != points.last() {
        points.push(points[0]);
    }
    points
}

/// The point reached after `distance_mm` of cutting along `paths`.
fn point_along(paths: &[Polyline], distance_mm: f32) -> Option<Point> {
    let mut remaining = distance_mm.max(0.0);
    for polyline in paths {
        for pair in layout_points(polyline).windows(2) {
            let (from, to) = (pair[0], pair[1]);
            let length = (to.x - from.x).hypot(to.y - from.y);
            if remaining <= length {
                let t = if length > 0.0 {
                    remaining / length
                } else {
                    0.0
                };
                return Some(Point::new(
                    from.x + (to.x - from.x) * t,
                    from.y + (to.y - from.y) * t,
                ));
            }
            remaining -= length;
        }
    }
    None
}

fn show_simulation(ui: &mut egui::Ui, doc: &CanvasDoc, state: &mut CutBearState) {
    let total = state.simulation_total_mm();
    if total <= 0.0 {
        return;
    }

    ui.add_space(4.0);
    section(
        ui,
        &colour_section(
            "Cut simulation",
            active_colour_caption(doc, state).as_deref(),
        ),
    );
    let total_seconds = state.simulation_total_seconds();
    ui.horizontal_wrapped(|ui| {
        let label = if state.simulating {
            "Pause"
        } else if state.simulation_mm >= total {
            "Replay"
        } else {
            "Simulate"
        };
        if ui.button(label).clicked() {
            if state.simulation_mm >= total {
                state.simulation_mm = 0.0;
            }
            state.simulating = !state.simulating;
        }
        if ui.small_button("Reset").clicked() {
            state.reset_simulation();
        }
        let elapsed = total_seconds * state.simulation_mm / total;
        ui.label(
            RichText::new(format!("{elapsed:.0} / {total_seconds:.0} s"))
                .small()
                .color(muted(ui)),
        );
    });
    let slider = egui::Slider::new(&mut state.simulation_mm, 0.0..=total)
        .show_value(false)
        .text("Cutter position");
    if ui.add(slider).changed() {
        state.simulation_mm = state.simulation_mm.clamp(0.0, total);
    }
    ui.checkbox(
        &mut state.show_cut_order,
        "Show cut order, start points, and travel moves",
    );
}

/// Builds the request the Send button makes, so the button and the keyboard
/// shortcut cannot drift apart.
fn send_request(
    state: &mut CutBearState,
    doc: &CanvasDoc,
    port: Option<PathBuf>,
    send_path: SendPath,
) -> Option<CutBearAction> {
    let port = port?;
    state.refresh_preview(doc);
    if state.tiling.is_some() {
        return state
            .selected_job()
            .cloned()
            .map(|job| CutBearAction::Send {
                port,
                profile: state.profile(),
                job,
            });
    }
    if send_path == SendPath::ToolQueue {
        return match state.start_flow_batch(doc) {
            Ok(Some(job)) => Some(CutBearAction::Resume {
                port,
                profile: state.profile(),
                job,
                completed_paths: 0,
            }),
            Ok(None) => None,
            Err(error) => {
                state.preview_error = Some(state.describe_error(&error));
                None
            }
        };
    }
    let layout = state.layout;
    match state.build_flow_for_layout(doc, layout) {
        Ok(flow) => {
            let jobs = flow.jobs();
            if jobs.is_empty() {
                None
            } else {
                Some(CutBearAction::SendFlow {
                    port,
                    profile: state.profile(),
                    jobs,
                })
            }
        }
        Err(error) => {
            state.preview_error = Some(state.describe_error(&error));
            None
        }
    }
}

/// The Summary: the job's own size first, then the few numbers that describe
/// it, then the sheet at true proportions with its simulation.
fn show_job(ui: &mut egui::Ui, doc: &CanvasDoc, state: &mut CutBearState) {
    let units = state.units;
    if let Some(sheet) = state
        .tiling
        .as_ref()
        .and_then(|tiling| tiling.sheets.get(state.sheet_index))
    {
        let sheet_count = state
            .tiling
            .as_ref()
            .map_or(1, |tiling| tiling.sheets.len());
        ui.label(
            RichText::new(format!("Sheet {} of {}", sheet.index, sheet_count))
                .strong()
                .color(text(ui)),
        );
        ui.label(
            RichText::new(units.format_pair(sheet.width_mm, sheet.height_mm))
                .size(22.0)
                .strong()
                .color(text(ui)),
        )
        .on_hover_text("This sheet's media, at the vinyl");
        ui.label(
            RichText::new(format!(
                "{} path(s) · {} travel · est. {:.0} s at {}",
                sheet.path_count,
                format_dimension(sheet.cut_length_mm, units),
                sheet.estimated_seconds(),
                units.format_speed(f32::from(state.settings.speed_mm_s))
            ))
            .small()
            .color(muted(ui)),
        );
        if let Some(tiling) = state.tiling.as_ref() {
            ui.label(
                RichText::new(format!(
                    "Tiled from {} artwork, {} overlap",
                    units.format_pair(tiling.artwork_width_mm, tiling.artwork_height_mm),
                    format_dimension(tiling.overlap_mm, units)
                ))
                .small()
                .color(muted(ui)),
            );
        }
    } else if let Some(plan) = &state.preview {
        ui.label(
            RichText::new(units.format_pair(plan.width_mm, plan.height_mm))
                .size(22.0)
                .strong()
                .color(text(ui)),
        )
        .on_hover_text("One copy of this job, at the vinyl");
        ui.label(
            RichText::new(format!(
                "{} path(s) · {} layer(s) · {} travel · est. {:.0} s at {}",
                plan.path_count,
                plan.layer_count,
                format_dimension(plan.cut_length_mm, units),
                plan.estimated_seconds(),
                units.format_speed(f32::from(state.settings.speed_mm_s))
            ))
            .small()
            .color(muted(ui)),
        );
    } else if let Some(error) = &state.preview_error {
        ui.label(RichText::new(error).color(Color32::from_rgb(225, 120, 120)));
        if error.contains("does not fit") && ui.button("Fit layout to media").clicked() {
            state.fit_to_media(doc);
            state.refresh_preview(doc);
        }
    }

    let warnings: &[String] = state
        .tiling
        .as_ref()
        .map(|tiling| tiling.warnings.as_slice())
        .or_else(|| state.preview.as_ref().map(|plan| plan.warnings.as_slice()))
        .unwrap_or(&[]);
    if !warnings.is_empty() {
        ui.add_space(2.0);
        for warning in warnings.iter().take(4) {
            ui.label(
                RichText::new(warning)
                    .small()
                    .color(Color32::from_rgb(225, 160, 80)),
            );
        }
        if warnings.len() > 4 {
            ui.label(
                RichText::new(format!("…and {} more warning(s)", warnings.len() - 4))
                    .small()
                    .color(Color32::from_rgb(225, 160, 80)),
            );
        }
    }

    let copies = state.layout.copies_x * state.layout.copies_y;
    if copies > 1 {
        let mode = if state.layout.nest_copies {
            "true-shape nested copies"
        } else {
            "copies"
        };
        ui.label(
            RichText::new(format!(
                "{copies} {mode}, {} apart",
                format_dimension(state.layout.gap_mm, units)
            ))
            .small()
            .color(muted(ui)),
        );
    }

    show_layout(ui, doc, state);
    show_simulation(ui, doc, state);
}

/// Offers the next colour in its own dialog once a colour job finishes. The
/// operator has to change vinyl in between, so the next send is deliberate
/// rather than automatic; "Not now" leaves the queue's own button in place.
fn show_next_colour_prompt(
    ctx: &egui::Context,
    state: &mut CutBearState,
    action: &mut CutBearAction,
) {
    let prompt = {
        let Some(batch) = state.batch.as_ref() else {
            return;
        };
        let failed = batch
            .sheets
            .iter()
            .any(|sheet| sheet.status == BatchSheetStatus::Failed);
        if batch.kind != BatchKind::Colours || batch.cancelled || failed || state.is_running() {
            return;
        }
        let Some(next) = batch.next_pending() else {
            return;
        };
        if state.batch_prompt_hidden == Some(next) {
            return;
        }
        let Some(sheet) = batch.sheets.get(next) else {
            return;
        };
        let Some(port) = batch.port.clone() else {
            return;
        };
        (
            next,
            sheet.display_label(),
            batch.sent_count(),
            batch.sheets.len(),
            port,
            batch.profile,
        )
    };
    let (next, label, sent, total, port, profile) = prompt;

    let mut send = false;
    let mut later = false;
    egui::Modal::new(egui::Id::unique("cutbear_next_colour")).show(ctx, |ui| {
        ui.set_width(280.0);
        ui.heading(RichText::new("Next colour").color(text(ui)));
        ui.add_space(2.0);
        ui.label(
            RichText::new(format!("{sent} of {total} colours cut."))
                .small()
                .color(muted(ui)),
        );
        ui.label(
            RichText::new(format!(
                "Load the vinyl for {label}, then send it from the same origin."
            ))
            .color(text(ui)),
        );
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            send = ui
                .button("Send next")
                .on_hover_text("Send the next colour without changing any settings")
                .clicked();
            later = ui
                .button("Not now")
                .on_hover_text("Keep the colour queue open; send it from the queue when ready")
                .clicked();
        });
    });

    if later {
        state.batch_prompt_hidden = Some(next);
    }
    if send {
        state.batch_prompt_hidden = None;
        if let Some(job) = state.continue_batch() {
            *action = CutBearAction::Resume {
                port,
                profile,
                job,
                completed_paths: state.batch_resume_from(),
            };
        }
    }
}

fn show_ledger(ui: &mut egui::Ui, state: &CutBearState) {
    if state.ledger.is_empty() {
        return;
    }
    ui.add_space(4.0);
    egui::CollapsingHeader::new(format!("Recent jobs ({})", state.ledger.len()))
        .id_salt("cutbear_recent_jobs")
        .show(ui, |ui| {
            for entry in state.ledger.iter().take(8) {
                let color = match entry.status {
                    LedgerStatus::Finished => Color32::from_rgb(130, 205, 135),
                    LedgerStatus::Failed => Color32::from_rgb(225, 120, 120),
                    LedgerStatus::Cancelled => muted(ui),
                };
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(&entry.label).small().color(text(ui)));
                    ui.label(RichText::new(entry.status.label()).small().color(color));
                    ui.label(
                        RichText::new(format!(
                            "{} / {} paths",
                            entry.completed_paths, entry.total_paths
                        ))
                        .small()
                        .color(muted(ui)),
                    );
                });
                if let Some(message) = &entry.message {
                    ui.label(
                        RichText::new(message)
                            .small()
                            .color(Color32::from_rgb(225, 120, 120)),
                    );
                }
            }
            if state.ledger.len() > 8 {
                ui.label(
                    RichText::new(format!("...and {} more", state.ledger.len() - 8))
                        .small()
                        .color(muted(ui)),
                );
            }
        });
}

/// Small copy of the batch used while its widgets mutate the queue.
struct BatchSnapshot {
    kind: BatchKind,
    total: usize,
    sent: usize,
    cancelled: bool,
    finished: bool,
    profile: CutterProfile,
    port: Option<PathBuf>,
    next_pending: Option<usize>,
    first_failed: Option<usize>,
    rows: Vec<(String, BatchSheetStatus)>,
}

fn batch_status_color(status: BatchSheetStatus, ui: &egui::Ui) -> Color32 {
    match status {
        BatchSheetStatus::Sent => Color32::from_rgb(130, 205, 135),
        BatchSheetStatus::Failed => Color32::from_rgb(225, 120, 120),
        BatchSheetStatus::Sending => Color32::from_rgb(225, 160, 80),
        BatchSheetStatus::Pending | BatchSheetStatus::Cancelled => muted(ui),
    }
}

/// Operator-confirmed queue for tiled sheets: one sheet is sent at a time,
/// every following sheet waits for a click, and a failed sheet can be retried.
fn show_batch_body(ui: &mut egui::Ui, state: &mut CutBearState, action: &mut CutBearAction) {
    let snapshot = state.batch.as_ref().map(|batch| BatchSnapshot {
        kind: batch.kind,
        total: batch.sheets.len(),
        sent: batch.sent_count(),
        cancelled: batch.cancelled,
        finished: batch.is_finished(),
        profile: batch.profile,
        port: batch.port.clone(),
        next_pending: batch.next_pending(),
        first_failed: batch
            .sheets
            .iter()
            .position(|sheet| sheet.status == BatchSheetStatus::Failed),
        rows: batch
            .sheets
            .iter()
            .map(|sheet| (sheet.display_label(), sheet.status))
            .collect(),
    });

    let Some(batch) = snapshot else {
        let sheet_count = state
            .tiling
            .as_ref()
            .map_or(0, |tiling| tiling.sheets.len());
        if sheet_count < 2 {
            return;
        }
        let port = state.effective_port();
        if state.batch_confirm {
            ui.label(
                RichText::new(format!(
                    "Cut {sheet_count} jobs one at a time. Load new media or change the tool, then confirm before the next job is sent."
                ))
                .small()
                .color(muted(ui)),
            );
            ui.horizontal_wrapped(|ui| {
                let can_start = !state.is_running() && port.is_some();
                if ui
                    .add_enabled(
                        can_start,
                        egui::Button::new(format!("Start {sheet_count}-sheet batch")),
                    )
                    .clicked()
                    && let Some(job) = state.start_batch()
                    && let Some(port) = port.clone()
                {
                    *action = CutBearAction::Resume {
                        port,
                        profile: state.profile(),
                        job,
                        completed_paths: state.batch_resume_from(),
                    };
                }
                if ui.button("Cancel").clicked() {
                    state.batch_confirm = false;
                }
            });
        } else {
            ui.label(
                RichText::new(
                    "Send every tiled sheet from one list, confirming each sheet after loading media.",
                )
                .small()
                .color(muted(ui)),
            );
            if ui
                .add_enabled(
                    !state.is_running() && port.is_some(),
                    egui::Button::new("Send all sheets..."),
                )
                .clicked()
            {
                state.batch_confirm = true;
            }
        }
        return;
    };

    let count_text = match batch.kind {
        BatchKind::Colours => format!("{} of {} colours cut", batch.sent, batch.total),
        BatchKind::Sheets | BatchKind::ToolQueue => {
            format!("{} of {} jobs sent", batch.sent, batch.total)
        }
    };
    ui.label(RichText::new(count_text).color(text(ui)));
    if batch.cancelled {
        ui.label(
            RichText::new("Queue cancelled; no further jobs will be sent.")
                .small()
                .color(Color32::from_rgb(225, 120, 120)),
        );
    }

    egui::Grid::new("cutbear_batch_sheets")
        .num_columns(3)
        .spacing([8.0, 2.0])
        .show(ui, |ui| {
            for (position, (label, status)) in batch.rows.iter().enumerate() {
                ui.label(RichText::new(label).small().color(text(ui)));
                ui.label(
                    RichText::new(status.label())
                        .small()
                        .color(batch_status_color(*status, ui)),
                );
                if *status == BatchSheetStatus::Failed
                    && !batch.cancelled
                    && !state.is_running()
                    && let Some(port) = batch.port.clone()
                    && ui.small_button("Retry").clicked()
                    && let Some(job) = state.retry_batch_sheet(position)
                {
                    *action = CutBearAction::Resume {
                        port,
                        profile: batch.profile,
                        job,
                        completed_paths: state.batch_resume_from(),
                    };
                }
                ui.end_row();
            }
        });

    ui.add_space(4.0);
    if batch.cancelled {
        if ui.button("Close batch").clicked() {
            state.batch = None;
        }
        return;
    }

    ui.horizontal_wrapped(|ui| {
        let port = batch.port.clone();
        let can_send = !state.is_running() && port.is_some();
        if let Some(next) = batch.next_pending {
            let (label, hover) = match batch.kind {
                BatchKind::Colours => (
                    format!("Send colour {} of {}", next + 1, batch.total),
                    "Swap to this colour's vinyl, then send it from the same origin",
                ),
                BatchKind::ToolQueue => (
                    "Send outline".to_string(),
                    "Change the tool, then cut the outline from the same origin",
                ),
                BatchKind::Sheets => (
                    format!("Send job {} of {}", next + 1, batch.total),
                    "Prepare the next job and send it",
                ),
            };
            if ui
                .add_enabled(can_send, egui::Button::new(label))
                .on_hover_text(hover)
                .clicked()
                && let Some(port) = port.clone()
                && let Some(job) = state.continue_batch()
            {
                *action = CutBearAction::Resume {
                    port,
                    profile: batch.profile,
                    job,
                    completed_paths: state.batch_resume_from(),
                };
            }
        }
        if let Some(failed) = batch.first_failed
            && ui
                .add_enabled(
                    can_send,
                    egui::Button::new(match batch.kind {
                        BatchKind::Colours => format!("Retry colour {}", failed + 1),
                        BatchKind::Sheets | BatchKind::ToolQueue => {
                            format!("Retry sheet {}", failed + 1)
                        }
                    }),
                )
                .clicked()
            && let Some(port) = port.clone()
            && let Some(job) = state.retry_batch_sheet(failed)
        {
            *action = CutBearAction::Resume {
                port,
                profile: batch.profile,
                job,
                completed_paths: state.batch_resume_from(),
            };
        }
        if ui
            .add_enabled(
                state.is_running() || !batch.finished,
                egui::Button::new("Cancel batch"),
            )
            .clicked()
        {
            *action = CutBearAction::CancelBatch;
        }
        if !state.is_running()
            && ui
                .small_button("Close batch")
                .on_hover_text("Dismiss this queue; no remaining sheets are sent")
                .clicked()
        {
            state.batch = None;
        }
    });
    let hint = match batch.kind {
        BatchKind::Colours => {
            "Every colour waits for confirmation: swap the vinyl, then send the next colour from the same origin. The queue keeps the colours, machine, port, and cut settings captured when it started."
        }
        BatchKind::ToolQueue => {
            "The outline waits for the tool change. The queue keeps both jobs, the machine, port, and cut settings captured when it started."
        }
        BatchKind::Sheets => {
            "Each sheet waits for confirmation. The queue keeps the sheets, machine, port, and cut settings captured when it started; start a new batch to pick up changes."
        }
    };
    ui.label(RichText::new(hint).small().color(muted(ui)));
}

fn test_job(settings: CutterSettings) -> CutJob {
    CutJob::new(
        vec![Polyline {
            points: vec![
                Point::new(0.0, 0.0),
                Point::new(10.0, 0.0),
                Point::new(10.0, 10.0),
                Point::new(0.0, 10.0),
            ],
            closed: true,
        }],
        settings,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use cutbear_core::{CAMM1_CM12, CAMM1_CM24, CUSTOM_CUTTER_ID, SerialParity};
    use cutbear_plotter::CutSheet;
    use editor_core::{
        Affine2D, MarqueeMode, PixelRect, SelectionOp, TextLayer, VectorContent, VectorFill,
        VectorPath,
    };

    fn tiled_state() -> CutBearState {
        let job = || {
            CutJob::new(
                vec![Polyline {
                    points: vec![Point::new(0.0, 0.0), Point::new(10.0, 0.0)],
                    closed: false,
                }],
                CutterSettings::new(80, 100),
            )
        };
        CutBearState {
            tiling: Some(TiledCutPlan {
                columns: 2,
                rows: 1,
                overlap_mm: 2.0,
                artwork_width_mm: 18.0,
                artwork_height_mm: 10.0,
                layer_count: 1,
                paging: None,
                sheets: vec![
                    CutSheet {
                        index: 1,
                        column: 1,
                        row: 1,
                        job: job(),
                        width_mm: 10.0,
                        height_mm: 10.0,
                        path_count: 1,
                        cut_length_mm: 10.0,
                    },
                    CutSheet {
                        index: 2,
                        column: 2,
                        row: 1,
                        job: job(),
                        width_mm: 10.0,
                        height_mm: 10.0,
                        path_count: 1,
                        cut_length_mm: 10.0,
                    },
                ],
                preview_polylines: Vec::new(),
                warnings: Vec::new(),
            }),
            ..CutBearState::default()
        }
    }

    fn batch_statuses(state: &CutBearState) -> Vec<BatchSheetStatus> {
        state
            .batch
            .as_ref()
            .expect("batch")
            .sheets
            .iter()
            .map(|sheet| sheet.status)
            .collect()
    }

    #[test]
    fn about_lists_the_running_version_commit_and_host() {
        let facts = about_facts(false);
        let fact = |label: &str| {
            facts
                .iter()
                .find(|(name, _)| *name == label)
                .map(|(_, value)| value.as_str())
                .unwrap_or_default()
        };
        assert_eq!(fact("Version"), env!("CARGO_PKG_VERSION"));
        assert_eq!(fact("Commit"), build_info::GIT_COMMIT);
        assert!(!fact("Commit").is_empty(), "{facts:?}");
        assert_eq!(fact("License"), "Apache-2.0");
        assert_eq!(fact("Runs in"), "Standalone app");
        assert!(
            fact("Built").starts_with("20") && fact("Built").ends_with(" UTC"),
            "the build is dated: {:?}",
            fact("Built")
        );
        assert!(
            about_facts(true)
                .iter()
                .any(|(label, value)| *label == "Runs in" && value == "ImageBear panel"),
            "the panel says which host it runs in"
        );
    }

    #[test]
    fn build_timestamps_read_as_utc_dates() {
        assert_eq!(utc_timestamp(0), "1970-01-01 00:00 UTC");
        assert_eq!(utc_timestamp(1_767_225_600), "2026-01-01 00:00 UTC");
        assert_eq!(
            utc_timestamp(1_709_164_800),
            "2024-02-29 00:00 UTC",
            "a leap day round-trips"
        );
        assert_eq!(utc_timestamp(1_704_067_200 + 3_723), "2024-01-01 01:02 UTC");
    }

    #[test]
    fn batch_sends_one_sheet_at_a_time_and_tracks_status() {
        let mut state = tiled_state();
        assert!(state.start_batch().is_some());
        assert_eq!(
            batch_statuses(&state),
            vec![BatchSheetStatus::Sending, BatchSheetStatus::Pending]
        );
        assert!(
            state.continue_batch().is_none(),
            "a sheet is already sending"
        );

        state.finish_batch_sheet(BatchOutcome::Finished);

        assert_eq!(
            batch_statuses(&state),
            vec![BatchSheetStatus::Sent, BatchSheetStatus::Pending]
        );
        assert!(state.continue_batch().is_some());
        state.finish_batch_sheet(BatchOutcome::Finished);
        assert!(state.batch.as_ref().is_some_and(CutBatch::is_finished));
        assert!(state.status.is_finished());
        assert!(state.continue_batch().is_none());
    }

    #[test]
    fn failed_batch_sheet_can_be_retried_without_rebuilding_the_queue() {
        let mut state = tiled_state();
        assert!(state.start_batch().is_some());
        state.set_error("port is busy");

        assert_eq!(batch_statuses(&state)[0], BatchSheetStatus::Failed);
        assert!(state.retry_batch_sheet(0).is_some());
        assert_eq!(batch_statuses(&state)[0], BatchSheetStatus::Sending);
        state.finish_batch_sheet(BatchOutcome::Finished);
        assert_eq!(
            batch_statuses(&state),
            vec![BatchSheetStatus::Sent, BatchSheetStatus::Pending]
        );
    }

    #[test]
    fn a_status_query_reports_ready_cutting_and_fault() {
        let mut state = tiled_state();
        state.set_cutter_condition(CutterCondition::Ready);
        assert_eq!(state.cutter_status.label(), "Cutter status: ready");
        state.set_cutter_condition(CutterCondition::Cutting);
        assert_eq!(state.cutter_status.label(), "Cutter status: cutting");
        state.set_cutter_condition(CutterCondition::Fault("error code 15".to_string()));
        assert_eq!(
            state.cutter_status.label(),
            "Cutter status: fault — error code 15"
        );
    }

    #[test]
    fn a_custom_machine_has_no_supported_status_query() {
        let mut state = tiled_state();
        assert!(state.profile().status_query.is_some());
        state.select_custom();
        assert!(state.profile().status_query.is_none());
        assert_eq!(state.cutter_status, CutterStatusReading::Unknown);
    }

    #[test]
    fn a_lost_batch_port_resumes_from_the_saved_checkpoint() {
        let mut state = tiled_state();
        state.selected_port = Some(PathBuf::from("/dev/ttyUSB0"));
        assert!(state.start_batch().is_some());
        if let Some(batch) = state.batch.as_mut() {
            batch.sheets[0].job.passes = 2;
        }
        let total = state.batch.as_ref().expect("batch").sheets[0].total_paths();

        let request = state
            .plan_batch_resume(0, 1)
            .expect("a flushed checkpoint should resume");

        assert_eq!(request.completed_paths, 1);
        assert_eq!(request.total_paths, total);
        assert_eq!(request.port, PathBuf::from("/dev/ttyUSB0"));
        let batch = state.batch.as_ref().expect("batch");
        assert_eq!(batch.current, Some(0));
        assert_eq!(batch.sheets[0].status, BatchSheetStatus::Sending);
        assert!(matches!(state.status, CutStatus::Working(_)));

        assert!(state.plan_batch_resume(0, 1).is_some());
        assert!(
            state.plan_batch_resume(0, 1).is_none(),
            "a sheet should stop resuming after the attempt limit"
        );
    }

    #[test]
    fn a_failed_batch_sheet_without_a_checkpoint_does_not_resume() {
        let mut state = tiled_state();
        state.selected_port = Some(PathBuf::from("/dev/ttyUSB0"));
        assert!(state.start_batch().is_some());
        let total = state.batch.as_ref().expect("batch").sheets[0].total_paths();

        assert!(state.plan_batch_resume(0, 0).is_none());
        assert!(state.plan_batch_resume(0, total).is_none());
    }

    #[test]
    fn cancelling_a_batch_stops_every_remaining_sheet() {
        let mut state = tiled_state();
        assert!(state.start_batch().is_some());

        state.cancel_batch();

        let batch = state.batch.as_ref().expect("batch");
        assert!(batch.cancelled);
        assert!(batch.is_finished());
        assert!(
            batch
                .sheets
                .iter()
                .all(|sheet| sheet.status == BatchSheetStatus::Cancelled)
        );
        assert!(state.continue_batch().is_none());
        assert!(state.retry_batch_sheet(0).is_none());
        assert!(
            matches!(state.status, CutStatus::Cancelled(message) if message == "Batch cancelled")
        );
    }

    #[test]
    fn opening_another_project_keeps_the_queue_and_ledger() {
        let mut state = tiled_state();
        assert!(state.start_batch().is_some());
        state.finish_batch_sheet(BatchOutcome::Finished);
        let ledger_entries = state.ledger.len();

        state.reset_for_document();

        assert_eq!(state.batch.as_ref().expect("batch").sheets.len(), 2);
        assert_eq!(state.ledger.len(), ledger_entries);
        assert_eq!(
            state.batch.as_ref().expect("batch").sheets[0].status,
            BatchSheetStatus::Sent
        );
    }

    #[test]
    fn a_finished_job_deducts_the_roll() {
        let mut state = CutBearState {
            roll: RollStock::with_used(600.0, 1_000.0, 0.0).expect("roll"),
            layout: CutLayout {
                media_width_mm: 500.0,
                media_height_mm: 400.0,
                ..CutLayout::default()
            },
            ..CutBearState::default()
        };

        state.consume_roll(250.0);

        assert!((state.roll.remaining_mm - 750.0).abs() < 1e-4);
        assert!((state.roll.used_mm - 250.0).abs() < 1e-4);
        assert!((state.roll.total_mm() - 1_000.0).abs() < 1e-4);
        assert!(state.take_queue_dirty());

        let saved = state.queue_snapshot();
        let saved_roll = state.roll;
        let mut restored = CutBearState::default();
        assert_eq!(restored.restore_queue(saved), None);
        assert_eq!(restored.roll, saved_roll);
    }

    #[test]
    fn a_new_roll_resets_use_and_keeps_the_cut_area() {
        let mut state = CutBearState {
            roll: RollStock::with_used(584.0, 0.0, 1_000.0).expect("empty roll"),
            layout: CutLayout {
                media_width_mm: 500.0,
                media_height_mm: 400.0,
                ..CutLayout::default()
            },
            ..CutBearState::default()
        };
        state.clamp_layout_to_profile();
        assert!((state.layout.media_height_mm - 400.0).abs() < 1e-4);

        assert!(state.load_new_roll());

        assert_eq!(
            state.roll,
            RollStock::with_used(584.0, 1_000.0, 0.0).expect("fresh roll")
        );
        assert!((state.layout.media_height_mm - 400.0).abs() < 1e-4);
        assert!(state.take_queue_dirty());
    }

    #[test]
    fn restored_queue_matches_the_saved_roll() {
        let saved_roll = RollStock::with_used(584.0, 750.0, 250.0).expect("roll");
        let state = CutBearState {
            roll: saved_roll,
            ..CutBearState::default()
        };
        let saved = state.queue_snapshot();
        let mut restored = CutBearState::default();

        assert_eq!(restored.restore_queue(saved), None);

        assert_eq!(restored.roll, saved_roll);
    }

    #[test]
    fn opening_another_project_keeps_the_loaded_roll() {
        let roll = RollStock::with_used(584.0, 500.0, 100.0).expect("roll");
        let mut state = CutBearState {
            roll,
            ..CutBearState::default()
        };

        state.reset_for_document();

        assert_eq!(state.roll, roll);
    }

    #[test]
    fn an_empty_roll_stops_the_preview() {
        let mut state = CutBearState {
            roll: RollStock::new(584.0, 0.0).expect("empty roll"),
            ..CutBearState::default()
        };
        let doc = CanvasDoc::new_blank("Roll", 100, 100, None);

        state.refresh_preview(&doc);

        assert!(state.preview.is_none());
        assert!(state.preview_error.is_some());
    }

    #[test]
    fn a_saved_batch_restores_its_pending_sheet_and_checkpoint() {
        let mut state = tiled_state();
        assert!(state.start_batch().is_some());
        state.finish_batch_sheet(BatchOutcome::Finished);
        assert!(state.continue_batch().is_some());
        state.batch.as_mut().expect("batch").sheets[1].completed_paths = 1;

        let saved = state.queue_snapshot();
        let mut restored = CutBearState::default();

        assert_eq!(restored.restore_queue(saved), Some(1));
        assert_eq!(
            restored.batch.as_ref().expect("batch").sheets[1].status,
            BatchSheetStatus::Pending
        );
        assert_eq!(
            restored.batch.as_ref().expect("batch").sheets[1].completed_paths,
            1
        );
        assert_eq!(restored.batch_resume_from(), 0);
        assert!(restored.continue_batch().is_some());
        assert_eq!(restored.batch_resume_from(), 1);
        assert_eq!(restored.ledger.len(), 1);
        assert_eq!(restored.ledger[0].label, "Sheet 1 · col 1, row 1");
        assert_eq!(restored.ledger[0].status, LedgerStatus::Finished);
    }

    #[test]
    fn a_batch_keeps_the_machine_it_started_with() {
        let mut state = tiled_state();
        state.select_profile(CAMM1_CM12);
        assert!(state.start_batch().is_some());

        state.select_profile(CAMM1_CM24);

        assert_eq!(
            state.batch.as_ref().expect("batch").profile.id,
            CAMM1_CM12.id
        );
    }

    #[test]
    fn a_batch_keeps_the_port_it_started_with() {
        let mut state = tiled_state();
        state.selected_port = Some(PathBuf::from("/dev/ttyUSB0"));
        assert!(state.start_batch().is_some());

        state.selected_port = Some(PathBuf::from("/dev/ttyUSB1"));

        assert_eq!(
            state.batch.as_ref().expect("batch").port,
            Some(PathBuf::from("/dev/ttyUSB0"))
        );
    }

    #[test]
    fn switching_tabs_keeps_a_captured_batch() {
        let mut state = tiled_state();
        state.last_doc = Some(1);
        assert!(state.start_batch().is_some());
        state.batch_confirm = true;

        let doc = CanvasDoc::new_blank("Other", 20, 20, None);
        state.ensure_current(&doc, 2);

        assert!(state.batch.is_some());
        assert!(!state.batch_confirm);
    }

    #[test]
    fn only_a_batch_sheet_routes_cancel_to_the_batch() {
        let mut state = tiled_state();
        assert!(state.start_batch().is_some());
        assert!(state.is_batch_sheet_running());

        state.finish_batch_sheet(BatchOutcome::Finished);

        assert!(!state.is_batch_sheet_running());
        assert!(state.batch.is_some());
    }

    #[test]
    fn a_batch_requires_more_than_one_tiled_sheet() {
        let mut state = CutBearState::default();
        assert!(state.start_batch().is_none());

        let mut state = tiled_state();
        state.tiling.as_mut().expect("tiling").sheets.truncate(1);
        assert!(state.start_batch().is_none());
    }

    #[test]
    fn custom_cutter_uses_edited_limits_and_serial_defaults() {
        let mut state = CutBearState::default();
        state.custom_mut().max_media_width_mm = 300.0;
        state.custom_mut().max_media_length_mm = 1_200.0;
        state.custom_mut().units_per_mm = 20;
        state.custom_mut().min_force_gf = 40;
        state.custom_mut().max_force_gf = 160;
        state.custom_mut().max_speed_mm_s = 300;
        state.custom_mut().default_force_gf = 90;
        state.custom_mut().default_speed_mm_s = 50;
        state.custom_mut().serial.baud_rate = 19_200;
        state.custom_mut().serial.parity = SerialParity::Even;

        state.select_custom();

        assert_eq!(state.profile().id, CUSTOM_CUTTER_ID);
        assert_eq!(state.profile().units_per_mm, 20);
        assert_eq!(state.profile().max_media_width_mm, 300.0);
        assert_eq!(state.profile().max_media_length_mm, 1_200.0);
        assert_eq!(state.settings, CutterSettings::new(90, 50));
        assert_eq!(state.profile().serial.baud_rate, 19_200);
        assert_eq!(state.profile().serial.parity, SerialParity::Even);
    }

    #[test]
    fn custom_limit_edits_reach_the_derived_profile_without_a_sync_step() {
        let mut state = CutBearState::default();
        state.select_custom();

        state.custom_mut().max_media_width_mm = 250.0;
        state.custom_mut().max_speed_mm_s = 305;

        let profile = state.profile();
        assert_eq!(profile.max_media_width_mm, 250.0);
        assert_eq!(profile.max_speed_mm_s, 300);
    }

    #[test]
    fn the_layout_bounds_cover_every_point() {
        let paths = vec![
            Polyline {
                points: vec![Point::new(0.0, 0.0), Point::new(10.0, 4.0)],
                closed: false,
            },
            Polyline {
                points: vec![Point::new(-2.0, 7.0), Point::new(3.0, 1.0)],
                closed: false,
            },
        ];

        assert_eq!(preview_bounds(&paths), Some([-2.0, 0.0, 10.0, 7.0]));
        assert_eq!(preview_bounds(&[]), None);
    }

    #[test]
    fn the_layout_head_walks_the_paths_in_cut_order() {
        let paths = vec![
            Polyline {
                points: vec![Point::new(0.0, 0.0), Point::new(10.0, 0.0)],
                closed: false,
            },
            Polyline {
                points: vec![Point::new(10.0, 0.0), Point::new(10.0, 5.0)],
                closed: false,
            },
        ];

        assert_eq!(point_along(&paths, 0.0), Some(Point::new(0.0, 0.0)));
        assert_eq!(point_along(&paths, 5.0), Some(Point::new(5.0, 0.0)));
        assert_eq!(point_along(&paths, 12.5), Some(Point::new(10.0, 2.5)));
        assert_eq!(point_along(&paths, 50.0), None);
    }

    #[test]
    fn a_closed_layout_path_draws_its_closing_edge() {
        let path = Polyline {
            points: vec![
                Point::new(0.0, 0.0),
                Point::new(4.0, 0.0),
                Point::new(4.0, 3.0),
            ],
            closed: true,
        };

        let points = layout_points(&path);
        assert_eq!(points.len(), 4);
        assert_eq!(points.first(), points.last());
        // 7 mm along the two edges, then 4/5 of the 5 mm closing edge.
        let head =
            point_along(std::slice::from_ref(&path), 11.0).expect("head on the closing edge");
        assert!((head.x - 0.8).abs() < 1e-4, "{head:?}");
        assert!((head.y - 0.6).abs() < 1e-4, "{head:?}");
    }

    #[test]
    fn size_entries_accept_inches_millimetres_and_percent() {
        // A 4 in entry means 101.6 mm whatever the display units are.
        let inches = parse_size_entry("4in", CutUnits::Inches, 100.0).expect("4 in");
        assert!((inches - 101.6).abs() < 0.001, "{inches}");
        let millimetres = parse_size_entry("101.6mm", CutUnits::Inches, 100.0).expect("101.6 mm");
        assert!((millimetres - 101.6).abs() < 0.001, "{millimetres}");

        // A percentage is relative to the artwork's own size.
        let percent = parse_size_entry("150%", CutUnits::Millimeters, 200.0).expect("150 %");
        assert!((percent - 300.0).abs() < 0.001, "{percent}");

        assert_eq!(parse_size_entry("", CutUnits::Millimeters, 200.0), None);
        assert_eq!(parse_size_entry("0%", CutUnits::Millimeters, 200.0), None);
    }

    #[test]
    fn the_scale_field_accepts_a_percentage_or_a_width() {
        let percent = parse_scale_entry("150%", CutUnits::Inches, 100.0).expect("150 %");
        assert!((percent - 150.0).abs() < 0.001, "{percent}");

        // 4 in is 101.6 mm, which is 101.6 % of a 100 mm artwork.
        let width = parse_scale_entry("4in", CutUnits::Inches, 100.0).expect("4 in");
        assert!((width - 101.6).abs() < 0.001, "{width}");

        assert_eq!(parse_scale_entry("-1in", CutUnits::Inches, 100.0), None);
    }

    #[test]
    fn a_placement_error_is_written_in_the_display_units() {
        let error = PlotterError::DoesNotFitMedia {
            width_mm: 107,
            height_mm: 57,
            media_width_mm: 101,
            media_height_mm: 52,
        };
        let mut state = CutBearState::default();

        let metric = state.describe_error(&error);
        assert!(metric.contains("107"), "{metric}");
        assert!(metric.contains("mm"), "{metric}");

        state.set_units(CutUnits::Inches);
        let imperial = state.describe_error(&error);
        assert!(
            imperial.contains(&CutUnits::Inches.format_pair(107.0, 57.0)),
            "{imperial}"
        );
        assert!(
            imperial.contains(&CutUnits::Inches.format_pair(101.0, 52.0)),
            "{imperial}"
        );
        assert!(!imperial.contains(" mm"), "{imperial}");

        // The origin is named when it is what pushes the job off the sheet.
        state.layout.origin_x_mm = 5.0;
        state.layout.origin_y_mm = 5.0;
        let with_origin = state.describe_error(&error);
        assert!(with_origin.contains("origin"), "{with_origin}");
        assert!(with_origin.contains("0.197 in"), "{with_origin}");
    }

    #[test]
    fn a_new_job_locks_the_cut_ratio() {
        assert!(CutBearState::default().lock_cut_ratio);
    }

    #[test]
    fn a_layout_rotation_stays_within_one_turn() {
        let mut state = CutBearState::default();
        state.layout.rotation_degrees = 450.0;

        state.layout_changed();

        assert!((state.layout.rotation_degrees - 90.0).abs() < 0.01);
    }

    #[test]
    fn a_new_document_keeps_the_chosen_units() {
        let mut state = CutBearState::default();
        state.set_units(CutUnits::Inches);

        state.reset_for_document();

        assert_eq!(state.units, CutUnits::Inches);
    }

    #[test]
    fn saved_vinyl_sizes_join_the_picker_and_replace_matching_names() {
        let mut state = CutBearState::default();
        state.set_vinyl(VinylStock::pin_feed(381.0, 12.7));
        assert!(state.save_vinyl("  Shop pin  "));
        assert_eq!(state.saved_vinyl[0].name, "Shop pin");

        state.set_vinyl(VinylStock::pin_feed(304.8, 12.7));
        assert!(state.save_vinyl("shop pin"));
        assert_eq!(state.saved_vinyl.len(), 1);
        assert_eq!(state.saved_vinyl[0].name, "shop pin");
        assert_eq!(
            state.saved_vinyl[0].stock,
            VinylStock::pin_feed(304.8, 12.7)
        );

        assert!(!state.save_vinyl("   "));
        assert!(state.forget_saved_vinyl(0));
        assert!(state.saved_vinyl.is_empty());
        assert!(!state.forget_saved_vinyl(0));
    }

    #[test]
    fn pin_feed_vinyl_keeps_the_cut_area_inside_the_usable_width() {
        let mut state = CutBearState::default();
        state.layout.media_width_mm = 900.0;

        state.set_vinyl(VinylStock::pin_feed(381.0, 12.7));
        assert!((state.roll.width_mm - 355.6).abs() < 0.01);
        assert!(state.layout.media_width_mm <= 355.6 + 0.01);
        assert_eq!(state.vinyl, VinylStock::pin_feed(381.0, 12.7));

        state.set_vinyl(VinylStock::plain(304.8));
        assert!((state.roll.width_mm - 304.8).abs() < 0.01);
        assert!(state.layout.media_width_mm <= 304.8 + 0.01);
    }

    #[test]
    fn editing_custom_limits_clamps_the_current_job_and_layout() {
        let mut state = CutBearState::default();
        state.select_custom();
        state.layout.media_width_mm = 500.0;
        state.settings = CutterSettings::new(180, 300);
        state.custom_mut().min_force_gf = 20;
        state.custom_mut().max_force_gf = 100;
        state.custom_mut().max_speed_mm_s = 200;
        state.custom_mut().max_media_width_mm = 250.0;

        state.apply_custom_edits();

        assert_eq!(state.profile().max_media_width_mm, 250.0);
        assert_eq!(state.layout.media_width_mm, 250.0);
        assert_eq!(state.settings, CutterSettings::new(100, 200));
        assert!(state.preview_dirty);
    }

    #[test]
    fn the_custom_cutter_can_hand_the_blade_offset_to_the_host() {
        let mut state = CutBearState::default();
        state.select_custom();
        state.custom_mut().blade_offset = cutbear_core::BladeOffset::Host;

        state.apply_custom_edits();

        assert_eq!(state.profile().blade_offset_command(), Some(&b"!ZO0;"[..]));

        state.custom_mut().blade_offset = cutbear_core::BladeOffset::Firmware;
        state.apply_custom_edits();
        assert_eq!(state.profile().blade_offset_command(), None);
    }

    #[test]
    fn switching_cutters_clamps_the_layout_and_resets_the_tool() {
        let mut state = CutBearState::default();
        state.layout.media_width_mm = 584.0;
        state.layout.media_height_mm = 3_000.0;
        state.layout.origin_x_mm = 500.0;
        state.layout.origin_y_mm = 100.0;
        state.settings.force_gf = 200;
        state.settings.speed_mm_s = 400;
        state.preview_dirty = false;

        state.select_profile(CAMM1_CM12);

        assert_eq!(state.profile().id, CAMM1_CM12.id);
        assert_eq!(state.layout.media_width_mm, 280.0);
        assert_eq!(state.layout.media_height_mm, 3_000.0);
        assert_eq!(state.layout.origin_x_mm, 280.0);
        assert_eq!(state.layout.origin_y_mm, 100.0);
        assert_eq!(state.settings, CAMM1_CM12.default_settings());
        assert!(state.preview_dirty);
    }

    #[test]
    fn selecting_an_installed_machine_applies_its_dialect() {
        let mut state = CutBearState::default();
        let machine = MachineProfile {
            id: "gpgl-test".to_string(),
            name: "GP-GL test".to_string(),
            limits: CAMM1_CM24.limits,
            serial: CAMM1_CM24.serial,
            protocol: Protocol::Gpgl,
            tool_commands: cutbear_core::profile::ToolCommands::SpAndForce,
            blade_offset: cutbear_core::BladeOffset::Firmware,
            motor_hold: false,
            note: String::new(),
        };
        state.set_machines(vec![machine], None);

        assert!(state.select_machine(0));

        assert_eq!(state.profile().protocol, Protocol::Gpgl);
        assert_eq!(state.machine_name(), "GP-GL test");
    }

    #[test]
    fn the_custom_command_selector_reaches_the_derived_profile() {
        let mut state = CutBearState::default();
        state.select_custom();

        state.custom_mut().protocol = Protocol::Dmpl;

        assert_eq!(state.profile().protocol, Protocol::Dmpl);
    }

    #[test]
    fn applying_a_saved_job_keeps_the_machine_dialect() {
        let mut state = CutBearState::default();
        state.select_custom();
        state.custom_mut().protocol = Protocol::Gpgl;
        state.job_name = "GP-GL repeat".to_string();
        assert!(state.save_current_job());
        state.select_profile(CAMM1_CM24);
        assert_eq!(state.profile().protocol, Protocol::Hpgl);

        assert!(state.apply_saved_job(0));

        assert_eq!(state.profile().protocol, Protocol::Gpgl);
    }

    #[test]
    fn manual_port_overrides_the_detected_list() {
        let state = CutBearState {
            selected_port: Some(PathBuf::from("/dev/ttyUSB0")),
            manual_port_enabled: true,
            manual_port: " /dev/ttyACM0 ".to_string(),
            ..CutBearState::default()
        };

        assert_eq!(state.effective_port(), Some(PathBuf::from("/dev/ttyACM0")));
    }

    #[test]
    fn a_connection_retry_is_visible_as_working_status() {
        let mut state = CutBearState::default();

        state.set_connecting("Waiting for /dev/ttyUSB0 (attempt 2 of 3)");

        assert_eq!(
            state.status.label(),
            "Waiting for /dev/ttyUSB0 (attempt 2 of 3)"
        );
    }

    #[test]
    fn a_missing_selected_port_is_kept_for_the_next_reconnect() {
        let mut state = CutBearState::default();
        let first = PathBuf::from("/dev/ttyUSB0");
        state.apply_ports(vec![first.clone(), PathBuf::from("/dev/ttyUSB1")]);
        state.selected_port = Some(first.clone());

        state.apply_ports(vec![PathBuf::from("/dev/ttyUSB1")]);

        let selected = state.selected_port.clone().expect("selected");
        assert_eq!(selected, first);
        assert!(!state.ports.contains(&selected));
    }

    #[test]
    fn a_refresh_selects_the_first_port_when_nothing_is_selected() {
        let mut state = CutBearState::default();

        state.apply_ports(vec![PathBuf::from("/dev/ttyUSB1")]);

        assert_eq!(state.selected_port, Some(PathBuf::from("/dev/ttyUSB1")));
    }

    #[test]
    fn ports_are_rescanned_after_the_refresh_interval() {
        let start = std::time::Instant::now();
        assert!(CutBearState::default().ports_need_refresh(start));
        let state = CutBearState {
            ports_scanned: true,
            ports_refreshed_at: Some(start),
            ..CutBearState::default()
        };

        assert!(!state.ports_need_refresh(start));
        assert!(!state.ports_need_refresh(start + std::time::Duration::from_secs(1)));
        assert!(state.ports_need_refresh(start + PORT_SCAN_INTERVAL));
    }

    #[test]
    fn a_usb_port_label_includes_its_identity() {
        let state = CutBearState {
            usb_devices: vec![UsbDevice {
                port: PathBuf::from("/dev/ttyUSB0"),
                vendor_id: "1d6b".to_string(),
                product_id: "0104".to_string(),
                manufacturer: Some("Roland".to_string()),
                product: Some("CAMM-1".to_string()),
                serial_number: None,
            }],
            ..CutBearState::default()
        };

        assert_eq!(
            state.port_label(std::path::Path::new("/dev/ttyUSB0")),
            "/dev/ttyUSB0 — CAMM-1 (1d6b:0104)"
        );
    }

    #[test]
    fn layer_roles_default_to_through_and_remember_score_and_ignore() {
        let mut state = CutBearState::default();
        let id = LayerId(7);

        assert_eq!(state.layer_role(id), LayerRole::Through);
        state.set_layer_role(id, LayerRole::Score);
        assert_eq!(state.layer_role(id), LayerRole::Score);
        state.set_layer_role(id, LayerRole::Ignore);
        assert!(!state.layer_role(id).cuts());
        state.ignore_layer(id);
        assert_eq!(state.layer_role(id), LayerRole::Ignore);
        state.set_layer_role(id, LayerRole::Through);
        assert_eq!(state.layer_role(id), LayerRole::Through);
        assert!(state.layer_roles.is_empty());
    }

    #[test]
    fn a_score_layer_is_sent_before_the_outline_in_one_flow() {
        let mut doc = CanvasDoc::new_blank("Mixed", 20, 20, None);
        let outline = doc.add_vector_layer(
            "Outline",
            VectorContent::Path {
                path: VectorPath::rectangle(0.0, 0.0, 10.0, 10.0, 0.0),
                fill: VectorFill::Solid(ColorRgba8::BLACK),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        let fold = doc.add_vector_layer(
            "Fold",
            VectorContent::Path {
                path: VectorPath::rectangle(10.0, 0.0, 10.0, 10.0, 0.0),
                fill: VectorFill::Solid(ColorRgba8::BLACK),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        let mut state = CutBearState::default();
        state.set_layer_role(fold, LayerRole::Score);

        let flow = state
            .build_flow_for_layout(&doc, state.layout)
            .expect("the mixed flow should build");
        let jobs = flow.jobs();

        assert!(flow.score.is_some());
        assert!(flow.cut.is_some());
        assert_eq!(jobs.len(), 2);
        assert_eq!(jobs[0].settings.force_gf, state.score_settings.force_gf);
        assert_eq!(jobs[1].settings.force_gf, state.settings.force_gf);
        assert_eq!(state.selected_ids(&doc), vec![outline]);
    }

    #[test]
    fn without_weeding_the_paging_note_does_not_invent_a_margin() {
        let mut doc = CanvasDoc::new_blank("Grid", 96, 48, None);
        doc.add_vector_layer(
            "Outline",
            VectorContent::Path {
                path: VectorPath::rectangle(0.0, 0.0, 96.0, 48.0, 0.0),
                fill: VectorFill::Solid(ColorRgba8::BLACK),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        let mut state = CutBearState {
            fit_cut_area_to_job: false,
            ..CutBearState::default()
        };
        state.layout.tile_oversized = true;
        state.layout.copies_x = 7;
        state.layout.gap_mm = 2.0;
        state.layout.origin_x_mm = 1.0;
        state.layout.origin_y_mm = 1.0;
        state.production.weed_box = false;
        let (art_width_mm, art_height_mm) = document_size_mm(&doc);
        state.layout.media_width_mm = 6.0 * art_width_mm + 22.0;
        state.layout.media_height_mm = art_height_mm + 4.0;

        state.refresh_preview(&doc);

        let paging = state
            .tiling
            .as_ref()
            .and_then(|tiling| tiling.paging)
            .expect("seven copies should page");
        assert_eq!(
            paging.margin_to_fit_mm, None,
            "no weed margin is in the cut"
        );
        let note = state.paging_note_parts().expect("a note");
        assert!(note.margin_mm.is_none());
        assert!(
            note.lead.contains("Reduce the copies or the gap"),
            "{}",
            note.lead
        );
        assert!(!note.lead.contains("weed margin"), "{}", note.lead);

        state.layout.copies_x = 6;
        state.refresh_preview(&doc);
        assert!(state.tiling.is_none(), "six copies fit without weeding");
        assert!(state.paging_note_parts().is_none());
    }

    #[test]
    fn a_vertical_split_does_not_suggest_a_weed_margin() {
        let mut doc = CanvasDoc::new_blank("Split", 96, 48, None);
        doc.add_vector_layer(
            "Outline",
            VectorContent::Path {
                path: VectorPath::rectangle(0.0, 0.0, 96.0, 48.0, 0.0),
                fill: VectorFill::Solid(ColorRgba8::BLACK),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        let mut state = CutBearState {
            fit_cut_area_to_job: false,
            ..CutBearState::default()
        };
        state.layout.tile_oversized = true;
        state.layout.copies_x = 6;
        state.layout.copies_y = 1;
        state.layout.gap_mm = 2.0;
        state.layout.origin_x_mm = 1.0;
        state.layout.origin_y_mm = 1.0;
        state.production.weed_split_vertical = true;
        state.production.weed_margin_mm = 5.0;
        let (art_width_mm, art_height_mm) = document_size_mm(&doc);
        // Wide enough for five copies plus the margin's height, not six copies.
        state.layout.media_width_mm = 6.0 * art_width_mm + 5.0;
        state.layout.media_height_mm = art_height_mm + 12.0;

        state.refresh_preview(&doc);

        let paging = state.copy_paging().expect("six copies should page");
        assert_eq!(
            paging.margin_to_fit_mm, None,
            "a vertical split widens the cut only in height"
        );
        let note = state.paging_note_parts().expect("a note");
        assert!(note.margin_mm.is_none());
        assert!(
            note.lead.contains("Reduce the copies or the gap"),
            "{}",
            note.lead
        );
    }

    #[test]
    fn copies_are_paged_whole_instead_of_sliced_at_the_sheet_edge() {
        let mut doc = CanvasDoc::new_blank("Grid", 96, 48, None);
        doc.add_vector_layer(
            "Outline",
            VectorContent::Path {
                path: VectorPath::rectangle(0.0, 0.0, 96.0, 48.0, 0.0),
                fill: VectorFill::Solid(ColorRgba8::BLACK),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        let mut state = CutBearState {
            fit_cut_area_to_job: false,
            ..CutBearState::default()
        };
        state.layout.tile_oversized = true;
        state.layout.copies_x = 6;
        state.layout.copies_y = 1;
        state.layout.gap_mm = 2.0;
        state.layout.origin_x_mm = 1.0;
        state.layout.origin_y_mm = 1.0;
        state.production.weed_box = true;
        state.production.weed_margin_mm = 2.0;
        // Six copies at a 2 mm weed margin need origin + 6 * art + 34 mm; this
        // sheet is 12 mm narrower, so the sixth copy has to page.
        let (art_width_mm, art_height_mm) = document_size_mm(&doc);
        state.layout.media_width_mm = 6.0 * art_width_mm + 22.0;
        state.layout.media_height_mm = art_height_mm + 2.0 * 2.0 + 2.0;

        state.refresh_preview(&doc);

        let tiled = state.tiling.as_ref().expect("the copy grid should page");
        assert_eq!(tiled.sheets.len(), 2);
        assert_eq!(tiled.overlap_mm, 0.0, "pages do not share a band");
        // Two closed paths per copy: the artwork outline and its weed box.
        let closed: Vec<usize> = tiled
            .sheets
            .iter()
            .map(|sheet| sheet.job.polylines.iter().filter(|p| p.closed).count())
            .collect();
        assert_eq!(closed, vec![10, 2], "five whole copies, then the sixth");
        let paging = tiled.paging.expect("paging should explain itself");
        assert_eq!(paging.copies_across, 6);
        assert!((paging.needed_width_mm - (6.0 * art_width_mm + 35.0)).abs() < 0.01);
        assert!((paging.available_width_mm - state.layout.media_width_mm).abs() < 0.01);
        let margin = paging.margin_to_fit_mm.expect("a margin suggestion");
        assert!(
            (margin - (11.0 / 12.0 - 0.01)).abs() < 0.005,
            "margin {margin}"
        );
        let note = state.paging_note_parts().expect("a note");
        assert_eq!(note.margin_mm, Some(margin));
        assert!(note.lead.contains("6 copies"), "{}", note.lead);

        for sheet in &tiled.sheets {
            for polyline in &sheet.job.polylines {
                for point in &polyline.points {
                    assert!(
                        point.x >= -1.0e-4 && point.x <= sheet.width_mm + 1.0e-4,
                        "a copy crossed the sheet edge at {}",
                        point.x
                    );
                }
            }
        }

        state.set_weed_margin(&doc, margin);
        assert!((state.production.weed_margin_mm - margin).abs() < 0.01);
        assert!(
            state.tiling.is_none(),
            "the suggested margin fits one sheet"
        );
        assert!(state.preview.is_some());
        assert!(state.copy_paging().is_none());
    }

    #[test]
    fn the_cut_area_follows_the_ink_bounds_not_the_canvas() {
        let mut doc = CanvasDoc::new_blank("Ink bounds", 96, 48, None);
        doc.dpi = 96.0;
        doc.add_vector_layer(
            "Outline",
            VectorContent::Path {
                // Three quarters of the 4 x 2 in canvas is ink.
                path: VectorPath::rectangle(0.0, 0.0, 72.0, 36.0, 0.0),
                fill: VectorFill::Solid(ColorRgba8::BLACK),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        let mut state = CutBearState {
            fit_cut_area_to_job: true,
            ..CutBearState::default()
        };
        state.layout.copies_x = 2;
        state.layout.copies_y = 1;
        state.layout.gap_mm = 2.0;
        state.layout.origin_x_mm = 1.0;
        state.layout.origin_y_mm = 1.0;
        state.production.weed_box = false;
        state.production.weed_sections = false;

        fit_cut_area_to_job(&doc, &mut state);

        let ink_width_mm = 72.0 * 25.4 / 96.0;
        let ink_height_mm = 36.0 * 25.4 / 96.0;
        assert!(
            (state.layout.media_width_mm - (2.0 * ink_width_mm + 2.0 + 2.0)).abs() < 0.01,
            "width {}",
            state.layout.media_width_mm
        );
        assert!(
            (state.layout.media_height_mm - (ink_height_mm + 2.0)).abs() < 0.01,
            "height {}",
            state.layout.media_height_mm
        );
    }

    #[test]
    fn the_cut_area_holds_the_separation_between_weed_boxes() {
        let doc = CanvasDoc::new_blank("Weed", 96, 48, None);
        let mut state = CutBearState {
            fit_cut_area_to_job: true,
            ..CutBearState::default()
        };
        state.layout.copies_x = 3;
        state.layout.gap_mm = 2.0;
        state.layout.origin_x_mm = 0.0;
        state.layout.origin_y_mm = 0.0;
        state.production.weed_box = true;
        state.production.weed_margin_mm = 4.0;

        fit_cut_area_to_job(&doc, &mut state);

        let (native_width_mm, native_height_mm) = document_size_mm(&doc);
        let art_width_mm = native_width_mm * state.layout.scale_x();
        let art_height_mm = native_height_mm * state.layout.scale_y();
        let cell_width_mm = art_width_mm + 2.0 * 4.0;
        let cell_height_mm = art_height_mm + 2.0 * 4.0;
        let across_mm = 3.0 * cell_width_mm + 2.0 * 2.0;
        let along_mm = cell_height_mm;

        assert!((state.layout.media_width_mm - across_mm).abs() < 0.01);
        assert!((state.layout.media_height_mm - along_mm).abs() < 0.01);
    }

    /// Two colours on one document must not share one sheet: the red hearts are
    /// small, so their job gets a small cut area instead of the tall sheet the
    /// black word needs.
    /// A black 100 × 100 mm square and a red 10 × 10 mm square, so the two
    /// colour jobs need very different pieces of vinyl.
    fn two_colour_doc() -> CanvasDoc {
        let mut doc = CanvasDoc::new_blank("Two colours", 120, 120, None);
        doc.dpi = 25.4;
        doc.add_vector_layer(
            "Word",
            VectorContent::Path {
                path: VectorPath::rectangle(0.0, 0.0, 100.0, 100.0, 0.0),
                fill: VectorFill::Solid(ColorRgba8::BLACK),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        doc.add_vector_layer(
            "Heart",
            VectorContent::Path {
                path: VectorPath::rectangle(20.0, 20.0, 10.0, 10.0, 0.0),
                fill: VectorFill::Solid(ColorRgba8::from_rgba(220, 30, 40, 255)),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        doc
    }

    /// The Image screen's export plan is the artwork alone, at its true size:
    /// copies, gap, mirroring, rotation, tiling, and weeding belong to the
    /// sheet and must not reach the file.
    #[test]
    fn the_artwork_export_plan_ignores_the_sheet_layout() {
        let doc = two_colour_doc();
        let mut state = CutBearState::default();
        state.layout.copies_x = 3;
        state.layout.copies_y = 2;
        state.layout.gap_mm = 12.0;
        state.layout.mirror_horizontal = true;
        state.layout.rotation_degrees = 90.0;
        state.layout.tile_oversized = true;
        state.production.weed_box = true;

        let plan = state.artwork_plan(&doc).expect("the artwork plan");

        assert_eq!(plan.layer_count, 2);
        assert!(
            (plan.width_mm - 100.0).abs() < 0.01,
            "copies must not widen the export: {} mm",
            plan.width_mm
        );
        assert!(
            (plan.height_mm - 100.0).abs() < 0.01,
            "rotation and copies must not change the export: {} mm",
            plan.height_mm
        );
    }

    #[test]
    fn each_colour_job_is_fitted_to_its_own_artwork() {
        let doc = two_colour_doc();
        let red = ColorRgba8::from_rgba(220, 30, 40, 255);
        let mut state = CutBearState::default();
        state.production.weed_box = false;
        state.production.weed_sections = false;
        let red_key = Some((red.r, red.g, red.b));

        state
            .preview_color(&doc, red_key)
            .expect("the red preview should build");
        let red_plan = state.preview.clone().expect("a red preview");
        assert!(
            (red_plan.width_mm - 10.0).abs() < 0.01,
            "red width {}",
            red_plan.width_mm
        );
        let red_area = state.preview_layout();
        assert!(
            red_area.media_width_mm < 20.0,
            "the red cut area claimed {} mm",
            red_area.media_width_mm
        );

        state
            .preview_color(&doc, Some((0, 0, 0)))
            .expect("the black preview should build");
        let black_plan = state.preview.clone().expect("a black preview");
        assert!(
            black_plan.width_mm > 90.0,
            "black width {}",
            black_plan.width_mm
        );
        assert!(
            state.preview_layout().media_width_mm > red_area.media_width_mm,
            "the black cut area stayed {}",
            state.preview_layout().media_width_mm
        );
    }

    /// A colour job is one piece of vinyl, so it is fitted even when the whole
    /// job's cut area was sized by hand (which turns the automatic fit off).
    #[test]
    fn a_colour_job_fits_its_artwork_even_with_a_hand_sized_cut_area() {
        let doc = two_colour_doc();
        let red = ColorRgba8::from_rgba(220, 30, 40, 255);
        let mut state = CutBearState {
            fit_cut_area_to_job: false,
            ..CutBearState::default()
        };
        state.production.weed_box = false;
        state.production.weed_sections = false;
        state.layout.copies_x = 3;
        state.layout.copies_y = 1;
        state.layout.gap_mm = 2.0;
        state.layout.origin_x_mm = 1.0;
        state.layout.origin_y_mm = 1.0;
        state.layout.media_width_mm = 600.0;
        state.layout.media_height_mm = 200.0;

        state
            .preview_color(&doc, Some((red.r, red.g, red.b)))
            .expect("the red preview should build");

        let area = state.preview_layout();
        // Three 10 mm hearts, two 2 mm gaps and a 1 mm origin either side.
        assert!(
            (area.media_width_mm - 36.0).abs() < 0.5,
            "the red cut area is {} mm wide",
            area.media_width_mm
        );
        assert!(
            area.media_height_mm < 50.0,
            "the red cut area is {} mm tall",
            area.media_height_mm
        );
        assert!(
            (state.layout.media_width_mm - 600.0).abs() < 0.01,
            "the hand-sized shared area changed"
        );
    }

    /// A fitted colour sheet is still clamped to the loaded roll, so a colour
    /// too wide for the vinyl is refused instead of silently queued.
    #[test]
    fn a_colour_job_wider_than_the_roll_is_refused() {
        let doc = two_colour_doc();
        let mut state = CutBearState {
            fit_cut_area_to_job: false,
            ..CutBearState::default()
        };
        state.production.weed_box = false;
        state.production.weed_sections = false;
        state.layout.copies_x = 1;
        state.layout.copies_y = 1;
        state.layout.media_width_mm = 600.0;
        state.layout.media_height_mm = 200.0;
        state.roll.width_mm = 50.0;
        state.roll.remaining_mm = 1_000.0;
        state.refresh_color_sizes(&doc);

        let (width_mm, _) = state
            .color_sheet_size(Some((0, 0, 0)))
            .expect("the black sheet should measure");
        assert!(
            width_mm <= 50.0,
            "the fitted sheet is {width_mm} mm wide on a 50 mm roll"
        );
        assert!(matches!(
            state.preview_color(&doc, Some((0, 0, 0))),
            Err(PlotterError::DoesNotFitMedia { .. })
        ));
        assert!(matches!(
            state.start_color_batch(&doc),
            Err(PlotterError::DoesNotFitMedia { .. })
        ));
    }

    /// One colour is the whole job, so a hand-sized cut area is kept.
    #[test]
    fn a_single_colour_job_keeps_a_hand_sized_cut_area() {
        let mut doc = CanvasDoc::new_blank("One colour", 120, 120, None);
        doc.dpi = 25.4;
        doc.add_vector_layer(
            "Square",
            VectorContent::Path {
                path: VectorPath::rectangle(0.0, 0.0, 10.0, 10.0, 0.0),
                fill: VectorFill::Solid(ColorRgba8::BLACK),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        let mut state = CutBearState {
            fit_cut_area_to_job: false,
            ..CutBearState::default()
        };
        state.layout.media_width_mm = 600.0;
        state.layout.media_height_mm = 200.0;

        state
            .preview_color(&doc, Some((0, 0, 0)))
            .expect("the single colour preview should build");

        let area = state.preview_layout();
        assert!((area.media_width_mm - 600.0).abs() < 0.01);
        assert!((area.media_height_mm - 200.0).abs() < 0.01);
    }

    /// The colour queue sends one job per colour, so each sheet has to carry
    /// its own colour's size; the whole layout's sheet would waste vinyl.
    #[test]
    fn a_colour_batch_sizes_each_sheet_to_its_own_colour() {
        let doc = two_colour_doc();
        // A hand-sized area smaller than the black artwork: without the fit,
        // the black colour would report that it does not fit the media.
        let mut state = CutBearState {
            fit_cut_area_to_job: false,
            ..CutBearState::default()
        };
        state.production.weed_box = false;
        state.production.weed_sections = false;
        state.layout.copies_x = 1;
        state.layout.copies_y = 1;
        state.layout.origin_x_mm = 0.0;
        state.layout.origin_y_mm = 0.0;
        state.layout.media_width_mm = 50.0;
        state.layout.media_height_mm = 50.0;

        state
            .start_color_batch(&doc)
            .expect("the colour queue should build")
            .expect("the first colour should be ready");

        let batch = state.batch.as_ref().expect("a colour batch");
        assert!(
            batch.sheets[0].height_mm > 90.0,
            "{}",
            batch.sheets[0].height_mm
        );
        assert!(
            batch.sheets[1].height_mm < 20.0,
            "the red sheet kept {} mm",
            batch.sheets[1].height_mm
        );
    }

    /// Unticking a colour must keep it out of the send: with two colours the
    /// queue leads, even when only one is ticked, instead of the plain job
    /// sending both.
    #[test]
    fn an_unticked_colour_is_not_sent() {
        let mut doc = CanvasDoc::new_blank("Two colours", 60, 20, None);
        doc.add_vector_layer(
            "Black",
            VectorContent::Path {
                path: VectorPath::rectangle(0.0, 0.0, 10.0, 10.0, 0.0),
                fill: VectorFill::Solid(ColorRgba8::BLACK),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        let red = ColorRgba8::from_rgba(220, 30, 40, 255);
        doc.add_vector_layer(
            "Red",
            VectorContent::Path {
                path: VectorPath::rectangle(20.0, 0.0, 10.0, 10.0, 0.0),
                fill: VectorFill::Solid(red),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        let mut state = CutBearState {
            manual_port: "/dev/ttyUSB0".to_string(),
            manual_port_enabled: true,
            ..CutBearState::default()
        };
        state.set_color_selected(Some((0, 0, 0)), false);

        let action = start_send(&doc, &mut state);
        assert!(
            matches!(action, Some(CutBearAction::Resume { .. })),
            "the send did not queue the ticked colour"
        );
        let batch = state.batch.as_ref().expect("a colour queue");
        assert_eq!(
            batch.sheets.len(),
            1,
            "the unticked colour was queued anyway"
        );
        assert_eq!(batch.sheets[0].job.polylines.len(), 1);
    }

    /// With every colour unticked, Send must do nothing at all: falling back
    /// to the plain job would put both colours on one sheet.
    #[test]
    fn nothing_ticked_sends_nothing() {
        let mut doc = CanvasDoc::new_blank("Two colours", 60, 20, None);
        let red = ColorRgba8::from_rgba(220, 30, 40, 255);
        doc.add_vector_layer(
            "Black",
            VectorContent::Path {
                path: VectorPath::rectangle(0.0, 0.0, 10.0, 10.0, 0.0),
                fill: VectorFill::Solid(ColorRgba8::BLACK),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        doc.add_vector_layer(
            "Red",
            VectorContent::Path {
                path: VectorPath::rectangle(20.0, 0.0, 10.0, 10.0, 0.0),
                fill: VectorFill::Solid(red),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        let mut state = CutBearState {
            manual_port: "/dev/ttyUSB0".to_string(),
            manual_port_enabled: true,
            ..CutBearState::default()
        };
        state.set_color_selected(Some((0, 0, 0)), false);
        state.set_color_selected(Some((220, 30, 40)), false);

        assert!(
            start_send(&doc, &mut state).is_none(),
            "Send fell back to the whole job with no colour ticked"
        );
        assert!(state.batch.is_none(), "a job was queued anyway");
    }

    /// Tiled artwork is cut sheet by sheet, so the colour ticks must not stop
    /// the Send that cuts it.
    #[test]
    fn a_tiled_job_sends_even_with_no_colour_ticked() {
        let mut doc = CanvasDoc::new_blank("Two colours", 60, 20, None);
        doc.add_vector_layer(
            "Black",
            VectorContent::Path {
                path: VectorPath::rectangle(0.0, 0.0, 10.0, 10.0, 0.0),
                fill: VectorFill::Solid(ColorRgba8::BLACK),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        doc.add_vector_layer(
            "Red",
            VectorContent::Path {
                path: VectorPath::rectangle(20.0, 0.0, 10.0, 10.0, 0.0),
                fill: VectorFill::Solid(ColorRgba8::from_rgba(220, 30, 40, 255)),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        let mut state = tiled_state();
        state.manual_port = "/dev/ttyUSB0".to_string();
        state.manual_port_enabled = true;
        state.set_color_selected(Some((0, 0, 0)), false);
        state.set_color_selected(Some((220, 30, 40)), false);

        assert!(
            !state.no_colour_ticked(&doc),
            "the tiled job was treated as a colour queue"
        );
        assert!(
            start_send(&doc, &mut state).is_some(),
            "the tiled sheets could not be sent"
        );
    }

    /// Leaving a colour preview for the whole job must clear the colour's own
    /// sheet, so the canvas and the Setup cut-area figures agree again.
    #[test]
    fn showing_the_whole_job_leaves_the_colour_preview() {
        let mut doc = CanvasDoc::new_blank("Two colours", 60, 20, None);
        let red = ColorRgba8::from_rgba(220, 30, 40, 255);
        doc.add_vector_layer(
            "Black",
            VectorContent::Path {
                path: VectorPath::rectangle(0.0, 0.0, 10.0, 10.0, 0.0),
                fill: VectorFill::Solid(ColorRgba8::BLACK),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        doc.add_vector_layer(
            "Red",
            VectorContent::Path {
                path: VectorPath::rectangle(20.0, 0.0, 10.0, 10.0, 0.0),
                fill: VectorFill::Solid(red),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        let mut state = CutBearState::default();
        state
            .preview_color(&doc, Some((220, 30, 40)))
            .expect("colour preview");
        assert_eq!(state.color_preview, Some(Some((220, 30, 40))));

        state.show_whole_job(&doc);
        assert!(state.color_preview.is_none(), "the colour preview stayed");
        assert!(
            state.color_preview_off,
            "Send would take the whole job over again"
        );
        let layout = state.preview_layout();
        assert_eq!(layout.media_width_mm, state.layout.media_width_mm);
        assert_eq!(layout.media_height_mm, state.layout.media_height_mm);
    }

    #[test]
    fn color_layers_build_a_confirmable_one_job_per_color_queue() {
        let mut doc = CanvasDoc::new_blank("Colours", 60, 20, None);
        doc.add_vector_layer(
            "Black",
            VectorContent::Path {
                path: VectorPath::rectangle(0.0, 0.0, 10.0, 10.0, 0.0),
                fill: VectorFill::Solid(ColorRgba8::BLACK),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        doc.add_vector_layer(
            "White",
            VectorContent::Path {
                path: VectorPath::rectangle(20.0, 0.0, 10.0, 10.0, 0.0),
                fill: VectorFill::Solid(ColorRgba8::WHITE),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        let fold = doc.add_vector_layer(
            "Fold",
            VectorContent::Path {
                path: VectorPath::rectangle(40.0, 0.0, 10.0, 10.0, 0.0),
                fill: VectorFill::Solid(ColorRgba8::BLACK),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        let mut state = CutBearState::default();
        state.set_layer_role(fold, LayerRole::Score);

        let first = state
            .start_color_batch(&doc)
            .expect("the colour queue should build")
            .expect("the first colour should be ready");

        let batch = state.batch.as_ref().expect("a colour batch");
        assert_eq!(batch.kind, BatchKind::Colours);
        assert_eq!(batch.sheets.len(), 2);
        assert_eq!(batch.current, Some(0));
        assert!(
            batch.sheets[0]
                .display_label()
                .starts_with("Colour 1 of 2 · Black")
        );
        assert!(
            batch.sheets[1]
                .display_label()
                .starts_with("Colour 2 of 2 · White")
        );
        assert_eq!(first.polylines.len(), 1);

        state.finish_batch_sheet(BatchOutcome::Finished);
        assert_eq!(
            batch_statuses(&state),
            vec![BatchSheetStatus::Sent, BatchSheetStatus::Pending]
        );
        assert!(state.continue_batch().is_some());
    }

    #[test]
    fn colour_copies_and_preview_are_set_per_colour() {
        let mut doc = CanvasDoc::new_blank("Colour copies", 60, 20, None);
        doc.add_vector_layer(
            "Black",
            VectorContent::Path {
                path: VectorPath::rectangle(0.0, 0.0, 10.0, 10.0, 0.0),
                fill: VectorFill::Solid(ColorRgba8::BLACK),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        doc.add_vector_layer(
            "White",
            VectorContent::Path {
                path: VectorPath::rectangle(30.0, 0.0, 10.0, 10.0, 0.0),
                fill: VectorFill::Solid(ColorRgba8::WHITE),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        let black = Some((0, 0, 0));

        let mut state = CutBearState::default();
        state.set_color_quantity(black, 2);
        state
            .start_color_batch(&doc)
            .expect("the colour queue should build")
            .expect("the first colour should be ready");
        let batch = state.batch.as_ref().expect("a colour batch");
        assert_eq!(batch.sheets[0].job.polylines.len(), 2);
        assert!(
            batch.sheets[0]
                .display_label()
                .contains("2 copies · 1 layer(s)")
        );
        assert_eq!(batch.sheets[1].job.polylines.len(), 1);

        let mut preview_state = CutBearState::default();
        // The preview follows the layout's copy grid, not the colour queue's
        // per-colour quantity.
        preview_state.layout.copies_x = 2;
        preview_state
            .preview_color(&doc, black)
            .expect("the colour preview should build");
        assert_eq!(preview_state.color_preview, Some(black));
        assert_eq!(
            preview_state
                .preview
                .as_ref()
                .expect("a colour preview")
                .path_count,
            2
        );
    }

    #[test]
    fn colour_preview_and_batch_use_the_same_copy_grid() {
        let mut doc = CanvasDoc::new_blank("Colour grid", 60, 20, None);
        doc.add_vector_layer(
            "Black",
            VectorContent::Path {
                path: VectorPath::rectangle(0.0, 0.0, 10.0, 10.0, 0.0),
                fill: VectorFill::Solid(ColorRgba8::BLACK),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        doc.add_vector_layer(
            "White",
            VectorContent::Path {
                path: VectorPath::rectangle(30.0, 0.0, 10.0, 10.0, 0.0),
                fill: VectorFill::Solid(ColorRgba8::WHITE),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        let black = Some((0, 0, 0));

        let mut state = CutBearState::default();
        state.layout.copies_x = 2;
        state.layout.copies_y = 2;
        // With no per-colour override, a colour job follows the 2 x 2 layout.
        assert_eq!(state.color_quantity(black), 4);
        state
            .start_color_batch(&doc)
            .expect("the colour queue should build")
            .expect("the first colour should be ready");
        assert_eq!(
            state.batch.as_ref().expect("a batch").sheets[0]
                .job
                .polylines
                .len(),
            4
        );
        assert!(
            state.batch.as_ref().expect("a batch").sheets[0]
                .display_label()
                .contains("4 copies")
        );
        state.preview_color(&doc, black).expect("preview");
        assert_eq!(state.preview.as_ref().expect("a preview").path_count, 4);

        // An explicit per-colour quantity is used by both preview and batch.
        state.set_color_quantity(black, 2);
        state.batch = None;
        state
            .start_color_batch(&doc)
            .expect("the colour queue should build")
            .expect("the first colour should be ready");
        assert_eq!(
            state.batch.as_ref().expect("a batch").sheets[0]
                .job
                .polylines
                .len(),
            2
        );
        state.preview_color(&doc, black).expect("preview");
        assert_eq!(state.preview.as_ref().expect("a preview").path_count, 2);
    }

    #[test]
    fn a_colour_job_label_names_the_colour_and_its_place() {
        assert_eq!(
            color_job_label(Some(ColorRgba8::from_rgba(254, 0, 2, 255)), 1, 1, 1, 2),
            "Colour 1 of 2 · Red · 1 layer(s)"
        );
        assert_eq!(
            color_job_label(Some(ColorRgba8::BLACK), 2, 3, 2, 2),
            "Colour 2 of 2 · Black · 3 copies · 2 layer(s)"
        );
        assert_eq!(
            color_job_label(None, 1, 1, 1, 1),
            "Colour 1 of 1 · uncoloured · 1 layer(s)"
        );
    }

    #[test]
    fn the_colour_caption_names_the_previewed_colour() {
        let mut doc = CanvasDoc::new_blank("Colour caption", 60, 20, None);
        doc.add_vector_layer(
            "Black",
            VectorContent::Path {
                path: VectorPath::rectangle(0.0, 0.0, 10.0, 10.0, 0.0),
                fill: VectorFill::Solid(ColorRgba8::BLACK),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        doc.add_vector_layer(
            "White",
            VectorContent::Path {
                path: VectorPath::rectangle(20.0, 0.0, 10.0, 10.0, 0.0),
                fill: VectorFill::Solid(ColorRgba8::WHITE),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );

        let mut state = CutBearState::default();
        assert!(active_colour_caption(&doc, &state).is_none());
        state.color_preview = Some(Some((255, 255, 255)));
        assert_eq!(
            active_colour_caption(&doc, &state).as_deref(),
            Some("Colour 2 of 2 · White")
        );
        assert_eq!(
            colour_section("Preflight", active_colour_caption(&doc, &state).as_deref()),
            "Preflight · Colour 2 of 2 · White"
        );
    }

    #[test]
    fn the_send_stage_previews_one_colour_job_at_a_time() {
        let mut doc = CanvasDoc::new_blank("Colour focus", 60, 20, None);
        doc.add_vector_layer(
            "Black",
            VectorContent::Path {
                path: VectorPath::rectangle(0.0, 0.0, 10.0, 10.0, 0.0),
                fill: VectorFill::Solid(ColorRgba8::BLACK),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        doc.add_vector_layer(
            "White",
            VectorContent::Path {
                path: VectorPath::rectangle(20.0, 0.0, 10.0, 10.0, 0.0),
                fill: VectorFill::Solid(ColorRgba8::WHITE),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        let black = Some((0, 0, 0));
        let white = Some((255, 255, 255));

        let mut state = CutBearState::default();
        state.layout.media_width_mm = 500.0;
        state.layout.media_height_mm = 500.0;
        state.layout.origin_x_mm = 0.0;
        state.layout.origin_y_mm = 0.0;
        state.refresh_preview(&doc);
        assert!(state.color_preview.is_none());

        state.ensure_colour_preview(&doc);
        assert_eq!(state.color_preview, Some(black));
        assert_eq!(
            state.selected_job().expect("a colour job").polylines.len(),
            1
        );
        assert_eq!(state.preflight.as_ref().expect("a preflight").path_count, 1);

        state.set_color_selected(black, false);
        state.ensure_colour_preview(&doc);
        assert_eq!(state.color_preview, Some(white));

        state.set_color_selected(white, false);
        state.ensure_colour_preview(&doc);
        assert!(state.color_preview.is_none());
        assert_eq!(
            state
                .selected_job()
                .expect("the combined job")
                .polylines
                .len(),
            2
        );
    }

    #[test]
    fn unticked_colours_stay_out_of_the_colour_queue() {
        let mut doc = CanvasDoc::new_blank("Colour ticks", 60, 20, None);
        doc.add_vector_layer(
            "Black",
            VectorContent::Path {
                path: VectorPath::rectangle(0.0, 0.0, 10.0, 10.0, 0.0),
                fill: VectorFill::Solid(ColorRgba8::BLACK),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        doc.add_vector_layer(
            "White",
            VectorContent::Path {
                path: VectorPath::rectangle(20.0, 0.0, 10.0, 10.0, 0.0),
                fill: VectorFill::Solid(ColorRgba8::WHITE),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        let black = Some((0, 0, 0));
        let white = Some((255, 255, 255));

        let mut state = CutBearState::default();
        assert!(state.color_selected(black));
        state.set_color_selected(black, false);
        assert!(!state.color_selected(black));
        assert_eq!(state.selected_color_count(&doc), 1);

        state
            .start_color_batch(&doc)
            .expect("the colour queue should build")
            .expect("the ticked colour should be ready");
        let batch = state.batch.as_ref().expect("a colour batch");
        assert_eq!(batch.sheets.len(), 1);
        assert!(batch.sheets[0].display_label().contains("White"));

        let mut none = CutBearState::default();
        none.set_color_selected(black, false);
        none.set_color_selected(white, false);
        assert_eq!(none.selected_color_count(&doc), 0);
        assert_eq!(none.start_color_batch(&doc), Ok(None));
        assert!(none.batch.is_none());
    }

    #[test]
    fn colour_queue_is_rejected_while_tiling_is_active() {
        let mut state = tiled_state();
        let mut doc = CanvasDoc::new_blank("Tiled colours", 60, 20, None);
        doc.add_vector_layer(
            "Black",
            VectorContent::Path {
                path: VectorPath::rectangle(0.0, 0.0, 10.0, 10.0, 0.0),
                fill: VectorFill::Solid(ColorRgba8::BLACK),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        doc.add_vector_layer(
            "White",
            VectorContent::Path {
                path: VectorPath::rectangle(20.0, 0.0, 10.0, 10.0, 0.0),
                fill: VectorFill::Solid(ColorRgba8::WHITE),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );

        assert_eq!(
            state.start_color_batch(&doc),
            Err(PlotterError::TiledColorQueue)
        );
        assert!(state.batch.is_none());
        assert!(state.tiling.is_some());
    }

    #[test]
    fn a_two_station_cutter_uses_automatic_tools_for_score_and_cut() {
        let mut doc = CanvasDoc::new_blank("Auto tools", 20, 20, None);
        doc.add_vector_layer(
            "Outline",
            VectorContent::Path {
                path: VectorPath::rectangle(0.0, 0.0, 10.0, 10.0, 0.0),
                fill: VectorFill::Solid(ColorRgba8::BLACK),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        let fold = doc.add_vector_layer(
            "Fold",
            VectorContent::Path {
                path: VectorPath::rectangle(10.0, 0.0, 10.0, 10.0, 0.0),
                fill: VectorFill::Solid(ColorRgba8::BLACK),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        let mut state = CutBearState::default();
        state.set_layer_role(fold, LayerRole::Score);
        state.custom_mut().tool_stations = 2;
        state.select_custom();

        let flow = state
            .build_flow_for_layout(&doc, state.layout)
            .expect("the flow should build");

        assert_eq!(flow.score.as_ref().unwrap().job.tool_station, 1);
        assert_eq!(flow.cut.as_ref().unwrap().job.tool_station, 2);
    }

    #[test]
    fn score_and_cut_are_queued_as_two_operator_confirmed_tools() {
        let mut doc = CanvasDoc::new_blank("Tools", 20, 20, None);
        doc.add_vector_layer(
            "Outline",
            VectorContent::Path {
                path: VectorPath::rectangle(0.0, 0.0, 10.0, 10.0, 0.0),
                fill: VectorFill::Solid(ColorRgba8::BLACK),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        let fold = doc.add_vector_layer(
            "Fold",
            VectorContent::Path {
                path: VectorPath::rectangle(10.0, 0.0, 10.0, 10.0, 0.0),
                fill: VectorFill::Solid(ColorRgba8::BLACK),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        let mut state = CutBearState::default();
        state.set_layer_role(fold, LayerRole::Score);
        state
            .preview_color(&doc, Some((0, 0, 0)))
            .expect("the colour preview should build");

        assert_eq!(state.send_path(&doc), SendPath::ToolQueue);
        assert_eq!(state.send_label(&doc), "Score, then change tool...");

        let first = state
            .start_flow_batch(&doc)
            .expect("the tool queue should build")
            .expect("the score should be ready");
        assert_eq!(first.settings.force_gf, state.score_settings.force_gf);
        // The tool queue must not leave one colour's preview on the canvas.
        assert!(state.preview.is_none());
        assert!(state.color_preview.is_none());
        assert!(state.color_layout.is_none());
        assert!(
            (state.preview_layout().media_width_mm - state.layout.media_width_mm).abs() < 0.01,
            "the canvas kept a colour sheet after the tool queue started"
        );
        let batch = state.batch.as_ref().expect("a tool batch");
        assert_eq!(batch.sheets.len(), 2);
        assert!(batch.sheets[0].display_label().starts_with("Score first"));
        assert!(batch.sheets[1].display_label().starts_with("Change tool"));

        state.finish_batch_sheet(BatchOutcome::Finished);
        let second = state
            .continue_batch()
            .expect("the cut should wait for the tool change");
        assert_eq!(second.settings.force_gf, state.settings.force_gf);
    }

    #[test]
    fn a_one_station_profile_sends_a_score_only_job_directly() {
        let mut doc = CanvasDoc::new_blank("Fold only", 20, 20, None);
        let fold = doc.add_vector_layer(
            "Fold",
            VectorContent::Path {
                path: VectorPath::rectangle(0.0, 0.0, 10.0, 10.0, 0.0),
                fill: VectorFill::Solid(ColorRgba8::BLACK),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        let mut state = CutBearState::default();
        state.set_layer_role(fold, LayerRole::Score);

        assert!(state.has_score_geometry(&doc));
        assert!(!state.has_through_geometry(&doc));
        assert_eq!(state.send_path(&doc), SendPath::Direct);
        assert_eq!(state.send_label(&doc), "Send Score");
        assert!(
            state
                .start_flow_batch(&doc)
                .expect("no error is reported")
                .is_none(),
            "a score-only job has no tool change to queue"
        );

        let flow = state
            .build_flow_for_layout(&doc, state.layout)
            .expect("the score job should build");
        assert!(flow.cut.is_none());
        assert_eq!(flow.jobs().len(), 1);
        assert_eq!(
            flow.score.expect("a score plan").job.settings.force_gf,
            state.score_settings.force_gf
        );
    }

    #[test]
    fn a_hidden_score_layer_does_not_start_a_tool_change() {
        let mut doc = CanvasDoc::new_blank("Hidden fold", 20, 20, None);
        doc.add_vector_layer(
            "Outline",
            VectorContent::Path {
                path: VectorPath::rectangle(0.0, 0.0, 10.0, 10.0, 0.0),
                fill: VectorFill::Solid(ColorRgba8::BLACK),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        let fold = doc.add_vector_layer(
            "Fold",
            VectorContent::Path {
                path: VectorPath::rectangle(10.0, 0.0, 10.0, 10.0, 0.0),
                fill: VectorFill::Solid(ColorRgba8::BLACK),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        doc.layer_mut(fold).expect("layer").visible = false;
        let mut state = CutBearState::default();
        state.set_layer_role(fold, LayerRole::Score);

        assert!(!state.has_score_geometry(&doc));
        assert_eq!(state.send_path(&doc), SendPath::Direct);
        assert_eq!(state.send_label(&doc), "Send Cut");
    }

    #[test]
    fn hidden_layers_are_not_selected() {
        let mut doc = CanvasDoc::new_blank("Cut", 20, 20, None);
        let id = doc.add_vector_layer(
            "Hidden",
            VectorContent::Path {
                path: VectorPath::rectangle(0.0, 0.0, 10.0, 10.0, 0.0),
                fill: VectorFill::Solid(ColorRgba8::BLACK),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        doc.layer_mut(id).expect("layer").visible = false;
        let state = CutBearState::default();

        assert!(state.selected_ids(&doc).is_empty());
    }

    #[test]
    fn test_job_is_a_closed_ten_millimetre_square() {
        let job = test_job(CutterSettings::new(80, 100));

        assert_eq!(job.polylines.len(), 1);
        assert!(job.polylines[0].closed);
        assert_eq!(job.polylines[0].points[2], Point::new(10.0, 10.0));
    }

    #[test]
    fn preview_errors_are_kept_separate_from_the_plan() {
        let doc = CanvasDoc::new_blank("Empty", 20, 20, None);
        let mut state = CutBearState::default();
        state.refresh_preview(&doc);

        assert!(state.preview.is_none());
        assert!(state.preview_error.is_some());
    }

    #[test]
    fn adding_copies_grows_the_cut_area_to_hold_them() {
        let mut state = CutBearState::default();
        state.layout.origin_x_mm = 1.0;
        state.layout.origin_y_mm = 1.0;
        state.layout.gap_mm = 2.0;
        state.layout.copies_x = 4;
        state.layout.copies_y = 2;
        assert!(state.fit_cut_area_to_job);

        assert!(apply_artwork_width(&mut state, 40.0, 20.0, 40.0));
        assert!((state.layout.scale_percent - 100.0).abs() < 0.001);
        // Four 40 mm copies, three 2 mm gaps, and a 1 mm origin either side.
        assert!((state.layout.media_width_mm - 168.0).abs() < 0.01);
        assert!((state.layout.media_height_mm - 44.0).abs() < 0.01);

        // Sizing the cut area by hand stops the automatic fit.
        state.fit_cut_area_to_job = false;
        state.layout.media_width_mm = 10.0;
        assert!(apply_artwork_width(&mut state, 40.0, 20.0, 20.0));
        assert!((state.layout.media_width_mm - 10.0).abs() < 0.01);
    }

    #[test]
    fn unlocking_the_artwork_ratio_sizes_the_axes_separately() {
        let mut state = CutBearState::default();
        state.layout.origin_x_mm = 0.0;
        state.layout.origin_y_mm = 0.0;
        assert!(state.lock_artwork_ratio);
        set_artwork_ratio_lock(&mut state, false);

        assert!(apply_artwork_width(&mut state, 100.0, 50.0, 80.0));
        assert!((state.layout.scale_percent - 80.0).abs() < 0.001);
        assert!((state.layout.scale_y() - 1.0).abs() < 0.001);

        assert!(apply_artwork_height(&mut state, 100.0, 50.0, 25.0));
        assert!((state.layout.scale_y() - 0.5).abs() < 0.001);
        assert!((state.layout.scale_percent - 80.0).abs() < 0.001);
        assert!((state.layout.media_width_mm - 80.0).abs() < 0.01);
        assert!((state.layout.media_height_mm - 25.0).abs() < 0.01);
    }

    #[test]
    fn sizing_the_artwork_sizes_the_cut_area_with_it() {
        let mut state = CutBearState::default();
        state.layout.origin_x_mm = 0.0;
        state.layout.origin_y_mm = 0.0;
        assert!(apply_artwork_width(&mut state, 100.0, 50.0, 40.0));
        assert!((state.layout.scale_percent - 40.0).abs() < 0.001);
        assert!((state.layout.media_width_mm - 40.0).abs() < 0.01);
        assert!((state.layout.media_height_mm - 20.0).abs() < 0.01);

        state.layout.origin_x_mm = 2.0;
        state.layout.origin_y_mm = 3.0;
        assert!(apply_artwork_height(&mut state, 100.0, 50.0, 10.0));
        assert!((state.layout.scale_percent - 20.0).abs() < 0.001);
        assert!((state.layout.media_width_mm - 24.0).abs() < 0.01);
        assert!((state.layout.media_height_mm - 16.0).abs() < 0.01);
    }

    #[test]
    fn selected_artwork_without_a_selection_traces_the_active_layer() {
        let mut doc = CanvasDoc::new_blank("Raster", 20, 20, None);
        doc.dpi = 25.4;
        let id = doc.add_raster_layer("Artwork");
        let raster = doc
            .layer_mut(id)
            .and_then(|layer| layer.as_raster_mut())
            .expect("raster layer");
        for y in 4..8 {
            for x in 4..8 {
                raster.tiles.set_pixel(x, y, ColorRgba8::BLACK);
            }
        }
        let mut state = CutBearState::default();

        assert_eq!(state.source, CutSourceMode::SelectedArtwork);
        state.refresh_preview(&doc);

        assert!(state.preview.is_some(), "{:?}", state.preview_error);
        assert_eq!(state.preview.expect("preview").path_count, 1);
    }

    #[test]
    fn selected_artwork_without_a_selection_cuts_visible_vector_layers() {
        let mut doc = CanvasDoc::new_blank("Vector", 20, 20, None);
        doc.add_vector_layer(
            "Path",
            VectorContent::Path {
                path: VectorPath::rectangle(0.0, 0.0, 10.0, 10.0, 0.0),
                fill: VectorFill::Solid(ColorRgba8::BLACK),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        let mut state = CutBearState::default();

        state.refresh_preview(&doc);

        assert!(state.preview.is_some(), "{:?}", state.preview_error);
        assert_eq!(state.preview.expect("preview").layer_count, 1);
    }

    #[test]
    fn magic_wand_shift_adds_pieces_from_two_layers_to_the_default_cut() {
        let mut doc = CanvasDoc::new_blank("Cut", 60, 20, None);
        doc.dpi = 25.4;
        for (name, x) in [("Lower", 0.0), ("Upper", 30.0)] {
            doc.add_vector_layer(
                name,
                VectorContent::Path {
                    path: VectorPath::rectangle(x, 0.0, 10.0, 10.0, 0.0),
                    fill: VectorFill::Solid(ColorRgba8::BLACK),
                    stroke: None,
                },
                Affine2D::IDENTITY,
            );
        }
        let mut state = CutBearState::default();
        state.ensure_current(&doc, 1);

        doc.apply_magic_wand(5, 5, 16, true, SelectionOp::Replace);
        state.ensure_current(&doc, 1);
        state.ensure_preview(&doc);
        let plan = state.preview.as_ref().expect("first piece");
        assert!((plan.width_mm - 10.0).abs() < 1.5);

        doc.apply_magic_wand(35, 5, 16, true, SelectionOp::Add);
        state.ensure_current(&doc, 1);
        state.ensure_preview(&doc);
        let plan = state.preview.as_ref().expect("both pieces");
        assert!((plan.width_mm - 40.0).abs() < 1.5);
        assert_eq!(plan.path_count, 2);
    }

    #[test]
    fn preparing_a_document_keeps_the_sheet_when_the_panel_opens() {
        let mut doc = CanvasDoc::new_blank("Stable", 400, 400, None);
        doc.dpi = 25.4;
        doc.add_vector_layer(
            "Square",
            VectorContent::Path {
                path: VectorPath::rectangle(20.0, 20.0, 80.0, 80.0, 0.0),
                fill: VectorFill::Solid(ColorRgba8::BLACK),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        let mut state = CutBearState::default();
        let loaded_sheet = state.layout;

        // The app does this while the document opens, before either workspace
        // is painted.
        state.prepare_document(&doc, 11);
        assert_eq!(state.layout, loaded_sheet, "opening keeps the loaded sheet");
        let layout = state.layout;
        let preview = state.preview.clone();

        // Opening the cutter panel must not initialize the layout again.
        state.ensure_current(&doc, 11);
        state.ensure_preview(&doc);

        assert_eq!(state.layout, layout);
        assert_eq!(state.preview, preview);
    }

    #[test]
    fn click_selection_limits_the_default_cut_across_visible_layers() {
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
        let mut state = CutBearState::default();
        state.ensure_current(&doc, 1);
        state.ensure_preview(&doc);
        let plan = state.preview.as_ref().expect("all visible layers");
        assert!((plan.width_mm - 70.0).abs() < 0.1);

        doc.apply_marquee(
            MarqueeMode::Rectangular,
            PixelRect::new(0, 0, 10, 10),
            SelectionOp::Replace,
        );
        doc.apply_marquee(
            MarqueeMode::Rectangular,
            PixelRect::new(30, 0, 10, 10),
            SelectionOp::Add,
        );
        state.ensure_current(&doc, 1);
        state.ensure_preview(&doc);
        let plan = state.preview.as_ref().expect("selected artwork");
        assert!((plan.width_mm - 40.0).abs() < 0.1);
        assert_eq!(plan.path_count, 2);

        doc.deselect();
        state.ensure_current(&doc, 1);
        state.ensure_preview(&doc);
        let plan = state.preview.as_ref().expect("cleared selection");
        assert!((plan.width_mm - 70.0).abs() < 0.1);
    }

    #[test]
    fn a_standalone_pixel_selection_never_changes_the_cut() {
        let mut doc = CanvasDoc::new_blank("Edit", 100, 20, None);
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
        let mut state = CutBearState {
            host_is_imagebear: false,
            ..CutBearState::default()
        };
        state.ensure_current(&doc, 1);
        state.ensure_preview(&doc);
        let baseline = state.preview.as_ref().expect("the whole source is cut");
        assert!((baseline.width_mm - 70.0).abs() < 0.1);
        assert_eq!(baseline.path_count, 3);

        doc.apply_marquee(
            MarqueeMode::Rectangular,
            PixelRect::new(0, 0, 10, 10),
            SelectionOp::Replace,
        );
        state.ensure_current(&doc, 2);
        state.ensure_preview(&doc);

        let plan = state.preview.as_ref().expect("the selection is ignored");
        assert!((plan.width_mm - 70.0).abs() < 0.1);
        assert_eq!(plan.path_count, 3);
    }

    #[test]
    fn resetting_a_state_keeps_its_host_mode() {
        let mut standalone = CutBearState::standalone();
        standalone.reset_for_document();
        assert!(!standalone.host_is_imagebear);

        let mut imagebear = CutBearState::default();
        imagebear.reset_for_document();
        assert!(imagebear.host_is_imagebear);
    }

    #[test]
    fn a_stale_selection_source_falls_back_in_standalone_mode() {
        let mut doc = CanvasDoc::new_blank("Edit", 100, 20, None);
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
        doc.selection.select_all(doc.width, doc.height);
        let mut state = CutBearState::standalone();
        state.ensure_current(&doc, 1);
        // A new document normally resets the source, so name the stale mode
        // after that reset and force the planner to run again.
        state.source = CutSourceMode::Selection;
        state.layout_changed();
        state.ensure_preview(&doc);

        let plan = state.preview.as_ref().expect("visible paths fallback");
        assert!((plan.width_mm - 70.0).abs() < 0.1);
        assert_eq!(plan.path_count, 3);
    }

    #[test]
    fn raster_preview_is_clipped_to_the_selection() {
        let mut doc = CanvasDoc::new_blank("Raster", 40, 20, None);
        doc.dpi = 25.4;
        let id = doc.add_raster_layer("Artwork");
        let raster = doc
            .layer_mut(id)
            .and_then(|layer| layer.as_raster_mut())
            .expect("raster layer");
        for y in 4..8 {
            for x in 4..8 {
                raster.tiles.set_pixel(x, y, ColorRgba8::BLACK);
            }
        }
        for y in 4..8 {
            for x in 16..20 {
                raster.tiles.set_pixel(x, y, ColorRgba8::BLACK);
            }
        }
        doc.apply_marquee(
            editor_core::MarqueeMode::Rectangular,
            editor_core::PixelRect::new(0, 0, 12, 20),
            editor_core::SelectionOp::Replace,
        );
        let mut state = CutBearState {
            source: CutSourceMode::RasterTrace,
            trace_inside_selection: true,
            ..CutBearState::default()
        };

        state.refresh_preview(&doc);

        assert!(state.preview.is_some(), "{:?}", state.preview_error);
        let plan = state.preview.expect("preview");
        assert!((plan.width_mm - 4.0).abs() < 0.1);
    }

    #[test]
    fn a_standalone_pixel_selection_never_clips_a_raster_trace() {
        let mut doc = CanvasDoc::new_blank("Raster", 40, 20, None);
        doc.dpi = 25.4;
        let id = doc.add_raster_layer("Artwork");
        let raster = doc
            .layer_mut(id)
            .and_then(|layer| layer.as_raster_mut())
            .expect("raster layer");
        for y in 4..8 {
            for x in 4..8 {
                raster.tiles.set_pixel(x, y, ColorRgba8::BLACK);
            }
        }
        for y in 4..8 {
            for x in 16..20 {
                raster.tiles.set_pixel(x, y, ColorRgba8::BLACK);
            }
        }
        let mut state = CutBearState {
            source: CutSourceMode::RasterTrace,
            trace_inside_selection: true,
            host_is_imagebear: false,
            ..CutBearState::default()
        };
        state.refresh_preview(&doc);
        let baseline = {
            let plan = state.preview.as_ref().expect("the whole raster is traced");
            assert!(plan.width_mm > 10.0);
            (plan.width_mm, plan.path_count)
        };

        doc.apply_marquee(
            MarqueeMode::Rectangular,
            PixelRect::new(0, 0, 12, 20),
            SelectionOp::Replace,
        );
        state.refresh_preview(&doc);

        let plan = state.preview.as_ref().expect("the selection is ignored");
        assert!((plan.width_mm - baseline.0).abs() < 0.1);
        assert_eq!(plan.path_count, baseline.1);
    }

    #[test]
    fn raster_trace_builds_a_preview() {
        let mut doc = CanvasDoc::new_blank("Raster", 20, 20, None);
        let id = doc.add_raster_layer("Artwork");
        let raster = doc
            .layer_mut(id)
            .and_then(|layer| layer.as_raster_mut())
            .expect("raster layer");
        for y in 4..8 {
            for x in 4..8 {
                raster.tiles.set_pixel(x, y, ColorRgba8::BLACK);
            }
        }
        let mut state = CutBearState {
            source: CutSourceMode::RasterTrace,
            ..CutBearState::default()
        };

        state.refresh_preview(&doc);

        assert!(state.preview.is_some(), "{:?}", state.preview_error);
        assert_eq!(state.preview.expect("preview").path_count, 1);
    }

    #[test]
    fn text_layers_are_not_raster_traced_by_default() {
        let mut doc = CanvasDoc::new_blank("Text", 360, 220, None);
        doc.dpi = 25.4;
        doc.add_text_layer(
            "Text Artwork",
            TextLayer::new(
                "O8",
                [40.0, 110.0],
                ColorRgba8::BLACK,
                doc.width,
                doc.height,
            ),
        );

        let layer = doc.active_layer().expect("text layer");

        assert!(layer.is_text());
        assert!(!layer_is_traceable(layer));
    }

    #[test]
    fn simulation_advances_at_the_job_speed_and_stops_at_the_end() {
        let mut doc = CanvasDoc::new_blank("Sim", 20, 20, None);
        doc.dpi = 25.4;
        let size = 10.0;
        doc.add_vector_layer(
            "Square",
            VectorContent::Path {
                path: VectorPath::rectangle(0.0, 0.0, size, size, 0.0),
                fill: VectorFill::Solid(ColorRgba8::BLACK),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        let mut state = CutBearState {
            settings: CutterSettings::new(80, 100),
            ..CutBearState::default()
        };

        state.refresh_preview(&doc);

        assert!(state.preview.is_some(), "{:?}", state.preview_error);
        let total = state.simulation_total_mm();
        assert!((total - 40.0).abs() < 0.1, "total: {total}");
        assert_eq!(state.simulation_mm, 0.0);

        state.simulating = true;
        assert!(state.advance_simulation(0.1));
        assert!((state.simulation_mm - 10.0).abs() < 0.01);
        assert!(state.simulating);

        assert!(state.advance_simulation(total));
        assert!((state.simulation_mm - total).abs() < 0.01);
        assert!(!state.simulating);

        state.reset_simulation();
        assert_eq!(state.simulation_mm, 0.0);
    }

    #[test]
    fn fit_media_scales_a_job_down_to_the_configured_media() {
        let mut doc = CanvasDoc::new_blank("Raster", 100, 50, None);
        doc.dpi = 25.4;
        let id = doc.add_raster_layer("Artwork");
        let raster = doc
            .layer_mut(id)
            .and_then(|layer| layer.as_raster_mut())
            .expect("raster layer");
        for y in 0..50 {
            for x in 0..100 {
                raster.tiles.set_pixel(x, y, ColorRgba8::BLACK);
            }
        }
        let mut state = CutBearState {
            source: CutSourceMode::RasterTrace,
            layout: CutLayout {
                media_width_mm: 20.0,
                media_height_mm: 20.0,
                ..CutLayout::default()
            },
            ..CutBearState::default()
        };

        state.fit_to_media(&doc);
        state.refresh_preview(&doc);

        assert!(state.preview.is_some(), "{:?}", state.preview_error);
        let plan = state.preview.expect("preview");
        assert!((plan.width_mm - 20.0).abs() < 0.1);
    }

    #[test]
    fn fitting_to_the_cut_area_clears_a_does_not_fit_error_with_an_origin() {
        let mut doc = CanvasDoc::new_blank("Fit", 102, 52, None);
        doc.dpi = 25.4;
        let id = doc.add_raster_layer("Artwork");
        let raster = doc
            .layer_mut(id)
            .and_then(|layer| layer.as_raster_mut())
            .expect("raster layer");
        for y in 0..52 {
            for x in 0..102 {
                raster.tiles.set_pixel(x, y, ColorRgba8::BLACK);
            }
        }
        let mut state = CutBearState {
            source: CutSourceMode::RasterTrace,
            layout: CutLayout {
                media_width_mm: 101.6,
                media_height_mm: 52.0,
                origin_x_mm: 5.0,
                origin_y_mm: 5.0,
                tile_oversized: false,
                ..CutLayout::default()
            },
            ..CutBearState::default()
        };

        state.refresh_preview(&doc);
        let error = state.preview_error.clone().expect("a placement error");
        assert!(error.contains("origin"), "{error}");

        state.fit_to_media(&doc);
        state.refresh_preview(&doc);

        assert!(state.preview.is_some(), "{:?}", state.preview_error);
    }

    #[test]
    fn tiling_copies_ignores_the_single_sheet_origin() {
        // Six copies of a turned-down artwork are wider than the 101.6 mm cut
        // area. Tiling must split them into sheets instead of failing because
        // each 101.6 mm tile also carried the 5 mm origin offset.
        let mut doc = CanvasDoc::new_blank("Art", 102, 52, None);
        doc.dpi = 25.4;
        doc.add_vector_layer(
            "Square",
            VectorContent::Path {
                path: VectorPath::rectangle(0.0, 0.0, 102.0, 52.0, 0.0),
                fill: VectorFill::Solid(ColorRgba8::BLACK),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        let mut state = CutBearState {
            layout: CutLayout {
                media_width_mm: 101.6,
                media_height_mm: 52.0,
                origin_x_mm: 5.0,
                origin_y_mm: 5.0,
                scale_percent: 25.7,
                scale_y_percent: 0.0,
                copies_x: 6,
                gap_mm: 3.0,
                ..CutLayout::default()
            },
            ..CutBearState::default()
        };

        state.refresh_preview(&doc);

        assert_eq!(state.preview_error, None);
        let tiling = state.tiling.as_ref().expect("the copies tile");
        assert!(tiling.sheets.len() > 1, "{}", tiling.sheets.len());
        for sheet in &tiling.sheets {
            for path in &sheet.job.polylines {
                for point in &path.points {
                    assert!(
                        point.x >= -0.01
                            && point.y >= -0.01
                            && point.x <= sheet.width_mm + 0.01
                            && point.y <= sheet.height_mm + 0.01,
                        "({}, {}) outside {} x {}",
                        point.x,
                        point.y,
                        sheet.width_mm,
                        sheet.height_mm
                    );
                }
            }
        }
    }

    #[test]
    fn origin_only_overflow_is_not_tiled() {
        let mut doc = CanvasDoc::new_blank("Fit", 100, 100, None);
        doc.dpi = 25.4;
        doc.add_vector_layer(
            "Square",
            VectorContent::Path {
                path: VectorPath::rectangle(0.0, 0.0, 10.0, 10.0, 0.0),
                fill: VectorFill::Solid(ColorRgba8::BLACK),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        let mut state = CutBearState {
            layout: CutLayout {
                media_width_mm: 50.0,
                media_height_mm: 50.0,
                origin_x_mm: 45.0,
                ..CutLayout::default()
            },
            ..CutBearState::default()
        };

        state.refresh_preview(&doc);

        assert!(state.preview.is_none());
        assert!(state.tiling.is_none(), "origin overflow should not tile");
        assert!(
            state
                .preview_error
                .as_deref()
                .is_some_and(|error| error.contains("does not fit")),
            "unexpected error: {:?}",
            state.preview_error
        );
    }

    #[test]
    fn fit_media_scales_into_the_area_after_the_origin() {
        let mut doc = CanvasDoc::new_blank("Fit", 20, 20, None);
        doc.dpi = 25.4;
        doc.add_vector_layer(
            "Square",
            VectorContent::Path {
                path: VectorPath::rectangle(0.0, 0.0, 10.0, 10.0, 0.0),
                fill: VectorFill::Solid(ColorRgba8::BLACK),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        let mut state = CutBearState {
            layout: CutLayout {
                media_width_mm: 20.0,
                media_height_mm: 20.0,
                origin_x_mm: 15.0,
                ..CutLayout::default()
            },
            ..CutBearState::default()
        };

        state.fit_to_media(&doc);
        state.refresh_preview(&doc);

        assert!(state.preview.is_some(), "{:?}", state.preview_error);
        assert!((state.preview.expect("preview").width_mm - 5.0).abs() < 0.1);
    }

    #[test]
    fn fit_media_reports_only_a_real_change() {
        let mut doc = CanvasDoc::new_blank("Fit", 20, 20, None);
        doc.dpi = 25.4;
        doc.add_vector_layer(
            "Square",
            VectorContent::Path {
                path: VectorPath::rectangle(0.0, 0.0, 10.0, 10.0, 0.0),
                fill: VectorFill::Solid(ColorRgba8::BLACK),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        let mut state = CutBearState {
            layout: CutLayout {
                media_width_mm: 20.0,
                media_height_mm: 20.0,
                origin_x_mm: 15.0,
                ..CutLayout::default()
            },
            ..CutBearState::default()
        };

        assert!(state.fit_to_media(&doc), "the first fit changes the scale");
        assert!(
            !state.fit_to_media(&doc),
            "a second fit is already in place"
        );
    }

    #[test]
    fn opening_an_oversized_document_builds_tiled_sheets() {
        let mut doc = CanvasDoc::new_blank("Large", 2000, 500, None);
        doc.dpi = 25.4;
        doc.add_vector_layer(
            "Large path",
            VectorContent::Path {
                path: VectorPath::rectangle(0.0, 0.0, 2000.0, 500.0, 0.0),
                fill: VectorFill::Solid(ColorRgba8::BLACK),
                stroke: None,
            },
            Affine2D::IDENTITY,
        );
        let mut state = CutBearState::default();

        state.ensure_current(&doc, 7);
        state.ensure_preview(&doc);

        assert!(state.preview.is_none());
        let tiled = state.tiling.as_ref().expect("tiled layout");
        assert!(tiled.columns >= 2);
        assert!(tiled.sheets.len() >= 2);
        assert_eq!(tiled.sheets[0].index, 1);
        assert!(tiled.sheets[0].path_count > 1);
        assert!(state.selected_job().is_some());
        let first_sheet = state.selected_job().expect("first sheet").polylines.clone();
        state.sheet_index = 1;
        let second_sheet = state
            .selected_job()
            .expect("second sheet")
            .polylines
            .clone();
        assert_ne!(first_sheet, second_sheet);
    }

    #[test]
    fn locked_cut_ratio_rescales_the_linked_dimension() {
        let (width, length) = linked_cut_size(
            200.0,
            100.0,
            100.0,
            100.0,
            LinkedDimension::Width,
            584.0,
            24_998.0,
        );
        assert!((width - 200.0).abs() < f32::EPSILON);
        assert!((length - 200.0).abs() < 0.05);

        let (width, length) = linked_cut_size(
            200.0,
            50.0,
            200.0,
            100.0,
            LinkedDimension::Length,
            584.0,
            24_998.0,
        );
        assert!((width - 100.0).abs() < 0.05);
        assert!((length - 50.0).abs() < f32::EPSILON);
    }
    #[test]
    fn a_fresh_panel_starts_on_the_set_up_stage() {
        let mut state = CutBearState::default();
        assert!(!state.is_running());
        assert_eq!(state.stage(), PanelStage::Setup);
        assert_eq!(
            [PanelStage::Setup, PanelStage::Send, PanelStage::Cut].map(PanelStage::label),
            ["Set up", "Send", "Cut"]
        );

        // Reviewing the job is the Send stage, and stepping back is Set up
        // again; neither needs anything but the panel's own state.
        state.review_send();
        assert_eq!(state.stage(), PanelStage::Send);
        state.close_review();
        assert_eq!(state.stage(), PanelStage::Setup);
    }

    #[test]
    fn sending_needs_a_port_and_a_job_and_a_clean_preflight() {
        let mut state = tiled_state();
        assert!(
            state.selected_job().is_some(),
            "the probe should offer a sheet to send"
        );
        assert!(!job_can_send(&state), "there is no port yet");
        assert!(
            job_can_capture(&state),
            "a capture needs geometry but no port"
        );

        state.selected_port = Some(PathBuf::from("/dev/ttyUSB0"));
        assert!(job_can_send(&state));

        let mut report = PreflightReport {
            path_count: 1,
            point_count: 2,
            open_paths: 1,
            closed_paths: 0,
            cut_length_mm: 10.0,
            speed_mm_s: 100,
            passes: 1,
            bounds: None,
            units: CutUnits::Millimeters,
            issues: Vec::new(),
        };
        state.preflight = Some(report.clone());
        assert!(
            job_can_send(&state),
            "a report without errors should not block"
        );

        report.issues.push(cutbear_core::preflight::PreflightIssue {
            code: cutbear_core::preflight::IssueCode::EmptyJob,
            path: None,
            severity: cutbear_core::preflight::Severity::Error,
            message: "the job has no paths".to_string(),
        });
        state.preflight = Some(report);
        assert!(
            !job_can_send(&state),
            "a preflight error should block a send"
        );
        assert!(
            !job_can_capture(&state),
            "a capture of a job that cannot be cut is not offered"
        );
    }

    /// The frame is the part of the panel always on screen, so its own text
    /// must fit the narrowest panel and never sit on top of itself: the machine
    /// chip, the status pill and the stepper all compete for one row.
    #[test]
    fn the_panel_frame_fits_and_never_stacks_its_text() {
        fn drawn_text(width: f32) -> Vec<(egui::Rect, String)> {
            let ctx = egui::Context::default();
            let rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), vec2(width, 900.0));
            ctx.begin_pass(egui::RawInput {
                screen_rect: Some(rect),
                ..Default::default()
            });
            let mut root = egui::Ui::new(
                ctx.clone(),
                egui::Id::unique("frame probe"),
                egui::UiBuilder::new().max_rect(rect),
            );
            let mut state = CutBearState::default();
            let mut action = CutBearAction::None;
            show_panel_frame(&mut root, &mut state, &mut action);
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

        for width in [250.0_f32, 330.0] {
            let drawn = drawn_text(width);
            assert!(
                drawn.len() >= 6,
                "the frame drew {} pieces of text at {width}, so this measured nothing",
                drawn.len()
            );
            for (drawn, label) in &drawn {
                assert!(
                    drawn.max.x <= width + 0.5,
                    "{label:?} runs past {width}: x {:.1}..{:.1}",
                    drawn.min.x,
                    drawn.max.x
                );
            }
            for (index, (left, left_label)) in drawn.iter().enumerate() {
                for (right, right_label) in drawn.iter().skip(index + 1) {
                    let overlap = left.intersect(*right);
                    assert!(
                        overlap.width() <= 0.5 || overlap.height() <= 0.5,
                        "{left_label:?} and {right_label:?} overlap at {width}"
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod unit_display_tests {
    use super::{CutUnits, format_dimension, parse_dimension};

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1.0e-3
    }

    #[test]
    fn lengths_follow_the_selected_units() {
        assert_eq!(format_dimension(254.0, CutUnits::Millimeters), "254 mm");
        assert_eq!(format_dimension(254.0, CutUnits::Inches), "10 in");
        assert_eq!(format_dimension(6.35, CutUnits::Inches), "0.25 in");
    }

    #[test]
    fn speeds_follow_the_selected_units() {
        assert_eq!(CutUnits::Millimeters.format_speed(100.0), "100 mm/s");
        assert_eq!(CutUnits::Inches.format_speed(100.0), "3.9 in/s");
        assert_eq!(CutUnits::Inches.format_speed(254.0), "10 in/s");
    }

    #[test]
    fn typed_values_accept_either_suffix() {
        assert!(
            parse_dimension("25.4 mm", CutUnits::Millimeters)
                .is_some_and(|value| close(value, 25.4))
        );
        assert!(parse_dimension("1 in", CutUnits::Inches).is_some_and(|value| close(value, 25.4)));
        assert!(parse_dimension("2", CutUnits::Millimeters).is_some_and(|value| close(value, 2.0)));
    }
}

#[cfg(test)]
mod about_layout_tests {
    use super::centered_offset;

    #[test]
    fn wide_space_centres_the_about_rows() {
        assert_eq!(centered_offset(1000.0, 300.0), 350.0);
        assert_eq!(centered_offset(600.0, 300.0), 150.0);
    }

    #[test]
    fn a_narrow_panel_keeps_the_about_rows_at_the_left_edge() {
        assert_eq!(centered_offset(280.0, 380.0), 0.0);
        assert_eq!(centered_offset(380.0, 380.0), 0.0);
    }
}

#[cfg(test)]
mod shortcut_tests {
    use super::{CutBearShortcut, CutBearState, shortcut_for};
    use egui::{Key, Modifiers};

    #[test]
    fn command_chords_map_to_the_panel_commands() {
        assert_eq!(
            shortcut_for(Key::Enter, Modifiers::COMMAND),
            Some(CutBearShortcut::Send)
        );
        assert_eq!(
            shortcut_for(Key::P, Modifiers::COMMAND),
            Some(CutBearShortcut::Pause)
        );
        assert_eq!(
            shortcut_for(Key::Period, Modifiers::COMMAND),
            Some(CutBearShortcut::Cancel)
        );
        assert_eq!(
            shortcut_for(Key::R, Modifiers::COMMAND),
            Some(CutBearShortcut::RefreshPreview)
        );
    }

    #[test]
    fn bare_and_shifted_keys_are_left_to_the_text_fields() {
        assert_eq!(shortcut_for(Key::Enter, Modifiers::NONE), None);
        assert_eq!(shortcut_for(Key::P, Modifiers::NONE), None);
        assert_eq!(shortcut_for(Key::P, Modifiers::SHIFT), None);
        assert_eq!(
            shortcut_for(Key::Enter, Modifiers::COMMAND | Modifiers::SHIFT),
            None
        );
        assert_eq!(
            shortcut_for(Key::R, Modifiers::COMMAND | Modifiers::ALT),
            None
        );
        assert_eq!(shortcut_for(Key::A, Modifiers::COMMAND), None);
    }

    #[test]
    fn every_command_has_its_own_key_and_chord() {
        for (index, shortcut) in CutBearShortcut::ALL.into_iter().enumerate() {
            for other in &CutBearShortcut::ALL[index + 1..] {
                assert_ne!(shortcut.key(), other.key());
                assert_ne!(shortcut.label(), other.label());
            }
        }
    }

    #[test]
    fn pausing_without_a_job_does_nothing() {
        let mut state = CutBearState::default();
        state.pause();
        assert!(!state.is_paused());
        state.resume();
        assert!(!state.is_paused());
    }
}

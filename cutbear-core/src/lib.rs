//! Pure-Rust production geometry for CutBear.
//!
//! This crate owns the cutter-facing work that is independent of egui: path
//! cleanup, blade compensation, weeding aids, cut ordering, material presets,
//! preflight checks, the cutter job and profile model, HP-GL encoding, and
//! plotter protocol encoders. The desktop app and the headless CLI both use the
//! same functions so a preview and a scripted job cannot drift apart.

#![forbid(unsafe_code)]

pub mod blade;
pub mod boolean;
pub mod calibration;
pub mod capture;
pub mod encode;
pub mod eps;
pub mod error;
pub mod geometry;
pub mod import;
pub mod import_worker;
pub mod limits;
pub mod machine_file;
pub mod materials;
pub mod media;
pub mod model;
pub mod nesting;
pub mod offset;
pub mod order;
pub mod preflight;
pub mod print_cut;
pub mod production;
pub mod profile;
pub mod protocols;
pub mod serial;
pub mod spool;
pub mod status;
pub mod transport;
pub mod transports;
pub mod units;
pub mod usb;
pub mod weeding;

pub use blade::BladeSettings;
pub use boolean::{BooleanOp, BooleanResult, boolean};
pub use calibration::{
    Calibration, calibration_pattern, correction_notes, solve_origin, solve_scale,
};
pub use capture::{CAPTURE_HEADER_END, CAPTURE_VERSION, CaptureError, CaptureFlow, SessionCapture};
pub use encode::{encode_job, encode_job_chunks, send_job};
pub use eps::{EpsImport, import_eps_str, load_eps};
pub use error::PlotterError;
pub use geometry::{Bounds, polyline_length};
pub use import::{DxfImport, PdfImport, import_dxf_str, import_pdf_bytes, load_dxf, load_pdf};
pub use import_worker::{IMPORT_WORKER_ARG, convert_import_to_rpsd, import_through_child};
pub use limits::{
    IMPORT_TIMEOUT, ImportTimer, MAX_IMPORT_BYTES, MAX_IMPORT_PATHS, MAX_IMPORT_POINTS,
    check_import_byte_len, check_import_file, check_import_path_points, check_import_points,
    check_import_size, import_path_limit_error, import_point_limit_error, is_native_project_path,
    push_import_path,
};
pub use machine_file::{
    MACHINES_DIR_ENV, MAX_MACHINES, MachineFileError, MachineProfile, load_machine_profiles,
    machines_directory,
};
pub use materials::{MATERIAL_PRESETS, MaterialPreset, material};
pub use media::{
    MAX_ROLL_LENGTH_MM, MAX_SAVED_VINYL, MAX_SAVED_VINYL_NAME, MAX_VINYL_STOCK_WIDTH_MM, RollError,
    RollStock, RollUse, SavedVinyl, VINYL_PRESETS, VinylPreset, VinylStock,
};
pub use model::{CutJob, Point, Polyline};
pub use nesting::{
    MAX_NEST_PARTS, MAX_NEST_POINTS, NestError, NestOptions, NestResult, NestedPart, nest_copies,
    nest_parts, parts_overlap,
};
pub use offset::{MAX_OFFSET_DISTANCE, OffsetError, OffsetResult, offset_polylines};
pub use order::{CutOrder, OrderReport};
pub use preflight::{PreflightIssue, PreflightOptions, PreflightReport, Severity, inspect};
pub use print_cut::{
    DEFAULT_MARK_INSET_MM, DEFAULT_MARK_MM, DEFAULT_SCAN_DPI, MAX_PRINT_DEVIATION_MM,
    MAX_SCAN_PIXELS, MIN_MARK_SPACING_MM, PrintCheck, PrintCutCorrection, PrintCutError, ScanError,
    ScanImage, check_print, detect_marks, lower_marks, registration_marks,
};
pub use production::{CleanupOptions, ProductionReport, ProductionSettings, apply_production};
pub use profile::{
    BladeOffset, CAMM1_CM12, CAMM1_CM24, CAMM1_GX24, CUSTOM_CUTTER_ID, CUTTER_PROFILES,
    CustomCutter, CutterLimits, CutterProfile, CutterSelection, CutterSettings, PNC900,
    ToolCommands, cutter_profile,
};
pub use protocols::{Protocol, ProtocolError, encode_protocol, encode_protocol_chunks};
pub use serial::{CM24_SERIAL_CONFIG, SerialConfig, SerialFlowControl, SerialParity};
pub use spool::{
    MAX_SPOOL_FILES, SPOOL_DIR_ENV, SPOOL_EXTENSIONS, SpoolFile, is_supported_spool_file,
    scan_spool, spool_directory,
};
pub use status::{
    CAMM_GL3_BUFFER_BYTES, CAMM_GL3_BUFFER_QUERY, CAMM1_STATUS_QUERY, CutterCondition,
    CutterStatusQuery, parse_camm1_status, parse_remaining_buffer,
};
pub use transport::{
    CAMM_GL3_ABORT_COMMAND, CAMM_GL3_BLADE_OFFSET_OFF_COMMAND, CAMM_GL3_MOTOR_HOLD_COMMAND,
    CAMM_GL3_MOTOR_RELEASE_COMMAND, DMPL_PARK_COMMAND, MockTransport, MockTransportError,
    PEN_UP_COMMAND, Transport, pen_up_command,
};
pub use transports::{TcpTransport, cups_queues, send_cups_raw, write_protocol_file};
pub use units::CutUnits;
pub use usb::{MAX_USB_DEVICES, UsbDevice, discover_usb_serial_ports};
pub use weeding::{WeedingReport, WeedingSettings, add_weeding};

/// A short, operator-facing name for a paint colour.
///
/// Named colours keep their name, near-neutral colours report their grey level,
/// and anything else falls back to its hex value, so a colour job reads "Red"
/// or "Black" instead of a number the operator has to look up.
pub fn color_label(color: editor_core::ColorRgba8) -> String {
    const NAMED: [(&str, [u8; 3]); 8] = [
        ("Black", [0, 0, 0]),
        ("White", [255, 255, 255]),
        ("Red", [255, 0, 0]),
        ("Green", [0, 255, 0]),
        ("Blue", [0, 0, 255]),
        ("Yellow", [255, 255, 0]),
        ("Cyan", [0, 255, 255]),
        ("Magenta", [255, 0, 255]),
    ];
    const TOLERANCE: u8 = 24;
    for (name, [r, g, b]) in NAMED {
        if color.r.abs_diff(r) <= TOLERANCE
            && color.g.abs_diff(g) <= TOLERANCE
            && color.b.abs_diff(b) <= TOLERANCE
        {
            return name.to_string();
        }
    }
    if color.r.abs_diff(color.g) <= 3 && color.g.abs_diff(color.b) <= 3 {
        return format!("Gray {}", color.r);
    }
    format!("#{:02X}{:02X}{:02X}", color.r, color.g, color.b)
}

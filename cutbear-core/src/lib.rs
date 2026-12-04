//! Pure-Rust production geometry for CutBear.
//!
//! This crate owns the cutter-facing work that is independent of egui: path
//! cleanup, blade compensation, weeding aids, cut ordering, material presets,
//! preflight checks, and plotter protocol encoders. The desktop app and the
//! headless CLI both use the same functions so a preview and a scripted job
//! cannot drift apart.

#![forbid(unsafe_code)]

pub mod blade;
pub mod geometry;
pub mod import;
pub mod materials;
pub mod order;
pub mod preflight;
pub mod production;
pub mod protocols;
pub mod transports;
pub mod weeding;

pub use blade::BladeSettings;
pub use geometry::{Bounds, polyline_length};
pub use import::{DxfImport, PdfImport, import_dxf_str, import_pdf_bytes, load_dxf, load_pdf};
pub use materials::{MATERIAL_PRESETS, MaterialPreset, material};
pub use order::{CutOrder, OrderReport};
pub use preflight::{PreflightIssue, PreflightOptions, PreflightReport, Severity, inspect};
pub use production::{CleanupOptions, ProductionReport, ProductionSettings, apply_production};
pub use protocols::{Protocol, encode_protocol};
pub use transports::{TcpTransport, cups_queues, send_cups_raw, write_protocol_file};
pub use weeding::{WeedingReport, WeedingSettings};

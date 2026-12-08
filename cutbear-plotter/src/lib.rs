//! Plotter profiles, path flattening, and HP-GL command encoding for ImageBear.
//!
//! The crate is transport-agnostic. A caller builds a [`CutJob`] from flattened
//! polylines in millimetres, encodes it with [`encode_job`], and either sends it
//! through a [`Transport`] or writes the encoded text to a file. The initial
//! profile is the Roland CAMM-1 CM-24 at 40 plotter units per millimetre. A
//! native serial port implements the same transport, and [`spawn_job`] runs a
//! cancellable send on a worker thread.

#![forbid(unsafe_code)]

pub mod document;
pub mod encode;
mod error;
pub mod flatten;
pub mod profile;
pub mod serial;
pub mod svg_cut;
pub mod text_outline;
pub mod trace;
pub mod transport;
pub mod worker;

pub use document::{
    CUT_TOLERANCE_MM, ColorCutPlan, ColorGroup, CopyPaging, CutFlow, CutLayerInfo, CutLayout,
    CutPlan, CutSheet, LayerRole, MAX_CUT_POINTS, MAX_TILES, TiledCutPlan, build_color_cut_plan,
    build_color_cut_plans, build_cut_flow, build_cut_plan, build_raster_cut_plan,
    build_selection_cut_plan, color_groups, cut_artwork_bounds, cut_layers, tile_cut_plan,
};
pub use encode::{
    CutJob, Protocol, ProtocolError, encode_job, encode_job_chunks, encode_protocol,
    encode_protocol_chunks, send_job,
};
pub use error::PlotterError;
pub use flatten::{Point, Polyline, flatten_path};
pub use profile::{
    CAMM1_CM12, CAMM1_CM24, CAMM1_GX24, CUSTOM_CUTTER_ID, CUTTER_PROFILES, CustomCutter,
    CutterLimits, CutterProfile, CutterSelection, CutterSettings, PNC900, ToolCommands,
    cutter_profile,
};
pub use serial::{
    CM24_SERIAL_CONFIG, SerialConfig, SerialFlowControl, SerialParity, SerialTransport,
    available_ports,
};
pub use trace::{
    ColourTrace, MAX_TRACE_COLOURS, MAX_TRACE_PIXELS, MIN_TRACE_COLOURS, RasterTraceMode,
    RasterTraceSettings, trace_layer_pixels, trace_raster_layer, trace_raster_layer_colours,
    trace_raster_layer_in_selection, trace_selection,
};
pub use transport::{MockTransport, MockTransportError, Transport};
pub use worker::{
    JobEvent, JobHandle, JobProgress, JobStartError, spawn_flow, spawn_job, spawn_job_from,
};

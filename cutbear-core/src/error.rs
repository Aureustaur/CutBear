use std::error::Error;
use std::fmt;

/// Errors produced while preparing or sending a cut job.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlotterError {
    /// The job contains no polylines.
    EmptyJob,
    /// A polyline has fewer than two points.
    DegeneratePolyline,
    /// A coordinate is NaN or infinite.
    NonFiniteCoordinate,
    /// A coordinate cannot be represented in plotter units.
    CoordinateOverflow,
    /// The requested force is outside the profile's range.
    ForceOutOfRange {
        /// Requested force in grams-force.
        force_gf: u16,
        /// Minimum supported force.
        min: u16,
        /// Maximum supported force.
        max: u16,
    },
    /// The requested speed is outside the profile's range.
    SpeedOutOfRange {
        /// Requested speed in millimetres per second.
        speed_mm_s: u16,
        /// Minimum supported speed.
        min: u16,
        /// Maximum supported speed.
        max: u16,
    },
    /// The speed cannot be represented as a whole number of centimetres per second.
    SpeedNotWholeCm {
        /// Requested speed in millimetres per second.
        speed_mm_s: u16,
    },
    /// The requested tool station is outside the profile.
    ToolStationOutOfRange {
        /// Requested tool station, starting at 1.
        station: u8,
        /// Number of stations the profile supports.
        max: u8,
    },
    /// A transport write or flush failed.
    Transport(String),
    /// A non-HP-GL protocol encoder rejected the job.
    Protocol(String),
    /// The document resolution is missing or invalid.
    InvalidDpi,
    /// The cut scale is not a positive finite percentage.
    InvalidScale,
    /// The cutter media size is not positive or exceeds the profile.
    InvalidMedia,
    /// The job origin is negative.
    InvalidOrigin,
    /// The repeat count is outside the supported range.
    InvalidCopies,
    /// The gap between repeated copies is negative or not finite.
    InvalidGap,
    /// The tile overlap is negative, not finite, or removes the whole tile.
    InvalidOverlap,
    /// Colour-separated jobs cannot be built while oversized artwork is tiled.
    TiledColorQueue,
    /// Splitting the artwork would produce too many sheets.
    TooManyTiles {
        /// Number of sheets requested.
        count: usize,
        /// Maximum sheets accepted for one layout.
        max: usize,
    },
    /// No visible vector paths, raster pixels, or selection were found.
    NoCutLayers,
    /// No geometry survived, but the source reported operator-facing warnings.
    NoCutGeometry {
        /// Warnings that explain why no cutter geometry was produced.
        warnings: Vec<String>,
    },
    /// The chosen layer is not a raster layer that can be traced.
    NoRasterLayer,
    /// The document has no non-empty selection to trace.
    NoSelection,
    /// The raster is too large to trace safely.
    TraceAreaTooLarge {
        /// Raster content width in pixels.
        width: u32,
        /// Raster content height in pixels.
        height: u32,
        /// Maximum accepted raster area in pixels.
        max: usize,
    },
    /// Flattening produced more points than a single job can safely hold.
    TooManyPoints {
        /// Points produced by the selected paths.
        count: usize,
        /// Maximum points accepted for one job.
        max: usize,
    },
    /// True-shape nesting could not place the copies on the media.
    Nesting(String),
    /// The cut does not fit on the configured media.
    DoesNotFitMedia {
        /// Job width in millimetres, rounded up.
        width_mm: u32,
        /// Job height in millimetres, rounded up.
        height_mm: u32,
        /// Usable media width in millimetres, rounded up.
        media_width_mm: u32,
        /// Usable media length in millimetres, rounded up.
        media_height_mm: u32,
    },
}

impl fmt::Display for PlotterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyJob => write!(f, "cut job has no polylines"),
            Self::DegeneratePolyline => write!(f, "polyline has fewer than two points"),
            Self::NonFiniteCoordinate => write!(f, "cut coordinate is not finite"),
            Self::CoordinateOverflow => {
                write!(f, "cut coordinate is outside the plotter's integer range")
            }
            Self::ForceOutOfRange { force_gf, min, max } => write!(
                f,
                "force {force_gf} gf is outside the supported range {min}..={max} gf"
            ),
            Self::SpeedOutOfRange {
                speed_mm_s,
                min,
                max,
            } => write!(
                f,
                "speed {speed_mm_s} mm/s is outside the supported range {min}..={max} mm/s"
            ),
            Self::SpeedNotWholeCm { speed_mm_s } => write!(
                f,
                "speed {speed_mm_s} mm/s is not a whole number of centimetres per second"
            ),
            Self::ToolStationOutOfRange { station, max } => write!(
                f,
                "tool station {station} is outside the supported range 1..={max}"
            ),
            Self::Transport(message) => write!(f, "transport error: {message}"),
            Self::Protocol(message) => write!(f, "protocol error: {message}"),
            Self::InvalidDpi => write!(f, "document resolution must be greater than zero"),
            Self::InvalidScale => write!(f, "cut scale must be greater than zero"),
            Self::InvalidMedia => write!(f, "cutter media size is outside the profile limits"),
            Self::InvalidOrigin => write!(f, "cut origin cannot be negative"),
            Self::InvalidCopies => write!(f, "repeat copies must be between 1 and 50"),
            Self::InvalidGap => write!(f, "the gap between copies must be zero or greater"),
            Self::InvalidOverlap => {
                write!(
                    f,
                    "tile overlap must be smaller than the sheet width and length"
                )
            }
            Self::TiledColorQueue => {
                write!(
                    f,
                    "colour-separated jobs are unavailable while oversized artwork is tiled; cut the tiled sheets instead"
                )
            }
            Self::TooManyTiles { count, max } => write!(
                f,
                "the layout would need {count} sheets; the limit is {max}. Increase the media size or reduce the artwork scale"
            ),
            Self::NoCutLayers => {
                write!(
                    f,
                    "nothing to cut: select a visible vector layer, trace a raster layer, or select an area"
                )
            }
            Self::NoCutGeometry { warnings } => {
                write!(f, "nothing to cut: {}", warnings.join("; "))
            }
            Self::NoRasterLayer => {
                write!(
                    f,
                    "select a raster, text, smart-object, or imported SVG layer to trace"
                )
            }
            Self::NoSelection => write!(f, "make a selection to cut its outline"),
            Self::TraceAreaTooLarge { width, height, max } => write!(
                f,
                "raster trace is {width} x {height} pixels; the limit is {max} pixels. Crop or scale the artwork before tracing"
            ),
            Self::TooManyPoints { count, max } => write!(
                f,
                "the cut has {count} points; the limit is {max}. Scale it down or cut fewer layers"
            ),
            Self::Nesting(message) => write!(f, "nesting failed: {message}"),
            Self::DoesNotFitMedia {
                width_mm,
                height_mm,
                media_width_mm,
                media_height_mm,
            } => write!(
                f,
                "cut is {width_mm} x {height_mm} mm and does not fit the {media_width_mm} x {media_height_mm} mm media"
            ),
        }
    }
}

impl Error for PlotterError {}

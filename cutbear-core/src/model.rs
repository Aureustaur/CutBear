//! Cutter geometry and job types shared by the production pipeline, encoders,
//! desktop app, and CLI.

use serde::{Deserialize, Serialize};

use crate::profile::CutterSettings;

const POINT_EPSILON: f32 = 1.0e-4;

/// A point in cutter coordinates, in millimetres.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Point {
    /// Horizontal coordinate.
    pub x: f32,
    /// Vertical coordinate.
    pub y: f32,
}

impl Point {
    /// Creates a point.
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }

    /// Whether two points are close enough to be treated as the same vertex.
    pub fn approx_eq(self, other: Self) -> bool {
        (self.x - other.x).abs() <= POINT_EPSILON && (self.y - other.y).abs() <= POINT_EPSILON
    }
}

/// One open or closed cuttable polyline.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Polyline {
    /// Vertices in drawing order.
    pub points: Vec<Point>,
    /// Whether the encoder should close the loop back to the first point.
    pub closed: bool,
}

/// A flattened job in millimetres, plus the tool settings for the cut.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CutJob {
    /// Polylines in drawing order.
    pub polylines: Vec<Polyline>,
    /// Force and speed for this job.
    pub settings: CutterSettings,
    /// Number of times each path is cut.
    pub passes: u8,
    /// Tool station this job selects, starting at 1.
    #[serde(default = "default_tool_station")]
    pub tool_station: u8,
}

/// Tool station used by a job when none was saved.
pub const fn default_tool_station() -> u8 {
    1
}

impl CutJob {
    /// Creates a job from flattened polylines and tool settings.
    pub fn new(polylines: Vec<Polyline>, settings: CutterSettings) -> Self {
        Self {
            polylines,
            settings,
            passes: 1,
            tool_station: default_tool_station(),
        }
    }

    /// Selects a tool station for this job.
    pub fn with_tool_station(mut self, station: u8) -> Self {
        self.tool_station = station.max(1);
        self
    }

    /// Sets the number of times each path is cut.
    pub fn with_passes(mut self, passes: u8) -> Self {
        self.passes = passes.clamp(1, 10);
        self
    }
}

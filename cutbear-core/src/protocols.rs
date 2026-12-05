//! Plotter protocol encoders.
//!
//! HP-GL/CAMM-GL is the production path used by the existing Roland profiles.
//! GP-GL and DMPL are provided for machines that accept those dialects; both
//! are marked experimental until verified on hardware.

use std::fmt;

use crate::encode::encode_job;
use crate::model::{CutJob, Point};
use crate::profile::CutterProfile;

/// Command dialect sent to a cutter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Protocol {
    /// HP-GL / CAMM-GL, the existing Roland command stream.
    #[default]
    Hpgl,
    /// Graphtec GP-GL.
    Gpgl,
    /// Houston Instruments DMPL, experimental.
    Dmpl,
}

impl Protocol {
    /// Short label for the UI and CLI.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Hpgl => "HP-GL / CAMM-GL",
            Self::Gpgl => "GP-GL (Graphtec, experimental)",
            Self::Dmpl => "DMPL (Houston Instruments, experimental)",
        }
    }

    /// Stable key used by the CLI and saved settings.
    pub const fn key(self) -> &'static str {
        match self {
            Self::Hpgl => "hpgl",
            Self::Gpgl => "gpgl",
            Self::Dmpl => "dmpl",
        }
    }

    /// Parses a protocol key.
    pub fn from_key(key: &str) -> Option<Self> {
        match key.trim().to_ascii_lowercase().as_str() {
            "hpgl" | "hp-gl" | "camm-gl" | "cammgl" => Some(Self::Hpgl),
            "gpgl" | "gp-gl" => Some(Self::Gpgl),
            "dmpl" | "dm/pl" => Some(Self::Dmpl),
            _ => None,
        }
    }
}

/// Protocol encoding failure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProtocolError {
    /// The job has no paths.
    EmptyJob,
    /// A coordinate cannot be represented in the protocol's integer range.
    CoordinateOverflow,
    /// The HP-GL encoder rejected the job.
    Encode(String),
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyJob => write!(f, "the cut job has no paths"),
            Self::CoordinateOverflow => write!(f, "a cut coordinate is outside the protocol range"),
            Self::Encode(message) => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for ProtocolError {}

/// Encodes one job in the requested dialect.
pub fn encode_protocol(
    protocol: Protocol,
    profile: &CutterProfile,
    job: &CutJob,
) -> Result<String, ProtocolError> {
    if job.polylines.is_empty() {
        return Err(ProtocolError::EmptyJob);
    }
    match protocol {
        Protocol::Hpgl => {
            encode_job(profile, job).map_err(|error| ProtocolError::Encode(error.to_string()))
        }
        Protocol::Gpgl => encode_gpgl(profile, job),
        Protocol::Dmpl => encode_dmpl(job),
    }
}

fn encode_gpgl(profile: &CutterProfile, job: &CutJob) -> Result<String, ProtocolError> {
    let mut out = String::new();
    let speed_level = if profile.max_speed_mm_s == 0 {
        1
    } else {
        ((f32::from(job.settings.speed_mm_s) / f32::from(profile.max_speed_mm_s)) * 10.0)
            .round()
            .clamp(1.0, 10.0) as u32
    };
    out.push_str(&format!("!{speed_level}\x03"));
    let mut max_y = 0.0f32;
    for _ in 0..job.passes.max(1) {
        for polyline in &job.polylines {
            let Some(first) = polyline.points.first().copied() else {
                continue;
            };
            let (first_down, first_right) = gpgl_point(first)?;
            out.push_str(&format!("M{first_down},{first_right}\x03"));
            for point in &polyline.points[1..] {
                let (down, right) = gpgl_point(*point)?;
                out.push_str(&format!("D{down},{right}\x03"));
                max_y = max_y.max(point.y);
            }
            if polyline.closed {
                out.push_str(&format!("D{first_down},{first_right}\x03"));
            }
        }
    }
    let park_y = ((max_y + 10.0) * 10.0).round();
    out.push_str(&format!("M{park_y},0\x03"));
    Ok(out)
}

fn gpgl_point(point: Point) -> Result<(i32, i32), ProtocolError> {
    Ok((scaled(point.y, 10.0)?, scaled(point.x, 10.0)?))
}

fn encode_dmpl(job: &CutJob) -> Result<String, ProtocolError> {
    let mut out = String::from(";:HAL0EC1P0,");
    for _ in 0..job.passes.max(1) {
        for polyline in &job.polylines {
            let Some(first) = polyline.points.first().copied() else {
                continue;
            };
            let (x, y) = dmpl_point(first)?;
            out.push_str(&format!("U{x},{y},"));
            for point in &polyline.points[1..] {
                let (x, y) = dmpl_point(*point)?;
                out.push_str(&format!("D{x},{y},"));
            }
            if polyline.closed {
                out.push_str(&format!("D{x},{y},"));
            }
        }
    }
    out.push_str("P0,U0,0,Z ");
    Ok(out)
}

fn dmpl_point(point: Point) -> Result<(i32, i32), ProtocolError> {
    Ok((
        scaled(point.x, 1_000.0 / 25.4)?,
        scaled(point.y, 1_000.0 / 25.4)?,
    ))
}

fn scaled(value: f32, units_per_mm: f32) -> Result<i32, ProtocolError> {
    if !value.is_finite() {
        return Err(ProtocolError::CoordinateOverflow);
    }
    let scaled = (f64::from(value) * f64::from(units_per_mm)).round();
    if !scaled.is_finite() || scaled < f64::from(i32::MIN) || scaled > f64::from(i32::MAX) {
        return Err(ProtocolError::CoordinateOverflow);
    }
    Ok(scaled as i32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Polyline;
    use crate::profile::{CAMM1_CM24, CutterSettings};

    fn square() -> Polyline {
        Polyline {
            points: vec![
                Point::new(10.0, 10.0),
                Point::new(20.0, 10.0),
                Point::new(20.0, 20.0),
                Point::new(10.0, 20.0),
            ],
            closed: true,
        }
    }

    fn job() -> CutJob {
        CutJob::new(vec![square()], CutterSettings::new(80, 100))
    }

    #[test]
    fn hpgl_matches_the_existing_camm_gl_stream() {
        let stream = encode_protocol(Protocol::Hpgl, &CAMM1_CM24, &job()).unwrap();
        assert!(stream.starts_with("IN;PU;SP1;!FS80;"));
        assert!(stream.contains("PD800,400"));
        assert!(stream.ends_with("PU;"));
    }

    #[test]
    fn gpgl_uses_axis_order_and_etx_terminators() {
        let stream = encode_protocol(Protocol::Gpgl, &CAMM1_CM24, &job()).unwrap();
        assert!(stream.starts_with("!3\x03"));
        assert!(stream.contains("M100,100\x03"));
        assert!(stream.contains("D200,100\x03"));
        assert!(stream.ends_with("\x03"));
    }

    #[test]
    fn dmpl_initializes_and_parks_the_pen() {
        let stream = encode_protocol(Protocol::Dmpl, &CAMM1_CM24, &job()).unwrap();
        assert!(stream.starts_with(";:HAL0EC1P0,"));
        assert!(stream.contains("U394,394,"));
        assert!(stream.ends_with("P0,U0,0,Z "));
    }

    #[test]
    fn passes_repeat_paths_in_gpgl_and_dmpl() {
        let mut cut = job();
        cut.passes = 2;
        let gpgl = encode_protocol(Protocol::Gpgl, &CAMM1_CM24, &cut).unwrap();
        let dmpl = encode_protocol(Protocol::Dmpl, &CAMM1_CM24, &cut).unwrap();
        assert_eq!(gpgl.matches("M100,100\x03").count(), 2);
        assert_eq!(dmpl.matches("U394,394,").count(), 2);
    }

    #[test]
    fn protocol_keys_round_trip() {
        assert_eq!(Protocol::from_key("GPGL"), Some(Protocol::Gpgl));
        assert_eq!(Protocol::from_key("dmpl"), Some(Protocol::Dmpl));
        assert_eq!(Protocol::from_key("unknown"), None);
    }
}

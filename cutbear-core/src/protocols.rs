//! Plotter protocol encoders.
//!
//! CAMM-GL III (the Roland instruction system, compatible with HP-GL) is the
//! production path used by the existing Roland profiles.
//! GP-GL and DMPL are provided for machines that accept those dialects; both
//! are marked experimental until verified on hardware.

use std::fmt;

use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::encode::encode_job_chunks;
use crate::model::{CutJob, Point};
use crate::profile::CutterProfile;

/// Command dialect sent to a cutter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Protocol {
    /// CAMM-GL III, the Roland instruction system used by the built-in profiles.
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
            Self::Hpgl => "CAMM-GL III",
            Self::Gpgl => "GP-GL (Graphtec, experimental)",
            Self::Dmpl => "DMPL (Houston Instruments, experimental)",
        }
    }

    /// Compact label for a menu or a one-line readout.
    pub const fn short_label(self) -> &'static str {
        match self {
            Self::Hpgl => "CAMM-GL III",
            Self::Gpgl => "GP-GL",
            Self::Dmpl => "DMPL",
        }
    }

    /// Whether the dialect transmits a cutting force.
    ///
    /// GP-GL sends a speed level only and DMPL sends neither tool setting,
    /// so the setup panel warns when the force control has no effect.
    pub const fn sends_force(self) -> bool {
        matches!(self, Self::Hpgl)
    }

    /// Whether the dialect transmits a cutting speed.
    pub const fn sends_speed(self) -> bool {
        matches!(self, Self::Hpgl | Self::Gpgl)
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
            "hpgl" | "hp-gl" | "camm-gl" | "cammgl" | "camm-gl3" | "cammgl3" => Some(Self::Hpgl),
            "gpgl" | "gp-gl" => Some(Self::Gpgl),
            "dmpl" | "dm/pl" => Some(Self::Dmpl),
            _ => None,
        }
    }
}

impl Serialize for Protocol {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.key())
    }
}

impl<'de> Deserialize<'de> for Protocol {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let key = String::deserialize(deserializer)?;
        Self::from_key(&key)
            .ok_or_else(|| D::Error::custom(format!("unknown command dialect '{key}'")))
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
    Ok(encode_protocol_chunks(protocol, profile, job)?.concat())
}

/// Encodes one job as a header chunk followed by one chunk per path.
///
/// Concatenating the result is byte-for-byte identical to
/// [`encode_protocol`]. The split lets a cancellable sender stop before the
/// next path in every dialect, not only HP-GL.
pub fn encode_protocol_chunks(
    protocol: Protocol,
    profile: &CutterProfile,
    job: &CutJob,
) -> Result<Vec<String>, ProtocolError> {
    if job.polylines.is_empty() {
        return Err(ProtocolError::EmptyJob);
    }
    if job.tool_station == 0 {
        return Err(ProtocolError::Encode(
            "tool stations start at 1".to_string(),
        ));
    }
    if protocol != Protocol::Hpgl && job.tool_station != 1 {
        return Err(ProtocolError::Encode(format!(
            "{} does not send a tool-station change",
            protocol.short_label()
        )));
    }
    match protocol {
        Protocol::Hpgl => encode_job_chunks(profile, job)
            .map_err(|error| ProtocolError::Encode(error.to_string())),
        Protocol::Gpgl => encode_gpgl_chunks(profile, job),
        Protocol::Dmpl => encode_dmpl_chunks(job),
    }
}

fn encode_gpgl_chunks(profile: &CutterProfile, job: &CutJob) -> Result<Vec<String>, ProtocolError> {
    let speed_level = if profile.max_speed_mm_s == 0 {
        1
    } else {
        ((f32::from(job.settings.speed_mm_s) / f32::from(profile.max_speed_mm_s)) * 10.0)
            .round()
            .clamp(1.0, 10.0) as u32
    };
    let mut chunks = vec![format!("!{speed_level}\x03")];
    let mut max_y = 0.0f32;
    for _ in 0..job.passes.max(1) {
        for polyline in &job.polylines {
            let Some(first) = polyline.points.first().copied() else {
                continue;
            };
            let (first_down, first_right) = gpgl_point(first)?;
            let mut chunk = format!("M{first_down},{first_right}\x03");
            for point in &polyline.points[1..] {
                let (down, right) = gpgl_point(*point)?;
                chunk.push_str(&format!("D{down},{right}\x03"));
                max_y = max_y.max(point.y);
            }
            if polyline.closed {
                chunk.push_str(&format!("D{first_down},{first_right}\x03"));
            }
            chunks.push(chunk);
        }
    }
    let park_y = ((max_y + 10.0) * 10.0).round();
    let park = format!("M{park_y},0\x03");
    match chunks.last_mut() {
        Some(last) => last.push_str(&park),
        None => chunks.push(park),
    }
    Ok(chunks)
}

fn gpgl_point(point: Point) -> Result<(i32, i32), ProtocolError> {
    Ok((scaled(point.y, 10.0)?, scaled(point.x, 10.0)?))
}

fn encode_dmpl_chunks(job: &CutJob) -> Result<Vec<String>, ProtocolError> {
    let mut chunks = vec![String::from(";:HAL0EC1P0,")];
    for _ in 0..job.passes.max(1) {
        for polyline in &job.polylines {
            let Some(first) = polyline.points.first().copied() else {
                continue;
            };
            let (x, y) = dmpl_point(first)?;
            let mut chunk = format!("U{x},{y},");
            for point in &polyline.points[1..] {
                let (x, y) = dmpl_point(*point)?;
                chunk.push_str(&format!("D{x},{y},"));
            }
            if polyline.closed {
                chunk.push_str(&format!("D{x},{y},"));
            }
            chunks.push(chunk);
        }
    }
    match chunks.last_mut() {
        Some(last) => last.push_str("P0,U0,0,Z "),
        None => chunks.push(String::from("P0,U0,0,Z ")),
    }
    Ok(chunks)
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
    fn the_roland_instruction_system_is_named_camm_gl_iii() {
        assert_eq!(Protocol::Hpgl.label(), "CAMM-GL III");
        assert_eq!(Protocol::Hpgl.short_label(), "CAMM-GL III");
        assert_eq!(Protocol::from_key("camm-gl3"), Some(Protocol::Hpgl));
    }

    #[test]
    fn protocol_keys_round_trip() {
        assert_eq!(Protocol::from_key("GPGL"), Some(Protocol::Gpgl));
        assert_eq!(Protocol::from_key("dmpl"), Some(Protocol::Dmpl));
        assert_eq!(Protocol::from_key("unknown"), None);
    }

    #[test]
    fn a_saved_dialect_deserializes_from_its_key_and_alias() {
        use serde::de::IntoDeserializer;

        fn parse(key: &str) -> Result<Protocol, serde::de::value::Error> {
            Protocol::deserialize(key.into_deserializer())
        }

        assert_eq!(parse("gpgl").unwrap(), Protocol::Gpgl);
        assert_eq!(parse("GP-GL").unwrap(), Protocol::Gpgl);
        assert_eq!(parse("camm-gl").unwrap(), Protocol::Hpgl);
        assert!(parse("unknown").is_err());
    }

    #[test]
    fn tool_settings_are_transmitted_only_by_the_dialects_that_support_them() {
        assert!(Protocol::Hpgl.sends_force());
        assert!(Protocol::Hpgl.sends_speed());
        assert!(!Protocol::Gpgl.sends_force());
        assert!(Protocol::Gpgl.sends_speed());
        assert!(!Protocol::Dmpl.sends_force());
        assert!(!Protocol::Dmpl.sends_speed());
    }

    #[test]
    fn every_dialect_chunks_into_a_header_and_one_chunk_per_path() {
        for protocol in [Protocol::Hpgl, Protocol::Gpgl, Protocol::Dmpl] {
            let chunks = encode_protocol_chunks(protocol, &CAMM1_CM24, &job()).unwrap();

            assert_eq!(chunks.len(), 2, "{protocol:?} header and one path");
            assert_eq!(
                chunks.concat(),
                encode_protocol(protocol, &CAMM1_CM24, &job()).unwrap(),
                "{protocol:?} chunks keep the single stream exact"
            );
        }
    }

    #[test]
    fn every_dialect_chunks_each_pass() {
        let mut cut = job();
        cut.passes = 2;

        for protocol in [Protocol::Hpgl, Protocol::Gpgl, Protocol::Dmpl] {
            let chunks = encode_protocol_chunks(protocol, &CAMM1_CM24, &cut).unwrap();

            assert_eq!(chunks.len(), 3, "{protocol:?} header and two passes");
            assert_eq!(
                chunks.concat(),
                encode_protocol(protocol, &CAMM1_CM24, &cut).unwrap()
            );
        }
    }
}

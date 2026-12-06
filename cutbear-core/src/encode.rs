//! Absolute CAMM-GL III command encoding.

use std::fmt::Write;

use crate::error::PlotterError;
use crate::model::{CutJob, Point, Polyline};
use crate::profile::{CutterProfile, ToolCommands};
use crate::protocols::{Protocol, encode_protocol};
use crate::transport::{Transport, pen_up_command};

/// Encodes one job as an absolute CAMM-GL III command stream.
///
/// The stream initializes the plotter, selects the job's tool station, sets
/// speed with `VS` in centimetres per second, switches to absolute mode, and
/// emits `PU`/`PD` moves in plotter units. A profile that takes the HP-GL
/// extensions selects the station with `SP` and sets force with `!FS`; a
/// CAMM-GL III profile selects it with `!ST` and sends no force.
///
/// The `!ST` form follows the Roland PNC-900 manual's mode1/mode2 instruction
/// list, where `!ST n` (n = 0 or 1) selects the tool; that manual gives no
/// force instruction. A third-party CM-24 guide reads `!ST` as sheet type, so
/// only a profile whose own manual or capture backs `Station` may use it.
pub fn encode_job(profile: &CutterProfile, job: &CutJob) -> Result<String, PlotterError> {
    Ok(encode_job_chunks(profile, job)?.concat())
}

/// Encodes one job as a header chunk followed by one chunk per polyline.
///
/// Concatenating the result is byte-for-byte identical to [`encode_job`]. The
/// split exists so a cancellable sender can stop before the next path instead
/// of interrupting a path that has already started.
pub fn encode_job_chunks(
    profile: &CutterProfile,
    job: &CutJob,
) -> Result<Vec<String>, PlotterError> {
    if job.polylines.is_empty() {
        return Err(PlotterError::EmptyJob);
    }
    validate_force(profile, job.settings.force_gf)?;
    let speed_cm_s = validate_speed(profile, job.settings.speed_mm_s)?;
    if job.tool_station == 0 || job.tool_station > profile.tool_stations {
        return Err(PlotterError::ToolStationOutOfRange {
            station: job.tool_station,
            max: profile.tool_stations,
        });
    }

    // Machine setup the profile opts into: its own blade-offset compensation
    // off, then its motors held for the job. The `!MC 0` release goes at the
    // end of the last path chunk below, so the chunk count still matches the
    // path count a canceller skips through.
    let setup: String = [profile.blade_offset_command(), profile.motor_hold_command()]
        .into_iter()
        .flatten()
        .map(String::from_utf8_lossy)
        .collect();
    let header = match profile.tool_commands {
        ToolCommands::SpAndForce => format!(
            "IN;PU;{setup}SP{};!FS{};VS{};PA;",
            job.tool_station, job.settings.force_gf, speed_cm_s
        ),
        // CAMM-GL III numbers its tools from zero and has no force command.
        ToolCommands::Station => format!(
            "IN;PU;{setup}!ST{};VS{};PA;",
            job.tool_station.saturating_sub(1),
            speed_cm_s
        ),
    };
    let passes = job.passes.clamp(1, 10) as usize;
    let mut chunks = Vec::with_capacity(job.polylines.len().saturating_mul(passes) + 1);
    chunks.push(header);

    for _ in 0..passes {
        for polyline in &job.polylines {
            let mut chunk = String::new();
            encode_polyline(profile, polyline, &mut chunk)?;
            chunks.push(chunk);
        }
    }

    if let (Some(release), Some(last)) = (profile.motor_release_command(), chunks.last_mut()) {
        last.push_str(&String::from_utf8_lossy(release));
    }

    Ok(chunks)
}

/// Encodes a job and writes the complete stream to `transport`.
pub fn send_job<T: Transport>(
    profile: &CutterProfile,
    job: &CutJob,
    transport: &mut T,
) -> Result<(), PlotterError> {
    let stream = match profile.protocol {
        Protocol::Hpgl => encode_job(profile, job)?,
        protocol => encode_protocol(protocol, profile, job)
            .map_err(|error| PlotterError::Protocol(error.to_string()))?,
    };
    if let Err(error) = transport.write_all(stream.as_bytes()) {
        let _ = transport.park(pen_up_command(profile.protocol));
        return Err(PlotterError::Transport(error.to_string()));
    }
    if let Err(error) = transport.flush() {
        let _ = transport.park(pen_up_command(profile.protocol));
        return Err(PlotterError::Transport(error.to_string()));
    }
    Ok(())
}

fn encode_polyline(
    profile: &CutterProfile,
    polyline: &Polyline,
    out: &mut String,
) -> Result<(), PlotterError> {
    if polyline.points.len() < 2 {
        return Err(PlotterError::DegeneratePolyline);
    }

    let first = polyline.points[0];
    let (first_x, first_y) = point_to_units(profile, first)?;
    let _ = write!(out, "PU{first_x},{first_y};");

    let mut last = first;
    for point in &polyline.points[1..] {
        let (x, y) = point_to_units(profile, *point)?;
        let _ = write!(out, "PD{x},{y};");
        last = *point;
    }

    if polyline.closed && !last.approx_eq(first) {
        let (x, y) = point_to_units(profile, first)?;
        let _ = write!(out, "PD{x},{y};");
    }

    out.push_str("PU;");
    Ok(())
}

fn validate_force(profile: &CutterProfile, force_gf: u16) -> Result<(), PlotterError> {
    if !(profile.min_force_gf..=profile.max_force_gf).contains(&force_gf) {
        return Err(PlotterError::ForceOutOfRange {
            force_gf,
            min: profile.min_force_gf,
            max: profile.max_force_gf,
        });
    }
    Ok(())
}

fn validate_speed(profile: &CutterProfile, speed_mm_s: u16) -> Result<u16, PlotterError> {
    const MIN_SPEED_MM_S: u16 = 10;

    if speed_mm_s < MIN_SPEED_MM_S || speed_mm_s > profile.max_speed_mm_s {
        return Err(PlotterError::SpeedOutOfRange {
            speed_mm_s,
            min: MIN_SPEED_MM_S,
            max: profile.max_speed_mm_s,
        });
    }
    if !speed_mm_s.is_multiple_of(10) {
        return Err(PlotterError::SpeedNotWholeCm { speed_mm_s });
    }
    Ok(speed_mm_s / 10)
}

fn point_to_units(profile: &CutterProfile, point: Point) -> Result<(i32, i32), PlotterError> {
    Ok((
        coordinate_to_units(point.x, profile.units_per_mm)?,
        coordinate_to_units(point.y, profile.units_per_mm)?,
    ))
}

fn coordinate_to_units(value: f32, units_per_mm: u32) -> Result<i32, PlotterError> {
    if !value.is_finite() {
        return Err(PlotterError::NonFiniteCoordinate);
    }

    let scaled = f64::from(value) * f64::from(units_per_mm);
    let rounded = scaled.round();
    if !rounded.is_finite() || rounded < f64::from(i32::MIN) || rounded > f64::from(i32::MAX) {
        return Err(PlotterError::CoordinateOverflow);
    }
    Ok(rounded as i32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::{BladeOffset, CAMM1_CM24, CutterSettings};
    use crate::transport::MockTransport;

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

    fn square_job() -> CutJob {
        CutJob::new(vec![square()], CutterSettings::new(80, 100))
    }

    #[test]
    fn cm24_profile_has_the_expected_limits() {
        assert_eq!(CAMM1_CM24.id, "roland-camm1-cm24");
        assert_eq!(CAMM1_CM24.display_name, "Roland CAMM-1 CM-24");
        assert_eq!(CAMM1_CM24.units_per_mm, 40);
        assert_eq!(CAMM1_CM24.max_media_width_mm, 584.0);
        assert_eq!(CAMM1_CM24.max_media_length_mm, 24_998.0);
        assert_eq!(CAMM1_CM24.min_force_gf, 30);
        assert_eq!(CAMM1_CM24.max_force_gf, 200);
        assert_eq!(CAMM1_CM24.max_speed_mm_s, 400);
        assert_eq!(CAMM1_CM24.default_settings(), CutterSettings::new(80, 100));
    }

    #[test]
    fn encodes_force_speed_and_a_closed_square() {
        let stream = encode_job(&CAMM1_CM24, &square_job()).expect("square job should encode");

        assert_eq!(
            stream,
            "IN;PU;SP1;!FS80;VS10;PA;PU400,400;PD800,400;PD800,800;PD400,800;PD400,400;PU;"
        );
    }

    #[test]
    fn a_pnc_900_job_selects_the_tool_with_st_and_sends_no_force() {
        let stream = encode_job(&crate::PNC900, &square_job()).expect("square job should encode");

        assert_eq!(
            stream,
            "IN;PU;!ST0;VS10;PA;PU400,400;PD800,400;PD800,800;PD400,800;PD400,400;PU;"
        );
    }

    #[test]
    fn a_job_selects_its_tool_station_in_the_header() {
        let profile = CutterProfile {
            limits: crate::CutterLimits {
                tool_stations: 2,
                ..CAMM1_CM24.limits
            },
            ..CAMM1_CM24
        };
        let job = square_job().with_tool_station(2);

        let stream = encode_job(&profile, &job).expect("station 2 should encode");

        assert!(stream.starts_with("IN;PU;SP2;!FS80;"));
    }

    #[test]
    fn a_camm_gl3_profile_selects_its_tool_station_with_st() {
        let profile = CutterProfile {
            limits: crate::CutterLimits {
                tool_stations: 2,
                ..CAMM1_CM24.limits
            },
            tool_commands: ToolCommands::Station,
            ..CAMM1_CM24
        };
        let job = square_job().with_tool_station(2);

        let stream = encode_job(&profile, &job).expect("station 2 should encode");

        assert!(
            stream.starts_with("IN;PU;!ST1;VS10;PA;"),
            "unexpected header: {stream}"
        );
        assert!(
            !stream.contains("!FS"),
            "force should not be sent: {stream}"
        );
        assert!(!stream.contains("SP"), "SP should not be sent: {stream}");
    }

    #[test]
    fn a_camm_gl3_profile_numbers_the_first_station_zero() {
        let profile = CutterProfile {
            tool_commands: ToolCommands::Station,
            ..CAMM1_CM24
        };

        let stream = encode_job(&profile, &square_job()).expect("station 1 should encode");

        assert!(
            stream.starts_with("IN;PU;!ST0;VS10;PA;"),
            "unexpected header: {stream}"
        );
    }

    #[test]
    fn a_held_profile_energises_and_releases_its_motors() {
        let profile = CutterProfile {
            motor_hold: true,
            ..CAMM1_CM24
        };
        let job = square_job().with_passes(2);

        let stream = encode_job(&profile, &job).expect("a held job should encode");

        assert!(
            stream.starts_with("IN;PU;!MC;SP1;!FS80;"),
            "unexpected header: {stream}"
        );
        assert!(
            stream.ends_with("!MC0;"),
            "the job should release its motors: {stream}"
        );

        let chunks = encode_job_chunks(&profile, &job).expect("the held job should chunk");
        assert_eq!(chunks.len(), 3, "a header and one chunk per path");
        assert!(
            chunks[2].ends_with("!MC0;"),
            "the release rides the last path"
        );
        assert!(
            !chunks[1].contains("!MC0;"),
            "no path before the last releases the motors"
        );
    }

    #[test]
    fn an_opted_in_profile_turns_the_firmware_blade_offset_off() {
        let host = CutterProfile {
            blade_offset: BladeOffset::Host,
            ..CAMM1_CM24
        };
        let stream = encode_job(&host, &square_job()).expect("job should encode");
        assert!(
            stream.starts_with("IN;PU;!ZO0;SP1;!FS80;"),
            "unexpected header: {stream}"
        );

        let station = CutterProfile {
            tool_commands: ToolCommands::Station,
            blade_offset: BladeOffset::Host,
            ..CAMM1_CM24
        };
        let stream = encode_job(&station, &square_job()).expect("job should encode");
        assert!(
            stream.starts_with("IN;PU;!ZO0;!ST0;"),
            "unexpected header: {stream}"
        );

        let offset_and_hold = CutterProfile {
            blade_offset: BladeOffset::Host,
            motor_hold: true,
            ..CAMM1_CM24
        };
        let stream = encode_job(&offset_and_hold, &square_job()).expect("job should encode");
        assert!(
            stream.starts_with("IN;PU;!ZO0;!MC;SP1;"),
            "unexpected header: {stream}"
        );
    }

    #[test]
    fn no_other_profile_ever_sends_a_blade_offset_command() {
        for profile in crate::CUTTER_PROFILES {
            assert_eq!(profile.blade_offset_command(), None, "{}", profile.id);
            let stream = encode_job(profile, &square_job()).expect("built-in should encode");
            assert!(
                !stream.contains("!ZO"),
                "{} sent a blade offset: {stream}",
                profile.id
            );
        }

        // A profile that asks for the host offset still sends nothing when
        // its stream is not HP-GL, because `!ZO` belongs to that dialect.
        for protocol in [Protocol::Gpgl, Protocol::Dmpl] {
            let profile = CutterProfile {
                protocol,
                blade_offset: BladeOffset::Host,
                ..CAMM1_CM24
            };
            assert_eq!(profile.blade_offset_command(), None, "{protocol:?}");
            let stream = encode_protocol(protocol, &profile, &square_job())
                .expect("non-HP-GL job should encode");
            assert!(!stream.contains("!ZO"), "{protocol:?} stream: {stream}");
        }
    }

    #[test]
    fn rejects_a_tool_station_outside_the_profile() {
        let job = square_job().with_tool_station(2);
        let error = encode_job(&CAMM1_CM24, &job).expect_err("station 2 should fail");

        assert_eq!(
            error,
            PlotterError::ToolStationOutOfRange { station: 2, max: 1 }
        );
    }

    #[test]
    fn rejects_force_outside_the_profile() {
        let job = CutJob::new(vec![square()], CutterSettings::new(29, 100));
        let error = encode_job(&CAMM1_CM24, &job).expect_err("low force should fail");

        assert!(matches!(
            error,
            PlotterError::ForceOutOfRange {
                force_gf: 29,
                min: 30,
                max: 200
            }
        ));
    }

    #[test]
    fn rejects_speed_that_is_not_a_whole_centimetre_per_second() {
        let job = CutJob::new(vec![square()], CutterSettings::new(80, 105));
        let error = encode_job(&CAMM1_CM24, &job).expect_err("fractional cm/s should fail");

        assert!(matches!(
            error,
            PlotterError::SpeedNotWholeCm { speed_mm_s: 105 }
        ));
    }

    #[test]
    fn rejects_an_empty_job() {
        let job = CutJob::new(Vec::new(), CutterSettings::new(80, 100));
        assert_eq!(encode_job(&CAMM1_CM24, &job), Err(PlotterError::EmptyJob));
    }

    #[test]
    fn mock_transport_receives_the_complete_stream() {
        let job = square_job();
        let expected = encode_job(&CAMM1_CM24, &job).expect("square job should encode");
        let mut transport = MockTransport::default();

        send_job(&CAMM1_CM24, &job, &mut transport).expect("mock send should succeed");

        assert_eq!(transport.written, expected.as_bytes());
        assert_eq!(transport.flush_count, 1);
    }

    #[test]
    fn mock_transport_failure_is_reported() {
        let job = square_job();
        let mut transport = MockTransport {
            fail: true,
            ..MockTransport::default()
        };

        let error = send_job(&CAMM1_CM24, &job, &mut transport)
            .expect_err("failing transport should return an error");

        assert!(matches!(
            error,
            PlotterError::Transport(message) if message.contains("mock transport failure")
        ));
    }

    #[test]
    fn chunks_keep_a_header_and_one_polyline_each() {
        let job = CutJob::new(vec![square(), square()], CutterSettings::new(80, 100));
        let chunks = encode_job_chunks(&CAMM1_CM24, &job).expect("square job should encode");

        assert_eq!(chunks.len(), 3);
        assert_eq!(chunks[0], "IN;PU;SP1;!FS80;VS10;PA;");
        assert_eq!(chunks.concat(), encode_job(&CAMM1_CM24, &job).unwrap());
    }
}

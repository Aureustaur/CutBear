//! Byte-exact cutter protocol fixtures shared by every sender.

use cutbear_core::{
    CAMM1_CM24, CutJob, CutterLimits, CutterProfile, CutterSettings, Point, Polyline, Protocol,
    Transport, encode_job, encode_protocol, send_job,
};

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

fn two_pass_job() -> CutJob {
    CutJob::new(vec![square()], CutterSettings::new(80, 100)).with_passes(2)
}

fn half_scale_profile() -> CutterProfile {
    CutterProfile {
        id: "conformance-half-scale",
        display_name: "Conformance half scale",
        limits: CutterLimits {
            units_per_mm: 20,
            ..CAMM1_CM24.limits
        },
        serial: CAMM1_CM24.serial,
        protocol: Protocol::Hpgl,
        tool_commands: cutbear_core::profile::ToolCommands::SpAndForce,
        blade_offset: cutbear_core::profile::BladeOffset::Firmware,
        motor_hold: false,
        setup_note: "",
        status_query: None,
    }
}

#[test]
fn hpgl_starts_with_a_pen_up_and_has_exact_closed_path_passes() {
    let stream = encode_protocol(Protocol::Hpgl, &CAMM1_CM24, &two_pass_job()).unwrap();
    let path = "PU400,400;PD800,400;PD800,800;PD400,800;PD400,400;PU;";

    assert_eq!(stream, format!("IN;PU;SP1;!FS80;VS10;PA;{path}{path}"));
    assert!(stream.starts_with("IN;PU;"));
}

#[test]
fn hpgl_scales_coordinates_from_the_profile() {
    let stream = encode_job(&half_scale_profile(), &two_pass_job()).unwrap();
    let path = "PU200,200;PD400,200;PD400,400;PD200,400;PD200,200;PU;";

    assert_eq!(stream, format!("IN;PU;SP1;!FS80;VS10;PA;{path}{path}"));
}

#[test]
fn gpgl_has_exact_closed_path_passes_and_park() {
    let stream = encode_protocol(Protocol::Gpgl, &CAMM1_CM24, &two_pass_job()).unwrap();
    let path = "M100,100\u{3}D100,200\u{3}D200,200\u{3}D200,100\u{3}D100,100\u{3}";

    assert_eq!(stream, format!("!3\u{3}{path}{path}M300,0\u{3}"));
}

#[test]
fn dmpl_has_exact_closed_path_passes_and_park() {
    let stream = encode_protocol(Protocol::Dmpl, &CAMM1_CM24, &two_pass_job()).unwrap();
    let path = "U394,394,D787,394,D787,787,D394,787,D394,394,";

    assert_eq!(stream, format!(";:HAL0EC1P0,{path}{path}P0,U0,0,Z "));
}

#[derive(Default)]
struct ChunkedTransport {
    written: Vec<u8>,
    flushes: usize,
    chunk_size: usize,
}

impl Transport for ChunkedTransport {
    type Error = String;

    fn write_all(&mut self, bytes: &[u8]) -> Result<(), Self::Error> {
        for chunk in bytes.chunks(self.chunk_size.max(1)) {
            self.written.extend_from_slice(chunk);
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<(), Self::Error> {
        self.flushes += 1;
        Ok(())
    }
}

#[test]
fn chunked_writes_arrive_in_order() {
    let job = two_pass_job();
    let expected = encode_job(&CAMM1_CM24, &job).unwrap();
    let mut transport = ChunkedTransport {
        chunk_size: 3,
        ..ChunkedTransport::default()
    };

    send_job(&CAMM1_CM24, &job, &mut transport).unwrap();

    assert_eq!(transport.written, expected.as_bytes());
    assert_eq!(transport.flushes, 1);
}

struct PartialFailureTransport {
    written: Vec<u8>,
    writes: usize,
    parked: bool,
}

impl Transport for PartialFailureTransport {
    type Error = String;

    fn write_all(&mut self, bytes: &[u8]) -> Result<(), Self::Error> {
        self.writes += 1;
        if self.writes == 1 {
            return Err("cut stream broke after the first write".to_string());
        }
        self.written.extend_from_slice(bytes);
        Ok(())
    }

    fn flush(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn park(&mut self, command: Option<&'static [u8]>) -> Result<(), Self::Error> {
        self.parked = true;
        if let Some(command) = command {
            self.write_all(command)?;
        }
        self.flush()
    }
}

#[test]
fn a_failed_stream_is_followed_by_a_park_attempt() {
    let job = two_pass_job();
    let mut transport = PartialFailureTransport {
        written: Vec::new(),
        writes: 0,
        parked: false,
    };

    let error = send_job(&CAMM1_CM24, &job, &mut transport).unwrap_err();

    assert!(error.to_string().contains("cut stream broke"));
    assert!(transport.parked);
    assert_eq!(transport.written, b"PU;");
}

#[test]
fn a_failed_gpgl_stream_is_not_sent_an_hpgl_park() {
    let mut profile = CAMM1_CM24;
    profile.protocol = Protocol::Gpgl;
    let mut transport = PartialFailureTransport {
        written: Vec::new(),
        writes: 0,
        parked: false,
    };

    let error = send_job(&profile, &two_pass_job(), &mut transport).unwrap_err();

    assert!(error.to_string().contains("cut stream broke"));
    assert!(transport.parked);
    assert!(
        transport.written.is_empty(),
        "a GP-GL stop lifts only and never writes a foreign HP-GL command"
    );
}

#[test]
fn successful_sends_park_only_inside_the_encoded_stream() {
    let job = two_pass_job();
    let expected = encode_job(&CAMM1_CM24, &job).unwrap();
    let mut transport = ChunkedTransport {
        chunk_size: 7,
        ..ChunkedTransport::default()
    };

    send_job(&CAMM1_CM24, &job, &mut transport).unwrap();

    assert_eq!(transport.written, expected.as_bytes());
    assert_eq!(
        String::from_utf8_lossy(&transport.written)
            .matches("PU;")
            .count(),
        3
    );
}

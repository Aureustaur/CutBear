//! The recorded-session corpus replays exactly and matches the encoders.

use cutbear_core::{
    CAMM1_CM24, CutJob, CutterSettings, MockTransport, Point, Polyline, Protocol, SessionCapture,
    encode_protocol,
};

const HPGL: &str = include_str!("../../compatibility/captures/hpgl-square.capture");
const GPGL: &str = include_str!("../../compatibility/captures/gpgl-square.capture");
const DMPL: &str = include_str!("../../compatibility/captures/dmpl-square.capture");

fn square_job() -> CutJob {
    CutJob::new(
        vec![Polyline {
            points: vec![
                Point::new(10.0, 10.0),
                Point::new(20.0, 10.0),
                Point::new(20.0, 20.0),
                Point::new(10.0, 20.0),
            ],
            closed: true,
        }],
        CutterSettings::new(80, 100),
    )
}

#[test]
fn every_corpus_capture_replays_its_exact_bytes() {
    for source in [HPGL, GPGL, DMPL] {
        let capture = SessionCapture::parse(source).expect("the corpus capture parses");
        let mut transport = MockTransport::default();

        capture
            .replay(&mut transport)
            .expect("the corpus replay succeeds");

        assert_eq!(transport.written, capture.stream.as_bytes());
        assert_eq!(transport.flush_count, 1);
    }
}

#[test]
fn every_corpus_capture_matches_the_encoder_for_its_dialect() {
    let job = square_job();
    for (source, protocol) in [
        (HPGL, Protocol::Hpgl),
        (GPGL, Protocol::Gpgl),
        (DMPL, Protocol::Dmpl),
    ] {
        let capture = SessionCapture::parse(source).expect("the corpus capture parses");
        let expected = encode_protocol(protocol, &CAMM1_CM24, &job).expect("the job encodes");

        assert_eq!(capture.protocol, protocol);
        assert_eq!(capture.profile_id, format!("corpus-{}", protocol.key()));
        assert_eq!(capture.settings, CutterSettings::new(80, 100));
        assert_eq!(capture.passes, 1);
        assert_eq!(capture.stream, expected);
    }
}

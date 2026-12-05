//! The recorded-session corpus replays exactly and matches the encoders.

use cutbear_core::{
    CAMM1_CM24, CaptureFlow, CutJob, CutterSettings, MockTransport, Point, Polyline, Protocol,
    SessionCapture, encode_protocol,
};

const HPGL: &str = include_str!("../../compatibility/captures/hpgl-square.capture");
const GPGL: &str = include_str!("../../compatibility/captures/gpgl-square.capture");
const DMPL: &str = include_str!("../../compatibility/captures/dmpl-square.capture");
const MULTIPASS: &str = include_str!("../../compatibility/captures/hpgl-multipass.capture");
const SCORE_FLOW: &str = include_str!("../../compatibility/captures/hpgl-score-flow.capture");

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

fn score_job() -> CutJob {
    CutJob::new(
        vec![Polyline {
            points: vec![Point::new(0.0, 10.0), Point::new(30.0, 10.0)],
            closed: false,
        }],
        CutterSettings::new(30, 60),
    )
}

#[test]
fn every_corpus_capture_replays_its_exact_bytes() {
    for source in [HPGL, GPGL, DMPL, MULTIPASS, SCORE_FLOW] {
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

#[test]
fn the_multipass_capture_repeats_the_path() {
    let capture = SessionCapture::parse(MULTIPASS).expect("the multipass capture parses");
    let mut job = square_job();
    job.passes = 2;
    let expected = encode_protocol(Protocol::Hpgl, &CAMM1_CM24, &job).expect("the job encodes");

    assert_eq!(capture.passes, 2);
    assert_eq!(capture.flow, CaptureFlow::Cut);
    assert_eq!(capture.stream, expected);
}

#[test]
fn the_score_flow_capture_scores_before_it_cuts() {
    let capture = SessionCapture::parse(SCORE_FLOW).expect("the score flow capture parses");
    let expected = encode_protocol(Protocol::Hpgl, &CAMM1_CM24, &score_job())
        .expect("the score encodes")
        + &encode_protocol(Protocol::Hpgl, &CAMM1_CM24, &square_job())
            .expect("the outline encodes");

    assert_eq!(capture.flow, CaptureFlow::ScoreThenCut);
    assert_eq!(capture.score, Some(CutterSettings::new(30, 60)));
    assert_eq!(capture.settings, CutterSettings::new(80, 100));
    assert_eq!(capture.passes, 1);
    assert_eq!(capture.stream, expected);
}

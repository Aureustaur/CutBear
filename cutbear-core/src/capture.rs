//! Recorded cutter sessions for capture and replay.
//!
//! A capture stores the profile metadata, tool settings, serial settings, and
//! the exact command stream that was sent. It is plain text so a corpus can be
//! reviewed in a diff, and control bytes are escaped so GP-GL's ETX and DMPL's
//! stream survive a byte-exact round trip.
//!
//! ```text
//! # CutBear recorded cutter session.
//! version = 1
//! profile = roland-camm1-cm24
//! name = Roland CAMM-1 CM-24
//! protocol = hpgl
//! force_gf = 80
//! speed_mm_s = 100
//! passes = 1
//! flow = score+cut
//! score_force_gf = 30
//! score_speed_mm_s = 60
//! baud_rate = 9600
//! parity = none
//! stop_bits = 1
//! flow_control = rts_cts
//! write_timeout_ms = 2000
//! bytes = 60
//! ---
//! IN;PU;SP1;!FS80;VS10;PA;PU400,400;PD800,400;...
//! ```
//!
//! The stream line is escaped: `\\` is a backslash, `\n`, `\r`, and `\t` are
//! control characters, and `\xNN` is one byte. Everything after the `---` line
//! belongs to the stream, so a comment marker in a command cannot truncate it.
//! Replay writes those bytes unchanged; it never re-encodes the job.
//!
//! A `flow = score+cut` capture holds the score job's stream followed by its
//! outline's stream, with both score settings in the header. `passes` describes
//! the outline. A cut capture omits both settings.
//!
//! [`SessionCapture::from_jobs`] builds a capture from the jobs a sender would
//! run. The app's Save Capture... action uses it without opening a port.

use std::fmt;

use crate::model::CutJob;
use crate::profile::{CutterProfile, CutterSettings};
use crate::protocols::{Protocol, ProtocolError, encode_protocol};
use crate::serial::{SerialConfig, SerialFlowControl, SerialParity};
use crate::transport::{Transport, pen_up_command};

/// Version written by this build.
pub const CAPTURE_VERSION: u32 = 1;

/// Line that separates the header from the escaped stream.
pub const CAPTURE_HEADER_END: &str = "---";

/// What a captured stream contains.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CaptureFlow {
    /// One cut job.
    #[default]
    Cut,
    /// A score job followed by its outline on the same loaded media.
    ScoreThenCut,
}

impl CaptureFlow {
    /// Stable key used by the capture header.
    pub const fn key(self) -> &'static str {
        match self {
            Self::Cut => "cut",
            Self::ScoreThenCut => "score+cut",
        }
    }

    /// Parses a flow key.
    pub fn from_key(key: &str) -> Option<Self> {
        match key.trim().to_ascii_lowercase().as_str() {
            "cut" => Some(Self::Cut),
            "score+cut" | "score_then_cut" => Some(Self::ScoreThenCut),
            _ => None,
        }
    }
}

/// One recorded cutter session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionCapture {
    /// Stable profile id the machine was selected by.
    pub profile_id: String,
    /// Human-readable profile name at capture time.
    pub profile_name: String,
    /// Command dialect that produced the stream.
    pub protocol: Protocol,
    /// Force and speed carried by the captured job.
    pub settings: CutterSettings,
    /// Number of passes the job requested.
    pub passes: u8,
    /// What the captured stream contains.
    pub flow: CaptureFlow,
    /// Score force and speed when the flow starts with a score job.
    pub score: Option<CutterSettings>,
    /// Serial settings needed to replay the stream on that machine.
    pub serial: SerialConfig,
    /// Exact command stream that was sent.
    pub stream: String,
}

impl SessionCapture {
    /// Records a job, its profile, and its encoded stream.
    pub fn new(profile: &CutterProfile, job: &CutJob, stream: String) -> Self {
        Self {
            profile_id: profile.id.to_string(),
            profile_name: profile.display_name.to_string(),
            protocol: profile.protocol,
            settings: job.settings,
            passes: job.passes.clamp(1, 10),
            flow: CaptureFlow::Cut,
            score: None,
            serial: profile.serial,
            stream,
        }
    }

    /// Builds a capture from the jobs a send would run, in order.
    ///
    /// Every job is encoded with the profile's dialect and concatenated, so the
    /// recorded stream is exactly what the sender writes. When `score` is set
    /// and there is more than one job, the first stream is a score job and the
    /// last is its outline; a single job stays a cut capture.
    pub fn from_jobs(
        profile: &CutterProfile,
        jobs: &[CutJob],
        score: Option<CutterSettings>,
    ) -> Result<Self, ProtocolError> {
        let Some(outline) = jobs.last() else {
            return Err(ProtocolError::EmptyJob);
        };
        let mut stream = String::new();
        for job in jobs {
            stream.push_str(&encode_protocol(profile.protocol, profile, job)?);
        }
        let capture = Self::new(profile, outline, stream);
        Ok(match score {
            Some(score) if jobs.len() > 1 => capture.with_score(score),
            _ => capture,
        })
    }

    /// Marks the capture as a score job followed by its outline.
    pub fn with_score(mut self, score: CutterSettings) -> Self {
        self.flow = CaptureFlow::ScoreThenCut;
        self.score = Some(score);
        self
    }

    /// The capture file text, including the escaped stream.
    pub fn write(&self) -> String {
        let mut out = String::from("# CutBear recorded cutter session.\n");
        out.push_str(&format!("version = {CAPTURE_VERSION}\n"));
        out.push_str(&format!("profile = {}\n", self.profile_id));
        out.push_str(&format!("name = {}\n", self.profile_name));
        out.push_str(&format!("protocol = {}\n", self.protocol.key()));
        out.push_str(&format!("force_gf = {}\n", self.settings.force_gf));
        out.push_str(&format!("speed_mm_s = {}\n", self.settings.speed_mm_s));
        out.push_str(&format!("passes = {}\n", self.passes));
        if self.flow != CaptureFlow::Cut {
            out.push_str(&format!("flow = {}\n", self.flow.key()));
        }
        if let Some(score) = self.score {
            out.push_str(&format!("score_force_gf = {}\n", score.force_gf));
            out.push_str(&format!("score_speed_mm_s = {}\n", score.speed_mm_s));
        }
        out.push_str(&format!("baud_rate = {}\n", self.serial.baud_rate));
        out.push_str(&format!("parity = {}\n", parity_key(self.serial.parity)));
        out.push_str(&format!("stop_bits = {}\n", self.serial.stop_bits));
        out.push_str(&format!(
            "flow_control = {}\n",
            flow_control_key(self.serial.flow_control)
        ));
        out.push_str(&format!(
            "write_timeout_ms = {}\n",
            self.serial.write_timeout.as_millis()
        ));
        out.push_str(&format!("bytes = {}\n", self.stream.len()));
        out.push_str(CAPTURE_HEADER_END);
        out.push('\n');
        out.push_str(&escape_stream(&self.stream));
        out.push('\n');
        out
    }

    /// Parses a capture file. Unknown keys are ignored so a newer capture
    /// still loads, and a bad value names its key and line.
    pub fn parse(source: &str) -> Result<Self, CaptureError> {
        let mut version = None;
        let mut profile = None;
        let mut name = None;
        let mut protocol = None;
        let mut force = None;
        let mut speed = None;
        let mut passes = None;
        let mut flow = None;
        let mut score_force = None;
        let mut score_speed = None;
        let mut baud_rate = None;
        let mut parity = None;
        let mut stop_bits = None;
        let mut flow_control = None;
        let mut write_timeout_ms = None;
        let mut bytes = None;
        let mut stream = None;
        let mut stream_line = 0;
        let mut in_stream = false;

        for (index, raw) in source.lines().enumerate() {
            let line_number = index + 1;
            if in_stream {
                let line = raw.trim_end_matches('\r');
                if line.is_empty() {
                    continue;
                }
                if stream.is_some() {
                    return Err(CaptureError::Malformed { line: line_number });
                }
                stream = Some(unescape_stream(line, line_number)?);
                stream_line = line_number;
                continue;
            }
            let line = raw.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            if line == CAPTURE_HEADER_END {
                in_stream = true;
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                return Err(CaptureError::Malformed { line: line_number });
            };
            let key = key.trim().to_ascii_lowercase();
            let value = value.trim();
            if value.is_empty() {
                return Err(CaptureError::Malformed { line: line_number });
            }
            match key.as_str() {
                "version" => {
                    version = Some(number::<u32>("version", value, line_number)?);
                }
                "profile" => profile = Some(value.to_string()),
                "name" => name = Some(value.to_string()),
                "protocol" => {
                    protocol = Some(Protocol::from_key(value).ok_or_else(|| {
                        CaptureError::NotAChoice {
                            key: "protocol",
                            value: value.to_string(),
                            line: line_number,
                        }
                    })?);
                }
                "force_gf" => force = Some(number::<u16>("force_gf", value, line_number)?),
                "speed_mm_s" => speed = Some(number::<u16>("speed_mm_s", value, line_number)?),
                "passes" => {
                    let value: u8 = number("passes", value, line_number)?;
                    if !(1..=10).contains(&value) {
                        return Err(CaptureError::OutOfRange { key: "passes" });
                    }
                    passes = Some(value);
                }
                "flow" => {
                    flow = Some(CaptureFlow::from_key(value).ok_or_else(|| {
                        CaptureError::NotAChoice {
                            key: "flow",
                            value: value.to_string(),
                            line: line_number,
                        }
                    })?);
                }
                "score_force_gf" => {
                    score_force = Some(number::<u16>("score_force_gf", value, line_number)?);
                }
                "score_speed_mm_s" => {
                    score_speed = Some(number::<u16>("score_speed_mm_s", value, line_number)?);
                }
                "baud_rate" => baud_rate = Some(number::<u32>("baud_rate", value, line_number)?),
                "parity" => {
                    parity = Some(SerialParity::from_key(value).ok_or_else(|| {
                        CaptureError::NotAChoice {
                            key: "parity",
                            value: value.to_string(),
                            line: line_number,
                        }
                    })?);
                }
                "stop_bits" => stop_bits = Some(number::<u8>("stop_bits", value, line_number)?),
                "flow_control" => {
                    flow_control = Some(SerialFlowControl::from_key(value).ok_or_else(|| {
                        CaptureError::NotAChoice {
                            key: "flow_control",
                            value: value.to_string(),
                            line: line_number,
                        }
                    })?);
                }
                "write_timeout_ms" => {
                    write_timeout_ms = Some(number::<u64>("write_timeout_ms", value, line_number)?);
                }
                "bytes" => bytes = Some(number::<usize>("bytes", value, line_number)?),
                _ => {}
            }
        }

        let Some(version) = version else {
            return Err(CaptureError::Missing { key: "version" });
        };
        if version != CAPTURE_VERSION {
            return Err(CaptureError::UnknownVersion { version });
        }
        let profile_id = required(profile, "profile")?;
        let profile_name = required(name, "name")?;
        let protocol = required(protocol, "protocol")?;
        let force = required(force, "force_gf")?;
        let speed = required(speed, "speed_mm_s")?;
        let passes = required(passes, "passes")?;
        let flow = flow.unwrap_or_default();
        let score = match flow {
            CaptureFlow::Cut => {
                if score_force.is_some() {
                    return Err(CaptureError::Unexpected {
                        key: "score_force_gf",
                    });
                }
                if score_speed.is_some() {
                    return Err(CaptureError::Unexpected {
                        key: "score_speed_mm_s",
                    });
                }
                None
            }
            CaptureFlow::ScoreThenCut => Some(CutterSettings::new(
                required(score_force, "score_force_gf")?,
                required(score_speed, "score_speed_mm_s")?,
            )),
        };
        let baud_rate = required(baud_rate, "baud_rate")?;
        let parity = required(parity, "parity")?;
        let flow_control = required(flow_control, "flow_control")?;
        let write_timeout_ms = required(write_timeout_ms, "write_timeout_ms")?;
        let stop_bits = stop_bits.unwrap_or(1);
        if !(1..=2).contains(&stop_bits) {
            return Err(CaptureError::OutOfRange { key: "stop_bits" });
        }
        let Some(stream) = stream else {
            return Err(CaptureError::MissingStream {
                line: stream_line.max(1),
            });
        };
        if let Some(declared) = bytes
            && declared != stream.len()
        {
            return Err(CaptureError::LengthMismatch {
                declared,
                actual: stream.len(),
            });
        }

        Ok(Self {
            profile_id,
            profile_name,
            protocol,
            settings: CutterSettings::new(force, speed),
            passes,
            flow,
            score,
            serial: SerialConfig {
                baud_rate,
                parity,
                stop_bits,
                flow_control,
                write_timeout: std::time::Duration::from_millis(write_timeout_ms),
            },
            stream,
        })
    }

    /// Writes the recorded bytes unchanged and flushes them.
    ///
    /// A transport failure attempts the dialect's pen-up before returning the
    /// error, so a replay cannot leave the blade down.
    pub fn replay<T: Transport>(&self, transport: &mut T) -> Result<(), CaptureError> {
        if let Err(error) = transport.write_all(self.stream.as_bytes()) {
            let _ = transport.park(pen_up_command(self.protocol));
            return Err(CaptureError::Transport(error.to_string()));
        }
        transport
            .flush()
            .map_err(|error| CaptureError::Transport(error.to_string()))
    }
}

fn required<T>(value: Option<T>, key: &'static str) -> Result<T, CaptureError> {
    value.ok_or(CaptureError::Missing { key })
}

fn number<T>(key: &'static str, value: &str, line: usize) -> Result<T, CaptureError>
where
    T: std::str::FromStr,
{
    value
        .parse::<T>()
        .map_err(|_| CaptureError::NotANumber { key, line })
}

fn parity_key(parity: SerialParity) -> &'static str {
    match parity {
        SerialParity::None => "none",
        SerialParity::Even => "even",
        SerialParity::Odd => "odd",
    }
}

fn flow_control_key(flow_control: SerialFlowControl) -> &'static str {
    match flow_control {
        SerialFlowControl::None => "none",
        SerialFlowControl::XonXoff => "xon_xoff",
        SerialFlowControl::RtsCts => "rts_cts",
    }
}

fn escape_stream(stream: &str) -> String {
    let mut out = String::with_capacity(stream.len());
    for byte in stream.bytes() {
        match byte {
            b'\\' => out.push_str("\\\\"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            b'\t' => out.push_str("\\t"),
            0x20..=0x7e => out.push(byte as char),
            _ => out.push_str(&format!("\\x{byte:02x}")),
        }
    }
    out
}

fn unescape_stream(source: &str, line: usize) -> Result<String, CaptureError> {
    let mut bytes = Vec::with_capacity(source.len());
    let mut chars = source.bytes().peekable();
    while let Some(byte) = chars.next() {
        if byte != b'\\' {
            bytes.push(byte);
            continue;
        }
        let Some(escape) = chars.next() else {
            return Err(CaptureError::BadEscape { line });
        };
        match escape {
            b'\\' => bytes.push(b'\\'),
            b'n' => bytes.push(b'\n'),
            b'r' => bytes.push(b'\r'),
            b't' => bytes.push(b'\t'),
            b'x' => {
                let Some(high) = chars.next().and_then(hex_value) else {
                    return Err(CaptureError::BadEscape { line });
                };
                let Some(low) = chars.next().and_then(hex_value) else {
                    return Err(CaptureError::BadEscape { line });
                };
                bytes.push(high * 16 + low);
            }
            _ => return Err(CaptureError::BadEscape { line }),
        }
    }
    String::from_utf8(bytes).map_err(|_| CaptureError::BadEscape { line })
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Why a capture could not be read or replayed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CaptureError {
    /// A header line is not `key = value`, or the body spans more than one line.
    Malformed {
        /// One-based line number.
        line: usize,
    },
    /// A required header key is missing.
    Missing {
        /// Lower-case key name.
        key: &'static str,
    },
    /// A numeric header value does not parse.
    NotANumber {
        /// Lower-case key name.
        key: &'static str,
        /// One-based line number.
        line: usize,
    },
    /// A choice header value is not one of the accepted names.
    NotAChoice {
        /// Lower-case key name.
        key: &'static str,
        /// The rejected value.
        value: String,
        /// One-based line number.
        line: usize,
    },
    /// The capture was written by a newer, unsupported format.
    UnknownVersion {
        /// Version found in the file.
        version: u32,
    },
    /// The capture has no `---` separator or no stream after it.
    MissingStream {
        /// Line where the stream should have started.
        line: usize,
    },
    /// A stream escape is incomplete or unknown.
    BadEscape {
        /// One-based line number.
        line: usize,
    },
    /// The declared byte count does not match the decoded stream.
    LengthMismatch {
        /// Byte count written in the header.
        declared: usize,
        /// Byte count decoded from the stream.
        actual: usize,
    },
    /// A numeric value is outside the range the recorder accepts.
    OutOfRange {
        /// Lower-case key name.
        key: &'static str,
    },
    /// A cut-only capture carries a key that belongs to a score flow.
    Unexpected {
        /// Lower-case key name.
        key: &'static str,
    },
    /// Writing the recorded stream failed.
    Transport(String),
}

impl fmt::Display for CaptureError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed { line } => write!(out, "line {line} is not a header line"),
            Self::Missing { key } => write!(out, "the capture has no {key}"),
            Self::NotANumber { key, line } => {
                write!(out, "line {line} has no number for {key}")
            }
            Self::NotAChoice { key, value, line } => {
                write!(out, "line {line} has an unknown {key} value {value}")
            }
            Self::UnknownVersion { version } => {
                write!(out, "capture version {version} is newer than this build")
            }
            Self::MissingStream { line } => {
                write!(
                    out,
                    "expected a stream after {CAPTURE_HEADER_END} near line {line}"
                )
            }
            Self::BadEscape { line } => write!(out, "line {line} has a bad stream escape"),
            Self::LengthMismatch { declared, actual } => {
                write!(
                    out,
                    "the capture declares {declared} bytes but the stream is {actual}"
                )
            }
            Self::OutOfRange { key } => write!(out, "{key} is outside the recorded range"),
            Self::Unexpected { key } => {
                write!(out, "a cut capture cannot carry {key}")
            }
            Self::Transport(message) => write!(out, "replay failed: {message}"),
        }
    }
}

impl std::error::Error for CaptureError {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Point, Polyline};
    use crate::profile::CAMM1_CM24;
    use crate::protocols::encode_protocol;
    use crate::transport::MockTransport;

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

    fn capture(protocol: Protocol) -> SessionCapture {
        let mut profile = CAMM1_CM24;
        profile.protocol = protocol;
        let job = square_job();
        let stream = encode_protocol(protocol, &profile, &job).expect("the job encodes");
        SessionCapture::new(&profile, &job, stream)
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

    fn score_flow() -> SessionCapture {
        let profile = CAMM1_CM24;
        let cut_job = square_job();
        let score =
            encode_protocol(Protocol::Hpgl, &profile, &score_job()).expect("the score encodes");
        let outline =
            encode_protocol(Protocol::Hpgl, &profile, &cut_job).expect("the outline encodes");

        SessionCapture::new(&profile, &cut_job, format!("{score}{outline}"))
            .with_score(CutterSettings::new(30, 60))
    }

    #[test]
    fn every_dialect_round_trips_through_the_capture_text() {
        for protocol in [Protocol::Hpgl, Protocol::Gpgl, Protocol::Dmpl] {
            let original = capture(protocol);
            let parsed = SessionCapture::parse(&original.write()).expect("the capture parses");

            assert_eq!(
                parsed, original,
                "{protocol:?} should survive the text format"
            );
        }
    }

    #[test]
    fn control_bytes_are_escaped_and_restored() {
        let gpgl = capture(Protocol::Gpgl);
        let text = gpgl.write();
        let body = text
            .split_once(CAPTURE_HEADER_END)
            .expect("the header ends")
            .1;

        assert!(body.contains("\\x03"), "GP-GL should escape ETX");
        assert!(!body.contains('\u{3}'), "GP-GL should not write raw ETX");

        for protocol in [Protocol::Hpgl, Protocol::Gpgl, Protocol::Dmpl] {
            let original = capture(protocol);
            assert_eq!(
                SessionCapture::parse(&original.write())
                    .expect("the capture parses")
                    .stream,
                original.stream
            );
        }
    }

    #[test]
    fn replay_writes_the_recorded_bytes_unchanged() {
        for protocol in [Protocol::Hpgl, Protocol::Gpgl, Protocol::Dmpl] {
            let original = capture(protocol);
            let mut transport = MockTransport::default();

            original.replay(&mut transport).expect("replay succeeds");

            assert_eq!(transport.written, original.stream.as_bytes());
            assert_eq!(transport.flush_count, 1);
        }
    }

    #[test]
    fn score_flows_round_trip_with_their_score_settings() {
        let original = score_flow();
        let parsed = SessionCapture::parse(&original.write()).expect("the flow parses");

        assert_eq!(parsed, original);
        assert_eq!(parsed.flow, CaptureFlow::ScoreThenCut);
        assert_eq!(parsed.score, Some(CutterSettings::new(30, 60)));
    }

    #[test]
    fn a_send_flow_builds_a_capture_in_send_order() {
        let built = SessionCapture::from_jobs(
            &CAMM1_CM24,
            &[score_job(), square_job()],
            Some(CutterSettings::new(30, 60)),
        )
        .expect("the flow capture builds");

        assert_eq!(built, score_flow());
        assert_eq!(built.flow, CaptureFlow::ScoreThenCut);
        assert_eq!(built.settings, CutterSettings::new(80, 100));
    }

    #[test]
    fn one_job_builds_a_cut_capture() {
        let built = SessionCapture::from_jobs(&CAMM1_CM24, &[square_job()], None)
            .expect("the cut capture builds");

        assert_eq!(built, capture(Protocol::Hpgl));
        assert_eq!(built.flow, CaptureFlow::Cut);
        assert_eq!(built.score, None);
    }

    #[test]
    fn score_settings_without_an_outline_stay_a_cut_capture() {
        let score = score_job();
        let built = SessionCapture::from_jobs(
            &CAMM1_CM24,
            std::slice::from_ref(&score),
            Some(score.settings),
        )
        .expect("the score capture builds");

        assert_eq!(built.flow, CaptureFlow::Cut);
        assert_eq!(built.settings, score.settings);
        assert_eq!(
            built.stream,
            encode_protocol(Protocol::Hpgl, &CAMM1_CM24, &score).expect("the score encodes")
        );
    }

    #[test]
    fn an_empty_job_list_is_refused() {
        assert_eq!(
            SessionCapture::from_jobs(&CAMM1_CM24, &[], None),
            Err(ProtocolError::EmptyJob)
        );
    }

    #[test]
    fn a_cut_capture_rejects_score_settings() {
        let text = capture(Protocol::Hpgl)
            .write()
            .replace("baud_rate", "score_force_gf = 30\nbaud_rate");

        assert!(matches!(
            SessionCapture::parse(&text),
            Err(CaptureError::Unexpected {
                key: "score_force_gf"
            })
        ));
    }

    #[test]
    fn a_score_flow_needs_both_score_settings() {
        let text = capture(Protocol::Hpgl).write().replace(
            "baud_rate",
            "flow = score+cut\nscore_force_gf = 30\nbaud_rate",
        );

        assert_eq!(
            SessionCapture::parse(&text),
            Err(CaptureError::Missing {
                key: "score_speed_mm_s"
            })
        );
    }

    #[test]
    fn a_failed_replay_attempts_the_dialects_pen_up() {
        let original = capture(Protocol::Hpgl);
        let mut transport = MockTransport {
            fail: true,
            ..MockTransport::default()
        };

        let error = original.replay(&mut transport).expect_err("failing replay");

        assert!(matches!(error, CaptureError::Transport(_)));
        assert!(transport.written.is_empty());
    }

    #[test]
    fn broken_captures_name_the_problem() {
        let original = capture(Protocol::Hpgl);
        let good = original.write();
        let wrong_length =
            good.replace(&format!("bytes = {}", original.stream.len()), "bytes = 999");

        assert_eq!(
            SessionCapture::parse("version = 1\nprotocol = hpgl\n"),
            Err(CaptureError::Missing { key: "profile" })
        );
        assert_eq!(
            SessionCapture::parse("version = 9\nprofile = a\nname = A\n"),
            Err(CaptureError::UnknownVersion { version: 9 })
        );
        assert_eq!(
            SessionCapture::parse("version = 1\nprofile = a\nname = A\nprotocol = klingon\n"),
            Err(CaptureError::NotAChoice {
                key: "protocol",
                value: "klingon".to_string(),
                line: 4
            })
        );
        assert!(matches!(
            SessionCapture::parse(
                "version = 1\nprofile = a\nname = A\nprotocol = hpgl\nforce_gf = heavy\n"
            ),
            Err(CaptureError::NotANumber {
                key: "force_gf",
                line: 5
            })
        ));
        assert!(matches!(
            SessionCapture::parse(&good.replace("force_gf = 80", "force_gf = 80\npasses = 0")),
            Err(CaptureError::OutOfRange { key: "passes" })
        ));
        assert!(matches!(
            SessionCapture::parse(&wrong_length),
            Err(CaptureError::LengthMismatch { declared: 999, .. })
        ));
        assert!(matches!(
            SessionCapture::parse(&good.replace("IN;PU;", "IN\\qPU;")),
            Err(CaptureError::BadEscape { .. })
        ));
        let without_stream = good
            .split_once(CAPTURE_HEADER_END)
            .expect("the capture has a header")
            .0;
        assert!(matches!(
            SessionCapture::parse(without_stream),
            Err(CaptureError::MissingStream { .. })
        ));
    }
}

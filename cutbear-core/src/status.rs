//! Live cutter status queries for profiles with a documented command.

/// A cutter's reported condition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CutterCondition {
    /// The buffer is empty and the cutter is not paused.
    Ready,
    /// The cutter still has data in its buffer.
    Cutting,
    /// The cutter reported an error or is paused.
    Fault(String),
}

impl CutterCondition {
    /// Short label shown in the CutBear panel.
    pub fn label(&self) -> &str {
        match self {
            Self::Ready => "ready",
            Self::Cutting => "cutting",
            Self::Fault(_) => "fault",
        }
    }
}

/// The documented CAMM-GL III remaining-buffer query.
///
/// `ESC.B` makes the cutter send back a decimal byte count: how much of its
/// I/O buffer is still free. `ESC.L` reports that buffer's size, which is 1024
/// bytes on a PNC-900.
pub const CAMM_GL3_BUFFER_QUERY: &[u8] = b"\x1b.B";

/// Size of the CAMM-GL III I/O buffer the query reports against.
pub const CAMM_GL3_BUFFER_BYTES: usize = 1024;

/// Parses the decimal response to [`CAMM_GL3_BUFFER_QUERY`].
///
/// The response is a decimal byte count terminated by a carriage return. Any
/// value above the documented buffer size is clamped to it, so a garbled or
/// oversized answer cannot make the sender believe in room the machine does
/// not have.
pub fn parse_remaining_buffer(response: &str) -> Result<usize, String> {
    let response = response.trim();
    let digits: String = response
        .chars()
        .take_while(|character| character.is_ascii_digit())
        .collect();
    if digits.is_empty() {
        return Err(format!("no remaining buffer in {response:?}"));
    }
    let bytes: usize = digits
        .parse()
        .map_err(|_| format!("invalid remaining buffer in {response:?}"))?;
    Ok(bytes.min(CAMM_GL3_BUFFER_BYTES))
}

/// The documented CAMM-GL III status commands.
///
/// `ESC.O` reports the buffer and pause state. `ESC.E` reports and clears an
/// RS-232C error code. Both responses are decimal values terminated by a
/// carriage return.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CutterStatusQuery {
    /// Buffer and pause status command.
    pub buffer_command: &'static [u8],
    /// RS-232C error code command.
    pub error_command: &'static [u8],
}

/// Status commands supported by the built-in CAMM-1 profiles.
pub const CAMM1_STATUS_QUERY: CutterStatusQuery = CutterStatusQuery {
    buffer_command: b"\x1b.O",
    error_command: b"\x1b.E",
};

/// Parses the two decimal responses from [`CAMM1_STATUS_QUERY`].
///
/// A non-zero RS-232C error is a fault. Otherwise, an empty buffer is ready
/// and a buffer with pending data is cutting. A paused cutter is a fault
/// because it will not resume without operator attention.
pub fn parse_camm1_status(buffer: &str, error: &str) -> Result<CutterCondition, String> {
    let error = parse_code(error, "error")?;
    if error != 0 {
        return Ok(CutterCondition::Fault(format!("error code {error}")));
    }
    let buffer = parse_code(buffer, "buffer")?;
    match buffer {
        8 => Ok(CutterCondition::Ready),
        0 => Ok(CutterCondition::Cutting),
        16 => Ok(CutterCondition::Fault(
            "paused with data in buffer".to_string(),
        )),
        24 => Ok(CutterCondition::Fault("paused".to_string())),
        code => Err(format!("unrecognized cutter status code {code}")),
    }
}

fn parse_code(response: &str, kind: &str) -> Result<u8, String> {
    let response = response.trim();
    let digits: String = response
        .chars()
        .filter(|character| character.is_ascii_digit())
        .collect();
    if digits.is_empty() || digits.len() > 3 {
        return Err(format!("no readable {kind} status in {response:?}"));
    }
    digits
        .parse()
        .map_err(|_| format!("invalid {kind} status in {response:?}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_buffer_is_ready() {
        assert_eq!(parse_camm1_status("8\r", "0\r"), Ok(CutterCondition::Ready));
    }

    #[test]
    fn pending_data_is_cutting() {
        assert_eq!(
            parse_camm1_status("0\r", "00\r"),
            Ok(CutterCondition::Cutting)
        );
    }

    #[test]
    fn an_error_or_pause_is_a_fault() {
        assert_eq!(
            parse_camm1_status("8\r", "15\r"),
            Ok(CutterCondition::Fault("error code 15".to_string()))
        );
        assert_eq!(
            parse_camm1_status("16\r", "0\r"),
            Ok(CutterCondition::Fault(
                "paused with data in buffer".to_string()
            ))
        );
        assert_eq!(
            parse_camm1_status("24\r", "0\r"),
            Ok(CutterCondition::Fault("paused".to_string()))
        );
    }

    #[test]
    fn an_unreadable_response_is_an_error() {
        assert!(parse_camm1_status("", "0\r").is_err());
        assert!(parse_camm1_status("not a code", "0\r").is_err());
        assert!(parse_camm1_status("8\r", "").is_err());
    }

    #[test]
    fn the_remaining_buffer_response_is_a_decimal_byte_count() {
        assert_eq!(parse_remaining_buffer("1024\r"), Ok(1024));
        assert_eq!(parse_remaining_buffer(" 900 "), Ok(900));
        assert_eq!(parse_remaining_buffer("0\r\n"), Ok(0));
        assert_eq!(
            parse_remaining_buffer("5000\r"),
            Ok(CAMM_GL3_BUFFER_BYTES),
            "a larger answer is clamped to the documented buffer"
        );
        assert!(parse_remaining_buffer("").is_err());
        assert!(parse_remaining_buffer("not a number").is_err());
    }

    #[test]
    fn the_buffer_query_is_the_documented_camm_gl3_bytes() {
        assert_eq!(CAMM_GL3_BUFFER_QUERY, b"\x1b.B");
        assert_eq!(CAMM_GL3_BUFFER_BYTES, 1024);
    }

    #[test]
    fn the_commands_are_the_documented_camm_gl3_bytes() {
        assert_eq!(CAMM1_STATUS_QUERY.buffer_command, b"\x1b.O");
        assert_eq!(CAMM1_STATUS_QUERY.error_command, b"\x1b.E");
    }
}

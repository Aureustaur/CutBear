//! Transport abstraction and an in-memory mock for command-stream tests.

use std::error::Error;
use std::fmt;

use crate::protocols::Protocol;

/// A pen-up command that is safe to send between paths or after a failure.
pub const PEN_UP_COMMAND: &[u8] = b"PU;";

/// DMPL's own pen-up and park sequence.
pub const DMPL_PARK_COMMAND: &[u8] = b"P0,U0,0,Z ";

/// `ESC.K`, the CAMM-GL III abort.
///
/// The PNC-900 manual's device-control list reads: "Continues to execute the
/// CAMM-GL III instruction in operation, aborts other incoming CAMM-GL III
/// instructions and clears the data buffer." A cancelled job sends it before
/// the pen-up so the cutter stops instead of finishing everything already
/// streamed into its buffer.
pub const CAMM_GL3_ABORT_COMMAND: &[u8] = b"\x1b.K";

/// `!MC`, the CAMM-GL III motor control instruction, in its "motor on" form.
///
/// The CAMM-GL II programmer's manual lists `!MC` among the mode1/mode2
/// common instructions as "Motor Control": `!MC` (or any non-zero parameter)
/// leaves the motor energised, and `!MC 0` keeps it from activating. A profile
/// opts into it with `motor_hold`; without that it is never sent.
pub const CAMM_GL3_MOTOR_HOLD_COMMAND: &[u8] = b"!MC;";

/// `!MC 0`, which releases the motor at the end of a held job.
pub const CAMM_GL3_MOTOR_RELEASE_COMMAND: &[u8] = b"!MC0;";

/// `!ZO 0`, which turns the cutter's own blade-offset compensation off.
///
/// Only a profile that opts in with `blade_offset = host` sends it. The
/// command is not in the Roland documentation here: the PNC-900 manual's
/// mode1/mode2 instruction list has no `!ZO` at all — its blade offset is DIP
/// switch SW-7 — and the CAMM-GL II programmer's manual has neither `!ZO` nor
/// an offset command. Only a third-party CM-24 guide documents `!ZO o` (the
/// offset in plotter steps, where zero disables the firmware's compensation),
/// so this stays opt-in: a host that compensates the path itself can ask for
/// it, and every other profile never sends it.
pub const CAMM_GL3_BLADE_OFFSET_OFF_COMMAND: &[u8] = b"!ZO0;";

/// The best-effort pen-up command for a dialect, or `None` when lifting the
/// blade needs no command. GP-GL only lifts at its next `M` move, so sending
/// an HP-GL `PU;` to a GP-GL machine would be a foreign command.
pub fn pen_up_command(protocol: Protocol) -> Option<&'static [u8]> {
    match protocol {
        Protocol::Hpgl => Some(PEN_UP_COMMAND),
        Protocol::Gpgl => None,
        Protocol::Dmpl => Some(DMPL_PARK_COMMAND),
    }
}

/// A destination for an encoded cutter command stream.
pub trait Transport {
    /// Transport-specific error.
    type Error: fmt::Display;

    /// Writes the complete byte slice.
    fn write_all(&mut self, bytes: &[u8]) -> Result<(), Self::Error>;

    /// Flushes buffered output.
    fn flush(&mut self) -> Result<(), Self::Error>;

    /// Sends a device-control query and returns the cutter's response text.
    ///
    /// The default reports that this transport cannot read: a write-only
    /// transport (a file, a mock, a one-way network socket) keeps the serial
    /// handshake for flow control. A transport with a read channel returns the
    /// response so a profile can use its documented buffer query.
    fn query(&mut self, command: &[u8]) -> Result<Option<String>, Self::Error> {
        let _ = command;
        Ok(None)
    }

    /// Makes a best-effort attempt to lift the blade and flush it.
    ///
    /// The default implementation writes `command` when the dialect has a
    /// pen-up command and flushes. A transport that knows a stronger park
    /// sequence can override this.
    fn park(&mut self, command: Option<&'static [u8]>) -> Result<(), Self::Error> {
        if let Some(command) = command {
            self.write_all(command)?;
        }
        self.flush()
    }
}

/// In-memory transport used to verify the exact bytes sent to a cutter.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MockTransport {
    /// Bytes written so far.
    pub written: Vec<u8>,
    /// Number of successful flush calls.
    pub flush_count: usize,
    /// When true, writes and flushes fail.
    pub fail: bool,
}

/// Error returned by [`MockTransport`] when `fail` is set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MockTransportError;

impl fmt::Display for MockTransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "mock transport failure")
    }
}

impl Error for MockTransportError {}

impl Transport for MockTransport {
    type Error = MockTransportError;

    fn write_all(&mut self, bytes: &[u8]) -> Result<(), Self::Error> {
        if self.fail {
            return Err(MockTransportError);
        }
        self.written.extend_from_slice(bytes);
        Ok(())
    }

    fn flush(&mut self) -> Result<(), Self::Error> {
        if self.fail {
            return Err(MockTransportError);
        }
        self.flush_count += 1;
        Ok(())
    }
}

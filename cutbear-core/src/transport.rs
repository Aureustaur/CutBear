//! Transport abstraction and an in-memory mock for command-stream tests.

use std::error::Error;
use std::fmt;

/// A pen-up command that is safe to send between paths or after a failure.
pub const PEN_UP_COMMAND: &[u8] = b"PU;";

/// A destination for an encoded HP-GL command stream.
pub trait Transport {
    /// Transport-specific error.
    type Error: fmt::Display;

    /// Writes the complete byte slice.
    fn write_all(&mut self, bytes: &[u8]) -> Result<(), Self::Error>;

    /// Flushes buffered output.
    fn flush(&mut self) -> Result<(), Self::Error>;

    /// Makes a best-effort attempt to lift the blade and flush it.
    ///
    /// The default implementation writes [`PEN_UP_COMMAND`] and flushes. A
    /// transport that knows a stronger park sequence can override this.
    fn park(&mut self) -> Result<(), Self::Error> {
        self.write_all(PEN_UP_COMMAND)?;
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

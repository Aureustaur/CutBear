//! Native serial-port transport and CAMM-1 connection settings.
//!
//! The connection settings and their validation live in `cutbear-core`; this
//! module provides the operating-system serial port that uses them.

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub use cutbear_core::{CM24_SERIAL_CONFIG, SerialConfig, SerialFlowControl, SerialParity};
use cutbear_core::{CutterCondition, CutterStatusQuery, parse_camm1_status};
use serial2::{CharSize, FlowControl, Parity, SerialPort, Settings, StopBits};

use crate::transport::Transport;

/// Upper bound for one status-query response read.
const STATUS_READ_TIMEOUT: Duration = Duration::from_millis(500);

/// A native serial port that implements [`Transport`].
pub struct SerialTransport {
    port: SerialPort,
}

impl SerialTransport {
    /// Opens and configures a serial port.
    ///
    /// The port is configured from `config`, including raw 8-bit operation and
    /// the requested parity, stop bits, and flow control. The write timeout is
    /// applied after opening so a stalled write cannot block indefinitely.
    pub fn open(path: impl AsRef<Path>, config: SerialConfig) -> io::Result<Self> {
        config.validate()?;

        let stop_bits = match config.stop_bits {
            1 => StopBits::One,
            2 => StopBits::Two,
            _ => unreachable!("validated stop bits"),
        };
        let parity = match config.parity {
            SerialParity::None => Parity::None,
            SerialParity::Even => Parity::Even,
            SerialParity::Odd => Parity::Odd,
        };
        let flow_control = match config.flow_control {
            SerialFlowControl::None => FlowControl::None,
            SerialFlowControl::XonXoff => FlowControl::XonXoff,
            SerialFlowControl::RtsCts => FlowControl::RtsCts,
        };

        let mut port = SerialPort::open(path, move |mut settings: Settings| {
            settings.set_raw();
            settings.set_baud_rate(config.baud_rate)?;
            settings.set_char_size(CharSize::Bits8);
            settings.set_stop_bits(stop_bits);
            settings.set_parity(parity);
            settings.set_flow_control(flow_control);
            Ok(settings)
        })?;
        port.set_write_timeout(config.write_timeout)?;
        port.set_read_timeout(STATUS_READ_TIMEOUT)?;

        Ok(Self { port })
    }

    /// Queries a cutter status and parses the documented response.
    ///
    /// The request and both reads are bounded by the serial read timeout. This
    /// runs on the connection worker, so an absent response cannot freeze the
    /// panel.
    pub fn query_status(&mut self, query: CutterStatusQuery) -> Result<CutterCondition, String> {
        self.port
            .write_all(query.buffer_command)
            .and_then(|()| self.port.flush())
            .map_err(|error| format!("status request failed: {error}"))?;
        let buffer = self
            .read_response()
            .map_err(|error| format!("buffer status read failed: {error}"))?;

        self.port
            .write_all(query.error_command)
            .and_then(|()| self.port.flush())
            .map_err(|error| format!("error status request failed: {error}"))?;
        let error = self
            .read_response()
            .map_err(|error| format!("error status read failed: {error}"))?;

        parse_camm1_status(&buffer, &error)
    }

    fn read_response(&mut self) -> io::Result<String> {
        let mut response = Vec::new();
        let mut buffer = [0u8; 16];
        loop {
            let count = self.port.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            response.extend_from_slice(&buffer[..count]);
            if response.contains(&b'\r') || response.contains(&b'\n') || response.len() >= 16 {
                break;
            }
        }
        Ok(String::from_utf8_lossy(&response).trim().to_string())
    }
}

/// Returns the serial ports currently reported by the operating system.
pub fn available_ports() -> io::Result<Vec<PathBuf>> {
    SerialPort::available_ports()
}

impl Transport for SerialTransport {
    type Error = io::Error;

    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.port.write_all(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.port.flush()
    }

    /// Sends a device-control query and reads the decimal answer.
    ///
    /// The write, flush, and read are all bounded by the serial timeouts, so a
    /// missing answer surfaces as an error rather than a stuck worker.
    fn query(&mut self, command: &[u8]) -> io::Result<Option<String>> {
        self.port.write_all(command)?;
        self.port.flush()?;
        self.read_response().map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_rejects_invalid_stop_bits_before_opening_the_port() {
        let config = SerialConfig {
            stop_bits: 3,
            ..CM24_SERIAL_CONFIG
        };

        let error = SerialTransport::open("definitely-not-a-serial-port", config)
            .err()
            .expect("invalid config should fail");

        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn serial_transport_can_move_to_a_worker_thread() {
        fn assert_send<T: Send>() {}

        assert_send::<SerialTransport>();
    }
}

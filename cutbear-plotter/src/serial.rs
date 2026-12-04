//! Native serial-port transport and CAMM-1 connection settings.
//!
//! The connection settings and their validation live in `cutbear-core`; this
//! module provides the operating-system serial port that uses them.

use std::io;
use std::path::{Path, PathBuf};

pub use cutbear_core::{CM24_SERIAL_CONFIG, SerialConfig, SerialFlowControl, SerialParity};
use serial2::{CharSize, FlowControl, Parity, SerialPort, Settings, StopBits};

use crate::transport::Transport;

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

        Ok(Self { port })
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

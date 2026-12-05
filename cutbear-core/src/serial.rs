//! CAMM-1 serial connection settings shared by cutter profiles and the native
//! serial transport.

use std::io;
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Parity setting for a serial connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SerialParity {
    /// No parity bit.
    None,
    /// Even parity.
    Even,
    /// Odd parity.
    Odd,
}

/// Flow-control setting for a serial connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SerialFlowControl {
    /// No flow control.
    None,
    /// XON/XOFF software flow control.
    XonXoff,
    /// RTS/CTS hardware flow control.
    RtsCts,
}

impl SerialParity {
    /// Reads the key used by machine profiles and captures.
    pub fn from_key(key: &str) -> Option<Self> {
        match key.trim().to_ascii_lowercase().as_str() {
            "none" => Some(Self::None),
            "even" => Some(Self::Even),
            "odd" => Some(Self::Odd),
            _ => None,
        }
    }
}

impl SerialFlowControl {
    /// Reads the key used by machine profiles and captures.
    pub fn from_key(key: &str) -> Option<Self> {
        match key.trim().to_ascii_lowercase().as_str() {
            "none" => Some(Self::None),
            "xon_xoff" | "xonxoff" => Some(Self::XonXoff),
            "rts_cts" | "rtscts" => Some(Self::RtsCts),
            _ => None,
        }
    }
}

/// Serial settings used to open a cutter connection.
///
/// The native transport always uses 8 data bits; the baud rate, parity, stop
/// bits, flow control, and write timeout are configurable.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SerialConfig {
    /// Baud rate in bits per second.
    pub baud_rate: u32,
    /// Parity mode.
    pub parity: SerialParity,
    /// Number of stop bits, one or two.
    pub stop_bits: u8,
    /// Flow-control mode.
    pub flow_control: SerialFlowControl,
    /// Upper bound for one serial write. This bounds a stalled write; a flush
    /// can still wait for the operating system's output buffer.
    pub write_timeout: Duration,
}

/// Shared serial defaults for the built-in CAMM-1 profiles.
///
/// Source: the Roland CAMM-1 CM-12/CM-24 User's Manual R3, section 3-2, sets
/// all factory DIP switches to OFF: 9600 baud, no parity, 8 data bits, and one
/// stop bit. The GX-24 Reference Guide's serial menu defaults are the same
/// 9600/8/1/NONE values with H-WIRE handshaking. RTS/CTS is the hardware
/// flow-control mode used for the manuals' hardwire handshake.
pub const CM24_SERIAL_CONFIG: SerialConfig = SerialConfig {
    baud_rate: 9600,
    parity: SerialParity::None,
    stop_bits: 1,
    flow_control: SerialFlowControl::RtsCts,
    write_timeout: Duration::from_secs(2),
};

impl Default for SerialConfig {
    fn default() -> Self {
        CM24_SERIAL_CONFIG
    }
}

impl SerialConfig {
    /// Checks values that the operating system cannot represent.
    pub fn validate(self) -> io::Result<()> {
        if self.baud_rate == 0 {
            return Err(invalid_input("serial baud rate must be greater than zero"));
        }
        if !(1..=2).contains(&self.stop_bits) {
            return Err(invalid_input("serial stop bits must be one or two"));
        }
        Ok(())
    }
}

fn invalid_input(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cm24_defaults_are_9600_8n1_with_hardware_flow() {
        assert_eq!(CM24_SERIAL_CONFIG.baud_rate, 9600);
        assert_eq!(CM24_SERIAL_CONFIG.parity, SerialParity::None);
        assert_eq!(CM24_SERIAL_CONFIG.stop_bits, 1);
        assert_eq!(CM24_SERIAL_CONFIG.flow_control, SerialFlowControl::RtsCts);
        assert_eq!(CM24_SERIAL_CONFIG.write_timeout, Duration::from_secs(2));
    }

    #[test]
    fn invalid_stop_bits_are_rejected() {
        let config = SerialConfig {
            stop_bits: 3,
            ..CM24_SERIAL_CONFIG
        };

        assert_eq!(
            config.validate().expect_err("stop bits should fail").kind(),
            io::ErrorKind::InvalidInput
        );
    }
}

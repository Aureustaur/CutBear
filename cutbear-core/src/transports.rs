//! Cutter transports that do not depend on the GUI.

use std::fs;
use std::io;
use std::net::{TcpStream, ToSocketAddrs};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use crate::transport::Transport;

/// A TCP/IP connection to a network plotter. Network cutters generally accept
/// the same command stream as their serial port, usually on port 9100.
pub struct TcpTransport {
    stream: TcpStream,
}

impl TcpTransport {
    /// Connects to a network cutter.
    pub fn connect(address: &str, timeout: Duration) -> io::Result<Self> {
        let mut last_error = None;
        let addresses = address.to_socket_addrs()?;
        for socket in addresses {
            match TcpStream::connect_timeout(&socket, timeout) {
                Ok(stream) => {
                    stream.set_nodelay(true)?;
                    stream.set_write_timeout(Some(timeout))?;
                    stream.set_read_timeout(Some(timeout))?;
                    return Ok(Self { stream });
                }
                Err(error) => last_error = Some(error),
            }
        }
        Err(last_error.unwrap_or_else(|| {
            io::Error::new(
                io::ErrorKind::AddrNotAvailable,
                "no cutter address resolved",
            )
        }))
    }

    /// The connected peer address.
    pub fn peer_address(&self) -> io::Result<std::net::SocketAddr> {
        self.stream.peer_addr()
    }
}

impl Transport for TcpTransport {
    type Error = io::Error;

    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        use std::io::Write;
        self.stream.write_all(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        use std::io::Write;
        self.stream.flush()
    }
}

/// Writes an encoded protocol stream to a file for archival or manual transfer.
pub fn write_protocol_file(path: &Path, encoded: &str) -> io::Result<()> {
    fs::write(path, encoded.as_bytes())
}

/// Sends an encoded stream to a local CUPS raw queue using the system `lp`
/// command. The temporary file is removed after the command exits.
///
/// This is intentionally a local-system integration rather than a network
/// service: the cutter remains a local device and no cloud account is involved.
pub fn send_cups_raw(queue: &str, encoded: &str) -> Result<(), String> {
    let queue = queue.trim();
    if queue.is_empty() {
        return Err("CUPS queue name is empty".to_string());
    }
    let file = std::env::temp_dir().join(format!(
        "cutbear-cups-{}-{}.plt",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |duration| duration.as_millis())
    ));
    fs::write(&file, encoded.as_bytes())
        .map_err(|error| format!("could not write CUPS spool file: {error}"))?;
    let result = Command::new("lp")
        .arg("-d")
        .arg(queue)
        .arg("-o")
        .arg("raw")
        .arg(&file)
        .status();
    let _ = fs::remove_file(&file);
    match result {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(format!("CUPS rejected the job with status {status}")),
        Err(error) => Err(format!("could not run lp: {error}")),
    }
}

/// Lists local CUPS queue names, when the system provides `lpstat`.
pub fn cups_queues() -> Result<Vec<String>, String> {
    let output = Command::new("lpstat")
        .arg("-a")
        .output()
        .map_err(|error| format!("could not run lpstat: {error}"))?;
    if !output.status.success() {
        return Err("lpstat returned an error".to_string());
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .map(str::to_string)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::net::TcpListener;
    use std::thread;

    #[test]
    fn tcp_transport_writes_the_stream() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind test listener");
        let address = listener.local_addr().expect("listener address");
        let server = thread::spawn(move || {
            let (mut socket, _) = listener.accept().expect("accept test connection");
            let mut received = Vec::new();
            socket.read_to_end(&mut received).expect("read stream");
            received
        });

        let mut transport =
            TcpTransport::connect(&address.to_string(), Duration::from_secs(2)).expect("connect");
        transport.write_all(b"IN;PU0,0;").expect("write");
        transport.flush().expect("flush");
        drop(transport);
        let received = server.join().expect("server thread");
        assert_eq!(received, b"IN;PU0,0;");
    }

    #[test]
    fn protocol_file_round_trips() {
        let path = std::env::temp_dir().join(format!(
            "cutbear-protocol-{}-{}.plt",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |duration| duration.as_nanos())
        ));
        write_protocol_file(&path, "IN;PU0,0;").expect("write protocol");
        assert_eq!(
            fs::read_to_string(&path).expect("read protocol"),
            "IN;PU0,0;"
        );
        let _ = fs::remove_file(path);
    }

    #[test]
    fn an_empty_cups_queue_is_rejected_before_spawning() {
        assert!(send_cups_raw(" ", "IN;").is_err());
    }
}

//! Local IPP print-to-CutBear endpoint.
//!
//! A design app prints to `ipp://127.0.0.1:8631/printers/cutbear` instead of
//! saving into the spool folder by hand. This module accepts the IPP request,
//! writes the document atomically into the watched spool, and answers with a
//! completed job. The existing spool watcher then applies the same stability
//! and clean-project rules as a hand-dropped file.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use cutbear_core::MAX_IMPORT_BYTES;

/// Environment override for the print endpoint's bind address.
pub(crate) const PRINT_ADDR_ENV: &str = "CUTBEAR_IPP_ADDR";
const DEFAULT_PRINT_ADDR: &str = "127.0.0.1:8631";
const PRINT_PATH: &str = "/printers/cutbear";
const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_JOB_BYTES: u64 = MAX_IMPORT_BYTES + 64 * 1024;
const MAX_JOBS: usize = 64;
const IO_TIMEOUT: Duration = Duration::from_secs(15);

const OP_PRINT_JOB: u16 = 0x0002;
const OP_VALIDATE_JOB: u16 = 0x0004;
const OP_CREATE_JOB: u16 = 0x0005;
const OP_SEND_DOCUMENT: u16 = 0x0006;
const OP_GET_JOB_ATTRIBUTES: u16 = 0x0008;
const OP_GET_JOBS: u16 = 0x0009;
const OP_GET_PRINTER_ATTRIBUTES: u16 = 0x000B;
const OP_CANCEL_JOB: u16 = 0x4002;

const STATUS_OK: u16 = 0x0000;
const STATUS_BAD_REQUEST: u16 = 0x0400;
const STATUS_NOT_POSSIBLE: u16 = 0x0404;
const STATUS_NOT_FOUND: u16 = 0x0406;
const STATUS_FORMAT_NOT_SUPPORTED: u16 = 0x040A;
const STATUS_OPERATION_NOT_SUPPORTED: u16 = 0x0501;

const JOB_PENDING: u16 = 3;
const JOB_CANCELED: u16 = 7;
const JOB_COMPLETED: u16 = 9;

/// The running local IPP endpoint, if it could be started.
pub(crate) struct PrintEndpoint {
    uri: Option<String>,
    error: Option<String>,
    runtime_error: Arc<Mutex<Option<String>>>,
}

impl PrintEndpoint {
    /// Starts the endpoint on the configured address when a spool exists.
    pub(crate) fn system(spool: Option<PathBuf>) -> Self {
        let address = std::env::var(PRINT_ADDR_ENV)
            .ok()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_PRINT_ADDR.to_string());
        Self::start(spool, &address)
    }

    /// An endpoint that does not listen, used by tests and headless callers.
    pub(crate) fn disabled() -> Self {
        Self {
            uri: None,
            error: None,
            runtime_error: Arc::new(Mutex::new(None)),
        }
    }

    /// The `ipp://` URI a design app adds as a printer.
    pub(crate) fn uri(&self) -> Option<&str> {
        self.uri.as_deref()
    }

    /// Returns a bind or listener error, if any.
    pub(crate) fn take_error(&mut self) -> Option<String> {
        self.error.take().or_else(|| {
            self.runtime_error
                .lock()
                .ok()
                .and_then(|mut error| error.take())
        })
    }

    fn start(spool: Option<PathBuf>, address: &str) -> Self {
        let Some(spool) = spool else {
            return Self::disabled();
        };
        let listener = match TcpListener::bind(address) {
            Ok(listener) => listener,
            Err(error) => {
                return Self {
                    uri: None,
                    error: Some(format!(
                        "Could not start the print endpoint at {address}: {error}"
                    )),
                    runtime_error: Arc::new(Mutex::new(None)),
                };
            }
        };
        let bound = match listener.local_addr() {
            Ok(address) => address,
            Err(error) => {
                return Self {
                    uri: None,
                    error: Some(format!(
                        "Could not read the print endpoint address: {error}"
                    )),
                    runtime_error: Arc::new(Mutex::new(None)),
                };
            }
        };
        let uri = format!("ipp://{bound}{PRINT_PATH}");
        let runtime_error = Arc::new(Mutex::new(None));
        let state = Arc::new(ServerState {
            spool,
            uri: uri.clone(),
            jobs: Mutex::new(HashMap::new()),
            next_job_id: AtomicU32::new(1),
            next_file: AtomicU32::new(1),
            started: Instant::now(),
            error: runtime_error.clone(),
        });
        if let Err(error) = std::thread::Builder::new()
            .name("cutbear-ipp".to_string())
            .spawn(move || serve(listener, state))
        {
            return Self {
                uri: None,
                error: Some(format!(
                    "Could not start the print endpoint thread: {error}"
                )),
                runtime_error: Arc::new(Mutex::new(None)),
            };
        }
        Self {
            uri: Some(uri),
            error: None,
            runtime_error,
        }
    }
}

struct ServerState {
    spool: PathBuf,
    uri: String,
    jobs: Mutex<HashMap<u32, JobRecord>>,
    next_job_id: AtomicU32,
    next_file: AtomicU32,
    started: Instant,
    error: Arc<Mutex<Option<String>>>,
}

impl ServerState {
    fn record_error(&self, error: &str) {
        if let Ok(mut slot) = self.error.lock() {
            *slot = Some(error.to_string());
        }
    }

    fn allocate_job_id(&self) -> u32 {
        loop {
            let id = self.next_job_id.fetch_add(1, Ordering::Relaxed);
            if id != 0 {
                return id;
            }
        }
    }

    fn insert_job(&self, id: u32, job: JobRecord) {
        if let Ok(mut jobs) = self.jobs.lock() {
            while jobs.len() >= MAX_JOBS {
                let completed = jobs
                    .iter()
                    .find_map(|(id, job)| (!job.pending).then_some(*id));
                let Some(completed) = completed else {
                    break;
                };
                jobs.remove(&completed);
            }
            jobs.insert(id, job);
        }
    }

    fn job(&self, id: u32) -> Option<JobRecord> {
        self.jobs.lock().ok()?.get(&id).cloned()
    }

    fn remove_job(&self, id: u32) -> Option<JobRecord> {
        self.jobs.lock().ok()?.remove(&id)
    }
}

#[derive(Clone)]
struct JobRecord {
    name: String,
    format: Option<PrintKind>,
    state: u16,
    pending: bool,
}

fn serve(listener: TcpListener, state: Arc<ServerState>) {
    for stream in listener.incoming() {
        match stream {
            Ok(mut stream) => {
                let _ = handle_connection(&mut stream, &state);
            }
            Err(error) => {
                state.record_error(&format!("Print endpoint accept failed: {error}"));
            }
        }
    }
}

fn handle_connection(stream: &mut TcpStream, state: &ServerState) -> Result<(), String> {
    stream
        .set_read_timeout(Some(IO_TIMEOUT))
        .map_err(|error| format!("Could not set the print read timeout: {error}"))?;
    stream
        .set_write_timeout(Some(IO_TIMEOUT))
        .map_err(|error| format!("Could not set the print write timeout: {error}"))?;
    let request = match read_http_request(stream) {
        Ok(request) => request,
        Err(error) => {
            let _ = write_http_text(stream, "400 Bad Request", &error);
            return Ok(());
        }
    };
    if request.method != "POST" {
        let _ = write_http_text(stream, "405 Method Not Allowed", "IPP requests use POST");
        return Ok(());
    }
    if request.body.is_empty() {
        let _ = write_http_text(stream, "400 Bad Request", "The IPP request is empty");
        return Ok(());
    }
    let ipp = match IppRequest::parse(&request.body) {
        Ok(ipp) => ipp,
        Err(_) => {
            let _ = write_http_ipp(stream, &error_response(0, STATUS_BAD_REQUEST, &[]));
            return Ok(());
        }
    };
    let response = handle_ipp(state, &ipp);
    write_http_ipp(stream, &response)
}

struct HttpRequest {
    method: String,
    body: Vec<u8>,
}

fn read_http_request(stream: &mut TcpStream) -> Result<HttpRequest, String> {
    let mut buffer = Vec::new();
    let mut chunk = [0_u8; 4096];
    let header_end = loop {
        if let Some(index) = find_header_end(&buffer) {
            break index;
        }
        if buffer.len() > MAX_HEADER_BYTES {
            return Err("The HTTP headers are too large".to_string());
        }
        let count = stream
            .read(&mut chunk)
            .map_err(|error| format!("Could not read the HTTP request: {error}"))?;
        if count == 0 {
            return Err("The HTTP request ended before its headers".to_string());
        }
        buffer.extend_from_slice(&chunk[..count]);
    };
    let head = String::from_utf8_lossy(&buffer[..header_end]);
    let mut lines = head.split("\r\n");
    let request_line = lines
        .next()
        .ok_or_else(|| "The HTTP request line is missing".to_string())?;
    let mut parts = request_line.split_whitespace();
    let method = parts
        .next()
        .ok_or_else(|| "The HTTP method is missing".to_string())?;
    let path = parts
        .next()
        .ok_or_else(|| "The HTTP path is missing".to_string())?;
    if !path.starts_with('/') {
        return Err("The HTTP path is invalid".to_string());
    }
    let mut headers = HashMap::new();
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
    }
    if headers
        .get("expect")
        .is_some_and(|value| value.eq_ignore_ascii_case("100-continue"))
    {
        stream
            .write_all(b"HTTP/1.1 100 Continue\r\n\r\n")
            .map_err(|error| format!("Could not acknowledge the HTTP body: {error}"))?;
    }
    let pending = buffer[header_end + 4..].to_vec();
    let body = read_http_body(stream, pending, &headers)?;
    Ok(HttpRequest {
        method: method.to_string(),
        body,
    })
}

fn read_http_body(
    stream: &mut TcpStream,
    pending: Vec<u8>,
    headers: &HashMap<String, String>,
) -> Result<Vec<u8>, String> {
    let chunked = headers
        .get("transfer-encoding")
        .is_some_and(|value| value.to_ascii_lowercase().contains("chunked"));
    let mut reader = BodyReader { stream, pending };
    if chunked {
        return reader.read_chunked();
    }
    let Some(length) = headers.get("content-length") else {
        return Ok(Vec::new());
    };
    let length = length
        .parse::<u64>()
        .map_err(|_| "The Content-Length is invalid".to_string())?;
    if length > MAX_JOB_BYTES {
        return Err("The print job is too large".to_string());
    }
    reader.take_exact(length as usize)
}

struct BodyReader<'a> {
    stream: &'a mut TcpStream,
    pending: Vec<u8>,
}

impl BodyReader<'_> {
    fn fill(&mut self) -> Result<(), String> {
        let mut chunk = [0_u8; 8192];
        let count = self
            .stream
            .read(&mut chunk)
            .map_err(|error| format!("Could not read the print job: {error}"))?;
        if count == 0 {
            return Err("The print job ended early".to_string());
        }
        self.pending.extend_from_slice(&chunk[..count]);
        Ok(())
    }

    fn take_exact(&mut self, length: usize) -> Result<Vec<u8>, String> {
        if length as u64 > MAX_JOB_BYTES {
            return Err("The print job is too large".to_string());
        }
        while self.pending.len() < length {
            self.fill()?;
        }
        Ok(self.pending.drain(..length).collect())
    }

    fn take_line(&mut self) -> Result<String, String> {
        loop {
            if let Some(index) = self.pending.windows(2).position(|pair| pair == b"\r\n") {
                let line = self.pending.drain(..index + 2).collect::<Vec<_>>();
                return Ok(String::from_utf8_lossy(&line[..index]).into_owned());
            }
            if self.pending.len() > MAX_HEADER_BYTES {
                return Err("The chunk header is too large".to_string());
            }
            self.fill()?;
        }
    }

    fn read_chunked(&mut self) -> Result<Vec<u8>, String> {
        let mut body = Vec::new();
        loop {
            let line = self.take_line()?;
            let size = line.split(';').next().unwrap_or_default().trim();
            let size = usize::from_str_radix(size, 16)
                .map_err(|_| "The chunk size is invalid".to_string())?;
            if size == 0 {
                while !self.take_line()?.is_empty() {}
                return Ok(body);
            }
            if body.len().saturating_add(size) as u64 > MAX_JOB_BYTES {
                return Err("The print job is too large".to_string());
            }
            body.extend_from_slice(&self.take_exact(size)?);
            let terminator = self.take_exact(2)?;
            if terminator != b"\r\n" {
                return Err("The chunk terminator is invalid".to_string());
            }
        }
    }
}

fn find_header_end(buffer: &[u8]) -> Option<usize> {
    buffer.windows(4).position(|window| window == b"\r\n\r\n")
}

fn write_http_ipp(stream: &mut TcpStream, body: &[u8]) -> Result<(), String> {
    let header = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/ipp\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream
        .write_all(header.as_bytes())
        .and_then(|_| stream.write_all(body))
        .map_err(|error| format!("Could not write the print response: {error}"))
}

fn write_http_text(stream: &mut TcpStream, status: &str, body: &str) -> Result<(), String> {
    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream
        .write_all(header.as_bytes())
        .and_then(|_| stream.write_all(body.as_bytes()))
        .map_err(|error| format!("Could not write the HTTP error: {error}"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PrintKind {
    Pdf,
    PostScript,
    Svg,
}

impl PrintKind {
    fn extension(self) -> &'static str {
        match self {
            Self::Pdf => "pdf",
            Self::PostScript => "ps",
            Self::Svg => "svg",
        }
    }

    fn mime(self) -> &'static str {
        match self {
            Self::Pdf => "application/pdf",
            Self::PostScript => "application/postscript",
            Self::Svg => "image/svg+xml",
        }
    }
}

struct IppRequest {
    operation: u16,
    request_id: u32,
    attributes: Vec<IppAttribute>,
    data: Vec<u8>,
}

impl IppRequest {
    fn parse(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() < 8 {
            return Err("The IPP request is shorter than its header".to_string());
        }
        let operation = u16::from_be_bytes([bytes[2], bytes[3]]);
        let request_id = u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        let mut attributes = Vec::new();
        let mut position = 8;
        loop {
            let Some(&tag) = bytes.get(position) else {
                return Err("The IPP attributes ended without a terminator".to_string());
            };
            position += 1;
            if tag == 0x03 {
                break;
            }
            if (0x01..=0x05).contains(&tag) {
                continue;
            }
            let name_length = read_u16(bytes, &mut position)?;
            let name = take(bytes, &mut position, usize::from(name_length))?;
            let value_length = read_u16(bytes, &mut position)?;
            let value = take(bytes, &mut position, usize::from(value_length))?;
            if name.is_empty() {
                continue;
            }
            attributes.push(IppAttribute {
                name: String::from_utf8_lossy(name).into_owned(),
                tag,
                value: value.to_vec(),
            });
        }
        Ok(Self {
            operation,
            request_id,
            attributes,
            data: bytes[position..].to_vec(),
        })
    }

    fn text(&self, name: &str) -> Option<&str> {
        self.attribute(name)
            .and_then(|attribute| std::str::from_utf8(&attribute.value).ok())
            .map(str::trim)
    }

    fn integer(&self, name: &str) -> Option<u32> {
        self.attribute(name)
            .filter(|attribute| attribute.value.len() == 4)
            .map(|attribute| {
                u32::from_be_bytes([
                    attribute.value[0],
                    attribute.value[1],
                    attribute.value[2],
                    attribute.value[3],
                ])
            })
    }

    fn attribute(&self, name: &str) -> Option<&IppAttribute> {
        self.attributes
            .iter()
            .rev()
            .find(|attribute| attribute.name.eq_ignore_ascii_case(name))
    }
}

struct IppAttribute {
    name: String,
    tag: u8,
    value: Vec<u8>,
}

fn read_u16(bytes: &[u8], position: &mut usize) -> Result<u16, String> {
    let slice = take(bytes, position, 2)?;
    Ok(u16::from_be_bytes([slice[0], slice[1]]))
}

fn take<'a>(bytes: &'a [u8], position: &mut usize, length: usize) -> Result<&'a [u8], String> {
    let end = position
        .checked_add(length)
        .filter(|end| *end <= bytes.len())
        .ok_or_else(|| "An IPP attribute is truncated".to_string())?;
    let slice = &bytes[*position..end];
    *position = end;
    Ok(slice)
}

fn handle_ipp(state: &ServerState, request: &IppRequest) -> Vec<u8> {
    match request.operation {
        OP_GET_PRINTER_ATTRIBUTES => encode_response(
            request.request_id,
            STATUS_OK,
            &[(0x04, printer_attributes(state))],
        ),
        OP_VALIDATE_JOB => match resolve_format(request, None) {
            Ok(_) => encode_response(request.request_id, STATUS_OK, &[]),
            Err(status) => encode_response(request.request_id, status, &[]),
        },
        OP_PRINT_JOB => handle_print_job(state, request),
        OP_CREATE_JOB => handle_create_job(state, request),
        OP_SEND_DOCUMENT => handle_send_document(state, request),
        OP_GET_JOB_ATTRIBUTES => handle_get_job(state, request),
        OP_GET_JOBS => encode_response(request.request_id, STATUS_OK, &[]),
        OP_CANCEL_JOB => handle_cancel_job(state, request),
        _ => encode_response(request.request_id, STATUS_OPERATION_NOT_SUPPORTED, &[]),
    }
}

fn handle_print_job(state: &ServerState, request: &IppRequest) -> Vec<u8> {
    let format = match resolve_format(request, None) {
        Ok(format) => format,
        Err(status) => return encode_response(request.request_id, status, &[]),
    };
    if request.data.is_empty() {
        return encode_response(request.request_id, STATUS_BAD_REQUEST, &[]);
    }
    let name = job_name(request, None);
    let id = state.allocate_job_id();
    match write_spool(state, format, &name, &request.data) {
        Ok(_) => {
            let job = JobRecord {
                name,
                format: Some(format),
                state: JOB_COMPLETED,
                pending: false,
            };
            state.insert_job(id, job.clone());
            encode_response(
                request.request_id,
                STATUS_OK,
                &[(0x02, job_attributes(state, id, &job))],
            )
        }
        Err(error) => {
            state.record_error(&format!("Could not store a printed job: {error}"));
            encode_response(request.request_id, STATUS_BAD_REQUEST, &[])
        }
    }
}

fn handle_create_job(state: &ServerState, request: &IppRequest) -> Vec<u8> {
    let format = match resolve_format(request, None) {
        Ok(format) => format,
        Err(status) => return encode_response(request.request_id, status, &[]),
    };
    let id = state.allocate_job_id();
    let job = JobRecord {
        name: job_name(request, None),
        format: Some(format),
        state: JOB_PENDING,
        pending: true,
    };
    state.insert_job(id, job.clone());
    encode_response(
        request.request_id,
        STATUS_OK,
        &[(0x02, job_attributes(state, id, &job))],
    )
}

fn handle_send_document(state: &ServerState, request: &IppRequest) -> Vec<u8> {
    let Some(id) = request.integer("job-id") else {
        return encode_response(request.request_id, STATUS_BAD_REQUEST, &[]);
    };
    let Some(pending) = state.remove_job(id) else {
        return encode_response(request.request_id, STATUS_NOT_FOUND, &[]);
    };
    if !pending.pending {
        return encode_response(request.request_id, STATUS_NOT_POSSIBLE, &[]);
    }
    let format = match resolve_format(request, pending.format) {
        Ok(format) => format,
        Err(status) => {
            state.insert_job(id, pending);
            return encode_response(request.request_id, status, &[]);
        }
    };
    if request.data.is_empty() {
        state.insert_job(id, pending);
        return encode_response(request.request_id, STATUS_BAD_REQUEST, &[]);
    }
    let name = job_name(request, Some(&pending.name));
    match write_spool(state, format, &name, &request.data) {
        Ok(_) => {
            let job = JobRecord {
                name,
                format: Some(format),
                state: JOB_COMPLETED,
                pending: false,
            };
            state.insert_job(id, job.clone());
            encode_response(
                request.request_id,
                STATUS_OK,
                &[(0x02, job_attributes(state, id, &job))],
            )
        }
        Err(error) => {
            state.record_error(&format!("Could not store a printed job: {error}"));
            state.insert_job(id, pending);
            encode_response(request.request_id, STATUS_BAD_REQUEST, &[])
        }
    }
}

fn handle_get_job(state: &ServerState, request: &IppRequest) -> Vec<u8> {
    let Some(id) = request.integer("job-id") else {
        return encode_response(request.request_id, STATUS_BAD_REQUEST, &[]);
    };
    let Some(job) = state.job(id) else {
        return encode_response(request.request_id, STATUS_NOT_FOUND, &[]);
    };
    encode_response(
        request.request_id,
        STATUS_OK,
        &[(0x02, job_attributes(state, id, &job))],
    )
}

fn handle_cancel_job(state: &ServerState, request: &IppRequest) -> Vec<u8> {
    let Some(id) = request.integer("job-id") else {
        return encode_response(request.request_id, STATUS_BAD_REQUEST, &[]);
    };
    let Some(mut job) = state.remove_job(id) else {
        return encode_response(request.request_id, STATUS_NOT_FOUND, &[]);
    };
    job.state = JOB_CANCELED;
    job.pending = false;
    state.insert_job(id, job);
    encode_response(request.request_id, STATUS_OK, &[])
}

fn resolve_format(request: &IppRequest, pending: Option<PrintKind>) -> Result<PrintKind, u16> {
    request
        .text("document-format")
        .filter(|value| !value.is_empty())
        .map(|value| normalize_format(value, &request.data))
        .or_else(|| pending.map(Ok))
        .unwrap_or_else(|| {
            if request.data.is_empty() {
                Err(STATUS_FORMAT_NOT_SUPPORTED)
            } else {
                normalize_format("", &request.data)
            }
        })
}

fn normalize_format(format: &str, data: &[u8]) -> Result<PrintKind, u16> {
    let format = format
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    match format.as_str() {
        "application/pdf" | "application/x-pdf" | "application/vnd.cups-pdf" => Ok(PrintKind::Pdf),
        "application/postscript" | "application/vnd.cups-postscript" => Ok(PrintKind::PostScript),
        "image/svg+xml" | "application/svg+xml" => Ok(PrintKind::Svg),
        "" | "application/octet-stream" | "application/vnd.cups-raw" => sniff_format(data),
        _ => Err(STATUS_FORMAT_NOT_SUPPORTED),
    }
}

fn sniff_format(data: &[u8]) -> Result<PrintKind, u16> {
    if data.starts_with(b"%PDF-") {
        return Ok(PrintKind::Pdf);
    }
    if data.starts_with(b"%!PS") {
        return Ok(PrintKind::PostScript);
    }
    let text = String::from_utf8_lossy(&data[..data.len().min(512)]);
    if text.trim_start().starts_with("<svg") || text.contains("<svg") {
        return Ok(PrintKind::Svg);
    }
    Err(STATUS_FORMAT_NOT_SUPPORTED)
}

fn job_name(request: &IppRequest, fallback: Option<&str>) -> String {
    request
        .text("job-name")
        .or_else(|| request.text("document-name"))
        .filter(|value| !value.is_empty())
        .or(fallback)
        .unwrap_or("Print Job")
        .to_string()
}

fn write_spool(
    state: &ServerState,
    format: PrintKind,
    name: &str,
    data: &[u8],
) -> Result<PathBuf, String> {
    if data.len() as u64 > MAX_IMPORT_BYTES {
        return Err("the print job is larger than the import limit".to_string());
    }
    if data.is_empty() {
        return Err("the print job is empty".to_string());
    }
    std::fs::create_dir_all(&state.spool)
        .map_err(|error| format!("could not create the spool folder: {error}"))?;
    let sequence = state.next_file.fetch_add(1, Ordering::Relaxed);
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_millis());
    let stem = safe_stem(name);
    let file_name = format!("{stem}-{stamp}-{sequence}.{}", format.extension());
    let destination = state.spool.join(file_name);
    let temporary = state
        .spool
        .join(format!(".cutbear-print-{stamp}-{sequence}.tmp"));
    let mut file = std::fs::File::create(&temporary)
        .map_err(|error| format!("could not create the spool file: {error}"))?;
    file.write_all(data)
        .and_then(|_| file.sync_all())
        .map_err(|error| format!("could not write the spool file: {error}"))?;
    std::fs::rename(&temporary, &destination).map_err(|error| {
        let _ = std::fs::remove_file(&temporary);
        format!("could not finish the spool file: {error}")
    })?;
    Ok(destination)
}

fn safe_stem(name: &str) -> String {
    let mut stem = String::new();
    for character in name.chars() {
        if character.is_ascii_alphanumeric() {
            stem.push(character);
        } else if !stem.ends_with('-') {
            stem.push('-');
        }
        if stem.len() >= 48 {
            break;
        }
    }
    let stem = stem.trim_matches('-');
    if stem.is_empty() {
        "Print-Job".to_string()
    } else {
        stem.to_string()
    }
}

fn printer_attributes(state: &ServerState) -> Vec<IppAttribute> {
    let queued = state.jobs.lock().map_or(0, |jobs| jobs.len());
    let mut attributes = vec![
        text_attribute(0x45, "printer-uri-supported", state.uri.as_str()),
        keyword_attribute("uri-security-supported", "none"),
        keyword_attribute("uri-authentication-supported", "none"),
        text_attribute(
            0x45,
            "printer-uuid",
            "urn:uuid:6d1f6f5c-7f1a-4d2e-9d55-7c0e2f6b8a41",
        ),
        text_attribute(0x42, "printer-name", "CutBear"),
        text_attribute(0x41, "printer-info", "CutBear local print endpoint"),
        text_attribute(
            0x41,
            "printer-make-and-model",
            "CutBear local print endpoint",
        ),
        text_attribute(0x41, "printer-location", "Local"),
        enum_attribute("printer-state", 3),
        keyword_attribute("printer-state-reasons", "none"),
        boolean_attribute("printer-is-accepting-jobs", true),
        integer_attribute(
            "printer-up-time",
            state.started.elapsed().as_secs().min(u64::from(u32::MAX)) as u32,
        ),
        integer_attribute("queued-job-count", queued.min(u32::MAX as usize) as u32),
        boolean_attribute("multiple-document-jobs-supported", false),
        boolean_attribute("color-supported", true),
        mime_attribute("document-format-default", PrintKind::Pdf.mime()),
        mime_attribute("document-format-preferred", PrintKind::Pdf.mime()),
        keyword_attribute("compression-supported", "none"),
        keyword_attribute("pdl-override-supported", "not-attempted"),
        keyword_attribute("sides-supported", "one-sided"),
        keyword_attribute("media-default", "iso_a4_210x297mm"),
        keyword_attribute("media-ready", "iso_a4_210x297mm"),
        keyword_attribute("media-ready", "na_letter_8.5x11in"),
        keyword_attribute("output-bin-supported", "default"),
        keyword_attribute("job-sheets-supported", "none"),
        enum_attribute("finishings-default", 3),
        enum_attribute("print-quality-supported", 4),
        text_attribute(
            0x41,
            "printer-device-id",
            "MFG:CutBear;MDL:CutBear Print Endpoint;CMD:PDF,PS,SVG;",
        ),
    ];
    attributes.extend([
        keyword_attribute("media-supported", "iso_a4_210x297mm"),
        keyword_attribute("media-supported", "na_letter_8.5x11in"),
        mime_attribute("document-format-supported", PrintKind::Pdf.mime()),
        mime_attribute("document-format-supported", PrintKind::PostScript.mime()),
        mime_attribute("document-format-supported", PrintKind::Svg.mime()),
        keyword_attribute("ipp-versions-supported", "1.1"),
        keyword_attribute("ipp-versions-supported", "2.0"),
        keyword_attribute("job-creation-attributes-supported", "document-format"),
        keyword_attribute("job-creation-attributes-supported", "job-name"),
        enum_attribute("finishings-supported", 3),
    ]);
    for operation in [
        OP_PRINT_JOB,
        OP_VALIDATE_JOB,
        OP_CREATE_JOB,
        OP_SEND_DOCUMENT,
        OP_GET_JOB_ATTRIBUTES,
        OP_GET_JOBS,
        OP_GET_PRINTER_ATTRIBUTES,
        OP_CANCEL_JOB,
    ] {
        attributes.push(enum_attribute("operations-supported", u32::from(operation)));
    }
    attributes
}

fn job_attributes(state: &ServerState, id: u32, job: &JobRecord) -> Vec<IppAttribute> {
    vec![
        integer_attribute("job-id", id),
        text_attribute(0x45, "job-uri", format!("{}/jobs/{id}", state.uri).as_str()),
        enum_attribute("job-state", u32::from(job.state)),
        keyword_attribute(
            "job-state-reasons",
            if job.state == JOB_CANCELED {
                "job-canceled-by-user"
            } else {
                "none"
            },
        ),
        text_attribute(0x42, "job-name", &job.name),
        text_attribute(0x45, "job-printer-uri", state.uri.as_str()),
        mime_attribute(
            "document-format",
            job.format.unwrap_or(PrintKind::Pdf).mime(),
        ),
    ]
}

fn text_attribute(tag: u8, name: &str, value: &str) -> IppAttribute {
    IppAttribute {
        name: name.to_string(),
        tag,
        value: value.as_bytes().to_vec(),
    }
}

fn keyword_attribute(name: &str, value: &str) -> IppAttribute {
    text_attribute(0x44, name, value)
}

fn mime_attribute(name: &str, value: &str) -> IppAttribute {
    text_attribute(0x49, name, value)
}

fn integer_attribute(name: &str, value: u32) -> IppAttribute {
    IppAttribute {
        name: name.to_string(),
        tag: 0x21,
        value: value.to_be_bytes().to_vec(),
    }
}

fn enum_attribute(name: &str, value: u32) -> IppAttribute {
    IppAttribute {
        name: name.to_string(),
        tag: 0x23,
        value: value.to_be_bytes().to_vec(),
    }
}

fn boolean_attribute(name: &str, value: bool) -> IppAttribute {
    IppAttribute {
        name: name.to_string(),
        tag: 0x22,
        value: vec![u8::from(value)],
    }
}

fn encode_response(request_id: u32, status: u16, groups: &[(u8, Vec<IppAttribute>)]) -> Vec<u8> {
    let mut response = Vec::new();
    response.extend_from_slice(&[1, 1]);
    response.extend_from_slice(&status.to_be_bytes());
    response.extend_from_slice(&request_id.to_be_bytes());
    response.push(0x01);
    push_attribute(
        &mut response,
        &text_attribute(0x47, "attributes-charset", "utf-8"),
    );
    push_attribute(
        &mut response,
        &text_attribute(0x48, "attributes-natural-language", "en"),
    );
    for (group, attributes) in groups {
        response.push(*group);
        for attribute in attributes {
            push_attribute(&mut response, attribute);
        }
    }
    response.push(0x03);
    response
}

fn error_response(request_id: u32, status: u16, groups: &[(u8, Vec<IppAttribute>)]) -> Vec<u8> {
    encode_response(request_id, status, groups)
}

fn push_attribute(response: &mut Vec<u8>, attribute: &IppAttribute) {
    response.push(attribute.tag);
    let name = attribute.name.as_bytes();
    response.extend_from_slice(&(name.len() as u16).to_be_bytes());
    response.extend_from_slice(name);
    response.extend_from_slice(&(attribute.value.len() as u16).to_be_bytes());
    response.extend_from_slice(&attribute.value);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "cutbear-print-endpoint-{label}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create endpoint test directory");
        dir
    }

    fn push_name(response: &mut Vec<u8>, name: &str, tag: u8, value: &[u8]) {
        response.push(tag);
        response.extend_from_slice(&(name.len() as u16).to_be_bytes());
        response.extend_from_slice(name.as_bytes());
        response.extend_from_slice(&(value.len() as u16).to_be_bytes());
        response.extend_from_slice(value);
    }

    fn print_job_request(uri: &str, format: &str, data: &[u8]) -> Vec<u8> {
        let mut request = vec![1, 1, 0x00, 0x02, 0x00, 0x00, 0x00, 0x07, 0x01];
        push_name(&mut request, "attributes-charset", 0x47, b"utf-8");
        push_name(&mut request, "attributes-natural-language", 0x48, b"en");
        push_name(&mut request, "printer-uri", 0x45, uri.as_bytes());
        push_name(&mut request, "job-name", 0x42, b"Test Job");
        push_name(&mut request, "document-format", 0x49, format.as_bytes());
        request.push(0x03);
        request.extend_from_slice(data);
        request
    }

    fn printer_attributes_request(uri: &str) -> Vec<u8> {
        let mut request = vec![1, 1, 0x00, 0x0B, 0x00, 0x00, 0x00, 0x08, 0x01];
        push_name(&mut request, "attributes-charset", 0x47, b"utf-8");
        push_name(&mut request, "attributes-natural-language", 0x48, b"en");
        push_name(&mut request, "printer-uri", 0x45, uri.as_bytes());
        push_name(&mut request, "requested-attributes", 0x44, b"printer-state");
        request.push(0x03);
        request
    }

    fn post(uri: &str, body: &[u8]) -> Vec<u8> {
        let address = uri
            .strip_prefix("ipp://")
            .and_then(|rest| rest.strip_suffix(PRINT_PATH))
            .expect("test endpoint URI shape");
        let address: std::net::SocketAddr = address.parse().expect("test endpoint address");
        let mut stream = TcpStream::connect(address).expect("connect to test endpoint");
        let header = format!(
            "POST {PRINT_PATH} HTTP/1.1\r\nHost: {address}\r\nContent-Type: application/ipp\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        stream
            .write_all(header.as_bytes())
            .and_then(|_| stream.write_all(body))
            .expect("write test IPP request");
        let mut response = Vec::new();
        stream
            .read_to_end(&mut response)
            .expect("read test IPP response");
        response
    }

    #[test]
    fn a_print_job_is_stored_once_in_the_spool() {
        let dir = temp_dir("print-job");
        let endpoint = PrintEndpoint::start(Some(dir.clone()), "127.0.0.1:0");
        let uri = endpoint.uri().expect("endpoint URI").to_string();
        let data = b"%PDF-1.7\n% test print job\n";

        let response = post(&uri, &print_job_request(&uri, "application/pdf", data));
        let separator = find_header_end(&response).expect("HTTP response headers");
        let ipp = &response[separator + 4..];
        assert_eq!(u16::from_be_bytes([ipp[2], ipp[3]]), STATUS_OK);

        let files = std::fs::read_dir(&dir)
            .expect("read endpoint spool")
            .filter_map(Result::ok)
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "pdf"))
            .collect::<Vec<_>>();
        assert_eq!(files.len(), 1);
        assert_eq!(
            std::fs::read(files[0].path()).expect("read stored print job"),
            data
        );
        assert!(
            !files[0]
                .path()
                .file_name()
                .is_some_and(|name| { name.to_string_lossy().starts_with('.') })
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn printer_attributes_describe_the_print_endpoint() {
        let dir = temp_dir("attributes");
        let endpoint = PrintEndpoint::start(Some(dir.clone()), "127.0.0.1:0");
        let uri = endpoint.uri().expect("endpoint URI").to_string();

        let response = post(&uri, &printer_attributes_request(&uri));
        let separator = find_header_end(&response).expect("HTTP response headers");
        let ipp = &response[separator + 4..];
        assert_eq!(u16::from_be_bytes([ipp[2], ipp[3]]), STATUS_OK);
        let text = String::from_utf8_lossy(ipp);
        assert!(text.contains("printer-state"));
        assert!(text.contains("document-format-supported"));
        assert!(text.contains("operations-supported"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_unsupported_print_format_is_rejected_before_storing() {
        let dir = temp_dir("bad-format");
        let endpoint = PrintEndpoint::start(Some(dir.clone()), "127.0.0.1:0");
        let uri = endpoint.uri().expect("endpoint URI").to_string();
        let request = print_job_request(&uri, "application/x-unknown", b"not a print document");

        let response = post(&uri, &request);
        let separator = find_header_end(&response).expect("HTTP response headers");
        let ipp = &response[separator + 4..];
        assert_eq!(
            u16::from_be_bytes([ipp[2], ipp[3]]),
            STATUS_FORMAT_NOT_SUPPORTED
        );
        assert_eq!(
            std::fs::read_dir(&dir)
                .expect("read endpoint spool")
                .count(),
            0
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

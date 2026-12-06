//! Cancellable cut-job sending on a worker thread.
//!
//! The worker owns its [`Transport`], so a serial port can be moved off the UI
//! thread. It writes the encoded header and then one polyline at a time. A
//! cancellation request is checked before each polyline, so it never starts a
//! new path, and progress events are sent after each completed path. A
//! cancellation sends the profile's documented abort (the CAMM-GL III
//! `ESC.K`, which also clears the cutter's buffer) before the pen-up; a
//! transport failure just makes a best-effort pen-up. Both flush before the
//! terminal event is reported. A CAMM-GL III job also tracks the cutter's
//! reported buffer space and asks for it only when that space runs out.

use std::error::Error;
use std::fmt;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use cutbear_core::{
    CAMM_GL3_BUFFER_BYTES, CAMM_GL3_BUFFER_QUERY, ProtocolError, parse_remaining_buffer,
};

use crate::CutJob;
use crate::encode::encode_protocol_chunks;
use crate::error::PlotterError;
use crate::profile::CutterProfile;
use crate::transport::{Transport, pen_up_command};

/// Byte and path progress for a cut job.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct JobProgress {
    /// Paths whose bytes have been written and flushed.
    pub completed_paths: usize,
    /// Total paths in the job.
    pub total_paths: usize,
    /// Bytes written so far, including the command header.
    pub bytes_written: usize,
    /// Total bytes in the encoded job.
    pub total_bytes: usize,
}

impl JobProgress {
    /// Returns completed paths as a fraction from 0.0 to 1.0.
    pub fn path_fraction(self) -> f32 {
        if self.total_paths == 0 {
            1.0
        } else {
            self.completed_paths as f32 / self.total_paths as f32
        }
    }
}

/// One message from a cut worker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JobEvent {
    /// A path was written and flushed.
    Progress(JobProgress),
    /// The operator paused the job, so no further path is written until it is
    /// resumed. Bytes already handed to the transport still cut.
    Paused(JobProgress),
    /// The job continues after a pause.
    Resumed(JobProgress),
    /// Every path was written and flushed.
    Finished(JobProgress),
    /// The worker stopped before the next path because cancellation was requested.
    Cancelled(JobProgress),
    /// The transport failed after the bytes counted in progress were accepted.
    /// A flush failure may mean those bytes were not fully transmitted.
    Failed {
        /// Human-readable transport error.
        message: String,
        /// Progress at the point of failure.
        progress: JobProgress,
    },
}

impl JobEvent {
    /// Whether this event ends the job.
    pub fn is_terminal(&self) -> bool {
        !matches!(self, Self::Progress(_) | Self::Paused(_) | Self::Resumed(_))
    }
}

/// How long a paused worker waits before rechecking its flags.
const PAUSE_POLL: Duration = Duration::from_millis(5);

/// What the worker needs to know about a profile besides its encoded chunks.
#[derive(Clone, Copy)]
struct SendPlan {
    /// Pen-up command written between paths and after a stop, when the dialect
    /// has one.
    pen_up: Option<&'static [u8]>,
    /// Device-control abort that ends the instruction in progress and clears
    /// the cutter's buffer when a job is cancelled, when the profile's manual
    /// documents one.
    abort: Option<&'static [u8]>,
    /// `!MC 0`, written after a cancelled job that held its motors so the
    /// carriage can be moved by hand again.
    release: Option<&'static [u8]>,
    /// Whether the profile declares the CAMM-GL III `ESC.B` buffer query.
    queries_buffer: bool,
}

/// How often a CAMM-GL III worker asks the cutter for its remaining buffer.
const BUFFER_POLL: Duration = Duration::from_millis(20);

/// How long a worker waits for documented buffer space before it falls back to
/// the port's own handshake. A cutter that stays full this long is paused,
/// faulted, or not listening, and the handshake is the older, slower path.
const BUFFER_WAIT: Duration = Duration::from_secs(30);

/// Why a job could not be started.
#[derive(Debug)]
pub enum JobStartError {
    /// The job could not be encoded or validated.
    Encode(PlotterError),
    /// A non-HP-GL dialect encoder rejected the job.
    Protocol(ProtocolError),
    /// The worker thread could not be created.
    Spawn(io::Error),
}

impl fmt::Display for JobStartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Encode(error) => write!(f, "could not encode cut job: {error}"),
            Self::Protocol(error) => write!(f, "could not encode cut job: {error}"),
            Self::Spawn(error) => write!(f, "could not start cut worker: {error}"),
        }
    }
}

impl Error for JobStartError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Encode(error) => Some(error),
            Self::Protocol(error) => Some(error),
            Self::Spawn(error) => Some(error),
        }
    }
}

/// A running cut job, its progress channel, and its control flags.
pub struct JobHandle {
    rx: Receiver<JobEvent>,
    cancel: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl JobHandle {
    /// Requests cancellation. The worker checks this before each path. A path
    /// that is already being written or flushed is allowed to finish, then the
    /// worker lifts the blade before reporting [`JobEvent::Cancelled`].
    /// Cancelling a paused job ends it instead of waiting for a resume.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    /// Holds the job between paths until [`JobHandle::resume`]. The worker
    /// reports [`JobEvent::Paused`] once it has stopped, so the panel can say
    /// after which path it stopped. Bytes already written still cut, because a
    /// cutter's buffer is not drained by pausing the sender.
    pub fn pause(&self) {
        self.paused.store(true, Ordering::SeqCst);
    }

    /// Lets a paused job continue.
    pub fn resume(&self) {
        self.paused.store(false, Ordering::SeqCst);
    }

    /// Whether a pause has been requested and not yet cleared.
    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::SeqCst)
    }

    /// Non-blocking progress poll for an immediate-mode UI.
    pub fn try_recv(&self) -> Result<JobEvent, TryRecvError> {
        self.rx.try_recv()
    }

    /// Blocking progress poll with a deadline.
    pub fn recv_timeout(&self, timeout: Duration) -> Result<JobEvent, RecvTimeoutError> {
        self.rx.recv_timeout(timeout)
    }

    /// Waits for the worker to exit without requesting cancellation.
    pub fn join(mut self) -> thread::Result<()> {
        match self.thread.take() {
            Some(thread) => thread.join(),
            None => Ok(()),
        }
    }
}

impl Drop for JobHandle {
    /// Cancels the job and waits for the worker. The cancellation path lifts
    /// the blade, so dropping a handle does not leave a hidden sender or a
    /// machine in the cutting state.
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Encodes `job` and sends it on a worker thread.
///
/// `transport` is moved into the worker. The returned handle can poll progress,
/// cancel before the next path, and join the worker. Encoding and validation
/// happen before the thread starts, so an invalid job is returned as
/// [`JobStartError::Encode`] without creating a worker.
pub fn spawn_job<T>(
    profile: CutterProfile,
    job: CutJob,
    transport: T,
) -> Result<JobHandle, JobStartError>
where
    T: Transport + Send + 'static,
{
    spawn_job_from(profile, job, 0, transport)
}

/// Encodes `job` and sends it from the path after `completed_paths`.
///
/// The header is written again so the cutter is in a known state, then the
/// already-flushed paths are skipped. This is what a resumed batch sheet uses
/// after a failure; the checkpoint counts only paths the worker reported as
/// flushed. Pass `0` for a fresh job.
pub fn spawn_job_from<T>(
    profile: CutterProfile,
    job: CutJob,
    completed_paths: usize,
    transport: T,
) -> Result<JobHandle, JobStartError>
where
    T: Transport + Send + 'static,
{
    let chunks = encode_protocol_chunks(profile.protocol, &profile, &job)
        .map_err(JobStartError::Protocol)?;
    let plan = SendPlan {
        pen_up: pen_up_command(profile.protocol),
        abort: profile.abort_command(),
        release: profile.motor_release_command(),
        queries_buffer: profile.queries_buffer(),
    };
    let cancel = Arc::new(AtomicBool::new(false));
    let paused = Arc::new(AtomicBool::new(false));
    let worker_cancel = Arc::clone(&cancel);
    let worker_paused = Arc::clone(&paused);
    let (tx, rx) = mpsc::channel();
    let thread = thread::Builder::new()
        .name("imagebear-cut".to_string())
        .spawn(move || {
            run_job(
                chunks,
                transport,
                plan,
                worker_cancel,
                worker_paused,
                tx,
                completed_paths,
            )
        })
        .map_err(JobStartError::Spawn)?;

    Ok(JobHandle {
        rx,
        cancel,
        paused,
        thread: Some(thread),
    })
}

/// Encodes `jobs` and sends them in order on one worker thread and one
/// transport. This is what a mixed sign needs: the score job runs first and
/// the outline is cut on the same loaded media without reopening the port.
/// Each job's tool station is selected by its own header, so a profile with
/// two or more stations changes tools inline.
///
/// Every job is encoded before the worker starts, so an invalid later job
/// refuses the whole flow instead of cutting the first job and stopping.
pub fn spawn_flow<T>(
    profile: CutterProfile,
    jobs: Vec<CutJob>,
    transport: T,
) -> Result<JobHandle, JobStartError>
where
    T: Transport + Send + 'static,
{
    if jobs.is_empty() {
        return Err(JobStartError::Protocol(ProtocolError::EmptyJob));
    }
    let mut streams = Vec::with_capacity(jobs.len());
    for job in &jobs {
        streams.push(
            encode_protocol_chunks(profile.protocol, &profile, job)
                .map_err(JobStartError::Protocol)?,
        );
    }
    let plan = SendPlan {
        pen_up: pen_up_command(profile.protocol),
        abort: profile.abort_command(),
        release: profile.motor_release_command(),
        queries_buffer: profile.queries_buffer(),
    };
    let cancel = Arc::new(AtomicBool::new(false));
    let paused = Arc::new(AtomicBool::new(false));
    let worker_cancel = Arc::clone(&cancel);
    let worker_paused = Arc::clone(&paused);
    let (tx, rx) = mpsc::channel();
    let thread = thread::Builder::new()
        .name("imagebear-cut-flow".to_string())
        .spawn(move || run_flow(streams, transport, plan, worker_cancel, worker_paused, tx))
        .map_err(JobStartError::Spawn)?;

    Ok(JobHandle {
        rx,
        cancel,
        paused,
        thread: Some(thread),
    })
}

fn run_flow<T: Transport>(
    streams: Vec<Vec<String>>,
    mut transport: T,
    plan: SendPlan,
    cancel: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    tx: Sender<JobEvent>,
) {
    let SendPlan {
        pen_up,
        abort,
        release,
        queries_buffer,
    } = plan;
    let total_bytes: usize = streams.iter().flatten().map(String::len).sum();
    let total_paths: usize = streams
        .iter()
        .map(|chunks| chunks.len().saturating_sub(1))
        .sum();
    let mut progress = JobProgress {
        completed_paths: 0,
        total_paths,
        bytes_written: 0,
        total_bytes,
    };

    for chunks in streams {
        let mut room = queries_buffer.then(BufferRoom::new);
        let mut chunks = chunks.into_iter();
        let header = chunks.next().expect("encoded job includes a header");
        if cancel.load(Ordering::SeqCst) {
            stop(&mut transport, pen_up, abort, release);
            let _ = tx.send(JobEvent::Cancelled(progress));
            return;
        }
        if !wait_while_paused(&paused, &cancel, &tx, progress) {
            stop(&mut transport, pen_up, abort, release);
            let _ = tx.send(JobEvent::Cancelled(progress));
            return;
        }
        match write_chunk(&mut transport, &header, room.as_mut(), &cancel) {
            Ok(true) => {}
            Ok(false) => {
                stop(&mut transport, pen_up, abort, release);
                let _ = tx.send(JobEvent::Cancelled(progress));
                return;
            }
            Err(error) => {
                park(&mut transport, pen_up);
                send_failure(&tx, error, progress);
                return;
            }
        }
        progress.bytes_written += header.len();

        for chunk in chunks {
            if cancel.load(Ordering::SeqCst) {
                stop(&mut transport, pen_up, abort, release);
                let _ = tx.send(JobEvent::Cancelled(progress));
                return;
            }
            if !wait_while_paused(&paused, &cancel, &tx, progress) {
                stop(&mut transport, pen_up, abort, release);
                let _ = tx.send(JobEvent::Cancelled(progress));
                return;
            }
            match write_chunk(&mut transport, &chunk, room.as_mut(), &cancel) {
                Ok(true) => {}
                Ok(false) => {
                    stop(&mut transport, pen_up, abort, release);
                    let _ = tx.send(JobEvent::Cancelled(progress));
                    return;
                }
                Err(error) => {
                    park(&mut transport, pen_up);
                    send_failure(&tx, error, progress);
                    return;
                }
            }
            progress.bytes_written += chunk.len();
            if let Err(error) = transport.flush() {
                park(&mut transport, pen_up);
                send_failure(&tx, error, progress);
                return;
            }
            progress.completed_paths += 1;
            if tx.send(JobEvent::Progress(progress)).is_err() {
                return;
            }
        }
    }

    let _ = tx.send(JobEvent::Finished(progress));
}

fn run_job<T: Transport>(
    chunks: Vec<String>,
    mut transport: T,
    plan: SendPlan,
    cancel: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    tx: Sender<JobEvent>,
    completed_paths: usize,
) {
    let SendPlan {
        pen_up,
        abort,
        release,
        queries_buffer,
    } = plan;
    let total_bytes = chunks.iter().map(String::len).sum();
    let total_paths = chunks.len().saturating_sub(1);
    let completed_paths = completed_paths.min(total_paths);
    let mut progress = JobProgress {
        completed_paths,
        total_paths,
        bytes_written: 0,
        total_bytes,
    };

    if cancel.load(Ordering::SeqCst) {
        stop(&mut transport, pen_up, abort, release);
        let _ = tx.send(JobEvent::Cancelled(progress));
        return;
    }

    let mut room = queries_buffer.then(BufferRoom::new);
    let mut chunks = chunks.into_iter();
    let header = chunks.next().expect("encoded job includes a header");
    match write_chunk(&mut transport, &header, room.as_mut(), &cancel) {
        Ok(true) => {}
        Ok(false) => {
            stop(&mut transport, pen_up, abort, release);
            let _ = tx.send(JobEvent::Cancelled(progress));
            return;
        }
        Err(error) => {
            park(&mut transport, pen_up);
            send_failure(&tx, error, progress);
            return;
        }
    }
    progress.bytes_written += header.len();

    for chunk in chunks.skip(completed_paths) {
        if cancel.load(Ordering::SeqCst) {
            stop(&mut transport, pen_up, abort, release);
            let _ = tx.send(JobEvent::Cancelled(progress));
            return;
        }
        if !wait_while_paused(&paused, &cancel, &tx, progress) {
            stop(&mut transport, pen_up, abort, release);
            let _ = tx.send(JobEvent::Cancelled(progress));
            return;
        }
        match write_chunk(&mut transport, &chunk, room.as_mut(), &cancel) {
            Ok(true) => {}
            Ok(false) => {
                stop(&mut transport, pen_up, abort, release);
                let _ = tx.send(JobEvent::Cancelled(progress));
                return;
            }
            Err(error) => {
                park(&mut transport, pen_up);
                send_failure(&tx, error, progress);
                return;
            }
        }
        progress.bytes_written += chunk.len();
        if let Err(error) = transport.flush() {
            park(&mut transport, pen_up);
            send_failure(&tx, error, progress);
            return;
        }
        progress.completed_paths += 1;
        if tx.send(JobEvent::Progress(progress)).is_err() {
            return;
        }
    }

    let _ = tx.send(JobEvent::Finished(progress));
}

/// Holds the worker between paths while the job is paused.
///
/// Reports [`JobEvent::Paused`] once on entering the pause and
/// [`JobEvent::Resumed`] when the job continues. Returns `false` when a
/// cancellation arrived first, so a paused job can still be stopped.
fn wait_while_paused(
    paused: &AtomicBool,
    cancel: &AtomicBool,
    tx: &Sender<JobEvent>,
    progress: JobProgress,
) -> bool {
    if !paused.load(Ordering::SeqCst) {
        return true;
    }
    let _ = tx.send(JobEvent::Paused(progress));
    while paused.load(Ordering::SeqCst) {
        if cancel.load(Ordering::SeqCst) {
            return false;
        }
        thread::sleep(PAUSE_POLL);
    }
    let _ = tx.send(JobEvent::Resumed(progress));
    true
}

/// Writes one chunk, waiting for documented buffer space first when the
/// profile declares the CAMM-GL III query.
///
/// Returns `Ok(false)` when cancellation arrived while it was waiting, so the
/// caller can lift the blade without starting a path it will not finish.
fn write_chunk<T: Transport>(
    transport: &mut T,
    chunk: &str,
    room: Option<&mut BufferRoom>,
    cancel: &AtomicBool,
) -> Result<bool, T::Error> {
    let ready = match room {
        Some(room) => room.wait(transport, chunk.len(), cancel),
        None => true,
    };
    if !ready {
        return Ok(false);
    }
    transport.write_all(chunk.as_bytes())?;
    Ok(true)
}

/// What the cutter last reported about its free I/O buffer.
///
/// The documented CAMM-GL III `ESC.B` query answers with the free bytes of a
/// 1024-byte buffer. The worker spends that answer by subtracting the bytes it
/// writes and asks again only when the estimate runs out, so a long job costs
/// one round trip per bufferful instead of one per path.
struct BufferRoom {
    /// Free bytes from the last answer, minus what has been written since.
    /// Starts at zero, so the first chunk asks before it trusts anything.
    free: usize,
    /// Set once the machine cannot be asked: no read channel, an unreadable
    /// answer, a failed read, or a wait that timed out. The rest of the job
    /// streams, leaving the wait to the port's own flow control.
    unavailable: bool,
}

impl BufferRoom {
    const fn new() -> Self {
        Self {
            free: 0,
            unavailable: false,
        }
    }

    /// Reserves room for `bytes`, asking the cutter while it reports too
    /// little.
    ///
    /// A chunk can be larger than the buffer; the machine drains it while it
    /// cuts, so room for one buffer's worth is enough to make progress.
    /// Returns `false` when cancellation arrived first.
    fn wait<T: Transport>(&mut self, transport: &mut T, bytes: usize, cancel: &AtomicBool) -> bool {
        let needed = bytes.min(CAMM_GL3_BUFFER_BYTES);
        if self.unavailable || self.free >= needed {
            self.free = self.free.saturating_sub(needed);
            return true;
        }
        let deadline = Instant::now() + BUFFER_WAIT;
        loop {
            match transport.query(CAMM_GL3_BUFFER_QUERY) {
                Ok(Some(answer)) => match parse_remaining_buffer(&answer) {
                    Ok(free) => {
                        self.free = free;
                        if free >= needed {
                            self.free -= needed;
                            return true;
                        }
                    }
                    Err(_) => {
                        self.unavailable = true;
                        return true;
                    }
                },
                // A write-only port, or a read that failed or timed out: stop
                // asking for the rest of this job rather than failing a cut
                // that may already have paths on the machine.
                _ => {
                    self.unavailable = true;
                    return true;
                }
            }
            if cancel.load(Ordering::SeqCst) {
                return false;
            }
            if Instant::now() >= deadline {
                self.unavailable = true;
                return true;
            }
            thread::sleep(BUFFER_POLL);
        }
    }
}

/// Stops a cancelled job on the machine.
///
/// A profile with a documented device-control abort sends it first: `ESC.K`
/// ends the CAMM-GL III instruction in progress and clears the cutter's data
/// buffer, so the machine stops instead of cutting everything already
/// streamed. The best-effort pen-up follows so the blade is lifted. A profile
/// without a documented abort gets the pen-up alone, which is what every
/// profile got before. A job that held its motors then releases them, so the
/// carriage can be moved by hand without power-cycling the cutter.
fn stop<T: Transport>(
    transport: &mut T,
    pen_up: Option<&'static [u8]>,
    abort: Option<&'static [u8]>,
    release: Option<&'static [u8]>,
) {
    if let Some(command) = abort {
        let _ = transport.write_all(command);
    }
    let _ = transport.park(pen_up);
    if let Some(command) = release {
        let _ = transport.write_all(command);
        let _ = transport.flush();
    }
}

/// Best-effort pen-up after a stop or transport failure. The park failure is
/// deliberately ignored so the original cancellation or transport error is kept.
fn park<T: Transport>(transport: &mut T, command: Option<&'static [u8]>) {
    let _ = transport.park(command);
}

fn send_failure<E: fmt::Display>(tx: &Sender<JobEvent>, error: E, progress: JobProgress) {
    let _ = tx.send(JobEvent::Failed {
        message: error.to_string(),
        progress,
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        CAMM1_CM24, CutterLimits, CutterProfile, CutterSettings, PNC900, Point, Polyline, Protocol,
        ToolCommands, encode_job, encode_job_chunks, encode_protocol, encode_protocol_chunks,
    };
    use std::collections::VecDeque;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicUsize;

    fn two_path_job() -> CutJob {
        CutJob::new(
            vec![
                Polyline {
                    points: vec![Point::new(0.0, 0.0), Point::new(10.0, 0.0)],
                    closed: false,
                },
                Polyline {
                    points: vec![Point::new(10.0, 10.0), Point::new(20.0, 10.0)],
                    closed: false,
                },
            ],
            CutterSettings::new(80, 100),
        )
    }

    #[derive(Clone, Default)]
    struct RecordingTransport {
        written: Arc<Mutex<Vec<u8>>>,
        flush_count: Arc<AtomicUsize>,
    }

    impl Transport for RecordingTransport {
        type Error = String;

        fn write_all(&mut self, bytes: &[u8]) -> Result<(), Self::Error> {
            self.written
                .lock()
                .expect("recording lock poisoned")
                .extend_from_slice(bytes);
            Ok(())
        }

        fn flush(&mut self) -> Result<(), Self::Error> {
            self.flush_count.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    fn collect_events(handle: &JobHandle) -> Vec<JobEvent> {
        let mut events = Vec::new();
        loop {
            let event = handle
                .recv_timeout(Duration::from_secs(2))
                .expect("worker should report an event");
            let terminal = event.is_terminal();
            events.push(event);
            if terminal {
                break;
            }
        }
        events
    }

    #[test]
    fn sends_a_score_and_cut_flow_with_automatic_tool_stations() {
        let profile = CutterProfile {
            limits: CutterLimits {
                tool_stations: 2,
                ..CAMM1_CM24.limits
            },
            ..CAMM1_CM24
        };
        let score = two_path_job().with_tool_station(1);
        let cut = two_path_job().with_tool_station(2);
        let expected = format!(
            "{}{}",
            encode_job(&profile, &score).expect("score should encode"),
            encode_job(&profile, &cut).expect("cut should encode")
        );
        let transport = RecordingTransport::default();
        let written = Arc::clone(&transport.written);
        let flush_count = Arc::clone(&transport.flush_count);

        let handle = spawn_flow(profile, vec![score, cut], transport).expect("flow should start");
        let events = collect_events(&handle);
        handle.join().expect("flow should exit cleanly");

        let bytes = written.lock().expect("recording lock poisoned");
        let stream = String::from_utf8_lossy(&bytes);
        assert_eq!(bytes.as_slice(), expected.as_bytes());
        assert!(stream.contains("IN;PU;SP1;"));
        assert!(stream.contains("IN;PU;SP2;"));
        assert_eq!(flush_count.load(Ordering::SeqCst), 4);
        assert!(matches!(events.last(), Some(JobEvent::Finished(_))));
    }

    #[test]
    fn sends_every_path_and_reports_progress() {
        let job = two_path_job();
        let chunks = encode_job_chunks(&CAMM1_CM24, &job).expect("job should encode");
        let expected = encode_job(&CAMM1_CM24, &job).expect("job should encode");
        let first_bytes = chunks[0].len() + chunks[1].len();
        let transport = RecordingTransport::default();
        let written = Arc::clone(&transport.written);
        let flush_count = Arc::clone(&transport.flush_count);

        let handle = spawn_job(CAMM1_CM24, job, transport).expect("worker should start");
        let events = collect_events(&handle);
        handle.join().expect("worker should exit cleanly");

        let bytes = written.lock().expect("recording lock poisoned");
        assert_eq!(bytes.as_slice(), expected.as_bytes());
        assert_eq!(String::from_utf8_lossy(&bytes).matches("PU;").count(), 3);
        assert_eq!(flush_count.load(Ordering::SeqCst), 2);
        assert_eq!(
            events,
            vec![
                JobEvent::Progress(JobProgress {
                    completed_paths: 1,
                    total_paths: 2,
                    bytes_written: first_bytes,
                    total_bytes: expected.len(),
                }),
                JobEvent::Progress(JobProgress {
                    completed_paths: 2,
                    total_paths: 2,
                    bytes_written: expected.len(),
                    total_bytes: expected.len(),
                }),
                JobEvent::Finished(JobProgress {
                    completed_paths: 2,
                    total_paths: 2,
                    bytes_written: expected.len(),
                    total_bytes: expected.len(),
                }),
            ]
        );
    }

    #[test]
    fn resume_skips_the_paths_that_were_already_flushed() {
        let job = two_path_job();
        let chunks = encode_job_chunks(&CAMM1_CM24, &job).expect("job should encode");
        let expected = format!("{}{}", chunks[0], chunks[2]);
        let transport = RecordingTransport::default();
        let written = Arc::clone(&transport.written);
        let flush_count = Arc::clone(&transport.flush_count);

        let handle =
            spawn_job_from(CAMM1_CM24, job, 1, transport).expect("resumed worker should start");
        let events = collect_events(&handle);
        handle.join().expect("worker should exit cleanly");

        assert_eq!(
            written.lock().expect("recording lock poisoned").as_slice(),
            expected.as_bytes()
        );
        assert_eq!(flush_count.load(Ordering::SeqCst), 1);
        assert!(matches!(
            &events[0],
            JobEvent::Progress(progress)
                if progress.completed_paths == 2
                    && progress.total_paths == 2
                    && progress.bytes_written == expected.len()
        ));
        assert!(matches!(
            events.last(),
            Some(JobEvent::Finished(progress))
                if progress.completed_paths == 2 && progress.total_paths == 2
        ));
    }

    struct GatedTransport {
        written: Arc<Mutex<Vec<u8>>>,
        writes: Arc<AtomicUsize>,
        blocked: Sender<()>,
        release: Receiver<()>,
    }

    impl Transport for GatedTransport {
        type Error = String;

        fn write_all(&mut self, bytes: &[u8]) -> Result<(), Self::Error> {
            let write_index = self.writes.fetch_add(1, Ordering::SeqCst);
            {
                self.written
                    .lock()
                    .expect("recording lock poisoned")
                    .extend_from_slice(bytes);
            }
            if write_index == 1 {
                let _ = self.blocked.send(());
                let _ = self.release.recv_timeout(Duration::from_secs(2));
            }
            Ok(())
        }

        fn flush(&mut self) -> Result<(), Self::Error> {
            Ok(())
        }
    }

    #[test]
    fn a_flow_scores_before_it_cuts_on_one_transport() {
        let score = two_path_job();
        let cut = two_path_job();
        let mut expected = encode_job(&CAMM1_CM24, &score).expect("score job should encode");
        expected.push_str(&encode_job(&CAMM1_CM24, &cut).expect("cut job should encode"));
        let transport = RecordingTransport::default();
        let written = Arc::clone(&transport.written);
        let flush_count = Arc::clone(&transport.flush_count);

        let handle =
            spawn_flow(CAMM1_CM24, vec![score, cut], transport).expect("flow worker should start");
        let events = collect_events(&handle);
        handle.join().expect("worker should exit cleanly");

        assert_eq!(
            written.lock().expect("recording lock poisoned").as_slice(),
            expected.as_bytes()
        );
        assert_eq!(flush_count.load(Ordering::SeqCst), 4);
        assert!(matches!(
            events.last(),
            Some(JobEvent::Finished(progress))
                if progress.completed_paths == 4 && progress.total_paths == 4
        ));
    }

    #[test]
    fn an_empty_flow_fails_before_starting_a_worker() {
        let result = spawn_flow(CAMM1_CM24, Vec::new(), RecordingTransport::default());

        assert!(matches!(
            result,
            Err(JobStartError::Protocol(ProtocolError::EmptyJob))
        ));
    }

    #[test]
    fn an_invalid_later_job_refuses_the_whole_flow() {
        let score = two_path_job();
        let empty = CutJob::new(Vec::new(), CutterSettings::new(80, 100));

        let result = spawn_flow(
            CAMM1_CM24,
            vec![score, empty],
            RecordingTransport::default(),
        );

        assert!(matches!(
            result,
            Err(JobStartError::Protocol(ProtocolError::EmptyJob))
        ));
    }

    #[test]
    fn cancellation_stops_before_the_next_path() {
        let job = two_path_job();
        let chunks = encode_job_chunks(&CAMM1_CM24, &job).expect("job should encode");
        let expected = format!("{}{}PU;", chunks[0], chunks[1]);
        let written = Arc::new(Mutex::new(Vec::new()));
        let (blocked_tx, blocked_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let transport = GatedTransport {
            written: Arc::clone(&written),
            writes: Arc::new(AtomicUsize::new(0)),
            blocked: blocked_tx,
            release: release_rx,
        };

        let handle = spawn_job(CAMM1_CM24, job, transport).expect("worker should start");
        blocked_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker should reach the first path");
        handle.cancel();
        release_tx.send(()).expect("release worker");

        let events = collect_events(&handle);
        handle.join().expect("worker should exit cleanly");

        assert_eq!(
            written.lock().expect("recording lock poisoned").as_slice(),
            expected.as_bytes()
        );
        assert!(matches!(
            events.last(),
            Some(JobEvent::Cancelled(progress))
                if progress.completed_paths == 1 && progress.total_paths == 2
        ));
    }

    #[test]
    fn a_pause_holds_the_next_path_until_resume() {
        let job = two_path_job();
        let chunks = encode_job_chunks(&CAMM1_CM24, &job).expect("job should encode");
        let expected = chunks.concat();
        let written = Arc::new(Mutex::new(Vec::new()));
        let (blocked_tx, blocked_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let transport = GatedTransport {
            written: Arc::clone(&written),
            writes: Arc::new(AtomicUsize::new(0)),
            blocked: blocked_tx,
            release: release_rx,
        };

        let handle = spawn_job(CAMM1_CM24, job, transport).expect("worker should start");
        blocked_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker should reach the first path");
        handle.pause();
        assert!(handle.is_paused());
        release_tx.send(()).expect("release worker");

        let paused = loop {
            match handle
                .recv_timeout(Duration::from_secs(2))
                .expect("worker should report the pause")
            {
                JobEvent::Paused(progress) => break progress,
                JobEvent::Progress(_) => {}
                other => panic!("unexpected event before the pause: {other:?}"),
            }
        };
        assert_eq!(paused.completed_paths, 1);
        assert_eq!(
            written.lock().expect("recording lock poisoned").as_slice(),
            format!("{}{}", chunks[0], chunks[1]).as_bytes(),
            "the path in flight finishes but the next one waits"
        );

        handle.resume();
        assert!(!handle.is_paused());
        let events = collect_events(&handle);
        handle.join().expect("worker should exit cleanly");

        assert!(matches!(events.first(), Some(JobEvent::Resumed(_))));
        assert!(matches!(
            events.last(),
            Some(JobEvent::Finished(progress))
                if progress.completed_paths == 2 && progress.total_paths == 2
        ));
        assert_eq!(
            written.lock().expect("recording lock poisoned").as_slice(),
            expected.as_bytes()
        );
    }

    #[test]
    fn cancelling_a_paused_job_stops_it_before_the_next_path() {
        let job = two_path_job();
        let chunks = encode_job_chunks(&CAMM1_CM24, &job).expect("job should encode");
        let expected = format!("{}{}PU;", chunks[0], chunks[1]);
        let written = Arc::new(Mutex::new(Vec::new()));
        let (blocked_tx, blocked_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let transport = GatedTransport {
            written: Arc::clone(&written),
            writes: Arc::new(AtomicUsize::new(0)),
            blocked: blocked_tx,
            release: release_rx,
        };

        let handle = spawn_job(CAMM1_CM24, job, transport).expect("worker should start");
        blocked_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker should reach the first path");
        handle.pause();
        release_tx.send(()).expect("release worker");

        loop {
            match handle
                .recv_timeout(Duration::from_secs(2))
                .expect("worker should report the pause")
            {
                JobEvent::Paused(progress) => {
                    assert_eq!(progress.completed_paths, 1);
                    break;
                }
                JobEvent::Progress(_) => {}
                other => panic!("unexpected event before the pause: {other:?}"),
            }
        }

        handle.cancel();
        let events = collect_events(&handle);
        handle.join().expect("worker should exit cleanly");

        assert!(matches!(
            events.last(),
            Some(JobEvent::Cancelled(progress)) if progress.completed_paths == 1
        ));
        assert_eq!(
            written.lock().expect("recording lock poisoned").as_slice(),
            expected.as_bytes(),
            "the held path never writes"
        );
    }

    struct FailingTransport {
        written: Arc<Mutex<Vec<u8>>>,
        writes: Arc<AtomicUsize>,
    }

    impl FailingTransport {
        fn new() -> Self {
            Self {
                written: Arc::new(Mutex::new(Vec::new())),
                writes: Arc::new(AtomicUsize::new(0)),
            }
        }
    }

    impl Transport for FailingTransport {
        type Error = String;

        fn write_all(&mut self, bytes: &[u8]) -> Result<(), Self::Error> {
            let write = self.writes.fetch_add(1, Ordering::SeqCst);
            if write == 1 {
                return Err("serial write failed".to_string());
            }
            self.written
                .lock()
                .expect("failure recording lock poisoned")
                .extend_from_slice(bytes);
            Ok(())
        }

        fn flush(&mut self) -> Result<(), Self::Error> {
            Ok(())
        }
    }

    #[test]
    fn transport_failure_is_reported_after_a_pen_up_attempt() {
        let job = two_path_job();
        let chunks = encode_job_chunks(&CAMM1_CM24, &job).expect("job should encode");
        let transport = FailingTransport::new();
        let written = Arc::clone(&transport.written);

        let handle = spawn_job(CAMM1_CM24, job, transport).expect("worker should start");
        let events = collect_events(&handle);
        handle.join().expect("worker should exit cleanly");

        assert!(matches!(
            events.last(),
            Some(JobEvent::Failed { message, progress })
                if message.contains("serial write failed") && progress.completed_paths == 0
        ));
        assert_eq!(
            written
                .lock()
                .expect("failure recording lock poisoned")
                .as_slice(),
            format!("{}PU;", chunks[0]).as_bytes()
        );
    }

    #[test]
    fn dropping_a_running_handle_lifts_the_blade() {
        let job = two_path_job();
        let written = Arc::new(Mutex::new(Vec::new()));
        let (blocked_tx, blocked_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let transport = GatedTransport {
            written: Arc::clone(&written),
            writes: Arc::new(AtomicUsize::new(0)),
            blocked: blocked_tx,
            release: release_rx,
        };

        let handle = spawn_job(CAMM1_CM24, job, transport).expect("worker should start");
        blocked_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker should reach the first path");
        // Cancel before releasing the blocked write, so the worker sees the
        // flag at its next chunk boundary instead of racing to the last path.
        handle.cancel();
        let dropped = thread::spawn(move || drop(handle));
        release_tx.send(()).expect("release worker");
        dropped.join().expect("drop should join the worker");

        let bytes = written.lock().expect("recording lock poisoned");
        assert!(
            bytes.ends_with(b"PU;"),
            "dropping a job should finish with a pen-up: {:?}",
            String::from_utf8_lossy(&bytes)
        );
        assert!(
            !bytes.contains(&0x1b),
            "a profile without a documented abort sends none: {:?}",
            String::from_utf8_lossy(&bytes)
        );
    }

    #[test]
    fn cancelling_a_camm_gl3_job_sends_the_documented_abort() {
        let job = two_path_job();
        let written = Arc::new(Mutex::new(Vec::new()));
        let (blocked_tx, blocked_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let transport = GatedTransport {
            written: Arc::clone(&written),
            writes: Arc::new(AtomicUsize::new(0)),
            blocked: blocked_tx,
            release: release_rx,
        };

        let handle = spawn_job(PNC900, job, transport).expect("worker should start");
        blocked_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker should reach the first path");
        // Cancel before releasing the blocked write, so the worker sees the
        // flag at its next chunk boundary instead of racing to the last path.
        handle.cancel();
        let dropped = thread::spawn(move || drop(handle));
        release_tx.send(()).expect("release worker");
        dropped.join().expect("drop should join the worker");

        let bytes = written.lock().expect("recording lock poisoned");
        assert!(
            bytes.ends_with(b"\x1b.KPU;"),
            "the ESC.K abort precedes the pen-up: {:?}",
            String::from_utf8_lossy(&bytes)
        );
    }

    #[test]
    fn cancelling_a_held_job_releases_its_motors() {
        let profile = CutterProfile {
            motor_hold: true,
            ..PNC900
        };
        let written = Arc::new(Mutex::new(Vec::new()));
        let (blocked_tx, blocked_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let transport = GatedTransport {
            written: Arc::clone(&written),
            writes: Arc::new(AtomicUsize::new(0)),
            blocked: blocked_tx,
            release: release_rx,
        };

        let handle = spawn_job(profile, two_path_job(), transport).expect("worker should start");
        blocked_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker should reach the first path");
        // Cancel before releasing the blocked write, so the worker sees the
        // flag at its next chunk boundary instead of racing to the last path.
        handle.cancel();
        let dropped = thread::spawn(move || drop(handle));
        release_tx.send(()).expect("release worker");
        dropped.join().expect("drop should join the worker");

        let bytes = written.lock().expect("recording lock poisoned");
        let text = String::from_utf8_lossy(&bytes);
        assert!(
            bytes.ends_with(b"!MC0;"),
            "a cancelled held job releases its motors: {text:?}"
        );
        assert!(
            text.contains("!MC;"),
            "the held job energised its motors first: {text:?}"
        );
    }

    #[test]
    fn invalid_job_fails_before_starting_a_worker() {
        let job = CutJob::new(Vec::new(), CutterSettings::new(80, 100));

        let result = spawn_job(CAMM1_CM24, job, RecordingTransport::default());

        assert!(matches!(
            result,
            Err(JobStartError::Protocol(ProtocolError::EmptyJob))
        ));
    }

    fn gpgl_profile() -> CutterProfile {
        CutterProfile {
            protocol: Protocol::Gpgl,
            ..CAMM1_CM24
        }
    }

    #[test]
    fn a_gpgl_profile_sends_its_own_stream() {
        let profile = gpgl_profile();
        let job = two_path_job();
        let expected = encode_protocol(Protocol::Gpgl, &profile, &job).expect("job should encode");
        let transport = RecordingTransport::default();
        let written = Arc::clone(&transport.written);

        let handle = spawn_job(profile, job, transport).expect("worker should start");
        let events = collect_events(&handle);
        handle.join().expect("worker should exit cleanly");

        assert_eq!(
            written.lock().expect("recording lock poisoned").as_slice(),
            expected.as_bytes()
        );
        assert!(matches!(
            events.last(),
            Some(JobEvent::Finished(progress))
                if progress.completed_paths == 2 && progress.total_paths == 2
        ));
    }

    #[test]
    fn a_failed_gpgl_job_lifts_without_writing_an_hpgl_park() {
        let profile = gpgl_profile();
        let job = two_path_job();
        let header = encode_protocol_chunks(Protocol::Gpgl, &profile, &job)
            .expect("job should encode")
            .remove(0);
        let transport = FailingTransport::new();
        let written = Arc::clone(&transport.written);

        let handle = spawn_job(profile, job, transport).expect("worker should start");
        let events = collect_events(&handle);
        handle.join().expect("worker should exit cleanly");

        let bytes = written.lock().expect("failure recording lock poisoned");
        assert_eq!(bytes.as_slice(), header.as_bytes());
        assert!(!String::from_utf8_lossy(&bytes).contains("PU;"));
        assert!(matches!(
            events.last(),
            Some(JobEvent::Failed { message, .. }) if message.contains("serial write failed")
        ));
    }

    fn camm_gl3_profile() -> CutterProfile {
        CutterProfile {
            tool_commands: ToolCommands::Station,
            ..CAMM1_CM24
        }
    }

    /// What [`BufferTransport`] answers the buffer query with.
    #[derive(Clone, Copy)]
    enum BufferAnswer {
        /// Scripted remaining-capacity values.
        Room,
        /// Text that is not a byte count.
        Unreadable,
        /// A read that fails, as a timed-out serial read does.
        Failed,
    }

    /// A fake cutter port that answers the CAMM-GL III buffer query from a
    /// scripted list of remaining-capacity values and records every exchange.
    struct BufferTransport {
        log: Arc<Mutex<Vec<String>>>,
        written: Arc<Mutex<Vec<u8>>>,
        room: Arc<Mutex<VecDeque<usize>>>,
        answer: BufferAnswer,
    }

    impl BufferTransport {
        /// Repeats the last scripted value once the list runs out.
        fn with_room(room: impl IntoIterator<Item = usize>) -> Self {
            Self::with_answer(BufferAnswer::Room, 0).with_script(room)
        }

        fn with_answer(answer: BufferAnswer, room: usize) -> Self {
            Self {
                log: Arc::new(Mutex::new(Vec::new())),
                written: Arc::new(Mutex::new(Vec::new())),
                room: Arc::new(Mutex::new(VecDeque::from([room]))),
                answer,
            }
        }

        fn with_script(self, room: impl IntoIterator<Item = usize>) -> Self {
            *self.room.lock().expect("buffer room poisoned") = room.into_iter().collect();
            self
        }
    }

    impl Transport for BufferTransport {
        type Error = String;

        fn write_all(&mut self, bytes: &[u8]) -> Result<(), Self::Error> {
            self.log
                .lock()
                .expect("buffer log poisoned")
                .push(format!("write {}", bytes.len()));
            self.written
                .lock()
                .expect("buffer recording poisoned")
                .extend_from_slice(bytes);
            Ok(())
        }

        fn flush(&mut self) -> Result<(), Self::Error> {
            Ok(())
        }

        fn query(&mut self, command: &[u8]) -> Result<Option<String>, String> {
            assert_eq!(command, CAMM_GL3_BUFFER_QUERY);
            match self.answer {
                BufferAnswer::Room => {
                    let mut room = self.room.lock().expect("buffer room poisoned");
                    let value = if room.len() > 1 {
                        room.pop_front().expect("scripted buffer room")
                    } else {
                        room.front().copied().unwrap_or(0)
                    };
                    drop(room);
                    self.log
                        .lock()
                        .expect("buffer log poisoned")
                        .push(format!("query {value}"));
                    Ok(Some(format!("{value}\r")))
                }
                BufferAnswer::Unreadable => {
                    self.log
                        .lock()
                        .expect("buffer log poisoned")
                        .push("query ?".to_string());
                    Ok(Some("not a number\r".to_string()))
                }
                BufferAnswer::Failed => {
                    self.log
                        .lock()
                        .expect("buffer log poisoned")
                        .push("query !".to_string());
                    Err("read timeout".to_string())
                }
            }
        }
    }

    #[test]
    fn a_camm_gl3_job_waits_for_the_documented_buffer_space() {
        let profile = camm_gl3_profile();
        let job = two_path_job();
        let expected = encode_job(&profile, &job).expect("job should encode");
        let transport = BufferTransport::with_room([0, CAMM_GL3_BUFFER_BYTES]);
        let log = Arc::clone(&transport.log);
        let written = Arc::clone(&transport.written);

        let handle = spawn_job(profile, job, transport).expect("worker should start");
        let events = collect_events(&handle);
        handle.join().expect("worker should exit cleanly");

        let log = log.lock().expect("buffer log poisoned").clone();
        assert_eq!(log[0], "query 0", "the worker asks before it writes");
        assert_eq!(
            log[1],
            format!("query {CAMM_GL3_BUFFER_BYTES}"),
            "it asks again instead of writing into a full buffer"
        );
        assert!(
            log[2].starts_with("write "),
            "the first write follows the answer: {log:?}"
        );
        assert_eq!(
            written
                .lock()
                .expect("buffer recording poisoned")
                .as_slice(),
            expected.as_bytes()
        );
        assert!(matches!(
            events.last(),
            Some(JobEvent::Finished(progress))
                if progress.completed_paths == 2 && progress.total_paths == 2
        ));
    }

    #[test]
    fn a_write_only_transport_keeps_the_serial_handshake() {
        let profile = camm_gl3_profile();
        let job = two_path_job();
        let expected = encode_job(&profile, &job).expect("job should encode");
        let transport = RecordingTransport::default();
        let written = Arc::clone(&transport.written);

        let handle = spawn_job(profile, job, transport).expect("worker should start");
        let events = collect_events(&handle);
        handle.join().expect("worker should exit cleanly");

        assert_eq!(
            written.lock().expect("recording lock poisoned").as_slice(),
            expected.as_bytes(),
            "a transport without a read channel writes straight through"
        );
        assert!(matches!(events.last(), Some(JobEvent::Finished(_))));
    }

    /// How often the fake cutter was asked for its buffer space.
    fn buffer_queries(log: &Arc<Mutex<Vec<String>>>) -> usize {
        log.lock()
            .expect("buffer log poisoned")
            .iter()
            .filter(|entry| entry.starts_with("query"))
            .count()
    }

    #[test]
    fn the_buffer_space_is_spent_before_the_cutter_is_asked_again() {
        let profile = camm_gl3_profile();
        let job = two_path_job();
        let transport = BufferTransport::with_room([CAMM_GL3_BUFFER_BYTES]);
        let log = Arc::clone(&transport.log);

        let handle = spawn_job(profile, job, transport).expect("worker should start");
        let events = collect_events(&handle);
        handle.join().expect("worker should exit cleanly");

        assert_eq!(
            buffer_queries(&log),
            1,
            "a whole buffer of answers covers a short job: {:?}",
            log.lock().expect("buffer log poisoned")
        );
        assert!(matches!(events.last(), Some(JobEvent::Finished(_))));
    }

    #[test]
    fn an_unreadable_buffer_answer_streams_the_rest_of_the_job() {
        let profile = camm_gl3_profile();
        let job = two_path_job();
        let expected = encode_job(&profile, &job).expect("job should encode");
        let transport = BufferTransport::with_answer(BufferAnswer::Unreadable, 0);
        let log = Arc::clone(&transport.log);
        let written = Arc::clone(&transport.written);

        let handle = spawn_job(profile, job, transport).expect("worker should start");
        let events = collect_events(&handle);
        handle.join().expect("worker should exit cleanly");

        assert_eq!(buffer_queries(&log), 1, "a garbled answer stops the asking");
        assert_eq!(
            written
                .lock()
                .expect("buffer recording poisoned")
                .as_slice(),
            expected.as_bytes()
        );
        assert!(matches!(events.last(), Some(JobEvent::Finished(_))));
    }

    #[test]
    fn a_failed_buffer_query_does_not_fail_the_cut() {
        let profile = camm_gl3_profile();
        let job = two_path_job();
        let expected = encode_job(&profile, &job).expect("job should encode");
        let transport = BufferTransport::with_answer(BufferAnswer::Failed, 0);
        let log = Arc::clone(&transport.log);
        let written = Arc::clone(&transport.written);

        let handle = spawn_job(profile, job, transport).expect("worker should start");
        let events = collect_events(&handle);
        handle.join().expect("worker should exit cleanly");

        assert_eq!(buffer_queries(&log), 1, "a failed read stops the asking");
        assert_eq!(
            written
                .lock()
                .expect("buffer recording poisoned")
                .as_slice(),
            expected.as_bytes(),
            "a job that is already cutting keeps streaming"
        );
        assert!(matches!(events.last(), Some(JobEvent::Finished(_))));
    }

    #[test]
    fn a_full_buffer_still_stops_when_the_job_is_cancelled() {
        let transport = BufferTransport::with_room([0]);
        let written = Arc::clone(&transport.written);

        let handle =
            spawn_job(camm_gl3_profile(), two_path_job(), transport).expect("worker should start");
        thread::sleep(Duration::from_millis(30));
        handle.cancel();
        let events = collect_events(&handle);
        handle.join().expect("worker should exit cleanly");

        assert!(matches!(events.last(), Some(JobEvent::Cancelled(_))));
        assert_eq!(
            written
                .lock()
                .expect("buffer recording poisoned")
                .as_slice(),
            b"\x1b.KPU;",
            "nothing is written into a full buffer beyond the abort and pen-up"
        );
    }
}

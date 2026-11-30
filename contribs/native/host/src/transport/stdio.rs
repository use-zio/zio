//! Bounded NDJSON and Content-Length framing over the host's own stdin/stdout.
//!
//! The reader thread (or socket thread) of a worker or an ACP server is
//! literally the host process; this module owns the buffering for that
//! stream so the eval side never has to touch a raw `Read`/`Write`.
//! NDJSON framing is used by workers; Content-Length framing is used by
//! the language server and any JSON-RPC peer. A truncated frame is an
//! error; clean EOF is a status. Both distinguish themselves so callers
//! can decide whether to retry, reconnect or shut down.
//!
//! Two backends carry the same contract:
//!
//! * Unix puts stdin into non-blocking mode and polls it, so a read can
//!   give up on its deadline without blocking the eval thread.
//! * Windows has no `poll` and no way to make a pipe read return "not
//!   yet", so a background reader thread hands the bytes over a bounded
//!   channel instead; the deadline is enforced on the channel wait.
//!
//! The bounded channel is also the backpressure: a peer that writes
//! faster than the consumer reads stops at the pipe, on both backends.

use std::io::{self, Write};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde_json::Value as Json;

use super::framing;

#[cfg(unix)]
use std::io::{BufReader, Read};
#[cfg(unix)]
use std::os::fd::AsRawFd;

#[cfg(not(unix))]
use std::io::Read;

struct Caps {
    ndjson_line: usize,
    rpc_headers: usize,
    rpc_body: usize,
}

// Frame byte caps mirror ProcessConfig's defaults.
const CAPS: Caps = Caps {
    ndjson_line: 1 << 20,
    rpc_headers: 16 * 1024,
    rpc_body: 1 << 20,
};

/// Outcome of a single read attempt; matches the wire envelope callers expect.
pub(crate) enum Frame {
    Value(Json),
    Timeout,
    Eof,
}

fn bad(message: impl AsRef<str>) -> zio_core::error::EvalError {
    zio_core::error::EvalError::custom(format!("protocol-violation: stdio: {}", message.as_ref()))
}

fn into_io(error: io::Error) -> zio_core::error::EvalError {
    zio_core::error::EvalError::custom(format!("backend-failed: stdio: {error}"))
}

// ── Unix backend ─────────────────────────────────────────────────

#[cfg(unix)]
struct State {
    reader: BufReader<std::io::Stdin>,
    eof: bool,
}

#[cfg(unix)]
impl State {
    fn new() -> Self {
        let stdin = std::io::stdin();
        // Non-blocking lets a read give up on the deadline without spawning
        // a thread for the host. A single eval thread serialises stdin.
        if let Err(error) = nonblocking(stdin.as_raw_fd()) {
            // If O_NONBLOCK can't be set (rare; would require a non-Unix
            // build), stdio read falls back to blocking and the deadline
            // is enforced only by the wait above it.
            let _ = error;
        }
        Self {
            reader: BufReader::with_capacity(8 * 1024, stdin),
            eof: false,
        }
    }
}

#[cfg(unix)]
fn nonblocking(fd: std::os::fd::RawFd) -> std::io::Result<()> {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(unix)]
fn poll_fd(fd: std::os::fd::RawFd, events: i16, timeout: Duration) -> std::io::Result<bool> {
    let deadline = Instant::now() + timeout;
    loop {
        let mut descriptor = libc::pollfd {
            fd,
            events,
            revents: 0,
        };
        let remaining = deadline.saturating_duration_since(Instant::now());
        let result = unsafe {
            libc::poll(
                &mut descriptor,
                1,
                remaining.as_millis().min(i32::MAX as u128) as i32,
            )
        };
        if result < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        return Ok(result > 0
            && descriptor.revents & (events | libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)
                != 0);
    }
}

/// Bounded NDJSON frame read over the host's stdin.
///
/// - clean EOF before any byte: `Frame::Eof`
/// - clean EOF after a partial line: `protocol-violation` (truncated frame)
/// - line longer than the cap: `protocol-violation`
#[cfg(unix)]
pub(crate) fn read_ndjson(timeout: Duration) -> Result<Frame, zio_core::error::EvalError> {
    let mut state = state().lock();
    if state.eof {
        return Ok(Frame::Eof);
    }
    let stdin_fd = std::io::stdin().as_raw_fd();
    let deadline = Instant::now() + timeout;
    let mut buffer = Vec::new();
    loop {
        let mut chunk_bytes = [0u8; 8192];
        match state.reader.read(&mut chunk_bytes) {
            Ok(0) => {
                state.eof = true;
                if buffer.is_empty() {
                    return Ok(Frame::Eof);
                }
                return Err(bad("truncated NDJSON frame at EOF"));
            }
            Ok(n) => {
                if let Some(newline) = chunk_bytes[..n].iter().position(|byte| *byte == b'\n') {
                    if buffer.len() + newline + 1 > CAPS.ndjson_line {
                        return Err(bad("NDJSON frame exceeds byte limit"));
                    }
                    buffer.extend_from_slice(&chunk_bytes[..=newline]);
                    let value = serde_json::from_slice(&buffer)
                        .map_err(|error| bad(format!("invalid NDJSON frame: {error}")))?;
                    return Ok(Frame::Value(value));
                }
                if buffer.len() + n > CAPS.ndjson_line {
                    return Err(bad("NDJSON frame exceeds byte limit"));
                }
                buffer.extend_from_slice(&chunk_bytes[..n]);
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => (),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(into_io(error)),
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(Frame::Timeout);
        }
        if !poll_fd(
            stdin_fd,
            libc::POLLIN,
            remaining.min(Duration::from_millis(10)),
        )
        .map_err(into_io)?
        {
            return Ok(Frame::Timeout);
        }
    }
}

/// Content-Length framed read; delegates to `framing::read_content_length`
/// so the wire format matches every other JSON-RPC peer in the project.
#[cfg(unix)]
pub(crate) fn read_rpc(timeout: Duration) -> Result<Frame, zio_core::error::EvalError> {
    let mut state = state().lock();
    if state.eof {
        return Ok(Frame::Eof);
    }
    let stdin_fd = std::io::stdin().as_raw_fd();
    let deadline = Instant::now() + timeout;

    // Wait for the header before reading: `read_content_length` on a
    // pipe blocks until bytes arrive, so a timeout that is only checked
    // after the read is a timeout that never fires. Polling first is
    // what makes "no frame yet" a real answer rather than a hang.
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(Frame::Timeout);
        }
        if poll_fd(
            stdin_fd,
            libc::POLLIN,
            remaining.min(Duration::from_millis(50)),
        )
        .map_err(into_io)?
        {
            break;
        }
    }

    match framing::read_content_length(&mut state.reader, CAPS.rpc_headers, CAPS.rpc_body) {
        Ok(Some(value)) => Ok(Frame::Value(value)),
        // A clean end of stream is not a frame and not an error; the
        // caller decides what a closed peer means.
        Ok(None) => {
            state.eof = true;
            Ok(Frame::Eof)
        }
        Err(error) => Err(into_io(error)),
    }
}

// ── Windows backend ──────────────────────────────────────────────

/// The bytes the background reader has read but the consumer has not
/// taken yet, plus the channel the reader hands them over on.
#[cfg(not(unix))]
struct State {
    rx: std::sync::mpsc::Receiver<std::io::Result<Vec<u8>>>,
    buffer: Vec<u8>,
    eof: bool,
}

/// What one wait for more bytes produced.
#[cfg(not(unix))]
enum Refill {
    /// More bytes arrived.
    More,
    /// The deadline passed before any byte arrived.
    TimedOut,
    /// The stream ended.
    End,
}

#[cfg(not(unix))]
impl State {
    fn new() -> Self {
        // A bounded channel: the reader stops when the consumer falls
        // behind, and the peer stops at the pipe behind it. An
        // unbounded queue would let a chatty peer grow the host's
        // memory without limit.
        let (tx, rx) = std::sync::mpsc::sync_channel::<std::io::Result<Vec<u8>>>(8);
        std::thread::spawn(move || {
            let mut stdin = std::io::stdin();
            let mut chunk = [0u8; 8192];
            loop {
                match stdin.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        if tx.send(Ok(chunk[..n].to_vec())).is_err() {
                            break;
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) => {
                        let _ = tx.send(Err(error));
                        break;
                    }
                }
            }
            // Dropping the sender is the end-of-stream signal.
        });
        Self {
            rx,
            buffer: Vec::new(),
            eof: false,
        }
    }

    /// Wait for more bytes, bounded by the deadline.
    fn refill(&mut self, deadline: Instant) -> Result<Refill, zio_core::error::EvalError> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(Refill::TimedOut);
        }
        match self.rx.recv_timeout(remaining) {
            Ok(Ok(chunk)) => {
                self.buffer.extend_from_slice(&chunk);
                Ok(Refill::More)
            }
            Ok(Err(error)) => Err(into_io(error)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Ok(Refill::TimedOut),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                self.eof = true;
                Ok(Refill::End)
            }
        }
    }
}

/// Where the header terminator `\r\n\r\n` starts, if the buffer holds
/// a complete header block.
#[cfg(not(unix))]
fn header_end(buffer: &[u8]) -> Option<usize> {
    buffer.windows(4).position(|window| window == b"\r\n\r\n")
}

/// Bounded NDJSON frame read over the host's stdin.
///
/// - clean EOF before any byte: `Frame::Eof`
/// - clean EOF after a partial line: `protocol-violation` (truncated frame)
/// - line longer than the cap: `protocol-violation`
#[cfg(not(unix))]
pub(crate) fn read_ndjson(timeout: Duration) -> Result<Frame, zio_core::error::EvalError> {
    let mut state = state().lock();
    if state.eof {
        return Ok(Frame::Eof);
    }
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(newline) = state.buffer.iter().position(|byte| *byte == b'\n') {
            if newline + 1 > CAPS.ndjson_line {
                return Err(bad("NDJSON frame exceeds byte limit"));
            }
            let frame: Vec<u8> = state.buffer.drain(..=newline).collect();
            let value = serde_json::from_slice(&frame)
                .map_err(|error| bad(format!("invalid NDJSON frame: {error}")))?;
            return Ok(Frame::Value(value));
        }
        if state.buffer.len() > CAPS.ndjson_line {
            return Err(bad("NDJSON frame exceeds byte limit"));
        }
        match state.refill(deadline)? {
            Refill::More => (),
            Refill::TimedOut => return Ok(Frame::Timeout),
            Refill::End => {
                if state.buffer.is_empty() {
                    return Ok(Frame::Eof);
                }
                return Err(bad("truncated NDJSON frame at EOF"));
            }
        }
    }
}

/// Content-Length framed read; the wire format is the one every other
/// JSON-RPC peer in the project speaks, checked by the same
/// `framing` helpers the Unix backend uses.
#[cfg(not(unix))]
pub(crate) fn read_rpc(timeout: Duration) -> Result<Frame, zio_core::error::EvalError> {
    let mut state = state().lock();
    if state.eof {
        return Ok(Frame::Eof);
    }
    let deadline = Instant::now() + timeout;
    loop {
        match header_end(&state.buffer) {
            Some(index) => {
                let headers = &state.buffer[..index + 4];
                if headers.len() > CAPS.rpc_headers {
                    return Err(bad("frame headers exceed byte limit"));
                }
                let length = framing::content_length(headers, CAPS.rpc_body).map_err(into_io)?;
                let total = index + 4 + length;
                if state.buffer.len() >= total {
                    let body = state.buffer[index + 4..total].to_vec();
                    state.buffer.drain(..total);
                    let value = serde_json::from_slice::<Json>(&body)
                        .map_err(|error| bad(format!("invalid JSON frame: {error}")))?;
                    framing::validate_rpc(&value).map_err(into_io)?;
                    return Ok(Frame::Value(value));
                }
            }
            None => {
                if state.buffer.len() > CAPS.rpc_headers {
                    return Err(bad("frame headers exceed byte limit"));
                }
            }
        }
        match state.refill(deadline)? {
            Refill::More => (),
            Refill::TimedOut => return Ok(Frame::Timeout),
            Refill::End => {
                // A clean end of stream is not a frame and not an error;
                // the caller decides what a closed peer means.
                if state.buffer.is_empty() {
                    return Ok(Frame::Eof);
                }
                return Err(bad("truncated frame at EOF"));
            }
        }
    }
}

// ── Shared state and writers ─────────────────────────────────────

#[cfg(unix)]
static STATE: LazyLock<Mutex<State>> = LazyLock::new(|| Mutex::new(State::new()));

#[cfg(not(unix))]
static STATE: LazyLock<Mutex<State>> = LazyLock::new(|| Mutex::new(State::new()));

#[cfg(unix)]
fn state() -> &'static Mutex<State> {
    &*STATE
}

#[cfg(not(unix))]
fn state() -> &'static Mutex<State> {
    &*STATE
}

pub(crate) fn write_ndjson(value: &Json) -> Result<(), zio_core::error::EvalError> {
    let bytes = serde_json::to_vec(value).map_err(|error| bad(format!("serialize: {error}")))?;
    if bytes.len() + 1 > CAPS.ndjson_line {
        return Err(bad("NDJSON frame exceeds byte limit"));
    }
    let stdout = std::io::stdout();
    let mut lock = stdout.lock();
    lock.write_all(&bytes).map_err(into_io)?;
    lock.write_all(b"\n").map_err(into_io)?;
    lock.flush().map_err(into_io)?;
    Ok(())
}

pub(crate) fn write_rpc(value: &Json) -> Result<(), zio_core::error::EvalError> {
    let mut stdout = std::io::stdout().lock();
    framing::write_content_length(&mut stdout, value, CAPS.rpc_body).map_err(into_io)
}

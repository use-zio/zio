//! Bounded sidecar transport for the Python bridge: the spawn discipline
//! and the NDJSON frame contract, mirroring the trusted tensor backend's
//! shape (zio-host's `Process::start_trusted_backend` is crate-private, so
//! this crate cannot reuse it — see the report on the API gap; the frame
//! vocabulary here is kept identical so the two sidecars stay reviewable
//! as one pattern).
//!
//! Every spawn is launcher-owned: the interpreter path and the bridge
//! script come from `PyPolicy`, never from source data or application
//! configuration. The child runs in its own process group under rlimits,
//! speaks one JSON object per newline-delimited frame, and every read,
//! write and the session as a whole is bounded by a deadline.

use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value as Json;
use zio_core::error::EvalError;

/// How long a `shutdown`d or killed child may take to reap before the
/// reaper gives up waiting for the exit status.
const REAP_DEADLINE: Duration = Duration::from_secs(2);
const READ_CHUNK: usize = 8192;

fn invalid(message: impl AsRef<str>) -> EvalError {
    EvalError::custom(format!("invalid-input: {}", message.as_ref()))
}

fn backend(error: impl std::fmt::Display) -> EvalError {
    EvalError::custom(format!("backend-failed: {error}"))
}

/// One reply frame from the sidecar.
pub(crate) enum Reply {
    Frame(Json),
    /// The call deadline passed before a complete frame arrived.
    Timeout,
}

pub(crate) struct Sidecar {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: Option<ChildStdout>,
    stderr: Option<ChildStderr>,
    /// Assembled bytes of the frame currently being read.
    buffered: Vec<u8>,
    /// Capped tail of everything the child wrote to stderr, for
    /// diagnosability when a frame never arrives.
    stderr_tail: Vec<u8>,
    max_frame_bytes: usize,
    max_stderr_bytes: usize,
    lifetime: Instant,
    eof: bool,
}

impl Drop for Sidecar {
    /// A session dropped without `shutdown` still must not leak the
    /// process group: SIGKILL the group and reap, best effort.
    fn drop(&mut self) {
        self.kill_group();
        let _ = self.child.wait();
    }
}

impl Sidecar {
    /// Spawn `python -I -u bridge.py [args...]`. The working directory is
    /// the bridge script's own directory; the environment is empty except
    /// for the launcher's grant. `-I` keeps the repository's modules and
    /// user startup files out of the interpreter; `-u` keeps replies from
    /// sitting in a stdout buffer.
    pub(crate) fn spawn(
        python: &Path,
        bridge: &Path,
        argv: &[String],
        environment: &BTreeMap<String, String>,
        max_frame_bytes: usize,
        lifetime: Duration,
    ) -> Result<Self, EvalError> {
        let cwd = bridge
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty())
            .ok_or_else(|| invalid("bridge path has no parent directory"))?;
        if !python.is_file() {
            return Err(invalid(format!(
                "trusted Python interpreter is not a file: {}",
                python.display()
            )));
        }
        if !bridge.is_file() {
            return Err(invalid(format!(
                "trusted bridge script is not a file: {}",
                bridge.display()
            )));
        }
        let mut command = Command::new(python);
        command
            .args(["-I", "-u"])
            .arg(bridge)
            .args(argv)
            .current_dir(cwd)
            .env_clear()
            .envs(environment)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // Own process group: a SIGKILL to the group reaches interpreter
        // children too, and nothing survives as an orphan.
        command.process_group(0);
        // The interpreter is launcher-trusted but still bounded. The CPU
        // ceiling follows the session lifetime: a launcher that extends
        // the session is extending the compute it paid for.
        let cpu_seconds = lifetime.as_secs().max(1);
        unsafe {
            command.pre_exec(move || {
                let limits = [
                    (libc::RLIMIT_CPU, cpu_seconds),
                    (libc::RLIMIT_NPROC, 64),
                    (libc::RLIMIT_NOFILE, 256),
                    (libc::RLIMIT_CORE, 0),
                ];
                for (kind, limit) in limits {
                    let limit = libc::rlimit {
                        rlim_cur: limit as libc::rlim_t,
                        rlim_max: limit as libc::rlim_t,
                    };
                    if libc::setrlimit(kind, &limit) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
        let mut child = command
            .spawn()
            .map_err(|error| backend(format!("python sidecar spawn: {error}")))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| backend("missing sidecar stdin"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| backend("missing sidecar stdout"))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| backend("missing sidecar stderr"))?;
        // Nonblocking descriptors: every wait below is a poll with a
        // deadline, never an unbounded block on a wedged child.
        if let Err(error) = set_nonblocking(stdin.as_raw_fd())
            .and_then(|_| set_nonblocking(stdout.as_raw_fd()))
            .and_then(|_| set_nonblocking(stderr.as_raw_fd()))
        {
            let _ = child.kill();
            let _ = child.wait();
            return Err(backend(error));
        }
        Ok(Self {
            child,
            stdin: Some(stdin),
            stdout: Some(stdout),
            stderr: Some(stderr),
            buffered: Vec::new(),
            stderr_tail: Vec::new(),
            max_frame_bytes,
            max_stderr_bytes: 64 << 10,
            lifetime: Instant::now() + lifetime,
            eof: false,
        })
    }

    /// Write one NDJSON frame. The frame cap is checked before the first
    /// byte moves; a child that stops reading is bounded by the write
    /// deadline, after which the session is killed rather than hung.
    pub(crate) fn write(&mut self, frame: &Json, write_timeout: Duration) -> Result<(), EvalError> {
        self.lifetime_check()?;
        let mut wire = serde_json::to_vec(frame).map_err(backend)?;
        if wire.len() > self.max_frame_bytes {
            return Err(EvalError::custom(
                "resource-limit: outbound frame exceeds the byte limit",
            ));
        }
        wire.push(b'\n');
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| backend("sidecar stdin is closed"))?;
        let deadline = Instant::now() + write_timeout;
        let mut position = 0;
        while position < wire.len() {
            match stdin.write(&wire[position..]) {
                Ok(0) => {
                    self.kill()?;
                    return Err(backend("sidecar stdin returned a zero write"));
                }
                Ok(written) => position += written,
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        self.kill()?;
                        return Err(EvalError::custom("timeout: sidecar write deadline"));
                    }
                    poll_one(stdin.as_raw_fd(), libc::POLLOUT, remaining).map_err(backend)?;
                }
                Err(error) => {
                    self.kill()?;
                    return Err(backend(error));
                }
            }
        }
        Ok(())
    }

    /// Read one reply frame, bounded by `timeout`. Transport failure,
    /// protocol violation, child exit or lifetime expiry all kill the
    /// session: the channel cannot be trusted after any of them.
    pub(crate) fn read(&mut self, timeout: Duration) -> Result<Reply, EvalError> {
        let deadline = Instant::now() + timeout;
        loop {
            self.lifetime_check()?;
            if let Some(frame) = self.next_buffered()? {
                return Ok(Reply::Frame(frame));
            }
            if self.eof {
                if !self.buffered.is_empty() {
                    let _ = self.kill();
                    return Err(EvalError::custom(
                        "protocol-violation: truncated sidecar frame at EOF",
                    ));
                }
                return Err(self.exit_failure());
            }
            if self.child.try_wait().map_err(backend)?.is_some() {
                self.drain_stdout()?;
                return Err(self.exit_failure());
            }
            self.drain_stderr()?;
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(Reply::Timeout);
            }
            let slice = remaining.min(Duration::from_millis(10));
            let (stdout_ready, _) =
                poll_both(self.stdout_fd()?, self.stderr_fd()?, slice).map_err(backend)?;
            if stdout_ready {
                self.read_stdout()?;
            }
        }
    }

    /// Orderly close: close stdin (the bridge treats EOF as its exit
    /// signal), give the child a grace period, then SIGKILL the group and
    /// reap either way.
    pub(crate) fn shutdown(&mut self) -> Result<(), EvalError> {
        self.stdin.take();
        let deadline = Instant::now() + REAP_DEADLINE;
        loop {
            match self.child.try_wait().map_err(backend)? {
                Some(_) => {
                    self.drain_stderr()?;
                    return Ok(());
                }
                None if Instant::now() >= deadline => break,
                None => std::thread::sleep(Duration::from_millis(5)),
            }
        }
        self.kill()?;
        Ok(())
    }

    /// Kill the process group and reap. Returns the child's stderr tail so
    /// a silent death still carries its diagnosis.
    pub(crate) fn kill(&mut self) -> Result<(), EvalError> {
        self.stdin.take();
        self.stdout.take();
        self.eof = true;
        self.kill_group();
        let deadline = Instant::now() + REAP_DEADLINE;
        loop {
            match self.child.try_wait().map_err(backend)? {
                Some(_) => {
                    self.drain_stderr()?;
                    return Ok(());
                }
                None if Instant::now() >= deadline => {
                    return Err(backend("killed sidecar could not be reaped"));
                }
                None => std::thread::sleep(Duration::from_millis(5)),
            }
        }
    }

    /// The capped stderr tail, for error messages.
    pub(crate) fn stderr_text(&self) -> String {
        let text = String::from_utf8_lossy(&self.stderr_tail);
        text.lines()
            .last()
            .unwrap_or("")
            .chars()
            .take(2048)
            .collect()
    }

    fn stdout_fd(&self) -> Result<RawFd, EvalError> {
        self.stdout
            .as_ref()
            .map(|out| out.as_raw_fd())
            .ok_or_else(|| backend("sidecar stdout is closed"))
    }

    fn stderr_fd(&self) -> Result<RawFd, EvalError> {
        self.stderr
            .as_ref()
            .map(|err| err.as_raw_fd())
            .ok_or_else(|| backend("sidecar stderr is closed"))
    }

    fn kill_group(&mut self) {
        let pid = self.child.id();
        if pid != 0 {
            // Negative pid: signal the whole process group set at spawn.
            unsafe {
                libc::kill(-(pid as i32), libc::SIGKILL);
            }
        }
        let _ = self.child.kill();
    }

    fn lifetime_check(&mut self) -> Result<(), EvalError> {
        if Instant::now() >= self.lifetime {
            let _ = self.kill();
            return Err(EvalError::custom(
                "timeout: python sidecar exceeded its session lifetime",
            ));
        }
        Ok(())
    }

    fn read_stdout(&mut self) -> Result<(), EvalError> {
        let stdout = self
            .stdout
            .as_mut()
            .ok_or_else(|| backend("sidecar stdout is closed"))?;
        let mut chunk = [0u8; READ_CHUNK];
        match stdout.read(&mut chunk) {
            Ok(0) => self.eof = true,
            Ok(read) => self.buffered.extend_from_slice(&chunk[..read]),
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) if error.kind() == ErrorKind::WouldBlock => {}
            Err(error) => return Err(backend(error)),
        }
        Ok(())
    }

    /// Drain stdout to EOF after the child has exited, so a final
    /// truncated frame is diagnosed rather than lost.
    fn drain_stdout(&mut self) -> Result<(), EvalError> {
        while !self.eof {
            let stdout = self
                .stdout
                .as_mut()
                .ok_or_else(|| backend("sidecar stdout is closed"))?;
            let mut chunk = [0u8; READ_CHUNK];
            match stdout.read(&mut chunk) {
                Ok(0) => self.eof = true,
                Ok(read) => self.buffered.extend_from_slice(&chunk[..read]),
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(error) => return Err(backend(error)),
            }
        }
        Ok(())
    }

    /// Collect everything the child wrote to stderr so far. stderr is a
    /// diagnostic channel, never a data channel: crossing the byte cap is
    /// a protocol violation and ends the session.
    fn drain_stderr(&mut self) -> Result<(), EvalError> {
        let Some(stderr) = self.stderr.as_mut() else {
            return Ok(());
        };
        let mut chunk = [0u8; READ_CHUNK];
        loop {
            match stderr.read(&mut chunk) {
                Ok(0) => return Ok(()),
                Err(error) if error.kind() == ErrorKind::WouldBlock => return Ok(()),
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) => return Err(backend(error)),
                Ok(read) => {
                    if self.stderr_tail.len() + read > self.max_stderr_bytes {
                        let _ = self.kill();
                        return Err(EvalError::custom(
                            "protocol-violation: sidecar stderr exceeds byte limit",
                        ));
                    }
                    self.stderr_tail.extend_from_slice(&chunk[..read]);
                }
            }
        }
    }

    fn next_buffered(&mut self) -> Result<Option<Json>, EvalError> {
        let Some(newline) = self.buffered.iter().position(|byte| *byte == b'\n') else {
            if self.buffered.len() > self.max_frame_bytes {
                let _ = self.kill();
                return Err(EvalError::custom(
                    "protocol-violation: sidecar frame exceeds byte limit",
                ));
            }
            return Ok(None);
        };
        if newline > self.max_frame_bytes {
            let _ = self.kill();
            return Err(EvalError::custom(
                "protocol-violation: sidecar frame exceeds byte limit",
            ));
        }
        let frame = serde_json::from_slice(&self.buffered[..newline]).map_err(|error| {
            EvalError::custom(format!("protocol-violation: invalid JSON frame: {error}"))
        })?;
        self.buffered.drain(..newline + 1);
        Ok(Some(frame))
    }

    fn exit_failure(&mut self) -> EvalError {
        let _ = self.kill();
        let status = self.child.try_wait();
        let summary = match status {
            Ok(Some(exit)) => format!(
                "code {:?} signal {:?}",
                exit.code(),
                std::os::unix::process::ExitStatusExt::signal(&exit)
            ),
            _ => "unavailable".to_string(),
        };
        let stderr = self.stderr_text();
        EvalError::custom(if stderr.is_empty() {
            format!("backend-failed: python sidecar EOF ({summary}); it said nothing on stderr")
        } else {
            format!("backend-failed: python sidecar EOF ({summary}): {stderr}")
        })
    }
}

fn set_nonblocking(fd: RawFd) -> std::io::Result<()> {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

fn poll_one(fd: RawFd, events: i16, timeout: Duration) -> std::io::Result<bool> {
    let deadline = Instant::now() + timeout;
    loop {
        let mut descriptor = libc::pollfd {
            fd,
            events,
            revents: 0,
        };
        let remaining = deadline.saturating_duration_since(Instant::now());
        let ready = unsafe {
            libc::poll(
                &mut descriptor,
                1,
                remaining.as_millis().min(i32::MAX as u128) as i32,
            )
        };
        if ready < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        return Ok(ready > 0 && descriptor.revents & (events | libc::POLLHUP | libc::POLLERR) != 0);
    }
}

/// Poll both pipe descriptors for readability; returns which are ready.
/// POLLHUP/POLLERR count as ready so a closed pipe is discovered by
/// reading it, never by hanging on a poll that never fires.
fn poll_both(stdout: RawFd, stderr: RawFd, timeout: Duration) -> std::io::Result<(bool, bool)> {
    let deadline = Instant::now() + timeout;
    loop {
        let mut descriptors = [
            libc::pollfd {
                fd: stdout,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: stderr,
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let remaining = deadline.saturating_duration_since(Instant::now());
        let ready = unsafe {
            libc::poll(
                descriptors.as_mut_ptr(),
                2,
                remaining.as_millis().min(i32::MAX as u128) as i32,
            )
        };
        if ready < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        let events = |revents: i16| {
            revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0
        };
        return Ok((
            events(descriptors[0].revents),
            events(descriptors[1].revents),
        ));
    }
}

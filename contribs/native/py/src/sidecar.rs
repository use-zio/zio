//! The Python bridge's bounded sidecar session.
//!
//! The transport itself — process group, rlimits, nonblocking pipes,
//! monitor thread, NDJSON frames, deadlines, group kill — lives in
//! `zio-proc`, shared with zio-host. What stays here is what is
//! Python-shaped: the launcher's authority turned into a spawn (the
//! interpreter and bridge paths come from `PyPolicy`, never from source
//! data), the `-I -u` interpreter flags, the frame vocabulary, and this
//! crate's own error wording for the shared transport's structured
//! failures.
//!
//! The frame contract is unchanged: one JSON object per
//! newline-delimited frame, every read, write and the session as a
//! whole bounded by a deadline.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value as Json;
use zio_core::error::EvalError;
use zio_proc::{BoundedProcess, BoundedSpawnConfig, ProcBackend, ProcError, ProcessRead};

/// How long a `shutdown`d or killed child may take to reap before the
/// reaper gives up waiting for the exit status.
const REAP_DEADLINE: Duration = Duration::from_secs(2);

fn invalid(message: impl AsRef<str>) -> EvalError {
    EvalError::custom(format!("invalid-input: {}", message.as_ref()))
}

/// Map the shared transport's structured failures onto this crate's
/// error vocabulary. The class prefixes are promises made to callers;
/// the wording stays owned here.
fn map_error(error: ProcError) -> EvalError {
    let backend = |message: String| EvalError::custom(format!("backend-failed: {message}"));
    match error {
        ProcError::Backend(backend_error) => map_backend(backend_error),
        ProcError::FrameTooLarge => {
            EvalError::custom("protocol-violation: sidecar frame exceeds byte limit")
        }
        ProcError::OutboundFrameTooLarge => {
            EvalError::custom("resource-limit: outbound frame exceeds the byte limit")
        }
        ProcError::InvalidFrame(error) => {
            EvalError::custom(format!("protocol-violation: invalid JSON frame: {error}"))
        }
        ProcError::TruncatedFrame => {
            EvalError::custom("protocol-violation: truncated sidecar frame at EOF")
        }
        ProcError::StderrCapExceeded => {
            EvalError::custom("protocol-violation: sidecar stderr exceeds byte limit")
        }
        ProcError::OutputCapExceeded => backend("sidecar stdout exceeds byte limit".into()),
        ProcError::LifetimeExceeded => {
            EvalError::custom("timeout: python sidecar exceeded its session lifetime")
        }
        ProcError::WriteDeadline => EvalError::custom("timeout: sidecar write deadline"),
        ProcError::ExitFailure(_) => {
            // Callers route this variant through `exit_failure`, which
            // carries the child's stderr tail; this arm only exists so
            // the mapping is total.
            backend("python sidecar exited unsuccessfully".into())
        }
    }
}

fn map_backend(error: ProcBackend) -> EvalError {
    let backend = |message: String| EvalError::custom(format!("backend-failed: {message}"));
    match error {
        ProcBackend::Spawn(error) => backend(format!("python sidecar spawn: {error}")),
        ProcBackend::MissingStdin => backend("missing sidecar stdin".into()),
        ProcBackend::MissingStdout => backend("missing sidecar stdout".into()),
        ProcBackend::MissingStderr => backend("missing sidecar stderr".into()),
        ProcBackend::Nonblocking(error) => backend(error.to_string()),
        ProcBackend::StdinClosed => backend("sidecar stdin is closed".into()),
        ProcBackend::StdoutClosed => backend("sidecar stdout is closed".into()),
        ProcBackend::StderrClosed => backend("sidecar stderr is closed".into()),
        ProcBackend::Io(error) => backend(error.to_string()),
        ProcBackend::Serde(error) => backend(error.to_string()),
        ProcBackend::ZeroWrite => backend("sidecar stdin returned a zero write".into()),
        ProcBackend::ReapTimeout => backend("killed sidecar could not be reaped".into()),
        ProcBackend::Reap(message) => backend(message),
        ProcBackend::StderrIo(message) => backend(message),
    }
}

/// One reply frame from the sidecar.
pub(crate) enum Reply {
    Frame(Json),
    /// The call deadline passed before a complete frame arrived.
    Timeout,
}

pub(crate) struct Sidecar {
    process: BoundedProcess,
}

impl Sidecar {
    /// Spawn `python -I -u bridge.py [--site-dir DIR]… [args…]`. The
    /// working directory is the bridge script's own directory; the
    /// environment is empty except for the launcher's grant. `-I` keeps the
    /// repository's modules, `PYTHONPATH` and user startup files out of the
    /// interpreter; `-u` keeps replies from sitting in a stdout buffer. The
    /// process-group, rlimit, deadline and kill discipline come from
    /// `zio-proc`.
    ///
    /// A non-empty `site_dirs` is *package mode*: `-S` drops the
    /// interpreter's own site-packages as well, so the launcher's roots are
    /// the whole path a third-party package can come from — a pinned
    /// package resolves to the pinned bytes instead of whatever the host
    /// happens to have installed. This is reproducibility for a trusted
    /// package, **not** a sandbox: the interpreter keeps the host's OS
    /// privileges, and `-S` removes an import source, not a capability.
    pub(crate) fn spawn(
        python: &Path,
        bridge: &Path,
        site_dirs: &[PathBuf],
        argv: &[String],
        environment: &BTreeMap<String, String>,
        max_frame_bytes: usize,
        write_timeout: Duration,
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
        let mut arguments: Vec<String> = if site_dirs.is_empty() {
            vec!["-I".into(), "-u".into()]
        } else {
            vec!["-I".into(), "-S".into(), "-u".into()]
        };
        arguments.push(bridge.to_string_lossy().into_owned());
        for dir in site_dirs {
            arguments.push("--site-dir".into());
            arguments.push(dir.to_string_lossy().into_owned());
        }
        arguments.extend(argv.iter().cloned());
        let config = BoundedSpawnConfig {
            executable: python.to_path_buf(),
            argv: arguments,
            cwd: cwd.to_path_buf(),
            environment: environment.clone(),
            max_frame_bytes,
            // The bridge's replies are bounded per frame; a session may
            // legitimately stream more than any cumulative cap.
            max_output_bytes: None,
            max_stderr_bytes: 64 << 10,
            lifetime,
            write_timeout,
            max_address_space: None,
            // The CPU ceiling follows the session lifetime: a launcher
            // that extends the session is extending the compute it paid for.
            max_cpu_seconds: lifetime.as_secs().max(1),
            max_processes: 64,
            close_inherited_fds: false,
        };
        let process = BoundedProcess::spawn(&config).map_err(map_error)?;
        Ok(Self { process })
    }

    /// Write one request frame. The frame cap is checked before the
    /// first byte moves; a child that stops reading is bounded by the
    /// write deadline, after which the session is killed rather than hung.
    pub(crate) fn write(&mut self, frame: &Json) -> Result<(), EvalError> {
        self.process.write(frame).map_err(map_error)
    }

    /// Read one reply frame, bounded by `timeout`. Transport failure,
    /// protocol violation, child exit or lifetime expiry all end the
    /// session: the channel cannot be trusted after any of them.
    pub(crate) fn read(&mut self, timeout: Duration) -> Result<Reply, EvalError> {
        match self.process.read(timeout) {
            Ok(ProcessRead::Frame(frame)) => Ok(Reply::Frame(frame)),
            Ok(ProcessRead::Timeout) => Ok(Reply::Timeout),
            // A sidecar that goes silent has failed the RPC, whether it
            // exited cleanly or not; its stderr tail names why.
            Ok(ProcessRead::Eof) | Err(ProcError::ExitFailure(_)) => Err(self.exit_failure()),
            Err(error) => Err(map_error(error)),
        }
    }

    /// Orderly close: close stdin (the bridge treats EOF as its exit
    /// signal), give the child a grace period, then SIGKILL the group and
    /// reap either way.
    pub(crate) fn shutdown(&mut self) -> Result<(), EvalError> {
        self.process.close_stdin();
        match self.process.wait(REAP_DEADLINE) {
            Ok(Some(_)) => Ok(()),
            // Still alive at the grace deadline — or a monitor failure
            // recorded on the way (the monitor has already killed a child
            // it capped or timed out): reap through the group kill.
            _ => self.process.kill().map(|_| ()).map_err(map_error),
        }
    }

    /// The capped stderr tail, for error messages.
    fn stderr_text(&self) -> String {
        let tail = self.process.stderr_tail();
        let text = String::from_utf8_lossy(&tail);
        text.lines()
            .last()
            .unwrap_or("")
            .chars()
            .take(2048)
            .collect()
    }

    /// The error for a sidecar that died before replying: the exit
    /// summary plus the last line it said on stderr, so a silent death
    /// is still diagnosed.
    fn exit_failure(&mut self) -> EvalError {
        let killed = self.process.kill().ok();
        let summary = match killed {
            Some(exit) => format!("code {:?} signal {:?}", exit.code, exit.signal),
            None => "unavailable".to_string(),
        };
        let stderr = self.stderr_text();
        EvalError::custom(if stderr.is_empty() {
            format!("backend-failed: python sidecar EOF ({summary}); it said nothing on stderr")
        } else {
            format!("backend-failed: python sidecar EOF ({summary}): {stderr}")
        })
    }
}

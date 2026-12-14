//! Host process resources: authorization, config parsing and the jail's
//! framing face. The spawn discipline itself — process group, rlimits,
//! nonblocking pipes, monitor thread, NDJSON frames, group kill — lives
//! in `zio-proc` and is shared with `zio-py`. Everything policy-shaped
//! stays here: the capability checks, the path grants, the frame
//! identity, and the content-length framing this crate speaks to
//! JSON-RPC peers.
//!
//! A `framing: "raw"` sidecar (`start_sidecar` only) reuses the same
//! ownership, deadline, stderr cap and reaping, but speaks no host
//! framing: bytes in, bytes out, explicit stdin EOF. It is synchronous
//! today — each read is bounded by its timeout, no async handoff. The
//! Windows limit stated in `zio-proc` applies unchanged: killing the
//! child does not kill the grandchildren it spawned.

use super::{
    backend, framing,
    isolation::{self, ReadOnlyMount},
};
use crate::{HostPolicy, values};
use serde_json::Value as Json;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};
use zio_core::error::EvalError;
use zio_core::value::Value;
use zio_proc::{BoundedProcess, BoundedSpawnConfig, ProcBackend, ProcError, RawRead};

pub use zio_proc::{ProcessExit, ProcessRead};

#[derive(Clone, Debug)]
pub struct ProcessConfig {
    pub executable: PathBuf,
    pub argv: Vec<String>,
    pub environment: BTreeMap<String, String>,
    pub cwd: PathBuf,
    pub scratch: Option<PathBuf>,
    pub mounts: Vec<ReadOnlyMount>,
    pub timeout: Duration,
    pub write_timeout: Duration,
    pub max_frame_bytes: usize,
    pub max_output_bytes: usize,
    pub max_stderr_bytes: usize,
    pub max_address_space: u64,
    pub max_cpu_seconds: u64,
    /// The child's own fork budget. The shared transport arms
    /// RLIMIT_NPROC at `zio_proc::nproc_limit(this)`: the configured
    /// value PLUS the real uid's live task count and a small bootstrap
    /// headroom, because RLIMIT_NPROC is counted uid-wide and a literal
    /// 4096 refuses even the jail bootstrap on a busy desktop. The
    /// configured value therefore remains the child's budget above the
    /// snapshot, not the literal rlimit.
    pub max_processes: u64,
    pub content_length: bool,
    /// Raw byte sidecar: no host framing at all; the caller owns the
    /// wire. Only `start_sidecar` accepts it.
    pub raw: bool,
    pub identity: BTreeMap<String, Json>,
}

fn invalid(message: impl AsRef<str>) -> EvalError {
    EvalError::custom(format!("invalid-input: {}", message.as_ref()))
}
fn protocol(message: impl std::fmt::Display) -> EvalError {
    EvalError::custom(format!("protocol-violation: {message}"))
}
fn bound(config: &Json, key: &str, default: u64, maximum: u64) -> Result<u64, EvalError> {
    let number = config.get(key).map_or(Ok(default), |value| {
        value
            .as_u64()
            .ok_or_else(|| invalid(format!("{key} must be a nonnegative integer")))
    })?;
    if number == 0 || number > maximum {
        return Err(invalid(format!("{key} must be between 1 and {maximum}")));
    }
    Ok(number)
}
fn text(config: &Json, key: &str) -> Result<String, EvalError> {
    let text = config
        .get(key)
        .and_then(Json::as_str)
        .ok_or_else(|| invalid(format!("missing string {key}")))?;
    if text.is_empty() || text.contains('\0') {
        return Err(invalid(format!("invalid {key}")));
    }
    Ok(text.into())
}

/// Map the shared transport's structured failures onto this crate's
/// error vocabulary. The class prefixes are promises made to callers;
/// the wording stays owned here.
fn map_error(error: ProcError) -> EvalError {
    match error {
        ProcError::Backend(backend_error) => map_backend(backend_error),
        ProcError::FrameTooLarge => protocol("NDJSON frame exceeds byte limit"),
        ProcError::OutboundFrameTooLarge => protocol("outbound frame exceeds byte limit"),
        ProcError::InvalidFrame(error) => protocol(format!("invalid JSON frame: {error}")),
        ProcError::TruncatedFrame => protocol("truncated process frame at EOF"),
        ProcError::StderrCapExceeded => protocol("stderr exceeds byte limit"),
        ProcError::OutputCapExceeded => protocol("stdout exceeds byte limit"),
        ProcError::LifetimeExceeded => {
            EvalError::custom("timeout: process exceeded lifetime deadline")
        }
        ProcError::WriteDeadline => EvalError::custom("timeout: process write deadline"),
        ProcError::ExitFailure(exit) => backend(format!("process exited unsuccessfully: {exit:?}")),
    }
}

fn map_backend(error: ProcBackend) -> EvalError {
    let backend = |message: String| EvalError::custom(format!("backend-failed: {message}"));
    match error {
        ProcBackend::Spawn(error) => backend(error.to_string()),
        ProcBackend::MissingStdin => backend("missing process stdin".into()),
        ProcBackend::MissingStdout => backend("missing process stdout".into()),
        ProcBackend::MissingStderr => backend("missing process stderr".into()),
        ProcBackend::Nonblocking(error) => backend(error.to_string()),
        ProcBackend::StdinClosed => backend("process stdin is closed".into()),
        ProcBackend::StdoutClosed => backend("process stdout is closed".into()),
        ProcBackend::StderrClosed => backend("process stderr is closed".into()),
        ProcBackend::Io(error) => backend(error.to_string()),
        ProcBackend::Serde(error) => backend(error.to_string()),
        ProcBackend::ZeroWrite => backend("process stdin returned zero write".into()),
        ProcBackend::ReapTimeout => {
            backend("killed process could not be reaped within deadline".into())
        }
        ProcBackend::Reap(message) => backend(format!("reap: {message}")),
        ProcBackend::StderrIo(message) => backend(format!("stderr: {message}")),
    }
}

impl ProcessConfig {
    pub fn from_value(value: &Value, policy: &HostPolicy) -> Result<Self, EvalError> {
        Self::from_json(values::to_json(value)?, policy)
    }
    pub fn from_json(config: Json, policy: &HostPolicy) -> Result<Self, EvalError> {
        if !config.is_object() {
            return Err(invalid("process config must be a map"));
        }
        let executable = PathBuf::from(text(&config, "executable")?);
        if !isolation::absolute(&executable) {
            return Err(invalid("executable must be normalized absolute path"));
        }
        let mut argv = Vec::new();
        if let Some(arguments) = config.get("argv") {
            for value in arguments
                .as_array()
                .ok_or_else(|| invalid("argv must be a sequence"))?
            {
                let argument = value
                    .as_str()
                    .ok_or_else(|| invalid("argv elements must be strings"))?;
                if argument.contains('\0') {
                    return Err(invalid("argv contains NUL"));
                }
                argv.push(argument.into());
            }
        }
        if argv.len() > 4096 || argv.iter().map(String::len).sum::<usize>() > 1 << 20 {
            return Err(invalid("argv exceeds limit"));
        }
        let mut environment: BTreeMap<String, String> = BTreeMap::new();
        if let Some(env) = config.get("environment") {
            for (key, value) in env
                .as_object()
                .ok_or_else(|| invalid("environment must be a string map"))?
            {
                if !policy.environment.contains(key) {
                    return Err(EvalError::custom(format!(
                        "capability-denied: environment {key}"
                    )));
                }
                if key.is_empty() || key.contains(['=', '\0']) {
                    return Err(invalid("invalid environment name"));
                }
                let value = value
                    .as_str()
                    .ok_or_else(|| invalid("environment values must be strings"))?;
                if value.contains('\0') {
                    return Err(invalid("environment contains NUL"));
                }
                environment.insert(key.clone(), value.into());
            }
        }
        if environment.len() > 256
            || environment
                .iter()
                .map(|(k, v)| k.len() + v.len())
                .sum::<usize>()
                > 1 << 20
        {
            return Err(invalid("environment exceeds limit"));
        }
        let scratch = config
            .get("scratch")
            .map(|_| {
                text(&config, "scratch").and_then(|path| {
                    if !isolation::absolute(std::path::Path::new(&path)) {
                        return Err(invalid("scratch must be normalized absolute path"));
                    }
                    policy.write_path(path)
                })
            })
            .transpose()?;
        let cwd = config
            .get("cwd")
            .map_or(Ok(PathBuf::from("/scratch")), |_| {
                text(&config, "cwd").map(PathBuf::from)
            })?;
        if !isolation::absolute(&cwd) {
            return Err(invalid("cwd must be normalized absolute path"));
        }
        let mut mounts = Vec::new();
        if let Some(entries) = config.get("read-only-mounts") {
            for entry in entries
                .as_array()
                .ok_or_else(|| invalid("read-only-mounts must be a sequence"))?
            {
                let source = policy.read_path(text(entry, "source")?)?;
                let target = PathBuf::from(text(entry, "target")?);
                if !isolation::absolute(&target) {
                    return Err(invalid("mount target must be normalized absolute path"));
                }
                mounts.push(ReadOnlyMount { source, target });
            }
        }
        if mounts.len() > 128 {
            return Err(invalid("mount count exceeds limit"));
        }
        let (content_length, raw) = match config
            .get("framing")
            .and_then(Json::as_str)
            .unwrap_or("ndjson")
        {
            "ndjson" => (false, false),
            "content-length" => (true, false),
            "raw" => (false, true),
            _ => return Err(invalid("framing must be ndjson, content-length or raw")),
        };
        let mut identity = BTreeMap::new();
        if let Some(fields) = config.get("identity") {
            for (field, expected) in fields
                .as_object()
                .ok_or_else(|| invalid("identity must be an object"))?
            {
                if field.is_empty()
                    || expected.is_null()
                    || expected
                        .as_str()
                        .is_some_and(|value| value.trim().is_empty())
                    || !(expected.is_string() || expected.is_number())
                {
                    return Err(invalid(
                        "identity fields must have nonblank string or numeric values",
                    ));
                }
                identity.insert(field.clone(), expected.clone());
            }
            if identity.is_empty() {
                return Err(invalid("explicit identity must not be empty"));
            }
        }
        Ok(Self {
            executable,
            argv,
            environment,
            cwd,
            scratch,
            mounts,
            identity,
            content_length,
            raw,
            timeout: Duration::from_millis(bound(&config, "timeout-ms", 300000, 86400000)?),
            write_timeout: Duration::from_millis(bound(&config, "write-timeout-ms", 5000, 60000)?),
            max_frame_bytes: bound(&config, "max-frame-bytes", 1 << 20, 16 << 20)? as usize,
            max_output_bytes: bound(&config, "max-output-bytes", 16 << 20, 1 << 30)? as usize,
            max_stderr_bytes: bound(&config, "max-stderr-bytes", 64 << 10, 16 << 20)? as usize,
            max_address_space: bound(&config, "max-address-space", 2 << 30, 1 << 46)?,
            max_cpu_seconds: bound(&config, "max-cpu-seconds", 300, 86400)?,
            max_processes: bound(&config, "max-processes", 64, 4096)?,
        })
    }

    /// The shared transport's view of this config: the same limits,
    /// with the host's spawn discipline (close inherited fds, address
    /// space cap on Linux) requested explicitly.
    fn bounded(&self) -> BoundedSpawnConfig {
        BoundedSpawnConfig {
            executable: self.executable.clone(),
            argv: self.argv.clone(),
            cwd: self.cwd.clone(),
            environment: self.environment.clone(),
            max_frame_bytes: self.max_frame_bytes,
            max_output_bytes: Some(self.max_output_bytes),
            max_stderr_bytes: self.max_stderr_bytes,
            lifetime: self.timeout,
            write_timeout: self.write_timeout,
            max_address_space: Some(self.max_address_space),
            max_cpu_seconds: self.max_cpu_seconds,
            max_processes: self.max_processes,
            close_inherited_fds: true,
        }
    }
}

/// The host's process resource: a `zio-proc` bounded transport plus the
/// host-shaped state the transport must not know about — the staging
/// directory of a jail and the content-length framing face.
pub struct Process {
    inner: BoundedProcess,
    config: ProcessConfig,
    /// Assembled bytes of the frame currently being read in
    /// content-length mode; NDJSON buffering lives in zio-proc.
    buffered: Vec<u8>,
    stage: Option<PathBuf>,
}

impl Process {
    pub fn start(config: &ProcessConfig, policy: &HostPolicy) -> Result<Self, EvalError> {
        if config.raw {
            return Err(invalid("raw framing is sidecar-only"));
        }
        if !policy.process {
            return Err(EvalError::custom("capability-denied: process"));
        }
        let (command, stage) = isolation::command(config, policy)?;
        // The bootstrap (user namespace, mounts, pivot_root) is host
        // setup, not the child's life: spawn with a bootstrap window so
        // a short `timeout-ms` cannot kill the jail mid-pivot_root, then
        // arm the caller's lifetime once the ready marker arrives.
        let mut bootstrap = config.clone();
        bootstrap.timeout = config.timeout.max(Duration::from_secs(15));
        let mut process = Self::launch(command, &bootstrap, Some(stage))?;
        // This marker is emitted only after pivot_root and setpriv succeeded.
        // Always NDJSON for the bootstrap marker, even for JSON-RPC children.
        let framing_mode = process.config.content_length;
        process.config.content_length = false;
        let ready = process.read(Duration::from_secs(15));
        process.config.content_length = framing_mode;
        match ready {
            Ok(ProcessRead::Frame(frame))
                if frame == serde_json::json!({"__zio_jail_ready":true}) =>
            {
                process.config = config.clone();
                process
                    .inner
                    .restart_lifetime(config.timeout)
                    .map_err(map_error)?;
                Ok(process)
            }
            other => {
                let exit = process.kill()?;
                Err(EvalError::custom(format!(
                    "capability-denied: isolated root could not start: {other:?}; {}",
                    String::from_utf8_lossy(&exit.stderr)
                )))
            }
        }
    }

    /// Only the tensor installer may call this with its authenticated packaged
    /// backend. Source process-start has no route to this entry point.
    pub(crate) fn start_trusted_backend(
        config: &ProcessConfig,
        policy: &HostPolicy,
    ) -> Result<Self, EvalError> {
        if config.raw {
            return Err(invalid("raw framing is sidecar-only"));
        }
        if !policy.process || !policy.tensor {
            return Err(EvalError::custom(
                "capability-denied: trusted tensor process",
            ));
        }
        let executable = policy.read_path(&config.executable)?;
        let cwd = policy.read_path(&config.cwd)?;
        if !executable.is_file() || !cwd.is_dir() {
            return Err(invalid("trusted executable/cwd are unavailable"));
        }
        let mut command = Command::new(executable);
        command
            .args(&config.argv)
            .current_dir(cwd)
            .env_clear()
            .envs(&config.environment);
        Self::launch(command, config, None)
    }

    /// A granted sidecar: an executable the launcher named explicitly
    /// (`--app-sidecar`), run without the jail — an external agent needs
    /// its own runtime and home — but still under setpgid, rlimits and
    /// the shared transport discipline: NDJSON frames by default, raw
    /// bytes when the config says `framing: "raw"`. Only paths on the
    /// policy's sidecar allowlist start; anything else is a refusal, not
    /// a weaker execution.
    pub fn start_sidecar(config: &ProcessConfig, policy: &HostPolicy) -> Result<Self, EvalError> {
        if !policy.process {
            return Err(EvalError::custom("capability-denied: process"));
        }
        // The sidecar allowlist is the grant for the executable itself —
        // an agent CLI lives outside every read root by design — so the
        // comparison is canonicalized path equality, not a read-root
        // walk. The working directory, by contrast, stays inside the
        // launcher's granted roots.
        let executable = config.executable.canonicalize().map_err(|error| {
            EvalError::custom(format!(
                "artifact-unavailable: {}: {error}",
                config.executable.display()
            ))
        })?;
        let granted = policy.sidecars.iter().any(|path| {
            path.canonicalize()
                .map(|c| c == executable)
                .unwrap_or(false)
        });
        if !granted {
            return Err(EvalError::custom(format!(
                "capability-denied: {} is not a granted sidecar",
                config.executable.display()
            )));
        }
        let cwd = policy.read_path(&config.cwd)?;
        if !executable.is_file() || !cwd.is_dir() {
            return Err(invalid("sidecar executable/cwd are unavailable"));
        }
        let mut command = Command::new(executable);
        command
            .args(&config.argv)
            .current_dir(cwd)
            .env_clear()
            .envs(&config.environment);
        Self::launch(command, config, None)
    }

    fn launch(
        mut command: Command,
        config: &ProcessConfig,
        stage: Option<PathBuf>,
    ) -> Result<Self, EvalError> {
        if stage.is_some() {
            command.env_clear().env("PATH", "/usr/bin:/bin");
        }
        let bounded = config.bounded();
        let inner = match BoundedProcess::spawn_command(command, &bounded) {
            Ok(inner) => inner,
            Err(error) => {
                if let Some(stage) = &stage {
                    let _ = std::fs::remove_dir_all(stage);
                }
                return Err(map_error(error));
            }
        };
        Ok(Self {
            inner,
            config: config.clone(),
            buffered: Vec::new(),
            stage,
        })
    }

    fn verify(&self, frame: &Json) -> Result<(), EvalError> {
        if !frame.is_object() {
            return Err(EvalError::custom(
                "protocol-violation: process frame must be an object",
            ));
        }
        for (field, expected) in &self.config.identity {
            if frame.get(field) != Some(expected) {
                return Err(EvalError::custom(format!(
                    "protocol-violation: missing, blank or foreign frame identity {field}"
                )));
            }
        }
        Ok(())
    }

    pub fn read(&mut self, timeout: Duration) -> Result<ProcessRead, EvalError> {
        if self.config.raw {
            return Err(protocol("process is a raw-byte sidecar, not frames"));
        }
        if self.config.content_length {
            self.read_content_length(timeout)
        } else {
            self.read_ndjson(timeout)
        }
    }
    /// Raw stdout bytes, bounded by `timeout`: `Bytes`, `Timeout` and
    /// `Eof` stay distinct, so a caller never mistakes a slow child for a
    /// finished one. EOF is EOF even when the child later exits nonzero;
    /// the exit status is collected with `wait`.
    pub fn read_bytes(&mut self, timeout: Duration) -> Result<RawRead, EvalError> {
        if !self.config.raw {
            return Err(protocol("process uses frames, not raw bytes"));
        }
        self.inner.read_stream(timeout).map_err(map_error)
    }

    fn read_ndjson(&mut self, timeout: Duration) -> Result<ProcessRead, EvalError> {
        match self.inner.read(timeout) {
            Ok(ProcessRead::Frame(frame)) => match self.verify(&frame) {
                Ok(()) => Ok(ProcessRead::Frame(frame)),
                Err(error) => {
                    let _ = self.kill();
                    Err(error)
                }
            },
            Ok(other) => Ok(other),
            Err(error) => Err(map_error(error)),
        }
    }

    /// The content-length face: this crate's framing over the shared
    /// bounded pipes. Frame parsing, JSON-RPC validation and identity
    /// stay here; deadlines, caps and lifecycle stay in zio-proc.
    fn read_content_length(&mut self, timeout: Duration) -> Result<ProcessRead, EvalError> {
        let deadline = Instant::now() + timeout;
        loop {
            match self.next_rpc_frame() {
                Ok(Some(frame)) => return Ok(ProcessRead::Frame(frame)),
                Ok(None) => (),
                Err(error) => {
                    let _ = self.kill();
                    return Err(error);
                }
            }
            match self
                .inner
                .read_raw(deadline.saturating_duration_since(Instant::now()))
            {
                Ok(RawRead::Bytes(bytes)) => self.buffered.extend_from_slice(&bytes),
                Ok(RawRead::Timeout) => return Ok(ProcessRead::Timeout),
                Ok(RawRead::Eof) => {
                    if !self.buffered.is_empty() {
                        let error = protocol("truncated process frame at EOF");
                        let _ = self.kill();
                        return Err(error);
                    }
                    return Ok(ProcessRead::Eof);
                }
                Err(error) => return Err(map_error(error)),
            }
        }
    }

    fn next_rpc_frame(&mut self) -> Result<Option<Json>, EvalError> {
        let Some(headers_end) = self
            .buffered
            .windows(4)
            .position(|bytes| bytes == b"\r\n\r\n")
            .map(|index| index + 4)
        else {
            if self.buffered.len() > 16384 {
                return Err(protocol("frame headers exceed byte limit"));
            }
            return Ok(None);
        };
        if headers_end > 16384 {
            return Err(protocol("frame headers exceed byte limit"));
        }
        let length =
            framing::content_length(&self.buffered[..headers_end], self.config.max_frame_bytes)
                .map_err(protocol)?;
        if self.buffered.len() < headers_end + length {
            return Ok(None);
        }
        let frame = serde_json::from_slice(&self.buffered[headers_end..headers_end + length])
            .map_err(|error| protocol(format!("invalid JSON frame: {error}")))?;
        self.verify(&frame)?;
        framing::validate_rpc(&frame).map_err(protocol)?;
        self.buffered.drain(..headers_end + length);
        Ok(Some(frame))
    }

    pub fn readable(&self) -> Result<bool, EvalError> {
        self.inner.readable().map_err(map_error)
    }

    pub fn write(&mut self, frame: &Json) -> Result<(), EvalError> {
        if self.config.raw {
            return Err(protocol("process is a raw-byte sidecar, not frames"));
        }
        self.inner.check().map_err(map_error)?;
        self.verify(frame)?;
        if self.config.content_length {
            let mut wire = Vec::new();
            framing::write_content_length(&mut wire, frame, self.config.max_frame_bytes)
                .map_err(protocol)?;
            self.inner.write_wire(&wire).map_err(map_error)
        } else {
            self.inner.write(frame).map_err(map_error)
        }
    }
    /// Write exactly these bytes to the child's stdin: no newline, no
    /// frame, no encoding. `max-frame-bytes` bounds one write, and the
    /// shared transport's write deadline bounds a child that stops reading.
    pub fn write_bytes(&mut self, bytes: &[u8]) -> Result<(), EvalError> {
        if !self.config.raw {
            return Err(protocol("process uses frames, not raw bytes"));
        }
        if bytes.len() > self.config.max_frame_bytes {
            return Err(protocol("outbound frame exceeds byte limit"));
        }
        self.inner.write_wire(bytes).map_err(map_error)
    }
    /// Explicit stdin EOF — the orderly shutdown a line/byte reader waits
    /// for. Idempotent, and valid on framed handles too.
    pub fn close_stdin(&mut self) {
        self.inner.close_stdin();
    }
    /// The capped stderr tail drained so far; bounded by
    /// `max-stderr-bytes` in the shared transport. Valid on framed
    /// handles too.
    pub fn stderr_tail(&self) -> Vec<u8> {
        self.inner.stderr_tail()
    }

    /// The child's pid (on Unix also its process-group id).
    pub fn pid(&self) -> u32 {
        self.inner.pid()
    }

    /// A thread-safe token that terminates the child (and its group)
    /// from another thread while this one is blocked in a read: the
    /// close path uses it so a wedged child cannot delay disposal.
    pub fn cancel_token(&self) -> zio_proc::CancelToken {
        self.inner.cancel_token()
    }

    /// Raw stdout bytes for the streaming lane: no framing, and any
    /// bytes the jail-ready bootstrap read already buffered are handed
    /// back first. EOF is the stream's end; the exit status comes from
    /// `wait`.
    pub fn read_streaming(&mut self, timeout: Duration) -> Result<RawRead, EvalError> {
        if !self.buffered.is_empty() {
            return Ok(RawRead::Bytes(std::mem::take(&mut self.buffered)));
        }
        self.inner.read_stream(timeout).map_err(map_error)
    }

    /// Raw stdin bytes: no newline, no frame, no encoding.
    pub fn write_streaming(&mut self, bytes: &[u8]) -> Result<(), EvalError> {
        if bytes.len() > self.config.max_frame_bytes {
            return Err(protocol("outbound chunk exceeds byte limit"));
        }
        self.inner.write_wire(bytes).map_err(map_error)
    }

    pub fn wait(&mut self, timeout: Duration) -> Result<Option<ProcessExit>, EvalError> {
        self.inner.wait(timeout).map_err(map_error)
    }

    pub fn kill(&mut self) -> Result<ProcessExit, EvalError> {
        let exit = self.inner.kill().map_err(map_error)?;
        if let Some(stage) = self.stage.take() {
            std::fs::remove_dir_all(stage).map_err(backend)?;
        }
        Ok(exit)
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.kill();
    }
}

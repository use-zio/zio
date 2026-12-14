//! Bounded child-process transport: the spawn discipline, frame contract
//! and lifecycle limits shared by every Zio child process.
//!
//! One discipline, two consumers: `zio-host` (jailed workers, trusted
//! tensor backends, granted sidecars) and `zio-py` (the Python bridge)
//! each used to carry a private copy of this code. The crate holds the
//! *mechanism* only — nothing here decides who may spawn what or with
//! which paths; that authorization stays with each consumer's policy
//! (`HostPolicy` / `PyPolicy`), which wraps [`BoundedProcess`] in its
//! own checked constructors. Identity fields on frames are likewise a
//! consumer concern: they are verified by the wrapper, not here.
//!
//! What a spawn gets, every time:
//!
//! * an empty environment plus the caller's grant, so the child sees
//!   nothing the parent did not name;
//! * piped stdio with byte caps on frames in both directions
//!   ([`BoundedProcess::read_raw`] exposes raw bounded reads for
//!   consumers with their own framing, e.g. content-length);
//! * a capped stderr tail that is drained even while nobody is watching
//!   frames, so a chatty child cannot hide behind an idle pipe;
//! * a monitor thread that enforces the lifetime deadline and reaps the
//!   exit status;
//! * a [`Drop`] that kills the child and reaps as a last resort.
//!
//! On Unix the discipline is stronger, because the kernel offers more:
//! the child gets its own process group (`setpgid`), so a group `SIGKILL`
//! reaches interpreter children too and nothing survives as an orphan;
//! rlimits — CPU, NPROC, NOFILE, CORE, and address space on Linux
//! ([`BoundedSpawnConfig::max_address_space`]) — are applied before
//! `exec`, so no window exists without them; inherited descriptors are
//! closed at the exec boundary when
//! [`BoundedSpawnConfig::close_inherited_fds`] is set, the same
//! exec-boundary effect `CLOSE_RANGE_CLOEXEC` produces on Linux; and
//! every wait is a poll with a deadline, never an unbounded block on a
//! wedged child.
//!
//! Windows has no counterpart to those four mechanisms: there is no
//! process group to signal, no resource limit to set, no close-on-exec
//! flag on an inherited handle, and no way to make a pipe read return
//! "not yet" without a reader thread. The Windows backend therefore
//! keeps the parts that do exist — the empty environment grant, piped
//! stdio, the frame, output and stderr caps, the lifetime deadline, and
//! the kill on drop — and states plainly what it cannot keep: a killed
//! Windows child takes its own process down, not the grandchildren it
//! spawned.
//!
//! Errors are structured ([`ProcError`]); each consumer maps them onto
//! its own error vocabulary, so message text stays owned by the crate
//! that made the promise to its callers.

use std::collections::BTreeMap;
use std::io::{ErrorKind, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[cfg(unix)]
use std::os::fd::{AsRawFd, RawFd};
#[cfg(unix)]
use std::os::unix::process::{CommandExt, ExitStatusExt};
#[cfg(unix)]
use std::process::{ChildStdin, ChildStdout};

use serde_json::Value as Json;

/// How long a killed child may take to reap before the reaper gives up
/// waiting for the exit status.
const REAP_DEADLINE: Duration = Duration::from_secs(2);
const READ_CHUNK: usize = 8192;
const STDERR_CHUNK: usize = 4096;

/// Extra tasks the RLIMIT must leave above the live count: the jail
/// bootstrap (`unshare --fork`, the shell, `setpriv`, `env`) forks a
/// few times before the child runs, and the uid's task count moves while
/// the spawn starts (parallel spawns, desktop churn). The snapshot is
/// taken before the fork, so this slack is what keeps an unrelated
/// thread from refusing the bootstrap; it is NOT part of the child's
/// configured budget.
const NPROC_HEADROOM: u64 = 256;

/// The effective RLIMIT_NPROC for one spawn.
///
/// RLIMIT_NPROC counts EVERY task of the process's REAL UID, not the
/// jail's: a literal configured value below the desktop's live task
/// count refuses even the bootstrap's first fork (`Resource temporarily
/// unavailable`). The configured value therefore stays the child's own
/// fork budget, added on top of the live count plus [`NPROC_HEADROOM`].
///
/// Residual risk: the bound is uid-wide, not per jail. Unrelated
/// activity consumes the headroom, so a spawn can still race a uid that
/// is already at its limit at the instant of the fork; and the child's
/// budget is `configured` tasks ABOVE the snapshot, not an exact quota —
/// a per-jail quota would need a cgroup, not an rlimit.
pub fn effective_nproc(configured: u64, live_tasks: u64) -> u64 {
    configured
        .saturating_add(live_tasks)
        .saturating_add(NPROC_HEADROOM)
}

/// Live threads/processes of the real uid, counted from `/proc`.
///
/// `None` when the platform has no `/proc`; the bound then falls back to
/// the configured value plus headroom (the pre-fix behavior, which a
/// busy macOS user can still hit: RLIMIT_NPROC is uid-wide there too).
#[cfg(target_os = "linux")]
fn current_uid_tasks() -> Option<u64> {
    let uid = unsafe { libc::getuid() };
    let mut total = 0u64;
    for entry in std::fs::read_dir("/proc").ok()? {
        let Ok(entry) = entry else { continue };
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(|name| name.parse::<u32>().ok()) else {
            continue;
        };
        let Ok(status) = std::fs::read_to_string(format!("/proc/{pid}/status")) else {
            continue;
        };
        let mut real_uid = None;
        let mut threads = None;
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("Uid:") {
                real_uid = rest
                    .split_whitespace()
                    .next()
                    .and_then(|value| value.parse::<u32>().ok());
            } else if let Some(rest) = line.strip_prefix("Threads:") {
                threads = rest.trim().parse::<u64>().ok();
            }
        }
        if real_uid == Some(uid) {
            total = total.saturating_add(threads.unwrap_or(1));
        }
    }
    Some(total)
}

#[cfg(not(target_os = "linux"))]
fn current_uid_tasks() -> Option<u64> {
    None
}

/// The RLIMIT_NPROC armed for a spawn: the configured budget on top of
/// the uid's current task count.
pub fn nproc_limit(configured: u64) -> u64 {
    effective_nproc(configured, current_uid_tasks().unwrap_or(0))
}
/// Open-file ceiling every child gets. Both consumers agreed on 256 at
/// extraction time, so it is part of the discipline, not a config knob.
#[cfg(unix)]
const MAX_OPEN_FILES: u64 = 256;
/// How long a poll may sleep before the loops re-check lifecycle state
/// (monitor failures, cancellation): the deadline is the bound, this is
/// only the heartbeat.
#[cfg(unix)]
const POLL_SLICE: Duration = Duration::from_millis(10);

/// Everything a bounded spawn needs. The fields carry the superset of
/// the two consumers' disciplines: whichever knob a consumer never set
/// is expressed as `None`/`false`, not silently changed.
#[derive(Clone, Debug)]
pub struct BoundedSpawnConfig {
    pub executable: PathBuf,
    pub argv: Vec<String>,
    pub cwd: PathBuf,
    /// Granted on top of an empty environment: the child sees nothing
    /// the parent did not name here.
    pub environment: BTreeMap<String, String>,
    /// NDJSON frame cap, checked on both sides of the pipe.
    pub max_frame_bytes: usize,
    /// Cumulative stdout cap across the session. `None` leaves the
    /// stream unbounded (per-frame caps still apply).
    pub max_output_bytes: Option<usize>,
    /// Cap on the retained stderr tail; crossing it is a protocol
    /// violation and ends the session.
    pub max_stderr_bytes: usize,
    /// Whole-process lifetime; the monitor kills at expiry.
    pub lifetime: Duration,
    /// Deadline for writing one frame.
    pub write_timeout: Duration,
    /// Address-space rlimit; Linux only (Darwin rejects a finite
    /// `RLIMIT_AS` with EINVAL), so `None` on macOS is not a gap.
    /// Windows has no address-space limit at all, so the field is
    /// ignored there rather than answered with a promise the platform
    /// cannot keep.
    pub max_address_space: Option<u64>,
    pub max_cpu_seconds: u64,
    pub max_processes: u64,
    /// Close every descriptor above the stdio trio at the exec boundary.
    /// Consumers that hand the child no other capabilities set this;
    /// consumers whose child legitimately inherits descriptors do not.
    /// Unix-only in effect: Windows has no close-on-exec flag on an
    /// inherited handle, so the request is honoured only by never
    /// handing the child a handle beyond the stdio trio.
    pub close_inherited_fds: bool,
}

/// One exit, with the capped stderr tail the child produced, for
/// diagnosability when a frame never arrives.
#[derive(Clone, Debug)]
pub struct ProcessExit {
    pub success: bool,
    pub code: Option<i32>,
    pub signal: Option<i32>,
    pub stderr: Vec<u8>,
}

/// One bounded read of a framed session.
#[derive(Debug)]
pub enum ProcessRead {
    Frame(Json),
    /// The read deadline passed before a complete frame arrived.
    Timeout,
    /// Clean end of stream: no buffered frame, no recorded failure.
    Eof,
}

/// One bounded read of raw bytes, for consumers with their own framing.
#[derive(Debug)]
pub enum RawRead {
    Bytes(Vec<u8>),
    Timeout,
    Eof,
}

/// Which OS-level operation failed. Consumers map these onto their own
/// `backend-failed` wording.
#[derive(Debug)]
pub enum ProcBackend {
    Spawn(std::io::Error),
    MissingStdin,
    MissingStdout,
    MissingStderr,
    Nonblocking(std::io::Error),
    StdinClosed,
    StdoutClosed,
    StderrClosed,
    /// A pipe read or write failed outside the WouldBlock path.
    Io(std::io::Error),
    /// The outbound frame could not be serialized.
    Serde(serde_json::Error),
    /// stdin returned a zero write; the pipe is gone.
    ZeroWrite,
    /// The group was killed but no exit status arrived in time.
    ReapTimeout,
    /// The exit could not be waited on (message is the OS error text).
    Reap(String),
    /// stderr could not be read (message is the OS error text).
    StderrIo(String),
}

/// A failure of the bounded transport. Spawn authorization and frame
/// identity live with the consumers; everything that can go wrong after
/// the grant is one of these.
#[derive(Debug)]
pub enum ProcError {
    Backend(ProcBackend),
    /// An inbound frame crossed `max_frame_bytes`.
    FrameTooLarge,
    /// The outbound frame crossed `max_frame_bytes`.
    OutboundFrameTooLarge,
    /// An inbound frame was not valid JSON.
    InvalidFrame(String),
    /// The stream ended mid-frame.
    TruncatedFrame,
    /// stderr crossed `max_stderr_bytes`.
    StderrCapExceeded,
    /// Cumulative stdout crossed `max_output_bytes`.
    OutputCapExceeded,
    /// The whole-process lifetime expired.
    LifetimeExceeded,
    /// The write deadline passed before the frame fit the pipe.
    WriteDeadline,
    /// The child exited unsuccessfully at end of stream.
    ExitFailure(ProcessExit),
}

/// A monitor-thread failure, recorded for the next lifecycle check.
/// OS errors are stringified at record time so the record stays cheap
/// to hand out under lock.
#[derive(Debug)]
enum Failure {
    StderrCap,
    StderrIo(String),
    Reap(String),
    Lifetime,
}

struct Life {
    child: Child,
    exit: Option<ProcessExit>,
    failure: Option<Failure>,
    cancelled: bool,
    stderr: Vec<u8>,
    /// When the monitor kills the child if it is still running. Settable
    /// through [`BoundedProcess::restart_lifetime`] so host setup (the
    /// jail bootstrap) is not charged to the child's life.
    deadline: Instant,
}

fn lock(life: &Mutex<Life>) -> MutexGuard<'_, Life> {
    // The monitor thread does no panicking work under the lock; a poison
    // would mean one already happened, and the state is still usable.
    life.lock().unwrap_or_else(|error| error.into_inner())
}

/// Assemble the next newline-delimited frame. Returns `Ok(None)` while
/// the frame is still incomplete; a frame that grows past the cap
/// without ending is a protocol violation, not an unbounded buffer.
fn next_ndjson(buffered: &mut Vec<u8>, max_frame_bytes: usize) -> Result<Option<Json>, ProcError> {
    let Some(newline) = buffered.iter().position(|byte| *byte == b'\n') else {
        if buffered.len() > max_frame_bytes {
            return Err(ProcError::FrameTooLarge);
        }
        return Ok(None);
    };
    if newline > max_frame_bytes {
        return Err(ProcError::FrameTooLarge);
    }
    let frame = serde_json::from_slice(&buffered[..newline])
        .map_err(|error| ProcError::InvalidFrame(error.to_string()))?;
    buffered.drain(..newline + 1);
    Ok(Some(frame))
}

/// Serialize one outbound frame; the cap is checked before the first
/// byte moves.
fn encode_ndjson(frame: &Json, max_frame_bytes: usize) -> Result<Vec<u8>, ProcError> {
    let mut wire =
        serde_json::to_vec(frame).map_err(|error| ProcError::Backend(ProcBackend::Serde(error)))?;
    if wire.len() > max_frame_bytes {
        return Err(ProcError::OutboundFrameTooLarge);
    }
    wire.push(b'\n');
    Ok(wire)
}

impl BoundedSpawnConfig {
    /// The standard child command: empty environment plus the grant.
    /// Callers that need a shaped command (a jail wrapper, for instance)
    /// build their own and use [`BoundedProcess::spawn_command`].
    pub fn build_command(&self) -> Command {
        let mut command = Command::new(&self.executable);
        command
            .args(&self.argv)
            .current_dir(&self.cwd)
            .env_clear()
            .envs(&self.environment);
        command
    }
}

/// Thread-safe handle to cancel a running [`BoundedProcess`] from another
/// thread without locking the session itself (e.g. while a reader is waiting).
#[derive(Clone)]
pub struct CancelToken {
    life: Arc<Mutex<Life>>,
}

impl std::fmt::Debug for CancelToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CancelToken").finish()
    }
}

impl CancelToken {
    /// Mark the session cancelled and terminate the child (and on Unix,
    /// its process group).
    pub fn cancel(&self) {
        let mut life = lock(&self.life);
        life.cancelled = true;
        signal(&mut life);
    }
}

/// The lifecycle surface every backend shares: the failure check, the
/// process id, the stderr tail, the exit wait and the frame serializer.
impl BoundedProcess {
    /// A thread-safe cancellation token that can terminate the child
    /// while another thread holds `&mut BoundedProcess` inside `read` or `wait`.
    pub fn cancel_token(&self) -> CancelToken {
        CancelToken {
            life: Arc::clone(&self.life),
        }
    }

    /// Re-arm the whole-process lifetime from NOW. A jailed child's
    /// bootstrap (user namespace, mounts, pivot_root) is host setup, not
    /// the child's life: the host spawns with a bootstrap window and
    /// arms the caller's lifetime once the ready marker arrives.
    pub fn restart_lifetime(&self, lifetime: Duration) -> Result<(), ProcError> {
        let mut life = lock(&self.life);
        if life.exit.is_none() && !life.cancelled {
            life.deadline = Instant::now() + lifetime;
        }
        Ok(())
    }

    /// Surface a monitor failure (stderr cap, lifetime, reap) recorded
    /// since the last lifecycle check.
    pub fn check(&self) -> Result<(), ProcError> {
        self.failure()
    }

    /// The process id of the child. On Unix it is also the group
    /// leader, since the child called `setpgid(0, 0)` before `exec`.
    pub fn pid(&self) -> u32 {
        lock(&self.life).child.id()
    }

    /// The capped stderr tail so far, including anything drained by the
    /// monitor after a kill — for error messages when a frame never
    /// arrives.
    pub fn stderr_tail(&self) -> Vec<u8> {
        lock(&self.life).stderr.clone()
    }

    fn failure(&self) -> Result<(), ProcError> {
        let life = lock(&self.life);
        match &life.failure {
            Some(Failure::StderrCap) => Err(ProcError::StderrCapExceeded),
            Some(Failure::StderrIo(message)) => {
                Err(ProcError::Backend(ProcBackend::StderrIo(message.clone())))
            }
            Some(Failure::Reap(message)) => {
                Err(ProcError::Backend(ProcBackend::Reap(message.clone())))
            }
            Some(Failure::Lifetime) => Err(ProcError::LifetimeExceeded),
            None => Ok(()),
        }
    }

    /// Write one NDJSON frame. The frame cap is checked before the
    /// first byte moves; a child that stops reading is bounded by the
    /// write deadline, after which the session is killed rather than
    /// hung.
    pub fn write(&mut self, frame: &Json) -> Result<(), ProcError> {
        let wire = encode_ndjson(frame, self.config.max_frame_bytes)?;
        self.write_wire(&wire)
    }

    /// Wait for the exit status, bounded by `timeout`; `None` if it did
    /// not arrive in time.
    pub fn wait(&mut self, timeout: Duration) -> Result<Option<ProcessExit>, ProcError> {
        let deadline = Instant::now() + timeout;
        loop {
            self.failure()?;
            if let Some(exit) = lock(&self.life).exit.clone() {
                return Ok(Some(exit));
            }
            if Instant::now() >= deadline {
                return Ok(None);
            }
            thread::sleep(
                deadline
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(5)),
            );
        }
    }

    /// End of stream: a half-assembled frame is a protocol violation,
    /// and a recorded unsuccessful exit is a backend failure.
    fn at_eof(&self) -> Result<(), ProcError> {
        if !self.buffered.is_empty() {
            return Err(ProcError::TruncatedFrame);
        }
        let life = lock(&self.life);
        if let Some(exit) = &life.exit
            && !exit.success
        {
            return Err(ProcError::ExitFailure(exit.clone()));
        }
        Ok(())
    }

    /// The end-of-stream outcome for the raw faces: the stream face
    /// reports EOF as EOF — the exit status is collected separately —
    /// while the raw frame face folds an unsuccessful exit into the
    /// error.
    fn raw_eof(&self, exit_at_eof: bool) -> Result<RawRead, ProcError> {
        if exit_at_eof {
            self.at_eof().map(|()| RawRead::Eof)
        } else {
            Ok(RawRead::Eof)
        }
    }
}

/// The Unix session: its own process group, rlimits, nonblocking pipes,
/// a monitor thread and NDJSON framing, with every wait bounded by a
/// deadline and a Drop that reaps as a last resort.
#[cfg(unix)]
pub struct BoundedProcess {
    life: Arc<Mutex<Life>>,
    monitor: Option<JoinHandle<()>>,
    stdin: Option<ChildStdin>,
    stdout: Option<ChildStdout>,
    config: BoundedSpawnConfig,
    /// Assembled bytes of the frame currently being read (NDJSON mode).
    buffered: Vec<u8>,
    output_bytes: usize,
    eof: bool,
}

#[cfg(unix)]
fn signal(life: &mut Life) {
    if life.exit.is_some() {
        return;
    }
    let pid = life.child.id();
    if pid != 0 {
        // Negative pid: signal the whole process group set at spawn, so
        // interpreter children die with the bridge.
        unsafe {
            libc::kill(-(pid as i32), libc::SIGKILL);
        }
    }
    let _ = life.child.kill();
}

#[cfg(unix)]
fn nonblocking(fd: RawFd) -> std::io::Result<()> {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Poll one descriptor. POLLHUP/POLLERR/POLLNVAL count as ready so a
/// closed pipe is discovered by reading it, never by hanging on a poll
/// that never fires.
#[cfg(unix)]
fn poll_fd(fd: RawFd, events: i16, timeout: Duration) -> std::io::Result<bool> {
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
            if error.kind() == ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        return Ok(result > 0
            && descriptor.revents & (events | libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)
                != 0);
    }
}

/// One nonblocking stdout read, classified before any clock wait:
/// `Bytes` — data arrived; `Eof` — the pipe closed; `Pending` — the
/// pipe is dry and the caller should poll.
#[cfg(unix)]
enum StdoutRead {
    Bytes(Vec<u8>),
    Eof,
    Pending,
}

#[cfg(unix)]
impl BoundedProcess {
    /// Spawn the standard command shape for `config`: `executable` with
    /// `argv` in `cwd`, environment cleared down to the grant.
    pub fn spawn(config: &BoundedSpawnConfig) -> Result<Self, ProcError> {
        Self::spawn_command(config.build_command(), config)
    }

    /// Spawn a caller-shaped command under the full discipline. The
    /// stdio pipes are forced to piped and nonblocking; the process
    /// group, rlimits and exec-boundary descriptor hygiene are applied
    /// in `pre_exec` before the child can draw breath; the monitor
    /// thread takes over from there.
    pub fn spawn_command(
        mut command: Command,
        config: &BoundedSpawnConfig,
    ) -> Result<Self, ProcError> {
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let address = config.max_address_space;
        let cpu = config.max_cpu_seconds;
        // The configured value is the child's own fork budget; the uid's
        // live task count is added so unrelated desktop load cannot
        // refuse the jail bootstrap (see `effective_nproc`).
        let processes = nproc_limit(config.max_processes);
        let close_inherited = config.close_inherited_fds;
        unsafe {
            command.pre_exec(move || {
                if libc::setpgid(0, 0) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                // libc's setrlimit resource param has platform shapes:
                // c_int on Darwin and musl, a u32 alias (__rlimit_resource_t)
                // on glibc — hardcoding either one breaks the other platform.
                // Take c_int and cast at the call; the RLIMIT_* constants
                // are single-digit values, so every cast is lossless.
                let set_rlimit = |kind: libc::c_int, limit: u64| -> Result<(), std::io::Error> {
                    let limit = libc::rlimit {
                        rlim_cur: limit as libc::rlim_t,
                        rlim_max: limit as libc::rlim_t,
                    };
                    #[cfg(all(not(target_os = "macos"), target_env = "gnu"))]
                    let rc = libc::setrlimit(kind as libc::__rlimit_resource_t, &limit);
                    #[cfg(any(target_os = "macos", target_env = "musl"))]
                    let rc = libc::setrlimit(kind, &limit);
                    if rc != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                };
                // RLIMIT_AS accepts a finite cap on Linux only: Darwin
                // rejects one with EINVAL, so the address-space ceiling
                // is a documented platform gap on macOS — CPU, NPROC,
                // NOFILE still bind there, and the reader caps output
                // bytes independently.
                #[cfg(not(target_os = "macos"))]
                if let Some(address) = address {
                    set_rlimit(libc::RLIMIT_AS as libc::c_int, address)?;
                }
                #[cfg(target_os = "macos")]
                let _ = address;
                set_rlimit(libc::RLIMIT_CPU as libc::c_int, cpu)?;
                set_rlimit(libc::RLIMIT_NPROC as libc::c_int, processes)?;
                set_rlimit(libc::RLIMIT_NOFILE as libc::c_int, MAX_OPEN_FILES)?;
                set_rlimit(libc::RLIMIT_CORE as libc::c_int, 0)?;
                if close_inherited {
                    // CLOEXEC keeps Rust's spawn error pipe until exec
                    // while closing every unrelated inherited capability
                    // at the exec boundary.
                    #[cfg(target_os = "macos")]
                    {
                        // No close_range syscall on macOS: mark every
                        // descriptor above the stdio trio close-on-exec
                        // up to the limit RLIMIT_NOFILE just set.
                        let limit = libc::getdtablesize();
                        for fd in 3..limit {
                            let flags = libc::fcntl(fd, libc::F_GETFD);
                            if flags >= 0 {
                                libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC);
                            }
                        }
                    }
                    #[cfg(not(target_os = "macos"))]
                    if libc::syscall(
                        libc::SYS_close_range,
                        3u32,
                        u32::MAX,
                        libc::CLOSE_RANGE_CLOEXEC,
                    ) != 0
                    {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
        let mut child = command
            .spawn()
            .map_err(|error| ProcError::Backend(ProcBackend::Spawn(error)))?;
        let stdin = child
            .stdin
            .take()
            .ok_or(ProcError::Backend(ProcBackend::MissingStdin))?;
        let stdout = child
            .stdout
            .take()
            .ok_or(ProcError::Backend(ProcBackend::MissingStdout))?;
        let mut stderr = child
            .stderr
            .take()
            .ok_or(ProcError::Backend(ProcBackend::MissingStderr))?;
        if let Err(error) = nonblocking(stdin.as_raw_fd())
            .and_then(|_| nonblocking(stdout.as_raw_fd()))
            .and_then(|_| nonblocking(stderr.as_raw_fd()))
        {
            let _ = child.kill();
            let _ = child.wait();
            return Err(ProcError::Backend(ProcBackend::Nonblocking(error)));
        }
        let life = Arc::new(Mutex::new(Life {
            child,
            exit: None,
            failure: None,
            cancelled: false,
            stderr: Vec::new(),
            deadline: Instant::now() + config.lifetime,
        }));
        let monitor_life = life.clone();
        let cap = config.max_stderr_bytes;
        let monitor = thread::spawn(move || {
            let mut chunk = [0u8; STDERR_CHUNK];
            loop {
                let mut life = lock(&monitor_life);
                // stderr is a diagnostic channel, never a data channel:
                // it is drained even while nobody is reading frames, so
                // a chatty child cannot hide behind an idle pipe.
                loop {
                    match stderr.read(&mut chunk) {
                        Ok(0) => break,
                        Ok(n) => {
                            if life.stderr.len().saturating_add(n) > cap {
                                let remaining = cap.saturating_sub(life.stderr.len());
                                life.stderr.extend_from_slice(&chunk[..remaining]);
                                life.failure = Some(Failure::StderrCap);
                                signal(&mut life);
                                break;
                            }
                            life.stderr.extend_from_slice(&chunk[..n]);
                        }
                        Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                        Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                        Err(error) => {
                            life.failure = Some(Failure::StderrIo(error.to_string()));
                            signal(&mut life);
                            break;
                        }
                    }
                }
                if life.cancelled {
                    signal(&mut life);
                }
                if Instant::now() >= life.deadline && life.failure.is_none() && !life.cancelled {
                    life.failure = Some(Failure::Lifetime);
                    signal(&mut life);
                }
                match life.child.try_wait() {
                    Ok(Some(status)) => {
                        // One last drain: the pipe may still hold the
                        // final bytes a dying child flushed.
                        loop {
                            match stderr.read(&mut chunk) {
                                Ok(0) => break,
                                Ok(n) => {
                                    if life.stderr.len().saturating_add(n) > cap {
                                        let remaining = cap.saturating_sub(life.stderr.len());
                                        life.stderr.extend_from_slice(&chunk[..remaining]);
                                        life.failure = Some(Failure::StderrCap);
                                        break;
                                    }
                                    life.stderr.extend_from_slice(&chunk[..n]);
                                }
                                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                                Err(error) => {
                                    life.failure = Some(Failure::StderrIo(error.to_string()));
                                    break;
                                }
                            }
                        }
                        life.exit = Some(ProcessExit {
                            success: status.success(),
                            code: status.code(),
                            signal: status.signal(),
                            stderr: life.stderr.clone(),
                        });
                        break;
                    }
                    Ok(None) => (),
                    Err(error) => {
                        life.failure = Some(Failure::Reap(error.to_string()));
                        signal(&mut life);
                    }
                }
                drop(life);
                thread::sleep(Duration::from_millis(5));
            }
        });
        Ok(Self {
            life,
            monitor: Some(monitor),
            stdin: Some(stdin),
            stdout: Some(stdout),
            config: config.clone(),
            buffered: Vec::new(),
            output_bytes: 0,
            eof: false,
        })
    }

    /// Read one NDJSON frame, bounded by `timeout`. Transport failure,
    /// protocol violation or lifetime expiry kill the session: the
    /// channel cannot be trusted after any of them.
    pub fn read(&mut self, timeout: Duration) -> Result<ProcessRead, ProcError> {
        let result = self.read_frames(timeout);
        if result.is_err() {
            let _ = self.kill();
        }
        result
    }

    fn read_frames(&mut self, timeout: Duration) -> Result<ProcessRead, ProcError> {
        let deadline = Instant::now() + timeout;
        loop {
            self.failure()?;
            if let Some(frame) = next_ndjson(&mut self.buffered, self.config.max_frame_bytes)? {
                return Ok(ProcessRead::Frame(frame));
            }
            if self.eof {
                return self.at_eof().map(|()| ProcessRead::Eof);
            }
            match self.read_stdout_chunk()? {
                StdoutRead::Bytes(bytes) => {
                    self.buffered.extend_from_slice(&bytes);
                    continue;
                }
                // The pipe closed: the read itself says so, so the end
                // of the stream is reported before the clock is
                // consulted — a zero timeout still sees the EOF.
                StdoutRead::Eof => return self.at_eof().map(|()| ProcessRead::Eof),
                StdoutRead::Pending => (),
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(ProcessRead::Timeout);
            }
            self.poll_stdout(remaining)?;
        }
    }

    /// Read raw stdout bytes bounded by `timeout`, for consumers with
    /// their own framing on top of the same bounded pipes.
    pub fn read_raw(&mut self, timeout: Duration) -> Result<RawRead, ProcError> {
        let result = self.read_bytes(timeout, true);
        if result.is_err() {
            let _ = self.kill();
        }
        result
    }

    /// Raw stdout bytes where end of stream is always `Eof`. The exit
    /// status is collected with [`BoundedProcess::wait`], never folded
    /// into the stream, so a caller's EOF handling cannot race the
    /// monitor's exit record.
    pub fn read_stream(&mut self, timeout: Duration) -> Result<RawRead, ProcError> {
        let result = self.read_bytes(timeout, false);
        if result.is_err() {
            let _ = self.kill();
        }
        result
    }

    fn read_bytes(&mut self, timeout: Duration, exit_at_eof: bool) -> Result<RawRead, ProcError> {
        let deadline = Instant::now() + timeout;
        loop {
            self.failure()?;
            if self.eof {
                return self.raw_eof(exit_at_eof);
            }
            match self.read_stdout_chunk()? {
                StdoutRead::Bytes(bytes) => return Ok(RawRead::Bytes(bytes)),
                // The pipe closed: the read itself says so, so the end
                // of the stream is reported before the clock is
                // consulted — a zero timeout still sees the EOF.
                StdoutRead::Eof => return self.raw_eof(exit_at_eof),
                StdoutRead::Pending => (),
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(RawRead::Timeout);
            }
            self.poll_stdout(remaining)?;
        }
    }

    /// One nonblocking stdout read, classified before the clock is
    /// consulted: `Bytes` — data arrived; `Eof` — the pipe closed;
    /// `Pending` — the pipe is dry and the caller should poll.
    fn read_stdout_chunk(&mut self) -> Result<StdoutRead, ProcError> {
        let cap = self.config.max_output_bytes;
        let stdout = self
            .stdout
            .as_mut()
            .ok_or(ProcError::Backend(ProcBackend::StdoutClosed))?;
        let mut chunk = [0u8; READ_CHUNK];
        match stdout.read(&mut chunk) {
            Ok(0) => {
                self.eof = true;
                Ok(StdoutRead::Eof)
            }
            Ok(n) => {
                self.output_bytes = self.output_bytes.saturating_add(n);
                if let Some(cap) = cap
                    && self.output_bytes > cap
                {
                    return Err(ProcError::OutputCapExceeded);
                }
                Ok(StdoutRead::Bytes(chunk[..n].to_vec()))
            }
            // An interrupted read consumed nothing, so the pipe is
            // still dry: poll and read again rather than mistake it
            // for data.
            Err(error) if error.kind() == ErrorKind::Interrupted => Ok(StdoutRead::Pending),
            Err(error) if error.kind() == ErrorKind::WouldBlock => Ok(StdoutRead::Pending),
            Err(error) => Err(ProcError::Backend(ProcBackend::Io(error))),
        }
    }

    fn poll_stdout(&mut self, remaining: Duration) -> Result<(), ProcError> {
        let stdout = self
            .stdout
            .as_ref()
            .ok_or(ProcError::Backend(ProcBackend::StdoutClosed))?;
        poll_fd(stdout.as_raw_fd(), libc::POLLIN, remaining.min(POLL_SLICE))
            .map(|_ready| ())
            .map_err(|error| ProcError::Backend(ProcBackend::Io(error)))
    }

    /// Is a frame (or an end) already available without waiting?
    pub fn readable(&self) -> Result<bool, ProcError> {
        self.failure()?;
        Ok(!self.buffered.is_empty()
            || self.eof
            || self
                .stdout
                .as_ref()
                .map_or(Ok(true), |out| {
                    poll_fd(out.as_raw_fd(), libc::POLLIN, Duration::ZERO)
                })
                .map_err(|error| ProcError::Backend(ProcBackend::Io(error)))?)
    }

    /// Write raw bytes through the same bounded stdin path — the
    /// content-length and other consumer-side framing lives here.
    pub fn write_wire(&mut self, wire: &[u8]) -> Result<(), ProcError> {
        let deadline = Instant::now() + self.config.write_timeout;
        let mut position = 0;
        while position < wire.len() {
            self.failure()?;
            let stdin = self
                .stdin
                .as_mut()
                .ok_or(ProcError::Backend(ProcBackend::StdinClosed))?;
            match stdin.write(&wire[position..]) {
                Ok(0) => {
                    let _ = self.kill();
                    return Err(ProcError::Backend(ProcBackend::ZeroWrite));
                }
                Ok(n) => position += n,
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        let _ = self.kill();
                        return Err(ProcError::WriteDeadline);
                    }
                    poll_fd(stdin.as_raw_fd(), libc::POLLOUT, remaining.min(POLL_SLICE))
                        .map_err(|error| ProcError::Backend(ProcBackend::Io(error)))?;
                }
                Err(error) => {
                    let _ = self.kill();
                    return Err(ProcError::Backend(ProcBackend::Io(error)));
                }
            }
        }
        Ok(())
    }

    /// Close stdin — for an orderly child that treats EOF as its exit
    /// signal — before a bounded [`BoundedProcess::wait`].
    pub fn close_stdin(&mut self) {
        self.stdin.take();
    }

    /// Kill the process group and reap. Returns the child's exit with
    /// its stderr tail so a silent death still carries its diagnosis.
    pub fn kill(&mut self) -> Result<ProcessExit, ProcError> {
        self.stdin.take();
        self.stdout.take();
        self.eof = true;
        {
            let mut life = lock(&self.life);
            life.cancelled = true;
            signal(&mut life);
        }
        let deadline = Instant::now() + REAP_DEADLINE;
        loop {
            if let Some(exit) = lock(&self.life).exit.clone() {
                if let Some(monitor) = self.monitor.take() {
                    let _ = monitor.join();
                }
                return Ok(exit);
            }
            if Instant::now() >= deadline {
                return Err(ProcError::Backend(ProcBackend::ReapTimeout));
            }
            thread::sleep(Duration::from_millis(5));
        }
    }
}

#[cfg(unix)]
impl Drop for BoundedProcess {
    /// A session dropped without an explicit kill still must not leak
    /// the process group: SIGKILL the group and reap, best effort.
    fn drop(&mut self) {
        let _ = self.kill();
    }
}

/// The Windows session: the same caps and deadlines as the Unix one,
/// carried by reader and writer threads instead of by nonblocking pipes
/// and `poll`.
///
/// Windows has no `poll`, and a pipe read cannot be told "not yet" — it
/// blocks until a byte arrives. So the pipes are drained by threads:
/// the stdout reader hands its bytes to the consumer through a bounded
/// queue whose wait carries the deadline, and the writer thread reports
/// a write that did not finish in time. The bounded queue is also the
/// backpressure: a child that writes faster than the consumer reads
/// stops at the pipe, exactly as it would on Unix.
#[cfg(not(unix))]
pub struct BoundedProcess {
    life: Arc<Mutex<Life>>,
    monitor: Option<JoinHandle<()>>,
    /// The writer thread's request channel; dropping it closes stdin.
    stdin: Option<std::sync::mpsc::SyncSender<WriteJob>>,
    stdout: StdoutQueue,
    config: BoundedSpawnConfig,
    /// Assembled bytes of the frame currently being read (NDJSON mode).
    buffered: Vec<u8>,
    output_bytes: usize,
}

/// One outbound write, with the channel the writer thread answers on.
#[cfg(not(unix))]
struct WriteJob {
    wire: Vec<u8>,
    done: std::sync::mpsc::SyncSender<Result<(), std::io::Error>>,
}

/// The stdout reader's queue: the chunks it has produced, the
/// end-of-stream flag, and the condition variable both sides wait on.
/// The inner state is shared, so the reader thread and the session
/// hold the same queue.
#[cfg(not(unix))]
#[derive(Clone)]
struct StdoutQueue {
    inner: Arc<StdoutInner>,
}

#[cfg(not(unix))]
struct StdoutInner {
    state: Mutex<StdoutState>,
    filled: std::sync::Condvar,
    drained: std::sync::Condvar,
}

#[cfg(not(unix))]
struct StdoutState {
    chunks: std::collections::VecDeque<Vec<u8>>,
    eof: bool,
    /// The reader's error, if the pipe failed before it closed.
    failure: Option<String>,
}

/// How many chunks may sit between the reader and the consumer. The
/// queue is the backpressure: a full queue stops the reader, and a
/// stopped reader stops the child at the pipe.
#[cfg(not(unix))]
const STDOUT_QUEUE_DEPTH: usize = 8;

/// What one wait for stdout produced.
#[cfg(not(unix))]
enum Chunk {
    Bytes(Vec<u8>),
    Timeout,
    Eof,
}

#[cfg(not(unix))]
fn signal(life: &mut Life) {
    if life.exit.is_some() {
        return;
    }
    // Windows has no process group to signal: `Child::kill` terminates
    // this process only, and the grandchildren it spawned keep running.
    // That is a platform limit, not a policy choice, and it is stated
    // here rather than papered over with a fake group kill.
    let _ = life.child.kill();
}

#[cfg(not(unix))]
impl StdoutQueue {
    fn new() -> Self {
        Self {
            inner: Arc::new(StdoutInner {
                state: Mutex::new(StdoutState {
                    chunks: std::collections::VecDeque::new(),
                    eof: false,
                    failure: None,
                }),
                filled: std::sync::Condvar::new(),
                drained: std::sync::Condvar::new(),
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, StdoutState> {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    /// The reader's side: hand a chunk over, waiting for room when the
    /// consumer is behind.
    fn push(&self, chunk: Vec<u8>) {
        let mut state = self.lock();
        while state.chunks.len() >= STDOUT_QUEUE_DEPTH && !state.eof {
            state = self
                .inner
                .drained
                .wait(state)
                .unwrap_or_else(|error| error.into_inner());
        }
        state.chunks.push_back(chunk);
        self.inner.filled.notify_all();
    }

    /// The reader's side: the pipe closed, or failed on the way.
    fn finish(&self, failure: Option<String>) {
        let mut state = self.lock();
        state.eof = true;
        if state.failure.is_none() {
            state.failure = failure;
        }
        self.inner.filled.notify_all();
        self.inner.drained.notify_all();
    }

    /// The consumer's side: the next chunk, the end of the stream, or
    /// the reader's failure.
    fn pop(&self, deadline: Instant) -> Result<Chunk, ProcError> {
        let mut state = self.lock();
        loop {
            if let Some(chunk) = state.chunks.pop_front() {
                self.inner.drained.notify_all();
                return Ok(Chunk::Bytes(chunk));
            }
            if let Some(failure) = state.failure.clone() {
                return Err(ProcError::Backend(ProcBackend::StderrIo(failure)));
            }
            if state.eof {
                return Ok(Chunk::Eof);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(Chunk::Timeout);
            }
            let (next, timeout) = self
                .inner
                .filled
                .wait_timeout(state, remaining)
                .unwrap_or_else(|error| error.into_inner());
            state = next;
            if timeout.timed_out() && state.chunks.is_empty() && !state.eof {
                return Ok(Chunk::Timeout);
            }
        }
    }

    /// Is a chunk (or the end) already available without waiting?
    fn is_ready(&self) -> bool {
        let state = self.lock();
        !state.chunks.is_empty() || state.eof
    }
}

#[cfg(not(unix))]
impl BoundedProcess {
    /// Spawn the standard command shape for `config`: `executable` with
    /// `argv` in `cwd`, environment cleared down to the grant.
    pub fn spawn(config: &BoundedSpawnConfig) -> Result<Self, ProcError> {
        Self::spawn_command(config.build_command(), config)
    }

    /// Spawn a caller-shaped command under the discipline Windows can
    /// offer: an empty environment plus the grant, piped stdio with
    /// caps, a lifetime deadline and a kill on drop. The rlimits, the
    /// process group and the exec-boundary descriptor hygiene of the
    /// Unix backend have no Windows counterpart and are not faked.
    pub fn spawn_command(
        mut command: Command,
        config: &BoundedSpawnConfig,
    ) -> Result<Self, ProcError> {
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command
            .spawn()
            .map_err(|error| ProcError::Backend(ProcBackend::Spawn(error)))?;
        let stdin = child
            .stdin
            .take()
            .ok_or(ProcError::Backend(ProcBackend::MissingStdin))?;
        let stdout = child
            .stdout
            .take()
            .ok_or(ProcError::Backend(ProcBackend::MissingStdout))?;
        let stderr = child
            .stderr
            .take()
            .ok_or(ProcError::Backend(ProcBackend::MissingStderr))?;

        // The stdout reader: the only place stdout is read, so the
        // consumer never blocks in a pipe read and the deadline is
        // enforceable.
        let queue = StdoutQueue::new();
        let reader_queue = queue.clone();
        thread::spawn(move || {
            let mut stdout = stdout;
            let mut chunk = [0u8; READ_CHUNK];
            let mut failure = None;
            loop {
                match stdout.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => reader_queue.push(chunk[..n].to_vec()),
                    Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                    Err(error) => {
                        failure = Some(error.to_string());
                        break;
                    }
                }
            }
            reader_queue.finish(failure);
        });

        // The writer: it owns stdin, so a write the child never reads
        // cannot block the caller past the write deadline.
        let (stdin_tx, stdin_rx) = std::sync::mpsc::sync_channel::<WriteJob>(4);
        thread::spawn(move || {
            let mut stdin = stdin;
            while let Ok(job) = stdin_rx.recv() {
                let result = stdin.write_all(&job.wire).and_then(|()| stdin.flush());
                let failed = result.is_err();
                let _ = job.done.send(result);
                if failed {
                    break;
                }
            }
            // Falling out of the loop drops stdin, which is the EOF the
            // child sees when the session ends.
        });

        let life = Arc::new(Mutex::new(Life {
            child,
            exit: None,
            failure: None,
            cancelled: false,
            stderr: Vec::new(),
            deadline: Instant::now() + config.lifetime,
        }));

        // The stderr reader: stderr is a diagnostic channel, never a
        // data channel, so it is drained even while nobody is reading
        // frames, and the cap is enforced here rather than at the
        // consumer.
        let stderr_life = life.clone();
        let cap = config.max_stderr_bytes;
        thread::spawn(move || {
            let mut stderr = stderr;
            let mut chunk = [0u8; STDERR_CHUNK];
            loop {
                match stderr.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        let mut life = lock(&stderr_life);
                        if life.stderr.len().saturating_add(n) > cap {
                            let remaining = cap.saturating_sub(life.stderr.len());
                            life.stderr.extend_from_slice(&chunk[..remaining]);
                            life.failure = Some(Failure::StderrCap);
                            signal(&mut life);
                            break;
                        }
                        life.stderr.extend_from_slice(&chunk[..n]);
                    }
                    Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                    Err(error) => {
                        let mut life = lock(&stderr_life);
                        life.failure = Some(Failure::StderrIo(error.to_string()));
                        signal(&mut life);
                        break;
                    }
                }
            }
        });

        // The monitor: it enforces the lifetime deadline and reaps the
        // exit status, so a caller that only waits still learns the
        // child's fate.
        let monitor_life = life.clone();
        let monitor = thread::spawn(move || {
            loop {
                {
                    let mut life = lock(&monitor_life);
                    if life.cancelled {
                        signal(&mut life);
                    }
                    if Instant::now() >= life.deadline && life.failure.is_none() && !life.cancelled
                    {
                        life.failure = Some(Failure::Lifetime);
                        signal(&mut life);
                    }
                    match life.child.try_wait() {
                        Ok(Some(status)) => {
                            life.exit = Some(ProcessExit {
                                success: status.success(),
                                code: status.code(),
                                // Windows has no signals to report.
                                signal: None,
                                stderr: life.stderr.clone(),
                            });
                            break;
                        }
                        Ok(None) => (),
                        Err(error) => {
                            life.failure = Some(Failure::Reap(error.to_string()));
                            signal(&mut life);
                        }
                    }
                }
                thread::sleep(Duration::from_millis(5));
            }
        });

        Ok(Self {
            life,
            monitor: Some(monitor),
            stdin: Some(stdin_tx),
            stdout: queue,
            config: config.clone(),
            buffered: Vec::new(),
            output_bytes: 0,
        })
    }

    /// Read one NDJSON frame, bounded by `timeout`. Transport failure,
    /// protocol violation or lifetime expiry kill the session: the
    /// channel cannot be trusted after any of them.
    pub fn read(&mut self, timeout: Duration) -> Result<ProcessRead, ProcError> {
        let result = self.read_frames(timeout);
        if result.is_err() {
            let _ = self.kill();
        }
        result
    }

    fn read_frames(&mut self, timeout: Duration) -> Result<ProcessRead, ProcError> {
        let deadline = Instant::now() + timeout;
        loop {
            self.failure()?;
            if let Some(frame) = next_ndjson(&mut self.buffered, self.config.max_frame_bytes)? {
                return Ok(ProcessRead::Frame(frame));
            }
            match self.stdout.pop(deadline)? {
                Chunk::Bytes(bytes) => {
                    self.count_output(bytes.len())?;
                    self.buffered.extend_from_slice(&bytes);
                }
                Chunk::Eof => return self.at_eof().map(|()| ProcessRead::Eof),
                Chunk::Timeout => return Ok(ProcessRead::Timeout),
            }
        }
    }

    /// Read raw stdout bytes bounded by `timeout`, for consumers with
    /// their own framing on top of the same bounded pipes.
    pub fn read_raw(&mut self, timeout: Duration) -> Result<RawRead, ProcError> {
        let result = self.read_bytes(timeout, true);
        if result.is_err() {
            let _ = self.kill();
        }
        result
    }

    /// Raw stdout bytes where end of stream is always `Eof`. The exit
    /// status is collected with [`BoundedProcess::wait`], never folded
    /// into the stream, so a caller's EOF handling cannot race the
    /// monitor's exit record.
    pub fn read_stream(&mut self, timeout: Duration) -> Result<RawRead, ProcError> {
        let result = self.read_bytes(timeout, false);
        if result.is_err() {
            let _ = self.kill();
        }
        result
    }

    fn read_bytes(&mut self, timeout: Duration, exit_at_eof: bool) -> Result<RawRead, ProcError> {
        let deadline = Instant::now() + timeout;
        loop {
            self.failure()?;
            match self.stdout.pop(deadline)? {
                Chunk::Bytes(bytes) => {
                    self.count_output(bytes.len())?;
                    return Ok(RawRead::Bytes(bytes));
                }
                Chunk::Eof => return self.raw_eof(exit_at_eof),
                Chunk::Timeout => return Ok(RawRead::Timeout),
            }
        }
    }

    /// The cumulative stdout cap, counted over the whole session.
    fn count_output(&mut self, bytes: usize) -> Result<(), ProcError> {
        self.output_bytes = self.output_bytes.saturating_add(bytes);
        if let Some(cap) = self.config.max_output_bytes
            && self.output_bytes > cap
        {
            return Err(ProcError::OutputCapExceeded);
        }
        Ok(())
    }

    /// Is a frame (or an end) already available without waiting?
    pub fn readable(&self) -> Result<bool, ProcError> {
        self.failure()?;
        Ok(!self.buffered.is_empty() || self.stdout.is_ready())
    }

    /// Write raw bytes through the same bounded stdin path — the
    /// content-length and other consumer-side framing lives here.
    pub fn write_wire(&mut self, wire: &[u8]) -> Result<(), ProcError> {
        self.failure()?;
        let deadline = Instant::now() + self.config.write_timeout;
        let (done_tx, done_rx) = std::sync::mpsc::sync_channel(1);
        let sender = self
            .stdin
            .as_ref()
            .ok_or(ProcError::Backend(ProcBackend::StdinClosed))?;
        sender
            .send(WriteJob {
                wire: wire.to_vec(),
                done: done_tx,
            })
            .map_err(|_| ProcError::Backend(ProcBackend::StdinClosed))?;
        let remaining = deadline.saturating_duration_since(Instant::now());
        match done_rx.recv_timeout(remaining) {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) => {
                let _ = self.kill();
                Err(ProcError::Backend(ProcBackend::Io(error)))
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                let _ = self.kill();
                Err(ProcError::WriteDeadline)
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                let _ = self.kill();
                Err(ProcError::Backend(ProcBackend::StdinClosed))
            }
        }
    }

    /// Close stdin — for an orderly child that treats EOF as its exit
    /// signal — before a bounded [`BoundedProcess::wait`].
    pub fn close_stdin(&mut self) {
        self.stdin.take();
    }

    /// Kill the child and reap. Returns the child's exit with its
    /// stderr tail so a silent death still carries its diagnosis.
    pub fn kill(&mut self) -> Result<ProcessExit, ProcError> {
        self.stdin.take();
        {
            let mut life = lock(&self.life);
            life.cancelled = true;
            signal(&mut life);
        }
        let deadline = Instant::now() + REAP_DEADLINE;
        loop {
            if let Some(exit) = lock(&self.life).exit.clone() {
                if let Some(monitor) = self.monitor.take() {
                    let _ = monitor.join();
                }
                return Ok(exit);
            }
            if Instant::now() >= deadline {
                return Err(ProcError::Backend(ProcBackend::ReapTimeout));
            }
            thread::sleep(Duration::from_millis(5));
        }
    }
}

#[cfg(not(unix))]
impl Drop for BoundedProcess {
    /// A session dropped without an explicit kill still must not leave
    /// the child running: kill it and reap, best effort.
    fn drop(&mut self) {
        let _ = self.kill();
    }
}

#[cfg(test)]
mod nproc_tests {
    use super::*;

    /// The bound keeps the configured budget as the CHILD's fork budget,
    /// above the uid's live tasks: a busy desktop (13k tasks) with the
    /// example's 4096 must not arm 4096 as the literal rlimit.
    #[test]
    fn the_bound_adds_the_live_uid_task_count() {
        assert_eq!(
            effective_nproc(4096, 13_001),
            13_001 + 4096 + NPROC_HEADROOM
        );
        assert_eq!(effective_nproc(2, 0), 2 + NPROC_HEADROOM);
        assert_eq!(effective_nproc(u64::MAX, 7), u64::MAX, "saturating");
    }

    /// `/proc` counting is the live half of the bound on Linux; this
    /// host has thousands of tasks, and at least this test's own process
    /// must be counted.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_live_count_is_available_and_positive() {
        let count = current_uid_tasks().expect("/proc is mounted on Linux");
        assert!(count >= 1, "the test process itself is counted");
        // The exact count moves while the test runs (other processes
        // fork); the deterministic property is that the live half is
        // INCLUDED, not merely the configured budget plus headroom.
        assert!(
            nproc_limit(4) > effective_nproc(4, 0),
            "the spawn bound includes the live uid task count"
        );
    }
}

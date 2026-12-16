use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::error::EvalError;

/// Host I/O interface for decoupling output, input, and file access
/// from std::io. Permits output capturing in tests, WASM embeddings,
/// and sandbox environments (ADR-011).
pub trait IoHost: Send + Sync {
    fn print(&self, msg: &str) -> Result<(), EvalError>;
    fn println(&self, msg: &str) -> Result<(), EvalError>;
    fn read_line(&self) -> Result<String, EvalError>;

    /// Read exactly `n` bytes from standard input as UTF-8. Named
    /// refusal by default: a host that cannot serve a framed stdin
    /// stream says so instead of returning a short read. Protocol
    /// servers (LSP Content-Length framing) use this; line-oriented
    /// `read_line` cannot substitute.
    fn read_stdin_bytes(&self, _n: usize) -> Result<String, EvalError> {
        Err(EvalError::custom(
            "host does not grant exact stdin byte reads",
        ))
    }

    /// Working directory used to resolve relative paths. Sandboxed hosts
    /// may return an error to disallow path resolution.
    fn current_dir(&self) -> Result<String, EvalError>;
    /// Read an entire file as a string.
    fn read_file(&self, path: &str) -> Result<String, EvalError>;
    /// Write a string to a file.
    fn write_file(&self, path: &str, data: &str) -> Result<(), EvalError>;
    /// Check whether a file exists.
    fn file_exists(&self, path: &str) -> Result<bool, EvalError>;

    /// Canonical authority identity. Hosts without filesystem authority refuse.
    fn canonicalize_path(&self, _path: &str) -> Result<String, EvalError> {
        Err(EvalError::custom("host does not grant path resolution"))
    }

    fn is_directory(&self, _path: &str) -> Result<bool, EvalError> {
        Err(EvalError::custom(
            "host does not grant directory inspection",
        ))
    }

    // ── Byte files (ADR-046 I/O 统一模型: 字节与文本并重) ────────────
    //
    // The text methods above keep their frozen UTF-8 semantics; these are
    // the byte-faithful counterparts. Like `canonicalize_path`/`is_directory`,
    // the defaults are named refusals: a host that cannot serve bytes says
    // so instead of guessing.

    /// Read an entire file as bytes. Binary payloads (images, fonts,
    /// models) must not pass through a string round trip.
    fn read_file_bytes(&self, _path: &str) -> Result<Vec<u8>, EvalError> {
        Err(EvalError::custom("host does not grant byte file access"))
    }

    /// Write bytes to a file.
    fn write_file_bytes(&self, _path: &str, _data: &[u8]) -> Result<(), EvalError> {
        Err(EvalError::custom("host does not grant byte file write"))
    }

    // ── Mirror resource view (ADR-046 镜像挂载) ──────────────────────
    //
    // Mirror data access, not a filesystem grant: the capability gate
    // passes these through, and only a host that mounts a mirror answers.

    /// Read one mirror resource by archive entry name. A miss is a
    /// not-found error and never falls back to the host filesystem.
    fn read_resource(&self, _name: &str) -> Result<Vec<u8>, EvalError> {
        Err(EvalError::custom("host does not mount a resource mirror"))
    }

    /// Every mirror resource entry name, sorted.
    fn list_resources(&self) -> Result<Vec<String>, EvalError> {
        Err(EvalError::custom("host does not mount a resource mirror"))
    }

    // ── ADR-091 Effect-First IO substrate (stream handles + FS ops) ──
    //
    // Every default is a named refusal: a host that cannot serve an
    // operation says so instead of pretending success. The browser
    // IoHost therefore fails closed for the whole FSEffect face
    // (ADR-091 §3 platform rule) without extra code.

    /// Open `path` under `mode` (ADR-091 `FSOpen`). The returned handle
    /// is the substrate of a `FileStream`; the host must have verified
    /// that the *final opened object* sits inside the granted roots
    /// before the handle escapes.
    fn open_file(&self, _path: &str, _mode: OpenMode) -> Result<Arc<dyn HostStream>, EvalError> {
        Err(EvalError::custom("host does not grant file streams"))
    }

    /// Metadata for `path` (ADR-091 `FSStat`).
    fn stat_path(&self, _path: &str) -> Result<EntryMeta, EvalError> {
        Err(EvalError::custom(
            "capability-denied: host does not grant file metadata",
        ))
    }

    /// Direct child entry names of the directory `path`, sorted
    /// (ADR-091 `FSListDir`).
    fn list_dir(&self, _path: &str) -> Result<Vec<String>, EvalError> {
        Err(EvalError::custom("host does not grant directory listing"))
    }

    /// Create the directory `path` (ADR-091 `FSMkdir`).
    fn make_dir(&self, _path: &str, _recursive: bool) -> Result<(), EvalError> {
        Err(EvalError::custom("host does not grant directory creation"))
    }

    /// Remove the file or directory `path` (ADR-091 `FSRemove`).
    fn remove_path(&self, _path: &str, _recursive: bool) -> Result<(), EvalError> {
        Err(EvalError::custom("host does not grant path removal"))
    }

    /// Rename `from` to `to` (ADR-091 `FSRename`). The host validates
    /// both ends against the granted roots before touching anything.
    fn rename_path(&self, _from: &str, _to: &str) -> Result<(), EvalError> {
        Err(EvalError::custom("host does not grant path renaming"))
    }

    /// Byte write whose commit is a single atomic rename (ADR-091
    /// `:mode :atomic`): either the previous bytes remain or the new
    /// bytes appear whole; a refusal never disturbs the original.
    fn write_file_bytes_atomic(&self, _path: &str, _data: &[u8]) -> Result<(), EvalError> {
        Err(EvalError::custom("host does not grant atomic file write"))
    }
}

// ── ADR-091 §3.3 / ADR-092 L1: the asynchronous FS backend ──────────
//
// A host that can offload `FSOpen` to its own bounded blocking pool
// installs one of these on the evaluation context. The VM thread alone
// decides an outcome: it submits under a VM-minted request identity
// BEFORE the perform point parks, wakes on the backend's signaled
// completion, and either delivers the raw result at the suspension
// point or explicitly disposes it (an opened stream is closed) when no
// live wait can receive it. Nothing here carries a Zio value, a GC
// handle or a continuation across threads: `HostStream` is `Send +
// Sync`, and a failure is a typed class plus a message — `EvalError`
// is not `Send`.

/// One finished asynchronous open — pure host data.
pub enum HostOpenOutcome {
    /// The authority-checked stream, ready to be bound to a handle, with
    /// the exact path the request named — the public `FileStream` records
    /// it, so no VM-side request registry is needed to reconstruct it.
    Opened {
        path: String,
        stream: Arc<dyn HostStream>,
    },
    /// A typed refusal. `class` is the error-class prefix the substrate
    /// already emits (`artifact-unavailable`, `already-exists`,
    /// `capability-denied`, `invalid-input`, `backend-failed`, …); the
    /// VM thread rebuilds the typed error from it.
    Failed {
        class: &'static str,
        message: String,
    },
}

/// One asynchronous FS request that is NOT an open — pure host data.
///
/// The disk queue carries the whole FS face: the path operations
/// (`FSStat` / `FSExists` / `FSListDir` / `FSMkdir` / `FSRemove` /
/// `FSRename`) name a path, and the file stream's read/write name an
/// ALREADY-AUTHORIZED stream handle. A handle is host data too
/// (`HostStream` is `Send + Sync`), so no Zio value, no GC handle and
/// no continuation crosses the thread boundary: the VM thread resolves
/// the handle from its own registry (membership IS the capability)
/// before the request is submitted, and the worker only moves bytes.
#[derive(Clone)]
pub enum HostFsOp {
    /// `FSStat` — the metadata of one path.
    Stat { path: String },
    /// `FSExists` — whether one path exists.
    Exists { path: String },
    /// `FSListDir` — the direct child names of one directory.
    ListDir { path: String },
    /// `FSMkdir` — create one directory.
    MakeDir { path: String, recursive: bool },
    /// `FSRemove` — remove one file or directory.
    Remove { path: String, recursive: bool },
    // ADR-091 §2.1 `:atomic`: the rename is the UNIQUE commit point of
    // `io--write-atomic`, and the commit point never sits behind a
    // suspension. The async lane therefore DECLINES the rename — it
    // keeps the synchronous face, exactly like the `:create-new` open
    // that acquires the temp file.
    /// `StreamRead` on a file stream — the bytes read (empty is EOF).
    /// `timeout` is the op's own `:timeout-ms`: a host whose stream
    /// implements a deadline honours it here exactly as the synchronous
    /// bridge does; a file stream that has no deadline ignores it.
    Read {
        stream: Arc<dyn HostStream>,
        max_bytes: usize,
        timeout: Option<std::time::Duration>,
    },
    /// `StreamWrite` on a file stream — the bytes written.
    Write {
        stream: Arc<dyn HostStream>,
        bytes: Vec<u8>,
        timeout: Option<std::time::Duration>,
    },
}

/// One finished asynchronous FS request that is NOT an open — pure
/// host data. The variant decides the public value the parked perform
/// resumes with, so the synchronous and the asynchronous lane deliver
/// the SAME shape.
#[derive(Debug)]
pub enum HostFsOpOutcome {
    /// `FSStat` — the metadata record.
    Stat(EntryMeta),
    /// `FSExists`.
    Exists(bool),
    /// `FSListDir` — the child names, sorted by the host.
    ListDir(Vec<String>),
    /// `FSMkdir` / `FSRemove` — the operation succeeded.
    Done,
    /// `StreamRead` — the bytes read.
    Read(Vec<u8>),
    /// `StreamWrite` — the bytes written.
    Write(u64),
    /// A typed refusal. `class` is the error-class prefix the substrate
    /// already emits (`artifact-unavailable`, `already-exists`,
    /// `capability-denied`, `invalid-input`, `backend-failed`, …).
    Failed {
        class: &'static str,
        message: String,
    },
}

/// The host's asynchronous FS backend (ADR-091 §3.3, ADR-092 L1).
///
/// Implementations own their worker threads and their completion
/// channel. The VM thread calls [`AsyncFsHost::submit_open`] at the
/// perform point (a refusal there must not park), then waits on
/// [`AsyncFsHost::wait`] — a signaled wait, never a busy poll — and
/// drains [`AsyncFsHost::poll`].
pub trait AsyncFsHost: Send + Sync {
    /// Submit one open for `owner` (the scheduling instance the request
    /// belongs to). `request` is the VM-minted identity the completion
    /// must carry back. A refusal is synchronous and is reported at the
    /// suspension point: the fiber does NOT park.
    fn submit_open(
        &self,
        owner: u64,
        request: u64,
        path: &str,
        mode: OpenMode,
    ) -> Result<(), EvalError>;

    /// Whether this backend serves the NON-open FS operations (the
    /// path operations and the file stream's read/write). A backend
    /// that does not keeps the SYNCHRONOUS root-handler face for those
    /// operations — the lane declines instead of refusing, so a host
    /// with a partial disk queue never breaks the script face.
    fn supports_fs_ops(&self) -> bool {
        false
    }
    /// Submit one NON-open FS request (the path operations and the
    /// file stream's read/write) for `owner`. Same contract as
    /// [`AsyncFsHost::submit_open`]: a refusal is synchronous and is
    /// reported at the suspension point — the fiber does NOT park.
    fn submit_op(&self, _owner: u64, _request: u64, _op: HostFsOp) -> Result<(), EvalError> {
        Err(EvalError::custom(
            "backend-failed: the disk worker queue does not serve FS operations",
        ))
    }

    /// Take every finished request of `owner`, oldest first.
    fn poll(&self, owner: u64) -> Vec<(u64, HostOpenOutcome)>;

    /// Take every finished NON-open request of `owner`, oldest first.
    fn poll_ops(&self, _owner: u64) -> Vec<(u64, HostFsOpOutcome)> {
        Vec::new()
    }

    /// Whether `owner` still owns unfinished work.
    fn has_pending(&self, owner: u64) -> bool;

    /// Block until a completion for `owner` arrives or `timeout`
    /// elapses. Signaled by the backend's completion, so the timeout is
    /// a deadline bound, not a poll interval.
    fn wait(&self, owner: u64, timeout: std::time::Duration);

    /// Request identities of `owner` whose deadline passed. The VM
    /// thread cancels those waits; a kernel operation already running is
    /// not interruptible, so its late result is disposed instead.
    fn poll_expired(&self, _owner: u64) -> Vec<u64> {
        Vec::new()
    }

    /// Drop every pending request of `owner` that is NOT in `live` — the
    /// VM thread reconciling after a cancellation that never reached the
    /// backend (a scope cancel harvesting a parked fiber). The worker
    /// still publishes the late result; the VM thread disposes it.
    fn reconcile(&self, _owner: u64, _live: &[u64]) {}

    fn set_wake(&self, _wake: Arc<IoWake>) -> bool {
        false
    }
}

/// A scheduler can sleep on one signal when it has work in multiple backends.
#[derive(Default)]
pub struct IoWake {
    generation: parking_lot::Mutex<u64>,
    changed: parking_lot::Condvar,
}

impl IoWake {
    pub fn notify(&self) {
        let mut generation = self.generation.lock();
        *generation = generation.wrapping_add(1);
        self.changed.notify_all();
    }

    pub(crate) fn checkpoint(&self) -> u64 {
        *self.generation.lock()
    }

    pub(crate) fn wait(&self, checkpoint: u64, timeout: std::time::Duration) {
        let mut generation = self.generation.lock();
        if *generation == checkpoint {
            self.changed.wait_for(&mut generation, timeout);
        }
    }
}

/// How a [`NetRequest::TlsUpgrade`] is performed.
///
/// `roots`, `certificate` and `private_key` are PEM bytes. `roots:
/// None` selects the compiled-in Mozilla trust anchors
/// (`webpki-roots`); a `Some` value is the ONLY trust the handshake
/// accepts — there is no insecure switch.
#[derive(Debug)]
pub enum TlsMode {
    /// Verify the peer's chain and host name. The name is a DNS name or
    /// an IP literal, checked exactly as written.
    Client {
        server_name: String,
        roots: Option<Vec<u8>>,
    },
    /// Present `certificate` (a PEM chain) with `private_key` (PEM,
    /// PKCS#8 / PKCS#1 / SEC1).
    Server {
        certificate: Vec<u8>,
        private_key: Vec<u8>,
    },
}

/// TCP requests carry host data only. Authentication of opaque stream
/// handles and reconstruction of language values stay on the VM thread.
#[derive(Debug)]
pub enum NetRequest {
    Connect {
        target: std::net::SocketAddr,
    },
    /// Dial a NAMED endpoint. The host resolves the name once and
    /// checks every resolved candidate against the same endpoint
    /// policy on its own, then dials one granted candidate by its
    /// exact address.
    ConnectHost {
        host: String,
        port: u16,
    },
    Listen {
        bind: std::net::SocketAddr,
    },
    Accept {
        listener: u64,
    },
    Read {
        socket: u64,
        max: usize,
    },
    Write {
        socket: u64,
        bytes: Vec<u8>,
    },
    /// Upgrade an already-authorized TCP socket IN PLACE (ADR-091
    /// `upgrade-tls`). The socket keeps its id; every later read and
    /// write on that id speaks TLS. A refused or cancelled handshake
    /// leaves the id gone — every later operation is `stream-closed`.
    TlsUpgrade {
        socket: u64,
        mode: TlsMode,
    },
    CloseSocket {
        socket: u64,
    },
    CloseListener {
        listener: u64,
    },
}

#[derive(Debug)]
pub enum NetOutcome {
    Connected {
        socket: u64,
        peer: std::net::SocketAddr,
    },
    Listening {
        listener: u64,
        bound: std::net::SocketAddr,
    },
    Accepted {
        socket: u64,
        peer: std::net::SocketAddr,
    },
    /// The same socket id, now TLS.
    Upgraded {
        socket: u64,
        peer: std::net::SocketAddr,
    },
    Read(TcpRead),
    Written(usize),
    Closed,
    Failed(HostFailure),
}

#[derive(Debug)]
pub enum TcpRead {
    Bytes(Vec<u8>),
    Eof,
    Timeout,
}

#[derive(Debug)]
pub struct HostFailure {
    pub class: &'static str,
    pub message: String,
}

/// The launcher's TCP reactor. Request IDs and scheduler owner IDs are
/// minted by the VM. The reactor owns address authority and descriptors.
pub trait AsyncNetHost: Send + Sync {
    fn submit(
        &self,
        owner: u64,
        request: u64,
        operation: NetRequest,
        deadline: std::time::Instant,
    ) -> Result<(), EvalError>;
    fn poll(&self, owner: u64) -> Vec<(u64, NetOutcome)>;
    fn has_pending(&self, owner: u64) -> bool;
    fn wait(&self, owner: u64, timeout: std::time::Duration);
    fn poll_expired(&self, owner: u64) -> Vec<u64>;
    fn reconcile(&self, owner: u64, live: &[u64]);
    fn set_wake(&self, _wake: Arc<IoWake>) -> bool {
        false
    }
    /// Release a descriptor even when the submission queue is full.
    fn close_socket(&self, socket: u64);
    fn close_listener(&self, listener: u64);
}

#[derive(Clone, Copy)]
pub enum TcpHandle {
    Socket(u64),
    Listener(u64),
}

// ── ADR-091 §3.3 / ADR-092 L0: the asynchronous process lane ───────
//
// The same shape as the TCP reactor, for authorized children: the VM
// thread submits under a VM-minted request identity before the perform
// point parks, the host's process thread does the blocking call, and
// the completion comes back as pure data. No Zio value, GC handle or
// continuation crosses threads.

/// One request of the process lane. `Spawn` carries the launcher's
/// config map exactly as the old `host/process-start` face did; the
/// backend owns authorization and the jail discipline.
#[derive(Debug)]
pub enum ProcRequest {
    Spawn { config: serde_json::Value },
    ReadStdout { process: u64, max: usize },
    ReadStderr { process: u64, max: usize },
    WriteStdin { process: u64, bytes: Vec<u8> },
    CloseStdin { process: u64 },
    Wait { process: u64 },
    Kill { process: u64 },
}

/// The grace between a `ProcWait`'s own nil completion and the VM's
/// expiry check. RLIMIT-style deadlines are compared on both sides, so
/// the request is booked this much later than the wait it carries: the
/// backend's `WaitTimedOut` publishes first and becomes nil, instead of
/// racing the VM's expiry into a typed timeout error.
pub const PROC_WAIT_GRACE: std::time::Duration = std::time::Duration::from_millis(50);

#[derive(Debug)]
pub enum ProcRead {
    Bytes(Vec<u8>),
    Eof,
    Timeout,
}

#[derive(Debug)]
pub enum ProcOutcome {
    Spawned {
        process: u64,
        pid: u32,
    },
    Read(ProcRead),
    Written(usize),
    StdinClosed,
    Exited {
        success: bool,
        code: Option<i32>,
        signal: Option<i32>,
        stderr_tail: Vec<u8>,
    },
    Killed {
        success: bool,
        code: Option<i32>,
        signal: Option<i32>,
        stderr_tail: Vec<u8>,
    },
    /// The `process-wait` deadline passed with the child still running:
    /// the language-level wait returns nil, distinct from an exit.
    WaitTimedOut,
    Closed,
    Failed(HostFailure),
}

/// The launcher's process backend. Request and scheduler owner IDs are
/// minted by the VM; the backend owns process authority and reaping.
pub trait AsyncProcHost: Send + Sync {
    fn submit(
        &self,
        owner: u64,
        request: u64,
        operation: ProcRequest,
        deadline: std::time::Instant,
    ) -> Result<(), EvalError>;
    fn poll(&self, owner: u64) -> Vec<(u64, ProcOutcome)>;
    fn has_pending(&self, owner: u64) -> bool;
    fn wait(&self, owner: u64, timeout: std::time::Duration);
    fn poll_expired(&self, owner: u64) -> Vec<u64>;
    fn reconcile(&self, owner: u64, live: &[u64]);
    fn set_wake(&self, _wake: Arc<IoWake>) -> bool {
        false
    }
    /// Kill and reap one process even when its command queue is busy.
    /// Idempotent; an unknown id is a no-op.
    fn close_process(&self, process: u64);
}

/// Standard I/O host using std::io stdout/stdin and the real filesystem.
#[derive(Debug, Default, Clone)]
pub struct StdIoHost;

impl IoHost for StdIoHost {
    fn print(&self, msg: &str) -> Result<(), EvalError> {
        use std::io::Write;
        let mut out = std::io::stdout().lock();
        out.write_all(msg.as_bytes())
            .and_then(|()| out.flush())
            .map_err(|e| EvalError::custom(format!("stdout write error: {e}")))
    }

    fn println(&self, msg: &str) -> Result<(), EvalError> {
        use std::io::Write;
        let mut out = std::io::stdout().lock();
        out.write_all(msg.as_bytes())
            .and_then(|()| out.write_all(b"\n"))
            .and_then(|()| out.flush())
            .map_err(|e| EvalError::custom(format!("stdout write error: {e}")))
    }

    fn read_line(&self) -> Result<String, EvalError> {
        let mut buffer = String::new();
        std::io::stdin()
            .read_line(&mut buffer)
            .map_err(|e| EvalError::custom(format!("stdin read error: {e}")))?;
        Ok(buffer)
    }

    fn read_stdin_bytes(&self, n: usize) -> Result<String, EvalError> {
        use std::io::Read;
        let mut bytes = vec![0u8; n];
        std::io::stdin()
            .read_exact(&mut bytes)
            .map_err(|e| EvalError::custom(format!("stdin exact read of {n} bytes failed: {e}")))?;
        String::from_utf8(bytes)
            .map_err(|e| EvalError::custom(format!("stdin frame is not UTF-8: {e}")))
    }

    fn current_dir(&self) -> Result<String, EvalError> {
        std::env::current_dir()
            .map(|p| p.to_string_lossy().into_owned())
            .map_err(|e| EvalError::custom(format!("cannot get cwd: {e}")))
    }

    fn read_file(&self, path: &str) -> Result<String, EvalError> {
        std::fs::read_to_string(path)
            .map_err(|e| EvalError::custom(format!("cannot read {path}: {e}")))
    }

    fn write_file(&self, path: &str, data: &str) -> Result<(), EvalError> {
        std::fs::write(path, data)
            .map_err(|e| EvalError::custom(format!("cannot write {path}: {e}")))
    }

    fn file_exists(&self, path: &str) -> Result<bool, EvalError> {
        Ok(std::path::Path::new(path).exists())
    }

    fn canonicalize_path(&self, path: &str) -> Result<String, EvalError> {
        std::fs::canonicalize(path)
            .map(|p| p.to_string_lossy().into_owned())
            .map_err(|e| EvalError::custom(format!("cannot canonicalize {path}: {e}")))
    }

    fn is_directory(&self, path: &str) -> Result<bool, EvalError> {
        Ok(std::fs::metadata(path)
            .map_err(|e| EvalError::custom(format!("cannot inspect {path}: {e}")))?
            .is_dir())
    }

    fn read_file_bytes(&self, path: &str) -> Result<Vec<u8>, EvalError> {
        std::fs::read(path).map_err(|e| EvalError::custom(format!("cannot read {path}: {e}")))
    }

    fn write_file_bytes(&self, path: &str, data: &[u8]) -> Result<(), EvalError> {
        std::fs::write(path, data)
            .map_err(|e| EvalError::custom(format!("cannot write {path}: {e}")))
    }
}

/// StdIoHost that records what the program prints instead of forwarding
/// it to the real stdout. The framed runner's envelope carries the output,
/// so a worker consuming frames reads a stream whose every line is a
/// frame — a noisy candidate cannot pollute it, and its output is not
/// lost either.
#[derive(Debug, Default, Clone)]
pub struct CapturingIoHost {
    output: Arc<Mutex<String>>,
}

impl CapturingIoHost {
    pub fn new() -> Self {
        Self::default()
    }

    /// Everything the program printed so far, in print order.
    pub fn text(&self) -> String {
        self.output.lock().clone()
    }
}

impl IoHost for CapturingIoHost {
    fn print(&self, msg: &str) -> Result<(), EvalError> {
        self.output.lock().push_str(msg);
        Ok(())
    }

    fn println(&self, msg: &str) -> Result<(), EvalError> {
        let mut output = self.output.lock();
        output.push_str(msg);
        output.push('\n');
        Ok(())
    }

    fn read_line(&self) -> Result<String, EvalError> {
        StdIoHost.read_line()
    }

    fn current_dir(&self) -> Result<String, EvalError> {
        StdIoHost.current_dir()
    }

    fn read_file(&self, path: &str) -> Result<String, EvalError> {
        StdIoHost.read_file(path)
    }

    fn write_file(&self, path: &str, data: &str) -> Result<(), EvalError> {
        StdIoHost.write_file(path, data)
    }

    fn file_exists(&self, path: &str) -> Result<bool, EvalError> {
        StdIoHost.file_exists(path)
    }

    fn canonicalize_path(&self, path: &str) -> Result<String, EvalError> {
        StdIoHost.canonicalize_path(path)
    }

    fn is_directory(&self, path: &str) -> Result<bool, EvalError> {
        StdIoHost.is_directory(path)
    }

    fn read_file_bytes(&self, path: &str) -> Result<Vec<u8>, EvalError> {
        StdIoHost.read_file_bytes(path)
    }

    fn write_file_bytes(&self, path: &str, data: &[u8]) -> Result<(), EvalError> {
        StdIoHost.write_file_bytes(path, data)
    }
}

/// The session substrate's file table: bytes plus the workspace quota
/// state (ADR-046 会话工作区: 可写、限额). The quota and the running
/// total live inside the shared table so every fork of the host — and
/// therefore every run of the session — accounts against the same budget.
#[derive(Debug, Default, Clone)]
struct FileTable {
    entries: HashMap<String, Vec<u8>>,
    /// Explicit virtual directories (ADR-091 FS face). Implicit
    /// directories — any path that prefixes a stored file — also
    /// answer as directories; this set only adds ones an explicit
    /// `make_dir` created.
    dirs: HashSet<String>,
    /// Total-bytes ceiling across the table. `None` = unbounded (the
    /// historical sandbox behavior).
    quota: Option<u64>,
    /// Total bytes currently stored.
    used: u64,
}

impl FileTable {
    /// Charge `incoming` bytes for `path`, accounting for a replacement.
    /// Typed [`EvalError::QuotaExceeded`] on breach; the table is left
    /// untouched on refusal.
    fn checked_insert(&mut self, path: &str, data: Vec<u8>) -> Result<(), EvalError> {
        if self.dirs.contains(path) {
            return Err(EvalError::custom(format!(
                "invalid-input: {path} is a directory"
            )));
        }
        let Some(quota) = self.quota else {
            self.used += data.len() as u64;
            self.entries.insert(path.to_string(), data);
            return Ok(());
        };
        let replaced = self
            .entries
            .get(path)
            .map(|old| old.len() as u64)
            .unwrap_or(0);
        let after = self.used - replaced + data.len() as u64;
        if after > quota {
            return Err(EvalError::quota_exceeded(self.used, quota));
        }
        self.used = after;
        self.entries.insert(path.to_string(), data);
        Ok(())
    }

    /// `true` when `path` names a directory: an explicit `make_dir`
    /// entry, the virtual root, or an implicit directory (some stored
    /// file lives underneath it).
    fn is_dir(&self, path: &str) -> bool {
        if path == "/" {
            return true;
        }
        if self.dirs.contains(path) {
            return true;
        }
        let prefix = format!("{path}/");
        self.entries.keys().any(|k| k.starts_with(&prefix))
            || self.dirs.iter().any(|d| d.starts_with(&prefix))
    }

    fn exists(&self, path: &str) -> bool {
        self.entries.contains_key(path) || self.is_dir(path)
    }

    /// Direct child names of `path`, sorted. A stored file several
    /// levels below still contributes its first segment below `path`.
    fn children(&self, path: &str) -> Vec<String> {
        let prefix = if path == "/" {
            String::from("/")
        } else {
            format!("{path}/")
        };
        let mut names: HashSet<String> = HashSet::new();
        for key in self.entries.keys().chain(self.dirs.iter()) {
            let Some(rest) = key.strip_prefix(&prefix) else {
                continue;
            };
            if rest.is_empty() {
                continue;
            }
            let name = rest.split('/').next().unwrap_or(rest);
            if !name.is_empty() {
                names.insert(name.to_string());
            }
        }
        let mut sorted: Vec<String> = names.into_iter().collect();
        sorted.sort();
        sorted
    }

    /// Remove a file or a directory (ADR-091 `FSRemove`). Returns
    /// `false` when nothing by that name exists. A non-empty directory
    /// without `recursive` is a typed refusal and touches nothing.
    fn remove_entry(&mut self, path: &str, recursive: bool) -> Result<bool, EvalError> {
        if let Some(bytes) = self.entries.remove(path) {
            self.used = self.used.saturating_sub(bytes.len() as u64);
            return Ok(true);
        }
        if !self.is_dir(path) {
            return Ok(false);
        }
        let prefix = if path == "/" {
            String::from("/")
        } else {
            format!("{path}/")
        };
        let files: Vec<String> = self
            .entries
            .keys()
            .filter(|k| k.starts_with(&prefix))
            .cloned()
            .collect();
        if !files.is_empty() && !recursive {
            return Err(EvalError::custom(format!(
                "invalid-input: {path} is not empty; pass recursive to remove it"
            )));
        }
        for key in &files {
            if let Some(bytes) = self.entries.remove(key) {
                self.used = self.used.saturating_sub(bytes.len() as u64);
            }
        }
        if path != "/" {
            self.dirs.remove(path);
        }
        self.dirs.retain(|d| !d.starts_with(&prefix));
        Ok(true)
    }

    /// Rename a file or a directory within the table (ADR-091
    /// `FSRename`, virtual face). One locked critical section, so the
    /// move is the single commit point; quota totals are unchanged
    /// because the bytes only change address.
    fn rename_entry(&mut self, from: &str, to: &str) -> Result<(), EvalError> {
        if self.is_dir(to) {
            return Err(EvalError::custom(format!(
                "invalid-input: {to} is a directory"
            )));
        }
        if let Some(bytes) = self.entries.remove(from) {
            self.entries.insert(to.to_string(), bytes);
            return Ok(());
        }
        let inner = format!("{from}/");
        if to == from || to.starts_with(&inner) {
            return Err(EvalError::custom(
                "invalid-input: rename target lies inside the source directory",
            ));
        }
        let files: Vec<String> = self
            .entries
            .keys()
            .filter(|k| k.starts_with(&inner))
            .cloned()
            .collect();
        for key in files {
            if let Some(bytes) = self.entries.remove(&key) {
                self.entries
                    .insert(format!("{to}{}", &key[from.len()..]), bytes);
            }
        }
        let subdirs: Vec<String> = self
            .dirs
            .iter()
            .filter(|d| d.starts_with(&inner))
            .cloned()
            .collect();
        for dir in subdirs {
            self.dirs.remove(&dir);
            self.dirs.insert(format!("{to}{}", &dir[from.len()..]));
        }
        self.dirs.remove(from);
        self.dirs.insert(to.to_string());
        Ok(())
    }
}

/// In-memory buffered I/O host for unit tests, REPL testing, and sandboxed
/// execution. Files live in a virtual in-memory filesystem — no real
/// filesystem access. The table stores bytes (ADR-046 字节文件); the text
/// methods are UTF-8 wrappers over it, so a byte file read through
/// `read_file` is a typed [`EvalError::EncodingError`], never a lossy
/// replacement.
#[derive(Debug, Default, Clone)]
pub struct BufferIoHost {
    output: Arc<Mutex<String>>,
    input: Arc<Mutex<Vec<String>>>,
    files: Arc<Mutex<FileTable>>,
}

impl BufferIoHost {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_input(input_lines: Vec<String>) -> Self {
        BufferIoHost {
            output: Arc::new(Mutex::new(String::new())),
            input: Arc::new(Mutex::new(input_lines)),
            files: Arc::new(Mutex::new(FileTable::default())),
        }
    }

    /// Pre-populate the virtual filesystem (path → content).
    pub fn with_files(files: Vec<(String, String)>) -> Self {
        let mut table = FileTable::default();
        for (path, content) in files {
            table.entries.insert(path, content.into_bytes());
        }
        table.used = table.entries.values().map(|bytes| bytes.len() as u64).sum();
        BufferIoHost {
            output: Arc::new(Mutex::new(String::new())),
            input: Arc::new(Mutex::new(Vec::new())),
            files: Arc::new(Mutex::new(table)),
        }
    }

    /// An empty workspace with a total-bytes quota (ADR-046 会话工作区:
    /// 可写、限额). Every write — text or bytes, on this host or any fork
    /// sharing its table — accounts against the same ceiling; a breach is
    /// the typed [`EvalError::QuotaExceeded`], and the refused write
    /// leaves the table untouched.
    pub fn with_quota(max_bytes: u64) -> Self {
        BufferIoHost {
            output: Arc::new(Mutex::new(String::new())),
            input: Arc::new(Mutex::new(Vec::new())),
            files: Arc::new(Mutex::new(FileTable {
                quota: Some(max_bytes),
                ..FileTable::default()
            })),
        }
    }

    /// The configured byte quota, if any.
    pub fn quota(&self) -> Option<u64> {
        self.files.lock().quota
    }

    /// A fork that keeps this host's virtual filesystem but starts from
    /// clean output and input buffers. The harness uses this to make the
    /// file map a session-level substrate while every run of the session
    /// still begins with empty stdout capture and an empty stdin queue —
    /// files persist across runs, streams never do. The quota state rides
    /// in the shared table, so forks of one workspace are one budget.
    pub fn fork_with_shared_files(&self) -> Self {
        BufferIoHost {
            output: Arc::new(Mutex::new(String::new())),
            input: Arc::new(Mutex::new(Vec::new())),
            files: Arc::clone(&self.files),
        }
    }

    pub fn get_output(&self) -> String {
        self.output.lock().clone()
    }

    pub fn clear_output(&self) {
        self.output.lock().clear();
    }

    pub fn push_input(&self, line: impl Into<String>) {
        self.input.lock().push(line.into());
    }
}

impl IoHost for BufferIoHost {
    fn print(&self, msg: &str) -> Result<(), EvalError> {
        self.output.lock().push_str(msg);
        Ok(())
    }

    fn println(&self, msg: &str) -> Result<(), EvalError> {
        let mut out = self.output.lock();
        out.push_str(msg);
        out.push('\n');
        Ok(())
    }

    fn read_line(&self) -> Result<String, EvalError> {
        let mut in_queue = self.input.lock();
        if in_queue.is_empty() {
            Err(EvalError::custom("BufferIoHost: end of input stream"))
        } else {
            Ok(in_queue.remove(0))
        }
    }

    fn current_dir(&self) -> Result<String, EvalError> {
        Err(EvalError::custom(
            "BufferIoHost: sandboxed, no working directory",
        ))
    }

    fn read_file(&self, path: &str) -> Result<String, EvalError> {
        let bytes = self.read_file_bytes(path)?;
        String::from_utf8(bytes).map_err(|_| EvalError::encoding_error(path))
    }

    fn write_file(&self, path: &str, data: &str) -> Result<(), EvalError> {
        self.write_file_bytes(path, data.as_bytes())
    }

    fn file_exists(&self, path: &str) -> Result<bool, EvalError> {
        Ok(self.files.lock().entries.contains_key(path))
    }

    fn read_file_bytes(&self, path: &str) -> Result<Vec<u8>, EvalError> {
        self.files
            .lock()
            .entries
            .get(path)
            .cloned()
            .ok_or_else(|| EvalError::custom(format!("cannot read {path}: no such file")))
    }

    fn write_file_bytes(&self, path: &str, data: &[u8]) -> Result<(), EvalError> {
        self.files.lock().checked_insert(path, data.to_vec())
    }

    fn canonicalize_path(&self, path: &str) -> Result<String, EvalError> {
        if !path.starts_with('/') {
            return Err(EvalError::custom("virtual paths must be absolute"));
        }
        let mut components = Vec::new();
        for part in path.split('/') {
            match part {
                "" | "." => {}
                ".." => {
                    if components.pop().is_none() {
                        return Err(EvalError::custom("virtual path escapes root"));
                    }
                }
                part => components.push(part),
            }
        }
        if components.is_empty() {
            Ok("/".into())
        } else {
            Ok(format!("/{}", components.join("/")))
        }
    }

    fn is_directory(&self, path: &str) -> Result<bool, EvalError> {
        self.canonicalize_path(path)?;
        Ok(!self.files.lock().entries.contains_key(path))
    }

    // ── ADR-091 FS face over the virtual table ────────────────────────
    //
    // The FS face addresses canonical absolute virtual paths (the same
    // rule `canonicalize_path` froze); the legacy relative-key file
    // face above is untouched.

    fn open_file(&self, path: &str, mode: OpenMode) -> Result<Arc<dyn HostStream>, EvalError> {
        let mut table = self.files.lock();
        if table.dirs.contains(path) {
            return Err(EvalError::custom(format!(
                "invalid-input: {path} is a directory"
            )));
        }
        match mode {
            OpenMode::Read => {
                let bytes = table
                    .entries
                    .get(path)
                    .cloned()
                    .ok_or_else(|| fs_unavailable("open", path))?;
                Ok(Arc::new(BufferStream {
                    files: Arc::clone(&self.files),
                    key: path.to_string(),
                    state: Mutex::new(BufferStreamState {
                        bytes,
                        pos: 0,
                        writable: false,
                        closed: false,
                    }),
                }))
            }
            OpenMode::Write => {
                // Truncate is part of opening, not of the first write:
                // the single locked insert is the commit point and a
                // quota breach leaves the previous bytes untouched.
                table.checked_insert(path, Vec::new())?;
                Ok(Arc::new(BufferStream {
                    files: Arc::clone(&self.files),
                    key: path.to_string(),
                    state: Mutex::new(BufferStreamState {
                        bytes: Vec::new(),
                        pos: 0,
                        writable: true,
                        closed: false,
                    }),
                }))
            }
            OpenMode::Append | OpenMode::ReadWrite => {
                let bytes = table.entries.get(path).cloned().unwrap_or_default();
                let pos = if mode == OpenMode::Append {
                    bytes.len() as u64
                } else {
                    0
                };
                Ok(Arc::new(BufferStream {
                    files: Arc::clone(&self.files),
                    key: path.to_string(),
                    state: Mutex::new(BufferStreamState {
                        bytes,
                        pos,
                        writable: true,
                        closed: false,
                    }),
                }))
            }
            OpenMode::CreateNew => {
                if table.entries.contains_key(path) {
                    return Err(EvalError::custom(format!("already-exists: open: {path}")));
                }
                table.checked_insert(path, Vec::new())?;
                Ok(Arc::new(BufferStream {
                    files: Arc::clone(&self.files),
                    key: path.to_string(),
                    state: Mutex::new(BufferStreamState {
                        bytes: Vec::new(),
                        pos: 0,
                        writable: true,
                        closed: false,
                    }),
                }))
            }
        }
    }

    fn stat_path(&self, path: &str) -> Result<EntryMeta, EvalError> {
        let table = self.files.lock();
        if let Some(bytes) = table.entries.get(path) {
            return Ok(EntryMeta {
                kind: EntryKind::File,
                size: bytes.len() as u64,
                readonly: false,
                modified_ms: None,
            });
        }
        if table.is_dir(path) {
            return Ok(EntryMeta {
                kind: EntryKind::Directory,
                size: 0,
                readonly: false,
                modified_ms: None,
            });
        }
        Err(fs_unavailable("stat", path))
    }

    fn list_dir(&self, path: &str) -> Result<Vec<String>, EvalError> {
        let table = self.files.lock();
        if table.entries.contains_key(path) {
            return Err(EvalError::custom(format!(
                "invalid-input: {path} is not a directory"
            )));
        }
        if !table.is_dir(path) {
            return Err(fs_unavailable("list", path));
        }
        Ok(table.children(path))
    }

    fn make_dir(&self, path: &str, recursive: bool) -> Result<(), EvalError> {
        let mut table = self.files.lock();
        if table.entries.contains_key(path) {
            return Err(EvalError::custom(format!(
                "invalid-input: {path} already exists and is not a directory"
            )));
        }
        if table.dirs.contains(path) {
            return Ok(());
        }
        if recursive {
            let mut ancestor = String::new();
            for segment in path.split('/').filter(|s| !s.is_empty()) {
                ancestor.push('/');
                ancestor.push_str(segment);
                if table.entries.contains_key(&ancestor) {
                    return Err(EvalError::custom(format!(
                        "invalid-input: {ancestor} already exists and is not a directory"
                    )));
                }
                table.dirs.insert(ancestor.clone());
            }
            return Ok(());
        }
        let parent = match path.rfind('/') {
            Some(0) => "/",
            Some(i) => &path[..i],
            None => {
                return Err(EvalError::custom(
                    "invalid-input: virtual directories are absolute paths",
                ));
            }
        };
        if !table.is_dir(parent) {
            return Err(fs_unavailable("mkdir (missing parent)", path));
        }
        table.dirs.insert(path.to_string());
        Ok(())
    }

    fn remove_path(&self, path: &str, recursive: bool) -> Result<(), EvalError> {
        let mut table = self.files.lock();
        if !table.remove_entry(path, recursive)? {
            return Err(fs_unavailable("remove", path));
        }
        Ok(())
    }

    fn rename_path(&self, from: &str, to: &str) -> Result<(), EvalError> {
        let mut table = self.files.lock();
        // Both ends before any mutation: the source must exist and the
        // target's parent directory must be there to receive it.
        if !table.exists(from) {
            return Err(fs_unavailable("rename source", from));
        }
        let parent = match to.rfind('/') {
            Some(0) => "/",
            Some(i) => &to[..i],
            None => {
                return Err(EvalError::custom(
                    "invalid-input: rename target must be an absolute path",
                ));
            }
        };
        if !table.is_dir(parent) {
            return Err(fs_unavailable("rename target parent", to));
        }
        table.rename_entry(from, to)
    }

    fn write_file_bytes_atomic(&self, path: &str, data: &[u8]) -> Result<(), EvalError> {
        // The in-memory commit point is the single locked
        // `checked_insert`: either the whole new content replaces the
        // old or the table — and the original bytes — are untouched
        // (quota breach included).
        self.write_file_bytes(path, data)
    }
}

// ── ADR-091 Effect-First IO substrate: stream handles and FS ops ────
//
// The root-level `HostIOHandler` (ADR-091 §3) binds three things: the
// host-injected [`IoHost`], the granted authorization roots, and the
// session `CapabilitySet`. This section is the substrate that handler
// stands on: an open-file stream handle, the stat/list/mkdir/remove/
// rename face, and the atomic commit-point write. It is Rust-only
// scaffolding — nothing here registers a user-visible entry point, so
// no path reaches the language that bypasses the effect port.
//
// Error classes (the effect layer maps them onto the ADR-091
// structured `IOError` family):
//
// - `capability-denied: …` — outside the granted roots, or a face the
//   binding refuses; `FSPermissionDenied` / `CapabilityDenied`.
// - `artifact-unavailable: …` — the path does not exist; `FSNotFound`.
// - `already-exists: …` — `FSAlreadyExists`.
// - `invalid-input: …` — wrong shape (not a directory, renaming a
//   root, …).
// - `stream-closed: …` — use of a closed stream handle.
// - `backend-failed: …` — the OS refused for another reason.

pub(crate) fn fs_unavailable(what: &str, path: &str) -> EvalError {
    EvalError::custom(format!("artifact-unavailable: {what}: {path}"))
}

pub(crate) fn fs_invalid(detail: impl std::fmt::Display) -> EvalError {
    EvalError::custom(format!("invalid-input: {detail}"))
}

pub(crate) fn stream_closed(path: &str) -> EvalError {
    EvalError::custom(format!("stream-closed: {path}"))
}

/// ADR-091 `FSOpen` mode set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenMode {
    /// Existing file, read-only.
    Read,
    /// Create or truncate, write-only.
    Write,
    /// Create or open positioned at the end, write-only.
    Append,
    /// Create or open without truncating; reads and writes.
    ReadWrite,
    /// Fail unless the file does not exist yet.
    CreateNew,
}

impl OpenMode {
    /// The capability face of this mode: `(reads, writes)`.
    pub(crate) fn reads_writes(self) -> (bool, bool) {
        match self {
            OpenMode::Read => (true, false),
            OpenMode::Write | OpenMode::Append | OpenMode::CreateNew => (false, true),
            OpenMode::ReadWrite => (true, true),
        }
    }
}

/// Whence for a stream reposition (ADR-091 `StreamSeek`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamPos {
    Start(u64),
    Current(i64),
    End(i64),
}

/// Directory-entry kinds behind `FSStat`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Directory,
    Other,
}

/// Metadata behind `FSStat` (ADR-091: `:kind` `:size` `:readonly`
/// `:mtime-ms`).
#[derive(Clone, Copy, Debug)]
pub struct EntryMeta {
    pub kind: EntryKind,
    pub size: u64,
    pub readonly: bool,
    pub modified_ms: Option<i64>,
}

/// One open host file handle — the substrate under ADR-091
/// `FileStream`.
///
/// Handles are shared, not owned: `open_file` hands out an
/// `Arc<dyn HostStream>` so a resumed continuation still addresses the
/// same open object. `close` is idempotent and exact; afterwards every
/// other operation is a typed `stream-closed` refusal. Dropping the
/// last reference reclaims the underlying descriptor even without a
/// language-level close.
pub trait HostStream: Send + Sync {
    /// Read up to `max_bytes` from the current position. An empty
    /// vector is EOF, never an error (ADR-091 `StreamRead`).
    fn read(&self, max_bytes: usize) -> Result<Vec<u8>, EvalError>;
    /// Write all bytes at the current position; returns the count
    /// (ADR-091 `StreamWrite`).
    fn write(&self, bytes: &[u8]) -> Result<u64, EvalError>;
    /// ADR-091 `StreamFlush`.
    fn flush(&self) -> Result<(), EvalError>;
    /// Read under a caller deadline where the stream has one (the TCP
    /// reactor); every other stream ignores it (ADR-091 `StreamRead`).
    fn read_within(
        &self,
        max_bytes: usize,
        _timeout: Option<std::time::Duration>,
    ) -> Result<Vec<u8>, EvalError> {
        self.read(max_bytes)
    }
    /// Write under a caller deadline where the stream has one (the TCP
    /// reactor); every other stream ignores it (ADR-091 `StreamWrite`).
    fn write_within(
        &self,
        bytes: &[u8],
        _timeout: Option<std::time::Duration>,
    ) -> Result<u64, EvalError> {
        self.write(bytes)
    }
    /// Reposition; returns the new absolute offset (ADR-091
    /// `StreamSeek`).
    fn seek(&self, pos: StreamPos) -> Result<u64, EvalError>;
    /// Close exactly once; idempotent (ADR-091 `StreamClose`).
    fn close(&self) -> Result<(), EvalError>;
    fn is_closed(&self) -> bool;
    /// The reactor token of a TCP resource already authorized by this stream.
    fn tcp_handle(&self) -> Option<(TcpHandle, &Arc<dyn AsyncNetHost>)> {
        None
    }
}

// ── BufferStream: the FS face of the in-memory table ────────────────

struct BufferStreamState {
    bytes: Vec<u8>,
    pos: u64,
    writable: bool,
    closed: bool,
}

/// A handle over the virtual file table. Reads address the snapshot
/// taken at open; writes buffer locally and commit the whole content
/// on `flush`/`close` (and on drop, best effort) — the commit is the
/// table's single locked `checked_insert`, so a quota breach leaves
/// the previous bytes untouched.
struct BufferStream {
    files: Arc<Mutex<FileTable>>,
    key: String,
    state: Mutex<BufferStreamState>,
}

impl BufferStream {
    fn commit(&self, state: &BufferStreamState) -> Result<(), EvalError> {
        self.files
            .lock()
            .checked_insert(&self.key, state.bytes.clone())
    }
}

impl Drop for BufferStream {
    fn drop(&mut self) {
        let state = self.state.get_mut();
        if state.writable && !state.closed {
            let _ = self
                .files
                .lock()
                .checked_insert(&self.key, state.bytes.clone());
        }
    }
}

impl HostStream for BufferStream {
    fn read(&self, max_bytes: usize) -> Result<Vec<u8>, EvalError> {
        let mut state = self.state.lock();
        if state.closed {
            return Err(stream_closed(&self.key));
        }
        // ADR-091 StreamRead: reads consume from the current position —
        // the cursor advances by the bytes returned, exactly like the
        // OS-file stream's descriptor cursor (a read past the end is
        // EOF: an empty chunk, never an error, and advances nothing).
        let start = (state.pos as usize).min(state.bytes.len());
        let end = start.saturating_add(max_bytes).min(state.bytes.len());
        state.pos = end as u64;
        Ok(state.bytes[start..end].to_vec())
    }

    fn write(&self, bytes: &[u8]) -> Result<u64, EvalError> {
        let mut state = self.state.lock();
        if state.closed {
            return Err(stream_closed(&self.key));
        }
        if !state.writable {
            return Err(EvalError::custom(format!(
                "invalid-input: {} opened for reading is not writable",
                self.key
            )));
        }
        let pos = (state.pos as usize).min(state.bytes.len());
        let needed = pos + bytes.len();
        if state.bytes.len() < needed {
            state.bytes.resize(needed, 0);
        }
        state.bytes[pos..needed].copy_from_slice(bytes);
        state.pos = needed as u64;
        Ok(bytes.len() as u64)
    }

    fn flush(&self) -> Result<(), EvalError> {
        let state = self.state.lock();
        if state.closed {
            return Err(stream_closed(&self.key));
        }
        if state.writable {
            self.commit(&state)?;
        }
        Ok(())
    }

    fn seek(&self, pos: StreamPos) -> Result<u64, EvalError> {
        let mut state = self.state.lock();
        if state.closed {
            return Err(stream_closed(&self.key));
        }
        let len = state.bytes.len() as i64;
        let target = match pos {
            StreamPos::Start(offset) => offset as i64,
            StreamPos::Current(delta) => state.pos as i64 + delta,
            StreamPos::End(delta) => len + delta,
        };
        if target < 0 {
            return Err(EvalError::custom(format!(
                "invalid-input: seek before the start of {}",
                self.key
            )));
        }
        state.pos = target as u64;
        Ok(state.pos)
    }

    fn close(&self) -> Result<(), EvalError> {
        let mut state = self.state.lock();
        if state.closed {
            return Ok(());
        }
        let result = if state.writable {
            self.commit(&state)
        } else {
            Ok(())
        };
        state.closed = true;
        result
    }

    fn is_closed(&self) -> bool {
        self.state.lock().closed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_buffer_io_host() {
        let io = BufferIoHost::with_input(vec!["hello\n".to_string()]);
        io.print("Foo ").unwrap();
        io.println("Bar").unwrap();

        assert_eq!(io.get_output(), "Foo Bar\n");
        assert_eq!(io.read_line().unwrap(), "hello\n");
        assert!(io.read_line().is_err());
    }

    #[test]
    fn test_buffer_io_host_virtual_files() {
        let io = BufferIoHost::new();
        assert!(!io.file_exists("v.zio").unwrap());
        io.write_file("v.zio", "(def x 1)").unwrap();
        assert!(io.file_exists("v.zio").unwrap());
        assert_eq!(io.read_file("v.zio").unwrap(), "(def x 1)");
        assert!(io.current_dir().is_err(), "sandboxed host has no cwd");
    }
}

#[test]
fn virtual_paths_are_canonicalized_independently_of_host_os() {
    let io = BufferIoHost::new();
    assert_eq!(
        io.canonicalize_path("/zio/apps/demo/../site/./index.zio")
            .unwrap(),
        "/zio/apps/site/index.zio"
    );
    assert_eq!(io.canonicalize_path("/").unwrap(), "/");
    assert!(io.canonicalize_path("zio/apps").is_err());
    assert!(io.canonicalize_path("/../escape").is_err());
}

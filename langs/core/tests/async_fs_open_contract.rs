//! ADR-091 §3.3: the REAL asynchronous `FSOpen` path end to end.
//!
//! A scheduler fiber performs `FSOpen` through the root handler's op
//! classes; the perform point submits to a host backend under a
//! VM-minted request identity and parks the fiber; the VM thread alone
//! decides every outcome — deliver the minted `FileStream`, refuse typed
//! at the suspension point, or dispose a result whose wait is gone —
//! while the other fibers of the same VM keep running.
//!
//! The backend here is a scripted fake: it hands the driver REAL streams
//! over a REAL temp-dir file, but its completion timing is under the
//! test's control, so cancellation, deadlines and late successes are
//! deterministic instead of timing races.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use zio_core::bootstrap::{ModuleRoots, language_context_with_io};
use zio_core::bytecode::run_source;
use zio_core::error::EvalError;
use zio_core::io::{
    AsyncFsHost, EntryKind, EntryMeta, HostFsOp, HostFsOpOutcome, HostOpenOutcome, HostStream,
    IoHost, OpenMode, StreamPos,
};
use zio_core::value::{NativeFn, Value};

/// The shipped `std.io` library — the same file the CLI battery resolves
/// through `--lib-dir libs`.
const ZIO_IO_SOURCE: &str = include_str!("../../../libs/std/src/io.zio");

// ── the real-file face the backend opens through ────────────────────

/// A minimal real-filesystem host: root-relative paths, one open per
/// call, exact bytes. The authority boundary is the launcher's contract
/// (contribs/native/host); this file proves the scheduling seam.
struct TestFsHost {
    root: std::path::PathBuf,
    transcript: Mutex<Vec<String>>,
}

impl TestFsHost {
    fn resolve(&self, path: &str) -> std::path::PathBuf {
        // The module loader spells absolute paths (root-prefixed); the
        // script's own opens are relative to the granted root.
        let candidate = std::path::Path::new(path);
        if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            self.root.join(path)
        }
    }
    fn say(&self, line: String) {
        self.transcript.lock().expect("transcript").push(line);
    }
    fn transcript(&self) -> Vec<String> {
        self.transcript.lock().expect("transcript").clone()
    }
}

impl IoHost for TestFsHost {
    fn print(&self, msg: &str) -> Result<(), EvalError> {
        for line in msg.split('\n').filter(|line| !line.is_empty()) {
            self.say(line.to_string());
        }
        Ok(())
    }
    fn println(&self, msg: &str) -> Result<(), EvalError> {
        self.say(msg.to_string());
        Ok(())
    }
    fn read_line(&self) -> Result<String, EvalError> {
        Err(EvalError::custom("no stdin in this test"))
    }
    fn current_dir(&self) -> Result<String, EvalError> {
        Ok(self.root.to_string_lossy().into_owned())
    }
    fn read_file(&self, path: &str) -> Result<String, EvalError> {
        std::fs::read_to_string(self.resolve(path))
            .map_err(|e| EvalError::custom(format!("artifact-unavailable: {path}: {e}")))
    }
    fn write_file(&self, path: &str, data: &str) -> Result<(), EvalError> {
        std::fs::write(self.resolve(path), data)
            .map_err(|e| EvalError::custom(format!("backend-failed: {path}: {e}")))
    }
    fn file_exists(&self, path: &str) -> Result<bool, EvalError> {
        Ok(self.resolve(path).exists())
    }
    fn is_directory(&self, path: &str) -> Result<bool, EvalError> {
        Ok(self.resolve(path).is_dir())
    }
    fn canonicalize_path(&self, path: &str) -> Result<String, EvalError> {
        std::fs::canonicalize(self.resolve(path))
            .map(|p| p.to_string_lossy().into_owned())
            .map_err(|e| EvalError::custom(format!("artifact-unavailable: {path}: {e}")))
    }
    fn list_dir(&self, path: &str) -> Result<Vec<String>, EvalError> {
        let mut names: Vec<String> = std::fs::read_dir(self.resolve(path))
            .map_err(|e| EvalError::custom(format!("artifact-unavailable: {path}: {e}")))?
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        Ok(names)
    }
    fn rename_path(&self, from: &str, to: &str) -> Result<(), EvalError> {
        let from_path = self.resolve(from);
        let to_path = self.resolve(to);
        if !from_path.exists() {
            return Err(EvalError::custom(format!(
                "artifact-unavailable: rename: {from}"
            )));
        }
        std::fs::rename(&from_path, &to_path)
            .map_err(|e| EvalError::custom(format!("backend-failed: rename {from}: {e}")))
    }
    fn stat_path(&self, path: &str) -> Result<EntryMeta, EvalError> {
        let full = self.resolve(path);
        let meta = std::fs::symlink_metadata(&full)
            .map_err(|e| EvalError::custom(format!("artifact-unavailable: stat {path}: {e}")))?;
        let kind = if meta.is_dir() {
            EntryKind::Directory
        } else if meta.is_file() {
            EntryKind::File
        } else {
            EntryKind::Other
        };
        let modified_ms = meta
            .modified()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|duration| duration.as_millis() as i64);
        Ok(EntryMeta {
            kind,
            size: meta.len(),
            readonly: meta.permissions().readonly(),
            modified_ms,
        })
    }
    fn make_dir(&self, path: &str, recursive: bool) -> Result<(), EvalError> {
        let full = self.resolve(path);
        let result = if recursive {
            std::fs::create_dir_all(&full)
        } else {
            std::fs::create_dir(&full)
        };
        result.map_err(|e| EvalError::custom(format!("backend-failed: mkdir {path}: {e}")))
    }
    fn remove_path(&self, path: &str, recursive: bool) -> Result<(), EvalError> {
        let full = self.resolve(path);
        let result = if full.is_dir() {
            if recursive {
                std::fs::remove_dir_all(&full)
            } else {
                std::fs::remove_dir(&full)
            }
        } else {
            std::fs::remove_file(&full)
        };
        result.map_err(|e| EvalError::custom(format!("artifact-unavailable: remove {path}: {e}")))
    }
    fn open_file(&self, path: &str, mode: OpenMode) -> Result<Arc<dyn HostStream>, EvalError> {
        use std::fs::OpenOptions;
        let full = self.resolve(path);
        let file = match mode {
            OpenMode::Read => std::fs::File::open(&full),
            OpenMode::Write => std::fs::File::create(&full),
            OpenMode::Append => OpenOptions::new().create(true).append(true).open(&full),
            OpenMode::ReadWrite => OpenOptions::new()
                .create(true)
                .truncate(false)
                .read(true)
                .write(true)
                .open(&full),
            OpenMode::CreateNew => OpenOptions::new().create_new(true).write(true).open(&full),
        }
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                EvalError::custom(format!("artifact-unavailable: open: {path}"))
            } else if e.kind() == std::io::ErrorKind::AlreadyExists {
                EvalError::custom(format!("already-exists: open: {path}"))
            } else {
                EvalError::custom(format!("backend-failed: open {path}: {e}"))
            }
        })?;
        Ok(Arc::new(OsStream {
            file: Mutex::new(Some(file)),
            path: path.to_string(),
        }))
    }
}

/// A `HostStream` over one real descriptor, with the exact-once close
/// the substrate requires.
struct OsStream {
    file: Mutex<Option<std::fs::File>>,
    path: String,
}

impl HostStream for OsStream {
    fn read(&self, max_bytes: usize) -> Result<Vec<u8>, EvalError> {
        use std::io::Read;
        let mut guard = self.file.lock().expect("open file");
        let Some(file) = guard.as_mut() else {
            return Err(EvalError::custom(format!("stream-closed: {}", self.path)));
        };
        let mut buffer = vec![0u8; max_bytes];
        let read = file
            .read(&mut buffer)
            .map_err(|e| EvalError::custom(format!("backend-failed: read {}: {e}", self.path)))?;
        buffer.truncate(read);
        Ok(buffer)
    }

    fn write(&self, bytes: &[u8]) -> Result<u64, EvalError> {
        use std::io::Write;
        let mut guard = self.file.lock().expect("open file");
        let Some(file) = guard.as_mut() else {
            return Err(EvalError::custom(format!("stream-closed: {}", self.path)));
        };
        file.write_all(bytes)
            .map(|_| bytes.len() as u64)
            .map_err(|e| EvalError::custom(format!("backend-failed: write {}: {e}", self.path)))
    }

    fn flush(&self) -> Result<(), EvalError> {
        let mut guard = self.file.lock().expect("open file");
        if let Some(file) = guard.as_mut() {
            use std::io::Write;
            file.flush().map_err(|e| {
                EvalError::custom(format!("backend-failed: flush {}: {e}", self.path))
            })?;
        }
        Ok(())
    }

    fn seek(&self, pos: StreamPos) -> Result<u64, EvalError> {
        use std::io::{Seek, SeekFrom};
        let mut guard = self.file.lock().expect("open file");
        let Some(file) = guard.as_mut() else {
            return Err(EvalError::custom(format!("stream-closed: {}", self.path)));
        };
        let from = match pos {
            StreamPos::Start(n) => SeekFrom::Start(n),
            StreamPos::Current(n) => SeekFrom::Current(n),
            StreamPos::End(n) => SeekFrom::End(n),
        };
        file.seek(from)
            .map_err(|e| EvalError::custom(format!("backend-failed: seek {}: {e}", self.path)))
    }

    fn close(&self) -> Result<(), EvalError> {
        *self.file.lock().expect("open file") = None;
        Ok(())
    }

    fn is_closed(&self) -> bool {
        self.file.lock().expect("open file").is_none()
    }
}

// ── the scripted backend ────────────────────────────────────────────

/// What the backend does with each submission.
#[derive(Clone, Copy)]
enum Behavior {
    /// Complete after a fixed delay with the REAL opened stream.
    Complete(Duration),
    /// Refuse the submission SYNCHRONOUSLY — the perform point must not
    /// park.
    RegistrationRefused,
    /// Complete only when the test releases the gate (the late-success
    /// ordering).
    OnRelease,
}

struct GateState {
    submitted: VecDeque<u64>,
    done: VecDeque<(u64, HostOpenOutcome)>,
    deadlines: HashMap<u64, std::time::Instant>,
    ops_live: VecDeque<u64>,
    ops_done: VecDeque<(u64, HostFsOpOutcome)>,
}

struct QueueShared {
    host: Arc<TestFsHost>,
    behavior: Behavior,
    state: Mutex<GateState>,
    cv: Condvar,
    deadline: Option<Duration>,
    /// Opens the gate for `OnRelease` completions.
    release: AtomicBool,
    opened: Arc<AtomicUsize>,
    closed: Arc<AtomicUsize>,
    ops_enabled: AtomicBool,
    ops_submitted: AtomicUsize,
}

struct GateQueue(Arc<QueueShared>);

impl GateQueue {
    fn new(
        host: Arc<TestFsHost>,
        behavior: Behavior,
        deadline: Option<Duration>,
    ) -> (Arc<Self>, Arc<QueueShared>) {
        let shared = Arc::new(QueueShared {
            host,
            behavior,
            state: Mutex::new(GateState {
                submitted: VecDeque::new(),
                done: VecDeque::new(),
                deadlines: HashMap::new(),
                ops_live: VecDeque::new(),
                ops_done: VecDeque::new(),
            }),
            cv: Condvar::new(),
            deadline,
            release: AtomicBool::new(false),
            opened: Arc::new(AtomicUsize::new(0)),
            closed: Arc::new(AtomicUsize::new(0)),
            ops_enabled: AtomicBool::new(false),
            ops_submitted: AtomicUsize::new(0),
        });
        (Arc::new(GateQueue(Arc::clone(&shared))), shared)
    }
}

/// A counting wrapper, so a test can prove a descriptor was closed
/// exactly once (or never) without poking the OS.
struct TrackedStream {
    inner: Arc<dyn HostStream>,
    closed: Arc<AtomicUsize>,
}

impl HostStream for TrackedStream {
    fn read(&self, max_bytes: usize) -> Result<Vec<u8>, EvalError> {
        self.inner.read(max_bytes)
    }
    fn write(&self, bytes: &[u8]) -> Result<u64, EvalError> {
        self.inner.write(bytes)
    }
    fn flush(&self) -> Result<(), EvalError> {
        self.inner.flush()
    }
    fn seek(&self, pos: StreamPos) -> Result<u64, EvalError> {
        self.inner.seek(pos)
    }
    fn close(&self) -> Result<(), EvalError> {
        self.closed.fetch_add(1, Ordering::SeqCst);
        self.inner.close()
    }
    fn is_closed(&self) -> bool {
        self.inner.is_closed()
    }
}

fn complete(shared: &QueueShared, request: u64, path: String, mode: OpenMode) {
    let stream = match shared.host.open_file(&path, mode) {
        Ok(stream) => {
            shared.opened.fetch_add(1, Ordering::SeqCst);
            Arc::new(TrackedStream {
                inner: stream,
                closed: Arc::clone(&shared.closed),
            }) as Arc<dyn HostStream>
        }
        Err(error) => {
            publish(
                shared,
                request,
                HostOpenOutcome::Failed {
                    class: "backend-failed",
                    message: error.to_string(),
                },
            );
            return;
        }
    };
    publish(shared, request, HostOpenOutcome::Opened { path, stream });
}

fn publish(shared: &QueueShared, request: u64, outcome: HostOpenOutcome) {
    let mut state = shared.state.lock().expect("gate state");
    state.submitted.retain(|live| *live != request);
    state.done.push_back((request, outcome));
    shared.cv.notify_all();
}

fn publish_op(shared: &QueueShared, request: u64, outcome: HostFsOpOutcome) {
    let mut state = shared.state.lock().expect("gate state");
    state.ops_live.retain(|live| *live != request);
    state.ops_done.push_back((request, outcome));
    shared.cv.notify_all();
}

fn perform_fs_op(shared: &QueueShared, op: HostFsOp) -> HostFsOpOutcome {
    let host = &shared.host;
    let outcome = match op {
        HostFsOp::Stat { path } => host.stat_path(&path).map(HostFsOpOutcome::Stat),
        HostFsOp::Exists { path } => host.file_exists(&path).map(HostFsOpOutcome::Exists),
        HostFsOp::ListDir { path } => host.list_dir(&path).map(HostFsOpOutcome::ListDir),
        HostFsOp::MakeDir { path, recursive } => host
            .make_dir(&path, recursive)
            .map(|()| HostFsOpOutcome::Done),
        HostFsOp::Remove { path, recursive } => host
            .remove_path(&path, recursive)
            .map(|()| HostFsOpOutcome::Done),
        HostFsOp::Read {
            stream, max_bytes, ..
        } => stream.read(max_bytes).map(HostFsOpOutcome::Read),
        HostFsOp::Write { stream, bytes, .. } => stream.write(&bytes).map(HostFsOpOutcome::Write),
    };
    match outcome {
        Ok(outcome) => outcome,
        Err(error) => {
            let text = error.to_string();
            let class = if text.starts_with("capability-denied") {
                "capability-denied"
            } else if text.starts_with("artifact-unavailable") {
                "artifact-unavailable"
            } else if text.starts_with("already-exists") {
                "already-exists"
            } else if text.starts_with("invalid-input") {
                "invalid-input"
            } else if text.starts_with("stream-closed") {
                "stream-closed"
            } else {
                "backend-failed"
            };
            HostFsOpOutcome::Failed {
                class,
                message: text,
            }
        }
    }
}

impl AsyncFsHost for GateQueue {
    fn submit_open(
        &self,
        owner: u64,
        request: u64,
        path: &str,
        mode: OpenMode,
    ) -> Result<(), EvalError> {
        let _ = owner;
        if matches!(self.0.behavior, Behavior::RegistrationRefused) {
            return Err(EvalError::custom(
                "backend-failed: the disk worker queue is full",
            ));
        }
        {
            let mut state = self.0.state.lock().expect("gate state");
            state.submitted.push_back(request);
            if let Some(deadline) = self.0.deadline {
                state
                    .deadlines
                    .insert(request, std::time::Instant::now() + deadline);
            }
        }
        let path = path.to_string();
        let shared = Arc::clone(&self.0);
        std::thread::spawn(move || {
            let delay = match shared.behavior {
                Behavior::Complete(delay) => delay,
                Behavior::RegistrationRefused => return,
                Behavior::OnRelease => {
                    // Hold the gate until the test releases it, so the
                    // completion lands AFTER any cancellation the script
                    // performed.
                    while !shared.release.load(Ordering::SeqCst) {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Duration::ZERO
                }
            };
            if !delay.is_zero() {
                std::thread::sleep(delay);
            }
            complete(&shared, request, path, mode);
        });
        Ok(())
    }

    fn supports_fs_ops(&self) -> bool {
        self.0.ops_enabled.load(Ordering::SeqCst)
    }

    fn submit_op(&self, _owner: u64, request: u64, op: HostFsOp) -> Result<(), EvalError> {
        self.0.ops_submitted.fetch_add(1, Ordering::SeqCst);
        if matches!(self.0.behavior, Behavior::RegistrationRefused) {
            return Err(EvalError::custom(
                "backend-failed: the disk worker queue is full",
            ));
        }
        {
            let mut state = self.0.state.lock().expect("gate state");
            state.ops_live.push_back(request);
            if let Some(deadline) = self.0.deadline {
                state
                    .deadlines
                    .insert(request, std::time::Instant::now() + deadline);
            }
        }
        let shared = Arc::clone(&self.0);
        // `OnRelease` models a syscall that has ALREADY started: the
        // outcome is computed now (bytes land on disk), and only the
        // publication is held until the test releases the gate.
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let delay = match shared.behavior {
                Behavior::Complete(delay) => delay,
                Behavior::RegistrationRefused => return,
                Behavior::OnRelease => Duration::ZERO,
            };
            if !delay.is_zero() {
                std::thread::sleep(delay);
            }
            let outcome = perform_fs_op(&shared, op);
            if matches!(shared.behavior, Behavior::OnRelease) {
                let _ = started_tx.send(());
                while !shared.release.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            publish_op(&shared, request, outcome);
        });
        if matches!(self.0.behavior, Behavior::OnRelease) {
            // The submission returns only once the syscall has run: the
            // test's cancellation therefore provably lands AFTER it.
            let _ = started_rx.recv_timeout(Duration::from_secs(5));
        }
        Ok(())
    }

    fn poll(&self, _owner: u64) -> Vec<(u64, HostOpenOutcome)> {
        let mut state = self.0.state.lock().expect("gate state");
        let done: Vec<(u64, HostOpenOutcome)> = state.done.drain(..).collect();
        let finished: Vec<u64> = done.iter().map(|(request, _)| *request).collect();
        state
            .deadlines
            .retain(|request, _| !finished.contains(request));
        done
    }

    fn poll_ops(&self, _owner: u64) -> Vec<(u64, HostFsOpOutcome)> {
        let mut state = self.0.state.lock().expect("gate state");
        let done: Vec<(u64, HostFsOpOutcome)> = state.ops_done.drain(..).collect();
        let finished: Vec<u64> = done.iter().map(|(request, _)| *request).collect();
        state
            .deadlines
            .retain(|request, _| !finished.contains(request));
        done
    }
    fn wait(&self, _owner: u64, timeout: Duration) {
        let (state, cv) = (&self.0.state, &self.0.cv);
        let mut guard = state.lock().expect("gate state");
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if !guard.done.is_empty() || !guard.ops_done.is_empty() {
                return;
            }
            let now = std::time::Instant::now();
            if now >= deadline {
                return;
            }
            let (next, _) = cv
                .wait_timeout(guard, deadline - now)
                .unwrap_or_else(|poison| poison.into_inner());
            guard = next;
        }
    }

    fn poll_expired(&self, _owner: u64) -> Vec<u64> {
        let mut state = self.0.state.lock().expect("gate state");
        let now = std::time::Instant::now();
        let expired: Vec<u64> = state
            .deadlines
            .iter()
            .filter(|(_, at)| **at <= now)
            .map(|(request, _)| *request)
            .collect();
        for request in &expired {
            state.deadlines.remove(request);
            state.submitted.retain(|live| live != request);
            state.ops_live.retain(|live| live != request);
        }
        expired
    }

    fn has_pending(&self, owner: u64) -> bool {
        let _ = owner;
        let state = self.0.state.lock().expect("gate state");
        !state.done.is_empty()
            || !state.ops_done.is_empty()
            || ((!state.submitted.is_empty() || !state.ops_live.is_empty())
                && !self.0.release_blocked())
    }
}

impl QueueShared {
    /// `true` while a gated completion is still held (so the driver may
    /// block) and `false` once the test released everything.
    fn release_blocked(&self) -> bool {
        matches!(self.behavior, Behavior::OnRelease) && !self.release.load(Ordering::SeqCst)
    }
}

// ── the harness ─────────────────────────────────────────────────────

fn assert_contains(transcript: &[String], needle: &str) {
    assert!(
        transcript.iter().any(|line| line.contains(needle)),
        "the transcript must contain {needle:?}, got: {transcript:?}"
    );
}

fn assert_order(transcript: &[String], first: &str, second: &str) {
    let at = |needle: &str| {
        transcript
            .iter()
            .position(|line| line.contains(needle))
            .unwrap_or_else(|| panic!("the transcript must contain {needle:?}: {transcript:?}"))
    };
    assert!(at(first) < at(second), "{first:?} must precede {second:?}");
}

// ── the contracts ───────────────────────────────────────────────────

/// Normal path: the fiber parks, the completion delivers a REAL
/// `FileStream`, the content reads back, the wait table drains — and the
/// VM thread kept running another fiber the whole time.
#[test]
fn async_fsopen_delivers_a_file_stream_while_other_fibers_progress() {
    let root = std::env::temp_dir().join(format!("zio-async-fsopen-normal-{}", std::process::id()));
    std::fs::create_dir_all(root.join("std/src")).expect("module root");
    std::fs::write(root.join("std/src/io.zio"), ZIO_IO_SOURCE).expect("library source");
    std::fs::write(root.join("data.txt"), b"payload").expect("seed file");
    let host = Arc::new(TestFsHost {
        root: root.clone(),
        transcript: Mutex::new(Vec::new()),
    });
    let (queue, shared) = GateQueue::new(Arc::clone(&host), Behavior::OnRelease, None);
    let roots = ModuleRoots::new_with_io(vec![root.clone()], host.as_ref()).expect("roots");
    let ctx =
        language_context_with_io(roots, Arc::clone(&host) as Arc<dyn IoHost>).expect("context");
    ctx.set_async_fs(queue.clone());
    ctx.env.set_fn(
        "release-test-open".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("release-test-open", move |_, _| {
            shared.release.store(true, Ordering::SeqCst);
            Ok(Value::Nil)
        }))),
    );

    run_source(
        &ctx,
        "async-open",
        r#"
(require [std/io :refer [open-file read-chunk close]])
(def s (scheduler-new))
(def progress 0)
(scheduler-spawn! s (fn ()
  (let ((f (open-file "data.txt" :read)))
    (println "A-opened")
    (println (buffer-length (read-chunk f 64)))
    (close f))))
(scheduler-spawn! s (fn ()
  (set! progress 1)
  (println "B-ran")
  (let ((request (first (scheduler-wait-requests s))))
    (println (try
      (do (scheduler-wait-resolve! s request :forged) "forged")
      (catch any e (str e)))))
  (release-test-open)))
(scheduler-run! s)
(println (if (= progress 1) "progress-ok" "progress-missed"))
(println (count (scheduler-wait-requests s)))
"#,
    )
    .expect("the async open completes");

    let transcript = host.transcript();
    assert_order(&transcript, "B-ran", "A-opened");
    assert_contains(&transcript, "owned by a different completion source");
    assert_contains(&transcript, "7");
    assert_contains(&transcript, "progress-ok");
    assert_contains(&transcript, "0");
    assert_eq!(queue.0.opened.load(Ordering::SeqCst), 1);
    assert_eq!(
        queue.0.closed.load(Ordering::SeqCst),
        1,
        "close f closed it"
    );
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn async_open_closes_the_descriptor_if_file_stream_construction_fails() {
    let root = std::env::temp_dir().join(format!("zio-async-fsopen-init-{}", std::process::id()));
    std::fs::create_dir_all(root.join("std/src")).expect("module root");
    let source = ZIO_IO_SOURCE.replace(
        "(path :arg :path :init nil)))",
        "(path :arg :path :init nil) (missing :required true)))",
    );
    std::fs::write(root.join("std/src/io.zio"), source).expect("library source");
    std::fs::write(root.join("data.txt"), b"payload").expect("seed file");
    let host = Arc::new(TestFsHost {
        root: root.clone(),
        transcript: Mutex::new(Vec::new()),
    });
    let (queue, shared) =
        GateQueue::new(Arc::clone(&host), Behavior::Complete(Duration::ZERO), None);
    let roots = ModuleRoots::new_with_io(vec![root.clone()], host.as_ref()).expect("roots");
    let ctx =
        language_context_with_io(roots, Arc::clone(&host) as Arc<dyn IoHost>).expect("context");
    ctx.set_async_fs(queue);

    run_source(
        &ctx,
        "async-open-unpublishable",
        r#"
(require [std/io :refer [open-file]])
(def s (scheduler-new))
(scheduler-spawn! s (fn ()
  (println (try (do (open-file "data.txt" :read) "opened")
    (catch any e (str e))))))
(scheduler-run! s)
"#,
    )
    .expect("the constructor failure is raised at the perform point");

    assert_contains(&host.transcript(), "missing");
    assert_eq!(shared.opened.load(Ordering::SeqCst), 1);
    assert_eq!(shared.closed.load(Ordering::SeqCst), 1);
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn open_within_a_native_callback_preserves_the_callers_activation() {
    let root =
        std::env::temp_dir().join(format!("zio-async-fsopen-callback-{}", std::process::id()));
    std::fs::create_dir_all(root.join("std/src")).expect("module root");
    std::fs::write(root.join("std/src/io.zio"), ZIO_IO_SOURCE).expect("library source");
    std::fs::write(root.join("data.txt"), b"payload").expect("seed file");
    let host = Arc::new(TestFsHost {
        root: root.clone(),
        transcript: Mutex::new(Vec::new()),
    });
    let (queue, shared) = GateQueue::new(Arc::clone(&host), Behavior::RegistrationRefused, None);
    let roots = ModuleRoots::new_with_io(vec![root.clone()], host.as_ref()).expect("roots");
    let ctx =
        language_context_with_io(roots, Arc::clone(&host) as Arc<dyn IoHost>).expect("context");
    ctx.set_async_fs(queue);
    ctx.env.set_fn(
        "call-through-native".into(),
        Value::NativeFunction(Arc::new(NativeFn::new(
            "call-through-native",
            |args, engine| {
                let Value::Integer(length) =
                    zio_core::bytecode::call_value(args[0].clone(), Vec::new(), engine)?
                else {
                    panic!("expected byte count from callback");
                };
                Ok(Value::Integer(length + 1))
            },
        ))),
    );

    run_source(
        &ctx,
        "async-open-native-callback",
        r#"
(require [std/io :refer [open-file close read-chunk]])
(def s (scheduler-new))
(scheduler-spawn! s (fn ()
  (println (call-through-native (fn ()
    (let* ((f (open-file "data.txt" :read))
          (n (buffer-length (read-chunk f 64))))
      (close f)
      n))))))
(scheduler-run! s)
"#,
    )
    .expect("the native caller resumes with the result of synchronous file I/O");

    assert_contains(&host.transcript(), "8");
    assert_eq!(shared.opened.load(Ordering::SeqCst), 0);
    std::fs::remove_dir_all(&root).ok();
}

/// Write mode through the SAME lane, then read back through it again:
/// the bytes land and both descriptors close exactly once.
#[test]
fn async_fsopen_write_then_read_round_trips_real_bytes() {
    let root = std::env::temp_dir().join(format!("zio-async-fsopen-write-{}", std::process::id()));
    std::fs::create_dir_all(root.join("std/src")).expect("module root");
    std::fs::write(root.join("std/src/io.zio"), ZIO_IO_SOURCE).expect("library source");
    let host = Arc::new(TestFsHost {
        root: root.clone(),
        transcript: Mutex::new(Vec::new()),
    });
    let (queue, _shared) = GateQueue::new(
        Arc::clone(&host),
        Behavior::Complete(Duration::from_millis(50)),
        None,
    );
    let roots = ModuleRoots::new_with_io(vec![root.clone()], host.as_ref()).expect("roots");
    let ctx =
        language_context_with_io(roots, Arc::clone(&host) as Arc<dyn IoHost>).expect("context");
    ctx.set_async_fs(queue.clone());

    run_source(
        &ctx,
        "async-write",
        r#"
(require [std/io :refer [open-file write-all read-chunk close]])
(def w (scheduler-new))
(scheduler-spawn! w (fn ()
  (let ((f (open-file "out.txt" :write)))
    (write-all f (bytes [104 105]))
    (close f))))
(scheduler-run! w)
(def r (scheduler-new))
(scheduler-spawn! r (fn ()
  (let ((f (open-file "out.txt" :read)))
    (println (buffer-length (read-chunk f 8)))
    (close f))))
(scheduler-run! r)
"#,
    )
    .expect("the async write/read round trip completes");

    assert_eq!(std::fs::read(root.join("out.txt")).expect("bytes"), b"hi");
    assert_contains(&host.transcript(), "2");
    assert_eq!(queue.0.opened.load(Ordering::SeqCst), 2);
    assert_eq!(queue.0.closed.load(Ordering::SeqCst), 2);
    std::fs::remove_dir_all(&root).ok();
}

/// A registration refusal is a TYPED error at the perform point: no
/// park, no wait record, no backend work at all.
#[test]
fn registration_refusal_is_typed_at_the_perform_point_without_parking() {
    let root =
        std::env::temp_dir().join(format!("zio-async-fsopen-refused-{}", std::process::id()));
    std::fs::create_dir_all(root.join("std/src")).expect("module root");
    std::fs::write(root.join("std/src/io.zio"), ZIO_IO_SOURCE).expect("library source");
    let host = Arc::new(TestFsHost {
        root: root.clone(),
        transcript: Mutex::new(Vec::new()),
    });
    let (queue, _shared) = GateQueue::new(Arc::clone(&host), Behavior::RegistrationRefused, None);
    let roots = ModuleRoots::new_with_io(vec![root.clone()], host.as_ref()).expect("roots");
    let ctx =
        language_context_with_io(roots, Arc::clone(&host) as Arc<dyn IoHost>).expect("context");
    ctx.set_async_fs(queue.clone());

    run_source(
        &ctx,
        "async-refused",
        r#"
(require [std/io :refer [open-file]])
(def s (scheduler-new))
(def caught nil)
(scheduler-spawn! s (fn ()
  (set! caught
    (try (do (open-file "x.txt" :read) "opened")
      (catch any e (str e))))))
(scheduler-run! s)
(println caught)
(println (count (scheduler-wait-requests s)))
"#,
    )
    .expect("the refused run completes");

    let transcript = host.transcript();
    assert_contains(&transcript, "backend-failed");
    assert_contains(&transcript, "0");
    assert_eq!(queue.0.opened.load(Ordering::SeqCst), 0);
    assert!(
        !transcript.iter().any(|line| line.contains("opened\n")),
        "the fiber never adopted a stream"
    );
    std::fs::remove_dir_all(&root).ok();
}

/// A deadline is a TYPED refusal inside the fiber's own `try`, and the
/// late result the backend still produces is disposed — the descriptor
/// closes exactly once and never becomes a handle.
#[test]
fn deadline_refuses_typed_and_the_late_result_is_disposed() {
    let root =
        std::env::temp_dir().join(format!("zio-async-fsopen-deadline-{}", std::process::id()));
    std::fs::create_dir_all(root.join("std/src")).expect("module root");
    std::fs::write(root.join("std/src/io.zio"), ZIO_IO_SOURCE).expect("library source");
    std::fs::write(root.join("late.txt"), b"late").expect("seed file");
    let host = Arc::new(TestFsHost {
        root: root.clone(),
        transcript: Mutex::new(Vec::new()),
    });
    let (queue, shared) = GateQueue::new(
        Arc::clone(&host),
        Behavior::Complete(Duration::from_millis(150)),
        Some(Duration::from_millis(40)),
    );
    let roots = ModuleRoots::new_with_io(vec![root.clone()], host.as_ref()).expect("roots");
    let ctx =
        language_context_with_io(roots, Arc::clone(&host) as Arc<dyn IoHost>).expect("context");
    ctx.set_async_fs(queue.clone());

    run_source(
        &ctx,
        "async-deadline",
        r#"
(require [std/io :refer [open-file]])
(def s (scheduler-new))
(def caught nil)
(scheduler-spawn! s (fn ()
  (set! caught
    (try (do (open-file "late.txt" :read) "opened")
      (catch any e (str e))))))
;; Keep the driver alive past the late completion so its disposal is
;; observed by the same run.
(scheduler-spawn! s (fn () (perform 'sleep 400)))
(scheduler-run! s)
(println caught)
"#,
    )
    .expect("the deadline run completes");

    let transcript = host.transcript();
    assert_contains(&transcript, "deadline");
    assert!(
        !transcript.iter().any(|line| line == "opened"),
        "the late result is not delivered"
    );
    assert_eq!(
        queue.0.opened.load(Ordering::SeqCst),
        1,
        "the backend did open"
    );
    assert_eq!(
        queue.0.closed.load(Ordering::SeqCst),
        1,
        "the unclaimed descriptor closed exactly once"
    );
    let _ = shared;
    std::fs::remove_dir_all(&root).ok();
}

/// Cancellation (a sibling cancels the live wait) harvests the parked
/// fiber, and the late success the backend then produces is disposed
/// instead of being delivered to a fiber that no longer exists.
#[test]
fn cancellation_harvests_the_wait_and_the_late_success_is_disposed() {
    let root = std::env::temp_dir().join(format!("zio-async-fsopen-cancel-{}", std::process::id()));
    std::fs::create_dir_all(root.join("std/src")).expect("module root");
    std::fs::write(root.join("std/src/io.zio"), ZIO_IO_SOURCE).expect("library source");
    std::fs::write(root.join("data.txt"), b"late").expect("seed file");
    let host = Arc::new(TestFsHost {
        root: root.clone(),
        transcript: Mutex::new(Vec::new()),
    });
    let (queue, shared) = GateQueue::new(Arc::clone(&host), Behavior::OnRelease, None);
    let roots = ModuleRoots::new_with_io(vec![root.clone()], host.as_ref()).expect("roots");
    let ctx =
        language_context_with_io(roots, Arc::clone(&host) as Arc<dyn IoHost>).expect("context");
    ctx.set_async_fs(queue.clone());

    run_source(
        &ctx,
        "async-cancel",
        r#"
(require [std/io :refer [open-file]])
(def s (scheduler-new))
(def outcome nil)
(scheduler-spawn! s (fn ()
  (set! outcome (open-file "data.txt" :read))
  (println "A-adopted")))
(scheduler-spawn! s (fn ()
  (scheduler-wait-cancel! s (first (scheduler-wait-requests s)))))
(scheduler-run! s)
(println (if (nil? outcome) "outcome-nil" "outcome-set"))
"#,
    )
    .expect("the cancelled run completes");

    // Release the gate now; the completion lands with no live wait, and
    // one more run of the SAME scheduler lets its pump dispose it.
    shared.release.store(true, Ordering::SeqCst);
    queue.wait(0, Duration::from_secs(5));
    // The disposal happens on the VM thread; drive it once more.
    run_source(&ctx, "async-cancel-pump", "(scheduler-run! s)")
        .expect("the disposal pump run completes");

    let transcript = host.transcript();
    assert_contains(&transcript, "outcome-nil");
    assert!(
        !transcript.iter().any(|line| line == "A-adopted"),
        "the cancelled fiber never adopted"
    );
    assert_eq!(queue.0.opened.load(Ordering::SeqCst), 1);
    assert_eq!(
        queue.0.closed.load(Ordering::SeqCst),
        1,
        "the late success was disposed exactly once"
    );
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn non_fiber_open_keeps_the_synchronous_root_fallback() {
    let root =
        std::env::temp_dir().join(format!("zio-async-fsopen-nonfiber-{}", std::process::id()));
    std::fs::create_dir_all(root.join("std/src")).expect("module root");
    std::fs::write(root.join("std/src/io.zio"), ZIO_IO_SOURCE).expect("library source");
    std::fs::write(root.join("fwd.txt"), b"forwarded").expect("seed file");
    let host = Arc::new(TestFsHost {
        root: root.clone(),
        transcript: Mutex::new(Vec::new()),
    });
    let (queue, _shared) = GateQueue::new(
        Arc::clone(&host),
        Behavior::Complete(Duration::from_millis(200)),
        None,
    );
    let roots = ModuleRoots::new_with_io(vec![root.clone()], host.as_ref()).expect("roots");
    let ctx =
        language_context_with_io(roots, Arc::clone(&host) as Arc<dyn IoHost>).expect("context");
    ctx.set_async_fs(queue.clone());

    run_source(
        &ctx,
        "async-non-fiber",
        r#"
(require [std/io :refer [open-file close]])
(def f (open-file "fwd.txt" :read))
(close f)
(println "sync-opened")
"#,
    )
    .expect("the direct call completes");
    assert_contains(&host.transcript(), "sync-opened");
    assert_eq!(
        queue.0.opened.load(Ordering::SeqCst),
        0,
        "a call outside the fiber root loop took the synchronous lane"
    );
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn partial_backend_path_operation_keeps_the_synchronous_face() {
    let root =
        std::env::temp_dir().join(format!("zio-async-fsopen-partial-{}", std::process::id()));
    std::fs::create_dir_all(root.join("std/src")).expect("module root");
    std::fs::write(root.join("std/src/io.zio"), ZIO_IO_SOURCE).expect("library source");
    std::fs::write(root.join("fwd.txt"), b"forwarded").expect("seed file");
    let host = Arc::new(TestFsHost {
        root: root.clone(),
        transcript: Mutex::new(Vec::new()),
    });
    let (queue, _shared) = GateQueue::new(
        Arc::clone(&host),
        Behavior::Complete(Duration::from_millis(200)),
        None,
    );
    let roots = ModuleRoots::new_with_io(vec![root.clone()], host.as_ref()).expect("roots");
    let ctx =
        language_context_with_io(roots, Arc::clone(&host) as Arc<dyn IoHost>).expect("context");
    ctx.set_async_fs(queue.clone());

    run_source(
        &ctx,
        "async-partial",
        r#"
(require [std/io :refer [list-dir]])
(def s (scheduler-new))
(def outcome nil)
(scheduler-spawn! s (fn () (set! outcome (list-dir "."))))
(scheduler-run! s)
(println (if (> (length outcome) 0) "sync-listed" "sync-missing"))
"#,
    )
    .expect("the partial backend run completes");
    let transcript = host.transcript();
    assert_contains(&transcript, "sync-listed");
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn handler_forwarded_path_operation_keeps_the_synchronous_fallback() {
    let root =
        std::env::temp_dir().join(format!("zio-async-fsopen-opforward-{}", std::process::id()));
    std::fs::create_dir_all(root.join("std/src")).expect("module root");
    std::fs::write(root.join("std/src/io.zio"), ZIO_IO_SOURCE).expect("library source");
    std::fs::write(root.join("fwd.txt"), b"forwarded").expect("seed file");
    let host = Arc::new(TestFsHost {
        root: root.clone(),
        transcript: Mutex::new(Vec::new()),
    });
    let (queue, shared) = GateQueue::new(
        Arc::clone(&host),
        Behavior::Complete(Duration::from_millis(200)),
        None,
    );
    shared.ops_enabled.store(true, Ordering::SeqCst);
    let roots = ModuleRoots::new_with_io(vec![root.clone()], host.as_ref()).expect("roots");
    let ctx =
        language_context_with_io(roots, Arc::clone(&host) as Arc<dyn IoHost>).expect("context");
    ctx.set_async_fs(queue.clone());

    run_source(
        &ctx,
        "async-op-forward",
        r#"
(require [std/io :refer [list-dir FSListDir]])
(def s (scheduler-new))
(def outcome nil)
(scheduler-spawn! s (fn ()
  (set! outcome
    (handle
      (list-dir ".")
      (FSListDir (ev)
        (resume (perform (make-instance FSListDir
                          :path (slot-value ev :path)))))))))
(scheduler-run! s)
(println (if (> (length outcome) 0) "forwarded-listed" "forwarded-missing"))
"#,
    )
    .expect("the path forwarding run completes");
    assert_contains(&host.transcript(), "forwarded-listed");
    assert_eq!(
        shared.ops_submitted.load(Ordering::SeqCst),
        0,
        "the forwarded path operation took the synchronous lane"
    );
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn host_without_async_fs_keeps_the_synchronous_face() {
    let root =
        std::env::temp_dir().join(format!("zio-async-fsopen-nobackend-{}", std::process::id()));
    std::fs::create_dir_all(root.join("std/src")).expect("module root");
    std::fs::write(root.join("std/src/io.zio"), ZIO_IO_SOURCE).expect("library source");
    std::fs::write(root.join("fwd.txt"), b"forwarded").expect("seed file");
    let host = Arc::new(TestFsHost {
        root: root.clone(),
        transcript: Mutex::new(Vec::new()),
    });
    let roots = ModuleRoots::new_with_io(vec![root.clone()], host.as_ref()).expect("roots");
    let ctx =
        language_context_with_io(roots, Arc::clone(&host) as Arc<dyn IoHost>).expect("context");

    run_source(
        &ctx,
        "sync-no-backend",
        r#"
(require [std/io :refer [open-file close list-dir]])
(def f (open-file "fwd.txt" :read))
(close f)
(def entries (list-dir "."))
(println (if (> (length entries) 0) "sync-no-backend" "sync-missing"))
"#,
    )
    .expect("the synchronous host run completes");
    assert_contains(&host.transcript(), "sync-no-backend");
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn handler_forwarded_stream_operations_keep_the_synchronous_fallback() {
    let root = std::env::temp_dir().join(format!(
        "zio-async-fsopen-streamforward-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(root.join("std/src")).expect("module root");
    std::fs::write(root.join("std/src/io.zio"), ZIO_IO_SOURCE).expect("library source");
    std::fs::write(root.join("fwd.txt"), b"forwarded").expect("seed file");
    let host = Arc::new(TestFsHost {
        root: root.clone(),
        transcript: Mutex::new(Vec::new()),
    });
    let (queue, shared) = GateQueue::new(
        Arc::clone(&host),
        Behavior::Complete(Duration::from_millis(200)),
        None,
    );
    shared.ops_enabled.store(true, Ordering::SeqCst);
    let roots = ModuleRoots::new_with_io(vec![root.clone()], host.as_ref()).expect("roots");
    let ctx =
        language_context_with_io(roots, Arc::clone(&host) as Arc<dyn IoHost>).expect("context");
    ctx.set_async_fs(queue.clone());

    run_source(
        &ctx,
        "async-stream-forward",
        r#"
(require [std/io :refer [with-file read-chunk write-all StreamRead StreamWrite]])
(def s (scheduler-new))
(def read-result nil)
(def write-result nil)
(scheduler-spawn! s (fn ()
  (set! read-result
    (handle
      (with-file [f "fwd.txt" :read]
        (buffer->string (read-chunk f 32)))
      (StreamRead (ev)
        (resume (perform (make-instance StreamRead
                          :stream (slot-value ev :stream)
                          :max-bytes (slot-value ev :max-bytes)))))))
  (set! write-result
    (handle
      (with-file [w "out.txt" :write]
        (write-all w (bytes "written")))
      (StreamWrite (ev)
        (resume (perform (make-instance StreamWrite
                          :stream (slot-value ev :stream)
                          :bytes (slot-value ev :bytes)))))))))
(scheduler-run! s)
(println read-result)
(println (if (= write-result 7) "wrote-seven" "write-unexpected"))
"#,
    )
    .expect("the stream forwarding run completes");
    assert_contains(&host.transcript(), "forwarded");
    assert_contains(&host.transcript(), "wrote-seven");
    assert_eq!(
        shared.ops_submitted.load(Ordering::SeqCst),
        0,
        "forwarded stream operations took the synchronous lane"
    );
    assert_eq!(std::fs::read(root.join("out.txt")).unwrap(), b"written");
    std::fs::remove_dir_all(&root).ok();
}

/// A user handler that FORWARDS `FSOpen` by re-performing inside its
/// clause keeps the SYNCHRONOUS root fallback: a park under a live
/// pending exit would drop that exit, so the async seam refuses to
/// engage there (the guard the dispatch applies).
#[test]
fn user_handler_forwarding_keeps_the_synchronous_root_fallback() {
    let root =
        std::env::temp_dir().join(format!("zio-async-fsopen-forward-{}", std::process::id()));
    std::fs::create_dir_all(root.join("std/src")).expect("module root");
    std::fs::write(root.join("std/src/io.zio"), ZIO_IO_SOURCE).expect("library source");
    std::fs::write(root.join("fwd.txt"), b"forwarded").expect("seed file");
    let host = Arc::new(TestFsHost {
        root: root.clone(),
        transcript: Mutex::new(Vec::new()),
    });
    let (queue, _shared) = GateQueue::new(
        Arc::clone(&host),
        Behavior::Complete(Duration::from_millis(200)),
        None,
    );
    let roots = ModuleRoots::new_with_io(vec![root.clone()], host.as_ref()).expect("roots");
    let ctx =
        language_context_with_io(roots, Arc::clone(&host) as Arc<dyn IoHost>).expect("context");
    ctx.set_async_fs(queue.clone());

    run_source(
        &ctx,
        "async-forward",
        r#"
(require [std/io :refer [open-file FSOpen]])
(def s (scheduler-new))
(def kind nil)
(scheduler-spawn! s (fn ()
  (set! kind
    (handle
      (let ((f (open-file "fwd.txt" :read))) "forwarded")
      (FSOpen (ev)
        (resume (perform (make-instance FSOpen
                          :path (slot-value ev :path)
                          :mode (slot-value ev :mode)))))))))
(scheduler-run! s)
(println kind)
"#,
    )
    .expect("the forwarding run completes");

    let transcript = host.transcript();
    assert_contains(&transcript, "forwarded");
    assert_eq!(
        queue.0.opened.load(Ordering::SeqCst),
        0,
        "the forwarded open took the synchronous lane"
    );
    std::fs::remove_dir_all(&root).ok();
}
/// `rename` is the `:atomic` commit point: inside a fiber root loop it
/// never rides the disk queue (the lane declines it), so the commit
/// point cannot sit behind a suspension.
#[test]
fn rename_keeps_the_synchronous_commit_point_inside_a_fiber() {
    let root = std::env::temp_dir().join(format!("zio-async-fsopen-rename-{}", std::process::id()));
    std::fs::create_dir_all(root.join("std/src")).expect("module root");
    std::fs::write(root.join("std/src/io.zio"), ZIO_IO_SOURCE).expect("library source");
    std::fs::write(root.join("a.txt"), b"payload").expect("seed file");
    let host = Arc::new(TestFsHost {
        root: root.clone(),
        transcript: Mutex::new(Vec::new()),
    });
    let (queue, shared) = GateQueue::new(
        Arc::clone(&host),
        Behavior::Complete(Duration::from_millis(20)),
        None,
    );
    shared.ops_enabled.store(true, Ordering::SeqCst);
    let roots = ModuleRoots::new_with_io(vec![root.clone()], host.as_ref()).expect("roots");
    let ctx =
        language_context_with_io(roots, Arc::clone(&host) as Arc<dyn IoHost>).expect("context");
    ctx.set_async_fs(queue.clone());

    run_source(
        &ctx,
        "async-rename-sync",
        r#"
(require [std/io :refer [rename]])
(def s (scheduler-new))
(scheduler-spawn! s (fn () (rename "a.txt" "b.txt")))
(scheduler-run! s)
(println "renamed")
"#,
    )
    .expect("the rename run completes");
    assert_contains(&host.transcript(), "renamed");
    assert_eq!(
        shared.ops_submitted.load(Ordering::SeqCst),
        0,
        "the rename commit point must not ride the disk queue"
    );
    assert!(!root.join("a.txt").exists());
    assert_eq!(std::fs::read(root.join("b.txt")).unwrap(), b"payload");
    std::fs::remove_dir_all(&root).ok();
}

/// `:create-new` acquires the temp file synchronously even inside a
/// fiber root loop: the async open lane declines it so the pre-commit
/// cleanup owns the path on the synchronous lane.
#[test]
fn create_new_open_keeps_the_synchronous_temp_acquisition_inside_a_fiber() {
    let root =
        std::env::temp_dir().join(format!("zio-async-fsopen-createnew-{}", std::process::id()));
    std::fs::create_dir_all(root.join("std/src")).expect("module root");
    std::fs::write(root.join("std/src/io.zio"), ZIO_IO_SOURCE).expect("library source");
    let host = Arc::new(TestFsHost {
        root: root.clone(),
        transcript: Mutex::new(Vec::new()),
    });
    let (queue, shared) = GateQueue::new(
        Arc::clone(&host),
        Behavior::Complete(Duration::from_millis(20)),
        None,
    );
    shared.ops_enabled.store(true, Ordering::SeqCst);
    let roots = ModuleRoots::new_with_io(vec![root.clone()], host.as_ref()).expect("roots");
    let ctx =
        language_context_with_io(roots, Arc::clone(&host) as Arc<dyn IoHost>).expect("context");
    ctx.set_async_fs(queue.clone());

    run_source(
        &ctx,
        "async-create-new-sync",
        r#"
(require [std/io :refer [open-file close]])
(def s (scheduler-new))
(scheduler-spawn! s (fn ()
  (let ((f (open-file "fresh.txt" :create-new)))
    (close f))))
(scheduler-run! s)
(println "created")
"#,
    )
    .expect("the create-new run completes");
    assert_contains(&host.transcript(), "created");
    assert_eq!(
        queue.0.opened.load(Ordering::SeqCst),
        0,
        "the :create-new temp acquisition must not ride the async open lane"
    );
    assert!(root.join("fresh.txt").exists());
    std::fs::remove_dir_all(&root).ok();
}

/// flush / seek / close stay synchronous inside a fiber root loop.
#[test]
fn flush_seek_and_close_keep_the_synchronous_lane_inside_a_fiber() {
    let root = std::env::temp_dir().join(format!("zio-async-fsopen-flush-{}", std::process::id()));
    std::fs::create_dir_all(root.join("std/src")).expect("module root");
    std::fs::write(root.join("std/src/io.zio"), ZIO_IO_SOURCE).expect("library source");
    std::fs::write(root.join("data.txt"), b"payload").expect("seed file");
    let host = Arc::new(TestFsHost {
        root: root.clone(),
        transcript: Mutex::new(Vec::new()),
    });
    let (queue, shared) = GateQueue::new(
        Arc::clone(&host),
        Behavior::Complete(Duration::from_millis(20)),
        None,
    );
    shared.ops_enabled.store(true, Ordering::SeqCst);
    let roots = ModuleRoots::new_with_io(vec![root.clone()], host.as_ref()).expect("roots");
    let ctx =
        language_context_with_io(roots, Arc::clone(&host) as Arc<dyn IoHost>).expect("context");
    ctx.set_async_fs(queue.clone());

    run_source(
        &ctx,
        "async-flush-sync",
        r#"
(require [std/io :refer [open-file flush seek close]])
(def f (open-file "data.txt" :read))
(def s (scheduler-new))
(scheduler-spawn! s (fn ()
  (seek f 2 :start)
  (flush f)
  (close f)))
(scheduler-run! s)
(println "lifecycle-done")
"#,
    )
    .expect("the lifecycle run completes");
    assert_contains(&host.transcript(), "lifecycle-done");
    assert_eq!(
        shared.ops_submitted.load(Ordering::SeqCst),
        0,
        "flush/seek/close must not ride the disk queue"
    );
    std::fs::remove_dir_all(&root).ok();
}

/// The path operations that the lane DOES serve (mkdir / list-dir /
/// remove) ride the disk queue inside a fiber root loop and apply their
/// real effects.
#[test]
fn served_path_operations_ride_the_disk_queue_inside_a_fiber() {
    let root = std::env::temp_dir().join(format!("zio-async-fsopen-paths-{}", std::process::id()));
    std::fs::create_dir_all(root.join("std/src")).expect("module root");
    std::fs::write(root.join("std/src/io.zio"), ZIO_IO_SOURCE).expect("library source");
    let host = Arc::new(TestFsHost {
        root: root.clone(),
        transcript: Mutex::new(Vec::new()),
    });
    let (queue, shared) = GateQueue::new(
        Arc::clone(&host),
        Behavior::Complete(Duration::from_millis(20)),
        None,
    );
    shared.ops_enabled.store(true, Ordering::SeqCst);
    let roots = ModuleRoots::new_with_io(vec![root.clone()], host.as_ref()).expect("roots");
    let ctx =
        language_context_with_io(roots, Arc::clone(&host) as Arc<dyn IoHost>).expect("context");
    ctx.set_async_fs(queue.clone());

    run_source(
        &ctx,
        "async-path-ops",
        r#"
(require [std/io :refer [mkdir list-dir remove]])
(def s (scheduler-new))
(scheduler-spawn! s (fn ()
  (mkdir "sub")
  (println (if (> (length (list-dir ".")) 0) "listed" "empty"))
  (remove "sub")))
(scheduler-run! s)
(println "path-ops-done")
"#,
    )
    .expect("the path-op run completes");
    assert_contains(&host.transcript(), "listed");
    assert_contains(&host.transcript(), "path-ops-done");
    assert_eq!(
        shared.ops_submitted.load(Ordering::SeqCst),
        3,
        "mkdir / list-dir / remove must ride the disk queue"
    );
    assert!(!root.join("sub").exists(), "remove applied its real effect");
    std::fs::remove_dir_all(&root).ok();
}

/// The `:atomic` write inside a fiber root loop keeps the temp
/// acquisition (`:create-new`) and the rename commit point synchronous;
/// only the temp-content write rides the disk queue, and the commit
/// lands whole with no temp file left behind.
#[test]
fn atomic_write_keeps_its_temp_and_commit_synchronous_inside_a_fiber() {
    let root = std::env::temp_dir().join(format!("zio-async-fsopen-atomic-{}", std::process::id()));
    std::fs::create_dir_all(root.join("std/src")).expect("module root");
    std::fs::write(root.join("std/src/io.zio"), ZIO_IO_SOURCE).expect("library source");
    std::fs::write(root.join("data.txt"), b"old").expect("seed file");
    let host = Arc::new(TestFsHost {
        root: root.clone(),
        transcript: Mutex::new(Vec::new()),
    });
    let (queue, shared) = GateQueue::new(
        Arc::clone(&host),
        Behavior::Complete(Duration::from_millis(20)),
        None,
    );
    shared.ops_enabled.store(true, Ordering::SeqCst);
    let roots = ModuleRoots::new_with_io(vec![root.clone()], host.as_ref()).expect("roots");
    let ctx =
        language_context_with_io(roots, Arc::clone(&host) as Arc<dyn IoHost>).expect("context");
    ctx.set_async_fs(queue.clone());

    run_source(
        &ctx,
        "async-atomic",
        r#"
(require [std/io :refer [write-text]])
(def s (scheduler-new))
(scheduler-spawn! s (fn () (write-text "data.txt" "new" :mode :atomic)))
(scheduler-run! s)
(println "atomic-done")
"#,
    )
    .expect("the atomic run completes");
    assert_contains(&host.transcript(), "atomic-done");
    assert_eq!(std::fs::read(root.join("data.txt")).unwrap(), b"new");
    assert!(!root.join("data.txt.zio-atomic-1").exists());
    assert_eq!(
        queue.0.opened.load(Ordering::SeqCst),
        0,
        "the :create-new temp acquisition stayed synchronous"
    );
    assert_eq!(
        shared.ops_submitted.load(Ordering::SeqCst),
        1,
        "only the temp-content StreamWrite rode the disk queue"
    );
    std::fs::remove_dir_all(&root).ok();
}

/// A host's OWN root IO handler (not the default substrate assembly)
/// keeps the synchronous consult: the async lane never bypasses a
/// handler the host chose.
#[test]
fn host_installed_root_handler_keeps_the_synchronous_face() {
    use zio_core::hostio::install_root_io_handler;

    let root = std::env::temp_dir().join(format!("zio-async-fsopen-own-h-{}", std::process::id()));
    std::fs::create_dir_all(root.join("std/src")).expect("module root");
    std::fs::write(root.join("std/src/io.zio"), ZIO_IO_SOURCE).expect("library source");
    std::fs::write(root.join("data.txt"), b"payload").expect("seed file");
    let host = Arc::new(TestFsHost {
        root: root.clone(),
        transcript: Mutex::new(Vec::new()),
    });
    let (queue, shared) = GateQueue::new(
        Arc::clone(&host),
        Behavior::Complete(Duration::from_millis(20)),
        None,
    );
    shared.ops_enabled.store(true, Ordering::SeqCst);
    let roots = ModuleRoots::new_with_io(vec![root.clone()], host.as_ref()).expect("roots");
    let ctx =
        language_context_with_io(roots, Arc::clone(&host) as Arc<dyn IoHost>).expect("context");
    ctx.set_async_fs(queue.clone());
    let handler = install_root_io_handler(&ctx)
        .expect("install root io handler")
        .expect("std.io resolves");
    // A host's own handler choice: stamps the slot as NOT the default
    // assembly, so the asynchronous lane must not take it over.
    ctx.set_root_io_handler(handler);

    run_source(
        &ctx,
        "async-own-handler",
        r#"
(require [std/io :refer [open-file close]])
(def s (scheduler-new))
(scheduler-spawn! s (fn ()
  (let ((f (open-file "data.txt" :read)))
    (close f))))
(scheduler-run! s)
(println "own-handler-open")
"#,
    )
    .expect("the own-handler run completes");
    assert_contains(&host.transcript(), "own-handler-open");
    assert_eq!(
        queue.0.opened.load(Ordering::SeqCst),
        0,
        "a host-installed handler keeps the synchronous consult"
    );
    std::fs::remove_dir_all(&root).ok();
}

/// An FS mutation that ALREADY started cannot be undone by a
/// cancellation: its late result is dropped (never adopted), and the
/// completed write's bytes stay on disk.
#[test]
fn cancelled_started_write_lands_and_its_late_result_is_dropped() {
    let root = std::env::temp_dir().join(format!("zio-async-fsopen-latew-{}", std::process::id()));
    std::fs::create_dir_all(root.join("std/src")).expect("module root");
    std::fs::write(root.join("std/src/io.zio"), ZIO_IO_SOURCE).expect("library source");
    let host = Arc::new(TestFsHost {
        root: root.clone(),
        transcript: Mutex::new(Vec::new()),
    });
    let (queue, shared) = GateQueue::new(Arc::clone(&host), Behavior::OnRelease, None);
    shared.ops_enabled.store(true, Ordering::SeqCst);
    let roots = ModuleRoots::new_with_io(vec![root.clone()], host.as_ref()).expect("roots");
    let ctx =
        language_context_with_io(roots, Arc::clone(&host) as Arc<dyn IoHost>).expect("context");
    ctx.set_async_fs(queue.clone());

    run_source(
        &ctx,
        "async-late-write",
        r#"
(require [std/io :refer [open-file write-all]])
(def f (open-file "out.txt" :write))
(def s (scheduler-new))
(def outcome nil)
(scheduler-spawn! s (fn ()
  (set! outcome (write-all f (bytes "late")))
  (println "A-adopted")))
(scheduler-spawn! s (fn ()
  (scheduler-wait-cancel! s (first (scheduler-wait-requests s)))))
(scheduler-run! s)
(println (if (nil? outcome) "outcome-nil" "outcome-set"))
"#,
    )
    .expect("the cancelled write run completes");

    // The syscall already ran before the cancellation (the fake
    // computes the outcome at submission): the bytes are on disk.
    assert_eq!(std::fs::read(root.join("out.txt")).unwrap(), b"late");
    assert_eq!(
        shared.ops_submitted.load(Ordering::SeqCst),
        1,
        "the write rode the disk queue"
    );
    let transcript = host.transcript();
    assert_contains(&transcript, "outcome-nil");
    assert!(
        !transcript.iter().any(|line| line == "A-adopted"),
        "the cancelled fiber never adopted the late result"
    );

    shared.release.store(true, Ordering::SeqCst);
    queue.wait(0, Duration::from_secs(5));
    // Pump the same scheduler so the late completion is dropped.
    run_source(&ctx, "async-late-write-pump", "(scheduler-run! s)")
        .expect("the disposal pump run completes");
    assert_eq!(std::fs::read(root.join("out.txt")).unwrap(), b"late");
    std::fs::remove_dir_all(&root).ok();
}

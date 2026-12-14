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
use zio_core::io::{AsyncFsHost, HostOpenOutcome, HostStream, IoHost, OpenMode, StreamPos};
use zio_core::value::{NativeFn, Value};

/// The shipped `zio.io` library — the same file the CLI battery resolves
/// through `--lib-dir libs`.
const ZIO_IO_SOURCE: &str = include_str!("../../../libs/zio/io.zio");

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
            }),
            cv: Condvar::new(),
            deadline,
            release: AtomicBool::new(false),
            opened: Arc::new(AtomicUsize::new(0)),
            closed: Arc::new(AtomicUsize::new(0)),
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

    fn poll(&self, _owner: u64) -> Vec<(u64, HostOpenOutcome)> {
        let mut state = self.0.state.lock().expect("gate state");
        let done: Vec<(u64, HostOpenOutcome)> = state.done.drain(..).collect();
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
            if !guard.done.is_empty() {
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
        }
        expired
    }

    fn has_pending(&self, owner: u64) -> bool {
        let _ = owner;
        let state = self.0.state.lock().expect("gate state");
        !state.done.is_empty() || (!state.submitted.is_empty() && !self.0.release_blocked())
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
    std::fs::create_dir_all(root.join("zio")).expect("module root");
    std::fs::write(root.join("zio/io.zio"), ZIO_IO_SOURCE).expect("library source");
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
(require [zio/io :refer [open-file read-chunk close]])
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
    std::fs::create_dir_all(root.join("zio")).expect("module root");
    let source = ZIO_IO_SOURCE.replace(
        "(path :arg :path :init nil)))",
        "(path :arg :path :init nil) (missing :required true)))",
    );
    std::fs::write(root.join("zio/io.zio"), source).expect("library source");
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
(require [zio/io :refer [open-file]])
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
    std::fs::create_dir_all(root.join("zio")).expect("module root");
    std::fs::write(root.join("zio/io.zio"), ZIO_IO_SOURCE).expect("library source");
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
(require [zio/io :refer [open-file close read-chunk]])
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
    std::fs::create_dir_all(root.join("zio")).expect("module root");
    std::fs::write(root.join("zio/io.zio"), ZIO_IO_SOURCE).expect("library source");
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
(require [zio/io :refer [open-file write-all read-chunk close]])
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
    std::fs::create_dir_all(root.join("zio")).expect("module root");
    std::fs::write(root.join("zio/io.zio"), ZIO_IO_SOURCE).expect("library source");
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
(require [zio/io :refer [open-file]])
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
    std::fs::create_dir_all(root.join("zio")).expect("module root");
    std::fs::write(root.join("zio/io.zio"), ZIO_IO_SOURCE).expect("library source");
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
(require [zio/io :refer [open-file]])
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
    std::fs::create_dir_all(root.join("zio")).expect("module root");
    std::fs::write(root.join("zio/io.zio"), ZIO_IO_SOURCE).expect("library source");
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
(require [zio/io :refer [open-file]])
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

/// A user handler that FORWARDS `FSOpen` by re-performing inside its
/// clause keeps the SYNCHRONOUS root fallback: a park under a live
/// pending exit would drop that exit, so the async seam refuses to
/// engage there (the guard the dispatch applies).
#[test]
fn user_handler_forwarding_keeps_the_synchronous_root_fallback() {
    let root =
        std::env::temp_dir().join(format!("zio-async-fsopen-forward-{}", std::process::id()));
    std::fs::create_dir_all(root.join("zio")).expect("module root");
    std::fs::write(root.join("zio/io.zio"), ZIO_IO_SOURCE).expect("library source");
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
(require [zio/io :refer [open-file FSOpen]])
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

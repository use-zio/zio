//! The disk worker queue behind ADR-091 §3.3's asynchronous `FSOpen`:
//! real files through the SAME authorized `IoHost` open boundary the
//! synchronous bridge uses, with the ownership the ADR requires — the
//! pool only carries pure requests and pure results.
//!
//! The VM-side half (park, wait table, late disposal) is the scheduler's
//! contract and lives with it; this file proves the pool itself.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use zio_core::hostio::ScopedFsHost;
use zio_core::io::{
    AsyncFsHost, HostFsOp, HostFsOpOutcome, HostOpenOutcome, IoHost, OpenMode, StdIoHost,
};
use zio_host::disk::{DiskConfig, DiskQueue};

/// Count requests that reach the authorized filesystem host.
struct CountingHost {
    inner: Arc<dyn IoHost>,
    opened: AtomicUsize,
}

impl CountingHost {
    fn new(inner: Arc<dyn IoHost>) -> Arc<Self> {
        Arc::new(CountingHost {
            inner,
            opened: AtomicUsize::new(0),
        })
    }
    fn unwrap_stream(
        &self,
        outcome: &HostOpenOutcome,
        what: &str,
    ) -> Arc<dyn zio_core::io::HostStream> {
        match outcome {
            HostOpenOutcome::Opened { stream, .. } => Arc::clone(stream),
            HostOpenOutcome::Failed { class, message } => {
                panic!("{what}: expected an opened stream, got {class}: {message}")
            }
        }
    }
}

impl IoHost for CountingHost {
    fn print(&self, msg: &str) -> Result<(), zio_core::error::EvalError> {
        self.inner.print(msg)
    }
    fn println(&self, msg: &str) -> Result<(), zio_core::error::EvalError> {
        self.inner.println(msg)
    }
    fn read_line(&self) -> Result<String, zio_core::error::EvalError> {
        self.inner.read_line()
    }
    fn current_dir(&self) -> Result<String, zio_core::error::EvalError> {
        self.inner.current_dir()
    }
    fn read_file(&self, path: &str) -> Result<String, zio_core::error::EvalError> {
        self.inner.read_file(path)
    }
    fn write_file(&self, path: &str, data: &str) -> Result<(), zio_core::error::EvalError> {
        self.inner.write_file(path, data)
    }
    fn file_exists(&self, path: &str) -> Result<bool, zio_core::error::EvalError> {
        self.inner.file_exists(path)
    }
    fn open_file(
        &self,
        path: &str,
        mode: OpenMode,
    ) -> Result<Arc<dyn zio_core::io::HostStream>, zio_core::error::EvalError> {
        self.opened.fetch_add(1, Ordering::SeqCst);
        self.inner.open_file(path, mode)
    }
}

fn temp_root(name: &str) -> std::path::PathBuf {
    let root = std::env::temp_dir().join(format!("zio-disk-queue-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&root).expect("temp root");
    root
}

#[test]
fn queue_opens_through_the_authorized_boundary_and_reports_a_real_stream() {
    let root = temp_root("normal");
    std::fs::write(root.join("log.txt"), b"payload").expect("seed file");
    let files = zio_host::authority_file_host(&root).expect("authority host");
    let counter = CountingHost::new(files.clone());
    let queue = DiskQueue::new(counter.clone(), DiskConfig::default()).expect("queue");

    queue
        .submit_open(1, 7, "log.txt", OpenMode::Read)
        .expect("submit");
    assert!(queue.has_pending(1), "the submission is outstanding");
    queue.wait(1, Duration::from_secs(5));

    let completions = queue.poll(1);
    assert_eq!(completions.len(), 1);
    let (request, outcome) = &completions[0];
    assert_eq!(*request, 7);
    let stream = counter.unwrap_stream(outcome, "normal open");
    assert_eq!(stream.read(8).expect("read"), b"payload".to_vec());
    assert!(!queue.has_pending(1), "the polled request is finished");
    assert_eq!(counter.opened.load(Ordering::SeqCst), 1);

    // The completion carries the exact request path — the public
    // `FileStream` records it without any VM-side request registry.
    match outcome {
        HostOpenOutcome::Opened { path, .. } => assert_eq!(path, "log.txt"),
        HostOpenOutcome::Failed { .. } => panic!("the first open must succeed"),
    }

    // The SAME boundary the synchronous bridge uses: an outside path is
    // refused by the authority, and the refusal crosses the thread as a
    // typed class, not a panic.
    queue
        .submit_open(1, 8, "../escape.txt", OpenMode::Read)
        .expect("submit");
    queue.wait(1, Duration::from_secs(5));
    let (_, outcome) = &queue.poll(1)[0];
    match outcome {
        HostOpenOutcome::Failed { class, .. } => {
            assert!(
                matches!(
                    *class,
                    "capability-denied" | "invalid-input" | "artifact-unavailable"
                ),
                "an outside path is refused typed, got {class}"
            );
        }
        HostOpenOutcome::Opened { .. } => panic!("an outside path must not open"),
    }
    assert_eq!(counter.opened.load(Ordering::SeqCst), 2);
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn queue_refuses_registration_when_bounded_and_reports_it_typed() {
    let root = temp_root("bounded");
    let files = zio_host::authority_file_host(&root).expect("authority host");
    // The single worker is busy on the FIRST open long enough for the
    // test to fill the bounded channel deterministically; nothing is
    // timing dependent beyond "250 ms is far longer than the
    // submissions take".
    let slow = Arc::new(SlowHost {
        inner: files,
        first_open_delay: Duration::from_millis(250),
        first_open_gate: Mutex::new(None),
        last_opened: Mutex::new(None),
    });
    let queue = DiskQueue::new(
        slow,
        DiskConfig {
            workers: 1,
            queue_depth: 1,
            timeout: None,
        },
    )
    .expect("queue");
    // One worker is busy on the FIRST open for the whole submission
    // burst, so the queue can hold at most `queue_depth` buffered
    // requests plus the one in flight: submitting two more than that
    // guarantees a SYNCHRONOUS refusal — exactly the contract the
    // perform point needs to refuse without parking.
    let attempts = 3; // queue_depth (1) + one in flight + one over
    let mut accepted = 0usize;
    let mut refused = 0usize;
    for index in 0..attempts {
        match queue.submit_open(1, index as u64 + 1, "a.txt", OpenMode::Read) {
            Ok(()) => accepted += 1,
            Err(error) => {
                refused += 1;
                assert!(
                    error.to_string().starts_with("backend-failed"),
                    "the refusal is typed, got: {error}"
                );
            }
        }
    }
    // The burst over-fills the bounded queue, so at least one submission
    // is refused SYNCHRONOUSLY — never queued unboundedly.
    assert!(refused >= 1, "the over-capacity submission refuses");
    assert_eq!(accepted + refused, attempts);
    // A refused submission owns nothing; the accepted ones all finish.
    let mut got = 0usize;
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while got < accepted && std::time::Instant::now() < deadline {
        queue.wait(1, Duration::from_millis(50));
        got += queue.poll(1).len();
    }
    assert_eq!(got, accepted, "every accepted request finishes");
    assert!(!queue.has_pending(1));
    std::fs::remove_dir_all(&root).ok();
}

/// A host whose first open blocks briefly, so the test can fill the
/// bounded channel while the worker is busy.
struct SlowHost {
    inner: Arc<dyn IoHost>,
    first_open_delay: Duration,
    first_open_gate: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
    last_opened: Mutex<Option<Arc<dyn zio_core::io::HostStream>>>,
}

impl IoHost for SlowHost {
    fn print(&self, msg: &str) -> Result<(), zio_core::error::EvalError> {
        self.inner.print(msg)
    }
    fn println(&self, msg: &str) -> Result<(), zio_core::error::EvalError> {
        self.inner.println(msg)
    }
    fn read_line(&self) -> Result<String, zio_core::error::EvalError> {
        self.inner.read_line()
    }
    fn current_dir(&self) -> Result<String, zio_core::error::EvalError> {
        self.inner.current_dir()
    }
    fn read_file(&self, path: &str) -> Result<String, zio_core::error::EvalError> {
        self.inner.read_file(path)
    }
    fn write_file(&self, path: &str, data: &str) -> Result<(), zio_core::error::EvalError> {
        self.inner.write_file(path, data)
    }
    fn file_exists(&self, path: &str) -> Result<bool, zio_core::error::EvalError> {
        self.inner.file_exists(path)
    }
    fn open_file(
        &self,
        path: &str,
        mode: OpenMode,
    ) -> Result<Arc<dyn zio_core::io::HostStream>, zio_core::error::EvalError> {
        if let Some(gate) = self.first_open_gate.lock().unwrap().take() {
            gate.recv_timeout(Duration::from_secs(5))
                .expect("release open");
        }
        std::thread::sleep(self.first_open_delay);
        let stream = self.inner.open_file(path, mode)?;
        *self.last_opened.lock().unwrap() = Some(Arc::clone(&stream));
        Ok(stream)
    }
}

#[test]
fn composed_script_host_still_serves_the_synchronous_face() {
    // The launcher composes ScopedFsHost(StdIoHost, authority host); the
    // async backend rides the same authorized host, so the synchronous
    // face is untouched by installing the queue.
    let root = temp_root("sync-face");
    std::fs::write(root.join("x.txt"), b"sync").expect("seed file");
    let files = zio_host::authority_file_host(&root).expect("authority host");
    let host = ScopedFsHost::new(Arc::new(StdIoHost), files.clone());
    let stream = host.open_file("x.txt", OpenMode::Read).expect("sync open");
    assert_eq!(stream.read(8).expect("read"), b"sync".to_vec());
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn queue_expiry_closes_the_abandoned_stream_without_publishing_it() {
    let root = temp_root("expiry");
    std::fs::write(root.join("late.txt"), b"late").expect("seed file");
    let files = zio_host::authority_file_host(&root).expect("authority host");
    let (release, gate) = std::sync::mpsc::sync_channel(1);
    let slow = Arc::new(SlowHost {
        inner: files,
        first_open_delay: Duration::ZERO,
        first_open_gate: Mutex::new(Some(gate)),
        last_opened: Mutex::new(None),
    });
    let queue = DiskQueue::new(
        slow.clone(),
        DiskConfig {
            workers: 1,
            queue_depth: 4,
            timeout: Some(Duration::from_millis(30)),
        },
    )
    .expect("queue");
    queue
        .submit_open(1, 1, "late.txt", OpenMode::Read)
        .expect("submit");
    std::thread::sleep(Duration::from_millis(80));
    assert_eq!(
        queue.poll_expired(1),
        vec![1],
        "the deadline is reported once"
    );
    assert_eq!(
        queue.poll_expired(1).len(),
        0,
        "an expiry is never re-reported"
    );
    // The abandoned request no longer blocks the driver...
    assert!(!queue.has_pending(1));
    release.send(()).unwrap();
    // The worker — seeing the request unclaimed after the expiry —
    // closes the descriptor itself instead of publishing a result no
    // pump will ever take.
    // With one worker, the second request cannot finish before the late close.
    queue
        .submit_open(2, 2, "missing.txt", OpenMode::Read)
        .unwrap();
    queue.wait(2, Duration::from_secs(5));
    assert_eq!(queue.poll(2).len(), 1);
    assert!(
        slow.last_opened
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .is_closed()
    );
    assert_eq!(
        queue.poll(1).len(),
        0,
        "the late result was disposed, not published"
    );
    queue.shutdown();
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn queue_teardown_joins_workers_and_refuses_further_work() {
    let root = temp_root("teardown");
    std::fs::write(root.join("t.txt"), b"teardown").expect("seed file");
    let files = zio_host::authority_file_host(&root).expect("authority host");
    let queue = DiskQueue::new(files, DiskConfig::default()).expect("queue");
    queue
        .submit_open(1, 1, "t.txt", OpenMode::Read)
        .expect("submit");
    queue.wait(1, Duration::from_secs(5));
    assert_eq!(queue.poll(1).len(), 1);
    // Teardown joins every worker: when it returns, no pool thread is
    // alive, and the queue refuses further work instead of pretending.
    queue.shutdown();
    let error = queue
        .submit_open(1, 2, "t.txt", OpenMode::Read)
        .err()
        .expect("a torn-down queue refuses submissions");
    assert!(error.to_string().starts_with("backend-failed"));
    std::fs::remove_dir_all(&root).ok();
}

// ── The booking contract ────────────────────────────────────────────
//
// A request stays BOOKED from its submission until its completion is
// CONSUMED. These tests pin the races a direct-source implementation
// got wrong:
//
// - the worker removed the pending entry BEFORE it published the
//   result, so a driver that drained the completions and then asked
//   whether work was outstanding could see NEITHER and give up;
// - a request whose descriptor was abandoned (expired, reconciled, or
//   settled by a teardown) could leak.
//
// The gate makes every interleaving deterministic: the test decides
// exactly when a worker's open proceeds.

/// A gate the test opens to let the workers' opens proceed.
#[derive(Default)]
struct Gate {
    open: Mutex<bool>,
    cv: Condvar,
}

impl Gate {
    /// Wait until the test opens the gate.
    fn arrive(&self) {
        let mut open = self.open.lock().unwrap();
        while !*open {
            open = self.cv.wait(open).unwrap();
        }
    }
    /// Let every waiting open proceed.
    fn release(&self) {
        let mut open = self.open.lock().unwrap();
        *open = true;
        self.cv.notify_all();
    }
}

/// A host whose every open waits at the gate, and which records the
/// streams it opened so the test can assert they were closed.
struct GatedHost {
    inner: Arc<dyn IoHost>,
    gate: Arc<Gate>,
    opened: Mutex<Vec<Arc<dyn zio_core::io::HostStream>>>,
}

impl GatedHost {
    fn new(inner: Arc<dyn IoHost>, gate: Arc<Gate>) -> Arc<Self> {
        Arc::new(GatedHost {
            inner,
            gate,
            opened: Mutex::new(Vec::new()),
        })
    }
    /// Every stream this host opened, in order.
    fn streams(&self) -> Vec<Arc<dyn zio_core::io::HostStream>> {
        self.opened.lock().unwrap().clone()
    }
}

impl IoHost for GatedHost {
    fn print(&self, msg: &str) -> Result<(), zio_core::error::EvalError> {
        self.inner.print(msg)
    }
    fn println(&self, msg: &str) -> Result<(), zio_core::error::EvalError> {
        self.inner.println(msg)
    }
    fn read_line(&self) -> Result<String, zio_core::error::EvalError> {
        self.inner.read_line()
    }
    fn current_dir(&self) -> Result<String, zio_core::error::EvalError> {
        self.inner.current_dir()
    }
    fn read_file(&self, path: &str) -> Result<String, zio_core::error::EvalError> {
        self.inner.read_file(path)
    }
    fn write_file(&self, path: &str, data: &str) -> Result<(), zio_core::error::EvalError> {
        self.inner.write_file(path, data)
    }
    fn file_exists(&self, path: &str) -> Result<bool, zio_core::error::EvalError> {
        self.inner.file_exists(path)
    }
    fn open_file(
        &self,
        path: &str,
        mode: OpenMode,
    ) -> Result<Arc<dyn zio_core::io::HostStream>, zio_core::error::EvalError> {
        self.gate.arrive();
        let stream = self.inner.open_file(path, mode)?;
        self.opened.lock().unwrap().push(Arc::clone(&stream));
        Ok(stream)
    }
}

#[test]
fn queue_keeps_a_request_booked_until_its_completion_is_consumed() {
    // The liveness contract: a request stays booked from its
    // submission until its completion is CONSUMED. A driver that
    // drains the completions and then asks whether work is outstanding
    // can therefore never see neither a request nor its result — the
    // window the direct-source implementation lost.
    let root = temp_root("booking");
    std::fs::write(root.join("log.txt"), b"payload").expect("seed file");
    let files = zio_host::authority_file_host(&root).expect("authority host");
    let gate = Arc::new(Gate::default());
    let host = GatedHost::new(files, Arc::clone(&gate));
    let queue = DiskQueue::new(
        host,
        DiskConfig {
            workers: 1,
            queue_depth: 4,
            timeout: None,
        },
    )
    .expect("queue");

    queue
        .submit_open(1, 7, "log.txt", OpenMode::Read)
        .expect("submit");
    // In flight: the request is booked and no result exists yet.
    assert!(queue.has_pending(1), "the submitted request is booked");
    assert!(
        queue.poll(1).is_empty(),
        "nothing is delivered before the open finishes"
    );

    gate.release();
    queue.wait(1, Duration::from_secs(5));

    // PUBLISHED: the result is visible, and the request is STILL
    // booked — this is the invariant the old worker violated by
    // removing the pending entry before it published.
    assert!(
        queue.has_pending(1),
        "a published completion keeps its request booked until it is consumed"
    );

    // CONSUMED: the completion is taken and the request stops being
    // booked, so it stops counting against the driver's block.
    let completions = queue.poll(1);
    assert_eq!(completions.len(), 1);
    assert_eq!(completions[0].0, 7);
    assert!(
        !queue.has_pending(1),
        "a consumed request is not outstanding"
    );
    queue.shutdown();
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn queue_discards_a_reconciled_completion_and_closes_its_descriptor() {
    // A cancellation that never reached the backend drops the request:
    // the completion that already landed is discarded and its
    // descriptor closed OUTSIDE the lock, so nothing leaks.
    let root = temp_root("reconcile");
    std::fs::write(root.join("r.txt"), b"payload").expect("seed file");
    let files = zio_host::authority_file_host(&root).expect("authority host");
    let gate = Arc::new(Gate::default());
    let host = GatedHost::new(files, Arc::clone(&gate));
    let queue = DiskQueue::new(
        host.clone(),
        DiskConfig {
            workers: 1,
            queue_depth: 4,
            timeout: None,
        },
    )
    .expect("queue");

    queue
        .submit_open(1, 7, "r.txt", OpenMode::Read)
        .expect("submit");
    gate.release();
    queue.wait(1, Duration::from_secs(5));
    assert!(queue.has_pending(1), "the completion is published");

    // The wait is gone: the request is not live any more.
    queue.reconcile(1, &[]);
    assert!(
        queue.poll(1).is_empty(),
        "a reconciled completion is discarded, never delivered"
    );
    assert!(
        !queue.has_pending(1),
        "a reconciled request is not outstanding"
    );
    let streams = host.streams();
    assert_eq!(streams.len(), 1, "the open really happened");
    assert!(
        streams[0].is_closed(),
        "the abandoned descriptor is closed, not leaked"
    );
    queue.shutdown();
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn queue_settles_every_accepted_request_when_the_pool_shuts_down() {
    // A teardown must not orphan a wait: every request the pool
    // ACCEPTED gets a terminal outcome, so the VM thread can resolve
    // the wait it parked on.
    let root = temp_root("shutdown-settle");
    std::fs::write(root.join("t.txt"), b"payload").expect("seed file");
    let files = zio_host::authority_file_host(&root).expect("authority host");
    let gate = Arc::new(Gate::default());
    let host = GatedHost::new(files, Arc::clone(&gate));
    let queue = DiskQueue::new(
        host.clone(),
        DiskConfig {
            workers: 1,
            queue_depth: 4,
            timeout: None,
        },
    )
    .expect("queue");

    // Request 1 goes to the worker (it blocks at the gate); request 2
    // stays buffered in the bounded channel.
    queue
        .submit_open(1, 1, "t.txt", OpenMode::Read)
        .expect("submit");
    queue
        .submit_open(1, 2, "t.txt", OpenMode::Read)
        .expect("submit");

    // The teardown runs on its own thread: it closes the pool while the
    // worker still holds request 1 at the gate, then joins the worker.
    let teardown = {
        let queue = Arc::clone(&queue);
        std::thread::spawn(move || queue.shutdown())
    };
    // The closed-pool refusal is the proof that the teardown has set
    // its flag: a submission into a torn-down pool never keeps a
    // sender alive, so it is refused instead of being queued for a
    // worker that will never run. A probe lands under a scratch owner,
    // so it never touches the assertions below.
    let mut attempt = 0u64;
    loop {
        attempt += 1;
        match queue.submit_open(99, attempt, "t.txt", OpenMode::Read) {
            Ok(()) => std::thread::sleep(Duration::from_millis(5)),
            Err(error) if error.to_string().contains("not running") => break,
            // The bounded queue can refuse the probe before the pool
            // closes; retry until the teardown's refusal appears.
            Err(_) => std::thread::yield_now(),
        }
    }
    // Now the worker may finish: the pool is closed, so it disposes
    // the request it holds instead of publishing it.
    gate.release();
    teardown.join().expect("teardown");

    // Both accepted requests get a terminal outcome: the pool owes the
    // VM thread one per request it accepted.
    let completions = queue.poll(1);
    let mut requests: Vec<u64> = completions.iter().map(|(request, _)| *request).collect();
    requests.sort_unstable();
    assert_eq!(requests, vec![1, 2], "every accepted request is settled");
    for (_, outcome) in &completions {
        match outcome {
            HostOpenOutcome::Failed { class, .. } => assert_eq!(
                *class, "backend-failed",
                "a settled request is refused, typed"
            ),
            HostOpenOutcome::Opened { .. } => {
                panic!("a request the pool closed must not deliver a stream")
            }
        }
    }
    assert!(
        !queue.has_pending(1),
        "a settled request stops counting against the driver's block"
    );
    // No descriptor leaks: every stream the pool opened was closed.
    for stream in host.streams() {
        assert!(stream.is_closed(), "no descriptor may leak past a teardown");
    }
    std::fs::remove_dir_all(&root).ok();
}

// ── The NON-open FS lane ────────────────────────────────────────────
//
// The path operations and the file stream's read/write ride the SAME
// bounded pool as the open. These tests pin the lane's own contract:
//
// - the path operations go through the SAME authorized host the
//   synchronous bridge calls — the capability check only moved threads;
// - the read/write carry an ALREADY-AUTHORIZED stream handle, and the
//   bytes really move;
// - a request that was ABANDONED while it still sat in the queue never
//   reaches the host: a queued mutation must not happen at all;
// - an unrelated op is never disturbed by the lane.

/// A host that records every FS-op call it serves, so a test can prove
/// which operations reached the authorized boundary.
struct RecordingHost {
    inner: Arc<dyn IoHost>,
    calls: Mutex<Vec<String>>,
}

impl RecordingHost {
    fn new(inner: Arc<dyn IoHost>) -> Arc<Self> {
        Arc::new(RecordingHost {
            inner,
            calls: Mutex::new(Vec::new()),
        })
    }
    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
    fn record(&self, call: &str) {
        self.calls.lock().unwrap().push(call.to_string());
    }
}

impl IoHost for RecordingHost {
    fn print(&self, msg: &str) -> Result<(), zio_core::error::EvalError> {
        self.inner.print(msg)
    }
    fn println(&self, msg: &str) -> Result<(), zio_core::error::EvalError> {
        self.inner.println(msg)
    }
    fn read_line(&self) -> Result<String, zio_core::error::EvalError> {
        self.inner.read_line()
    }
    fn current_dir(&self) -> Result<String, zio_core::error::EvalError> {
        self.inner.current_dir()
    }
    fn read_file(&self, path: &str) -> Result<String, zio_core::error::EvalError> {
        self.inner.read_file(path)
    }
    fn write_file(&self, path: &str, data: &str) -> Result<(), zio_core::error::EvalError> {
        self.inner.write_file(path, data)
    }
    fn file_exists(&self, path: &str) -> Result<bool, zio_core::error::EvalError> {
        self.inner.file_exists(path)
    }
    fn open_file(
        &self,
        path: &str,
        mode: OpenMode,
    ) -> Result<Arc<dyn zio_core::io::HostStream>, zio_core::error::EvalError> {
        self.record(&format!("open {path}"));
        self.inner.open_file(path, mode)
    }
    fn stat_path(&self, path: &str) -> Result<zio_core::io::EntryMeta, zio_core::error::EvalError> {
        self.record(&format!("stat {path}"));
        self.inner.stat_path(path)
    }
    fn list_dir(&self, path: &str) -> Result<Vec<String>, zio_core::error::EvalError> {
        self.record(&format!("list {path}"));
        self.inner.list_dir(path)
    }
    fn make_dir(&self, path: &str, recursive: bool) -> Result<(), zio_core::error::EvalError> {
        self.record(&format!("mkdir {path}"));
        self.inner.make_dir(path, recursive)
    }
    fn remove_path(&self, path: &str, recursive: bool) -> Result<(), zio_core::error::EvalError> {
        self.record(&format!("remove {path}"));
        self.inner.remove_path(path, recursive)
    }
    fn rename_path(&self, from: &str, to: &str) -> Result<(), zio_core::error::EvalError> {
        self.record(&format!("rename {from} -> {to}"));
        self.inner.rename_path(from, to)
    }
}

/// The path operations ride the same queue and reach the SAME
/// authorized host: the capability check only moved threads.
#[test]
fn queue_serves_the_path_operations_through_the_authorized_boundary() {
    let root = temp_root("fs-ops");
    std::fs::write(root.join("a.txt"), b"payload").expect("seed file");
    let files = zio_host::authority_file_host(&root).expect("authority host");
    let host = RecordingHost::new(files);
    let queue = DiskQueue::new(host.clone(), DiskConfig::default()).expect("queue");

    queue
        .submit_op(
            1,
            1,
            HostFsOp::Stat {
                path: "a.txt".into(),
            },
        )
        .expect("submit stat");
    queue
        .submit_op(
            1,
            2,
            HostFsOp::Exists {
                path: "a.txt".into(),
            },
        )
        .expect("submit exists");
    queue
        .submit_op(
            1,
            3,
            HostFsOp::Exists {
                path: "gone.txt".into(),
            },
        )
        .expect("submit missing exists");
    queue
        .submit_op(
            1,
            4,
            HostFsOp::MakeDir {
                path: "sub".into(),
                recursive: true,
            },
        )
        .expect("submit mkdir");
    queue
        .submit_op(1, 5, HostFsOp::ListDir { path: ".".into() })
        .expect("submit list");
    queue.wait(1, Duration::from_secs(5));

    let mut completions = Vec::new();
    while completions.len() < 5 {
        queue.wait(1, Duration::from_secs(5));
        let batch = queue.poll_ops(1);
        assert!(!batch.is_empty(), "timed out with FS ops still pending");
        completions.extend(batch);
    }
    assert_eq!(completions.len(), 5, "every FS op completed");
    let mut by_request: std::collections::HashMap<u64, HostFsOpOutcome> =
        completions.into_iter().collect();
    match by_request.remove(&1).expect("stat") {
        HostFsOpOutcome::Stat(meta) => {
            assert_eq!(meta.size, 7, "the stat reports the real size");
        }
        other => panic!("the stat must report metadata, got {other:?}"),
    }
    assert!(
        matches!(by_request.remove(&2), Some(HostFsOpOutcome::Exists(true))),
        "an existing path answers true"
    );
    assert!(
        matches!(by_request.remove(&3), Some(HostFsOpOutcome::Exists(false))),
        "a missing path answers false, not a refusal"
    );
    assert!(
        matches!(by_request.remove(&4), Some(HostFsOpOutcome::Done)),
        "the mkdir succeeded"
    );
    match by_request.remove(&5).expect("list") {
        HostFsOpOutcome::ListDir(names) => {
            assert!(names.contains(&"a.txt".to_string()), "the listing is real");
        }
        other => panic!("the list must report names, got {other:?}"),
    }
    assert!(!queue.has_pending(1), "the consumed requests are settled");
    // The operations really reached the authorized host.
    let calls = host.calls();
    assert!(calls.iter().any(|call| call == "stat a.txt"));
    assert!(calls.iter().any(|call| call == "mkdir sub"));
    queue.shutdown();
    std::fs::remove_dir_all(&root).ok();
}

/// A path operation the host refuses crosses the thread as a TYPED
/// class — the same class the synchronous bridge raises.
#[test]
fn queue_reports_a_refused_path_operation_typed() {
    let root = temp_root("fs-refusal");
    let files = zio_host::authority_file_host(&root).expect("authority host");
    let queue = DiskQueue::new(files, DiskConfig::default()).expect("queue");
    queue
        .submit_op(
            1,
            1,
            HostFsOp::Stat {
                path: "missing.txt".into(),
            },
        )
        .expect("submit");
    queue.wait(1, Duration::from_secs(5));
    let completions = queue.poll_ops(1);
    assert_eq!(completions.len(), 1);
    match &completions[0].1 {
        HostFsOpOutcome::Failed { class, message } => {
            assert_eq!(*class, "artifact-unavailable", "the refusal is typed");
            assert!(!message.is_empty(), "the refusal carries its detail");
        }
        other => panic!("a missing path must refuse, got {other:?}"),
    }
    queue.shutdown();
    std::fs::remove_dir_all(&root).ok();
}

/// The read/write carry an ALREADY-AUTHORIZED stream handle: the bytes
/// really move, and the handle is the capability.
#[test]
fn queue_moves_bytes_through_the_authorized_stream_handle() {
    let root = temp_root("fs-stream");
    let files = zio_host::authority_file_host(&root).expect("authority host");
    let queue = DiskQueue::new(files, DiskConfig::default()).expect("queue");
    let stream = queue_host_stream(&root);

    queue
        .submit_op(
            1,
            1,
            HostFsOp::Write {
                stream: stream.clone(),
                bytes: b"hello".to_vec(),
                timeout: None,
            },
        )
        .expect("submit write");
    queue.wait(1, Duration::from_secs(5));
    let completions = queue.poll_ops(1);
    assert_eq!(completions.len(), 1);
    match &completions[0].1 {
        HostFsOpOutcome::Write(written) => assert_eq!(*written, 5),
        other => panic!("the write must report its count, got {other:?}"),
    }
    assert_eq!(
        std::fs::read(root.join("s.txt")).expect("written bytes"),
        b"hello"
    );

    // The same handle reads the bytes back — rewind to the start first.
    stream
        .seek(zio_core::io::StreamPos::Start(0))
        .expect("rewind before read");
    queue
        .submit_op(
            1,
            2,
            HostFsOp::Read {
                stream: stream.clone(),
                max_bytes: 16,
                timeout: None,
            },
        )
        .expect("submit read");
    queue.wait(1, Duration::from_secs(5));
    let completions = queue.poll_ops(1);
    assert_eq!(completions.len(), 1);
    match &completions[0].1 {
        HostFsOpOutcome::Read(bytes) => assert_eq!(bytes, b"hello"),
        other => panic!("the read must report its bytes, got {other:?}"),
    }
    queue.shutdown();
    std::fs::remove_dir_all(&root).ok();
}

/// A real authorized stream over the temp root, opened through the same
/// authority the pool's worker uses.
fn queue_host_stream(root: &std::path::Path) -> Arc<dyn zio_core::io::HostStream> {
    let files = zio_host::authority_file_host(root).expect("authority host");
    files
        .open_file("s.txt", OpenMode::ReadWrite)
        .expect("open the stream")
}

/// The lane's cancellation contract: a request ABANDONED while it still
/// sat in the queue never reaches the host. A queued mutation must not
/// happen at all — the cancellation promised it would not.
#[test]
fn queue_drops_a_cancelled_queued_mutation_before_it_reaches_the_host() {
    let root = temp_root("fs-cancel");
    std::fs::write(root.join("target.txt"), b"original").expect("seed file");
    let files = zio_host::authority_file_host(&root).expect("authority host");
    let gate = Arc::new(Gate::default());
    // The FIRST request holds the single worker at the gate; the second
    // — the mutation under test — stays buffered in the channel.
    let host = GatedHost::new(files, Arc::clone(&gate));
    let queue = DiskQueue::new(
        host.clone(),
        DiskConfig {
            workers: 1,
            queue_depth: 4,
            timeout: None,
        },
    )
    .expect("queue");

    queue
        .submit_open(1, 1, "target.txt", OpenMode::Read)
        .expect("submit the gating open");
    queue
        .submit_op(
            1,
            2,
            HostFsOp::Remove {
                path: "target.txt".into(),
                recursive: false,
            },
        )
        .expect("submit the queued mutation");

    // The queued mutation is cancelled: the VM thread stops owning it.
    // The live open keeps its booking, so the owner still has work.
    queue.reconcile(1, &[1]);
    assert!(queue.has_pending(1), "the live open is still outstanding");

    // Let the worker through: it takes the queued mutation next and MUST
    // find it unclaimed — the file must survive untouched.
    gate.release();
    queue.wait(1, Duration::from_secs(5));
    let completions = queue.poll_ops(1);
    assert!(
        completions.is_empty(),
        "a cancelled request never publishes a completion"
    );
    let opens = queue.poll(1);
    assert_eq!(opens.len(), 1, "the live open still completes");
    assert!(
        !queue.has_pending(1),
        "after consuming the live open nothing is outstanding"
    );
    assert!(
        root.join("target.txt").exists(),
        "a cancelled queued removal never reaches the filesystem"
    );
    assert_eq!(
        std::fs::read(root.join("target.txt")).expect("the file survives"),
        b"original"
    );
    queue.shutdown();
    std::fs::remove_dir_all(&root).ok();
}

/// An EXPIRED request that still sits in the queue never reaches the
/// host either — the deadline is the same promise the reconciliation
/// makes.
#[test]
fn queue_drops_an_expired_queued_mutation_before_it_reaches_the_host() {
    let root = temp_root("fs-expiry");
    std::fs::write(root.join("target.txt"), b"original").expect("seed file");
    let files = zio_host::authority_file_host(&root).expect("authority host");
    let gate = Arc::new(Gate::default());
    let host = GatedHost::new(files, Arc::clone(&gate));
    let queue = DiskQueue::new(
        host.clone(),
        DiskConfig {
            workers: 1,
            queue_depth: 4,
            timeout: Some(Duration::from_millis(30)),
        },
    )
    .expect("queue");

    queue
        .submit_open(1, 1, "target.txt", OpenMode::Read)
        .expect("submit the gating open");
    queue
        .submit_op(
            1,
            2,
            HostFsOp::Remove {
                path: "target.txt".into(),
                recursive: false,
            },
        )
        .expect("submit the queued mutation");
    std::thread::sleep(Duration::from_millis(80));
    assert_eq!(
        queue.poll_expired(1).len(),
        2,
        "both requests passed their deadline"
    );

    gate.release();
    queue.wait(1, Duration::from_secs(5));
    assert!(
        root.join("target.txt").exists(),
        "an expired queued removal never reaches the filesystem"
    );
    queue.shutdown();
    std::fs::remove_dir_all(&root).ok();
}

/// The two lanes are independent: a completion of one is never taken by
/// the other, and each is CONSUMED exactly once.
#[test]
fn queue_keeps_the_open_lane_and_the_fs_lane_apart() {
    let root = temp_root("fs-lanes");
    std::fs::write(root.join("a.txt"), b"payload").expect("seed file");
    let files = zio_host::authority_file_host(&root).expect("authority host");
    let queue = DiskQueue::new(files, DiskConfig::default()).expect("queue");
    queue
        .submit_open(1, 1, "a.txt", OpenMode::Read)
        .expect("submit open");
    queue
        .submit_op(
            1,
            2,
            HostFsOp::Exists {
                path: "a.txt".into(),
            },
        )
        .expect("submit exists");
    // Wait until both independent lanes have delivered their completion: a
    // single `wait` returns as soon as either lane finishes, so under load
    // the second lane may still be in flight.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut opens = Vec::new();
    let mut ops = Vec::new();
    while (opens.is_empty() || ops.is_empty()) && std::time::Instant::now() < deadline {
        opens.extend(queue.poll(1));
        ops.extend(queue.poll_ops(1));
        if opens.is_empty() || ops.is_empty() {
            queue.wait(1, Duration::from_millis(50));
        }
    }

    // The open lane yields ONLY the open; the FS lane yields ONLY the FS
    // op. A mixed poll would deliver an op under the wrong identity.
    assert_eq!(opens.len(), 1);
    assert_eq!(opens[0].0, 1);
    assert_eq!(ops.len(), 1);
    assert_eq!(ops[0].0, 2);
    assert!(queue.poll(1).is_empty(), "a completion is consumed once");
    assert!(
        queue.poll_ops(1).is_empty(),
        "a completion is consumed once"
    );
    queue.shutdown();
    std::fs::remove_dir_all(&root).ok();
}

/// A teardown settles the FS-op lane too: a request the pool ACCEPTED
/// gets a terminal refusal, so the VM thread never waits forever.
#[test]
fn queue_settles_the_fs_lane_when_the_pool_shuts_down() {
    let root = temp_root("fs-shutdown");
    let files = zio_host::authority_file_host(&root).expect("authority host");
    let queue = DiskQueue::new(files, DiskConfig::default()).expect("queue");
    queue
        .submit_op(
            1,
            1,
            HostFsOp::Stat {
                path: "a.txt".into(),
            },
        )
        .expect("submit");
    queue.shutdown();
    let completions = queue.poll_ops(1);
    assert_eq!(completions.len(), 1, "the accepted request is settled");
    match &completions[0].1 {
        HostFsOpOutcome::Failed { class, .. } => assert_eq!(
            *class, "backend-failed",
            "a settled request is refused, typed"
        ),
        other => panic!("a request the pool closed must not deliver, got {other:?}"),
    }
    assert!(!queue.has_pending(1));
    std::fs::remove_dir_all(&root).ok();
}

//! ADR-091 §3.3 / ADR-092 L1: the bounded blocking pool that offloads
//! `FSOpen` from the VM thread.
//!
//! Ownership is split exactly as the ADR requires:
//!
//! - the VM thread submits a PURE request `(owner, request, path, mode)`
//!   under the identity it minted, then alone decides completion or
//!   disposal;
//! - the workers own nothing but that request and the
//!   authority-checked result — no GC handle, no Zio value, no
//!   continuation ever crosses a thread;
//! - a completion carries only `(owner, request, HostOpenOutcome)`, so
//!   no Zio value ever crosses the thread boundary.
//!
//! The pool starts LAZILY: constructing the queue creates no thread, so
//! a plain CLI invocation that never suspends on a scheduler fiber pays
//! nothing. The first `submit_open` starts the fixed worker set.
//!
//! The authority boundary is unchanged: the worker calls the same
//! `IoHost::open_file` the synchronous bridge calls — the authorized
//! file host's `openat` boundary still decides, only its thread moved.
//!
//! THE BOOKING is the pool's liveness contract. A request stays booked
//! from its submission until its completion is CONSUMED by the VM
//! thread, so the driver — which drains the completions and then asks
//! whether work is still outstanding — can never see neither a request
//! nor its result. The worker therefore never drops the booking before
//! it publishes: the claim and the publication are ONE critical
//! section, and the descriptor of an abandoned request is closed
//! OUTSIDE the lock, by whoever can prove nobody will take it.

use std::collections::{HashMap, VecDeque};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use zio_core::error::EvalError;
use zio_core::io::{AsyncFsHost, HostFsOp, HostFsOpOutcome, HostOpenOutcome, IoHost, OpenMode};

/// The refusal a torn-down pool gives every submission.
const NOT_RUNNING: &str = "the disk worker pool is not running";
/// The refusal a saturated queue gives.
const QUEUE_FULL: &str = "the disk worker queue is full";
/// Defaults chosen for a normal launcher: a small fixed pool (disk
/// latency dominates, so more threads stop helping quickly), a bounded
/// pending queue so a runaway program cannot grow it without limit, and
/// no default deadline (a normal request either finishes or fails).
#[derive(Clone, Copy, Debug)]
pub struct DiskConfig {
    /// Worker threads. Zero is treated as one.
    pub workers: usize,
    /// Queued (not yet running) requests before a submission is refused.
    pub queue_depth: usize,
    /// Per-request deadline. `None` leaves the wait unbounded. The
    /// deadline covers every FS request the pool serves — the open and
    /// the path/stream operations alike.
    pub timeout: Option<Duration>,
}

impl Default for DiskConfig {
    fn default() -> Self {
        let workers = std::thread::available_parallelism()
            .map(|n| n.get().min(4))
            .unwrap_or(2);
        DiskConfig {
            workers,
            queue_depth: 64,
            timeout: None,
        }
    }
}
/// WHAT a job does. The queue's ownership machinery — the booking, the
/// liveness rule, the bounded hand-off — does not depend on this
/// payload: a generalized FS op adds a variant here and an arm in
/// [`run_job`], and the ownership contract below stays as it is.
enum Op {
    /// The `FSOpen` request: open `path` in `mode`.
    Open { path: String, mode: OpenMode },
    /// Any other FS request — the path operations and the file stream's
    /// read/write. Pure host data: paths, bytes and the ALREADY
    /// authorized stream handle (the handle is the capability; the
    /// worker only moves bytes through it).
    Fs(HostFsOp),
}

/// Which completion a booked request will produce. The booking records
/// it so a teardown can settle each request with the refusal its own
/// lane expects.
#[derive(Clone, Copy, PartialEq, Eq)]
enum OpKind {
    Open,
    Fs,
}

/// One queued request: the pure identity it was booked under, plus the
/// work it names.
struct Job {
    owner: u64,
    request: u64,
    op: Op,
}

/// One finished request — pure host data.
enum Completion {
    Open(HostOpenOutcome),
    Fs(HostFsOpOutcome),
}

struct Done {
    owner: u64,
    request: u64,
    completion: Completion,
}

#[derive(Default)]
struct State {
    /// (owner, request) the VM thread still owns: submitted, and not
    /// yet CONSUMED (polled) or abandoned (expired/reconciled). The
    /// entry survives the publication of the result — it is what
    /// `has_pending` reports and what the worker's claim checks. The
    /// value says which completion the request will produce.
    pending: HashMap<(u64, u64), OpKind>,
    /// (owner, request) → deadline, for `poll_expired`.
    deadlines: HashMap<(u64, u64), Instant>,
    /// Finished, waiting for the VM thread to poll them.
    done: VecDeque<Done>,
    /// The ONLY sender of the request channel. It lives in the state,
    /// so a submission and a teardown share one critical section: no
    /// clone of it ever escapes, and a torn-down pool can never be kept
    /// alive (nor a worker kept waiting) by a submission in flight.
    tx: Option<SyncSender<Job>>,
    /// Live workers. The pool is up once this reaches the configured
    /// size; a spawn failure that leaves NO worker leaves the pool
    /// unstarted, so a later submission may retry instead of booking
    /// work nothing will ever run.
    workers: usize,
    /// The workers' join handles, taken by the teardown.
    handles: Vec<std::thread::JoinHandle<()>>,
    shutdown: bool,
    /// The scheduler's wake handle, shared with the network substrate
    /// so ONE signal serves both queues.
    wake: Option<Arc<zio_core::io::IoWake>>,
}

impl State {
    /// Book the request and hand it to the workers in ONE critical
    /// section. The worker may only claim a request that is already
    /// booked, so the booking must precede the hand-off — and a
    /// refused hand-off must leave no booking behind.
    fn submit(
        &mut self,
        key: (u64, u64),
        job: Job,
        kind: OpKind,
        timeout: Option<Duration>,
    ) -> Result<(), &'static str> {
        if self.shutdown {
            return Err(NOT_RUNNING);
        }
        self.pending.insert(key, kind);
        if let Some(timeout) = timeout {
            self.deadlines.insert(key, Instant::now() + timeout);
        }
        let sent = match self.tx.as_ref() {
            Some(sender) => sender.try_send(job),
            None => Err(TrySendError::Disconnected(job)),
        };
        match sent {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_)) => {
                self.pending.remove(&key);
                self.deadlines.remove(&key);
                Err(QUEUE_FULL)
            }
            Err(TrySendError::Disconnected(_)) => {
                self.pending.remove(&key);
                self.deadlines.remove(&key);
                Err(NOT_RUNNING)
            }
        }
    }

    /// Take a published completion for `key`, if there is one, so the
    /// caller can dispose its descriptor OUTSIDE the lock.
    fn take_done(&mut self, key: (u64, u64)) -> Option<Completion> {
        let index = self
            .done
            .iter()
            .position(|done| (done.owner, done.request) == key)?;
        Some(
            self.done
                .remove(index)
                .expect("the index is in range")
                .completion,
        )
    }
}

/// The host's asynchronous FS backend: a lazily started bounded pool
/// over the authorized `IoHost` open boundary.
pub struct DiskQueue {
    host: Arc<dyn IoHost>,
    config: DiskConfig,
    receiver: Arc<Mutex<Receiver<Job>>>,
    shared: Arc<(Mutex<State>, Condvar)>,
}

impl DiskQueue {
    /// Build the queue WITHOUT starting any thread. `host` is the
    /// authorized file host — the same one the synchronous bridge uses.
    pub fn new(host: Arc<dyn IoHost>, config: DiskConfig) -> Result<Arc<Self>, EvalError> {
        if config.queue_depth == 0 {
            return Err(EvalError::custom(
                "invalid-input: the disk queue needs a non-zero depth",
            ));
        }
        let (tx, rx) = sync_channel(config.queue_depth);
        let state = State {
            tx: Some(tx),
            ..State::default()
        };
        Ok(Arc::new(DiskQueue {
            host,
            config,
            receiver: Arc::new(Mutex::new(rx)),
            shared: Arc::new((Mutex::new(state), Condvar::new())),
        }))
    }

    /// Book one request and hand it to the workers. The booking and the
    /// hand-off share ONE critical section, so a refused hand-off
    /// leaves no booking behind and the worker can only claim a request
    /// that is already booked.
    fn book(&self, key: (u64, u64), job: Job, kind: OpKind) -> Result<(), EvalError> {
        let (lock, _) = &*self.shared;
        let mut state = lock.lock().unwrap_or_else(|poison| poison.into_inner());
        state
            .submit(key, job, kind, self.config.timeout)
            .map_err(|message| EvalError::custom(format!("backend-failed: {message}")))
    }

    /// Take every finished completion of `owner` that belongs to the
    /// `kind` lane. A completion of the OTHER lane is left in place —
    /// the two lanes are drained independently, and a completion is
    /// CONSUMED exactly once.
    fn take_completions(&self, owner: u64, kind: OpKind) -> Vec<(u64, Completion)> {
        let (lock, _) = &*self.shared;
        let mut state = lock.lock().unwrap_or_else(|poison| poison.into_inner());
        let mut out = Vec::new();
        let mut index = 0;
        while index < state.done.len() {
            let done = &state.done[index];
            if done.owner != owner || !completion_is(&done.completion, kind) {
                index += 1;
                continue;
            }
            let done = state.done.remove(index).expect("index in range");
            // The completion is CONSUMED: the request stops being
            // booked, so it stops counting against the driver's block.
            state.pending.remove(&(done.owner, done.request));
            state.deadlines.remove(&(done.owner, done.request));
            out.push((done.request, done.completion));
        }
        out
    }

    /// ADR-091 §3.3 teardown: stop accepting submissions, close the
    /// channel (every worker's `recv` returns) and JOIN the workers, so
    /// a host that tears the runtime down can prove no thread outlives
    /// it. An in-flight kernel call finishes first; its descriptor is
    /// closed by the worker, and every request the pool ACCEPTED gets
    /// a terminal outcome — a wait parked on it is never orphaned.
    pub fn shutdown(&self) {
        let handles = {
            let (lock, cv) = &*self.shared;
            let mut state = lock.lock().unwrap_or_else(|poison| poison.into_inner());
            state.shutdown = true;
            // Closing the sender ends every worker's `recv`.
            state.tx = None;
            cv.notify_all();
            std::mem::take(&mut state.handles)
        };
        for handle in handles {
            let _ = handle.join();
        }
        self.settle_accepted_requests();
    }

    /// Settle every request the pool ACCEPTED but never completed: each
    /// one gets a TYPED refusal the VM thread can resolve, so a wait
    /// parked on it ends instead of hanging. The booking stays until the
    /// VM thread consumes the outcome, so the driver keeps the request
    /// visible and delivers the refusal. A request that already
    /// published a result keeps it — the VM thread may still poll it.
    fn settle_accepted_requests(&self) {
        let (lock, cv) = &*self.shared;
        let (wake, settled) = {
            let mut state = lock.lock().unwrap_or_else(|poison| poison.into_inner());
            let unsettled: Vec<(u64, u64)> = state.pending.keys().copied().collect();
            let mut settled = 0usize;
            for key in unsettled {
                if state
                    .done
                    .iter()
                    .any(|done| (done.owner, done.request) == key)
                {
                    continue;
                }
                let kind = state.pending.get(&key).copied().unwrap_or(OpKind::Fs);
                state.deadlines.remove(&key);
                state.done.push_back(Done {
                    owner: key.0,
                    request: key.1,
                    completion: match kind {
                        OpKind::Open => Completion::Open(HostOpenOutcome::Failed {
                            class: "backend-failed",
                            message: "the disk worker pool shut down before the open completed"
                                .to_string(),
                        }),
                        OpKind::Fs => Completion::Fs(HostFsOpOutcome::Failed {
                            class: "backend-failed",
                            message: "the disk worker pool shut down before the request completed"
                                .to_string(),
                        }),
                    },
                });
                settled += 1;
            }
            (state.wake.clone(), settled)
        };
        cv.notify_all();
        // A settled request is a visible completion: the scheduler
        // waiting on it must wake, AFTER the state lock is released.
        if settled > 0
            && let Some(wake) = wake
        {
            wake.notify();
        }
    }

    /// Start the fixed worker set on the first submission. The spawn
    /// happens under the state lock, so a concurrent submission cannot
    /// slip between the check and the spawn — and a spawn failure that
    /// leaves NO worker leaves the pool unstarted instead of booking
    /// work nothing will ever run.
    fn ensure_started(&self) -> Result<(), EvalError> {
        let (lock, _) = &*self.shared;
        let mut state = lock.lock().unwrap_or_else(|poison| poison.into_inner());
        if state.shutdown {
            return Err(EvalError::custom(format!("backend-failed: {NOT_RUNNING}")));
        }
        let target = self.config.workers.max(1);
        while state.workers < target {
            let host = Arc::clone(&self.host);
            let shared = Arc::clone(&self.shared);
            let receiver = Arc::clone(&self.receiver);
            let name = format!("zio-disk-{}", state.workers);
            match std::thread::Builder::new()
                .name(name)
                .spawn(move || worker(host, receiver, shared))
            {
                Ok(handle) => {
                    state.workers += 1;
                    state.handles.push(handle);
                }
                Err(error) => {
                    if state.workers == 0 {
                        return Err(EvalError::custom(format!(
                            "backend-failed: cannot start disk worker: {error}"
                        )));
                    }
                    // A partial pool still serves requests: the missing
                    // workers are a degradation, not a dead pool.
                    break;
                }
            }
        }
        Ok(())
    }
}

impl AsyncFsHost for DiskQueue {
    fn submit_open(
        &self,
        owner: u64,
        request: u64,
        path: &str,
        mode: OpenMode,
    ) -> Result<(), EvalError> {
        // The pool starts on the FIRST submission: a refusal raised
        // here must not park, so it happens before anything is booked.
        self.ensure_started()?;
        let job = Job {
            owner,
            request,
            op: Op::Open {
                path: path.to_string(),
                mode,
            },
        };
        self.book((owner, request), job, OpKind::Open)
    }

    fn submit_op(&self, owner: u64, request: u64, op: HostFsOp) -> Result<(), EvalError> {
        self.ensure_started()?;
        let job = Job {
            owner,
            request,
            op: Op::Fs(op),
        };
        self.book((owner, request), job, OpKind::Fs)
    }

    fn supports_fs_ops(&self) -> bool {
        true
    }

    fn poll(&self, owner: u64) -> Vec<(u64, HostOpenOutcome)> {
        let mut out = Vec::new();
        for (request, completion) in self.take_completions(owner, OpKind::Open) {
            match completion {
                Completion::Open(outcome) => out.push((request, outcome)),
                Completion::Fs(_) => {}
            }
        }
        out
    }

    fn poll_ops(&self, owner: u64) -> Vec<(u64, HostFsOpOutcome)> {
        let mut out = Vec::new();
        for (request, completion) in self.take_completions(owner, OpKind::Fs) {
            match completion {
                Completion::Fs(outcome) => out.push((request, outcome)),
                Completion::Open(_) => {}
            }
        }
        out
    }

    fn has_pending(&self, owner: u64) -> bool {
        let (lock, _) = &*self.shared;
        let state = lock.lock().unwrap_or_else(|poison| poison.into_inner());
        state
            .pending
            .keys()
            .any(|(pending_owner, _)| *pending_owner == owner)
    }

    fn wait(&self, owner: u64, timeout: Duration) {
        let (lock, cv) = &*self.shared;
        let mut state = lock.lock().unwrap_or_else(|poison| poison.into_inner());
        let deadline = Instant::now() + timeout;
        loop {
            if state.done.iter().any(|done| done.owner == owner) {
                return;
            }
            if !state
                .pending
                .keys()
                .any(|(pending_owner, _)| *pending_owner == owner)
            {
                // Nothing is outstanding for this owner: no result can
                // arrive, so the wait ends instead of burning its
                // timeout.
                return;
            }
            let now = Instant::now();
            if now >= deadline {
                return;
            }
            let (guard, _) = cv
                .wait_timeout(state, deadline - now)
                .unwrap_or_else(|poison| poison.into_inner());
            state = guard;
        }
    }

    fn poll_expired(&self, owner: u64) -> Vec<u64> {
        let (lock, _) = &*self.shared;
        let mut state = lock.lock().unwrap_or_else(|poison| poison.into_inner());
        let now = Instant::now();
        let expired: Vec<(u64, u64)> = state
            .deadlines
            .iter()
            .filter(|((pending_owner, _), at)| *pending_owner == owner && **at <= now)
            .map(|(key, _)| *key)
            .collect();
        let mut out = Vec::new();
        let mut discarded = Vec::new();
        for key in expired {
            // The VM thread abandoned the wait: it stops counting against
            // the driver's block, and a completion that already landed
            // is DISCARDED — nobody will ever take it.
            state.deadlines.remove(&key);
            state.pending.remove(&key);
            out.push(key.1);
            if let Some(completion) = state.take_done(key) {
                discarded.push(completion);
            }
        }
        drop(state);
        // The descriptors are closed OUTSIDE the lock: closing is host
        // work, and a late open must not leak.
        for completion in discarded {
            dispose_completion(completion);
        }
        out
    }

    fn reconcile(&self, owner: u64, live: &[u64]) {
        let (lock, _) = &*self.shared;
        let mut state = lock.lock().unwrap_or_else(|poison| poison.into_inner());
        let dropped: Vec<(u64, u64)> = state
            .pending
            .keys()
            .filter(|(pending_owner, request)| *pending_owner == owner && !live.contains(request))
            .copied()
            .collect();
        let mut discarded = Vec::new();
        for key in dropped {
            state.pending.remove(&key);
            state.deadlines.remove(&key);
            if let Some(completion) = state.take_done(key) {
                discarded.push(completion);
            }
        }
        drop(state);
        // A closed owner's late descriptors are closed OUTSIDE the
        // lock: nobody will ever poll them.
        for completion in discarded {
            dispose_completion(completion);
        }
    }

    /// Install the scheduler's wake handle. The pool calls it whenever
    /// a completion becomes visible, so a scheduler blocked on this
    /// queue wakes instead of polling. The handle is shared with the
    /// network substrate, so ONE signal serves both queues.
    fn set_wake(&self, wake: Arc<zio_core::io::IoWake>) -> bool {
        let (lock, _) = &*self.shared;
        let mut state = lock.lock().unwrap_or_else(|poison| poison.into_inner());
        state.wake = Some(wake);
        true
    }
}

/// One worker: receive a pure request, run the SAME authorized open the
/// synchronous bridge runs, publish the pure result, signal the VM
/// thread's wait. The receiver lock is held only for the handoff — the
/// blocking open runs outside it, so one idle worker never pins the
/// handoff for the others.
fn worker(
    host: Arc<dyn IoHost>,
    receiver: Arc<Mutex<Receiver<Job>>>,
    shared: Arc<(Mutex<State>, Condvar)>,
) {
    loop {
        let job = {
            let guard = receiver.lock().unwrap_or_else(|poison| poison.into_inner());
            guard.recv()
        };
        let job = match job {
            Ok(job) => job,
            Err(_) => return,
        };
        let key = (job.owner, job.request);
        {
            let (lock, _) = &*shared;
            let state = lock.lock().unwrap_or_else(|poison| poison.into_inner());
            if state.shutdown {
                // The pool is closed: the request was already settled by
                // the teardown, so nothing is run.
                return;
            }
            if !state.pending.contains_key(&key) {
                // The request was ABANDONED BEFORE it ran: an expiry, a
                // reconciliation, or a teardown settled it while it still
                // sat in the queue. A queued MUTATION — a write, a
                // remove, a rename — must never reach the filesystem: the
                // cancellation promised it would not. The job is dropped
                // here, BEFORE the host is touched, so the queued side
                // effect never happens at all.
                //
                // An operation already INSIDE the kernel keeps its own
                // limitation: a kernel call is not interruptible, so its
                // late result is disposed (the claim check below) rather
                // than undone.
                continue;
            }
        }
        let mut completion = Some(run_job(host.as_ref(), &job.op));
        // The claim and the publication are ONE critical section. The
        // request stays BOOKED until the VM thread consumes the
        // completion: a driver that drains the completions and then
        // asks whether work is outstanding can never see neither a
        // request nor its result.
        let (published, wake) = {
            let (lock, _) = &*shared;
            let mut state = lock.lock().unwrap_or_else(|poison| poison.into_inner());
            let claimed = !state.shutdown && state.pending.contains_key(&key);
            if claimed && let Some(done) = completion.take() {
                state.done.push_back(Done {
                    owner: job.owner,
                    request: job.request,
                    completion: done,
                });
            }
            (claimed, state.wake.clone())
        };
        if !published {
            // The request was abandoned (expired, reconciled, or the
            // pool was closed): its descriptor is closed HERE, OUTSIDE
            // the lock, so an abandoned open can never leak.
            if let Some(completion) = completion {
                dispose_completion(completion);
            }
            continue;
        }
        let (_, cv) = &*shared;
        // The scheduler is woken AFTER the state lock is released, so
        // the notification never blocks a submission.
        if let Some(wake) = wake {
            wake.notify();
        }
        cv.notify_all();
    }
}

/// Whether a completion belongs to the open lane or the FS-op lane.
fn completion_is(completion: &Completion, kind: OpKind) -> bool {
    matches!(
        (completion, kind),
        (Completion::Open(_), OpKind::Open) | (Completion::Fs(_), OpKind::Fs)
    )
}

/// The DISPATCH: what a job does, with no ownership involved. A
/// generalized FS op adds its arm here; the queue's booking, liveness
/// and bounded hand-off stay untouched.
fn run_job(host: &dyn IoHost, op: &Op) -> Completion {
    match op {
        Op::Open { path, mode } => Completion::Open(match host.open_file(path, *mode) {
            Ok(stream) => HostOpenOutcome::Opened {
                path: path.clone(),
                stream,
            },
            Err(error) => {
                let text = error.to_string();
                let (class, message) = split_error_class(&text);
                HostOpenOutcome::Failed { class, message }
            }
        }),
        Op::Fs(request) => Completion::Fs(run_fs_job(host, request)),
    }
}

/// One FS-op request against the SAME authorized host the synchronous
/// bridge calls — the capability check only moved threads. The
/// authority boundary revalidates the path inside the host, so the
/// worker never widens what the host granted.
fn run_fs_job(host: &dyn IoHost, request: &HostFsOp) -> HostFsOpOutcome {
    let outcome = match request {
        HostFsOp::Stat { path } => host.stat_path(path).map(HostFsOpOutcome::Stat),
        HostFsOp::Exists { path } => host
            .stat_path(path)
            .map(|_| HostFsOpOutcome::Exists(true))
            .or_else(|error| {
                if error.to_string().starts_with("artifact-unavailable:") {
                    Ok(HostFsOpOutcome::Exists(false))
                } else {
                    Err(error)
                }
            }),
        HostFsOp::ListDir { path } => host.list_dir(path).map(HostFsOpOutcome::ListDir),
        HostFsOp::MakeDir { path, recursive } => host
            .make_dir(path, *recursive)
            .map(|()| HostFsOpOutcome::Done),
        HostFsOp::Remove { path, recursive } => host
            .remove_path(path, *recursive)
            .map(|()| HostFsOpOutcome::Done),
        // `HostFsOp::Rename` does not exist: the rename is the `:atomic`
        // commit point and it never rides this lane.
        HostFsOp::Read {
            stream,
            max_bytes,
            timeout,
        } => stream
            .read_within(*max_bytes, *timeout)
            .map(HostFsOpOutcome::Read),
        HostFsOp::Write {
            stream,
            bytes,
            timeout,
        } => stream
            .write_within(bytes, *timeout)
            .map(HostFsOpOutcome::Write),
    };
    match outcome {
        Ok(value) => value,
        Err(error) => {
            let text = error.to_string();
            let (class, message) = split_error_class(&text);
            HostFsOpOutcome::Failed { class, message }
        }
    }
}

/// Close a descriptor no VM thread will ever take. The close happens
/// OUTSIDE the queue lock: it is host work.
fn dispose_completion(completion: Completion) {
    if let Completion::Open(HostOpenOutcome::Opened { stream, .. }) = completion {
        let _ = stream.close();
    }
}

/// The substrate spells every FS refusal `class: detail`; carry that
/// class across the thread boundary (a `&'static str` — `EvalError` is
/// not `Send`) so the VM thread rebuilds the same typed category.
fn split_error_class(text: &str) -> (&'static str, String) {
    const CLASSES: [&str; 6] = [
        "artifact-unavailable",
        "already-exists",
        "capability-denied",
        "invalid-input",
        "stream-closed",
        "backend-failed",
    ];
    for class in CLASSES {
        if let Some(rest) = text.strip_prefix(class)
            && let Some(detail) = rest.strip_prefix(": ")
        {
            return (class, detail.to_string());
        }
    }
    ("backend-failed", text.to_string())
}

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

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use zio_core::error::EvalError;
use zio_core::io::{AsyncFsHost, HostOpenOutcome, IoHost, OpenMode};

/// The refusal a torn-down pool gives every submission.
const NOT_RUNNING: &str = "the disk worker pool is not running";
/// The refusal a saturated queue gives.
const QUEUE_FULL: &str = "the disk worker queue is full";

/// Defaults chosen for a normal launcher: a small fixed pool (disk
/// latency dominates, so more threads stop helping quickly), a bounded
/// pending queue so a runaway program cannot grow it without limit, and
/// no default deadline (a normal open either finishes or fails).
#[derive(Clone, Copy, Debug)]
pub struct DiskConfig {
    /// Worker threads. Zero is treated as one.
    pub workers: usize,
    /// Queued (not yet running) requests before a submission is refused.
    pub queue_depth: usize,
    /// Per-request deadline. `None` leaves the wait unbounded.
    pub open_timeout: Option<Duration>,
}

impl Default for DiskConfig {
    fn default() -> Self {
        let workers = std::thread::available_parallelism()
            .map(|n| n.get().min(4))
            .unwrap_or(2);
        DiskConfig {
            workers,
            queue_depth: 64,
            open_timeout: None,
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
}

/// One queued request: the pure identity it was booked under, plus the
/// work it names.
struct Job {
    owner: u64,
    request: u64,
    op: Op,
}

struct Done {
    owner: u64,
    request: u64,
    outcome: HostOpenOutcome,
}

#[derive(Default)]
struct State {
    /// (owner, request) the VM thread still owns: submitted, and not
    /// yet CONSUMED (polled) or abandoned (expired/reconciled). The
    /// entry survives the publication of the result — it is what
    /// `has_pending` reports and what the worker's claim checks.
    pending: HashSet<(u64, u64)>,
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
        timeout: Option<Duration>,
    ) -> Result<(), &'static str> {
        if self.shutdown {
            return Err(NOT_RUNNING);
        }
        self.pending.insert(key);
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
    fn take_done(&mut self, key: (u64, u64)) -> Option<HostOpenOutcome> {
        let index = self
            .done
            .iter()
            .position(|done| (done.owner, done.request) == key)?;
        Some(
            self.done
                .remove(index)
                .expect("the index is in range")
                .outcome,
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
            let unsettled: Vec<(u64, u64)> = state.pending.iter().copied().collect();
            let mut settled = 0usize;
            for key in unsettled {
                if state
                    .done
                    .iter()
                    .any(|done| (done.owner, done.request) == key)
                {
                    continue;
                }
                state.deadlines.remove(&key);
                state.done.push_back(Done {
                    owner: key.0,
                    request: key.1,
                    outcome: HostOpenOutcome::Failed {
                        class: "backend-failed",
                        message: "the disk worker pool shut down before the open completed"
                            .to_string(),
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
        let (lock, _) = &*self.shared;
        let mut state = lock.lock().unwrap_or_else(|poison| poison.into_inner());
        state
            .submit((owner, request), job, self.config.open_timeout)
            .map_err(|message| EvalError::custom(format!("backend-failed: {message}")))
    }

    fn poll(&self, owner: u64) -> Vec<(u64, HostOpenOutcome)> {
        let (lock, _) = &*self.shared;
        let mut state = lock.lock().unwrap_or_else(|poison| poison.into_inner());
        let mut out = Vec::new();
        let mut index = 0;
        while index < state.done.len() {
            if state.done[index].owner == owner {
                let done = state.done.remove(index).expect("index in range");
                // The completion is CONSUMED: the request stops being
                // booked, so it stops counting against the driver's
                // block.
                state.pending.remove(&(done.owner, done.request));
                state.deadlines.remove(&(done.owner, done.request));
                out.push((done.request, done.outcome));
            } else {
                index += 1;
            }
        }
        out
    }

    fn has_pending(&self, owner: u64) -> bool {
        let (lock, _) = &*self.shared;
        let state = lock.lock().unwrap_or_else(|poison| poison.into_inner());
        state
            .pending
            .iter()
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
                .iter()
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
            if let Some(outcome) = state.take_done(key) {
                discarded.push(outcome);
            }
        }
        drop(state);
        // The descriptors are closed OUTSIDE the lock: closing is host
        // work, and a late open must not leak.
        for outcome in discarded {
            dispose_outcome(outcome);
        }
        out
    }

    fn reconcile(&self, owner: u64, live: &[u64]) {
        let (lock, _) = &*self.shared;
        let mut state = lock.lock().unwrap_or_else(|poison| poison.into_inner());
        let dropped: Vec<(u64, u64)> = state
            .pending
            .iter()
            .filter(|(pending_owner, request)| *pending_owner == owner && !live.contains(request))
            .copied()
            .collect();
        let mut discarded = Vec::new();
        for key in dropped {
            state.pending.remove(&key);
            state.deadlines.remove(&key);
            if let Some(outcome) = state.take_done(key) {
                discarded.push(outcome);
            }
        }
        drop(state);
        // A closed owner's late descriptors are closed OUTSIDE the
        // lock: nobody will ever poll them.
        for outcome in discarded {
            dispose_outcome(outcome);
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
        {
            let (lock, _) = &*shared;
            let state = lock.lock().unwrap_or_else(|poison| poison.into_inner());
            if state.shutdown {
                // The pool is closed: the request was already settled by
                // the teardown, so nothing is run.
                return;
            }
        }
        let key = (job.owner, job.request);
        let mut outcome = Some(run_job(host.as_ref(), &job.op));
        // The claim and the publication are ONE critical section. The
        // request stays BOOKED until the VM thread consumes the
        // completion: a driver that drains the completions and then
        // asks whether work is outstanding can never see neither a
        // request nor its result.
        let (published, wake) = {
            let (lock, _) = &*shared;
            let mut state = lock.lock().unwrap_or_else(|poison| poison.into_inner());
            let claimed = !state.shutdown && state.pending.contains(&key);
            if claimed && let Some(done) = outcome.take() {
                state.done.push_back(Done {
                    owner: job.owner,
                    request: job.request,
                    outcome: done,
                });
            }
            (claimed, state.wake.clone())
        };
        if !published {
            // The request was abandoned (expired, reconciled, or the
            // pool was closed): its descriptor is closed HERE, OUTSIDE
            // the lock, so an abandoned open can never leak.
            if let Some(HostOpenOutcome::Opened { stream, .. }) = outcome {
                let _ = stream.close();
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

/// The DISPATCH: what a job does, with no ownership involved. A
/// generalized FS op adds its arm here; the queue's booking, liveness
/// and bounded hand-off stay untouched.
fn run_job(host: &dyn IoHost, op: &Op) -> HostOpenOutcome {
    match op {
        Op::Open { path, mode } => match host.open_file(path, *mode) {
            Ok(stream) => HostOpenOutcome::Opened {
                path: path.clone(),
                stream,
            },
            Err(error) => {
                let text = error.to_string();
                let (class, message) = split_error_class(&text);
                HostOpenOutcome::Failed { class, message }
            }
        },
    }
}

/// Close a descriptor no VM thread will ever take. The close happens
/// OUTSIDE the queue lock: it is host work.
fn dispose_outcome(outcome: HostOpenOutcome) {
    if let HostOpenOutcome::Opened { stream, .. } = outcome {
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

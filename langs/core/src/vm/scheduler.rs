//! 0.4 T2-S2 (ADR-043 decision 7): the fiber Scheduler.
//!
//! A cooperative scheduler at the host boundary: fibers are compiled
//! function activations that park on registered effect ops (sleep, yield)
//! through the `ParkEffect` freeze channel and get resumed by the driver
//! loop — either when their deadline fires (`sleep`) or when their turn
//! comes in the ready queue (`yield`, spawned fibers). The state lives in
//! a `Rc<RefCell<_>>` behind native objects; the CURRENT fiber's
//! scheduler is published through a thread-local for the duration of its
//! activation (cooperative, same-thread by ADR-014), which is how the
//! Perform arm reaches it without threading a scheduler through every
//! call frame.
//!
//! zio types never leak to a host executor: the driver runs on the
//! caller's thread, `run!` blocks until quiescent, and there is no
//! preemption (S2 is the minimal contract; ADR-014's mailbox receive is
//! later refinement).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

// ADR-076/077: riscv32imc (ESP32-C3) has no 64-bit atomics in std; on
// espidf the counters come from portable-atomic. Every other target keeps
// std's type, so the layout and instructions are unchanged there.
#[cfg(target_os = "espidf")]
use portable_atomic::AtomicU64;
#[cfg(not(target_os = "espidf"))]
use std::sync::atomic::AtomicU64;

use crate::error::EvalError;
use crate::gc::Gc;
use crate::value::{FutureCell, Value};
use crate::vm::engine::{self, Continuation};

/// ADR-067: the op name a `deref` park travels under. The VM turns the
/// native's park request into a park slice with this op; the driver
/// reads it back to tell a deref park (the fiber waits for a delivery)
/// from a perform park (the fiber waits for a timer or its next turn).
pub(crate) const FUTURE_DEREF_OP: &str = "future-deref";

/// ADR-091 §3.3: the generic suspension op. `(perform 'park label)` with
/// no zio handler parks the fiber on the scheduler's wait table under a
/// VM-allocated, PROCESS-wide request id — the label is a pure
/// descriptor for hosts and pending lists, never the identity, so two
/// live requests may share a label, a request id handed to the wrong
/// scheduler is refused, and a late completion can never be satisfied by
/// the wrong request. The driver loop reaches quiescence while the fiber
/// waits, and the VM thread alone completes the request with a pure
/// result (`wait_resolve`) or cancels it (`wait_cancel`) — through the
/// scheduler natives, between two `run!` calls. The parked activation
/// and its resource obligations never leave the VM thread: the host side
/// only ever passes request ids, pure labels and pure values, and
/// ordinary natives hold no RunState or resume. This is the seam
/// ADR-091's `%scheduler-park-io!` sits on; it is a scheduler channel,
/// not a user-facing API.
pub(crate) const PARK_OP: &str = "park";

/// ADR-091 §3.3: the synthetic op an asynchronous host FS request parks
/// under. Unlike a generic `park`, the perform point has ALREADY
/// submitted the host request. Only this internal op adopts its VM-minted
/// identity, which rides the park as its first argument.
pub(crate) const HOST_IO_OP: &str = "zio/host-io";

/// ADR-092 L0: the default size of one fiber turn's soft reduction
/// slice, in reductions (function calls + loop back edges). A pure
/// computation loop yields the CPU to the ready queue's tail when the
/// slice runs out. The hard fuel budget (ADR-064) is a SEPARATE
/// ledger: a yield never spends it, and over-budget still terminates
/// per the existing contract.
pub(crate) const DEFAULT_SLICE_REDUCTIONS: u64 = 4000;

/// One live wait-table request (ADR-091 §3.3). The table holds LIVE
/// requests only, keyed by the PROCESS-wide request identity minted
/// when the driver books the fiber; a consumed request is removed,
/// never tombstoned — a late resolve or cancel is refused by the
/// live-table lookup itself, so the table stays bounded by the live
/// parked fibers.
pub(crate) struct WaitEntry {
    /// The pure request label the park carried (Nil when the perform
    /// passed none). A pure descriptor for hosts and pending lists —
    /// never the request identity: two live requests may share a label.
    pub(crate) label: Value,
    /// The fiber token the parked fiber sits under.
    pub(crate) fiber: u64,
    /// ADR-091 §3.3: this wait is an asynchronous host operation whose
    /// label IS the request identity the backend completes. The driver
    /// reconciles the backend's pending set against these, so a
    /// cancellation that never reached the backend still stops the
    /// driver from blocking on it.
    pub(crate) host: bool,
}

/// One parked or queued fiber activation.
pub(crate) struct Fiber {
    /// T2-S3: the scope this fiber entered (0 = none). Recorded at park
    /// time from the CURRENT_SCOPE publication; harvested with its scope.
    pub(crate) scope: Option<u64>,
    /// The delimited continuation captured at the perform point (parked
    /// fibers), or `None` for a not-yet-started spawned fiber whose entry
    /// function sits in `entry`.
    pub(crate) snapshot: Option<Continuation>,
    /// The entry function of a spawned fiber (before its first turn).
    pub(crate) entry: Option<Value>,
    /// ADR-067: the future this fiber computes. The fiber's result is
    /// delivered into that cell when the activation completes, and the
    /// cell's failure is stored when the activation raises.
    pub(crate) future: Option<Gc<FutureCell>>,
    /// ADR-067: the fiber's stable identity. The scheduler's token
    /// counter is re-issued at every park (the token space is shared
    /// with `scheduler-token`), so the identity is what survives the
    /// parks: the self-deref deadlock check compares it against the
    /// future's owner.
    pub(crate) identity: u64,
    /// ADR-067: the future this fiber is parked on (a `deref` park). The
    /// park resumes at the call site itself — the native re-reads the
    /// future's state — so the resume pushes nothing onto the captured
    /// stack, unlike a perform park.
    pub(crate) waiting: Option<Gc<FutureCell>>,
    /// ADR-091 §3.3: the wait-table request token this fiber parked
    /// under (a `park` perform), so a cancellation can release the wait
    /// record — a late resolve is then refused by the live-table lookup
    /// instead of resuming a released activation.
    pub(crate) wait_request: Option<u64>,
    /// ADR-091 §3.3: the pure result delivered by `wait_resolve` — the
    /// value the perform point resumes with.
    pub(crate) deliver: Option<Value>,
    /// ADR-091 §3.3: the typed error a host operation resolved the wait
    /// with. The wake raises it at the suspension point inside the
    /// restored dynamic chain, so a `try`/`catch` in the fiber catches
    /// it exactly like a synchronous host refusal.
    pub(crate) deliver_error: Option<EvalError>,
    /// ADR-091 §3.3: the request identity whose completion this fiber
    /// received but has not adopted yet (cancelled between the wake and
    /// the resume). The cancellation unwind disposes the minted handle.
    pub(crate) deliver_host_open: Option<u64>,
    /// ADR-088 §5.1: set when the fiber is harvested by a cancellation.
    /// Its next (and only) activation is the cancellation unwind: the
    /// suspended activation's extents end innermost-first, exactly once.
    pub(crate) cancelled: bool,
    /// Why the fiber was cancelled (surfaced by the unwind's error).
    pub(crate) cancel_reason: Option<String>,
    /// ADR-092 L0: set when the fiber's last activation ended in a soft
    /// reduction yield. The resume pushes NO value onto the captured
    /// stack — the interrupted instruction re-executes — unlike a
    /// perform park, whose wake delivers the op's resolution value.
    pub(crate) preempted: bool,
    /// ADR-089 决定 2: the creation-time frozen layer increments the
    /// fiber inherited at spawn (empty when none were live). Installed
    /// under a barrier mask at every turn start — the driver's later
    /// activations must not pollute the fiber, and the fiber's must not
    /// leak back into the driver.
    pub(crate) base_layers: Vec<crate::zos::layer::LayerFrame>,
}

#[derive(Default)]
pub struct SchedulerState {
    /// ADR-067: the scheduler's instance identity — a future records the
    /// scheduler that owns its fiber, so a deref only parks on a future
    /// the current scheduler can actually complete.
    pub(crate) id: u64,
    pub(crate) fibers: HashMap<u64, Fiber>,
    /// Fibers ready for their next turn (yield round-robin, spawn order).
    pub(crate) ready: VecDeque<u64>,
    /// (deadline, fiber id), min-first via manual selection — the S2
    /// contract sleeps in milliseconds; a heap is premature here.
    pub(crate) timers: Vec<(Instant, u64)>,
    /// Ops the scheduler resolves when no zio handle matches.
    pub(crate) registered: HashSet<String>,
    /// ADR-091 §3.3: the wait table — the VM-allocated request token →
    /// the live entry (the parked fiber's token). Resolution and
    /// cancellation race only on the VM thread (same-thread
    /// discipline); consumed requests are removed, never tombstoned, so
    /// the table is bounded by the live parked fibers.
    pub(crate) waits: HashMap<u64, WaitEntry>,
    /// ADR-088 §5.1: fibers harvested by a cancellation, waiting for
    /// their exactly-once cleanup unwind (tokens into `fibers`, where
    /// the harvested fiber sits flagged `cancelled`).
    pub(crate) cancelling: VecDeque<u64>,
    /// ADR-064: the cleanup failures observed while a cancellation
    /// unwind closed a fiber's extents. A cleanup failure during a
    /// cancellation is a DOUBLE REPORT (the cancellation stays the
    /// cause, the cleanup failure rides along) — it must reach the
    /// host, but it must NOT abort the driver: the other harvested
    /// fibers still owe their exactly-once cleanup. The reports are
    /// raised when the driver reaches quiescence.
    pub(crate) cancel_failures: Vec<EvalError>,
    /// Cancelled tokens (S2 minimal; S3's scopes grow on top).
    pub(crate) cancelled: HashSet<u64>,
    /// T2-S3: the scope tree — scope id → parent id (0 = the root).
    pub(crate) scopes: HashMap<u64, u64>,
    /// Cancelled scopes: every scope in a cancelled subtree.
    pub(crate) cancelled_scopes: HashSet<u64>,
    pub(crate) next_scope: u64,
    pub(crate) next_token: u64,
    /// Fibers that reached completion during the last `run!`.
    pub(crate) completed_last_run: usize,
    /// ADR-092 L0: the soft reduction slice of one fiber turn, in
    /// reductions. This is the SCHEDULING budget (fairness), a ledger
    /// entirely separate from the hard fuel budget (ADR-064).
    pub(crate) slice_reductions: u64,
}

/// ADR-091 §3.3: the wait-request identity counter — PROCESS-wide, not
/// per-scheduler. A request token is minted once, when the driver
/// books a generic park, and it identifies that request in EVERY
/// scheduler: a host that hands a token to the wrong scheduler gets a
/// plain "not live" refusal instead of silently satisfying another
/// scheduler's identically-numbered request. The counter is monotonic
/// and never reused, so a stale token can never be mistaken for a fresh
/// request.
static NEXT_REQUEST_ID: AtomicU64 = AtomicU64::new(1);

/// Mint the next process-wide wait-request identity.
pub(crate) fn next_request_id() -> u64 {
    NEXT_REQUEST_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// ADR-067/ADR-088 §5.1: the fiber identity counter — PROCESS-wide, not
/// per-scheduler. A fiber's identity is what extent ownership (the
/// `:once` × `:deny` owner check) and the self-deref deadlock check
/// compare against `current_fiber()`: two schedulers — even on two
/// threads — must never mint the same number, or one scheduler's fiber
/// would pass as another activation's captured owner. The counter is
/// monotonic and never reused, so an identity can never be mistaken for
/// a later fiber's.
static NEXT_FIBER_IDENTITY: AtomicU64 = AtomicU64::new(1);

/// Mint the next process-wide fiber identity.
pub(crate) fn next_fiber_identity() -> u64 {
    NEXT_FIBER_IDENTITY.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

impl SchedulerState {
    /// T2-S3: open a scope under `parent` (0 = the root).
    pub(crate) fn scope_new(&mut self, parent: u64) -> u64 {
        self.next_scope += 1;
        let id = self.next_scope;
        self.scopes.insert(id, parent);
        id
    }

    /// T2-S3: the subtree rooted at `id` (inclusive).
    fn subtree(&self, id: u64) -> Vec<u64> {
        let mut out = vec![id];
        let mut i = 0;
        while i < out.len() {
            let current = out[i];
            i += 1;
            for (child, parent) in self.scopes.iter() {
                if *parent == current && !out.contains(child) {
                    out.push(*child);
                }
            }
        }
        out
    }

    /// T2-S3: cancel a scope — mark the subtree and harvest every fiber
    /// parked or queued inside it (their resume never happens; ADR-088
    /// §5.1: the cancellation is a termination that still settles the
    /// extents the fiber holds, so each harvested fiber is queued for
    /// exactly one cancellation unwind instead of being silently
    /// dropped).
    pub(crate) fn scope_cancel(&mut self, id: u64) {
        let subtree = self.subtree(id);
        for scope in &subtree {
            self.cancelled_scopes.insert(*scope);
        }
        // ADR-067: cancellation propagates to the thunk's fiber — a
        // computed future whose fiber is harvested can never deliver, so
        // the cell is cancelled and its waiters wake with the
        // cancellation instead of waiting for a delivery that will not
        // come (harvest does both).
        let doomed: Vec<u64> = self
            .fibers
            .iter()
            .filter(|(_, fiber)| fiber.scope.is_some_and(|s| subtree.contains(&s)))
            .map(|(token, _)| *token)
            .collect();
        for token in doomed {
            self.harvest(token, "scope cancelled");
        }
        self.ready
            .retain(|fid| self.fibers.get(fid).is_some_and(|fiber| !fiber.cancelled));
        self.timers
            .retain(|(_, fid)| self.fibers.get(fid).is_some_and(|fiber| !fiber.cancelled));
    }

    /// T2-S3: exit a scope — detach its subtree from the tree. The
    /// detached scopes read as fresh units afterwards.
    pub(crate) fn scope_exit(&mut self, id: u64) {
        let subtree = self.subtree(id);
        for scope in &subtree {
            self.scopes.remove(scope);
            self.cancelled_scopes.remove(scope);
        }
    }

    pub(crate) fn scope_cancelled(&self, id: u64) -> bool {
        self.cancelled_scopes.contains(&id)
    }

    /// ADR-091 §3.3: resolve a parked wait — wake the fiber with a pure
    /// result, delivered where the perform's operands were. The request
    /// is consumed on the spot (removed from the live table — no
    /// tombstone), so a second resolution, a resolve after a cancel, a
    /// resolve against another scheduler, and a resolve of an unknown
    /// token are all refused by the same live-table lookup. The fiber
    /// is validated BEFORE any mutation, so a refused resolve leaves
    /// the table exactly as it was.
    pub(crate) fn wait_resolve(&mut self, request: u64, value: Value) -> Result<(), String> {
        self.resolve_wait(request, value, false)
    }

    fn resolve_wait(&mut self, request: u64, value: Value, host: bool) -> Result<(), String> {
        let Some(entry) = self.waits.get(&request) else {
            return Err(format!(
                "wait request {request} is not live on this scheduler; resolving a consumed, cancelled, foreign, or unknown request is refused (ADR-091 §3.3)"
            ));
        };
        if entry.host != host {
            return Err(format!(
                "wait request {request} is owned by a different completion source"
            ));
        }
        let token = entry.fiber;
        let Some(fiber) = self.fibers.get_mut(&token) else {
            // Invariant: a live request always has its fiber. Leave the
            // table untouched so the breach stays observable.
            return Err(format!("wait request {request} lost its fiber"));
        };
        fiber.deliver = Some(value);
        fiber.deliver_host_open = host.then_some(request);
        self.waits.remove(&request);
        self.ready.push_back(token);
        Ok(())
    }

    /// ADR-091 §3.3: resolve a parked host operation with a TYPED error.
    /// The request is consumed exactly like a value resolution (no
    /// tombstone), and the wake raises the error at the suspension point
    /// inside the restored dynamic chain instead of delivering a value.
    fn wait_resolve_err(&mut self, request: u64, error: EvalError) -> Result<(), String> {
        let Some(entry) = self.waits.get(&request).filter(|entry| entry.host) else {
            return Err(format!(
                "wait request {request} is not live on this scheduler; resolving a consumed, cancelled, foreign, or unknown request is refused (ADR-091 §3.3)"
            ));
        };
        let token = entry.fiber;
        let Some(fiber) = self.fibers.get_mut(&token) else {
            return Err(format!("wait request {request} lost its fiber"));
        };
        fiber.deliver = None;
        fiber.deliver_error = Some(error);
        self.waits.remove(&request);
        self.ready.push_back(token);
        Ok(())
    }

    /// The request identities of THIS scheduler's live host waits — the
    /// set the backend's pending work is reconciled against.
    pub(crate) fn live_host_requests(&self) -> Vec<u64> {
        self.waits
            .iter()
            .filter_map(|(&request, entry)| entry.host.then_some(request))
            .collect()
    }

    /// ADR-091 §3.3: cancel a parked wait. The fiber is harvested
    /// (ADR-088 §5.1): its extents close exactly once on the queued
    /// unwind, and the request is consumed (removed from the live
    /// table). Cancelling twice is idempotent — the second call finds no
    /// live request and schedules nothing; cancelling an already
    /// resolved, foreign, or unknown token is the same no-op. Returns
    /// whether this call did the harvesting.
    pub(crate) fn wait_cancel(&mut self, request: u64, reason: &str) -> Result<bool, String> {
        let Some(entry) = self.waits.get(&request) else {
            return Ok(false);
        };
        let token = entry.fiber;
        self.waits.remove(&request);
        self.harvest(token, reason);
        Ok(true)
    }

    /// ADR-088 §5.1: harvest a fiber — flag it cancelled and queue its
    /// exactly-once cancellation unwind. The fiber stays in `fibers`
    /// (flagged) until the unwind removes it, so no wake can reach it
    /// twice: `run_one` intercepts the cancelled flag before any resume.
    /// Its computed future (if any) is cancelled so the waiters wake
    /// with the cancellation instead of waiting for a delivery that will
    /// not come (ADR-067); a registered wait record is released so a
    /// late resolve is refused instead of resuming a released
    /// activation. A fiber already cancelled is left alone — exactly
    /// one unwind per fiber, however many times its scope is cancelled.
    fn harvest(&mut self, token: u64, reason: &str) {
        let Some(fiber) = self.fibers.get_mut(&token) else {
            return;
        };
        if fiber.cancelled {
            return;
        }
        fiber.cancelled = true;
        fiber.cancel_reason = Some(reason.to_string());
        if let Some(request) = fiber.wait_request.take() {
            // Release the wait record only if this fiber still owns it:
            // a resolve consumes the record before the fiber's last
            // activation, so a fiber harvested after its wake finds
            // nothing to release (and must never drop a NEWER request).
            let owned = self
                .waits
                .get(&request)
                .is_some_and(|entry| entry.fiber == token);
            if owned {
                self.waits.remove(&request);
            }
        }
        if let Some(cell) = fiber.future.take() {
            cell.cancel();
            let waiters = cell.take_waiters();
            for waiter in waiters {
                if self.fibers.contains_key(&waiter) {
                    self.ready.push_back(waiter);
                }
            }
        }
        self.cancelling.push_back(token);
    }
}

impl SchedulerState {
    pub(crate) fn new() -> Self {
        let mut registered = HashSet::new();
        // `sleep` parks on a wall-clock deadline: wasm32 has no std time
        // (Instant panics), and a parked sleep fiber there would hang the
        // driver forever. Leave it unregistered — the perform raises the
        // typed unhandled-effect error, and a wasm host that can deliver
        // timers registers its own op.
        #[cfg(not(target_arch = "wasm32"))]
        registered.insert("sleep".to_string());
        registered.insert("yield".to_string());
        // ADR-091 §3.3: the generic suspension op. It has no deadline
        // and no reactor dependency, so it registers on every target
        // (unlike `sleep`, whose wall-clock deadline panics on wasm32).
        registered.insert(PARK_OP.to_string());
        SchedulerState {
            id: next_scheduler_id(),
            registered,
            slice_reductions: DEFAULT_SLICE_REDUCTIONS,
            ..Default::default()
        }
    }

    pub(crate) fn is_registered(&self, op: &str) -> bool {
        self.registered.contains(op)
    }

    pub(crate) fn park(&mut self, id: u64, fiber: Fiber, deadline: Option<Instant>) {
        self.fibers.insert(id, fiber);
        if let Some(at) = deadline {
            self.timers.push((at, id));
        }
        // Yield and re-queued fibers are pushed by the driver, not here.
    }

    pub(crate) fn new_token(&mut self) -> u64 {
        self.next_token += 1;
        self.next_token
    }

    /// ADR-067: spawn a computed future's thunk as a fiber. The fiber
    /// runs the thunk; its result is delivered into `cell` when the
    /// activation completes. Returns the fiber's stable identity (the
    /// future's owner).
    pub(crate) fn spawn_future(&mut self, entry: Value, cell: Gc<FutureCell>) -> u64 {
        let identity = next_fiber_identity();
        self.next_token += 1;
        let id = self.next_token;
        // The thunk's fiber joins the scope the caller is in: a scope
        // cancellation harvests it (and cancels the future with it).
        let scope = CURRENT_SCOPE.with(|slot| *slot.borrow());
        self.fibers.insert(
            id,
            Fiber {
                scope,
                snapshot: None,
                entry: Some(entry),
                base_layers: crate::vm::engine::current_layer_frames().unwrap_or_default(),
                future: Some(cell),
                identity,
                waiting: None,
                wait_request: None,
                deliver: None,
                deliver_error: None,
                deliver_host_open: None,
                cancelled: false,
                cancel_reason: None,
                preempted: false,
            },
        );
        self.ready.push_back(id);
        identity
    }

    /// ADR-067: hand a fresh identity to a fiber (the plain spawn path).
    /// Process-wide, not per-scheduler: the identity is the owner key
    /// extent re-entry checks compare against.
    pub(crate) fn new_fiber_identity(&mut self) -> u64 {
        next_fiber_identity()
    }
}

static NEXT_SCHEDULER_ID: AtomicU64 = AtomicU64::new(1);

/// Owners are unique even when two VM threads use the same host backend.
pub(crate) fn next_scheduler_id() -> u64 {
    NEXT_SCHEDULER_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

thread_local! {
    /// The scheduler of the fiber currently executing on this thread.
    /// Published by the driver around each activation; the Perform arm
    /// reads it through `current_scheduler()` on the no-handler path.
    static CURRENT: RefCell<Option<Rc<RefCell<SchedulerState>>>> = const { RefCell::new(None) };
    /// ADR-067: the identity of the fiber currently executing on this
    /// thread. The self-deref deadlock check compares it against the
    /// future's owner: a fiber that derefs the future it computes would
    /// wait for its own delivery forever.
    static CURRENT_FIBER: RefCell<Option<u64>> = const { RefCell::new(None) };
}

/// Run `f` with the current fiber's scheduler, if one is published.
pub(crate) fn with_current<R>(f: impl FnOnce(Option<&Rc<RefCell<SchedulerState>>>) -> R) -> R {
    CURRENT.with(|slot| f(slot.borrow().as_ref()))
}

/// ADR-067: the scheduler of the fiber currently running on this
/// thread. `None` outside a scheduler fiber — the host-degradation
/// clause of ADR-067: without a scheduler there is nothing to spawn a
/// future's thunk into.
pub(crate) fn current_scheduler() -> Option<Rc<RefCell<SchedulerState>>> {
    with_current(|sched| sched.cloned())
}

/// ADR-067: the identity of the fiber currently running on this thread.
pub(crate) fn current_fiber() -> Option<u64> {
    CURRENT_FIBER.with(|slot| *slot.borrow())
}

thread_local! {
    /// T2-S3: the scope the current fiber has entered (via scope-enter!).
    /// The park capture reads it to stamp the parked Fiber with its scope
    /// so a scope cancellation can harvest the fiber.
    static CURRENT_SCOPE: RefCell<Option<u64>> = const { RefCell::new(None) };
}

/// T2-S3: record the scope the current fiber entered.
pub(crate) fn scope_enter(id: u64) {
    CURRENT_SCOPE.with(|slot| *slot.borrow_mut() = Some(id));
}

/// T2-S3: clear the current scope on exit.
pub(crate) fn scope_exit_current() {
    CURRENT_SCOPE.with(|slot| *slot.borrow_mut() = None);
}

/// Whether the current fiber's scheduler resolves `op`. The Perform arm's
/// no-handler path consults this before raising UnhandledEffect.
pub(crate) fn resolves_current(op: &str) -> bool {
    with_current(|sched| sched.map(|s| s.borrow().is_registered(op)).unwrap_or(false))
}

thread_local! {
    /// Set by `run_cancel` around a cancellation unwind: a cleanup
    /// running inside the unwind must not suspend — a park/sleep/yield
    /// freeze would carry the half-unwound state (the remaining extents
    /// included) out of the machinery inside the error and drop it. The
    /// perform point checks this flag and refuses with a typed error
    /// BEFORE any take-down or registration; the refusal folds into the
    /// ADR-064 double report and the unwind keeps closing the remaining
    /// extents.
    static CANCELLATION_UNWIND: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether the fiber running on this thread is inside a cancellation
/// unwind (`run_cancel`'s exactly-once extent closing).
pub(crate) fn cancellation_unwind_active() -> bool {
    CANCELLATION_UNWIND.with(|flag| flag.get())
}

/// Run `f` with the cancellation-unwind flag raised (save/restore, so a
/// nested unwind restores its parent's state exactly).
fn with_cancellation_unwind<R>(f: impl FnOnce() -> R) -> R {
    let previous = CANCELLATION_UNWIND.with(|flag| flag.replace(true));
    let result = f();
    CANCELLATION_UNWIND.with(|flag| flag.set(previous));
    result
}

thread_local! {
    /// ADR-092 L0: the remaining reductions of the current fiber turn.
    /// 0 = the ledger is INACTIVE: no scheduler fiber turn is running,
    /// so nothing charges and nothing preempts (ordinary script entry
    /// is unaffected).
    static SLICE_REMAINING: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// ADR-092 L0: the run-loop depth of the current fiber activation's
    /// ROOT VM loop (0 = preemption disabled for this activation). A
    /// nested loop's caller state lives in Rust frames no snapshot can
    /// reach (the pause capture's WP-06 boundary), so a reduction yield
    /// may only capture from the root loop.
    static SLICE_DEPTH: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// True when a scheduler fiber turn is currently running with an active reduction slice.
#[cfg(all(feature = "jit", target_arch = "x86_64", unix))]
#[inline]
pub(crate) fn is_preemption_active() -> bool {
    SLICE_REMAINING.with(|slot| slot.get() != 0)
}

/// A park can capture the fiber's VM frames, but cannot retain a native caller's stack.
pub(crate) fn in_fiber_root_loop() -> bool {
    SLICE_DEPTH.with(|slot| {
        let root = slot.get();
        root != 0 && root == crate::vm::engine::run_loop_depth()
    })
}

/// ADR-092 L0: charge one reduction against the current fiber's soft
/// slice. The VM dispatch loop calls this at the two points the ADR
/// names — a function call and a loop back edge. Returns true when the
/// slice is exhausted AND the caller runs in the fiber activation's
/// root VM loop: the caller must then freeze the activation at this
/// safe point and let the driver re-queue it (a reduction yield).
/// Inactive outside a scheduler fiber turn: ordinary synchronous
/// scripts never charge and never preempt.
#[inline]
pub(crate) fn charge_reduction() -> bool {
    SLICE_REMAINING.with(|slot| {
        let remaining = slot.get();
        if remaining == 0 {
            // Inactive ledger (ordinary synchronous script): 1 TLS load + branch.
            return false;
        }
        charge_reduction_slow(slot, remaining)
    })
}

#[cold]
#[inline(never)]
fn charge_reduction_slow(slot: &std::cell::Cell<u64>, remaining: u64) -> bool {
    if cancellation_unwind_active() {
        return false;
    }
    if remaining > 1 {
        slot.set(remaining - 1);
        return false;
    }
    in_fiber_root_loop()
}

/// Charge `n` reductions atomically for fused superinstructions. When the
/// remaining slice cannot absorb all `n` reductions (`remaining <= n`), returns
/// `true` without decrementing so the caller falls back to step-by-step
/// execution and yields at the exact reduction boundary.
#[inline]
pub(crate) fn charge_reduction_n(n: u64) -> bool {
    SLICE_REMAINING.with(|slot| {
        let remaining = slot.get();
        if remaining == 0 {
            return false;
        }
        charge_reduction_n_slow(slot, remaining, n)
    })
}

#[cold]
#[inline(never)]
fn charge_reduction_n_slow(slot: &std::cell::Cell<u64>, remaining: u64, n: u64) -> bool {
    if cancellation_unwind_active() {
        return false;
    }
    if remaining > n {
        slot.set(remaining - n);
        return false;
    }
    in_fiber_root_loop()
}

/// The outcome of one fiber activation step. Internal to the driver:
/// consumed immediately by `run_quiescent`, so the size skew between
/// the two variants costs nothing (no long-lived collection of Steps).
#[allow(clippy::large_enum_variant)]
pub(crate) enum Step {
    /// The fiber ran to completion. The value is the activation's result
    /// — ADR-067: a computed future's fiber delivers it into the cell.
    Completed { value: Value },
    /// The fiber parked: resume it later via `snapshot` (the delivered
    /// value becomes the perform's value), after `deadline` for `sleep`.
    /// A `park` op also carries `wait_label` — the pure request
    /// descriptor the driver books the wait request under (ADR-091
    /// §3.3); only a Some registers a request, and the request identity
    /// is the VM-allocated token minted at the booking.
    Parked {
        snapshot: Continuation,
        deadline: Option<Instant>,
        scope: Option<u64>,
        wait_label: Option<Value>,
        host_request: Option<u64>,
    },
    /// ADR-067: the fiber parked on a future's delivery (a `deref`
    /// park). Unlike a perform park, the fiber is NOT re-queued: the
    /// delivery (or the cancellation) wakes it.
    Awaiting {
        snapshot: Continuation,
        future: Gc<FutureCell>,
        scope: Option<u64>,
    },
    /// ADR-092 L0: the fiber's soft reduction slice ran out at a safe
    /// point (a function call or a loop back edge). The activation is
    /// frozen mid-turn — no cleanup ran, no handler dispatched — and
    /// goes to the ready queue TAIL: the next turn resumes at the
    /// captured safe point with a fresh slice. A yield to the driver,
    /// never a catchable error.
    Preempted {
        snapshot: Continuation,
        scope: Option<u64>,
    },
}

/// Drive one fiber to completion or its next park, given a resumption
/// (snapshot) or an entry. Public to the natives module.
pub(crate) fn run_fiber(
    engine: &dyn crate::context::EvalEngine,
    sched: &Rc<RefCell<SchedulerState>>,
    mut fiber: Fiber,
) -> Result<Step, EvalError> {
    // Publish the scheduler for the activation: the Perform arm's
    // no-handler path resolves ops through it.
    let previous = CURRENT.with(|slot| slot.borrow_mut().replace(Rc::clone(sched)));
    // ADR-067: publish the fiber's identity for the self-deref
    // deadlock check.
    let previous_fiber = CURRENT_FIBER.with(|slot| slot.borrow_mut().replace(fiber.identity));
    // ADR-043 scope ownership: the activation runs under ITS OWN
    // scope, not whatever scope the previous fiber entered. The
    // publication is a thread-local, and fibers interleave, so a
    // resumed fiber would otherwise inherit a foreign scope — its
    // next park would be stamped with it, and a scope cancellation
    // would harvest the wrong subtree. Publish the fiber's own scope
    // and restore the previous one on the way out.
    let previous_scope =
        CURRENT_SCOPE.with(|slot| std::mem::replace(&mut *slot.borrow_mut(), fiber.scope));
    // ADR-092 L0: the soft reduction slice. A fiber turn starts with a
    // fresh slice; the ledger is thread-local and published only for
    // the duration of THIS activation, so ordinary script execution —
    // the driver's own code, non-scheduler runs — never charges and is
    // never preempted. Preemption is confined to the activation's ROOT
    // VM loop (depth = the current depth + 1): a nested loop's caller
    // state lives in Rust frames no snapshot can reach (the pause
    // capture's WP-06 boundary), so deeper loops charge but never
    // preempt. An activation whose root is not a VM loop (an
    // interpreted entry) disables the ledger entirely.
    let preemptible = fiber.snapshot.is_some()
        || matches!(&fiber.entry, Some(Value::Function(f)) if f.compiled.is_some());
    let previous_slice = SLICE_REMAINING.with(|slot| {
        slot.replace(if preemptible {
            sched.borrow().slice_reductions
        } else {
            0
        })
    });
    let previous_depth = SLICE_DEPTH.with(|slot| {
        slot.replace(if preemptible {
            crate::vm::engine::run_loop_depth() + 1
        } else {
            0
        })
    });
    // ADR-089 决定 2: the fiber's creation-time frozen layer base — a
    // barrier masking the driver's live layers, then the frozen
    // increments — sits below the turn's unwind boundary for the whole
    // turn and pops on every turn exit, so interleaved fibers never see
    // each other's bases and neither side pollutes the driver's chain.
    let _layer_base = engine::install_fiber_layer_base(engine, &fiber.base_layers);
    let result = if let Some(entry) = fiber.entry {
        engine::call_value(entry, Vec::new(), engine)
    } else if let Some(snapshot) = &fiber.snapshot {
        if fiber.preempted {
            // ADR-092 L0: a reduction yield resumes at the captured
            // safe point with NO delivered value — the interrupted
            // instruction re-executes with the operand stack exactly
            // as the caller left it. The multiple-values register is
            // restored from the snapshot, so an interleaved fiber's
            // delivery cannot leak into this one.
            match snapshot.captured_values() {
                Some(values) if !values.is_empty() => crate::mvalues::set((*values).clone()),
                _ => crate::mvalues::clear(),
            }
            engine::run_loop_resumed(engine, snapshot)
        } else if fiber.waiting.is_some() {
            // ADR-067: a deref park resumes at the call site itself — the
            // native re-reads the future's state (delivered / failed /
            // cancelled) — so nothing is pushed onto the captured stack
            // (a perform park pushes the op's resolution value instead).
            engine::run_loop_resumed(engine, snapshot)
        } else if let Some(error) = fiber.deliver_error.take() {
            // ADR-091 §3.3: a host operation failed. The typed error is
            // raised at the suspension point INSIDE the restored dynamic
            // chain, so a `try`/`catch` in the fiber catches it exactly
            // like a synchronous host refusal — never a value sentinel.
            engine::resume_snapshot_raising(engine, snapshot, error)
        } else {
            // ADR-091 §3.3: a `park` wake delivers the resolution value
            // the VM thread resolved the request with (Nil for the ops
            // that carry no result, like `sleep` and `yield`).
            let resumed =
                engine::resume_snapshot_with(snapshot, fiber.deliver.clone().unwrap_or(Value::Nil));
            engine::run_loop_resumed(engine, &resumed)
        }
    } else {
        Err(EvalError::custom(
            "scheduler fiber has neither entry nor snapshot",
        ))
    };
    // T2-S3: the scope the BODY entered (`scope-enter!` runs inside the
    // activation, so the thread-local publication holds THIS fiber's
    // scope). Read it BEFORE restoring the previous publication: the
    // parked fiber carries its own scope, so a scope cancellation
    // harvests the right subtree.
    let scope = CURRENT_SCOPE.with(|slot| *slot.borrow_mut());
    CURRENT.with(|slot| *slot.borrow_mut() = previous);
    CURRENT_FIBER.with(|slot| *slot.borrow_mut() = previous_fiber);
    CURRENT_SCOPE.with(|slot| *slot.borrow_mut() = previous_scope);
    SLICE_REMAINING.with(|slot| slot.set(previous_slice));
    SLICE_DEPTH.with(|slot| slot.set(previous_depth));
    match result {
        Ok(value) => Ok(Step::Completed { value }),
        Err(EvalError::ParkEffect(parked)) => {
            // ADR-092 L0: the TYPED flag, not the op string, tells the
            // soft reduction yield from a park — a user or host label
            // that spells the internal op name is still a true park.
            let reduction = parked.reduction_yield;
            let crate::error::ParkedEffect {
                slice,
                deadline,
                op,
                args,
                ..
            } = *parked;
            if reduction {
                // ADR-092 L0: the soft slice ran out at a reduction
                // point — the activation is frozen mid-turn (the
                // interrupted instruction re-executes on resume) and
                // goes to the READY TAIL for its next turn. A yield to
                // the driver, not an error: nothing catchable ever
                // surfaces, and the next turn starts a fresh slice.
                return Ok(Step::Preempted {
                    snapshot: *slice,
                    scope,
                });
            }
            // The scope was read above, before the publication was
            // restored — it is the scope THIS activation entered.
            if op == FUTURE_DEREF_OP {
                // ADR-067: a deref park — the fiber waits for the
                // future's delivery, not for a timer or its next turn.
                let future = match args.iter().next() {
                    Some(Value::Future(cell)) => cell.clone(),
                    _ => {
                        return Err(EvalError::custom(
                            "scheduler: the deref park carries no future",
                        ));
                    }
                };
                return Ok(Step::Awaiting {
                    snapshot: *slice,
                    future,
                    scope,
                });
            }
            // ADR-091 §3.3: a `park` op books a fresh VM-allocated
            // request token when the driver registers the fiber. The
            // label's shape was validated (and the suspension refusals
            // decided) at the perform point, BEFORE the take-down —
            // nothing here can fail any more, so no cleanup obligation
            // is ever lost to a post-take-down validation error.
            let host_request = if op == HOST_IO_OP {
                let Some(Value::Integer(request)) = args.iter().next() else {
                    unreachable!("the VM host park carries its request identity");
                };
                Some(*request as u64)
            } else {
                None
            };
            let wait_label = if op == PARK_OP || host_request.is_some() {
                Some(args.iter().next().cloned().unwrap_or(Value::Nil))
            } else {
                None
            };
            Ok(Step::Parked {
                snapshot: *slice,
                deadline,
                scope,
                wait_label,
                host_request,
            })
        }
        Err(other) => Err(other),
    }
}

/// The driver: run every ready fiber and every due timer to quiescence.
/// Blocking on future timers is bounded by the timers themselves (S2's
/// sleep is milliseconds). Returns the number of fibers that completed.
pub(crate) fn run_quiescent(
    engine: &dyn crate::context::EvalEngine,
    sched: &Rc<RefCell<SchedulerState>>,
) -> Result<usize, EvalError> {
    let mut completed = 0usize;
    let fs = engine.async_fs();
    let net = engine.async_net();
    let procs = engine.async_proc();
    let wake = engine.io_wake();
    loop {
        let wake_checkpoint = wake.as_deref().map(crate::io::IoWake::checkpoint);
        // 0. A cancellation unwind queued by a harvest (ADR-088 §5.1):
        // the fiber's extents close exactly once, before any other
        // fiber takes a turn.
        let next_cancel = sched.borrow_mut().cancelling.pop_front();
        if let Some(id) = next_cancel {
            run_one(engine, sched, id)?;
            continue;
        }
        // Only this VM thread can complete a parked activation.
        if drain_host_completions(engine, sched, fs.as_deref(), net.as_ref(), procs.as_ref()) {
            continue;
        }
        let next_ready = {
            let mut state = sched.borrow_mut();
            let SchedulerState { ready, timers, .. } = &mut *state;
            // A compute fiber can keep the ready queue nonempty indefinitely.
            // Admit due timer wakes at the tail so they get the same turns.
            if !timers.is_empty() {
                let now = Instant::now();
                timers.retain(|(at, id)| {
                    if *at > now {
                        return true;
                    }
                    ready.push_back(*id);
                    false
                });
            }
            ready.pop_front()
        };
        if let Some(id) = next_ready {
            // A fiber that FAILS must not abort the driver before the
            // harvested fibers close their extents: the queued
            // cancellation unwinds still owe their exactly-once
            // cleanup. Drain them first, then report.
            match run_one(engine, sched, id) {
                Ok(true) => completed += 1,
                Ok(false) => {}
                Err(error) => {
                    drain_cancellations(engine, sched)?;
                    // The drained unwinds' recorded failures ride along
                    // with THIS error — and the state is CLEARED, so
                    // nothing lingers into a later, unrelated run!.
                    return Err(fold_recorded_failures(sched, Some(error))
                        .expect("the surfaced error is present"));
                }
            }
            continue;
        }

        let earliest = sched.borrow().timers.iter().map(|(at, _)| *at).min();
        let owner = sched.borrow().id;
        let waiting_fs = fs.as_ref().filter(|backend| backend.has_pending(owner));
        let waiting_net = net.as_ref().filter(|backend| backend.has_pending(owner));
        let waiting_proc = procs.as_ref().filter(|backend| backend.has_pending(owner));
        if waiting_fs.is_some() || waiting_net.is_some() || waiting_proc.is_some() {
            let bound = std::time::Duration::from_millis(50);
            let timeout = earliest.map_or(bound, |at| {
                bound.min(at.saturating_duration_since(Instant::now()))
            });
            if let Some((wake, checkpoint)) = wake.as_ref().zip(wake_checkpoint) {
                wake.wait(checkpoint, timeout);
            } else if let Some(backend) = waiting_net {
                backend.wait(owner, timeout);
            } else if let Some(backend) = waiting_fs {
                backend.wait(owner, timeout);
            } else if let Some(backend) = waiting_proc {
                backend.wait(owner, timeout);
            }
            continue;
        }
        // 3. Nothing runnable now — wait for the earliest timer, if any.
        match earliest {
            Some(at) => {
                let wait = at.saturating_duration_since(Instant::now());
                if !wait.is_zero() {
                    std::thread::sleep(wait);
                }
            }
            None => break,
        }
    }
    sched.borrow_mut().completed_last_run = completed;
    // ADR-064: the cleanup failures observed during the cancellation
    // unwinds reach the host NOW — after every harvested fiber closed
    // its extents (the driver ran to quiescence first, so no fiber's
    // cleanup obligation was dropped). Every recorded failure is
    // reported. ADR-064 decision 2's single-layer rule is per unwind
    // episode — within one episode the first cleanup failure wins and
    // the cleanup's own cleanup folds into the same field (see
    // `run_cleanup_fns`); these reports come from DISTINCT fibers'
    // episodes, so each folds as its own layer with its own cause, and
    // the run boundary sees every failure.
    match fold_recorded_failures(sched, None) {
        Some(report) => Err(report),
        None => Ok(completed),
    }
}

/// Reconcile cancelled waits and expire deadlines before publishing results.
fn drain_host_completions(
    engine: &dyn crate::context::EvalEngine,
    sched: &Rc<RefCell<SchedulerState>>,
    fs: Option<&dyn crate::io::AsyncFsHost>,
    net: Option<&Arc<dyn crate::io::AsyncNetHost>>,
    procs: Option<&Arc<dyn crate::io::AsyncProcHost>>,
) -> bool {
    if fs.is_none() && net.is_none() && procs.is_none() {
        return false;
    }
    let (owner, live) = {
        let scheduler = sched.borrow();
        (scheduler.id, scheduler.live_host_requests())
    };
    let mut delivered = false;
    if let Some(backend) = fs {
        backend.reconcile(owner, &live);
        for request in backend.poll_expired(owner) {
            let error = EvalError::custom("backend-failed: io request deadline exceeded");
            delivered |= sched.borrow_mut().wait_resolve_err(request, error).is_ok();
        }
        delivered |= deliver_host_outcomes(
            engine,
            sched,
            backend.poll(owner),
            |outcome| crate::hostio::open_outcome_value(engine, outcome),
            crate::hostio::dispose_open_outcome,
        );
        // The NON-open FS face (the path operations and the file
        // stream's read/write) rides the same queue. Its completion
        // carries no descriptor, so a lost delivery has nothing to
        // dispose.
        delivered |= deliver_host_outcomes(
            engine,
            sched,
            backend.poll_ops(owner),
            crate::hostio::fs_op_outcome_value,
            |_outcome| {},
        );
    }
    if let Some(backend) = net {
        backend.reconcile(owner, &live);
        for request in backend.poll_expired(owner) {
            delivered |= sched
                .borrow_mut()
                .wait_resolve_err(request, crate::hostnet::timeout())
                .is_ok();
        }
        delivered |= deliver_host_outcomes(
            engine,
            sched,
            backend.poll(owner),
            |outcome| crate::hostnet::outcome_value(engine, backend, outcome),
            |outcome| crate::hostnet::dispose(backend.as_ref(), outcome),
        );
    }
    if let Some(backend) = procs {
        backend.reconcile(owner, &live);
        for request in backend.poll_expired(owner) {
            delivered |= sched
                .borrow_mut()
                .wait_resolve_err(request, crate::hostproc::timeout())
                .is_ok();
        }
        delivered |= deliver_host_outcomes(
            engine,
            sched,
            backend.poll(owner),
            |outcome| crate::hostproc::outcome_value(engine, backend, outcome),
            |outcome| crate::hostproc::dispose(backend.as_ref(), outcome),
        );
    }
    delivered
}

fn deliver_host_outcomes<T>(
    engine: &dyn crate::context::EvalEngine,
    sched: &Rc<RefCell<SchedulerState>>,
    completed: Vec<(u64, T)>,
    convert: impl Fn(T) -> Result<Value, EvalError>,
    dispose: impl Fn(T),
) -> bool {
    let mut delivered = false;
    for (request, outcome) in completed {
        let host_wait = sched
            .borrow()
            .waits
            .get(&request)
            .is_some_and(|entry| entry.host);
        if !host_wait {
            dispose(outcome);
            continue;
        }
        match convert(outcome) {
            Ok(value) => {
                let resolution = sched
                    .borrow_mut()
                    .resolve_wait(request, value.clone(), true);
                if resolution.is_ok() {
                    delivered = true;
                } else {
                    crate::hostio::dispose_delivered_open(engine, &value);
                }
            }
            Err(error) => {
                if sched.borrow_mut().wait_resolve_err(request, error).is_ok() {
                    delivered = true;
                }
            }
        }
    }
    delivered
}

/// Fold the scheduler's recorded cancellation-cleanup failures under
/// `base` and CLEAR the state: the failures must surface with the error
/// that observed them (the run boundary, or the fiber error that
/// triggered the drain) and never linger into an unrelated later `run!`
/// of the same scheduler. Each failure becomes one `WithCleanupError`
/// layer whose cause stays the original error (ADR-064 decision 3).
fn fold_recorded_failures(
    sched: &Rc<RefCell<SchedulerState>>,
    base: Option<EvalError>,
) -> Option<EvalError> {
    let failures = std::mem::take(&mut sched.borrow_mut().cancel_failures);
    base.into_iter().chain(failures).reduce(|cause, cleanup| {
        let span = cause.span_context().clone();
        EvalError::WithCleanupError {
            cause: Box::new(cause),
            cleanup: Box::new(cleanup),
            span,
        }
    })
}

/// Drain the queued cancellation unwinds: every harvested fiber closes
/// its extents exactly once (ADR-088 §5.1). The driver calls this before
/// it surfaces an error, so a failing fiber never abandons another
/// fiber's cleanup obligations. A cleanup failure inside a drain is
/// recorded (ADR-064) and surfaces with the drain's own reports — the
/// drain itself does not abort on the first failure: the remaining
/// fibers still owe their cleanup.
fn drain_cancellations(
    engine: &dyn crate::context::EvalEngine,
    sched: &Rc<RefCell<SchedulerState>>,
) -> Result<(), EvalError> {
    loop {
        let next = sched.borrow_mut().cancelling.pop_front();
        let Some(id) = next else {
            break;
        };
        if let Err(error) = run_one(engine, sched, id)
            && !matches!(error, EvalError::FiberCancelled { .. })
        {
            sched.borrow_mut().cancel_failures.push(error);
        }
    }
    Ok(())
}

/// Drive one fiber activation and book its outcome. Returns true when the
/// fiber ran to completion.
///
/// ADR-067: three outcomes beyond the perform park:
/// - a computed future's fiber delivers its value into the cell and the
///   cell's waiters wake;
/// - a fiber parked on a future's delivery waits for it (it is NOT
///   re-queued — a delivery, not a turn, wakes it);
/// - a computed future's fiber that raises stores the error in the cell
///   (the error is the call's error, rethrown at the deref) instead of
///   aborting the driver.
fn run_one(
    engine: &dyn crate::context::EvalEngine,
    sched: &Rc<RefCell<SchedulerState>>,
    id: u64,
) -> Result<bool, EvalError> {
    let Some(fiber) = sched.borrow_mut().fibers.remove(&id) else {
        // Already gone: a harvested fiber unwound through the other
        // queue reference (a wake raced its cancellation and lost —
        // exactly one activation happens either way).
        return Ok(false);
    };
    if fiber.cancelled {
        // ADR-088 §5.1: the harvested fiber's only activation is its
        // cancellation unwind — the parked body never resumes.
        return run_cancel(engine, sched, fiber);
    }
    let identity = fiber.identity;
    let future = fiber.future.clone();
    let base_layers = fiber.base_layers.clone();
    match run_fiber(engine, sched, fiber) {
        Ok(Step::Completed { value }) => {
            if let Some(cell) = future {
                cell.deliver(value);
                wake_waiters(sched, &cell);
            }
            Ok(true)
        }
        Ok(Step::Parked {
            snapshot,
            deadline,
            scope,
            wait_label,
            host_request,
        }) => {
            // Generic parks get a fresh request identity. Host parks keep the
            // identity already submitted at the perform point. Sleep and yield
            // never enter the wait table.
            let request = match wait_label {
                Some(label) => {
                    let request = host_request.unwrap_or_else(next_request_id);
                    sched.borrow_mut().waits.insert(
                        request,
                        WaitEntry {
                            label,
                            fiber: id,
                            host: host_request.is_some(),
                        },
                    );
                    Some(request)
                }
                None => None,
            };
            sched.borrow_mut().park(
                id,
                Fiber {
                    snapshot: Some(snapshot),
                    entry: None,
                    scope,
                    // The future handle rides every park: a fiber that
                    // computes a future and then parks (a perform park
                    // or a deref park) still OWNS that future, so a
                    // scope cancellation can still cancel it.
                    base_layers: base_layers.clone(),
                    future: future.clone(),
                    identity,
                    waiting: None,
                    // ADR-091 §3.3: the request token rides the park so
                    // a cancellation releases the wait record too.
                    wait_request: request,
                    deliver: None,
                    deliver_error: None,
                    deliver_host_open: None,
                    cancelled: false,
                    cancel_reason: None,
                    preempted: false,
                },
                deadline,
            );
            if deadline.is_none() && request.is_none() {
                // yield: back of the queue for its next turn. A park
                // with a wait request is NOT re-queued — only its
                // resolution (or cancellation) gives it its next
                // activation (ADR-091 §3.3); re-queuing it would resume
                // the body past the perform point without any
                // resolution.
                sched.borrow_mut().ready.push_back(id);
            }
            Ok(false)
        }
        Ok(Step::Preempted { snapshot, scope }) => {
            // ADR-092 L0: the preempted fiber is re-queued at the READY
            // TAIL — the next ready fiber (or a due timer) runs before
            // its next turn, so a pure computation loop cannot starve
            // the queue (round-robin fairness). The future handle rides
            // along: a fiber that computes a future and is preempted
            // still owns it, so a scope cancellation can still cancel
            // it. `preempted` marks the resume: no value is pushed onto
            // the captured stack — the interrupted instruction
            // re-executes.
            sched.borrow_mut().park(
                id,
                Fiber {
                    snapshot: Some(snapshot),
                    entry: None,
                    scope,
                    future: future.clone(),
                    identity,
                    base_layers: base_layers.clone(),
                    waiting: None,
                    wait_request: None,
                    deliver: None,
                    deliver_error: None,
                    deliver_host_open: None,
                    cancelled: false,
                    cancel_reason: None,
                    preempted: true,
                },
                None,
            );
            sched.borrow_mut().ready.push_back(id);
            Ok(false)
        }
        Ok(Step::Awaiting {
            snapshot,
            future: cell,
            scope,
        }) => {
            let id = {
                let mut s = sched.borrow_mut();
                s.next_token += 1;
                s.next_token
            };
            sched.borrow_mut().park(
                id,
                Fiber {
                    snapshot: Some(snapshot),
                    entry: None,
                    scope,
                    // The owning handle survives the deref park too (see
                    // the perform-park arm above).
                    base_layers: base_layers.clone(),
                    future: future.clone(),
                    identity,
                    waiting: Some(cell.clone()),
                    wait_request: None,
                    deliver: None,
                    deliver_error: None,
                    deliver_host_open: None,
                    cancelled: false,
                    cancel_reason: None,
                    preempted: false,
                },
                None,
            );
            // The fiber waits for the delivery: it is not re-queued.
            cell.add_waiter(id);
            Ok(false)
        }
        Err(error) => {
            if let Some(cell) = future {
                // ADR-067: the thunk's error is stored in the cell and
                // rethrown at the deref.
                cell.fail(error);
                wake_waiters(sched, &cell);
                Ok(false)
            } else {
                Err(error)
            }
        }
    }
}

/// Drive a harvested fiber's exactly-once cancellation unwind (ADR-088
/// §5.1, ADR-091 §3.3): reinstate the parked snapshot, end the suspended
/// activation innermost-first — `dynamic-wind` after thunks and
/// `unwind-protect` cleanups run once each under the depth budget
/// (ADR-064; no fuel/grants restoration) — and drop the fiber. The
/// unwind's typed cancellation is the EXPECTED outcome: it means every
/// extent closed. A cleanup that tries to SUSPEND is refused at the
/// perform point before any take-down (see CANCELLATION_UNWIND); a
/// cleanup that FAILS surfaces (ADR-064 double report) instead of being
/// swallowed. A cleanup that caught its own suspension refusal keeps
/// the unwind going — the remaining extents still close exactly once.
fn run_cancel(
    engine: &dyn crate::context::EvalEngine,
    sched: &Rc<RefCell<SchedulerState>>,
    fiber: Fiber,
) -> Result<bool, EvalError> {
    let previous = CURRENT.with(|slot| slot.borrow_mut().replace(Rc::clone(sched)));
    let previous_fiber = CURRENT_FIBER.with(|slot| slot.borrow_mut().replace(fiber.identity));
    // Same activation guard as `run_fiber`: the unwind runs under the
    // harvested fiber's OWN scope. A cleanup that calls `scope-enter!`
    // or spawns a future (`spawn_future` stamps the new fiber with
    // CURRENT_SCOPE) must join THIS fiber's scope — the previous
    // activation's publication is a stale thread-local here, and
    // inheriting it would stamp a sibling's scope onto this unwind's
    // spawns. Restored on the way out, so the next sibling's activation
    // starts from its own publication.
    let previous_scope =
        CURRENT_SCOPE.with(|slot| std::mem::replace(&mut *slot.borrow_mut(), fiber.scope));
    // ADR-091 §3.3: a completion this fiber received but never adopted
    // (cancelled between the wake and the resume) closes its descriptor
    // exactly once — the unclaimed-delivery half of the ownership
    // contract, decided on the VM thread like every other outcome.
    if fiber.deliver_host_open.is_some()
        && let Some(value) = &fiber.deliver
    {
        crate::hostio::dispose_delivered_open(engine, value);
    }
    let reason = fiber
        .cancel_reason
        .clone()
        .unwrap_or_else(|| "cancelled".to_string());
    let outcome = match &fiber.snapshot {
        Some(snapshot) => {
            with_cancellation_unwind(|| engine::unwind_snapshot(engine, snapshot, &reason))
        }
        // A fiber harvested before its first activation holds no extent:
        // nothing to unwind.
        None => Ok(()),
    };
    CURRENT.with(|slot| *slot.borrow_mut() = previous);
    CURRENT_FIBER.with(|slot| *slot.borrow_mut() = previous_fiber);
    CURRENT_SCOPE.with(|slot| *slot.borrow_mut() = previous_scope);
    match outcome {
        Ok(_) | Err(EvalError::FiberCancelled { .. }) => Ok(false),
        // Invariant guard, NOT a re-scheduling point: unwind_snapshot
        // never surfaces a bare park freeze — a cleanup's park folds
        // into `WithCleanupError` (combine_cleanup_failure), and with
        // the perform-point refusal a cleanup cannot park at all. If
        // this arm ever fires, the freeze discipline is broken; refuse
        // loudly instead of re-queueing a mis-resume (the former branch
        // re-queued the unwind immediately — resuming it without any
        // resolution — and left a dangling wait record behind). The
        // refusal is RECORDED, not raised here: the other harvested
        // fibers still owe their exactly-once cleanup, and the driver
        // drains them before the report reaches the host.
        Err(EvalError::ParkEffect(_)) => {
            sched.borrow_mut().cancel_failures.push(EvalError::custom(
                "internal: a cancellation unwind surfaced a bare park freeze; the unwind cannot re-queue it (ADR-088 §5.1)",
            ));
            Ok(false)
        }
        // ADR-064: a cleanup that FAILED during the cancellation is a
        // double report. It must reach the host — but it must NOT abort
        // the driver here: the other harvested fibers still owe their
        // exactly-once cleanup, and dropping them would lose their
        // obligations. The report is recorded and raised when the
        // driver reaches quiescence (see run_quiescent).
        Err(error) => {
            sched.borrow_mut().cancel_failures.push(error);
            Ok(false)
        }
    }
}

/// ADR-067: wake the fibers parked on a delivered (failed, cancelled)
/// future — they re-read the cell's state at their call site.
pub(crate) fn wake_waiters(sched: &Rc<RefCell<SchedulerState>>, cell: &Gc<FutureCell>) {
    let waiters = cell.take_waiters();
    if waiters.is_empty() {
        return;
    }
    let mut state = sched.borrow_mut();
    for waiter in waiters {
        if state.fibers.contains_key(&waiter) {
            state.ready.push_back(waiter);
        }
    }
}

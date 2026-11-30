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
use std::time::Instant;

use crate::error::EvalError;
use crate::gc::Gc;
use crate::value::{FutureCell, Value};
use crate::vm::engine::{self, Continuation};

/// ADR-067: the op name a `deref` park travels under. The VM turns the
/// native's park request into a park slice with this op; the driver
/// reads it back to tell a deref park (the fiber waits for a delivery)
/// from a perform park (the fiber waits for a timer or its next turn).
pub(crate) const FUTURE_DEREF_OP: &str = "future-deref";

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
    /// Cancelled tokens (S2 minimal; S3's scopes grow on top).
    pub(crate) cancelled: HashSet<u64>,
    /// T2-S3: the scope tree — scope id → parent id (0 = the root).
    pub(crate) scopes: HashMap<u64, u64>,
    /// Cancelled scopes: every scope in a cancelled subtree.
    pub(crate) cancelled_scopes: HashSet<u64>,
    pub(crate) next_scope: u64,
    pub(crate) next_token: u64,
    /// ADR-067: the fiber identity counter (stable across parks).
    pub(crate) next_fiber: u64,
    /// Fibers that reached completion during the last `run!`.
    pub(crate) completed_last_run: usize,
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
    /// parked or queued inside it (their resume never happens; the
    /// cancellation unwind runs through the fiber's winds on the NEXT
    /// activation the scope governs, and parked snapshots are dropped).
    pub(crate) fn scope_cancel(&mut self, id: u64) {
        let subtree = self.subtree(id);
        for scope in &subtree {
            self.cancelled_scopes.insert(*scope);
        }
        // ADR-067: cancellation propagates to the thunk's fiber — a
        // computed future whose fiber is harvested can never deliver, so
        // the cell is cancelled and its waiters wake with the
        // cancellation instead of waiting for a delivery that will not
        // come.
        let mut cancelled: Vec<Gc<FutureCell>> = Vec::new();
        self.fibers.retain(|_, fiber| {
            let keep = fiber.scope.map(|s| !subtree.contains(&s)).unwrap_or(true);
            if !keep {
                if let Some(cell) = &fiber.future {
                    cancelled.push(cell.clone());
                }
            }
            keep
        });
        self.ready.retain(|fid| self.fibers.contains_key(fid));
        self.timers.retain(|(_, fid)| self.fibers.contains_key(fid));
        for cell in cancelled {
            cell.cancel();
            for waiter in cell.take_waiters() {
                if self.fibers.contains_key(&waiter) {
                    self.ready.push_back(waiter);
                }
            }
        }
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
        SchedulerState {
            id: next_scheduler_id(),
            registered,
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
        self.next_fiber += 1;
        let identity = self.next_fiber;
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
                future: Some(cell),
                identity,
                waiting: None,
            },
        );
        self.ready.push_back(id);
        identity
    }

    /// ADR-067: hand a fresh identity to a fiber (the plain spawn path).
    pub(crate) fn new_fiber_identity(&mut self) -> u64 {
        self.next_fiber += 1;
        self.next_fiber
    }
}

thread_local! {
    /// ADR-067: the scheduler instance counter.
    static NEXT_SCHEDULER_ID: std::cell::Cell<u64> = const { std::cell::Cell::new(1) };
}

/// ADR-067: the scheduler's instance identity.
fn next_scheduler_id() -> u64 {
    NEXT_SCHEDULER_ID.with(|counter| {
        let id = counter.get();
        counter.set(id + 1);
        id
    })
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
    Parked {
        snapshot: Continuation,
        deadline: Option<Instant>,
        scope: Option<u64>,
    },
    /// ADR-067: the fiber parked on a future's delivery (a `deref`
    /// park). Unlike a perform park, the fiber is NOT re-queued: the
    /// delivery (or the cancellation) wakes it.
    Awaiting {
        snapshot: Continuation,
        future: Gc<FutureCell>,
        scope: Option<u64>,
    },
}

/// Drive one fiber to completion or its next park, given a resumption
/// (snapshot) or an entry. Public to the natives module.
pub(crate) fn run_fiber(
    engine: &dyn crate::context::EvalEngine,
    sched: &Rc<RefCell<SchedulerState>>,
    fiber: Fiber,
) -> Result<Step, EvalError> {
    // Publish the scheduler for the activation: the Perform arm's
    // no-handler path resolves ops through it.
    let previous = CURRENT.with(|slot| slot.borrow_mut().replace(Rc::clone(sched)));
    // ADR-067: publish the fiber's identity for the self-deref
    // deadlock check.
    let previous_fiber = CURRENT_FIBER.with(|slot| slot.borrow_mut().replace(fiber.identity));
    let result = if let Some(entry) = fiber.entry {
        engine::call_value(entry, Vec::new(), engine)
    } else if let Some(snapshot) = &fiber.snapshot {
        let snapshot = if fiber.waiting.is_some() {
            // ADR-067: a deref park resumes at the call site itself — the
            // native re-reads the future's state (delivered / failed /
            // cancelled) — so nothing is pushed onto the captured stack
            // (a perform park pushes the op's resolution value instead).
            snapshot.clone()
        } else {
            engine::resume_snapshot_with(snapshot, Value::Nil)
        };
        engine::run_loop_resumed(engine, &snapshot)
    } else {
        Err(EvalError::custom(
            "scheduler fiber has neither entry nor snapshot",
        ))
    };
    CURRENT.with(|slot| *slot.borrow_mut() = previous);
    CURRENT_FIBER.with(|slot| *slot.borrow_mut() = previous_fiber);
    match result {
        Ok(value) => Ok(Step::Completed { value }),
        Err(EvalError::ParkEffect(parked)) => {
            let crate::error::ParkedEffect {
                slice,
                deadline,
                op,
                args,
                ..
            } = *parked;
            // T2-S3: stamp the parked fiber with the scope it entered, so
            // a scope cancellation can harvest it before its wake.
            let scope = CURRENT_SCOPE.with(|slot| *slot.borrow_mut());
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
            Ok(Step::Parked {
                snapshot: *slice,
                deadline,
                scope,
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
    loop {
        // 1. A ready fiber (spawn order, or a yielded fiber's next turn).
        let next_ready = sched.borrow_mut().ready.pop_front();
        if let Some(id) = next_ready {
            if run_one(engine, sched, id)? {
                completed += 1;
            }
            continue;
        }
        // 2. A due timer; block until the earliest one fires when nothing
        // else is runnable. The clock is consulted only when timers
        // exist — wasm32's std time panics, and this loop runs for every
        // fiber step even without any timer in play.
        let due = {
            let mut s = sched.borrow_mut();
            if s.timers.is_empty() {
                None
            } else {
                let now = Instant::now();
                let idx = s
                    .timers
                    .iter()
                    .enumerate()
                    .find(|(_, (at, _))| *at <= now)
                    .map(|(i, _)| i);
                idx.map(|i| s.timers.swap_remove(i).1)
            }
        };
        if let Some(id) = due {
            if run_one(engine, sched, id)? {
                completed += 1;
            }
            continue;
        }
        // 3. Nothing runnable now — wait for the earliest timer, if any.
        let earliest = sched.borrow().timers.iter().map(|(at, _)| *at).min();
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
    Ok(completed)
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
    let fiber = sched
        .borrow_mut()
        .fibers
        .remove(&id)
        .ok_or_else(|| EvalError::custom("scheduler fiber missing"))?;
    let future = fiber.future.clone();
    let identity = fiber.identity;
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
                    // The future handle rides every park: a fiber that
                    // computes a future and then parks (a perform park
                    // or a deref park) still OWNS that future, so a
                    // scope cancellation can still cancel it.
                    future: future.clone(),
                    identity,
                    waiting: None,
                },
                deadline,
            );
            if deadline.is_none() {
                // yield: back of the queue for its next turn.
                sched.borrow_mut().ready.push_back(id);
            }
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
                    future: future.clone(),
                    identity,
                    waiting: Some(cell.clone()),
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

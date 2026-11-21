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
use crate::value::Value;
use crate::vm::engine::{self, Continuation};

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
    /// The op this fiber parked on (`sleep` / `yield` / registered ops).
    pub(crate) op: String,
}

#[derive(Default)]
pub struct SchedulerState {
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
        self.fibers
            .retain(|_, fiber| fiber.scope.map(|s| !subtree.contains(&s)).unwrap_or(true));
        self.ready.retain(|fid| self.fibers.contains_key(fid));
        self.timers.retain(|(_, fid)| self.fibers.contains_key(fid));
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
}

thread_local! {
    /// The scheduler of the fiber currently executing on this thread.
    /// Published by the driver around each activation; the Perform arm
    /// reads it through `current_scheduler()` on the no-handler path.
    static CURRENT: RefCell<Option<Rc<RefCell<SchedulerState>>>> = const { RefCell::new(None) };
}

/// Run `f` with the current fiber's scheduler, if one is published.
pub(crate) fn with_current<R>(f: impl FnOnce(Option<&Rc<RefCell<SchedulerState>>>) -> R) -> R {
    CURRENT.with(|slot| f(slot.borrow().as_ref()))
}

/// Publish `sched` for the duration of `f` (the driver's per-activation
/// scope), restoring whatever was there before.
pub(crate) fn scoped<R>(sched: &Rc<RefCell<SchedulerState>>, f: impl FnOnce() -> R) -> R {
    let previous = CURRENT.with(|slot| slot.borrow_mut().replace(Rc::clone(sched)));
    let result = f();
    CURRENT.with(|slot| *slot.borrow_mut() = previous);
    result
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
    /// The fiber ran to completion.
    Completed,
    /// The fiber parked: resume it later via `snapshot` (the delivered
    /// value becomes the perform's value), after `deadline` for `sleep`.
    Parked {
        snapshot: Continuation,
        op: String,
        deadline: Option<Instant>,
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
    let result = if let Some(entry) = fiber.entry {
        engine::call_value(entry, Vec::new(), engine).map(|_| ())
    } else if let Some(snapshot) = &fiber.snapshot {
        let snapshot = engine::resume_snapshot_with(snapshot, Value::Nil);
        engine::run_loop_resumed(engine, &snapshot).map(|_| ())
    } else {
        Err(EvalError::custom(
            "scheduler fiber has neither entry nor snapshot",
        ))
    };
    CURRENT.with(|slot| *slot.borrow_mut() = previous);
    match result {
        Ok(()) => Ok(Step::Completed),
        Err(EvalError::ParkEffect(parked)) => {
            let crate::error::ParkedEffect {
                slice,
                op,
                deadline,
                ..
            } = *parked;
            // T2-S3: stamp the parked fiber with the scope it entered, so
            // a scope cancellation can harvest it before its wake.
            let scope = CURRENT_SCOPE.with(|slot| *slot.borrow_mut());
            Ok(Step::Parked {
                snapshot: *slice,
                op,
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
            let fiber = sched
                .borrow_mut()
                .fibers
                .remove(&id)
                .ok_or_else(|| EvalError::custom("scheduler fiber missing"))?;
            match run_fiber(engine, sched, fiber)? {
                Step::Completed => completed += 1,
                Step::Parked {
                    snapshot,
                    op,
                    deadline,
                    scope,
                } => {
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
                            op,
                            scope,
                        },
                        deadline,
                    );
                    if deadline.is_none() {
                        // yield: back of the queue for its next turn.
                        sched.borrow_mut().ready.push_back(id);
                    }
                }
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
            let fiber = sched
                .borrow_mut()
                .fibers
                .remove(&id)
                .ok_or_else(|| EvalError::custom("scheduler fiber missing"))?;
            match run_fiber(engine, sched, fiber)? {
                Step::Completed => completed += 1,
                Step::Parked {
                    snapshot,
                    op,
                    deadline,
                    scope,
                } => {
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
                            op,
                            scope,
                        },
                        deadline,
                    );
                    if deadline.is_none() {
                        sched.borrow_mut().ready.push_back(id);
                    }
                }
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

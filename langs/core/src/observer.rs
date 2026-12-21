//! Execution observation: what actually happened, reported as it happens.
//!
//! The evaluator is the only thing that can say what ran. A trace read
//! off a value, a stdout line, or a source string is a *claim* about
//! execution, and a claim is what this whole architecture exists to
//! avoid trusting. So the observer is a port on the evaluator itself,
//! and it is opt-in:
//!
//! * **off costs nothing.** With no observer the evaluator does not
//!   construct a payload, does not serialize, and does not push to a
//!   container. That is a property of the code path, not a promise.
//! * **on is about semantics.** Events describe branches taken, calls
//!   made, errors raised, macro expansions performed — things that
//!   happened, in the order they happened.
//! * **it holds no product state.** An observer learns what ran; what
//!   that *means* — whether it was allowed, what it cost, whether it may
//!   be published — is the host's decision, made from these events
//!   through its own trust boundary.
//!
//! The core never imports an AI, a harness, or a product. A host that
//! wants a trace installs an [`Observer`]; nothing here knows one exists.
//!
//! The teaching port ([`TeachingObserver`]) is a second consumer with a
//! second contract. The evidence port answers "what ran" and never
//! carries a value; the teaching port answers "show me" and carries
//! argument renderings under explicit caps. The two contracts share one
//! sequence counter — a learner's panel and an evidence log read the
//! same run in the same order — but never each other's payloads.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

// ADR-076/077: espidf (riscv32imc) has no AtomicU64 in std.
#[cfg(target_os = "espidf")]
use portable_atomic::AtomicU64;
#[cfg(not(target_os = "espidf"))]
use std::sync::atomic::AtomicU64;
use std::time::{Duration, Instant};

use crate::span::Span;
use crate::value::Value;

/// What kind of thing happened. A closed set: a host that has never
/// heard of a kind cannot act on it, and adding one is a deliberate
/// change rather than an accident of a string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventKind {
    /// A conditional was evaluated. `detail` names the branch taken.
    Branch,
    /// A function was applied. `detail` names it.
    Call,
    /// A tail call transferred the current frame.
    TailCall,
    /// An error was raised. `detail` carries the message.
    Error,
    /// A macro was expanded. `detail` names the macro.
    MacroExpansion,
    /// A value was returned from a function.
    Return,
}

impl EventKind {
    pub fn as_str(self) -> &'static str {
        match self {
            EventKind::Branch => "branch",
            EventKind::Call => "call",
            EventKind::TailCall => "tail-call",
            EventKind::Error => "error",
            EventKind::MacroExpansion => "macro-expansion",
            EventKind::Return => "return",
        }
    }
}

/// One thing that happened, in the order it happened.
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    /// Dense, ordered, assigned at the observation point. A host can read
    /// events after `N` by this number alone.
    pub sequence: u64,
    pub kind: EventKind,
    /// A short, human-readable fact: a branch name, a macro name, an
    /// error message. Never a value dump — a value can be large, and a
    /// trace that grows with the data is a trace that leaks.
    pub detail: String,
    /// Where it happened, when there is a place it happened.
    pub span: Option<Span>,
}

/// The port. An implementation receives events; it decides what to do
/// with them (record, count, stream, refuse).
/// Extension trait for reading back a concrete observer.
///
/// `Observer` itself is deliberately not `Any`: the hot path calls
/// `on_event` and nothing else, and adding a vtable entry every embedder
/// pays for on every event would be a bad trade. A host that wants to
/// read the events back opts in by implementing this, which is what
/// makes the recorded trace available as data instead of a log line.
pub trait Observer: Send + Sync {
    fn on_event(&self, event: &Event);

    /// The events this observer has recorded, if it records any.
    ///
    /// On the trait rather than a subtrait because the evaluator holds a
    /// `&dyn Observer` and a trait object cannot be coerced to a
    /// subtrait — and because the default answer must be "nothing
    /// recorded", not an empty list that reads like a run that happened
    /// and observed nothing.
    fn recorded_recording(&self) -> Option<Vec<Event>> {
        None
    }
}

/// The state the evaluator carries: a sequence counter, the observer,
/// and an optional wall-clock deadline — the first two absent when
/// A host-initiated pause request (WP-06 slice 3, ADR-032). `requested`
/// is the cross-thread arm; `exec_gate` is single-threaded bookkeeping the
/// per-form loader toggles so a capture never happens inside compilation —
/// a paused compile state has no meaningful "rest of the program" for the
/// resume protocol.
#[derive(Debug)]
pub struct PauseRequest {
    /// The session's shared pause flag — the same handle a concurrent
    /// host sets, so arming per run needs no second bool.
    pub requested: Arc<AtomicBool>,
    pub exec_gate: AtomicBool,
}

impl PauseRequest {
    pub fn new(requested: Arc<AtomicBool>) -> Self {
        Self {
            requested,
            exec_gate: AtomicBool::new(true),
        }
    }

    /// Whether a capture may happen right now: requested and in the
    /// execution phase.
    #[inline]
    pub fn capture_ready(&self) -> bool {
        self.requested.load(Ordering::Relaxed) && self.exec_gate.load(Ordering::Relaxed)
    }
}

/// nobody is watching, the deadline when nothing budgets time.
///
/// Attached through `&self` because a context is shared by every form
/// that evaluates in it, and attaching an observer is a decision the
/// embedder makes once, before anything runs.
#[derive(Default)]
pub struct Observation {
    observer: parking_lot::RwLock<Option<Arc<dyn Observer>>>,
    has_observer: AtomicBool,
    /// The teaching port: a second consumer, separately opted in. Held
    /// behind the same lock shape as `observer` so a host can attach it
    /// at any boundary it owns without touching the evidence port.
    teaching: parking_lot::RwLock<Option<Arc<dyn TeachingObserver>>>,
    has_teaching: AtomicBool,
    sequence: Arc<AtomicU64>,
    /// Per-port payload count. The global counter above is for a
    /// process-wide view; this one is what a test can measure without a
    /// neighbour's run moving the number underneath it.
    payloads: Arc<AtomicU64>,
    /// Evaluation steps spent, against a ceiling. `0` means unbounded:
    /// a normal script is not a suspect, and a budget nobody asked for
    /// would refuse work that is legitimate. A host that executes code
    /// it did not write sets the ceiling; `(loop [] ...)` then stops
    /// instead of running until the machine does.
    fuel: Arc<AtomicU64>,
    /// Ceiling on `fuel`. `0` = unbounded.
    fuel_ceiling: Arc<AtomicU64>,
    /// Current native recursion depth of the evaluator (evaluation
    /// frames on the host stack right now). Goes up and down with
    /// recursion, unlike `fuel`; the guard returned by
    /// [`Observation::enter_depth`] keeps it in sync with unwind.
    depth: Arc<AtomicU64>,
    /// Ceiling on `depth`. `0` = unbounded. A host that runs code it
    /// did not write arms this so runaway recursion reports a
    /// structured error instead of aborting the process.
    depth_ceiling: Arc<AtomicU64>,
    /// Wall-clock deadline, `(start, duration)`. Hosts arm it to bound a
    /// run's time; `None` = no deadline. Guarded by an `AtomicBool` fast
    /// path so the hot-path check pays one relaxed load and no lock when
    /// absent.
    deadline: parking_lot::RwLock<Option<(Instant, Duration)>>,
    has_deadline: AtomicBool,
    /// Cooperative cancellation. A host that owns the `Arc` sets it from
    /// another thread; the fuel checkpoint refuses further work. `None`
    /// = no cancellation requested, so the hot path pays one branch.
    cancel: Option<Arc<AtomicBool>>,
    /// Host-initiated pause (WP-06 slice 3, ADR-032). The request flag is
    /// set from the owning host thread; the capture itself happens only at
    /// the outermost VM loop's dispatch checkpoint while the execution
    /// gate is open. `None` = no pause support armed, one branch fewer.
    pause: Option<Arc<PauseRequest>>,
}

impl Clone for Observation {
    /// A clone shares the observer and the sequence counter: a second
    /// context observing the same run must not renumber its events.
    fn clone(&self) -> Self {
        let obs = self.observer.read().clone();
        let teach = self.teaching.read().clone();
        let deadline = *self.deadline.read();
        Observation {
            has_observer: AtomicBool::new(obs.is_some()),
            observer: parking_lot::RwLock::new(obs),
            has_teaching: AtomicBool::new(teach.is_some()),
            teaching: parking_lot::RwLock::new(teach),
            sequence: Arc::clone(&self.sequence),
            payloads: Arc::clone(&self.payloads),
            fuel: Arc::clone(&self.fuel),
            fuel_ceiling: Arc::clone(&self.fuel_ceiling),
            depth: Arc::clone(&self.depth),
            depth_ceiling: Arc::clone(&self.depth_ceiling),
            has_deadline: AtomicBool::new(deadline.is_some()),
            deadline: parking_lot::RwLock::new(deadline),
            cancel: self.cancel.clone(),
            pause: self.pause.clone(),
        }
    }
}

impl Observation {
    /// Attach an observer. Called before evaluation starts; the sequence
    /// counter is shared, so two contexts observing the same run still
    /// number their events in one order.
    pub fn attach(&self, observer: Arc<dyn Observer>) {
        *self.observer.write() = Some(observer);
        self.has_observer.store(true, Ordering::Release);
    }

    /// Attach the teaching port, separately from the evidence port. A
    /// host installs it at a boundary it owns (a launcher-granted env
    /// name, an explicit API call) — the core never arms it itself.
    pub fn attach_teaching(&self, observer: Arc<dyn TeachingObserver>) {
        *self.teaching.write() = Some(observer);
        self.has_teaching.store(true, Ordering::Release);
    }

    /// Whether the teaching port is attached. The emission sites check
    /// this before rendering any argument, so an unwatched run builds
    /// no teaching payload at all.
    #[inline]
    pub fn teaching_active(&self) -> bool {
        self.has_teaching.load(Ordering::Relaxed)
    }

    /// Report one call on the teaching port. The sequence is assigned
    /// here from the shared counter, so the two ports interleave in one
    /// order. Cheap when detached: the payload was built by the caller
    /// only after it checked [`Observation::teaching_active`].
    pub fn report_teaching_call(&self, event: &mut TeachingCall) {
        let observer = self.teaching.read().clone();
        let Some(observer) = observer else {
            return;
        };
        event.sequence = self.sequence.fetch_add(1, Ordering::Relaxed);
        self.payloads.fetch_add(1, Ordering::Relaxed);
        observer.on_teaching_call(event);
    }

    /// Report a returning frame on the teaching port.
    pub fn report_teaching_return(&self, event: &mut TeachingReturn) {
        let observer = self.teaching.read().clone();
        let Some(observer) = observer else {
            return;
        };
        event.sequence = self.sequence.fetch_add(1, Ordering::Relaxed);
        self.payloads.fetch_add(1, Ordering::Relaxed);
        observer.on_teaching_return(event);
    }

    #[inline]
    pub fn is_active(&self) -> bool {
        self.has_observer.load(Ordering::Relaxed)
    }

    /// The events an attached recording observer has collected.
    ///
    /// The observer is held as a trait object, so this reads through
    /// [`ObserverInspect`] rather than downcasting at the call site: a
    /// `&dyn Observer` cannot be coerced to a subtrait, and pretending
    /// the events are available for an observer that never recorded any
    /// would report an empty trace for a run that was not empty.
    pub fn recorded_events(&self) -> Option<Vec<Event>> {
        let guard = self.observer.read();
        let observer = guard.as_ref()?;
        observer.recorded_recording()
    }

    /// Report one thing that happened.
    ///
    /// The first check is the whole point: with no observer there is no
    /// `String` built, no span copied, no counter touched. The caller
    /// checks `is_active` before computing an argument, so the argument
    /// itself is not built either.
    pub fn report(&self, kind: EventKind, detail: impl FnOnce() -> String, span: Option<Span>) {
        // The read is taken by clone so the payload is built outside the
        // lock, and the whole body is skipped when nobody is watching.
        let observer = self.observer.read().clone();
        let Some(observer) = observer else {
            return;
        };
        let event = Event {
            sequence: self.sequence.fetch_add(1, Ordering::Relaxed),
            kind,
            detail: detail(),
            span,
        };
        self.payloads.fetch_add(1, Ordering::Relaxed);
        observer.on_event(&event);
    }
}

impl Observation {
    /// Bound this context's evaluation to `ceiling` steps. `0` lifts the
    /// bound. A host that runs code it did not write sets this; the
    /// evaluator enforces it, so the program cannot argue itself more time.
    pub fn set_fuel_ceiling(&self, ceiling: u64) {
        self.fuel_ceiling.store(ceiling, Ordering::Relaxed);
        self.fuel.store(0, Ordering::Relaxed);
    }

    /// The armed fuel ceiling, `0` when unbounded. Hosts suspending the
    /// budget for trusted machinery save this first.
    pub fn fuel_ceiling(&self) -> u64 {
        self.fuel_ceiling.load(Ordering::Relaxed)
    }

    /// Impose a wall-clock deadline, counted from now. The fuel
    /// checkpoint refuses work once it expires, so a runaway program is
    /// stopped even when fuel is unbounded.
    pub fn set_deadline(&self, duration: Duration) {
        *self.deadline.write() = Some((Instant::now(), duration));
        self.has_deadline.store(true, Ordering::Release);
    }

    /// Whether an armed wall-clock deadline has expired.
    pub fn is_deadline_expired(&self) -> bool {
        if !self.has_deadline.load(Ordering::Relaxed) {
            return false;
        }
        self.deadline
            .read()
            .is_some_and(|(start, duration)| start.elapsed() > duration)
    }

    /// Arm cooperative cancellation. A concurrent host sets the token;
    /// the next fuel checkpoint refuses work (contract §9).
    pub(crate) fn set_cancel_token(&mut self, token: Arc<AtomicBool>) {
        self.cancel = Some(token);
    }

    /// Arm pause support (ADR-032). The request lives here so the capture
    /// site reaches it without new plumbing through the evaluator; the
    /// run boundary re-arms a fresh request per run.
    pub(crate) fn set_pause_request(&mut self, request: Arc<PauseRequest>) {
        self.pause = Some(request);
    }

    /// Arm a host-initiated pause request (ADR-032) on this observation.
    ///
    /// The flag is the cross-thread arm: setting it makes the next VM
    /// dispatch checkpoint capture a run snapshot (a freeze — nothing
    /// unwinds, nothing runs) and fail the run with
    /// [`crate::error::EvalError::Paused`]. The harness arms the same
    /// flag per run through its session handle; this entry point exists
    /// for embedders and measurement harnesses that drive a context
    /// directly — the ADR-079 capture anchors are its first user, since a
    /// deterministic depth-controlled capture needs the arm to be
    /// reachable from inside the measured program.
    pub fn arm_pause(&mut self, requested: Arc<AtomicBool>) {
        self.pause = Some(Arc::new(PauseRequest::new(requested)));
    }

    /// The armed pause request, if any. Read at the VM's dispatch
    /// checkpoint only — one `Option` branch when unarmed.
    pub(crate) fn pause_request(&self) -> Option<Arc<PauseRequest>> {
        self.pause.clone()
    }

    /// Whether an armed pause request is due for capture right now, read
    /// without cloning the request handle (AR-09). Reads the same two
    /// flags `PauseRequest::capture_ready` reads, in the same order, so
    /// the dispatch tick's poll is observationally the
    /// `pause_request().capture_ready()` sequence it replaces — minus the
    /// per-instruction refcount traffic the handle clone cost.
    #[inline]
    pub(crate) fn pause_due(&self) -> bool {
        self.pause
            .as_ref()
            .is_some_and(|request| request.capture_ready())
    }

    /// Steps spent so far. Mid-run reads can lag the executed instruction
    /// count by less than the VM dispatch loop's fuel block (`FUEL_BLOCK`,
    /// P-4): the loop meters in blocks and flushes the pending tail at run
    /// boundaries and pause captures, so those two reading points are
    /// exact.
    pub fn fuel_spent(&self) -> u64 {
        self.fuel.load(Ordering::Relaxed)
    }

    /// Spend one step. `false` means the charge is refused — ceiling
    /// spent or wall-clock deadline expired: the caller must stop. One
    /// relaxed atomic add per charged unit — the check is one branch on
    /// top of work the evaluator already does. The AST evaluator charges
    /// per node; the VM dispatch loop charges per block (`FUEL_BLOCK`,
    /// P-4) through [`Self::spend_fuel_by`].
    pub fn spend_fuel(&self) -> bool {
        self.spend_fuel_by(1)
    }

    /// Spend `units` steps in one charge. The VM dispatch loop spends a
    /// whole block per charge (P-4): paying an atomic per instruction
    /// there would make the accounting more expensive than the work, so
    /// cancel, deadline, and ceiling refusal are honoured at block
    /// boundaries — their latency, and the meter's lag, is bounded by one
    /// block. `false` means the charge is refused — ceiling spent,
    /// deadline expired, or cancel requested — and the caller must stop.
    pub fn spend_fuel_by(&self, units: u64) -> bool {
        // Cancellation first: it is a request to stop now, not a budget
        // that the program may outlast. One relaxed load when armed.
        if let Some(token) = &self.cancel {
            if token.load(Ordering::Relaxed) {
                return false;
            }
        }
        // Deadline next: fuel may be unbounded, but a deadline is a
        // promise the fuel ceiling has no opinion on. Absent: one relaxed
        // atomic load, nothing allocated, nothing locked.
        if self.has_deadline.load(Ordering::Relaxed) {
            if let Some((start, duration)) = *self.deadline.read() {
                if start.elapsed() > duration {
                    return false;
                }
            }
        }
        let ceiling = self.fuel_ceiling.load(Ordering::Relaxed);
        if ceiling == 0 {
            // Unbounded is not unmeasured: the counter still accumulates
            // so hosts can report real work done (WP-05 observability).
            self.fuel.fetch_add(units, Ordering::Relaxed);
            return true;
        }
        // A saturating add: a ceiling is a bound, and an overflow would
        // wrap into "spent nothing".
        self.fuel
            .fetch_add(units, Ordering::Relaxed)
            .saturating_add(units)
            <= ceiling
    }

    /// Payloads this port has constructed.
    ///
    /// A test instrument, and a real one: the claim that an unobserved
    /// run costs nothing cannot be argued from the code reading
    /// "correct", so it needs a number that moves only when a payload is
    /// really built. Per-port rather than global, so a measurement is
    /// not perturbed by another context observing at the same time.
    pub fn payloads_built(&self) -> u64 {
        self.payloads.load(Ordering::Relaxed)
    }
}

/// Raised one evaluation frame and popped on exit — including unwind.
///
/// The depth counter tracks native recursion *right now*, so a
/// trampolined tail loop that re-enters the evaluator millions of times
/// still hovers around 1: only genuinely nested evaluation raises it.
pub struct DepthGuard<'a>(&'a AtomicU64);

impl Drop for DepthGuard<'_> {
    #[inline]
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Observation {
    /// Bound this context's evaluation to `ceiling` nested evaluation
    /// frames. `0` lifts the bound. The evaluator charges one unit per
    /// native recursion level, so a program that recurses past the
    /// ceiling gets a structured depth error instead of aborting the
    /// host process.
    pub fn set_depth_ceiling(&self, ceiling: u64) {
        self.depth_ceiling.store(ceiling, Ordering::Relaxed);
        self.depth.store(0, Ordering::Relaxed);
    }

    /// Deepest evaluation frame charged so far — the current nesting
    /// level, not a cumulative count.
    pub fn depth_reached(&self) -> u64 {
        self.depth.load(Ordering::Relaxed)
    }

    /// The armed depth ceiling. `0` = unbounded.
    pub fn depth_ceiling(&self) -> u64 {
        self.depth_ceiling.load(Ordering::Relaxed)
    }

    /// Enter one evaluation frame. `Err(())` means the ceiling is
    /// exceeded and the caller must stop — the counter is already
    /// restored, so a rejected entry leaves no residue.
    // `()` is the documented sentinel ("ceiling exceeded", see above);
    // retyping to Option/struct would churn seven call sites for no
    // expressiveness gain.
    #[inline]
    #[allow(clippy::result_unit_err)]
    pub fn enter_depth(&self) -> Result<DepthGuard<'_>, ()> {
        let depth = self.depth.fetch_add(1, Ordering::Relaxed) + 1;
        let ceiling = self.depth_ceiling.load(Ordering::Relaxed);
        if ceiling != 0 && depth > ceiling {
            self.depth.fetch_sub(1, Ordering::Relaxed);
            return Err(());
        }
        Ok(DepthGuard(&self.depth))
    }

    /// Lock-free check that entering one additional frame stays within `depth_ceiling`.
    #[inline]
    pub fn has_depth_headroom(&self) -> bool {
        let ceiling = self.depth_ceiling.load(Ordering::Relaxed);
        ceiling == 0 || self.depth.load(Ordering::Relaxed) < ceiling
    }

    /// Remaining recursion frames before `depth_ceiling` (or `usize::MAX` when unbounded).
    #[inline]
    pub fn depth_remaining(&self) -> usize {
        let ceiling = self.depth_ceiling.load(Ordering::Relaxed);
        if ceiling == 0 {
            usize::MAX
        } else {
            ceiling.saturating_sub(self.depth.load(Ordering::Relaxed)) as usize
        }
    }

    /// True if cancellation, a wall-clock deadline, or a pause request is armed.
    #[inline]
    pub fn is_cancelled(&self) -> bool {
        self.cancel
            .as_ref()
            .is_some_and(|t| t.load(Ordering::Relaxed))
            || self.has_deadline.load(Ordering::Relaxed)
            || self.pause.is_some()
    }
}

/// The port used by a runtime that carries no observer of its own.
///
/// It is permanently off, so `report` costs one branch and nothing else:
/// no payload is built, nothing is serialized, no counter is touched.
pub fn inert() -> &'static Observation {
    static INERT: std::sync::OnceLock<Observation> = std::sync::OnceLock::new();
    INERT.get_or_init(Observation::default)
}

/// An observer that keeps every event, for tests and for a host that
/// batches them into an artifact.
#[derive(Default)]
pub struct RecordingObserver {
    events: parking_lot::Mutex<Vec<Event>>,
}

impl RecordingObserver {
    pub fn new() -> Self {
        RecordingObserver::default()
    }

    pub fn events(&self) -> Vec<Event> {
        self.events.lock().clone()
    }

    pub fn len(&self) -> usize {
        self.events.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl Observer for RecordingObserver {
    fn on_event(&self, event: &Event) {
        self.events.lock().push(event.clone());
    }

    fn recorded_recording(&self) -> Option<Vec<Event>> {
        Some(self.events())
    }
}

// ── the teaching port ────────────────────────────────────────────
//
// Where `Event` is a fact ("a call happened here") and never a value,
// a teaching event is what a learner needs: the call, where it sits,
// and the arguments it received — rendered under caps. The caps ARE
// the contract: a rendering that grew with the data would be a leak
// with a timestamp on it, and "never a value dump" is what keeps the
// evidence port small. These constants bound the teaching port's
// growth instead; the caller checks `teaching_active` before building
// any of it, so an unobserved run pays one branch.

/// Arguments rendered per call, beyond which the rest is an ellipsis.
pub const TEACH_MAX_ARGS: usize = 8;
/// Characters rendered per argument before truncation.
pub const TEACH_ARG_CHARS: usize = 200;
/// Collection nesting rendered before an ellipsis.
pub const TEACH_RENDER_DEPTH: usize = 3;
/// Elements of one collection rendered before an ellipsis.
pub const TEACH_SEQ_WIDTH: usize = 6;

/// One call, as the teaching port reports it.
pub struct TeachingCall {
    /// Assigned at report time from the shared sequence counter, so an
    /// evidence log and a teaching panel interleave in one order.
    pub sequence: u64,
    /// The callee's source-level name when known, `"<fn>"` when not.
    pub name: String,
    /// The CALLER's module name — where the call happens. This is the
    /// redaction boundary: a teaching allowlist matches on this field,
    /// so a loop's decisions are visible while the modules deeper in
    /// (where credentials travel) stay outside the port.
    pub module: String,
    /// The call site inside the caller, when the module carries debug
    /// line information. `0` when unknown.
    pub line: usize,
    pub col: usize,
    /// Call-frame depth at the site (0 = a top-level call).
    pub depth: usize,
    /// True when the call site is a tail call.
    pub tail: bool,
    /// Capped renderings of the arguments, in call order.
    pub args: Vec<String>,
    /// True when any cap was hit — the panel can mark the event honest.
    pub truncated: bool,
}

/// A call returning. The value is reported as its kind only: what a
/// call returned is the program's own business; that it returned is
/// the learner's.
pub struct TeachingReturn {
    pub sequence: u64,
    /// The module whose frame is closing.
    pub module: String,
    pub line: usize,
    pub col: usize,
    pub depth: usize,
    pub value_kind: String,
}

/// The port. Implemented by a host that opted in — a ring buffer, a
/// live panel feed — and installed through
/// [`Observation::attach_teaching`].
pub trait TeachingObserver: Send + Sync {
    fn on_teaching_call(&self, event: &TeachingCall);
    fn on_teaching_return(&self, event: &TeachingReturn);
}

/// Render one value for the teaching port under the caps.
///
/// Collections recurse to [`TEACH_RENDER_DEPTH`] and show
/// [`TEACH_SEQ_WIDTH`] elements; strings quote and truncate; a map's
/// keys are sorted for a stable panel order; anything callable renders
/// as its kind, never its capture state.
pub fn teach_render(value: &Value, depth: usize, truncated: &mut bool) -> String {
    if depth > TEACH_RENDER_DEPTH {
        *truncated = true;
        return "…".into();
    }
    let rendered = match value {
        Value::Nil => "nil".into(),
        Value::Boolean(b) => b.to_string(),
        Value::Integer(i) => i.to_string(),
        Value::Float(f) => f.to_string(),
        Value::Char(c) => format!("\\{}", c.escape_default()),
        Value::String(s) => {
            let shown: String = s.chars().take(TEACH_ARG_CHARS).collect();
            if s.chars().count() > TEACH_ARG_CHARS {
                *truncated = true;
                format!("\"{}…\"", shown)
            } else {
                format!("\"{}\"", s)
            }
        }
        Value::Symbol(s) => (s.clone()).to_string(),
        Value::Keyword(k) => k.to_string(),
        seq if seq.seq_items().is_some() => render_sequence(
            &format!("{}-of", value.value_type()),
            seq.seq_items().unwrap(),
            depth,
            truncated,
        ),
        Value::Map(map) => {
            let mut pairs: Vec<(String, String)> = Vec::new();
            for (key, item) in map.iter() {
                pairs.push((
                    teach_render(key, depth + 1, truncated),
                    teach_render(item, depth + 1, truncated),
                ));
            }
            pairs.sort();
            let mut out = String::from("{");
            if pairs.len() > TEACH_SEQ_WIDTH {
                *truncated = true;
            }
            for (key, item) in pairs.iter().take(TEACH_SEQ_WIDTH) {
                if out.len() > 1 {
                    out.push(' ');
                }
                out.push_str(key);
                out.push(' ');
                out.push_str(item);
            }
            if pairs.len() > TEACH_SEQ_WIDTH {
                out.push_str(&format!(" …(+{})", pairs.len() - TEACH_SEQ_WIDTH));
            }
            out.push('}');
            out
        }
        Value::Function(_) => "#<function>".into(),
        Value::NativeFunction(f) => format!("#<native {}>", f.name()),
        Value::Macro(_) => "#<macro>".into(),
        Value::Condition(c) => format!("#<condition {}>", c.name),
        other => format!("#<{}>", other.value_type()),
    };
    cap_chars(rendered, truncated)
}

fn render_sequence(
    _kind: &str,
    items: &im::Vector<Value>,
    depth: usize,
    truncated: &mut bool,
) -> String {
    let mut out = String::from("[");
    if items.len() > TEACH_SEQ_WIDTH {
        *truncated = true;
    }
    for item in items.iter().take(TEACH_SEQ_WIDTH) {
        if out.len() > 1 {
            out.push(' ');
        }
        out.push_str(&teach_render(item, depth + 1, truncated));
    }
    if items.len() > TEACH_SEQ_WIDTH {
        out.push_str(&format!(" …(+{})", items.len() - TEACH_SEQ_WIDTH));
    }
    out.push(']');
    out
}

fn cap_chars(text: String, truncated: &mut bool) -> String {
    if text.chars().count() > TEACH_ARG_CHARS {
        *truncated = true;
        let shown: String = text.chars().take(TEACH_ARG_CHARS).collect();
        format!("{}…", shown)
    } else {
        text
    }
}

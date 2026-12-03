//! The VM: frames, binding cells, the instruction loop, entry points.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use im::{HashMap as ImHashMap, Vector, vector};

use crate::context::EvalEngine;
use crate::env::Env;
use crate::error::EvalError;
use crate::macros;
use crate::sexp::Sexp;
use crate::special::TailResult;
use crate::value::{Condition, Function, Macro, NativeFn, Value};

use super::*;
use crate::gc::Gc;

// ─── VM entry from the eval layer ────────────────────────────────────────

/// Entry point used by `eval::apply` when a `Value::Function` carries a
/// compiled closure. Returns the produced value (caller wraps in TailResult).
pub fn invoke_function(
    func: &Function,
    args: Vec<Value>,
    engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    let closure = func
        .compiled
        .as_ref()
        .ok_or_else(|| EvalError::custom("invoke_function called on interpreted function"))?;
    invoke_closure(closure, args, &func.env, engine)
}

/// Call a `Value` as a function. Used by native HOFs that need to invoke a
/// possibly-compiled Zio function without going through `eval::apply`.
pub fn call_value(
    func: Value,
    args: Vec<Value>,
    engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    // ADR-050 §3: outer-call entry clears the register (the callee's own
    // `values` delivery re-sets it; the caller's mv context reads after).
    crate::mvalues::clear();
    let mut func = func;
    let mut args = args;
    loop {
        if let Value::Continuation(cont) = &func {
            // ADR-065 / ADR-079 §9.2 (gate 2): the invoke-point refusal
            // runs FIRST — before the multiple-values register is read or
            // delivered (§9.5), so a refusal produces no delivery face.
            barrier_invoke_check(cont)?;
            if cont.delimited && !cont.effect_resumable {
                return Err(EvalError::invalid_form(
                    "effect-cannot-resume: zio/error is abortive",
                ));
            }
            if cont.delimited && args.len() != 1 {
                return Err(EvalError::wrong_arg_count(1, args.len()));
            }
            // `(k v)` through a native/HOF callback is still a control
            // transfer: the unwind runs abandoned cleanups and the owning
            // loop resumes (WP-06). ADR-073: extra values ride the same
            // channel as exec_call — primary + register state.
            let mut resumed = (**cont).clone();
            let delivered = args.first().cloned().unwrap_or(Value::Nil);
            if args.len() > 1 {
                // Full delivery rides the register (see exec_call).
                resumed.values = Some(Arc::new(im::Vector::from_iter(args.iter().cloned())));
            }
            return Err(EvalError::continuation_transfer(resumed, delivered));
        }
        if let Value::Macro(m) = &func {
            if let Some(result) = engine.intercept_macro(m, &args) {
                return result;
            }
            let forms = args
                .iter()
                .map(macros::value_to_sexp)
                .collect::<Result<Vec<_>, _>>()?;
            return macros::apply_macro(m, &forms, &m.env, engine).map(Value::from);
        }
        match crate::eval::apply(func, args, engine)? {
            TailResult::Value(value) => return Ok(value),
            TailResult::TailCall(next, next_args) => {
                func = next;
                args = next_args;
            }
            TailResult::Recur(_) => return Err(EvalError::recur_without_loop()),
        }
    }
}

// ─── Continuation barrier (ADR-065; ADR-079 §9) ──────────────────────────

/// ADR-065 / ADR-079 §9.1 (gate 1): the barrier mark for a capture that
/// happened inside a host call domain. `None` when no domain is open —
/// the capture is outside every host boundary, and the gate-2 refusal is
/// vacuous for it (only gate 3, the run-token ownership check, applies).
fn capture_boundary_mark(
    module: &ModuleArtifact,
    fn_index: usize,
    pc: usize,
    source_id: Option<crate::span::SourceId>,
) -> Option<crate::barrier::BoundaryMark> {
    crate::barrier::current().map(|domain| crate::barrier::BoundaryMark {
        boundary: domain.boundary,
        domain: domain.id,
        // The rejection lands on the CAPTURE point (ADR-079 §9.3,
        // R-ERR-02), so the mark carries it.
        span: crate::error::SpanContext::new(span_at(module, fn_index, pc, source_id)),
    })
}

/// ADR-065 / ADR-079 §9.2 (gate 2): the invoke-point refusal. A
/// continuation captured inside a barrier domain may be invoked while
/// that domain is still open — the in-domain transfer, including one
/// made from inside the callback body, stays legal and the `call_value`
/// transfer channel is unchanged. Invoking it after the domain exited is
/// the ONE action the barrier refuses, unless the session holds the
/// `ContinuationEscape` capability (ADR-079 §9.4) — and that exception
/// lifts gate 2 only; gate 3 (run-token ownership) stays independent.
///
/// The refusal happens at the FRONT of the invoke dispatch, before the
/// multiple-values register is read or delivered (§9.5): the rejection
/// produces no delivery face, and the register is left clean.
fn barrier_invoke_check(cont: &Continuation) -> Result<(), EvalError> {
    let Some(mark) = cont.boundary.as_ref() else {
        return Ok(());
    };
    if crate::barrier::is_active(mark.domain) {
        return Ok(());
    }
    if crate::barrier::escape_allowed() {
        return Ok(());
    }
    // A refusal must not leave a stale delivery behind for the next
    // consumer of the register (ADR-079 §9.5).
    crate::mvalues::clear();
    Err(EvalError::continuation_barrier(
        mark.boundary.keyword(),
        mark.span.clone(),
    ))
}

// ─── VM core ────────────────────────────────────────────────────────────

/// A protected operand-stack region and its lexical environment.
#[derive(Debug, Clone)]
pub(crate) struct HandlerFrame {
    table: Vec<(String, usize, Option<String>)>,
    stack_len: usize,
    env: Gc<Env>,
    error_depth: usize,
    /// Dynamic-chain length when this legacy try/catch table was pushed.
    /// Unwinding compares it with the top dynamic frame's index so an
    /// inner catch never loses an outer dynamic scope (and vice versa):
    /// whichever boundary was pushed later runs first.
    dyn_boundary: usize,
}

#[derive(Debug, Clone)]
pub enum BindingFallback {
    Cell(Gc<RefCell<BindingCell>>),
    Global(String, Gc<Env>),
}

/// Runtime-only binding state; unbound reservations are never language values.
#[derive(Debug, Clone)]
pub enum BindingCell {
    Bound(Value),
    Unbound {
        name: String,
        fallback: Option<BindingFallback>,
        definition_site: Option<crate::span::Span>,
    },
}

unsafe impl crate::gc::Trace for LocalSlot {
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        match self {
            LocalSlot::Inline(cell) => cell.trace(visit),
            LocalSlot::Shared(cell) => cell.trace(visit),
        }
    }
}

unsafe impl crate::gc::Trace for HandlerFrame {
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        self.env.trace(visit);
    }
}

unsafe impl crate::gc::Trace for BindingCell {
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        match self {
            BindingCell::Bound(value) => value.trace(visit),
            BindingCell::Unbound { .. } => {}
        }
    }
}

impl BindingCell {
    fn read(&self, engine: &dyn EvalEngine) -> Result<Value, EvalError> {
        match self {
            Self::Bound(value) => Ok(value.clone()),
            Self::Unbound {
                name,
                fallback,
                definition_site,
            } => {
                if fallback.is_none() || definition_site.is_some() {
                    return Err(EvalError::uninitialized_binding(name, *definition_site));
                }
                match fallback {
                    Some(BindingFallback::Cell(cell)) => cell.borrow().read(engine),
                    Some(BindingFallback::Global(name, env)) => lookup_global(engine, name, env),
                    None => unreachable!("unbound reservations are uninitialized"),
                }
            }
        }
    }

    fn assign_capture(&mut self, value: Value, engine: &dyn EvalEngine) -> Result<(), EvalError> {
        match self {
            Self::Bound(slot) => {
                *slot = value;
                Ok(())
            }
            Self::Unbound {
                fallback,
                definition_site,
                ..
            } => {
                if fallback.is_none() || definition_site.is_some() {
                    *self = Self::Bound(value);
                    return Ok(());
                }
                match fallback {
                    Some(BindingFallback::Cell(cell)) => {
                        cell.borrow_mut().assign_capture(value, engine)
                    }
                    Some(BindingFallback::Global(name, env)) => {
                        set_global(engine, name, value, env)
                    }
                    None => unreachable!("unbound reservations are uninitialized"),
                }
            }
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) enum LocalSlot {
    Inline(BindingCell),
    Shared(Gc<RefCell<BindingCell>>),
}

impl LocalSlot {
    fn read(&self, engine: &dyn EvalEngine) -> Result<Value, EvalError> {
        match self {
            Self::Inline(binding) => binding.read(engine),
            Self::Shared(cell) => cell.borrow().read(engine),
        }
    }

    fn write(&mut self, value: Value) {
        match self {
            Self::Inline(binding) => *binding = BindingCell::Bound(value),
            Self::Shared(cell) => *cell.borrow_mut() = BindingCell::Bound(value),
        }
    }

    fn begin_definition(&mut self, name: String, definition_site: Option<crate::span::Span>) {
        let pending = BindingCell::Unbound {
            name,
            fallback: None,
            definition_site,
        };
        match self {
            Self::Inline(binding) => *binding = pending,
            Self::Shared(cell) => *cell.borrow_mut() = pending,
        }
    }

    fn assign_capture(&mut self, value: Value, engine: &dyn EvalEngine) -> Result<(), EvalError> {
        match self {
            Self::Inline(binding) => binding.assign_capture(value, engine),
            Self::Shared(cell) => cell.borrow_mut().assign_capture(value, engine),
        }
    }

    fn capture(&mut self) -> Gc<RefCell<BindingCell>> {
        if let Self::Inline(binding) = self {
            *self = Self::Shared(Gc::new(RefCell::new(std::mem::replace(
                binding,
                BindingCell::Bound(Value::Nil),
            ))));
        }
        match self {
            Self::Shared(cell) => cell.clone(),
            Self::Inline(_) => unreachable!(),
        }
    }
}

pub(crate) fn invoke_closure(
    closure: &Closure,
    args: Vec<Value>,
    lexical_env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    let module = Arc::clone(&closure.module);
    let record = module
        .functions
        .get(closure.fn_index)
        .ok_or_else(|| EvalError::custom("closure references missing function"))?;
    bind_call(
        Arc::clone(&module),
        closure.fn_index,
        closure.captures.clone(),
        record,
        args,
        lexical_env,
        engine,
    )
}

pub(crate) fn bind_call(
    module: Arc<ModuleArtifact>,
    fn_index: usize,
    captures: Vector<Gc<RefCell<BindingCell>>>,
    record: &FunctionRecord,
    args: Vec<Value>,
    lexical_env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    let mut locals = Vec::new();
    bind_locals(record, captures, args, &mut locals)?;
    run_loop(module, fn_index, locals, lexical_env, engine, None)
}

pub(crate) fn bind_locals(
    record: &FunctionRecord,
    captures: Vector<Gc<RefCell<BindingCell>>>,
    args: Vec<Value>,
    locals: &mut Vec<LocalSlot>,
) -> Result<(), EvalError> {
    let arg_count = args.len();
    bind_locals_iter(record, captures, args.into_iter(), arg_count, locals)
}

/// P-3 (PF-3): bind straight from an argument iterator — the compiled
/// call path feeds `stack.drain(start..)` and skips the intermediate
/// `Vec` the collected variant above builds for the slow paths. Arity is
/// checked from `arg_count` (the drained length), so the error surface —
/// message, category, and the already-truncated stack it unwinds from —
/// is identical to the collected variant.
pub(crate) fn bind_locals_iter<I: Iterator<Item = Value>>(
    record: &FunctionRecord,
    captures: Vector<Gc<RefCell<BindingCell>>>,
    mut args: I,
    arg_count: usize,
    locals: &mut Vec<LocalSlot>,
) -> Result<(), EvalError> {
    let required = record.params.len();
    if record.rest.is_some() {
        if arg_count < required {
            // ADR-044 L1 增补注: same typed under-min as the AST face's
            // Env::bind_variadic — one message across the faces.
            return Err(EvalError::missing_required_arg(required, arg_count));
        }
    } else if arg_count != required {
        return Err(EvalError::wrong_arg_count(required, arg_count));
    }
    let size = record
        .locals
        .max(captures.len() + required + usize::from(record.rest.is_some()));
    locals.clear();
    locals.reserve(size);
    locals.extend(captures.into_iter().map(LocalSlot::Shared));
    locals.extend(
        args.by_ref()
            .take(required)
            .map(|value| LocalSlot::Inline(BindingCell::Bound(value))),
    );
    if record.rest.is_some() {
        locals.push(LocalSlot::Inline(BindingCell::Bound(Value::from_spine(
            Arc::new(args.collect()),
        ))));
    }
    locals.resize_with(size, || LocalSlot::Inline(BindingCell::Bound(Value::Nil)));
    Ok(())
}

/// Suspended compiled calls live here, not on the Rust call stack.
pub(crate) struct CallFrame<'a> {
    module: Arc<ModuleArtifact>,
    fn_index: usize,
    locals: Vec<LocalSlot>,
    env: Gc<Env>,
    stack: Vec<Value>,
    handlers: Vec<HandlerFrame>,
    error_envs: Vec<Gc<Env>>,
    source_id: Option<crate::span::SourceId>,
    pc: usize,
    call_pc: usize,
    /// Depth charge held for as long as this frame is on the VM frame
    /// stack; dropping the frame releases it. The AST evaluator arms the
    /// same guard per application, so a ceiling means the same thing on
    /// both execution faces (bounded_execution contract).
    _depth: crate::observer::DepthGuard<'a>,
}

/// One dynamic condition/restart/cleanup frame (condition contract §3–§5).
/// Lives on a chain shared by every `run_loop` invocation of this thread:
/// nested `call_value` loops inherit the full dynamic chain, so dynamic
/// extent survives calls into compiled functions and native HOF callbacks.
/// Frame pop = dynamic-extent end; there is no separate registry.
///
/// `owner` is the number of suspended call frames (`calls.len()`) when the
/// frame was pushed. Unwinding processes a frame only with the owner
/// activation's exact state (module, locals, operand stack): restart
/// targets jump in the owner's function, cleanup closures capture the
/// owner's bindings, and a callee error never interprets a caller's
/// restart PC or cleanup index in the callee's module.
#[derive(Debug, Clone)]
pub(crate) enum DynFrame {
    /// `(with-handlers ...)` — clauses in source order; dispatch matches
    /// from the end, so a duplicate name selects the last clause.
    WithHandlers {
        clauses: Vec<(String, Value, bool)>,
        owner: usize,
    },
    /// `(restart-case ...)` — name, fixed arity, clause target pc.
    RestartCase {
        clauses: Vec<(String, usize, usize)>,
        stack_len: usize,
        owner: usize,
        env: Gc<Env>,
        error_depth: usize,
        handler_depth: usize,
    },
    /// `(unwind-protect ...)` — one zero-arg function record per cleanup
    /// form; closures are built lazily when the frame is exited.
    /// ADR-063: `id` is the one-shot identity of THIS activation and
    /// `discharged` records that the cleanup set has run — re-entry of a
    /// captured chain reinstates the frame discharged, never re-armed.
    UnwindProtect {
        cleanup_fns: Vec<usize>,
        owner: usize,
        id: u64,
        discharged: bool,
    },
    /// `(dynamic-wind before thunk after)` — the extent's entry and exit
    /// hooks as evaluated function values (WP-06 slice 2). `id` identifies
    /// this activation: escape unwinding runs `after` for abandoned
    /// extents; continuation re-entry runs `before` for extents in the
    /// captured chain that were not live at the invoke site.
    Wind {
        id: u64,
        before: Value,
        after: Value,
        owner: usize,
    },
    /// `(handle body clause...)` — effect handler scope (ADR-043 S1).
    /// Clauses map op symbol → clause closure (the closure receives the
    /// pattern arguments plus the resume continuation). `owner` is the
    /// capturing call depth: the delimited continuation captured at
    /// `Perform` ends at this boundary. The exit continuation captures
    /// the state restored when the handler returns.
    EffectHandler {
        clauses: Vec<(Value, Value)>,
        /// False while this handler's own clause is running. A clause is
        /// dynamically outside the handler it handles, while its saved
        /// continuation retains the active handler snapshot.
        active: bool,
        /// Optional normal-completion transform from a labeled `:return`.
        return_clause: Option<Value>,
        owner: usize,
        /// Index of the body frame in `calls` once the body closure is
        /// invoked: `owner + 1` under the compiler contract
        /// `[:effect-handler n][:closure body][:call 0]`. The delimited
        /// slice captured at `Perform` starts at this depth (the body
        /// frame and everything it calls are the slice; the frame holding
        /// the handle form stays live and is captured in the pending
        /// handle-exit continuation instead).
        body_depth: usize,
        env: Gc<Env>,
        /// The handle-exit continuation, captured at the FIRST perform of
        /// this handler instance (the holder frame is live in `calls`
        /// then) and reused by every later perform of the same instance —
        /// a perform inside a reinstated slice of the same handler does
        /// not have the holder frame in `calls` anymore, but the exit
        /// never changes: the holder stays suspended at the same pc with
        /// the same stack for the whole body extent. `None` until the
        /// first perform stores it.
        exit: Option<Box<Continuation>>,
    },
}

unsafe impl crate::gc::Trace for DynFrame {
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        match self {
            DynFrame::WithHandlers { clauses, .. } => {
                for (_, handler, _) in clauses {
                    handler.trace(visit);
                }
            }
            DynFrame::RestartCase { env, .. } => env.trace(visit),
            DynFrame::UnwindProtect { .. } => {}
            DynFrame::Wind { before, after, .. } => {
                before.trace(visit);
                after.trace(visit);
            }
            DynFrame::EffectHandler {
                clauses,
                env,
                exit,
                return_clause,
                ..
            } => {
                for (op, clause) in clauses {
                    // P1-8 ②: the clause key is a Value (the effect op);
                    // visiting both halves keeps the trace honest for any
                    // future op representation with GC edges.
                    op.trace(visit);
                    clause.trace(visit);
                }
                if let Some(clause) = return_clause {
                    clause.trace(visit);
                }
                env.trace(visit);
                if let Some(exit) = exit {
                    exit.trace(visit);
                }
            }
        }
    }
}

impl DynFrame {
    fn owner_depth(&self) -> usize {
        match self {
            Self::WithHandlers { owner, .. }
            | Self::RestartCase { owner, .. }
            | Self::UnwindProtect { owner, .. }
            | Self::Wind { owner, .. }
            | Self::EffectHandler { owner, .. } => *owner,
        }
    }
}

/// A captured continuation (WP-06, ADR-023): a snapshot of the whole VM
/// frame chain and dynamic extent at the `call-cc` capture point. Frames
/// are cloned, so invoking is multi-shot; environments are shared handles,
/// so `set!` effects persist across invocations; budget keeps charging on
/// re-entry (fuel lives on the engine, never on a frame).
///
/// Owner binding: the snapshot records the run token of the dynamic chain
/// that captured it. Only the chain-owning `run_loop` accepts a transfer;
/// anything else — a later run, a finished session — rejects it.
#[derive(Debug, Clone)]
pub struct Continuation {
    run_token: u64,
    /// P0-5 ②: the Gate-3 fiber half of the ownership stamp — the
    /// scheduler fiber identity executing at capture (`None` = the top
    /// level). The transfer acceptance refuses a continuation invoked
    /// from a different fiber (or across the fiber/top-level edge),
    /// independently of the escape exception.
    fiber: Option<u64>,
    /// Outer suspended frames, bottom-first. Guards are not carried: the
    /// resuming loop re-arms depth for the whole chain (conservatively
    /// held until the run's loop exits).
    frames: Vec<CapturedFrame>,
    /// The capturing frame's exact resumable state (pc = after the call of
    /// the captured function).
    current: CapturedFrame,
    /// The dynamic chain at capture (handlers, restarts, cleanups, winds).
    dyn_frames: Vec<DynFrame>,
    /// ADR-043 S1: true for the delimited slices captured at `Perform`
    /// (the capture ends at the matching handle's boundary, and the
    /// current pc lands on `DeliverPending`). A transfer into a delimited
    /// slice first captures the caller's continuation as the pending
    /// resume target, so the slice's body value flows back to the resume
    /// call site (call-style resume). Full `call-cc` captures leave this
    /// false and transfer exactly as WP-06 defined.
    delimited: bool,
    /// Whether a user effect continuation may be resumed. `zio/error` is abortive.
    effect_resumable: bool,
    /// ADR-073: the multiple-values register state at capture. Re-entry
    /// restores it (mv forms take the full delivery; single-value
    /// positions take the primary — ADR-066). Effect-handler resumes and
    /// pause/restore deliveries stay single-value (mirror boundary,
    /// ADR-050 §6/§7 unchanged).
    values: Option<Arc<im::Vector<Value>>>,
    /// ADR-065 / ADR-079 §9.1 (gate 1): the barrier domain that captured
    /// this continuation, when the capture happened inside a host call
    /// domain. `None` = the capture happened outside every host
    /// boundary, so the gate-2 refusal is vacuous for this value.
    /// Invoking a marked continuation after its domain exited is the one
    /// action the barrier refuses (`:continuation-barrier`).
    boundary: Option<crate::barrier::BoundaryMark>,
}

impl Continuation {
    /// Whether this continuation's captured dynamic chain still holds the
    /// wind extent with `id` — the common-prefix test for transfers (WP-06
    /// slice 2).
    pub(crate) fn has_wind(&self, id: u64) -> bool {
        self.dyn_frames
            .iter()
            .any(|f| matches!(f, DynFrame::Wind { id: w, .. } if *w == id))
    }

    /// ADR-043 S1: whether this is a delimited effect slice (true for
    /// captures at `Perform`; whole `call/cc` captures are false). The
    /// `resume` builtin type-checks on this before delivering.
    pub(crate) fn is_delimited(&self) -> bool {
        self.delimited
    }
}

/// The full resumable state of a paused run (WP-06 slice 3, ADR-032):
/// the VM snapshot of the capturing top-level form's rest, plus the
/// per-form program bookmark — the source and the form index the run
/// continues from once the captured form completes. Held by the session
/// that owns the paused run (same thread, ADR-014); never serialized.
#[derive(Debug, Clone, PartialEq)]
pub struct PausedRunState {
    pub(crate) continuation: Continuation,
    pub(crate) source_name: String,
    pub(crate) source_text: String,
    pub(crate) next_form: usize,
}

/// Cloneable projection of a `CallFrame` without its depth guard.
#[derive(Debug, Clone)]
struct CapturedFrame {
    module: Arc<ModuleArtifact>,
    fn_index: usize,
    locals: Vec<LocalSlot>,
    env: Gc<Env>,
    stack: Vec<Value>,
    handlers: Vec<HandlerFrame>,
    error_envs: Vec<Gc<Env>>,
    source_id: Option<crate::span::SourceId>,
    pc: usize,
    call_pc: usize,
}

impl CapturedFrame {
    fn of(frame: &CallFrame<'_>) -> Self {
        CapturedFrame {
            module: frame.module.clone(),
            fn_index: frame.fn_index,
            locals: frame.locals.clone(),
            env: frame.env.clone(),
            stack: frame.stack.clone(),
            handlers: frame.handlers.clone(),
            error_envs: frame.error_envs.clone(),
            source_id: frame.source_id,
            pc: frame.pc,
            call_pc: frame.call_pc,
        }
    }
}

impl PartialEq for Continuation {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}
impl Eq for Continuation {}

unsafe impl crate::gc::Trace for Continuation {
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        for frame in &self.frames {
            frame.locals.trace(visit);
            frame.env.trace(visit);
            frame.stack.trace(visit);
            frame.error_envs.trace(visit);
            frame.handlers.trace(visit);
        }
        self.current.locals.trace(visit);
        self.current.env.trace(visit);
        self.current.stack.trace(visit);
        self.current.error_envs.trace(visit);
        self.current.handlers.trace(visit);
        self.dyn_frames.trace(visit);
    }
}

static RUN_TOKEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

// P0-5 ④ probe support: the pending-resume depth of the active run(s) on
// this thread. Effect pushes/pops are rare (effect machinery only), so a
// thread-local depth/peak pair costs nothing on ordinary paths. Depth is
// an aggregate across activations and resets only via
// `effect_pending_probe_reset` — a probe resets before its measured run
// and reads the peak after; it never drives behavior.
thread_local! {
    static EFFECT_PENDING_DEPTH: Cell<usize> = const { Cell::new(0) };
    static EFFECT_PENDING_PEAK: Cell<usize> = const { Cell::new(0) };
}

/// Peak `pending_resumes` depth observed since the last probe reset.
#[doc(hidden)]
pub fn effect_pending_peak() -> usize {
    EFFECT_PENDING_PEAK.with(|peak| peak.get())
}

/// Reset the pending-resume depth/peak probe (S2-P4 tail-chain O(1) probe).
#[doc(hidden)]
pub fn effect_pending_probe_reset() {
    EFFECT_PENDING_DEPTH.with(|depth| depth.set(0));
    EFFECT_PENDING_PEAK.with(|peak| peak.set(0));
}

fn effect_pending_push() {
    EFFECT_PENDING_DEPTH.with(|depth| {
        let next = depth.get() + 1;
        depth.set(next);
        EFFECT_PENDING_PEAK.with(|peak| peak.set(peak.get().max(next)));
    });
}

fn effect_pending_pop() {
    EFFECT_PENDING_DEPTH.with(|depth| depth.set(depth.get().saturating_sub(1)));
}

/// Identity of `dynamic-wind` extents. Each activation of
/// `(dynamic-wind ...)` mints a fresh id, so the common-prefix test for
/// continuation re-entry compares extents, not syntactic positions: two
/// activations of the same source form are different extents (WP-06
/// slice 2).
static WIND_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn next_wind_id() -> u64 {
    WIND_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

// Nesting depth of run_loops on this thread. A pause capture (WP-06
// slice 3) is only valid in the outermost loop: an inner loop's frames
// are part of a native callback whose caller state lives in Rust stack
// frames no snapshot can reach. Depth 1 = the loop whose `calls` vec is
// the whole VM-visible chain.
thread_local! {
    static RUN_LOOP_DEPTH: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

struct LoopDepthGuard(Rc<VmDynamicState>);

impl Drop for LoopDepthGuard {
    fn drop(&mut self) {
        let outermost = RUN_LOOP_DEPTH.with(|d| {
            let depth = d.get();
            d.set(depth - 1);
            depth == 1
        });
        if outermost {
            // The dispatch marker only suppresses a second handler pass
            // while one condition is crossing nested run loops. The chain
            // outlives a top-level module execution, but condition cells do
            // not; clear the address before the allocator can reuse it in a
            // later run on the same EvalContext.
            self.0.dispatched.borrow_mut().take();
        }
    }
}

#[cfg(test)]
mod loop_depth_tests {
    use super::*;

    #[test]
    fn outermost_loop_exit_clears_the_condition_dispatch_marker() {
        RUN_LOOP_DEPTH.with(|depth| {
            assert_eq!(depth.get(), 0);
            depth.set(1);
        });
        let state = Rc::new(VmDynamicState::new_token());
        *state.dispatched.borrow_mut() = Some(Gc::new(crate::value::Condition::new(
            "boom",
            im::Vector::new(),
            None,
        )));

        drop(LoopDepthGuard(Rc::clone(&state)));

        assert_eq!(RUN_LOOP_DEPTH.with(Cell::get), 0);
        assert!(state.dispatched.borrow().is_none());
    }

    #[test]
    fn value_slot_tracks_parent_generation_after_warm_resolution() {
        let parent = Gc::new(Env::new(None));
        parent.set("outer-value".into(), Value::Integer(1));
        let child = Gc::new(Env::new(Some(parent.clone())));
        let engine = crate::context::EvalContext::new(child.clone());
        let slot = GlobalSlot::new("outer-value".into(), SlotNs::Value);

        assert_eq!(
            slot.resolve(&child, &engine).unwrap(),
            Value::Integer(1),
            "the first read captures the binding from the parent env"
        );
        parent.set("outer-value".into(), Value::Integer(2));
        assert_eq!(
            slot.resolve(&child, &engine).unwrap(),
            Value::Integer(2),
            "the child path must include the parent generation"
        );
    }
}

#[derive(Default)]
pub(crate) struct VmDynamicState {
    frames: RefCell<Vec<DynFrame>>,
    /// ADR-063: unwind-protect activations whose cleanup set has run,
    /// keyed by the frame's one-shot `id`. Lives across activations of
    /// one executor so a multi-shot continuation re-entry can tell an
    /// already-executed cleanup from one the reentry path bypassed
    /// (which is compensated at the reentry boundary, exactly once).
    discharged_unwind_protects: RefCell<std::collections::HashSet<u64>>,
    // A condition crossing nested VM calls is dispatched once, not at every
    // caller's unwind boundary. Keep its cell alive while the marker is
    // active so allocator address reuse cannot impersonate the same condition;
    // the outermost run-loop guard clears it before the chain is reused.
    dispatched: RefCell<Option<Gc<crate::value::Condition>>>,
    /// Identity of the run that created this chain. Shared by every nested
    /// loop of the same run; a continuation captured under this token can
    /// only be resumed by the chain-owning loop (WP-06).
    run_token: Cell<u64>,
}

impl VmDynamicState {
    fn new_token() -> Self {
        VmDynamicState {
            run_token: Cell::new(RUN_TOKEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed)),
            ..Default::default()
        }
    }
}

impl VmDynamicState {
    fn dispatch(&self, mut error: EvalError, engine: &dyn EvalEngine) -> EvalError {
        'signal: loop {
            let condition = match &error {
                EvalError::Condition { condition, .. } => match condition.as_ref() {
                    Value::Condition(condition) => condition.clone(),
                    _ => return error,
                },
                _ => return error,
            };
            if self
                .dispatched
                .borrow()
                .as_ref()
                .is_some_and(|previous| previous.cell_id() == condition.cell_id())
            {
                return error;
            }
            *self.dispatched.borrow_mut() = Some(condition.clone());
            let mut handlers = Vec::new();
            for (frame, entry) in self.frames.borrow().iter().enumerate().rev() {
                if let DynFrame::WithHandlers { clauses, .. } = entry {
                    for (clause, (name, handler, enabled)) in clauses.iter().enumerate().rev() {
                        if *enabled && *name == condition.name {
                            handlers.push((frame, clause, handler.clone()));
                        }
                    }
                }
            }
            for (frame, clause, handler) in handlers {
                if let Some(DynFrame::WithHandlers { clauses, .. }) =
                    self.frames.borrow_mut().get_mut(frame)
                {
                    clauses[clause].2 = false;
                }
                let result = call_value(handler, vec![Value::Condition(condition.clone())], engine);
                if let Some(DynFrame::WithHandlers { clauses, .. }) =
                    self.frames.borrow_mut().get_mut(frame)
                {
                    clauses[clause].2 = true;
                }
                match result {
                    Ok(_) => {
                        *self.dispatched.borrow_mut() = Some(condition.clone());
                    }
                    Err(next) => {
                        error = next;
                        continue 'signal;
                    }
                }
            }
            return error;
        }
    }
}

// The dynamic chain for the whole thread, tagged with the executor that
// created it. Each `run_loop` invocation records `dyn_base` (chain length
// at entry): error unwinding consumes only frames at or above that
// boundary, so a nested `call_value` loop never pops frames owned by an
// outer loop. Nested loops of the same executor share the chain (dynamic
// extent must survive calls into compiled functions and native HOF
// callbacks); an independent evaluation on the same thread runs on a
// fresh chain and restores the previous one on exit.
std::thread_local! {
    static VM_DYN_FRAMES: RefCell<Option<(usize, Rc<VmDynamicState>)>> =
        const { RefCell::new(None) };
}

/// True only when the active language dynamic chain contains this exact
/// Symbol or Keyword operation id; scheduler registrations are not queried.
pub(crate) fn handles_effect_current(op: &Value) -> bool {
    VM_DYN_FRAMES.with(|slot| {
        slot.borrow().as_ref().is_some_and(|(_, state)| {
            state.frames.borrow().iter().any(|frame| match frame {
                DynFrame::EffectHandler {
                    clauses, active, ..
                } => *active && clauses.iter().any(|(candidate, _)| candidate == op),
                _ => false,
            })
        })
    })
}

/// One decision of the dynamic-frame walk during error unwinding.
pub(crate) enum DynStep {
    /// Frame consumed; keep unwinding.
    Continue,
    /// Run these cleanup function records, then combine failures with the
    /// error being unwound.
    RunCleanup(Vec<usize>),
    /// Run a `dynamic-wind` exit hook (`after`) on the way out; a failure
    /// combines with the error being unwound exactly like a cleanup.
    RunThunk(Value),
    /// Restart transfer: truncate the operand stack, push the invoke
    /// args, and resume normal execution at the clause target.
    Transfer {
        target: usize,
        args: Vector<Value>,
        stack_len: usize,
        env: Gc<Env>,
        error_depth: usize,
        handler_depth: usize,
    },
}

/// What one dispatched instruction did (AR-09). The dispatch closure must
/// never write `module` — the cached fetch record (`fn_record`) borrows it
/// for the whole closure body — so a compiled call carries its frame
/// switch out and the loop applies it: the caller frame is pushed with the
/// old `module` MOVED in (`mem::replace`, no per-call Arc clone), and the
/// current frame enters the callee.
enum Outcome<'a> {
    /// Keep executing in the current frame.
    Continue,
    /// The instruction produced a value for the caller (Return, or a tail
    /// call's native result): pop one frame and deliver.
    Return(Value),
    /// A non-tail compiled call. The loop pushes the caller frame and
    /// switches to the callee; the depth charge is armed in the closure
    /// (same point as before, so a refused charge still surfaces through
    /// the unwind tail with the call's fault_pc).
    Call {
        module: Arc<ModuleArtifact>,
        fn_index: usize,
        locals: Vec<LocalSlot>,
        env: Gc<Env>,
        source_id: Option<crate::span::SourceId>,
        depth: crate::observer::DepthGuard<'a>,
    },
    /// A tail compiled call: the closure already rebound locals and
    /// cleared stack/handlers/error-envs; only the module switch remains.
    Tail { module: Arc<ModuleArtifact> },
}

/// The mutable loop state of one `run_loop` activation (R6): everything the
/// instruction families read and write, gathered out of the former single
/// dispatch-closure scope. SICP 5.2 separates the controller (the
/// fetch/tick/land/unwind loop in `run_loop`) from the per-instruction
/// semantic actions (the `exec_*` family functions below); this struct is
/// the machine state both halves share.
///
/// The AR-09 discipline is unchanged and structural: family functions must
/// never write `module` — the cached fetch record (`fn_record`) borrows the
/// current module for the whole dispatch — so a frame switch is carried out
/// through `Outcome::Call/Tail` and applied by the loop, which is also the
/// only place `fn_record` is re-derived. `fn_record` itself cannot live in
/// this struct (it would borrow `module` out of the same struct it lives
/// in): the loop keeps it as a local rooted in `module_ref`, a shadow `Arc`
/// handle mirroring `state.module`, so the fetch borrow never pins the
/// state borrow. Cost: one `Arc` clone per frame switch, nothing per
/// instruction — the AR-09 fetch path (borrowed record, borrowed
/// instruction) is byte-identical.
pub(crate) struct RunState<'a> {
    module: Arc<ModuleArtifact>,
    fn_index: usize,
    locals: Vec<LocalSlot>,
    env: Gc<Env>,
    stack: Vec<Value>,
    handlers: Vec<HandlerFrame>,
    error_envs: Vec<Gc<Env>>,
    source_id: Option<crate::span::SourceId>,
    pc: usize,
    /// The pc of the instruction being executed: written before the
    /// dispatch tick, read by the pause capture, the compiled-call report,
    /// and the pushed caller frame's `call_pc`. Never written elsewhere.
    fault_pc: usize,
    calls: Vec<CallFrame<'a>>,
    /// The dynamic chain of this run (condition contract §3–§5): shared
    /// across nested `run_loop` invocations of the same executor, so
    /// dynamic extent survives calls into compiled functions and native
    /// HOF callbacks.
    dyn_frames: Rc<VmDynamicState>,
    /// Dynamic-chain length at loop entry: error unwinding consumes only
    /// frames at or above this boundary, so a nested `call_value` loop
    /// never pops frames owned by an outer loop.
    dyn_base: usize,
    /// Depth charge for the resumed frame after a continuation invoke; the
    /// restored chain frames each carry their own charge again.
    resume_depth: Vec<crate::observer::DepthGuard<'a>>,
    /// ADR-043 S1: parked resume targets (LIFO). `Perform` pushes the
    /// handle-exit continuation before invoking a clause; every slice
    /// completion (`DeliverPending`) pops one and transfers the body
    /// value into it. Survives continuation reinstatements — it lives on
    /// the run state, never inside a captured frame. S1 boundary: a host
    /// pause inside an active clause drops these (typed refusal on the
    /// next `DeliverPending`); Scope/pause alignment is S3 work.
    pending_resumes: Vec<Continuation>,
}

// ─── Instruction families (R6, SICP 5.2) ────────────────────────────────
//
// The controller (run_loop) keeps the fetch, the dispatch tick, the
// Outcome landing and the error unwind; each `exec_*` function below is
// the semantic-action table for one instruction family, sharing `RunState`
// and the `Outcome` protocol. Like the dispatch closure they were lifted
// from, family functions never write `state.module` — the fetch record
// borrows it — so a frame switch is carried out through `Outcome::Call` /
// `Outcome::Tail` and applied by the loop. `fault_pc` is loop state, and
// the dyn_base unwind boundary lives in the controller, so both stay
// byte-identical.

/// Operand-stack, binding and control-flow ops: constants, locals,
/// globals, jumps, closure materialization, collection builders. Never
/// switches frames: every arm falls through to `Outcome::Continue`.
fn exec_stack_ops<'a>(
    state: &mut RunState<'a>,
    instr: &Instruction,
    engine: &dyn EvalEngine,
) -> Result<Outcome<'a>, EvalError> {
    match instr {
        Instruction::Const(i) => state
            .stack
            .push(indexed_constant(&state.module.constants, *i)?),
        Instruction::Pop => {
            pop_stack(&mut state.stack)?;
        }
        Instruction::Dup => state.stack.push(
            state
                .stack
                .last()
                .cloned()
                .ok_or_else(|| EvalError::custom("dup on empty stack"))?,
        ),
        Instruction::Local(i) | Instruction::Capture(i) => {
            state.stack.push(
                state
                    .locals
                    .get(*i)
                    .ok_or_else(|| EvalError::custom("local index out of range"))?
                    .read(engine)?,
            );
        }
        Instruction::Store(i) => {
            let value = state
                .stack
                .last()
                .cloned()
                .ok_or_else(|| EvalError::custom("store on empty stack"))?;
            state
                .locals
                .get_mut(*i)
                .ok_or_else(|| EvalError::custom("local index out of range"))?
                .write(value);
        }
        Instruction::StoreCapture(i) | Instruction::SetLocal(i) => {
            let value = state
                .stack
                .last()
                .cloned()
                .ok_or_else(|| EvalError::custom("store on empty stack"))?;
            state
                .locals
                .get_mut(*i)
                .ok_or_else(|| EvalError::custom("local index out of range"))?
                .assign_capture(value, engine)?;
        }
        Instruction::Bind(i) => {
            let value = pop_stack(&mut state.stack)?;
            *state
                .locals
                .get_mut(*i)
                .ok_or_else(|| EvalError::custom("local index out of range"))? =
                LocalSlot::Inline(BindingCell::Bound(value));
        }
        Instruction::Declare(i, name, fallback) => {
            let definition_site = if fallback.is_none() {
                instruction_source_span(
                    &state.module,
                    state.fn_index,
                    state.fault_pc,
                    state.source_id,
                )
            } else {
                None
            };
            let fallback = match fallback {
                Some(BindingSource::Local(index) | BindingSource::Capture(index)) => {
                    if index == i {
                        return Err(EvalError::invalid_form(
                            "declaration cannot fall back to itself",
                        ));
                    }
                    Some(BindingFallback::Cell(
                        state
                            .locals
                            .get_mut(*index)
                            .ok_or_else(|| {
                                EvalError::invalid_form("declaration fallback index out of range")
                            })?
                            .capture(),
                    ))
                }
                Some(BindingSource::Global(name)) => {
                    Some(BindingFallback::Global(name.clone(), state.env.clone()))
                }
                None => None,
            };
            *state
                .locals
                .get_mut(*i)
                .ok_or_else(|| EvalError::invalid_form("declaration index out of range"))? =
                LocalSlot::Inline(BindingCell::Unbound {
                    name: name.clone(),
                    fallback,
                    definition_site,
                });
        }
        Instruction::Global(slot_index) => {
            let slot = state
                .module
                .slots
                .get(*slot_index as usize)
                .ok_or_else(|| EvalError::custom("global slot index out of range"))?;
            state.stack.push(slot.resolve(&state.env, engine)?);
        }
        Instruction::SetGlobal(name) => {
            let value = state
                .stack
                .last()
                .cloned()
                .ok_or_else(|| EvalError::custom("set-global on empty stack"))?;
            set_global(engine, name, value, &state.env)?;
        }
        Instruction::DefineBegin(name) => {
            let definition_site = instruction_source_span(
                &state.module,
                state.fn_index,
                state.fault_pc,
                state.source_id,
            );
            state.env.begin_definition(name.clone(), definition_site);
        }
        Instruction::DefineBeginLocal(index, name) => {
            let definition_site = instruction_source_span(
                &state.module,
                state.fn_index,
                state.fault_pc,
                state.source_id,
            );
            state
                .locals
                .get_mut(*index)
                .ok_or_else(|| EvalError::invalid_form("local definition index out of range"))?
                .begin_definition(name.clone(), definition_site);
        }
        Instruction::DefineIfUnboundBegin(name, target) => {
            let current = match state.env.get_checked(name)? {
                Some(value) => Some(value),
                None => engine.env().get_checked(name)?,
            };
            if let Some(value) = current {
                state.stack.push(value);
                state.pc = *target;
            } else {
                let definition_site = instruction_source_span(
                    &state.module,
                    state.fn_index,
                    state.fault_pc,
                    state.source_id,
                );
                state.env.begin_definition(name.clone(), definition_site);
            }
        }
        Instruction::Define(name) => {
            let value = state
                .stack
                .last()
                .cloned()
                .ok_or_else(|| EvalError::custom("define on empty stack"))?;
            state.env.set(name.clone(), value);
            state.env.set_doc(name, None);
        }
        Instruction::DefineFn(name) => {
            let value = state
                .stack
                .last()
                .cloned()
                .ok_or_else(|| EvalError::custom("define-fn on empty stack"))?;
            state.env.set_fn(name.clone(), value);
        }
        Instruction::DefineIfUnbound(name) => {
            let value = pop_stack(&mut state.stack)?;
            if state.env.is_pending_owned(&name) {
                state.env.set(name.clone(), value.clone());
                state.stack.push(value);
            } else {
                let current = match state.env.get_checked(&name)? {
                    Some(value) => Some(value),
                    None => engine.env().get_checked(&name)?,
                };
                match current {
                    Some(existing) => state.stack.push(existing),
                    None => {
                        state.env.set(name.clone(), value.clone());
                        state.stack.push(value);
                    }
                }
            }
        }
        Instruction::GlobalFn(slot_index) => {
            let slot = state
                .module
                .slots
                .get(*slot_index as usize)
                .ok_or_else(|| EvalError::custom("global slot index out of range"))?;
            state.stack.push(slot.resolve(&state.env, engine)?);
        }
        Instruction::GlobalCall(slot_index) => {
            // ADR-072 strict call head: same slot mechanism as GlobalFn;
            // the slot's Call namespace resolves strictly (see
            // resolve_slot_target).
            let slot = state
                .module
                .slots
                .get(*slot_index as usize)
                .ok_or_else(|| EvalError::custom("global slot index out of range"))?;
            state.stack.push(slot.resolve(&state.env, engine)?);
        }
        Instruction::HeadNotFunction(name) => {
            // Legacy strict-head artifact: preserve its typed rejection.
            return Err(EvalError::head_value_hint(name.clone()));
        }
        Instruction::HeadNotFunctionBinding(source, name) => {
            // The lexical slot may be pending (ADR-062) before it becomes a
            // non-callable value (ADR-072). Read it first so all faces report
            // UninitializedBinding during that interval.
            match source {
                BindingSource::Local(index) | BindingSource::Capture(index) => {
                    state
                        .locals
                        .get(*index)
                        .ok_or_else(|| EvalError::invalid_form("head binding index out of range"))?
                        .read(engine)?;
                }
                BindingSource::Global(name) => {
                    lookup_global(engine, name, &state.env)?;
                }
            }
            return Err(EvalError::head_value_hint(name.clone()));
        }
        Instruction::Jump(target) => state.pc = *target,
        Instruction::JumpFalse(target) => {
            crate::mvalues::clear();
            if !crate::value::is_truthy(&pop_stack(&mut state.stack)?) {
                state.pc = *target;
            }
        }
        Instruction::JumpTrue(target) => {
            crate::mvalues::clear();
            if crate::value::is_truthy(&pop_stack(&mut state.stack)?) {
                state.pc = *target;
            }
        }
        Instruction::Closure(index) => {
            let value = make_function_value(&state.module, *index, &mut state.locals, &state.env)?;
            state.stack.push(value);
        }
        Instruction::VectorN(n) => {
            let start = state
                .stack
                .len()
                .checked_sub(*n)
                .ok_or_else(|| EvalError::custom("vector stack underflow"))?;
            let items = state.stack.drain(start..).collect();
            state.stack.push(Value::Vector(Arc::new(items)));
        }
        Instruction::MapN(n) => {
            let start = state
                .stack
                .len()
                .checked_sub(2 * *n)
                .ok_or_else(|| EvalError::custom("map stack underflow"))?;
            let mut items = state.stack.drain(start..);
            let mut map = ImHashMap::new();
            while let Some(key) = items.next() {
                map.insert(
                    key,
                    items
                        .next()
                        .ok_or_else(|| EvalError::custom("map stack underflow"))?,
                );
            }
            drop(items);
            state.stack.push(Value::Map(map));
        }
        Instruction::QuasiConj(splice) => {
            let item = pop_stack(&mut state.stack)?;
            let Value::Vector(mut items) = pop_stack(&mut state.stack)? else {
                return Err(EvalError::custom("quasiquote accumulator must be vector"));
            };
            if *splice {
                match item {
                    // ADR-040: the accumulator is the boxed handle;
                    // make_mut clones the shared root (O(1)) when
                    // another value still references it.
                    Value::List(values, _) | Value::Vector(values) => {
                        Arc::make_mut(&mut items).extend(values.iter().cloned())
                    }
                    other => {
                        return Err(EvalError::type_error("sequential", other.value_type()));
                    }
                }
            } else {
                Arc::make_mut(&mut items).push_back(item);
            }
            state.stack.push(Value::Vector(items));
        }
        Instruction::QuasiList => {
            let Value::Vector(items) = pop_stack(&mut state.stack)? else {
                return Err(EvalError::custom("quasiquote accumulator must be vector"));
            };
            state.stack.push(Value::from_spine(items));
        }
        // The controller routes by family; this arm only keeps the match
        // exhaustive and turns a routing bug into a loud panic, never into
        // a silently swallowed instruction.
        _ => unreachable!("instruction routed to the wrong family"),
    }
    Ok(Outcome::Continue)
}

/// The perform dispatch shared by the `Perform` instruction and the S2
/// function route (`#'perform` / `funcall` / `apply`, Plan A per ruling
/// #622): walk the dynamic chain innermost-first for an EffectHandler
/// clause matching `op`; nearest wins. Found: capture the delimited slice
/// (the rest of the body from the perform point) and the handle-exit
/// continuation (the pending resume target), park the latter, and invoke
/// the clause closure with the effect args plus the resume value. The
/// clause's caller is the live frame as-is, so its Return lands on the
/// delivery site either to consume the slice completion (resume path) or
/// to transfer into the parked handle-exit continuation (decline path).
///
/// `slice_pc_delta` advances the slice's resume pc past the delivery site
/// a compiled perform emits right after itself (1 for the instruction
/// route; the function route's call site has no such site, so 0).
fn dispatch_perform<'a>(
    state: &mut RunState<'a>,
    engine: &'a dyn EvalEngine,
    op: Value,
    args: Vec<Value>,
    slice_pc_delta: usize,
) -> Result<Outcome<'a>, EvalError> {
    let mut matched: Option<(Value, usize, usize)> = None;
    {
        let frames = state.dyn_frames.frames.borrow();
        for (i, frame) in frames.iter().enumerate().rev() {
            if let DynFrame::EffectHandler {
                clauses,
                body_depth,
                active,
                ..
            } = frame
            {
                if *active {
                    if let Some((_, clause)) = clauses.iter().rev().find(|(name, _)| name == &op) {
                        matched = Some((clause.clone(), *body_depth, i));
                        break;
                    }
                }
            }
        }
    }
    let Some((clause_fn, body_depth, handler_idx)) = matched else {
        // ADR-043 S2: no zio handler — a registered scheduler op
        // parks the fiber (freeze). The slice is captured here so
        // the wake resumes the perform point with the op's value.
        let scheduler_op = match &op {
            Value::Symbol(name) => Some(name.as_str()),
            _ => None,
        };
        let sched_resolves = scheduler_op.is_some_and(crate::vm::scheduler::resolves_current);
        if sched_resolves {
            // The park slice captures the WHOLE fiber (skip 0):
            // there is no handle boundary here — the fiber itself
            // is the delimiter, and the wake reinstates everything
            // from the bottom.
            let holder = 0usize;
            let deadline = match scheduler_op.unwrap_or_default() {
                "sleep" => {
                    // The single argument is the duration in ms.
                    let ms = args.first().and_then(|v| match v {
                        Value::Integer(n) if *n >= 0 => Some(*n as u64),
                        _ => None,
                    });
                    ms.map(|ms| std::time::Instant::now() + std::time::Duration::from_millis(ms))
                }
                _ => None,
            };
            // The snapshot owns only THIS activation's dynamic frames:
            // everything below `dyn_base` belongs to outer
            // activations (the driving script, the driver's other
            // fibers). Capturing the whole chain would steal a
            // foreign extent into the fiber's snapshot — on wake the
            // foreign frame reads as the fiber's own open scope and
            // every later Return/TailCall in it is rejected (实测：
            // 一个在 wind 内挂起的 fiber 会让同 run 的其他 fiber 无法
            // 完成)。The chain drains down to dyn_base — the frozen
            // extent rides in the snapshot, the same discipline the
            // pause capture below applies to the whole chain (ADR-032).
            let own_frames: Vec<DynFrame> = state
                .dyn_frames
                .frames
                .borrow()
                .iter()
                .skip(state.dyn_base)
                .cloned()
                .collect();
            let slice = Continuation {
                run_token: state.dyn_frames.run_token.get(),
                fiber: crate::vm::scheduler::current_fiber(),
                frames: state
                    .calls
                    .iter()
                    .skip(holder)
                    .map(CapturedFrame::of)
                    .collect(),
                current: CapturedFrame {
                    module: state.module.clone(),
                    fn_index: state.fn_index,
                    locals: state.locals.clone(),
                    env: state.env.clone(),
                    stack: state.stack.clone(),
                    handlers: state.handlers.clone(),
                    error_envs: state.error_envs.clone(),
                    source_id: state.source_id,
                    pc: state.pc + slice_pc_delta,
                    call_pc: state.fault_pc,
                },
                dyn_frames: own_frames,
                delimited: true,
                effect_resumable: true,
                // Effect-machinery captures stay single-value: the
                // clause resume delivers its value through the
                // ordinary call channel (mirror boundary, ADR-073
                // decision 3).
                values: None,
                boundary: None,
            };
            state
                .dyn_frames
                .frames
                .borrow_mut()
                .truncate(state.dyn_base);
            let park_args: im::Vector<Value> = args.into_iter().collect();
            return Err(EvalError::park_effect(
                slice,
                scheduler_op.unwrap_or_default().to_owned(),
                deadline,
                park_args,
            ));
        }
        return Err(EvalError::unhandled_effect(&op.to_string()));
    };
    // 1. The handle-exit continuation (pending target). Captured
    // once at this handler's FIRST perform — the holder frame (the
    // one holding the handle form) is live in `calls` then, and
    // under the compiler contract it sits suspended at
    // EndEffectHandler — and stored on the handler frame for every
    // later perform of the same instance: a perform inside a
    // reinstated slice has no holder frame in `calls`, but the
    // exit never changes for the body extent.
    let stored_exit: Option<Continuation> = {
        let frames = state.dyn_frames.frames.borrow();
        frames.get(handler_idx).and_then(|f| match f {
            DynFrame::EffectHandler { exit, .. } => exit.as_ref().map(|e| (**e).clone()),
            _ => None,
        })
    };
    let (pending_exit, push_exit) = match stored_exit {
        Some(exit) => (exit, false),
        None => {
            let holder = body_depth - 1;
            let dyn_chain = state.dyn_frames.frames.borrow();
            let exit_dyn: Vec<DynFrame> = dyn_chain.iter().take(handler_idx + 1).cloned().collect();
            drop(dyn_chain);
            let exit_current = {
                // S1 boundary (WP-06 nested-loop capture): a perform
                // inside a wind before/after thunk or a native HOF
                // callback runs in a nested run_loop whose `calls`
                // cannot see the holder frame — the handle exit is
                // unreachable there. Typed refusal; S3 (Scope/pause
                // alignment) revisits with the fiber work.
                let frame = state.calls.get(holder).ok_or_else(|| {
                    EvalError::invalid_form(
                        "perform cannot reach its handle exit from a wind thunk or native callback (ADR-043 S1 boundary)",
                    )
                })?;
                CapturedFrame {
                    module: frame.module.clone(),
                    fn_index: frame.fn_index,
                    locals: frame.locals.clone(),
                    env: frame.env.clone(),
                    stack: frame.stack.clone(),
                    handlers: frame.handlers.clone(),
                    error_envs: frame.error_envs.clone(),
                    source_id: frame.source_id,
                    pc: frame.pc,
                    call_pc: frame.call_pc,
                }
            };
            let exit = Continuation {
                run_token: state.dyn_frames.run_token.get(),
                fiber: crate::vm::scheduler::current_fiber(),
                frames: state
                    .calls
                    .iter()
                    .take(holder)
                    .map(CapturedFrame::of)
                    .collect(),
                current: exit_current,
                dyn_frames: exit_dyn,
                delimited: false,
                effect_resumable: true,
                values: None,
                boundary: None,
            };
            // Store BEFORE the slice capture, so the slice's dyn
            // snapshot carries the exit for later reinstatements.
            {
                let mut frames = state.dyn_frames.frames.borrow_mut();
                if let Some(DynFrame::EffectHandler { exit: slot, .. }) =
                    frames.get_mut(handler_idx)
                {
                    *slot = Some(Box::new(exit.clone()));
                }
            }
            (exit, true)
        }
    };
    if push_exit {
        // One handle exit target per handler extent. Reperform from a
        // resumed slice reuses the stored exit instead of pushing an
        // identical clone on every tail iteration (S2-P4 O(1)).
        effect_pending_push();
        state.pending_resumes.push(pending_exit);
    }
    // 2. The delimited slice: rest of the body from the perform
    // point. The captured frames START AT THE HOLDER frame (not
    // at the body frame): including the holder keeps the depth
    // coordinates absolute, so the dynamic frames' owner depths
    // (a Wind's owner = the body frame's depth) line up with the
    // restored `calls` exactly as they did at perform time — a
    // body-thunk Return with an open Wind must not read as an
    // unclosed scope. The holder frame never resumes inside the
    // slice: the body-end delivery site always intercepts first,
    // and the transfer unwind discards these frames (multi-shot
    // clones survive).
    let holder = body_depth - 1;
    let slice = Continuation {
        run_token: state.dyn_frames.run_token.get(),
        fiber: crate::vm::scheduler::current_fiber(),
        frames: state
            .calls
            .iter()
            .skip(holder)
            .map(CapturedFrame::of)
            .collect(),
        // pc = the instruction after the post-perform
        // [:deliver-pending] (site 1): the slice is the rest of
        // the body EXCLUDING the clause-return site — it runs to
        // the body-end site (2), which hands the body value to
        // the parked resume target.
        current: CapturedFrame {
            module: state.module.clone(),
            fn_index: state.fn_index,
            locals: state.locals.clone(),
            env: state.env.clone(),
            stack: state.stack.clone(),
            handlers: state.handlers.clone(),
            error_envs: state.error_envs.clone(),
            source_id: state.source_id,
            pc: state.pc + slice_pc_delta,
            call_pc: state.fault_pc,
        },
        dyn_frames: state.dyn_frames.frames.borrow().clone(),
        delimited: true,
        effect_resumable: !matches!(&op, Value::Symbol(name) if name == "zio/error"),
        // Effect-machinery capture stays single-value (mirror
        // boundary, ADR-073 decision 3).
        values: None,
        boundary: capture_boundary_mark(
            &state.module,
            state.fn_index,
            state.fault_pc,
            state.source_id,
        ),
    };
    // The saved slice keeps this handler active. The live clause
    // chain suppresses it so a re-perform finds an outer handler.
    if let Some(DynFrame::EffectHandler { active, .. }) =
        state.dyn_frames.frames.borrow_mut().get_mut(handler_idx)
    {
        *active = false;
    }
    // 3. Invoke the clause closure: args = pattern args + resume.
    // The clause's caller is the live frame as-is (pc already on
    // DeliverPending), so the loop pushes it untouched.
    let resume = Value::Continuation(Gc::new(slice));
    let mut call_args = Vec::with_capacity(args.len() + 1);
    call_args.push(resume);
    call_args.extend(args);
    let arg_count = call_args.len();
    let compiled = match &clause_fn {
        Value::Function(f) => f.compiled.as_ref().map(|c| (Arc::clone(c), f.env.clone())),
        _ => None,
    };
    if let Some((closure, callee_env)) = compiled {
        let next_module = closure.module.clone();
        let target = next_module
            .functions
            .get(closure.fn_index)
            .ok_or_else(|| EvalError::custom("closure references missing function"))?;
        let next_source = next_module
            .source
            .as_ref()
            .map(|source| source.bind(&next_module.name, engine))
            .transpose()?;
        let mut next_locals = Vec::new();
        if let Err(error) = bind_locals_iter(
            target,
            closure.captures.clone(),
            call_args.into_iter(),
            arg_count,
            &mut next_locals,
        ) {
            // P1-6 ①: `%effect-kN` is an internal required slot, not a
            // user parameter. The call frame needs it at slot 0, but its
            // arity diagnostics must expose only the user's payload count.
            return Err(match error {
                EvalError::WrongArgCount {
                    expected,
                    got,
                    span,
                } => EvalError::WrongArgCount {
                    expected: expected.saturating_sub(1),
                    got: got.saturating_sub(1),
                    span,
                },
                EvalError::MissingRequiredArg { min, got, span } => EvalError::MissingRequiredArg {
                    min: min.saturating_sub(1),
                    got: got.saturating_sub(1),
                    span,
                },
                other => other,
            });
        }
        let depth_guard = match engine.observation().enter_depth() {
            Ok(guard) => guard,
            Err(()) => {
                return Err(EvalError::stack_depth_exhausted(
                    engine.observation().depth_reached(),
                    engine.observation().depth_ceiling(),
                ));
            }
        };
        return Ok(Outcome::Call {
            module: next_module,
            fn_index: closure.fn_index,
            locals: next_locals,
            env: callee_env,
            source_id: next_source,
            depth: depth_guard,
        });
    }
    // Clause closures are compiled by the handle form; anything
    // else here would need a nested run whose caller frame this
    // dispatch cannot build — a typed rejection, not a fallback.
    return Err(EvalError::invalid_form(
        "handle clause must be a compiled function",
    ));
}

/// Tail-resume can elide its caller snapshot only when the current VM
/// activation owns a handler body frame. A native HOF callback runs in a
/// nested run_loop that shares dyn frames but cannot return the resumed
/// result through the outer handler's body; there the pending caller is
/// still required even if `resume` is syntactically tail-positioned.
fn tail_resume_has_local_handler(state: &RunState<'_>) -> bool {
    state.dyn_frames.frames.borrow().iter().any(|frame| {
        matches!(frame, DynFrame::EffectHandler { body_depth, .. }
            if *body_depth <= state.calls.len())
    })
}

/// The ADR-043 S1 call-style resume pending: the caller's rest, captured
/// at the invocation site with the stack already in the post-call shape,
/// so the delimited slice's body value flows back there as the call's
/// result. Shared verbatim by the native call face, the compiled call
/// face and the S2 in-frame funcall/apply dispatch (same shape, same
/// single-value register read, same ownership fields).
fn continuation_pending_target(state: &RunState<'_>) -> Continuation {
    Continuation {
        run_token: state.dyn_frames.run_token.get(),
        fiber: crate::vm::scheduler::current_fiber(),
        frames: state.calls.iter().map(CapturedFrame::of).collect(),
        current: CapturedFrame {
            module: state.module.clone(),
            fn_index: state.fn_index,
            locals: state.locals.clone(),
            env: state.env.clone(),
            stack: state.stack.clone(),
            handlers: state.handlers.clone(),
            error_envs: state.error_envs.clone(),
            source_id: state.source_id,
            pc: state.pc,
            call_pc: state.fault_pc,
        },
        dyn_frames: state.dyn_frames.frames.borrow().clone(),
        delimited: false,
        effect_resumable: true,
        values: crate::mvalues::peek(),
        boundary: None,
    }
}

/// Recognize only the registered core native primitive, not an arbitrary
/// host NativeFunction that happens to reuse its display name. This keeps
/// the frame-native call path and ADR-079 host-callback boundary aligned.
fn is_core_native_primitive(nf: &crate::value::NativeFn, name: &str, category: &str) -> bool {
    nf.name() == name
        && nf
            .metadata()
            .is_some_and(|metadata| metadata.category == category)
}

/// Plan A (#622 裁定): `funcall`/`apply` are core Lisp-2 call primitives,
/// not host callbacks. Their callee dispatches in THIS VM frame — the
/// exact frame protocol of the direct-call face — so `perform`/`resume`/
/// `%handles-effect?` traverse the outer `handle` on all four routes
/// (direct, `#'`, `funcall`, `apply`). Nested funcall/apply levels
/// flatten in-frame; a continuation callee still passes the ADR-079 §9.2
/// gate-2 invoke-point check; native and interpreted callees keep the
/// pre-S2 semantics (apply's non-expanding macro-value rejection, the
/// barrier domain for natives, no cross-`run_loop` continuation bridge
/// for HOF callbacks — those stay the ADR-043 S1 boundary until S6b
/// moves `map`/`reduce` into core.zio bytecode).
fn dispatch_call_primitive<'a>(
    state: &mut RunState<'a>,
    engine: &'a dyn EvalEngine,
    record: &FunctionRecord,
    start: usize,
    tail: bool,
    mut spread: bool,
) -> Result<Outcome<'a>, EvalError> {
    // ADR-050 §3: every call entry clears the register (the staleness
    // bound) — same discipline as the faces below.
    crate::mvalues::clear();
    let mut raw: Vec<Value> = state.stack.drain(start..).collect();
    // The primitive itself pops too: from here on the stack is the exact
    // post-call shape, which is what every capture below snapshots.
    pop_stack(&mut state.stack)?;
    // `spread` is the unpacking mode of the level being consumed: false
    // unpacks funcall's positional shape, true applies apply's
    // last-collection spread. The primitive invoked at THIS call site
    // sets the first mode (the `spread` parameter); a callee that is
    // itself one of the two primitives flattens in-frame with its own
    // mode (inductively the same values the nested builtin calls would
    // produce).
    let func;
    let args;
    loop {
        if raw.is_empty() {
            return Err(EvalError::wrong_arg_count_min(1, 0));
        }
        if spread && raw.len() > 1 {
            // ADR-036/ADR-053, verbatim from the apply builtin: leading
            // arguments pass through, the final list/vector/nil spreads.
            let last = raw.pop().expect("len checked above");
            match last {
                Value::List(items, spine_tail) => {
                    raw.extend(items.iter().cloned());
                    if let Some(t) = spine_tail {
                        raw.push((*t).clone());
                    }
                }
                Value::Vector(items) => raw.extend(items.iter().cloned()),
                Value::Nil => {}
                other => {
                    return Err(EvalError::type_error("list or vector", other.value_type()));
                }
            }
        }
        let head = raw.remove(0);
        let head_primitive = match &head {
            Value::NativeFunction(nf) if is_core_native_primitive(nf, "funcall", "collections") => {
                Some(false)
            }
            Value::NativeFunction(nf) if is_core_native_primitive(nf, "apply", "collections") => {
                Some(true)
            }
            _ => None,
        };
        match head_primitive {
            Some(mode) => {
                if raw.is_empty() {
                    return Err(EvalError::wrong_arg_count_min(1, 0));
                }
                spread = mode;
            }
            None => {
                func = head;
                args = raw;
                break;
            }
        }
    }
    match func {
        Value::NativeFunction(ref nf) if is_core_native_primitive(nf, "perform", "effects") => {
            // The native function value is callable, but this core
            // primitive's effect must be dispatched from the live VM
            // frame, outside the generic native-callback boundary.
            if args.is_empty() {
                return Err(EvalError::wrong_arg_count_min(1, 0));
            }
            let op = args[0].clone();
            if !matches!(op, Value::Symbol(_) | Value::Keyword(_)) {
                return Err(EvalError::type_error("symbol or keyword", op.value_type()));
            }
            dispatch_perform(state, engine, op, args[1..].to_vec(), 0)
        }
        Value::Continuation(_) => {
            // The invoke-point face: call_value runs the ADR-079 §9.2
            // gate-2 refusal, the zio/error abortive check and the
            // delimited arg-count check, then raises the transfer whose
            // pending target is captured HERE — the stack is already the
            // post-call shape, exactly the call-site contract.
            match call_value(func, args, engine) {
                Err(EvalError::ContinuationTransfer {
                    continuation,
                    value,
                    pending: None,
                    span,
                }) if continuation.delimited => {
                    if tail && tail_resume_has_local_handler(state) {
                        // A tail invocation whose handler body is in this
                        // frame chain has no caller rest to preserve; omit
                        // the pending target so tail effect chains stay O(1).
                        return Err(EvalError::continuation_transfer(*continuation, *value));
                    }
                    let pending = continuation_pending_target(state);
                    return Err(EvalError::ContinuationTransfer {
                        continuation,
                        value,
                        pending: Some(Box::new(pending)),
                        span,
                    });
                }
                other => {
                    let value = other?;
                    if tail {
                        return Ok(Outcome::Return(value));
                    }
                    state.stack.push(value);
                    return Ok(Outcome::Continue);
                }
            }
        }
        Value::Function(ref f) if f.compiled.is_some() => {
            // In-frame compiled dispatch — the direct call face's exact
            // protocol (report, source bind, depth guard, Outcome), so a
            // perform inside the callee sees the same frame chain the
            // direct route sees.
            let (closure, callee_env) = f
                .compiled
                .as_ref()
                .map(|c| (Arc::clone(c), f.env.clone()))
                .expect("compiled checked by the match guard");
            let next_module = closure.module.clone();
            let target = next_module
                .functions
                .get(closure.fn_index)
                .ok_or_else(|| EvalError::custom("closure references missing function"))?;
            let next_source = next_module
                .source
                .as_ref()
                .map(|source| source.bind(&next_module.name, engine))
                .transpose()?;
            let arg_count = args.len();
            report_compiled_call(
                engine,
                target.name.as_deref(),
                tail,
                &args,
                &state.module.name,
                record
                    .debug
                    .get(state.fault_pc)
                    .copied()
                    .flatten()
                    .unwrap_or((0, 0)),
                state.calls.len(),
            );
            if tail {
                bind_locals_iter(
                    target,
                    closure.captures.clone(),
                    args.into_iter(),
                    arg_count,
                    &mut state.locals,
                )?;
                state.stack.clear();
                state.handlers.clear();
                state.error_envs.clear();
                state.source_id = next_source;
                state.fn_index = closure.fn_index;
                state.env = callee_env.clone();
                state.pc = 0;
                return Ok(Outcome::Tail {
                    module: next_module,
                });
            }
            let mut next_locals = Vec::new();
            bind_locals_iter(
                target,
                closure.captures.clone(),
                args.into_iter(),
                arg_count,
                &mut next_locals,
            )?;
            let depth_guard = match engine.observation().enter_depth() {
                Ok(guard) => guard,
                Err(()) => {
                    return Err(EvalError::stack_depth_exhausted(
                        engine.observation().depth_reached(),
                        engine.observation().depth_ceiling(),
                    ));
                }
            };
            return Ok(Outcome::Call {
                module: next_module,
                fn_index: closure.fn_index,
                locals: next_locals,
                env: callee_env,
                source_id: next_source,
                depth: depth_guard,
            });
        }
        _ => {
            // Native, interpreted, object and macro-value callees keep
            // the pre-S2 builtin semantics: eval::apply's dispatch and
            // TailResult loop, the barrier domain for natives, the
            // non-expanding macro-value rejection.
            let mut step_result = crate::eval::apply(func, args, engine);
            loop {
                match step_result {
                    Err(EvalError::PerformRequest(request)) => {
                        // S2: perform as a function — dispatch with the
                        // live frame so the four routes reach their
                        // handle exit. The slice resumes after this call
                        // site (no [:deliver-pending] site follows it).
                        let crate::error::PerformRequest { op, args, .. } = *request;
                        return dispatch_perform(state, engine, op, args, 0);
                    }
                    Err(EvalError::ContinuationTransfer {
                        continuation,
                        value,
                        pending: None,
                        span,
                    }) if continuation.delimited => {
                        if tail && tail_resume_has_local_handler(state) {
                            return Err(EvalError::continuation_transfer(*continuation, *value));
                        }
                        let pending = continuation_pending_target(state);
                        return Err(EvalError::ContinuationTransfer {
                            continuation,
                            value,
                            pending: Some(Box::new(pending)),
                            span,
                        });
                    }
                    Err(EvalError::FuturePark { future, .. }) => {
                        return Err(capture_future_park(state, *future));
                    }
                    Err(error) => return Err(error),
                    Ok(TailResult::Value(v)) => {
                        if tail {
                            return Ok(Outcome::Return(v));
                        }
                        state.stack.push(v);
                        return Ok(Outcome::Continue);
                    }
                    Ok(TailResult::Recur(_)) => {
                        return Err(EvalError::custom("unexpected recur in funcall"));
                    }
                    Ok(TailResult::TailCall(next, next_args)) => {
                        step_result = crate::eval::apply(next, next_args, engine);
                    }
                }
            }
        }
    }
}

/// Calls, tail calls, `call-cc` capture and `Return`. This family owns the
/// frame-switch protocol: a compiled callee is bound here (P-3: straight
/// off the operand stack's drain) and the switch is carried out through
/// `Outcome::Call`/`Outcome::Tail` for the loop to apply, because the
/// fetch record borrows the caller's module for the whole dispatch. The
/// `record` parameter carries the caller frame's debug table for the two
/// observation reports (compiled call, return) at the dispatching pc —
/// one parameter, and the other families keep the plain `(state, instr,
/// engine)` shape.
fn exec_call<'a>(
    state: &mut RunState<'a>,
    record: &FunctionRecord,
    instr: &Instruction,
    engine: &'a dyn EvalEngine,
) -> Result<Outcome<'a>, EvalError> {
    match instr {
        Instruction::Call(n) | Instruction::TailCall(n) => {
            let tail = matches!(instr, Instruction::TailCall(_));
            if tail {
                let frames = state.dyn_frames.frames.borrow();
                if frames.len() > state.dyn_base
                    && frames
                        .last()
                        .is_some_and(|frame| frame.owner_depth() == state.calls.len())
                {
                    return Err(EvalError::invalid_form(
                        "tail call would discard a dynamic scope",
                    ));
                }
            }
            let start = state
                .stack
                .len()
                .checked_sub(*n)
                .ok_or_else(|| EvalError::custom("call stack underflow"))?;
            // ADR-038 直通派发: the callee is a native, so the
            // arguments lend as the operand stack's own top slice.
            // The compiler pushes the callee FIRST, so it sits at
            // `start - 1`, just below the n arguments — the same
            // layout the drain-then-pop below consumes. No
            // per-call argument buffer, and no TailResult
            // round-trip through call_value → eval::apply.
            // Natives that re-enter the executor (map, eval,
            // load, …) still do so through the existing safe path
            // inside their own bodies (call_value → apply → a
            // run_loop with its own frame chain), so no VM state
            // is shared here.
            if start >= 1 {
                // Plan A (#622 裁定): the two Lisp-2 call primitives
                // dispatch in-frame, BEFORE the barrier domain — they are
                // language call faces, not host callbacks. See
                // dispatch_call_primitive.
                if matches!(&state.stack[start - 1], Value::NativeFunction(nf)
                    if is_core_native_primitive(nf, "funcall", "collections")
                        || is_core_native_primitive(nf, "apply", "collections"))
                {
                    let spread = matches!(&state.stack[start - 1],
                        Value::NativeFunction(nf)
                            if is_core_native_primitive(nf, "apply", "collections"));
                    return dispatch_call_primitive(state, engine, record, start, tail, spread);
                }
                if matches!(&state.stack[start - 1], Value::NativeFunction(nf)
                    if is_core_native_primitive(nf, "perform", "effects"))
                {
                    // Preserve the normal native call's ADR-050 values
                    // register staleness bound even though `perform`
                    // dispatches before entering the native callback face.
                    crate::mvalues::clear();
                    // S2-P1: `#'perform` is a first-class core effect
                    // primitive, not a host callback. Dispatch it in this
                    // VM frame just like the `Perform` instruction so the
                    // language call route does not open ADR-079's
                    // HostCallback domain around the primitive itself.
                    let mut values: Vec<Value> = state.stack.drain(start..).collect();
                    pop_stack(&mut state.stack)?; // discard #'perform
                    if values.is_empty() {
                        return Err(EvalError::wrong_arg_count_min(1, 0));
                    }
                    let op = values.remove(0);
                    return dispatch_perform(state, engine, op, values, 0);
                }
                if let Value::NativeFunction(nf) = &state.stack[start - 1] {
                    // ADR-050 §3: every native call entry clears the
                    // register (the staleness bound). The meta face keeps
                    // its pending delivery in its own state map, so the
                    // VM's clears never touch it.
                    crate::mvalues::clear();
                    // ADR-065 / ADR-079 §9.1: the native-function
                    // callback face is the rs host's cross-host
                    // boundary. The dynamic range of this call — entry to
                    // return — is a barrier domain: a continuation
                    // captured inside it is marked (gate 1) and may not
                    // be invoked after the domain exits (gate 2).
                    let _barrier = crate::barrier::enter(crate::barrier::Boundary::HostCallback);
                    let result = match nf.call(&state.stack[start..], engine) {
                        Ok(result) => result,
                        Err(EvalError::ContinuationTransfer {
                            continuation,
                            value,
                            pending: None,
                            span,
                        }) if continuation.delimited => {
                            if tail && tail_resume_has_local_handler(state) {
                                return Err(EvalError::ContinuationTransfer {
                                    continuation,
                                    value,
                                    pending: None,
                                    span,
                                });
                            }
                            // ADR-043 S1: retain the native callback's
                            // caller target when the handler body is in a
                            // different run_loop, even for syntactic tail
                            // position; only an in-frame tail resume elides.
                            state.stack.truncate(start - 1);
                            let pending = continuation_pending_target(state);
                            return Err(EvalError::ContinuationTransfer {
                                continuation,
                                value,
                                pending: Some(Box::new(pending)),
                                span,
                            });
                        }
                        Err(EvalError::FuturePark { future, .. }) => {
                            // ADR-067: a `deref` park request — the
                            // calling fiber waits for the future's
                            // delivery. The park slice is captured HERE,
                            // at the native call site, with the ADR-079
                            // park shape: the fiber's own frame chain,
                            // the own dynamic frames drained to
                            // `dyn_base`, values `None`, freeze (no
                            // hooks, no collection). The captured call
                            // site stays intact: the resume re-executes
                            // the native, which re-reads the future's
                            // state (delivered / failed / cancelled).
                            return Err(capture_future_park(state, *future));
                        }
                        Err(error) => return Err(error),
                    };
                    state.stack.truncate(start - 1);
                    if tail {
                        return Ok(Outcome::Return(result));
                    }
                    state.stack.push(result);
                    return Ok(Outcome::Continue);
                }
            }
            // P-3 (PF-3): compiled calls bind straight off the
            // operand stack's drain — no intermediate Vec. The
            // callee is still on the stack here, so the peek below
            // reads the compiled closure and its env in place (the
            // env clone replaces the in-branch `f.env.clone()` the
            // old path paid anyway); the report borrows the
            // un-drained args. The drain lives in a scope where it
            // is either MOVED into `bind_locals_iter` (borrow ends
            // when the callee drops it) or collected by the
            // fallthrough — after the scope, `stack` is free again
            // for the pop and the fallback paths.
            // ADR-050 §3: a COMPILED call entry clears the register (the
            // callee's own values delivery re-sets it) — the staleness
            // bound for plain function calls.
            crate::mvalues::clear();
            let arg_count = state.stack.len() - start;
            let compiled = match &state.stack[start - 1] {
                Value::Function(f) => f.compiled.as_ref().map(|c| (Arc::clone(c), f.env.clone())),
                _ => None,
            };
            let compiled_target = match compiled.as_ref() {
                Some((c, _)) => Some(
                    c.module
                        .functions
                        .get(c.fn_index)
                        .ok_or_else(|| EvalError::custom("closure references missing function"))?,
                ),
                None => None,
            };
            if let Some(target) = compiled_target {
                // The bytecode path was invisible to the
                // evidence port ("invoke_function emits
                // nothing"); both ports report here now.
                // P-1 (PF-1): the callee name is borrowed;
                // the clone lives inside the ports' gate.
                report_compiled_call(
                    engine,
                    target.name.as_deref(),
                    tail,
                    &state.stack[start..],
                    &state.module.name,
                    record
                        .debug
                        .get(state.fault_pc)
                        .copied()
                        .flatten()
                        .unwrap_or((0, 0)),
                    state.calls.len(),
                );
            }
            let args: Vec<Value> = {
                let args_iter = state.stack.drain(start..);
                if let (Some((closure, callee_env)), Some(target)) =
                    (compiled.as_ref(), compiled_target)
                {
                    let next_module = closure.module.clone();
                    let next_source = next_module
                        .source
                        .as_ref()
                        .map(|source| source.bind(&next_module.name, engine))
                        .transpose()?;
                    if tail {
                        bind_locals_iter(
                            target,
                            closure.captures.clone(),
                            args_iter,
                            arg_count,
                            &mut state.locals,
                        )?;
                        state.stack.clear();
                        state.handlers.clear();
                        state.error_envs.clear();
                        state.source_id = next_source;
                        state.fn_index = closure.fn_index;
                        state.env = callee_env.clone();
                        state.pc = 0;
                        // The module write itself moves out of the
                        // closure (AR-09): `fn_record` borrows the
                        // caller's module for the whole closure
                        // body, so the switch is carried out and
                        // the loop applies it at the point the
                        // in-place assignment used to run.
                        return Ok(Outcome::Tail {
                            module: next_module,
                        });
                    }
                    let mut next_locals = Vec::new();
                    bind_locals_iter(
                        target,
                        closure.captures.clone(),
                        args_iter,
                        arg_count,
                        &mut next_locals,
                    )?;
                    // The callee sat below the drained args; the
                    // drain borrow only ended when `bind_locals_iter`
                    // dropped it, so the pop happens here, not before
                    // the branch — the pushed caller frame must not
                    // inherit the callee (the old path popped it
                    // before binding).
                    pop_stack(&mut state.stack)?;
                    let depth_guard = match engine.observation().enter_depth() {
                        Ok(guard) => guard,
                        Err(()) => {
                            return Err(EvalError::stack_depth_exhausted(
                                engine.observation().depth_reached(),
                                engine.observation().depth_ceiling(),
                            ));
                        }
                    };
                    // The caller frame is pushed by the LOOP, not
                    // here (AR-09): pushing needs the old `module`
                    // MOVED into the frame (`mem::replace`), and
                    // the closure must not write `module` while
                    // `fn_record` borrows it. The loop-side push
                    // reads the caller's fn_index/pc/source_id/env
                    // from the loop state exactly as this arm
                    // would have.
                    return Ok(Outcome::Call {
                        module: next_module,
                        fn_index: closure.fn_index,
                        locals: next_locals,
                        env: callee_env.clone(),
                        source_id: next_source,
                        depth: depth_guard,
                    });
                }
                // Non-compiled targets: continuation transfers and
                // the call_value fallback still want owned args —
                // collect from the same drain the compiled path
                // skipped.
                args_iter.collect()
            };
            let func = pop_stack(&mut state.stack)?;
            if let Value::Continuation(cont) = &func {
                // ADR-065 / ADR-079 §9.2 (gate 2): the compiled call face
                // is an invoke point — the refusal runs FIRST, before the
                // multiple-values register is read or delivered (§9.5).
                barrier_invoke_check(cont)?;
                if cont.delimited && !cont.effect_resumable {
                    return Err(EvalError::invalid_form(
                        "effect-cannot-resume: zio/error is abortive",
                    ));
                }
                if cont.delimited && args.len() != 1 {
                    return Err(EvalError::wrong_arg_count(1, args.len()));
                }
                // Multi-shot invoke is a control transfer, not a
                // call: unwind to the owning loop and resume the
                // snapshot with the delivered value. ADR-073: the
                // multi-value re-entry channel is
                // `(multiple-value-call k …)` — the first value is the
                // delivered primary, the rest become the register state
                // at the resume point (mv forms take the full delivery,
                // single-value positions take the primary — ADR-066).
                let mut resumed = (**cont).clone();
                let delivered = args.first().cloned().unwrap_or(Value::Nil);
                if args.len() > 1 {
                    // The carried register is the FULL delivery (primary
                    // included): MvBind reads its slots from the register,
                    // and the pushed primary answers single-value
                    // positions (ADR-066).
                    resumed.values = Some(Arc::new(im::Vector::from_iter(args.iter().cloned())));
                }
                if cont.delimited {
                    // ADR-043 S1 call-style resume: capture the caller rest
                    // only for non-tail invocations. In tail position, the
                    // resumed body result is the caller result itself; the
                    // extra pending target would grow linearly on a
                    // tail-perform/resume chain (S2-P4).
                    if tail && tail_resume_has_local_handler(state) {
                        return Err(EvalError::continuation_transfer(resumed, delivered));
                    }
                    let pending = continuation_pending_target(state);
                    return Err(EvalError::continuation_transfer_pending(
                        resumed, delivered, pending,
                    ));
                }
                return Err(EvalError::continuation_transfer(resumed, delivered));
            }
            if tail {
                return call_value(func, args, engine).map(Outcome::Return);
            }
            state.stack.push(call_value(func, args, engine)?);
        }
        Instruction::CallCC(resume_pc) => {
            // Capture the whole resumable state. The compiler emits
            // `[:call-cc target][:call 1]`; the resume point is the
            // instruction after the call, where the delivered value
            // becomes the value of the `call-cc` expression.
            //
            // The snapshot must record the stack AS THE RESUME POINT
            // WILL SEE IT: the pending call below consumes its callee
            // (the top entry here) plus the continuation pushed right
            // after, and the delivered value takes the callee's place.
            // Snapshotting the live stack verbatim would strand the
            // callee under the delivered value, and a resume into a
            // non-tail position — an outer `[:call n]` still collecting
            // arguments — would then read the last evaluated argument
            // as the callee. Tail and top-level forms hid the bug: the
            // instructions there (Return, form exit) only ever take
            // the stack top. The live stack keeps the callee for the
            // `[:call 1]` that follows.
            let pending_callee = pop_stack(&mut state.stack)?;
            let continuation = Continuation {
                run_token: state.dyn_frames.run_token.get(),
                fiber: crate::vm::scheduler::current_fiber(),
                frames: state.calls.iter().map(CapturedFrame::of).collect(),
                current: CapturedFrame {
                    module: state.module.clone(),
                    fn_index: state.fn_index,
                    locals: state.locals.clone(),
                    env: state.env.clone(),
                    stack: state.stack.clone(),
                    handlers: state.handlers.clone(),
                    error_envs: state.error_envs.clone(),
                    source_id: state.source_id,
                    pc: *resume_pc,
                    call_pc: state.fault_pc,
                },
                dyn_frames: state.dyn_frames.frames.borrow().clone(),
                delimited: false,
                effect_resumable: true,
                values: crate::mvalues::peek(),
                // ADR-065 / ADR-079 §9.1 (gate 1): a capture inside a
                // host call domain is marked with that domain.
                boundary: capture_boundary_mark(
                    &state.module,
                    state.fn_index,
                    state.fault_pc,
                    state.source_id,
                ),
            };
            state.stack.push(pending_callee);
            state.stack.push(Value::Continuation(Gc::new(continuation)));
        }
        Instruction::Return => {
            let frames = state.dyn_frames.frames.borrow();
            if frames.len() > state.dyn_base
                && frames
                    .last()
                    .is_some_and(|frame| frame.owner_depth() == state.calls.len())
            {
                return Err(EvalError::invalid_form(
                    "return with an unclosed dynamic scope",
                ));
            }
            drop(frames);
            let value = state.stack.pop().unwrap_or(Value::Nil);
            report_return(
                engine,
                &value,
                &state.module.name,
                record
                    .debug
                    .get(state.fault_pc)
                    .copied()
                    .flatten()
                    .unwrap_or((0, 0)),
                state.calls.len(),
            );
            return Ok(Outcome::Return(value));
        }
        // See exec_stack_ops: the controller routes by family.
        _ => unreachable!("instruction routed to the wrong family"),
    }
    Ok(Outcome::Continue)
}

/// ADR-067: capture the `deref` park at a native call site.
///
/// The park row of the ADR-079 three-form table: the snapshot covers the
/// fiber's own frames (the whole `calls` chain plus the current frame),
/// the own dynamic frames are drained to `dyn_base` (the frozen extent
/// rides in the snapshot), the values register is `None` (the mirror
/// boundary stays single-value), and the freeze runs no hook and
/// triggers no collection.
///
/// The captured call site stays intact: the stack still holds the callee
/// and the arguments and the pc points at the call instruction, so the
/// resume re-executes the native — which re-reads the future's state
/// (delivered / failed / cancelled) instead of receiving a pushed value.
///
/// ADR-065 (gate 1): this snapshot is NOT a user capture — only the
/// user's `call-cc` capture is marked with a barrier domain. When this
/// lands next to the barrier contract, the snapshot's `boundary` field
/// must be `None` (like the perform and pause snapshots), so the deref
/// park's resume is never refused by the invoke-point gate.
fn capture_future_park(state: &mut RunState<'_>, future: Value) -> EvalError {
    let own_frames: Vec<DynFrame> = state
        .dyn_frames
        .frames
        .borrow()
        .iter()
        .skip(state.dyn_base)
        .cloned()
        .collect();
    let slice = Continuation {
        run_token: state.dyn_frames.run_token.get(),
        fiber: crate::vm::scheduler::current_fiber(),
        frames: state.calls.iter().map(CapturedFrame::of).collect(),
        current: CapturedFrame {
            module: state.module.clone(),
            fn_index: state.fn_index,
            locals: state.locals.clone(),
            env: state.env.clone(),
            stack: state.stack.clone(),
            handlers: state.handlers.clone(),
            error_envs: state.error_envs.clone(),
            source_id: state.source_id,
            // Re-execute the call site (the pause capture uses the same
            // discipline: the interrupted instruction runs again).
            pc: state.fault_pc,
            call_pc: state.fault_pc,
        },
        dyn_frames: own_frames,
        delimited: true,
        effect_resumable: true,
        values: None,
        // ADR-065: a park slice is not a user `call-cc` capture, so it
        // carries no barrier mark — the invoke-point gate must not
        // refuse a park resume (deref park included).
        boundary: None,
    };
    state
        .dyn_frames
        .frames
        .borrow_mut()
        .truncate(state.dyn_base);
    EvalError::park_effect(
        slice,
        crate::vm::scheduler::FUTURE_DEREF_OP.to_string(),
        None,
        vector![future],
    )
}

/// Legacy try/catch tables and the condition system's dynamic extents:
/// `Handler`/`Unhandler`/`ClearError` maintain the pc-table boundary whose
/// `dyn_boundary` interleaves it with the dynamic chain, the
/// With/End/RestartCase/UnwindProtect/DynamicWind pairs open and close the
/// `DynFrame` extents shared by every nested `run_loop` of this run.
/// Push/pop order against `dyn_base` is controller state, untouched here.
fn exec_dynamic<'a>(
    state: &mut RunState<'a>,
    instr: &Instruction,
    engine: &'a dyn EvalEngine,
) -> Result<Outcome<'a>, EvalError> {
    match instr {
        Instruction::Handler(table) => state.handlers.push(HandlerFrame {
            table: table.clone(),
            stack_len: state.stack.len(),
            env: state.env.clone(),
            error_depth: state.error_envs.len(),
            dyn_boundary: state.dyn_frames.frames.borrow().len(),
        }),
        Instruction::Unhandler => {
            state
                .handlers
                .pop()
                .ok_or_else(|| EvalError::custom("unbalanced handler"))?;
        }
        Instruction::ClearError => {
            state.env = state
                .error_envs
                .pop()
                .ok_or_else(|| EvalError::custom("unbalanced catch"))?;
        }
        Instruction::WithHandlers(n) => {
            let count = 2 * n;
            if state.stack.len() < count {
                return Err(EvalError::custom("with-handlers stack underflow"));
            }
            let start = state.stack.len() - count;
            let values = state.stack.drain(start..).collect::<Vec<_>>();
            let mut clauses = Vec::with_capacity(*n);
            for pair in values.chunks(2) {
                let name = symbol_operand(&pair[0])?;
                clauses.push((name, pair[1].clone(), true));
            }
            state
                .dyn_frames
                .frames
                .borrow_mut()
                .push(DynFrame::WithHandlers {
                    clauses,
                    owner: state.calls.len(),
                });
        }
        Instruction::EndWithHandlers => {
            let mut frames = state.dyn_frames.frames.borrow_mut();
            if frames.len() <= state.dyn_base
                || !matches!(frames.last(), Some(DynFrame::WithHandlers { owner, .. }) if *owner == state.calls.len())
            {
                return Err(EvalError::invalid_form(
                    "end-with-handlers outside its scope",
                ));
            }
            match frames.pop() {
                Some(DynFrame::WithHandlers { .. }) => {}
                other => {
                    return Err(EvalError::custom(format!(
                        "unbalanced end-with-handlers (found {other:?})"
                    )));
                }
            }
        }
        Instruction::RestartCase(table) => {
            state
                .dyn_frames
                .frames
                .borrow_mut()
                .push(DynFrame::RestartCase {
                    clauses: table.clone(),
                    stack_len: state.stack.len(),
                    owner: state.calls.len(),
                    env: state.env.clone(),
                    error_depth: state.error_envs.len(),
                    handler_depth: state.handlers.len(),
                });
        }
        Instruction::EndRestartCase => {
            let mut frames = state.dyn_frames.frames.borrow_mut();
            if frames.len() <= state.dyn_base
                || !matches!(frames.last(), Some(DynFrame::RestartCase { owner, .. }) if *owner == state.calls.len())
            {
                return Err(EvalError::invalid_form(
                    "end-restart-case outside its scope",
                ));
            }
            match frames.pop() {
                Some(DynFrame::RestartCase { .. }) => {}
                other => {
                    return Err(EvalError::custom(format!(
                        "unbalanced end-restart-case (found {other:?})"
                    )));
                }
            }
        }
        Instruction::EffectHandler(n) => {
            // (handle body clause...) — ADR-043 S1. Pops 2n values: op
            // symbol then clause closure per clause, pushed in source
            // order. Compiler contract: `[:effect-handler n][:closure
            // body][:call 0][:end-effect-handler]` — the body runs in its
            // own frame so its Return is the handle value, and the
            // perform-time captures key off the body frame's depth.
            let count = 2 * n;
            if state.stack.len() < count {
                return Err(EvalError::custom("effect-handler stack underflow"));
            }
            let start = state.stack.len() - count;
            let values = state.stack.drain(start..).collect::<Vec<_>>();
            let mut clauses = Vec::with_capacity(*n);
            for pair in values.chunks(2) {
                let op = match &pair[0] {
                    Value::Symbol(_) | Value::Keyword(_) => pair[0].clone(),
                    other => {
                        return Err(EvalError::type_error(
                            "symbol or keyword",
                            other.value_type(),
                        ));
                    }
                };
                clauses.push((op, pair[1].clone()));
            }
            state
                .dyn_frames
                .frames
                .borrow_mut()
                .push(DynFrame::EffectHandler {
                    clauses,
                    active: true,
                    return_clause: None,
                    owner: state.calls.len(),
                    body_depth: state.calls.len() + 1,
                    env: state.env.clone(),
                    exit: None,
                });
        }
        Instruction::SetEffectHandlerReturn => {
            let return_clause = pop_stack(&mut state.stack)?;
            let mut frames = state.dyn_frames.frames.borrow_mut();
            let Some(DynFrame::EffectHandler {
                return_clause: slot,
                ..
            }) = frames.last_mut()
            else {
                return Err(EvalError::invalid_form(
                    "set-effect-handler-return outside its scope",
                ));
            };
            *slot = Some(return_clause);
        }
        Instruction::RunEffectHandlerReturn => {
            let Some(index) = state.dyn_frames.frames.borrow().iter().rposition(|frame| {
                matches!(frame, DynFrame::EffectHandler { active: true, body_depth, .. }
                    if *body_depth <= state.calls.len())
            }) else {
                return Err(EvalError::invalid_form(
                    "run-effect-handler-return outside its scope",
                ));
            };
            let return_clause = match &state.dyn_frames.frames.borrow()[index] {
                DynFrame::EffectHandler { return_clause, .. } => return_clause.clone(),
                _ => None,
            }
            .ok_or_else(|| EvalError::invalid_form("missing effect return clause"))?;
            let value = pop_stack(&mut state.stack)?;
            if let Some(DynFrame::EffectHandler { active, .. }) =
                state.dyn_frames.frames.borrow_mut().get_mut(index)
            {
                *active = false;
            }
            state.stack.push(return_clause);
            state.stack.push(value);
        }
        Instruction::EndEffectHandlerReturn => {
            let Some(index) = state.dyn_frames.frames.borrow().iter().rposition(|frame| {
                matches!(frame, DynFrame::EffectHandler { active: false, body_depth, .. }
                    if *body_depth <= state.calls.len())
            }) else {
                return Err(EvalError::invalid_form(
                    "end-effect-handler-return outside its scope",
                ));
            };
            if let Some(DynFrame::EffectHandler { active, .. }) =
                state.dyn_frames.frames.borrow_mut().get_mut(index)
            {
                *active = true;
            }
        }
        Instruction::EndEffectHandler => {
            let mut frames = state.dyn_frames.frames.borrow_mut();
            if frames.len() <= state.dyn_base
                || !matches!(frames.last(), Some(DynFrame::EffectHandler { owner, .. }) if *owner == state.calls.len())
            {
                return Err(EvalError::invalid_form(
                    "end-effect-handler outside its scope",
                ));
            }
            match frames.pop() {
                Some(DynFrame::EffectHandler { .. }) => {}
                other => {
                    return Err(EvalError::custom(format!(
                        "unbalanced end-effect-handler (found {other:?})"
                    )));
                }
            }
        }
        Instruction::Perform(argc) => {
            // (perform (op arg...)) — ADR-043 S1. Stack: [op, arg1..argN]
            // callee-first like Call. Dispatch walks the dynamic chain
            // innermost-first for an EffectHandler clause matching op;
            // nearest wins. Found: capture the delimited slice (the rest
            // of the body from the perform point) and the handle-exit
            // continuation (the pending resume target), park the latter,
            // and invoke the clause closure with the effect args plus the
            // resume value. The clause's caller is the live frame at the
            // perform point (pc = the following DeliverPending), so its
            // Return lands on DeliverPending either to consume the slice
            // completion (resume path) or to transfer into the parked
            // handle-exit continuation (decline path).
            let total = *argc + 1;
            let start = state
                .stack
                .len()
                .checked_sub(total)
                .ok_or_else(|| EvalError::custom("perform stack underflow"))?;
            let op = match &state.stack[start] {
                Value::Symbol(_) | Value::Keyword(_) => state.stack[start].clone(),
                other => {
                    return Err(EvalError::type_error(
                        "symbol or keyword",
                        other.value_type(),
                    ));
                }
            };
            let args: Vec<Value> = state.stack.drain(start + 1..).collect();
            state.stack.truncate(start);
            // The dispatch itself is shared verbatim with the S2 function
            // route (`#'perform` through the in-frame funcall/apply
            // dispatch, 方案 A #622): only the operand source differs
            // (this arm reads the stack; the function route receives
            // evaluated values) and the slice's resume pc — the compiled
            // perform sits just before the [:deliver-pending] site 1,
            // a funcall'd perform resumes after its own call site.
            return dispatch_perform(state, engine, op, args, 1);
        }
        Instruction::DeliverPending => {
            // ADR-043 S1: a delivery site. With a parked target (LIFO):
            // pop it and transfer the stack top into it — site 1 hands a
            // clause value to the handle exit, site 2 hands a resumed
            // slice's body value to the resume caller. Empty pending = the
            // no-perform normal path: a no-op, the value stays for the
            // following Return / EndEffectHandler.
            if let Some(pending) = state.pending_resumes.pop() {
                effect_pending_pop();
                let value = pop_stack(&mut state.stack)?;
                return Err(EvalError::continuation_transfer(pending, value));
            }
        }
        Instruction::Values(n) => {
            // ADR-050: pop n arguments, push the primary, record the full
            // vector — except n == 1, the single-value fast path.
            let count = *n as usize;
            let start = state
                .stack
                .len()
                .checked_sub(count)
                .ok_or_else(|| EvalError::custom("values stack underflow"))?;
            let values: Vector<Value> = state.stack.drain(start..).collect();
            let primary = values.front().cloned().unwrap_or(Value::Nil);
            if count != 1 {
                crate::mvalues::set(values);
            }
            state.stack.push(primary);
        }
        Instruction::MvBind(first, count) => {
            let primary = pop_stack(&mut state.stack)?;
            let first = *first as usize;
            let count = *count as usize;
            let taken = crate::mvalues::take();
            for i in 0..count {
                let value = match &taken {
                    Some(values) => values.get(i).cloned().unwrap_or(Value::Nil),
                    None => {
                        if i == 0 {
                            primary.clone()
                        } else {
                            Value::Nil
                        }
                    }
                };
                let slot = first + i;
                *state
                    .locals
                    .get_mut(slot)
                    .ok_or_else(|| EvalError::custom("local index out of range"))? =
                    LocalSlot::Inline(BindingCell::Bound(value));
            }
        }
        Instruction::MvList => {
            let primary = pop_stack(&mut state.stack)?;
            let value = match crate::mvalues::take() {
                Some(values) => Value::from_spine(Arc::new(values.as_ref().clone())),
                None => Value::from_spine(Arc::new(vector![primary])),
            };
            state.stack.push(value);
        }
        Instruction::NthValue => {
            let primary = pop_stack(&mut state.stack)?;
            let index = pop_stack(&mut state.stack)?;
            let i = match &index {
                Value::Integer(n) if *n >= 0 => *n as usize,
                _ => return Err(EvalError::type_error("integer", index.value_type())),
            };
            let value = match crate::mvalues::take() {
                Some(values) => values.get(i).cloned().unwrap_or(Value::Nil),
                None => {
                    if i == 0 {
                        primary
                    } else {
                        Value::Nil
                    }
                }
            };
            state.stack.push(value);
        }
        Instruction::MvCollect(slot) => {
            // Accumulator step: append this form's values (register or the
            // bare primary) to the compiler-allocated accumulator slot.
            let primary = pop_stack(&mut state.stack)?;
            let appended: Vector<Value> = match crate::mvalues::take() {
                Some(values) => values.as_ref().clone(),
                None => vector![primary],
            };
            let current = state
                .locals
                .get(*slot)
                .ok_or_else(|| EvalError::custom("local index out of range"))?
                .read(engine)?;
            let merged: Vector<Value> = match &current {
                Value::Vector(existing) => existing.iter().cloned().chain(appended).collect(),
                other => {
                    return Err(EvalError::custom(format!(
                        "mv-collect accumulator must be a vector, got {}",
                        other.value_type()
                    )));
                }
            };
            state
                .locals
                .get_mut(*slot)
                .ok_or_else(|| EvalError::custom("local index out of range"))?
                .write(Value::Vector(Arc::new(merged)));
        }
        Instruction::MvSeal => {
            // ADR-050 §3: the compiler seals every values delivery that a
            // multiple-value context does not consume directly.
            crate::mvalues::clear();
        }
        Instruction::MvCall => {
            // Dynamic-arity delivery of multiple-value-call: pop the args
            // vector and the callable, clear the register (call entry),
            // and dispatch through call_value — the same boundary funcall
            // uses (a nested run loop; documented in ADR-050 §3).
            let args_value = pop_stack(&mut state.stack)?;
            let callable = pop_stack(&mut state.stack)?;
            let args: Vec<Value> = match &args_value {
                Value::Vector(v) => v.iter().cloned().collect(),
                Value::List(l, _) => l.iter().cloned().collect(),
                _ => {
                    return Err(EvalError::type_error("sequential", args_value.value_type()));
                }
            };
            crate::mvalues::clear();
            let value = call_value(callable, args, engine)?;
            state.stack.push(value);
        }
        Instruction::UnwindProtect(cleanup_fns) => {
            state
                .dyn_frames
                .frames
                .borrow_mut()
                .push(DynFrame::UnwindProtect {
                    cleanup_fns: cleanup_fns.clone(),
                    owner: state.calls.len(),
                    id: next_wind_id(),
                    discharged: false,
                });
        }
        Instruction::EndUnwindProtect => {
            let mut frames = state.dyn_frames.frames.borrow_mut();
            if frames.len() <= state.dyn_base
                || !matches!(frames.last(), Some(DynFrame::UnwindProtect { owner, .. }) if *owner == state.calls.len())
            {
                return Err(EvalError::invalid_form(
                    "end-unwind-protect outside its scope",
                ));
            }
            let (cleanup_fns, up_id, discharged) = match frames.pop() {
                Some(DynFrame::UnwindProtect {
                    cleanup_fns,
                    id,
                    discharged,
                    ..
                }) => (cleanup_fns, id, discharged),
                other => {
                    return Err(EvalError::custom(format!(
                        "unbalanced end-unwind-protect (found {other:?})"
                    )));
                }
            };
            drop(frames);
            // ADR-063: the cleanup set runs at most once per activation.
            // A frame reinstated by a continuation re-entry is already
            // discharged — the normal exit pops it without re-running.
            if discharged {
                return Ok(Outcome::Continue);
            }
            // Cleanups run on the normal-body exit too, all of
            // them; a failing cleanup never skips the rest.
            let result = run_cleanup_fns(
                &state.module,
                cleanup_fns,
                &mut state.locals,
                &state.env,
                engine,
            );
            state
                .dyn_frames
                .discharged_unwind_protects
                .borrow_mut()
                .insert(up_id);
            if let Some(e) = result {
                return Err(e);
            }
        }
        Instruction::DynamicWind => {
            // Stack: [before, thunk, after] — `after` on top, the
            // last-compiled argument (WP-06 slice 2).
            if state.stack.len() < 3 {
                return Err(EvalError::custom("dynamic-wind stack underflow"));
            }
            let after = state.stack.pop().unwrap();
            let thunk = state.stack.pop().unwrap();
            let before = state.stack.pop().unwrap();
            // `before` runs while no wind exists yet: its errors
            // are ordinary errors of the enclosing extent, not
            // exit hooks.
            call_value(before.clone(), Vec::new(), engine)?;
            state.dyn_frames.frames.borrow_mut().push(DynFrame::Wind {
                id: next_wind_id(),
                before,
                after,
                owner: state.calls.len(),
            });
            state.stack.push(thunk);
        }
        Instruction::EndDynamicWind => {
            let mut frames = state.dyn_frames.frames.borrow_mut();
            if frames.len() <= state.dyn_base
                || !matches!(frames.last(), Some(DynFrame::Wind { owner, .. }) if *owner == state.calls.len())
            {
                return Err(EvalError::invalid_form(
                    "end-dynamic-wind outside its scope",
                ));
            }
            let after = match frames.pop() {
                Some(DynFrame::Wind { after, .. }) => after,
                other => {
                    return Err(EvalError::custom(format!(
                        "unbalanced end-dynamic-wind (found {other:?})"
                    )));
                }
            };
            drop(frames);
            // The thunk's value is already on the operand stack;
            // `after` runs outside the extent, so its errors are
            // ordinary errors too.
            call_value(after, Vec::new(), engine)?;
        }
        // See exec_stack_ops: the controller routes by family.
        _ => unreachable!("instruction routed to the wrong family"),
    }
    Ok(Outcome::Continue)
}

/// Condition surface: signalling, restart lookup and invocation, and the
/// `condition?` predicate. Signals and restart requests travel as typed
/// errors; the unwind loop in `run_loop` performs the actual dispatch and
/// transfer against the dynamic chain this family only reads.
fn exec_condition<'a>(
    state: &mut RunState<'a>,
    instr: &Instruction,
    _engine: &dyn EvalEngine,
) -> Result<Outcome<'a>, EvalError> {
    match instr {
        Instruction::Signal(n) => {
            if state.stack.len() < *n + 1 {
                return Err(EvalError::custom("signal stack underflow"));
            }
            let start = state.stack.len() - (*n + 1);
            let mut values = state.stack.drain(start..);
            let name_value = values
                .next()
                .ok_or_else(|| EvalError::custom("signal missing name"))?;
            let payload: Vector<Value> = values.collect();
            let name = symbol_operand(&name_value)?;
            let span = span_at(&state.module, state.fn_index, state.pc - 1, state.source_id);
            let condition = Value::Condition(Gc::new(Condition::new(name, payload, span)));
            return Err(EvalError::condition(condition));
        }
        Instruction::InvokeRestart(n) => {
            if state.stack.len() < *n + 1 {
                return Err(EvalError::custom("invoke-restart stack underflow"));
            }
            let start = state.stack.len() - (*n + 1);
            let mut values = state.stack.drain(start..);
            let name_value = values
                .next()
                .ok_or_else(|| EvalError::custom("invoke-restart missing name"))?;
            let args: Vector<Value> = values.collect();
            let name = symbol_operand(&name_value)?;
            let found = state.dyn_frames.frames.borrow().iter().any(|frame| {
                matches!(
                    frame,
                    DynFrame::RestartCase { clauses, .. }
                        if clauses.iter().any(|(n, _, _)| n == &name)
                )
            });
            if !found {
                return Err(EvalError::custom(format!("no restart named '{name}'")));
            }
            return Err(EvalError::restart_requested(name, args));
        }
        Instruction::FindRestart => {
            let name_value = pop_stack(&mut state.stack)?;
            let name = symbol_operand(&name_value)?;
            let found = state.dyn_frames.frames.borrow().iter().any(|frame| {
                matches!(
                    frame,
                    DynFrame::RestartCase { clauses, .. }
                        if clauses.iter().any(|(n, _, _)| n == &name)
                )
            });
            if !found {
                state.stack.push(Value::Nil);
            } else {
                let captured = name;
                // `chain`, not `state`: the loop state is `RunState`
                // now, and the Weak must not shadow it.
                let chain = Rc::downgrade(&state.dyn_frames);
                state
                    .stack
                    .push(Value::NativeFunction(Arc::new(NativeFn::new(
                        format!("restart:{captured}"),
                        move |args, engine| {
                            let active = chain.upgrade().filter(|chain| {
                                VM_DYN_FRAMES.with(|slot| {
                                    slot.borrow().as_ref().is_some_and(|(identity, current)| {
                                        *identity == engine_identity(engine)
                                            && Rc::ptr_eq(current, chain)
                                    })
                                })
                            });
                            let found = active.as_ref().is_some_and(|chain| {
                                chain.frames.borrow().iter().any(|frame| {
                                    matches!(frame, DynFrame::RestartCase { clauses, .. }
                                if clauses.iter().any(|(name, _, _)| name == &captured))
                                })
                            });
                            if !found {
                                return Err(EvalError::custom(format!(
                                    "no restart named '{captured}'"
                                )));
                            }
                            Err(EvalError::restart_requested(
                                &captured,
                                args.iter().cloned().collect(),
                            ))
                        },
                    ))));
            }
        }
        Instruction::ConditionQ => {
            let value = pop_stack(&mut state.stack)?;
            state
                .stack
                .push(Value::Boolean(matches!(value, Value::Condition(_))));
        }
        // See exec_stack_ops: the controller routes by family.
        _ => unreachable!("instruction routed to the wrong family"),
    }
    Ok(Outcome::Continue)
}

/// Module and meta-level installation ops: metadata dispatch, macro and
/// macro-rules installation, module/method/class definition. All run on
/// the frame's lexical env and return their value to the operand stack.
fn exec_module_meta<'a>(
    state: &mut RunState<'a>,
    instr: &Instruction,
    engine: &dyn EvalEngine,
) -> Result<Outcome<'a>, EvalError> {
    match instr {
        Instruction::Metadata(op) => {
            let payload = pop_stack(&mut state.stack)?;
            state
                .stack
                .push(handle_metadata(engine, &state.env, op, payload)?);
        }
        Instruction::Macro(name) => {
            let value = pop_stack(&mut state.stack)?;
            state
                .stack
                .push(install_macro_function(name.clone(), value, &state.env)?);
        }
        Instruction::MacroRules(name) => {
            let rules = pop_stack(&mut state.stack)?;
            install_rules(&[Value::Symbol(name.clone()), rules], state.env.clone())?;
            state.stack.push(
                state
                    .env
                    .get_fn(name)
                    .ok_or_else(|| EvalError::custom("installed macro missing"))?,
            );
        }
        Instruction::Module => {
            let exports = pop_stack(&mut state.stack)?;
            let name = pop_stack(&mut state.stack)?;
            let body = pop_stack(&mut state.stack)?;
            state.stack.push(install_module(
                name, exports, body, &state.env, engine, None,
            )?);
        }
        Instruction::Method => {
            let metadata = pop_stack(&mut state.stack)?;
            let body = pop_stack(&mut state.stack)?;
            state
                .stack
                .push(install_method(metadata, body, &state.env, None)?);
        }
        Instruction::DocumentationName(name) => {
            state
                .stack
                .push(crate::special::doc_forms::documentation_for_name(
                    name, &state.env, engine,
                ));
        }
        Instruction::DocumentationValue => {
            let target = pop_stack(&mut state.stack)?;
            state
                .stack
                .push(crate::special::doc_forms::documentation_for_value(
                    &target, &state.env, engine,
                ));
        }
        Instruction::SetDocumentationName(name) => {
            let doc_val = pop_stack(&mut state.stack)?;
            let result =
                crate::special::doc_forms::set_by_name(name, &doc_val, &state.env, engine)?;
            state.stack.push(result);
        }
        Instruction::SetDocumentationValue => {
            let doc_val = pop_stack(&mut state.stack)?;
            let target = pop_stack(&mut state.stack)?;
            let result =
                crate::special::doc_forms::set_on_value(&target, &doc_val, &state.env, engine)?;
            state.stack.push(result);
        }
        Instruction::AttachBindingDoc(name, idx) => {
            let doc = state.module.docs[*idx].clone();
            state.env.set_doc(name, Some(doc));
        }
        Instruction::AttachValueDoc(idx) => {
            let doc = state.module.docs[*idx].clone();
            let target = state
                .stack
                .last()
                .ok_or_else(|| EvalError::custom("attach-value-doc on empty stack"))?;
            crate::doc::set_value_documentation(target, Some(doc));
        }
        Instruction::AttachNameDoc(name, idx) => {
            let doc = state.module.docs[*idx].clone();
            if let Some(value) = state
                .env
                .get_fn(name)
                .or_else(|| state.env.get(name))
                .or_else(|| engine.env().get_fn(name))
                .or_else(|| engine.env().get(name))
            {
                crate::doc::set_value_documentation(&value, Some(doc));
            }
        }
        Instruction::AttachClassDoc(class_doc, slot_docs) => {
            let Some(Value::Object(object)) = state.stack.last() else {
                return Err(EvalError::type_error("class", "non-object"));
            };
            let Some(instance) = object
                .inner()
                .as_any()
                .downcast_ref::<crate::value::ZosInstance>()
            else {
                return Err(EvalError::type_error("class", "object"));
            };
            if let Some(idx) = class_doc {
                *instance.header.class.doc.borrow_mut() = Some(state.module.docs[*idx].clone());
            }
            for (slot_idx, maybe_doc) in slot_docs.iter().enumerate() {
                if let Some(idx) = maybe_doc
                    && let Some(slot) = instance.header.class.slots.get(slot_idx)
                {
                    *slot.doc.borrow_mut() = Some(state.module.docs[*idx].clone());
                }
            }
        }
        Instruction::MethodDoc(idx) => {
            let metadata = pop_stack(&mut state.stack)?;
            let body = pop_stack(&mut state.stack)?;
            let doc = Some(state.module.docs[*idx].clone());
            state
                .stack
                .push(install_method(metadata, body, &state.env, doc)?);
        }
        Instruction::ModuleDoc(idx) => {
            let exports = pop_stack(&mut state.stack)?;
            let name = pop_stack(&mut state.stack)?;
            let body = pop_stack(&mut state.stack)?;
            let doc = Some(state.module.docs[*idx].clone());
            state.stack.push(install_module(
                name, exports, body, &state.env, engine, doc,
            )?);
        }
        Instruction::Class(n) => {
            let forms = metadata_forms(pop_stack(&mut state.stack)?)?;
            let span = instruction_source_span(
                &state.module,
                state.fn_index,
                state.fault_pc,
                state.source_id,
            );
            if *n == 0 {
                state.stack.push(
                    crate::special::zos_forms::do_defclass_at(
                        &forms, &None, span, &state.env, engine,
                    )?
                    .into_value(),
                );
            } else if *n == 1 {
                // ADR-068: the transactional redefinition. The compiler
                // pushed the evaluated migration map before the class
                // constant, so the map is under the constant on the stack.
                let migrations_value = pop_stack(&mut state.stack)?;
                let migrations =
                    crate::special::zos_forms::migration_map_from_value(&migrations_value)?;
                state.stack.push(
                    crate::special::zos_forms::do_update_class_with_migrations_at(
                        &forms, migrations, &None, span, &state.env, engine,
                    )?
                    .into_value(),
                );
            } else {
                return Err(EvalError::invalid_form(
                    "compiled class initializers are not supported",
                ));
            }
        }
        // See exec_stack_ops: the controller routes by family.
        _ => unreachable!("instruction routed to the wrong family"),
    }
    Ok(Outcome::Continue)
}

/// The dispatch loop's fuel block (P-4, PF-2): the per-instruction fuel
/// charge is metered in blocks of this many instructions — one atomic
/// RMW and one `spend` call per block instead of per instruction. The
/// ceiling is still a ceiling: every path charges, refusal still happens
/// (at a block boundary, at most `FUEL_BLOCK - 1` instructions past the
/// per-instruction point), and cancel/deadline are honoured inside the
/// same charge, so their latency is bounded by one block too. The pause
/// poll is NOT block-batched — it stays per-instruction (ADR-032 freeze
/// semantics). Contract revision: docs/plan/history/audit-remediation.md P-4.
pub const FUEL_BLOCK: u64 = 16;

pub(crate) fn run_loop<'a>(
    module: Arc<ModuleArtifact>,
    fn_index: usize,
    locals: Vec<LocalSlot>,
    lexical_env: &Gc<Env>,
    engine: &'a dyn EvalEngine,
    resume_from: Option<&Continuation>,
) -> Result<Value, EvalError> {
    // The entry frame holds a depth charge for the whole activation, the
    // same contract the AST evaluator arms per application: the VM's own
    // nesting is heap-allocated (frames live in `calls`), so without this
    // the depth ceiling would never bind on the compiled path.
    let _entry_depth = match engine.observation().enter_depth() {
        Ok(guard) => guard,
        Err(()) => {
            return Err(EvalError::stack_depth_exhausted(
                engine.observation().depth_reached(),
                engine.observation().depth_ceiling(),
            ));
        }
    };
    // The dynamic chain is shared across nested `run_loop` invocations of
    // the SAME executor (compiled closures and native HOF callbacks keep
    // their caller's dynamic extent), but two independent evaluations on
    // one thread must not see each other's frames. The chain is tagged
    // with the executor's identity at creation; a loop whose executor
    // differs runs on a fresh chain and restores the previous one on exit.
    let engine_tag = engine_identity(engine);
    let (dyn_frames, dyn_chain) = VM_DYN_FRAMES.with(|slot| {
        let identity = engine_tag;
        let existing = { slot.borrow().clone() };
        match existing {
            Some((tag, shared)) if tag == identity => (shared, DynChainClaim::Shared),
            Some(previous @ (_, _)) => {
                let shared = Rc::new(VmDynamicState::new_token());
                *slot.borrow_mut() = Some((identity, Rc::clone(&shared)));
                (shared, DynChainClaim::Borrowed(Some(previous)))
            }
            None => {
                let shared = Rc::new(VmDynamicState::new_token());
                *slot.borrow_mut() = Some((identity, Rc::clone(&shared)));
                (shared, DynChainClaim::Owner)
            }
        }
    });
    enum DynChainClaim {
        /// This loop created the chain: clear the slot on exit.
        Owner,
        /// This loop shares the chain with its caller: leave the slot alone.
        Shared,
        /// This loop displaced another executor's chain: restore it on exit.
        Borrowed(Option<(usize, Rc<VmDynamicState>)>),
    }
    struct DynChainGuard(DynChainClaim);
    impl Drop for DynChainGuard {
        fn drop(&mut self) {
            VM_DYN_FRAMES.with(|slot| {
                match std::mem::replace(&mut self.0, DynChainClaim::Shared) {
                    // The chain outlives its creating loop when the executor
                    // stays: run_source executes one top-level form per
                    // run_loop, and re-fetching the chain per form keeps the
                    // loop machinery (depth base, dyn frames) off a fresh
                    // allocation. The chain is empty here (all frames
                    // drained), so leaving the slot in place retains
                    // nothing. Run IDENTITY does not outlive the loop: the
                    // outermost entry mints a fresh run token per form, so
                    // continuations from an exited form are typed
                    // rejections, not silent splices (0.3 L6, audit D.2).
                    // A different executor's next entry takes the Borrowed
                    // path below.
                    DynChainClaim::Owner => {}
                    DynChainClaim::Shared => {}
                    DynChainClaim::Borrowed(previous) => *slot.borrow_mut() = previous,
                }
            });
        }
    }
    let _dyn_chain = DynChainGuard(dyn_chain);
    // Run identity (WP-06 owner binding; 0.3 L6, audit D.2): each OUTERMOST
    // run_loop activation is one run. `run_source` executes one top-level
    // form per loop, so a continuation captured in a form carries that
    // form's token, and invoking it from a later form — its capturing loop
    // having exited — lands here with a stale token and is rejected with a
    // typed error at the unwind boundary ("continuation escaped its run").
    // Nested loops (compiled closures, native HOF callbacks) enter with
    // depth > 0 and keep the chain's token: same-run transfers, in every
    // syntactic position the form matrix pins, keep working. A resumed run
    // (pause/resume, ADR-032) reinstalls its snapshot's token instead of
    // minting: the paused run's identity continues, so continuations
    // captured before the pause are still valid on the resumed path.
    if RUN_LOOP_DEPTH.with(|d| d.get() == 0) {
        let token = match resume_from {
            Some(snapshot) => snapshot.run_token,
            None => RUN_TOKEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        };
        dyn_frames.run_token.set(token);
    }
    RUN_LOOP_DEPTH.with(|d| d.set(d.get() + 1));
    let _loop_depth = LoopDepthGuard(Rc::clone(&dyn_frames));
    // A resumed snapshot (WP-06 slice 3 / ADR-032 / ADR-043 S2) reinstates
    // its dynamic frames ABOVE this loop's unwind boundary: they were
    // captured at the snapshot point and are pushed below, so an
    // EndDynamicWind inside the resumed extent finds them above `dyn_base`
    // (a dyn_base of 0 would read a foreign extent below — the driver
    // script's or another fiber's leftover — as this loop's own open
    // scope). The pause path drained the chain at capture, so its resume
    // pushes onto an empty chain (dyn_base 0, as before); a fiber park
    // captured only the fiber's own frames (also drained), so the push
    // nests the fiber inside its driver's extents instead of clobbering
    // them.
    let dyn_base = dyn_frames.frames.borrow().len();
    let source_id = if resume_from.is_some() {
        // The snapshot carries the capturing frame's registered source id;
        // binding the module again would mint a second id for the same
        // source and misattribute every resumed span.
        None
    } else {
        module
            .source
            .as_ref()
            .map(|source| source.bind(&module.name, engine))
            .transpose()?
    };
    let mut state = RunState {
        module,
        fn_index,
        locals,
        env: lexical_env.clone(),
        stack: Vec::new(),
        handlers: Vec::new(),
        error_envs: Vec::new(),
        source_id,
        pc: 0,
        fault_pc: 0,
        calls: Vec::new(),
        dyn_frames,
        dyn_base,
        resume_depth: Vec::new(),
        pending_resumes: Vec::new(),
    };
    if let Some(snapshot) = resume_from {
        // Resume a parked run (WP-06 slice 3, ADR-032 / ADR-043 S2): the
        // snapshot's dynamic frames go back on top of whatever the chain
        // already holds — a pause is a freeze (no hook runs, nothing
        // unwinds), and the capture drained the frames it owns, so the
        // push restores exactly the captured extents.
        for frame in snapshot.dyn_frames.iter() {
            state.dyn_frames.frames.borrow_mut().push(frame.clone());
        }
        // The snapshot is bottom-first (`state.calls` order, immediate
        // caller last) — push in snapshot order. A `.rev()` here inverted
        // every multi-frame resume: the replay's Returns unwound callers in
        // the wrong sequence, so end-dynamic-wind's owner-depth check
        // paired extents with the wrong frames. Single-frame snapshots
        // (the pause/resume tests) could not see it; same-form wind
        // re-entry exposed it (0.3 L6 tracer evidence).
        for captured in snapshot.frames.iter() {
            let guard = engine.observation().enter_depth().map_err(|()| {
                EvalError::stack_depth_exhausted(
                    engine.observation().depth_reached(),
                    engine.observation().depth_ceiling(),
                )
            })?;
            state.calls.push(CallFrame {
                module: captured.module.clone(),
                fn_index: captured.fn_index,
                locals: captured.locals.clone(),
                env: captured.env.clone(),
                stack: captured.stack.clone(),
                handlers: captured.handlers.clone(),
                error_envs: captured.error_envs.clone(),
                source_id: captured.source_id,
                pc: captured.pc,
                call_pc: captured.call_pc,
                _depth: guard,
            });
        }
        let current = &snapshot.current;
        let guard = engine.observation().enter_depth().map_err(|()| {
            EvalError::stack_depth_exhausted(
                engine.observation().depth_reached(),
                engine.observation().depth_ceiling(),
            )
        })?;
        state.resume_depth.push(guard);
        state.module = current.module.clone();
        state.fn_index = current.fn_index;
        state.locals = current.locals.clone();
        state.env = current.env.clone();
        state.stack = current.stack.clone();
        state.handlers = current.handlers.clone();
        state.error_envs = current.error_envs.clone();
        state.source_id = current.source_id;
        state.pc = current.pc;
    }
    // Cached fetch state (AR-09). The active function record is re-derived
    // only when the frame's (module, fn_index) pair changes — frame entry,
    // frame return, restart transfer, continuation resume — so the hot
    // path pays one code-vector lookup per instruction instead of a
    // functions lookup plus a code lookup, and the fetched instruction is
    // borrowed (`&Instruction`) instead of cloned. An absent record defers
    // the typed error to the fetch site below, so an out-of-range
    // fn_index still surfaces with the same message and the same fault_pc
    // the per-instruction lookup it replaced produced.
    //
    // The borrow is rooted in `module_ref`, not `state.module`: the
    // dispatch body needs `&mut RunState` wholesale, and a record borrowed
    // through `state` would pin it (R6; see `RunState`).
    let mut module_ref: Arc<ModuleArtifact> = Arc::clone(&state.module);
    let mut fn_record: Option<&FunctionRecord> = module_ref.functions.get(state.fn_index);
    // P-4 block charging (PF-2): fuel for the instructions executed since
    // the last block charge, spent in one `spend` at every block boundary.
    // Flushed best-effort at the two exits where a reader can observe the
    // meter exactly — the outermost return and the pause capture — so run
    // boundaries and pause time read the executed count, not a block-lagged
    // one; error unwinds keep whole blocks. Contract revision:
    // docs/plan/history/audit-remediation.md P-4.
    let mut fuel_block: u64 = 0;
    loop {
        state.fault_pc = state.pc;
        let result = (|| -> Result<Outcome<'a>, EvalError> {
            // Fuel charge and pause poll, split by P-4 (the AR-09 fused
            // tick is gone): the charge runs at block boundaries — every
            // FUEL_BLOCK-th dispatch, one atomic RMW instead of one per
            // instruction — and strictly precedes the poll, so a refused
            // charge still stops before any pause capture. The poll runs
            // every instruction: the pause capture point is unchanged
            // (ADR-032 freeze semantics), and between boundaries the poll
            // is the whole checkpoint — one Option branch plus two flag
            // reads when armed. Cancel and deadline are honoured inside
            // the same block charge, so their latency is bounded by one
            // block too (revision note, P-4 item 2).
            //
            // Pause safe point (WP-06 slice 3, ADR-032): only the
            // outermost loop captures — an inner loop's caller state lives
            // in Rust frames no snapshot can reach — and only in the
            // execution phase (the per-form loader closes the gate around
            // compilation). The capture is a freeze: the live chain drains
            // into the snapshot, nothing unwinds, nothing runs.
            fuel_block += 1;
            if fuel_block == FUEL_BLOCK {
                fuel_block = 0;
                engine.spend(FUEL_BLOCK)?;
            }
            if engine.pause_due() && RUN_LOOP_DEPTH.with(|d| d.get() == 1) {
                // Freeze-adjacent flush: meter the executed tail before the
                // capture, so the paused run's budget reading is exact and
                // the resume continues it without a gap. Best-effort: the
                // capture decision stands even if the charge is refused —
                // snapshot semantics win over meter precision (ADR-032).
                let pending = fuel_block;
                fuel_block = 0;
                let _ = engine.spend(pending);
                let continuation = Continuation {
                    run_token: state.dyn_frames.run_token.get(),
                    fiber: crate::vm::scheduler::current_fiber(),
                    frames: state.calls.iter().map(CapturedFrame::of).collect(),
                    current: CapturedFrame {
                        module: state.module.clone(),
                        fn_index: state.fn_index,
                        locals: state.locals.clone(),
                        env: state.env.clone(),
                        stack: state.stack.clone(),
                        handlers: state.handlers.clone(),
                        error_envs: state.error_envs.clone(),
                        source_id: state.source_id,
                        pc: state.fault_pc,
                        call_pc: state.fault_pc,
                    },
                    dyn_frames: state.dyn_frames.frames.borrow().clone(),
                    delimited: false,
                    effect_resumable: true,
                    values: crate::mvalues::peek(),
                    boundary: None,
                };
                state.dyn_frames.frames.borrow_mut().clear();
                return Err(EvalError::paused(PausedRunState {
                    continuation,
                    // The per-form loader stamps the program bookmark
                    // (source name, text, next form) when it catches
                    // this on the way out.
                    source_name: String::new(),
                    source_text: String::new(),
                    next_form: 0,
                }));
            }
            let record =
                fn_record.ok_or_else(|| EvalError::custom("function index out of range"))?;
            let instr = record
                .code
                .get(state.pc)
                .ok_or_else(|| EvalError::custom("PC ran off end of code"))?;
            state.pc += 1;
            match instr {
                Instruction::Const(_)
                | Instruction::Pop
                | Instruction::Dup
                | Instruction::Local(_)
                | Instruction::Capture(_)
                | Instruction::Store(_)
                | Instruction::StoreCapture(_)
                | Instruction::SetLocal(_)
                | Instruction::Bind(_)
                | Instruction::Declare(_, _, _)
                | Instruction::Global(_)
                | Instruction::GlobalFn(_)
                | Instruction::GlobalCall(_)
                | Instruction::HeadNotFunction(_)
                | Instruction::HeadNotFunctionBinding(_, _)
                | Instruction::SetGlobal(_)
                | Instruction::DefineBegin(_)
                | Instruction::DefineBeginLocal(_, _)
                | Instruction::DefineIfUnboundBegin(_, _)
                | Instruction::Define(_)
                | Instruction::DefineFn(_)
                | Instruction::DefineIfUnbound(_)
                | Instruction::Jump(_)
                | Instruction::JumpFalse(_)
                | Instruction::JumpTrue(_)
                | Instruction::Closure(_)
                | Instruction::VectorN(_)
                | Instruction::MapN(_)
                | Instruction::QuasiConj(_)
                | Instruction::QuasiList => exec_stack_ops(&mut state, instr, engine),
                Instruction::Call(_)
                | Instruction::TailCall(_)
                | Instruction::CallCC(_)
                | Instruction::Return => exec_call(&mut state, record, instr, engine),
                Instruction::Values(_)
                | Instruction::MvBind(_, _)
                | Instruction::MvList
                | Instruction::NthValue
                | Instruction::MvCollect(_)
                | Instruction::MvCall
                | Instruction::MvSeal
                | Instruction::Handler(_)
                | Instruction::Unhandler
                | Instruction::ClearError
                | Instruction::WithHandlers(_)
                | Instruction::EndWithHandlers
                | Instruction::RestartCase(_)
                | Instruction::EndRestartCase
                | Instruction::UnwindProtect(_)
                | Instruction::EndUnwindProtect
                | Instruction::DynamicWind
                | Instruction::EndDynamicWind
                | Instruction::EffectHandler(_)
                | Instruction::SetEffectHandlerReturn
                | Instruction::RunEffectHandlerReturn
                | Instruction::EndEffectHandlerReturn
                | Instruction::Perform(_)
                | Instruction::EndEffectHandler
                | Instruction::DeliverPending => exec_dynamic(&mut state, instr, engine),
                Instruction::Signal(_)
                | Instruction::InvokeRestart(_)
                | Instruction::FindRestart
                | Instruction::ConditionQ => exec_condition(&mut state, instr, engine),
                Instruction::Metadata(_)
                | Instruction::Macro(_)
                | Instruction::MacroRules(_)
                | Instruction::Module
                | Instruction::Method
                | Instruction::Class(_)
                | Instruction::DocumentationName(_)
                | Instruction::DocumentationValue
                | Instruction::SetDocumentationName(_)
                | Instruction::SetDocumentationValue
                | Instruction::AttachBindingDoc(_, _)
                | Instruction::AttachValueDoc(_)
                | Instruction::AttachNameDoc(_, _)
                | Instruction::AttachClassDoc(_, _)
                | Instruction::MethodDoc(_)
                | Instruction::ModuleDoc(_) => exec_module_meta(&mut state, instr, engine),
            }
        })();
        match result {
            Ok(Outcome::Return(value)) => {
                let Some(frame) = state.calls.pop() else {
                    // Outermost return: flush the pending tail so the run
                    // boundary's fuel_spent() is exact, not block-lagged.
                    // Best-effort: a completed run must not fail at the
                    // exit ramp — the charge still records when the
                    // ceiling is spent (only cancel/deadline skip it).
                    let _ = engine.spend(fuel_block);
                    return Ok(value);
                };
                let _ = fn_record.take();
                state.module = frame.module;
                state.fn_index = frame.fn_index;
                state.locals = frame.locals;
                state.env = frame.env;
                state.stack = frame.stack;
                state.handlers = frame.handlers;
                state.error_envs = frame.error_envs;
                state.source_id = frame.source_id;
                state.pc = frame.pc;
                module_ref = Arc::clone(&state.module);
                fn_record = module_ref.functions.get(state.fn_index);
                state.stack.push(value);
            }
            // AR-09: a non-tail compiled call applies its frame switch here,
            // where the old in-place assignments ran: the caller's module is
            // MOVED into the pushed frame (`mem::replace`, no per-call Arc
            // clone) while `fn_record` no longer borrows it, then the loop
            // enters the callee with the carried state.
            Ok(Outcome::Call {
                module: next_module,
                fn_index: next_fn_index,
                locals: next_locals,
                env: next_env,
                source_id: next_source,
                depth,
            }) => {
                let _ = fn_record.take();
                state.calls.push(CallFrame {
                    module: std::mem::replace(&mut state.module, next_module),
                    fn_index: state.fn_index,
                    locals: std::mem::replace(&mut state.locals, next_locals),
                    env: state.env.clone(),
                    stack: std::mem::take(&mut state.stack),
                    handlers: std::mem::take(&mut state.handlers),
                    error_envs: std::mem::take(&mut state.error_envs),
                    source_id: state.source_id,
                    pc: state.pc,
                    call_pc: state.fault_pc,
                    _depth: depth,
                });
                state.fn_index = next_fn_index;
                state.env = next_env;
                state.source_id = next_source;
                state.pc = 0;
                module_ref = Arc::clone(&state.module);
                fn_record = module_ref.functions.get(state.fn_index);
            }
            // A tail compiled call: the closure rebound locals and cleared
            // stack/handlers/error-envs and set fn_index/env/pc/source_id;
            // only the module switch remains, applied exactly where the
            // in-place assignment used to run.
            Ok(Outcome::Tail {
                module: next_module,
            }) => {
                let _ = fn_record.take();
                state.module = next_module;
                module_ref = Arc::clone(&state.module);
                fn_record = module_ref.functions.get(state.fn_index);
            }
            Ok(Outcome::Continue) => {}
            // A pause is a freeze, not an unwind (ADR-032): the extents
            // left in the snapshot, so no handler dispatch, no cleanup,
            // and no span decoration may run on the way out.
            Err(err @ EvalError::Paused { .. }) => return Err(err),
            Err(mut error) => {
                let mut error_pc = state.fault_pc;
                // Wind extents popped during this error episode (WP-06
                // slice 2): every popped wind is recorded, whether its
                // `after` ran or the pop was a common-prefix skip. The
                // record lives across the outer loop's per-activation
                // iterations — a transfer acceptance reads the WHOLE
                // episode's pops (a fresh binding per iteration would
                // forget common-prefix extents popped while unwinding
                // through caller frames, and the resume would re-run
                // their `before` hooks — 实测：函数层内的
                // handle×dynamic-wind 在 resume 时 before 重跑).
                let mut winds_popped: Vec<u64> = Vec::new();
                // ADR-064 decision 3 / ADR-079 clause 10 (G2): preserve the
                // error that began this unwind episode. A handler may replace
                // it with a restart request, which is a control transfer rather
                // than the program's original error.
                let mut episode_origin: Option<EvalError> = None;
                loop {
                    // FIX-LIB-2: frames in engine-shipped stdlib source do
                    // not claim the error's span — the span stays unset
                    // while unwinding through stdlib and is stamped at the
                    // first non-stdlib frame (the user's call site),
                    // matching the interpreted face's fallback filter.
                    // Recomputed per iteration: `state.source_id` tracks
                    // the frame the unwind is currently passing through.
                    let frame_source = state
                        .source_id
                        .filter(|id| !engine.source_map().is_stdlib(*id));
                    error = attach_instruction_span(
                        error,
                        &state.module,
                        state.fn_index,
                        error_pc,
                        frame_source,
                    );
                    if episode_origin.is_none() {
                        episode_origin = Some(error.clone());
                    }
                    // ADR-043 S2: a park is a FREEZE (ADR-032 shape) — no
                    // condition dispatch, no cleanups, no wind thunks. The
                    // fiber's whole resumable state rides in the error's
                    // snapshot; the unwind machinery must not touch
                    // anything. The scheduler driver reinstalls the slice
                    // on wake.
                    if let Err(error) = match &error {
                        EvalError::ParkEffect(..) => Err(std::mem::replace(
                            &mut error,
                            EvalError::custom("park placeholder"),
                        )),
                        _ => Ok(()),
                    } {
                        return Err(error);
                    }
                    // Dispatch before unwinding; callbacks share this state,
                    // but a propagated condition must not run its handlers twice.
                    error = state.dyn_frames.dispatch(error, engine);
                    // Phase B — unwind the innermost remaining boundary of
                    // the current activation: dynamic frames the activation
                    // owns, then its legacy try/catch tables, then suspend
                    // the activation and continue with its caller. A frame
                    // is consumed at most once per error, cleanups run
                    // innermost-first, and a restart transfer resumes with
                    // the owner activation's exact module/locals/stack.
                    let mut caught = false;
                    loop {
                        loop {
                            let step: Option<DynStep> = {
                                let mut frames = state.dyn_frames.frames.borrow_mut();
                                if frames.len() <= state.dyn_base {
                                    None
                                } else {
                                    let owner = frames.last().map(|f| f.owner_depth()).unwrap();
                                    if owner > state.calls.len() {
                                        // ADR-043 S1: a reinstated DELIMITED
                                        // slice carries dynamic frames whose
                                        // owner activation lives BELOW the
                                        // slice (the handle-form frame rides
                                        // in the pending exit continuation, not
                                        // in the slice). That is the delimited
                                        // shape, not corruption — treat the
                                        // frame as caller-owned so the unwind
                                        // proceeds to the transfer acceptance.
                                        None // caller activation: unwind it next
                                    } else if owner != state.calls.len() {
                                        None // caller activation: unwind it next
                                    } else {
                                        let inner = match state.handlers.last() {
                                            Some(handler) => frames.len() > handler.dyn_boundary,
                                            None => true,
                                        };
                                        if !inner {
                                            None // legacy catch is the innermost boundary
                                        } else {
                                            match frames.pop().unwrap() {
                                                DynFrame::WithHandlers { .. } => {
                                                    Some(DynStep::Continue)
                                                }
                                                DynFrame::EffectHandler { .. } => {
                                                    // The handle scope is
                                                    // abandoned by the unwind;
                                                    // its pending exit
                                                    // continuation was parked at
                                                    // perform and is consumed by
                                                    // the next DeliverPending —
                                                    // or never (typed refusal).
                                                    Some(DynStep::Continue)
                                                }
                                                DynFrame::UnwindProtect {
                                                    cleanup_fns,
                                                    id,
                                                    discharged,
                                                    ..
                                                } => {
                                                    if discharged {
                                                        // ADR-063: the one-shot
                                                        // cleanup already ran (a
                                                        // re-entry reinstated this
                                                        // frame discharged) — the
                                                        // escape must not re-run it.
                                                        Some(DynStep::Continue)
                                                    } else {
                                                        // The one-shot slot is
                                                        // consumed by this unwind —
                                                        // even if the budget stops the
                                                        // cleanup mid-way, a later
                                                        // re-entry must not re-run it
                                                        // (ADR-063 × ADR-064).
                                                        state
                                                            .dyn_frames
                                                            .discharged_unwind_protects
                                                            .borrow_mut()
                                                            .insert(id);
                                                        Some(DynStep::RunCleanup(
                                                            cleanup_fns.clone(),
                                                        ))
                                                    }
                                                }
                                                DynFrame::Wind { id, after, .. } => {
                                                    // An extent live at the
                                                    // invoke site AND in the
                                                    // captured chain is a
                                                    // common-prefix extent: it
                                                    // is neither abandoned (no
                                                    // `after`) nor re-entered
                                                    // (no `before` at resume).
                                                    let common = match &error {
                                                        EvalError::ContinuationTransfer {
                                                            continuation,
                                                            ..
                                                        } => continuation.has_wind(id),
                                                        _ => false,
                                                    };
                                                    if common {
                                                        winds_popped.push(id);
                                                        Some(DynStep::Continue)
                                                    } else {
                                                        winds_popped.push(id);
                                                        Some(DynStep::RunThunk(after.clone()))
                                                    }
                                                }
                                                DynFrame::RestartCase {
                                                    clauses,
                                                    stack_len,
                                                    env: restart_env,
                                                    error_depth,
                                                    handler_depth,
                                                    ..
                                                } => {
                                                    let transfer = match &error {
                                                        EvalError::RestartRequested {
                                                            name,
                                                            args,
                                                            ..
                                                        } => clauses
                                                            .iter()
                                                            .rev()
                                                            .find(|(n, _, _)| n == &**name)
                                                            .map(|(n, arity, target)| {
                                                                (
                                                                    n.clone(),
                                                                    args.as_ref().clone(),
                                                                    *arity,
                                                                    *target,
                                                                )
                                                            }),
                                                        _ => None,
                                                    };
                                                    match transfer {
                                                        Some((_, args, arity, target))
                                                            if args.len() == arity =>
                                                        {
                                                            Some(DynStep::Transfer {
                                                                target,
                                                                args,
                                                                stack_len,
                                                                env: restart_env,
                                                                error_depth,
                                                                handler_depth,
                                                            })
                                                        }
                                                        Some((n, args, arity, _)) => {
                                                            error = EvalError::custom(format!(
                                                                "restart '{n}' arity mismatch: expected {arity}, got {}",
                                                                args.len()
                                                            ));
                                                            Some(DynStep::Continue)
                                                        }
                                                        None => Some(DynStep::Continue),
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            };
                            let Some(step) = step else { break };
                            match step {
                                DynStep::Continue => {}
                                DynStep::RunCleanup(cleanup_fns) => {
                                    let first_failure = run_cleanup_fns(
                                        &state.module,
                                        cleanup_fns,
                                        &mut state.locals,
                                        &state.env,
                                        engine,
                                    );
                                    error = combine_cleanup_failure(
                                        error,
                                        first_failure,
                                        episode_origin.as_ref(),
                                    );
                                }
                                DynStep::RunThunk(after) => {
                                    let cleanup_failure =
                                        call_value(after, Vec::new(), engine).err();
                                    error = combine_cleanup_failure(
                                        error,
                                        cleanup_failure,
                                        episode_origin.as_ref(),
                                    );
                                }
                                DynStep::Transfer {
                                    target,
                                    args,
                                    stack_len,
                                    env: restart_env,
                                    error_depth,
                                    handler_depth,
                                } => {
                                    state.stack.truncate(stack_len);
                                    state.env = restart_env;
                                    state.error_envs.truncate(error_depth);
                                    state.handlers.truncate(handler_depth);
                                    for value in args {
                                        state.stack.push(value);
                                    }
                                    state.pc = target;
                                    caught = true;
                                    break;
                                }
                            }
                        }
                        if caught {
                            break;
                        }
                        // Legacy try/catch tables of the current activation,
                        // interleaved with dynamic frames by push order.
                        let Some(handler) = state.handlers.last() else {
                            // No boundaries left inside this activation:
                            // unwind to the caller and walk its frames.
                            let Some(frame) = state.calls.pop() else {
                                // Nothing left to unwind. A continuation
                                // transfer addressed to THIS run resumes
                                // here (WP-06); anything else escapes — a
                                // chain-owning loop translates a foreign
                                // transfer into the typed rejection.
                                if let EvalError::ContinuationTransfer {
                                    continuation,
                                    value,
                                    ..
                                } = &error
                                {
                                    // Token equality is the whole test: each
                                    // outermost loop minted a fresh token at
                                    // entry (0.3 L6), so a matching token
                                    // means the capturing run is the one
                                    // executing right now; a stale token
                                    // means the capturing form's loop has
                                    // exited and the transfer is a typed
                                    // rejection below.
                                    let owned =
                                        continuation.run_token == state.dyn_frames.run_token.get();
                                    if !owned {
                                        // P0-5 ②: effect continuations get
                                        // the dedicated Gate-3 category; a
                                        // whole call/cc continuation keeps
                                        // its established generic rejection.
                                        if continuation.delimited {
                                            return Err(EvalError::EffectContinuationWrongRun {
                                                detail:
                                                    "continuation escaped its run — the capturing run has exited (ADR-023 L6 ownership)"
                                                        .into(),
                                                span: crate::error::SpanContext::DUMMY,
                                            });
                                        }
                                        return Err(EvalError::custom(
                                            "continuation escaped its run",
                                        ));
                                    }
                                    // P0-5 ②: the Gate-3 wrong-fiber half.
                                    // Captured in fiber A, invoked from fiber
                                    // B — or across the fiber/top-level edge
                                    // — refuses too, independently of the
                                    // escape exception (ownership is gate 3).
                                    let here = crate::vm::scheduler::current_fiber();
                                    if continuation.fiber != here {
                                        let label = |fiber: Option<u64>| match fiber {
                                            Some(id) => format!("fiber {id}"),
                                            None => "the top level".to_string(),
                                        };
                                        if continuation.delimited {
                                            return Err(EvalError::EffectContinuationWrongFiber {
                                                captured: label(continuation.fiber),
                                                invoked: label(here),
                                                span: crate::error::SpanContext::DUMMY,
                                            });
                                        }
                                        return Err(EvalError::custom(format!(
                                            "continuation escaped its fiber: captured in {}, invoked from {}",
                                            label(continuation.fiber),
                                            label(here)
                                        )));
                                    }
                                    if owned {
                                        // Multi-shot: the snapshot is cloned,
                                        // never consumed. The current frame's
                                        // depth charge is held until the run
                                        // ends (resume_depth).
                                        // Re-entry hooks: extents in the
                                        // captured chain that were neither
                                        // live here nor popped by this unwind
                                        // were left at the capture — their
                                        // `before` runs outermost-first as
                                        // the chain is reinstalled.
                                        let mut skip_before = winds_popped.clone();
                                        for frame in state.dyn_frames.frames.borrow().iter() {
                                            if let DynFrame::Wind { id, .. } = frame {
                                                skip_before.push(*id);
                                            }
                                        }
                                        if let EvalError::ContinuationTransfer {
                                            pending: Some(pending),
                                            ..
                                        } = &error
                                        {
                                            effect_pending_push();
                                            state.pending_resumes.push((**pending).clone());
                                        }
                                        let (restored, current, guard) = resume_continuation(
                                            continuation,
                                            value,
                                            engine,
                                            &state.dyn_frames,
                                            &skip_before,
                                        )?;
                                        winds_popped.clear();
                                        state.resume_depth.push(guard);
                                        state.calls = restored;
                                        let _ = fn_record.take();
                                        state.module = current.module.clone();
                                        state.fn_index = current.fn_index;
                                        state.locals = current.locals.clone();
                                        state.env = current.env.clone();
                                        state.stack = current.stack.clone();
                                        state.handlers = current.handlers.clone();
                                        state.error_envs = current.error_envs.clone();
                                        state.source_id = current.source_id;
                                        state.pc = current.pc;
                                        module_ref = Arc::clone(&state.module);
                                        fn_record = module_ref.functions.get(state.fn_index);
                                        caught = true;
                                        break;
                                    }
                                    // The !owned / wrong-fiber cases above
                                    // return their typed refusals; this arm
                                    // is unreachable for a transfer now.
                                    return Err(EvalError::EffectContinuationWrongRun {
                                        detail:
                                            "continuation escaped its run — the capturing run has exited (ADR-023 L6 ownership)"
                                                .into(),
                                        span: crate::error::SpanContext::DUMMY,
                                    });
                                }
                                return Err(error);
                            };
                            let _ = fn_record.take();
                            state.module = frame.module;
                            state.fn_index = frame.fn_index;
                            state.locals = frame.locals;
                            state.env = frame.env;
                            state.stack = frame.stack;
                            state.handlers = frame.handlers;
                            state.error_envs = frame.error_envs;
                            state.source_id = frame.source_id;
                            state.pc = frame.pc;
                            error_pc = frame.call_pc;
                            module_ref = Arc::clone(&state.module);
                            fn_record = module_ref.functions.get(state.fn_index);
                            break;
                        };
                        if matches!(
                            error,
                            EvalError::RestartRequested { .. }
                                | EvalError::ContinuationTransfer { .. }
                        ) {
                            state.handlers.pop();
                            continue;
                        }
                        let kind = crate::special::zos_forms::extract_error_type(&error);
                        if let Some(target) = handler
                            .table
                            .iter()
                            .find(|(name, _, _)| *name == kind || *name == "any")
                            .map(|(_, target, _)| *target)
                        {
                            // The winning clause's optional binding name:
                            // three-element catch shape (FIX-CATCH-BIND).
                            let binding = handler
                                .table
                                .iter()
                                .find(|(name, _, _)| *name == kind || *name == "any")
                                .and_then(|(_, _, binding)| binding.clone());
                            let handler = state.handlers.pop().unwrap();
                            state.stack.truncate(handler.stack_len);
                            state.error_envs.truncate(handler.error_depth);
                            state.error_envs.push(handler.env.clone());
                            state.env = Gc::new(Env::new(Some(handler.env)));
                            state
                                .env
                                .set("*error*".into(), Value::String(error.to_string()));
                            // Bind `e` to the error object exactly like the
                            // Rust special form (zos_forms.rs error_object):
                            // a map {:type <category> :message <rendered>}.
                            if let Some(name) = binding {
                                state.env.set(
                                    name.into(),
                                    crate::special::zos_forms::error_object(&error),
                                );
                            }
                            state.pc = target;
                            caught = true;
                            break;
                        }
                        state.handlers.pop();
                    }
                    if caught {
                        *state.dyn_frames.dispatched.borrow_mut() = None;
                        break;
                    }
                }
            }
        }
    }
}

/// Install a continuation snapshot for resumption: clone the captured
/// frames (each re-armed with a fresh depth charge), restore the captured
/// dynamic chain, and project the current frame with the delivered value
/// pushed and the pc at the resume point. The snapshot itself is left
/// intact for further invocations.
fn resume_continuation<'a>(
    continuation: &Continuation,
    value: &Value,
    engine: &'a dyn EvalEngine,
    dyn_frames: &VmDynamicState,
    skip_before: &[u64],
) -> Result<
    (
        Vec<CallFrame<'a>>,
        CapturedFrame,
        crate::observer::DepthGuard<'a>,
    ),
    EvalError,
> {
    // The chain is reinstalled progressively so a re-entered extent's
    // `before` hook runs with everything below it already live (WP-06
    // slice 2): outermost-first, and only for extents that were not live
    // at the invoke site (`skip_before`).
    *dyn_frames.frames.borrow_mut() = Vec::new();
    for frame in continuation.dyn_frames.iter() {
        match frame {
            DynFrame::Wind { id, before, .. } => {
                if !skip_before.contains(id) {
                    call_value(before.clone(), Vec::new(), engine)?;
                }
            }
            DynFrame::UnwindProtect {
                cleanup_fns,
                owner,
                id,
                discharged,
            } => {
                // ADR-063 clause 3: unwind-protect is one-shot. A cleanup
                // that already executed (recorded on the frame after a
                // re-entry, or in the executor's discharge set after an
                // earlier escape) is reinstated discharged — a later
                // unwind or normal exit pops it without re-running. A
                // cleanup the reentry path BYPASSED is compensated at
                // the reentry boundary, exactly once.
                let already =
                    *discharged || dyn_frames.discharged_unwind_protects.borrow().contains(id);
                if !already {
                    let captured = continuation
                        .frames
                        .get(*owner)
                        .unwrap_or(&continuation.current);
                    let mut locals = captured.locals.clone();
                    let failure = run_cleanup_fns(
                        &captured.module,
                        cleanup_fns.clone(),
                        &mut locals,
                        &captured.env,
                        engine,
                    );
                    dyn_frames
                        .discharged_unwind_protects
                        .borrow_mut()
                        .insert(*id);
                    if let Some(e) = failure {
                        return Err(e);
                    }
                }
                dyn_frames
                    .frames
                    .borrow_mut()
                    .push(DynFrame::UnwindProtect {
                        cleanup_fns: cleanup_fns.clone(),
                        owner: *owner,
                        id: *id,
                        discharged: true,
                    });
                continue;
            }
            _ => {}
        }
        dyn_frames.frames.borrow_mut().push(frame.clone());
    }
    *dyn_frames.dispatched.borrow_mut() = None;
    let mut restored: Vec<CallFrame<'a>> = Vec::with_capacity(continuation.frames.len());
    // Snapshot order, no reversal: bottom-first in, bottom-first out — the
    // immediate caller stays the LAST element so each replayed Return pops
    // its own caller. The former `.rev()` inverted multi-frame resumes and
    // mis-paired end-dynamic-wind's owner-depth checks (0.3 L6 tracer
    // evidence; single-frame snapshots masked it).
    for captured in continuation.frames.iter() {
        let guard = engine.observation().enter_depth().map_err(|()| {
            EvalError::stack_depth_exhausted(
                engine.observation().depth_reached(),
                engine.observation().depth_ceiling(),
            )
        })?;
        restored.push(CallFrame {
            module: captured.module.clone(),
            fn_index: captured.fn_index,
            locals: captured.locals.clone(),
            env: captured.env.clone(),
            stack: captured.stack.clone(),
            handlers: captured.handlers.clone(),
            error_envs: captured.error_envs.clone(),
            source_id: captured.source_id,
            pc: captured.pc,
            call_pc: captured.call_pc,
            _depth: guard,
        });
    }
    let mut current = continuation.current.clone();
    current.stack.push(value.clone());
    // ADR-073: first-class re-entry restores the carried register state —
    // multiple-value contexts take the full delivery, single-value
    // positions take the primary (ADR-066). Mirror-boundary captures
    // (pause/restore, effect resumes) carry None and keep the ADR-050
    // single-value contract.
    match continuation.values.as_ref() {
        Some(values) if !values.is_empty() => crate::mvalues::set((**values).clone()),
        _ => crate::mvalues::clear(),
    }
    let guard = engine.observation().enter_depth().map_err(|()| {
        EvalError::stack_depth_exhausted(
            engine.observation().depth_reached(),
            engine.observation().depth_ceiling(),
        )
    })?;
    Ok((restored, current, guard))
}

/// Clone a captured continuation with `value` pushed as the delivered
/// result at the resume point (ADR-043 S2: the scheduler wake delivers
/// the op's resolution where the perform's operands were). Multi-shot:
/// the original snapshot is left intact.
pub(crate) fn resume_snapshot_with(cont: &Continuation, value: Value) -> Continuation {
    let mut copy = cont.clone();
    copy.current.stack.push(value);
    copy
}

/// Resume a paused run (WP-06 slice 3, ADR-032): reinstall the snapshot's
/// frames and dynamic chain exactly as captured — no hook runs, nothing
/// unwinds — and continue the dispatch loop. The same-thread discipline is
/// the caller's: the session owns the pause and its worker thread, and the
/// heap is a thread instance (ADR-031).
pub(crate) fn run_loop_resumed(
    engine: &dyn EvalEngine,
    snapshot: &Continuation,
) -> Result<Value, EvalError> {
    run_loop(
        snapshot.current.module.clone(),
        snapshot.current.fn_index,
        snapshot.current.locals.clone(),
        &snapshot.current.env,
        engine,
        Some(snapshot),
    )
}

pub(crate) fn pop_stack(stack: &mut Vec<Value>) -> Result<Value, EvalError> {
    stack
        .pop()
        .ok_or_else(|| EvalError::custom("operand stack underflow"))
}

/// Build a function value for a module function record, snapshoting the
/// capture descriptors against the current locals. Used to lazily
/// materialize cleanup closures (and any future deferred closure) at the
/// point they actually run, so ordinary paths allocate nothing.
pub(crate) fn make_function_value(
    module: &Arc<ModuleArtifact>,
    fn_index: usize,
    locals: &mut [LocalSlot],
    env: &Gc<Env>,
) -> Result<Value, EvalError> {
    let target = module
        .functions
        .get(fn_index)
        .ok_or_else(|| EvalError::custom("function index out of range"))?;
    let captures = snapshot_captures(&target.captures, locals)?;
    Ok(Value::Function(Gc::new(Function {
        params: target.params.clone(),
        rest_param: target.rest.clone(),
        body: Sexp::Nil,
        env: env.clone(),
        compiled: Some(Arc::new(Closure {
            module: Arc::clone(module),
            fn_index,
            captures,
        })),
        // ADR-080: the artifact's documentation rides the function value.
        doc: std::cell::RefCell::new(target.doc.clone().map(|text| {
            crate::doc::Doc::new(
                text,
                target.doc_format.unwrap_or(crate::doc::DocFormat::Unknown),
            )
        })),
    })))
}

/// Run an unwind-protect cleanup body list to completion (R2). Cleanups
/// run on the normal-body exit AND the error-unwind path, all of them: a
/// failing cleanup never skips the rest, and only the FIRST failure is
/// reported (later failures are dropped — the same rule both paths have
/// always applied). Each index is materialized into a zero-arg closure
/// over the current frame's locals/env, exactly as the two former inline
/// copies did.
fn run_cleanup_fns(
    module: &Arc<ModuleArtifact>,
    cleanup_fns: Vec<usize>,
    locals: &mut [LocalSlot],
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Option<EvalError> {
    let mut first_failure: Option<EvalError> = None;
    for idx in cleanup_fns {
        let result = make_function_value(module, idx, locals, env)
            .and_then(|closure| call_value(closure, Vec::new(), engine));
        if let Err(e) = result
            && first_failure.is_none()
        {
            first_failure = Some(e);
        }
    }
    first_failure
}

/// Merge a cleanup failure under the error that caused this unwind episode
/// (R2): the cause stays primary and the cleanup failure rides along in
/// `WithCleanupError` so handlers can observe both.
fn combine_cleanup_failure(
    cause: EvalError,
    cleanup: Option<EvalError>,
    origin: Option<&EvalError>,
) -> EvalError {
    match cleanup {
        None => cause,
        Some(cleanup) => {
            let cause = fold_cause(&cause, origin);
            let span = cause.span_context().clone();
            EvalError::WithCleanupError {
                cause: Box::new(cause),
                cleanup: Box::new(cleanup),
                span,
            }
        }
    }
}

/// A restart request is a handler's control transfer, not the error the
/// program signalled. If cleanup also fails during that transfer, report the
/// original episode error as the cause so restart and unwind-protect shapes
/// have the same double-report contract (ADR-064/ADR-079 G2).
fn fold_cause(error: &EvalError, origin: Option<&EvalError>) -> EvalError {
    match error {
        EvalError::RestartRequested { .. } => origin.cloned().unwrap_or_else(|| error.clone()),
        _ => error.clone(),
    }
}

/// Extract a symbol operand from a stack value (R5). The condition
/// system's four arms (WithHandlers clauses, Signal, InvokeRestart,
/// FindRestart) share one typed rejection when the operand isn't a
/// symbol.
fn symbol_operand(value: &Value) -> Result<String, EvalError> {
    match value {
        Value::Symbol(s) => Ok(s.clone()),
        other => Err(EvalError::type_error("symbol", other.value_type())),
    }
}

/// Identity of an engine executor (R5): a `dyn EvalEngine` view's data
/// pointer is stable for one executor's lifetime and equal across views
/// of the same object — the property the dynamic-chain owner tag and the
/// restart closure's ownership check both rely on. The executor must not
/// move during a run.
fn engine_identity(engine: &dyn EvalEngine) -> usize {
    engine as *const dyn EvalEngine as *const u8 as usize
}

/// Observation reports for a compiled call (R5). Both ports report here:
/// the event port names the callee, the teaching port names the CALLER's
/// module — the redaction boundary an allowlist matches on — and renders
/// the arguments under its caps, only once opted in. P-1 (PF-1): the
/// callee name is materialized only when a port is listening — with no
/// observer the call path used to pay a String clone per compiled call
/// regardless.
fn report_compiled_call(
    engine: &dyn EvalEngine,
    callee_name: Option<&str>,
    tail: bool,
    args: &[Value],
    module_name: &str,
    location: (usize, usize),
    depth: usize,
) {
    let observation = engine.observation();
    if !(observation.is_active() || observation.teaching_active()) {
        return;
    }
    let callee = callee_name.unwrap_or("#<function>").to_string();
    if observation.is_active() {
        let kind = if tail {
            crate::observer::EventKind::TailCall
        } else {
            crate::observer::EventKind::Call
        };
        observation.report(kind, || callee.clone(), None);
    }
    if observation.teaching_active() {
        let mut truncated = false;
        let rendered: Vec<String> = args
            .iter()
            .take(crate::observer::TEACH_MAX_ARGS)
            .map(|arg| crate::observer::teach_render(arg, 0, &mut truncated))
            .collect();
        let truncated = truncated || args.len() > crate::observer::TEACH_MAX_ARGS;
        let (line, col) = location;
        observation.report_teaching_call(&mut crate::observer::TeachingCall {
            sequence: 0,
            name: callee,
            module: module_name.to_string(),
            line,
            col,
            depth,
            tail,
            args: rendered,
            truncated,
        });
    }
}

/// Observation reports for a Return from a compiled frame (R5): the
/// event port carries the value kind, the teaching port the caller-side
/// location, mirroring `report_compiled_call`.
fn report_return(
    engine: &dyn EvalEngine,
    value: &Value,
    module_name: &str,
    location: (usize, usize),
    depth: usize,
) {
    let observation = engine.observation();
    if observation.is_active() {
        let kind = value.value_type().to_string();
        observation.report(crate::observer::EventKind::Return, || kind, None);
    }
    if observation.teaching_active() {
        let (line, col) = location;
        let value_kind = value.value_type().to_string();
        observation.report_teaching_return(&mut crate::observer::TeachingReturn {
            sequence: 0,
            module: module_name.to_string(),
            line,
            col,
            depth,
            value_kind,
        });
    }
}

/// Resolve the source span of an instruction, mirroring
/// `attach_instruction_span` so a signalled condition carries its own
/// provenance before the error-context attach runs.
pub(crate) fn span_at(
    module: &ModuleArtifact,
    fn_index: usize,
    pc: usize,
    source_id: Option<crate::span::SourceId>,
) -> Option<crate::span::Span> {
    let (line, col) = module.functions.get(fn_index)?.debug.get(pc)?.as_ref()?;
    let source = module.source.as_ref()?;
    let mut span = *source.spans.get()?.get(&(*line, *col))?;
    span.source_id = source_id?;
    Some(span)
}

pub(crate) fn metadata_forms(payload: Value) -> Result<Vec<Sexp>, EvalError> {
    match macros::value_to_sexp(&payload)? {
        Sexp::List(items, _) | Sexp::Vector(items, _) => Ok(items.into_iter().collect()),
        other => Ok(vec![other]),
    }
}

pub(crate) fn handle_metadata(
    engine: &dyn EvalEngine,
    env: &Gc<Env>,
    op: &str,
    payload: Value,
) -> Result<Value, EvalError> {
    let forms = metadata_forms(payload)?;
    let result = match op {
        "require" => crate::special::module_forms::do_require(&forms, env, engine),
        "export" => crate::special::module_forms::do_export(&forms, env, engine),
        "package" => crate::special::zos_forms::do_defpackage(&forms, env, engine),
        "generic" => crate::special::zos_forms::do_defgeneric(&forms, &None, env, engine),
        other => return Err(EvalError::custom(format!("unknown metadata op: {other}"))),
    }?;
    Ok(result.into_value())
}

pub(crate) fn snapshot_capture(
    name: &Value,
    locals: &mut [LocalSlot],
) -> Result<Gc<RefCell<BindingCell>>, EvalError> {
    let Value::Vector(parts) = name else {
        return Err(EvalError::invalid_form("capture descriptor must be vector"));
    };
    if parts.len() != 2
        || !matches!(parts.front(), Some(Value::Keyword(kind)) if kind == "local" || kind == "capture")
    {
        return Err(EvalError::invalid_form("invalid capture descriptor"));
    }
    let Some(Value::Integer(index)) = parts.get(1) else {
        return Err(EvalError::invalid_form("capture index must be integer"));
    };
    let index =
        usize::try_from(*index).map_err(|_| EvalError::invalid_form("negative capture index"))?;
    Ok(locals
        .get_mut(index)
        .ok_or_else(|| EvalError::invalid_form("capture index out of range"))?
        .capture())
}

pub(crate) fn snapshot_captures(
    names: &Vector<Value>,
    locals: &mut [LocalSlot],
) -> Result<Vector<Gc<RefCell<BindingCell>>>, EvalError> {
    names
        .iter()
        .map(|name| snapshot_capture(name, locals))
        .collect()
}

pub(crate) fn install_macro_function(
    name: String,
    value: Value,
    env: &Gc<Env>,
) -> Result<Value, EvalError> {
    let Value::Function(function) = value else {
        return Err(EvalError::type_error("function", value.value_type()));
    };
    let value = Value::Macro(Gc::new(Macro {
        name: name.clone(),
        params: function.params.clone(),
        rest_param: function.rest_param.clone(),
        body: function.body.clone(),
        env: function.env.clone(),
        compiled: function.compiled.clone(),
        doc: std::cell::RefCell::new(function.doc.borrow().clone()),
    }));
    // Compiled macros occupy the function namespace exclusively.
    env.set_fn(name, value.clone());
    Ok(value)
}

pub(crate) fn install_module(
    name: Value,
    exports: Value,
    body: Value,
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
    doc: Option<crate::doc::Doc>,
) -> Result<Value, EvalError> {
    let name = crate::module::parse_module_name(&name)?;
    let (Value::List(exports, _) | Value::Vector(exports)) = exports else {
        return Err(EvalError::invalid_form(
            "module :export must be a list or vector",
        ));
    };
    let mut names = Vec::with_capacity(exports.len());
    for export in exports.iter() {
        match export {
            Value::Symbol(name) | Value::Keyword(name) => names.push(name.clone()),
            other => {
                return Err(EvalError::invalid_form(format!(
                    "module export symbols must be keywords or symbols, got {}",
                    other.value_type()
                )));
            }
        }
    }
    let Value::Function(function) = body else {
        return Err(EvalError::type_error("function", body.value_type()));
    };
    let module_env = Gc::new(Env::new(Some(env.clone())));
    let mut function = (*function).clone();
    function.env = module_env.clone();
    // The body runs with the module marked as defining: a require of this
    // name during the body is a typed circular error (ADR-024 细则).
    engine.begin_module_definition(&name);
    engine.push_module_exports();
    let result = call_value(Value::Function(Gc::new(function)), Vec::new(), engine);
    let declared = engine.take_module_exports();
    engine.end_module_definition(&name);
    let result = result?;
    for name in declared {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    let module = crate::module::Module {
        name,
        env: module_env,
        exports: names,
        source: None,
        doc: std::cell::RefCell::new(doc),
    };
    module.validate_exports()?;
    engine.register_module(module);
    Ok(result)
}

pub(crate) fn install_method(
    metadata: Value,
    body: Value,
    env: &Gc<Env>,
    doc: Option<crate::doc::Doc>,
) -> Result<Value, EvalError> {
    use crate::zos::gf::{Method, MethodQualifier, Specializer};
    let forms = metadata_forms(metadata)?;
    let Some(Sexp::Symbol(name, _)) = forms.first() else {
        return Err(EvalError::type_error("symbol", "gf name"));
    };
    let (qualifier, index) = match forms.get(1) {
        Some(Sexp::Keyword(kind, _)) if kind == "before" => (MethodQualifier::Before, 2),
        Some(Sexp::Keyword(kind, _)) if kind == "after" => (MethodQualifier::After, 2),
        Some(Sexp::Keyword(kind, _)) if kind == "around" => (MethodQualifier::Around, 2),
        _ => (MethodQualifier::Primary, 1),
    };
    let Some(Sexp::List(specs, _) | Sexp::Vector(specs, _)) = forms.get(index) else {
        return Err(EvalError::type_error("list", "specializers"));
    };
    let mut specializers = Vec::with_capacity(specs.len());
    for spec in specs {
        match spec {
            Sexp::Symbol(_, _) => specializers.push(Specializer::T),
            Sexp::List(pair, _) if pair.len() == 2 => {
                if let (Sexp::Symbol(_, _), Sexp::Symbol(kind, _)) = (&pair[0], &pair[1]) {
                    specializers.push(Specializer::Exact(kind.clone()));
                }
            }
            other => {
                return Err(EvalError::invalid_form(format!(
                    "invalid specializer: {other}"
                )));
            }
        }
    }
    let Value::Function(body) = body else {
        return Err(EvalError::type_error("function", body.value_type()));
    };
    // ADR-081 决定 7: the same typed target failures as the AST and
    // meta faces.
    let gf = crate::zos::gf::resolve_method_target(env, name)?;
    gf.add_method(Gc::new(Method {
        specializers,
        qualifier,
        body,
        doc: std::cell::RefCell::new(doc),
    }));
    Ok(Value::Nil)
}

fn instruction_source_span(
    module: &ModuleArtifact,
    fn_index: usize,
    pc: usize,
    source_id: Option<crate::span::SourceId>,
) -> Option<crate::span::Span> {
    let Some(Some((line, col))) = module.functions.get(fn_index).and_then(|f| f.debug.get(pc))
    else {
        return None;
    };
    let source_id = source_id?;
    let mut span = *module.source.as_ref()?.spans.get()?.get(&(*line, *col))?;
    span.source_id = source_id;
    Some(span)
}

pub(crate) fn attach_instruction_span(
    error: EvalError,
    module: &ModuleArtifact,
    fn_index: usize,
    pc: usize,
    source_id: Option<crate::span::SourceId>,
) -> EvalError {
    let context = match &error {
        EvalError::SymbolNotFound(_, span)
        | EvalError::GenericFunctionNotFound(_, span)
        | EvalError::UndefinedFunction(_, span)
        | EvalError::FunctionHint(_, span)
        | EvalError::HeadValueHint(_, span)
        | EvalError::SpecialFormHint(_, span)
        | EvalError::UnhandledEffect(_, span)
        | EvalError::InvalidForm(_, span)
        | EvalError::MacroError(_, span)
        | EvalError::Custom(_, span) => span,
        EvalError::UninitializedBinding { span, .. } => span,
        EvalError::NotAGenericFunction { span, .. } => span,
        EvalError::ParkEffect(p) => &p.span,
        EvalError::PerformRequest(p) => &p.span,
        EvalError::EffectContinuationWrongRun { span, .. }
        | EvalError::EffectContinuationWrongFiber { span, .. }
        | EvalError::CompilerDiagnostic { span, .. } => span,
        EvalError::FuturePark { span, .. } | EvalError::FutureDeadlock { span, .. } => span,
        EvalError::NotAFunction { span, .. }
        | EvalError::WrongArgCount { span, .. }
        | EvalError::WrongArgCountMin { span, .. }
        | EvalError::MissingRequiredArg { span, .. }
        | EvalError::WrongArgCountRange { span, .. }
        | EvalError::IndexOutOfBounds { span, .. }
        | EvalError::TypeError { span, .. }
        | EvalError::DivisionByZero { span }
        | EvalError::RecurNotTail { span }
        | EvalError::RecurWithoutLoop { span }
        | EvalError::Cancelled { span, .. }
        | EvalError::CapabilityDenied { span, .. }
        | EvalError::ContinuationBarrier { span, .. }
        | EvalError::TimedOut { span, .. }
        | EvalError::LoadError(_, span)
        | EvalError::Condition { span, .. }
        | EvalError::RestartRequested { span, .. }
        | EvalError::WithCleanupError { span, .. }
        | EvalError::ContinuationTransfer { span, .. }
        | EvalError::Paused { span, .. }
        | EvalError::ReadOnlyPath { span, .. }
        | EvalError::QuotaExceeded { span, .. }
        | EvalError::EncodingError { span, .. }
        | EvalError::Cffi { span, .. } => span,
    };
    if context.span.is_some() {
        return error;
    }
    let Some(Some((line, col))) = module.functions.get(fn_index).and_then(|f| f.debug.get(pc))
    else {
        return error;
    };
    let span = source_id.and_then(|source_id| {
        let mut span = *module.source.as_ref()?.spans.get()?.get(&(*line, *col))?;
        span.source_id = source_id;
        Some(span)
    });
    error.with_opt_span(span)
}

pub(crate) fn lookup_global(
    engine: &dyn EvalEngine,
    name: &str,
    lexical_env: &Gc<Env>,
) -> Result<Value, EvalError> {
    if let Some(v) = lexical_env.get_checked(name)? {
        return Ok(v);
    }
    if let Some(v) = engine.env().get_checked(name)? {
        return Ok(v);
    }
    if let Some(v) = crate::special::module_forms::resolve_qualified(engine, name) {
        return Ok(v);
    }
    Err(EvalError::symbol_not_found(name))
}

// ─── Global call-site slots (ADR-039) ───────────────────────────────────

/// Where a slot's name resolved, with the env that must hold the cached
/// value. The evidence path is built into a caller-provided scratch Vec so
/// a re-capture (including a displaced site's) reuses the slot's existing
/// storage and allocates nothing.
enum SlotTarget {
    /// Found inside the lexical chain at the `capture` env; the path runs
    /// from the frame env down to and including it.
    Chain { capture: Gc<Env>, value: Value },
    /// Found in the engine root env *beyond* the lexical chain (e.g. user
    /// macros seen from the compiler env); the path covers the whole chain.
    Root {
        root: (u64, u64),
        root_env: Gc<Env>,
        root_path: Vec<(u64, u64)>,
        value: Value,
    },
    /// Qualified `ns/name` module resolution — never cached: the module
    /// registry carries no generation counter, so such sites stay on the
    /// by-name path.
    Uncached(Value),
}

/// Resolve a slot's name exactly as `lookup_global` does — lexical chain
/// first, engine root beyond it, qualified modules last — while recording
/// which envs' generations pin the result into `path` (ADR-039). Every env
/// between the frame and the capture point is listed: a later def in any of
/// them could shadow or remove the binding, and only its generation bump
/// reveals that.
fn resolve_slot_target(
    engine: &dyn EvalEngine,
    name: &str,
    env: &Gc<Env>,
    path: &mut Vec<(u64, u64)>,
    ns: SlotNs,
) -> Result<SlotTarget, EvalError> {
    path.clear();
    let root = engine.env();
    let walk_fns = matches!(ns, SlotNs::Fn | SlotNs::Call);
    if walk_fns {
        // Function and call slots share the same strict function-only walk.

        let mut cursor: Option<&Gc<Env>> = Some(env);
        while let Some(scope) = cursor {
            path.push((scope.id(), scope.generation()));
            if let Some(value) = scope.get_fn_owned_checked(name)? {
                return Ok(SlotTarget::Chain {
                    capture: scope.clone(),
                    value,
                });
            }
            cursor = scope.parent_handle();
        }
        let mut root_path = Vec::new();
        let mut root_cursor: Option<&Gc<Env>> = Some(&root);
        while let Some(scope) = root_cursor {
            root_path.push((scope.id(), scope.generation()));
            if let Some(value) = scope.get_fn_owned_checked(name)? {
                return Ok(SlotTarget::Root {
                    root: (root.id(), root.generation()),
                    root_env: scope.clone(),
                    root_path,
                    value,
                });
            }
            root_cursor = scope.parent_handle();
        }
    }
    if ns != SlotNs::Value {
        if let Some(value) = crate::special::module_forms::resolve_qualified_fn(engine, name) {
            return Ok(SlotTarget::Uncached(value));
        }
        return match ns {
            SlotNs::Fn => {
                if crate::special::is_special_form_name(name) {
                    Err(EvalError::special_form_hint(name))
                } else {
                    Err(EvalError::function_hint(name))
                }
            }
            SlotNs::Call => {
                if env.get_checked(name)?.is_some()
                    || root.get_checked(name)?.is_some()
                    || crate::special::module_forms::resolve_qualified(engine, name).is_some()
                {
                    Err(EvalError::head_value_hint(name))
                } else if crate::special::is_special_form_name(name) {
                    Err(EvalError::special_form_hint(name))
                } else {
                    Err(EvalError::symbol_not_found(name))
                }
            }
            SlotNs::Value => unreachable!(),
        };
    }
    // Bare symbol reads resolve only in the value namespace.
    let mut cursor: Option<&Gc<Env>> = Some(env);
    while let Some(scope) = cursor {
        path.push((scope.id(), scope.generation()));
        let hit = scope.get_owned_checked(name)?;
        if let Some(value) = hit {
            return Ok(SlotTarget::Chain {
                capture: scope.clone(),
                value,
            });
        }
        cursor = scope.parent_handle();
    }
    let mut root_path = Vec::new();
    let mut root_cursor: Option<&Gc<Env>> = Some(&root);
    while let Some(scope) = root_cursor {
        root_path.push((scope.id(), scope.generation()));
        if let Some(value) = scope.get_owned_checked(name)? {
            return Ok(SlotTarget::Root {
                root: (root.id(), root.generation()),
                root_env: scope.clone(),
                root_path,
                value,
            });
        }
        root_cursor = scope.parent_handle();
    }
    if let Some(value) = crate::special::module_forms::resolve_qualified(engine, name) {
        return Ok(SlotTarget::Uncached(value));
    }
    match ns {
        SlotNs::Fn => {
            if crate::special::is_special_form_name(name) {
                Err(EvalError::special_form_hint(name))
            } else {
                Err(EvalError::function_hint(name))
            }
        }
        SlotNs::Value => {
            if !name.contains('/') && (env.get_fn(name).is_some() || root.get_fn(name).is_some()) {
                Err(EvalError::function_hint(name))
            } else if crate::special::is_special_form_name(name) {
                Err(EvalError::special_form_hint(name))
            } else {
                Err(EvalError::symbol_not_found(name))
            }
        }
        SlotNs::Call => Err(EvalError::head_value_hint(name)),
    }
}

impl SlotEvidence {
    /// Walk the executing frame's chain and confirm every recorded env is
    /// still the same instance (ids are never reused) with an unchanged
    /// binding-set generation. On success, returns the env that holds the
    /// cached value: the capture point, or the engine root for beyond-chain
    /// captures.
    fn verify(&self, env: &Gc<Env>, engine: &dyn EvalEngine) -> Option<Gc<Env>> {
        // P-1 (PF-6): the walk borrows the chain (ids are never reused,
        // so identity checks need no owned handles) and clones a handle
        // only once at the success exit.
        let mut cursor: Option<&Gc<Env>> = Some(env);
        let mut holder: Option<&Gc<Env>> = None;
        for (id, generation) in &self.path {
            let scope = cursor?;
            if scope.id() != *id || scope.generation() != *generation {
                return None;
            }
            cursor = scope.parent_handle();
            holder = Some(scope);
        }
        match &self.root {
            Some((id, generation)) => {
                let root = engine.env();
                if root.id() != *id || root.generation() != *generation {
                    return None;
                }
                let mut cursor: Option<&Gc<Env>> = Some(&root);
                let mut holder = None;
                for (id, generation) in &self.root_path {
                    let scope = cursor?;
                    if scope.id() != *id || scope.generation() != *generation {
                        return None;
                    }
                    cursor = scope.parent_handle();
                    holder = Some(scope);
                }
                holder.cloned()
            }
            None => holder.cloned(),
        }
    }
}

impl GlobalSlot {
    /// Read this site's global for a frame whose lexical env is `env`:
    /// evidence-verified cache first, silent by-name fallback with
    /// re-capture otherwise (ADR-039). The fallback never errors *because
    /// of the cache* — a miss costs the ordinary lookup, and a missing
    /// symbol raises the same error the uncached path always did.
    pub(crate) fn resolve(
        &self,
        env: &Gc<Env>,
        engine: &dyn EvalEngine,
    ) -> Result<Value, EvalError> {
        if let Some(evidence) = self.evidence.borrow().as_ref() {
            if let Some(holder) = evidence.verify(env, engine) {
                if let Some(value) = holder.slot_value(self.site) {
                    return Ok(value);
                }
            }
        }
        // Silent fallback: resolve by name, then re-capture. The evidence's
        // path Vec is taken out and reused as the walk's scratch, so a site
        // re-capturing over and over (direct-mapped displacement, or a def
        // churn heavy in generations) pays no allocation — the fallback
        // path costs the same as the pre-slot by-name lookup.
        let mut path = self
            .evidence
            .borrow_mut()
            .take()
            .map_or_else(Vec::new, |evidence| evidence.path);
        let target = resolve_slot_target(engine, &self.name, env, &mut path, self.ns)?;
        match target {
            SlotTarget::Chain { capture, value } => {
                capture.set_slot_value(self.site, value.clone());
                *self.evidence.borrow_mut() = Some(SlotEvidence {
                    path,
                    root: None,
                    root_path: Vec::new(),
                });
                Ok(value)
            }
            SlotTarget::Root {
                root,
                root_env,
                root_path,
                value,
            } => {
                root_env.set_slot_value(self.site, value.clone());
                *self.evidence.borrow_mut() = Some(SlotEvidence {
                    path,
                    root: Some(root),
                    root_path,
                });
                Ok(value)
            }
            // Qualified module resolution carries no generation evidence;
            // every access takes the by-name path (ADR-039 不做跨模块推测缓存).
            SlotTarget::Uncached(value) => Ok(value),
        }
    }
}

pub(crate) fn set_global(
    engine: &dyn EvalEngine,
    name: &str,
    value: Value,
    lexical_env: &Gc<Env>,
) -> Result<(), EvalError> {
    if lexical_env.set_global(name, value.clone()) {
        return Ok(());
    }
    if engine.env().set_global(name, value.clone()) {
        return Ok(());
    }
    // 0.3 L5 (audit semantic fix 1): `set!` on an undefined variable is a
    // typed rejection, not a silent root binding. `def` defines; `set!`
    // mutates — the define-as-set fallback let `(set! fresh 7)` manufacture
    // a binding the rest of the program would then read as pre-existing.
    Err(EvalError::custom(format!(
        "cannot set! undefined variable: {name}"
    )))
}

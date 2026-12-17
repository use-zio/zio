//! The VM: frames, binding cells, the instruction loop, entry points.

use std::collections::VecDeque;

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
use crate::value::{Condition, Function, NativeFn, Value};

use super::*;
use crate::gc::Gc;

#[cfg(target_os = "espidf")]
use portable_atomic::AtomicU64;
#[cfg(not(target_os = "espidf"))]
use std::sync::atomic::AtomicU64;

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

/// ADR-088 §5.1 / ADR-091 §2.3: the invoke-point extent refusal. A
/// continuation whose captured chain holds a `:once` × `:deny` extent
/// whose release token is already consumed — or whose exclusive
/// activation another fiber tries to re-mount — is refused HERE, before
/// the transfer even starts: no unwind runs, no hook fires, the released
/// resource is never touched, and the typed error surfaces as an
/// ordinary catchable error at the invoke site.
fn extent_reentry_check(cont: &Continuation) -> Result<(), EvalError> {
    for frame in &cont.dyn_frames {
        if let DynFrame::Extent {
            payload:
                ExtentPayload::Hooks {
                    policy: Some(policy),
                    ..
                },
            ..
        } = frame
        {
            policy.check_reentry()?;
        }
    }
    Ok(())
}

/// ADR-088 §3: `discard` — a closed handle refuses every further resume.
/// Ordered after the domain refusals and before the &once commit, so a
/// refused invoke consumes nothing (检查失败不消费句柄) and a closed
/// &once handle reports the close, not the consumption.
fn close_gate_check(cont: &Continuation) -> Result<(), EvalError> {
    if let Some(close) = &cont.close_state {
        if close.get().closed {
            crate::mvalues::clear();
            return Err(EvalError::invalid_form(
                "effect-continuation-closed: the handle was discarded",
            ));
        }
    }
    Ok(())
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
            // ADR-088 §5.1: the extent refusal runs with gate 2 — at the
            // front of the invoke dispatch, before the transfer starts.
            extent_reentry_check(cont)?;
            if cont.delimited && !cont.effect_resumable {
                return Err(EvalError::effect_cannot_resume());
            }
            close_gate_check(cont)?;
            // ADR-088 §1: &once — the LAST gate, so every earlier refusal
            // consumes nothing; only a fully passed gate commits.
            cont.once_gate_check()?;
            // ADR-088 §3: a delimited slice delivers zero (→ nil), one,
            // or many values — `(resume)` delivers nil, `(resume x y …)`
            // the full argument sequence (primary + register, ADR-066/073).
            // `(k v)` through a native/HOF callback is still a control
            // transfer: the unwind runs abandoned cleanups and the owning
            // loop resumes (WP-06). ADR-073: extra values ride the same
            // channel as exec_call — primary + register state.
            let mut resumed = (**cont).clone();
            // ADR-088 §4.1: this face keeps the whole-chain fallback —
            // the compiled call and call/apply faces stamp the resume
            // base, and doing it here changed the consult handler's
            // reinstated chain (the root clause's transfer escaped the
            // installer loop).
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
    State {
        identity: u64,
        slot: u32,
        origin: Gc<RefCell<BindingCell>>,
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

unsafe impl crate::gc::Trace for BindingCell {
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        match self {
            BindingCell::Bound(value) => value.trace(visit),
            BindingCell::State { origin, .. } => origin.trace(visit),
            BindingCell::Unbound { .. } => {}
        }
    }
}

impl BindingCell {
    fn read(&self, engine: &dyn EvalEngine) -> Result<Value, EvalError> {
        match self {
            Self::Bound(value) => Ok(value.clone()),
            Self::State { .. } => Err(EvalError::custom(
                "state descriptor read outside a state-slot reference",
            )),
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
            Self::State { .. } => Err(EvalError::custom(
                "state descriptor assigned outside a state-slot reference",
            )),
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
    #[inline(always)]
    fn read(&self, engine: &dyn EvalEngine) -> Result<Value, EvalError> {
        if let Self::Inline(BindingCell::Bound(value)) = self {
            return Ok(value.clone());
        }
        self.read_slow(engine)
    }

    #[cold]
    #[inline(never)]
    fn read_slow(&self, engine: &dyn EvalEngine) -> Result<Value, EvalError> {
        match self {
            Self::Inline(binding) => binding.read(engine),
            Self::Shared(cell) => cell.borrow().read(engine),
        }
    }

    #[inline(always)]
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
    bind_locals_iter(record, &captures, args.into_iter(), arg_count, locals)
}

/// P-3 (PF-3): bind straight from an argument iterator — the compiled
/// call path feeds `stack.drain(start..)` and skips the intermediate
/// `Vec` the collected variant above builds for the slow paths. Arity is
/// checked from `arg_count` (the drained length), so the error surface —
/// message, category, and the already-truncated stack it unwinds from —
/// is identical to the collected variant.
#[inline]
pub(crate) fn bind_locals_iter<I: Iterator<Item = Value>>(
    record: &FunctionRecord,
    captures: &Vector<Gc<RefCell<BindingCell>>>,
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
    if locals.capacity() < size {
        locals.reserve(size);
    }
    if !captures.is_empty() {
        locals.extend(captures.iter().cloned().map(LocalSlot::Shared));
    }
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
    /// `None` when this caller frame belongs to the same module as the frame
    /// directly above it (eliminates per-call `Arc::clone` / `Arc::drop`).
    module: Option<Arc<ModuleArtifact>>,
    fn_index: usize,
    locals: Vec<LocalSlot>,
    /// `None` when this caller frame shares the same lexical env as the frame
    /// directly above it (eliminates per-call `Gc<Env>::clone` / `drop`).
    env: Option<Gc<Env>>,
    stack: Vec<Value>,
    error_envs: Vec<Gc<Env>>,
    source_id: Option<crate::span::SourceId>,
    pc: usize,
    call_pc: usize,
    /// ADR-088 §2 (abortive clause delivery): the token of the parked
    /// handle exit this frame must deliver its value into when the
    /// CLAUSE it called RETURNS without resuming. `Some` only for a
    /// clause invoked from a CALL face (no `[:deliver-pending]` follows a
    /// call, so the clause's decline has no delivery site of its own);
    /// `None` everywhere else. A token, not the continuation: the
    /// parked entry stays the single owner of the exit.
    decline_token: Option<u64>,
    /// Depth charge held for as long as this frame is on the VM frame
    /// stack; dropping the frame releases it. The AST evaluator arms the
    /// same guard per application, so a ceiling means the same thing on
    /// both execution faces (bounded_execution contract).
    _depth: crate::observer::DepthGuard<'a>,
}


mod calls;
mod dispatch;
mod dyn_frame;
mod dynamic;
mod ops;
mod perform;
mod slots;
mod unwind;

pub use dyn_frame::{
    Continuation, PausedRunState, ResumeDelivery, effect_pending_peak, effect_pending_probe_reset,
};
pub use ops::FUEL_BLOCK;
pub(crate) use dispatch::{resume_snapshot_raising, run_loop, unwind_snapshot};
pub(crate) use dyn_frame::{
    DynFrame, ExtentPayload, ExtentPolicy, ExtentRelease, SliceCloseState,
    VmDynamicState, current_layer_frames, discard_ownership_check, handles_effect_current,
    install_fiber_layer_base, outermost_method_pin, resolve_perform_op, run_loop_depth,
};
pub(crate) use dynamic::fill_state_locals;
pub(crate) use slots::{
    attach_instruction_span, discard_owned_extents, handle_metadata, install_macro_function,
    install_method, install_module, lookup_global, make_function_value,
    metadata_forms, pop_stack, set_global, span_at,
};
pub(crate) use unwind::{resume_snapshot_with, run_loop_resumed};

use calls::*;
use dispatch::*;
use dyn_frame::*;
use dynamic::*;
use ops::*;
use perform::*;
use slots::*;
use unwind::*;

/// ADR-088 §5.1: the bookkeeping of one error-unwind episode. It rides
/// on the run state while an exit hook runs as a frame, so the interrupted
/// walk resumes with ONE origin, ONE `EventKind::Error` report, the
/// popped-wind record the transfer acceptance reads, and the lazily
/// materialized class projection.
#[derive(Default)]
pub(super) struct Episode {
    pub(super) origin: Option<EvalError>,
    pub(super) reported: bool,
    pub(super) winds_popped: Vec<u64>,
    pub(super) class_condition: Option<Option<Value>>,
}

/// ADR-088 §5.1: one extent exit hook running as an ORDINARY frame on
/// this loop's chain. The nested `call_value` route gave the hook a fresh
/// chain, so a `perform` inside it could not reach the enclosing prompt's
/// handle exit (ADR-043 S1); the same-frame dispatch keeps the caller's
/// frame chain live.
pub(super) struct HookFrame {
    /// `state.calls.len()` at dispatch — the hook's caller depth. The
    /// hook's completion is the return that lands back on it.
    pub(super) caller_depth: usize,
    /// The caller's multiple-values register, restored when the hook
    /// returns (ADR-050 §3: the body's delivery survives the cleanup).
    pub(super) values: Option<Arc<Vector<Value>>>,
    /// `Some` when the hook interrupted an error unwind: the walk
    /// resumes from this state when the hook returns.
    pub(super) unwind: Option<HookUnwind>,
    /// The dynamic chain length at dispatch. A nested activation the hook
    /// invoked (the root-consult installer, a generic function's method
    /// body) can leave frames on the SHARED chain when it returns; they
    /// belong to activations that are gone, so the hook's completion drops
    /// them back to the chain the walk continues from.
    pub(super) chain_len: usize,
    /// The highest extent id minted when the hook was staged. A resumed
    /// activation's captured extents carry LOWER ids and their absolute
    /// owner coordinates can collide with the hook's depth, so only a
    /// higher id can be the hook's own unclosed scope.
    pub(super) staged_wind: u64,
    /// The run-wide marker a perform consults in a nested loop
    /// (`dispatch_perform`); dropped with the frame.
    _hook: ExitHookGuard,
}

/// ADR-088 §5.1: the suspended error unwind a hook interrupted.
pub(super) struct HookUnwind {
    pub(super) error: EvalError,
    pub(super) episode: Episode,
    /// The walk's fault pc, restored so the resumed episode stamps the
    /// call site it was stamping when the hook was staged.
    pub(super) error_pc: usize,
}

/// ADR-088 §5.1: an exit hook prepared for the loop head to enter as an
/// ordinary compiled call (`Outcome::Call` in every respect).
pub(super) struct PendingHook<'a> {
    pub(super) module: Arc<ModuleArtifact>,
    pub(super) fn_index: usize,
    pub(super) locals: Vec<LocalSlot>,
    pub(super) env: Gc<Env>,
    pub(super) source_id: Option<crate::span::SourceId>,
    pub(super) depth: crate::observer::DepthGuard<'a>,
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
    },
    /// Legacy catch hit: truncate the operand stack to the install
    /// boundary, restore the lexical error env, bind `*error*`/the clause
    /// name, and resume at the clause target.
    Catch {
        target: usize,
        binding: Option<String>,
        instance: Option<Value>,
        stack_len: usize,
        env: Gc<Env>,
        error_depth: usize,
    },
}

/// What one dispatched instruction did (AR-09). The dispatch closure must
/// never write `module` — the cached fetch record (`fn_record`) borrows it
/// for the whole closure body — so a compiled call carries its frame
/// switch out and the loop applies it: the caller frame is pushed with the
/// old `module` MOVED in (`mem::replace`, no per-call Arc clone), and the
/// current frame enters the callee.
pub(super) enum Outcome<'a> {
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
        /// `None` when callee is in the same module as caller (zero Arc clone).
        module: Option<Arc<ModuleArtifact>>,
        fn_index: usize,
        locals: Vec<LocalSlot>,
        /// `None` when callee shares the same lexical env as caller (zero Gc clone).
        env: Option<Gc<Env>>,
        source_id: Option<crate::span::SourceId>,
        depth: crate::observer::DepthGuard<'a>,
        /// ADR-088 §2 (abortive clause delivery): the token of the parked
        /// handle exit the callee's RETURN must deliver its value into,
        /// when the callee is a clause invoked from a CALL face. `None`
        /// for every other call. The caller frame carries it, so the
        /// clause's decline reaches the prompt's exit instead of flowing
        /// out as an ordinary call result.
        decline_token: Option<u64>,
    },
    /// A tail compiled call: the closure already rebound locals and
    /// cleared stack/error-envs; only the module switch remains.
    Tail { module: Option<Arc<ModuleArtifact>> },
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
    pub(super) module: Arc<ModuleArtifact>,
    pub(super) fn_index: usize,
    pub(super) locals: Vec<LocalSlot>,
    pub(super) env: Gc<Env>,
    pub(super) stack: Vec<Value>,
    pub(super) error_envs: Vec<Gc<Env>>,
    pub(super) source_id: Option<crate::span::SourceId>,
    pub(super) pc: usize,
    /// The pc of the instruction being executed: written before the
    /// dispatch tick, read by the pause capture, the compiled-call report,
    /// and the pushed caller frame's `call_pc`. Never written elsewhere.
    pub(super) fault_pc: usize,
    pub(super) calls: Vec<CallFrame<'a>>,
    /// The dynamic chain of this run (condition contract §3–§5): shared
    /// across nested `run_loop` invocations of the same executor, so
    /// dynamic extent survives calls into compiled functions and native
    /// HOF callbacks.
    pub(super) dyn_frames: Rc<VmDynamicState>,
    /// Dynamic-chain length at loop entry: error unwinding consumes only
    /// frames at or above this boundary, so a nested `call_value` loop
    /// never pops frames owned by an outer loop.
    pub(super) dyn_base: usize,
    /// Depth charge for the resumed frame after a continuation invoke; the
    /// restored chain frames each carry their own charge again.
    pub(super) resume_depth: Vec<crate::observer::DepthGuard<'a>>,
    /// ADR-043 S1: parked resume targets (LIFO). `Perform` pushes the
    /// handle-exit continuation before invoking a clause; every slice
    /// completion (`DeliverPending`) pops one and transfers the body
    /// value into it. Survives continuation reinstatements — it lives on
    /// the run state, never inside a captured frame. S1 boundary: a host
    /// pause inside an active clause drops these (typed refusal on the
    /// next `DeliverPending`); Scope/pause alignment is S3 work.
    /// ADR-088 §4.1 pending ownership: each entry carries the activation
    /// of the prompt it belongs to — an exit its parking prompt, a
    /// caller rest the resumed slice's boundary prompt — so a delivery
    /// site consumes only its OWN pending (`None` = a whole-continuation
    /// caller rest, consumable anywhere). Without the tag a nested
    /// install's body-end site — a NORMAL completion, not a slice
    /// landing — stole the outer prompt's parked exit and the resuming
    /// clause never received the body value.
    pending_resumes: Vec<PendingDelivery>,
    /// ADR-088 §1.1 (P3): the staged prompt state view for the adapter
    /// invocation — `RunEffectHandlerReturn` stages the matched prompt's
    /// state view TOGETHER WITH the staging site's owner identity (module
    /// address, fn_index) and the expected adapter entry depth; the
    /// IMMEDIATELY following `[:call]`'s frame bind consumes it exactly
    /// once, and only when the caller frame and depth match — a
    /// dispatch/resume/cancel in between cannot hand the view to another
    /// `state_locals` function (fail-closed typed refusal instead). The
    /// compiler contract guarantees nothing dispatches between the two
    /// instructions, and a pause freezes the field with the same
    /// instruction re-executing on resume.
    pub(super) pending_state_fill: Option<PendingStateFill>,
    /// ADR-088 §3 throw-to: a staged delivery verdict from the transfer
    /// acceptance — the loop head turns it into this iteration's result:
    /// a `PerformRequest` runs the ONE class dispatch over the restored
    /// chain through `dispatch_perform` (its Outcome consumed by the
    /// EXISTING arm below), any other error rides the restored chain's
    /// existing unwind (cleanups, catch tables, outward escape). The
    /// classification itself is `do_error_fn`'s, shared verbatim.
    pub(super) pending_raise: Option<EvalError>,
    /// FIX-LIB-2 boundary stamp: the call-site span of the most recent
    /// SOURCE-FUL frame that entered the current stdlib region, through a
    /// tail call OR a plain call. Stamped exactly at that boundary (a
    /// call whose callee module has no user source) and cleared on every
    /// entry into a user module; inside stdlib the chain's origin rides
    /// through untouched (`stamp_tail_origin`). A tail rebind replaces
    /// the current frame in place, so without the boundary stamp a user
    /// callback that tail-calls a compiled stdlib function leaves no
    /// frame for the unwind walk to stamp (`stdlib_span_contract`) — the
    /// origin keeps the user call site attributable. The old
    /// rebind-time stamping ran a SourceMap lookup plus a span resolution
    /// on EVERY tail call and let a stale user-A origin survive
    /// user-B→stdlib plain entries; boundary stamping costs the hot
    /// user→user tail two `is_stdlib` set reads and no span work
    /// (PerfReview fixes 1+2). Plain span data — no GC edge.
    pub(super) tail_origin: Option<crate::span::Span>,
    /// ADR-088 §5.1: the exit hooks running as ordinary frames, LIFO
    /// with this loop's call chain (`HookFrame::caller_depth`).
    pub(super) hooks: Vec<HookFrame>,
    /// ADR-088 §5.1: the exit hook staged for the loop head — the error
    /// walk cannot enter a frame itself.
    pub(super) pending_hook: Option<PendingHook<'a>>,
    /// ADR-088 §5.1: the unwind a completed hook hands back to the error
    /// walk's next iteration.
    pub(super) resume_unwind: Option<HookUnwind>,
    /// Reusable frame buffers for zero-allocation compiled Call/Return.
    pub(super) locals_pool: Vec<Vec<LocalSlot>>,
    pub(super) stack_pool: Vec<Vec<Value>>,
}

impl<'a> RunState<'a> {
    #[inline]
    pub(super) fn frame_module(&self, idx: usize) -> &Arc<ModuleArtifact> {
        for f in &self.calls[idx..] {
            if let Some(m) = &f.module {
                return m;
            }
        }
        &self.module
    }

    #[inline]
    pub(super) fn frame_env(&self, idx: usize) -> &Gc<Env> {
        for f in &self.calls[idx..] {
            if let Some(e) = &f.env {
                return e;
            }
        }
        &self.env
    }

    fn capture_frame(&self, idx: usize) -> CapturedFrame {
        let frame = &self.calls[idx];
        CapturedFrame {
            module: self.frame_module(idx).clone(),
            fn_index: frame.fn_index,
            locals: frame.locals.clone(),
            env: self.frame_env(idx).clone(),
            stack: frame.stack.clone(),
            error_envs: frame.error_envs.clone(),
            source_id: frame.source_id,
            pc: frame.pc,
            call_pc: frame.call_pc,
            decline_token: frame.decline_token,
        }
    }

    fn capture_frames(&self, range: std::ops::Range<usize>) -> Vec<CapturedFrame> {
        let mut out = Vec::with_capacity(range.len());
        for idx in range {
            out.push(self.capture_frame(idx));
        }
        out
    }
}

pub(super) const FRAME_BUFFER_POOL_CAP: usize = 64;

/// ADR-088 §1.1: one staged adapter state view (see
/// [`RunState::pending_state_fill`]). `owner_module` is the staging
/// frame's module address (identity, not a GC edge — the frame is live
/// for the whole stage/consume window).
pub(crate) struct PendingStateFill {
    pub(super) owner_module: usize,
    pub(super) owner_fn_index: usize,
    /// The depth AT STAGING (the consumer binds before the frame is
    /// pushed, so no +1 here).
    pub(super) owner_calls_len: usize,
    /// The instruction pc of the adapter's `[:call 1]` — the Run's
    /// post-fetch `state.pc`. The consumer compares `state.fault_pc`.
    pub(super) expected_call_pc: usize,
    pub(super) state_identity: u64,
    pub(super) states: Vec<Gc<RefCell<BindingCell>>>,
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
/// A tail call replaces the activation in place. A dynamic boundary the
/// activation owns — a catch table, an extent, a restart case or an
/// effect handler — could not survive that replacement (a catch table's
/// `stack_len` names the REPLACED frame's stack), so a tail call with
/// such a boundary live executes as an ORDINARY call instead (ADR-088
/// §4.1 downgrade policy): the frame stays live, the boundary keeps its
/// owner, and the delivered value is identical. Balanced bytecode pairs
/// `unhandler`/`end-dynamic-wind` before any tail position, so this only
/// gates unbalanced hand-written bytecode and tail calls into compiled
/// stdlib helpers from inside an open boundary — the old per-activation
/// handler stack silently dropped the table here. Grafted frames keep
/// their CALLER's owner depths (they were not opened in this
/// activation), so they never gate; the pairing test reads the
/// innermost NON-grafted frame and the removal discipline is the
/// unwind's business.
#[inline]
pub(super) fn tail_discards_dynamic_scope(state: &RunState<'_>) -> bool {
    let frames = state.dyn_frames.frames.borrow();
    frames.len() > state.dyn_base
        && frames[state.dyn_base..]
            .iter()
            .rev()
            .find(|frame| !frame_is_grafted(frame))
            .is_some_and(|frame| frame.owner_depth() == state.calls.len())
}


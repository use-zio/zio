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
    bind_locals_iter(record, &captures, args.into_iter(), arg_count, locals)
}

/// P-3 (PF-3): bind straight from an argument iterator — the compiled
/// call path feeds `stack.drain(start..)` and skips the intermediate
/// `Vec` the collected variant above builds for the slow paths. Arity is
/// checked from `arg_count` (the drained length), so the error surface —
/// message, category, and the already-truncated stack it unwinds from —
/// is identical to the collected variant.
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
    module: Arc<ModuleArtifact>,
    fn_index: usize,
    locals: Vec<LocalSlot>,
    env: Gc<Env>,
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
    },
    /// Legacy try/catch table (`handler` install, ADR-087 决定 2): the SAME
    /// dynamic chain every other boundary walks — the parallel per-activation
    /// handler stack and its `dyn_boundary` interleaving are gone. `owner`
    /// is the installing call depth; `stack_len`/`env`/`error_depth` are the
    /// owner activation's install-time coordinates the catch transfer rolls
    /// back to; `classes` are the popped class selector values the k-th
    /// `CatchSelector::Class` entry matches against. Dispatch matches in
    /// written order; an unmatched error pops the table like any other
    /// boundary.
    Catch {
        table: Vec<(CatchSelector, usize, Option<String>)>,
        classes: Vec<Value>,
        stack_len: usize,
        env: Gc<Env>,
        error_depth: usize,
        owner: usize,
    },
    /// ONE dynamic extent (ADR-063, ADR-088 §5.1): the single lifecycle
    /// every cleanup-bearing dynamic frame shares — opened by
    /// `unwind-protect`, legacy `dynamic-wind`, or `%with-extent`; walked
    /// by error unwinding, continuation re-entry, and `discard` through
    /// the SAME one-variant match; closed by the pairing `End*`
    /// instruction. `id` identifies this activation (escape unwinding
    /// compares it against captured chains); `owner` is the capturing
    /// call depth. WHAT a discharge runs is the payload; WHEN it may run
    /// (once per activation, marked before any hook enters) is the
    /// lifecycle's discharge discipline, shared by both payloads.
    Extent {
        id: u64,
        owner: usize,
        payload: ExtentPayload,
    },
    /// `(handle body clause...)` — effect handler scope (ADR-043 S1).
    /// Clauses map op symbol → clause closure (the closure receives the
    /// pattern arguments plus the resume continuation). `owner` is the
    /// capturing call depth: the delimited continuation captured at
    /// `Perform` ends at this boundary. The exit continuation captures
    /// the state restored when the handler returns.
    EffectHandler {
        /// op → clause closure, plus the ADR-088 §1 `&once` flag: a
        /// once clause's slice continuation carries a shared consumption
        /// gate (first successful resume wins, later ones refuse).
        clauses: Vec<(Value, Value, bool)>,
        /// False while this handler's own clause is running. A clause is
        /// dynamically outside the handler it handles, while its saved
        /// continuation retains the active handler snapshot.
        active: bool,
        /// Optional normal-completion transform from a labeled `:return`.
        return_clause: Option<Value>,
        /// Optional `&else` fallback clause closure (ADR-088 §1):
        /// dispatch consults it only when no exact op clause in THIS
        /// handler matches, before looking at outer handlers — so an
        /// inner `&else` outranks any outer exact hit.
        else_clause: Option<Value>,
        /// ADR-088 §1 `&shallow`: a one-shot interceptor. After any hit
        /// (op clause or &else) this prompt's dispatch eligibility is
        /// unloaded — clauses and &else cleared — and `&result` is
        /// skipped for every later completion (`shallow_hit`), both
        /// live and in the slice's dyn snapshot (不随恢复续体残留).
        shallow: bool,
        shallow_hit: bool,
        /// ADR-088 §4.1 relative-Prompt slice: whether this frame was
        /// grafted onto the resume call point's evidence root by a
        /// slice re-entry (the boundary re-mount). `false` for a frame
        /// that was never re-entered.
        grafted: bool,
        /// ADR-091 §3.1: this prompt is the root IO consult's install —
        /// opened by the `(handler …)` installer the consult invoked, whose
        /// body is the synthetic re-perform thunk (no body frame ever
        /// exists at `body_depth`). Set ONLY when the trusted internal
        /// request carries `root_consult` (the unique synthetic thunk);
        /// ordinary `PerformRequest`s never touch it. It rides every
        /// clone (live frame, slice snapshot, boundary re-mount) and
        /// licenses: no handle exit (the decline is a fall-through, the
        /// resume is the slice), and the no-clause re-offer refusal.
        is_root_io_consult: bool,
        /// Whether the `&result` adapter is armed for the completion
        /// that is running. `RunEffectHandlerReturn` disarms it for the
        /// adapter call and `EndEffectHandlerReturn` re-arms it, so the
        /// adapter runs exactly once per completion.
        result_armed: bool,
        /// ADR-088 §1.1 Prompt activation identity: unique per install,
        /// stable across snapshots and re-entries. A relative slice's
        /// resume uses it to find THIS Prompt's boundary inside the
        /// resume call point's live evidence root.
        activation: u64,
        /// ADR-088 §1.1: the STATE identity of this frame's state view —
        /// fresh per install AND per branch fork (deliberately distinct
        /// from `activation`, which stays stable across snapshots and
        /// re-entries for the relative-slice matching). State descriptors
        /// resolve frames by THIS identity; a reinstall of the same
        /// handler value mints a new one and can never hijack an older
        /// closure's lexical binding.
        state_identity: u64,
        /// The activation's state cells, slot-indexed. Empty when the
        /// handler declares no `&state` — the zero-state path allocates
        /// nothing.
        states: Vec<Gc<RefCell<BindingCell>>>,
        /// The branch's derived mapping: (SOURCE identity, slot) → this
        /// branch's cell. A fork of a fork folds every EFFECTIVE
        /// ancestor's keys onto its own new cells (old closures survive at
        /// least three derivation levels); sibling keys never enter. Empty
        /// on a fresh install.
        derived: Vec<((u64, u32), Gc<RefCell<BindingCell>>)>,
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
    /// ADR-089 决定 2: one compiled `(with-layers …)` / `(without-layers …)`
    /// increment. The frame CARRIES the actual `LayerFrame` payload, so a
    /// continuation snapshot keeps its local increments and a re-entry
    /// folds them onto the target chain's current outer layers
    /// (`resume_continuation` pushes captured frames on top); error
    /// unwinding pops them. The active chain is the fold over these
    /// payloads — the only storage, no side stack. No GC edges:
    /// `LayerFrame` holds `u32`s only.
    Layer {
        owner: usize,
        frame: crate::zos::layer::LayerFrame,
    },
    // ADR-068. Captured and unwound together with the dispatched method.
    Method {
        owner: usize,
        fiber: Option<u64>,
        classes: Vec<crate::zos::object::ClassRef>,
    },
}

/// The cleanup payload of one extent — WHAT its discharge runs. The
/// discharge discipline itself (at most once per activation for one-shot
/// payloads, the discharge marked BEFORE any hook enters so a re-entry
/// or a failing hook can never re-run it) is the shared `Extent`
/// lifecycle, not the payload's business.
#[derive(Debug, Clone)]
pub(crate) enum ExtentPayload {
    /// `dynamic-wind` / `%with-extent`: the entry and exit hooks as
    /// evaluated function values (WP-06 slice 2). The legacy
    /// `dynamic-wind` cell is `policy: None` (equivalently `:each-exit` ×
    /// `:allow`): `after` re-runs on EVERY abandoned exit and `before`
    /// replays on re-entry, so its discharge is repeatable. A
    /// `%with-extent` policy carries its own `Rc` release token — every
    /// copy of the activation (live frame, captured snapshot, frozen
    /// fiber) shares ONE discharge state, and `nil` hooks are absent.
    Hooks {
        before: Value,
        after: Value,
        policy: Option<ExtentPolicy>,
    },
    /// `(unwind-protect ...)`: aggregate zero-arg cleanup function
    /// records — ALL of them run, the FIRST failure kept, the rest never
    /// skipped. One-shot per activation under the SAME release-token
    /// contract a policy extent uses: the shared `Rc<ExtentRelease>`
    /// rides every copy of the activation, so there is no second
    /// lifecycle side table and no historic-ID growth — the record dies
    /// with the last copy.
    Cleanups {
        cleanup_fns: Vec<usize>,
        release: Rc<ExtentRelease>,
    },
}
/// ADR-088 §1.1: the Prompt activation identity source. Each
/// `[:effect-handler]` install mints a fresh id; the id is stable in
/// every clone (live frame, captured slice, boundary re-mount), so a
/// relative slice's resume can locate its own Prompt inside the resume
/// call point's current evidence root.
static PROMPT_ACTIVATION: AtomicU64 = AtomicU64::new(1);

fn next_prompt_activation() -> u64 {
    PROMPT_ACTIVATION.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

fn frame_activation(frame: &DynFrame) -> Option<u64> {
    match frame {
        DynFrame::EffectHandler { activation, .. } => Some(*activation),
        _ => None,
    }
}

/// ADR-088 §4.1: whether this frame was carried across a resume boundary
/// by a relative-slice composition. Grafted frames keep their CALLER's
/// owner coordinates, so owner-depth pairings in the resumed activation
/// (the tail-call gate, unwind pops) must treat them as caller-owned.
fn frame_is_grafted(frame: &DynFrame) -> bool {
    matches!(frame, DynFrame::EffectHandler { grafted: true, .. })
}
/// The exact bytecode site whose `[:deliver-pending]` consumes a parked
/// handle exit. A `Perform` records the pc of the instruction that
/// follows it (the site 1 delivery site) together with its module and
/// function identity. Matching this — not a depth-derived "site prompt"
/// — is what makes site 1 consume the exit parked by THAT dispatch even
/// when an inner prompt shadows the selected outer one, and makes a
/// repeated perform that parked no new exit consume nothing.
#[derive(Clone, Copy, PartialEq, Eq)]
struct DeliverySite {
    module: usize,
    fn_index: usize,
    pc: usize,
}

/// A parked resume target with its owning prompt's activation (see
/// `RunState::pending_resumes`): the tag routes each delivery to the
/// prompt it belongs to instead of whichever LIFO top comes first.
struct PendingDelivery {
    /// `None` only for an ADR-088 §5.1 DEFERRED exit: a perform inside an
    /// exit hook whose callee runs in a nested loop (a generic function's
    /// method body, a host callback) cannot capture the holder frame. The
    /// resume path needs no exit, so the dispatch parks; a decline or the
    /// body-end delivery into a `None` reports the typed ADR-043 S1
    /// boundary instead of transferring.
    continuation: Option<Continuation>,
    /// The owning prompt's activation (`None` = a whole-continuation
    /// caller rest, consumable anywhere).
    prompt: Option<u64>,
    /// `Some` only for a handle exit parked at an instruction-face
    /// `Perform`: the exact site 1 that consumes it. `None` for a caller
    /// rest parked at a resume acceptance (a site 2 delivery) and for a
    /// handle exit parked from a call face, which has no site 1.
    site: Option<DeliverySite>,
    /// ADR-088 §2 (abortive clause delivery): the identity of THIS
    /// parked exit. A clause invoked from a CALL face has no delivery
    /// site of its own — its decline (a Return without a resume) is
    /// directed here by the token the caller frame carries, so the
    /// clause's value completes the prompt instead of flowing out as an
    /// ordinary call result.
    decline_token: Option<u64>,
    /// ADR-088 §4.1: a GRAPTED prompt's exit answers only its clause's
    /// Return (site 1 or the token) — never a body-end delivery. The
    /// resumed body's normal completion belongs to the resume caller
    /// rest parked above it, which runs the prompt's `&result` adapter.
    exit_only: bool,
}

/// Whether a pending target belongs to the delivery site currently
/// executing (ADR-088 §4.1). Untagged whole-continuation pendings keep
/// the legacy consumable-anywhere behavior. A tagged one is owned only
/// when the innermost prompt whose body extent covers this depth — the
/// same predicate `Run`/`EndEffectHandler` use — carries its exact
/// activation. Scanning deeper for a matching tag would let a foreign
/// body-end site steal an outer prompt's exit through an inner one.
fn pending_owned_by_prompt(state: &RunState<'_>, pending: &PendingDelivery) -> bool {
    let Some(activation) = pending.prompt else {
        return true;
    };
    let frames = state.dyn_frames.frames.borrow();
    frames
        .iter()
        .rposition(|frame| {
            matches!(frame, DynFrame::EffectHandler {
                body_depth, ..
            } if *body_depth <= state.calls.len())
        })
        .is_some_and(|pos| {
            matches!(
                &frames[pos],
                DynFrame::EffectHandler {
                    activation: site_activation,
                    ..
                } if *site_activation == activation
            )
        })
}

/// ADR-088 §4.1: the handle exit of a GRAFTED prompt. Its holder frame
/// lives in the resume caller's chain, which only the caller rest parked
/// at that resume still carries: the frame at the prompt's owner depth
/// (`body_depth - 1`) sits suspended at the `[:end-effect-handler]` that
/// closes this prompt. Truncating the rest there yields the same exit
/// shape a non-grafted prompt captures from `state.calls`; the frames
/// above the holder (the invoking clause's own body) ride the rest and
/// are abandoned with it.
fn grafted_exit(
    state: &RunState<'_>,
    handler_idx: usize,
    body_depth: usize,
) -> Option<Continuation> {
    let holder = body_depth.checked_sub(1)?;
    let rest = state
        .pending_resumes
        .iter()
        .rev()
        .filter(|pending| pending.site.is_none() && pending.decline_token.is_none())
        .filter_map(|pending| pending.continuation.as_ref())
        .find(|continuation| continuation.frames.len() > holder)?
        .clone();
    let dyn_frames = state
        .dyn_frames
        .frames
        .borrow()
        .iter()
        .take(handler_idx + 1)
        .cloned()
        .collect();
    Some(Continuation {
        run_token: state.dyn_frames.run_token.get(),
        once_gate: None,
        fiber: crate::vm::scheduler::current_fiber(),
        frames: rest.frames[..holder].to_vec(),
        current: rest.frames[holder].clone(),
        dyn_frames,
        delimited: false,
        effect_resumable: true,
        values: None,
        boundary: None,
        boundary_frame: None,
        resume_dyn_base: None,
        delivery: None,
        close_state: None,
        seed_fork: None,
    })
}

/// ADR-088 §5.1 one-shot discharge token for a logical extent. The
/// discharge right is acquired and marked BEFORE the cleanup enters, so
/// a re-entry or a failing hook can never run it twice; every copy of
/// the activation references the same token.
#[derive(Debug)]
pub(crate) struct ExtentRelease {
    released: Cell<bool>,
    /// The fiber that opened the extent — the recorded true owner. A
    /// cross-fiber re-mount of the exclusive activation is refused at
    /// the invoke point (ADR-088 §5.1 table, the `:once` × `:deny` row).
    owner_fiber: Cell<Option<u64>>,
}

impl ExtentRelease {
    fn new() -> Self {
        ExtentRelease {
            released: Cell::new(false),
            owner_fiber: Cell::new(crate::vm::scheduler::current_fiber()),
        }
    }

    /// The one-shot discharge protocol, shared by a policy extent's
    /// `:once` cleanup and every unwind-protect cleanup branch (normal
    /// close, error unwind, re-entry compensation, discard): claim the
    /// discharge atomically BEFORE any hook enters — `true` = this
    /// caller claimed it and must run the hook, `false` = some earlier
    /// exit already did and the hook must be skipped. A re-entrant hook
    /// can therefore never re-open a claimed cleanup.
    fn consume_once(&self) -> bool {
        !self.released.replace(true)
    }
}

/// The `%with-extent` policy of one extent activation.
#[derive(Debug, Clone)]
pub(crate) struct ExtentPolicy {
    pub cleanup: ExtentCleanup,
    pub reentry: ExtentReentry,
    pub release: Rc<ExtentRelease>,
}

impl ExtentPolicy {
    /// Whether the entry hook replays on a genuine re-entry: only the
    /// `:each-exit` cell re-establishes the resource; the `:once` cells
    /// never re-run `before` (ADR-088 §5.1 table).
    fn replays_entry(&self) -> bool {
        self.cleanup == ExtentCleanup::EachExit
    }

    /// The real-exit protocol: consume the token BEFORE the exit hook.
    /// Returns false when the hook must be skipped because the token was
    /// already discharged (a re-entered `:once` extent).
    fn consume_for_exit(&self) -> bool {
        match self.cleanup {
            ExtentCleanup::EachExit => true,
            ExtentCleanup::Once => self.release.consume_once(),
        }
    }

    /// The re-entry refusal (ADR-088 §5.1, ADR-091 §2.3): a `:deny`
    /// extent whose resource is already released refuses the re-entry,
    /// and so does a cross-fiber re-mount of an exclusive activation
    /// (the recorded owner is another fiber than the resuming one).
    /// Both refusals land at the boundary, before any hook or resource
    /// side effect. Fiber identities are process-wide (the scheduler
    /// mints them from one monotonic counter), so the owner comparison
    /// cannot confuse two schedulers' identically-numbered fibers.
    fn check_reentry(&self) -> Result<(), EvalError> {
        if self.reentry == ExtentReentry::Deny {
            let released = self.release.released.get();
            let foreign = self.release.owner_fiber.get() != crate::vm::scheduler::current_fiber();
            if released || foreign {
                return Err(EvalError::released_resource_reentered());
            }
        }
        Ok(())
    }

    /// Whether an install of THIS policy is legal at all: `:each-exit`
    /// × `:deny` has no coherent contract (each real exit would release
    /// a resource whose re-entry is denied) and is refused before
    /// install.
    fn installable(&self) -> bool {
        !(self.cleanup == ExtentCleanup::EachExit && self.reentry == ExtentReentry::Deny)
    }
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
            // The layer owner is a plain call-stack index — no GC edge.
            DynFrame::Catch { classes, env, .. } => {
                for class in classes {
                    class.trace(visit);
                }
                env.trace(visit);
            }
            DynFrame::Layer { .. } => {}
            DynFrame::Method { classes, .. } => {
                for class in classes {
                    class.trace(visit);
                }
            }
            DynFrame::Extent { payload, .. } => match payload {
                // Cleanup function records are call-stack indices — no
                // GC edge; the release token holds no Values either.
                ExtentPayload::Cleanups { .. } => {}
                ExtentPayload::Hooks { before, after, .. } => {
                    before.trace(visit);
                    after.trace(visit);
                }
            },
            DynFrame::EffectHandler {
                clauses,
                env,
                exit,
                return_clause,
                else_clause,
                states,
                derived,
                ..
            } => {
                for (op, clause, _) in clauses {
                    // P1-8 ②: the clause key is a Value (the effect op);
                    // visiting both halves keeps the trace honest for any
                    // future op representation with GC edges.
                    op.trace(visit);
                    clause.trace(visit);
                }
                if let Some(clause) = return_clause {
                    clause.trace(visit);
                }
                if let Some(clause) = else_clause {
                    clause.trace(visit);
                }
                env.trace(visit);
                for cell in states {
                    cell.trace(visit);
                }
                for (_, cell) in derived {
                    cell.trace(visit);
                }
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
            | Self::Extent { owner, .. }
            | Self::EffectHandler { owner, .. }
            | Self::Catch { owner, .. }
            | Self::Method { owner, .. }
            | Self::Layer { owner, .. } => *owner,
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
/// ADR-088 §3: what a resume delivery carries — mutually exclusive by
/// construction (the request channel mints exactly one). `Thunk` is the
/// `resume-with` zero-arg closure; `Throw` is the unconverted `throw-to`
/// payload the resume point's dispatch owns.
#[derive(Debug, Clone, PartialEq)]
pub enum ResumeDelivery {
    Thunk(Value),
    Throw(Value),
}

unsafe impl crate::gc::Trace for ResumeDelivery {
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        match self {
            Self::Thunk(value) | Self::Throw(value) => value.trace(visit),
        }
    }
}
/// A captured continuation (WP-06, ADR-023): a snapshot of the whole VM
/// frame chain and dynamic extent at the `call-cc` capture point.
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
    /// ADR-088 §1: the `&once` consumption gate. `Some` only on the
    /// delimited slice captured at a perform whose matched clause is a
    /// `(&once …)` clause: every alias of the handle (the clause-local
    /// `resume` slot and any escaped `#'resume`) shares this one
    /// `Rc<Cell<bool>>`, so the first SUCCESSFUL resume start consumes
    /// it and any later invoke is refused
    /// (`effect-continuation-already-resumed`). `None` = ungated.
    once_gate: Option<Rc<std::cell::Cell<bool>>>,
    /// ADR-088 §4.1 relative Prompt slice: `Some` only on the delimited
    /// slice captured at `Perform`. The frame is the matched Prompt's
    /// boundary at capture time (dispatch-active, pre-deactivation), and
    /// the slice's `dyn_frames` carry ONLY the local increment above that
    /// boundary. Resuming grafts the increment onto the resume call
    /// point's current evidence root (the caller-rest base) and re-mounts
    /// this boundary above it — deep prompts keep their `&result`
    /// adapter, shallow ones ride their `shallow_hit` identity. `None` on
    /// every whole-chain capture (call-cc, exits, park/pause slices).
    boundary_frame: Option<DynFrame>,
    /// ADR-088 §4.1: the resume call point's current evidence root — the
    /// caller's live dynamic chain captured at the invoke site. A
    /// relative slice's resume grafts onto this base instead of
    /// replacing the chain, so handlers installed between the perform
    /// and the resume (and Prompt-exterior frames) stay visible.
    /// `None` when the invoke site had no state access (the transfer is
    /// re-raised by a state-holding face) — the resume then falls back
    /// to the whole-chain install.
    resume_dyn_base: Option<Vec<DynFrame>>,
    /// ADR-088 §3: what the reinstated slice delivers at the restored
    /// request frame — `Some(Thunk)` runs the zero-arg closure inside the
    /// restored domain (the perform point becomes the thunk's caller via
    /// a normal VM call in the owning loop; the thunk's value sequence
    /// delivers at the perform point); `Some(Throw)` injects the
    /// unconverted `throw-to` payload owned by the suspended point's
    /// dynamic chain. `None` on every plain resume/invoke.
    delivery: Option<ResumeDelivery>,
    /// ADR-088 §3 `discard`: the shared close state of the slice — all
    /// aliases (the clause slot and any escaped `#'resume`) reference
    /// one `Rc`, so a close is atomic and the gate visible at every
    /// invoke face. `closed` blocks every further resume;
    /// `owned` records that the suspended activation's exit obligations
    /// still belong to the handle — a resume commit transfers them to
    /// the live branch, so a running branch is never taken down.
    close_state: Option<Rc<std::cell::Cell<SliceCloseState>>>,
    /// ADR-088 §1.1: the frozen state seed an extracted `#'resume` handle
    /// carries (EffectStateBindingJoin's `SeedFork`): the compose fork
    /// remounts the matched Prompt's state context from this seed, keyed
    /// on `source_identity`, so every call of the handle forks
    /// independent branch cells. `None` on every non-extracted handle.
    seed_fork: Option<crate::vm::types::SeedFork>,
}

/// ADR-088 §3: the discard state shared by every alias of one delimited
/// effect slice (see [`Continuation::close_state`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct SliceCloseState {
    pub(crate) closed: bool,
    pub(crate) owned: bool,
}

impl SliceCloseState {
    /// The fresh state a perform slice captures with: open, and the
    /// suspended activation's exit obligations still owned by the
    /// handle.
    pub(crate) fn open() -> Self {
        SliceCloseState {
            closed: false,
            owned: true,
        }
    }
}

impl Continuation {
    /// Whether this continuation's captured dynamic chain still holds the
    /// wind extent with `id` — the common-prefix test for transfers (WP-06
    /// slice 2).
    pub(crate) fn has_wind(&self, id: u64) -> bool {
        self.dyn_frames
            .iter()
            .any(|f| {
                matches!(f, DynFrame::Extent { payload: ExtentPayload::Hooks { .. }, id: w, .. } if *w == id)
            })
    }

    /// ADR-043 S1: whether this is a delimited effect slice (true for
    /// captures at `Perform`; whole `call/cc` captures are false). The
    /// `resume` builtin type-checks on this before delivering.
    pub(crate) fn is_delimited(&self) -> bool {
        self.delimited
    }

    /// ADR-092 L0: the multiple-values register state captured with this
    /// continuation. The scheduler's reduction-yield resume restores it,
    /// so an interleaved fiber's delivery cannot leak into the resumed
    /// activation.
    pub(crate) fn captured_values(&self) -> Option<Arc<im::Vector<Value>>> {
        self.values.clone()
    }

    /// ADR-088 §1: the `&once` gate, checked and committed at the
    /// invoke entry — check first, commit only when every earlier gate
    /// passed, so a refused invoke consumes nothing (先过门后提交).
    pub(crate) fn once_gate_check(&self) -> Result<(), EvalError> {
        if let Some(gate) = &self.once_gate {
            if gate.get() {
                crate::mvalues::clear();
                return Err(EvalError::custom(
                    "effect-continuation-already-resumed: the &once handle was already resumed",
                ));
            }
            gate.set(true);
        }
        Ok(())
    }

    /// ADR-088 §3: whether this handle's aliases are closed (`discard`).
    pub(crate) fn is_closed(&self) -> bool {
        self.close_state
            .as_ref()
            .is_some_and(|close| close.get().closed)
    }

    /// ADR-088 §3: atomically mark the handle closed (every alias shares
    /// this one state). Returns whether the still-owned suspended
    /// activation remains to be taken down — a resume commit transferred
    /// the exit obligations to the live branch (`owned = false`), and an
    /// already-closed handle reports false (idempotent close).
    pub(crate) fn close_handle(&self) -> bool {
        let Some(close) = &self.close_state else {
            return false;
        };
        let state = close.get();
        if state.closed {
            return false;
        }
        close.set(SliceCloseState {
            closed: true,
            owned: state.owned,
        });
        state.owned
    }

    /// ADR-088 §5.3: whether the handle still owns actual cleanup
    /// obligations (open, and the suspended activation's exit duties have
    /// not been transferred to a live branch).
    pub(crate) fn has_owned_obligations(&self) -> bool {
        match &self.close_state {
            Some(close) => {
                let s = close.get();
                s.owned && !s.closed
            }
            None => false,
        }
    }
}

/// ADR-088 §5.3: `discard` ownership/host verification — the caller must
/// be the handle's legitimate holder before any alias is closed or any
/// hook runs: the barrier mark is honored (gate 1/2 discipline), the
/// caller is on the capturing run (token equality, the same test the
/// transfer acceptance applies) and on the capturing fiber (gate 3).
pub(crate) fn discard_ownership_check(continuation: &Continuation) -> Result<(), EvalError> {
    barrier_invoke_check(continuation)?;
    // ADR-088 §5.3: the token must MATCH — a host/AST direct call with no
    // current run (live_token None) cannot prove ownership either.
    let live_token = VM_DYN_FRAMES.with(|slot| {
        slot.borrow()
            .as_ref()
            .map(|(_, chain)| chain.run_token.get())
    });
    if live_token != Some(continuation.run_token) {
        return Err(EvalError::EffectContinuationWrongRun {
            detail: "discard: the handle belongs to another run (ADR-088 §5.3 ownership)".into(),
            span: crate::error::SpanContext::DUMMY,
        });
    }
    let here = crate::vm::scheduler::current_fiber();
    if continuation.fiber != here {
        let label = |fiber: Option<u64>| match fiber {
            Some(id) => format!("fiber {id}"),
            None => "the top level".to_string(),
        };
        return Err(EvalError::EffectContinuationWrongFiber {
            captured: label(continuation.fiber),
            invoked: label(here),
            span: crate::error::SpanContext::DUMMY,
        });
    }
    Ok(())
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
    error_envs: Vec<Gc<Env>>,
    source_id: Option<crate::span::SourceId>,
    pc: usize,
    call_pc: usize,
    /// ADR-088 §2 (abortive clause delivery): the token of the parked
    /// handle exit this frame must deliver its value into when the
    /// CLAUSE it called RETURNS without resuming. Carried through the
    /// capture so a RESUME — which captures the clause's caller as the
    /// pending rest — keeps the token: the clause's decline after the
    /// resume still reaches the prompt's exit.
    decline_token: Option<u64>,
}

impl CapturedFrame {
    fn of(frame: &CallFrame<'_>) -> Self {
        CapturedFrame {
            module: frame.module.clone(),
            fn_index: frame.fn_index,
            locals: frame.locals.clone(),
            env: frame.env.clone(),
            stack: frame.stack.clone(),
            error_envs: frame.error_envs.clone(),
            source_id: frame.source_id,
            pc: frame.pc,
            call_pc: frame.call_pc,
            decline_token: frame.decline_token,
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
        }
        self.current.locals.trace(visit);
        self.current.env.trace(visit);
        self.current.stack.trace(visit);
        self.current.error_envs.trace(visit);
        self.delivery.trace(visit);
        if let Some(seed) = &self.seed_fork {
            for (_, cell) in &seed.values {
                cell.trace(visit);
            }
        }
        self.dyn_frames.trace(visit);
    }
}

static RUN_TOKEN: AtomicU64 = AtomicU64::new(1);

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
static WIND_SEQ: AtomicU64 = AtomicU64::new(1);

fn next_wind_id() -> u64 {
    WIND_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// The highest extent id minted so far. A hook records it at staging: an
/// extent with a HIGHER id was opened after the hook started, so it is
/// the hook's own scope (a lower id rides a captured/resumed chain).
fn wind_seq_now() -> u64 {
    WIND_SEQ.load(std::sync::atomic::Ordering::Relaxed)
}

// Nesting depth of run_loops on this thread. A pause capture (WP-06
// slice 3) is only valid in the outermost loop: an inner loop's frames
// are part of a native callback whose caller state lives in Rust stack
// frames no snapshot can reach. Depth 1 = the loop whose `calls` vec is
// the whole VM-visible chain.
thread_local! {
    static RUN_LOOP_DEPTH: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// The current dispatch-loop nesting depth on this thread (1 = the
/// outermost loop). ADR-092 L0: the scheduler's reduction ledger reads
/// it to confine a reduction yield to the fiber activation's ROOT VM
/// loop — a nested loop's caller state lives in Rust frames no
/// snapshot can reach (the pause capture's WP-06 boundary).
pub(crate) fn run_loop_depth() -> u32 {
    RUN_LOOP_DEPTH.with(|depth| depth.get())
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
    // A condition crossing nested VM calls is dispatched once, not at every
    // caller's unwind boundary. Keep its cell alive while the marker is
    // active so allocator address reuse cannot impersonate the same condition;
    // the outermost run-loop guard clears it before the chain is reused.
    dispatched: RefCell<Option<Gc<crate::value::Condition>>>,
    /// Identity of the run that created this chain. Shared by every nested
    /// loop of the same run; a continuation captured under this token can
    /// only be resumed by the chain-owning loop (WP-06).
    run_token: Cell<u64>,
    /// ADR-088 §5.1: how many exit-hook frames are live anywhere in this
    /// run. The chain is shared across the run's nested loops, so a
    /// `perform` in a hook's callee (a generic function's method body, a
    /// host callback) can tell that an unreachable holder belongs to an
    /// exit hook and park a DEFERRED exit instead of refusing
    /// (`dispatch_perform`).
    exit_hook_depth: Cell<u32>,
}

/// ADR-088 §5.1: one live exit-hook frame's claim on the run's
/// `exit_hook_depth`. Dropping the frame (return, unwind, abandoned
/// chain) releases it, so the marker can never outlive the hook.
struct ExitHookGuard(Rc<VmDynamicState>);

impl VmDynamicState {
    fn exit_hook_enter(self: &Rc<Self>) -> ExitHookGuard {
        self.exit_hook_depth.set(self.exit_hook_depth.get() + 1);
        ExitHookGuard(Rc::clone(self))
    }

    fn exit_hook_active(&self) -> bool {
        self.exit_hook_depth.get() > 0
    }
}

impl Drop for ExitHookGuard {
    fn drop(&mut self) {
        let depth = self.0.exit_hook_depth.get();
        self.0.exit_hook_depth.set(depth.saturating_sub(1));
    }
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

/// One operation selection (ADR-088 §2): the frame that owns the
/// selected clause, the clause closure (or `&else`), the body depth the
/// perform-point capture keys on, whether the selection is the `&else`
/// fallback, and the clause's `&once` gate.
struct EffectSelection {
    handler_idx: usize,
    clause: Value,
    body_depth: usize,
    else_hit: bool,
    once: bool,
}

/// ADR-088 §2: the ONE operation-selection walk for both `perform`
/// dispatch and `handles-effect?`. Innermost prompt first; within one
/// prompt: exact identity (symbol, keyword, or made-label pointer
/// equality), then class clauses in written order (CPL membership of
/// the instance's committed class against each selector class), then
/// this prompt's `&else` — so an inner prompt's `&else` outranks any
/// outer exact hit. The scheduler host fallback (`sleep`/`yield`/`park`)
/// is NOT part of this walk: per ADR §2 the language chain decides
/// first, and the host boundary only answers when no language handler
/// exists; a scheduler registration never satisfies `handles-effect?`
/// by itself.
fn select_effect_handler(frames: &[DynFrame], op: &Value) -> Option<EffectSelection> {
    // Resolved once, at the start of the operation: only a REAL
    // instance op — a class under the kernel Effect root — can enter
    // the class path, and its committed class view is fixed for the
    // whole selection. A `make-effect` lexical label (the kernel tag
    // mark minted by `make-effect`) matches by identity and `&else`
    // only and passes the user payload through, exactly like a keyword
    // or symbol id. The mark is the MINTING flag on the object header,
    // never the class identity: a real `(make-instance Effect)` is a
    // real instance.
    let op_class = if crate::zos::class::is_lexical_effect_tag(op) {
        None
    } else {
        crate::zos::class::effect_instance_class(op)
    };
    frames.iter().enumerate().rev().find_map(|(i, frame)| {
        let DynFrame::EffectHandler {
            clauses,
            else_clause,
            body_depth,
            active,
            ..
        } = frame
        else {
            return None;
        };
        if !*active {
            return None;
        }
        // Exact identity first — independent of instance classification
        // (a keyword, a symbol and a made label are three kinds; an
        // instance clause key matches only that one instance).
        if let Some((_, clause, once)) = clauses.iter().find(|(key, ..)| key == op) {
            return Some(EffectSelection {
                handler_idx: i,
                clause: clause.clone(),
                body_depth: *body_depth,
                else_hit: false,
                once: *once,
            });
        }
        // Instance ops: the first WRITTEN class clause whose selector
        // class the op's class belongs to (CPL membership against
        // committed revisions); C3 never reorders the source clauses.
        if let Some(op_class) = &op_class {
            if let Some((_, clause, once)) = clauses.iter().find(|(key, ..)| {
                crate::zos::class::class_object_ref(key)
                    .is_some_and(|selector| crate::zos::class::is_subclass_of(op_class, &selector))
            }) {
                return Some(EffectSelection {
                    handler_idx: i,
                    clause: clause.clone(),
                    body_depth: *body_depth,
                    else_hit: false,
                    once: *once,
                });
            }
        }
        // Not matched in this prompt: its &else speaks for it before
        // the walk looks outward.
        else_clause.clone().map(|clause| EffectSelection {
            handler_idx: i,
            clause,
            body_depth: *body_depth,
            else_hit: true,
            once: false,
        })
    })
}

/// ADR-091 §3.1: invoke the installed root IO handler — the `(handler …)`
/// installer closure — in-frame with the given arguments (the zero-arg
/// re-perform thunk). The installer's own compiled body opens the real
/// prompt through the normal `[:effect-handler]` protocol, so the consult
/// adds no second install surface and derives nothing from closure
/// internals.
fn invoke_installed_handler<'a>(
    engine: &'a dyn EvalEngine,
    handler: &Value,
    call_args: Vec<Value>,
) -> Result<Outcome<'a>, EvalError> {
    let Value::Function(f) = handler else {
        return Err(EvalError::custom(
            "invalid-input: the root IO handler slot must hold a handler-form value",
        ));
    };
    let Some(closure) = f.compiled.as_ref() else {
        return Err(EvalError::custom(
            "invalid-input: the root IO handler value must be a compiled installer closure",
        ));
    };
    let arg_count = call_args.len();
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
    bind_locals_iter(
        target,
        &closure.captures,
        call_args.into_iter(),
        arg_count,
        &mut next_locals,
    )?;
    let depth_guard = engine.observation().enter_depth().map_err(|()| {
        EvalError::stack_depth_exhausted(
            engine.observation().depth_reached(),
            engine.observation().depth_ceiling(),
        )
    })?;
    Ok(Outcome::Call {
        module: next_module,
        fn_index: closure.fn_index,
        locals: next_locals,
        env: f.env.clone(),
        source_id: next_source,
        depth: depth_guard,
        decline_token: None,
    })
}

/// ADR-088 §2: resolve a `perform` operation head. Symbol and keyword
/// ids carry their payload unchanged; so does a `make-effect` lexical
/// label — an instance OF the kernel `Effect` root itself matches by
/// identity and passes the user payload through. A real instance of a
/// class UNDER the root must be the ONLY argument and is the op
/// itself — the clause receives the instance as its sole argument.
/// A class object may be a clause selector but is never a performable
/// op; everything else is the typed `invalid-effect-id` refusal.
pub(crate) fn resolve_perform_op(
    op: Value,
    args: Vec<Value>,
) -> Result<(Value, Vec<Value>), EvalError> {
    match &op {
        Value::Symbol(_) | Value::Keyword(_) => Ok((op, args)),
        _ if crate::zos::class::effect_instance_class(&op).is_some() => {
            if !crate::zos::class::is_lexical_effect_tag(&op) && !args.is_empty() {
                return Err(EvalError::wrong_arg_count(1, args.len() + 1));
            }
            Ok((op, args))
        }
        _ => Err(EvalError::invalid_form(format!(
            "invalid-effect-id: {} is not an effect operation id (a symbol, a keyword, or an instance of the kernel Effect root)",
            crate::zos::object::value_short(&op)
        ))),
    }
}

/// True only when the active language dynamic chain would dispatch this
/// operation: the same selection walk `perform` runs; scheduler
/// registrations are never consulted.
pub(crate) fn handles_effect_current(op: &Value) -> bool {
    VM_DYN_FRAMES.with(|slot| {
        slot.borrow()
            .as_ref()
            .is_some_and(|(_, state)| select_effect_handler(&state.frames.borrow(), op).is_some())
    })
}

/// An inner call sees the outer call's revision, including after a park.
pub(crate) fn outermost_method_pin(identity: &crate::zos::object::ClassIdentityRef) -> Option<u64> {
    VM_DYN_FRAMES.with(|slot| {
        let slot = slot.borrow();
        let chain = slot.as_ref()?.1.frames.borrow();
        let current = crate::vm::scheduler::current_fiber();
        chain.iter().find_map(|frame| match frame {
            DynFrame::Method { classes, fiber, .. } if *fiber == current => {
                classes.iter().find_map(|class| {
                    let version = class.version.as_ref()?;
                    crate::gc::ptr_eq(&version.identity, identity).then_some(version.number)
                })
            }
            _ => None,
        })
    })
}

/// The layer increments currently live on THIS thread's dynamic chain,
/// outermost first. `None` when no chain is active or no layer increment
/// is open — the layer-free base dispatch path allocates nothing.
///
/// The dyn-frame chain is the ONLY layer storage: `with-layers` pushes a
/// `DynFrame::Layer` carrying its `LayerFrame` payload, so restore,
/// pause, cancel, and error unwinding all move the chain through the one
/// existing mechanism.
pub(crate) fn current_layer_frames() -> Option<Vec<crate::zos::layer::LayerFrame>> {
    VM_DYN_FRAMES.with(|slot| {
        let state = slot.borrow().as_ref()?.1.clone();
        let mut frames = Vec::new();
        for frame in state.frames.borrow().iter() {
            if let DynFrame::Layer { frame, .. } = frame {
                frames.push(frame.clone());
            }
        }
        if frames.is_empty() {
            None
        } else {
            Some(frames)
        }
    })
}

/// ADR-089 决定 2: a spawned fiber's creation-time frozen layer base.
///
/// The install pushes a barrier `MaskAll` frame and then the frozen
/// increments, both BELOW the fiber turn's unwind boundary (`run_loop`
/// takes `dyn_base` after the install): the fiber's dispatches fold the
/// creation-time layers with its own increments on top, while the
/// driver's later activations — everything live on the shared chain
/// below the barrier — stay masked for the fiber's turn and untouched
/// for the driver's. The guard pops exactly what it pushed on every
/// turn exit (completed, parked, preempted, failed alike), so an
/// interleaved fiber never sees another fiber's base.
pub(crate) struct FiberLayerBase {
    pushed: usize,
    created: bool,
}

impl Drop for FiberLayerBase {
    fn drop(&mut self) {
        if self.pushed == 0 && !self.created {
            return;
        }
        VM_DYN_FRAMES.with(|slot| {
            let mut slot = slot.borrow_mut();
            if self.pushed > 0
                && let Some((_, state)) = slot.as_ref()
            {
                let mut chain = state.frames.borrow_mut();
                let len = chain.len();
                chain.truncate(len - self.pushed);
            }
            if self.created {
                // The turn minted this chain only to host the base; the
                // turn is over, so the slot goes back to empty.
                *slot = None;
            }
        });
    }
}

pub(crate) fn install_fiber_layer_base(
    engine: &dyn EvalEngine,
    frames: &[crate::zos::layer::LayerFrame],
) -> FiberLayerBase {
    let tag = engine_identity(engine);
    let mut pushed = 0usize;
    let mut created = false;
    VM_DYN_FRAMES.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.is_none() {
            // No chain on this thread yet: the turn's run_loop would
            // mint one tagged with this engine — mint it here so the
            // base lands on the chain the loop will claim (Shared).
            *slot = Some((tag, Rc::new(VmDynamicState::new_token())));
            created = true;
        }
        let Some((existing_tag, state)) = slot.as_ref() else {
            return;
        };
        if *existing_tag != tag {
            // A foreign executor's chain is live; the turn will run on a
            // fresh chain (Borrowed claim) and never see the base. Skip
            // the install instead of splicing into a foreign chain.
            return;
        }
        let mut chain = state.frames.borrow_mut();
        // The barrier masks the driver's live layers for the fiber's
        // turn; the frozen increments then stack on the cleared base,
        // and the fiber's own activations stack above them. `owner` is
        // deliberately unreachable (`usize::MAX`), so no `LayerEnd` or
        // unwind below the turn boundary can ever pair with these.
        chain.push(DynFrame::Layer {
            owner: usize::MAX,
            frame: crate::zos::layer::LayerFrame::MaskAll,
        });
        for frame in frames {
            chain.push(DynFrame::Layer {
                owner: usize::MAX,
                frame: frame.clone(),
            });
        }
        pushed = frames.len() + 1;
    });
    FiberLayerBase { pushed, created }
}
/// ADR-088 §5.1: the bookkeeping of one error-unwind episode. It rides
/// on the run state while an exit hook runs as a frame, so the interrupted
/// walk resumes with ONE origin, ONE `EventKind::Error` report, the
/// popped-wind record the transfer acceptance reads, and the lazily
/// materialized class projection.
#[derive(Default)]
struct Episode {
    origin: Option<EvalError>,
    reported: bool,
    winds_popped: Vec<u64>,
    class_condition: Option<Option<Value>>,
}

/// ADR-088 §5.1: one extent exit hook running as an ORDINARY frame on
/// this loop's chain. The nested `call_value` route gave the hook a fresh
/// chain, so a `perform` inside it could not reach the enclosing prompt's
/// handle exit (ADR-043 S1); the same-frame dispatch keeps the caller's
/// frame chain live.
struct HookFrame {
    /// `state.calls.len()` at dispatch — the hook's caller depth. The
    /// hook's completion is the return that lands back on it.
    caller_depth: usize,
    /// The caller's multiple-values register, restored when the hook
    /// returns (ADR-050 §3: the body's delivery survives the cleanup).
    values: Option<Arc<Vector<Value>>>,
    /// `Some` when the hook interrupted an error unwind: the walk
    /// resumes from this state when the hook returns.
    unwind: Option<HookUnwind>,
    /// The dynamic chain length at dispatch. A nested activation the hook
    /// invoked (the root-consult installer, a generic function's method
    /// body) can leave frames on the SHARED chain when it returns; they
    /// belong to activations that are gone, so the hook's completion drops
    /// them back to the chain the walk continues from.
    chain_len: usize,
    /// The highest extent id minted when the hook was staged. A resumed
    /// activation's captured extents carry LOWER ids and their absolute
    /// owner coordinates can collide with the hook's depth, so only a
    /// higher id can be the hook's own unclosed scope.
    staged_wind: u64,
    /// The run-wide marker a perform consults in a nested loop
    /// (`dispatch_perform`); dropped with the frame.
    _hook: ExitHookGuard,
}

/// ADR-088 §5.1: the suspended error unwind a hook interrupted.
struct HookUnwind {
    error: EvalError,
    episode: Episode,
    /// The walk's fault pc, restored so the resumed episode stamps the
    /// call site it was stamping when the hook was staged.
    error_pc: usize,
}

/// ADR-088 §5.1: an exit hook prepared for the loop head to enter as an
/// ordinary compiled call (`Outcome::Call` in every respect).
struct PendingHook<'a> {
    module: Arc<ModuleArtifact>,
    fn_index: usize,
    locals: Vec<LocalSlot>,
    env: Gc<Env>,
    source_id: Option<crate::span::SourceId>,
    depth: crate::observer::DepthGuard<'a>,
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
    module: Arc<ModuleArtifact>,
    fn_index: usize,
    locals: Vec<LocalSlot>,
    env: Gc<Env>,
    stack: Vec<Value>,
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
    pending_state_fill: Option<PendingStateFill>,
    /// ADR-088 §3 throw-to: a staged delivery verdict from the transfer
    /// acceptance — the loop head turns it into this iteration's result:
    /// a `PerformRequest` runs the ONE class dispatch over the restored
    /// chain through `dispatch_perform` (its Outcome consumed by the
    /// EXISTING arm below), any other error rides the restored chain's
    /// existing unwind (cleanups, catch tables, outward escape). The
    /// classification itself is `do_error_fn`'s, shared verbatim.
    pending_raise: Option<EvalError>,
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
    tail_origin: Option<crate::span::Span>,
    /// ADR-088 §5.1: the exit hooks running as ordinary frames, LIFO
    /// with this loop's call chain (`HookFrame::caller_depth`).
    hooks: Vec<HookFrame>,
    /// ADR-088 §5.1: the exit hook staged for the loop head — the error
    /// walk cannot enter a frame itself.
    pending_hook: Option<PendingHook<'a>>,
    /// ADR-088 §5.1: the unwind a completed hook hands back to the error
    /// walk's next iteration.
    resume_unwind: Option<HookUnwind>,
    /// Reusable frame buffers for zero-allocation compiled Call/Return.
    locals_pool: Vec<Vec<LocalSlot>>,
    stack_pool: Vec<Vec<Value>>,
}

const FRAME_BUFFER_POOL_CAP: usize = 64;

/// ADR-088 §1.1: one staged adapter state view (see
/// [`RunState::pending_state_fill`]). `owner_module` is the staging
/// frame's module address (identity, not a GC edge — the frame is live
/// for the whole stage/consume window).
pub(crate) struct PendingStateFill {
    owner_module: usize,
    owner_fn_index: usize,
    /// The depth AT STAGING (the consumer binds before the frame is
    /// pushed, so no +1 here).
    owner_calls_len: usize,
    /// The instruction pc of the adapter's `[:call 1]` — the Run's
    /// post-fetch `state.pc`. The consumer compares `state.fault_pc`.
    expected_call_pc: usize,
    state_identity: u64,
    states: Vec<Gc<RefCell<BindingCell>>>,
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
fn tail_discards_dynamic_scope(state: &RunState<'_>) -> bool {
    let frames = state.dyn_frames.frames.borrow();
    frames.len() > state.dyn_base
        && frames[state.dyn_base..]
            .iter()
            .rev()
            .find(|frame| !frame_is_grafted(frame))
            .is_some_and(|frame| frame.owner_depth() == state.calls.len())
}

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
            // ADR-087 §4.3: the value-production seam for constants — a
            // colon-initial keyword constant resolves under the frame's
            // defining module scope (quoted data and composites carry
            // the expansion through the recursion).
            .push(indexed_constant(
                &state.module.constants,
                *i,
                Some(&state.env),
            )?),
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
        // ADR-087 定义处卫生: a marker spelling is never a bindable
        // public name — an extracted expansion fed through user eval
        // must hit the typed capture-conflict refusal, never a silent
        // shadow of a private binding.
        Instruction::Declare(boxed) if crate::hygiene::is_defsite_spelling(&boxed.1) => { let (i, name, fallback) = &**boxed;
            let _ = (i, fallback);
            return Err(crate::hygiene::defsite_capture_conflict(name));
        }
        Instruction::SetGlobal(name) if crate::hygiene::is_defsite_spelling(name) => {
            return Err(crate::hygiene::defsite_capture_conflict(name));
        }
        Instruction::Define(name) if crate::hygiene::is_defsite_spelling(name) => {
            return Err(crate::hygiene::defsite_capture_conflict(name));
        }
        Instruction::DefineFn(name) if crate::hygiene::is_defsite_spelling(name) => {
            return Err(crate::hygiene::defsite_capture_conflict(name));
        }
        Instruction::Declare(boxed) => { let (i, name, fallback) = &**boxed;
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
            state.env.begin_definition((**name).clone(), definition_site)?;
        }
        Instruction::DefineBeginLocal(boxed) => { let (index, name) = &**boxed;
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
        Instruction::DefineIfUnboundBegin(boxed) => { let (name, target) = &**boxed;
            let current = match state.env.get_checked(name)? {
                Some(value) => Some(value),
                None if !state.env.in_module_scope() => engine.env().get_checked(name)?,
                None => None,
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
                state.env.begin_definition(name.clone(), definition_site)?;
            }
        }
        Instruction::Define(name) => {
            let value = state
                .stack
                .last()
                .cloned()
                .ok_or_else(|| EvalError::custom("define on empty stack"))?;
            // R-MOD-13 遮蔽登记: the unified user-definition gate —
            // defparameter/defconstant reach the VM without a
            // define-begin, so the check rides the Define instruction
            // itself, before the install.
            state.env.check_definition_shadow(name)?;
            state.env.set((**name).clone(), value);
            state.env.set_doc(name, None);
        }
        Instruction::DefineFn(name) => {
            let value = state
                .stack
                .last()
                .cloned()
                .ok_or_else(|| EvalError::custom("define-fn on empty stack"))?;
            // R-MOD-13 遮蔽登记: the unified user-definition gate — a
            // module top-level defun over an unshadowed import is
            // refused before the function slot installs.
            state.env.check_definition_shadow(name)?;
            state.env.set_fn((**name).clone(), value);
        }
        Instruction::DefineIfUnbound(name) => {
            let value = pop_stack(&mut state.stack)?;
            if state.env.is_pending_owned(&name) {
                state.env.set((**name).clone(), value.clone());
                state.stack.push(value);
            } else {
                let current = match state.env.get_checked(&name)? {
                    Some(value) => Some(value),
                    None if !state.env.in_module_scope() => engine.env().get_checked(&name)?,
                    None => None,
                };
                match current {
                    Some(existing) => state.stack.push(existing),
                    None => {
                        state.env.set((**name).clone(), value.clone());
                        state.stack.push(value);
                    }
                }
            }
        }
        Instruction::DefineConstant(boxed) => { let (name, doc) = &**boxed;
            // R-EVAL-10: the compiled face's defconstant — an unbound
            // name binds (and only then attaches its doc), a same-value
            // redefinition is idempotent (the current value stays and is
            // pushed — the doc is NOT overwritten), and a different
            // value is the same typed invalid-form rejection as the AST
            // face. The initializer has already evaluated.
            let value = pop_stack(&mut state.stack)?;
            let existing = match state.env.get_checked(name)? {
                Some(value) => Some(value),
                None if !state.env.in_module_scope() => engine.env().get_checked(name)?,
                None => None,
            };
            match existing {
                Some(current) => {
                    if current != value {
                        return Err(EvalError::invalid_form(format!(
                            "defconstant {name} already bound to a different value"
                        )));
                    }
                    state.stack.push(current);
                }
                None => {
                    state.env.set(name.clone(), value.clone());
                    if let Some(index) = doc {
                        let doc = state.module.docs[*index].clone();
                        state.env.set_doc(name, Some(doc));
                    }
                    state.stack.push(value);
                }
            }
        }
        Instruction::DefineConstantLocal(boxed) => { let (slot, name) = &**boxed;
            // R-EVAL-10 in a lexical scope: the slot was reserved with a
            // fallback to the outer binding, so an unbound cell's
            // fallback IS the chain-wide existing value. Equal keeps the
            // current binding (the slot is NOT overwritten, preserving
            // outer identity), different is the typed rejection, unbound
            // binds into the slot.
            let value = pop_stack(&mut state.stack)?;
            let local = state
                .locals
                .get_mut(*slot)
                .ok_or_else(|| EvalError::invalid_form("local definition index out of range"))?;
            let existing = match local {
                LocalSlot::Inline(cell) => constant_existing(cell, name, engine)?,
                LocalSlot::Shared(cell) => constant_existing(&cell.borrow(), name, engine)?,
            };
            match existing {
                Some(current) => {
                    if current != value {
                        return Err(EvalError::invalid_form(format!(
                            "defconstant {name} already bound to a different value"
                        )));
                    }
                    state.stack.push(current);
                }
                None => {
                    match local {
                        LocalSlot::Inline(cell) => *cell = BindingCell::Bound(value.clone()),
                        LocalSlot::Shared(cell) => {
                            *cell.borrow_mut() = BindingCell::Bound(value.clone())
                        }
                    }
                    state.stack.push(value);
                }
            }
        }
        Instruction::HeadNotCallable => {
            // ADR-087 D1: the compound call head is refused at its own
            // position — before the head expression and any argument
            // evaluate — matching the AST and meta faces, including on
            // unreachable branches and inside try.
            return Err(EvalError::invalid_form(crate::eval::COMPOUND_HEAD_MSG));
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
            return Err(EvalError::head_value_hint((**name).clone()));
        }
        Instruction::HeadNotFunctionBinding(boxed) => { let (source, name) = &**boxed;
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
/// ADR-092 L0: freeze the current activation for a soft reduction
/// yield. The capture follows the park capture's ownership discipline
/// exactly: the snapshot owns THIS activation's frames (`calls` bottom
/// up plus the current frame) and only its OWN dynamic frames —
/// everything below `dyn_base` belongs to outer activations (the
/// driving script, the driver's other fibers), so capturing the whole
/// chain would steal a foreign extent into the fiber's snapshot. The
/// current pc is `fault_pc`: the interrupted instruction has not run
/// and re-executes on resume, with the operand stack exactly as the
/// caller left it (no delivered value is pushed) — and the
/// multiple-values register rides the snapshot (ADR-073), restored by
/// the driver on resume.
///
/// HONEST BOUNDARY: this is a FULL COPY of the frame chain, not the
/// ADR-088 Tier 2 zero-copy handoff; the zero-cost transfer is future
/// work and the per-yield cost is two chain copies (freeze + resume).
fn capture_reduction_slice(state: &RunState<'_>) -> Continuation {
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
        once_gate: None,
        fiber: crate::vm::scheduler::current_fiber(),
        frames: state.calls.iter().map(CapturedFrame::of).collect(),
        current: CapturedFrame {
            module: state.module.clone(),
            fn_index: state.fn_index,
            locals: state.locals.clone(),
            env: state.env.clone(),
            stack: state.stack.clone(),
            error_envs: state.error_envs.clone(),
            source_id: state.source_id,
            pc: state.fault_pc,
            call_pc: state.fault_pc,
            decline_token: None,
        },
        dyn_frames: own_frames,
        delimited: true,
        effect_resumable: true,
        values: crate::mvalues::peek(),
        boundary: None,
        boundary_frame: None,
        resume_dyn_base: None,
        delivery: None,
        close_state: None,
        seed_fork: None,
    };
    state
        .dyn_frames
        .frames
        .borrow_mut()
        .truncate(state.dyn_base);
    slice
}

/// How a delivered value lands at the request point (ADR-088 §2): each
/// call face owns its stack convention, so the shared dispatch takes the
/// face instead of guessing the stack shape. Only the unmatched
/// `signal`'s `nil` delivery uses it today.
enum RequestFace {
    /// The `Perform` instruction: operands already drained; push the
    /// value and keep executing — the following `DeliverPending` is a
    /// no-op while no pending target was parked, so the value stands as
    /// the request expression's own value.
    Instruction,
    /// An in-frame native call whose callee and arguments still sit on
    /// the operand stack: truncate to the call's operand base, then
    /// deliver (tail position returns to the caller frame instead).
    NativeCall { stack_base: usize, tail: bool },
    /// eval::apply already consumed the operands: the value is the
    /// call's result (tail position returns it to the caller frame).
    Applied { tail: bool },
}

/// The instance/effect dispatch shared by the `Perform` instruction and
/// the S2 function route (`#'perform` / `call` / `apply`, Plan A per
/// ruling #622) — and, ADR-088 §2, the `signal` / `error` instance
/// faces: ONE selection walk over the dynamic chain innermost-first for
/// an EffectHandler clause matching `op`; nearest wins. The request
/// carries the delivery mode, so the walk's outcome is decided in this
/// one place: a matched request captures the delimited slice (the rest
/// of the body from the request point) and the handle-exit continuation
/// (the pending resume target), parks the latter, and invokes the
/// clause closure with the effect args plus the resume value — the
/// clause's caller is the live frame as-is, so its Return lands on the
/// delivery site either to consume the slice completion (resume path)
/// or to transfer into the parked handle-exit continuation (decline
/// path). Unmatched, the mode decides: `perform` falls through to the
/// scheduler and the root-IO consult before the typed refusal,
/// `signal` delivers `nil` at the request point (the dynamic range
/// continues), and `error` propagates the ORIGINAL instance as the
/// typed error.
///
/// `slice_pc_delta` advances the slice's resume pc past the delivery site
/// a compiled perform emits right after itself (1 for the instruction
/// route; the function route's call site has no such site, so 0).
///
/// The trusted `root_consult` bit on the request is consumed HERE, at the
/// ONE dispatch every face routes through: the request marks the prompt
/// the installer just opened (the chain's newest EffectHandler) as the
/// consult prompt. The marker used to be set by the `exec_call` direct
/// native face only, so the INDIRECT face — the installer thunk's
/// `(call thunk)` reaching the request through `eval::apply` — lost
/// it and the consult's perform hit the ADR-043 S1 boundary instead of
/// the prompt. Ordinary `perform` requests never set the bit, so a user
/// prompt can never be mistaken for the consult's; a non-IO condition
/// request never reaches the consult fallback because its mode
/// short-circuits above.
fn dispatch_perform<'a>(
    state: &mut RunState<'a>,
    engine: &'a dyn EvalEngine,
    request: crate::error::PerformRequest,
    slice_pc_delta: usize,
    face: RequestFace,
) -> Result<Outcome<'a>, EvalError> {
    let crate::error::PerformRequest {
        op,
        args,
        span: request_span,
        mode,
        root_consult,
        ..
    } = request;
    // ADR-091 §3.1: the TRUSTED internal request (the consult's unique
    // synthetic thunk) marks the prompt the installer just opened — the
    // chain's newest handler — as the consult prompt. The mark rides
    // every clone of that frame (the live frame, the slice snapshot, the
    // boundary re-mount), so it is set on the LIVE frame here, before
    // any capture clones it.
    if root_consult {
        if let Some(DynFrame::EffectHandler {
            is_root_io_consult, ..
        }) = state.dyn_frames.frames.borrow_mut().last_mut()
        {
            *is_root_io_consult = true;
        }
    }
    // ADR-088 §4.1 delivery-site ownership. The instruction face's
    // `[:perform]` is immediately followed by its site 1
    // `[:deliver-pending]`; only that face parks an exit tagged with the
    // exact site that consumes it — the module address, the function
    // index, and the pc of that `[:deliver-pending]`. A call face has no
    // such instruction and tags nothing. Captured at the head before any
    // capture or transfer can move `state.pc`.
    //
    // The tag is a SITE identity, not a dynamic identity: a recursive
    // re-entry at the same bytecode site produces the same tag. The
    // dynamic discriminator is the pending stack's LIFO order — each
    // perform parks its own exit and the deliveries unwind innermost
    // first, so the topmost entry carrying this site IS the exit of the
    // innermost dispatch at that site. The selected prompt's activation
    // rides the pending's own `prompt` tag and guards the site 2 path.
    let delivery_site = if matches!(face, RequestFace::Instruction) {
        Some(DeliverySite {
            module: Arc::as_ptr(&state.module) as usize,
            fn_index: state.fn_index,
            pc: state.pc,
        })
    } else {
        None
    };
    // ADR-088 §2: the ONE selection walk — exact identity, then class
    // clauses by CPL in written order, then this prompt's &else, inner
    // prompts first. The scheduler host fallback is not part of the
    // walk; it answers only in the no-selection branch below.
    let matched = {
        let frames = state.dyn_frames.frames.borrow();
        select_effect_handler(&frames, &op)
    };
    // ADR-088 §1 &shallow: a hit (op clause or &else) unloads THIS
    // prompt's dispatch eligibility (clauses + &else) in the live chain
    // — the slice's dyn snapshot clones after this point, so the unload
    // does not ride the resume continuation either. (ShallowResumeJoin
    // owns the unload itself: keyed on the selection's frame index.)
    if let Some(selection) = &matched {
        let shallow = state
            .dyn_frames
            .frames
            .borrow()
            .get(selection.handler_idx)
            .is_some_and(|frame| matches!(frame, DynFrame::EffectHandler { shallow: true, .. }));
        if shallow {
            let mut frames = state.dyn_frames.frames.borrow_mut();
            if let Some(DynFrame::EffectHandler {
                clauses,
                else_clause,
                shallow_hit,
                ..
            }) = frames.get_mut(selection.handler_idx)
            {
                clauses.clear();
                *else_clause = None;
                *shallow_hit = true;
            }
        }
    }
    let matched = match matched {
        Some(selection) => Some(selection),
        // ADR-043 S2: no zio handler — a registered scheduler op
        // parks the fiber (freeze). The slice is captured here so
        // the wake resumes the perform point with the op's value.
        None => {
            // ADR-088 §2: the delivery mode decides the no-selection
            // outcome. `signal` and `error` are language conditions — they
            // NEVER reach the scheduler park or the root-IO consult (non-IO
            // conditions must not run host fallbacks; the trusted consult
            // bit stays reserved for `perform` requests).
            match mode {
                crate::error::DeliveryMode::Signal => {
                    return Ok(match face {
                        RequestFace::Instruction => {
                            state.stack.push(Value::Nil);
                            Outcome::Continue
                        }
                        RequestFace::NativeCall { stack_base, tail } => {
                            state.stack.truncate(stack_base);
                            if tail {
                                Outcome::Return(Value::Nil)
                            } else {
                                state.stack.push(Value::Nil);
                                Outcome::Continue
                            }
                        }
                        RequestFace::Applied { tail } => {
                            if tail {
                                Outcome::Return(Value::Nil)
                            } else {
                                state.stack.push(Value::Nil);
                                Outcome::Continue
                            }
                        }
                    });
                }
                crate::error::DeliveryMode::Error => {
                    // Unmatched abortive condition: the ORIGINAL instance
                    // propagates outward as the typed error (catch category
                    // `error`; the error object exposes the instance under
                    // `:condition`).
                    return Err(EvalError::Condition {
                        condition: Box::new(op),
                        span: request_span,
                    });
                }
                crate::error::DeliveryMode::Perform => {}
            }
            let scheduler_op = match &op {
                Value::Symbol(name) => Some(name.as_str()),
                _ => None,
            };
            // A parked host operation owns the fiber snapshot. A user handler
            // forwarding from a live clause keeps its pending delivery on the
            // synchronous path until snapshots can carry that delivery.
            // ADR-088 §5.1: an exit hook runs as an ordinary frame of this
            // loop; a park would freeze it into a snapshot that cannot carry
            // the hook's own state, so the hook keeps the synchronous lane
            // and refuses suspension below.
            let host_request = if scheduler_op.is_none()
                && state.pending_resumes.is_empty()
                && state.hooks.is_empty()
                && !crate::vm::scheduler::cancellation_unwind_active()
            {
                crate::hostio::begin_async_host_op(engine, &op)?
            } else {
                None
            };
            let sched_resolves = host_request.is_some()
                || scheduler_op.is_some_and(crate::vm::scheduler::resolves_current);
            let scheduler_op = host_request
                .map(|_| crate::vm::scheduler::HOST_IO_OP)
                .or(scheduler_op);
            if sched_resolves {
                let op_name = scheduler_op.unwrap_or_default();
                // Every rejection below happens BEFORE the VM takes the
                // activation down into a park slice: the perform point's own
                // unwind runs — a handler catches the error, the extents the
                // body holds close — never a dropped snapshot (the former
                // post-take-down validation lost the cleanup obligations).
                if crate::vm::scheduler::cancellation_unwind_active() || !state.hooks.is_empty() {
                    // A cleanup running inside a cancellation unwind cannot
                    // suspend: the freeze would carry the half-unwound state
                    // (the remaining extents included) out of the machinery
                    // inside the error and drop it. The typed refusal folds
                    // instead (ADR-064 double report) and the unwind keeps
                    // closing the extents. An exit hook (ADR-088 §5.1) is the
                    // same obligation on both paths.
                    return Err(EvalError::cleanup_suspension_refused(op_name));
                }
                // The park slice captures the WHOLE fiber (skip 0):
                // there is no handle boundary here — the fiber itself
                // is the delimiter, and the wake reinstates everything
                // from the bottom.
                let holder = 0usize;
                let deadline = match op_name {
                    "sleep" => {
                        // argv contract: a non-negative integer millisecond
                        // count. Anything else would park with no deadline
                        // and no wait request — the driver re-queues such a
                        // fiber forever (a live-lock) — so the shape is
                        // refused at the perform point.
                        match args.first() {
                            Some(Value::Integer(ms)) if *ms >= 0 => Some(
                                std::time::Instant::now()
                                    + std::time::Duration::from_millis(*ms as u64),
                            ),
                            _ => {
                                return Err(EvalError::invalid_form(
                                    "the sleep op needs a non-negative integer millisecond count as its first argument",
                                ));
                            }
                        }
                    }
                    _ => None,
                };
                if op_name == crate::vm::scheduler::PARK_OP {
                    // The label is a PURE descriptor for hosts and pending
                    // lists, never the request identity: each park books a
                    // fresh VM-allocated request token, so two fibers can
                    // share a label and a late completion can never be
                    // satisfied by the wrong request. Only transportable
                    // pure shapes are accepted as labels.
                    if let Some(label) = args.first() {
                        if !matches!(
                            label,
                            Value::String(_) | Value::Integer(_) | Value::Keyword(_)
                        ) {
                            return Err(EvalError::invalid_form(
                                "the park op takes an optional pure request label (string, integer, or keyword)",
                            ));
                        }
                    }
                }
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
                    once_gate: None,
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
                        error_envs: state.error_envs.clone(),
                        source_id: state.source_id,
                        pc: state.pc + slice_pc_delta,
                        call_pc: state.fault_pc,
                        decline_token: None,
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
                    boundary_frame: None,
                    resume_dyn_base: None,
                    delivery: None,
                    close_state: None,
                    seed_fork: None,
                };
                state
                    .dyn_frames
                    .frames
                    .borrow_mut()
                    .truncate(state.dyn_base);
                let park_args: im::Vector<Value> = match host_request {
                    Some(request) => std::iter::once(Value::Integer(request as i64)).collect(),
                    None => args.into_iter().collect(),
                };
                return Err(EvalError::park_effect(
                    slice,
                    scheduler_op.unwrap_or_default().to_owned(),
                    deadline,
                    park_args,
                ));
            }
            // ADR-091 §3.1: the root IO handler consult — the LAST fallback,
            // after the language walk declined and the scheduler kept its park
            // fallback, before the typed unhandled-effect refusal. No installed
            // root first offers the lazy-once assembly (`assemble_root_io_handler`):
            // it assembles only for a real IO op whose authoritative `zio.io`
            // module is already loaded, and never triggers a library load from
            // an unknown op. Nothing installable fails closed here.
            //
            // The consult goes through the NORMAL install protocol: the handler
            // value is the `(handler …)` installer closure, so it is invoked
            // with a zero-arg native thunk that re-raises THIS perform request
            // along the error channel. The installer's compiled body opens the
            // real prompt (explicit op/clause pairs, recorded at construction)
            // around the caller's frame and calls the thunk; the in-frame
            // PerformRequest dispatch at that native call site re-routes the op
            // to the freshly opened prompt. No clause table is re-derived from
            // closure internals and no synthetic frame is left on the language
            // chain — the prompt lives and dies with the installer's own
            // EndEffectHandler.
            let root_handler = match engine.root_io_handler() {
                Some(handler) => Some(handler),
                // Lazy-once assembly (ADR-091 §3.1): a real failure surfaces;
                // `Ok(None)` keeps the typed refusal below.
                None => engine.assemble_root_io_handler(&op)?,
            };
            match root_handler {
                Some(handler) => {
                    // The re-offer guard, per frame: a consult prompt the
                    // previous consult armed is live and the walk just
                    // declined it — the op does not match the root handler
                    // (the fixed root source carries no &else) — so keep the
                    // typed refusal instead of re-offering the request into
                    // another install (a recursion that would burn depth/fuel
                    // to reach the same refusal).
                    let consult_prompt_live = state.dyn_frames.frames.borrow().iter().any(|f| {
                        matches!(
                            f,
                            DynFrame::EffectHandler {
                                active: true,
                                is_root_io_consult: true,
                                ..
                            }
                        )
                    });
                    if consult_prompt_live {
                        return Err(EvalError::unhandled_effect(&op.to_string()));
                    }
                    let reperform =
                        Value::NativeFunction(Arc::new(NativeFn::new("%root-io-reperform", {
                            let op = op.clone();
                            let args = args.clone();
                            // ADR-091 §3.1: the re-raised request carries the
                            // ORIGINAL perform site's span (the consult caller's
                            // fault pc), so a root-clause failure attributes to
                            // the user's perform, not the installer's internals.
                            let span = crate::error::SpanContext::new(span_at(
                                &state.module,
                                state.fn_index,
                                state.fault_pc,
                                state.source_id,
                            ));
                            move |_, _| {
                                Err(EvalError::PerformRequest(Box::new(
                                    crate::error::PerformRequest {
                                        op: op.clone(),
                                        args: args.clone(),
                                        span: span.clone(),
                                        root_consult: true,
                                        mode: crate::error::DeliveryMode::Perform,
                                    },
                                )))
                            }
                        })));
                    return invoke_installed_handler(engine, &handler, vec![reperform]);
                }
                None => return Err(EvalError::unhandled_effect(&op.to_string())),
            }
        }
    };
    let Some(EffectSelection {
        handler_idx,
        clause: clause_fn,
        body_depth,
        else_hit,
        once: once_clause,
    }) = matched
    else {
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
    // ADR-088 §4.1: a Prompt grafted from a resume call point's evidence
    // root keeps its holder in the RESUME CALLER's chain, not in this
    // activation, so `state.calls` cannot reach the holder frame. The
    // innermost resume caller rest still parked DID capture that chain:
    // its frame at the prompt's owner depth sits suspended at the
    // `[:end-effect-handler]` that closes this very prompt. Truncate the
    // rest there and the clause's Return completes the handle form the
    // same way a non-grafted exit does — a decline abandons the body and
    // skips `&result` instead of flowing back as the perform's value.
    // A non-grafted prompt with an unreachable holder stays the S1 typed
    // boundary (wind before/after thunk, native callback).
    let matched_grafted: bool = matches!(
        state.dyn_frames.frames.borrow().get(handler_idx),
        Some(DynFrame::EffectHandler { grafted: true, .. })
    );
    // ADR-088 §5.1: an exit hook's own callee (a generic function's
    // method body, a host callback) runs in a nested loop whose `calls`
    // cannot reach the holder frame. The RESUME path needs no exit — the
    // slice is captured in the nested loop and the clause's resume
    // continues it there — so the dispatch parks a DEFERRED exit: a
    // decline or a body-end delivery into it reports the S1 boundary at
    // that point instead of transferring (see `PendingDelivery`).
    let mut deferred_exit = false;
    let parked_exit: Option<Continuation> = if matched_grafted {
        grafted_exit(state, handler_idx, body_depth)
    } else {
        match stored_exit {
            // One handle exit target per handler extent. Reperform from a
            // resumed slice reuses the stored exit instead of pushing an
            // identical clone on every tail iteration (S2-P4 O(1)) — the
            // stored case parks nothing.
            Some(_) => None,
            None => {
                let holder = body_depth - 1;
                let exit_dyn: Vec<DynFrame> = state
                    .dyn_frames
                    .frames
                    .borrow()
                    .iter()
                    .take(handler_idx + 1)
                    .cloned()
                    .collect();
                let exit_current = match state.calls.get(holder) {
                    Some(frame) => Some(CapturedFrame {
                        module: frame.module.clone(),
                        fn_index: frame.fn_index,
                        locals: frame.locals.clone(),
                        env: frame.env.clone(),
                        stack: frame.stack.clone(),
                        error_envs: frame.error_envs.clone(),
                        source_id: frame.source_id,
                        pc: frame.pc,
                        call_pc: frame.call_pc,
                        decline_token: frame.decline_token,
                    }),
                    // ADR-091 §3.1: the prompt's body is the CURRENT frame's
                    // in-frame native call (the root IO consult's re-perform
                    // thunk — the holder IS the current frame, `calls.len()`
                    // deep), OR the perform runs in a nested cleanup loop the
                    // consult prompt's holder never lives in. Either way no
                    // exit is needed for the consult prompt: its decline is a
                    // fall-through (the clause value lands on the post-call
                    // site as the perform result) and its resume is the slice
                    // itself. Identified by the consult marker, not by frame
                    // coordinates.
                    None if matches!(
                        state.dyn_frames.frames.borrow().get(handler_idx),
                        Some(DynFrame::EffectHandler {
                            is_root_io_consult: true,
                            ..
                        })
                    ) =>
                    {
                        None
                    }
                    None => {
                        // ADR-043 S1: outside an exit hook the typed
                        // refusal stands (a wind before-thunk, a native
                        // callback); inside one the deferred exit above
                        // keeps the resume path open.
                        if !state.dyn_frames.exit_hook_active() {
                            return Err(s1_handle_exit_refusal());
                        }
                        deferred_exit = true;
                        None
                    }
                };
                exit_current.map(|exit_current| {
                    let exit = Continuation {
                        run_token: state.dyn_frames.run_token.get(),
                        once_gate: None,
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
                        boundary_frame: None,
                        resume_dyn_base: None,
                        delivery: None,
                        close_state: None,
                        seed_fork: None,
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
                    exit
                })
            }
        }
    };
    // ADR-088 §2 (abortive clause delivery): a clause invoked from a
    // CALL face has no `[:deliver-pending]` after the call, so its
    // decline (a Return without a resume) has no delivery site of its
    // own — the clause's value would flow back to the request point and
    // the body would continue. Mint a token for this parked exit and
    // hand it to the clause call: the caller frame carries it, and the
    // clause's Return delivers the value into this exit — the prompt
    // completes with the clause's value. EVERY call face gets it (an
    // Error-mode-only narrowing left `call #'perform` declines
    // returning to the perform point, docs/plan/current.md). A grafted
    // exit is reached by token only, so it always mints one. The token
    // is minted INSIDE the parking branch: a dispatch that parks no exit
    // (a stored exit reused by a re-perform) must not hand the clause a
    // token that names nothing.
    let mut decline_token: Option<u64> = None;
    if parked_exit.is_some() || deferred_exit {
        effect_pending_push();
        let prompt = state
            .dyn_frames
            .frames
            .borrow()
            .get(handler_idx)
            .and_then(frame_activation);
        if matched_grafted || delivery_site.is_none() {
            decline_token = Some(next_prompt_activation());
        }
        if matched_grafted {
            // ONE live grafted exit per activation: a re-perform starts a
            // new clause invocation, so the previous exit is unreachable.
            // shortcut: a grafted clause that tail-resumes (elided caller
            // rest) never returns, so its exit stays parked until this
            // prune or the run ends; upgrade if per-activation pending
            // depth is ever measured.
            if prompt.is_some() {
                state
                    .pending_resumes
                    .retain(|pending| !(pending.exit_only && pending.prompt == prompt));
            }
        }
        state.pending_resumes.push(PendingDelivery {
            continuation: parked_exit,
            prompt,
            site: delivery_site,
            decline_token,
            exit_only: matched_grafted,
        });
    } else if delivery_site.is_some() {
        // Stored-exit reuse on the instruction face (a SECOND perform
        // hitting the same prompt): the clause's decline lands at its
        // own site 1, whose strict PC check would reject the pending
        // parked at the EARLIER perform's site — the clause's value
        // would then flow back as the perform result and re-run the
        // body with a non-primitive pick (probeF: pick=(43 44)). Bind
        // the SELECTED prompt's live pending to this clause instead:
        // a fresh token on that pending, carried by the clause call,
        // routes the decline through the ordinary transfer into the
        // SAME exit — no new exit clone, the earlier branch's site
        // identity stays intact. Not a blind LIFO top: the pending is
        // found by the selected activation.
        let selected_activation = state
            .dyn_frames
            .frames
            .borrow()
            .get(handler_idx)
            .and_then(frame_activation);
        if let Some(activation) = selected_activation {
            if let Some(index) = state
                .pending_resumes
                .iter()
                .rposition(|pending| pending.prompt == Some(activation))
            {
                decline_token = Some(next_prompt_activation());
                state.pending_resumes[index].decline_token = decline_token;
            }
        }
    }
    // 2. The delimited slice: the LOCAL SUFFIX of the body from the
    // perform point (ADR-088 §4.1 relative Prompt). Call frames strictly
    // above the body frame and the dynamic increment strictly above the
    // matched boundary, with the boundary frame itself carried in
    // `boundary_frame` (dispatch-active, pre-deactivation). Depth
    // coordinates inside the increment are relative to the capture-time
    // `calls.len()`; resume re-bases them onto the composed chain. The
    // holder frame and everything below stay in the caller's
    // world: the pending handle-exit / caller-rest continuations carry
    // them, and the resumed branch grafts onto the resume call point's
    // live chain instead of replacing it.
    // ADR-088 §2 / R-ERR-09: an abortive `error` delivery does NOT
    // capture the body slice. The clause's resume is a hollow
    // non-resumable handle — minimal refusal/identity state, no
    // captured frames, locals, stack, or dynamic chain — so "fetch
    // #'resume without invoking" stays silent while ANY invocation at
    // either face refuses `effect-cannot-resume` off the flag alone,
    // before anything reads the hollow fields (gate order: barrier →
    // extent → effect_resumable → once). The handle-exit capture above
    // is untouched: the decline path still transfers the clause value
    // to the handle exit and every held extent still runs its cleanup.
    let slice = if mode == crate::error::DeliveryMode::Error {
        Continuation {
            run_token: state.dyn_frames.run_token.get(),
            once_gate: None,
            fiber: crate::vm::scheduler::current_fiber(),
            frames: Vec::new(),
            current: CapturedFrame {
                module: state.module.clone(),
                fn_index: state.fn_index,
                locals: Vec::new(),
                env: state.env.clone(),
                stack: Vec::new(),
                error_envs: Vec::new(),
                source_id: state.source_id,
                pc: 0,
                call_pc: state.fault_pc,
                decline_token: None,
            },
            dyn_frames: Vec::new(),
            delimited: true,
            effect_resumable: false,
            values: None,
            boundary: None,
            boundary_frame: None,
            resume_dyn_base: None,
            delivery: None,
            // A hollow non-resumable slice refuses at the abortive gate
            // before any handle-state gate; it can never be discarded.
            close_state: None,
            seed_fork: None,
        }
    } else {
        Continuation {
            run_token: state.dyn_frames.run_token.get(),
            // ADR-088 §1: a `&once` clause's slice carries the shared
            // consumption gate — every alias of the handle references this
            // one Rc, so the first successful resume start consumes it.
            once_gate: if once_clause {
                Some(Rc::new(std::cell::Cell::new(false)))
            } else {
                None
            },
            fiber: crate::vm::scheduler::current_fiber(),
            // The call chain rides ABSOLUTE (whole chain): the resumed body
            // reinstates the same depths, so every owner/body_depth
            // coordinate inside the slice and its increment stays valid
            // without a re-base pass. ADR-088 §4.1's relative call-frame
            // suffix is tracked by base_depth for the kernel rewrite.
            frames: state.calls.iter().map(CapturedFrame::of).collect(),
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
                error_envs: state.error_envs.clone(),
                source_id: state.source_id,
                pc: state.pc + slice_pc_delta,
                call_pc: state.fault_pc,
                decline_token: None,
            },
            // The WHOLE dynamic chain rides along: the relative resume
            // derives the local increment (the frames strictly above the
            // matched boundary) from the boundary's activation id, and the
            // whole-chain fallback (no resume base) stays intact. The
            // boundary itself also rides in `boundary_frame`, captured
            // BEFORE the dispatch deactivation below, so the slice keeps
            // the handler dispatch-active per the deep/shallow rules.
            dyn_frames: state.dyn_frames.frames.borrow().clone(),
            delimited: true,
            // The legacy `zio/error` symbol keeps its hard-coded abortive
            // marker until S7 retires it; instance abortiveness is the
            // request's mode (never inferred from the op).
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
            boundary_frame: {
                let chain = state.dyn_frames.frames.borrow();
                chain.get(handler_idx).cloned()
            },
            // The invoke faces stamp the clone with the resume call point's
            // live chain (`resume_dyn_base = Some(...)`); the capture itself
            // carries None so a whole-chain fallback stays available.
            resume_dyn_base: None,
            delivery: None,
            close_state: Some(Rc::new(std::cell::Cell::new(SliceCloseState::open()))),
            seed_fork: None,
        }
    };
    // The saved slice keeps this handler active. The live clause
    // chain suppresses it so a re-perform finds an outer handler.
    // An ABORTIVE (Error-mode) match never suppresses: its slice is
    // hollow (no resume can re-perform into it), and the clause's
    // decline rides the prompt's OWN close — the EndEffectHandler in
    // the holder body — which pairs on `active` (实测: the with-handler
    // installer's close failed `end-effect-handler outside its scope`
    // with the frame left deactivated by the class-error match).
    if mode != crate::error::DeliveryMode::Error {
        if let Some(DynFrame::EffectHandler { active, .. }) =
            state.dyn_frames.frames.borrow_mut().get_mut(handler_idx)
        {
            *active = false;
        }
    }
    // 3. Invoke the clause closure: args = pattern args + resume; an
    // &else hit receives (op payload-list) instead (ADR-088 §1: the
    // original op and the ordinary argument list as two items).
    // The clause's caller is the live frame as-is (pc already on
    // DeliverPending), so the loop pushes it untouched.
    let resume = Value::Continuation(Gc::new(slice));
    let mut call_args = Vec::with_capacity(args.len() + 3);
    call_args.push(resume);
    if else_hit {
        // ADR-088 §1: the original op and the ordinary argument list
        // as two items — for a label the payload rides 原样.
        call_args.push(op.clone());
        call_args.push(Value::list(args.into_iter()));
    } else if !crate::zos::class::is_lexical_effect_tag(&op)
        && crate::zos::class::effect_instance_class(&op).is_some()
    {
        // ADR-088 §2: a REAL instance event (a class under the root)
        // delivers the instance as the clause's sole argument (no
        // payload, ever — resolve_perform_op refused extra arguments
        // at the perform face). A make-effect lexical label falls
        // through to the payload branch below, like a keyword id.
        call_args.push(op.clone());
    } else {
        call_args.extend(args);
    }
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
            &closure.captures,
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
        // ADR-088 §1.1 (P3, constraint ①): fill the clause record's
        // declared state_locals with the MATCHED prompt's state view —
        // never a chain walk — before the clause enters. Stateless
        // clauses (empty state_locals) must not allocate.
        if !target.state_locals.is_empty() {
            let matched = state.dyn_frames.frames.borrow();
            if let Some(DynFrame::EffectHandler {
                state_identity,
                states,
                ..
            }) = matched.get(handler_idx)
            {
                fill_state_locals(&mut next_locals, target, *state_identity, states)?;
            }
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
            decline_token,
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

/// ADR-088 §4.1 tail-elision soundness: the elided caller rest is only
/// value-and-pending-neutral when NO prompt was installed inside the
/// slice's dynamic extent between the perform and this resume — the
/// caller-rest path then crosses no body-end delivery site and converges
/// on the same pending top the slice landing would hand the value to.
/// A prompt installed inside (its activation is not in the captured
/// chain, so neither the boundary nor any captured inner prompt) makes
/// the elision UNSOUND: its handle form is still suspended in the caller
/// rest (its clause can decline, or return after resuming, and only that
/// rest reinstates the holder frame) — the caller rest must be captured
/// so the exit's site/token delivery can reach it. The test is by
/// ACTIVATION, not by owner depth: a prompt installed by the clause body
/// carries its installer's depth, below the body extent it will cover.
fn tail_elision_sound(state: &RunState<'_>, continuation: &Continuation) -> bool {
    let captured = &continuation.dyn_frames;
    !state.dyn_frames.frames.borrow().iter().any(|frame| {
        frame_activation(frame).is_some_and(|activation| {
            !captured
                .iter()
                .any(|captured| frame_activation(captured) == Some(activation))
        })
    })
}

/// The ADR-043 S1 call-style resume pending: the caller's rest, captured
/// at the invocation site with the stack already in the post-call shape,
/// so the delimited slice's body value flows back there as the call's
/// result. Shared verbatim by the native call face, the compiled call
/// face and the S2 in-frame call/apply dispatch (same shape, same
/// single-value register read, same ownership fields).
fn continuation_pending_target(state: &RunState<'_>) -> Continuation {
    Continuation {
        run_token: state.dyn_frames.run_token.get(),
        once_gate: None,
        fiber: crate::vm::scheduler::current_fiber(),
        frames: state.calls.iter().map(CapturedFrame::of).collect(),
        current: CapturedFrame {
            module: state.module.clone(),
            fn_index: state.fn_index,
            locals: state.locals.clone(),
            env: state.env.clone(),
            stack: state.stack.clone(),
            error_envs: state.error_envs.clone(),
            source_id: state.source_id,
            pc: state.pc,
            call_pc: state.fault_pc,
            decline_token: None,
        },
        dyn_frames: state.dyn_frames.frames.borrow().clone(),
        delimited: false,
        effect_resumable: true,
        values: crate::mvalues::peek(),
        boundary: None,
        boundary_frame: None,
        resume_dyn_base: None,
        delivery: None,
        close_state: None,
        seed_fork: None,
    }
}

/// ADR-088 §3: the in-frame `resume-with` dispatch — the nearest VM call
/// site converts the native's request into the gated transfer, with the
/// live frame for the pending capture (the same conversion face
/// `#'perform` uses). Gate order mirrors the invoke faces: barrier →
/// extent → effect_resumable → closed → once (LAST: a refusal consumes
/// nothing; a fully passed gate commits). The pending target is
/// captured on EVERY spelling — the thunk's values deliver at the
/// restored request frame (the perform point) and the pending is
/// consumed only when the resumed body completes, so the tail elision
/// that keeps plain-resume chains O(1) does not apply here.
fn dispatch_resume_with<'a>(
    state: &mut RunState<'a>,
    engine: &'a dyn EvalEngine,
    continuation: Continuation,
    delivery: ResumeDelivery,
) -> Result<Outcome<'a>, EvalError> {
    let _ = engine;
    barrier_invoke_check(&continuation)?;
    extent_reentry_check(&continuation)?;
    if continuation.delimited && !continuation.effect_resumable {
        return Err(EvalError::effect_cannot_resume());
    }
    close_gate_check(&continuation)?;
    continuation.once_gate_check()?;
    let mut resumed = continuation;
    resumed.delivery = Some(delivery);
    // ADR-088 §4.1: stamp the resume call point's current evidence root
    // (same discipline as the invoke faces).
    resumed.resume_dyn_base = Some(state.dyn_frames.frames.borrow().clone());
    let pending = continuation_pending_target(state);
    Err(EvalError::continuation_transfer_pending(
        resumed,
        Value::Nil,
        pending,
    ))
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

/// Plan A (#622 裁定): `call`/`apply` are core Lisp-2 call primitives,
/// not host callbacks. Their callee dispatches in THIS VM frame — the
/// exact frame protocol of the direct-call face — so `perform`/`resume`/
/// `%handles-effect?` traverse the outer `handle` on all four routes
/// (direct, `#'`, `call`, `apply`). Nested call/apply levels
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
    // unpacks call's positional shape, true applies apply's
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
            Value::NativeFunction(nf) if is_core_native_primitive(nf, "call", "collections") => {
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
    // ADR-088 §1: `with-handler` at a live VM call site is the in-frame
    // equivalent of `(call handler thunk)` — the same shape the
    // `perform`/`Continuation` arms below give their control faces. The
    // former native body ran the thunk through eval::apply's nested
    // run_loop, which inherits the TLS dyn chain but switches call
    // coordinates: an outer `:layer`/`:extent` frame's recorded owner
    // depth then collides with the nested loop's own Return pairing
    // (the L6 "return with an unclosed dynamic scope" trio). Rewriting
    // here routes the handler closure through the compiled-function
    // arm below — one coordinate system with the frames it inherits,
    // so abort (handle-exit) and resume unwind/graft exactly like the
    // `handle` prompt. The same-frame recognition covers the direct
    // call, a function-value head, and the call/apply flatten above
    // (`#'with-handler` included); it does NOT extend to arbitrary
    // host callees, and the native body stays for callers outside any
    // VM run loop. Validation is with_handler_fn's own, shared verbatim.
    let (func, args) = match func {
        Value::NativeFunction(ref nf)
            if is_core_native_primitive(nf, "with-handler", "effects") =>
        {
            // ADR-088 §1: the ONE operand contract, shared with the
            // native body and exec_call's direct face.
            crate::builtins::collections::validate_with_handler_operands(&args)?;
            let mut args = args;
            let handler = args.remove(0);
            (handler, args)
        }
        _ => (func, args),
    };
    dispatch_value(state, engine, record, func, args, tail)
}

// Direct object calls and flattened call/apply share the compiled entry.
// A nested run_loop would capture only the method when a fiber parks.
fn dispatch_value<'a>(
    state: &mut RunState<'a>,
    engine: &'a dyn EvalEngine,
    record: &FunctionRecord,
    mut func: Value,
    mut args: Vec<Value>,
    tail: bool,
) -> Result<Outcome<'a>, EvalError> {
    let mut revisions = None;
    if let Value::Object(object) = &func
        && let Some((body, classes)) =
            crate::zos::apply::vm_method(object.inner(), &mut args, engine)?
    {
        func = body;
        if classes.iter().any(|class| class.version.is_some()) {
            revisions = Some(classes);
        }
    }
    let tail = tail && revisions.is_none();
    match func {
        Value::NativeFunction(ref nf) if is_core_native_primitive(nf, "perform", "effects") => {
            // The native function value is callable, but this core
            // primitive's effect must be dispatched from the live VM
            // frame, outside the generic native-callback boundary.
            if args.is_empty() {
                return Err(EvalError::wrong_arg_count_min(1, 0));
            }
            let (op, payload) = resolve_perform_op(args[0].clone(), args[1..].to_vec())?;
            dispatch_perform(
                state,
                engine,
                crate::error::PerformRequest {
                    op,
                    args: payload,
                    span: crate::error::SpanContext::DUMMY,
                    root_consult: false,
                    mode: crate::error::DeliveryMode::Perform,
                },
                0,
                RequestFace::Applied { tail },
            )
        }
        Value::Continuation(_) => {
            // The invoke-point face: call_value runs the ADR-079 §9.2
            // gate-2 refusal, the zio/error abortive check and the
            // delimited arg-count check, then raises the transfer whose
            // pending target is captured HERE — the stack is already the
            // post-call shape, exactly the call-site contract.
            match call_value(func, args, engine) {
                Err(EvalError::ContinuationTransfer {
                    mut continuation,
                    value,
                    pending: None,
                    span,
                }) if continuation.delimited => {
                    // ADR-088 §4.1: stamp the resume call point's current
                    // evidence root — a relative slice's resume grafts onto
                    // it instead of replacing the chain, so handlers
                    // installed between the perform and this resume (and
                    // Prompt-exterior frames) stay visible in the resumed
                    // branch.
                    (*continuation).resume_dyn_base =
                        Some(state.dyn_frames.frames.borrow().clone());
                    if tail
                        && tail_resume_has_local_handler(state)
                        && tail_elision_sound(state, &*continuation)
                    {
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
            if tail && !tail_discards_dynamic_scope(state) {
                bind_locals_iter(
                    target,
                    &closure.captures,
                    args.into_iter(),
                    arg_count,
                    &mut state.locals,
                )?;
                state.stack.clear();
                state.error_envs.clear();
                stamp_tail_origin(state, engine, source_is_user(next_source, engine));
                state.source_id = next_source;
                state.fn_index = closure.fn_index;
                state.env = callee_env.clone();
                state.pc = 0;
                let switched = if Arc::ptr_eq(&state.module, &next_module) {
                    None
                } else {
                    Some(next_module)
                };
                return Ok(Outcome::Tail { module: switched });
            }
            let mut next_locals = Vec::new();
            bind_locals_iter(
                target,
                &closure.captures,
                args.into_iter(),
                arg_count,
                &mut next_locals,
            )?;
            // ADR-088 §1.1 (P3, constraint ①): the adapter invocation —
            // `[:run-effect-handler-return]` IMMEDIATELY followed by this
            // `[:call]` — consumes the staged prompt view here, exactly
            // once, at the generic frame bind (shared with the direct
            // fast path below).
            consume_staged_state_locals(state, target, &mut next_locals)?;
            let depth_guard = match engine.observation().enter_depth() {
                Ok(guard) => guard,
                Err(()) => {
                    return Err(EvalError::stack_depth_exhausted(
                        engine.observation().depth_reached(),
                        engine.observation().depth_ceiling(),
                    ));
                }
            };
            // Install only after binding and depth admission have succeeded.
            if let Some(classes) = revisions {
                state.dyn_frames.frames.borrow_mut().push(DynFrame::Method {
                    owner: state.calls.len() + 1,
                    fiber: crate::vm::scheduler::current_fiber(),
                    classes,
                });
            }
            return Ok(Outcome::Call {
                module: next_module,
                fn_index: closure.fn_index,
                locals: next_locals,
                env: callee_env,
                source_id: next_source,
                depth: depth_guard,
                decline_token: None,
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
                        // S2: a request raised as a function value —
                        // dispatch with the live frame so the four
                        // routes reach their handle exit, honoring the
                        // request's delivery mode. The slice resumes
                        // after this call site (no [:deliver-pending]
                        // site follows it); the operands are already
                        // consumed by apply.
                        return dispatch_perform(
                            state,
                            engine,
                            *request,
                            0,
                            RequestFace::Applied { tail },
                        );
                    }
                    Err(EvalError::ResumeWithRequest {
                        continuation,
                        delivery,
                        ..
                    }) => {
                        // ADR-088 §3: the resume-with native raised
                        // in-frame — the same conversion face as
                        // perform: the gate stack plus the pending
                        // capture run here, with the live frame.
                        return dispatch_resume_with(state, engine, *continuation, *delivery);
                    }
                    Err(EvalError::ContinuationTransfer {
                        mut continuation,
                        value,
                        pending: None,
                        span,
                    }) if continuation.delimited => {
                        // ADR-088 §4.1: stamp the resume call point's
                        // current evidence root (see dispatch_call_invoke).
                        (*continuation).resume_dyn_base =
                            Some(state.dyn_frames.frames.borrow().clone());
                        if tail
                            && tail_resume_has_local_handler(state)
                            && tail_elision_sound(state, &continuation)
                        {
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
                        return Err(EvalError::custom("unexpected recur in call"));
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
            // ADR-088 §4.1 downgrade policy: the tail-vs-ordinary decision
            // is taken ONCE, below, just before the operand-stack drain —
            // one dyn-chain scan per tail call (DiffReview D2). The
            // downgrade runs a tail call that would discard a dynamic
            // scope this activation owns — a catch table, extent, restart
            // case or effect handler — as an ORDINARY call: the frame
            // stays live, the boundary keeps its owner, and the delivered
            // value is identical. The interpreted face never tail-called
            // here, so this restores the pre-compiled-prelude observable
            // behavior without the old silent table drop.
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
                if let Value::NativeFunction(nf) = &state.stack[start - 1] {
                    use crate::value::NativeKind;
                    let kind = nf.kind();
                    match kind {
                        NativeKind::Call => {
                            return dispatch_call_primitive(
                                state, engine, record, start, tail, false,
                            );
                        }
                        NativeKind::Apply => {
                            return dispatch_call_primitive(
                                state, engine, record, start, tail, true,
                            );
                        }
                        NativeKind::Perform => {
                            crate::mvalues::clear();
                            let mut values: Vec<Value> = state.stack.drain(start..).collect();
                            pop_stack(&mut state.stack)?;
                            if values.is_empty() {
                                return Err(EvalError::wrong_arg_count_min(1, 0));
                            }
                            let (op, values) = resolve_perform_op(values.remove(0), values)?;
                            return dispatch_perform(
                                state,
                                engine,
                                crate::error::PerformRequest {
                                    op,
                                    args: values,
                                    span: crate::error::SpanContext::DUMMY,
                                    root_consult: false,
                                    mode: crate::error::DeliveryMode::Perform,
                                },
                                0,
                                RequestFace::Applied { tail },
                            );
                        }
                        NativeKind::WithHandler => {
                            crate::builtins::collections::validate_with_handler_operands(
                                &state.stack[start..],
                            )?;
                            state.stack.remove(start - 1);
                            // Fall through to compiled-call face below.
                        }
                        NativeKind::Add
                        | NativeKind::Sub
                        | NativeKind::Mul
                        | NativeKind::Lt
                        | NativeKind::Le
                        | NativeKind::Gt
                        | NativeKind::Ge
                        | NativeKind::NumEq
                        | NativeKind::OnePlus => {
                            crate::mvalues::clear();
                            let args = &state.stack[start..];
                            let fast = match (kind, args) {
                                (NativeKind::Add, [Value::Integer(a), Value::Integer(b)]) => {
                                    a.checked_add(*b).map(Value::Integer)
                                }
                                (NativeKind::Sub, [Value::Integer(a), Value::Integer(b)]) => {
                                    a.checked_sub(*b).map(Value::Integer)
                                }
                                (NativeKind::Mul, [Value::Integer(a), Value::Integer(b)]) => {
                                    a.checked_mul(*b).map(Value::Integer)
                                }
                                (NativeKind::OnePlus, [Value::Integer(a)]) => {
                                    a.checked_add(1).map(Value::Integer)
                                }
                                (NativeKind::Lt, [Value::Integer(a), Value::Integer(b)]) => {
                                    Some(Value::Boolean(a < b))
                                }
                                (NativeKind::Le, [Value::Integer(a), Value::Integer(b)]) => {
                                    Some(Value::Boolean(a <= b))
                                }
                                (NativeKind::Gt, [Value::Integer(a), Value::Integer(b)]) => {
                                    Some(Value::Boolean(a > b))
                                }
                                (NativeKind::Ge, [Value::Integer(a), Value::Integer(b)]) => {
                                    Some(Value::Boolean(a >= b))
                                }
                                (NativeKind::NumEq, [Value::Integer(a), Value::Integer(b)]) => {
                                    Some(Value::Boolean(a == b))
                                }
                                _ => None,
                            };
                            let result = match fast {
                                Some(val) => val,
                                // Pure numeric leaf: never re-enters Zio or captures continuations.
                                None => nf.call(args, engine)?,
                            };
                            state.stack.truncate(start - 1);
                            if tail {
                                return Ok(Outcome::Return(result));
                            }
                            state.stack.push(result);
                            return Ok(Outcome::Continue);
                        }
                        NativeKind::Pure => {
                            crate::mvalues::clear();
                            // Pure leaf native: never re-enters Zio or captures continuations,
                            // so skipping HostCallback barrier enter/exit is unobservable.
                            let result = nf.call(&state.stack[start..], engine)?;
                            state.stack.truncate(start - 1);
                            if tail {
                                return Ok(Outcome::Return(result));
                            }
                            state.stack.push(result);
                            return Ok(Outcome::Continue);
                        }
                        NativeKind::Normal => {
                            // ADR-050 §3: every native call entry clears the
                            // register (the staleness bound).
                            crate::mvalues::clear();
                            // ADR-065 / ADR-079 §9.1: the native-function
                            // callback face is the rs host's cross-host boundary.
                            let _barrier =
                                crate::barrier::enter(crate::barrier::Boundary::HostCallback);
                            let result = match nf.call(&state.stack[start..], engine) {
                        Ok(result) => result,
                        Err(EvalError::ContinuationTransfer {
                            mut continuation,
                            value,
                            pending: None,
                            span,
                        }) if continuation.delimited => {
                            // ADR-088 §4.1: stamp the resume call point's
                            // current evidence root (see
                            // dispatch_call_invoke).
                            (*continuation).resume_dyn_base =
                                Some(state.dyn_frames.frames.borrow().clone());
                            if tail
                                && tail_resume_has_local_handler(state)
                                && tail_elision_sound(state, &continuation)
                            {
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
                        Err(EvalError::PerformRequest(request)) => {
                            // S2/ADR-091 §3.1: a native raised IN-FRAME (a
                            // compiled `[:call]` of a native — the root IO
                            // consult's re-perform thunk, or the
                            // signal/error instance entries) hands the
                            // request to the nearest VM call site: the same
                            // dispatch the call/apply route runs, with
                            // the live frame so the fresh prompt above the
                            // call site is reachable. The slice resumes
                            // after this call site (no [:deliver-pending]
                            // site follows it), like the call route.
                            //
                            // The re-perform is a LANGUAGE control face, not
                            // host work (ADR-079: perform dispatches before
                            // the barrier, same rule as #'perform): exit the
                            // callback domain BEFORE the dispatch, or the
                            // slice captured for the clause's resume would
                            // carry the gate-1 :host-callback mark and every
                            // later resume is refused (gate 2).
                            drop(_barrier);
                            return dispatch_perform(
                                state,
                                engine,
                                *request,
                                0,
                                RequestFace::NativeCall {
                                    stack_base: start - 1,
                                    tail,
                                },
                            );
                        }
                        Err(EvalError::ResumeWithRequest {
                            continuation,
                            delivery,
                            ..
                        }) => {
                            // ADR-088 §3: resume-with is a LANGUAGE
                            // control face, not host work — exit the
                            // callback domain before the dispatch (same
                            // rule as the re-perform above), so the
                            // slice's later resumes are not gate-1
                            // marked :host-callback.
                            drop(_barrier);
                            // Capture the pending at the POST-CALL stack
                            // shape (callee + args drained), like the
                            // ContinuationTransfer arm below.
                            state.stack.truncate(start - 1);
                            return dispatch_resume_with(state, engine, *continuation, *delivery);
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
            // The ONE dyn-chain scan of this tail call: the downgrade
            // decision reads the chain before the operand-stack drain's
            // mutable borrow goes live, so both the compiled-closure and
            // the native path below see the same `tail`.
            let tail = tail && !tail_discards_dynamic_scope(state);
            let args: Vec<Value> = {
                let args_iter = state.stack.drain(start..);
                if let (Some((closure, callee_env)), Some(target)) =
                    (compiled.as_ref(), compiled_target)
                {
                    let same_module = Arc::ptr_eq(&state.module, &closure.module);
                    let next_source = if same_module {
                        state.source_id
                    } else {
                        closure
                            .module
                            .source
                            .as_ref()
                            .map(|source| source.bind(&closure.module.name, engine))
                            .transpose()?
                    };
                    if tail {
                        bind_locals_iter(
                            target,
                            &closure.captures,
                            args_iter,
                            arg_count,
                            &mut state.locals,
                        )?;
                        state.stack.clear();
                        state.error_envs.clear();
                        if !same_module {
                            stamp_tail_origin(state, engine, source_is_user(next_source, engine));
                        }
                        state.source_id = next_source;
                        state.fn_index = closure.fn_index;
                        state.env = callee_env.clone();
                        state.pc = 0;
                        let switched = if same_module {
                            None
                        } else {
                            Some(Arc::clone(&closure.module))
                        };
                        return Ok(Outcome::Tail { module: switched });
                    }
                    let mut next_locals = state.locals_pool.pop().unwrap_or_default();
                    bind_locals_iter(
                        target,
                        &closure.captures,
                        args_iter,
                        arg_count,
                        &mut next_locals,
                    )?;
                    consume_staged_state_locals(state, target, &mut next_locals)?;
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
                    return Ok(Outcome::Call {
                        module: Arc::clone(&closure.module),
                        fn_index: closure.fn_index,
                        locals: next_locals,
                        env: callee_env.clone(),
                        source_id: next_source,
                        depth: depth_guard,
                        decline_token: None,
                    });
                }
                // Non-compiled targets: continuation transfers and
                // the call_value fallback still want owned args —
                // collect from the same drain the compiled path
                // skipped.
                args_iter.collect()
            };
            let func = pop_stack(&mut state.stack)?;
            if matches!(func, Value::Object(_)) {
                return dispatch_value(state, engine, record, func, args, tail);
            }
            if let Value::Continuation(cont) = &func {
                // ADR-065 / ADR-079 §9.2 (gate 2): the compiled call face
                // is an invoke point — the refusal runs FIRST, before the
                // multiple-values register is read or delivered (§9.5).
                barrier_invoke_check(cont)?;
                // ADR-088 §5.1: the compiled call face is an invoke
                // point too — the extent refusal runs before the
                // transfer starts, same gate call_value runs.
                extent_reentry_check(cont)?;
                if cont.delimited && !cont.effect_resumable {
                    return Err(EvalError::effect_cannot_resume());
                }
                close_gate_check(cont)?;
                // ADR-088 §1: &once — the LAST gate, so every earlier
                // refusal consumes nothing; only a fully passed gate
                // commits.
                cont.once_gate_check()?;
                // ADR-088 §3: a delimited slice delivers zero (→ nil),
                // one, or many values — `(resume)` delivers nil,
                // `(resume x y …)` the full argument sequence (primary +
                // register, ADR-066/073).
                // Multi-shot invoke is a control transfer, not a
                // call: unwind to the owning loop and resume the
                // snapshot with the delivered value. ADR-073: the
                // multi-value re-entry channel is
                // `(multiple-value-call k …)` — the first value is the
                // delivered primary, the rest become the register state
                // at the resume point (mv forms take the full delivery,
                // single-value positions take the primary — ADR-066).
                let mut resumed = (**cont).clone();
                // ADR-088 §4.1: stamp the resume call point's current
                // evidence root (see dispatch_call_invoke).
                resumed.resume_dyn_base = Some(state.dyn_frames.frames.borrow().clone());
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
                    if tail
                        && tail_resume_has_local_handler(state)
                        && tail_elision_sound(state, &resumed)
                    {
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
                once_gate: None,
                fiber: crate::vm::scheduler::current_fiber(),
                frames: state.calls.iter().map(CapturedFrame::of).collect(),
                current: CapturedFrame {
                    module: state.module.clone(),
                    fn_index: state.fn_index,
                    locals: state.locals.clone(),
                    env: state.env.clone(),
                    stack: state.stack.clone(),
                    error_envs: state.error_envs.clone(),
                    source_id: state.source_id,
                    pc: *resume_pc,
                    call_pc: state.fault_pc,
                    decline_token: None,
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
                boundary_frame: None,
                resume_dyn_base: None,
                delivery: None,
                close_state: None,
                seed_fork: None,
            };
            state.stack.push(pending_callee);
            state.stack.push(Value::Continuation(Gc::new(continuation)));
        }
        Instruction::Return => {
            let frames = state.dyn_frames.frames.borrow();
            // ADR-088 §4.1: the pairing test reads the innermost
            // NON-grafted frame — a relative-slice resume grafts the resume
            // call point's chain onto the captured body chain, and those
            // grafted frames (the root IO prompt included) carry caller
            // coordinates they do not own. Same discipline as the tail-call
            // gate in this family.
            // ADR-088 §4.1: the pairing test reads the innermost
            // NON-grafted frame of THIS activation's increment only —
            // frames at or below `dyn_base` are the caller's inherited
            // world (a nested run's calls.len() can even collide with a
            // base-owned frame's owner 0), so they are never this
            // return's unclosed scope.
            // ADR-088 §5.1: an exit hook runs as an ordinary frame, but
            // the chain it inherits may carry a resumed activation's
            // captured frames whose absolute owner coordinates name this
            // hook's depth (the hook was staged after the capture, so it
            // owns none of them). The hook's own scope starts at the chain
            // length recorded when it was staged — frames below that
            // predate it and are never its unclosed scope.
            // ADR-088 §5.1: an exit hook runs as an ordinary frame, but
            // the chain it inherits may carry a resumed activation's
            // captured frames whose absolute owner coordinates name this
            // hook's depth (the hook was staged after the capture, so it
            // owns none of them). The hook's own scope starts at the chain
            // length recorded when it was staged, and an extent is the
            // hook's own only when it was minted after the staging
            // (`staged_wind`); anything older rides a captured chain.
            let hook_scope = match state.hooks.last() {
                Some(hook) if hook.caller_depth + 1 == state.calls.len() => {
                    Some((state.dyn_base.max(hook.chain_len), hook.staged_wind))
                }
                _ => None,
            };
            let (floor, staged_wind) = hook_scope.unwrap_or((state.dyn_base, u64::MAX));
            let unclosed = frames.len() > floor
                && frames[floor..]
                    .iter()
                    .rev()
                    .find(|frame| {
                        !frame_is_grafted(frame)
                            && !matches!(
                                frame,
                                DynFrame::Extent { id, .. } if *id <= staged_wind
                            )
                    })
                    .is_some_and(|frame| {
                        frame.owner_depth() == state.calls.len()
                            && !matches!(frame, DynFrame::Method { .. })
                    });
            if unclosed {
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
    // A deref park inside a cancellation unwind is a cleanup trying to
    // suspend: refuse it with the same typed error as the perform
    // parks, BEFORE any slice is captured (see dispatch_perform). The
    // refusal is an ordinary error at this point, so the perform point's
    // own unwind runs and the extents close normally.
    if crate::vm::scheduler::cancellation_unwind_active() {
        return EvalError::cleanup_suspension_refused("deref");
    }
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
        once_gate: None,
        fiber: crate::vm::scheduler::current_fiber(),
        frames: state.calls.iter().map(CapturedFrame::of).collect(),
        current: CapturedFrame {
            module: state.module.clone(),
            fn_index: state.fn_index,
            locals: state.locals.clone(),
            env: state.env.clone(),
            stack: state.stack.clone(),
            error_envs: state.error_envs.clone(),
            source_id: state.source_id,
            // Re-execute the call site (the pause capture uses the same
            // discipline: the interrupted instruction runs again).
            pc: state.fault_pc,
            call_pc: state.fault_pc,
            decline_token: None,
        },
        dyn_frames: own_frames,
        delimited: true,
        effect_resumable: true,
        values: None,
        // ADR-065: a park slice is not a user `call-cc` capture, so it
        // carries no barrier mark — the invoke-point gate must not
        // refuse a park resume (deref park included).
        boundary: None,
        boundary_frame: None,
        resume_dyn_base: None,
        delivery: None,
        close_state: None,
        seed_fork: None,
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
/// `Handler`/`Unhandler` push and pair the catch-table frame on the SAME
/// dynamic chain the With/End/RestartCase/UnwindProtect/DynamicWind pairs
/// open and close — one chain, one walk, no parallel handler stack.
/// `ClearError` maintains the lexical error-env stack. Push/pop order
/// against `dyn_base` is controller state, untouched here.
fn exec_dynamic<'a>(
    state: &mut RunState<'a>,
    instr: &Instruction,
    engine: &'a dyn EvalEngine,
) -> Result<Outcome<'a>, EvalError> {
    match instr {
        Instruction::Handler(table) => {
            // ADR-087 决定 2: the compiler evaluated every class selector
            // (ordinary value resolution, never compile-time eval) and
            // pushed the values in written order right before this
            // instruction; the install pops them into the frame — BEFORE
            // recording `stack_len`, so a catch truncates to the
            // pre-selector level.
            let class_count = table
                .iter()
                .filter(|(selector, _, _)| matches!(selector, CatchSelector::Class))
                .count();
            let mut classes = Vec::with_capacity(class_count);
            if class_count > 0 {
                if state.stack.len() < class_count {
                    return Err(EvalError::custom("handler class-selector stack underflow"));
                }
                let start = state.stack.len() - class_count;
                classes = state.stack.drain(start..).collect();
                // Typed rejection BEFORE the protected body (ADR-087 决定
                // 2): a selector that is not a class object, or a class
                // outside the kernel Error root, could never match — say
                // so at install instead of installing dead code.
                for class in &classes {
                    if crate::zos::class::class_object_ref(class)
                        .is_none_or(|c| !crate::zos::class::is_error_class(&c))
                    {
                        return Err(crate::special::zos_forms::catch_class_selector_error(class));
                    }
                }
            }
            state.dyn_frames.frames.borrow_mut().push(DynFrame::Catch {
                table: (**table).clone(),
                classes,
                stack_len: state.stack.len(),
                env: state.env.clone(),
                error_depth: state.error_envs.len(),
                owner: state.calls.len(),
            });
        }
        Instruction::Unhandler => {
            // Pairing by activation owner (the end-dynamic-wind pattern):
            // a relative-slice resume re-mounts grafted frames ABOVE the
            // table when the protected body performed and the reinstated
            // suffix carries this Unhandler. Only the innermost CATCH frame
            // owned by THIS activation pairs; foreign frames between it and
            // the chain top are not the table's business.
            let mut frames = state.dyn_frames.frames.borrow_mut();
            let pos = frames
                .iter()
                .enumerate()
                .rposition(|(i, frame)| {
                    i >= state.dyn_base
                        && matches!(
                            frame,
                            DynFrame::Catch { owner, .. } if *owner == state.calls.len()
                        )
                })
                .ok_or_else(|| EvalError::custom("unbalanced handler"))?;
            frames.remove(pos);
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
            let mut clauses: Vec<(String, Value, bool)> = Vec::with_capacity(*n);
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
                    clauses: (**table).clone(),
                    stack_len: state.stack.len(),
                    owner: state.calls.len(),
                    env: state.env.clone(),
                    error_depth: state.error_envs.len(),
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
            // Stateless install fast path: the selector table is
            // validated in place, then the [op, clause] pairs are MOVED
            // off the operand stack straight into the prompt's clause
            // table — no intermediate pair Vec and no Value clones. A
            // refusal still leaves the whole pair window popped (the
            // pre-fast-path contract: the window was drained before the
            // refusal surfaced).
            if let Err(error) = validate_clause_pairs(&state.stack[start..]) {
                state.stack.truncate(start);
                return Err(error);
            }
            let clauses = {
                let mut pairs = state.stack.drain(start..);
                take_clause_table(&mut pairs, *n)
            };
            open_effect_prompt(state, clauses, Vec::new());
        }
        Instruction::EffectHandlerWithStates(boxed) => { let (n, s) = &**boxed;
            // ADR-088 §1.1: the ATOMIC stateful install — ONE dispatch
            // pops the `states` already-evaluated init values (each ran
            // as an ordinary zero-arg call before this instruction) and
            // the `2 × clauses` pair values, then opens the prompt with
            // the activation's state cells minted from those values. No
            // staging opcode and no run-state pending metadata: a
            // fuel/host pause, a continuation transfer, or a jump can
            // never land between the pops or attach the state to a
            // foreign prompt. The compiler emits the plain
            // `[:effect-handler n]` opcode for stateless handlers — this
            // instruction allocates state cells only when it actually
            // runs.
            let (n, s) = (*n, *s);
            let total = 2 * n + s;
            if state.stack.len() < total {
                return Err(EvalError::custom(
                    "effect-handler-with-states stack underflow",
                ));
            }
            let start = state.stack.len() - total;
            // split_off moves both segments out without cloning the
            // Values: the states are the tail (pushed last), the pairs
            // the head of the drained window.
            let state_values: Vec<Value> = state.stack.split_off(start + (2 * n));
            let pair_values: Vec<Value> = state.stack.split_off(start);
            // The same selector validation contract as the stateless
            // install — both windows are already detached, so a refusal
            // surfaces with the stack already popped. The detached pair
            // window moves into the clause table without cloning.
            validate_clause_pairs(&pair_values)?;
            let clauses = take_clause_table(&mut pair_values.into_iter(), n);
            open_effect_prompt(state, clauses, state_values);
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
        Instruction::SetEffectHandlerElse => {
            // ADR-088 §1: attach the `&else` fallback closure to the
            // newest effect handler. Emitted right after
            // `[:effect-handler n]`, mirroring SetEffectHandlerReturn.
            let else_clause = pop_stack(&mut state.stack)?;
            let mut frames = state.dyn_frames.frames.borrow_mut();
            let Some(DynFrame::EffectHandler {
                else_clause: slot, ..
            }) = frames.last_mut()
            else {
                return Err(EvalError::invalid_form(
                    "set-effect-handler-else outside its scope",
                ));
            };
            *slot = Some(else_clause);
        }
        Instruction::SetEffectHandlerOnce(index) => {
            // ADR-088 §1: mark clause `index` of the newest effect
            // handler as `&once` — its slice continuation gets the
            // shared single-consumption gate at dispatch.
            let mut frames = state.dyn_frames.frames.borrow_mut();
            let Some(DynFrame::EffectHandler { clauses, .. }) = frames.last_mut() else {
                return Err(EvalError::invalid_form(
                    "set-effect-handler-once outside its scope",
                ));
            };
            let Some(clause) = clauses.get_mut(*index) else {
                return Err(EvalError::custom(format!(
                    "set-effect-handler-once: clause index {index} out of range"
                )));
            };
            clause.2 = true;
        }
        Instruction::SetEffectHandlerShallow => {
            // ADR-088 §1: declare the newest effect handler shallow.
            let mut frames = state.dyn_frames.frames.borrow_mut();
            let Some(DynFrame::EffectHandler { shallow, .. }) = frames.last_mut() else {
                return Err(EvalError::invalid_form(
                    "set-effect-handler-shallow outside its scope",
                ));
            };
            *shallow = true;
        }
        Instruction::RunEffectHandlerReturn => {
            let Some(index) = state.dyn_frames.frames.borrow().iter().rposition(|frame| {
                matches!(frame, DynFrame::EffectHandler { active: true, result_armed: true, body_depth, .. }
                    if *body_depth <= state.calls.len())
            }) else {
                return Err(EvalError::invalid_form(
                    "run-effect-handler-return outside its scope",
                ));
            };
            let (return_clause, shallow_hit) = match &state.dyn_frames.frames.borrow()[index] {
                DynFrame::EffectHandler {
                    return_clause,
                    shallow_hit,
                    ..
                } => (return_clause.clone(), *shallow_hit),
                _ => (None, false),
            };
            // ADR-088 §1: a shallow handler hit unloads its &result
            // adapter together with its dispatch eligibility — the
            // completion passes through unchanged (identity), never
            // through the adapter.
            let identity = shallow_hit || return_clause.is_none();
            let return_clause = match (return_clause, identity) {
                (Some(clause), false) => clause,
                // The [:call 1] after Run needs a callable on the stack;
                // the unloaded case passes one that hands the value back.
                (Some(_), true) | (None, true) => Value::NativeFunction(Arc::new(
                    crate::value::NativeFn::new("%effect-identity", |args: &[Value], _| {
                        Ok(args.first().cloned().unwrap_or(Value::Nil))
                    }),
                )),
                (None, false) => {
                    return Err(EvalError::invalid_form("missing effect return clause"));
                }
            };
            let value = pop_stack(&mut state.stack)?;
            // ADR-088 §1.1 (P3): stage the owning prompt's state view for
            // the IMMEDIATELY following adapter `[:call]` — identity
            // (module address, fn_index) and the expected entry depth ride
            // along, so only the real adapter consumes it (fail-closed
            // otherwise). Zero-state frames arm nothing.
            state.pending_state_fill = match &state.dyn_frames.frames.borrow()[index] {
                DynFrame::EffectHandler {
                    state_identity,
                    states,
                    ..
                } if !states.is_empty() => {
                    // The EXECUTING activation (the one running Run and the
                    // adapter's [:call]) — not the outer caller frame.
                    let owner_module = Arc::as_ptr(&state.module) as usize;
                    let owner_fn_index = state.fn_index;
                    let owner_calls_len = state.calls.len();
                    // The Run's post-fetch pc IS the adapter's [:call 1]
                    // instruction pc; the consumer compares state.fault_pc.
                    let expected_call_pc = state.pc;
                    Some(PendingStateFill {
                        owner_module,
                        owner_fn_index,
                        owner_calls_len,
                        expected_call_pc,
                        state_identity: *state_identity,
                        states: states.clone(),
                    })
                }
                _ => None,
            };
            if let Some(DynFrame::EffectHandler {
                active,
                result_armed,
                ..
            }) = state.dyn_frames.frames.borrow_mut().get_mut(index)
            {
                *active = false;
                *result_armed = false;
            }
            state.stack.push(return_clause);
            state.stack.push(value);
        }
        Instruction::EndEffectHandlerReturn => {
            let Some(index) = state.dyn_frames.frames.borrow().iter().rposition(|frame| {
                matches!(frame, DynFrame::EffectHandler { result_armed: false, body_depth, .. }
                    if *body_depth <= state.calls.len())
            }) else {
                return Err(EvalError::invalid_form(
                    "end-effect-handler-return outside its scope",
                ));
            };
            if let Some(DynFrame::EffectHandler {
                active,
                result_armed,
                ..
            }) = state.dyn_frames.frames.borrow_mut().get_mut(index)
            {
                *active = true;
                *result_armed = true;
            }
        }
        Instruction::EndEffectHandler => {
            // ADR-088 §4.1 dynamic-frame pairing: the opener is the handle
            // form's OWN prompt — the innermost EffectHandler frame whose
            // owner pairs with the holder's depth and whose dispatch is
            // active, never anything below `dyn_base` (an outer
            // activation's handler). A grafted frame whose owner pairs is
            // the prompt this very handle form opened (re-mounted by a
            // resume); a clause-installed inner handler carries a foreign
            // owner and never pairs. Valid intervening dynamic frames may
            // sit above the opener (an inner handler that completed through
            // the adapter path, Layer increments): select by proof, then
            // remove exactly the opener — no truncation past it (removal
            // past a grafted frame is the unwind's business).
            let opener = {
                let frames = state.dyn_frames.frames.borrow();
                frames.iter().rposition(|frame| {
                    matches!(frame, DynFrame::EffectHandler { active: true, owner, .. }
                        if *owner == state.calls.len())
                })
            };
            let Some(pos) = opener.filter(|pos| *pos >= state.dyn_base) else {
                return Err(EvalError::invalid_form(
                    "end-effect-handler outside its scope",
                ));
            };
            state.dyn_frames.frames.borrow_mut().remove(pos);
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
            // ADR-088 §2: resolve the operation head first — the
            // type/arity refusals happen BEFORE the stack is disturbed.
            let (op, args) = {
                let (op, args) = resolve_perform_op(
                    state.stack[start].clone(),
                    state.stack[start + 1..].to_vec(),
                )?;
                state.stack.drain(start..);
                (op, args)
            };
            // The dispatch itself is shared verbatim with the S2 function
            // route (`#'perform` through the in-frame call/apply
            // dispatch, 方案 A #622): only the operand source differs
            // (this arm reads the stack; the function route receives
            // evaluated values) and the slice's resume pc — the compiled
            // perform sits just before the [:deliver-pending] site 1,
            // a perform called through the call face resumes after its own call site.
            return dispatch_perform(
                state,
                engine,
                crate::error::PerformRequest {
                    op,
                    args,
                    span: crate::error::SpanContext::DUMMY,
                    root_consult: false,
                    mode: crate::error::DeliveryMode::Perform,
                },
                1,
                RequestFace::Instruction,
            );
        }
        Instruction::DeliverPending => {
            // ADR-043 S1: a delivery site. With a parked target:
            // transfer the stack top into it — site 1 hands a clause
            // value to the handle exit parked by THAT dispatch, site 2
            // hands a resumed slice's body value to the resume caller /
            // owning prompt. Empty pending = the no-perform normal path:
            // a no-op, the value stays for the following Return /
            // EndEffectHandler.
            //
            // ADR-088 §4.1 pending ownership. A site 1
            // `[:deliver-pending]` is the one emitted immediately after a
            // `[:perform]`: the clause's Return there must hand its value
            // to the exit parked by THAT dispatch — even when an inner,
            // now-deactivated prompt still sits in the chain (a
            // depth-derived "site prompt" picks the inner one and sends
            // the value down the wrong handler's close). The exit carries
            // the exact site (module address, fn index, pc) and the
            // selected prompt's activation, so a recursive re-entry at
            // the same bytecode site cannot consume a different
            // activation's exit. The site is searched THROUGH the stack,
            // innermost last-parked first: a grafted prompt's exit can
            // sit below the caller rest its own clause resumed through.
            //
            // A body end (site 2) keeps the activation/body-depth rule:
            // a resumed body that skips site 1 must still let its OWNING
            // prompt take the pending off the LIFO top. An untagged
            // pending stays consumable anywhere (legacy whole-
            // continuation behavior). `exit_only` entries answer a clause
            // Return only and are stepped over here — the resumed body's
            // normal completion belongs to the caller rest above them.
            let current_site = DeliverySite {
                module: Arc::as_ptr(&state.module) as usize,
                fn_index: state.fn_index,
                pc: state.fault_pc,
            };
            let is_site1 = state.fault_pc > 0
                && matches!(
                    state
                        .module
                        .functions
                        .get(state.fn_index)
                        .and_then(|function| function.code.get(state.fault_pc - 1)),
                    Some(Instruction::Perform(_))
                );
            let selected = if is_site1 {
                state
                    .pending_resumes
                    .iter()
                    .rposition(|pending| pending.site == Some(current_site))
            } else {
                state
                    .pending_resumes
                    .iter()
                    .rposition(|pending| !pending.exit_only)
                    .filter(|index| pending_owned_by_prompt(&state, &state.pending_resumes[*index]))
            };
            if let Some(index) = selected {
                effect_pending_pop();
                let pending = state.pending_resumes.remove(index);
                let value = pop_stack(&mut state.stack)?;
                let Some(continuation) = pending.continuation else {
                    return Err(s1_handle_exit_refusal());
                };
                return Err(EvalError::continuation_transfer(continuation, value));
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
            // and dispatch. A compiled callee runs IN-FRAME — the same
            // face call/apply dispatch uses — so a perform inside the
            // callee sees the caller's frame chain and its handle exit
            // stays reachable. A delimited-continuation callee raises the
            // transfer with the caller's rest captured HERE (the stack is
            // already the post-call shape), so the slice's body value
            // flows back as the call's result instead of replacing the
            // whole call site (ADR-088 §3's `(multiple-value-call #'resume
            // producer)` pass-through; same channel as exec_call).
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
            if let Value::Function(f) = &callable {
                if let Some(closure) = f.compiled.as_ref() {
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
                    let arg_count = match &args_value {
                        Value::Vector(v) => v.len(),
                        Value::List(l, _) => l.len(),
                        _ => 0,
                    };
                    let mut next_locals = Vec::new();
                    bind_locals_iter(
                        target,
                        &closure.captures,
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
                        env: f.env.clone(),
                        source_id: next_source,
                        depth: depth_guard,
                        decline_token: None,
                    });
                }
            }
            match call_value(callable, args, engine) {
                Err(EvalError::ContinuationTransfer {
                    mut continuation,
                    value,
                    pending: None,
                    span,
                }) if continuation.delimited => {
                    // ADR-088 §4.1: stamp the resume call point's current
                    // evidence root (see dispatch_call_invoke).
                    (*continuation).resume_dyn_base =
                        Some(state.dyn_frames.frames.borrow().clone());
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
                    state.stack.push(value);
                }
            }
        }
        Instruction::UnwindProtect(cleanup_fns) => {
            state.dyn_frames.frames.borrow_mut().push(DynFrame::Extent {
                id: next_wind_id(),
                owner: state.calls.len(),
                payload: ExtentPayload::Cleanups {
                    cleanup_fns: (**cleanup_fns).clone(),
                    release: Rc::new(ExtentRelease::new()),
                },
            });
        }
        Instruction::EndUnwindProtect => {
            let mut frames = state.dyn_frames.frames.borrow_mut();
            if frames.len() <= state.dyn_base
                || !matches!(
                    frames.last(),
                    Some(DynFrame::Extent {
                        id: _,
                        owner,
                        payload: ExtentPayload::Cleanups { .. },
                    }) if *owner == state.calls.len()
                )
            {
                return Err(EvalError::invalid_form(
                    "end-unwind-protect outside its scope",
                ));
            }
            let (cleanup_fns, release) = match frames.pop() {
                Some(DynFrame::Extent {
                    payload:
                        ExtentPayload::Cleanups {
                            cleanup_fns,
                            release,
                        },
                    ..
                }) => (cleanup_fns, release),
                other => {
                    return Err(EvalError::custom(format!(
                        "unbalanced end-unwind-protect (found {other:?})"
                    )));
                }
            };
            drop(frames);
            // ADR-063: the cleanup set runs at most once per activation.
            // The discharge is the SAME shared release token a policy
            // extent consumes — every copy of the activation (a snapshot
            // re-entered inside a reentrant cleanup included) sees it, so
            // no side table is needed. A frame reinstated by a
            // continuation re-entry is already discharged — the normal
            // exit pops it without re-running.
            // The discharge right is claimed ATOMICALLY before the
            // cleanup enters (the shared `consume_once` protocol): a
            // reentrant hook that re-enters a captured copy of this
            // activation can never run the set twice.
            if !release.consume_once() {
                return Ok(Outcome::Continue);
            }
            // Cleanups run on the normal-body exit too, all of
            // them; a failing cleanup never skips the rest.
            //
            // ADR-050 §3: the body's multiple-values delivery survives
            // the cleanup. A cleanup closure is invoked through
            // `call_value`, whose entry clears the values register
            // (ADR-050 §3), so the body's delivery is captured before
            // the cleanups and restored after them. This is the SAME
            // discipline the AST face's shared cleanup helper applies
            // (special/condition.rs run_cleanup_forms) — the two faces
            // must not disagree on whether a protected form keeps its
            // delivery across the cleanup.
            let carried = crate::mvalues::peek();
            let result = run_cleanup_fns(
                &state.module,
                &cleanup_fns,
                &mut state.locals,
                &state.env,
                engine,
            );
            match carried {
                Some(values) => crate::mvalues::set((*values).clone()),
                None => crate::mvalues::clear(),
            }
            if let Some(e) = result {
                crate::mvalues::clear();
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
            state.dyn_frames.frames.borrow_mut().push(DynFrame::Extent {
                id: next_wind_id(),
                owner: state.calls.len(),
                // The legacy dynamic-wind cell: `:each-exit` × `:allow`
                // with no release token.
                payload: ExtentPayload::Hooks {
                    before,
                    after,
                    policy: None,
                },
            });
            state.stack.push(thunk);
        }
        Instruction::WithExtent(cleanup, reentry) => {
            // Stack: [before, after] — `after` on top (both possibly
            // `nil`, ADR-088 §5.1). The body follows INLINE and
            // `EndDynamicWind` closes the extent.
            if state.stack.len() < 2 {
                return Err(EvalError::custom("with-extent stack underflow"));
            }
            let after = state.stack.pop().unwrap();
            let before = state.stack.pop().unwrap();
            let policy = ExtentPolicy {
                cleanup: *cleanup,
                reentry: *reentry,
                release: Rc::new(ExtentRelease::new()),
            };
            // Before INSTALL: an illegal policy combination is refused
            // here — the body and every hook stay untouched.
            if !policy.installable() {
                return Err(EvalError::invalid_extent_option_combination(format!(
                    ":cleanup :{} may not combine with :reentry :{}",
                    cleanup.keyword(),
                    reentry.keyword()
                )));
            }
            // `before` runs while no extent exists yet — same rule as
            // dynamic-wind; `nil` means the form declared no entry hook.
            if before != Value::Nil {
                call_value(before.clone(), Vec::new(), engine)?;
            }
            state.dyn_frames.frames.borrow_mut().push(DynFrame::Extent {
                id: next_wind_id(),
                owner: state.calls.len(),
                payload: ExtentPayload::Hooks {
                    before,
                    after,
                    policy: Some(policy),
                },
            });
        }
        Instruction::EndDynamicWind => {
            let mut frames = state.dyn_frames.frames.borrow_mut();
            // ADR-088 §4.1: a relative-slice resume grafts the resume call
            // point's chain onto the captured body chain, so the clause's
            // own extents can sit ABOVE the extent this form is closing.
            // The pairing is by activation owner depth — the innermost
            // HOOK extent owned by THIS frame, above the dyn base — not
            // by chain-top position; the owner check still pins the
            // extent to its opening activation. An unwind-protect's
            // cleanup extent never pairs with `end-dynamic-wind`.
            let pos = frames
                .iter()
                .enumerate()
                .rposition(|(i, frame)| {
                    i >= state.dyn_base
                        && matches!(
                            frame,
                            DynFrame::Extent {
                                id: _,
                                owner,
                                payload: ExtentPayload::Hooks { .. },
                            } if *owner == state.calls.len()
                        )
                })
                .ok_or_else(|| EvalError::invalid_form("end-dynamic-wind outside its scope"))?;
            let (after, policy) = match frames.remove(pos) {
                DynFrame::Extent {
                    payload: ExtentPayload::Hooks { after, policy, .. },
                    ..
                } => (after, policy),
                other => {
                    return Err(EvalError::custom(format!(
                        "unbalanced end-dynamic-wind (found {other:?})"
                    )));
                }
            };
            drop(frames);
            // The body's value is already on the operand stack. ADR-088
            // §5.1: the real exit consumes the release token BEFORE the
            // exit hook, so a hook failure or a re-entry can never run
            // it twice; an already-discharged `:once` token skips the
            // hook entirely. The legacy cell (no policy) always runs.
            let run = policy.as_ref().is_none_or(|p| p.consume_for_exit())
                // ADR-088 §5.1: a policy extent's absent exit hook is
                // `nil` and runs nothing; the legacy dynamic-wind keeps
                // its established parameter error (calling `nil`).
                && (policy.is_none() || after != Value::Nil);
            if run {
                // ADR-088 §5.1: the exit hook runs as an ORDINARY frame on
                // THIS loop's chain — the nested `call_value` route gave it
                // a fresh chain, so a `perform` inside it could not reach
                // the enclosing prompt's handle exit (ADR-043 S1). The
                // body's operand stack survives in the pushed caller frame
                // and the multiple-values delivery is restored on return.
                match prepare_hook_call(&after, engine)? {
                    Some(call) => {
                        state.hooks.push(HookFrame {
                            caller_depth: state.calls.len(),
                            values: crate::mvalues::peek(),
                            unwind: None,
                            chain_len: state.dyn_frames.frames.borrow().len(),
                            staged_wind: wind_seq_now(),
                            _hook: state.dyn_frames.exit_hook_enter(),
                        });
                        crate::mvalues::clear();
                        return Ok(Outcome::Call {
                            module: call.module,
                            fn_index: call.fn_index,
                            locals: call.locals,
                            env: call.env,
                            source_id: call.source_id,
                            depth: call.depth,
                            decline_token: None,
                        });
                    }
                    // A native (or interpreted) hook keeps the established
                    // ADR-043 S1 typed boundary: `after` runs outside the
                    // extent, so its errors are ordinary errors too.
                    None => {
                        call_value(after, Vec::new(), engine)?;
                    }
                }
            }
        }
        Instruction::LayerBegin(op) => {
            // or `nil` under the compiler's `:mask-all` barrier constant.
            let ids = pop_stack(&mut state.stack)?;
            let frame = match op {
                crate::vm::types::LayerOp::Activate => crate::zos::layer::LayerFrame::Activate {
                    ids: layer_ids(&ids, "with-layers")?,
                },
                crate::vm::types::LayerOp::Mask => crate::zos::layer::LayerFrame::Mask {
                    ids: layer_ids(&ids, "without-layers")?,
                },
                crate::vm::types::LayerOp::MaskAll => crate::zos::layer::LayerFrame::MaskAll,
            };
            // The increment lives IN the dyn-frame chain (the payload
            // rides the frame): one storage, and snapshot / re-entry
            // fold / unwind all work through the existing machinery.
            state.dyn_frames.frames.borrow_mut().push(DynFrame::Layer {
                owner: state.calls.len(),
                frame,
            });
        }
        Instruction::LayerEnd => {
            let mut frames = state.dyn_frames.frames.borrow_mut();
            if frames.len() <= state.dyn_base
                || !matches!(frames.last(), Some(DynFrame::Layer { owner, .. }) if *owner == state.calls.len())
            {
                return Err(EvalError::invalid_form("layer-end outside its scope"));
            }
            match frames.pop() {
                Some(DynFrame::Layer { .. }) => {}
                other => {
                    return Err(EvalError::custom(format!(
                        "unbalanced layer-end (found {other:?})"
                    )));
                }
            }
        }
        Instruction::ExtractResume(boxed) => { let (cont_local, states) = &**boxed;
            // ADR-088 §1.1: the VALUE-POSITION reference of the
            // clause-local `resume` fn slot (`#'resume`). Loads the raw
            // `%effect-k` continuation and mints the extracted handle: a
            // continuation clone that SHARES every captured segment and
            // the `&once` gate but carries its OWN state seed — the
            // (identity, cell) snapshot of the state descriptor locals at
            // THIS reference point, frozen into fresh private cells so
            // later mutations never leak into the seed. Every call of
            // the handle forks independent branch cells from the seed
            // (compose_relative_chain); the raw continuation keeps
            // forking live at its call points. Allocation is the seed
            // only — no captured frame is cloned.
            // The cont rides the clause fn's `%effect-k` PARAMETER — an
            // Inline local until some nested closure captures it (then
            // Shared) — so both slot shapes carry the raw continuation.
            let cont_error =
                || EvalError::custom("extract-resume cont local must hold a continuation");
            let raw = match state.locals.get(*cont_local) {
                Some(LocalSlot::Shared(cell)) => match &*cell.borrow() {
                    BindingCell::Bound(Value::Continuation(cont)) => cont.clone(),
                    _ => return Err(cont_error()),
                },
                Some(LocalSlot::Inline(cell)) => match cell {
                    BindingCell::Bound(Value::Continuation(cont)) => cont.clone(),
                    _ => return Err(cont_error()),
                },
                _ => return Err(cont_error()),
            };
            let mut values: Vec<(u32, Gc<RefCell<BindingCell>>)> = Vec::with_capacity(states.len());
            let mut source_identity: Option<u64> = None;
            for (slot, local) in states.iter() {
                let cell = match state.locals.get(*local) {
                    Some(LocalSlot::Shared(cell)) => cell.clone(),
                    _ => {
                        return Err(EvalError::custom(
                            "extract-resume state local must be a shared descriptor cell",
                        ));
                    }
                };
                let identity = match &*cell.borrow() {
                    BindingCell::State { identity, .. } => *identity,
                    _ => {
                        return Err(EvalError::custom(
                            "extract-resume state local must hold a state descriptor",
                        ));
                    }
                };
                match source_identity {
                    Some(first) if first != identity => {
                        return Err(EvalError::custom(
                            "extract-resume state descriptors span two state contexts",
                        ));
                    }
                    Some(_) => {}
                    None => source_identity = Some(identity),
                }
                // The seed freezes the CURRENTLY VISIBLE state at this
                // reference point — the same resolution StateLoad uses
                // (the descriptor's identity selects the owning prompt's
                // frame, its derived mapping the branch cell). Reading
                // the descriptor's origin here would freeze the
                // activation slot even inside a re-mounted branch, and a
                // closure called outside any extent correctly falls
                // back to that origin.
                let frozen = resolve_state_slot(&state, *local, |resolved| {
                    Ok(match &*resolved.borrow() {
                        BindingCell::Bound(value) => value.clone(),
                        _ => Value::Nil,
                    })
                })?;
                values.push((*slot, Gc::new(RefCell::new(BindingCell::Bound(frozen)))));
            }
            let extracted = Continuation {
                seed_fork: source_identity.map(|source_identity| crate::vm::types::SeedFork {
                    source_identity,
                    values,
                }),
                ..(*raw).clone()
            };
            state.stack.push(Value::Continuation(Gc::new(extracted)));
        }
        Instruction::StateLoad(local) => {
            let value = resolve_state_slot(&state, *local, |cell| cell.borrow().read(engine))?;
            state.stack.push(value);
        }
        Instruction::StateStore(local) => {
            // zc-set treats the store as an expression: the RHS stays
            // the sequence's value — the same peek-and-clone protocol
            // SetLocal/StoreCapture use (never pop_stack).
            let value = state
                .stack
                .last()
                .cloned()
                .ok_or_else(|| EvalError::custom("store on empty stack"))?;
            resolve_state_slot(&state, *local, |cell| {
                cell.borrow_mut().assign_capture(value, engine)
            })?;
        }
        // See exec_stack_ops: the controller routes by family.
        _ => unreachable!("instruction routed to the wrong family"),
    }
    Ok(Outcome::Continue)
}

/// ADR-088 §2: validate the `[op, clause, ...]` pair table in place, in
/// written order. A clause selector is an exact identity — a symbol, a
/// keyword, a `make-effect` lexical label, or a ZOS instance under the
/// kernel `Effect` root — or a class object, which selects by its stable
/// class identity. An ordinary ZOS instance (one OUTSIDE the effect
/// family) is an EVENT payload, never a rule: it cannot select a clause.
/// Two selectors carrying ONE identity are a duplicate-effect-clause
/// refusal; the secondary position names the FIRST clause.
fn validate_clause_pairs(pair_values: &[Value]) -> Result<(), EvalError> {
    for (index, pair) in pair_values.as_chunks::<2>().0.iter().enumerate() {
        let op = &pair[0];
        if !is_clause_selector(op) {
            return Err(EvalError::invalid_form(format!(
                "invalid-effect-id: {} cannot be a clause selector (a symbol, a keyword, an instance of the kernel Effect root, or a class object)",
                crate::zos::object::value_short(op)
            )));
        }
        // The selectors earlier in written order sit at stride 2 from
        // the window head; the step-by position IS their clause index.
        if let Some(first) = pair_values[..2 * index]
            .iter()
            .step_by(2)
            .position(|key| same_clause_selector(key, op))
        {
            return Err(duplicate_clause_refusal(op, first, index));
        }
    }
    Ok(())
}

/// Move the validated `[op, clause, ...]` window into the prompt's
/// clause table in written order — each op and clause closure moves
/// from its source (the operand stack or the detached pair window)
/// straight into its single clause slot, with no intermediate pair
/// buffer and no Value clones; `&once` flags default to false until
/// `[:set-effect-handler-once]` arms them.
fn take_clause_table(
    pairs: &mut impl Iterator<Item = Value>,
    clause_count: usize,
) -> Vec<(Value, Value, bool)> {
    let mut clauses = Vec::with_capacity(clause_count);
    for _ in 0..clause_count {
        let op = pairs.next().expect("validated even pair window");
        let clause = pairs.next().expect("validated even pair window");
        clauses.push((op, clause, false));
    }
    clauses
}

/// ADR-088 §1.1: the shared install tail of `[:effect-handler n]` and the
/// atomic `[:effect-handler-with-states clauses states]` — pushes the
/// prompt frame over an already-validated clause table and mints the
/// activation's state cells from the already-evaluated init values.
///
/// Zero-state fast path: a prompt with no declared `&state` mints no
/// state identity and no state cells — the state table stays an empty
/// Vec (no heap allocation) and the state view is never staged, filled,
/// forked, seeded or snapshotted. State identity 0 can never collide
/// with a real descriptor identity (every minted identity is ≥ 1), so
/// `StateLoad`/`StateStore` resolution and the dispatcher's
/// state-locals fill behave exactly as with a minted identity.
fn open_effect_prompt(
    state: &mut RunState<'_>,
    clauses: Vec<(Value, Value, bool)>,
    state_values: Vec<Value>,
) {
    let (state_identity, states) = if state_values.is_empty() {
        (0, Vec::new())
    } else {
        (
            next_prompt_activation(),
            state_values
                .into_iter()
                .map(|value| Gc::new(RefCell::new(BindingCell::Bound(value))))
                .collect(),
        )
    };
    state
        .dyn_frames
        .frames
        .borrow_mut()
        .push(DynFrame::EffectHandler {
            clauses,
            active: true,
            return_clause: None,
            else_clause: None,
            shallow: false,
            shallow_hit: false,
            grafted: false,
            is_root_io_consult: false,
            result_armed: true,
            activation: next_prompt_activation(),
            state_identity,
            states,
            derived: Vec::new(),
            owner: state.calls.len(),
            body_depth: state.calls.len() + 1,
            env: state.env.clone(),
            exit: None,
        });
}

/// ADR-088 §2: the values a clause selector may carry. The identity
/// categories are a symbol, a keyword, a `make-effect` lexical label
/// and a ZOS instance under the kernel `Effect` root — the exact
/// identities the dispatch walk matches — plus a class object, which
/// selects by its stable class identity. An ordinary object — a ZOS
/// instance outside the effect family, a number, a string — is an
/// EVENT payload, never a rule, and cannot select a clause.
fn is_clause_selector(key: &Value) -> bool {
    match key {
        Value::Symbol(_) | Value::Keyword(_) => true,
        Value::Object(_) => {
            crate::zos::class::class_object_ref(key).is_some()
                || crate::zos::class::effect_instance_class(key).is_some()
        }
        _ => false,
    }
}

/// ADR-088 §2: whether two clause selectors carry ONE identity.
///
/// The rule is the SAME exact equality the dispatch walk uses
/// (`key == op`): a symbol, a keyword, a `make-effect` label and a
/// legal ZOS instance compare by their own value identity — two
/// aliases of ONE label are the same identity, two labels minted with
/// the same diagnostic name are different identities, and an instance
/// matches only that one instance.
///
/// The ONE exception: two CLASS selectors. A class object is a rule
/// about a class, not about an object, so two class objects of the
/// same class are the same rule even when they are two distinct
/// objects — they compare by the stable class identity
/// (`same_class_identity`), never by the class object's own identity.
fn same_clause_selector(a: &Value, b: &Value) -> bool {
    match (
        crate::zos::class::class_object_ref(a),
        crate::zos::class::class_object_ref(b),
    ) {
        (Some(ca), Some(cb)) => crate::zos::class::same_class_identity(&ca, &cb),
        _ => a == b,
    }
}

/// The duplicate-effect-clause refusal for two selectors carrying one
/// identity (ADR-088 §2: "重复精确身份或重复类身份报
/// duplicate-effect-clause，次要位置指向首个子句").
///
/// The runtime refusal keeps the pre-existing machinery: an
/// `EvalError::custom` whose message carries the `duplicate-effect-clause`
/// category prefix and names BOTH clause positions (the first and the
/// secondary). The catch category therefore stays `error` (R-ERR-05's
/// closed seven-name list), exactly as the class-duplicate refusal
/// behaved before this change.
///
/// The install sees EVALUATED values, not syntax nodes: the wire's
/// `[:effect-handler n]` carries a clause COUNT and never a per-selector
/// source position, so the runtime refusal can name the first clause
/// but cannot attach its span. The compile-time path
/// (`zc-check-duplicate-op` → `zc-fail-at-assoc`) is the mechanism that
/// fills BOTH positions — main span at the second op, associated span
/// at the first — and it covers every LITERAL selector.
fn duplicate_clause_refusal(key: &Value, first: usize, second: usize) -> EvalError {
    let described = match key {
        Value::Symbol(name) => format!("the symbol {name}"),
        Value::Keyword(name) => format!("the keyword :{name}"),
        Value::Object(_) => {
            if let Some(class) = crate::zos::class::class_object_ref(key) {
                format!("class {}", class.name)
            } else if crate::zos::class::is_lexical_effect_tag(key) {
                "the lexical label".to_string()
            } else {
                format!("the instance {}", crate::zos::object::value_short(key))
            }
        }
        other => crate::zos::object::value_short(other),
    };
    EvalError::custom(format!(
        "duplicate-effect-clause: {described} is selected by clause {first} and clause {second}"
    ))
}

/// ADR-088 §1.1: resolve the state slot whose descriptor lives at `local`
/// and apply `op` to the resolved cell. Resolution walks the dynamic chain
/// innermost-first: a frame carrying the descriptor's `state_identity`
/// serves its own cell; a forked frame's `derived` mapping (source
/// identity + slot) serves the branch cell — folded over the fork's
/// effective ancestors, never carrying siblings; a full miss falls back to
/// the descriptor's `origin` cell — the closure's own original slot, alive
/// as long as the closure.
fn resolve_state_slot<T>(
    state: &RunState<'_>,
    local: usize,
    op: impl FnOnce(&Gc<RefCell<BindingCell>>) -> Result<T, EvalError>,
) -> Result<T, EvalError> {
    let shared = match state.locals.get(local) {
        Some(LocalSlot::Shared(cell)) => cell.clone(),
        Some(LocalSlot::Inline(_)) | None => {
            return Err(EvalError::custom(
                "state slot local must be a shared descriptor cell",
            ));
        }
    };
    let (identity, slot, origin) = match &*shared.borrow() {
        BindingCell::State { identity, slot, origin } => (*identity, *slot, origin.clone()),
        _ => {
            return Err(EvalError::custom(
                "state slot local must hold a state descriptor",
            ));
        }
    };
    let chain = state.dyn_frames.frames.borrow();
    let mut resolved: Option<Gc<RefCell<BindingCell>>> = None;
    for frame in chain.iter().rev() {
        let DynFrame::EffectHandler {
            state_identity,
            states,
            derived,
            ..
        } = frame
        else {
            continue;
        };
        if *state_identity == identity {
            if let Some(cell) = states.get(slot as usize) {
                resolved = Some(cell.clone());
                break;
            }
        }
        if let Some((_, cell)) = derived.iter().find(|(key, _)| *key == (identity, slot)) {
            resolved = Some(cell.clone());
            break;
        }
    }
    drop(chain);
    op(resolved.as_ref().unwrap_or(&origin))
}

/// ADR-088 §1.1: the dispatcher's state-view handoff — fill the clause
/// record's declared `state_locals` with descriptors for THIS call's
/// matched prompt. Called from the clause-invocation tail (and the &result
/// adapter site) with the OWNING frame in hand — never a chain walk — so
/// an inner stateless prompt can never shadow the outer state clause that
/// actually matched, and `&result` keeps its prompt's view even when it
/// runs outside the prompt extent.
/// ADR-088 §1.1 (P3): the staged prompt state view consumption shared by
/// the two compiled-call faces — the direct `[:call]` fast path (the
/// RunEffectHandlerReturn adapter's actual route) and the
/// call/apply branch. The staged view is kept only when the EXECUTING
/// activation (state.module/state.fn_index, the Run and this call share
/// it) and the expected `[:call 1]` pc (the Run's post-fetch pc, compared
/// against `state.fault_pc`) both match — any dispatch/resume/cancel in
/// between, or a different call site of the same function, cannot hand
/// the view to another `state_locals` function (fail-closed typed
/// refusal, never a stale or nearest-name fill). Zero-state callees
/// return at constant cost.
fn consume_staged_state_locals(
    state: &mut RunState<'_>,
    target: &FunctionRecord,
    next_locals: &mut [LocalSlot],
) -> Result<(), EvalError> {
    if target.state_locals.is_empty() {
        return Ok(());
    }
    let staged = state.pending_state_fill.take();
    let owner_ok = staged.as_ref().is_some_and(|staged| {
        Arc::as_ptr(&state.module) as usize == staged.owner_module
            && state.fn_index == staged.owner_fn_index
            && state.calls.len() == staged.owner_calls_len
            && state.fault_pc == staged.expected_call_pc
    });
    match (staged, owner_ok) {
        (Some(staged), true) => {
            fill_state_locals(next_locals, target, staged.state_identity, &staged.states)
        }
        _ => Err(EvalError::custom(
            "internal: state_locals callee entered without its prompt's staged state view",
        )),
    }
}

pub(crate) fn fill_state_locals(
    locals: &mut [LocalSlot],
    record: &FunctionRecord,
    state_identity: u64,
    states: &[Gc<RefCell<BindingCell>>],
) -> Result<(), EvalError> {
    for (slot, index) in record.state_locals.iter().enumerate() {
        let index = *index as usize;
        let origin = states.get(slot).ok_or_else(|| {
            EvalError::custom("clause state_locals exceed the prompt's state table")
        })?;
        let Some(local) = locals.get_mut(index) else {
            return Err(EvalError::custom("state local index out of range"));
        };
        *local = LocalSlot::Shared(Gc::new(RefCell::new(BindingCell::State {
            identity: state_identity,
            slot: slot as u32,
            origin: origin.clone(),
        })));
    }
    Ok(())
}

/// The evaluated layer list of `with-layers` / `without-layers`: a vector
/// of layer values, each resolved to its interned layer identity.
fn layer_ids(value: &Value, form: &str) -> Result<Vec<u32>, EvalError> {
    let Value::Vector(items) = value else {
        return Err(EvalError::type_error(
            "vector",
            format!(
                "{form}: layer list must be a vector of layers, got {}",
                value.value_type()
            ),
        ));
    };
    items
        .iter()
        .map(crate::zos::layer::LayerObject::layer_id)
        .collect()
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
                .push(install_macro_function((**name).clone(), value, &state.env)?);
        }
        Instruction::MacroRules(name) => {
            let rules = pop_stack(&mut state.stack)?;
            install_rules(&[Value::Symbol((**name).clone()), rules], state.env.clone())?;
            state.stack.push(
                state
                    .env
                    .get_fn(name)
                    .ok_or_else(|| EvalError::custom("installed macro missing"))?,
            );
        }
        Instruction::Module => {
            let payload = pop_stack(&mut state.stack)?;
            let name = pop_stack(&mut state.stack)?;
            let body = pop_stack(&mut state.stack)?;
            state
                .stack
                .push(install_module(name, payload, body, engine, None)?);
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
        Instruction::AttachBindingDoc(boxed) => { let (name, idx) = &**boxed;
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
        Instruction::AttachNameDoc(boxed) => { let (name, idx) = &**boxed;
            let doc = state.module.docs[*idx].clone();
            if let Some(value) = state
                .env
                .get_fn(name)
                .or_else(|| state.env.get(name))
                .or_else(|| {
                    // ADR-098 决定 3: no engine-root fallback inside a
                    // module scope — the requiring scope's private
                    // bindings stay out.
                    if state.env.in_module_scope() {
                        None
                    } else {
                        engine.env().get_fn(name)
                    }
                })
                .or_else(|| {
                    if state.env.in_module_scope() {
                        None
                    } else {
                        engine.env().get(name)
                    }
                })
            {
                crate::doc::set_value_documentation(&value, Some(doc));
            }
        }
        Instruction::AttachClassDoc(boxed) => { let (class_doc, slot_docs) = &**boxed;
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
            let payload = pop_stack(&mut state.stack)?;
            let name = pop_stack(&mut state.stack)?;
            let body = pop_stack(&mut state.stack)?;
            let doc = Some(state.module.docs[*idx].clone());
            state
                .stack
                .push(install_module(name, payload, body, engine, doc)?);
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
                        &forms, &None, span, &state.env, engine, None,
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
                        &forms, migrations, &None, span, &state.env, engine, None,
                    )?
                    .into_value(),
                );
            } else if *n == 2 || *n == 3 {
                // ADR-093 L1, the VM face: the compiler compiled every
                // `Where` predicate form of the slot `:type`s into a
                // zero-arg factory under the DEFINING scope (a
                // `let`-local a predicate reads is a compiled register,
                // not an `Env` binding, so the raw form cannot be
                // re-evaluated here). The factories were pushed BEFORE
                // the constant (before the migration map on the
                // update-class variant): materialize each predicate by
                // calling its factory once — the predicate itself never
                // runs at the capture point.
                let factories_value = pop_stack(&mut state.stack)?;
                let mut factories = predicate_factories(factories_value)?;
                if *n == 2 {
                    state.stack.push(
                        crate::special::zos_forms::do_defclass_at(
                            &forms,
                            &None,
                            span,
                            &state.env,
                            engine,
                            Some(&mut factories),
                        )?
                        .into_value(),
                    );
                } else {
                    let migrations_value = pop_stack(&mut state.stack)?;
                    let migrations =
                        crate::special::zos_forms::migration_map_from_value(&migrations_value)?;
                    state.stack.push(
                        crate::special::zos_forms::do_update_class_with_migrations_at(
                            &forms,
                            migrations,
                            &None,
                            span,
                            &state.env,
                            engine,
                            Some(&mut factories),
                        )?
                        .into_value(),
                    );
                }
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

/// The compiled `Where` predicate factories a class instruction
/// consumes: a vector of zero-arg function values (empty when the
/// declared types carry no predicate form).
fn predicate_factories(value: Value) -> Result<VecDeque<Value>, EvalError> {
    match value {
        Value::Vector(items) => Ok(items.iter().cloned().collect()),
        other => Err(EvalError::type_error(
            "vector",
            format!("class predicate factories: {}", other.value_type()),
        )),
    }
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

/// ADR-088 §5.1: enter a staged exit hook as an ordinary compiled call —
/// the caller's module is MOVED into the pushed frame (`mem::replace`, no
/// per-call Arc clone) exactly as the `Outcome::Call` landing does it.
fn push_hook_frame<'a>(state: &mut RunState<'a>, call: PendingHook<'a>) {
    state.calls.push(CallFrame {
        module: std::mem::replace(&mut state.module, call.module),
        fn_index: state.fn_index,
        locals: std::mem::replace(&mut state.locals, call.locals),
        env: state.env.clone(),
        stack: std::mem::take(&mut state.stack),
        error_envs: std::mem::take(&mut state.error_envs),
        source_id: state.source_id,
        pc: state.pc,
        call_pc: state.fault_pc,
        decline_token: None,
        _depth: call.depth,
    });
    state.fn_index = call.fn_index;
    state.env = call.env;
    state.source_id = call.source_id;
    state.pc = 0;
}

/// ADR-043 S1 (ADR-088 §5.1): the typed refusal a perform meets when its
/// prompt's handle exit is out of reach — a wind before-thunk, a native
/// callback, or a DEFERRED exit's decline.
fn s1_handle_exit_refusal() -> EvalError {
    EvalError::invalid_form(
        "perform cannot reach its handle exit from a wind thunk or native callback (ADR-043 S1 boundary)",
    )
}
/// ADR-088 §5.1: prepare a compiled closure for the same-frame exit-hook
/// dispatch — the callee's identity and its bound locals, exactly the
/// shape an ordinary compiled call binds. `None` when the hook is not a
/// compiled closure: a native (or interpreted) hook keeps the established
/// ADR-043 S1 typed boundary.
fn prepare_hook_call<'a>(
    hook: &Value,
    engine: &'a dyn EvalEngine,
) -> Result<Option<PendingHook<'a>>, EvalError> {
    let Value::Function(f) = hook else {
        return Ok(None);
    };
    let Some(closure) = f.compiled.as_ref() else {
        return Ok(None);
    };
    let module = closure.module.clone();
    let record = module
        .functions
        .get(closure.fn_index)
        .ok_or_else(|| EvalError::custom("closure references missing function"))?;
    let source_id = module
        .source
        .as_ref()
        .map(|source| source.bind(&module.name, engine))
        .transpose()?;
    let mut locals = Vec::new();
    bind_locals_iter(
        record,
        &closure.captures,
        std::iter::empty::<Value>(),
        0,
        &mut locals,
    )?;
    let depth = match engine.observation().enter_depth() {
        Ok(guard) => guard,
        Err(()) => {
            return Err(EvalError::stack_depth_exhausted(
                engine.observation().depth_reached(),
                engine.observation().depth_ceiling(),
            ));
        }
    };
    Ok(Some(PendingHook {
        module,
        fn_index: closure.fn_index,
        locals,
        env: f.env.clone(),
        source_id,
        depth,
    }))
}

pub(crate) fn run_loop(
    module: Arc<ModuleArtifact>,
    fn_index: usize,
    locals: Vec<LocalSlot>,
    lexical_env: &Gc<Env>,
    engine: &dyn EvalEngine,
    resume_from: Option<&Continuation>,
) -> Result<Value, EvalError> {
    run_loop_inner(
        module,
        fn_index,
        locals,
        lexical_env,
        engine,
        resume_from,
        None,
    )
}

/// Cancel a parked fiber (ADR-088 §5.1, ADR-091 §3.3): reinstate the
/// snapshot exactly as a wake would — no hook runs at reinstatement — and
/// start the dispatch loop with an ALREADY-RAISED cancellation instead of
/// executing the body. The unwind machinery then ends the suspended
/// activation innermost-first: `dynamic-wind` after thunks and
/// `unwind-protect` cleanups run exactly once each under the depth budget
/// (ADR-064; no fuel/grants restoration), and the error surfaces to the
/// driver after the last extent closes. The cancellation is a
/// termination: legacy catch tables and restart cases pop past it
/// (FiberCancelled is a control transfer, not a program signal).
pub(crate) fn unwind_snapshot(
    engine: &dyn EvalEngine,
    snapshot: &Continuation,
    reason: &str,
) -> Result<(), EvalError> {
    run_loop_inner(
        snapshot.current.module.clone(),
        snapshot.current.fn_index,
        snapshot.current.locals.clone(),
        &snapshot.current.env,
        engine,
        Some(snapshot),
        Some(EvalError::fiber_cancelled(reason)),
    )
    .map(|_unreachable_value| ())
}

/// ADR-091 §3.3: a host operation failed while the fiber was parked on
/// it. Reinstate the snapshot exactly as a wake would — no hook runs at
/// reinstatement — and start the dispatch loop with the typed host error
/// ALREADY RAISED at the suspension point, INSIDE the restored dynamic
/// chain: the fiber's own `try`/`catch` sees it exactly like a
/// synchronous host refusal (never a value sentinel), and the extents
/// the body holds close on the way out. The mirror of
/// `resume_snapshot_with` for the failure half of the park contract.
pub(crate) fn resume_snapshot_raising(
    engine: &dyn EvalEngine,
    snapshot: &Continuation,
    error: EvalError,
) -> Result<Value, EvalError> {
    run_loop_inner(
        snapshot.current.module.clone(),
        snapshot.current.fn_index,
        snapshot.current.locals.clone(),
        &snapshot.current.env,
        engine,
        Some(snapshot),
        Some(error),
    )
}

fn run_loop_inner<'a>(
    module: Arc<ModuleArtifact>,
    fn_index: usize,
    locals: Vec<LocalSlot>,
    lexical_env: &Gc<Env>,
    engine: &'a dyn EvalEngine,
    resume_from: Option<&Continuation>,
    mut inject: Option<EvalError>,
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
    let is_outermost_loop = RUN_LOOP_DEPTH.with(|d| {
        let next = d.get() + 1;
        d.set(next);
        next == 1
    });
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
        error_envs: Vec::new(),
        source_id,
        pc: 0,
        fault_pc: 0,
        calls: Vec::new(),
        dyn_frames,
        dyn_base,
        resume_depth: Vec::new(),
        pending_resumes: Vec::new(),
        pending_state_fill: None,
        pending_raise: None,
        tail_origin: None,
        hooks: Vec::new(),
        pending_hook: None,
        resume_unwind: None,
        locals_pool: Vec::new(),
        stack_pool: Vec::new(),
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
                error_envs: captured.error_envs.clone(),
                source_id: captured.source_id,
                pc: captured.pc,
                call_pc: captured.call_pc,
                decline_token: captured.decline_token,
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
        // ADR-088 §5.1: an exit hook staged by the unwind walk runs as an
        // ORDINARY compiled call on THIS loop's own frame chain, so a
        // `perform` inside it reaches the enclosing prompt's handle exit.
        if let Some(call) = state.pending_hook.take() {
            let _ = fn_record.take();
            push_hook_frame(&mut state, call);
            module_ref = Arc::clone(&state.module);
            fn_record = module_ref.functions.get(state.fn_index);
            continue;
        }
        // A cancellation of a parked fiber (unwind_snapshot) enters the
        // unwind machinery directly: the injected error replaces the very
        // first instruction dispatch, so the body never runs.
        let result = match inject.take().or_else(|| state.pending_raise.take()) {
            Some(error) => match error {
                // ADR-088 §5.1: a completed exit hook resumes the unwind it
                // interrupted — the carrying error was already dispatched
                // before the hook ran, so it rides the walk, never the
                // perform lane.
                EvalError::PerformRequest(_) if state.resume_unwind.is_some() => Err(error),
                // A staged throw-to instance delivery: the ONE class
                // dispatch runs here, and its matched Outcome goes through
                // the EXISTING arm below (caller frame via mem::replace,
                // callee live, the Outcome's own depth).
                EvalError::PerformRequest(request) => dispatch_perform(
                    &mut state,
                    engine,
                    *request,
                    0,
                    RequestFace::Applied { tail: false },
                ),
                other => Err(other),
            },
            None => (|| -> Result<Outcome<'a>, EvalError> {
                // tick is gone): the charge runs at block boundaries — every
                // FUEL_BLOCK-th dispatch, one atomic RMW instead of one per
                // instruction — and strictly precedes the poll, so a refused
                // charge still stops before any pause capture. The fire
                // charges the FUEL_BLOCK SETTLED dispatches before the
                // current one; the in-flight dispatch's tick stays pending
                // and opens the next block, so a reduction freeze at this
                // very dispatch (the freeze lands after the fire) cannot
                // re-charge a tick the fire already spent — the re-executed
                // instruction is charged exactly once, on the resumed tick.
                // The poll runs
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
                if fuel_block == FUEL_BLOCK + 1 {
                    fuel_block = 1;
                    engine.spend(FUEL_BLOCK)?;
                }
                if is_outermost_loop && engine.pause_due() {
                    // Freeze-adjacent flush: meter the EXECUTED tail before
                    // the capture, so the paused run's budget reading is
                    // exact and the resume continues it without a gap. The
                    // in-flight dispatch has NOT run — the capture
                    // re-executes it and the resumed run charges its tick —
                    // so charging `fuel_block` (which counts the in-flight
                    // tick) here would double-charge it across the pause.
                    // Same accounting root as the reduction freeze's flush
                    // below. Best-effort: the capture decision stands even
                    // if the charge is refused — snapshot semantics win
                    // over meter precision (ADR-032).
                    let pending = fuel_block.saturating_sub(1);
                    fuel_block = 0;
                    let _ = engine.spend(pending);
                    let continuation = Continuation {
                        run_token: state.dyn_frames.run_token.get(),
                        once_gate: None,
                        fiber: crate::vm::scheduler::current_fiber(),
                        frames: state.calls.iter().map(CapturedFrame::of).collect(),
                        current: CapturedFrame {
                            module: state.module.clone(),
                            fn_index: state.fn_index,
                            locals: state.locals.clone(),
                            env: state.env.clone(),
                            stack: state.stack.clone(),
                            error_envs: state.error_envs.clone(),
                            source_id: state.source_id,
                            pc: state.fault_pc,
                            call_pc: state.fault_pc,
                            decline_token: None,
                        },
                        dyn_frames: state.dyn_frames.frames.borrow().clone(),
                        delimited: false,
                        effect_resumable: true,
                        values: crate::mvalues::peek(),
                        boundary: None,
                        boundary_frame: None,
                        resume_dyn_base: None,
                        delivery: None,
                        close_state: None,
                        seed_fork: None,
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
                // ADR-092 L0: the soft reduction ledger is charged at the
                // two points the ADR names — a function call and a loop
                // back edge (the compiler's only backward jump is the
                // `recur` back edge; cond/and/or/catch jumps are all
                // forward). When the running fiber's slice is exhausted
                // the activation freezes HERE, before the instruction
                // runs: no handler dispatch, no cleanup, no wind — the
                // park freeze discipline. The snapshot's pc is
                // `fault_pc`, so the resume re-executes THIS instruction
                // with the operand stack exactly as it stands.
                //
                // The pending fuel block is flushed first, MINUS the
                // interrupted dispatch's own tick: the completed
                // instructions are charged to the hard budget (ADR-064)
                // exactly once, and the re-executed instruction is
                // charged again only on the resumed tick — a soft yield
                // never double-spends the hard fuel. The two ledgers
                // stay independent: the soft slice yields the CPU, it
                // never spends the hard budget, and a refused flush
                // (over budget) propagates as the hard error and wins
                // over the yield, per the existing budget contract.
                //
                // HONEST BOUNDARY: the freeze is a FULL COPY of the
                // activation's frame chain (same discipline as the park
                // capture). This is NOT the ADR-088 Tier 2 zero-copy
                // handoff; the zero-cost transfer is future work.
                let reduction_point = match instr {
                    Instruction::Call(_) | Instruction::TailCall(_) => true,
                    // A loop's back edge targets at or before the
                    // current instruction; forward jumps are not
                    // reductions.
                    Instruction::Jump(target) => *target <= state.fault_pc,
                    _ => false,
                };
                if reduction_point && crate::vm::scheduler::charge_reduction() {
                    // fuel_block is 1..=FUEL_BLOCK here in every case,
                    // INCLUDING the block boundary: the fire keeps the
                    // in-flight tick pending (fuel_block = 1) instead of
                    // zeroing it, so the completed-instruction tail is
                    // saturating_sub(1) everywhere — the interrupted
                    // dispatch's own tick re-runs on the resume and is
                    // charged exactly once. A refused charge (over
                    // budget) propagates and wins over the yield, per
                    // the existing hard-budget contract.
                    let pending = fuel_block.saturating_sub(1);
                    fuel_block = 0;
                    if pending > 0 {
                        engine.spend(pending)?;
                    }
                    return Err(EvalError::reduction_yield(capture_reduction_slice(&state)));
                }
                state.pc += 1;
                match instr {
                    Instruction::Const(_)
                    | Instruction::Pop
                    | Instruction::Dup
                    | Instruction::Local(_)
                    | Instruction::Capture(_)
                    | Instruction::Store(_)
                    | Instruction::Bind(_)
                    | Instruction::Global(_)
                    | Instruction::GlobalFn(_)
                    | Instruction::GlobalCall(_)
                    | Instruction::Jump(_)
                    | Instruction::JumpFalse(_)
                    | Instruction::JumpTrue(_)
                    | Instruction::StoreCapture(_)
                    | Instruction::SetLocal(_)
                    | Instruction::Declare(_)
                    | Instruction::HeadNotFunction(_)
                    | Instruction::HeadNotFunctionBinding(_)
                    | Instruction::SetGlobal(_)
                    | Instruction::DefineBegin(_)
                    | Instruction::DefineBeginLocal(_)
                    | Instruction::DefineIfUnboundBegin(_)
                    | Instruction::Define(_)
                    | Instruction::DefineFn(_)
                    | Instruction::DefineIfUnbound(_)
                    | Instruction::DefineConstant(_)
                    | Instruction::DefineConstantLocal(_)
                    | Instruction::HeadNotCallable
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
                    | Instruction::WithExtent(_, _)
                    | Instruction::LayerBegin(_)
                    | Instruction::LayerEnd
                    | Instruction::EffectHandler(_)
                    | Instruction::SetEffectHandlerReturn
                    | Instruction::SetEffectHandlerElse
                    | Instruction::SetEffectHandlerOnce(_)
                    | Instruction::SetEffectHandlerShallow
                    | Instruction::RunEffectHandlerReturn
                    | Instruction::EndEffectHandlerReturn
                    | Instruction::Perform(_)
                    | Instruction::EndEffectHandler
                    | Instruction::EffectHandlerWithStates(_)
                    | Instruction::StateLoad(_)
                    | Instruction::StateStore(_)
                    | Instruction::ExtractResume(_)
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
                    | Instruction::AttachBindingDoc(_)
                    | Instruction::AttachValueDoc(_)
                    | Instruction::AttachNameDoc(_)
                    | Instruction::AttachClassDoc(_)
                    | Instruction::MethodDoc(_)
                    | Instruction::ModuleDoc(_) => exec_module_meta(&mut state, instr, engine),
                }
            })(),
        };
        // ADR-088 §2 (abortive clause delivery): a CLAUSE invoked from a
        // CALL face has no delivery site of its own — no
        // `[:deliver-pending]` follows a call. The caller frame carries
        // the token of the parked handle exit, so the clause's decline
        // (a Return WITHOUT a resume) is turned into the ordinary
        // transfer into that exit: the clause's value completes the
        // prompt. Without this the value flowed out as a plain call
        // result, the prompt never completed, and its `EndEffectHandler`
        // failed to pair ("end-effect-handler outside its scope").
        //
        // The check runs BEFORE the frame is popped and the outcome is
        // routed into the SAME `Err` arm, so the ordinary unwind (the
        // extents' cleanups, the transfer acceptance) runs exactly as
        // for any other transfer.
        let result = match result {
            Ok(Outcome::Return(value)) => {
                let decline = state
                    .calls
                    .last()
                    .and_then(|frame| frame.decline_token)
                    .and_then(|token| {
                        state
                            .pending_resumes
                            .iter()
                            .rposition(|pending| pending.decline_token == Some(token))
                    });
                match decline {
                    Some(index) => {
                        let pending = state.pending_resumes.remove(index);
                        effect_pending_pop();
                        let Some(continuation) = pending.continuation else {
                            return Err(s1_handle_exit_refusal());
                        };
                        Err(EvalError::continuation_transfer(continuation, value))
                    }
                    None => Ok(Outcome::Return(value)),
                }
            }
            other => other,
        };
        match result {
            Ok(Outcome::Return(value)) => {
                // A tail native can return directly without executing Return.
                // Retire the method at the common exit for both routes.
                {
                    let mut frames = state.dyn_frames.frames.borrow_mut();
                    if frames.len() > state.dyn_base
                        && matches!(frames.last(), Some(DynFrame::Method { owner, .. })
                            if *owner == state.calls.len())
                    {
                        frames.pop();
                    }
                }
                let Some(frame) = state.calls.pop() else {
                    // Outermost return: flush the pending tail so the run
                    // boundary's fuel_spent() is exact, not block-lagged.
                    // Best-effort: a completed run must not fail at the
                    // exit ramp — the charge still records when the
                    // ceiling is spent (only cancel/deadline skip it).
                    let _ = engine.spend(fuel_block);
                    return Ok(value);
                };
                let same_module = Arc::ptr_eq(&state.module, &frame.module);
                let _ = fn_record.take();
                let mut old_locals = std::mem::replace(&mut state.locals, frame.locals);
                if state.locals_pool.len() < FRAME_BUFFER_POOL_CAP && old_locals.capacity() > 0 {
                    old_locals.clear();
                    state.locals_pool.push(old_locals);
                }
                let mut old_stack = std::mem::replace(&mut state.stack, frame.stack);
                if state.stack_pool.len() < FRAME_BUFFER_POOL_CAP && old_stack.capacity() > 0 {
                    old_stack.clear();
                    state.stack_pool.push(old_stack);
                }
                state.fn_index = frame.fn_index;
                state.env = frame.env;
                state.error_envs = frame.error_envs;
                state.source_id = frame.source_id;
                state.pc = frame.pc;
                if !same_module {
                    state.module = frame.module;
                    module_ref = Arc::clone(&state.module);
                }
                fn_record = module_ref.functions.get(state.fn_index);
                // ADR-088 §5.1: an extent exit hook's return is not the
                // caller's value. Discard it, restore the caller's
                // multiple-values delivery (ADR-050 §3), and resume the
                // unwind the hook interrupted.
                if state
                    .hooks
                    .last()
                    .is_some_and(|hook| hook.caller_depth == state.calls.len())
                {
                    let hook = state.hooks.pop().unwrap();
                    state
                        .dyn_frames
                        .frames
                        .borrow_mut()
                        .truncate(hook.chain_len);
                    match hook.values {
                        Some(values) => crate::mvalues::set((*values).clone()),
                        None => crate::mvalues::clear(),
                    }
                    if let Some(unwind) = hook.unwind {
                        state.pending_raise = Some(unwind.error.clone());
                        state.resume_unwind = Some(unwind);
                    }
                } else {
                    state.stack.push(value);
                }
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
                decline_token,
            }) => {
                // FIX-LIB-2 boundary stamp at PLAIN call entry, before the
                // caller's identity moves into the pushed frame: a user
                // frame calling stdlib stamps its call site; any entry
                // into a user module clears. Without this, user B's
                // plain call into stdlib left A's stale tail origin
                // standing (PerfReview fix 2). Native callees (no module
                // switch) keep the region's origin — the native error
                // rides the same stdlib region.
                let same_module = Arc::ptr_eq(&state.module, &next_module);
                if !same_module {
                    stamp_tail_origin(&mut state, engine, source_is_user(next_source, engine));
                }
                let _ = fn_record.take();
                let next_stack = state.stack_pool.pop().unwrap_or_default();
                let caller_module = if same_module {
                    next_module
                } else {
                    std::mem::replace(&mut state.module, next_module)
                };
                state.calls.push(CallFrame {
                    module: caller_module,
                    fn_index: state.fn_index,
                    locals: std::mem::replace(&mut state.locals, next_locals),
                    env: std::mem::replace(&mut state.env, next_env),
                    stack: std::mem::replace(&mut state.stack, next_stack),
                    error_envs: std::mem::take(&mut state.error_envs),
                    source_id: state.source_id,
                    pc: state.pc,
                    call_pc: state.fault_pc,
                    decline_token,
                    _depth: depth,
                });
                state.fn_index = next_fn_index;
                state.source_id = next_source;
                state.pc = 0;
                if !same_module {
                    module_ref = Arc::clone(&state.module);
                }
                fn_record = module_ref.functions.get(state.fn_index);
            }
            // A tail compiled call: the closure rebound locals and cleared
            // stack/error-envs and set fn_index/env/pc/source_id; only the
            // module switch remains, applied exactly where the in-place
            // assignment used to run.
            Ok(Outcome::Tail {
                module: next_module,
            }) => {
                let _ = fn_record.take();
                if let Some(next_module) = next_module {
                    state.module = next_module;
                    module_ref = Arc::clone(&state.module);
                }
                fn_record = module_ref.functions.get(state.fn_index);
            }
            Ok(Outcome::Continue) => {}
            // A pause is a freeze, not an unwind (ADR-032): the extents
            // left in the snapshot, so no handler dispatch, no cleanup,
            // and no span decoration may run on the way out.
            Err(err @ EvalError::Paused { .. }) => return Err(err),
            Err(mut error) => {
                // ADR-088 §5.1: an exit hook dispatched as an ordinary frame
                // leaves this arm and re-enters it when the hook completes.
                // The episode's bookkeeping rides the hook
                // (`HookFrame::unwind`), so the resumed walk keeps ONE
                // origin, ONE `EventKind::Error` report, the popped-wind
                // record the transfer acceptance reads (WP-06 slice 2), and
                // the lazily materialized class projection (ADR-087 决定 2).
                let resumed = std::mem::take(&mut state.resume_unwind);
                let resuming = resumed.is_some();
                let mut error_pc = resumed
                    .as_ref()
                    .map_or(state.fault_pc, |unwind| unwind.error_pc);
                let mut episode = resumed.map_or_else(Episode::default, |u| u.episode);
                'unwind: loop {
                    // ADR-088 §5.1: an error raised INSIDE an exit hook folds
                    // under the error the walk was carrying (ADR-064: the
                    // hook's failure is a cleanup failure) once the walk has
                    // LEFT the hook's own frames. The hook's own record is
                    // restored with it.
                    // ADR-088 §5.1: a control transfer is not a cleanup
                    // failure. A resume captured in the hook's own loop is
                    // addressed to THIS run and must reach the acceptance
                    // below, which reinstates the slice with the hook frame
                    // still on it — the hook's remaining body is the
                    // continuation.
                    if !resuming
                        && !matches!(
                            error,
                            EvalError::ContinuationTransfer { .. }
                                | EvalError::RestartRequested { .. }
                        )
                        && state
                            .hooks
                            .last()
                            .is_some_and(|hook| state.calls.len() <= hook.caller_depth)
                    {
                        let hook = state.hooks.pop().unwrap();
                        state
                            .dyn_frames
                            .frames
                            .borrow_mut()
                            .truncate(hook.chain_len);
                        crate::mvalues::clear();
                        if let Some(unwind) = hook.unwind {
                            episode = unwind.episode;
                            error = combine_cleanup_failure(
                                unwind.error,
                                Some(error),
                                episode.origin.as_ref(),
                            );
                        }
                    }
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
                    // FIX-LIB-2 tail boundary: a stdlib frame entered by a
                    // tail call carries no source identity of its own, and
                    // the user frame the rebind replaced never reaches
                    // this walk — stamp the recorded call-site origin
                    // instead (see `RunState::tail_origin`).
                    if frame_source.is_none() && error.span_context().span.is_none() {
                        if let Some(origin) = state.tail_origin {
                            error = error.with_opt_span(Some(origin));
                        }
                    }
                    if episode.origin.is_none() {
                        // Legacy observer delivery through the common
                        // kernel (ADR-088): the bytecode face previously
                        // never reported `EventKind::Error` — only the AST
                        // face's `eval_inner` wrapper did (eval.rs). The
                        // walk episode is the one-kernel raise point: one
                        // unwind episode is one raise, reported ONCE. The
                        // kernel's own closed exclusion set
                        // (`is_language_catchable`) keeps control
                        // transfers, cancels, pauses and budgets out: they
                        // are not program failures riding the error
                        // channel (error.rs). An error a handler then
                        // catches has still been raised — the event
                        // stands, matching the interpreted face.
                        episode.origin = Some(error.clone());
                    }
                    // DiffReview D3: the report is DEFERRED — it fires at
                    // the first non-stdlib span the walk stamps (a raise
                    // inside compiled-stdlib frames previously reported
                    // span None because reporting preceded the FIX-LIB-2
                    // stamping) and otherwise at the episode's terminals
                    // (the `caught` break and the exhausted-calls
                    // return), with the best span the walk ended with.
                    report_episode_error(&mut episode.reported, engine, &error);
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
                    // the current activation off the ONE dynamic chain
                    // (dynamic frames and catch tables the activation owns,
                    // in push order), then suspend the activation and
                    // continue with its caller. A frame is consumed at most
                    // once per error, cleanups run innermost-first, and a
                    // restart or catch transfer resumes with the owner
                    // activation's exact module/locals/stack.
                    let mut caught = false;
                    loop {
                        let step: Option<DynStep> = {
                            let mut frames = state.dyn_frames.frames.borrow_mut();
                            if frames.len() <= state.dyn_base {
                                None
                            } else {
                                let owner = frames.last().map(|f| f.owner_depth()).unwrap();
                                // A caller activation owns every frame
                                // above the current one only while one
                                // EXISTS: `owner != calls.len()` then
                                // means caller-owned — unwind its call
                                // frame next. But when the call chain is
                                // EXHAUSTED the dying activation owns
                                // every remaining frame, stale caller
                                // coordinates included (a grafted frame
                                // re-mounted from the resume call point's
                                // root blocks the frames below it with an
                                // owner depth that can never match again);
                                // stranding them at the transfer
                                // acceptance pushed the restored chain on
                                // top of the leftovers and left a duplicate
                                // prompt for EndEffectHandler to close.
                                // Drain them with the normal hook
                                // semantics instead.
                                if owner != state.calls.len() && !state.calls.is_empty() {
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
                                } else {
                                    let popped = frames.pop().unwrap();
                                    match popped {
                                        DynFrame::WithHandlers { .. } | DynFrame::Method { .. } => {
                                            Some(DynStep::Continue)
                                        }
                                        DynFrame::Layer { .. } => {
                                            // The increment is abandoned
                                            // by the unwind: popping the
                                            // dyn frame IS the chain pop —
                                            // the active fold shrinks with
                                            // it, restoring the outer set
                                            // exactly.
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
                                        DynFrame::Extent { id, payload, .. } => {
                                            match payload {
                                                ExtentPayload::Cleanups {
                                                    cleanup_fns,
                                                    release,
                                                } => {
                                                    // The shared release token is
                                                    // claimed ATOMICALLY by this
                                                    // unwind — even if the
                                                    // budget stops the
                                                    // cleanup mid-way, a
                                                    // later re-entry must
                                                    // not re-run it
                                                    // (ADR-063 × ADR-064).
                                                    if release.consume_once() {
                                                        Some(DynStep::RunCleanup(cleanup_fns))
                                                    } else {
                                                        // ADR-063: the one-shot
                                                        // cleanup already ran (a
                                                        // re-entry reinstated this
                                                        // frame discharged) — the
                                                        // escape must not re-run it.
                                                        Some(DynStep::Continue)
                                                    }
                                                }
                                                ExtentPayload::Hooks { after, policy, .. } => {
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
                                                        episode.winds_popped.push(id);
                                                        Some(DynStep::Continue)
                                                    } else {
                                                        episode.winds_popped.push(id);
                                                        // ADR-088 §5.1: the real
                                                        // exit (this escape —
                                                        // error, cancellation, or
                                                        // abort alike) consumes
                                                        // the release token BEFORE
                                                        // the after hook; an
                                                        // already-discharged
                                                        // `:once` token must not
                                                        // double-run.
                                                        // A `nil` exit
                                                        // hook on a
                                                        // policy extent
                                                        // runs nothing;
                                                        // the legacy
                                                        // cell keeps its
                                                        // calling-`nil`
                                                        // parameter
                                                        // error.
                                                        let run = policy
                                                            .as_ref()
                                                            .is_none_or(|p| p.consume_for_exit())
                                                            && (policy.is_none()
                                                                || after != Value::Nil);
                                                        if run {
                                                            Some(DynStep::RunThunk(after.clone()))
                                                        } else {
                                                            Some(DynStep::Continue)
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                        DynFrame::RestartCase { owner, .. }
                                            if owner != state.calls.len() =>
                                        {
                                            Some(DynStep::Continue)
                                        }
                                        DynFrame::RestartCase {
                                            clauses,
                                            stack_len,
                                            env: restart_env,
                                            error_depth,
                                            ..
                                        } => {
                                            let transfer = match &error {
                                                EvalError::RestartRequested {
                                                    name, args, ..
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
                                        DynFrame::Catch { owner, .. }
                                            if owner != state.calls.len() =>
                                        {
                                            Some(DynStep::Continue)
                                        }
                                        DynFrame::Catch {
                                            table,
                                            classes,
                                            stack_len,
                                            env: catch_env,
                                            error_depth,
                                            ..
                                        } => {
                                            // A cancellation is a TERMINATION, not a
                                            // program signal — a catch table pops PAST
                                            // it, so the cancelled program cannot
                                            // resume (ADR-088 §5.1). The check covers
                                            // the ADR-064 double report too: a cleanup
                                            // that failed during the cancellation folds
                                            // it into `WithCleanupError`, and a bare
                                            // `(catch any ...)` must not catch that
                                            // wrapper and let the cancelled program
                                            // continue; the wrapper itself survives the
                                            // pop and the double report still reaches
                                            // the run boundary. A restart request or a
                                            // continuation transfer is control flow,
                                            // not an error: the table pops PAST it and
                                            // the matching boundary below answers.
                                            if matches!(
                                                error,
                                                EvalError::RestartRequested { .. }
                                                    | EvalError::ContinuationTransfer { .. }
                                            ) || carries_fiber_cancellation(&error)
                                            {
                                                Some(DynStep::Continue)
                                            } else {
                                                let kind =
                                                    crate::special::zos_forms::extract_error_type(
                                                        &error,
                                                    );
                                                // ADR-087 决定 2: ONE pass over the table in
                                                // WRITTEN order — category entries match by
                                                // extract_error_type exactly as before, class
                                                // entries match the projected kernel instance by
                                                // is_subclass_of (the same judgment the ONE effect
                                                // selection uses). First match wins; CPL never
                                                // reorders; an unmatched error pops the table and
                                                // propagates to the next boundary.
                                                let mut class_rank = 0usize;
                                                let mut hit: Option<(
                                                    usize,
                                                    Option<String>,
                                                    Option<Value>,
                                                )> = None;
                                                for (selector, target, binding) in &table {
                                                    match selector {
                                                        CatchSelector::Category(name) => {
                                                            if *name == kind || *name == "any" {
                                                                hit = Some((
                                                                    *target,
                                                                    binding.clone(),
                                                                    None,
                                                                ));
                                                                break;
                                                            }
                                                        }
                                                        CatchSelector::Class => {
                                                            let selector_value =
                                                                &classes[class_rank];
                                                            class_rank += 1;
                                                            // Lazy materialization: only a table
                                                            // that actually consults a class entry
                                                            // projects the error, once per episode.
                                                            if episode.class_condition.is_none() {
                                                                episode.class_condition = Some(
                                                                            crate::special::zos_forms::catch_class_condition(
                                                                                &error, &state.env,
                                                                            ),
                                                                        );
                                                            }
                                                            if let Some(instance) = episode
                                                                .class_condition
                                                                .as_ref()
                                                                .unwrap()
                                                            {
                                                                if let Some(instance_class) =
                                                                            crate::zos::class::effect_instance_class(
                                                                                instance,
                                                                            )
                                                                        {
                                                                            if crate::zos::class::class_object_ref(
                                                                                selector_value,
                                                                            )
                                                                            .is_some_and(
                                                                                |selector_class| {
                                                                                    crate::zos::class::is_subclass_of(
                                                                                        &instance_class,
                                                                                        &selector_class,
                                                                                    )
                                                                                },
                                                                            )
                                                                            {
                                                                                hit = Some((
                                                                                    *target,
                                                                                    binding.clone(),
                                                                                    Some(instance.clone()),
                                                                                ));
                                                                                break;
                                                                            }
                                                                        }
                                                            }
                                                        }
                                                    }
                                                }
                                                match hit {
                                                    Some((target, binding, instance)) => {
                                                        Some(DynStep::Catch {
                                                            target,
                                                            binding,
                                                            instance,
                                                            stack_len,
                                                            env: catch_env,
                                                            error_depth,
                                                        })
                                                    }
                                                    None => Some(DynStep::Continue),
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        };
                        let Some(step) = step else {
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
                                        let mut skip_before = episode.winds_popped.clone();
                                        for frame in state.dyn_frames.frames.borrow().iter() {
                                            if let DynFrame::Extent {
                                                payload: ExtentPayload::Hooks { .. },
                                                id,
                                                ..
                                            } = frame
                                            {
                                                skip_before.push(*id);
                                            }
                                        }
                                        if let EvalError::ContinuationTransfer {
                                            pending: Some(pending),
                                            ..
                                        } = &error
                                        {
                                            effect_pending_push();
                                            // The caller rest belongs to the
                                            // resumed slice's boundary prompt:
                                            // its body-end site consumes it. A
                                            // whole continuation (no boundary)
                                            // stays untagged — consumable
                                            // anywhere, the legacy behavior.
                                            let prompt = continuation
                                                .boundary_frame
                                                .as_ref()
                                                .and_then(|frame| frame_activation(frame));
                                            state.pending_resumes.push(PendingDelivery {
                                                continuation: Some((**pending).clone()),
                                                prompt,
                                                site: None,
                                                decline_token: None,
                                                exit_only: false,
                                            });
                                        }
                                        let (restored, current, guard) = resume_continuation(
                                            continuation,
                                            value,
                                            engine,
                                            &state.dyn_frames,
                                            &skip_before,
                                        )?;
                                        episode.winds_popped.clear();
                                        // Depth discipline (ADR-088 §3): the
                                        // acceptance guard below is the
                                        // restored activation's held charge.
                                        // A NEW transfer acceptance means the
                                        // previous restored activation was
                                        // unwound by the walk above — its
                                        // acceptance guard must drain with
                                        // it, or every perform/resume cycle
                                        // leaks one charge until the ceiling
                                        // (the depth-100000 regression).
                                        state.resume_depth.pop();
                                        state.resume_depth.push(guard);
                                        state.calls = restored;
                                        // ADR-088 §3 discard: the COMMON
                                        // resume commit point — a live
                                        // branch (plain resume or
                                        // resume-with alike) takes over
                                        // the suspended activation's exit
                                        // obligations; a later discard
                                        // only blocks resumes.
                                        if let Some(close) = &continuation.close_state {
                                            let s = close.get();
                                            close.set(SliceCloseState {
                                                closed: s.closed,
                                                owned: false,
                                            });
                                        }
                                        // ADR-088 §3 resume-with: the
                                        // restored request frame (the
                                        // perform point) becomes the
                                        // thunk's CALLER — a normal VM
                                        // non-tail call in THIS loop, the
                                        // same shape the Outcome::Call arm
                                        // runs. The thunk runs inside the
                                        // restored domain with the exit and
                                        // call frames reachable (no S1
                                        // boundary); its Return pushes the
                                        // primary onto the restored stack
                                        // and leaves the zero/one/many
                                        // register for the resumed suffix.
                                        // The pending is consumed only when
                                        // the body completes.
                                        match continuation.delivery.clone() {
                                            Some(ResumeDelivery::Thunk(thunk)) => {
                                                // (ownership transfer moved to
                                                // the common commit point above)
                                                let mut caller = current;
                                                // Drop the Nil placeholder the
                                                // delivery pushes; the thunk's
                                                // Return supplies the value.
                                                caller.stack.pop();
                                                let caller_guard =
                                                    match engine.observation().enter_depth() {
                                                        Ok(guard) => guard,
                                                        Err(()) => {
                                                            return Err(
                                                                EvalError::stack_depth_exhausted(
                                                                    engine
                                                                        .observation()
                                                                        .depth_reached(),
                                                                    engine
                                                                        .observation()
                                                                        .depth_ceiling(),
                                                                ),
                                                            );
                                                        }
                                                    };
                                                state.calls.push(CallFrame {
                                                    module: caller.module.clone(),
                                                    fn_index: caller.fn_index,
                                                    locals: caller.locals.clone(),
                                                    env: caller.env.clone(),
                                                    stack: caller.stack.clone(),
                                                    error_envs: caller.error_envs.clone(),
                                                    source_id: caller.source_id,
                                                    pc: caller.pc,
                                                    call_pc: caller.call_pc,
                                                    decline_token: caller.decline_token,
                                                    _depth: caller_guard,
                                                });
                                                // ADR-088 §3: the thunk enters as a
                                                // normal VM call on the owning loop —
                                                // only a COMPILED closure has an
                                                // entry. An AST-face thunk has no
                                                // silent downgrade: the nested
                                                // interpreter route cannot honor the
                                                // restored-domain contract (a perform
                                                // inside it cannot reach a handle
                                                // exit, S1), so it is a typed refusal;
                                                // throw delivery gets its own face
                                                // next window.
                                                let Some((
                                                    next_module,
                                                    thunk_fn_index,
                                                    captures,
                                                    thunk_env,
                                                )) = (match &thunk {
                                                    Value::Function(f) => {
                                                        f.compiled.as_ref().map(|c| {
                                                            (
                                                                c.module.clone(),
                                                                c.fn_index,
                                                                c.captures.clone(),
                                                                f.env.clone(),
                                                            )
                                                        })
                                                    }
                                                    _ => None,
                                                })
                                                else {
                                                    return Err(EvalError::invalid_form(
                                                        "resume-with thunk must be a compiled function",
                                                    ));
                                                };
                                                let target = next_module
                                                    .functions
                                                    .get(thunk_fn_index)
                                                    .ok_or_else(|| {
                                                        EvalError::custom(
                                                            "closure references missing function",
                                                        )
                                                    })?;
                                                let next_source = next_module
                                                    .source
                                                    .as_ref()
                                                    .map(|source| {
                                                        source.bind(&next_module.name, engine)
                                                    })
                                                    .transpose()?;
                                                let mut next_locals = Vec::new();
                                                bind_locals_iter(
                                                    target,
                                                    &captures,
                                                    std::iter::empty::<Value>(),
                                                    0,
                                                    &mut next_locals,
                                                )?;
                                                let _ = fn_record.take();
                                                state.module = next_module;
                                                state.fn_index = thunk_fn_index;
                                                state.env = thunk_env;
                                                state.locals = next_locals;
                                                // The thunk is a fresh activation:
                                                // its own catch tables start empty
                                                // (a raise lands on the restored
                                                // chain through the unwind walk).
                                                state.stack = Vec::new();
                                                state.error_envs = Vec::new();
                                                state.source_id = next_source;
                                                state.pc = 0;
                                                module_ref = Arc::clone(&state.module);
                                                fn_record =
                                                    module_ref.functions.get(state.fn_index);
                                                caught = true;
                                                break;
                                            }
                                            Some(ResumeDelivery::Throw(thrown_value)) => {
                                                // ADR-088 §3 throw-to: the thrown
                                                // value enters at the restored
                                                // request frame — the SUSPENDED
                                                // point's dynamic chain owns the
                                                // delivery (the do_error_fn
                                                // contract applied at the resume
                                                // point, never at the throw site).
                                                // Install the restored request
                                                // frame as the LIVE state FIRST —
                                                // the full operand stack included
                                                // (an outer `(+ 10 …)` prefix
                                                // under the delivery must
                                                // survive) — then drop the
                                                // delivery's Nil placeholder (the
                                                // Thunk arm drops it for the same
                                                // reason). The loop head's
                                                // existing Outcome / walk
                                                // machinery owns every frame from
                                                // here (no hand-built callee
                                                // frames, no second depth
                                                // charge).
                                                state.module = current.module.clone();
                                                state.fn_index = current.fn_index;
                                                state.locals = current.locals.clone();
                                                state.env = current.env.clone();
                                                state.stack = current.stack.clone();
                                                state.stack.pop();
                                                state.error_envs = current.error_envs.clone();
                                                state.source_id = current.source_id;
                                                state.pc = current.pc;
                                                let _ = fn_record.take();
                                                module_ref = Arc::clone(&state.module);
                                                fn_record =
                                                    module_ref.functions.get(state.fn_index);
                                                // The ONE error-entry rule,
                                                // shared with `do_error_fn`: the
                                                // classification (kernel Error
                                                // instance → abortive class
                                                // dispatch, non-Error
                                                // kernel-Effect instance → typed
                                                // refusal, everything else → the
                                                // legacy message face) lives in
                                                // that entry; the restored loop
                                                // consumes its verdict at the
                                                // single staged input — a
                                                // PerformRequest goes through
                                                // dispatch_perform at the loop
                                                // head (matched: the existing
                                                // Outcome::Call arm; unmatched:
                                                // the same walk as any error),
                                                // every other verdict rides the
                                                // restored chain's unwind
                                                // (cleanups and catch tables
                                                // included).
                                                match crate::special::zos_forms::do_error_fn(
                                                    std::slice::from_ref(&thrown_value),
                                                    engine,
                                                ) {
                                                    Err(EvalError::PerformRequest(request)) => {
                                                        state.pending_raise = Some(
                                                            EvalError::PerformRequest(request),
                                                        );
                                                    }
                                                    Err(other) => {
                                                        state.pending_raise = Some(other);
                                                    }
                                                    Ok(_) => {
                                                        state.pending_raise = Some(
                                                            EvalError::custom(
                                                                "internal: the error entry produced a value for a throw-to delivery",
                                                            ),
                                                        );
                                                    }
                                                }
                                                caught = true;
                                                break;
                                            }
                                            None => {
                                                let _ = fn_record.take();
                                                state.module = current.module.clone();
                                                state.fn_index = current.fn_index;
                                                state.locals = current.locals.clone();
                                                state.env = current.env.clone();
                                                state.stack = current.stack.clone();
                                                state.error_envs = current.error_envs.clone();
                                                state.source_id = current.source_id;
                                                state.pc = current.pc;
                                                module_ref = Arc::clone(&state.module);
                                                fn_record =
                                                    module_ref.functions.get(state.fn_index);
                                                caught = true;
                                                break;
                                            }
                                        }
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
                                // Exhausted-calls terminal: the error
                                // leaves the loop unwound — report the
                                // episode with the best span the walk
                                // stamped (DiffReview D3 fallback).
                                report_episode_error(&mut episode.reported, engine, &error);
                                return Err(error);
                            };
                            let _ = fn_record.take();
                            state.module = frame.module;
                            state.fn_index = frame.fn_index;
                            state.locals = frame.locals;
                            state.env = frame.env;
                            state.stack = frame.stack;
                            state.error_envs = frame.error_envs;
                            state.source_id = frame.source_id;
                            state.pc = frame.pc;
                            error_pc = frame.call_pc;
                            module_ref = Arc::clone(&state.module);
                            fn_record = module_ref.functions.get(state.fn_index);
                            break;
                        };
                        match step {
                            DynStep::Continue => {}
                            DynStep::RunCleanup(cleanup_fns) => {
                                let first_failure = run_cleanup_fns(
                                    &state.module,
                                    &cleanup_fns,
                                    &mut state.locals,
                                    &state.env,
                                    engine,
                                );
                                error = combine_cleanup_failure(
                                    error,
                                    first_failure,
                                    episode.origin.as_ref(),
                                );
                            }
                            DynStep::RunThunk(after) => {
                                // ADR-088 §5.1: the exit hook runs as an
                                // ORDINARY frame on THIS loop's chain — the
                                // nested `call_value` route could not reach
                                // the enclosing prompt's handle exit
                                // (ADR-043 S1). The walk suspends: the loop
                                // head enters the call and the hook's
                                // completion resumes the SAME episode.
                                match prepare_hook_call(&after, engine) {
                                    Ok(Some(call)) => {
                                        state.hooks.push(HookFrame {
                                            caller_depth: state.calls.len(),
                                            values: crate::mvalues::peek(),
                                            unwind: Some(HookUnwind {
                                                error,
                                                episode: std::mem::take(&mut episode),
                                                error_pc,
                                            }),
                                            chain_len: state.dyn_frames.frames.borrow().len(),
                                            staged_wind: wind_seq_now(),
                                            _hook: state.dyn_frames.exit_hook_enter(),
                                        });
                                        crate::mvalues::clear();
                                        state.pending_hook = Some(call);
                                        break 'unwind;
                                    }
                                    // A native (or interpreted) hook keeps the
                                    // established ADR-043 S1 typed boundary.
                                    Ok(None) => {
                                        let cleanup_failure =
                                            call_value(after, Vec::new(), engine).err();
                                        error = combine_cleanup_failure(
                                            error,
                                            cleanup_failure,
                                            episode.origin.as_ref(),
                                        );
                                    }
                                    Err(failure) => {
                                        error = combine_cleanup_failure(
                                            error,
                                            Some(failure),
                                            episode.origin.as_ref(),
                                        );
                                    }
                                }
                            }
                            DynStep::Transfer {
                                target,
                                args,
                                stack_len,
                                env: restart_env,
                                error_depth,
                            } => {
                                state.stack.truncate(stack_len);
                                state.env = restart_env;
                                state.error_envs.truncate(error_depth);
                                for value in args {
                                    state.stack.push(value);
                                }
                                state.pc = target;
                                caught = true;
                                break;
                            }
                            DynStep::Catch {
                                target,
                                binding,
                                instance,
                                stack_len,
                                env: catch_env,
                                error_depth,
                            } => {
                                state.stack.truncate(stack_len);
                                state.error_envs.truncate(error_depth);
                                state.error_envs.push(catch_env.clone());
                                state.env = Gc::new(Env::new(Some(catch_env)));
                                state
                                    .env
                                    .set("*error*".into(), Value::String(error.to_string()));
                                // The binding depends on the entry kind: a
                                // category clause binds the error object exactly
                                // like the Rust special form (zos_forms.rs
                                // error_object, a map {:type <category>
                                // :message <rendered>}); a class clause binds
                                // the projected condition INSTANCE itself
                                // (eq?-identical with an explicit `(error
                                // inst)`, `slot-value` reads :message/:span/:data).
                                if let Some(name) = binding {
                                    let bound = match instance {
                                        Some(instance) => instance,
                                        None => crate::special::zos_forms::error_object(&error),
                                    };
                                    state.env.set(name.into(), bound);
                                }
                                state.pc = target;
                                caught = true;
                                break;
                            }
                        }
                    }
                    if caught {
                        // Terminal fallback: the episode ends here with
                        // the best span the walk stamped (see the D3 note
                        // at the deferred wake site above).
                        report_episode_error(&mut episode.reported, engine, &error);
                        *state.dyn_frames.dispatched.borrow_mut() = None;
                        break;
                    }
                }
            }
        }
    }
}

/// One `EventKind::Error` per unwind episode (ADR-088 legacy delivery
/// through the common kernel), DEFERRED to the first non-stdlib span the
/// walk stamps (DiffReview D3: raises inside compiled-stdlib frames used
/// to report span None because reporting preceded the FIX-LIB-2
/// stamping); the episode's terminals call this as the fallback with the
/// best span the walk ended with. The closed exclusion set
/// (`is_language_catchable`) keeps control transfers, cancels, pauses
/// and budgets out: they are not program failures riding the error
/// channel (error.rs).
fn report_episode_error(reported: &mut bool, engine: &dyn EvalEngine, error: &EvalError) {
    if *reported || !engine.observation().is_active() || !error.is_language_catchable() {
        return;
    }
    *reported = true;
    let span = error.span_context().span;
    engine.observation().report(
        crate::observer::EventKind::Error,
        || error.to_string(),
        span,
    );
}

/// Whether the error carries a fiber cancellation — bare, or folded
/// into the ADR-064 double report (`WithCleanupError { cause, .. }`).
/// A cancellation is a termination: a catch table must pop PAST it
/// (ADR-088 §5.1), and the double report must not become a catchable
/// program error that lets the cancelled program continue.
pub(crate) fn carries_fiber_cancellation(error: &EvalError) -> bool {
    match error {
        EvalError::FiberCancelled { .. } => true,
        EvalError::WithCleanupError { cause, .. } => carries_fiber_cancellation(cause),
        _ => false,
    }
}

/// ADR-088 §4.1 relative-Prompt resume: rebuild the local evidence
/// increment and graft it onto the resume call point's current evidence
/// root (the caller's live chain, stamped at the invoke site) instead of
/// replacing the chain wholesale.
///
/// - If the root still holds this Prompt's activation (the resume happens
///   inside the Prompt's own extent — the typical clause-body resume),
///   the interior evidence is ALREADY live in the root: the boundary is
///   re-armed in place (the deep re-mount; a shallow unload stands, its
///   clauses stay cleared and `shallow_hit` keeps the completion on the
///   identity adapter) and nothing is grafted.
/// - If the Prompt was left, the captured boundary is re-mounted above
///   the root — marked grafted, so a perform inside the resumed body
///   knows its holder lives in the resume caller's chain — and the
///   captured interior increment (everything above the boundary in the
///   captured chain) is rebuilt on top of it. The captured call chain
///   rides absolute, so every owner/body_depth coordinate stays valid.
fn compose_relative_chain(
    continuation: &Continuation,
    boundary: &DynFrame,
    base: &[DynFrame],
) -> Vec<DynFrame> {
    let activation = frame_activation(boundary);
    let mut composed: Vec<DynFrame> =
        Vec::with_capacity(base.len() + continuation.dyn_frames.len() + 1);
    // The resume call point's chain is CALLER-owned: its frames carry the
    // caller's owner coordinates and its extents belong to the caller's
    // activation. They ride along (ADR-088 §4.1: the resumed branch sees
    // the caller's evidence root) but every owner-depth pairing in the
    // resumed activation must skip them.
    let mut root: Vec<DynFrame> = base.to_vec();
    for frame in root.iter_mut() {
        if let DynFrame::EffectHandler { grafted, .. } = frame {
            *grafted = true;
        }
    }
    let seed_fork = continuation.seed_fork.as_ref();
    match (
        activation,
        root.iter().position(|f| frame_activation(f) == activation),
    ) {
        (Some(_), Some(pos)) => {
            // The Prompt is live at the resume call point: its interior
            // evidence is already live in the root. Re-mount the CAPTURED
            // boundary there (the captured copy keeps the resumed
            // activation's own owner/body_depth coordinates) and re-arm
            // its dispatch; a shallow unload stands (its clauses stay
            // cleared and `shallow_hit` keeps the completion on the
            // identity adapter).
            composed.extend_from_slice(&root[..pos]);
            let mut armed = boundary.clone();
            if let DynFrame::EffectHandler { active, .. } = &mut armed {
                *active = true;
            }
            // ADR-088 §1.1: the state view of the resumed branch.
            match seed_fork {
                // An extracted `#'resume` handle ALWAYS forks its own
                // frozen seed — even called while the prompt is live —
                // so repeated calls fork independently of each other
                // and of the live activation.
                Some(seed) => apply_seed_fork(&mut armed, seed),
                None => {
                    // The raw clause-local resume forks the LIVE frame's
                    // current slots at the call point — but only when the
                    // live frame is INACTIVE (a clause is executing). An
                    // active live frame means a raw handle was invoked
                    // from inside a re-mounted branch; the fork source is
                    // then the captured boundary's own states.
                    let live_active =
                        matches!(&root[pos], DynFrame::EffectHandler { active: true, .. });
                    let source = if live_active { boundary } else { &root[pos] };
                    if let Some(forked) = fork_state_frame(&armed, source) {
                        armed = forked;
                    }
                }
            }
            composed.push(armed);
            composed.extend_from_slice(&root[pos + 1..]);
        }
        _ => {
            // The Prompt was left: re-mount the captured boundary above
            // the root, then rebuild the captured interior increment. An
            // extracted handle forks its frozen seed here too — the seed
            // is the only state view left once the prompt extent ended.
            composed.extend_from_slice(&root);
            let mut remounted = boundary.clone();
            if let Some(seed) = seed_fork {
                apply_seed_fork(&mut remounted, seed);
            }
            composed.push(remounted);
            let start = continuation
                .dyn_frames
                .iter()
                .position(|f| frame_activation(f) == activation)
                .map_or(continuation.dyn_frames.len(), |p| p + 1);
            composed.extend_from_slice(&continuation.dyn_frames[start..]);
        }
    }
    composed
}

/// ADR-088 §1.1: remount `boundary`'s state view from an extracted
/// handle's frozen seed: fresh state identity, per-slot fresh cells
/// holding clones of the seed cells' values (the seed cells are private
/// copies frozen at extraction, so the fork reads exactly the extraction
/// snapshot; the cloned VALUES stay shared by reference — slot-level
/// isolation only), and a derived mapping keyed (source identity, slot)
/// → the fork's cell so pre-resume closures map onto the branch. Every
/// ancestor key the captured boundary already carried is remapped onto
/// the same fresh cells (constraint ②: old closures survive any
/// derivation depth); sibling keys never enter.
fn apply_seed_fork(boundary: &mut DynFrame, seed: &crate::vm::types::SeedFork) {
    let DynFrame::EffectHandler {
        state_identity,
        states,
        derived,
        ..
    } = boundary
    else {
        return;
    };
    let fresh: Vec<Gc<RefCell<BindingCell>>> = seed
        .values
        .iter()
        .map(|(_, cell)| {
            let value = match &*cell.borrow() {
                BindingCell::Bound(value) => value.clone(),
                _ => Value::Nil,
            };
            Gc::new(RefCell::new(BindingCell::Bound(value)))
        })
        .collect();
    let old_derived = std::mem::take(derived);
    for (key, _) in old_derived.iter() {
        if let Some(cell) = fresh.get(key.1 as usize) {
            derived.push((*key, cell.clone()));
        }
    }
    for (i, (slot, _)) in seed.values.iter().enumerate() {
        if let Some(cell) = fresh.get(i) {
            derived.push(((seed.source_identity, *slot), cell.clone()));
        }
    }
    *state_identity = next_prompt_activation();
    *states = fresh;
}

/// ADR-088 §1.1: derive a branch state view from `source`'s effective
/// slots (the live frame for a clause-local resume, the captured boundary
/// for the defensive raw-inside-branch case): fresh state identity,
/// per-slot fresh cells (shallow value clones), and a derived mapping
/// keyed (source identity, slot) → the new cell, with the source's own
/// ancestor keys remapped onto the same fresh cells (constraint ②) and
/// sibling keys never entering. `None` when either frame carries no
/// state view — the stateless path stays untouched.
fn fork_state_frame(boundary: &DynFrame, source: &DynFrame) -> Option<DynFrame> {
    let (
        DynFrame::EffectHandler { .. },
        DynFrame::EffectHandler {
            state_identity: source_id,
            states: source_states,
            derived: source_derived,
            ..
        },
    ) = (boundary, source)
    else {
        return None;
    };
    if source_states.is_empty() {
        // Zero-state fast path: no declared state — no state view to
        // fork. The caller keeps the re-armed boundary as-is; a
        // zero-state prompt's state identity is never consulted by
        // descriptor resolution, so skipping the mint and the frame
        // clone changes nothing observable.
        return None;
    }
    let mut fresh: Vec<Gc<RefCell<BindingCell>>> = Vec::with_capacity(source_states.len());
    for cell in source_states.iter() {
        let value = match &*cell.borrow() {
            BindingCell::Bound(value) => value.clone(),
            _ => return None,
        };
        fresh.push(Gc::new(RefCell::new(BindingCell::Bound(value))));
    }
    let mut derived: Vec<((u64, u32), Gc<RefCell<BindingCell>>)> =
        Vec::with_capacity(source_derived.len() + fresh.len());
    for (key, _) in source_derived.iter() {
        if let Some(cell) = fresh.get(key.1 as usize) {
            derived.push((*key, cell.clone()));
        }
    }
    for (slot, _) in fresh.iter().enumerate() {
        derived.push(((*source_id, slot as u32), fresh[slot].clone()));
    }
    let mut forked = boundary.clone();
    if let DynFrame::EffectHandler {
        state_identity,
        states,
        derived: forked_derived,
        ..
    } = &mut forked
    {
        *state_identity = next_prompt_activation();
        *states = fresh;
        // The mapping IS the fork: without installing it the branch
        // frame keeps the captured boundary's (usually empty) derived
        // table and every ancestor closure falls back to its origin
        // cell, breaking constraint ② at the first derivation level.
        *forked_derived = derived;
    }
    Some(forked)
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
    let composed;
    let chain = match (
        continuation.boundary_frame.as_ref(),
        continuation.resume_dyn_base.as_ref(),
    ) {
        (Some(boundary), Some(base)) => {
            composed = compose_relative_chain(continuation, boundary, base);
            composed.as_slice()
        }
        _ => {
            // Whole-chain snapshots include the caller-owned prefix that
            // the unwind kept live. Reinstall only this activation's suffix.
            let inherited = dyn_frames.frames.borrow().len();
            &continuation.dyn_frames[inherited.min(continuation.dyn_frames.len())..]
        }
    };
    for frame in chain {
        match frame {
            DynFrame::Extent {
                payload: ExtentPayload::Hooks { before, policy, .. },
                id,
                ..
            } => {
                // NOTE: no release-token refusal here. Every transfer
                // that carries a USER-held continuation was already
                // refused at its invoke gate (call_value, the compiled
                // call face, call/apply — typed and catchable, before
                // the transfer starts). The transfers that REACH this
                // boundary without a gate are the internally captured
                // pendings (a clause's caller rest, a handle exit): any
                // `:deny` extent in their captured chain was live at the
                // capture site, and when the resumed body exited it
                // through its own EndDynamicWind the copy here is simply
                // stale — refusing the delivery of the caller's own rest
                // would escape through the run loop's `?` past every
                // catchable handler. The reinstated frame keeps the
                // shared release token: a later real exit skips its
                // hook, and any genuine re-entry still hits the gate's
                // typed refusal.
                // Only the `:each-exit` cell replays the entry hook on a
                // genuine re-entry; the `:once` cells never re-establish
                // the resource. The legacy cell (no policy) replays as
                // WP-06 slice 2 defined.
                let replay = policy.as_ref().is_none_or(|p| p.replays_entry());
                if replay
                    && !skip_before.contains(id)
                    // A policy extent's absent entry hook is `nil` and
                    // replays nothing; the legacy cell's `before` is
                    // always a real thunk (its open instruction calls it).
                    && (*before != Value::Nil)
                {
                    call_value(before.clone(), Vec::new(), engine)?;
                }
            }
            DynFrame::Extent {
                payload:
                    ExtentPayload::Cleanups {
                        cleanup_fns,
                        release,
                    },
                owner,
                ..
            } => {
                // ADR-063 clause 3: unwind-protect is one-shot. A cleanup
                // that already executed (its shared release token is
                // consumed — marked on the live frame, an earlier escape,
                // or an earlier re-entry) is reinstated discharged — a
                // later unwind or normal exit pops it without re-running.
                // A cleanup the reentry path BYPASSED is compensated at
                // the reentry boundary, exactly once.
                // The claim is ATOMIC and precedes the hook: a re-entrant
                // hook inside the compensation can never re-open this
                // cleanup (the shared `consume_once` protocol).
                if release.consume_once() {
                    let captured = continuation
                        .frames
                        .get(*owner)
                        .unwrap_or(&continuation.current);
                    let mut locals = captured.locals.clone();
                    let failure = run_cleanup_fns(
                        &captured.module,
                        cleanup_fns,
                        &mut locals,
                        &captured.env,
                        engine,
                    );
                    if let Some(e) = failure {
                        return Err(e);
                    }
                }
                // The reinstated copy shares the SAME release token — its
                // discharge state travels with it, no per-copy flag.
                dyn_frames.frames.borrow_mut().push(frame.clone());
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
            error_envs: captured.error_envs.clone(),
            source_id: captured.source_id,
            pc: captured.pc,
            call_pc: captured.call_pc,
            decline_token: captured.decline_token,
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
        // ADR-088 §3: an EMPTY carried sequence is a real zero-values
        // delivery — set the register so the request point's mv context
        // observes zero values, distinct from one nil (None → clear →
        // primary fallback). Mirror-boundary captures (pause/restore,
        // plain effect slices) carry None and keep the ADR-050
        // single-value contract.
        Some(values) => crate::mvalues::set((**values).clone()),
        None => crate::mvalues::clear(),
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
    cleanup_fns: &[usize],
    locals: &mut [LocalSlot],
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Option<EvalError> {
    let mut first_failure: Option<EvalError> = None;
    for &idx in cleanup_fns {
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

/// ADR-088 §3 `discard`: end the still-owned suspended activation of a
/// closed handle, innermost-first, exactly once — WITHOUT restarting the
/// snapshot (no fake cancellation, no FiberCancelled, no legacy-catch
/// skipping): the interior records of the matched Prompt — strictly
/// above the boundary — run their normal dissolution primitives
/// (`unwind-protect` cleanups with the captured frame's locals/env,
/// extent/`dynamic-wind` after hooks under the policy's release
/// discipline). Frames at or below the boundary belong to the caller's
/// world and stay untouched; a resume commit transferred the exit
/// obligations to the live branch (`owned = false`), so a live branch —
/// an `:each-exit` one included — is never taken down here. The takedown
/// runs nested in the live loop: the hooks and cleanups share the
/// caller's live dynamic chain, which stays intact.
pub(crate) fn discard_owned_extents(
    engine: &dyn EvalEngine,
    continuation: &Continuation,
) -> Result<(), EvalError> {
    let Some(boundary) = continuation.boundary_frame.as_ref() else {
        return Ok(());
    };
    let Some(activation) = frame_activation(boundary) else {
        return Ok(());
    };
    // The interior increment: everything strictly above this Prompt's
    // boundary in the captured chain (the same cut compose_relative_chain
    // rebuilds on a resume).
    let start = continuation
        .dyn_frames
        .iter()
        .position(|f| frame_activation(f) == Some(activation))
        .map_or(continuation.dyn_frames.len(), |p| p + 1);
    let captured = |owner: usize| {
        continuation
            .frames
            .get(owner)
            .unwrap_or(&continuation.current)
    };
    // Ownership transfer FIRST (Main review #7E1D): the takedown takes
    // over every owned interior record — UnwindProtect AND Wind, whatever
    // the policy — by dropping each stale live copy from the caller's
    // chain BEFORE any hook runs. A failing hook therefore can never be
    // re-run by the later handle-exit unwind (the old `?`-before-remove
    // ordering double-ran a failing `:each-exit`), and the innermost-first
    // pass below is the only executor left. Keyed on ownership, not
    // `policy.is_none()`: an explicit `(:cleanup :each-exit)` policy is
    // `Some` and needs the transfer exactly like the legacy cell.
    // Tombstones were rejected: a legacy/`:each-exit` Wind has no
    // discharged representation — blanking its `after` would trip the
    // walk's deliberate calling-nil error — while removal keeps every
    // End*-pairing legal (the removed frames belong to the ended
    // suspended activation whose End* never executes again; the boundary
    // frame and everything at/below it stay, so EndEffectHandler pairing
    // and the call-depth owner coordinates are untouched).
    // Borrow the interior slice directly — the live-chain rewrite below
    // never touches the snapshot's own vec, so no clone is needed; ID
    // membership is one HashSet pass, not a live×owned rescan.
    let owned = &continuation.dyn_frames[start..];
    let taken: std::collections::HashSet<u64> = owned
        .iter()
        .filter_map(|f| match f {
            DynFrame::Extent { id, .. } => Some(*id),
            _ => None,
        })
        .collect();
    VM_DYN_FRAMES.with(|slot| {
        if let Some((_, chain)) = slot.borrow().as_ref() {
            chain.frames.borrow_mut().retain(|f| match f {
                DynFrame::Extent { id: i, .. } => !taken.contains(i),
                _ => true,
            });
        }
    });
    // Run ALL still-owned dissolutions innermost-first; the FIRST failure
    // is kept (run_cleanup_fns' own first-failure rule) and the remaining
    // hooks still run — the same discipline both unwind paths apply. No
    // early return: a failing inner cleanup must not strand an outer
    // extent's after hook (the takedown owns them all now).
    let mut first_failure: Option<EvalError> = None;
    for frame in owned.iter().rev() {
        match frame {
            DynFrame::Extent {
                payload:
                    ExtentPayload::Cleanups {
                        cleanup_fns,
                        release,
                    },
                owner,
                ..
            } => {
                // The discharge is marked BEFORE the cleanup enters (the
                // shared one-shot contract): even if the budget stops the
                // cleanup mid-way, no other copy of this activation —
                // live or captured — can re-run it.
                // The claim is ATOMIC and precedes the hook (the shared
                // `consume_once` protocol): even if the budget stops the
                // cleanup mid-way, no other copy of this activation —
                // live or captured — can re-run it.
                if !release.consume_once() {
                    continue;
                }
                let src = captured(*owner);
                let mut locals = src.locals.clone();
                if let Some(e) =
                    run_cleanup_fns(&src.module, cleanup_fns, &mut locals, &src.env, engine)
                    && first_failure.is_none()
                {
                    first_failure = Some(e);
                }
            }
            DynFrame::Extent {
                payload: ExtentPayload::Hooks { after, policy, .. },
                ..
            } => {
                // The real-exit protocol: consume the release token BEFORE
                // the after hook. `owned` guarantees no live branch shares
                // this extent, so consuming here cannot strand one.
                let run_after = policy.as_ref().is_none_or(|p| p.consume_for_exit());
                if run_after && *after != Value::Nil {
                    if let Err(e) = call_value(after.clone(), Vec::new(), engine)
                        && first_failure.is_none()
                    {
                        first_failure = Some(e);
                    }
                }
            }
            _ => {}
        }
    }
    match first_failure {
        Some(e) => Err(e),
        None => Ok(()),
    }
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

/// FIX-LIB-2 boundary stamping (see `RunState::tail_origin`): the origin
/// is the call site of the most recent source-ful frame that entered the
/// current stdlib region. Called at EVERY frame entry — tail rebinds
/// (before the rebind overwrites `source_id`/`fn_index`, so the old
/// frame's identity is what a stamp records) and plain `Outcome::Call`
/// switches alike:
///
/// - callee is a USER module → clear (the user frame resolves its own
///   spans; no stale origin may outlive the boundary — PerfReview fix 2:
///   user A tail-calls user B, B plain-calls stdlib and errors must
///   attribute B's call site, not A's);
/// - callee is stdlib/source-less and the CALLER is user → stamp the
///   caller's call site (`span_at` runs only on this genuine boundary
///   branch, so a hot user→user tail pays no span work — PerfReview
///   fix 1);
/// - caller is itself stdlib/unbound → the chain's origin rides through.
fn stamp_tail_origin(state: &mut RunState<'_>, engine: &dyn EvalEngine, callee_is_user: bool) {
    state.tail_origin = if callee_is_user {
        None
    } else if source_is_user(state.source_id, engine) {
        span_at(
            &state.module,
            state.fn_index,
            state.fault_pc,
            state.source_id,
        )
    } else {
        state.tail_origin
    };
}

/// Whether a bound source identity names a USER source (engine-shipped
/// stdlib excluded). One `is_stdlib` set read — no span resolution.
fn source_is_user(id: Option<crate::span::SourceId>, engine: &dyn EvalEngine) -> bool {
    matches!(id, Some(id) if !engine.source_map().is_stdlib(id))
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
        "deflayer" => crate::special::layer_forms::do_deflayer(&forms, &None, env, engine),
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
        || !matches!(parts.front(), Some(Value::Keyword(kind)) if kind == "local" || kind == "capture" || kind == "state-load")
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
    let value = super::frontend::macro_of_function(&name, &function);
    // R-MOD-13 遮蔽登记: the unified user-definition gate.
    env.check_definition_shadow(&name)?;
    // Compiled macros occupy the function namespace exclusively.
    env.set_fn(name, value.clone());
    Ok(value)
}

/// ADR-098 决定 1/2: install one file-header module unit on the VM face.
/// The header rides in the exports slot as `{:clauses [...]}` — the only
/// payload shape, empty headers included. The module env hangs under the
/// prelude tier (never the requiring scope), installs the header's
/// requires, reexports and prelude mask, then runs the body closure. The
/// header's export surface is the module's only one: a body-level
/// `(export …)` is refused, so nothing declared inside the body merges.
pub(crate) fn install_module(
    name: Value,
    payload: Value,
    body: Value,
    engine: &dyn EvalEngine,
    doc: Option<crate::doc::Doc>,
) -> Result<Value, EvalError> {
    let Value::Map(payload) = &payload else {
        return Err(EvalError::invalid_form(
            "module header payload must be a map {:clauses [...]}",
        ));
    };
    let clauses = match payload.get(&Value::Keyword("clauses".into())) {
        Some(Value::Vector(items)) | Some(Value::List(items, _)) => items,
        _ => {
            return Err(EvalError::invalid_form(
                "module header payload must carry a :clauses sequence",
            ));
        }
    };
    // The ONE module declaration parser (ADR-098 决定 1): the name must be
    // a `/`-path symbol — the keyword and dotted spellings are retired —
    // and every clause is a literal header clause. The compiler already
    // ran it; running it here keeps the runtime face authoritative.
    let mut args: Vec<Sexp> = Vec::with_capacity(clauses.len() + 1);
    args.push(match &name {
        Value::Symbol(s) => Sexp::Symbol(s.clone(), None),
        Value::Keyword(k) => Sexp::Keyword(k.clone(), None),
        other => return Err(EvalError::type_error("module name", other.value_type())),
    });
    for clause in clauses.iter() {
        args.push(crate::macros::value_to_sexp(clause)?);
    }
    let declaration = crate::module::parse_module_declaration(&args)?;
    let name = declaration.segments;
    let header = declaration.header;
    let Value::Function(function) = body else {
        return Err(EvalError::type_error("function", body.value_type()));
    };
    // ADR-098 决定 3: the module sees the prelude tier plus its own header
    // requires — never the requiring scope's private bindings.
    let module_env = Gc::new(Env::new(Some(crate::special::module_forms::prelude_env(
        engine,
    ))));
    // The module is marked defining BEFORE its header requires run
    // (R-MOD-13 循环): a header require of this name — direct, or
    // through the A→B→A chain — hits the typed circular error instead
    // of re-entering the loader and recursing to a stack overflow.
    // A failed install ends the definition so a retry starts clean.
    engine.begin_module_definition(&name)?;
    let mut scope = crate::module::ModuleScope {
        module: Some(name.join(".")),
        ..Default::default()
    };
    let mut reexported: Vec<String> = Vec::new();
    if let Err(error) = (|| -> Result<(), EvalError> {
        for spec in &header.requires {
            crate::special::module_forms::install_require_spec(
                spec,
                &mut scope,
                &module_env,
                engine,
            )?;
        }
        scope.shadow.extend(header.shadow.iter().cloned());
        crate::special::module_forms::install_prelude_mask(&header, &mut scope, engine)?;
        for reexport in &header.reexports {
            reexported.extend(crate::special::module_forms::install_reexport(
                &module_env,
                reexport,
                engine,
            )?);
        }
        module_env.set_module_scope(scope);
        Ok(())
    })() {
        engine.end_module_definition(&name);
        return Err(error);
    }

    let mut function = (*function).clone();
    function.env = module_env.clone();
    // The module stays marked as defining (since before the header
    // requires): a require of this name during the body is a typed
    // circular error (ADR-024 细则).
    let result = call_value(Value::Function(Gc::new(function)), Vec::new(), engine);
    engine.end_module_definition(&name);
    let result = result?;

    let mut exports = header.exports.clone();
    for export in reexported {
        if !exports.contains(&export) {
            exports.push(export);
        }
    }
    let module = crate::module::Module {
        name,
        env: module_env,
        exports,
        // The file module's source is the registration the compiling
        // context made for the unit being executed — the same context,
        // the same text, no re-read and no fresh registration. A frozen
        // image then keeps the original source for doc queries.
        source: crate::vm::types::active_compilation_source_id(engine.source_map()),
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
    let (qualifier, mut index) = match forms.get(1) {
        Some(Sexp::Keyword(kind, _)) if kind == "before" => (MethodQualifier::Before, 2),
        Some(Sexp::Keyword(kind, _)) if kind == "after" => (MethodQualifier::After, 2),
        Some(Sexp::Keyword(kind, _)) if kind == "around" => (MethodQualifier::Around, 2),
        _ => (MethodQualifier::Primary, 1),
    };
    // ADR-089 决定 2: `:in Layer` follows the specializer list — a `:in`
    // in the qualifier position is the pinned misplacement.
    if matches!(forms.get(1), Some(Sexp::Keyword(kind, _)) if kind == "in" || kind == ":in") {
        return Err(EvalError::invalid_form(
            "defmethod :in follows the specializer list: (defmethod gf qualifier? (specs...) :in Layer body...)",
        ));
    }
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

    index += 1;

    // ADR-089 决定 2: the optional `:in Layer` marker AFTER the
    // specializer list (the official source shape). The layer is a name
    // bound to a layer value in the env at defmethod time; the method
    // hangs on the LAYER's own table, never the base one.
    let mut layer: Option<u32> = None;
    if matches!(forms.get(index), Some(Sexp::Keyword(kind, _)) if kind == "in" || kind == ":in") {
        let layer_name = match forms.get(index + 1) {
            Some(Sexp::Symbol(s, _)) => s.clone(),
            _ => {
                return Err(EvalError::invalid_form(
                    "defmethod :in requires a layer name",
                ));
            }
        };
        let value = env
            .get_checked(&layer_name)?
            .ok_or_else(|| EvalError::custom(format!("no layer named {layer_name}")))?;
        layer = Some(crate::zos::layer::LayerObject::layer_id(&value)?);
    }
    let Value::Function(body) = body else {
        return Err(EvalError::type_error("function", body.value_type()));
    };
    // ADR-081 决定 7: the same typed target failures as the AST and
    // meta faces.
    let gf = crate::zos::gf::resolve_method_target(env, name)?;
    let method = Gc::new(Method {
        specializers,
        qualifier,
        body,
        doc: std::cell::RefCell::new(doc),
    });
    match layer {
        // The layer's own table — the base table stays untouched, so a
        // call outside the layer keeps the base behavior.
        Some(layer_id) => gf.add_layer_method(layer_id, method),
        None => gf.add_method(method),
    }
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
        EvalError::ResumeWithRequest { span, .. } => span,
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
        | EvalError::TypeCheck { span, .. }
        | EvalError::DivisionByZero { span }
        | EvalError::RecurNotTail { span }
        | EvalError::RecurWithoutLoop { span }
        | EvalError::Cancelled { span, .. }
        | EvalError::FiberCancelled { span, .. }
        | EvalError::CleanupSuspensionRefused { span, .. }
        | EvalError::EffectCannotResume { span }
        | EvalError::CapabilityDenied { span, .. }
        | EvalError::ContinuationBarrier { span, .. }
        | EvalError::ReleasedResourceReentered { span, .. }
        | EvalError::InvalidExtentOptionCombination { span, .. }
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
    // ADR-098 决定 3: inside a module scope the engine-root fallback
    // is closed — the requiring scope's private bindings never reach
    // the module body.
    if !lexical_env.in_module_scope()
        && let Some(v) = engine.env().get_checked(name)?
    {
        return Ok(v);
    }
    if let Some(v) = crate::special::module_forms::resolve_qualified_in(engine, lexical_env, name) {
        return Ok(v);
    }
    Err(EvalError::symbol_not_found(name))
}
/// Chain-wide read that reports absence instead of raising — the
/// defconstant idempotence compare needs "is there an existing binding"
/// as data, not a SymbolNotFound.
pub(crate) fn lookup_global_opt(
    engine: &dyn EvalEngine,
    name: &str,
    lexical_env: &Gc<Env>,
) -> Result<Option<Value>, EvalError> {
    if let Some(v) = lexical_env.get_checked(name)? {
        return Ok(Some(v));
    }
    if !lexical_env.in_module_scope()
        && let Some(v) = engine.env().get_checked(name)?
    {
        return Ok(Some(v));
    }
    Ok(crate::special::module_forms::resolve_qualified_in(
        engine,
        lexical_env,
        name,
    ))
}
/// The chain-wide existing value behind a reserved local cell (R-EVAL-10
/// defconstant): a bound cell IS the value; an unbound cell defers to its
/// fallback; a pending definition reports UninitializedBinding.
fn constant_existing(
    cell: &BindingCell,
    name: &str,
    engine: &dyn EvalEngine,
) -> Result<Option<Value>, EvalError> {
    match cell {
        BindingCell::Bound(current) => Ok(Some(current.clone())),
        // ADR-088 §1.1: a descriptor never backs a user binding, so a
        // defconstant over it is a typed internal failure, not a value.
        BindingCell::State { .. } => Err(EvalError::custom(
            "state descriptor read outside a state-slot reference",
        )),
        BindingCell::Unbound {
            fallback,
            definition_site,
            ..
        } => match (fallback, definition_site) {
            (_, Some(site)) => Err(EvalError::uninitialized_binding(name, Some(*site))),
            (Some(BindingFallback::Cell(inner)), _) => match &*inner.borrow() {
                BindingCell::Bound(current) => Ok(Some(current.clone())),
                BindingCell::State { .. } => Err(EvalError::custom(
                    "state descriptor read outside a state-slot reference",
                )),
                BindingCell::Unbound { .. } => Ok(None),
            },
            (Some(BindingFallback::Global(global, env)), _) => {
                lookup_global_opt(engine, global, env)
            }
            (None, _) => Ok(None),
        },
    }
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
    // ADR-087 定义处卫生 scoped route: a defsite spelling is the
    // compiler-lowered lane key of a macro expansion's private-binding
    // reference (`compiler_form` lowers a dsref node to its marker
    // spelling). It resolves ONLY through the env lane — strict Lisp-2
    // (Fn/Call read the lane's function slot, Value the value slot) —
    // and never through a public namespace. A user-supplied spelling
    // cannot reach here: the lexer terminates atoms at the marker, so
    // source cannot name a lane key, and the eval route refuses marker
    // spellings at the symbol seam.
    if crate::hygiene::is_defsite_spelling(name) {
        path.clear();
        let slots = env
            .get_defsite(name)
            .or_else(|| crate::special::module_forms::defsite_relocate(engine, name));
        let slots = slots.ok_or_else(|| EvalError::symbol_not_found(name.to_string()))?;
        let resolved = match ns {
            SlotNs::Value => slots.1,
            SlotNs::Fn | SlotNs::Call => slots.0,
        };
        return match resolved {
            Some(value) => Ok(SlotTarget::Uncached(value)),
            None if matches!(ns, SlotNs::Value) => Err(EvalError::function_hint(name)),
            None => Err(EvalError::symbol_not_found(name.to_string())),
        };
    }
    let root = engine.env();
    let walk_fns = matches!(ns, SlotNs::Fn | SlotNs::Call);
    // ADR-087 prelude 定制: a prelude mask on the frame's chain filters
    // ONLY the prelude tier — the shared base env at the chain's
    // outermost frame. The walk continues past the module env that owns
    // the mask (own slots checked first, so module definitions, landed
    // imports and any intervening non-prelude scope keep winning), and
    // the base env's own bindings are skipped once the chain below it
    // carries a mask for this name. The mask is static per module env —
    // installed before the body runs — so the ADR-039 generation-keyed
    // cache never captures a hidden name: the recorded path lists only
    // envs the walk actually visited, and the base env (never visited
    // under a mask) is immutable.
    let mut masked = false;
    if walk_fns {
        // Function and call slots share the same strict function-only walk.

        let mut cursor: Option<&Gc<Env>> = Some(env);
        while let Some(scope) = cursor {
            if masked && scope.parent_handle().is_none() {
                break;
            }
            path.push((scope.id(), scope.generation()));
            if let Some(value) = scope.get_fn_owned_checked(name)? {
                return Ok(SlotTarget::Chain {
                    capture: scope.clone(),
                    value,
                });
            }
            masked = masked || scope.scope_hides(name);
            cursor = scope.parent_handle();
        }
        let mut root_path = Vec::new();
        // ADR-098 决定 3: inside a module scope the engine-root fallback
        // is closed — the requiring scope's private bindings never reach
        // the module body. The prelude tier is reached LEXICALLY (the
        // module env hangs under it), so nothing the module may see is
        // lost by this.
        let mut root_cursor: Option<&Gc<Env>> = (!env.in_module_scope()).then_some(root);
        while let Some(scope) = root_cursor {
            if masked && scope.parent_handle().is_none() {
                break;
            }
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
        if let Some(value) =
            crate::special::module_forms::resolve_qualified_fn_in(engine, env, name)
        {
            return Ok(SlotTarget::Uncached(value));
        }
        return match ns {
            SlotNs::Fn => {
                if crate::special::is_special_form_name(name) {
                    Err(EvalError::special_form_hint(name))
                } else if name.contains('/') {
                    // A slashed miss is a module-qualified reference that
                    // resolved to no module: the plain typed miss, never
                    // the #' hint — the name already IS the function
                    // reference spelling (the Value slot's hint guard and
                    // the AST face agree).
                    Err(EvalError::symbol_not_found(name))
                } else {
                    Err(EvalError::function_hint(name))
                }
            }
            SlotNs::Call => {
                if env.get_checked(name)?.is_some()
                    || (!env.in_module_scope() && root.get_checked_gated(name, masked)?.is_some())
                    || crate::special::module_forms::resolve_qualified_in(engine, env, name)
                        .is_some()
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
        if masked && scope.parent_handle().is_none() {
            break;
        }
        path.push((scope.id(), scope.generation()));
        let hit = scope.get_owned_checked(name)?;
        if let Some(value) = hit {
            return Ok(SlotTarget::Chain {
                capture: scope.clone(),
                value,
            });
        }
        masked = masked || scope.scope_hides(name);
        cursor = scope.parent_handle();
    }
    let mut root_path = Vec::new();
    let mut root_cursor: Option<&Gc<Env>> = (!env.in_module_scope()).then_some(root);
    while let Some(scope) = root_cursor {
        if masked && scope.parent_handle().is_none() {
            break;
        }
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
    if let Some(value) = crate::special::module_forms::resolve_qualified_in(engine, env, name) {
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
            if !name.contains('/')
                && (env.get_fn(name).is_some()
                    || (!env.in_module_scope() && root.get_fn_gated(name, masked).is_some()))
            {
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
    #[inline]
    fn verify_and_read(&self, env: &Gc<Env>, engine: &dyn EvalEngine, site: u64) -> Option<Value> {
        // Borrow the chain without cloning any Gc<Env> on hit; read the
        // cached slot value directly from the verified holder.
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
                let mut root_holder: Option<&Gc<Env>> = None;
                for (id, generation) in &self.root_path {
                    let scope = cursor?;
                    if scope.id() != *id || scope.generation() != *generation {
                        return None;
                    }
                    cursor = scope.parent_handle();
                    root_holder = Some(scope);
                }
                root_holder?.slot_value(site)
            }
            None => holder?.slot_value(site),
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
            if let Some(value) = evidence.verify_and_read(env, engine, self.site) {
                return Ok(value);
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
    // ADR-098 决定 3: inside a module scope the engine-root fallback is
    // closed — a module never mutates the requiring scope's bindings.
    if !lexical_env.in_module_scope() && engine.env().set_global(name, value.clone()) {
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

#[cfg(test)]
mod root_consult_contract {
    use super::*;
    use crate::bootstrap::{self, ModuleRoots};

    #[test]
    fn root_consult_inside_extent() {
        let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("language context");
        crate::vm::loader::run_source(
            &ctx,
            "rootdef",
            "(def zio--h (handler (:step () (resume :v))))",
        )
        .expect("handler def");
        let h = ctx.env.get("zio--h").expect("handler value");
        ctx.set_root_io_handler(h);
        // ADR-091 §3.1: the consult answers the perform through the
        // installer prompt, the clause's resume delivers into the caller.
        let plain = crate::vm::loader::run_source(&ctx, "probe1", "(perform :step)")
            .expect("plain consult delivers the clause resume value");
        assert_eq!(plain, Value::Keyword("v".into()));
        // The consult prompt lives INSIDE a user extent: the resumed body
        // re-enters and leaves the extent cleanly, and the `:once` cleanup
        // runs exactly once. (Reentry denial is pinned by the extent
        // pairing contracts, not here.)
        let out = crate::vm::loader::run_source(
            &ctx,
            "probe",
            "(let ((log (make-cell []))) \
              (def out (%with-extent {:cleanup :once :reentry :deny \
                                     :after (fn () (cell-set! log (conj (cell-get log) :close)))} \
                 (do (cell-set! log (conj (cell-get log) :enter)) \
                     (cell-set! log (conj (cell-get log) (perform :step))) \
                     (cell-set! log (conj (cell-get log) :body)) \
                     :body-end))) \
              [(cell-get log) out])",
        )
        .expect("consult under a user extent completes with its cleanup");
        let expected_log = Value::Vector(Arc::new(im::Vector::from(vec![
            Value::Keyword("enter".into()),
            Value::Keyword("v".into()),
            Value::Keyword("body".into()),
            Value::Keyword("close".into()),
        ])));
        let expected = Value::Vector(Arc::new(im::Vector::from(vec![
            expected_log,
            Value::Keyword("body-end".into()),
        ])));
        assert_eq!(out, expected);
        // A non-matching op keeps its typed refusal: the live consult
        // prompt declines the walk, the re-offer guard refuses a second
        // install, no recursion — and the refusal carries the ORIGINAL
        // perform site's span (the consult re-perform request rode it).
        let err = crate::vm::loader::run_source(
            &ctx,
            "probe2",
            "(%with-extent {:cleanup :once :reentry :deny :after (fn () nil)} \
              (perform :unhandled-op))",
        )
        .expect_err("an op outside the root handler stays typed-unhandled");
        match err {
            EvalError::UnhandledEffect(op, span) => {
                assert_eq!(op, ":unhandled-op");
                let located = span
                    .span
                    .as_ref()
                    .map(|s| (s.line, s.col))
                    .expect("the refusal carries the original perform site's span");
                assert_eq!(located, (1, 13), "span locates the user's perform form");
            }
            other => panic!("expected UnhandledEffect, got {other}"),
        }
    }
}

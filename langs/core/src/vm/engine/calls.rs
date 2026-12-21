//! Call/TailCall/Return dispatch and inline native fast paths.

use super::*;

/// Recognize only the registered core native primitive, not an arbitrary
/// host NativeFunction that happens to reuse its display name. This keeps
/// the frame-native call path and ADR-079 host-callback boundary aligned.
pub(super) fn is_core_native_primitive(
    nf: &crate::value::NativeFn,
    name: &str,
    category: &str,
) -> bool {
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
#[inline(never)]
pub(super) fn dispatch_call_primitive<'a>(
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
    // Zero-alloc fast path for `(call f args...)` when callee is a compiled
    // function or a pure/arithmetic native: avoids draining into a heap Vec
    // and shifting with `remove(0)` on every HOF callback (`map`, `mapv`,
    // `reduce`, `filter`, `sort`).
    if !spread && start < state.stack.len() {
        let arg_start = start + 1;
        match &state.stack[start] {
            Value::NativeFunction(nf) => {
                use crate::value::NativeKind;
                let kind = nf.kind();
                match kind {
                    NativeKind::Pure
                    | NativeKind::Add
                    | NativeKind::Sub
                    | NativeKind::Mul
                    | NativeKind::Div
                    | NativeKind::Lt
                    | NativeKind::Le
                    | NativeKind::Gt
                    | NativeKind::Ge
                    | NativeKind::NumEq
                    | NativeKind::OnePlus
                    | NativeKind::Get
                    | NativeKind::Count => {
                        let args = &state.stack[arg_start..];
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
                            None => nf.call(args, engine)?,
                        };
                        state.stack.truncate(start - 1);
                        if tail {
                            return Ok(Outcome::Return(result));
                        }
                        state.stack.push(result);
                        return Ok(Outcome::Continue);
                    }
                    _ => {}
                }
            }
            Value::Function(f) if f.compiled.is_some() => {
                let obs = engine.observation();
                if !obs.is_active() && !obs.teaching_active() && obs.has_depth_headroom() {
                    if let Some((val, leaf_fuel)) = super::dispatch::eval_leaf_i64_call(
                        f,
                        &state.stack[arg_start..],
                        engine.env(),
                    ) {
                        if !crate::vm::scheduler::charge_reduction() {
                            engine.spend(leaf_fuel)?;
                            state.stack.truncate(start - 1);
                            if tail {
                                return Ok(Outcome::Return(val));
                            }
                            state.stack.push(val);
                            return Ok(Outcome::Continue);
                        }
                    }
                }
                let arg_count = state.stack.len() - arg_start;
                let func_gc = match std::mem::replace(&mut state.stack[start], Value::Nil) {
                    Value::Function(f) => f,
                    _ => unreachable!(),
                };
                let closure = func_gc.compiled.as_ref().expect("checked compiled");
                let target = match closure.module.functions.get(closure.fn_index) {
                    Some(t) => t,
                    None => {
                        state.stack[start] = Value::Function(func_gc);
                        return Err(EvalError::custom("closure references missing function"));
                    }
                };
                if obs.is_active() || obs.teaching_active() {
                    report_compiled_call(
                        engine,
                        target.name.as_deref(),
                        tail,
                        &state.stack[arg_start..],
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
                let tail = tail && !tail_discards_dynamic_scope(state);
                let same_module = Arc::ptr_eq(&state.module, &closure.module);
                let next_source = if same_module {
                    state.source_id
                } else {
                    match closure
                        .module
                        .source
                        .as_ref()
                        .map(|source| source.bind(&closure.module.name, engine))
                        .transpose()
                    {
                        Ok(src) => src,
                        Err(err) => {
                            state.stack[start] = Value::Function(func_gc);
                            return Err(err);
                        }
                    }
                };
                if tail {
                    let bind_res = {
                        let args_iter = state.stack.drain(arg_start..);
                        bind_locals_iter(
                            target,
                            &closure.captures,
                            args_iter,
                            arg_count,
                            &mut state.locals,
                        )
                    };
                    if let Err(err) = bind_res {
                        state.stack[start] = Value::Function(func_gc);
                        return Err(err);
                    }
                    state.stack.clear();
                    state.error_envs.clear();
                    if !same_module {
                        stamp_tail_origin(state, engine, source_is_user(next_source, engine));
                    }
                    state.source_id = next_source;
                    state.fn_index = closure.fn_index;
                    if !crate::gc::ptr_eq(&state.env, &func_gc.env) {
                        if let Some(top) = state.calls.last_mut() {
                            if top.env.is_none() {
                                top.env = Some(state.env.clone());
                            }
                        }
                        state.env = func_gc.env.clone();
                    }
                    state.pc = 0;
                    let switched = if same_module {
                        None
                    } else {
                        Some(Arc::clone(&closure.module))
                    };
                    return Ok(Outcome::Tail { module: switched });
                }
                let mut next_locals = state.locals_pool.pop().unwrap_or_default();
                if target.rest.is_none()
                    && closure.captures.is_empty()
                    && target.state_locals.is_empty()
                    && target.params.len() == arg_count
                    && target.locals == arg_count
                    && (arg_count == 1 || arg_count == 2)
                {
                    next_locals.clear();
                    if arg_count == 1 {
                        let a0 = state.stack.pop().unwrap();
                        next_locals.push(LocalSlot::Inline(BindingCell::Bound(a0)));
                    } else {
                        let a1 = state.stack.pop().unwrap();
                        let a0 = state.stack.pop().unwrap();
                        next_locals.push(LocalSlot::Inline(BindingCell::Bound(a0)));
                        next_locals.push(LocalSlot::Inline(BindingCell::Bound(a1)));
                    }
                    state.stack.truncate(start - 1);
                } else {
                    let bind_res = {
                        let args_iter = state.stack.drain(arg_start..);
                        bind_locals_iter(
                            target,
                            &closure.captures,
                            args_iter,
                            arg_count,
                            &mut next_locals,
                        )
                    };
                    if let Err(err) = bind_res {
                        state.stack[start] = Value::Function(func_gc);
                        return Err(err);
                    }
                    if !target.state_locals.is_empty() {
                        if let Err(err) =
                            consume_staged_state_locals(state, target, &mut next_locals)
                        {
                            state.stack[start] = Value::Function(func_gc);
                            return Err(err);
                        }
                    }
                    state.stack.truncate(start - 1);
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
                let same_env = crate::gc::ptr_eq(&state.env, &func_gc.env);
                return Ok(Outcome::Call {
                    module: if same_module {
                        None
                    } else {
                        Some(Arc::clone(&closure.module))
                    },
                    fn_index: closure.fn_index,
                    locals: next_locals,
                    env: if same_env {
                        None
                    } else {
                        Some(func_gc.env.clone())
                    },
                    source_id: next_source,
                    depth: depth_guard,
                    decline_token: None,
                });
            }
            _ => {}
        }
    }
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
                Value::List(lp) => {
                    let (items, spine_tail) = (&lp.items, &lp.tail);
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
pub(super) fn dispatch_value<'a>(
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
                    Rc::make_mut(&mut continuation).resume_dyn_base =
                        Some(state.dyn_frames.frames.borrow().clone());
                    if tail
                        && tail_resume_has_local_handler(state)
                        && tail_elision_sound(state, &continuation)
                    {
                        // A tail invocation whose handler body is in this
                        // frame chain has no caller rest to preserve; omit
                        // the pending target so tail effect chains stay O(1).
                        return Err(EvalError::continuation_transfer(continuation, *value));
                    }
                    let pending = continuation_pending_target(state);
                    return Err(EvalError::ContinuationTransfer {
                        continuation,
                        value,
                        pending: Some(Rc::new(pending)),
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
            let same_module = Arc::ptr_eq(&state.module, &closure.module);
            let target = closure
                .module
                .functions
                .get(closure.fn_index)
                .ok_or_else(|| EvalError::custom("closure references missing function"))?;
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
            let arg_count = args.len();
            let obs = engine.observation();
            if obs.is_active() || obs.teaching_active() {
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
            }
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
                if !crate::gc::ptr_eq(&state.env, &callee_env) {
                    if let Some(top) = state.calls.last_mut() {
                        if top.env.is_none() {
                            top.env = Some(state.env.clone());
                        }
                    }
                    state.env = callee_env.clone();
                }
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
                args.into_iter(),
                arg_count,
                &mut next_locals,
            )?;
            // ADR-088 §1.1 (P3, constraint ①): the adapter invocation —
            // `[:run-effect-handler-return]` IMMEDIATELY followed by this
            // `[:call]` — consumes the staged prompt view here, exactly
            // once, at the generic frame bind (shared with the direct
            // fast path below).
            if !target.state_locals.is_empty() {
                consume_staged_state_locals(state, target, &mut next_locals)?;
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
            // Install only after binding and depth admission have succeeded.
            if let Some(classes) = revisions {
                state.dyn_frames.frames.borrow_mut().push(DynFrame::Method {
                    owner: state.calls.len() + 1,
                    fiber: crate::vm::scheduler::current_fiber(),
                    classes,
                });
            }
            let same_env = crate::gc::ptr_eq(&state.env, &callee_env);
            return Ok(Outcome::Call {
                module: if same_module {
                    None
                } else {
                    Some(Arc::clone(&closure.module))
                },
                fn_index: closure.fn_index,
                locals: next_locals,
                env: if same_env { None } else { Some(callee_env) },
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
                        Rc::make_mut(&mut continuation).resume_dyn_base =
                            Some(state.dyn_frames.frames.borrow().clone());
                        if tail
                            && tail_resume_has_local_handler(state)
                            && tail_elision_sound(state, &continuation)
                        {
                            return Err(EvalError::continuation_transfer(continuation, *value));
                        }
                        let pending = continuation_pending_target(state);
                        return Err(EvalError::ContinuationTransfer {
                            continuation,
                            value,
                            pending: Some(Rc::new(pending)),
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
pub(super) fn exec_call<'a>(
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
                        | NativeKind::Div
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
                        NativeKind::SlotValue => {
                            crate::mvalues::clear();
                            let result = match crate::builtins::zos_access::try_fast_slot_value(
                                &state.stack[start..],
                            ) {
                                Some(res) => res?,
                                None => {
                                    let _barrier = crate::barrier::enter(
                                        crate::barrier::Boundary::HostCallback,
                                    );
                                    nf.call(&state.stack[start..], engine)?
                                }
                            };
                            state.stack.truncate(start - 1);
                            if tail {
                                return Ok(Outcome::Return(result));
                            }
                            state.stack.push(result);
                            return Ok(Outcome::Continue);
                        }
                        NativeKind::Get => {
                            crate::mvalues::clear();
                            let args = &state.stack[start..];
                            let result = match args {
                                [Value::Vector(v), Value::Integer(i)]
                                    if *i >= 0 && (*i as usize) < v.len() =>
                                {
                                    v[*i as usize].clone()
                                }
                                _ => nf.call(args, engine)?,
                            };
                            state.stack.truncate(start - 1);
                            if tail {
                                return Ok(Outcome::Return(result));
                            }
                            state.stack.push(result);
                            return Ok(Outcome::Continue);
                        }
                        NativeKind::Count => {
                            crate::mvalues::clear();
                            let args = &state.stack[start..];
                            let result = match args {
                                [Value::Vector(v)] => Value::Integer(v.len() as i64),
                                [Value::List(lp)] => Value::Integer(lp.items.len() as i64),
                                [Value::Nil] => Value::Integer(0),
                                _ => nf.call(args, engine)?,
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
                                    Rc::make_mut(&mut continuation).resume_dyn_base =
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
                                        pending: Some(Rc::new(pending)),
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
                                    return dispatch_resume_with(
                                        state,
                                        engine,
                                        *continuation,
                                        *delivery,
                                    );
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
            let is_compiled = matches!(
                &state.stack[start - 1],
                Value::Function(f) if f.compiled.is_some()
            );
            if is_compiled {
                // Move the callee Gc<Function> out of stack[start - 1] with zero
                // Arc<Closure> or Gc<Env> clones on the hot path.
                let func_gc = match std::mem::replace(&mut state.stack[start - 1], Value::Nil) {
                    Value::Function(f) => f,
                    _ => unreachable!(),
                };
                let closure = func_gc.compiled.as_ref().expect("checked compiled");
                let target = match closure.module.functions.get(closure.fn_index) {
                    Some(t) => t,
                    None => {
                        state.stack[start - 1] = Value::Function(func_gc);
                        return Err(EvalError::custom("closure references missing function"));
                    }
                };
                #[cfg(all(feature = "jit", target_arch = "x86_64", unix))]
                if closure.module.name == "core.zio" || closure.module.name == "hof.zio" {
                    if arg_count == 2
                        && matches!(
                            target.name.as_deref(),
                            Some("mapv") | Some("map") | Some("core--map-1")
                        )
                    {
                        if let (Value::Function(cb), Value::Vector(vec)) =
                            (&state.stack[start], &state.stack[start + 1])
                        {
                            if let Some(mapped) = crate::vm::jit::try_run_map_vec(cb, vec, engine) {
                                let result = if target.name.as_deref() == Some("mapv") {
                                    Value::Vector(Arc::new(mapped))
                                } else if mapped.is_empty() {
                                    Value::Nil
                                } else {
                                    Value::from_spine(Arc::new(mapped))
                                };
                                state.stack.truncate(start - 1);
                                if tail {
                                    return Ok(Outcome::Return(result));
                                }
                                state.stack.push(result);
                                return Ok(Outcome::Continue);
                            }
                        }
                    } else if arg_count == 2 && target.name.as_deref() == Some("filter") {
                        if let (Value::Function(cb), Value::Vector(vec)) =
                            (&state.stack[start], &state.stack[start + 1])
                        {
                            if let Some(filtered) =
                                crate::vm::jit::try_run_filter_vec(cb, vec, engine)
                            {
                                let result = Value::Vector(Arc::new(filtered));
                                state.stack.truncate(start - 1);
                                if tail {
                                    return Ok(Outcome::Return(result));
                                }
                                state.stack.push(result);
                                return Ok(Outcome::Continue);
                            }
                        }
                    } else if arg_count == 3 && target.name.as_deref() == Some("reduce") {
                        match (
                            &state.stack[start],
                            &state.stack[start + 1],
                            &state.stack[start + 2],
                        ) {
                            (cb_val, Value::Integer(init), Value::Vector(vec)) => {
                                if let Some(acc) = crate::vm::jit::try_run_reduce_vec_i64(
                                    cb_val, *init, vec, engine,
                                ) {
                                    let result = Value::Integer(acc);
                                    state.stack.truncate(start - 1);
                                    if tail {
                                        return Ok(Outcome::Return(result));
                                    }
                                    state.stack.push(result);
                                    return Ok(Outcome::Continue);
                                }
                            }
                            (cb_val, Value::Float(init), Value::Vector(vec)) => {
                                if let Some(acc) = crate::vm::jit::try_run_reduce_vec_f64(
                                    cb_val, *init, vec, engine,
                                ) {
                                    let result = Value::Float(acc);
                                    state.stack.truncate(start - 1);
                                    if tail {
                                        return Ok(Outcome::Return(result));
                                    }
                                    state.stack.push(result);
                                    return Ok(Outcome::Continue);
                                }
                            }
                            _ => {}
                        }
                    }
                }
                #[cfg(all(feature = "jit", target_arch = "x86_64", unix))]
                if let Some(result) =
                    crate::vm::jit::try_run_fn(&func_gc, &state.stack[start..], engine)
                {
                    state.stack.truncate(start - 1);
                    if tail {
                        return Ok(Outcome::Return(result));
                    }
                    state.stack.push(result);
                    return Ok(Outcome::Continue);
                }
                let obs = engine.observation();
                if obs.is_active() || obs.teaching_active() {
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
                let tail = tail && !tail_discards_dynamic_scope(state);
                let same_module = Arc::ptr_eq(&state.module, &closure.module);
                let next_source = if same_module {
                    state.source_id
                } else {
                    match closure
                        .module
                        .source
                        .as_ref()
                        .map(|source| source.bind(&closure.module.name, engine))
                        .transpose()
                    {
                        Ok(src) => src,
                        Err(err) => {
                            state.stack[start - 1] = Value::Function(func_gc);
                            return Err(err);
                        }
                    }
                };
                if tail {
                    let bind_res = {
                        let args_iter = state.stack.drain(start..);
                        bind_locals_iter(
                            target,
                            &closure.captures,
                            args_iter,
                            arg_count,
                            &mut state.locals,
                        )
                    };
                    if let Err(err) = bind_res {
                        state.stack[start - 1] = Value::Function(func_gc);
                        return Err(err);
                    }
                    state.stack.clear();
                    state.error_envs.clear();
                    if !same_module {
                        stamp_tail_origin(state, engine, source_is_user(next_source, engine));
                    }
                    state.source_id = next_source;
                    state.fn_index = closure.fn_index;
                    if !crate::gc::ptr_eq(&state.env, &func_gc.env) {
                        if let Some(top) = state.calls.last_mut() {
                            if top.env.is_none() {
                                top.env = Some(state.env.clone());
                            }
                        }
                        state.env = func_gc.env.clone();
                    }
                    state.pc = 0;
                    let switched = if same_module {
                        None
                    } else {
                        Some(Arc::clone(&closure.module))
                    };
                    return Ok(Outcome::Tail { module: switched });
                }
                let mut next_locals = state.locals_pool.pop().unwrap_or_default();
                if target.rest.is_none()
                    && closure.captures.is_empty()
                    && target.state_locals.is_empty()
                    && target.params.len() == arg_count
                    && target.locals == arg_count
                    && (arg_count == 1 || arg_count == 2)
                {
                    next_locals.clear();
                    if arg_count == 1 {
                        let a0 = state.stack.pop().unwrap();
                        next_locals.push(LocalSlot::Inline(BindingCell::Bound(a0)));
                    } else {
                        let a1 = state.stack.pop().unwrap();
                        let a0 = state.stack.pop().unwrap();
                        next_locals.push(LocalSlot::Inline(BindingCell::Bound(a0)));
                        next_locals.push(LocalSlot::Inline(BindingCell::Bound(a1)));
                    }
                    state.stack.pop();
                } else {
                    let bind_res = {
                        let args_iter = state.stack.drain(start..);
                        bind_locals_iter(
                            target,
                            &closure.captures,
                            args_iter,
                            arg_count,
                            &mut next_locals,
                        )
                    };
                    if let Err(err) = bind_res {
                        state.stack[start - 1] = Value::Function(func_gc);
                        return Err(err);
                    }
                    if !target.state_locals.is_empty() {
                        if let Err(err) =
                            consume_staged_state_locals(state, target, &mut next_locals)
                        {
                            state.stack[start - 1] = Value::Function(func_gc);
                            return Err(err);
                        }
                    }
                    pop_stack(&mut state.stack)?;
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
                let same_env = crate::gc::ptr_eq(&state.env, &func_gc.env);
                return Ok(Outcome::Call {
                    module: if same_module {
                        None
                    } else {
                        Some(Arc::clone(&closure.module))
                    },
                    fn_index: closure.fn_index,
                    locals: next_locals,
                    env: if same_env {
                        None
                    } else {
                        Some(func_gc.env.clone())
                    },
                    source_id: next_source,
                    depth: depth_guard,
                    decline_token: None,
                });
            }
            // Non-compiled targets: continuation transfers and
            // the call_value fallback still want owned args.
            let tail = tail && !tail_discards_dynamic_scope(state);
            let args: Vec<Value> = state.stack.drain(start..).collect();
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
                frames: state.capture_frames(0..state.calls.len()),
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
            {
                let obs = engine.observation();
                if obs.is_active() || obs.teaching_active() {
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
                }
            }
            return Ok(Outcome::Return(value));
        }
        // See exec_stack_ops: the controller routes by family.
        _ => unreachable!("instruction routed to the wrong family"),
    }
    Ok(Outcome::Continue)
}

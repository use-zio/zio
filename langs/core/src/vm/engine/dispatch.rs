//! Main VM dispatch loop, hook staging, and pause/yield snapshot helpers.

use super::*;

#[inline]
fn eval_binary_i64_native(kind: crate::value::NativeKind, a: i64, b: i64) -> Option<Value> {
    use crate::value::NativeKind;
    match kind {
        NativeKind::Add => a.checked_add(b).map(Value::Integer),
        NativeKind::Sub => a.checked_sub(b).map(Value::Integer),
        NativeKind::Mul => a.checked_mul(b).map(Value::Integer),
        NativeKind::Lt => Some(Value::Boolean(a < b)),
        NativeKind::Le => Some(Value::Boolean(a <= b)),
        NativeKind::Gt => Some(Value::Boolean(a > b)),
        NativeKind::Ge => Some(Value::Boolean(a >= b)),
        NativeKind::NumEq => Some(Value::Boolean(a == b)),
        _ => None,
    }
}

#[inline]
fn spend_extra_fuel(
    fuel_block: &mut u64,
    add_fuel: u64,
    engine: &dyn EvalEngine,
) -> Result<(), EvalError> {
    let next = *fuel_block + add_fuel;
    if next > FUEL_BLOCK {
        engine.spend(FUEL_BLOCK)?;
        *fuel_block = next - FUEL_BLOCK;
    } else {
        *fuel_block = next;
    }
    Ok(())
}

#[inline]
fn read_i64_operand(
    instr: &Instruction,
    locals: &[LocalSlot],
    constants: &[Constant],
) -> Option<i64> {
    match instr {
        Instruction::Local(i) => match locals.get(*i) {
            Some(LocalSlot::Inline(BindingCell::Bound(Value::Integer(n)))) => Some(*n),
            _ => None,
        },
        Instruction::Const(c) => match constants.get(*c) {
            Some(Constant::Integer(n)) => Some(*n),
            _ => None,
        },
        _ => None,
    }
}

/// Evaluate a zero-capture, fixed-arity compiled leaf function whose entire
/// body is `[GlobalCall(op), op1, op2, TailCall(2)|Call(2)+Return]` on `i64`
/// arguments. Returns `(result_value, leaf_fuel)` without allocating a frame.
#[inline]
pub(super) fn eval_leaf_i64_call(
    f: &crate::value::Function,
    args: &[Value],
    root_env: &Gc<Env>,
) -> Option<(Value, u64)> {
    let closure = f.compiled.as_ref()?;
    if !closure.captures.is_empty() {
        return None;
    }
    let target = closure.module.functions.get(closure.fn_index)?;
    let argc = args.len();
    if target.rest.is_some() || target.params.len() != argc || !target.state_locals.is_empty() {
        return None;
    }
    let (op_slot, op1, op2, leaf_fuel) = match &target.code[..] {
        [
            Instruction::GlobalCall(op_slot),
            op1,
            op2,
            Instruction::TailCall(2),
        ]
        | [
            Instruction::GlobalCall(op_slot),
            op1,
            op2,
            Instruction::TailCall(2),
            Instruction::Return,
        ] => (*op_slot, op1, op2, 4u64),
        [
            Instruction::GlobalCall(op_slot),
            op1,
            op2,
            Instruction::Call(2),
            Instruction::Return,
        ] => (*op_slot, op1, op2, 5u64),
        _ => return None,
    };
    let a = match op1 {
        Instruction::Local(i) if *i < argc => match &args[*i] {
            Value::Integer(n) => *n,
            _ => return None,
        },
        Instruction::Const(c) => match closure.module.constants.get(*c) {
            Some(Constant::Integer(n)) => *n,
            _ => return None,
        },
        _ => return None,
    };
    let b = match op2 {
        Instruction::Local(i) if *i < argc => match &args[*i] {
            Value::Integer(n) => *n,
            _ => return None,
        },
        Instruction::Const(c) => match closure.module.constants.get(*c) {
            Some(Constant::Integer(n)) => *n,
            _ => return None,
        },
        _ => return None,
    };
    let kind = closure
        .module
        .slots
        .get(op_slot as usize)?
        .resolve_native_kind_with_root(&f.env, root_env)?;
    let val = eval_binary_i64_native(kind, a, b)?;
    Some((val, leaf_fuel))
}

/// Evaluate the single `i64`-producing argument of a 1-arg self-tail-call
/// (`GlobalCall(self) ; <arg> ; TailCall(1)`) without pushing onto the operand
/// stack or cloning `Gc<Function>`. Returns `(arg_value, extra_fuel, reductions)`.
#[inline]
fn eval_self_tail_arg1(
    rem: &[Instruction],
    locals: &[LocalSlot],
    module: &ModuleArtifact,
    env: &Gc<Env>,
    root_env: &Gc<Env>,
) -> Option<(Value, u64, u64)> {
    match rem {
        [
            Instruction::GlobalCall(arg_slot_idx),
            op1,
            Instruction::Call(1),
            Instruction::TailCall(1),
            ..,
        ] => {
            let arg0 = read_i64_operand(op1, locals, &module.constants)?;
            let arg_slot = module.slots.get(*arg_slot_idx as usize)?;
            let (val, leaf_fuel) = arg_slot
                .with_resolved_value_with_root(env, root_env, |v| match v {
                    Value::Function(f) => eval_unary_leaf_i64_call(f, arg0, root_env),
                    _ => None,
                })
                .flatten()?;
            Some((val, 4 + leaf_fuel, 3))
        }
        [
            Instruction::GlobalCall(arg_slot_idx),
            op1,
            op2,
            Instruction::Call(2),
            Instruction::TailCall(1),
            ..,
        ] => {
            let a = read_i64_operand(op1, locals, &module.constants)?;
            let b = read_i64_operand(op2, locals, &module.constants)?;
            let arg_slot = module.slots.get(*arg_slot_idx as usize)?;
            let kind = arg_slot.resolve_native_kind_with_root(env, root_env)?;
            let val = eval_binary_i64_native(kind, a, b)?;
            Some((val, 5, 2))
        }
        _ => None,
    }
}

/// Specialization of `eval_leaf_i64_call` for a single `i64` argument
/// (zero stack push/pop and zero `Gc<Function>` clone when borrowed from a slot).
#[inline]
fn eval_unary_leaf_i64_call(
    f: &crate::value::Function,
    arg0: i64,
    root_env: &Gc<Env>,
) -> Option<(Value, u64)> {
    let closure = f.compiled.as_ref()?;
    if !closure.captures.is_empty() {
        return None;
    }
    let target = closure.module.functions.get(closure.fn_index)?;
    if target.rest.is_some() || target.params.len() != 1 || !target.state_locals.is_empty() {
        return None;
    }
    let (op_slot, op1, op2, leaf_fuel) = match &target.code[..] {
        [
            Instruction::GlobalCall(op_slot),
            op1,
            op2,
            Instruction::TailCall(2),
        ]
        | [
            Instruction::GlobalCall(op_slot),
            op1,
            op2,
            Instruction::TailCall(2),
            Instruction::Return,
        ] => (*op_slot, op1, op2, 4u64),
        [
            Instruction::GlobalCall(op_slot),
            op1,
            op2,
            Instruction::Call(2),
            Instruction::Return,
        ] => (*op_slot, op1, op2, 5u64),
        _ => return None,
    };
    let a = match op1 {
        Instruction::Local(0) => arg0,
        Instruction::Const(c) => match closure.module.constants.get(*c) {
            Some(Constant::Integer(n)) => *n,
            _ => return None,
        },
        _ => return None,
    };
    let b = match op2 {
        Instruction::Local(0) => arg0,
        Instruction::Const(c) => match closure.module.constants.get(*c) {
            Some(Constant::Integer(n)) => *n,
            _ => return None,
        },
        _ => return None,
    };
    let kind = closure
        .module
        .slots
        .get(op_slot as usize)?
        .resolve_native_kind_with_root(&f.env, root_env)?;
    let val = eval_binary_i64_native(kind, a, b)?;
    Some((val, leaf_fuel))
}

/// ADR-088 §5.1: enter a staged exit hook as an ordinary compiled call —
/// the caller's module is MOVED into the pushed frame (`mem::replace`, no
/// per-call Arc clone) exactly as the `Outcome::Call` landing does it.
pub(super) fn push_hook_frame<'a>(state: &mut RunState<'a>, call: PendingHook<'a>) {
    state.calls.push(CallFrame {
        module: Some(std::mem::replace(&mut state.module, call.module)),
        fn_index: state.fn_index,
        locals: std::mem::replace(&mut state.locals, call.locals),
        env: Some(state.env.clone()),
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
pub(super) fn s1_handle_exit_refusal() -> EvalError {
    EvalError::invalid_form(
        "perform cannot reach its handle exit from a wind thunk or native callback (ADR-043 S1 boundary)",
    )
}
/// ADR-088 §5.1: prepare a compiled closure for the same-frame exit-hook
/// dispatch — the callee's identity and its bound locals, exactly the
/// shape an ordinary compiled call binds. `None` when the hook is not a
/// compiled closure: a native (or interpreted) hook keeps the established
/// ADR-043 S1 typed boundary.
pub(super) fn prepare_hook_call<'a>(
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

pub(super) fn run_loop_inner<'a>(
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
    }) && !crate::vm::syntax_frame::FrontendBase::is_active();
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
        install_resume_snapshot(&mut state, engine, snapshot)?;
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
    let obs = engine.observation();
    let root_env = engine.env();
    let mut fuel_block: u64 = 0;
    loop {
        state.fault_pc = state.pc;
        if let Some(call) = state.pending_hook.take() {
            let _ = fn_record.take();
            push_hook_frame(&mut state, call);
            module_ref = Arc::clone(&state.module);
            fn_record = module_ref.functions.get(state.fn_index);
            continue;
        }
        let result = match inject.take().or_else(|| state.pending_raise.take()) {
            Some(error) => match error {
                EvalError::PerformRequest(_) if state.resume_unwind.is_some() => Err(error),
                EvalError::PerformRequest(request) => dispatch_perform(
                    &mut state,
                    engine,
                    *request,
                    0,
                    RequestFace::Applied { tail: false },
                ),
                other => Err(other),
            },
            None => 'fast: loop {
                state.fault_pc = state.pc;
                fuel_block += 1;
                if fuel_block == FUEL_BLOCK + 1 {
                    fuel_block = 1;
                    if let Err(e) = engine.spend(FUEL_BLOCK) {
                        break 'fast Err(e);
                    }
                }
                if is_outermost_loop && obs.pause_due() {
                    break 'fast Err(capture_pause_error(&mut state, engine, &mut fuel_block));
                }
                let Some(record) = fn_record else {
                    break 'fast Err(EvalError::custom("function index out of range"));
                };
                let Some(instr) = record.code.get(state.pc) else {
                    break 'fast Err(EvalError::custom("PC ran off end of code"));
                };
                state.pc += 1;
                match instr {
                    Instruction::Local(i) | Instruction::Capture(i) => {
                        match state.locals.get(*i) {
                            Some(slot) => match slot.read(engine) {
                                Ok(v) => {
                                    state.stack.push(v);
                                    continue 'fast;
                                }
                                Err(e) => break 'fast Err(e),
                            },
                            None => break 'fast Err(EvalError::custom("local index out of range")),
                        }
                    }
                    Instruction::Const(i) => {
                        let v = match state.module.constants.get(*i) {
                            Some(Constant::Integer(n)) => Value::Integer(*n),
                            Some(Constant::Boolean(b)) => Value::Boolean(*b),
                            Some(Constant::Nil) => Value::Nil,
                            Some(Constant::FloatBits(bits)) => Value::Float(f64::from_bits(*bits)),
                            Some(Constant::Char(c)) => Value::Char(*c),
                            _ => match indexed_constant(&state.module.constants, *i, Some(&state.env)) {
                                Ok(v) => v,
                                Err(e) => break 'fast Err(e),
                            },
                        };
                        state.stack.push(v);
                        continue 'fast;
                    }
                    Instruction::Global(slot_index) | Instruction::GlobalFn(slot_index) => {
                        let Some(slot) = state.module.slots.get(*slot_index as usize) else {
                            break 'fast Err(EvalError::custom("global slot index out of range"));
                        };
                        match slot.resolve_with_root(&state.env, root_env, engine) {
                            Ok(v) => {
                                state.stack.push(v);
                                continue 'fast;
                            }
                            Err(e) => break 'fast Err(e),
                        }
                    }
                    Instruction::GlobalCall(slot_index) => {
                        let Some(slot) = state.module.slots.get(*slot_index as usize) else {
                            break 'fast Err(EvalError::custom("global slot index out of range"));
                        };
                        let rem = &record.code[state.pc..];
                        // Pattern 1: binary i64 native superinstruction:
                        //   GlobalCall(op) ; op1 ; [MvSeal] ; op2 ; Call(2) ; [JumpFalse | MvSeal]
                        let bin_pat = match rem {
                            [op1, op2, Instruction::Call(2), ..] => Some((op1, op2, 3usize)),
                            _ => None,
                        };
                        if let Some((op1, op2, consumed)) = bin_pat {
                            if let (Some(a), Some(b)) = (
                                read_i64_operand(op1, &state.locals, &state.module.constants),
                                read_i64_operand(op2, &state.locals, &state.module.constants),
                            ) {
                                if let Some(kind) =
                                    slot.resolve_native_kind_with_root(&state.env, root_env)
                                {
                                    if let Some(val) = eval_binary_i64_native(kind, a, b) {
                                        if !crate::vm::scheduler::charge_reduction() {
                                            let next_instr = rem.get(consumed);
                                            let fuse_jf = match (&val, next_instr) {
                                                (
                                                    Value::Boolean(cond),
                                                    Some(Instruction::JumpFalse(target)),
                                                ) => Some((*cond, *target)),
                                                _ => None,
                                            };
                                            let trailing_seal = fuse_jf.is_none()
                                                && matches!(next_instr, Some(Instruction::MvSeal));
                                            let total_consumed = consumed
                                                + usize::from(fuse_jf.is_some() || trailing_seal);
                                            if let Err(e) = spend_extra_fuel(
                                                &mut fuel_block,
                                                total_consumed as u64,
                                                engine,
                                            ) {
                                                break 'fast Err(e);
                                            }
                                            crate::mvalues::clear();
                                            if let Some((cond, target)) = fuse_jf {
                                                state.pc = if cond {
                                                    state.pc + total_consumed
                                                } else {
                                                    target
                                                };
                                            } else {
                                                state.pc += total_consumed;
                                                state.stack.push(val);
                                            }
                                            continue 'fast;
                                        }
                                    }
                                }
                            }
                        }
                        // Pattern 2: zero-clone unary leaf-i64 helper superinstruction:
                        //   GlobalCall(f) ; op1 ; [MvSeal] ; Call(1) ; [JumpFalse | MvSeal]
                        // Borrows the compiled `Function` directly from the cached global slot
                        // without cloning `Gc<Function>` or pushing intermediate operands.
                        if !obs.is_active()
                            && !obs.teaching_active()
                            && obs.has_depth_headroom()
                        {
                            let unary_pat = match rem {
                                [op1, Instruction::Call(1), ..] => Some((op1, 2usize)),
                                _ => None,
                            };
                            if let Some((op1, consumed)) = unary_pat {
                                if let Some(arg0) =
                                    read_i64_operand(op1, &state.locals, &state.module.constants)
                                {
                                    let leaf = slot
                                        .with_resolved_value_with_root(
                                            &state.env,
                                            root_env,
                                            |v| match v {
                                                Value::Function(f) => {
                                                    eval_unary_leaf_i64_call(f, arg0, root_env)
                                                }
                                                _ => None,
                                            },
                                        )
                                        .flatten();
                                    if let Some((val, leaf_fuel)) = leaf {
                                        if !crate::vm::scheduler::charge_reduction_n(2) {
                                            let next_instr = rem.get(consumed);
                                            let fuse_jf = match (&val, next_instr) {
                                                (
                                                    Value::Boolean(cond),
                                                    Some(Instruction::JumpFalse(target)),
                                                ) => Some((*cond, *target)),
                                                _ => None,
                                            };
                                            let trailing_seal = fuse_jf.is_none()
                                                && matches!(next_instr, Some(Instruction::MvSeal));
                                            let total_consumed = consumed
                                                + usize::from(fuse_jf.is_some() || trailing_seal);
                                            if let Err(e) = spend_extra_fuel(
                                                &mut fuel_block,
                                                total_consumed as u64 + leaf_fuel,
                                                engine,
                                            ) {
                                                break 'fast Err(e);
                                            }
                                            crate::mvalues::clear();
                                            if let Some((cond, target)) = fuse_jf {
                                                state.pc = if cond {
                                                    state.pc + total_consumed
                                                } else {
                                                    target
                                                };
                                            } else {
                                                state.pc += total_consumed;
                                                state.stack.push(val);
                                            }
                                            continue 'fast;
                                        }
                                    }
                                }
                            }
                        }
                        // Pattern 3: zero-clone 1-arg self-tail-call superinstruction:
                        //   GlobalCall(self) ; <i64 leaf/native arg> ; TailCall(1)
                        if !obs.is_active()
                            && !obs.teaching_active()
                            && obs.has_depth_headroom()
                            && state.stack.is_empty()
                            && state.locals.len() == 1
                            && record.rest.is_none()
                            && record.params.len() == 1
                            && record.locals == 1
                            && record.state_locals.is_empty()
                            && state.dyn_frames.frames.borrow().len() <= state.dyn_base
                            && slot.fast_same_module_fn(&state.env, &state.module)
                                == Some(state.fn_index)
                        {
                            if let Some((val, extra_fuel, reductions)) = eval_self_tail_arg1(
                                rem,
                                &state.locals,
                                &state.module,
                                &state.env,
                                root_env,
                            ) {
                                if !crate::vm::scheduler::charge_reduction_n(reductions) {
                                    if let Err(e) =
                                        spend_extra_fuel(&mut fuel_block, extra_fuel, engine)
                                    {
                                        break 'fast Err(e);
                                    }
                                    crate::mvalues::clear();
                                    state.locals[0] = LocalSlot::Inline(BindingCell::Bound(val));
                                    if !state.error_envs.is_empty() {
                                        state.error_envs.clear();
                                    }
                                    state.pc = 0;
                                    continue 'fast;
                                }
                            }
                        }
                        match slot.resolve_with_root(&state.env, root_env, engine) {
                            Ok(v) => {
                                state.stack.push(v);
                                continue 'fast;
                            }
                            Err(e) => break 'fast Err(e),
                        }
                    }
                    Instruction::Jump(target) => {
                        if *target <= state.fault_pc {
                            if crate::vm::scheduler::charge_reduction() {
                                break 'fast Err(capture_reduction_yield_error(
                                    &state,
                                    engine,
                                    &mut fuel_block,
                                ));
                            }
                            #[cfg(all(feature = "jit", target_arch = "x86_64", unix))]
                            if let Some(next_pc) = crate::vm::jit::try_run_loop(
                                &state.module,
                                state.fn_index,
                                *target,
                                state.fault_pc,
                                &mut state.locals,
                                &state.env,
                                engine,
                            ) {
                                state.pc = next_pc;
                                continue 'fast;
                            }
                        }
                        state.pc = *target;
                        continue 'fast;
                    }
                    Instruction::JumpFalse(target) => {
                        crate::mvalues::clear();
                        match pop_stack(&mut state.stack) {
                            Ok(v) => {
                                if !crate::value::is_truthy(&v) {
                                    state.pc = *target;
                                }
                                continue 'fast;
                            }
                            Err(e) => break 'fast Err(e),
                        }
                    }
                    Instruction::JumpTrue(target) => {
                        crate::mvalues::clear();
                        match pop_stack(&mut state.stack) {
                            Ok(v) => {
                                if crate::value::is_truthy(&v) {
                                    state.pc = *target;
                                }
                                continue 'fast;
                            }
                            Err(e) => break 'fast Err(e),
                        }
                    }
                    Instruction::Bind(i) => {
                        let value = match pop_stack(&mut state.stack) {
                            Ok(v) => v,
                            Err(e) => break 'fast Err(e),
                        };
                        match state.locals.get_mut(*i) {
                            Some(slot) => {
                                *slot = LocalSlot::Inline(BindingCell::Bound(value));
                                continue 'fast;
                            }
                            None => break 'fast Err(EvalError::custom("local index out of range")),
                        }
                    }
                    Instruction::Pop => match pop_stack(&mut state.stack) {
                        Ok(_) => continue 'fast,
                        Err(e) => break 'fast Err(e),
                    },
                    Instruction::MvSeal => {
                        crate::mvalues::clear();
                        continue 'fast;
                    }
                    Instruction::Call(argc) => {
                        if crate::vm::scheduler::charge_reduction() {
                            break 'fast Err(capture_reduction_yield_error(
                                &state,
                                engine,
                                &mut fuel_block,
                            ));
                        }
                        let argc = *argc;
                        if !obs.is_active()
                            && !obs.teaching_active()
                            && obs.has_depth_headroom()
                            && state.stack.len() > argc
                        {
                            let start = state.stack.len() - argc;
                            if let Value::Function(f) = &state.stack[start - 1] {
                                if let Some((val, leaf_fuel)) =
                                    eval_leaf_i64_call(f, &state.stack[start..], root_env)
                                {
                                    if !crate::vm::scheduler::charge_reduction() {
                                        let fuse_jf = match (&val, record.code.get(state.pc)) {
                                            (
                                                Value::Boolean(cond),
                                                Some(Instruction::JumpFalse(target_pc)),
                                            ) => Some((*cond, *target_pc)),
                                            _ => None,
                                        };
                                        if let Err(e) = spend_extra_fuel(
                                            &mut fuel_block,
                                            leaf_fuel + u64::from(fuse_jf.is_some()),
                                            engine,
                                        ) {
                                            break 'fast Err(e);
                                        }
                                        crate::mvalues::clear();
                                        state.stack.truncate(start - 1);
                                        if let Some((cond, target_pc)) = fuse_jf {
                                            state.pc = if cond {
                                                state.pc + 1
                                            } else {
                                                target_pc
                                            };
                                        } else {
                                            state.stack.push(val);
                                        }
                                        continue 'fast;
                                    }
                                }
                            }
                        }
                        match exec_call(&mut state, record, instr, engine) {
                            Ok(Outcome::Continue) => continue 'fast,
                            Ok(Outcome::Call {
                                module: None,
                                fn_index: next_fn_index,
                                locals: next_locals,
                                env: next_env,
                                source_id: next_source,
                                depth,
                                decline_token,
                            }) => {
                                let prev_fn = state.fn_index;
                                let next_stack = state.stack_pool.pop().unwrap_or_default();
                                let caller_env =
                                    next_env.map(|e| std::mem::replace(&mut state.env, e));
                                state.calls.push(CallFrame {
                                    module: None,
                                    fn_index: prev_fn,
                                    locals: std::mem::replace(&mut state.locals, next_locals),
                                    env: caller_env,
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
                                if next_fn_index != prev_fn {
                                    fn_record = module_ref.functions.get(next_fn_index);
                                }
                                continue 'fast;
                            }
                            other => break 'fast other,
                        }
                    }
                    Instruction::TailCall(argc) => {
                        if crate::vm::scheduler::charge_reduction() {
                            break 'fast Err(capture_reduction_yield_error(
                                &state,
                                engine,
                                &mut fuel_block,
                            ));
                        }
                        let argc = *argc;
                        // Leaf-body tail call fast path: evaluate a pure binary i64 helper
                        // (e.g. `add`) in place and return directly to the caller frame.
                        if !obs.is_active()
                            && !obs.teaching_active()
                            && state.stack.len() > argc
                            && state.dyn_frames.frames.borrow().len() <= state.dyn_base
                        {
                            let start = state.stack.len() - argc;
                            if let Value::Function(f) = &state.stack[start - 1] {
                                if let Some((val, leaf_fuel)) =
                                    eval_leaf_i64_call(f, &state.stack[start..], root_env)
                                {
                                    if !crate::vm::scheduler::charge_reduction() {
                                        if let Err(e) =
                                            spend_extra_fuel(&mut fuel_block, leaf_fuel, engine)
                                        {
                                            break 'fast Err(e);
                                        }
                                        crate::mvalues::clear();
                                        if state.hooks.is_empty()
                                            && state.calls.last().is_some_and(|frame| {
                                                frame.module.is_none()
                                                    && frame.decline_token.is_none()
                                            })
                                        {
                                            let frame = state.calls.pop().unwrap();
                                            let prev_fn = state.fn_index;
                                            let mut old_locals = std::mem::replace(
                                                &mut state.locals,
                                                frame.locals,
                                            );
                                            if state.locals_pool.len() < FRAME_BUFFER_POOL_CAP
                                                && old_locals.capacity() > 0
                                            {
                                                old_locals.clear();
                                                state.locals_pool.push(old_locals);
                                            }
                                            let mut old_stack = std::mem::replace(
                                                &mut state.stack,
                                                frame.stack,
                                            );
                                            if state.stack_pool.len() < FRAME_BUFFER_POOL_CAP
                                                && old_stack.capacity() > 0
                                            {
                                                old_stack.clear();
                                                state.stack_pool.push(old_stack);
                                            }
                                            state.fn_index = frame.fn_index;
                                            if let Some(caller_env) = frame.env {
                                                state.env = caller_env;
                                            }
                                            state.error_envs = frame.error_envs;
                                            state.source_id = frame.source_id;
                                            state.pc = frame.pc;
                                            if frame.fn_index != prev_fn {
                                                fn_record =
                                                    module_ref.functions.get(state.fn_index);
                                            }
                                            state.stack.push(val);
                                            continue 'fast;
                                        }
                                        state.stack.clear();
                                        break 'fast Ok(Outcome::Return(val));
                                    }
                                }
                            }
                        }
                        // Same-module, same-env, zero-capture, fixed-arity compiled tail call
                        // fast path: rebind locals in place without leaving `'fast: loop`.
                        if !obs.is_active()
                            && !obs.teaching_active()
                            && state.stack.len() == argc + 1
                            && state.dyn_frames.frames.borrow().len() <= state.dyn_base
                        {
                            let fast_target = match &state.stack[0] {
                                Value::Function(f) => f.compiled.as_ref().and_then(|closure| {
                                    if closure.captures.is_empty()
                                        && Arc::ptr_eq(&state.module, &closure.module)
                                        && crate::gc::ptr_eq(&state.env, &f.env)
                                    {
                                        module_ref.functions.get(closure.fn_index).and_then(
                                            |target| {
                                                if target.rest.is_none()
                                                    && target.params.len() == argc
                                                {
                                                    Some((closure.fn_index, target))
                                                } else {
                                                    None
                                                }
                                            },
                                        )
                                    } else {
                                        None
                                    }
                                }),
                                _ => None,
                            };
                            if let Some((next_fn, target)) = fast_target {
                                crate::mvalues::clear();
                                let size = target.locals.max(argc);
                                if state.locals.len() == size && argc <= 2 {
                                    if argc == 1 {
                                        let a0 = state.stack.pop().unwrap();
                                        state.locals[0] =
                                            LocalSlot::Inline(BindingCell::Bound(a0));
                                    } else if argc == 2 {
                                        let a1 = state.stack.pop().unwrap();
                                        let a0 = state.stack.pop().unwrap();
                                        state.locals[0] =
                                            LocalSlot::Inline(BindingCell::Bound(a0));
                                        state.locals[1] =
                                            LocalSlot::Inline(BindingCell::Bound(a1));
                                    }
                                    for slot in &mut state.locals[argc..] {
                                        *slot = LocalSlot::Inline(BindingCell::Bound(Value::Nil));
                                    }
                                } else {
                                    state.locals.clear();
                                    if state.locals.capacity() < size {
                                        state.locals.reserve(size);
                                    }
                                    state.locals.extend(
                                        state
                                            .stack
                                            .drain(1..)
                                            .map(|v| LocalSlot::Inline(BindingCell::Bound(v))),
                                    );
                                    state.locals.resize_with(size, || {
                                        LocalSlot::Inline(BindingCell::Bound(Value::Nil))
                                    });
                                }
                                state.stack.clear();
                                if !state.error_envs.is_empty() {
                                    state.error_envs.clear();
                                }
                                state.pc = 0;
                                if next_fn != state.fn_index {
                                    state.fn_index = next_fn;
                                    fn_record = Some(target);
                                }
                                continue 'fast;
                            }
                        }
                        let prev_fn = state.fn_index;
                        match exec_call(&mut state, record, instr, engine) {
                            Ok(Outcome::Continue) => continue 'fast,
                            Ok(Outcome::Tail { module: None }) => {
                                if state.fn_index != prev_fn {
                                    fn_record = module_ref.functions.get(state.fn_index);
                                }
                                continue 'fast;
                            }
                            other => break 'fast other,
                        }
                    }
                    Instruction::Return => {
                        if state.dyn_frames.frames.borrow().len() > state.dyn_base {
                            break 'fast exec_call(&mut state, record, instr, engine);
                        }
                        let value = match pop_stack(&mut state.stack) {
                            Ok(v) => v,
                            Err(e) => break 'fast Err(e),
                        };
                        if !obs.is_active()
                            && !obs.teaching_active()
                            && state.hooks.is_empty()
                            && state.dyn_frames.frames.borrow().len() <= state.dyn_base
                            && state
                                .calls
                                .last()
                                .is_some_and(|f| f.module.is_none() && f.decline_token.is_none())
                        {
                            let frame = state.calls.pop().unwrap();
                            let prev_fn = state.fn_index;
                            let mut old_locals =
                                std::mem::replace(&mut state.locals, frame.locals);
                            if state.locals_pool.len() < FRAME_BUFFER_POOL_CAP
                                && old_locals.capacity() > 0
                            {
                                old_locals.clear();
                                state.locals_pool.push(old_locals);
                            }
                            let mut old_stack = std::mem::replace(&mut state.stack, frame.stack);
                            if state.stack_pool.len() < FRAME_BUFFER_POOL_CAP
                                && old_stack.capacity() > 0
                            {
                                old_stack.clear();
                                state.stack_pool.push(old_stack);
                            }
                            state.fn_index = frame.fn_index;
                            if let Some(caller_env) = frame.env {
                                state.env = caller_env;
                            }
                            state.error_envs = frame.error_envs;
                            state.source_id = frame.source_id;
                            state.pc = frame.pc;
                            if frame.fn_index != prev_fn {
                                fn_record = module_ref.functions.get(state.fn_index);
                            }
                            state.stack.push(value);
                            continue 'fast;
                        }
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
                        break 'fast Ok(Outcome::Return(value));
                    }
                    Instruction::Dup
                    | Instruction::Store(_)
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
                    | Instruction::QuasiList => break 'fast exec_stack_ops(&mut state, instr, engine),
                    Instruction::CallCC(_) => break 'fast exec_call(&mut state, record, instr, engine),
                    Instruction::Values(_)
                    | Instruction::MvBind(_, _)
                    | Instruction::MvList
                    | Instruction::NthValue
                    | Instruction::MvCollect(_)
                    | Instruction::MvCall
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
                    | Instruction::DeliverPending => break 'fast exec_dynamic(&mut state, instr, engine),
                    Instruction::Signal(_)
                    | Instruction::InvokeRestart(_)
                    | Instruction::FindRestart
                    | Instruction::ConditionQ => break 'fast exec_condition(&mut state, instr, engine),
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
                    | Instruction::ModuleDoc(_) => {
                        break 'fast exec_module_meta(&mut state, instr, engine)
                    }
                }
            },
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
                if let Some(caller_env) = frame.env {
                    state.env = caller_env;
                }
                state.error_envs = frame.error_envs;
                state.source_id = frame.source_id;
                state.pc = frame.pc;
                if let Some(caller_module) = frame.module {
                    state.module = caller_module;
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
                let switched_module = next_module.is_some();
                if switched_module {
                    stamp_tail_origin(&mut state, engine, source_is_user(next_source, engine));
                }
                let _ = fn_record.take();
                let next_stack = state.stack_pool.pop().unwrap_or_default();
                let caller_module = next_module.map(|m| std::mem::replace(&mut state.module, m));
                let caller_env = next_env.map(|e| std::mem::replace(&mut state.env, e));
                state.calls.push(CallFrame {
                    module: caller_module,
                    fn_index: state.fn_index,
                    locals: std::mem::replace(&mut state.locals, next_locals),
                    env: caller_env,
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
                if switched_module {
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
                    if let Some(top) = state.calls.last_mut() {
                        if top.module.is_none() {
                            top.module = Some(Arc::clone(&state.module));
                        }
                    }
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
            Err(error) => {
                let _ = fn_record.take();
                handle_loop_error(&mut state, engine, error)?;
                module_ref = Arc::clone(&state.module);
                fn_record = module_ref.functions.get(state.fn_index);
            }
        }
    }
}

#[cold]
#[inline(never)]
pub(super) fn install_resume_snapshot<'a>(
    state: &mut RunState<'a>,
    engine: &'a dyn EvalEngine,
    snapshot: &Continuation,
) -> Result<(), EvalError> {
    for frame in snapshot.dyn_frames.iter() {
        state.dyn_frames.frames.borrow_mut().push(frame.clone());
    }
    for captured in snapshot.frames.iter() {
        let guard = engine.observation().enter_depth().map_err(|()| {
            EvalError::stack_depth_exhausted(
                engine.observation().depth_reached(),
                engine.observation().depth_ceiling(),
            )
        })?;
        state.calls.push(CallFrame {
            module: Some(captured.module.clone()),
            fn_index: captured.fn_index,
            locals: captured.locals.clone(),
            env: Some(captured.env.clone()),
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
    Ok(())
}

#[cold]
#[inline(never)]
pub(super) fn capture_pause_error<'a>(
    state: &mut RunState<'a>,
    engine: &'a dyn EvalEngine,
    fuel_block: &mut u64,
) -> EvalError {
    let pending = fuel_block.saturating_sub(1);
    *fuel_block = 0;
    let _ = engine.spend(pending);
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
    EvalError::paused(PausedRunState {
        continuation,
        source_name: String::new(),
        source_text: String::new(),
        next_form: 0,
    })
}

#[cold]
#[inline(never)]
pub(super) fn capture_reduction_yield_error<'a>(
    state: &RunState<'a>,
    engine: &'a dyn EvalEngine,
    fuel_block: &mut u64,
) -> EvalError {
    let pending = fuel_block.saturating_sub(1);
    *fuel_block = 0;
    if pending > 0 {
        if let Err(err) = engine.spend(pending) {
            return err;
        }
    }
    EvalError::reduction_yield(capture_reduction_slice(state))
}


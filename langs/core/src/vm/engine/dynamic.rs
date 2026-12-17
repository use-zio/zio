//! Dynamic extent, multiple-value, effect prompt, state-cell, and layer instructions.

use super::*;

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
pub(super) fn capture_future_park(state: &mut RunState<'_>, future: Value) -> EvalError {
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
        frames: state.capture_frames(0..state.calls.len()),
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
pub(super) fn exec_dynamic<'a>(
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
                        module: Some(next_module),
                        fn_index: closure.fn_index,
                        locals: next_locals,
                        env: Some(f.env.clone()),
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
                            module: Some(call.module),
                            fn_index: call.fn_index,
                            locals: call.locals,
                            env: Some(call.env),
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
pub(super) fn validate_clause_pairs(pair_values: &[Value]) -> Result<(), EvalError> {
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
pub(super) fn take_clause_table(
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
pub(super) fn open_effect_prompt(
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
pub(super) fn is_clause_selector(key: &Value) -> bool {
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
pub(super) fn same_clause_selector(a: &Value, b: &Value) -> bool {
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
pub(super) fn duplicate_clause_refusal(key: &Value, first: usize, second: usize) -> EvalError {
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
pub(super) fn resolve_state_slot<T>(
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
pub(super) fn consume_staged_state_locals(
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
pub(super) fn layer_ids(value: &Value, form: &str) -> Result<Vec<u32>, EvalError> {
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


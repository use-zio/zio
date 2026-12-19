//! Error unwinding, continuation transfer/resume, and relative dynamic chain composition.

use super::*;

pub(super) fn handle_loop_error<'a>(
    state: &mut RunState<'a>,
    engine: &'a dyn EvalEngine,
    mut error: EvalError,
) -> Result<(), EvalError> {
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
        if !matches!(error, EvalError::ContinuationTransfer { .. }) {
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
                episode.origin = Some(error.clone());
            }
            report_episode_error(&mut episode.reported, engine, &error);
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
                        pending,
                        ..
                    } = error
                    {
                        let owned =
                            continuation.run_token == state.dyn_frames.run_token.get();
                        if !owned {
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
                            let mut skip_before = std::mem::take(&mut episode.winds_popped);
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
                            if let Some(pending) = pending {
                                effect_pending_push();
                                let prompt = continuation
                                    .boundary_frame
                                    .as_ref()
                                    .and_then(|frame| frame_activation(frame));
                                state.pending_resumes.push(PendingDelivery {
                                    continuation: Some(pending),
                                    prompt,
                                    site: None,
                                    decline_token: None,
                                    exit_only: false,
                                });
                            }
                            let close_state = continuation.close_state.clone();
                            let delivery = continuation.delivery.clone();
                            let (restored, current, guard) = resume_continuation(
                                continuation,
                                *value,
                                engine,
                                &state.dyn_frames,
                                &skip_before,
                            )?;
                            state.resume_depth.pop();
                            state.resume_depth.push(guard);
                            state.calls = restored;
                            if let Some(close) = &close_state {
                                let s = close.get();
                                close.set(SliceCloseState {
                                    closed: s.closed,
                                    owned: false,
                                });
                            }
                            match delivery {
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
                                        module: Some(caller.module.clone()),
                                        fn_index: caller.fn_index,
                                        locals: caller.locals.clone(),
                                        env: Some(caller.env.clone()),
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
                                    return Ok(());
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
                                    state.module = current.module;
                                    state.fn_index = current.fn_index;
                                    state.locals = current.locals;
                                    state.env = current.env;
                                    state.stack = current.stack;
                                    state.stack.pop();
                                    state.error_envs = current.error_envs;
                                    state.source_id = current.source_id;
                                    state.pc = current.pc;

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
                                    return Ok(());
                                }
                                None => {
                                    state.module = current.module;
                                    state.fn_index = current.fn_index;
                                    state.locals = current.locals;
                                    state.env = current.env;
                                    state.stack = current.stack;
                                    state.error_envs = current.error_envs;
                                    state.source_id = current.source_id;
                                    state.pc = current.pc;
                                    return Ok(());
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
                if let Some(m) = frame.module {
                    state.module = m;
                }
                state.fn_index = frame.fn_index;
                let mut old_locals = std::mem::replace(&mut state.locals, frame.locals);
                if state.locals_pool.len() < 64 {
                    old_locals.clear();
                    state.locals_pool.push(old_locals);
                }
                if let Some(e) = frame.env {
                    state.env = e;
                }
                let mut old_stack = std::mem::replace(&mut state.stack, frame.stack);
                if state.stack_pool.len() < 64 {
                    old_stack.clear();
                    state.stack_pool.push(old_stack);
                }
                state.error_envs = frame.error_envs;
                state.source_id = frame.source_id;
                state.pc = frame.pc;
                error_pc = frame.call_pc;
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
                    report_episode_error(&mut episode.reported, engine, &error);
                    state.stack.truncate(stack_len);
                    state.error_envs.truncate(error_depth);
                    state.error_envs.push(catch_env.clone());
                    state.env = Gc::new(Env::new(Some(catch_env)));
                    state
                        .env
                        .set("*error*".into(), Value::String((error.to_string()).into()));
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
            *state.dyn_frames.dispatched.borrow_mut() = None;
            break;
        }
    }
    Ok(())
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
pub(super) fn report_episode_error(reported: &mut bool, engine: &dyn EvalEngine, error: &EvalError) {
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
pub(super) fn compose_relative_chain(
    continuation: &Continuation,
    boundary: &DynFrame,
    base: &[DynFrame],
) -> Vec<DynFrame> {
    let activation = frame_activation(boundary);
    let seed_fork = continuation.seed_fork.as_ref();
    let mark_grafted = |frame: &DynFrame| {
        let mut f = frame.clone();
        if let DynFrame::EffectHandler { grafted, .. } = &mut f {
            *grafted = true;
        }
        f
    };
    match (
        activation,
        base.iter().position(|f| frame_activation(f) == activation),
    ) {
        (Some(_), Some(pos)) => {
            let mut composed: Vec<DynFrame> = Vec::with_capacity(base.len());
            composed.extend(base[..pos].iter().map(mark_grafted));
            let mut armed = boundary.clone();
            if let DynFrame::EffectHandler { active, .. } = &mut armed {
                *active = true;
            }
            match seed_fork {
                Some(seed) => apply_seed_fork(&mut armed, seed),
                None => {
                    let live_active =
                        matches!(&base[pos], DynFrame::EffectHandler { active: true, .. });
                    let source = if live_active { boundary } else { &base[pos] };
                    if let Some(forked) = fork_state_frame(&armed, source) {
                        armed = forked;
                    }
                }
            }
            composed.push(armed);
            composed.extend(base[pos + 1..].iter().map(mark_grafted));
            composed
        }
        _ => {
            let start = continuation
                .dyn_frames
                .iter()
                .position(|f| frame_activation(f) == activation)
                .map_or(continuation.dyn_frames.len(), |p| p + 1);
            let tail = &continuation.dyn_frames[start..];
            let mut composed: Vec<DynFrame> = Vec::with_capacity(base.len() + 1 + tail.len());
            composed.extend(base.iter().map(mark_grafted));
            let mut remounted = boundary.clone();
            if let Some(seed) = seed_fork {
                apply_seed_fork(&mut remounted, seed);
            }
            composed.push(remounted);
            composed.extend_from_slice(tail);
            composed
        }
    }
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
pub(super) fn apply_seed_fork(boundary: &mut DynFrame, seed: &crate::vm::types::SeedFork) {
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
pub(super) fn fork_state_frame(boundary: &DynFrame, source: &DynFrame) -> Option<DynFrame> {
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
pub(super) fn resume_continuation<'a>(
    continuation: Rc<Continuation>,
    value: Value,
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
    let composed_owned: Option<Vec<DynFrame>> = match (
        continuation.boundary_frame.as_ref(),
        continuation.resume_dyn_base.as_ref(),
    ) {
        (Some(boundary), Some(base)) => Some(compose_relative_chain(&continuation, boundary, base)),
        _ => None,
    };
    let has_extents = match &composed_owned {
        Some(v) => v.iter().any(|f| matches!(f, DynFrame::Extent { .. })),
        None => {
            let inherited = dyn_frames.frames.borrow().len();
            continuation.dyn_frames[inherited.min(continuation.dyn_frames.len())..]
                .iter()
                .any(|f| matches!(f, DynFrame::Extent { .. }))
        }
    };
    if !has_extents {
        let mut live = dyn_frames.frames.borrow_mut();
        match composed_owned {
            Some(v) => live.extend(v),
            None => {
                let inherited = live.len();
                let start = inherited.min(continuation.dyn_frames.len());
                live.extend_from_slice(&continuation.dyn_frames[start..]);
            }
        }
    } else {
        let frames_to_install: Vec<DynFrame> = match composed_owned {
            Some(v) => v,
            None => {
                let inherited = dyn_frames.frames.borrow().len();
                continuation.dyn_frames[inherited.min(continuation.dyn_frames.len())..].to_vec()
            }
        };
        for frame in frames_to_install {
            match &frame {
                DynFrame::Extent {
                    payload: ExtentPayload::Hooks { before, policy, .. },
                    id,
                    ..
                } => {
                    let replay = policy.as_ref().is_none_or(|p| p.replays_entry());
                    if replay && !skip_before.contains(id) && (*before != Value::Nil) {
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
                }
                _ => {}
            }
            dyn_frames.frames.borrow_mut().push(frame);
        }
    }
    *dyn_frames.dispatched.borrow_mut() = None;
    match continuation.values.as_ref() {
        Some(values) => crate::mvalues::set((**values).clone()),
        None => crate::mvalues::clear(),
    }
    let (restored, mut current) = match Rc::try_unwrap(continuation) {
        Ok(owned) => {
            let mut restored: Vec<CallFrame<'a>> = Vec::with_capacity(owned.frames.len());
            for captured in owned.frames {
                let guard = engine.observation().enter_depth().map_err(|()| {
                    EvalError::stack_depth_exhausted(
                        engine.observation().depth_reached(),
                        engine.observation().depth_ceiling(),
                    )
                })?;
                restored.push(CallFrame {
                    module: Some(captured.module),
                    fn_index: captured.fn_index,
                    locals: captured.locals,
                    env: Some(captured.env),
                    stack: captured.stack,
                    error_envs: captured.error_envs,
                    source_id: captured.source_id,
                    pc: captured.pc,
                    call_pc: captured.call_pc,
                    decline_token: captured.decline_token,
                    _depth: guard,
                });
            }
            (restored, owned.current)
        }
        Err(shared) => {
            let mut restored: Vec<CallFrame<'a>> = Vec::with_capacity(shared.frames.len());
            for captured in shared.frames.iter() {
                let guard = engine.observation().enter_depth().map_err(|()| {
                    EvalError::stack_depth_exhausted(
                        engine.observation().depth_reached(),
                        engine.observation().depth_ceiling(),
                    )
                })?;
                restored.push(CallFrame {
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
            (restored, shared.current.clone())
        }
    };
    current.stack.push(value);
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


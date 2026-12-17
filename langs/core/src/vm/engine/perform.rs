//! Effect perform dispatch, delimited continuation capture, and tail-resume elision.

use super::*;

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
pub(super) fn capture_reduction_slice(state: &RunState<'_>) -> Continuation {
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
pub(super) enum RequestFace {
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
pub(super) fn dispatch_perform<'a>(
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
pub(super) fn tail_resume_has_local_handler(state: &RunState<'_>) -> bool {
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
pub(super) fn tail_elision_sound(state: &RunState<'_>, continuation: &Continuation) -> bool {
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
pub(super) fn continuation_pending_target(state: &RunState<'_>) -> Continuation {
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
pub(super) fn dispatch_resume_with<'a>(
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


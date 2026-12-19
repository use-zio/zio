//! Global slot resolution/caching, module/method/macro installers, and cleanup helpers.

use super::*;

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
pub(super) fn run_cleanup_fns(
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
pub(super) fn combine_cleanup_failure(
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
pub(super) fn fold_cause(error: &EvalError, origin: Option<&EvalError>) -> EvalError {
    match error {
        EvalError::RestartRequested { .. } => origin.cloned().unwrap_or_else(|| error.clone()),
        _ => error.clone(),
    }
}

/// Extract a symbol operand from a stack value (R5). The condition
/// system's four arms (WithHandlers clauses, Signal, InvokeRestart,
/// FindRestart) share one typed rejection when the operand isn't a
/// symbol.
pub(super) fn symbol_operand(value: &Value) -> Result<String, EvalError> {
    match value {
        Value::Symbol(s) => Ok((s.clone()).to_string()),
        other => Err(EvalError::type_error("symbol", other.value_type())),
    }
}

/// Identity of an engine executor (R5): a `dyn EvalEngine` view's data
/// pointer is stable for one executor's lifetime and equal across views
/// of the same object — the property the dynamic-chain owner tag and the
/// restart closure's ownership check both rely on. The executor must not
/// move during a run.
pub(super) fn engine_identity(engine: &dyn EvalEngine) -> usize {
    engine as *const dyn EvalEngine as *const u8 as usize
}

/// Observation reports for a compiled call (R5). Both ports report here:
/// the event port names the callee, the teaching port names the CALLER's
/// module — the redaction boundary an allowlist matches on — and renders
/// the arguments under its caps, only once opted in. P-1 (PF-1): the
/// callee name is materialized only when a port is listening — with no
/// observer the call path used to pay a String clone per compiled call
/// regardless.
pub(super) fn report_compiled_call(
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
pub(super) fn report_return(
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
pub(super) fn stamp_tail_origin(state: &mut RunState<'_>, engine: &dyn EvalEngine, callee_is_user: bool) {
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
pub(super) fn source_is_user(id: Option<crate::span::SourceId>, engine: &dyn EvalEngine) -> bool {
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
        Some(Value::Vector(items)) => items,
            Some(Value::List(lp)) => &lp.items,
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
        Value::Symbol(s) => Sexp::Symbol((s.clone()).to_string(), None),
        Value::Keyword(k) => Sexp::Keyword((k.clone()).to_string(), None),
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

pub(super) fn instruction_source_span(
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
pub(super) fn constant_existing(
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
pub(super) enum SlotTarget {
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
pub(super) fn resolve_slot_target(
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
    fn verify_and_read(&self, env: &Gc<Env>, root_env: &Gc<Env>, site: u64) -> Option<Value> {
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
                if root_env.id() != *id || root_env.generation() != *generation {
                    return None;
                }
                let mut cursor: Option<&Gc<Env>> = Some(root_env);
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

    #[inline]
    fn verify_holder<'a>(
        &self,
        env: &'a Gc<Env>,
        root_env: &'a Gc<Env>,
    ) -> Option<&'a Gc<Env>> {
        let mut cursor: Option<&'a Gc<Env>> = Some(env);
        let mut holder: Option<&'a Gc<Env>> = None;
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
                if root_env.id() != *id || root_env.generation() != *generation {
                    return None;
                }
                let mut cursor: Option<&'a Gc<Env>> = Some(root_env);
                let mut root_holder: Option<&'a Gc<Env>> = None;
                for (id, generation) in &self.root_path {
                    let scope = cursor?;
                    if scope.id() != *id || scope.generation() != *generation {
                        return None;
                    }
                    cursor = scope.parent_handle();
                    root_holder = Some(scope);
                }
                root_holder
            }
            None => holder,
        }
    }

    #[inline]
    fn verify_native_kind(
        &self,
        env: &Gc<Env>,
        root_env: &Gc<Env>,
    ) -> Option<crate::value::NativeKind> {
        let kind = self.native_kind?;
        self.verify_holder(env, root_env)?;
        Some(kind)
    }

    #[inline]
    fn with_verified_value<R>(
        &self,
        env: &Gc<Env>,
        root_env: &Gc<Env>,
        site: u64,
        f: impl FnOnce(&Value) -> R,
    ) -> Option<R> {
        self.verify_holder(env, root_env)?.with_slot_value(site, f)
    }
}

impl GlobalSlot {
    #[inline]
    pub(crate) fn resolve(
        &self,
        env: &Gc<Env>,
        engine: &dyn EvalEngine,
    ) -> Result<Value, EvalError> {
        self.resolve_with_root(env, engine.env(), engine)
    }

    #[inline]
    pub(crate) fn resolve_native_kind_with_root(
        &self,
        env: &Gc<Env>,
        root_env: &Gc<Env>,
    ) -> Option<crate::value::NativeKind> {
        if self.fast_env_id.get() == env.id() && self.fast_env_gen.get() == env.generation() {
            return self.fast_native.get();
        }
        let evidence = self.evidence.borrow();
        evidence.as_ref()?.verify_native_kind(env, root_env)
    }

    #[inline]
    pub(crate) fn with_resolved_value_with_root<R>(
        &self,
        env: &Gc<Env>,
        root_env: &Gc<Env>,
        f: impl FnOnce(&Value) -> R,
    ) -> Option<R> {
        if self.fast_env_id.get() == env.id() && self.fast_env_gen.get() == env.generation() {
            return env.with_slot_value(self.site, f);
        }
        let evidence = self.evidence.borrow();
        evidence
            .as_ref()?
            .with_verified_value(env, root_env, self.site, f)
    }

    #[inline(always)]
    pub(crate) fn fast_same_module_fn(
        &self,
        env: &Gc<Env>,
        module: &std::sync::Arc<crate::vm::types::ModuleArtifact>,
    ) -> Option<usize> {
        if self.fast_env_id.get() == env.id()
            && self.fast_env_gen.get() == env.generation()
            && self.fast_fn_mod.get() == std::sync::Arc::as_ptr(module) as usize
        {
            let idx = self.fast_fn_index.get();
            if idx != u32::MAX {
                return Some(idx as usize);
            }
        }
        None
    }

    #[inline]
    pub(crate) fn resolve_with_root(
        &self,
        env: &Gc<Env>,
        root_env: &Gc<Env>,
        engine: &dyn EvalEngine,
    ) -> Result<Value, EvalError> {
        if self.fast_env_id.get() == env.id() && self.fast_env_gen.get() == env.generation() {
            if let Some(value) = env.slot_value(self.site) {
                return Ok(value);
            }
        }
        if let Some(evidence) = self.evidence.borrow().as_ref() {
            if let Some(value) = evidence.verify_and_read(env, root_env, self.site) {
                return Ok(value);
            }
        }
        self.resolve_slow(env, engine)
    }

    #[cold]
    #[inline(never)]
    fn resolve_slow(
        &self,
        env: &Gc<Env>,
        engine: &dyn EvalEngine,
    ) -> Result<Value, EvalError> {
        let mut path = self
            .evidence
            .borrow_mut()
            .take()
            .map_or_else(Vec::new, |evidence| evidence.path);
        let target = resolve_slot_target(engine, &self.name, env, &mut path, self.ns)?;
        match target {
            SlotTarget::Chain { capture, value } => {
                let native_kind = match &value {
                    Value::NativeFunction(nf) => Some(nf.kind()),
                    _ => None,
                };
                capture.set_slot_value(self.site, value.clone());
                if path.len() == 1 {
                    self.fast_env_id.set(path[0].0);
                    self.fast_env_gen.set(path[0].1);
                    self.fast_native.set(native_kind);
                    let (fn_mod, fn_idx) = match &value {
                        Value::Function(f) if f.env.id() == path[0].0 => match f.compiled.as_ref() {
                            Some(c) if c.captures.is_empty() => (
                                std::sync::Arc::as_ptr(&c.module) as usize,
                                c.fn_index as u32,
                            ),
                            _ => (0, u32::MAX),
                        },
                        _ => (0, u32::MAX),
                    };
                    self.fast_fn_mod.set(fn_mod);
                    self.fast_fn_index.set(fn_idx);
                } else {
                    self.fast_env_id.set(0);
                    self.fast_env_gen.set(0);
                    self.fast_native.set(None);
                    self.fast_fn_mod.set(0);
                    self.fast_fn_index.set(u32::MAX);
                }
                *self.evidence.borrow_mut() = Some(SlotEvidence {
                    path,
                    root: None,
                    root_path: Vec::new(),
                    native_kind,
                });
                Ok(value)
            }
            SlotTarget::Root {
                root,
                root_env,
                root_path,
                value,
            } => {
                let native_kind = match &value {
                    Value::NativeFunction(nf) => Some(nf.kind()),
                    _ => None,
                };
                root_env.set_slot_value(self.site, value.clone());
                self.fast_env_id.set(0);
                self.fast_env_gen.set(0);
                self.fast_native.set(None);
                self.fast_fn_mod.set(0);
                self.fast_fn_index.set(u32::MAX);
                *self.evidence.borrow_mut() = Some(SlotEvidence {
                    path,
                    root: Some(root),
                    root_path,
                    native_kind,
                });
                Ok(value)
            }
            SlotTarget::Uncached(value) => {
                self.fast_env_id.set(0);
                self.fast_env_gen.set(0);
                self.fast_native.set(None);
                self.fast_fn_mod.set(0);
                self.fast_fn_index.set(u32::MAX);
                Ok(value)
            }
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

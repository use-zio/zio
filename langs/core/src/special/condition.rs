//! Condition / restart / cleanup forms (condition contract §2–§5).
//!
//! The dynamic handler and restart chains live in the eval engine (see
//! `EvalEngine`'s frame methods); the forms here push/pop frames and
//! translate signals into control transfers. Handlers are found at the
//! *signal site* (innermost-first walk of the engine's handler chain), so
//! a handler that invokes a restart is still inside the restart-case's
//! dynamic extent — the `RestartRequested` transfer then unwinds to the
//! binding restart-case, running `unwind-protect` cleanups on the way.

use im::Vector;

use crate::context::{EvalEngine, HandlerFrame, RestartFrame};
use crate::env::Env;
use crate::error::EvalError;
use crate::gc::Gc;
use crate::sexp::Sexp;
use crate::special::{TailResult, eval_last_body, parse_params};
use crate::value::{Condition, Value};

/// RAII guard popping `count` handler frames on any exit path.
struct PopHandlers<'e>(&'e dyn EvalEngine, usize);

impl Drop for PopHandlers<'_> {
    fn drop(&mut self) {
        for _ in 0..self.1 {
            self.0.pop_handler_frame();
        }
    }
}

/// Pop exactly the restart frames owned by this scope, including zero.
struct PopRestarts<'e>(&'e dyn EvalEngine, usize);

impl Drop for PopRestarts<'_> {
    fn drop(&mut self) {
        for _ in 0..self.1 {
            self.0.pop_restart_frame();
        }
    }
}

/// Drain calls inside the dynamic extent, but let loop recur unwind normally.
fn finish_protected(
    mut result: TailResult,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    while let TailResult::TailCall(function, args) = result {
        result = crate::eval::apply(function, args, engine)?;
        // Recur from a callee cannot target a loop in its caller.
        if matches!(result, TailResult::Recur(_)) {
            return Err(EvalError::custom("unexpected recur"));
        }
    }
    Ok(result)
}

// ── condition? ─────────────────────────────────────────────────────

/// (condition? v) — predicate (contract §2).
pub fn do_condition_q(
    args: &[Sexp],
    env: &Gc<Env>,
    _tail: bool,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let v = engine.eval_expr(&args[0], env, false)?.into_value();
    Ok(TailResult::Value(Value::Boolean(matches!(
        v,
        Value::Condition(_)
    ))))
}

// ── signal-condition! / error! ─────────────────────────────────────

/// `(signal-condition! <name> <payload>...)` — raise a condition
/// (contract §2). The condition name is a symbol; remaining args are the
/// payload values.
pub fn do_signal_condition(
    args: &[Sexp],
    env: &Gc<Env>,
    _tail: bool,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    signal(args, env, engine)
}

/// `(error! <name> <payload>...)` — raise a condition marked as an error.
/// In this slice both forms behave identically: the signal path, handler
/// dispatch, and the uncaught report are the same.
pub fn do_error_bang(
    args: &[Sexp],
    env: &Gc<Env>,
    _tail: bool,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    signal(args, env, engine)
}

fn signal(args: &[Sexp], env: &Gc<Env>, engine: &dyn EvalEngine) -> Result<TailResult, EvalError> {
    if args.is_empty() {
        return Err(EvalError::invalid_form(
            "condition name required: (signal-condition! <name> <payload>...)",
        ));
    }
    let name_val = engine.eval_expr(&args[0], env, false)?.into_value();
    let name = match &name_val {
        Value::Symbol(s) => s.clone(),
        other => {
            return Err(EvalError::type_error("symbol", other.value_type()));
        }
    };
    let mut payload = Vector::new();
    for arg in &args[1..] {
        payload.push_back(engine.eval_expr(arg, env, false)?.into_value());
    }
    engine.signal_condition(Condition::new(name, payload, args[0].span()))?;
    // Unreachable on a condition-capable engine: recovery transfers
    // control via Err, declines end in the uncaught error above.
    Ok(TailResult::Value(Value::Nil))
}

/// ADR-087 决定 2 / R-ERR-09: the legacy `Value::Condition` face under
/// the unified error projection. A signalled legacy condition (the
/// condition contract §2 shape `signal-condition!` / `error!` / the
/// `with-handlers` name dispatch build) folds into the stable `Error`
/// root representation, keeping its readable data:
///
/// - the condition NAME becomes the plain-text `:message` (it is the
///   dispatch key the uncaught-condition display already renders);
/// - the payload values become the `:data` list — the same values the
///   legacy payload carried, in order;
/// - the span is the error's own span context (the one
///   `EvalError::condition` seeded from the condition).
///
/// `None` only on a bare host with no bootstrapped kernel roots; the
/// caller keeps the original `EvalError` in that case.
pub(crate) fn project_legacy_condition(
    condition: &Condition,
    span: &crate::error::SpanContext,
    env: &Gc<Env>,
) -> Option<Value> {
    let class = crate::zos::class::error_root(env)?;
    let payload = condition.payload.clone();
    let data = if payload.is_empty() {
        None
    } else {
        Some(Value::list(payload))
    };
    Some(crate::zos::class::error_condition_instance(
        class,
        &condition.name,
        crate::error::condition_span_value(span.span),
        data,
    ))
}

// ── with-handlers ──────────────────────────────────────────────────

/// `(with-handlers ((<name> <handler-fn>) ...) <body> ...)` — bind
/// handlers dynamically for the body (contract §3). Handler functions are
/// evaluated at entry; the frame they occupy is active only while the body
/// runs. A matching handler is invoked at the signal site, innermost
/// (most recent) first; returning normally declines the condition.
pub fn do_with_handlers(
    args: &[Sexp],
    env: &Gc<Env>,
    tail: bool,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    if args.is_empty() {
        return Err(EvalError::invalid_form(
            "with-handlers requires clauses and a body",
        ));
    }
    let clauses = match &args[0] {
        Sexp::List(l, _) => l,
        other => {
            return Err(EvalError::invalid_form(format!(
                "with-handlers clauses must be a list, got {}",
                other.kind()
            )));
        }
    };
    let mut frames: Vec<HandlerFrame> = Vec::with_capacity(clauses.len());
    for clause in clauses {
        let (name, fnexpr) = match clause {
            Sexp::List(parts, _) if parts.len() == 2 => match &parts[0] {
                Sexp::Symbol(s, _) => (s.clone(), &parts[1]),
                other => {
                    return Err(EvalError::invalid_form(format!(
                        "handler condition name must be a symbol, got {}",
                        other.kind()
                    )));
                }
            },
            _ => {
                return Err(EvalError::invalid_form(
                    "handler clause must be (name handler-fn)",
                ));
            }
        };
        let handler = engine.eval_expr(fnexpr, env, false)?.into_value();
        frames.push(HandlerFrame { name, handler });
    }
    let guard = PopHandlers(engine, frames.len());
    for frame in frames {
        engine.push_handler_frame(frame);
    }
    let result = eval_last_body(&args[1..], env, tail, engine)
        .and_then(|result| finish_protected(result, engine));
    drop(guard);
    result
}

// ── restart-case ───────────────────────────────────────────────────

/// `(restart-case <body> (name (arg ...) <body2 ...>) ...)` — bind
/// restarts for the dynamic extent of `<body>` (contract §4). A restart
/// invoked with the wrong arity is a contract error at this boundary.
/// The restart body runs in the lexical env of the restart-case, with the
/// invoke args bound to its params; its value replaces the body's.
pub fn do_restart_case(
    args: &[Sexp],
    env: &Gc<Env>,
    tail: bool,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    if args.is_empty() {
        return Err(EvalError::invalid_form("restart-case requires a body"));
    }
    let body = &args[0];
    let mut frames: Vec<RestartFrame> = Vec::with_capacity(args.len() - 1);
    for clause in &args[1..] {
        let parts = match clause {
            Sexp::List(l, _) => l,
            _ => {
                return Err(EvalError::invalid_form(
                    "restart clause must be (name (params...) body...)",
                ));
            }
        };
        if parts.len() < 2 {
            return Err(EvalError::invalid_form(
                "restart clause must be (name (params...) body...)",
            ));
        }
        let name = match &parts[0] {
            Sexp::Symbol(s, _) => s.clone(),
            other => {
                return Err(EvalError::invalid_form(format!(
                    "restart name must be a symbol, got {}",
                    other.kind()
                )));
            }
        };
        let (params, rest) = parse_params(&parts[1])?;
        if rest.is_some() {
            return Err(EvalError::invalid_form(
                "restart params cannot use &rest (fixed arity contract)",
            ));
        }
        let body: Vec<Sexp> = parts.iter().skip(2).cloned().collect();
        frames.push(RestartFrame {
            name,
            params,
            body,
            env: env.clone(),
        });
    }
    for frame in &frames {
        engine.push_restart_frame(frame.clone());
    }
    let guard = PopRestarts(engine, frames.len());
    let result = engine
        .eval_expr(body, env, tail)
        .and_then(|result| finish_protected(result, engine));
    match result {
        Ok(r) => Ok(r),
        Err(EvalError::RestartRequested { name, args, span }) => {
            // The selected clause runs outside this binding's extent.
            drop(guard);
            match frames.iter().rev().find(|f| f.name == *name) {
                Some(clause) => {
                    if clause.params.len() != args.len() {
                        return Err(EvalError::custom(format!(
                            "restart '{name}' arity mismatch: expected {}, got {}",
                            clause.params.len(),
                            args.len()
                        )));
                    }
                    let bound_args: Vec<Value> = args.iter().cloned().collect();
                    let restart_env = Gc::new(Env::bind(&clause.env, &clause.params, &bound_args)?);
                    eval_last_body(&clause.body, &restart_env, tail, engine)
                }
                None => Err(EvalError::RestartRequested { name, args, span }),
            }
        }
        Err(e) => Err(e),
    }
}

// ── invoke-restart / find-restart ──────────────────────────────────

/// `(invoke-restart 'name arg ...)` — transfer control to the nearest
/// dynamic restart of that name (contract §4). Arity is enforced at the
/// binding restart-case.
pub fn do_invoke_restart(
    args: &[Sexp],
    env: &Gc<Env>,
    _tail: bool,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    if args.is_empty() {
        return Err(EvalError::wrong_arg_count_min(1, 0));
    }
    let name_val = engine.eval_expr(&args[0], env, false)?.into_value();
    let name = match &name_val {
        Value::Symbol(s) => s.clone(),
        other => {
            return Err(EvalError::type_error("symbol", other.value_type()));
        }
    };
    let mut vals = Vector::new();
    for arg in &args[1..] {
        vals.push_back(engine.eval_expr(arg, env, false)?.into_value());
    }
    engine.invoke_restart(&name, vals)?;
    Ok(TailResult::Value(Value::Nil))
}

/// `(find-restart 'name)` — the restart function, or `nil` when no
/// restart with that name is in scope (contract §4).
pub fn do_find_restart(
    args: &[Sexp],
    env: &Gc<Env>,
    _tail: bool,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let name_val = engine.eval_expr(&args[0], env, false)?.into_value();
    let name = match &name_val {
        Value::Symbol(s) => s.clone(),
        other => {
            return Err(EvalError::type_error("symbol", other.value_type()));
        }
    };
    Ok(TailResult::Value(engine.find_restart(&name)?))
}

// ── unwind-protect ─────────────────────────────────────────────────

/// `(unwind-protect <body> <cleanup> ...)` — run every cleanup form when
/// the body exits, in every direction: normal return, condition
/// propagation, or restart transfer (contract §5). A failing cleanup is
/// reported after the original exit cause, never instead of it.
pub fn do_unwind_protect(
    args: &[Sexp],
    env: &Gc<Env>,
    tail: bool,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    if args.is_empty() {
        return Err(EvalError::invalid_form("unwind-protect requires a body"));
    }
    let body_result = engine
        .eval_expr(&args[0], env, tail)
        .and_then(|result| finish_protected(result, engine));
    run_cleanup_forms(body_result, &args[1..], env, engine)
}

/// Run the cleanup forms of a protected form over an already-decided
/// body outcome, and fold a failing cleanup with the body's exit cause.
///
/// This is the ONE cleanup discipline both protected forms use
/// (`unwind-protect` and `try`'s trailing `finally`, ADR-087 决定 2):
/// every cleanup form runs, in order, on every exit — a failing cleanup
/// never skips the rest and only the FIRST failure is reported; the
/// cleanup's own value is discarded; a failing cleanup folds with the
/// body's outcome — the ORIGINAL cause first (`WithCleanupError
/// { cause, cleanup }`), and a cleanup failure on an otherwise
/// successful body replaces the body's value with the failure.
///
/// ADR-050 §3: the protected body's multiple-values delivery survives
/// the cleanup. A cleanup form that CALLS a function clears the
/// register at call entry (ADR-050 §3), so the body's delivery is
/// captured before the cleanups and restored after them. A body that
/// exited with an ERROR carries no delivery — the non-local exit
/// clears the register, and the cleanup's own delivery never leaks
/// into the exit.
pub(crate) fn run_cleanup_forms(
    body_result: Result<TailResult, EvalError>,
    cleanups: &[Sexp],
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    // The body's delivery (ADR-050): Some for a multi-value delivery,
    // None for the single-value fast path.
    let carried = crate::mvalues::peek();
    let mut cleanup_err: Option<EvalError> = None;
    for cleanup in cleanups {
        if let Err(e) = engine.eval_expr(cleanup, env, false)
            && cleanup_err.is_none()
        {
            cleanup_err = Some(e);
        }
        // ADR-066: a cleanup form is consumed for effect — its delivery
        // must not leak into the protected form's exit.
        crate::mvalues::clear();
    }
    match (body_result, cleanup_err) {
        (Ok(r), None) => {
            // Restore the body's own delivery over the cleanup's.
            match carried {
                Some(values) => crate::mvalues::set((*values).clone()),
                None => crate::mvalues::clear(),
            }
            Ok(r)
        }
        (Ok(_), Some(e)) => {
            crate::mvalues::clear();
            Err(e)
        }
        (Err(cause), None) => {
            crate::mvalues::clear();
            Err(cause)
        }
        (Err(cause), Some(cleanup)) => {
            crate::mvalues::clear();
            let span = cause.span_context().clone();
            Err(EvalError::WithCleanupError {
                cause: Box::new(cause),
                cleanup: Box::new(cleanup),
                span,
            })
        }
    }
}

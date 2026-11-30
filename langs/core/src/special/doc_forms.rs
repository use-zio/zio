//! ADR-080 — the documentation accessor and its setter.
//!
//! `(documentation x)` reads the doc a value carries; `(set-documentation
//! x doc)` writes it. The setter is the *canonical* write form: `setf`
//! and `place` are not implemented anywhere in the repository and ADR-053
//! excluded them, so `(setf (documentation x) doc)` stays a future thin
//! sugar over this setter (ADR-080 §3).
//!
//! Both forms are *queries*, never executions: reading a doc never runs
//! the target function, macro, getter or printer (ADR-025/ADR-047).

use crate::context::EvalEngine;
use crate::doc::{Doc, DocFormat};
use crate::env::Env;
use crate::error::EvalError;
use crate::gc::Gc;
use crate::sexp::Sexp;
use crate::special::{FormDoc, TailResult};
use crate::value::Value;

/// `(documentation x)` — the documentation of `x`, or nil.
///
/// `x` is either a symbol — read by name, in Lisp-2 order: the function
/// slot first, then the value slot — or an expression, which is
/// evaluated and read off the resulting value. A quoted symbol
/// (`'name`) resolves by name too.
///
/// Missing and unknown are both nil here: the accessor does not copy the
/// three-state distinction, which stays in the describe face's
/// structured fields.
pub fn do_documentation(
    args: &[Sexp],
    _doc: &FormDoc,
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let doc = match &args[0] {
        Sexp::Symbol(name, _) => lookup_by_name(name, env, engine),
        expr => {
            let value = engine.eval_expr(expr, env, false)?.into_value();
            match &value {
                Value::Symbol(name) => lookup_by_name(name, env, engine),
                other => crate::doc::value_documentation(other),
            }
        }
    };
    Ok(TailResult::Value(match doc {
        Some(doc) => Value::String(doc.text.to_string()),
        None => Value::Nil,
    }))
}

/// `(set-documentation x doc)` — write the documentation of `x`.
///
/// `doc` is evaluated and must be a string. `x` follows the accessor's
/// rule: a symbol names a binding, an expression yields a value. The
/// doc lands on the *value* when the value owns a doc slot (a function,
/// a macro, a generic function, a class) and on the binding's side
/// table otherwise (the `defvar` family, whose values are arbitrary).
///
/// Writing is an explicit action: a macro that generates a definition
/// emits this call, and the call site's own comments never leak into
/// the generated definition (ADR-080 §7).
pub fn do_set_documentation(
    args: &[Sexp],
    _doc: &FormDoc,
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let text = engine.eval_expr(&args[1], env, false)?.into_value();
    let Value::String(text) = &text else {
        return Err(EvalError::type_error("string", text.value_type()));
    };
    // A setter-written doc has no declared source format: it stays
    // explicitly unknown, exactly like a native's registration doc.
    let doc = Doc::new(text.to_string(), DocFormat::Unknown);
    match &args[0] {
        Sexp::Symbol(name, _) => {
            let value = resolve_value(name, env, engine);
            match value {
                Some(value) if crate::doc::set_value_documentation(&value, Some(doc.clone())) => {}
                // A binding whose value owns no doc slot: the doc rides
                // the binding unit (the ADR-080 exception).
                _ => env.set_binding_doc(name, Some(doc.clone())),
            }
        }
        expr => {
            let value = engine.eval_expr(expr, env, false)?.into_value();
            if !crate::doc::set_value_documentation(&value, Some(doc.clone())) {
                return Err(EvalError::invalid_form(
                    "value carries no documentation slot",
                ));
            }
        }
    }
    Ok(TailResult::Value(Value::String(text.to_string())))
}

/// The value a name denotes, in Lisp-2 order: the function slot first,
/// then the value slot, lexical chain before the engine root.
fn resolve_value(name: &str, env: &Gc<Env>, engine: &dyn EvalEngine) -> Option<Value> {
    env.get_fn(name)
        .or_else(|| env.get(name))
        .or_else(|| engine.env().get_fn(name))
        .or_else(|| engine.env().get(name))
}

/// The documentation a name denotes, in Lisp-2 order: the function slot
/// first, then the value slot. A binding whose value owns no doc slot
/// falls back to the binding's side table, and a module name falls back
/// to the module record.
fn lookup_by_name(name: &str, env: &Gc<Env>, engine: &dyn EvalEngine) -> Option<Doc> {
    if let Some(value) = resolve_value(name, env, engine)
        && let Some(doc) = crate::doc::value_documentation(&value)
    {
        return Some(doc);
    }
    // The `defvar` family: the doc rides the binding, not the value.
    if let Some(doc) = env.doc(name) {
        return Some(doc);
    }
    module_doc(name, engine)
}

/// The documentation of the module named `name` (`a.b.c`).
fn module_doc(name: &str, engine: &dyn EvalEngine) -> Option<Doc> {
    let parts: Vec<String> = name.split('.').map(str::to_string).collect();
    let module = engine.find_module(&parts)?;
    module.doc.borrow().clone()
}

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
#[allow(dead_code)]
pub fn do_documentation(
    args: &[Sexp],
    _doc: &FormDoc,
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let result = match &args[0] {
        Sexp::Symbol(name, _) => documentation_for_name(name, env, engine),
        expr => {
            let value = engine.eval_expr(expr, env, false)?.into_value();
            documentation_for_value(&value, env, engine)
        }
    };
    Ok(TailResult::Value(result))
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
#[allow(dead_code)]
pub fn do_set_documentation(
    args: &[Sexp],
    _doc: &FormDoc,
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    match &args[0] {
        Sexp::Symbol(name, _) => {
            let doc_value = engine.eval_expr(&args[1], env, false)?.into_value();
            Ok(TailResult::Value(set_by_name(
                name, &doc_value, env, engine,
            )?))
        }
        expr => {
            let target = engine.eval_expr(expr, env, false)?.into_value();
            let doc_value = engine.eval_expr(&args[1], env, false)?.into_value();
            Ok(TailResult::Value(set_on_value(
                &target, &doc_value, env, engine,
            )?))
        }
    }
}

/// Convert a carried `Doc` into the surface value `(documentation ...)`
/// returns: `nil` when missing or stripped (empty), string otherwise.
fn doc_to_value(doc: Option<Doc>) -> Value {
    match doc {
        Some(doc) if !doc.as_str().trim().is_empty() => {
            Value::String((doc.text.to_string()).into())
        }
        _ => Value::Nil,
    }
}

/// Read the documentation for a named binding/module, returning `Value::String` or `Value::Nil`.
pub(crate) fn documentation_for_name(name: &str, env: &Gc<Env>, engine: &dyn EvalEngine) -> Value {
    doc_to_value(lookup_by_name(name, env, engine))
}

/// Read the documentation for an evaluated value (symbols resolve by name), returning
/// `Value::String` or `Value::Nil`.
pub(crate) fn documentation_for_value(
    value: &Value,
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Value {
    let doc = match value {
        Value::Symbol(name) => lookup_by_name(name, env, engine),
        other => crate::doc::value_documentation(other),
    };
    doc_to_value(doc)
}

/// Validate the documentation payload passed to `(set-documentation x doc)`.
fn parse_doc_value(doc_value: &Value) -> Result<(Doc, Value), EvalError> {
    let Value::String(text) = doc_value else {
        return Err(EvalError::type_error("string", doc_value.value_type()));
    };
    // A setter-written doc has no declared source format: it stays
    // explicitly unknown, exactly like a native's registration doc.
    Ok((
        Doc::new(text.to_string(), DocFormat::Unknown),
        Value::String((text.to_string()).into()),
    ))
}

/// Write the documentation of a named binding (`x` in `(set-documentation x doc)`).
pub(crate) fn set_by_name(
    name: &str,
    doc_value: &Value,
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    let (doc, result) = parse_doc_value(doc_value)?;
    let value = resolve_value(name, env, engine);
    match value {
        Some(value) if crate::doc::set_value_documentation(&value, Some(doc.clone())) => {}
        // A binding whose value owns no doc slot: the doc rides
        // the binding unit (the ADR-080 exception).
        _ => {
            if env.get(name).is_some() || env.get_fn(name).is_some() {
                env.set_binding_doc(name, Some(doc));
            } else if engine.env().get(name).is_some() || engine.env().get_fn(name).is_some() {
                engine.env().set_binding_doc(name, Some(doc));
            } else {
                env.set_binding_doc(name, Some(doc));
            }
        }
    }
    Ok(result)
}

/// Write the documentation of an evaluated target (`target` in `(set-documentation expr doc)`).
/// A quoted symbol (`Value::Symbol`) resolves by name identically to `(documentation 'x)`.
pub(crate) fn set_on_value(
    target: &Value,
    doc_value: &Value,
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    if let Value::Symbol(name) = target {
        return set_by_name(name, doc_value, env, engine);
    }
    let (doc, result) = parse_doc_value(doc_value)?;
    if !crate::doc::set_value_documentation(target, Some(doc)) {
        return Err(EvalError::invalid_form(
            "value carries no documentation slot",
        ));
    }
    Ok(result)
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
pub(crate) fn lookup_by_name(name: &str, env: &Gc<Env>, engine: &dyn EvalEngine) -> Option<Doc> {
    if let Some(value) = resolve_value(name, env, engine)
        && let Some(doc) = crate::doc::value_documentation(&value)
    {
        return Some(doc);
    }
    // The `defvar` family: the doc rides the binding, not the value.
    if let Some(doc) = env.doc(name).or_else(|| engine.env().doc(name)) {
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

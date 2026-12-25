//! Multiple Values special forms (ADR-050): the AST-face semantics for
//! `values` / `multiple-value-bind` / `multiple-value-list` /
//! `nth-value` / `multiple-value-call`. The compiled and meta faces
//! carry the same contracts (compiler.zio / evaluator.zio), pinned by
//! multiple_values_contract.rs on all three faces.
//!
//! Register discipline (ADR-050 §3): these forms CLEAR the register
//! before evaluating their value forms, so a stale delivery from an
//! earlier `values` can never leak into a later context; the consumer
//! then takes the register after the value form returns (the value
//! form's own `values` delivery re-set it).

use std::sync::Arc;

use im::Vector;

use crate::error::EvalError;
use crate::gc::Gc;
use crate::sexp::Sexp;
use crate::special::TailResult;
use crate::value::Value;

#[allow(dead_code)]
fn names_from(arg: &Sexp, form: &str) -> Result<Vec<String>, EvalError> {
    match arg {
        Sexp::List(list, _) => {
            let mut names = Vec::new();
            for item in list.iter() {
                match item {
                    Sexp::Symbol(s, _) => names.push(s.clone()),
                    other => {
                        return Err(EvalError::invalid_form(format!(
                            "{form} binding names must be symbols, got {}",
                            other.kind()
                        )));
                    }
                }
            }
            Ok(names)
        }
        other => Err(EvalError::invalid_form(format!(
            "{form} requires a list of binding names, got {}",
            other.kind()
        ))),
    }
}

/// `(values)`, `(values x)`, `(values x y …)` — the sole explicit
/// multiple-value producer. `(values x)` ≡ x (the single-value fast
/// path leaves the register untouched); zero values deliver an empty
/// register with nil as the primary.
#[allow(dead_code)]
pub fn do_values(
    args: &[Sexp],
    env: &Gc<crate::env::Env>,
    engine: &dyn crate::context::EvalEngine,
) -> Result<TailResult, EvalError> {
    let mut values: Vector<Value> = Vector::new();
    for arg in args {
        values.push_back(engine.eval_expr(arg, env, false)?.into_value());
    }
    if values.len() == 1 {
        return Ok(TailResult::Value(
            values.front().cloned().unwrap_or(Value::Nil),
        ));
    }
    let primary = values.front().cloned().unwrap_or(Value::Nil);
    crate::mvalues::set(values);
    Ok(TailResult::Value(primary))
}

#[allow(dead_code)]
fn value_of(taken: &Option<Arc<Vector<Value>>>, index: usize, primary: &Value) -> Value {
    match taken {
        Some(values) => values.get(index).cloned().unwrap_or(Value::Nil),
        None => {
            if index == 0 {
                primary.clone()
            } else {
                Value::Nil
            }
        }
    }
}

/// `(multiple-value-bind (a b …) value-form body…)` — binds name i to
/// value i (missing values nil, extras discarded; a plain single value
/// binds name 0 with the rest nil).
#[allow(dead_code)]
pub fn do_multiple_value_bind(
    args: &[Sexp],
    env: &Gc<crate::env::Env>,
    engine: &dyn crate::context::EvalEngine,
) -> Result<TailResult, EvalError> {
    if args.len() < 2 {
        return Err(EvalError::wrong_arg_count_min(3, args.len()));
    }
    let names = names_from(&args[0], "multiple-value-bind")?;
    crate::mvalues::clear();
    let primary = engine.eval_expr(&args[1], env, false)?.into_value();
    let taken = crate::mvalues::take();
    let child = Gc::new(crate::env::Env::new(Some(env.clone())));
    child.mark_frame();
    for (index, name) in names.iter().enumerate() {
        child.set(name.clone(), value_of(&taken, index, &primary));
    }
    let mut last = Value::Nil;
    for form in &args[2..] {
        last = crate::eval::eval_in_env(form, engine, &child)?;
    }
    Ok(TailResult::Value(last))
}

/// `(multiple-value-list value-form)` — the register as a list; a plain
/// single value yields the one-element list, zero values the empty list.
#[allow(dead_code)]
pub fn do_multiple_value_list(
    args: &[Sexp],
    env: &Gc<crate::env::Env>,
    engine: &dyn crate::context::EvalEngine,
) -> Result<TailResult, EvalError> {
    match args.first() {
        Some(form) => {
            crate::mvalues::clear();
            let primary = engine.eval_expr(form, env, false)?.into_value();
            let value = match crate::mvalues::take() {
                Some(values) => Value::from_spine(Arc::new(values.as_ref().clone())),
                None => Value::from_spine(Arc::new(Vector::unit(primary))),
            };
            Ok(TailResult::Value(value))
        }
        None => Err(EvalError::wrong_arg_count_min(1, args.len())),
    }
}

/// `(nth-value i value-form)` — value i of the delivery, nil out of
/// range.
#[allow(dead_code)]
pub fn do_nth_value(
    args: &[Sexp],
    env: &Gc<crate::env::Env>,
    engine: &dyn crate::context::EvalEngine,
) -> Result<TailResult, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count_range(2, 2, args.len()));
    }
    let index = match engine.eval_expr(&args[0], env, false)?.into_value() {
        Value::Integer(n) if n >= 0 => n as usize,
        other => {
            return Err(EvalError::type_error("integer", other.value_type()));
        }
    };
    crate::mvalues::clear();
    let primary = engine.eval_expr(&args[1], env, false)?.into_value();
    let value = match crate::mvalues::take() {
        Some(values) => values.get(index).cloned().unwrap_or(Value::Nil),
        None => {
            if index == 0 {
                primary
            } else {
                Value::Nil
            }
        }
    };
    Ok(TailResult::Value(value))
}

/// `(multiple-value-call f form…)` — each form's delivery concatenated
/// in order as f's arguments; a plain single value contributes itself.
/// f receives exactly as many arguments as values were delivered.
#[allow(dead_code)]
pub fn do_multiple_value_call(
    args: &[Sexp],
    env: &Gc<crate::env::Env>,
    engine: &dyn crate::context::EvalEngine,
) -> Result<TailResult, EvalError> {
    if args.is_empty() {
        return Err(EvalError::wrong_arg_count_min(1, args.len()));
    }
    crate::mvalues::clear();
    let func = engine.eval_expr(&args[0], env, false)?.into_value();
    let mut acc: Vector<Value> = Vector::new();
    for form in &args[1..] {
        crate::mvalues::clear();
        let primary = engine.eval_expr(form, env, false)?.into_value();
        match crate::mvalues::take() {
            Some(values) => acc.extend(values.iter().cloned()),
            None => acc.push_back(primary),
        }
    }
    crate::eval::apply(func, acc.into_iter().collect(), engine)
}

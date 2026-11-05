use std::sync::Arc;

use crate::context::EvalEngine;
use crate::env::Env;
use crate::error::EvalError;
use crate::sexp::Sexp;
use crate::special::{TailResult, parse_params};
use crate::value::{Function, Macro, Value};
use crate::gc::Gc;

// ── def ────────────────────────────────────────────────────────────

pub fn do_def(
    args: &[Sexp],
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let name = match &args[0] {
        Sexp::Symbol(s, _) => s.clone(),
        other => {
            return Err(EvalError::invalid_form(format!(
                "def requires a symbol, got {}",
                other.kind()
            )));
        }
    };
    let val = engine.eval_expr(&args[1], env, false)?.into_value();
    env.set(name, val.clone());
    Ok(TailResult::Value(val))
}

// ── defn ──────────────────────────────────────────────────────────

pub fn do_defn(
    args: &[Sexp],
    env: &Gc<Env>,
    _engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    if args.len() < 3 {
        return Err(EvalError::wrong_arg_count_min(3, args.len()));
    }
    let name = match &args[0] {
        Sexp::Symbol(s, _) => s.clone(),
        other => {
            return Err(EvalError::invalid_form(format!(
                "defn requires a symbol, got {}",
                other.kind()
            )));
        }
    };
    let (params, rest_param) = parse_params(&args[1])?;
    let body = if args.len() == 3 {
        args[2].clone()
    } else {
        // A body with several forms is a *sequence*, and it has to say
        // so. A bare list reads as a call whose head is the first
        // expression, so `(defn f [] (println "a") (println "b"))`
        // evaluated `(println "a")` as an application. `do` takes the
        // forms as its own arguments, not wrapped in a list.
        let mut do_form = im::Vector::new();
        do_form.push_back(Sexp::Symbol("do".into(), None));
        do_form.extend(args[2..].iter().cloned());
        Sexp::List(do_form, None)
    };

    let fn_val = Value::Function(Gc::new(Function {
        params,
        rest_param,
        body,
        env: env.clone(),
        compiled: None,
    }));
    env.set(name, fn_val.clone());
    Ok(TailResult::Value(fn_val))
}

// ── fn ────────────────────────────────────────────────────────────

pub fn do_fn(args: &[Sexp], env: &Gc<Env>) -> Result<TailResult, EvalError> {
    if args.is_empty() {
        return Err(EvalError::invalid_form("fn requires at least params"));
    }
    let (params, rest_param) = parse_params(&args[0])?;
    let body = if args.len() == 1 {
        // (fn []) with no body is allowed, body is nil
        Sexp::Nil
    } else if args.len() == 2 {
        args[1].clone()
    } else {
        // Same as `defn`: a multi-expression body is a `do` sequence,
        // with the forms as `do`'s own arguments.
        let mut do_form = im::Vector::new();
        do_form.push_back(Sexp::Symbol("do".into(), None));
        do_form.extend(args[1..].iter().cloned());
        Sexp::List(do_form, None)
    };
    Ok(TailResult::Value(Value::Function(Gc::new(Function {
        params,
        rest_param,
        body,
        env: env.clone(),
        compiled: None,
    }))))
}

// ── defmacro ─────────────────────────────────────────────────────

pub fn do_defmacro(
    args: &[Sexp],
    env: &Gc<Env>,
    _engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    if args.len() < 2 {
        return Err(EvalError::wrong_arg_count_min(2, args.len()));
    }
    let name = match &args[0] {
        Sexp::Symbol(s, _) => s.clone(),
        other => {
            return Err(EvalError::invalid_form(format!(
                "defmacro requires a symbol, got {}",
                other.kind()
            )));
        }
    };

    // Check if this is a syntax-rules macro (no explicit params)
    let is_syntax_rules = matches!(&args[1], Sexp::List(list, _) if !list.is_empty()
        && matches!(&list[0], Sexp::Symbol(s, _) if s == "syntax-rules"));

    let (params, rest_param, body) = if is_syntax_rules {
        // syntax-rules: capture all args as variadic, body is the rules form
        (
            im::vector!["_args".into()],
            Some("_args".into()),
            args[1].clone(),
        )
    } else {
        if args.len() < 3 {
            return Err(EvalError::wrong_arg_count_min(3, args.len()));
        }
        let (params, rest_param) = parse_params(&args[1])?;
        let body = if args.len() == 3 {
            args[2].clone()
        } else {
            // Multiple body forms: wrap in (do ...) so the body evaluates
            // as a sequence instead of a call whose head is the first form.
            let mut forms = im::Vector::new();
            forms.push_back(Sexp::Symbol("do".into(), None));
            for form in &args[2..] {
                forms.push_back(form.clone());
            }
            Sexp::List(forms, None)
        };
        (params, rest_param, body)
    };

    let macro_val = Value::Macro(Gc::new(Macro {
        name: name.clone(),
        params,
        rest_param,
        body,
        env: env.clone(),
        compiled: None,
    }));
    env.set(name, macro_val.clone());
    Ok(TailResult::Value(macro_val))
}

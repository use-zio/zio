use crate::context::EvalEngine;
use crate::env::Env;
use crate::error::EvalError;
use crate::sexp::Sexp;
use crate::special::TailResult;
use crate::value::Value;

use crate::gc::Gc;
use std::sync::Arc;

// ── quote ──────────────────────────────────────────────────────────

pub fn do_quote(args: &[Sexp], env: &Gc<Env>) -> Result<TailResult, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    Ok(TailResult::Value(quoted_value(&args[0], env)?))
}

/// ADR-087 §4.3 (R-MOD-13): quoting is a syntax→datum seam, so a
/// namespace keyword (`::foo` / `::alias/foo`, whose stored text keeps
/// the leading colon) reads as the module-qualified keyword here too —
/// compositionally through quoted lists, vectors, maps and dotted
/// pairs. Resolution runs under the quoting environment's nearest
/// module lexical scope (the defining scope), so a quoted literal never
/// follows a dynamic caller. Plain `:foo` passes through untouched.
fn quoted_value(expr: &Sexp, env: &Gc<Env>) -> Result<Value, EvalError> {
    Ok(match expr {
        Sexp::Keyword(k, span) if k.starts_with(':') => Value::Keyword(
            (crate::special::module_forms::expand_ns_keyword_in_env(k, env)
                .map_err(|error| error.with_opt_span(*span))?)
            .into(),
        ),
        Sexp::List(items, _) => {
            let mut out = im::Vector::new();
            for item in items.iter() {
                out.push_back(quoted_value(item, env)?);
            }
            Value::from_spine(Arc::new(out))
        }
        Sexp::Dotted(items, tail, _) => {
            let mut out = im::Vector::new();
            for item in items.iter() {
                out.push_back(quoted_value(item, env)?);
            }
            Value::dotted(out, quoted_value(tail, env)?)
        }
        Sexp::Vector(items, _) => Value::Vector(Arc::new(
            items
                .iter()
                .map(|item| quoted_value(item, env))
                .collect::<Result<_, _>>()?,
        )),
        Sexp::Set(items, _) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items.iter() {
                out.push(quoted_value(item, env)?);
            }
            Value::set(out)
        }
        Sexp::Map(entries, _) => {
            let mut out = im::HashMap::new();
            for (key, value) in entries.iter() {
                out.insert(quoted_value(key, env)?, quoted_value(value, env)?);
            }
            Value::Map(std::sync::Arc::new(out))
        }
        other => Value::from(other.clone()),
    })
}

// ── quasiquote ─────────────────────────────────────────────────────

/// (quasiquote form) — template written as `` `form ``. A `,expr` inside the
/// template evaluates; a `,@expr` splices a list or vector into the enclosing
/// list or vector. A nested backquote increases depth: only the `,` at the
/// matching depth evaluates, deeper ones are rebuilt literally.
#[allow(dead_code)]
pub fn do_quasiquote(
    args: &[Sexp],
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    Ok(TailResult::Value(quasi(&args[0], 1, env, engine)?))
}

/// If `s` is a two-element list headed by `unquote`, `unquote-splicing` or
/// `quasiquote`, return the head name and the wrapped form.
fn wrapping_form(s: &Sexp) -> Option<(&str, &Sexp)> {
    let Sexp::List(items, _) = s else {
        return None;
    };
    if items.len() != 2 {
        return None;
    }
    let Sexp::Symbol(name, _) = items.front()? else {
        return None;
    };
    match name.as_str() {
        n @ ("unquote" | "unquote-splicing" | "quasiquote") => Some((n, &items[1])),
        _ => None,
    }
}

fn quasi(
    expr: &Sexp,
    depth: u32,
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    if let Some((name, inner)) = wrapping_form(expr) {
        return match (name, depth) {
            ("unquote", 1) => Ok(engine.eval_expr(inner, env, false)?.into_value()),
            ("unquote-splicing", 1) => Err(EvalError::invalid_form(
                "unquote-splicing (,@) outside of a list or vector template",
            )),
            ("quasiquote", _) => {
                let mut out = im::Vector::new();
                out.push_back(Value::Symbol("quasiquote".into()));
                out.push_back(quasi(inner, depth + 1, env, engine)?);
                Ok(Value::from_spine(Arc::new(out)))
            }
            _ => {
                let mut out = im::Vector::new();
                out.push_back(Value::Symbol(name.into()));
                out.push_back(quasi(inner, depth - 1, env, engine)?);
                Ok(Value::from_spine(Arc::new(out)))
            }
        };
    }
    match expr {
        Sexp::List(items, _) => {
            let mut out = im::Vector::new();
            for item in items.iter() {
                if depth == 1 {
                    if let Some(("unquote-splicing", inner)) = wrapping_form(item) {
                        let spliced = engine.eval_expr(inner, env, false)?.into_value();
                        match spliced {
                            seq if seq.seq_items().is_some() => {
                                let vs = seq.seq_items().unwrap();
                                out.extend(vs.iter().cloned())
                            }
                            other => {
                                return Err(EvalError::type_error(
                                    "sequential",
                                    other.value_type(),
                                ));
                            }
                        }
                        continue;
                    }
                }
                out.push_back(quasi(item, depth, env, engine)?);
            }
            Ok(Value::from_spine(Arc::new(out)))
        }
        // ADR-053: a dotted template keeps its tail position — the tail
        // is quasi-expanded like any other element, so `` `(a . ,b) ``
        // evaluates the tail and builds the pair.
        Sexp::Dotted(items, tail, _) => {
            let mut out = im::Vector::new();
            for item in items.iter() {
                out.push_back(quasi(item, depth, env, engine)?);
            }
            let tail_value = quasi(tail, depth, env, engine)?;
            Ok(Value::dotted(out, tail_value))
        }
        Sexp::Vector(items, _) => {
            let mut out = im::Vector::new();
            for item in items.iter() {
                if depth == 1 {
                    if let Some(("unquote-splicing", inner)) = wrapping_form(item) {
                        let spliced = engine.eval_expr(inner, env, false)?.into_value();
                        match spliced {
                            seq if seq.seq_items().is_some() => {
                                let vs = seq.seq_items().unwrap();
                                out.extend(vs.iter().cloned())
                            }
                            other => {
                                return Err(EvalError::type_error(
                                    "sequential",
                                    other.value_type(),
                                ));
                            }
                        }
                        continue;
                    }
                }
                out.push_back(quasi(item, depth, env, engine)?);
            }
            Ok(Value::Vector(Arc::new(out)))
        }
        Sexp::Set(items, _) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items.iter() {
                if depth == 1 {
                    if let Some(("unquote-splicing", inner)) = wrapping_form(item) {
                        let spliced = engine.eval_expr(inner, env, false)?.into_value();
                        match spliced {
                            seq if seq.seq_items().is_some() => {
                                let vs = seq.seq_items().unwrap();
                                out.extend(vs.iter().cloned())
                            }
                            other => {
                                return Err(EvalError::type_error(
                                    "sequential",
                                    other.value_type(),
                                ));
                            }
                        }
                        continue;
                    }
                }
                out.push(quasi(item, depth, env, engine)?);
            }
            Ok(Value::set(out))
        }
        Sexp::Map(m, _) => {
            let mut out = im::HashMap::new();
            for (k, v) in m.iter() {
                out.insert(quasi(k, depth, env, engine)?, quasi(v, depth, env, engine)?);
            }
            Ok(Value::Map(std::sync::Arc::new(out)))
        }
        // ADR-087 §4.3 (R-MOD-13): a template's literal keyword datum is
        // still a keyword datum — a namespace keyword reads as the
        // module-qualified keyword here too, under the template's own
        // (defining) scope. Unquoted parts evaluate normally and expand
        // at their own eval seam.
        other => Ok(match other {
            Sexp::Keyword(k, span) if k.starts_with(':') => Value::Keyword(
                (crate::special::module_forms::expand_ns_keyword_in_env(k, env)
                    .map_err(|error| error.with_opt_span(*span))?)
                .into(),
            ),
            _ => Value::from(other.clone()),
        }),
    }
}

// ── set! ──────────────────────────────────────────────────────────

/// (set! symbol expr) — mutate the binding of `symbol` in the nearest scope
/// where it is defined. Setting an UNDEFINED variable is a typed error
/// (Scheme semantics, 0.3 L5): `def` defines, `set!` mutates — the old
/// define-as-set fallback silently created a binding that `(set! fresh 7)`
/// then read back as if it had always been there.
pub fn do_set(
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
                "set! requires a symbol, got {}",
                other.kind()
            )));
        }
    };
    let val = engine.eval_expr(&args[1], env, false)?.into_value();
    // ADR-066: the set! value position consumes a single value — seal.
    crate::mvalues::clear();
    if !env.set_global(&name, val.clone()) && !engine.env().set_global(&name, val.clone()) {
        return Err(EvalError::custom(format!(
            "cannot set! undefined variable: {name}"
        )));
    }
    Ok(TailResult::Value(val))
}

// ── macroexpand lives in builtins/macroexpand.rs as a native function:
// the quoted form's quote is stripped by evaluation before it runs.
// A special-form variant here used to shadow it and returned the
// (quote ...) wrapper unexpanded — see book/09 documented semantics.

#[cfg(test)]
mod tests {
    use super::*;

    fn root_env() -> Gc<Env> {
        Gc::new(Env::new(None))
    }

    #[test]
    fn test_quote() {
        let args = [Sexp::Integer(42, None)];
        let result = do_quote(&args, &root_env()).unwrap().into_value();
        assert_eq!(result, Value::Integer(42));
    }

    #[test]
    fn test_quote_wrong_arg_count() {
        let result = do_quote(&[], &root_env());
        assert!(result.is_err());
    }
}

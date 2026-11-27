use crate::context::EvalEngine;
use crate::env::Env;
use crate::error::EvalError;
use crate::gc::Gc;
use crate::sexp::Sexp;
use crate::special::{TailResult, eval_last_body};
use crate::value::{Value, is_truthy};

// ── if ────────────────────────────────────────────────────────────

pub fn do_if(
    args: &[Sexp],
    env: &Gc<Env>,
    tail: bool,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    if args.len() < 2 || args.len() > 3 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let test = engine.eval_expr(&args[0], env, false)?;
    let taken = is_truthy(&test.into_value());
    crate::mvalues::clear();
    // The branch is reported because it was *taken*, not because the
    // source mentions an `if`. The arm that did not run produces
    // nothing, which is the whole reason a trace is evidence.
    let observation = engine.observation();
    if observation.is_active() {
        let taken = taken;
        observation.report(
            crate::observer::EventKind::Branch,
            || {
                if taken {
                    "then".to_string()
                } else {
                    "else".to_string()
                }
            },
            args[0].span(),
        );
    }
    if taken {
        engine.eval_expr(&args[1], env, tail)
    } else if args.len() == 3 {
        engine.eval_expr(&args[2], env, tail)
    } else {
        Ok(TailResult::Value(Value::Nil))
    }
}

// ── do ────────────────────────────────────────────────────────────

pub fn do_do(
    args: &[Sexp],
    env: &Gc<Env>,
    tail: bool,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    eval_last_body(args, env, tail, engine)
}

// ── and / or (short-circuit) ────────────────────────────────────

pub fn do_and(
    args: &[Sexp],
    env: &Gc<Env>,
    tail: bool,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    if args.is_empty() {
        return Ok(TailResult::Value(Value::Boolean(true)));
    }
    for (i, arg) in args.iter().enumerate() {
        let is_last = i == args.len() - 1;
        // Only the last operand may run in tail position; its TailResult
        // (possibly a TailCall) propagates untouched to the trampoline.
        if is_last {
            return engine.eval_expr(arg, env, tail);
        }
        let result = engine.eval_expr(arg, env, false)?;
        let val = result.into_value();
        if !is_truthy(&val) {
            return Ok(TailResult::Value(val));
        }
    }
    Ok(TailResult::Value(Value::Boolean(true)))
}

pub fn do_or(
    args: &[Sexp],
    env: &Gc<Env>,
    tail: bool,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    if args.is_empty() {
        return Ok(TailResult::Value(Value::Nil));
    }
    for (i, arg) in args.iter().enumerate() {
        let is_last = i == args.len() - 1;
        if is_last {
            return engine.eval_expr(arg, env, tail);
        }
        let result = engine.eval_expr(arg, env, false)?;
        let val = result.into_value();
        if is_truthy(&val) {
            return Ok(TailResult::Value(val));
        }
    }
    Ok(TailResult::Value(Value::Nil))
}

// ── cond ─────────────────────────────────────────────────────────

pub fn do_cond(
    args: &[Sexp],
    env: &Gc<Env>,
    tail: bool,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    for clause in args {
        let list = match clause {
            Sexp::List(list, _) => list,
            other => {
                return Err(EvalError::invalid_form(format!(
                    "cond clause must be a list, got {}",
                    other.kind()
                )));
            }
        };
        if list.is_empty() {
            return Err(EvalError::invalid_form("cond clause cannot be empty"));
        }
        let test = &list[0];
        if let Sexp::Symbol(s, _) = test {
            if s == "else" {
                let body_slice = list.clone().into_iter().skip(1).collect::<Vec<Sexp>>();
                return eval_last_body(&body_slice, env, tail, engine);
            }
        }
        let test_result = engine.eval_expr(test, env, false)?.into_value();
        if is_truthy(&test_result) {
            let body_slice = list.clone().into_iter().skip(1).collect::<Vec<Sexp>>();
            return eval_last_body(&body_slice, env, tail, engine);
        }
    }
    Ok(TailResult::Value(Value::Nil))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builtins;
    use crate::context::EvalContext;
    use crate::env::Env;
    use crate::eval;
    use crate::sexp::Sexp;
    use crate::testing::{test_read_tokens, test_tokenize};

    fn make_ctx() -> EvalContext {
        let env = Gc::new(Env::new(None));
        builtins::setup_env(&env);
        EvalContext::new(env)
    }

    fn parse(s: &str) -> Sexp {
        // Shared minimal test reader (crate::testing) — this file carried a
        // verbatim copy of the eval tests' parser (plan R3 / audit I-4).
        let tokens = test_tokenize(s);
        let mut tokens = tokens.into_iter().peekable();
        let (sexp, _) = test_read_tokens(&mut tokens).unwrap();
        sexp
    }

    #[test]
    fn test_if_true() {
        let ctx = make_ctx();
        let expr = parse("(if true 1 2)");
        assert_eq!(eval::eval(&expr, &ctx).unwrap(), Value::Integer(1));
    }

    #[test]
    fn test_if_false() {
        let ctx = make_ctx();
        let expr = parse("(if false 1 2)");
        assert_eq!(eval::eval(&expr, &ctx).unwrap(), Value::Integer(2));
    }

    #[test]
    fn test_if_no_else() {
        let ctx = make_ctx();
        let expr = parse("(if false 1)");
        assert_eq!(eval::eval(&expr, &ctx).unwrap(), Value::Nil);
    }

    #[test]
    fn test_do_sequence() {
        let ctx = make_ctx();
        let expr = parse("(do 1 2 3)");
        assert_eq!(eval::eval(&expr, &ctx).unwrap(), Value::Integer(3));
    }

    #[test]
    fn test_and_empty() {
        let ctx = make_ctx();
        let expr = parse("(and)");
        assert_eq!(eval::eval(&expr, &ctx).unwrap(), Value::Boolean(true));
    }

    #[test]
    fn test_and_short_circuit() {
        let ctx = make_ctx();
        let expr = parse("(and true false true)");
        assert_eq!(eval::eval(&expr, &ctx).unwrap(), Value::Boolean(false));
    }

    #[test]
    fn test_or_empty() {
        let ctx = make_ctx();
        let expr = parse("(or)");
        assert_eq!(eval::eval(&expr, &ctx).unwrap(), Value::Nil);
    }

    #[test]
    fn test_or_short_circuit() {
        let ctx = make_ctx();
        let expr = parse("(or false 42)");
        assert_eq!(eval::eval(&expr, &ctx).unwrap(), Value::Integer(42));
    }

    #[test]
    fn test_cond() {
        let ctx = make_ctx();
        let expr = parse("(cond (false 1) (true 2) (else 3))");
        assert_eq!(eval::eval(&expr, &ctx).unwrap(), Value::Integer(2));
    }

    #[test]
    fn test_cond_else() {
        let ctx = make_ctx();
        let expr = parse("(cond (false 1) (else 2 3))");
        assert_eq!(eval::eval(&expr, &ctx).unwrap(), Value::Integer(3));
    }
}

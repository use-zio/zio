use crate::context::EvalEngine;
use crate::env::Env;
use crate::error::EvalError;
use crate::gc::Gc;
use crate::sexp::Sexp;
use crate::special::patterns;
use crate::special::{TailResult, eval_last_body, parse_bindings};
use crate::value::Value;

// ── let / let* ────────────────────────────────────────────────────

pub fn do_let(
    args: &[Sexp],
    env: &Gc<Env>,
    tail: bool,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    // Sequential, like every Clojure `let`: a binding's initializer sees
    // the bindings before it. Zio's own sources, embedders, and any
    // Clojure-style program write `(let [opts ... :x (get opts :k)])` and
    // depend on it; a parallel `let` is Scheme's, and `let*` exists here
    // as the explicit spelling of the same thing.
    do_let_inner(args, env, tail, engine)
}

pub fn do_let_star(
    args: &[Sexp],
    env: &Gc<Env>,
    tail: bool,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    do_let_inner(args, env, tail, engine)
}

fn do_let_inner(
    args: &[Sexp],
    env: &Gc<Env>,
    tail: bool,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    if args.is_empty() {
        return Err(EvalError::invalid_form("let requires bindings"));
    }
    // Destructuring patterns desugar to a symbol-only binding vector plus
    // manufactured extraction bindings (`%`-prefixed temps feeding `get`/
    // `slice`/`into`); the expanded form re-enters this same sequential
    // path, so `let` and `let*` share one semantics with the compiled and
    // meta faces. Symbol-only bindings (every existing source) never pay
    // for the check beyond the name-slot scan.
    if patterns::has_pattern_bindings(&args[0])? {
        let expanded = patterns::expand_let_form(&args[0], &args[1..])?;
        return engine.eval_expr(&expanded, env, tail);
    }
    let (names, inits) = parse_bindings(&args[0])?;
    let body_exprs = &args[1..];
    if body_exprs.is_empty() {
        return Err(EvalError::invalid_form("let requires a body"));
    }

    // Both spellings bind sequentially (see `do_let` above): each binding
    // sees the ones before it. `let*` is the explicit alias of the same
    // thing; a parallel `let` was never reachable here and is not a form.
    let inner_env = Gc::new(Env::new(Some(env.clone())));
    for (i, name) in names.into_iter().enumerate() {
        let val = engine.eval_expr(inits[i], &inner_env, false)?.into_value();
        inner_env.set(name, val);
    }
    eval_last_body(body_exprs, &inner_env, tail, engine)
}

// ── loop / recur ─────────────────────────────────────────────────

pub fn do_loop(
    args: &[Sexp],
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    if args.is_empty() {
        return Err(EvalError::invalid_form("loop requires bindings"));
    }

    let (names, inits) = parse_bindings(&args[0])?;
    let body_exprs = &args[1..];
    if body_exprs.is_empty() {
        return Err(EvalError::invalid_form("loop requires a body"));
    }

    let mut values: Vec<Value> = Vec::new();
    for init in &inits {
        values.push(engine.eval_expr(init, env, false)?.into_value());
    }

    let body: &Sexp = if body_exprs.len() == 1 {
        &body_exprs[0]
    } else {
        return Err(EvalError::invalid_form(
            "loop body must be a single expression (use do for multiple)",
        ));
    };

    let num_bindings = names.len();
    loop {
        let loop_env = Gc::new(Env::new(Some(env.clone())));
        for (i, name) in names.iter().enumerate() {
            loop_env.set(name.clone(), values[i].clone());
        }
        match engine.eval_expr(body, &loop_env, true)? {
            TailResult::Value(v) => return Ok(TailResult::Value(v)),
            TailResult::Recur(new_args) => {
                if new_args.len() != num_bindings {
                    return Err(EvalError::wrong_arg_count(num_bindings, new_args.len()));
                }
                values = new_args.into_iter().collect();
            }
            TailResult::TailCall(func, args) => {
                return Ok(TailResult::TailCall(func, args));
            }
        }
    }
}

pub fn do_recur(
    args: &[Sexp],
    env: &Gc<Env>,
    tail: bool,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    if !tail {
        return Err(EvalError::recur_not_tail());
    }
    let mut recur_args = Vec::new();
    for arg in args {
        match engine.eval_expr(arg, env, false)? {
            TailResult::Value(v) => recur_args.push(v),
            _ => return Err(EvalError::invalid_form("recur in recur args")),
        }
    }
    Ok(TailResult::Recur(recur_args))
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
    fn test_let() {
        let ctx = make_ctx();
        let expr = parse("(let [x 10 y 20] (+ x y))");
        assert_eq!(eval::eval(&expr, &ctx).unwrap(), Value::Integer(30));
    }

    #[test]
    fn test_let_star() {
        let ctx = make_ctx();
        let expr = parse("(let* [x 1 y (+ x 1)] y)");
        assert_eq!(eval::eval(&expr, &ctx).unwrap(), Value::Integer(2));
    }

    #[test]
    fn test_loop_recur() {
        let ctx = make_ctx();
        let expr = parse("(loop [i 0 acc 0] (if (< i 5) (recur (+ i 1) (+ acc i)) acc))");
        assert_eq!(eval::eval(&expr, &ctx).unwrap(), Value::Integer(10));
    }
}

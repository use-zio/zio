use crate::context::EvalEngine;
use crate::env::Env;
use crate::error::EvalError;
use crate::gc::Gc;
use crate::sexp::Sexp;
use crate::special::patterns;
use crate::special::{
    TailResult, binding_pairs, eval_last_body, parse_bindings, parse_loop_bindings,
};
use crate::value::Value;

// ── let / let* ────────────────────────────────────────────────────

pub fn do_let(
    args: &[Sexp],
    env: &Gc<Env>,
    tail: bool,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    // Parallel binding (ADR-051), the CL / Scheme / Clojure semantics the
    // language previously claimed in `let_lint`: every initializer is
    // evaluated in the OUTER environment and the bindings become visible
    // together, so an init that references an earlier sibling sees the
    // outer binding (or is unbound). Sequential dependency is `let*`'s
    // explicit contract.
    if args.is_empty() {
        return Err(EvalError::invalid_form("let requires bindings"));
    }
    let groups = binding_pairs(&args[0])?;
    let body_exprs = &args[1..];
    if body_exprs.is_empty() {
        return Err(EvalError::invalid_form("let requires a body"));
    }

    // Form errors before evaluation: every name slot must be a symbol or
    // a destructuring pattern, so `(let ((5 x)) x)` rejects the shape even
    // though the init itself would fail first under parallel binding.
    for (slot, _) in &groups {
        match slot {
            Sexp::Symbol(s, span) => {
                crate::hygiene::check_defsite_binder(s, *span)?;
            }
            slot @ (Sexp::Vector(..) | Sexp::Map(..)) => {
                if !patterns::is_pattern(slot) {
                    return Err(EvalError::invalid_form(format!(
                        "binding name must be a symbol, got {}",
                        slot.kind()
                    )));
                }
            }
            other => {
                return Err(EvalError::invalid_form(format!(
                    "binding name must be a symbol, got {}",
                    other.kind()
                )));
            }
        }
    }

    // Phase A: evaluate every initializer in the outer environment.
    let mut values: Vec<Value> = Vec::with_capacity(groups.len());
    for (_, init) in &groups {
        values.push(engine.eval_expr(init, env, false)?.into_value());
        // ADR-066: an initializer consumes a single value — seal.
        crate::mvalues::clear();
    }

    // Phase B: bind together. Symbol slots bind their value directly;
    // pattern slots go through a `%`-prefixed temp and the standard
    // extraction pairs, evaluated sequentially so nested patterns
    // cascade, while distinct groups stay independent.
    let inner_env = Gc::new(Env::new(Some(env.clone())));
    inner_env.mark_frame();
    let mut temps = patterns::Temps::new();
    for (i, (slot, _)) in groups.iter().enumerate() {
        match slot {
            Sexp::Symbol(s, _) => inner_env.set(s.clone(), values[i].clone()),
            pattern @ (Sexp::Vector(..) | Sexp::Map(..)) => {
                let temp = temps.fresh();
                inner_env.set(temp.clone(), values[i].clone());
                let mut pairs = patterns::Pairs::new();
                patterns::destructure(pattern, &temp, &mut pairs, &mut temps)?;
                for (name, expr) in pairs {
                    let v = engine.eval_expr(&expr, &inner_env, false)?.into_value();
                    // ADR-066: an initializer consumes a single value — seal.
                    crate::mvalues::clear();
                    inner_env.set(name, v);
                }
            }
            other => {
                return Err(EvalError::invalid_form(format!(
                    "binding name must be a symbol, got {}",
                    other.kind()
                )));
            }
        }
    }
    eval_last_body(body_exprs, &inner_env, tail, engine)
}

pub fn do_let_star(
    args: &[Sexp],
    env: &Gc<Env>,
    tail: bool,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    // Sequential binding (ADR-051): a binding's initializer sees the
    // bindings before it. Destructuring patterns desugar to a symbol-only
    // binding section plus manufactured extraction bindings
    // (`%`-prefixed temps feeding `get`/`slice`/`into`); the expanded form
    // re-enters this same sequential path as `let*`, so the compiled and
    // meta faces share one semantics. Symbol-only bindings never pay for
    // the check beyond the name-slot scan.
    if args.is_empty() {
        return Err(EvalError::invalid_form("let* requires bindings"));
    }
    if patterns::has_pattern_bindings(&args[0])? {
        let expanded = patterns::expand_let_form(&args[0], &args[1..], "let*")?;
        return engine.eval_expr(&expanded, env, tail);
    }
    let (names, inits) = parse_bindings(&args[0])?;

    // ADR-087 定义处卫生: a lane key is never a bindable name — refused
    // before any initializer runs, same contract as the VM's Declare
    // guard.
    for name in &names {
        crate::hygiene::check_defsite_binder(name, None)?;
    }
    let body_exprs = &args[1..];
    if body_exprs.is_empty() {
        return Err(EvalError::invalid_form("let* requires a body"));
    }

    // Bindings become visible one at a time: each initializer is
    // evaluated in the child environment after the previous ones landed.
    let inner_env = Gc::new(Env::new(Some(env.clone())));
    inner_env.mark_frame();
    for (i, name) in names.into_iter().enumerate() {
        let val = engine.eval_expr(inits[i], &inner_env, false)?.into_value();
        // ADR-066: an initializer consumes a single value — seal.
        crate::mvalues::clear();
        inner_env.set(name, val);
    }
    eval_last_body(body_exprs, &inner_env, tail, engine)
}

// ── loop / recur ─────────────────────────────────────────────────

pub fn do_loop(
    args: &[Sexp],
    env: &Gc<Env>,
    tail: bool,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    if args.is_empty() {
        return Err(EvalError::invalid_form("loop requires bindings"));
    }

    let (names, inits) = parse_loop_bindings(&args[0])?;
    let body_exprs = &args[1..];
    if body_exprs.is_empty() {
        return Err(EvalError::invalid_form("loop requires a body"));
    }

    // ADR-087 定义处卫生: a lane key is never a bindable name — refused
    // before any initializer runs, same contract as the VM's Declare
    // guard.
    for name in &names {
        crate::hygiene::check_defsite_binder(name, None)?;
    }

    let mut values: Vec<Value> = Vec::new();
    for init in &inits {
        values.push(engine.eval_expr(init, env, false)?.into_value());
        // ADR-066: an initializer consumes a single value — seal.
        crate::mvalues::clear();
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
        loop_env.mark_frame();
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
                // The body is always evaluated with tail=true (recur
                // legality), so a genuine tail call to an interpreted
                // function reaches this boundary regardless of the
                // loop's own position. In the loop's tail position the
                // call replaces the enclosing frame — forward it. In a
                // non-tail position (a `let` initializer, an argument)
                // forwarding would leak a TailCall into a consumer that
                // seals with into_value() and panic the host; finish the
                // call here and return its value as the loop's exit
                // value. The bootstrap compiler hit exactly that: its
                // zc-with-extent raises the unknown-option diagnostic
                // from tail position of the parse loop.
                if tail {
                    return Ok(TailResult::TailCall(func, args));
                }
                return crate::eval::finish_call(func, args, false, engine);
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
        let expr = parse("(let ((x 10) (y 20)) (+ x y))");
        assert_eq!(eval::eval(&expr, &ctx).unwrap(), Value::Integer(30));
    }

    #[test]
    fn test_let_star() {
        let ctx = make_ctx();
        let expr = parse("(let* ((x 1) (y (+ x 1))) y)");
        assert_eq!(eval::eval(&expr, &ctx).unwrap(), Value::Integer(2));
    }

    #[test]
    fn test_loop_recur() {
        let ctx = make_ctx();
        let expr = parse("(loop [i 0 acc 0] (if (< i 5) (recur (+ i 1) (+ acc i)) acc))");
        assert_eq!(eval::eval(&expr, &ctx).unwrap(), Value::Integer(10));
    }
}

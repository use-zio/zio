use im::Vector;

use crate::context::EvalEngine;
use crate::env::Env;
use crate::error::EvalError;
use crate::gc::Gc;
use crate::sexp::Sexp;
use crate::value::Value;

mod bindings;
mod condition;
mod control;
mod data;
mod letloop;
mod mvalues;
pub(crate) mod module_forms;
pub(crate) mod patterns;
pub(crate) mod zos_forms;
/// Result of evaluating an expression, possibly a recur or tail call.
/// Argument buffers are contiguous `Vec<Value>` (ADR-038): native calls
/// lend their arguments as `&[Value]`, which an `im::Vector` cannot.
#[derive(Debug, Clone)]
pub enum TailResult {
    /// Normal return value.
    Value(Value),
    /// Loop recur: re-bind loop args and continue.
    Recur(Vec<Value>),
    /// Tail call: trampoline back through eval loop.
    TailCall(Value, Vec<Value>),
}

impl TailResult {
    /// Unwrap into Value, panicking if Recur or TailCall.
    pub fn into_value(self) -> Value {
        match self {
            TailResult::Value(v) => v,
            other => panic!("cannot convert {other:?} to Value"),
        }
    }
}

/// Dispatch to the appropriate special form handler.
/// Returns `None` if `name` is not a special form.
pub fn eval_special_form(
    name: &str,
    args: &[Sexp],
    env: &Gc<Env>,
    tail: bool,
    engine: &dyn EvalEngine,
) -> Result<Option<TailResult>, EvalError> {
    let Some(handler) = special_form_handler(name) else {
        return Ok(None);
    };
    handler(args, env, tail, engine).map(Some)
}

/// The handler for `name`, if it names a special form.
///
/// The single source both [`eval_special_form`] and
/// [`is_special_form_name`] read, so the "is this a call we can skip
/// collecting argument forms for" predicate cannot drift from the
/// dispatcher that would have handled it.
type SpecialHandler = fn(&[Sexp], &Gc<Env>, bool, &dyn EvalEngine) -> Result<TailResult, EvalError>;

pub fn special_form_handler(name: &str) -> Option<SpecialHandler> {
    // Select before calling: one return slot, not one per handler in debug
    // builds. This dispatcher sits on every recursive AST evaluation path.
    Some(match name {
        "quote" => |args, _, _, _| data::do_quote(args),
        "quasiquote" => |args, env, _, engine| data::do_quasiquote(args, env, engine),
        "unquote" => unquote_outside_quasiquote,
        "unquote-splicing" => unquote_splicing_outside,
        "set!" => |args, env, _, engine| data::do_set(args, env, engine),
        "def" => |args, env, _, engine| bindings::do_def(args, env, engine),
        "defn" => |args, env, _, engine| bindings::do_defn(args, env, engine),
        "defun" => |args, env, _, engine| bindings::do_defun(args, env, engine),
        "flet" => |args, env, _, engine| bindings::do_flet(args, env, engine),
        "labels" => |args, env, _, engine| bindings::do_labels(args, env, engine),
        "defvar" => |args, env, _, engine| bindings::do_defvar(args, env, engine),
        "defparameter" => |args, env, _, engine| bindings::do_defparameter(args, env, engine),
        "defconstant" => |args, env, _, engine| bindings::do_defconstant(args, env, engine),
        "function" => |args, env, _, engine| bindings::do_function(args, env, engine),
        "if" => control::do_if,
        "do" => control::do_do,
        "fn" => |args, env, _, _| bindings::do_fn(args, env),
        // ADR-050 Multiple Values: the return-protocol forms. `values`
        // is the sole explicit multi-value producer and a reserved word.
        "values" => |args, env, _, engine| mvalues::do_values(args, env, engine),
        "multiple-value-bind" => |args, env, _, engine| {
            mvalues::do_multiple_value_bind(args, env, engine)
        },
        "multiple-value-list" => |args, env, _, engine| {
            mvalues::do_multiple_value_list(args, env, engine)
        },
        "nth-value" => |args, env, _, engine| mvalues::do_nth_value(args, env, engine),
        "multiple-value-call" => |args, env, _, engine| {
            mvalues::do_multiple_value_call(args, env, engine)
        },
        // ADR-044 L1 增补注: `lambda` is the permanent CL-style alias of
        // `fn` (same three-state param dispatch); the head position and
        // `(function (lambda …))` resolve through this arm.
        "lambda" => |args, env, _, _| bindings::do_fn(args, env),
        "let" => letloop::do_let,
        "let*" => letloop::do_let_star,
        "loop" => |args, env, _, engine| letloop::do_loop(args, env, engine),
        "recur" => letloop::do_recur,
        "defmacro" => |args, env, _, engine| bindings::do_defmacro(args, env, engine),
        "and" => control::do_and,
        "or" => control::do_or,
        "cond" => control::do_cond,
        "module" => |args, env, _, engine| module_forms::do_module(args, env, engine),
        "require" => |args, env, _, engine| module_forms::do_require(args, env, engine),
        "export" => |args, env, _, engine| module_forms::do_export(args, env, engine),
        "defclass" => |args, env, _, engine| zos_forms::do_defclass(args, env, engine),
        "defgeneric" => |args, env, _, engine| zos_forms::do_defgeneric(args, env, engine),
        "defmethod" => |args, env, _, engine| zos_forms::do_defmethod(args, env, engine),
        "call-next-method" => {
            |args, env, _, engine| zos_forms::do_call_next_method(args, env, engine)
        }
        "defpackage" => |args, env, _, engine| zos_forms::do_defpackage(args, env, engine),
        "try" => zos_forms::do_try,
        "with-handlers" => condition::do_with_handlers,
        "restart-case" => condition::do_restart_case,
        "invoke-restart" => condition::do_invoke_restart,
        "find-restart" => condition::do_find_restart,
        "unwind-protect" => condition::do_unwind_protect,
        "condition?" => condition::do_condition_q,
        "signal-condition!" => condition::do_signal_condition,
        "error!" => condition::do_error_bang,
        // call-cc / dynamic-wind are VM-only control forms (WP-06,
        // ADR-021): the AST evaluator is stage-0 mechanism and rejects
        // them with a typed error instead of a second semantic surface.
        "call-cc" => |_, _, _, _| {
            Err(EvalError::invalid_form(
                "call-cc requires the instruction VM (ADR-021); the AST evaluator is stage-0 mechanism only",
            ))
        },
        "dynamic-wind" => |_, _, _, _| {
            Err(EvalError::invalid_form(
                "dynamic-wind requires the instruction VM (ADR-021); the AST evaluator is stage-0 mechanism only",
            ))
        },
        // perform / handle are VM-only control forms (ADR-043 S1, same
        // rule as call-cc/dynamic-wind): delimited continuations are
        // frame-machine mechanism, not a second AST semantic surface.
        "perform" => |_, _, _, _| {
            Err(EvalError::invalid_form(
                "perform requires the instruction VM (ADR-043); the AST evaluator is stage-0 mechanism only",
            ))
        },
        "handle" => |_, _, _, _| {
            Err(EvalError::invalid_form(
                "handle requires the instruction VM (ADR-043); the AST evaluator is stage-0 mechanism only",
            ))
        },
        _ => return None,
    })
}

/// `unquote`/`unquote-splicing` are special in name but always an error
/// at dispatch time; kept as table entries so [`is_special_form_name`]
/// stays true for them.
fn unquote_outside_quasiquote(
    _: &[Sexp],
    _: &Gc<Env>,
    _: bool,
    _: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    Err(EvalError::invalid_form(
        "unquote (, / ,@) used outside quasiquote (`)",
    ))
}

fn unquote_splicing_outside(
    _: &[Sexp],
    _: &Gc<Env>,
    _: bool,
    _: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    Err(EvalError::invalid_form(
        "unquote-splicing (, / ,@) used outside quasiquote (`)",
    ))
}

/// Whether `name` dispatches to a special form — without evaluating or
/// collecting anything. The plain-call fast path in the evaluator reads
/// this before deciding it must materialize argument forms.
pub fn is_special_form_name(name: &str) -> bool {
    special_form_handler(name).is_some()
}
// ── Shared Helpers ─────────────────────────────────────────────────

/// Canonicalize a `let`/`loop` bindings section into (name-slot, init)
/// pairs. Two shapes are accepted (ADR-051):
/// - grouped (CL 主形): a paren list whose members are all paren pairs —
///   `(let ((x 1) (y 2)) …)`; each member must be a two-element list;
/// - flat: a vector or list of even length — `(let [x 1 y 2] …)` and
///   `(let (x 1 y 2) …)`.
///
/// A paren list whose first member is not a list stays flat, so vector
/// destructuring patterns in a list section (`(let ([a b] v))`) keep
/// their existing reading; a paren list whose first member is a list
/// commits to the grouped shape and every member is validated as a pair.
pub fn binding_pairs(binding_sexp: &Sexp) -> Result<Vec<(&Sexp, &Sexp)>, EvalError> {
    let items = match binding_sexp {
        Sexp::Vector(v, _) => v.iter().collect::<Vec<_>>(),
        Sexp::List(l, _) => l.iter().collect::<Vec<_>>(),
        other => {
            return Err(EvalError::invalid_form(format!(
                "bindings must be a vector or list, got {}",
                other.kind()
            )));
        }
    };
    let grouped = matches!(binding_sexp, Sexp::List(..))
        && matches!(items.first(), Some(Sexp::List(..)));
    let mut pairs = Vec::new();
    if grouped {
        for group in items {
            let members = match group {
                Sexp::List(l, _) => l.iter().collect::<Vec<_>>(),
                other => {
                    return Err(EvalError::invalid_form(format!(
                        "grouped binding pairs must be lists: ((name init) ...), got {}",
                        other.kind()
                    )));
                }
            };
            if members.len() != 2 {
                return Err(EvalError::invalid_form(
                    "grouped binding pair must be (name init)",
                ));
            }
            pairs.push((members[0], members[1]));
        }
    } else {
        if items.len() % 2 != 0 {
            return Err(EvalError::invalid_form(
                "bindings must have an even number of elements",
            ));
        }
        let mut iter = items.iter();
        while let (Some(name_sexp), Some(init)) = (iter.next(), iter.next()) {
            pairs.push((name_sexp, init));
        }
    }
    Ok(pairs)
}

/// Parse bindings into symbol-only (names, init-exprs). `loop` keeps the
/// strict symbol contract (recur cannot re-bind a pattern); `let`/`let*`
/// route pattern slots through [`crate::special::patterns`] first.
pub fn parse_bindings(binding_sexp: &Sexp) -> Result<(Vector<String>, Vec<&Sexp>), EvalError> {
    let pairs = binding_pairs(binding_sexp)?;
    let mut names = Vector::new();
    let mut inits = Vec::new();
    for (name_sexp, init) in pairs {
        let name = match name_sexp {
            Sexp::Symbol(s, _) => s.clone(),
            other => {
                return Err(EvalError::invalid_form(format!(
                    "binding name must be a symbol, got {}",
                    other.kind()
                )));
            }
        };
        names.push_back(name);
        inits.push(init);
    }
    Ok((names, inits))
}

/// Parse fn-style params: `[a b & rest]` or `[a b]`.
pub fn parse_params(param_sexp: &Sexp) -> Result<(Vector<String>, Option<String>), EvalError> {
    let items = match param_sexp {
        Sexp::Vector(v, _) => v.clone(),
        Sexp::List(l, _) => l.clone(),
        other => {
            return Err(EvalError::invalid_form(format!(
                "params must be a vector or list, got {}",
                other.kind()
            )));
        }
    };
    let mut names = Vector::new();
    let mut rest_param = None;
    let mut rest_seen = false;
    for item in items.iter() {
        match item {
            Sexp::Symbol(s, _) if s == "&" => {
                rest_seen = true;
            }
            Sexp::Symbol(s, _) if rest_seen => {
                rest_param = Some(s.clone());
            }
            Sexp::Symbol(s, _) => {
                names.push_back(s.clone());
            }
            other => {
                return Err(EvalError::invalid_form(format!(
                    "param name must be a symbol, got {}",
                    other.kind()
                )));
            }
        }
    }
    Ok((names, rest_param))
}

/// Evaluate a sequence of body expressions, returning the last value.
pub fn eval_last_body(
    exprs: &[Sexp],
    env: &Gc<Env>,
    tail: bool,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    let len = exprs.len();
    for (i, expr) in exprs.iter().enumerate() {
        let is_last = i == len - 1;
        let result = engine.eval_expr(expr, env, tail && is_last)?;
        if is_last {
            return Ok(result);
        }
        // ADR-066: intermediate body forms are consumed for effect —
        // their delivery must not leak into the body's exit (the VM's
        // zc-zsequence seals them the same way).
        crate::mvalues::clear();
    }
    // Empty body
    Ok(TailResult::Value(Value::Nil))
}

#[cfg(test)]
mod tests {
    use super::*;
    use im::vector;
    #[test]
    fn test_parse_bindings() {
        let sexp = Sexp::Vector(
            vector![
                Sexp::Symbol("x".into(), None),
                Sexp::Integer(1, None),
                Sexp::Symbol("y".into(), None),
                Sexp::Integer(2, None),
            ],
            None,
        );
        let (names, inits) = parse_bindings(&sexp).unwrap();
        assert_eq!(names, vector!["x".to_string(), "y".to_string()]);
        assert_eq!(inits.len(), 2);
    }

    #[test]
    fn test_parse_bindings_odd() {
        let sexp = Sexp::Vector(vector![Sexp::Symbol("x".into(), None)], None);
        assert!(parse_bindings(&sexp).is_err());
    }

    #[test]
    fn test_parse_params() {
        let sexp = Sexp::Vector(
            vector![
                Sexp::Symbol("a".into(), None),
                Sexp::Symbol("b".into(), None),
            ],
            None,
        );
        let (names, rest) = parse_params(&sexp).unwrap();
        assert_eq!(names, vector!["a".to_string(), "b".to_string()]);
        assert!(rest.is_none());
    }

    #[test]
    fn test_parse_params_variadic() {
        let sexp = Sexp::Vector(
            vector![
                Sexp::Symbol("a".into(), None),
                Sexp::Symbol("&".into(), None),
                Sexp::Symbol("rest".into(), None),
            ],
            None,
        );
        let (names, rest) = parse_params(&sexp).unwrap();
        assert_eq!(names, vector!["a".to_string()]);
        assert_eq!(rest, Some("rest".to_string()));
    }

    #[test]
    fn test_eval_last_body() {
        use crate::context::EvalContext;
        use crate::env::Env;

        let env = Gc::new(Env::new(None));
        let ctx = EvalContext::new(env.clone());
        let body = [Sexp::Integer(1, None), Sexp::Integer(2, None)];
        let result = eval_last_body(&body, &env, false, &ctx)
            .unwrap()
            .into_value();
        assert_eq!(result, Value::Integer(2));
    }
}

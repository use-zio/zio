use im::Vector;

use crate::context::EvalEngine;
use crate::env::Env;
use crate::error::EvalError;
use crate::gc::Gc;
use crate::sexp::Sexp;
use crate::value::Value;

mod bindings;
pub(crate) mod condition;
mod control;
mod data;
pub(crate) mod doc_forms;
pub(crate) mod layer_forms;
mod letloop;
pub(crate) mod module_forms;
mod mvalues;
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
    doc: &FormDoc,
    env: &Gc<Env>,
    tail: bool,
    engine: &dyn EvalEngine,
) -> Result<Option<TailResult>, EvalError> {
    let Some(handler) = special_form_handler(name) else {
        return Ok(None);
    };
    handler(args, doc, env, tail, engine).map(Some)
}

/// The handler for `name`, if it names a special form.
///
/// The single source both [`eval_special_form`] and
/// [`is_special_form_name`] read, so the "is this a call we can skip
/// collecting argument forms for" predicate cannot drift from the
/// dispatcher that would have handled it.
type SpecialHandler =
    fn(&[Sexp], &FormDoc, &Gc<Env>, bool, &dyn EvalEngine) -> Result<TailResult, EvalError>;

/// The documentation block attached to the form being evaluated
/// (ADR-080). `None` when the form carries no adjacent `;;` block — the
/// common case, and the reason the parameter is a reference to an
/// `Option` rather than a `Doc`.
pub type FormDoc = Option<crate::doc::Doc>;

pub fn special_form_handler(name: &str) -> Option<SpecialHandler> {
    // Select before calling: one return slot, not one per handler in debug
    // builds. This dispatcher sits on every recursive AST evaluation path.
    Some(match name {
        "quote" => |args, _doc, env, _, _| data::do_quote(args, env),
        "quasiquote" => |args, _doc, env, _, engine| data::do_quasiquote(args, env, engine),
        "unquote" => {
            |args, _doc, env, tail, engine| unquote_outside_quasiquote(args, env, tail, engine)
        }
        "unquote-splicing" => {
            |args, _doc, env, tail, engine| unquote_splicing_outside(args, env, tail, engine)
        }
        "set!" => |args, _doc, env, _, engine| data::do_set(args, env, engine),
        "def" => |args, doc, env, _, engine| bindings::do_def(args, doc, env, engine),
        "defun" => |args, doc, env, _, engine| bindings::do_defun(args, doc, env, engine),
        "flet" => |args, _doc, env, _, engine| bindings::do_flet(args, env, engine),
        "labels" => |args, _doc, env, _, engine| bindings::do_labels(args, env, engine),
        "defvar" => |args, doc, env, _, engine| bindings::do_defvar(args, doc, env, engine),
        "defparameter" => {
            |args, doc, env, _, engine| bindings::do_defparameter(args, doc, env, engine)
        }
        "defconstant" => {
            |args, doc, env, _, engine| bindings::do_defconstant(args, doc, env, engine)
        }
        "function" => |args, _doc, env, _, engine| bindings::do_function(args, env, engine),
        // ADR-080: the documentation accessor and its setter. Both are
        // queries — reading a doc never runs the target.
        "documentation" => {
            |args, _doc, env, _, engine| doc_forms::do_documentation(args, _doc, env, engine)
        }
        "set-documentation" => {
            |args, _doc, env, _, engine| doc_forms::do_set_documentation(args, _doc, env, engine)
        }
        "if" => |args, _doc, env, tail, engine| control::do_if(args, env, tail, engine),
        "do" => |args, _doc, env, tail, engine| control::do_do(args, env, tail, engine),
        "fn" => |args, _doc, env, _, _| bindings::do_fn(args, env),
        // ADR-050 Multiple Values: the return-protocol forms. `values`
        // is the sole explicit multi-value producer and a reserved word.
        "values" => |args, _doc, env, _, engine| mvalues::do_values(args, env, engine),
        "multiple-value-bind" => {
            |args, _doc, env, _, engine| mvalues::do_multiple_value_bind(args, env, engine)
        }
        "multiple-value-list" => {
            |args, _doc, env, _, engine| mvalues::do_multiple_value_list(args, env, engine)
        }
        "nth-value" => |args, _doc, env, _, engine| mvalues::do_nth_value(args, env, engine),
        "multiple-value-call" => {
            |args, _doc, env, _, engine| mvalues::do_multiple_value_call(args, env, engine)
        }
        "let" => |args, _doc, env, tail, engine| letloop::do_let(args, env, tail, engine),
        "let*" => |args, _doc, env, tail, engine| letloop::do_let_star(args, env, tail, engine),
        "loop" => |args, _doc, env, tail, engine| letloop::do_loop(args, env, tail, engine),
        "recur" => |args, _doc, env, tail, engine| letloop::do_recur(args, env, tail, engine),
        "defmacro" => |args, doc, env, _, engine| bindings::do_defmacro(args, doc, env, engine),
        // ADR-061: the hygienic pattern-macro form. A special form like
        // defmacro (reserved head — a macro cannot shadow it), storing a
        // rules body that expansion routes to the hygiene layer.
        "defsyntax" => |args, _doc, env, _, engine| bindings::do_defsyntax(args, env, engine),
        "and" => |args, _doc, env, tail, engine| control::do_and(args, env, tail, engine),
        "or" => |args, _doc, env, tail, engine| control::do_or(args, env, tail, engine),
        "cond" => |args, _doc, env, tail, engine| control::do_cond(args, env, tail, engine),
        "module" => |args, doc, env, _, engine| module_forms::do_module(args, doc, env, engine),
        "require" => |args, _doc, env, _, engine| module_forms::do_require(args, env, engine),
        "export" => |args, _doc, env, _, engine| module_forms::do_export(args, env, engine),
        "reexport" => |args, _doc, env, _, engine| module_forms::do_reexport(args, env, engine),
        "defclass" => |args, doc, env, _, engine| zos_forms::do_defclass(args, doc, env, engine),
        // ADR-068: the transactional redefinition — the diff against the
        // committed revision decides whether the transaction may commit.
        "update-class" => {
            |args, doc, env, _, engine| zos_forms::do_update_class(args, doc, env, engine)
        }
        "defgeneric" => {
            |args, doc, env, _, engine| zos_forms::do_defgeneric(args, doc, env, engine)
        }
        "defmethod" => |args, doc, env, _, engine| zos_forms::do_defmethod(args, doc, env, engine),
        // ADR-089 决定 2（轨道 B）：the dynamic Layer surface.
        "deflayer" => |args, doc, env, _, engine| layer_forms::do_deflayer(args, doc, env, engine),
        "with-layers" => {
            |args, doc, env, tail, engine| layer_forms::do_with_layers(args, doc, env, tail, engine)
        }
        "without-layers" => |args, doc, env, tail, engine| {
            layer_forms::do_without_layers(args, doc, env, tail, engine)
        },
        "call-next-method" => {
            |args, _doc, env, _, engine| zos_forms::do_call_next_method(args, env, engine)
        }
        "defpackage" => |args, _doc, env, _, engine| zos_forms::do_defpackage(args, env, engine),
        "try" => |args, _doc, env, tail, engine| zos_forms::do_try(args, env, tail, engine),
        "with-handlers" => {
            |args, _doc, env, tail, engine| condition::do_with_handlers(args, env, tail, engine)
        }
        "restart-case" => {
            |args, _doc, env, tail, engine| condition::do_restart_case(args, env, tail, engine)
        }
        "invoke-restart" => {
            |args, _doc, env, tail, engine| condition::do_invoke_restart(args, env, tail, engine)
        }
        "find-restart" => {
            |args, _doc, env, tail, engine| condition::do_find_restart(args, env, tail, engine)
        }
        "unwind-protect" => {
            |args, _doc, env, tail, engine| condition::do_unwind_protect(args, env, tail, engine)
        }
        "condition?" => {
            |args, _doc, env, tail, engine| condition::do_condition_q(args, env, tail, engine)
        }
        "signal-condition!" => {
            |args, _doc, env, tail, engine| condition::do_signal_condition(args, env, tail, engine)
        }
        "error!" => {
            |args, _doc, env, tail, engine| condition::do_error_bang(args, env, tail, engine)
        }
        // call-cc / dynamic-wind are VM-only control forms (WP-06,
        // ADR-021): the AST evaluator is stage-0 mechanism and rejects
        // them with a typed error instead of a second semantic surface.
        "call-cc" => |_, _doc, _, _, _| {
            Err(EvalError::invalid_form(
                "call-cc requires the instruction VM (ADR-021); the AST evaluator is stage-0 mechanism only",
            ))
        },
        "dynamic-wind" => |_, _doc, _, _, _| {
            Err(EvalError::invalid_form(
                "dynamic-wind requires the instruction VM (ADR-021); the AST evaluator is stage-0 mechanism only",
            ))
        },
        // ADR-088 §5.1: `%with-extent` is the VM's extent primitive (the
        // compiler lowers it to [:with-extent …] + [:end-dynamic-wind]);
        // the AST evaluator rejects it under the same rule as
        // call-cc/dynamic-wind instead of faking a second surface.
        "%with-extent" => |_, _doc, _, _, _| {
            Err(EvalError::invalid_form(
                "%with-extent requires the instruction VM (ADR-088 §5.1); the AST evaluator is stage-0 mechanism only",
            ))
        },
        // perform / handle are VM-only control forms (ADR-043 S1, same
        // rule as call-cc/dynamic-wind): delimited continuations are
        // frame-machine mechanism, not a second AST semantic surface.
        "perform" => |_, _doc, _, _, _| {
            Err(EvalError::invalid_form(
                "perform requires the instruction VM (ADR-043); the AST evaluator is stage-0 mechanism only",
            ))
        },
        "handle" => |_, _doc, _, _, _| {
            Err(EvalError::invalid_form(
                "handle requires the instruction VM (ADR-043); the AST evaluator is stage-0 mechanism only",
            ))
        },
        "handler" => |_, _doc, _, _, _| {
            Err(EvalError::invalid_form(
                "handler requires the instruction VM (ADR-088); the AST evaluator is stage-0 mechanism only",
            ))
        },
        // ADR-089 §2.3: the Assembly surface is a compile-face unit —
        // the syntax lane only exists while the body compiles, so the
        // AST evaluator refuses both heads under the stage-0 rule.
        "defassembly" => |_, _doc, _, _, _| {
            Err(EvalError::invalid_form(
                "defassembly requires the instruction VM (ADR-089 §2.3); the AST evaluator is stage-0 mechanism only",
            ))
        },
        "zio--assembly-frame" => |_, _doc, _, _, _| {
            Err(EvalError::invalid_form(
                "with-assembly requires the instruction VM (ADR-089 §2.3); the AST evaluator is stage-0 mechanism only",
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

/// Canonicalize a paired binding section into (name-slot, init) pairs —
/// `((name init) …)`, the only section shape `let`/`let*` read
/// (ADR-096 决定 5). Every member must be a two-element list; the flat
/// vector/list sections are retired.
pub fn binding_pairs(binding_sexp: &Sexp) -> Result<Vec<(&Sexp, &Sexp)>, EvalError> {
    let items = match binding_sexp {
        Sexp::List(l, _) => l.iter().collect::<Vec<_>>(),
        // `()` reads as Nil, and so does a macro-built empty section.
        Sexp::Nil => Vec::new(),
        other => {
            return Err(EvalError::invalid_form(format!(
                "bindings must be a list of (name init) pairs, got {}",
                other.kind()
            )));
        }
    };
    let mut pairs = Vec::new();
    for group in items {
        let members = match group {
            Sexp::List(l, _) => l.iter().collect::<Vec<_>>(),
            other => {
                return Err(EvalError::invalid_form(format!(
                    "binding pairs must be lists: ((name init) ...), got {}",
                    other.kind()
                )));
            }
        };
        if members.len() != 2 {
            return Err(EvalError::invalid_form("binding pair must be (name init)"));
        }
        pairs.push((members[0], members[1]));
    }
    Ok(pairs)
}

/// `loop`'s own binding section: the established flat vector/list shape
/// (`[i 0 acc 0]`) and the paired shape are both accepted — loop is not
/// part of the S1–S6 surface switch, so its section shape is unchanged.
pub fn loop_binding_pairs(binding_sexp: &Sexp) -> Result<Vec<(&Sexp, &Sexp)>, EvalError> {
    let items = match binding_sexp {
        Sexp::Vector(v, _) => v.iter().collect::<Vec<_>>(),
        Sexp::List(l, _) => l.iter().collect::<Vec<_>>(),
        // `()` reads as Nil, and so does a macro-built empty section.
        Sexp::Nil => Vec::new(),
        other => {
            return Err(EvalError::invalid_form(format!(
                "bindings must be a vector or list, got {}",
                other.kind()
            )));
        }
    };
    let grouped =
        matches!(binding_sexp, Sexp::List(..)) && matches!(items.first(), Some(Sexp::List(..)));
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

fn symbol_pairs<'a>(
    pairs: Vec<(&'a Sexp, &'a Sexp)>,
) -> Result<(Vector<String>, Vec<&'a Sexp>), EvalError> {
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

/// Parse a `let`/`let*` binding section into symbol-only (names,
/// init-exprs); pattern slots route through
/// [`crate::special::patterns`] before this strict pass.
pub fn parse_bindings(binding_sexp: &Sexp) -> Result<(Vector<String>, Vec<&Sexp>), EvalError> {
    symbol_pairs(binding_pairs(binding_sexp)?)
}

/// Parse `loop`'s binding section, keeping its established flat shape.
pub fn parse_loop_bindings(binding_sexp: &Sexp) -> Result<(Vector<String>, Vec<&Sexp>), EvalError> {
    symbol_pairs(loop_binding_pairs(binding_sexp)?)
}

/// Parse the strict symbol-only parameter list of the macro family
/// (`defmacro`, `restart-case`): `[a b & rest]` or `(a b)`. The function
/// family reads [`crate::special::patterns::parse_param_table`] instead.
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

/// Reserve same-scope definitions before entering a lexical body. The
/// compiler does the same pass so a local forward reference sees the pending
/// binding, not an outer value or a missing-symbol result.
pub(crate) fn reserve_local_definitions(exprs: &[Sexp], env: &Gc<Env>) {
    if !env.is_frame() {
        return;
    }

    fn reserve_quasi(form: &Sexp, depth: u32, env: &Gc<Env>) {
        if let Sexp::List(items, _) = form
            && items.len() == 2
            && let Sexp::Symbol(op, _) = &items[0]
        {
            match (op.as_str(), depth) {
                ("quasiquote", _) => return reserve_quasi(&items[1], depth + 1, env),
                ("unquote" | "unquote-splicing", 1) => return reserve(&items[1], env),
                ("unquote" | "unquote-splicing", _) => {
                    return reserve_quasi(&items[1], depth - 1, env);
                }
                _ => {}
            }
        }
        match form {
            Sexp::List(items, _) | Sexp::Vector(items, _) => {
                for child in items {
                    reserve_quasi(child, depth, env);
                }
            }
            Sexp::Map(items, _) => {
                for (key, value) in items {
                    reserve_quasi(key, depth, env);
                    reserve_quasi(value, depth, env);
                }
            }
            _ => {}
        }
    }

    fn reserve(form: &Sexp, env: &Gc<Env>) {
        match form {
            Sexp::List(items, _) if !items.is_empty() => {
                let head = match &items[0] {
                    Sexp::Symbol(name, _) => name.as_str(),
                    _ => return,
                };
                match head {
                    "def" => {
                        if let Some(Sexp::Symbol(name, span)) = items.get(1) {
                            env.reserve_definition(name.clone(), *span);
                        }
                        if items.len() > 2 {
                            reserve(&items[2], env);
                        }
                    }
                    "defun" => {
                        if let Some(Sexp::Symbol(name, span)) = items.get(1) {
                            // Frame envs only (see above) — no module
                            // scope, so the R-MOD-13 gate cannot fire.
                            let _ = env.reserve_fn_definition(name.clone(), *span);
                        }
                    }
                    "quasiquote" => {
                        if let Some(template) = items.get(1) {
                            reserve_quasi(template, 1, env);
                        }
                    }
                    "fn" | "let" | "let*" | "loop" | "module" | "defmacro" | "defsyntax"
                    | "defmethod" | "quote" | "catch" => {}
                    "restart-case" => {
                        if items.len() > 1 {
                            reserve(&items[1], env);
                        }
                    }
                    _ => {
                        for child in items.iter().skip(1) {
                            reserve(child, env);
                        }
                    }
                }
            }
            Sexp::List(items, _) | Sexp::Vector(items, _) => {
                for child in items {
                    reserve(child, env);
                }
            }
            Sexp::Map(items, _) => {
                for (key, value) in items {
                    reserve(key, env);
                    reserve(value, env);
                }
            }
            _ => {}
        }
    }

    for expr in exprs {
        reserve(expr, env);
    }
}

/// Evaluate a sequence of body expressions, returning the last value.
pub fn eval_last_body(
    exprs: &[Sexp],
    env: &Gc<Env>,
    tail: bool,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    reserve_local_definitions(exprs, env);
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
        let sexp = Sexp::List(
            vector![
                Sexp::List(
                    vector![Sexp::Symbol("x".into(), None), Sexp::Integer(1, None)],
                    None,
                ),
                Sexp::List(
                    vector![Sexp::Symbol("y".into(), None), Sexp::Integer(2, None)],
                    None,
                ),
            ],
            None,
        );
        let (names, inits) = parse_bindings(&sexp).unwrap();
        assert_eq!(names, vector!["x".to_string(), "y".to_string()]);
        assert_eq!(inits.len(), 2);
    }

    #[test]
    fn test_parse_bindings_flat_rejected() {
        let sexp = Sexp::Vector(
            vector![Sexp::Symbol("x".into(), None), Sexp::Integer(1, None)],
            None,
        );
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

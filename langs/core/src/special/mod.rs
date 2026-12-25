use im::Vector;

use crate::context::EvalEngine;
use crate::env::Env;
use crate::error::EvalError;
use crate::gc::Gc;
use crate::sexp::Sexp;
use crate::value::Value;

pub mod bindings;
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
/// Internal compiler/prelude primitive dispatcher (not part of the public
/// `special_form_handler` surface). Prelude macros expand into these `%`-prefixed
/// primitives so AST, VM, and meta faces share one runtime mechanism while keeping
/// the user-facing special-form registry minimal.
pub fn internal_primitive_handler(name: &str) -> Option<SpecialHandler> {
    Some(match name {
        "%try" => |args, _doc, env, tail, engine| zos_forms::do_try(args, env, tail, engine),
        "%with-handlers" => {
            |args, _doc, env, tail, engine| condition::do_with_handlers(args, env, tail, engine)
        }
        "%restart-case" => {
            |args, _doc, env, tail, engine| condition::do_restart_case(args, env, tail, engine)
        }
        "%unwind-protect" => {
            |args, _doc, env, tail, engine| condition::do_unwind_protect(args, env, tail, engine)
        }
        "%defvar" => |args, doc, env, _, engine| bindings::do_defvar(args, doc, env, engine),
        "%defconstant" => {
            |args, doc, env, _, engine| bindings::do_defconstant(args, doc, env, engine)
        }
        // R-NOTA-16/17 public ZOS constructors. They are dispatched as
        // internal primitives on the AST face (not as plain natives) so
        // the CALLER's lexical environment reaches the class definition:
        // a slot `:type` predicate may capture a `let`/`flet` local, and
        // the definition site is where that capture is resolved (ADR-093
        // L1). A native builtin only ever sees the engine root env, so
        // the AST face would lose those captures.
        "make-class" => |args, _doc, env, _, engine| zos_forms::do_make_class(args, env, engine),
        "update-class!" => {
            |args, _doc, env, _, engine| zos_forms::do_update_class_bang(args, env, engine)
        }
        "%define-layer" => {
            |args, doc, env, _, engine| layer_forms::do_deflayer(args, doc, env, engine)
        }
        "%with-layer-frame" => {
            |args, doc, env, tail, engine| layer_forms::do_with_layers(args, doc, env, tail, engine)
        }
        "%without-layer-frame" => |args, doc, env, tail, engine| {
            layer_forms::do_without_layers(args, doc, env, tail, engine)
        },
        "%define-assembly" => |_, _doc, _, _, _| {
            Err(EvalError::invalid_form(
                "defassembly requires the instruction VM (ADR-089 §2.3); the AST evaluator is stage-0 mechanism only",
            ))
        },
        "zio--assembly-frame" | "%with-assembly-frame" => |_, _doc, _, _, _| {
            Err(EvalError::invalid_form(
                "with-assembly requires the instruction VM (ADR-089 §2.3); the AST evaluator is stage-0 mechanism only",
            ))
        },
        _ => return None,
    })
}

pub fn eval_special_form(
    name: &str,
    args: &[Sexp],
    doc: &FormDoc,
    env: &Gc<Env>,
    tail: bool,
    engine: &dyn EvalEngine,
) -> Result<Option<TailResult>, EvalError> {
    if name == "reexport" {
        return Err(EvalError::invalid_form(
            "reexport declarations belong in the module header, not in the module body (ADR-098)",
        ));
    }
    let Some(handler) = special_form_handler(name).or_else(|| internal_primitive_handler(name))
    else {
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
        "set!" => |args, _doc, env, _, engine| data::do_set(args, env, engine),
        "def" => |args, doc, env, _, engine| bindings::do_def(args, doc, env, engine),
        "flet" => |args, _doc, env, _, engine| bindings::do_flet(args, env, engine),
        "labels" => |args, _doc, env, _, engine| bindings::do_labels(args, env, engine),
        "function" => |args, _doc, env, _, engine| bindings::do_function(args, env, engine),
        // ADR-080: the documentation accessor and its setter. Both are
        // queries — reading a doc never runs the target.
        "if" => |args, _doc, env, tail, engine| control::do_if(args, env, tail, engine),
        "do" => |args, _doc, env, tail, engine| control::do_do(args, env, tail, engine),
        "fn" => |args, _doc, env, _, _| bindings::do_fn(args, env),
        // ADR-050 Multiple Values: the return-protocol forms. `values`
        // is the sole explicit multi-value producer and a reserved word.
        "let" => |args, _doc, env, tail, engine| letloop::do_let(args, env, tail, engine),
        "loop" => |args, _doc, env, tail, engine| letloop::do_loop(args, env, tail, engine),
        "recur" => |args, _doc, env, tail, engine| letloop::do_recur(args, env, tail, engine),
        "defmacro" => |args, doc, env, _, engine| bindings::do_defmacro(args, doc, env, engine),
        // ADR-061: the hygienic pattern-macro form. A special form like
        // defmacro (reserved head — a macro cannot shadow it), storing a
        // rules body that expansion routes to the hygiene layer.
        "defsyntax" => |args, _doc, env, _, engine| bindings::do_defsyntax(args, env, engine),
        "module" => |args, doc, env, _, engine| module_forms::do_module(args, doc, env, engine),
        "require" => |args, _doc, env, _, engine| module_forms::do_require(args, env, engine),
        "export" => |args, _doc, env, _, engine| module_forms::do_export(args, env, engine),
        // ADR-068: the transactional redefinition — the diff against the
        // committed revision decides whether the transaction may commit.
        // ADR-089 决定 2（轨道 B）：the dynamic Layer surface.
        // call-cc / dynamic-wind are VM-only control forms (WP-06,
        // ADR-021): the AST evaluator is stage-0 mechanism and rejects
        // them with a typed error instead of a second semantic surface.
        // ADR-088 §5.1: `%with-extent` is the VM's extent primitive (the
        // compiler lowers it to [:with-extent …] + [:end-dynamic-wind]);
        // the AST evaluator rejects it under the same rule as
        // call-cc/dynamic-wind instead of faking a second surface.
        // handler is the VM-only delimited effect value form (ADR-007);
        // `handle` is now a standard prelude macro expanding to `%handle`
        // (ADR-002 D5, locking special_form_handler at 18 core heads).
        "handler" => |_, _doc, _, _, _| {
            Err(EvalError::invalid_form(
                "handler requires the instruction VM (ADR-088); the AST evaluator is stage-0 mechanism only",
            ))
        },
        // ADR-089 §2.3: the Assembly surface is a compile-face unit —
        // the syntax lane only exists while the body compiles, so the
        // AST evaluator refuses both heads under the stage-0 rule.
        _ => return None,
    })
}

/// Whether `name` dispatches to a special form — without evaluating or
/// collecting anything. The plain-call fast path in the evaluator reads
/// this before deciding it must materialize argument forms.
pub fn is_special_form_name(name: &str) -> bool {
    special_form_handler(name).is_some()
}
// ── Shared Helpers ─────────────────────────────────────────────────

/// Canonicalize a paired binding section into (name-slot, init) pairs —
/// `((name init) …)`, the only section shape `let`/`let*`/`loop` read
/// (ADR-002). Every member must be a two-element list; the flat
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

/// `loop` shares the paired section syntax with `let` and `let*`.
pub fn loop_binding_pairs(binding_sexp: &Sexp) -> Result<Vec<(&Sexp, &Sexp)>, EvalError> {
    binding_pairs(binding_sexp)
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

/// Parse the symbol-only entry bindings of `loop`.
pub fn parse_loop_bindings(binding_sexp: &Sexp) -> Result<(Vector<String>, Vec<&Sexp>), EvalError> {
    symbol_pairs(loop_binding_pairs(binding_sexp)?)
}

/// Parse the canonical parameter list of `defmacro` (ADR-002 / R-EVAL-06):
/// parenthesized list only (`(a b &rest body)`), rejecting `[...]` vectors
/// and bare `&`.
pub fn parse_macro_params(
    param_sexp: &Sexp,
) -> Result<(Vector<String>, Option<String>), EvalError> {
    let items = match param_sexp {
        Sexp::List(l, _) => l.clone(),
        Sexp::Nil => Vector::new(),
        other => {
            return Err(EvalError::invalid_form(format!(
                "defmacro params must be a parenthesized list (...), got {}",
                other.kind()
            )));
        }
    };
    let mut names = Vector::new();
    let mut rest_param = None;
    let mut i = 0;
    while i < items.len() {
        match &items[i] {
            Sexp::Symbol(s, _) if s == "&" => {
                return Err(EvalError::invalid_form("defmacro uses &rest, not bare &"));
            }
            Sexp::Symbol(s, _) if s == "&rest" => {
                if i + 2 != items.len() {
                    return Err(EvalError::invalid_form(
                        "defmacro &rest parameter must be followed by a single final symbol",
                    ));
                }
                match &items[i + 1] {
                    Sexp::Symbol(r, _) => {
                        rest_param = Some(r.clone());
                        break;
                    }
                    other => {
                        return Err(EvalError::invalid_form(format!(
                            "defmacro &rest param name must be a symbol, got {}",
                            other.kind()
                        )));
                    }
                }
            }
            Sexp::Symbol(s, _) => {
                names.push_back(s.clone());
                i += 1;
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

/// Source parameter tables use lists. An empty list can arrive as Nil
/// after a macro or bytecode metadata round-trip.
pub(crate) fn parameter_table(form: &Sexp) -> Result<Vector<Sexp>, EvalError> {
    match form {
        Sexp::List(items, _) => Ok(items.clone()),
        Sexp::Nil => Ok(Vector::new()),
        other => Err(EvalError::invalid_form(format!(
            "a parameter table must be a parenthesized list (...), got {}",
            other.kind()
        ))),
    }
}

/// Parse the strict symbol-only parameter list of `restart-case`.
pub fn parse_params(param_sexp: &Sexp) -> Result<(Vector<String>, Option<String>), EvalError> {
    let items = parameter_table(param_sexp)?;
    let mut names = Vector::new();
    for item in &items {
        match item {
            Sexp::Symbol(s, _) if s.starts_with('&') => {
                return Err(EvalError::invalid_form(
                    "restart parameters must be plain names (fixed arity contract)",
                ));
            }
            Sexp::Symbol(s, _) => names.push_back(s.clone()),
            other => {
                return Err(EvalError::invalid_form(format!(
                    "param name must be a symbol, got {}",
                    other.kind()
                )));
            }
        }
    }
    Ok((names, None))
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
            Sexp::List(items, _) | Sexp::Vector(items, _) | Sexp::Set(items, _) => {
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
                        match items.get(1) {
                            Some(Sexp::Symbol(name, span)) => {
                                env.reserve_definition(name.clone(), *span);
                            }
                            Some(Sexp::List(fn_items, _))
                                if fn_items.len() == 2
                                    && matches!(&fn_items[0], Sexp::Symbol(op, _) if op == "function") =>
                            {
                                if let Sexp::Symbol(name, span) = &fn_items[1] {
                                    let _ = env.reserve_fn_definition(name.clone(), *span);
                                }
                            }
                            _ => {}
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
            Sexp::List(items, _) | Sexp::Vector(items, _) | Sexp::Set(items, _) => {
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
        let sexp = Sexp::List(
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
    fn test_restart_params_reject_variadic() {
        let sexp = Sexp::List(
            vector![
                Sexp::Symbol("a".into(), None),
                Sexp::Symbol("&".into(), None),
                Sexp::Symbol("rest".into(), None),
            ],
            None,
        );
        assert!(parse_params(&sexp).is_err());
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

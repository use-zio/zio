use crate::context::EvalEngine;
use crate::env::Env;
use crate::error::EvalError;
use crate::gc::Gc;
use crate::sexp::Sexp;
use crate::special::patterns::{
    compose_body, dispatcher_function, expand_fn_params, is_clause_list,
};
use crate::special::{FormDoc, TailResult, parse_params};
use crate::value::{Function, Macro, Value};

// ── def ────────────────────────────────────────────────────────────

pub fn do_def(
    args: &[Sexp],
    doc: &FormDoc,
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let (name, definition_site) = match &args[0] {
        Sexp::Symbol(s, span) => (s.clone(), *span),
        other => {
            return Err(EvalError::invalid_form(format!(
                "def requires a symbol, got {}",
                other.kind()
            )));
        }
    };
    env.begin_definition(name.clone(), definition_site)?;
    let val = engine.eval_expr(&args[1], env, false)?.into_value();
    // ADR-066: the def value position consumes a single value — seal.
    crate::mvalues::clear();
    env.set(name.clone(), val.clone());
    // ADR-080: a binding's doc rides the binding unit — a redefinition
    // replaces it.
    env.set_doc(&name, doc.clone());
    Ok(TailResult::Value(val))
}

// ── defn ──────────────────────────────────────────────────────────

pub fn do_defn(
    args: &[Sexp],
    doc: &FormDoc,
    env: &Gc<Env>,
    _engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    let name = match &args.first() {
        Some(Sexp::Symbol(s, _)) => s.clone(),
        Some(other) => {
            return Err(EvalError::invalid_form(format!(
                "defn requires a symbol, got {}",
                other.kind()
            )));
        }
        None => return Err(EvalError::wrong_arg_count_min(3, args.len())),
    };
    // ADR-087 定义处卫生: a lane key is never a bindable name — refused
    // before any install, same contract as the VM's DefineFn guard.
    crate::hygiene::check_defsite_binder(&name, None)?;
    // R-MOD-13 遮蔽登记: the unified user-definition gate — a module
    // top-level defn over an unshadowed import is refused before the
    // install (both the dispatcher and single-arity branches share it).
    env.check_definition_shadow(&name)?;
    if args.len() >= 2 && is_clause_list(&args[1]) {
        let fn_val = dispatcher_function(&args[1..], env)?;
        crate::doc::set_value_documentation(&fn_val, doc.clone());
        env.set_fn(name, fn_val.clone());
        return Ok(TailResult::Value(fn_val));
    }
    if args.len() < 3 {
        return Err(EvalError::wrong_arg_count_min(3, args.len()));
    }
    let parsed = expand_fn_params(&args[1])?;
    let body = compose_body(&parsed.wrap, args[2..].to_vec())?;
    let fn_val = Value::Function(Gc::new(Function {
        params: parsed.params,
        rest_param: parsed.rest_param,
        body,
        env: env.clone(),
        compiled: None,
        doc: Default::default(),
    }));
    crate::doc::set_value_documentation(&fn_val, doc.clone());
    env.set_fn(name, fn_val.clone());
    Ok(TailResult::Value(fn_val))
}

// ── fn ────────────────────────────────────────────────────────────

pub fn do_fn(args: &[Sexp], env: &Gc<Env>) -> Result<TailResult, EvalError> {
    if args.is_empty() {
        return Err(EvalError::invalid_form("fn requires at least params"));
    }
    // Multi-arity clauses: `(fn ([x] …) ([x y] …))`. Every argument is a
    // clause; `(fn ([x] A))` is a one-clause multi-arity function.
    if is_clause_list(&args[0]) {
        return dispatcher_function(args, env).map(TailResult::Value);
    }
    // ADR-044 L1 增补注: a paren list with a symbol head is the CL
    // lambda-list shape (&optional/&rest/&key) — the same dispatch defun
    // uses. Plain symbol lists desugar to the same positional params they
    // had before; `&optional`/`&rest`/`&key` now work instead of binding
    // literal names.
    let parsed = match &args[0] {
        Sexp::List(..) => crate::special::patterns::expand_lambda_list(&args[0])?,
        _ => expand_fn_params(&args[0])?,
    };
    let body_forms: Vec<Sexp> = if args.len() == 1 {
        // (fn []) with no body is allowed, body is nil
        Vec::new()
    } else {
        args[1..].to_vec()
    };
    let body = compose_body(&parsed.wrap, body_forms)?;
    Ok(TailResult::Value(Value::Function(Gc::new(Function {
        params: parsed.params,
        rest_param: parsed.rest_param,
        body,
        env: env.clone(),
        compiled: None,
        doc: Default::default(),
    }))))
}

// ── defmacro ─────────────────────────────────────────────────────

pub fn do_defmacro(
    args: &[Sexp],
    doc: &FormDoc,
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

    // R-MOD-13 遮蔽登记: the unified user-definition gate.
    env.check_definition_shadow(&name)?;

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
        doc: Default::default(),
    }));
    crate::doc::set_value_documentation(&macro_val, doc.clone());
    env.set_fn(name, macro_val.clone());
    Ok(TailResult::Value(macro_val))
}

// ── defsyntax (ADR-061 hygienic pattern macros) ───────────────────

/// `(defsyntax name literals clause+)` — the hygienic pattern-macro
/// form. The body is stored under the `defsyntax-rules` head with the
/// definition-site span riding the head symbol, so the hygiene layer
/// can attribute expansion-time errors to the macro definition while
/// `defmacro` keeps attributing to the call site (frozen contract).
/// Stored only in the function namespace (ADR-087).
pub fn do_defsyntax(
    args: &[Sexp],
    env: &Gc<Env>,
    _engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    if args.len() < 3 {
        return Err(EvalError::invalid_form(
            "defsyntax requires name, literals and at least one clause",
        ));
    }
    let (name, def_site) = match &args[0] {
        Sexp::Symbol(s, span) => (s.clone(), *span),
        other => {
            return Err(EvalError::invalid_form(format!(
                "defsyntax requires a symbol, got {}",
                other.kind()
            )));
        }
    };
    // R-MOD-13 遮蔽登记: the unified user-definition gate.
    env.check_definition_shadow(&name)?;

    // (defsyntax-rules <literals> <clause>+): the head symbol carries
    // the definition span — the one fact the hygiene layer needs that
    // the frozen defmacro path never needed.
    let mut body = im::Vector::new();
    body.push_back(Sexp::Symbol(
        crate::hygiene::HYGIENIC_RULES_HEAD.into(),
        def_site,
    ));
    body.push_back(args[1].clone());
    for clause in &args[2..] {
        body.push_back(clause.clone());
    }
    let body = Sexp::List(body, def_site);

    let macro_val = Value::Macro(Gc::new(Macro {
        name: name.clone(),
        params: im::vector!["_args".into()],
        rest_param: Some("_args".into()),
        body,
        env: env.clone(),
        compiled: None,
        doc: Default::default(),
    }));
    env.set_fn(name, macro_val.clone());
    Ok(TailResult::Value(macro_val))
}

// ── defun (ADR-044 Lisp-2) ────────────────────────────────────────

/// `(defun name [params] body…)` — binds the function namespace. The
/// vector, multi-arity, and CL lambda-list forms share the parameter
/// expansion machinery. `defn` is its permanent spelling alias. Read a
/// named function with `#'name` / `(function name)`.
pub fn do_defun(
    args: &[Sexp],
    doc: &FormDoc,
    env: &Gc<Env>,
    _engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    let name = match &args.first() {
        Some(Sexp::Symbol(s, _)) => s.clone(),
        Some(other) => {
            return Err(EvalError::invalid_form(format!(
                "defun requires a symbol, got {}",
                other.kind()
            )));
        }
        None => return Err(EvalError::wrong_arg_count_min(3, args.len())),
    };
    // ADR-087 定义处卫生: a lane key is never a bindable name — refused
    // before any install, same contract as the VM's DefineFn guard.
    crate::hygiene::check_defsite_binder(&name, None)?;
    // R-MOD-13 遮蔽登记: the unified user-definition gate.
    env.check_definition_shadow(&name)?;
    if args.len() >= 2 && is_clause_list(&args[1]) {
        let fn_val = dispatcher_function(&args[1..], env)?;
        // ADR-080: the attached doc lifts onto the function value.
        crate::doc::set_value_documentation(&fn_val, doc.clone());
        env.set_fn(name, fn_val.clone());
        return Ok(TailResult::Value(fn_val));
    }
    if args.len() < 3 {
        return Err(EvalError::wrong_arg_count_min(3, args.len()));
    }
    // ADR-044 B3: a paren single lambda-list is CL syntax (&optional /
    // &rest / &key); a vector is the zio shape. Both desugar into the
    // same FnParams machinery.
    let parsed = match &args[1] {
        Sexp::List(..) => crate::special::patterns::expand_lambda_list(&args[1])?,
        _ => expand_fn_params(&args[1])?,
    };
    let body = compose_body(&parsed.wrap, args[2..].to_vec())?;
    let fn_val = Value::Function(Gc::new(Function {
        params: parsed.params,
        rest_param: parsed.rest_param,
        body,
        env: env.clone(),
        compiled: None,
        doc: Default::default(),
    }));
    // ADR-080: the attached doc lifts onto the function value.
    crate::doc::set_value_documentation(&fn_val, doc.clone());
    env.set_fn(name, fn_val.clone());
    Ok(TailResult::Value(fn_val))
}

// ── function (ADR-044) ────────────────────────────────────────────

/// `(function x)` / `#'x` reads only the function namespace. Function-valued
/// variables remain in the value namespace and require explicit `funcall`.
pub fn do_function(
    args: &[Sexp],
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    match args.first() {
        Some(Sexp::Symbol(s, _)) => {
            if let Some(value) = env.get_fn_checked(s)?.or(engine.env().get_fn_checked(s)?) {
                return Ok(TailResult::Value(value));
            }
            if let Some(value) =
                crate::special::module_forms::resolve_qualified_fn_in(engine, env, s)
            {
                return Ok(TailResult::Value(value));
            }
            // A special-form name dispatches by name and never sits in a
            // slot, so a `(function x)` read of one is a rejection, not a
            // miss: same `symbol-not-found` catch category, but the message
            // teaches the introspection path instead of a dead end.
            // ADR-087 D6: `#'.member` — a dot-initial symbol that names
            // no function binding — is the unbound method selector; an
            // explicit function binding of the same name shadows it
            // (checked above). The expansion contract lives in the
            // stdlib's core--dot-fnref, so every face expands alike.
            if crate::macros::dot_head_member(s).is_some() {
                if let Some(expanded) = crate::macros::try_expand_by_name(
                    "core--dot-fnref",
                    std::slice::from_ref(args.first().expect("a symbol arg")),
                    env,
                    engine,
                )? {
                    return crate::eval::eval_in_env(&expanded, engine, env)
                        .map(TailResult::Value);
                }
            }
            // ADR-087 §6.2: `#'obj.fn` — a dotted symbol with no `/`
            // (module-qualified names keep the module function face)
            // and no function binding is the bound method reference
            // `#'(. obj fn)`, through the same stdlib expansion.
            if s.contains('.')
                && !s.contains('/')
                && !s.starts_with('.')
                && !s.contains("..")
                && !s.ends_with('.')
            {
                if let Some(expanded) = crate::macros::try_expand_by_name(
                    "core--dot-fnref",
                    std::slice::from_ref(args.first().expect("a symbol arg")),
                    env,
                    engine,
                )? {
                    return crate::eval::eval_in_env(&expanded, engine, env)
                        .map(TailResult::Value);
                }
            }
            if crate::special::is_special_form_name(s) {
                return Err(EvalError::special_form_hint(s.clone()));
            }
            // WP-07 wording pinned across contracts (ADR-044 增补注):
            // all resolution misses read "symbol not found".
            Err(EvalError::symbol_not_found(s.clone()))
        }
        Some(expr @ Sexp::List(list, _)) => {
            // Only an anonymous function form is a function expression;
            // anything else would silently compile as a call. `lambda` is
            // the CL-style alias of `fn` (ADR-044 L1 增补注) and reads the
            // same way here.
            if matches!(list.get(0), Some(Sexp::Symbol(head, _)) if head == "fn" || head == "lambda")
            {
                crate::eval::eval_in_env(expr, engine, env).map(TailResult::Value)
            } else {
                // ADR-087 D6: #'(. obj … member) — the bound-method face.
                // The receiver chain evaluates once and the method VALUE is
                // read once, both at reference time, through the same
                // stdlib expansion the symbol face uses.
                if matches!(list.get(0), Some(Sexp::Symbol(head, _)) if head == ".") {
                    if let Some(expanded) = crate::macros::try_expand_by_name(
                        "core--dot-fnref",
                        std::slice::from_ref(args.first().expect("a list arg")),
                        env,
                        engine,
                    )? {
                        return crate::eval::eval_in_env(&expanded, engine, env)
                            .map(TailResult::Value);
                    }
                }
                Err(EvalError::invalid_form(
                    "function requires a symbol or a (fn …) expression",
                ))
            }
        }
        Some(other) => Err(EvalError::invalid_form(format!(
            "function requires a symbol or a lambda expression, got {}",
            other.kind()
        ))),
        None => Err(EvalError::wrong_arg_count_min(1, args.len())),
    }
}

// ── flet / labels (ADR-044 B3.2) ──────────────────────────────────

/// Shared body of `flet` / `labels`: `((name params body…) & more-specs)`
/// specs, each closure bound into a fresh child scope's FUNCTION slot so
/// head-position calls resolve through the chain walk. `recursive`
/// selects labels semantics — every closure captures the child scope, so
/// self and mutual references see the (by-then-bound) slots; flet
/// closures capture the outer scope and see neither.
fn do_flet_labels(
    args: &[Sexp],
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
    recursive: bool,
) -> Result<TailResult, EvalError> {
    if args.is_empty() {
        return Err(EvalError::invalid_form("flet/labels requires specs"));
    }
    let specs = match &args[0] {
        Sexp::List(l, _) => l.clone(),
        Sexp::Vector(v, _) => v.clone(),
        other => {
            return Err(EvalError::invalid_form(format!(
                "flet/labels specs must be a list, got {}",
                other.kind()
            )));
        }
    };
    let scope = Gc::new(Env::new(Some(env.clone())));
    scope.mark_frame();
    let closure_env = if recursive {
        scope.clone()
    } else {
        env.clone()
    };
    for spec in specs.iter() {
        let forms = match spec {
            Sexp::List(l, _) => l.clone(),
            other => {
                return Err(EvalError::invalid_form(format!(
                    "flet/labels spec must be a list, got {}",
                    other.kind()
                )));
            }
        };
        if forms.len() < 2 {
            return Err(EvalError::wrong_arg_count_min(2, forms.len()));
        }
        let name = match &forms[0] {
            Sexp::Symbol(s, _) => s.clone(),
            other => {
                return Err(EvalError::invalid_form(format!(
                    "flet/labels spec requires a symbol name, got {}",
                    other.kind()
                )));
            }
        };
        // ADR-087 定义处卫生: a lane key is never a bindable name — the
        // flet/labels scope must never shadow a defsite lane key.
        crate::hygiene::check_defsite_binder(&name, None)?;
        // ADR-044 L1 增补注: the same three-state param dispatch as defun —
        // clause list → multi-arity dispatcher, paren list → CL
        // lambda-list (&optional/&rest/&key), vector → the fn machinery.
        // Previously vector-only; the paren lambda-list belongs to every
        // named-binding form, not just defun.
        let fn_val = if is_clause_list(&forms[1]) {
            // labels: the dispatcher captures the labels scope, so clause
            // bodies self/mutually recurse through the slots at call time;
            // flet: captures the outer scope (CL isolation). Same split as
            // the single-arity closures below.
            let clauses: Vec<Sexp> = forms.iter().skip(1).cloned().collect();
            dispatcher_function(&clauses, &closure_env)?
        } else {
            let parsed = match &forms[1] {
                Sexp::List(..) => crate::special::patterns::expand_lambda_list(&forms[1])?,
                _ => expand_fn_params(&forms[1])?,
            };
            let body = compose_body(&parsed.wrap, forms.iter().skip(2).cloned().collect())?;
            Value::Function(Gc::new(Function {
                params: parsed.params,
                rest_param: parsed.rest_param,
                body,
                env: closure_env.clone(),
                compiled: None,
                doc: Default::default(),
            }))
        };
        scope.set_fn(name, fn_val);
    }
    let body_forms: Vec<Sexp> = args[1..].to_vec();
    let mut last = Value::Nil;
    for form in &body_forms {
        last = crate::eval::eval_in_env(form, engine, &scope)?;
    }
    Ok(TailResult::Value(last))
}

/// `(flet ((name params body…) & more) body…)` — function-slot lexical
/// bindings with flet semantics: closures capture the OUTER scope, so a
/// body head-call to a sibling (or itself) is not resolved here.
pub fn do_flet(
    args: &[Sexp],
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    do_flet_labels(args, env, engine, false)
}

/// `(labels ((name params body…) & more) body…)` — labels semantics:
/// closures capture the labels scope, so self and mutual head-calls
/// resolve through the scope's function slots at call time.
pub fn do_labels(
    args: &[Sexp],
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    do_flet_labels(args, env, engine, true)
}

// ── defvar / defparameter / defconstant (ADR-044 B4) ──────────────

/// `(defvar name value)` — CL semantics: an already-bound name keeps its
/// value (the init is never evaluated); a fresh name binds.
pub fn do_defvar(
    args: &[Sexp],
    doc: &FormDoc,
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    let (name, definition_site) = match &args.first() {
        Some(Sexp::Symbol(s, span)) => (s.clone(), *span),
        Some(other) => {
            return Err(EvalError::invalid_form(format!(
                "defvar requires a symbol, got {}",
                other.kind()
            )));
        }
        None => return Err(EvalError::wrong_arg_count_min(2, args.len())),
    };
    if args.len() > 2 {
        return Err(EvalError::wrong_arg_count_range(1, 2, args.len()));
    }
    // The bound test is scope-chain-wide (the defvar CL contract reads
    // "dynamic/present bindings", not just this frame).
    if let Some(current) = env.get_checked(&name)? {
        return Ok(TailResult::Value(current));
    }
    env.begin_definition(name.clone(), definition_site)?;
    if args.len() == 1 {
        env.set(name.clone(), Value::Nil);
        env.set_doc(&name, doc.clone());
        return Ok(TailResult::Value(Value::Nil));
    }
    let value = crate::eval::eval_in_env(&args[1], engine, env)?;
    // ADR-066: the defvar value position consumes a single value — seal.
    crate::mvalues::clear();
    env.set(name.clone(), value.clone());
    // ADR-080: the binding's doc rides the binding unit — the value
    // itself is an arbitrary value with no room for a doc.
    env.set_doc(&name, doc.clone());
    Ok(TailResult::Value(value))
}

/// `(defparameter name value)` — always evaluates and (re)binds.
pub fn do_defparameter(
    args: &[Sexp],
    doc: &FormDoc,
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    let name = match &args.first() {
        Some(Sexp::Symbol(s, _)) => s.clone(),
        Some(other) => {
            return Err(EvalError::invalid_form(format!(
                "defparameter requires a symbol, got {}",
                other.kind()
            )));
        }
        None => return Err(EvalError::wrong_arg_count_min(2, args.len())),
    };
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count_range(1, 2, args.len()));
    }
    // R-MOD-13 遮蔽登记: the unified user-definition gate — refused
    // before the initializer evaluates.
    env.check_definition_shadow(&name)?;
    let value = crate::eval::eval_in_env(&args[1], engine, env)?;
    env.set(name.clone(), value.clone());
    // ADR-080: the binding's doc rides the binding unit.
    env.set_doc(&name, doc.clone());
    Ok(TailResult::Value(value))
}

/// `(defconstant name value)` — binds an immutable-by-convention global;
/// the name must be a symbol and redefinition with a different value is
/// a typed rejection.
pub fn do_defconstant(
    args: &[Sexp],
    doc: &FormDoc,
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    let name = match &args.first() {
        Some(Sexp::Symbol(s, _)) => s.clone(),
        Some(other) => {
            return Err(EvalError::invalid_form(format!(
                "defconstant requires a symbol name, got {}",
                other.kind()
            )));
        }
        None => return Err(EvalError::wrong_arg_count_min(2, args.len())),
    };
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count_range(1, 2, args.len()));
    }
    // R-MOD-13 遮蔽登记: the unified user-definition gate — refused
    // before the initializer evaluates.
    env.check_definition_shadow(&name)?;
    let value = crate::eval::eval_in_env(&args[1], engine, env)?;
    if let Some(existing) = env.get_checked(&name)? {
        if existing != value {
            return Err(EvalError::invalid_form(format!(
                "defconstant {name} already bound to a different value"
            )));
        }
        return Ok(TailResult::Value(value));
    }
    env.set(name.clone(), value.clone());
    // ADR-080: the binding's doc rides the binding unit.
    env.set_doc(&name, doc.clone());
    Ok(TailResult::Value(value))
}

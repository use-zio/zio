use im::Vector;

use crate::context::EvalEngine;
use crate::env::Env;
use crate::error::EvalError;
use crate::gc::Gc;
use crate::sexp::Sexp;
use crate::value::{Macro, Value};

/// Explicit macro expansion step / depth ceiling shared by `macroexpand`,
/// the AST evaluator, and the compiler's `zc-expand` loop (ADR-004).
pub const MAX_MACRO_EXPANSIONS: usize = 1024;

/// Apply a macro: bind args (as Sexp data) to params, eval body, return expanded Sexp.
/// If the body is a `syntax-rules` form, use pattern matching instead of eval.
/// Bodies under the `defsyntax-rules` head are ADR-061 hygienic pattern
/// macros and expand through the hygiene layer; plain `syntax-rules`
/// bodies keep the frozen legacy contract.
pub fn apply_macro(
    m: &Macro,
    args: &[Sexp],
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Result<Sexp, EvalError> {
    apply_macro_at(m, args, None, env, engine)
}

/// [`apply_macro`] with the macro call site span attached so expansion-time
/// failures report the call site as their primary span (R-MACR-08/09).
pub fn apply_macro_at(
    m: &Macro,
    args: &[Sexp],
    call_span: Option<crate::span::Span>,
    _env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Result<Sexp, EvalError> {
    // Check if the macro body is a pattern-macro rules form
    if let Sexp::List(body_list, _) = &m.body {
        if !body_list.is_empty() {
            if let Sexp::Symbol(name, _) = &body_list[0] {
                if name == "syntax-rules" {
                    return expand_syntax_rules(&m.body, args);
                }
                if name == crate::hygiene::HYGIENIC_RULES_HEAD {
                    // ADR-087 定义处卫生: the macro's captured env is
                    // the definition site its free template references
                    // resolve against.
                    return crate::hygiene::expand_hygienic_rules_at(
                        &m.body,
                        args,
                        Some(&m.env),
                        call_span,
                    );
                }
            }
        }
    }

    // Standard macro expansion: bind args, eval body
    let arg_values: Vec<Value> = args.iter().map(|a| Value::from(a.clone())).collect();
    if let Some(closure) = &m.compiled {
        let function = crate::value::Function {
            params: m.params.clone(),
            rest_param: m.rest_param.clone(),
            body: Sexp::Nil,
            env: m.env.clone(),
            compiled: Some(closure.clone()),
            doc: Default::default(),
            definition_site: std::cell::RefCell::new(None),
        };
        return crate::bytecode::invoke_function(&function, arg_values, engine)
            .and_then(|value| value_to_sexp_macro(&value));
    }

    let macro_env = if m.rest_param.is_some() {
        Env::bind_variadic(&m.env, &m.params, &m.rest_param, &arg_values)?
    } else {
        Env::bind(&m.env, &m.params, &arg_values)?
    };

    let result = engine.eval_expr(&m.body, &macro_env, false)?;
    let val = result.into_value();
    value_to_sexp_macro(&val)
}

/// Try to expand a macro call by looking up the name in the env.
/// Returns the expanded Sexp if it's a macro, None otherwise.
pub fn try_expand_by_name(
    name: &str,
    args: &[Sexp],
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Result<Option<Sexp>, EvalError> {
    try_expand_by_name_at(name, args, None, env, engine)
}

/// [`try_expand_by_name`] carrying the call site span.
pub fn try_expand_by_name_at(
    name: &str,
    args: &[Sexp],
    call_span: Option<crate::span::Span>,
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Result<Option<Sexp>, EvalError> {
    // ADR-087: macros occupy the function namespace exclusively.
    if let Some(Value::Macro(m)) = env.get_fn(name) {
        apply_macro_at(&m, args, call_span, env, engine).map(Some)
    } else {
        Ok(None)
    }
}

/// ADR-087 D6: the `(.method obj args…)` head sugar's member — the part
/// of a dot-initial head symbol after its leading dot. `.` (the
/// mechanism macro itself), `.!` (the write face) and dotted symbols
/// (`a.b.c` lands with the module migration) are not sugar; their
/// heads resolve — or reject — exactly as they did before.
pub fn dot_head_member(name: &str) -> Option<&str> {
    if name == ".!" {
        return None;
    }
    let member = name.strip_prefix('.')?;
    if member.is_empty() || member.starts_with('.') {
        None
    } else {
        Some(member)
    }
}

/// ADR-087 D6: the node-level head rewrite `(.method obj args…)` →
/// `(. obj (method args…))`. The span rides the original form and the
/// member keeps its symbol spelling inside the method-call member, so
/// quote and the formatter never see a rewritten source.
pub fn dot_head_rewrite(
    name: &str,
    list: &Vector<Sexp>,
    span: Option<crate::span::Span>,
) -> Option<Sexp> {
    let member = dot_head_member(name)?;
    if list.len() < 2 {
        return None;
    }
    let mut rewritten: Vector<Sexp> = Vector::new();
    rewritten.push_back(Sexp::Symbol(".".into(), span));
    rewritten.push_back(list[1].clone());
    let mut call: Vector<Sexp> = Vector::new();
    call.push_back(Sexp::Symbol(member.to_string(), span));
    for item in list.iter().skip(2) {
        call.push_back(item.clone());
    }
    rewritten.push_back(Sexp::List(call, span));
    Some(Sexp::List(rewritten, span))
}

/// ADR-087 D6: the `a.b.c` dot-chain symbol's segments. A dotted symbol
/// that is neither dot-initial (the selector face) nor slashed (a
/// module-qualified name keeps `demo.math/run` and `#'_/debounce` on the
/// module faces), with no empty segment, splits into the chain members.
/// Numbers never reach here — the reader lexes `1.5` as a number — and
/// quoted data never does (quote keeps the symbol a symbol).
pub fn dot_chain_segments(name: &str) -> Option<Vec<&str>> {
    if name.contains('/') || name.starts_with('.') || name.ends_with('.') || name.contains("..") {
        return None;
    }
    let segments: Vec<&str> = name.split('.').collect();
    if segments.len() < 2 || segments.iter().any(|s| s.is_empty()) {
        return None;
    }
    Some(segments)
}

/// ADR-087 D6: the node-level head rewrite `(a.b.c x y)` →
/// `(. a b (c x y))`. The receiver chain evaluates once and the last
/// member stays a method call, so its `this` binding is the object the
/// chain read it from. Spans ride the original forms, so quote and the
/// formatter keep the source spelling.
pub fn dot_chain_head_rewrite(
    name: &str,
    list: &Vector<Sexp>,
    span: Option<crate::span::Span>,
) -> Option<Sexp> {
    let segments = dot_chain_segments(name)?;
    let mut rewritten: Vector<Sexp> = Vector::new();
    rewritten.push_back(Sexp::Symbol(".".into(), span));
    for segment in &segments[..segments.len() - 1] {
        rewritten.push_back(Sexp::Symbol((*segment).to_string(), span));
    }
    let mut call: Vector<Sexp> = Vector::new();
    call.push_back(Sexp::Symbol(segments[segments.len() - 1].to_string(), span));
    for item in list.iter().skip(1) {
        call.push_back(item.clone());
    }
    rewritten.push_back(Sexp::List(call, span));
    Some(Sexp::List(rewritten, span))
}

/// ADR-087 D6: the value-position rewrite `a.b.c` → `(. a b c)` — the
/// same chain the explicit spelling evaluates, one evaluation per
/// receiver step through the mechanism macro's gensym lets.
pub fn dot_chain_value_rewrite(name: &str, span: Option<crate::span::Span>) -> Option<Sexp> {
    let segments = dot_chain_segments(name)?;
    let mut rewritten: Vector<Sexp> = Vector::new();
    rewritten.push_back(Sexp::Symbol(".".into(), span));
    for segment in segments {
        rewritten.push_back(Sexp::Symbol(segment.to_string(), span));
    }
    Some(Sexp::List(rewritten, span))
}

/// Apply a macro directly from the macro value (for computed-expression macros).
/// Same as apply_macro but exposed with a clearer name for the computed-macro path.
pub fn apply_macro_for_value(
    m: &Macro,
    args: &[Sexp],
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Result<Sexp, EvalError> {
    apply_macro(m, args, env, engine)
}

/// Convert a Value back to Sexp (for macro expansion results).
/// Fails if the Value contains runtime-only types (Function, NativeFunction, Macro).
/// Macro-expansion conversion: preserves `Value::DsRef` tokens that
/// entered `apply_macro` from a `defsyntax` expansion so hygienic
/// defsite references survive composition with `defmacro` (such as
/// `quasiquote`, `and`, `cond`, `let*`), matching `expand.zio` on VM/Meta.
/// Public `value_to_sexp` (used by `eval`/`macroexpand`) remains lossy.
fn value_to_sexp_macro(value: &Value) -> Result<Sexp, EvalError> {
    value_to_sexp_inner(value, true)
}

pub fn value_to_sexp(value: &Value) -> Result<Sexp, EvalError> {
    value_to_sexp_inner(value, false)
}

fn value_to_sexp_inner(value: &Value, preserve_dsref: bool) -> Result<Sexp, EvalError> {
    match value {
        Value::Nil => Ok(Sexp::Nil),
        Value::Boolean(b) => Ok(Sexp::Boolean(*b)),
        Value::Integer(i) => Ok(Sexp::Integer(*i, None)),
        Value::BigInt(b) => Ok(Sexp::BigInt((**b).clone(), None)),
        Value::Rational(r) => Ok(Sexp::Rational((**r).clone(), None)),
        Value::Float(f) => Ok(Sexp::Float(*f, None)),
        Value::Complex(parts) => Ok(Sexp::Complex(
            Box::new(value_to_sexp_inner(&parts.0, preserve_dsref)?),
            Box::new(value_to_sexp_inner(&parts.1, preserve_dsref)?),
            None,
        )),
        Value::String(s) => Ok(Sexp::String((s.clone()).to_string(), None)),
        Value::Symbol(s) => Ok(Sexp::Symbol((s.clone()).to_string(), None)),
        Value::Keyword(k) => Ok(Sexp::Keyword((k.clone()).to_string(), None)),
        // ADR-087 定义处卫生: a published ref value lowers to its marker
        // spelling as a PLAIN symbol — deliberately lossy. Re-entering
        // the spelling through `eval` is refused at every resolution
        // seam; only a hygiene-lowered `Sexp::DsRef` resolves the lane.
        Value::DsRef(key) => Ok(if preserve_dsref {
            Sexp::DsRef((key.clone()).to_string(), None)
        } else {
            Sexp::Symbol((key.clone()).to_string(), None)
        }),
        Value::List(lp) => {
            let l = &lp.items;
            let mut new_list = Vector::new();
            for item in l.iter() {
                new_list.push_back(value_to_sexp_inner(item, preserve_dsref)?);
            }
            Ok(Sexp::List(new_list, None))
        }
        Value::Vector(v) => {
            let mut new_vec = Vector::new();
            for item in v.iter() {
                new_vec.push_back(value_to_sexp_inner(item, preserve_dsref)?);
            }
            Ok(Sexp::Vector(new_vec, None))
        }
        Value::Map(m) => {
            let mut new_map = Vector::new();
            for (k, v) in m.iter() {
                new_map.push_back((
                    value_to_sexp_inner(k, preserve_dsref)?,
                    value_to_sexp_inner(v, preserve_dsref)?,
                ));
            }
            Ok(Sexp::Map(new_map, None))
        }
        Value::Set(s) => {
            let mut new_items = Vector::new();
            for item in s.items().iter() {
                new_items.push_back(value_to_sexp_inner(item, preserve_dsref)?);
            }
            Ok(Sexp::Set(new_items, None))
        }
        Value::Function(_) => Err(EvalError::macro_error("macro returned a function value")),
        Value::NativeFunction(_) => Err(EvalError::macro_error(
            "macro returned a native function value",
        )),
        Value::Macro(_) => Err(EvalError::macro_error("macro returned a macro value")),
        Value::Char(c) => Ok(Sexp::Char(*c, None)),
        Value::Condition(_) => Err(EvalError::macro_error("macro returned a condition value")),
        Value::Package(_) => Err(EvalError::macro_error("macro returned a package value")),
        Value::Object(_) => Err(EvalError::macro_error("macro returned an object value")),
        Value::Buffer(_) => Err(EvalError::macro_error("macro returned a buffer value")),
        Value::Bytes(_) => Err(EvalError::macro_error("macro returned a bytes value")),
        Value::ByteView(_) => Err(EvalError::macro_error("macro returned a byte-view value")),
        Value::ByteBuilder(_) => Err(EvalError::macro_error(
            "macro returned a byte-builder value",
        )),
        Value::Future(_) => Err(EvalError::macro_error("macro returned a future value")),
        Value::Channel(_) => Err(EvalError::macro_error("macro returned a channel value")),
        Value::Continuation(_) => Err(EvalError::macro_error(
            "macro returned a continuation value",
        )),
        Value::OpaqueHandle(_) => Err(EvalError::macro_error(
            "macro returned an opaque C handle value",
        )),
    }
}

// ── syntax-rules (pattern-matching macros) ─────────────────────

/// A hygienic macro expansion system using pattern matching.
/// Called when a macro's body is a `syntax-rules` form.
///
/// `rules` is the full form: (syntax-rules (literal ...) (pattern template) ...)
/// `args` are the unevaluated arguments from the macro call.
pub fn expand_syntax_rules(rules: &Sexp, args: &[Sexp]) -> Result<Sexp, EvalError> {
    // Parse: (syntax-rules <literals> <clause>*)
    let list = match rules {
        Sexp::List(l, _) => l,
        _ => return Err(EvalError::macro_error("syntax-rules requires a list form")),
    };
    if list.len() < 3 {
        return Err(EvalError::macro_error(
            "syntax-rules requires (literal ...) and at least one clause",
        ));
    }
    // list[0] = syntax-rules symbol, list[1] = literals list
    let literals = match &list[1] {
        Sexp::List(l, _) | Sexp::Vector(l, _) => {
            let mut ls = Vec::new();
            for item in l {
                if let Sexp::Symbol(s, _) = item {
                    ls.push(s.clone());
                }
            }
            ls
        }
        // ADR-053: nil IS the empty list, so `nil` is an empty literals
        // list — the same reading `(syntax-rules () ...)` has. The value
        // layer collapses `()` into nil, so the VM path arrives here
        // with `Sexp::Nil` where the source said "the empty list".
        Sexp::Nil => Vec::new(),
        _ => {
            return Err(EvalError::macro_error(
                "syntax-rules literals must be a list",
            ));
        }
    };

    // Prepend a dummy symbol for the macro name (which is consumed before
    // apply_macro is called, but syntax-rules patterns expect it).
    let mut adjusted_args: Vec<Sexp> = Vec::new();
    adjusted_args.push(Sexp::Symbol("_".into(), None));
    adjusted_args.extend_from_slice(args);

    // Try each clause in order. Each clause is either a 2-element list
    // (pattern, template) OR a flat list of length 2 flattened to (pattern, template).
    for clause in list.iter().skip(2) {
        let clause_list = match clause {
            Sexp::List(l, _) if l.len() == 2 => l,
            Sexp::List(l, _) if l.len() == 1 => {
                // Allow (((pat tmpl))) — outer list with one inner list
                if let Sexp::List(inner, _) = &l[0] {
                    if inner.len() == 2 { inner } else { l }
                } else {
                    l
                }
            }
            _ => {
                return Err(EvalError::macro_error(
                    "syntax-rules clause must have (pattern template)",
                ));
            }
        };
        if clause_list.len() != 2 {
            return Err(EvalError::macro_error(
                "syntax-rules clause must have (pattern template)",
            ));
        }
        let pattern = &clause_list[0];
        let template = &clause_list[1];
        let mut bindings = Vec::new();
        if match_pattern(pattern, &adjusted_args, &literals, &mut bindings) {
            let mut hygiene_map = std::collections::HashMap::new();
            return Ok(expand_template(
                template,
                &bindings,
                &literals,
                &mut hygiene_map,
            ));
        }
    }

    Err(EvalError::macro_error("no matching syntax-rules clause"))
}

/// Try to match `args` against `pattern`, collecting bindings.
/// Returns true if the match succeeds.
///
/// `in_ellipsis` marks a match inside an ellipsis repetition: a pattern
/// variable there binds each element (appends a new binding) instead of
/// acting as an equality constraint on an earlier binding.
pub(crate) fn match_single(
    pattern: &Sexp,
    arg: &Sexp,
    literals: &[String],
    bindings: &mut Vec<(String, Sexp)>,
    is_root_head: bool,
    in_ellipsis: bool,
) -> bool {
    match (pattern, arg) {
        // Root head (macro name position in pattern list) — consume without binding
        (Sexp::Symbol(_, _), _) if is_root_head => true,

        // Wildcard
        (Sexp::Symbol(s, _), _) if s == "_" => true,

        // Literal symbol
        (Sexp::Symbol(s, _), Sexp::Symbol(a, _)) if literals.contains(s) => s == a,

        // Pattern variable
        (Sexp::Symbol(s, _), _) if !literals.contains(s) && !s.starts_with("...") => {
            if in_ellipsis {
                // Ellipsis repetition: each element adds a binding.
                bindings.push((s.clone(), arg.clone()));
                true
            } else if let Some((_, existing)) = bindings.iter().find(|(k, _)| k == s) {
                sexp_equal(existing, arg)
            } else {
                bindings.push((s.clone(), arg.clone()));
                true
            }
        }

        // Empty list
        (Sexp::List(lp, _), Sexp::List(la, _)) if lp.is_empty() => la.is_empty(),

        // List
        (Sexp::List(lp, _), Sexp::List(la, _)) => {
            let has_ellipsis =
                lp.len() >= 2 && matches!(lp.last(), Some(Sexp::Symbol(s, _)) if s == "...");
            if has_ellipsis {
                let prefix_end = lp.len() - 2;
                let var_pat = &lp[prefix_end];
                if la.len() < prefix_end {
                    return false;
                }
                for i in 0..prefix_end {
                    let head = is_root_head && i == 0;
                    if !match_single(&lp[i], &la[i], literals, bindings, head, false) {
                        return false;
                    }
                }
                for i in prefix_end..la.len() {
                    if !match_single(var_pat, &la[i], literals, bindings, false, true) {
                        return false;
                    }
                }
                true
            } else {
                if lp.len() != la.len() {
                    return false;
                }
                for i in 0..lp.len() {
                    let head = is_root_head && i == 0;
                    if !match_single(&lp[i], &la[i], literals, bindings, head, false) {
                        return false;
                    }
                }
                true
            }
        }

        // Vector
        (Sexp::Vector(vp, _), Sexp::Vector(va, _)) => {
            if vp.len() != va.len() {
                return false;
            }
            for i in 0..vp.len() {
                if !match_single(&vp[i], &va[i], literals, bindings, false, false) {
                    return false;
                }
            }
            true
        }

        // Literal values
        _ => sexp_equal(pattern, arg),
    }
}

/// Match args (as a list) against pattern.
pub(crate) fn match_pattern(
    pattern: &Sexp,
    args: &[Sexp],
    literals: &[String],
    bindings: &mut Vec<(String, Sexp)>,
) -> bool {
    // Always wrap as a list: args carry the dummy head symbol from
    // expand_syntax_rules, so a zero-argument call yields a 1-element list
    // and must not collapse to a bare symbol.
    let wrapped = Sexp::List(args.iter().cloned().collect(), None);
    match_single(pattern, &wrapped, literals, bindings, true, false)
}

/// Check if two Sexp values are structurally equal (ignoring spans).
pub(crate) fn sexp_equal(a: &Sexp, b: &Sexp) -> bool {
    match (a, b) {
        (Sexp::Nil, Sexp::Nil) => true,
        // ADR-053: nil IS the empty list — the two spellings are the
        // same datum, so a pattern matches either form.
        (Sexp::Nil, Sexp::List(b, _)) if b.is_empty() => true,
        (Sexp::List(a, _), Sexp::Nil) if a.is_empty() => true,
        (Sexp::Boolean(a), Sexp::Boolean(b)) => a == b,
        (Sexp::Integer(a, _), Sexp::Integer(b, _)) => a == b,
        (Sexp::Float(a, _), Sexp::Float(b, _)) => a == b,
        (Sexp::String(a, _), Sexp::String(b, _)) => a == b,
        (Sexp::Symbol(a, _), Sexp::Symbol(b, _)) => a == b,
        (Sexp::Keyword(a, _), Sexp::Keyword(b, _)) => a == b,
        (Sexp::Char(a, _), Sexp::Char(b, _)) => a == b,
        (Sexp::List(a, _), Sexp::List(b, _)) => {
            a.len() == b.len() && a.iter().zip(b.iter()).all(|(a, b)| sexp_equal(a, b))
        }
        (Sexp::Vector(a, _), Sexp::Vector(b, _)) => {
            a.len() == b.len() && a.iter().zip(b.iter()).all(|(a, b)| sexp_equal(a, b))
        }
        (Sexp::Set(a, _), Sexp::Set(b, _)) => {
            a.len() == b.len() && a.iter().zip(b.iter()).all(|(a, b)| sexp_equal(a, b))
        }
        (Sexp::Map(a, _), Sexp::Map(b, _)) => {
            a.len() == b.len()
                && a.iter()
                    .zip(b.iter())
                    .all(|((ak, av), (bk, bv))| sexp_equal(ak, bk) && sexp_equal(av, bv))
        }
        _ => false,
    }
}

/// The legacy renamer draws from the SAME operational-name counter as
/// the ADR-061 hygiene layer (`hygiene::RENAME_SERIAL`): a legacy
/// syntax-rules expansion nested inside a hygienic expansion must never
/// mint the same operational name for a different binder.
fn hygienic_rename(s: &str, hygiene_map: &mut std::collections::HashMap<String, String>) -> Sexp {
    let renamed = hygiene_map.entry(s.to_string()).or_insert_with(|| {
        let id = crate::hygiene::next_rename_serial();
        format!("{s}__hyg_{id}")
    });
    Sexp::Symbol(renamed.clone(), None)
}

/// Expand a template by substituting pattern bindings and applying hygiene.
fn expand_template(
    template: &Sexp,
    bindings: &[(String, Sexp)],
    literals: &[String],
    hygiene_map: &mut std::collections::HashMap<String, String>,
) -> Sexp {
    expand_template_scoped(template, bindings, literals, hygiene_map, &mut Vec::new())
}

/// Expand one binder-position element. A plain symbol is introduced by the
/// template: it gets a hygienic name and joins `scope`. A pattern variable
/// substitutes caller data unchanged.
fn expand_binder(
    binder: &Sexp,
    bindings: &[(String, Sexp)],
    literals: &[String],
    hygiene_map: &mut std::collections::HashMap<String, String>,
    scope: &mut Vec<String>,
) -> Sexp {
    if let Sexp::Symbol(s, _) = binder {
        let is_pattern_var =
            s != "_" && !literals.contains(s) && bindings.iter().any(|(k, _)| k == s);
        if !is_pattern_var && s != "_" {
            scope.push(s.clone());
            return hygienic_rename(s, hygiene_map);
        }
    }
    expand_template_scoped(binder, bindings, literals, hygiene_map, scope)
}

/// Expand a template by substituting pattern bindings and applying hygiene.
///
/// Hygiene semantics: only identifiers *introduced* by the template as
/// bindings are renamed, together with references to them — the paired
/// `let`/`let*`/`loop` bindings `((name init) ...)`, the `defun`/`fn`/
/// `flet`/`labels` parameter tables `(x &rest r)` and their multi-branch
/// form (ADR-096 S3/S5, ADR-097 A1), and `def`/`defmacro` names. Free
/// references — builtins, definition-site helpers, special forms — are
/// preserved verbatim so they resolve in the caller's environment.
/// `scope` carries the template-introduced binders visible at the
/// current position.
fn expand_template_scoped(
    template: &Sexp,
    bindings: &[(String, Sexp)],
    literals: &[String],
    hygiene_map: &mut std::collections::HashMap<String, String>,
    scope: &mut Vec<String>,
) -> Sexp {
    match template {
        // Pattern variable: substitute bound value
        Sexp::Symbol(s, _) if !literals.contains(s) && s != "_" && s != "..." => {
            if let Some((_, val)) = bindings.iter().rev().find(|(k, _)| k == s) {
                val.clone()
            } else if scope.iter().any(|b| b == s) || hygiene_map.contains_key(s) {
                // Reference to a template-introduced binder: rename
                // consistently with its binding site.
                hygienic_rename(s, hygiene_map)
            } else {
                // Free reference: keep — resolves in the caller's environment.
                Sexp::Symbol(s.clone(), None)
            }
        }
        // Literal symbol or special: keep as-is
        Sexp::Symbol(s, _) => Sexp::Symbol(s.clone(), None),

        // List: expand each element
        Sexp::List(items, _) => {
            // Binder forms introduce scoped names; recurse with an extended
            // scope so references to the new bindings rename consistently.
            let head = items.get(0).and_then(|s| match s {
                Sexp::Symbol(h, _) => Some(h.as_str()),
                _ => None,
            });
            match head {
                // ADR-096 S5: paired bindings ((name init) ...).
                Some("let") | Some("let*") | Some("loop") if items.len() >= 2 => {
                    let mut inner = scope.clone();
                    let mut new_items = Vector::new();
                    new_items.push_back(items[0].clone());
                    new_items.push_back(expand_paired_bindings(
                        &items[1],
                        bindings,
                        literals,
                        hygiene_map,
                        &mut inner,
                    ));
                    for item in items.iter().skip(2) {
                        new_items.push_back(expand_template_scoped(
                            item,
                            bindings,
                            literals,
                            hygiene_map,
                            &mut inner,
                        ));
                    }
                    return Sexp::List(new_items, None);
                }
                // The def'd name is not visible to its own value expression.
                Some("def") | Some("defmacro") if items.len() >= 2 => {
                    let mut scratch = scope.clone();
                    let mut new_items = Vector::new();
                    new_items.push_back(items[0].clone());
                    new_items.push_back(expand_binder(
                        &items[1],
                        bindings,
                        literals,
                        hygiene_map,
                        &mut scratch,
                    ));
                    for item in items.iter().skip(2) {
                        new_items.push_back(expand_template_scoped(
                            item,
                            bindings,
                            literals,
                            hygiene_map,
                            scope,
                        ));
                    }
                    return Sexp::List(new_items, None);
                }
                // ADR-096 S1/S3 + ADR-097 A1: the only named definition
                // form is `defun`, with a paren param table or branches.
                Some("defun") if items.len() >= 3 => {
                    let mut inner = scope.clone();
                    let mut new_items = Vector::new();
                    new_items.push_back(items[0].clone());
                    new_items.push_back(expand_binder(
                        &items[1],
                        bindings,
                        literals,
                        hygiene_map,
                        &mut inner,
                    ));
                    if is_branch_template(&items[2]) {
                        for branch in items.iter().skip(2) {
                            new_items.push_back(expand_branch(
                                branch,
                                bindings,
                                literals,
                                hygiene_map,
                                &inner,
                            ));
                        }
                    } else {
                        new_items.push_back(expand_param_table(
                            &items[2],
                            bindings,
                            literals,
                            hygiene_map,
                            &mut inner,
                        ));
                        for item in items.iter().skip(3) {
                            new_items.push_back(expand_template_scoped(
                                item,
                                bindings,
                                literals,
                                hygiene_map,
                                &mut inner,
                            ));
                        }
                    }
                    return Sexp::List(new_items, None);
                }
                Some("fn") if items.len() >= 2 => {
                    let mut inner = scope.clone();
                    let mut new_items = Vector::new();
                    new_items.push_back(items[0].clone());
                    if is_branch_template(&items[1]) {
                        for branch in items.iter().skip(1) {
                            new_items.push_back(expand_branch(
                                branch,
                                bindings,
                                literals,
                                hygiene_map,
                                &inner,
                            ));
                        }
                    } else {
                        new_items.push_back(expand_param_table(
                            &items[1],
                            bindings,
                            literals,
                            hygiene_map,
                            &mut inner,
                        ));
                        for item in items.iter().skip(2) {
                            new_items.push_back(expand_template_scoped(
                                item,
                                bindings,
                                literals,
                                hygiene_map,
                                &mut inner,
                            ));
                        }
                    }
                    return Sexp::List(new_items, None);
                }
                // ADR-097 A3: flet/labels specs ((name params body…) …).
                // labels names are visible in every spec body; flet names
                // are not (CL isolation).
                Some(h) if (h == "flet" || h == "labels") && items.len() >= 2 => {
                    let mut inner = scope.clone();
                    if h == "labels" {
                        introduce_spec_names(
                            &items[1],
                            bindings,
                            literals,
                            hygiene_map,
                            &mut inner,
                        );
                    }
                    let mut new_specs = Vector::new();
                    if let Sexp::List(specs, _) = &items[1] {
                        for spec in specs.iter() {
                            new_specs.push_back(expand_local_fn_spec(
                                spec,
                                bindings,
                                literals,
                                hygiene_map,
                                &inner,
                            ));
                        }
                    } else {
                        new_specs.push_back(expand_template_scoped(
                            &items[1],
                            bindings,
                            literals,
                            hygiene_map,
                            &mut inner,
                        ));
                    }
                    if h == "flet" {
                        introduce_spec_names(
                            &items[1],
                            bindings,
                            literals,
                            hygiene_map,
                            &mut inner,
                        );
                    }
                    let mut new_items = Vector::new();
                    new_items.push_back(items[0].clone());
                    new_items.push_back(Sexp::List(new_specs, None));
                    for item in items.iter().skip(2) {
                        new_items.push_back(expand_template_scoped(
                            item,
                            bindings,
                            literals,
                            hygiene_map,
                            &mut inner,
                        ));
                    }
                    return Sexp::List(new_items, None);
                }
                _ => {}
            }

            // Check for ellipsis in template
            let mut result = Vector::new();
            let mut i = 0;
            while i < items.len() {
                if i + 1 < items.len() {
                    if let Sexp::Symbol(s, _) = &items[i + 1] {
                        if s == "..." {
                            // Expand ... : repeat the preceding element for each binding
                            let pattern_item = &items[i];
                            if let Sexp::Symbol(var_name, _) = pattern_item {
                                // Find all bindings for this variable (from ellipsis matching)
                                let vals = bindings
                                    .iter()
                                    .filter(|(k, _)| k == var_name)
                                    .map(|(_, v)| v);
                                for val in vals {
                                    // Repeated segments are matched caller
                                    // data: splice verbatim. Caller input
                                    // contains no pattern variables, so
                                    // re-expanding it here would only
                                    // corrupt it — a caller symbol sharing a
                                    // pattern-variable name (e.g. the x of
                                    // (->> xs (map #'inc) (map (fn (x) …))))
                                    // was substituted with the bound value,
                                    // and caller binders were renamed.
                                    result.push_back(val.clone());
                                }
                            }
                            i += 2; // skip var and ...
                            continue;
                        }
                    }
                }
                result.push_back(expand_template_scoped(
                    &items[i],
                    bindings,
                    literals,
                    hygiene_map,
                    scope,
                ));
                i += 1;
            }
            Sexp::List(result, None)
        }

        // Vector: expand each element
        Sexp::Vector(items, _) => {
            let result: Vector<Sexp> = items
                .iter()
                .map(|item| expand_template_scoped(item, bindings, literals, hygiene_map, scope))
                .collect();
            Sexp::Vector(result, None)
        }

        // Set: expand each element
        Sexp::Set(items, _) => {
            let result: Vector<Sexp> = items
                .iter()
                .map(|item| expand_template_scoped(item, bindings, literals, hygiene_map, scope))
                .collect();
            Sexp::Set(result, None)
        }

        // Map: expand each key and value in source order
        Sexp::Map(m, _) => {
            let mut result = Vector::new();
            for (k, v) in m {
                result.push_back((
                    expand_template_scoped(k, bindings, literals, hygiene_map, scope),
                    expand_template_scoped(v, bindings, literals, hygiene_map, scope),
                ));
            }
            Sexp::Map(result, None)
        }

        // Other literals: keep as-is
        other => other.clone(),
    }
}

/// ADR-097 A1: a multi-branch parameter slot is a list whose first member
/// is itself a paren list (the empty table `()` included).
fn is_branch_template(slot: &Sexp) -> bool {
    matches!(slot, Sexp::List(items, _) if matches!(items.front(), Some(Sexp::List(..))))
}

/// Expand one parameter table: names/`_`/patterns rename as binders, an
/// `&`-prefixed marker stays, and a `(name initform)` pair renames the
/// name while the initform expands as code.
fn expand_param_table(
    table: &Sexp,
    bindings: &[(String, Sexp)],
    literals: &[String],
    hygiene_map: &mut std::collections::HashMap<String, String>,
    scope: &mut Vec<String>,
) -> Sexp {
    let (items, is_vector) = match table {
        Sexp::List(items, _) => (items, false),
        Sexp::Vector(items, _) => (items, true),
        other => return expand_template_scoped(other, bindings, literals, hygiene_map, scope),
    };
    let mut out = Vector::new();
    for item in items.iter() {
        match item {
            Sexp::Symbol(s, _) if s.starts_with('&') => out.push_back(item.clone()),
            Sexp::List(pair, _) if pair.len() == 2 => {
                let mut expanded = Vector::new();
                expanded.push_back(expand_binder(
                    &pair[0],
                    bindings,
                    literals,
                    hygiene_map,
                    scope,
                ));
                expanded.push_back(expand_template_scoped(
                    &pair[1],
                    bindings,
                    literals,
                    hygiene_map,
                    scope,
                ));
                out.push_back(Sexp::List(expanded, None));
            }
            other => out.push_back(expand_binder(other, bindings, literals, hygiene_map, scope)),
        }
    }
    if is_vector {
        Sexp::Vector(out, None)
    } else {
        Sexp::List(out, None)
    }
}

/// One `(params body…)` branch: the table binds inside the branch only.
fn expand_branch(
    branch: &Sexp,
    bindings: &[(String, Sexp)],
    literals: &[String],
    hygiene_map: &mut std::collections::HashMap<String, String>,
    outer: &[String],
) -> Sexp {
    let Sexp::List(parts, _) = branch else {
        return expand_template_scoped(
            branch,
            bindings,
            literals,
            hygiene_map,
            &mut outer.to_vec(),
        );
    };
    if parts.is_empty() {
        return branch.clone();
    }
    let mut inner = outer.to_vec();
    let mut out = Vector::new();
    out.push_back(expand_param_table(
        &parts[0],
        bindings,
        literals,
        hygiene_map,
        &mut inner,
    ));
    for item in parts.iter().skip(1) {
        out.push_back(expand_template_scoped(
            item,
            bindings,
            literals,
            hygiene_map,
            &mut inner,
        ));
    }
    Sexp::List(out, None)
}

/// ADR-096 S5: a paired binding section `((name init) …)` — the name is a
/// binder, the init is code. Any other shape expands as plain data.
fn expand_paired_bindings(
    section: &Sexp,
    bindings: &[(String, Sexp)],
    literals: &[String],
    hygiene_map: &mut std::collections::HashMap<String, String>,
    scope: &mut Vec<String>,
) -> Sexp {
    let Sexp::List(pairs, _) = section else {
        return expand_template_scoped(section, bindings, literals, hygiene_map, scope);
    };
    let mut out = Vector::new();
    for pair in pairs.iter() {
        let Sexp::List(members, _) = pair else {
            out.push_back(expand_template_scoped(
                pair,
                bindings,
                literals,
                hygiene_map,
                scope,
            ));
            continue;
        };
        if members.len() != 2 {
            out.push_back(expand_template_scoped(
                pair,
                bindings,
                literals,
                hygiene_map,
                scope,
            ));
            continue;
        }
        let mut expanded = Vector::new();
        expanded.push_back(expand_binder(
            &members[0],
            bindings,
            literals,
            hygiene_map,
            scope,
        ));
        expanded.push_back(expand_template_scoped(
            &members[1],
            bindings,
            literals,
            hygiene_map,
            scope,
        ));
        out.push_back(Sexp::List(expanded, None));
    }
    Sexp::List(out, None)
}

/// Introduce the flet/labels spec names into `scope` (no body expansion).
fn introduce_spec_names(
    specs: &Sexp,
    bindings: &[(String, Sexp)],
    literals: &[String],
    hygiene_map: &mut std::collections::HashMap<String, String>,
    scope: &mut Vec<String>,
) {
    let Sexp::List(items, _) = specs else {
        return;
    };
    for spec in items.iter() {
        if let Sexp::List(parts, _) = spec {
            if let Some(name) = parts.front() {
                expand_binder(name, bindings, literals, hygiene_map, scope);
            }
        }
    }
}

/// One `(name params-or-branches body…)` flet/labels spec.
fn expand_local_fn_spec(
    spec: &Sexp,
    bindings: &[(String, Sexp)],
    literals: &[String],
    hygiene_map: &mut std::collections::HashMap<String, String>,
    outer: &[String],
) -> Sexp {
    let Sexp::List(parts, _) = spec else {
        return expand_template_scoped(spec, bindings, literals, hygiene_map, &mut outer.to_vec());
    };
    if parts.len() < 2 {
        return spec.clone();
    }
    let mut inner = outer.to_vec();
    let mut out = Vector::new();
    out.push_back(expand_binder(
        &parts[0],
        bindings,
        literals,
        hygiene_map,
        &mut inner,
    ));
    if is_branch_template(&parts[1]) {
        for branch in parts.iter().skip(1) {
            out.push_back(expand_branch(
                branch,
                bindings,
                literals,
                hygiene_map,
                &inner,
            ));
        }
    } else {
        out.push_back(expand_param_table(
            &parts[1],
            bindings,
            literals,
            hygiene_map,
            &mut inner,
        ));
        for item in parts.iter().skip(2) {
            out.push_back(expand_template_scoped(
                item,
                bindings,
                literals,
                hygiene_map,
                &mut inner,
            ));
        }
    }
    Sexp::List(out, None)
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::builtins;
    use crate::context::EvalContext;
    use crate::env::Env;
    use std::sync::Arc;

    fn make_ctx() -> EvalContext {
        let env = Gc::new(Env::new(None));
        builtins::setup_env(&env);
        let ctx = EvalContext::new(env);
        crate::prelude_artifact::install(&ctx).expect("install prelude");
        ctx
    }

    #[test]
    fn test_value_to_sexp_roundtrip() {
        let v = Value::from_spine(Arc::new(im::vector![
            Value::Integer(1),
            Value::Integer(2),
            Value::Integer(3),
        ]));
        let s = value_to_sexp(&v).unwrap();
        assert_eq!(
            s,
            Sexp::List(
                im::vector![
                    Sexp::Integer(1, None),
                    Sexp::Integer(2, None),
                    Sexp::Integer(3, None),
                ],
                None
            )
        );
    }

    #[test]
    fn test_value_to_sexp_function_error() {
        let f = Value::Function(Gc::new(crate::value::Function {
            params: im::vector![],
            rest_param: None,
            body: Sexp::Nil,
            env: Gc::new(Env::new(None)),
            compiled: None,
            doc: Default::default(),
            definition_site: Default::default(),
        }));
        assert!(value_to_sexp(&f).is_err());
    }

    #[test]
    fn test_apply_macro() {
        let m = Gc::new(Macro {
            name: "test-macro".into(),
            params: im::vector!["x".into()],
            rest_param: None,
            body: Sexp::Symbol("x".into(), None),
            env: Gc::new(Env::new(None)),
            compiled: None,
            doc: Default::default(),
        });

        let ctx = make_ctx();
        let args = [Sexp::Integer(42, None)];
        let result = apply_macro(&m, &args, &ctx.env, &ctx).unwrap();
        assert_eq!(result, Sexp::Integer(42, None));
    }
    #[test]
    fn test_syntax_rules_swap() {
        let rules =
            read("(syntax-rules () ((swap! a b) (let ((tmp a)) (do (set! a b) (set! b tmp)))))");
        let args = read("x y");
        let expanded = expand_syntax_rules(&rules[0], &args).unwrap();
        let Sexp::List(items, _) = &expanded else {
            panic!("expected expanded list, got {expanded}");
        };
        assert_eq!(items[0], Sexp::Symbol("let".into(), None));
        let Sexp::List(pairs, _) = &items[1] else {
            panic!("expected paired bindings, got {}", items[1]);
        };
        let Sexp::List(pair, _) = &pairs[0] else {
            panic!("expected a binding pair, got {}", pairs[0]);
        };
        assert_eq!(pair[1], Sexp::Symbol("x".into(), None));
        // Local variable tmp is hygienically renamed.
        let renamed_tmp = pair[0].to_string();
        assert!(renamed_tmp.starts_with("tmp__hyg_"), "got {renamed_tmp}");
        // Body reference to the introduced binder renames consistently,
        // while free references (set!) stay untouched. The body rides a
        // `do` form, so the second set! is the renamed-binder use.
        let Sexp::List(do_forms, _) = &items[2] else {
            panic!("expected the body form, got {}", items[2]);
        };
        let body = do_forms[2].to_string();
        let binder = renamed_tmp
            .trim_matches(|c| c == '(' || c == ')')
            .to_string();
        assert!(body.starts_with("(set! y "), "body was {body:?}");
        assert!(body.ends_with(&format!("{binder})")), "body was {body:?}");
    }

    fn read(src: &str) -> Vec<Sexp> {
        crate::reader::reader::read_program(src).expect("read test program")
    }

    fn eval_all(ctx: &EvalContext, src: &str) -> crate::value::Value {
        let mut last = crate::value::Value::Nil;
        for form in read(src) {
            last = crate::eval::eval_in_context(&form, ctx).expect("eval test form");
        }
        last
    }

    #[test]
    fn test_syntax_rules_zero_argument_macro() {
        let ctx = make_ctx();
        let val = eval_all(
            &ctx,
            "(defmacro answer (syntax-rules () ((answer) 42)))(answer)",
        );
        assert_eq!(val, crate::value::Value::Integer(42));
    }

    #[test]
    fn test_syntax_rules_free_references_resolve() {
        // Templates keep free references (builtins, def-site helpers) intact:
        // the old renamer produced list__hyg_N / helper__hyg_N and failed.
        let ctx = make_ctx();
        let val = eval_all(
            &ctx,
            "(defun helper (v) (* v 2))
             (defmacro pair-with (syntax-rules () ((pair-with x) (list (helper x) x))))
             (pair-with 21)",
        );
        assert_eq!(
            val,
            crate::value::Value::from_spine(Arc::new(im::vector![
                crate::value::Value::Integer(42),
                crate::value::Value::Integer(21),
            ]))
        );
    }

    #[test]
    fn test_syntax_rules_ellipsis_varargs() {
        let ctx = make_ctx();
        // Trailing ellipsis: prefix binds, rest collects every element.
        let val = eval_all(
            &ctx,
            "(defmacro mylist (syntax-rules () ((mylist head rest ...) (list head rest ...))))
             (mylist 1 2 3)",
        );
        assert_eq!(
            val,
            crate::value::Value::from_spine(Arc::new(im::vector![
                crate::value::Value::Integer(1),
                crate::value::Value::Integer(2),
                crate::value::Value::Integer(3),
            ]))
        );
    }

    #[test]
    fn test_syntax_rules_repeated_pattern_var_constrains() {
        // Outside an ellipsis, a repeated pattern variable is an equality
        // constraint: (eq2 5 5) matches, (eq2 5 6) must not.
        let ctx = make_ctx();
        let val = eval_all(
            &ctx,
            "(defmacro eq2 (syntax-rules () ((eq2 x x) 'same)))(eq2 5 5)",
        );
        assert_eq!(val, crate::value::Value::Symbol("same".into()));

        let ctx = make_ctx();
        let forms = read("(defmacro eq2 (syntax-rules () ((eq2 x x) 'same)))(eq2 5 6)");
        crate::eval::eval_in_context(&forms[0], &ctx).expect("define eq2");
        let err = crate::eval::eval_in_context(&forms[1], &ctx)
            .err()
            .expect("(eq2 5 6) must not match");
        assert!(format!("{err}").contains("no matching syntax-rules clause"));
    }

    #[test]
    fn test_syntax_rules_ellipsis_splices_caller_data_verbatim() {
        // The repeated segment is matched caller data: it keeps its own
        // spelling, even when it collides with the pattern variable's
        // name. Re-walking it with the bindings in scope substituted the
        // caller's x with the bound value.
        let rules = read("(syntax-rules () ((m x rest ...) (list x rest ...)))");
        let args = read("1 (fn (x) (* x x))");
        let expanded = expand_syntax_rules(&rules[0], &args).unwrap();
        assert_eq!(expanded.to_string(), "(list 1 (fn (x) (* x x)))");
    }
}

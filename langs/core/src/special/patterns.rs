//! Destructuring patterns and multi-arity dispatch synthesis.
//!
//! One desugar contract, pinned by `multi_arity_contract.rs` and
//! `destructuring_contract.rs`, implemented on all three semantic faces
//! (Rust special forms here; `evaluator.zio` and `compiler.zio` carry the
//! same generated shapes). The dispatcher and the extraction bindings are
//! manufactured code: every generated name uses the reserved `%` prefix,
//! and dispatch reads the base-env primitives `count`/`=`/`>=`/`get`/
//! `slice`/`into`/`vector`/`error!` — rebinding those names is outside
//! the contract.

use im::Vector;

use crate::env::Env;
use crate::error::EvalError;
use crate::gc::Gc;
use crate::sexp::Sexp;
use crate::value::{Function, Value};

/// The dispatcher's variadic accumulator and the generated-name prefix.
/// `%`-prefixed names are reserved for manufactured code.
const ARGS: &str = "%args";
const PREFIX: &str = "%";

// ── shape predicates ───────────────────────────────────────────────

fn sym(name: &str) -> Sexp {
    Sexp::Symbol(name.to_string(), None)
}

fn list(items: Vec<Sexp>) -> Sexp {
    Sexp::List(items.into_iter().collect(), None)
}

fn is_sequential(s: &Sexp) -> bool {
    matches!(s, Sexp::Vector(..) | Sexp::List(..))
}

/// Multi-clause detection shared by `fn` and `defn`: the params slot is a
/// *list* whose first element is itself sequential. `(fn (a b) …)` (list
/// params, symbol head) stays single-arity; `(fn ([x] A))` is one clause.
pub fn is_clause_list(s: &Sexp) -> bool {
    match s {
        Sexp::List(items, _) => matches!(items.front(), Some(first) if is_sequential(first)),
        _ => false,
    }
}

/// A destructuring pattern: vector or map in a binding/param slot.
/// Symbols bind directly; everything else is an error.
fn is_pattern(s: &Sexp) -> bool {
    matches!(s, Sexp::Vector(..) | Sexp::Map(..))
}

// ── manufactured forms ─────────────────────────────────────────────

fn call(name: &str, args: Vec<Sexp>) -> Sexp {
    let mut items = vec![sym(name)];
    items.extend(args);
    list(items)
}

fn get_form(coll: &str, index: i64) -> Sexp {
    call("get", vec![sym(coll), Sexp::Integer(index, None)])
}

fn count_form(coll: &str) -> Sexp {
    call("count", vec![sym(coll)])
}

fn eq_count_form(coll: &str, n: usize) -> Sexp {
    call("=", vec![count_form(coll), Sexp::Integer(n as i64, None)])
}

fn ge_count_form(coll: &str, n: usize) -> Sexp {
    call(">=", vec![count_form(coll), Sexp::Integer(n as i64, None)])
}

/// `(apply list (slice coll n (count coll)))` — the remaining tail as a
/// list, matching the `& rest` binding shape of `fn`/`defn`. (`into`
/// needs a real list target; an empty-list literal reads as `nil` on
/// every face.)
fn tail_as_list_form(coll: &str, n: usize) -> Sexp {
    call(
        "apply",
        vec![
            sym("list"),
            call(
                "slice",
                vec![sym(coll), Sexp::Integer(n as i64, None), count_form(coll)],
            ),
        ],
    )
}

/// `(error! (quote no-matching-arity) <expected-arity-vector> (count %args))`.
fn no_match_form(expected: &[usize]) -> Sexp {
    let mut vector_call = vec![sym("vector")];
    vector_call.extend(expected.iter().map(|n| Sexp::Integer(*n as i64, None)));
    call(
        "error!",
        vec![
            list(vec![sym("quote"), sym("no-matching-arity")]),
            list(vector_call),
            count_form(ARGS),
        ],
    )
}

// ── pattern expansion ──────────────────────────────────────────────

struct Temps {
    next: usize,
}

impl Temps {
    fn new() -> Self {
        Temps { next: 0 }
    }
    fn fresh(&mut self) -> String {
        let name = format!("{PREFIX}t{}", self.next);
        self.next += 1;
        name
    }
}

type Pairs = Vec<(String, Sexp)>;

/// Expand one destructuring `pattern` bound to the value of `temp`.
/// Emits flat sequential (name, init) pairs into `pairs`.
fn destructure(
    pattern: &Sexp,
    temp: &str,
    pairs: &mut Pairs,
    temps: &mut Temps,
) -> Result<(), EvalError> {
    match pattern {
        Sexp::Symbol(s, _) => {
            pairs.push((s.clone(), sym(temp)));
            Ok(())
        }
        Sexp::Vector(items, _) => destructure_vector(items, temp, pairs, temps),
        Sexp::Map(map, _) => destructure_map(map, temp, pairs),
        other => Err(EvalError::invalid_form(format!(
            "destructuring pattern must be a symbol, vector, or map, got {}",
            other.kind()
        ))),
    }
}

/// Bind `pattern` to `init` (an already-built form). Nested patterns get
/// their own temp bound to `init` first.
fn bind_element(
    pattern: &Sexp,
    init: Sexp,
    pairs: &mut Pairs,
    temps: &mut Temps,
) -> Result<(), EvalError> {
    match pattern {
        Sexp::Symbol(s, _) => {
            pairs.push((s.clone(), init));
            Ok(())
        }
        Sexp::Vector(..) | Sexp::Map(..) => {
            let nested = temps.fresh();
            pairs.push((nested.clone(), init));
            destructure(pattern, &nested, pairs, temps)
        }
        other => Err(EvalError::invalid_form(format!(
            "destructuring pattern must be a symbol, vector, or map, got {}",
            other.kind()
        ))),
    }
}

fn destructure_vector(
    items: &Vector<Sexp>,
    temp: &str,
    pairs: &mut Pairs,
    temps: &mut Temps,
) -> Result<(), EvalError> {
    let mut fixed: Vec<&Sexp> = Vec::new();
    let mut rest: Option<&Sexp> = None;
    let mut as_name: Option<&Sexp> = None;
    let mut iter = items.iter();
    while let Some(item) = iter.next() {
        match item {
            Sexp::Symbol(s, _) if s == "&" => {
                let next = iter.next().ok_or_else(|| {
                    EvalError::invalid_form("vector destructuring & requires a rest pattern")
                })?;
                rest = Some(next);
            }
            Sexp::Keyword(k, _) if k == "as" => {
                let next = iter.next().ok_or_else(|| {
                    EvalError::invalid_form("vector destructuring :as requires a symbol")
                })?;
                match next {
                    Sexp::Symbol(..) => as_name = Some(next),
                    other => {
                        return Err(EvalError::invalid_form(format!(
                            "vector destructuring :as must bind a symbol, got {}",
                            other.kind()
                        )));
                    }
                }
            }
            Sexp::Keyword(k, _) => {
                return Err(EvalError::invalid_form(format!(
                    "vector destructuring only supports & rest and :as, got :{k}"
                )));
            }
            other if rest.is_some() => {
                return Err(EvalError::invalid_form(format!(
                    "vector destructuring has an unexpected element after the rest pattern, got {}",
                    other.kind()
                )));
            }
            other => fixed.push(other),
        }
    }
    let n_fixed = fixed.len();
    for (i, f) in fixed.iter().enumerate() {
        bind_element(f, get_form(temp, i as i64), pairs, temps)?;
    }
    if let Some(rest_pattern) = rest {
        bind_element(rest_pattern, tail_as_list_form(temp, n_fixed), pairs, temps)?;
    }
    if let Some(Sexp::Symbol(s, _)) = as_name {
        pairs.push((s.clone(), sym(temp)));
    }
    Ok(())
}

fn destructure_map(
    map: &im::HashMap<Sexp, Sexp>,
    temp: &str,
    pairs: &mut Pairs,
) -> Result<(), EvalError> {
    // Deterministic emission order: :keys first (in the order its vector
    // lists the names), then :as. Iterate the map's keys sorted by their
    // keyword text so the pair order cannot drift with hash order.
    let mut keys: Vec<&Sexp> = map.keys().collect();
    keys.sort_by(|a, b| format!("{a}").cmp(&format!("{b}")));
    let mut as_name: Option<&Sexp> = None;
    let mut key_names: Vec<&Sexp> = Vec::new();
    for key in keys {
        match key {
            Sexp::Keyword(k, _) if k == "keys" => match map.get(key) {
                Some(Sexp::Vector(names, _)) => {
                    for name in names.iter() {
                        match name {
                            Sexp::Symbol(..) => key_names.push(name),
                            other => {
                                return Err(EvalError::invalid_form(format!(
                                    "map destructuring :keys entries must be symbols, got {}",
                                    other.kind()
                                )));
                            }
                        }
                    }
                }
                Some(other) => {
                    return Err(EvalError::invalid_form(format!(
                        "map destructuring :keys must be a vector, got {}",
                        other.kind()
                    )));
                }
                None => {
                    return Err(EvalError::invalid_form(
                        "map destructuring :keys requires a vector",
                    ));
                }
            },
            Sexp::Keyword(k, _) if k == "as" => as_name = map.get(key),
            Sexp::Keyword(k, _) if k == "strs" || k == "syms" || k == "or" => {
                return Err(EvalError::invalid_form(format!(
                    "map destructuring supports :keys and :as; :{k} is not supported yet"
                )));
            }
            other => {
                return Err(EvalError::invalid_form(format!(
                    "map destructuring keys must be :keys or :as, got {}",
                    other.kind()
                )));
            }
        }
    }
    // Missing keys bind nil (three-argument `get`), matching the map
    // semantics of Clojure-style destructuring; only vector patterns
    // refuse short collections.
    for name in &key_names {
        let Sexp::Symbol(s, _) = name else {
            continue;
        };
        pairs.push((
            s.clone(),
            call(
                "get",
                vec![sym(temp), Sexp::Keyword(s.to_string(), None), Sexp::Nil],
            ),
        ));
    }
    if let Some(Sexp::Symbol(s, _)) = as_name {
        pairs.push((s.clone(), sym(temp)));
    }
    Ok(())
}

/// Flat (name, init) pairs as a bindings vector, the shape `let` parses.
fn bindings_vector(pairs: Pairs) -> Sexp {
    let mut items = Vector::new();
    for (name, init) in pairs {
        items.push_back(sym(&name));
        items.push_back(init);
    }
    Sexp::Vector(items, None)
}

// ── fn parameter expansion ─────────────────────────────────────────

/// Parsed fn-style parameters with destructuring rewritten away.
pub struct FnParams {
    /// Fixed parameter symbols (patterns replaced by `%`-temps).
    pub params: Vector<String>,
    /// Rest parameter symbol, if the parameter list ends in `&`.
    pub rest_param: Option<String>,
    /// Extraction bindings when any parameter was a pattern; the caller
    /// wraps the body in `(let <these> body…)`.
    pub wrap: Option<Sexp>,
}

/// Parse fn/defn parameters, desugaring destructuring patterns exactly
/// like `let` bindings. Error messages for the symbol-only shapes are
/// byte-identical to `parse_params` (the strict parser `defmacro` and
/// `restart-case` still use).
pub fn expand_fn_params(param_sexp: &Sexp) -> Result<FnParams, EvalError> {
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
    let mut names: Vector<String> = Vector::new();
    let mut rest_param: Option<String> = None;
    let mut pairs: Pairs = Vec::new();
    let mut temps = Temps::new();
    let mut rest_seen = false;
    for item in items.iter() {
        match item {
            Sexp::Symbol(s, _) if s == "&" => {
                rest_seen = true;
            }
            Sexp::Symbol(s, _) => {
                // Same tolerance as the strict parser: every symbol after
                // `&` rewrites the rest parameter, so the last one wins.
                if rest_seen {
                    rest_param = Some(s.clone());
                } else {
                    names.push_back(s.clone());
                }
            }
            Sexp::Vector(..) | Sexp::Map(..) => {
                let temp = temps.fresh();
                if rest_seen {
                    rest_param = Some(temp.clone());
                } else {
                    names.push_back(temp.clone());
                }
                destructure(item, &temp, &mut pairs, &mut temps)?;
            }
            other => {
                return Err(EvalError::invalid_form(format!(
                    "param name must be a symbol, got {}",
                    other.kind()
                )));
            }
        }
    }
    let wrap = if pairs.is_empty() {
        None
    } else {
        Some(bindings_vector(pairs))
    };
    Ok(FnParams {
        params: names,
        rest_param,
        wrap,
    })
}

/// Compose a body (wrapping several forms in `do`, like the special
/// forms do) and prepend the destructuring extraction `let` when needed.
pub fn compose_body(wrap: &Option<Sexp>, body_forms: Vec<Sexp>) -> Result<Sexp, EvalError> {
    let body = match body_forms.len() {
        0 => Sexp::Nil,
        1 => body_forms.into_iter().next().unwrap(),
        _ => {
            let mut items = vec![sym("do")];
            items.extend(body_forms);
            list(items)
        }
    };
    Ok(match wrap {
        Some(pairs) => {
            let mut let_form = vec![sym("let"), pairs.clone()];
            let_form.push(body);
            list(let_form)
        }
        None => body,
    })
}

// ── multi-arity dispatcher ─────────────────────────────────────────

/// Build the multi-arity dispatcher function value from `fn`/`defn`
/// clauses. Each clause is `(params body…)`. Dispatch tries clauses in
/// source order; a fixed-arity clause matches `count == n`, a `& rest`
/// clause matches `count >= n`. Zero matches raise the `no-matching-arity`
/// condition carrying the expected arity vector and the actual count.
pub fn dispatcher_function(clauses: &[Sexp], env: &Gc<Env>) -> Result<Value, EvalError> {
    let mut cond_clauses: Vec<Sexp> = Vec::new();
    let mut expected: Vec<usize> = Vec::new();
    for clause in clauses {
        let items = match clause {
            Sexp::List(items, _) => items,
            other => {
                return Err(EvalError::invalid_form(format!(
                    "multi-arity clause must be a list, got {}",
                    other.kind()
                )));
            }
        };
        let first = items.front().ok_or_else(|| {
            EvalError::invalid_form("multi-arity clause requires a parameter vector")
        })?;
        let parsed = expand_fn_params(first)?;
        let body_forms: Vec<Sexp> = items.iter().skip(1).cloned().collect();
        let body = compose_body(&parsed.wrap, body_forms)?;
        let n = parsed.params.len();
        let mut fn_form = vec![sym("fn"), params_sexp(&parsed)];
        fn_form.push(body);
        // A rest clause receives its tail spread: `apply` over a vector
        // that appends the tail list after the fixed extractions, so the
        // clause's own `& rest` collects them exactly as a direct call
        // would. The two-argument `apply` shape keeps all three faces on
        // one generated form (the meta evaluator's apply takes (f coll)).
        let fixed_gets: Vec<Sexp> = (0..n).map(|i| get_form(ARGS, i as i64)).collect();
        let call_form = if parsed.rest_param.is_some() {
            list(vec![
                sym("apply"),
                list(fn_form),
                list(vec![
                    sym("into"),
                    list(vec![sym("vector")].into_iter().chain(fixed_gets).collect()),
                    tail_as_list_form(ARGS, n),
                ]),
            ])
        } else {
            let mut call = vec![list(fn_form)];
            call.extend(fixed_gets);
            list(call)
        };
        let test = if parsed.rest_param.is_some() {
            ge_count_form(ARGS, n)
        } else {
            eq_count_form(ARGS, n)
        };
        cond_clauses.push(list(vec![test, call_form]));
        expected.push(n);
    }
    cond_clauses.push(list(vec![sym("else"), no_match_form(&expected)]));
    let mut cond_form = vec![sym("cond")];
    cond_form.extend(cond_clauses);
    Ok(Value::Function(Gc::new(Function {
        params: Vector::new(),
        rest_param: Some(ARGS.to_string()),
        body: list(cond_form),
        env: env.clone(),
        compiled: None,
    })))
}

/// `[symbols…]` or `[symbols… & rest]` from parsed parameters.
fn params_sexp(parsed: &FnParams) -> Sexp {
    let mut items: Vector<Sexp> = parsed.params.iter().map(|p| sym(p)).collect();
    if let Some(rest) = &parsed.rest_param {
        items.push_back(sym("&"));
        items.push_back(sym(rest));
    }
    Sexp::Vector(items, None)
}

// ── let binding expansion ──────────────────────────────────────────

/// Whether any binding name slot is a destructuring pattern. Validation
/// errors (non-sequential, odd length) match `parse_bindings` exactly.
pub fn has_pattern_bindings(binding_sexp: &Sexp) -> Result<bool, EvalError> {
    let items = binding_items(binding_sexp)?;
    let mut has_pattern = false;
    for (i, item) in items.iter().enumerate() {
        if i % 2 == 0 {
            match item {
                Sexp::Symbol(..) => {}
                other if is_pattern(other) => has_pattern = true,
                other => {
                    return Err(EvalError::invalid_form(format!(
                        "binding name must be a symbol, got {}",
                        other.kind()
                    )));
                }
            }
        }
    }
    Ok(has_pattern)
}

fn binding_items(binding_sexp: &Sexp) -> Result<Vec<&Sexp>, EvalError> {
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
    if items.len() % 2 != 0 {
        return Err(EvalError::invalid_form(
            "bindings must have an even number of elements",
        ));
    }
    Ok(items)
}

/// Expand a `let`/`let*` binding vector into symbol-only pairs, leaving
/// the body untouched. The caller re-dispatches on the synthesized form;
/// the expanded bindings are plain symbols, so this terminates.
pub fn expand_let_form(binding_sexp: &Sexp, body: &[Sexp]) -> Result<Sexp, EvalError> {
    let items = binding_items(binding_sexp)?;
    let mut pairs: Pairs = Vec::new();
    let mut temps = Temps::new();
    let mut iter = items.iter();
    while let (Some(name_slot), Some(init)) = (iter.next(), iter.next()) {
        match name_slot {
            Sexp::Symbol(s, _) => pairs.push((s.clone(), (*init).clone())),
            pattern @ (Sexp::Vector(..) | Sexp::Map(..)) => {
                let temp = temps.fresh();
                pairs.push((temp.clone(), (*init).clone()));
                destructure(pattern, &temp, &mut pairs, &mut temps)?;
            }
            other => {
                return Err(EvalError::invalid_form(format!(
                    "binding name must be a symbol, got {}",
                    other.kind()
                )));
            }
        }
    }
    let mut let_form = vec![sym("let"), bindings_vector(pairs)];
    let_form.extend(body.iter().cloned());
    Ok(list(let_form))
}

// ── CL lambda-list (defun paren form, ADR-044 B3) ──────────────────

/// Parse a CL lambda-list — `(a b &optional (z 1) &rest r &key (k 42))` —
/// into the same `FnParams` shape as vector params: the required symbols
/// become fixed params, a synthetic `%args` rest captures everything
/// beyond them, and the wrap extracts optionals / keys / the named rest
/// from `%args` with plain `get` / `apply list` / `slice` forms. Destructuring
/// is a vector-form-only feature (ADR-044); paren params must be plain
/// symbols or `(name initform)` pairs under `&optional` / `&key`.
///
/// Semantics pinned here (CL, no supplied-p):
/// - an optional binds its initform only when the positional slot is
///   MISSING — `get` on a list returns an explicit nil, so `(f nil)`
///   binds nil, not the default;
/// - `&rest r` binds the whole tail after the optionals as a LIST;
/// - `&key` parses the same tail as keyword/value pairs — `r` (when
///   present) and the keys therefore see identical argument tails.
pub fn expand_lambda_list(param_sexp: &Sexp) -> Result<FnParams, EvalError> {
    let items = match param_sexp {
        Sexp::List(l, _) => l.clone(),
        other => {
            return Err(EvalError::invalid_form(format!(
                "defun paren params must be a list, got {}",
                other.kind()
            )));
        }
    };
    #[derive(PartialEq)]
    enum Section {
        Required,
        Optional,
        Rest,
        Key,
    }
    let mut section = Section::Required;
    let mut required: Vector<String> = Vector::new();
    let mut optionals: Vec<(String, Option<Sexp>)> = Vec::new();
    let mut rest_param: Option<String> = None;
    let mut keys: Vec<(String, Option<Sexp>)> = Vec::new();
    for item in items.iter() {
        match item {
            Sexp::Symbol(s, _) if s == "&optional" => section = Section::Optional,
            Sexp::Symbol(s, _) if s == "&rest" => section = Section::Rest,
            Sexp::Symbol(s, _) if s == "&key" => section = Section::Key,
            Sexp::Symbol(s, _) if s.starts_with('&') => {
                return Err(EvalError::invalid_form(format!(
                    "unknown lambda-list keyword {s} (supported: &optional &rest &key)"
                )));
            }
            Sexp::Symbol(s, _) => match section {
                Section::Required => required.push_back(s.clone()),
                Section::Optional => optionals.push((s.clone(), None)),
                Section::Rest => {
                    if rest_param.is_some() {
                        return Err(EvalError::invalid_form(
                            "lambda-list accepts at most one &rest parameter",
                        ));
                    }
                    rest_param = Some(s.clone());
                }
                Section::Key => keys.push((s.clone(), None)),
            },
            Sexp::List(l, _) => {
                let name = match l.get(0) {
                    Some(Sexp::Symbol(s, _)) => s.clone(),
                    _ => {
                        return Err(EvalError::invalid_form(
                            "lambda-list (name initform) requires a symbol name",
                        ));
                    }
                };
                let init = l.get(1).cloned();
                match section {
                    Section::Optional => optionals.push((name, init)),
                    Section::Key => keys.push((name, init)),
                    _ => {
                        return Err(EvalError::invalid_form(
                            "only &optional and &key accept (name initform)",
                        ));
                    }
                }
            }
            other => {
                return Err(EvalError::invalid_form(format!(
                    "lambda-list parameter must be a symbol or (name initform), got {}",
                    other.kind()
                )));
            }
        }
    }

    // Fixed params; the synthetic `%args` rest rides in `rest_param`
    // (the Function field layout takes fixed params and the rest name
    // separately — embedding `& %args` here would double-encode them
    // into the arity).
    let params = required;

    // The wrap: extraction bindings over %args, in dependency order.
    let mut pairs: Pairs = Vec::new();
    let sym = |name: &str| Sexp::Symbol(name.to_string(), None);
    let list1 = |head: &str, arg: Sexp| Sexp::List(Vector::from(vec![sym(head), arg]), None);
    for (index, (name, init)) in optionals.iter().enumerate() {
        let default = init.clone().unwrap_or(Sexp::Nil);
        pairs.push((
            name.clone(),
            Sexp::List(
                Vector::from(vec![
                    sym("get"),
                    sym("%args"),
                    Sexp::Integer(index as i64, None),
                    default,
                ]),
                None,
            ),
        ));
    }
    let tail_start = optionals.len() as i64;
    if rest_param.is_some() || !keys.is_empty() {
        pairs.push((
            "%tail".into(),
            Sexp::List(
                Vector::from(vec![
                    sym("apply"),
                    sym("list"),
                    Sexp::List(
                        Vector::from(vec![
                            sym("slice"),
                            sym("%args"),
                            Sexp::Integer(tail_start, None),
                            list1("count", sym("%args")),
                        ]),
                        None,
                    ),
                ]),
                None,
            ),
        ));
    }
    if !keys.is_empty() {
        pairs.push((
            "%keys".into(),
            Sexp::List(
                Vector::from(vec![sym("apply"), sym("hash-map"), sym("%tail")]),
                None,
            ),
        ));
    }
    if let Some(r) = &rest_param {
        pairs.push((r.clone(), sym("%tail")));
    }
    for (name, init) in &keys {
        let default = init.clone().unwrap_or(Sexp::Nil);
        pairs.push((
            name.clone(),
            Sexp::List(
                Vector::from(vec![
                    sym("get"),
                    sym("%keys"),
                    Sexp::Keyword(name.clone(), None),
                    default,
                ]),
                None,
            ),
        ));
    }
    // Fixed-arity guard: with no &rest and no &key, extra arguments are a
    // typed rejection (CL too-many-args), raised before the body runs.
    // ADR-044 L1 增补注: the condition name must be quoted — `error!`
    // evaluates it, and the dispatcher's no-matching-arity arm already
    // carries `(quote …)`; this arm must not diverge.
    if rest_param.is_none() && keys.is_empty() {
        pairs.push((
            "%arity-guard".into(),
            Sexp::List(
                Vector::from(vec![
                    sym("if"),
                    Sexp::List(
                        Vector::from(vec![
                            sym(">"),
                            list1("count", sym("%args")),
                            Sexp::Integer(optionals.len() as i64, None),
                        ]),
                        None,
                    ),
                    Sexp::List(
                        Vector::from(vec![
                            sym("error!"),
                            Sexp::List(
                                Vector::from(vec![sym("quote"), sym("too-many-args")]),
                                None,
                            ),
                            Sexp::Integer(optionals.len() as i64, None),
                            list1("count", sym("%args")),
                        ]),
                        None,
                    ),
                    Sexp::Nil,
                ]),
                None,
            ),
        ));
    }
    // Keyword guard (ADR-044 L1 增补注): every keyword argument in the
    // key region must be a declared key — an undeclared one is a typed
    // rejection (CL invalid-keyword-arg), raised before the body runs.
    // Previously an undeclared key silently bound nil. The scan starts at
    // the first non-positional argument (%args excludes the required
    // params, so optionals.len() is where the key region begins); a
    // keyword seen there that is not in the declared set fires the
    // condition with the offending keyword as payload.
    if !keys.is_empty() {
        let start = optionals.len() as i64;
        let undeclared = Sexp::List(
            Vector::from(vec![
                sym("error!"),
                Sexp::List(
                    Vector::from(vec![sym("quote"), sym("invalid-keyword-arg")]),
                    None,
                ),
                sym("k"),
            ]),
            None,
        );
        // (if (= k :k1) nil (if (= k :k2) nil …undeclared))
        let chain = keys.iter().rev().fold(undeclared, |acc, (name, _)| {
            Sexp::List(
                Vector::from(vec![
                    sym("if"),
                    Sexp::List(
                        Vector::from(vec![
                            sym("="),
                            sym("k"),
                            Sexp::Keyword(name.clone(), None),
                        ]),
                        None,
                    ),
                    Sexp::Nil,
                    acc,
                ]),
                None,
            )
        });
        pairs.push((
            "%kw-guard".into(),
            Sexp::List(
                Vector::from(vec![
                    sym("do"),
                    Sexp::List(
                        Vector::from(vec![
                            sym("loop"),
                            Sexp::Vector(
                                Vector::from(vec![sym("i"), Sexp::Integer(start, None)]),
                                None,
                            ),
                            Sexp::List(
                                Vector::from(vec![
                                    sym("if"),
                                    Sexp::List(
                                        Vector::from(vec![
                                            sym("<"),
                                            sym("i"),
                                            list1("count", sym("%args")),
                                        ]),
                                        None,
                                    ),
                                    Sexp::List(
                                        Vector::from(vec![
                                            sym("do"),
                                            Sexp::List(
                                                Vector::from(vec![
                                                    sym("let"),
                                                    Sexp::Vector(
                                                        Vector::from(vec![
                                                            sym("k"),
                                                            Sexp::List(
                                                                Vector::from(vec![
                                                                    sym("nth"),
                                                                    sym("%args"),
                                                                    sym("i"),
                                                                ]),
                                                                None,
                                                            ),
                                                        ]),
                                                        None,
                                                    ),
                                                    Sexp::List(
                                                        Vector::from(vec![
                                                            sym("if"),
                                                            Sexp::List(
                                                                Vector::from(vec![
                                                                    sym("keyword?"),
                                                                    sym("k"),
                                                                ]),
                                                                None,
                                                            ),
                                                            chain,
                                                            Sexp::Nil,
                                                        ]),
                                                        None,
                                                    ),
                                                ]),
                                                None,
                                            ),
                                            Sexp::List(
                                                Vector::from(vec![
                                                    sym("recur"),
                                                    Sexp::List(
                                                        Vector::from(vec![
                                                            sym("+"),
                                                            sym("i"),
                                                            Sexp::Integer(1, None),
                                                        ]),
                                                        None,
                                                    ),
                                                ]),
                                                None,
                                            ),
                                        ]),
                                        None,
                                    ),
                                    Sexp::Nil,
                                ]),
                                None,
                            ),
                        ]),
                        None,
                    ),
                    Sexp::Nil,
                ]),
                None,
            ),
        ));
    }
    let wrap = if pairs.is_empty() {
        None
    } else {
        Some(bindings_vector(pairs))
    };
    Ok(FnParams {
        params,
        rest_param: Some("%args".into()),
        wrap,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builtins;
    use crate::context::EvalContext;
    use crate::eval;
    use crate::testing::{test_read_tokens, test_tokenize};

    fn make_ctx() -> EvalContext {
        let env = Gc::new(Env::new(None));
        builtins::setup_env(&env);
        EvalContext::new(env)
    }

    fn parse(s: &str) -> Sexp {
        let tokens = test_tokenize(s);
        let mut tokens = tokens.into_iter().peekable();
        let (sexp, _) = test_read_tokens(&mut tokens).unwrap();
        sexp
    }

    fn run(src: &str) -> Result<Value, EvalError> {
        let ctx = make_ctx();
        let forms = crate::reader::reader::read_program_with_source(src, crate::span::SourceId(0))
            .map_err(|e| EvalError::custom(format!("{e}")))?;
        let mut last = Value::Nil;
        for form in &forms {
            last = eval::eval(form, &ctx)?;
        }
        Ok(last)
    }

    #[test]
    fn test_let_vector_destructure() {
        assert_eq!(
            run("(let [[a b] [1 2]] (+ a b))").unwrap(),
            Value::Integer(3)
        );
    }

    #[test]
    fn test_let_rest_and_as() {
        assert_eq!(
            run("(let [[a & c :as all] [1 2 3 4]] (get c 0))").unwrap(),
            Value::Integer(2)
        );
    }

    #[test]
    fn test_let_map_keys() {
        assert_eq!(
            run("(let [{:keys [x]} {:x 1}] x)").unwrap(),
            Value::Integer(1)
        );
    }

    #[test]
    fn test_recur_shape_replica() {
        // The exact loop/recur shape of compiler.zio's zc-map-destructure
        // (a defn whose loop recur carries an inner loop as an argument,
        // reached through let/cond chains). This runs on the same face the
        // bootstrap compiler executes on.
        let src = r#"(do (defn bind2 [pairs target init] (vector-conj (vector-conj pairs target) init)) (defn require2 [ok msg] (if ok true (error! (quote probe) msg))) (defn md [x temp pairs] (loop [ks (keys x) i 0 p pairs] (if (= i (count ks)) p (let [k (get ks i)] (cond ((= k :keys) (let [names (get x k)] (require2 (vector? names) "keys must be a vector") (recur ks (+ i 1) (loop [j 0 pp p] (if (= j (count names)) pp (let [nm (get names j)] (require2 (symbol? nm) "keys entries must be symbols") (recur (+ j 1) (bind2 pp nm (list (symbol "get") temp (keyword (str nm)) nil))))))))) (else p)))))) (md (quote {:keys [a b]}) "%t0" []))"#;
        let value = run(src).unwrap();
        let pairs = match value {
            Value::Vector(items) => items,
            other => panic!("expected vector, got {other}"),
        };
        assert_eq!(pairs.len(), 4);
    }
}

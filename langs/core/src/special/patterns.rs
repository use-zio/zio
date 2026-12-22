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

fn function_ref(name: &str) -> Sexp {
    list(vec![sym("function"), sym(name)])
}

fn list(items: Vec<Sexp>) -> Sexp {
    Sexp::List(items.into_iter().collect(), None)
}

/// Branch-form detection (ADR-097 决定 1): the parameter position is a
/// list whose first item is itself a parenthesized list — an empty `()`
/// counts as the marker. `(x y)` (symbol head) and `([x y] z)` (vector
/// head) are single parameter tables; `P = ()` has no head and is the
/// single zero-parameter table.
///
/// The reader reads both `()` and `nil` as [`Sexp::Nil`], so a
/// macro-built empty table (a `(list)` value round-tripped through
/// `value_to_sexp`) arrives as `Sexp::Nil` in either position; it is the
/// same empty paren table.
pub fn is_branch_form(s: &Sexp) -> bool {
    match s {
        Sexp::List(items, _) => matches!(items.front(), Some(Sexp::List(..) | Sexp::Nil)),
        _ => false,
    }
}

/// A destructuring pattern: vector or map in a binding/param slot.
/// Symbols bind directly; everything else is an error.
pub fn is_pattern(s: &Sexp) -> bool {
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
/// list, matching the `&rest` binding shape of `fn`/`defun`. (`into`
/// needs a real list target; an empty-list literal reads as `nil` on
/// every face.)
fn tail_as_list_form(coll: &str, n: usize) -> Sexp {
    call(
        "apply",
        vec![
            function_ref("list"),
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
        "error",
        vec![
            list(vec![sym("quote"), sym("no-matching-arity")]),
            list(vector_call),
            count_form(ARGS),
        ],
    )
}

// ── pattern expansion ──────────────────────────────────────────────

pub(crate) struct Temps {
    next: usize,
}

impl Temps {
    pub(crate) fn new() -> Self {
        Temps { next: 0 }
    }
    pub(crate) fn fresh(&mut self) -> String {
        let name = format!("{PREFIX}t{}", self.next);
        self.next += 1;
        name
    }
}

pub(crate) type Pairs = Vec<(String, Sexp)>;

/// Expand one destructuring `pattern` bound to the value of `temp`.
/// Emits flat sequential (name, init) pairs into `pairs`. Used both by
/// the sequential `let*` desugar and by parallel `let`'s second phase
/// (ADR-051): a symbol slot binds the temp's value, a pattern slot
/// emits its extraction pairs.
pub(crate) fn destructure(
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
            Sexp::Symbol(s, _) if s == "&rest" => {
                if rest.is_some() {
                    return Err(EvalError::invalid_form(
                        "vector destructuring accepts only one &rest marker",
                    ));
                }
                let next = iter.next().ok_or_else(|| {
                    EvalError::invalid_form("vector destructuring &rest requires a rest pattern")
                })?;
                rest = Some(next);
            }
            Sexp::Symbol(s, _) if s == "&" => {
                return Err(EvalError::invalid_form(
                    "the bare & rest marker is retired in vector destructuring: write &rest name",
                ));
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
                    "vector destructuring only supports &rest and :as, got :{k}"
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
    entries: &Vector<(Sexp, Sexp)>,
    temp: &str,
    pairs: &mut Pairs,
) -> Result<(), EvalError> {
    // Preserve map destructuring semantics while accepting ordered pairs:
    // iterate sorted by key text for deterministic emission (:keys then :as).
    let mut indexed: Vec<(&Sexp, &Sexp)> = entries.iter().map(|(k, v)| (k, v)).collect();
    indexed.sort_by(|(a, _), (b, _)| format!("{a}").cmp(&format!("{b}")));
    let mut as_name: Option<&Sexp> = None;
    let mut key_names: Vec<&Sexp> = Vec::new();
    for (key, val) in indexed {
        match key {
            Sexp::Keyword(k, _) if k == "keys" => match val {
                Sexp::Vector(names, _) => {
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
                other => {
                    return Err(EvalError::invalid_form(format!(
                        "map destructuring :keys must be a vector, got {}",
                        other.kind()
                    )));
                }
            },
            Sexp::Keyword(k, _) if k == "as" => as_name = Some(val),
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

/// A paired binding section `((name init) …)` — the shape `let`/`let*`
/// read (ADR-096 决定 5), and the shape manufactured extraction wraps
/// emit into their generated `let*`.
fn bindings_section(pairs: Pairs) -> Sexp {
    let mut items: Vector<Sexp> = Vector::new();
    for (name, init) in pairs {
        items.push_back(list(vec![sym(&name), init]));
    }
    Sexp::List(items, None)
}

// ── parameter tables (ADR-096 S3 / ADR-097 A) ─────────────────────

/// Parsed function parameters with destructuring rewritten away.
pub struct FnParams {
    /// Fixed parameter symbols (patterns replaced by `%`-temps).
    pub params: Vector<String>,
    /// The function's rest slot: the user's `&rest` name on a plain fixed
    /// table, or the synthetic `%args` accumulator when the CL
    /// lambda-list form extracts optionals or keys.
    pub rest_param: Option<String>,
    /// Extraction bindings when a parameter was a pattern or the table
    /// carries optionals/keys; the caller wraps the body in
    /// `(let* <these> body…)`.
    pub wrap: Option<Sexp>,
}

fn branch_marker_rejected(marker: &str) -> EvalError {
    EvalError::invalid_form(format!(
        "multi-branch parameter tables do not accept {marker} (single parameter table only)"
    ))
}

/// Parse one parenthesized parameter table (ADR-096 决定 3 / ADR-097 A2).
///
/// The carrier is always a paren list; a vector parameter table is
/// retired. `branch` selects the multi-branch rules: only required
/// patterns plus at most one `&rest`, with `&optional`/`&key` rejected at
/// definition time (ADR-097 A5). The single-table form also reads the CL
/// lambda-list markers with their ordered, lazy initforms (R-CALL-07).
pub fn parse_param_table(param_sexp: &Sexp, branch: bool) -> Result<FnParams, EvalError> {
    let items = match param_sexp {
        Sexp::List(items, _) => items,
        // `()` reads as Nil, and so does a macro-built empty table.
        Sexp::Nil => {
            return Ok(FnParams {
                params: Vector::new(),
                rest_param: None,
                wrap: None,
            });
        }
        other => {
            return Err(EvalError::invalid_form(format!(
                "a parameter table must be a parenthesized list (…), got {}",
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
    let mut params: Vector<String> = Vector::new();
    let mut pairs: Pairs = Vec::new();
    let mut temps = Temps::new();
    let mut optionals: Vec<(String, Option<Sexp>)> = Vec::new();
    let mut rest: Option<String> = None;
    let mut keys: Vec<(String, Option<Sexp>)> = Vec::new();
    let mut optional_marker = false;
    let mut rest_marker = false;
    let mut key_marker = false;
    for item in items.iter() {
        match item {
            Sexp::Symbol(s, _) if s == "&optional" => {
                if branch {
                    return Err(branch_marker_rejected(s));
                }
                if key_marker {
                    return Err(EvalError::invalid_form(
                        "&optional and &key cannot be combined in the same parameter list",
                    ));
                }
                if optional_marker || rest_marker {
                    return Err(EvalError::invalid_form(
                        "&optional is repeated or out of order",
                    ));
                }
                optional_marker = true;
                section = Section::Optional;
            }
            Sexp::Symbol(s, _) if s == "&rest" => {
                if rest_marker || key_marker {
                    return Err(at_most_one_rest());
                }
                rest_marker = true;
                section = Section::Rest;
            }
            Sexp::Symbol(s, _) if s == "&key" => {
                if branch {
                    return Err(branch_marker_rejected(s));
                }
                if optional_marker {
                    return Err(EvalError::invalid_form(
                        "&optional and &key cannot be combined in the same parameter list",
                    ));
                }
                if key_marker {
                    return Err(EvalError::invalid_form("&key may appear only once"));
                }
                key_marker = true;
                section = Section::Key;
            }
            Sexp::Symbol(s, _) if s == "&" => {
                return Err(EvalError::invalid_form(
                    "the bare & rest marker is retired (ADR-096 S3): write &rest name",
                ));
            }
            Sexp::Symbol(s, _) if s.starts_with('&') => {
                return Err(EvalError::invalid_form(format!(
                    "unknown lambda-list keyword {s} (supported: &optional &rest &key)"
                )));
            }
            Sexp::Symbol(s, _) => match section {
                Section::Required => {
                    // `_` is the ignore position: bind a private temp so an
                    // outer `_` value binding is neither read nor shadowed.
                    if s == "_" {
                        params.push_back(temps.fresh());
                    } else {
                        params.push_back(s.clone());
                    }
                }
                Section::Optional => {
                    let name = if s == "_" { temps.fresh() } else { s.clone() };
                    optionals.push((name, None));
                }
                Section::Rest => {
                    if rest.is_some() {
                        return Err(at_most_one_rest());
                    }
                    rest = Some(if s == "_" { temps.fresh() } else { s.clone() });
                }
                Section::Key => {
                    let name = if s == "_" { temps.fresh() } else { s.clone() };
                    keys.push((name, None));
                }
            },
            Sexp::Vector(..) | Sexp::Map(..) if section == Section::Required => {
                // Required slots are ordinary patterns (R-CALL-05 决定 2):
                // a `[…]`/`{…}` destructures its positional argument.
                let temp = temps.fresh();
                params.push_back(temp.clone());
                destructure(item, &temp, &mut pairs, &mut temps)?;
            }
            Sexp::Vector(..) | Sexp::Map(..) => {
                return Err(EvalError::invalid_form(
                    "&optional/&rest/&key items accept a name, not a destructuring pattern",
                ));
            }
            Sexp::List(l, _) => {
                if l.len() > 2 {
                    return Err(EvalError::invalid_form(
                        "lambda-list (name initform) takes a name and at most one initform",
                    ));
                }
                let name = match l.get(0) {
                    Some(Sexp::Symbol(s, _)) if s == "_" => temps.fresh(),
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
                    "param name must be a symbol or a [..]/{{..}} pattern, got {}",
                    other.kind()
                )));
            }
        }
    }
    if rest_marker && rest.is_none() {
        return Err(EvalError::invalid_form("&rest requires a binding name"));
    }
    // A plain fixed table: positional binding, a named `&rest` (if any)
    // collecting the tail.
    if optionals.is_empty() && keys.is_empty() {
        return Ok(FnParams {
            params,
            rest_param: rest,
            wrap: if pairs.is_empty() {
                None
            } else {
                Some(bindings_section(pairs))
            },
        });
    }
    // CL lambda-list: the function collects every argument beyond the
    // fixed positions into `%args`; the wrap extracts optionals, the
    // named rest tail and the keys from it with the hygienic
    // `%arg-ref`/`%key-ref` primitives, so initforms stay ordered and
    // lazy (ADR-087 决定 1).
    let sym = |name: &str| Sexp::Symbol(name.to_string(), None);
    let list1 = |head: &str, arg: Sexp| Sexp::List(Vector::from(vec![sym(head), arg]), None);
    for (index, (name, init)) in optionals.iter().enumerate() {
        let default = init.clone().unwrap_or(Sexp::Nil);
        // `(fn () default)`: the empty single zero-parameter table
        // (ADR-097 A3 — `(fn (() …))` would be the one-branch form).
        let thunk = list(vec![sym("fn"), Sexp::List(Vector::new(), None), default]);
        pairs.push((
            name.clone(),
            call(
                "%arg-ref",
                vec![sym(ARGS), Sexp::Integer(index as i64, None), thunk],
            ),
        ));
    }
    let tail_start = optionals.len() as i64;
    if rest.is_some() || !keys.is_empty() {
        pairs.push((
            "%tail".into(),
            Sexp::List(
                Vector::from(vec![
                    sym("apply"),
                    function_ref("list"),
                    Sexp::List(
                        Vector::from(vec![
                            sym("slice"),
                            sym(ARGS),
                            Sexp::Integer(tail_start, None),
                            list1("count", sym(ARGS)),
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
                Vector::from(vec![sym("apply"), function_ref("hash-map"), sym("%tail")]),
                None,
            ),
        ));
    }
    if let Some(r) = &rest {
        pairs.push((r.clone(), sym("%tail")));
    }
    for (name, init) in &keys {
        let default = init.clone().unwrap_or(Sexp::Nil);
        let thunk = list(vec![sym("fn"), Sexp::List(Vector::new(), None), default]);
        pairs.push((
            name.clone(),
            call(
                "%key-ref",
                vec![sym("%keys"), Sexp::Keyword(name.clone(), None), thunk],
            ),
        ));
    }
    // Fixed-arity guard: with no &rest and no &key, extra arguments are a
    // typed rejection (CL too-many-args), raised before the body runs.
    // The condition name must be quoted — `error!` evaluates it.
    if rest.is_none() && keys.is_empty() {
        pairs.push((
            "%arity-guard".into(),
            Sexp::List(
                Vector::from(vec![
                    sym("if"),
                    Sexp::List(
                        Vector::from(vec![
                            sym(">"),
                            list1("count", sym(ARGS)),
                            Sexp::Integer(optionals.len() as i64, None),
                        ]),
                        None,
                    ),
                    Sexp::List(
                        Vector::from(vec![
                            sym("error"),
                            Sexp::List(
                                Vector::from(vec![sym("quote"), sym("too-many-args")]),
                                None,
                            ),
                            Sexp::Integer(optionals.len() as i64, None),
                            list1("count", sym(ARGS)),
                        ]),
                        None,
                    ),
                    Sexp::Nil,
                ]),
                None,
            ),
        ));
    }
    // Keyword guard (ADR-044 L1 增补注): every keyword in the key region
    // must be declared — an undeclared one is a typed rejection
    // (invalid-keyword-arg), raised before the body runs.
    if !keys.is_empty() {
        let start = optionals.len() as i64;
        let undeclared = Sexp::List(
            Vector::from(vec![
                sym("error"),
                Sexp::List(
                    Vector::from(vec![sym("quote"), sym("invalid-keyword-arg")]),
                    None,
                ),
                sym("k"),
            ]),
            None,
        );
        let chain = keys.iter().rev().fold(undeclared, |acc, (name, _)| {
            Sexp::List(
                Vector::from(vec![
                    sym("if"),
                    Sexp::List(
                        Vector::from(vec![sym("="), sym("k"), Sexp::Keyword(name.clone(), None)]),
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
                                            list1("count", sym(ARGS)),
                                        ]),
                                        None,
                                    ),
                                    Sexp::List(
                                        Vector::from(vec![
                                            sym("do"),
                                            Sexp::List(
                                                Vector::from(vec![
                                                    sym("let"),
                                                    Sexp::List(
                                                        Vector::from(vec![list(vec![
                                                            sym("k"),
                                                            Sexp::List(
                                                                Vector::from(vec![
                                                                    sym("nth"),
                                                                    sym(ARGS),
                                                                    sym("i"),
                                                                ]),
                                                                None,
                                                            ),
                                                        ])]),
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
    Ok(FnParams {
        params,
        rest_param: Some(ARGS.to_string()),
        wrap: if pairs.is_empty() {
            None
        } else {
            Some(bindings_section(pairs))
        },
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
        // let*: the wrap's extraction pairs chain (e.g. `r <- %tail`,
        // pattern slots off their temps), so sequential binding is the
        // wrap's own contract regardless of the caller's `let` semantics.
        Some(pairs) => {
            let mut let_form = vec![sym("let*"), pairs.clone()];
            let_form.push(body);
            list(let_form)
        }
        None => body,
    })
}

// ── multi-branch dispatcher ────────────────────────────────────────

fn at_most_one_rest() -> EvalError {
    EvalError::invalid_form("a parameter table accepts at most one &rest")
}

fn at_most_one_rest_branch() -> EvalError {
    EvalError::invalid_form("a multi-branch form accepts at most one &rest branch")
}

fn duplicate_fixed_arity(n: usize) -> EvalError {
    EvalError::invalid_form(format!("a multi-branch form repeats the fixed arity {n}"))
}

/// Build the multi-branch dispatch function value from `fn`/`defun`
/// branches. Each branch is `(param-table body…)` with a paren parameter
/// table (ADR-097 A1). Dispatch is by argument count — the fixed-arity
/// branches first, then the single `&rest` branch — so the outcome does
/// not depend on source order (ADR-097 A4/A6). Definition-time
/// rejections: a repeated fixed arity, a second `&rest` branch, and a
/// member that is not a branch (ADR-097 A5). Zero matches raise the
/// `no-matching-arity` condition carrying the expected arity vector
/// (branch source order) and the actual count.
pub fn dispatcher_function(branches: &[Sexp], env: &Gc<Env>) -> Result<Value, EvalError> {
    let mut cond_clauses: Vec<Sexp> = Vec::new();
    let mut rest_clause: Option<Sexp> = None;
    let mut fixed_arities: Vec<usize> = Vec::new();
    let mut expected: Vec<usize> = Vec::new();
    for branch in branches {
        let items = match branch {
            Sexp::List(items, _) => items,
            other => {
                return Err(EvalError::invalid_form(format!(
                    "a multi-branch form's members must be branches (param-table body…), got {}",
                    other.kind()
                )));
            }
        };
        let table = match items.front() {
            Some(table @ (Sexp::List(..) | Sexp::Nil)) => table,
            _ => {
                return Err(EvalError::invalid_form(
                    "each branch must start with a parenthesized parameter table: ((x) body)",
                ));
            }
        };
        // Parsing validates the branch table (and rejects &optional/&key).
        let parsed = parse_param_table(table, true)?;
        let body_forms: Vec<Sexp> = items.iter().skip(1).cloned().collect();
        let body = compose_body(&None, body_forms)?;
        let n = parsed.params.len();
        let mut fn_form = vec![sym("fn"), table.clone()];
        fn_form.push(body);
        // `%args` is this call's complete argument list, and the count test
        // has already selected the branch — hand it to the branch function
        // whole. `apply` keeps every face on one generated form and never
        // manufactures a compound call head.
        let call_form = list(vec![sym("apply"), list(fn_form), sym(ARGS)]);
        if parsed.rest_param.is_some() {
            if rest_clause.is_some() {
                return Err(at_most_one_rest_branch());
            }
            rest_clause = Some(list(vec![ge_count_form(ARGS, n), call_form]));
        } else {
            if fixed_arities.contains(&n) {
                return Err(duplicate_fixed_arity(n));
            }
            fixed_arities.push(n);
            cond_clauses.push(list(vec![eq_count_form(ARGS, n), call_form]));
        }
        expected.push(n);
    }
    cond_clauses.extend(rest_clause);
    cond_clauses.push(list(vec![sym("else"), no_match_form(&expected)]));
    let mut cond_form = vec![sym("cond")];
    cond_form.extend(cond_clauses);
    Ok(Value::Function(Gc::new(Function {
        params: Vector::new(),
        rest_param: Some(ARGS.to_string()),
        body: list(cond_form),
        env: env.clone(),
        compiled: None,
        doc: Default::default(),
    })))
}

// ── let binding expansion ──────────────────────────────────────────

/// Whether any binding name slot is a destructuring pattern. Validation
/// errors (non-sequential, odd length) match `parse_bindings` exactly.
/// Grouped sections (`((name init) ...)`, ADR-051) inspect each pair's
/// name slot.
pub fn has_pattern_bindings(binding_sexp: &Sexp) -> Result<bool, EvalError> {
    let pairs = super::binding_pairs(binding_sexp)?;
    let mut has_pattern = false;
    for (name_slot, _) in &pairs {
        match name_slot {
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
    Ok(has_pattern)
}

/// Expand a `let`/`let*` bindings section into symbol-only pairs, leaving
/// the body untouched. The caller re-dispatches on the synthesized form
/// (whose head is `head` — `let` and `let*` keep their own binding
/// semantics after the ADR-051 split); the expanded bindings are plain
/// symbols, so this terminates.
pub fn expand_let_form(binding_sexp: &Sexp, body: &[Sexp], head: &str) -> Result<Sexp, EvalError> {
    let pairs = super::binding_pairs(binding_sexp)?;
    let mut out: Pairs = Vec::new();
    let mut temps = Temps::new();
    for (name_slot, init) in pairs {
        match name_slot {
            Sexp::Symbol(s, _) => out.push((s.clone(), (*init).clone())),
            pattern @ (Sexp::Vector(..) | Sexp::Map(..)) => {
                let temp = temps.fresh();
                out.push((temp.clone(), (*init).clone()));
                destructure(pattern, &temp, &mut out, &mut temps)?;
            }
            other => {
                return Err(EvalError::invalid_form(format!(
                    "binding name must be a symbol, got {}",
                    other.kind()
                )));
            }
        }
    }
    let mut let_form = vec![sym(head), bindings_section(out)];
    let_form.extend(body.iter().cloned());
    Ok(list(let_form))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builtins;
    use crate::context::EvalContext;
    use crate::eval;

    fn make_ctx() -> EvalContext {
        let env = Gc::new(Env::new(None));
        builtins::setup_env(&env);
        let ctx = EvalContext::new(env);
        crate::prelude_artifact::install(&ctx).expect("install prelude");
        ctx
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
            run("(let (([a b] [1 2])) (+ a b))").unwrap(),
            Value::Integer(3)
        );
    }

    #[test]
    fn test_let_rest_and_as() {
        assert_eq!(
            run("(let (([a &rest c :as all] [1 2 3 4])) (get c 0))").unwrap(),
            Value::Integer(2)
        );
    }

    #[test]
    fn test_let_map_keys() {
        assert_eq!(
            run("(let (({:keys [x]} {:x 1})) x)").unwrap(),
            Value::Integer(1)
        );
    }

    #[test]
    fn test_recur_shape_replica() {
        // The exact loop/recur shape of compiler.zio's zc-map-destructure
        // (a defun whose loop recur carries an inner loop as an argument,
        // reached through let/cond chains). This runs on the same face the
        // bootstrap compiler executes on.
        let src = r#"(do (defun bind2 (pairs target init) (vector-conj (vector-conj pairs target) init)) (defun require2 (ok msg) (if ok true (error (quote probe) msg))) (defun md (x temp pairs) (loop [ks (keys x) i 0 p pairs] (if (= i (count ks)) p (let ((k (get ks i))) (cond ((= k :keys) (let ((names (get x k))) (require2 (vector? names) "keys must be a vector") (recur ks (+ i 1) (loop [j 0 pp p] (if (= j (count names)) pp (let ((nm (get names j))) (require2 (symbol? nm) "keys entries must be symbols") (recur (+ j 1) (bind2 pp nm (list (symbol "get") temp (keyword (str nm)) nil))))))))) (else p)))))) (md (quote {:keys [a b]}) "%t0" []))"#;
        let value = run(src).unwrap();
        let pairs = match value {
            Value::Vector(items) => items,
            other => panic!("expected vector, got {other}"),
        };
        assert_eq!(pairs.len(), 4);
    }

    #[test]
    fn macro_built_empty_param_table_is_accepted() {
        // `(list)` yields nil, so a macro-built parameter position arrives
        // as Sexp::Nil, not an empty list — still the zero-parameter table.
        assert_eq!(
            run("(do (defmacro make-zero () (list 'fn (list) 42)) (def z (make-zero)) (call z))")
                .unwrap(),
            Value::Integer(42)
        );
    }

    #[test]
    fn macro_built_zero_param_branch_and_empty_bindings_are_accepted() {
        let branch_macro =
            "(defmacro make-branch () (list 'fn (list (list) 1) (list (list 'x) 'x)))";
        assert_eq!(
            run(&format!(
                "(do {branch_macro} (def b (make-branch)) (call b))"
            ))
            .unwrap(),
            Value::Integer(1)
        );
        assert_eq!(
            run(&format!(
                "(do {branch_macro} (def b (make-branch)) (call b 5))"
            ))
            .unwrap(),
            Value::Integer(5)
        );
        assert_eq!(
            run("(do (defmacro make-let () (list 'let (list) 7)) (make-let))").unwrap(),
            Value::Integer(7)
        );
    }
}

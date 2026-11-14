//! List, vector, and map collection builtins.

use im::HashMap;
use im::Vector;
use im::vector;

use crate::context::EvalEngine;
use crate::env::Env;
use crate::error::EvalError;
use crate::gc::Gc;
use crate::special::TailResult;
use crate::value::{NativeFn, NativeMetadata, Value, is_truthy};
use std::sync::Arc;

// ── Registration metadata (query service, ZIO-004) ─────────────────
// Static metadata is bound to the NativeFn identity at its registration
// site; the doc text follows `docs/libdoc-convention.md`, first line
// `(name args) — summary`.

static MAP_META: NativeMetadata = NativeMetadata {
    params: &["f", "coll"],
    rest: Some("coll ..."),
    doc: "(map f coll coll ...) — apply f to the elements of one or more collections, position by position, and return a list holding the results, in order. Two or more collections walk together and stop at the shortest one (Clojure truncation). Example: (map inc [1 2 3]) => (2 3 4); (map + [1 2] [3 4]) => (4 6).",
};

static FILTER_META: NativeMetadata = NativeMetadata {
    params: &["pred", "coll"],
    rest: None,
    doc: "(filter pred coll) — return a list of the elements of a list or vector for which pred is truthy, preserving order. Example: (filter even? [1 2 3 4]) => (2 4).",
};

static REDUCE_META: NativeMetadata = NativeMetadata {
    params: &["f", "init", "coll"],
    rest: None,
    doc: "(reduce f init coll) — fold f over a list or vector, starting from init: (f ... (f (f init x1) x2) ...). Example: (reduce + 0 [1 2 3]) => 6.",
};

static COUNT_META: NativeMetadata = NativeMetadata {
    params: &["coll"],
    rest: None,
    doc: "(count coll) — the number of elements of a list, vector, or map, the number of characters of a string; 0 for nil, the empty sequence. Example: (count [1 2 3]) => 3; (count nil) => 0.",
};

static APPLY_META: NativeMetadata = NativeMetadata {
    params: &["f"],
    rest: Some("arg ... coll"),
    doc: "(apply f [arg ... coll]) — call f with every leading argument followed by each element of the final list or vector; with a single argument f is called with no arguments. Example: (apply + 1 2 [3 4]) => 10.",
};

// ── Conj / Into / Unique ───────────────────────────────────────────

/// The elements of a collection as a vector, whatever kind it is.
fn elements(value: &Value) -> Result<Vector<Value>, EvalError> {
    match value {
        Value::List(items) | Value::Vector(items) => Ok((**items).clone()),
        Value::Nil => Ok(Vector::new()),
        Value::Map(map) => Ok(map
            .iter()
            .map(|(key, value)| Value::Vector(Arc::new(vector![key.clone(), value.clone()])))
            .collect()),
        other => Err(EvalError::type_error(
            "sequential or map",
            other.value_type(),
        )),
    }
}

/// `(conj coll x)` — append `x`, keeping the collection's kind.
///
/// A vector stays a vector and a list stays a list, because callers
/// build on the result: a list of pairs that came back as a vector
/// would break `cons` and `first` on the next line of the same program.
pub fn conj(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    match &args[0] {
        Value::List(items) => {
            let mut items = (**items).clone();
            items.push_back(args[1].clone());
            Ok(Value::List(Arc::new(items)))
        }
        other => {
            let mut items = elements(other)?;
            items.push_back(args[1].clone());
            Ok(Value::Vector(Arc::new(items)))
        }
    }
}

/// `(into to from)` — append every element of `from` to `to`.
///
/// Present because "collect these into that" is a different operation
/// from appending one item, and writing it as a `reduce` at every call
/// site made the intent unreadable.
pub fn into(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let additions = elements(&args[1])?;
    match &args[0] {
        Value::List(items) => {
            let mut items = (**items).clone();
            for item in additions {
                items.push_back(item);
            }
            Ok(Value::List(Arc::new(items)))
        }
        other => {
            let mut items = elements(other)?;
            for item in additions {
                items.push_back(item);
            }
            Ok(Value::Vector(Arc::new(items)))
        }
    }
}

/// `(unique coll)` — the elements with later duplicates removed.
///
/// Order is preserved: the first occurrence of each value is the one
/// kept, so a dedup over a record list is stable.
pub fn unique(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let items = elements(&args[0])?;
    let mut seen: Vec<Value> = Vec::with_capacity(items.len());
    let mut kept = Vector::new();
    for item in items {
        if seen.contains(&item) {
            continue;
        }
        seen.push(item.clone());
        kept.push_back(item);
    }
    Ok(Value::Vector(Arc::new(kept)))
}

// ── Cons / List Operations ─────────────────────────────────────────

pub fn cons(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    // nil is the empty list: (cons x nil) → (x)
    let mut list = match &args[1] {
        Value::List(l) => (**l).clone(),
        Value::Nil => Vector::new(),
        other => return Err(EvalError::type_error("list", other.value_type())),
    };
    list.push_front(args[0].clone());
    Ok(Value::List(Arc::new(list)))
}

pub fn car(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    match &args[0] {
        Value::List(l) => l
            .front()
            .cloned()
            .ok_or_else(|| EvalError::custom("cannot take car of empty list")),
        other => Err(EvalError::type_error("list", other.value_type())),
    }
}

pub fn cdr(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    match &args[0] {
        Value::List(l) => {
            if l.is_empty() {
                return Ok(Value::Nil);
            }
            let mut rest = (**l).clone();
            rest.pop_front();
            if rest.is_empty() {
                Ok(Value::Nil) // (cdr '(x)) → nil
            } else {
                Ok(Value::List(Arc::new(rest)))
            }
        }
        Value::Nil => Ok(Value::Nil), // (cdr nil) → nil
        other => Err(EvalError::type_error("list", other.value_type())),
    }
}

pub fn list(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    Ok(Value::List(Arc::new(args.iter().cloned().collect())))
}

// ── Sequence Operations ────────────────────────────────────────────

pub fn map_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() < 2 {
        return Err(EvalError::wrong_arg_count_min(2, args.len()));
    }
    let func = args[0].clone();
    // Multi-collection map (Clojure semantics): walk every collection
    // position by position, stopping at the shortest. A single
    // collection is the one-collection row of the same walk.
    let colls: Vec<Vector<Value>> = args[1..]
        .iter()
        .map(|c| match c {
            Value::List(v) | Value::Vector(v) => Ok((**v).clone()),
            other => Err(EvalError::type_error("sequential", other.value_type())),
        })
        .collect::<Result<Vec<_>, _>>()?;
    let shortest = colls.iter().map(|c| c.len()).min().unwrap_or(0);
    let mut result = Vector::new();
    for i in 0..shortest {
        let row: Vec<Value> = colls.iter().map(|c| c[i].clone()).collect();
        let mut r = crate::eval::apply(func.clone(), row, engine)?;
        let v = loop {
            match r {
                TailResult::Value(v) => break v,
                TailResult::TailCall(f, a) => r = crate::eval::apply(f, a, engine)?,
                _ => return Err(EvalError::custom("unexpected recur in map")),
            }
        };
        result.push_back(v);
    }
    Ok(Value::List(Arc::new(result)))
}

pub fn filter_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let pred = args[0].clone();
    let coll = args[1].clone();
    let items = match &coll {
        Value::List(v) => v,
        Value::Vector(v) => v,
        other => return Err(EvalError::type_error("sequential", other.value_type())),
    };
    let mut result = Vector::new();
    for item in items.iter() {
        let mut r = crate::eval::apply(pred.clone(), vec![item.clone()], engine)?;
        let v = loop {
            match r {
                TailResult::Value(v) => break v,
                TailResult::TailCall(f, a) => r = crate::eval::apply(f, a, engine)?,
                _ => return Err(EvalError::custom("unexpected recur in filter")),
            }
        };
        if is_truthy(&v) {
            result.push_back(item.clone());
        }
    }
    Ok(Value::List(Arc::new(result)))
}

pub fn reduce_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 3 {
        return Err(EvalError::wrong_arg_count(3, args.len()));
    }
    let func = args[0].clone();
    let init = args[1].clone();
    let coll = args[2].clone();
    let items = match &coll {
        Value::List(v) => v,
        Value::Vector(v) => v,
        other => return Err(EvalError::type_error("sequential", other.value_type())),
    };
    let mut acc = init;
    for item in items.iter() {
        let mut r = crate::eval::apply(func.clone(), vec![acc, item.clone()], engine)?;
        acc = loop {
            match r {
                TailResult::Value(v) => break v,
                TailResult::TailCall(f, a) => r = crate::eval::apply(f, a, engine)?,
                _ => return Err(EvalError::custom("unexpected recur in reduce")),
            }
        };
    }
    Ok(acc)
}

pub fn apply_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.is_empty() {
        return Err(EvalError::wrong_arg_count_min(1, 0));
    }
    let func = args[0].clone();
    // (apply f) calls f with no arguments; (apply f coll) keeps its
    // original meaning; ADR-036's mixed form spreads every leading
    // argument and the final argument must be the collection to spread.
    let mut arg_list: Vec<Value> = args
        .iter()
        .skip(1)
        .take(args.len().saturating_sub(2))
        .cloned()
        .collect();
    if args.len() > 1 {
        match &args[args.len() - 1] {
            Value::List(v) => arg_list.extend(v.iter().cloned()),
            Value::Vector(v) => arg_list.extend(v.iter().cloned()),
            other => return Err(EvalError::type_error("list or vector", other.value_type())),
        }
    }
    // Same split as funcall: only a continuation callee transfers through
    // call_value; macro values keep apply's non-expanding rejection.
    if matches!(func, Value::Continuation(_)) {
        return crate::vm::engine::call_value(func, arg_list, engine);
    }
    let mut result = crate::eval::apply(func, arg_list, engine)?;
    loop {
        match result {
            TailResult::Value(v) => return Ok(v),
            TailResult::TailCall(f, a) => result = crate::eval::apply(f, a, engine)?,
            _ => return Err(EvalError::custom("unexpected recur in apply")),
        }
    }
}

/// `(funcall f & args)` — call a function value with positional args, no
/// spreading (ADR-044: the `#'f` companion).
pub fn funcall_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.is_empty() {
        return Err(EvalError::wrong_arg_count_min(1, 0));
    }
    let func = args[0].clone();
    let arg_list: Vec<Value> = args[1..].to_vec();
    // A continuation callee is a control transfer, not an AST rejection —
    // funcall is the documented way to invoke a captured `resume`
    // (ADR-043 S1) and the WP-06 continuation contract — so it routes
    // through call_value. Everything else keeps the apply semantics,
    // which REJECT macro values in argument position without expanding
    // them (meta_interpreter_contract pins that rule).
    if matches!(func, Value::Continuation(_)) {
        return crate::vm::engine::call_value(func, arg_list, engine);
    }
    let mut result = crate::eval::apply(func, arg_list, engine)?;
    loop {
        match result {
            TailResult::Value(v) => return Ok(v),
            TailResult::TailCall(f, a) => result = crate::eval::apply(f, a, engine)?,
            _ => return Err(EvalError::custom("unexpected recur in funcall")),
        }
    }
}

// ── Collection Access ──────────────────────────────────────────────

pub fn get_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() < 2 || args.len() > 3 {
        return Err(EvalError::wrong_arg_count_range(2, 3, args.len()));
    }
    let coll = &args[0];
    let key = &args[1];
    let default = if args.len() == 3 {
        Some(&args[2])
    } else {
        None
    };
    match coll {
        Value::List(v) | Value::Vector(v) => {
            let idx = match key {
                Value::Integer(i) => *i as usize,
                _ => return Err(EvalError::type_error("integer index", key.value_type())),
            };
            if let Some(val) = v.get(idx) {
                Ok(val.clone())
            } else {
                default
                    .cloned()
                    .ok_or_else(|| EvalError::index_out_of_bounds(idx, v.len()))
            }
        }
        Value::Map(m) => {
            if let Some(val) = m.get(key) {
                Ok(val.clone())
            } else {
                default
                    .cloned()
                    .ok_or_else(|| EvalError::custom(format!("key not found in map: {key}")))
            }
        }
        other => Err(EvalError::type_error(
            "sequential or map",
            other.value_type(),
        )),
    }
}

pub fn count_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let result = match &args[0] {
        Value::List(v) | Value::Vector(v) => v.len() as i64,
        Value::Map(m) => m.len() as i64,
        Value::String(s) => s.chars().count() as i64,
        // nil is the empty sequence (aligned with Clojure); count sees 0.
        Value::Nil => 0,
        other => return Err(EvalError::type_error("countable", other.value_type())),
    };
    Ok(Value::Integer(result))
}

// ── Map Operations ────────────────────────────────────────────────

/// (put map key val) → new map — assoc key-value.
/// (hash-map k v ...) → map — a fresh map from alternating keys and
/// values; later pairs win, like put. An odd argument count is a typed
/// rejection (ADR-036).
pub fn hash_map(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if !args.len().is_multiple_of(2) {
        return Err(EvalError::custom(
            "hash-map requires an even number of key-value arguments",
        ));
    }
    let mut m = HashMap::new();
    let mut i = 0;
    while i < args.len() {
        m.insert(args[i].clone(), args[i + 1].clone());
        i += 2;
    }
    Ok(Value::Map(m))
}

pub fn put_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 3 {
        return Err(EvalError::wrong_arg_count(3, args.len()));
    }
    let m = match &args[0] {
        Value::Map(m) => m.clone(),
        other => return Err(EvalError::type_error("map", other.value_type())),
    };
    Ok(Value::Map(m.update(args[1].clone(), args[2].clone())))
}

/// (keys map) → vector of keys. Iteration order is not defined.
pub fn keys_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let m = match &args[0] {
        Value::Map(m) => m,
        other => return Err(EvalError::type_error("map", other.value_type())),
    };
    Ok(Value::Vector(Arc::new(m.keys().cloned().collect())))
}

/// (vals map) → vector of values. Iteration order is not defined.
pub fn vals_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let m = match &args[0] {
        Value::Map(m) => m,
        other => return Err(EvalError::type_error("map", other.value_type())),
    };
    Ok(Value::Vector(Arc::new(m.values().cloned().collect())))
}

/// (dissoc map key ...) → new map without the given keys.
pub fn dissoc_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() < 1 {
        return Err(EvalError::wrong_arg_count_min(1, args.len()));
    }
    let mut m = match &args[0] {
        Value::Map(m) => m.clone(),
        other => return Err(EvalError::type_error("map", other.value_type())),
    };
    for key in args.iter().skip(1) {
        m = m.without(key);
    }
    Ok(Value::Map(m))
}

// ── Vector Operations ─────────────────────────────────────────────

/// (vector ...) → vector — create a vector from arguments.
pub fn vector_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    Ok(Value::Vector(Arc::new(args.iter().cloned().collect())))
}

pub fn vector_conj_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    match &args[0] {
        Value::Vector(v) => {
            let mut new_v = (**v).clone();
            new_v.push_back(args[1].clone());
            Ok(Value::Vector(Arc::new(new_v)))
        }
        other => Err(EvalError::type_error("vector", other.value_type())),
    }
}

// ── Sequence Generation ───────────────────────────────────────────

/// (range end) → vector [0 1 ... end-1]
/// (range start end) → vector [start ... end-1]
pub fn range_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    let (start, end) = match args.len() {
        1 => {
            let e = match &args[0] {
                Value::Integer(i) => *i,
                other => return Err(EvalError::type_error("integer", other.value_type())),
            };
            (0i64, e)
        }
        2 => {
            let s = match &args[0] {
                Value::Integer(i) => *i,
                other => return Err(EvalError::type_error("integer", other.value_type())),
            };
            let e = match &args[1] {
                Value::Integer(i) => *i,
                other => return Err(EvalError::type_error("integer", other.value_type())),
            };
            (s, e)
        }
        _ => return Err(EvalError::wrong_arg_count_range(1, 2, args.len())),
    };
    let mut v = Vector::new();
    // Limit to reasonable size to prevent OOM
    let count = (end - start).max(0).min(10_000_000);
    for i in start..start + count {
        v.push_back(Value::Integer(i));
    }
    Ok(Value::Vector(Arc::new(v)))
}

// ── Slicing ────────────────────────────────────────────────────────

/// (slice coll start end) → sub-collection of the same kind.
/// start inclusive, end exclusive; both clamped to [0, count].
pub fn slice_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 3 {
        return Err(EvalError::wrong_arg_count(3, args.len()));
    }
    let start = match &args[1] {
        Value::Integer(i) => (*i).max(0) as usize,
        other => return Err(EvalError::type_error("integer start", other.value_type())),
    };
    let end = match &args[2] {
        Value::Integer(i) => (*i).max(0) as usize,
        other => return Err(EvalError::type_error("integer end", other.value_type())),
    };
    match &args[0] {
        Value::Vector(v) => {
            let s = start.min(v.len());
            let e = end.min(v.len()).max(s);
            Ok(Value::Vector(Arc::new(
                v.iter().skip(s).take(e - s).cloned().collect(),
            )))
        }
        Value::List(l) => {
            let s = start.min(l.len());
            let e = end.min(l.len()).max(s);
            Ok(Value::List(Arc::new(
                l.iter().skip(s).take(e - s).cloned().collect(),
            )))
        }
        other => Err(EvalError::type_error("sequential", other.value_type())),
    }
}

// ── Sorting ────────────────────────────────────────────────────────

/// (sort cmp coll) → sorted vector — stable sort using comparator.
/// Comparator is a function (fn [a b] ...) returning boolean (true if a < b).
pub fn sort_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    // (sort coll) defaults to the `<` comparator, ascending; (sort cmp
    // coll) is the existing explicit form. Dispatch on the rest count,
    // not a multi-arity (ADR-036).
    if args.is_empty() {
        return Err(EvalError::wrong_arg_count_min(1, 0));
    }
    if args.len() > 2 {
        return Err(EvalError::wrong_arg_count_range(1, 2, args.len()));
    }
    let (cmp, coll_arg) = if args.len() == 2 {
        (args[0].clone(), &args[1])
    } else {
        (
            Value::NativeFunction(Arc::new(NativeFn::new("<", crate::builtins::numeric::lt))),
            &args[0],
        )
    };
    let coll = match coll_arg {
        Value::List(v) | Value::Vector(v) => (**v).clone(),
        other => return Err(EvalError::type_error("sequential", other.value_type())),
    };
    let mut items: Vec<Value> = coll.into_iter().collect();
    // Insertion sort — stable, O(n²) but fine for typical collection sizes.
    // The comparator may be a user function whose body is a tail call; its
    // TailResult must be trampolined, not dropped (same hazard as and/or).
    for i in 1..items.len() {
        let mut j = i;
        while j > 0 {
            let b = items[j].clone();
            let a = items[j - 1].clone();
            let args_vec = vec![b, a];
            let mut r = crate::eval::apply(cmp.clone(), args_vec, engine)?;
            let verdict = loop {
                match r {
                    TailResult::Value(v) => break v,
                    TailResult::TailCall(f, a) => r = crate::eval::apply(f, a, engine)?,
                    _ => return Err(EvalError::custom("unexpected recur in sort")),
                }
            };
            if is_truthy(&verdict) {
                items.swap(j - 1, j);
                j -= 1;
            } else {
                break;
            }
        }
    }
    Ok(Value::Vector(Arc::new(items.into_iter().collect())))
}

pub fn register(env: &Gc<Env>) {
    // Cons / List
    env.set(
        "cons".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("cons", cons))),
    );
    env.set(
        "car".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("car", car))),
    );
    env.set(
        "cdr".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("cdr", cdr))),
    );
    env.set(
        "list".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("list", list))),
    );

    // Sequence operations
    env.set(
        "map".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("map", map_fn).with_metadata(&MAP_META),
        )),
    );
    env.set(
        "filter".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("filter", filter_fn).with_metadata(&FILTER_META),
        )),
    );
    env.set(
        "reduce".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("reduce", reduce_fn).with_metadata(&REDUCE_META),
        )),
    );
    env.set(
        "apply".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("apply", apply_fn).with_metadata(&APPLY_META),
        )),
    );
    env.set(
        "funcall".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("funcall", funcall_fn))),
    );
    env.set(
        "get".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("get", get_fn))),
    );
    env.set(
        "count".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("count", count_fn).with_metadata(&COUNT_META),
        )),
    );

    // ── Map operations ─────────────────────────────────────────────────
    env.set(
        "hash-map".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("hash-map", hash_map))),
    );
    env.set(
        "put".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("put", put_fn))),
    );
    env.set(
        "keys".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("keys", keys_fn))),
    );
    env.set(
        "vals".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("vals", vals_fn))),
    );
    env.set(
        "dissoc".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("dissoc", dissoc_fn))),
    );

    // Vector operations
    env.set(
        "vector".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("vector", vector_fn))),
    );
    env.set(
        "vector-conj".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("vector-conj", vector_conj_fn))),
    );
    env.set(
        "conj".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("conj", conj))),
    );
    env.set(
        "into".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("into", into))),
    );
    env.set(
        "unique".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("unique", unique))),
    );

    // Sequence generation and sorting
    env.set(
        "range".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("range", range_fn))),
    );
    env.set(
        "slice".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("slice", slice_fn))),
    );
    env.set(
        "sort".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("sort", sort_fn))),
    );
}

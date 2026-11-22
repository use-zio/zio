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
    doc: "(map f coll coll ...) — apply f to the elements of one or more collections, position by position, and return a list holding the results, in order. Two or more collections walk together and stop at the shortest one (Clojure truncation). f is a function value: pass #'name or a fn. Example: (map #'inc [1 2 3]) => (2 3 4); (map #'+ [1 2] [3 4]) => (4 6).",
    category: "collections",
};

static FILTER_META: NativeMetadata = NativeMetadata {
    params: &["pred", "coll"],
    rest: None,
    doc: "(filter pred coll) — return a list of the elements of a list or vector for which pred is truthy, preserving order. Example: (filter even? [1 2 3 4]) => (2 4).",
    category: "collections",
};

static REDUCE_META: NativeMetadata = NativeMetadata {
    params: &["f", "init", "coll"],
    rest: None,
    doc: "(reduce f init coll) — fold f over a list or vector, starting from init: (f ... (f (f init x1) x2) ...). Example: (reduce + 0 [1 2 3]) => 6.",
    category: "collections",
};

static COUNT_META: NativeMetadata = NativeMetadata {
    params: &["coll"],
    rest: None,
    doc: "(count coll) — the number of elements of a list, vector, or map, the number of characters of a string; 0 for nil, the empty sequence. Example: (count [1 2 3]) => 3; (count nil) => 0.",
    category: "collections",
};

static APPLY_META: NativeMetadata = NativeMetadata {
    params: &["f"],
    rest: Some("arg ... coll"),
    doc: "(apply f [arg ... coll]) — call f with every leading argument followed by each element of the final list or vector; with a single argument f is called with no arguments. Example: (apply + 1 2 [3 4]) => 10.",
    category: "collections",
};

static CONS_META: NativeMetadata = NativeMetadata {
    params: &["x", "coll"],
    rest: None,
    doc: "(cons x coll) — 在列表 coll 的前端添加元素 x，返回新列表。
coll 是列表或 nil（nil 视为空列表）；向量等其他类型按类型拒绝。

  (cons 1 '(2 3))
  ;; => (1 2 3)
  (cons 1 nil)
  ;; => (1)",
    category: "collections",
};

static CAR_META: NativeMetadata = NativeMetadata {
    params: &["lst"],
    rest: None,
    doc: "(car lst) — 返回列表 lst 的第一个元素。
空列表与非列表参数都是错误；与 cdr 不同，car 对空列表与 nil 不做放宽。

  (car '(1 2 3))
  ;; => 1",
    category: "collections",
};

static CDR_META: NativeMetadata = NativeMetadata {
    params: &["lst"],
    rest: None,
    doc: "(cdr lst) — 返回去掉第一个元素之后的列表。
空列表与 nil 都返回 nil；只剩一个元素的列表也返回 nil；非列表参数按类型拒绝。

  (cdr '(1 2 3))
  ;; => (2 3)
  (cdr nil)
  ;; => nil",
    category: "collections",
};

static LIST_META: NativeMetadata = NativeMetadata {
    params: &[],
    rest: Some("item ..."),
    doc: "(list item ...) — 以各参数为元素按顺序构造一个新列表。
参数个数不限；不给参数即空列表。

  (list 1 2 3)
  ;; => (1 2 3)
  (list)
  ;; => ()",
    category: "collections",
};

static FUNCALL_META: NativeMetadata = NativeMetadata {
    params: &["f"],
    rest: Some("arg ..."),
    doc: "(funcall f arg ...) — 以位置参数调用函数值 f，不展开任何参数。
f 是 continuation 时经由 call_value 转交（调用被捕获的 resume 的正式途径）；
宏值在参数位置被拒绝而不展开。参数不足 1 个按参数个数拒绝。

  (funcall (fn [x] (* x 2)) 21)
  ;; => 42",
    category: "collections",
};

static GET_META: NativeMetadata = NativeMetadata {
    params: &["coll", "k", "default?"],
    rest: None,
    doc: "(get coll k default?) — 按 k 取集合 coll 中的元素。
列表与向量用整数索引，映射用任意键；找不到且给了 default 时返回 default，
未给 default 时是找不到键/越界的错误。向量索引用非整数按类型拒绝。

  (get [10 20 30] 1)
  ;; => 20
  (get {\"a\" 1} \"b\" :none)
  ;; => :none",
    category: "collections",
};

static HASH_MAP_META: NativeMetadata = NativeMetadata {
    params: &[],
    rest: Some("k v ..."),
    doc: "(hash-map k v ...) — 用交替出现的键与值构造一个映射。
参数个数必须是偶数（奇数个为类型错误）；后面的同键对覆盖前面的。

  (hash-map :a 1 :b 2)
  ;; => {:a 1 :b 2}",
    category: "collections",
};

static PUT_META: NativeMetadata = NativeMetadata {
    params: &["map", "key", "val"],
    rest: None,
    doc: "(put map key val) — 返回把 key 关联到 val 之后的新映射。
原映射不变（持久化数据结构）；第一个参数必须是映射。

  (put {:a 1} :b 2)
  ;; => {:a 1 :b 2}",
    category: "collections",
};

static KEYS_META: NativeMetadata = NativeMetadata {
    params: &["map"],
    rest: None,
    doc: "(keys map) — 返回映射 map 的所有键组成的向量。
迭代顺序不保证；参数必须是映射。

  (keys (hash-map :a 1))
  ;; => (:a)（顺序不保证）",
    category: "collections",
};

static VALS_META: NativeMetadata = NativeMetadata {
    params: &["map"],
    rest: None,
    doc: "(vals map) — 返回映射 map 的所有值组成的向量。
迭代顺序不保证；参数必须是映射。

  (vals (hash-map :a 1))
  ;; => (1)（顺序不保证）",
    category: "collections",
};

static DISSOC_META: NativeMetadata = NativeMetadata {
    params: &["map"],
    rest: Some("key ..."),
    doc: "(dissoc map key ...) — 返回从 map 中移除各 key 之后的新映射。
至少要有一个参数；不存在的 key 直接跳过；第一个参数必须是映射。

  (dissoc {:a 1 :b 2} :a)
  ;; => {:b 2}",
    category: "collections",
};

static VECTOR_META: NativeMetadata = NativeMetadata {
    params: &[],
    rest: Some("item ..."),
    doc: "(vector item ...) — 以各参数为元素按顺序构造一个新向量。
参数个数不限；不给参数即空向量。

  (vector 1 2 3)
  ;; => [1 2 3]",
    category: "collections",
};

static VECTOR_CONJ_META: NativeMetadata = NativeMetadata {
    params: &["vec", "x"],
    rest: None,
    doc: "(vector-conj vec x) — 在向量 vec 的末尾追加 x，返回新向量。
第一个参数必须是向量；需要保持列表类型的追加用 conj。

  (vector-conj [1 2] 3)
  ;; => [1 2 3]",
    category: "collections",
};

static CONJ_META: NativeMetadata = NativeMetadata {
    params: &["coll", "x"],
    rest: None,
    doc: "(conj coll x) — 把 x 追加到集合 coll，返回新集合。
列表保持列表（追加到末尾），其余可迭代类型（向量、映射、nil）返回向量；
映射先展开为键值对序列。恰好两个参数。

  (conj [1 2] 3)
  ;; => [1 2 3]
  (conj '(1 2) 3)
  ;; => (1 2 3)",
    category: "collections",
};

static INTO_META: NativeMetadata = NativeMetadata {
    params: &["to", "from"],
    rest: None,
    doc: "(into to from) — 把 from 的每个元素依次追加到 to，返回新集合。
from 可以是列表、向量、映射（展开为键值对序列）或 nil；列表保持列表，
其他 to 类型返回向量。恰好两个参数。

  (into [1 2] '(3 4))
  ;; => [1 2 3 4]",
    category: "collections",
};

static UNIQUE_META: NativeMetadata = NativeMetadata {
    params: &["coll"],
    rest: None,
    doc: "(unique coll) — 去除 coll 中重复出现的元素，返回向量。
每个值保留首次出现的那个，顺序稳定；coll 可以是列表、向量、映射或 nil。

  (unique [1 2 1 3 2])
  ;; => [1 2 3]",
    category: "collections",
};

static RANGE_META: NativeMetadata = NativeMetadata {
    params: &["start-or-end", "end?"],
    rest: None,
    doc: "(range end) / (range start end) — 返回从 start（默认 0）到 end（不含）步进 1 的整数向量。
参数必须为整数；生成个数以 10,000,000 为上限，超出部分被截断。

  (range 3)
  ;; => [0 1 2]
  (range 2 5)
  ;; => [2 3 4]",
    category: "collections",
};

static SLICE_META: NativeMetadata = NativeMetadata {
    params: &["coll", "start", "end"],
    rest: None,
    doc:
        "(slice coll start end) — 返回 coll 从 start（含）到 end（不含）的子集合，类型与 coll 相同。
start 与 end 必须是整数，负值按 0 处理；两个下标都被截取到 [0, count] 范围内，
end 小于 start 时得到空集合。只接受列表与向量。

  (slice [0 1 2 3 4] 1 3)
  ;; => [1 2]",
    category: "collections",
};

static SORT_META: NativeMetadata = NativeMetadata {
    params: &["cmp?", "coll"],
    rest: None,
    doc: "(sort cmp coll) / (sort coll) — 返回按比较函数 cmp 排序的新向量，排序稳定。
单参数形式默认按 < 升序；cmp 接收两个元素，返回 truthy 表示第一个元素
应排在第二个之前。cmp 的函数体支持尾调用。只接受列表与向量。

  (sort [3 1 2])
  ;; => [1 2 3]",
    category: "collections",
};

// ── Conj / Into / Unique ───────────────────────────────────────────

/// The elements of a collection as a vector, whatever kind it is.
fn elements(value: &Value) -> Result<Vector<Value>, EvalError> {
    match value {
        Value::List(items, _) | Value::Vector(items) => Ok((**items).clone()),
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
        Value::List(items, _) => {
            let mut items = (**items).clone();
            items.push_back(args[1].clone());
            Ok(Value::from_spine(Arc::new(items)))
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
        Value::List(items, _) => {
            let mut items = (**items).clone();
            for item in additions {
                items.push_back(item);
            }
            Ok(Value::from_spine(Arc::new(items)))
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
        Value::List(l, _) => (**l).clone(),
        Value::Nil => Vector::new(),
        other => return Err(EvalError::type_error("list", other.value_type())),
    };
    list.push_front(args[0].clone());
    Ok(Value::from_spine(Arc::new(list)))
}

pub fn car(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    match &args[0] {
        Value::List(l, _) => l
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
        Value::List(l, _) => {
            if l.is_empty() {
                return Ok(Value::Nil);
            }
            let mut rest = (**l).clone();
            rest.pop_front();
            if rest.is_empty() {
                Ok(Value::Nil) // (cdr '(x)) → nil
            } else {
                Ok(Value::from_spine(Arc::new(rest)))
            }
        }
        Value::Nil => Ok(Value::Nil), // (cdr nil) → nil
        other => Err(EvalError::type_error("list", other.value_type())),
    }
}

pub fn list(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    Ok(Value::from_spine(Arc::new(args.iter().cloned().collect())))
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
            Value::List(v, _) | Value::Vector(v) => Ok((**v).clone()),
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
    Ok(Value::from_spine(Arc::new(result)))
}

pub fn filter_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let pred = args[0].clone();
    let coll = args[1].clone();
    let items = match &coll {
        Value::List(v, _) => v,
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
    Ok(Value::from_spine(Arc::new(result)))
}

pub fn reduce_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 3 {
        return Err(EvalError::wrong_arg_count(3, args.len()));
    }
    let func = args[0].clone();
    let init = args[1].clone();
    let coll = args[2].clone();
    let items = match &coll {
        Value::List(v, _) => v,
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
            Value::List(v, _) => arg_list.extend(v.iter().cloned()),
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
        Value::List(v, _) | Value::Vector(v) => {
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
        Value::List(v, _) | Value::Vector(v) => v.len() as i64,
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
        Value::List(l, _) => {
            let s = start.min(l.len());
            let e = end.min(l.len()).max(s);
            Ok(Value::from_spine(Arc::new(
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
        Value::List(v, _) | Value::Vector(v) => (**v).clone(),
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
        Value::NativeFunction(Arc::new(
            NativeFn::new("cons", cons).with_metadata(&CONS_META),
        )),
    );
    env.set(
        "car".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("car", car).with_metadata(&CAR_META))),
    );
    env.set(
        "cdr".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("cdr", cdr).with_metadata(&CDR_META))),
    );
    env.set(
        "list".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("list", list).with_metadata(&LIST_META),
        )),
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
        Value::NativeFunction(Arc::new(
            NativeFn::new("funcall", funcall_fn).with_metadata(&FUNCALL_META),
        )),
    );
    env.set(
        "get".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("get", get_fn).with_metadata(&GET_META),
        )),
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
        Value::NativeFunction(Arc::new(
            NativeFn::new("hash-map", hash_map).with_metadata(&HASH_MAP_META),
        )),
    );
    env.set(
        "put".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("put", put_fn).with_metadata(&PUT_META),
        )),
    );
    env.set(
        "keys".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("keys", keys_fn).with_metadata(&KEYS_META),
        )),
    );
    env.set(
        "vals".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("vals", vals_fn).with_metadata(&VALS_META),
        )),
    );
    env.set(
        "dissoc".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("dissoc", dissoc_fn).with_metadata(&DISSOC_META),
        )),
    );

    // Vector operations
    env.set(
        "vector".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("vector", vector_fn).with_metadata(&VECTOR_META),
        )),
    );
    env.set(
        "vector-conj".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("vector-conj", vector_conj_fn).with_metadata(&VECTOR_CONJ_META),
        )),
    );
    env.set(
        "conj".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("conj", conj).with_metadata(&CONJ_META),
        )),
    );
    env.set(
        "into".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("into", into).with_metadata(&INTO_META),
        )),
    );
    env.set(
        "unique".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("unique", unique).with_metadata(&UNIQUE_META),
        )),
    );

    // Sequence generation and sorting
    env.set(
        "range".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("range", range_fn).with_metadata(&RANGE_META),
        )),
    );
    env.set(
        "slice".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("slice", slice_fn).with_metadata(&SLICE_META),
        )),
    );
    env.set(
        "sort".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("sort", sort_fn).with_metadata(&SORT_META),
        )),
    );
}

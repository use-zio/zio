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

fn force_thunk(thunk: Value, engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    let mut result = crate::eval::apply(thunk, Vec::new(), engine)?;
    loop {
        match result {
            TailResult::Value(value) => return Ok(value),
            TailResult::TailCall(function, args) => {
                result = crate::eval::apply(function, args, engine)?;
            }
            _ => {
                return Err(EvalError::custom(
                    "unexpected control result in lambda-list initform",
                ));
            }
        }
    }
}

fn arg_ref_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 3 {
        return Err(EvalError::wrong_arg_count(3, args.len()));
    }
    let index = match &args[1] {
        Value::Integer(index) if *index >= 0 => *index as usize,
        Value::Integer(_) => {
            return Err(EvalError::type_error(
                "non-negative integer",
                "negative integer",
            ));
        }
        other => {
            return Err(EvalError::type_error(
                "non-negative integer",
                other.value_type(),
            ));
        }
    };
    let value = match &args[0] {
        Value::List(items, None) => items.get(index),
        Value::Nil => None,
        other => return Err(EvalError::type_error("argument list", other.value_type())),
    };
    match value {
        Some(value) => Ok(value.clone()),
        None => force_thunk(args[2].clone(), engine),
    }
}

fn key_present_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let Value::Map(map) = &args[0] else {
        return Err(EvalError::type_error("map", args[0].value_type()));
    };
    Ok(Value::Boolean(map.contains_key(&args[1])))
}

fn key_ref_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 3 {
        return Err(EvalError::wrong_arg_count(3, args.len()));
    }
    let Value::Map(map) = &args[0] else {
        return Err(EvalError::type_error("map", args[0].value_type()));
    };
    match map.get(&args[1]) {
        Some(value) => Ok(value.clone()),
        None => force_thunk(args[2].clone(), engine),
    }
}
// ── Registration metadata (query service, ZIO-004) ─────────────────
// Static metadata is bound to the NativeFn identity at its registration
// site; the doc text follows `docs/libdoc-convention.md`, first line
// `(name args) — summary`.

static ARG_REF_META: NativeMetadata = NativeMetadata {
    params: &["args", "index", "default-thunk"],
    rest: None,
    doc: "(%arg-ref args index default-thunk) — compiler internal: read an optional argument by position, evaluating the zero-argument default thunk only when the argument is absent.",
    category: "compiler-internal",
};

static KEY_REF_META: NativeMetadata = NativeMetadata {
    params: &["keys", "key", "default-thunk"],
    rest: None,
    doc: "(%key-ref keys key default-thunk) — compiler internal: read a keyword argument, evaluating the zero-argument default thunk only when the key is absent.",
    category: "compiler-internal",
};

static KEY_PRESENT_META: NativeMetadata = NativeMetadata {
    params: &["keys", "key"],
    rest: None,
    doc: "(%key-present? keys key) — compiler internal: test whether the keyword argument map contains a key.",
    category: "compiler-internal",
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

static LENGTH_META: NativeMetadata = NativeMetadata {
    params: &["coll"],
    rest: None,
    doc: "(length coll) — 长度：nil 是 0，正列表取脊长，向量与字符串取元素数（ADR-053）。
非正列表（点对）无长度——类型化拒绝。
  (length nil)
  ;; => 0
  (length '(1 2 3))
  ;; => 3",
    category: "collections",
};

static APPEND_META: NativeMetadata = NativeMetadata {
    params: &[],
    rest: Some("list ..."),
    doc: "(append list ...) — CL append（ADR-053）：除最后一个参数外都必须正列表，末参可以是任意对象。
末参为表时并入，末参为原子时结果点对。
  (append '(1 2) '(3))
  ;; => (1 2 3)
  (append '(1 2) 3)
  ;; => (1 2 . 3)",
    category: "collections",
};

static MEMBER_META: NativeMetadata = NativeMetadata {
    params: &["item", "list"],
    rest: None,
    doc: "(member item list) — CL member（ADR-053）：返回首个匹配项起的尾子表，缺席返回 nil（非布尔）。
比较用 eql 语义（同型同值）。
  (member 2 '(1 2 3))
  ;; => (2 3)
  (member 9 '(1 2 3))
  ;; => nil",
    category: "collections",
};

static LIST_PARTS_META: NativeMetadata = NativeMetadata {
    params: &["list"],
    rest: None,
    doc: "(list-parts list) — 列表的形状（ADR-053）：两元素向量 =[脊 尾]=，正列表的尾是 nil，点对的尾是不正当尾。
非列表返回 nil（探针式原生）。
  (list-parts '(1 2 . 3))
  ;; => [1 2 3]",
    category: "collections",
};

static LIST_STAR_META: NativeMetadata = NativeMetadata {
    params: &[],
    rest: Some("item ..."),
    doc: "(list* item ...) — 构造点对（ADR-053）：末参是 cdr，其余是 car 脊。
  (list* 1 2 3)
  ;; => (1 2 . 3)
  (list* 1)
  ;; => 1",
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

static RESUME_META: NativeMetadata = NativeMetadata {
    params: &["k", "value"],
    rest: None,
    doc: "(resume k value) — 将一个值交付给 effect continuation。只接受单值恢复；行为与 `funcall` / `apply` 的续体调用一致。",
    category: "control",
};

static HANDLES_EFFECT_META: NativeMetadata = NativeMetadata {
    params: &["op"],
    rest: None,
    doc: "(%handles-effect? op) — 查询当前语言 handler 链是否会分派该操作（与 perform 同一分派规则：Symbol、Keyword 或内核 Effect 根实例；类对象是子句选择器，不是操作）；不查询 Scheduler 登记。",
    category: "control",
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
    doc: "(conj coll x) — 把 x 加进集合 coll，返回同类的新集合（ADR-069）。
类型保持：向量尾加、列表尾加、集合加入元素（已有成员则不变）、
映射并入条目（[k v] 对、映射或 nil）；nil 是空列表。恰好两个参数。

  (conj [1 2] 3)
  ;; => [1 2 3]
  (conj '(1 2) 3)
  ;; => (1 2 3)
  (conj #{1 2} 3)
  ;; => #{1 2 3}
  (conj {:a 1} [:b 2])
  ;; => {:a 1 :b 2}",
    category: "collections",
};

static INTO_META: NativeMetadata = NativeMetadata {
    params: &["to", "from"],
    rest: None,
    doc: "(into to from) — 把 from 的每个元素依次加进 to，返回同类的新集合（ADR-069）。
目标类型决定累加语义：列表/向量按序追加，集合收为成员，
映射收为条目（from 是映射则并入其条目，from 是序列则每项须为 [k v] 对）。
from 可以是列表、向量、集合或 nil。恰好两个参数。

  (into [1 2] '(3 4))
  ;; => [1 2 3 4]
  (into #{} [1 2])
  ;; => #{1 2}
  (into {} [[:a 1]])
  ;; => {:a 1}",
    category: "collections",
};

static SET_META: NativeMetadata = NativeMetadata {
    params: &[],
    rest: Some("item ..."),
    doc: "(set item …) — 以各参数为成员构造一个集合（ADR-069）。
读法 #{a b c} 展开为 (set a b c)。成员按给定顺序保留，重复成员只留一个。

  (set 1 2 3)
  ;; => #{1 2 3}",
    category: "collections",
};

static SET_CONJ_META: NativeMetadata = NativeMetadata {
    params: &["set", "item"],
    rest: None,
    doc: "(set-conj set item) — 集合 set 加入成员 item 后的新集合（ADR-069）。
成员已在集合中时集合不变（幂等）。恰好两个参数。

  (set-conj #{1 2} 3)
  ;; => #{1 2 3}",
    category: "collections",
};

static SET_DISJ_META: NativeMetadata = NativeMetadata {
    params: &["set", "item"],
    rest: None,
    doc: "(set-disj set item) — 集合 set 去掉成员 item 后的新集合（ADR-069）。
成员不在集合中时集合不变（缺席幂等）。恰好两个参数。

  (set-disj #{1 2 3} 2)
  ;; => #{1 3}",
    category: "collections",
};

static SET_CONTAINS_META: NativeMetadata = NativeMetadata {
    params: &["set", "item"],
    rest: None,
    doc: "(set-contains? set item) — item 是集合成员时为 true（ADR-069）。
恰好两个参数。

  (set-contains? #{1 2} 2)
  ;; => true",
    category: "collections",
};

static DISJ_META: NativeMetadata = NativeMetadata {
    params: &["set"],
    rest: Some("item ..."),
    doc: "(disj set item …) — 去掉给定成员后的集合（ADR-069）。
集合去成员、映射去键；缺席的成员/键是幂等的（集合不变）。
第一个参数必须是集合或映射。

  (disj #{1 2 3} 2)
  ;; => #{1 3}",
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
    doc: "(sort cmp coll) / (sort coll) — 返回排序后的新向量，排序稳定。
单参数形式用默认序（ADR-069）：数值按大小、字符串按码点、关键字按名，
三者各自内部全序；混合类型的集合默认 sort 是类型化错误。显式比较函数
永远可用。cmp 接收两个元素，返回 truthy 表示第一个元素应排在第二个之前；
cmp 的函数体支持尾调用。接受列表、向量与集合。

  (sort [3 1 2])
  ;; => [1 2 3]
  (sort [\"b\" \"a\"])
  ;; => [\"a\" \"b\"]",
    category: "collections",
};

// ── Conj / Into / Unique ───────────────────────────────────────────

/// The elements of a collection as a vector, whatever kind it is.
///
/// ADR-069: a set is a collection of its members (in the order they
/// were added); a map is a table of *entries*, not a sequence of
/// elements, so it does not come through here — the map-shaped
/// operations (`conj` on a map, `into` a map) read their entries
/// through `map_entries` instead.
fn elements(value: &Value) -> Result<Vector<Value>, EvalError> {
    match value {
        Value::List(items, _) | Value::Vector(items) => Ok((**items).clone()),
        Value::Nil => Ok(Vector::new()),
        Value::Set(set) => Ok(set.items().clone()),
        Value::Map(_) => Err(EvalError::custom(
            "into: from must be a list, vector, set or nil, got map",
        )),
        other => Err(EvalError::type_error(
            "sequential or map",
            other.value_type(),
        )),
    }
}

/// The entries of a map as `[key value]` pair vectors.
fn map_entries(map: &HashMap<Value, Value>) -> Vector<Value> {
    map.iter()
        .map(|(key, value)| Value::Vector(Arc::new(vector![key.clone(), value.clone()])))
        .collect()
}

/// A `[key value]` pair, read from a two-element vector or a
/// two-element proper list — the shape `conj` and `into` accept as one
/// map entry.
fn pair_of(value: &Value) -> Option<(Value, Value)> {
    match value {
        Value::Vector(items) if items.len() == 2 => Some((items[0].clone(), items[1].clone())),
        Value::List(items, None) if items.len() == 2 => Some((items[0].clone(), items[1].clone())),
        _ => None,
    }
}

/// `(conj coll x)` — add `x` to `coll`, keeping the collection's kind.
///
/// ADR-069: the operation is type-preserving. A vector stays a vector
/// and a list stays a list (a list of pairs that came back as a vector
/// would break `cons` and `first` on the next line of the same
/// program); a set stays a set and gains the element; a map stays a
/// map and gains the entry. The old pair-vector degradation —
/// `(conj {:a 1} [:b 2])` → `[[:a 1] [:b 2]]` — is gone.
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
        Value::Vector(items) => {
            let mut items = (**items).clone();
            items.push_back(args[1].clone());
            Ok(Value::Vector(Arc::new(items)))
        }
        // ADR-069: a set stays a set — the element joins the members.
        // Adding a member that is already there changes nothing.
        Value::Set(set) => Ok(Value::Set(Arc::new(set.insert(args[1].clone())))),
        // ADR-069: a map stays a map — the entry is merged in. A
        // `[key value]` pair is one entry, a map is a batch of entries,
        // and nil is the empty batch (nothing to merge).
        Value::Map(map) => {
            let mut merged = map.clone();
            match &args[1] {
                Value::Map(other) => {
                    for (key, value) in other.iter() {
                        merged.insert(key.clone(), value.clone());
                    }
                }
                Value::Nil => {}
                entry => {
                    let Some((key, value)) = pair_of(entry) else {
                        return Err(EvalError::type_error(
                            "a [key value] pair, a map, or nil",
                            entry.value_type(),
                        ));
                    };
                    merged.insert(key, value);
                }
            }
            Ok(Value::Map(merged))
        }
        // ADR-053: nil is the empty list, so appending to it appends to
        // the empty list.
        Value::Nil => {
            let mut items = Vector::new();
            items.push_back(args[1].clone());
            Ok(Value::from_spine(Arc::new(items)))
        }
        other => Err(EvalError::type_error("collection", other.value_type())),
    }
}

/// `(into to from)` — add every element of `from` to `to`, keeping
/// `to`'s kind.
///
/// ADR-069: the *target* decides what the accumulation means. A list
/// or a vector target takes the elements of `from` in order; a set
/// target takes them as members; a map target takes them as entries —
/// a map source merges its own entries, and a sequence source must
/// hold `[key value]` pairs.
pub fn into(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    match &args[0] {
        Value::List(items, _) => {
            let additions = elements(&args[1])?;
            let mut items = (**items).clone();
            for item in additions {
                items.push_back(item);
            }
            Ok(Value::from_spine(Arc::new(items)))
        }
        Value::Vector(items) => {
            let additions = elements(&args[1])?;
            let mut items = (**items).clone();
            for item in additions {
                items.push_back(item);
            }
            Ok(Value::Vector(Arc::new(items)))
        }
        // ADR-069: a set target collects the elements as members.
        Value::Set(set) => {
            let additions = elements(&args[1])?;
            let mut out = set.as_ref().clone();
            for item in additions {
                out = out.insert(item);
            }
            Ok(Value::Set(Arc::new(out)))
        }
        // ADR-069: a map target collects *entries*. A map source merges
        // its own entries; a sequence source must hold `[key value]`
        // pairs — `(into {} [[:a 1]])` is the map-entry source.
        Value::Map(map) => {
            let mut merged = map.clone();
            match &args[1] {
                Value::Map(other) => {
                    for (key, value) in other.iter() {
                        merged.insert(key.clone(), value.clone());
                    }
                }
                Value::Nil => {}
                source => {
                    for entry in elements(source)? {
                        let Some((key, value)) = pair_of(&entry) else {
                            return Err(EvalError::type_error(
                                "a [key value] pair",
                                entry.value_type(),
                            ));
                        };
                        merged.insert(key, value);
                    }
                }
            }
            Ok(Value::Map(merged))
        }
        // ADR-053: nil is the empty list.
        Value::Nil => {
            let additions = elements(&args[1])?;
            let mut items = Vector::new();
            for item in additions {
                items.push_back(item);
            }
            Ok(Value::from_spine(Arc::new(items)))
        }
        other => Err(EvalError::type_error("collection", other.value_type())),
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
    // A map contributes its entries as `[key value]` pairs — the same
    // shape `elements` gives for every other collection.
    let items = match &args[0] {
        Value::Map(map) => map_entries(map),
        other => elements(other)?,
    };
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

// ── Sets (ADR-069) ─────────────────────────────────────────────────

/// `(set item …)` — a set holding the given members.
///
/// The reader expands `#{a b c}` to `(set a b c)`, so this is the
/// constructor the literal goes through. Members keep the order they
/// were given in; a member that is already there is not added twice.
pub fn set_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    Ok(Value::set(args.iter().cloned()))
}

/// `(set-conj set item)` — the set with `item` added.
///
/// ADR-069: adding a member that is already there changes nothing
/// (the member keeps its place, the set comes back equal).
pub fn set_conj(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let set = match &args[0] {
        Value::Set(set) => set,
        other => return Err(EvalError::type_error("set", other.value_type())),
    };
    Ok(Value::Set(Arc::new(set.insert(args[1].clone()))))
}

/// `(set-disj set item)` — the set without `item`.
///
/// ADR-069: removing a member that is not there is a no-op — the
/// absent key is idempotent.
pub fn set_disj(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let set = match &args[0] {
        Value::Set(set) => set,
        other => return Err(EvalError::type_error("set", other.value_type())),
    };
    Ok(Value::Set(Arc::new(set.remove(&args[1]))))
}

/// `(set-contains? set item)` — true when `item` is a member.
pub fn set_contains(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let set = match &args[0] {
        Value::Set(set) => set,
        other => return Err(EvalError::type_error("set", other.value_type())),
    };
    Ok(Value::Boolean(set.contains(&args[1])))
}

/// `(disj set item …)` — the collection without the given members.
///
/// ADR-069: on a set, the members are removed and a member that is not
/// there is a no-op. On a map, the keys are removed (the Clojure
/// reading) and an absent key is a no-op too. Anything else is a
/// typed refusal — `disj` is not a general-purpose "remove" for
/// scalars.
pub fn disj(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() < 2 {
        return Err(EvalError::wrong_arg_count_min(2, args.len()));
    }
    match &args[0] {
        Value::Set(set) => {
            let mut out = set.as_ref().clone();
            for item in &args[1..] {
                out = out.remove(item);
            }
            Ok(Value::Set(Arc::new(out)))
        }
        Value::Map(map) => {
            let mut out = map.clone();
            for key in &args[1..] {
                out = out.without(key);
            }
            Ok(Value::Map(out))
        }
        other => Err(EvalError::type_error("set or map", other.value_type())),
    }
}

// ── Cons / List Operations ─────────────────────────────────────────

/// `(cons x y)` — the CL pair constructor (ADR-053): `y` may be ANY
/// object. A proper list grows at the front; a dotted list keeps its
/// tail; an atom becomes the tail of a one-spine pair.
///
/// The normalization invariants live in `Value::dotted`, so this is
/// one call: a `Nil` tail strips to a proper list, a `List` tail
/// flattens into the spine, and an atom tail stays an atom.
pub fn cons(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    Ok(Value::dotted(im::vector![args[0].clone()], args[1].clone()))
}

/// `(car list)` — the first element of a list or pair.
///
/// ADR-053: nil IS the empty list, so `(car nil)` is the CL refusal —
/// a type error naming the empty list (CL raises a TYPE-ERROR for
/// `(car nil)`), not a "not a list" complaint about a non-list value.
pub fn car(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    match &args[0] {
        Value::List(l, _) => l
            .front()
            .cloned()
            .ok_or_else(|| EvalError::type_error("non-empty list", "nil")),
        Value::Nil => Err(EvalError::type_error("non-empty list", "nil")),
        other => Err(EvalError::type_error("list", other.value_type())),
    }
}

/// `(cdr list)` — the rest of a list or pair. A one-spine pair returns
/// the tail ITSELF (`(cdr '(1 . 2))` → 2, CL semantics); a longer pair
/// keeps its tail.
pub fn cdr(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    match &args[0] {
        Value::List(l, tail) => {
            if l.is_empty() {
                return Ok(Value::Nil);
            }
            let mut rest = (**l).clone();
            rest.pop_front();
            match tail {
                Some(t) => {
                    if rest.is_empty() {
                        // (cdr '(1 . 2)) → 2 — the tail is the rest.
                        Ok((**t).clone())
                    } else {
                        Ok(Value::dotted(rest, (**t).clone()))
                    }
                }
                None => Ok(Value::from_spine(Arc::new(rest))),
            }
        }
        Value::Nil => Ok(Value::Nil), // (cdr nil) → nil
        other => Err(EvalError::type_error("list", other.value_type())),
    }
}

/// `(list a b c)` — a proper list; the empty list is `nil` (CL `'()` =
/// nil, ADR-053).
pub fn list(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    Ok(Value::list(args.iter().cloned()))
}

/// `(length coll)` — the CL length: `nil` is 0, a proper list is its
/// spine length, a vector or string is its element count. An improper
/// list has no length — a typed refusal, not a guess.
pub fn length(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    match &args[0] {
        Value::Nil => Ok(Value::Integer(0)),
        Value::List(items, None) => Ok(Value::Integer(items.len() as i64)),
        Value::List(_, Some(_)) => Err(EvalError::custom(
            "length is undefined for an improper list; use car/cdr to walk it",
        )),
        Value::Vector(items) => Ok(Value::Integer(items.len() as i64)),
        Value::String(s) => Ok(Value::Integer(s.chars().count() as i64)),
        other => Err(EvalError::type_error(
            "list, vector or string",
            other.value_type(),
        )),
    }
}

/// `(append coll …)` — the CL append: every argument but the last must
/// be a proper list (or `nil`); the last may be ANY object, so
/// `(append '(1 2) 3)` is the pair `(1 2 . 3)` and `(append 5)` is 5.
pub fn append(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    let mut spine: Vector<Value> = Vector::new();
    let Some((last, prefixes)) = args.split_last() else {
        // (append) → nil
        return Ok(Value::Nil);
    };
    for prefix in prefixes {
        match prefix {
            Value::Nil => {}
            Value::List(items, None) => spine.extend(items.iter().cloned()),
            Value::List(_, Some(_)) => {
                return Err(EvalError::custom(
                    "append accepts a proper list before the last argument",
                ));
            }
            other => {
                return Err(EvalError::type_error("proper list", other.value_type()));
            }
        }
    }
    Ok(Value::dotted(spine, last.clone()))
}

/// `(list-parts list)` — the shape of a list: a two-element vector
/// `[spine tail]`, where the tail is `nil` for a proper list and the
/// improper tail for a dotted one (ADR-053). The compiler's constant
/// tagging needs both halves; a non-list is a typed refusal.
pub fn list_parts_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    match &args[0] {
        Value::Nil => Ok(Value::Vector(Arc::new(vector![
            Value::Vector(Arc::new(Vector::new())),
            Value::Nil,
        ]))),
        Value::List(items, tail) => Ok(Value::Vector(Arc::new(vector![
            Value::Vector(Arc::new((**items).clone())),
            tail.as_deref().cloned().unwrap_or(Value::Nil),
        ]))),
        // A non-list answers nil — the native is a probe the compiler
        // uses to tell a dotted list from a proper one.
        _ => Ok(Value::Nil),
    }
}

/// `(list* a b c)` — the CL list constructor with a tail: the last
/// argument is the cdr, the rest are the car spine. `(list* x)` is x.
pub fn list_star(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.is_empty() {
        return Err(EvalError::wrong_arg_count_min(1, 0));
    }
    let (last, spine) = args.split_last().expect("length checked");
    let items: Vector<Value> = spine.iter().cloned().collect();
    Ok(Value::dotted(items, last.clone()))
}

/// `(member item list)` — the CL member: the TAIL of the list starting
/// at the first element that matches, or `nil` when there is none. The
/// comparison is `eql` semantics (same type, same value).
pub fn member(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let needle = &args[0];
    let items = match &args[1] {
        Value::Nil => return Ok(Value::Nil),
        Value::List(items, None) => (**items).clone(),
        Value::List(_, Some(_)) => {
            return Err(EvalError::custom(
                "member is undefined for an improper list",
            ));
        }
        other => return Err(EvalError::type_error("list", other.value_type())),
    };
    for (index, item) in items.iter().enumerate() {
        if crate::builtins::predicates::is_eql(item, needle) {
            // The tail sublist — CL returns the rest of the list, not a
            // boolean.
            let mut rest: Vector<Value> = Vector::new();
            for element in items.iter().skip(index) {
                rest.push_back(element.clone());
            }
            return Ok(Value::from_spine(Arc::new(rest)));
        }
    }
    Ok(Value::Nil)
}

// ── Sequence Operations ────────────────────────────────────────────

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
            // A dotted argument list spreads its tail as the last
            // argument (ADR-053): (apply f '(1 2 . 3)) calls f with 1, 2
            // and 3.
            Value::List(v, tail) => {
                arg_list.extend(v.iter().cloned());
                if let Some(t) = tail {
                    arg_list.push((**t).clone());
                }
            }
            Value::Vector(v) => arg_list.extend(v.iter().cloned()),
            // ADR-053: nil is the empty list — applying over it calls
            // the function with no arguments.
            Value::Nil => {}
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
pub fn resume_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    if !matches!(args[0], Value::Continuation(_)) {
        return Err(EvalError::type_error(
            "effect continuation",
            args[0].value_type(),
        ));
    }
    // P0-5 ③: `resume` is the effect-continuation delivery builtin
    // (ADR-043 S1). A whole `call/cc` continuation is not an effect k —
    // delivering through resume would fake a second resume surface for
    // the WP-06 capture. Invoke call/cc continuations directly (`(k v)`,
    // `funcall`) as before; resume stays effect-only.
    if let Value::Continuation(cont) = &args[0]
        && !cont.is_delimited()
    {
        return Err(EvalError::invalid_form(
            "resume requires a delimited effect continuation; a call/cc whole continuation is invoked directly",
        ));
    }
    crate::vm::engine::call_value(args[0].clone(), vec![args[1].clone()], engine)
}

/// `(resume-with k thunk)` — ADR-088 §3: run the zero-arg `thunk` inside
/// the dynamic domain restored at the suspended point and deliver its
/// result value sequence — zero values included — at the perform point
/// (the restored request frame), so the body continues from there. The
/// thunk may trigger effects or conditions in that domain; failures
/// follow the suspended point's dynamic chain. The native body has no VM
/// state, so the request rides the error channel to the nearest VM call
/// site (the same conversion face `#'perform` uses), which runs the gate
/// stack — barrier, extent, effect_resumable, closed, &once (LAST:
/// refusal-before-consumption) — captures the caller's rest as the
/// pending target, and raises the transfer.
static RESUME_WITH_META: NativeMetadata = NativeMetadata {
    params: &["k", "thunk"],
    rest: None,
    doc: "(resume-with k thunk) — ADR-088 §3: 在挂起点恢复后的动态域执行零参 thunk，把结果值序列原样交付给请求点（包含零值）；允许在该域触发效应或条件，失败按挂起点的动态链处理。k 是子句局部 #'resume 句柄；throw-to k err 即 (resume-with k (fn [] (error err))) 的标准快捷。",
    category: "effects",
};

pub fn resume_with_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let continuation = match &args[0] {
        Value::Continuation(cont) if cont.is_delimited() => (**cont).clone(),
        Value::Continuation(_) => {
            return Err(EvalError::invalid_form(
                "resume-with requires a delimited effect continuation; a call/cc whole continuation is invoked directly",
            ));
        }
        other => {
            return Err(EvalError::type_error(
                "effect continuation",
                other.value_type(),
            ));
        }
    };
    // A compiled zero-arg thunk enters as a normal VM call on the owning
    // loop (the restored request frame is its caller). An AST-face
    // function (e.g. a stdlib-defined throw-to closure) is accepted too —
    // the acceptance runs it through the nested shared-chain fallback,
    // whose documented limit is that a perform inside it cannot reach a
    // handle exit (the S1 boundary).
    if !matches!(&args[1], Value::Function(_) | Value::NativeFunction(_)) {
        return Err(EvalError::type_error(
            "zero-arg thunk",
            args[1].value_type(),
        ));
    }
    Err(EvalError::resume_with_request(
        continuation,
        args[1].clone(),
    ))
}

/// `(throw-to k err)` — ADR-088 §3: the standard shortcut for injecting
/// an exception at the suspended point. The thrown value rides the same
/// request channel UNCONVERTED; the resume point's dispatch applies the
/// `do_error_fn` contract: a kernel Error instance enters the ONE class
/// dispatch with the abortive mode over the RESTORED chain, a non-Error
/// kernel-Effect instance is refused typed, and every other value keeps
/// the legacy message face — unwinding the suspended point's dynamic
/// chain (catch at the suspended point, cleanups, outward escape).
static THROW_TO_META: NativeMetadata = NativeMetadata {
    params: &["k", "err"],
    rest: None,
    doc: "(throw-to k err) — ADR-088 §3: 在挂起点直接注入异常的标准快捷。恢复点的分发按 do_error_fn 合同处理 err：kernel Error 实例走恢复链上的唯一类分派（abortive），非 Error 的 kernel-Effect 实例拒绝，其余保持 legacy message 面——沿挂起点的动态链解缠（catch at the suspended point）。",
    category: "effects",
};

pub fn throw_to_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let continuation = match &args[0] {
        Value::Continuation(cont) if cont.is_delimited() => (**cont).clone(),
        Value::Continuation(_) => {
            return Err(EvalError::invalid_form(
                "throw-to requires a delimited effect continuation; a call/cc whole continuation is invoked directly",
            ));
        }
        other => {
            return Err(EvalError::type_error(
                "effect continuation",
                other.value_type(),
            ));
        }
    };
    Err(EvalError::throw_to_request(continuation, args[1].clone()))
}

/// `(discard k)` — ADR-088 §3: close all aliases atomically (one shared
/// close state per slice) and end the still-owned suspended activation
/// innermost-first, exactly once, reusing the normal dissolution
/// primitives. Idempotent: a second close is a no-op. Resuming a closed
/// handle reports `effect-continuation-closed` at every invoke face,
/// ordered before the &once commit. A running branch has taken over its
/// own exit obligations at resume commit — closing only blocks later
/// resumes.
static DISCARD_META: NativeMetadata = NativeMetadata {
    params: &["k"],
    rest: None,
    doc: "(discard k) — ADR-088 §3: 关闭全部别名，按内到外结束尚由它拥有的挂起激活，返回 nil。已关闭时重复调用无副作用；恢复已关闭句柄报 effect-continuation-closed。正在运行的分支已接管自己的退出义务，关闭句柄只阻止后续恢复。",
    category: "effects",
};

pub fn discard_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    // ADR-088 §5.3: the handle is BORROWED, not cloned — the close gate
    // and the takedown both work through the shared Rc state and the
    // snapshot's own vec.
    let continuation = match &args[0] {
        Value::Continuation(cont) if cont.is_delimited() => &**cont,
        Value::Continuation(_) => {
            return Err(EvalError::invalid_form(
                "discard requires a delimited effect continuation; a call/cc whole continuation is invoked directly",
            ));
        }
        other => {
            return Err(EvalError::type_error(
                "effect continuation",
                other.value_type(),
            ));
        }
    };
    // Idempotent: a second close is a no-op (原子关闭全部别名). The
    // ownership/host verification (barrier mark, run token, fiber) runs
    // BEFORE any alias is closed and ONLY when actual cleanup obligations
    // remain (a resume commit transferred them to the live branch; closing
    // then is a pure flag flip that only blocks later resumes) — so a
    // refused unauthorized discard leaves the handle fully open for its
    // legitimate owner to close or resume (ADR-088 §5.3).
    if continuation.is_closed() {
        return Ok(Value::Nil);
    }
    if continuation.has_owned_obligations() {
        crate::vm::engine::discard_ownership_check(continuation)?;
    }
    let owned = continuation.close_handle();
    if owned {
        // 结束尚由它拥有的挂起激活（内到外，恰好一次）。
        crate::vm::engine::discard_owned_extents(engine, continuation)?;
    }
    Ok(Value::Nil)
}

/// `(with-handler handler thunk)` — ADR-088 §1: the plain-function
/// installer. `handler` is the first-class value the `(handler …)`
/// special form builds (a compiled one-thunk closure); installing it
/// and calling the zero-arg `thunk` is exactly a funcall of that
/// closure, so the native face adds only the arity/type contract and
/// delegates — there is no second install surface.
static WITH_HANDLER_META: NativeMetadata = NativeMetadata {
    params: &["handler", "thunk"],
    rest: None,
    doc: "(with-handler handler thunk) — 安装一等处理器 handler 并调用零参 thunk（ADR-088 §1）。handler 是 (handler clause...) 构造的普通函数值：每次安装重新进入安装点动态环境，处理器身份与操作身份保持稳定。",
    category: "effects",
};

/// ADR-088 §1: the ONE arity/type contract for the `with-handler`
/// operands, shared verbatim by every call entry that recognizes the
/// primitive — the native body (`with_handler_fn`), and the VM's
/// same-frame interceptions (exec_call's direct face and
/// dispatch_call_primitive's funcall/apply face). Validation only:
/// borrows the operand slice, allocates nothing.
pub(crate) fn validate_with_handler_operands(args: &[Value]) -> Result<(), EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    if !matches!(args[0], Value::Function(_)) {
        return Err(EvalError::type_error(
            "a handler value built by the handler form",
            args[0].value_type(),
        ));
    }
    if !matches!(args[1], Value::Function(_) | Value::NativeFunction(_)) {
        return Err(EvalError::type_error(
            "zero-arg thunk",
            args[1].value_type(),
        ));
    }
    Ok(())
}

pub fn with_handler_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    validate_with_handler_operands(args)?;
    funcall_fn(args, engine)
}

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

/// `(perform op arg ...)` — raise a computational effect as a normal
/// function (S2 普通函数化, Plan A #622 裁定). The syntax face compiles
/// `(perform …)` straight to the VM's `Perform` instruction; this slot
/// makes `#'perform` a first-class function value so the direct, `#'`,
/// `funcall` and `apply` routes stay semantically equivalent. The native
/// body has no VM state, so it raises the evaluated op and arguments as a
/// request along the error channel; the nearest VM call site (the
/// in-frame funcall/apply dispatch) runs the same dispatch as the
/// instruction. A native HOF callback face that catches the request has
/// no handle exit in reach — the typed ADR-043 S1 boundary refusal.
static PERFORM_META: NativeMetadata = NativeMetadata {
    params: &["op"],
    rest: Some("arg ..."),
    doc: "(perform op arg ...) — raise the effect `op` with arguments, dispatching to the nearest dynamic handle clause. op is a symbol or keyword, or — as the only argument — a ZOS instance of the kernel Effect root (see make-effect); evaluated first, then the arguments left to right. The clause receives the resumed value's deliverer k plus the arguments (an instance event delivers the instance alone). Equivalent across direct call, #'perform, funcall, and apply. Example: (handle (perform :ask 7) (:on :ask [n] k (* n 2))) => 14.",
    category: "effects",
};

static SIGNAL_META: NativeMetadata = NativeMetadata {
    params: &["condition"],
    rest: None,
    doc: "(signal condition) — ADR-088 §2: deliver a condition instance through the instance dispatch with the signal mode. condition must be a ZOS instance of the kernel Effect root (Condition and Error subclasses included); a matched clause (exact instance, class clause by CPL, or &else) receives the instance alone and may resume; unmatched, the signal point evaluates to nil and the dynamic range continues. See also error, which delivers Error-root instances abortively.",
    category: "effects",
};

pub fn perform_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.is_empty() {
        return Err(EvalError::wrong_arg_count_min(1, 0));
    }
    // ADR-088 §2: same resolution rule as the syntax face — symbol or
    // keyword ids carry the payload; a kernel-Effect instance must be
    // the only argument; everything else is the typed refusal. The
    // native body has no VM state, so the resolved request still rides
    // the error channel to the nearest VM call site.
    let (op, payload) = crate::vm::engine::resolve_perform_op(args[0].clone(), args[1..].to_vec())?;
    Err(EvalError::PerformRequest(Box::new(
        crate::error::PerformRequest {
            op,
            args: payload,
            span: crate::error::SpanContext::DUMMY,
            mode: crate::error::DeliveryMode::Perform,
            root_consult: false,
        },
    )))
}

/// `(signal condition)` — ADR-088 §2: deliver a condition instance
/// through the ONE instance dispatch, with the signal delivery mode.
/// The condition must be a ZOS instance of the kernel `Effect` root
/// (symbols and keywords are `perform` operation ids, not conditions —
/// the legacy symbol condition system stays on `signal-condition!`).
///
/// The native only MINTS the request: the single selection walk runs in
/// the VM dispatch that owns the dynamic chain, which reads the mode off
/// the request — unmatched it delivers `nil` at the signal point and the
/// dynamic range continues, matched it runs the clause exactly like
/// `perform`, resumable. No native-side handler probe ever pre-empts
/// that walk.
pub fn signal_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    if crate::zos::class::is_lexical_effect_tag(&args[0]) {
        // ADR-088 §2: the signal/error face delivers REAL condition
        // instances only — a make-effect lexical label is a perform
        // id (identity tag with a user payload), never a condition.
        return Err(EvalError::invalid_form(format!(
            "invalid-effect-id: {} is a make-effect lexical label, not a condition instance (signal delivers an instance of a class under the kernel Effect root)",
            crate::zos::object::value_short(&args[0])
        )));
    }
    if crate::zos::class::effect_instance_class(&args[0]).is_none() {
        return Err(EvalError::invalid_form(format!(
            "invalid-effect-id: {} is not a condition instance (signal delivers a ZOS instance of the kernel Effect root as its only argument)",
            crate::zos::object::value_short(&args[0])
        )));
    }
    Err(EvalError::PerformRequest(Box::new(
        crate::error::PerformRequest {
            op: args[0].clone(),
            args: Vec::new(),
            span: crate::error::SpanContext::DUMMY,
            mode: crate::error::DeliveryMode::Signal,
            root_consult: false,
        },
    )))
}

pub fn handles_effect_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    // ADR-088 §2: same dispatch rule as `perform` — symbol, keyword, or
    // a kernel-Effect instance; a class object is a selector, never an
    // op, so it is refused here too.
    let op = match &args[0] {
        value @ (Value::Symbol(_) | Value::Keyword(_)) => value.clone(),
        value if crate::zos::class::effect_instance_class(value).is_some() => value.clone(),
        other => {
            return Err(EvalError::invalid_form(format!(
                "invalid-effect-id: {} is not an effect operation id (a symbol, a keyword, or an instance of the kernel Effect root)",
                crate::zos::object::value_short(other)
            )));
        }
    };
    Ok(Value::Boolean(crate::vm::engine::handles_effect_current(
        &op,
    )))
}

/// `(make-effect [name])` — ADR-088 §2: allocate a fresh lexical effect
/// tag. The optional name is diagnostics only — matching uses identity —
/// so every call yields a distinct identity whose display equals every
/// other label's (`#<Effect>`), and the three id kinds (keyword, symbol,
/// made label) stay fully independent. The tag is a ZOS instance of the
/// kernel `Effect` root with the name in its readonly diagnostic slot,
/// so instance perform/class-clause dispatch sees exactly the shape
/// ADR-088 §2 prescribes.
static MAKE_EFFECT_META: NativeMetadata = NativeMetadata {
    params: &["name"],
    rest: None,
    doc: "(make-effect [name]) — 分配一个新的词法效应标签（ADR-088 §2）。名称仅供诊断；匹配用标签身份，两次调用即使同名也是不同身份。关键字、符号与标签身份互相独立。标签是内核 Effect 根的实例，其 name 槽只读。",
    category: "effects",
};

pub fn make_effect_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() > 1 {
        return Err(EvalError::wrong_arg_count_range(0, 1, args.len()));
    }
    let name = match args.first() {
        None | Some(Value::Nil) => Value::Nil,
        Some(value @ (Value::Symbol(_) | Value::Keyword(_) | Value::String(_))) => value.clone(),
        Some(other) => {
            return Err(EvalError::invalid_form(format!(
                "make-effect name is for diagnostics only and must be a symbol, keyword or string, got {}",
                other.value_type()
            )));
        }
    };
    let Some(class) = crate::zos::class::effect_root(engine.env()) else {
        return Err(EvalError::custom(
            "make-effect requires the bootstrapped kernel Effect root (ADR-088 §2)",
        ));
    };
    let mut instance = crate::value::ZosInstance::new(class);
    // ADR-088 §2: the mint mark — the ONLY place a lexical label is
    // born. The header bit, not the class identity, is what separates
    // a label from a real `(make-instance Effect)`.
    instance.header.flags = instance
        .header
        .flags
        .with(crate::zos::object::ObjectFlags::EFFECT_TAG);
    instance.slots.borrow_mut().insert("name".into(), name);
    Ok(Value::object(Box::new(instance)))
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
        // ADR-053: nil is the empty list — it has no elements.
        Value::Nil => match default {
            Some(d) => Ok(d.clone()),
            None => Err(EvalError::custom("index out of range")),
        },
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
        // ADR-069: a set holds no associated values — membership is
        // `contains?` / `set-contains?`, not a lookup.
        Value::Set(_) => Err(EvalError::custom(
            "get: a set has no associated values; use contains? for membership",
        )),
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
        // ADR-069: a set counts its members.
        Value::Set(set) => set.len() as i64,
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
        // ADR-053: nil is the empty list — slicing it yields nothing.
        Value::Nil => Ok(Value::Nil),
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

/// The domains the default order can sort (ADR-069): numbers, strings
/// (code-point order) and keywords (name order). Each domain is a
/// total order on its own; a collection mixing them has no default
/// order and is a typed refusal.
#[derive(Clone, Copy, PartialEq, Eq)]
enum DefaultOrder {
    Number,
    String,
    Keyword,
}

impl DefaultOrder {
    /// The domain `value` belongs to, if any.
    fn of(value: &Value) -> Option<DefaultOrder> {
        match value {
            Value::Integer(_) | Value::Float(_) | Value::BigInt(_) | Value::Rational(_) => {
                Some(DefaultOrder::Number)
            }
            Value::String(_) => Some(DefaultOrder::String),
            Value::Keyword(_) => Some(DefaultOrder::Keyword),
            _ => None,
        }
    }
}

/// The default order over two elements of the same domain.
fn compare_default(
    a: &Value,
    b: &Value,
    order: DefaultOrder,
) -> Result<std::cmp::Ordering, EvalError> {
    match order {
        // The numeric tower has its own comparison (exactness rules
        // included); map it onto the std ordering.
        DefaultOrder::Number => Ok(match crate::builtins::numeric::compare(a, b)? {
            crate::builtins::numeric::Order::Less => std::cmp::Ordering::Less,
            crate::builtins::numeric::Order::Equal => std::cmp::Ordering::Equal,
            crate::builtins::numeric::Order::Greater => std::cmp::Ordering::Greater,
        }),
        // Rust compares strings byte-wise; UTF-8 byte order is code
        // point order, so this is the code-point order the clause
        // names.
        DefaultOrder::String => {
            let (Value::String(x), Value::String(y)) = (a, b) else {
                unreachable!("domain checked before the comparison")
            };
            Ok(x.cmp(y))
        }
        DefaultOrder::Keyword => {
            let (Value::Keyword(x), Value::Keyword(y)) = (a, b) else {
                unreachable!("domain checked before the comparison")
            };
            Ok(x.cmp(y))
        }
    }
}

/// The one domain the whole collection belongs to — a typed refusal
/// when the collection mixes domains or holds a value no default
/// order covers.
fn default_order_of(items: &[Value]) -> Result<Option<DefaultOrder>, EvalError> {
    let mut domain: Option<DefaultOrder> = None;
    for item in items {
        let Some(item_domain) = DefaultOrder::of(item) else {
            return Err(EvalError::type_error(
                "a collection of numbers, strings or keywords (one kind at a time)",
                item.value_type(),
            ));
        };
        match domain {
            None => domain = Some(item_domain),
            Some(current) if current == item_domain => {}
            Some(_) => {
                return Err(EvalError::type_error(
                    "a collection of numbers, strings or keywords (one kind at a time)",
                    "a mixed collection",
                ));
            }
        }
    }
    Ok(domain)
}

/// (sort cmp coll) → sorted vector — stable sort using comparator.
/// Comparator is a function (fn [a b] ...) returning boolean (true if a < b).
pub fn sort_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    // (sort coll) uses the default order (ADR-069): numbers, strings
    // and keywords each have one, and a collection mixing them is a
    // typed refusal. (sort cmp coll) is the explicit form — a user
    // comparator is always available and always wins.
    if args.is_empty() {
        return Err(EvalError::wrong_arg_count_min(1, 0));
    }
    if args.len() > 2 {
        return Err(EvalError::wrong_arg_count_range(1, 2, args.len()));
    }
    let (cmp, coll_arg) = if args.len() == 2 {
        (Some(args[0].clone()), &args[1])
    } else {
        (None, &args[0])
    };
    let coll = match coll_arg {
        Value::List(v, _) | Value::Vector(v) => (**v).clone(),
        // ADR-069: a set is a collection too — sorting it gives the
        // same vector the members would sort into.
        Value::Set(set) => set.items().clone(),
        // ADR-053: nil is the empty list — sorting it yields nothing.
        Value::Nil => return Ok(Value::Nil),
        other => return Err(EvalError::type_error("sequential", other.value_type())),
    };
    let mut items: Vec<Value> = coll.into_iter().collect();
    match cmp {
        // The explicit comparator: a user function whose body may be a
        // tail call; its TailResult must be trampolined, not dropped
        // (same hazard as and/or).
        Some(cmp) => {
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
        }
        // The default order: one homogeneous domain, checked over the
        // whole collection before any comparison happens.
        None => {
            let Some(domain) = default_order_of(&items)? else {
                return Ok(Value::Vector(Arc::new(items.into_iter().collect())));
            };
            for i in 1..items.len() {
                let mut j = i;
                while j > 0 {
                    if compare_default(&items[j], &items[j - 1], domain)?
                        == std::cmp::Ordering::Less
                    {
                        items.swap(j - 1, j);
                        j -= 1;
                    } else {
                        break;
                    }
                }
            }
        }
    }
    Ok(Value::Vector(Arc::new(items.into_iter().collect())))
}

pub fn register(env: &Gc<Env>) {
    // Cons / List
    env.set_fn(
        "cons".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("cons", cons).with_metadata(&CONS_META),
        )),
    );
    env.set_fn(
        "car".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("car", car).with_metadata(&CAR_META))),
    );
    env.set_fn(
        "cdr".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("cdr", cdr).with_metadata(&CDR_META))),
    );
    env.set_fn(
        "list".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("list", list).with_metadata(&LIST_META),
        )),
    );
    // ADR-053 别名层/点对语义: the CL list natives, natively
    // registered — length, append, member (tail-returning), list*
    // (pair constructor) and mapcar (the CL spelling of map).
    env.set_fn(
        "length".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("length", length).with_metadata(&LENGTH_META),
        )),
    );
    env.set_fn(
        "append".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("append", append).with_metadata(&APPEND_META),
        )),
    );
    env.set_fn(
        "member".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("member", member).with_metadata(&MEMBER_META),
        )),
    );
    env.set_fn(
        "list-parts".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("list-parts", list_parts_fn).with_metadata(&LIST_PARTS_META),
        )),
    );
    env.set_fn(
        "list*".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("list*", list_star).with_metadata(&LIST_STAR_META),
        )),
    );
    // ADR-087 S6b: map/mapcar/reduce are compiled Zio traversals now
    // (assets/std/hof.zio, installed by bootstrap::hof::install before
    // anything resolves them) — no Rust native registers here, so a user
    // callback is dispatched in the caller's VM frame chain and
    // perform/resume traverse an outer handle.
    env.set_fn(
        "apply".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("apply", apply_fn).with_metadata(&APPLY_META),
        )),
    );
    env.set_fn(
        "funcall".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("funcall", funcall_fn).with_metadata(&FUNCALL_META),
        )),
    );
    env.set_fn(
        "resume".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("resume", resume_fn).with_metadata(&RESUME_META),
        )),
    );
    env.set_fn(
        "perform".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("perform", perform_fn).with_metadata(&PERFORM_META),
        )),
    );
    env.set_fn(
        "signal".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("signal", signal_fn).with_metadata(&SIGNAL_META),
        )),
    );
    env.set_fn(
        "make-effect".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("make-effect", make_effect_fn).with_metadata(&MAKE_EFFECT_META),
        )),
    );
    env.set_fn(
        "with-handler".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("with-handler", with_handler_fn).with_metadata(&WITH_HANDLER_META),
        )),
    );
    env.set_fn(
        "resume-with".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("resume-with", resume_with_fn).with_metadata(&RESUME_WITH_META),
        )),
    );
    env.set_fn(
        "throw-to".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("throw-to", throw_to_fn).with_metadata(&THROW_TO_META),
        )),
    );
    env.set_fn(
        "discard".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("discard", discard_fn).with_metadata(&DISCARD_META),
        )),
    );
    env.set_fn(
        "%handles-effect?".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("%handles-effect?", handles_effect_fn)
                .with_metadata(&HANDLES_EFFECT_META),
        )),
    );
    // ADR-088 §2: the public `handles-effect?` name — the % spelling
    // stays as the pre-§2 surface both spellings share one native.
    env.set_fn(
        "handles-effect?".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("handles-effect?", handles_effect_fn).with_metadata(&HANDLES_EFFECT_META),
        )),
    );
    env.set_fn(
        "get".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("get", get_fn).with_metadata(&GET_META),
        )),
    );
    env.set_fn(
        "count".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("count", count_fn).with_metadata(&COUNT_META),
        )),
    );

    // ── Map operations ─────────────────────────────────────────────────
    env.set_fn(
        "hash-map".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("hash-map", hash_map).with_metadata(&HASH_MAP_META),
        )),
    );
    env.set_fn(
        "put".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("put", put_fn).with_metadata(&PUT_META),
        )),
    );
    env.set_fn(
        "keys".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("keys", keys_fn).with_metadata(&KEYS_META),
        )),
    );
    env.set_fn(
        "vals".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("vals", vals_fn).with_metadata(&VALS_META),
        )),
    );
    env.set_fn(
        "dissoc".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("dissoc", dissoc_fn).with_metadata(&DISSOC_META),
        )),
    );

    // Vector operations
    env.set_fn(
        "vector".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("vector", vector_fn).with_metadata(&VECTOR_META),
        )),
    );
    env.set_fn(
        "vector-conj".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("vector-conj", vector_conj_fn).with_metadata(&VECTOR_CONJ_META),
        )),
    );
    env.set_fn(
        "conj".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("conj", conj).with_metadata(&CONJ_META),
        )),
    );
    // ADR-069: the set surface. `set` is the constructor the `#{…}`
    // literal goes through (the reader expands `#{a b c}` to
    // `(set a b c)`), `set?` the predicate, and `set-conj` /
    // `set-disj` / `set-contains?` the member operations the stdlib
    // and libs/std/persistent.zio share.
    env.set_fn(
        "set".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("set", set_fn).with_metadata(&SET_META),
        )),
    );
    env.set_fn(
        "set-conj".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("set-conj", set_conj).with_metadata(&SET_CONJ_META),
        )),
    );
    env.set_fn(
        "set-disj".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("set-disj", set_disj).with_metadata(&SET_DISJ_META),
        )),
    );
    env.set_fn(
        "set-contains?".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("set-contains?", set_contains).with_metadata(&SET_CONTAINS_META),
        )),
    );
    env.set_fn(
        "disj".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("disj", disj).with_metadata(&DISJ_META),
        )),
    );
    env.set_fn(
        "into".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("into", into).with_metadata(&INTO_META),
        )),
    );
    env.set_fn(
        "unique".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("unique", unique).with_metadata(&UNIQUE_META),
        )),
    );

    // Sequence generation and sorting
    env.set_fn(
        "range".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("range", range_fn).with_metadata(&RANGE_META),
        )),
    );
    env.set_fn(
        "slice".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("slice", slice_fn).with_metadata(&SLICE_META),
        )),
    );
    env.set_fn(
        "sort".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("sort", sort_fn).with_metadata(&SORT_META),
        )),
    );
    env.set_fn(
        "%arg-ref".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("%arg-ref", arg_ref_fn).with_metadata(&ARG_REF_META),
        )),
    );
    env.set_fn(
        "%key-ref".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("%key-ref", key_ref_fn).with_metadata(&KEY_REF_META),
        )),
    );
    env.set_fn(
        "%key-present?".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("%key-present?", key_present_fn).with_metadata(&KEY_PRESENT_META),
        )),
    );
}

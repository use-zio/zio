//! Type predicates, character operations, and type conversions.

use std::sync::Arc;

use crate::context::EvalEngine;
use crate::env::Env;
use crate::error::EvalError;
use crate::gc::Gc;
use crate::value::{NativeFn, NativeMetadata, Value};

fn unary_pred<P>(args: &[Value], pred: P) -> Result<Value, EvalError>
where
    P: Fn(&Value) -> bool,
{
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    Ok(Value::Boolean(pred(&args[0])))
}

pub fn is_nil(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    unary_pred(&args, |v| matches!(v, Value::Nil))
}

pub fn is_boolean(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    unary_pred(&args, |v| matches!(v, Value::Boolean(_)))
}

pub fn is_condition(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    unary_pred(args, |v| matches!(v, Value::Condition(_)))
}

pub fn is_number(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    unary_pred(&args, |v| {
        // ADR-053: the whole numeric tower is a number — exact integers,
        // bigints, rationals, floats and complexes.
        matches!(
            v,
            Value::Integer(_)
                | Value::BigInt(_)
                | Value::Rational(_)
                | Value::Float(_)
                | Value::Complex(_)
        )
    })
}

pub fn is_string(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    unary_pred(&args, |v| matches!(v, Value::String(_)))
}

/// `(integer? x)` — exact integers only, not reals.
///
/// Separate from `number?` because the two are not interchangeable: a
/// constant pool that tagged `1.0` as an integer would round-trip it
/// through `i64` and silently change the program's arithmetic.
pub fn is_integer(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    unary_pred(&args, |v| matches!(v, Value::Integer(_) | Value::BigInt(_)))
}

/// `(float? x)` — real numbers only, not exact integers.
pub fn is_float(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    unary_pred(&args, |v| matches!(v, Value::Float(_)))
}

/// `(bigint? x)` — only the arbitrary-precision representation, unlike
/// `integer?` which accepts both exact widths.
pub fn is_bigint(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    unary_pred(&args, |v| matches!(v, Value::BigInt(_)))
}

pub fn is_symbol(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    unary_pred(&args, |v| matches!(v, Value::Symbol(_)))
}

pub fn is_keyword(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    unary_pred(&args, |v| matches!(v, Value::Keyword(_)))
}

/// `list?` — the CL predicate: a PROPER list, and `nil` is the empty
/// list (ADR-053). An improper pair is not a list.
pub fn is_list(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    unary_pred(&args, |v| v.is_proper_list())
}

pub fn is_vector(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    unary_pred(&args, |v| matches!(v, Value::Vector(_)))
}

pub fn is_map(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    unary_pred(&args, |v| matches!(v, Value::Map(_)))
}

/// `set?` — ADR-069: the set is its own value type, not a map with
/// `true` values, so the predicate answers on the type itself.
pub fn is_set(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    unary_pred(&args, |v| matches!(v, Value::Set(_)))
}

pub fn is_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    unary_pred(&args, |v| {
        matches!(
            v,
            Value::Function(_) | Value::NativeFunction(_) | Value::Macro(_)
        )
    })
}

/// ADR-044: callable function values. A macro is not a function value
/// (`fn?` keeps its legacy macro-inclusive reading; this predicate means
/// what CL's `functionp` means minus the macro case).
pub fn is_function_value(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    unary_pred(&args, |v| {
        matches!(v, Value::Function(_) | Value::NativeFunction(_))
    })
}

pub fn is_char(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    unary_pred(&args, |v| matches!(v, Value::Char(_)))
}

// ── Character Operations ──────────────────────────────────────────

pub fn char_to_integer(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    match &args[0] {
        Value::Char(c) => Ok(Value::Integer(*c as i64)),
        other => Err(EvalError::type_error("character", other.value_type())),
    }
}

pub fn integer_to_char(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    match &args[0] {
        Value::Integer(i) => {
            if let Some(c) = char::from_u32(*i as u32) {
                Ok(Value::Char(c))
            } else {
                Err(EvalError::custom(format!(
                    "invalid character codepoint: {i}"
                )))
            }
        }
        other => Err(EvalError::type_error("integer", other.value_type())),
    }
}

pub fn char_eq(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    match (&args[0], &args[1]) {
        (Value::Char(a), Value::Char(b)) => Ok(Value::Boolean(a == b)),
        _ => Err(EvalError::type_error("character", "non-character")),
    }
}

// ── Character comparison (ADR-036) ─────────────────────────────────
// Ordering is the Unicode scalar order, the same one char->integer and
// integer->char travel through.

/// The two characters a comparison needs, refusing anything else.
fn char_pair(args: &[Value]) -> Result<(char, char), EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    match (&args[0], &args[1]) {
        (Value::Char(a), Value::Char(b)) => Ok((*a, *b)),
        _ => Err(EvalError::type_error("character", "non-character")),
    }
}

/// (char<? a b) — true when a's scalar is below b's.
pub fn char_lt(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    let (a, b) = char_pair(args)?;
    Ok(Value::Boolean(a < b))
}

/// (char<=? a b) — true when a's scalar is at or below b's.
pub fn char_le(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    let (a, b) = char_pair(args)?;
    Ok(Value::Boolean(a <= b))
}

/// (char>? a b) — true when a's scalar is above b's.
pub fn char_gt(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    let (a, b) = char_pair(args)?;
    Ok(Value::Boolean(a > b))
}

/// (char>=? a b) — true when a's scalar is at or above b's.
pub fn char_ge(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    let (a, b) = char_pair(args)?;
    Ok(Value::Boolean(a >= b))
}

// ── Type Reflection ────────────────────────────────────────────────

pub fn type_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let kw = match &args[0] {
        Value::Nil => "nil",
        Value::Boolean(_) => "boolean",
        Value::Integer(_) | Value::BigInt(_) => "integer",
        Value::Rational(_) => "rational",
        Value::Float(_) => "float",
        Value::Complex(_) => "complex",
        Value::String(_) => "string",
        Value::Continuation(_) => "continuation",
        Value::Keyword(_) => "keyword",
        Value::Symbol(_) => "symbol",
        Value::DsRef(_) => "dsref",
        Value::List(_) => "list",
        Value::Vector(_) => "vector",
        Value::Map(_) => "map",
        // ADR-069: the set is named "set", never "map".
        Value::Set(_) => "set",
        Value::Function(_) => "fn",
        Value::NativeFunction(_) => "native-fn",
        Value::Macro(_) => "macro",
        Value::Char(_) => "character",
        Value::Condition(_) => "condition",
        Value::Package(_) => "package",
        Value::Object(_) => "object",
        Value::Buffer(_) => "buffer",
        Value::Future(_) => "future",
        Value::Channel(_) => "channel",
        Value::OpaqueHandle(_) => "cffi-handle",
    };
    Ok(Value::Keyword((kw.to_string()).into()))
}

// ── Type Conversion ────────────────────────────────────────────────

/// (str ...) → string — concatenate args. Does not add quotes to strings.
pub fn str_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    let result: String = args
        .iter()
        .map(|v| match v {
            Value::String(s) => s.to_string(),
            other => format!("{other}"),
        })
        .collect();
    Ok(Value::String(result.into()))
}

/// (keyword x) → keyword — convert string or symbol to keyword.
pub fn keyword_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let s = match &args[0] {
        Value::String(s) => s.as_str(),
        Value::Symbol(s) => s.as_str(),
        Value::Keyword(k) => return Ok(Value::Keyword(*k)),
        other => {
            return Err(EvalError::type_error(
                "string, symbol, or keyword",
                other.value_type(),
            ));
        }
    };
    Ok(Value::Keyword(s.into()))
}

/// (symbol x) → symbol — convert string or keyword to symbol.
pub fn symbol_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let s = match &args[0] {
        Value::String(s) => s.as_str(),
        Value::Symbol(s) => return Ok(Value::Symbol(*s)),
        Value::Keyword(k) => k.as_str(),
        other => {
            return Err(EvalError::type_error(
                "string, symbol, or keyword",
                other.value_type(),
            ));
        }
    };
    Ok(Value::Symbol(s.into()))
}

/// `(name x)` — the bare text of a keyword or symbol.
///
/// `(name :memory/id)` is `"memory/id"`: the keyword without its colon.
/// Record lookups need this, because a stored map may key the same field
/// as a string while the query names it as a keyword.
pub fn name_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    match &args[0] {
        Value::Keyword(k) | Value::Symbol(k) => Ok(Value::String(k.as_str().into())),
        Value::String(s) => Ok(Value::String(s.clone())),
        other => Err(EvalError::type_error(
            "keyword, symbol, or string",
            other.value_type(),
        )),
    }
}

// ── Equivalence: eq? / eqv? / equal? ──────────────────────────────

/// Identity-or-immediate equality (`eq?`, ADR-087 决定 3).
///
/// Symbols and keywords compare by name — the reader interns them
/// conceptually, and two occurrences of the same symbol are the same
/// symbol. nil/boolean/char/integer/float are immediates and compare by
/// value (every integer is fixnum-range today; the numeric-tower work
/// revisits `eq?` when bignums land). Functions, macros, native
/// functions, conditions, objects, continuations, buffers, futures and
/// channels compare by identity — `eq?` is reflexive on every
/// identity-bearing value, distinct cells are never `eq?`.
/// Strings and plain maps have no exposed identity (the reader does not
/// intern strings), so distinct copies are never `eq?` — use
/// `eqv?`/`equal?` for those. Lists, vectors and sets are `Arc`
/// handles: a clone shares the handle and is `eq?` to its origin,
/// independently built collections are not.
fn is_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Nil, Value::Nil) => true,
        (Value::Boolean(x), Value::Boolean(y)) => x == y,
        (Value::Integer(x), Value::Integer(y)) => x == y,
        // Exact integers compare numerically across widths (ADR-028
        // 细则): the machine range is a representation detail.
        (Value::Integer(x), Value::BigInt(y)) => num_bigint::BigInt::from(*x) == **y,
        (Value::BigInt(x), Value::Integer(y)) => **x == num_bigint::BigInt::from(*y),
        (Value::BigInt(x), Value::BigInt(y)) => x == y,
        (Value::Float(x), Value::Float(y)) => x.to_bits() == y.to_bits(),
        // ADR-053: a rational is a value (normalized), so two equal
        // ratios are `eq?`; a complex compares partwise.
        (Value::Rational(x), Value::Rational(y)) => x == y,
        (Value::Complex(x), Value::Complex(y)) => x.0 == y.0 && x.1 == y.1,
        // ADR-053: a list's identity is its spine handle — two lists
        // with the same elements are still two objects (CL's `eq` on
        // cons cells has the same shape).
        (Value::List(x), Value::List(y)) => Arc::ptr_eq(&x.items, &y.items),
        // ADR-087 决定 3: vectors and sets are Arc handles, so the
        // same handle (a clone's origin) is `eq?` to itself while
        // independently built collections stay distinct.
        (Value::Vector(x), Value::Vector(y)) => Arc::ptr_eq(x, y),
        (Value::Set(x), Value::Set(y)) => Arc::ptr_eq(x, y),
        (Value::Char(x), Value::Char(y)) => x == y,
        (Value::Symbol(x), Value::Symbol(y)) => x == y,
        (Value::Keyword(x), Value::Keyword(y)) => x == y,
        (Value::Function(x), Value::Function(y)) => crate::gc::ptr_eq(x, y),
        (Value::Macro(x), Value::Macro(y)) => crate::gc::ptr_eq(x, y),
        (Value::NativeFunction(x), Value::NativeFunction(y)) => x == y,
        (Value::Condition(x), Value::Condition(y)) => crate::gc::ptr_eq(x, y),
        // Packages are identities: the heap cell, never structure
        // (WP-07 slice 2, ADR-024 细则 2).
        (Value::Package(x), Value::Package(y)) => crate::gc::ptr_eq(x, y),
        // ADR-087 决定 3: objects and continuations are identities —
        // `eq?` is reflexive on them and false across distinct cells.
        (Value::Object(x), Value::Object(y)) => crate::gc::ptr_eq(x, y),
        (Value::Continuation(x), Value::Continuation(y)) => crate::gc::ptr_eq(x, y),
        (Value::Buffer(x), Value::Buffer(y)) => Arc::ptr_eq(x, y),
        (Value::Future(x), Value::Future(y)) => crate::gc::ptr_eq(x, y),
        (Value::Channel(x), Value::Channel(y)) => crate::gc::ptr_eq(x, y),
        _ => false,
    }
}

/// `eqv?`: `eq?`, extended with content equality for strings — the heap
/// values that act like immediates in practice. Collections stay out:
/// distinct instances are `#f`; use `equal?` for structural comparison.
fn is_eqv(a: &Value, b: &Value) -> bool {
    is_eq(a, b) || matches!((a, b), (Value::String(x), Value::String(y)) if x == y)
}

/// `equal?`: deep structural equality over all values — the same
/// semantics `=` gives (floats by bit pattern, functions by identity).
pub fn is_equal(a: &Value, b: &Value) -> bool {
    a == b
}

/// `eql` (ADR-053 别名层): the CL eql — numbers of DIFFERENT types are
/// never eql (`(eql 1 1.0)` is false, `(eql 1/2 0.5)` is false), while
/// numbers of the same type compare by value. Strings compare by
/// content (zio exposes no string identity — the documented deviation
/// from CL, which has no string type at all).
pub fn is_eql(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Integer(x), Value::Integer(y)) => x == y,
        (Value::BigInt(x), Value::BigInt(y)) => x == y,
        (Value::Integer(x), Value::BigInt(y)) => num_bigint::BigInt::from(*x) == **y,
        (Value::BigInt(x), Value::Integer(y)) => **x == num_bigint::BigInt::from(*y),
        (Value::Rational(x), Value::Rational(y)) => x == y,
        (Value::Float(x), Value::Float(y)) => x.to_bits() == y.to_bits(),
        (Value::Complex(x), Value::Complex(y)) => is_eql(&x.0, &y.0) && is_eql(&x.1, &y.1),
        (Value::String(x), Value::String(y)) => x == y,
        _ => is_eqv(a, b),
    }
}

/// `equalp` (ADR-053 别名层): the CL equalp — deep structure, numbers
/// compared ACROSS types (`(equalp 1 1.0)` is true), strings compared
/// case-insensitively.
pub fn is_equalp(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::String(x), Value::String(y)) => x.to_lowercase() == y.to_lowercase(),
        (Value::Integer(_), Value::Float(_))
        | (Value::Float(_), Value::Integer(_))
        | (Value::BigInt(_), Value::Float(_))
        | (Value::Float(_), Value::BigInt(_))
        | (Value::Rational(_), Value::Float(_))
        | (Value::Float(_), Value::Rational(_)) => numeric_cross_type_eq(a, b),
        (Value::Complex(x), Value::Complex(y)) => is_equalp(&x.0, &y.0) && is_equalp(&x.1, &y.1),
        (Value::List(xp), Value::List(yp)) => {
            let (x, xt, y, yt) = (&xp.items, &xp.tail, &yp.items, &yp.tail);
            x.len() == y.len()
                && x.iter().zip(y.iter()).all(|(a, b)| is_equalp(a, b))
                && match (xt, yt) {
                    (None, None) => true,
                    (Some(a), Some(b)) => is_equalp(a, b),
                    _ => false,
                }
        }
        (Value::Vector(x), Value::Vector(y)) => {
            x.len() == y.len() && x.iter().zip(y.iter()).all(|(a, b)| is_equalp(a, b))
        }
        (Value::Map(x), Value::Map(y)) => {
            x.len() == y.len()
                && x.iter().all(|(k, v)| match y.get(k) {
                    Some(other) => is_equalp(v, other),
                    None => false,
                })
        }
        _ => is_equal(a, b),
    }
}

/// Numeric equality across types: the rational's exact value against
/// the float's exact binary expansion (ADR-053). Integers and floats
/// stay apart — `1` and `1.0` are the same number but different
/// categories in zio's exact/inexact boundary (ADR-028).
pub fn numeric_cross_type_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Float(x), Value::Float(y)) => x.to_bits() == y.to_bits(),
        // A float compares against an exact value through its TRUE
        // binary expansion — 0.5 is exactly 1/2, 0.1 is not 1/10.
        (Value::Float(x), other) => match (float_exact_ratio(*x), exact_ratio(other)) {
            (Some(x), Some(y)) => x == y,
            _ => false,
        },
        (other, Value::Float(y)) => match (exact_ratio(other), float_exact_ratio(*y)) {
            (Some(x), Some(y)) => x == y,
            _ => false,
        },
        _ => match (exact_ratio(a), exact_ratio(b)) {
            (Some(x), Some(y)) => x == y,
            _ => false,
        },
    }
}

/// The exact value of a float — its binary expansion as a ratio.
fn float_exact_ratio(f: f64) -> Option<num_rational::Ratio<num_bigint::BigInt>> {
    if !f.is_finite() {
        return None;
    }
    Some(crate::builtins::numeric::float_to_ratio(f))
}

/// The exact rational value of a REAL (integer / bigint / rational), or
/// `None` for a float (handled by the binary expansion path).
fn exact_ratio(v: &Value) -> Option<num_rational::Ratio<num_bigint::BigInt>> {
    use num_bigint::BigInt;
    match v {
        Value::Integer(i) => Some(num_rational::Ratio::new(
            BigInt::from(*i),
            BigInt::from(1u8),
        )),
        Value::BigInt(b) => Some(num_rational::Ratio::new((**b).clone(), BigInt::from(1u8))),
        Value::Rational(r) => Some((**r).clone()),
        _ => None,
    }
}

pub fn eq(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    Ok(Value::Boolean(is_eq(&args[0], &args[1])))
}

pub fn eqv(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    Ok(Value::Boolean(is_eqv(&args[0], &args[1])))
}

pub fn equal(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() < 2 {
        return Err(EvalError::wrong_arg_count_min(2, args.len()));
    }
    for pair in args.iter().zip(args.iter().skip(1)) {
        if !is_equal(pair.0, pair.1) {
            return Ok(Value::Boolean(false));
        }
    }
    Ok(Value::Boolean(true))
}

/// `(eql a b)` — CL eql: numbers of different types are never eql;
/// numbers of the same type compare by value; strings compare by
/// content (zio exposes no string identity).
pub fn eql(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    Ok(Value::Boolean(is_eql(&args[0], &args[1])))
}

/// `(equalp a b)` — CL equalp: deep structure, numbers compared ACROSS
/// types, strings compared case-insensitively.
pub fn equalp(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    Ok(Value::Boolean(is_equalp(&args[0], &args[1])))
}

// ── Registration metadata (docs/libdoc-convention.md) ───────────────

const NIL_Q_META: NativeMetadata = NativeMetadata {
    params: &["x"],
    rest: None,
    category: "predicates",
    doc: "(nil? x) — x 为 nil 时为 true。
一元谓词；false 不是 nil。
  (nil? nil)
  ;; => true",
};

const BOOLEAN_Q_META: NativeMetadata = NativeMetadata {
    params: &["x"],
    rest: None,
    category: "predicates",
    doc: "(boolean? x) — x 为布尔值时为 true。
  (boolean? false)
  ;; => true",
};

const CONDITION_Q_META: NativeMetadata = NativeMetadata {
    params: &["x"],
    rest: None,
    category: "predicates",
    doc: "(condition? x) — 求值 x，是条件值时为 true（contract §2）。",
};

const NUMBER_Q_META: NativeMetadata = NativeMetadata {
    params: &["x"],
    rest: None,
    category: "predicates",
    doc: "(number? x) — x 是数字（机器整数、bigint 或浮点）时为 true。
  (number? 1.5)
  ;; => true",
};

const INTEGER_Q_META: NativeMetadata = NativeMetadata {
    params: &["x"],
    rest: None,
    category: "predicates",
    doc: "(integer? x) — x 是精确整数（机器整数或 bigint）时为 true。
与 number? 不互换：浮点 1.0 不是整数；float? 只认浮点。分开是因为两者可互换会把 1.0 经 i64 往返而悄悄改变算术。
  (integer? 3)
  ;; => true

  (integer? 3.0)
  ;; => false",
};

const FLOAT_Q_META: NativeMetadata = NativeMetadata {
    params: &["x"],
    rest: None,
    category: "predicates",
    doc: "(float? x) — x 是浮点实数时为 true。
精确整数不是浮点。
  (float? 1.5)
  ;; => true",
};

const BIGINT_Q_META: NativeMetadata = NativeMetadata {
    params: &["x"],
    rest: None,
    category: "predicates",
    doc: "(bigint? x) — x 是任意精度整数表示时为 true。
与 integer? 的差别：integer? 同时接受机器整数与 bigint，bigint? 只认任意精度表示（超出机器范围的字面量或 bigint 运算结果）。
  (bigint? 100000000000000000000)
  ;; => true",
};

const STRING_Q_META: NativeMetadata = NativeMetadata {
    params: &["x"],
    rest: None,
    category: "predicates",
    doc: "(string? x) — x 是字符串时为 true。
  (string? \"hi\")
  ;; => true",
};

const SYMBOL_Q_META: NativeMetadata = NativeMetadata {
    params: &["x"],
    rest: None,
    category: "predicates",
    doc: "(symbol? x) — x 是符号时为 true。
关键字不是符号。
  (symbol? 'abc)
  ;; => true",
};

const KEYWORD_Q_META: NativeMetadata = NativeMetadata {
    params: &["x"],
    rest: None,
    category: "predicates",
    doc: "(keyword? x) — x 是关键字时为 true。
  (keyword? :abc)
  ;; => true",
};

const LIST_Q_META: NativeMetadata = NativeMetadata {
    params: &["x"],
    rest: None,
    category: "predicates",
    doc: "(list? x) — x 是列表时为 true。
向量不是列表。
  (list? '(1 2))
  ;; => true",
};

const VECTOR_Q_META: NativeMetadata = NativeMetadata {
    params: &["x"],
    rest: None,
    category: "predicates",
    doc: "(vector? x) — x 是向量时为 true。
列表不是向量。
  (vector? [1 2])
  ;; => true",
};

const MAP_Q_META: NativeMetadata = NativeMetadata {
    params: &["x"],
    rest: None,
    category: "predicates",
    doc: "(map? x) — x 是映射时为 true。
  (map? {:a 1})
  ;; => true",
};

const SET_Q_META: NativeMetadata = NativeMetadata {
    params: &["x"],
    rest: None,
    category: "predicates",
    doc: "(set? x) — x 是集合时为 true（ADR-069）。
集合是独立值类型，不是「值为 true 的映射」。
  (set? #{1 2})
  ;; => true",
};

const FN_Q_META: NativeMetadata = NativeMetadata {
    params: &["x"],
    rest: None,
    category: "predicates",
    doc: "(fn? x) — x 可作为函数调用（源函数、native 函数或宏）时为 true。
历史读法包含宏；只认函数值时用 function?（ADR-044）。
  (fn? map)
  ;; => true",
};

const FUNCTION_Q_META: NativeMetadata = NativeMetadata {
    params: &["x"],
    rest: None,
    category: "predicates",
    doc: "(function? x) — x 是函数值（源函数或 native 函数）时为 true。
宏不是函数值——CL functionp 语义去掉宏情形（ADR-044）。
  (function? (fn (x) x))
  ;; => true",
};

const CHAR_Q_META: NativeMetadata = NativeMetadata {
    params: &["x"],
    rest: None,
    category: "predicates",
    doc: "(char? x) — x 是字符时为 true。
  (char? #\\a)
  ;; => true",
};

const CHAR_TO_INTEGER_META: NativeMetadata = NativeMetadata {
    params: &["c"],
    rest: None,
    category: "predicates",
    doc: "(char->integer c) — 返回字符 c 的 Unicode 码点。
  (char->integer #\\a)
  ;; => 97",
};

const INTEGER_TO_CHAR_META: NativeMetadata = NativeMetadata {
    params: &["n"],
    rest: None,
    category: "predicates",
    doc: "(integer->char n) — 返回码点 n 对应的字符。
n 不是合法 Unicode 码点（含代理区）时是类型化拒绝。
  (integer->char 97)
  ;; => #\\a",
};

const CHAR_EQ_META: NativeMetadata = NativeMetadata {
    params: &["a", "b"],
    rest: None,
    category: "predicates",
    doc: "(char=? a b) — 两字符是同一码点时为 true。
两边都必须是字符，否则类型错误。
  (char=? #\\a #\\a)
  ;; => true",
};

const CHAR_LT_META: NativeMetadata = NativeMetadata {
    params: &["a", "b"],
    rest: None,
    category: "predicates",
    doc: "(char<? a b) — a 的码点小于 b 时为 true。
顺序是 Unicode 标量序，与 char->integer 一致（ADR-036）。
  (char<? #\\a #\\b)
  ;; => true",
};

const CHAR_LE_META: NativeMetadata = NativeMetadata {
    params: &["a", "b"],
    rest: None,
    category: "predicates",
    doc: "(char<=? a b) — a 的码点不大于 b 时为 true。
顺序是 Unicode 标量序（ADR-036）。
  (char<=? #\\a #\\a)
  ;; => true",
};

const CHAR_GT_META: NativeMetadata = NativeMetadata {
    params: &["a", "b"],
    rest: None,
    category: "predicates",
    doc: "(char>? a b) — a 的码点大于 b 时为 true。
顺序是 Unicode 标量序（ADR-036）。
  (char>? #\\b #\\a)
  ;; => true",
};

const CHAR_GE_META: NativeMetadata = NativeMetadata {
    params: &["a", "b"],
    rest: None,
    category: "predicates",
    doc: "(char>=? a b) — a 的码点不小于 b 时为 true。
顺序是 Unicode 标量序（ADR-036）。
  (char>=? #\\b #\\b)
  ;; => true",
};

const TYPE_META: NativeMetadata = NativeMetadata {
    params: &["x"],
    rest: None,
    category: "predicates",
    doc: "(type x) — 返回 x 的类型关键字。
整数与 bigint 同为 :integer；可调用值区分 :fn（含宏）与 :native-fn；结构与值类型的完整清单见 value_type。
  (type 1)
  ;; => :integer

  (type \"s\")
  ;; => :string",
};

const EQ_Q_META: NativeMetadata = NativeMetadata {
    params: &["a", "b"],
    rest: None,
    category: "predicates",
    doc: "(eq? a b) — 同一性相等：立即量按值，引用类型按身份。
符号与关键字按名字比较；字符串与集合没有暴露的身份，永远不为 eq?（用 eqv?/equal?）；恰好两个参数。
  (eq? 'a 'a)
  ;; => true

  (eq? \"a\" \"a\")
  ;; => false",
};

const EQV_Q_META: NativeMetadata = NativeMetadata {
    params: &["a", "b"],
    rest: None,
    category: "predicates",
    doc: "(eqv? a b) — eq? 加上字符串内容相等。
集合仍排除：不同实例为 false，结构比较用 equal?。
  (eqv? \"a\" \"a\")
  ;; => true",
};

const EQ_ALIAS_META: NativeMetadata = NativeMetadata {
    params: &["a", "b"],
    rest: None,
    category: "predicates",
    doc: "(eq a b) — CL 拼写别名（ADR-053）：与 eq? 同语义——立即量按值，引用类型按身份。
  (eq 'a 'a)
  ;; => true",
};

const EQUAL_ALIAS_META: NativeMetadata = NativeMetadata {
    params: &["a", "b"],
    rest: None,
    category: "predicates",
    doc: "(equal a b) — CL 拼写别名（ADR-053）：与 equal? 同语义——深结构相等。
  (equal [1 \"s\"] [1 \"s\"])
  ;; => true",
};

const EQL_META: NativeMetadata = NativeMetadata {
    params: &["a", "b"],
    rest: None,
    category: "predicates",
    doc: "(eql a b) — CL eql（ADR-053 别名层）：数值同型相等——(eql 1 1.0) 为 false、(eql 1/2 0.5) 为 false；同型数值按值相等；字符串按内容相等（zio 无暴露身份，偏离 CL 已记录）。
  (eql 1/2 1/2)
  ;; => true",
};

const EQUALP_META: NativeMetadata = NativeMetadata {
    params: &["a", "b"],
    rest: None,
    category: "predicates",
    doc: "(equalp a b) — CL equalp（ADR-053 别名层）：深结构相等，数值跨型相等（(equalp 1 1.0) 为 true），字符串大小写不敏感。
  (equalp \"ABC\" \"abc\")
  ;; => true",
};

const EQUAL_Q_META: NativeMetadata = NativeMetadata {
    params: &["a", "b"],
    rest: Some("more"),
    category: "predicates",
    doc: "(equal? a b more...) — 深结构相等，全部参数为真时 true。
语义与 = 相同（浮点按位、函数按身份）；至少两个参数。
  (equal? [1 \"s\"] [1 \"s\"])
  ;; => true",
};

const STR_META: NativeMetadata = NativeMetadata {
    params: &[],
    rest: Some("items"),
    category: "predicates",
    doc: "(str items...) — 把参数连接成一个字符串，字符串不加引号。
零参数返回空串；非字符串按显示形式渲染。
  (str \"a\" 1 :k)
  ;; => \"a1:k\"",
};

const KEYWORD_META: NativeMetadata = NativeMetadata {
    params: &["x"],
    rest: None,
    category: "predicates",
    doc: "(keyword x) — 把字符串或符号转换为关键字。
关键字原样返回；其他类型拒绝。
  (keyword \"abc\")
  ;; => :abc",
};

const SYMBOL_META: NativeMetadata = NativeMetadata {
    params: &["x"],
    rest: None,
    category: "predicates",
    doc: "(symbol x) — 把字符串或关键字转换为符号。
符号原样返回；其他类型拒绝。
  (symbol \"abc\")
  ;; => abc",
};

const NAME_META: NativeMetadata = NativeMetadata {
    params: &["x"],
    rest: None,
    category: "predicates",
    doc: "(name x) — 返回关键字或符号的裸文本（去掉冒号），字符串原样返回。
记录查询以关键字命名而存储以字符串为键时靠它对齐。
  (name :memory/id)
  ;; => \"memory/id\"",
};

pub fn register(env: &Gc<Env>) {
    // Type predicates
    env.set_fn(
        "nil?".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("nil?", is_nil).with_metadata(&NIL_Q_META),
        )),
    );
    env.set_fn(
        "boolean?".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("boolean?", is_boolean).with_metadata(&BOOLEAN_Q_META),
        )),
    );
    env.set_fn(
        "condition?".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("condition?", is_condition).with_metadata(&CONDITION_Q_META),
        )),
    );
    env.set_fn(
        "number?".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("number?", is_number).with_metadata(&NUMBER_Q_META),
        )),
    );
    env.set_fn(
        "integer?".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("integer?", is_integer).with_metadata(&INTEGER_Q_META),
        )),
    );
    env.set_fn(
        "float?".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("float?", is_float).with_metadata(&FLOAT_Q_META),
        )),
    );
    env.set_fn(
        "bigint?".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("bigint?", is_bigint).with_metadata(&BIGINT_Q_META),
        )),
    );
    env.set_fn(
        "string?".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("string?", is_string).with_metadata(&STRING_Q_META),
        )),
    );
    env.set_fn(
        "symbol?".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("symbol?", is_symbol).with_metadata(&SYMBOL_Q_META),
        )),
    );
    env.set_fn(
        "keyword?".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("keyword?", is_keyword).with_metadata(&KEYWORD_Q_META),
        )),
    );
    env.set_fn(
        "list?".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("list?", is_list).with_metadata(&LIST_Q_META),
        )),
    );
    env.set_fn(
        "vector?".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("vector?", is_vector).with_metadata(&VECTOR_Q_META),
        )),
    );
    env.set_fn(
        "map?".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("map?", is_map).with_metadata(&MAP_Q_META),
        )),
    );
    env.set_fn(
        "fn?".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("fn?", is_fn).with_metadata(&FN_Q_META),
        )),
    );
    // ADR-069: the set is a value type of its own, so it gets its own
    // predicate next to `map?`.
    env.set_fn(
        "set?".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("set?", is_set).with_metadata(&SET_Q_META),
        )),
    );
    env.set_fn(
        "function?".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("function?", is_function_value).with_metadata(&FUNCTION_Q_META),
        )),
    );
    env.set_fn(
        "char?".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("char?", is_char).with_metadata(&CHAR_Q_META),
        )),
    );

    // Characters
    env.set_fn(
        "char->integer".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("char->integer", char_to_integer).with_metadata(&CHAR_TO_INTEGER_META),
        )),
    );
    env.set_fn(
        "integer->char".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("integer->char", integer_to_char).with_metadata(&INTEGER_TO_CHAR_META),
        )),
    );
    env.set_fn(
        "char=?".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("char=?", char_eq).with_metadata(&CHAR_EQ_META),
        )),
    );
    // Character comparison (ADR-036)
    env.set_fn(
        "char<?".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("char<?", char_lt).with_metadata(&CHAR_LT_META),
        )),
    );
    env.set_fn(
        "char<=?".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("char<=?", char_le).with_metadata(&CHAR_LE_META),
        )),
    );
    env.set_fn(
        "char>?".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("char>?", char_gt).with_metadata(&CHAR_GT_META),
        )),
    );
    env.set_fn(
        "char>=?".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("char>=?", char_ge).with_metadata(&CHAR_GE_META),
        )),
    );

    // Reflection
    env.set_fn(
        "type".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("type", type_fn).with_metadata(&TYPE_META),
        )),
    );

    // Equivalence
    env.set_fn(
        "eq?".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("eq?", eq).with_metadata(&EQ_Q_META))),
    );
    // ADR-053 别名层: the CL spellings, natively registered (not a
    // compatibility macro layer) — `eq` is `eq?`, `equal` is `equal?`,
    // `eql` is the same-type numeric equality, `equalp` the cross-type
    // one with case-insensitive strings.
    env.set_fn(
        "eq".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("eq", eq).with_metadata(&EQ_ALIAS_META),
        )),
    );
    env.set_fn(
        "eql".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("eql", eql).with_metadata(&EQL_META))),
    );
    env.set_fn(
        "equalp".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("equalp", equalp).with_metadata(&EQUALP_META),
        )),
    );
    env.set_fn(
        "eqv?".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("eqv?", eqv).with_metadata(&EQV_Q_META),
        )),
    );
    env.set_fn(
        "equal?".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("equal?", equal).with_metadata(&EQUAL_Q_META),
        )),
    );
    env.set_fn(
        "equal".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("equal", equal).with_metadata(&EQUAL_ALIAS_META),
        )),
    );

    // Conversion
    env.set_fn(
        "str".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("str", str_fn).with_metadata(&STR_META),
        )),
    );
    env.set_fn(
        "keyword".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("keyword", keyword_fn).with_metadata(&KEYWORD_META),
        )),
    );
    env.set_fn(
        "name".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("name", name_fn).with_metadata(&NAME_META),
        )),
    );
    env.set_fn(
        "symbol".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("symbol", symbol_fn).with_metadata(&SYMBOL_META),
        )),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc as StdArc;

    #[test]
    fn eq_compares_immediates_by_value() {
        assert!(is_eq(&Value::Nil, &Value::Nil));
        assert!(is_eq(
            &Value::Symbol("a".into()),
            &Value::Symbol("a".into())
        ));
        assert!(is_eq(
            &Value::Keyword("k".into()),
            &Value::Keyword("k".into())
        ));
        assert!(is_eq(&Value::Integer(7), &Value::Integer(7)));
        assert!(is_eq(&Value::Char('x'), &Value::Char('x')));
        assert!(!is_eq(&Value::Integer(1), &Value::Float(1.0)));
        assert!(!is_eq(&Value::Float(0.0), &Value::Float(-0.0)));
    }

    #[test]
    fn eq_compares_references_by_identity() {
        let native = Value::NativeFunction(Arc::new(NativeFn::new("f", |_, _| Ok(Value::Nil))));
        assert!(is_eq(&native, &native));
        let other = Value::NativeFunction(Arc::new(NativeFn::new("f", |_, _| Ok(Value::Nil))));
        assert!(!is_eq(&native, &other));

        let buffer = Value::Buffer(StdArc::new(parking_lot::Mutex::new(Vec::new())));
        assert!(is_eq(&buffer, &buffer.clone()));
        let another = Value::Buffer(StdArc::new(parking_lot::Mutex::new(Vec::new())));
        assert!(!is_eq(&buffer, &another));
    }

    #[test]
    fn eq_rejects_strings_and_collections() {
        // No exposed identity: equal contents are still not eq?.
        assert!(!is_eq(
            &Value::String("a".into()),
            &Value::String("a".into())
        ));
        assert!(!is_eq(
            &Value::from_spine(Arc::new(im::vector![Value::Integer(1)])),
            &Value::from_spine(Arc::new(im::vector![Value::Integer(1)]))
        ));
    }

    #[test]
    fn eqv_extends_eq_with_strings() {
        assert!(is_eqv(
            &Value::String("a".into()),
            &Value::String("a".into())
        ));
        assert!(!is_eqv(
            &Value::String("a".into()),
            &Value::String("b".into())
        ));
        // Collections still need equal?.
        assert!(!is_eqv(
            &Value::Vector(Arc::new(im::vector![Value::Integer(1)])),
            &Value::Vector(Arc::new(im::vector![Value::Integer(1)]))
        ));
        // eqv? agrees with eq? everywhere else.
        assert!(is_eqv(&Value::Integer(7), &Value::Integer(7)));
        assert!(!is_eqv(&Value::Integer(1), &Value::Float(1.0)));
    }

    #[test]
    fn equal_is_deep_and_total() {
        assert!(is_equal(
            &Value::from_spine(Arc::new(im::vector![
                Value::Integer(1),
                Value::String("s".into())
            ])),
            &Value::from_spine(Arc::new(im::vector![
                Value::Integer(1),
                Value::String("s".into())
            ]))
        ));
        assert!(is_equal(
            &Value::String("a".into()),
            &Value::String("a".into())
        ));
        assert!(!is_equal(&Value::Integer(1), &Value::Float(1.0)));
        assert!(!is_equal(
            &Value::from_spine(Arc::new(im::vector![Value::Integer(1)])),
            &Value::Vector(Arc::new(im::vector![Value::Integer(1)]))
        ));
    }
}

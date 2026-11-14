//! Type predicates, character operations, and type conversions.

use std::sync::Arc;

use crate::context::EvalEngine;
use crate::env::Env;
use crate::error::EvalError;
use crate::gc::Gc;
use crate::value::{NativeFn, Value};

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

pub fn is_number(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    unary_pred(&args, |v| {
        matches!(v, Value::Integer(_) | Value::BigInt(_) | Value::Float(_))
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

pub fn is_list(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    unary_pred(&args, |v| matches!(v, Value::List(_)))
}

pub fn is_vector(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    unary_pred(&args, |v| matches!(v, Value::Vector(_)))
}

pub fn is_map(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    unary_pred(&args, |v| matches!(v, Value::Map(_)))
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
        Value::Float(_) => "float",
        Value::Continuation(_) => "continuation",
        Value::String(_) => "string",
        Value::Symbol(_) => "symbol",
        Value::Keyword(_) => "keyword",
        Value::List(_) => "list",
        Value::Vector(_) => "vector",
        Value::Map(_) => "map",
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
    };
    Ok(Value::Keyword(kw.to_string()))
}

// ── Type Conversion ────────────────────────────────────────────────

/// (str ...) → string — concatenate args. Does not add quotes to strings.
pub fn str_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    let result: String = args
        .iter()
        .map(|v| match v {
            Value::String(s) => s.clone(),
            other => format!("{other}"),
        })
        .collect();
    Ok(Value::String(result))
}

/// (keyword x) → keyword — convert string or symbol to keyword.
pub fn keyword_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let s = match &args[0] {
        Value::String(s) => s.clone(),
        Value::Symbol(s) => s.clone(),
        Value::Keyword(k) => return Ok(Value::Keyword(k.clone())),
        other => {
            return Err(EvalError::type_error(
                "string, symbol, or keyword",
                other.value_type(),
            ));
        }
    };
    Ok(Value::Keyword(s))
}

/// (symbol x) → symbol — convert string or keyword to symbol.
pub fn symbol_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let s = match &args[0] {
        Value::String(s) => s.clone(),
        Value::Symbol(s) => return Ok(Value::Symbol(s.clone())),
        Value::Keyword(k) => k.clone(),
        other => {
            return Err(EvalError::type_error(
                "string, symbol, or keyword",
                other.value_type(),
            ));
        }
    };
    Ok(Value::Symbol(s))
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
        Value::Keyword(k) | Value::Symbol(k) => Ok(Value::String(k.clone())),
        Value::String(s) => Ok(Value::String(s.clone())),
        other => Err(EvalError::type_error(
            "keyword, symbol, or string",
            other.value_type(),
        )),
    }
}

// ── Equivalence: eq? / eqv? / equal? ──────────────────────────────

/// Identity-or-immediate equality (`eq?`).
///
/// Symbols and keywords compare by name — the reader interns them
/// conceptually, and two occurrences of the same symbol are the same
/// symbol. nil/boolean/char/integer/float are immediates and compare by
/// value (every integer is fixnum-range today; the numeric-tower work
/// revisits `eq?` when bignums land). Functions, macros, native
/// functions, conditions, objects, buffers, futures and channels compare
/// by identity. Strings and collections have no exposed identity in this
/// representation, so they are never `eq?` to anything but themselves —
/// use `eqv?`/`equal?` for those.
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

pub fn register(env: &Gc<Env>) {
    // Type predicates
    env.set(
        "nil?".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("nil?", is_nil))),
    );
    env.set(
        "boolean?".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("boolean?", is_boolean))),
    );
    env.set(
        "number?".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("number?", is_number))),
    );
    env.set(
        "integer?".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("integer?", is_integer))),
    );
    env.set(
        "float?".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("float?", is_float))),
    );
    env.set(
        "bigint?".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("bigint?", is_bigint))),
    );
    env.set(
        "string?".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("string?", is_string))),
    );
    env.set(
        "symbol?".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("symbol?", is_symbol))),
    );
    env.set(
        "keyword?".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("keyword?", is_keyword))),
    );
    env.set(
        "list?".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("list?", is_list))),
    );
    env.set(
        "vector?".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("vector?", is_vector))),
    );
    env.set(
        "map?".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("map?", is_map))),
    );
    env.set(
        "fn?".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("fn?", is_fn))),
    );
    env.set(
        "function?".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("function?", is_function_value))),
    );
    env.set(
        "char?".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("char?", is_char))),
    );

    // Characters
    env.set(
        "char->integer".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("char->integer", char_to_integer))),
    );
    env.set(
        "integer->char".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("integer->char", integer_to_char))),
    );
    env.set(
        "char=?".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("char=?", char_eq))),
    );
    // Character comparison (ADR-036)
    env.set(
        "char<?".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("char<?", char_lt))),
    );
    env.set(
        "char<=?".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("char<=?", char_le))),
    );
    env.set(
        "char>?".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("char>?", char_gt))),
    );
    env.set(
        "char>=?".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("char>=?", char_ge))),
    );

    // Reflection
    env.set(
        "type".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("type", type_fn))),
    );

    // Equivalence
    env.set(
        "eq?".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("eq?", eq))),
    );
    env.set(
        "eqv?".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("eqv?", eqv))),
    );
    env.set(
        "equal?".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("equal?", equal))),
    );

    // Conversion
    env.set(
        "str".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("str", str_fn))),
    );
    env.set(
        "keyword".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("keyword", keyword_fn))),
    );
    env.set(
        "name".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("name", name_fn))),
    );
    env.set(
        "symbol".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("symbol", symbol_fn))),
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
            &Value::List(Arc::new(im::vector![Value::Integer(1)])),
            &Value::List(Arc::new(im::vector![Value::Integer(1)]))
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
            &Value::List(Arc::new(im::vector![
                Value::Integer(1),
                Value::String("s".into())
            ])),
            &Value::List(Arc::new(im::vector![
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
            &Value::List(Arc::new(im::vector![Value::Integer(1)])),
            &Value::Vector(Arc::new(im::vector![Value::Integer(1)]))
        ));
    }
}

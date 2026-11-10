//! Arithmetic and comparison builtins.

use num_traits::Signed;
use num_traits::ToPrimitive;
use num_traits::Zero;

use crate::context::EvalEngine;
use crate::env::Env;
use crate::error::EvalError;
use crate::gc::Gc;
use crate::value::{NativeFn, Value};
use std::sync::Arc;

/// A numeric argument, kept in whichever type it was written as. The
/// fold below holds one of these, so an all-integer call never allocates a
/// float and a mixed call widens once instead of per operand.
enum Num {
    Int(i64),
    Float(f64),
    /// An exact integer beyond the machine range (ADR-028 细则). Not
    /// `Copy`: the digits live in their shared handle.
    Big(num_bigint::BigInt),
}

impl Num {
    fn of(v: &Value) -> Result<Self, EvalError> {
        match v {
            Value::Integer(i) => Ok(Num::Int(*i)),
            Value::Float(f) => Ok(Num::Float(*f)),
            Value::BigInt(b) => Ok(Num::Big((**b).clone())),
            other => Err(EvalError::type_error("number", other.value_type())),
        }
    }
}

/// Left-fold numeric arguments. Integer/Integer stays integral, so
/// `(+ 9007199254740993 1)` is 9007199254740994, not 9007199254740992.
fn fold<F>(args: &[Value], op: F) -> Result<Value, EvalError>
where
    F: Fn(Num, Num) -> Result<Num, EvalError>,
{
    let first = args
        .first()
        .ok_or_else(|| EvalError::wrong_arg_count_min(1, 0))?;
    let mut acc = Num::of(first)?;
    for arg in args.iter().skip(1) {
        acc = op(acc, Num::of(arg)?)?;
    }
    Ok(match acc {
        Num::Int(i) => Value::Integer(i),
        Num::Float(f) => Value::Float(f),
        Num::Big(b) => Value::BigInt(std::sync::Arc::new(b)),
    })
}

impl Num {
    fn as_f64(self) -> f64 {
        match self {
            Num::Int(i) => i as f64,
            Num::Float(f) => f,
            // Unreachable through the guarded paths; a bigint that
            // slipped through widens best-effort rather than panicking.
            Num::Big(b) => b.to_f64().unwrap_or(f64::INFINITY),
        }
    }
}

/// Integer overflow between two machine integers is a hard error, not
/// silent wraparound or silent widening (ADR-028 细则): a bigint enters
/// only through an out-of-range literal or a bigint operand — the checked
/// error keeps pure-i64 programs' behavior unchanged. Exactness rules:
/// bigint × float mixes are type errors; bigint results stay bigint.
fn int_overflow(op: &str, a: i64, b: i64) -> EvalError {
    EvalError::custom(format!(
        "integer overflow: ({op} {a} {b}) is outside the 64-bit integer range"
    ))
}

pub fn add(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    fold(&args, |a, b| match (a, b) {
        (Num::Int(x), Num::Int(y)) => x
            .checked_add(y)
            .map(Num::Int)
            .ok_or_else(|| int_overflow("+", x, y)),
        (Num::Big(x), Num::Big(y)) => Ok(Num::Big(x + y)),
        (Num::Big(x), Num::Int(y)) => Ok(Num::Big(x + y)),
        (Num::Int(x), Num::Big(y)) => Ok(Num::Big(x + y)),
        // Exact/inexact boundary: never crossed silently (ADR-028 细则).
        (Num::Big(_), Num::Float(_)) | (Num::Float(_), Num::Big(_)) => Err(EvalError::type_error(
            "exact integer; bigint arithmetic does not mix with floats",
            "float",
        )),
        (x, y) => Ok(Num::Float(x.as_f64() + y.as_f64())),
    })
}

pub fn mul(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    fold(&args, |a, b| match (a, b) {
        (Num::Int(x), Num::Int(y)) => x
            .checked_mul(y)
            .map(Num::Int)
            .ok_or_else(|| int_overflow("*", x, y)),
        (Num::Big(x), Num::Big(y)) => Ok(Num::Big(x * y)),
        (Num::Big(x), Num::Int(y)) => Ok(Num::Big(x * y)),
        (Num::Int(x), Num::Big(y)) => Ok(Num::Big(x * y)),
        (Num::Big(_), Num::Float(_)) | (Num::Float(_), Num::Big(_)) => Err(EvalError::type_error(
            "exact integer; bigint arithmetic does not mix with floats",
            "float",
        )),
        (x, y) => Ok(Num::Float(x.as_f64() * y.as_f64())),
    })
}

pub fn sub(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    // Unary minus keeps the operand's own type.
    if args.len() == 1 {
        return match Num::of(&args[0])? {
            Num::Int(i) => i.checked_neg().map(Value::Integer).ok_or_else(|| {
                EvalError::custom(format!(
                    "integer overflow: (- {i}) is outside the 64-bit integer range"
                ))
            }),
            Num::Float(f) => Ok(Value::Float(-f)),
            Num::Big(b) => Ok(Value::BigInt(std::sync::Arc::new(-b))),
        };
    }
    fold(&args, |a, b| match (a, b) {
        (Num::Int(x), Num::Int(y)) => x
            .checked_sub(y)
            .map(Num::Int)
            .ok_or_else(|| int_overflow("-", x, y)),
        (Num::Big(x), Num::Big(y)) => Ok(Num::Big(x - y)),
        (Num::Big(x), Num::Int(y)) => Ok(Num::Big(x - y)),
        (Num::Int(x), Num::Big(y)) => Ok(Num::Big(x - y)),
        (Num::Big(_), Num::Float(_)) | (Num::Float(_), Num::Big(_)) => Err(EvalError::type_error(
            "exact integer; bigint arithmetic does not mix with floats",
            "float",
        )),
        (x, y) => Ok(Num::Float(x.as_f64() - y.as_f64())),
    })
}

pub fn div(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() == 1 {
        let operand = Num::of(args.first().expect("length checked"))?;
        if let Num::Int(0) = operand {
            return Err(EvalError::division_by_zero());
        }
        // Unary division always widens: (/ 1) is 1.0. A bigint
        // reciprocal is a float by the same contract — refused when the
        // conversion is not finite, so no silent infinity (ADR-028 细则).
        if let Num::Big(b) = &operand {
            let f = b.to_f64().unwrap_or(f64::INFINITY);
            if !f.is_finite() || f == 0.0 {
                return Err(EvalError::custom(
                    "(/ bigint) exceeds float range; use an exact division instead",
                ));
            }
            return Ok(Value::Float(1.0 / f));
        }
        return Ok(Value::Float(1.0 / operand.as_f64()));
    }
    fold(&args, |a, b| match (a, b) {
        (Num::Int(_), Num::Int(0)) => Err(EvalError::division_by_zero()),
        // Integer division truncates — existing contract, unchanged.
        // checked_div also covers `i64::MIN / -1`, which overflows.
        (Num::Int(x), Num::Int(y)) => x
            .checked_div(y)
            .map(Num::Int)
            .ok_or_else(|| int_overflow("/", x, y)),
        (Num::Big(_), Num::Int(0)) => Err(EvalError::division_by_zero()),
        // Bigint division truncates toward zero, matching the machine
        // integer contract (num-bigint's `/` is truncated division).
        (Num::Big(x), Num::Big(y)) => {
            if y.is_zero() {
                return Err(EvalError::division_by_zero());
            }
            Ok(Num::Big(x / y))
        }
        (Num::Big(x), Num::Int(y)) => {
            if y == 0 {
                return Err(EvalError::division_by_zero());
            }
            Ok(Num::Big(x / y))
        }
        (Num::Int(x), Num::Big(y)) => {
            if y.is_zero() {
                return Err(EvalError::division_by_zero());
            }
            Ok(Num::Big(x / y))
        }
        (Num::Big(_), Num::Float(_)) | (Num::Float(_), Num::Big(_)) => Err(EvalError::type_error(
            "exact integer; bigint arithmetic does not mix with floats",
            "float",
        )),
        (Num::Float(_), Num::Float(0.0)) => Err(EvalError::division_by_zero()),
        (x, y) => {
            let rhs = y.as_f64();
            if rhs == 0.0 {
                return Err(EvalError::division_by_zero());
            }
            Ok(Num::Float(x.as_f64() / rhs))
        }
    })
}

/// (sqrt x) → square root as a Float. A plain scalar numeric primitive:
/// one finite, non-negative argument, no shape or tensor argument.
pub fn sqrt(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let input = match &args[0] {
        Value::Integer(i) => *i as f64,
        Value::Float(f) => *f,
        Value::BigInt(b) => b.to_f64().unwrap_or(f64::INFINITY),
        other => return Err(EvalError::type_error("number", other.value_type())),
    };
    if !input.is_finite() {
        return Err(EvalError::custom("sqrt requires a finite number"));
    }
    if input < 0.0 {
        return Err(EvalError::custom("sqrt requires a non-negative number"));
    }
    Ok(Value::Float(input.sqrt()))
}

/// (mod a b) → integer remainder.
pub fn mod_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let a = Num::of(&args[0])?;
    let b = Num::of(&args[1])?;
    // Truncated remainders, matching the machine contract; a bigint
    // operand keeps the result exact (ADR-028 细则). wrapping_rem turns
    // the one case `%` would panic on (i64::MIN % -1) into its true
    // value, 0.
    match (a, b) {
        (Num::Int(a), Num::Int(b)) => {
            if b == 0 {
                return Err(EvalError::custom("division by zero in mod"));
            }
            Ok(Value::Integer(a.wrapping_rem(b)))
        }
        (Num::Int(a), Num::Big(b)) => {
            if b.is_zero() {
                return Err(EvalError::custom("division by zero in mod"));
            }
            Ok(Value::BigInt(std::sync::Arc::new(
                num_bigint::BigInt::from(a) % b,
            )))
        }
        (Num::Big(a), Num::Int(b)) => {
            if b == 0 {
                return Err(EvalError::custom("division by zero in mod"));
            }
            Ok(Value::BigInt(std::sync::Arc::new(a % b)))
        }
        (Num::Big(a), Num::Big(b)) => {
            if b.is_zero() {
                return Err(EvalError::custom("division by zero in mod"));
            }
            Ok(Value::BigInt(std::sync::Arc::new(a % b)))
        }
        _ => Err(EvalError::type_error("integer", "float")),
    }
}

// ── Comparison ─────────────────────────────────────────────────────

pub fn eq(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() < 2 {
        return Ok(Value::Boolean(true));
    }
    let first = &args[0];
    for other in args.iter().skip(1) {
        // Two exact integers compare numerically across widths (ADR-028
        // 细则): the machine range is a representation detail, not a
        // value distinction. Everything else keeps the structural
        // equality the contract pins.
        let numeric = match (first, other) {
            (Value::Integer(_) | Value::BigInt(_), Value::Integer(_) | Value::BigInt(_)) => true,
            _ => false,
        };
        let differs = if numeric {
            compare(first, other)? != Order::Equal
        } else {
            first != other
        };
        if differs {
            return Ok(Value::Boolean(false));
        }
    }
    Ok(Value::Boolean(true))
}

/// The total order `a b` satisfies, if any.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Order {
    Less,
    Equal,
    Greater,
}

impl Order {
    fn from_cmp(a: f64, b: f64) -> Self {
        if a < b {
            Order::Less
        } else if a > b {
            Order::Greater
        } else {
            Order::Equal
        }
    }
}

/// Compare two numbers. Integer/Integer compares exactly; anything with a
/// Float widens — after checking the f64 side is finite, so an infinity
/// produced by `(/ 0.0)` or an overflow can never be ordered silently.
///
/// The mixed case goes through i128 rather than straight to f64:
/// `9007199254740993` and `9007199254740992.0` are different values, and
/// rounding both to f64 would make them compare equal.
fn compare(a: &Value, b: &Value) -> Result<Order, EvalError> {
    match (a, b) {
        (Value::Integer(x), Value::Integer(y)) => Ok(match x.cmp(y) {
            std::cmp::Ordering::Less => Order::Less,
            std::cmp::Ordering::Equal => Order::Equal,
            std::cmp::Ordering::Greater => Order::Greater,
        }),
        (Value::Float(_), Value::Integer(_)) => compare(b, a).map(|order| match order {
            Order::Less => Order::Greater,
            Order::Equal => Order::Equal,
            Order::Greater => Order::Less,
        }),
        (Value::Integer(x), Value::Float(y)) => {
            if !y.is_finite() {
                return Err(EvalError::custom(
                    "cannot order against a non-finite number; use a finite number",
                ));
            }
            // Never convert `x` to f64. Any float at or beyond 2^53 is
            // exactly an integer, so those compare exactly too; below 2^53
            // the float's fractional part decides the tie.
            let y = *y;
            let magnitude = y.abs();
            if magnitude >= 9007199254740992.0 {
                // -2^63 is an i64; +2^63 and floats below -2^63 are not.
                if y >= 9223372036854775808.0 || y < -9223372036854775808.0 {
                    return Ok(if y > 0.0 { Order::Less } else { Order::Greater });
                }
                return Ok(match (*x as i128).cmp(&(y as i128)) {
                    std::cmp::Ordering::Less => Order::Less,
                    std::cmp::Ordering::Greater => Order::Greater,
                    std::cmp::Ordering::Equal => Order::Equal,
                });
            }
            let floor = y.floor();
            match (*x as i128).cmp(&(floor as i128)) {
                std::cmp::Ordering::Equal => Ok(if y > floor { Order::Less } else { Order::Equal }),
                std::cmp::Ordering::Less => Ok(Order::Less),
                std::cmp::Ordering::Greater => Ok(Order::Greater),
            }
        }
        (Value::Float(x), Value::Float(y)) => {
            if !x.is_finite() || !y.is_finite() {
                return Err(EvalError::custom(
                    "cannot order a non-finite number; use a finite number",
                ));
            }
            Ok(Order::from_cmp(*x, *y))
        }
        // Exact integers order numerically across widths (ADR-028 细则).
        (Value::Integer(x), Value::BigInt(y)) => {
            let order = num_bigint::BigInt::from(*x).cmp(y);
            Ok(match order {
                std::cmp::Ordering::Less => Order::Less,
                std::cmp::Ordering::Equal => Order::Equal,
                std::cmp::Ordering::Greater => Order::Greater,
            })
        }
        (Value::BigInt(x), Value::Integer(y)) => {
            let order = (**x).cmp(&num_bigint::BigInt::from(*y));
            Ok(match order {
                std::cmp::Ordering::Less => Order::Less,
                std::cmp::Ordering::Equal => Order::Equal,
                std::cmp::Ordering::Greater => Order::Greater,
            })
        }
        (Value::BigInt(x), Value::BigInt(y)) => {
            let order = (**x).cmp(y);
            Ok(match order {
                std::cmp::Ordering::Less => Order::Less,
                std::cmp::Ordering::Equal => Order::Equal,
                std::cmp::Ordering::Greater => Order::Greater,
            })
        }
        // Exact/inexact boundary: refusing, exactly like the arithmetic —
        // a widened f64 could silently misorder values below its
        // resolution (ADR-028 细则).
        (Value::BigInt(_), Value::Float(_)) | (Value::Float(_), Value::BigInt(_)) => {
            Err(EvalError::type_error(
                "exact integer; bigint ordering does not mix with floats",
                "float",
            ))
        }
        (other, _) => Err(EvalError::type_error("number", other.value_type())),
    }
}

/// N-ary ordering: `(< 1 2 3)` asserts every consecutive pair. Same shape
/// as arithmetic folding, so the old two-argument calls are unchanged.
fn cmp<F>(args: &[Value], op: F) -> Result<Value, EvalError>
where
    F: Fn(Order) -> bool,
{
    if args.len() < 2 {
        return Err(EvalError::wrong_arg_count_min(2, args.len()));
    }
    for pair in args.iter().zip(args.iter().skip(1)) {
        if !op(compare(pair.0, pair.1)?) {
            return Ok(Value::Boolean(false));
        }
    }
    Ok(Value::Boolean(true))
}

pub fn lt(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    cmp(&args, |o| o == Order::Less)
}

pub fn gt(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    cmp(&args, |o| o == Order::Greater)
}

pub fn le(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    cmp(&args, |o| o != Order::Greater)
}

pub fn ge(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    cmp(&args, |o| o != Order::Less)
}

// ── Extrema (ADR-035) ──────────────────────────────────────────────

/// (min x y ...) / (max x y ...) — the smallest/largest argument under
/// the existing numeric ordering (`compare`): exact across widths, mixed
/// int/float by the shared rules, non-numbers refused. Ties keep the
/// first occurrence. Zero arguments is refused (ADR-035).
fn extremum<F>(args: &[Value], challenger_wins: F) -> Result<Value, EvalError>
where
    F: Fn(Order) -> bool,
{
    if args.is_empty() {
        return Err(EvalError::wrong_arg_count_min(1, 0));
    }
    let mut best = 0;
    for i in 1..args.len() {
        if challenger_wins(compare(&args[i], &args[best])?) {
            best = i;
        }
    }
    Ok(args[best].clone())
}

pub fn min_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    extremum(&args, |order| order == Order::Less)
}

pub fn max_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    extremum(&args, |order| order == Order::Greater)
}

/// (abs x) — absolute value of a number. Machine integers follow the
/// checked rule shared with the arithmetic above: `(abs i64-min)` has no
/// positive 64-bit counterpart and is refused rather than wrapped.
/// Floats and bigints are exact (ADR-035).
pub fn abs(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    match &args[0] {
        Value::Integer(i) => i.checked_abs().map(Value::Integer).ok_or_else(|| {
            EvalError::custom(format!(
                "integer overflow: (abs {i}) is outside the 64-bit integer range"
            ))
        }),
        Value::Float(f) => Ok(Value::Float(f.abs())),
        Value::BigInt(b) => Ok(Value::BigInt(std::sync::Arc::new((**b).abs()))),
        other => Err(EvalError::type_error("number", other.value_type())),
    }
}

/// (not= x y ...) — the negation of `=` under the same rules: structural
/// for everything but exact integers, which compare numerically across
/// widths. Fewer than two arguments mirrors `=`'s true as false.
pub fn neq(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    let Value::Boolean(equal) = eq(args, engine)? else {
        unreachable!("eq returns a boolean")
    };
    Ok(Value::Boolean(!equal))
}

// ── Number / string conversions (ADR-035) ─────────────────────────

/// (number->string n [base]) — n as text, optionally in base 2..=36.
/// Integers and bigints render in the requested base; floats are inexact
/// by nature and stay decimal (base 10 only). A base outside 2..=36 is
/// refused.
pub fn number_to_string(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.is_empty() || args.len() > 2 {
        return Err(EvalError::wrong_arg_count_range(1, 2, args.len()));
    }
    let base = if args.len() == 2 {
        match &args[1] {
            Value::Integer(b) if (2..=36).contains(b) => *b as u32,
            _ => {
                return Err(EvalError::custom(
                    "number->string base must be an integer between 2 and 36",
                ));
            }
        }
    } else {
        10
    };
    match &args[0] {
        Value::Integer(i) if base == 10 => Ok(Value::String(i.to_string())),
        // Radix rendering goes through the bigint formatter, which
        // spells the sign for negative machine integers too.
        Value::Integer(i) => Ok(Value::String(
            num_bigint::BigInt::from(*i).to_str_radix(base),
        )),
        Value::BigInt(b) => Ok(Value::String((**b).to_str_radix(base))),
        Value::Float(f) if base == 10 => Ok(Value::String(format!("{f}"))),
        Value::Float(_) => Err(EvalError::custom(
            "floats render in base 10 only; call number->string without a base",
        )),
        other => Err(EvalError::type_error("number", other.value_type())),
    }
}

/// (string->number s) — the number `s` denotes, under the reader's own
/// numeric rules: machine integer first, then exact bigint, then float.
/// A string that is not a number literal is a typed rejection, not nil
/// (ADR-035's difference from Clojure's nil-returning parsers).
pub fn string_to_number(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let s = match &args[0] {
        Value::String(s) => s,
        other => return Err(EvalError::type_error("string", other.value_type())),
    };
    if let Ok(i) = s.parse::<i64>() {
        return Ok(Value::Integer(i));
    }
    if let Ok(b) = s.parse::<num_bigint::BigInt>() {
        return Ok(Value::BigInt(std::sync::Arc::new(b)));
    }
    // The float fallback is finite-only: "inf"/"NaN" are not zio numbers
    // and must not slip in through the parser.
    if let Ok(f) = s.parse::<f64>() {
        if f.is_finite() {
            return Ok(Value::Float(f));
        }
    }
    Err(EvalError::custom(format!(
        "string->number: {s:?} is not a number literal"
    )))
}

// ── Bit operations (ADR-036) ───────────────────────────────────────

/// One i64 operand, whatever bit operation needs it. The ADR pins i64
/// semantics, so bigint and float operands are refused rather than
/// widened or truncated.
fn int_operand(arg: &Value) -> Result<i64, EvalError> {
    match arg {
        Value::Integer(i) => Ok(*i),
        other => Err(EvalError::type_error("integer", other.value_type())),
    }
}

/// (bit-and x y ...) — bitwise AND, folded left; at least one argument.
pub fn bit_and(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.is_empty() {
        return Err(EvalError::wrong_arg_count_min(1, 0));
    }
    let mut acc = int_operand(&args[0])?;
    for other in args.iter().skip(1) {
        acc &= int_operand(other)?;
    }
    Ok(Value::Integer(acc))
}

/// (bit-or x y ...) — bitwise OR, folded left; at least one argument.
pub fn bit_or(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.is_empty() {
        return Err(EvalError::wrong_arg_count_min(1, 0));
    }
    let mut acc = int_operand(&args[0])?;
    for other in args.iter().skip(1) {
        acc |= int_operand(other)?;
    }
    Ok(Value::Integer(acc))
}

/// (bit-xor x y ...) — bitwise XOR, folded left; at least one argument.
pub fn bit_xor(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.is_empty() {
        return Err(EvalError::wrong_arg_count_min(1, 0));
    }
    let mut acc = int_operand(&args[0])?;
    for other in args.iter().skip(1) {
        acc ^= int_operand(other)?;
    }
    Ok(Value::Integer(acc))
}

/// (bit-not x) — bitwise complement; -1 is all bits set.
pub fn bit_not(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    Ok(Value::Integer(!int_operand(&args[0])?))
}

/// The shared shift core: the amount must be an i64 in 0..64 — a
/// negative amount or one at/after the width is refused, not wrapped.
fn shifted(args: &[Value], name: &str) -> Result<(i64, i64), EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let value = int_operand(&args[0])?;
    let amount = int_operand(&args[1])?;
    if !(0..64).contains(&amount) {
        return Err(EvalError::custom(format!(
            "{name} shift amount must be between 0 and 63, got {amount}"
        )));
    }
    Ok((value, amount))
}

/// (bit-shift-left x n) — x's bits moved n places up; bits leaving the
/// i64 range are dropped, which is the i64 wrap the ADR pins.
pub fn bit_shift_left(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    let (value, amount) = shifted(args, "bit-shift-left")?;
    Ok(Value::Integer(value << amount))
}

/// (bit-shift-right x n) — arithmetic shift, so the sign is kept.
pub fn bit_shift_right(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    let (value, amount) = shifted(args, "bit-shift-right")?;
    Ok(Value::Integer(value >> amount))
}

// ── Randomness (ADR-036) ───────────────────────────────────────────

/// xorshift64* state. Zero would lock the generator, so it is seeded
/// from the system clock on first use and re-seeded if the clock ever
/// hands back zero.
static RNG_STATE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn next_u64() -> u64 {
    use std::sync::atomic::Ordering::Relaxed;
    let mut s = RNG_STATE.load(Relaxed);
    if s == 0 {
        s = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        if s == 0 {
            s = 0x9E37_79B9_7F4A_7C15;
        }
    }
    s ^= s >> 12;
    s ^= s << 25;
    s ^= s >> 27;
    RNG_STATE.store(s, Relaxed);
    s.wrapping_mul(0x2545_F491_4F6C_DD1D)
}

/// (rand [bound]) → float — [0,1) with no argument, [0,bound) with one;
/// a bound at or below zero is refused (ADR-036).
pub fn rand(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() > 1 {
        return Err(EvalError::wrong_arg_count_range(0, 1, args.len()));
    }
    // 53 random mantissa bits: uniform over the f64s the interval holds.
    let unit = (next_u64() >> 11) as f64 / (1u64 << 53) as f64;
    match args.first() {
        None => Ok(Value::Float(unit)),
        Some(Value::Integer(b)) => {
            if *b <= 0 {
                Err(EvalError::custom(format!(
                    "rand bound must be positive, got {b}"
                )))
            } else {
                Ok(Value::Float(unit * *b as f64))
            }
        }
        Some(Value::Float(b)) => {
            if *b <= 0.0 {
                Err(EvalError::custom(format!(
                    "rand bound must be positive, got {b}"
                )))
            } else {
                Ok(Value::Float(unit * b))
            }
        }
        Some(other) => Err(EvalError::type_error("number", other.value_type())),
    }
}

/// (rand-int bound) → integer — uniform over [0, bound); the bound must
/// be a positive integer (ADR-036).
pub fn rand_int(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let bound = match &args[0] {
        Value::Integer(b) => *b,
        other => return Err(EvalError::type_error("integer", other.value_type())),
    };
    if bound <= 0 {
        return Err(EvalError::custom(format!(
            "rand-int bound must be positive, got {bound}"
        )));
    }
    Ok(Value::Integer((next_u64() % bound as u64) as i64))
}

pub fn register(env: &Gc<Env>) {
    // Arithmetic
    env.set(
        "+".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("+", add))),
    );
    env.set(
        "-".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("-", sub))),
    );
    env.set(
        "*".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("*", mul))),
    );
    env.set(
        "/".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("/", div))),
    );
    env.set(
        "mod".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("mod", mod_fn))),
    );
    env.set(
        "sqrt".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("sqrt", sqrt))),
    );
    env.set(
        "abs".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("abs", abs))),
    );
    env.set(
        "min".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("min", min_fn))),
    );
    env.set(
        "max".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("max", max_fn))),
    );

    // Comparison
    env.set(
        "=".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("=", eq))),
    );
    env.set(
        "not=".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("not=", neq))),
    );
    env.set(
        "<".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("<", lt))),
    );
    env.set(
        ">".into(),
        Value::NativeFunction(Arc::new(NativeFn::new(">", gt))),
    );
    env.set(
        "<=".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("<=", le))),
    );
    env.set(
        ">=".into(),
        Value::NativeFunction(Arc::new(NativeFn::new(">=", ge))),
    );

    // Number / string conversions
    env.set(
        "number->string".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("number->string", number_to_string))),
    );
    env.set(
        "string->number".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("string->number", string_to_number))),
    );

    // Bit operations (ADR-036)
    env.set(
        "bit-and".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("bit-and", bit_and))),
    );
    env.set(
        "bit-or".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("bit-or", bit_or))),
    );
    env.set(
        "bit-xor".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("bit-xor", bit_xor))),
    );
    env.set(
        "bit-not".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("bit-not", bit_not))),
    );
    env.set(
        "bit-shift-left".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("bit-shift-left", bit_shift_left))),
    );
    env.set(
        "bit-shift-right".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("bit-shift-right", bit_shift_right))),
    );

    // Randomness (ADR-036)
    env.set(
        "rand".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("rand", rand))),
    );
    env.set(
        "rand-int".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("rand-int", rand_int))),
    );
}

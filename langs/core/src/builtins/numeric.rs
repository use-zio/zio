//! Arithmetic and comparison builtins.
//!
//! The numeric tower (ADR-028 细则 + ADR-053 决定 2/3): machine integers,
//! bigints and exact rationals are exact; floats are inexact; complexes
//! are two-part values built from REAL halves. Exact × exact stays exact
//! through one normalized `Ratio` and integer results are absorbed back
//! into `Integer`/`BigInt`; a float operand floats the result; a bigint
//! × float mix is refused (see `mix_refusal`); machine-int overflow in
//! `+`/`-`/`*` stays a hard error.

use num_bigint::BigInt;
use num_bigint::Sign;
use num_rational::Ratio;
use num_traits::Signed;
use num_traits::ToPrimitive;
use num_traits::Zero;

use crate::context::EvalEngine;
use crate::env::Env;
use crate::error::EvalError;
use crate::gc::Gc;
use crate::value::{NativeFn, NativeMetadata, Value};
use std::sync::Arc;

/// A real numeric argument, kept in whichever type it was written as.
/// The fold below holds one of these, so an all-integer call never
/// allocates a float and a mixed call widens once instead of per operand.
/// Complexes never enter `Num`: the arithmetic entry points route them
/// to the two-part helpers first.
enum Num {
    Int(i64),
    Float(f64),
    /// An exact integer beyond the machine range (ADR-028 细则). Not
    /// `Copy`: the digits live in their shared handle.
    Big(BigInt),
    /// An exact non-integral rational (ADR-053). Integral ratios are
    /// absorbed at the construction points (`rat_value`), so a `Rat`
    /// here always has a genuine denominator.
    Rat(Ratio<BigInt>),
}

impl Num {
    fn of(v: &Value) -> Result<Self, EvalError> {
        match v {
            Value::Integer(i) => Ok(Num::Int(*i)),
            Value::Float(f) => Ok(Num::Float(*f)),
            Value::BigInt(b) => Ok(Num::Big((**b).clone())),
            Value::Rational(r) => Ok(Num::Rat((**r).clone())),
            // Complexes are refused at the real-operand boundary with a
            // message that names the tower level (value_type would say
            // "number" for both sides of the complaint).
            Value::Complex(_) => Err(EvalError::type_error("real number", "complex")),
            other => Err(EvalError::type_error("number", other.value_type())),
        }
    }
}

/// The canonical exact-rational construction point (ADR-053): an
/// integral ratio is absorbed back into `Integer`/`BigInt` — the tower
/// invariant that `Value::Rational` never holds an integral value.
fn rat_value(r: Ratio<BigInt>) -> Value {
    if r.is_integer() {
        big_value(r.to_integer())
    } else {
        Value::Rational(Arc::new(r))
    }
}

/// The integer construction point: a bigint that fits the machine range
/// is an `Integer` (cross-width equality/hash in `value.rs` relies on
/// this normalization).
fn big_value(b: BigInt) -> Value {
    match b.to_i64() {
        Some(i) => Value::Integer(i),
        None => Value::BigInt(Arc::new(b)),
    }
}

/// Best-effort f64 for an exact ratio. Ratios whose numerator or
/// denominator exceeds the float range widen toward the signed infinity
/// rather than panicking — this only runs on paths whose result is
/// already declared inexact.
fn ratio_to_f64(r: &Ratio<BigInt>) -> f64 {
    r.to_f64().unwrap_or(if r.is_negative() {
        f64::NEG_INFINITY
    } else {
        f64::INFINITY
    })
}

/// Convert a finite f64 to its exact value: ±m × 2^e with m an integer
/// of at most 53 bits (the binary expansion — no rounding, no loss).
/// Subnormals take the same shape with e = -1074. Both signed zeros map
/// to the exact zero; NaN must be excluded by the caller.
pub(crate) fn float_to_ratio(f: f64) -> Ratio<BigInt> {
    if f == 0.0 {
        return Ratio::zero();
    }
    let bits = f.to_bits();
    let negative = bits >> 63 == 1;
    let biased = ((bits >> 52) & 0x7ff) as i32;
    let mantissa = bits & ((1u64 << 52) - 1);
    let (m, e) = if biased == 0 {
        (mantissa, -1074i32)
    } else {
        (mantissa | (1u64 << 52), biased - 1075)
    };
    let magnitude = if e >= 0 {
        Ratio::from(BigInt::from(m) << (e as u64))
    } else {
        Ratio::new(BigInt::from(m), BigInt::from(1u8) << ((-e) as u64))
    };
    if negative {
        -magnitude
    } else {
        magnitude
    }
}

/// Exact value of a REAL as a ratio. Floats contribute their exact
/// binary expansion — mathematically defined, nothing is invented — but
/// the exact-only call sites never pass one (the Float arms above are
/// matched first); this arm exists so a slipped-through float degrades
/// to a defined value instead of panicking.
fn to_ratio(n: &Num) -> Ratio<BigInt> {
    match n {
        Num::Int(i) => Ratio::from(BigInt::from(*i)),
        Num::Big(b) => Ratio::from(b.clone()),
        Num::Rat(r) => r.clone(),
        Num::Float(f) => float_to_ratio(*f),
    }
}

/// Exact value of an Integer/BigInt/Rational (comparison/equality call
/// sites; the match arms guarantee no float or complex reaches here).
pub(crate) fn exact_ratio(v: &Value) -> Ratio<BigInt> {
    match v {
        Value::Integer(i) => Ratio::from(BigInt::from(*i)),
        Value::BigInt(b) => Ratio::from((**b).clone()),
        Value::Rational(r) => (**r).clone(),
        // Defensive: unreachable through the guarded arms.
        other => Ratio::from(BigInt::from(0)).max(exact_ratio_fallback(other)),
    }
}

fn exact_ratio_fallback(v: &Value) -> Ratio<BigInt> {
    match v {
        Value::Float(f) if f.is_finite() => float_to_ratio(*f),
        _ => Ratio::zero(),
    }
}

impl Num {
    fn as_f64(&self) -> f64 {
        match self {
            Num::Int(i) => *i as f64,
            Num::Float(f) => *f,
            // Unreachable through the guarded paths; a bigint that
            // slipped through widens best-effort rather than panicking.
            Num::Big(b) => b.to_f64().unwrap_or(f64::INFINITY),
            Num::Rat(r) => ratio_to_f64(r),
        }
    }

    fn is_zero(&self) -> bool {
        match self {
            Num::Int(i) => *i == 0,
            Num::Float(f) => *f == 0.0,
            Num::Big(b) => b.is_zero(),
            Num::Rat(r) => r.is_zero(),
        }
    }
}

/// Num → Value at every fold exit and two-part helper step: the same
/// absorption contract everywhere, so an integral ratio never leaks
/// into the value tower as `Rational`.
fn num_value(n: Num) -> Value {
    match n {
        Num::Int(i) => Value::Integer(i),
        Num::Float(f) => Value::Float(f),
        Num::Big(b) => Value::BigInt(Arc::new(b)),
        Num::Rat(r) => rat_value(r),
    }
}

// ── Pairwise real arithmetic ───────────────────────────────────────

/// Integer overflow between two machine integers is a hard error, not
/// silent wraparound or silent widening (ADR-028 细则): a bigint enters
/// only through an out-of-range literal or a bigint operand — the checked
/// error keeps pure-i64 programs' behavior unchanged.
fn int_overflow(op: &str, a: i64, b: i64) -> EvalError {
    EvalError::custom(format!(
        "integer overflow: ({op} {a} {b}) is outside the 64-bit integer range"
    ))
}

/// The ADR-028 exact/inexact boundary for bigint operands, kept verbatim:
/// widening a bigint operand to f64 silently drops digits, so bigint ×
/// float arithmetic is a typed refusal. Rationals are deliberately NOT
/// covered by this refusal (ADR-053 决定 2): `Rat × Float → Float` takes
/// the same column `Int × Float` always took — a rational's float
/// widening is the ordinary tower upcast (the value is already inexact
/// the moment a float joins), while a bigint's whole point is digits a
/// float cannot hold. Equality and ordering treat the boundary the same
/// way; only the float's exact binary expansion is used there.
fn mix_refusal() -> EvalError {
    EvalError::type_error(
        "exact integer; bigint arithmetic does not mix with floats",
        "float",
    )
}

fn num_add(a: Num, b: Num) -> Result<Num, EvalError> {
    match (&a, &b) {
        (Num::Int(x), Num::Int(y)) => x
            .checked_add(*y)
            .map(Num::Int)
            .ok_or_else(|| int_overflow("+", *x, *y)),
        (Num::Big(_), Num::Float(_)) | (Num::Float(_), Num::Big(_)) => Err(mix_refusal()),
        (Num::Float(_), _) | (_, Num::Float(_)) => {
            let (x, y) = (a.as_f64(), b.as_f64());
            Ok(Num::Float(x + y))
        }
        // Exact × exact (Int/Big/Rat) through one normalized ratio.
        _ => Ok(Num::Rat(to_ratio(&a) + to_ratio(&b))),
    }
}

fn num_mul(a: Num, b: Num) -> Result<Num, EvalError> {
    match (&a, &b) {
        (Num::Int(x), Num::Int(y)) => x
            .checked_mul(*y)
            .map(Num::Int)
            .ok_or_else(|| int_overflow("*", *x, *y)),
        (Num::Big(_), Num::Float(_)) | (Num::Float(_), Num::Big(_)) => Err(mix_refusal()),
        (Num::Float(_), _) | (_, Num::Float(_)) => {
            let (x, y) = (a.as_f64(), b.as_f64());
            Ok(Num::Float(x * y))
        }
        _ => Ok(Num::Rat(to_ratio(&a) * to_ratio(&b))),
    }
}

fn num_sub(a: Num, b: Num) -> Result<Num, EvalError> {
    match (&a, &b) {
        (Num::Int(x), Num::Int(y)) => x
            .checked_sub(*y)
            .map(Num::Int)
            .ok_or_else(|| int_overflow("-", *x, *y)),
        (Num::Big(_), Num::Float(_)) | (Num::Float(_), Num::Big(_)) => Err(mix_refusal()),
        (Num::Float(_), _) | (_, Num::Float(_)) => {
            let (x, y) = (a.as_f64(), b.as_f64());
            Ok(Num::Float(x - y))
        }
        _ => Ok(Num::Rat(to_ratio(&a) - to_ratio(&b))),
    }
}

fn num_div(a: Num, b: Num) -> Result<Num, EvalError> {
    match (&a, &b) {
        (Num::Big(_), Num::Float(_)) | (Num::Float(_), Num::Big(_)) => Err(mix_refusal()),
        (Num::Float(_), _) | (_, Num::Float(_)) => {
            let (x, y) = (a.as_f64(), b.as_f64());
            if y == 0.0 {
                return Err(EvalError::division_by_zero());
            }
            Ok(Num::Float(x / y))
        }
        // Exact ÷ exact is an exact rational — division no longer
        // truncates (ADR-053 决定 2, destructive: (/ 3 2) → 3/2) and no
        // longer overflows: `(/ i64-min -1)` reduces through the ratio
        // to the exact bigint 2^63. Integral results absorb at the fold
        // exit, so (/ 6 2) is still 3.
        _ => {
            let divisor = to_ratio(&b);
            if divisor.is_zero() {
                return Err(EvalError::division_by_zero());
            }
            Ok(Num::Rat(to_ratio(&a) / divisor))
        }
    }
}

/// Unary negation on the tower (Int stays checked, per `-`).
fn num_neg(n: Num) -> Result<Num, EvalError> {
    match n {
        Num::Int(i) => i.checked_neg().map(Num::Int).ok_or_else(|| {
            EvalError::custom(format!(
                "integer overflow: (- {i}) is outside the 64-bit integer range"
            ))
        }),
        Num::Float(f) => Ok(Num::Float(-f)),
        Num::Big(b) => Ok(Num::Big(-b)),
        Num::Rat(r) => Ok(Num::Rat(-r)),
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
    Ok(num_value(acc))
}

// ── Complex arithmetic (ADR-053 决定 2) ────────────────────────────

fn is_complex(v: &Value) -> bool {
    matches!(v, Value::Complex(_))
}

fn has_complex(args: &[Value]) -> bool {
    args.iter().any(is_complex)
}

/// The two-part view: a real number participates as (itself, exact 0).
fn parts_of(v: &Value) -> Result<(Value, Value), EvalError> {
    match v {
        Value::Complex(c) => Ok((c.0.clone(), c.1.clone())),
        Value::Integer(_) | Value::BigInt(_) | Value::Rational(_) | Value::Float(_) => {
            Ok((v.clone(), Value::Integer(0)))
        }
        other => Err(EvalError::type_error("number", other.value_type())),
    }
}

/// A REAL half of a complex: the four tower levels, nothing else.
fn check_real_part(v: &Value) -> Result<(), EvalError> {
    match v {
        Value::Integer(_) | Value::BigInt(_) | Value::Rational(_) | Value::Float(_) => Ok(()),
        Value::Complex(_) => Err(EvalError::type_error("real number", "complex")),
        other => Err(EvalError::type_error("number", other.value_type())),
    }
}

/// The float half of a *float-promoted* complex. Strict on bigints: a
/// bigint half cannot widen without dropping digits, so a mixed
/// (bigint, float) complex — only constructible from an unnormalized
/// literal, never from the arithmetic — is refused under the ADR-028
/// rule instead of silently promoted.
fn promote_f64(v: &Value) -> Result<f64, EvalError> {
    match v {
        Value::Float(f) => Ok(*f),
        Value::Integer(i) => Ok(*i as f64),
        Value::Rational(r) => Ok(ratio_to_f64(r)),
        Value::BigInt(_) => Err(mix_refusal()),
        other => Err(EvalError::type_error("number", other.value_type())),
    }
}

/// Best-effort f64 for a part whose result is already declared inexact
/// (inexact sqrt fallback, float hypot): bigint halves widen with the
/// signed infinity guard instead of refusing, because no exactness
/// claim is being made on this path.
fn part_f64(v: &Value) -> Result<f64, EvalError> {
    match v {
        Value::Float(f) => Ok(*f),
        Value::Integer(i) => Ok(*i as f64),
        Value::Rational(r) => Ok(ratio_to_f64(r)),
        Value::BigInt(b) => Ok(b.to_f64().unwrap_or(if b.sign() == Sign::Minus {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        })),
        other => Err(EvalError::type_error("number", other.value_type())),
    }
}

fn exact_zero(v: &Value) -> bool {
    match v {
        Value::Integer(i) => *i == 0,
        Value::BigInt(b) => b.is_zero(),
        _ => false,
    }
}

/// The complex construction point (ADR-053 决定 2): halves must be REAL;
/// a float half floats both (CL upcasting); an exact-integer-zero
/// imaginary half is stripped to the real half (a float 0.0 half is
/// kept — CL keeps the inexactness). The arithmetic below routes every
/// two-part result through here, so normalization holds tower-wide.
fn make_complex(real: Value, imag: Value) -> Result<Value, EvalError> {
    check_real_part(&real)?;
    check_real_part(&imag)?;
    // The normalization itself lives in the representation layer
    // (ADR-053), shared with the reader's `#C(a b)` literal.
    if matches!(real, Value::Float(_)) || matches!(imag, Value::Float(_)) {
        // A bigint half cannot widen without dropping digits, so the
        // mixed (bigint, float) complex is refused here instead of
        // being silently promoted (ADR-028 rule).
        let r = promote_f64(&real)?;
        let i = promote_f64(&imag)?;
        return Ok(Value::Complex(Arc::new((Value::Float(r), Value::Float(i)))));
    }
    Ok(Value::complex(real, imag))
}

/// Pairwise real arithmetic on values — the machinery the complex
/// combiners reuse, so tower rules (absorption, Rat×Float, ADR-028
/// refusal) apply to complex halves with no special casing.
fn value_op(
    a: &Value,
    b: &Value,
    op: fn(Num, Num) -> Result<Num, EvalError>,
) -> Result<Value, EvalError> {
    let n = op(Num::of(a)?, Num::of(b)?)?;
    Ok(num_value(n))
}

fn value_is_zero(v: &Value) -> bool {
    Num::of(v).map(|n| n.is_zero()).unwrap_or(false)
}

type Combiner = fn(Value, Value, Value, Value) -> Result<(Value, Value), EvalError>;

fn complex_add_parts(a: Value, b: Value, c: Value, d: Value) -> Result<(Value, Value), EvalError> {
    Ok((
        value_op(&a, &c, num_add)?,
        value_op(&b, &d, num_add)?,
    ))
}

fn complex_sub_parts(a: Value, b: Value, c: Value, d: Value) -> Result<(Value, Value), EvalError> {
    Ok((
        value_op(&a, &c, num_sub)?,
        value_op(&b, &d, num_sub)?,
    ))
}

/// (a+bi)(c+di) = (ac − bd) + (ad + bc)i — the halves go through the
/// same checked real ops, so machine-int overflow inside a complex
/// multiply is the same hard error it is outside.
fn complex_mul_parts(a: Value, b: Value, c: Value, d: Value) -> Result<(Value, Value), EvalError> {
    let ac = value_op(&a, &c, num_mul)?;
    let bd = value_op(&b, &d, num_mul)?;
    let ad = value_op(&a, &d, num_mul)?;
    let bc = value_op(&b, &c, num_mul)?;
    Ok((
        value_op(&ac, &bd, num_sub)?,
        value_op(&ad, &bc, num_add)?,
    ))
}

/// (a+bi)/(c+di) = ((ac + bd) + (bc − ad)i) / (c² + d²) — the conjugate
/// form; a zero divisor (exact zero or float 0.0) is the shared
/// division_by_zero.
fn complex_div_parts(a: Value, b: Value, c: Value, d: Value) -> Result<(Value, Value), EvalError> {
    let cc = value_op(&c, &c, num_mul)?;
    let dd = value_op(&d, &d, num_mul)?;
    let denom = value_op(&cc, &dd, num_add)?;
    if value_is_zero(&denom) {
        return Err(EvalError::division_by_zero());
    }
    let ac = value_op(&a, &c, num_mul)?;
    let bd = value_op(&b, &d, num_mul)?;
    let bc = value_op(&b, &c, num_mul)?;
    let ad = value_op(&a, &d, num_mul)?;
    let re = value_op(&value_op(&ac, &bd, num_add)?, &denom, num_div)?;
    let im = value_op(&value_op(&bc, &ad, num_sub)?, &denom, num_div)?;
    Ok((re, im))
}

/// Fold the two-part view left across the arguments and normalize once
/// at the end — the complex mirror of `fold`.
fn complex_fold(args: &[Value], combine: Combiner) -> Result<Value, EvalError> {
    let first = args
        .first()
        .ok_or_else(|| EvalError::wrong_arg_count_min(1, 0))?;
    let (mut re, mut im) = parts_of(first)?;
    for arg in args.iter().skip(1) {
        let (c, d) = parts_of(arg)?;
        let (next_re, next_im) = combine(re, im, c, d)?;
        re = next_re;
        im = next_im;
    }
    make_complex(re, im)
}

// ── Arithmetic entry points ────────────────────────────────────────

pub fn add(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if has_complex(args) {
        return complex_fold(args, complex_add_parts);
    }
    fold(args, num_add)
}

pub fn mul(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if has_complex(args) {
        return complex_fold(args, complex_mul_parts);
    }
    fold(args, num_mul)
}

pub fn sub(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    // Unary minus keeps the operand's own type.
    if args.len() == 1 {
        return Ok(num_value(num_neg(Num::of(&args[0])?)?));
    }
    if has_complex(args) {
        return complex_fold(args, complex_sub_parts);
    }
    fold(args, num_sub)
}

pub fn div(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() == 1 {
        let operand = args.first().expect("length checked");
        if let Value::Complex(c) = operand {
            // 1 / (a+bi) through the shared conjugate form.
            let (re, im) = complex_div_parts(
                Value::Integer(1),
                Value::Integer(0),
                c.0.clone(),
                c.1.clone(),
            )?;
            return make_complex(re, im);
        }
        // Unary float keeps its own contract, unchanged: the reciprocal
        // is a float and a zero divisor is a real infinity (pinned by
        // runtime_contract — binary float ÷0.0 errors, unary does not).
        if let Num::Float(f) = Num::of(operand)? {
            return Ok(Value::Float(1.0 / f));
        }
        // Exact reciprocal: 1/n is exact — (/ 2) is 1/2 (CL), and a
        // bigint reciprocal is exact instead of the old range-checked
        // float widening (ADR-053 retires that refusal with the rest of
        // the truncating-division contract).
        let n = num_div(Num::Int(1), Num::of(operand)?)?;
        return Ok(num_value(n));
    }
    if has_complex(args) {
        return complex_fold(args, complex_div_parts);
    }
    fold(args, num_div)
}

// ── sqrt (ADR-053 决定 2) ──────────────────────────────────────────

/// Floor square root of a non-negative bigint (Newton from above; the
/// iterate stops decreasing exactly at ⌊√n⌋).
fn isqrt(n: &BigInt) -> BigInt {
    if n.is_zero() {
        return BigInt::zero();
    }
    let mut x = BigInt::from(1u8) << (((n.bits() + 1) / 2) as usize);
    loop {
        let next = (&x + &(n / &x)) >> 1usize;
        if next >= x {
            break;
        }
        x = next;
    }
    x
}

/// Exact square root of a non-negative ratio, when the numerator and
/// denominator are both perfect squares.
fn perfect_square_ratio(r: &Ratio<BigInt>) -> Option<Ratio<BigInt>> {
    let numer = r.numer();
    let denom = r.denom();
    let root_n = isqrt(numer);
    if &root_n * &root_n != *numer {
        return None;
    }
    let root_d = isqrt(denom);
    if &root_d * &root_d != *denom {
        return None;
    }
    Some(Ratio::new(root_n, root_d))
}

/// sqrt of a negative exact real: |x| = magnitude > 0. A perfect square
/// yields the exact #c(0 k); otherwise the principal root is inexact by
/// nature and the float half carries it: #c(0.0 f) — the float zero
/// imaginary half is kept, per the construction contract.
fn sqrt_negative_exact(magnitude: Ratio<BigInt>) -> Result<Value, EvalError> {
    if let Some(root) = perfect_square_ratio(&magnitude) {
        return make_complex(Value::Integer(0), rat_value(root));
    }
    make_complex(
        Value::Float(0.0),
        Value::Float(ratio_to_f64(&magnitude).sqrt()),
    )
}

/// Principal square root of a+bi (branch cut along the negative real
/// axis). Exact halves first try the half-angle form: with
/// r = √(a²+b²), the principal root is √((r+a)/2) + sign(b)·√((r−a)/2)i
/// — exact whenever every square root involved is a perfect square
/// ratio (e.g. #c(3 4) → #c(2 1)). Anything else is inexact by nature
/// and falls to the float halves via Smith's algorithm, which is stable
/// across the branch cut; non-finite halves are refused.
fn complex_sqrt(real: &Value, imag: &Value) -> Result<Value, EvalError> {
    let float_involved =
        matches!(real, Value::Float(_)) || matches!(imag, Value::Float(_));
    if !float_involved {
        let a = to_ratio(&Num::of(real)?);
        let b = to_ratio(&Num::of(imag)?);
        let r2 = a.clone() * a.clone() + b.clone() * b.clone();
        if let Some(r) = perfect_square_ratio(&r2) {
            let two = Ratio::from(BigInt::from(2u8));
            let x2 = (r.clone() + a.clone()) / two.clone();
            let y2 = (r.clone() - a.clone()) / two;
            if let (Some(xs), Some(ys)) = (perfect_square_ratio(&x2), perfect_square_ratio(&y2)) {
                // sign(b) picks the side of the branch cut; b = 0 opens
                // upward (+).
                let y = if b.is_negative() { -ys } else { ys };
                return make_complex(rat_value(xs), rat_value(y));
            }
        }
    }
    let x = part_f64(real)?;
    let y = part_f64(imag)?;
    if !x.is_finite() || !y.is_finite() {
        return Err(EvalError::custom("sqrt requires finite numbers"));
    }
    let t = x.hypot(y);
    let (re, im) = if x >= 0.0 {
        let w = ((t + x) / 2.0).sqrt();
        let im = if w == 0.0 { 0.0 } else { y / (2.0 * w) };
        (w, im)
    } else {
        // x < 0 forces w > 0, so the division below is safe.
        let w = ((t - x) / 2.0).sqrt();
        let im = w.copysign(y);
        (y / (2.0 * w), im)
    };
    make_complex(Value::Float(re), Value::Float(im))
}

/// (sqrt x) — the principal square root on the tower (ADR-053 决定 2).
/// Non-negative reals keep the float contract; negative reals produce a
/// complex (exact when |x| is a perfect square, float otherwise — the
/// old "requires a non-negative number" refusal is retired); complex
/// arguments get the principal value.
pub fn sqrt(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    match &args[0] {
        Value::Complex(c) => complex_sqrt(&c.0, &c.1),
        Value::Float(f) => {
            if !f.is_finite() {
                return Err(EvalError::custom("sqrt requires a finite number"));
            }
            if *f < 0.0 {
                return make_complex(Value::Float(0.0), Value::Float((-f).sqrt()));
            }
            Ok(Value::Float(f.sqrt()))
        }
        Value::Integer(i) => {
            if *i >= 0 {
                return Ok(Value::Float((*i as f64).sqrt()));
            }
            // -i64::MIN is not an i64 — negate through the bigint.
            sqrt_negative_exact(Ratio::from(-BigInt::from(*i)))
        }
        Value::BigInt(b) => match b.sign() {
            Sign::Minus => sqrt_negative_exact(Ratio::from(-(**b).clone())),
            _ => {
                let input = b.to_f64().unwrap_or(f64::INFINITY);
                if !input.is_finite() {
                    return Err(EvalError::custom("sqrt requires a finite number"));
                }
                Ok(Value::Float(input.sqrt()))
            }
        },
        Value::Rational(r) => {
            if r.is_negative() {
                sqrt_negative_exact(r.abs())
            } else {
                // Non-negative rational keeps the float contract.
                Ok(Value::Float(ratio_to_f64(r).sqrt()))
            }
        }
        other => Err(EvalError::type_error("number", other.value_type())),
    }
}

// ── mod / rem (ADR-053 决定 3) ─────────────────────────────────────

/// The shared mod/rem core. `floor = true` is `mod` (result's sign
/// follows the divisor, CL floor semantics — destructive flip from the
/// old truncated remainder); `floor = false` is `rem` (sign follows the
/// dividend, the old mod behavior under its new name). Both extend to
/// all REAL: exact halves stay exact through the ratio form
/// r = a − b·q with q = floor (or trunc) of a/b; a float half floats
/// the result (Rat×Float in the Int×Float column; bigint × float keeps
/// the ADR-028 refusal); zero divisors are the typed division_by_zero;
/// non-finite floats are refused outright.
fn remainder(args: &[Value], floor: bool, name: &str) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let a = Num::of(&args[0])?;
    let b = Num::of(&args[1])?;
    for (n, arg) in [(&a, &args[0]), (&b, &args[1])] {
        if let (Num::Float(f), Value::Float(_)) = (n, arg) {
            if !f.is_finite() {
                return Err(EvalError::custom(format!(
                    "{name} requires finite numbers, got {f}"
                )));
            }
        }
    }
    match (&a, &b) {
        (Num::Big(_), Num::Float(_)) | (Num::Float(_), Num::Big(_)) => Err(mix_refusal()),
        (Num::Float(_), _) | (_, Num::Float(_)) => {
            let x = a.as_f64();
            let y = b.as_f64();
            if y == 0.0 {
                return Err(EvalError::division_by_zero());
            }
            // Rust's `%` truncates toward zero — flip the sign into the
            // divisor's half-open cell for floor semantics. A zero
            // result loses its -0.0 sign: mod/rem count values, not
            // signed zeros.
            let mut r = x % y;
            if floor && r != 0.0 && (r < 0.0) != (y < 0.0) {
                r += y;
            }
            if r == 0.0 {
                r = 0.0;
            }
            Ok(Value::Float(r))
        }
        _ => {
            let ar = to_ratio(&a);
            let br = to_ratio(&b);
            if br.is_zero() {
                return Err(EvalError::division_by_zero());
            }
            // The ratio form has no machine edge: i64::MIN mod -1
            // reduces to 0 through the bigint instead of panicking.
            let quotient = (ar.clone() / br.clone());
            let q = if floor { quotient.floor() } else { quotient.trunc() };
            let r = ar - br * Ratio::from(q);
            Ok(rat_value(r))
        }
    }
}

/// (mod a b) — floor remainder; the result's sign follows the divisor.
pub fn mod_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    remainder(args, true, "mod")
}

/// (rem a b) — truncated remainder; the result's sign follows the
/// dividend (the pre-0.7.0 mod behavior under its own name).
pub fn rem_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    remainder(args, false, "rem")
}

// ── floor / ceiling / truncate / round (ADR-053 决定 3) ────────────

#[derive(Clone, Copy)]
enum RoundingMode {
    Floor,
    Ceiling,
    Truncate,
    Round,
}

/// round half-to-even on an exact ratio (num-rational's `round` is
/// half-away-from-zero, which is not the contract): compare the doubled
/// remainder against the denominator, and break ties toward the even
/// neighbor.
/// The integer part of r, truncated toward zero (exact).
fn ratio_trunc(r: &Ratio<BigInt>) -> BigInt {
    r.numer() / r.denom()
}

/// The remainder of the truncated division — it carries the numerator's
/// sign (the denominator is positive).
fn ratio_remainder(r: &Ratio<BigInt>) -> BigInt {
    r.numer() - &(ratio_trunc(r) * r.denom())
}

/// The largest integer ≤ r (exact). A negative ratio floors BELOW it:
/// num-rational's Integer trait truncates, so the correction is here.
fn ratio_floor(r: &Ratio<BigInt>) -> BigInt {
    let trunc = ratio_trunc(r);
    if ratio_remainder(r).sign() == Sign::Minus {
        trunc - BigInt::from(1u8)
    } else {
        trunc
    }
}

/// The smallest integer ≥ r (exact).
fn ratio_ceil(r: &Ratio<BigInt>) -> BigInt {
    let trunc = ratio_trunc(r);
    if ratio_remainder(r).sign() == Sign::Plus {
        trunc + BigInt::from(1u8)
    } else {
        trunc
    }
}

fn round_ratio_ties_even(r: &Ratio<BigInt>) -> BigInt {
    let numer = r.numer();
    let denom = r.denom();
    let negative = numer.sign() == Sign::Minus;
    let an = numer.abs();
    let q = &an / denom;
    let rem = &an % denom;
    let twice = &rem + &rem;
    let magnitude = match twice.cmp(denom) {
        std::cmp::Ordering::Less => q,
        std::cmp::Ordering::Greater => &q + BigInt::from(1u8),
        std::cmp::Ordering::Equal => {
            if q.bit(0) {
                &q + BigInt::from(1u8)
            } else {
                q
            }
        }
    };
    if negative {
        -magnitude
    } else {
        magnitude
    }
}

/// The single-value rounding family: integers keep themselves, rationals
/// produce the exact neighboring integer, floats keep floatness (CL
/// 同), complexes are refused — the family is REAL-only.
fn rounding(args: &[Value], mode: RoundingMode) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    match &args[0] {
        Value::Integer(_) | Value::BigInt(_) => Ok(args[0].clone()),
        Value::Float(f) => Ok(Value::Float(match mode {
            RoundingMode::Floor => f.floor(),
            RoundingMode::Ceiling => f.ceil(),
            RoundingMode::Truncate => f.trunc(),
            RoundingMode::Round => f.round_ties_even(),
        })),
        // The Ratio arms floor/ceil to an exact integer; the result is a
        // machine integer when it fits and a bigint otherwise.
        // The exact rounding of a rational: num-rational's Integer
        // trait truncates toward zero, so floor/ceil are computed here
        // (a negative ratio floors BELOW it).
        Value::Rational(r) => Ok(big_value(match mode {
            RoundingMode::Floor => ratio_floor(r),
            RoundingMode::Ceiling => ratio_ceil(r),
            RoundingMode::Truncate => ratio_trunc(r),
            RoundingMode::Round => round_ratio_ties_even(r),
        })),
        Value::Complex(_) => Err(EvalError::type_error("real number", "complex")),
        other => Err(EvalError::type_error("number", other.value_type())),
    }
}

/// (floor x) — the greatest integer ≤ x.
pub fn floor(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    rounding(args, RoundingMode::Floor)
}

/// (ceiling x) — the least integer ≥ x.
pub fn ceiling(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    rounding(args, RoundingMode::Ceiling)
}

/// (truncate x) — the integer part toward zero.
pub fn truncate(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    rounding(args, RoundingMode::Truncate)
}

/// (round x) — nearest integer, halves to even.
pub fn round(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    rounding(args, RoundingMode::Round)
}

/// `(complex-parts x)` — the two REAL parts of a complex value as a
/// two-element vector `[real imag]` (ADR-053). The compiler's constant
/// tagging needs both halves; a non-complex is a typed refusal.
pub fn complex_parts_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    match &args[0] {
        Value::Complex(parts) => Ok(Value::Vector(Arc::new(im::vector![
            parts.0.clone(),
            parts.1.clone(),
        ]))),
        // A non-complex answers nil — the native is a probe.
        _ => Ok(Value::Nil),
    }
}

/// (1+ x) — x plus one, preserving the exactness class through the
/// shared `+` (CL 1+).
pub fn one_plus(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    add(&[args[0].clone(), Value::Integer(1)], engine)
}

// ── Comparison ─────────────────────────────────────────────────────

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

fn order_of(o: std::cmp::Ordering) -> Order {
    match o {
        std::cmp::Ordering::Less => Order::Less,
        std::cmp::Ordering::Equal => Order::Equal,
        std::cmp::Ordering::Greater => Order::Greater,
    }
}

/// Compare two REAL numbers. Integer/Integer compares exactly; anything
/// with a Float widens — after checking the f64 side is finite, so an
/// infinity produced by `(/ 0.0)` or an overflow can never be ordered
/// silently.
///
/// The mixed int/float case goes through i128 rather than straight to
/// f64: `9007199254740993` and `9007199254740992.0` are different
/// values, and rounding both to f64 would make them compare equal.
/// Rationals compare through the shared ratio form; a rational against
/// a float uses the float's exact binary expansion, so `(< 1/2 0.6)`
/// decides on true values. Complexes are not a partially-ordered type:
/// they are refused by name (ADR-053 决定 2).
fn compare(a: &Value, b: &Value) -> Result<Order, EvalError> {
    if is_complex(a) || is_complex(b) {
        return Err(EvalError::custom(
            "complex is not ordered; <, <=, >, >=, min and max compare real numbers only",
        ));
    }
    match (a, b) {
        (Value::Integer(x), Value::Integer(y)) => Ok(order_of(x.cmp(y))),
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
                return Ok(order_of((*x as i128).cmp(&(y as i128))));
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
            Ok(order_of(BigInt::from(*x).cmp(y)))
        }
        (Value::BigInt(x), Value::Integer(y)) => {
            Ok(order_of((**x).cmp(&BigInt::from(*y))))
        }
        (Value::BigInt(x), Value::BigInt(y)) => Ok(order_of((**x).cmp(y))),
        // Rationals join the exact order (ADR-053 决定 2).
        (Value::Rational(x), Value::Rational(y)) => Ok(order_of((**x).cmp(&**y))),
        (Value::Rational(x), Value::Integer(y)) => {
            Ok(order_of((**x).cmp(&Ratio::from(BigInt::from(*y)))))
        }
        (Value::Integer(x), Value::Rational(y)) => {
            Ok(order_of(Ratio::from(BigInt::from(*x)).cmp(&**y)))
        }
        (Value::Rational(x), Value::BigInt(y)) => Ok(order_of((**x).cmp(&Ratio::from((**y).clone())))),
        (Value::BigInt(x), Value::Rational(y)) => Ok(order_of(Ratio::from((**x).clone()).cmp(&**y))),
        // Exact vs float through the float's exact binary expansion —
        // the same rule `=` uses; non-finite floats still refuse to
        // order (they are not values on a line).
        (Value::Rational(x), Value::Float(y)) => {
            if !y.is_finite() {
                return Err(EvalError::custom(
                    "cannot order against a non-finite number; use a finite number",
                ));
            }
            Ok(order_of((**x).cmp(&float_to_ratio(*y))))
        }
        (Value::Float(x), Value::Rational(y)) => {
            if !x.is_finite() {
                return Err(EvalError::custom(
                    "cannot order a non-finite number; use a finite number",
                ));
            }
            Ok(order_of(float_to_ratio(*x).cmp(&**y)))
        }
        // Exact/inexact boundary for bigints: refusing, exactly like the
        // arithmetic — a widened f64 could silently misorder values
        // below its resolution (ADR-028 细则). Int×Float keeps its i128
        // path above, and Rat×Float is exact by construction, so this
        // refusal now only covers the one widening that loses digits.
        (Value::BigInt(_), Value::Float(_)) | (Value::Float(_), Value::BigInt(_)) => {
            Err(EvalError::type_error(
                "exact integer; bigint ordering does not mix with floats",
                "float",
            ))
        }
        (other, _) => Err(EvalError::type_error("number", other.value_type())),
    }
}

/// Numeric equality across the tower (ADR-053 决定 2). Exact reals
/// compare through one normalized ratio; a float against an exact value
/// compares through the float's exact binary expansion ±m×2^e (m ≤ 53
/// bits) — nothing is rounded, so `(= 1/2 0.5)` is true and
/// `(= 1/3 0.3333333333333333)` is false. A non-finite float equals
/// nothing exact (NaN equals nothing at all cross-type). Float = float
/// keeps the bits contract unchanged, including NaN self-equality and
/// ±0.0 distinction. Complexes participate partwise: a real number is a
/// complex with an exact-zero imaginary half.
fn numeric_eq(a: &Value, b: &Value) -> Result<bool, EvalError> {
    match (a, b) {
        (Value::Float(x), Value::Float(y)) => Ok(x.to_bits() == y.to_bits()),
        (Value::Complex(x), Value::Complex(y)) => {
            Ok(numeric_eq(&x.0, &y.0)? && numeric_eq(&x.1, &y.1)?)
        }
        (Value::Complex(x), other) => {
            Ok(numeric_eq(&x.0, other)? && numeric_eq(&x.1, &Value::Integer(0))?)
        }
        (other, Value::Complex(y)) => {
            Ok(numeric_eq(other, &y.0)? && numeric_eq(&Value::Integer(0), &y.1)?)
        }
        (Value::Float(x), other) | (other, Value::Float(x))
            if matches!(
                other,
                Value::Integer(_) | Value::BigInt(_) | Value::Rational(_)
            ) =>
        {
            if !x.is_finite() {
                return Ok(false);
            }
            Ok(float_to_ratio(*x) == exact_ratio(other))
        }
        (
            Value::Integer(_) | Value::BigInt(_) | Value::Rational(_),
            Value::Integer(_) | Value::BigInt(_) | Value::Rational(_),
        ) => Ok(exact_ratio(a) == exact_ratio(b)),
        // Everything else keeps the structural equality the contract
        // pins (= is not a universal coalescing operator).
        _ => Ok(a == b),
    }
}

/// N-ary numeric equality: `(= a b c)` asserts every value numerically
/// equal to the first, across tower levels.
pub fn eq(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() < 2 {
        return Ok(Value::Boolean(true));
    }
    let first = &args[0];
    for other in args.iter().skip(1) {
        if !numeric_eq(first, other)? {
            return Ok(Value::Boolean(false));
        }
    }
    Ok(Value::Boolean(true))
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
/// the existing numeric ordering (`compare`): exact across widths and
/// through the rationals, mixed int/float by the shared rules, REAL
/// only (complexes are refused), non-numbers refused. Ties keep the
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

/// (abs x) — absolute value on the tower. Machine integers follow the
/// checked rule shared with the arithmetic above: `(abs i64-min)` has no
/// positive 64-bit counterpart and is refused rather than wrapped.
/// Floats, bigints and rationals are exact. A complex is |a+bi|: when
/// a²+b² is a perfect square the result is exact — `(abs #c(3 4))` is 5
/// — otherwise it is the float hypot (a float half always floats the
/// result).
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
        Value::BigInt(b) => Ok(Value::BigInt(Arc::new((**b).abs()))),
        Value::Rational(r) => Ok(rat_value(r.abs())),
        Value::Complex(c) => {
            let (re, im) = (&c.0, &c.1);
            if matches!(re, Value::Float(_)) || matches!(im, Value::Float(_)) {
                let x = promote_f64(re)?;
                let y = promote_f64(im)?;
                return Ok(Value::Float(x.hypot(y)));
            }
            // Exact halves: the sum of squares goes through the ratio
            // form so machine squares cannot overflow on the way.
            let a = to_ratio(&Num::of(re)?);
            let b = to_ratio(&Num::of(im)?);
            let sum = a.clone() * a.clone() + b.clone() * b.clone();
            if let Some(root) = perfect_square_ratio(&sum) {
                return Ok(rat_value(root));
            }
            Ok(Value::Float(ratio_to_f64(&a).hypot(ratio_to_f64(&b))))
        }
        other => Err(EvalError::type_error("number", other.value_type())),
    }
}

/// (not= x y ...) — the negation of `=` under the same rules: numeric
/// across tower levels for numbers, structural for everything else.
/// Fewer than two arguments mirrors `=`'s true as false.
pub fn neq(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    let Value::Boolean(equal) = eq(args, engine)? else {
        unreachable!("eq returns a boolean")
    };
    Ok(Value::Boolean(!equal))
}

// ── Tower predicates (ADR-053 决定 2/5) ────────────────────────────

/// (rational? x) — x is an exact rational: rational fractions and
/// integers alike (CL rationalp — every integer is a rational). Floats
/// are inexact and complexes are not rational.
pub fn rational_p(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    Ok(Value::Boolean(matches!(
        &args[0],
        Value::Integer(_) | Value::BigInt(_) | Value::Rational(_)
    )))
}

/// (complex? x) — x is a complex number; reals (including floats) are
/// not (CL complexp on the tower's Complex level).
pub fn complex_p(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    Ok(Value::Boolean(matches!(&args[0], Value::Complex(_))))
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
        return Ok(Value::BigInt(Arc::new(b)));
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

// ── Registration metadata (docs/libdoc-convention.md) ───────────────
// Signatures mirror the real behavior above: exact/int-float/bigint
// boundaries, checked overflow, and the unary/binary dual shapes.

const ADD_META: NativeMetadata = NativeMetadata {
    params: &["x"],
    rest: Some("more"),
    category: "numeric",
    doc: "(+ x more...) — 返回所有参数之和。
整数相加保持精确，机器整数溢出是硬错误而非静默回绕；有理数参与时结果经精确规范化（整数结果吸收回整数）；浮点提升为浮点；复数按塔规则逐部分相加；bigint 与浮点混合是类型错误。
  (+ 1 2 3)
  ;; => 6

  (+ 9007199254740993 1)
  ;; => 9007199254740994

  (+ 1/2 1/3)
  ;; => 5/6",
};

const SUB_META: NativeMetadata = NativeMetadata {
    params: &["x"],
    rest: Some("more"),
    category: "numeric",
    doc: "(- x more...) — 一元时取相反数，多元时从左往右依次相减。
一元 (- x) 保持 x 自身的类型；整数相减保持精确，溢出是硬错误；有理数参与时结果经精确规范化；混合浮点提升为浮点；复数逐部分相减；bigint 与浮点混合是类型错误。
  (- 5 2 1)
  ;; => 2

  (- 3)
  ;; => -3",
};

const MUL_META: NativeMetadata = NativeMetadata {
    params: &["x"],
    rest: Some("more"),
    category: "numeric",
    doc: "(* x more...) — 返回所有参数之积。
整数相乘保持精确，机器整数溢出是硬错误；有理数参与时结果经精确规范化（整数结果吸收回整数）；浮点提升为浮点；复数按 (ac−bd)+(ad+bc)i 相乘；bigint 与浮点混合是类型错误。
  (* 2 3 4)
  ;; => 24

  (* 1/2 4)
  ;; => 2",
};

const DIV_META: NativeMetadata = NativeMetadata {
    params: &["x"],
    rest: Some("more"),
    category: "numeric",
    doc: "(/ x more...) — 一元时取精确倒数，多元时从左往右依次相除。
整数除整数不再截断：商是有理数，整除尽才回落整数（0.7.0 破坏性翻转）；除法不再溢出，(/ i64-min -1) 是精确 bigint；浮点提升为浮点，浮点除以 0.0 是除零错误；bigint 与浮点混合是类型错误；复数按共轭公式相除；一元 (/ x) 对精确数返回精确倒数、对浮点返回浮点倒数（(/ 0.0) 是真正的无穷大）。
  (/ 3 2)
  ;; => 3/2

  (/ 6 2)
  ;; => 3

  (/ 2.0)
  ;; => 0.5",
};

const MOD_META: NativeMetadata = NativeMetadata {
    params: &["a", "b"],
    rest: None,
    category: "numeric",
    doc: "(mod a b) — floor 语义取模：结果符号随除数，与 floor 的商配套（0.7.0 起由截断翻转为 floor，破坏性）。
扩展到全 REAL（整数/bigint/有理数/浮点）；精确参数保持精确；浮点非有限值是类型化拒绝；b 为 0（含浮点 0.0）是除零错误。
  (mod 7 3)
  ;; => 1

  (mod -7 3)
  ;; => 2

  (mod 7 -3)
  ;; => -2

  (mod 7.5 2)
  ;; => 1.5",
};

const REM_META: NativeMetadata = NativeMetadata {
    params: &["a", "b"],
    rest: None,
    category: "numeric",
    doc: "(rem a b) — 截断余数：结果符号随被除数，与 truncate 的商配套。
0.7.0 前 mod 的行为在 rem 名下延续；与 mod 同扩展到全 REAL（整数/bigint/有理数/浮点），零除数是除零错误，浮点非有限值拒绝。
  (rem 7 3)
  ;; => 1

  (rem -7 3)
  ;; => -1",
};

const FLOOR_META: NativeMetadata = NativeMetadata {
    params: &["x"],
    rest: None,
    category: "numeric",
    doc: "(floor x) — 返回不大于 x 的最大整数（向下取整）。
整数保型返回自身；有理数取对应整数（机器范围内是 Integer，超出是 bigint）；浮点保型返回浮点（CL 同）；复数拒绝。
  (floor 1.7)
  ;; => 1.0

  (floor -7/2)
  ;; => -4",
};

const CEILING_META: NativeMetadata = NativeMetadata {
    params: &["x"],
    rest: None,
    category: "numeric",
    doc: "(ceiling x) — 返回不小于 x 的最小整数（向上取整）。
类型规则与 floor 相同：整数保型、有理数取整、浮点保型、复数拒绝。
  (ceiling 1.2)
  ;; => 2.0

  (ceiling 7/2)
  ;; => 4",
};

const TRUNCATE_META: NativeMetadata = NativeMetadata {
    params: &["x"],
    rest: None,
    category: "numeric",
    doc: "(truncate x) — 返回 x 的整数部分（向零截断）。
类型规则与 floor 相同：整数保型、有理数取整、浮点保型、复数拒绝。
  (truncate 7/2)
  ;; => 3

  (truncate -1.7)
  ;; => -1.0",
};

const ROUND_META: NativeMetadata = NativeMetadata {
    params: &["x"],
    rest: None,
    category: "numeric",
    doc: "(round x) — 返回最接近 x 的整数，半值取偶（banker's rounding）。
类型规则与 floor 相同：整数保型、有理数取整、浮点保型、复数拒绝。
  (round 2.5)
  ;; => 2.0

  (round 3.5)
  ;; => 4.0",
};

const COMPLEX_PARTS_META: NativeMetadata = NativeMetadata {
    params: &["x"],
    rest: None,
    doc: "(complex-parts x) — 复数的两个实部（ADR-053）：两元素向量 =[real imag]=，非复数返回 nil（探针式原生）。
  (complex-parts #c(1 2))
  ;; => [1 2]",
    category: "numeric",
};

const ONE_PLUS_META: NativeMetadata = NativeMetadata {
    params: &["x"],
    rest: None,
    category: "numeric",
    doc: "(1+ x) — 返回 x + 1，精确性类别保持不变（CL 1+）。
走与 + 相同的塔规则：整数保型（溢出是硬错误）、有理数规范化、浮点保型、复数逐部分加一。
  (1+ 7/2)
  ;; => 9/2

  (1+ 2)
  ;; => 3",
};

const RATIONAL_Q_META: NativeMetadata = {
    NativeMetadata {
        params: &["x"],
        rest: None,
        category: "numeric",
        doc: "(rational? x) — x 是否是精确有理数（CL rationalp）。
有理分数与精确整数（含 bigint）为真——每个整数都是有理数；浮点非精确为假，复数为假。
  (rational? 1/2)
  ;; => true

  (rational? 3)
  ;; => true

  (rational? 0.5)
  ;; => false",
    }
};

const COMPLEX_Q_META: NativeMetadata = NativeMetadata {
    params: &["x"],
    rest: None,
    category: "numeric",
    doc: "(complex? x) — x 是否是复数。
仅复数值为真；一切实数（含浮点）为假。
  (complex? #c(1 2))
  ;; => true

  (complex? 3)
  ;; => false",
};

const SQRT_META: NativeMetadata = NativeMetadata {
    params: &["x"],
    rest: None,
    category: "numeric",
    doc: "(sqrt x) — 返回 x 的主值平方根。
非负实数返回浮点（合同不变）；负实数返回复数：|x| 完全平方时精确（(sqrt -4) → #c(0 2)），否则浮点（(sqrt -1) → #c(0 1)）；复数参数按分枝切割主值平方根计算，精确半角可表示时精确；非有限数拒绝。
  (sqrt 9)
  ;; => 3.0

  (sqrt -1)
  ;; => #c(0 1)",
};

const ABS_META: NativeMetadata = NativeMetadata {
    params: &["x"],
    rest: None,
    category: "numeric",
    doc: "(abs x) — 返回 x 的绝对值。
机器整数遵循与算术一致的检查规则（i64::MIN 没有正对应值，拒绝而非回绕）；浮点、bigint 与有理数精确；复数取 |a+bi|：精确部分平方和恰为完全平方时精确（(abs #c(3 4)) → 5），否则浮点 hypot。
  (abs -3)
  ;; => 3

  (abs #c(3 4))
  ;; => 5",
};

const MIN_META: NativeMetadata = NativeMetadata {
    params: &["x"],
    rest: Some("more"),
    category: "numeric",
    doc: "(min x more...) — 返回最小的参数。
使用共享数值全序：精确整数跨宽度比较、有理数经比值比较、混合 int/float 按共享规则；仅限 REAL，复数是类型化拒绝；非有限浮点与非数字拒绝；并列时保留最先出现者；零参数拒绝。
  (min 3 1 2)
  ;; => 1",
};

const MAX_META: NativeMetadata = NativeMetadata {
    params: &["x"],
    rest: Some("more"),
    category: "numeric",
    doc: "(max x more...) — 返回最大的参数。
使用共享数值全序：精确整数跨宽度比较、有理数经比值比较、混合 int/float 按共享规则；仅限 REAL，复数是类型化拒绝；非有限浮点与非数字拒绝；并列时保留最先出现者；零参数拒绝。
  (max 3 1 2)
  ;; => 3",
};

const NUM_EQ_META: NativeMetadata = NativeMetadata {
    params: &[],
    rest: Some("items"),
    category: "numeric",
    doc: "(= items...) — 全部参数数值相等时为 true，否则 false。
跨塔级数值比较：精确整数跨宽度、有理数经比值；浮点对精确数用浮点精确二进制展开比较（(= 1/2 0.5) → true），浮点对浮点维持按位比较；NaN 不等于任何精确值；复数逐部分参与（实数视作虚部为 0 的复数）；非数字按结构相等；少于两个参数返回 true。
  (= 2 2.0)
  ;; => true

  (= 1/2 0.5)
  ;; => true

  (= 1/3 0.3333333333333333)
  ;; => false",
};

const NEQ_META: NativeMetadata = NativeMetadata {
    params: &[],
    rest: Some("items"),
    category: "numeric",
    doc: "(not= items...) — (= items...) 的否定。
与 = 同一套比较规则；少于两个参数时返回 false（= 的 true 镜像）。
  (not= 1 2)
  ;; => true",
};

const LT_META: NativeMetadata = NativeMetadata {
    params: &["x", "y"],
    rest: Some("more"),
    category: "numeric",
    doc: "(< x y more...) — 断言每对相邻参数严格递增。
至少两个参数；仅限 REAL——复数是类型化拒绝；整数与浮点混合经 i128 精确比较（不损失 2^53 以上精度），有理数与浮点按浮点精确二进制展开比较；非有限浮点与非数字是类型化拒绝。
  (< 1 2 3)
  ;; => true

  (< 1/2 0.6)
  ;; => true",
};

const GT_META: NativeMetadata = NativeMetadata {
    params: &["x", "y"],
    rest: Some("more"),
    category: "numeric",
    doc: "(> x y more...) — 断言每对相邻参数严格递减。
比较规则与 < 相同：跨宽度精确，复数与非有限浮点拒绝。
  (> 3 2 1)
  ;; => true",
};

const LE_META: NativeMetadata = NativeMetadata {
    params: &["x", "y"],
    rest: Some("more"),
    category: "numeric",
    doc: "(<= x y more...) — 断言每对相邻参数非递减。
比较规则与 < 相同：跨宽度精确，复数与非有限浮点拒绝。
  (<= 1 1 2)
  ;; => true",
};

const GE_META: NativeMetadata = NativeMetadata {
    params: &["x", "y"],
    rest: Some("more"),
    category: "numeric",
    doc: "(>= x y more...) — 断言每对相邻参数非递增。
比较规则与 < 相同：跨宽度精确，复数与非有限浮点拒绝。
  (>= 2 2 1)
  ;; => true",
};

const NUMBER_TO_STRING_META: NativeMetadata = NativeMetadata {
    params: &["n"],
    rest: Some("base"),
    category: "numeric",
    doc: "(number->string n base?) — 把数字渲染为文本，可选进制 base 在 2..=36。
整数与 bigint 按请求进制渲染（负数带符号）；浮点天生非精确，只支持十进制（必须省略 base）；越界进制是错误。
  (number->string 255 16)
  ;; => \"ff\"",
};

const STRING_TO_NUMBER_META: NativeMetadata = NativeMetadata {
    params: &["s"],
    rest: None,
    category: "numeric",
    doc: "(string->number s) — 解析 s 表示的数字，依次按机器整数、精确 bigint、浮点尝试。
不是数字字面量时是类型化拒绝，不返回 nil；浮点回退只接受有限值，\"inf\"/\"NaN\" 不是 zio 数字。
  (string->number \"42\")
  ;; => 42

  (string->number \"1.5\")
  ;; => 1.5",
};

const BIT_AND_META: NativeMetadata = NativeMetadata {
    params: &["x"],
    rest: Some("more"),
    category: "numeric",
    doc: "(bit-and x more...) — 按位与，从左往右折叠。
全部参数必须是机器整数（i64）；bigint 与浮点拒绝而非截断。
  (bit-and 12 10)
  ;; => 8",
};

const BIT_OR_META: NativeMetadata = NativeMetadata {
    params: &["x"],
    rest: Some("more"),
    category: "numeric",
    doc: "(bit-or x more...) — 按位或，从左往右折叠。
全部参数必须是机器整数（i64）。
  (bit-or 12 10)
  ;; => 14",
};

const BIT_XOR_META: NativeMetadata = NativeMetadata {
    params: &["x"],
    rest: Some("more"),
    category: "numeric",
    doc: "(bit-xor x more...) — 按位异或，从左往右折叠。
全部参数必须是机器整数（i64）。
  (bit-xor 12 10)
  ;; => 6",
};

const BIT_NOT_META: NativeMetadata = NativeMetadata {
    params: &["x"],
    rest: None,
    category: "numeric",
    doc: "(bit-not x) — 按位取反。
参数必须是机器整数（i64）；-1 是全 1，故 (bit-not 0) 为 -1。
  (bit-not 0)
  ;; => -1",
};

const BIT_SHIFT_LEFT_META: NativeMetadata = NativeMetadata {
    params: &["x", "n"],
    rest: None,
    category: "numeric",
    doc: "(bit-shift-left x n) — 左移 n 位。
n 必须是 0..64 的整数，越界拒绝；移出 i64 范围的位被丢弃（ADR-036 约定的 i64 回绕）。
  (bit-shift-left 1 4)
  ;; => 16",
};

const BIT_SHIFT_RIGHT_META: NativeMetadata = NativeMetadata {
    params: &["x", "n"],
    rest: None,
    category: "numeric",
    doc: "(bit-shift-right x n) — 算术右移 n 位，符号保持。
n 必须是 0..64 的整数，越界拒绝；负数右移保持符号位。
  (bit-shift-right -8 1)
  ;; => -4",
};

const RAND_META: NativeMetadata = NativeMetadata {
    params: &[],
    rest: Some("bound"),
    category: "numeric",
    doc: "(rand bound?) — 返回 [0,1) 的浮点随机数；给定正数 bound 时返回 [0,bound)。
53 位随机尾数，区间内均匀；bound ≤ 0 是错误；确定性 xorshift 源，不是密码学安全随机。
  (rand 10)
  ;; => 3.84…（[0,10) 内浮点，每次运行不同）",
};

const RAND_INT_META: NativeMetadata = NativeMetadata {
    params: &["bound"],
    rest: None,
    category: "numeric",
    doc: "(rand-int bound) — 返回 [0, bound) 内的整数随机数。
bound 必须是正整数，否则是错误；确定性 xorshift 源，不是密码学安全随机。
  (rand-int 10)
  ;; => 7（[0,10) 内整数，每次运行不同）",
};

pub fn register(env: &Gc<Env>) {
    // Arithmetic
    env.set(
        "+".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("+", add).with_metadata(&ADD_META))),
    );
    env.set(
        "-".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("-", sub).with_metadata(&SUB_META))),
    );
    env.set(
        "*".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("*", mul).with_metadata(&MUL_META))),
    );
    env.set(
        "/".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("/", div).with_metadata(&DIV_META))),
    );
    env.set(
        "mod".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("mod", mod_fn).with_metadata(&MOD_META),
        )),
    );
    env.set(
        "rem".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("rem", rem_fn).with_metadata(&REM_META),
        )),
    );
    env.set(
        "floor".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("floor", floor).with_metadata(&FLOOR_META),
        )),
    );
    env.set(
        "ceiling".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("ceiling", ceiling).with_metadata(&CEILING_META),
        )),
    );
    env.set(
        "truncate".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("truncate", truncate).with_metadata(&TRUNCATE_META),
        )),
    );
    env.set(
        "round".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("round", round).with_metadata(&ROUND_META),
        )),
    );
    env.set(
        "1+".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("1+", one_plus).with_metadata(&ONE_PLUS_META),
        )),
    );
    env.set(
        "complex-parts".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("complex-parts", complex_parts_fn).with_metadata(&COMPLEX_PARTS_META),
        )),
    );
    env.set(
        "sqrt".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("sqrt", sqrt).with_metadata(&SQRT_META),
        )),
    );
    env.set(
        "abs".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("abs", abs).with_metadata(&ABS_META))),
    );
    env.set(
        "min".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("min", min_fn).with_metadata(&MIN_META),
        )),
    );
    env.set(
        "max".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("max", max_fn).with_metadata(&MAX_META),
        )),
    );

    // Comparison
    env.set(
        "=".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("=", eq).with_metadata(&NUM_EQ_META))),
    );
    env.set(
        "not=".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("not=", neq).with_metadata(&NEQ_META),
        )),
    );
    env.set(
        "<".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("<", lt).with_metadata(&LT_META))),
    );
    env.set(
        ">".into(),
        Value::NativeFunction(Arc::new(NativeFn::new(">", gt).with_metadata(&GT_META))),
    );
    env.set(
        "<=".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("<=", le).with_metadata(&LE_META))),
    );
    env.set(
        ">=".into(),
        Value::NativeFunction(Arc::new(NativeFn::new(">=", ge).with_metadata(&GE_META))),
    );

    // Tower predicates (ADR-053)
    env.set(
        "rational?".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("rational?", rational_p).with_metadata(&RATIONAL_Q_META),
        )),
    );
    env.set(
        "complex?".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("complex?", complex_p).with_metadata(&COMPLEX_Q_META),
        )),
    );

    // Number / string conversions
    env.set(
        "number->string".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("number->string", number_to_string).with_metadata(&NUMBER_TO_STRING_META),
        )),
    );
    env.set(
        "string->number".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("string->number", string_to_number).with_metadata(&STRING_TO_NUMBER_META),
        )),
    );

    // Bit operations (ADR-036)
    env.set(
        "bit-and".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("bit-and", bit_and).with_metadata(&BIT_AND_META),
        )),
    );
    env.set(
        "bit-or".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("bit-or", bit_or).with_metadata(&BIT_OR_META),
        )),
    );
    env.set(
        "bit-xor".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("bit-xor", bit_xor).with_metadata(&BIT_XOR_META),
        )),
    );
    env.set(
        "bit-not".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("bit-not", bit_not).with_metadata(&BIT_NOT_META),
        )),
    );
    env.set(
        "bit-shift-left".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("bit-shift-left", bit_shift_left).with_metadata(&BIT_SHIFT_LEFT_META),
        )),
    );
    env.set(
        "bit-shift-right".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("bit-shift-right", bit_shift_right).with_metadata(&BIT_SHIFT_RIGHT_META),
        )),
    );

    // Randomness (ADR-036)
    env.set(
        "rand".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("rand", rand).with_metadata(&RAND_META),
        )),
    );
    env.set(
        "rand-int".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("rand-int", rand_int).with_metadata(&RAND_INT_META),
        )),
    );
}

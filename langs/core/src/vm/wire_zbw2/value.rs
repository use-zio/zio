//! ZBW2 string interning, capture descriptors, binding sources, and `Constant` <-> `ZbwValue` codecs.

use std::collections::HashMap;
use std::sync::Arc;

use im::Vector;
use num_bigint::{BigInt, Sign};
use num_rational::Ratio;
use zio_zbw::container::{StringPoolView, encode_string_pool};
use zio_zbw::value::{CANONICAL_NAN_BITS, mode, tag};
use zio_zbw::varint::{Cursor, write_sleb128, write_uleb128};
use zio_zbw::{DecodeError, DecodeLimits};

use crate::doc::DocFormat;
use crate::error::EvalError;
use crate::value::Value;
use crate::vm::{BindingSource, Constant};

pub(super) fn zbw_err(err: DecodeError) -> EvalError {
    EvalError::custom(format!("zbw2: {err}"))
}

// ─── String interner ────────────────────────────────────────────────────

pub(super) struct StringInterner<'a> {
    list: Vec<&'a str>,
    index: HashMap<&'a str, u64>,
}

impl<'a> StringInterner<'a> {
    pub(super) fn with_capacity(cap: usize) -> Self {
        Self {
            list: Vec::with_capacity(cap),
            index: HashMap::with_capacity(cap),
        }
    }

    #[inline]
    pub(super) fn intern(&mut self, s: &'a str) -> u64 {
        if let Some(&idx) = self.index.get(s) {
            return idx;
        }
        let idx = self.list.len() as u64;
        self.index.insert(s, idx);
        self.list.push(s);
        idx
    }

    #[inline]
    pub(super) fn intern_opt(&mut self, s: Option<&'a str>) -> u64 {
        match s {
            Some(text) => self.intern(text) + 1,
            None => 0,
        }
    }

    pub(super) fn encode_section(&self) -> Result<Vec<u8>, EvalError> {
        encode_string_pool(&self.list, None).map_err(zbw_err)
    }
}

pub(super) fn pool_str<'a>(pool: &StringPoolView<'a>, idx: u64) -> Result<&'a str, EvalError> {
    let idx_usize =
        usize::try_from(idx).map_err(|_| EvalError::custom("zbw2: string index overflow"))?;
    pool.get(idx_usize)
        .ok_or_else(|| EvalError::custom(format!("zbw2: string pool index {idx} out of bounds")))
}

pub(super) fn pool_opt_str<'a>(
    pool: &StringPoolView<'a>,
    raw: u64,
) -> Result<Option<&'a str>, EvalError> {
    if raw == 0 {
        Ok(None)
    } else {
        Ok(Some(pool_str(pool, raw - 1)?))
    }
}

pub(super) fn read_usize(cur: &mut Cursor<'_>, what: &'static str) -> Result<usize, EvalError> {
    let v = cur.read_uleb128().map_err(zbw_err)?;
    usize::try_from(v).map_err(|_| EvalError::custom(format!("zbw2: {what} exceeds usize")))
}

pub(super) fn read_u32(cur: &mut Cursor<'_>, what: &'static str) -> Result<u32, EvalError> {
    let v = cur.read_uleb128().map_err(zbw_err)?;
    u32::try_from(v).map_err(|_| EvalError::custom(format!("zbw2: {what} exceeds u32")))
}

// ─── Doc format / Capture / BindingSource helpers ───────────────────────

pub(super) fn doc_format_to_code(fmt: DocFormat) -> u8 {
    match fmt {
        DocFormat::Unknown => 0,
        DocFormat::Org => 1,
        DocFormat::Markdown => 2,
    }
}

pub(super) fn doc_format_from_code(code: u8) -> Result<DocFormat, EvalError> {
    match code {
        0 => Ok(DocFormat::Unknown),
        1 => Ok(DocFormat::Org),
        2 => Ok(DocFormat::Markdown),
        other => Err(EvalError::custom(format!(
            "zbw2: invalid doc format code {other}"
        ))),
    }
}

pub(super) fn encode_capture(out: &mut Vec<u8>, value: &Value) -> Result<(), EvalError> {
    let Value::Vector(parts) = value else {
        return Err(EvalError::invalid_form(
            "zbw2: capture descriptor must be vector",
        ));
    };
    if parts.len() != 2 {
        return Err(EvalError::invalid_form(
            "zbw2: capture descriptor must have 2 elements",
        ));
    }
    let kind_str = match parts.front() {
        Some(Value::Keyword(k)) => k.as_str(),
        Some(Value::String(s)) => s.as_str(),
        _ => {
            return Err(EvalError::invalid_form(
                "zbw2: capture descriptor kind must be keyword",
            ));
        }
    };
    let kind_code: u8 = match kind_str {
        "local" => 0,
        "capture" => 1,
        "state-load" => 2,
        other => {
            return Err(EvalError::invalid_form(format!(
                "zbw2: unknown capture kind '{other}'"
            )));
        }
    };
    let Some(Value::Integer(index)) = parts.get(1) else {
        return Err(EvalError::invalid_form(
            "zbw2: capture descriptor index must be integer",
        ));
    };
    let idx = u64::try_from(*index)
        .map_err(|_| EvalError::invalid_form("zbw2: negative capture index"))?;
    out.push(kind_code);
    write_uleb128(out, idx);
    Ok(())
}

pub(super) fn decode_capture(cur: &mut Cursor<'_>) -> Result<Value, EvalError> {
    let kind = match cur.read_u8().map_err(zbw_err)? {
        0 => "local",
        1 => "capture",
        2 => "state-load",
        other => {
            return Err(EvalError::custom(format!(
                "zbw2: unknown capture kind tag {other}"
            )));
        }
    };
    let idx = cur.read_uleb128().map_err(zbw_err)?;
    let idx_i64 =
        i64::try_from(idx).map_err(|_| EvalError::custom("zbw2: capture index overflow"))?;
    let mut parts = Vector::new();
    parts.push_back(Value::Keyword(kind.into()));
    parts.push_back(Value::Integer(idx_i64));
    #[allow(clippy::arc_with_non_send_sync)]
    Ok(Value::Vector(Arc::new(parts)))
}

pub(super) fn encode_binding_source<'a>(
    out: &mut Vec<u8>,
    src: &'a BindingSource,
    interner: &mut StringInterner<'a>,
) {
    match src {
        BindingSource::Local(idx) => {
            out.push(0);
            write_uleb128(out, *idx as u64);
        }
        BindingSource::Capture(idx) => {
            out.push(1);
            write_uleb128(out, *idx as u64);
        }
        BindingSource::Global(name) => {
            out.push(2);
            write_uleb128(out, interner.intern(name));
        }
    }
}

pub(super) fn decode_binding_source(
    cur: &mut Cursor<'_>,
    pool: &StringPoolView<'_>,
) -> Result<BindingSource, EvalError> {
    match cur.read_u8().map_err(zbw_err)? {
        0 => Ok(BindingSource::Local(read_usize(cur, "binding local")?)),
        1 => Ok(BindingSource::Capture(read_usize(cur, "binding capture")?)),
        2 => {
            let sid = cur.read_uleb128().map_err(zbw_err)?;
            Ok(BindingSource::Global(pool_str(pool, sid)?.to_owned()))
        }
        other => Err(EvalError::custom(format!(
            "zbw2: unknown BindingSource tag {other}"
        ))),
    }
}

// ─── BigInt / Constant <-> ZbwValue conversion ──────────────────────────

fn write_bigint_payload(out: &mut Vec<u8>, bi: &BigInt) {
    let (sign, mag) = bi.to_bytes_be();
    match sign {
        Sign::NoSign => {
            out.push(0x00);
            out.push(0x00);
        }
        Sign::Plus => {
            out.push(0x00);
            write_uleb128(out, mag.len() as u64);
            out.extend_from_slice(&mag);
        }
        Sign::Minus => {
            out.push(0x01);
            write_uleb128(out, mag.len() as u64);
            out.extend_from_slice(&mag);
        }
    }
}

fn read_bigint_payload(cur: &mut Cursor<'_>, limits: &DecodeLimits) -> Result<BigInt, EvalError> {
    let sign = cur.read_u8().map_err(zbw_err)?;
    let negative = match sign {
        0x00 => false,
        0x01 => true,
        _ => {
            return Err(zbw_err(DecodeError::InvalidValue(
                "invalid bigint sign byte",
            )));
        }
    };
    let len = cur.read_usize().map_err(zbw_err)?;
    cur.checked_count(len, limits.max_bytes, 1, "bigint")
        .map_err(zbw_err)?;
    let mag = cur.read_exact(len, "bigint").map_err(zbw_err)?;
    if mag.first() == Some(&0) {
        return Err(zbw_err(DecodeError::InvalidValue(
            "bigint magnitude must not have leading zero bytes",
        )));
    }
    if negative && mag.is_empty() {
        return Err(zbw_err(DecodeError::InvalidValue(
            "negative zero bigint is illegal",
        )));
    }
    if mag.is_empty() {
        Ok(BigInt::from(0))
    } else {
        Ok(BigInt::from_bytes_be(
            if negative { Sign::Minus } else { Sign::Plus },
            mag,
        ))
    }
}

#[inline]
fn canonicalize_f64_bits(bits: u64) -> u64 {
    let f = f64::from_bits(bits);
    if f.is_nan() { CANONICAL_NAN_BITS } else { bits }
}

fn encode_numeric_constant_zbw(out: &mut Vec<u8>, c: &Constant) -> Result<(), EvalError> {
    match c {
        Constant::Integer(n) => {
            out.push(tag::INT64);
            write_sleb128(out, *n);
            Ok(())
        }
        Constant::BigInt(bi) => {
            out.push(tag::BIGINT);
            write_bigint_payload(out, bi);
            Ok(())
        }
        Constant::FloatBits(bits) => {
            out.push(tag::FLOAT64);
            out.extend_from_slice(&canonicalize_f64_bits(*bits).to_le_bytes());
            Ok(())
        }
        Constant::Rational(r) => {
            out.push(tag::RATIONAL);
            write_bigint_payload(out, r.numer());
            write_bigint_payload(out, r.denom());
            Ok(())
        }
        _ => Err(EvalError::custom(
            "zbw2: complex component must reference a real numeric constant",
        )),
    }
}

fn decode_numeric_constant_zbw(
    cur: &mut Cursor<'_>,
    limits: &DecodeLimits,
) -> Result<Constant, EvalError> {
    match cur.read_u8().map_err(zbw_err)? {
        tag::INT64 => Ok(Constant::Integer(cur.read_sleb128().map_err(zbw_err)?)),
        tag::BIGINT => Ok(Constant::BigInt(read_bigint_payload(cur, limits)?)),
        tag::FLOAT64 => {
            let bits = cur.read_u64_le().map_err(zbw_err)?;
            let f = f64::from_bits(bits);
            if f.is_nan() && bits != CANONICAL_NAN_BITS {
                return Err(zbw_err(DecodeError::InvalidValue("non-canonical NaN bits")));
            }
            Ok(Constant::FloatBits(bits))
        }
        tag::RATIONAL => {
            let n = read_bigint_payload(cur, limits)?;
            let d = read_bigint_payload(cur, limits)?;
            if d <= BigInt::from(0) {
                return Err(EvalError::custom("zbw2: rational denominator must be > 0"));
            }
            Ok(Constant::Rational(Ratio::new(n, d)))
        }
        _ => Err(EvalError::custom(
            "zbw2: complex component must be real numeric",
        )),
    }
}

pub(super) fn constants_numeric_eq(a: &Constant, b: &Constant) -> bool {
    match (a, b) {
        (Constant::Integer(x), Constant::Integer(y)) => x == y,
        (Constant::BigInt(x), Constant::BigInt(y)) => x == y,
        (Constant::FloatBits(x), Constant::FloatBits(y)) => x == y,
        (Constant::Rational(x), Constant::Rational(y)) => x == y,
        _ => false,
    }
}

/// Stream-encode a `Constant` directly into `ZBW-Value` wire bytes without
/// allocating an intermediate `ZbwValue` AST.
pub(super) fn encode_constant_zbw<'a>(
    out: &mut Vec<u8>,
    c: &'a Constant,
    all_constants: &[Constant],
    interner: &mut StringInterner<'a>,
) -> Result<(), EvalError> {
    match c {
        Constant::Nil => out.push(tag::NIL),
        Constant::Boolean(false) => out.push(tag::FALSE),
        Constant::Boolean(true) => out.push(tag::TRUE),
        Constant::Integer(n) => {
            out.push(tag::INT64);
            write_sleb128(out, *n);
        }
        Constant::BigInt(bi) => {
            out.push(tag::BIGINT);
            write_bigint_payload(out, bi);
        }
        Constant::FloatBits(bits) => {
            out.push(tag::FLOAT64);
            out.extend_from_slice(&canonicalize_f64_bits(*bits).to_le_bytes());
        }
        Constant::String(s) => {
            out.push(tag::STRING_REF);
            write_uleb128(out, interner.intern(s));
        }
        Constant::Symbol(s) => {
            out.push(tag::SYMBOL);
            out.push(0x00); // pool ref, no namespace
            write_uleb128(out, interner.intern(s));
        }
        Constant::Keyword(s) => {
            out.push(tag::KEYWORD);
            out.push(0x00); // pool ref, no namespace
            write_uleb128(out, interner.intern(s));
        }
        Constant::Char(ch) => {
            out.push(tag::CHAR);
            write_uleb128(out, u64::from(*ch as u32));
        }
        Constant::List(items) => {
            out.push(tag::LIST);
            out.push(mode::DAG_CONST_REF);
            write_uleb128(out, items.len() as u64);
            for &i in items {
                write_uleb128(out, i as u64);
            }
        }
        Constant::Vector(items) => {
            out.push(tag::VECTOR);
            out.push(mode::DAG_CONST_REF);
            write_uleb128(out, items.len() as u64);
            for &i in items {
                write_uleb128(out, i as u64);
            }
        }
        Constant::Set(items) => {
            let mut encoded: Vec<Vec<u8>> = Vec::with_capacity(items.len());
            for &i in items {
                let mut b = Vec::new();
                write_uleb128(&mut b, i as u64);
                encoded.push(b);
            }
            encoded.sort();
            encoded.dedup();
            out.push(tag::SET);
            out.push(mode::DAG_CONST_REF);
            write_uleb128(out, encoded.len() as u64);
            for b in encoded {
                out.extend_from_slice(&b);
            }
        }
        Constant::Map(pairs) => {
            let mut encoded: Vec<(Vec<u8>, usize)> = Vec::with_capacity(pairs.len());
            for &(k, v) in pairs {
                let mut kb = Vec::new();
                write_uleb128(&mut kb, k as u64);
                encoded.push((kb, v));
            }
            encoded.sort_by(|a, b| a.0.cmp(&b.0));
            for win in encoded.windows(2) {
                if win[0].0 == win[1].0 {
                    return Err(EvalError::custom("zbw2: duplicate map key in CONST_POOL"));
                }
            }
            out.push(tag::MAP);
            out.push(mode::DAG_CONST_REF);
            write_uleb128(out, encoded.len() as u64);
            for (kb, v) in encoded {
                out.extend_from_slice(&kb);
                write_uleb128(out, v as u64);
            }
        }
        Constant::Dotted(items) => {
            let len = items.len();
            if len == 0 {
                return Err(EvalError::custom(
                    "zbw2: dotted constant must have at least 1 element",
                ));
            }
            out.push(tag::DOTTED_LIST);
            out.push(mode::DAG_CONST_REF);
            write_uleb128(out, (len - 1) as u64);
            for &i in items {
                write_uleb128(out, i as u64);
            }
        }
        Constant::Rational(r) => {
            out.push(tag::RATIONAL);
            write_bigint_payload(out, r.numer());
            write_bigint_payload(out, r.denom());
        }
        Constant::Complex(re_idx, im_idx) => {
            let re_c = all_constants.get(*re_idx).ok_or_else(|| {
                EvalError::custom(format!("zbw2: complex re index {re_idx} out of bounds"))
            })?;
            let im_c = all_constants.get(*im_idx).ok_or_else(|| {
                EvalError::custom(format!("zbw2: complex im index {im_idx} out of bounds"))
            })?;
            out.push(tag::COMPLEX);
            encode_numeric_constant_zbw(out, re_c)?;
            encode_numeric_constant_zbw(out, im_c)?;
        }
    }
    Ok(())
}

#[inline]
fn read_dag_ref_usize(cur: &mut Cursor<'_>, self_idx: u64) -> Result<usize, EvalError> {
    let idx = cur.read_uleb128().map_err(zbw_err)?;
    if idx >= self_idx {
        return Err(zbw_err(DecodeError::InvalidDagReference {
            ref_idx: idx,
            self_idx,
        }));
    }
    usize::try_from(idx).map_err(|_| EvalError::custom("zbw2: constant ref index overflow"))
}

fn read_dag_seq(
    cur: &mut Cursor<'_>,
    limits: &DecodeLimits,
    self_idx: u64,
    what: &'static str,
) -> Result<Vector<usize>, EvalError> {
    let m = cur.read_u8().map_err(zbw_err)?;
    let count = cur.read_usize().map_err(zbw_err)?;
    if m != mode::DAG_CONST_REF {
        return Err(EvalError::custom(format!(
            "zbw2: CONST_POOL {what} must use DAG ref mode"
        )));
    }
    cur.checked_count(count, limits.max_constants, 1, what)
        .map_err(zbw_err)?;
    let mut out = Vector::new();
    for _ in 0..count {
        out.push_back(read_dag_ref_usize(cur, self_idx)?);
    }
    Ok(out)
}

fn read_inline_utf8<'a>(cur: &mut Cursor<'a>, limits: &DecodeLimits) -> Result<&'a str, EvalError> {
    let len = cur.read_usize().map_err(zbw_err)?;
    cur.checked_count(len, limits.max_bytes, 1, "inline string")
        .map_err(zbw_err)?;
    let bytes = cur.read_exact(len, "inline string").map_err(zbw_err)?;
    std::str::from_utf8(bytes).map_err(|_| zbw_err(DecodeError::InvalidUtf8))
}

#[inline]
fn read_sym_or_kw_string(
    cur: &mut Cursor<'_>,
    pool: &StringPoolView<'_>,
    limits: &DecodeLimits,
) -> Result<String, EvalError> {
    let flags = cur.read_u8().map_err(zbw_err)?;
    if flags == 0x00 {
        // Fast path: pool ref, no namespace (99.9% of symbols/keywords)
        let idx = cur.read_uleb128().map_err(zbw_err)?;
        return Ok(pool_str(pool, idx)?.to_owned());
    }
    if (flags & !0x03) != 0 {
        return Err(zbw_err(DecodeError::NonZeroPadding {
            what: "symbol/keyword flags",
        }));
    }
    let is_inline = (flags & 0x01) != 0;
    let has_ns = (flags & 0x02) != 0;
    let ns = if has_ns {
        Some(if is_inline {
            read_inline_utf8(cur, limits)?
        } else {
            let idx = cur.read_uleb128().map_err(zbw_err)?;
            pool_str(pool, idx)?
        })
    } else {
        None
    };
    let name = if is_inline {
        read_inline_utf8(cur, limits)?
    } else {
        let idx = cur.read_uleb128().map_err(zbw_err)?;
        pool_str(pool, idx)?
    };
    match ns {
        Some(ns_s) => Ok(format!("{ns_s}/{name}")),
        None => Ok(name.to_owned()),
    }
}

/// Stream-decode a single `CONST_POOL` entry directly into `Constant` without
/// allocating an intermediate `ZbwValue` AST.
pub(super) fn decode_constant_zbw(
    cur: &mut Cursor<'_>,
    pool: &StringPoolView<'_>,
    limits: &DecodeLimits,
    slot_idx: usize,
    constants: &[Constant],
    deferred_complex: &mut Vec<(usize, Constant, Constant)>,
) -> Result<Constant, EvalError> {
    let self_idx = slot_idx as u64;
    let t = cur.read_u8().map_err(zbw_err)?;
    match t {
        tag::NIL => Ok(Constant::Nil),
        tag::FALSE => Ok(Constant::Boolean(false)),
        tag::TRUE => Ok(Constant::Boolean(true)),
        tag::INT64 => Ok(Constant::Integer(cur.read_sleb128().map_err(zbw_err)?)),
        tag::BIGINT => Ok(Constant::BigInt(read_bigint_payload(cur, limits)?)),
        tag::FLOAT64 => {
            let bits = cur.read_u64_le().map_err(zbw_err)?;
            let f = f64::from_bits(bits);
            if f.is_nan() && bits != CANONICAL_NAN_BITS {
                return Err(zbw_err(DecodeError::InvalidValue("non-canonical NaN bits")));
            }
            Ok(Constant::FloatBits(bits))
        }
        tag::RATIONAL => {
            let n = read_bigint_payload(cur, limits)?;
            let d = read_bigint_payload(cur, limits)?;
            if d <= BigInt::from(0) {
                return Err(zbw_err(DecodeError::InvalidValue(
                    "rational denominator must be > 0",
                )));
            }
            Ok(Constant::Rational(Ratio::new(n, d)))
        }
        tag::STRING_REF => {
            let idx = cur.read_uleb128().map_err(zbw_err)?;
            Ok(Constant::String(pool_str(pool, idx)?.to_owned()))
        }
        tag::STRING_INLINE => Ok(Constant::String(read_inline_utf8(cur, limits)?.to_owned())),
        tag::SYMBOL => Ok(Constant::Symbol(read_sym_or_kw_string(cur, pool, limits)?)),
        tag::KEYWORD => Ok(Constant::Keyword(read_sym_or_kw_string(cur, pool, limits)?)),
        tag::CHAR => {
            let scalar = cur.read_uleb128().map_err(zbw_err)?;
            let cp = u32::try_from(scalar)
                .map_err(|_| zbw_err(DecodeError::InvalidValue("char scalar out of u32 range")))?;
            let ch = char::from_u32(cp)
                .ok_or_else(|| zbw_err(DecodeError::InvalidValue("invalid unicode scalar")))?;
            Ok(Constant::Char(ch))
        }
        tag::LIST => Ok(Constant::List(read_dag_seq(cur, limits, self_idx, "list")?)),
        tag::VECTOR => Ok(Constant::Vector(read_dag_seq(
            cur, limits, self_idx, "vector",
        )?)),
        tag::SET => {
            let m = cur.read_u8().map_err(zbw_err)?;
            let count = cur.read_usize().map_err(zbw_err)?;
            if m != mode::DAG_CONST_REF {
                return Err(EvalError::custom(
                    "zbw2: CONST_POOL set must use DAG ref mode",
                ));
            }
            cur.checked_count(count, limits.max_constants, 1, "set")
                .map_err(zbw_err)?;
            let mut out = Vector::new();
            let mut prev_bytes: Option<&[u8]> = None;
            for _ in 0..count {
                let start = cur.position();
                let idx = read_dag_ref_usize(cur, self_idx)?;
                let b = cur.slice(start, cur.position());
                if let Some(prev) = prev_bytes {
                    match b.cmp(prev) {
                        std::cmp::Ordering::Equal => {
                            return Err(EvalError::custom("zbw2: duplicate set member"));
                        }
                        std::cmp::Ordering::Less => {
                            return Err(EvalError::custom("zbw2: unsorted set members"));
                        }
                        std::cmp::Ordering::Greater => {}
                    }
                }
                prev_bytes = Some(b);
                out.push_back(idx);
            }
            Ok(Constant::Set(out))
        }
        tag::MAP => {
            let m = cur.read_u8().map_err(zbw_err)?;
            let count = cur.read_usize().map_err(zbw_err)?;
            if m != mode::DAG_CONST_REF {
                return Err(EvalError::custom(
                    "zbw2: CONST_POOL map must use DAG ref mode",
                ));
            }
            cur.checked_count(count, limits.max_constants, 2, "map dag")
                .map_err(zbw_err)?;
            let mut out = Vector::new();
            let mut prev_key_bytes: Option<&[u8]> = None;
            for _ in 0..count {
                let k_start = cur.position();
                let ki = read_dag_ref_usize(cur, self_idx)?;
                let k_bytes = cur.slice(k_start, cur.position());
                if let Some(prev) = prev_key_bytes {
                    match k_bytes.cmp(prev) {
                        std::cmp::Ordering::Equal => {
                            return Err(EvalError::custom("zbw2: duplicate map key"));
                        }
                        std::cmp::Ordering::Less => {
                            return Err(EvalError::custom("zbw2: unsorted map keys"));
                        }
                        std::cmp::Ordering::Greater => {}
                    }
                }
                prev_key_bytes = Some(k_bytes);
                let vi = read_dag_ref_usize(cur, self_idx)?;
                out.push_back((ki, vi));
            }
            Ok(Constant::Map(out))
        }
        tag::DOTTED_LIST => {
            let m = cur.read_u8().map_err(zbw_err)?;
            let head_count = cur.read_usize().map_err(zbw_err)?;
            if m != mode::DAG_CONST_REF {
                return Err(EvalError::custom(
                    "zbw2: CONST_POOL dotted list must use DAG ref mode",
                ));
            }
            cur.checked_count(head_count, limits.max_constants, 1, "dotted list dag")
                .map_err(zbw_err)?;
            let mut out = Vector::new();
            for _ in 0..head_count {
                out.push_back(read_dag_ref_usize(cur, self_idx)?);
            }
            out.push_back(read_dag_ref_usize(cur, self_idx)?);
            Ok(Constant::Dotted(out))
        }
        tag::COMPLEX => {
            let re_c = decode_numeric_constant_zbw(cur, limits)?;
            let im_c = decode_numeric_constant_zbw(cur, limits)?;
            let existing_re = constants
                .iter()
                .position(|c| constants_numeric_eq(c, &re_c));
            let existing_im = constants
                .iter()
                .position(|c| constants_numeric_eq(c, &im_c));
            if let (Some(ri), Some(ii)) = (existing_re, existing_im) {
                Ok(Constant::Complex(ri, ii))
            } else {
                deferred_complex.push((slot_idx, re_c, im_c));
                Ok(Constant::Nil)
            }
        }
        tag::FOREIGN_HANDLE | tag::SHM_VIEW => {
            Err(zbw_err(DecodeError::ForbiddenHandleInContainer { tag: t }))
        }
        other => Err(EvalError::custom(format!(
            "zbw2: unsupported constant value tag 0x{other:02x}"
        ))),
    }
}

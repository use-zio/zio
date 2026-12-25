//! ZBW2 string interning, capture descriptors, binding sources, and `Constant` <-> `ZbwValue` codecs.

use std::collections::HashMap;
use std::sync::Arc;

use im::Vector;
use num_bigint::{BigInt, Sign};
use num_rational::Ratio;
use zio_zbw::DecodeError;
use zio_zbw::container::{StringPoolView, encode_string_pool};
use zio_zbw::value::{
    BigIntPayload, CANONICAL_NAN_BITS, DottedPayload, MapPayload, SeqPayload, SymAtom, ZbwValue,
};
use zio_zbw::varint::{Cursor, write_uleb128};

use crate::doc::DocFormat;
use crate::error::EvalError;
use crate::value::Value;
use crate::vm::{BindingSource, Constant};

pub(super) fn zbw_err(err: DecodeError) -> EvalError {
    EvalError::custom(format!("zbw2: {err}"))
}

// ─── String interner ────────────────────────────────────────────────────

pub(super) struct StringInterner {
    list: Vec<String>,
    index: HashMap<String, u64>,
}

impl StringInterner {
    pub(super) fn new() -> Self {
        Self {
            list: Vec::new(),
            index: HashMap::new(),
        }
    }

    pub(super) fn intern(&mut self, s: &str) -> u64 {
        if let Some(&idx) = self.index.get(s) {
            return idx;
        }
        let idx = self.list.len() as u64;
        let owned = s.to_owned();
        self.index.insert(owned.clone(), idx);
        self.list.push(owned);
        idx
    }

    pub(super) fn intern_opt(&mut self, s: Option<&str>) -> u64 {
        match s {
            Some(text) => self.intern(text) + 1,
            None => 0,
        }
    }

    pub(super) fn encode_section(&self) -> Result<Vec<u8>, EvalError> {
        let refs: Vec<&str> = self.list.iter().map(String::as_str).collect();
        encode_string_pool(&refs, None).map_err(zbw_err)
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

pub(super) fn encode_binding_source(
    out: &mut Vec<u8>,
    src: &BindingSource,
    interner: &mut StringInterner,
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

fn bigint_to_payload(n: &BigInt) -> BigIntPayload {
    let (sign, mag) = n.to_bytes_be();
    if sign == Sign::NoSign {
        BigIntPayload {
            negative: false,
            magnitude_be: Vec::new(),
        }
    } else {
        BigIntPayload {
            negative: sign == Sign::Minus,
            magnitude_be: mag,
        }
    }
}

pub(super) fn payload_to_bigint(p: &BigIntPayload) -> BigInt {
    if p.magnitude_be.is_empty() {
        BigInt::from(0)
    } else {
        let sign = if p.negative { Sign::Minus } else { Sign::Plus };
        BigInt::from_bytes_be(sign, &p.magnitude_be)
    }
}

fn canonicalize_f64_bits(bits: u64) -> f64 {
    let f = f64::from_bits(bits);
    if f.is_nan() {
        f64::from_bits(CANONICAL_NAN_BITS)
    } else {
        f
    }
}

fn numeric_constant_to_zbw(c: &Constant) -> Result<ZbwValue, EvalError> {
    match c {
        Constant::Integer(n) => Ok(ZbwValue::Int64(*n)),
        Constant::BigInt(bi) => Ok(ZbwValue::BigInt(bigint_to_payload(bi))),
        Constant::FloatBits(bits) => Ok(ZbwValue::Float64(canonicalize_f64_bits(*bits))),
        Constant::Rational(r) => Ok(ZbwValue::Rational {
            num: bigint_to_payload(r.numer()),
            den: bigint_to_payload(r.denom()),
        }),
        _ => Err(EvalError::custom(
            "zbw2: complex component must reference a real numeric constant",
        )),
    }
}

pub(super) fn numeric_zbw_to_constant(v: &ZbwValue) -> Result<Constant, EvalError> {
    match v {
        ZbwValue::Int64(n) => Ok(Constant::Integer(*n)),
        ZbwValue::BigInt(bi) => Ok(Constant::BigInt(payload_to_bigint(bi))),
        ZbwValue::Float64(f) => Ok(Constant::FloatBits(f.to_bits())),
        ZbwValue::Rational { num, den } => {
            let n = payload_to_bigint(num);
            let d = payload_to_bigint(den);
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

pub(super) fn constant_to_zbw(
    c: &Constant,
    all_constants: &[Constant],
    interner: &mut StringInterner,
) -> Result<ZbwValue, EvalError> {
    Ok(match c {
        Constant::Nil => ZbwValue::Nil,
        Constant::Boolean(b) => ZbwValue::Bool(*b),
        Constant::Integer(n) => ZbwValue::Int64(*n),
        Constant::BigInt(bi) => ZbwValue::BigInt(bigint_to_payload(bi)),
        Constant::FloatBits(bits) => ZbwValue::Float64(canonicalize_f64_bits(*bits)),
        Constant::String(s) => ZbwValue::StringRef(interner.intern(s)),
        Constant::Symbol(s) => ZbwValue::Symbol {
            ns: None,
            name: SymAtom::PoolRef(interner.intern(s)),
        },
        Constant::Keyword(s) => ZbwValue::Keyword {
            ns: None,
            name: SymAtom::PoolRef(interner.intern(s)),
        },
        Constant::Char(ch) => ZbwValue::Char(*ch),
        Constant::List(items) => ZbwValue::List(SeqPayload::DagRefs(
            items.iter().map(|&i| i as u64).collect(),
        )),
        Constant::Vector(items) => ZbwValue::Vector(SeqPayload::DagRefs(
            items.iter().map(|&i| i as u64).collect(),
        )),
        Constant::Set(items) => ZbwValue::Set(SeqPayload::DagRefs(
            items.iter().map(|&i| i as u64).collect(),
        )),
        Constant::Map(pairs) => ZbwValue::Map(MapPayload::DagRefs(
            pairs.iter().map(|&(k, v)| (k as u64, v as u64)).collect(),
        )),
        Constant::Dotted(items) => {
            let collected: Vec<usize> = items.iter().copied().collect();
            let Some((&tail, head)) = collected.split_last() else {
                return Err(EvalError::custom(
                    "zbw2: dotted constant must have at least 1 element",
                ));
            };
            ZbwValue::DottedList(DottedPayload::DagRefs {
                head: head.iter().map(|&i| i as u64).collect(),
                tail: tail as u64,
            })
        }
        Constant::Rational(r) => ZbwValue::Rational {
            num: bigint_to_payload(r.numer()),
            den: bigint_to_payload(r.denom()),
        },
        Constant::Complex(re_idx, im_idx) => {
            let re_c = all_constants.get(*re_idx).ok_or_else(|| {
                EvalError::custom(format!("zbw2: complex re index {re_idx} out of bounds"))
            })?;
            let im_c = all_constants.get(*im_idx).ok_or_else(|| {
                EvalError::custom(format!("zbw2: complex im index {im_idx} out of bounds"))
            })?;
            ZbwValue::Complex {
                re: Box::new(numeric_constant_to_zbw(re_c)?),
                im: Box::new(numeric_constant_to_zbw(im_c)?),
            }
        }
    })
}

fn sym_atom_to_string(atom: &SymAtom, pool: &StringPoolView<'_>) -> Result<String, EvalError> {
    match atom {
        SymAtom::PoolRef(idx) => Ok(pool_str(pool, *idx)?.to_owned()),
        SymAtom::Inline(s) => Ok(s.clone()),
    }
}

pub(super) fn combine_ns_name(
    ns: &Option<SymAtom>,
    name: &SymAtom,
    pool: &StringPoolView<'_>,
) -> Result<String, EvalError> {
    let n = sym_atom_to_string(name, pool)?;
    match ns {
        Some(ns_atom) => Ok(format!("{}/{}", sym_atom_to_string(ns_atom, pool)?, n)),
        None => Ok(n),
    }
}

pub(super) fn dag_refs_to_vec(
    payload: &SeqPayload,
    what: &str,
) -> Result<Vector<usize>, EvalError> {
    let SeqPayload::DagRefs(refs) = payload else {
        return Err(EvalError::custom(format!(
            "zbw2: CONST_POOL {what} must use DAG ref mode"
        )));
    };
    let mut out = Vector::new();
    for &r in refs {
        out.push_back(
            usize::try_from(r)
                .map_err(|_| EvalError::custom("zbw2: constant ref index overflow"))?,
        );
    }
    Ok(out)
}

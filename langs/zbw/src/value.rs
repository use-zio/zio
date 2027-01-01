//! `ZBW-Value` tagged value bus (dual-mode DAG / inline + ForeignHandle / ShmView).

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::str;

use crate::varint::{Cursor, write_sleb128, write_uleb128};
use crate::{DecodeError, DecodeLimits};

/// Canonical IEEE-754 quiet NaN bit pattern enforced by ZBW2.
pub const CANONICAL_NAN_BITS: u64 = 0x7FF8_0000_0000_0000;

/// Maximum UTF-8 byte length for `ForeignHandle::type_hint`.
pub const MAX_TYPE_HINT_LEN: usize = 256;

/// `ZBW-Value` tag bytes (`0x00..=0x16`).
pub mod tag {
    pub const NIL: u8 = 0x00;
    pub const FALSE: u8 = 0x01;
    pub const TRUE: u8 = 0x02;
    pub const INT64: u8 = 0x03;
    pub const BIGINT: u8 = 0x04;
    pub const RATIONAL: u8 = 0x05;
    pub const FLOAT64: u8 = 0x06;
    pub const COMPLEX: u8 = 0x07;
    pub const CHAR: u8 = 0x08;
    pub const STRING_REF: u8 = 0x09;
    pub const STRING_INLINE: u8 = 0x0A;
    pub const SYMBOL: u8 = 0x0B;
    pub const KEYWORD: u8 = 0x0C;
    pub const BYTES: u8 = 0x0D;
    pub const LIST: u8 = 0x0E;
    pub const VECTOR: u8 = 0x0F;
    pub const MAP: u8 = 0x10;
    pub const SET: u8 = 0x11;
    pub const DOTTED_LIST: u8 = 0x12;
    pub const PROTO_REF: u8 = 0x13;
    pub const HEAP_REF: u8 = 0x14;
    pub const FOREIGN_HANDLE: u8 = 0x15;
    pub const SHM_VIEW: u8 = 0x16;
}

/// Collection encoding mode byte.
pub mod mode {
    pub const INLINE: u8 = 0x00;
    pub const DAG_CONST_REF: u8 = 0x01;
}

/// Decoding context controlling which context-restricted tags are legal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueContext {
    /// Inside a `.zioc` / `.ziob` / `.zioi` container (forbids `ForeignHandle`/`ShmView`, allows `StringRef`/`ProtoRef`).
    ContainerModule,
    /// Inside a `.zioge` heap-graph image snapshot (forbids `ForeignHandle`/`ShmView`, allows `StringRef`/`HeapRef`).
    ContainerImage,
    /// Inside a `:process` `ZBW-Frame` RPC payload (forbids `StringRef`/`ProtoRef`/`HeapRef`, allows `ForeignHandle`/`ShmView`).
    Frame,
}

impl ValueContext {
    #[inline]
    pub const fn is_container(self) -> bool {
        matches!(self, Self::ContainerModule | Self::ContainerImage)
    }
}

/// Sign + canonical big-endian unsigned magnitude (no leading `0x00` bytes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BigIntPayload {
    pub negative: bool,
    pub magnitude_be: Vec<u8>,
}

/// Session-scoped opaque foreign object handle (`0x15`, frame-only).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForeignHandle {
    pub session_id: u32,
    pub slot_id: u32,
    pub generation: u32,
    pub handle_flags: u16,
    pub type_hint: String,
}

/// Zero-copy shared-memory descriptor (`0x16`, frame-only, 64B aligned).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShmView {
    pub format_kind: u8,
    pub ownership: u8,
    pub shm_flags: u16,
    pub shm_id: u64,
    pub byte_offset: u64,
    pub byte_len: u64,
    pub meta_bytes: Vec<u8>,
}

/// String representation for Symbol/Keyword fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SymAtom {
    PoolRef(u64),
    Inline(String),
}

/// Collection elements: either inline values or DAG constant-pool indices.
#[derive(Debug, Clone, PartialEq)]
pub enum SeqPayload {
    Inline(Vec<ZbwValue>),
    DagRefs(Vec<u64>),
}

/// Map entries: either inline key-value pairs or DAG constant-pool index pairs.
#[derive(Debug, Clone, PartialEq)]
pub enum MapPayload {
    Inline(Vec<(ZbwValue, ZbwValue)>),
    DagRefs(Vec<(u64, u64)>),
}

/// Dotted list payload: either inline or DAG constant-pool indices.
#[derive(Debug, Clone, PartialEq)]
pub enum DottedPayload {
    Inline {
        head: Vec<ZbwValue>,
        tail: Box<ZbwValue>,
    },
    DagRefs {
        head: Vec<u64>,
        tail: u64,
    },
}

/// Decoded `ZBW-Value`.
#[derive(Debug, Clone, PartialEq)]
pub enum ZbwValue {
    Nil,
    Bool(bool),
    Int64(i64),
    BigInt(BigIntPayload),
    Rational {
        num: BigIntPayload,
        den: BigIntPayload,
    },
    Float64(f64),
    Complex {
        re: Box<ZbwValue>,
        im: Box<ZbwValue>,
    },
    Char(char),
    StringRef(u64),
    StringInline(String),
    Symbol {
        ns: Option<SymAtom>,
        name: SymAtom,
    },
    Keyword {
        ns: Option<SymAtom>,
        name: SymAtom,
    },
    Bytes(Vec<u8>),
    List(SeqPayload),
    Vector(SeqPayload),
    Map(MapPayload),
    Set(SeqPayload),
    DottedList(DottedPayload),
    ProtoRef(u64),
    HeapRef(u64),
    ForeignHandle(ForeignHandle),
    ShmView(ShmView),
}

impl ZbwValue {
    #[inline]
    pub const fn is_numeric(&self) -> bool {
        matches!(
            self,
            Self::Int64(_) | Self::BigInt(_) | Self::Rational { .. } | Self::Float64(_)
        )
    }
}

/// Decode a single `ZBW-Value` from `cur`.
///
/// When decoding entries of a DAG `CONST_POOL`, pass `dag_self_idx = Some(i)` so
/// any `mode == 0x01` constant reference is checked to satisfy `ref_idx < i`.
pub fn decode_value(
    cur: &mut Cursor<'_>,
    ctx: ValueContext,
    limits: &DecodeLimits,
    dag_self_idx: Option<u64>,
) -> Result<ZbwValue, DecodeError> {
    decode_value_depth(cur, ctx, limits, dag_self_idx, 0)
}

fn decode_value_depth(
    cur: &mut Cursor<'_>,
    ctx: ValueContext,
    limits: &DecodeLimits,
    dag_self_idx: Option<u64>,
    depth: usize,
) -> Result<ZbwValue, DecodeError> {
    if depth > limits.max_depth {
        return Err(DecodeError::DepthExceeded {
            limit: limits.max_depth,
        });
    }
    let t = cur.read_u8()?;
    match t {
        tag::NIL => Ok(ZbwValue::Nil),
        tag::FALSE => Ok(ZbwValue::Bool(false)),
        tag::TRUE => Ok(ZbwValue::Bool(true)),
        tag::INT64 => Ok(ZbwValue::Int64(cur.read_sleb128()?)),
        tag::BIGINT => Ok(ZbwValue::BigInt(decode_bigint(cur, limits)?)),
        tag::RATIONAL => {
            let num = decode_bigint(cur, limits)?;
            let den = decode_bigint(cur, limits)?;
            if den.negative || den.magnitude_be.is_empty() {
                return Err(DecodeError::InvalidValue(
                    "rational denominator must be > 0",
                ));
            }
            Ok(ZbwValue::Rational { num, den })
        }
        tag::FLOAT64 => {
            let bits = cur.read_u64_le()?;
            let f = f64::from_bits(bits);
            if f.is_nan() && bits != CANONICAL_NAN_BITS {
                return Err(DecodeError::InvalidValue("non-canonical NaN bits"));
            }
            Ok(ZbwValue::Float64(f))
        }
        tag::COMPLEX => {
            let re = decode_value_depth(cur, ctx, limits, dag_self_idx, depth + 1)?;
            let im = decode_value_depth(cur, ctx, limits, dag_self_idx, depth + 1)?;
            if !re.is_numeric() || !im.is_numeric() {
                return Err(DecodeError::InvalidValue(
                    "complex components must be real numeric values",
                ));
            }
            Ok(ZbwValue::Complex {
                re: Box::new(re),
                im: Box::new(im),
            })
        }
        tag::CHAR => {
            let scalar = cur.read_uleb128()?;
            let cp = u32::try_from(scalar)
                .map_err(|_| DecodeError::InvalidValue("char scalar out of u32 range"))?;
            let ch =
                char::from_u32(cp).ok_or(DecodeError::InvalidValue("invalid unicode scalar"))?;
            Ok(ZbwValue::Char(ch))
        }
        tag::STRING_REF => {
            if !ctx.is_container() {
                return Err(DecodeError::InvalidContextForTag { tag: t });
            }
            Ok(ZbwValue::StringRef(cur.read_uleb128()?))
        }
        tag::STRING_INLINE => Ok(ZbwValue::StringInline(decode_inline_utf8(cur, limits)?)),
        tag::SYMBOL => {
            let (ns, name) = decode_sym_or_kw(cur, ctx, limits)?;
            Ok(ZbwValue::Symbol { ns, name })
        }
        tag::KEYWORD => {
            let (ns, name) = decode_sym_or_kw(cur, ctx, limits)?;
            Ok(ZbwValue::Keyword { ns, name })
        }
        tag::BYTES => {
            let len = cur.read_usize()?;
            cur.checked_count(len, limits.max_bytes, 1, "bytes")?;
            let raw = cur.read_exact(len, "bytes")?;
            Ok(ZbwValue::Bytes(raw.to_vec()))
        }
        tag::LIST => Ok(ZbwValue::List(decode_seq(
            cur,
            ctx,
            limits,
            dag_self_idx,
            depth + 1,
            "list",
        )?)),
        tag::VECTOR => Ok(ZbwValue::Vector(decode_seq(
            cur,
            ctx,
            limits,
            dag_self_idx,
            depth + 1,
            "vector",
        )?)),
        tag::SET => Ok(ZbwValue::Set(decode_set_seq(
            cur,
            ctx,
            limits,
            dag_self_idx,
            depth + 1,
        )?)),
        tag::MAP => {
            let m = cur.read_u8()?;
            let count = cur.read_usize()?;
            match m {
                mode::INLINE => {
                    cur.checked_count(count, limits.max_constants, 2, "map")?;
                    let mut pairs = Vec::with_capacity(count);
                    let mut prev_key_bytes: Option<&[u8]> = None;
                    for _ in 0..count {
                        let k_start = cur.position();
                        let k = decode_value_depth(cur, ctx, limits, dag_self_idx, depth + 1)?;
                        let k_bytes = cur.slice(k_start, cur.position());
                        if let Some(prev) = prev_key_bytes {
                            match k_bytes.cmp(prev) {
                                core::cmp::Ordering::Equal => {
                                    return Err(DecodeError::InvalidValue("duplicate map key"));
                                }
                                core::cmp::Ordering::Less => {
                                    return Err(DecodeError::InvalidValue("unsorted map keys"));
                                }
                                core::cmp::Ordering::Greater => {}
                            }
                        }
                        prev_key_bytes = Some(k_bytes);
                        let v = decode_value_depth(cur, ctx, limits, dag_self_idx, depth + 1)?;
                        pairs.push((k, v));
                    }
                    Ok(ZbwValue::Map(MapPayload::Inline(pairs)))
                }
                mode::DAG_CONST_REF => {
                    if !ctx.is_container() {
                        return Err(DecodeError::InvalidContextForTag { tag: t });
                    }
                    cur.checked_count(count, limits.max_constants, 2, "map dag")?;
                    let mut pairs = Vec::with_capacity(count);
                    let mut prev_key_bytes: Option<&[u8]> = None;
                    for _ in 0..count {
                        let k_start = cur.position();
                        let k = read_dag_ref(cur, dag_self_idx)?;
                        let k_bytes = cur.slice(k_start, cur.position());
                        if let Some(prev) = prev_key_bytes {
                            match k_bytes.cmp(prev) {
                                core::cmp::Ordering::Equal => {
                                    return Err(DecodeError::InvalidValue("duplicate map key"));
                                }
                                core::cmp::Ordering::Less => {
                                    return Err(DecodeError::InvalidValue("unsorted map keys"));
                                }
                                core::cmp::Ordering::Greater => {}
                            }
                        }
                        prev_key_bytes = Some(k_bytes);
                        let v = read_dag_ref(cur, dag_self_idx)?;
                        pairs.push((k, v));
                    }
                    Ok(ZbwValue::Map(MapPayload::DagRefs(pairs)))
                }
                _ => Err(DecodeError::InvalidValue("unknown collection mode")),
            }
        }
        tag::DOTTED_LIST => {
            let m = cur.read_u8()?;
            let head_count = cur.read_usize()?;
            if head_count == 0 {
                return Err(DecodeError::InvalidValue(
                    "dotted list must have at least 1 head element",
                ));
            }
            match m {
                mode::INLINE => {
                    cur.checked_count(head_count, limits.max_constants, 1, "dotted list")?;
                    let mut head = Vec::with_capacity(head_count);
                    for _ in 0..head_count {
                        head.push(decode_value_depth(
                            cur,
                            ctx,
                            limits,
                            dag_self_idx,
                            depth + 1,
                        )?);
                    }
                    let tail = decode_value_depth(cur, ctx, limits, dag_self_idx, depth + 1)?;
                    Ok(ZbwValue::DottedList(DottedPayload::Inline {
                        head,
                        tail: Box::new(tail),
                    }))
                }
                mode::DAG_CONST_REF => {
                    if !ctx.is_container() {
                        return Err(DecodeError::InvalidContextForTag { tag: t });
                    }
                    cur.checked_count(head_count, limits.max_constants, 1, "dotted list dag")?;
                    let mut head = Vec::with_capacity(head_count);
                    for _ in 0..head_count {
                        head.push(read_dag_ref(cur, dag_self_idx)?);
                    }
                    let tail = read_dag_ref(cur, dag_self_idx)?;
                    Ok(ZbwValue::DottedList(DottedPayload::DagRefs { head, tail }))
                }
                _ => Err(DecodeError::InvalidValue("unknown dotted-list mode")),
            }
        }
        tag::PROTO_REF => {
            if ctx != ValueContext::ContainerModule {
                return Err(DecodeError::InvalidContextForTag { tag: t });
            }
            Ok(ZbwValue::ProtoRef(cur.read_uleb128()?))
        }
        tag::HEAP_REF => {
            if ctx != ValueContext::ContainerImage {
                return Err(DecodeError::InvalidContextForTag { tag: t });
            }
            Ok(ZbwValue::HeapRef(cur.read_uleb128()?))
        }
        tag::FOREIGN_HANDLE => {
            if ctx.is_container() {
                return Err(DecodeError::ForbiddenHandleInContainer { tag: t });
            }
            let session_id = cur.read_u32_le()?;
            let slot_id = cur.read_u32_le()?;
            let generation = cur.read_u32_le()?;
            let handle_flags = cur.read_u16_le()?;
            let type_hint_len = usize::from(cur.read_u16_le()?);
            if type_hint_len > MAX_TYPE_HINT_LEN {
                return Err(DecodeError::LimitExceeded {
                    what: "type_hint",
                    got: type_hint_len,
                    limit: MAX_TYPE_HINT_LEN,
                });
            }
            let hint_bytes = cur.read_exact(type_hint_len, "type_hint")?;
            let hint = str::from_utf8(hint_bytes).map_err(|_| DecodeError::InvalidUtf8)?;
            Ok(ZbwValue::ForeignHandle(ForeignHandle {
                session_id,
                slot_id,
                generation,
                handle_flags,
                type_hint: String::from(hint),
            }))
        }
        tag::SHM_VIEW => {
            if ctx.is_container() {
                return Err(DecodeError::ForbiddenHandleInContainer { tag: t });
            }
            let format_kind = cur.read_u8()?;
            let ownership = cur.read_u8()?;
            let shm_flags = cur.read_u16_le()?;
            let meta_len = cur.read_u32_le()? as usize;
            let shm_id = cur.read_u64_le()?;
            let byte_offset = cur.read_u64_le()?;
            let byte_len = cur.read_u64_le()?;
            if !matches!(format_kind, 0x01..=0x04) {
                return Err(DecodeError::InvalidValue("unknown ShmView format_kind"));
            }
            if !matches!(ownership, 0x01..=0x03) {
                return Err(DecodeError::InvalidValue("unknown ShmView ownership"));
            }
            if (shm_flags & !0x0007) != 0 {
                return Err(DecodeError::NonZeroPadding { what: "shm_flags" });
            }
            if byte_offset % 64 != 0 {
                return Err(DecodeError::UnalignedShmView { byte_offset });
            }
            cur.checked_count(meta_len, limits.max_bytes, 1, "shm meta")?;
            let meta_bytes = cur.read_exact(meta_len, "shm meta")?.to_vec();
            Ok(ZbwValue::ShmView(ShmView {
                format_kind,
                ownership,
                shm_flags,
                shm_id,
                byte_offset,
                byte_len,
                meta_bytes,
            }))
        }
        other => Err(DecodeError::UnknownValueTag { tag: other }),
    }
}

fn read_dag_ref(cur: &mut Cursor<'_>, dag_self_idx: Option<u64>) -> Result<u64, DecodeError> {
    let idx = cur.read_uleb128()?;
    if let Some(self_idx) = dag_self_idx
        && idx >= self_idx
    {
        return Err(DecodeError::InvalidDagReference {
            ref_idx: idx,
            self_idx,
        });
    }
    Ok(idx)
}

fn decode_seq(
    cur: &mut Cursor<'_>,
    ctx: ValueContext,
    limits: &DecodeLimits,
    dag_self_idx: Option<u64>,
    depth: usize,
    what: &'static str,
) -> Result<SeqPayload, DecodeError> {
    let m = cur.read_u8()?;
    let count = cur.read_usize()?;
    match m {
        mode::INLINE => {
            cur.checked_count(count, limits.max_constants, 1, what)?;
            let mut items = Vec::with_capacity(count);
            for _ in 0..count {
                items.push(decode_value_depth(cur, ctx, limits, dag_self_idx, depth)?);
            }
            Ok(SeqPayload::Inline(items))
        }
        mode::DAG_CONST_REF => {
            if !ctx.is_container() {
                return Err(DecodeError::InvalidContextForTag { tag: tag::LIST });
            }
            cur.checked_count(count, limits.max_constants, 1, what)?;
            let mut refs = Vec::with_capacity(count);
            for _ in 0..count {
                refs.push(read_dag_ref(cur, dag_self_idx)?);
            }
            Ok(SeqPayload::DagRefs(refs))
        }
        _ => Err(DecodeError::InvalidValue("unknown sequence mode")),
    }
}

fn decode_set_seq(
    cur: &mut Cursor<'_>,
    ctx: ValueContext,
    limits: &DecodeLimits,
    dag_self_idx: Option<u64>,
    depth: usize,
) -> Result<SeqPayload, DecodeError> {
    let m = cur.read_u8()?;
    let count = cur.read_usize()?;
    match m {
        mode::INLINE => {
            cur.checked_count(count, limits.max_constants, 1, "set")?;
            let mut items = Vec::with_capacity(count);
            let mut prev_bytes: Option<&[u8]> = None;
            for _ in 0..count {
                let start = cur.position();
                let item = decode_value_depth(cur, ctx, limits, dag_self_idx, depth)?;
                let item_bytes = cur.slice(start, cur.position());
                if let Some(prev) = prev_bytes {
                    match item_bytes.cmp(prev) {
                        core::cmp::Ordering::Equal => {
                            return Err(DecodeError::InvalidValue("duplicate set member"));
                        }
                        core::cmp::Ordering::Less => {
                            return Err(DecodeError::InvalidValue("unsorted set members"));
                        }
                        core::cmp::Ordering::Greater => {}
                    }
                }
                prev_bytes = Some(item_bytes);
                items.push(item);
            }
            Ok(SeqPayload::Inline(items))
        }
        mode::DAG_CONST_REF => {
            if !ctx.is_container() {
                return Err(DecodeError::InvalidContextForTag { tag: tag::SET });
            }
            cur.checked_count(count, limits.max_constants, 1, "set")?;
            let mut refs = Vec::with_capacity(count);
            let mut prev_bytes: Option<&[u8]> = None;
            for _ in 0..count {
                let start = cur.position();
                let r = read_dag_ref(cur, dag_self_idx)?;
                let r_bytes = cur.slice(start, cur.position());
                if let Some(prev) = prev_bytes {
                    match r_bytes.cmp(prev) {
                        core::cmp::Ordering::Equal => {
                            return Err(DecodeError::InvalidValue("duplicate set member"));
                        }
                        core::cmp::Ordering::Less => {
                            return Err(DecodeError::InvalidValue("unsorted set members"));
                        }
                        core::cmp::Ordering::Greater => {}
                    }
                }
                prev_bytes = Some(r_bytes);
                refs.push(r);
            }
            Ok(SeqPayload::DagRefs(refs))
        }
        _ => Err(DecodeError::InvalidValue("unknown sequence mode")),
    }
}

fn decode_bigint(
    cur: &mut Cursor<'_>,
    limits: &DecodeLimits,
) -> Result<BigIntPayload, DecodeError> {
    let sign = cur.read_u8()?;
    let negative = match sign {
        0x00 => false,
        0x01 => true,
        _ => return Err(DecodeError::InvalidValue("invalid bigint sign byte")),
    };
    let len = cur.read_usize()?;
    cur.checked_count(len, limits.max_bytes, 1, "bigint")?;
    let mag = cur.read_exact(len, "bigint")?;
    if mag.first() == Some(&0) {
        return Err(DecodeError::InvalidValue(
            "bigint magnitude must not have leading zero bytes",
        ));
    }
    if negative && mag.is_empty() {
        return Err(DecodeError::InvalidValue("negative zero bigint is illegal"));
    }
    Ok(BigIntPayload {
        negative,
        magnitude_be: mag.to_vec(),
    })
}

fn decode_inline_utf8(cur: &mut Cursor<'_>, limits: &DecodeLimits) -> Result<String, DecodeError> {
    let len = cur.read_usize()?;
    cur.checked_count(len, limits.max_bytes, 1, "inline string")?;
    let bytes = cur.read_exact(len, "inline string")?;
    let s = str::from_utf8(bytes).map_err(|_| DecodeError::InvalidUtf8)?;
    Ok(String::from(s))
}

fn decode_sym_or_kw(
    cur: &mut Cursor<'_>,
    ctx: ValueContext,
    limits: &DecodeLimits,
) -> Result<(Option<SymAtom>, SymAtom), DecodeError> {
    let flags = cur.read_u8()?;
    if (flags & !0x03) != 0 {
        return Err(DecodeError::NonZeroPadding {
            what: "symbol/keyword flags",
        });
    }
    let is_inline = (flags & 0x01) != 0;
    let has_ns = (flags & 0x02) != 0;
    if !is_inline && !ctx.is_container() {
        return Err(DecodeError::InvalidContextForTag { tag: tag::SYMBOL });
    }
    let read_atom = |c: &mut Cursor<'_>| -> Result<SymAtom, DecodeError> {
        if is_inline {
            Ok(SymAtom::Inline(decode_inline_utf8(c, limits)?))
        } else {
            Ok(SymAtom::PoolRef(c.read_uleb128()?))
        }
    };
    let ns = if has_ns { Some(read_atom(cur)?) } else { None };
    let name = read_atom(cur)?;
    Ok((ns, name))
}

/// Encode a `ZBW-Value` into `out`.
pub fn encode_value(out: &mut Vec<u8>, value: &ZbwValue) -> Result<(), DecodeError> {
    match value {
        ZbwValue::Nil => out.push(tag::NIL),
        ZbwValue::Bool(false) => out.push(tag::FALSE),
        ZbwValue::Bool(true) => out.push(tag::TRUE),
        ZbwValue::Int64(v) => {
            out.push(tag::INT64);
            write_sleb128(out, *v);
        }
        ZbwValue::BigInt(bi) => {
            out.push(tag::BIGINT);
            encode_bigint(out, bi)?;
        }
        ZbwValue::Rational { num, den } => {
            if den.negative || den.magnitude_be.is_empty() {
                return Err(DecodeError::InvalidValue(
                    "rational denominator must be > 0",
                ));
            }
            out.push(tag::RATIONAL);
            encode_bigint(out, num)?;
            encode_bigint(out, den)?;
        }
        ZbwValue::Float64(f) => {
            out.push(tag::FLOAT64);
            let bits = if f.is_nan() {
                CANONICAL_NAN_BITS
            } else {
                f.to_bits()
            };
            out.extend_from_slice(&bits.to_le_bytes());
        }
        ZbwValue::Complex { re, im } => {
            if !re.is_numeric() || !im.is_numeric() {
                return Err(DecodeError::InvalidValue(
                    "complex components must be real numeric values",
                ));
            }
            out.push(tag::COMPLEX);
            encode_value(out, re)?;
            encode_value(out, im)?;
        }
        ZbwValue::Char(ch) => {
            out.push(tag::CHAR);
            write_uleb128(out, u64::from(*ch as u32));
        }
        ZbwValue::StringRef(idx) => {
            out.push(tag::STRING_REF);
            write_uleb128(out, *idx);
        }
        ZbwValue::StringInline(s) => {
            out.push(tag::STRING_INLINE);
            write_uleb128(out, s.len() as u64);
            out.extend_from_slice(s.as_bytes());
        }
        ZbwValue::Symbol { ns, name } => {
            out.push(tag::SYMBOL);
            encode_sym_or_kw(out, ns.as_ref(), name)?;
        }
        ZbwValue::Keyword { ns, name } => {
            out.push(tag::KEYWORD);
            encode_sym_or_kw(out, ns.as_ref(), name)?;
        }
        ZbwValue::Bytes(raw) => {
            out.push(tag::BYTES);
            write_uleb128(out, raw.len() as u64);
            out.extend_from_slice(raw);
        }
        ZbwValue::List(seq) => {
            out.push(tag::LIST);
            encode_seq(out, seq)?;
        }
        ZbwValue::Vector(seq) => {
            out.push(tag::VECTOR);
            encode_seq(out, seq)?;
        }
        ZbwValue::Set(seq) => {
            out.push(tag::SET);
            match seq {
                SeqPayload::Inline(items) => {
                    let mut encoded: Vec<Vec<u8>> = Vec::with_capacity(items.len());
                    for item in items {
                        let mut buf = Vec::new();
                        encode_value(&mut buf, item)?;
                        encoded.push(buf);
                    }
                    encoded.sort();
                    for win in encoded.windows(2) {
                        if win[0] == win[1] {
                            return Err(DecodeError::InvalidValue("duplicate set member"));
                        }
                    }
                    out.push(mode::INLINE);
                    write_uleb128(out, encoded.len() as u64);
                    for buf in encoded {
                        out.extend_from_slice(&buf);
                    }
                }
                SeqPayload::DagRefs(refs) => {
                    let mut encoded: Vec<Vec<u8>> = Vec::with_capacity(refs.len());
                    for &r in refs {
                        let mut buf = Vec::new();
                        write_uleb128(&mut buf, r);
                        encoded.push(buf);
                    }
                    encoded.sort();
                    for win in encoded.windows(2) {
                        if win[0] == win[1] {
                            return Err(DecodeError::InvalidValue("duplicate set member"));
                        }
                    }
                    out.push(mode::DAG_CONST_REF);
                    write_uleb128(out, encoded.len() as u64);
                    for buf in encoded {
                        out.extend_from_slice(&buf);
                    }
                }
            }
        }
        ZbwValue::Map(map) => {
            out.push(tag::MAP);
            match map {
                MapPayload::Inline(pairs) => {
                    let mut encoded: Vec<(Vec<u8>, Vec<u8>)> = Vec::with_capacity(pairs.len());
                    for (k, v) in pairs {
                        let mut kb = Vec::new();
                        encode_value(&mut kb, k)?;
                        let mut vb = Vec::new();
                        encode_value(&mut vb, v)?;
                        encoded.push((kb, vb));
                    }
                    encoded.sort_by(|a, b| a.0.cmp(&b.0));
                    for win in encoded.windows(2) {
                        if win[0].0 == win[1].0 {
                            return Err(DecodeError::InvalidValue("duplicate map key"));
                        }
                    }
                    out.push(mode::INLINE);
                    write_uleb128(out, encoded.len() as u64);
                    for (kb, vb) in encoded {
                        out.extend_from_slice(&kb);
                        out.extend_from_slice(&vb);
                    }
                }
                MapPayload::DagRefs(pairs) => {
                    let mut encoded: Vec<(Vec<u8>, u64)> = Vec::with_capacity(pairs.len());
                    for &(k, v) in pairs {
                        let mut kb = Vec::new();
                        write_uleb128(&mut kb, k);
                        encoded.push((kb, v));
                    }
                    encoded.sort_by(|a, b| a.0.cmp(&b.0));
                    for win in encoded.windows(2) {
                        if win[0].0 == win[1].0 {
                            return Err(DecodeError::InvalidValue("duplicate map key"));
                        }
                    }
                    out.push(mode::DAG_CONST_REF);
                    write_uleb128(out, encoded.len() as u64);
                    for (kb, v) in encoded {
                        out.extend_from_slice(&kb);
                        write_uleb128(out, v);
                    }
                }
            }
        }
        ZbwValue::DottedList(dl) => {
            out.push(tag::DOTTED_LIST);
            match dl {
                DottedPayload::Inline { head, tail } => {
                    out.push(mode::INLINE);
                    write_uleb128(out, head.len() as u64);
                    for item in head {
                        encode_value(out, item)?;
                    }
                    encode_value(out, tail)?;
                }
                DottedPayload::DagRefs { head, tail } => {
                    out.push(mode::DAG_CONST_REF);
                    write_uleb128(out, head.len() as u64);
                    for &idx in head {
                        write_uleb128(out, idx);
                    }
                    write_uleb128(out, *tail);
                }
            }
        }
        ZbwValue::ProtoRef(idx) => {
            out.push(tag::PROTO_REF);
            write_uleb128(out, *idx);
        }
        ZbwValue::HeapRef(idx) => {
            out.push(tag::HEAP_REF);
            write_uleb128(out, *idx);
        }
        ZbwValue::ForeignHandle(h) => {
            if h.type_hint.len() > MAX_TYPE_HINT_LEN {
                return Err(DecodeError::LimitExceeded {
                    what: "type_hint",
                    got: h.type_hint.len(),
                    limit: MAX_TYPE_HINT_LEN,
                });
            }
            out.push(tag::FOREIGN_HANDLE);
            out.extend_from_slice(&h.session_id.to_le_bytes());
            out.extend_from_slice(&h.slot_id.to_le_bytes());
            out.extend_from_slice(&h.generation.to_le_bytes());
            out.extend_from_slice(&h.handle_flags.to_le_bytes());
            out.extend_from_slice(&(h.type_hint.len() as u16).to_le_bytes());
            out.extend_from_slice(h.type_hint.as_bytes());
        }
        ZbwValue::ShmView(v) => {
            if v.byte_offset % 64 != 0 {
                return Err(DecodeError::UnalignedShmView {
                    byte_offset: v.byte_offset,
                });
            }
            out.push(tag::SHM_VIEW);
            out.push(v.format_kind);
            out.push(v.ownership);
            out.extend_from_slice(&v.shm_flags.to_le_bytes());
            out.extend_from_slice(&(v.meta_bytes.len() as u32).to_le_bytes());
            out.extend_from_slice(&v.shm_id.to_le_bytes());
            out.extend_from_slice(&v.byte_offset.to_le_bytes());
            out.extend_from_slice(&v.byte_len.to_le_bytes());
            out.extend_from_slice(&v.meta_bytes);
        }
    }
    Ok(())
}

fn encode_bigint(out: &mut Vec<u8>, bi: &BigIntPayload) -> Result<(), DecodeError> {
    if bi.magnitude_be.first() == Some(&0) {
        return Err(DecodeError::InvalidValue(
            "bigint magnitude must not have leading zero bytes",
        ));
    }
    if bi.negative && bi.magnitude_be.is_empty() {
        return Err(DecodeError::InvalidValue("negative zero bigint is illegal"));
    }
    out.push(u8::from(bi.negative));
    write_uleb128(out, bi.magnitude_be.len() as u64);
    out.extend_from_slice(&bi.magnitude_be);
    Ok(())
}

fn encode_sym_or_kw(
    out: &mut Vec<u8>,
    ns: Option<&SymAtom>,
    name: &SymAtom,
) -> Result<(), DecodeError> {
    let is_inline = matches!(name, SymAtom::Inline(_));
    if let Some(ns_atom) = ns
        && matches!(ns_atom, SymAtom::Inline(_)) != is_inline
    {
        return Err(DecodeError::InvalidValue(
            "symbol/keyword ns and name must use the same storage mode",
        ));
    }
    let flags = u8::from(is_inline) | (u8::from(ns.is_some()) << 1);
    out.push(flags);
    let write_atom = |buf: &mut Vec<u8>, atom: &SymAtom| match atom {
        SymAtom::PoolRef(idx) => write_uleb128(buf, *idx),
        SymAtom::Inline(s) => {
            write_uleb128(buf, s.len() as u64);
            buf.extend_from_slice(s.as_bytes());
        }
    };
    if let Some(ns_atom) = ns {
        write_atom(out, ns_atom);
    }
    write_atom(out, name);
    Ok(())
}

fn encode_seq(out: &mut Vec<u8>, seq: &SeqPayload) -> Result<(), DecodeError> {
    match seq {
        SeqPayload::Inline(items) => {
            out.push(mode::INLINE);
            write_uleb128(out, items.len() as u64);
            for item in items {
                encode_value(out, item)?;
            }
        }
        SeqPayload::DagRefs(refs) => {
            out.push(mode::DAG_CONST_REF);
            write_uleb128(out, refs.len() as u64);
            for &r in refs {
                write_uleb128(out, r);
            }
        }
    }
    Ok(())
}

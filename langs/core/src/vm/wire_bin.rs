//! Zio Binary Wire v1 (`ZBW1`) — zero-dependency, deterministic, fail-closed
//! binary codec for compiled `WireModule` / `ModuleArtifact` payloads
//! (see `docs/design/binary-wire-v1.org`).
//!
//! Layout:
//! - 16-byte fixed header: `magic = b"ZBW1"`, `format_version: u16 LE (1)`,
//!   `flags: u16 LE`, `abi_epoch: u32 LE (1)`, `section_count: u32 LE`.
//! - `section_count` × 12-byte directory entries `(section_id: u16, reserved: u16,
//!   offset: u32, length: u32)` sorted ascending by `section_id`.
//! - Sections:
//!   - `0x0001 STRING_POOL`: deduplicated UTF-8 string table
//!   - `0x0002 CONST_POOL`: tagged binary constants
//!   - `0x0003 PROTO_TABLE`: function records (code offset + length into `BYTECODE`)
//!   - `0x0004 BYTECODE`: compact opcode + varint/string-pool-index instruction stream
//!   - `0x0005 MODULE_META`: module version, name, entry, entry_name, optional source
//!   - `0x0006 SPAN_TABLE`: optional per-function debug `(line, col)` table
//!   - `0x0007 DOC_TABLE`: optional module doc table (supports O(1) section strip)

use std::collections::HashMap;

use crate::error::EvalError;

use super::wire::{
    WireCatchEntry, WireConstant, WireDoc, WireFunction, WireInstruction, WireModule, WireValue,
};
use super::{BindingSource, ModuleArtifact};

pub(crate) const ZBW1_MAGIC: [u8; 4] = *b"ZBW1";
pub(crate) const ZBW1_FORMAT_VERSION: u16 = 1;
pub(crate) const ZBW1_ABI_EPOCH: u32 = 1;

pub(crate) const FLAG_HAS_SPANS: u16 = 1 << 0;
pub(crate) const FLAG_HAS_DOCS: u16 = 1 << 1;
pub(crate) const FLAG_DOCS_STRIPPED: u16 = 1 << 2;

const SEC_STRING_POOL: u16 = 0x0001;
const SEC_CONST_POOL: u16 = 0x0002;
const SEC_PROTO_TABLE: u16 = 0x0003;
const SEC_BYTECODE: u16 = 0x0004;
const SEC_MODULE_META: u16 = 0x0005;
const SEC_SPAN_TABLE: u16 = 0x0006;
const SEC_DOC_TABLE: u16 = 0x0007;

/// Fail-closed bounds enforced before any allocation during `ZBW1` decoding.
#[derive(Debug, Clone, Copy)]
pub struct DecodeLimits {
    pub max_bytes: usize,
    pub max_sections: usize,
    pub max_strings: usize,
    pub max_constants: usize,
    pub max_functions: usize,
    pub max_instructions: usize,
    pub max_depth: usize,
}

impl Default for DecodeLimits {
    fn default() -> Self {
        Self {
            max_bytes: 32 * 1024 * 1024,
            max_sections: 32,
            max_strings: 1_000_000,
            max_constants: 1_000_000,
            max_functions: 250_000,
            max_instructions: 4_000_000,
            max_depth: 128,
        }
    }
}

/// Fast check for the 4-byte `ZBW1` magic prefix.
#[inline]
pub fn is_zbw1(bytes: &[u8]) -> bool {
    bytes.len() >= 4 && bytes[..4] == ZBW1_MAGIC
}

// ─── Low-level deterministic LEB128 / ZigZag / LE primitives ─────────────

#[inline]
fn write_u16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_le_bytes());
}

#[inline]
fn write_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

#[inline]
fn write_u64(out: &mut Vec<u8>, v: u64) {
    out.extend_from_slice(&v.to_le_bytes());
}

#[inline]
fn write_uleb(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let mut byte = (v & 0x7F) as u8;
        v >>= 7;
        if v != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if v == 0 {
            break;
        }
    }
}

#[inline]
fn write_sleb_zigzag(out: &mut Vec<u8>, v: i64) {
    let zz = ((v << 1) ^ (v >> 63)) as u64;
    write_uleb(out, zz);
}

#[inline]
fn write_usize(out: &mut Vec<u8>, v: usize) {
    write_uleb(out, v as u64);
}

#[inline]
fn write_opt_usize(out: &mut Vec<u8>, v: Option<usize>) {
    match v {
        None => write_uleb(out, 0),
        Some(n) => write_uleb(out, (n as u64) + 1),
    }
}

struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    #[inline]
    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    #[inline]
    fn read_u8(&mut self) -> Result<u8, EvalError> {
        let b = *self
            .data
            .get(self.pos)
            .ok_or_else(|| EvalError::custom("ZBW1: unexpected EOF reading u8"))?;
        self.pos += 1;
        Ok(b)
    }

    #[inline]
    fn read_u16(&mut self) -> Result<u16, EvalError> {
        let slice = self.read_bytes(2)?;
        Ok(u16::from_le_bytes([slice[0], slice[1]]))
    }

    #[inline]
    fn read_u32(&mut self) -> Result<u32, EvalError> {
        let slice = self.read_bytes(4)?;
        Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
    }

    #[inline]
    fn read_u64(&mut self) -> Result<u64, EvalError> {
        let slice = self.read_bytes(8)?;
        Ok(u64::from_le_bytes([
            slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
        ]))
    }

    #[inline]
    fn read_bytes(&mut self, len: usize) -> Result<&'a [u8], EvalError> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| EvalError::custom("ZBW1: length overflow"))?;
        if end > self.data.len() {
            return Err(EvalError::custom("ZBW1: unexpected EOF"));
        }
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    #[inline]
    fn read_uleb(&mut self) -> Result<u64, EvalError> {
        let mut result: u64 = 0;
        let mut shift: u32 = 0;
        loop {
            let byte = self.read_u8()?;
            if shift >= 64 || (shift == 63 && (byte & 0x7E) != 0) {
                return Err(EvalError::custom("ZBW1: uleb128 overflow"));
            }
            result |= ((byte & 0x7F) as u64) << shift;
            if (byte & 0x80) == 0 {
                return Ok(result);
            }
            shift += 7;
        }
    }

    #[inline]
    fn read_sleb_zigzag(&mut self) -> Result<i64, EvalError> {
        let zz = self.read_uleb()?;
        Ok(((zz >> 1) as i64) ^ (-((zz & 1) as i64)))
    }

    #[inline]
    fn read_usize(&mut self) -> Result<usize, EvalError> {
        usize::try_from(self.read_uleb()?)
            .map_err(|_| EvalError::custom("ZBW1: usize out of range"))
    }

    #[inline]
    fn read_opt_usize(&mut self) -> Result<Option<usize>, EvalError> {
        let raw = self.read_uleb()?;
        if raw == 0 {
            Ok(None)
        } else {
            Ok(Some(usize::try_from(raw - 1).map_err(|_| {
                EvalError::custom("ZBW1: opt usize out of range")
            })?))
        }
    }

    fn checked_count(
        &self,
        count: usize,
        max: usize,
        min_bytes_each: usize,
        what: &str,
    ) -> Result<(), EvalError> {
        if count > max {
            return Err(EvalError::custom(format!(
                "ZBW1: {what} count {count} exceeds limit {max}"
            )));
        }
        if min_bytes_each > 0 && count.saturating_mul(min_bytes_each) > self.remaining() {
            return Err(EvalError::custom(format!(
                "ZBW1: {what} count {count} exceeds remaining bytes {}",
                self.remaining()
            )));
        }
        Ok(())
    }
}

// ─── String pool builder ─────────────────────────────────────────────────

struct StringInterner {
    map: HashMap<String, usize>,
    strings: Vec<String>,
}

impl StringInterner {
    fn new() -> Self {
        Self {
            map: HashMap::new(),
            strings: Vec::new(),
        }
    }

    fn intern(&mut self, s: &str) -> usize {
        if let Some(&idx) = self.map.get(s) {
            return idx;
        }
        let idx = self.strings.len();
        let owned = s.to_string();
        self.map.insert(owned.clone(), idx);
        self.strings.push(owned);
        idx
    }

    fn intern_opt(&mut self, s: Option<&str>) -> Option<usize> {
        s.map(|v| self.intern(v))
    }

    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        write_usize(&mut out, self.strings.len());
        for s in &self.strings {
            let b = s.as_bytes();
            write_usize(&mut out, b.len());
            out.extend_from_slice(b);
        }
        out
    }
}

fn get_str(pool: &[String], idx: usize) -> Result<&str, EvalError> {
    pool.get(idx)
        .map(String::as_str)
        .ok_or_else(|| EvalError::custom(format!("ZBW1: string pool index {idx} out of range")))
}

fn get_opt_str(pool: &[String], idx: Option<usize>) -> Result<Option<String>, EvalError> {
    match idx {
        None => Ok(None),
        Some(i) => Ok(Some(get_str(pool, i)?.to_string())),
    }
}

// ─── Capture JSON-value compact binary encoding (typed tags) ─────────────

fn encode_json_val(
    out: &mut Vec<u8>,
    v: &WireValue,
    interner: &mut StringInterner,
) -> Result<(), EvalError> {
    match v {
        WireValue::Null => out.push(0),
        WireValue::Bool(false) => out.push(1),
        WireValue::Bool(true) => out.push(2),
        WireValue::Int(i) => {
            out.push(3);
            write_sleb_zigzag(out, *i);
        }
        WireValue::UInt(u) => {
            out.push(4);
            write_uleb(out, *u);
        }
        WireValue::Float(f) => {
            if !f.is_finite() {
                return Err(EvalError::custom("ZBW1: non-finite float in capture"));
            }
            out.push(5);
            write_u64(out, f.to_bits());
        }
        WireValue::String(s) => {
            out.push(6);
            let idx = interner.intern(s);
            write_usize(out, idx);
        }
        WireValue::Array(arr) => {
            out.push(7);
            write_usize(out, arr.len());
            for item in arr {
                encode_json_val(out, item, interner)?;
            }
        }
        WireValue::Object(map) => {
            out.push(8);
            // BTreeMap keys are already sorted for byte-exact determinism.
            write_usize(out, map.len());
            for (k, val) in map {
                let k_idx = interner.intern(k);
                write_usize(out, k_idx);
                encode_json_val(out, val, interner)?;
            }
        }
    }
    Ok(())
}

fn decode_json_val(
    cur: &mut Cursor<'_>,
    pool: &[String],
    limits: &DecodeLimits,
    depth: usize,
) -> Result<WireValue, EvalError> {
    if depth > limits.max_depth {
        return Err(EvalError::custom("ZBW1: capture nesting depth exceeded"));
    }
    match cur.read_u8()? {
        0 => Ok(WireValue::Null),
        1 => Ok(WireValue::Bool(false)),
        2 => Ok(WireValue::Bool(true)),
        3 => Ok(WireValue::Int(cur.read_sleb_zigzag()?)),
        4 => Ok(WireValue::UInt(cur.read_uleb()?)),
        5 => {
            let f = f64::from_bits(cur.read_u64()?);
            if !f.is_finite() {
                return Err(EvalError::custom("ZBW1: non-finite float in capture"));
            }
            Ok(WireValue::Float(f))
        }
        6 => {
            let idx = cur.read_usize()?;
            Ok(WireValue::String(get_str(pool, idx)?.to_string()))
        }
        7 => {
            let len = cur.read_usize()?;
            cur.checked_count(len, limits.max_constants, 1, "capture array")?;
            let mut arr = Vec::with_capacity(len);
            for _ in 0..len {
                arr.push(decode_json_val(cur, pool, limits, depth + 1)?);
            }
            Ok(WireValue::Array(arr))
        }
        8 => {
            let len = cur.read_usize()?;
            cur.checked_count(len, limits.max_constants, 2, "capture object")?;
            let mut map = std::collections::BTreeMap::new();
            for _ in 0..len {
                let k_idx = cur.read_usize()?;
                let k = get_str(pool, k_idx)?.to_string();
                let v = decode_json_val(cur, pool, limits, depth + 1)?;
                map.insert(k, v);
            }
            Ok(WireValue::Object(map))
        }
        tag => Err(EvalError::custom(format!(
            "ZBW1: unknown capture tag {tag}"
        ))),
    }
}

// ─── BindingSource / WireCatchEntry / WireConstant / WireInstruction ─────

fn encode_binding_source(out: &mut Vec<u8>, src: &BindingSource, interner: &mut StringInterner) {
    match src {
        BindingSource::Local(i) => {
            out.push(0);
            write_usize(out, *i);
        }
        BindingSource::Capture(i) => {
            out.push(1);
            write_usize(out, *i);
        }
        BindingSource::Global(name) => {
            out.push(2);
            let idx = interner.intern(name);
            write_usize(out, idx);
        }
    }
}

fn decode_binding_source(
    cur: &mut Cursor<'_>,
    pool: &[String],
) -> Result<BindingSource, EvalError> {
    match cur.read_u8()? {
        0 => Ok(BindingSource::Local(cur.read_usize()?)),
        1 => Ok(BindingSource::Capture(cur.read_usize()?)),
        2 => Ok(BindingSource::Global(
            get_str(pool, cur.read_usize()?)?.to_string(),
        )),
        tag => Err(EvalError::custom(format!(
            "ZBW1: unknown BindingSource tag {tag}"
        ))),
    }
}

fn encode_constant(out: &mut Vec<u8>, c: &WireConstant, interner: &mut StringInterner) {
    match c {
        WireConstant::Nil => out.push(0x00),
        WireConstant::Boolean { value: false } => out.push(0x01),
        WireConstant::Boolean { value: true } => out.push(0x02),
        WireConstant::Integer { value } => {
            out.push(0x03);
            write_sleb_zigzag(out, *value);
        }
        WireConstant::BigInt { text } => {
            out.push(0x04);
            let idx = interner.intern(text);
            write_usize(out, idx);
        }
        WireConstant::Rational { text } => {
            out.push(0x05);
            let idx = interner.intern(text);
            write_usize(out, idx);
        }
        WireConstant::Float { bits } => {
            out.push(0x06);
            write_u64(out, *bits);
        }
        WireConstant::Complex { real, imag } => {
            out.push(0x07);
            write_usize(out, *real);
            write_usize(out, *imag);
        }
        WireConstant::Char { value } => {
            out.push(0x08);
            let idx = interner.intern(value);
            write_usize(out, idx);
        }
        WireConstant::String { value } => {
            out.push(0x09);
            let idx = interner.intern(value);
            write_usize(out, idx);
        }
        WireConstant::Symbol { value } => {
            out.push(0x0A);
            let idx = interner.intern(value);
            write_usize(out, idx);
        }
        WireConstant::Keyword { value } => {
            out.push(0x0B);
            let idx = interner.intern(value);
            write_usize(out, idx);
        }
        WireConstant::List { value } => {
            out.push(0x0D);
            write_usize(out, value.len());
            for &i in value {
                write_usize(out, i);
            }
        }
        WireConstant::Vector { value } => {
            out.push(0x0E);
            write_usize(out, value.len());
            for &i in value {
                write_usize(out, i);
            }
        }
        WireConstant::Map { value } => {
            out.push(0x0F);
            write_usize(out, value.len());
            for &[k, v] in value {
                write_usize(out, k);
                write_usize(out, v);
            }
        }
        WireConstant::Dotted { value } => {
            out.push(0x13);
            write_usize(out, value.len());
            for &i in value {
                write_usize(out, i);
            }
        }
        WireConstant::Set { value } => {
            out.push(0x14);
            write_usize(out, value.len());
            for &i in value {
                write_usize(out, i);
            }
        }
    }
}

fn decode_constant(
    cur: &mut Cursor<'_>,
    pool: &[String],
    limits: &DecodeLimits,
) -> Result<WireConstant, EvalError> {
    match cur.read_u8()? {
        0x00 => Ok(WireConstant::Nil),
        0x01 => Ok(WireConstant::Boolean { value: false }),
        0x02 => Ok(WireConstant::Boolean { value: true }),
        0x03 => Ok(WireConstant::Integer {
            value: cur.read_sleb_zigzag()?,
        }),
        0x04 => Ok(WireConstant::BigInt {
            text: get_str(pool, cur.read_usize()?)?.to_string(),
        }),
        0x05 => Ok(WireConstant::Rational {
            text: get_str(pool, cur.read_usize()?)?.to_string(),
        }),
        0x06 => Ok(WireConstant::Float {
            bits: cur.read_u64()?,
        }),
        0x07 => Ok(WireConstant::Complex {
            real: cur.read_usize()?,
            imag: cur.read_usize()?,
        }),
        0x08 => Ok(WireConstant::Char {
            value: get_str(pool, cur.read_usize()?)?.to_string(),
        }),
        0x09 => Ok(WireConstant::String {
            value: get_str(pool, cur.read_usize()?)?.to_string(),
        }),
        0x0A => Ok(WireConstant::Symbol {
            value: get_str(pool, cur.read_usize()?)?.to_string(),
        }),
        0x0B => Ok(WireConstant::Keyword {
            value: get_str(pool, cur.read_usize()?)?.to_string(),
        }),
        0x0D => {
            let len = cur.read_usize()?;
            cur.checked_count(len, limits.max_constants, 1, "list constant")?;
            let mut value = Vec::with_capacity(len);
            for _ in 0..len {
                value.push(cur.read_usize()?);
            }
            Ok(WireConstant::List { value })
        }
        0x0E => {
            let len = cur.read_usize()?;
            cur.checked_count(len, limits.max_constants, 1, "vector constant")?;
            let mut value = Vec::with_capacity(len);
            for _ in 0..len {
                value.push(cur.read_usize()?);
            }
            Ok(WireConstant::Vector { value })
        }
        0x0F => {
            let len = cur.read_usize()?;
            cur.checked_count(len, limits.max_constants, 2, "map constant")?;
            let mut value = Vec::with_capacity(len);
            for _ in 0..len {
                value.push([cur.read_usize()?, cur.read_usize()?]);
            }
            Ok(WireConstant::Map { value })
        }
        0x13 => {
            let len = cur.read_usize()?;
            cur.checked_count(len, limits.max_constants, 1, "dotted constant")?;
            let mut value = Vec::with_capacity(len);
            for _ in 0..len {
                value.push(cur.read_usize()?);
            }
            Ok(WireConstant::Dotted { value })
        }
        0x14 => {
            let len = cur.read_usize()?;
            cur.checked_count(len, limits.max_constants, 1, "set constant")?;
            let mut value = Vec::with_capacity(len);
            for _ in 0..len {
                value.push(cur.read_usize()?);
            }
            Ok(WireConstant::Set { value })
        }
        tag => Err(EvalError::custom(format!(
            "ZBW1: unknown constant tag 0x{tag:02x}"
        ))),
    }
}

fn encode_instruction(out: &mut Vec<u8>, instr: &WireInstruction, interner: &mut StringInterner) {
    use WireInstruction as I;
    match instr {
        I::Const(a) => {
            out.push(0);
            write_usize(out, *a);
        }
        I::Pop => out.push(1),
        I::Dup => out.push(2),
        I::Local(a) => {
            out.push(3);
            write_usize(out, *a);
        }
        I::Capture(a) => {
            out.push(4);
            write_usize(out, *a);
        }
        I::Store(a) => {
            out.push(5);
            write_usize(out, *a);
        }
        I::StoreCapture(a) => {
            out.push(6);
            write_usize(out, *a);
        }
        I::SetLocal(a) => {
            out.push(7);
            write_usize(out, *a);
        }
        I::Bind(a) => {
            out.push(8);
            write_usize(out, *a);
        }
        I::Declare(idx, name, fb) => {
            out.push(9);
            write_usize(out, *idx);
            let n = interner.intern(name);
            write_usize(out, n);
            match fb {
                None => out.push(0),
                Some(src) => {
                    out.push(1);
                    encode_binding_source(out, src, interner);
                }
            }
        }
        I::Global(s) => {
            out.push(10);
            let i = interner.intern(s);
            write_usize(out, i);
        }
        I::GlobalFn(s) => {
            out.push(11);
            let i = interner.intern(s);
            write_usize(out, i);
        }
        I::GlobalCall(s) => {
            out.push(12);
            let i = interner.intern(s);
            write_usize(out, i);
        }
        I::HeadNotFunction(s) => {
            out.push(13);
            let i = interner.intern(s);
            write_usize(out, i);
        }
        I::HeadNotFunctionBinding(src, s) => {
            out.push(14);
            encode_binding_source(out, src, interner);
            let i = interner.intern(s);
            write_usize(out, i);
        }
        I::SetGlobal(s) => {
            out.push(15);
            let i = interner.intern(s);
            write_usize(out, i);
        }
        I::DefineBegin(s) => {
            out.push(16);
            let i = interner.intern(s);
            write_usize(out, i);
        }
        I::DefineBeginLocal(a, s) => {
            out.push(17);
            write_usize(out, *a);
            let i = interner.intern(s);
            write_usize(out, i);
        }
        I::DefineIfUnboundBegin(s, a) => {
            out.push(18);
            let i = interner.intern(s);
            write_usize(out, i);
            write_usize(out, *a);
        }
        I::Define(s) => {
            out.push(19);
            let i = interner.intern(s);
            write_usize(out, i);
        }
        I::DefineFn(s) => {
            out.push(20);
            let i = interner.intern(s);
            write_usize(out, i);
        }
        I::DefineIfUnbound(s) => {
            out.push(21);
            let i = interner.intern(s);
            write_usize(out, i);
        }
        I::DefineConstant(s, doc) => {
            out.push(22);
            let i = interner.intern(s);
            write_usize(out, i);
            write_opt_usize(out, *doc);
        }
        I::DefineConstantLocal(a, s) => {
            out.push(23);
            write_usize(out, *a);
            let i = interner.intern(s);
            write_usize(out, i);
        }
        I::HeadNotCallable => out.push(24),
        I::Jump(a) => {
            out.push(25);
            write_usize(out, *a);
        }
        I::JumpFalse(a) => {
            out.push(26);
            write_usize(out, *a);
        }
        I::JumpTrue(a) => {
            out.push(27);
            write_usize(out, *a);
        }
        I::Closure(a) => {
            out.push(28);
            write_usize(out, *a);
        }
        I::Call(a) => {
            out.push(29);
            write_usize(out, *a);
        }
        I::TailCall(a) => {
            out.push(30);
            write_usize(out, *a);
        }
        I::Return => out.push(31),
        I::CallCC(a) => {
            out.push(32);
            write_usize(out, *a);
        }
        I::VectorN(a) => {
            out.push(33);
            write_usize(out, *a);
        }
        I::MapN(a) => {
            out.push(34);
            write_usize(out, *a);
        }
        I::QuasiConj(b) => {
            out.push(35);
            out.push(u8::from(*b));
        }
        I::QuasiList => out.push(36),
        I::Handler(entries) => {
            out.push(37);
            write_usize(out, entries.len());
            for e in entries {
                match e {
                    WireCatchEntry::Category(cat, target, binding) => {
                        out.push(0);
                        let c = interner.intern(cat);
                        write_usize(out, c);
                        write_usize(out, *target);
                        let b = interner.intern_opt(binding.as_deref());
                        write_opt_usize(out, b);
                    }
                    WireCatchEntry::Class(target, binding) => {
                        out.push(1);
                        write_usize(out, *target);
                        let b = interner.intern_opt(binding.as_deref());
                        write_opt_usize(out, b);
                    }
                }
            }
        }
        I::Unhandler => out.push(38),
        I::ClearError => out.push(39),
        I::WithHandlers(a) => {
            out.push(40);
            write_usize(out, *a);
        }
        I::EndWithHandlers => out.push(41),
        I::RestartCase(entries) => {
            out.push(42);
            write_usize(out, entries.len());
            for (name, a, b) in entries {
                let n = interner.intern(name);
                write_usize(out, n);
                write_usize(out, *a);
                write_usize(out, *b);
            }
        }
        I::EndRestartCase => out.push(43),
        I::UnwindProtect(cleanups) => {
            out.push(44);
            write_usize(out, cleanups.len());
            for &c in cleanups {
                write_usize(out, c);
            }
        }
        I::EndUnwindProtect => out.push(45),
        I::DynamicWind => out.push(46),
        I::EndDynamicWind => out.push(47),
        I::WithExtent { cleanup, reentry } => {
            out.push(48);
            out.push(*cleanup);
            out.push(*reentry);
        }
        I::LayerBegin { op } => {
            out.push(49);
            out.push(*op);
        }
        I::LayerEnd => out.push(50),
        I::EffectHandler(a) => {
            out.push(51);
            write_usize(out, *a);
        }
        I::SetEffectHandlerReturn => out.push(52),
        I::SetEffectHandlerElse => out.push(53),
        I::SetEffectHandlerOnce(a) => {
            out.push(54);
            write_usize(out, *a);
        }
        I::SetEffectHandlerShallow => out.push(55),
        I::RunEffectHandlerReturn => out.push(56),
        I::EndEffectHandlerReturn => out.push(57),
        I::Perform(a) => {
            out.push(58);
            write_usize(out, *a);
        }
        I::EndEffectHandler => out.push(59),
        I::DeliverPending => out.push(60),
        I::EffectHandlerWithStates(a, b) => {
            out.push(61);
            write_usize(out, *a);
            write_usize(out, *b);
        }
        I::StateLoad(a) => {
            out.push(62);
            write_usize(out, *a);
        }
        I::StateStore(a) => {
            out.push(63);
            write_usize(out, *a);
        }
        I::ExtractResume(a, pairs) => {
            out.push(64);
            write_usize(out, *a);
            write_usize(out, pairs.len());
            for &(k, v) in pairs {
                write_uleb(out, k as u64);
                write_usize(out, v);
            }
        }
        I::Values(a) => {
            out.push(65);
            write_uleb(out, *a as u64);
        }
        I::MvBind(a, b) => {
            out.push(66);
            write_uleb(out, *a as u64);
            write_uleb(out, *b as u64);
        }
        I::MvList => out.push(67),
        I::NthValue => out.push(68),
        I::MvCollect(a) => {
            out.push(69);
            write_usize(out, *a);
        }
        I::MvCall => out.push(70),
        I::MvSeal => out.push(71),
        I::Signal(a) => {
            out.push(72);
            write_usize(out, *a);
        }
        I::InvokeRestart(a) => {
            out.push(73);
            write_usize(out, *a);
        }
        I::FindRestart => out.push(74),
        I::ConditionQ => out.push(75),
        I::Metadata(s) => {
            out.push(76);
            let i = interner.intern(s);
            write_usize(out, i);
        }
        I::Macro(s) => {
            out.push(77);
            let i = interner.intern(s);
            write_usize(out, i);
        }
        I::MacroRules(s) => {
            out.push(78);
            let i = interner.intern(s);
            write_usize(out, i);
        }
        I::Module => out.push(79),
        I::Method => out.push(80),
        I::Class(a) => {
            out.push(81);
            write_usize(out, *a);
        }
        I::DocumentationName(s) => {
            out.push(82);
            let i = interner.intern(s);
            write_usize(out, i);
        }
        I::DocumentationValue => out.push(83),
        I::SetDocumentationName(s) => {
            out.push(84);
            let i = interner.intern(s);
            write_usize(out, i);
        }
        I::SetDocumentationValue => out.push(85),
        I::AttachBindingDoc(s, a) => {
            out.push(86);
            let i = interner.intern(s);
            write_usize(out, i);
            write_usize(out, *a);
        }
        I::AttachValueDoc(a) => {
            out.push(87);
            write_usize(out, *a);
        }
        I::AttachNameDoc(s, a) => {
            out.push(88);
            let i = interner.intern(s);
            write_usize(out, i);
            write_usize(out, *a);
        }
        I::AttachClassDoc(doc, slots) => {
            out.push(89);
            write_opt_usize(out, *doc);
            write_usize(out, slots.len());
            for &slot in slots {
                write_opt_usize(out, slot);
            }
        }
        I::MethodDoc(a) => {
            out.push(90);
            write_usize(out, *a);
        }
        I::ModuleDoc(a) => {
            out.push(91);
            write_usize(out, *a);
        }
        I::SetN(a) => {
            out.push(92);
            write_usize(out, *a);
        }
        I::QuasiSet => out.push(93),
    }
}

fn decode_instruction(
    cur: &mut Cursor<'_>,
    pool: &[String],
    limits: &DecodeLimits,
) -> Result<WireInstruction, EvalError> {
    use WireInstruction as I;
    let op = cur.read_u8()?;
    Ok(match op {
        0 => I::Const(cur.read_usize()?),
        1 => I::Pop,
        2 => I::Dup,
        3 => I::Local(cur.read_usize()?),
        4 => I::Capture(cur.read_usize()?),
        5 => I::Store(cur.read_usize()?),
        6 => I::StoreCapture(cur.read_usize()?),
        7 => I::SetLocal(cur.read_usize()?),
        8 => I::Bind(cur.read_usize()?),
        9 => {
            let idx = cur.read_usize()?;
            let name = get_str(pool, cur.read_usize()?)?.to_string();
            let fb = match cur.read_u8()? {
                0 => None,
                1 => Some(decode_binding_source(cur, pool)?),
                t => {
                    return Err(EvalError::custom(format!(
                        "ZBW1: bad declare fallback flag {t}"
                    )));
                }
            };
            I::Declare(idx, name, fb)
        }
        10 => I::Global(get_str(pool, cur.read_usize()?)?.to_string()),
        11 => I::GlobalFn(get_str(pool, cur.read_usize()?)?.to_string()),
        12 => I::GlobalCall(get_str(pool, cur.read_usize()?)?.to_string()),
        13 => I::HeadNotFunction(get_str(pool, cur.read_usize()?)?.to_string()),
        14 => {
            let src = decode_binding_source(cur, pool)?;
            let name = get_str(pool, cur.read_usize()?)?.to_string();
            I::HeadNotFunctionBinding(src, name)
        }
        15 => I::SetGlobal(get_str(pool, cur.read_usize()?)?.to_string()),
        16 => I::DefineBegin(get_str(pool, cur.read_usize()?)?.to_string()),
        17 => I::DefineBeginLocal(
            cur.read_usize()?,
            get_str(pool, cur.read_usize()?)?.to_string(),
        ),
        18 => I::DefineIfUnboundBegin(
            get_str(pool, cur.read_usize()?)?.to_string(),
            cur.read_usize()?,
        ),
        19 => I::Define(get_str(pool, cur.read_usize()?)?.to_string()),
        20 => I::DefineFn(get_str(pool, cur.read_usize()?)?.to_string()),
        21 => I::DefineIfUnbound(get_str(pool, cur.read_usize()?)?.to_string()),
        22 => I::DefineConstant(
            get_str(pool, cur.read_usize()?)?.to_string(),
            cur.read_opt_usize()?,
        ),
        23 => I::DefineConstantLocal(
            cur.read_usize()?,
            get_str(pool, cur.read_usize()?)?.to_string(),
        ),
        24 => I::HeadNotCallable,
        25 => I::Jump(cur.read_usize()?),
        26 => I::JumpFalse(cur.read_usize()?),
        27 => I::JumpTrue(cur.read_usize()?),
        28 => I::Closure(cur.read_usize()?),
        29 => I::Call(cur.read_usize()?),
        30 => I::TailCall(cur.read_usize()?),
        31 => I::Return,
        32 => I::CallCC(cur.read_usize()?),
        33 => I::VectorN(cur.read_usize()?),
        34 => I::MapN(cur.read_usize()?),
        35 => I::QuasiConj(cur.read_u8()? != 0),
        36 => I::QuasiList,
        37 => {
            let len = cur.read_usize()?;
            cur.checked_count(len, limits.max_instructions, 2, "handler entries")?;
            let mut entries = Vec::with_capacity(len);
            for _ in 0..len {
                match cur.read_u8()? {
                    0 => {
                        let cat = get_str(pool, cur.read_usize()?)?.to_string();
                        let target = cur.read_usize()?;
                        let binding = get_opt_str(pool, cur.read_opt_usize()?)?;
                        entries.push(WireCatchEntry::Category(cat, target, binding));
                    }
                    1 => {
                        let target = cur.read_usize()?;
                        let binding = get_opt_str(pool, cur.read_opt_usize()?)?;
                        entries.push(WireCatchEntry::Class(target, binding));
                    }
                    t => return Err(EvalError::custom(format!("ZBW1: bad catch entry tag {t}"))),
                }
            }
            I::Handler(entries)
        }
        38 => I::Unhandler,
        39 => I::ClearError,
        40 => I::WithHandlers(cur.read_usize()?),
        41 => I::EndWithHandlers,
        42 => {
            let len = cur.read_usize()?;
            cur.checked_count(len, limits.max_instructions, 3, "restart-case entries")?;
            let mut entries = Vec::with_capacity(len);
            for _ in 0..len {
                let name = get_str(pool, cur.read_usize()?)?.to_string();
                let a = cur.read_usize()?;
                let b = cur.read_usize()?;
                entries.push((name, a, b));
            }
            I::RestartCase(entries)
        }
        43 => I::EndRestartCase,
        44 => {
            let len = cur.read_usize()?;
            cur.checked_count(len, limits.max_instructions, 1, "unwind-protect cleanups")?;
            let mut cleanups = Vec::with_capacity(len);
            for _ in 0..len {
                cleanups.push(cur.read_usize()?);
            }
            I::UnwindProtect(cleanups)
        }
        45 => I::EndUnwindProtect,
        46 => I::DynamicWind,
        47 => I::EndDynamicWind,
        48 => I::WithExtent {
            cleanup: cur.read_u8()?,
            reentry: cur.read_u8()?,
        },
        49 => I::LayerBegin { op: cur.read_u8()? },
        50 => I::LayerEnd,
        51 => I::EffectHandler(cur.read_usize()?),
        52 => I::SetEffectHandlerReturn,
        53 => I::SetEffectHandlerElse,
        54 => I::SetEffectHandlerOnce(cur.read_usize()?),
        55 => I::SetEffectHandlerShallow,
        56 => I::RunEffectHandlerReturn,
        57 => I::EndEffectHandlerReturn,
        58 => I::Perform(cur.read_usize()?),
        59 => I::EndEffectHandler,
        60 => I::DeliverPending,
        61 => I::EffectHandlerWithStates(cur.read_usize()?, cur.read_usize()?),
        62 => I::StateLoad(cur.read_usize()?),
        63 => I::StateStore(cur.read_usize()?),
        64 => {
            let a = cur.read_usize()?;
            let len = cur.read_usize()?;
            cur.checked_count(len, limits.max_instructions, 2, "extract-resume pairs")?;
            let mut pairs = Vec::with_capacity(len);
            for _ in 0..len {
                let k = u32::try_from(cur.read_uleb()?)
                    .map_err(|_| EvalError::custom("ZBW1: u32 out of range"))?;
                let v = cur.read_usize()?;
                pairs.push((k, v));
            }
            I::ExtractResume(a, pairs)
        }
        65 => I::Values(
            u32::try_from(cur.read_uleb()?)
                .map_err(|_| EvalError::custom("ZBW1: values u32 overflow"))?,
        ),
        66 => I::MvBind(
            u32::try_from(cur.read_uleb()?)
                .map_err(|_| EvalError::custom("ZBW1: mv-bind u32 overflow"))?,
            u32::try_from(cur.read_uleb()?)
                .map_err(|_| EvalError::custom("ZBW1: mv-bind u32 overflow"))?,
        ),
        67 => I::MvList,
        68 => I::NthValue,
        69 => I::MvCollect(cur.read_usize()?),
        70 => I::MvCall,
        71 => I::MvSeal,
        72 => I::Signal(cur.read_usize()?),
        73 => I::InvokeRestart(cur.read_usize()?),
        74 => I::FindRestart,
        75 => I::ConditionQ,
        76 => I::Metadata(get_str(pool, cur.read_usize()?)?.to_string()),
        77 => I::Macro(get_str(pool, cur.read_usize()?)?.to_string()),
        78 => I::MacroRules(get_str(pool, cur.read_usize()?)?.to_string()),
        79 => I::Module,
        80 => I::Method,
        81 => I::Class(cur.read_usize()?),
        82 => I::DocumentationName(get_str(pool, cur.read_usize()?)?.to_string()),
        83 => I::DocumentationValue,
        84 => I::SetDocumentationName(get_str(pool, cur.read_usize()?)?.to_string()),
        85 => I::SetDocumentationValue,
        86 => I::AttachBindingDoc(
            get_str(pool, cur.read_usize()?)?.to_string(),
            cur.read_usize()?,
        ),
        87 => I::AttachValueDoc(cur.read_usize()?),
        88 => I::AttachNameDoc(
            get_str(pool, cur.read_usize()?)?.to_string(),
            cur.read_usize()?,
        ),
        89 => {
            let doc = cur.read_opt_usize()?;
            let len = cur.read_usize()?;
            cur.checked_count(len, limits.max_constants, 1, "class doc slots")?;
            let mut slots = Vec::with_capacity(len);
            for _ in 0..len {
                slots.push(cur.read_opt_usize()?);
            }
            I::AttachClassDoc(doc, slots)
        }
        90 => I::MethodDoc(cur.read_usize()?),
        91 => I::ModuleDoc(cur.read_usize()?),
        92 => I::SetN(cur.read_usize()?),
        93 => I::QuasiSet,
        _ => return Err(EvalError::custom(format!("ZBW1: unknown opcode {op}"))),
    })
}

// ─── Top-level ZBW1 Encoder & Decoder ────────────────────────────────────

/// Encode a `WireModule` into deterministic `ZBW1` binary bytes.
pub(crate) fn encode_wire_bin(w: &WireModule) -> Result<Vec<u8>, EvalError> {
    let mut interner = StringInterner::new();

    // 1. CONST_POOL
    let mut const_sec = Vec::new();
    write_usize(&mut const_sec, w.constants.len());
    for c in &w.constants {
        encode_constant(&mut const_sec, c, &mut interner);
    }

    // 2. PROTO_TABLE + BYTECODE + SPAN_TABLE
    let mut proto_sec = Vec::new();
    let mut bytecode_sec = Vec::new();
    let mut span_sec = Vec::new();
    let has_spans = w.functions.iter().any(|f| !f.debug.is_empty());

    write_usize(&mut proto_sec, w.functions.len());
    if has_spans {
        write_usize(&mut span_sec, w.functions.len());
    }

    for f in &w.functions {
        let name_idx = interner.intern_opt(f.name.as_deref());
        write_opt_usize(&mut proto_sec, name_idx);

        write_usize(&mut proto_sec, f.params.len());
        for p in &f.params {
            let pi = interner.intern(p);
            write_usize(&mut proto_sec, pi);
        }

        let rest_idx = interner.intern_opt(f.rest.as_deref());
        write_opt_usize(&mut proto_sec, rest_idx);

        write_usize(&mut proto_sec, f.state_locals.len());
        for &sl in &f.state_locals {
            write_uleb(&mut proto_sec, sl as u64);
        }

        write_usize(&mut proto_sec, f.locals);

        write_usize(&mut proto_sec, f.captures.len());
        for cap in &f.captures {
            encode_json_val(&mut proto_sec, cap, &mut interner)?;
        }

        let code_offset = bytecode_sec.len();
        write_usize(&mut proto_sec, code_offset);
        write_usize(&mut proto_sec, f.code.len());
        for instr in &f.code {
            encode_instruction(&mut bytecode_sec, instr, &mut interner);
        }

        let doc_idx = interner.intern_opt(f.doc.as_deref());
        write_opt_usize(&mut proto_sec, doc_idx);
        let doc_fmt_idx = interner.intern_opt(f.doc_format.as_deref());
        write_opt_usize(&mut proto_sec, doc_fmt_idx);

        if has_spans {
            write_usize(&mut span_sec, f.debug.len());
            for pos in &f.debug {
                match pos {
                    None => span_sec.push(0),
                    Some((line, col)) => {
                        span_sec.push(1);
                        write_usize(&mut span_sec, *line);
                        write_usize(&mut span_sec, *col);
                    }
                }
            }
        }
    }

    // 3. MODULE_META
    let mut meta_sec = Vec::new();
    write_u32(&mut meta_sec, w.version);
    let mod_name_idx = interner.intern(&w.name);
    write_usize(&mut meta_sec, mod_name_idx);
    write_usize(&mut meta_sec, w.entry);
    let entry_name_idx = interner.intern_opt(w.entry_name.as_deref());
    write_opt_usize(&mut meta_sec, entry_name_idx);
    let source_idx = interner.intern_opt(w.source.as_deref());
    write_opt_usize(&mut meta_sec, source_idx);

    // 4. DOC_TABLE (optional)
    let mut doc_sec = Vec::new();
    let has_docs = !w.docs.is_empty();
    if has_docs {
        write_usize(&mut doc_sec, w.docs.len());
        for d in &w.docs {
            let ti = interner.intern(&d.text);
            write_usize(&mut doc_sec, ti);
            let fi = interner.intern_opt(d.format.as_deref());
            write_opt_usize(&mut doc_sec, fi);
        }
    }

    // 5. STRING_POOL (built last after all strings are interned)
    let string_sec = interner.encode();

    // Assemble sections in strictly ascending section_id order
    let mut sections: Vec<(u16, Vec<u8>)> = vec![
        (SEC_STRING_POOL, string_sec),
        (SEC_CONST_POOL, const_sec),
        (SEC_PROTO_TABLE, proto_sec),
        (SEC_BYTECODE, bytecode_sec),
        (SEC_MODULE_META, meta_sec),
    ];
    let mut flags: u16 = 0;
    if has_spans {
        flags |= FLAG_HAS_SPANS;
        sections.push((SEC_SPAN_TABLE, span_sec));
    }
    if has_docs {
        flags |= FLAG_HAS_DOCS;
        sections.push((SEC_DOC_TABLE, doc_sec));
    }

    let header_and_dir_len = 16usize + sections.len() * 12usize;
    let payload_len: usize = sections.iter().map(|(_, b)| b.len()).sum();
    let mut out = Vec::with_capacity(header_and_dir_len + payload_len);

    // 16-byte fixed header
    out.extend_from_slice(&ZBW1_MAGIC);
    write_u16(&mut out, ZBW1_FORMAT_VERSION);
    write_u16(&mut out, flags);
    write_u32(&mut out, ZBW1_ABI_EPOCH);
    write_u32(&mut out, sections.len() as u32);

    // 12-byte directory entries
    let mut cursor = header_and_dir_len;
    for (id, body) in &sections {
        let offset = u32::try_from(cursor)
            .map_err(|_| EvalError::custom("ZBW1: section offset exceeds u32"))?;
        let length = u32::try_from(body.len())
            .map_err(|_| EvalError::custom("ZBW1: section length exceeds u32"))?;
        write_u16(&mut out, *id);
        write_u16(&mut out, 0); // reserved
        write_u32(&mut out, offset);
        write_u32(&mut out, length);
        cursor += body.len();
    }

    for (_, body) in sections {
        out.extend_from_slice(&body);
    }

    Ok(out)
}

/// Decode a `ZBW1` binary buffer into a `WireModule` under fail-closed limits.
pub(crate) fn decode_wire_bin(
    bytes: &[u8],
    limits: &DecodeLimits,
) -> Result<WireModule, EvalError> {
    if bytes.len() > limits.max_bytes {
        return Err(EvalError::custom(format!(
            "ZBW1: payload size {} exceeds limit {}",
            bytes.len(),
            limits.max_bytes
        )));
    }
    if bytes.len() < 16 {
        return Err(EvalError::custom("ZBW1: truncated header"));
    }
    if bytes[..4] != ZBW1_MAGIC {
        return Err(EvalError::custom("ZBW1: invalid magic bytes"));
    }
    let mut hdr = Cursor::new(&bytes[4..16]);
    let format_version = hdr.read_u16()?;
    if format_version != ZBW1_FORMAT_VERSION {
        return Err(EvalError::custom(format!(
            "ZBW1: unsupported format version {format_version}"
        )));
    }
    let flags = hdr.read_u16()?;
    const KNOWN_FLAGS: u16 = FLAG_HAS_SPANS | FLAG_HAS_DOCS | FLAG_DOCS_STRIPPED;
    if flags & !KNOWN_FLAGS != 0 {
        return Err(EvalError::custom(format!(
            "ZBW1: unsupported header flags 0x{flags:04x}"
        )));
    }
    let abi_epoch = hdr.read_u32()?;
    if abi_epoch != ZBW1_ABI_EPOCH {
        return Err(EvalError::custom(format!(
            "ZBW1: unsupported abi_epoch {abi_epoch}"
        )));
    }
    let section_count = hdr.read_u32()? as usize;
    if section_count > limits.max_sections {
        return Err(EvalError::custom(format!(
            "ZBW1: section count {section_count} exceeds limit {}",
            limits.max_sections
        )));
    }
    let dir_end = 16usize
        .checked_add(
            section_count
                .checked_mul(12)
                .ok_or_else(|| EvalError::custom("ZBW1: dir overflow"))?,
        )
        .ok_or_else(|| EvalError::custom("ZBW1: dir overflow"))?;
    if dir_end > bytes.len() {
        return Err(EvalError::custom("ZBW1: truncated section directory"));
    }

    let mut dir = Cursor::new(&bytes[16..dir_end]);
    let mut sec_map: HashMap<u16, &[u8]> = HashMap::with_capacity(section_count);
    let mut prev_id: Option<u16> = None;
    for _ in 0..section_count {
        let id = dir.read_u16()?;
        let _reserved = dir.read_u16()?;
        let offset = dir.read_u32()? as usize;
        let length = dir.read_u32()? as usize;
        if let Some(prev) = prev_id {
            if id <= prev {
                return Err(EvalError::custom("ZBW1: sections not strictly ascending"));
            }
        }
        prev_id = Some(id);
        let end = offset
            .checked_add(length)
            .ok_or_else(|| EvalError::custom("ZBW1: section range overflow"))?;
        if offset < dir_end || end > bytes.len() {
            return Err(EvalError::custom(format!(
                "ZBW1: section 0x{id:04x} out of bounds"
            )));
        }
        sec_map.insert(id, &bytes[offset..end]);
    }

    // 1. STRING_POOL
    let str_bytes = sec_map
        .get(&SEC_STRING_POOL)
        .ok_or_else(|| EvalError::custom("ZBW1: missing STRING_POOL section"))?;
    let mut cur = Cursor::new(str_bytes);
    let str_count = cur.read_usize()?;
    cur.checked_count(str_count, limits.max_strings, 1, "string pool")?;
    let mut pool = Vec::with_capacity(str_count);
    for _ in 0..str_count {
        let len = cur.read_usize()?;
        let raw = cur.read_bytes(len)?;
        let s = std::str::from_utf8(raw)
            .map_err(|_| EvalError::custom("ZBW1: invalid UTF-8 in STRING_POOL"))?;
        pool.push(s.to_string());
    }

    // 2. CONST_POOL
    let const_bytes = sec_map
        .get(&SEC_CONST_POOL)
        .ok_or_else(|| EvalError::custom("ZBW1: missing CONST_POOL section"))?;
    let mut cur = Cursor::new(const_bytes);
    let const_count = cur.read_usize()?;
    cur.checked_count(const_count, limits.max_constants, 1, "const pool")?;
    let mut constants = Vec::with_capacity(const_count);
    for _ in 0..const_count {
        constants.push(decode_constant(&mut cur, &pool, limits)?);
    }

    // 3. MODULE_META
    let meta_bytes = sec_map
        .get(&SEC_MODULE_META)
        .ok_or_else(|| EvalError::custom("ZBW1: missing MODULE_META section"))?;
    let mut cur = Cursor::new(meta_bytes);
    let version = cur.read_u32()?;
    let name = get_str(&pool, cur.read_usize()?)?.to_string();
    let entry = cur.read_usize()?;
    let entry_name = get_opt_str(&pool, cur.read_opt_usize()?)?;
    let source = get_opt_str(&pool, cur.read_opt_usize()?)?;

    // 4. SPAN_TABLE (optional)
    let mut spans_per_fn: Vec<Vec<Option<(usize, usize)>>> = Vec::new();
    if let Some(span_bytes) = sec_map.get(&SEC_SPAN_TABLE) {
        let mut scur = Cursor::new(span_bytes);
        let fn_count = scur.read_usize()?;
        scur.checked_count(fn_count, limits.max_functions, 1, "span table functions")?;
        spans_per_fn.reserve(fn_count);
        for _ in 0..fn_count {
            let dlen = scur.read_usize()?;
            scur.checked_count(dlen, limits.max_instructions, 1, "debug entries")?;
            let mut dbg = Vec::with_capacity(dlen);
            for _ in 0..dlen {
                match scur.read_u8()? {
                    0 => dbg.push(None),
                    1 => dbg.push(Some((scur.read_usize()?, scur.read_usize()?))),
                    t => return Err(EvalError::custom(format!("ZBW1: bad span tag {t}"))),
                }
            }
            spans_per_fn.push(dbg);
        }
    }

    // 5. PROTO_TABLE + BYTECODE
    let proto_bytes = sec_map
        .get(&SEC_PROTO_TABLE)
        .ok_or_else(|| EvalError::custom("ZBW1: missing PROTO_TABLE section"))?;
    let bytecode_bytes = sec_map
        .get(&SEC_BYTECODE)
        .ok_or_else(|| EvalError::custom("ZBW1: missing BYTECODE section"))?;
    let mut pcur = Cursor::new(proto_bytes);
    let fn_count = pcur.read_usize()?;
    pcur.checked_count(fn_count, limits.max_functions, 4, "functions")?;
    let mut functions = Vec::with_capacity(fn_count);
    let mut total_instrs: usize = 0;

    for fi in 0..fn_count {
        let fname = get_opt_str(&pool, pcur.read_opt_usize()?)?;
        let param_count = pcur.read_usize()?;
        pcur.checked_count(param_count, limits.max_constants, 1, "params")?;
        let mut params = Vec::with_capacity(param_count);
        for _ in 0..param_count {
            params.push(get_str(&pool, pcur.read_usize()?)?.to_string());
        }
        let rest = get_opt_str(&pool, pcur.read_opt_usize()?)?;
        let sl_count = pcur.read_usize()?;
        pcur.checked_count(sl_count, limits.max_constants, 1, "state_locals")?;
        let mut state_locals = Vec::with_capacity(sl_count);
        for _ in 0..sl_count {
            state_locals.push(
                u32::try_from(pcur.read_uleb()?)
                    .map_err(|_| EvalError::custom("ZBW1: state_local u32 overflow"))?,
            );
        }
        let locals = pcur.read_usize()?;
        let cap_count = pcur.read_usize()?;
        pcur.checked_count(cap_count, limits.max_constants, 1, "captures")?;
        let mut captures = Vec::with_capacity(cap_count);
        for _ in 0..cap_count {
            captures.push(decode_json_val(&mut pcur, &pool, limits, 0)?);
        }
        let code_offset = pcur.read_usize()?;
        let code_len = pcur.read_usize()?;
        total_instrs = total_instrs
            .checked_add(code_len)
            .ok_or_else(|| EvalError::custom("ZBW1: total instructions overflow"))?;
        if total_instrs > limits.max_instructions {
            return Err(EvalError::custom("ZBW1: total instructions exceed limit"));
        }
        if code_offset > bytecode_bytes.len() {
            return Err(EvalError::custom("ZBW1: bytecode offset out of range"));
        }
        let mut bcur = Cursor::new(&bytecode_bytes[code_offset..]);
        bcur.checked_count(code_len, limits.max_instructions, 1, "bytecode")?;
        let mut code = Vec::with_capacity(code_len);
        for _ in 0..code_len {
            code.push(decode_instruction(&mut bcur, &pool, limits)?);
        }
        let doc = get_opt_str(&pool, pcur.read_opt_usize()?)?;
        let doc_format = get_opt_str(&pool, pcur.read_opt_usize()?)?;
        let debug = if fi < spans_per_fn.len() {
            std::mem::take(&mut spans_per_fn[fi])
        } else {
            Vec::new()
        };

        functions.push(WireFunction {
            name: fname,
            params,
            rest,
            state_locals,
            locals,
            captures,
            code,
            debug,
            doc,
            doc_format,
        });
    }

    // 6. DOC_TABLE (optional; skipped if FLAG_DOCS_STRIPPED or absent)
    let mut docs = Vec::new();
    if (flags & FLAG_DOCS_STRIPPED) == 0 {
        if let Some(doc_bytes) = sec_map.get(&SEC_DOC_TABLE) {
            let mut dcur = Cursor::new(doc_bytes);
            let doc_count = dcur.read_usize()?;
            dcur.checked_count(doc_count, limits.max_constants, 2, "docs")?;
            docs.reserve(doc_count);
            for _ in 0..doc_count {
                let text = get_str(&pool, dcur.read_usize()?)?.to_string();
                let format = get_opt_str(&pool, dcur.read_opt_usize()?)?;
                docs.push(WireDoc { text, format });
            }
        }
    }

    Ok(WireModule {
        version,
        name,
        entry,
        entry_name,
        functions,
        constants,
        docs,
        source,
    })
}

/// O(1) section-level doc stripping on `ZBW1` bytes: drops `SEC_DOC_TABLE`
/// and sets `FLAG_DOCS_STRIPPED` without deserializing instructions.
pub fn strip_zbw1_docs(bytes: &[u8]) -> Result<Vec<u8>, EvalError> {
    if bytes.len() < 16 || bytes[..4] != ZBW1_MAGIC {
        return Err(EvalError::custom(
            "ZBW1: invalid header for strip_zbw1_docs",
        ));
    }
    let mut hdr = Cursor::new(&bytes[4..16]);
    let format_version = hdr.read_u16()?;
    let flags = (hdr.read_u16()? & !FLAG_HAS_DOCS) | FLAG_DOCS_STRIPPED;
    let abi_epoch = hdr.read_u32()?;
    let section_count = hdr.read_u32()? as usize;
    let dir_end = 16 + section_count * 12;
    if dir_end > bytes.len() {
        return Err(EvalError::custom("ZBW1: truncated directory"));
    }
    let mut dir = Cursor::new(&bytes[16..dir_end]);
    let mut kept: Vec<(u16, &[u8])> = Vec::with_capacity(section_count);
    for _ in 0..section_count {
        let id = dir.read_u16()?;
        let _reserved = dir.read_u16()?;
        let offset = dir.read_u32()? as usize;
        let length = dir.read_u32()? as usize;
        let end = offset
            .checked_add(length)
            .ok_or_else(|| EvalError::custom("ZBW1: section overflow"))?;
        if end > bytes.len() {
            return Err(EvalError::custom("ZBW1: section out of bounds"));
        }
        if id != SEC_DOC_TABLE {
            kept.push((id, &bytes[offset..end]));
        }
    }
    let new_dir_end = 16 + kept.len() * 12;
    let total_payload: usize = kept.iter().map(|(_, s)| s.len()).sum();
    let mut out = Vec::with_capacity(new_dir_end + total_payload);
    out.extend_from_slice(&ZBW1_MAGIC);
    write_u16(&mut out, format_version);
    write_u16(&mut out, flags);
    write_u32(&mut out, abi_epoch);
    write_u32(&mut out, kept.len() as u32);
    let mut off = new_dir_end;
    for &(id, body) in &kept {
        write_u16(&mut out, id);
        write_u16(&mut out, 0);
        write_u32(&mut out, off as u32);
        write_u32(&mut out, body.len() as u32);
        off += body.len();
    }
    for (_, body) in kept {
        out.extend_from_slice(body);
    }
    Ok(out)
}

impl ModuleArtifact {
    /// Encode this artifact into deterministic `ZBW1` binary bytes.
    pub fn to_wire_bin(&self) -> Result<Vec<u8>, EvalError> {
        let wire = self.to_wire()?;
        encode_wire_bin(&wire)
    }

    /// Decode a `ZBW1` binary buffer into a `ModuleArtifact`.
    pub fn from_wire_bin(bytes: &[u8]) -> Result<Self, EvalError> {
        let wire = decode_wire_bin(bytes, &DecodeLimits::default())?;
        Self::from_wire(&wire)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "json")]
    #[test]
    fn zbw1_core_prelude_roundtrip_and_determinism() {
        let json_str = crate::core_artifact_wire();
        let orig: WireModule = serde_json::from_str(json_str).expect("parse core.wire.json");

        let bin1 = encode_wire_bin(&orig).expect("encode ZBW1");
        let bin2 = encode_wire_bin(&orig).expect("encode ZBW1 again");
        assert_eq!(
            bin1, bin2,
            "ZBW1 encoding must be byte-for-byte deterministic"
        );
        assert!(is_zbw1(&bin1));
        assert!(
            bin1.len() < json_str.len() / 3,
            "ZBW1 ({} B) should be at least 3x smaller than JSON ({} B)",
            bin1.len(),
            json_str.len()
        );

        let decoded = decode_wire_bin(&bin1, &DecodeLimits::default()).expect("decode ZBW1");
        let rejson_orig = serde_json::to_string(&orig).unwrap();
        let rejson_dec = serde_json::to_string(&decoded).unwrap();
        assert_eq!(rejson_orig, rejson_dec, "ZBW1 round-trip must be lossless");

        // Verify ModuleArtifact::from_wire succeeds on decoded ZBW1
        let artifact = ModuleArtifact::from_wire(&decoded).expect("from_wire");
        assert_eq!(artifact.name, orig.name);
        assert_eq!(artifact.functions.len(), orig.functions.len());
    }

    #[test]
    fn zbw1_strip_docs_drops_doc_table() {
        let orig: WireModule =
            decode_wire_bin(crate::core_artifact_zbw1(), &DecodeLimits::default())
                .expect("decode core.zbw1");
        let bin = encode_wire_bin(&orig).expect("encode ZBW1");
        let stripped = strip_zbw1_docs(&bin).expect("strip docs");
        let decoded =
            decode_wire_bin(&stripped, &DecodeLimits::default()).expect("decode stripped");
        assert!(decoded.docs.is_empty());
        assert_eq!(decoded.functions.len(), orig.functions.len());
    }

    #[test]
    fn zbw1_fail_closed_on_malformed_and_limits() {
        assert!(decode_wire_bin(b"", &DecodeLimits::default()).is_err());
        assert!(decode_wire_bin(b"NOTZBW1_HEADER_16B", &DecodeLimits::default()).is_err());

        let orig: WireModule =
            decode_wire_bin(crate::core_artifact_zbw1(), &DecodeLimits::default())
                .expect("decode core.zbw1");
        let bin = encode_wire_bin(&orig).expect("encode ZBW1");

        // Truncated
        assert!(decode_wire_bin(&bin[..bin.len() / 2], &DecodeLimits::default()).is_err());

        // Tight limits fail closed
        let tiny = DecodeLimits {
            max_strings: 5,
            ..DecodeLimits::default()
        };
        assert!(decode_wire_bin(&bin, &tiny).is_err());
    }

    #[test]
    fn zbw1_v1_header_version_and_abi_epoch_freeze_gate() {
        assert_eq!(ZBW1_MAGIC, *b"ZBW1");
        assert_eq!(ZBW1_FORMAT_VERSION, 1);
        assert_eq!(ZBW1_ABI_EPOCH, 1);

        let raw = include_bytes!(concat!(env!("OUT_DIR"), "/core.zbw1"));
        assert!(is_zbw1(raw));

        // Mutating format_version (bytes 4..6) to 0 or 2 must fail closed.
        for bad_ver in [0u16, 2u16] {
            let mut mutated = raw.to_vec();
            mutated[4..6].copy_from_slice(&bad_ver.to_le_bytes());
            assert!(
                decode_wire_bin(&mutated, &DecodeLimits::default()).is_err(),
                "ZBW1 must reject unsupported format_version {bad_ver}"
            );
        }

        // Mutating abi_epoch (bytes 8..12) to 0 or 2 must fail closed.
        for bad_epoch in [0u32, 2u32] {
            let mut mutated = raw.to_vec();
            mutated[8..12].copy_from_slice(&bad_epoch.to_le_bytes());
            assert!(
                decode_wire_bin(&mutated, &DecodeLimits::default()).is_err(),
                "ZBW1 must reject unsupported abi_epoch {bad_epoch}"
            );
        }

        // Unknown header flag bit must fail closed.
        let mut bad_flags = raw.to_vec();
        bad_flags[6..8].copy_from_slice(&(1u16 << 15).to_le_bytes());
        assert!(
            decode_wire_bin(&bad_flags, &DecodeLimits::default()).is_err(),
            "ZBW1 must reject unknown header flag bits"
        );
    }

    #[test]
    fn rejects_oversized_function_code_len_before_prealloc() {
        // Minimal ZBW1 container with 1 function claiming code_len = 1_000_000
        // against a 1-byte bytecode section: must fail closed before Vec::with_capacity.
        let mut strings = Vec::new();
        write_uleb(&mut strings, 1);
        write_uleb(&mut strings, 1);
        strings.extend_from_slice(b"m");

        let mut consts = Vec::new();
        write_uleb(&mut consts, 0);

        let mut proto = Vec::new();
        write_uleb(&mut proto, 1); // fn_count = 1
        write_opt_usize(&mut proto, None); // name
        write_uleb(&mut proto, 0); // param_count = 0
        write_opt_usize(&mut proto, None); // rest
        write_uleb(&mut proto, 0); // state_locals = 0
        write_uleb(&mut proto, 0); // locals = 0
        write_uleb(&mut proto, 0); // captures = 0
        write_uleb(&mut proto, 0); // code_offset = 0
        write_uleb(&mut proto, 1_000_000); // code_len >> bytecode.len()
        write_opt_usize(&mut proto, None); // doc
        write_opt_usize(&mut proto, None); // doc_format

        let bytecode = vec![0u8]; // 1 byte only

        let mut meta = Vec::new();
        meta.extend_from_slice(&1u32.to_le_bytes()); // version
        write_uleb(&mut meta, 0); // name = "m"
        write_uleb(&mut meta, 0); // entry
        write_opt_usize(&mut meta, None); // entry_name
        write_opt_usize(&mut meta, None); // source

        let sections: [(u16, &[u8]); 5] = [
            (SEC_STRING_POOL, &strings),
            (SEC_CONST_POOL, &consts),
            (SEC_PROTO_TABLE, &proto),
            (SEC_BYTECODE, &bytecode),
            (SEC_MODULE_META, &meta),
        ];

        let mut buf = Vec::new();
        buf.extend_from_slice(&ZBW1_MAGIC);
        buf.extend_from_slice(&ZBW1_FORMAT_VERSION.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes()); // flags
        buf.extend_from_slice(&ZBW1_ABI_EPOCH.to_le_bytes());
        buf.extend_from_slice(&(sections.len() as u32).to_le_bytes());

        let mut offset = (16 + sections.len() * 12) as u32;
        for &(sid, data) in &sections {
            buf.extend_from_slice(&sid.to_le_bytes());
            buf.extend_from_slice(&0u16.to_le_bytes());
            buf.extend_from_slice(&offset.to_le_bytes());
            buf.extend_from_slice(&(data.len() as u32).to_le_bytes());
            offset += data.len() as u32;
        }
        for &(_, data) in &sections {
            buf.extend_from_slice(data);
        }

        let err = match decode_wire_bin(&buf, &DecodeLimits::default()) {
            Ok(_) => panic!("expected oversized code_len to fail closed"),
            Err(e) => e,
        };
        let msg = format!("{err}");
        assert!(
            msg.contains("bytecode"),
            "expected fail-closed bytecode budget/EOF error, got: {msg}"
        );
    }

    #[cfg(feature = "json")]
    #[test]
    #[ignore]
    fn rebuild_stdlib_artifacts() {
        let ctx = crate::bootstrap::language_context(crate::bootstrap::ModuleRoots::empty())
            .expect("bootstrap context");
        let manifest_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        // Seed freshly-migrated pure-Zio stdlib definitions from source so
        // compiling core.zio/hof.zio works even when a builtin just moved out of Rust.
        for seed in ["core", "hof"] {
            let t0 = std::time::Instant::now();
            let seed_src = std::fs::read_to_string(
                manifest_dir.join("assets/std").join(format!("{seed}.zio")),
            )
            .expect("read seed zio source");
            crate::bootstrap::eval_source(&ctx, &format!("seed-{seed}.zio"), &seed_src)
                .unwrap_or_else(|e| panic!("seed {seed}.zio: {e}"));
            eprintln!("seeded {seed}.zio in {:?}", t0.elapsed());
        }
        for name in ["core", "hof"] {
            let t0 = std::time::Instant::now();
            let src_path = manifest_dir.join("assets/std").join(format!("{name}.zio"));
            let src = std::fs::read_to_string(&src_path).expect("read zio source");
            let wire_val = crate::vm::loader::compile_source(&ctx, &format!("{name}.zio"), &src)
                .unwrap_or_else(|e| panic!("compile {name}.zio: {e}"));
            eprintln!("compiled {name}.zio in {:?}", t0.elapsed());
            let wire_json = crate::vm::loader::serialize_module(&wire_val)
                .unwrap_or_else(|e| panic!("serialize {name}.wire.json: {e}"));
            let zbw1 = crate::vm::loader::serialize_module_bin(&wire_val)
                .unwrap_or_else(|e| panic!("serialize {name}.zbw1: {e}"));
            // Base64 encode wrapped at 76 columns
            const TABLE: &[u8; 64] =
                b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
            let mut b64 = String::with_capacity(zbw1.len() * 4 / 3 + zbw1.len() / 50 + 8);
            let mut col = 0usize;
            let mut push_ch = |c: u8| {
                b64.push(c as char);
                col += 1;
                if col == 76 {
                    b64.push('\n');
                    col = 0;
                }
            };
            for chunk in zbw1.chunks(3) {
                let b0 = chunk[0] as u32;
                let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
                let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
                let n = (b0 << 16) | (b1 << 8) | b2;
                push_ch(TABLE[((n >> 18) & 63) as usize]);
                push_ch(TABLE[((n >> 12) & 63) as usize]);
                if chunk.len() > 1 {
                    push_ch(TABLE[((n >> 6) & 63) as usize]);
                } else {
                    push_ch(b'=');
                }
                if chunk.len() > 2 {
                    push_ch(TABLE[(n & 63) as usize]);
                } else {
                    push_ch(b'=');
                }
            }
            if col > 0 {
                b64.push('\n');
            }
            std::fs::write(
                manifest_dir
                    .join("assets/std")
                    .join(format!("{name}.wire.json")),
                &wire_json,
            )
            .expect("write wire.json");
            std::fs::write(
                manifest_dir
                    .join("assets/std")
                    .join(format!("{name}.zbw1.b64")),
                &b64,
            )
            .expect("write zbw1.b64");
            eprintln!(
                "Rebuilt {name}: json={} B, zbw1={} B",
                wire_json.len(),
                zbw1.len()
            );
        }
    }

    /// Generate `langs/core/assets/compiler/compiler.zbw1.b64` via the
    /// Stage-0 -> Stage-1 -> Stage-2 self-hosting pipeline.
    ///
    /// Run locally in release mode:
    /// `cargo test --release -p zio-core --lib rebuild_compiler_artifact -- --ignored --nocapture`
    ///
    /// Once generated, subsequent builds automatically detect the file in
    /// `build.rs` (`cfg(has_compiler_zbw1)`) and boot the compiled bytecode
    /// compiler directly.
    #[test]
    #[ignore]
    fn rebuild_compiler_artifact() {
        let ctx = crate::bootstrap::language_context(crate::bootstrap::ModuleRoots::empty())
            .expect("bootstrap context");
        let build = crate::vm::loader::self_build(&ctx).expect("self_build fixed point");
        let zbw1 =
            crate::vm::loader::serialize_module_bin(build.modules.last().expect("stage2 module"))
                .expect("serialize stage2 compiler ZBW1");
        const TABLE: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut b64 = String::with_capacity(zbw1.len() * 4 / 3 + zbw1.len() / 50 + 8);
        let mut col = 0usize;
        let mut push_ch = |c: u8| {
            b64.push(c as char);
            col += 1;
            if col == 76 {
                b64.push('\n');
                col = 0;
            }
        };
        for chunk in zbw1.chunks(3) {
            let b0 = chunk[0] as u32;
            let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
            let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
            let n = (b0 << 16) | (b1 << 8) | b2;
            push_ch(TABLE[((n >> 18) & 63) as usize]);
            push_ch(TABLE[((n >> 12) & 63) as usize]);
            if chunk.len() > 1 {
                push_ch(TABLE[((n >> 6) & 63) as usize]);
            } else {
                push_ch(b'=');
            }
            if chunk.len() > 2 {
                push_ch(TABLE[(n & 63) as usize]);
            } else {
                push_ch(b'=');
            }
        }
        if col > 0 {
            b64.push('\n');
        }
        let manifest_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let out_dir = manifest_dir.join("assets/compiler");
        std::fs::create_dir_all(&out_dir).expect("create assets/compiler");
        let out_path = out_dir.join("compiler.zbw1.b64");
        std::fs::write(&out_path, &b64).expect("write compiler.zbw1.b64");
        eprintln!(
            "Rebuilt {} (zbw1={} B, b64={} B)",
            out_path.display(),
            zbw1.len(),
            b64.len()
        );
    }
}

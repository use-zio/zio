//! Byte buffers, read-only views, scoped builders, and fixed/varint codecs (Edition 1 + ADR-027).

use std::sync::Arc;

use num_traits::ToPrimitive;

use crate::context::EvalEngine;
use crate::env::Env;
use crate::error::EvalError;
use crate::gc::Gc;
use crate::value::{
    ByteBuilderCell, ByteElemType, ByteEndian, ByteSource, ByteView, NativeFn, NativeMetadata,
    Value,
};

/// Default upper bound when `with-buffer` is opened without an explicit `:capacity` limit.
const DEFAULT_BUILDER_MAX_BYTES: usize = 64 * 1024 * 1024;

// ── Registration metadata ────────────────────────────────────────────

static BYTES_META: NativeMetadata = NativeMetadata {
    params: &["spec"],
    rest: None,
    doc: "(bytes spec) — 构造一个可变字节缓冲区。
spec 为非负整数 n 时得到 n 个零字节；为字符串时得到其 UTF-8 字节；
为列表或向量时逐元素取字节（每个元素必须是整数，按 u8 截断）。
其他类型按类型拒绝。

  (bytes 3)
  ;; => 3 字节的零缓冲区
  (bytes \"hi\")
  ;; => 含 104 105 的缓冲区",
    category: "buffer",
};

static BUFFER_LENGTH_META: NativeMetadata = NativeMetadata {
    params: &["buf"],
    rest: None,
    doc: "(buffer-length buf) — 返回缓冲区 buf 的字节长度。
第一个参数必须是缓冲区。

  (buffer-length (bytes \"hi\"))
  ;; => 2",
    category: "buffer",
};

static BUFFER_GET_META: NativeMetadata = NativeMetadata {
    params: &["buf", "idx"],
    rest: None,
    doc: "(buffer-get buf idx) — 返回缓冲区 buf 中下标 idx 处的字节（0-255 的整数）。
idx 必须是整数；越界是带长度信息的错误。

  (buffer-get (bytes \"hi\") 0)
  ;; => 104",
    category: "buffer",
};

static BUFFER_SET_META: NativeMetadata = NativeMetadata {
    params: &["buf", "idx", "val"],
    rest: None,
    doc: "(buffer-set! buf idx val) — 原地修改缓冲区 buf 中下标 idx 处的字节为 val，返回 nil。
idx 与 val 都必须是整数，val 按 u8 截断；越界是带长度信息的错误。

  (buffer-set! buf 0 65)
  ;; => nil（buf 首字节变为 65）",
    category: "buffer",
};

static BUFFER_TO_STRING_META: NativeMetadata = NativeMetadata {
    params: &["buf"],
    rest: None,
    doc: "(buffer->string buf) — 把缓冲区 buf 按 UTF-8 解码为字符串。
缓冲区内容不是合法 UTF-8 时类型化拒绝，不静默替换字节。

  (buffer->string (bytes \"hi\"))
  ;; => \"hi\"",
    category: "buffer",
};

static SIZE_META: NativeMetadata = NativeMetadata {
    params: &["b"],
    rest: None,
    doc: "(size b) — 返回字节容器、只读视图或构建区中当前可访问的已初始化字节数。
若视图或构建区已被吊销，立即报错。

  (size (bytes [1 2 3 4]))
  ;; => 4",
    category: "buffer",
};

static CAPACITY_META: NativeMetadata = NativeMetadata {
    params: &["out"],
    rest: None,
    doc: "(capacity out) — 返回字节构建区 out 当前可容纳的总字节容量。
若构建区已被吊销，立即报错。

  (with-buffer [out :capacity 8] (capacity out))",
    category: "buffer",
};

static VIEW_META: NativeMetadata = NativeMetadata {
    params: &["b"],
    rest: Some("opts"),
    doc: "(view b :start i :end j :as fmt :endian e) — 构造共享底层存储的只读字节视图。
范围 [start, end) 按字节计，默认覆盖全部可访问字节；:as 默认 :u8，:endian 默认 :little。
越界或字节长度不能整除元素宽度时拒绝。

  (count (view (bytes [2 0 65 66]) :as :u16))
  ;; => 2",
    category: "buffer",
};

static COPY_META: NativeMetadata = NativeMetadata {
    params: &["b"],
    rest: None,
    doc: "(copy b) — 复制字节源或视图的全部原始字节，返回独立的可变 Buffer。
源后续修改或关闭不影响副本。

  (buffer-get (copy (view (bytes [1 2 3]) :start 1 :end 3)) 0)
  ;; => 2",
    category: "buffer",
};

static COPY_BANG_META: NativeMetadata = NativeMetadata {
    params: &["dst", "at", "src", "start", "end"],
    rest: None,
    doc: "(copy! dst at src start end) — 将 src 的 [start, end) 字节复制到 dst 的偏移 at 处，返回写入字节数。
支持重叠复制（memmove 语义）；只读目标或越界在写前拒绝，不产生部分写入。

  (copy! b 1 (view b :start 0 :end 3) 0 3)
  ;; => 3",
    category: "buffer",
};

static FILL_BANG_META: NativeMetadata = NativeMetadata {
    params: &["dst", "start", "end", "byte"],
    rest: None,
    doc: "(fill! dst start end byte) — 用 0..255 的整数 byte 填充 dst 的 [start, end) 字节区间，返回写入字节数。
越界、只读或非法字节值在写前拒绝，不产生部分写入。

  (fill! b 0 1 0)
  ;; => 1",
    category: "buffer",
};

static APPEND_BANG_META: NativeMetadata = NativeMetadata {
    params: &["out", "src"],
    rest: None,
    doc: "(append! out src) — 向构建区 out 末尾追加 src 的原始字节，返回追加字节数。
超过容量上限或已吊销时在写前拒绝。

  (append! out (bytes [1 2]))
  ;; => 2",
    category: "buffer",
};

static DECODE_META: NativeMetadata = NativeMetadata {
    params: &["input", "format", "pos"],
    rest: Some("opts"),
    doc: "(decode input format pos :endian e) — 从字节偏移 pos 解码指定格式字段，返回多值 (values value next)。
支持 :u8/:i8/:u16/:i16/:u32/:i32/:u64/:i64/:f32/:f64 以及 :leb128-unsigned/:zigzag-leb128。
定宽默认小端，变长格式拒绝指定 :endian。

  (multiple-value-bind (v next) (decode (bytes [2 0]) :u16 0) [v next])
  ;; => [2 2]",
    category: "buffer",
};

static ENCODE_BANG_META: NativeMetadata = NativeMetadata {
    params: &["out", "format", "value"],
    rest: Some("opts"),
    doc: "(encode! out format value :at pos :endian e) — 按格式向 out 追加或定点回填字段，返回下一字节位置。
回填 (:at pos) 不改变已写长度；变长格式禁止 :at 与 :endian。
值域越界、容量不足或区间越界在写前拒绝。

  (encode! out :u16 2 :at 0)
  ;; => 2",
    category: "buffer",
};

static INDEX_OF_META: NativeMetadata = NativeMetadata {
    params: &["b", "needle"],
    rest: Some("opts"),
    doc: "(index-of b needle :start i :end j) — 在 [start, end) 内查找 needle 的首次出现，返回相对 b 的字节偏移或 nil。
空 needle 命中 start。

  (index-of (bytes [1 2 3 4]) (bytes [2 3]))
  ;; => 1",
    category: "buffer",
};

static CHECKSUM_META: NativeMetadata = NativeMetadata {
    params: &["b", "algo"],
    rest: Some("opts"),
    doc: "(checksum b :crc32c :start i :end j) — 计算 [start, end) 区间的无符号 32 位校验和，空区间为 0。

  (checksum (bytes \"123456789\") :crc32c)
  ;; => 3808858755",
    category: "buffer",
};

static BUILDER_NEW_META: NativeMetadata = NativeMetadata {
    params: &[],
    rest: Some("opts"),
    doc: "(byte-builder--new capacity?) — 内部构建区分配辅助，供 with-buffer 宏展开使用。",
    category: "buffer",
};

static BUILDER_FINISH_META: NativeMetadata = NativeMetadata {
    params: &["out"],
    rest: None,
    doc: "(byte-builder--finish! out) — 内部构建区冻结并发布不可变字节辅助，供 with-buffer 宏展开使用。",
    category: "buffer",
};

static BUILDER_REVOKE_META: NativeMetadata = NativeMetadata {
    params: &["out"],
    rest: None,
    doc: "(byte-builder--revoke! out) — 内部构建区幂等吊销辅助，供 with-buffer 宏退出清理使用。",
    category: "buffer",
};

// ── Format & parsing helpers ─────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CodecFormat {
    Fixed(ByteElemType),
    Uleb128,
    ZigZagLeb128,
}

fn parse_elem_type(val: &Value) -> Result<ByteElemType, EvalError> {
    let kw = match val {
        Value::Keyword(k) => k.as_str(),
        other => return Err(EvalError::type_error("format keyword", other.value_type())),
    };
    match kw {
        "u8" => Ok(ByteElemType::U8),
        "i8" => Ok(ByteElemType::I8),
        "u16" => Ok(ByteElemType::U16),
        "i16" => Ok(ByteElemType::I16),
        "u32" => Ok(ByteElemType::U32),
        "i32" => Ok(ByteElemType::I32),
        "u64" => Ok(ByteElemType::U64),
        "i64" => Ok(ByteElemType::I64),
        "f32" => Ok(ByteElemType::F32),
        "f64" => Ok(ByteElemType::F64),
        "leb128-unsigned" | "zigzag-leb128" => Err(EvalError::custom(format!(
            "invalid-format: variable-length format :{kw} is not allowed in fixed-width view"
        ))),
        other => Err(EvalError::custom(format!(
            "invalid-format: unknown byte element format :{other}"
        ))),
    }
}

fn parse_codec_format(val: &Value) -> Result<CodecFormat, EvalError> {
    let kw = match val {
        Value::Keyword(k) => k.as_str(),
        other => return Err(EvalError::type_error("format keyword", other.value_type())),
    };
    match kw {
        "u8" => Ok(CodecFormat::Fixed(ByteElemType::U8)),
        "i8" => Ok(CodecFormat::Fixed(ByteElemType::I8)),
        "u16" => Ok(CodecFormat::Fixed(ByteElemType::U16)),
        "i16" => Ok(CodecFormat::Fixed(ByteElemType::I16)),
        "u32" => Ok(CodecFormat::Fixed(ByteElemType::U32)),
        "i32" => Ok(CodecFormat::Fixed(ByteElemType::I32)),
        "u64" => Ok(CodecFormat::Fixed(ByteElemType::U64)),
        "i64" => Ok(CodecFormat::Fixed(ByteElemType::I64)),
        "f32" => Ok(CodecFormat::Fixed(ByteElemType::F32)),
        "f64" => Ok(CodecFormat::Fixed(ByteElemType::F64)),
        "leb128-unsigned" => Ok(CodecFormat::Uleb128),
        "zigzag-leb128" => Ok(CodecFormat::ZigZagLeb128),
        other => Err(EvalError::custom(format!(
            "invalid-format: unknown codec format :{other}"
        ))),
    }
}

fn parse_endian(val: &Value) -> Result<ByteEndian, EvalError> {
    match val {
        Value::Keyword(k) if k.as_str() == "little" => Ok(ByteEndian::Little),
        Value::Keyword(k) if k.as_str() == "big" => Ok(ByteEndian::Big),
        Value::Keyword(k) => Err(EvalError::custom(format!(
            "invalid-endian: expected :little or :big, got :{k}"
        ))),
        other => Err(EvalError::type_error(
            "endian keyword (:little or :big)",
            other.value_type(),
        )),
    }
}

fn parse_nonneg_usize(val: &Value, label: &str) -> Result<usize, EvalError> {
    match val {
        Value::Integer(i) if *i >= 0 => usize::try_from(*i)
            .map_err(|_| EvalError::custom(format!("invalid-index: {label} exceeds usize range"))),
        Value::Integer(i) => Err(EvalError::custom(format!(
            "invalid-index: {label} must be non-negative, got {i}"
        ))),
        other => Err(EvalError::type_error(
            "non-negative integer",
            other.value_type(),
        )),
    }
}

fn parse_exact_u64(val: &Value, fmt_name: &str) -> Result<u64, EvalError> {
    match val {
        Value::Integer(i) if *i >= 0 => Ok(*i as u64),
        Value::Integer(i) => Err(EvalError::custom(format!(
            "out-of-range: {i} is out of range for :{fmt_name}"
        ))),
        Value::BigInt(b) => b.as_ref().to_u64().ok_or_else(|| {
            EvalError::custom(format!("out-of-range: {b} is out of range for :{fmt_name}"))
        }),
        other => Err(EvalError::type_error("exact integer", other.value_type())),
    }
}

fn parse_exact_i64(val: &Value, fmt_name: &str) -> Result<i64, EvalError> {
    match val {
        Value::Integer(i) => Ok(*i),
        Value::BigInt(b) => b.as_ref().to_i64().ok_or_else(|| {
            EvalError::custom(format!("out-of-range: {b} is out of range for :{fmt_name}"))
        }),
        other => Err(EvalError::type_error("exact integer", other.value_type())),
    }
}

fn u64_to_value(v: u64) -> Value {
    if v <= i64::MAX as u64 {
        Value::Integer(v as i64)
    } else {
        Value::BigInt(Arc::new(num_bigint::BigInt::from(v)))
    }
}

fn decode_fixed_slice(bytes: &[u8], elem_type: ByteElemType, endian: ByteEndian) -> Value {
    match (elem_type, endian) {
        (ByteElemType::U8, _) => Value::Integer(bytes[0] as i64),
        (ByteElemType::I8, _) => Value::Integer((bytes[0] as i8) as i64),
        (ByteElemType::U16, ByteEndian::Little) => {
            Value::Integer(u16::from_le_bytes([bytes[0], bytes[1]]) as i64)
        }
        (ByteElemType::U16, ByteEndian::Big) => {
            Value::Integer(u16::from_be_bytes([bytes[0], bytes[1]]) as i64)
        }
        (ByteElemType::I16, ByteEndian::Little) => {
            Value::Integer(i16::from_le_bytes([bytes[0], bytes[1]]) as i64)
        }
        (ByteElemType::I16, ByteEndian::Big) => {
            Value::Integer(i16::from_be_bytes([bytes[0], bytes[1]]) as i64)
        }
        (ByteElemType::U32, ByteEndian::Little) => {
            Value::Integer(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as i64)
        }
        (ByteElemType::U32, ByteEndian::Big) => {
            Value::Integer(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as i64)
        }
        (ByteElemType::I32, ByteEndian::Little) => {
            Value::Integer(i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as i64)
        }
        (ByteElemType::I32, ByteEndian::Big) => {
            Value::Integer(i32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as i64)
        }
        (ByteElemType::U64, ByteEndian::Little) => {
            u64_to_value(u64::from_le_bytes(bytes[..8].try_into().unwrap()))
        }
        (ByteElemType::U64, ByteEndian::Big) => {
            u64_to_value(u64::from_be_bytes(bytes[..8].try_into().unwrap()))
        }
        (ByteElemType::I64, ByteEndian::Little) => {
            Value::Integer(i64::from_le_bytes(bytes[..8].try_into().unwrap()))
        }
        (ByteElemType::I64, ByteEndian::Big) => {
            Value::Integer(i64::from_be_bytes(bytes[..8].try_into().unwrap()))
        }
        (ByteElemType::F32, ByteEndian::Little) => {
            Value::Float(f32::from_le_bytes(bytes[..4].try_into().unwrap()) as f64)
        }
        (ByteElemType::F32, ByteEndian::Big) => {
            Value::Float(f32::from_be_bytes(bytes[..4].try_into().unwrap()) as f64)
        }
        (ByteElemType::F64, ByteEndian::Little) => {
            Value::Float(f64::from_le_bytes(bytes[..8].try_into().unwrap()))
        }
        (ByteElemType::F64, ByteEndian::Big) => {
            Value::Float(f64::from_be_bytes(bytes[..8].try_into().unwrap()))
        }
    }
}

fn encode_fixed_value(
    val: &Value,
    elem_type: ByteElemType,
    endian: ByteEndian,
    out: &mut Vec<u8>,
) -> Result<(), EvalError> {
    match elem_type {
        ByteElemType::U8 => {
            let v = parse_exact_u64(val, "u8")?;
            let b = u8::try_from(v)
                .map_err(|_| EvalError::custom(format!("out-of-range: {v} exceeds :u8")))?;
            out.push(b);
        }
        ByteElemType::I8 => {
            let v = parse_exact_i64(val, "i8")?;
            let b = i8::try_from(v)
                .map_err(|_| EvalError::custom(format!("out-of-range: {v} exceeds :i8")))?;
            out.push(b as u8);
        }
        ByteElemType::U16 => {
            let v = parse_exact_u64(val, "u16")?;
            let n = u16::try_from(v)
                .map_err(|_| EvalError::custom(format!("out-of-range: {v} exceeds :u16")))?;
            let bytes = match endian {
                ByteEndian::Little => n.to_le_bytes(),
                ByteEndian::Big => n.to_be_bytes(),
            };
            out.extend_from_slice(&bytes);
        }
        ByteElemType::I16 => {
            let v = parse_exact_i64(val, "i16")?;
            let n = i16::try_from(v)
                .map_err(|_| EvalError::custom(format!("out-of-range: {v} exceeds :i16")))?;
            let bytes = match endian {
                ByteEndian::Little => n.to_le_bytes(),
                ByteEndian::Big => n.to_be_bytes(),
            };
            out.extend_from_slice(&bytes);
        }
        ByteElemType::U32 => {
            let v = parse_exact_u64(val, "u32")?;
            let n = u32::try_from(v)
                .map_err(|_| EvalError::custom(format!("out-of-range: {v} exceeds :u32")))?;
            let bytes = match endian {
                ByteEndian::Little => n.to_le_bytes(),
                ByteEndian::Big => n.to_be_bytes(),
            };
            out.extend_from_slice(&bytes);
        }
        ByteElemType::I32 => {
            let v = parse_exact_i64(val, "i32")?;
            let n = i32::try_from(v)
                .map_err(|_| EvalError::custom(format!("out-of-range: {v} exceeds :i32")))?;
            let bytes = match endian {
                ByteEndian::Little => n.to_le_bytes(),
                ByteEndian::Big => n.to_be_bytes(),
            };
            out.extend_from_slice(&bytes);
        }
        ByteElemType::U64 => {
            let v = parse_exact_u64(val, "u64")?;
            let bytes = match endian {
                ByteEndian::Little => v.to_le_bytes(),
                ByteEndian::Big => v.to_be_bytes(),
            };
            out.extend_from_slice(&bytes);
        }
        ByteElemType::I64 => {
            let v = parse_exact_i64(val, "i64")?;
            let bytes = match endian {
                ByteEndian::Little => v.to_le_bytes(),
                ByteEndian::Big => v.to_be_bytes(),
            };
            out.extend_from_slice(&bytes);
        }
        ByteElemType::F32 => {
            let f = match val {
                Value::Float(x) => *x as f32,
                Value::Integer(i) => *i as f32,
                other => {
                    return Err(EvalError::type_error(
                        "float or integer",
                        other.value_type(),
                    ));
                }
            };
            let bytes = match endian {
                ByteEndian::Little => f.to_le_bytes(),
                ByteEndian::Big => f.to_be_bytes(),
            };
            out.extend_from_slice(&bytes);
        }
        ByteElemType::F64 => {
            let f = match val {
                Value::Float(x) => *x,
                Value::Integer(i) => *i as f64,
                other => {
                    return Err(EvalError::type_error(
                        "float or integer",
                        other.value_type(),
                    ));
                }
            };
            let bytes = match endian {
                ByteEndian::Little => f.to_le_bytes(),
                ByteEndian::Big => f.to_be_bytes(),
            };
            out.extend_from_slice(&bytes);
        }
    }
    Ok(())
}

/// Run a closure with a read-only borrow of the accessible byte slice of any byte-bearing value.
/// Checks builder revocation BEFORE granting access.
fn with_readable_bytes<R>(
    val: &Value,
    f: impl FnOnce(&[u8]) -> Result<R, EvalError>,
) -> Result<R, EvalError> {
    match val {
        Value::Buffer(b) => {
            let lock = b.lock();
            f(&lock)
        }
        Value::Bytes(b) => f(b.as_slice()),
        Value::ByteBuilder(cell) => {
            let st = cell.inner.lock();
            if st.revoked {
                return Err(EvalError::custom(
                    "revoked-resource: byte-builder has been revoked",
                ));
            }
            f(&st.data)
        }
        Value::ByteView(view) => with_view_bytes(view, f),
        other => Err(EvalError::type_error(
            "bytes, buffer, byte-view, or byte-builder",
            other.value_type(),
        )),
    }
}

fn with_view_bytes<R>(
    view: &ByteView,
    f: impl FnOnce(&[u8]) -> Result<R, EvalError>,
) -> Result<R, EvalError> {
    match &view.source {
        ByteSource::MutableBuffer(b) => {
            let lock = b.lock();
            if view.byte_end > lock.len() {
                return Err(EvalError::custom(format!(
                    "revoked-resource: byte-view range [{}..{}) exceeds backing length {}",
                    view.byte_start,
                    view.byte_end,
                    lock.len()
                )));
            }
            f(&lock[view.byte_start..view.byte_end])
        }
        ByteSource::ImmutableBytes(b) => {
            if view.byte_end > b.len() {
                return Err(EvalError::custom(format!(
                    "revoked-resource: byte-view range [{}..{}) exceeds backing length {}",
                    view.byte_start,
                    view.byte_end,
                    b.len()
                )));
            }
            f(&b[view.byte_start..view.byte_end])
        }
        ByteSource::Builder(cell) => {
            let st = cell.inner.lock();
            if st.revoked {
                return Err(EvalError::custom(
                    "revoked-resource: byte-view source builder has been revoked",
                ));
            }
            if view.byte_end > st.data.len() {
                return Err(EvalError::custom(format!(
                    "revoked-resource: byte-view range [{}..{}) exceeds backing length {}",
                    view.byte_start,
                    view.byte_end,
                    st.data.len()
                )));
            }
            f(&st.data[view.byte_start..view.byte_end])
        }
        ByteSource::SharedLease(lease) => {
            if lease.revoked.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(EvalError::custom(
                    "revoked-resource: shared-memory lease has been revoked",
                ));
            }
            match &lease.backing {
                ByteSource::MutableBuffer(b) => {
                    let lock = b.lock();
                    if view.byte_end > lock.len() {
                        return Err(EvalError::custom(format!(
                            "revoked-resource: shared-lease view range [{}..{}) exceeds backing length {}",
                            view.byte_start,
                            view.byte_end,
                            lock.len()
                        )));
                    }
                    f(&lock[view.byte_start..view.byte_end])
                }
                ByteSource::ImmutableBytes(b) => {
                    if view.byte_end > b.len() {
                        return Err(EvalError::custom(format!(
                            "revoked-resource: shared-lease view range [{}..{}) exceeds backing length {}",
                            view.byte_start,
                            view.byte_end,
                            b.len()
                        )));
                    }
                    f(&b[view.byte_start..view.byte_end])
                }
                ByteSource::Builder(cell) => {
                    let st = cell.inner.lock();
                    if st.revoked {
                        return Err(EvalError::custom(
                            "revoked-resource: shared-lease builder backing was revoked",
                        ));
                    }
                    if view.byte_end > st.data.len() {
                        return Err(EvalError::custom(format!(
                            "revoked-resource: shared-lease view range [{}..{}) exceeds backing length {}",
                            view.byte_start,
                            view.byte_end,
                            st.data.len()
                        )));
                    }
                    f(&st.data[view.byte_start..view.byte_end])
                }
                _ => Err(EvalError::custom(
                    "revoked-resource: invalid shared-lease backing",
                )),
            }
        }
    }
}

/// Public helper for `collections::count_fn` on `Value::ByteView`.
pub fn byte_view_count(view: &ByteView) -> Result<i64, EvalError> {
    with_view_bytes(view, |_| Ok(view.elem_count() as i64))
}

/// Public helper for `collections::get_fn` on `Value::ByteView`.
pub fn byte_view_get(
    view: &ByteView,
    key: &Value,
    default: Option<&Value>,
) -> Result<Value, EvalError> {
    with_view_bytes(view, |slice| {
        let idx = parse_nonneg_usize(key, "index")?;
        let count = view.elem_count();
        if idx < count {
            let width = view.elem_type.width();
            let offset = idx * width;
            Ok(decode_fixed_slice(
                &slice[offset..offset + width],
                view.elem_type,
                view.endian,
            ))
        } else if let Some(d) = default {
            Ok(d.clone())
        } else {
            Err(EvalError::index_out_of_bounds(idx, count))
        }
    })
}

/// Parse optional `:start` and `:end` keyword arguments over a slice of length `total`.
fn parse_start_end_opts(opts: &[Value], total: usize) -> Result<(usize, usize), EvalError> {
    if !opts.len().is_multiple_of(2) {
        return Err(EvalError::custom(
            "invalid-option: keyword options must be key-value pairs",
        ));
    }
    let mut start: Option<usize> = None;
    let mut end: Option<usize> = None;
    let mut i = 0;
    while i < opts.len() {
        let key = match &opts[i] {
            Value::Keyword(k) => k.as_str(),
            other => return Err(EvalError::type_error("option keyword", other.value_type())),
        };
        let val = &opts[i + 1];
        match key {
            "start" => {
                if start.is_some() {
                    return Err(EvalError::custom("invalid-option: duplicate :start"));
                }
                start = Some(parse_nonneg_usize(val, ":start")?);
            }
            "end" => {
                if end.is_some() {
                    return Err(EvalError::custom("invalid-option: duplicate :end"));
                }
                end = Some(parse_nonneg_usize(val, ":end")?);
            }
            other => {
                return Err(EvalError::custom(format!(
                    "invalid-option: unknown option :{other}"
                )));
            }
        }
        i += 2;
    }
    let s = start.unwrap_or(0);
    let e = end.unwrap_or(total);
    if s > e || e > total {
        return Err(EvalError::custom(format!(
            "out-of-bounds: byte range [{s}..{e}) is outside [0..{total})"
        )));
    }
    Ok((s, e))
}

// ── Edition 1 buffer builtins ────────────────────────────────────────

pub fn bytes_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let data = match &args[0] {
        Value::Integer(n) => vec![0u8; (*n).max(0) as usize],
        Value::String(s) => s.as_bytes().to_vec(),
        seq if seq.seq_items().is_some() => {
            let vec = seq.seq_items().unwrap();
            let mut buf = Vec::with_capacity(vec.len());
            for item in vec.iter() {
                match item {
                    Value::Integer(b) => buf.push(*b as u8),
                    other => return Err(EvalError::type_error("byte integer", other.value_type())),
                }
            }
            buf
        }
        other => {
            return Err(EvalError::type_error(
                "size, list, or string",
                other.value_type(),
            ));
        }
    };
    Ok(Value::Buffer(Arc::new(parking_lot::Mutex::new(data))))
}

pub fn buffer_length_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    match &args[0] {
        Value::Buffer(b) => Ok(Value::Integer(b.lock().len() as i64)),
        other => Err(EvalError::type_error("buffer", other.value_type())),
    }
}

pub fn buffer_get_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let buf = match &args[0] {
        Value::Buffer(b) => b,
        other => return Err(EvalError::type_error("buffer", other.value_type())),
    };
    let idx = match &args[1] {
        Value::Integer(i) => *i as usize,
        other => return Err(EvalError::type_error("integer index", other.value_type())),
    };
    let lock = buf.lock();
    if idx < lock.len() {
        Ok(Value::Integer(lock[idx] as i64))
    } else {
        Err(EvalError::custom(format!(
            "buffer index out of bounds: {idx} (len {})",
            lock.len()
        )))
    }
}

pub fn buffer_set_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 3 {
        return Err(EvalError::wrong_arg_count(3, args.len()));
    }
    let buf = match &args[0] {
        Value::Buffer(b) => b,
        other => return Err(EvalError::type_error("buffer", other.value_type())),
    };
    let idx = match &args[1] {
        Value::Integer(i) => *i as usize,
        other => return Err(EvalError::type_error("integer index", other.value_type())),
    };
    let val = match &args[2] {
        Value::Integer(b) => *b as u8,
        other => return Err(EvalError::type_error("byte integer", other.value_type())),
    };
    let mut lock = buf.lock();
    if idx < lock.len() {
        lock[idx] = val;
        Ok(Value::Nil)
    } else {
        Err(EvalError::custom(format!(
            "buffer index out of bounds: {idx} (len {})",
            lock.len()
        )))
    }
}

pub fn buffer_to_string_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    with_readable_bytes(&args[0], |slice| match std::str::from_utf8(slice) {
        Ok(text) => Ok(Value::String((text.to_string()).into())),
        Err(_) => Err(EvalError::custom(
            "invalid-input: buffer is not valid UTF-8",
        )),
    })
}

// ── ADR-027 byte primitives ──────────────────────────────────────────

pub fn size_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    with_readable_bytes(&args[0], |slice| Ok(Value::Integer(slice.len() as i64)))
}

pub fn capacity_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let cell = match &args[0] {
        Value::ByteBuilder(b) => b,
        other => return Err(EvalError::type_error("byte-builder", other.value_type())),
    };
    let st = cell.inner.lock();
    if st.revoked {
        return Err(EvalError::custom(
            "revoked-resource: byte-builder has been revoked",
        ));
    }
    let cap = st.capacity_limit.unwrap_or_else(|| st.data.capacity());
    Ok(Value::Integer(cap as i64))
}

pub fn view_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.is_empty() {
        return Err(EvalError::wrong_arg_count_min(1, 0));
    }
    let opts = &args[1..];
    if !opts.len().is_multiple_of(2) {
        return Err(EvalError::custom(
            "invalid-option: view options must be key-value pairs",
        ));
    }

    let (source, base_offset, total_len) = match &args[0] {
        Value::Buffer(b) => {
            let len = b.lock().len();
            (ByteSource::MutableBuffer(b.clone()), 0usize, len)
        }
        Value::Bytes(b) => (ByteSource::ImmutableBytes(b.clone()), 0usize, b.len()),
        Value::ByteBuilder(cell) => {
            let st = cell.inner.lock();
            if st.revoked {
                return Err(EvalError::custom(
                    "revoked-resource: byte-builder has been revoked",
                ));
            }
            let len = st.data.len();
            (ByteSource::Builder(cell.clone()), 0usize, len)
        }
        Value::ByteView(v) => {
            with_view_bytes(v, |_| Ok(()))?;
            (v.source.clone(), v.byte_start, v.byte_len())
        }
        other => {
            return Err(EvalError::type_error(
                "bytes, buffer, byte-view, or byte-builder",
                other.value_type(),
            ));
        }
    };

    let mut start: Option<usize> = None;
    let mut end: Option<usize> = None;
    let mut elem_type: Option<ByteElemType> = None;
    let mut endian: Option<ByteEndian> = None;

    let mut i = 0;
    while i < opts.len() {
        let key = match &opts[i] {
            Value::Keyword(k) => k.as_str(),
            other => return Err(EvalError::type_error("option keyword", other.value_type())),
        };
        let val = &opts[i + 1];
        match key {
            "start" => {
                if start.is_some() {
                    return Err(EvalError::custom("invalid-option: duplicate :start"));
                }
                start = Some(parse_nonneg_usize(val, ":start")?);
            }
            "end" => {
                if end.is_some() {
                    return Err(EvalError::custom("invalid-option: duplicate :end"));
                }
                end = Some(parse_nonneg_usize(val, ":end")?);
            }
            "as" => {
                if elem_type.is_some() {
                    return Err(EvalError::custom("invalid-option: duplicate :as"));
                }
                elem_type = Some(parse_elem_type(val)?);
            }
            "endian" => {
                if endian.is_some() {
                    return Err(EvalError::custom("invalid-option: duplicate :endian"));
                }
                endian = Some(parse_endian(val)?);
            }
            other => {
                return Err(EvalError::custom(format!(
                    "invalid-option: unknown view option :{other}"
                )));
            }
        }
        i += 2;
    }

    let s = start.unwrap_or(0);
    let e = end.unwrap_or(total_len);
    if s > e || e > total_len {
        return Err(EvalError::custom(format!(
            "out-of-bounds: view range [{s}..{e}) is outside [0..{total_len})"
        )));
    }
    let elem = elem_type.unwrap_or(ByteElemType::U8);
    let byte_len = e - s;
    let width = elem.width();
    if !byte_len.is_multiple_of(width) {
        return Err(EvalError::custom(format!(
            "invalid-width: view byte length {byte_len} is not a multiple of :{} width ({width})",
            elem.keyword_name()
        )));
    }

    let abs_start = base_offset
        .checked_add(s)
        .ok_or_else(|| EvalError::custom("out-of-bounds: view offset overflow"))?;
    let abs_end = base_offset
        .checked_add(e)
        .ok_or_else(|| EvalError::custom("out-of-bounds: view end overflow"))?;

    Ok(Value::ByteView(Arc::new(ByteView {
        source,
        byte_start: abs_start,
        byte_end: abs_end,
        elem_type: elem,
        endian: endian.unwrap_or(ByteEndian::Little),
    })))
}

pub fn copy_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let copied = with_readable_bytes(&args[0], |slice| Ok(slice.to_vec()))?;
    Ok(Value::Buffer(Arc::new(parking_lot::Mutex::new(copied))))
}

pub fn copy_bang_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 5 {
        return Err(EvalError::wrong_arg_count(5, args.len()));
    }
    let dst = &args[0];
    let at = parse_nonneg_usize(&args[1], "at")?;
    let src = &args[2];
    let start = parse_nonneg_usize(&args[3], "start")?;
    let end = parse_nonneg_usize(&args[4], "end")?;
    if start > end {
        return Err(EvalError::custom(format!(
            "out-of-bounds: copy! source range [{start}..{end}) has start > end"
        )));
    }
    let count = end - start;
    let dst_end = at
        .checked_add(count)
        .ok_or_else(|| EvalError::custom("out-of-bounds: copy! destination offset overflow"))?;

    match dst {
        Value::Buffer(dst_buf) => {
            // Check if src shares the exact same Mutex to avoid deadlock and use memmove.
            let same_backing_offset: Option<(usize, usize)> = match src {
                Value::Buffer(src_buf) if Arc::ptr_eq(dst_buf, src_buf) => Some((0, 0)),
                Value::ByteView(v) => match &v.source {
                    ByteSource::MutableBuffer(src_buf) if Arc::ptr_eq(dst_buf, src_buf) => {
                        Some((v.byte_start, v.byte_len()))
                    }
                    _ => None,
                },
                _ => None,
            };

            if let Some((view_base, view_len_opt)) = same_backing_offset {
                let mut lock = dst_buf.lock();
                let src_avail = match src {
                    Value::ByteView(v) => {
                        if v.byte_end > lock.len() {
                            return Err(EvalError::custom(
                                "revoked-resource: byte-view exceeds backing length",
                            ));
                        }
                        view_len_opt
                    }
                    _ => lock.len(),
                };
                if end > src_avail {
                    return Err(EvalError::custom(format!(
                        "out-of-bounds: copy! source range [{start}..{end}) exceeds source size {src_avail}"
                    )));
                }
                if dst_end > lock.len() {
                    return Err(EvalError::custom(format!(
                        "out-of-bounds: copy! destination range [{at}..{dst_end}) exceeds target size {}",
                        lock.len()
                    )));
                }
                let abs_start = view_base + start;
                let abs_end = view_base + end;
                lock.copy_within(abs_start..abs_end, at);
                return Ok(Value::Integer(count as i64));
            }

            // Distinct backing: validate & snapshot source slice before mutating dst.
            let src_bytes = with_readable_bytes(src, |slice| {
                if end > slice.len() {
                    return Err(EvalError::custom(format!(
                        "out-of-bounds: copy! source range [{start}..{end}) exceeds source size {}",
                        slice.len()
                    )));
                }
                Ok(slice[start..end].to_vec())
            })?;
            let mut lock = dst_buf.lock();
            if dst_end > lock.len() {
                return Err(EvalError::custom(format!(
                    "out-of-bounds: copy! destination range [{at}..{dst_end}) exceeds target size {}",
                    lock.len()
                )));
            }
            lock[at..dst_end].copy_from_slice(&src_bytes);
            Ok(Value::Integer(count as i64))
        }
        Value::ByteBuilder(dst_cell) => {
            let same_backing_offset: Option<(usize, usize)> = match src {
                Value::ByteBuilder(src_cell) if Arc::ptr_eq(dst_cell, src_cell) => Some((0, 0)),
                Value::ByteView(v) => match &v.source {
                    ByteSource::Builder(src_cell) if Arc::ptr_eq(dst_cell, src_cell) => {
                        Some((v.byte_start, v.byte_len()))
                    }
                    _ => None,
                },
                _ => None,
            };

            if let Some((view_base, view_len_opt)) = same_backing_offset {
                let mut st = dst_cell.inner.lock();
                if st.revoked {
                    return Err(EvalError::custom(
                        "revoked-resource: byte-builder has been revoked",
                    ));
                }
                let src_avail = match src {
                    Value::ByteView(v) => {
                        if v.byte_end > st.data.len() {
                            return Err(EvalError::custom(
                                "revoked-resource: byte-view exceeds backing length",
                            ));
                        }
                        view_len_opt
                    }
                    _ => st.data.len(),
                };
                if end > src_avail {
                    return Err(EvalError::custom(format!(
                        "out-of-bounds: copy! source range [{start}..{end}) exceeds source size {src_avail}"
                    )));
                }
                if dst_end > st.data.len() {
                    return Err(EvalError::custom(format!(
                        "out-of-bounds: copy! destination range [{at}..{dst_end}) exceeds target size {}",
                        st.data.len()
                    )));
                }
                let abs_start = view_base + start;
                let abs_end = view_base + end;
                st.data.copy_within(abs_start..abs_end, at);
                return Ok(Value::Integer(count as i64));
            }

            let src_bytes = with_readable_bytes(src, |slice| {
                if end > slice.len() {
                    return Err(EvalError::custom(format!(
                        "out-of-bounds: copy! source range [{start}..{end}) exceeds source size {}",
                        slice.len()
                    )));
                }
                Ok(slice[start..end].to_vec())
            })?;
            let mut st = dst_cell.inner.lock();
            if st.revoked {
                return Err(EvalError::custom(
                    "revoked-resource: byte-builder has been revoked",
                ));
            }
            if dst_end > st.data.len() {
                return Err(EvalError::custom(format!(
                    "out-of-bounds: copy! destination range [{at}..{dst_end}) exceeds target size {}",
                    st.data.len()
                )));
            }
            st.data[at..dst_end].copy_from_slice(&src_bytes);
            Ok(Value::Integer(count as i64))
        }
        Value::Bytes(_) | Value::ByteView(_) => Err(EvalError::custom(format!(
            "read-only: copy! cannot write into {}",
            dst.value_type()
        ))),
        other => Err(EvalError::type_error(
            "mutable buffer or byte-builder",
            other.value_type(),
        )),
    }
}

pub fn fill_bang_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 4 {
        return Err(EvalError::wrong_arg_count(4, args.len()));
    }
    let dst = &args[0];
    let start = parse_nonneg_usize(&args[1], "start")?;
    let end = parse_nonneg_usize(&args[2], "end")?;
    if start > end {
        return Err(EvalError::custom(format!(
            "out-of-bounds: fill! range [{start}..{end}) has start > end"
        )));
    }
    let byte = match &args[3] {
        Value::Integer(b) if (0..=255).contains(b) => *b as u8,
        Value::Integer(b) => {
            return Err(EvalError::custom(format!(
                "out-of-range: fill! byte must be in 0..=255, got {b}"
            )));
        }
        other => {
            return Err(EvalError::type_error(
                "byte integer (0..=255)",
                other.value_type(),
            ));
        }
    };

    match dst {
        Value::Buffer(b) => {
            let mut lock = b.lock();
            if end > lock.len() {
                return Err(EvalError::custom(format!(
                    "out-of-bounds: fill! range [{start}..{end}) exceeds target size {}",
                    lock.len()
                )));
            }
            lock[start..end].fill(byte);
            Ok(Value::Integer((end - start) as i64))
        }
        Value::ByteBuilder(cell) => {
            let mut st = cell.inner.lock();
            if st.revoked {
                return Err(EvalError::custom(
                    "revoked-resource: byte-builder has been revoked",
                ));
            }
            if end > st.data.len() {
                return Err(EvalError::custom(format!(
                    "out-of-bounds: fill! range [{start}..{end}) exceeds target size {}",
                    st.data.len()
                )));
            }
            st.data[start..end].fill(byte);
            Ok(Value::Integer((end - start) as i64))
        }
        Value::Bytes(_) | Value::ByteView(_) => Err(EvalError::custom(format!(
            "read-only: fill! cannot write into {}",
            dst.value_type()
        ))),
        other => Err(EvalError::type_error(
            "mutable buffer or byte-builder",
            other.value_type(),
        )),
    }
}

pub fn append_bang_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let dst_cell = match &args[0] {
        Value::ByteBuilder(cell) => cell,
        Value::Bytes(_) | Value::ByteView(_) => {
            return Err(EvalError::custom(format!(
                "read-only: append! cannot write into {}",
                args[0].value_type()
            )));
        }
        other => return Err(EvalError::type_error("byte-builder", other.value_type())),
    };

    // Handle self-append without deadlocking on dst_cell's mutex.
    let same_builder = match &args[1] {
        Value::ByteBuilder(src_cell) if Arc::ptr_eq(dst_cell, src_cell) => Some((0usize, None)),
        Value::ByteView(v) => match &v.source {
            ByteSource::Builder(src_cell) if Arc::ptr_eq(dst_cell, src_cell) => {
                Some((v.byte_start, Some(v.byte_end)))
            }
            _ => None,
        },
        _ => None,
    };

    if let Some((src_start, src_end_opt)) = same_builder {
        let mut st = dst_cell.inner.lock();
        if st.revoked {
            return Err(EvalError::custom(
                "revoked-resource: byte-builder has been revoked",
            ));
        }
        let src_end = src_end_opt.unwrap_or(st.data.len());
        if src_end > st.data.len() {
            return Err(EvalError::custom(
                "revoked-resource: byte-view exceeds backing length",
            ));
        }
        let add_len = src_end - src_start;
        let max_cap = st.capacity_limit.unwrap_or(DEFAULT_BUILDER_MAX_BYTES);
        let new_len = st
            .data
            .len()
            .checked_add(add_len)
            .ok_or_else(|| EvalError::custom("capacity-exceeded: append! length overflow"))?;
        if new_len > max_cap {
            return Err(EvalError::custom(format!(
                "capacity-exceeded: appending {add_len} bytes to {} exceeds capacity {max_cap}",
                st.data.len()
            )));
        }
        st.data.try_reserve(add_len).map_err(|_| {
            EvalError::custom(format!(
                "allocation-failed: cannot reserve {add_len} bytes for append!"
            ))
        })?;
        st.data.extend_from_within(src_start..src_end);
        return Ok(Value::Integer(add_len as i64));
    }

    let bytes = with_readable_bytes(&args[1], |slice| Ok(slice.to_vec()))?;
    let mut st = dst_cell.inner.lock();
    if st.revoked {
        return Err(EvalError::custom(
            "revoked-resource: byte-builder has been revoked",
        ));
    }
    let add_len = bytes.len();
    let max_cap = st.capacity_limit.unwrap_or(DEFAULT_BUILDER_MAX_BYTES);
    let new_len = st
        .data
        .len()
        .checked_add(add_len)
        .ok_or_else(|| EvalError::custom("capacity-exceeded: append! length overflow"))?;
    if new_len > max_cap {
        return Err(EvalError::custom(format!(
            "capacity-exceeded: appending {add_len} bytes to {} exceeds capacity {max_cap}",
            st.data.len()
        )));
    }
    st.data.try_reserve(add_len).map_err(|_| {
        EvalError::custom(format!(
            "allocation-failed: cannot reserve {add_len} bytes for append!"
        ))
    })?;
    st.data.extend_from_slice(&bytes);
    Ok(Value::Integer(add_len as i64))
}

pub fn decode_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() < 3 {
        return Err(EvalError::wrong_arg_count_min(3, args.len()));
    }
    let format = parse_codec_format(&args[1])?;
    let pos = parse_nonneg_usize(&args[2], "pos")?;
    let opts = &args[3..];
    if !opts.len().is_multiple_of(2) {
        return Err(EvalError::custom(
            "invalid-option: decode options must be key-value pairs",
        ));
    }
    let mut endian: Option<ByteEndian> = None;
    let mut i = 0;
    while i < opts.len() {
        let key = match &opts[i] {
            Value::Keyword(k) => k.as_str(),
            other => return Err(EvalError::type_error("option keyword", other.value_type())),
        };
        match key {
            "endian" => {
                if endian.is_some() {
                    return Err(EvalError::custom("invalid-option: duplicate :endian"));
                }
                endian = Some(parse_endian(&opts[i + 1])?);
            }
            other => {
                return Err(EvalError::custom(format!(
                    "invalid-option: unknown decode option :{other}"
                )));
            }
        }
        i += 2;
    }

    if matches!(format, CodecFormat::Uleb128 | CodecFormat::ZigZagLeb128) && endian.is_some() {
        return Err(EvalError::custom(
            "invalid-option: variable-length format does not accept :endian",
        ));
    }

    let (val, next) = with_readable_bytes(&args[0], |slice| {
        if pos > slice.len() {
            return Err(EvalError::custom(format!(
                "truncated: decode at pos {pos} exceeds input size {}",
                slice.len()
            )));
        }
        match format {
            CodecFormat::Fixed(elem_type) => {
                let width = elem_type.width();
                let end = pos.checked_add(width).ok_or_else(|| {
                    EvalError::custom(format!("truncated: decode at pos {pos} overflows"))
                })?;
                if end > slice.len() {
                    return Err(EvalError::custom(format!(
                        "truncated: decode :{} at pos {pos} needs {width} bytes, only {} remaining",
                        elem_type.keyword_name(),
                        slice.len() - pos
                    )));
                }
                let v = decode_fixed_slice(
                    &slice[pos..end],
                    elem_type,
                    endian.unwrap_or(ByteEndian::Little),
                );
                Ok((v, end))
            }
            CodecFormat::Uleb128 => {
                let mut cur = zio_zbw::varint::Cursor::new(&slice[pos..]);
                let n = cur.read_uleb128().map_err(|e| {
                    EvalError::custom(format!("decode-error: :leb128-unsigned at pos {pos}: {e}"))
                })?;
                Ok((u64_to_value(n), pos + cur.position()))
            }
            CodecFormat::ZigZagLeb128 => {
                let mut cur = zio_zbw::varint::Cursor::new(&slice[pos..]);
                let n = cur.read_sleb128().map_err(|e| {
                    EvalError::custom(format!("decode-error: :zigzag-leb128 at pos {pos}: {e}"))
                })?;
                Ok((Value::Integer(n), pos + cur.position()))
            }
        }
    })?;

    crate::mvalues::set(im::vector![val.clone(), Value::Integer(next as i64)]);
    Ok(val)
}

pub fn encode_bang_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() < 3 {
        return Err(EvalError::wrong_arg_count_min(3, args.len()));
    }
    let dst = &args[0];
    let format = parse_codec_format(&args[1])?;
    let val = &args[2];
    let opts = &args[3..];
    if !opts.len().is_multiple_of(2) {
        return Err(EvalError::custom(
            "invalid-option: encode! options must be key-value pairs",
        ));
    }

    let mut at_pos: Option<usize> = None;
    let mut endian: Option<ByteEndian> = None;
    let mut i = 0;
    while i < opts.len() {
        let key = match &opts[i] {
            Value::Keyword(k) => k.as_str(),
            other => return Err(EvalError::type_error("option keyword", other.value_type())),
        };
        match key {
            "at" => {
                if at_pos.is_some() {
                    return Err(EvalError::custom("invalid-option: duplicate :at"));
                }
                at_pos = Some(parse_nonneg_usize(&opts[i + 1], ":at")?);
            }
            "endian" => {
                if endian.is_some() {
                    return Err(EvalError::custom("invalid-option: duplicate :endian"));
                }
                endian = Some(parse_endian(&opts[i + 1])?);
            }
            other => {
                return Err(EvalError::custom(format!(
                    "invalid-option: unknown encode! option :{other}"
                )));
            }
        }
        i += 2;
    }

    if matches!(format, CodecFormat::Uleb128 | CodecFormat::ZigZagLeb128) {
        if endian.is_some() {
            return Err(EvalError::custom(
                "invalid-option: variable-length format does not accept :endian",
            ));
        }
        if at_pos.is_some() {
            return Err(EvalError::custom(
                "invalid-option: variable-length format does not allow :at backfill",
            ));
        }
    }

    // Encode into a tiny stack/temp Vec first so any range/type error fails before touching dst.
    let mut encoded = Vec::with_capacity(10);
    match format {
        CodecFormat::Fixed(elem_type) => {
            encode_fixed_value(
                val,
                elem_type,
                endian.unwrap_or(ByteEndian::Little),
                &mut encoded,
            )?;
        }
        CodecFormat::Uleb128 => {
            let n = parse_exact_u64(val, "leb128-unsigned")?;
            zio_zbw::varint::write_uleb128(&mut encoded, n);
        }
        CodecFormat::ZigZagLeb128 => {
            let n = parse_exact_i64(val, "zigzag-leb128")?;
            zio_zbw::varint::write_sleb128(&mut encoded, n);
        }
    }

    match dst {
        Value::ByteBuilder(cell) => {
            let mut st = cell.inner.lock();
            if st.revoked {
                return Err(EvalError::custom(
                    "revoked-resource: byte-builder has been revoked",
                ));
            }
            if let Some(pos) = at_pos {
                let end = pos.checked_add(encoded.len()).ok_or_else(|| {
                    EvalError::custom("out-of-bounds: encode! :at offset overflow")
                })?;
                if end > st.data.len() {
                    return Err(EvalError::custom(format!(
                        "out-of-bounds: encode! backfill [{pos}..{end}) exceeds written size {}",
                        st.data.len()
                    )));
                }
                st.data[pos..end].copy_from_slice(&encoded);
                Ok(Value::Integer(end as i64))
            } else {
                let max_cap = st.capacity_limit.unwrap_or(DEFAULT_BUILDER_MAX_BYTES);
                let new_len = st.data.len().checked_add(encoded.len()).ok_or_else(|| {
                    EvalError::custom("capacity-exceeded: encode! length overflow")
                })?;
                if new_len > max_cap {
                    return Err(EvalError::custom(format!(
                        "capacity-exceeded: encoding {} bytes at {} exceeds capacity {max_cap}",
                        encoded.len(),
                        st.data.len()
                    )));
                }
                st.data.try_reserve(encoded.len()).map_err(|_| {
                    EvalError::custom(format!(
                        "allocation-failed: cannot reserve {} bytes for encode!",
                        encoded.len()
                    ))
                })?;
                st.data.extend_from_slice(&encoded);
                Ok(Value::Integer(new_len as i64))
            }
        }
        Value::Buffer(b) => {
            let Some(pos) = at_pos else {
                return Err(EvalError::custom(
                    "invalid-target: encode! without :at requires a byte-builder",
                ));
            };
            let mut lock = b.lock();
            let end = pos
                .checked_add(encoded.len())
                .ok_or_else(|| EvalError::custom("out-of-bounds: encode! :at offset overflow"))?;
            if end > lock.len() {
                return Err(EvalError::custom(format!(
                    "out-of-bounds: encode! backfill [{pos}..{end}) exceeds buffer size {}",
                    lock.len()
                )));
            }
            lock[pos..end].copy_from_slice(&encoded);
            Ok(Value::Integer(end as i64))
        }
        Value::Bytes(_) | Value::ByteView(_) => Err(EvalError::custom(format!(
            "read-only: encode! cannot write into {}",
            dst.value_type()
        ))),
        other => Err(EvalError::type_error(
            "byte-builder or mutable buffer",
            other.value_type(),
        )),
    }
}

pub fn index_of_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() < 2 {
        return Err(EvalError::wrong_arg_count_min(2, args.len()));
    }
    let needle = with_readable_bytes(&args[1], |s| Ok(s.to_vec()))?;
    with_readable_bytes(&args[0], |haystack| {
        let (start, end) = parse_start_end_opts(&args[2..], haystack.len())?;
        if needle.is_empty() {
            return Ok(Value::Integer(start as i64));
        }
        let sub = &haystack[start..end];
        if needle.len() > sub.len() {
            return Ok(Value::Nil);
        }
        for (offset, window) in sub.windows(needle.len()).enumerate() {
            if window == needle.as_slice() {
                return Ok(Value::Integer((start + offset) as i64));
            }
        }
        Ok(Value::Nil)
    })
}

pub fn checksum_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() < 2 {
        return Err(EvalError::wrong_arg_count_min(2, args.len()));
    }
    match &args[1] {
        Value::Keyword(k) if k.as_str() == "crc32c" => {}
        Value::Keyword(k) => {
            return Err(EvalError::custom(format!(
                "invalid-algorithm: unsupported checksum algorithm :{k} (expected :crc32c)"
            )));
        }
        other => {
            return Err(EvalError::type_error(
                "checksum algorithm keyword (:crc32c)",
                other.value_type(),
            ));
        }
    }
    with_readable_bytes(&args[0], |slice| {
        let (start, end) = parse_start_end_opts(&args[2..], slice.len())?;
        let crc = zio_zbw::crc32c::crc32c(&slice[start..end]);
        Ok(Value::Integer(crc as i64))
    })
}

// ── Internal builder lifecycle helpers for `with-buffer` macro ───────

pub fn byte_builder_new_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() > 2 {
        return Err(EvalError::wrong_arg_count_range(0, 2, args.len()));
    }
    let cap = if args.is_empty() || matches!(args[0], Value::Nil) {
        None
    } else {
        Some(parse_nonneg_usize(&args[0], ":capacity")?)
    };
    let init = if args.len() < 2 || matches!(args[1], Value::Nil) {
        None
    } else {
        Some(parse_nonneg_usize(&args[1], ":initial")?)
    };
    let cell = ByteBuilderCell::try_new(cap, init).map_err(EvalError::custom)?;
    Ok(Value::ByteBuilder(Arc::new(cell)))
}

pub fn byte_builder_finish_fn(
    args: &[Value],
    _engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let cell = match &args[0] {
        Value::ByteBuilder(b) => b,
        other => return Err(EvalError::type_error("byte-builder", other.value_type())),
    };
    let mut st = cell.inner.lock();
    if st.revoked {
        return Err(EvalError::custom(
            "revoked-resource: byte-builder has already been published or revoked",
        ));
    }
    st.revoked = true;
    let published = std::mem::take(&mut st.data);
    Ok(Value::Bytes(Arc::new(published)))
}

pub fn byte_builder_revoke_fn(
    args: &[Value],
    _engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let cell = match &args[0] {
        Value::ByteBuilder(b) => b,
        other => return Err(EvalError::type_error("byte-builder", other.value_type())),
    };
    let mut st = cell.inner.lock();
    if !st.revoked {
        st.revoked = true;
        st.data.clear();
        st.data.shrink_to_fit();
    }
    Ok(Value::Nil)
}

pub fn register(env: &Gc<Env>) {
    let entries: &[(
        &str,
        fn(&[Value], &dyn EvalEngine) -> Result<Value, EvalError>,
        &NativeMetadata,
    )] = &[
        (
            "buffer->string",
            buffer_to_string_fn,
            &BUFFER_TO_STRING_META,
        ),
        ("bytes", bytes_fn, &BYTES_META),
        ("buffer-length", buffer_length_fn, &BUFFER_LENGTH_META),
        ("buffer-get", buffer_get_fn, &BUFFER_GET_META),
        ("buffer-set!", buffer_set_fn, &BUFFER_SET_META),
        ("size", size_fn, &SIZE_META),
        ("capacity", capacity_fn, &CAPACITY_META),
        ("view", view_fn, &VIEW_META),
        ("copy", copy_fn, &COPY_META),
        ("copy!", copy_bang_fn, &COPY_BANG_META),
        ("fill!", fill_bang_fn, &FILL_BANG_META),
        ("append!", append_bang_fn, &APPEND_BANG_META),
        ("decode", decode_fn, &DECODE_META),
        ("encode!", encode_bang_fn, &ENCODE_BANG_META),
        ("index-of", index_of_fn, &INDEX_OF_META),
        ("checksum", checksum_fn, &CHECKSUM_META),
        ("byte-builder--new", byte_builder_new_fn, &BUILDER_NEW_META),
        (
            "byte-builder--finish!",
            byte_builder_finish_fn,
            &BUILDER_FINISH_META,
        ),
        (
            "byte-builder--revoke!",
            byte_builder_revoke_fn,
            &BUILDER_REVOKE_META,
        ),
    ];
    for &(name, func, meta) in entries {
        env.set_fn(
            name.into(),
            Value::NativeFunction(Arc::new(NativeFn::new(name, func).with_metadata(meta))),
        );
    }
}

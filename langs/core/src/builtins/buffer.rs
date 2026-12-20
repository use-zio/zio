//! Mutable byte buffer builtins.

use std::sync::Arc;

use crate::context::EvalEngine;
use crate::env::Env;
use crate::error::EvalError;
use crate::gc::Gc;
use crate::value::{NativeFn, NativeMetadata, Value};

// ── Registration metadata (L7 第二批) ───────────────────────────────
// doc 首行 `(name args) — 中文摘要`，缩进行为说明与 `;; => 结果` 示例，
// 约定见 docs/libdoc-convention.md。缓冲区是可变字节序列，
// 内部以互斥锁保护，跨宿主边界共享。

static BYTES_META: NativeMetadata = NativeMetadata {
    params: &["spec"],
    rest: None,
    doc: "(bytes spec) — 构造一个字节缓冲区。
spec 为非负整数 n 时得到 n 个零字节；为字符串时得到其 UTF-8 字节；
为列表或向量时逐元素取字节（每个元素必须是整数，按 u8 截断）。
其他类型按类型拒绝。

  (bytes 3)
  ;; => 3 字节的零缓冲区
  (bytes \"hi\")
  ;; => 含 104 111 的缓冲区",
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
    let buf = match &args[0] {
        Value::Buffer(b) => b,
        other => return Err(EvalError::type_error("buffer", other.value_type())),
    };
    let lock = buf.lock();
    match std::str::from_utf8(&lock) {
        Ok(text) => Ok(Value::String((text.to_string()).into())),
        Err(_) => Err(EvalError::custom(
            "invalid-input: buffer is not valid UTF-8",
        )),
    }
}

pub fn register(env: &Gc<Env>) {
    env.set_fn(
        "buffer->string".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("buffer->string", buffer_to_string_fn)
                .with_metadata(&BUFFER_TO_STRING_META),
        )),
    );
    env.set_fn(
        "bytes".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("bytes", bytes_fn).with_metadata(&BYTES_META),
        )),
    );
    env.set_fn(
        "buffer-length".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("buffer-length", buffer_length_fn).with_metadata(&BUFFER_LENGTH_META),
        )),
    );
    env.set_fn(
        "buffer-get".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("buffer-get", buffer_get_fn).with_metadata(&BUFFER_GET_META),
        )),
    );
    env.set_fn(
        "buffer-set!".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("buffer-set!", buffer_set_fn).with_metadata(&BUFFER_SET_META),
        )),
    );
}

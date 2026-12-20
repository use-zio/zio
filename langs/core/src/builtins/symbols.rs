//! Unique symbol name generation.
//!
//! `gensym` (ADR-035) hands macros a name that cannot collide with
//! anything the caller wrote: a process-global counter guarantees that
//! two calls in the same process never return the same name. The result
//! is an ordinary symbol — WP-07 keeps one symbol identity system, so
//! this is deliberately not claimed to be uninterned the way CL gensym
//! symbols are.

use std::sync::atomic::{AtomicUsize, Ordering};

use crate::context::EvalEngine;
use crate::env::Env;
use crate::error::EvalError;
use crate::gc::Gc;
use crate::value::{NativeFn, NativeMetadata, Value};

// ── Registration metadata (L7 第二批) ───────────────────────────────
// doc 首行 `(name args) — 中文摘要`，缩进行为说明与 `;; => 结果` 示例，
// 约定见 docs/libdoc-convention.md。

static GENSYM_META: NativeMetadata = NativeMetadata {
    params: &["prefix?"],
    rest: None,
    doc: "(gensym prefix?) — 返回一个进程内唯一的新符号 prefixN（默认前缀 G__）。
可选前缀必须是字符串；进程级计数保证同进程内两次调用绝不重名（ADR-035）。
结果是普通符号——WP-07 只有一套符号身份系统，不宣称 CL 式 uninterned。
参数超过 1 个按参数个数拒绝。

  (gensym)
  ;; => G__1
  (gensym \"tmp-\")
  ;; => tmp-2（示意）",
    category: "symbols",
};
use std::sync::Arc;

/// Starts at 1 so the first generated name reads as a real counter value
/// in a trace rather than as an off-by-one sentinel.
static GENSYM_COUNTER: AtomicUsize = AtomicUsize::new(1);

/// (gensym [prefix]) → symbol — a fresh name `prefixN` (default prefix
/// `G__`), unique within the process; two calls never return the same
/// name. The optional prefix must be a string.
pub fn gensym(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() > 1 {
        return Err(EvalError::wrong_arg_count_range(0, 1, args.len()));
    }
    let prefix = match args.first() {
        None => "G__".to_string(),
        Some(Value::String(s)) => (s.clone()).to_string(),
        Some(other) => return Err(EvalError::type_error("string", other.value_type())),
    };
    let n = GENSYM_COUNTER.fetch_add(1, Ordering::Relaxed);
    Ok(Value::Symbol(format!("{prefix}{n}").into()))
}

pub fn register(env: &Gc<Env>) {
    env.set_fn(
        "gensym".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("gensym", gensym).with_metadata(&GENSYM_META),
        )),
    );
}

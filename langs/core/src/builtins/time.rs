//! Time primitives (ADR-035).
//!
//! Two clocks, two different questions. `now-ms` answers "when did this
//! happen" with Unix epoch milliseconds. `monotonic-ms` answers "how
//! long did this take" with process-relative milliseconds that never go
//! backwards; it deliberately makes no cross-process or wall-clock
//! promise.

use std::sync::OnceLock;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::context::EvalEngine;
use crate::env::Env;
use crate::error::EvalError;
use crate::gc::Gc;
use crate::value::{NativeFn, NativeMetadata, Value};

// ── Registration metadata (L7 第二批) ───────────────────────────────
// doc 首行 `(name args) — 中文摘要`，缩进行为说明与 `;; => 结果` 示例，
// 约定见 docs/libdoc-convention.md。两座钟回答两个不同的问题（ADR-035）：
// now-ms 回答"这是什么时候"，monotonic-ms 回答"这花了多久"。

static NOW_MS_META: NativeMetadata = NativeMetadata {
    params: &[],
    rest: None,
    doc: "(now-ms) — 返回 Unix 纪元起的毫秒数（系统墙钟）。
不支持参数；系统时钟早于 Unix 纪元时报错。跨进程可比，
但会被调钟影响——测时长用 monotonic-ms。

  (now-ms)
  ;; => 1730000000000（示意）",
    category: "time",
};

static MONOTONIC_MS_META: NativeMetadata = NativeMetadata {
    params: &[],
    rest: None,
    doc: "(monotonic-ms) — 返回进程内单调时钟的毫秒数，只用于测量时长。
不支持参数；起点是本进程第一次读取该钟的时刻，进程内永不倒退，
刻意不做跨进程或对齐墙钟的承诺（ADR-035）。两次读数相减才是有意义的量。

  (- (monotonic-ms) t0)
  ;; => 经过的毫秒数",
    category: "time",
};
use std::sync::Arc;

/// The monotonic clock's origin: the first read, not process start. Only
/// elapsed differences are meaningful, and differences are what callers
/// subtract.
static MONOTONIC_ORIGIN: OnceLock<Instant> = OnceLock::new();

/// (now-ms) → integer — Unix epoch milliseconds.
pub fn now_ms(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if !args.is_empty() {
        return Err(EvalError::wrong_arg_count(0, args.len()));
    }
    let since_epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| EvalError::custom("now-ms: the system clock is set before the Unix epoch"))?;
    Ok(Value::Integer(since_epoch.as_millis() as i64))
}

/// (monotonic-ms) → integer — milliseconds on a clock that never goes
/// backwards within the process. For measuring durations only.
pub fn monotonic_ms(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if !args.is_empty() {
        return Err(EvalError::wrong_arg_count(0, args.len()));
    }
    let origin = MONOTONIC_ORIGIN.get_or_init(Instant::now);
    Ok(Value::Integer(origin.elapsed().as_millis() as i64))
}

pub fn register(env: &Gc<Env>) {
    env.set_fn(
        "now-ms".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("now-ms", now_ms).with_metadata(&NOW_MS_META),
        )),
    );
    env.set_fn(
        "monotonic-ms".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("monotonic-ms", monotonic_ms).with_metadata(&MONOTONIC_MS_META),
        )),
    );
}

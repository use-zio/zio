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
use crate::value::{NativeFn, Value};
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
    env.set(
        "now-ms".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("now-ms", now_ms))),
    );
    env.set(
        "monotonic-ms".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("monotonic-ms", monotonic_ms))),
    );
}

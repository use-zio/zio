//! Native builtin bindings, split by domain.
//!
//! Each submodule owns the Rust functions for one domain and a `register`
//! that installs its bindings. `setup_env` is the single entry point used
//! by the CLI, WASM entry, tests, and benches.

pub mod buffer;
pub mod collections;
pub mod concurrency;
pub mod io;
#[cfg(feature = "json")]
pub mod json;
pub mod layer;
pub mod macroexpand;
pub mod numeric;
pub mod package;
pub mod predicates;
pub mod protocols;
pub mod query;
mod query_metadata;
pub(crate) mod scheduler;
pub mod strings;
pub mod symbols;
pub mod time;
pub mod types;
pub mod zos_access;

use crate::env::Env;
use crate::gc::Gc;
use crate::value::{NativeFn, NativeMetadata, Value};
use std::sync::Arc;

/// `(gc-collect)` → stats map. The explicit collection entry (WP-05,
/// ADR-031): a host or program can force a sweep at a chosen point and
/// observe the reclamation counters. The map keys are keywords; the
/// values are the same numbers `gc::HeapStats` exposes to hosts.
fn register_gc(env: &Gc<Env>) {
    use crate::value::NativeFn;

    static GC_COLLECT_META: NativeMetadata = NativeMetadata {
        params: &[],
        rest: None,
        category: "gc",
        doc: "(gc-collect) — 强制执行一次垃圾回收并返回统计 map。
键为 :live-cells、:total-allocated、:total-collected、:collections，数值与 gc::HeapStats 暴露给宿主的相同；不接受参数。
  (gc-collect)
  ;; => {:live-cells 12 :total-allocated 34 :total-collected 22 :collections 1}",
    };

    env.set_fn(
        "gc-collect".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("gc-collect", |args, _engine| {
                if !args.is_empty() {
                    return Err(crate::error::EvalError::wrong_arg_count(0, args.len()));
                }
                crate::gc::force_collect();
                let stats = crate::gc::thread_heap_stats();
                let map: im::HashMap<Value, Value> = [
                    (
                        Value::Keyword("live-cells".into()),
                        Value::Integer(stats.live_cells as i64),
                    ),
                    (
                        Value::Keyword("total-allocated".into()),
                        Value::Integer(stats.total_allocated as i64),
                    ),
                    (
                        Value::Keyword("total-collected".into()),
                        Value::Integer(stats.total_collected as i64),
                    ),
                    (
                        Value::Keyword("collections".into()),
                        Value::Integer(stats.collections as i64),
                    ),
                ]
                .into_iter()
                .collect();
                Ok(Value::Map(map))
            })
            .with_metadata(&GC_COLLECT_META),
        )),
    );
}

pub fn setup_env(env: &Gc<Env>) {
    register_gc(env);
    numeric::register(env);
    predicates::register(env);
    collections::register(env);
    layer::register(env);
    strings::register(env);
    symbols::register(env);
    time::register(env);
    package::register(env);
    zos_access::register(env);
    macroexpand::register(env);
    types::register(env);
    protocols::register(env);
    io::register(env);
    buffer::register(env);
    concurrency::register(env);
    #[cfg(feature = "json")]
    json::register(env);

    scheduler::register(env);

    // Structured query service (ZIO-004): read-only bindings that describe
    // root-visible names, special forms, loaded modules, and capabilities.
    query::register(env);

    // Error signaling (implemented with the condition-system form handler)
    static ERROR_META: NativeMetadata = NativeMetadata {
        params: &[],
        rest: Some("message"),
        category: "conditions",
        doc: "(error message?) — 发出一个错误信号，中止当前求值直到被 try/catch 捕获。
message 可省略（默认 \"error\"），只使用第一个参数并按显示形式渲染；错误类型可由 catch 的类型子句匹配。
  (error \"boom\")
  ;; => 错误信号，消息为 \"boom\"",
    };
    env.set_fn(
        "error".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("error", crate::special::zos_forms::do_error_fn)
                .with_metadata(&ERROR_META),
        )),
    );
}

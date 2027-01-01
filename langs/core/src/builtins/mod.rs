//! Native builtin bindings, split by domain.
//!
//! Each submodule owns the Rust functions for one domain and a `register`
//! that installs its bindings. `setup_env` is the single entry point used
//! by the CLI, WASM entry, tests, and benches.

pub mod buffer;
pub mod collections;
pub mod concurrency;
pub mod foreign;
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

use crate::context::EvalEngine;
use crate::env::Env;
use crate::error::EvalError;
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
                Ok(Value::Map(std::sync::Arc::new(map)))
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
    foreign::register(env);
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
    static VALUES_META: NativeMetadata = NativeMetadata {
        params: &[],
        rest: Some("vals"),
        category: "control",
        doc: "(values v1 v2 ...) — 返回零个或多个值（ADR-050）；普通单值上下文只取主值（零值取 nil）。",
    };
    fn values_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
        match args.len() {
            0 => {
                crate::mvalues::set(im::Vector::new());
                Ok(Value::Nil)
            }
            1 => {
                crate::mvalues::clear();
                Ok(args[0].clone())
            }
            _ => {
                crate::mvalues::set(args.iter().cloned().collect());
                Ok(args[0].clone())
            }
        }
    }
    env.set_fn(
        "values".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("values", values_fn).with_metadata(&VALUES_META),
        )),
    );
    static INVOKE_RESTART_META: NativeMetadata = NativeMetadata {
        params: &["name"],
        rest: Some("args"),
        category: "conditions",
        doc: "(invoke-restart 'name args...) — 沿动态重启链查找同名重启并做非局部转移。",
    };
    fn invoke_restart_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
        if args.is_empty() {
            return Err(EvalError::wrong_arg_count_min(1, 0));
        }
        let name = match &args[0] {
            Value::Symbol(s) => *s,
            other => return Err(EvalError::type_error("symbol", other.value_type())),
        };
        let mut vals = im::Vector::new();
        for a in &args[1..] {
            vals.push_back(a.clone());
        }
        engine.invoke_restart(&name, vals)?;
        Ok(Value::Nil)
    }
    env.set_fn(
        "invoke-restart".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("invoke-restart", invoke_restart_fn).with_metadata(&INVOKE_RESTART_META),
        )),
    );
    static FIND_RESTART_META: NativeMetadata = NativeMetadata {
        params: &["name"],
        rest: None,
        category: "conditions",
        doc: "(find-restart 'name) — 若动态链中存在同名重启则返回可调用重启值，否则返回 nil。",
    };
    fn find_restart_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
        if args.len() != 1 {
            return Err(EvalError::wrong_arg_count(1, args.len()));
        }
        let name = match &args[0] {
            Value::Symbol(s) => *s,
            other => return Err(EvalError::type_error("symbol", other.value_type())),
        };
        engine.find_restart(&name)
    }
    static CALL_CC_META: NativeMetadata = NativeMetadata {
        params: &["receiver"],
        rest: None,
        category: "continuations",
        doc: "(call-cc receiver) — capture the current continuation and pass it to receiver (VM-only, ADR-021).",
    };
    static DYNAMIC_WIND_META: NativeMetadata = NativeMetadata {
        params: &["before", "thunk", "after"],
        rest: None,
        category: "continuations",
        doc: "(dynamic-wind before thunk after) — run thunk with before/after entry and exit guards across continuation jumps (VM-only, ADR-021).",
    };
    static WITH_EXTENT_META: NativeMetadata = NativeMetadata {
        params: &["opts", "thunk"],
        rest: None,
        category: "effects",
        doc: "(%with-extent opts thunk) — internal extent installer for structured cleanup and re-entry policy (VM-only, ADR-088 §5.1).",
    };
    env.set_fn(
        "call-cc".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("call-cc", |_, _| {
                Err(EvalError::invalid_form(
                    "call-cc requires the instruction VM (ADR-021); the AST evaluator is stage-0 mechanism only",
                ))
            })
            .with_metadata(&CALL_CC_META),
        )),
    );
    env.set_fn(
        "dynamic-wind".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("dynamic-wind", |_, _| {
                Err(EvalError::invalid_form(
                    "dynamic-wind requires the instruction VM (ADR-021); the AST evaluator is stage-0 mechanism only",
                ))
            })
            .with_metadata(&DYNAMIC_WIND_META),
        )),
    );
    env.set_fn(
        "%with-extent".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("%with-extent", |_, _| {
                Err(EvalError::invalid_form(
                    "%with-extent requires the instruction VM (ADR-088 §5.1); the AST evaluator is stage-0 mechanism only",
                ))
            })
            .with_metadata(&WITH_EXTENT_META),
        )),
    );
    env.set_fn(
        "find-restart".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("find-restart", find_restart_fn).with_metadata(&FIND_RESTART_META),
        )),
    );
    env.set_fn(
        "error".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("error", crate::special::zos_forms::do_error_fn)
                .with_metadata(&ERROR_META),
        )),
    );
}

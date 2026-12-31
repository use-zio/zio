//! ADR-089 决定 2（轨道 B）：the dynamic Layer surface — builtins.
//!
//! `(active-layers)` and `(explain-dispatch gf arg...)` are ORDINARY
//! functions, not special forms: they live in the function namespace
//! and are callable through `#'` / `call` like any other builtin.
//! The extent forms (`deflayer`, `with-layers`, `without-layers`) are
//! syntax-level (they bind a name / bracket a body), so they stay
//! special forms.
//!
//! `explain-dispatch` is READ-ONLY: it resolves the generic function
//! and the argument classes and reports the effective method set — the
//! same source/applicability/ordering computation the dispatcher runs —
//! without executing a single method body.

use crate::context::EvalEngine;
use crate::env::Env;
use crate::error::EvalError;
use crate::gc::Gc;
use crate::value::{NativeFn, NativeMetadata, Value};
use std::sync::Arc;

static ACTIVE_LAYERS_META: NativeMetadata = NativeMetadata {
    params: &[],
    rest: None,
    category: "zos",
    doc:
        "(active-layers) — 返回当前动态作用域内直接激活的层名向量（优先级序，内层与列表后项优先）。
无层激活时返回空向量；只读，不改变任何分派状态。
  (active-layers)
  ;; => []",
};

static EXPLAIN_DISPATCH_META: NativeMetadata = NativeMetadata {
    params: &["gf"],
    rest: Some("arg ..."),
    category: "zos",
    doc: "(explain-dispatch gf arg ...) — 返回泛型函数 gf 在实参 arg 下的分派解释 map。
键为 :gf（泛型函数名）、:layers（命中的层名，优先级序）、:around/:before/:primary/:after
（各限定符组选中的方法，按来源与特化序）；每个方法项是 {:source 来源说明 :specializers 特化名向量}。
只读：不执行任何方法体，不改变分派状态。
  (explain-dispatch 'draw 1)
  ;; => {:gf \"draw\" :layers [] :primary [{:source \"the base method table\" :specializers [\"t\"]}] ...}",
};

/// Resolve a generic function from a value: either a `GFObject` or a
/// typed failure.
fn generic_function_from_value(
    value: &Value,
) -> Result<Gc<crate::zos::gf::GenericFunction>, EvalError> {
    let Value::Object(object) = value else {
        return Err(EvalError::type_error(
            "generic function",
            value.value_type(),
        ));
    };
    crate::zos::gf::gf_shared(object.inner())
        .ok_or_else(|| EvalError::type_error("generic function", value.value_type()))
}

/// `(active-layers)` — the directly activated layers of the current
/// dynamic scope, priority order.
fn active_layers_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if !args.is_empty() {
        return Err(EvalError::wrong_arg_count(0, args.len()));
    }
    let names: Vec<Value> = match engine.active_layers() {
        None => Vec::new(),
        Some(layers) => layers
            .direct
            .iter()
            .filter_map(|id| crate::zos::layer::layer_name(*id).map(|s| Value::String(s.into())))
            .collect(),
    };
    Ok(Value::Vector(Arc::new(names.into())))
}

/// `(explain-dispatch gf arg...)` — the read-only dispatch explanation.
fn explain_dispatch_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    let Some((gf_value, arg_values)) = args.split_first() else {
        return Err(EvalError::wrong_arg_count_min(1, 0));
    };
    let gf = generic_function_from_value(gf_value)?;
    let arg_classes = arg_values
        .iter()
        .map(|value| crate::zos::apply::value_class_ref(value, engine))
        .collect::<Result<Vec<_>, _>>()?;
    let layers = engine.active_layers();
    gf.explain_with_context(
        &arg_classes,
        Some(arg_values),
        Some(engine.env()),
        layers.as_deref(),
    )
}

/// Install the Layer observability builtins into the root environment.
pub fn register(env: &Gc<Env>) {
    env.set_fn(
        "active-layers".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("active-layers", active_layers_fn).with_metadata(&ACTIVE_LAYERS_META),
        )),
    );
    env.set_fn(
        "explain-dispatch".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("explain-dispatch", explain_dispatch_fn)
                .with_metadata(&EXPLAIN_DISPATCH_META),
        )),
    );
}

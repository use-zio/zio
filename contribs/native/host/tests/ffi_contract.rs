//! R-FFI-01 / R-FFI-02 / R-FFI-06 的宿主面合同（13 章 FFI 用例补齐）。
//!
//! 钉住三件事：①`rs/` 别名与 `host/` 名绑定同一 NativeFunction、不加
//! 能力；②host/ 面按 HostPolicy 臂展——experiment 面缺授权 fail-closed
//! （绑定在、调用拒），execution arm 无条件安装；③跨界拒绝形态冻结
//! （`capability-denied: …` / `type error: expected …`）。

use std::path::PathBuf;
use std::sync::Arc;

use zio_core::bootstrap::{ModuleRoots, language_context};
use zio_core::context::EvalContext;
use zio_core::error::EvalError;
use zio_core::value::{NativeFn, Value};
use zio_host::{HostPolicy, install, values};

/// 一个只有临时读写根的完整 host/ 面装配。
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "zio-ffi-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn context(&self) -> EvalContext {
        let ctx = language_context(ModuleRoots::empty()).unwrap();
        install(
            &ctx,
            HostPolicy {
                read_roots: vec![self.0.clone()],
                write_roots: vec![self.0.clone()],
                environment: ["HOME".to_string()].into_iter().collect(),
                ..Default::default()
            },
        )
        .unwrap();
        ctx
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn native_id(value: Option<Value>) -> Option<Arc<NativeFn>> {
    match value {
        Some(Value::NativeFunction(n)) => Some(n),
        _ => None,
    }
}

/// R-FFI-01：每个 rs/ 别名与对应 host/ 名是同一个 NativeFunction
/// （同一 policy 检查、同一执法、同一诊断词表）；首批 15 个全绑定。
#[test]
fn rs_aliases_rebind_the_same_native_as_host_names() {
    let scratch = Scratch::new();
    let ctx = scratch.context();
    for (alias, target) in [
        ("rs/http-request", "host/http-request"),
        ("rs/db-open", "host/db-open"),
        ("rs/db-query", "host/db-query"),
        ("rs/db-execute", "host/db-execute"),
        ("rs/db-transaction", "host/db-transaction"),
        ("rs/db-close", "host/db-close"),
        ("rs/read-bytes", "host/read-bytes"),
        ("rs/write-atomic", "host/write-atomic"),
        ("rs/mkdir", "host/mkdir"),
        ("rs/list-dir", "host/list-dir"),
        ("rs/remove", "host/remove"),
        ("rs/getenv", "host/getenv"),
        ("rs/tensor-start", "host/tensor-start"),
        ("rs/tensor-call", "host/tensor-call"),
        ("rs/tensor-close", "host/tensor-close"),
    ] {
        let alias_fn = native_id(ctx.env.get(alias));
        let target_fn = native_id(ctx.env.get(target));
        assert!(
            alias_fn.is_some(),
            "{alias} 未绑定（宿主裁剪的 rs/ 名不得谎称存在）"
        );
        assert!(
            target_fn.is_some(),
            "{target} 未绑定"
        );
        assert!(
            Arc::ptr_eq(&alias_fn.unwrap(), &target_fn.unwrap()),
            "{alias} 与 {target} 必须是同一 NativeFunction"
        );
    }
}

/// R-FFI-01：别名不新增能力——rs/read-bytes 在授权根外的拒绝与
/// host/ 名同形（capability-denied: read …）。
#[test]
fn rs_alias_adds_no_capability() {
    let scratch = Scratch::new();
    let ctx = scratch.context();
    let outside = Value::String("/etc/hosts".into());
    for name in ["host/read-bytes", "rs/read-bytes"] {
        let native = ctx.env.get(name).unwrap();
        let error = values::invoke(native, vec![outside.clone()], &ctx).unwrap_err();
        assert!(
            error.to_string().contains("capability-denied: read"),
            "{name} 的拒绝形态不符: {error}"
        );
    }
}

/// R-FFI-02：experiment 面缺授权 fail-closed——绑定存在但调用拒绝，
/// 不 spawn 任何 runner 子进程；execution arm（host/evaluate-isolated）
/// 无条件安装，是唯一的零授权原语。
#[test]
fn experiment_refuses_without_grant_and_execution_always_installs() {
    let scratch = Scratch::new();
    let ctx = scratch.context();
    let create = ctx
        .env
        .get("host/experiment-create")
        .expect("experiment 绑定应存在（fail-closed 是拒绝不是缺席）");
    let error = values::invoke(create, vec![Value::Nil], &ctx).unwrap_err();
    assert!(
        error.to_string().contains("capability-denied"),
        "缺授权的 experiment-create 必须是 capability 拒绝: {error}"
    );
    assert!(
        ctx.env.get("host/evaluate-isolated").is_some(),
        "execution arm 必须无条件安装"
    );
}

/// R-FFI-06：跨界拒绝形态冻结——环境变量白名单外的 getenv 是
/// `capability-denied: environment {name}`；type 不符是类型化错误
/// （expected string / expected integer）。
#[test]
fn cross_boundary_refusals_keep_the_frozen_shapes() {
    let scratch = Scratch::new();
    let ctx = scratch.context();
    // 环境白名单拒绝
    let getenv = ctx.env.get("host/getenv").unwrap();
    let error = values::invoke(getenv, vec![Value::String("PATH".into())], &ctx).unwrap_err();
    assert!(
        error.to_string().contains("capability-denied: environment PATH"),
        "getenv 白名单外拒绝形态不符: {error}"
    );
    // 白名单内的环境变量可读
    let value = values::invoke(
        ctx.env.get("host/getenv").unwrap(),
        vec![Value::String("HOME".into())],
        &ctx,
    )
    .unwrap();
    assert!(
        matches!(value, Value::String(_)),
        "白名单内 getenv 应返回字符串值: {value}"
    );
    // type 不符按类型拒绝
    let read = ctx.env.get("host/read-bytes").unwrap();
    let error = values::invoke(read, vec![Value::Integer(1)], &ctx).unwrap_err();
    assert!(
        error.to_string().contains("type error") && error.to_string().contains("string"),
        "跨界 type 不符必须是类型化错误: {error}"
    );
}

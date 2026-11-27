//! future-call / promise / deref 的现行合同（FIX-CONC-1 回归）。
//!
//! 缺陷回顾：future-call 曾用 `eval_expr(&func.body)` 手工重求值函数体，
//! 而编译面函数对象的 `body` 恒为 `Sexp::Nil`（只有 `compiled` 产物有效），
//! 于是 `(deref (future-call (fn [] 42)))` 静默返回 nil、thunk 内的错误
//! 同样被吞。修复后经 `crate::vm::engine::call_value` 统一调函数值：
//! 编译面走 VM、解释面走 `eval::apply`、尾部调用有 trampoline。
//!
//! 同步占位语义（ADR-012）：thunk 在调用线程上立即求值；求值错误就是
//! future-call 本次调用的错误（docstring 承诺，三面一致）。最终并发语义
//! 待 OPEN-7 裁决（docs/design/spec/08-concurrency.org R-CONC-02）。

use std::path::PathBuf;
use std::sync::Arc;

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::bytecode;
use zio_core::context::EvalContext;
use zio_core::error::EvalError;
use zio_core::interpreter;
use zio_core::io::BufferIoHost;
use zio_core::value::Value;

fn context() -> (EvalContext, Arc<BufferIoHost>) {
    let io = Arc::new(BufferIoHost::new());
    let roots = ModuleRoots::new_with_io(vec![PathBuf::from("/contracts")], io.as_ref())
        .expect("virtual module root");
    let ctx = bootstrap::language_context_with_io(roots, io.clone()).expect("language context");
    (ctx, io)
}

fn eval_on_faces(ctx: &EvalContext, src: &str) -> Vec<(&'static str, Result<Value, EvalError>)> {
    vec![
        ("bootstrap", bootstrap::eval_source(ctx, "probe", src)),
        ("interpreter", interpreter::eval_source(ctx, "probe", src)),
        ("bytecode", bytecode::run_source(ctx, "probe", src)),
    ]
}

fn assert_faces_value(ctx: &EvalContext, src: &str, expected: &str) {
    for (face, result) in eval_on_faces(ctx, src) {
        let value = result.unwrap_or_else(|e| panic!("face {face}: {src} failed: {e}"));
        assert_eq!(value.to_string(), expected, "face {face}: {src}");
    }
}

/// FIX-CONC-1 主绿证据：deref 拿到 thunk 的值，三面一致。
#[test]
fn deref_future_call_returns_the_thunk_value_on_every_face() {
    let (ctx, _io) = context();
    assert_faces_value(&ctx, "(deref (future-call (fn [] 42)))", "42");
}

/// 编译面触发形态：thunk 先经顶层 def 落成（编译面为编译函数对象），
/// 再交给 future-call。缺陷正是这条路径上 body 为 Nil 被静默求值成 nil。
#[test]
fn deref_future_call_of_a_defined_thunk_keeps_the_value() {
    let (ctx, _io) = context();
    assert_faces_value(
        &ctx,
        "(def thunk (fn [] 42)) (deref (future-call thunk))",
        "42",
    );
}

/// thunk 内的错误就是本次调用的错误（docstring 承诺），三面一致；
/// 缺陷行为是把错误吞成 nil。
#[test]
fn future_call_error_is_the_call_error_on_every_face() {
    let (ctx, _io) = context();
    for (face, result) in eval_on_faces(
        &ctx,
        "(future-call (fn [] (error \"boom\")))",
    ) {
        let error = result.unwrap_err().to_string();
        assert!(
            error.contains("boom"),
            "face {face}: thunk error must surface, got: {error}"
        );
        assert!(
            !error.contains("nil"),
            "face {face}: error must not be swallowed to nil: {error}"
        );
    }
}

/// 带参 thunk 不再被静默零参调用：arity 错误如实上报。
#[test]
fn future_call_of_parameterized_thunk_reports_arity() {
    let (ctx, _io) = context();
    for (face, result) in eval_on_faces(&ctx, "(future-call (fn [x] x))") {
        let error = result.unwrap_err().to_string();
        assert!(
            error.contains("argument"),
            "face {face}: arity error expected, got: {error}"
        );
    }
}

/// promise/deliver/deref 现行合同不回退。
#[test]
fn promise_deliver_deref_contract_still_holds() {
    let (ctx, _io) = context();
    assert_faces_value(&ctx, "(deref (deliver (promise) 7))", "7");
    // 重复 deliver 以第一次为准。
    assert_faces_value(
        &ctx,
        "(def p (promise)) (deliver p 1) (deliver p 2) (deref p)",
        "1",
    );
}

/// 未交付的 deref 报错而不阻塞（ADR-012），文案保留。
#[test]
fn deref_undelivered_errors_instead_of_blocking() {
    let (ctx, _io) = context();
    for (face, result) in eval_on_faces(&ctx, "(deref (promise))") {
        let error = result.unwrap_err().to_string();
        assert!(
            error.contains("not delivered"),
            "face {face}: undelivered deref must error, got: {error}"
        );
    }
}

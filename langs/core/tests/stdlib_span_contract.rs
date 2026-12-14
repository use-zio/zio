//! VERIFY-LIB-2 / FIX-LIB-2：stdlib 内部引发的错误归属用户调用点。
//!
//! 缺陷回顾：`(nth [1 2] 5)` 的错误 span 曾指向 core.zio 内部
//! （`at line 227, col 11`，nth 体内 `(error …)` 调用位）——stdlib 包装
//! 层调用丢失用户调用点 span。修复规则与 R-ERR-02 的宏展开归点一致：
//! 用户没有写的代码（引擎自带 stdlib）里引发的错误，span 落在把它
//! 拖进来的第一帧非 stdlib 调用位；两面（AST 求值 / VM 字节码）在盖
//! span 时都跳过旗标化的 stdlib 源（bootstrap 的 core.zio）。
//!
//! 用户自己写的 `(error …)` 归点不受影响；bootstrap 自身（无用户帧）
//! 的错误按 R-ERR-02「无源码位置的错误省略位置后缀」落空。

use std::path::PathBuf;
use std::sync::Arc;

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::bytecode;
use zio_core::context::EvalContext;
use zio_core::error::EvalError;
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
        ("bytecode", bytecode::run_source(ctx, "probe", src)),
    ]
}

/// stdlib 内部错误 → 用户调用位的行号，两面一致；绝不再指向 core.zio
/// 内部行（缺陷形态是 `at line 227, col 11`）。
#[test]
fn stdlib_error_attributes_to_the_user_call_site_on_every_face() {
    let (ctx, _io) = context();
    let src = "(def a 1)\n(def b 2)\n(nth [1 2] 5)\n";
    for (face, result) in eval_on_faces(&ctx, src) {
        let error = result.unwrap_err().to_string();
        assert!(
            error.contains("index out of bounds"),
            "face {face}: {error}"
        );
        assert!(
            error.contains("at line 3, col 1"),
            "face {face}: error must name the user call site: {error}"
        );
        assert!(
            !error.contains("line 227"),
            "face {face}: error must not point into core.zio internals: {error}"
        );
    }
}

/// 单行形态：调用列也归属调用位（col = 调用形式起点）。
#[test]
fn stdlib_error_carries_the_call_column() {
    let (ctx, _io) = context();
    for (face, result) in eval_on_faces(&ctx, "(println (nth [1 2] 5))") {
        let error = result.unwrap_err().to_string();
        assert!(
            error.contains("at line 1, col 10"),
            "face {face}: expected the nth call site at col 10: {error}"
        );
    }
}

/// 用户自己写的 `(error …)` 归点不受修复影响。
#[test]
fn user_raised_errors_keep_their_own_position() {
    let (ctx, _io) = context();
    for (face, result) in eval_on_faces(&ctx, "(error \"direct\")") {
        let error = result.unwrap_err().to_string();
        assert!(
            error.contains("\"direct\"") && error.contains("at line 1, col 1"),
            "face {face}: user error keeps its own span: {error}"
        );
    }
}

/// 用户回调经 stdlib 高阶函数（map）调用时，stdlib 内部的错误归到用户
/// 侧。VM 权威面有逐帧源身份，精确到回调体内的调用位（line 1 col 18）；
/// bootstrap 面的函数体经惰性编译上 VM、模块无源身份，错误落到外层
/// 用户调用位（line 2 col 1）——两面都绝不指回 core.zio 内部（修复前
/// 这里是 at line 227, col 11）。
#[test]
fn stdlib_error_inside_a_user_callback_names_the_callback_call_site() {
    let (ctx, _io) = context();
    let src = "(defun probe (x) (nth [1 2] x))\n(map #'probe [5])\n";
    for (face, result) in eval_on_faces(&ctx, src) {
        let error = result.unwrap_err().to_string();
        let expected = match face {
            "bytecode" => "at line 1, col 18",
            _ => "at line 2, col 1",
        };
        assert!(
            error.contains(expected),
            "face {face}: error must name the user side ({expected}): {error}"
        );
        assert!(
            !error.contains("line 227"),
            "face {face}: error must not point into core.zio internals: {error}"
        );
    }
}

/// 正常的 stdlib 调用不回退：nth 越界内的合法路径照常返回值。
#[test]
fn legitimate_stdlib_calls_still_return_values() {
    let (ctx, _io) = context();
    for (face, result) in eval_on_faces(&ctx, "(nth [1 2 3] 1)") {
        let value = result.unwrap_or_else(|e| panic!("face {face}: {e}"));
        assert_eq!(value, Value::Integer(2), "face {face}");
    }
}

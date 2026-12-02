//! R-FFI-05 反向嵌入三入口的合同（13 章 FFI 用例补齐）。
//!
//! Rust 嵌入侧的三个公开入口各钉一条：①`language_context_with_io` +
//! `bootstrap::eval_source`（「run this Zio text」）；②harness
//! `Session` 的 compile/eval 信封（不可变 CapabilitySet + 预算）；
//! ③`bytecode::call_value` 直调函数值（vm::engine 的公开再导出，
//! 宿主回调桥——FIX-CONC-1 修复用的同一入口，编译函数走 VM）。

use std::path::PathBuf;
use std::sync::Arc;

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::harness::{CapabilitySet, Session, SessionDefaults};
use zio_core::io::BufferIoHost;
use zio_core::value::Value;

/// 入口①：language_context_with_io 装配完整上下文，eval_source 逐
/// 顶层 form 求值返回最后值；嵌入者的 IoHost 决定 I/O 面（不经 CLI）。
#[test]
fn entry_one_language_context_with_io_runs_zio_text() {
    let io = Arc::new(BufferIoHost::new());
    let roots = ModuleRoots::new_with_io(vec![PathBuf::from("/contracts")], io.as_ref())
        .expect("virtual module root");
    let ctx = bootstrap::language_context_with_io(roots, io.clone()).expect("language context");
    let value = bootstrap::eval_source(&ctx, "embed", "(defn add [a b] (+ a b)) (add 20 22)")
        .expect("eval_source must run the text");
    assert_eq!(value, Value::Integer(42));
    // 嵌入者捕获 I/O：print 落在自己的 IoHost，不进宿主 stdout。
    bootstrap::eval_source(&ctx, "embed-print", "(println \"from-embed\")").unwrap();
    assert!(io.get_output().contains("from-embed"));
}

/// 入口②：Session 信封——compile 只编译出模块产物（不执行），eval
/// 运行自含程序返回值；能力集由 launcher 给定且会话内不可变。
#[test]
fn entry_two_session_compile_then_eval() {
    let session = Session::new(CapabilitySet::empty(), SessionDefaults::default());
    let compiled = session.compile("probe", "(defn sq [x] (* x x)) (sq 7)");
    assert!(
        compiled.module.is_some() && compiled.errors.is_empty(),
        "compile 应成功且无错误诊断: {:?}",
        compiled.errors
    );
    // compile 不执行（Session 的 eval 是独立运行面），eval 跑自含程序。
    let run = session.eval("use", "(defn sq [x] (* x x)) (sq 7)");
    assert!(
        run.error.is_none() && run.value.is_some(),
        "eval 应产生值: {:?}",
        run.error
    );
    assert_eq!(run.value.unwrap(), Value::Integer(49));
}

/// 入口③：call_value 直调函数值——解释函数与编译函数都能从宿主侧
/// 直调；编译函数经 invoke_function 上 VM（body 为 Nil 不再是坑）。
#[test]
fn entry_three_call_value_invokes_function_values() {
    let io = Arc::new(BufferIoHost::new());
    let roots = ModuleRoots::new_with_io(vec![PathBuf::from("/contracts")], io.as_ref())
        .expect("virtual module root");
    let ctx = bootstrap::language_context_with_io(roots, io).expect("language context");
    // 解释面函数：用 #' 从函数槽取出函数值。
    bootstrap::eval_source(&ctx, "mk", "(defn inc [x] (+ x 1))").unwrap();
    let f = bootstrap::eval_source(&ctx, "name", "#'inc").expect("inc binding");
    let value = zio_core::bytecode::call_value(f, vec![Value::Integer(41)], &ctx)
        .expect("call_value must invoke the interpreted fn");
    assert_eq!(value, Value::Integer(42));
    // 编译面函数：compile_source 编译一个返回函数值的模块再直调
    let module = zio_core::bytecode::compile_source(&ctx, "mk-compiled", "(fn [x] (* x 2))")
        .and_then(|m| zio_core::bytecode::execute_module(&ctx, &m))
        .expect("compiled factory");
    let value = zio_core::bytecode::call_value(module, vec![Value::Integer(21)], &ctx)
        .expect("call_value must invoke the compiled fn through the VM");
    assert_eq!(value, Value::Integer(42));
}

//! VM loader contract (ADR-021): the bytecode VM is the sole semantic
//! authority for scripts, the REPL and `require`. These tests pin the
//! loader semantics that the default path must keep: top-level defs land
//! in the ambient (global) environment and survive across separately
//! compiled units; per-form incremental evaluation shares one context;
//! macros defined in an earlier unit expand in a later one.

use std::path::PathBuf;
use std::sync::Arc;

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::bytecode;
use zio_core::error::EvalError;
use zio_core::io::BufferIoHost;
use zio_core::value::Value;

fn context() -> (zio_core::context::EvalContext, Arc<BufferIoHost>) {
    let io = Arc::new(BufferIoHost::new());
    let roots = ModuleRoots::new_with_io(vec![PathBuf::from("/contracts")], io.as_ref())
        .expect("virtual module root");
    let ctx = bootstrap::language_context_with_io(roots, io.clone()).expect("language context");
    io.clear_output();
    (ctx, io)
}

/// Compile-and-execute one unit against an existing context — the shape
/// the default script/REPL loader takes after ADR-021.
fn run_unit(
    ctx: &zio_core::context::EvalContext,
    name: &str,
    source: &str,
) -> Result<Value, EvalError> {
    let module = bytecode::compile_source(ctx, name, source)?;
    bytecode::execute_module(ctx, &module)
}

#[test]
fn empty_source_yields_nil() {
    let (ctx, _io) = context();
    assert_eq!(run_unit(&ctx, "t", "").unwrap(), Value::Nil);
}

#[test]
fn trivial_top_level_expression() {
    let (ctx, _io) = context();
    assert_eq!(run_unit(&ctx, "t", "(+ 1 2)").unwrap(), Value::Integer(3));
}

#[test]
fn top_level_defs_land_in_the_ambient_env_across_units() {
    let (ctx, _io) = context();
    // Unit 1 defines; unit 2 (separately compiled) reads and mutates.
    run_unit(&ctx, "a", "(def x 41)").unwrap();
    let v = run_unit(&ctx, "b", "(set! x (+ x 1)) x").unwrap();
    assert_eq!(v, Value::Integer(42));
}

#[test]
fn repl_shaped_form_stream_shares_one_context() {
    let (ctx, _io) = context();
    // The REPL feeds one form at a time; state must accumulate.
    // (def form returns the bound value, same as the AST path.)
    assert_eq!(
        run_unit(&ctx, "r", "(def acc 10)").unwrap(),
        Value::Integer(10)
    );
    run_unit(&ctx, "r", "(defun bump () (set! acc (+ acc 1)) acc)").unwrap();
    assert_eq!(run_unit(&ctx, "r", "(bump)").unwrap(), Value::Integer(11));
    assert_eq!(run_unit(&ctx, "r", "(bump)").unwrap(), Value::Integer(12));
    assert_eq!(run_unit(&ctx, "r", "acc").unwrap(), Value::Integer(12));
}

#[test]
fn macros_defined_in_an_earlier_unit_expand_in_a_later_one() {
    let (ctx, _io) = context();
    run_unit(&ctx, "m", "(defmacro twice [form] (list 'list form form))").unwrap();
    let v = run_unit(&ctx, "u", "(twice (+ 1 2))").unwrap();
    assert_eq!(
        v,
        Value::from_spine(Arc::new(im::vector![Value::Integer(3), Value::Integer(3)]))
    );
}

#[test]
fn function_values_cross_units_stay_callable() {
    let (ctx, _io) = context();
    run_unit(
        &ctx,
        "a",
        "(defun mk (k) (fn (x) (+ x k))) (def add10 (mk 10))",
    )
    .unwrap();
    let v = run_unit(&ctx, "b", "(call add10 5)").unwrap();
    assert_eq!(v, Value::Integer(15));
}

#[test]
fn errors_from_the_vm_path_carry_source_spans() {
    let (ctx, _io) = context();
    let error = run_unit(&ctx, "e", "(undefined-symbol)").unwrap_err();
    assert!(matches!(error, EvalError::SymbolNotFound(..)), "{error:?}");
}

#[test]
fn condition_restart_survives_compiled_execution() {
    let (ctx, _io) = context();
    // The handler re-signals :recovered; with no outer handler that
    // condition propagates out of with-handlers. The observable is the
    // error being a typed condition, not a crash or a string.
    let result = run_unit(
        &ctx,
        "cond",
        "(with-handlers ((oops (fn (c) (error! 'recovered))))\n\
          (error! 'oops)\n\
          :unreachable)",
    );
    assert!(
        matches!(&result, Err(EvalError::Condition { .. })),
        "{result:?}"
    );
}

// ── WP-02: compiler environment isolation ──────────────────────────
// The frontend bundle installs into a private compiler env sibling to
// the user root under the shared base. User definitions of names the
// frontend resolves (get, map, …) are allowed everywhere and change
// nothing about how the next form compiles; the reserved-name table is
// gone, not widened.

#[test]
fn require_refer_may_shadow_frontend_globals_and_user_calls_use_user_binding() {
    let io = Arc::new(BufferIoHost::with_files(vec![(
        "/contracts/shadowing.zio".into(),
        "(module shadowing (export [get]))\n(defun get (k m) (str \"user-get:\" k \":\" m))".into(),
    )]));
    let roots = ModuleRoots::new_with_io(vec![PathBuf::from("/contracts")], io.as_ref())
        .expect("virtual module root");
    let ctx = bootstrap::language_context_with_io(roots, io.clone()).expect("language context");
    let module =
        bytecode::compile_source(&ctx, "load-shadowing", "(require [shadowing :refer [get]])")
            .and_then(|m| bytecode::execute_module(&ctx, &m))
            .unwrap_or_else(|e| panic!("require with shadowing refer refused: {e:?}"));
    let _ = module;
    // The user's own calls resolve to the user binding.
    let value = bytecode::compile_source(&ctx, "use-user-get", "(get \"k\" \"m\")")
        .and_then(|m| bytecode::execute_module(&ctx, &m))
        .unwrap();
    assert_eq!(value, Value::String("user-get:k:m".into()));
    // A later unit still compiles and runs: the compiler's own `(get s
    // :env)` calls resolved the native, not the 4-arity user binding.
    let later = bytecode::compile_source(
        &ctx,
        "later-unit",
        "(defun later () (map (fn (x) (* x 2)) [1 2 3])) (later)",
    )
    .and_then(|m| bytecode::execute_module(&ctx, &m))
    .unwrap_or_else(|e| panic!("compilation after shadowing broke: {e:?}"));
    assert_eq!(
        later,
        Value::from_spine(Arc::new(im::vector![
            Value::Integer(2),
            Value::Integer(4),
            Value::Integer(6)
        ]))
    );
}

// ── ADR-098: 文件模块的唯一头形态 ──────────────────────────────────
// 一个可导入文件的第一形式是唯一字面模块头；其后同级顶层 form 是模块
// 体。无头文件只是脚本，不是可导入模块（旧的包裹式与无头 `(export …)`
// 约定同批清退）。

#[test]
fn file_module_header_exports_through_every_require_shape() {
    let io = Arc::new(BufferIoHost::with_files(vec![
        (
            "/contracts/wrapped.zio".into(),
            "(module wrapped (export [double]))\n(defun double (x) (* 2 x))".into(),
        ),
        (
            "/contracts/export-call.zio".into(),
            "(module export-call (export [triple]))\n(defun triple (x) (* 3 x))".into(),
        ),
    ]));
    let roots = ModuleRoots::new_with_io(vec![PathBuf::from("/contracts")], io.as_ref())
        .expect("virtual module root");
    let ctx = bootstrap::language_context_with_io(roots, io.clone()).expect("language context");

    let run = |unit: &str, src: &str| -> Value {
        bytecode::compile_source(&ctx, unit, src)
            .and_then(|m| bytecode::execute_module(&ctx, &m))
            .unwrap_or_else(|e| panic!("{unit}: {e:?}"))
    };

    // :refer 路径。
    let value = run(
        "use-wrapped-refer",
        "(require [wrapped :refer [double]]) (double 21)",
    );
    assert_eq!(value, Value::Integer(42));
    // 限定名路径。
    let value = run(
        "use-wrapped-qualified",
        "(require [wrapped]) (wrapped/double 21)",
    );
    assert_eq!(value, Value::Integer(42));
    // 头部 export 的第二个模块照常导出。
    let value = run(
        "use-export-call",
        "(require [export-call :refer [triple]]) (triple 7)",
    );
    assert_eq!(value, Value::Integer(21));
    // :as 别名是 scope 前缀，不落裸名。
    let value = run("use-wrapped-as", "(require [wrapped :as w]) (w/double 21)");
    assert_eq!(value, Value::Integer(42));
    // 重复 require 幂等，仍取缓存模块。
    let value = run(
        "require-twice",
        "(require [wrapped]) (require [wrapped :refer [double]]) (double 10)",
    );
    assert_eq!(value, Value::Integer(20));
}

#[test]
fn headerless_file_is_a_script_not_an_importable_module() {
    // ADR-098: 无头文件只是脚本；顶层 `(export …)` 属声明，脚本不得有，
    // `require` 装载它之前就被类型化拒绝。
    let io = Arc::new(BufferIoHost::with_files(vec![(
        "/contracts/plain.zio".into(),
        "(defun quad (x) (* 4 x)) (export quad)".into(),
    )]));
    let roots = ModuleRoots::new_with_io(vec![PathBuf::from("/contracts")], io.as_ref())
        .expect("virtual module root");
    let ctx = bootstrap::language_context_with_io(roots, io.clone()).expect("language context");
    let error = bytecode::compile_source(
        &ctx,
        "use-plain",
        "(require [plain :refer [quad]]) (quad 3)",
    )
    .and_then(|m| bytecode::execute_module(&ctx, &m))
    .expect_err("a headerless file must not load as a module");
    let message = error.to_string();
    assert!(
        message.contains("not an importable module") || message.contains("module header"),
        "the refusal must name the missing header: {message}"
    );
}

#[test]
fn top_level_def_of_a_frontend_global_keeps_later_units_compiling() {
    let (ctx, _io) = context();
    let first = run_unit(&ctx, "def-get", "(defun get (a) a) (get :kept)")
        .unwrap_or_else(|e| panic!("defining get refused: {e:?}"));
    assert_eq!(first.to_string(), ":kept");
    // The next unit compiles through the frontend whose internal `(get …)`
    // calls still resolve the native binding.
    let second = run_unit(&ctx, "after-def", "(defun pair () [(get 1) (mod 7 2)])").unwrap();
    let _ = second;
    let third = run_unit(&ctx, "call-pair", "(pair)").unwrap();
    assert_eq!(
        third,
        Value::Vector(Arc::new(im::vector![Value::Integer(1), Value::Integer(1)]))
    );
}

#[test]
fn compiler_private_helpers_are_not_user_visible() {
    let (ctx, _io) = context();
    let error = run_unit(&ctx, "reach-in", "(zc-emit nil nil)").unwrap_err();
    assert!(
        matches!(error, EvalError::SymbolNotFound(..)),
        "compiler helper leaked into user lookup: {error:?}"
    );
    // The frontend still resolves them, in its own env.
    // B5 (ADR-044): bundle functions live in the function slot — head
    // order with the value slot as the pre-flip fallback.
    assert!(ctx.compiler_env.get_fn("zc-emit").is_some());
    assert!(ctx.compiler_env.get_fn("zio--compile").is_some());
}

#[test]
fn user_macros_stay_visible_to_the_compiler_across_shadowing() {
    let (ctx, _io) = context();
    // The user shadows `count`, then defines and uses a macro. The
    // compiler must still find the macro through the user env while its
    // own `count` calls resolve the native.
    let value = run_unit(
        &ctx,
        "macro-under-shadow",
        "(defun count (x) :user-count)\n\
         (defmacro twice [x] (list 'do x x))\n\
         (def n 0)\n\
         (twice (set! n (+ n 1)))\n\
         [n (count nil)]",
    )
    .unwrap_or_else(|e| panic!("macro under shadowing failed: {e:?}"));
    assert_eq!(
        value,
        Value::Vector(Arc::new(im::vector![
            Value::Integer(2),
            Value::Keyword("user-count".into())
        ]))
    );
}

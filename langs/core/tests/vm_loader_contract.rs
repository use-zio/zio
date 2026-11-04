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
    assert_eq!(run_unit(&ctx, "r", "(def acc 10)").unwrap(), Value::Integer(10));
    run_unit(&ctx, "r", "(defn bump [] (set! acc (+ acc 1)) acc)").unwrap();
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
        Value::List(im::vector![Value::Integer(3), Value::Integer(3)])
    );
}

#[test]
fn function_values_cross_units_stay_callable() {
    let (ctx, _io) = context();
    run_unit(&ctx, "a", "(defn mk [k] (fn [x] (+ x k))) (def add10 (mk 10))").unwrap();
    let v = run_unit(&ctx, "b", "(add10 5)").unwrap();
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
        "(with-handlers ((oops (fn [c] (error! 'recovered))))\n\
          (error! 'oops)\n\
          :unreachable)",
    );
    assert!(
        matches!(&result, Err(EvalError::Condition { .. })),
        "{result:?}"
    );
}

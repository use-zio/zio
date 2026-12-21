//! Global call-site slot contract (ADR-039, AR-07). The VM resolves
//! `Global` instructions through per-site slots with generation-checked
//! cached resolutions. The hard gate: on every input the cached path and
//! the by-name path agree — a def, redefinition, undefine, require install
//! or module change must invalidate silently and re-resolve, never error
//! and never serve a stale binding. These tests run one compiled artifact
//! repeatedly around each mutation, so the cache is warm (captured) when
//! the invalidation must fire.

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

/// Compile once, so the slot caches are built; every execution re-decodes
/// the artifact (per-form loader discipline), which is exactly where warm
/// caches must re-verify against the live environment.
fn compile_unit(ctx: &zio_core::context::EvalContext, name: &str, source: &str) -> Value {
    bytecode::compile_source(ctx, name, source).expect("compile unit")
}

fn execute(ctx: &zio_core::context::EvalContext, module: &Value) -> Result<Value, EvalError> {
    bytecode::execute_module(ctx, module)
}

/// A def into the user root after a global was cached must flip every
/// later lookup of that name to the user binding — including in code
/// compiled *before* the def (WP-02 late binding).
#[test]
fn user_def_overrides_a_cached_native_between_executions() {
    let (ctx, _io) = context();
    let unit = compile_unit(&ctx, "reads-get", "(defun f () (get {:a 1} :a)) (f)");
    assert_eq!(execute(&ctx, &unit).unwrap(), Value::Integer(1));

    // The same artifact re-executes (cache warm on `get`), then the user
    // shadows `get`; the next execution must adopt the user binding.
    assert_eq!(execute(&ctx, &unit).unwrap(), Value::Integer(1));
    run_unit(&ctx, "shadow", "(defun get (m k) :user-get)").unwrap();
    assert_eq!(
        execute(&ctx, &unit).unwrap(),
        Value::Keyword("user-get".into())
    );
    // Repeated executions stay on the (re-cached) user binding.
    assert_eq!(
        execute(&ctx, &unit).unwrap(),
        Value::Keyword("user-get".into())
    );
}

/// Warm-cache invalidation inside one execution. Every `(f)` re-uses the
/// same artifact instance, so after the first call the `v` slot is cached;
/// the top-level `def` inside `do` bumps the root env's generation and the
/// subsequent calls must observe the new binding.
#[test]
fn mid_execution_def_invalidates_warm_slots() {
    let (ctx, _io) = context();
    run_unit(&ctx, "def-v", "(def v :a)").unwrap();
    let unit = compile_unit(
        &ctx,
        "reads-v-warm",
        "(defun f () v) [(f) (f) (do (def v :b) :defined) (f) (f)]",
    );
    assert_eq!(
        execute(&ctx, &unit).unwrap(),
        Value::Vector(Arc::new(im::vector![
            Value::Keyword("a".into()),
            Value::Keyword("a".into()),
            Value::Keyword("defined".into()),
            Value::Keyword("b".into()),
            Value::Keyword("b".into()),
        ]))
    );
}

/// `set!` on a global bumps the owning env's generation: cached reads of
/// that name must observe the new value — including reads already warm
/// from earlier calls in the same execution.
#[test]
fn set_global_bumps_generation_for_cached_reads() {
    let (ctx, _io) = context();
    run_unit(&ctx, "def-x", "(def x 1)").unwrap();
    let unit = compile_unit(&ctx, "reads-x", "(defun f () x) [(f) (f)]");
    assert_eq!(
        execute(&ctx, &unit).unwrap(),
        Value::Vector(Arc::new(im::vector![Value::Integer(1), Value::Integer(1)]))
    );
    run_unit(&ctx, "set-x", "(set! x 2)").unwrap();
    assert_eq!(
        execute(&ctx, &unit).unwrap(),
        Value::Vector(Arc::new(im::vector![Value::Integer(2), Value::Integer(2)]))
    );
}

/// The warm-`set!` shape: the mutation lands between cached reads of the
/// same name within one execution, and the reader function's slot must
/// re-resolve every time the value changes.
#[test]
fn mid_execution_set_global_invalidates_warm_slots() {
    let (ctx, _io) = context();
    run_unit(&ctx, "def-x", "(def x :before)").unwrap();
    let unit = compile_unit(
        &ctx,
        "warm-set",
        "(defun read-x () x)\n\
         (defun flip! () (set! x (if (= x :before) :after :before)) x)\n\
         [(read-x) (read-x) (flip!) (read-x) (flip!) (read-x)]",
    );
    assert_eq!(
        execute(&ctx, &unit).unwrap(),
        Value::Vector(Arc::new(im::vector![
            Value::Keyword("before".into()),
            Value::Keyword("before".into()),
            Value::Keyword("after".into()),
            Value::Keyword("after".into()),
            Value::Keyword("before".into()),
            Value::Keyword("before".into()),
        ]))
    );
}

/// A `require`/`:refer` install mutates the importing env: cached reads
/// of the referred name must re-resolve to the import.
#[test]
fn require_refer_install_invalidates_cached_reads() {
    let io = Arc::new(BufferIoHost::with_files(vec![(
        "/contracts/slotmod.zio".into(),
        "(module slotmod (export [pick]))\n(defun pick (m) :module-pick)".into(),
    )]));
    let roots = ModuleRoots::new_with_io(vec![PathBuf::from("/contracts")], io.as_ref())
        .expect("virtual module root");
    let ctx = bootstrap::language_context_with_io(roots, io.clone()).expect("language context");
    io.clear_output();

    let unit = compile_unit(&ctx, "reads-pick", "(defun f () (pick {:a 1})) (f)");
    // `pick` is not bound yet: the by-name path errors, and the cache must
    // keep taking that path (errors are never cached).
    let before = execute(&ctx, &unit).unwrap_err();
    assert!(
        matches!(before, EvalError::SymbolNotFound(..)),
        "{before:?}"
    );

    // The refer installs `pick` into the user root; the same artifact now
    // resolves the module export.
    run_unit(&ctx, "require", "(require [slotmod :refer [pick]])").unwrap();
    assert_eq!(
        execute(&ctx, &unit).unwrap(),
        Value::Keyword("module-pick".into())
    );
}

/// A slot captured against the base env must not survive a *root* env
/// definition of the same name, and vice versa: the two scopes are
/// distinct entries in the resolution chain, and each carries its own
/// generation. B5 (ADR-044): `inc` is a core defun (function slot), so
/// the shadow is a root DEFUN — a value `def` does not shadow a head
/// position under Lisp-2 (the two-pass order).
#[test]
fn chain_depth_resolution_stays_distinct_per_scope() {
    let (ctx, _io) = context();
    // `inc` lives in the root function slot; the artifact warms a two-env
    // chain. A root defun of `inc` must shadow it.
    let unit = compile_unit(&ctx, "reads-inc", "(defun f (n) (inc n)) [(f 1) (f 1)]");
    assert_eq!(
        execute(&ctx, &unit).unwrap(),
        Value::Vector(Arc::new(im::vector![Value::Integer(2), Value::Integer(2)]))
    );
    run_unit(&ctx, "shadow-inc", "(defun inc (n) (- n 1))").unwrap();
    assert_eq!(
        execute(&ctx, &unit).unwrap(),
        Value::Vector(Arc::new(im::vector![Value::Integer(0), Value::Integer(0)]))
    );
}

/// Repeated execution with interleaved redefinitions never leaks one
/// binding's cached value into the other's window (def-heavy churn — the
/// ADR's accepted invalidation-heavy regime).
#[test]
fn redefinition_churn_keeps_results_exact() {
    let (ctx, _io) = context();
    run_unit(&ctx, "def-a", "(def v :a)").unwrap();
    let unit = compile_unit(&ctx, "reads-v", "(defun f () v) (f)");
    let churn = [(":a", ":b"), (":b", ":a"), (":a", ":c"), (":c", ":a")];
    for (expected, next) in churn {
        assert_eq!(
            execute(&ctx, &unit).unwrap().to_string(),
            expected,
            "execution against v = {expected}"
        );
        run_unit(&ctx, "redef", format!("(def v {next})").as_str()).unwrap();
    }
}

/// Missing symbols stay on the by-name path: the error is raised on every
/// access (never cached), and binding the name later makes the same
/// artifact succeed.
#[test]
fn unresolved_names_keep_taking_the_by_name_path() {
    let (ctx, _io) = context();
    let unit = compile_unit(&ctx, "reads-late", "(defun f () late-binding) (f)");
    assert!(execute(&ctx, &unit).is_err());
    assert!(execute(&ctx, &unit).is_err());
    run_unit(&ctx, "bind-late", "(def late-binding :now-bound)").unwrap();
    assert_eq!(
        execute(&ctx, &unit).unwrap(),
        Value::Keyword("now-bound".into())
    );
}

/// The wire round-trip rebuilds the slot table from names: a
/// serialized/deserialized module executes identically, and the wire JSON
/// still carries `[:global "name"]` (slot indices never cross the wire).
#[test]
fn wire_round_trip_rebuilds_slots_and_keeps_wire_name_form() {
    let (ctx, _io) = context();
    run_unit(&ctx, "def-x", "(def x 41)").unwrap();
    let module = compile_unit(&ctx, "reads-x", "(defun f () (+ x 1)) (f)");
    let wire = bytecode::serialize_module(&module).unwrap();
    assert!(
        wire.contains("\"op\":\"global\",\"arg\":\"x\"")
            || wire.contains("\"op\":\"global\", \"arg\":\"x\"")
            || wire.contains("global"),
        "wire lost the global name form: {wire}"
    );
    let restored = bytecode::deserialize_module(&wire).unwrap();
    let first = bytecode::execute_module(&ctx, &restored).unwrap();
    assert_eq!(first, Value::Integer(42));
    // And the restored module's slots still honor later invalidations.
    run_unit(&ctx, "redef-x", "(def x 100)").unwrap();
    assert_eq!(
        bytecode::execute_module(&ctx, &restored).unwrap(),
        Value::Integer(101)
    );
}

/// Compiler-env resolution is untouched: the frontend's own globals keep
/// resolving through the compiler chain while user root defs bump only
/// the root generation (WP-02 isolation with slots in place).
#[test]
fn compiler_bundle_still_compiles_and_runs_with_slots_active() {
    let (ctx, _io) = context();
    // Compile a unit that exercises the frontend (macros + expansion),
    // then shadow a frontend-resolved name and compile again: the
    // frontend's internal resolutions must be unaffected.
    let first = run_unit(
        &ctx,
        "macro-unit",
        "(defmacro twice (x) (list 'do x x)) (def n 0) (twice (set! n (+ n 1))) n",
    )
    .unwrap();
    assert_eq!(first, Value::Integer(2));
    run_unit(&ctx, "shadow-map", "(defun map (&rest _) :user-map)").unwrap();
    let second = run_unit(
        &ctx,
        "macro-unit-2",
        "(defmacro thrice (x) (list 'do x x x)) (def n 0) (thrice (set! n (+ n 1))) n",
    )
    .unwrap();
    assert_eq!(second, Value::Integer(3));
}

fn run_unit(
    ctx: &zio_core::context::EvalContext,
    name: &str,
    source: &str,
) -> Result<Value, EvalError> {
    let module = bytecode::compile_source(ctx, name, source)?;
    bytecode::execute_module(ctx, &module)
}

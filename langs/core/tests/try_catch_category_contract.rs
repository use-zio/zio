//! Contract: `catch` selector validation is identical on every face.
//! ADR-087 决定 2: the frozen R-ERR-05 names (plus the ADR-088/091 extent
//! categories) stay category clauses; any OTHER symbol or keyword in the
//! type position is a CLASS selector that resolves as an ordinary value
//! ONCE per try, BEFORE the protected body — an unbound name fails with
//! its own resolution error, a value that is not a class under the
//! kernel Error root gets the typed selector rejection. A non-symbol
//! selector is a typed parse error. An unknown name is never a silently
//! dead handler clause.

use std::sync::Arc;

use zio_core::bootstrap::{ModuleRoots, language_context};
use zio_core::bytecode;
use zio_core::interpreter;
use zio_core::io::BufferIoHost;
use zio_core::value::Value;

fn ctx() -> zio_core::context::EvalContext {
    language_context(ModuleRoots::empty()).expect("bootstrap context")
}

fn ast_face(source: &str) -> Result<Value, String> {
    interpreter::eval_source(&ctx(), "catch.zio", source).map_err(|e| e.to_string())
}

fn vm_face(source: &str) -> Result<Value, String> {
    bytecode::run_source(&ctx(), "catch.zio", source).map_err(|e| e.to_string())
}

const UNKNOWN_IN_DEAD_BODY: &str = "(try 1 (catch nope 2 3))";
const UNKNOWN_CATCHING_REAL_ERROR: &str = "(try (/ 1 0) (catch nope 2))";

#[test]
fn unknown_selector_name_resolves_as_a_class_value_on_every_face() {
    // `(catch nope ...)` is a CLASS selector: `nope` resolves as an
    // ordinary value BEFORE the protected body, so the unbound name
    // fails with its own resolution error — before the body runs (the
    // second case's division never executes) and with the same
    // diagnostic family on both faces.
    for source in [UNKNOWN_IN_DEAD_BODY, UNKNOWN_CATCHING_REAL_ERROR] {
        let ast = ast_face(source).expect_err("AST face must reject an unbound selector");
        let vm = vm_face(source).expect_err("bytecode face must reject an unbound selector");
        assert!(
            ast.contains("symbol not found") && ast.contains("nope"),
            "AST face resolution error names the selector; got: {ast}"
        );
        assert!(
            vm.contains("symbol not found") && vm.contains("nope"),
            "bytecode face resolution error names the selector; got: {vm}"
        );
    }
}

#[test]
fn bound_non_class_selector_keeps_the_typed_rejection_on_every_face() {
    // A name that RESOLVES but is not a class under the kernel Error
    // root keeps the typed selector rejection, before the protected
    // body — on both faces.
    let source = "(do (def not-a-class 7) (try 1 (catch not-a-class 2)))";
    let ast = ast_face(source).expect_err("AST face typed selector rejection");
    assert!(
        ast.contains("catch class selector must be a class under the kernel Error root"),
        "got: {ast}"
    );
    let vm = vm_face(source).expect_err("bytecode face typed selector rejection");
    assert!(
        vm.contains("catch class selector must be a class under the kernel Error root"),
        "got: {vm}"
    );
}

#[test]
fn non_symbol_category_is_an_error_on_every_face() {
    for source in ["(try 1 (catch \"nope\" 2))", "(try 1 (catch 3 2))"] {
        let ast = ast_face(source).expect_err("AST face must reject non-symbol category");
        assert!(
            ast.contains("catch condition type must be a symbol or keyword"),
            "got: {ast}"
        );
        let vm = vm_face(source).expect_err("bytecode face must reject non-symbol category");
        assert!(
            vm.contains("catch condition type must be a symbol or keyword"),
            "got: {vm}"
        );
    }
}

#[test]
fn every_known_category_behaves_alike_on_every_face() {
    // Handler runs and returns its body's value; the try value is dropped.
    // Each category gets its own natural trigger: (error "boom") produces
    // a custom error that only matches any/error, while the typed
    // categories need the runtime condition they name (probed via the
    // release CLI before writing the table).
    for (category, trigger) in [
        ("any", "(error \"boom\")"),
        ("error", "(error \"boom\")"),
        ("symbol-not-found", "undefined-fn-xyz"),
        ("uninitialized-binding", "(def pending pending)"),
        ("type-error", "(+ 1 \"x\")"),
        ("wrong-arg-count", "((fn (a b) a) 1)"),
        ("division-by-zero", "(/ 1 0)"),
    ] {
        let source = format!("(try {trigger} (catch {category} 42))");
        let vm = vm_face(&source).expect("known category compiles and catches");
        assert_eq!(
            vm,
            Value::Integer(42),
            "category {category} caught on VM face"
        );
        let ast = ast_face(&source).expect("known category catches on AST face");
        assert_eq!(
            ast,
            Value::Integer(42),
            "category {category} caught on AST face"
        );
    }
}

#[test]
fn known_category_with_error_binding_binds_the_error_object_on_every_face() {
    // FIX-CATCH-BIND landed on both faces: a CATEGORY clause binds the
    // error-object map ({:type <category> :message <rendered>}, the
    // object zos_forms.rs error_object builds) — only a CLASS clause
    // binds the projected condition instance (class_catch_contract.rs).
    // `*error*` keeps carrying the rendered message string on every face.
    let source = "(try (/ 1 0) (catch division-by-zero e (get e :type)))";
    let vm = vm_face(source).expect("three-element catch with binding");
    assert_eq!(
        vm,
        Value::String("division-by-zero".into()),
        "VM category clause binds the error-object map"
    );
    let ast = ast_face(source).expect("AST face same shape");
    assert_eq!(
        ast,
        Value::String("division-by-zero".into()),
        "AST category clause binds the error-object map"
    );
    let starred = "(try (/ 1 0) (catch division-by-zero e *error*))";
    let vm = vm_face(starred).expect("*error* binding");
    assert_eq!(
        vm,
        Value::String("division by zero at line 1, col 6".into()),
        "VM *error* is the message"
    );
    let ast = ast_face(starred).expect("AST face same shape");
    assert!(
        matches!(ast, Value::String(_)),
        "AST *error* is the message: {ast:?}"
    );
}

/// Mixed catch / restart-case / dynamic-wind nesting on the unified
/// kernel: an unwind episode walks ONE dynamic chain in push order, so
/// the innermost boundary of any kind consumes the error first. Each case
/// pins the observable order (the wind's `after` hook prints before the
/// catch clause runs, whatever sits between them) through a compiled,
/// wire-transported module.
#[test]
fn mixed_catch_restart_extent_boundaries_unwind_in_push_order() {
    let cases: [(&str, Value, &str); 4] = [
        // 1. wind inside try: the error unwinds the extent first — the
        //    after hook runs, then the catch catches outside the wind.
        (
            "(try (dynamic-wind (fn () nil) (fn () (error! 'boom \"x\")) (fn () (println \"after\"))) (catch any :caught))",
            Value::Keyword("caught".into()),
            "after\n",
        ),
        // 2. catch inside wind: the catch wins inside the thunk, the
        //    extent stays live and its after runs on the normal exit.
        (
            "(dynamic-wind (fn () nil) (fn () (try (error! 'boom \"x\") (catch any :inner))) (fn () (println \"after\")))",
            Value::Keyword("inner".into()),
            "after\n",
        ),
        // 3. restart clause arity mismatch: the walk pops past the
        //    restart case (0 args offered, 1 declared), then the extent,
        //    then the catch.
        (
            "(try (dynamic-wind (fn () nil) (fn () (restart-case (error! 'boom \"x\") (r [x] :restart))) (fn () (println \"after\"))) (catch any :caught))",
            Value::Keyword("caught".into()),
            "after\n",
        ),
        // 4. cross-activation: the catch lives in the caller, the extent
        //    in the callee — the callee's after runs before the caller's
        //    catch clause.
        (
            "(defun f () (dynamic-wind (fn () nil) (fn () (error! 'boom \"x\")) (fn () (println \"after\")))) (try (f) (catch any :caught))",
            Value::Keyword("caught".into()),
            "after\n",
        ),
    ];
    for (i, (source, expected, expected_output)) in cases.iter().enumerate() {
        let io = Arc::new(BufferIoHost::default());
        let ctx = zio_core::bootstrap::language_context_with_io(
            zio_core::bootstrap::ModuleRoots::empty(),
            io.clone(),
        )
        .expect("bootstrap context");
        let compiler =
            zio_core::bootstrap::language_context(zio_core::bootstrap::ModuleRoots::empty())
                .expect("compiler bootstrap");
        let compiled = bytecode::compile_source(&compiler, "mixed.zio", source)
            .unwrap_or_else(|e| panic!("case {i} must compile: {e}"));
        let wire = bytecode::serialize_module(&compiled).expect("portable module");
        let module = bytecode::deserialize_module(&wire).expect("wire roundtrip");
        io.clear_output();
        let value =
            bytecode::execute_module(&ctx, &module).unwrap_or_else(|e| panic!("case {i}: {e}"));
        assert_eq!(&value, expected, "case {i} result");
        assert_eq!(&io.get_output(), expected_output, "case {i} unwind order");
    }
}

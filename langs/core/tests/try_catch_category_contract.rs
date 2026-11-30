//! Contract: `catch` category names must be validated by the bytecode
//! compiler exactly like the AST/interpreter face does
//! (special/zos_forms.rs `parse_catch_clause`). An unknown category is
//! a typed `invalid form` error at compile time — never a silently dead
//! handler clause (the pre-fix bytecode face installed the clause under
//! a type name `extract_error_type` could never produce, so it never
//! matched and errors propagated uncaught).

use zio_core::bootstrap::{ModuleRoots, language_context};
use zio_core::bytecode;
use zio_core::interpreter;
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
fn unknown_catch_category_is_an_error_on_every_face() {
    for source in [UNKNOWN_IN_DEAD_BODY, UNKNOWN_CATCHING_REAL_ERROR] {
        // AST/interpreter face is the semantic baseline.
        let ast = ast_face(source).expect_err("AST face must reject unknown category");
        // Bytecode face must reject the same shape, same way.
        let vm = vm_face(source).expect_err("bytecode face must reject unknown category");
        assert!(
            ast.contains("unknown condition type"),
            "AST face diagnostic names the problem; got: {ast}"
        );
        assert!(
            vm.contains("unknown condition type"),
            "bytecode face diagnostic names the problem; got: {vm}"
        );
        assert!(
            vm.contains("nope"),
            "bytecode diagnostic quotes the offending category; got: {vm}"
        );
    }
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
        ("wrong-arg-count", "((fn [a b] a) 1)"),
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
fn known_category_with_error_binding_still_works_on_bytecode_face() {
    // NOTE: the three-element shape (catch type e body) binds a DIFFERENT
    // `e` per face on the pre-FIX-CATCH-BIND compiler: the AST face binds
    // an error-object map (zos_forms.rs error_object), the bytecode face
    // never binds `e` at all (engine.rs:2992-2995 only sets *error*), so
    // `e` resolves to the global Euler constant (builtins/numeric.rs:2683,
    // prints `#<native e>`). That divergence is FIX-CATCH-BIND — out of
    // scope here. This contract pins what all faces already agree on:
    // *error* carries the rendered message string.
    let source = "(try (/ 1 0) (catch division-by-zero e *error*))";
    let vm = vm_face(source).expect("three-element catch with binding");
    assert_eq!(
        vm,
        Value::String("division by zero at line 1, col 6".into()),
        "VM *error* is the message"
    );
    let ast = ast_face(source).expect("AST face same shape");
    assert!(
        matches!(ast, Value::String(_)),
        "AST *error* is the message: {ast:?}"
    );
}

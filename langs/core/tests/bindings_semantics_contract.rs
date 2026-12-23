//! Binding semantics contract (ADR-002): grouped-pair sections and the
//! parallel `let` split, through three public entry points. The interpreter
//! API delegates to the VM. Compare AST and bytecode in independent contexts
//! for tests that mutate global or captured state.
//!
//! Pinned semantics:
//! - `let` binds in parallel: every initializer is evaluated in the OUTER
//!   environment, then the bindings become visible together — the CL /
//!   Scheme / Clojure semantics. An init that references an earlier
//!   sibling sees the outer binding or is a typed unbound error;
//! - `let*` binds sequentially: each initializer sees the bindings
//!   before it;
//! - paired sections `(let ((x 1) (y 2)) …)` are the ONLY `let`/`let*`
//!   shape (ADR-002); the flat `[x 1 y 2]` vector and `(x 1 y 2)`
//!   list sections are retired and refused, never re-interpreted;
//! - destructuring patterns ride the paired name slot; pattern groups stay
//!   independent (a pattern's extraction cannot see another group's
//!   bindings), while a pattern's own extraction chain is sequential;
//! - closures created by an initializer capture the OUTER environment, so
//!   a `fn` body that references a sibling binding is equally unbound —
//!   sequential dependency belongs to `let*`;
//! - `loop` keeps parallel entry bindings (grouped shape accepted, strict
//!   symbol contract and an implicit sequence);
//! - a `let` body is an implicit progn; an empty section binds nothing;
//! - form errors precede evaluation: a non-symbol, non-pattern name slot
//!   is a typed rejection even when an initializer itself would fail.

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

fn eval_on_faces(ctx: &EvalContext, src: &str) -> Vec<Result<Value, EvalError>> {
    vec![
        bootstrap::eval_source(ctx, "probe", src),
        interpreter::eval_source(ctx, "probe", src),
        bytecode::run_source(ctx, "probe", src),
    ]
}

fn assert_faces_value(ctx: &EvalContext, src: &str, expected: &str) {
    for (face, result) in eval_on_faces(ctx, src).into_iter().enumerate() {
        let value = result.unwrap_or_else(|e| panic!("face {face}: {src} failed: {e}"));
        assert_eq!(value.to_string(), expected, "face {face}: {src}");
    }
}

fn assert_faces_error(ctx: &EvalContext, src: &str, needle: &str) {
    for (face, result) in eval_on_faces(ctx, src).into_iter().enumerate() {
        let error = result.expect_err(&format!("face {face}: {src} should fail"));
        let message = error.to_string();
        assert!(
            message.contains(needle),
            "face {face}: {src} — expected {needle:?} in {message:?}"
        );
    }
}

#[test]
fn ast_and_bytecode_agree_on_captured_bindings_in_fresh_environments() {
    for (src, expected) in [
        (
            "(def x 40) (let ((x 1) (f (fn () x))) [x (call f)])",
            "[1 40]",
        ),
        (
            "(def x 40) (let* ((x 1) (f (fn () x))) [x (call f)])",
            "[1 1]",
        ),
        (
            "(def x 40) (loop ((x 2) (f (fn () x))) [x (call f)])",
            "[2 40]",
        ),
        (
            "(let ((x 1)) (flet ((x () 2)) (let ((bump (fn () (set! x (+ x (x)))))) (call bump) (call bump) [x (call #'x)])))",
            "[5 2]",
        ),
        (
            "(def x 40) (defsyntax pair () ((_ a) (let ((x 1) (f (fn () x))) [x (call f) a]))) (let ((x 7)) (pair x))",
            "[1 40 7]",
        ),
    ] {
        let (ast, _) = context();
        let (vm, _) = context();
        let left = bootstrap::eval_source(&ast, "capture", src)
            .unwrap_or_else(|e| panic!("AST: {src}: {e}"));
        let right =
            bytecode::run_source(&vm, "capture", src).unwrap_or_else(|e| panic!("VM: {src}: {e}"));
        crate::face_support::assert_same_observation(&left, &right, src);
        assert_eq!(left.to_string(), expected, "{src}");
    }
}

#[test]
fn let_binds_in_parallel_seeing_the_outer_binding() {
    let (ctx, _io) = context();
    bootstrap::eval_source(&ctx, "probe", "(def x 99)").unwrap();
    // The paired section is the only shape; `y`'s initializer sees the
    // OUTER x (intentional sibling reference — do not "fix" it).
    assert_faces_value(&ctx, "(let ((x 1) (y x)) y)", "99");
    // The retired flat sections are typed refusals, not aliases.
    assert_faces_error(
        &ctx,
        "(let [x 1 y x] y)",
        "bindings must be a list of (name init) pairs",
    );
    assert_faces_error(&ctx, "(let (x 1 y x) y)", "binding pairs must be lists");
    // A sibling reference with no outer binding is a typed miss.
    assert_faces_error(
        &ctx,
        "(let ((x 1) (y never-bound)) y)",
        "symbol not found: never-bound",
    );
}

#[test]
fn let_star_binds_sequentially() {
    let (ctx, _io) = context();
    bootstrap::eval_source(&ctx, "probe", "(def x 99)").unwrap();
    assert_faces_value(&ctx, "(let* ((x 1) (y x)) y)", "1");
    assert_faces_value(&ctx, "(let* ((x 1) (y (+ x 1)) (z (+ y 1))) z)", "3");
    assert_faces_value(&ctx, "(let* ((y x)) y)", "99");
}

#[test]
fn only_paired_lists_open_binding_sections() {
    let (ctx, _io) = context();
    for head in ["let", "let*", "loop"] {
        for section in ["[]", "[x 1]", "[(x 1)]", "(x 1)", "([x 1])"] {
            let src = format!("({head} {section} 42)");
            assert_faces_error(&ctx, &src, "binding");
        }
        assert_faces_value(&ctx, &format!("({head} () 42)"), "42");
    }
}

#[test]
fn restart_tables_are_parenthesized_and_fixed_arity() {
    let (ctx, _io) = context();
    for table in ["[]", "[v]"] {
        let src = format!("(restart-case (/ 1 0) (ok {table} 42))");
        assert_faces_error(&ctx, &src, "parenthesized");
    }
    for table in ["(&rest xs)", "(& xs)", "(&optional x)", "(&key x)"] {
        let src = format!("(restart-case (/ 1 0) (ok {table} 42))");
        assert_faces_error(&ctx, &src, "fixed arity");
    }
    assert_faces_value(&ctx, "(restart-case (invoke-restart 'ok) (ok () 42))", "42");
    assert_faces_value(
        &ctx,
        "(restart-case (invoke-restart 'ok 40) (ok (x) (+ x 2)))",
        "42",
    );
}

#[test]
fn generic_and_method_tables_require_parentheses() {
    let (ctx, _io) = context();
    assert_faces_error(&ctx, "(defgeneric bad [x])", "parenthesized");
    assert_faces_error(&ctx, "(defgeneric bad (1))", "param name must be a symbol");
    assert_faces_error(&ctx, "(defgeneric bad (x &rest))", "&rest requires");
    assert_faces_value(&ctx, "(defgeneric pair ([x y]))", "nil");

    bootstrap::eval_source(&ctx, "probe", "(defgeneric f (x))").unwrap();
    for src in [
        "(defmethod f [x] x)",
        "(defmethod f :before [(x Integer)] x)",
    ] {
        assert_faces_error(&ctx, src, "parenthesized");
    }
    assert_faces_value(&ctx, "((fn ([x y]) (+ x y)) [40 2])", "42");
}

#[test]
fn grouped_shape_is_the_primary_surface() {
    let (ctx, _io) = context();
    assert_faces_value(&ctx, "(let ((x 1) (y 2)) (+ x y))", "3");
    // Multi-form body: implicit progn.
    assert_faces_value(&ctx, "(let ((a 1)) 8 (+ a 1))", "2");
    // An empty paired section binds nothing; the empty flat vector is the
    // retired shape and stays a typed refusal.
    assert_faces_value(&ctx, "(let () 7)", "7");
    assert_faces_value(&ctx, "(let* () 7)", "7");
    assert_faces_error(
        &ctx,
        "(let [] 7)",
        "bindings must be a list of (name init) pairs",
    );
}

#[test]
fn grouped_sections_validate_their_members() {
    let (ctx, _io) = context();
    // A paired-section member must be a two-element list.
    assert_faces_error(
        &ctx,
        "(let ((x 1) (y)) y)",
        "binding pair must be (name init)",
    );
    assert_faces_error(&ctx, "(let ((x 1) [y 2]) y)", "binding pairs must be lists");
    // A non-symbol, non-pattern name slot is rejected before evaluation.
    assert_faces_error(&ctx, "(let ((5 x)) x)", "binding name must be a symbol");
    // The retired flat vector is refused as a section shape, never read.
    assert_faces_error(
        &ctx,
        "(let [5 x] x)",
        "bindings must be a list of (name init) pairs",
    );
}

#[test]
fn destructuring_patterns_ride_the_paired_section() {
    let (ctx, _io) = context();
    assert_faces_value(&ctx, "(let (([a b] [1 2])) (+ a b))", "3");
    assert_faces_error(
        &ctx,
        "(let [[a b] [1 2]] (+ a b))",
        "bindings must be a list of (name init) pairs",
    );
    assert_faces_value(&ctx, "(let ((n 2) ([a b] [1 2])) (+ n a b))", "5");
    assert_faces_value(&ctx, "(let (({:keys [k]} {:k 7})) k)", "7");
    // Pattern groups are independent: group 2 cannot see group 1's names.
    assert_faces_error(
        &ctx,
        "(let (([a b] [1 2]) (c (+ a 1))) c)",
        "symbol not found: a",
    );
    // let* chains patterns into later inits.
    assert_faces_value(&ctx, "(let* (([a b] [1 2]) (c (+ a b))) c)", "3");
}

#[test]
fn initializer_closures_capture_the_outer_environment() {
    let (ctx, _io) = context();
    // Under parallel let the fn body's `n` is not the sibling binding
    // (intentional violation — the codemod must not touch this one).
    // ADR-072: the let-bound closure is invoked through funcall — a
    // value-slot function value never feeds a bare head call.
    assert_faces_error(
        &ctx,
        "(let ((n 1) (f (fn () n))) (call f))",
        "symbol not found: n",
    );
    // let* gives the closure the sequential binding.
    assert_faces_value(&ctx, "(let* ((n 1) (f (fn () n))) (call f))", "1");
    // A closure created in the BODY captures the let binding; closures
    // in an initializer cannot share a sibling (parallel scope) — that
    // pattern is let*'s.
    assert_faces_value(
        &ctx,
        "(let* ((c 0) (bump (fn () (set! c (+ c 1)) c))) [(call bump) (call bump) (call bump)])",
        "[1 2 3]",
    );
    // Two derivations make independent bindings.
    assert_faces_value(
        &ctx,
        "(def mk (fn () (let ((c 0)) (fn () (set! c (+ c 1)) c)))) \
         (def f1 (call mk)) (def f2 (call mk)) \
         [(call f1) (call f2) (call f1) (call f2)]",
        "[1 1 2 2]",
    );
}

#[test]
fn loop_keeps_parallel_entry_and_the_strict_symbol_contract() {
    let (ctx, _io) = context();
    bootstrap::eval_source(&ctx, "probe", "(def x 99)").unwrap();
    // Grouped shape accepted; entry bindings are parallel (y sees outer x).
    assert_faces_value(&ctx, "(loop ((x 1) (y x)) (if (= y 99) y x))", "99");
    // Recur still rebinds positionally, including after a non-tail form.
    assert_faces_value(
        &ctx,
        "(loop ((i 0) (acc 0)) (if (= i 10) acc (recur (+ i 1) (+ acc i))))",
        "45",
    );
    assert_faces_value(
        &ctx,
        "(let ((n 0)) (loop ((i 0)) (set! n (+ n 1)) (if (< i 2) (recur (+ i 1)) n)))",
        "3",
    );
    assert_faces_error(
        &ctx,
        "(loop (([a b] [1 2])) a)",
        "binding name must be a symbol",
    );
}

#[test]
fn sibling_dependency_requires_let_star_in_the_generated_wraps() {
    let (ctx, _io) = context();
    // Lambda-list wraps chain extraction pairs (`r <- %tail`): compiled
    // under ADR-002 they must stay sequential.
    assert_faces_value(&ctx, "((fn (a &rest r) (list a r)) 1 2 3)", "(1 (2 3))");
    assert_faces_value(
        &ctx,
        "(defun f (a &optional (b 10)) (list a b)) (defun g (a &key (k 42)) (list a k)) [(f 1) (g 1) (g 1 :k 7)]",
        "[(1 10) (1 42) (1 7)]",
    );
    // flet/labels wrap the same way.
    assert_faces_value(
        &ctx,
        "(flet ((f (x &rest r) (list x r))) (f 1 2 3))",
        "(1 (2 3))",
    );
    // Pattern-param wraps chain temps the same way.
    assert_faces_value(&ctx, "((fn ([a b] r) (list a b r)) [1 2] 9)", "(1 2 9)");
}

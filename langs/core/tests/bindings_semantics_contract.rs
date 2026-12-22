//! Binding semantics contract (ADR-051): grouped-pair sections and the
//! parallel `let` split, on all three semantic faces (Rust special forms,
//! the self-hosted meta evaluator, the compiled frontend + VM).
//!
//! Pinned semantics:
//! - `let` binds in parallel: every initializer is evaluated in the OUTER
//!   environment, then the bindings become visible together — the CL /
//!   Scheme / Clojure semantics. An init that references an earlier
//!   sibling sees the outer binding or is a typed unbound error;
//! - `let*` binds sequentially: each initializer sees the bindings
//!   before it;
//! - paired sections `(let ((x 1) (y 2)) …)` are the ONLY `let`/`let*`
//!   shape (ADR-096 S5); the flat `[x 1 y 2]` vector and `(x 1 y 2)`
//!   list sections are retired and refused, never re-interpreted;
//! - destructuring patterns ride the paired name slot; pattern groups stay
//!   independent (a pattern's extraction cannot see another group's
//!   bindings), while a pattern's own extraction chain is sequential;
//! - closures created by an initializer capture the OUTER environment, so
//!   a `fn` body that references a sibling binding is equally unbound —
//!   sequential dependency belongs to `let*`;
//! - `loop` keeps parallel entry bindings (grouped shape accepted, strict
//!   symbol contract and single-expression body unchanged);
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
    assert_faces_value(&ctx, "(let* ((x 1) (y x)) y)", "1");
    assert_faces_value(&ctx, "(let* ((y x)) y)", "99");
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
    // Recur still rebinds positionally and the single-expression body
    // contract stays.
    assert_faces_value(
        &ctx,
        "(loop ((i 0) (acc 0)) (if (= i 10) acc (recur (+ i 1) (+ acc i))))",
        "45",
    );
    assert_faces_error(
        &ctx,
        "(loop ((i 0)) 1 (recur 1))",
        "loop body must be a single expression",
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
    // under ADR-051 they must stay sequential.
    assert_faces_value(&ctx, "((fn (a &rest r) (list a r)) 1 2 3)", "(1 (2 3))");
    assert_faces_value(
        &ctx,
        "(defun f (a &optional (b 10)) (list a b)) (defun g (a &key (k 42)) (list a k)) [(f 1) (g 1)]",
        "[(1 10) (1 42)]",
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

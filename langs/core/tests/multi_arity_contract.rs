//! Multi-arity fn/defn contract (0.3 L1).
//!
//! One desugar contract, three implementations: the Rust special forms
//! (`bootstrap::eval_source`), the self-hosted meta evaluator
//! (`interpreter::eval_source`), and the compiled frontend + instruction
//! VM (`bytecode::run_source` — the production path behind the CLI, the
//! REPL and `require`). Every assertion in this file runs the same
//! source on all three faces and demands one answer.
//!
//! Dispatch rule (pinned): clauses are tried in source order; a fixed
//! clause matches `argc == n`, a `& rest` clause matches `argc >= n`.
//! Zero matches raise the `no-matching-arity` condition carrying the
//! expected arity vector and the actual count. `defmacro` keeps the
//! strict single-arity symbol-only parameters contract.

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

/// Evaluate one source on the three faces that understand `fn`/`defn`.
/// Face order: Rust AST, self-hosted meta evaluator, compiled VM.
fn eval_on_faces(ctx: &EvalContext, src: &str) -> Vec<Result<Value, EvalError>> {
    vec![
        bootstrap::eval_source(ctx, "probe", src),
        interpreter::eval_source(ctx, "probe", src),
        bytecode::run_source(ctx, "probe", src),
    ]
}

/// The value renders identically on all three faces.
fn assert_faces_value(src: &str, expected: &str) {
    let (ctx, _io) = context();
    for (face, result) in eval_on_faces(&ctx, src).into_iter().enumerate() {
        let value = result.unwrap_or_else(|e| panic!("face {face}: {src} failed: {e}"));
        assert_eq!(value.to_string(), expected, "face {face}: {src}");
    }
}

/// The error message contains `needle` on all three faces.
fn assert_faces_error(src: &str, needle: &str) {
    let (ctx, _io) = context();
    for (face, result) in eval_on_faces(&ctx, src).into_iter().enumerate() {
        let error = result.expect_err(&format!("face {face}: {src} should fail"));
        assert!(
            error.to_string().contains(needle),
            "face {face}: {src} -> {error} (missing \"{needle}\")"
        );
    }
}

// ── 审核 A.3 的三个报错用例（转绿） ──────────────────────────────────

#[test]
fn audit_defn_multi_clause_dispatches_by_argument_count() {
    assert_faces_value(
        "(do (defn f ([x] (* x 2)) ([x y] (+ x y))) [(f 21) (f 1 2)])",
        "[42 3]",
    );
}

#[test]
fn audit_def_with_multi_clause_fn() {
    assert_faces_value(
        "(do (def g (fn ([] 0) ([x] x))) [(funcall g) (funcall g 5)])",
        "[0 5]",
    );
}

// ── 分发规则 ──────────────────────────────────────────────────────────

#[test]
fn single_clause_fn_form_is_a_multi_arity_of_one() {
    assert_faces_value("(do (def f (fn ([x] (* x 10)))) (funcall f 4))", "40");
}

#[test]
fn anonymous_multi_clause_fn_calls_directly() {
    assert_faces_value("((fn ([x] x) ([x y] (+ x y))) 1 2)", "3");
    assert_faces_value("((fn ([x] x) ([x y] (+ x y))) 7)", "7");
}

#[test]
fn rest_clause_collects_the_tail_as_a_list() {
    assert_faces_value(
        "(do (defn g ([a & more] (list a more))) [(g 1 2 3) (g 1)])",
        // ADR-053: the empty rest IS nil (the empty list and nil are
        // one value).
        "[(1 (2 3)) (1 nil)]",
    );
    // A rest clause with no fixed parameters accepts any count.
    assert_faces_value("(do (defn h [& more] (count more)) [(h) (h 1 2)])", "[0 2]");
}

#[test]
fn clauses_are_tried_in_source_order() {
    // An earlier rest clause shadows a later exact clause at the same
    // call: first match in source order wins, like cond.
    assert_faces_value("(do (defn dup ([x] :one) ([x] :two)) (dup 9))", ":one");
    assert_faces_value(
        "(do (defn g ([a & more] :variadic) ([a b c] :three)) (g 1 2 3))",
        ":variadic",
    );
}

#[test]
fn zero_matching_arity_raises_the_typed_condition() {
    // The condition carries the expected arity vector and the actual
    // count; identical surface on all three faces.
    assert_faces_error(
        "(do (def h (fn ([x] x) ([x y] (+ x y)))) (funcall h 1 2 3))",
        "uncaught-condition: no-matching-arity",
    );
    assert_faces_error(
        "(do (def h (fn ([x] x) ([x y] (+ x y)))) (funcall h 1 2 3))",
        "[1 2] 3",
    );
    assert_faces_error("((fn ([x] x)))", "no-matching-arity");
}

#[test]
fn list_params_single_arity_shape_stays_single_arity() {
    // `(fn (a b) …)` is a list-params single arity (symbol head), not a
    // clause list.
    assert_faces_value("(do (defn f2 (x y) (+ x y)) (f2 1 2))", "3");
}

// ── 与既有语义的兼容 ────────────────────────────────────────────────

#[test]
fn single_arity_defn_is_untouched() {
    assert_faces_value("(do (defn h [x] (* x x)) (h 9))", "81");
    assert_faces_value("(do (defn h2 [a & more] (count more)) (h2 1 2 3))", "2");
}

#[test]
fn tail_calls_through_the_dispatcher_do_not_grow_the_stack() {
    // The dispatcher branch is a tail call on every face; deep recursion
    // through a multi-arity defn must survive.
    assert_faces_value(
        "(do (defn down ([n] (if (= n 0) :done (down (- n 1))))) (down 1000))",
        ":done",
    );
}

#[test]
fn dispatcher_clauses_capture_the_definition_scope() {
    // The clause functions close over the fn's captured environment.
    assert_faces_value(
        "(funcall ((fn [k] (fn ([x] (+ x k)) ([x y] (+ x y k)))) 5) 3)",
        "8",
    );
    assert_faces_value(
        "(funcall ((fn [k] (fn ([x] (+ x k)) ([x y] (+ x y k)))) 5) 3 4)",
        "12",
    );
}

#[test]
fn defmacro_keeps_the_strict_params_contract() {
    // Multi-clause defmacro is rejected, not silently compiled as a
    // function: defmacro has one parameter list (syntax-rules aside).
    assert_faces_error(
        "(defmacro m2 ([x] (list x)) ([x y] (list x y)))",
        "must be a symbol",
    );
}

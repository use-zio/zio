//! Let-binding initializers containing a `loop`: the loop's exit value and
//! everything after the `let` must survive the compiled face.
//!
//! Contract: a `loop` in a non-tail position (a `let`/`let*` initializer,
//! a `def` initializer, an argument) keeps the tail character of its OWN
//! body for `recur` legality, but must not turn the loop's exit call into
//! a VM `:tail-call` — a tail call replaces the ENCLOSING function frame,
//! so when the loop is not itself in the function's tail position the
//! code after the `let` would be skipped entirely (the whole let body was
//! lost, not just mis-ordered).
//!
//! Historical trigger note: the bug was first observed with ≥3 loop
//! bindings, but binding count is irrelevant — the real trigger is a loop
//! body whose exit is a CALL (`(+ a o)`) compiled with `tail=true` while
//! the loop sits in a non-tail position. A loop body ending in a symbol
//! (`a`) never emitted a call, so it passed; a loop that never executes
//! recur but ends in a call also triggered it.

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

/// All three semantic faces must agree (the bug was compiled-face-only;
/// the AST faces already kept the body by construction).
fn eval_on_faces(ctx: &EvalContext, src: &str) -> Vec<(&'static str, Result<Value, EvalError>)> {
    vec![
        ("bootstrap", bootstrap::eval_source(ctx, "probe", src)),
        ("interpreter", interpreter::eval_source(ctx, "probe", src)),
        ("bytecode", bytecode::run_source(ctx, "probe", src)),
    ]
}

fn assert_faces_value(ctx: &EvalContext, src: &str, expected: &str) {
    for (face, result) in eval_on_faces(ctx, src) {
        let value = result.unwrap_or_else(|e| panic!("face {face}: {src} failed: {e}"));
        assert_eq!(value.to_string(), expected, "face {face}: {src}");
    }
}

/// The task's minimal reproduction, verbatim: expected `[0 9]`, the
/// compiled face returned `0` (the let body after the loop was skipped by
/// the loop's exit `:tail-call`).
#[test]
fn let_binding_value_with_three_variable_loop_keeps_subsequent_body() {
    let (ctx, _io) = context();
    assert_faces_value(
        &ctx,
        "(let* ((x (loop ((i 0) (a 0) (o 0)) (if (< i 0) (recur (+ i 1) a o) (+ a o))))) [x 9])",
        "[0 9]",
    );
}

/// Same shape with 4 and 5 loop bindings.
#[test]
fn let_binding_value_with_four_and_five_variable_loop_keeps_subsequent_body() {
    let (ctx, _io) = context();
    assert_faces_value(
        &ctx,
        "(let* ((x (loop ((i 0) (a 0) (o 0) (p 0)) (if (< i 0) (recur (+ i 1) a o p) (+ a o))))) [x 9])",
        "[0 9]",
    );
    assert_faces_value(
        &ctx,
        "(let* ((x (loop ((i 0) (a 0) (o 0) (p 0) (q 0)) (if (< i 0) (recur (+ i 1) a o p q) (+ a o))))) [x 9])",
        "[0 9]",
    );
}

/// Two bindings with a call body trigger it too (binding count was a red
/// herring); plain `let` and `list`-style bodies must also survive.
#[test]
fn let_binding_value_with_two_variable_loop_and_plain_let_keeps_subsequent_body() {
    let (ctx, _io) = context();
    assert_faces_value(
        &ctx,
        "(let ((x (loop ((i 0) (a 0)) (if (< i 0) (recur (+ i 1) a) (+ a))))) [x 9])",
        "[0 9]",
    );
    assert_faces_value(
        &ctx,
        "(let* ((x (loop ((i 0) (a 0) (o 0)) (if (< i 0) (recur (+ i 1) a o) (+ a o))))) (list x 9))",
        "(0 9)",
    );
}

/// Multi-form bodies: statements before the final expression, and a
/// println-style effect after the let, must all still run in order.
#[test]
fn loop_in_non_tail_position_runs_surrounding_forms() {
    let (ctx, io) = context();
    let src = concat!(
        "(let* ((x (loop ((i 0) (a 0) (o 0)) (if (< i 0) (recur (+ i 1) a o) (+ a o))))) ",
        "  (println \"after\") [x 9])"
    );
    for (face, result) in eval_on_faces(&ctx, src) {
        let value = result.unwrap_or_else(|e| panic!("face {face}: {src} failed: {e}"));
        assert_eq!(value.to_string(), "[0 9]", "face {face}: {src}");
    }
    assert!(
        io.get_output().contains("after"),
        "face bytecode: effect after let ran"
    );
}

/// Non-tail *consumers* beyond `let`: a def initializer and an argument
/// position lose everything after them the same way.
#[test]
fn loop_exit_in_other_non_tail_positions_keeps_subsequent_code() {
    let (ctx, _io) = context();
    assert_faces_value(
        &ctx,
        concat!(
            "(def y (loop ((i 0) (a 0) (o 0)) (if (< i 0) (recur (+ i 1) a o) (+ a o)))) ",
            "[y 9]"
        ),
        "[0 9]",
    );
    assert_faces_value(
        &ctx,
        concat!(
            "(def f (fn (v w) [v w])) ",
            "(call f (loop ((i 0) (a 0) (o 0)) (if (< i 0) (recur (+ i 1) a o) (+ a o))) 9)"
        ),
        "[0 9]",
    );
}

/// `recur` inside the loop must keep working after the fix — the loop
/// frame is still registered and the body keeps its tail character.
#[test]
fn loop_recur_still_iterates_after_the_fix() {
    let (ctx, _io) = context();
    assert_faces_value(
        &ctx,
        "(let* ((x (loop ((i 0) (a 0)) (if (< i 3) (recur (+ i 1) (+ a i)) a)))) [x 9])",
        "[3 9]",
    );
    assert_faces_value(
        &ctx,
        "(loop ((i 0) (acc 0)) (if (= i 10) acc (recur (+ i 1) (+ acc i))))",
        "45",
    );
}

/// The loop body is ALWAYS evaluated with tail=true (recur legality), so
/// a body whose exit calls an interpreted Zio function — not a native,
/// which finishes in place — yields a `TailCall` even when the loop
/// itself sits in a non-tail position. The loop owns that call: in a
/// non-tail context it must apply it and return the value. Forwarding
/// leaked the `TailCall` into the enclosing non-tail consumer, whose
/// `into_value()` seal panicked the host ("cannot convert TailCall … to
/// Value") — the face the bootstrap compiler hit raising the
/// `%with-extent` unknown-option diagnostic from its parse loop.
#[test]
fn loop_exit_call_to_interpreted_function_returns_value_in_non_tail_position() {
    let (ctx, _io) = context();
    assert_faces_value(
        &ctx,
        "(defun g (x) (* x 2)) (let ((r (loop ((i 0)) (if (< i 1) (recur (+ i 1)) (g 21))))) r)",
        "42",
    );
    assert_faces_value(
        &ctx,
        "(let ((r (loop ((i 0)) (if (< i 1) (recur (+ i 1)) ((fn () 21)))))) [r 9])",
        "[21 9]",
    );
}

//! The py face's continuation barrier contract (ADR-065; ADR-079 §9.6).
//!
//! The py face crosses as JSON text: the sidecar protocol carries
//! numbers, strings, booleans, nil, arrays and maps, and nothing else.
//! A continuation therefore has NO cross-boundary form — the face's
//! value boundary refuses it by name before any frame is written, so
//! the sidecar never sees a live VM stack (gate 4).
//!
//! The face's sidecar round trip is a barrier domain (`:py-sidecar`):
//! the dynamic range of the call into Python and back. Because the
//! value boundary refuses every carrier that could hold a
//! continuation, that domain cannot own one — the "no cross-boundary
//! form" contract IS the py face's barrier contract.

use zio_core::bootstrap::{ModuleRoots, language_context};
use zio_core::bytecode;
use zio_core::context::EvalContext;
use zio_py::PyPolicy;

fn context() -> EvalContext {
    let ctx = language_context(ModuleRoots::empty()).expect("language context");
    // The policy's paths are never used: the contract exercises the
    // VALUE boundary, which refuses before any sidecar frame is
    // written, so no interpreter is needed.
    zio_py::install(
        &ctx,
        PyPolicy::new("/nonexistent/python3", "/nonexistent/bridge.py"),
    );
    ctx
}

/// Gate 4 — a continuation has no py-sidecar form: the JSON text
/// boundary refuses it by name.
#[test]
fn a_continuation_has_no_py_sidecar_form() {
    let ctx = context();
    let error = bytecode::run_source(
        &ctx,
        "py-barrier.zio",
        r#"(py/call "math" "sqrt" [(call-cc (fn [c] c))])"#,
    )
    .expect_err("a continuation must not cross into the python sidecar");
    let message = format!("{error}");
    assert!(
        message.contains("continuation"),
        "the value boundary must refuse the carrier by name: {message}"
    );
    assert!(
        message.contains("unsupported JSON value"),
        "the refusal must come from the strict JSON profile: {message}"
    );
    assert!(
        !message.contains("continuation barrier"),
        "the refusal is a value-boundary refusal, not a barrier refusal: {message}"
    );
}

/// The value boundary refuses only what has no JSON form: a scalar
/// argument crosses, and the face's own protocol refusal (no live
/// session) shows the crossing reached the sidecar protocol.
#[test]
fn a_scalar_argument_crosses_the_py_value_boundary() {
    let ctx = context();
    let error = bytecode::run_source(&ctx, "py-barrier.zio", r#"(py/call "math" "sqrt" [4])"#)
        .expect_err("no sidecar session is live in this contract");
    let message = format!("{error}");
    assert!(
        message.contains("resource-closed"),
        "the scalar argument must cross the value boundary: {message}"
    );
}

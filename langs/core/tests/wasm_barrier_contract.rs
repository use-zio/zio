//! The wasm face's continuation barrier contract (ADR-065; ADR-079
//! §9.6).
//!
//! The wasm face has two barrier obligations:
//!
//! * the EXPORT face's VALUE boundary: the face answers in text or in
//!   JSON, so no live VM stack ever crosses it — the text answer is a
//!   rendering, and the JSON answer has no continuation form at all
//!   (gate 4);
//! * the HOST-REGISTERED CALLBACK's domain: the callback's dynamic
//!   range — entry to return — is a barrier domain, so a continuation
//!   captured inside it is marked and refused when it is invoked after
//!   the callback returned (gates 1 and 2).
//!
//! The refusal shape is the shared one:
//! `{:type :continuation-barrier :boundary :wasm-export}`.
//!
//! The export face's own refusal path runs through wasm-bindgen
//! (`JsValue::from_str`), which exists only on wasm32 — the assertion
//! that drives the export face's refusal is therefore gated to wasm32
//! targets, while the rest of the file runs on the host.
#![cfg(feature = "wasm")]

use zio_core::bootstrap::{ModuleRoots, language_context};
use zio_core::bytecode;
use zio_core::context::EvalContext;
use zio_core::value::Value;
use zio_core::wasm::ZioSession;

/// Gates 1 and 2 — the wasm face's host-registered callback: a
/// continuation captured inside the callback is refused when it is
/// invoked after the callback returned.
#[test]
fn a_continuation_captured_in_a_host_callback_is_refused_out_of_domain() {
    let ctx: EvalContext = language_context(ModuleRoots::empty()).expect("language context");
    let native = zio_core::wasm::host_callback("wasm-host-callback", |args, engine| {
        let closure = args.first().cloned().unwrap_or(Value::Nil);
        bytecode::call_value(closure, vec![], engine)
    });
    ctx.env.set_fn("wasm-host-callback".into(), native);
    let error = bytecode::run_source(
        &ctx,
        "wasm-barrier.zio",
        "(do (def k (wasm-host-callback (fn [] (call-cc (fn [c] c))))) (funcall k :late))",
    )
    .expect_err("the out-of-domain re-entry must be refused");
    let message = format!("{error}");
    assert!(
        message.contains("continuation barrier"),
        "the refusal must name the barrier: {message}"
    );
    assert!(
        message.contains(":wasm-export"),
        "the refusal must carry the wasm face's word: {message}"
    );
}

/// The host-registered callback's normal return is untouched (ADR-065
/// decision 4).
#[test]
fn a_normal_host_callback_is_not_harmed() {
    let ctx: EvalContext = language_context(ModuleRoots::empty()).expect("language context");
    let native = zio_core::wasm::host_callback("wasm-host-echo", |args, _engine| {
        Ok(args.first().cloned().unwrap_or(Value::Nil))
    });
    ctx.env.set_fn("wasm-host-echo".into(), native);
    let value = bytecode::run_source(&ctx, "wasm-barrier.zio", "(wasm-host-echo :pong)")
        .expect("a normal callback must not be refused");
    assert_eq!(value, Value::Keyword("pong".into()));
}

/// Gate 4 — the export face's value boundary: the text answer is a
/// rendering (no live VM state crosses), and the JSON answer has no
/// continuation form at all.
#[test]
fn the_wasm_export_face_has_no_continuation_form() {
    let session = ZioSession::new().expect("wasm session");
    let answer = session.eval("(call-cc (fn [c] c))");
    assert_eq!(
        answer, "#<continuation>",
        "the export face answers in text, never with a live stack"
    );
    let ctx = language_context(ModuleRoots::empty()).expect("language context");
    let continuation = bytecode::run_source(&ctx, "wasm-barrier.zio", "(call-cc (fn [c] c))")
        .expect("the capture must succeed");
    let error = zio_core::builtins::json::to_json(&continuation)
        .expect_err("a continuation must not cross the JSON boundary");
    let message = format!("{error}");
    assert!(
        message.contains("unsupported JSON value"),
        "the strict JSON profile must refuse the carrier: {message}"
    );
    assert!(
        message.contains("continuation"),
        "the refusal must name the carrier: {message}"
    );
}

/// The export face's normal answer is untouched.
#[test]
fn a_normal_export_call_is_not_harmed() {
    let session = ZioSession::new().expect("wasm session");
    let answer = session.eval("(+ 1 2)");
    assert_eq!(answer, "3");
}

/// Gates 1 and 2 on the export face itself: a continuation captured
/// inside one export call is refused when a LATER export call invokes
/// it — the first export's domain has exited.
///
/// The refusal travels through wasm-bindgen's `JsValue` surface, which
/// only exists on wasm32; on the host the same refusal is pinned by
/// the host-registered callback above.
#[cfg(target_arch = "wasm32")]
#[test]
fn a_continuation_captured_in_an_export_call_is_refused_out_of_domain() {
    let session = ZioSession::new().expect("wasm session");
    let captured = session.eval("(def k (call-cc (fn [c] c)))");
    assert!(
        !captured.starts_with("Error:"),
        "the capture must be legal inside the export: {captured}"
    );
    let refused = session.eval("(k :late)");
    assert!(
        refused.contains("continuation barrier"),
        "the refusal must name the barrier: {refused}"
    );
    assert!(
        refused.contains(":wasm-export"),
        "the refusal must carry the wasm face's word: {refused}"
    );
}

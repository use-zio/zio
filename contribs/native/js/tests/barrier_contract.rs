//! The js face's continuation barrier contract (ADR-065; ADR-079 §9.6).
//!
//! The js face has two barrier obligations:
//!
//! * the VALUE boundary: only the five scalar forms cross into JS, so
//!   a continuation has no JS form at all (gate 4) — the face refuses
//!   the crossing by name, before anything reaches the engine;
//! * the registered-callback DOMAIN: the callback's dynamic range —
//!   the JS call into Zio and back — is a barrier domain, so a
//!   continuation captured inside it is marked and refused when it is
//!   invoked after the callback returned (gates 1 and 2).
//!
//! The refusal shape is the shared one:
//! `{:type :continuation-barrier :boundary :js-callback}`.

use std::rc::Rc;

use zio_core::bootstrap::{ModuleRoots, language_context};
use zio_core::bytecode;
use zio_core::context::EvalContext;
use zio_core::value::Value;

fn zio_context() -> Rc<EvalContext> {
    let ctx = Rc::new(language_context(ModuleRoots::empty()).expect("language context"));
    zio_js::interop::register(Rc::clone(&ctx));
    ctx
}

/// Gate 4 — the value boundary: a continuation has no JS form, so it
/// cannot cross into the engine at all. The refusal names the carrier.
#[test]
fn a_continuation_has_no_js_argument_form() {
    let ctx = zio_context();
    let error = bytecode::run_source(
        ctx.as_ref(),
        "js-barrier.zio",
        r#"
        (let* ((e (js/new 0))
               (fn (js/eval e "(function (x) { return x })")))
          (js/call e fn [(call-cc (fn (c) c))]))
        "#,
    )
    .expect_err("a continuation must not cross into JS");
    let message = format!("{error}");
    assert!(
        message.contains("continuation has no JS argument form"),
        "the value boundary must refuse the carrier by name: {message}"
    );
}

/// Gates 1 and 2 — a continuation captured inside a registered callback
/// is marked with the js face's domain and refused when it is invoked
/// after the callback returned.
#[test]
fn a_continuation_captured_in_a_registered_callback_is_refused_out_of_domain() {
    let ctx = zio_context();
    let error = bytecode::run_source(
        ctx.as_ref(),
        "js-barrier.zio",
        r#"
        (def captured nil)
        (def e (js/new 0))
        (js/on e "hostCallback" (fn (x) (call-cc (fn (c) (do (set! captured c) x)))))
        (js/eval e "hostCallback(7)")
        (call captured :late)
        "#,
    )
    .expect_err("the out-of-domain re-entry must be refused");
    let message = format!("{error}");
    assert!(
        message.contains("continuation barrier"),
        "the refusal must name the barrier: {message}"
    );
    assert!(
        message.contains(":js-callback"),
        "the refusal must carry the js face's word: {message}"
    );
}

/// The callback's normal return is untouched: the barrier refuses
/// out-of-domain re-entries, not callbacks (ADR-065 decision 4).
#[test]
fn a_normal_registered_callback_is_not_harmed() {
    let ctx = zio_context();
    let value = bytecode::run_source(
        ctx.as_ref(),
        "js-barrier.zio",
        r#"
        (let* ((e (js/new 0)))
          (js/on e "hostCallback" (fn (x) (* x 2)))
          (js/eval e "hostCallback(21)"))
        "#,
    )
    .expect("a normal callback must not be refused");
    assert_eq!(value, Value::Integer(42));
}

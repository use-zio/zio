//! Continuation barrier contract (ADR-065; implementation contract frozen
//! in ADR-079 §9).
//!
//! One contract, four gates:
//!
//! * gate 1 — capture marking: a continuation captured inside a barrier
//!   domain records the domain that owns it.
//! * gate 2 — invoke-point refusal: invoking it after that domain exited
//!   is a typed rejection, `{:type :continuation-barrier :boundary
//!   <entry>}`, with one vocabulary across every FFI face.
//! * gate 3 — ownership (run token): independent of gate 2; the
//!   capability exception never lifts it.
//! * gate 4 — representation: no continuation has a mirror / JSON /
//!   script value form (see `image_contract.rs` and the FFI contracts).
//!
//! The barrier refuses exactly ONE action — an out-of-domain re-entry.
//! A capture inside a domain stays legal, an in-domain synchronous
//! transfer stays legal (the `call_value` transfer channel is
//! unchanged), and a host callback's normal return and error propagation
//! are unchanged.

use std::sync::Arc;

use zio_core::barrier::{self, Boundary};
use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::bytecode;
use zio_core::context::EvalContext;
use zio_core::error::EvalError;
use zio_core::value::{NativeFn, Value};
use zio_core::{Capability, CapabilitySet, Session, SessionDefaults};

fn context() -> EvalContext {
    bootstrap::language_context(ModuleRoots::empty()).expect("bootstrap")
}

fn session() -> Session {
    Session::new(CapabilitySet::empty(), SessionDefaults::default())
}

fn escaping_session() -> Session {
    Session::new(
        CapabilitySet::with(Capability::ContinuationEscape),
        SessionDefaults::default(),
    )
}

/// The rs host's callback face: a host native that re-enters Zio with
/// the closure it was handed. The host callback's dynamic range — entry
/// to return — is a barrier domain.
fn host_capture_native() -> Value {
    Value::NativeFunction(Arc::new(NativeFn::new("host-capture", |args, engine| {
        let closure = args.first().cloned().unwrap_or(Value::Nil);
        bytecode::call_value(closure, vec![], engine)
    })))
}

/// The same face, but with the domain kind spelled out — each FFI face
/// opens its own domain around the callback body.
fn host_capture_native_in(boundary: Boundary) -> Value {
    Value::NativeFunction(Arc::new(NativeFn::new(
        "host-capture",
        move |args, engine| {
            let _domain = barrier::enter(boundary);
            let closure = args.first().cloned().unwrap_or(Value::Nil);
            bytecode::call_value(closure, vec![], engine)
        },
    )))
}

/// A context whose `host-capture` native is installed.
fn host_context(native: Value) -> EvalContext {
    let ctx = context();
    ctx.env.set_fn("host-capture".into(), native);
    ctx
}

/// Capture a continuation inside the host callback and try to re-enter it
/// after the callback returned. Returns the typed refusal.
fn out_of_domain_error(native: Value) -> EvalError {
    let ctx = host_context(native);
    bytecode::run_source(
        &ctx,
        "barrier",
        "(do (def k (host-capture (fn [] (call-cc (fn [c] c))))) (funcall k :late))",
    )
    .expect_err("the out-of-domain re-entry must be refused")
}

// ── gate 2: the refusal, its shape, and its vocabulary ─────────────

/// The refusal is typed and names the boundary kind of the domain that
/// captured the continuation (ADR-079 §9.3). The host face's word is
/// `:host-callback`.
#[test]
fn effect_resume_captured_in_host_callback_is_marked_and_refused_after_exit() {
    let ctx = host_context(host_capture_native());
    let error = bytecode::run_source(
        &ctx,
        "effect-barrier",
        "(let [saved (make-cell nil)]
           (host-capture
             (fn []
               (handle (perform :inside-host)
                 (:on :inside-host [] k (do (cell-set! saved k) :handled)))))
           (funcall (cell-get saved) :late))",
    )
    .expect_err("effect continuation must retain the host capture boundary");
    assert!(matches!(error, EvalError::ContinuationBarrier { .. }));
    assert!(format!("{error}").contains(":host-callback"));
}

#[test]
fn effect_resume_escape_override_lifts_only_gate_two_in_same_run() {
    let ctx = host_context(host_capture_native());
    let previous = barrier::set_escape_allowed(true);
    let result = bytecode::run_source(
        &ctx,
        "effect-barrier-escape",
        "(let [saved (make-cell nil)]
           (host-capture
             (fn []
               (handle (do (perform :inside-host) :body-end)
                 (:on :inside-host [] k (do (cell-set! saved k) :handled)))))
           (funcall (cell-get saved) :late))",
    );
    barrier::set_escape_allowed(previous);
    let value = result.expect("the exception should lift effect Gate 2 in the same run");
    assert_eq!(value, Value::Keyword("body-end".into()));
}

#[test]
fn effect_resume_keeps_owner_and_mirror_gates() {
    let ctx = context();
    bytecode::run_source(
        &ctx,
        "effect-owner-capture",
        "(def saved-effect nil)
         (handle (perform :capture)
           (:on :capture [] k (do (set! saved-effect k) :captured)))",
    )
    .expect("same-run effect capture should succeed");
    let continuation = ctx.env.get("saved-effect").expect("saved effect k");
    assert!(matches!(continuation, Value::Continuation(_)));
    assert_eq!(
        zio_core::image::savability(&continuation),
        zio_core::image::Savability::Refused,
        "an effect continuation must not cross the mirror gate"
    );
    let encode_error =
        zio_core::image::encode_graph(&[continuation], &zio_core::image::ImageLimits::default())
            .expect_err("an effect continuation must not be image encoded");
    assert!(format!("{encode_error}").contains("cannot be encoded"));

    let error = bytecode::run_source(
        &ctx,
        "effect-owner-later-run",
        "(funcall saved-effect :late)",
    )
    .expect_err("an effect continuation cannot cross runs");
    assert!(format!("{error}").contains("continuation escaped its run"));
    assert!(!format!("{error}").contains("continuation barrier"));

    let previous = barrier::set_escape_allowed(true);
    let escaped = bytecode::run_source(
        &ctx,
        "effect-owner-later-run-with-exception",
        "(funcall saved-effect :late)",
    )
    .expect_err("ContinuationEscape must not lift effect Gate 3");
    barrier::set_escape_allowed(previous);
    assert!(format!("{escaped}").contains("continuation escaped its run"));
    assert!(!format!("{escaped}").contains("continuation barrier"));
}

#[test]
fn an_out_of_domain_reentry_is_a_typed_rejection() {
    let error = out_of_domain_error(host_capture_native());
    let message = format!("{error}");
    assert!(
        message.contains("continuation barrier"),
        "the refusal must name the barrier: {message}"
    );
    assert!(
        message.contains(":host-callback"),
        "the refusal must name the boundary kind: {message}"
    );
    // The refusal is a typed variant, not a generic failure — a host
    // switches on it the same way it switches on a capability denial.
    assert!(
        matches!(error, EvalError::ContinuationBarrier { .. }),
        "the refusal must be the typed barrier variant: {message}"
    );
}

/// The vocabulary is uniform across the four FFI faces: the same
/// rejection shape, one word per face (ADR-079 §9.3).
#[test]
fn the_boundary_vocabulary_is_uniform_across_the_four_faces() {
    for boundary in barrier::BOUNDARIES {
        let error = out_of_domain_error(host_capture_native_in(boundary));
        let message = format!("{error}");
        assert!(
            message.contains("continuation barrier"),
            "{:?}: the refusal must name the barrier: {message}",
            boundary
        );
        assert!(
            message.contains(boundary.keyword()),
            "{:?}: the refusal must carry the face's word: {message}",
            boundary
        );
    }
}

/// The words are fixed: one per FFI face, and the vocabulary only grows
/// with a new face. ADR-082 decision 6 appends the C callback face; the
/// original four words are unchanged.
#[test]
fn the_boundary_vocabulary_is_five_fixed_words() {
    let words: Vec<&str> = barrier::BOUNDARIES
        .iter()
        .map(|boundary| boundary.keyword())
        .collect();
    assert_eq!(
        words,
        vec![
            ":host-callback",
            ":js-callback",
            ":py-sidecar",
            ":wasm-export",
            ":c-callback"
        ]
    );
}

/// A host callback's normal return is untouched: the barrier refuses
/// out-of-domain re-entries, not callbacks (ADR-065 decision 4).
#[test]
fn a_normal_callback_is_not_harmed() {
    let ctx = context();
    ctx.env.set_fn(
        "host-echo".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("host-echo", |args, _engine| {
            Ok(args.first().cloned().unwrap_or(Value::Nil))
        }))),
    );
    let value = bytecode::run_source(&ctx, "barrier-normal", "(host-echo :pong)")
        .expect("a normal callback must not be refused");
    assert_eq!(value, Value::Keyword("pong".into()));
}

/// A capture INSIDE the domain is legal — the barrier marks it, it does
/// not refuse the capture (ADR-079 §9.1).
#[test]
fn a_capture_inside_the_domain_is_legal() {
    let ctx = host_context(host_capture_native());
    let value = bytecode::run_source(
        &ctx,
        "barrier-capture",
        "(do (def k (host-capture (fn [] (call-cc (fn [c] c))))) :captured)",
    )
    .expect("the capture itself must be legal");
    assert_eq!(value, Value::Keyword("captured".into()));
}

/// The in-domain synchronous transfer is legal and the `call_value`
/// transfer channel is unchanged: the continuation is invoked from
/// inside the callback body, while the domain is still open. This is
/// the positive that `escape_then_resume_returns_through_callcc` pins —
/// it must not regress (ADR-079 §9.1).
///
/// The invocation goes through `funcall` on purpose: `c` is a lambda
/// parameter, i.e. a *frame* value binding, and ADR-072 decided that a
/// frame value never feeds a head call — a value-held callable is
/// invoked explicitly through `funcall`/`apply`. `funcall` routes to
/// `call_value`, which is exactly the transfer channel ADR-079 §9.1
/// keeps unchanged. The head-position form `(c ...)` is a typed
/// rejection under ADR-072 and is pinned separately by the Lisp-2
/// contract, not by this one.
#[test]
fn an_in_domain_transfer_still_works() {
    let ctx = host_context(host_capture_native());
    let result = bytecode::run_source(
        &ctx,
        "barrier-in-domain",
        "(do (def k (host-capture (fn [] (call-cc (fn [c] (funcall c :in-domain)))))) :done)",
    );
    assert!(
        result.is_ok(),
        "the in-domain transfer must stay legal: {:?}",
        result.err()
    );
}

// ── invoke-point list (ADR-079 §9.2) ───────────────────────────────

/// Invoke point ① — the compiled call face.
#[test]
fn the_compiled_call_face_is_an_invoke_point() {
    let error = out_of_domain_error(host_capture_native());
    assert!(format!("{error}").contains("continuation barrier"));
}

/// Invoke point ② — the native/HOF callback face (`call_value`).
#[test]
fn the_native_callback_face_is_an_invoke_point() {
    let ctx = host_context(host_capture_native());
    let error = bytecode::run_source(
        &ctx,
        "barrier-call-value",
        "(do (def k (host-capture (fn [] (call-cc (fn [c] c))))) (funcall k :late))",
    )
    .expect_err("the native/HOF callback face must refuse the re-entry");
    assert!(format!("{error}").contains("continuation barrier"));
}

/// Invoke point ③ — the `funcall` builtin.
#[test]
fn the_funcall_builtin_is_an_invoke_point() {
    let ctx = host_context(host_capture_native());
    let error = bytecode::run_source(
        &ctx,
        "barrier-funcall",
        "(do (def k (host-capture (fn [] (call-cc (fn [c] c))))) (funcall k :late))",
    )
    .expect_err("`funcall` must refuse the out-of-domain re-entry");
    let message = format!("{error}");
    assert!(
        message.contains("continuation barrier"),
        "`funcall` must carry the barrier refusal: {message}"
    );
    assert!(
        message.contains(":host-callback"),
        "`funcall` must carry the boundary word: {message}"
    );
}

/// Invoke point ③ — the `apply` builtin.
#[test]
fn the_apply_builtin_is_an_invoke_point() {
    let ctx = host_context(host_capture_native());
    let error = bytecode::run_source(
        &ctx,
        "barrier-apply",
        "(do (def k (host-capture (fn [] (call-cc (fn [c] c))))) (apply k (list :late)))",
    )
    .expect_err("`apply` must refuse the out-of-domain re-entry");
    let message = format!("{error}");
    assert!(
        message.contains("continuation barrier"),
        "`apply` must carry the barrier refusal: {message}"
    );
    assert!(
        message.contains(":host-callback"),
        "`apply` must carry the boundary word: {message}"
    );
}

// ── gate 3 stays independent of the exception (ADR-079 §9.4) ────────

/// Without the exception, a continuation captured inside a barrier
/// domain and invoked from a LATER run is refused by the barrier (gate
/// 2) — the ownership check would have refused it too (gate 3).
#[test]
fn a_later_run_reentry_is_refused_without_the_exception() {
    let s = session();
    let result = s.eval(
        "barrier-later-run",
        r#"(def saved nil)
           (def probe (car (map (fn [x] (call-cc (fn [c] (do (set! saved c) x)))) [1])))
           (if (= probe 1) (funcall saved :resumed) nil)"#,
    );
    let error = result
        .error
        .as_ref()
        .expect("the out-of-domain re-entry must be refused");
    let message = format!("{error}");
    assert!(
        message.contains("continuation barrier"),
        "the barrier must refuse it: {message}"
    );
}

/// The capability exception lifts the gate-2 refusal ONLY: the same
/// cross-run invoke is still refused by the ownership check (gate 3),
/// with the ownership refusal's own message (ADR-079 §9.4).
#[test]
fn the_capability_exception_does_not_lift_the_ownership_check() {
    let s = escaping_session();
    let result = s.eval(
        "barrier-later-run-escaped",
        r#"(def saved nil)
           (def probe (car (map (fn [x] (call-cc (fn [c] (do (set! saved c) x)))) [1])))
           (if (= probe 1) (funcall saved :resumed) nil)"#,
    );
    let error = result
        .error
        .as_ref()
        .expect("the cross-run invoke must still be refused");
    let message = format!("{error}");
    assert!(
        message.contains("continuation escaped its run"),
        "the ownership check must still refuse it: {message}"
    );
    assert!(
        !message.contains("continuation barrier"),
        "the barrier refusal must be lifted by the exception: {message}"
    );
}

/// The exception's positive: with the session capability granted, the
/// host face may re-enter a continuation captured inside its callback
/// domain (ADR-079 §9.4).
#[test]
fn the_capability_exception_allows_the_out_of_domain_reentry() {
    let s = escaping_session();
    let result = s.eval(
        "barrier-escaped",
        "(do (def k (car (map (fn [x] (call-cc (fn [c] c))) [1]))) (funcall k :late))",
    );
    assert!(
        result.error.is_none(),
        "the granted exception must allow the re-entry: {:?}",
        result.error
    );
}

// ── gate 4: the representation boundary ────────────────────────────

/// A continuation has no mirror form (ADR-079 §9.7 gate 4): the image
/// encoder refuses it, exactly like the other live-state carriers.
#[test]
fn a_continuation_has_no_mirror_form() {
    let ctx = context();
    let continuation = bytecode::run_source(&ctx, "barrier-mirror", "(call-cc (fn [c] c))")
        .expect("the capture must succeed");
    assert!(
        matches!(continuation, Value::Continuation(_)),
        "the probe must be a continuation: {continuation:?}"
    );
    // The savability rule is the level-4 pin: a continuation is an
    // active carrier, never mirror data (image/mod.rs `Savability`).
    assert_eq!(
        zio_core::image::savability(&continuation),
        zio_core::image::Savability::Refused,
        "a continuation must be refused by the mirror boundary"
    );
    let error =
        zio_core::image::encode_graph(&[continuation], &zio_core::image::ImageLimits::default())
            .expect_err("a continuation must not be encodable into a mirror image");
    let message = format!("{error}");
    assert!(
        message.contains("cannot be encoded"),
        "the refusal must name the boundary: {message}"
    );
    assert!(
        message.contains("roots[0]"),
        "the refusal must name the offending path: {message}"
    );
}

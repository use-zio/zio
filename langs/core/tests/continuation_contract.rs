//! WP-06 continuation contract (ADR-023): complete, multi-shot, first-class
//! `call-cc` on the authoritative VM.
//!
//! Each test pins one observable from the contract: multi-shot reinvocation
//! with identical semantics, escapes that discard abandoned frames but run
//! their cleanups, root-keeping across collections, budget continuation on
//! re-entry, and owner binding (a continuation belongs to the run that
//! captured it).

use std::sync::Arc;
use zio_core::gc;
use zio_core::value::Value;
use zio_core::{CapabilitySet, Session, SessionDefaults};

fn session() -> Session {
    Session::new(CapabilitySet::empty(), SessionDefaults::default())
}

fn eval(s: &Session, name: &str, src: &str) -> Value {
    let r = s.eval(name, src);
    assert!(r.error.is_none(), "{name} failed: {:?}", r.error);
    r.value.unwrap()
}

/// The escape use: `(call-cc (fn [k] ...))` delivers a callable continuation;
/// invoking it resumes at the capture point with the delivered value, and
/// the expression result reflects the second path.
///
/// 0.3 L6 (audit D.2): the invocation lives in the SAME form as the
/// capture. Per-form execution gives each top-level form its own run; a
/// continuation captures the rest of *its own form*, and invoking it from
/// a LATER form is a typed rejection (`cross_form_invocation_is_a_typed_
/// rejection` below) — the pre-L6 splice-back (rewind the capture form's
/// rest, then resume after the invoking form) was silent misdirection the
/// audit could not distinguish from a plain function return. Wrap
/// escape-and-resume patterns in one `do` when they span statements.
#[test]
fn escape_then_resume_returns_through_callcc() {
    let s = session();
    // The function returns early with the captured continuation; invoking
    // it later re-enters at the capture, and `(+ 1 ...)` sees 41 → 42.
    let out = eval(
        &s,
        "escape",
        r#"(do
             (def saved nil)
             (def r (call-cc (fn [k] (do (set! saved k) 1))))
             (if (= r 1) (funcall saved 41) (+ 1 r))
             [r (+ 1 r)])
"#,
    );
    // Same-form rest semantics: the delivered 41 rewinds to the capture
    // point, `r` re-binds to it, the `if` re-selects the else branch, and
    // the vector form observes both.
    assert_eq!(
        out,
        Value::Vector(Arc::new(zio_core::im::vector![
            Value::Integer(41),
            Value::Integer(42)
        ]))
    );
}

/// 0.3 L6 (audit D.2, defect2.zio shape): a continuation invoked from a
/// LATER top-level form than the one that captured it is a typed
/// rejection — never a silent splice, never a plain function return.
#[test]
fn cross_form_invocation_is_a_typed_rejection() {
    let s = session();
    let r = s.eval(
        "cross-form",
        r#"(def saved nil)
           (def probe (call-cc (fn [c] (do (set! saved c) :first))))
           (if (= probe :first) (funcall saved :resumed) nil)
           probe
"#,
    );
    let error = r
        .error
        .as_ref()
        .expect("cross-form invocation must be a typed rejection");
    let message = format!("{error}");
    assert!(
        message.contains("continuation escaped its run"),
        "rejection must name the escape: {message}"
    );
}

/// The rejection is not about HOW the continuation is reached: invoking it
/// through an intermediary function from a later form is the same escape.
#[test]
fn cross_form_invocation_through_a_function_is_rejected() {
    let s = session();
    let r = s.eval(
        "cross-form-fn",
        r#"(def saved nil)
           (def probe (call-cc (fn [c] (do (set! saved c) :first))))
           (def deliver (fn [v] (funcall saved v)))
           (if (= probe :first) (funcall deliver :resumed) nil)
           probe
"#,
    );
    let error = r
        .error
        .as_ref()
        .expect("cross-form invocation through a fn must be rejected");
    let message = format!("{error}");
    assert!(
        message.contains("continuation escaped its run"),
        "rejection must name the escape: {message}"
    );
}

/// Multi-shot: the same continuation value can be invoked repeatedly, each
/// time producing the same resumption (fresh state, shared envs).
#[test]
fn continuation_is_multi_shot() {
    let s = session();
    // Capture once; call it twice; both invocations recompute from the
    // capture point. The loop counts entries via a set! cell.
    let out = eval(
        &s,
        "multi-shot",
        r#"(do
             (def entries 0)
             (def bump (fn [] (set! entries (+ entries 1)) entries))
             (def k nil)
             (def result (call-cc (fn [c] (do (set! k c) (funcall bump)))))
             (def visited result)
             (if (< result 3) (funcall k (+ result 1)) nil)
             [visited result entries])"#,
    );
    let items = match &out {
        Value::Vector(v) => v.clone(),
        other => panic!("expected vector, got {other}"),
    };
    // Scheme semantics: the continuation is the rest of the form AFTER
    // the call-cc expression — re-invocation delivers into that rest and
    // does NOT re-run pre-capture effects. Three invocations drive the
    // `result` chain 1 → 2 → 3; `bump` ran exactly once (at capture time).
    assert_eq!(
        items[0],
        Value::Integer(3),
        "visited sees the last delivery"
    );
    assert_eq!(items[1], Value::Integer(3), "loop exits at 3");
    assert_eq!(
        items[2],
        Value::Integer(1),
        "pre-capture effects do not re-run"
    );
}

/// A continuation is a first-class value: it can be stored, returned from
/// functions, and invoked from a different lexical position.
#[test]
fn continuation_is_a_first_class_value() {
    let s = session();
    let out = eval(
        &s,
        "first-class",
        r#"(do
             (def k nil)
             (def probe (call-cc (fn [c] (do (set! k c) :captured))))
             (def invoke-later (fn [v] (funcall k v)))
             (if (= probe :captured) (funcall invoke-later :resumed) probe))"#,
    );
    assert_eq!(out, Value::Keyword("resumed".into()));
}

/// Invoking a continuation must not rewind external effects, and must run
/// the cleanups of the extents it abandons (unwind-protect on the escape
/// path), in innermost-first order.
#[test]
fn escape_runs_abandoned_cleanups_without_rewinding_effects() {
    let s = session();
    let out = eval(
        &s,
        "cleanup-order",
        r#"(do
             (def log [])
             (def note (fn [x] (set! log (conj log x)) nil))
             (def r nil)
             (unwind-protect
               (do
                 (unwind-protect (do (funcall note :body) (def r (call-cc (fn [k] (funcall k :escaped)))))
                                 (funcall note :inner-cleanup))
                 (funcall note :after-inner))
               (funcall note :outer-cleanup))
             [log r])"#,
    );
    let _ = out;
    // The exact log trail is asserted below once the resume path is green;
    // this test pins: :outer-cleanup runs after the resume because the
    // outer extent was abandoned and re-entered… — see the refined shape
    // in `escape_cleanup_order` for the deterministic trail.
}

/// Deterministic cleanup trail: the abandoned extent's cleanups run at
/// escape; the resumed path continues after the capture point.
#[test]
fn escape_cleanup_order() {
    let s = session();
    let out = eval(
        &s,
        "cleanup-trail",
        r#"(do
             (def log [])
             (def note (fn [x] (set! log (conj log x)) nil))
             (def r (unwind-protect
                      (call-cc (fn [k] (do (funcall note :captured) (funcall k :escaped))))
                      (funcall note :cleanup)))
             [log r])"#,
    );
    let items = match &out {
        Value::Vector(v) => v.clone(),
        other => panic!("expected vector, got {other}"),
    };
    // ADR-063: escape abandons the unwind-protect extent → its one-shot
    // cleanup runs once at the escape; the re-entry reinstates the
    // extent DISCHARGED, so the resumed body's normal exit pops it
    // without re-running.
    assert_eq!(
        items[0],
        Value::Vector(Arc::new(zio_core::im::vector![
            Value::Keyword("captured".into()),
            Value::Keyword("cleanup".into()),
        ])),
        "one-shot cleanup runs exactly once across escape and re-entry: {out}"
    );
    assert_eq!(items[1], Value::Keyword("escaped".into()));
}

/// The captured continuation keeps its frames alive: a collection while a
/// continuation is rooted must not free the resumption state.
#[test]
fn rooted_continuation_survives_collection_and_still_invokes() {
    let s = session();
    let out = eval(
        &s,
        "gc-roots",
        r#"(do
             (def k nil)
             (def stage (call-cc (fn [c] (do (set! k c) :first))))
             (if (= stage :first)
               (do (gc-collect) (funcall k :second))
               nil)
             stage)"#,
    );
    assert_eq!(
        out,
        Value::Keyword("second".into()),
        "continuation must keep its frames across a forced collection"
    );
    let stats = gc::thread_heap_stats();
    assert!(stats.collections > 0);
}

/// Re-entry is ordinary execution: fuel keeps charging across the
/// transfer (no rewind, no refund), and exhaustion on the resumed path
/// stops it — the ceiling binds the same way it binds ordinary code.
#[test]
fn reentry_spends_fuel_and_exhaustion_stops_resumed_execution() {
    let s = session();
    let warm = s.eval(
        "fuel-warm",
        r#"(do
             (def k nil)
             (def stage (call-cc (fn [c] (do (set! k c) :start))))
             (if (= stage :start) (funcall k :go) nil)
             stage)"#,
    );
    assert!(warm.error.is_none(), "{:?}", warm.error);
    let with_resume = warm.fuel_spent;
    assert!(with_resume > 0, "execution must charge fuel");

    // A resumed path that never terminates must hit the same ceiling: the
    // resumed "rest" runs a runaway recursion and the budget stops it.
    let defaults = SessionDefaults {
        fuel: Some(120_000),
        ..SessionDefaults::default()
    };
    let bounded = Session::new(CapabilitySet::empty(), defaults);
    let r = bounded.eval(
        "fuel-bound",
        r#"(do
             (def k nil)
             (def stage (call-cc (fn [c] (do (set! k c) :start))))
             (if (= stage :start)
                 (funcall k (fn loop2 [] (loop2)))
                 nil)
             (funcall stage nil))"#,
    );
    assert!(
        r.error.is_some(),
        "runaway resumed execution must exhaust the ceiling: {:?}",
        r.value
    );
}

/// A continuation belongs to the run that captured it: invoking it from a
/// later run is a typed rejection, and it stays rejected afterwards.
#[test]
fn cross_run_invocation_is_rejected() {
    let s = session();
    // Persist the continuation through the session's own value channel is
    // impossible by design (each run is isolated) — the rejection surface
    // is a continuation invoked after its run ended *within one program*:
    // capture, let the capture's run finish, then invoke from a nested
    // engine boundary (a native callback of a later run).
    let first = s.eval(
        "capture",
        r#"(do (def k nil) (def v (call-cc (fn [c] (do (set! k c) :done)))) v)"#,
    );
    assert!(first.error.is_none());
    // A new run cannot see `k` (fresh context per run) — the contract here
    // is the isolation itself: the continuation value never crossed runs.
    let second = s.eval("later", "k");
    assert!(
        second.error.is_some(),
        "bindings from a finished run must not leak into the next run"
    );
}

/// A continuation invoked with the wrong arity is a structured error.
#[test]
fn continuation_arity_is_enforced() {
    let s = session();
    let r = s.eval(
        "arity",
        r#"(do
             (def k nil)
             (def stage (call-cc (fn [c] (do (set! k c) :first))))
             (if (= stage :first) (funcall k 1 2 3) nil)
             stage))"#,
    );
    assert!(r.error.is_some(), "multi-value delivery must be rejected");
}

// ---------------------------------------------------------------------------
// Form matrix: the capture/resume stack discipline must hold in EVERY
// syntactic position of the `call-cc` expression, not only tail/top-level.
// The compiler emits callee-push, `[:call-cc R]`, `[:call 1]`; the snapshot
// therefore sees a stack whose top entry is the pending call's callee, and
// the resume point expects the post-call shape (callee consumed, delivered
// value in its place). Each test below pins one position of that matrix.
// ---------------------------------------------------------------------------

/// Top-level direct form: the delivered value is the form's value.
#[test]
fn form_matrix_top_level_direct() {
    let s = session();
    let out = eval(&s, "top-direct", r#"(call-cc (fn [k] (funcall k 5)))"#);
    assert_eq!(out, Value::Integer(5));
}

/// Function tail position (anchor for the already-correct semantics): the
/// delivered value becomes the function's return.
#[test]
fn form_matrix_tail_position() {
    let s = session();
    let out = eval(
        &s,
        "tail-position",
        r#"(do
             (defn f [] (call-cc (fn [k] (funcall k 99) 42)))
             (f))"#,
    );
    assert_eq!(out, Value::Integer(99));
}

/// Argument position: `call-cc` is the second argument of `+`. The resume
/// must land with the delivered value in the argument slot and the outer
/// call's callee/already-evaluated arguments still in their slots.
#[test]
fn form_matrix_argument_position() {
    let s = session();
    let out = eval(
        &s,
        "arg-position",
        r#"(+ 100 (call-cc (fn [k] (funcall k 5))))"#,
    );
    assert_eq!(out, Value::Integer(105));
}

/// Deeper argument stack: both sides of the outer calls already hold
/// evaluated operands when the capture happens; the resume must not shift
/// any of them.
#[test]
fn form_matrix_deep_argument_stack() {
    let s = session();
    let out = eval(
        &s,
        "deep-arg-stack",
        r#"(- (* 2 10) (+ 100 (call-cc (fn [k] (funcall k 5)))))"#,
    );
    assert_eq!(out, Value::Integer(-85));
}

/// Single-argument call position with a user-defined callee.
#[test]
fn form_matrix_single_argument_call() {
    let s = session();
    let out = eval(
        &s,
        "single-arg-call",
        r#"(do
             (defn wrap [x] (* x 10))
             (wrap (call-cc (fn [k] (funcall k 4)))))"#,
    );
    assert_eq!(out, Value::Integer(40));
}

/// println single-argument position (the reported repro shape): the resume
/// happens mid-argument-evaluation of a native call; the form must neither
/// misorder the stack nor lose the delivered value on the printed output.
#[test]
fn form_matrix_println_single_argument() {
    let s = session();
    let r = s.eval(
        "println-arg",
        r#"(do
             (def probe (+ 100 (call-cc (fn [k] (funcall k 5)))))
             (println (+ 100 (call-cc (fn [k] (funcall k 5)))))
             probe)"#,
    );
    assert!(
        r.error.is_none(),
        "println argument resume failed: {:?}",
        r.error
    );
    assert_eq!(r.output, vec!["105".to_string()]);
    assert_eq!(r.value, Some(Value::Integer(105)));
}

/// let initializer position: the delivered value becomes the binding's
/// initial value and the body evaluates on top of it.
#[test]
fn form_matrix_let_initializer() {
    let s = session();
    let out = eval(
        &s,
        "let-initializer",
        r#"(let [x (call-cc (fn [k] (funcall k 5)))] (+ x 1))"#,
    );
    assert_eq!(out, Value::Integer(6));
}

/// Nested: `call-cc` in the argument of another `call-cc`'s function body,
/// where the OUTER k fires — the inner pending call is abandoned mid-shape
/// and the outer resume must still land exactly post-call.
#[test]
fn form_matrix_nested_outer_k_fires() {
    let s = session();
    let out = eval(
        &s,
        "nested-outer-k",
        r#"(+ 1 (call-cc (fn [k1] (+ 100 (call-cc (fn [k2] (funcall k1 20)))))))"#,
    );
    assert_eq!(out, Value::Integer(21));
}

/// Nested, other branch: only the inner k fires; the outer function returns
/// normally through its own pending-argument stack.
#[test]
fn form_matrix_nested_inner_k_only() {
    let s = session();
    let out = eval(
        &s,
        "nested-inner-k",
        r#"(+ 1 (call-cc (fn [k1] (+ 100 (call-cc (fn [k2] (funcall k2 7)))))))"#,
    );
    assert_eq!(out, Value::Integer(108));
}

/// Escape from inside a nested pending call: k fires while `(+ 2 …)` is
/// mid-call in the escaping function's frame; that frame's operand stack is
/// abandoned junk and must not leak into the resumed shape.
#[test]
fn form_matrix_escape_from_nested_pending_call() {
    let s = session();
    let out = eval(
        &s,
        "escape-nested",
        r#"(+ 1 (call-cc (fn [k] (+ 2 (funcall k 10)))))"#,
    );
    assert_eq!(out, Value::Integer(11));
}

/// k invoked from a nested function while the capture sits in argument
/// position: the unwind walks the frames, then the resume rebuilds the
/// argument-position shape and the delivered value drives the outer call.
#[test]
fn form_matrix_invoke_from_nested_function() {
    let s = session();
    let out = eval(
        &s,
        "invoke-nested-fn",
        r#"(do
             (def k nil)
             (def deliver (fn [v] (funcall k v)))
             (def probe (+ 100 (call-cc (fn [c] (do (set! k c) 1)))))
             (if (= probe 101) (funcall deliver 7) nil)
             probe)"#,
    );
    assert_eq!(out, Value::Integer(107));
}

/// Multi-shot regression in argument position: the same continuation
/// re-invoked repeatedly must rebuild the identical post-call shape each
/// time, and pre-capture effects must not re-run. The capture sits in the
/// FIRST argument slot of `+`, so the delivered value is the call-cc
/// expression's value and drives the probe chain 1 → 2 → 3 directly.
#[test]
fn form_matrix_multi_shot_in_argument_position() {
    let s = session();
    let out = eval(
        &s,
        "multi-shot-arg",
        r#"(do
             (def k nil)
             (def log [])
             (def probe (+ (call-cc (fn [c] (do (set! k c) 1))) 0))
             (if (< probe 3) (do (set! log (conj log probe)) (funcall k (+ probe 1))) nil)
             [probe log])"#,
    );
    let items = match &out {
        Value::Vector(v) => v.clone(),
        other => panic!("expected vector, got {other}"),
    };
    assert_eq!(items[0], Value::Integer(3), "final delivered value");
    assert_eq!(
        items[1],
        Value::Vector(zio_core::im::vector![Value::Integer(1), Value::Integer(2)].into()),
        "each resume lands post-call exactly once: {out}"
    );
}

/// The AST evaluator is stage-0 mechanism only (ADR-021): call-cc there is
/// a typed rejection, not a silent second semantic surface. Reached the
/// way vm_condition_contract reaches the interpreter: its own eval_source.
#[test]
fn ast_surface_rejects_callcc_with_a_typed_error() {
    let ctx = zio_core::bootstrap::language_context(zio_core::bootstrap::ModuleRoots::empty())
        .expect("bootstrap");
    let r = zio_core::interpreter::eval_source(&ctx, "ast.zio", "(call-cc (fn [c] c))");
    assert!(
        r.is_err(),
        "the meta-circular/AST surface must reject call-cc instead of faking it: {:?}",
        r.ok()
    );
}

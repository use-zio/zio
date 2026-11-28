//! WP-06 slice 2 contract: `dynamic-wind` on the instruction VM (ADR-023).
//!
//! Each test pins one observable from the model: hook order on the normal
//! path, innermost-first `after` on every escape, outermost-first `before`
//! on continuation re-entry, the common-prefix rule (an extent live at the
//! invoke site re-runs neither hook), interplay with `unwind-protect`, and
//! heap visibility of the captured extent.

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

fn items(out: &Value) -> im::Vector<Value> {
    match out {
        Value::Vector(v) => (**v).clone(),
        other => panic!("expected vector, got {other}"),
    }
}

/// Normal path: before runs, then the body, then after; the form's value
/// is the body's.
#[test]
fn normal_path_runs_hooks_around_the_body() {
    let s = session();
    let out = eval(
        &s,
        "normal",
        r#"(def trace nil)
           (def note (fn [x] (set! trace (conj trace x)) nil))
           (def r (dynamic-wind
                    (fn [] (note :before))
                    (fn [] (note :body) :value)
                    (fn [] (note :after))))
           [trace r]"#,
    );
    let v = items(&out);
    assert_eq!(
        v[0],
        Value::Vector(Arc::new(zio_core::im::vector![
            Value::Keyword("before".into()),
            Value::Keyword("body".into()),
            Value::Keyword("after".into()),
        ])),
        "hooks bracket the body: {out}"
    );
    assert_eq!(v[1], Value::Keyword("value".into()), "value is the body's");
}

/// An error escaping two extents runs both exit hooks innermost-first,
/// then the restart recovery observes the value outside.
#[test]
fn error_escape_runs_exit_hooks_innermost_first() {
    let s = session();
    let out = eval(
        &s,
        "error-escape",
        r#"(def trace nil)
           (def note (fn [x] (set! trace (conj trace x)) nil))
           (def r (restart-case
                    (with-handlers ((boom (fn [c] (invoke-restart 'recover 42))))
                      (dynamic-wind
                        (fn [] (note :in1))
                        (fn []
                          (dynamic-wind
                            (fn [] (note :in2))
                            (fn [] (error! 'boom))
                            (fn [] (note :out2))))
                        (fn [] (note :out1))))
                    (recover [v] [v :recovered])))
           [trace r]"#,
    );
    let v = items(&out);
    assert_eq!(
        v[0],
        Value::Vector(Arc::new(zio_core::im::vector![
            Value::Keyword("in1".into()),
            Value::Keyword("in2".into()),
            Value::Keyword("out2".into()),
            Value::Keyword("out1".into()),
        ])),
        "exit hooks run innermost-first during the unwind: {out}"
    );
    assert_eq!(
        v[1],
        Value::Vector(Arc::new(zio_core::im::vector![
            Value::Integer(42),
            Value::Keyword("recovered".into())
        ])),
    );
}

/// A continuation escape abandons the extent (its `after` runs at the
/// escape); a later invocation from outside re-enters the extent — its
/// `before` runs — and the rest of the form completes with the exit hook
/// running again.
///
/// 0.3 L6 (audit D.2): capture and invocation share ONE form — each
/// top-level form is its own run, and a cross-form invoke is a typed
/// rejection now. The `if` gate doubles as the re-invoke guard: after the
/// resume, `r` is `:resumed`, so the replayed rest skips the call.
#[test]
fn continuation_escape_and_reentry() {
    let s = session();
    let out = eval(
        &s,
        "reentry",
        r#"(do
             (def trace nil)
             (def note (fn [x] (set! trace (conj trace x)) nil))
             (def saved nil)
             (def r (dynamic-wind
                      (fn [] (note :before))
                      (fn [] (call-cc (fn [c] (do (set! saved c) :body))))
                      (fn [] (note :after))))
             (if (= r :body) (saved :resumed) nil)
             trace)"#,
    );
    assert_eq!(
        out,
        Value::Vector(Arc::new(zio_core::im::vector![
            Value::Keyword("before".into()),
            Value::Keyword("after".into()),
            Value::Keyword("before".into()),
            Value::Keyword("after".into()),
        ])),
        "escape runs after, re-entry runs before, resumed exit runs after: {out}"
    );
}

/// Nested extents re-enter outermost-first: the continuation captured in
/// the inner wind re-establishes both extents from the outside in.
///
/// 0.3 L6: same-form shape (the cross-form invoke would be a typed
/// rejection). The `resumed?` cell fires the invoke exactly once — the
/// resume replays the rest of this form, and an ungated call would loop.
#[test]
fn nested_reentry_runs_entry_hooks_outermost_first() {
    let s = session();
    let out = eval(
        &s,
        "nested-reentry",
        r#"(do
             (def trace nil)
             (def note (fn [x] (set! trace (conj trace x)) nil))
             (def saved nil)
             (def resumed? false)
             (dynamic-wind
               (fn [] (note :in-outer))
               (fn []
                 (dynamic-wind
                   (fn [] (note :in-inner))
                   (fn [] (call-cc (fn [c] (do (set! saved c) :body))))
                   (fn [] (note :out-inner))))
               (fn [] (note :out-outer)))
             (if (not resumed?) (do (set! resumed? true) (saved :resumed)) nil)
             trace)"#,
    );
    assert_eq!(
        out,
        Value::Vector(Arc::new(zio_core::im::vector![
            Value::Keyword("in-outer".into()),
            Value::Keyword("in-inner".into()),
            Value::Keyword("out-inner".into()),
            Value::Keyword("out-outer".into()),
            Value::Keyword("in-outer".into()),
            Value::Keyword("in-inner".into()),
            Value::Keyword("out-inner".into()),
            Value::Keyword("out-outer".into()),
        ])),
        "re-entry installs outer extents before inner ones: {out}"
    );
}

/// Common-prefix rule (R7RS): invoking a continuation from inside the same
/// extent re-runs neither hook — the extent was never left.
#[test]
fn same_extent_invocation_re_runs_neither_hook() {
    let s = session();
    let out = eval(
        &s,
        "common-prefix",
        r#"(def trace nil)
           (def note (fn [x] (set! trace (conj trace x)) nil))
           (def r (dynamic-wind
                    (fn [] (note :before))
                    (fn [] (call-cc (fn [c] (c :delivered))))
                    (fn [] (note :after))))
           [trace r]"#,
    );
    let v = items(&out);
    assert_eq!(
        v[0],
        Value::Vector(Arc::new(zio_core::im::vector![
            Value::Keyword("before".into()),
            Value::Keyword("after".into()),
        ])),
        "same-extent transfer must not re-run hooks: {out}"
    );
    assert_eq!(v[1], Value::Keyword("delivered".into()));
}

/// Multi-shot: each invocation from outside re-enters the extent fresh,
/// running `before` and `after` again.
///
/// 0.3 L6: same-form shape. The stage checks gate the re-invokes — after
/// each resume the replayed rest sees the advanced stage, so the chain
/// terminates at :third.
#[test]
fn multi_shot_reentry_re_establishes_the_extent_each_time() {
    let s = session();
    let out = eval(
        &s,
        "multi-shot",
        r#"(do
             (def trace nil)
             (def note (fn [x] (set! trace (conj trace x)) nil))
             (def k nil)
             (def stage (dynamic-wind
                          (fn [] (note :in))
                          (fn [] (call-cc (fn [c] (do (set! k c) :first))))
                          (fn [] (note :out))))
             (if (= stage :first) (k :second) nil)
             (if (= stage :second) (k :third) nil)
             [stage (count trace)])"#,
    );
    let v = items(&out);
    assert_eq!(v[0], Value::Keyword("third".into()));
    assert_eq!(v[1], Value::Integer(6), "three enter/exits: {out}");
}

/// Interplay with unwind-protect: on re-entry both extents re-establish —
/// the wind's `before`, then the body's rest (wind `after`), then the
/// unwind-protect's cleanup (re-entry is a fresh activation of that
/// extent too, per the slice-1 model).
///
/// 0.3 L6: same-form shape with a fire-once gate (`resumed?`) — the
/// resume replays the rest of this form, and an ungated call would loop.
#[test]
fn unwind_protect_and_wind_re_establish_together() {
    let s = session();
    let out = eval(
        &s,
        "interplay",
        r#"(do
             (def trace nil)
             (def note (fn [x] (set! trace (conj trace x)) nil))
             (def k nil)
             (def resumed? false)
             (def r (unwind-protect
                      (dynamic-wind
                        (fn [] (note :wind-in))
                        (fn [] (call-cc (fn [c] (do (set! k c) :body))))
                        (fn [] (note :wind-out)))
                      (note :cleanup)))
             (if (not resumed?) (do (set! resumed? true) (k :resumed)) nil)
             trace)"#,
    );
    // ADR-063: the wind hooks replay on re-entry (replayable extents),
    // but the unwind-protect cleanup does NOT re-run — the first pass
    // executed it at its normal exit, so the re-entry reinstates the
    // extent discharged and the resumed body's exit pops it silently.
    assert_eq!(
        out,
        Value::Vector(Arc::new(zio_core::im::vector![
            Value::Keyword("wind-in".into()),
            Value::Keyword("wind-out".into()),
            Value::Keyword("cleanup".into()),
            Value::Keyword("wind-in".into()),
            Value::Keyword("wind-out".into()),
        ])),
        "wind re-establishes in dynamic order; unwind-protect stays one-shot: {out}"
    );
}

/// ADR-063 clause 3: an unwind-protect cleanup runs AT MOST ONCE across
/// escape, normal exit, and continuation re-entry. The escape ran it
/// already; the re-entry reinstalls the extent discharged, and the
/// resumed body's exit re-runs nothing.
#[test]
fn escaped_extent_reenters_with_its_cleanup_already_discharged() {
    let s = session();
    let out = eval(
        &s,
        "escape-once",
        r#"(do
             (def trace nil)
             (def note (fn [x] (set! trace (conj trace x)) nil))
             (def k nil)
             (def stage 0)
             (def r (unwind-protect
                      (do (call-cc (fn [c] (set! k c))) (note :body-end))
                      (note :cleanup)))
             (set! stage (+ stage 1))
             (if (= stage 1) (k :reentry) nil)
             trace)"#,
    );
    // First pass: body ends (:body-end), extent exits normally, cleanup
    // runs (:cleanup). The re-entry resumes INSIDE the body — :body-end
    // records a second time, but the discharged extent never re-runs the
    // cleanup.
    assert_eq!(
        out,
        Value::Vector(Arc::new(zio_core::im::vector![
            Value::Keyword("body-end".into()),
            Value::Keyword("cleanup".into()),
            Value::Keyword("body-end".into()),
        ])),
        "one-shot cleanup survives the re-entry without re-running: {out}"
    );
}

/// The captured continuation keeps its wind hooks alive across a forced
/// collection: the extent re-establishes and the hooks are still the
/// original closures.
///
/// 0.3 L6: same-form shape; the stage check gates the re-invoke.
#[test]
fn rooted_extent_survives_collection_and_re_enters() {
    let s = session();
    let out = eval(
        &s,
        "gc-roots",
        r#"(do
             (def trace nil)
             (def note (fn [x] (set! trace (conj trace x)) nil))
             (def k nil)
             (def stage (dynamic-wind
                          (fn [] (note :in))
                          (fn [] (call-cc (fn [c] (do (set! k c) :first))))
                          (fn [] (note :out))))
             (if (= stage :first)
               (do (gc-collect) (k :second))
               nil)
             stage)"#,
    );
    assert_eq!(
        out,
        Value::Keyword("second".into()),
        "extent hooks must survive a collection between capture and re-entry"
    );
    let stats = gc::thread_heap_stats();
    assert!(stats.collections > 0);
}

/// A `before` hook's error is an ordinary error of the enclosing extent:
/// the wind was never opened, so the body and the `after` hook never run.
#[test]
fn before_hook_error_opens_no_extent() {
    let s = session();
    let out = eval(
        &s,
        "before-error",
        r#"(def trace nil)
           (def note (fn [x] (set! trace (conj trace x)) nil))
           (def r (restart-case
                    (with-handlers ((early (fn [c] (invoke-restart 'skip))))
                      (dynamic-wind
                        (fn [] (error! 'early))
                        (fn [] (note :body) :value)
                        (fn [] (note :after-ran))))
                    (skip [] :skipped)))
           [trace r]"#,
    );
    let v = items(&out);
    assert_eq!(
        v[0],
        Value::Nil,
        "no extent existed: body and after never ran (trace never conj'd): {out}"
    );
    assert_eq!(v[1], Value::Keyword("skipped".into()));
}

/// The AST evaluator is stage-0 mechanism only (ADR-021): dynamic-wind
/// there is a typed rejection, not a second semantic surface. Reached the
/// way vm_condition_contract reaches the interpreter: its own eval_source.
#[test]
fn ast_surface_rejects_dynamic_wind_with_a_typed_error() {
    let ctx = zio_core::bootstrap::language_context(zio_core::bootstrap::ModuleRoots::empty())
        .expect("bootstrap");
    let r = zio_core::interpreter::eval_source(
        &ctx,
        "ast.zio",
        "(dynamic-wind (fn [] nil) (fn [] :b) (fn [] nil))",
    );
    assert!(
        r.is_err(),
        "the meta-circular/AST surface must reject dynamic-wind instead of faking it: {:?}",
        r.ok()
    );
}

/// Wrong arity is a compile-time rejection surfaced through eval.
#[test]
fn arity_is_enforced() {
    let s = session();
    let r = s.eval("arity", "(dynamic-wind (fn [] 1))");
    assert!(
        r.error.is_some(),
        "dynamic-wind requires exactly three arguments"
    );
}

/// The instructions survive the wire: a compiled module with winds
/// round-trips through the portable format and still runs its extents.
#[test]
fn wire_roundtrip_preserves_winds() {
    use zio_core::{bootstrap, bytecode};

    let src = r#"(def trace nil)
                  (def note (fn [x] (set! trace (conj trace x)) nil))
                  (def r (dynamic-wind
                           (fn [] (note :before))
                           (fn [] :body)
                           (fn [] (note :after))))
                  [trace r]"#;
    let io = std::sync::Arc::new(zio_core::io::BufferIoHost::default());
    let ctx = bootstrap::language_context_with_io(bootstrap::ModuleRoots::empty(), io)
        .expect("bootstrap");
    let compiled = bytecode::compile_source(&ctx, "wind.zio", src).expect("compile");
    let wire = bytecode::serialize_module(&compiled).expect("serialize");
    let module = bytecode::deserialize_module(&wire).expect("deserialize");
    let out = bytecode::execute_module(&ctx, &module).expect("execute");
    let v = match &out {
        Value::Vector(v) => v.clone(),
        other => panic!("expected vector, got {other}"),
    };
    assert_eq!(
        v[0],
        Value::Vector(Arc::new(zio_core::im::vector![
            Value::Keyword("before".into()),
            Value::Keyword("after".into()),
        ])),
    );
    assert_eq!(v[1], Value::Keyword("body".into()));
}

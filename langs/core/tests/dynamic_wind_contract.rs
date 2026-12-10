//! WP-06 slice 2 contract: `dynamic-wind` on the instruction VM (ADR-023).
//!
//! Each test pins one observable from the model: hook order on the normal
//! path, innermost-first `after` on every escape, outermost-first `before`
//! on continuation re-entry, the common-prefix rule (an extent live at the
//! invoke site re-runs neither hook), interplay with `unwind-protect`, and
//! heap visibility of the captured extent.

use std::sync::Arc;

use zio_core::error::EvalError;
use zio_core::gc;
use zio_core::value::Value;
use zio_core::{CapabilitySet, Session, SessionDefaults};

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::bytecode;
use zio_core::io::BufferIoHost;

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

/// Compile on an UNARMED context, then execute the compiled module on a
/// FRESH context armed with `fuel`: the meter holds the RUN's charges
/// alone, not the meta-face compile's. The restart shape's compile costs
/// ~204k steps today — more than `ESCAPE_BUDGET` — so a `Session::eval`
/// ceiling refuses in the compiler before any unwind, which is why the
/// G2 pair went red. The ADR-064 fold itself is a run-phase fact.
fn run_budgeted(source: &str, fuel: u64) -> Result<Value, EvalError> {
    let compile_ctx = bootstrap::language_context(ModuleRoots::empty()).expect("bootstrap");
    let module = bytecode::compile_source(&compile_ctx, "g2", source).expect("compile");
    let ctx =
        bootstrap::language_context_with_io(ModuleRoots::empty(), Arc::new(BufferIoHost::new()))
            .expect("bootstrap");
    ctx.set_step_ceiling(fuel);
    bytecode::execute_module(&ctx, &module)
}

/// Normal path: before runs, then the body, then after; the form's value
/// is the body's.
#[test]
fn normal_path_runs_hooks_around_the_body() {
    let s = session();
    let out = eval(
        &s,
        "normal",
        r#"(def trace [])
           (def note (fn [x] (set! trace (conj trace x)) nil))
           (def r (dynamic-wind
                    (fn [] (funcall note :before))
                    (fn [] (funcall note :body) :value)
                    (fn [] (funcall note :after))))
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
        r#"(def trace [])
           (def note (fn [x] (set! trace (conj trace x)) nil))
           (def r (restart-case
                    (with-handlers ((boom (fn [c] (invoke-restart 'recover 42))))
                      (dynamic-wind
                        (fn [] (funcall note :in1))
                        (fn []
                          (dynamic-wind
                            (fn [] (funcall note :in2))
                            (fn [] (error! 'boom))
                            (fn [] (funcall note :out2))))
                        (fn [] (funcall note :out1))))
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
             (def trace [])
             (def note (fn [x] (set! trace (conj trace x)) nil))
             (def saved nil)
             (def r (dynamic-wind
                      (fn [] (funcall note :before))
                      (fn [] (call-cc (fn [c] (do (set! saved c) :body))))
                      (fn [] (funcall note :after))))
             (if (= r :body) (funcall saved :resumed) nil)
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
             (def trace [])
             (def note (fn [x] (set! trace (conj trace x)) nil))
             (def saved nil)
             (def resumed? false)
             (dynamic-wind
               (fn [] (funcall note :in-outer))
               (fn []
                 (dynamic-wind
                   (fn [] (funcall note :in-inner))
                   (fn [] (call-cc (fn [c] (do (set! saved c) :body))))
                   (fn [] (funcall note :out-inner))))
               (fn [] (funcall note :out-outer)))
             (if (not resumed?) (do (set! resumed? true) (funcall saved :resumed)) nil)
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
        r#"(def trace [])
           (def note (fn [x] (set! trace (conj trace x)) nil))
           (def r (dynamic-wind
                    (fn [] (funcall note :before))
                    (fn [] (call-cc (fn [c] (funcall c :delivered))))
                    (fn [] (funcall note :after))))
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
             (def trace [])
             (def note (fn [x] (set! trace (conj trace x)) nil))
             (def k nil)
             (def stage (dynamic-wind
                          (fn [] (funcall note :in))
                          (fn [] (call-cc (fn [c] (do (set! k c) :first))))
                          (fn [] (funcall note :out))))
             (if (= stage :first) (funcall k :second) nil)
             (if (= stage :second) (funcall k :third) nil)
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
             (def trace [])
             (def note (fn [x] (set! trace (conj trace x)) nil))
             (def k nil)
             (def resumed? false)
             (def r (unwind-protect
                      (dynamic-wind
                        (fn [] (funcall note :wind-in))
                        (fn [] (call-cc (fn [c] (do (set! k c) :body))))
                        (fn [] (funcall note :wind-out)))
                      (funcall note :cleanup)))
             (if (not resumed?) (do (set! resumed? true) (funcall k :resumed)) nil)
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
             (def trace [])
             (def note (fn [x] (set! trace (conj trace x)) nil))
             (def k nil)
             (def stage 0)
             (def r (unwind-protect
                      (do (call-cc (fn [c] (set! k c))) (funcall note :body-end))
                      (funcall note :cleanup)))
             (set! stage (+ stage 1))
             (if (= stage 1) (funcall k :reentry) nil)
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
             (def trace [])
             (def note (fn [x] (set! trace (conj trace x)) nil))
             (def k nil)
             (def stage (dynamic-wind
                          (fn [] (funcall note :in))
                          (fn [] (call-cc (fn [c] (do (set! k c) :first))))
                          (fn [] (funcall note :out))))
             (if (= stage :first)
               (do (gc-collect) (funcall k :second))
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
        r#"(def trace [])
           (def note (fn [x] (set! trace (conj trace x)) nil))
           (def r (restart-case
                    (with-handlers ((early (fn [c] (invoke-restart 'skip))))
                      (dynamic-wind
                        (fn [] (error! 'early))
                        (fn [] (funcall note :body) :value)
                        (fn [] (funcall note :after-ran))))
                    (skip [] :skipped)))
           [trace r]"#,
    );
    let v = items(&out);
    assert_eq!(
        v[0],
        Value::Vector(Arc::new(zio_core::im::vector![])),
        "no extent existed: body and after never ran (trace stayed empty): {out}"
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

    let src = r#"(def trace [])
                  (def note (fn [x] (set! trace (conj trace x)) nil))
                  (def r (dynamic-wind
                           (fn [] (funcall note :before))
                           (fn [] :body)
                           (fn [] (funcall note :after))))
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

// ── ADR-079 clause 10: the escape-path wind-after obligation matrix ──
//
// On every escape path, each live dynamic-wind extent owes its after hook
// in dynamic-depth order, on the same unwind path as unwind-protect cleanup.

fn trace_of(output: &[String]) -> Vec<String> {
    output.to_vec()
}

fn split_cleanup_error(error: EvalError) -> (EvalError, EvalError) {
    match error {
        EvalError::WithCleanupError { cause, cleanup, .. } => (*cause, *cleanup),
        other => panic!("expected one WithCleanupError layer, got {other:?}"),
    }
}

/// The typed ADR-064 double report: ONE `WithCleanupError` layer whose
/// cause is the ORIGINAL condition and whose cleanup leaf is the budget
/// failure. The layer is destructured, not string-matched — the `Display`
/// form of `WithCleanupError` renders as `{cause}; during cleanup:
/// {cleanup}` and never mentions the variant name, so a Display check
/// cannot see a nested layer.
fn assert_budget_double_report(error: EvalError, label: &str) -> (EvalError, EvalError) {
    let (cause, cleanup) = split_cleanup_error(error);
    assert!(
        cause.to_string().contains("original-failure"),
        "{label}: cause must remain the original error: {cause}"
    );
    // The cleanup leaf is the budget failure — the VM's own step-ceiling
    // refusal, not a program error.
    let EvalError::Custom(message, _) = &cleanup else {
        panic!("{label}: cleanup must be the budget error, got {cleanup:?}");
    };
    assert!(
        message.contains("step ceiling reached"),
        "{label}: cleanup must report the VM's step-ceiling refusal: {message}"
    );
    assert!(
        !matches!(&cause, EvalError::WithCleanupError { .. }),
        "{label}: the report must not nest"
    );
    (cause, cleanup)
}

/// G1 row 1 — uncaught condition escape: all live extents run after,
/// innermost first, before the condition reaches the host.
#[test]
fn uncaught_escape_runs_every_live_extent_after_innermost_first() {
    let s = session();
    let r = s.eval(
        "g1-uncaught",
        r#"(dynamic-wind
             (fn [] nil)
             (fn []
               (dynamic-wind
                 (fn [] nil)
                 (fn [] (error! 'boom))
                 (fn [] (println "after-inner"))))
             (fn [] (println "after-outer")))"#,
    );
    assert!(r.error.is_some(), "the condition must escape uncaught");
    assert_eq!(
        trace_of(&r.output),
        vec!["after-inner".to_string(), "after-outer".to_string()],
        "every live extent's after runs, innermost first: {:?}",
        r.output
    );
}

/// G1 row 2 — a handler rethrows: the crossed extents still owe their
/// after hooks before the new condition reaches the host.
#[test]
fn rethrow_escape_runs_the_crossed_extent_afters() {
    let s = session();
    let r = s.eval(
        "g1-rethrow",
        r#"(with-handlers ((boom (fn [c] (error! 'rethrown "second-failure"))))
             (dynamic-wind
               (fn [] nil)
               (fn []
                 (dynamic-wind
                   (fn [] nil)
                   (fn [] (error! 'boom))
                   (fn [] (println "after-inner"))))
               (fn [] (println "after-outer"))))"#,
    );
    let error = r
        .error
        .as_ref()
        .expect("the rethrown condition must escape")
        .to_string();
    assert!(error.contains("second-failure"), "{error}");
    assert_eq!(
        trace_of(&r.output),
        vec!["after-inner".to_string(), "after-outer".to_string()],
        "the crossed extents still owe their after hooks: {:?}",
        r.output
    );
}

/// G1 row 3 — the zos try/catch boundary observes the error only after
/// every crossed extent has run its after hook.
#[test]
fn zos_try_capture_runs_the_crossed_extent_afters_before_the_catch() {
    let s = session();
    let r = s.eval(
        "g1-try",
        r#"(try
             (dynamic-wind
               (fn [] (println "in-outer"))
               (fn []
                 (dynamic-wind
                   (fn [] (println "in-inner"))
                   (fn [] (error! 'boom))
                   (fn [] (println "after-inner"))))
               (fn [] (println "after-outer")))
             (catch any (do (println "caught") :caught)))"#,
    );
    assert!(
        r.error.is_none(),
        "the catch captures the condition: {:?}",
        r.error
    );
    assert_eq!(r.value, Some(Value::Keyword("caught".into())));
    assert_eq!(
        trace_of(&r.output),
        vec![
            "in-outer".to_string(),
            "in-inner".to_string(),
            "after-inner".to_string(),
            "after-outer".to_string(),
            "caught".to_string(),
        ],
        "the crossed extents owe their after hooks before catch: {:?}",
        r.output
    );
}

const ESCAPE_BUDGET: u64 = 200_000;
const ESCAPE_SPIN: &str = "(loop [n 10000000] (if (= n 0) :done (recur (- n 1))))";

/// G1 row 4 — budget exhaustion inside after follows ADR-064's single
/// double-report shape and consumes only the remaining budget.
#[test]
fn budget_exhausted_inside_after_folds_once_under_the_original_error() {
    // The meter holds the RUN's charges alone (`run_budgeted`, this
    // file's documented harness): the compiled prelude grew the compile
    // phase past `ESCAPE_BUDGET`, and a `Session::eval` ceiling refuses
    // in the compiler before any unwind. The ADR-064 fold itself is a
    // run-phase fact; the ceiling value is unchanged.
    let r = run_budgeted(
        &format!(
            r#"(dynamic-wind
                 (fn [] nil)
                 (fn [] (error! 'boom "original-failure"))
                 (fn [] {ESCAPE_SPIN}))"#
        ),
        ESCAPE_BUDGET,
    );
    let error = r.expect_err("the budget must stop the after thunk");
    let _ = assert_budget_double_report(error, "dynamic-wind after");
}

/// G2 — restart and unwind-protect exits expose the same typed fold: the
/// original condition remains the cause, and the budget failure is cleanup.
///
/// The budget measures the compiled RUN, not the meta-face compile: both
/// shapes must be compared on the same run-phase ceiling (`ESCAPE_BUDGET`
/// is a compile-inclusive figure from before the frontend grew to ~204k).
/// A run-phase ceiling high enough for the body's condition and the first
/// cleanup charge, but far below an unbounded `ESCAPE_SPIN`, so the
/// cleanup is where it runs out. Both shapes use the SAME budget.
#[test]
fn restart_shape_double_report_matches_unwind_protect() {
    const RUN_BUDGET: u64 = 10_000;
    let up = run_budgeted(
        &format!(
            r#"(unwind-protect
                 (error! 'boom "original-failure")
                 {ESCAPE_SPIN})"#
        ),
        RUN_BUDGET,
    );
    let restart = run_budgeted(
        &format!(
            r#"(restart-case
                 (with-handlers ((boom (fn [c] (invoke-restart 'rec 42))))
                   (dynamic-wind
                     (fn [] nil)
                     (fn [] (error! 'boom "original-failure"))
                     (fn [] {ESCAPE_SPIN})))
                 (rec [v] [v :recovered]))"#
        ),
        RUN_BUDGET,
    );
    let (up_cause, up_cleanup) = assert_budget_double_report(
        up.expect_err("the budget must stop the unwind-protect cleanup"),
        "unwind-protect",
    );
    let (restart_cause, restart_cleanup) = assert_budget_double_report(
        restart.expect_err("the budget must stop the dynamic-wind after"),
        "restart-case",
    );
    assert!(matches!(up_cause, EvalError::Condition { .. }));
    assert!(matches!(restart_cause, EvalError::Condition { .. }));
    assert!(matches!(up_cleanup, EvalError::Custom(..)));
    assert!(matches!(restart_cleanup, EvalError::Custom(..)));
}

//! Control-transfer contract (语言设计「控制与效应」章): ONE computation
//! skeleton with entry/exit logs, switched through the five control
//! paths — normal return, restart, full-continuation re-entry, effect
//! resume, and cancellation — recording the result and the cleanup order
//! of each.
//!
//! The skeleton is a `dynamic-wind` whose before/after thunks log :enter
//! and :exit, so every path's transfer is visible in the same currency
//! (the wind bookkeeping) and the extents' discipline is checked against
//! one matrix, not five separate micro-worlds:
//!
//! - normal return: enter → body → exit, once each.
//! - restart: the signal crosses the extent OUT to the handler, the
//!   restart delivers back INTO the body, and the exit runs exactly once
//!   at the end (a restart transfer is not an unwind).
//! - continuation re-entry (multi-shot): re-entering an EXITED extent
//!   re-runs before, continues the body from the `call-cc` point (the
//!   pre-capture body does not re-run), and re-runs after on the second
//!   leave; the mutable state the body mutates is visible across
//!   re-entries (two visits).
//! - effect resume: the wind observes the suspension exactly once — the
//!   WP-06 common-prefix rule. This shape once re-ran the before thunk
//!   twice when the wind sat inside a function layer: the unwind's
//!   wind-pop record reset per activation level, so the resume's
//!   skip-list forgot extents popped in earlier iterations. Pinned here
//!   at both one-wind and nested-wind shapes.
//! - cancellation: a parked fiber harvested by a scope cancel leaves its
//!   extent THROUGH the cleanup (ADR-088 §5.1: the cancellation is a
//!   termination, not an abandonment — the frozen snapshot is reinstated
//!   for one unwind and the after thunk runs exactly once). This shape
//!   once dropped the snapshot wholesale, skipping the after thunk
//!   entirely.
//!
//! The ADR-043 park discipline is pinned by the coexistence case: while
//! one fiber sits parked inside a wind, OTHER fibers complete — the
//! frozen extent rides in the park snapshot, not on the shared dynamic
//! chain. (The capture used to take the whole chain, and every other
//! fiber's Return/TailCall was then rejected as scope-discarding.)
//!
//! Events close the loop on「哪个机制负责哪一步」: each mechanism's
//! transfer runs through a named compiled function, so the event trace
//! names the mechanism at the moment it acts; fuel and gc statistics
//! ride the same run envelope.

use zio_core::bootstrap::{ModuleRoots, language_context};
use zio_core::bytecode;
use zio_core::value::Value;
use zio_core::{CapabilitySet, Session, SessionDefaults};

fn session() -> Session {
    Session::new(CapabilitySet::empty(), SessionDefaults::default())
}

fn context() -> zio_core::context::EvalContext {
    language_context(ModuleRoots::empty()).expect("bootstrap")
}

fn run(source: &str) -> Value {
    let s = session();
    let r = s.eval("control.zio", source);
    match r.error {
        Some(error) => panic!("run failed: {error}\n{source}"),
        None => r.value.expect("successful run must produce a value"),
    }
}

fn log_of(value: &Value) -> Vec<String> {
    let Value::Vector(items) = value else {
        panic!("expected a log vector, got {value:?}");
    };
    items
        .iter()
        .map(|item| match item {
            Value::Keyword(k) => format!(":{k}"),
            Value::String(s) => (s.clone()).to_string(),
            Value::Nil => "nil".to_string(),
            Value::Boolean(b) => format!("{b}"),
            Value::Integer(i) => format!("{i}"),
            other => format!("{other:?}"),
        })
        .collect()
}

/// The shared skeleton: a computation with entry/exit logs around a
/// caller-supplied body. Every variant below drives the SAME shape.
const SKELETON: &str = "\
(def log (make-cell []))
(defun note (x) (cell-set! log (vector-conj (cell-get log) x)))
(defun probe-with (body)
  (dynamic-wind
    (fn () (note :enter))
    (fn () (note :body) (call body))
    (fn () (note :exit))))
";

// ── 1. normal return ─────────────────────────────────────────────

#[test]
fn normal_return_runs_enter_body_exit_once() {
    let value = run(&format!(
        "{SKELETON}\
         (do (def r (probe-with (fn () (note :work) :ok))) [r (cell-get log)])"
    ));
    let Value::Vector(items) = &value else {
        panic!("expected [result log], got {value:?}");
    };
    assert_eq!(
        items[0],
        Value::Keyword("ok".into()),
        "the body's value returns"
    );
    assert_eq!(
        log_of(&items[1]),
        [":enter", ":body", ":work", ":exit"],
        "the normal path runs each stage once, in order"
    );
}

// ── 2. restart: signal crosses the extent out, recovery lands back in ──

#[test]
fn a_restart_delivers_back_inside_the_extent_and_cleanup_runs_once() {
    let value = run(&format!(
        "{SKELETON}\
         (defun transfer-by-restart () (invoke-restart 'use-default 42))
         (do (def r (with-handlers ((boom (fn (c) (transfer-by-restart))))
                      (probe-with (fn ()
                        (note :signaling)
                        (restart-case (error 'boom \"payload\")
                          (use-default [v] (note :restarted) v))))))
                    [r (cell-get log)])"
    ));
    let Value::Vector(items) = &value else {
        panic!("expected [result log], got {value:?}");
    };
    assert_eq!(
        items[0],
        Value::Integer(42),
        "the restart's value is the protected form's value"
    );
    assert_eq!(
        log_of(&items[1]),
        [":enter", ":body", ":signaling", ":restarted", ":exit"],
        "the signal crosses the extent out, the restart lands back inside, \
         and the exit runs exactly once at the end"
    );
}

// ── 3. full continuation: multi-shot re-entry of an exited extent ──

#[test]
fn a_continuation_reentry_reruns_the_extent_hooks_of_an_exited_extent() {
    // First pass escapes with :first; the one-shot re-entry delivers nil
    // at the call-cc point. The re-entry re-runs before (the extent had
    // exited), continues AFTER the call-cc point (the pre-capture body
    // does not re-run), re-runs after, and the body's cell shows BOTH
    // visits — the mutation is visible to the re-entered computation.
    let value = run("(do (def visits (make-cell 0))
             (def saved nil)
             (def log3 (make-cell []))
             (defun note3 (x) (cell-set! log3 (vector-conj (cell-get log3) x)))
             (defun probe3 ()
               (dynamic-wind
                 (fn () (note3 :enter))
                 (fn () (note3 :body)
                        (call-cc (fn (k) (set! saved k) :first))
                        (cell-set! visits (+ (cell-get visits) 1))
                        (note3 :body-end)
                        :body-value)
                 (fn () (note3 :exit))))
             (defun re-enter-by-continuation () (call k3 nil))
             (def r3 (probe3))
             (if saved
               (do (def k3 saved) (set! saved nil) (re-enter-by-continuation))
               nil)
             [r3 (cell-get log3) (cell-get visits)])");
    let Value::Vector(items) = &value else {
        panic!("expected [result log visits], got {value:?}");
    };
    assert_eq!(
        items[0],
        Value::Keyword("body-value".into()),
        "the replay rebinds the capture site's binding with the second pass"
    );
    assert_eq!(
        log_of(&items[1]),
        [
            ":enter",
            ":body",
            ":body-end",
            ":exit", // first pass
            ":enter",
            ":body-end",
            ":exit", // re-entry: before again, body resumes at the call-cc point
        ],
        "the exited extent's hooks re-run; the captured prefix does not"
    );
    assert_eq!(
        items[2],
        Value::Integer(2),
        "the body's mutable state survived across the re-entry (two visits)"
    );
}

// ── 4. effect resume: the extent observes the suspension exactly once ──

#[test]
fn an_effect_resume_continues_from_the_perform_point_without_rerunning_the_extent() {
    // The wind sits INSIDE a function layer (probe-with's body thunk) —
    // the shape that once re-ran before twice because the unwind's
    // wind-pop record reset per activation level. The common-prefix rule
    // says: live at both capture and invoke → no hooks re-run.
    let value = run(&format!(
        "{SKELETON}\
         (defun resume-effect (r) (call r [:resumed :x]))
         (do (def r (probe-with (fn ()
                      (note :performing)
                      (handle (perform 'query :x)
                              ('query (what) (note :handling) (resume-effect #'resume))))))
                    [r (cell-get log)])"
    ));
    let Value::Vector(items) = &value else {
        panic!("expected [result log], got {value:?}");
    };
    let Value::Vector(resumed) = &items[0] else {
        panic!("the handle delivers the resumed value, got {:?}", items[0]);
    };
    assert_eq!(
        resumed.iter().map(|v| format!("{v:?}")).collect::<Vec<_>>(),
        vec!["Keyword(\"resumed\")", "Keyword(\"x\")"],
    );
    assert_eq!(
        log_of(&items[1]),
        [":enter", ":body", ":performing", ":handling", ":exit"],
        "the wind observes the suspension exactly once: no before re-run, one exit"
    );
}

#[test]
fn nested_extents_exit_inner_first_and_re_run_nothing_on_resume() {
    let value = run("(do (def log4 (make-cell []))
             (defun note4 (x) (cell-set! log4 (vector-conj (cell-get log4) x)))
             (defun resume-effect (r) (call r [:resumed :x]))
             (dynamic-wind
               (fn () (note4 :outer-enter))
               (fn ()
                 (dynamic-wind
                   (fn () (note4 :inner-enter))
                   (fn () (note4 :body)
                          (handle (perform 'query :x)
                                  ('query (what) (note4 :handling) (resume-effect #'resume))))
                   (fn () (note4 :inner-exit))))
               (fn () (note4 :outer-exit)))
             (cell-get log4))");
    assert_eq!(
        log_of(&value),
        [
            ":outer-enter",
            ":inner-enter",
            ":body",
            ":handling",
            ":inner-exit",
            ":outer-exit",
        ],
        "both extents live at the perform point: no hook re-runs, exits go inner-first"
    );
}

#[test]
fn a_resume_delivers_a_single_value_into_a_multiple_value_context() {
    // ADR-050: the resume path delivers single values — the clause may
    // produce a multiple value, the perform point receives its primary.
    let value = run("(multiple-value-bind (a b)
            (handle (perform 'query :mv)
                    ('query (what) (resume (values :primary :dropped))))
          [a b])");
    let Value::Vector(items) = &value else {
        panic!("expected [a b], got {value:?}");
    };
    assert_eq!(
        items[0],
        Value::Keyword("primary".into()),
        "the resume's primary value lands at the perform point"
    );
    assert_eq!(
        items[1],
        Value::Nil,
        "the resume path is single-value: the second value does not travel"
    );
}

// ── 5. cancellation: a harvested parked fiber's extent closes exactly once ──

#[test]
fn cancellation_unwinds_a_parked_fibers_extent_exactly_once() {
    // The victim parks inside a wind extent; the canceler harvests its
    // scope (ADR-088 §5.1). The frozen snapshot is reinstated for ONE
    // cancellation unwind: the after thunk runs exactly once and the
    // body never resumes. The canceler itself completes and the timer is
    // pruned (run! does not wait out the victim's 60s sleep).
    let value = run("(do (def sched (scheduler-new))
             (def scope (scope-new sched 0))
             (def log5 (make-cell []))
             (defun note5 (x) (cell-set! log5 (vector-conj (cell-get log5) x)))
             (defun cancel-scope () (scope-cancel! sched scope))
             (scheduler-spawn! sched (fn ()
               (scope-enter! sched scope)
               (dynamic-wind
                 (fn () (note5 :enter))
                 (fn () (perform 'sleep 60000) nil)
                 (fn () (note5 :exit)))
               nil))
             (scheduler-spawn! sched (fn ()
               (perform 'sleep 20)
               (note5 :canceler-wakes)
               (cancel-scope)
               nil))
             (scheduler-run! sched)
             (note5 :run-complete)
             (cell-get log5))");
    assert_eq!(
        log_of(&value),
        [":enter", ":canceler-wakes", ":exit", ":run-complete"],
        "the harvested fiber's extent closes through its cleanup exactly \
         once, and the run completes without waiting out the pruned timer"
    );
}

// ── 6. park discipline: a parked extent must not block other fibers ──

#[test]
fn a_parked_extent_does_not_block_other_fibers() {
    // One fiber parks INSIDE a wind extent; the second fiber completes
    // while the extent is frozen, and the victim wakes into its extent
    // and leaves it properly. The park snapshot owns only the fiber's
    // own dynamic frames — a whole-chain capture (the old behavior) made
    // every other fiber's return a scope-discarding error.
    let value = run("(do (def sched (scheduler-new))
             (def log6 (make-cell []))
             (defun note6 (x) (cell-set! log6 (vector-conj (cell-get log6) x)))
             (scheduler-spawn! sched (fn ()
               (dynamic-wind
                 (fn () (note6 :enter))
                 (fn () (perform 'sleep 100) (note6 :victim-wakes) nil)
                 (fn () (note6 :exit)))
               nil))
             (scheduler-spawn! sched (fn ()
               (perform 'sleep 20)
               (note6 :second-done)
               nil))
             (scheduler-run! sched)
             (cell-get log6))");
    assert_eq!(
        log_of(&value),
        [":enter", ":second-done", ":victim-wakes", ":exit"],
        "the second fiber completes while the victim is parked; the victim \
         wakes into its extent and exits exactly once"
    );
}

// ── 7. events name the mechanism; the stats close the loop ──────────

#[test]
fn events_name_the_mechanism_for_each_transfer_and_stats_record_the_run() {
    // Each mechanism's transfer runs through a named compiled function,
    // so the event trace says WHICH mechanism acted: transfer-by-restart,
    // re-enter-by-continuation, resume-effect, cancel-scope — each a
    // call event, in variant order. The gc statistics of the same run
    // close the resource leg (the plan asks for output, events and
    // resource statistics together).
    use std::sync::Arc;
    use zio_core::observer::Observer;

    let recording = Arc::new(zio_core::observer::RecordingObserver::new());
    let ctx = context();
    let module = bytecode::compile_source(
        &ctx,
        "control-events.zio",
        "(do (def log7 (make-cell []))
             (defun note7 (x) (cell-set! log7 (vector-conj (cell-get log7) x)))
             (defun probe7 (body)
               (dynamic-wind
                 (fn () (note7 :enter))
                 (fn () (note7 :body) (call body) nil)
                 (fn () (note7 :exit)))
               nil)
             (defun transfer-by-restart () (invoke-restart 'use-default 42))
             (defun resume-effect (r) (call r [:resumed :x]))
             (defun re-enter-by-continuation () (call k3 nil))
             (defun cancel-scope () (scope-cancel! sched7 scope7))
             ;; 1. normal return
             (probe7 (fn () :ok))
             ;; 2. restart
             (with-handlers ((boom (fn (c) (transfer-by-restart))))
               (probe7 (fn ()
                 (restart-case (error 'boom \"payload\")
                   (use-default [v] (note7 :restarted) v)))))
             ;; 3. continuation re-entry (one-shot)
             (def saved nil)
             (def r3 (dynamic-wind
                       (fn () (note7 :enter))
                       (fn () (call-cc (fn (k) (set! saved k) :first)) nil)
                       (fn () (note7 :exit))))
             (if saved
               (do (def k3 saved) (set! saved nil) (re-enter-by-continuation))
               nil)
             ;; 4. effect resume
             (probe7 (fn ()
               (handle (perform 'query :x)
                       ('query (what) (resume-effect #'resume)))))
             ;; 5. cancellation
             (def sched7 (scheduler-new))
             (def scope7 (scope-new sched7 0))
             (scheduler-spawn! sched7 (fn ()
               (scope-enter! sched7 scope7)
               (perform 'sleep 60000)
               nil))
             (scheduler-spawn! sched7 (fn ()
               (perform 'sleep 20)
               (cancel-scope)
               nil))
             (scheduler-run! sched7)
             [(cell-get log7) (gc-collect)])",
    )
    .expect("compile matrix");
    ctx.attach_observer(recording.clone());
    let value = bytecode::execute_module(&ctx, &module).expect("run matrix");

    // The event trace names each mechanism's transfer, in variant order.
    let events = recording
        .recorded_recording()
        .expect("the recording observer records");
    let mut positions: Vec<(&str, usize)> = Vec::new();
    for (index, event) in events.iter().enumerate() {
        // A transfer in tail position reports as a tail-call event with
        // the same callee detail — the mechanism is named either way.
        if !matches!(
            event.kind,
            zio_core::observer::EventKind::Call | zio_core::observer::EventKind::TailCall
        ) {
            continue;
        }
        let name = event.detail.as_str();
        if matches!(
            name,
            "transfer-by-restart" | "re-enter-by-continuation" | "resume-effect" | "cancel-scope"
        ) && !positions.iter().any(|(n, _)| *n == name)
        {
            positions.push((name, index));
        }
    }
    let names: Vec<&str> = positions.iter().map(|(n, _)| *n).collect();
    assert_eq!(
        names,
        vec![
            "transfer-by-restart",
            "re-enter-by-continuation",
            "resume-effect",
            "cancel-scope",
        ],
        "each mechanism's transfer appears exactly once, in variant order"
    );
    let at = |name: &str| positions.iter().find(|(n, _)| *n == name).unwrap().1;
    assert!(
        at("transfer-by-restart") < at("re-enter-by-continuation")
            && at("re-enter-by-continuation") < at("resume-effect")
            && at("resume-effect") < at("cancel-scope"),
    );

    // The resource statistics: the forced collection is visible.
    let Value::Vector(items) = &value else {
        panic!("expected [log stats], got {value:?}");
    };
    let Value::Map(stats) = &items[1] else {
        panic!("expected a gc stats map, got {:?}", items[1]);
    };
    let collections = stats
        .get(&Value::Keyword("collections".into()))
        .expect("gc stats carry :collections");
    assert!(
        matches!(collections, Value::Integer(n) if *n >= 1),
        "the forced collection is visible in the statistics: {collections:?}"
    );
}

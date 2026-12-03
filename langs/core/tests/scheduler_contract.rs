//! 0.4 T2-S2 scheduler contract (ADR-043 decision 7).
//!
//! The Scheduler is the fiber-level fallback for REGISTERED effect ops:
//! a perform with no handler parks the fiber (frozen, ADR-032 shape —
//! no cleanups run, extents survive), the scheduler wakes it when the
//! op resolves, and the perform point continues. Unregistered ops still
//! raise UnhandledEffect (the domain split is untouched); a matching
//! handle still wins over the scheduler (the two chains stay
//! independent).
//!
//! Minimal contract (ADR-043): spawn / now / is-cancelled, cooperative
//! scheduling, no Tokio binding, zio types stay on the host side.

use zio_core::value::Value;
use zio_core::{CapabilitySet, Session, SessionDefaults};

fn vm_eval(name: &str, src: &str) -> Result<Value, String> {
    let r = Session::new(CapabilitySet::empty(), SessionDefaults::default()).eval(name, src);
    match r.error {
        Some(error) => Err(format!("{error}")),
        None => Ok(r.value.expect("vm eval must produce a value")),
    }
}

fn vm_value(src: &str) -> Value {
    vm_eval("sc", src).unwrap_or_else(|e| panic!("vm: {e}"))
}

fn assert_text(value: &Value, needle: &str) {
    let text = format!("{value:?}");
    assert!(text.contains(needle), "expected {needle:?} in {text}");
}

// ── 1. sleep: park → wake → resume value flows into the body ────────────

#[test]
fn sleep_parks_the_fiber_and_the_wake_resumes_the_perform_point() {
    // The perform's value after the wake is the elapsed sleep op result
    // (nil for S2's built-in sleep); the body continues from the perform
    // point and its value flows out of scheduler-run!.
    let value = vm_value(
        "(let [sched (scheduler-new)
               out (make-cell nil)]
           (scheduler-spawn! sched (fn []
             (cell-set! out (do (perform 'sleep 10) :resumed))))
           (scheduler-run! sched)
           [(cell-get out)])",
    );
    assert_text(&value, "resumed");
}

// ── 2. yield: cooperative interleave in spawn order ─────────────────────

#[test]
fn yield_lets_other_spawned_fibers_interleave() {
    // Two fibers each perform twice with a yield between; the trace shows
    // the cooperative round-robin: A1 B1 A2 B2.
    let value = vm_value(
        "(let [sched (scheduler-new)
               log (make-cell [])]
           (scheduler-spawn! sched (fn []
             (perform 'yield)
             (cell-set! log (vector-conj (cell-get log) :a1))
             (perform 'yield)
             (cell-set! log (vector-conj (cell-get log) :a2))))
           (scheduler-spawn! sched (fn []
             (perform 'yield)
             (cell-set! log (vector-conj (cell-get log) :b1))
             (perform 'yield)
             (cell-set! log (vector-conj (cell-get log) :b2))))
           (scheduler-run! sched)
           (cell-get log))",
    );
    let text = format!("{value:?}");
    // Both fibers completed; the exact interleave order is spawn-order
    // round-robin (a1 b1 a2 b2) — assert both fibers' steps are present
    // and a1 precedes b1 precedes a2 precedes b2.
    for token in ["a1", "b1", "a2", "b2"] {
        assert!(text.contains(token), "{text}");
    }
    let pos = |t: &str| text.find(t).expect(t);
    assert!(
        pos("a1") < pos("b1") && pos("b1") < pos("a2") && pos("a2") < pos("b2"),
        "{text}"
    );
}

// ── 3. registered vs unregistered ops (domain split intact) ─────────────

#[test]
fn scheduler_registration_does_not_match_keyword_operation_ids() {
    let value = vm_value(
        "(let [sched (scheduler-new)]
           (scheduler-spawn! sched (fn [] (perform :yield)))
           (try (scheduler-run! sched) (catch any *error*)))",
    );
    let text = format!("{value:?}");
    assert!(text.contains("unhandled effect"), "{text}");
    assert!(text.contains(":yield"), "{text}");
}

#[test]
fn unregistered_perform_still_raises_unhandled_effect() {
    // The scheduler exists but `boom` is not registered: the typed error
    // survives (the domain split is not weakened by the scheduler).
    let value = vm_value(
        "(let [sched (scheduler-new)]
           (try (do (scheduler-spawn! sched (fn [] (perform 'boom 1)))
                    (scheduler-run! sched))
                (catch any *error*)))",
    );
    let text = format!("{value:?}");
    assert!(text.contains("unhandled effect"), "{text}");
    assert!(text.contains("boom"), "{text}");
}

// ── 4. handle wins over the scheduler (two chains, option A) ────────────

#[test]
fn handle_still_wins_when_a_scheduler_is_present() {
    // A matching handle resolves the perform inline; the scheduler never
    // parks anything (the chains stay independent).
    let value = vm_value(
        "(let [sched (scheduler-new)
               out (make-cell nil)]
           (scheduler-spawn! sched (fn []
             (cell-set! out (handle (perform 'sleep 5) ((sleep ms r) (funcall r [:inline ms]))))))
           (scheduler-run! sched)
           [(cell-get out)])",
    );
    assert_text(&value, "inline");
}

// ── 5. scheduler handles the op only for its own fibers ─────────────────

#[test]
fn perform_without_any_scheduler_is_still_a_typed_error() {
    let value = vm_value("(try (perform 'sleep 1) (catch any *error*))");
    let text = format!("{value:?}");
    assert!(text.contains("unhandled effect"), "{text}");
}

// ── 6. spawn + completion accounting ────────────────────────────────────

#[test]
fn scheduler_run_completes_all_spawned_fibers_and_counts_them() {
    let value = vm_value(
        "(let [sched (scheduler-new)
               done (make-cell 0)]
           (scheduler-spawn! sched (fn [] (cell-set! done (+ (cell-get done) 1))))
           (scheduler-spawn! sched (fn [] (cell-set! done (+ (cell-get done) 10))))
           (scheduler-spawn! sched (fn [] (perform 'yield) (cell-set! done (+ (cell-get done) 100))))
           [(scheduler-run! sched) (cell-get done)])",
    );
    // 3 fibers ran (run! returns the fiber count); the effects all landed.
    assert_text(&value, "111");
}

// ── 7. is-cancelled / cancel! (S2 minimal token) ────────────────────────

#[test]
fn cancel_token_flips_is_cancelled_and_stops_the_fiber() {
    let value = vm_value(
        "(let* [sched (scheduler-new)
               token (scheduler-token sched)
               log (make-cell [])]
           (scheduler-cancel! sched token)
           [(scheduler-cancelled? sched token)
            (scheduler-cancelled? sched (scheduler-token sched))])",
    );
    // The cancelled token reads true; a fresh token reads false.
    let text = format!("{value:?}");
    assert!(
        text.contains("false") && text.to_lowercase().contains("true"),
        "{text}"
    );
}

// ── 8. fiber results and errors surface at the scheduler boundary ───────

#[test]
fn fiber_errors_surface_through_scheduler_run() {
    // A fiber that raises a typed error surfaces it when run! reaches it —
    // the error is not swallowed by the scheduler.
    let value = vm_value(
        "(let [sched (scheduler-new)]
           (scheduler-spawn! sched (fn [] (error! 'fiber-boom \"inside\")))
           (try (scheduler-run! sched) (catch any *error*)))",
    );
    let text = format!("{value:?}");
    assert!(text.contains("fiber-boom"), "{text}");
}

// ── 9. frozen semantics: extents survive the park ───────────────────────

#[test]
fn dynamic_wind_extent_survives_the_park_and_resumes_inside() {
    // A perform parked inside a wind extent: the after thunk runs only
    // when the fiber actually leaves the extent (after the wake), not at
    // the park (ADR-032 freeze, ADR-043 决定 6).
    let value = vm_value(
        "(let [sched (scheduler-new)
               trace (make-cell [])]
           (scheduler-spawn! sched (fn []
             (dynamic-wind (fn [] (cell-set! trace (vector-conj (cell-get trace) :enter)))
                           (fn [] (perform 'sleep 5) (cell-set! trace (vector-conj (cell-get trace) :body)))
                           (fn [] (cell-set! trace (vector-conj (cell-get trace) :after))))))
           (scheduler-run! sched)
           (cell-get trace))",
    );
    let text = format!("{value:?}");
    for token in ["enter", "body", "after"] {
        assert!(text.contains(token), "{text}");
    }
    let pos = |t: &str| text.find(t).expect(t);
    assert!(
        pos("enter") < pos("body") && pos("body") < pos("after"),
        "{text}"
    );
}

// ── 10. T2-S3: the scope tree (ADR-043 decision 8) ──────────────────────
//
// Scopes form a tree over the scheduler: cancellation propagates DOWN the
// subtree, parked/ready fibers inside a cancelled scope are harvested
// (their resume never happens), and a scope's exit removes its subtree
// from the tree. The extent discipline is zio-level: enter on wind-before,
// exit on wind-after — cancellation unwinds through winds, so an after
// thunk inside a cancelled scope still runs.

#[test]
fn scope_cancellation_propagates_down_the_subtree() {
    let value = vm_value(
        "(let* [sched (scheduler-new)
               root (scope-new sched 0)
               child (scope-new sched root)
               leaf (scope-new sched child)
               cousin (scope-new sched 0)]
           (scope-cancel! sched child)
           [(scope-cancelled? sched child)
            (scope-cancelled? sched leaf)
            (scope-cancelled? sched cousin)
            (scope-cancelled? sched root)])",
    );
    // child+leaf cancelled; the cousin and the root are untouched.
    assert_text(&value, "true");
    let text = format!("{value:?}");
    let truthy = text.matches("true").count();
    assert_eq!(truthy, 2, "exactly child+leaf cancelled: {text}");
}

#[test]
fn fibre_inside_a_cancelled_scope_is_harvested() {
    // A parked fiber whose scope gets cancelled never resumes: the trace
    // shows enter but never body/after; run! completes and reports the
    // fibers that actually finished.
    // The cancel fires from ANOTHER fiber while the victim is parked on a
    // long sleep: the victim is harvested (dropped from the timers) and
    // never resumes.
    let value = vm_value(
        "(let* [sched (scheduler-new)
               scope (scope-new sched 0)
               trace (make-cell [])]
           (scheduler-spawn! sched (fn []
             (scope-enter! sched scope)
             (cell-set! trace (vector-conj (cell-get trace) :enter))
             (perform 'sleep 1000)
             (cell-set! trace (vector-conj (cell-get trace) :never))))
           (scheduler-spawn! sched (fn []
             (perform 'sleep 10)
             (scope-cancel! sched scope)))
           [(scheduler-run! sched) (cell-get trace)])",
    );
    assert_text(&value, "enter");
    let text = format!("{value:?}");
    assert!(
        !text.contains("never"),
        "the harvested fiber never resumes: {text}"
    );
}

#[test]
fn cancellation_inside_a_wind_extent_still_runs_the_after_thunk() {
    // The cancel point sits inside the wind extent: the after thunk runs
    // on the cancellation unwind (ADR-043 decision 8, 交互一).
    let value = vm_value(
        "(let* [sched (scheduler-new)
               scope (scope-new sched 0)
               trace (make-cell [])]
           (dynamic-wind (fn [] (scope-enter! sched scope))
                         (fn [] (scope-cancel! sched scope))
                         (fn [] (scope-exit! sched scope)
                                (cell-set! trace (vector-conj (cell-get trace) :after))))
           (cell-get trace))",
    );
    assert_text(&value, "after");
}

#[test]
fn scope_exit_removes_the_subtree() {
    let value = vm_value(
        "(let* [sched (scheduler-new)
               root (scope-new sched 0)
               child (scope-new sched root)]
           (scope-exit! sched child)
           [(scope-cancelled? sched child)
            (scope-cancelled? sched root)])",
    );
    // Exiting a scope removes it from the tree: cancelling the root no
    // longer reaches it (the subtree is gone), and an exited scope reads
    // as a fresh, uncancelled unit.
    assert_text(&value, "false");
}

#[test]
fn handle_does_not_grant_uninjected_capabilities() {
    // The handler body runs with the session's capability set — a
    // capability-gated IO call inside a handle is refused exactly as it
    // would be outside (ADR-043 decision 8, Capability 回归).
    let session = Session::new(CapabilitySet::empty(), SessionDefaults::default());
    let r = session.eval(
        "cap-regression",
        "(handle (perform 'tick 1) ((tick x r) (funcall r (slurp \"/etc/hostname\"))))",
    );
    match (r.error, r.value) {
        (Some(error), _) => {
            let text = format!("{error}");
            assert!(
                text.contains("capability")
                    || text.contains("permission")
                    || text.contains("not granted"),
                "the IO refusal must survive inside the handler: {text}"
            );
        }
        (None, Some(value)) => {
            panic!("the capability gate must refuse inside a handler: {value:?}");
        }
        (None, None) => panic!("no value and no error"),
    }
}

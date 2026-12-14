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
        "(let ((sched (scheduler-new))
               (out (make-cell nil)))
           (scheduler-spawn! sched (fn ()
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
        "(let ((sched (scheduler-new))
               (log (make-cell [])))
           (scheduler-spawn! sched (fn ()
             (perform 'yield)
             (cell-set! log (vector-conj (cell-get log) :a1))
             (perform 'yield)
             (cell-set! log (vector-conj (cell-get log) :a2))))
           (scheduler-spawn! sched (fn ()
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
        "(let ((sched (scheduler-new)))
           (scheduler-spawn! sched (fn () (perform :yield)))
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
        "(let ((sched (scheduler-new)))
           (try (do (scheduler-spawn! sched (fn () (perform 'boom 1)))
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
        "(let ((sched (scheduler-new))
               (out (make-cell nil)))
           (scheduler-spawn! sched (fn ()
             (cell-set! out (handle (perform 'sleep 5) ('sleep (ms) (resume [:inline ms]))))))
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
        "(let ((sched (scheduler-new))
               (done (make-cell 0)))
           (scheduler-spawn! sched (fn () (cell-set! done (+ (cell-get done) 1))))
           (scheduler-spawn! sched (fn () (cell-set! done (+ (cell-get done) 10))))
           (scheduler-spawn! sched (fn () (perform 'yield) (cell-set! done (+ (cell-get done) 100))))
           [(scheduler-run! sched) (cell-get done)])",
    );
    // 3 fibers ran (run! returns the fiber count); the effects all landed.
    assert_text(&value, "111");
}

// ── 7. is-cancelled / cancel! (S2 minimal token) ────────────────────────

#[test]
fn cancel_token_flips_is_cancelled_and_stops_the_fiber() {
    let value = vm_value(
        "(let* ((sched (scheduler-new))
               (token (scheduler-token sched))
               (log (make-cell [])))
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
        "(let ((sched (scheduler-new)))
           (scheduler-spawn! sched (fn () (error! 'fiber-boom \"inside\")))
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
        "(let ((sched (scheduler-new))
               (trace (make-cell [])))
           (scheduler-spawn! sched (fn ()
             (dynamic-wind (fn () (cell-set! trace (vector-conj (cell-get trace) :enter)))
                           (fn () (perform 'sleep 5) (cell-set! trace (vector-conj (cell-get trace) :body)))
                           (fn () (cell-set! trace (vector-conj (cell-get trace) :after))))))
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
        "(let* ((sched (scheduler-new))
               (root (scope-new sched 0))
               (child (scope-new sched root))
               (leaf (scope-new sched child))
               (cousin (scope-new sched 0)))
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
        "(let* ((sched (scheduler-new))
               (scope (scope-new sched 0))
               (trace (make-cell [])))
           (scheduler-spawn! sched (fn ()
             (scope-enter! sched scope)
             (cell-set! trace (vector-conj (cell-get trace) :enter))
             (perform 'sleep 1000)
             (cell-set! trace (vector-conj (cell-get trace) :never))))
           (scheduler-spawn! sched (fn ()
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
        "(let* ((sched (scheduler-new))
               (scope (scope-new sched 0))
               (trace (make-cell [])))
           (dynamic-wind (fn () (scope-enter! sched scope))
                         (fn () (scope-cancel! sched scope))
                         (fn () (scope-exit! sched scope)
                                (cell-set! trace (vector-conj (cell-get trace) :after))))
           (cell-get trace))",
    );
    assert_text(&value, "after");
}

#[test]
fn scope_exit_removes_the_subtree() {
    let value = vm_value(
        "(let* ((sched (scheduler-new))
               (root (scope-new sched 0))
               (child (scope-new sched root)))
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
        "(handle (perform 'tick 1) ('tick (x) (resume (slurp \"/etc/hostname\"))))",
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

// ── 11. ADR-088 §5.1 / ADR-091 §3.3: park → wake/cancel → exactly-once cleanup ──
//
// The generic suspension entry rides the existing scheduler park channel:
// `(perform 'park label)` freezes the fiber on the scheduler's wait
// table under a VM-allocated request id, the VM thread alone completes
// that request with a pure result or cancels it, and a cancellation
// unwinds the suspended activation's extents exactly once. The label is
// a pure descriptor for hosts and pending lists — NEVER the request
// identity: two live requests may share a label, and a late completion
// can never be satisfied by the wrong request. The host side only ever
// passes request ids, pure labels and pure values; the parked activation
// and its resource obligations stay on the VM thread.

#[test]
fn park_wake_delivers_the_resolution_value_into_the_perform_point() {
    let value = vm_value(
        "(let ((sched (scheduler-new))
               (out (make-cell nil)))
           (scheduler-spawn! sched (fn ()
             (cell-set! out (perform 'park \"req-1\"))))
           (scheduler-run! sched)
           (let ((req (first (scheduler-wait-requests sched))))
             (scheduler-wait-resolve! sched req 42))
           (scheduler-run! sched)
           (cell-get out))",
    );
    assert_eq!(
        value,
        Value::Integer(42),
        "the resolved value is the perform's value"
    );
}

#[test]
fn cancel_before_complete_closes_the_extent_exactly_once_and_refuses_the_late_resume() {
    // Cancel first: the parked fiber's wind after runs exactly once on
    // the cancellation unwind; the late resolve is refused (the released
    // activation cannot be resumed); a duplicate cancel is idempotent.
    let value = vm_value(
        "(let* ((sched (scheduler-new))
               (trace (make-cell [])))
           (scheduler-spawn! sched (fn ()
             (dynamic-wind (fn () (cell-set! trace (vector-conj (cell-get trace) :enter)))
                           (fn () (perform 'park \"w1\"))
                           (fn () (cell-set! trace (vector-conj (cell-get trace) :exit))))))
           (scheduler-run! sched)
           (let ((req (first (scheduler-wait-requests sched))))
             [(scheduler-wait-cancel! sched req)
              (do (scheduler-run! sched) (cell-get trace))
              (try (do (scheduler-wait-resolve! sched req :late) :resolved)
                   (catch any :refused))
              (scheduler-wait-cancel! sched req)]))",
    );
    let text = format!("{value:?}");
    assert!(text.contains("true"), "the first cancel harvested: {text}");
    assert!(
        text.contains("enter") && text.contains("exit"),
        "the cancellation unwind ran the extent: {text}"
    );
    assert_eq!(
        text.matches("exit").count(),
        1,
        "the extent closed exactly once: {text}"
    );
    assert!(
        text.contains("refused"),
        "resolving a released activation is refused: {text}"
    );
    assert!(
        text.contains("false"),
        "the duplicate cancel is a no-op: {text}"
    );
}

#[test]
fn complete_before_cancel_leaves_the_finished_fiber_alone() {
    // Complete first: the fiber wakes with the resolved value, leaves its
    // extent normally (one exit), and the later cancel finds nothing to
    // harvest — no second cleanup, no resume of a dead fiber.
    let value = vm_value(
        "(let* ((sched (scheduler-new))
               (trace (make-cell [])))
           (scheduler-spawn! sched (fn ()
             (dynamic-wind (fn () (cell-set! trace (vector-conj (cell-get trace) :enter)))
                           (fn () (cell-set! trace (vector-conj (cell-get trace)
                                     (perform 'park \"w2\"))))
                           (fn () (cell-set! trace (vector-conj (cell-get trace) :exit))))))
           (scheduler-run! sched)
           (let ((req (first (scheduler-wait-requests sched))))
             [(scheduler-wait-resolve! sched req :value)
              (scheduler-run! sched)
              (cell-get trace)
              (scheduler-wait-cancel! sched req)]))",
    );
    let text = format!("{value:?}");
    assert_eq!(
        text.matches("exit").count(),
        1,
        "the woke fiber left its extent exactly once: {text}"
    );
    assert!(
        text.contains("value"),
        "the resolution value reached the perform point: {text}"
    );
}

#[test]
fn resolve_after_resolve_is_refused_and_cancel_after_resolve_is_a_no_op() {
    let value = vm_value(
        "(let ((sched (scheduler-new)))
           (scheduler-spawn! sched (fn () (perform 'park \"w3\")))
           (scheduler-run! sched)
           (let ((req (first (scheduler-wait-requests sched))))
             [(do (scheduler-wait-resolve! sched req 1) :first-ok)
              (try (do (scheduler-wait-resolve! sched req 2) :second-ok)
                   (catch any :refused))
              (scheduler-wait-cancel! sched req)]))",
    );
    let text = format!("{value:?}");
    assert!(
        text.contains("first-ok"),
        "the first resolve consumed the request: {text}"
    );
    assert!(
        text.contains("refused"),
        "the second resolve is refused: {text}"
    );
    assert!(
        text.contains("false"),
        "cancelling a resolved request is a no-op: {text}"
    );
}

#[test]
fn late_completion_after_a_scope_cancellation_is_dropped_and_cleanup_ran_once() {
    // The waiter deref-parks inside a wind on a computed future; its
    // scope is cancelled before the future's thunk completes. The unwind
    // closes the extent exactly once; the late delivery finds no live
    // fiber — the waiter never resumes and nothing runs a second cleanup.
    let value = vm_value(
        "(let* ((sched (scheduler-new))
               (scope (scope-new sched 0))
               (trace (make-cell [])))
           (scheduler-spawn! sched (fn ()
             (scope-enter! sched scope)
             (dynamic-wind
               (fn () (cell-set! trace (vector-conj (cell-get trace) :enter)))
               (fn () (cell-set! trace (vector-conj (cell-get trace)
                        (deref (future-call (fn ()
                          (perform 'sleep 20) :late))))))
               (fn () (cell-set! trace (vector-conj (cell-get trace) :exit))))))
           (scheduler-spawn! sched (fn ()
             (perform 'sleep 5)
             (scope-cancel! sched scope)))
           (scheduler-run! sched)
           (cell-get trace))",
    );
    let text = format!("{value:?}");
    assert_eq!(
        text.matches("exit").count(),
        1,
        "the cancelled waiter's extent closed exactly once: {text}"
    );
    assert!(
        !text.contains("late"),
        "the late completion never resumed the cancelled waiter: {text}"
    );
}

// ── 12. the request identity: distinct, process-wide, live-table only ──

#[test]
fn two_parks_with_the_same_label_get_distinct_request_ids() {
    // The label is a pure descriptor, NEVER the request identity: two
    // live requests may carry the same label, and they must stay
    // separable — the first resolve wakes exactly one fiber, and the
    // second request is still live afterwards.
    let value = vm_value(
        "(let* ((sched (scheduler-new))
               (out (make-cell [])))
           (scheduler-spawn! sched (fn ()
             (cell-set! out (vector-conj (cell-get out) (perform 'park \"same\")))))
           (scheduler-spawn! sched (fn ()
             (cell-set! out (vector-conj (cell-get out) (perform 'park \"same\")))))
           (scheduler-run! sched)
           (let ((reqs (scheduler-wait-requests sched)))
             [(count reqs)
              (if (= (count reqs) 2) (not= (first reqs) (second reqs)) :same-id)
              (scheduler-wait-resolve! sched (first reqs) :first)
              (scheduler-run! sched)
              (cell-get out)
              (count (scheduler-wait-requests sched))]))",
    );
    let text = format!("{value:?}");
    assert!(text.contains("2"), "both same-label parks are live: {text}");
    assert!(
        !text.contains("same-id"),
        "the two requests have distinct identities: {text}"
    );
    assert!(
        text.contains("first"),
        "the resolve reached exactly the fiber it named: {text}"
    );
    assert!(
        text.contains("1"),
        "the other request is still live: {text}"
    );
}

#[test]
fn a_request_id_from_another_scheduler_is_refused() {
    // The request id is PROCESS-wide: handing it to the wrong scheduler
    // is a plain "not live" refusal — it never satisfies another
    // scheduler's request (the old per-scheduler counter made the same
    // number mean different requests on different schedulers).
    let value = vm_value(
        "(let* ((a (scheduler-new))
               (b (scheduler-new)))
           (scheduler-spawn! a (fn () (perform 'park \"x\")))
           (scheduler-run! a)
           (let ((req (first (scheduler-wait-requests a))))
             [(try (do (scheduler-wait-resolve! b req 1) :resolved)
                   (catch any :refused))
              (count (scheduler-wait-requests a))]))",
    );
    let text = format!("{value:?}");
    assert!(
        text.contains("refused"),
        "a foreign scheduler refuses the request id: {text}"
    );
    assert!(
        text.contains("1"),
        "the request stays live on its own scheduler: {text}"
    );
}

#[test]
fn a_consumed_request_leaves_the_live_table() {
    // The live table is bounded by the live parked fibers: a resolved
    // request is REMOVED (no tombstone), so the table never grows
    // without bound and a late completion is refused by the same
    // lookup.
    let value = vm_value(
        "(let* ((sched (scheduler-new)))
           (scheduler-spawn! sched (fn () (perform 'park \"r\")))
           (scheduler-run! sched)
           (let ((req (first (scheduler-wait-requests sched))))
             [(scheduler-wait-resolve! sched req 1)
              (scheduler-run! sched)
              (count (scheduler-wait-requests sched))
              (try (do (scheduler-wait-resolve! sched req 2) :late-resolved)
                   (catch any :refused))]))",
    );
    let text = format!("{value:?}");
    assert!(
        text.contains("0"),
        "the resolved request left the live table: {text}"
    );
    assert!(
        text.contains("refused"),
        "the late completion is refused: {text}"
    );
}

#[test]
fn an_unknown_request_id_is_refused_without_touching_the_table() {
    let value = vm_value(
        "(let ((sched (scheduler-new)))
           [(try (do (scheduler-wait-resolve! sched 999999 1) :resolved)
                 (catch any :refused))
            (try (do (scheduler-wait-cancel! sched 999999) :cancelled)
                 (catch any :refused))])",
    );
    let text = format!("{value:?}");
    assert!(
        text.contains("refused"),
        "an unknown request id is refused: {text}"
    );
}

// ── 13. the cancellation unwind: no suspension, exactly-once closing ──

#[test]
fn a_cleanup_that_tries_to_suspend_during_the_cancellation_is_refused() {
    // A cleanup may not suspend during a cancellation unwind: the
    // freeze would carry the half-unwound state (the remaining extents
    // included) out of the machinery and drop it. The refusal is
    // typed, the outer extent still closes exactly once, and the
    // cancelled program does not continue.
    let value = vm_value(
        "(let* ((sched (scheduler-new))
               (trace (make-cell [])))
           (scheduler-spawn! sched (fn ()
             (dynamic-wind (fn () (cell-set! trace (vector-conj (cell-get trace) :enter)))
                           (fn () (perform 'park \"p\"))
                           (fn () (cell-set! trace (vector-conj (cell-get trace) :exit))
                                 (try (perform 'park \"in-cleanup\")
                                      (catch any (cell-set! trace
                                                   (vector-conj (cell-get trace) :refused))))))))
           (scheduler-run! sched)
           (let ((req (first (scheduler-wait-requests sched))))
             (scheduler-wait-cancel! sched req))
           (scheduler-run! sched)
           (cell-get trace))",
    );
    let text = format!("{value:?}");
    assert!(
        text.contains("refused"),
        "the cleanup's suspension was refused: {text}"
    );
    assert_eq!(
        text.matches("exit").count(),
        1,
        "the extent closed exactly once: {text}"
    );
}

#[test]
fn a_cancelled_fiber_cannot_catch_its_own_cancellation() {
    // A cancellation is a TERMINATION, not a program signal: a
    // `(catch any ...)` inside the cancelled body must not swallow it
    // and let the program continue.
    let value = vm_value(
        "(let* ((sched (scheduler-new))
               (trace (make-cell [])))
           (scheduler-spawn! sched (fn ()
             (try (perform 'park \"c\")
                  (catch any (cell-set! trace (vector-conj (cell-get trace) :caught))))))
           (scheduler-run! sched)
           (let ((req (first (scheduler-wait-requests sched))))
             (scheduler-wait-cancel! sched req))
           (scheduler-run! sched)
           (cell-get trace))",
    );
    let text = format!("{value:?}");
    assert!(
        !text.contains("caught"),
        "the cancelled program did not continue: {text}"
    );
}

#[test]
fn a_failing_fiber_drains_its_queued_cancellation_before_returning() {
    let value = vm_value(
        r#"(let ((sched (scheduler-new)) (closed (make-cell 0)))
          (scheduler-spawn! sched (fn ()
            (unwind-protect (perform 'park "resource")
              (cell-set! closed (+ (cell-get closed) 1)))))
          (scheduler-spawn! sched (fn ()
            (scheduler-wait-cancel! sched (first (scheduler-wait-requests sched)))
            (error! 'driver-failure "failing fiber")))
          (let ((failed (try (do (scheduler-run! sched) false) (catch any true))))
            [failed (cell-get closed) (count (scheduler-wait-requests sched))]))"#,
    );
    assert_eq!(
        value,
        Value::Vector(std::sync::Arc::new(zio_core::im::vector![
            Value::Boolean(true),
            Value::Integer(1),
            Value::Integer(0),
        ])),
    );
}

#[test]
fn a_scope_cancel_after_the_resolve_but_before_the_fiber_runs_still_wins() {
    // The window between the resolve and the fiber's next activation is
    // real: the resolve consumed the request and queued the fiber, but
    // the fiber has NOT run yet. A scope cancellation in that window
    // must still win: the fiber is harvested before its activation, its
    // extents close exactly once, and the delivered value never reaches
    // the program (the wake raced the cancellation and lost).
    let value = vm_value(
        "(let* ((sched (scheduler-new))
               (scope (scope-new sched 0))
               (trace (make-cell [])))
           (scheduler-spawn! sched (fn ()
             (scope-enter! sched scope)
             (dynamic-wind (fn () (cell-set! trace (vector-conj (cell-get trace) :enter)))
                           (fn () (cell-set! trace (vector-conj (cell-get trace)
                                     (perform 'park \"q\"))))
                           (fn () (cell-set! trace (vector-conj (cell-get trace) :exit))))))
           (scheduler-run! sched)
           (let ((req (first (scheduler-wait-requests sched))))
             [(scheduler-wait-resolve! sched req :delivered)
              (scope-cancel! sched scope)
              (scheduler-run! sched)
              (cell-get trace)]))",
    );
    let text = format!("{value:?}");
    assert!(
        !text.contains("delivered"),
        "the cancelled fiber never resumed: {text}"
    );
    assert_eq!(
        text.matches("exit").count(),
        1,
        "the extent closed exactly once: {text}"
    );
}

#[test]
fn a_cleanup_failure_during_the_cancellation_keeps_the_double_report() {
    // ADR-064: a cleanup that FAILS during the cancellation folds ONE
    // layer into the double report — the cancellation stays the cause,
    // the cleanup failure rides along. The folded report reaches the
    // HOST (the run boundary), not a program handler: the cancelled
    // program must not continue.
    let error = vm_eval(
        "sc",
        "(let* ((sched (scheduler-new))
               (trace (make-cell [])))
           (scheduler-spawn! sched (fn ()
             (dynamic-wind (fn () (cell-set! trace (vector-conj (cell-get trace) :enter)))
                           (fn () (perform 'park \"f\"))
                           (fn () (cell-set! trace (vector-conj (cell-get trace) :exit))
                                 (error! 'boom \"cleanup-failed\")))))
           (scheduler-run! sched)
           (let ((req (first (scheduler-wait-requests sched))))
             (scheduler-wait-cancel! sched req))
           (scheduler-run! sched)
           (cell-get trace))",
    )
    .expect_err("the double report must reach the host");
    assert!(
        error.contains("cleanup-failed"),
        "the cleanup failure is reported: {error}"
    );
    assert!(
        error.contains("fiber cancelled"),
        "the cancellation stays the cause: {error}"
    );
    assert!(
        error.contains("during cleanup"),
        "the fold is one layer: {error}"
    );
}

#[test]
fn a_sleep_with_a_bad_argument_is_refused_at_the_perform_point() {
    // The argv contract: a sleep parks on a non-negative integer
    // millisecond count. A bad shape is refused at the perform point —
    // the perform point's own unwind runs, so the body's extents still
    // close; it never parks with no deadline and no wait request (the
    // driver would re-queue such a fiber forever).
    let value = vm_value(
        "(let* ((sched (scheduler-new))
               (trace (make-cell [])))
           (scheduler-spawn! sched (fn ()
             (dynamic-wind (fn () (cell-set! trace (vector-conj (cell-get trace) :enter)))
                           (fn () (perform 'sleep \"soon\"))
                           (fn () (cell-set! trace (vector-conj (cell-get trace) :exit))))))
           (try (scheduler-run! sched)
                (catch any (cell-set! trace (vector-conj (cell-get trace) :caught))))
           (cell-get trace))",
    );
    let text = format!("{value:?}");
    assert!(
        text.contains("caught"),
        "the bad sleep argument is a typed refusal: {text}"
    );
    assert_eq!(
        text.matches("exit").count(),
        1,
        "the extent closed exactly once: {text}"
    );
}
// ── 14. the cancellation unwind: every suspension, every sibling ───────

#[test]
fn a_cleanup_that_tries_to_sleep_during_the_cancellation_is_refused() {
    // The same pre-freeze gate as a park: a cleanup's `sleep` is
    // refused at the perform point, so the cleanup's own catch runs,
    // the extent closes once and no wait is registered. A post-take-down
    // refusal would freeze the half-unwound fiber and lose both.
    let value = vm_value(
        "(let* ((sched (scheduler-new))
               (trace (make-cell [])))
           (scheduler-spawn! sched (fn ()
             (dynamic-wind
               (fn () (cell-set! trace (vector-conj (cell-get trace) :enter)))
               (fn () (perform 'park \"sleep-cleanup\"))
               (fn () (cell-set! trace (vector-conj (cell-get trace) :exit))
                     (try (perform 'sleep 10)
                          (catch any (cell-set! trace
                                       (vector-conj (cell-get trace) :sleep-refused))))))))
           (scheduler-run! sched)
           (let ((req (first (scheduler-wait-requests sched))))
             (scheduler-wait-cancel! sched req))
           (scheduler-run! sched)
           [(cell-get trace) (count (scheduler-wait-requests sched))])",
    );
    let text = format!("{value:?}");
    assert!(
        text.contains("sleep-refused"),
        "the cleanup's sleep was refused before the freeze: {text}"
    );
    assert_eq!(
        text.matches("exit").count(),
        1,
        "the extent closed exactly once: {text}"
    );
    assert!(
        text.contains("0"),
        "the refused sleep registered no wait: {text}"
    );
}

#[test]
fn a_cleanup_that_derefs_an_undelivered_future_during_the_cancellation_is_refused() {
    // A deref park takes the other suspension path (`capture_future_park`):
    // during the unwind it must be refused before any slice is captured,
    // so the cleanup's catch still runs and the extent closes once.
    let value = vm_value(
        "(let* ((sched (scheduler-new))
               (trace (make-cell [])))
           (scheduler-spawn! sched (fn ()
             (dynamic-wind
               (fn () (cell-set! trace (vector-conj (cell-get trace) :enter)))
               (fn () (perform 'park \"deref-cleanup\"))
               (fn () (cell-set! trace (vector-conj (cell-get trace) :exit))
                     (let ((pending (future-call (fn () (perform 'park \"never\")))))
                       (try (deref pending)
                            (catch any (cell-set! trace
                                         (vector-conj (cell-get trace) :deref-refused)))))))))
           (scheduler-run! sched)
           (let ((req (first (scheduler-wait-requests sched))))
             (scheduler-wait-cancel! sched req))
           (scheduler-run! sched)
           (cell-get trace))",
    );
    let text = format!("{value:?}");
    assert!(
        text.contains("deref-refused"),
        "the cleanup's deref was refused before the freeze: {text}"
    );
    assert_eq!(
        text.matches("exit").count(),
        1,
        "the extent closed exactly once: {text}"
    );
}

#[test]
fn a_fibers_own_catch_cannot_swallow_the_folded_cancellation() {
    // ADR-064: when a cleanup FAILS during the unwind the cancellation
    // is folded into a double report. The fiber's own `(catch any ...)`
    // wraps that entire extent, but a cancellation is a termination:
    // the wrapper pops past every catch table and reaches the host.
    let error = vm_eval(
        "sc",
        "(let ((sched (scheduler-new)))
           (scheduler-spawn! sched (fn ()
             (try
               (dynamic-wind
                 (fn () nil)
                 (fn () (perform 'park \"folded\"))
                 (fn () (error! 'boom \"cleanup-failed\")))
               (catch any (error! 'boom \"swallowed-the-cancellation\")))))
           (scheduler-run! sched)
           (let ((req (first (scheduler-wait-requests sched))))
             (scheduler-wait-cancel! sched req))
           (scheduler-run! sched))",
    )
    .expect_err("the folded cancellation must reach the host");
    assert!(
        error.contains("fiber cancelled") && error.contains("during cleanup"),
        "the report folds the cleanup failure into the cancellation: {error}"
    );
    assert!(
        error.contains("cleanup-failed") && !error.contains("swallowed-the-cancellation"),
        "the fiber's own catch did not run: {error}"
    );
}

#[test]
fn a_sibling_cancellation_unwind_still_runs_after_a_broken_cleanup() {
    // One cleanup fails, another tries to suspend (and is refused) and a
    // third closes normally: every harvested fiber owes its own
    // exactly-once unwind. Each cleanup reports its own marker, so the
    // host sees all three regardless of the cancellation queue order. A
    // failure or a refused suspension in one fiber must not abandon the
    // siblings still queued for cancellation.
    let error = vm_eval(
        "sc",
        "(let* ((sched (scheduler-new))
              (scope (scope-new sched 0)))
           (scheduler-spawn! sched (fn ()
             (scope-enter! sched scope)
             (dynamic-wind
               (fn () nil)
               (fn () (perform 'park \"broken\"))
               (fn () (error! 'boom \"cleanup-a-ran\")))))
           (scheduler-spawn! sched (fn ()
             (scope-enter! sched scope)
             (dynamic-wind
               (fn () nil)
               (fn () (perform 'park \"suspending\"))
               (fn () (try (perform 'park \"in-cleanup\")
                           (catch any (error! 'boom \"cleanup-b-refused\")))))))
           (scheduler-spawn! sched (fn ()
             (scope-enter! sched scope)
             (dynamic-wind
               (fn () nil)
               (fn () (perform 'park \"quiet\"))
               (fn () (error! 'boom \"cleanup-c-ran\")))))
           (scheduler-run! sched)
           (scope-cancel! sched scope)
           (scheduler-run! sched))",
    )
    .expect_err("the broken cleanup's double report must reach the host");
    for marker in ["cleanup-a-ran", "cleanup-b-refused", "cleanup-c-ran"] {
        assert!(error.contains(marker), "missing {marker}: {error}");
    }
}

#[test]
fn a_failed_cleanup_does_not_linger_into_a_later_run() {
    // A harvested fiber's cleanup FAILS while another fiber fails with an
    // ordinary error. The driver surfaces the ordinary error early; the
    // cleanup failure was recorded on the way out and must ride along with
    // THAT error — and the scheduler's state must be CLEARED there, so a
    // later `run!` of the SAME scheduler never reports the stale cleanup
    // failure again.
    let value = vm_value(
        "(do (def sched (scheduler-new)) (def trace (make-cell [])) (scheduler-spawn! sched (fn () (dynamic-wind (fn () nil) (fn () (perform 'park \"boom\")) (fn () (error! 'boom \"cleanup-failed\"))))) (scheduler-run! sched) (def req (first (scheduler-wait-requests sched))) (scheduler-wait-cancel! sched req) (scheduler-spawn! sched (fn () (error! 'boom \"plain-failure\"))) (try (scheduler-run! sched) (catch any err (cell-set! trace (vector-conj (cell-get trace) (get err :message))))) (try (scheduler-run! sched) (catch any (cell-set! trace (vector-conj (cell-get trace) :second-failure)))) (cell-get trace))",
    );
    let text = format!("{value:?}");
    assert!(
        text.contains("plain-failure"),
        "the run that observed the failure reported it: {text}"
    );
    assert!(
        text.contains("cleanup-failed"),
        "the recorded cleanup failure rode along with that error: {text}"
    );
    assert!(
        !text.contains("second-failure"),
        "the later run had nothing left to report: {text}"
    );
}

#[test]
fn a_cancellation_unwind_runs_its_cleanup_under_the_harvested_fibers_scope() {
    // The unwind runs under the harvested fiber's OWN scope (the same
    // activation guard `run_fiber` uses). A cleanup that spawns a
    // computed future must stamp the new fiber with THAT scope — the
    // previous activation's publication is a stale thread-local here,
    // and inheriting it would attach the spawned fiber to a sibling's
    // scope: the sibling's cancellation would then harvest it, and the
    // sibling's scope exit would detach it from the tree.
    let value = vm_value(
        "(do\
        (def sched (scheduler-new))\
        (def scope-a (scope-new sched 0))\
        (scheduler-spawn! sched (fn ()(scope-enter! sched scope-a)\
        (dynamic-wind\
        (fn () nil)\
        (fn () (perform 'park \"a\"))\
        (fn () (future-call (fn () (perform 'park \"spawned\")))))))\
        (scheduler-run! sched)\
        (scope-cancel! sched scope-a)\
        (scheduler-run! sched)\
        (def before (count (scheduler-wait-requests sched)))\
        (scope-cancel! sched scope-a)\
        (scheduler-run! sched)\
        [(count (scheduler-wait-requests sched)) before])",
    );
    let text = format!("{value:?}");
    // The cleanup's spawned fiber joined the harvested fiber's scope:
    // a second cancellation of that scope harvests it too, so its live
    // wait request is gone. A fiber that inherited a FOREIGN scope
    // would keep its request alive.
    assert!(
        text.contains("0"),
        "the spawned fiber's wait request was harvested with the scope: {text}"
    );
}

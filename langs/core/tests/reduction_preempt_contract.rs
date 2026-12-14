//! ADR-092 L0 contract: the soft reduction slice — the dual-ledger
//! reduction preemption on the scheduler path.
//!
//! Each test pins one observable:
//! 1. a pure computation loop yields the CPU to a ready fiber: the loop
//!    cannot starve the ready queue (round-robin fairness);
//! 2. the soft yield is NEVER a catchable error — a `try`/`catch` around
//!    a preempted loop never sees it;
//! 3. cancellation after a preemption closes the fiber's extents exactly
//!    once — not lost, not discharged early by the yield;
//! 4. an ordinary synchronous script entry is never preempted;
//! 5. the hard budget wins over the yield (refuse priority), and a soft
//!    yield neither double-spends nor loses the hard fuel meter
//!    (the named block-boundary edge);
//! 6. a user park label spelling the internal op name is still a true
//!    park: the TYPED flag, not the op string, separates the yield;
//! 7. the freeze boundary charges identically at EVERY block phase — the
//!    fire never claims the interrupted dispatch's tick (pads picked
//!    from a 16-phase sweep that showed phase-dependent double-spends);
//! 8. the pause capture's flush meters the EXECUTED tail — a paused and
//!    resumed run totals exactly what the uninterrupted run totals (same
//!    accounting root as 7; pinned at the engine level where the resume's
//!    source re-read cannot bury the unit surplus:
//!    `vm::tests::pause_capture_flushes_the_executed_tail_only`).

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::bytecode;
use zio_core::value::Value;
use zio_core::{CapabilitySet, RunResult, Session, SessionDefaults};

fn vm_eval(defaults: SessionDefaults, src: &str) -> RunResult {
    Session::new(CapabilitySet::empty(), defaults).eval("preempt", src)
}

fn vm_value(src: &str) -> Value {
    let r = vm_eval(SessionDefaults::default(), src);
    assert!(r.error.is_none(), "vm run failed: {:?}", r.error);
    r.value.expect("vm eval must produce a value")
}

const PRELUDE: &str = r#"(def trace [])
   (defun note (x) (set! trace (conj trace x)) nil)"#;

/// The trace vector a test program builds with `(note :keyword)`.
fn trace(out: &Value) -> Vec<String> {
    match out {
        Value::Vector(v) => (**v)
            .iter()
            .map(|item| match item {
                Value::Keyword(k) => format!(":{k}"),
                other => panic!("expected keyword in trace, got {other:?}"),
            })
            .collect(),
        other => panic!("expected trace vector, got {other:?}"),
    }
}

/// The reduction points ADR-092 names: a call-heavy `loop` whose back
/// edge is the compiler's only backward jump. Long enough to cross many
/// slices (the default slice is ~4000 reductions).
const LOOP_BODY: &str = "(loop ((i 0) (acc 0)) (if (< i 20000) (recur (+ i 1) (+ acc i)) acc))";

// ── 1. a pure computation loop lets a ready fiber actually run ──────────

#[test]
fn pure_computation_loop_yields_the_cpu_to_a_ready_fiber() {
    let out = vm_value(&format!(
        r#"(do {PRELUDE}
             (def sched (scheduler-new))
             (scheduler-spawn! sched (fn () {LOOP_BODY} (note :a-done)))
             (scheduler-spawn! sched (fn () (note :b-ran)))
             (scheduler-run! sched)
             trace)"#
    ));
    let events = trace(&out);
    assert_eq!(
        events,
        vec![":b-ran", ":a-done"],
        "the pure loop must yield the CPU before it completes: B runs at A's \
         first slice expiry, then A finishes — got {events:?}"
    );
}

#[test]
fn due_timer_gets_a_turn_while_a_computation_fiber_is_still_runnable() {
    let out = vm_value(&format!(
        r#"(do {PRELUDE}
             (def sched (scheduler-new))
             (scheduler-spawn! sched (fn () (perform 'sleep 0) (note :timer-woke)))
             (scheduler-spawn! sched (fn () {LOOP_BODY} (note :compute-done)))
             (scheduler-run! sched)
             trace)"#
    ));
    assert_eq!(trace(&out), [":timer-woke", ":compute-done"]);
}

// ── 2. the soft yield is not a catchable error ──────────────────────────

#[test]
fn the_soft_yield_is_never_a_catchable_error() {
    let out = vm_value(
        r#"(do (def trace [])
             (defun note (x) (set! trace (conj trace x)) nil)
             (def result nil)
             (def sched (scheduler-new))
             (scheduler-spawn! sched (fn ()
               (set! result
                 (try (loop ((i 0)) (if (< i 20000) (recur (+ i 1)) :loop-done))
                      (catch any e (note :caught) :caught)))
               (note :fiber-done)))
             (scheduler-run! sched)
             [result trace])"#,
    );
    match &out {
        Value::Vector(v) => {
            let events = trace(&v[1]);
            assert_eq!(
                events,
                vec![":fiber-done"],
                "the catch must never observe the soft yield: {events:?}"
            );
            // The loop ran to completion through every preemption: its
            // value is the loop's, not the catch arm's.
            assert_eq!(v[0], Value::Keyword("loop-done".into()));
        }
        other => panic!("expected [result trace], got {other:?}"),
    }
}

// ── 3. cancellation after a preemption: extents close exactly once ──────

#[test]
fn cancellation_after_a_preemption_closes_the_extent_exactly_once() {
    let out = vm_value(&format!(
        r#"(do {PRELUDE}
             (def sched (scheduler-new))
             (def scope (scope-new sched 0))
             (scheduler-spawn! sched (fn ()
               (scope-enter! sched scope)
               (%with-extent {{:cleanup :once :reentry :allow
                               :after (fn () (note :exit))}}
                 (loop ((i 0)) (if (< i 200000) (recur (+ i 1)) nil)))))
             (scheduler-spawn! sched (fn ()
               (note :cancel)
               (scope-cancel! sched scope)))
             (scheduler-run! sched)
             trace)"#
    ));
    let events = trace(&out);
    assert_eq!(
        events,
        vec![":cancel", ":exit"],
        "the preempted fiber's extent must close exactly once at the \
         cancellation unwind — not at the yield (early discharge), not \
         never (lost): {events:?}"
    );
}

// ── 4. ordinary synchronous script entry is never preempted ─────────────

#[test]
fn ordinary_synchronous_script_entry_is_never_preempted() {
    // The driver's own pure loop runs outside every fiber activation: a
    // stray reduction yield there would freeze the driver mid-run. The
    // exact sum proves the loop was never interrupted.
    let out = vm_value(&format!(
        r#"(do {PRELUDE}
             (def sched (scheduler-new))
             (scheduler-spawn! sched (fn () (note :fiber)))
             (def sum {LOOP_BODY})
             (note :driver-done)
             (scheduler-run! sched)
             [sum trace])"#
    ));
    match &out {
        Value::Vector(v) => {
            assert_eq!(v[0], Value::Integer(199_990_000), "driver loop intact");
            let events = trace(&v[1]);
            assert_eq!(
                events,
                vec![":driver-done", ":fiber"],
                "the driver ran first, uninterrupted: {events:?}"
            );
        }
        other => panic!("expected [sum trace], got {other:?}"),
    }
}

// ── 5. the dual ledger: hard budget wins, metering stays exact ──────────

/// Slack on the loop's OWN fuel cost between the plain and the preempted
/// execution of the identical loop code. The ~20 slice expiries may
/// shift block boundaries by a block or two; a systematic per-yield
/// double-spend or tail loss at the freeze boundary would blow this.
const METER_SLACK: u64 = 300;

/// Fuel cost of running `body` as the whole program.
fn fuel_of(body: &str) -> u64 {
    let r = vm_eval(SessionDefaults::default(), body);
    assert!(r.error.is_none(), "{body}: {:?}", r.error);
    r.fuel_spent
}

#[test]
fn a_soft_yield_neither_double_spends_nor_loses_the_hard_fuel() {
    // Isolate the loop's own metering: each run's total includes the
    // (deterministic) compilation and wrapper cost, so the LOOP's cost
    // is the delta against the same wrapper without the loop. The plain
    // and the fibered executions run identical loop code — a soft yield
    // freezes the activation before the interrupted dispatch and flushes
    // the completed tail minus its own tick, so every instruction is
    // charged exactly once either way (the dual-ledger edge at the
    // block boundary: fuel_block ∈ 1..=FUEL_BLOCK, saturating_sub(1)).
    let plain_loop = fuel_of(LOOP_BODY);
    let plain_empty = fuel_of("nil");
    let fiber_loop = fuel_of(&format!(
        r#"(do (def acc nil)
             (def sched (scheduler-new))
             (scheduler-spawn! sched (fn () (set! acc {LOOP_BODY})))
             (scheduler-run! sched)
             acc)"#
    ));
    let fiber_empty = fuel_of(
        r#"(do (def acc nil)
             (def sched (scheduler-new))
             (scheduler-spawn! sched (fn () (set! acc nil)))
             (scheduler-run! sched)
             acc)"#,
    );
    let plain_cost = plain_loop - plain_empty;
    let fiber_cost = fiber_loop - fiber_empty;
    let drift = fiber_cost.abs_diff(plain_cost);
    assert!(
        drift <= METER_SLACK,
        "a soft yield must not double-spend nor lose the hard fuel at the \
         freeze boundary: plain loop {plain_cost} vs preempted loop \
         {fiber_cost} (drift {drift} > slack {METER_SLACK})"
    );
}

#[test]
fn over_budget_terminates_instead_of_yielding() {
    // Refuse priority: when the HARD budget is spent, the existing
    // budget contract terminates the run — the soft slice never buys an
    // exemption, and the error is the budget fact, not a yield artifact.
    let budgets = SessionDefaults {
        fuel: Some(2_000),
        ..Default::default()
    };
    let r = vm_eval(
        budgets,
        r#"(do (def sched (scheduler-new))
             (scheduler-spawn! sched (fn () (loop ((i 0)) (if (< i 1000000) (recur (+ i 1)) nil)))))
             (scheduler-run! sched))"#,
    );
    let error = r.error.expect("the hard budget must stop the loop");
    let text = format!("{error}");
    assert!(
        text.contains("step limit exhausted"),
        "over-budget must surface the hard-budget error, got: {text}"
    );
}

// ── 6. a user park label spelling the internal op name is a true park ───

#[test]
fn a_user_park_label_spelling_the_internal_op_name_is_still_a_true_park() {
    // The driver tells the soft yield from a park by ParkedEffect's
    // typed flag alone — never the op string — so a label that happens
    // to spell "reduction-yield" books an ordinary wait-table park: the
    // fiber is NOT re-queued (no turn until the host resolves), the
    // request is live with that label, and the resolve wakes it.
    let out = vm_value(
        r#"(do (def sched (scheduler-new))
             (def woken nil)
             (scheduler-spawn! sched (fn ()
               (perform 'park "reduction-yield")
               (set! woken :resolved)))
             (scheduler-run! sched)
             (def requests (scheduler-wait-requests sched))
             (def label (scheduler-wait-label sched (nth requests 0)))
             (scheduler-wait-resolve! sched (nth requests 0) 42)
             (scheduler-run! sched)
             [label woken (count requests)])"#,
    );
    match &out {
        Value::Vector(v) => {
            assert_eq!(
                v[0],
                Value::String("reduction-yield".into()),
                "the label rode the park verbatim"
            );
            assert_eq!(
                v[1],
                Value::Keyword("resolved".into()),
                "the resolve woke the parked fiber"
            );
            assert_eq!(v[2], Value::Integer(1), "exactly one live request");
        }
        other => panic!("expected [label woken count], got {other:?}"),
    }
}

// ── the yield keeps the cooperative yield's round-robin shape ───────────

#[test]
fn preempted_and_cooperative_fibers_interleave_in_spawn_order() {
    // A preempting pure loop and a cooperative yielder alternate: each
    // slice expiry sends the loop to the tail, so the yielder's steps
    // land between the loop's turns.
    let out = vm_value(&format!(
        r#"(do {PRELUDE}
             (def sched (scheduler-new))
             (scheduler-spawn! sched (fn ()
               (loop ((i 0)) (if (< i 40000) (recur (+ i 1)) (note :loop-done)))))
             (scheduler-spawn! sched (fn ()
               (note :c1)
               (perform 'yield)
               (note :c2)))
             (scheduler-run! sched)
             trace)"#
    ));
    let events = trace(&out);
    assert_eq!(
        events.first().map(String::as_str),
        Some(":c1"),
        "the cooperative fiber runs at the loop's first slice expiry: {events:?}"
    );
    assert_eq!(
        events.last().map(String::as_str),
        Some(":loop-done"),
        "the preempted loop still runs to completion: {events:?}"
    );
    assert!(events.len() >= 3, "both fibers ran: {events:?}");
}

// ── 7. the freeze boundary is phase-exact: no block-edge double-spend ───

/// One loop shape of the 16-phase sweep that exposed the boundary
/// collision (2026-12 codegen): `pad` widens the per-iteration
/// instruction count, moving the reduction point's phase against the
/// fuel block. Pad 0 never collides; pads 5 and 15 collided (the
/// pre-fix fire double-charged +10 / +29 over ten slice expiries). If
/// the compiler's instruction counts change, re-pick from a fresh
/// sweep — the equality below is the pin, the specific pads are the
/// probe.
const PHASE_TRIP: usize = 40_000;

fn phase_loop(pad: usize) -> String {
    let mut term = "acc".to_string();
    for _ in 0..pad {
        term = format!("(if (= acc -1) 0 {term})");
    }
    format!("(loop ((i 0) (acc 0)) (if (< i {PHASE_TRIP}) (recur (+ i 1) {term}) acc))")
}

/// Execute a compiled module on a FRESH context and read the exact VM
/// instruction meter: compilation ran on the compile context, so the
/// reading is the run's dispatch charges alone — no compile noise, no
/// slack needed.
fn metered_execute(module: &Value) -> u64 {
    let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("bootstrap");
    bytecode::execute_module(&ctx, module).expect("execute module");
    ctx.steps_spent()
}

#[test]
fn the_freeze_boundary_charges_the_same_at_every_block_phase() {
    let compile_ctx = bootstrap::language_context(ModuleRoots::empty()).expect("bootstrap");
    let mut drifts: Vec<(usize, i64)> = Vec::new();
    for pad in [0, 5, 15] {
        let loop_body = phase_loop(pad);
        let plain = bytecode::compile_source(&compile_ctx, "phase-plain.zio", &loop_body)
            .expect("compile plain loop");
        let fibered = bytecode::compile_source(
            &compile_ctx,
            "phase-fibered.zio",
            &format!(
                r#"(do (def acc nil)
                     (def sched (scheduler-new))
                     (scheduler-spawn! sched (fn () (set! acc {loop_body})))
                     (scheduler-run! sched)
                     acc)"#
            ),
        )
        .expect("compile fibered loop");
        // Under exact metering the loop's own charges are IDENTICAL in
        // the plain and the preempted run (every instruction charged
        // exactly once), so the drift is the pad-independent wrapper
        // cost: the block phase must not move it by even one unit.
        let drift = metered_execute(&fibered) as i64 - metered_execute(&plain) as i64;
        drifts.push((pad, drift));
    }
    let baseline = drifts[0].1;
    for (pad, drift) in &drifts {
        assert_eq!(
            drift, &baseline,
            "pad {pad} drifts {drift} vs pad-0 {baseline}: a freeze landing \
             on that block phase double-spends (or drops) the interrupted \
             dispatch's tick"
        );
    }
}

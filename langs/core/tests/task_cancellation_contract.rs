//! Task-and-host contract (语言设计「任务与宿主」章): child tasks cancelled
//! during computation, suspension, and host calls — propagation and
//! finalization checked, with the missing-permission and non-preemptible
//! boundaries pinned.
//!
//! The scheduler is cooperative and single-threaded (ADR-043 decision 7,
//! ADR-014), so "cancel during X" has precise mechanical meaning:
//!
//! - **during computation**: a running fiber cannot be interrupted —
//!   cancellation is observed only at the fiber's own check points (an
//!   explicit `scope-cancelled?` probe, a yield, or a park). A fiber
//!   with no checks runs to completion: no preemption. That boundary is
//!   pinned from both sides (checked → early exit with cleanup;
//!   unchecked → full completion).
//! - **during suspension**: a fiber that has yielded (queued) or parked
//!   inside a cancelled scope is harvested — its resume never happens
//!   and its wind extents leave WITHOUT the after thunk (the frozen
//!   snapshot is dropped, not unwound). The finalization boundary is
//!   the task's own cooperation, not the harvester's guarantee; the
//!   parked shape is pinned in `control_transfer_contract`.
//! - **during a host call**: the call itself always completes — a
//!   cancellation that landed before it cannot abort in-flight native
//!   work; the next check point observes the cancel.
//!
//! Cancellation propagates DOWN the scope tree (ADR-043 decision 8):
//! cancelling a scope harvests every fiber in its subtree and spares
//! cousins. Permission boundaries survive task boundaries: a capability
//! denial inside a fiber is a typed error at the run boundary.

use zio_core::error::EvalError;
use zio_core::value::Value;
use zio_core::{Capability, CapabilitySet, Session, SessionDefaults};

fn session() -> Session {
    Session::new(CapabilitySet::empty(), SessionDefaults::default())
}

fn run(source: &str) -> Value {
    let s = session();
    let r = s.eval("cancel.zio", source);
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
            Value::Nil => "nil".to_string(),
            other => format!("{other:?}"),
        })
        .collect()
}

// ── 1. computation: cooperation is the only stop ─────────────────

#[test]
fn cancellation_is_cooperative_the_fiber_decides_when_to_stop() {
    // The canceler activates first (spawn order) and cancels the scope
    // before the victim ever runs. The victim's loop probes
    // scope-cancelled? at each iteration, exits early, and leaves its
    // wind extent through the normal path — the after thunk runs.
    let value = run(r#"(def sched (scheduler-new))
(def scope (scope-new sched 0))
(def log (make-cell []))
(defun note (x) (cell-set! log (vector-conj (cell-get log) x)))
(defun cancel-scope () (scope-cancel! sched scope))
(scheduler-spawn! sched (fn ()
  (cancel-scope)
  (note :canceler-ran)
  nil))
(scheduler-spawn! sched (fn ()
  (scope-enter! sched scope)
  (dynamic-wind
    (fn () (note :enter))
    (fn ()
      (loop ((n 0))
        (if (scope-cancelled? sched scope)
          (note :saw-cancel)
          (if (< n 1000)
            (do (note :working) (recur (+ n 1)))
            (note :finished)))))
    (fn () (note :exit)))
  nil))
(scheduler-run! sched)
(cell-get log)"#);
    assert_eq!(
        log_of(&value),
        [":canceler-ran", ":enter", ":saw-cancel", ":exit"],
        "the first check observes the cancel; the fiber stops itself and \
         its extent closes with cleanup"
    );
}

#[test]
fn without_a_check_the_computation_runs_to_completion() {
    // No probe, no park: the cancellation is never observed. The fiber
    // computes to the end and leaves its extent normally.
    // Non-preemption is the boundary, pinned from the victim's side.
    let value = run(r#"(def sched (scheduler-new))
(def scope (scope-new sched 0))
(def log (make-cell []))
(defun note (x) (cell-set! log (vector-conj (cell-get log) x)))
(defun cancel-scope () (scope-cancel! sched scope))
(scheduler-spawn! sched (fn ()
  (cancel-scope)
  (note :canceler-ran)
  nil))
(scheduler-spawn! sched (fn ()
  (scope-enter! sched scope)
  (dynamic-wind
    (fn () (note :enter))
    (fn ()
      (note :result-was)
      (loop ((n 0) (acc 0))
        (if (< n 100000) (recur (+ n 1) (+ acc 1)) acc)))
    (fn () (note :exit)))
  nil))
(scheduler-run! sched)
(cell-get log)"#);
    assert_eq!(
        log_of(&value),
        [":canceler-ran", ":enter", ":result-was", ":exit"],
        "an unchecked computation is never preempted: it runs to completion \
         and closes its own extent"
    );
}

// ── 2. suspension: harvest, and the honest finalization boundary ──

#[test]
fn a_suspended_fiber_harvested_mid_computation_never_resumes() {
    // The victim yields after chunk 1 (it is QUEUED, not parked, when
    // the cancel lands): the yield re-queues it BEHIND the canceler, so
    // the canceler's first activation harvests it out of the ready
    // queue. Chunk 2 never runs — but the harvest is a termination, not
    // an abandonment (ADR-088 §5.1): the extent's after runs exactly
    // once on the cancellation unwind. (This shape once skipped the
    // cleanup entirely.)
    let value = run(r#"(def sched (scheduler-new))
(def scope (scope-new sched 0))
(def log (make-cell []))
(defun note (x) (cell-set! log (vector-conj (cell-get log) x)))
(defun cancel-scope () (scope-cancel! sched scope))
(scheduler-spawn! sched (fn ()
  (scope-enter! sched scope)
  (dynamic-wind
    (fn () (note :enter))
    (fn ()
      (note :chunk1)
      (perform 'yield)
      (note :chunk2)
      nil)
    (fn () (note :exit)))
  nil))
(scheduler-spawn! sched (fn ()
  (cancel-scope)
  (note :canceler-ran)
  nil))
(scheduler-run! sched)
(cell-get log)"#);
    assert_eq!(
        log_of(&value),
        [":enter", ":chunk1", ":canceler-ran", ":exit"],
        "the queued fiber is harvested at the cancel: chunk 2 never runs, \
         and the extent cleanup runs exactly once"
    );
}

#[test]
fn cancel_at_the_root_harvests_the_subtree_and_spares_cousins() {
    // The scope tree: root → child → leaf, plus a cousin on the root.
    // Child and leaf park on long sleeps BEFORE the cancel lands; the
    // cousin parks on a short one and COMPLETES first. Cancelling the
    // root harvests the subtree (child+leaf: their timers are pruned —
    // run! does not wait out their 60s sleeps) and the cousin's timer
    // survives untouched.
    let value = run(r#"(def sched (scheduler-new))
(def root (scope-new sched 0))
(def child (scope-new sched root))
(def leaf (scope-new sched child))
(def cousin (scope-new sched 0))
(def log (make-cell []))
(defun note (x) (cell-set! log (vector-conj (cell-get log) x)))
(defun cancel-root () (scope-cancel! sched root))
(scheduler-spawn! sched (fn ()
  (scope-enter! sched child)
  (note :child-parked)
  (perform 'sleep 60000)
  nil))
(scheduler-spawn! sched (fn ()
  (scope-enter! sched leaf)
  (note :leaf-parked)
  (perform 'sleep 60000)
  nil))
(scheduler-spawn! sched (fn ()
  (scope-enter! sched cousin)
  (note :cousin-parked)
  (perform 'sleep 30)
  (note :cousin-done)
  nil))
(scheduler-spawn! sched (fn ()
  (perform 'sleep 40)
  (cancel-root)
  (note :canceler-ran)
  nil))
(scheduler-run! sched)
(note :run-complete)
(cell-get log)"#);
    assert_eq!(
        log_of(&value),
        [
            ":child-parked",
            ":leaf-parked",
            ":cousin-parked",
            ":cousin-done",
            ":canceler-ran",
            ":run-complete",
        ],
        "the root cancel cut exactly the subtree: the cousin woke and \
         finished, the victims' timers were pruned (no 60s wait)"
    );
}

// ── 3. host calls: never aborted, observed at the next check ─────

#[test]
fn an_in_flight_host_call_completes_and_the_next_check_observes_the_cancel() {
    // The victim's first acts are native (host-boundary) calls. The
    // canceler runs first. The native calls are not aborted: they
    // compute their results, the fiber notes them, and the NEXT check
    // point sees the cancellation — the fiber stops itself there,
    // cleanup intact.
    let value = run(r#"(def sched (scheduler-new))
(def scope (scope-new sched 0))
(def log (make-cell []))
(defun note (x) (cell-set! log (vector-conj (cell-get log) x)))
(defun cancel-scope () (scope-cancel! sched scope))
(scheduler-spawn! sched (fn ()
  (cancel-scope)
  nil))
(scheduler-spawn! sched (fn ()
  (scope-enter! sched scope)
  (dynamic-wind
    (fn () (note :enter))
    (fn ()
      (note :host-result)
      (note (if (= (count (str-join "," ["a" "b" "c"])) 5) :host-ok :host-wrong))
      (if (scope-cancelled? sched scope)
        (note :saw-cancel)
        (note :missed-cancel))
      nil)
    (fn () (note :exit)))
  nil))
(scheduler-run! sched)
(cell-get log)"#);
    assert_eq!(
        log_of(&value),
        [":enter", ":host-result", ":host-ok", ":saw-cancel", ":exit"],
        "the host calls completed uncancelled; the cancellation surfaced at \
         the fiber's next check, and the extent still closed with cleanup"
    );
}

// ── 4. permission boundary survives the task boundary ────────────

#[test]
fn a_denied_capability_inside_a_task_is_a_typed_error_at_the_boundary() {
    // A fiber attempting a capability-gated IO call with no granted
    // capability: the typed refusal crosses the run! boundary — the
    // scheduler never swallows it, and the guarded continuation is
    // unreachable.
    let s = session();
    let r = s.eval(
        "cancel-denied.zio",
        r#"(do (def sched (scheduler-new))
             (scheduler-spawn! sched (fn () (slurp "/etc/hostname")))
             (scheduler-run! sched)
             :unreachable)"#,
    );
    match &r.error {
        Some(EvalError::CapabilityDenied { capability, .. }) => {
            assert_eq!(capability, "FileRead", "the denial names the capability");
        }
        other => panic!("expected CapabilityDenied for FileRead, got {other:?}"),
    }
}

#[test]
fn a_granted_capability_reaches_the_task_and_the_gate_is_the_only_denial_path() {
    // The other boundary: with FileRead granted the gate OPENS for the
    // fiber — the failure shape changes from the typed denial to the
    // substrate's own miss. The gate is the only producer of the typed
    // denial, inside tasks as outside.
    let s = Session::new(
        CapabilitySet::with(Capability::FileRead),
        SessionDefaults::default(),
    );
    let r = s.eval(
        "cancel-grant.zio",
        r#"(do (def sched (scheduler-new))
             (scheduler-spawn! sched (fn () (slurp "no-such-file.txt")))
             (scheduler-run! sched)
             :unreachable)"#,
    );
    match &r.error {
        Some(EvalError::CapabilityDenied { .. }) => {
            panic!("a granted capability must not be denied: {:?}", r.error);
        }
        Some(_) => {
            // The substrate's own miss (no real FS in the harness) — any
            // error EXCEPT the typed denial proves the gate opened.
        }
        None => panic!("a missing file must error"),
    }
}

//! ADR-088 §3 resume delivery contract: `resume-with`, `throw-to`, `discard`.
//!
//! Red-to-green slice for the resume-delivery join. Every case pins the
//! compiled VM face through the CLI eval pipeline (`Session::eval` →
//! bytecode); `perform`/`handle` are VM-only control forms (ADR-043 S1,
//! same rule as call-cc/dynamic-wind per ADR-021), so no AST/meta second
//! semantic surface exists to pin.
//!
//! The clause bodies reach the handle through the ADR-087 Lisp-2 local
//! function slot: `(resume v …)` delivers, `#'resume` is the first-class
//! continuation handle.
//!
//! Matrix (ADR-088 §3):
//! 1. `resume-with` runs the zero-arg thunk inside the RESTORED domain:
//!    a perform from the thunk dispatches against the suspended point's
//!    handler chain even though every handle form has exited lexically
//!    (the restored evidence root — boundary re-mount + interior
//!    increment — is live for the thunk).
//! 2. The thunk's result value sequence delivers to the request point
//!    as-is, zero values included: zero → the empty list (`nil`), one
//!    nil → `(nil)`, many → the full sequence. Zero and one nil are
//!    observable distinct at the request point.
//! 3. `throw-to` (the `(resume-with k (fn [] (error err)))` shortcut)
//!    injects the error at the suspended point: a catch inside the
//!    suspended computation catches it and the slice continues; its
//!    completion delivers to the request point.
//! 4. An unmatched instance `throw-to` propagates the typed error
//!    outward along the suspended point's dynamic chain.
//! 5. The `&once` gate: a successful resume-with start consumes; a later
//!    start refuses `effect-continuation-already-resumed`; a thunk raise
//!    (caught inside the slice) does not restore consumption.
//! 6. `discard` closes ALL aliases (the clause slot and every escaped
//!    handle share one close state); every invoke face of a closed
//!    handle refuses `effect-continuation-closed`, ordered BEFORE the
//!    `&once` commit (a closed &once handle reports the close, not the
//!    consumption; 检查失败不消费句柄).
//! 7. `discard` is idempotent and ends the owned suspended activation
//!    innermost-first exactly once (an `unwind-protect` cleanup in the
//!    abandoned body runs once across a double close).
//! 8. A running branch survives close: the resumed branch completes and
//!    delivers to its request point, and its cleanup still runs exactly
//!    once — the branch took over its own exit obligations.
//! 9. Whole `call-cc` continuations stay on their own invoke channel:
//!    `resume-with`/`discard` refuse them with the typed delimiter
//!    error instead of faking a second resume surface.
//!
//! The clause bodies reach the handle through the ADR-087 Lisp-2 local
//! function slot: `(resume v …)` delivers, `#'resume` is the first-class
//! continuation handle. Per Main's revised ruling, a successful
//! `resume-with` thunk result enters the RESTORED request frame (the
//! perform point) and the body suffix continues; the pending is consumed
//! only when the body completes.
use zio_core::value::Value;
use zio_core::{CapabilitySet, Session, SessionDefaults};

fn vm_eval(name: &str, src: &str) -> Result<Value, String> {
    let session = Session::new(CapabilitySet::empty(), SessionDefaults::default());
    let r = session.eval(name, src);
    match r.error {
        Some(error) => Err(format!("{error}")),
        None => Ok(r.value.expect("vm eval must produce a value")),
    }
}

fn vm_value(src: &str) -> Value {
    vm_eval("resume-delivery", src).unwrap_or_else(|e| panic!("vm: {e}"))
}

fn vm_error(src: &str) -> String {
    vm_eval("resume-delivery", src).expect_err("vm eval must refuse")
}

// ── 1. the thunk runs in the restored domain ─────────────────────────────

/// Both handle forms have EXITED lexically by the time the escaped handle
/// is resumed. The thunk's `perform :resume` can only reach the outer
/// clause because the restored dynamic chain — the captured slice's
/// evidence (boundary re-mount + interior increment, ADR-088 §4.1) — is
/// live for the thunk. The outer prompt's exit was stored by the `:warm`
/// perform, so the restored dispatch reaches its clause and the resumed
/// inner tail delivers back through the pending chain to the top-level
/// `resume-with` call site.
/// The restored domain is the captured slice's evidence: the matched
/// prompt's boundary re-mounts and its interior increment is live for the
/// thunk. Per ADR-088 §4.1 the resumed branch sees the RESUME CALL
/// POINT's evidence root — so the handler that must receive the thunk's
/// perform is installed at that call point (the source Prompt's exited
/// outer chain is not part of the composition).
#[test]
fn resume_with_thunk_performs_inside_the_restored_domain() {
    let value = vm_value(
        "(do (def saved (make-cell nil)) \
             (handle (perform :park) \
               (:park [] (do (cell-set! saved #'resume) :parked))) \
             (handle (resume-with (cell-get saved) (fn [] (perform :resume))) \
               (:resume [] (resume :inner-handled))))",
    );
    let text = format!("{value}");
    assert!(text.contains("inner-handled"), "{text}");
}

// ── 2. the delivery preserves the value sequence ────────────────────────

/// Zero values deliver as the empty list, one nil as the single-element
/// list, many as the full sequence — observed at the RESTORED request
/// frame (the perform suffix's mv context; 原样交付，包含零值). The empty
/// list IS nil (ADR-053), so the zero face renders `nil` and is distinct
/// from one nil `(nil)`.
#[test]
fn resume_with_delivers_zero_one_and_many_observably() {
    let value = vm_value(
        "[(handle (multiple-value-list (perform :z)) \
            (:z [] (resume-with #'resume (fn [] (values))))) \
          (handle (multiple-value-list (perform :n)) \
            (:n [] (resume-with #'resume (fn [] nil)))) \
          (handle (multiple-value-list (perform :m)) \
            (:m [] (resume-with #'resume (fn [] (values 1 2)))))]",
    );
    let text = format!("{value}");
    assert_eq!(text, "[nil (nil) (1 2)]", "{text}");
}

/// The thunk's result enters the restored request frame and the body
/// suffix after `perform` CONTINUES with it: the pending is consumed
/// only when the body completes, so the suffix computation sees the
/// delivered value.
#[test]
fn resume_with_result_feeds_the_perform_suffix() {
    let value = vm_value(
        "(handle (+ 10 (perform :add)) \
           (:add [] (resume-with #'resume (fn [] (* 2 21)))))",
    );
    let text = format!("{value}");
    assert!(text.contains("52"), "{text}");
}

/// The thunk performs inside the restored segment: an inner prompt in
/// the restored chain (below the clause that resumed) handles the
/// thunk's perform, and the inner resume delivers back through the
/// pending chain to the outer request point.
#[test]
fn resume_with_thunk_performs_at_an_inner_prompt_in_the_restored_segment() {
    let value = vm_value(
        "(handle \
           (handle (perform :a) (:a [] (resume-with #'resume (fn [] (perform :b))))) \
           (:b [] (resume :inner)))",
    );
    let text = format!("{value}");
    assert!(text.contains("inner"), "{text}");
}

// ── 3. throw-to: the exception enters at the suspended point ────────────

/// The legacy message-string error raised by the `throw-to` thunk
/// unwinds the RESTORED activation: the catch registered inside the
/// suspended body catches it, the slice continues from the catch target,
/// and the slice's completion delivers to the request point.
#[test]
fn throw_to_is_caught_at_the_suspended_point_and_the_slice_continues() {
    let value = vm_value(
        "(handle \
           (try (perform :boom) (catch error e (list :caught (get e :message)))) \
           (:boom [] (throw-to #'resume \"injected\")))",
    );
    let text = format!("{value}");
    assert!(
        text.contains("caught") && text.contains("injected"),
        "{text}"
    );
}

/// An instance the restored chain does not match propagates the typed
/// error outward along the suspended point's dynamic chain (the abortive
/// instance-error face; ADR-088 §2 delivery modes).
#[test]
fn throw_to_instance_unmatched_propagates_through_the_suspended_chain() {
    let error = vm_error(
        "(do (defclass Boom (Error) ()) \
             (handle (perform :k) (:k [] (throw-to #'resume (make-instance 'Boom)))))",
    );
    assert!(error.contains("Boom"), "{error}");
}

/// Main-directed third face: a class handler at the resume point
/// intercepts the ORIGINAL instance — the restore dispatches the Error
/// request through the ONE class walk over the restored chain, and the
/// handler's catch binding inspects the unconverted object (its class
/// slots intact), not a rendered string.
#[test]
fn throw_to_class_handler_intercepts_the_original_instance() {
    let value = vm_value(
        "(do (defclass Boom (Error) ()) \
             (def saved (make-cell nil)) \
             (def boom (make-instance 'Boom)) \
             (handle (with-handler \
                       (handler (Boom [e] (cell-set! saved e) :handled)) \
                       (fn [] (perform :k))) \
               (:k [] (throw-to #'resume boom))) \
             (list :same (eq? (cell-get saved) boom)))",
    );
    let text = format!("{value}");
    assert!(text.contains("same") && text.contains("true"), "{text}");
}

/// `throw-to`'s injected error unwinds the suspended point's OWN dynamic
/// chain: both live wind extents run their `after` innermost-first, and
/// each cleanup failure folds UNDER the original error — the original
/// stays primary, both cleanup failures still ride the payload the
/// catch binding reads. The catch only READS the real payload back to
/// Rust: every log entry is accumulated by the hooks themselves, in
/// temporal order, into a vector (the catch fabricates no record).
#[test]
fn throw_to_unwind_runs_both_wind_afters_and_folds_under_the_original_error() {
    let value = vm_value(
        r#"(do
             (def log (make-cell (vector)))
             (def caught (make-cell nil))
             (try
               (handle
                 (dynamic-wind
                   (fn [] (cell-set! log (vector-conj (cell-get log) :outer-in)))
                   (fn []
                     (dynamic-wind
                       (fn [] (cell-set! log (vector-conj (cell-get log) :inner-in)))
                       (fn [] (perform :k))
                       (fn []
                         (cell-set! log (vector-conj (cell-get log) :inner-out))
                         (error "inner-after-failed"))))
                   (fn []
                     (cell-set! log (vector-conj (cell-get log) :outer-out))
                     (error "outer-after-failed")))
                 (:k [] (throw-to #'resume "original-thrown")))
               (catch error e
                 (cell-set! caught (list (cell-get log) (get e :message)))
                 nil))
             (cell-get caught))"#,
    );
    let text = format!("{value}");
    // The log the hooks themselves built, temporal and exact: entry
    // outermost-first, unwind innermost-first. Nothing else appends to
    // it — in particular the catch adds no cleanup record.
    assert!(
        text.contains("[:outer-in :inner-in :inner-out :outer-out]"),
        "{text}"
    );
    // The fold order inside the payload the catch actually read: the
    // ORIGINAL error first, then each cleanup failure in unwind order —
    // both preserved, neither replacing the original.
    let original = text.find("original-thrown").expect("{text}");
    let inner = text.find("inner-after-failed").expect("{text}");
    let outer = text.find("outer-after-failed").expect("{text}");
    assert!(original < inner && inner < outer, "{text}");
}

// ── 4. the &once gate ────────────────────────────────────────────────────

/// A successful resume-with start commits the &once consumption; the
/// next start on any alias refuses (先过门后提交 — the refusal of the
/// SECOND start is the committed first one speaking).
#[test]
fn once_gate_consumes_on_resume_with_start_and_refuses_later() {
    let error = vm_error(
        "(handle (perform :k) (&once :k [] \
           (do (resume-with #'resume (fn [] :first)) \
               (resume-with #'resume (fn [] :second)))))",
    );
    assert!(
        error.contains("effect-continuation-already-resumed"),
        "{error}"
    );
}

/// A thunk raise that the slice's own catch handles does not restore the
/// consumption: the slice continues, delivers, and the second start
/// still refuses. 后续 thunk 或钩子报错不会恢复消费资格.
#[test]
fn once_gate_stays_consumed_when_the_thunk_raises_into_the_slice() {
    let value = vm_value(
        "(handle \
           (try (perform :k) (catch any :slice-caught)) \
           (&once :k [] \
             (do (resume-with #'resume (fn [] (error \"boom\"))) \
                 (try (resume-with #'resume (fn [] :again)) \
                   (catch any :refused)))))",
    );
    // The slice's own catch handles the raise; the slice completes,
    // delivers :slice-caught to the request point, and the clause-local
    // try observes the SECOND start refusing (the consumption is NOT
    // restored). 后续 thunk 或钩子报错不会恢复消费资格.
    let text = format!("{value}");
    assert!(text.contains("refused"), "{text}");
    assert!(!text.contains("again"), "{text}");
}

// ── 5. discard: close gate, aliases, idempotence ────────────────────────

/// A consumed &once handle that is then discarded reports the CLOSE, not
/// the once consumption: the close gate is checked before the &once
/// commit at every invoke face.
#[test]
fn closed_handle_refuses_before_the_once_commit() {
    let error = vm_error(
        "(handle (perform :k) (&once :k [] \
           (do (resume-with #'resume (fn [] :first)) \
               (discard #'resume) \
               (resume-with #'resume (fn [] :second)))))",
    );
    assert!(error.contains("effect-continuation-closed"), "{error}");
    assert!(!error.contains("already-resumed"), "{error}");
}

/// Every alias — the clause slot, an escaped handle funcall, the global
/// `resume` builtin, the direct call face, and `resume-with` itself —
/// shares one close state and refuses with the same typed error.
#[test]
fn discard_closes_every_alias() {
    let sources = [
        "(do (def saved (make-cell nil)) \
             (handle (perform :k) (:k [] (do (cell-set! saved #'resume) (discard #'resume) :declined))) \
             (funcall (cell-get saved) :late))",
        "(do (def saved (make-cell nil)) \
             (handle (perform :k) (:k [] (do (cell-set! saved #'resume) (discard #'resume) :declined))) \
             (resume (cell-get saved) :late))",
        "(do (def saved (make-cell nil)) \
             (handle (perform :k) (:k [] (do (cell-set! saved #'resume) (discard #'resume) :declined))) \
             (apply (cell-get saved) [:late]))",
        "(do (def saved (make-cell nil)) \
             (handle (perform :k) (:k [] (do (cell-set! saved #'resume) (discard #'resume) :declined))) \
             (resume-with (cell-get saved) (fn [] :x)))",
    ];
    for source in sources {
        let error = vm_error(source);
        assert!(
            error.contains("effect-continuation-closed"),
            "{source}: {error}"
        );
    }
}

/// A double close ends the abandoned body's activation exactly once: the
/// `unwind-protect` cleanup runs on the FIRST close (innermost-first
/// takedown), the second close is a no-op, and the clause still delivers
/// its own value through the handle exit.
#[test]
fn double_discard_ends_the_suspended_activation_exactly_once() {
    let value = vm_value(
        "(do (def log (make-cell [])) \
             (defn bump [] (cell-set! log (conj (cell-get log) :cleanup))) \
             (def result \
               (handle \
                 (unwind-protect (perform :k) (bump)) \
                 (:k [] (do (discard #'resume) (discard #'resume) :done)))) \
             (list result (cell-get log)))",
    );
    let text = format!("{value}");
    assert!(text.contains(":done"), "{text}");
    assert_eq!(text.matches("cleanup").count(), 1, "{text}");
}

/// A branch that is RUNNING when the handle closes survives: the resumed
/// branch completes and delivers to its request point, and its cleanup
/// still runs exactly once — the branch took over its own exit
/// obligations, closing only blocks later resumes.
#[test]
fn running_branch_survives_close_and_its_cleanup_runs_once() {
    let value = vm_value(
        "(do (def log (make-cell [])) \
             (defn bump [] (cell-set! log (conj (cell-get log) :cleanup))) \
             (def saved (make-cell nil)) \
             (def result \
               (handle \
                 (unwind-protect (perform :k) (bump)) \
                 (:k [] \
                   (do (cell-set! saved #'resume) \
                       (resume-with #'resume \
                         (fn [] (do (discard (cell-get saved)) :branch-value))))))) \
             (list result (cell-get log)))",
    );
    let text = format!("{value}");
    assert!(text.contains(":branch-value"), "{text}");
    assert_eq!(text.matches("cleanup").count(), 1, "{text}");
}

/// Counterexample (Main review #7E1D): a failing inner cleanup does not
/// strand the outer extents. The takedown transfers ownership FIRST, runs
/// ALL still-owned dissolutions innermost-first (no early return), keeps
/// the first failure, and the caller's own extents — below the boundary —
/// unwind exactly once through the normal path.
#[test]
fn discard_runs_all_owned_dissolutions_and_keeps_first_failure() {
    let value = vm_value(
        r#"(do (def log (make-cell []))
  (defn bump [tag] (cell-set! log (conj (cell-get log) tag)))
  (def out
    (try
      (handle
        (dynamic-wind
          (fn [] nil)
          (fn [] (unwind-protect (perform :k)
                   (do (bump :inner) (error! 'cleanup-broken "boom"))))
          (fn [] (bump :outer-after)))
        (:k [] (discard #'resume)))
      (catch error e (get e :message))))
  (list out (cell-get log)))"#,
    );
    // The inner cleanup ran once (bump, then its error surfaced verbatim
    // through the typed catch binding), the caller's dynamic-wind after
    // still ran through the normal unwind, and the FIRST failure is the
    // one the takedown reports. The payload asserts the real message
    // (first error = cleanup-broken/boom), not a location spelling.
    let text = format!("{value}");
    assert!(
        text.contains("cleanup-broken") && text.contains("boom"),
        "{text}"
    );
    assert!(
        text.contains(":inner") && text.contains(":outer-after"),
        "{text}"
    );
}
// ── 6. whole continuations keep their own channel ───────────────────────

/// `resume-with`/`discard` are effect-kernel faces: a whole `call-cc`
/// continuation is invoked directly and is refused here with the typed
/// delimiter error, not silently resumed through a second surface.
#[test]
fn whole_continuations_stay_on_their_own_invoke_channel() {
    let error = vm_error("(resume-with (call-cc (fn [k] k)) (fn [] :x))");
    assert!(error.contains("delimited"), "{error}");
    let error = vm_error("(discard (call-cc (fn [k] k)))");
    assert!(error.contains("delimited"), "{error}");
}

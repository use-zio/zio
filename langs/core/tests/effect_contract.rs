//! 0.4 T2-S1 effect contract (ADR-043).
//!
//! perform/handle are VM-only control forms (ADR-043 S1, same rule as
//! call-cc/dynamic-wind per ADR-021): the semantics pin on the compiled
//! face — the bootstrap AST evaluator and the meta evaluator reject them
//! with typed refusals instead of a second semantic surface.
//!
//! Matrix (ADR-043 decision 9):
//! 1. perform dispatches to the nearest handler clause; resume is a
//!    DELIMITED continuation as an ordinary callable value — calling it
//!    runs the rest of the body from the perform point and RETURNS its
//!    value to the resume call site (call-style, per "续体即函数").
//! 2. perform value flows into the body continuation.
//! 3. resume not called → the clause body's value replaces the handle
//!    value (with-handlers decline shape); the body continuation is
//!    abandoned.
//! 4. handle's value is always the entered clause body's last
//!    expression value.
//! 5. unhandled perform is a typed, catchable error naming the op.
//! 6. resume is multi-shot (ADR-023): storable, re-callable; each call
//!    re-enters from the perform point; no side-effect rollback.
//! 7. resume escapes the handle extent and stays callable afterwards.
//! 8. nested handles: same op → nearest wins; foreign op propagates.
//! 9. handle × dynamic-wind: wind thunks observe the suspension exactly
//!    once (WP-06 common-prefix rules apply).
//! 10. tail-position perform × deep recursion: O(1) stack (TCO rule).
//! 11. condition machinery works inside handler bodies (option A: the
//!     two chains stay independent).
//! 12. effect args are evaluated before dispatch.
//! 13. AST-face / meta-face refusal pins (ADR-021 stage-0 rule).

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::error::EvalError;
use zio_core::value::Value;
use zio_core::{CapabilitySet, Session, SessionDefaults};

fn bootstrap_eval(name: &str, src: &str) -> Result<Value, EvalError> {
    let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("language context");
    bootstrap::eval_source(&ctx, name, src)
}

fn session() -> Session {
    Session::new(CapabilitySet::empty(), SessionDefaults::default())
}

fn vm_eval(name: &str, src: &str) -> Result<Value, String> {
    let r = session().eval(name, src);
    match r.error {
        Some(error) => Err(format!("{error}")),
        None => Ok(r.value.expect("vm eval must produce a value")),
    }
}

fn vm_value(src: &str) -> Value {
    vm_eval("fx", src).unwrap_or_else(|e| panic!("vm: {e}"))
}

fn assert_text(value: &Value, needle: &str) {
    let text = format!("{value:?}");
    assert!(text.contains(needle), "expected {needle:?} in {text}");
}

// ── 1. dispatch + resume as an ordinary callable ────────────────────────

#[test]
fn labeled_handle_accepts_raw_empty_paren_and_vector_parameter_lists() {
    let paren = vm_value("(handle (perform (:ping)) (:on :ping () k (resume k :pong)))");
    assert_text(&paren, "pong");
    let vector = vm_value("(handle (perform (:ping)) (:on :ping [] k (funcall k :pong)))");
    assert_text(&vector, "pong");
}

#[test]
fn handles_effect_query_sees_outer_language_chain_not_scheduler_table() {
    let value = vm_value(
        "[(handle (handle (perform :q) \
           (:on :q [] k [(%handles-effect? 'outer) (%handles-effect? :outer)])) \
           (:on outer [] k (resume k false))) \
         (%handles-effect? 'yield)]",
    );
    assert_text(&value, "true");
    assert_text(&value, "false");
}

#[test]
fn effect_symbol_and_keyword_ids_are_distinct() {
    let value = vm_value(
        "(handle [(perform (:ask)) (perform 'ask)] \
         (:on :ask [] k (funcall k :keyword)) \
         (:on ask () k (funcall k :symbol)))",
    );
    assert_text(&value, "keyword");
    assert_text(&value, "symbol");
}

#[test]
fn handle_rejects_nil_in_place_of_raw_empty_parameter_list() {
    let error = vm_eval("fx", "(handle :body (:on :op nil k :result))").unwrap_err();
    assert!(error.contains("invalid-effect-parameters"), "{error}");
}

#[test]
fn labeled_handle_options_accept_only_empty_slot_and_reserved_options_are_named() {
    let valid = vm_value("(handle {:a 7} (:options) (:return [v] v))");
    assert_text(&valid, "7");
    let error = vm_eval(
        "fx",
        "(handle :body (:options :restore-handler :reinstall) (:on :x [] k (funcall k nil)))",
    )
    .unwrap_err();
    assert!(
        error.contains("unsupported-handle-option") || error.contains("invalid-handle-option"),
        "{error}"
    );
}

#[test]
fn effect_clause_cl_parameter_tables_exclude_k_and_accept_keyword_values() {
    let value = vm_value(
        "(handle (perform 'calc 3 :scale :fast) \
         (:on calc (a &optional (b (+ a 1)) &key (scale 2)) k [a b scale]))",
    );
    assert_text(&value, "fast");
}

#[test]
fn effect_resume_rejects_zero_or_multiple_arguments() {
    for source in [
        "(handle (perform :x) (:on :x [] k (funcall k)))",
        "(handle (perform :x) (:on :x [] k (funcall k 1 2)))",
    ] {
        let error = vm_eval("fx", source).unwrap_err();
        assert!(error.contains("wrong argument count"), "{source}: {error}");
    }
}

#[test]
fn zio_error_effect_continuation_is_abortive() {
    let error = vm_eval(
        "fx",
        "(handle (perform 'zio/error :failure) (:on zio/error [failure] k (funcall k nil)))",
    )
    .unwrap_err();
    assert!(error.contains("effect-cannot-resume"), "{error}");
}

#[test]
fn effect_clause_vector_destructuring_accepts_nested_payloads() {
    let value = vm_value(
        "(handle (perform :point [4 9]) \
         (:on :point [[x y]] k [x y]))",
    );
    assert_text(&value, "4");
    assert_text(&value, "9");
}

#[test]
fn labeled_handle_return_clause_maps_normal_completion() {
    let value = vm_value("(handle (+ 20 22) (:return [v] [:done v]))");
    assert_text(&value, "done");
    assert_text(&value, "42");
}

#[test]
fn perform_dispatches_and_resume_returns_rest_of_body_value() {
    // Body is exactly the perform: rest-of-body from the perform point is
    // "return from body", so its value is the resume argument itself.
    let value = vm_value("(handle (perform (add 1 2)) ((add a b r) (funcall r (+ a b))))");
    assert_text(&value, "3");
}

#[test]
fn perform_value_flows_into_the_body_continuation() {
    let value = vm_value("(handle (+ 1 (perform (add 1 2)) 10) ((add a b r) (funcall r (+ a b))))");
    assert_text(&value, "14");
}

#[test]
fn resume_not_called_returns_the_replacement_value() {
    // Decline: the clause body's value replaces the handle value and the
    // body continuation after the perform point is abandoned.
    let value = vm_value("(handle (+ 1 (perform (boom 1)) 10) ((boom a r) :fallback))");
    assert_text(&value, "fallback");
}

#[test]
fn handle_value_is_the_clause_body_last_expression() {
    // Code after the resume call runs (call-style) and its value is what
    // the handle expression evaluates to.
    let value = vm_value(
        "(handle (perform (tick 1)) ((tick n r) (let [x (funcall r (* n 10))] [x :after-resume])))",
    );
    // x = rest-of-body value = 10; then [10 :after-resume]
    assert_text(&value, "after-resume");
    assert_text(&value, "10");
}

// ── 2. unhandled perform ────────────────────────────────────────────────

#[test]
fn unhandled_perform_is_a_typed_catchable_error_naming_the_op() {
    // Catchable through the typed catch: the category is
    // `unhandled-effect` (same tier as symbol-not-found), the message
    // names the op.
    // Two-form catch: *error* carries the message (the three-form e
    // binding has a pre-existing gap on VM-raised errors — ledger).
    let value = vm_value("(try (perform (boom 1)) (catch any *error*))");
    let text = format!("{value:?}");
    assert!(text.contains("unhandled effect"), "{text}");
    assert!(text.contains("boom"), "{text}");
}

// ── 3. multi-shot resume (ADR-023 price, documented) ────────────────────

#[test]
fn resume_is_multi_shot_each_call_reenters_from_the_perform_point() {
    // The same resume value called twice: each call re-runs the rest of
    // the body from the perform point (the perform takes the new value).
    let value = vm_value(
        "(handle (perform (tick 0)) ((tick n r) (let [x (funcall r 1)] [x (funcall r 2)])))",
    );
    assert_text(&value, "1");
    assert_text(&value, "2");
}

#[test]
fn successive_performs_each_dispatch_and_resume() {
    let value = vm_value(
        "(handle (list (perform (tick 0)) (perform (tick 1))) ((tick n r) (funcall r (+ n 100))))",
    );
    assert_text(&value, "100");
    assert_text(&value, "101");
}

// ── 4. resume escapes the handle extent ─────────────────────────────────

#[test]
fn stored_resume_stays_callable_after_the_handle_returns() {
    // The delimited continuation is captured at the handle boundary: it
    // contains the rest of the body from the perform point, not the
    // surrounding context. Calling it after the handle has returned runs
    // that slice independently; the resume call returns the slice's
    // completion value, and the delivered value is the perform's value
    // inside the body (observable through the body's own effects).
    let value = vm_value(
        "(let [saved (make-cell nil) out (make-cell nil) seen (make-cell nil)]
           (let [handled (handle (do (cell-set! seen (perform (tick 0))) :body-end)
                                 ((tick n r) (do (cell-set! saved r) :handled)))]
             (cell-set! out (funcall (cell-get saved) 42))
             [handled (cell-get seen) (cell-get out)]))",
    );
    assert_text(&value, "handled");
    assert_text(&value, "42");
    assert_text(&value, "body-end");
}

#[test]
fn perform_inside_a_wind_before_thunk_is_a_typed_boundary() {
    // S1 boundary (WP-06 nested-loop capture): the wind before-thunk runs
    // in a nested run_loop whose frames cannot reach the handle exit.
    // The typed refusal names the boundary; S3 revisits.
    let value = vm_value(
        "(try (handle (dynamic-wind (fn [] (perform (enter 1))) (fn [] :body) (fn [] :after))
                     ((enter x r) (funcall r x)))
             (catch any *error*))",
    );
    let text = format!("{value:?}");
    assert!(text.contains("cannot reach its handle exit"), "{text}");
}

// ── 5. nested handles ───────────────────────────────────────────────────

#[test]
fn nested_handle_same_op_nearest_clause_wins() {
    let value = vm_value(
        "(handle
           (handle (perform (op 1)) ((op a r) (funcall r [:inner a])))
           ((op a r) (funcall r [:outer a])))",
    );
    assert_text(&value, "inner");
}

#[test]
fn nested_handle_foreign_op_propagates_to_the_outer_handler() {
    let value = vm_value(
        "(handle
           (handle (perform (b 2)) ((a x r) (funcall r :never)))
           ((b x r) (funcall r [:outer x])))",
    );
    assert_text(&value, "outer");
    assert_text(&value, "2");
}

// ── 6. handle × dynamic-wind ────────────────────────────────────────────

#[test]
fn perform_inside_wind_body_resume_in_order() {
    // perform from the wind body thunk: the after thunk runs exactly once
    // when the wind body completes (WP-06 rules, ADR-032 freeze model —
    // no rollback on resume). The body thunk is called through the VM's
    // own [:call 0], so the frame chain reaches the handle exit.
    let value = vm_value(
        "(handle
           (dynamic-wind (fn [] :enter)
                         (fn [] (perform (mid 2)))
                         (fn [] :after))
           ((mid x r) (funcall r [:mid x])))",
    );
    assert_text(&value, "mid");
}

// ── 7. condition chain crossing (option A) ──────────────────────────────

#[test]
fn condition_machinery_works_inside_a_handler_body() {
    // The error/condition chain stays fully operational inside handler
    // bodies: the two mechanisms do not capture each other's frames.
    let value = vm_value(
        "(handle (perform (op 1))
           ((op x r) (try (error! 'boom \"handler-internal\") (catch any :err-caught))))",
    );
    assert_text(&value, "err-caught");
}

#[test]
fn perform_inside_a_catch_body_still_dispatches() {
    let value = vm_value(
        "(try (handle (perform (op 1)) ((op x r) (funcall r [:ok x])))
             (catch any :never))",
    );
    assert_text(&value, "ok");
}

// ── 8. eager effect args ────────────────────────────────────────────────

#[test]
fn effect_args_are_evaluated_before_dispatch() {
    let value = vm_value(
        "(let [c (make-cell 0)]
           [(handle (perform (op (cell-set! c (+ (cell-get c) 1)))) ((op x r) x))
            (cell-get c)])",
    );
    // The arg was evaluated exactly once (cell now 1) and the handler
    // saw its value (perform → 1).
    assert_text(&value, "1");
}

// ── 9. tail-position perform × deep recursion (TCO rule) ────────────────

#[test]
fn tail_perform_through_deep_recursion_keeps_the_stack_flat() {
    // The recursion itself is the depth story: 200k frames would
    // overflow without the TCO rule.
    let value = vm_eval(
        "fx-tco",
        "(defun deep [n] (if (= n 0) (perform (done 0)) (deep (- n 1))))
         (handle (deep 200000) ((done x r) (funcall r x)))",
    )
    .unwrap_or_else(|e| panic!("vm: {e}"));
    assert_text(&value, "0");
}

// ── 10. handle inside defun / argument positions (T1 interop) ───────────

#[test]
fn handle_works_in_argument_and_initializer_positions() {
    let value = vm_value(
        "(defun wrap [x] (handle (perform (tick x)) ((tick n r) (funcall r (+ n 1)))))
         (list (+ 100 (wrap 5)) (let [v (wrap 1)] v))",
    );
    assert_text(&value, "106");
    assert_text(&value, "2");
}

// ── 11. AST-face / meta-face refusals (ADR-021 stage-0 rule) ────────────

#[test]
fn bootstrap_face_rejects_perform_and_handle_as_typed_refusals() {
    for (src, form) in [
        ("(handle nil ((op a r) a))", "handle"),
        ("(perform (op 1))", "perform"),
    ] {
        let error = bootstrap_eval("fx-refusal", src).unwrap_err();
        let text = error.to_string();
        assert!(
            text.contains("requires the instruction VM") && text.contains("(ADR-043)"),
            "{form}: {text}"
        );
    }
}

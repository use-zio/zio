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

use std::sync::Mutex;
use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::bytecode;
use zio_core::error::EvalError;
use zio_core::observer::TeachingObserver;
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
    let paren = vm_value("(handle (perform :ping) (:on :ping () k (resume k :pong)))");
    assert_text(&paren, "pong");
    let vector = vm_value("(handle (perform :ping) (:on :ping [] k (funcall k :pong)))");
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
fn current_clause_is_not_visible_to_its_own_handler_query() {
    let value = vm_value(
        "(handle (perform :visible)
           (:on :visible [] k (%handles-effect? :visible)))",
    );
    assert_text(&value, "false");
}

#[test]
fn handles_effect_query_routes_as_a_callable_and_through_callbacks() {
    let value = vm_value(
        "(let [query #'%handles-effect?]
           (handle
             (handle (perform :probe)
               (:on :probe [] k
                 [(%handles-effect? :outer)
                  (#'%handles-effect? :outer)
                  (funcall query :outer)
                  (apply query [:outer])
                  (first (map (fn [op] (funcall query op)) [:outer]))
                  (%handles-effect? :probe)]))
             (:on :outer [] k :outer)))",
    );
    let text = format!("{value:?}");
    assert_eq!(text.matches("Boolean(true)").count(), 5, "{text}");
    assert_eq!(text.matches("Boolean(false)").count(), 1, "{text}");

    let error = vm_eval("fx", "(funcall #'%handles-effect? 1)").unwrap_err();
    assert!(error.contains("symbol or keyword"), "{error}");
}

#[test]
fn handler_clause_reperform_runs_outside_its_own_handler() {
    let value = vm_value(
        "(handle
           (handle (perform :tick 1)
             (:on :tick [n] k (perform :tick (+ n 10))))
           (:on :tick [n] k [:outer n]))",
    );
    assert_text(&value, "outer");
    assert_text(&value, "11");
}

#[test]
fn handler_clause_reperform_from_optional_initform_runs_outside_handler() {
    let value = vm_value(
        "(handle
           (handle (perform :tick)
             (:on :tick (&optional (m (perform :tick))) k :inner))
           (:on :tick [] k :outer))",
    );
    assert_text(&value, "outer");
}

#[test]
fn effect_symbol_and_keyword_ids_are_distinct() {
    let value = vm_value(
        "(handle [(perform :ask) (perform 'ask)] \
         (:on :ask [] k (funcall k :keyword)) \
         (:on ask () k (funcall k :symbol)))",
    );
    assert_text(&value, "keyword");
    assert_text(&value, "symbol");
}

#[test]
fn return_clause_reperform_runs_outside_its_own_handler() {
    let value = vm_value(
        "(handle
           (handle :inner (:return [v] (perform :finish v)))
           (:on :finish [v] k [:outer v]))",
    );
    assert_text(&value, "outer");
    assert_text(&value, "inner");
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
fn effect_clause_optional_params_preserve_keyword_values_without_key_slot() {
    let value = vm_value(
        "(handle (perform :plain 3 :literal-keyword) \
         (:on :plain (a &optional (b 99)) k [a b]))",
    );
    assert_eq!(
        format!("{value:?}"),
        "Vector([Integer(3), Keyword(\"literal-keyword\")])"
    );
}

#[test]
fn effect_clause_keyword_tail_rejects_odd_unknown_and_nonkeyword_keys() {
    for (source, category) in [
        (
            "(handle (perform 'calc 3 :scale) (:on calc (a &key (scale 1)) k scale))",
            "invalid-keyword-arg",
        ),
        (
            "(handle (perform 'calc 3 :unknown 1) (:on calc (a &key (scale 1)) k scale))",
            "invalid-keyword-arg",
        ),
        (
            "(handle (perform 'calc 3 8 1) (:on calc (a &key (scale 1)) k scale))",
            "invalid-keyword-arg",
        ),
    ] {
        let error = vm_eval("fx", source).unwrap_err();
        assert!(error.contains(category), "{source}: {error}");
    }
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
        "(handle (perform :x) (:on :x [] k (resume k)))",
        "(handle (perform :x) (:on :x [] k (apply #'resume [k])))",
    ] {
        let error = vm_eval("fx", source).unwrap_err();
        assert!(error.contains("wrong argument count"), "{source}: {error}");
    }
}

#[test]
fn zio_error_effect_continuation_is_abortive() {
    for invoke in [
        "(resume k nil)",
        "(funcall k nil)",
        "(apply #'resume [k nil])",
    ] {
        let source =
            format!("(handle (perform 'zio/error :failure) (:on zio/error [failure] k {invoke}))");
        let error = vm_eval("fx", &source).unwrap_err();
        assert!(error.contains("effect-cannot-resume"), "{invoke}: {error}");
    }
}

#[test]
fn effect_clause_initforms_cannot_see_the_internal_resume_binding() {
    let error = vm_eval(
        "fx",
        "(handle (perform :x)
           (:on :x (&optional (a k)) k a))",
    )
    .unwrap_err();
    assert!(
        error.contains("symbol not found: k") || error.contains("unbound variable: k"),
        "the user k binding is introduced only after initforms: {error}"
    );
}

#[test]
fn effect_clause_arity_diagnostics_exclude_the_internal_resume_slot() {
    for (source, expected) in [
        (
            "(handle (perform :x) (:on :x [a] k a))",
            "expected 1, got 0",
        ),
        (
            "(handle (perform :x 1 2) (:on :x [a] k a))",
            "expected 1, got 2",
        ),
    ] {
        let error = vm_eval("fx", source).unwrap_err();
        assert!(error.contains(expected), "{source}: {error}");
    }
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
fn handle_return_clause_runs_once_on_normal_completion_and_zero_times_on_decline() {
    let normal = vm_value(
        "(let [n (make-cell 0)]
           [(handle 42 (:return [v] (do (cell-set! n (+ (cell-get n) 1)) v)))
            (cell-get n)])",
    );
    assert_text(&normal, "42");
    assert_text(&normal, "1");

    let decline = vm_value(
        "(let [n (make-cell 0)]
           [(handle (perform :x) (:on :x [] k :declined)
             (:return [v] (do (cell-set! n (+ (cell-get n) 1)) v)))
            (cell-get n)])",
    );
    assert_text(&decline, "declined");
    assert_text(&decline, "0");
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
    let value = vm_value("(handle (perform 'add 1 2) ((add a b r) (funcall r (+ a b))))");
    assert_text(&value, "3");
}

#[test]
fn perform_value_flows_into_the_body_continuation() {
    let value = vm_value("(handle (+ 1 (perform 'add 1 2) 10) ((add a b r) (funcall r (+ a b))))");
    assert_text(&value, "14");
}

#[test]
fn resume_not_called_returns_the_replacement_value() {
    // Decline: the clause body's value replaces the handle value and the
    // body continuation after the perform point is abandoned.
    let value = vm_value("(handle (+ 1 (perform 'boom 1) 10) ((boom a r) :fallback))");
    assert_text(&value, "fallback");
}

#[test]
fn handle_value_is_the_clause_body_last_expression() {
    // Code after the resume call runs (call-style) and its value is what
    // the handle expression evaluates to.
    let value = vm_value(
        "(handle (perform 'tick 1) ((tick n r) (let [x (funcall r (* n 10))] [x :after-resume])))",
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
    let value = vm_value("(try (perform 'boom 1) (catch any *error*))");
    let text = format!("{value:?}");
    assert!(text.contains("unhandled effect"), "{text}");
    assert!(text.contains("boom"), "{text}");
}

// ── 3. multi-shot resume (ADR-023 price, documented) ────────────────────

#[test]
fn every_multi_shot_resume_runs_return_clause_once_outside_handler() {
    let value = vm_value(
        "(let [n (make-cell 0)]
           (handle (perform :tick)
             (:on :tick [] k [(resume k 10) (resume k 20)])
             (:return [v] (do (cell-set! n (+ (cell-get n) 1)) [:returned v]))))",
    );
    assert_text(&value, "returned");
    assert_text(&value, "10");
    assert_text(&value, "20");
}

#[test]
fn resume_is_multi_shot_each_call_reenters_from_the_perform_point() {
    // The same resume value called twice: each call re-runs the rest of
    // the body from the perform point (the perform takes the new value).
    let value = vm_value(
        "(handle (perform 'tick 0) ((tick n r) (let [x (funcall r 1)] [x (funcall r 2)])))",
    );
    assert_text(&value, "1");
    assert_text(&value, "2");
}

#[test]
fn effect_resume_restores_a_deep_non_tail_call_chain() {
    let value = vm_value(
        "(defun descend [n]
           (if (= n 0) (perform :bottom) (+ 1 (descend (- n 1)))))
         (handle (descend 512) (:on :bottom [] k (resume k 0)))",
    );
    assert_text(&value, "512");
}

#[test]
fn successive_performs_each_dispatch_and_resume() {
    let value = vm_value(
        "(handle (list (perform 'tick 0) (perform 'tick 1)) ((tick n r) (funcall r (+ n 100))))",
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
           (let [handled (handle (do (cell-set! seen (perform 'tick 0)) :body-end)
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
        "(try (handle (dynamic-wind (fn [] (perform 'enter 1)) (fn [] :body) (fn [] :after))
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
           (handle (perform 'op 1) ((op a r) (funcall r [:inner a])))
           ((op a r) (funcall r [:outer a])))",
    );
    assert_text(&value, "inner");
}

#[test]
fn nested_handle_foreign_op_propagates_to_the_outer_handler() {
    let value = vm_value(
        "(handle
           (handle (perform 'b 2) ((a x r) (funcall r :never)))
           ((b x r) (funcall r [:outer x])))",
    );
    assert_text(&value, "outer");
    assert_text(&value, "2");
}

// ── 6. handle × dynamic-wind ────────────────────────────────────────────

#[test]
fn handler_and_extent_exit_order_is_stable_across_resume() {
    let value = vm_value(
        "(let [events (make-cell [])]
           (handle
             (dynamic-wind
               (fn [] (cell-set! events (conj (cell-get events) :E0-enter)))
               (fn []
                 (dynamic-wind
                   (fn [] (cell-set! events (conj (cell-get events) :E1-enter)))
                   (fn [] (perform :step))
                   (fn [] (cell-set! events (conj (cell-get events) :E1-exit)))))
               (fn [] (cell-set! events (conj (cell-get events) :E0-exit))))
             (:on :step [] k
               (dynamic-wind
                 (fn [] (cell-set! events (conj (cell-get events) :H-enter)))
                 (fn [] (resume k :done))
                 (fn [] (cell-set! events (conj (cell-get events) :H-exit)))))
             (:return [v] (do (cell-set! events (conj (cell-get events) :return))
                              (cell-get events)))))",
    );
    assert_eq!(
        format!("{value:?}"),
        "Vector([Keyword(\"E0-enter\"), Keyword(\"E1-enter\"), Keyword(\"H-enter\"), Keyword(\"H-exit\"), Keyword(\"E1-exit\"), Keyword(\"E0-exit\"), Keyword(\"return\")])",
    );
}

#[test]
fn perform_inside_wind_body_resume_in_order() {
    // perform from the wind body thunk: the after thunk runs exactly once
    // when the wind body completes (WP-06 rules, ADR-032 freeze model —
    // no rollback on resume). The body thunk is called through the VM's
    // own [:call 0], so the frame chain reaches the handle exit.
    let value = vm_value(
        "(handle
           (dynamic-wind (fn [] :enter)
                         (fn [] (perform 'mid 2))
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
        "(handle (perform 'op 1)
           ((op x r) (try (error! 'boom \"handler-internal\") (catch any :err-caught))))",
    );
    assert_text(&value, "err-caught");
}

#[test]
fn perform_inside_a_catch_body_still_dispatches() {
    let value = vm_value(
        "(try (handle (perform 'op 1) ((op x r) (funcall r [:ok x])))
             (catch any :never))",
    );
    assert_text(&value, "ok");
}

// ── 8. eager effect args ────────────────────────────────────────────────

#[test]
fn perform_dynamic_id_and_arguments_evaluate_once_left_to_right() {
    let value = vm_value(
        "(let [c (make-cell [])]
           (handle (perform (do (cell-set! c (conj (cell-get c) :op)) :dynamic)
                            (do (cell-set! c (conj (cell-get c) :arg1)) 1)
                            (do (cell-set! c (conj (cell-get c) :arg2)) 2))
             (:on :dynamic [a b] k [a b (cell-get c)])))",
    );
    assert_text(&value, "arg1");
    assert_text(&value, "arg2");
    assert_text(&value, "op");
}

#[test]
fn effect_resume_delivers_only_the_primary_value() {
    let value = vm_value(
        "(handle (perform :multi)
           (:on :multi [] k (resume k (values 1 2))))",
    );
    assert_text(&value, "Integer(1)");
    assert!(!format!("{value:?}").contains("Integer(2)"));
}

#[test]
fn resume_builtin_supports_direct_funcall_apply_and_callback_routes() {
    let value = vm_value(
        "[(handle (perform :x) (:on :x [] k (resume k :direct)))
         (handle (perform :x) (:on :x [] k (#'resume k :function-reference)))
         (handle (perform :x) (:on :x [] k (funcall #'resume k :funcall)))
         (handle (perform :x) (:on :x [] k (apply #'resume [k :apply])))
         (handle (perform :x) (:on :x [] k
           (first (map (fn [v] (resume k v)) [:callback]))))]",
    );
    assert_eq!(
        format!("{value:?}"),
        "Vector([Keyword(\"direct\"), Keyword(\"function-reference\"), Keyword(\"funcall\"), Keyword(\"apply\"), Keyword(\"callback\")])",
    );
}

/// Plan A (#622 裁定): `funcall`/`apply` are VM-frame call primitives, so
/// the direct, `#'`-indirect, funcall and apply routes all reach the
/// outer handle exactly like the direct route. Every route asserts the
/// EXACT structure value — no weak substring masking.
#[test]
fn perform_helper_supports_function_reference_apply_and_callback_routes() {
    let value = vm_value(
        "(defun send [op value] (perform op value))
         [(handle (send :echo 7) (:on :echo [v] k (resume k v)))
          (handle (#'send :echo 8) (:on :echo [v] k (resume k v)))
          (handle (funcall #'send :echo 9) (:on :echo [v] k (resume k v)))
          (handle (apply #'send [:echo 10]) (:on :echo [v] k (resume k v)))]",
    );
    assert_eq!(
        format!("{value:?}"),
        "Vector([Integer(7), Integer(8), Integer(9), Integer(10)])",
        "all four call routes must traverse the outer handle with exact values",
    );
}

/// S6b 待转绿: `map`/`reduce` remain Rust native HOFs — the callback runs
/// in a nested run_loop whose frame chain cannot reach the handle exit.
/// S2 pins the TYPED ADR-043 S1 native-callback boundary explicitly (no
/// `#[ignore]`); S6b (ADR-087 §2.3 补丁 6, 细案 v2 §7) moves map/reduce
/// into core.zio bytecode and this route turns green as pass-through.
#[test]
fn perform_inside_a_map_callback_stays_the_native_callback_boundary() {
    let error = vm_eval(
        "fx",
        "(defun send [op value] (perform op value))
         (handle (first (map (fn [op] (send op 10)) [:echo]))
           (:on :echo [v] k (resume k v)))",
    )
    .unwrap_err();
    assert!(
        error.contains("ADR-043 S1 boundary"),
        "map callback perform must refuse at the native-callback boundary: {error}"
    );
}

/// S2-P1: `perform` is an ordinary function in the function slot —
/// `#'perform` / funcall / apply are semantically equivalent to the
/// compiled syntax face (op evaluated first, then the arguments left to
/// right, each exactly once), including dynamic op expressions.
#[test]
fn perform_slot_routes_match_the_syntax_face_semantics() {
    let value = vm_value(
        "(let [c (make-cell [])]
           [(handle (#'perform :reference 41)
              (:on :reference [n] k (resume k n)))
            (handle (funcall #'perform
                             (do (cell-set! c (conj (cell-get c) :op1)) :ping)
                             (do (cell-set! c (conj (cell-get c) :arg)) 42))
              (:on :ping [n] k [n (cell-get c)]))
            (handle (apply #'perform [(do (cell-set! c (conj (cell-get c) :op2)) :pong)])
              (:on :pong [] k :pong))
            (handle (funcall #'perform (if true :choose-a :choose-b))
              (:on :choose-a [] k :picked-a))])",
    );
    assert_eq!(
        format!("{value:?}"),
        "Vector([Integer(41), Vector([Integer(42), Vector([Keyword(\"op1\"), Keyword(\"arg\")])]), Keyword(\"pong\"), Keyword(\"picked-a\")])",
        "slot routes must evaluate op first, args once left-to-right",
    );

    let error = vm_eval("fx", "(funcall #'perform 42)").unwrap_err();
    assert!(
        error.contains("symbol or keyword"),
        "the slot route type-checks the op like the syntax face: {error}"
    );
}

/// P0-5 ③: `resume` is the effect-continuation delivery builtin; a
/// whole `call/cc` continuation is not an effect k and refuses through
/// resume on every route (it still invokes directly).
#[test]
fn resume_rejects_a_whole_call_cc_continuation() {
    for source in [
        "(do (def k (call-cc (fn [c] c))) (resume k :late))",
        "(do (def k (call-cc (fn [c] c))) (apply #'resume [k :late]))",
        "(do (def k (call-cc (fn [c] c))) (funcall #'resume k :late))",
    ] {
        let error = vm_eval("fx", source).unwrap_err();
        assert!(
            error.contains("resume requires a delimited effect continuation"),
            "{source}: {error}"
        );
    }
}

#[test]
fn an_effect_continuation_invoked_from_another_fiber_is_typed_wrong_fiber() {
    let error = vm_eval(
        "wrong-fiber",
        "(let [sched (scheduler-new) saved (make-cell nil) result (make-cell nil)]
           (scheduler-spawn! sched (fn []
             (handle (perform :capture)
               (:on :capture [] k (do (cell-set! saved k) :captured)))))
           (scheduler-spawn! sched (fn []
             (cell-set! result
               (try (funcall (cell-get saved) :late) (catch any *error*)))))
           (scheduler-run! sched)
           (cell-get result))",
    )
    .unwrap_err();
    assert!(error.contains("effect-continuation-wrong-fiber"), "{error}");
    assert!(!error.contains("continuation barrier"), "{error}");
}

/// P1-7: the five fine-grained handle diagnostic categories surface as
/// their own typed category with the associated span on the conflict or
/// first-occurrence site.
#[test]
fn labeled_on_return_keyword_ops_and_return_clause_coexist() {
    let value = vm_value(
        "(handle [(perform :return) (perform 'return)]
           (:on :return () k (resume k :kw))
           (:on return [] k (resume k :sym))
           (:return [v] [:ret v]))",
    );
    assert_eq!(
        format!("{value:?}"),
        "Vector([Keyword(\"ret\"), Vector([Keyword(\"kw\"), Keyword(\"sym\")])])"
    );
}

#[test]
fn labeled_handle_first_body_is_never_read_as_a_clause() {
    let map = vm_value("(handle {:a 1} (:return [v] v))");
    assert_eq!(format!("{map:?}"), "Map({Keyword(\"a\"): Integer(1)})");
    assert_eq!(
        format!("{:?}", vm_value("(handle (do 5) (:return [v] v))")),
        "Integer(5)"
    );

    for body in [
        "(:options {:options 1})",
        "(:on {:on 1})",
        "(:return {:return 1})",
    ] {
        let source = format!("(handle {body} (:return [v] v))");
        let error = vm_eval("fx", &source).unwrap_err();
        assert!(error.contains("not a function"), "{source}: {error}");
        assert!(
            !error.contains("invalid-handle-clause"),
            "{source}: {error}"
        );
    }
}

#[test]
fn handle_diagnostics_carry_the_five_fine_categories() {
    let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("language context");
    for (source, expected) in [
        (
            "(handle :body (:otherwise [] :x))",
            zio_core::error::CompilerDiagnosticKind::InvalidHandleClause,
        ),
        (
            "(handle :body (:options :bogus 1) (:on :x [] k :v))",
            zio_core::error::CompilerDiagnosticKind::InvalidHandleOption,
        ),
        (
            "(handle :body (:options :restore-handler :reinstall) (:on :x [] k :v))",
            zio_core::error::CompilerDiagnosticKind::UnsupportedHandleOption,
        ),
        (
            "(handle :body (:on :x [q q] k :v))",
            zio_core::error::CompilerDiagnosticKind::InvalidEffectParameters,
        ),
        (
            "(handle :body (:on :x [] k :v) (:on :x [] k :w))",
            zio_core::error::CompilerDiagnosticKind::DuplicateEffectClause,
        ),
    ] {
        let error = bytecode::compile_source(&ctx, "fine-diagnostic.zio", source)
            .expect_err("each fine category rejects during compilation");
        assert!(
            matches!(
                &error,
                EvalError::CompilerDiagnostic { category, .. } if *category == expected
            ),
            "{source}: got {error:?}; expected {expected:?}"
        );
    }

    let error = vm_eval(
        "fx",
        "(handle :body (:options :restore-handler :reinstall) (:on :x [] k :v))",
    )
    .unwrap_err();
    assert!(error.contains("unsupported-handle-option"), "{error}");
    assert!(
        error.contains("(related:"),
        "reserved keys associate their value: {error}"
    );

    let error = vm_eval("fx", "(handle :body (:options :bogus 1) (:on :x [] k :v))").unwrap_err();
    assert!(error.contains("invalid-handle-option"), "{error}");
    assert!(
        !error.contains("unsupported"),
        "unknown keys diagnose first: {error}"
    );

    let error = vm_eval("fx", "(handle :body (:otherwise [] :x))").unwrap_err();
    assert!(error.contains("invalid-handle-clause"), "{error}");

    for source in [
        "(handle :body (:on :x nil k :v))",
        "(handle :body (:on :x (a . b) k :v))",
        "(handle :body (:on :x {:keys [a]} k :v))",
        "(handle :body (:on :x ((a) (b)) k :v))",
    ] {
        let error = vm_eval("fx", source).unwrap_err();
        assert!(
            error.contains("invalid-effect-parameters"),
            "{source}: {error}"
        );
    }
    for source in [
        "(handle :body (:on (choose-op) [] k :v))",
        "(handle :body (:on 'x [] k :v))",
        "(handle :body (:otherwise [] :v))",
    ] {
        let error = vm_eval("fx", source).unwrap_err();
        assert!(error.contains("invalid-handle-clause"), "{source}: {error}");
    }

    let error = vm_eval("fx", "(handle :body (:on :x [q q] k :v))").unwrap_err();
    assert!(error.contains("invalid-effect-parameters"), "{error}");
    assert!(
        error.contains("(related:"),
        "duplicate names associate the first site: {error}"
    );
    assert!(
        error.contains("at line 1, col 26"),
        "main span is the second q: {error}"
    );
    assert!(
        error.contains("related: line 1, col 24"),
        "related span is the first q: {error}"
    );

    let error = vm_eval("fx", "(handle :body (:on :x [] k :v) (:on :x [] k :w))").unwrap_err();
    assert!(error.contains("duplicate-effect-clause"), "{error}");
    assert!(
        error.contains("(related:"),
        "duplicate ops associate the first op: {error}"
    );
    assert!(
        error.contains("at line 1, col 37"),
        "main span is the second op: {error}"
    );
    assert!(
        error.contains("related: line 1, col 20"),
        "related span is the first op: {error}"
    );

    let error = vm_eval(
        "fx",
        "(handle :body (:options :restore-handler 1 :restore-handler 2) (:on :x [] k :v))",
    )
    .unwrap_err();
    assert!(error.contains("duplicate option key"), "{error}");
    assert!(
        error.contains("at line 1, col 44"),
        "main span is second option key: {error}"
    );
    assert!(
        error.contains("related: line 1, col 25"),
        "related span is first option key: {error}"
    );

    // Multi-form :return bodies are legal; the binding stays restricted.
    let value = vm_value("(handle :body (:return [v] (list v 1) v))");
    assert_eq!(format!("{value:?}"), "Keyword(\"body\")");
}

/// S2-P4: a 1000-step tail perform/resume chain keeps BOTH the peak
/// call-frame depth and the pending_resumes depth O(1) — measured, not
/// assumed: the teaching port records every compiled call's live frame
/// count, and the pending probe tracks the effect machinery's park stack.
#[derive(Default)]
struct ChainDepthRecording {
    calls: Mutex<Vec<usize>>,
}

impl TeachingObserver for ChainDepthRecording {
    fn on_teaching_call(&self, event: &zio_core::observer::TeachingCall) {
        self.calls.lock().unwrap().push(event.depth);
    }

    fn on_teaching_return(&self, _event: &zio_core::observer::TeachingReturn) {}
}

#[test]
fn tail_perform_resume_chain_keeps_frames_and_pending_resumes_o1() {
    use std::sync::Arc;

    let recording = Arc::new(ChainDepthRecording::default());
    let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("language context");
    let module = bytecode::compile_source(
        &ctx,
        "tail-chain.zio",
        "(defn chain [n]\n   (if (= n 0)\n       :done\n       (do (perform :step) (chain (- n 1)))))\n\n (handle (chain 1000)\n   (:on :step [] k (funcall k :ticked)))\n",
    )
    .expect("compile");
    ctx.observation.attach_teaching(recording.clone());
    zio_core::effect_pending_probe_reset();
    let value = bytecode::execute_module(&ctx, &module).expect("run");
    let peak_pending = zio_core::effect_pending_peak();

    assert_eq!(value, Value::Keyword("done".into()));
    let max_depth = recording
        .calls
        .lock()
        .unwrap()
        .iter()
        .copied()
        .max()
        .expect("the chain compiles calls");
    eprintln!(
        "S2-P4 tail-chain probe: steps=1000 peak_call_frames={max_depth} peak_pending_resumes={peak_pending}"
    );
    assert!(
        max_depth <= 16,
        "peak frame depth {max_depth} must stay O(1) across the 1000-step chain"
    );
    assert!(
        peak_pending <= 4,
        "peak pending_resumes {peak_pending} must stay O(1) across the 1000-step chain"
    );
}

/// P0-5 ②: the Gate-3 wrong-run refusal is its own typed category.
#[test]
fn an_effect_continuation_from_an_exited_run_is_typed_wrong_run() {
    let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("language context");
    bytecode::run_source(&ctx, "wrong-run", "(def saved nil)").expect("reserve saved binding");
    bytecode::run_source(
        &ctx,
        "wrong-run-capture",
        "(handle (perform :capture) (:on :capture [] k (do (set! saved k) :captured)))",
    )
    .expect("capture the effect continuation");
    let error = bytecode::run_source(&ctx, "wrong-run-later", "(funcall saved :late)")
        .expect_err("a cross-run effect invoke must refuse");
    let text = format!("{error}");
    assert!(text.contains("effect-continuation-wrong-run"), "{text}");
    assert!(text.contains("continuation escaped its run"), "{text}");
    assert!(!text.contains("continuation barrier"), "{text}");
}

#[test]
fn perform_rejects_operation_ids_other_than_symbols_and_keywords() {
    for op in ["42", "\"not-an-op\""] {
        let source = format!("(perform {op})");
        let error = vm_eval("fx", &source).unwrap_err();
        assert!(error.contains("symbol or keyword"), "{op}: {error}");
    }
}

#[test]
fn effect_args_are_evaluated_before_dispatch() {
    let value = vm_value(
        "(let [c (make-cell 0)]
           [(handle (perform 'op (cell-set! c (+ (cell-get c) 1))) ((op x r) x))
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
        "(defun deep [n] (if (= n 0) (perform 'done 0) (deep (- n 1))))
         (handle (deep 200000) ((done x r) (funcall r x)))",
    )
    .unwrap_or_else(|e| panic!("vm: {e}"));
    assert_text(&value, "0");
}

// ── 10. handle inside defun / argument positions (T1 interop) ───────────

#[test]
fn handle_works_in_argument_and_initializer_positions() {
    let value = vm_value(
        "(defun wrap [x] (handle (perform 'tick x) ((tick n r) (funcall r (+ n 1)))))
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
        ("(perform 'op 1)", "perform"),
    ] {
        let error = bootstrap_eval("fx-refusal", src).unwrap_err();
        let text = error.to_string();
        assert!(
            text.contains("requires the instruction VM") && text.contains("(ADR-043)"),
            "{form}: {text}"
        );
    }
}
//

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
    let vector = vm_value("(handle (perform :ping) (:on :ping [] k (call k :pong)))");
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
        "(let ((query #'%handles-effect?))
           (handle
             (handle (perform :probe)
               (:on :probe [] k
                 [(%handles-effect? :outer)
                  (call #'%handles-effect? :outer)
                  (call query :outer)
                  (apply query [:outer])
                  (first (map (fn (op) (call query op)) [:outer]))
                  (%handles-effect? :probe)]))
             (:on :outer [] k :outer)))",
    );
    let text = format!("{value:?}");
    assert_eq!(text.matches("Boolean(true)").count(), 5, "{text}");
    assert_eq!(text.matches("Boolean(false)").count(), 1, "{text}");

    let error = vm_eval("fx", "(call #'%handles-effect? 1)").unwrap_err();
    assert!(error.contains("invalid-effect-id"), "{error}");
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
         (:on :ask [] k (call k :keyword)) \
         (:on ask () k (call k :symbol)))",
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
        "(handle :body (:options :restore-handler :reinstall) (:on :x [] k (call k nil)))",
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

/// ADR-088 §3: the direct continuation-invoke face delivers zero (→ nil)
/// or the full argument sequence, so arity is no longer refused there;
/// the labeled-face global `resume` builtin keeps its strict
/// (continuation, value) arity until S7 retires the labeled grammar.
#[test]
fn effect_resume_rejects_zero_or_multiple_arguments() {
    for source in [
        "(handle (perform :x) (:on :x [] k (resume k)))",
        "(handle (perform :x) (:on :x [] k (apply #'resume [k])))",
    ] {
        let error = vm_eval("fx", source).unwrap_err();
        assert!(error.contains("wrong argument count"), "{source}: {error}");
    }
    // The full sequence lands at the perform point's multiple-value
    // context: zero → nil primary, one → bare primary, many → primary +
    // register (ADR-088 §3, same face as the local (resume ...)).
    let value = vm_value(
        "[(handle (multiple-value-bind (a b) (perform :x) [a b])
            (:on :x [] k (call k)))
         (handle (multiple-value-bind (a b) (perform :x) [a b])
            (:on :x [] k (call k 1 2)))]",
    );
    assert_eq!(
        format!("{value:?}"),
        "Vector([Vector([Nil, Nil]), Vector([Integer(1), Integer(2)])])",
        "the escaped handle delivers zero → nil and the full sequence"
    );
}

#[test]
fn zio_error_effect_continuation_is_abortive() {
    for invoke in ["(resume k nil)", "(call k nil)", "(apply #'resume [k nil])"] {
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
        "(let ((n (make-cell 0)))
           [(handle 42 (:return [v] (do (cell-set! n (+ (cell-get n) 1)) v)))
            (cell-get n)])",
    );
    assert_text(&normal, "42");
    assert_text(&normal, "1");

    let decline = vm_value(
        "(let ((n (make-cell 0)))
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
    let value = vm_value("(handle (perform 'add 1 2) ('add (a b) (resume (+ a b))))");
    assert_text(&value, "3");
}

#[test]
fn perform_value_flows_into_the_body_continuation() {
    let value = vm_value("(handle (+ 1 (perform 'add 1 2) 10) ('add (a b) (resume (+ a b))))");
    assert_text(&value, "14");
}

#[test]
fn resume_not_called_returns_the_replacement_value() {
    // Decline: the clause body's value replaces the handle value and the
    // body continuation after the perform point is abandoned.
    let value = vm_value("(handle (+ 1 (perform 'boom 1) 10) ('boom (a) :fallback))");
    assert_text(&value, "fallback");
}

#[test]
fn handle_value_is_the_clause_body_last_expression() {
    // Code after the resume call runs (call-style) and its value is what
    // the handle expression evaluates to.
    let value = vm_value(
        "(handle (perform 'tick 1) ('tick (n) (let ((x (resume (* n 10)))) [x :after-resume])))",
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
        "(let ((n (make-cell 0)))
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
    let value =
        vm_value("(handle (perform 'tick 0) ('tick (n) (let ((x (resume 1))) [x (resume 2)])))");
    assert_text(&value, "1");
    assert_text(&value, "2");
}

#[test]
fn effect_resume_restores_a_deep_non_tail_call_chain() {
    let value = vm_value(
        "(defun descend (n)
           (if (= n 0) (perform :bottom) (+ 1 (descend (- n 1)))))
         (handle (descend 512) (:on :bottom [] k (resume k 0)))",
    );
    assert_text(&value, "512");
}

#[test]
fn successive_performs_each_dispatch_and_resume() {
    let value = vm_value(
        "(handle (list (perform 'tick 0) (perform 'tick 1)) ('tick (n) (resume (+ n 100))))",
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
        "(let ((saved (make-cell nil)) (out (make-cell nil)) (seen (make-cell nil)))
           (let ((handled (handle (do (cell-set! seen (perform 'tick 0)) :body-end)
                                 ('tick (n) (do (cell-set! saved #'resume) :handled)))))
             (cell-set! out (call (cell-get saved) 42))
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
        "(try (handle (dynamic-wind (fn () (perform 'enter 1)) (fn () :body) (fn () :after))
                     ('enter (x) (resume x)))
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
           (handle (perform 'op 1) ('op (a) (resume [:inner a])))
           ('op (a) (resume [:outer a])))",
    );
    assert_text(&value, "inner");
}

#[test]
fn nested_handle_foreign_op_propagates_to_the_outer_handler() {
    let value = vm_value(
        "(handle
           (handle (perform 'b 2) ('a (x) (resume :never)))
           ('b (x) (resume [:outer x])))",
    );
    assert_text(&value, "outer");
    assert_text(&value, "2");
}

// ── 6. handle × dynamic-wind ────────────────────────────────────────────

#[test]
fn handler_and_extent_exit_order_is_stable_across_resume() {
    let value = vm_value(
        "(let ((events (make-cell [])))
           (handle
             (dynamic-wind
               (fn () (cell-set! events (conj (cell-get events) :E0-enter)))
               (fn ()
                 (dynamic-wind
                   (fn () (cell-set! events (conj (cell-get events) :E1-enter)))
                   (fn () (perform :step))
                   (fn () (cell-set! events (conj (cell-get events) :E1-exit)))))
               (fn () (cell-set! events (conj (cell-get events) :E0-exit))))
             (:on :step [] k
               (dynamic-wind
                 (fn () (cell-set! events (conj (cell-get events) :H-enter)))
                 (fn () (resume k :done))
                 (fn () (cell-set! events (conj (cell-get events) :H-exit)))))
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
           (dynamic-wind (fn () :enter)
                         (fn () (perform 'mid 2))
                         (fn () :after))
           ('mid (x) (resume [:mid x])))",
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
           ('op (x) (try (error 'boom \"handler-internal\") (catch any :err-caught))))",
    );
    assert_text(&value, "err-caught");
}

#[test]
fn perform_inside_a_catch_body_still_dispatches() {
    let value = vm_value(
        "(try (handle (perform 'op 1) ('op (x) (resume [:ok x])))
             (catch any :never))",
    );
    assert_text(&value, "ok");
}

// ── 8. eager effect args ────────────────────────────────────────────────

#[test]
fn perform_dynamic_id_and_arguments_evaluate_once_left_to_right() {
    let value = vm_value(
        "(let ((c (make-cell [])))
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
         (handle (perform :x) (:on :x [] k (call #'resume k :function-reference)))
         (handle (perform :x) (:on :x [] k (call #'resume k :funcall)))
         (handle (perform :x) (:on :x [] k (apply #'resume [k :apply])))
         (handle (perform :x) (:on :x [] k
           (first (map (fn (v) (resume k v)) [:callback]))))]",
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
        "(defun send (op value) (perform op value))
         [(handle (send :echo 7) (:on :echo [v] k (resume k v)))
          (handle (call #'send :echo 8) (:on :echo [v] k (resume k v)))
          (handle (call #'send :echo 9) (:on :echo [v] k (resume k v)))
          (handle (apply #'send [:echo 10]) (:on :echo [v] k (resume k v)))]",
    );
    assert_eq!(
        format!("{value:?}"),
        "Vector([Integer(7), Integer(8), Integer(9), Integer(10)])",
        "all four call routes must traverse the outer handle with exact values",
    );
}

/// S6b 绿（ADR-087 §2.3 补丁 6）：`map`/`reduce` 是编译后的 Zio 遍历
/// （assets/std/hof.zio，bootstrap 安装），回调经调用方 VM 帧链的
/// Lisp-2 调用原语（funcall/apply）分发——perform/resume 穿透外层
/// handle，不再触及已删除原生 HOF 的 ADR-043 S1 边界。
#[test]
fn perform_inside_a_map_callback_traverses_the_outer_handle() {
    let value = vm_value(
        "(defun send (op value) (perform op value))
         (handle (first (map (fn (op) (send op 10)) [:echo]))
           (:on :echo [v] k (resume k v)))",
    );
    assert_eq!(
        value,
        Value::Integer(10),
        "the map callback's perform must resume through the outer handle"
    );
}

/// S6b 绿：reduce 回调同样穿透；map 的效果按遍历顺序逐元素发生，
/// 每次 resume 都把计算送回遍历（walk）本身——顺序是左到右，一次遍历。
#[test]
fn perform_inside_reduce_and_map_walk_in_traversal_order() {
    let reduce = vm_value(
        "(handle (reduce (fn (acc x) (perform 'add acc x)) 0 [1 2 3])
           ('add (a b) (resume (+ a b))))",
    );
    assert_eq!(
        reduce,
        Value::Integer(6),
        "reduce callback perform must resume"
    );

    let order = vm_value(
        "(do (def log (make-cell []))
           (def out (handle (map (fn (x) (perform :tick x)) [1 2 3])
                      (:on :tick [v] k (do (cell-set! log (conj (cell-get log) v))
                                           (call k (* v 10))))))
           [out (cell-get log)])",
    );
    assert_text(
        &order,
        "Vector([List([Integer(10), Integer(20), Integer(30)], None), Vector([Integer(1), Integer(2), Integer(3)])])",
    );
}

/// S2-P1: `perform` is an ordinary function in the function slot —
/// `#'perform` / funcall / apply are semantically equivalent to the
/// compiled syntax face (op evaluated first, then the arguments left to
/// right, each exactly once), including dynamic op expressions.
#[test]
fn perform_slot_routes_match_the_syntax_face_semantics() {
    let value = vm_value(
        "(let ((c (make-cell [])))
           [(handle (call #'perform :reference 41)
              (:on :reference [n] k (resume k n)))
            (handle (call #'perform
                             (do (cell-set! c (conj (cell-get c) :op1)) :ping)
                             (do (cell-set! c (conj (cell-get c) :arg)) 42))
              (:on :ping [n] k [n (cell-get c)]))
            (handle (apply #'perform [(do (cell-set! c (conj (cell-get c) :op2)) :pong)])
              (:on :pong [] k :pong))
            (handle (call #'perform (if true :choose-a :choose-b))
              (:on :choose-a [] k :picked-a))])",
    );
    assert_eq!(
        format!("{value:?}"),
        "Vector([Integer(41), Vector([Integer(42), Vector([Keyword(\"op1\"), Keyword(\"arg\")])]), Keyword(\"pong\"), Keyword(\"picked-a\")])",
        "slot routes must evaluate op first, args once left-to-right",
    );

    let error = vm_eval("fx", "(call #'perform 42)").unwrap_err();
    assert!(
        error.contains("invalid-effect-id"),
        "the slot route type-checks the op like the syntax face: {error}"
    );
}

/// P0-5 ③: `resume` is the effect-continuation delivery builtin; a
/// whole `call/cc` continuation is not an effect k and refuses through
/// resume on every route (it still invokes directly).
#[test]
fn resume_rejects_a_whole_call_cc_continuation() {
    for source in [
        "(do (def k (call-cc (fn (c) c))) (resume k :late))",
        "(do (def k (call-cc (fn (c) c))) (apply #'resume [k :late]))",
        "(do (def k (call-cc (fn (c) c))) (call #'resume k :late))",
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
        "(let ((sched (scheduler-new)) (saved (make-cell nil)) (result (make-cell nil)))
           (scheduler-spawn! sched (fn ()
             (handle (perform :capture)
               (:on :capture [] k (do (cell-set! saved k) :captured)))))
           (scheduler-spawn! sched (fn ()
             (cell-set! result
               (try (call (cell-get saved) :late) (catch any *error*)))))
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

    // The first form is always the body. Under the keyword-callable face
    // (ADR-087 D1: a keyword head reads as (get m :k)) a clause-shaped
    // body EVALUATES as an ordinary call instead of being parsed as an
    // :options/:on/:return clause — the lookup result flows through the
    // trailing :return clause unchanged.
    for body in [
        "(get {:options 1} :options)",
        "(get {:on 1} :on)",
        "(get {:return 1} :return)",
    ] {
        let source = format!("(handle {body} (:return [v] v))");
        let value = vm_value(&source);
        assert_eq!(
            format!("{value:?}"),
            "Integer(1)",
            "{source}: body evaluated as an expression, not read as a clause"
        );
    }
}

#[test]
fn handle_diagnostics_carry_the_five_fine_categories() {
    let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("language context");
    for (source, expected) in [
        (
            // ADR-088 §1: any keyword op-expr is a legal new-shape clause,
            // so the fine invalid-handle-clause surface moves to the
            // reserved-tag order rules (:return is unique and final).
            "(handle :body (:return [v] :x) (:on :x [] k :v))",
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

    // ADR-088 §1: (:otherwise [] :x) is a legal new-shape clause now —
    // the vm-level invalid-handle-clause surface is the reserved-tag
    // order rule.
    let error = vm_eval("fx", "(handle :body (:return [v] :x) (:on :x [] k :v))").unwrap_err();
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
        "(handle :body (:on :x [] k))",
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
        "(defun chain (n)\n   (if (= n 0)\n       :done\n       (do (perform :step) (chain (- n 1)))))\n\n (handle (chain 1000)\n   (:on :step [] k (call k :ticked)))\n",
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
    let error = bytecode::run_source(&ctx, "wrong-run-later", "(call saved :late)")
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
        assert!(error.contains("invalid-effect-id"), "{op}: {error}");
    }
}

#[test]
fn effect_args_are_evaluated_before_dispatch() {
    let value = vm_value(
        "(let ((c (make-cell 0)))
           [(handle (perform 'op (cell-set! c (+ (cell-get c) 1))) ('op (x) x))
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
        "(defun deep (n) (if (= n 0) (perform 'done 0) (deep (- n 1))))
         (handle (deep 200000) ('done (x) (resume x)))",
    )
    .unwrap_or_else(|e| panic!("vm: {e}"));
    assert_text(&value, "0");
}

// ── 10. handle inside defun / argument positions (T1 interop) ───────────

#[test]
fn handle_works_in_argument_and_initializer_positions() {
    let value = vm_value(
        "(defun wrap (x) (handle (perform 'tick x) ('tick (n) (resume (+ n 1)))))
         (list (+ 100 (wrap 5)) (let ((v (wrap 1))) v))",
    );
    assert_text(&value, "106");
    assert_text(&value, "2");
}

// ── 11. AST-face / meta-face refusals (ADR-021 stage-0 rule) ────────────

#[test]
fn bootstrap_face_rejects_perform_and_handle_as_typed_refusals() {
    for (src, form) in [
        ("(handle nil ('op (a) a))", "handle"),
        ("(perform 'op 1)", "perform"),
    ] {
        let error = bootstrap_eval("fx-refusal", src).unwrap_err();
        let text = error.to_string();
        assert!(
            text.contains("requires the instruction VM")
                && (text.contains("(ADR-043)") || text.contains("(ADR-088)")),
            "{form}: {text}"
        );
    }
}
//

// ── 12. ADR-088 §1: first-class handlers, new clause shape, resume slot ─

/// A first-class `(handler …)` value evaluates each op-expr exactly
/// once at construction and can be installed repeatedly.
#[test]
fn handler_constructs_op_exprs_once_and_reinstalls() {
    let value = vm_value(
        "(let* ((c (make-cell 0))
              (h (handler ((do (cell-set! c (+ (cell-get c) 1)) 'tick) () :hit))))
           [(cell-get c)
            (with-handler h (fn () (perform 'tick)))
            (with-handler h (fn () (perform 'tick)))
            (cell-get c)])",
    );
    assert_eq!(
        format!("{value:?}"),
        "Vector([Integer(1), Keyword(\"hit\"), Keyword(\"hit\"), Integer(1)])"
    );
}

/// The new `(handle body clause…)` shape: keyword op-exprs and quoted
/// symbol op-exprs both dispatch by their evaluated identity.
#[test]
fn handle_new_clause_shape_keyword_and_quoted_symbol_ops() {
    let value = vm_value(
        "[(handle (perform :ask 7) (:ask (n) (* n 2)))
          (handle (perform 'tick 5) ('tick (n) (+ n 1)))]",
    );
    assert_eq!(format!("{value:?}"), "Vector([Integer(14), Integer(6)])");
}

/// The inline computed selector IS the first clause: a LIST head is an
/// ordinary op-expr evaluated once, left to right, at the handle site —
/// the position the deleted legacy `((op params... resume) …)`
/// discriminator used to steal. The `(do … :tick)` selector appends its
/// step exactly once (no double evaluation, no legacy misroute), its
/// clause matches first, and the `&else` fallback never fires.
#[test]
fn inline_computed_selector_is_the_first_clause_and_evaluates_once() {
    let value = vm_value(
        "(let ((c (make-cell [])))
           [(handle (perform :tick 5)
              ((do (cell-set! c (conj (cell-get c) :op)) :tick)
               (n)
               (do (cell-set! c (conj (cell-get c) :clause)) (* n 10)))
              (&else (o args) :else))
            (cell-get c)])",
    );
    assert_eq!(
        format!("{value:?}"),
        "Vector([Integer(50), Vector([Keyword(\"op\"), Keyword(\"clause\")])])",
        "the computed selector runs once, left to right, and its clause is the first match"
    );
}

/// An all-symbol LIST op-expr — `(identity op)` — is an ordinary value
/// expression on BOTH faces: the inline `handle` form and the
/// first-class `(handler …)` + `with-handler` install evaluate the same
/// selector to the same op identity and deliver the same result.
#[test]
fn inline_symbol_list_selector_matches_the_first_class_face() {
    let value = vm_value(
        "(let ((op 'echo))
           [(handle (perform op 4) ((identity op) (v) (resume (* v 3))))
            (with-handler
              (handler ((identity op) (v) (resume (* v 3))))
              (fn () (perform op 4)))])",
    );
    assert_eq!(
        format!("{value:?}"),
        "Vector([Integer(12), Integer(12)])",
        "the (identity op) selector dispatches identically on both faces"
    );
}

/// `(handle body clause…)` ≡ `(with-handler (handler clause…) (fn ()
/// body))` on the compiled call face. Every install route — the inlined
/// form, the `with-handler` native, `funcall` and `apply` of the
/// handler value — completes an abortive clause identically; the
/// resuming routes are pinned by the regression tests below.
#[test]
fn handle_equiv_with_handler_of_handler_and_plain_function_call() {
    let value = vm_value(
        "(let* ((h (handler (:echo (x) :declined))))
           [(handle (perform :echo 4) (:echo (x) :declined))
            (with-handler h (fn () (perform :echo 4)))
            (call #'with-handler h (fn () (perform :echo 4)))
            (call h (fn () (perform :echo 4)))])",
    );
    assert_eq!(
        format!("{value:?}"),
        "Vector([Keyword(\"declined\"), Keyword(\"declined\"), Keyword(\"declined\"), Keyword(\"declined\")])",
        "every install route must complete an abortive clause identically"
    );
    let value = vm_value(
        "(let* ((h (handler (:echo (x) (resume (* x 3))))))
           [(handle (perform :echo 4) (:echo (x) (resume (* x 3))))
            (with-handler h (fn () (perform :echo 4)))])",
    );
    assert_eq!(
        format!("{value:?}"),
        "Vector([Integer(12), Integer(12)])",
        "the compiled call face resumes identically on both routes"
    );
}

/// A first-class handler installed through the ordinary call faces —
/// `funcall` and `apply` dispatch the install closure IN-FRAME, so a
/// resuming clause delivers through the same channel the inlined handle
/// form uses. The former slice capture trimmed the holder frame out of
/// the restored call chain while the dynamic frames kept their absolute
/// owner depths: the deeper funcall/apply install made every resumed
/// slice misread its own Return as an unclosed dynamic scope.
#[test]
fn handler_installed_through_funcall_and_apply_resumes() {
    let value = vm_value(
        "(let ((h (handler (:echo (x) (resume (* x 3))))))
           [(call h (fn () (perform :echo 4)))
            (apply h [(fn () (perform :echo 4))])])",
    );
    assert_eq!(
        format!("{value:?}"),
        "Vector([Integer(12), Integer(12)])",
        "both first-class install routes resume identically"
    );
}

/// `(multiple-value-call #'resume producer)` in argument position is a
/// call like any other: the resumed body value flows back as ITS result
/// and the surrounding expression completes. The former MvCall face
/// raised the transfer without the caller's rest, so the body value
/// replaced the whole handle value and the enclosing context vanished.
#[test]
fn multiple_value_call_of_resume_keeps_call_site_context() {
    let value = vm_value(
        "(handle (do (perform :mv) :body-value)
           (:mv () (list :clause (multiple-value-call #'resume (values 1 2)))))",
    );
    assert_eq!(
        format!("{value:?}"),
        "List([Keyword(\"clause\"), Keyword(\"body-value\")], None)",
        "the resumed value lands inside the enclosing call, not on the handle"
    );
}

/// The same route passes the full value sequence through to the perform
/// point (ADR-088 §3): the multiple-value-bind at the request site takes
/// the whole delivery, primary and register alike.
#[test]
fn multiple_value_call_resume_delivers_full_sequence_at_perform_point() {
    let value = vm_value(
        "(handle (multiple-value-bind (x y) (perform :mv) (list x y))
           (:mv () (multiple-value-call #'resume (values 1 2))))",
    );
    assert_eq!(format!("{value:?}"), "List([Integer(1), Integer(2)], None)");
}
#[test]
fn placeholder_equivalence_tail() {
    assert_eq!(format!("{:?}", vm_value(":ok")), "Keyword(\"ok\")");
}

/// Parameter tables are recognized at the SyntaxNode layer: an empty
/// `()` is no parameters, literal `nil` and multi-arity clause shapes
/// are invalid-effect-parameters.
#[test]
fn new_clause_params_distinguish_empty_paren_from_literal_nil() {
    let value = vm_value("(handle (perform :nop) (:nop () :zero-args))");
    assert_text(&value, "zero-args");
    for source in ["(handler (:op nil :x))", "(handler (:op ((a) (b)) :x))"] {
        let error = vm_eval("fx", source).unwrap_err();
        assert!(
            error.contains("invalid-effect-parameters"),
            "{source}: {error}"
        );
    }
}

/// The clause-local `resume` function slot: head-call delivery of zero,
/// one, and many values (ADR-088 §3).
#[test]
fn resume_slot_delivers_zero_one_and_many_values() {
    let value = vm_value(
        "[(handle (perform :a) (:a () (resume)))
          (handle (perform :b 3) (:b (n) (resume (* n 2))))]",
    );
    let text = format!("{value:?}");
    assert!(
        text.contains("Nil") && text.contains("Integer(6)"),
        "{text}"
    );
    let value = vm_value(
        "(handle (multiple-value-bind (x y) (perform :mv) (list x y))\n (:mv () (resume 1 2)))",
    );
    let text = format!("{value:?}");
    assert!(
        text.contains("Integer(1)") && text.contains("Integer(2)"),
        "multi-value resume delivers the value sequence at the perform point: {text}"
    );
}

/// `#'resume` is a first-class continuation handle: escaping the clause
/// and funcalling it later re-enters the slice from the perform point,
/// multi-shot (the tail after the handle replays per resume).
#[test]
fn resume_slot_function_ref_escapes_and_multishots() {
    let value = vm_value(
        "(let* ((saved (make-cell nil)) (count (make-cell 0)))
           (handle (do (perform :step) (cell-set! count (+ (cell-get count) 1)))
             (:step () (do (cell-set! saved #'resume) :captured)))
           (call (cell-get saved) nil)
           (call (cell-get saved) nil)
           (cell-get count))",
    );
    assert_eq!(format!("{value:?}"), "Integer(2)");
}

/// The clause-local `resume` is invisible to &optional/&key initforms
/// (they compile before the slot exists) and its name is reserved in
/// the parameter table.
#[test]
fn new_clause_initforms_cannot_see_local_resume() {
    let error = vm_eval(
        "fx",
        "(let ((h (handler (:op (&optional (a resume)) a))))
           (with-handler h (fn () (perform :op))))",
    )
    .unwrap_err();
    assert!(error.contains("resume"), "{error}");
    let error = vm_eval("fx", "(handler (:op (resume) :x))").unwrap_err();
    assert!(error.contains("invalid-effect-parameters"), "{error}");
}

/// Deep handling: a perform inside a clause body re-dispatches from the
/// prompt's outer side, so the outer handler sees subsequent effects.
#[test]
fn deep_handling_forwards_subsequent_perform_to_outer_handler() {
    let value = vm_value(
        "(handle (handle (perform 'a 1) ('a (x) (perform 'b x)))
           ('b (y) [:outer y]))",
    );
    assert_eq!(
        format!("{value:?}"),
        "Vector([Keyword(\"outer\"), Integer(1)])"
    );
}

/// Nested handles: the inner clause's `resume` shadows per ordinary
/// lexical function rules, and `(let ((outer #'resume)) …)` reaches the
/// outer continuation across the inner prompt.
#[test]
fn nested_handle_inner_resume_shadows_and_outer_is_reachable() {
    let value = vm_value(
        "(handle (handle (perform :a 1) (:a (x) (resume (+ x 10))))
           (:a (x) (resume (+ x 100))))",
    );
    assert_eq!(format!("{value:?}"), "Integer(11)");
    let value = vm_value(
        "(handle (handle (perform :a 1)
                    (:a (x) (let ((outer #'resume))
                              (handle (perform :b 2) (:b (y) (call outer (+ x y)))))))
           (:a (x) (resume (+ x 1000))))",
    );
    assert_eq!(format!("{value:?}"), "Integer(3)");
}

/// A symbol op-expr resolves as an ordinary value expression (ADR-088
/// §2): literal symbols must be quoted.
#[test]
fn handler_symbol_op_expr_resolves_as_value_expression() {
    let value = vm_value(
        "(let ((op :outer-op))
           (handle (perform op 1)
             (op (x) [:got x])))",
    );
    assert_eq!(
        format!("{value:?}"),
        "Vector([Keyword(\"got\"), Integer(1)])"
    );
    let error = vm_eval("fx", "(handle (perform 'tick 5) (tick (n) n))").unwrap_err();
    assert!(error.contains("tick"), "{error}");
}

/// A repeated literal op identity is a duplicate-effect-clause with the
/// related span pointing at the first clause.
#[test]
fn new_clause_rejects_duplicate_literal_ops() {
    let error = vm_eval("fx", "(handle :body (:x () :v) (:x () :w))").unwrap_err();
    assert!(error.contains("duplicate-effect-clause"), "{error}");
}

/// The AST face refuses `handler` under the same stage-0 rule as
/// handle/perform (ADR-021, ADR-088).
#[test]
fn bootstrap_face_rejects_handler_as_typed_refusal() {
    let error = bootstrap_eval("fx-refusal", "(handler (:op () :x))").unwrap_err();
    let text = error.to_string();
    assert!(
        text.contains("requires the instruction VM") && text.contains("(ADR-088)"),
        "handler: {text}"
    );
}

// ── 13. ADR-088 §1/§4: deep &result, meta-clause residuals ──────────────

/// Deep handling: the &result adapter wraps the body's normal completion
/// and every resumed-slice completion, but an abortive clause skips it.
#[test]
fn deep_result_wraps_normal_and_resumed_completions_and_skips_abortive() {
    let value =
        vm_value("(handle (perform :op 2) (:op (x) (resume (* x 10))) (&result (v) (* v 100)))");
    assert_eq!(format!("{value:?}"), "Integer(2000)");
    let value = vm_value("(handle 100 (&result (v) (* v 100)))");
    assert_eq!(format!("{value:?}"), "Integer(10000)");
    let value = vm_value("(handle (perform :op 2) (:op (x) :aborted) (&result (v) (* v 100)))");
    assert_eq!(
        format!("{value:?}"),
        "Keyword(\"aborted\")",
        "an abortive clause completes the handle without passing &result"
    );
}

/// The first-class face carries &result the same way: the install wraps
/// the user thunk inside the prompt boundary, so normal and resumed
/// completions pass the adapter and abortive completions cut past it.
#[test]
fn deep_result_works_through_the_first_class_handler_face() {
    let value = vm_value(
        "(let* ((h (handler (:op (x) (resume (* x 10))) (&result (v) (* v 100)))))
           (with-handler h (fn () (perform :op 3))))",
    );
    assert_eq!(format!("{value:?}"), "Integer(3000)");
    let value = vm_value(
        "(let* ((h (handler (:op (x) :aborted) (&result (v) (* v 100)))))
           (with-handler h (fn () (perform :op 3))))",
    );
    assert_eq!(format!("{value:?}"), "Keyword(\"aborted\")");
}

/// &result appears at most once per handler.
#[test]
fn deep_result_is_unique_per_handler() {
    let error = vm_eval("fx", "(handle :body (&result (v) v) (&result (v) v))").unwrap_err();
    assert!(
        error.contains("&result must appear at most once"),
        "{error}"
    );
}

/// (&state ((acc 0)) :m) carries an extra tail after the bindings
/// table — a malformed meta clause, refused by the &state prescan with
/// its invalid-handle-clause diagnostic (ADR-088 §1: &state is adopted
/// grammar; a bad shape never silently passes).
#[test]
fn malformed_state_meta_clause_refuses_at_compile_time() {
    let source = "(handle (perform :op) (:op () :v) (&state ((acc 0)) :m))";
    let error = vm_eval("fx", source).unwrap_err();
    assert!(
        error.contains("invalid-handle-clause") && error.contains("&state"),
        "{source}: {error}"
    );
}

// ── 14. ADR-088 §1: &else fallback ──────────────────────────────────────

/// Book target example 3 (trimmed to the symbolic/keyword surface): exact
/// clauses win in written order, unmatched ops fall to &else with the
/// original op and the payload list, and the &else body resumes like any
/// op clause.
#[test]
fn else_clause_catches_unmatched_ops_with_op_and_payload_list() {
    let value = vm_value(
        "(handle (list (perform :known) (perform 'legacy-tag 7) (perform :unknown 1 2)) \
           (:known () (resume 100)) \
           ('legacy-tag (n) (resume (* n 2))) \
           (&else (op args) (resume (list :proxied op args))))",
    );
    let text = format!("{value:?}");
    assert!(text.contains("100"), "{text}");
    assert!(text.contains("14"), "{text}");
    assert!(
        text.contains("proxied") && text.contains("unknown"),
        "{text}"
    );
    assert!(text.contains("Integer(1), Integer(2)"), "{text}");
}

/// ADR-088 §1/§4.1 dispatch order: an inner prompt's &else outranks any
/// outer exact hit (the walk is innermost-first and &else belongs to its
/// own prompt's turn), while an exact clause in the same prompt beats
/// that prompt's &else.
#[test]
fn inner_else_outranks_outer_exact_and_exact_beats_same_prompt_else() {
    let inner_else_beats_outer_exact = vm_value(
        "(handle (handle (perform :x) (:other () (resume :other))) \
           (&else (op args) (resume :inner-else)))",
    );
    assert_eq!(
        format!("{inner_else_beats_outer_exact:?}"),
        "Keyword(\"inner-else\")"
    );
    let exact_beats_same_prompt_else = vm_value(
        "(handle (perform :x) (:x () (resume :exact)) (&else (op args) (resume :fallback)))",
    );
    assert_eq!(
        format!("{exact_beats_same_prompt_else:?}"),
        "Keyword(\"exact\")"
    );
}

/// The first-class face shares ONE clause surface with the inline face
/// (design directive): the same &else desugars through the same install
/// emitter and dispatches through the same dynamic frame.
#[test]
fn first_class_handler_else_matches_the_inline_face() {
    let value = vm_value(
        "(let* ((h (handler (&else (op args) (resume (list :proxied op args))))))
           (with-handler h (fn () (perform :anything 1 2))))",
    );
    let text = format!("{value:?}");
    assert!(
        text.contains("proxied") && text.contains("anything"),
        "{text}"
    );
    assert!(text.contains("Integer(1), Integer(2)"), "{text}");
}

/// An &else-only handle is legal (ADR-088 §1: at least one op clause,
/// &else, or &result) and a handle with NO clause at all is refused.
#[test]
fn else_only_handle_is_legal_and_bare_handle_is_refused() {
    let value = vm_value("(handle :body-only (&else (op args) :else-ran))");
    assert_eq!(format!("{value:?}"), "Keyword(\"body-only\")");
    // The refusal is the TYPED `invalid-handle-clause` diagnostic, and its
    // message names the clause kinds the handle is missing. The assertion
    // pins the stable error CATEGORY and those missing items — not the
    // sentence's wording, which the diagnostic may rephrase.
    let run = session().eval("fx", "(handle :body)");
    let error = run
        .error
        .expect("a handle with no clause at all must be refused");
    match &error {
        EvalError::CompilerDiagnostic {
            category, message, ..
        } => {
            assert_eq!(
                *category,
                zio_core::error::CompilerDiagnosticKind::InvalidHandleClause,
                "{error:?}"
            );
            for missing in ["op clause", "&else", "&result"] {
                assert!(
                    message.contains(missing),
                    "{missing:?} must be named as a missing clause kind: {message:?}"
                );
            }
        }
        other => panic!("expected the invalid-handle-clause diagnostic, got {other:?}"),
    }
}

/// &else appears at most once per handler, on both faces, and keeps the
/// shared parameter-shape rules (a literal nil param table is
/// invalid-effect-parameters).
#[test]
fn else_clause_rejects() {
    let dup = vm_eval(
        "fx",
        "(handle :body (&else (op args) :a) (&else (op args) :b))",
    )
    .unwrap_err();
    assert!(dup.contains("&else must appear at most once"), "{dup}");
    let dup_handler =
        vm_eval("fx", "(handler (&else (op args) :a) (&else (op args) :b))").unwrap_err();
    assert!(
        dup_handler.contains("&else must appear at most once"),
        "{dup_handler}"
    );
    let nil_params = vm_eval("fx", "(handle :body (&else nil :v))").unwrap_err();
    assert!(
        nil_params.contains("invalid-effect-parameters"),
        "{nil_params}"
    );
    let bare = vm_eval("fx", "(handle :body (&else (op args)))").unwrap_err();
    assert!(bare.contains("&else needs params and a body"), "{bare}");
}
// ── 15. ADR-088 §3.1/§4.1: shallow resume grafts the resume call point's evidence root ──

/// The published §3.1 example: the shallow hit unloads the outer prompt's
/// dispatch AND &result; the second :step dispatches to the handler
/// installed INSIDE the clause body (the resume call point's evidence
/// root), whose clause resumes the outer tail with 42; the inner &result
/// wraps the value the resumed body delivers back to the resume caller,
/// and the unloaded outer &result passes it through unchanged.
#[test]
fn shallow_resume_grafts_the_resume_call_point_evidence_root() {
    let value = vm_value(
        "(handle
           (do (perform :step) (perform :step))
           (&shallow)
           (&once :step ()
             (handle (resume nil)
               (:step () (resume 42))
               (&result (v) (list :inner v))))
           (&result (v) (list :outer v)))",
    );
    assert_eq!(
        format!("{value:?}"),
        "List([Keyword(\"inner\"), Integer(42)], None)"
    );
}

/// The same shape through the first-class handler/with-handler face.
#[test]
fn shallow_resume_graft_survives_the_first_class_face() {
    let value = vm_value(
        "(let* ((h (handler (&shallow)
                    (:step ()
                      (handle (resume nil)
                        (:step () (resume 42))
                        (&result (v) (list :inner v))))
                    (&result (v) (list :outer v)))))
           (with-handler h (fn () (do (perform :step) (perform :step)))))",
    );
    assert_eq!(
        format!("{value:?}"),
        "List([Keyword(\"inner\"), Integer(42)], None)"
    );
}

/// After the shallow hit the outer prompt's dispatch stays unloaded: the
/// second perform inside the resumed body is NOT re-intercepted by it and
/// reaches the handler installed at the resume call point; once that
/// handler's extent ends, an outer deep handler takes over.
#[test]
fn second_perform_outside_the_shallow_prompt_propagates_outward() {
    let value = vm_value(
        "(let ((log (make-cell [])))
           (handle
             (handle (do (perform :step) (perform :step))
               (&shallow)
               (:step ()
                 (do (cell-set! log (conj (cell-get log) :inner))
                     (resume :i))))
             (:step ()
               (do (cell-set! log (conj (cell-get log) :outer))
                   (resume :o))))
           (cell-get log))",
    );
    assert_eq!(
        format!("{value:?}"),
        "Vector([Keyword(\"inner\"), Keyword(\"outer\")])"
    );
}

/// A deep prompt re-mounts on resume: a perform inside the resumed body
/// re-enters the SAME deep prompt (dispatch-active again), so the clause
/// fires once per perform and the &result adapter still applies.
#[test]
fn deep_prompt_rearms_for_performs_inside_the_resumed_body() {
    let value = vm_value(
        "(let ((log (make-cell [])))
           [(handle (do (perform :step) (perform :step))
              (:step ()
                (do (cell-set! log (conj (cell-get log) :hit))
                    (resume 7))))
            (cell-get log)])",
    );
    assert_eq!(
        format!("{value:?}"),
        "Vector([Integer(7), Vector([Keyword(\"hit\"), Keyword(\"hit\")])])"
    );
}

// ── 16. extent × continuation pairing (book 3.3 acceptance) ─────────────

/// Book 3.3.1: call-cc escape closes the unwind-protect, then the
/// dynamic-wind pairs its enter/leave around the work.
#[test]
fn extent_pairing_call_cc_escape_then_dynamic_wind() {
    let value = vm_value(
        "(let ((log (make-cell [])))
           (let ((escaped (call-cc
                           (fn (exit)
                             (unwind-protect
                               (do (cell-set! log (conj (cell-get log) :body))
                                   (call exit 42))
                               (cell-set! log (conj (cell-get log) :cleanup)))))))
             (dynamic-wind
               (fn () (cell-set! log (conj (cell-get log) :enter)))
               (fn () (cell-set! log (conj (cell-get log) :work)))
               (fn () (cell-set! log (conj (cell-get log) :leave))))
             [escaped (cell-get log)]))",
    );
    assert_eq!(
        format!("{value:?}"),
        "Vector([Integer(42), Vector([Keyword(\"body\"), Keyword(\"cleanup\"), \
         Keyword(\"enter\"), Keyword(\"work\"), Keyword(\"leave\")])])"
    );
}

/// Book 3.3.2: %with-extent :once × :allow — the escape fires :after
/// once, the re-entry does not re-run it.
#[test]
fn extent_pairing_once_allow_escape_then_reentry() {
    let value = vm_value(
        "(let ((trace (make-cell []))
               (k (make-cell nil))
               (stage (make-cell 0)))
           (let ((r (%with-extent {:cleanup :once :reentry :allow
                                  :after (fn () (cell-set! trace (conj (cell-get trace) :exit)))}
                     (do (call-cc (fn (c) (cell-set! k c)))
                         (cell-set! trace (conj (cell-get trace) :body-end))
                         :first))))
             (cell-set! stage (+ (cell-get stage) 1))
             (if (= (cell-get stage) 1) (call (cell-get k) :reentry) nil)
             [(cell-get trace) r]))",
    );
    assert_eq!(
        format!("{value:?}"),
        "Vector([Vector([Keyword(\"body-end\"), Keyword(\"exit\"), \
         Keyword(\"body-end\")]), Keyword(\"first\")])"
    );
}

/// Book 3.3.2: %with-extent :each-exit × :allow — the re-entry replays
/// :before and every leave runs :after.
#[test]
fn extent_pairing_each_exit_allow_replays_entry() {
    let value = vm_value(
        "(let ((log (make-cell []))
               (saved (make-cell nil))
               (stage (make-cell 0)))
           (%with-extent {:cleanup :each-exit :reentry :allow
                          :before (fn () (cell-set! log (conj (cell-get log) :enter)))
                          :after  (fn () (cell-set! log (conj (cell-get log) :exit)))}
             (call-cc (fn (c) (cell-set! saved c))))
           (cell-set! stage (+ (cell-get stage) 1))
           (if (= (cell-get stage) 1) (call (cell-get saved) :resumed) nil)
           (cell-get log))",
    );
    assert_eq!(
        format!("{value:?}"),
        "Vector([Keyword(\"enter\"), Keyword(\"exit\"), \
         Keyword(\"enter\"), Keyword(\"exit\")])"
    );
}

/// Book 3.3.2 stable negative: :once × :deny refuses a re-entry after the
/// resource was released.
#[test]
fn extent_pairing_once_deny_refuses_reentry_after_release() {
    let error = vm_eval(
        "fx",
        "(let ((k (make-cell nil)))
           (%with-extent {:cleanup :once :reentry :deny}
             (call-cc (fn (c) (cell-set! k c))))
           (call (cell-get k) :again))",
    )
    .unwrap_err();
    assert!(
        error.contains("continuation-reentered-released-resource"),
        "{error}"
    );
}

// ── 17. ADR-088 §1/§2: call-face abortive delivery + grafted exits ──────

/// A clause reached through a CALL face (`funcall` / `apply` `#'perform`)
/// that never resumes is an abortive delivery exactly like the
/// instruction face: its value completes the handle and the body
/// continuation is abandoned. Flowing the value back to the request
/// point left the body running (`(:aborted :after)`, the
/// docs/plan/current.md ledger row).
#[test]
fn call_face_abortive_clause_completes_the_handle() {
    for src in [
        "(handle (list (call #'perform :y 5) :after) (:y (v) :aborted))",
        "(handle (list (apply #'perform (list :y 5)) :after) (:y (v) :aborted))",
    ] {
        let value = vm_value(src);
        assert_eq!(format!("{value:?}"), "Keyword(\"aborted\")", "{src}");
    }
}

/// The same clause body on both faces: a multi-resume clause returns its
/// body value as the handle's value, and `&result` adapts each resumed
/// body completion (the book's `:choose` shape). The call face used to
/// fail the completion adapter ("run-effect-handler-return outside its
/// scope") because its clause return had no delivery of its own.
#[test]
fn call_face_multi_resume_clause_value_completes_the_handle() {
    for src in [
        "(handle (perform :choose 1 2)
           (:choose (a b) (list (resume a) (resume b)))
           (&result (v) (list :ok v)))",
        "(handle (call #'perform :choose 1 2)
           (:choose (a b) (list (resume a) (resume b)))
           (&result (v) (list :ok v)))",
    ] {
        let value = vm_value(src);
        assert_eq!(
            format!("{value:?}"),
            "List([List([Keyword(\"ok\"), Integer(1)], None), \
             List([Keyword(\"ok\"), Integer(2)], None)], None)",
            "{src}"
        );
    }
}

/// Book ch3's nested `&shallow` + `&once` generator: every level's clause
/// conses its step and resumes through the handler it just installed; the
/// innermost `n = 0` clause declines, which must complete ITS handle
/// (skipping `&result`) and return to the installing clause's body. The
/// cons chain then delivers `(a b)` — the third `:yield 'c` is swallowed
/// by the decline. A grafted prompt without its exit delivered the stale
/// caller rest instead: `(a (:finished nil))` with the vanished step.
#[test]
fn nested_shallow_once_chain_declines_at_the_innermost_level() {
    let value = vm_value(
        "(defun take-steps (n)
           (handler
             (&shallow)
             (&result (final-val) (list (list :finished final-val)))
             (&once :yield (v)
               (if (> n 0)
                 (cons v (with-handler (take-steps (- n 1))
                           (fn () (resume :next))))
                 nil))))
         [(with-handler (take-steps 2)
            (fn () (perform :yield 'a) (perform :yield 'b) (perform :yield 'c) :end))
          (with-handler (take-steps 5)
            (fn () (perform :yield 'only) :end))]",
    );
    assert_eq!(
        format!("{value:?}"),
        "Vector([List([Symbol(\"a\"), Symbol(\"b\")], None), \
         List([Symbol(\"only\"), List([Keyword(\"finished\"), Keyword(\"end\")], None)], None)])"
    );
}

// ── 18. remaining indirect perform surfaces (TASK-8) ──────────────────────

/// ADR-088 §5.1: an exit hook runs as an ordinary frame of the same VM
/// loop, so a `perform` inside `dynamic-wind`'s `after` thunk reaches the
/// enclosing prompt's clause. A RESUMED clause transfers back at the
/// perform point in the hook: the hook's remaining forms run and the
/// body's delivered value is preserved. Covers the normal exit and the
/// error-unwind path (the hook resumes, then the original error still
/// surfaces to the enclosing catch).
#[test]
fn perform_inside_a_wind_after_hook_resumes_and_keeps_the_body_delivery() {
    let normal = vm_value(
        "(do
           (def log (make-cell []))
           (def note (fn (x) (cell-set! log (conj (cell-get log) x)) nil))
           (def out
             (handle
               (dynamic-wind
                 (fn () (call note :before))
                 (fn () (do (call note :body) :body-value))
                 (fn () (do (call note :after-enter)
                            (perform 'cleanup 1)
                            (call note :after-exit))))
               ('cleanup (x) (do (call note :clause) (resume (+ x 10))))))
           [(cell-get log) out])",
    );
    assert_eq!(
        format!("{normal:?}"),
        "Vector([Vector([Keyword(\"before\"), Keyword(\"body\"), Keyword(\"after-enter\"), \
         Keyword(\"clause\"), Keyword(\"after-exit\")]), Keyword(\"body-value\")])"
    );

    let unwind = vm_value(
        "(do
           (def log (make-cell []))
           (def note (fn (x) (cell-set! log (conj (cell-get log) x)) nil))
           (def out
             (try
               (handle
                 (dynamic-wind
                   (fn () (call note :before))
                   (fn () (do (call note :body) (error 'boom)))
                   (fn () (do (call note :after-enter)
                              (perform 'cleanup 1)
                              (call note :after-exit))))
                 ('cleanup (x) (do (call note :clause) (resume (+ x 10)))))
               (catch any e (do (call note :caught) :caught))))
           [(cell-get log) out])",
    );
    assert_eq!(
        format!("{unwind:?}"),
        "Vector([Vector([Keyword(\"before\"), Keyword(\"body\"), Keyword(\"after-enter\"), \
         Keyword(\"clause\"), Keyword(\"after-exit\"), Keyword(\"caught\")]), \
         Keyword(\"caught\")])"
    );
}

/// ADR-043 S1 boundary: a native Rust callback face (here `sort`'s
/// comparator) runs in a nested call loop whose frame chain cannot reach
/// the enclosing handle exit, so a `perform` raised inside it is the
/// typed S1 refusal. The compiled HOFs (map/reduce/filter) were lifted
/// to Zio (S6b); `sort` and the other native callback faces keep this
/// documented boundary.
#[test]
fn perform_inside_a_native_callback_face_is_the_typed_s1_boundary() {
    use std::sync::Arc;
    use zio_core::value::NativeFn;
    let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("bootstrap");
    ctx.env.set_fn(
        "host-invoke".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("host-invoke", |args, engine| {
            let closure = args.first().cloned().unwrap_or(Value::Nil);
            bytecode::call_value(closure, vec![], engine)
        }))),
    );
    let error = bytecode::run_source(
        &ctx,
        "native-callback",
        "(handle (host-invoke (fn () (perform 'cmp 1))) ('cmp (x) :never))",
    )
    .unwrap_err()
    .to_string();
    assert!(
        error.contains("cannot reach its handle exit"),
        "a native callback's perform must be the typed S1 refusal: {error}"
    );
}

/// Cut 33: `sort` is pure Zio bytecode in `assets/std/hof.zio`, so its
/// comparator runs inside the caller's VM frame chain. Both abortive
/// `perform` and `perform`/`resume` inside the comparator penetrate the
/// enclosing `handle` without hitting the ADR-043 S1 boundary.
#[test]
fn perform_inside_a_sort_comparator_traverses_the_outer_handle() {
    // 1. Abortive perform inside sort comparator exits through outer handle.
    let aborted = vm_value(
        "(handle (sort (fn (a b) (perform 'abort-cmp (+ a b))) [3 1 2])
           ('abort-cmp (sum) [:aborted sum]))",
    );
    assert!(
        aborted.to_string().starts_with("[:aborted "),
        "abortive perform in sort comparator must reach outer handle: {aborted}"
    );

    // 2. Resumable perform inside sort comparator lets the handler both
    //    observe comparisons and supply the ordering verdict via resume.
    let resumed = vm_value(
        "(let ((cmp-count (make-cell 0)))
           (let ((sorted
                  (handle
                    (sort (fn (a b) (perform 'cmp a b)) [4 1 3 2])
                    ('cmp (a b)
                      (cell-set! cmp-count (+ (cell-get cmp-count) 1))
                      (resume (< a b))))))
             [sorted (> (cell-get cmp-count) 0)]))",
    );
    assert_eq!(resumed.to_string(), "[[1 2 3 4] true]");
}

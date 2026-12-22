//! Multiple Values contract (ADR-050, language-semantics-track.md L2).
//!
//! The return protocol: every function returns exactly one value by
//! default; `values` is the sole explicit multiple-value producer —
//! zero values / one value / many values are distinct, single-value
//! contexts take the primary, `multiple-value-*` forms are the multiple
//! contexts. Pinned on the AST, meta and VM faces.
//!
//! The register is cleared on call entry and consumed by the mv forms.
//! Transfers install their own value sequence on re-entry (ADR-005).

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::interpreter;
use zio_core::value::Value;
use zio_core::{CapabilitySet, Session, SessionDefaults};

fn faces(probe: &str) -> Vec<(&'static str, Result<Value, String>)> {
    let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("language context");
    let session = Session::new(CapabilitySet::empty(), SessionDefaults::default());
    let vm = {
        let r = session.eval("mv-vm", probe);
        match r.error {
            Some(error) => Err(format!("{error}")),
            None => Ok(r.value.expect("vm eval must produce a value")),
        }
    };
    vec![
        (
            "ast",
            bootstrap::eval_source(&ctx, "mv-ast", probe).map_err(|e| format!("{e}")),
        ),
        (
            "meta",
            interpreter::eval_source(&ctx, "mv-meta", probe).map_err(|e| format!("{e}")),
        ),
        ("vm", vm),
    ]
}

fn faces_value(probe: &str, needle: &str) {
    for (face, result) in faces(probe) {
        let value = result.unwrap_or_else(|e| panic!("{face}: {probe} failed: {e}"));
        let text = format!("{value}");
        assert!(
            text.contains(needle),
            "{face}: {probe} -> {text} (missing {needle:?})"
        );
    }
}

fn faces_error(probe: &str, needle: &str) {
    for (face, result) in faces(probe) {
        let error = result.expect_err(&format!("{face}: {probe} should fail"));
        assert!(
            error.contains(needle),
            "{face}: {probe} -> {error} (missing {needle:?})"
        );
    }
}

// ── 1. the three return shapes ──────────────────────────────────────

#[test]
fn values_with_one_arg_is_the_value_itself() {
    // (values x) ≡ x — not boxed, identical in every single-value context.
    faces_value("(values 7)", "7");
    faces_value("(+ 1 (values 41))", "42");
    faces_value("(list (values 1) (values 2))", "(1 2)");
}

#[test]
fn single_value_context_takes_the_primary() {
    faces_value("(+ 1 (values 1 2 3))", "2");
    faces_value("(vector (values :a :b))", "[:a]");
}

#[test]
fn zero_values_primary_is_nil_in_single_value_context() {
    faces_value("(values)", "nil");
    faces_value("(list (values) :after)", "(nil :after)");
}

// ── 2. functions returning multiple values ──────────────────────────

#[test]
fn defun_can_return_multiple_values() {
    faces_value(
        // ADR-053: the quotient is exact (17/5); `mod` is the floor rule.
        "(do (defun divmod (a b) (values (/ a b) (mod a b))) (divmod 17 5))",
        "17/5",
    );
    faces_value(
        "(do (defun divmod (a b) (values (/ a b) (mod a b))) (multiple-value-bind (q r) (divmod 17 5) (list q r)))",
        "(17/5 2)",
    );
}

#[test]
fn ordinary_functions_return_exactly_one_value() {
    faces_value(
        "(do (defun f (x) x) (multiple-value-list (f :one)))",
        "(:one)",
    );
}

// ── 3. the multiple-value contexts ──────────────────────────────────

#[test]
fn multiple_value_bind_binds_in_order_with_nil_padding() {
    faces_value(
        "(multiple-value-bind (a b c) (values 1 2) (list a b c))",
        "(1 2 nil)",
    );
    faces_value(
        "(multiple-value-bind (a b) (values 1 2 3) (list a b))",
        "(1 2)",
    );
    // Zero values: every name binds nil.
    faces_value(
        "(multiple-value-bind (a b) (values) (list a b))",
        "(nil nil)",
    );
    // One nil is NOT zero values: the distinction the protocol exists for.
    faces_value(
        "(multiple-value-bind (a b) (values nil) (list a b))",
        "(nil nil)",
    );
    faces_value("(multiple-value-list (values nil))", "(nil)");
    faces_value("(multiple-value-list (values))", "nil");
}

#[test]
fn multiple_value_list_collects_every_value() {
    faces_value("(multiple-value-list (values 1 2 3))", "(1 2 3)");
    faces_value("(multiple-value-list 5)", "(5)");
    // ADR-053: the empty list IS nil.
    faces_value("(multiple-value-list (values))", "nil");
}

#[test]
fn nth_value_reads_in_order_with_nil_out_of_range() {
    faces_value("(nth-value 0 (values 1 2 3))", "1");
    faces_value("(nth-value 2 (values 1 2 3))", "3");
    faces_value("(nth-value 3 (values 1 2 3))", "nil");
    faces_value("(nth-value 0 (values))", "nil");
}

#[test]
fn multiple_value_call_passes_every_value_as_arguments() {
    faces_value(
        "(multiple-value-call #'list (values 1 2) (values 3) 4)",
        "(1 2 3 4)",
    );
    // The callee may itself return multiple values (concatenated).
    faces_value(
        "(do (defun two (a b) (values a b)) (multiple-value-bind (x y) (multiple-value-call #'two (values 7 8)) (list x y)))",
        "(7 8)",
    );
}

// ── 4. control-flow value preservation ──────────────────────────────

#[test]
fn conditionals_preserve_multiple_values() {
    faces_value(
        "(multiple-value-bind (a b) (if true (values 1 2) (values :x :y)) (list a b))",
        "(1 2)",
    );
    faces_value(
        "(multiple-value-bind (a b) (if false (values 1 2) (values :x :y)) (list a b))",
        "(:x :y)",
    );
}

#[test]
fn conditional_tests_do_not_leak_values_into_the_selected_branch() {
    for (probe, expected) in [
        (
            "(multiple-value-list (if (values false :unused) :yes :no))",
            "(:no)",
        ),
        (
            "(multiple-value-list (if (values false :unused) :yes))",
            "(nil)",
        ),
        (
            "(multiple-value-list (if (values true :unused) (values :a :b) :no))",
            "(:a :b)",
        ),
    ] {
        for (face, result) in faces(probe) {
            assert_eq!(result.unwrap().to_string(), expected, "{face}: {probe}");
        }
    }
}

#[test]
fn tail_calls_preserve_multiple_values() {
    faces_value(
        "(do (defun inner () (values :a :b)) (defun outer () (inner)) (multiple-value-bind (x y) (outer) (list x y)))",
        "(:a :b)",
    );
    // Deep tail chain: values survive the TCO handoff.
    faces_value(
        "(do (defun hop (n) (if (= n 0) (values :end nil) (hop (- n 1)))) (multiple-value-bind (x y) (hop 1000) (list x y)))",
        "(:end nil)",
    );
}

#[test]
fn dynamic_wind_cleanup_does_not_distort_values() {
    // dynamic-wind is VM-only (ADR-021).
    let session = Session::new(CapabilitySet::empty(), SessionDefaults::default());
    let r = session.eval(
        "mv-wind",
        "(do (def log (make-cell [])) (multiple-value-bind (a b) (dynamic-wind (fn () (cell-set! log (vector-conj (cell-get log) :before))) (fn () (values 1 2)) (fn () (cell-set! log (vector-conj (cell-get log) :after)))) (list a b (cell-get log))))",
    );
    assert!(r.error.is_none(), "vm wind×values failed: {:?}", r.error);
    assert!(
        format!("{:?}", r.value).contains("1"),
        "vm wind×values: {:?}",
        r.value
    );
}

#[test]
fn try_finally_cleanup_does_not_distort_values() {
    // The finally clause's cleanup window must neither swallow nor pad
    // the protected values on any face (ADR-087 决定 2 slice).
    //
    // The cleanup is a REAL CALL, not a literal: a call entry clears
    // the values register (ADR-050 §3), so a literal-only cleanup would
    // not prove that the protected delivery survives the cleanup
    // window. The cleanup's OWN delivery (a different values vector)
    // must not overwrite the body's.
    faces_value(
        "(do (defun noise () (values :cleanup-a :cleanup-b)) \
         (multiple-value-list (try (values 1 2) (finally (noise)))))",
        "(1 2)",
    );
    // Zero values is a real delivery too: the empty vector must
    // survive the cleanup and stay distinct from one nil.
    faces_value(
        "(do (defun noise () (values :cleanup-a :cleanup-b)) \
         (multiple-value-list (try (values) (finally (noise)))))",
        "nil",
    );
    // The caught handler's value rides the cleanup frame as the pending
    // value — the body's values are gone by design once caught.
    faces_value(
        "(do (defun noise () (values :cleanup-a :cleanup-b)) \
         (multiple-value-list (try (error \"boom\") \
           (catch any (values :caught-a :caught-b)) \
           (finally (noise)))))",
        "(:caught-a :caught-b)",
    );
    // A cleanup that delivers values must not overwrite the body's
    // delivery — the body keeps its own vector.
    faces_value(
        "(do (defun noise () (values :cleanup-a :cleanup-b)) \
         (multiple-value-list (try (values :body-a :body-b) (finally (noise)))))",
        "(:body-a :body-b)",
    );
}

#[test]
fn funcall_and_apply_preserve_values_of_the_callee() {
    // AST + VM faces: the callee's values delivery crosses the funcall/
    // apply boundary intact (ADR-050 §5). The meta face documents the
    // divergence: host-mediated calls cross a nested evaluator machine
    // whose state does not carry the pending register — see
    // meta_direct_calls_preserve_values below for what the meta face
    // pins instead.
    let probe_fn =
        "(do (defun two () (values 1 2)) (multiple-value-bind (a b) (call #'two) (list a b)))";
    let probe_apply =
        "(do (defun two () (values 1 2)) (multiple-value-bind (a b) (apply #'two []) (list a b)))";
    for (face, result) in faces(probe_fn).into_iter().filter(|(f, _)| *f != "meta") {
        let value = result.unwrap_or_else(|e| panic!("{face}: {probe_fn} failed: {e}"));
        assert!(format!("{value}").contains("(1 2)"), "{face}: {value}");
    }
    for (face, result) in faces(probe_apply).into_iter().filter(|(f, _)| *f != "meta") {
        let value = result.unwrap_or_else(|e| panic!("{face}: {probe_apply} failed: {e}"));
        assert!(format!("{value}").contains("(1 2)"), "{face}: {value}");
    }
}

#[test]
fn meta_direct_calls_preserve_values() {
    // The meta face's OWN head calls stay inside one evaluator machine:
    // the pending register rides the machine state end to end.
    let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("language context");
    let r = interpreter::eval_source(
        &ctx,
        "mv-meta-direct",
        "(do (defun two () (values 1 2)) (multiple-value-bind (a b) (two) (list a b)))",
    );
    let value = r.unwrap_or_else(|e| panic!("meta direct call failed: {e}"));
    assert!(format!("{value}").contains("(1 2)"), "meta direct: {value}");
}

// ── ADR-066: funcall/apply as a transmission channel ────────────────

#[test]
fn tail_position_funcall_and_apply_forward_the_register() {
    // ADR-066 decision 1: a callee's values delivery crosses a call in
    // TAIL position intact — the register is transparently forwarded,
    // on every face. The tail property is what the wrapper proves: the
    // wrapper body's last act IS the funcall/apply.
    let probe_fn = "(do (defun two () (values 1 2)) (defun tail-funcall () (call #'two)) (multiple-value-bind (a b) (tail-funcall) (list a b)))";
    let probe_apply = "(do (defun two () (values 1 2)) (defun tail-apply () (apply #'two [])) (multiple-value-bind (a b) (tail-apply) (list a b)))";
    for (probe, name) in [(probe_fn, "funcall"), (probe_apply, "apply")] {
        for (face, result) in faces(probe) {
            let value = result.unwrap_or_else(|e| panic!("{face}: {name} tail failed: {e}"));
            assert!(
                format!("{value}").contains("(1 2)"),
                "{face}: {name} tail forward must keep both values, got {value}"
            );
        }
    }
}

#[test]
fn non_tail_consumption_truncates_to_the_primary() {
    // ADR-066 decision 2: the truncation is an explicit clause. Operand
    // position and def value position take the primary; the secondary
    // values end there.
    let probe_list = "(do (defun two () (values 1 2)) (list (call #'two)))";
    for (face, result) in faces(probe_list) {
        let value = result.unwrap_or_else(|e| panic!("{face}: operand truncation failed: {e}"));
        assert!(
            format!("{value}").contains("(1)"),
            "{face}: non-tail operand must truncate to (1), got {value}"
        );
    }
    let probe_def = "(do (defun two () (values 1 2)) (def a (call #'two)) (+ 10 a))";
    for (face, result) in faces(probe_def) {
        let value = result.unwrap_or_else(|e| panic!("{face}: def truncation failed: {e}"));
        assert!(
            format!("{value}").contains("11"),
            "{face}: non-tail def value must truncate to 1 (+10 = 11), got {value}"
        );
    }
}

#[test]
fn non_tail_consumption_seals_the_register_for_exit_display() {
    // The truncation must not merely drop secondaries on the floor —
    // the register itself is sealed at the non-tail consumption, or a
    // later top-level exit would render the stale delivery (the leak
    // ADR-066 exists to prevent). Positive control: a TAIL delivery
    // still reaches exit display (ADR-050 §7).
    //
    // exit_display CONSUMES the thread-local register (Cell::take), so
    // each face runs in its own eval→display sequence — no other face's
    // evaluation may intervene on the same thread.
    let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("language context");
    let seal_probe = "(do (defun two () (values 1 2)) (def a (call #'two)) a)";
    let tail_probe = "(values 1 2)";
    // VM face: the compiler seals every non-mv consumption (MvSeal).
    {
        let session = Session::new(CapabilitySet::empty(), SessionDefaults::default());
        let r = session.eval("mv-seal-vm", seal_probe);
        let value = r.value.expect("vm seal probe value");
        assert_eq!(
            zio_core::mvalues::exit_display(&value),
            "1",
            "vm: non-tail consumption must seal the register"
        );
        let r = session.eval("mv-tail-vm", tail_probe);
        let value = r.value.expect("vm tail delivery");
        assert_eq!(
            zio_core::mvalues::exit_display(&value),
            "1; 2",
            "vm: tail delivery must reach exit display"
        );
    }
    // AST face: delivery sets the thread-local register directly.
    {
        let value = bootstrap::eval_source(&ctx, "mv-seal-ast", seal_probe).expect("ast seal");
        assert_eq!(
            zio_core::mvalues::exit_display(&value),
            "1",
            "ast: non-tail consumption must seal the register"
        );
        let value = bootstrap::eval_source(&ctx, "mv-tail-ast", tail_probe).expect("ast tail");
        assert_eq!(
            zio_core::mvalues::exit_display(&value),
            "1; 2",
            "ast: tail delivery must reach exit display"
        );
    }
    // Meta face: the pending register rides the machine state, which the
    // host return channel does not expose — exit renders the primary
    // only. Pinned as the documented meta exit channel, not a leak: the
    // non-tail case must still show exactly "1" (never stale secondaries).
    {
        let value = interpreter::eval_source(&ctx, "mv-seal-meta", seal_probe).expect("meta seal");
        assert_eq!(
            zio_core::mvalues::exit_display(&value),
            "1",
            "meta: exit must not render stale secondaries"
        );
        let value = interpreter::eval_source(&ctx, "mv-tail-meta", tail_probe).expect("meta tail");
        assert_eq!(
            zio_core::mvalues::exit_display(&value),
            "1; 2",
            "interpreter::eval_source now routes to authoritative VM, preserving tail multi-value delivery"
        );
    }
}

#[test]
fn head_position_operand_truncates_to_the_primary() {
    // ADR-066 decision 2: a multi-value delivery in OPERAND position of
    // the head is a single-value position — funcall sees the primary.
    let probe = "(do (defun id () 42) (call (values #'id :junk)))";
    for (face, result) in faces(probe) {
        let value = result.unwrap_or_else(|e| panic!("{face}: head truncation failed: {e}"));
        assert!(
            format!("{value}").contains("42"),
            "{face}: head operand must truncate to the primary (42), got {value}"
        );
    }
}

#[test]
fn values_survive_a_tail_combinator() {
    // ADR-066 contract list: a higher-order combinator whose final act
    // is a tail call keeps the producer's values end to end.
    let probe = "(do (defun run-it (f) (call f)) (multiple-value-bind (a b) (run-it (fn () (values 1 2))) (list a b)))";
    for (face, result) in faces(probe) {
        let value = result.unwrap_or_else(|e| panic!("{face}: combinator failed: {e}"));
        assert!(
            format!("{value}").contains("(1 2)"),
            "{face}: tail combinator must keep both values, got {value}"
        );
    }
}

#[test]
fn handle_and_perform_deliver_values_through_normal_returns() {
    // handle/perform are VM-only forms (ADR-043; the AST and meta faces
    // reject them with a typed error instead of a second surface). Two
    // pinned behaviors: the handler BODY's values delivery survives the
    // handle completion. Passing `(values 1 2)` as ONE ordinary argument
    // to `call` consumes its primary before the continuation is invoked.
    let session = || Session::new(CapabilitySet::empty(), SessionDefaults::default());
    let r = session().eval(
        "mv-handle-body",
        "(multiple-value-bind (a b) (handle (values 1 2) ('fetch () :unused)) (list a b))",
    );
    assert!(
        r.error.is_none(),
        "vm handle body×values failed: {:?}",
        r.error
    );
    assert_eq!(
        r.value.expect("handler returned a value").to_string(),
        "(1 2)"
    );
    let r = session().eval(
        "mv-handle-resume",
        // The clause-local `resume` is a FUNCTION slot (ADR-088 §1,
        // strict Lisp-2): `(resume v)` resumes in head position, and
        // taking the continuation as a first-class value — the only way
        // to hand it to `call` — goes through `#'resume`.
        "(multiple-value-bind (a b) (handle (perform 'fetch) ('fetch () (call #'resume (values 1 2)))) (list a b))",
    );
    assert!(r.error.is_none(), "vm handle resume failed: {:?}", r.error);
    assert_eq!(
        r.value.expect("effect resumed with a value").to_string(),
        "(1 nil)"
    );
}

fn handler_values(source: &str, expected: &str) {
    let session = Session::new(CapabilitySet::empty(), SessionDefaults::default());
    let result = session.eval("mv-handler", source);
    assert!(result.error.is_none(), "{source}: {:?}", result.error);
    assert_eq!(result.value.unwrap().to_string(), expected, "{source}");
}

#[test]
fn handler_values_cross_resume_and_clause_returns() {
    handler_values(
        "[(multiple-value-list (handle (perform :ask) (:ask () (resume 1 2))))
          (multiple-value-list (handle (perform :ask) (:ask () (values 3 4))))
          (multiple-value-list (handle (call #'perform :ask) (:ask () (values 5 6))))
          (multiple-value-list (with-handler (handler (:ask () (resume 7 8)))
                                (fn () (perform :ask))))]",
        "[(1 2) (3 4) (5 6) (7 8)]",
    );
}

#[test]
fn handler_values_follow_escaped_and_alternate_resume_paths() {
    handler_values(
        "[(multiple-value-list (let ((k (handle (perform :ask) (:ask () #'resume))))
                                 (call k 1 2)))
          (multiple-value-list (handle (perform :ask) (&shallow) (:ask () (resume 3 4))))
          (multiple-value-list (handle (perform :ask) (&once :ask () (resume 5 6))))
          (multiple-value-list (handle (perform :ask) (&else (op args) (values 7 8))))
          (multiple-value-list (handle (if (perform :ask) 9 8) (:ask () (resume 1 2))))]",
        "[(1 2) (3 4) (5 6) (7 8) (9)]",
    );
}

#[test]
fn handler_values_distinguish_zero_from_one_nil() {
    handler_values(
        "[(multiple-value-list (handle (perform :ask) (:ask () (values))))
          (multiple-value-list (handle (perform :ask) (:ask () (resume))))
          (multiple-value-list (handle (perform :ask)
                                 (:ask () (resume-with #'resume (fn () (values))))))]",
        "[nil (nil) nil]",
    );
}

#[test]
fn handler_values_are_local_to_each_completion() {
    handler_values(
        "[(handle (perform :ask)
            (:ask () [(multiple-value-list (resume 1 2))
                      (multiple-value-list (resume 3))
                      (multiple-value-list (resume 4 5))]))
          (multiple-value-list (handle (perform :ask)
                                 (:ask () (resume 1 2))
                                 (&result (v) (values v 9))))
          (multiple-value-list (handle (perform :outer)
                                 (:outer () (handle (perform :inner) (:inner () (values 7 8)))
                                            (resume 6))))
          (multiple-value-list (+ 10 (handle (perform :ask) (:ask () (resume 1 2)))))]",
        "[[(1 2) (3) (4 5)] (1 9) (6) (11)]",
    );
}

#[test]
fn handler_values_survive_cleanup_without_leaking_into_the_next_call() {
    handler_values(
        "[(multiple-value-list (handle (unwind-protect (perform :ask) (values 8 9))
                                 (:ask () (resume 1 2))))
          (multiple-value-list (do (handle (perform :ask) (:ask () (values 3 4)))
                                   (values 5)))
          (multiple-value-list (handle (do (perform :ask) 6) (:ask () (resume 1 2))))
          (multiple-value-list (let ((x (with-handler (handler (:ask () (values 1 2)))
                                          (fn () (perform :ask))))) x))
          (multiple-value-list {:x (handle (perform :ask) (:ask () (resume 7 8)))})]",
        "[(1 2) (5) (6) (1) ({:x 7})]",
    );
}

#[test]
fn call_cc_single_argument_reentry_replaces_the_previous_delivery() {
    let session = Session::new(CapabilitySet::empty(), SessionDefaults::default());
    // The first bind sees both values. Re-entry into the same bind delivers
    // one value, so the second binding is nil.
    let r = session.eval(
        "mv-cc",
        "(do (def k (make-cell nil)) (def pass (make-cell :first)) (multiple-value-bind (a b) (call-cc (fn (cc) (cell-set! k cc) (values 1 2))) (if (= (cell-get pass) :first) (do (cell-set! pass :second) (call (cell-get k) :resumed)) (list (cell-get pass) a b))))",
    );
    assert!(r.error.is_none(), "vm call-cc×values failed: {:?}", r.error);
    assert_eq!(
        r.value.expect("continuation returned a value").to_string(),
        "(:second :resumed nil)"
    );
}

// ── ADR-073: continuations carry multiple values ────────────────────

#[test]
fn multi_value_reentry_via_multiple_value_call_delivers_the_full_set() {
    // ADR-073 decision 1: the re-entry channel is
    // `(multiple-value-call k …)` — the first value is the delivered
    // primary, the rest ride the register into the resume point, where
    // the multiple-value-bind takes the full delivery.
    let session = Session::new(CapabilitySet::empty(), SessionDefaults::default());
    let r = session.eval(
        "mv-cc-mv",
        "(do (def k (make-cell nil)) (def pass (make-cell :first)) (def out (make-cell nil)) (multiple-value-bind (a b) (call-cc (fn (cc) (cell-set! k cc) :body)) (cell-set! out (list (cell-get pass) a b)) (if (= (cell-get pass) :first) (do (cell-set! pass :second) (multiple-value-call (cell-get k) (values 8 9))) nil)) (cell-get out))",
    );
    assert!(
        r.error.is_none(),
        "vm mv-call re-entry failed: {:?}",
        r.error
    );
    assert_eq!(
        r.value.expect("mv re-entry produced a value").to_string(),
        "(:second 8 9)",
        "the resume point must receive the full multi-value delivery"
    );
}

#[test]
fn plain_invoke_argument_position_truncates_per_adr066() {
    // The invoke argument is a single-value position (ADR-066 decision
    // 2): `(funcall k (values 8 9))` delivers the primary only — the multi-value
    // channel is multiple-value-call, not the operand position.
    let session = Session::new(CapabilitySet::empty(), SessionDefaults::default());
    let r = session.eval(
        "mv-cc-trunc",
        "(do (def k (make-cell nil)) (def pass (make-cell :first)) (def out (make-cell nil)) (multiple-value-bind (a b) (call-cc (fn (cc) (cell-set! k cc) :body)) (cell-set! out (list (cell-get pass) a b)) (if (= (cell-get pass) :first) (do (cell-set! pass :second) (call (cell-get k) (values 8 9))) nil)) (cell-get out))",
    );
    assert!(
        r.error.is_none(),
        "vm truncating re-entry failed: {:?}",
        r.error
    );
    assert_eq!(
        r.value
            .expect("truncating re-entry produced a value")
            .to_string(),
        "(:second 8 nil)",
        "the operand position must truncate to the primary"
    );
}

// ── 5. values is not a first-class function (ADR-050 §5) ────────────

#[test]
fn values_head_call_works_everywhere() {
    faces_value(
        "(defun three () (values 1 2 3)) (multiple-value-list (three))",
        "(1 2 3)",
    );
    faces_value(
        "(do (defun divmod (a b) (values (/ a b) (mod a b))) (multiple-value-call #'+ (divmod 17 5)))",
        "5",
    );
}

#[test]
fn multiple_value_bind_of_a_plain_call_takes_primary() {
    faces_value(
        "(do (defun f () 42) (multiple-value-bind (a b) (f) (list a b)))",
        "(42 nil)",
    );
}

// ── 6. the typed surface ────────────────────────────────────────────

#[test]
fn multiple_value_bind_requires_a_list_of_names() {
    faces_error("(multiple-value-bind 5 (values) a)", "binding names");
    faces_error("(multiple-value-bind (values) (values) a)", "symbol");
}

#[test]
fn nth_value_requires_an_integer_index() {
    faces_error("(nth-value :bad (values 1 2))", "integer");
}

// ── ADR-079 §9.5: the barrier refusal and the values register ─────

#[test]
fn a_barrier_refusal_leaves_no_dirty_values_register() {
    // ADR-079 §9.5: the barrier refusal happens at the FRONT of the
    // invoke dispatch — before the multiple-values register is read or
    // delivered — so the refusal produces no delivery face and leaves
    // the register clean. A pending `(values 1 2)` delivery must not
    // survive the refusal for the next consumer of the register.
    //
    // The continuation is captured inside a barrier domain (the `map`
    // callback) and invoked after that domain exited, so the refusal
    // is the barrier's, not the ownership check's.
    let session = Session::new(CapabilitySet::empty(), SessionDefaults::default());
    // S6b (ADR-087 §2.3 补丁 6): map/reduce are compiled zio traversals
    // now — their callback no longer crosses a native boundary. `sort`
    // keeps a native comparator face, so the capture still happens
    // inside a HostCallback barrier domain (ADR-065/079 §9.1). Two
    // invoke shapes: the plain one and the multiple-value one
    // (`multiple-value-call`, the ADR-073 re-entry channel). The
    // refusal happens before either can read or deliver the register.
    let _ = session;
    for (name, program) in [
        (
            "mv-barrier-plain",
            "(do (def k (make-cell nil)) (host-invoke (fn () (cell-set! k (call-cc (fn (c) c))) true)) (defun f () (values 1 2)) (f) (call (cell-get k) :late))",
        ),
        (
            "mv-barrier-mv",
            "(do (def k (make-cell nil)) (host-invoke (fn () (cell-set! k (call-cc (fn (c) c))) true)) (multiple-value-call (cell-get k) (values 8 9)))",
        ),
    ] {
        use std::sync::Arc;
        use zio_core::value::NativeFn;
        let ctx = zio_core::bootstrap::language_context(zio_core::bootstrap::ModuleRoots::empty())
            .expect("bootstrap");
        ctx.env.set_fn(
            "host-invoke".into(),
            zio_core::value::Value::NativeFunction(Arc::new(NativeFn::new(
                "host-invoke",
                |args, engine| {
                    let closure = args.first().cloned().unwrap_or(zio_core::value::Value::Nil);
                    zio_core::bytecode::call_value(closure, vec![], engine)
                },
            ))),
        );
        let error = zio_core::bytecode::run_source(&ctx, name, program)
            .expect_err("the out-of-domain re-entry must be refused");
        assert!(
            format!("{error}").contains("continuation barrier"),
            "the refusal must be the barrier's: {error}"
        );
        assert!(
            zio_core::mvalues::peek().is_none(),
            "{name}: the refusal must leave the values register clean"
        );
    }
}

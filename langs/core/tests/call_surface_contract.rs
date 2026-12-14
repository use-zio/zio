//! Call-surface contract for the ADR-096 S1–S6 / ADR-097 A one-time switch.
//!
//! Every assertion states the post-switch (target) behavior, so this file
//! is the switch batch's gate: it fails on the pre-switch tree and turns
//! green when the switch lands.
//!
//! Scope — only the call surface, per [docs/plan/current.md §1.1]:
//!
//! - S1/S2: `defun`/`fn` stay; `defn`/`lambda` retire with no alias and no
//!   old-shape fallback.
//! - S3: the parameter table is always `(…)`; each item is a binding
//!   pattern (`x`, `_`, `[a b]`, `{:keys [x y]}`); `&optional`/`&key`
//!   keep the ordered lazy initform and `&rest` stays.
//! - S4: `call` replaces `funcall`; `apply` and the `#'` / `(function x)`
//!   reads are unchanged.
//! - S5: paired bindings; `flet`/`labels` stay; `letfn` retires.
//! - S6: a keyword is not a call head; `(get m :k)` is the surface.
//! - A1–A6 (ADR-097): the multi-branch parameter table — its shape, the
//!   required-pattern set, anonymous and local functions, fixed-arity
//!   priority independent of source order, definition-time rejections,
//!   count-then-shape matching with no fallback, and one conclusion under
//!   direct call, `call` and `apply`.
//!
//! Every case runs on the three real engine faces (Rust AST special
//! forms, the self-hosted meta evaluator, the compiled frontend + VM),
//! each in its own fresh `language_context`: a definition made on one
//! face can never leak into another.

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::bytecode;
use zio_core::context::EvalContext;
use zio_core::error::EvalError;
use zio_core::interpreter;
use zio_core::value::Value;

fn language_context() -> EvalContext {
    bootstrap::language_context(ModuleRoots::empty()).expect("language context")
}

/// Evaluate one source on the three faces, each with its own context.
/// Face order: Rust AST, the self-hosted meta evaluator, the compiled
/// frontend + VM.
fn eval_on_faces(src: &str) -> Vec<Result<Value, EvalError>> {
    vec![
        bootstrap::eval_source(&language_context(), "probe", src),
        interpreter::eval_source(&language_context(), "probe", src),
        bytecode::run_source(&language_context(), "probe", src),
    ]
}

/// Every face evaluates `src` to a value that renders as `expected`.
fn assert_faces_value(src: &str, expected: &str) {
    for (face, result) in eval_on_faces(src).into_iter().enumerate() {
        let value = result.unwrap_or_else(|e| panic!("face {face}: {src} failed: {e}"));
        assert_eq!(value.to_string(), expected, "face {face}: {src}");
    }
}

/// Every face refuses `src`; when `needle` is given the message must name
/// the typed category (the only category these ADRs pin is
/// `no-matching-arity`).
fn assert_faces_rejected(src: &str, needle: Option<&str>) {
    for (face, result) in eval_on_faces(src).into_iter().enumerate() {
        let error = match result {
            Ok(value) => panic!("face {face}: {src} must be refused, got {value}"),
            Err(error) => error,
        };
        if let Some(needle) = needle {
            assert!(
                error.to_string().contains(needle),
                "face {face}: {src} -> {error} (missing \"{needle}\")"
            );
        }
    }
}

/// The same definition reached through the three call entries ADR-097 A6
/// requires to agree: direct call, `call`, and `apply`.
fn assert_entries_value(def: &str, direct: &str, via_call: &str, via_apply: &str, expected: &str) {
    for src in [
        format!("(do {def} {direct})"),
        format!("(do {def} {via_call})"),
        format!("(do {def} {via_apply})"),
    ] {
        assert_faces_value(&src, expected);
    }
}

fn assert_entries_rejected(
    def: &str,
    direct: &str,
    via_call: &str,
    via_apply: &str,
    needle: Option<&str>,
) {
    for src in [
        format!("(do {def} {direct})"),
        format!("(do {def} {via_call})"),
        format!("(do {def} {via_apply})"),
    ] {
        assert_faces_rejected(&src, needle);
    }
}

// ── ADR-096 S1–S2: `defun`/`fn` stay, `defn`/`lambda` retire ──────────

#[test]
fn s1_defun_and_fn_are_the_definition_forms() {
    assert_faces_value("(do (defun f (x) (* x 2)) (f 21))", "42");
    assert_faces_value("(do (def g (fn (x) (* x 2))) (call g 21))", "42");
}

#[test]
fn s2_retired_defn_is_refused() {
    // No alias, no old-shape fallback: `defn` is not a core form any more.
    assert_faces_rejected("(defn f (x) x)", None);
}

#[test]
fn s2_retired_lambda_is_refused() {
    assert_faces_rejected("(lambda (x) x)", None);
}

// ── ADR-096 S3: the parameter table is always `(…)` ───────────────────

#[test]
fn s3_vector_parameter_table_is_refused() {
    assert_faces_rejected("(defun f [x] x)", None);
    assert_faces_rejected("(fn [x] x)", None);
}

#[test]
fn s3_sequence_pattern_in_the_single_table() {
    // `(defun f ([a b] c) …)` is TWO parameters: `[a b]` destructures the
    // first, `c` binds the second (ADR-096 §1.1 representative case).
    assert_faces_value("(do (defun f ([a b] c) (+ a b c)) (f [1 2] 10))", "13");
}

#[test]
fn s3_map_pattern_in_the_single_table() {
    assert_faces_value(
        "(do (defun f ({:keys [x y]} c) (+ x y c)) (f {:x 1 :y 2} 10))",
        "13",
    );
}

#[test]
fn s3_ignore_slot_binds_nothing() {
    assert_faces_value("(do (defun f (_ x) x) (f 1 2))", "2");
    assert_faces_value("(do (defun f (_ _) :done) (f 1 2))", ":done");
}

#[test]
fn s3_lambda_list_keywords_survive_in_the_single_table() {
    // &optional: ordered, lazy initform (a supplied slot never runs it).
    assert_faces_value(
        "(do (defun f (a &optional (b 5)) (+ a b)) [(f 1) (f 1 2)])",
        "[6 3]",
    );
    assert_faces_value(
        "(do (defun f (a &optional (b (error! \"boom\"))) (+ a b)) (f 1 2))",
        "3",
    );
    // &key: the same lazy initform contract on the keyed slots.
    assert_faces_value("(do (defun f (&key (k 7)) k) [(f) (f :k 1)])", "[7 1]");
    // &rest: the tail is a list, empty tail is nil.
    assert_faces_value(
        "(do (defun f (a &rest r) (list a r)) [(f 1 2 3) (f 1)])",
        "[(1 (2 3)) (1 nil)]",
    );
}

// ── ADR-096 S4: `call` is the higher-order entry, `apply` stays ───────

#[test]
fn s4_call_is_the_higher_order_entry() {
    assert_faces_value("(do (defun f (x) (* x 3)) (call #'f 2))", "6");
    // The `#'` and `(function x)` reads stay first-class (S4).
    assert_faces_value(
        "(do (defun f (x) x) [(call #'f 1) (call (function f) 1)])",
        "[1 1]",
    );
}

#[test]
fn s4_retired_funcall_is_refused() {
    assert_faces_rejected("(do (defun f (x) x) (funcall #'f 1))", None);
}

#[test]
fn s4_apply_keeps_its_spread_surface() {
    assert_faces_value("(do (defun f (x y) (+ x y)) (apply #'f [1 2]))", "3");
}

// ── ADR-096 S5: bindings and local functions ─────────────────────────

#[test]
fn s5_let_pairs_bind_in_parallel() {
    assert_faces_value("(let ((x 1) (y 2)) (+ x y))", "3");
    // Parallel: the second init does not see the sibling it is bound with.
    assert_faces_rejected("(let ((x 1) (y x)) y)", None);
}

#[test]
fn s5_let_star_binds_sequentially() {
    assert_faces_value("(let* ((x 1) (y (+ x 1))) y)", "2");
}

#[test]
fn s5_flet_captures_the_outer_scope_only() {
    assert_faces_value("(flet ((f (n) (+ n 1))) (f 1))", "2");
    // A flet body cannot see its own name (no self recursion). The
    // terminating shape keeps a mis-resolved self-call bounded.
    assert_faces_rejected(
        "(flet ((f (n) (if (= n 0) :self (f (- n 1))))) (f 3))",
        None,
    );
}

#[test]
fn s5_labels_allows_local_recursion() {
    assert_faces_value(
        "(labels ((fact (n) (if (= n 0) 1 (* n (fact (- n 1)))))) (fact 5))",
        "120",
    );
}

#[test]
fn s5_labels_allows_mutual_recursion() {
    assert_faces_value(
        "(labels ((ev (n) (if (= n 0) true (od (- n 1)))) \
                 (od (n) (if (= n 0) false (ev (- n 1))))) \
           (ev 4))",
        "true",
    );
}

#[test]
fn s5_retired_letfn_is_refused() {
    assert_faces_rejected("(letfn ((f (x) x)) (f 1))", None);
}

// ── ADR-096 S6: a keyword is not a call head ─────────────────────────

#[test]
fn s6_get_is_the_keyword_read_surface() {
    assert_faces_value("[(get {:k 1} :k) (get {:a 1} :k :none)]", "[1 :none]");
}

#[test]
fn s6_retired_keyword_call_head_is_refused() {
    assert_faces_rejected("(:k {:k 1})", None);
}

// ── ADR-097 A1–A3: shape, patterns, anonymous and local functions ────

#[test]
fn a1_multi_branch_dispatches_by_argument_count() {
    assert_faces_value(
        "(do (defun f ((x) :one) ((x y) :two)) [(f 1) (f 1 2)])",
        "[:one :two]",
    );
}

#[test]
fn a1_zero_arity_branch_uses_the_empty_table() {
    assert_faces_value(
        "(do (defun f (() :zero) ((x) :one)) [(f) (f 1)])",
        "[:zero :one]",
    );
}

#[test]
fn a3_anonymous_fn_supports_both_shapes() {
    assert_faces_value(
        "[((fn () :zero)) ((fn (() :zero) ((x) :one)) 1)]",
        "[:zero :one]",
    );
}

#[test]
fn a3_labels_specs_support_the_branch_shape() {
    assert_faces_value(
        "(labels ((fact ((n) (if (= n 0) 1 (* n (fact (- n 1))))))) (fact 5))",
        "120",
    );
}

#[test]
fn a3_flet_specs_support_the_branch_shape() {
    assert_faces_value(
        "(flet ((f ((x) (+ x 1)) ((x y) (+ x y)))) [(f 1) (f 1 2)])",
        "[2 3]",
    );
}

#[test]
fn a1_every_element_of_the_branch_form_is_a_branch() {
    assert_faces_rejected("(defun f ((x) 1) y)", None);
}

#[test]
fn a2_a_paren_list_is_not_a_required_pattern() {
    assert_faces_rejected("(defun f (a (b)) 1)", None);
}

#[test]
fn a2_destructuring_in_a_branch_parameter_table() {
    assert_faces_value("(do (defun f (([a b] c) (+ a b c))) (f [1 2] 3))", "6");
    assert_faces_value(
        "(do (defun f (({:keys [x y]} c) (+ x y c))) (f {:x 1 :y 2} 3))",
        "6",
    );
}

// ── ADR-097 A4: fixed-arity priority, independent of source order ────

#[test]
fn a4_fixed_arity_beats_rest_regardless_of_source_order() {
    // Rest branch written FIRST: the fixed 3-arity branch still wins.
    assert_faces_value(
        "(do (defun f ((a &rest more) :rest) ((a b c) :three)) (f 1 2 3))",
        ":three",
    );
    // Fixed branch written first: same conclusion.
    assert_faces_value(
        "(do (defun g ((a b c) :three) ((a &rest more) :rest)) (g 1 2 3))",
        ":three",
    );
    // Counts below the fixed arity fall through to the rest branch.
    assert_faces_value(
        "(do (defun h ((a &rest more) :rest) ((a b c) :three)) [(h 1) (h 1 2) (h 1 2 3)])",
        "[:rest :rest :three]",
    );
}

#[test]
fn a4_rest_branch_needs_its_required_arguments() {
    assert_faces_value(
        "(do (defun f ((a b &rest more) :rest) ((a) :one)) [(f 1 2) (f 1)])",
        "[:rest :one]",
    );
}

#[test]
fn a4_the_branch_set_is_closed() {
    assert_faces_rejected(
        "(do (defun f ((x) :one)) (f 1 2))",
        Some("no-matching-arity"),
    );
}

// ── ADR-097 A5: definition-time rejections ───────────────────────────

#[test]
fn a5_duplicate_fixed_arity_is_refused() {
    assert_faces_rejected("(defun f ((x) 1) ((y) 2))", None);
}

#[test]
fn a5_two_rest_branches_are_refused() {
    assert_faces_rejected("(defun f ((a &rest r) 1) ((b &rest s) 2))", None);
}

#[test]
fn a5_optional_and_key_are_refused_inside_a_branch() {
    assert_faces_rejected("(defun f ((x &optional y) 1))", None);
    assert_faces_rejected("(defun f ((x &key k) 1))", None);
}

#[test]
fn a5_no_matching_arity_is_the_typed_refusal() {
    assert_faces_rejected(
        "(do (defun f ((x) :one) ((x y) :two)) (f 1 2 3))",
        Some("no-matching-arity"),
    );
}

// ── ADR-097 A6: count first, then shape, no fallback ─────────────────

#[test]
fn a6_count_is_decided_before_shape() {
    // One argument: only the 1-arity branch is a candidate.
    assert_faces_value(
        "(do (defun f (([a b]) :pair) ((x y) :two)) [(f [1 2]) (f 1 2)])",
        "[:pair :two]",
    );
}

#[test]
fn a6_destructuring_mismatch_does_not_fall_back() {
    // The fixed 1-arity branch wins on count, its `[a b]` pattern fails on
    // a scalar: a typed refusal, NOT the wider `&rest` branch's `:rest`.
    assert_faces_rejected(
        "(do (defun f (([a b]) :pair) ((x &rest more) :rest)) (f 1))",
        None,
    );
}

// ── ADR-097 A6: one conclusion on direct call, `call` and `apply` ────

#[test]
fn a6_entries_agree_on_a_matching_call() {
    assert_entries_value(
        "(defun f ((x) :one) ((x y) :two))",
        "(f 1 2)",
        "(call #'f 1 2)",
        "(apply #'f [1 2])",
        ":two",
    );
}

#[test]
fn a6_entries_agree_on_an_arity_refusal() {
    assert_entries_rejected(
        "(defun f ((x) :one) ((x y) :two))",
        "(f 1 2 3)",
        "(call #'f 1 2 3)",
        "(apply #'f [1 2 3])",
        Some("no-matching-arity"),
    );
}

#[test]
fn a6_entries_agree_on_a_shape_refusal() {
    assert_entries_rejected(
        "(defun f (([a b]) :pair) ((x &rest more) :rest))",
        "(f 1)",
        "(call #'f 1)",
        "(apply #'f [1])",
        None,
    );
}

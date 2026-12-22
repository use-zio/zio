//! Stdlib integration contract (0.3 L3): the audit-remediation B.4 slice
//! over the bootstrap core — `partial`, nil-safe sequence access, the
//! take/drop/filter kind rule, multi-collection map, the str-join
//! collection shape, `when-let`/`if-let`, and the honest nth error — on
//! all three semantic faces (Rust natives + stdlib, the self-hosted meta
//! evaluator, the compiled frontend + VM).
//!
//! Pinned semantics:
//! - `partial` prepends its args by CONCATENATING with the call-time
//!   args into one vector before apply spreads it: ((partial + 1) 2) = 3
//!   (a list-wrap there hands f the vector itself as a positional arg);
//! - nil is the empty sequence: (first nil)/(rest nil)/(last nil) are
//!   nil and (count nil) is 0, aligned with Clojure (and now consistent
//!   with (nth nil 0));
//! - the kind rule: take, drop and filter return a NEW collection of
//!   the input's own kind — vector in → vector out, list in → list out,
//!   nil in → nil;
//! - map over 2+ collections walks them position by position and stops
//!   at the shortest (Clojure truncation), returning a list;
//! - str-join takes (sep coll) over a list/vector and keeps the
//!   variadic (sep item ...) shape for compatibility;
//! - nth keeps the historical nil walk on lists (out-of-range list
//!   access is nil), but a vector out-of-range or negative index is a
//!   typed error carrying the real index and the real length;
//! - when-let/if-let evaluate their expr once and bind only on non-nil
//!   (zio boundary: a false value is non-nil, unlike Clojure).

use std::path::PathBuf;
use std::sync::Arc;

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::bytecode;
use zio_core::context::EvalContext;
use zio_core::error::EvalError;
use zio_core::interpreter;
use zio_core::io::BufferIoHost;
use zio_core::value::Value;

fn context() -> EvalContext {
    let io = Arc::new(BufferIoHost::new());
    let roots = ModuleRoots::new_with_io(vec![PathBuf::from("/contracts")], io.as_ref())
        .expect("virtual module root");
    bootstrap::language_context_with_io(roots, io.clone()).expect("language context")
}

fn eval_on_faces(ctx: &EvalContext, src: &str) -> Vec<Result<Value, EvalError>> {
    vec![
        bootstrap::eval_source(ctx, "probe", src),
        interpreter::eval_source(ctx, "probe", src),
        bytecode::run_source(ctx, "probe", src),
    ]
}

fn assert_faces_value(src: &str, expected: &str) {
    for (face, result) in run_faces(src).into_iter().enumerate() {
        let value = result.unwrap_or_else(|e| panic!("face {face}: {src} failed: {e}"));
        assert_eq!(value.to_string(), expected, "face {face}: {src}");
    }
}

fn assert_faces_error(src: &str, needle: &str) {
    for (face, result) in run_faces(src).into_iter().enumerate() {
        let error = result.expect_err(&format!("face {face}: {src} should fail"));
        assert!(
            error.to_string().contains(needle),
            "face {face}: {src} -> {error} (missing \"{needle}\")"
        );
    }
}

/// Multi-collection map runs on the tree-walk and compiled faces; the
/// self-hosted meta evaluator keeps its own intrinsic HOF layer
/// (evaluator.zio zi-e-hof), which still pins map at exactly one
/// collection — a declared boundary of this slice (the meta intrinsic
/// table lives in files this slice does not touch), recorded in the
/// plan notes.
fn assert_faces_value_outside_meta(src: &str, expected: &str) {
    let ctx = context();
    for (face, result) in [
        bootstrap::eval_source(&ctx, "probe", src),
        bytecode::run_source(&ctx, "probe", src),
    ]
    .into_iter()
    .enumerate()
    {
        let value = result.unwrap_or_else(|e| panic!("face {face}: {src} failed: {e}"));
        assert_eq!(value.to_string(), expected, "face {face}: {src}");
    }
}

/// Fresh context per call: each probe runs against a pristine stdlib.
fn run_faces(src: &str) -> Vec<Result<Value, EvalError>> {
    let ctx = context();
    eval_on_faces(&ctx, src)
}

// ── partial ──────────────────────────────────────────────────────────

#[test]
fn partial_prepends_one_arg() {
    assert_faces_value("(call (partial #'+ 1) 2)", "3");
}

#[test]
fn partial_prepends_two_args() {
    assert_faces_value("(call (partial #'+ 1 2) 3)", "6");
}

#[test]
fn partial_preserves_argument_order() {
    assert_faces_value("(call (partial #'list 1) 2 3)", "(1 2 3)");
}

// ── nil as the empty sequence ────────────────────────────────────────

#[test]
fn first_of_nil_is_nil() {
    assert_faces_value("(first nil)", "nil");
}

#[test]
fn rest_of_nil_is_nil() {
    assert_faces_value("(rest nil)", "nil");
}

#[test]
fn last_of_nil_is_nil() {
    assert_faces_value("(last nil)", "nil");
}

#[test]
fn count_of_nil_is_zero() {
    assert_faces_value("(count nil)", "0");
}

#[test]
fn nth_of_nil_errors_unless_default_supplied() {
    assert_faces_error("(nth nil 0)", "index 0 but length is 0");
    assert_faces_value("(nth nil 7 :fallback)", ":fallback");
}

#[test]
fn empty_predicates_see_nil_as_empty() {
    assert_faces_value("(empty? nil)", "true");
    assert_faces_value("(last '())", "nil");
    assert_faces_value("(last [])", "nil");
}

// ── the kind rule: take / drop / filter ──────────────────────────────

#[test]
fn take_of_vector_returns_vector() {
    assert_faces_value("(take 2 [1 2 3])", "[1 2]");
    assert_faces_value("(vector? (take 2 [1 2 3]))", "true");
    assert_faces_value("(= (take 2 [1 2 3]) [1 2])", "true");
}

#[test]
fn take_of_list_returns_list() {
    assert_faces_value("(take 2 '(1 2 3))", "(1 2)");
    assert_faces_value("(list? (take 2 '(1 2 3)))", "true");
}

#[test]
fn take_edges_clamp_and_kind() {
    assert_faces_value("(= (take 0 [1 2]) [])", "true");
    assert_faces_value("(= (take 5 [1 2]) [1 2])", "true");
    assert_faces_value("(nil? (take 0 '(1 2)))", "true");
    assert_faces_value("(take 2 nil)", "nil");
}

#[test]
fn drop_of_vector_returns_vector() {
    assert_faces_value("(drop 2 [1 2 3])", "[3]");
    assert_faces_value("(vector? (drop 2 [1 2 3]))", "true");
}

#[test]
fn drop_of_list_returns_list() {
    assert_faces_value("(drop 2 '(1 2 3))", "(3)");
    assert_faces_value("(list? (drop 2 '(1 2 3)))", "true");
    // an exhausted list ends at nil, the empty list
    assert_faces_value("(nil? (drop 3 '(1 2)))", "true");
}

#[test]
fn filter_of_vector_returns_vector() {
    assert_faces_value("(filter #'even? [1 2 3 4])", "[2 4]");
    assert_faces_value("(vector? (filter #'even? [1 2 3 4]))", "true");
}

#[test]
fn filter_of_list_returns_list() {
    assert_faces_value("(filter #'odd? '(1 2 3))", "(1 3)");
    assert_faces_value("(list? (filter #'odd? '(1 2 3)))", "true");
}

#[test]
fn filter_edges() {
    assert_faces_value("(filter #'even? [])", "[]");
    assert_faces_value("(filter #'even? nil)", "nil");
}

// ── multi-collection map ─────────────────────────────────────────────

#[test]
fn map_two_collections_walk_together() {
    assert_faces_value_outside_meta("(map #'+ [1 2] [3 4])", "[4 6]");
    assert_faces_value_outside_meta("(map #'list [1 2] '(3 4))", "[(1 3) (2 4)]");
    assert_faces_value_outside_meta("(map #'list '(1 2) [3 4])", "((1 3) (2 4))");
}

#[test]
fn map_stops_at_the_shortest_collection() {
    assert_faces_value_outside_meta("(map #'+ [1 2] [3 4 5])", "[4 6]");
    assert_faces_value_outside_meta("(map #'+ [1 2 3] [])", "[]");
    assert_faces_value_outside_meta("(map #'+ '(1 2 3) [])", "nil");
}

#[test]
fn map_three_collections_and_single_collection_compat() {
    assert_faces_value_outside_meta("(map #'list [1 2] '(3 4) [5 6])", "[(1 3 5) (2 4 6)]");
    assert_faces_value_outside_meta("(map #'inc [1 2 3])", "[2 3 4]");
    assert_faces_value_outside_meta("(map #'inc '(1 2 3))", "(2 3 4)");
    assert_faces_value_outside_meta("(mapcar #'inc [1 2 3])", "(2 3 4)");
}

// ── str-join: single 2-arg (sep coll) contract ───────────────────────

#[test]
fn str_join_over_a_collection() {
    assert_faces_value("(str-join \"-\" [\"a\" \"b\"])", "\"a-b\"");
    assert_faces_value("(str-join \"-\" '(\"a\" \"b\"))", "\"a-b\"");
    assert_faces_value("(str-join \", \" [1 2 3])", "\"1, 2, 3\"");
}

#[test]
fn str_join_edges() {
    assert_faces_value("(str-join \"-\" [])", "\"\"");
    // ADR-053: nil IS the empty collection, so joining it joins
    // nothing — the empty string, not the text "nil".
    assert_faces_value("(str-join \"-\" nil)", "\"\"");
}

#[test]
fn str_join_rejects_variadic_and_non_collection_calls() {
    assert_faces_error("(str-join \"-\" \"a\" \"b\")", "wrong argument count");
    assert_faces_error(
        "(str-join \", \" \"x\")",
        "expects a list, vector, or nil collection",
    );
}

#[test]
fn str_join_rejects_a_non_string_separator() {
    assert_faces_error("(str-join 5 [\"a\"])", "string separator");
}

// ── nth: unified bounds error + optional default ─────────────────────

#[test]
fn nth_vector_out_of_range_carries_real_index_and_length() {
    assert_faces_error("(nth [1 2] 5)", "index 5 but length is 2");
    assert_faces_error("(nth [] 0)", "index 0 but length is 0");
    assert_faces_error("(nth nil 0)", "index 0 but length is 0");
}

#[test]
fn nth_negative_index_is_refused() {
    assert_faces_error("(nth [1 2] -1)", "non-negative integer");
}

#[test]
fn nth_in_range_and_unified_list_bounds_with_default() {
    assert_faces_value("(nth [1 2 3] 1)", "2");
    assert_faces_value("(nth (list 10 20 30) 1)", "20");
    assert_faces_error("(nth (list 10 20 30) 99)", "index 99 but length is 3");
    assert_faces_value("(nth (list 10 20 30) 99 :missing)", ":missing");
    assert_faces_value("(nth [1 2] 5 :missing)", ":missing");
    assert_faces_value("(nth nil 0 :missing)", ":missing");
}

// ── when-let / if-let ────────────────────────────────────────────────

#[test]
fn when_let_binds_and_runs_on_non_nil() {
    assert_faces_value("(when-let [x 5] (* x 2))", "10");
    assert_faces_value("(when-let [[a b] [1 2]] (+ a b))", "3");
}

#[test]
fn when_let_is_nil_on_nil_and_skips_body() {
    assert_faces_value("(nil? (when-let [x nil] :ran))", "true");
}

#[test]
fn if_let_selects_the_branch_on_non_nil() {
    assert_faces_value("(if-let [x 5] :yes :no)", ":yes");
}

#[test]
fn if_let_takes_the_else_branch_on_nil() {
    assert_faces_value("(if-let [x nil] :yes :no)", ":no");
    assert_faces_value("(nil? (if-let [x nil] :yes))", "true");
}

#[test]
fn when_let_rejects_a_malformed_binding() {
    assert_faces_error("(when-let [x] 1)", "two-element");
}

#[test]
fn if_let_rejects_a_missing_then_branch() {
    assert_faces_error("(if-let [x 5])", "then branch");
}

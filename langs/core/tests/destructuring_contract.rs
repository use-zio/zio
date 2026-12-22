//! Destructuring contract (0.3 L1): `let`/`let*` bindings and `fn`/`defn`
//! parameters, on all three semantic faces (Rust special forms, the
//! self-hosted meta evaluator, the compiled frontend + VM).
//!
//! Pinned semantics:
//! - vector patterns read fixed elements by index; a short collection is
//!   refused with the typed index-out-of-bounds error; surplus elements
//!   are dropped;
//! - `& rest` collects the remaining elements as a **list** (the same
//!   shape `fn`/`defn` bind for `& rest`), empty tail is `()`;
//! - `:as` binds the whole (unmodified) value;
//! - map patterns read `:keys` names by keyword of the same name; a
//!   missing key binds nil (three-argument `get`); `:as` combines with
//!   `:keys` freely; `:strs`/`:syms`/`:or` are explicitly unsupported;
//! - patterns nest arbitrarily;
//! - `loop` keeps the strict symbol-only binding contract (`recur`
//!   cannot re-bind a pattern);
//! - manufactured names carry the reserved `%` prefix; dispatch and
//!   extraction read the base-env primitives `count`/`=`/`>=`/`get`/
//!   `slice`/`apply`/`list`/`vector`/`error!` — rebinding those names
//!   breaks the generated code, exactly as rebinding them breaks any
//!   program that calls them.

use std::path::PathBuf;
use std::sync::Arc;

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::bytecode;
use zio_core::context::EvalContext;
use zio_core::error::EvalError;
use zio_core::interpreter;
use zio_core::io::BufferIoHost;
use zio_core::value::Value;

fn context() -> (EvalContext, Arc<BufferIoHost>) {
    let io = Arc::new(BufferIoHost::new());
    let roots = ModuleRoots::new_with_io(vec![PathBuf::from("/contracts")], io.as_ref())
        .expect("virtual module root");
    let ctx = bootstrap::language_context_with_io(roots, io.clone()).expect("language context");
    (ctx, io)
}

fn eval_on_faces(ctx: &EvalContext, src: &str) -> Vec<Result<Value, EvalError>> {
    vec![
        bootstrap::eval_source(ctx, "probe", src),
        interpreter::eval_source(ctx, "probe", src),
        bytecode::run_source(ctx, "probe", src),
    ]
}

fn assert_faces_value(src: &str, expected: &str) {
    let (ctx, _io) = context();
    for (face, result) in eval_on_faces(&ctx, src).into_iter().enumerate() {
        let value = result.unwrap_or_else(|e| panic!("face {face}: {src} failed: {e}"));
        assert_eq!(value.to_string(), expected, "face {face}: {src}");
    }
}

fn assert_faces_error(src: &str, needle: &str) {
    let (ctx, _io) = context();
    for (face, result) in eval_on_faces(&ctx, src).into_iter().enumerate() {
        let error = result.expect_err(&format!("face {face}: {src} should fail"));
        assert!(
            error.to_string().contains(needle),
            "face {face}: {src} -> {error} (missing \"{needle}\")"
        );
    }
}

// ── 审核 A.3 的报错用例（转绿） ──────────────────────────────────────

#[test]
fn audit_let_vector_binding() {
    assert_faces_value("(let (([a b] [1 2])) (+ a b))", "3");
}

#[test]
fn audit_fn_vector_parameter() {
    assert_faces_value("((fn ([p q]) (+ p q)) [4 5])", "9");
}

// ── 向量模式 ─────────────────────────────────────────────────────────

#[test]
fn rest_and_as_combine_in_vector_patterns() {
    assert_faces_value(
        "(let (([a &rest c :as all] [1 2 3 4])) [a c all])",
        "[1 (2 3 4) [1 2 3 4]]",
    );
}

#[test]
fn rest_collects_a_list_even_from_a_vector() {
    assert_faces_value("(let (([a &rest c] [1 2 3])) (list? c))", "true");
    assert_faces_value("(let (([a &rest c] [1 2 3])) c)", "(2 3)");
    // ADR-053: the empty rest is nil — the empty proper list and nil
    // are one value (CL `'()` = nil).
    assert_faces_value("(let (([a &rest c] [1])) c)", "nil");
}

#[test]
fn bare_ampersand_in_vector_destructuring_is_refused() {
    assert_faces_error("(let (([a & c] [1 2 3])) c)", "write &rest name");
}

#[test]
fn short_collections_are_refused_with_the_typed_index_error() {
    assert_faces_error(
        "(let (([a b] [1])) a)",
        "index out of bounds: index 1 but length is 1",
    );
    assert_faces_error(
        "((fn ([a b]) a) [1])",
        "index out of bounds: index 1 but length is 1",
    );
}

#[test]
fn surplus_elements_are_dropped() {
    assert_faces_value("(let (([a] [1 2 3])) a)", "1");
    assert_faces_value("(let (([] [1 2])) :ok)", ":ok");
}

#[test]
fn list_initializers_destructure_like_vectors() {
    assert_faces_value("(let (([a b] (list 1 2))) (+ a b))", "3");
}

#[test]
fn as_binds_the_whole_value() {
    assert_faces_value("(let (([a b :as all] [1 2])) all)", "[1 2]");
}

// ── map 模式 ─────────────────────────────────────────────────────────

#[test]
fn keys_and_as_combine_on_map_patterns() {
    assert_faces_value(
        "(let (({:keys [x y] :as m} {:x 1 :y 2})) [x y (count m)])",
        "[1 2 2]",
    );
}

#[test]
fn missing_keys_bind_nil() {
    assert_faces_value(
        "(let (({:keys [a missing]} {:a 1})) [a missing])",
        "[1 nil]",
    );
}

#[test]
fn strs_syms_or_are_explicitly_unsupported() {
    assert_faces_error(
        "(let (({:or [x]} {:x 1})) x)",
        "map destructuring supports :keys and :as; :or is not supported yet",
    );
}

// ── 嵌套 ─────────────────────────────────────────────────────────────

#[test]
fn nested_vector_patterns() {
    assert_faces_value("(let (([[a b] c] [[1 2] 3])) (+ a b c))", "6");
}

#[test]
fn map_pattern_inside_vector_pattern() {
    assert_faces_value("(let (([{:keys [x]} y] [{:x 1} 2])) (+ x y))", "3");
}

// ── fn/defn 参数面 ───────────────────────────────────────────────────

#[test]
fn fn_parameters_destructure_vectors_and_maps_together() {
    assert_faces_value(
        "(do (defun s ([a b] {:keys [k]}) (+ a b k)) (s [1 2] {:k 3}))",
        "6",
    );
}

#[test]
fn rest_parameter_accepts_a_name_only() {
    // ADR-096 S3 / ADR-097 A2: `&optional`/`&rest`/`&key` items take a
    // NAME; a destructuring pattern there is a definition-time refusal.
    assert_faces_error(
        "(do (defun r (a &rest [b c]) [a b c]) (r 1 2 3))",
        "destructuring pattern",
    );
    // The named rest itself still collects the tail as a list.
    assert_faces_value(
        "(do (defun r (a &rest tail) [a tail]) (r 1 2 3))",
        "[1 (2 3)]",
    );
}

#[test]
fn as_binds_inside_fn_parameters() {
    assert_faces_value(
        "(do (defun as2 ([a b :as all]) [a b all]) (as2 [1 2 3]))",
        "[1 2 [1 2 3]]",
    );
}

#[test]
fn let_star_shares_the_same_destructuring() {
    assert_faces_value("(let* ((x 1) ([a b] [x 2])) (+ a b x))", "4");
}

// ── 边界 ─────────────────────────────────────────────────────────────

#[test]
fn loop_keeps_the_strict_symbol_binding_contract() {
    // loop + recur cannot re-bind a pattern; the strict parser stays.
    assert_faces_error("(loop (([a] [1])) a)", "must be a symbol");
}

#[test]
fn non_sequential_patterns_are_rejected() {
    assert_faces_error("(let ((5 x)) x)", "binding name must be a symbol");
}

#[test]
fn multi_arity_clauses_destructure_per_clause() {
    // Clauses of different arities, each destructuring its own params:
    // dispatch by count first, extraction inside the selected clause.
    assert_faces_value(
        "(do (defun f (([a b] c) (+ a b c)) ((x) (* x 2))) [(f [1 2] 3) (f 21)])",
        "[6 42]",
    );
}

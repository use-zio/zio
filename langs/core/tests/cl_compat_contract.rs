//! CL shape compatibility contract (0.3 L4): the `std.cl` module —
//! `defun`, `defvar`, `defparameter`, `defconstant`, `labels`, `flet`,
//! `dolist`, `prog1`, `prog2`, `ignore-errors`, plus the core
//! `when-let`/`if-let` re-export — loaded through `(require :std.cl)`,
//! exercised on all three semantic faces.
//!
//! Faces differ in sequencing for module loads: the tree-walk evaluator
//! and the self-hosted meta evaluator run require + use in one source
//! (require imports at its evaluation point), while the compiled face
//! needs the require unit executed first and the macro-using probe
//! compiled afterwards (macro expansion happens at compile time).
//!
//! Pinned semantics (each doc'd in libs/std/cl.zio):
//! - defun is defn under a CL name; the parameter shape is zio's VECTOR
//!   and a CL paren list is refused with a message that says so;
//! - defvar keeps an existing binding (the init is not even evaluated),
//!   defparameter always rebinds, and defconstant is same-value
//!   idempotent on the COMPUTED initializer value (the initializer runs
//!   even when already bound) with a typed rejection for a different
//!   value — R-EVAL-10 on all three faces;
//! - labels/flet are letfn: sequential binding, no mutual-reference
//!   promise, non-list specs refused;
//! - dolist walks [x coll] once per element (nil elements included),
//!   returns nil, rejects other binding shapes;
//! - prog1/prog2 return the guarded expression's value, evaluated once;
//! - ignore-errors is the try/catch expansion: body value on success,
//!   nil on any error, the error object never returned.

use std::path::PathBuf;
use std::sync::Arc;

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::bytecode;
use zio_core::context::EvalContext;
use zio_core::error::EvalError;
use zio_core::interpreter;
use zio_core::io::BufferIoHost;
use zio_core::value::Value;

const CL_MODULE_SOURCE: &str = include_str!("../../../libs/std/cl.zio");

fn context() -> (EvalContext, Arc<BufferIoHost>) {
    let io = Arc::new(BufferIoHost::with_files(vec![(
        "/contracts/std/cl.zio".into(),
        CL_MODULE_SOURCE.into(),
    )]));
    let roots = ModuleRoots::new_with_io(vec![PathBuf::from("/contracts")], io.as_ref())
        .expect("virtual module root");
    let ctx = bootstrap::language_context_with_io(roots, io.clone()).expect("language context");
    (ctx, io)
}

/// The module must load through the real resolver on every face: the
/// require unit runs first (all faces), then the probe evaluates
/// against the imported names.
fn eval_cl_faces(probe: &str) -> Vec<Result<Value, EvalError>> {
    let (ctx, _io) = context();
    let mut faces = Vec::new();
    // face 1: tree-walk evaluator — require and use in one source
    faces.push(bootstrap::eval_source(
        &ctx,
        "probe-tree",
        &format!("(require :std.cl)\n{probe}"),
    ));
    // face 2: self-hosted meta evaluator — same source shape
    faces.push(interpreter::eval_source(
        &ctx,
        "probe-meta",
        &format!("(require :std.cl)\n{probe}"),
    ));
    // face 3: compiled frontend + VM — require is a runtime op, so the
    // require unit executes before the probe unit compiles.
    let loaded = bytecode::compile_source(&ctx, "cl-require", "(require :std.cl)")
        .and_then(|m| bytecode::execute_module(&ctx, &m));
    faces.push(loaded.and_then(|_| {
        bytecode::compile_source(&ctx, "probe-vm", probe)
            .and_then(|m| bytecode::execute_module(&ctx, &m))
    }));
    faces
}

fn assert_faces_value(probe: &str, expected: &str) {
    for (face, result) in eval_cl_faces(probe).into_iter().enumerate() {
        let value = result.unwrap_or_else(|e| panic!("face {face}: {probe} failed: {e}"));
        assert_eq!(value.to_string(), expected, "face {face}: {probe}");
    }
}

fn assert_faces_error(probe: &str, needle: &str) {
    for (face, result) in eval_cl_faces(probe).into_iter().enumerate() {
        let error = result.expect_err(&format!("face {face}: {probe} should fail"));
        assert!(
            error.to_string().contains(needle),
            "face {face}: {probe} -> {error} (missing \"{needle}\")"
        );
    }
}

// ── the require itself ───────────────────────────────────────────────

#[test]
fn require_loads_the_module_and_exports_cover_the_set() {
    // ADR-044 L1 增补注: labels/flet retired with their shadowing macros —
    // native special forms are not module exports; the set shrinks 8 → 6.
    assert_faces_value(
        "(count (filter #'some? [(some? #'dolist) (some? #'prog1) (some? #'prog2)
                               (some? #'ignore-errors) (some? when-let) (some? if-let)]))",
        "6",
    );
}

#[test]
fn require_alias_map_exposes_the_exports() {
    // Macro values are inspected, not invoked, through the alias map —
    // a compound head is not a macro call site in zio.
    assert_faces_value("(require :std.cl :as cl) (some? (get cl :dolist))", "true");
}

#[test]
fn require_qualified_fallback_exposes_the_exports() {
    assert_faces_value("(require :std.cl) (some? #'std.cl/dolist)", "true");
}

// ── defun ────────────────────────────────────────────────────────────

#[test]
fn defun_defines_a_function() {
    assert_faces_value("(defun square [x] (* x x)) (square 4)", "16");
}

#[test]
fn defun_takes_a_rest_parameter_like_defn() {
    assert_faces_value(
        "(defun join [sep & xs] (apply #'str (interpose sep xs))) (join \"-\" 1 2 3)",
        "\"1-2-3\"",
    );
}

#[test]
fn defun_paren_parameters_work_through_the_core_form() {
    // 0.4 fusion (ADR-044): defun is a core special form whose paren
    // lambda-list is legal — the old cl.zio vector-coercion refusal is
    // retired with the macro.
    assert_faces_value("(defun bad (x) x) (bad 7)", "7");
}

// ── defvar / defparameter / defconstant ──────────────────────────────

#[test]
fn defvar_binds_when_unbound() {
    assert_faces_value("(defvar tuned 10) tuned", "10");
}

#[test]
fn defvar_keeps_an_existing_binding_without_evaluating_the_init() {
    assert_faces_value(
        "(def tuned 99) (defvar tuned (error! 'should-not-run)) tuned",
        "99",
    );
}

#[test]
fn defparameter_always_rebinds() {
    assert_faces_value("(def p 5) (defparameter p 7) p", "7");
}

#[test]
fn defconstant_same_value_is_idempotent_and_different_value_is_rejected() {
    // 0.4 core defconstant (B4), R-EVAL-10: same-value redefinition is
    // idempotent, a different value is the CL typed rejection — pinned on
    // all three faces (the compiled face compares at runtime through
    // [:define-constant], no face filter).
    let ctx_cl = |probe: &str| format!("(require :std.cl)\n{probe}");
    for (face, result) in eval_cl_faces(&ctx_cl(
        "(defconstant limit 100) (defconstant limit 100) limit",
    ))
    .into_iter()
    .enumerate()
    {
        let value = result.unwrap_or_else(|e| panic!("face {face}: {e}"));
        assert_eq!(value.to_string(), "100", "face {face}");
    }
    for (face, result) in eval_cl_faces(&ctx_cl("(defconstant limit 100) (defconstant limit 200)"))
        .into_iter()
        .enumerate()
    {
        let error = format!(
            "{}",
            result.expect_err(&format!("face {face}: must reject"))
        );
        assert!(
            error.contains("already bound to a different value"),
            "face {face}: {error}"
        );
    }
}

#[test]
fn defconstant_in_a_lexical_scope_is_idempotent_and_rejected() {
    // R-EVAL-10 in a lexical scope: the definition lands in the reserved
    // local slot ([:define-constant-local] on the compiled face) — a
    // same-value redefinition is idempotent, a different value is the
    // same typed rejection, all three faces.
    assert_faces_value("(defn f [] (defconstant k 5) (defconstant k 5) k) (f)", "5");
    assert_faces_error(
        "(defn f [] (defconstant k 5) (defconstant k 6) k) (f)",
        "already bound to a different value",
    );
}

#[test]
fn defconstant_under_an_outer_same_name_keeps_the_outer_binding() {
    // 先外层同名: an outer binding seen first makes a same-value lexical
    // defconstant a NO-OP — the slot must keep aliasing the outer cell
    // (no fresh local binding), so a later set! through it is visible
    // outside the function on both reads.
    assert_faces_value(
        "(def x 1) (defn f [] (defconstant x 1) (set! x 42) x) (list (f) x)",
        "(42 42)",
    );
}

#[test]
fn a_rejected_defconstant_leaves_the_original_binding_untouched() {
    // 拒绝时不改原状态: the typed refusal installs nothing and rebinds
    // nothing — the original value survives on the global and in the
    // lexical shadow alike.
    assert_faces_value(
        "(defconstant limit 100) (ignore-errors (defconstant limit 200)) limit",
        "100",
    );
    assert_faces_value(
        "(def x 1) (defn f [] (defconstant x 2)) (ignore-errors (f)) x",
        "1",
    );
}

#[test]
fn a_same_value_defconstant_never_overwrites_the_doc() {
    // doc 不覆盖: the documentation attaches only on the fresh-bind
    // path; a same-value redefinition with a different comment above it
    // keeps the original documentation.
    assert_faces_value(
        ";; Original constant doc.\n(defconstant limit 100)\n;; A later comment that must not stick.\n(defconstant limit 100)\n(if (= (documentation 'limit) \"Original constant doc.\") 1 (error! 'doc-overwritten))",
        "1",
    );
}

#[test]
fn defconstant_compares_the_computed_value_not_the_source_form() {
    // 计算同值: the same-value check compares the initializer's COMPUTED
    // value — a redefinition whose source form differs but evaluates to
    // the bound value is idempotent on all three faces, global and
    // lexical alike.
    assert_faces_value(
        "(defconstant limit 100) (defconstant limit (+ 50 50)) limit",
        "100",
    );
    assert_faces_value(
        "(defn f [] (defconstant k (* 2 3)) (defconstant k (+ 4 2)) k) (f)",
        "6",
    );
}

#[test]
fn defconstant_initializer_runs_on_a_computed_same_value_redefinition() {
    // 检测表达式确实执行并返回实际绑定: the detection initializer really
    // evaluates on every face (the side effect lands), the comparison
    // sees its computed value, and the form returns the actual binding.
    assert_faces_value(
        "(def hits (make-cell 0)) (defconstant c 5) \
         (defconstant c (do (cell-set! hits (+ 1 (cell-get hits))) (+ 2 3))) \
         (list c (cell-get hits))",
        "(5 1)",
    );
}

// ── labels / flet ────────────────────────────────────────────────────
// ADR-044 L1 增补注: the std.cl shadowing macros are retired — flet/labels
// are native special forms with CL semantics (flet isolation, labels
// self/mutual recursion, CL lambda-list params). Their contract matrix
// lives in cl_native_contract.rs, evaluated WITHOUT loading std.cl, so a
// std.cl regression cannot mask a native one again.

// ── dolist ───────────────────────────────────────────────────────────

#[test]
fn dolist_walks_every_element_in_order() {
    assert_faces_value(
        "(def acc (make-cell [])) (dolist [x [1 2 3]] (cell-set! acc (vector-conj (cell-get acc) x))) (cell-get acc)",
        "[1 2 3]",
    );
}

#[test]
fn dolist_walks_nil_elements_and_lists() {
    assert_faces_value(
        "(def n (make-cell 0)) (dolist [x [1 nil 2]] (cell-set! n (+ 1 (cell-get n)))) (dolist [x '(a b)] (cell-set! n (+ 1 (cell-get n)))) (cell-get n)",
        "5",
    );
}

#[test]
fn dolist_returns_nil_and_rejects_bad_bindings() {
    assert_faces_value("(nil? (dolist [x [1]] x))", "true");
    assert_faces_error("(dolist [x] 1)", "two-element");
}

// ── prog1 / prog2 ────────────────────────────────────────────────────

#[test]
fn prog1_returns_its_first_value() {
    assert_faces_value("(prog1 1 2 3)", "1");
}

#[test]
fn prog2_returns_its_second_value() {
    assert_faces_value("(prog2 1 2 3)", "2");
}

#[test]
fn prog1_evaluates_its_guarded_expression_exactly_once() {
    assert_faces_value(
        "(def hits (make-cell 0)) (prog1 (cell-set! hits (+ 1 (cell-get hits))) :tail) (cell-get hits)",
        "1",
    );
}

// ── ignore-errors ────────────────────────────────────────────────────

#[test]
fn ignore_errors_returns_nil_on_error() {
    assert_faces_value("(nil? (ignore-errors (error \"boom\")))", "true");
}

#[test]
fn ignore_errors_swallows_typed_runtime_errors_too() {
    assert_faces_value("(nil? (ignore-errors (nth [1 2] 99)))", "true");
}

#[test]
fn ignore_errors_returns_the_body_value_on_success() {
    assert_faces_value("(ignore-errors 1 2)", "2");
}

// ── when-let / if-let re-exports ─────────────────────────────────────

#[test]
fn when_let_reexport_runs_through_the_module() {
    assert_faces_value("(when-let [x 2] (* x 3))", "6");
}

#[test]
fn if_let_reexport_runs_through_the_module() {
    assert_faces_value("(if-let [x nil] :yes :no)", ":no");
}

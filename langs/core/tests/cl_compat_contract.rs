//! Native CL-shaped bindings and core macros on the AST, meta and VM faces.

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::bytecode;
use zio_core::context::EvalContext;
use zio_core::error::EvalError;
use zio_core::interpreter;
use zio_core::value::Value;

fn context() -> EvalContext {
    bootstrap::language_context(ModuleRoots::empty()).expect("language context")
}

fn eval_cl_faces(probe: &str) -> [Result<Value, EvalError>; 3] {
    [
        bootstrap::eval_source(&context(), "probe-tree", probe),
        interpreter::eval_source(&context(), "probe-meta", probe),
        {
            let ctx = context();
            bytecode::compile_source(&ctx, "probe-vm", probe)
                .and_then(|m| bytecode::execute_module(&ctx, &m))
        },
    ]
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

// ── defun ────────────────────────────────────────────────────────────

#[test]
fn defun_defines_a_function() {
    assert_faces_value("(defun square (x) (* x x)) (square 4)", "16");
}

#[test]
fn defun_takes_a_rest_parameter_like_defn() {
    assert_faces_value(
        "(defun join (sep &rest xs) (apply #'str (interpose sep xs))) (join \"-\" 1 2 3)",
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
    assert_faces_value(
        "(defconstant limit 100) (defconstant limit 100) limit",
        "100",
    );
    assert_faces_error(
        "(defconstant limit 100) (defconstant limit 200)",
        "already bound to a different value",
    );
}

#[test]
fn defconstant_in_a_lexical_scope_is_idempotent_and_rejected() {
    // R-EVAL-10 in a lexical scope: the definition lands in the reserved
    // local slot ([:define-constant-local] on the compiled face) — a
    // same-value redefinition is idempotent, a different value is the
    // same typed rejection, all three faces.
    assert_faces_value(
        "(defun f () (defconstant k 5) (defconstant k 5) k) (f)",
        "5",
    );
    assert_faces_error(
        "(defun f () (defconstant k 5) (defconstant k 6) k) (f)",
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
        "(def x 1) (defun f () (defconstant x 1) (set! x 42) x) (list (f) x)",
        "(42 42)",
    );
}

#[test]
fn a_rejected_defconstant_leaves_the_original_binding_untouched() {
    // 拒绝时不改原状态: the typed refusal installs nothing and rebinds
    // nothing — the original value survives on the global and in the
    // lexical shadow alike.
    assert_faces_value(
        "(defconstant limit 100) (try (defconstant limit 200) (catch any nil)) limit",
        "100",
    );
    assert_faces_value(
        "(def x 1) (defun f () (defconstant x 2)) (try (f) (catch any nil)) x",
        "1",
    );
}

#[test]
fn a_same_value_defconstant_never_overwrites_the_doc() {
    // doc 不覆盖: the documentation attaches only on the fresh-bind
    // path; a same-value redefinition with a different comment above it
    // keeps the original documentation.
    // A leading nil keeps the definition comment out of the module header.
    assert_faces_value(
        "nil\n;; Original constant doc.\n(defconstant limit 100)\n;; A later comment that must not stick.\n(defconstant limit 100)\n(if (= (documentation 'limit) \"Original constant doc.\") 1 (error! 'doc-overwritten))",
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
        "(defun f () (defconstant k (* 2 3)) (defconstant k (+ 4 2)) k) (f)",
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

// ── Core prelude macros ────────────────────────────────────────────

#[test]
fn when_let_is_available_from_the_prelude() {
    assert_faces_value("(when-let [x 2] (* x 3))", "6");
}

#[test]
fn if_let_is_available_from_the_prelude() {
    assert_faces_value("(if-let [x nil] :yes :no)", ":no");
}

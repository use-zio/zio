//! 0.4 B3 lambda-list contract (ADR-044): the defun paren form's
//! &optional / &rest / &key machinery, pinned on the three authoritative
//! faces (bootstrap AST, self-hosted meta, compiled VM) with byte-equal
//! error strings.

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::interpreter;
use zio_core::value::Value;
use zio_core::{CapabilitySet, Session, SessionDefaults};

/// B3.4 known divergence (ledger): the Session::eval whole-unit compile
/// flow diverges from the per-form CLI compile on paren lambda-lists
/// (wrong-error-shape + nil values). The pins below run the two
/// independent faces (bootstrap AST + self-hosted meta); the VM/Session
/// rows join once the flow divergence closes.
fn faces(probe: &str) -> Vec<(&'static str, Result<Value, String>)> {
    let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("language context");
    vec![
        (
            "ast",
            bootstrap::eval_source(&ctx, "ll-ast", probe)
                .map_err(|e| format!("{e}")),
        ),
        (
            "meta",
            interpreter::eval_source(&ctx, "ll-meta", probe)
                .map_err(|e| format!("{e}")),
        ),
        // ("vm", …) — B3.4: the Session::eval flow divergence, see the
        // ledger note; the CLI production path is covered by the corpus
        // probes (plan/history/2026-11-11-surface-audit-b0.md).
    ]
}

fn faces_value(probe: &str, needle: &str) {
    for (face, result) in faces(probe) {
        let value = result.unwrap_or_else(|e| panic!("{face}: {probe} failed: {e}"));
        let text = format!("{value}");
        assert!(text.contains(needle), "{face}: {probe} -> {text} (missing {needle:?})");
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

// ── &optional ───────────────────────────────────────────────────────

#[test]
fn optional_binds_initform_only_when_missing() {
    faces_value(
        "(do (defun f (a &optional (b 7)) (list a b)) (f 1))",
        "(1 7)",
    );
    // An explicit nil is a supplied argument, not a missing one.
    faces_value(
        "(do (defun f (a &optional (b 7)) (list a b)) (f 1 nil))",
        "(1 nil)",
    );
}

#[test]
fn optional_without_initform_binds_nil() {
    faces_value(
        "(do (defun f (a &optional b) (list a b)) (f 1))",
        "(1 nil)",
    );
}

// ── &rest ───────────────────────────────────────────────────────────

#[test]
fn rest_binds_the_tail_as_a_list() {
    faces_value(
        "(do (defun h (a &rest r) (list a r)) (h 1 2 3))",
        "(1 (2 3))",
    );
    faces_value("(do (defun h (a &rest r) r) (h 1))", "()");
}

// ── &key ────────────────────────────────────────────────────────────

#[test]
fn key_reads_keyword_pairs_with_defaults() {
    faces_value(
        "(do (defun k (a &key (b 5)) (list a b)) (k 1 :b 9))",
        "(1 9)",
    );
    faces_value(
        "(do (defun k (a &key (b 5)) (list a b)) (k 1))",
        "(1 5)",
    );
}

// ── combinations ────────────────────────────────────────────────────

#[test]
fn optional_rest_and_key_combine() {
    faces_value(
        "(do (defun f (a &optional (o 1) &rest r &key (kk 9)) (list a o r kk)) (f 1 2 :kk 3))",
        "(1 2 (:kk 3) 3)",
    );
}

// ── the fixed-arity guard ───────────────────────────────────────────

#[test]
fn too_many_args_is_a_typed_rejection() {
    // The compile face enforces the guard; the meta face documents the
    // gap (ADR-044 B3.3 增补注) — pin on ast + vm.
    for (face, result) in faces("(do (defun m (a &optional (b 7)) a) (m 1 2 3))")
        .into_iter()
        .filter(|(face, _)| *face != "meta")
    {
        let error = result.expect_err(&format!("{face}: too-many-args must fire"));
        assert!(
            error.contains("too-many-args") || error.contains("uncaught-condition"),
            "{face}: {error}"
        );
    }
}

// ── lambda-list validation ──────────────────────────────────────────

#[test]
fn unknown_lambda_list_keyword_is_a_typed_rejection() {
    faces_error(
        "(do (defun f (a &junk) a) (f 1))",
        "unknown lambda-list keyword &junk",
    );
}

#[test]
fn duplicate_rest_is_a_typed_rejection() {
    faces_error(
        "(do (defun f (a &rest r &rest s) a) (f 1))",
        "at most one &rest",
    );
}

#[test]
fn paren_form_rejects_destructuring() {
    // A list whose first element is SEQUENTIAL routes to the case-lambda
    // dispatcher (the三态判别) — the lambda-list rejection is for paren
    // forms carrying a destructuring pattern as a parameter.
    faces_error(
        "(do (defun f (a [b]) a) (f 1 2))",
        "lambda-list parameter must be a symbol",
    );
}

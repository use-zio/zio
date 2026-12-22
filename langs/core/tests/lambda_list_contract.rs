//! 0.4 B3 lambda-list contract (ADR-044) + L1 增补注 (2026-11-18): the
//! defun paren form's &optional / &rest / &key machinery, pinned on the
//! three authoritative faces (bootstrap AST, self-hosted meta, compiled
//! VM) with the typed diagnostics firing as real conditions everywhere.
//!
//! B3.4 ledger note: the old file pinned only ast + meta, citing a
//! "Session::eval whole-unit compile flow divergence" on the VM face. The
//! audit (CLI probe p7) showed the divergence was the too-many-args guard
//! emitting `(error too-many-args …)` with an UNQUOTED condition name —
//! `error!` evaluates it, so every face surfaced "symbol not found" while
//! the substring assertion matched the error text (false green). With the
//! guard fixed (dispatcher's no-matching-arity arm already quoted) the VM
//! row joins this matrix.

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::interpreter;
use zio_core::value::Value;
use zio_core::{CapabilitySet, Session, SessionDefaults};

fn faces(probe: &str) -> Vec<(&'static str, Result<Value, String>)> {
    let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("language context");
    let session = Session::new(CapabilitySet::empty(), SessionDefaults::default());
    let vm = {
        let r = session.eval("ll-vm", probe);
        match r.error {
            Some(error) => Err(format!("{error}")),
            None => Ok(r.value.expect("vm eval must produce a value")),
        }
    };
    vec![
        (
            "ast",
            bootstrap::eval_source(&ctx, "ll-ast", probe).map_err(|e| format!("{e}")),
        ),
        (
            "meta",
            interpreter::eval_source(&ctx, "ll-meta", probe).map_err(|e| format!("{e}")),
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
    faces_value("(do (defun f (a &optional b) (list a b)) (f 1))", "(1 nil)");
}

// ── &rest ───────────────────────────────────────────────────────────

#[test]
fn rest_binds_the_tail_as_a_list() {
    faces_value(
        "(do (defun h (a &rest r) (list a r)) (h 1 2 3))",
        "(1 (2 3))",
    );
    // ADR-053: the empty rest IS nil — the empty proper list and nil
    // are one value (CL `'()` = nil).
    faces_value("(do (defun h (a &rest r) r) (h 1))", "nil");
}

// ── &key ────────────────────────────────────────────────────────────

#[test]
fn key_reads_keyword_pairs_with_defaults() {
    faces_value(
        "(do (defun k (a &key (b 5)) (list a b)) (k 1 :b 9))",
        "(1 9)",
    );
    faces_value("(do (defun k (a &key (b 5)) (list a b)) (k 1))", "(1 5)");
}

// ── combinations ────────────────────────────────────────────────────

#[test]
fn optional_and_key_combination_is_refused() {
    faces_error(
        "(defun f (a &optional (o 1) &rest r &key (kk 9)) (list a o r kk))",
        "&optional and &key cannot be combined",
    );
    faces_value(
        "(do (defun f (a &rest r &key (kk 9)) (list a r kk)) (f 1 :kk 3))",
        "(1 (:kk 3) 3)",
    );
}

// ── the typed diagnostics (ADR-044 §5, L1 增补注: real conditions) ────

#[test]
fn too_many_args_is_a_typed_condition_on_every_face() {
    // The uncaught-condition surface proves the guard signalled a real
    // condition (the old false green matched the error TEXT of a plain
    // symbol-not-found). All three faces, same category.
    faces_error(
        "(do (defun m (a &optional (b 7)) a) (m 1 2 3))",
        "uncaught-condition",
    );
    faces_error(
        "(do (defun m (a &optional (b 7)) a) (m 1 2 3))",
        "too-many-args",
    );
}

#[test]
fn missing_required_arg_is_a_typed_rejection_on_every_face() {
    // ADR-044 §5 promised the name at the bind entry on every face. The
    // CL lambda-list channel (a table carrying &optional) is where the
    // typed `missing-required-arg` fires; a plain fixed table keeps the
    // generic `wrong argument count` on the AST face (Main ruling) — so
    // the typed name is pinned through the variadic table.
    faces_error(
        "(do (defun g (x &optional (y 2)) (+ x y)) (g))",
        "missing-required-arg",
    );
}

#[test]
fn invalid_keyword_arg_is_a_typed_condition_on_every_face() {
    // An undeclared &key was a silent nil before L1 — language-reference
    // documented the rejection while the code bound nil (audit p5).
    faces_error("(do (defun h (&key a) a) (h :b 1))", "uncaught-condition");
    faces_error("(do (defun h (&key a) a) (h :b 1))", "invalid-keyword-arg");
    // A declared key keeps binding.
    faces_value("(do (defun h (&key a) a) (h :a 2))", "2");
    // Keywords consumed as positional data are not flagged: the scan
    // starts at the key region (after the positionals).
    faces_value("(do (defun h (x &key a) (list x a)) (h :a :a 1))", "(:a 1)");
}

// ── catchability: the conditions are real condition objects ─────────

#[test]
fn the_param_diagnostics_are_catchable_conditions() {
    // try/catch binds the error message; an uncaught condition renders as
    // "uncaught-condition: <name> …payload" — proving the guard fired a
    // real condition that a handler recovered, not a plain error.
    faces_value(
        "(do (defun m (a &optional (b 7)) a) (try (m 1 2 3) (catch any *error*)))",
        "uncaught-condition: too-many-args",
    );
    faces_value(
        "(do (defun h (&key a) a) (try (h :b 1) (catch any *error*)))",
        "uncaught-condition: invalid-keyword-arg",
    );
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
fn paren_form_accepts_required_patterns_and_refuses_vector_tables() {
    // ADR-097 A2: a paren parameter table's REQUIRED slots accept a
    // `[…]`/`{…}` binding pattern — `(a [b])` is two parameters, the
    // second destructured.
    faces_value("(do (defun f (a [b]) (list a b)) (f 1 [2 3]))", "(1 2)");
    // The retired vector PARAMETER TABLE is refused by name.
    faces_error(
        "(do (defun f [a] a) (f 1))",
        "a parameter table must be a parenthesized list",
    );
}

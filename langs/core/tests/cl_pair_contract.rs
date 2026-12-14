//! Pair semantics + CL alias layer contract (ADR-053 决定 1 与 5).
//!
//! The dotted pair is the CL data shape: `(a . b)` is a pair, `cons`
//! accepts any object as its second argument, `cdr` of a one-spine pair
//! is the tail itself, and the empty proper list IS `nil` (CL `'()` =
//! nil). The CL alias layer is native — `eq`/`eql`/`equal`/`equalp`,
//! `length`/`append`/`member`/`list*`/`mapcar` — not a macro layer.
//!
//! Every case runs on the AST face AND the compiled VM face: a pair
//! that reads on one face and vanishes on the other is exactly the
//! regression this contract exists to catch.

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::interpreter;
use zio_core::value::Value;
use zio_core::{CapabilitySet, Session, SessionDefaults};

/// The AST face and the compiled VM face, as (face, result) pairs.
fn faces(probe: &str) -> Vec<(&'static str, Result<Value, String>)> {
    let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("language context");
    let session = Session::new(CapabilitySet::empty(), SessionDefaults::default());
    let vm = {
        let r = session.eval("cl-pair-vm", probe);
        match r.error {
            Some(error) => Err(format!("{error}")),
            None => Ok(r.value.expect("vm eval must produce a value")),
        }
    };
    vec![
        (
            "ast",
            bootstrap::eval_source(&ctx, "cl-pair-ast", probe).map_err(|e| format!("{e}")),
        ),
        (
            "meta",
            interpreter::eval_source(&ctx, "cl-pair-meta", probe).map_err(|e| format!("{e}")),
        ),
        ("vm", vm),
    ]
}

/// Assert that every face produces `expected` (display form).
fn faces_display(probe: &str, expected: &str) {
    for (face, result) in faces(probe) {
        let value = result.unwrap_or_else(|e| panic!("{face}: {probe} failed: {e}"));
        assert_eq!(
            value.to_string(),
            expected,
            "{face}: {probe} produced {value}"
        );
    }
}

/// Assert that EVERY face — including the self-hosted meta evaluator —
/// produces `expected`. Probes here must not need the new literal
/// syntax (pairs built with `cons` are fine: `cons` is a core native
/// every face shares).
fn all_faces_display(probe: &str, expected: &str) {
    for (face, result) in faces(probe) {
        let value = result.unwrap_or_else(|e| panic!("{face}: {probe} failed: {e}"));
        assert_eq!(
            value.to_string(),
            expected,
            "{face}: {probe} produced {value}"
        );
    }
}

/// Assert that every face refuses with an error.
fn faces_refuse(probe: &str) {
    for (face, result) in faces(probe) {
        assert!(
            result.is_err(),
            "{face}: {probe} should be refused, got {:?}",
            result.ok()
        );
    }
}

// ── cons / car / cdr ──────────────────────────────────────────────

#[test]
fn cons_accepts_any_object() {
    all_faces_display("(cons 1 2)", "(1 . 2)");
    all_faces_display("(cons 1 '(2 3))", "(1 2 3)");
    all_faces_display("(cons 1 nil)", "(1)");
    all_faces_display("(cons 1 (cons 2 3))", "(1 2 . 3)");
    all_faces_display("(cons 'a 'b)", "(a . b)");
}

#[test]
fn car_and_cdr_walk_pairs() {
    all_faces_display("(car (cons 1 2))", "1");
    all_faces_display("(cdr (cons 1 2))", "2");
    all_faces_display("(cdr (cons 1 (cons 2 3)))", "(2 . 3)");
    all_faces_display("(cdr (list 1 2))", "(2)");
    all_faces_display("(car (list 1 2))", "1");
    faces_refuse("(car nil)");
    faces_refuse("(car 5)");
}

// ── nil IS the empty list ─────────────────────────────────────────

#[test]
fn nil_is_the_empty_list() {
    all_faces_display("(list)", "nil");
    all_faces_display("(list? nil)", "true");
    faces_display("(list? '(1 . 2))", "false");
    all_faces_display("(list? '(1 2))", "true");
    all_faces_display("(length nil)", "0");
    all_faces_display("(length '(1 2 3))", "3");
    all_faces_display("(append)", "nil");
    all_faces_display("(append nil nil)", "nil");
}

#[test]
fn length_refuses_improper_lists() {
    faces_refuse("(length (cons 1 2))");
    all_faces_display("(length [1 2])", "2");
    all_faces_display("(length \"abc\")", "3");
}

// ── append / list* / member ───────────────────────────────────────

#[test]
fn append_takes_any_last_argument() {
    all_faces_display("(append '(1 2) '(3))", "(1 2 3)");
    all_faces_display("(append '(1 2) 3)", "(1 2 . 3)");
    all_faces_display("(append nil 5)", "5");
    all_faces_display("(append '(1 2) (cons 3 4))", "(1 2 3 . 4)");
    all_faces_display("(append '(1) '(2) '(3))", "(1 2 3)");
}

#[test]
fn list_star_builds_pairs() {
    all_faces_display("(list* 1 2 3)", "(1 2 . 3)");
    all_faces_display("(list* 1 2)", "(1 . 2)");
    all_faces_display("(list* 1)", "1");
}

#[test]
fn member_returns_the_tail_sublist() {
    all_faces_display("(member 2 '(1 2 3))", "(2 3)");
    all_faces_display("(member 9 '(1 2 3))", "nil");
    all_faces_display("(member 1 '(1 2 3))", "(1 2 3)");
    // eql semantics: the needle must match by type and value.
    all_faces_display("(member 1 '(1.0 2))", "nil");
}

// ── the equality family ───────────────────────────────────────────

#[test]
fn cl_equality_spellings() {
    all_faces_display("(eq 'a 'a)", "true");
    all_faces_display("(eql 1 1)", "true");
    all_faces_display("(eql 1 1.0)", "false");
    faces_display("(eql 1/2 1/2)", "true");
    faces_display("(eql 1/2 0.5)", "false");
    all_faces_display("(equal '(1 2) '(1 2))", "true");
    all_faces_display("(equalp 1 1.0)", "true");
    all_faces_display("(equalp \"ABC\" \"abc\")", "true");
    all_faces_display("(equalp '(1 2) '(1 2))", "true");
    all_faces_display("(equalp \"abc\" \"abd\")", "false");
}

// ── quoted pairs and form position ────────────────────────────────

#[test]
fn quoted_pairs_are_data() {
    faces_display("'(1 . 2)", "(1 . 2)");
    faces_display("'(1 2 . 3)", "(1 2 . 3)");
    faces_display("(car '(1 . 2))", "1");
    // A pair in form position is a typed refusal, not a silent list.
    faces_refuse("(1 . 2)");
}

#[test]
fn quasiquote_keeps_the_tail_position() {
    // The unquote yields a list, so the pair flattens (CL agrees:
    // `(a . ,(list 1 2))` is (A 1 2)).
    faces_display("`(a . ,(list 1 2))", "(a 1 2)");
    faces_display("`(a . ,(+ 1 2))", "(a . 3)");
}

#[test]
fn apply_spreads_a_dotted_argument_list() {
    faces_display("(apply #'+ '(1 2 . 3))", "6");
    faces_display("(apply #'list '(1 2 . 3))", "(1 2 3)");
}

#[test]
fn mapcar_is_the_cl_spelling_of_map() {
    all_faces_display("(mapcar (fn (x) (* x x)) '(1 2 3))", "(1 4 9)");
    all_faces_display("(map (fn (x) (* x x)) '(1 2 3))", "(1 4 9)");
}

#[test]
fn pairs_are_hashable_keys() {
    // The spine handle is the identity, so a pair works as a map key
    // and comes back structurally equal.
    all_faces_display(
        "(let ((m (hash-map (cons 1 2) :found))) (get m (cons 1 2)))",
        ":found",
    );
}

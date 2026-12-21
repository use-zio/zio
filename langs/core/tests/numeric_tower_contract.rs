//! Numeric tower contract (ADR-053 决定 2 与 3).
//!
//! The tower is: exact integers (machine + bigint) → rationals →
//! floats → complexes. Rationals are exact and reduced; complexes carry
//! two REAL parts of the same exactness class. The breaking flips are
//! pinned here: exact division `(/ 3 2)` → `3/2`, floor `mod` with a
//! new truncated `rem`, and `sqrt` of a negative real → a complex.

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::interpreter;
use zio_core::value::Value;
use zio_core::{CapabilitySet, Session, SessionDefaults};

fn faces(probe: &str) -> Vec<(&'static str, Result<Value, String>)> {
    let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("language context");
    let session = Session::new(CapabilitySet::empty(), SessionDefaults::default());
    let vm = {
        let r = session.eval("tower-vm", probe);
        match r.error {
            Some(error) => Err(format!("{error}")),
            None => Ok(r.value.expect("vm eval must produce a value")),
        }
    };
    vec![
        (
            "ast",
            bootstrap::eval_source(&ctx, "tower-ast", probe).map_err(|e| format!("{e}")),
        ),
        (
            "meta",
            interpreter::eval_source(&ctx, "tower-meta", probe).map_err(|e| format!("{e}")),
        ),
        ("vm", vm),
    ]
}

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

fn faces_refuse(probe: &str) {
    for (face, result) in faces(probe) {
        assert!(
            result.is_err(),
            "{face}: {probe} should be refused, got {:?}",
            result.ok()
        );
    }
}

// ── literals ─────────────────────────────────────────────────────

#[test]
fn rational_literals_are_exact_and_reduced() {
    faces_display("1/2", "1/2");
    faces_display("-3/4", "-3/4");
    faces_display("1/-2", "-1/2");
    faces_display("2/4", "1/2");
    faces_display("4/2", "2");
    faces_display("0/5", "0");
    faces_refuse("1/0");
}

#[test]
fn complex_literals_normalize() {
    faces_display("#c(1 2)", "#c(1 2)");
    faces_display("#C(1 2)", "#c(1 2)");
    // An exactly-zero imaginary part is the real part (CL).
    faces_display("#c(3 0)", "3");
    // A float part floats BOTH halves (type-preserving Display: 1.0, 2.0, 0.0).
    faces_display("#c(1.0 2)", "#c(1.0 2.0)");
    faces_display("#c(3 0.0)", "#c(3.0 0.0)");
}

// ── exact division ───────────────────────────────────────────────

#[test]
fn division_is_exact() {
    faces_display("(/ 3 2)", "3/2");
    faces_display("(/ 6 2)", "3");
    faces_display("(/ 7 -2)", "-7/2");
    faces_display("(/ 1.0 2)", "0.5");
    faces_refuse("(/ 1 0)");
}

#[test]
fn exact_arithmetic_stays_exact() {
    faces_display("(+ 1/2 1/3)", "5/6");
    faces_display("(* 1/2 4)", "2");
    faces_display("(+ 1/2 1)", "3/2");
    faces_display("(- 1/2 1/2)", "0");
    // A rational times a float is a float (type-preserving Display: 1.0).
    faces_display("(* 1/2 2.0)", "1.0");
    faces_display("(* 1/2 0.5)", "0.25");
}

// ── equality across the tower ────────────────────────────────────

#[test]
fn equality_is_structural_within_a_tower_level() {
    // ADR-087 决定 3: `=` is the structural equivalence 100% bound to
    // the Map/Set Hash — exact numbers compare among themselves, and
    // exact vs float sits on the exact/inexact boundary, so the old
    // cross-type trues are now false (the cross-type question is
    // `==`'s). The signed zeros are one float value.
    faces_display("(= 1/2 1/2)", "true");
    faces_display("(= 1/2 0.5)", "false");
    faces_display("(= 2 2.0)", "false");
    faces_display("(= 0.0 -0.0)", "true");
    faces_display("(= #c(1 2) #c(1 2))", "true");
    faces_display("(= #c(1 2) #c(1 3))", "false");
    // A complex never equals a real — the value layer keeps them
    // apart, and the map key hash agrees.
    faces_display("(= #c(3.0 0.0) 3.0)", "false");
}

#[test]
fn ordering_stays_real() {
    faces_display("(< 1/2 0.6)", "true");
    faces_display("(max 1/2 1/3)", "1/2");
    // A complex with a zero imaginary part IS a real number (#c(1 0) is
    // the integer 1), so the refusal needs a genuine two-part value.
    faces_display("(< #c(1 0) 2)", "true");
    faces_refuse("(< #c(1 2) 2)");
}

// ── complex arithmetic ───────────────────────────────────────────

#[test]
fn complex_arithmetic() {
    faces_display("(+ #c(1 2) #c(3 4))", "#c(4 6)");
    faces_display("(- #c(1 2) #c(1 2))", "0");
    faces_display("(* #c(1 2) 3)", "#c(3 6)");
    // The product of two imaginaries is a real (CL normalizes).
    faces_display("(* #c(0 1) #c(0 1))", "-1");
}

#[test]
fn abs_and_sqrt_climb_the_tower() {
    faces_display("(abs #c(3 4))", "5");
    faces_display("(abs -3)", "3");
    faces_display("(abs -1/2)", "1/2");
    faces_display("(sqrt 4)", "2.0");
    faces_display("(sqrt -1)", "#c(0 1)");
    faces_display("(sqrt -4)", "#c(0 2)");
}

// ── mod / rem and the rounding family ────────────────────────────

#[test]
fn mod_is_floor_and_rem_is_truncated() {
    faces_display("(mod -7 3)", "2");
    faces_display("(mod 7 -3)", "-2");
    faces_display("(mod 7 3)", "1");
    faces_display("(rem -7 3)", "-1");
    faces_display("(rem 7 3)", "1");
    faces_display("(mod 7.5 2)", "1.5");
    faces_display("(mod 7/2 2)", "3/2");
    faces_refuse("(mod 7 0)");
    faces_refuse("(rem 7 0)");
}

#[test]
fn rounding_family() {
    faces_display("(floor 1.7)", "1.0");
    faces_display("(ceiling 1.2)", "2.0");
    faces_display("(truncate -1.7)", "-1.0");
    faces_display("(round 2.5)", "2.0");
    faces_display("(round 3.5)", "4.0");
    faces_display("(floor 7/2)", "3");
    faces_display("(truncate 7/2)", "3");
    faces_display("(floor -1/2)", "-1");
    faces_display("(truncate -1/2)", "0");
}

// ── the tower's predicates ───────────────────────────────────────

#[test]
fn tower_predicates() {
    faces_display("(rational? 1)", "true");
    faces_display("(rational? 1/2)", "true");
    faces_display("(complex? #c(1 2))", "true");
    faces_display("(complex? 1)", "false");
    faces_display("(number? 1/2)", "true");
    faces_display("(number? #c(1 2))", "true");
    faces_display("(integer? 1/2)", "false");
    faces_display("(integer? 1)", "true");
    faces_display("(1+ 1)", "2");
    faces_display("(1+ 1.5)", "2.5");
    faces_display("(1+ 1/2)", "3/2");
}

// ── transcendental functions ─────────────────────────────────────

/// The trans family is inexact by nature, so the three faces assert
/// through a relative-tolerance predicate instead of pinned strings.
fn faces_close(probe: &str, expected: f64) {
    for (face, result) in faces(probe) {
        let value = result.unwrap_or_else(|e| panic!("{face}: {probe} failed: {e}"));
        let Value::Float(got) = value else {
            panic!("{face}: {probe} produced {value}, expected a float")
        };
        assert!(
            (got - expected).abs() <= 1e-12 * f64::max(1.0, expected.abs()),
            "{face}: {probe} produced {got}, expected {expected}"
        );
    }
}

#[test]
fn transcendental_constants_and_ids() {
    faces_close("(pi)", std::f64::consts::PI);
    faces_close("(e)", std::f64::consts::E);
    faces_display("(cos 0)", "1.0");
    faces_display("(exp 0)", "1.0");
    faces_display("(log 1)", "0.0");
    faces_close("(sin (/ (pi) 2))", 1.0);
    faces_close("(atan2 1 1)", std::f64::consts::FRAC_PI_4);
    faces_close("(atan2 0 -1)", std::f64::consts::PI);
    faces_display("(pow 2 10)", "1024.0");
    faces_display("(log10 1000)", "3.0");
    faces_display("(log (exp 2))", "2.0");
}

#[test]
fn transcendental_negative_domains_climb_to_complex() {
    // The sqrt convention: a restricted real domain answers with the
    // complex principal value on every face.
    faces_display("(log -1)", "#c(0.0 3.141592653589793)");
    faces_display("(sqrt -1)", "#c(0 1)");
    faces_refuse("(log 0)");
    faces_refuse("(atan2 0 0)");
    faces_refuse("(pi 1)");
    faces_refuse("(atan2 1 2 3)");
}

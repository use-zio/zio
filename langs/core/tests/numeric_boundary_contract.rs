//! WP-01 numeric boundary contract: every numeric literal the program
//! writes either keeps its exact value through the whole chain
//! (read → compile → wire → VM → image) or is refused where it was
//! written, with the original span. Nothing silently rewrites a
//! literal into an approximation.
//!
//! The authoritative execution path is the VM (ADR-021); reader-level
//! refusals run through the shared parse boundary, arithmetic and
//! comparison through compiled VM modules, persistence through the
//! wire and image formats.

use std::path::PathBuf;
use std::sync::Arc;

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::bytecode;
use zio_core::context::EvalContext;
use zio_core::error::EvalError;
use zio_core::image::{self, ImageLimits};
use zio_core::value::Value;

const SOURCE: &str = "numeric-boundary-contract.zio";

fn context() -> EvalContext {
    let io = Arc::new(zio_core::io::BufferIoHost::new());
    let roots = ModuleRoots::new_with_io(vec![PathBuf::from("/contracts")], io.as_ref())
        .expect("virtual module root");
    bootstrap::language_context_with_io(roots, io.clone()).expect("language context")
}

/// Run on the VM path (compile → execute, the ADR-021 default).
fn run(source: &str) -> Result<Value, EvalError> {
    let ctx = context();
    bytecode::run_source(&ctx, SOURCE, source)
}

fn contract(source: &str, expected: Value) {
    let actual = run(source).unwrap_or_else(|error| panic!("{source}\n{error:?}"));
    assert_eq!(actual, expected, "{source}");
}

fn integers(values: &[i64]) -> Value {
    Value::Vector(Arc::new(
        values.iter().copied().map(Value::Integer).collect(),
    ))
}

// ── reader: i64 boundaries ─────────────────────────────────────────

#[test]
fn i64_endpoints_read_back_exactly() {
    contract(
        "[9223372036854775807 -9223372036854775808 0]",
        integers(&[9223372036854775807, -9223372036854775808, 0]),
    );
}

#[test]
fn integer_syntax_beyond_i64_is_exact_not_approximated() {
    // ADR-028 细则 (2026-11-07) flips this contract's transition policy:
    // the reader used to refuse (WP-01) so the literal could never become
    // an approximate f64; the adopted rule is the exact value itself.
    // Still never an approximation — now with every digit kept.
    for (literal, expected) in [
        ("9223372036854775808", "9223372036854775808"), // i64::MAX + 1
        ("-9223372036854775809", "-9223372036854775809"), // i64::MIN - 1
        ("99999999999999999999", "99999999999999999999"),
    ] {
        contract(&format!("(bigint? {literal})"), Value::Boolean(true));
        let printed = run(literal).unwrap_or_else(|error| panic!("{literal}\n{error:?}"));
        assert_eq!(
            printed.to_string(),
            expected,
            "{literal} must keep every digit exactly"
        );
    }
    // The exact value flows through a compiled form unchanged.
    contract(
        "(defun later ()\n  (+ 1 9223372036854775808))\n(later)",
        Value::BigInt(Arc::new("9223372036854775809".parse().unwrap())),
    );
}

#[test]
fn two_pow_53_neighborhood_stays_integral_and_exact() {
    contract(
        "[(integer? 9007199254740992)\n\
         \x20 (integer? 9007199254740993)\n\
         \x20 (+ 9007199254740993 -1)\n\
         \x20 (- 9007199254740993 9007199254740992)]",
        Value::Vector(Arc::new(
            vec![
                Value::Boolean(true),
                Value::Boolean(true),
                Value::Integer(9007199254740992),
                Value::Integer(1),
            ]
            .into(),
        )),
    );
}

#[test]
fn float_syntax_still_reads_as_float() {
    contract(
        "[1.5 -2.5e-1 1e3 .5 0.1]",
        Value::Vector(Arc::new(
            vec![
                Value::Float(1.5),
                Value::Float(-0.25),
                Value::Float(1000.0),
                Value::Float(0.5),
                Value::Float(0.1),
            ]
            .into(),
        )),
    );
}

#[test]
fn inf_and_nan_stay_symbols() {
    // Rust's f64 parser accepts these tokens; the reader must not.
    contract(
        "[(quote inf) (quote NaN) (quote infinity) (symbol? 'nan)]",
        Value::Vector(Arc::new(
            vec![
                Value::Symbol("inf".into()),
                Value::Symbol("NaN".into()),
                Value::Symbol("infinity".into()),
                Value::Boolean(true),
            ]
            .into(),
        )),
    );
}

// ── arithmetic boundaries ──────────────────────────────────────────

#[test]
fn checked_overflow_is_a_reported_error_not_wraparound() {
    for (source, needle) in [
        ("(+ 9223372036854775807 1)", "integer overflow"),
        ("(- -9223372036854775808 1)", "integer overflow"),
        ("(* 3037000500 3037000500)", "integer overflow"),
        ("(- -9223372036854775808)", "integer overflow"),
        ("(/ 9223372036854775807 0)", "division by zero"),
        ("(/ 0.0 0.0)", "division by zero"),
        // ADR-053: division is exact, so i64::MIN / -1 is the exact
        // 9223372036854775808 — the overflow refusal is retired.
    ] {
        let error = match run(source) {
            Err(error) => error,
            Ok(value) => panic!("{source}\nexpected {needle:?}, got value {value}"),
        };
        assert!(
            error.to_string().contains(needle),
            "{source}\nexpected {needle:?}, got: {error}"
        );
    }
}

#[test]
fn exact_division_and_floor_remainder_hold() {
    // ADR-053: division is exact (5/2 stays a rational) and `mod` is the
    // floor rule — i64::MIN mod -1 is 0 (the divisor divides evenly).
    contract(
        "[(/ 5 2) (/ -5 2) (mod -9223372036854775808 -1)]",
        Value::Vector(Arc::new(
            vec![
                Value::Rational(Arc::new(num_rational::Ratio::new(
                    num_bigint::BigInt::from(5),
                    num_bigint::BigInt::from(2),
                ))),
                Value::Rational(Arc::new(num_rational::Ratio::new(
                    num_bigint::BigInt::from(-5),
                    num_bigint::BigInt::from(2),
                ))),
                Value::Integer(0),
            ]
            .into(),
        )),
    );
}

// ── comparison orders at the edges ─────────────────────────────────

#[test]
fn int_float_ordering_at_i64_edges() {
    // 9223372036854775806.0 rounds to 2^63 in f64, so the integer on
    // the left is strictly smaller; -9223372036854775807.0 rounds to
    // -2^63, so ordering sees it as equal to i64::MIN. The ordering
    // operators stay numeric across tower levels (ADR-053 决定 2);
    // `=` is the structural equivalence (ADR-087 决定 3) — exact and
    // float are different levels, so even a float carrying the same
    // value is not `=`. The cross-type question is `==`'s, which
    // compares the true mathematical values.
    for (source, expected) in [
        ("(> 9223372036854775807 9223372036854775806.0)", "false"),
        ("(< 9223372036854775807 9223372036854775806.0)", "true"),
        ("(<= -9223372036854775808 -9223372036854775807.0)", "true"),
        ("(< -9223372036854775808 -9223372036854775807.0)", "false"),
        // `=` is structural within a level; the exact/inexact boundary
        // answers false at every width, including the float that
        // carries the same number.
        ("(= -9223372036854775808 -9223372036854775808.0)", "false"),
        ("(= 9007199254740993 9007199254740993.0)", "false"),
        ("(= (+ 9007199254740992 1) 9007199254740992.0)", "false"),
        ("(= 2 2.0)", "false"),
        ("(= 2.0 2.0)", "true"),
        // `==` crosses the boundary by true value: 2.0 is exactly 2,
        // 2^53+1 has no exact float, and -2^63 IS exactly i64::MIN —
        // the same fact the ordering cases above pin (<= true, < false).
        ("(== 2 2.0)", "true"),
        ("(== 9007199254740993 9007199254740993.0)", "false"),
        ("(== (+ 9007199254740992 1) 9007199254740992.0)", "false"),
        ("(== -9223372036854775808 -9223372036854775808.0)", "true"),
    ] {
        let value = run(source).unwrap_or_else(|error| panic!("{source}\n{error:?}"));
        assert_eq!(value.to_string(), expected, "{source}");
    }
}

// ── wire: compile artifact round-trip ──────────────────────────────

#[test]
fn wire_roundtrip_keeps_i64_and_float_bits() {
    let ctx = context();
    let source = "[9223372036854775807 -9223372036854775808 0.1 1.5e300]";
    let module = bytecode::compile_source(&ctx, SOURCE, source).unwrap();
    let wire = bytecode::serialize_module(&module).unwrap();
    // Canonical wire: same source compiles to byte-identical JSON, and
    // the artifact round-trips through the wire without value drift.
    let again = bytecode::compile_source(&ctx, SOURCE, source).unwrap();
    assert_eq!(bytecode::serialize_module(&again).unwrap(), wire);
    let restored = bytecode::deserialize_module(&wire).unwrap();
    let expected = Value::Vector(Arc::new(
        vec![
            Value::Integer(9223372036854775807),
            Value::Integer(-9223372036854775808),
            Value::Float(0.1),
            Value::Float(1.5e300),
        ]
        .into(),
    ));
    assert_eq!(bytecode::execute_module(&ctx, &module).unwrap(), expected);
    assert_eq!(bytecode::execute_module(&ctx, &restored).unwrap(), expected);
    // The wire text itself carries the exact integer digits and the
    // float's bits, not a decimal approximation.
    assert!(wire.contains("9223372036854775807"), "{wire}");
    assert!(wire.contains("-9223372036854775808"), "{wire}");
}

// ── image: saved value graph round-trip ────────────────────────────

#[test]
fn image_roundtrip_keeps_i64_and_float_bits() {
    let ctx = context();
    let roots = vec![
        Value::Integer(9223372036854775807),
        Value::Integer(-9223372036854775808),
        Value::Float(0.1),
        Value::Float(-1.5e300),
    ];
    let encoded = image::encode_graph(&roots, &ImageLimits::default()).expect("encode");
    let restored =
        image::restore::restore_image(&ctx, &encoded, &ImageLimits::default()).expect("restore");
    assert_eq!(restored, roots);
}

// ── display: what the program prints is what the value is ──────────

#[test]
fn printing_keeps_exact_digits() {
    for (source, output) in [
        ("(println 9223372036854775807)", "9223372036854775807\n"),
        ("(println -9223372036854775808)", "-9223372036854775808\n"),
        ("(println 9007199254740993)", "9007199254740993\n"),
    ] {
        let io = Arc::new(zio_core::io::BufferIoHost::new());
        let roots = ModuleRoots::new_with_io(vec![PathBuf::from("/contracts")], io.as_ref())
            .expect("virtual module root");
        let ctx = bootstrap::language_context_with_io(roots, io.clone()).expect("context");
        bytecode::run_source(&ctx, SOURCE, source).unwrap_or_else(|e| panic!("{source}\n{e:?}"));
        assert_eq!(io.get_output(), output, "{source}");
    }
}

// ── json boundary ──────────────────────────────────────────────────

#[test]
fn json_integer_boundaries() {
    for (json, expected) in [
        // i64 range arrives exact, both endpoints.
        ("9223372036854775807", "9223372036854775807"),
        ("-9223372036854775808", "-9223372036854775808"),
        (
            "(json-parse \"9223372036854775807\")",
            "9223372036854775807",
        ),
        (
            "(json-parse \"-9223372036854775808\")",
            "-9223372036854775808",
        ),
        // Round-trip through stringify keeps the exact digits.
        (
            "(json-parse (json-stringify 9223372036854775807))",
            "9223372036854775807",
        ),
    ] {
        let source = if json.starts_with('(') {
            json.to_string()
        } else {
            format!("(json-parse \"{json}\")")
        };
        let value = run(&source).unwrap_or_else(|error| panic!("{source}\n{error:?}"));
        assert_eq!(value.to_string(), expected, "{source}");
    }
    // 2^63..2^64 was written as digits and cannot be carried exactly:
    // refused, not retyped as a float.
    let error = run("(json-parse \"9223372036854775808\")")
        .expect_err("beyond-i64 JSON integer is refused");
    assert!(
        error.to_string().contains("exceeds signed 64-bit range"),
        "expected explicit refusal, got: {error}"
    );
}

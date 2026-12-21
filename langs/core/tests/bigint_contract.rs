//! Exact arbitrary-precision integers (ADR-028 细则, 2026-11-07).
//!
//! Each test pins one observable: literal precision through the full
//! chain, contagious exact arithmetic with the machine range unchanged,
//! truncated division, cross-width exact comparison and equality, the
//! predicate/equality matrix, the JSON profile boundary, and the
//! wire/image round trips. The reader's old rejection (WP-01) was the
//! transition policy; the value the program wrote is now exact.

use std::sync::Arc;

use zio_core::io::BufferIoHost;
use zio_core::value::Value;
use zio_core::{CapabilitySet, Session, SessionDefaults, bootstrap, bytecode};

fn session() -> Session {
    Session::new(CapabilitySet::empty(), SessionDefaults::default())
}

fn eval(s: &Session, name: &str, src: &str) -> Value {
    let r = s.eval(name, src);
    assert!(r.error.is_none(), "{name} failed: {:?}", r.error);
    r.value.unwrap()
}

const BIG: &str = "99999999999999999999999999"; // 26 digits, far past i64
const BIG_PLUS_ONE: &str = "100000000000000000000000000";
const TWO_POW_100: &str = "1267650600228229401496703205376";
const NEG_BIG: &str = "-1267650600228229401496703205376";

/// A literal beyond the machine range keeps every digit through
/// read → compile → VM; the value is a bigint, and in-range literals
/// stay machine integers.
#[test]
fn literals_keep_every_digit_and_in_range_stays_machine() {
    let s = session();
    let out = eval(
        &s,
        "literals",
        &format!("(def big {BIG}) [big (bigint? big) (integer? big) (bigint? 5) (integer? 5)]"),
    );
    let v = match &out {
        Value::Vector(v) => v.clone(),
        other => panic!("expected vector, got {other}"),
    };
    assert_eq!(v[0].to_string(), BIG);
    assert_eq!(v[1], Value::Boolean(true));
    assert_eq!(v[2], Value::Boolean(true), "bigint is an exact integer");
    assert_eq!(v[3], Value::Boolean(false), "in-range stays machine");
    assert_eq!(v[4], Value::Boolean(true));

    let out = eval(&s, "neg", NEG_BIG);
    assert_eq!(out.to_string(), NEG_BIG);
    let out = eval(&s, "pow100", TWO_POW_100);
    assert_eq!(out.to_string(), TWO_POW_100);
}

/// Arithmetic with a bigint operand is exact and contagious; two machine
/// integers keep their checked contract (no silent widening).
#[test]
fn arithmetic_is_exact_contagious_and_machine_semantics_unchanged() {
    let s = session();
    let out = eval(
        &s,
        "arith",
        &format!(
            "(def big {BIG})
             [(+ big 1) (- big big) (* 2 big) (+ big -1) (* big 0)]"
        ),
    );
    let v = match &out {
        Value::Vector(v) => v.clone(),
        other => panic!("expected vector, got {other}"),
    };
    assert_eq!(v[0].to_string(), BIG_PLUS_ONE);
    assert_eq!(v[1].to_string(), "0");
    assert_eq!(v[2].to_string(), "199999999999999999999999998");
    assert_eq!(v[3].to_string(), "99999999999999999999999998");
    assert_eq!(v[4].to_string(), "0");

    // Pure-i64 overflow is still a typed error — no silent widening.
    let overflow = s.eval("overflow", "(+ 9223372036854775807 1)");
    assert!(
        overflow.error.is_some(),
        "machine overflow must keep its checked contract: {:?}",
        overflow.value
    );
    // Exact/inexact never crosses silently.
    let mixed = s.eval("mixed", "(+ 99999999999999999999999999 1.5)");
    assert!(mixed.error.is_some(), "bigint × float must be a type error");
    let mixed_cmp = s.eval("mixed-cmp", "(< 99999999999999999999999999 1.5)");
    assert!(
        mixed_cmp.error.is_some(),
        "bigint × float ordering is refused"
    );
}

/// Division is EXACT (ADR-053: `(/ 7 2)` is `7/2`, not `3`), and the
/// remainder follows the floor rule (`mod`) or truncates (`rem`);
/// division by zero stays a typed error.
#[test]
fn division_is_exact_and_remainders_follow_their_rule() {
    let s = session();
    let out = eval(
        &s,
        "div",
        &format!(
            "(def big {BIG})
             [(/ big 3) (mod big 7) (/ -99999999999999999999999999 2) (mod -99999999999999999999999999 3)]"
        ),
    );
    let v = match &out {
        Value::Vector(v) => v.clone(),
        other => panic!("expected vector, got {other}"),
    };
    // 10^26 - 1 divides exactly by 3 (the digit sum is 234), so the
    // quotient is an exact integer.
    assert_eq!(
        v[0].to_string(),
        "33333333333333333333333333",
        "exact integer quotient"
    );
    assert_eq!(v[1].to_string(), "1", "10^26 - 1 leaves remainder 1 mod 7");
    // Over 2 the quotient is not exact — it stays a rational.
    assert_eq!(
        v[2].to_string(),
        "-99999999999999999999999999/2",
        "exact rational quotient"
    );
    assert_eq!(v[3].to_string(), "0", "26 nines divide exactly by 3");
    let zero = s.eval("zero", "(/ 99999999999999999999999999 0)");
    assert!(zero.error.is_some());
    let zero_mod = s.eval("zero-mod", "(mod 99999999999999999999999999 0)");
    assert!(zero_mod.error.is_some());
}

/// Comparison and numeric equality are exact across widths.
#[test]
fn comparison_and_equality_are_exact_across_widths() {
    let s = session();
    let out = eval(
        &s,
        "cmp",
        &format!(
            "(def big {BIG})
             [(< big 99999999999999999999999998) (> big 5) (= big {BIG}) (= big 5) (= 5 5)]"
        ),
    );
    let v = match &out {
        Value::Vector(v) => v.clone(),
        other => panic!("expected vector, got {other}"),
    };
    assert_eq!(v[0], Value::Boolean(false));
    assert_eq!(v[1], Value::Boolean(true));
    assert_eq!(v[2], Value::Boolean(true), "bigint = bigint");
    assert_eq!(v[3], Value::Boolean(false));
    assert_eq!(v[4], Value::Boolean(true), "machine equality unchanged");

    // 2^63 compares exactly against the machine endpoint on both sides.
    let edge = eval(
        &s,
        "edge",
        "[(< 9223372036854775807 9223372036854775808) (= 9223372036854775808 9223372036854775808)]",
    );
    let v = match &edge {
        Value::Vector(v) => v.clone(),
        other => panic!("expected vector, got {other}"),
    };
    assert_eq!(v[0], Value::Boolean(true));
    assert_eq!(v[1], Value::Boolean(true));
}

/// `eqv?` and `equal?` compare exact integers numerically across widths;
/// structural identity is unchanged for everything else.
#[test]
fn eqv_and_equal_compare_exact_integers_numerically() {
    let s = session();
    let out = eval(
        &s,
        "eqv",
        &format!(
            "[(core--eqv? {BIG} {BIG}) (core--eqv? 5 5) (core--equal? {BIG} {BIG}) (core--eqv? 1 1.0) (core--eqv? \"a\" \"a\")]"
        ),
    );
    let v = match &out {
        Value::Vector(v) => v.clone(),
        other => panic!("expected vector, got {other}"),
    };
    assert_eq!(v[0], Value::Boolean(true));
    assert_eq!(v[1], Value::Boolean(true));
    assert_eq!(v[2], Value::Boolean(true));
    assert_eq!(
        v[3],
        Value::Boolean(false),
        "exact vs inexact stays distinct"
    );
    assert_eq!(v[4], Value::Boolean(true), "string eqv? unchanged");
}

/// The value survives the wire: compile → serialize → deserialize →
/// execute keeps the exact digits (decimal-string constant encoding).
#[test]
fn wire_roundtrip_keeps_digits() {
    let io = Arc::new(BufferIoHost::default());
    let ctx = bootstrap::language_context_with_io(bootstrap::ModuleRoots::empty(), io)
        .expect("bootstrap");
    let src = format!("(def big {BIG}) (* 3 (+ big 1))");
    let compiled = bytecode::compile_source(&ctx, "big.zio", &src).expect("compile");
    let wire = bytecode::serialize_module(&compiled).expect("serialize");
    assert!(wire.contains("bigint"), "the wire carries the bigint tag");
    let module = bytecode::deserialize_module(&wire).expect("deserialize");
    let out = bytecode::execute_module(&ctx, &module).expect("execute");
    assert_eq!(
        out.to_string(),
        "300000000000000000000000000",
        "exact through the wire: {out}"
    );
}

/// The value survives an image save/restore as a root (decimal text
/// payload, exact restore).
#[test]
fn image_roundtrip_keeps_digits() {
    let io = Arc::new(BufferIoHost::default());
    let ctx = bootstrap::language_context_with_io(bootstrap::ModuleRoots::empty(), io)
        .expect("bootstrap");
    let v = bytecode::run_source(
        &ctx,
        "save.zio",
        "(def big 123456789012345678901234567890) big",
    )
    .expect("run");
    let image = zio_core::image::save::save_named_image(
        &ctx,
        &[("big".into(), v)],
        &zio_core::image::ImageLimits::default(),
    )
    .expect("save");
    let text = image.canonical().expect("canonical");
    assert!(
        text.contains("123456789012345678901234567890"),
        "the image carries the exact digits"
    );
    let dir = std::env::temp_dir().join(format!("zio-big-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // The product rides the zioge container (ADR-045): the legacy text
    // keeps only the conversion boundary, so the fixture wraps the same
    // graph and runs the container.
    let bytes = zio_zioge::container_from_graph(
        &image,
        &zio_core::image::ImageLimits::default(),
        "bigint fixture",
    )
    .unwrap();
    let path = dir.join("big.zioge");
    std::fs::write(&path, &bytes).unwrap();
    let s = session();
    let restored = s.run_image(&path);
    assert!(restored.error.is_none(), "{:?}", restored.error);
    assert_eq!(
        restored.value.unwrap().to_string(),
        "123456789012345678901234567890"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The JSON profile is symmetric: exact within i64, typed refusal
/// beyond — never an approximate float.
#[test]
fn json_boundary_is_exact_within_i64_and_refused_beyond() {
    let s = session();
    let out = eval(&s, "json-small", "(json-stringify 123456789012345678)");
    assert_eq!(out, Value::String("123456789012345678".into()));
    let beyond = s.eval("json-big", &format!("(json-stringify {BIG})"));
    assert!(
        beyond
            .error
            .as_ref()
            .is_some_and(|e| e.to_string().contains("JSON profile")),
        "beyond-i64 serialize must be typed: {:?}",
        beyond.error
    );
}

/// The AST stage-0 surface (the interpreter's own reader) produces the
/// same exact value — one numeric semantics, two readers. The surface is
/// reached the way vm_condition_contract reaches it: the interpreter's
/// own eval_source.
#[test]
fn ast_surface_reads_the_same_exact_literal() {
    let io = Arc::new(BufferIoHost::default());
    let ctx = bootstrap::language_context_with_io(bootstrap::ModuleRoots::empty(), io)
        .expect("bootstrap");
    let out = zio_core::interpreter::eval_source(&ctx, "ast.zio", BIG).expect("ast eval");
    assert_eq!(out.to_string(), BIG);
}

//! Non-finite float contract (ADR-070 + ADR-071).
//!
//! ADR-070 gives the non-finite floats a strict round trip: `#f(inf)`,
//! `#f(-inf)`, `#f(nan)`, `#f(-nan)` read as the corresponding values,
//! Display prints exactly those shapes, and every value→text→value
//! channel (reader, syntax nodes, meta scalar channel, image wire)
//! agrees on the notation. Bare `inf`/`nan` stay symbols — the reader
//! never invents a float from a bare name.
//!
//! ADR-071 finalizes the division surface as it behaves today: single
//! argument = multiplicative inverse (IEEE semantics, so `(/ 0.0)` is
//! +Inf by construction, not a division), binary division and the
//! exact domain refuse a zero divisor. The asymmetric-looking trio is
//! one coherent rule, pinned here as formal contracts (upgraded from
//! runtime_contract comments).
//!
//! Cross-face print agreement rides the conformance suite: the cases
//! under tests/conformance/ run through the three-face runner
//! (bootstrap / meta / bytecode).

use zio_core::bootstrap::{ModuleRoots, language_context};
use zio_core::bytecode;
use zio_core::error::EvalError;
use zio_core::reader;
use zio_core::value::Value;

fn run(src: &str) -> Result<Value, EvalError> {
    let ctx = language_context(ModuleRoots::empty()).expect("bootstrap");
    bytecode::run_source(&ctx, "nonfinite.zio", src)
}

fn float_bits(value: Value) -> u64 {
    match value {
        Value::Float(f) => f.to_bits(),
        other => panic!("expected a float, got {other:?}"),
    }
}

// ── ADR-070: dispatch reading round trip ─────────────────────────────

#[test]
fn dispatch_literals_read_to_the_exact_nonfinite_values() {
    let inf = run("#f(inf)").unwrap();
    assert_eq!(float_bits(inf), f64::INFINITY.to_bits());
    let neg_inf = run("#f(-inf)").unwrap();
    assert_eq!(float_bits(neg_inf), f64::NEG_INFINITY.to_bits());
    let nan = run("#f(nan)").unwrap();
    assert_eq!(float_bits(nan), f64::NAN.to_bits());
    let neg_nan = run("#f(-nan)").unwrap();
    assert_eq!(float_bits(neg_nan), (-f64::NAN).to_bits());
}

#[test]
fn display_prints_the_dispatch_reading_and_read_reproduces_the_value() {
    for (value, printed) in [
        (f64::INFINITY, "#f(inf)"),
        (f64::NEG_INFINITY, "#f(-inf)"),
        (f64::NAN, "#f(nan)"),
        (-f64::NAN, "#f(-nan)"),
    ] {
        let rendered = Value::Float(value).to_string();
        assert_eq!(rendered, printed, "Display for {value}");
        let sexp = reader::read(printed).expect("dispatch text must re-read");
        match sexp {
            zio_core::sexp::Sexp::Float(f, _) => {
                assert_eq!(f.to_bits(), value.to_bits(), "round trip of {printed}")
            }
            other => panic!("{printed} re-read as {other:?}"),
        }
    }
}

#[test]
fn syntax_node_channel_carries_the_dispatch_text() {
    // from_sexp stores the printed form; to_sexp accepts it back —
    // this is the channel the self-hosted compiler rides.
    let sexp = reader::read("#f(inf)").unwrap();
    let node = zio_core::syntax::SyntaxNode::from_sexp(&sexp);
    let back = node.to_sexp().expect("dispatch payload validates");
    match back {
        zio_core::sexp::Sexp::Float(f, _) => {
            assert_eq!(f.to_bits(), f64::INFINITY.to_bits())
        }
        other => panic!("syntax node round trip produced {other:?}"),
    }
}

#[test]
fn bare_inf_and_nan_names_stay_symbols() {
    for token in ["inf", "-inf", "nan", "-nan", "infinity"] {
        match reader::read(token).expect("bare names read") {
            zio_core::sexp::Sexp::Symbol(s, _) => assert_eq!(s, token),
            other => panic!("bare `{token}` must stay a symbol, got {other:?}"),
        }
    }
    // Evaluated, an unbound bare name is a lookup failure, not a float.
    let err = run("inf").unwrap_err();
    assert!(
        err.to_string().contains("symbol not found"),
        "bare inf must fail as a symbol lookup: {err}"
    );
}

#[test]
fn dispatch_refuses_everything_but_the_four_canonical_names() {
    for bad in ["#f(1.5)", "#f()", "#f(INF)", "#f(nan 1)", "#f(inf"] {
        assert!(reader::read(bad).is_err(), "{bad} must be a typed refusal");
    }
}

#[test]
fn arithmetic_composes_with_the_dispatch_values() {
    let value = run("(list (+ 1.5 #f(inf)) (- 0.0 #f(inf)) (* #f(inf) 0.0))").unwrap();
    match value {
        Value::List(items, _) => {
            let bits: Vec<u64> = items
                .iter()
                .map(|v| match v {
                    Value::Float(f) => f.to_bits(),
                    other => panic!("expected floats, got {other:?}"),
                })
                .collect();
            assert_eq!(bits[0], f64::INFINITY.to_bits());
            assert_eq!(bits[1], f64::NEG_INFINITY.to_bits());
            // IEEE: inf * 0 is the NaN family, not an error.
            assert_eq!(
                bits[2] & !0x000f_ffff_ffff_ffff,
                f64::NAN.to_bits() & !0x000f_ffff_ffff_ffff
            );
        }
        other => panic!("expected a vector, got {other:?}"),
    }
}

// ── ADR-071: division surface, finalized as it behaves ──────────────

#[test]
fn single_argument_division_is_the_multiplicative_inverse() {
    assert_eq!(float_bits(run("(/ 0.0)").unwrap()), f64::INFINITY.to_bits());
    assert_eq!(
        float_bits(run("(/ -0.0)").unwrap()),
        f64::NEG_INFINITY.to_bits()
    );
    assert_eq!(float_bits(run("(/ 2.0)").unwrap()), 0.5f64.to_bits());
    assert_eq!(float_bits(run("(/ -4.0)").unwrap()), (-0.25f64).to_bits());
}

#[test]
fn binary_and_exact_division_refuse_a_zero_divisor() {
    for src in ["(/ 1.0 0.0)", "(/ 0.0 0.0)", "(/ 1 0)", "(/ 0 0)"] {
        let err = run(src).unwrap_err();
        assert!(
            err.to_string().contains("division by zero"),
            "{src} must refuse a zero divisor: {err}"
        );
    }
}

// ── ADR-070 decision 3: wire/image serialization carries the form ──

#[test]
fn module_wire_round_trip_preserves_nonfinite_constants() {
    let ctx = language_context(ModuleRoots::empty()).expect("bootstrap");
    let compiled = bytecode::compile_source(&ctx, "nonfinite-wire.zio", "[#f(inf) #f(-nan)]")
        .expect("compile");
    let wire = bytecode::serialize_module(&compiled).expect("serialize");
    let module = bytecode::deserialize_module(&wire).expect("deserialize");
    let value = bytecode::execute_module(&ctx, &module).expect("execute");
    match value {
        Value::Vector(items) => {
            assert_eq!(float_bits(items[0].clone()), f64::INFINITY.to_bits());
            assert_eq!(float_bits(items[1].clone()), (-f64::NAN).to_bits());
        }
        other => panic!("expected a vector, got {other:?}"),
    }
}

#[test]
fn image_wire_round_trip_preserves_nonfinite_floats() {
    use zio_core::image::{ImageLimits, restore, save};
    let ctx1 = language_context(ModuleRoots::empty()).expect("bootstrap");
    let roots = vec![
        Value::Float(f64::INFINITY),
        Value::Float(f64::NEG_INFINITY),
        Value::Float(f64::NAN),
        Value::Float(-f64::NAN),
    ];
    let named: Vec<(String, Value)> = roots
        .iter()
        .enumerate()
        .map(|(i, v)| (format!("f{i}"), v.clone()))
        .collect();
    let image = save::save_named_image(&ctx1, &named, &ImageLimits::default()).expect("save");
    let ctx2 = language_context(ModuleRoots::empty()).expect("bootstrap");
    let restored = restore::restore_image(&ctx2, &image, &ImageLimits::default()).expect("restore");
    assert_eq!(restored.len(), 4);
    for (original, back) in roots.iter().zip(restored.iter()) {
        assert_eq!(float_bits(back.clone()), float_bits(original.clone()));
    }
}

//! ADR-087 决定 3 / R-VAL-11: the three equality primitives.
//!
//! `eq?` is identity — reflexive on every identity-bearing value,
//! including the Object and Continuation branches this decision
//! completed. `=` is the structural value equivalence 100% bound to the
//! Map/Set Hash: exact integers compare across widths, exact numbers
//! and floats sit on different sides of the exact/inexact boundary, the
//! signed zeros are one value, a NaN is its own equivalence class.
//! `==` is the cross-type numeric question: numbers only, by true
//! mathematical value, NaN equal to nothing. `not=` is `=`'s negation
//! and `quot`/`json-stringify` ride the same decision.
//!
//! The retired spellings (`eqv?`/`eql`/`equal?`/`equal`/`equalp`/
//! `identical?`) leave core with the declarative Shape module slice;
//! this contract pins only the three primitives.

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::interpreter;
use zio_core::value::Value;
use zio_core::{CapabilitySet, Session, SessionDefaults};

fn faces(probe: &str) -> Vec<(&'static str, Result<Value, String>)> {
    let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("language context");
    let session = Session::new(CapabilitySet::empty(), SessionDefaults::default());
    let vm = {
        let r = session.eval("equality-vm", probe);
        match r.error {
            Some(error) => Err(format!("{error}")),
            None => Ok(r.value.expect("vm eval must produce a value")),
        }
    };
    vec![
        (
            "ast",
            bootstrap::eval_source(&ctx, "equality-ast", probe).map_err(|e| format!("{e}")),
        ),
        (
            "meta",
            interpreter::eval_source(&ctx, "equality-meta", probe).map_err(|e| format!("{e}")),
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

const OBJECT_PROBE: &str = r#"
(do (defclass Point () ((x) (y)))
    (def p1 (make-instance Point))
    (def p2 (make-instance Point))
    (list (eq? p1 p1) (eq? p1 p2) (= p1 p1) (= p1 p2)))
"#;

// ── eq? (identity) ────────────────────────────────────────────────

#[test]
fn eq_is_reflexive_on_every_identity_bearing_value() {
    // Immediates answer by value (R-VAL-07).
    faces_display(
        "(list (eq? nil nil) (eq? 'a 'a) (eq? :a :a) (eq? 1 1) (eq? 1/2 1/2))",
        "(true true true true true)",
    );
    // The same NaN bit pattern is the same immediate.
    faces_display("(eq? #f(nan) #f(nan))", "true");
    // A clone shares the handle: lists, vectors and sets are Arc
    // handles, so the same binding is eq? to itself.
    faces_display("(do (def v [1 2]) (eq? v v))", "true");
    faces_display("(do (def s #(1 2)) (eq? s s))", "true");
    // Strings are not interned (R-VAL-07): distinct copies, even of the
    // same text, are never eq?.
    faces_display("(eq? \"ab\" \"ab\")", "false");
    // Independently built collections are distinct values.
    faces_display(
        "(list (eq? [1 2] [1 2]) (eq? #(1) #(1)) (eq? {:a 1} {:a 1}))",
        "(false false false)",
    );
}

#[test]
fn eq_and_scalar_eq_see_object_identity() {
    // ADR-087 决定 3: the object cell IS the instance's identity —
    // reflexive on the same instance, false across two instances, and
    // `=` agrees because object equality is identity equality now.
    faces_display(OBJECT_PROBE, "(true false true false)");
}

// ── = (structural, Hash-bound) ────────────────────────────────────

#[test]
fn equality_is_hash_bound_structural_equality() {
    // Exact integers across widths. Int×Int overflow is a typed
    // refusal, not silent widening (ADR-028 细则) — a bigint enters
    // through the literal, and exact bigint arithmetic stays exact.
    faces_display("(= (* 9223372036854775808 2) 18446744073709551616)", "true");
    // Exact vs float: the exact/inexact boundary is the answer.
    faces_display(
        "(list (= 1 1.0) (= 1/2 0.5) (= 9007199254740993 9007199254740993.0))",
        "(false false false)",
    );
    // Float value equality: the signed zeros are one value; a NaN is
    // its own equivalence class.
    faces_display(
        "(list (= 2.0 2.0) (= 0.0 -0.0) (= #f(nan) #f(nan)))",
        "(true true true)",
    );
    // Everything non-numeric stays structural.
    faces_display(
        "(list (= \"a\" \"a\") (= [1 2] [1 2]) (= '(1 2) [1 2]) (= :a :a) (= nil nil))",
        "(true true false true true)",
    );
    // not= is the negation under the same rules.
    faces_display(
        "(list (not= 1 1.0) (not= 0.0 -0.0) (not= 1 1))",
        "(true false false)",
    );
}

#[test]
fn a_complex_never_equals_a_real_and_the_key_says_so() {
    // The value layer keeps a complex and a real apart: `#c(3.0 0.0)`
    // is a Complex (a float imaginary part is kept), so it is not `=`
    // the real 3.0 — and the map key agrees, because the complex key
    // and the real key hash into different buckets. `==` is the
    // numeric question and answers true here.
    faces_display("(= #c(3.0 0.0) 3.0)", "false");
    faces_display(
        "(list (get {#c(3.0 0.0) :complex} 3.0 nil) (get {3.0 :real} #c(3.0 0.0) nil))",
        "(nil nil)",
    );
    faces_display("(== #c(3.0 0.0) 3.0)", "true");
    // A complex compares partwise with a complex.
    faces_display("(= #c(1 2) #c(1 2))", "true");
    faces_display("(= #c(1 2) #c(1 3))", "false");
    // The exact-zero imaginary part is stripped at construction, so
    // `#c(3 0)` IS the integer 3.
    faces_display("(= #c(3 0) 3)", "true");
}

#[test]
fn map_and_set_keys_obey_the_same_equality() {
    // The signed zeros are one key (the Hash folds the sign away).
    faces_display("(get {0.0 :plus} -0.0)", ":plus");
    faces_display("(count {0.0 :a -0.0 :b})", "1");
    faces_display("(contains? #(0.0) -0.0)", "true");
    faces_display("(count (conj #(0.0) -0.0))", "1");
    // A NaN is its own key: the same bit pattern hits, any other value
    // does not.
    faces_display("(get {#f(nan) :nan} #f(nan))", ":nan");
    faces_display("(count (conj #(#f(nan)) 1))", "2");
    // Exact and float never share a key.
    faces_display(
        "(list (get {1 :int} 1.0 nil) (get {1.0 :float} 1 nil))",
        "(nil nil)",
    );
}

// ── == (cross-type numeric) ───────────────────────────────────────

#[test]
fn cross_type_equality_compares_true_values() {
    faces_display(
        "(list (== 1 1.0) (== 1/2 0.5) (== 2 2))",
        "(true true true)",
    );
    // The float's exact binary expansion decides: 1/3 has no exact
    // float, 2^53+1 has no exact float, 18446744073709551616 does.
    faces_display("(== 1/3 0.3333333333333333)", "false");
    faces_display("(== 9007199254740993 9007199254740993.0)", "false");
    faces_display("(== 18446744073709551616 18446744073709551616.0)", "true");
    // Float = float compares numerically: the signed zeros tie, NaN
    // equals no number — not even itself.
    faces_display("(== 0.0 -0.0)", "true");
    faces_display(
        "(list (== #f(nan) #f(nan)) (== #f(nan) 1) (== #f(nan) 0.0))",
        "(false false false)",
    );
    // Numbers only: a non-number is a typed refusal, not a false.
    faces_refuse("(== 1 \"one\")");
    faces_refuse("(== :a 1)");
    faces_refuse("(== nil nil)");
    // The ADR admits numbers only, at every arity: a lone non-number
    // argument refuses, and the up-front scan means a short-circuit
    // can never hide a trailing non-number.
    faces_refuse("(== :a)");
    faces_refuse("(== 1 1 :a)");
}

// ── ordering aligns with == ───────────────────────────────────────

#[test]
fn ordering_agrees_with_cross_type_equality() {
    // compare(1, 1.0) is Equal: neither < nor > holds, and == says so.
    faces_display(
        "(list (< 1 1.0) (> 1 1.0) (== 1 1.0))",
        "(false false true)",
    );
    faces_display("(<= 1 1.0)", "true");
}

// ── quot (ADR-087 决定 3) ─────────────────────────────────────────

#[test]
fn quot_truncates_toward_zero_exactly() {
    faces_display(
        "(list (quot 7 2) (quot -7 2) (quot 7 -2) (quot -7 -2))",
        "(3 -3 -3 3)",
    );
    // Exact halves stay exact through the ratio form.
    faces_display("(list (quot 7/2 2) (quot -7/2 2))", "(1 -1)");
    // Beyond the machine range the ratio form has no edge.
    faces_display("(quot 18446744073709551616 2)", "9223372036854775808");
    // A float pair floats the quotient (type-preserving Display: 3.0).
    faces_display("(quot 7.5 2.0)", "3.0");
    faces_refuse("(quot 1 0)");
    faces_refuse("(quot 1.5 0.0)");
}

// ── json-stringify rationals (ADR-087 决定 3) ────────────────────

#[test]
fn json_stringify_encodes_rationals_as_tagged_values() {
    // A rational has no JSON number form that survives a round trip
    // (1/3 has no exact float), so it carries the tagged form the
    // keyword/symbol values use — and reads back exactly.
    faces_display(
        "(json-stringify 1/2)",
        "\"{\\\"$rational\\\":\\\"1/2\\\"}\"",
    );
    faces_display("(json-parse (json-stringify 1/2))", "1/2");
    faces_display("(json-parse (json-stringify -3/4))", "-3/4");
}

#[test]
fn json_rational_tag_is_strict_canonical_and_lossless() {
    // The tagged text is the strictly reduced, non-integer exact
    // display: 6/4 reads back from the tower as 3/2, and the sign
    // rides the numerator.
    faces_display(
        "(json-stringify 6/4)",
        "\"{\\\"$rational\\\":\\\"3/2\\\"}\"",
    );
    faces_display(
        "(json-stringify -3/4)",
        "\"{\\\"$rational\\\":\\\"-3/4\\\"}\"",
    );
    faces_display(
        "(json-stringify 1/3)",
        "\"{\\\"$rational\\\":\\\"1/3\\\"}\"",
    );

    // Recognition: exactly one key whose text is a legal canonical
    // rational display reads back as the exact value.
    faces_display("(json-parse \"{\\\"$rational\\\":\\\"-3/4\\\"}\")", "-3/4");

    // Everything else — a non-reduced pair, a non-rational text, a
    // non-string, an integral text, a second key — is an ordinary
    // map, the same fall-through discipline $keyword/$symbol follow.
    faces_display(
        "(get (json-parse \"{\\\"$rational\\\":\\\"2/4\\\"}\") \"$rational\")",
        "\"2/4\"",
    );
    faces_display(
        "(count (json-parse \"{\\\"$rational\\\":\\\"abc\\\"}\"))",
        "1",
    );
    faces_display("(count (json-parse \"{\\\"$rational\\\":42}\"))", "1");
    faces_display(
        "(count (json-parse \"{\\\"$rational\\\":\\\"2\\\"}\"))",
        "1",
    );
    faces_display(
        "(count (json-parse \"{\\\"$rational\\\":\\\"1/2\\\",\\\"x\\\":1}\"))",
        "2",
    );

    // Nesting keeps every layer exact and the round trip is lossless
    // under the structural `=`.
    faces_display("(json-parse (json-stringify [1/2 [-3/4]]))", "[1/2 [-3/4]]");
    faces_display("(get (json-parse (json-stringify {:a 1/2})) \"a\")", "1/2");
    faces_display(
        "(= (json-parse (json-stringify [1/2 -3/4])) [1/2 -3/4])",
        "true",
    );

    // The original ordinary JSON behaviours are untouched: keyword/
    // symbol tagging still round-trips and a `$`-prefixed object key
    // stays refused, so ordinary JSON can never collide with a tag.
    faces_display("(json-parse \"{\\\"$keyword\\\":\\\"a\\\"}\")", ":a");
    faces_display("(get (json-parse (json-stringify {:a :x})) \"a\")", ":x");
    faces_display("(json-stringify {:a 1})", "\"{\\\"a\\\":1}\"");
    faces_refuse("(json-stringify {\"$rational\" 1})");
}

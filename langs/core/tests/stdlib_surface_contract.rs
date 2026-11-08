//! stdlib surface contract (AR-02, ADR-035): every name the high-priority
//! stdlib slice adds to the language context is pinned by three checks —
//! the symbol resolves, its basic semantics hold at concrete values, and
//! misuse is a typed rejection rather than a silent fallback.
//!
//! Naming and semantics follow ADR-035 verbatim; where the ADR records a
//! difference from Clojure (merge/update strictness, `not=` as a native),
//! the contract pins the zio side.

use zio_core::bootstrap::{ModuleRoots, eval_source, language_context};
use zio_core::error::EvalError;
use zio_core::value::Value;

fn run(src: &str) -> Result<Value, EvalError> {
    let ctx = language_context(ModuleRoots::empty()).expect("bootstrap");
    eval_source(&ctx, "probe", src)
}

/// The fixed results, compared through the value printer like every other
/// contract: a program must produce exactly this value.
fn assert_values(cases: &[(&str, &str)]) {
    for (src, expected) in cases {
        let value = run(src).unwrap_or_else(|e| panic!("{src} failed: {e}"));
        assert_eq!(value.to_string(), *expected, "{src} produced {value}");
    }
}

/// Misuse must be refused with a specific error category and a message
/// that names the refusal; a generic panic or a nil return fails here.
fn expect_rejection(src: &str, needle: &str) {
    let err = match run(src) {
        Ok(value) => panic!("{src} must be rejected, got {value}"),
        Err(err) => err,
    };
    let text = err.to_string();
    assert!(text.contains(needle), "{src} must name {needle:?}: {text}");
}

// ── existence ─────────────────────────────────────────────────────

#[test]
fn every_new_surface_name_resolves() {
    // `(fn? name)` covers functions, natives and macros alike: a name
    // outside the surface never resolves and fails the probe instead.
    let names = [
        "abs", "min", "max", "not=", "gensym", "now-ms", "monotonic-ms",
        "number->string", "string->number", "when", "unless", "every?",
        "some", "reverse", "merge", "update", "update-in", "contains?",
        "format",
    ];
    for name in names {
        let src = format!("(fn? {name})");
        let value = run(&src).unwrap_or_else(|e| panic!("{name} must resolve: {e}"));
        assert_eq!(value, Value::Boolean(true), "{name} must be callable");
    }
    // The detector itself must fire: a name outside the surface is an
    // error, so a green check above cannot be vacuous.
    assert!(run("(fn? zio--absent-from-the-surface)").is_err());
}

// ── abs ───────────────────────────────────────────────────────────

#[test]
fn abs_keeps_sign_and_refuses_overflow_like_other_arithmetic() {
    assert_values(&[
        ("(abs -7)", "7"),
        ("(abs 7)", "7"),
        ("(abs 0)", "0"),
        ("(abs -2.5)", "2.5"),
        ("(abs 2.5)", "2.5"),
    ]);
    // The checked rule: i64::MIN has no positive counterpart, so this is
    // an overflow refusal, not a silent negation.
    expect_rejection(
        "(abs -9223372036854775808)",
        "integer overflow",
    );
    expect_rejection("(abs \"7\")", "type error");
    expect_rejection("(abs :seven)", "type error");
}

// ── min / max ─────────────────────────────────────────────────────

#[test]
fn min_and_max_pick_by_the_existing_numeric_ordering() {
    assert_values(&[
        ("(min 3 1 2)", "1"),
        ("(max 3 1 2)", "3"),
        ("(min 5)", "5"),
        ("(max 5)", "5"),
        ("(min -5 -2)", "-5"),
        // Mixed int/float orders through the existing comparison: exact
        // where integers are, widened where a float decides.
        ("(min 1 2.0)", "1"),
        ("(max 1 2.0)", "2"),
        ("(max 1.5 1)", "1.5"),
        // The 2^53 boundary must not round two distinct values together.
        ("(max 9007199254740993 9007199254740992.0)", "9007199254740993"),
    ]);
    // Zero arguments: refused, not a nil result.
    let zero_args = |src: &str| match run(src) {
        Err(EvalError::WrongArgCountMin { .. }) => {}
        other => panic!("{src} must refuse zero arguments, got {other:?}"),
    };
    zero_args("(min)");
    zero_args("(max)");
    // A non-number among the arguments is a type error, not a comparison
    // against whatever the printer would say.
    expect_rejection("(min 1 \"a\")", "type error");
    expect_rejection("(max :a 1)", "type error");
}

// ── not= ──────────────────────────────────────────────────────────

#[test]
fn not_equals_is_the_negation_of_equals() {
    assert_values(&[
        ("(not= 1 2)", "true"),
        ("(not= 1 1)", "false"),
        ("(not= 1 1 2)", "true"),
        ("(not= 1)", "false"),
        ("(not= \"a\" \"a\")", "false"),
        ("(not= \"a\" \"b\")", "true"),
        // Cross-width integers compare numerically, exactly like `=`.
        ("(not= 9007199254740993 9007199254740992.0)", "true"),
    ]);
}

// ── gensym ────────────────────────────────────────────────────────

#[test]
fn gensym_produces_unique_usable_symbol_names() {
    assert_values(&[
        ("(symbol? (gensym))", "true"),
        // Two calls in the same process are never the same name.
        ("(not= (gensym) (gensym))", "true"),
        ("(= (gensym \"x\") (gensym \"x\"))", "false"),
        // Default prefix G__, explicit prefix honored.
        ("(str-starts-with? (str (gensym)) \"G__\")", "true"),
        ("(str-starts-with? (str (gensym \"pre-\")) \"pre-\")", "true"),
        // The whole point (defmacro without hygiene): the generated name
        // can carry a binding through a macro expansion.
        (
            "(defmacro seven [] (let [g (gensym)] `(let [~g 42] ~g))) (seven)",
            "42",
        ),
    ]);
    expect_rejection("(gensym 5)", "type error");
    let wrong_arity = match run("(gensym \"a\" \"b\")") {
        Err(EvalError::WrongArgCountRange { .. }) => {}
        other => panic!("(gensym \"a\" \"b\") must refuse two args, got {other:?}"),
    };
    let _ = wrong_arity;
}

// ── time primitives ───────────────────────────────────────────────

#[test]
fn time_primitives_return_millisecond_integers() {
    assert_values(&[
        ("(integer? (now-ms))", "true"),
        // The epoch-millisecond clock is past September 2020.
        ("(> (now-ms) 1600000000000)", "true"),
        // Successive reads never go backwards on either clock.
        ("(<= (now-ms) (now-ms))", "true"),
        ("(integer? (monotonic-ms))", "true"),
        ("(<= (monotonic-ms) (monotonic-ms))", "true"),
        // monotonic-ms is process-relative: it starts near zero and
        // makes no claim about wall-clock time.
        ("(< (monotonic-ms) 86400000)", "true"),
    ]);
    expect_rejection("(now-ms 1)", "argument");
    expect_rejection("(monotonic-ms 1)", "argument");
}

// ── number <-> string ─────────────────────────────────────────────

#[test]
fn number_and_string_convert_round_trip() {
    assert_values(&[
        ("(number->string 255)", "\"255\""),
        ("(number->string -10)", "\"-10\""),
        ("(number->string 255 16)", "\"ff\""),
        ("(number->string -10 2)", "\"-1010\""),
        ("(number->string 255 36)", "\"73\""),
        ("(number->string 1.5)", "\"1.5\""),
        ("(= (string->number \"255\") 255)", "true"),
        ("(= (string->number \"-10\") -10)", "true"),
        ("(= (string->number \"3.5\") 3.5)", "true"),
        ("(float? (string->number \"-1e3\"))", "true"),
        ("(= (string->number \"-1e3\") -1000.0)", "true"),
        // An exact integer beyond the machine range keeps the numeric
        // tower's own rule: it arrives as a bigint, still a number.
        ("(= (string->number \"99999999999999999999\") 99999999999999999999)", "true"),
        ("(integer? (string->number \"99999999999999999999\"))", "true"),
    ]);
    // Parse failures are typed rejections, not nil (ADR-035's difference
    // from Clojure's nil-returning parsers).
    expect_rejection("(string->number \"x\")", "number");
    expect_rejection("(string->number \"\")", "number");
    expect_rejection("(string->number \"inf\")", "number");
    expect_rejection("(string->number \"NaN\")", "number");
    expect_rejection("(string->number 5)", "type error");
    // Bases outside 2..=36 are refused, and floats stay decimal.
    expect_rejection("(number->string 255 1)", "base");
    expect_rejection("(number->string 255 37)", "base");
    expect_rejection("(number->string 1.5 2)", "base 10");
    expect_rejection("(number->string \"x\")", "type error");
}

// ── when / unless ─────────────────────────────────────────────────

#[test]
fn when_and_unless_take_exactly_one_branch() {
    assert_values(&[
        ("(when true 1)", "1"),
        ("(when true 1 2)", "2"),
        ("(when false 1)", "nil"),
        ("(when nil 1)", "nil"),
        ("(when false)", "nil"),
        ("(unless false 1)", "1"),
        ("(unless false 1 2)", "2"),
        ("(unless true 1)", "nil"),
        // Macros: the untaken branch must not run at all.
        ("(when false (error \"boom\"))", "nil"),
        ("(unless true (error \"boom\"))", "nil"),
    ]);
    // The test expression is required; a call without it is refused by
    // the variadic binding (at least one fixed parameter).
    let wrong_arity = |src: &str| match run(src) {
        Err(EvalError::WrongArgCountMin { min: 1, got: 0, .. }) => {}
        other => panic!("{src} must refuse the missing test, got {other:?}"),
    };
    wrong_arity("(when)");
    wrong_arity("(unless)");
}

// ── every? / some ─────────────────────────────────────────────────

#[test]
fn every_q_and_some_walk_the_collection() {
    assert_values(&[
        ("(every? pos? [1 2])", "true"),
        ("(every? pos? [1 -2])", "false"),
        ("(every? pos? [])", "true"),
        ("(every? pos? '())", "true"),
        ("(every? pos? nil)", "true"),
        ("(every? pos? [1 2 3] )", "true"),
        // some returns the first truthy result of f, not the element.
        ("(some even? [1 2 3])", "true"),
        ("(some (fn [x] (if (even? x) (* 10 x))) [1 2 3])", "20"),
        ("(some nil? [nil])", "true"),
        ("(some nil? [1 2])", "nil"),
        ("(some pos? [])", "nil"),
        ("(some pos? nil)", "nil"),
    ]);
    expect_rejection("(every? pos? 5)", "type error");
    expect_rejection("(some pos? 5)", "type error");
    expect_rejection("(every? 5 [1])", "function");
}

// ── reverse ───────────────────────────────────────────────────────

#[test]
fn reverse_returns_a_new_vector_from_any_sequence() {
    assert_values(&[
        ("(reverse [1 2 3])", "[3 2 1]"),
        ("(reverse '(1 2))", "[2 1]"),
        ("(reverse [])", "[]"),
        ("(reverse nil)", "[]"),
        // A new value: the input is left untouched.
        ("(let [v [1 2]] (reverse v) v)", "[1 2]"),
    ]);
    expect_rejection("(reverse \"abc\")", "type error");
    expect_rejection("(reverse 5)", "type error");
}

// ── merge ─────────────────────────────────────────────────────────

#[test]
fn merge_overlays_maps_left_to_right_and_refuses_non_maps() {
    assert_values(&[
        ("(= (merge {:a 1} {:b 2}) {:a 1 :b 2})", "true"),
        ("(= (merge {:a 1} {:a 2}) {:a 2})", "true"),
        ("(= (merge {:a 1} {:b 2} {:a 3}) {:a 3 :b 2})", "true"),
        ("(= (merge) {})", "true"),
        ("(= (merge {}) {})", "true"),
    ]);
    // zio strictness: unlike Clojure, non-map arguments are refused
    // instead of skipped (ADR-035).
    expect_rejection("(merge {:a 1} 5)", "merge");
    expect_rejection("(merge 5)", "merge");
    expect_rejection("(merge {:a 1} [1 2])", "merge");
}

// ── update / update-in ────────────────────────────────────────────

#[test]
fn update_applies_f_at_a_key_and_refuses_missing_keys() {
    assert_values(&[
        ("(= (update {:a 1} :a inc) {:a 2})", "true"),
        ("(= (update {:a 1} :a + 10) {:a 11})", "true"),
        // f receives extra arguments after the current value.
        ("(= (update {:a [1]} :a vector-conj 2) {:a [1 2]})", "true"),
    ]);
    // Missing key: the `get` missing-key precedent, a typed refusal —
    // not a nil handed to f (ADR-035's difference from Clojure).
    expect_rejection("(update {} :a inc)", "key not found");
    expect_rejection("(update 5 :a inc)", "map");
}

#[test]
fn update_in_applies_f_along_a_path_and_refuses_missing_paths() {
    assert_values(&[
        ("(= (update-in {:a {:b 1}} [:a :b] inc) {:a {:b 2}})", "true"),
        ("(= (update-in {:a 1} [:a] + 5) {:a 6})", "true"),
        ("(= (update-in {:a {:b {:c 1}}} [:a :b :c] dec) {:a {:b {:c 0}}})", "true"),
    ]);
    expect_rejection("(update-in {} [:a :b] inc)", "key not found");
    expect_rejection("(update-in {:a {:b 1}} [:a :x] inc)", "key not found");
    expect_rejection("(update-in {:a 1} [] inc)", "path");
    expect_rejection("(update-in {:a 1} :a inc)", "path");
    // A non-map at an intermediate level is the same refusal as a
    // missing key: the path does not exist.
    expect_rejection("(update-in {:a 5} [:a :b] inc)", "map");
}

// ── contains? ─────────────────────────────────────────────────────

#[test]
fn contains_q_has_one_meaning_per_collection_kind() {
    assert_values(&[
        // map: key membership
        ("(contains? {:a 1} :a)", "true"),
        ("(contains? {:a 1} :b)", "false"),
        // A stored nil is a value under a present key, not an absence.
        ("(contains? {:a nil} :a)", "true"),
        // vector: index validity
        ("(contains? [10 20] 0)", "true"),
        ("(contains? [10 20] 1)", "true"),
        ("(contains? [10 20] 2)", "false"),
        ("(contains? [10 20] -1)", "false"),
        // set (map-backed): member
        ("(contains? #{:a} :a)", "true"),
        ("(contains? #{:a} :b)", "false"),
    ]);
    // Any other collection kind is refused rather than answered.
    expect_rejection("(contains? \"abc\" 0)", "contains?");
    expect_rejection("(contains? 5 :a)", "contains?");
    expect_rejection("(contains? '(1 2) 0)", "contains?");
    // A vector index must be an integer.
    expect_rejection("(contains? [1 2] 0.5)", "integer");
}

// ── format ────────────────────────────────────────────────────────

#[test]
fn format_renders_positional_placeholders_with_escapes() {
    assert_values(&[
        ("(format \"a{}b\" 1)", "\"a1b\""),
        ("(format \"{}\" \"raw\")", "\"raw\""),
        ("(format \"{}-{}\" 1 \"x\")", "\"1-x\""),
        ("(format \"{}\" 1.5)", "\"1.5\""),
        ("(format \"no placeholders\")", "\"no placeholders\""),
        ("(format \"\")", "\"\""),
        // {{ and }} render literal braces.
        ("(format \"{{}}\")", "\"{}\""),
        ("(format \"{{\")", "\"{\""),
        ("(format \"}}\")", "\"}\""),
        ("(format \"{{{}}}\" 7)", "\"{7}\""),
        ("(format \"a{{b}}c\")", "\"a{b}c\""),
    ]);
    // Placeholder count and argument count must agree, in both
    // directions.
    expect_rejection("(format \"a{}b\")", "argument");
    expect_rejection("(format \"a{}b\" 1 2)", "argument");
    expect_rejection("(format \"{}{}\" 1)", "argument");
    // A lone brace is neither a placeholder nor an escape: refused.
    expect_rejection("(format \"a{b\")", "format");
    expect_rejection("(format \"a}b\")", "format");
    // The format itself must be a string.
    expect_rejection("(format 5)", "string");
}

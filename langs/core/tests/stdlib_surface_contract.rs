//! stdlib surface contract (AR-02, ADR-035): every name the high-priority
//! stdlib slice adds to the language context is pinned by three checks —
//! the symbol resolves, its basic semantics hold at concrete values, and
//! misuse is a typed rejection rather than a silent fallback.
//!
//! Naming and semantics follow ADR-035 verbatim; where the ADR records a
//! difference from Clojure (merge/update strictness, `not=` as a native),
//! the contract pins the zio side.

use zio_core::bootstrap::{ModuleRoots, eval_source, language_context};
use zio_core::bytecode;
use zio_core::error::EvalError;
use zio_core::value::Value;

fn run(src: &str) -> Result<Value, EvalError> {
    let ctx = language_context(ModuleRoots::empty()).expect("bootstrap");
    eval_source(&ctx, "probe", src)
}

/// Compile-and-execute one unit on the VM path — the same discipline as
/// `compiled_literal_contract.rs`. The ADR-036 macros must expand and run
/// through the compiler, not only through the AST evaluator.
fn run_compiled(src: &str) -> Result<Value, EvalError> {
    let ctx = language_context(ModuleRoots::empty()).expect("bootstrap");
    let module = bytecode::compile_source(&ctx, "probe", src)?;
    bytecode::execute_module(&ctx, &module)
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
    // A special form is not a function value, so `labels` goes through
    // the query surface instead of `fn?`.
    let names = [
        "abs",
        "min",
        "max",
        "not=",
        "gensym",
        "now-ms",
        "monotonic-ms",
        "number->string",
        "string->number",
        "when",
        "unless",
        "every?",
        "some",
        "reverse",
        "merge",
        "update",
        "update-in",
        "contains?",
        "format",
        // ADR-036 additions. `apply`/`sort` existed before this slice;
        // the existence check pins them too since their surface changed.
        "hash-map",
        "bit-and",
        "bit-or",
        "bit-xor",
        "bit-not",
        "bit-shift-left",
        "bit-shift-right",
        "rand",
        "rand-int",
        "sin",
        "cos",
        "tan",
        "asin",
        "acos",
        "atan",
        "atan2",
        "exp",
        "log",
        "log10",
        "pow",
        "pi",
        "e",
        "sinh",
        "cosh",
        "tanh",
        "zip",
        "concat",
        "flatten",
        "partition",
        "group-by",
        "frequencies",
        "interpose",
        "char<?",
        "char<=?",
        "char>?",
        "char>=?",
        "case",
        "labels",
        "as->",
        "cond->",
        "cond->>",
        "dotimes",
    ];
    for name in names {
        if name == "labels" {
            // ADR-096 S5: `labels` is a special form; `(fn? #'labels)` is
            // a typed refusal, not an existence probe.
            assert_eq!(
                run("(get (describe-symbol 'labels) :status)").unwrap(),
                Value::Keyword("found".into()),
                "labels must resolve"
            );
            continue;
        }
        let src = format!("(fn? #'{name})");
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
    expect_rejection("(abs -9223372036854775808)", "integer overflow");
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
        (
            "(max 9007199254740993 9007199254740992.0)",
            "9007199254740993",
        ),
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
        (
            "(str-starts-with? (str (gensym \"pre-\")) \"pre-\")",
            "true",
        ),
        // The whole point (defmacro without hygiene): the generated name
        // can carry a binding through a macro expansion.
        (
            "(defmacro seven [] (let ((g (gensym))) `(let ((,g 42)) ,g))) (seven)",
            "42",
        ),
    ]);
    expect_rejection("(gensym 5)", "type error");
    match run("(gensym \"a\" \"b\")") {
        Err(EvalError::WrongArgCountRange { .. }) => {}
        other => panic!("(gensym \"a\" \"b\") must refuse two args, got {other:?}"),
    };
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
        (
            "(= (string->number \"99999999999999999999\") 99999999999999999999)",
            "true",
        ),
        (
            "(integer? (string->number \"99999999999999999999\"))",
            "true",
        ),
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
        Err(EvalError::MissingRequiredArg { min: 1, got: 0, .. }) => {}
        other => panic!("{src} must refuse the missing test, got {other:?}"),
    };
    wrong_arity("(when)");
    wrong_arity("(unless)");
}

// ── every? / some ─────────────────────────────────────────────────

#[test]
fn every_q_and_some_walk_the_collection() {
    assert_values(&[
        ("(every? #'pos? [1 2])", "true"),
        ("(every? #'pos? [1 -2])", "false"),
        ("(every? #'pos? [])", "true"),
        ("(every? #'pos? '())", "true"),
        ("(every? #'pos? nil)", "true"),
        ("(every? #'pos? [1 2 3] )", "true"),
        // some returns the first truthy result of f, not the element.
        ("(some #'even? [1 2 3])", "true"),
        ("(some (fn (x) (if (even? x) (* 10 x))) [1 2 3])", "20"),
        ("(some #'nil? [nil])", "true"),
        ("(some #'nil? [1 2])", "nil"),
        ("(some #'pos? [])", "nil"),
        ("(some #'pos? nil)", "nil"),
    ]);
    expect_rejection("(every? #'pos? 5)", "type error");
    expect_rejection("(some #'pos? 5)", "type error");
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
        ("(let ((v [1 2])) (reverse v) v)", "[1 2]"),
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
        ("(= (update {:a 1} :a #'inc) {:a 2})", "true"),
        ("(= (update {:a 1} :a #'+ 10) {:a 11})", "true"),
        // f receives extra arguments after the current value.
        (
            "(= (update {:a [1]} :a #'vector-conj 2) {:a [1 2]})",
            "true",
        ),
    ]);
    // Missing key: the `get` missing-key precedent, a typed refusal —
    // not a nil handed to f (ADR-035's difference from Clojure).
    expect_rejection("(update {} :a #'inc)", "key not found");
    expect_rejection("(update 5 :a #'inc)", "map");
}

#[test]
fn update_in_applies_f_along_a_path_and_refuses_missing_paths() {
    assert_values(&[
        (
            "(= (update-in {:a {:b 1}} [:a :b] #'inc) {:a {:b 2}})",
            "true",
        ),
        ("(= (update-in {:a 1} [:a] #'+ 5) {:a 6})", "true"),
        (
            "(= (update-in {:a {:b {:c 1}}} [:a :b :c] #'dec) {:a {:b {:c 0}}})",
            "true",
        ),
    ]);
    expect_rejection("(update-in {} [:a :b] #'inc)", "key not found");
    expect_rejection("(update-in {:a {:b 1}} [:a :x] #'inc)", "key not found");
    expect_rejection("(update-in {:a 1} [] #'inc)", "path");
    expect_rejection("(update-in {:a 1} :a #'inc)", "path");
    // A non-map at an intermediate level is the same refusal as a
    // missing key: the path does not exist.
    expect_rejection("(update-in {:a 5} [:a :b] #'inc)", "map");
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
        ("(contains? #(:a) :a)", "true"),
        ("(contains? #(:a) :b)", "false"),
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

// ── hash-map ──────────────────────────────────────────────────────

#[test]
fn hash_map_builds_a_map_and_refuses_odd_arguments() {
    assert_values(&[
        ("(= (hash-map :a 1 :b 2) {:a 1 :b 2})", "true"),
        ("(= (hash-map) {})", "true"),
        ("(= (hash-map :a 1) {:a 1})", "true"),
        // Later pairs win, like put.
        ("(= (hash-map :a 1 :a 2) {:a 2})", "true"),
        ("(map? (hash-map \"k\" [1]))", "true"),
    ]);
    expect_rejection("(hash-map :a)", "even");
    expect_rejection("(hash-map :a 1 :b)", "even");
}

// ── apply (mixed-interpolation extension) ─────────────────────────

#[test]
fn apply_spreads_the_last_collection_after_leading_arguments() {
    assert_values(&[
        // The existing two-argument form keeps its meaning.
        ("(apply #'+ [1 2 3])", "6"),
        // ADR-053: the empty list IS nil, so the empty result prints
        // as nil — the old "()" spelling is retired.
        ("(apply #'list)", "nil"),
        // ADR-036: leading arguments are spread, the final argument is
        // the spread collection.
        ("(apply #'+ 1 2 [3 4])", "10"),
        ("(apply #'vector 1 [2 3])", "[1 2 3]"),
        ("(apply #'+ 1 [2])", "3"),
    ]);
    // The final argument must still be a collection to spread.
    expect_rejection("(apply #'+ 1 2)", "type error");
    expect_rejection("(apply #'+ [1] 2)", "type error");
    // No function at all is refused, like min/max's zero-argument rule.
    match run("(apply)") {
        Err(EvalError::WrongArgCountMin { min: 1, got: 0, .. }) => {}
        other => panic!("(apply) must refuse zero arguments, got {other:?}"),
    };
}

// ── sort (optional comparator) ────────────────────────────────────

#[test]
fn sort_defaults_to_ascending_and_takes_an_optional_comparator() {
    assert_values(&[
        ("(sort [3 1 2])", "[1 2 3]"),
        ("(sort [])", "[]"),
        ("(sort [5])", "[5]"),
        // Mixed widths order exactly through the shared `<`.
        ("(sort [2 1.5 3])", "[1.5 2 3]"),
        // The explicit two-argument form is unchanged.
        ("(sort #'< [3 1 2])", "[1 2 3]"),
        ("(sort #'> [3 1 2])", "[3 2 1]"),
        // The default order covers each homogeneous domain.
        ("(sort [\"b\" \"a\"])", "[\"a\" \"b\"]"),
        ("(sort [:b :a])", "[:a :b]"),
        // Stable: equal keys keep their input order.
        (
            "(sort (fn (a b) (< (mod a 3) (mod b 3))) [3 6 1 4])",
            "[3 6 1 4]",
        ),
    ]);
    // Mixed default-order domains and unsupported values are refused.
    expect_rejection("(sort [1 \"a\"])", "type error");
    expect_rejection("(sort 5)", "type error");
    expect_rejection("(sort #'< 5)", "type error");
    match run("(sort)") {
        Err(EvalError::WrongArgCountMin { min: 1, got: 0, .. })
        | Err(EvalError::MissingRequiredArg { min: 1, got: 0, .. }) => {}
        other => panic!("(sort) must refuse zero arguments, got {other:?}"),
    };
    match run("(sort #'< [1] 2)") {
        Err(EvalError::WrongArgCountRange {
            min: 1,
            max: 2,
            got: 3,
            ..
        }) => {}
        Err(EvalError::Condition { condition, .. })
            if format!("{condition}").contains("too-many-args") => {}
        other => panic!("(sort #'< [1] 2) must refuse three arguments, got {other:?}"),
    };
}

// ── bit operations ────────────────────────────────────────────────

#[test]
fn bit_operations_have_i64_semantics_and_refuse_bad_shifts() {
    assert_values(&[
        ("(bit-and 12 10)", "8"),
        ("(bit-or 12 10)", "14"),
        ("(bit-xor 12 10)", "6"),
        ("(bit-not 0)", "-1"),
        ("(bit-not 5)", "-6"),
        // Variadic folding, one argument at a time.
        ("(bit-and 15 12 10)", "8"),
        ("(bit-or 1 2 4)", "7"),
        ("(bit-xor 1 2 4)", "7"),
        // Two's complement: -1 is all bits set.
        ("(bit-and -1 10)", "10"),
        ("(bit-shift-left 1 5)", "32"),
        ("(bit-shift-left 5 0)", "5"),
        // Shifting into the sign bit is an i64 wrap, not an error: only
        // the shift amount is constrained (ADR-036).
        ("(bit-shift-left 1 63)", "-9223372036854775808"),
        ("(bit-shift-right 8 2)", "2"),
        // Arithmetic shift keeps the sign.
        ("(bit-shift-right -8 1)", "-4"),
    ]);
    expect_rejection("(bit-shift-left 1 -1)", "shift");
    expect_rejection("(bit-shift-left 1 64)", "shift");
    expect_rejection("(bit-shift-right 1 64)", "shift");
    expect_rejection("(bit-and 1.5 2)", "type error");
    expect_rejection("(bit-and 1 :two)", "type error");
    expect_rejection("(bit-not 1.5)", "type error");
    // bigint is outside the i64 semantics the ADR pins.
    expect_rejection("(bit-and 99999999999999999999 1)", "type error");
}

// ── rand / rand-int ───────────────────────────────────────────────

#[test]
fn rand_and_rand_int_stay_in_range_and_refuse_bad_bounds() {
    assert_values(&[
        ("(float? (rand))", "true"),
        ("(and (<= 0 (rand)) (< (rand) 1))", "true"),
        ("(float? (rand 5))", "true"),
        ("(and (<= 0 (rand 5)) (< (rand 5) 5))", "true"),
        ("(integer? (rand-int 10))", "true"),
        ("(and (<= 0 (rand-int 10)) (< (rand-int 10) 10))", "true"),
        // bound 1 makes rand-int deterministic: the only integer in
        // [0, 1) is 0.
        ("(= (rand-int 1) 0)", "true"),
    ]);
    expect_rejection("(rand 0)", "positive");
    expect_rejection("(rand -1)", "positive");
    expect_rejection("(rand-int 0)", "positive");
    expect_rejection("(rand-int -5)", "positive");
    expect_rejection("(rand \"x\")", "type error");
    expect_rejection("(rand :a)", "type error");
    expect_rejection("(rand-int 2.5)", "type error");
    expect_rejection("(rand-int \"5\")", "type error");
    match run("(rand-int)") {
        Err(EvalError::WrongArgCount {
            expected: 1,
            got: 0,
            ..
        }) => {}
        other => panic!("(rand-int) must refuse zero arguments, got {other:?}"),
    };
    match run("(rand 1 2)") {
        Err(EvalError::WrongArgCountRange {
            min: 0,
            max: 1,
            got: 2,
            ..
        }) => {}
        other => panic!("(rand 1 2) must refuse two arguments, got {other:?}"),
    };
}

// ── zip ───────────────────────────────────────────────────────────

#[test]
fn zip_pairs_across_collections_taking_the_shortest() {
    assert_values(&[
        (
            "(= (zip [1 2 3] [:a :b :c]) [[1 :a] [2 :b] [3 :c]])",
            "true",
        ),
        // The shortest collection decides the row count.
        ("(= (zip [1 2] [:a :b :c]) [[1 :a] [2 :b]])", "true"),
        ("(= (zip '(1 2) [:a :b]) [[1 :a] [2 :b]])", "true"),
        ("(= (zip [1 2] [3 4] [5 6]) [[1 3 5] [2 4 6]])", "true"),
        ("(= (zip) [])", "true"),
        ("(= (zip []) [])", "true"),
        ("(= (zip [1 2] '() [:a]) [])", "true"),
    ]);
    expect_rejection("(zip 5 [1])", "type error");
}

// ── concat ────────────────────────────────────────────────────────

#[test]
fn concat_flattens_one_level_into_a_new_vector() {
    assert_values(&[
        ("(= (concat [1 2] '(3 4) [5]) [1 2 3 4 5])", "true"),
        ("(= (concat) [])", "true"),
        // nil contributes nothing, aligned with into.
        ("(= (concat [1] nil [2]) [1 2])", "true"),
        // One level only: nested collections stay elements.
        ("(= (concat [[1]] [[2]]) [[1] [2]])", "true"),
        ("(= (concat [1 2] nil) [1 2])", "true"),
    ]);
    expect_rejection("(concat 5)", "type error");
}

// ── flatten ───────────────────────────────────────────────────────

#[test]
fn flatten_flattens_nested_sequences_and_skips_nil_elements() {
    assert_values(&[
        ("(= (flatten [1 [2 [3] nil 4]]) [1 2 3 4])", "true"),
        ("(= (flatten [[[]]]) [])", "true"),
        ("(= (flatten nil) [])", "true"),
        ("(= (flatten []) [])", "true"),
        // Strings are elements, not sequences to flatten.
        ("(= (flatten [\"ab\" [1]]) [\"ab\" 1])", "true"),
        ("(= (flatten '(1 (2 3))) [1 2 3])", "true"),
    ]);
    expect_rejection("(flatten 5)", "type error");
}

// ── partition ─────────────────────────────────────────────────────

#[test]
fn partition_keeps_short_tail_blocks() {
    assert_values(&[
        ("(= (partition 2 [1 2 3 4 5]) [[1 2] [3 4] [5]])", "true"),
        ("(= (partition 3 [1 2]) [[1 2]])", "true"),
        ("(= (partition 2 []) [])", "true"),
        ("(= (partition 2 nil) [])", "true"),
        ("(= (partition 1 '(1 2)) [[1] [2]])", "true"),
        ("(= (partition 3 [1 2 3]) [[1 2 3]])", "true"),
    ]);
    expect_rejection("(partition 0 [1 2])", "positive integer");
    expect_rejection("(partition -1 [1 2])", "positive integer");
    expect_rejection("(partition :x [1])", "positive integer");
    expect_rejection("(partition 1.5 [1])", "positive integer");
}

// ── group-by ──────────────────────────────────────────────────────

#[test]
fn group_by_buckets_by_f_result() {
    assert_values(&[
        (
            "(= (group-by #'odd? [1 2 3 4]) {true [1 3] false [2 4]})",
            "true",
        ),
        // Keywords are not callable in zio, so key extraction goes
        // through a function.
        (
            "(= (group-by (fn (m) (get m :k)) [{:k :a} {:k :b} {:k :a}]) {:a [{:k :a} {:k :a}] :b [{:k :b}]})",
            "true",
        ),
        ("(= (group-by #'inc []) {})", "true"),
        ("(= (group-by #'inc nil) {})", "true"),
        // Bucket order follows the collection's order.
        (
            "(= (group-by (fn (x) (mod x 2)) [1 2 3]) {1 [1 3] 0 [2]})",
            "true",
        ),
    ]);
    expect_rejection("(group-by 5 [1])", "function");
    expect_rejection("(group-by #'odd? 5)", "type error");
}

// ── frequencies ───────────────────────────────────────────────────

#[test]
fn frequencies_counts_elements() {
    assert_values(&[
        ("(= (frequencies [:a :b :a]) {:a 2 :b 1})", "true"),
        ("(= (frequencies [1 1 2 1]) {1 3 2 1})", "true"),
        ("(= (frequencies []) {})", "true"),
        ("(= (frequencies nil) {})", "true"),
    ]);
    expect_rejection("(frequencies 5)", "type error");
}

// ── interpose ─────────────────────────────────────────────────────

#[test]
fn interpose_places_sep_between_elements() {
    assert_values(&[
        (
            "(= (interpose \", \" [\"a\" \"b\" \"c\"]) [\"a\" \", \" \"b\" \", \" \"c\"])",
            "true",
        ),
        ("(= (interpose 0 [7]) [7])", "true"),
        ("(= (interpose 0 []) [])", "true"),
        ("(= (interpose 0 nil) [])", "true"),
        ("(= (interpose 0 '(1 2 3)) [1 0 2 0 3])", "true"),
    ]);
    expect_rejection("(interpose 0 5)", "type error");
}

// ── char comparisons ──────────────────────────────────────────────

#[test]
fn char_comparisons_order_by_scalar() {
    assert_values(&[
        ("(char<? #\\a #\\b)", "true"),
        ("(char<? #\\b #\\a)", "false"),
        ("(char<? #\\a #\\a)", "false"),
        ("(char<=? #\\a #\\a)", "true"),
        ("(char<=? #\\b #\\a)", "false"),
        ("(char>? #\\b #\\a)", "true"),
        ("(char>? #\\a #\\b)", "false"),
        ("(char>=? #\\a #\\a)", "true"),
        // Scalar ordering across the whole range, multibyte included.
        ("(char<? #\\a #\\中)", "true"),
    ]);
    expect_rejection("(char<? \"a\" #\\b)", "type error");
    expect_rejection("(char<=? #\\a :b)", "type error");
    match run("(char<? #\\a)") {
        Err(EvalError::WrongArgCount {
            expected: 2,
            got: 1,
            ..
        }) => {}
        other => panic!("(char<? #\\a) must refuse one argument, got {other:?}"),
    };
    match run("(char>? #\\a #\\b #\\c)") {
        Err(EvalError::WrongArgCount {
            expected: 2,
            got: 3,
            ..
        }) => {}
        other => panic!("three char>? args must be refused, got {other:?}"),
    };
}

// ── case ──────────────────────────────────────────────────────────

#[test]
fn case_compares_test_values_with_equals_and_else_is_default() {
    assert_values(&[
        ("(case 2 1 :one 2 :two (else :other))", ":two"),
        ("(case :b :a 1 :b 2)", "2"),
        ("(case \"b\" \"a\" 1 \"b\" 2)", "2"),
        // Test values are data: a symbol clause is not evaluated.
        ("(case 'x y 1 x 2)", "2"),
        // The cond-style default clause.
        ("(case 9 1 :one (else :default))", ":default"),
        // No match and no default falls through like cond.
        ("(case 9 1 :one)", "nil"),
    ]);
    // An odd trailing clause is a dangling test value.
    expect_rejection("(case 1 2)", "case");
    // The default clause is only allowed last.
    expect_rejection("(case 1 (else 1) 2)", "case");
    // The test expression is evaluated exactly once.
    assert_values(&[(
        "(def case-hits 0) (case (do (set! case-hits (+ case-hits 1)) 2) 1 :one 2 :two) case-hits",
        "1",
    )]);
}

// ── labels ─────────────────────────────────────────────────────────

#[test]
fn labels_binds_functions_in_the_function_namespace() {
    // ADR-086/ADR-096: letfn retired into labels — it binds FUNCTIONS. The names it binds
    // live in the function namespace, so head calls resolve through the
    // function slot (the rule flet/labels already follow, ADR-044 B3.2).
    assert_values(&[
        ("(labels [(f (x) (* 2 x)) (g (y) (+ y 1))] (g (f 5)))", "11"),
        // Multi-form bodies, last value returned.
        ("(labels [(f (x) x)] (f 1) (f 2))", "2"),
        ("(labels [] 42)", "42"),
        // Mutual recursion: every name is bound as a function before any
        // body runs, so a spec body may call a sibling (CL letfn).
        ("(labels [(f (x) (* x 3)) (g (y) (f y))] (g 2))", "6"),
        // The binding is a function: reading it needs #' (ADR-044).
        ("(labels [(f (x) (* x 2))] (call (function f) 21))", "42"),
    ]);
    // A letfn name is not a value — the value read points at #'f.
    expect_rejection("(labels [(f (x) x)] f)", "use #'f");
    // A malformed spec container is a typed refusal naming letfn.
    expect_rejection("(labels \"x\" 1)", "flet/labels specs must be a list");
}

// ── as-> ──────────────────────────────────────────────────────────

#[test]
fn as_threads_under_a_name() {
    assert_values(&[
        ("(as-> 5 x (+ x 1) (* x 2))", "12"),
        ("(= (as-> [1 2 3] v (rest v)) [2 3])", "true"),
        ("(as-> 5 x)", "5"),
        // The name is visible inside each step's arguments too.
        ("(as-> [1 2] v (get v 0) (+ 100 v))", "101"),
    ]);
    match run("(as-> 5)") {
        Err(EvalError::MissingRequiredArg { min: 2, got: 1, .. }) => {}
        other => panic!("(as-> 5) must refuse one argument, got {other:?}"),
    };
}

// ── cond-> / cond->> ──────────────────────────────────────────────

#[test]
fn cond_thread_applies_only_truthy_steps() {
    assert_values(&[
        ("(cond-> 5 true inc false (* 10))", "6"),
        ("(cond-> 5 false inc true (+ 3))", "8"),
        // The form receives the threaded value as its first argument.
        ("(= (cond-> {} true (put :a 1)) {:a 1})", "true"),
        (
            "(= (cond-> [1 2 3] true (vector-conj 4)) [1 2 3 4])",
            "true",
        ),
        // Tests are evaluated as written, not threaded; a falsy test
        // skips only its own form.
        ("(cond-> 5 (= 5) inc false (error \"never\"))", "6"),
        ("(cond->> 5 true (+ 1) false (* 2))", "6"),
        ("(= (cond->> [1 2 3] true (map #'inc)) '(2 3 4))", "true"),
        ("(reduce #'+ 0 (cond->> [1 2 3] true (map #'inc)))", "9"),
        // No truthy steps: the expression itself.
        ("(cond-> 5 false inc)", "5"),
    ]);
}

// ── dotimes ───────────────────────────────────────────────────────

#[test]
fn dotimes_runs_n_times_with_index() {
    assert_values(&[
        // Accumulated through set! on a def'd var: 0+1+2+3.
        (
            "(def dt-total 0) (dotimes [i 4] (set! dt-total (+ dt-total i))) dt-total",
            "6",
        ),
        // Zero iterations never run the body.
        ("(dotimes [i 0] (error \"boom\"))", "nil"),
        // Exactly n iterations: the index reaches n-1 but never n.
        (
            "(dotimes [i 3] (if (= i 3) (error \"past-the-end\")))",
            "nil",
        ),
    ]);
    // Reaching index 2 out of 10 proves order and count.
    expect_rejection(
        "(dotimes [i 10] (if (= i 2) (error \"reached-two\")))",
        "reached-two",
    );
    expect_rejection("(dotimes 5)", "dotimes");
    expect_rejection("(dotimes [i] 1)", "dotimes");
}

// ── SICP slice (ADR-041): range-list / mutable-cell / stream ──────
// Three controlled primitives that close the SICP teaching detours the
// completeness audit recorded (docs/plan/history/2026-11-09-sicp-completeness-audit.md
// §3.2/§6.3): a list interval for car/cdr, a first-class mutable box,
// and the delay/cons-stream macro pair on the binary regular table.

#[test]
fn sicp_slice_surface_names_resolve() {
    let names = [
        "range-list",
        "make-cell",
        "cell-get",
        "cell-set!",
        "delay",
        "cons-stream",
        "force",
        "stream-car",
        "stream-cdr",
    ];
    for name in names {
        let src = format!("(fn? #'{name})");
        let value = run(&src).unwrap_or_else(|e| panic!("{name} must resolve: {e}"));
        assert_eq!(value, Value::Boolean(true), "{name} must be callable");
    }
}

// ── range-list ────────────────────────────────────────────────────

#[test]
fn range_list_is_the_list_counterpart_of_range() {
    assert_values(&[
        ("(= (range-list 5) '(0 1 2 3 4))", "true"),
        ("(= (range-list 2 5) '(2 3 4))", "true"),
        ("(= (range-list 0) '())", "true"),
        // start > end: empty, the same rule as range.
        ("(= (range-list 5 2) '())", "true"),
        ("(= (range-list 3 3) '())", "true"),
        // The whole point: car/cdr accept it.
        ("(car (range-list 5))", "0"),
        ("(= (cdr (range-list 5)) '(1 2 3 4))", "true"),
        ("(cdr (range-list 1))", "nil"),
        ("(list? (range-list 3))", "true"),
        // Elements are exactly range's, both arities.
        ("(= (apply #'vector (range-list 4)) (range 4))", "true"),
        ("(= (apply #'vector (range-list 2 7)) (range 2 7))", "true"),
        ("(= (count (range-list 2 102)) 100)", "true"),
    ]);
    // Refusals are range's own typed errors, inherited by forwarding.
    expect_rejection("(range-list \"x\")", "type error");
    expect_rejection("(range-list :a :b)", "type error");
    // Zero args: refused by the variadic binding, like every defn.
    match run("(range-list)") {
        Err(EvalError::MissingRequiredArg { min: 1, got: 0, .. }) => {}
        other => panic!("(range-list) must refuse zero args, got {other:?}"),
    }
    // Three arguments are refused by name, not passed through.
    expect_rejection("(range-list 1 2 3)", "range-list takes");
}

// ── mutable-cell ──────────────────────────────────────────────────

#[test]
fn cells_read_write_and_isolate_a_private_slot() {
    assert_values(&[
        ("(let ((c (make-cell 42))) (cell-get c))", "42"),
        ("(cell-get (make-cell \"s\"))", "\"s\""),
        ("(cell-get (make-cell nil))", "nil"),
        ("(cell-get (make-cell [1 2]))", "[1 2]"),
        // A write is visible to the next read.
        (
            "(let ((c (make-cell 1))) (cell-set! c 99) (cell-get c))",
            "99",
        ),
        // cell-set! returns the written value, the same value set! yields.
        ("(let ((c (make-cell 1))) (cell-set! c 9))", "9"),
        // Read-modify-write through the same cell.
        (
            "(let ((c (make-cell 0))) (cell-set! c (inc (cell-get c))) (cell-get c))",
            "1",
        ),
        // Two cells are independent, even with equal contents.
        (
            "(let ((a (make-cell 1)) (b (make-cell 1))) (cell-set! a 5) (cell-get b))",
            "1",
        ),
        (
            "(let ((a (make-cell 1)) (b (make-cell 1))) (cell-set! b 5) (cell-get a))",
            "1",
        ),
        // The cell survives the scope that made it.
        ("(cell-get ((fn () (make-cell 7))))", "7"),
        // Any value fits the box, functions included.
        ("(let ((c (make-cell #'inc))) (call (cell-get c) 41))", "42"),
    ]);
}

#[test]
fn cells_are_identities_like_packages() {
    assert_values(&[
        // Same cell: identical under eqv? and =.
        ("(let ((c (make-cell 1))) (eqv? c c))", "true"),
        ("(let ((c (make-cell 1))) (= c c))", "true"),
        // Distinct cells never compare the same, even with equal contents.
        ("(eqv? (make-cell 1) (make-cell 1))", "false"),
        ("(= (make-cell 1) (make-cell 1))", "false"),
        // Identity is the box, not the contents.
        (
            "(let ((c (make-cell 1))) (cell-set! c 2) (eqv? c c))",
            "true",
        ),
    ]);
    // Non-function arguments are refused by name (ADR-041's strict
    // rejection for everything that is not a function value).
    expect_rejection("(cell-get 5)", "cell-get");
    expect_rejection("(cell-get \"x\")", "cell-get");
    expect_rejection("(cell-get nil)", "cell-get");
    expect_rejection("(cell-set! 5 1)", "cell-set!");
    expect_rejection("(cell-set! :a 1)", "cell-set!");
}

// ── stream primitives ─────────────────────────────────────────────

#[test]
fn delay_forces_exactly_once() {
    assert_values(&[
        ("(force (delay (+ 1 2)))", "3"),
        ("(force (delay 5))", "5"),
        ("(force (delay nil))", "nil"),
        // Memoization: three forces, one evaluation.
        (
            "(def delay-hits 0) (let ((p (delay (do (set! delay-hits (+ delay-hits 1)) 42)))) (force p) (force p) (force p) delay-hits)",
            "1",
        ),
        // Repeated forces return the first evaluation's value, even when
        // that value came from reading a mutable binding.
        (
            "(def dm-hits 0) (let ((p (delay (do (set! dm-hits (+ dm-hits 1)) dm-hits)))) (force p) (force p))",
            "1",
        ),
    ]);
    expect_rejection("(force 5)", "not a function");
    // delay takes exactly one expression (a fixed macro parameter).
    match run("(delay)") {
        Err(EvalError::WrongArgCount {
            expected: 1,
            got: 0,
            ..
        }) => {}
        other => panic!("(delay) must refuse zero args, got {other:?}"),
    }
}

#[test]
fn cons_stream_is_lazy_in_the_tail() {
    // Building the cell must not evaluate the tail expression at all.
    assert_values(&[
        ("(stream-car (cons-stream 1 (error \"boom\")))", "1"),
        ("(stream-car (cons-stream :a nil))", ":a"),
        // Forcing the tail walks to the next cell.
        (
            "(stream-car (stream-cdr (cons-stream 1 (cons-stream 2 nil))))",
            "2",
        ),
    ]);
    // Forcing the poison tail is what detonates it.
    expect_rejection("(stream-cdr (cons-stream 1 (error \"boom\")))", "boom");
    // The tail evaluates once no matter how often the cell is walked.
    assert_values(&[(
        "(def tail-hits 0) (def s (cons-stream :head (do (set! tail-hits (+ tail-hits 1)) (cons-stream :tail nil)))) (stream-cdr s) (stream-cdr s) (stream-cdr s) tail-hits",
        "1",
    )]);
    match run("(cons-stream 1)") {
        Err(EvalError::WrongArgCount {
            expected: 2,
            got: 1,
            ..
        }) => {}
        other => panic!("(cons-stream 1) must refuse one arg, got {other:?}"),
    }
}

#[test]
fn stream_accessors_refuse_non_streams() {
    // The empty stream is nil, and car's typed refusal is the guard:
    // SICP semantics say the empty stream has no car/cdr.
    expect_rejection("(stream-car 5)", "type error");
    expect_rejection("(stream-car nil)", "type error");
    expect_rejection("(stream-cdr 5)", "type error");
    // ADR-053: nil IS the empty list, so `(cdr nil)` is nil (the CL
    // answer) — but the empty stream has no tail THUNK to call, and
    // asking for it still lands on car's typed refusal.
    expect_rejection("(stream-cdr nil)", "type error");
}

#[test]
fn the_sieve_and_fibs_run_on_the_stream_primitives() {
    // The audit's S5 load rebuilt on the core.zio primitives only.
    let program = concat!(
        "(defun sref (s n) (if (= n 0) (stream-car s) (sref (stream-cdr s) (dec n)))) ",
        "(defun int-gen (n) (cons-stream n (int-gen (+ n 1)))) ",
        "(defun stream-filter (p s) ",
        "  (if (nil? s) nil ",
        "    (if (call p (stream-car s)) ",
        "      (cons-stream (stream-car s) (stream-filter p (stream-cdr s))) ",
        "      (stream-filter p (stream-cdr s))))) ",
        "(defun sieve (s) ",
        "  (cons-stream (stream-car s) ",
        "    (sieve (stream-filter (fn (x) (not= 0 (mod x (stream-car s)))) (stream-cdr s))))) ",
        "(defun fib-gen (a b) (cons-stream a (fib-gen b (+ a b)))) ",
        "(def fibs (fib-gen 0 1)) ",
        "(def primes (sieve (int-gen 2))) ",
    );
    let cases = [
        ("(sref (int-gen 1) 999)", "1000"),
        // The audit's pinned numbers: the 100th prime is 541 and
        // stream-ref fibs 10 is 55.
        ("(sref primes 99)", "541"),
        ("(sref primes 0)", "2"),
        ("(sref fibs 10)", "55"),
    ];
    for (tail, expected) in cases {
        let src = format!("{program} {tail}");
        let value = run(&src).unwrap_or_else(|e| panic!("{tail} failed: {e}"));
        assert_eq!(value.to_string(), expected, "{tail} produced {value}");
    }
}

// ── compile-path end-to-end (ADR-041 验收命令) ────────────────────
// The ADR-041 macros and the box must survive the self-hosted compiler,
// not only the AST evaluator (same discipline as the ADR-036 gate).

#[test]
fn sicp_slice_runs_on_the_compiled_vm_path() {
    let cases: Vec<(&str, Value)> = vec![
        ("(force (delay (+ 1 2)))", Value::Integer(3)),
        // Laziness survives the compiler: the tail is data, not code run
        // at expansion or compile time.
        (
            "(stream-car (cons-stream 1 (error \"boom\")))",
            Value::Integer(1),
        ),
        (
            "(stream-car (stream-cdr (cons-stream 1 (cons-stream 2 nil))))",
            Value::Integer(2),
        ),
        ("(car (range-list 3))", Value::Integer(0)),
        ("(count (range-list 2 6))", Value::Integer(4)),
        (
            "(let ((c (make-cell 1))) (cell-set! c 41) (inc (cell-get c)))",
            Value::Integer(42),
        ),
        ("(eqv? (make-cell 1) (make-cell 1))", Value::Boolean(false)),
        (
            "(defun sref (s n) (if (= n 0) (stream-car s) (sref (stream-cdr s) (dec n)))) \
             (defun fib-gen (a b) (cons-stream a (fib-gen b (+ a b)))) \
             (sref (fib-gen 0 1) 10)",
            Value::Integer(55),
        ),
    ];
    for (src, expected) in cases {
        let value = run_compiled(src).unwrap_or_else(|e| panic!("{src} failed: {e}"));
        assert_eq!(value, expected, "{src} produced {value}");
    }
    // The full sieve on the compiler path, prime 100 included.
    let sieve = concat!(
        "(defun sref (s n) (if (= n 0) (stream-car s) (sref (stream-cdr s) (dec n)))) ",
        "(defun int-gen (n) (cons-stream n (int-gen (+ n 1)))) ",
        "(defun stream-filter (p s) ",
        "  (if (nil? s) nil ",
        "    (if (call p (stream-car s)) ",
        "      (cons-stream (stream-car s) (stream-filter p (stream-cdr s))) ",
        "      (stream-filter p (stream-cdr s))))) ",
        "(defun sieve (s) ",
        "  (cons-stream (stream-car s) ",
        "    (sieve (stream-filter (fn (x) (not= 0 (mod x (stream-car s)))) (stream-cdr s))))) ",
        "(sref (sieve (int-gen 2)) 99)",
    );
    let value = run_compiled(sieve).unwrap_or_else(|e| panic!("sieve failed: {e}"));
    assert_eq!(value, Value::Integer(541));
    // A typed refusal keeps its category on the compile path too.
    let err = run_compiled("(force 5)").expect_err("forcing a non-function must be refused");
    assert!(
        err.to_string().contains("not a function"),
        "force of 5 must name the refusal: {err}"
    );
}

// ── compile-path end-to-end (ADR-036 验收命令) ────────────────────
// The ADR-036 macros are macro expansions; the acceptance gate demands
// they expand and execute through the self-hosted compiler, not only on
// the AST evaluator.

#[test]
fn adr036_macros_expand_and_execute_on_the_compiled_vm_path() {
    let cases: Vec<(&str, Value)> = vec![
        (
            "(case 2 1 :one 2 :two (else :other))",
            Value::Keyword("two".into()),
        ),
        (
            "(case 9 1 :one (else :default))",
            Value::Keyword("default".into()),
        ),
        ("(labels [(f (x) (* 2 x))] (f 21))", Value::Integer(42)),
        ("(as-> 5 x (+ x 1) (* x 2))", Value::Integer(12)),
        ("(cond-> 5 true inc false (* 10))", Value::Integer(6)),
        (
            "(reduce #'+ 0 (cond->> [1 2 3] true (map #'inc)))",
            Value::Integer(9),
        ),
        (
            "(def ct-total 0) (dotimes [i 4] (set! ct-total (+ ct-total i))) ct-total",
            Value::Integer(6),
        ),
        // The slice's new data functions ride the same pipeline.
        ("(count (hash-map :a 1 :b 2))", Value::Integer(2)),
        ("(first (sort [3 1 2]))", Value::Integer(1)),
        ("(count (zip [1 2] [3 4]))", Value::Integer(2)),
    ];
    for (src, expected) in cases {
        let value = run_compiled(src).unwrap_or_else(|e| panic!("{src} failed: {e}"));
        assert_eq!(value, expected, "{src} produced {value}");
    }
    // A typed rejection keeps its category on the compile path too.
    let err = run_compiled("(case 1 2)").expect_err("odd case clauses must be refused");
    assert!(
        err.to_string().contains("case"),
        "odd case clauses must name case: {err}"
    );
}

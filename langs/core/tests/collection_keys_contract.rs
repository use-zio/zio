//! Keys-and-collections contract: the one shared data set behind the
//! second-batch chapters (值与集合 / 标准库 / 数值模型).
//!
//! The plan fixes ONE set of keys and collections for all three
//! chapters: a machine integer 5, the same value in the bignum
//! representation, and 2^64 (beyond machine width). Everything here
//! runs on the ADR-021 authority face (bytecode::run_source).
//!
//! 1. **`into` covers list and vector targets symmetrically.** A list
//!    to gets from's elements AT ITS END in order (CL append); a
//!    vector to gets them conjed; an empty from leaves to unchanged;
//!    non-sequential to/from are typed rejections. The list branch
//!    terminates on every sequential from — the old recursion relied
//!    on a nil that vector rests never reach (issue #58).
//! 2. **The same integer value is one map key across widths.** The
//!    spec (ADR-028 细则) promises `=` computes numerically across
//!    widths and「同值跨宽度作为映射键」— machine 5 and the bignum 5
//!    hit the same slot, `assoc` merges them, and 2^64 (beyond i64)
//!    stays a distinct key from every machine integer.
//! 3. **Persistent updates share structure; mutable cells are visible
//!    through it.** `assoc`/`vector-conj` leave the original intact,
//!    and a delivered future inside a persistent collection changes
//!    what readers of the ORIGINAL structure observe — the cell, not
//!    the collection, mutated.
//!
//! Overflow, super-wide literal exactness, JSON/mirror round-trips are
//! `numeric_boundary_contract`'s territory; only the key-facing slice
//! of that surface repeats here against the shared keys.

use std::sync::Arc;

use im::vector;
use zio_core::bootstrap::{ModuleRoots, language_context};
use zio_core::bytecode;
use zio_core::value::Value;

/// The shared key set, named in source so every case reads the same
/// data: `machine-5`, `bignum-5` (the same value in the bignum
/// representation, produced by arithmetic), `wide` (2^64).
const KEYS_DEF: &str = "(def machine-5 5)\n\
                        (def bignum-5 (- 18446744073709551616 18446744073709551611))\n\
                        (def wide 18446744073709551616)\n";

fn run(source: &str) -> Value {
    let ctx = language_context(ModuleRoots::empty()).expect("bootstrap");
    bytecode::run_source(&ctx, "keys.zio", source)
        .unwrap_or_else(|e| panic!("run failed: {e}\n{source}"))
}

fn ints(values: &[i64]) -> Value {
    Value::Vector(Arc::new(
        values.iter().copied().map(Value::Integer).collect(),
    ))
}

// ── 1. into covers both targets (标准库章) ──────────────────────

#[test]
fn into_appends_in_order_for_both_targets() {
    // Vector target: from's elements conjed, whatever from is.
    for from in ["(list 1 2)", "[1 2]"] {
        assert_eq!(
            run(&format!("(into [] {from})")),
            ints(&[1, 2]),
            "(into [] {from})"
        );
        assert_eq!(
            run(&format!("(into [0] {from})")),
            ints(&[0, 1, 2]),
            "(into [0] {from})"
        );
    }

    // List target: from's elements AT THE END, in order (CL append) —
    // list or vector from alike. `into () [1 2]` is issue #58: the
    // old list branch recursed on a nil that vector rests never reach.
    for from in ["(list 1 2)", "[1 2]"] {
        assert_eq!(
            run(&format!("(into (list) {from})")),
            Value::from_spine(Arc::new(vector![Value::Integer(1), Value::Integer(2)])),
            "(into () {from})"
        );
        assert_eq!(
            run(&format!("(into (list 0) {from})")),
            Value::from_spine(Arc::new(vector![
                Value::Integer(0),
                Value::Integer(1),
                Value::Integer(2)
            ])),
            "(into (0) {from})"
        );
    }

    // Empty from leaves to unchanged, for every representation of
    // empty (nil, empty list, empty vector) and both targets.
    assert_eq!(run("(into [] (list))"), ints(&[]));
    assert_eq!(run("(into [] [])"), ints(&[]));
    assert_eq!(run("(into [0 1] [])"), ints(&[0, 1]));
    assert_eq!(
        run("(into (list 0) (list))"),
        Value::from_spine(Arc::new(vector![Value::Integer(0)]))
    );
    assert_eq!(
        run("(into (list 0) nil)"),
        Value::from_spine(Arc::new(vector![Value::Integer(0)]))
    );
    // An empty list to is a real value, not nil — appending to it
    // must not walk into it (the old code took its car).
    assert_eq!(
        run("(into (list) (list))"),
        Value::from_spine(Arc::new(vector![]))
    );
    assert_eq!(
        run("(into (list) (list 1))"),
        Value::from_spine(Arc::new(vector![Value::Integer(1)]))
    );
}

#[test]
fn into_rejects_non_sequential_targets_and_sources() {
    let ctx = language_context(ModuleRoots::empty()).expect("bootstrap");
    for source in [
        "(into \"x\" [1])",
        "(into [] \"xy\")",
        "(into (list) \"xy\")",
    ] {
        let error = bytecode::run_source(&ctx, "rej.zio", source).expect_err(source);
        // The vector target rejections come from the natives as
        // `type error`; the list target types its own from-check with
        // the stdlib `(error ...)` convention.
        assert!(
            error.to_string().contains("type error")
                || error.to_string().contains("into: from must be"),
            "{source} must be a typed rejection, got: {error}"
        );
    }
}

// ── 2. one value, one key, across widths (数值+值章) ─────────────

#[test]
fn cross_width_integer_keys_hit_both_ways() {
    // The bignum 5 hits the machine-5 slot and the machine 5 hits the
    // bignum-5 slot — same value, same key, whichever representation
    // it arrived in.
    let value = run(&format!(
        "{KEYS_DEF}(def m {{machine-5 \"machine\"}})\n\
         [(get m bignum-5) (get m machine-5)]"
    ));
    assert_eq!(
        value,
        Value::Vector(Arc::new(vector![
            Value::String("machine".into()),
            Value::String("machine".into()),
        ]))
    );

    let value = run(&format!(
        "{KEYS_DEF}(def m {{bignum-5 \"wide-repr\"}})\n\
         [(get m machine-5) (get m bignum-5)]"
    ));
    assert_eq!(
        value,
        Value::Vector(Arc::new(vector![
            Value::String("wide-repr".into()),
            Value::String("wide-repr".into()),
        ]))
    );

    // `assoc` merges the representations into ONE slot, and the keys
    // of a literal map holding both count as one key.
    let value = run(&format!(
        "{KEYS_DEF}(count (keys {{bignum-5 \"a\" machine-5 \"b\"}}))"
    ));
    assert_eq!(value, Value::Integer(1), "same value = one key");

    let value = run(&format!(
        "{KEYS_DEF}(assoc {{machine-5 \"m\" bignum-5 \"b\"}} machine-5 \"five\")"
    ));
    let Value::Map(map) = value else {
        panic!("assoc must return a map");
    };
    assert_eq!(map.iter().count(), 1, "the two representations merge");
    assert_eq!(
        map.get(&Value::Integer(5)),
        Some(&Value::String("five".into())),
        "the update lands on the shared slot"
    );

    // Structural equality agrees with the key behavior.
    let value = run(&format!(
        "{KEYS_DEF}[(core--equal? machine-5 bignum-5) (= machine-5 bignum-5)]"
    ));
    assert_eq!(
        value,
        Value::Vector(Arc::new(vector![
            Value::Boolean(true),
            Value::Boolean(true),
        ]))
    );
}

#[test]
fn beyond_machine_width_stays_a_distinct_key() {
    // 2^64 (beyond i64) is its own key: it hits itself, arithmetic
    // producing the same value hits it, and no machine integer does.
    let value = run(&format!(
        "{KEYS_DEF}(def m {{wide \"w\"}})\n\
         [(get m wide) (get m (+ 18446744073709551615 1)) (contains? m machine-5)]"
    ));
    assert_eq!(
        value,
        Value::Vector(Arc::new(vector![
            Value::String("w".into()),
            Value::String("w".into()),
            Value::Boolean(false),
        ]))
    );

    // And the wide key in a machine-keyed map is simply absent.
    let ctx = language_context(ModuleRoots::empty()).expect("bootstrap");
    let error = bytecode::run_source(
        &ctx,
        "wide.zio",
        &format!("{KEYS_DEF}(get {{machine-5 \"m\"}} wide)"),
    )
    .expect_err("wide key must not hit a machine slot");
    assert!(error.to_string().contains("key not found"), "{error}");
}

// ── 3. persistent sharing + mutable cells (值章) ─────────────────

#[test]
fn persistent_updates_leave_the_original_intact() {
    // Maps: assoc builds a NEW map; the original keeps its shape.
    let value = run(&format!(
        "{KEYS_DEF}(def base {{machine-5 \"five\" wide \"wide\"}})\n\
         (def extended (assoc base machine-5 \"updated\"))\n\
         [(get base wide) (get extended wide) (get extended machine-5)]"
    ));
    assert_eq!(
        value,
        Value::Vector(Arc::new(vector![
            Value::String("wide".into()),
            Value::String("wide".into()),
            Value::String("updated".into()),
        ]))
    );

    // Vectors: conj also shares — the original holds its length.
    let value = run(&format!(
        "{KEYS_DEF}(def v [1 2])\n\
         (def v2 (vector-conj v 3))\n\
         [(count v) (count v2) (get v 0)]"
    ));
    assert_eq!(
        value,
        Value::Vector(Arc::new(vector![
            Value::Integer(2),
            Value::Integer(3),
            Value::Integer(1),
        ]))
    );
}

#[test]
fn a_delivered_cell_is_visible_through_the_shared_structure() {
    // The plan's 值与集合 case: a persistent collection holding a
    // mutable cell. Delivering the promise changes what readers of the
    // ORIGINAL map observe — the cell mutated, the collection did not.
    // Reading before delivery is itself a typed rejection ("promise
    // not delivered"), caught here as the before-state.
    let value = run(&format!(
        "{KEYS_DEF}(def cell (promise))\n\
         (def m {{machine-5 cell wide \"wide\"}})\n\
         (def before (try (deref (get m machine-5)) (catch any :undelivered)))\n\
         (deliver cell 99)\n\
         [(deref (get m machine-5)) before (get m wide)]"
    ));
    assert_eq!(
        value,
        Value::Vector(Arc::new(vector![
            Value::Integer(99),
            Value::Keyword("undelivered".into()),
            Value::String("wide".into()),
        ]))
    );
}

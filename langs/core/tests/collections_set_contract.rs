//! Collections contract — the set value type and the collection
//! operations around it (ADR-069).
//!
//! ADR-069 replaces the map-backed set with a value type of its own
//! and makes `conj`/`into` type-preserving. This file pins the
//! clauses that decision lists:
//!
//! 1. **The set is a value type.** `#(…)` reads as a set, prints as
//!    the reading form, `set?` answers on the type, `type` names it
//!    `:set`, and equal sets are equal whatever order they were built
//!    in.
//! 2. **`conj` keeps the kind.** set → set, map → map (an entry is a
//!    `[key value]` pair, a map, or nil), vector/list → the same
//!    sequence with one more element. The old pair-vector degradation
//!    is gone.
//! 3. **`into` keeps the target's kind,** and the target decides what
//!    the source means: a map target takes entries (a map source
//!    merges its own, a sequence source holds `[key value]` pairs), a
//!    set target takes elements.
//! 4. **`disj` removes a member** and an absent member is idempotent;
//!    `contains?` answers membership.
//! 5. **The default `sort` is one homogeneous domain at a time** —
//!    numbers, strings (code point), keywords (name). A collection
//!    mixing them is a typed refusal; an explicit comparator always
//!    works.
//! 6. **libs/std/src/persistent.zio means the same thing** as the core
//!    set: loading it does not change the set semantics.
//!
//! Everything runs on the ADR-021 authority face (bytecode::run_source).

use zio_core::bootstrap::{ModuleRoots, language_context};
use zio_core::bytecode;
use zio_core::error::EvalError;
use zio_core::value::Value;

/// The persistent library, loaded verbatim: the convergence clause is
/// about this file, not about a paraphrase of it.
const PERSISTENT_LIB: &str = include_str!("../../../libs/std/src/persistent.zio");

fn try_run(source: &str) -> Result<Value, EvalError> {
    let ctx = language_context(ModuleRoots::empty()).expect("bootstrap");
    bytecode::run_source(&ctx, "sets.zio", source)
}

fn run(source: &str) -> Value {
    try_run(source).unwrap_or_else(|e| panic!("run failed: {e}\n{source}"))
}

/// The fixed results, compared through the value printer like every
/// other contract: a program must produce exactly this value.
fn assert_values(cases: &[(&str, &str)]) {
    for (src, expected) in cases {
        let value = run(src);
        assert_eq!(value.to_string(), *expected, "{src} produced {value}");
    }
}

/// Misuse must be refused with a typed error, not a silent fallback.
fn expect_rejection(src: &str, needle: &str) {
    let err = match try_run(src) {
        Ok(value) => panic!("{src} must be rejected, got {value}"),
        Err(err) => err,
    };
    let text = err.to_string();
    assert!(text.contains(needle), "{src} must name {needle:?}: {text}");
}

// ── 1. the set is a value type ─────────────────────────────────────

#[test]
fn the_literal_reads_as_a_set_and_prints_back_as_one() {
    assert_values(&[
        // The reading form is the printing form.
        ("(str #(1 2 3))", "\"#(1 2 3)\""),
        ("(str #(:a :b))", "\"#(:a :b)\""),
        ("(str #())", "\"#()\""),
        // Reading the printed form back gives the same set — the
        // round trip the clause names.
        ("(= #(1 2 3) (eval (read-string \"#(1 2 3)\")))", "true"),
        ("(= #(:a :b) (eval (read-string \"#(:a :b)\")))", "true"),
        ("(= #(1 2 3) (eval (read-string (str #(1 2 3)))))", "true"),
        // Members keep the order they were read in.
        ("(str #(3 1 2))", "\"#(3 1 2)\""),
    ]);
}

#[test]
fn the_set_has_its_own_type_and_predicate() {
    assert_values(&[
        ("(set? #(1 2))", "true"),
        ("(set? {:a 1})", "false"),
        ("(set? [1 2])", "false"),
        ("(type #(1 2))", ":set"),
        // A duplicate member is one member.
        ("(count #(1 1 2))", "2"),
        ("(count #())", "0"),
    ]);
}

#[test]
fn equal_sets_are_equal_in_any_order() {
    assert_values(&[
        ("(= #(1 2 3) #(3 2 1))", "true"),
        ("(= #(1 2) #(1 2 3))", "false"),
        ("(= #() #())", "true"),
        // Equal sets make interchangeable hash-map keys.
        ("(get (hash-map #(1 2) :found) #(2 1))", ":found"),
        // A set is not a map any more — the map-backed set is gone.
        ("(= #(:a) {:a true})", "false"),
    ]);
}

// ── 2. conj keeps the kind ─────────────────────────────────────────

#[test]
fn conj_keeps_the_kind_of_every_collection() {
    assert_values(&[
        // set → set: the element joins the members.
        ("(str (conj #(1 2) 3))", "\"#(1 2 3)\""),
        // Adding a member that is there changes nothing.
        ("(str (conj #(1 2) 2))", "\"#(1 2)\""),
        // map → map: an entry is a [key value] pair, a map, or nil.
        // (A map prints in no defined order, so the entries are read
        // back rather than compared as text.)
        ("(get (conj {:a 1} [:b 2]) :b)", "2"),
        ("(count (conj {:a 1} [:b 2]))", "2"),
        ("(get (conj {:a 1} {:b 2}) :b)", "2"),
        ("(count (conj {:a 1} {:b 2}))", "2"),
        ("(count (conj {:a 1} nil))", "1"),
        ("(get (conj {:a 1} nil) :a)", "1"),
        // vector/list → the same sequence with one more element.
        ("(str (conj [1 2] 3))", "\"[1 2 3]\""),
        ("(str (conj '(1 2) 3))", "\"(1 2 3)\""),
    ]);
}

#[test]
fn conj_matrix_keeps_each_collection_kind_and_adds_one_item() {
    assert_values(&[
        // Vector and list targets append the source collection as ONE item.
        ("(vector? (conj [] [1 2]))", "true"),
        ("(list? (first (conj [] '(1 2))))", "true"),
        ("(set? (first (conj [] #(1 2))))", "true"),
        ("(map? (first (conj [] {:a 1})))", "true"),
        ("(nil? (first (conj [] nil)))", "true"),
        ("(vector? (first (conj nil [1 2])))", "true"),
        ("(set? (first (conj nil #(1 2))))", "true"),
        ("(map? (first (conj nil {:a 1})))", "true"),
        ("(nil? (first (conj nil nil)))", "true"),
        // A set target also treats each source collection as one member.
        ("(contains? (conj #() [1 2]) [1 2])", "true"),
        ("(contains? (conj #() '(1 2)) '(1 2))", "true"),
        ("(contains? (conj #() #(1 2)) #(1 2))", "true"),
        ("(contains? (conj #() {:a 1}) {:a 1})", "true"),
        ("(contains? (conj #() nil) nil)", "true"),
        // A map target consumes entry sources, including a two-item list.
        ("(get (conj {} '(:a 1)) :a)", "1"),
        ("(get (conj {} {:a 1}) :a)", "1"),
        ("(count (conj {} nil))", "0"),
    ]);
    expect_rejection("(conj {} #([:a 1]))", "type error");
}

#[test]
fn conj_no_longer_degrades_a_map_or_a_set_into_a_pair_vector() {
    // The defect VERIFY-LIB-1 names: `(conj {:a 1} [:b 2])` used to be
    // `[[:a 1] [:b 2]]` and `(conj #{1 2} 3)` used to be
    // `[[1 true] [2 true] 3]]`.
    assert_values(&[
        ("(vector? (conj {:a 1} [:b 2]))", "false"),
        ("(map? (conj {:a 1} [:b 2]))", "true"),
        ("(vector? (conj #(1 2) 3))", "false"),
        ("(set? (conj #(1 2) 3))", "true"),
    ]);
    // An entry that is neither a pair, a map nor nil is a typed
    // refusal — not a pair vector.
    expect_rejection("(conj {:a 1} 5)", "type error");
    expect_rejection("(conj 5 1)", "type error");
}

// ── 3. into keeps the target's kind ────────────────────────────────

#[test]
fn into_keeps_the_target_kind_and_the_target_decides() {
    assert_values(&[
        // vector / list targets take elements.
        ("(str (into [] [1 2]))", "\"[1 2]\""),
        ("(str (into [] '(1 2)))", "\"[1 2]\""),
        ("(str (into (list) [1 2]))", "\"(1 2)\""),
        ("(str (into [0] '(1 2)))", "\"[0 1 2]\""),
        // a set target takes elements as members.
        ("(str (into #() [1 2]))", "\"#(1 2)\""),
        ("(str (into #() #(1 2)))", "\"#(1 2)\""),
        ("(str (into #() '(1 2)))", "\"#(1 2)\""),
        ("(str (into #(1) [2 1]))", "\"#(1 2)\""),
        // a map target takes entries: a map source merges its own,
        // a sequence source holds [key value] pairs.
        ("(get (into {} [[:a 1]]) :a)", "1"),
        ("(count (into {} [[:a 1]]))", "1"),
        ("(count (into {} [[:a 1] [:b 2]]))", "2"),
        ("(get (into {} {:a 1}) :a)", "1"),
        ("(count (into {} nil))", "0"),
        ("(get (into {:a 1} [[:b 2]]) :b)", "2"),
        ("(count (into {:a 1} [[:b 2]]))", "2"),
    ]);
}

#[test]
fn into_full_target_source_kind_matrix() {
    assert_values(&[
        // Vector target: vector/list/set/nil sources accumulate elements.
        ("(vector? (into [] [1]))", "true"),
        ("(str (into [] '(1)))", "\"[1]\""),
        ("(count (into [] #(1 2)))", "2"),
        ("(str (into [] nil))", "\"[]\""),
        // List (nil) target: the same sources accumulate into a list.
        ("(list? (into nil [1]))", "true"),
        ("(str (into nil '(1)))", "\"(1)\""),
        ("(count (into nil #(1 2)))", "2"),
        ("(str (into nil nil))", "\"nil\""),
        // Set target: vector/list/set/nil sources contribute members.
        ("(set? (into #() [1]))", "true"),
        ("(contains? (into #() '(1)) 1)", "true"),
        ("(contains? (into #() #(1 2)) 2)", "true"),
        ("(str (into #() nil))", "\"#()\""),
        // Map target: vector/list/set sources contribute pairs; a map
        // source merges entries, and nil is an empty source.
        ("(get (into {} [[:a 1]]) :a)", "1"),
        ("(get (into {} '((:a 1))) :a)", "1"),
        ("(get (into {} #([:a 1])) :a)", "1"),
        ("(get (into {} {:a 1}) :a)", "1"),
        ("(map? (into {} nil))", "true"),
    ]);
    // A map source is readable only by a map target. Other targets take
    // sequential/set elements; map entries are not silently flattened.
    expect_rejection("(into [] {:a 1})", "into: from must be");
    expect_rejection("(into nil {:a 1})", "into: from must be");
    expect_rejection("(into #() {:a 1})", "into: from must be");
    // A map target validates entries from each sequential source kind.
    expect_rejection("(into {} [1])", "type error");
    expect_rejection("(into {} '(1))", "type error");
    expect_rejection("(into {} #(1))", "type error");
}

#[test]
fn into_refuses_a_source_the_target_cannot_read() {
    // A map holds entries, not elements: only a map target reads one.
    expect_rejection("(into [] {:a 1})", "into: from must be");
    // A map target needs pairs.
    expect_rejection("(into {} [1 2])", "type error");
    // A non-collection target is a typed refusal.
    expect_rejection("(into 5 [1])", "type error");
}

// ── 4. disj, set? and contains? ────────────────────────────────────

#[test]
fn disj_removes_a_member_and_is_idempotent() {
    assert_values(&[
        ("(str (disj #(1 2 3) 2))", "\"#(1 3)\""),
        // The absent member is idempotent: the set comes back as it
        // was.
        ("(str (disj #(1 2 3) 9))", "\"#(1 2 3)\""),
        ("(= (disj #(1 2 3) 9) #(1 2 3))", "true"),
        ("(str (disj #() 1))", "\"#()\""),
        // Removing several members at once.
        ("(str (disj #(1 2 3) 1 3))", "\"#(2)\""),
    ]);
    // `disj` is a set operation: a scalar is a typed refusal.
    expect_rejection("(disj 5 1)", "type error");
}

#[test]
fn contains_answers_membership_for_a_set() {
    assert_values(&[
        ("(contains? #(:a :b) :a)", "true"),
        ("(contains? #(:a :b) :z)", "false"),
        ("(contains? #() :a)", "false"),
        // The map and vector readings are unchanged.
        ("(contains? {:a 1} :a)", "true"),
        ("(contains? {:a nil} :a)", "true"),
        ("(contains? [10 20] 1)", "true"),
        ("(contains? [10 20] 2)", "false"),
    ]);
    // A set holds no associated values — `get` is not a set operation.
    expect_rejection("(get #(:a) :a)", "contains?");
}

// ── 5. the default sort is one domain at a time ────────────────────

#[test]
fn the_default_sort_orders_numbers_strings_and_keywords() {
    assert_values(&[
        // numbers (the reading order).
        ("(str (sort [3 1 2]))", "\"[1 2 3]\""),
        ("(str (sort [2 1.5 3]))", "\"[1.5 2 3]\""),
        // strings, by code point.
        ("(str (sort [\"b\" \"a\"]))", "\"[\\\"a\\\" \\\"b\\\"]\""),
        ("(str (sort [\"B\" \"a\"]))", "\"[\\\"B\\\" \\\"a\\\"]\""),
        // keywords, by name.
        ("(str (sort [:b :a]))", "\"[:a :b]\""),
        // a set sorts like the vector of its members.
        ("(str (sort #(3 1 2)))", "\"[1 2 3]\""),
    ]);
}

#[test]
fn a_mixed_collection_has_no_default_order() {
    // Numbers, strings and keywords are three domains; a collection
    // mixing them is a typed refusal.
    expect_rejection("(sort [1 \"a\"])", "type error");
    expect_rejection("(sort [:a \"a\"])", "type error");
    expect_rejection("(sort [1 :a])", "type error");
    // A value no default order covers is a refusal too.
    expect_rejection("(sort [#\\a])", "type error");
    // The explicit comparator is always available.
    assert_values(&[
        ("(str (sort #'< [3 1 2]))", "\"[1 2 3]\""),
        ("(str (sort #'> [3 1 2]))", "\"[3 2 1]\""),
        (
            "(str (sort (fn (a b) (< (mod a 3) (mod b 3))) [3 6 1 4]))",
            "\"[3 6 1 4]\"",
        ),
    ]);
}

// ── 6. the persistent library means the same thing ─────────────────

#[test]
fn the_persistent_library_agrees_with_the_core_set() {
    let ctx = language_context(ModuleRoots::empty()).expect("bootstrap");
    bytecode::run_source(&ctx, "persistent.zio", PERSISTENT_LIB)
        .unwrap_or_else(|e| panic!("loading libs/std/src/persistent.zio failed: {e}"));
    let value = bytecode::run_source(
        &ctx,
        "persistent-probe.zio",
        r#"
        [(str (conj (set 1 2) 3))
         (str (conj (set 1 2) 2))
         (contains? (set 1 2) 1)
         (contains? (set 1 2) 9)
         (str (disj (set 1 2 3) 2))
         (contains? (disj (set 1 2 3) 2) 2)
         (count (set 1 2 3))]
        "#,
    )
    .unwrap_or_else(|e| panic!("the persistent probe failed: {e}"));
    // The library's own implementations and the core's agree: a set
    // gains a member, keeps it when it is already there, loses it on
    // `disj`, and an absent member changes nothing.
    assert_eq!(
        value.to_string(),
        "[\"#(1 2 3)\" \"#(1 2)\" true false \"#(1 3)\" false 3]",
        "libs/std/src/persistent.zio must mean the same thing as the core set"
    );
}

// ── the image face carries the set ─────────────────────────────────

#[test]
fn a_set_survives_the_image_round_trip() {
    // The image encodes a set as its own sequence kind, with the
    // members in the order the set holds them.
    let ctx = language_context(ModuleRoots::empty()).expect("bootstrap");
    let value = bytecode::run_source(&ctx, "image.zio", "(set 1 2 3)").expect("run");
    let Value::Set(set) = &value else {
        panic!("(set 1 2 3) must be a set, got {value}");
    };
    assert_eq!(set.len(), 3);
    assert_eq!(value.to_string(), "#(1 2 3)");
}

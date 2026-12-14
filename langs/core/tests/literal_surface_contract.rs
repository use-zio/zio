//! ADR-097 literal-surface contract (docs/plan/current.md:61, 66).
//!
//! Two layers, one target contract: every assertion states the
//! post-switch (target) behavior, so this file is the switch batch's
//! gate — it fails on the pre-switch tree and turns green when the
//! switch lands.
//!
//! * reading: `[a b]` is the only Vector reading, `{k v}` the only Map
//!   reading, `#(a b)` the only Set reading, `#{Class :k v}` the named
//!   object-construction reading. The retired `#(…)` vector spelling
//!   and `#{…}` set spelling are gone — no alias, no second parser;
//! * a Set prints in its reading form `#(…)` (ADR-097 决定 11);
//! * object construction is `make-instance` at evaluation time, but the
//!   reader resolves nothing: no class lookup, no module load, no
//!   construction. `quote` therefore yields the construction syntax and
//!   constructs nothing;
//! * initargs evaluate left to right, each exactly once;
//! * static shape checks (typed reader errors): odd item count after the
//!   class name, non-keyword key, duplicate key, missing class name;
//! * both readers (the Rust reader and the self-hosted meta reader)
//!   read the same shape and refuse the same malformed forms.

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::interpreter;
use zio_core::reader::{read_program, read_program_with_source};
use zio_core::sexp::Sexp;
use zio_core::span::SourceId;
use zio_core::syntax::SyntaxNode;
use zio_core::value::Value;
use zio_core::{CapabilitySet, Session, SessionDefaults};

const SOURCE: &str = "literal-surface-contract.zio";

/// Evaluate one source on the production VM face.
fn eval(source: &str) -> Result<Value, String> {
    let session = Session::new(CapabilitySet::empty(), SessionDefaults::default());
    let result = session.eval(SOURCE, source);
    match result.error {
        Some(error) => Err(format!("{error}")),
        None => Ok(result.value.expect("eval must produce a value")),
    }
}

/// The source evaluates to the expected display form.
fn value(source: &str, expected: &str) {
    let actual = eval(source).unwrap_or_else(|error| panic!("{source} failed: {error}"));
    assert_eq!(actual.to_string(), expected, "{source}");
}

fn meta_context() -> zio_core::context::EvalContext {
    bootstrap::language_context(ModuleRoots::empty()).expect("language context")
}

/// The self-hosted reader's nodes, converted to the shared sexp shape.
fn meta_nodes(ctx: &zio_core::context::EvalContext, source: &str) -> Vec<Value> {
    let read = interpreter::read_source(ctx, SOURCE, source)
        .unwrap_or_else(|error| panic!("{source}: self-hosted read failed: {error}"));
    let Value::Vector(nodes) = read else {
        panic!("{source}: syntax vector expected");
    };
    nodes
        .iter()
        .map(|node| {
            Value::from(
                SyntaxNode::from_value(node)
                    .unwrap_or_else(|| panic!("{source}: syntax node expected"))
                    .to_sexp()
                    .unwrap_or_else(|error| panic!("{source}: sexp expected: {error}")),
            )
        })
        .collect()
}

// ── 读法唯一化 ──────────────────────────────────────────────────────

#[test]
fn vector_map_and_set_have_one_reading_each() {
    value("[1 2]", "[1 2]");
    value("(vector? [1 2])", "true");
    value("{:k 1}", "{:k 1}");
    value("(map? {:k 1})", "true");
    value("#(1 2)", "#(1 2)");
    value("(set? #(1 2))", "true");
    // The retired `#(…)` vector spelling: the same text is a Set now.
    value("(vector? #(1 2))", "false");
}

#[test]
fn the_retired_vector_spelling_is_not_read_as_a_vector() {
    let forms = read_program("#(1 2)").expect("the Set reading must be accepted");
    assert!(
        !matches!(forms.first(), Some(Sexp::Vector(..))),
        "#(...) must not read as a vector any more: {:?}",
        forms.first()
    );
}

#[test]
fn a_set_prints_in_its_reading_form() {
    value("#(1 2 3)", "#(1 2 3)");
    value("#()", "#()");
    // Members print in the order they were read.
    value("(do (def s #(3 1 2)) s)", "#(3 1 2)");
    // Set equality ignores member order.
    value("(= #(1 2) #(2 1))", "true");
}

// ── 具名对象构造 ────────────────────────────────────────────────────

#[test]
fn object_construction_is_make_instance_with_the_same_slots() {
    value(
        "(do (defclass Point () ((x :initarg :x) (y :initarg :y))) \
           (def p #{Point :x 1 :y 2}) \
           (list (slot-value p :x) (slot-value p :y)))",
        "(1 2)",
    );
    // `#{Point}` (class name, zero initargs) is legal.
    value(
        "(do (defclass Point () ()) (def p #{Point}) :constructed)",
        ":constructed",
    );
}

#[test]
fn the_reader_does_not_resolve_the_class() {
    // ADR-097 B10: the reader only produces the construction syntax.
    let source = "#{NoSuchClass :x 1}";
    assert!(
        read_program(source).is_ok(),
        "reading a construction syntax must not resolve the class"
    );
    assert!(
        eval(source).is_err(),
        "evaluation resolves the class, so the missing class must fail"
    );
}

#[test]
fn quote_yields_the_construction_syntax_without_constructing() {
    // Quoting a construction of an undefined class must succeed: neither
    // the class nor the initarg expressions are touched.
    assert!(
        eval("(do (def q (quote #{NoSuchClass :x 1})) :quoted)").is_ok(),
        "quote must not resolve the class or construct"
    );
    assert!(
        eval("#{NoSuchClass :x 1}").is_err(),
        "the unquoted form constructs, so the missing class must fail"
    );
}

#[test]
fn object_construction_evaluates_initargs_left_to_right_once() {
    value(
        "(do (def log []) \
           (defun note (x) (do (set! log (conj log x)) x)) \
           (defclass Point () ((x :initarg :x) (y :initarg :y))) \
           (def p #{Point :x (note 1) :y (note 2)}) \
           (list (slot-value p :x) (slot-value p :y) log))",
        "(1 2 [1 2])",
    );
}

// ── 静态形状检查：类型化 reader 拒绝 ────────────────────────────────

#[test]
fn malformed_object_constructions_are_reader_errors_on_both_readers() {
    let ctx = meta_context();
    for source in [
        "#{Point :x}",        // odd item count after the class name
        "#{Point \"x\" 1}",   // non-keyword key
        "#{Point :x 1 :x 2}", // duplicate key
        "#{}",                // missing class name
        "#{1 2}",             // missing class name (the old set spelling)
    ] {
        let error = read_program_with_source(source, SourceId(1))
            .expect_err(&format!("{source} must be refused by the Rust reader"));
        assert!(
            !error.to_string().is_empty(),
            "{source}: a reader refusal must carry a message"
        );
        assert!(
            interpreter::read_source(&ctx, SOURCE, source).is_err(),
            "{source} must be refused by the self-hosted reader"
        );
    }
}

// ── 双 reader 同形 ──────────────────────────────────────────────────

#[test]
fn both_readers_read_the_target_literals_to_the_same_shape() {
    let ctx = meta_context();
    for source in [
        "[1 2]",
        "{:k 1}",
        "#(1 2)",
        "#{Point :x 1}",
        "#{Point}",
        "#{app/geometry/Point :x 1 :y 2}",
    ] {
        let native = read_program(source)
            .unwrap_or_else(|error| panic!("{source}: Rust read failed: {error}"));
        let meta = meta_nodes(&ctx, source);
        assert_eq!(
            meta,
            native.into_iter().map(Value::from).collect::<Vec<_>>(),
            "{source}: the two readers disagree on the shape"
        );
    }
}

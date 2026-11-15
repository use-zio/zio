//! ADR-037 lexical literal contract: hex/binary integer prefixes (`0x`/
//! `0X`, `0b`/`0B`), `_` digit grouping inside integer literals, and
//! nested block comments (`#| … |#`, whitespace status) are reader-level
//! syntax with the same typed-refusal discipline as ADR-034's dispatch
//! set. `#|` joins the known dispatch set; out-of-i64 hex/binary keeps
//! the ADR-028 exact-bigint rule; the float grammar and symbol spelling
//! (`foo_bar`) are untouched. The same probes run through the native
//! reader, the VM path, and the self-hosted reader (`zio-meta-read`) so
//! all faces agree.
use std::path::PathBuf;
use std::sync::Arc;

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::bytecode;
use zio_core::error::{EvalError, ReaderError};
use zio_core::im::vector;
use zio_core::interpreter;
use zio_core::reader::reader::read_program;
use zio_core::reader::{read, read_program_with_source, read_with_source};
use zio_core::sexp::Sexp;
use zio_core::span::SourceId;
use zio_core::value::Value;

const SOURCE: &str = "lexer-literal-contract.zio";

fn read_error(source: &str) -> ReaderError {
    read_with_source(source, SourceId(1)).expect_err("{source} must be refused by the reader")
}

fn vm_context() -> zio_core::context::EvalContext {
    let io = Arc::new(zio_core::io::BufferIoHost::new());
    let roots = ModuleRoots::new_with_io(vec![PathBuf::from("/contracts")], io.as_ref())
        .expect("virtual module root");
    bootstrap::language_context_with_io(roots, io.clone()).expect("language context")
}

fn meta_context() -> zio_core::context::EvalContext {
    bootstrap::language_context(ModuleRoots::empty()).expect("bootstrap")
}

// ── hex/binary and grouped literals read as exact integers ───────────

#[test]
fn hex_binary_and_grouped_literals_read_as_integers() {
    for (source, expected) in [
        ("0xff", 255i64),
        ("0X10", 16),
        ("0b1010", 10),
        ("0B1010", 10),
        ("-0xff", -255),
        ("0xff_ff", 65535),
        ("1_000_000", 1_000_000),
        ("-1_000", -1_000),
        // -0x8000000000000000 is exactly i64::MIN: the sign goes in front.
        ("-0x8000000000000000", i64::MIN),
    ] {
        assert_eq!(
            read(source).unwrap(),
            Sexp::Integer(expected, None),
            "{source}"
        );
    }
}

#[test]
fn hex_beyond_i64_is_an_exact_bigint() {
    // 17 hex f's = 2^68 - 1, past i64::MAX: the ADR-028 rule applies —
    // an exact bigint, never an approximate float.
    let hex = read("0xfffffffffffffffff").unwrap();
    let decimal = read("295147905179352825855").unwrap();
    assert!(matches!(hex, Sexp::BigInt(_, _)), "got {hex:?}");
    assert_eq!(hex, decimal);
    let negative = read("-0xfffffffffffffffff").unwrap();
    assert_eq!(negative, read("-295147905179352825855").unwrap());
}

#[test]
fn literals_equal_their_decimal_equivalents_on_the_vm_path() {
    let ctx = vm_context();
    for (hex, decimal) in [
        ("0xff", "255"),
        ("0X10", "16"),
        ("0b1010", "10"),
        ("-0xff", "-255"),
        ("0xff_ff", "65535"),
        ("1_000_000", "1000000"),
        ("0xfffffffffffffffff", "295147905179352825855"),
        ("-0xfffffffffffffffff", "-295147905179352825855"),
    ] {
        let source = format!("(= {hex} {decimal})");
        let value = bytecode::run_source(&ctx, SOURCE, &source)
            .unwrap_or_else(|error| panic!("{source}: {error:?}"));
        assert_eq!(value, Value::Boolean(true), "{source}");
    }
}

#[test]
fn literals_equal_their_decimal_equivalents_through_the_meta_evaluator() {
    let ctx = meta_context();
    for (hex, decimal) in [
        ("0xff", "255"),
        ("0b1010", "10"),
        ("-0xff", "-255"),
        ("1_000_000", "1000000"),
        ("0xfffffffffffffffff", "295147905179352825855"),
    ] {
        let source = format!("(= {hex} {decimal})");
        let value = bootstrap::eval_source(&ctx, SOURCE, &source)
            .unwrap_or_else(|error| panic!("{source}: {error:?}"));
        assert_eq!(value, Value::Boolean(true), "{source}");
    }
}

// ── malformed grouping and empty radix prefixes are typed refusals ───

#[test]
fn malformed_integer_literals_are_typed_reader_errors() {
    for source in [
        "1__0", "_1", "1_", "0x", "0X", "0b", "0B", "0x_ff", "0xff_", "0xff__ff", "-0x", "0x1.5",
        "0b2", "0xg",
    ] {
        let error = read_error(source);
        assert!(
            matches!(error.root_cause(), ReaderError::MalformedNumber(ref t) if t == source),
            "{source}: unexpected category: {error:?}"
        );
        assert!(
            error
                .to_string()
                .contains(&format!("malformed number literal: {source}")),
            "{source}: unexpected message: {error}"
        );
        let span = error
            .span()
            .unwrap_or_else(|| panic!("{source}: reader error must carry a span"));
        assert_eq!(
            (span.start.0, span.end.0),
            (0, source.len()),
            "{source}: span must cover the rejected token"
        );
        assert_eq!((span.line, span.col), (1, 1), "{source}");
    }
}

#[test]
fn malformed_literals_carry_the_token_span_inside_a_form() {
    let error = read_error("(+ 1__0 2)");
    assert!(
        matches!(error.root_cause(), ReaderError::MalformedNumber(ref t) if t == "1__0"),
        "unexpected category: {error:?}"
    );
    let span = error
        .span()
        .unwrap_or_else(|| panic!("reader error must carry a span"));
    assert_eq!((span.start.0, span.end.0), (3, 7));
    assert_eq!((span.line, span.col), (1, 4));
}

// ── block comments: whitespace status, nesting, typed unterminated ───

#[test]
fn block_comments_are_whitespace_and_support_nesting() {
    assert_eq!(read("#| comment |# 42").unwrap(), Sexp::Integer(42, None));
    assert_eq!(
        read("#| #| nested |# still |# 7").unwrap(),
        Sexp::Integer(7, None)
    );
    assert_eq!(read("#||# 1").unwrap(), Sexp::Integer(1, None));
    assert_eq!(
        read("#| line one\nline two |# 5").unwrap(),
        Sexp::Integer(5, None)
    );
    assert_eq!(
        read("(+ 1 #| two |# 2)").unwrap(),
        Sexp::List(
            vector![
                Sexp::Symbol("+".into(), None),
                Sexp::Integer(1, None),
                Sexp::Integer(2, None)
            ],
            None
        )
    );
    // Several programs per source: every comment is consumed.
    assert_eq!(
        read_program("#| a |# 1 #| b |# 2").unwrap(),
        vec![Sexp::Integer(1, None), Sexp::Integer(2, None)]
    );
    // A line-comment marker inside a block comment is comment text.
    assert_eq!(
        read("#| ; not a line comment |# 3").unwrap(),
        Sexp::Integer(3, None)
    );
    // The consumed comment leaves the following form's span untouched.
    let located = read_with_source("#| spaced |#  x", SourceId(3)).unwrap();
    let span = located.span().expect("located form should carry a span");
    assert_eq!((span.start.0, span.end.0), (14, 15));
}

#[test]
fn unterminated_block_comments_are_typed_reader_errors() {
    for source in ["#| never closed", "(#| x", "#| #| nested |#"] {
        let error = read_error(source);
        assert!(
            matches!(error.root_cause(), ReaderError::UnterminatedBlockComment),
            "{source}: unexpected category: {error:?}"
        );
        assert!(
            error.to_string().contains("unterminated block comment"),
            "{source}: unexpected message: {error}"
        );
        let span = error
            .span()
            .unwrap_or_else(|| panic!("{source}: reader error must carry a span"));
        assert_eq!(
            span.start.0,
            source.find("#|").unwrap(),
            "{source}: span must start at the opening #|"
        );
        assert_eq!(span.end.0, source.len(), "{source}: span must run to EOF");
    }
    // The opening marker's line/column is reported.
    let error = read_error("\n  (#| x");
    let span = error.span().expect("span");
    assert_eq!((span.line, span.col), (2, 4));
}

// ── symbols and the float grammar are untouched ──────────────────────

#[test]
fn underscores_in_symbols_stay_symbols() {
    for source in ["foo_bar", "a_1", "_", "__", "_abc", "x0ff", "00x1", "0z"] {
        assert_eq!(
            read(source).unwrap(),
            Sexp::Symbol(source.into(), None),
            "{source}"
        );
    }
    let value = bytecode::run_source(&vm_context(), SOURCE, "(list 'foo_bar 'a_1)")
        .expect("symbols containing _ must evaluate");
    assert_eq!(value.to_string(), "(foo_bar a_1)");
}

#[test]
fn float_grammar_is_unchanged() {
    assert_eq!(read("3.5").unwrap(), Sexp::Float(3.5, None));
    assert_eq!(read("1e3").unwrap(), Sexp::Float(1000.0, None));
    // ADR-037 does not extend `_` to floats: the token keeps its
    // pre-ADR reading (a symbol) rather than growing a new float form.
    assert_eq!(
        read("1_000.5").unwrap(),
        Sexp::Symbol("1_000.5".into(), None)
    );
}

// ── dual-face agreement with the self-hosted reader ──────────────────

fn meta_nodes(ctx: &zio_core::context::EvalContext, source: &str) -> Vec<Value> {
    let value = interpreter::read_source(ctx, SOURCE, source)
        .unwrap_or_else(|e| panic!("{source}: self-hosted read failed: {e}"));
    let Value::Vector(nodes) = value else {
        panic!("{source}: syntax vector expected")
    };
    nodes
        .iter()
        .map(|node| {
            Value::from(
                zio_core::syntax::SyntaxNode::from_value(node)
                    .unwrap_or_else(|| panic!("{source}: syntax node expected"))
                    .to_sexp()
                    .unwrap_or_else(|e| panic!("{source}: sexp expected: {e}")),
            )
        })
        .collect()
}

#[test]
fn meta_reader_agrees_with_native_reader_on_new_literals() {
    let ctx = meta_context();
    for source in [
        "0xff",
        "0X10",
        "0b1010",
        "-0xff",
        "0xff_ff",
        "1_000_000",
        "0xfffffffffffffffff",
        "(+ 1 #| two |# 2)",
        "#| #| nested |# still |# 7",
        "foo_bar",
        "a_1",
        "[0xff -0xff 1_000]",
    ] {
        let actual = meta_nodes(&ctx, source);
        let expected =
            read_program(source).unwrap_or_else(|e| panic!("{source}: native read failed: {e}"));
        assert_eq!(
            actual,
            expected.into_iter().map(Value::from).collect::<Vec<_>>(),
            "{source}"
        );
    }
}

#[test]
fn meta_reader_refuses_new_malformations_like_the_native_reader() {
    for source in [
        "1__0",
        "_1",
        "1_",
        "0x",
        "0x_ff",
        "0b2",
        "-0x",
        "#| never closed",
        "(#| x",
        "#| #| nested |#",
    ] {
        let ctx = meta_context();
        let source_id = ctx.source_map.register(SOURCE.into(), source.into());
        let native = read_program_with_source(source, source_id)
            .expect_err("{source} must be refused by the native reader");
        let expected = native
            .span()
            .unwrap_or_else(|| panic!("{source}: native error must carry a span"));
        let error = interpreter::read_source(&ctx, SOURCE, source)
            .expect_err("{source} must be refused by the self-hosted reader");
        let EvalError::Custom(_, context) = &error else {
            panic!("{source}: reader failure category changed: {error:?}");
        };
        let span = context
            .span
            .unwrap_or_else(|| panic!("{source}: self-hosted error must carry a span"));
        assert_eq!(
            (span.start, span.end, span.line, span.col),
            (expected.start, expected.end, expected.line, expected.col),
            "{source}"
        );
        assert!(
            error.to_string().contains("malformed number literal")
                || error.to_string().contains("unterminated block comment"),
            "{source}: self-hosted error should name the category: {error}"
        );
    }
}

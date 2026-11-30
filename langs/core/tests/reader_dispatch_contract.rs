//! ADR-034 dispatch contract: a `#`-initial token accepts only the known
//! dispatch sequences — `#\` (character), `#(` (vector), `#{` (set),
//! `#'` (quote sugar) — while `#"` keeps its existing typed rejection.
//! Any other `#`-initial token is a typed reader error carrying a span,
//! and a `#` past the first character of a symbol stays legal. The same
//! probes run through the self-hosted reader (`zio-meta-read`) so both
//! faces agree.
use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::error::{EvalError, ReaderError};
use zio_core::im::vector;
use zio_core::interpreter;
use zio_core::reader::{read, read_program_with_source, read_with_source};
use zio_core::sexp::Sexp;
use zio_core::span::SourceId;
use zio_core::value::Value;

fn read_error(source: &str) -> ReaderError {
    read_with_source(source, SourceId(1)).expect_err("{source} must be refused by the reader")
}

fn ctx() -> zio_core::context::EvalContext {
    bootstrap::language_context(ModuleRoots::empty()).expect("bootstrap")
}

// ── unknown dispatch is a typed reader error ─────────────────────────

#[test]
fn unknown_dispatch_is_a_typed_reader_error() {
    for source in ["#car", "#tag", "#1", "##x", "#js@scope/name"] {
        let error = read_error(source);
        assert!(
            matches!(error.root_cause(), ReaderError::UnknownDispatch(ref t) if t == source),
            "{source}: unexpected category: {error:?}"
        );
        // The four observable items: category, message, byte range, line/col.
        assert!(
            error
                .to_string()
                .contains(&format!("unknown dispatch: {source}")),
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
fn bare_hash_with_whitespace_or_eof_is_rejected() {
    for (source, line, col) in [
        ("#", 1, 1),
        ("# ", 1, 1),
        ("\n  #", 2, 3),
        ("# car", 1, 1),
        ("(list #)", 1, 7),
    ] {
        let error = read_error(source);
        assert!(
            matches!(error.root_cause(), ReaderError::UnknownDispatch(ref t) if t == "#"),
            "{source}: unexpected category: {error:?}"
        );
        assert!(
            error.to_string().contains("unknown dispatch: #"),
            "{source}: unexpected message: {error}"
        );
        let span = error
            .span()
            .unwrap_or_else(|| panic!("{source}: reader error must carry a span"));
        assert_eq!((span.line, span.col), (line, col), "{source}");
        assert_eq!(
            span.end.0 - span.start.0,
            1,
            "{source}: span must cover the #"
        );
    }
}

#[test]
fn unknown_dispatch_surfaces_through_eval_as_parse_error() {
    let ctx = ctx();
    let error = bootstrap::eval_source(&ctx, "probe", "#car").expect_err("#car must refuse");
    let message = error.to_string();
    assert!(
        message.contains("parse error"),
        "expected parse error category: {message}"
    );
    assert!(
        message.contains("unknown dispatch: #car"),
        "expected dispatch category in eval error: {message}"
    );
}

// ── known dispatch still reads ───────────────────────────────────────

#[test]
fn known_dispatch_still_reads() {
    assert_eq!(read("#\\a").unwrap(), Sexp::Char('a', None));
    assert_eq!(read("#\\space").unwrap(), Sexp::Char(' ', None));
    assert_eq!(read("#\\newline").unwrap(), Sexp::Char('\n', None));
    assert_eq!(
        read("#(1 2)").unwrap(),
        Sexp::Vector(
            vector![Sexp::Integer(1, None), Sexp::Integer(2, None)],
            None
        )
    );
    assert_eq!(
        read("#{1 2}").unwrap(),
        Sexp::List(
            vector![
                Sexp::Symbol("set".into(), None),
                Sexp::Integer(1, None),
                Sexp::Integer(2, None),
            ],
            None
        )
    );
    // ADR-044: #' reads as (function x) — the function-namespace
    // reference, not a quote.
    assert_eq!(
        read("#'x").unwrap(),
        Sexp::List(
            vector![
                Sexp::Symbol("function".into(), None),
                Sexp::Symbol("x".into(), None)
            ],
            None
        )
    );
    // `#'` spans from the `#` through the quoted form.
    let span = read_with_source("#'x", SourceId(1))
        .unwrap()
        .span()
        .expect("quote sugar carries a span");
    assert_eq!((span.start.0, span.end.0), (0, 3));
}

// ── existing behavior that must not regress ──────────────────────────

#[test]
fn string_dispatch_keeps_its_typed_rejection() {
    let error = read_error("#\"str\"");
    assert!(
        matches!(error.root_cause(), ReaderError::UnexpectedToken(ref t) if t == "\"str\""),
        "unexpected category: {error:?}"
    );
    assert!(
        error.to_string().contains("Unexpected token: \"str\""),
        "unexpected message: {error}"
    );
    let span = error
        .span()
        .unwrap_or_else(|| panic!("reader error must carry a span"));
    assert_eq!((span.start.0, span.end.0), (0, 6));
}

#[test]
fn hash_after_the_first_character_stays_a_symbol() {
    assert_eq!(read("a#b").unwrap(), Sexp::Symbol("a#b".into(), None));
    assert_eq!(read("foo#").unwrap(), Sexp::Symbol("foo#".into(), None));
    assert_eq!(read("1#2").unwrap(), Sexp::Symbol("1#2".into(), None));
    let value = bootstrap::eval_source(&ctx(), "probe", "(list 'a#b 'foo#)")
        .expect("symbols containing # must evaluate");
    assert_eq!(value.to_string(), "(a#b foo#)");
}

#[test]
fn dot_pair_reading_is_a_pair_not_three_elements() {
    // ADR-053: `(1 . 2)` is a DOTTED PAIR, not a three-element list.
    assert_eq!(
        read("(1 . 2)").unwrap(),
        Sexp::Dotted(
            vector![Sexp::Integer(1, None)],
            Box::new(Sexp::Integer(2, None)),
            None
        )
    );
}

// ── dual-face agreement with the self-hosted reader ──────────────────

fn meta_nodes(ctx: &zio_core::context::EvalContext, source: &str) -> Vec<Value> {
    let value = interpreter::read_source(ctx, "dispatch-meta.zio", source)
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
fn meta_reader_agrees_with_native_reader_on_dispatch_forms() {
    let ctx = ctx();
    for source in [
        "#\\a",
        "#\\space",
        "#(1 2)",
        "#{1 2}",
        "#'x",
        "a#b",
        "foo#",
        "[a#b #'c]",
    ] {
        let actual = meta_nodes(&ctx, source);
        let expected = zio_core::reader::reader::read_program(source)
            .unwrap_or_else(|e| panic!("{source}: native read failed: {e}"));
        assert_eq!(
            actual,
            expected.into_iter().map(Value::from).collect::<Vec<_>>(),
            "{source}"
        );
    }
}

#[test]
fn meta_reader_refuses_unknown_dispatch_like_the_native_reader() {
    for source in [
        "#car",
        "#tag",
        "#1",
        "#",
        "# ",
        "# car",
        "(list #)",
        "##x",
        "#js@scope/name",
    ] {
        let ctx = ctx();
        let source_id = ctx
            .source_map
            .register("dispatch-meta.zio".into(), source.into());
        let native = read_program_with_source(source, source_id)
            .expect_err("{source} must be refused by the native reader");
        let expected = native
            .span()
            .unwrap_or_else(|| panic!("{source}: native error must carry a span"));
        let error = interpreter::read_source(&ctx, "dispatch-meta.zio", source)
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
            error.to_string().contains("unknown dispatch"),
            "{source}: self-hosted error should name the dispatch: {error}"
        );
    }
}

#[test]
fn meta_reader_keeps_the_string_dispatch_rejection() {
    let ctx = ctx();
    let source_id = ctx
        .source_map
        .register("dispatch-meta.zio".into(), "#\"str\"".into());
    let expected = read_program_with_source("#\"str\"", source_id)
        .expect_err("native reader must refuse string dispatch")
        .span()
        .expect("native error must carry a span");
    let error = interpreter::read_source(&ctx, "dispatch-meta.zio", "#\"str\"")
        .expect_err("self-hosted reader must refuse string dispatch");
    let EvalError::Custom(_, context) = &error else {
        panic!("reader failure category changed: {error:?}");
    };
    let span = context.span.expect("self-hosted error must carry a span");
    assert_eq!(
        (span.start, span.end, span.line, span.col),
        (expected.start, expected.end, expected.line, expected.col)
    );
}

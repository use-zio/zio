//! ADR-034 dispatch contract: a `#`-initial token accepts only the known
//! dispatch sequences — `#\` (character), `#(` (set), `#{` (named object
//! construction), `#'` (quote sugar) — while `#"` keeps its existing typed
//! rejection. Per ADR-097 `[…]` is the only Vector reading, so the retired
//! `#(…)` vector spelling reads as a Set now. Any other `#`-initial token is
//! a typed reader error carrying a span, and a `#` past the first character
//! of a symbol stays legal. The same probes run through the self-hosted
//! reader (`zio-meta-read`) so both faces agree.
use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::error::{EvalError, ReaderError};
use zio_core::im::vector;
use zio_core::interpreter;
use zio_core::reader::{read, read_program, read_program_with_source, read_with_source};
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
        read("[1 2]").unwrap(),
        Sexp::Vector(
            vector![Sexp::Integer(1, None), Sexp::Integer(2, None)],
            None
        )
    );
    assert_eq!(
        read("#(1 2)").unwrap(),
        Sexp::Set(
            vector![Sexp::Integer(1, None), Sexp::Integer(2, None)],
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
        "[1 2]",
        "#(1 2)",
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

// ── ADR-090 / R-NOTA-14: raw foreign/DSL blocks ──────────────────────

fn raw_block(tag: &str, params: Option<Sexp>, body: &str) -> Sexp {
    Sexp::List(
        vector![
            Sexp::Symbol("%raw-block".into(), None),
            Sexp::Keyword(tag.into(), None),
            params.unwrap_or(Sexp::Nil),
            Sexp::String(body.into(), None),
        ],
        None,
    )
}

fn param_list(names: &[&str]) -> Sexp {
    Sexp::List(
        names
            .iter()
            .map(|name| Sexp::Symbol((*name).into(), None))
            .collect(),
        None,
    )
}

#[test]
fn foreign_blocks_read_as_raw_block_nodes() {
    // Default delimiters; the body is raw, including quotes, parens,
    // comments and unquote markers.
    assert_eq!(
        read("#!<js> return x; <!js>#").unwrap(),
        raw_block("js", None, " return x; ")
    );
    assert_eq!(
        read("#!<sql> SELECT '(' ; not a comment ,@x \"y\" <!sql>#").unwrap(),
        raw_block("sql", None, " SELECT '(' ; not a comment ,@x \"y\" ")
    );
    // Explicit parameter header.
    assert_eq!(
        read("#!<js (x y)> a + b <!js>#").unwrap(),
        raw_block("js", Some(param_list(&["x", "y"])), " a + b ")
    );
    // `#c(1 2)` is completely disjoint from `#!<c ...>` because FFI uses `#!`.
    assert_eq!(
        read("#c(1 2)").unwrap(),
        Sexp::Complex(
            Box::new(Sexp::Integer(1, None)),
            Box::new(Sexp::Integer(2, None)),
            None
        )
    );
    assert_eq!(
        read("#!<c (a b)> s <!c>#").unwrap(),
        raw_block("c", Some(param_list(&["a", "b"])), " s ")
    );
    // Custom delimiter suffix `:delim` lets the body contain `<!tag>#`.
    assert_eq!(
        read("#!<js:end> a <!js># b <!js:end>#").unwrap(),
        raw_block("js", None, " a <!js># b ")
    );
    assert_eq!(
        read("#!<js:eof (x)> a <!js:end># b <!js:eof>#").unwrap(),
        raw_block("js", Some(param_list(&["x"])), " a <!js:end># b ")
    );
    // An empty body is still a block.
    assert_eq!(read("#!<js><!js>#").unwrap(), raw_block("js", None, ""));
    // Adjacent blocks and ordinary neighbors.
    assert_eq!(
        read("[#!<js> a <!js>##!<py> b <!py># 3]").unwrap(),
        Sexp::Vector(
            vector![
                raw_block("js", None, " a "),
                raw_block("py", None, " b "),
                Sexp::Integer(3, None)
            ],
            None
        )
    );
    // Line-1 col-1 Unix shebang is skipped and does not collide with `#!<tag>`.
    assert_eq!(
        read("#!/usr/bin/env zio\n(+ 1 2)").unwrap(),
        Sexp::List(
            vector![
                Sexp::Symbol("+".into(), None),
                Sexp::Integer(1, None),
                Sexp::Integer(2, None)
            ],
            None
        )
    );
}

#[test]
fn a_quoted_raw_block_is_still_a_raw_block() {
    // The reader prefix hugs a raw block: `'` and `#'` take a raw block
    // as their target, and the block keeps its bytes.
    assert_eq!(
        read("'#!<js> a <!js>#").unwrap(),
        Sexp::List(
            vector![
                Sexp::Symbol("quote".into(), None),
                raw_block("js", None, " a ")
            ],
            None
        )
    );
    assert_eq!(
        read("#'#!<js> a <!js>#").unwrap(),
        Sexp::List(
            vector![
                Sexp::Symbol("function".into(), None),
                raw_block("js", None, " a ")
            ],
            None
        )
    );
}

#[test]
fn a_backtick_in_the_parameter_header_is_not_a_raw_block() {
    // The quasiquote prefix is a quoting character: a parameter header
    // that contains one aborts the raw-block probe and falls back to
    // the ordinary dispatch rules.
    let error = read_error("#!<js (`x)> a <!js>#");
    assert!(
        matches!(error.root_cause(), ReaderError::UnknownDispatch(_)),
        "unexpected category: {error:?}"
    );
}

#[test]
fn foreign_block_spans_are_utf8_byte_accurate() {
    // "#!<js>" is 6 bytes; the body is 10 UTF-8 bytes; "<!js>#" is 6 more.
    let source = "#!<js>héllo\n中<!js>#";
    let sexp = read_with_source(source, SourceId(1)).unwrap();
    let Sexp::List(items, Some(block)) = &sexp else {
        panic!("raw block node expected: {sexp:?}")
    };
    assert_eq!((block.start.0, block.end.0), (0, source.len()));
    assert_eq!((block.line, block.col), (1, 1));
    let Sexp::String(body, Some(body_span)) = &items[3] else {
        panic!("raw text node expected: {items:?}")
    };
    assert_eq!(body, "héllo\n中");
    assert_eq!((body_span.start.0, body_span.end.0), (6, 16));
    assert_eq!((body_span.line, body_span.col), (1, 7));
    // A body opening on the next line starts at that line's byte column.
    let sexp = read_with_source("#!<js>\n  x<!js>#", SourceId(1)).unwrap();
    let Sexp::List(items, _) = &sexp else {
        panic!("raw block node expected: {sexp:?}")
    };
    let Sexp::String(_, Some(body_span)) = &items[3] else {
        panic!("raw text node expected: {items:?}")
    };
    assert_eq!((body_span.start.0, body_span.end.0), (6, 10));
    // The body's first byte is the newline itself, so the body span
    // opens on line 1; both faces agree on that convention.
    assert_eq!((body_span.line, body_span.col), (1, 7));
    // Parameter atoms carry their own absolute spans; the header list
    // spans its parens.
    let sexp = read_with_source("#!<js (x y)> a <!js>#", SourceId(1)).unwrap();
    let Sexp::List(items, Some(block)) = &sexp else {
        panic!("raw block node expected: {sexp:?}")
    };
    assert_eq!((block.start.0, block.end.0), (0, 21));
    let Sexp::List(params, Some(params_span)) = &items[2] else {
        panic!("parameter header expected: {items:?}")
    };
    assert_eq!((params_span.start.0, params_span.end.0), (6, 11));
    let Sexp::Symbol(x, Some(x_span)) = &params[0] else {
        panic!("parameter atom expected: {params:?}")
    };
    assert_eq!(x, "x");
    assert_eq!((x_span.start.0, x_span.end.0), (7, 8));
    let Sexp::Symbol(y, Some(y_span)) = &params[1] else {
        panic!("parameter atom expected: {params:?}")
    };
    assert_eq!(y, "y");
    assert_eq!((y_span.start.0, y_span.end.0), (9, 10));
}

#[test]
fn foreign_block_rejections_are_typed() {
    // Unclosed blocks refuse with the typed category, spanning from
    // the opener to EOF.
    for (source, end) in [
        ("#!<js> return x;", 16),
        ("#!<py (x)>", 10),
        ("#!<js:end> x <!js>#", 19),
    ] {
        let error = read_error(source);
        assert!(
            matches!(error.root_cause(), ReaderError::UnterminatedRawBlock),
            "{source}: unexpected category: {error:?}"
        );
        assert!(
            error.to_string().contains("unterminated raw foreign block"),
            "{source}: unexpected message: {error}"
        );
        let span = error
            .span()
            .unwrap_or_else(|| panic!("{source}: reader error must carry a span"));
        assert_eq!((span.start.0, span.end.0), (0, end), "{source}");
    }
    // Legacy `#js<...>#` without `!` is rejected as unknown dispatch.
    for source in ["#js< x >#", "#!<js> < x >#", "#!<js (\"a b\")> x <!js>#"] {
        let error = read_error(source);
        assert!(
            matches!(
                error.root_cause(),
                ReaderError::UnknownDispatch(_) | ReaderError::UnterminatedRawBlock
            ),
            "{source}: unexpected category: {error:?}"
        );
    }
    // A bare `#!js` with neither `<...>` nor `"..."` keeps unknown-dispatch refusal.
    assert!(matches!(
        read_error("#!js").root_cause(),
        ReaderError::UnknownDispatch(_)
    ));
    // The unclosed complex dispatch is unchanged by the probe.
    assert!(matches!(
        read_error("#c(1 2").root_cause(),
        ReaderError::UnexpectedEOF
    ));
    // Empty keyword names (`:`, `::`, `::/`, `::alias/`) are rejected.
    for bad_kw in [":", "::", "::/", "::alias/"] {
        assert!(
            read(bad_kw).is_err(),
            "{bad_kw}: empty keyword must be refused"
        );
    }
}

#[test]
fn meta_reader_agrees_with_native_reader_on_foreign_blocks() {
    let ctx = ctx();
    for source in [
        "#!<js> return x; <!js>#",
        "#!<js (x y)> a + b <!js>#",
        "#c(1 2)",
        "#!<c (a b)> s <!c>#",
        "#!<js:end> a <!js># b <!js:end>#",
        "#!<js><!js>#",
        "[#!<js> a <!js>##!<py> b <!py># 3]",
        "#!<sql> SELECT '(' ; x <!sql>#",
        "#!/usr/bin/env zio\n(+ 1 2)",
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

fn node_span(node: &Value) -> (usize, usize, usize, usize) {
    let Value::Map(map) = node else {
        panic!("node map expected: {node:?}")
    };
    let span = map
        .get(&Value::Keyword("span".into()))
        .expect("node span key");
    let Value::Map(span) = span else {
        panic!("span map expected: {span:?}")
    };
    let field = |name: &str| -> usize {
        match span.get(&Value::Keyword(name.into())) {
            Some(Value::Integer(i)) => *i as usize,
            other => panic!("{name}: integer expected: {other:?}"),
        }
    };
    (field("start"), field("end"), field("line"), field("col"))
}

fn node_child(node: &Value, index: usize) -> Value {
    let Value::Map(map) = node else {
        panic!("node map expected: {node:?}")
    };
    match map.get(&Value::Keyword("children".into())) {
        Some(Value::Vector(children)) => children[index].clone(),
        other => panic!("children expected: {other:?}"),
    }
}

#[test]
fn meta_reader_agrees_with_native_reader_on_foreign_block_spans() {
    let ctx = ctx();
    let source = "#!<js>héllo\n中<!js>#";
    let source_id = ctx
        .source_map
        .register("raw-meta.zio".into(), source.into());
    let native = read_program_with_source(source, source_id).expect("native read");
    let Sexp::List(items, Some(block)) = &native[0] else {
        panic!("raw block node expected: {:?}", native[0])
    };
    let Sexp::String(body, Some(body_span)) = &items[3] else {
        panic!("raw text node expected: {items:?}")
    };
    let value = interpreter::read_source(&ctx, "raw-meta.zio", source).expect("meta read");
    let Value::Vector(nodes) = value else {
        panic!("syntax vector expected: {value:?}")
    };
    let node = nodes.iter().next().expect("one top-level form");
    assert_eq!(
        node_span(&node),
        (block.start.0, block.end.0, block.line, block.col)
    );
    let body_node = node_child(&node, 3);
    let Value::Map(body_map) = &body_node else {
        panic!("body node map expected: {body_node:?}")
    };
    assert_eq!(
        body_map.get(&Value::Keyword("value".into())),
        Some(&Value::String((body.clone()).into()))
    );
    assert_eq!(
        node_span(&body_node),
        (
            body_span.start.0,
            body_span.end.0,
            body_span.line,
            body_span.col
        )
    );
}

#[test]
fn meta_reader_refuses_unterminated_foreign_blocks_like_the_native_reader() {
    for source in ["#!<js> return x;", "#!<py (x)>", "#!<js:end> x <!js>#"] {
        let ctx = ctx();
        let source_id = ctx
            .source_map
            .register("raw-meta.zio".into(), source.into());
        let native = read_program_with_source(source, source_id)
            .expect_err("{source} must be refused by the native reader");
        let expected = native
            .span()
            .unwrap_or_else(|| panic!("{source}: native error must carry a span"));
        let error = interpreter::read_source(&ctx, "raw-meta.zio", source)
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
            error.to_string().contains("unterminated raw foreign block"),
            "{source}: self-hosted error should name the category: {error}"
        );
    }
}

#[test]
fn raw_blocks_evaluate_to_a_plain_unbound_call_not_an_execution() {
    // The reader binds no tag handler and runs no foreign tool: the
    // node reaches evaluation as a plain call to the unbound
    // `%raw-block` head.
    let error = bootstrap::eval_source(&ctx(), "probe", "#!<js> return x; <!js>#")
        .expect_err("an unassembled raw block must not execute");
    let message = error.to_string();
    assert!(
        message.contains("%raw-block"),
        "expected the unbound raw-block head in: {message}"
    );
}

// ── Quoted foreign module specifiers (`#!<tag>"..."`) ────────────────

fn foreign_module(tag: &str, name: &str) -> Sexp {
    Sexp::List(
        vector![
            Sexp::Symbol("%foreign-module".into(), None),
            Sexp::Keyword(tag.into(), None),
            Sexp::String(name.into(), None),
        ],
        None,
    )
}

#[test]
fn foreign_module_specifiers_read_as_nodes() {
    // Any valid tag is accepted by the reader (no hardcoded whitelist);
    // the name is an ordinary string literal (escapes unescaped, empty kept).
    assert_eq!(
        read("#!js\"lodash-es\"").unwrap(),
        foreign_module("js", "lodash-es")
    );
    assert_eq!(
        read("#!js\"@scope/pkg/sub\"").unwrap(),
        foreign_module("js", "@scope/pkg/sub")
    );
    assert_eq!(
        read("#!py\"numpy\"").unwrap(),
        foreign_module("py", "numpy")
    );
    assert_eq!(
        read("#!c\"sqlite3\"").unwrap(),
        foreign_module("c", "sqlite3")
    );
    assert_eq!(read("#!zig\"std\"").unwrap(), foreign_module("zig", "std"));
    assert_eq!(read("#!py\"\"").unwrap(), foreign_module("py", ""));
    assert_eq!(
        read("#!js\"a\nb\\\"c\"").unwrap(),
        foreign_module("js", "a\nb\"c")
    );
    // Foreign modules compose with surrounding forms and raw blocks.
    assert_eq!(
        read("[1 #!py\"numpy\" \"x\"]").unwrap(),
        Sexp::Vector(
            vector![
                Sexp::Integer(1, None),
                foreign_module("py", "numpy"),
                Sexp::String("x".into(), None)
            ],
            None
        )
    );
    // Adjacent top-level forms: the raw block and the specifier are
    // two separate lexemes even with no separator between them.
    assert_eq!(
        read_program("#!<js> x <!js>##!py\"numpy\"").unwrap(),
        vec![raw_block("js", None, " x "), foreign_module("py", "numpy")]
    );
    assert_eq!(
        read("#!<js> \" <!js>#").unwrap(),
        raw_block("js", None, " \" ")
    );
}

#[test]
fn foreign_module_spans_are_utf8_byte_accurate() {
    // `#!py"nu中"` — the list carries the whole lexeme, the keyword the
    // tag, the string node the full `"…"` literal (quotes included,
    // like every string atom).
    let source = "#!py\"nu中\"";
    let Sexp::List(items, Some(list_span)) = &read_with_source(source, SourceId(1)).unwrap() else {
        panic!("list node expected")
    };
    assert_eq!((list_span.start.0, list_span.end.0), (0, source.len()));
    assert_eq!((list_span.line, list_span.col), (1, 1));
    let Sexp::Symbol(head, Some(head_span)) = &items[0] else {
        panic!("head symbol expected: {items:?}")
    };
    assert_eq!(head, "%foreign-module");
    assert_eq!((head_span.start.0, head_span.end.0), (0, 0));
    let Sexp::Keyword(tag, Some(tag_span)) = &items[1] else {
        panic!("tag keyword expected: {items:?}")
    };
    assert_eq!(tag, "py");
    assert_eq!((tag_span.start.0, tag_span.end.0), (2, 4));
    assert_eq!((tag_span.line, tag_span.col), (1, 3));
    let Sexp::String(name, Some(name_span)) = &items[2] else {
        panic!("name string expected: {items:?}")
    };
    assert_eq!(name, "nu中");
    assert_eq!((name_span.start.0, name_span.end.0), (4, source.len()));
    assert_eq!((name_span.line, name_span.col), (1, 5));
    // A name may span lines: the literal span still starts at its
    // opening quote.
    let multiline = "#!js\"a\nb\"";
    let Sexp::List(items, Some(list_span)) = &read_with_source(multiline, SourceId(1)).unwrap()
    else {
        panic!("list node expected")
    };
    assert_eq!((list_span.start.0, list_span.end.0), (0, multiline.len()));
    let Sexp::String(_, Some(name_span)) = &items[2] else {
        panic!("name string expected: {items:?}")
    };
    assert_eq!((name_span.start.0, name_span.end.0), (4, multiline.len()));
    assert_eq!((name_span.line, name_span.col), (1, 5));
}

#[test]
fn foreign_module_rejections_are_typed() {
    // An unterminated or malformed name is the ordinary string error,
    // spanning the whole specifier lexeme.
    for (source, end) in [("#!js\"unterminated", 17), ("#!py\"abc\\", 9)] {
        let error = read_error(source);
        assert!(
            matches!(error.root_cause(), ReaderError::MalformedString(_)),
            "{source}: unexpected category: {error:?}"
        );
        assert!(
            error.to_string().contains("Malformed string"),
            "{source}: unexpected message: {error}"
        );
        let span = error
            .span()
            .unwrap_or_else(|| panic!("{source}: reader error must carry a span"));
        assert_eq!((span.start.0, span.end.0), (0, end), "{source}");
    }
    // Missing `!` prefix or non-alphabetic tag start keeps unknown-dispatch refusal.
    for (source, head) in [
        ("#js\"x\"", "#js"),
        ("#py\"x\"", "#py"),
        ("#!1a\"x\"", "#!1a"),
        ("#!\"x\"", "#!"),
    ] {
        let error = read_error(source);
        assert!(
            matches!(error.root_cause(), ReaderError::UnknownDispatch(t) if t == head),
            "{source}: unexpected category: {error:?}"
        );
    }
    // Whitespace between the tag and the quote is not a specifier.
    let error = read_error("#!js \"x\"");
    assert!(
        matches!(error.root_cause(), ReaderError::UnknownDispatch(t) if t == "#!js"),
        "unexpected category: {error:?}"
    );
    // The string dispatch `#"…"` keeps its typed rejection.
    assert!(matches!(
        read_error("#\"x\"").root_cause(),
        ReaderError::UnexpectedToken(_)
    ));
}

#[test]
fn meta_reader_agrees_with_native_reader_on_foreign_modules() {
    let ctx = ctx();
    for source in [
        "#!js\"lodash-es\"",
        "#!js\"@scope/pkg/sub\"",
        "#!py\"numpy\"",
        "#!c\"sqlite3\"",
        "#!zig\"std\"",
        "#!py\"\"",
        "#!js\"a\nb\\\"c\"",
        "[1 #!py\"numpy\" \"x\"]",
        "#!<js> x <!js>##!py\"numpy\"",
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
fn meta_reader_agrees_with_native_reader_on_foreign_module_spans() {
    let ctx = ctx();
    let source = "#!py\"nu中\"";
    let source_id = ctx
        .source_map
        .register("foreign-meta.zio".into(), source.into());
    let native = read_program_with_source(source, source_id).expect("native read");
    let Sexp::List(items, Some(list_span)) = &native[0] else {
        panic!("foreign module node expected: {:?}", native[0])
    };
    let Sexp::Keyword(_, Some(tag_span)) = &items[1] else {
        panic!("tag node expected: {items:?}")
    };
    let Sexp::String(name, Some(name_span)) = &items[2] else {
        panic!("name node expected: {items:?}")
    };
    let value = interpreter::read_source(&ctx, "foreign-meta.zio", source).expect("meta read");
    let Value::Vector(nodes) = value else {
        panic!("syntax vector expected: {value:?}")
    };
    let node = nodes.iter().next().expect("one top-level form");
    assert_eq!(
        node_span(&node),
        (
            list_span.start.0,
            list_span.end.0,
            list_span.line,
            list_span.col
        )
    );
    let tag_node = node_child(&node, 1);
    let Value::Map(tag_map) = &tag_node else {
        panic!("tag node map expected: {tag_node:?}")
    };
    assert_eq!(
        tag_map.get(&Value::Keyword("value".into())),
        Some(&Value::String("py".into()))
    );
    assert_eq!(
        node_span(&tag_node),
        (
            tag_span.start.0,
            tag_span.end.0,
            tag_span.line,
            tag_span.col
        )
    );
    let name_node = node_child(&node, 2);
    let Value::Map(name_map) = &name_node else {
        panic!("name node map expected: {name_node:?}")
    };
    assert_eq!(
        name_map.get(&Value::Keyword("value".into())),
        Some(&Value::String((name.clone()).into()))
    );
    assert_eq!(
        node_span(&name_node),
        (
            name_span.start.0,
            name_span.end.0,
            name_span.line,
            name_span.col
        )
    );
}

#[test]
fn meta_reader_refuses_foreign_module_failures_like_the_native_reader() {
    for source in ["#!js\"unterminated", "#js\"x\""] {
        let ctx = ctx();
        let source_id = ctx
            .source_map
            .register("foreign-meta.zio".into(), source.into());
        let native = read_program_with_source(source, source_id)
            .expect_err("{source} must be refused by the native reader");
        let expected = native
            .span()
            .unwrap_or_else(|| panic!("{source}: native error must carry a span"));
        let error = interpreter::read_source(&ctx, "foreign-meta.zio", source)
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
    }
}

#[test]
fn foreign_modules_evaluate_to_a_plain_unbound_call_not_a_load() {
    // The reader binds no loader and loads nothing: the node reaches
    // evaluation as a plain call to the unbound `%foreign-module`
    // head. Dynamic foreign loading is a later, separate mechanism.
    let error = bootstrap::eval_source(&ctx(), "probe", "#!js\"lodash-es\"")
        .expect_err("an unconsumed module specifier must not load anything");
    let message = error.to_string();
    assert!(
        message.contains("%foreign-module"),
        "expected the unbound foreign-module head in: {message}"
    );
}

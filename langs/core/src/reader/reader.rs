use std::collections::HashSet;

use im::{Vector, vector};
use num_traits::ToPrimitive;

use crate::error::ReaderError;
use crate::reader::lexer::{RawBlock, Token, tokenize};
use crate::sexp::Sexp;
use crate::span::{BytePos, SourceId, Span};

/// Deepest nesting (explicit delimiters on the reader's stack, plus
/// reader-macro recursion) one program may reach. Real code and data
/// nest a few dozen levels; the ceiling exists so a pathological
/// `((((…` source is refused with a structured error instead of
/// exercising unbounded heap growth and recursive drop.
pub const MAX_NESTING: usize = 4_096;

/// Read a single S-expression from the input string.
/// Produces a Sexp with source spans attached (using SourceId::NONE,
/// which means spans are stripped for backward compat).
pub fn read(input: &str) -> Result<Sexp, ReaderError> {
    let tokens = tokenize(input);
    let mut tokens = tokens.into_iter().peekable();
    let (sexp, _) = read_from_tokens(&mut tokens, SourceId::NONE, input, 0, false)?;
    if let Some(token) = tokens.peek() {
        return Err(
            ReaderError::UnexpectedToken(token_text(input, token)).at(token_span(
                input,
                SourceId::NONE,
                token.start,
                token.end(),
            )),
        );
    }
    Ok(strip_spans(sexp))
}

/// Recursively strip all spans from a Sexp tree.
fn strip_spans(sexp: Sexp) -> Sexp {
    fn go(s: Sexp) -> Sexp {
        match s {
            Sexp::Nil => Sexp::Nil,
            Sexp::Boolean(b) => Sexp::Boolean(b),
            Sexp::Integer(i, _) => Sexp::Integer(i, None),
            Sexp::BigInt(b, _) => Sexp::BigInt(b, None),
            Sexp::Rational(r, _) => Sexp::Rational(r, None),
            Sexp::Float(f, _) => Sexp::Float(f, None),
            Sexp::Complex(a, b, _) => Sexp::Complex(Box::new(go(*a)), Box::new(go(*b)), None),
            Sexp::String(s, _) => Sexp::String(s, None),
            Sexp::Symbol(sym, _) => Sexp::Symbol(sym, None),
            Sexp::Keyword(k, _) => Sexp::Keyword(k, None),
            Sexp::List(list, _) => Sexp::List(list.into_iter().map(go).collect(), None),
            Sexp::Dotted(list, tail, _) => Sexp::Dotted(
                list.into_iter().map(go).collect(),
                Box::new(go(*tail)),
                None,
            ),
            Sexp::Vector(v, _) => Sexp::Vector(v.into_iter().map(go).collect(), None),
            Sexp::Map(m, _) => {
                Sexp::Map(m.into_iter().map(|(k, v)| (go(k), go(v))).collect(), None)
            }
            Sexp::DsRef(s, _) => Sexp::DsRef(s, None),
            Sexp::Char(c, _) => Sexp::Char(c, None),
        }
    }
    go(sexp)
}

/// Read a single S-expression with a known source file.
pub fn read_with_source(input: &str, source_id: SourceId) -> Result<Sexp, ReaderError> {
    let tokens = tokenize(input);
    let mut tokens = tokens.into_iter().peekable();
    let (sexp, _) = read_from_tokens(&mut tokens, source_id, input, 0, false)?;
    if let Some(token) = tokens.peek() {
        return Err(
            ReaderError::UnexpectedToken(token_text(input, token)).at(token_span(
                input,
                source_id,
                token.start,
                token.end(),
            )),
        );
    }
    Ok(sexp)
}

/// Read multiple top-level S-expressions from a multi-line source string.
pub fn read_program(input: &str) -> Result<Vec<Sexp>, ReaderError> {
    let tokens = tokenize(input);
    let mut tokens = tokens.into_iter().peekable();
    let line_starts = crate::span::line_starts_of(input);
    let mut results = Vec::new();
    while tokens.peek().is_some() {
        let (sexp, _) =
            read_from_tokens_inner(&mut tokens, SourceId::NONE, input, &line_starts, 0, false)?;
        results.push(strip_spans(sexp));
    }
    Ok(results)
}

/// Read multiple top-level S-expressions, keeping source spans attached
/// so runtime errors inside the program carry line/column information.
pub fn read_program_with_source(
    input: &str,
    source_id: SourceId,
) -> Result<Vec<Sexp>, ReaderError> {
    read_located_program(input, source_id, false)
}

/// Read manifest syntax with the package-reference dispatch enabled.
pub fn read_package_manifest(input: &str, source_id: SourceId) -> Result<Vec<Sexp>, ReaderError> {
    read_located_program(input, source_id, true)
}

fn read_located_program(
    input: &str,
    source_id: SourceId,
    package_refs: bool,
) -> Result<Vec<Sexp>, ReaderError> {
    let tokens = tokenize(input);
    let mut tokens = tokens.into_iter().peekable();
    let line_starts = crate::span::line_starts_of(input);
    let mut results = Vec::new();
    while tokens.peek().is_some() {
        let (sexp, _) =
            read_from_tokens_inner(&mut tokens, source_id, input, &line_starts, 0, package_refs)?;
        results.push(sexp);
    }
    Ok(results)
}

fn is_package_reference(token: &str) -> bool {
    ["#js/", "#js@", "#py/", "#rust/", "#zig/"]
        .iter()
        .any(|prefix| token.starts_with(prefix))
}

/// The text of a token, for error messages. A raw foreign/DSL block
/// token carries no text of its own — the reader reads its parts
/// straight from the source — so the message rebuilds it there.
fn token_text(input: &str, token: &Token) -> String {
    match &token.raw_block {
        RawBlock::Body(parts) => {
            let len = parts.len as usize;
            input[token.start.0..token.start.0 + len].to_string()
        }
        _ => token.text.clone(),
    }
}
fn token_span(input: &str, source_id: SourceId, start: BytePos, end: BytePos) -> Span {
    let (line, col) = crate::span::line_col_of(input, &crate::span::line_starts_of(input), start.0);
    Span {
        source_id,
        start,
        end,
        line,
        col,
    }
}

/// Read from tokens using an explicit stack.
/// Stack entries: (open_delim, items, start_pos_of_delim).
///
/// `depth` counts reader-macro recursion (`'`/`` ` ``/`,`/`,@`, `#(`,
/// `#{`); combined with the explicit stack's length it bounds total
/// tree depth, which also bounds the recursive drop of the tree.
/// Dot state of an open paren list (ADR-053): no dot seen, dot seen
/// waiting for its tail form, or the tail form captured.
#[derive(PartialEq)]
enum Dot {
    None,
    Wanted,
    Have(Sexp),
}

/// An open delimiter on the reader's explicit stack.
struct ListFrame {
    open: String,
    items: Vector<Sexp>,
    dot: Dot,
    open_start: BytePos,
}

/// Push one completed form into the frame, honoring a pending dot.
fn push_form(frame: &mut ListFrame, val: Sexp) -> Result<(), ReaderError> {
    match frame.dot {
        Dot::None => frame.items.push_back(val),
        Dot::Wanted => frame.dot = Dot::Have(val),
        Dot::Have(_) => return Err(ReaderError::ExtraFormAfterDot),
    }
    Ok(())
}

/// Read the forms of a `#(…)` / `#{…}` dispatch body up to `closer`.
/// Returns the forms and the byte end of the closing delimiter.
fn read_dispatch_items(
    tokens: &mut std::iter::Peekable<std::vec::IntoIter<Token>>,
    opener_end: BytePos,
    closer: &str,
    eof_span: Span,
    source_id: SourceId,
    input: &str,
    line_starts: &[BytePos],
    depth: usize,
    package_refs: bool,
) -> Result<(Vector<Sexp>, BytePos), ReaderError> {
    let mut items = Vector::new();
    let mut last_end = opener_end;
    loop {
        match tokens.peek().map(|t| t.text.as_str()) {
            Some(text) if text == closer => {
                last_end = tokens.next().unwrap().end();
                return Ok((items, last_end));
            }
            None => return Err(ReaderError::UnexpectedEOF.at(eof_span)),
            _ => {
                let (inner, _) = read_from_tokens_inner(
                    tokens,
                    source_id,
                    input,
                    line_starts,
                    depth + 1,
                    package_refs,
                )?;
                last_end = inner.span().map(|s| s.end).unwrap_or(last_end);
                items.push_back(inner);
            }
        }
    }
}

fn read_from_tokens(
    tokens: &mut std::iter::Peekable<std::vec::IntoIter<Token>>,
    source_id: SourceId,
    input: &str,
    depth: usize,
    package_refs: bool,
) -> Result<(Sexp, bool), ReaderError> {
    let line_starts = crate::span::line_starts_of(input);
    read_from_tokens_inner(tokens, source_id, input, &line_starts, depth, package_refs)
}

fn read_from_tokens_inner(
    tokens: &mut std::iter::Peekable<std::vec::IntoIter<Token>>,
    source_id: SourceId,
    input: &str,
    line_starts: &[BytePos],
    depth: usize,
    package_refs: bool,
) -> Result<(Sexp, bool), ReaderError> {
    if depth > MAX_NESTING {
        return Err(ReaderError::NestingTooDeep(MAX_NESTING));
    }
    let mut stack: Vec<ListFrame> = Vec::new();

    // Line starts are computed once per top-level read and threaded
    // through every recursion; a span never rescans the source.
    let span_of = |start: BytePos, end: BytePos| {
        let (line, col) = crate::span::line_col_of(input, &line_starts, start.0);
        Span {
            source_id,
            start,
            end,
            line,
            col,
        }
    };

    while let Some(token) = tokens.next() {
        let start = token.start;
        let end = token.end();

        match token.text.as_str() {
            "'" => {
                if tokens.peek().is_none()
                    || tokens
                        .peek()
                        .is_some_and(|t| matches!(t.text.as_str(), ")" | "]" | "}"))
                {
                    return Err(ReaderError::MissingQuoteExpr.at(span_of(start, end)));
                }
                // Reader macro: 'x → (quote x)
                let (inner, _) = read_from_tokens_inner(
                    tokens,
                    source_id,
                    input,
                    line_starts,
                    depth + 1,
                    package_refs,
                )?;
                let inner_end = tokens.peek().map_or(BytePos(input.len()), |t| t.start);
                let inner_span = inner.span().unwrap_or(span_of(start, inner_end));
                let sym = Sexp::Symbol("quote".into(), Some(span_of(start, start)));
                let quoted = Sexp::List(vector![sym, inner], Some(span_of(start, inner_span.end)));
                if let Some(parent) = stack.last_mut() {
                    push_form(parent, quoted)?;
                } else {
                    return Ok((quoted, tokens.peek().is_some()));
                }
            }
            "`" | "," | ",@" => {
                if tokens.peek().is_none()
                    || tokens
                        .peek()
                        .is_some_and(|t| matches!(t.text.as_str(), ")" | "]" | "}"))
                {
                    return Err(ReaderError::MissingQuoteExpr.at(span_of(start, end)));
                }
                // Reader macro: `x → (quasiquote x), ,x → (unquote x),
                // ,@x → (unquote-splicing x)
                let form = match token.text.as_str() {
                    "`" => "quasiquote",
                    "," => "unquote",
                    _ => "unquote-splicing",
                };
                let (inner, _) = read_from_tokens_inner(
                    tokens,
                    source_id,
                    input,
                    line_starts,
                    depth + 1,
                    package_refs,
                )?;
                let inner_end = tokens.peek().map_or(BytePos(input.len()), |t| t.start);
                let inner_span = inner.span().unwrap_or(span_of(start, inner_end));
                let sym = Sexp::Symbol(form.into(), Some(span_of(start, start)));
                let wrapped = Sexp::List(vector![sym, inner], Some(span_of(start, inner_span.end)));
                if let Some(parent) = stack.last_mut() {
                    push_form(parent, wrapped)?;
                } else {
                    return Ok((wrapped, tokens.peek().is_some()));
                }
            }
            "#" => {
                // Dispatch reader macro: #( → set, #{ → named object
                // construction, #' → function sugar, #\ → character.
                // ADR-034: `#` introduces only the known dispatch forms —
                // `#"` keeps its string rejection, everything else refuses
                // as an unknown dispatch. ADR-097: the retired `#(…)`
                // vector and `#{…}` set spellings have no alias and no
                // fallback here.
                match tokens.next() {
                    Some(tok) if tok.text == "(" => {
                        // ADR-097 决定 7: `#(a b c)` is the one Set
                        // reading — the `(set a b c)` constructor call.
                        let (mut items, last_end) = read_dispatch_items(
                            tokens,
                            tok.end(),
                            ")",
                            span_of(start, BytePos(input.len())),
                            source_id,
                            input,
                            line_starts,
                            depth,
                            package_refs,
                        )?;
                        items.push_front(Sexp::Symbol("set".into(), None));
                        let sexp = Sexp::List(items, Some(span_of(start, last_end)));
                        if let Some(parent) = stack.last_mut() {
                            push_form(parent, sexp)?;
                        } else {
                            return Ok((sexp, tokens.peek().is_some()));
                        }
                    }
                    Some(tok) if tok.text == "{" => {
                        // ADR-097 决定 8–10: `#{Class :k v …}` is the named
                        // object construction reading: static shape checks
                        // only — no class lookup, no load, no construction.
                        let (mut items, last_end) = read_dispatch_items(
                            tokens,
                            tok.end(),
                            "}",
                            span_of(start, BytePos(input.len())),
                            source_id,
                            input,
                            line_starts,
                            depth,
                            package_refs,
                        )?;
                        let span = span_of(start, last_end);
                        if items.is_empty() || !matches!(items.front(), Some(Sexp::Symbol(..))) {
                            return Err(ReaderError::UnexpectedToken(
                                "object construction needs a class name".into(),
                            )
                            .at(span));
                        }
                        if (items.len() - 1) % 2 != 0 {
                            return Err(ReaderError::UnexpectedToken(
                                "object construction needs :keyword value pairs".into(),
                            )
                            .at(span));
                        }
                        let mut seen: HashSet<&str> = HashSet::new();
                        for key in items.iter().skip(1).step_by(2) {
                            let Sexp::Keyword(name, _) = key else {
                                return Err(ReaderError::UnexpectedToken(
                                    "object construction key must be a keyword".into(),
                                )
                                .at(span));
                            };
                            if !seen.insert(name.as_str()) {
                                return Err(ReaderError::UnexpectedToken(format!(
                                    "object construction repeats key :{name}"
                                ))
                                .at(span));
                            }
                        }
                        items.push_front(Sexp::Symbol("make-instance".into(), None));
                        let sexp = Sexp::List(items, Some(span));
                        if let Some(parent) = stack.last_mut() {
                            push_form(parent, sexp)?;
                        } else {
                            return Ok((sexp, tokens.peek().is_some()));
                        }
                    }
                    Some(tok) if tok.text == "'" => {
                        // #'x → (function x) — ADR-044 function reference
                        if tokens.peek().is_none()
                            || tokens
                                .peek()
                                .is_some_and(|t| matches!(t.text.as_str(), ")" | "]" | "}"))
                        {
                            return Err(ReaderError::MissingQuoteExpr.at(span_of(start, end)));
                        }
                        let (inner, _) = read_from_tokens_inner(
                            tokens,
                            source_id,
                            input,
                            line_starts,
                            depth + 1,
                            package_refs,
                        )?;
                        let inner_end = tokens.peek().map_or(BytePos(input.len()), |t| t.start);
                        let inner_span = inner.span().unwrap_or(span_of(start, inner_end));
                        // ADR-044: #' reads as (function expr) — the
                        // function-namespace reference, not a quote.
                        let sym = Sexp::Symbol("function".into(), Some(span_of(start, start)));
                        let quoted =
                            Sexp::List(vector![sym, inner], Some(span_of(start, inner_span.end)));
                        if let Some(parent) = stack.last_mut() {
                            push_form(parent, quoted)?;
                        } else {
                            return Ok((quoted, tokens.peek().is_some()));
                        }
                    }
                    Some(tok) if tok.text.starts_with('\\') && tok.text.len() > 1 => {
                        // #\c → character literal
                        let name = &tok.text[1..];
                        let ch = match name {
                            "space" => ' ',
                            "newline" => '\n',
                            "tab" => '\t',
                            _ if name.chars().count() == 1 => name.chars().next().unwrap(),
                            _ => {
                                return Err(ReaderError::UnexpectedToken(name.to_string())
                                    .at(span_of(start, tok.end())));
                            }
                        };
                        let ch_span = Some(span_of(start, tok.end()));
                        let val = Sexp::Char(ch, ch_span);
                        if let Some(parent) = stack.last_mut() {
                            push_form(parent, val)?;
                        } else {
                            return Ok((val, tokens.peek().is_some()));
                        }
                    }
                    Some(tok) if tok.text == "C" || tok.text == "c" => {
                        // ADR-053: #C(a b) → complex literal. The reader
                        // validates both parts are real numeric literals —
                        // a symbol part never becomes a half-numeric pair.
                        let c_start = start;
                        match tokens.next() {
                            Some(open) if open.text == "(" => {}
                            Some(other) => {
                                return Err(ReaderError::UnexpectedToken(other.text.clone())
                                    .at(span_of(start, other.end())));
                            }
                            None => {
                                return Err(ReaderError::UnexpectedEOF
                                    .at(span_of(start, BytePos(input.len()))));
                            }
                        }
                        let mut parts: Vector<Sexp> = Vector::new();
                        loop {
                            match tokens.peek().map(|t| t.text.as_str()) {
                                Some(")") => {
                                    tokens.next();
                                    break;
                                }
                                None => {
                                    return Err(ReaderError::UnexpectedEOF
                                        .at(span_of(start, BytePos(input.len()))));
                                }
                                _ => {
                                    if parts.len() == 2 {
                                        return Err(ReaderError::UnexpectedToken(
                                            "#c takes exactly two real parts".into(),
                                        )
                                        .at(span_of(start, end)));
                                    }
                                    let (inner, _) = read_from_tokens_inner(
                                        tokens,
                                        source_id,
                                        input,
                                        line_starts,
                                        depth + 1,
                                        package_refs,
                                    )?;
                                    if !matches!(
                                        inner,
                                        Sexp::Integer(_, _)
                                            | Sexp::BigInt(_, _)
                                            | Sexp::Rational(_, _)
                                            | Sexp::Float(_, _)
                                    ) {
                                        return Err(ReaderError::UnexpectedToken(format!(
                                            "#c part must be a real number, got {}",
                                            inner.kind()
                                        ))
                                        .at(span_of(start, end)));
                                    }
                                    parts.push_back(inner);
                                }
                            }
                        }
                        if parts.len() != 2 {
                            return Err(ReaderError::UnexpectedToken(
                                "#c takes exactly two real parts".into(),
                            )
                            .at(span_of(start, end)));
                        }
                        let (imag, real) = (
                            parts.pop_back().expect("len checked"),
                            parts.pop_back().expect("len checked"),
                        );
                        let complex = Sexp::Complex(
                            Box::new(real),
                            Box::new(imag),
                            Some(span_of(c_start, end)),
                        );
                        if let Some(parent) = stack.last_mut() {
                            push_form(parent, complex)?;
                        } else {
                            return Ok((complex, tokens.peek().is_some()));
                        }
                    }
                    Some(tok) if tok.text == "F" || tok.text == "f" => {
                        // ADR-070: #f(inf) / #f(-inf) / #f(nan) / #f(-nan)
                        // — the non-finite float dispatch reading. The
                        // name inside the parens is the only free choice:
                        // anything else is a typed refusal, not a symbol
                        // fallback (mirrors the #c part check).
                        let f_start = start;
                        match tokens.next() {
                            Some(open) if open.text == "(" => {}
                            Some(other) => {
                                return Err(ReaderError::UnexpectedToken(other.text.clone())
                                    .at(span_of(start, other.end())));
                            }
                            None => {
                                return Err(ReaderError::UnexpectedEOF
                                    .at(span_of(start, BytePos(input.len()))));
                            }
                        }
                        let name = tokens.next().ok_or_else(|| {
                            ReaderError::UnexpectedEOF.at(span_of(start, BytePos(input.len())))
                        })?;
                        let value = match name.text.as_str() {
                            "inf" => f64::INFINITY,
                            "-inf" => f64::NEG_INFINITY,
                            "nan" => f64::NAN,
                            "-nan" => -f64::NAN,
                            other => {
                                return Err(ReaderError::UnexpectedToken(format!(
                                    "#f takes exactly one of inf, -inf, nan, -nan, got {other}"
                                ))
                                .at(span_of(start, end)));
                            }
                        };
                        match tokens.next() {
                            Some(close) if close.text == ")" => {}
                            Some(other) => {
                                return Err(ReaderError::UnexpectedToken(other.text.clone())
                                    .at(span_of(start, other.end())));
                            }
                            None => {
                                return Err(ReaderError::UnexpectedEOF
                                    .at(span_of(start, BytePos(input.len()))));
                            }
                        }
                        let float = Sexp::Float(value, Some(span_of(f_start, end)));
                        if let Some(parent) = stack.last_mut() {
                            push_form(parent, float)?;
                        } else {
                            return Ok((float, tokens.peek().is_some()));
                        }
                    }
                    Some(other) if other.text.starts_with('"') || other.text == "\\" => {
                        // `#"…"` keeps the existing string-dispatch
                        // rejection; a bare `\` keeps the character-
                        // dispatch token error.
                        return Err(ReaderError::UnexpectedToken(other.text.clone())
                            .at(span_of(start, other.end())));
                    }
                    Some(_) => {
                        // ADR-034: unknown dispatch after `#`.
                        return Err(
                            ReaderError::UnknownDispatch("#".into()).at(span_of(start, end))
                        );
                    }
                    None => {
                        return Err(
                            ReaderError::UnknownDispatch("#".into()).at(span_of(start, end))
                        );
                    }
                }
            }
            "(" | "[" | "{" => {
                // The explicit stack is the nesting counter for plain
                // delimiters: combined with `depth` it bounds tree
                // depth, so the built tree's recursive drop stays
                // bounded too.
                if stack.len() + depth >= MAX_NESTING {
                    return Err(ReaderError::NestingTooDeep(MAX_NESTING).at(span_of(start, end)));
                }
                stack.push(ListFrame {
                    open: token.text.clone(),
                    items: Vector::new(),
                    dot: Dot::None,
                    open_start: start,
                });
            }
            ")" | "]" | "}" => {
                let frame = stack.pop().ok_or_else(|| {
                    ReaderError::UnexpectedToken(token.text.clone()).at(span_of(start, end))
                })?;
                let ListFrame {
                    open,
                    items,
                    dot,
                    open_start,
                } = frame;
                if (open == "(" && token.text != ")")
                    || (open == "[" && token.text != "]")
                    || (open == "{" && token.text != "}")
                {
                    return Err(ReaderError::UnexpectedToken(token.text).at(span_of(start, end)));
                }
                let span = Some(span_of(open_start, end));
                let val = match open.as_str() {
                    "(" => match dot {
                        Dot::None => Sexp::List(items, span),
                        Dot::Wanted => {
                            // `(a . )` — the dot arrived but no tail form.
                            return Err(ReaderError::UnexpectedToken(token.text.clone())
                                .at(span_of(open_start, end)));
                        }
                        Dot::Have(tail) => Sexp::Dotted(items, Box::new(tail), span),
                    },
                    "[" => Sexp::Vector(items, span),
                    "{" => {
                        if items.len() % 2 != 0 {
                            return Err(ReaderError::OddMapElements.at(span_of(open_start, end)));
                        }
                        let mut map = im::HashMap::new();
                        let mut iter = items.into_iter();
                        while let Some(key) = iter.next() {
                            let val = iter.next().unwrap();
                            map.insert(key, val);
                        }
                        Sexp::Map(map, span)
                    }
                    _ => unreachable!(),
                };
                if let Some(parent) = stack.last_mut() {
                    push_form(parent, val)?;
                } else {
                    return Ok((val, tokens.peek().is_some()));
                }
            }
            _ => {
                if token.text == "#|" {
                    // ADR-037: the lexer emits this marker only when a
                    // `#|` block comment ran to EOF without its `|#`.
                    return Err(ReaderError::UnterminatedBlockComment
                        .at(span_of(start, BytePos(input.len()))));
                }
                if token.raw_block == RawBlock::Unterminated {
                    // ADR-090: the lexer consumed a raw foreign/DSL
                    // block whose symmetric closer never arrived; the
                    // typed error spans from the block opener to EOF.
                    return Err(
                        ReaderError::UnterminatedRawBlock.at(span_of(start, BytePos(input.len())))
                    );
                }
                if matches!(token.raw_block, RawBlock::Body(_)) {
                    // ADR-090: a complete raw block is one opaque
                    // lexeme; decode it into the standard node. The
                    // reader performs zero execution and zero foreign
                    // lexing here — the body is raw bytes.
                    let val = build_raw_block(&token, input, &span_of)?;
                    if let Some(parent) = stack.last_mut() {
                        push_form(parent, val)?;
                    } else {
                        return Ok((val, tokens.peek().is_some()));
                    }
                    continue;
                }
                if let Some(tag_end) = foreign_module_tag(&token.text) {
                    // ADR-087 D6: `#js"…"` / `#py"…"` / `#c"…"` decode
                    // into the standard node `(%foreign-module <tag>
                    // <name>)` — the same list-of-existing-atoms shape
                    // as `%raw-block`, with the same span conventions.
                    // The reader loads nothing and binds no loader.
                    let val = build_foreign_module(&token.text, tag_end, start, end, &span_of)
                        .map_err(|e| e.at(span_of(start, end)))?;
                    if let Some(parent) = stack.last_mut() {
                        push_form(parent, val)?;
                    } else {
                        return Ok((val, tokens.peek().is_some()));
                    }
                    continue;
                }
                if token.text.starts_with('#')
                    && !(package_refs && is_package_reference(&token.text))
                {
                    // ADR-034: only a known dispatch may start with `#`;
                    // the lexer atomized this token, so it is an unknown
                    // dispatch (`#car`, `#1`, …).
                    return Err(
                        ReaderError::UnknownDispatch(token.text.clone()).at(span_of(start, end))
                    );
                }
                // list — or inside [ ] / { } — it is not a dot at all.
                if token.text == "." {
                    // ADR-087 D6: a dot at the HEAD of a paren list is
                    // the interop mechanism macro's call spelling, not
                    // dot notation — there is nothing before it to be a
                    // tail of. It reads as the LITERAL symbol `.`, so
                    // quote, fmt and the syntax objects all observe
                    // what the source wrote; the mechanism macro is
                    // bound to this spelling by the bootstrap (the dot
                    // cannot name a defmacro — the same token is the
                    // dotted-pair marker). The `.!` head is an ordinary
                    // symbol and reads as itself.
                    if matches!(stack.last(), Some(frame) if frame.open == "(" && frame.items.is_empty())
                    {
                        let span = Some(span_of(start, end));
                        let val = Sexp::Symbol(".".into(), span);
                        let parent = stack.last_mut().expect("checked above");
                        push_form(parent, val)?;
                        continue;
                    }
                    let Some(frame) = stack.last_mut() else {
                        return Err(
                            ReaderError::UnexpectedToken(".".into()).at(span_of(start, end))
                        );
                    };
                    if frame.open != "(" {
                        return Err(ReaderError::DottedTailOutsideParenList.at(span_of(start, end)));
                    }
                    if frame.dot != Dot::None {
                        return Err(
                            ReaderError::UnexpectedToken(".".into()).at(span_of(start, end))
                        );
                    }
                    frame.dot = Dot::Wanted;
                    continue;
                }
                // Atom token — parse with position info
                let span = Some(span_of(start, end));
                let val = parse_atom(&token.text, span).map_err(|e| e.at(span_of(start, end)))?;
                if let Some(parent) = stack.last_mut() {
                    push_form(parent, val)?;
                } else {
                    return Ok((val, tokens.peek().is_some()));
                }
            }
        }
    }

    if !stack.is_empty() {
        let last = stack.last().unwrap();
        Err(ReaderError::UnexpectedEOF.at(span_of(last.open_start, BytePos(input.len()))))
    } else {
        // Input was empty or all whitespace — return Nil
        Ok((Sexp::Nil, false))
    }
}

/// ADR-090: decode a raw foreign/DSL block token into the standard
/// syntax node `(%raw-block <tag> <params-or-nil> <raw-text>)`. The
/// tag is a keyword; the list node carries the whole lexeme's span,
/// the raw-text string node carries the body span (UTF-8 byte range,
/// line/col of the body's first byte), and the parameter header — when
/// present — is a list of ordinary atoms re-parsed at their absolute
/// positions (nil when the block has no header). All boundaries come
/// from the lexer probe's single scan (`RawBlockParts`, offsets
/// relative to the token's `#`); the reader never rescans the body.
fn build_raw_block(
    token: &Token,
    input: &str,
    span_of: &dyn Fn(BytePos, BytePos) -> Span,
) -> Result<Sexp, ReaderError> {
    let RawBlock::Body(parts) = &token.raw_block else {
        unreachable!("build_raw_block is only called on Body tokens");
    };
    let base = token.start.0;
    let rel = |n: u32| usize::try_from(n).expect("offset fits usize");
    // The raw lexeme's bytes are read straight from the source at the
    // offsets the lexer's one scan recorded; the token carries no
    // copy of them.
    let lexeme = &input[base..base + rel(parts.len)];
    let tag = &lexeme[1..rel(parts.tag_end)];
    let tag_span = span_of(BytePos(base + 1), BytePos(base + rel(parts.tag_end)));
    let params_inner = parts.params;
    let body_start = rel(parts.body.0);
    let body_end = rel(parts.body.1);
    let body = &lexeme[body_start..body_end];
    let params = match params_inner {
        None => Sexp::Nil,
        Some((inner_start, inner_end)) => {
            // Parameter atoms are re-parsed at their absolute source
            // positions; whitespace splitting is Unicode-aware on both
            // reader faces.
            let inner_start = rel(inner_start);
            let inner_end = rel(inner_end);
            let mut items = Vector::new();
            let mut idx = inner_start;
            while idx < inner_end {
                let ch = lexeme[idx..].chars().next().expect("char boundary");
                if ch.is_whitespace() {
                    idx += ch.len_utf8();
                    continue;
                }
                let piece_start = idx;
                while idx < inner_end {
                    let ch = lexeme[idx..].chars().next().expect("char boundary");
                    if ch.is_whitespace() {
                        break;
                    }
                    idx += ch.len_utf8();
                }
                let span = span_of(BytePos(base + piece_start), BytePos(base + idx));
                items.push_back(
                    parse_atom(&lexeme[piece_start..idx], Some(span)).map_err(|e| e.at(span))?,
                );
            }
            Sexp::List(
                items,
                Some(span_of(
                    BytePos(base + inner_start - 1),
                    BytePos(base + inner_end + 1),
                )),
            )
        }
    };
    Ok(Sexp::List(
        vector![
            Sexp::Symbol(
                "%raw-block".into(),
                Some(span_of(BytePos(base), BytePos(base)))
            ),
            Sexp::Keyword(tag.into(), Some(tag_span)),
            params,
            Sexp::String(
                body.into(),
                Some(span_of(
                    BytePos(base + body_start),
                    BytePos(base + body_end)
                )),
            ),
        ],
        Some(span_of(BytePos(base), BytePos(base + rel(parts.len)))),
    ))
}

/// ADR-087 D6: the byte length of the tag of a quoted foreign module
/// specifier token (`#js"…"`, `#py"…"`, `#c"…"`, returned length
/// covering `#` plus tag — the offset of the opening quote), or `None`.
/// The lexer claims the whole lexeme, so a token of this shape can only
/// come from its scan: `"` never joins an ordinary atom.
fn foreign_module_tag(token: &str) -> Option<usize> {
    let rest = token.strip_prefix('#')?;
    for tag in ["js", "py", "c"] {
        if let Some(after) = rest.strip_prefix(tag) {
            if after.starts_with('"') {
                return Some(1 + tag.len());
            }
        }
    }
    None
}

/// ADR-087 D6: decode a foreign module specifier token into the
/// standard syntax node `(%foreign-module <tag> <name>)`. The tag is a
/// keyword carrying its span, the name an ordinary unescaped string
/// carrying the full `"…"` literal's span (quotes included, like every
/// string atom), and the list node the whole lexeme's span — the same
/// conventions `build_raw_block` established.
fn build_foreign_module(
    token: &str,
    tag_end: usize,
    start: BytePos,
    end: BytePos,
    span_of: &dyn Fn(BytePos, BytePos) -> Span,
) -> Result<Sexp, ReaderError> {
    let name = unescape_string_literal(&token[tag_end..])?;
    let tag = &token[1..tag_end];
    Ok(Sexp::List(
        vector![
            Sexp::Symbol("%foreign-module".into(), Some(span_of(start, start))),
            Sexp::Keyword(
                tag.into(),
                Some(span_of(BytePos(start.0 + 1), BytePos(start.0 + tag_end))),
            ),
            Sexp::String(name, Some(span_of(BytePos(start.0 + tag_end), end))),
        ],
        Some(span_of(start, end)),
    ))
}

/// The unescaping of one string-literal token (quotes included), shared
/// by ordinary strings and the ADR-087 foreign module name: the same
/// escape set and the same typed refusals on both paths (R-NOTA-08:
/// `\n` `\t` `\r` `\\` `\"` `\0` `\xNN` `\u{…}`; an unknown escape or a
/// malformed `\x`/`\u` is a typed refusal, never a pass-through).
pub(crate) fn unescape_string_literal(token: &str) -> Result<String, ReaderError> {
    let escaped_last_quote = token.as_bytes()[..token.len().saturating_sub(1)]
        .iter()
        .rev()
        .take_while(|c| **c == b'\\')
        .count()
        % 2
        == 1;
    if token.len() < 2 || !token.ends_with('"') || escaped_last_quote {
        return Err(ReaderError::MalformedString("unterminated literal".into()));
    }
    let s = &token[1..token.len() - 1];
    let mut unescaped = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            unescaped.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => unescaped.push('\n'),
            Some('t') => unescaped.push('\t'),
            Some('r') => unescaped.push('\r'),
            Some('\\') => unescaped.push('\\'),
            Some('"') => unescaped.push('"'),
            Some('0') => unescaped.push('\0'),
            // `\xNN`: exactly two hex digits, the byte as a char.
            Some('x') => {
                let byte = match (
                    chars.next().and_then(|d| d.to_digit(16)),
                    chars.next().and_then(|d| d.to_digit(16)),
                ) {
                    (Some(high), Some(low)) => (high * 16 + low) as u8,
                    _ => {
                        return Err(ReaderError::MalformedString(
                            "\\x escape needs exactly two hex digits".into(),
                        ));
                    }
                };
                unescaped.push(char::from(byte));
            }
            // `\u{…}`: 1–6 hex digits naming a Unicode scalar value.
            Some('u') => {
                let malformed = || {
                    ReaderError::MalformedString(
                        "\\u escape must be \\u{1-6 hex digits} naming a Unicode scalar value"
                            .into(),
                    )
                };
                if chars.next() != Some('{') {
                    return Err(malformed());
                }
                let (mut scalar, mut digits) = (0u32, 0usize);
                let mut closed = false;
                for d in chars.by_ref() {
                    if d == '}' {
                        closed = true;
                        break;
                    }
                    match (d.to_digit(16), digits < 6) {
                        (Some(v), true) => {
                            scalar = scalar * 16 + v;
                            digits += 1;
                        }
                        _ => return Err(malformed()),
                    }
                }
                if !closed || digits == 0 {
                    return Err(malformed());
                }
                unescaped.push(char::from_u32(scalar).ok_or_else(malformed)?);
            }
            Some(c) => {
                return Err(ReaderError::MalformedString(format!(
                    "unknown escape sequence: \\{c}"
                )));
            }
            None => return Err(ReaderError::MalformedString("dangling escape".into())),
        }
    }
    Ok(unescaped)
}

fn parse_atom(token: &str, span: Option<Span>) -> Result<Sexp, ReaderError> {
    Ok(if token.starts_with('"') {
        Sexp::String(unescape_string_literal(token)?, span)
    } else if let Some(name) = token.strip_prefix(':') {
        // R-NOTA-09: a keyword must carry a non-empty name — the bare `:`
        // is a typed refusal, never an empty-name keyword (the bare `::`
        // stays with the eval layer's "empty member" refusal).
        if name.is_empty() {
            return Err(ReaderError::EmptyKeyword(token.to_string()));
        }
        Sexp::Keyword(name.to_string(), span)
    } else {
        match token {
            "nil" => Sexp::Nil,
            "true" => Sexp::Boolean(true),
            "false" => Sexp::Boolean(false),
            _ => parse_number_like(token, span)?,
        }
    })
}

/// Numeric literal policy (WP-01, amended by the ADR-028 细则 and
/// extended by ADR-037): a token with integer syntax — decimal
/// (`[+-]?[0-9]+`), hex/binary prefixed (`[+-]?0[xXbB]…`), or `_`-grouped
/// — that does not fit `i64` is an exact bigint literal, never an
/// approximate float — the value the program wrote keeps every digit.
/// A token that looks like an integer literal but violates the ADR-037
/// grouping rules is a typed refusal, not a symbol fallback. Float syntax
/// requires at least one digit plus a `.` or exponent, so the symbols
/// `inf`, `nan` and `infinity` stay symbols even though Rust's `f64`
/// parser would accept them. Anything else is a symbol, as before.
fn parse_number_like(token: &str, span: Option<Span>) -> Result<Sexp, ReaderError> {
    match classify_integer_literal(token) {
        IntegerLiteral::Valid { digits, radix } => {
            return match i64::from_str_radix(&digits, radix) {
                Ok(i) => Ok(Sexp::Integer(i, span)),
                // ADR-028 细则 (2026-11-07): out-of-range integer syntax is
                // now an exact bigint literal — the value the program wrote.
                Err(_) => num_bigint::BigInt::parse_bytes(digits.as_bytes(), radix).map_or_else(
                    || Err(ReaderError::IntegerOutOfRange(token.to_string())),
                    |b| Ok(Sexp::BigInt(b, span)),
                ),
            };
        }
        // ADR-037: `_1`, `1_`, `1__0`, `0x`, `0b2`, … were written as
        // numbers; refusing them beats silently reading a symbol.
        IntegerLiteral::Malformed => {
            return Err(ReaderError::MalformedNumber(token.to_string()));
        }
        IntegerLiteral::NotInteger => {}
    }
    if is_float_syntax(token) {
        if let Ok(f) = token.parse::<f64>() {
            // R-NOTA-09: a literal that overflows f64 (`1e400`) is a typed
            // refusal — non-finite floats enter only through `#f(...)`.
            if !f.is_finite() {
                return Err(ReaderError::MalformedNumber(token.to_string()));
            }
            return Ok(Sexp::Float(f, span));
        }
    }
    // ADR-053 rational literal: `[+-]?digits/digits`. Reduced and
    // denominator-positive by Ratio; an integral value absorbs into
    // Integer/BigInt, a zero denominator is a typed refusal.
    if let Some(r) = parse_rational_literal(token)? {
        return Ok(r);
    }
    Ok(Sexp::Symbol(token.to_string(), span))
}

/// Parse `[+-]?[0-9]+/[0-9]+` into a normalized rational literal.
/// Integral results (denominator reduces to 1) come back as
/// Integer/BigInt per the tower's absorption rule, so `4/2` is the
/// integer 2, `1/2` the rational one-half, and `1/0` an error.
fn parse_rational_literal(token: &str) -> Result<Option<Sexp>, ReaderError> {
    let (sign, body) = match token.as_bytes().first() {
        Some(b'+') => (1i8, &token[1..]),
        Some(b'-') => (-1i8, &token[1..]),
        _ => (1i8, token),
    };
    let (numer, denom) = match body.split_once('/') {
        Some(pair) => pair,
        None => return Ok(None),
    };
    // The denominator may carry its own sign: `1/-2` is -1/2 (the sign
    // belongs to the fraction, not to the numerator).
    let (denom_sign, denom_digits) = match denom.as_bytes().first() {
        Some(b'-') => (-1i8, &denom[1..]),
        Some(b'+') => (1i8, &denom[1..]),
        _ => (1i8, denom),
    };
    if numer.is_empty()
        || denom_digits.is_empty()
        || !numer.bytes().all(|b| b.is_ascii_digit())
        || !denom_digits.bytes().all(|b| b.is_ascii_digit())
    {
        // `1/2x`, `a/b`, `1/2.0`… are not rational syntax — symbols, as
        // before ADR-053.
        return Ok(None);
    }
    let n = num_bigint::BigInt::parse_bytes(numer.as_bytes(), 10)
        .ok_or_else(|| ReaderError::MalformedNumber(token.to_string()))?;
    let mut d = num_bigint::BigInt::parse_bytes(denom_digits.as_bytes(), 10)
        .ok_or_else(|| ReaderError::MalformedNumber(token.to_string()))?;
    if denom_sign < 0 {
        d = -d;
    }
    if d == num_bigint::BigInt::from(0u8) {
        return Err(ReaderError::RationalLiteralDivisionByZero(
            token.to_string(),
        ));
    }
    let mut value = num_rational::Ratio::new(n, d);
    if sign < 0 {
        value = -value;
    }
    if value.is_integer() {
        // Absorbed into the exact-integer layers (ADR-053 tower rules).
        return Ok(Some(match value.to_integer().to_i64() {
            Some(i) => Sexp::Integer(i, None),
            None => Sexp::BigInt(value.to_integer(), None),
        }));
    }
    Ok(Some(Sexp::Rational(value, None)))
}

/// `[+-]?[0-9]+` — pure integer syntax, no fraction or exponent.
pub fn is_integer_syntax(token: &str) -> bool {
    let digits = token.strip_prefix(['+', '-']).unwrap_or(token);
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

/// Rational literal syntax (ADR-053): `[+-]?[0-9]+/[0-9]+` — the
/// denominator may carry its own sign. Used by the meta reader, which
/// refuses the syntax instead of reading it as a symbol.
pub fn is_rational_syntax(token: &str) -> bool {
    let body = token.strip_prefix(['+', '-']).unwrap_or(token);
    let Some((numer, denom)) = body.split_once('/') else {
        return false;
    };
    let denom = denom.strip_prefix(['+', '-']).unwrap_or(denom);
    !numer.is_empty()
        && !denom.is_empty()
        && numer.bytes().all(|b| b.is_ascii_digit())
        && denom.bytes().all(|b| b.is_ascii_digit())
}

/// The canonical text of a rational literal: the reduced `n/d` for a
/// non-integral ratio, the decimal integer text for an integral one
/// (the tower absorbs integers — ADR-053), and `None` when the token
/// is not rational syntax at all.
pub fn parse_rational_text(token: &str) -> Option<String> {
    let body = token.strip_prefix(['+', '-']).unwrap_or(token);
    let (numer, denom) = body.split_once('/')?;
    let denom_digits = denom.strip_prefix(['+', '-']).unwrap_or(denom);
    if numer.is_empty()
        || denom_digits.is_empty()
        || !numer.bytes().all(|b| b.is_ascii_digit())
        || !denom_digits.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let n = num_bigint::BigInt::parse_bytes(numer.as_bytes(), 10)?;
    // The denominator carries its OWN sign; the token's leading sign
    // belongs to the whole fraction.
    let mut d = num_bigint::BigInt::parse_bytes(denom_digits.as_bytes(), 10)?;
    if denom.starts_with('-') {
        d = -d;
    }
    if d == num_bigint::BigInt::from(0u8) {
        return None;
    }
    let mut value = num_rational::Ratio::new(n, d);
    if token.starts_with('-') {
        value = -value;
    }
    if value.is_integer() {
        Some(value.to_integer().to_string())
    } else {
        Some(value.to_string())
    }
}

/// Float syntax: a digit somewhere, plus a `.` or an exponent marker.
/// The digit requirement keeps `inf`/`nan`-style tokens symbols.
pub fn is_float_syntax(token: &str) -> bool {
    if !token.bytes().any(|b| b.is_ascii_digit()) {
        return false;
    }
    token.contains('.') || token.contains('e') || token.contains('E')
}

/// ADR-070: the non-finite float dispatch reading, as the text forms the
/// value→text→value round trip uses. Display prints non-finite floats in
/// exactly these shapes, and the syntax-node channel plus the meta-face
/// scalar channel read the same shapes back — one notation, one parser.
pub fn parse_nonfinite_float_text(text: &str) -> Option<f64> {
    match text {
        "#f(inf)" => Some(f64::INFINITY),
        "#f(-inf)" => Some(f64::NEG_INFINITY),
        "#f(nan)" => Some(f64::NAN),
        "#f(-nan)" => Some(-f64::NAN),
        _ => None,
    }
}

/// ADR-037 integer-literal classification of a token.
///
/// A token is an integer-literal candidate when, after an optional sign,
/// it is either radix-prefixed (`0x`/`0X`, `0b`/`0B`) or consists only of
/// decimal digits and `_` with at least one digit. A candidate is
/// [`IntegerLiteral::Valid`] when every remaining character is a radix
/// digit and `_` groups sit strictly between digits; otherwise it is
/// [`IntegerLiteral::Malformed`] — a leading/trailing/consecutive `_`,
/// an empty radix prefix (`0x`), or a digit foreign to the radix (`0b2`).
/// Tokens mixing in other characters are not number-shaped at all and
/// stay [`IntegerLiteral::NotInteger`] (symbols, floats).
pub enum IntegerLiteral {
    /// A valid literal. `digits` carries the optional sign plus digits
    /// only (prefix and `_` stripped), ready for `from_str_radix`.
    Valid { digits: String, radix: u32 },
    /// Number-shaped but ill-formed under the ADR-037 rules.
    Malformed,
    /// Not an integer literal at all.
    NotInteger,
}

/// Radix prefixes: `0x`/`0X` base 16, `0b`/`0B` base 2.
fn radix_prefix(body: &str) -> Option<(u32, &str)> {
    match body.as_bytes() {
        [b'0', b'x' | b'X', ..] => Some((16, &body[2..])),
        [b'0', b'b' | b'B', ..] => Some((2, &body[2..])),
        _ => None,
    }
}

/// Validate `_` grouping: groups must be non-empty and strictly between
/// digits — no leading/trailing `_`, no `__`.
fn grouping_is_valid(digits: &str) -> bool {
    !digits.starts_with('_') && !digits.ends_with('_') && !digits.contains("__")
}

/// Validate `_` grouping on `rest` and strip it, checking every remaining
/// character is a digit of `radix`.
fn radix_digits(rest: &str, radix: u32) -> Option<String> {
    if !grouping_is_valid(rest) {
        return None;
    }
    let stripped: String = rest.chars().filter(|c| *c != '_').collect();
    if stripped.is_empty() || !stripped.chars().all(|c| c.is_digit(radix)) {
        return None;
    }
    Some(stripped)
}

pub fn classify_integer_literal(token: &str) -> IntegerLiteral {
    let (sign, body) = match token.as_bytes() {
        [b'+' | b'-', ..] => (&token[..1], &token[1..]),
        _ => ("", token),
    };
    if let Some((radix, rest)) = radix_prefix(body) {
        return match radix_digits(rest, radix) {
            Some(digits) => IntegerLiteral::Valid {
                digits: format!("{sign}{digits}"),
                radix,
            },
            None => IntegerLiteral::Malformed,
        };
    }
    if !body.is_empty()
        && body.bytes().all(|b| b.is_ascii_digit() || b == b'_')
        && body.bytes().any(|b| b.is_ascii_digit())
    {
        return match radix_digits(body, 10) {
            Some(digits) => IntegerLiteral::Valid {
                digits: format!("{sign}{digits}"),
                radix: 10,
            },
            None => IntegerLiteral::Malformed,
        };
    }
    IntegerLiteral::NotInteger
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_for_test(input: &str) -> Result<Sexp, ReaderError> {
        read(input)
    }

    #[test]
    fn read_with_source_preserves_root_byte_range() {
        let parsed = read_with_source("  (+ 1 2)", SourceId(7)).unwrap();
        let span = parsed.span().expect("root form should have a source span");

        assert_eq!(span.start, BytePos(2));
        assert_eq!(span.end, BytePos(9));
    }

    #[test]
    fn test_read_integer() {
        assert_eq!(parse_for_test("42"), Ok(Sexp::Integer(42, None)));
    }

    #[test]
    fn test_read_symbol() {
        assert_eq!(parse_for_test("foo"), Ok(Sexp::Symbol("foo".into(), None)));
    }

    #[test]
    fn test_read_nested_list() {
        assert_eq!(
            parse_for_test("(+ 1 (* 2 3))"),
            Ok(Sexp::List(
                vector![
                    Sexp::Symbol("+".into(), None),
                    Sexp::Integer(1, None),
                    Sexp::List(
                        vector![
                            Sexp::Symbol("*".into(), None),
                            Sexp::Integer(2, None),
                            Sexp::Integer(3, None),
                        ],
                        None
                    ),
                ],
                None
            ))
        );
    }

    #[test]
    fn test_read_float() {
        assert_eq!(parse_for_test("3.5"), Ok(Sexp::Float(3.5, None)));
    }

    #[test]
    fn test_read_nil() {
        assert_eq!(parse_for_test("nil"), Ok(Sexp::Nil));
    }

    #[test]
    fn test_read_boolean() {
        assert_eq!(parse_for_test("true"), Ok(Sexp::Boolean(true)));
        assert_eq!(parse_for_test("false"), Ok(Sexp::Boolean(false)));
    }

    #[test]
    fn test_unexpected_eof() {
        // A located error is the real contract: the reader reports where
        // the input ran out, not merely that it did.
        let error = parse_for_test("(").expect_err("unbalanced open should fail");
        assert!(
            error.span().is_some(),
            "reader error should carry a location"
        );
        assert!(
            matches!(error.root_cause(), ReaderError::UnexpectedEOF),
            "got {error:?}"
        );
    }

    #[test]
    fn test_unexpected_token() {
        let error = parse_for_test(")").expect_err("stray close should fail");
        assert!(
            error.span().is_some(),
            "reader error should carry a location"
        );
        assert!(
            matches!(error.root_cause(), ReaderError::UnexpectedToken(token) if token == ")"),
            "got {error:?}"
        );
    }

    #[test]
    fn test_read_string() {
        assert_eq!(
            parse_for_test("\"hello (world)\""),
            Ok(Sexp::String("hello (world)".into(), None))
        );
    }

    #[test]
    fn test_read_keyword() {
        assert_eq!(
            parse_for_test(":foo"),
            Ok(Sexp::Keyword("foo".into(), None))
        );
    }

    #[test]
    fn string_escapes_round_trip_and_malformed_ones_are_typed() {
        // R-NOTA-08: every supported escape reads, and Display reads back.
        let read = parse_for_test(r#""\n\t\r\\\"\0\x1b\u{4e2d} \" \x7f""#).unwrap();
        assert_eq!(
            read,
            Sexp::String("\n\t\r\\\"\0\u{1b}\u{4e2d} \" \u{7f}".into(), None)
        );
        assert_eq!(parse_for_test(&read.to_string()), Ok(read));
        for bad in [
            r#""\q""#,
            r#""\x1""#,
            r#""\x""#,
            r#""\u""#,
            r#""\u{}""#,
            r#""\u{d800}""#,
            r#""\u{110000}""#,
        ] {
            let error = parse_for_test(bad).expect_err(bad);
            assert!(
                matches!(error.root_cause(), ReaderError::MalformedString(_)),
                "{bad}: {error:?}"
            );
        }
    }

    #[test]
    fn overflowing_float_and_bare_colon_are_typed_refusals() {
        assert_eq!(parse_for_test("1.5"), Ok(Sexp::Float(1.5, None)));
        let error = parse_for_test("1e400").expect_err("f64 overflow must refuse");
        assert!(
            matches!(error.root_cause(), ReaderError::MalformedNumber(t) if t == "1e400"),
            "{error:?}"
        );
        let error = parse_for_test(":").expect_err("bare colon must refuse");
        assert!(
            matches!(error.root_cause(), ReaderError::EmptyKeyword(_)),
            "{error:?}"
        );
        assert_eq!(
            parse_for_test("::json/"),
            Ok(Sexp::Keyword(":json/".into(), None))
        );
    }

    #[test]
    fn test_read_vector() {
        assert_eq!(
            parse_for_test("[1 2 3]"),
            Ok(Sexp::Vector(
                vector![
                    Sexp::Integer(1, None),
                    Sexp::Integer(2, None),
                    Sexp::Integer(3, None),
                ],
                None
            ))
        );
    }

    #[test]
    fn test_read_map() {
        use im::hashmap;
        assert_eq!(
            parse_for_test("{:a 1 :b 2}"),
            Ok(Sexp::Map(
                hashmap! {
                    Sexp::Keyword("a".into(), None) => Sexp::Integer(1, None),
                    Sexp::Keyword("b".into(), None) => Sexp::Integer(2, None),
                },
                None
            ))
        );
    }

    #[test]
    fn test_deep_recursion() {
        let mut deep = String::new();
        for _ in 0..100 {
            deep.push_str("(");
        }
        deep.push_str("1");
        for _ in 0..100 {
            deep.push_str(")");
        }
        assert!(parse_for_test(&deep).is_ok());
    }

    #[test]
    fn test_quote_reader_macro() {
        assert_eq!(
            parse_for_test("'42"),
            Ok(Sexp::List(
                vector![Sexp::Symbol("quote".into(), None), Sexp::Integer(42, None),],
                None
            ))
        );
    }

    #[test]
    fn test_quote_list() {
        assert_eq!(
            parse_for_test("'(1 2 3)"),
            Ok(Sexp::List(
                vector![
                    Sexp::Symbol("quote".into(), None),
                    Sexp::List(
                        vector![
                            Sexp::Integer(1, None),
                            Sexp::Integer(2, None),
                            Sexp::Integer(3, None),
                        ],
                        None
                    ),
                ],
                None
            ))
        );
    }

    #[test]
    fn test_quote_nested() {
        assert_eq!(
            parse_for_test("''x"),
            Ok(Sexp::List(
                vector![
                    Sexp::Symbol("quote".into(), None),
                    Sexp::List(
                        vector![
                            Sexp::Symbol("quote".into(), None),
                            Sexp::Symbol("x".into(), None),
                        ],
                        None
                    ),
                ],
                None
            ))
        );
    }

    #[test]
    fn test_empty_input() {
        assert_eq!(parse_for_test(""), Ok(Sexp::Nil));
        assert_eq!(parse_for_test("   "), Ok(Sexp::Nil));
    }

    #[test]
    fn test_comment() {
        // `read` parses exactly one form and refuses trailing tokens, so
        // the input here is a comment between one symbol and end of
        // input. The comment must be consumed rather than surfaced as a
        // token. `read` strips spans, so the range check goes through
        // `read_with_source`, which is the path a real caller uses.
        let form = parse_for_test("a ; comment\n").expect("comment should be consumed");
        assert!(
            matches!(&form, Sexp::Symbol(name, _) if name == "a"),
            "got {form:?}"
        );

        let located = read_with_source("a ; comment\n", SourceId(3)).expect("located read");
        let span = located.span().expect("located form should carry a span");
        assert_eq!(
            span.end.0 - span.start.0,
            1,
            "symbol span must not include the comment"
        );
    }

    #[test]
    fn test_set_literal_is_the_hash_paren_reading() {
        // ADR-097 决定 7: `#(…)` is the one Set reading; the reader
        // expands it to the `(set …)` constructor call, the form the set
        // value type is built from.
        assert_eq!(
            parse_for_test("#(a b c)"),
            Ok(Sexp::List(
                vector![
                    Sexp::Symbol("set".into(), None),
                    Sexp::Symbol("a".into(), None),
                    Sexp::Symbol("b".into(), None),
                    Sexp::Symbol("c".into(), None),
                ],
                None
            ))
        );
    }

    #[test]
    fn test_object_construction_reading() {
        // ADR-097 决定 8: `#{Class :k v}` reads as the construction
        // syntax `(make-instance Class :k v)`; no class is looked up and
        // nothing is constructed at read time.
        assert_eq!(
            parse_for_test("#{Point :x 1 :y 2}"),
            Ok(Sexp::List(
                vector![
                    Sexp::Symbol("make-instance".into(), None),
                    Sexp::Symbol("Point".into(), None),
                    Sexp::Keyword("x".into(), None),
                    Sexp::Integer(1, None),
                    Sexp::Keyword("y".into(), None),
                    Sexp::Integer(2, None),
                ],
                None
            ))
        );
        // A class name alone is legal (zero initargs).
        assert_eq!(
            parse_for_test("#{Point}"),
            Ok(Sexp::List(
                vector![
                    Sexp::Symbol("make-instance".into(), None),
                    Sexp::Symbol("Point".into(), None),
                ],
                None
            ))
        );
        // A `/`-qualified class path stays a symbol.
        assert_eq!(
            parse_for_test("#{app/geometry/Point :x 1}"),
            Ok(Sexp::List(
                vector![
                    Sexp::Symbol("make-instance".into(), None),
                    Sexp::Symbol("app/geometry/Point".into(), None),
                    Sexp::Keyword("x".into(), None),
                    Sexp::Integer(1, None),
                ],
                None
            ))
        );
    }

    #[test]
    fn test_object_construction_shape_checks() {
        // ADR-097 决定 9: a missing class name, an odd number of forms, a
        // non-keyword key and a repeated key are reader-level refusals.
        // The retired `#{a b c}` set spelling lands here too: its first
        // element is a class name and `b` is not a keyword.
        for source in [
            "#{}",
            "#{:x 1}",
            "#{1 :x}",
            "#{a b c}",
            "#{Point :x}",
            "#{Point \"x\" 1}",
            "#{Point :x 1 :x 2}",
        ] {
            let error = parse_for_test(source).expect_err(source);
            assert!(
                error.to_string().contains("object construction"),
                "{source}: {error}"
            );
        }
    }

    #[test]
    fn test_quote_keeps_construction_syntax() {
        // ADR-097 决定 10: quote yields the construction syntax itself,
        // never an instance.
        assert_eq!(
            parse_for_test("'#{Point :x 1}"),
            Ok(Sexp::List(
                vector![
                    Sexp::Symbol("quote".into(), None),
                    Sexp::List(
                        vector![
                            Sexp::Symbol("make-instance".into(), None),
                            Sexp::Symbol("Point".into(), None),
                            Sexp::Keyword("x".into(), None),
                            Sexp::Integer(1, None),
                        ],
                        None
                    ),
                ],
                None
            ))
        );
    }

    #[test]
    fn test_set_and_construction_spans() {
        // The Set/construction node covers the whole dispatch lexeme, and
        // the class name keeps its own source span.
        let set = read_with_source("#(a b)", SourceId(1)).expect("set literal");
        let span = set.span().expect("set literal should carry a span");
        assert_eq!((span.start.0, span.end.0), (0, 6));

        let construct = read_with_source("#{Point :x 1}", SourceId(1)).expect("construction");
        let span = construct.span().expect("construction should carry a span");
        assert_eq!((span.start.0, span.end.0), (0, 13));
        let Sexp::List(items, _) = construct else {
            panic!("construction reads as a list");
        };
        let class_span = items
            .get(1)
            .and_then(Sexp::span)
            .expect("class name should carry its span");
        assert_eq!((class_span.start.0, class_span.end.0), (2, 7));
    }
}

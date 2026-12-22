//! ADR-080 — the reader-layer comment-attachment contract.
//!
//! A `;;` comment block written immediately above a form IS that form's
//! documentation. The rules below are the ADR-047 extraction semantics
//! lifted verbatim into the language contract: the same comments, the
//! same spelling, read by the language instead of by an extractor.
//! There is no new surface syntax and no repository migration.
//!
//! The attachment rules (ADR-080 §1):
//!
//! - A contiguous run of `;;` lines above a form is the form's block.
//! - A blank source line breaks the attachment: the block and the form
//!   must be adjacent.
//! - The form must start its own line: a trailing comment on a code
//!   line, and a form nested in another expression, never inherit the
//!   outer line's block.
//! - A block that starts at the top of the file is the *module* block;
//!   it never attaches to the first definition.
//! - A `;; ───` section separator resets the collected body: only the
//!   lines below the last separator belong to the form, and the
//!   separator itself is not part of the body.
//! - Only `;;` lines are documentation. The retired `doc:` spelling is
//!   stripped with no semantic difference left; a single `;` line and a
//!   `#| … |#` block comment never attach.
//! - The `#+DOC_FORMAT:` header is stripped from the body; on the
//!   block's first line it declares the block's format, and the file
//!   header declares the file default (Org when undeclared).

use crate::doc::{Doc, DocFormat};
use crate::error::EvalError;
use crate::span::{BytePos, SourceId, Span, line_starts_of};

/// One scanned documentation block.
pub struct DocBlock {
    /// The whole body: every attached line with its `;;` prefix and
    /// the format header stripped. Example blocks stay in the body —
    /// the tool layer extracts them (ADR-080 §6). This is the text a
    /// value carries.
    pub text: String,
    /// The body without its example blocks — the text a doc face
    /// prints.
    pub doc_text: String,
    /// The example blocks carved out of the body (indent ≥ 2).
    pub examples: Vec<Vec<String>>,
    /// Whether the block carried any documentation at all.
    pub has_doc_marker: bool,
    /// The format declared on the block's first line.
    pub format: Option<DocFormat>,
}

/// The `expected` half of the typed error for an unknown format value.
const DOC_FORMAT_EXPECTED: &str = "document format org or markdown";

/// The declared value of a `#+DOC_FORMAT:` header line, if this line is
/// one at all (`Some("rst")` for `;; #+DOC_FORMAT: rst`, `None` otherwise).
fn doc_format_header_value(content: &str) -> Option<&str> {
    content
        .trim_start()
        .strip_prefix("#+DOC_FORMAT:")
        .map(|rest| rest.trim())
}

/// A typed, positioned error for an unknown `#+DOC_FORMAT:` value.
fn unknown_doc_format_error(value: &str, span: Span) -> EvalError {
    EvalError::type_error(DOC_FORMAT_EXPECTED, format!("#+DOC_FORMAT: {value}")).with_span(span)
}

/// The 1-based source line's own span (trimmed end), for errors that must
/// point at the offending header line.
fn line_span(source: &str, source_id: SourceId, line_no: usize) -> Option<Span> {
    let starts = line_starts_of(source);
    let line_start = starts.get(line_no.checked_sub(1)?)?.0;
    let line_end = starts.get(line_no).map(|p| p.0).unwrap_or(source.len());
    let text = &source[line_start..line_end];
    let trimmed = text.trim_end();
    let col = (trimmed.len() - trimmed.trim_start().len()) + 1;
    Some(Span::new(
        source_id,
        BytePos(line_start + col - 1),
        BytePos(line_start + trimmed.len()),
        line_no,
        col,
    ))
}

/// Apply the content rules to one run of `;;` lines: strip the prefix,
/// drop the retired `doc:` spelling, drop the `#+DOC_FORMAT:` header
/// (recording a block-level override), and reset the collected body at
/// a `─` section separator.
///
/// `first_line_no` is the 1-based number of the run's first line, used
/// to point a typed format error at the offending line.
fn scan_lines(
    block: &[&str],
    source: &str,
    source_id: SourceId,
    first_line_no: usize,
    strict: bool,
    mut include: bool,
) -> Result<(Vec<String>, Option<DocFormat>), EvalError> {
    let mut lines: Vec<String> = Vec::new();
    let mut block_format: Option<DocFormat> = None;
    for (index, raw) in block.iter().enumerate() {
        let content = raw.trim_start().strip_prefix(";;").unwrap();
        let content = content.strip_prefix(' ').unwrap_or(content);
        // A section separator only groups: the body below the last
        // separator is the documentation, the separator itself is not
        // part of it.
        if content.trim_start().starts_with('─') {
            lines.clear();
            include = true;
            continue;
        }
        // ADR-047: `doc:` is a retired spelling of a plain `;;` line —
        // the prefix is stripped with no force-include difference left.
        let content = content
            .strip_prefix("doc:")
            .map(|doc| doc.strip_prefix(' ').unwrap_or(doc))
            .unwrap_or(content);
        if let Some(value) = doc_format_header_value(content) {
            let line_no = first_line_no + index;
            let format = match DocFormat::parse(value) {
                Some(format) => format,
                None if strict => {
                    return Err(unknown_doc_format_error(
                        value,
                        line_span(source, source_id, line_no).unwrap_or(Span::new(
                            source_id,
                            BytePos(0),
                            BytePos(0),
                            1,
                            1,
                        )),
                    ));
                }
                // The lenient face (definition-time attachment) keeps the
                // block and falls back to the declared default instead of
                // failing the definition; the describe face stays strict.
                None => continue,
            };
            if index == 0 && block_format.is_none() {
                block_format = Some(format);
            }
            continue;
        }
        if include {
            lines.push(content.to_string());
        }
    }
    Ok((lines, block_format))
}
/// The documentation block attached to the definition that starts at
/// `definition` — the ADR-047/ADR-080 attachment rules, strictly
/// applied (an unknown `#+DOC_FORMAT:` value is a typed error).
///
/// A definition that does not start its own line, and a block that
/// begins the file, attach nothing.
pub fn scan_block(
    source: &str,
    source_id: SourceId,
    definition: Span,
) -> Result<DocBlock, EvalError> {
    let prefix = &source[..definition.start.0.min(source.len())];
    let line_start = prefix.rfind('\n').map_or(0, |offset| offset + 1);
    // The form must start its line: a trailing comment on a code line
    // and a form nested in another expression never inherit the outer
    // line's block.
    if !prefix[line_start..].trim().is_empty() {
        return Ok(DocBlock {
            text: String::new(),
            doc_text: String::new(),
            examples: Vec::new(),
            has_doc_marker: false,
            format: None,
        });
    }
    // Walk back over the contiguous `;;` run above the definition. The
    // walk is backwards and stops at the first non-comment line, so the
    // cost is the block's size, not the file's.
    let mut block_start = line_start;
    let mut block_lines = 0usize;
    while block_start > 0 {
        let previous_end = block_start - 1;
        let previous_start = source[..previous_end].rfind('\n').map_or(0, |at| at + 1);
        if source[previous_start..previous_end]
            .trim_start()
            .starts_with(";;")
        {
            block_start = previous_start;
            block_lines += 1;
        } else {
            break;
        }
    }
    let block: Vec<&str> = source[block_start..line_start].lines().collect();
    // A block that starts at the top of the file is the module block: it
    // never attaches to the first definition — unless a section
    // separator inside it re-opens the body.
    let begins_file = block_start == 0;
    let first_line_no = definition.line.saturating_sub(block_lines);
    let (lines, format) = scan_lines(&block, source, source_id, first_line_no, true, !begins_file)?;
    let text = lines.join("\n");
    let examples = examples_in(&lines);
    let doc_text = doc_lines_of(&lines).join("\n");
    let has_doc_marker = !doc_text.trim().is_empty() || !examples.is_empty();
    Ok(DocBlock {
        text,
        doc_text,
        examples,
        has_doc_marker,
        format,
    })
}

/// The file header block: the contiguous `;;` run at the top of the
/// file. ADR-080: the file header block is the module's documentation.
pub fn scan_header_block(source: &str, source_id: SourceId) -> Result<Option<DocBlock>, EvalError> {
    let mut block: Vec<&str> = Vec::new();
    for line in source.lines() {
        if !line.trim_start().starts_with(";;") {
            break;
        }
        block.push(line);
    }
    if block.is_empty() {
        return Ok(None);
    }
    let (lines, format) = scan_lines(&block, source, source_id, 1, true, true)?;
    let text = lines.join("\n");
    let examples = examples_in(&lines);
    let doc_text = doc_lines_of(&lines).join("\n");
    if doc_text.trim().is_empty() && examples.is_empty() {
        return Ok(None);
    }
    Ok(Some(DocBlock {
        text,
        doc_text,
        examples,
        has_doc_marker: true,
        format,
    }))
}

/// The file-level `#+DOC_FORMAT:` default declared in the module
/// comment (the contiguous `;;` block at the top of the file). `None` =
/// default Org. Unknown values are a typed error at the offending line.
pub fn file_doc_format(source: &str, source_id: SourceId) -> Result<Option<DocFormat>, EvalError> {
    let mut declared: Option<DocFormat> = None;
    for (line_index, line) in source.lines().enumerate() {
        let line_no = line_index + 1;
        if !line.trim_start().starts_with(";;") {
            break;
        }
        let content = line.trim_start().strip_prefix(";;").unwrap();
        let content = content.strip_prefix(' ').unwrap_or(content);
        if let Some(value) = doc_format_header_value(content) {
            let format = DocFormat::parse(value).ok_or_else(|| {
                unknown_doc_format_error(
                    value,
                    line_span(source, source_id, line_no).expect("scanned lines are source lines"),
                )
            })?;
            if declared.is_none() {
                declared = Some(format);
            }
        }
    }
    Ok(declared)
}

/// The documentation attached to the form that starts at `span`.
///
/// Lenient face: an unknown `#+DOC_FORMAT:` value keeps the block and
/// falls back to the declared default instead of failing the
/// definition. The strict face (the describe service) still raises the
/// typed error.
pub fn attach(source: &str, source_id: SourceId, span: Span) -> Option<Doc> {
    let block = scan_block(source, source_id, span).ok()?;
    if !block.has_doc_marker {
        return None;
    }
    let format = block
        .format
        .or_else(|| file_doc_format(source, source_id).ok().flatten())
        .unwrap_or(DocFormat::Org);
    Some(Doc::new(block.text, format))
}

/// The documentation attached to the form at `span`, read from the
/// registered source the form came from.
///
/// This is the reader's attachment contract in the form the evaluator
/// needs it: the rules live here, the source text comes from the
/// engine's source map, and the answer is a plain doc payload.
pub fn attached(engine: &dyn crate::context::EvalEngine, span: Option<Span>) -> Option<Doc> {
    let span = span?;
    engine.source_map().with_source(span.source_id, |source| {
        attach(source, span.source_id, span)
    })?
}

/// The documentation of the definition that contains `offset` in
/// `source` — the compiled-artifact face (ADR-080).
///
/// A compiled artifact knows its function's source position but not the
/// extent of the definition it came from, so the enclosing form is
/// looked up in the source text. This is the post-hoc fallback ADR-080
/// keeps for artifacts that predate the value-borne documentation.
pub fn doc_at(
    source: &str,
    source_id: SourceId,
    forms: &[crate::sexp::Sexp],
    offset: usize,
) -> Option<Doc> {
    let mut best: Option<Span> = None;
    for form in forms {
        enclosing_span(form, offset, &mut best);
    }
    attach(source, source_id, best?)
}

/// The smallest form whose span contains `offset`.
fn enclosing_span(sexp: &crate::sexp::Sexp, offset: usize, best: &mut Option<Span>) {
    use crate::sexp::Sexp;
    match sexp {
        Sexp::List(items, span) | Sexp::Vector(items, span) => {
            if let Some(span) = span
                && span.start.0 < offset
                && offset < span.end.0
                && best.is_none_or(|current| {
                    span.end.0 - span.start.0 < current.end.0 - current.start.0
                })
            {
                *best = Some(*span);
            }
            for item in items.iter() {
                enclosing_span(item, offset, best);
            }
        }
        Sexp::Dotted(items, tail, _) => {
            for item in items.iter() {
                enclosing_span(item, offset, best);
            }
            enclosing_span(tail, offset, best);
        }
        Sexp::Set(items, _) => {
            for item in items.iter() {
                enclosing_span(item, offset, best);
            }
        }
        Sexp::Map(entries, _) => {
            for (key, value) in entries.iter() {
                enclosing_span(key, offset, best);
                enclosing_span(value, offset, best);
            }
        }
        _ => {}
    }
}

/// The byte offset of a 1-based (line, column) position.
pub fn byte_offset(source: &str, line: usize, col: usize) -> Option<usize> {
    let starts = line_starts_of(source);
    let line_start = starts.get(line.checked_sub(1)?)?.0;
    Some(line_start + col.saturating_sub(1))
}

/// The module's documentation, read from the registered source: the
/// block attached to the module form, or — when the module form
/// carries none — the file header block.
pub fn attached_module(engine: &dyn crate::context::EvalEngine, span: Option<Span>) -> Option<Doc> {
    let span = span?;
    engine.source_map().with_source(span.source_id, |source| {
        attach_module(source, span.source_id, Some(span))
    })?
}

/// The module's documentation: the block attached to the module form, or
/// — when the module form carries none — the file header block.
pub fn attach_module(source: &str, source_id: SourceId, span: Option<Span>) -> Option<Doc> {
    if let Some(span) = span
        && let Some(doc) = attach(source, source_id, span)
    {
        return Some(doc);
    }
    let header = scan_header_block(source, source_id).ok().flatten()?;
    let format = header
        .format
        .or_else(|| file_doc_format(source, source_id).ok().flatten())
        .unwrap_or(DocFormat::Org);
    Some(Doc::new(header.text, format))
}

/// The body lines that are not part of an example block.
fn doc_lines_of(lines: &[String]) -> Vec<String> {
    lines
        .iter()
        .filter(|line| {
            let indent = line.len() - line.trim_start().len();
            !(indent >= 2 && !line.trim().is_empty())
        })
        .cloned()
        .collect()
}

/// Split a body into its text and its example blocks (ADR-047
/// §examples). A run of lines indented by at least two columns is an
/// example block; everything else is body text.
pub fn doc_and_examples(lines: Vec<String>) -> (String, Vec<Vec<String>>) {
    let examples = examples_in(&lines);
    (doc_lines_of(&lines).join("\n"), examples)
}

/// Split a carried body into its text and its example blocks. The
/// describe face uses it to keep the "doc" and "examples" keys in the
/// same shape as the source-backed path.
pub fn split_body(text: &str) -> (String, Vec<Vec<String>>) {
    doc_and_examples(text.lines().map(str::to_string).collect())
}

/// The example blocks inside a body: a run of lines indented by at
/// least two columns (ADR-047 §examples).
fn examples_in(lines: &[String]) -> Vec<Vec<String>> {
    let mut doc_lines: Vec<String> = Vec::new();
    let mut examples: Vec<Vec<String>> = Vec::new();
    let mut pending: Vec<String> = Vec::new();
    for content in lines {
        let indent = content.len() - content.trim_start().len();
        if indent >= 2 && !content.trim().is_empty() {
            pending.push(content.clone());
        } else {
            if !pending.is_empty() {
                examples.push(std::mem::take(&mut pending));
            }
            doc_lines.push(content.clone());
        }
    }
    if !pending.is_empty() {
        examples.push(pending);
    }
    examples
}

/// Join an example block, dedenting by its minimum indentation so nested
/// code keeps its shape.
pub fn dedent(lines: &[String]) -> String {
    let min_indent = lines
        .iter()
        .map(|line| line.len() - line.trim_start().len())
        .min()
        .unwrap_or(0);
    lines
        .iter()
        .map(|line| line[min_indent.min(line.len())..].to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

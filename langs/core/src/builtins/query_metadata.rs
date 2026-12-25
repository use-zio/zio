//! Read-only metadata extraction for the query service (ZIO-004).
//!
//! `describe_value` renders one runtime value's callable shape without
//! executing the target, expanding macros, loading modules, invoking
//! getters/printers, or touching source I/O. Documentation is read from
//! the original registered source *passively* with the Rust reader
//! (`reader::reader::read_program_with_source`) — never through the
//! installed `zi-read`, `eval`, or macro expansion — so a query stays
//! inert even when the Zi reader is poisoned or a module was only
//! wire-restored. Source identity is span containment against the actual
//! value's own registration, never a filename's newest revision.

use crate::bytecode::Closure;
use crate::context::EvalEngine;
use crate::error::EvalError;
use crate::im::{HashMap, Vector};
use crate::sexp::Sexp;
use crate::span::{SourceFile, SourceId, Span, line_starts_of};
use crate::value::{NativeFn, Value, ZosInstance};
use crate::zos::gf::GFObject;
use crate::zos::object::ZosObject;
use std::sync::Arc;

fn keyword(name: &str) -> Value {
    Value::Keyword(name.into())
}

/// The description keys owned by this module. Every description must
/// carry all of them (values differ only).
const KEYS: [&str; 9] = [
    "kind",
    "origin",
    "params",
    "rest",
    "doc",
    "documentation",
    "doc-format",
    "source",
    "examples",
];

/// Explicitly unknown callable shape: never a zero-arity claim.
fn unknown_shape() -> HashMap<Value, Value> {
    let mut map = HashMap::new();
    for key in KEYS {
        map.insert(keyword(key), Value::Nil);
    }
    map.insert(keyword("kind"), keyword("value"));
    map.insert(keyword("origin"), keyword("unknown"));
    map.insert(keyword("documentation"), keyword("unknown"));
    map.insert(keyword("examples"), Value::Vector(Arc::new(Vector::new())));
    map
}

/// All keys present with concrete non-nil values (callable basics).
fn shape_with(kind: &str, params: &Vector<String>, rest: &Option<String>) -> HashMap<Value, Value> {
    let mut map = HashMap::new();
    map.insert(keyword("kind"), keyword(kind));
    map.insert(keyword("origin"), keyword("source"));
    map.insert(
        keyword("params"),
        Value::Vector(Arc::new(
            params
                .iter()
                .map(|p| Value::String((p.clone()).into()))
                .collect(),
        )),
    );
    map.insert(
        keyword("rest"),
        rest.clone()
            .map(|s| Value::String(s.into()))
            .unwrap_or(Value::Nil),
    );
    map
}

/// Render a value's callable shape for the query service. Fails typed
/// when a `#+DOC_FORMAT:` header declares an unknown format (ADR-047:
/// the format is declared, never guessed).
pub(super) fn describe_value(
    value: &Value,
    engine: &dyn EvalEngine,
) -> Result<HashMap<Value, Value>, EvalError> {
    match value {
        Value::Function(function) => {
            let mut map = shape_with("function", &function.params, &function.rest_param);
            let info = match &function.compiled {
                Some(closure) => compiled_source(closure, engine),
                // The recorded definition site is the primary anchor: a
                // macro-expanded definition (`defun` →
                // `(def (function name) …)`) has no span of its own, so
                // re-anchoring on the body finds nothing. The body span
                // stays the fallback for a value built without a
                // definition site.
                None => definition_site_source(function.definition_site.borrow().as_ref(), engine)
                    .or_else(|| ast_source(&function.body, engine, None)),
            };
            let carried = function.doc.borrow().clone();
            fill_docs(&mut map, info, carried.as_ref())?;
            Ok(map)
        }
        Value::Macro(mac) => {
            let mut map = shape_with("macro", &mac.params, &mac.rest_param);
            let info = match &mac.compiled {
                Some(closure) => compiled_source(closure, engine),
                None => ast_source(&mac.body, engine, Some(&mac.name)),
            };
            let carried = mac.doc.borrow().clone();
            fill_docs(&mut map, info, carried.as_ref())?;
            Ok(map)
        }
        Value::NativeFunction(native) => Ok(native_metadata(native)),
        Value::Object(object) => Ok(object_metadata(object.inner())),
        // Plain values are not callable: the shape stays explicitly
        // unknown and the value itself never enters the description.
        _ => Ok(unknown_shape()),
    }
}

// ── Native functions ──────────────────────────────────────────────

fn native_metadata(native: &NativeFn) -> HashMap<Value, Value> {
    let mut map = HashMap::new();
    map.insert(keyword("kind"), keyword("native"));
    map.insert(keyword("origin"), keyword("native"));
    map.insert(keyword("source"), Value::Nil);
    // Native docs are Rust string literals, not Org/Markdown source: the
    // body format is explicitly unknown, never asserted.
    map.insert(keyword("doc-format"), Value::Nil);
    match native.metadata() {
        Some(meta) => {
            // Category is optional: the "" sentinel means the registration
            // site declared none, and the field stays absent rather than
            // pretending to be tagged.
            if !meta.category.is_empty() {
                map.insert(
                    keyword("category"),
                    Value::String((meta.category.to_string()).into()),
                );
            }
            map.insert(
                keyword("params"),
                Value::Vector(Arc::new(
                    meta.params
                        .iter()
                        .map(|p| Value::String(((*p).to_string()).into()))
                        .collect(),
                )),
            );
            map.insert(
                keyword("rest"),
                meta.rest
                    .map(|r| Value::String((r.to_string()).into()))
                    .unwrap_or(Value::Nil),
            );
            let (doc_text, examples) = crate::reader::doc::doc_and_examples(
                meta.doc.lines().map(str::to_string).collect(),
            );
            if doc_text.trim().is_empty() {
                map.insert(keyword("doc"), Value::Nil);
                map.insert(keyword("documentation"), keyword("missing"));
            } else {
                map.insert(
                    keyword("doc"),
                    Value::String((doc_text.trim_end().to_string()).into()),
                );
                map.insert(keyword("documentation"), keyword("available"));
            }
            map.insert(
                keyword("examples"),
                Value::Vector(Arc::new(
                    examples
                        .iter()
                        .map(|block| example_map(block, Value::Nil))
                        .collect(),
                )),
            );
        }
        None => {
            map.insert(keyword("params"), Value::Nil);
            map.insert(keyword("rest"), Value::Nil);
            map.insert(keyword("doc"), Value::Nil);
            map.insert(keyword("documentation"), keyword("unknown"));
            map.insert(keyword("examples"), Value::Vector(Arc::new(Vector::new())));
        }
    }
    map
}

// ── ZOS objects (passive downcasts, no printers) ──────────────────

fn object_metadata(object: &dyn ZosObject) -> HashMap<Value, Value> {
    let mut map = unknown_shape();
    let (kind, origin) = if object.as_any().downcast_ref::<GFObject>().is_some() {
        ("generic-function", "zos")
    } else if object.as_any().downcast_ref::<ZosInstance>().is_some_and(|instance| {
        // ADR-068: the class object carries its own marker flag, so the
        // kind does not depend on the exact flag word.
        instance
            .header
            .flags
            .contains(crate::zos::object::ObjectFlags::CLASS_OBJECT)
            && matches!(instance.slots.borrow().get("__class_name__"), Some(Value::Symbol(name)) if name == &instance.header.class.name)
    }) {
        ("class", "zos")
    } else {
        ("value", "zos")
    };
    map.insert(keyword("kind"), keyword(kind));
    map.insert(keyword("origin"), keyword(origin));
    // ADR-080: the generic-function and class faces carry the same doc
    // fields as the function and macro faces — the value's own
    // documentation first, the source-backed extraction as the
    // fallback.
    if let Some(gf) = crate::zos::gf::gf_shared(object) {
        let carried = gf.doc.borrow().clone();
        fill_object_doc(&mut map, carried.as_ref());
        let mut methods = Vec::new();
        for method in gf.methods() {
            let carried = method.doc.borrow().clone();
            let mut entry = HashMap::new();
            fill_object_doc(&mut entry, carried.as_ref());
            entry.insert(
                keyword("qualifier"),
                keyword(match method.qualifier {
                    crate::zos::gf::MethodQualifier::Primary => "primary",
                    crate::zos::gf::MethodQualifier::Before => "before",
                    crate::zos::gf::MethodQualifier::After => "after",
                    crate::zos::gf::MethodQualifier::Around => "around",
                }),
            );
            methods.push(Value::Map(std::sync::Arc::new(entry)));
        }
        map.insert(
            keyword("methods"),
            Value::Vector(Arc::new(Vector::from_iter(methods))),
        );
    } else if let Some(instance) = object.as_any().downcast_ref::<ZosInstance>() {
        let carried = instance.header.class.doc.borrow().clone();
        fill_object_doc(&mut map, carried.as_ref());
        let mut slots = Vec::new();
        for slot in &instance.header.class.slots {
            let carried = slot.doc.borrow().clone();
            let mut entry = HashMap::new();
            entry.insert(keyword("name"), Value::String((slot.name.clone()).into()));
            fill_object_doc(&mut entry, carried.as_ref());
            slots.push(Value::Map(std::sync::Arc::new(entry)));
        }
        map.insert(
            keyword("slots"),
            Value::Vector(Arc::new(Vector::from_iter(slots))),
        );
    }
    map
}

/// Fill the doc fields of a described value from the documentation the
/// value itself carries (ADR-080).
///
/// A value that carries no documentation keeps the unknown shape: the
/// doc was never set, which is not the same fact as "the doc was
/// stripped" (`:missing`).
fn fill_object_doc(map: &mut HashMap<Value, Value>, carried: Option<&crate::doc::Doc>) {
    let Some(doc) = carried else {
        return;
    };
    let (doc_text, examples) = crate::reader::doc::split_body(doc.as_str());
    map.insert(
        keyword("doc-format"),
        doc.format.keyword().map(keyword).unwrap_or(Value::Nil),
    );
    // The summary convention (ADR-080 §4): the first non-empty line of
    // the body is the summary. A convention, not a parse.
    map.insert(
        keyword("summary"),
        Value::String((doc.summary().to_string()).into()),
    );
    if doc.as_str().trim().is_empty() {
        // The documentation was stripped from an artifact (ADR-080
        // `--strip-doc`): the slot survived, the text did not.
        map.insert(keyword("documentation"), keyword("missing"));
        map.insert(keyword("doc"), Value::Nil);
    } else {
        map.insert(keyword("documentation"), keyword("available"));
        map.insert(
            keyword("doc"),
            Value::String((doc_text.trim_end().to_string()).into()),
        );
    }
    map.insert(
        keyword("examples"),
        Value::Vector(Arc::new(
            examples
                .iter()
                .map(|block| example_map(block, Value::Nil))
                .collect(),
        )),
    );
}

// ── Source-backed documentation ───────────────────────────────────

/// One resolved source location for a callable: the registered file, its
/// revision identity, and the enclosing definition's own span.
struct SourceInfo {
    file: SourceFile,
    revision: usize,
    definition: Span,
}

/// Locate a callable's source from a compiled closure, using only the
/// artifact's own registered revision (exact map identity) and its debug
/// table. Never decodes spans, never runs the installed Zi reader.
fn compiled_source(closure: &Closure, engine: &dyn EvalEngine) -> Option<SourceInfo> {
    let module = &closure.module;
    let revision = module.source_revision(engine.source_map())?;
    let file = engine.source_map().get(SourceId(revision))?;
    // Only trust the artifact's own registration: a same-name redefinition
    // must never leak its text into this artifact's docs.
    if file.source != module.source_text()? {
        return None;
    }
    let anchor = compiled_anchor(closure, &file)?;
    let name_hint = module
        .functions
        .get(closure.fn_index)
        .and_then(|record| record.name.clone());
    let definition = find_definition(&file, anchor, name_hint.as_deref())?;
    Some(SourceInfo {
        file,
        revision,
        definition,
    })
}

/// Convert the first real `(line, col)` debug entry of a compiled
/// function into a byte anchor into `file.source`. The debug positions
/// come from the compiler's own span table, so the anchor only needs to
/// land inside the definition's span (containment is the identity).
fn compiled_anchor(closure: &Closure, file: &SourceFile) -> Option<usize> {
    let (line, col) = closure
        .module
        .functions
        .get(closure.fn_index)?
        .debug
        .iter()
        .find_map(|entry| *entry)?;
    byte_from_line_col(&file.source, line, col)
}

fn byte_from_line_col(source: &str, line: usize, col: usize) -> Option<usize> {
    if line == 0 {
        return None;
    }
    let starts = line_starts_of(source);
    let line_start = starts.get(line - 1)?.0;
    let line_end = starts
        .get(line)
        .map(|offset| offset.0)
        .unwrap_or(source.len());
    // Clamp the column to the line's own byte length; a debug entry may
    // point past the final line when the body is the file's last form.
    let col = col.clamp(1, line_end.saturating_sub(line_start).max(1));
    Some(line_start + col - 1)
}

/// Locate a callable's source from its recorded DEFINITION SITE.
///
/// The definition site is the span of the `def` form the value was
/// created at. It is the primary anchor because a macro-expanded
/// definition (`defun` → `(def (function name) …)`) carries no span of
/// its own — the expansion is built from quoted data — so the body
/// span cannot be re-anchored onto the source form.
///
/// The anchor is the definition site's own START, which is the head of
/// the `defun`/`defmacro` form in the source text. The containment test
/// is inclusive at that boundary: the anchor sits ON the definition's
/// first byte, not inside it.
fn definition_site_source(
    site: Option<&crate::span::Span>,
    engine: &dyn EvalEngine,
) -> Option<SourceInfo> {
    let site = site?;
    let file = engine.source_map().get(site.source_id)?;
    let revision = site.source_id.0;
    let definition = find_definition_at(&file, site.start.0, None)?;
    Some(SourceInfo {
        file,
        revision,
        definition,
    })
}

/// Locate a callable's source from its AST body span. The span carries
/// the exact registration the value was created under, so a saved alias
/// keeps its original revision across redefinition of the same file.
fn ast_source(body: &Sexp, engine: &dyn EvalEngine, name_hint: Option<&str>) -> Option<SourceInfo> {
    let anchor_span = first_real_span(body)?;
    let file = engine.source_map().get(anchor_span.source_id)?;
    let revision = anchor_span.source_id.0;
    let definition = find_definition(&file, anchor_span.start.0, name_hint)?;
    Some(SourceInfo {
        file,
        revision,
        definition,
    })
}

/// The first span that is genuinely from source, descending a synthetic
/// `do` wrapper (multi-form bodies build `(do ...)` with no span of their
/// own). Nil/Boolean nodes have no span: never guessed.
fn first_real_span(sexp: &Sexp) -> Option<Span> {
    match sexp {
        Sexp::Nil | Sexp::Boolean(_) => None,
        Sexp::List(items, span) => (*span).or_else(|| items.iter().find_map(first_real_span)),
        _ => sexp.span(),
    }
}

/// Find the smallest enclosing `defun`/`defmacro`/`fn` definition whose
/// span contains `anchor`, preferring a candidate whose defined name
/// matches `name_hint` (compiled records carry their source-level name).
fn find_definition(file: &SourceFile, anchor: usize, name_hint: Option<&str>) -> Option<Span> {
    find_definition_within(file, anchor, name_hint, contains)
}

/// The inclusive-boundary variant: for an anchor that sits ON a
/// definition's own first byte rather than strictly inside it.
fn find_definition_at(file: &SourceFile, anchor: usize, name_hint: Option<&str>) -> Option<Span> {
    find_definition_within(file, anchor, name_hint, covers)
}

/// The shared selection: the smallest enclosing definition that covers
/// `anchor` under `within`, preferring a name-matching candidate.
fn find_definition_within(
    file: &SourceFile,
    anchor: usize,
    name_hint: Option<&str>,
    within: fn(Span, usize) -> bool,
) -> Option<Span> {
    let forms = crate::reader::reader::read_program_with_source(&file.source, file.id).ok()?;
    let mut candidates: Vec<(Span, Option<String>)> = Vec::new();
    for form in &forms {
        collect_definitions(form, &mut candidates);
    }

    if let Some(hint) = name_hint
        && let Some(best) = candidates
            .iter()
            .filter(|(span, name)| name.as_deref() == Some(hint) && within(*span, anchor))
            .min_by_key(|(span, _)| span.end.0 - span.start.0)
    {
        return Some(best.0);
    }
    candidates
        .iter()
        .filter(|(span, _)| within(*span, anchor))
        .min_by_key(|(span, _)| span.end.0 - span.start.0)
        .map(|(span, _)| *span)
}

fn contains(span: Span, offset: usize) -> bool {
    span.start.0 < offset && offset < span.end.0
}

/// Containment with the start boundary included.
fn covers(span: Span, offset: usize) -> bool {
    span.start.0 <= offset && offset < span.end.0
}

fn collect_definitions(sexp: &Sexp, out: &mut Vec<(Span, Option<String>)>) {
    match sexp {
        Sexp::List(items, span) => {
            if let Some(span) = span
                && let Some(name) = definition_name(sexp)
            {
                out.push((*span, name));
            }
            for item in items.iter() {
                collect_definitions(item, out);
            }
        }
        Sexp::Vector(items, _) | Sexp::Set(items, _) => {
            for item in items.iter() {
                collect_definitions(item, out);
            }
        }
        Sexp::Map(entries, _) => {
            for (key, value) in entries.iter() {
                collect_definitions(key, out);
                collect_definitions(value, out);
            }
        }
        _ => {}
    }
}

/// The defined name of a `defun`/`defmacro` form; anonymous `fn` has none.
/// ADR-096 S2 retired `defn`; `defun` is the only named function form.
fn definition_name(sexp: &Sexp) -> Option<Option<String>> {
    let Sexp::List(items, _) = sexp else {
        return None;
    };
    let Sexp::Symbol(head, _) = items.get(0)? else {
        return None;
    };
    match head.as_str() {
        "defun" | "defmacro" => match items.get(1) {
            Some(Sexp::Symbol(name, _)) => Some(Some(name.clone())),
            _ => Some(None),
        },
        "fn" => Some(None),
        _ => None,
    }
}

// ── Doc blocks and examples ───────────────────────────────────────

/// The source-backed documentation path (ADR-047), now the *fallback*:
/// the primary source is the documentation a value carries (ADR-080).
/// The attachment rules live in the reader layer
/// ([`crate::reader::doc`]) — one implementation, so the fallback and
/// the attachment can never drift apart.
///
/// Join an example block, dedenting by its minimum indentation so nested
/// code keeps its shape.
fn example_map(block: &[String], source: Value) -> Value {
    let mut map = HashMap::new();
    map.insert(
        keyword("text"),
        Value::String((crate::reader::doc::dedent(block)).into()),
    );
    map.insert(keyword("source"), source);
    Value::Map(std::sync::Arc::new(map))
}

fn fill_source_docs(
    map: &mut HashMap<Value, Value>,
    info: Option<SourceInfo>,
) -> Result<(), EvalError> {
    let Some(info) = info else {
        map.insert(keyword("doc"), Value::Nil);
        map.insert(keyword("documentation"), keyword("unknown"));
        map.insert(keyword("doc-format"), Value::Nil);
        map.insert(keyword("source"), Value::Nil);
        map.insert(keyword("examples"), Value::Vector(Arc::new(Vector::new())));
        return Ok(());
    };

    let source_value = source_value(&info);

    let block = crate::reader::doc::scan_block(&info.file.source, info.file.id, info.definition)?;
    // Body format (ADR-047): a block header wins over the file default,
    // which itself defaults to Org.
    let doc_format = block
        .format
        .or(crate::reader::doc::file_doc_format(
            &info.file.source,
            info.file.id,
        )?)
        .unwrap_or(crate::doc::DocFormat::Org);
    map.insert(
        keyword("doc-format"),
        doc_format.keyword().map(keyword).unwrap_or(Value::Nil),
    );
    if block.has_doc_marker {
        map.insert(keyword("documentation"), keyword("available"));
        map.insert(
            keyword("doc"),
            if block.doc_text.trim().is_empty() {
                Value::Nil
            } else {
                Value::String((block.doc_text.trim_end().to_string()).into())
            },
        );
    } else {
        map.insert(keyword("documentation"), keyword("missing"));
        map.insert(keyword("doc"), Value::Nil);
    }
    map.insert(
        keyword("examples"),
        Value::Vector(Arc::new(
            block
                .examples
                .iter()
                .map(|block| example_map(block, source_value.clone()))
                .collect(),
        )),
    );
    map.insert(keyword("source"), source_value);
    Ok(())
}

/// The source location map of a described value.
fn source_value(info: &SourceInfo) -> Value {
    let mut source_map = HashMap::new();
    source_map.insert(
        keyword("name"),
        Value::String((info.file.name.clone()).into()),
    );
    source_map.insert(keyword("revision"), Value::Integer(info.revision as i64));
    source_map.insert(
        keyword("start"),
        Value::Integer(info.definition.start.0 as i64),
    );
    source_map.insert(keyword("end"), Value::Integer(info.definition.end.0 as i64));
    source_map.insert(keyword("line"), Value::Integer(info.definition.line as i64));
    source_map.insert(
        keyword("column"),
        Value::Integer(info.definition.col as i64),
    );
    Value::Map(std::sync::Arc::new(source_map))
}

/// Fill the doc fields of a described value.
///
/// ADR-080: the documentation a value carries is the *primary* source —
/// the query no longer needs the source text in reach. The
/// source-backed extraction stays as the fallback for values that carry
/// none (an older artifact, a value built by the instruction runtime).
fn fill_docs(
    map: &mut HashMap<Value, Value>,
    info: Option<SourceInfo>,
    carried: Option<&crate::doc::Doc>,
) -> Result<(), EvalError> {
    let Some(doc) = carried else {
        return fill_source_docs(map, info);
    };
    let source = match &info {
        Some(info) => source_value(info),
        None => Value::Nil,
    };
    let (doc_text, examples) = crate::reader::doc::split_body(doc.as_str());
    map.insert(
        keyword("doc-format"),
        doc.format.keyword().map(keyword).unwrap_or(Value::Nil),
    );
    // The summary convention (ADR-080 §4): the first non-empty line of
    // the body is the summary. A convention, not a parse.
    map.insert(
        keyword("summary"),
        Value::String((doc.summary().to_string()).into()),
    );
    if doc.as_str().trim().is_empty() {
        // The documentation was stripped from an artifact (ADR-080
        // `--strip-doc`): the slot survived, the text did not. `:missing`
        // says exactly that, and is not `:unknown`.
        map.insert(keyword("documentation"), keyword("missing"));
        map.insert(keyword("doc"), Value::Nil);
    } else {
        map.insert(keyword("documentation"), keyword("available"));
        map.insert(
            keyword("doc"),
            Value::String((doc_text.trim_end().to_string()).into()),
        );
    }
    map.insert(
        keyword("examples"),
        Value::Vector(Arc::new(
            examples
                .iter()
                .map(|block| example_map(block, source.clone()))
                .collect(),
        )),
    );
    map.insert(keyword("source"), source);
    Ok(())
}

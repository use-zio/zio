//! ADR-089 轨道A / ADR-090 §2.1: the compile-time lexical syntax frame.
//!
//! `with-syntax` assembles tag expanders for exactly the body being
//! compiled. The frames here are compile-time state only: the compiler
//! opens a frame when it compiles the stdlib `with-syntax` macro's
//! internal expansion (`zio--syntax-frame`), fills it with the specs'
//! handler functions, compiles the body with the frame active — every
//! raw foreign block in the body expands by calling its tag's handler at
//! compile time with the block's own `(tag params body)` data — and pops
//! the frame when the body is compiled. Nothing is written to the root
//! env, to any module, or to any global table: a handler cannot outlive
//! the form that assembled it, nesting shadows outward-in, and a raw
//! block whose tag has no assembled handler is a typed compile-time
//! diagnostic pointing at the block's own span.
//!
//! The stack is thread-local because a context compiles on one thread,
//! matching the interpreter's `HandleScope` discipline. [`FormGuard`]
//! scopes the stack to one top-level form compilation: an error escaping
//! between frame open and close truncates back to the entry depth on
//! drop, so a context that survives a failed compile (a REPL) never sees
//! a dead frame.

use std::cell::RefCell;

use crate::error::EvalError;
use crate::syntax::{NodeKind, SyntaxNode};
use crate::value::Value;

type Frame = Vec<(String, Value)>;

thread_local! {
    static FRAMES: RefCell<Vec<Frame>> = const { RefCell::new(Vec::new()) };
}

/// RAII scope for one top-level form compilation: whatever frames a
/// failed compile leaves behind are truncated on drop.
pub(crate) struct FormGuard {
    depth: usize,
}

impl FormGuard {
    pub(crate) fn enter() -> Self {
        Self {
            depth: FRAMES.with(|frames| frames.borrow().len()),
        }
    }
}

impl Drop for FormGuard {
    fn drop(&mut self) {
        FRAMES.with(|frames| frames.borrow_mut().truncate(self.depth));
    }
}

/// RAII scope for one independent frontend call (`call_frontend`):
/// tag resolution is limited to frames opened *by the assembling unit
/// itself*. A handler that compiles another module on the same thread
/// (a `require`, a nested `compile_source`) enters its own frontend
/// base above the assembling frame and therefore inherits none of its
/// tags — lexically foreign assembly never leaks into a nested unit
/// (ADR-090 §2.1 局部作用域隔离).
pub(crate) struct FrontendBase;

impl FrontendBase {
    pub(crate) fn enter() -> Self {
        let base = FRAMES.with(|frames| frames.borrow().len());
        BASES.with(|bases| bases.borrow_mut().push(base));
        Self
    }

    /// True while a frontend call (reader/compiler/macro-expansion) is
    /// executing on this thread. Pause checks on the VM dispatch loop
    /// skip frontend-internal macro executions so an always-due pause
    /// captures the user program, not reader/compiler internals.
    pub(crate) fn is_active() -> bool {
        BASES.with(|bases| !bases.borrow().is_empty())
    }
}

impl Drop for FrontendBase {
    fn drop(&mut self) {
        BASES.with(|bases| {
            bases.borrow_mut().pop();
        });
    }
}

thread_local! {
    /// The frame base of every active frontend call, innermost last.
    static BASES: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
}

/// The innermost frontend call's frame base: frames at or below it
/// belong to outer (or finished) units and are invisible to tag
/// resolution.
fn resolve_base() -> usize {
    BASES.with(|bases| bases.borrow().last().copied().unwrap_or(0))
}

/// `(compiler/syntax-frame-begin)` — open one lexical syntax frame.
pub(crate) fn frame_begin(args: &[Value]) -> Result<Value, EvalError> {
    if !args.is_empty() {
        return Err(EvalError::wrong_arg_count(0, args.len()));
    }
    FRAMES.with(|frames| frames.borrow_mut().push(Vec::new()));
    Ok(Value::Nil)
}

/// `(compiler/syntax-frame-end)` — close the innermost frame.
pub(crate) fn frame_end(args: &[Value]) -> Result<Value, EvalError> {
    if !args.is_empty() {
        return Err(EvalError::wrong_arg_count(0, args.len()));
    }
    match current_frame_index() {
        // Only a frame of the current frontend call may close: a nested
        // compile running under an open outer frame pops its own frame,
        // never the assembling unit's.
        None => Err(EvalError::custom(
            "syntax frame underflow: with-syntax frame already closed",
        )),
        Some(_) => {
            FRAMES.with(|frames| {
                frames.borrow_mut().pop();
            });
            Ok(Value::Nil)
        }
    }
}

/// The innermost frame's index when it belongs to the current frontend
/// call: `None` when this unit has no assembling frame of its own. A
/// handler that compiles another module on the same thread must never
/// install into, or close, an outer unit's frame through this seam.
fn current_frame_index() -> Option<usize> {
    FRAMES.with(|frames| {
        let frames = frames.borrow();
        let base = resolve_base();
        (frames.len() > base).then(|| frames.len() - 1)
    })
}

/// `(compiler/install-tag-handler tag artifact)` — bind the compiled
/// handler function for `tag` into the innermost frame. The handler is
/// an ordinary function value; it never enters any environment slot, so
/// the assembly is reachable only through this frame.
pub(crate) fn install_tag_handler(
    args: &[Value],
    engine: &dyn crate::context::EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    // Scope first, payload second: without an assembling frame of its
    // own the call is refused before any handler is even inspected.
    let frame_index = match current_frame_index() {
        Some(index) => index,
        None => {
            return Err(EvalError::custom(
                "tag handler installed outside with-syntax: no assembling frame in the current compile unit",
            ));
        }
    };
    let tag = match &args[0] {
        Value::Symbol(s) | Value::Keyword(s) => s.to_string(),
        Value::String(s) => s.to_string(),
        other => {
            return Err(EvalError::type_error(
                "symbol, keyword, or string",
                other.value_type(),
            ));
        }
    };
    // A named handler arrives as the resolved function value; an inline
    // handler arrives as a compiled artifact and binds exactly like
    // compiler/install-macro — but into the frame, not into any
    // environment.
    let handler = match &args[1] {
        value @ (Value::Function(_) | Value::NativeFunction(_)) => value.clone(),
        artifact_value => {
            let mut artifact = value_to_artifact(artifact_value)?;
            if artifact.source.is_none() {
                artifact.source = compilation_provenance(&artifact.name, engine);
            }
            let module = std::sync::Arc::new(artifact);
            let entry = module.entry;
            let record = module
                .functions
                .get(entry)
                .ok_or_else(|| EvalError::custom("entry function missing"))?;
            bind_call(
                module.clone(),
                entry,
                im::Vector::new(),
                record,
                Vec::new(),
                engine.env(),
                engine,
            )?
        }
    };
    FRAMES.with(|frames| {
        let mut frames = frames.borrow_mut();
        let frame = &mut frames[frame_index];
        // A later spec for the same tag shadows the earlier one inside
        // this frame — the lexically innermost assembly always wins.
        frame.retain(|(bound, _)| bound != &tag);
        frame.push((tag, handler));
        Ok(Value::Nil)
    })
}

/// `(compiler/expand-tag parts call-node)` — the raw foreign block's
/// compile-time seam. `parts` is the reader node's `(tag params body)`
/// tail and `call-node` the whole block node carrying the block span.
///
/// The tail's node KINDS are part of the wire shape: the reader always
/// produces `(%raw-block <keyword> <nil|flat-name-list> <string>)`, so a
/// hand-assembled tail with the right arity but the wrong kinds is
/// refused here as a typed diagnostic at the block's span — never
/// mis-read by the datum conversions below.
///
/// The tag resolves through the frame stack within the current frontend
/// call's base, innermost first. The handler is applied at compile time
/// with four arguments — the tag keyword, the params datum (or nil),
/// the raw text, and a provenance map `{:block … :body …}` carrying the
/// block's and the body's own spans (`:source :start :end :line :col`,
/// the same shape the syntax layer wires). The spans are real,
/// transferable provenance: a backend maps a foreign-body offset back
/// onto the Zio source through `:body`. The raw text itself is never
/// executed, and an unassembled tag never falls through to an ordinary
/// unbound-head call.
pub(crate) fn expand_tag(
    args: &[Value],
    engine: &dyn crate::context::EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let Value::Vector(parts) = &args[0] else {
        return Err(EvalError::invalid_form(
            "compiler/expand-tag expects the block's (tag params body) node tail",
        ));
    };
    // One parse of the call node: its span is both the diagnostic site
    // for every refusal below and the block half of the provenance map.
    let block_span = SyntaxNode::from_value(&args[1]).and_then(|node| node.span);
    let invalid = |msg: String| EvalError::invalid_form(msg).with_opt_span(block_span);
    // The reader always produces exactly the tag, params and body
    // nodes; anything else reaches this seam hand-written — a literal
    // list headed by the reserved `%raw-block` symbol — and is refused
    // as a typed diagnostic at the block's span, never by indexing.
    if parts.len() != 3 {
        return Err(invalid(format!(
            "a raw block carries exactly a (tag params body) node tail, got {} part(s)",
            parts.len()
        )));
    }
    let (tag_node, params_node, body_node) = (parts[0].clone(), parts[1].clone(), parts[2].clone());
    let tag_node = SyntaxNode::from_value(&tag_node)
        .ok_or_else(|| invalid("raw block tag must be a keyword node".into()))?;
    if tag_node.kind != NodeKind::Keyword {
        return Err(invalid(format!(
            "raw block tag must be a keyword node, got {} node",
            kind_name(&tag_node.kind)
        )));
    }
    let params_node = SyntaxNode::from_value(&params_node)
        .ok_or_else(|| invalid("raw block params must be a nil or flat name list node".into()))?;
    if !matches!(params_node.kind, NodeKind::Nil | NodeKind::List) {
        return Err(invalid(format!(
            "raw block params must be a nil or flat name list node, got {} node",
            kind_name(&params_node.kind)
        )));
    }
    if params_node
        .children
        .iter()
        .any(|child| !matches!(child.kind, NodeKind::Symbol | NodeKind::Keyword))
    {
        return Err(invalid(
            "raw block params must be a flat list of name nodes".into(),
        ));
    }
    let body_node = SyntaxNode::from_value(&body_node)
        .ok_or_else(|| invalid("raw block body must be a string node".into()))?;
    if body_node.kind != NodeKind::String {
        return Err(invalid(format!(
            "raw block body must be a string node, got {} node",
            kind_name(&body_node.kind)
        )));
    }
    let tag = tag_node
        .value
        .ok_or_else(|| invalid("raw block tag must be a keyword node".into()))?;
    let params = node_datum(&params_node)
        .ok_or_else(|| invalid("raw block params must be a nil or flat name list node".into()))?;
    let body = body_node
        .value
        .ok_or_else(|| invalid("raw block body must be a string node".into()))?;
    let handler = resolve_tag(&tag)
        // ADR-090 §2.1 模块默认装配: the host-installed default
        // handler answers only after every lexical frame missed — the
        // with-syntax / with-assembly lane always outranks it, and with
        // no host assembly the unassembled-tag refusal below stands.
        .or_else(|| engine.tag_default(&tag))
        .ok_or_else(|| {
            // ADR-090 §2.1: the unassembled-tag diagnostic. The category
            // prefix and the head name ride the message; the span is the
            // block's own.
            EvalError::custom(format!(
                "tag-not-assembled: no tag handler assembled for :{tag} (%raw-block)"
            ))
            .with_opt_span(block_span)
        })?;
    if !matches!(handler, Value::Function(_) | Value::NativeFunction(_)) {
        return Err(invalid(format!(
            "the :{tag} tag handler assembled by with-syntax must be a function"
        )));
    }
    // The handler runs at compile time with the block's own data, and
    // its returned datum becomes the block's expansion. The generated
    // runtime body is assembled here, never run.
    crate::eval::apply(
        handler,
        vec![
            Value::Keyword((tag.clone()).into()),
            params,
            Value::String((body).into()),
            provenance(block_span, body_node.span),
        ],
        engine,
    )
    .map(|result| result.into_value())
}

/// The handler's provenance argument: the block's and the body's own
/// spans, in the syntax layer's wire shape (`:source :start :end :line
/// :col`). A missing span stays `nil` — hand-assembled nodes carry no
/// source, and the map never invents offsets.
fn provenance(
    block_span: Option<crate::span::Span>,
    body_span: Option<crate::span::Span>,
) -> Value {
    fn span_map(span: Option<crate::span::Span>) -> Value {
        let Some(span) = span else {
            return Value::Nil;
        };
        let mut map = im::HashMap::new();
        map.insert(
            Value::Keyword("source".into()),
            Value::Integer(span.source_id.0 as i64),
        );
        map.insert(
            Value::Keyword("start".into()),
            Value::Integer(span.start.0 as i64),
        );
        map.insert(
            Value::Keyword("end".into()),
            Value::Integer(span.end.0 as i64),
        );
        map.insert(
            Value::Keyword("line".into()),
            Value::Integer(span.line as i64),
        );
        map.insert(
            Value::Keyword("col".into()),
            Value::Integer(span.col as i64),
        );
        Value::Map(std::sync::Arc::new(map))
    }
    let mut map = im::HashMap::new();
    map.insert(Value::Keyword("block".into()), span_map(block_span));
    map.insert(Value::Keyword("body".into()), span_map(body_span));
    Value::Map(std::sync::Arc::new(map))
}

/// Resolve a tag within the current frontend call's frame base only:
/// innermost frame first, last spec within a frame first. Frames below
/// the base belong to outer units and never resolve.
fn resolve_tag(tag: &str) -> Option<Value> {
    let base = resolve_base();
    FRAMES.with(|frames| {
        frames
            .borrow()
            .iter()
            .enumerate()
            .skip(base)
            .rev()
            .find_map(|(_, frame)| {
                frame
                    .iter()
                    .rev()
                    .find_map(|(bound, handler)| (bound == tag).then(|| handler.clone()))
            })
    })
}

/// The display name of a node kind, for the raw-block kind diagnostics.
fn kind_name(kind: &NodeKind) -> &'static str {
    match kind {
        NodeKind::Nil => "nil",
        NodeKind::Boolean => "boolean",
        NodeKind::Integer => "integer",
        NodeKind::Float => "float",
        NodeKind::String => "string",
        NodeKind::Symbol => "symbol",
        NodeKind::Keyword => "keyword",
        NodeKind::List => "list",
        NodeKind::Map => "map",
        NodeKind::Vector => "vector",
        NodeKind::Set => "set",
        NodeKind::DsRef => "dsref",
        NodeKind::Char => "char",
        NodeKind::Dotted => "dotted",
        NodeKind::Rational => "rational",
        NodeKind::Complex => "complex",
    }
}

/// The datum a node carries: nil stays nil, a list a list of data, a
/// string its text; any other scalar converts through its s-expression.
/// `None` only when a scalar's payload does not convert — not a shape
/// the raw-block contract allows through.
fn node_datum(node: &SyntaxNode) -> Option<Value> {
    Some(match node.kind {
        NodeKind::Nil => Value::Nil,
        NodeKind::List => Value::list(
            node.children
                .iter()
                .map(node_datum)
                .collect::<Option<Vec<_>>>()?,
        ),
        NodeKind::String => Value::String((node.value.clone()?).into()),
        _ => Value::from(node.to_sexp().ok()?),
    })
}

use super::{bind_call, compilation_provenance, value_to_artifact};

#[cfg(test)]
mod tests {
    use super::*;

    /// Tag resolution and frame writes are bounded by the current
    /// frontend call's base: a nested compile on the same thread sees
    /// none of the outer assembling unit's frames and can neither
    /// resolve, install into, nor close them.
    #[test]
    fn tag_assembly_is_bounded_by_the_frontend_base() {
        let _unit = FrontendBase::enter();
        FRAMES.with(|frames| frames.borrow_mut().push(vec![("js".into(), Value::Nil)]));
        assert!(resolve_tag("js").is_some());

        let _nested = FrontendBase::enter();
        assert!(
            resolve_tag("js").is_none(),
            "a nested compile unit must not resolve the outer assembly"
        );
        assert_eq!(
            current_frame_index(),
            None,
            "a nested unit has no assembling frame of its own"
        );
        assert!(
            frame_end(&[]).is_err(),
            "a nested unit must not close the outer unit's frame"
        );
    }

    #[test]
    fn frame_writes_without_a_frontend_call_are_refused() {
        assert_eq!(current_frame_index(), None);
        assert!(frame_end(&[]).is_err());
    }
}

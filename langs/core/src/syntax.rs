//! A source-preserving syntax representation.
//!
//! `Sexp` already carries spans, but a `Value` does not, so code handed
//! to a macro — or quoted for later analysis — loses where it came from
//! and whether it was written, generated, or expanded. This module is the
//! bridge: a `SyntaxNode` is a `Value`-shaped tagged map
//! (`kind`/`value`/`children`/`span`/`origin`) that keeps all of it.
//!
//! The reverse direction is strict. Only a map with the exact shape comes
//! back as a node, so an ordinary list or a map that merely *claims* a
//! `:kind` is never mistaken for syntax.

use im::HashMap;

use crate::gc::Gc;
use crate::sexp::Sexp;
use crate::span::Span;
use crate::value::Value;
use std::sync::Arc;

/// Where a node came from. Constant quoting, macro-generated code, and a
/// macro call site are three different facts and stay three different
/// facts through the bridge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    /// Written by hand in a registered source.
    Source,
    /// Produced inside `(quote ...)`: this is data, not a call form.
    Quoted,
    /// Synthesized by a named expander with no call site.
    Generated { by: String },
    /// Expanded from a macro call; the call site is kept for diagnostics.
    MacroCall {
        macro_name: String,
        call_site: Option<Span>,
    },
}

impl Origin {
    fn keyword(&self) -> &'static str {
        match self {
            Origin::Source => "source",
            Origin::Quoted => "quoted",
            Origin::Generated { .. } => "generated",
            Origin::MacroCall { .. } => "macro-call",
        }
    }

    fn to_value(self) -> Value {
        let mut map = HashMap::new();
        map.insert(
            Value::Keyword("by".into()),
            Value::String((self.detail()).into()),
        );
        map.insert(
            Value::Keyword("call-site".into()),
            self.call_site().map_or(Value::Nil, span_to_value),
        );
        map.insert(
            Value::Keyword("kind".into()),
            Value::Keyword(self.keyword().into()),
        );
        Value::Map(std::sync::Arc::new(map))
    }

    fn detail(&self) -> String {
        match self {
            Origin::Source | Origin::Quoted => String::new(),
            Origin::Generated { by } => by.clone(),
            Origin::MacroCall { macro_name, .. } => macro_name.clone(),
        }
    }

    fn call_site(&self) -> Option<Span> {
        match self {
            Origin::MacroCall { call_site, .. } => *call_site,
            _ => None,
        }
    }

    /// Rebuild from a tagged map, or `None` when the shape is wrong.
    fn from_value(value: &Value) -> Option<Self> {
        let map = match value {
            Value::Map(m) => m,
            _ => return None,
        };
        let kind = match map.get(&Value::Keyword("kind".into()))? {
            Value::Keyword(k) => k.as_str(),
            _ => return None,
        };
        if map.len() != 3 {
            return None;
        }
        let detail = match map.get(&Value::Keyword("by".into()))? {
            Value::String(s) => s.clone(),
            _ => return None,
        };
        let call_site = match map.get(&Value::Keyword("call-site".into()))? {
            Value::Nil => None,
            value => Some(span_from_value(value)?),
        };
        if matches!(kind, "source" | "quoted") && (!detail.is_empty() || call_site.is_some()) {
            return None;
        }
        if kind == "generated" && call_site.is_some() {
            return None;
        }
        Some(match kind {
            "source" => Origin::Source,
            "quoted" => Origin::Quoted,
            "generated" => Origin::Generated {
                by: (detail).to_string(),
            },
            "macro-call" => Origin::MacroCall {
                macro_name: (detail).to_string(),
                call_site,
            },
            _ => return None,
        })
    }
}

fn span_to_value(span: Span) -> Value {
    let mut map = HashMap::new();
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

fn span_from_value(value: &Value) -> Option<Span> {
    let map = match value {
        Value::Map(m) => m,
        _ => return None,
    };
    if map.len() != 5 {
        return None;
    }
    let field = |name: &str| -> Option<usize> {
        match map.get(&Value::Keyword(name.into()))? {
            Value::Integer(i) => usize::try_from(*i).ok(),
            _ => None,
        }
    };
    let start = field("start")?;
    let end = field("end")?;
    let line = field("line")?;
    let col = field("col")?;
    if start > end || line == 0 || col == 0 {
        return None;
    }
    Some(Span::new(
        crate::span::SourceId(field("source")?),
        crate::span::BytePos(start),
        crate::span::BytePos(end),
        line,
        col,
    ))
}

/// ADR-061 identifier context on the wire: a four-key map
/// (`:role` / `:generation` / `:macro-name` / `:def-site`). Only symbol
/// nodes carry it, and only when the context is present.
fn ident_to_value(ctx: &crate::hygiene::IdentCtx) -> Value {
    let role = match ctx.role {
        crate::hygiene::IdentRole::Read => "read",
        crate::hygiene::IdentRole::Template => "template",
        crate::hygiene::IdentRole::Defsite => "defsite",
        crate::hygiene::IdentRole::Binder => "binder",
        crate::hygiene::IdentRole::Use => "use",
        crate::hygiene::IdentRole::Escape => "escape",
    };
    let mut map = HashMap::new();
    map.insert(Value::Keyword("role".into()), Value::Keyword(role.into()));
    map.insert(
        Value::Keyword("generation".into()),
        Value::Integer(ctx.generation as i64),
    );
    map.insert(
        Value::Keyword("macro-name".into()),
        match &ctx.macro_name {
            Some(name) => Value::String((name.clone()).into()),
            None => Value::Nil,
        },
    );
    map.insert(
        Value::Keyword("def-site".into()),
        ctx.def_site.map_or(Value::Nil, span_to_value),
    );
    Value::Map(std::sync::Arc::new(map))
}

fn ident_ctx_from_value(value: &Value) -> Option<crate::hygiene::IdentCtx> {
    use crate::hygiene::{IdentCtx, IdentRole};
    let map = match value {
        Value::Map(m) => m,
        _ => return None,
    };
    if map.len() != 4 {
        return None;
    }
    let role = match map.get(&Value::Keyword("role".into()))? {
        Value::Keyword(k) => match k.as_str() {
            "read" => IdentRole::Read,
            "template" => IdentRole::Template,
            "binder" => IdentRole::Binder,
            "use" => IdentRole::Use,
            "escape" => IdentRole::Escape,
            _ => return None,
        },
        _ => return None,
    };
    let generation = match map.get(&Value::Keyword("generation".into()))? {
        Value::Integer(i) if *i >= 0 => u64::try_from(*i).ok()?,
        _ => return None,
    };
    let macro_name = match map.get(&Value::Keyword("macro-name".into()))? {
        Value::Nil => None,
        Value::String(s) => Some(s.to_string()),
        _ => return None,
    };
    let def_site = match map.get(&Value::Keyword("def-site".into()))? {
        Value::Nil => None,
        other => Some(span_from_value(other)?),
    };
    Some(IdentCtx {
        role,
        generation,
        def_site,
        macro_name,
    })
}

/// A syntax node: a form plus the provenance that a bare `Value` drops.
/// Symbol nodes may additionally carry an identifier context
/// (`ident`, ADR-061): the syntax-object record the reader stamps onto
/// every identifier it reads (role = read, generation 0), refined by
/// the hygiene layer during macro expansion. `None` on non-symbols and
/// on nodes built through [`SyntaxNode::from_sexp`], whose wire shape
/// stays at five keys.
#[derive(Debug, Clone, PartialEq)]
pub struct SyntaxNode {
    pub kind: NodeKind,
    pub value: Option<String>,
    pub children: Vec<SyntaxNode>,
    pub span: Option<Span>,
    pub origin: Origin,
    pub ident: Option<crate::hygiene::IdentCtx>,
    /// The documentation the reader attached to this form (ADR-080).
    ///
    /// The doc lives on the syntax object, so a non-def form — an
    /// anonymous `fn`, a `let`-internal definition, any expression —
    /// keeps its documentation for the tool layer while evaluation
    /// never lifts it onto a value.
    pub doc: Option<String>,
}

/// Stamp reader-provenance identifier contexts onto every symbol of a
/// node tree (ADR-061 phase 2): the reader's syntax objects say "this
/// identifier came from source at generation 0"; the hygiene layer
/// refines roles during expansion. Used by the `read-syntax` surface.
fn stamp_read_idents(node: &mut SyntaxNode) {
    if node.kind == NodeKind::Symbol {
        node.ident = Some(crate::hygiene::IdentCtx::read());
    }
    for child in &mut node.children {
        stamp_read_idents(child);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeKind {
    Nil,
    Boolean,
    Integer,
    Float,
    String,
    Symbol,
    Keyword,
    List,
    Vector,
    Map,
    Char,
    /// An improper list `(a b . c)` (ADR-053): the children are the spine
    /// items followed by the tail item, so the tail is always the last
    /// child and the spine is never empty.
    Dotted,
    /// An exact rational literal `3/2` (ADR-053): the exact `n/d` decimal
    /// text rides the `value` slot, never a float approximation.
    Rational,
    /// A complex literal `#c(real imag)` (ADR-053): the two REAL parts are
    /// the children, in source order.
    Complex,
    /// A definition-site binding reference (ADR-087 定义处卫生): the
    /// hygiene expander's minted private-binding node. The payload is
    /// the opaque lane key. Bridges only from the expander — a node map
    /// claiming this kind from user data never validates (the expander
    /// alone produces it, and `from_value` never fabricates one).
    DsRef,
}

impl NodeKind {
    fn keyword(&self) -> &'static str {
        match self {
            NodeKind::Nil => "nil",
            NodeKind::Boolean => "boolean",
            NodeKind::Integer => "integer",
            NodeKind::Float => "float",
            NodeKind::String => "string",
            NodeKind::Symbol => "symbol",
            NodeKind::Keyword => "keyword",
            NodeKind::List => "list",
            NodeKind::Vector => "vector",
            NodeKind::Map => "map",
            NodeKind::Char => "char",
            NodeKind::Dotted => "dotted",
            NodeKind::Rational => "rational",
            NodeKind::DsRef => "dsref",
            NodeKind::Complex => "complex",
        }
    }

    fn from_keyword(k: &str) -> Option<Self> {
        Some(match k {
            "nil" => NodeKind::Nil,
            "boolean" => NodeKind::Boolean,
            "integer" => NodeKind::Integer,
            "float" => NodeKind::Float,
            "string" => NodeKind::String,
            "symbol" => NodeKind::Symbol,
            "keyword" => NodeKind::Keyword,
            "list" => NodeKind::List,
            "vector" => NodeKind::Vector,
            "map" => NodeKind::Map,
            "char" => NodeKind::Char,
            "dotted" => NodeKind::Dotted,
            "rational" => NodeKind::Rational,
            "dsref" => NodeKind::DsRef,
            "complex" => NodeKind::Complex,
            _ => return None,
        })
    }
}

/// Parse the exact rational text a `Rational` node carries: `n/d` with
/// arbitrary-precision decimals on both sides. Fails closed on a zero
/// denominator and on an integer-valued ratio — a Rational node is a
/// tower `Rational`, never a dressed-up integer (the reader absorbs
/// `4/2` before a node can exist). The ratio comes back normalized
/// (reduced, positive denominator), so the parsed value always displays
/// in canonical form.
pub(crate) fn parse_exact_ratio(
    text: &str,
) -> Result<num_rational::Ratio<num_bigint::BigInt>, String> {
    let (numer, denom) = text
        .split_once('/')
        .ok_or_else(|| format!("not exact rational text: {text}"))?;
    // Signs: the numerator may carry one and the denominator carries its
    // own (`-1/2`, `1/-2`).
    let n = num_bigint::BigInt::parse_bytes(
        numer.strip_prefix(['+', '-']).unwrap_or(numer).as_bytes(),
        10,
    )
    .ok_or_else(|| format!("not exact rational text: {text}"))?;
    let n = if numer.starts_with('-') { -n } else { n };
    let d = num_bigint::BigInt::parse_bytes(
        denom.strip_prefix(['+', '-']).unwrap_or(denom).as_bytes(),
        10,
    )
    .ok_or_else(|| format!("not exact rational text: {text}"))?;
    let d = if denom.starts_with('-') { -d } else { d };
    if d == num_bigint::BigInt::from(0u8) {
        return Err(format!("rational denominator is zero: {text}"));
    }
    let ratio = num_rational::Ratio::new(n, d);
    if ratio.is_integer() {
        return Err(format!("rational text carries an absorbed integer: {text}"));
    }
    Ok(ratio)
}

impl SyntaxNode {
    /// Tag a parsed form, keeping its spans and — on symbol nodes — the
    /// reader's identifier context.
    pub fn from_sexp_with_idents(sexp: &Sexp) -> Self {
        let mut node = SyntaxNode::from_sexp(sexp);
        stamp_read_idents(&mut node);
        node
    }

    /// Tag a parsed form and attach the documentation the reader's
    /// rules assign to each form (ADR-080).
    ///
    /// The attachment is the reader's contract: a `;;` block written
    /// immediately above a form is that form's documentation. A
    /// non-def form keeps its documentation here — evaluation never
    /// lifts it onto a value.
    pub fn from_sexp_with_docs(
        sexp: &Sexp,
        source: &str,
        source_id: crate::span::SourceId,
    ) -> Self {
        let mut node = SyntaxNode::from_sexp_with_idents(sexp);
        attach_docs(&mut node, source, source_id);
        node
    }

    /// Tag a parsed form, keeping its span.
    pub fn from_sexp(sexp: &Sexp) -> Self {
        let (kind, value, children) = match sexp {
            Sexp::Nil => (NodeKind::Nil, None, Vec::new()),
            Sexp::Boolean(b) => (NodeKind::Boolean, Some(b.to_string()), Vec::new()),
            Sexp::Integer(i, _) => (NodeKind::Integer, Some(i.to_string()), Vec::new()),
            // A bigint literal stores its exact decimal text in the
            // integer node; validation accepts both machine-range and
            // wider texts (ADR-028 细则).
            Sexp::BigInt(b, _) => (NodeKind::Integer, Some(b.to_string()), Vec::new()),
            Sexp::Float(f, _) => (NodeKind::Float, Some(f.to_string()), Vec::new()),
            Sexp::String(s, _) => (NodeKind::String, Some(s.clone()), Vec::new()),
            Sexp::Symbol(s, _) => (NodeKind::Symbol, Some(s.clone()), Vec::new()),
            Sexp::Keyword(k, _) => (NodeKind::Keyword, Some(k.clone()), Vec::new()),
            Sexp::DsRef(s, _) => (NodeKind::DsRef, Some(s.clone()), Vec::new()),
            Sexp::Char(c, _) => (NodeKind::Char, Some(c.to_string()), Vec::new()),
            // rational is re-parsed on the way out, never run through a
            // float.
            Sexp::Rational(r, _) => (NodeKind::Rational, Some(r.to_string()), Vec::new()),
            // ADR-053: #C(real imag) — the two REAL parts as children, in
            // source order.
            Sexp::Complex(a, b, _) => (
                NodeKind::Complex,
                None,
                vec![SyntaxNode::from_sexp(a), SyntaxNode::from_sexp(b)],
            ),
            // ADR-053: the spine children plus the tail child — the tail
            // is always the LAST child, so the `.` survives the bridge
            // structurally instead of riding a marker.
            Sexp::Dotted(l, t, _) => (
                NodeKind::Dotted,
                None,
                l.iter()
                    .map(SyntaxNode::from_sexp)
                    .chain(std::iter::once(SyntaxNode::from_sexp(t)))
                    .collect(),
            ),
            Sexp::List(l, _) | Sexp::Vector(l, _) => (
                if matches!(sexp, Sexp::List(_, _)) {
                    NodeKind::List
                } else {
                    NodeKind::Vector
                },
                None,
                l.iter().map(SyntaxNode::from_sexp).collect(),
            ),
            Sexp::Map(m, _) => {
                // A map is an unordered collection; keep it as a list of
                // key/value pairs so the bridge round-trips deterministically.
                let mut pairs: Vec<(Sexp, Sexp)> =
                    m.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
                pairs.sort_by_key(|(k, _)| k.to_string());
                let mut children = Vec::with_capacity(pairs.len() * 2);
                for (k, v) in pairs {
                    children.push(SyntaxNode::from_sexp(&k));
                    children.push(SyntaxNode::from_sexp(&v));
                }
                (NodeKind::Map, None, children)
            }
        };
        SyntaxNode {
            kind,
            value,
            children,
            span: sexp.span(),
            origin: Origin::Source,
            ident: None,
            doc: None,
        }
    }

    pub fn with_origin(mut self, origin: Origin) -> Self {
        self.origin = origin;
        self
    }

    /// Rebuild the parsed form, spans included.
    pub fn to_sexp(&self) -> Result<Sexp, crate::error::EvalError> {
        self.validate_node()?;
        let span = self.span;
        let invalid = |reason: &str| {
            crate::error::EvalError::invalid_form(reason.to_string()).with_opt_span(span)
        };
        let text = || self.value.as_deref().expect("validated syntax payload");
        Ok(match &self.kind {
            NodeKind::Nil => Sexp::Nil,
            NodeKind::Boolean => Sexp::Boolean(text() == "true"),
            NodeKind::Integer => match text().parse::<i64>() {
                Ok(i) => Sexp::Integer(i, span),
                // Validated above to be an exact integer literal; the
                // machine range is not the syntax's range (ADR-028 细则).
                Err(_) => Sexp::BigInt(text().parse().expect("validated bigint literal"), span),
            },
            // Validated above: plain float text or the ADR-070 dispatch
            // reading for non-finite payloads.
            NodeKind::Float => Sexp::Float(float_node_value(text()), span),
            NodeKind::String => Sexp::String(text().into(), span),
            NodeKind::Symbol => Sexp::Symbol(text().into(), span),
            NodeKind::Keyword => Sexp::Keyword(text().into(), span),
            NodeKind::DsRef => Sexp::DsRef(text().into(), span),
            NodeKind::Char => Sexp::Char(text().chars().next().expect("validated character"), span),
            NodeKind::List => Sexp::List(
                self.children
                    .iter()
                    .map(SyntaxNode::to_sexp)
                    .collect::<Result<_, _>>()?,
                span,
            ),
            NodeKind::Vector => Sexp::Vector(
                self.children
                    .iter()
                    .map(SyntaxNode::to_sexp)
                    .collect::<Result<_, _>>()?,
                span,
            ),
            NodeKind::Map => {
                let mut map = HashMap::new();
                let mut children = self.children.iter();
                while let Some(key) = children.next() {
                    let key = key.to_sexp()?;
                    let value = children.next().expect("validated even map").to_sexp()?;
                    if map.insert(key, value).is_some() {
                        return Err(crate::error::EvalError::invalid_form(
                            "duplicate syntax map key",
                        )
                        .with_opt_span(span));
                    }
                }
                Sexp::Map(map, span)
            }
            // ADR-053: the last child is the improper tail; the spine is
            // whatever came before it (validated non-empty).
            NodeKind::Dotted => {
                let mut items: Vec<Sexp> = Vec::with_capacity(self.children.len());
                for child in &self.children {
                    items.push(child.to_sexp()?);
                }
                let tail = items
                    .pop()
                    .ok_or_else(|| invalid("dotted node needs a tail"))?;
                Sexp::Dotted(items.into_iter().collect(), Box::new(tail), span)
            }
            // The exact text re-parses into a normalized ratio; malformed
            // or integer-valued texts are typed rejections, never floats.
            NodeKind::Rational => {
                let ratio = parse_exact_ratio(text()).map_err(|reason| invalid(&reason))?;
                Sexp::Rational(ratio, span)
            }
            NodeKind::Complex => Sexp::Complex(
                Box::new(
                    self.children
                        .first()
                        .ok_or_else(|| invalid("complex node needs two parts"))?
                        .to_sexp()?,
                ),
                Box::new(
                    self.children
                        .get(1)
                        .ok_or_else(|| invalid("complex node needs two parts"))?
                        .to_sexp()?,
                ),
                span,
            ),
        })
    }

    /// The tagged `Value` form. Ordinary Zio map, readable from Zio.
    pub fn to_value(&self) -> Value {
        let mut map = HashMap::new();
        map.insert(
            Value::Keyword("kind".into()),
            Value::Keyword(self.kind.keyword().into()),
        );
        map.insert(
            Value::Keyword("value".into()),
            match &self.value {
                Some(v) => Value::String((v.clone()).into()),
                None => Value::Nil,
            },
        );
        map.insert(
            Value::Keyword("children".into()),
            Value::Vector(Arc::new(
                self.children.iter().map(SyntaxNode::to_value).collect(),
            )),
        );
        map.insert(
            Value::Keyword("span".into()),
            self.span.map_or(Value::Nil, span_to_value),
        );
        map.insert(
            Value::Keyword("origin".into()),
            self.origin.clone().to_value(),
        );
        if let Some(ident) = &self.ident {
            map.insert(Value::Keyword("ident".into()), ident_to_value(ident));
        }
        if let Some(doc) = &self.doc {
            map.insert(
                Value::Keyword("doc".into()),
                Value::String((doc.clone()).into()),
            );
        }
        Value::Map(std::sync::Arc::new(map))
    }

    /// Read a tagged `Value` back. `None` when the value is not a node —
    /// including a map that lies about `:kind` or has no `:children`.
    pub fn from_value(value: &Value) -> Option<Self> {
        let map = match value {
            Value::Map(m) => m,
            _ => return None,
        };
        // Five keys is the base shape; a sixth `:ident` key rides on
        // symbol nodes carrying an ADR-061 identifier context, and a
        // `:doc` key rides on a form carrying attached documentation
        // (ADR-080).
        let has_ident = map.contains_key(&Value::Keyword("ident".into()));
        let has_doc = map.contains_key(&Value::Keyword("doc".into()));
        if map.len() != 5 + usize::from(has_ident) + usize::from(has_doc) {
            return None;
        }
        let kind = match map.get(&Value::Keyword("kind".into()))? {
            Value::Keyword(k) => NodeKind::from_keyword(k)?,
            _ => return None,
        };
        let text = match map.get(&Value::Keyword("value".into()))? {
            Value::Nil => None,
            Value::String(s) => Some(s.clone()),
            _ => return None,
        };
        let children = match map.get(&Value::Keyword("children".into()))? {
            Value::Vector(items) => {
                let mut out = Vec::with_capacity(items.len());
                for item in items.iter() {
                    out.push(SyntaxNode::from_value(item)?);
                }
                out
            }
            _ => return None,
        };
        let span = match map.get(&Value::Keyword("span".into()))? {
            Value::Nil => None,
            other => Some(span_from_value(other)?),
        };
        let origin = Origin::from_value(map.get(&Value::Keyword("origin".into()))?)?;
        let ident = match map.get(&Value::Keyword("ident".into())) {
            Some(value) => Some(ident_ctx_from_value(value)?),
            None => None,
        };
        let doc = match map.get(&Value::Keyword("doc".into())) {
            Some(Value::String(text)) => Some(text.to_string()),
            Some(Value::Nil) | None => None,
            Some(_) => return None,
        };
        let node = SyntaxNode {
            kind,
            value: text.map(String::from),
            children,
            span,
            origin,
            ident,
            doc,
        };
        node.validate_node().ok()?;
        // Only maps need reconstruction to reject duplicate decoded keys.
        // Rebuilding every subtree here would make list decoding quadratic.
        if node.kind == NodeKind::Map {
            node.to_sexp().ok()?;
        }
        Some(node)
    }

    pub fn validate(&self) -> Result<(), crate::error::EvalError> {
        self.validate_node()?;
        for child in &self.children {
            child.validate()?;
        }
        Ok(())
    }

    fn validate_node(&self) -> Result<(), crate::error::EvalError> {
        let invalid = || {
            crate::error::EvalError::invalid_form("malformed syntax node").with_opt_span(self.span)
        };
        if let Some(span) = self.span {
            if span.start > span.end || span.line == 0 || span.col == 0 {
                return Err(invalid());
            }
        }
        // ADR-053: Dotted and Complex are containers (no scalar payload);
        // Rational is an atom whose exact text must re-parse.
        let container = matches!(
            self.kind,
            NodeKind::List
                | NodeKind::Vector
                | NodeKind::Map
                | NodeKind::Dotted
                | NodeKind::Complex
        );
        if container || self.kind == NodeKind::Nil {
            if self.value.is_some() {
                return Err(invalid());
            }
        } else {
            let text = self.value.as_deref().ok_or_else(invalid)?;
            let valid = match self.kind {
                NodeKind::Boolean => matches!(text, "true" | "false"),
                NodeKind::Integer => {
                    text.parse::<i64>().is_ok() || text.parse::<num_bigint::BigInt>().is_ok()
                }
                // ADR-070: non-finite floats travel as their dispatch
                // text (`#f(inf)` 系)，与 Rust 浮点文本一并合法。
                NodeKind::Float => {
                    text.parse::<f64>().is_ok()
                        || crate::reader::parse_nonfinite_float_text(text).is_some()
                }
                NodeKind::Char => text.chars().count() == 1,
                NodeKind::DsRef => !text.is_empty(),
                NodeKind::Symbol => !text.is_empty(),
                NodeKind::Keyword | NodeKind::String => true,
                NodeKind::Rational => parse_exact_ratio(text).is_ok(),
                _ => false,
            };
            if !valid {
                return Err(invalid());
            }
        }
        if !container && !self.children.is_empty() {
            return Err(invalid());
        }
        if self.kind == NodeKind::Map && !self.children.len().is_multiple_of(2) {
            return Err(invalid());
        }
        // The tail is always the LAST child and the spine is never empty
        // (the invariant Value::dotted maintains); a complex is exactly
        // two REAL parts.
        if self.kind == NodeKind::Dotted && self.children.len() < 2 {
            return Err(invalid());
        }
        if self.kind == NodeKind::Complex && self.children.len() != 2 {
            return Err(invalid());
        }
        Ok(())
    }
}

/// ADR-070: materialize a validated float node payload — plain Rust
/// float text or the non-finite dispatch reading, both accepted.
fn float_node_value(text: &str) -> f64 {
    text.parse::<f64>().unwrap_or_else(|_| {
        crate::reader::parse_nonfinite_float_text(text).expect("validated float payload")
    })
}

/// Attach the documentation of every form in a node tree (ADR-080).
fn attach_docs(node: &mut SyntaxNode, source: &str, source_id: crate::span::SourceId) {
    if node.kind == NodeKind::List
        && let Some(span) = node.span
        && let Some(doc) = crate::reader::doc::attach(source, source_id, span)
    {
        node.doc = Some(doc.text.to_string());
    }
    for child in &mut node.children {
        attach_docs(child, source, source_id);
    }
}

/// Parse and inspect a document using its own source registry. Never evaluates.
pub fn inspect_source(
    source_map: &crate::span::SourceMap,
    name: &str,
    source: &str,
) -> Result<Vec<SyntaxNode>, crate::error::ReaderError> {
    let id = source_map.register(name.into(), source.into());
    crate::reader::reader::read_program_with_source(source, id).map(|forms| {
        forms
            .iter()
            .map(|sexp| SyntaxNode::from_sexp_with_docs(sexp, source, id))
            .collect()
    })
}

/// The public data reading of a syntax tree keeps ORDINARY data: a
/// definition-site reference (`Sexp::DsRef`, ADR-087) degrades to its
/// printed marker spelling as a plain symbol. Only the hygiene lowering
/// and a trusted image mint the opaque token, but `SyntaxNode::from_value`
/// accepts the kind text from a constructible map — so the public
/// `syntax->data` must never hand `Sexp::DsRef` back out as a
/// `Value::DsRef`. The spelling it degrades to is refused at every
/// read/bind seam, which is exactly the published-expansion display
/// contract. The private implementation route (the MetaEngine macro
/// intercept) converts in Rust and keeps the token.
pub(crate) fn strip_dsrefs_to_spelling(sexp: Sexp) -> Sexp {
    match sexp {
        Sexp::DsRef(key, span) => Sexp::Symbol(key, span),
        Sexp::List(items, span) => Sexp::List(
            items.into_iter().map(strip_dsrefs_to_spelling).collect(),
            span,
        ),
        Sexp::Vector(items, span) => Sexp::Vector(
            items.into_iter().map(strip_dsrefs_to_spelling).collect(),
            span,
        ),
        Sexp::Dotted(items, tail, span) => Sexp::Dotted(
            items.into_iter().map(strip_dsrefs_to_spelling).collect(),
            Box::new(strip_dsrefs_to_spelling(*tail)),
            span,
        ),
        Sexp::Map(entries, span) => Sexp::Map(
            entries
                .into_iter()
                .map(|(key, value)| {
                    (
                        strip_dsrefs_to_spelling(key),
                        strip_dsrefs_to_spelling(value),
                    )
                })
                .collect(),
            span,
        ),
        Sexp::Complex(real, imag, span) => Sexp::Complex(
            Box::new(strip_dsrefs_to_spelling(*real)),
            Box::new(strip_dsrefs_to_spelling(*imag)),
            span,
        ),
        other => other,
    }
}

pub fn register(env: &Gc<crate::env::Env>) {
    use crate::value::{NativeFn, NativeMetadata};

    const READ_SYNTAX_META: NativeMetadata = NativeMetadata {
        params: &["source", "name"],
        rest: None,
        doc: "read-syntax (source name) — 把 source 按严格语法读为语法节点向量（不求值）；name 注册进 source_map 供定位，读失败抛 ReaderError。\n  ;; => (count (read-syntax \"(+ 1 2)\" \"probe.zio\")) => 1",
        category: "syntax",
    };
    const SYNTAX_DATA_META: NativeMetadata = NativeMetadata {
        params: &["node"],
        rest: None,
        doc: "syntax->data (node) — 语法节点 → 纯 s 表达式 datum；非法节点报 invalid_form。\n  ;; => (syntax->data (car (read-syntax \"(+ 1 2)\" \"p.zio\"))) => (+ 1 2)",
        category: "syntax",
    };
    env.set_fn(
        "read-syntax".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("read-syntax", |args, engine| {
                if args.len() != 2 {
                    return Err(crate::error::EvalError::wrong_arg_count(2, args.len()));
                }
                let Value::String(source) = &args[0] else {
                    return Err(crate::error::EvalError::type_error(
                        "string",
                        args[0].value_type(),
                    ));
                };
                let Value::String(name) = &args[1] else {
                    return Err(crate::error::EvalError::type_error(
                        "string",
                        args[1].value_type(),
                    ));
                };
                inspect_source(engine.source_map(), name, source)
                    .map(|nodes| {
                        Value::Vector(Arc::new(nodes.iter().map(SyntaxNode::to_value).collect()))
                    })
                    .map_err(|e| e.into_eval(name))
            })
            .with_metadata(&READ_SYNTAX_META),
        )),
    );
    const FORMAT_SOURCE_META: NativeMetadata = NativeMetadata {
        params: &["source"],
        rest: None,
        doc: "format-source (source) — 用 `zio fmt` 的同一布局器格式化源码并返回字符串；语法错误原样报错。\n  ;; => (format-source \"(+  1 2)\") => \"(+ 1 2)\"",
        category: "syntax",
    };
    env.set_fn(
        "format-source".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("format-source", |args, _| {
                if args.len() != 1 {
                    return Err(crate::error::EvalError::wrong_arg_count(1, args.len()));
                }
                let Value::String(source) = &args[0] else {
                    return Err(crate::error::EvalError::type_error(
                        "string",
                        args[0].value_type(),
                    ));
                };
                crate::fmt::format_source(source).map(|s| Value::String(s.into()))
            })
            .with_metadata(&FORMAT_SOURCE_META),
        )),
    );
    env.set_fn(
        "syntax->data".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("syntax->data", |args, _| {
                if args.len() != 1 {
                    return Err(crate::error::EvalError::wrong_arg_count(1, args.len()));
                }
                let node = SyntaxNode::from_value(&args[0]).ok_or_else(|| {
                    crate::error::EvalError::invalid_form("expected valid syntax node")
                })?;
                // The PUBLIC conversion keeps ordinary data: a
                // definition-site reference degrades to its printed
                // marker spelling as a plain symbol. `from_value` accepts
                // the kind text from a constructible map, so letting
                // `Sexp::DsRef` through here would let a forged
                // `{:kind "dsref" …}` mint the opaque `Value::DsRef`
                // token; the marker symbol it degrades to is refused at
                // every read/bind seam instead. The private
                // implementation route (MetaEngine macro intercept)
                // converts in Rust and keeps the token.
                Ok(Value::from(strip_dsrefs_to_spelling(node.to_sexp()?)))
            })
            .with_metadata(&SYNTAX_DATA_META),
        )),
    );
}

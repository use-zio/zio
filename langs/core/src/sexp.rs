use im::Vector;
use std::hash::{Hash, Hasher};

use crate::span::Span;

/// Pure syntax tree — the output of the reader, the input to the evaluator.
/// Unlike `Value`, `Sexp` contains no runtime types (Function, Macro, etc.).
/// Each variant (except Nil and Boolean) carries an optional source span
/// for error reporting. ADR-004.
#[derive(Debug, Clone, PartialEq)]
pub enum Sexp {
    Nil,
    Boolean(bool),
    Integer(i64, Option<Span>),
    /// An exact integer literal that exceeds the machine range (ADR-028
    /// 细则): the reader produces it, the compiler interns it as a
    /// constant, and it is self-evaluating like `Integer`.
    BigInt(num_bigint::BigInt, Option<Span>),
    /// An exact non-integral rational literal (ADR-053): `1/2` reads as
    /// this; integral ratios are absorbed into Integer/BigInt by the
    /// numeric layer before one of these is ever built.
    Rational(num_rational::Ratio<num_bigint::BigInt>, Option<Span>),
    Float(f64, Option<Span>),
    /// A complex literal from `#C(a b)` (ADR-053): real and imaginary
    /// parts as forms, boxed because two Sexp children outweigh the
    /// inline budget.
    Complex(Box<Sexp>, Box<Sexp>, Option<Span>),
    String(String, Option<Span>),
    Symbol(String, Option<Span>),
    Keyword(String, Option<Span>),
    /// A definition-site binding reference (ADR-087 定义处卫生): the
    /// hygiene expander's lowering of a free template identifier the
    /// definition env owns. Never produced by the reader and never
    /// constructible from runtime data, so a user-extracted expansion
    /// cannot re-enter the private binding through `eval`. The payload
    /// is the opaque lane key; resolution goes through the env lane
    /// table only (see `Env::get_defsite`).
    DsRef(String, Option<Span>),
    List(Vector<Sexp>, Option<Span>),
    /// A dotted pair read from `(a . b)` (ADR-053): spine items plus the
    /// form after the dot. The evaluator refuses it in form position and
    /// turns it into a dotted `Value::List` under `quote`/`quasiquote`.
    Dotted(Vector<Sexp>, Box<Sexp>, Option<Span>),
    Vector(Vector<Sexp>, Option<Span>),
    Set(Vector<Sexp>, Option<Span>),
    Map(Vector<(Sexp, Sexp)>, Option<Span>),
    Char(char, Option<Span>),
}

impl Eq for Sexp {}

impl Hash for Sexp {
    fn hash<H: Hasher>(&self, state: &mut H) {
        // Span is excluded from hash — same value at different positions is equal.
        std::mem::discriminant(self).hash(state);
        match self {
            Sexp::Nil => {}
            Sexp::Boolean(b) => b.hash(state),
            Sexp::Integer(i, _) => i.hash(state),
            Sexp::BigInt(b, _) => b.hash(state),
            Sexp::Rational(r, _) => {
                r.numer().hash(state);
                r.denom().hash(state);
            }
            Sexp::Float(f, _) => {
                // The signed zeros are one value under PartialEq, so they
                // hash alike (mirrors Value::Float, R-VAL-11).
                (if *f == 0.0 { 0.0_f64 } else { *f }).to_bits().hash(state)
            }
            Sexp::Complex(a, b, _) => {
                a.hash(state);
                b.hash(state);
            }
            Sexp::String(s, _) => s.hash(state),
            Sexp::Symbol(s, _) => s.hash(state),
            Sexp::Keyword(k, _) => k.hash(state),
            Sexp::List(l, _) => l.hash(state),
            Sexp::Dotted(l, t, _) => {
                l.hash(state);
                t.hash(state);
            }
            Sexp::Vector(v, _) => v.hash(state),
            Sexp::Set(s, _) => s.hash(state),
            Sexp::Map(m, _) => m.hash(state),
            Sexp::DsRef(s, _) => s.hash(state),
            Sexp::Char(c, _) => c.hash(state),
        }
    }
}

impl std::fmt::Display for Sexp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Sexp::Nil => write!(f, "nil"),
            Sexp::Boolean(b) => write!(f, "{b}"),
            Sexp::Integer(i, _) => write!(f, "{i}"),
            Sexp::BigInt(b, _) => write!(f, "{b}"),
            Sexp::Rational(r, _) => write!(f, "{r}"),
            // ADR-070: same dispatch reading as Value::Float — macro
            // expansion output and other Sexp-level displays stay strict
            // round trip for non-finite floats; finite ones share the
            // value layer's `1.0` spelling (R-VAL-06).
            Sexp::Float(fl, _) if fl.is_nan() => {
                write!(f, "#f({}nan)", if fl.is_sign_negative() { "-" } else { "" })
            }
            Sexp::Float(fl, _) if fl.is_infinite() => {
                write!(f, "#f({}inf)", if fl.is_sign_negative() { "-" } else { "" })
            }
            Sexp::Float(fl, _) => write!(f, "{}", crate::value::format_finite_float(*fl)),
            Sexp::Complex(a, b, _) => write!(f, "#c({a} {b})"),
            Sexp::String(s, _) => crate::value::write_escaped_string(f, s),
            Sexp::Symbol(s, _) => write!(f, "{s}"),
            Sexp::Keyword(k, _) => write!(f, ":{k}"),
            Sexp::List(l, _) => {
                write!(f, "(")?;
                for (i, val) in l.iter().enumerate() {
                    if i > 0 {
                        write!(f, " ")?;
                    }
                    write!(f, "{val}")?;
                }
                write!(f, ")")
            }
            Sexp::Dotted(l, t, _) => {
                write!(f, "(")?;
                for (i, val) in l.iter().enumerate() {
                    if i > 0 {
                        write!(f, " ")?;
                    }
                    write!(f, "{val}")?;
                }
                if l.is_empty() {
                    write!(f, ". {t}")?;
                } else {
                    write!(f, " . {t}")?;
                }
                write!(f, ")")
            }
            Sexp::Vector(v, _) => {
                write!(f, "[")?;
                for (i, val) in v.iter().enumerate() {
                    if i > 0 {
                        write!(f, " ")?;
                    }
                    write!(f, "{val}")?;
                }
                write!(f, "]")
            }
            Sexp::Set(s, _) => {
                write!(f, "#(")?;
                for (i, val) in s.iter().enumerate() {
                    if i > 0 {
                        write!(f, " ")?;
                    }
                    write!(f, "{val}")?;
                }
                write!(f, ")")
            }
            Sexp::Map(m, _) => {
                write!(f, "{{")?;
                for (i, (k, v)) in m.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{k} {v}")?;
                }
                write!(f, "}}")
            }
            Sexp::DsRef(s, _) => write!(f, "{s}"),
            Sexp::Char(c, _) => write!(f, "#\\{c}"),
        }
    }
}

impl Sexp {
    /// Returns a human-readable type name for error messages.
    pub fn kind(&self) -> &'static str {
        match self {
            Sexp::Nil => "nil",
            Sexp::Boolean(_) => "boolean",
            Sexp::Integer(_, _)
            | Sexp::BigInt(_, _)
            | Sexp::Rational(_, _)
            | Sexp::Float(_, _)
            | Sexp::Complex(_, _, _) => "number",
            Sexp::String(_, _) => "string",
            Sexp::Symbol(_, _) => "symbol",
            Sexp::Keyword(_, _) => "keyword",
            Sexp::List(_, _) => "list",
            Sexp::Dotted(_, _, _) => "dotted pair",
            Sexp::Vector(_, _) => "vector",
            Sexp::Set(_, _) => "set",
            Sexp::Map(_, _) => "map",
            Sexp::DsRef(_, _) => "dsref",
            Sexp::Char(_, _) => "character",
        }
    }

    /// Returns the source span for this node, if available.
    pub fn span(&self) -> Option<Span> {
        match self {
            Sexp::Nil | Sexp::Boolean(_) => None,
            Sexp::Integer(_, s)
            | Sexp::BigInt(_, s)
            | Sexp::Rational(_, s)
            | Sexp::Float(_, s)
            | Sexp::Complex(_, _, s)
            | Sexp::String(_, s)
            | Sexp::Symbol(_, s)
            | Sexp::Keyword(_, s)
            | Sexp::List(_, s)
            | Sexp::DsRef(_, s)
            | Sexp::Dotted(_, _, s)
            | Sexp::Vector(_, s)
            | Sexp::Set(_, s)
            | Sexp::Map(_, s)
            | Sexp::Char(_, s) => *s,
        }
    }

    /// Attach a span, returning self. Useful in builder patterns.
    pub fn with_span(self, span: Option<Span>) -> Self {
        match self {
            Sexp::Nil => Sexp::Nil,
            Sexp::Boolean(b) => Sexp::Boolean(b),
            Sexp::Integer(i, _) => Sexp::Integer(i, span),
            Sexp::BigInt(b, _) => Sexp::BigInt(b, span),
            Sexp::Rational(r, _) => Sexp::Rational(r, span),
            Sexp::Float(f, _) => Sexp::Float(f, span),
            Sexp::Complex(a, b, _) => Sexp::Complex(a, b, span),
            Sexp::String(s, _) => Sexp::String(s, span),
            Sexp::Symbol(s, _) => Sexp::Symbol(s, span),
            Sexp::Keyword(k, _) => Sexp::Keyword(k, span),
            Sexp::List(l, _) => Sexp::List(l, span),
            Sexp::Dotted(l, t, _) => Sexp::Dotted(l, t, span),
            Sexp::Vector(v, _) => Sexp::Vector(v, span),
            Sexp::Set(s, _) => Sexp::Set(s, span),
            Sexp::Map(m, _) => Sexp::Map(m, span),
            Sexp::DsRef(s, _) => Sexp::DsRef(s, span),
            Sexp::Char(c, _) => Sexp::Char(c, span),
        }
    }
}

/// Span-aware Sexp — an AST node with source location.
/// Use this when you need error messages with source locations.
/// Phase 2 goal: merge this into Sexp itself.
#[derive(Debug, Clone)]
pub struct SpannedSexp {
    pub node: Sexp,
    pub span: Span,
}

impl SpannedSexp {
    pub fn new(node: Sexp, span: Span) -> Self {
        SpannedSexp { node, span }
    }

    pub fn dummy(node: Sexp) -> Self {
        SpannedSexp {
            node,
            span: Span::DUMMY,
        }
    }
}

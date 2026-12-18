//! ADR-080 — the documentation payload a value carries.
//!
//! The docstring contract is *comment attachment*: a `;;` comment block
//! written immediately above a definition is that definition's
//! documentation. The attachment rules live in the reader layer
//! ([`crate::reader::doc`]); this module owns the payload that travels
//! with a value and the readers that find it.
//!
//! Representation contract (ADR-077/ADR-080 §8): the body text is a
//! heap-allocated record — an `Arc<String>` handle shared by every alias
//! of the value — so a doc never widens `sizeof(Value)` (ADR-040) and
//! never lands in the operand stack layout.
//!
//! The body is *pure text*: the `;;` prefixes and the `#+DOC_FORMAT:`
//! header are stripped when the block is attached. The language never
//! parses the body — the summary convention (first non-empty line) is a
//! convention, not a grammar.

use std::sync::Arc;

use crate::value::Value;
use crate::zos::object::ZosObject;

/// ADR-047/ADR-080: the declared body format of a documentation block.
/// The format is declared, never guessed. `Unknown` is the native
/// registration face: a Rust doc string is not an Org/Markdown source,
/// so its format stays explicitly unknown (ADR-080 §5).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DocFormat {
    Org,
    Markdown,
    /// Explicitly unknown — the native registration face.
    Unknown,
}

impl DocFormat {
    /// Parse a declared `#+DOC_FORMAT:` value. `None` for an unknown
    /// value: the caller raises the typed error, never a silent
    /// fallback.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "org" => Some(DocFormat::Org),
            "markdown" => Some(DocFormat::Markdown),
            _ => None,
        }
    }

    /// The keyword the describe face reports; `None` when the format is
    /// explicitly unknown.
    pub fn keyword(self) -> Option<&'static str> {
        match self {
            DocFormat::Org => Some("org"),
            DocFormat::Markdown => Some("markdown"),
            DocFormat::Unknown => None,
        }
    }
}

/// The documentation payload carried by a value (ADR-080).
///
/// `text` is the pure body: `;;` prefixes and the format header are
/// stripped at attachment time. `format` is the *declared* body format.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Doc {
    /// Pure text body.
    pub text: Arc<String>,
    /// The declared body format.
    pub format: DocFormat,
}

impl Doc {
    pub fn new(text: impl Into<String>, format: DocFormat) -> Self {
        Doc {
            text: Arc::new(text.into()),
            format,
        }
    }

    /// The summary convention (ADR-080 §4): the first non-empty line of
    /// the body. A convention the tools adopt, not a structure the
    /// language parses — the whole body stays one text.
    pub fn summary(&self) -> &str {
        self.text
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or("")
    }

    /// The body as a plain string slice.
    pub fn as_str(&self) -> &str {
        &self.text
    }
}

/// Read a documentation payload out of an artifact's JSON (ADR-080).
///
/// An empty string is the *stripped* marker: the artifact kept the
/// slot but not the text, which is what separates "the doc was removed
/// on purpose" (`:missing`) from "there was never a doc" (`:unknown`).
#[cfg(feature = "json")]
pub fn from_payload(value: &serde_json::Value) -> Option<Doc> {
    let text = value.as_str()?;
    Some(Doc::new(text.to_string(), DocFormat::Unknown))
}

/// Whether a form's attached documentation lifts onto a value
/// (ADR-080 §3, the def-family lifting table).
///
/// The table is closed: a def form outside it (`defpackage`, `require`,
/// `export`, `defsyntax`) keeps its documentation in the syntax layer
/// only, and evaluation never lifts it. ADR-096 S2 retired `defn`; the
/// only named function form is `defun`.
pub fn lifts_doc(name: &str) -> bool {
    matches!(
        name,
        "def"
            | "defun"
            | "defmacro"
            | "defvar"
            | "defparameter"
            | "defconstant"
            | "defclass"
            | "defgeneric"
            | "defmethod"
            | "%defun"
            | "%defvar"
            | "%defparameter"
            | "%defconstant"
            | "%defclass"
            | "%defgeneric"
            | "%defmethod"
            | "%define-layer"
            | "%define-assembly"
            | "module"
    )
}

/// The documentation a value carries, if any (ADR-080 §2: the doc
/// belongs to the value, not to the name — aliases share one payload).
///
/// Natives are the same contract under a different source: the
/// registration-point string is the doc, and its format stays
/// explicitly unknown.
pub fn value_documentation(value: &Value) -> Option<Doc> {
    match value {
        Value::Function(function) => function.doc.borrow().clone(),
        Value::Macro(mac) => mac.doc.borrow().clone(),
        Value::NativeFunction(native) => native
            .metadata()
            .map(|meta| Doc::new(meta.doc, DocFormat::Unknown)),
        Value::Object(object) => object_documentation(object.inner()),
        _ => None,
    }
}

/// The documentation carried by a ZOS object: a generic function's own
/// doc, or the doc of the class an instance belongs to.
fn object_documentation(object: &dyn ZosObject) -> Option<Doc> {
    if let Some(gf) = crate::zos::gf::gf_shared(object) {
        return gf.doc.borrow().clone();
    }
    if let Some(instance) = object.as_any().downcast_ref::<crate::value::ZosInstance>() {
        return instance.header.class.doc.borrow().clone();
    }
    None
}

/// Replace the documentation a value carries, when the value has a
/// place to keep one. `None` for a value shape that owns no doc slot
/// (a plain integer, a string) — the caller then falls back to the
/// binding side table.
pub fn set_value_documentation(value: &Value, doc: Option<Doc>) -> bool {
    match value {
        Value::Function(function) => {
            *function.doc.borrow_mut() = doc;
            true
        }
        Value::Macro(mac) => {
            *mac.doc.borrow_mut() = doc;
            true
        }
        Value::Object(object) => set_object_documentation(object.inner(), doc),
        _ => false,
    }
}

/// The doc slot of a ZOS object: a generic function or a class.
fn set_object_documentation(object: &dyn ZosObject, doc: Option<Doc>) -> bool {
    if let Some(gf) = crate::zos::gf::gf_shared(object) {
        *gf.doc.borrow_mut() = doc;
        return true;
    }
    if let Some(instance) = object.as_any().downcast_ref::<crate::value::ZosInstance>() {
        *instance.header.class.doc.borrow_mut() = doc;
        return true;
    }
    false
}

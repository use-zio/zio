//! Canonical JSON wire format with bounded, fail-closed validation.

use std::sync::Arc;

use im::Vector;
use serde::{Deserialize, Serialize};

use crate::error::EvalError;
use crate::value::Value;

use super::*;

// ─── Wire format ────────────────────────────────────────────────────────

/// Lightweight, zero-`serde_json` JSON-compatible value tree used for
/// capture descriptors on `WireFunction` and host process spawn configs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub(crate) enum WireValue {
    Null,
    Bool(bool),
    Int(i64),
    UInt(u64),
    Float(f64),
    String(String),
    Array(Vec<WireValue>),
    Object(std::collections::BTreeMap<String, WireValue>),
}

impl WireValue {
    pub(crate) fn from_value(value: &Value) -> Result<Self, EvalError> {
        match value {
            Value::Nil => Ok(WireValue::Null),
            Value::Boolean(b) => Ok(WireValue::Bool(*b)),
            Value::Integer(i) => Ok(WireValue::Int(*i)),
            Value::BigInt(n) => {
                use num_traits::ToPrimitive;
                if let Some(i) = n.to_i64() {
                    Ok(WireValue::Int(i))
                } else if let Some(u) = n.to_u64() {
                    Ok(WireValue::UInt(u))
                } else {
                    Err(EvalError::custom(format!(
                        "wire value: bigint out of range: {n}"
                    )))
                }
            }
            Value::Float(v) => {
                if v.is_finite() {
                    Ok(WireValue::Float(*v))
                } else {
                    Err(EvalError::custom(
                        "cannot serialize NaN or Infinity to JSON",
                    ))
                }
            }
            Value::String(s) => Ok(WireValue::String((s.clone()).to_string())),
            Value::Keyword(k) => Ok(WireValue::String((k.clone()).to_string())),
            Value::Symbol(sym) => Ok(WireValue::String((sym.clone()).to_string())),
            Value::Char(c) => Ok(WireValue::String(c.to_string())),
            seq if seq.seq_items().is_some() => {
                let items = seq.seq_items().unwrap();
                let arr = items
                    .iter()
                    .map(Self::from_value)
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(WireValue::Array(arr))
            }
            Value::Map(map) => {
                let mut obj = std::collections::BTreeMap::new();
                for (k, v) in map.iter() {
                    let key = match k {
                        Value::String(s) => s.to_string(),
                        Value::Keyword(s) | Value::Symbol(s) => s.to_string(),
                        other => {
                            return Err(EvalError::type_error(
                                "string/keyword/symbol map key",
                                other.value_type(),
                            ));
                        }
                    };
                    obj.insert(key, Self::from_value(v)?);
                }
                Ok(WireValue::Object(obj))
            }
            other => Err(EvalError::custom(format!(
                "cannot encode {} as wire value",
                other.value_type()
            ))),
        }
    }

    pub(crate) fn to_value(&self) -> Result<Value, EvalError> {
        match self {
            WireValue::Null => Ok(Value::Nil),
            WireValue::Bool(b) => Ok(Value::Boolean(*b)),
            WireValue::Int(i) => Ok(Value::Integer(*i)),
            WireValue::UInt(u) => i64::try_from(*u)
                .map(Value::Integer)
                .map_err(|_| EvalError::custom(format!("JSON integer out of i64 range: {u}"))),
            WireValue::Float(f) => Ok(Value::Float(*f)),
            WireValue::String(s) => Ok(Value::String((s.clone()).into())),
            WireValue::Array(arr) => {
                let items = arr
                    .iter()
                    .map(Self::to_value)
                    .collect::<Result<Vector<_>, _>>()?;
                Ok(Value::Vector(Arc::new(items)))
            }
            WireValue::Object(map) => {
                let mut out = im::HashMap::new();
                for (k, v) in map {
                    out.insert(Value::Keyword((k.clone()).into()), v.to_value()?);
                }
                Ok(Value::Map(std::sync::Arc::new(out)))
            }
        }
    }

    pub(crate) fn to_json_string(&self) -> String {
        let mut out = String::new();
        self.write_json(&mut out);
        out
    }

    fn write_json(&self, out: &mut String) {
        use std::fmt::Write;
        match self {
            WireValue::Null => out.push_str("null"),
            WireValue::Bool(true) => out.push_str("true"),
            WireValue::Bool(false) => out.push_str("false"),
            WireValue::Int(i) => {
                let _ = write!(out, "{i}");
            }
            WireValue::UInt(u) => {
                let _ = write!(out, "{u}");
            }
            WireValue::Float(f) => {
                if *f == 0.0 {
                    if f.is_sign_negative() {
                        out.push_str("-0.0");
                    } else {
                        out.push_str("0.0");
                    }
                } else {
                    let s = f.to_string();
                    out.push_str(&s);
                    if !s.contains('.') && !s.contains('e') && !s.contains('E') {
                        out.push_str(".0");
                    }
                }
            }
            WireValue::String(s) => {
                out.push_str(&crate::builtins::io::quote_json_string(s));
            }
            WireValue::Array(arr) => {
                out.push('[');
                for (idx, item) in arr.iter().enumerate() {
                    if idx > 0 {
                        out.push(',');
                    }
                    item.write_json(out);
                }
                out.push(']');
            }
            WireValue::Object(map) => {
                out.push('{');
                for (idx, (k, v)) in map.iter().enumerate() {
                    if idx > 0 {
                        out.push(',');
                    }
                    out.push_str(&crate::builtins::io::quote_json_string(k));
                    out.push(':');
                    v.write_json(out);
                }
                out.push('}');
            }
        }
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct WireModule {
    pub(super) version: u32,
    pub(super) name: String,
    pub(super) entry: usize,
    /// Serialized under a dashed name because Zio's own keyword keys use
    /// dashes; `:entry_name` would be a different key from the one the
    /// compiler writes.
    #[serde(rename = "entry-name")]
    pub(super) entry_name: Option<String>,
    pub(super) functions: Vec<WireFunction>,
    pub(super) constants: Vec<WireConstant>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) docs: Vec<WireDoc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) source: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct WireDoc {
    pub(super) text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) format: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct WireFunction {
    pub(super) name: Option<String>,
    pub(super) params: Vec<String>,
    pub(super) rest: Option<String>,
    /// ADR-088 §1.1: the `&state` descriptor locals of a clause function
    /// (see `FunctionRecord::state_locals`). Absent on every older
    /// artifact; decode defaults to empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) state_locals: Vec<u32>,
    pub(super) locals: usize,
    /// Lexical descriptors; shared runtime cells do not cross the artifact wire.
    pub(super) captures: Vec<WireValue>,
    pub(super) code: Vec<WireInstruction>,
    pub(super) debug: Vec<Option<(usize, usize)>>,
    /// The documentation of this definition (ADR-080). Absent when the
    /// function carries none; an empty string marks a documentation
    /// that was stripped from the artifact (`--strip-doc`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) doc: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "doc-format"
    )]
    pub(super) doc_format: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "op", content = "arg")]
pub(crate) enum WireInstruction {
    #[serde(rename = "const")]
    Const(usize),
    #[serde(rename = "pop")]
    Pop,
    #[serde(rename = "dup")]
    Dup,
    #[serde(rename = "local")]
    Local(usize),
    #[serde(rename = "capture")]
    Capture(usize),
    #[serde(rename = "store")]
    Store(usize),
    #[serde(rename = "store-capture")]
    StoreCapture(usize),
    #[serde(rename = "set-local")]
    SetLocal(usize),
    #[serde(rename = "bind")]
    Bind(usize),
    #[serde(rename = "declare")]
    Declare(usize, String, Option<BindingSource>),
    #[serde(rename = "global")]
    Global(String),
    #[serde(rename = "global-fn")]
    GlobalFn(String),
    #[serde(rename = "global-call")]
    GlobalCall(String),
    #[serde(rename = "head-not-function")]
    HeadNotFunction(String),
    #[serde(rename = "head-not-function-binding")]
    HeadNotFunctionBinding(BindingSource, String),
    #[serde(rename = "set-global")]
    SetGlobal(String),
    #[serde(rename = "define-begin")]
    DefineBegin(String),
    #[serde(rename = "define-begin-local")]
    DefineBeginLocal(usize, String),
    #[serde(rename = "define-if-unbound-begin")]
    DefineIfUnboundBegin(String, usize),
    #[serde(rename = "define")]
    Define(String),
    #[serde(rename = "define-fn")]
    DefineFn(String),
    #[serde(rename = "define-if-unbound")]
    DefineIfUnbound(String),
    #[serde(rename = "define-constant")]
    DefineConstant(String, Option<usize>),
    #[serde(rename = "define-constant-local")]
    DefineConstantLocal(usize, String),
    #[serde(rename = "head-not-callable")]
    HeadNotCallable,
    #[serde(rename = "jump")]
    Jump(usize),
    #[serde(rename = "jump-false")]
    JumpFalse(usize),
    #[serde(rename = "jump-true")]
    JumpTrue(usize),
    #[serde(rename = "closure")]
    Closure(usize),
    #[serde(rename = "call")]
    Call(usize),
    #[serde(rename = "tail-call")]
    TailCall(usize),
    #[serde(rename = "return")]
    Return,
    #[serde(rename = "call-cc")]
    CallCC(usize),
    #[serde(rename = "vector")]
    VectorN(usize),
    #[serde(rename = "set")]
    SetN(usize),
    #[serde(rename = "map")]
    MapN(usize),
    #[serde(rename = "quasi-conj")]
    QuasiConj(bool),
    #[serde(rename = "quasi-list")]
    QuasiList,
    #[serde(rename = "quasi-set")]
    QuasiSet,
    #[serde(rename = "handler")]
    Handler(Vec<WireCatchEntry>),
    #[serde(rename = "unhandler")]
    Unhandler,
    #[serde(rename = "clear-error")]
    ClearError,
    #[serde(rename = "with-handlers")]
    WithHandlers(usize),
    #[serde(rename = "end-with-handlers")]
    EndWithHandlers,
    #[serde(rename = "restart-case")]
    RestartCase(Vec<(String, usize, usize)>),
    #[serde(rename = "end-restart-case")]
    EndRestartCase,
    #[serde(rename = "unwind-protect")]
    UnwindProtect(Vec<usize>),
    #[serde(rename = "end-unwind-protect")]
    EndUnwindProtect,
    #[serde(rename = "dynamic-wind")]
    DynamicWind,
    #[serde(rename = "end-dynamic-wind")]
    EndDynamicWind,
    #[serde(rename = "with-extent")]
    WithExtent {
        /// 0 = `:each-exit`, 1 = `:once` (ADR-088 §5.1).
        cleanup: u8,
        /// 0 = `:allow`, 1 = `:deny`.
        reentry: u8,
    },
    #[serde(rename = "layer-begin")]
    LayerBegin {
        /// 0 = `:activate`, 1 = `:mask`, 2 = `:mask-all`.
        op: u8,
    },
    #[serde(rename = "layer-end")]
    LayerEnd,
    #[serde(rename = "effect-handler")]
    EffectHandler(usize),
    #[serde(rename = "set-effect-handler-return")]
    SetEffectHandlerReturn,
    #[serde(rename = "set-effect-handler-else")]
    SetEffectHandlerElse,
    #[serde(rename = "set-effect-handler-once")]
    SetEffectHandlerOnce(usize),
    #[serde(rename = "set-effect-handler-shallow")]
    SetEffectHandlerShallow,
    #[serde(rename = "run-effect-handler-return")]
    RunEffectHandlerReturn,
    #[serde(rename = "end-effect-handler-return")]
    EndEffectHandlerReturn,
    #[serde(rename = "perform")]
    Perform(usize),
    #[serde(rename = "end-effect-handler")]
    EndEffectHandler,
    #[serde(rename = "deliver-pending")]
    DeliverPending,
    #[serde(rename = "effect-handler-with-states")]
    EffectHandlerWithStates(usize, usize),
    #[serde(rename = "state-load")]
    StateLoad(usize),
    #[serde(rename = "state-store")]
    StateStore(usize),
    #[serde(rename = "extract-resume")]
    ExtractResume(usize, Vec<(u32, usize)>),
    #[serde(rename = "values")]
    Values(u32),
    #[serde(rename = "mv-bind")]
    MvBind(u32, u32),
    #[serde(rename = "mv-list")]
    MvList,
    #[serde(rename = "nth-value")]
    NthValue,
    #[serde(rename = "mv-collect")]
    MvCollect(usize),
    #[serde(rename = "mv-call")]
    MvCall,
    #[serde(rename = "mv-seal")]
    MvSeal,
    #[serde(rename = "signal")]
    Signal(usize),
    #[serde(rename = "invoke-restart")]
    InvokeRestart(usize),
    #[serde(rename = "find-restart")]
    FindRestart,
    #[serde(rename = "condition?")]
    ConditionQ,
    #[serde(rename = "metadata")]
    Metadata(String),
    #[serde(rename = "macro")]
    Macro(String),
    #[serde(rename = "macro-rules")]
    MacroRules(String),
    #[serde(rename = "module")]
    Module,
    #[serde(rename = "method")]
    Method,
    #[serde(rename = "class")]
    Class(usize),
    #[serde(rename = "documentation-name")]
    DocumentationName(String),
    #[serde(rename = "documentation-value")]
    DocumentationValue,
    #[serde(rename = "set-documentation-name")]
    SetDocumentationName(String),
    #[serde(rename = "set-documentation-value")]
    SetDocumentationValue,
    #[serde(rename = "attach-binding-doc")]
    AttachBindingDoc(String, usize),
    #[serde(rename = "attach-value-doc")]
    AttachValueDoc(usize),
    #[serde(rename = "attach-name-doc")]
    AttachNameDoc(String, usize),
    #[serde(rename = "attach-class-doc")]
    AttachClassDoc(Option<usize>, Vec<Option<usize>>),
    #[serde(rename = "method-doc")]
    MethodDoc(usize),
    #[serde(rename = "module-doc")]
    ModuleDoc(usize),
}

/// One catch-table entry on the wire (ADR-087 决定 2). Untagged so the
/// legacy category entry keeps its historical JSON shape byte for byte —
/// an older reader decodes every category-only artifact unchanged — while
/// a class selector entry is the additive two-element shape. The selector
/// VALUE never crosses the wire: the compiler evaluated it before the
/// `handler` instruction and the install pops it off the operand stack.
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
pub(crate) enum WireCatchEntry {
    /// `["category", target, binding?]` — the legacy shape.
    Category(String, usize, Option<String>),
    /// `[target, binding?]` — a class selector entry.
    Class(usize, Option<String>),
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind")]
pub(crate) enum WireConstant {
    #[serde(rename = "nil")]
    Nil,
    #[serde(rename = "boolean")]
    Boolean { value: bool },
    #[serde(rename = "integer")]
    Integer { value: i64 },
    #[serde(rename = "bigint")]
    BigInt { text: String },
    #[serde(rename = "float")]
    Float { bits: u64 },
    #[serde(rename = "string")]
    String { value: String },
    #[serde(rename = "symbol")]
    Symbol { value: String },
    #[serde(rename = "keyword")]
    Keyword { value: String },
    #[serde(rename = "char")]
    Char { value: String },
    #[serde(rename = "list")]
    List { value: Vec<usize> },
    #[serde(rename = "vector")]
    Vector { value: Vec<usize> },
    #[serde(rename = "set")]
    Set { value: Vec<usize> },
    #[serde(rename = "map")]
    Map { value: Vec<[usize; 2]> },
    /// ADR-053: spine indices followed by the final improper-tail index.
    #[serde(rename = "dotted")]
    Dotted { value: Vec<usize> },
    /// ADR-053: the exact `n/d` decimal text — the payload is the string
    /// itself, so the rational never crosses the wire through a float.
    #[serde(rename = "rational")]
    Rational { text: String },
    /// ADR-053: constant-table indices of the two REAL parts.
    #[serde(rename = "complex")]
    Complex { real: usize, imag: usize },
}

impl ModuleArtifact {
    /// Original source text embedded in this artifact, if any. Passive:
    /// never triggers span decoding (which would run the installed Zi
    /// reader), so the query service can read docs/positions from the
    /// artifact's own revision without executing code.
    pub fn source_text(&self) -> Option<&str> {
        self.source.as_ref().map(|source| source.text.as_str())
    }

    /// The SourceMap identity this artifact's source was registered under
    /// without decoding spans (e.g. pre-seeded by a compilation guard),
    /// when that registration belongs to the live map `source_map`. The
    /// exact `Weak` pointer match, never the filename's newest revision:
    /// a later redefinition of the same name must not borrow a newer
    /// source. Absent for wire-restored artifacts whose provenance never
    /// ran `bind`, or when the artifact was bound under a different map.
    pub(crate) fn source_revision(
        &self,
        source_map: &Arc<crate::span::SourceMap>,
    ) -> Option<usize> {
        self.source
            .as_ref()?
            .registrations
            .borrow()
            .iter()
            .find(|(map, _)| {
                map.strong_count() != 0 && std::ptr::eq(map.as_ptr(), Arc::as_ptr(source_map))
            })
            .map(|(_, id)| id.0)
    }

    /// Canonical wire JSON for this artifact — the one format the image
    /// encoder references instead of copying instructions.
    #[cfg(feature = "json")]
    pub fn to_wire_json(&self) -> Result<String, EvalError> {
        let wire = self.to_wire()?;
        serde_json::to_string(&wire)
            .map_err(|error| EvalError::custom(format!("serialize: {error}")))
    }

    /// The documentation of every function in the artifact, read from
    /// the artifact's own source text (ADR-080).
    ///
    /// A compiled artifact knows its function's source position but not
    /// the extent of the definition it came from, so the enclosing form
    /// is looked up in the source text the wire already carries. This
    /// is the post-hoc fallback ADR-080 keeps for artifacts that
    /// predate the value-borne documentation.
    fn function_docs(&self) -> Vec<Option<String>> {
        let empty = vec![None; self.functions.len()];
        let Some(source) = self.source.as_ref() else {
            return empty;
        };
        let text = &source.text;
        let source_id = crate::span::SourceId(0);
        let Ok(forms) = crate::reader::reader::read_program_with_source(text, source_id) else {
            return empty;
        };
        self.functions
            .iter()
            .map(|record| {
                // Only named definitions lift doc; anonymous `fn`s never lift.
                record.name.as_deref()?;
                let (line, col) = record.debug.iter().find_map(|entry| *entry)?;
                let offset = crate::reader::doc::byte_offset(text, line, col)?;
                crate::reader::doc::doc_at(text, source_id, &forms, offset)
                    .map(|doc| doc.text.to_string())
            })
            .collect()
    }

    pub(crate) fn to_wire(&self) -> Result<WireModule, EvalError> {
        let docs = self.function_docs();
        Ok(WireModule {
            version: self.version,
            name: self.name.clone(),
            entry: self.entry,
            entry_name: self.entry_name.clone(),
            source: self.source.as_ref().map(|source| source.text.clone()),
            functions: self
                .functions
                .iter()
                .enumerate()
                .map(|(index, f)| -> Result<WireFunction, EvalError> {
                    Ok(WireFunction {
                        name: f.name.clone(),
                        params: f.params.iter().cloned().collect(),
                        rest: f.rest.clone(),
                        locals: f.locals,
                        state_locals: f.state_locals.clone(),
                        captures: f
                            .captures
                            .iter()
                            .map(|value| {
                                WireValue::from_value(value)
                                    .map_err(|error| EvalError::custom(format!("capture: {error}")))
                            })
                            .collect::<Result<_, _>>()?,
                        code: f
                            .code
                            .iter()
                            .map(|i| instruction_to_wire(i, &self.slots))
                            .collect(),
                        debug: f.debug.iter().cloned().collect(),
                        doc: f.doc.clone().or_else(|| docs.get(index).cloned().flatten()),
                        doc_format: f
                            .doc_format
                            .and_then(|fmt| fmt.keyword())
                            .map(str::to_string),
                    })
                })
                .collect::<Result<_, _>>()?,
            constants: self.constants.iter().map(constant_to_wire).collect(),
            docs: self
                .docs
                .iter()
                .map(|doc| WireDoc {
                    text: doc.text.to_string(),
                    format: doc.format.keyword().map(str::to_string),
                })
                .collect(),
        })
    }

    pub(crate) fn from_wire(w: &WireModule) -> Result<Self, EvalError> {
        // Bounded validation: refuse obviously hostile artifacts.
        const MAX_CONSTANTS: usize = 1 << 20;
        const MAX_FUNCTIONS: usize = 1 << 16;
        const MAX_CODE_PER_FN: usize = 1 << 20;
        if w.version != MODULE_VERSION {
            return Err(EvalError::custom(if w.version < MODULE_VERSION {
                format!(
                    "artifact wire format version {} predates the v0.1 syntax switch \
                     (ADR-096/097/098); this runtime reads version {MODULE_VERSION} only. \
                     Recompile the source with the current compiler — an old artifact is \
                     never reinterpreted",
                    w.version
                )
            } else {
                format!(
                    "artifact wire format version {} was written by a newer compiler than \
                     this runtime, which reads version {MODULE_VERSION}; upgrade the runtime",
                    w.version
                )
            }));
        }
        if w.functions.len() > MAX_FUNCTIONS {
            return Err(EvalError::custom(format!(
                "function count {} exceeds ceiling {MAX_FUNCTIONS}",
                w.functions.len()
            )));
        }
        if w.constants.len() > MAX_CONSTANTS {
            return Err(EvalError::custom(format!(
                "constant count {} exceeds ceiling {MAX_CONSTANTS}",
                w.constants.len()
            )));
        }
        let mut functions: Vec<FunctionRecord> = Vec::new();
        // The wire carries global names, never slot indices; slots are
        // re-allocated in deterministic decode order (ADR-039).
        let mut slots: Vec<GlobalSlot> = Vec::new();
        for (i, f) in w.functions.iter().enumerate() {
            if f.code.len() > MAX_CODE_PER_FN {
                return Err(EvalError::custom(format!(
                    "function[{i}] code length {} exceeds ceiling",
                    f.code.len()
                )));
            }
            // P-2 (PF-5): decode straight into the contiguous slice the
            // artifact stores — same deterministic order, no RRB tree.
            let mut code: Vec<Instruction> = Vec::new();
            for instr in f.code.iter() {
                code.push(wire_to_instruction(instr, &mut slots)?);
            }
            let doc_format = match &f.doc_format {
                Some(fmt) => Some(crate::doc::DocFormat::parse(fmt).ok_or_else(|| {
                    EvalError::custom(format!("unknown doc format on wire: {fmt}"))
                })?),
                None => None,
            };
            let record = FunctionRecord {
                name: f.name.clone(),
                params: f.params.iter().cloned().collect(),
                rest: f.rest.clone(),
                locals: f.locals,
                state_locals: f.state_locals.clone(),
                captures: f
                    .captures
                    .iter()
                    .map(capture_from_wire)
                    .collect::<Result<_, _>>()?,
                code: code.into_boxed_slice(),
                debug: f.debug.iter().cloned().collect(),
                doc: f.doc.clone(),
                doc_format,
            };
            validate_declarations(&record)?;
            functions.push(record);
        }
        let mut constants: Vec<Constant> = Vec::new();
        for c in w.constants.iter() {
            constants.push(wire_to_constant(c)?);
        }
        let mut docs: Vec<crate::doc::Doc> = Vec::with_capacity(w.docs.len());
        for d in w.docs.iter() {
            let format = match &d.format {
                Some(fmt) => crate::doc::DocFormat::parse(fmt).ok_or_else(|| {
                    EvalError::custom(format!("unknown doc format on wire: {fmt}"))
                })?,
                None => crate::doc::DocFormat::Unknown,
            };
            docs.push(crate::doc::Doc::new(d.text.clone(), format));
        }
        if w.entry >= functions.len() {
            return Err(EvalError::invalid_form(format!(
                "entry function index {} out of range",
                w.entry
            )));
        }
        for record in functions.iter() {
            validate_function(
                record,
                functions.len(),
                constants.len(),
                slots.len(),
                docs.len(),
            )?;
        }
        Ok(ModuleArtifact {
            version: w.version,
            name: w.name.clone(),
            entry: w.entry,
            functions: functions.into_boxed_slice(),
            constants: constants.into_boxed_slice(),
            docs: docs.into_boxed_slice(),
            entry_name: w.entry_name.clone(),
            source: w
                .source
                .as_ref()
                .map(|text| Arc::new(SourceProvenance::new(text.clone()))),
            slots,
            #[cfg(all(feature = "jit", target_arch = "x86_64", unix))]
            jit_cache: std::cell::RefCell::new(crate::vm::jit::ModuleJitCache::default()),
        })
    }
}

pub(crate) fn instruction_to_wire(i: &Instruction, slots: &[GlobalSlot]) -> WireInstruction {
    match i {
        Instruction::Const(n) => WireInstruction::Const(*n),
        Instruction::Pop => WireInstruction::Pop,
        Instruction::Dup => WireInstruction::Dup,
        Instruction::Local(n) => WireInstruction::Local(*n),
        Instruction::Capture(n) => WireInstruction::Capture(*n),
        Instruction::Store(n) => WireInstruction::Store(*n),
        Instruction::StoreCapture(n) => WireInstruction::StoreCapture(*n),
        Instruction::SetLocal(n) => WireInstruction::SetLocal(*n),
        Instruction::Bind(n) => WireInstruction::Bind(*n),
        Instruction::Declare(boxed) => {
            let (index, name, fallback) = &**boxed;
            WireInstruction::Declare(*index, name.clone(), fallback.clone())
        }
        Instruction::Global(index) => WireInstruction::Global(
            slots
                .get(*index as usize)
                .map(|slot| slot.name.clone())
                .unwrap_or_default(),
        ),
        Instruction::GlobalFn(index) => WireInstruction::GlobalFn(
            slots
                .get(*index as usize)
                .map(|slot| slot.name.clone())
                .unwrap_or_default(),
        ),
        Instruction::GlobalCall(index) => WireInstruction::GlobalCall(
            slots
                .get(*index as usize)
                .map(|slot| slot.name.clone())
                .unwrap_or_default(),
        ),
        Instruction::HeadNotFunction(name) => WireInstruction::HeadNotFunction((**name).clone()),
        Instruction::HeadNotFunctionBinding(boxed) => {
            let (source, name) = &**boxed;
            WireInstruction::HeadNotFunctionBinding(source.clone(), name.clone())
        }
        Instruction::SetGlobal(s) => WireInstruction::SetGlobal((**s).clone()),
        Instruction::DefineBegin(s) => WireInstruction::DefineBegin((**s).clone()),
        Instruction::DefineBeginLocal(boxed) => {
            let (slot, s) = &**boxed;
            WireInstruction::DefineBeginLocal(*slot, s.clone())
        }
        Instruction::DefineIfUnboundBegin(boxed) => {
            let (s, target) = &**boxed;
            WireInstruction::DefineIfUnboundBegin(s.clone(), *target)
        }
        Instruction::Define(s) => WireInstruction::Define((**s).clone()),
        Instruction::DefineFn(s) => WireInstruction::DefineFn((**s).clone()),
        Instruction::DefineIfUnbound(s) => WireInstruction::DefineIfUnbound((**s).clone()),
        Instruction::DefineConstant(boxed) => {
            let (s, doc) = &**boxed;
            WireInstruction::DefineConstant(s.clone(), *doc)
        }
        Instruction::DefineConstantLocal(boxed) => {
            let (slot, s) = &**boxed;
            WireInstruction::DefineConstantLocal(*slot, s.clone())
        }
        Instruction::HeadNotCallable => WireInstruction::HeadNotCallable,
        Instruction::Jump(n) => WireInstruction::Jump(*n),
        Instruction::JumpFalse(n) => WireInstruction::JumpFalse(*n),
        Instruction::JumpTrue(n) => WireInstruction::JumpTrue(*n),
        Instruction::Closure(n) => WireInstruction::Closure(*n),
        Instruction::Call(n) => WireInstruction::Call(*n),
        Instruction::TailCall(n) => WireInstruction::TailCall(*n),
        Instruction::Return => WireInstruction::Return,
        Instruction::CallCC(resume) => WireInstruction::CallCC(*resume),
        Instruction::VectorN(n) => WireInstruction::VectorN(*n),
        Instruction::SetN(n) => WireInstruction::SetN(*n),
        Instruction::MapN(n) => WireInstruction::MapN(*n),
        Instruction::QuasiConj(splice) => WireInstruction::QuasiConj(*splice),
        Instruction::QuasiList => WireInstruction::QuasiList,
        Instruction::QuasiSet => WireInstruction::QuasiSet,
        Instruction::Handler(table) => WireInstruction::Handler(
            table
                .iter()
                .map(|(selector, target, binding)| match selector {
                    CatchSelector::Category(name) => {
                        WireCatchEntry::Category(name.clone(), *target, binding.clone())
                    }
                    CatchSelector::Class => WireCatchEntry::Class(*target, binding.clone()),
                })
                .collect(),
        ),
        Instruction::Unhandler => WireInstruction::Unhandler,
        Instruction::ClearError => WireInstruction::ClearError,
        Instruction::WithHandlers(n) => WireInstruction::WithHandlers(*n),
        Instruction::EndWithHandlers => WireInstruction::EndWithHandlers,
        Instruction::RestartCase(table) => WireInstruction::RestartCase((**table).clone()),
        Instruction::EndRestartCase => WireInstruction::EndRestartCase,
        Instruction::UnwindProtect(fns) => WireInstruction::UnwindProtect((**fns).clone()),
        Instruction::EndUnwindProtect => WireInstruction::EndUnwindProtect,
        Instruction::DynamicWind => WireInstruction::DynamicWind,
        Instruction::EndDynamicWind => WireInstruction::EndDynamicWind,
        Instruction::EffectHandler(n) => WireInstruction::EffectHandler(*n),
        Instruction::WithExtent(cleanup, reentry) => WireInstruction::WithExtent {
            cleanup: cleanup.code(),
            reentry: reentry.code(),
        },
        Instruction::LayerBegin(op) => WireInstruction::LayerBegin { op: op.code() },
        Instruction::LayerEnd => WireInstruction::LayerEnd,
        Instruction::SetEffectHandlerReturn => WireInstruction::SetEffectHandlerReturn,
        Instruction::SetEffectHandlerElse => WireInstruction::SetEffectHandlerElse,
        Instruction::SetEffectHandlerOnce(n) => WireInstruction::SetEffectHandlerOnce(*n),
        Instruction::SetEffectHandlerShallow => WireInstruction::SetEffectHandlerShallow,
        Instruction::RunEffectHandlerReturn => WireInstruction::RunEffectHandlerReturn,
        Instruction::EndEffectHandlerReturn => WireInstruction::EndEffectHandlerReturn,
        Instruction::Perform(n) => WireInstruction::Perform(*n),
        Instruction::EndEffectHandler => WireInstruction::EndEffectHandler,
        Instruction::DeliverPending => WireInstruction::DeliverPending,
        Instruction::EffectHandlerWithStates(boxed) => {
            let (clauses, states) = &**boxed;
            WireInstruction::EffectHandlerWithStates(*clauses, *states)
        }
        Instruction::StateLoad(n) => WireInstruction::StateLoad(*n),
        Instruction::StateStore(n) => WireInstruction::StateStore(*n),
        Instruction::ExtractResume(boxed) => {
            let (cont, states) = &**boxed;
            WireInstruction::ExtractResume(*cont, states.clone())
        }

        Instruction::Values(n) => WireInstruction::Values(*n),
        Instruction::MvBind(first, count) => WireInstruction::MvBind(*first, *count),
        Instruction::MvList => WireInstruction::MvList,
        Instruction::NthValue => WireInstruction::NthValue,
        Instruction::MvCollect(slot) => WireInstruction::MvCollect(*slot),
        Instruction::MvCall => WireInstruction::MvCall,
        Instruction::MvSeal => WireInstruction::MvSeal,
        Instruction::Signal(n) => WireInstruction::Signal(*n),
        Instruction::InvokeRestart(n) => WireInstruction::InvokeRestart(*n),
        Instruction::FindRestart => WireInstruction::FindRestart,
        Instruction::ConditionQ => WireInstruction::ConditionQ,
        Instruction::Metadata(s) => WireInstruction::Metadata((**s).clone()),
        Instruction::Macro(s) => WireInstruction::Macro((**s).clone()),
        Instruction::MacroRules(s) => WireInstruction::MacroRules((**s).clone()),
        Instruction::Module => WireInstruction::Module,
        Instruction::Method => WireInstruction::Method,
        Instruction::Class(n) => WireInstruction::Class(*n),
        Instruction::DocumentationName(s) => WireInstruction::DocumentationName((**s).clone()),
        Instruction::DocumentationValue => WireInstruction::DocumentationValue,
        Instruction::SetDocumentationName(s) => {
            WireInstruction::SetDocumentationName((**s).clone())
        }
        Instruction::SetDocumentationValue => WireInstruction::SetDocumentationValue,
        Instruction::AttachBindingDoc(boxed) => {
            let (name, idx) = &**boxed;
            WireInstruction::AttachBindingDoc(name.clone(), *idx)
        }
        Instruction::AttachValueDoc(idx) => WireInstruction::AttachValueDoc(*idx),
        Instruction::AttachNameDoc(boxed) => {
            let (name, idx) = &**boxed;
            WireInstruction::AttachNameDoc(name.clone(), *idx)
        }
        Instruction::AttachClassDoc(boxed) => {
            let (class_doc, slot_docs) = &**boxed;
            WireInstruction::AttachClassDoc(*class_doc, slot_docs.clone())
        }
        Instruction::MethodDoc(idx) => WireInstruction::MethodDoc(*idx),
        Instruction::ModuleDoc(idx) => WireInstruction::ModuleDoc(*idx),
    }
}

pub(crate) fn wire_to_instruction(
    w: &WireInstruction,
    slots: &mut Vec<GlobalSlot>,
) -> Result<Instruction, EvalError> {
    Ok(match w {
        WireInstruction::Const(n) => Instruction::Const(*n),
        WireInstruction::Pop => Instruction::Pop,
        WireInstruction::Dup => Instruction::Dup,
        WireInstruction::Local(n) => Instruction::Local(*n),
        WireInstruction::Capture(n) => Instruction::Capture(*n),
        WireInstruction::Store(n) => Instruction::Store(*n),
        WireInstruction::StoreCapture(n) => Instruction::StoreCapture(*n),
        WireInstruction::SetLocal(n) => Instruction::SetLocal(*n),
        WireInstruction::Bind(n) => Instruction::Bind(*n),
        WireInstruction::Declare(index, name, fallback) => {
            Instruction::Declare(Box::new((*index, name.clone(), fallback.clone())))
        }
        WireInstruction::Global(s) => {
            Instruction::Global(alloc_global_slot(slots, s, SlotNs::Value)?)
        }
        WireInstruction::GlobalFn(s) => {
            Instruction::GlobalFn(alloc_global_slot(slots, s, SlotNs::Fn)?)
        }
        WireInstruction::GlobalCall(s) => {
            Instruction::GlobalCall(alloc_global_slot(slots, s, SlotNs::Call)?)
        }
        WireInstruction::HeadNotFunction(name) => {
            Instruction::HeadNotFunction(Box::new(name.clone()))
        }
        WireInstruction::HeadNotFunctionBinding(source, name) => {
            Instruction::HeadNotFunctionBinding(Box::new((source.clone(), name.clone())))
        }
        WireInstruction::SetGlobal(s) => Instruction::SetGlobal(Box::new(s.clone())),
        WireInstruction::DefineBegin(s) => Instruction::DefineBegin(Box::new(s.clone())),
        WireInstruction::DefineBeginLocal(slot, s) => {
            Instruction::DefineBeginLocal(Box::new((*slot, s.clone())))
        }
        WireInstruction::DefineIfUnboundBegin(s, target) => {
            Instruction::DefineIfUnboundBegin(Box::new((s.clone(), *target)))
        }
        WireInstruction::Define(s) => Instruction::Define(Box::new(s.clone())),
        WireInstruction::DefineFn(s) => Instruction::DefineFn(Box::new(s.clone())),
        WireInstruction::DefineIfUnbound(s) => Instruction::DefineIfUnbound(Box::new(s.clone())),
        WireInstruction::DefineConstant(s, doc) => {
            Instruction::DefineConstant(Box::new((s.clone(), *doc)))
        }
        WireInstruction::DefineConstantLocal(slot, s) => {
            Instruction::DefineConstantLocal(Box::new((*slot, s.clone())))
        }
        WireInstruction::HeadNotCallable => Instruction::HeadNotCallable,
        WireInstruction::Jump(n) => Instruction::Jump(*n),
        WireInstruction::JumpFalse(n) => Instruction::JumpFalse(*n),
        WireInstruction::JumpTrue(n) => Instruction::JumpTrue(*n),
        WireInstruction::Closure(n) => Instruction::Closure(*n),
        WireInstruction::Call(n) => Instruction::Call(*n),
        WireInstruction::TailCall(n) => Instruction::TailCall(*n),
        WireInstruction::Return => Instruction::Return,
        WireInstruction::CallCC(resume) => Instruction::CallCC(*resume),
        WireInstruction::VectorN(n) => Instruction::VectorN(*n),
        WireInstruction::SetN(n) => Instruction::SetN(*n),
        WireInstruction::MapN(n) => Instruction::MapN(*n),
        WireInstruction::QuasiConj(splice) => Instruction::QuasiConj(*splice),
        WireInstruction::QuasiList => Instruction::QuasiList,
        WireInstruction::QuasiSet => Instruction::QuasiSet,
        WireInstruction::Handler(t) => {
            let mut table = Vec::with_capacity(t.len());
            for entry in t.iter() {
                match entry {
                    WireCatchEntry::Category(name, target, binding) => table.push((
                        CatchSelector::Category(name.clone()),
                        *target,
                        binding.clone(),
                    )),
                    WireCatchEntry::Class(target, binding) => {
                        table.push((CatchSelector::Class, *target, binding.clone()))
                    }
                }
            }
            Instruction::Handler(Box::new(table))
        }
        WireInstruction::Unhandler => Instruction::Unhandler,
        WireInstruction::ClearError => Instruction::ClearError,
        WireInstruction::WithHandlers(n) => Instruction::WithHandlers(*n),
        WireInstruction::EndWithHandlers => Instruction::EndWithHandlers,
        WireInstruction::RestartCase(t) => {
            let mut table = Vec::with_capacity(t.len());
            for (name, arity, target) in t.iter() {
                table.push((name.clone(), *arity, *target));
            }
            Instruction::RestartCase(Box::new(table))
        }
        WireInstruction::EndRestartCase => Instruction::EndRestartCase,
        WireInstruction::UnwindProtect(fns) => Instruction::UnwindProtect(Box::new(fns.clone())),
        WireInstruction::EndUnwindProtect => Instruction::EndUnwindProtect,
        WireInstruction::DynamicWind => Instruction::DynamicWind,
        WireInstruction::EndDynamicWind => Instruction::EndDynamicWind,
        WireInstruction::EffectHandler(n) => Instruction::EffectHandler(*n),
        WireInstruction::WithExtent { cleanup, reentry } => Instruction::WithExtent(
            super::types::ExtentCleanup::from_code(*cleanup).ok_or_else(|| {
                EvalError::invalid_form(format!("unknown extent cleanup code {cleanup}"))
            })?,
            super::types::ExtentReentry::from_code(*reentry).ok_or_else(|| {
                EvalError::invalid_form(format!("unknown extent reentry code {reentry}"))
            })?,
        ),
        WireInstruction::LayerBegin { op } => Instruction::LayerBegin(
            super::types::LayerOp::from_code(*op)
                .ok_or_else(|| EvalError::invalid_form(format!("unknown layer op code {op}")))?,
        ),
        WireInstruction::LayerEnd => Instruction::LayerEnd,
        WireInstruction::SetEffectHandlerReturn => Instruction::SetEffectHandlerReturn,
        WireInstruction::SetEffectHandlerElse => Instruction::SetEffectHandlerElse,
        WireInstruction::SetEffectHandlerOnce(n) => Instruction::SetEffectHandlerOnce(*n),
        WireInstruction::SetEffectHandlerShallow => Instruction::SetEffectHandlerShallow,
        WireInstruction::RunEffectHandlerReturn => Instruction::RunEffectHandlerReturn,
        WireInstruction::EndEffectHandlerReturn => Instruction::EndEffectHandlerReturn,
        WireInstruction::Perform(n) => Instruction::Perform(*n),
        WireInstruction::EndEffectHandler => Instruction::EndEffectHandler,
        WireInstruction::DeliverPending => Instruction::DeliverPending,
        WireInstruction::EffectHandlerWithStates(clauses, states) => {
            Instruction::EffectHandlerWithStates(Box::new((*clauses, *states)))
        }
        WireInstruction::StateLoad(n) => Instruction::StateLoad(*n),
        WireInstruction::StateStore(n) => Instruction::StateStore(*n),
        WireInstruction::ExtractResume(cont, states) => {
            Instruction::ExtractResume(Box::new((*cont, states.clone())))
        }

        WireInstruction::Values(n) => Instruction::Values(*n),
        WireInstruction::MvBind(first, count) => Instruction::MvBind(*first, *count),
        WireInstruction::MvList => Instruction::MvList,
        WireInstruction::NthValue => Instruction::NthValue,
        WireInstruction::MvCollect(slot) => Instruction::MvCollect(*slot),
        WireInstruction::MvCall => Instruction::MvCall,
        WireInstruction::MvSeal => Instruction::MvSeal,
        WireInstruction::Signal(n) => Instruction::Signal(*n),
        WireInstruction::InvokeRestart(n) => Instruction::InvokeRestart(*n),
        WireInstruction::FindRestart => Instruction::FindRestart,
        WireInstruction::ConditionQ => Instruction::ConditionQ,
        WireInstruction::Metadata(s) => Instruction::Metadata(Box::new(s.clone())),
        WireInstruction::Macro(s) => Instruction::Macro(Box::new(s.clone())),
        WireInstruction::MacroRules(s) => Instruction::MacroRules(Box::new(s.clone())),
        WireInstruction::Module => Instruction::Module,
        WireInstruction::Method => Instruction::Method,
        WireInstruction::Class(n) => Instruction::Class(*n),
        WireInstruction::DocumentationName(s) => {
            Instruction::DocumentationName(Box::new(s.clone()))
        }
        WireInstruction::DocumentationValue => Instruction::DocumentationValue,
        WireInstruction::SetDocumentationName(s) => {
            Instruction::SetDocumentationName(Box::new(s.clone()))
        }
        WireInstruction::SetDocumentationValue => Instruction::SetDocumentationValue,
        WireInstruction::AttachBindingDoc(name, idx) => {
            Instruction::AttachBindingDoc(Box::new((name.clone(), *idx)))
        }
        WireInstruction::AttachValueDoc(idx) => Instruction::AttachValueDoc(*idx),
        WireInstruction::AttachNameDoc(name, idx) => {
            Instruction::AttachNameDoc(Box::new((name.clone(), *idx)))
        }
        WireInstruction::AttachClassDoc(class_doc, slot_docs) => {
            Instruction::AttachClassDoc(Box::new((*class_doc, slot_docs.clone())))
        }
        WireInstruction::MethodDoc(idx) => Instruction::MethodDoc(*idx),
        WireInstruction::ModuleDoc(idx) => Instruction::ModuleDoc(*idx),
    })
}

pub(crate) fn constant_to_wire(c: &Constant) -> WireConstant {
    match c {
        Constant::Nil => WireConstant::Nil,
        Constant::Boolean(b) => WireConstant::Boolean { value: *b },
        Constant::Integer(i) => WireConstant::Integer { value: *i },
        Constant::BigInt(b) => WireConstant::BigInt {
            text: b.to_string(),
        },
        Constant::FloatBits(b) => WireConstant::Float { bits: *b },
        Constant::String(s) => WireConstant::String { value: s.clone() },
        Constant::Symbol(s) => WireConstant::Symbol { value: s.clone() },
        Constant::Keyword(s) => WireConstant::Keyword { value: s.clone() },
        Constant::Char(c) => WireConstant::Char {
            value: c.to_string(),
        },
        Constant::List(v) => WireConstant::List {
            value: v.iter().cloned().collect(),
        },
        Constant::Vector(v) => WireConstant::Vector {
            value: v.iter().cloned().collect(),
        },
        Constant::Set(v) => WireConstant::Set {
            value: v.iter().cloned().collect(),
        },
        Constant::Map(entries) => WireConstant::Map {
            value: entries.iter().map(|(k, v)| [*k, *v]).collect(),
        },
        Constant::Dotted(v) => WireConstant::Dotted {
            value: v.iter().cloned().collect(),
        },
        Constant::Rational(r) => WireConstant::Rational {
            text: r.to_string(),
        },
        Constant::Complex(real, imag) => WireConstant::Complex {
            real: *real,
            imag: *imag,
        },
    }
}

pub(crate) fn wire_to_constant(w: &WireConstant) -> Result<Constant, EvalError> {
    Ok(match w {
        WireConstant::Nil => Constant::Nil,
        WireConstant::Boolean { value } => Constant::Boolean(*value),
        WireConstant::Integer { value } => Constant::Integer(*value),
        WireConstant::BigInt { text } => Constant::BigInt(
            text.parse()
                .map_err(|e| EvalError::custom(format!("malformed bigint on wire: {e}")))?,
        ),
        WireConstant::Float { bits } => Constant::FloatBits(*bits),
        WireConstant::String { value } => Constant::String(value.clone()),
        WireConstant::Symbol { value } => Constant::Symbol(value.clone()),
        WireConstant::Keyword { value } => Constant::Keyword(value.clone()),
        WireConstant::Char { value } => {
            let c = value
                .chars()
                .next()
                .ok_or_else(|| EvalError::custom("empty char wire"))?;
            Constant::Char(c)
        }
        WireConstant::List { value } => Constant::List(value.iter().cloned().collect()),
        WireConstant::Vector { value } => Constant::Vector(value.iter().cloned().collect()),
        WireConstant::Set { value } => Constant::Set(value.iter().cloned().collect()),
        WireConstant::Map { value } => {
            let mut out: Vector<(usize, usize)> = Vector::new();
            for pair in value.iter() {
                out.push_back((pair[0], pair[1]));
            }
            Constant::Map(out)
        }
        WireConstant::Dotted { value } => Constant::Dotted(value.iter().cloned().collect()),
        // ADR-053: the exact text re-parses into the normalized ratio at
        // decode time; a malformed or integer-valued payload is a typed
        // decode failure, never a float coercion.
        WireConstant::Rational { text } => {
            Constant::Rational(crate::syntax::parse_exact_ratio(text).map_err(|reason| {
                EvalError::custom(format!("malformed rational on wire: {reason}"))
            })?)
        }
        WireConstant::Complex { real, imag } => Constant::Complex(*real, *imag),
    })
}

#[cfg(all(test, feature = "json"))]
mod tests {
    use super::*;
    use crate::value::Value;
    use crate::vm::convert::instruction_to_value;

    /// S-4 (二轮 SICP 审核): the compiler's wire names ↔ the serde
    /// renames below ↔ the `Instruction` variants are three parallel
    /// tables that until now agreed only under the self-hosting fixed
    /// point — a missing rename surfaced as a runtime decode failure.
    /// This probe encodes one minimal, validation-legal instance of
    /// every `Instruction` variant through `to_wire` → `from_wire` and
    /// asserts each opcode returns intact, so any rename/decode
    /// asymmetry fails here at test time instead. The probe also pins
    /// the portable emit form (`instruction_to_value`): the VM-side
    /// `[:op …]` keyword and the JSON wire `"op"` tag must name every
    /// variant identically — two encodings, one opcode vocabulary.
    ///
    /// Extend `probe_instructions` (and `probe_wire_ops`) whenever an
    /// `Instruction` variant is added; the count pin and the
    /// dedup/set checks below turn a forgotten or duplicated probe red.
    fn probe_instructions() -> Vec<Instruction> {
        vec![
            Instruction::Const(0),
            Instruction::Pop,
            Instruction::Dup,
            Instruction::Local(0),
            Instruction::Capture(0),
            Instruction::Store(0),
            Instruction::StoreCapture(0),
            Instruction::SetLocal(0),
            Instruction::Bind(0),
            Instruction::Declare(Box::new((
                1,
                "probe-declare".into(),
                Some(BindingSource::Local(0)),
            ))),
            Instruction::Global(0),
            Instruction::GlobalFn(1),
            Instruction::GlobalCall(2),
            Instruction::HeadNotFunction(Box::new("probe-head".into())),
            Instruction::HeadNotFunctionBinding(Box::new((
                BindingSource::Local(0),
                "probe-head-binding".into(),
            ))),
            Instruction::SetGlobal(Box::new("probe-global".into())),
            Instruction::DefineBegin(Box::new("probe-define-begin".into())),
            Instruction::DefineBeginLocal(Box::new((1, "probe-local-begin".into()))),
            Instruction::DefineIfUnboundBegin(Box::new(("probe-defvar-begin".into(), 7))),
            Instruction::Define(Box::new("probe-define".into())),
            Instruction::DefineFn(Box::new("probe-define-fn".into())),
            Instruction::DefineIfUnbound(Box::new("probe-define-if-unbound".into())),
            Instruction::DefineConstant(Box::new(("probe-define-constant".into(), Some(0)))),
            Instruction::DefineConstantLocal(Box::new((1, "probe-define-constant-local".into()))),
            Instruction::HeadNotCallable,
            Instruction::Jump(0),
            Instruction::JumpFalse(0),
            Instruction::JumpTrue(0),
            Instruction::Closure(0),
            Instruction::Call(1),
            Instruction::TailCall(1),
            Instruction::Return,
            Instruction::CallCC(0),
            Instruction::VectorN(1),
            Instruction::MapN(1),
            Instruction::QuasiConj(true),
            Instruction::QuasiList,
            Instruction::Handler(Box::new(vec![(
                CatchSelector::Category("probe-catch".into()),
                0,
                None,
            )])),
            Instruction::Unhandler,
            Instruction::ClearError,
            Instruction::WithHandlers(1),
            Instruction::EndWithHandlers,
            Instruction::RestartCase(Box::new(vec![("probe-restart".into(), 1, 0)])),
            Instruction::EndRestartCase,
            Instruction::UnwindProtect(Box::new(vec![0])),
            Instruction::EndUnwindProtect,
            Instruction::DynamicWind,
            Instruction::EndDynamicWind,
            Instruction::LayerBegin(super::types::LayerOp::Activate),
            Instruction::LayerEnd,
            Instruction::EffectHandler(0),
            Instruction::WithExtent(
                super::types::ExtentCleanup::Once,
                super::types::ExtentReentry::Deny,
            ),
            Instruction::SetEffectHandlerReturn,
            Instruction::SetEffectHandlerElse,
            Instruction::SetEffectHandlerOnce(1),
            Instruction::SetEffectHandlerShallow,
            Instruction::RunEffectHandlerReturn,
            Instruction::EndEffectHandlerReturn,
            Instruction::Perform(1),
            Instruction::EndEffectHandler,
            Instruction::DeliverPending,
            Instruction::EffectHandlerWithStates(Box::new((2, 1))),
            Instruction::StateLoad(1),
            Instruction::StateStore(1),
            Instruction::ExtractResume(Box::new((0, vec![(0, 1)]))),
            Instruction::Values(2),
            Instruction::MvBind(0, 2),
            Instruction::MvList,
            Instruction::NthValue,
            Instruction::MvCollect(1),
            Instruction::MvCall,
            Instruction::MvSeal,
            Instruction::Signal(1),
            Instruction::InvokeRestart(1),
            Instruction::FindRestart,
            Instruction::ConditionQ,
            Instruction::Metadata(Box::new("probe-metadata".into())),
            Instruction::Macro(Box::new("probe-macro".into())),
            Instruction::MacroRules(Box::new("probe-rules".into())),
            Instruction::Module,
            Instruction::Method,
            Instruction::Class(0),
            Instruction::DocumentationName(Box::new("probe-doc".into())),
            Instruction::DocumentationValue,
            Instruction::SetDocumentationName(Box::new("probe-doc".into())),
            Instruction::SetDocumentationValue,
            Instruction::AttachBindingDoc(Box::new(("probe-doc".into(), 0))),
            Instruction::AttachValueDoc(0),
            Instruction::AttachNameDoc(Box::new(("probe-doc".into(), 0))),
            Instruction::AttachClassDoc(Box::new((Some(0), vec![Some(0), None]))),
            Instruction::MethodDoc(0),
            Instruction::ModuleDoc(0),
        ]
    }

    /// `Instruction` derives no `PartialEq` (its `types.rs` home is
    /// outside this probe's file scope), but every payload type
    /// (`usize`/`u32`/`bool`/`String`/`Vec`/`Option`/`BindingSource`)
    /// renders injectively in `Debug` — no floats, no addresses — so
    /// equal debug text is exact structural equality here.
    fn assert_instruction_equal(wire_label: &str, expected: &Instruction, decoded: &Instruction) {
        assert_eq!(
            format!("{expected:?}"),
            format!("{decoded:?}"),
            "{wire_label}: instruction diverged across the wire"
        );
    }

    /// The canonical wire op name per `Instruction` variant, in
    /// `probe_instructions` order — the contract with compiler.zio's
    /// emit table (`[:const …]`, `[:jump-false …]`, `[:store-capture …]`,
    /// …). Pinned here because a missing serde rename is invisible to a
    /// pure enum roundtrip: encode and decode both fall back to the Rust
    /// ident and stay self-consistent, while real compiler output would
    /// fail decode as an unknown variant.
    fn probe_wire_ops() -> Vec<&'static str> {
        vec![
            "const",
            "pop",
            "dup",
            "local",
            "capture",
            "store",
            "store-capture",
            "set-local",
            "bind",
            "declare",
            "global",
            "global-fn",
            "global-call",
            "head-not-function",
            "head-not-function-binding",
            "set-global",
            "define-begin",
            "define-begin-local",
            "define-if-unbound-begin",
            "define",
            "define-fn",
            "define-if-unbound",
            "define-constant",
            "define-constant-local",
            "head-not-callable",
            "jump",
            "jump-false",
            "jump-true",
            "closure",
            "call",
            "tail-call",
            "return",
            "call-cc",
            "vector",
            "map",
            "quasi-conj",
            "quasi-list",
            "handler",
            "unhandler",
            "clear-error",
            "with-handlers",
            "end-with-handlers",
            "restart-case",
            "end-restart-case",
            "unwind-protect",
            "end-unwind-protect",
            "dynamic-wind",
            "end-dynamic-wind",
            "layer-begin",
            "layer-end",
            "effect-handler",
            "with-extent",
            "set-effect-handler-return",
            "set-effect-handler-else",
            "set-effect-handler-once",
            "set-effect-handler-shallow",
            "run-effect-handler-return",
            "end-effect-handler-return",
            "perform",
            "end-effect-handler",
            "deliver-pending",
            "effect-handler-with-states",
            "state-load",
            "state-store",
            "extract-resume",
            "values",
            "mv-bind",
            "mv-list",
            "nth-value",
            "mv-collect",
            "mv-call",
            "mv-seal",
            "signal",
            "invoke-restart",
            "find-restart",
            "condition?",
            "metadata",
            "macro",
            "macro-rules",
            "module",
            "method",
            "class",
            "documentation-name",
            "documentation-value",
            "set-documentation-name",
            "set-documentation-value",
            "attach-binding-doc",
            "attach-value-doc",
            "attach-name-doc",
            "attach-class-doc",
            "method-doc",
            "module-doc",
        ]
    }

    #[test]
    fn wire_roundtrips_every_instruction_variant() {
        /// Pin of `Instruction`'s variant count (B2/ADR-044 added
        /// GlobalFn + DefineFn; B4 added DefineIfUnbound at 49; T2-S1
        /// ADR-043 added EffectHandler/Perform/EndEffectHandler/
        /// DeliverPending; S1 added the three labeled `:return` operations;
        /// ADR-080 added 10 docstring instructions; ADR-088 added the
        /// extent/layer/state instructions; ADR-050 added the seven
        /// multiple-values instructions).
        const VARIANT_COUNT: usize = 92;
        let probes = probe_instructions();
        let wire_ops = probe_wire_ops();
        assert_eq!(
            probes.len(),
            VARIANT_COUNT,
            "Instruction variant count changed: extend probe_instructions so every opcode keeps its wire roundtrip probe"
        );
        assert_eq!(
            wire_ops.len(),
            VARIANT_COUNT,
            "wire op-name table out of sync with probe_instructions"
        );
        let probe_count = probes.len();
        // One probe per DISTINCT variant: the Debug prefix is the Rust
        // ident, so a copy-pasted probe shows up as a duplicate name
        // and a forgotten variant stays covered by the count pin above.
        let mut variant_names: Vec<String> = probes
            .iter()
            .map(|instr| format!("{instr:?}").split('(').next().unwrap().to_string())
            .collect();
        variant_names.sort();
        variant_names.dedup();
        assert_eq!(
            variant_names.len(),
            probe_count,
            "two probes cover the same Instruction variant — one probe per opcode"
        );

        // The three `Global*` probes re-allocate exactly their three slots
        // at decode (ADR-039: the wire carries the name, never the index),
        // so each slot index roundtrips to its operand.
        let artifact = ModuleArtifact {
            version: MODULE_VERSION,
            name: "wire-roundtrip-probe".into(),
            entry: 0,
            functions: Box::new([FunctionRecord {
                name: Some("all-ops".into()),
                params: Vector::new(),
                rest: None,
                locals: 2,
                state_locals: Vec::new(),
                captures: im::vector![Value::Vector(Arc::new(im::vector![
                    Value::Keyword("local".into()),
                    Value::Integer(0),
                ]))],
                code: probes.into_boxed_slice(),
                debug: im::vector![Some((1, 1)), None],
                doc: None,
                doc_format: None,
            }]),
            constants: Box::new([Constant::Integer(42)]),
            docs: Box::new([crate::doc::Doc::new(
                "probe doc",
                crate::doc::DocFormat::Org,
            )]),
            entry_name: Some("all-ops".into()),
            source: None,
            slots: vec![
                GlobalSlot::new("probe-global".into(), SlotNs::Value),
                GlobalSlot::new("probe-global-fn".into(), SlotNs::Fn),
                GlobalSlot::new("probe-global-call".into(), SlotNs::Call),
            ],
            #[cfg(all(feature = "jit", target_arch = "x86_64", unix))]
            jit_cache: std::cell::RefCell::new(crate::vm::jit::ModuleJitCache::default()),
        };

        let wire = artifact.to_wire().unwrap();
        let decoded = ModuleArtifact::from_wire(&wire).unwrap();

        // Layer 1: the encoded wire carries the canonical op name for
        // every variant (catches a missing/typo'd serde rename — the
        // rename is what real compiler.zio output decodes through).
        let encoded_ops: Vec<String> = wire.functions[0]
            .code
            .iter()
            .map(|instr| {
                serde_json::to_value(instr)
                    .expect("probe instruction must serialize")
                    .get("op")
                    .and_then(|op| op.as_str())
                    .expect("every wire instruction carries an op tag")
                    .to_string()
            })
            .collect();
        for (i, op) in wire_ops.iter().enumerate() {
            assert_eq!(
                encoded_ops[i].as_str(),
                *op,
                "code[{i}]: wire op name diverged from the compiler.zio contract"
            );
        }

        // Layer 2: set-level dedup on the encoded side. An op name shared
        // by two variants (serde would silently route both through one
        // rename) or a stale pinned entry must fail here rather than
        // dilute the per-variant guarantee.
        let mut encoded_ops_set: Vec<&str> = encoded_ops.iter().map(String::as_str).collect();
        encoded_ops_set.sort_unstable();
        encoded_ops_set.dedup();
        assert_eq!(
            encoded_ops_set.len(),
            probe_count,
            "two Instruction variants encode to the same wire op name"
        );
        let mut pinned_ops_set: Vec<&str> = wire_ops.clone();
        pinned_ops_set.sort_unstable();
        pinned_ops_set.dedup();
        assert_eq!(
            pinned_ops_set.len(),
            probe_count,
            "the pinned wire op table repeats an op name"
        );

        // Module-level fields survive the wire verbatim.
        assert_eq!(decoded.version, MODULE_VERSION);
        assert_eq!(decoded.name, artifact.name);
        assert_eq!(decoded.entry, artifact.entry);
        assert_eq!(decoded.entry_name, artifact.entry_name);

        let expected = probe_instructions();
        let record = &decoded.functions[0];
        assert_eq!(
            record.code.len(),
            expected.len(),
            "decoded code length changed"
        );
        for (i, (expected, actual)) in expected.iter().zip(record.code.iter()).enumerate() {
            assert_instruction_equal(&format!("code[{i}]"), expected, actual);
        }

        // Layer 3: the portable VM form agrees with the wire — the same
        // variant renders `[:op …]` in the compiler's emit form and
        // `{"op": …}` on the JSON wire under ONE canonical name, so the
        // two encodings cannot drift apart per opcode.
        for (i, (op, instr)) in wire_ops.iter().zip(expected.iter()).enumerate() {
            let Value::Vector(portable) = instruction_to_value(instr, &artifact.slots) else {
                panic!("code[{i}]: portable form is not an instruction vector");
            };
            let Value::Keyword(keyword) = &portable[0] else {
                panic!("code[{i}]: portable form does not open with an op keyword");
            };
            assert_eq!(
                keyword.as_str(),
                *op,
                "code[{i}]: portable op keyword diverged from the wire op name"
            );
        }

        // Function-level fields: the capture descriptor normalizes back
        // to `[:local 0]`, the debug table keeps its nil entries.
        assert_eq!(record.name, Some("all-ops".into()));
        assert!(record.params.is_empty());
        assert_eq!(record.rest, None);
        assert_eq!(record.locals, 2);
        assert_eq!(
            format!("{:?}", record.captures),
            format!("{:?}", artifact.functions[0].captures),
            "capture descriptor diverged across the wire"
        );
        assert_eq!(record.debug, artifact.functions[0].debug);

        // The constant the probe's `Const(0)` points at survives too.
        assert_eq!(
            format!("{:?}", decoded.constants[0]),
            format!("{:?}", Constant::Integer(42))
        );

        // The decode re-allocated exactly the three global slots (ADR-039 +
        // ADR-044: one Value site, one Fn site; ADR-072 adds the strict
        // Call site), carrying the wire-visible names and namespaces.
        assert_eq!(decoded.slots.len(), 3);
        assert_eq!(decoded.slots[0].name, "probe-global");
        assert_eq!(decoded.slots[1].name, "probe-global-fn");
        assert_eq!(decoded.slots[1].ns, SlotNs::Fn);
        assert_eq!(decoded.slots[2].name, "probe-global-call");
        assert_eq!(decoded.slots[2].ns, SlotNs::Call);
    }

    /// ADR-088 §1.1: an artifact compiled BEFORE the `&state` batch —
    /// `effect-handler` carrying only the clause count and every function
    /// record omitting `state-locals` — still decodes, with the states
    /// defaulting to empty. Old bytecode must stay readable verbatim.
    #[test]
    fn old_wire_without_state_fields_decodes() {
        let wire = serde_json::json!({
            "version": MODULE_VERSION,
            "name": "pre-state-artifact",
            "entry": 0,
            "entry-name": "pre-state",
            "functions": [{
                "name": "pre-state",
                "params": [],
                "rest": null,
                "locals": 1,
                "captures": [],
                "code": [
                    {"op": "effect-handler", "arg": 2},
                    {"op": "end-effect-handler"}
                ],
                "debug": [null, null]
            }],
            "constants": [],
            "docs": []
        });
        let wire: WireModule =
            serde_json::from_value(wire).expect("the legacy JSON artifact must deserialize");
        let module = ModuleArtifact::from_wire(&wire).unwrap();
        assert_eq!(
            format!("{:?}", module.functions[0].code[0]),
            format!("{:?}", Instruction::EffectHandler(2)),
            "the single-operand effect-handler form must keep decoding"
        );
        assert!(module.functions[0].state_locals.is_empty());
    }

    /// ADR-087 决定 2: the typed catch wire keeps the legacy category
    /// entry byte-identical so a same-version artifact written before
    /// class selectors still decodes, while a class selector entry is
    /// the additive two-element shape. A mixed table must decode to the
    /// typed selectors and re-encode to exactly the JSON it came from.
    #[test]
    fn legacy_handler_category_json_still_decodes() {
        let wire = serde_json::json!({
            "version": MODULE_VERSION,
            "name": "legacy-catch-artifact",
            "entry": 0,
            "entry-name": "legacy-catch",
            "functions": [{
                "name": "legacy-catch",
                "params": [],
                "rest": null,
                "locals": 1,
                "captures": [],
                "code": [
                    {"op": "handler", "arg": [["error", 1, null], [1, null]]},
                    {"op": "return"}
                ],
                "debug": [null, null]
            }],
            "constants": [],
            "docs": []
        });
        let wire: WireModule =
            serde_json::from_value(wire).expect("the legacy handler JSON must deserialize");
        let module = ModuleArtifact::from_wire(&wire).unwrap();
        let expected = Instruction::Handler(Box::new(vec![
            (CatchSelector::Category("error".into()), 1, None),
            (CatchSelector::Class, 1, None),
        ]));
        assert_eq!(
            format!("{:?}", module.functions[0].code[0]),
            format!("{expected:?}"),
            "the legacy three-element category entry must decode to a category \
             selector and the two-element entry to a class selector"
        );

        // The current encoder reproduces the legacy byte shape for a
        // category entry and the additive two-element shape for a class
        // entry — the fixed schema an older reader depends on.
        let encoded = serde_json::to_value(instruction_to_wire(&expected, &[])).unwrap();
        assert_eq!(
            encoded,
            serde_json::json!({
                "op": "handler",
                "arg": [["error", 1, null], [1, null]]
            }),
            "catch-table wire shapes diverged from the legacy/new contract"
        );
    }

    /// ADR-088 §1.1: the wire verifier refuses broken `&state` metadata —
    /// a descriptor local outside the frame, one overlapping a binding
    /// slot, duplicate slots, a `state-load`/`state-store` local outside
    /// the frame, unsorted `extract-resume` slots, and install counts
    /// over the overflow ceiling — each as a typed `InvalidForm` failure
    /// whose message names the real validation category.
    #[test]
    fn state_metadata_validation_refuses_broken_artifacts() {
        use crate::vm::convert::{validate_declarations, validate_function};
        fn record(code: Vec<Instruction>, state_locals: Vec<u32>) -> FunctionRecord {
            FunctionRecord {
                name: None,
                params: Vector::new(),
                rest: None,
                locals: 2,
                state_locals,
                captures: Vector::new(),
                code: code.into_boxed_slice(),
                debug: Vector::new(),
                doc: None,
                doc_format: None,
            }
        }
        fn assert_invalid_form(err: EvalError, expected: &str) {
            match err {
                EvalError::InvalidForm(message, _) => assert_eq!(message, expected),
                other => panic!("expected a typed InvalidForm failure, got {other:?}"),
            }
        }
        let out_of_range = record(vec![Instruction::Return], vec![7]);
        assert_invalid_form(
            validate_declarations(&out_of_range).unwrap_err(),
            "state local index 7 out of range",
        );
        let overlapping = FunctionRecord {
            captures: im::vector![Value::Nil],
            ..record(vec![Instruction::Return], vec![0])
        };
        assert_invalid_form(
            validate_declarations(&overlapping).unwrap_err(),
            "state local index 0 overlaps a binding slot",
        );
        let duplicate = record(vec![Instruction::Return], vec![1, 1]);
        assert_invalid_form(
            validate_declarations(&duplicate).unwrap_err(),
            "state local slots must be strictly increasing and unique",
        );
        let oversized = record(
            vec![
                Instruction::EffectHandlerWithStates(Box::new((1 << 17, 0))),
                Instruction::Return,
            ],
            Vec::new(),
        );
        assert_invalid_form(
            validate_function(&oversized, 1, 0, 0, 0).unwrap_err(),
            "effect-handler-with-states counts exceed ceiling",
        );
        let bad_state_local = record(
            vec![Instruction::StateLoad(9), Instruction::Return],
            Vec::new(),
        );
        assert_invalid_form(
            validate_function(&bad_state_local, 1, 0, 0, 0).unwrap_err(),
            "state local index 9 out of range",
        );
        let unsorted = record(
            vec![
                Instruction::ExtractResume(Box::new((0, vec![(1, 0), (0, 1)]))),
                Instruction::Return,
            ],
            Vec::new(),
        );
        assert_invalid_form(
            validate_function(&unsorted, 1, 0, 0, 0).unwrap_err(),
            "extract-resume state slots must be strictly increasing and unique",
        );
    }
}

//! Canonical JSON wire format with bounded, fail-closed validation.

use std::sync::Arc;

use im::Vector;
use serde::{Deserialize, Serialize};

use crate::error::EvalError;

use super::*;

// ─── Wire format ────────────────────────────────────────────────────────

#[derive(Serialize, Deserialize)]
pub(crate) struct WireModule {
    version: u32,
    name: String,
    entry: usize,
    /// Serialized under a dashed name because Zio's own keyword keys use
    /// dashes; `:entry_name` would be a different key from the one the
    /// compiler writes.
    #[serde(rename = "entry-name")]
    entry_name: Option<String>,
    functions: Vec<WireFunction>,
    constants: Vec<WireConstant>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct WireFunction {
    name: Option<String>,
    params: Vec<String>,
    rest: Option<String>,
    locals: usize,
    /// Lexical descriptors; shared runtime cells do not cross the artifact wire.
    captures: Vec<serde_json::Value>,
    code: Vec<WireInstruction>,
    debug: Vec<Option<(usize, usize)>>,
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
    #[serde(rename = "set-global")]
    SetGlobal(String),
    #[serde(rename = "define")]
    Define(String),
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
    #[serde(rename = "map")]
    MapN(usize),
    #[serde(rename = "quasi-conj")]
    QuasiConj(bool),
    #[serde(rename = "quasi-list")]
    QuasiList,
    #[serde(rename = "handler")]
    Handler(Vec<(String, usize)>),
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
    #[serde(rename = "map")]
    Map { value: Vec<[usize; 2]> },
}

impl ModuleArtifact {
    /// Original source text embedded in this artifact, if any. Passive:
    /// never triggers span decoding (which would run the installed Zi
    /// reader), so the query service can read docs/positions from the
    /// artifact's own revision without executing code.
    pub(crate) fn source_text(&self) -> Option<&str> {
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
    pub(crate) fn to_wire_json(&self) -> Result<String, EvalError> {
        let wire = self.to_wire()?;
        serde_json::to_string(&wire)
            .map_err(|error| EvalError::custom(format!("serialize: {error}")))
    }

    pub(crate) fn to_wire(&self) -> Result<WireModule, EvalError> {
        Ok(WireModule {
            version: self.version,
            name: self.name.clone(),
            entry: self.entry,
            entry_name: self.entry_name.clone(),
            source: self.source.as_ref().map(|source| source.text.clone()),
            functions: self
                .functions
                .iter()
                .map(|f| -> Result<WireFunction, EvalError> {
                    Ok(WireFunction {
                        name: f.name.clone(),
                        params: f.params.iter().cloned().collect(),
                        rest: f.rest.clone(),
                        locals: f.locals,
                        captures: f
                            .captures
                            .iter()
                            .map(|value| {
                                crate::builtins::json::to_json(value)
                                    .map_err(|error| EvalError::custom(format!("capture: {error}")))
                            })
                            .collect::<Result<_, _>>()?,
                        code: f
                            .code
                            .iter()
                            .map(|i| instruction_to_wire(i, &self.slots))
                            .collect(),
                        debug: f.debug.iter().cloned().collect(),
                    })
                })
                .collect::<Result<_, _>>()?,
            constants: self.constants.iter().map(constant_to_wire).collect(),
        })
    }

    pub(crate) fn from_wire(w: &WireModule) -> Result<Self, EvalError> {
        // Bounded validation: refuse obviously hostile artifacts.
        const MAX_CONSTANTS: usize = 1 << 20;
        const MAX_FUNCTIONS: usize = 1 << 16;
        const MAX_CODE_PER_FN: usize = 1 << 20;
        if w.version != MODULE_VERSION {
            return Err(EvalError::custom(format!(
                "unsupported module version {}, expected {MODULE_VERSION}",
                w.version
            )));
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
            let record = FunctionRecord {
                name: f.name.clone(),
                params: f.params.iter().cloned().collect(),
                rest: f.rest.clone(),
                locals: f.locals,
                captures: f
                    .captures
                    .iter()
                    .map(capture_from_wire)
                    .collect::<Result<_, _>>()?,
                code: code.into_boxed_slice(),
                debug: f.debug.iter().cloned().collect(),
            };
            validate_declarations(&record)?;
            functions.push(record);
        }
        let mut constants: Vec<Constant> = Vec::new();
        for c in w.constants.iter() {
            constants.push(wire_to_constant(c)?);
        }
        if w.entry >= functions.len() {
            return Err(EvalError::invalid_form(format!(
                "entry function index {} out of range",
                w.entry
            )));
        }
        for record in functions.iter() {
            validate_function(record, functions.len(), constants.len(), slots.len())?;
        }
        Ok(ModuleArtifact {
            version: w.version,
            name: w.name.clone(),
            entry: w.entry,
            functions: functions.into_boxed_slice(),
            constants: constants.into_boxed_slice(),
            entry_name: w.entry_name.clone(),
            source: w
                .source
                .as_ref()
                .map(|text| Arc::new(SourceProvenance::new(text.clone()))),
            slots,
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
        Instruction::Declare(index, name, fallback) => {
            WireInstruction::Declare(*index, name.clone(), fallback.clone())
        }
        Instruction::Global(index) => WireInstruction::Global(
            slots
                .get(*index as usize)
                .map(|slot| slot.name.clone())
                .unwrap_or_default(),
        ),
        Instruction::SetGlobal(s) => WireInstruction::SetGlobal(s.clone()),
        Instruction::Define(s) => WireInstruction::Define(s.clone()),
        Instruction::Jump(n) => WireInstruction::Jump(*n),
        Instruction::JumpFalse(n) => WireInstruction::JumpFalse(*n),
        Instruction::JumpTrue(n) => WireInstruction::JumpTrue(*n),
        Instruction::Closure(n) => WireInstruction::Closure(*n),
        Instruction::Call(n) => WireInstruction::Call(*n),
        Instruction::TailCall(n) => WireInstruction::TailCall(*n),
        Instruction::Return => WireInstruction::Return,
        Instruction::CallCC(resume) => WireInstruction::CallCC(*resume),
        Instruction::VectorN(n) => WireInstruction::VectorN(*n),
        Instruction::MapN(n) => WireInstruction::MapN(*n),
        Instruction::QuasiConj(splice) => WireInstruction::QuasiConj(*splice),
        Instruction::QuasiList => WireInstruction::QuasiList,
        Instruction::Handler(table) => {
            WireInstruction::Handler(table.iter().map(|(a, b)| (a.clone(), *b)).collect())
        }
        Instruction::Unhandler => WireInstruction::Unhandler,
        Instruction::ClearError => WireInstruction::ClearError,
        Instruction::WithHandlers(n) => WireInstruction::WithHandlers(*n),
        Instruction::EndWithHandlers => WireInstruction::EndWithHandlers,
        Instruction::RestartCase(table) => WireInstruction::RestartCase(table.clone()),
        Instruction::EndRestartCase => WireInstruction::EndRestartCase,
        Instruction::UnwindProtect(fns) => WireInstruction::UnwindProtect(fns.clone()),
        Instruction::EndUnwindProtect => WireInstruction::EndUnwindProtect,
        Instruction::DynamicWind => WireInstruction::DynamicWind,
        Instruction::EndDynamicWind => WireInstruction::EndDynamicWind,
        Instruction::Signal(n) => WireInstruction::Signal(*n),
        Instruction::InvokeRestart(n) => WireInstruction::InvokeRestart(*n),
        Instruction::FindRestart => WireInstruction::FindRestart,
        Instruction::ConditionQ => WireInstruction::ConditionQ,
        Instruction::Metadata(s) => WireInstruction::Metadata(s.clone()),
        Instruction::Macro(s) => WireInstruction::Macro(s.clone()),
        Instruction::MacroRules(s) => WireInstruction::MacroRules(s.clone()),
        Instruction::Module => WireInstruction::Module,
        Instruction::Method => WireInstruction::Method,
        Instruction::Class(n) => WireInstruction::Class(*n),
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
            Instruction::Declare(*index, name.clone(), fallback.clone())
        }
        WireInstruction::Global(s) => Instruction::Global(alloc_global_slot(slots, s)?),
        WireInstruction::SetGlobal(s) => Instruction::SetGlobal(s.clone()),
        WireInstruction::Define(s) => Instruction::Define(s.clone()),
        WireInstruction::Jump(n) => Instruction::Jump(*n),
        WireInstruction::JumpFalse(n) => Instruction::JumpFalse(*n),
        WireInstruction::JumpTrue(n) => Instruction::JumpTrue(*n),
        WireInstruction::Closure(n) => Instruction::Closure(*n),
        WireInstruction::Call(n) => Instruction::Call(*n),
        WireInstruction::TailCall(n) => Instruction::TailCall(*n),
        WireInstruction::Return => Instruction::Return,
        WireInstruction::CallCC(resume) => Instruction::CallCC(*resume),
        WireInstruction::VectorN(n) => Instruction::VectorN(*n),
        WireInstruction::MapN(n) => Instruction::MapN(*n),
        WireInstruction::QuasiConj(splice) => Instruction::QuasiConj(*splice),
        WireInstruction::QuasiList => Instruction::QuasiList,
        WireInstruction::Handler(t) => {
            let mut table = Vec::with_capacity(t.len());
            for pair in t.iter() {
                table.push((pair.0.clone(), pair.1));
            }
            Instruction::Handler(table)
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
            Instruction::RestartCase(table)
        }
        WireInstruction::EndRestartCase => Instruction::EndRestartCase,
        WireInstruction::UnwindProtect(fns) => Instruction::UnwindProtect(fns.clone()),
        WireInstruction::EndUnwindProtect => Instruction::EndUnwindProtect,
        WireInstruction::DynamicWind => Instruction::DynamicWind,
        WireInstruction::EndDynamicWind => Instruction::EndDynamicWind,
        WireInstruction::Signal(n) => Instruction::Signal(*n),
        WireInstruction::InvokeRestart(n) => Instruction::InvokeRestart(*n),
        WireInstruction::FindRestart => Instruction::FindRestart,
        WireInstruction::ConditionQ => Instruction::ConditionQ,
        WireInstruction::Metadata(s) => Instruction::Metadata(s.clone()),
        WireInstruction::Macro(s) => Instruction::Macro(s.clone()),
        WireInstruction::MacroRules(s) => Instruction::MacroRules(s.clone()),
        WireInstruction::Module => Instruction::Module,
        WireInstruction::Method => Instruction::Method,
        WireInstruction::Class(n) => Instruction::Class(*n),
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
        Constant::Map(entries) => WireConstant::Map {
            value: entries.iter().map(|(k, v)| [*k, *v]).collect(),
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
        WireConstant::Map { value } => {
            let mut out: Vector<(usize, usize)> = Vector::new();
            for pair in value.iter() {
                out.push_back((pair[0], pair[1]));
            }
            Constant::Map(out)
        }
    })
}


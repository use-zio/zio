//! Artifact model: modules, functions, constants, opcodes; provenance.

use std::cell::{OnceCell, RefCell};
use std::rc::Rc;
use std::sync::{Arc, Weak};

use im::{Vector, vector};
use serde::{Deserialize, Serialize};

use crate::context::{EvalContext, EvalEngine, EvalRuntime};
use crate::error::EvalError;
use crate::sexp::Sexp;
use crate::value::{Function, Value};

use super::*;

// ─── Public wire-level types ────────────────────────────────────────────

/// The one wire version the compiler emits and the runtime accepts.
pub const MODULE_VERSION: u32 = 1;

/// A compiled callable with shared cells for captured lexical bindings.
#[derive(Debug, Clone)]
pub struct Closure {
    pub module: Arc<ModuleArtifact>,
    pub fn_index: usize,
    pub captures: Vector<Rc<RefCell<BindingCell>>>,
}

/// A compiled module: the wire-level payload the compiler emits, the runtime
/// executes, and `serialize_module` / `deserialize_module` round-trip.
#[derive(Debug, Clone)]
pub struct ModuleArtifact {
    pub version: u32,
    pub name: String,
    pub entry: usize,
    pub functions: Vector<FunctionRecord>,
    pub constants: Vector<Constant>,
    /// The module's exported entry, recorded by name.
    pub entry_name: Option<String>,
    /// Original source, absent for legacy artifacts; never inferred from a filename.
    pub(crate) source: Option<Arc<SourceProvenance>>,
}

#[derive(Debug, Clone)]
pub struct FunctionRecord {
    /// Source-level name, when the compiler knew one. Not needed to run
    /// a function, but needed to *find* one: several functions share a
    /// shape, and binding the wrong one by shape produces an error that
    /// names neither the function nor the mistake.
    pub name: Option<String>,
    pub params: Vector<String>,
    pub rest: Option<String>,
    pub locals: usize,
    /// Capture descriptors, in enclosing-scope order: `[:local n]` or
    /// `[:capture n]`. Runtime closures resolve these to shared binding cells.
    pub captures: Vector<Value>,
    pub code: Vector<Instruction>,
    pub debug: Vector<Option<(usize, usize)>>,
}

#[derive(Debug)]
pub(crate) struct SourceProvenance {
    pub(crate) text: String,
    pub(crate) spans: OnceCell<std::collections::BTreeMap<(usize, usize), crate::span::Span>>,
    pub(crate) registrations: RefCell<Vec<(Weak<crate::span::SourceMap>, crate::span::SourceId)>>,
    /// Guards reentrant span decoding: decoding runs the installed Zi
    /// reader, whose own compiled bodies may bind provenance again.
    pub(crate) decoding: std::cell::Cell<bool>,
}

pub(crate) fn collect_spans(
    form: &Sexp,
    spans: &mut std::collections::BTreeMap<(usize, usize), crate::span::Span>,
) {
    if let Some(span) = form.span() {
        spans.entry((span.line, span.col)).or_insert(span);
    }
    match form {
        Sexp::List(items, _) | Sexp::Vector(items, _) => {
            items.iter().for_each(|item| collect_spans(item, spans))
        }
        Sexp::Map(items, _) => items.iter().for_each(|(key, value)| {
            collect_spans(key, spans);
            collect_spans(value, spans);
        }),
        _ => {}
    }
}

// Macro constructors are materialized while the compiler is still running,
// before the returned root artifact can carry :source. Retain that
// compile unit's exact registration, lazily snapshotting it only if a
// constructor needs it.
pub(crate) struct CompilationSource {
    map: Arc<crate::span::SourceMap>,
    id: crate::span::SourceId,
    provenance: Option<(String, Arc<SourceProvenance>)>,
}

thread_local! {
    static COMPILATION_SOURCE: RefCell<Option<CompilationSource>> = const { RefCell::new(None) };
}

pub(crate) struct CompilationSourceGuard(Option<CompilationSource>);

impl CompilationSourceGuard {
    pub(crate) fn enter(ctx: &EvalContext, source_id: crate::span::SourceId) -> Self {
        let origin = CompilationSource {
            map: Arc::clone(ctx.source_map()),
            id: source_id,
            provenance: None,
        };
        Self(COMPILATION_SOURCE.with(|active| active.replace(Some(origin))))
    }
}

impl Drop for CompilationSourceGuard {
    fn drop(&mut self) {
        COMPILATION_SOURCE.with(|active| {
            active.replace(self.0.take());
        });
    }
}

pub(crate) fn compilation_provenance(name: &str, engine: &dyn EvalEngine) -> Option<Arc<SourceProvenance>> {
    COMPILATION_SOURCE.with(|active| {
        let mut active = active.borrow_mut();
        let origin = active.as_mut()?;
        if !Arc::ptr_eq(&origin.map, engine.source_map()) {
            return None;
        }
        if origin.provenance.is_none() {
            let file = origin.map.get(origin.id)?;
            if file.name != name {
                return None;
            }
            let source = Arc::new(SourceProvenance::new(file.source));
            source
                .registrations
                .borrow_mut()
                .push((Arc::downgrade(&origin.map), origin.id));
            origin.provenance = Some((file.name, source));
        }
        origin
            .provenance
            .as_ref()
            .filter(|(source_name, _)| source_name == name)
            .map(|(_, source)| Arc::clone(source))
    })
}

impl SourceProvenance {
    pub(crate) fn new(text: String) -> Self {
        Self {
            text,
            spans: OnceCell::new(),
            registrations: RefCell::new(Vec::new()),
            decoding: std::cell::Cell::new(false),
        }
    }

    /// Register this provenance's text under `name` in the engine's
    /// SourceMap and return its id, reusing an existing registration for
    /// the same map. Span metadata is decoded once per provenance —
    /// through the installed Zi reader, never a second hidden Rust parse —
    /// whether or not the registration already existed (macro constructors
    /// pre-seed registrations, and compile errors still need spans).
    pub(crate) fn bind(
        &self,
        name: &str,
        engine: &dyn EvalEngine,
    ) -> Result<crate::span::SourceId, EvalError> {
        let source_map = engine.source_map();
        let mut registrations = self.registrations.borrow_mut();
        let id = match registrations
            .iter()
            .find(|(map, _)| std::ptr::eq(map.as_ptr(), Arc::as_ptr(source_map)))
        {
            Some((_, id)) => *id,
            None => {
                registrations.retain(|(map, _)| map.strong_count() != 0);
                let id = source_map.register(name.to_string(), self.text.clone());
                registrations.push((Arc::downgrade(source_map), id));
                id
            }
        };
        drop(registrations);
        if self.spans.get().is_none() && !self.decoding.replace(true) {
            let decoded = self.decode_spans(id, engine);
            self.decoding.set(false);
            let _ = self.spans.set(decoded?);
        }
        Ok(id)
    }

    /// Decode the `(line, col) -> span` table by projecting the Zi
    /// reader's own syntax nodes to Sexp metadata. The reader must be
    /// installed; a context that cannot read its own artifacts fails
    /// closed instead of guessing spans.
    fn decode_spans(
        &self,
        id: crate::span::SourceId,
        engine: &dyn EvalEngine,
    ) -> Result<std::collections::BTreeMap<(usize, usize), crate::span::Span>, EvalError> {
        let compiler_env = engine.compiler_env().ok_or_else(|| {
            EvalError::custom(
                "module source provenance requires a context with a compiler environment",
            )
        })?;
        let zi_read = compiler_env.get("zi-read").ok_or_else(|| {
            EvalError::custom(
                "zi-read is not bound; module source provenance requires the installed Zio reader",
            )
        })?;
        let nodes = call_value(
            zi_read,
            vector![
                Value::String(self.text.clone()),
                Value::Integer(id.0 as i64)
            ],
            engine,
        )?;
        let Value::Vector(forms) = nodes else {
            return Err(EvalError::custom(
                "zi-read did not return a form vector for module provenance",
            ));
        };
        let mut spans = std::collections::BTreeMap::new();
        for form in forms.iter() {
            collect_spans(&compiler_sexp(form)?, &mut spans);
        }
        Ok(spans)
    }
}

/// The self-hosted frontend bundle, in load order. Stage 0 evaluates each
/// part as ordinary Zio source; every later stage executes the same
/// content as one compiled artifact.
pub(crate) const COMPILER_PARTS: [(&str, &str); 5] = [
    (
        "reader.zio",
        include_str!("../../assets/interpreter/reader.zio"),
    ),
    (
        "expand.zio",
        include_str!("../../assets/interpreter/expand.zio"),
    ),
    (
        "evaluator.zio",
        include_str!("../../assets/interpreter/evaluator.zio"),
    ),
    (
        "analyze.zio",
        include_str!("../../assets/compiler/analyze.zio"),
    ),
    (
        "compiler.zio",
        include_str!("../../assets/compiler/compiler.zio"),
    ),
];

/// The single deterministic bundle text: the five parts concatenated on
/// newline boundaries, in load order. Computed once into static storage;
/// every stage compiles byte-identical copies of this string.
pub fn compiler_source() -> &'static str {
    static SOURCE: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
        let mut text = String::new();
        for (_, part) in COMPILER_PARTS {
            text.push_str(part);
            if !part.ends_with('\n') {
                text.push('\n');
            }
        }
        text
    });
    &SOURCE
}

thread_local! {
    /// SourceIds this thread's contexts registered for the compiler
    /// bundle — the interpreted bootstrap parts and each installed
    /// compiled artifact's provenance. Exact registrations, established
    /// only by `bootstrap_compiler` / `install_compiled_compiler`; a file
    /// the user happens to name `compiler.zio` never lands here.
    static COMPILER_BUNDLE_SOURCES: RefCell<Vec<(Weak<crate::span::SourceMap>, crate::span::SourceId)>> =
        const { RefCell::new(Vec::new()) };
}

pub(crate) fn record_bundle_source(map: &Arc<crate::span::SourceMap>, id: crate::span::SourceId) {
    COMPILER_BUNDLE_SOURCES.with(|sources| {
        let mut sources = sources.borrow_mut();
        sources.retain(|(live, _)| live.strong_count() != 0);
        sources.push((Arc::downgrade(map), id));
    });
}

/// Whether `id` names a compiler-bundle registration in `map`. Errors
/// carrying such a span are implementation failures of the frontend
/// itself; diagnostics rebind them to the target form.
pub(crate) fn is_compiler_bundle_source(
    map: &crate::span::SourceMap,
    id: crate::span::SourceId,
) -> bool {
    COMPILER_BUNDLE_SOURCES.with(|sources| {
        sources
            .borrow()
            .iter()
            .any(|(live, known)| std::ptr::eq(live.as_ptr(), map) && *known == id)
    })
}

pub(crate) struct CompilerBindings {
    pub(crate) map: Weak<crate::span::SourceMap>,
    pub(crate) names: Vec<String>,
    pub(crate) protected: Vec<Weak<Function>>,
}

thread_local! {
    pub(crate) static COMPILER_BINDINGS: RefCell<Vec<CompilerBindings>> = const { RefCell::new(Vec::new()) };
}

pub(crate) fn record_compiler_bindings(ctx: &EvalContext, names: Vec<String>) {
    let protected = ["zi-read-one", "zi-e-step"]
        .iter()
        .filter_map(|name| match ctx.compiler_env.get_owned(name) {
            Some(Value::Function(function)) => Some(Arc::downgrade(&function)),
            _ => None,
        })
        .collect();
    COMPILER_BINDINGS.with(|bindings| {
        let mut bindings = bindings.borrow_mut();
        bindings.retain(|entry| {
            entry.map.strong_count() > 0 && entry.map.as_ptr() != Arc::as_ptr(ctx.source_map())
        });
        bindings.push(CompilerBindings {
            map: Arc::downgrade(ctx.source_map()),
            names,
            protected,
        });
    });
}

/// Authorize the registered callback itself; syntax spans are forgeable data.
pub(crate) fn is_compiler_bundle_function(
    function: &Arc<Function>,
    map: &crate::span::SourceMap,
) -> bool {
    COMPILER_BINDINGS.with(|bindings| {
        bindings.borrow().iter().any(|entry| {
            std::ptr::eq(entry.map.as_ptr(), map)
                && entry
                    .protected
                    .iter()
                    .any(|known| std::ptr::eq(known.as_ptr(), Arc::as_ptr(function)))
        })
    })
}

/// Outer lookup retained by a reserved forward definition until it executes.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "kebab-case")]
pub enum BindingSource {
    Local(usize),
    Capture(usize),
    Global(String),
}

/// One VM instruction. Opcodes mirror what `langs/core/assets/compiler/compiler.zio`
/// emits; operands are typed so the VM dispatch is a tight match.
#[derive(Debug, Clone)]
pub enum Instruction {
    Const(usize),
    Pop,
    Dup,
    Local(usize),
    Capture(usize),
    Store(usize),
    StoreCapture(usize),
    /// Assign a lexical binding without initializing an unexecuted definition.
    SetLocal(usize),
    Bind(usize),
    /// Reserve a fresh unbound activation, falling back to the outer binding
    /// until Store executes the definition. Captured assignment follows fallback.
    Declare(usize, String, Option<BindingSource>),
    Global(String),
    SetGlobal(String),
    Define(String),
    Jump(usize),
    JumpFalse(usize),
    JumpTrue(usize),
    Closure(usize),
    Call(usize),
    TailCall(usize),
    Return,
    VectorN(usize),
    MapN(usize),
    QuasiConj(bool),
    QuasiList,
    /// Protect a stack region. Targets are tested in the compiler's order,
    /// matching AST catch precedence; the catch gets a child `*error*` binding.
    Handler(Vec<(String, usize)>),
    Unhandler,
    ClearError,
    /// `(with-handlers ((name handler-fn) ...) body ...)` — dynamic handler
    /// scope (condition contract §3). Pops `2n` stack values: name symbol
    /// then handler value per clause, pushed in source order. The stack
    /// frame is popped by `EndWithHandlers` or by error unwinding; handler
    /// dispatch walks this frame innermost-first at the signal site and
    /// handler functions are ordinary values invoked at dispatch time.
    WithHandlers(usize),
    EndWithHandlers,
    /// `(restart-case body (name (params...) body2...) ...)` — dynamic
    /// restart scope (contract §4). Entries: `(restart-name, arity,
    /// target-pc)`; `invoke-restart` transfers to the nearest matching
    /// binding by unwinding intervening frames and jumping to `target-pc`
    /// with the invoke args bound to the clause parameter slots. Popped by
    /// `EndRestartCase` or by the transfer itself.
    RestartCase(Vec<(String, usize, usize)>),
    EndRestartCase,
    /// `(unwind-protect body cleanup...)` — run every cleanup on any exit
    /// from the body (contract §5). `cleanup_fns` are zero-arg function
    /// records in this module, one per cleanup form, evaluated lazily by
    /// `EndUnwindProtect` and by error unwinding. A failing cleanup form
    /// never suppresses the original exit cause.
    UnwindProtect(Vec<usize>),
    EndUnwindProtect,
    /// `(error! / signal-condition! name payload...)` — raise a typed
    /// condition (contract §2): pops `n` payload values then the name
    /// symbol (name evaluated first, payloads left-to-right) and raises
    /// `EvalError::Condition`.
    Signal(usize),
    /// `(invoke-restart name arg...)` — transfer to the nearest dynamic
    /// restart (contract §4). Pops `n` args then the name; validates the
    /// restart exists and raises `RestartRequested`.
    InvokeRestart(usize),
    /// `(find-restart name)` — the restart callable or `nil` (contract §4).
    FindRestart,
    /// `(condition? v)` — predicate (contract §2).
    ConditionQ,
    /// Metadata form: `(require a.b)` etc. The arg list sits on the stack
    /// as a single pre-collected Value; the VM defers to the module special
    /// form so behavior matches the interpreter.
    Metadata(String),
    Macro(String),
    MacroRules(String),
    Module,
    Method,
    Class(usize),
}

#[derive(Debug, Clone)]
pub enum Constant {
    Nil,
    Boolean(bool),
    Integer(i64),
    FloatBits(u64),
    String(String),
    Symbol(String),
    Keyword(String),
    Char(char),
    /// A list/vector/map payload indexes back into the constants table. The
    /// index references another `Constant`, so round-tripping never reuses a
    /// runtime `Value` — keys (including `:keyword`) are reconstructed from
    /// the literal kind on the way out, never silently turned into strings.
    List(Vector<usize>),
    Vector(Vector<usize>),
    Map(Vector<(usize, usize)>),
}

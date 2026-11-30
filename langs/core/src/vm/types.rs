//! Artifact model: modules, functions, constants, opcodes; provenance.

use std::cell::{OnceCell, RefCell};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Weak};

use im::Vector;
use serde::{Deserialize, Serialize};

use crate::context::{EvalContext, EvalEngine, EvalRuntime};
use crate::error::EvalError;
use crate::sexp::Sexp;
use crate::value::Value;

use super::*;
use crate::gc::Gc;

// ─── Public wire-level types ────────────────────────────────────────────

/// The one wire version the compiler emits and the runtime accepts.
pub const MODULE_VERSION: u32 = 1;

/// A compiled callable with shared cells for captured lexical bindings.
#[derive(Debug, Clone)]
pub struct Closure {
    pub module: Arc<ModuleArtifact>,
    pub fn_index: usize,
    pub captures: Vector<Gc<RefCell<BindingCell>>>,
}

/// A compiled module: the wire-level payload the compiler emits, the runtime
/// executes, and `serialize_module` / `deserialize_module` round-trip.
#[derive(Debug, Clone)]
pub struct ModuleArtifact {
    pub version: u32,
    pub name: String,
    pub entry: usize,
    pub functions: Box<[FunctionRecord]>,
    pub constants: Box<[Constant]>,
    /// ADR-080: module-level table of attached documentation payloads
    /// referenced by doc-attachment instructions.
    pub(crate) docs: Box<[crate::doc::Doc]>,
    /// The module's exported entry, recorded by name.
    pub entry_name: Option<String>,
    /// Original source, absent for legacy artifacts; never inferred from a filename.
    pub(crate) source: Option<Arc<SourceProvenance>>,
    /// Per-`Global`-site resolution slots (ADR-039): the call-site cache
    /// that replaces per-access string-keyed lookup. Rebuilt at every
    /// artifact decode (the wire carries the name, never the slot index),
    /// so the slot table is internal structure — the wire format and
    /// module version are unchanged.
    pub(crate) slots: Vec<GlobalSlot>,
}

/// One `Global` call site (ADR-039). The slot owns the wire-visible name
/// and the *evidence* of its last resolution — env identities and
/// binding-set generations, plain integers only. The resolved value lives
/// in the capturing env's traced slot-value store (see `Env::slot_value`),
/// never here: this struct sits inside an `Arc<ModuleArtifact>`, and a Gc
/// handle held there would pin its target as an outside reference — a
/// cached closure of this very module would pin the module through the
/// closure's own artifact Arc, an uncollectable cycle (the
/// heap-lifecycle contract catches exactly that shape).
/// Namespace a global call-site slot resolves in (ADR-044).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SlotNs {
    /// Bare value reads (`[:global "name"]`).
    Value,
    /// `(function x)` / `#'x` reads — function slots first, then the value
    /// fallback (ADR-059 order, unchanged by ADR-072).
    Fn,
    /// ADR-072 strict call heads (`[:global-call "name"]`): function slots
    /// first, then the global value tier with a callability check — a
    /// non-callable hit (or no hit at all) is a typed rejection, never a
    /// silent fallback.
    Call,
}

pub struct GlobalSlot {
    /// The name this site looks up — the wire-visible payload.
    pub(crate) name: String,
    /// Which namespace this site resolves in (ADR-044): `Value` sites are
    /// bare symbol references (data chain only); `Fn` sites are head
    /// positions and `(function x)` reads (function slots first, then the
    /// value fallback that keeps defn names callable).
    pub(crate) ns: SlotNs,
    /// Unique, never-reused site identity, keying the value entry in the
    /// capturing env's direct-mapped store.
    pub(crate) site: u64,
    pub(crate) evidence: RefCell<Option<SlotEvidence>>,
}

/// What a slot's last resolution was captured under. `path` runs from the
/// executing frame's lexical env down to and *including* the env that owns
/// the binding; every listed env must still be the same instance (by
/// never-reused id) with an unchanged generation, otherwise a def, undefine
/// or import in any of them could have changed what the name resolves to.
/// `root` is set when the value came from the engine's root env *beyond*
/// the lexical chain (e.g. a user macro seen from the compiler env): the
/// whole chain plus the root must verify.
#[derive(Clone)]
pub(crate) struct SlotEvidence {
    pub(crate) path: Vec<(u64, u64)>,
    pub(crate) root: Option<(u64, u64)>,
    /// The fn-slot epoch at capture (ADR-044): while unchanged, the fns
    /// walks cannot newly hit and are skipped on re-resolve.
    pub(crate) fn_epoch: u64,
    /// Whether THIS capture's value came from the fns walk: a fns-sourced
    /// capture must re-walk fns on every re-resolve (the value walk would
    /// miss it — the wind-contract `not` regression).
    pub(crate) from_fns: bool,
}

/// Identity source for global call-site slots; ids are never reused, so a
/// capture env can key its value store on one without ambiguity.
static SLOT_SEQ: AtomicU64 = AtomicU64::new(1);

impl Clone for GlobalSlot {
    fn clone(&self) -> Self {
        GlobalSlot {
            name: self.name.clone(),
            ns: self.ns,
            site: self.site,
            evidence: RefCell::new(self.evidence.borrow().clone()),
        }
    }
}

impl std::fmt::Debug for GlobalSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let captured = self.evidence.borrow().is_some();
        f.debug_struct("GlobalSlot")
            .field("name", &self.name)
            .field("ns", &self.ns)
            .field("site", &self.site)
            .field("captured", &captured)
            .finish()
    }
}

impl GlobalSlot {
    pub(crate) fn new(name: String, ns: SlotNs) -> Self {
        GlobalSlot {
            name,
            ns,
            site: SLOT_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            evidence: RefCell::new(None),
        }
    }
}

/// Allocate the slot for a decoded `[:global name]` site. Every site gets
/// its own slot: per-site caches never thrash across closures whose lexical
/// chains resolve the same name differently (ADR-039). Deterministic decode
/// order keeps artifact rendering stable across the self-hosting fixed
/// point.
pub(crate) fn alloc_global_slot(
    slots: &mut Vec<GlobalSlot>,
    name: &str,
    ns: SlotNs,
) -> Result<u32, EvalError> {
    let index = slots.len();
    u32::try_from(index)
        .map(|_| {
            slots.push(GlobalSlot::new(name.to_string(), ns));
            index as u32
        })
        .map_err(|_| EvalError::invalid_form("global slot count exceeds u32 ceiling"))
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
    pub code: Box<[Instruction]>,
    pub debug: Vector<Option<(usize, usize)>>,
    /// The documentation of this definition (ADR-080). The wire carries
    /// it so a restored artifact answers `(documentation f)` without
    /// the source in reach.
    pub doc: Option<String>,
    /// Declared body format of `doc` (`org` / `markdown`), or `None` when unknown.
    pub doc_format: Option<crate::doc::DocFormat>,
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

/// The source id of the compilation unit running on this thread, when it
/// belongs to `map`. 0.3 L5 (audit D.1): a compile-phase error whose span
/// points at some OTHER registration is macro-expansion machinery — the
/// frontend's own frames, or a macro body defined in another module — and
/// the per-form loader rebinds it to the target form.
pub(crate) fn active_compilation_source_id(
    map: &Arc<crate::span::SourceMap>,
) -> Option<crate::span::SourceId> {
    COMPILATION_SOURCE.with(|active| {
        let active = active.borrow();
        let origin = active.as_ref()?;
        if Arc::ptr_eq(&origin.map, map) {
            Some(origin.id)
        } else {
            None
        }
    })
}

pub(crate) fn compilation_provenance(
    name: &str,
    engine: &dyn EvalEngine,
) -> Option<Arc<SourceProvenance>> {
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

    /// Decode the `(line, col) -> span` table. The table feeds VM error
    /// attribution, whose contract is pinned by `self_hosting.rs` to be
    /// identical for the Rust reader and the production Zio reader; the
    /// WP-04 measurement showed re-reading the source through the Zio
    /// reader cost ~1.6s per bundle install in release, so the decode
    /// runs the Rust reader (a pure in-process parse) instead of paying
    /// the second read. The `span_decode_reader_parity` contract test
    /// keeps both decoders pinned to the same table.
    fn decode_spans(
        &self,
        id: crate::span::SourceId,
        _engine: &dyn EvalEngine,
    ) -> Result<std::collections::BTreeMap<(usize, usize), crate::span::Span>, EvalError> {
        let forms = crate::reader::read_program_with_source(&self.text, id)
            .map_err(|error| EvalError::custom(format!("span decode: {error}")))?;
        let mut spans = std::collections::BTreeMap::new();
        for form in forms.iter() {
            collect_spans(form, &mut spans);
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
    /// Read a global by call-site slot (ADR-039). The operand indexes the
    /// module's slot table, which owns the name and the generation-checked
    /// cached resolution; the wire form stays `[:global "name"]`. Slot
    /// access that fails verification falls back silently to by-name
    /// lookup — it never errors because of the cache.
    Global(u32),
    /// Read a global in the FUNCTION namespace (ADR-044): head positions
    /// and `(function x)`. Same slot-table mechanism as `Global`; the slot's
    /// `ns` makes the runtime resolution walk function slots first and then
    /// fall back to values (defn names stay callable in head position).
    /// Wire form stays `[:global-fn "name"]`.
    ///
    /// ADR-072 narrowed this instruction's role: it now serves only
    /// `(function x)` / `#'x` reads (the ADR-059 resolution order with the
    /// value fallback, unchanged). Call heads compile to
    /// [`Instruction::GlobalCall`], whose slot resolves strictly.
    GlobalFn(u32),
    /// ADR-072 strict Lisp-2: read a global at a CALL HEAD. Same slot-table
    /// mechanism as `GlobalFn`, but the slot's `ns` (`SlotNs::Call`) makes
    /// the runtime resolution walk function slots first, then the global
    /// value tier with a callability check — callable values (defn names,
    /// builtins, require imports) call; anything else raises the typed
    /// `HeadValueHint` error instead of silently falling back. Lexical
    /// frame slots never participate (the compiler emits
    /// [`Instruction::HeadNotFunction`] for those sites). Wire form
    /// `[:global-call "name"]`.
    GlobalCall(u32),
    /// ADR-072 strict Lisp-2: raise the typed head error for a symbol head
    /// the compiler knows is a LEXICAL value binding (let / loop / params
    /// / local def) with no function-slot shadow. Raised at RUNTIME (not a
    /// compile rejection) so every face reports the same catchable
    /// `symbol-not-found` error with the funcall hint. Wire form
    /// `[:head-not-function "name"]`.
    HeadNotFunction(String),
    /// Same strict-head rejection, but the compiler retained the lexical
    /// value slot so ADR-062 can report a pending definition first.
    HeadNotFunctionBinding(BindingSource, String),
    SetGlobal(String),
    /// Begin a value definition before evaluating its initializer (ADR-062).
    DefineBegin(String),
    /// Begin a reserved lexical definition in the existing local cell.
    DefineBeginLocal(usize, String),
    /// `defvar` check: skip the initializer and leave the current value on
    /// the stack when bound, otherwise reserve the name and continue.
    DefineIfUnboundBegin(String, usize),
    Define(String),
    /// Write the function slot (ADR-044 `defun`): the value on top of the
    /// stack becomes the head-namespace binding of `name`. Wire form
    /// `[:define-fn "name"]`.
    DefineFn(String),
    /// ADR-044 B4 `defvar`: the value on top of the stack installs ONLY
    /// when `name` is unbound (chain-wide); either way the CURRENT value
    /// is pushed. The init form has already run — the compiled face's
    /// documented divergence from CL's never-evaluate (the binding
    /// OUTCOME is CL-correct). Wire form `[:define-if-unbound "name"]`.
    DefineIfUnbound(String),
    Jump(usize),
    JumpFalse(usize),
    JumpTrue(usize),
    Closure(usize),
    Call(usize),
    TailCall(usize),
    Return,
    /// `(call-cc f)` — capture the current continuation. The operand is
    /// the resume pc (the instruction after the following `:call 1`); the
    /// captured continuation resumes there with the delivered value as
    /// the value of the `call-cc` expression (WP-06, ADR-023). Capture
    /// contract: the callee of the immediately-following `:call 1` sits
    /// on top of the stack; the snapshot records the stack WITHOUT it, so
    /// a resume sees the exact post-call shape in every syntactic
    /// position (tail, top-level, argument, let initializer).
    CallCC(usize),
    VectorN(usize),
    MapN(usize),
    QuasiConj(bool),
    QuasiList,
    /// Protect a stack region. Targets are tested in the compiler's order,
    /// matching AST catch precedence; the catch gets a child `*error*` binding.
    /// Each entry optionally names the three-element catch binding — when
    /// present, the dispatch binds it to the error object exactly like the
    /// Rust special form does (FIX-CATCH-BIND).
    Handler(Vec<(String, usize, Option<String>)>),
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
    /// `(dynamic-wind before thunk after)` — dynamic extent hooks (WP-06
    /// slice 2, ADR-023). Pops `after`, `thunk`, `before` (`after` on top,
    /// the last-compiled argument), calls `before`, opens a `DynFrame::Wind`
    /// carrying both thunks, and re-pushes `thunk` for the following
    /// `:call 1`. `EndDynamicWind` closes the wind and runs `after`.
    /// Escape unwinding runs `after` innermost-first; continuation
    /// re-entry runs `before` outermost-first for extents that were not
    /// live at the invoke site.
    DynamicWind,
    EndDynamicWind,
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
    /// `(handle body ((op pat... resume) body2...) ...)` — effect handler
    /// scope (ADR-043 S1). Pops `2n` stack values: op symbol then clause
    /// closure per clause, pushed in source order; opens a
    /// `DynFrame::EffectHandler`. The body follows; on normal completion
    /// `EndEffectHandler` pops the frame and the body value is the handle
    /// value. Closed by `EndEffectHandler` or by perform unwinding.
    EffectHandler(usize),
    /// `(perform (op arg...))` — raise a computational effect (ADR-043
    /// S1). Pops `n` args then the op symbol (op evaluated first, args
    /// left-to-right); dispatches to the nearest dynamic EffectHandler
    /// clause matching `op`: captures the delimited continuation from the
    /// perform point to the handler's boundary and invokes the clause
    /// closure with the pattern arguments plus the resume continuation.
    /// No matching clause raises `UnhandledEffect`.
    Perform(usize),
    /// Close the innermost `DynFrame::EffectHandler` opened by
    /// `EffectHandler` (normal body completion).
    EndEffectHandler,
    /// Deliver the body value of a resumed effect continuation to the
    /// pending resume target (ADR-043 S1 call-style resume). Reached only
    /// by a delimited slice captured at `Perform`: pops the body value
    /// and transfers into the pending continuation captured at the
    /// resume call site.
    DeliverPending,
    /// ADR-050 Multiple Values: pop `n` evaluated arguments, push the
    /// primary (nil for zero), and record the full value vector in the
    /// thread-local values register — except for n == 1, where the
    /// single-value fast path leaves the register untouched ((values x)
    /// ≡ x, no register write at all).
    Values(u32),
    /// Bind the top k names from the values register: pops the primary,
    /// reads the register (None → single-value semantics: name 0 binds
    /// the primary, the rest nil; Some → name i binds value i, missing
    /// values nil, extras discarded), then clears the register. Arg is
    /// [first_slot, count] — the compiler reserves the name slots
    /// immediately before this instruction.
    MvBind(u32, u32),
    /// Pop the primary, read-and-clear the register into a list value
    /// (None → single-element list of the primary; zero values → empty
    /// list) and push it.
    MvList,
    /// Pop the primary and the integer index; read-and-clear the
    /// register; push value[index] (nil when out of range).
    NthValue,
    /// multiple-value-call accumulator step: pop the primary, read the
    /// register (None → [primary]) and append every value to the
    /// accumulator vector in the given local slot. Pushes nothing.
    MvCollect(usize),
    /// Pop the args vector and the callable (compiler pushes them from
    /// the func/accum temp slots in that order) and call the callable
    /// with the vector's elements as arguments — the dynamic-arity
    /// delivery of `multiple-value-call`.
    MvCall,
    /// ADR-050 §3: a values delivery whose result is consumed OUTSIDE a
    /// multiple-value context (argument position, do-intermediate, let
    /// init …) gets this seal right after the [:values] instruction —
    /// the compiler knows the consumer, so an unsealed register can only
    /// be read by an adjacent mv instruction. Unconditional clear.
    MvSeal,
    /// ADR-080 `(documentation sym)` for a named binding/module.
    DocumentationName(String),
    /// ADR-080 `(documentation expr)` for an arbitrary expression on stack top.
    DocumentationValue,
    /// ADR-080 `(set-documentation sym doc)` for a named binding.
    SetDocumentationName(String),
    /// ADR-080 `(set-documentation expr doc)` for an arbitrary target and doc on stack.
    SetDocumentationValue,
    /// ADR-080: attach `docs[idx]` to the binding `name` in the current env.
    AttachBindingDoc(String, usize),
    /// ADR-080: attach `docs[idx]` to the value on top of the stack (e.g. `syntax-rules` macro).
    AttachValueDoc(usize),
    /// ADR-080: attach `docs[idx]` to the value bound at `name` (e.g. `defgeneric`).
    AttachNameDoc(String, usize),
    /// ADR-080: attach class doc and slot docs to the class instance on top of the stack.
    AttachClassDoc(Option<usize>, Vec<Option<usize>>),
    /// ADR-080: install method with `docs[idx]`.
    MethodDoc(usize),
    /// ADR-080: install module with `docs[idx]`.
    ModuleDoc(usize),
}

#[derive(Debug, Clone)]
pub enum Constant {
    Nil,
    Boolean(bool),
    Integer(i64),
    /// An exact integer beyond the machine range (ADR-028 细则); the
    /// wire carries its decimal text.
    BigInt(num_bigint::BigInt),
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
    /// ADR-053: an improper list `(a b . c)`. The index vector is the spine
    /// item indices followed by the final improper-tail index; the rebuild
    /// goes through `Value::dotted`, so the normalization invariants (Nil
    /// tail stripped, List tail flattened) hold on the way out.
    Dotted(Vector<usize>),
    /// ADR-053: an exact rational. The normalized ratio is parsed from the
    /// wire's exact `n/d` decimal text at decode time — the tower
    /// guarantee (never an integer, never a float) is checked there, so a
    /// rebuild is infallible.
    Rational(num_rational::Ratio<num_bigint::BigInt>),
    /// ADR-053: a complex number `#c(real imag)` — both parts are indices
    /// into the constants table and must decode to REAL (non-complex)
    /// values; the rebuild type-checks them.
    Complex(usize, usize),
}

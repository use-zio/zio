//! Artifact model: modules, functions, constants, opcodes; provenance.

#[cfg(target_os = "espidf")]
use portable_atomic::AtomicU64;
use std::cell::{OnceCell, RefCell};
#[cfg(not(target_os = "espidf"))]
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Weak};

use im::Vector;
use serde::{Deserialize, Serialize};

use crate::context::{EvalEngine, EvalRuntime};
use crate::error::EvalError;
use crate::sexp::Sexp;
use crate::value::Value;

use super::*;
use crate::gc::Gc;

// ─── Public wire-level types ────────────────────────────────────────────

/// The compiled-artifact wire format version: the one number the compiler
/// emits and the runtime accepts.
///
/// This is the artifact-format axis, independent of the product version and
/// of the package `edition`: the product version never decides whether an
/// artifact can be read, and neither does `edition`. A format change bumps
/// THIS number, in the same batch that changes the producer.
///
/// ADR-088 extended the instruction set inside version 1, so a new runtime
/// read old bytecode. The ADR-096/097/098 switch is not such an extension:
/// prelude macros and `defsyntax` rules travel inside artifacts as syntax
/// constants, so a version 1 artifact compiled under the old reader would
/// expand the old shapes and be silently misread by the new VM. Version 2
/// marks the post-switch format; version 1 artifacts are refused with a
/// rebuild instruction and are never reinterpreted.
pub const MODULE_VERSION: u32 = 2;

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
    #[cfg(all(feature = "jit", target_arch = "x86_64", unix))]
    pub(crate) jit_cache: RefCell<crate::vm::jit::ModuleJitCache>,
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
/// Namespace a global call-site slot resolves in (ADR-087).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SlotNs {
    /// Bare value reads (`[:global "name"]`).
    Value,
    /// `(function x)` / `#'x` reads from function slots only.
    Fn,
    /// Call heads resolve in function slots only; value slots never supply a
    /// callable or trigger a fallback.
    Call,
}

pub struct GlobalSlot {
    /// The name this site looks up — the wire-visible payload.
    pub(crate) name: String,
    /// Which namespace this site resolves in: `Value` reads the data chain;
    /// `Fn` and `Call` read the function chain exclusively.
    pub(crate) ns: SlotNs,
    /// Unique, never-reused site identity, keying the value entry in the
    /// capturing env's direct-mapped store.
    pub(crate) site: u64,
    /// Single-hop fast-path cache (`path.len() == 1 && root.is_none()`):
    /// avoids `RefCell::borrow()` and `SlotEvidence::path` heap dereference on
    /// hot global calls. `fast_env_id == 0` means cold or multi-hop.
    pub(crate) fast_env_id: std::cell::Cell<u64>,
    pub(crate) fast_env_gen: std::cell::Cell<u64>,
    pub(crate) fast_native: std::cell::Cell<Option<crate::value::NativeKind>>,
    /// Cached zero-capture, same-env compiled function target when `path.len() == 1`:
    /// `(Arc::as_ptr(&closure.module) as usize, closure.fn_index as u32)`.
    /// `u32::MAX` means not a zero-capture same-env compiled function.
    pub(crate) fast_fn_mod: std::cell::Cell<usize>,
    pub(crate) fast_fn_index: std::cell::Cell<u32>,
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
    /// Engine-root chain generations visited after the captured lexical env.
    pub(crate) root_path: Vec<(u64, u64)>,
    /// Cached `NativeKind` when the resolved binding is a `NativeFunction`,
    /// avoiding `env.slot_values.borrow()` on multi-hop native fast paths.
    pub(crate) native_kind: Option<crate::value::NativeKind>,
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
            fast_env_id: std::cell::Cell::new(self.fast_env_id.get()),
            fast_env_gen: std::cell::Cell::new(self.fast_env_gen.get()),
            fast_native: std::cell::Cell::new(self.fast_native.get()),
            fast_fn_mod: std::cell::Cell::new(self.fast_fn_mod.get()),
            fast_fn_index: std::cell::Cell::new(self.fast_fn_index.get()),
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
            fast_env_id: std::cell::Cell::new(0),
            fast_env_gen: std::cell::Cell::new(0),
            fast_native: std::cell::Cell::new(None),
            fast_fn_mod: std::cell::Cell::new(0),
            fast_fn_index: std::cell::Cell::new(u32::MAX),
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
    /// ADR-088 §1.1: one local index per `&state` slot of a clause /
    /// `&result` function, in slot order (empty otherwise). The
    /// DISPATCHING run fills each listed local with the selected prompt's
    /// state descriptor for THIS call — the state view rides run-frame
    /// private metadata, never a user parameter, so `&rest`, `&optional`,
    /// `&key` and multi-value `&result` arity are untouched. A descriptor
    /// is a shared `BindingCell::State` cell (source identity, slot,
    /// origin cell); nested closures capture it through the ordinary
    /// capture plan, so a closure created inside a branch resolves its
    /// state references against that branch and falls back to its origin
    /// slot outside any derived mapping.
    pub state_locals: Vec<u32>,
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
    /// Single-entry hot cache `(source_map_ptr, source_id)` after spans are
    /// decoded, avoiding RefCell borrows and linear scans on cross-module calls.
    pub(crate) last_bind: std::cell::Cell<(usize, usize)>,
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
    /// Enter a compilation unit registered in the engine's SourceMap.
    /// The runtime reentry faces (`eval`, `load`, Where predicate forms)
    /// drive the loader through the `EvalEngine` trait — no context
    /// downcast — so the guard takes the trait surface it actually reads.
    pub(crate) fn enter(rt: &dyn EvalRuntime, source_id: crate::span::SourceId) -> Self {
        let origin = CompilationSource {
            map: Arc::clone(rt.source_map()),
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
            // Shared handle, not `get`: no deep SourceFile clone, and no
            // map lock held past this lookup. The one remaining O(file)
            // cost is the text clone below into owned provenance —
            // unavoidable while `SourceFile.source` stays a plain
            // `String` (an `Arc<str>` swap would add a copy to every
            // registration instead, a net loss).
            let file = origin.map.shared_source(origin.id)?;
            if file.name != name {
                return None;
            }
            let source = Arc::new(SourceProvenance::new(file.source.clone()));
            source
                .registrations
                .borrow_mut()
                .push((Arc::downgrade(&origin.map), origin.id));
            origin.provenance = Some((file.name.clone(), source));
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
            last_bind: std::cell::Cell::new((0, 0)),
        }
    }

    /// Register this provenance's text under `name` in the engine's
    /// SourceMap and return its id, reusing an existing registration for
    /// the same map. Span metadata is decoded once per provenance —
    /// through the installed Zi reader, never a second hidden Rust parse —
    /// whether or not the registration already existed (macro constructors
    /// pre-seed registrations, and compile errors still need spans).
    #[inline]
    pub(crate) fn bind(
        &self,
        name: &str,
        engine: &dyn EvalEngine,
    ) -> Result<crate::span::SourceId, EvalError> {
        let source_map = engine.source_map();
        let map_ptr = Arc::as_ptr(source_map) as usize;
        let (cached_ptr, cached_id) = self.last_bind.get();
        if cached_ptr == map_ptr && cached_id != 0 {
            return Ok(crate::span::SourceId(cached_id));
        }
        self.bind_slow(name, source_map, map_ptr, engine)
    }

    #[cold]
    fn bind_slow(
        &self,
        name: &str,
        source_map: &Arc<crate::span::SourceMap>,
        map_ptr: usize,
        engine: &dyn EvalEngine,
    ) -> Result<crate::span::SourceId, EvalError> {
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
        if self.spans.get().is_some() {
            self.last_bind.set((map_ptr, id.0));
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
pub(crate) const COMPILER_PARTS: [(&str, &str); 6] = [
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
        "declare.zio",
        include_str!("../../assets/compiler/declare.zio"),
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

/// ADR-088 §5.1 extent cleanup policy: run the exit hook at every real
/// exit, or discharge the shared release token so it runs at most once
/// per logical extent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtentCleanup {
    EachExit,
    Once,
}

impl ExtentCleanup {
    /// Wire/convert code: 0 = `:each-exit`, 1 = `:once`.
    pub const fn code(self) -> u8 {
        match self {
            Self::EachExit => 0,
            Self::Once => 1,
        }
    }
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::EachExit),
            1 => Some(Self::Once),
            _ => None,
        }
    }
    pub const fn keyword(self) -> &'static str {
        match self {
            Self::EachExit => "each-exit",
            Self::Once => "once",
        }
    }
}

/// ADR-088 §5.1 extent re-entry policy: a continuation may re-enter the
/// extent, or the exclusive activation refuses any post-release re-mount.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtentReentry {
    Allow,
    Deny,
}

impl ExtentReentry {
    /// Wire/convert code: 0 = `:allow`, 1 = `:deny`.
    pub const fn code(self) -> u8 {
        match self {
            Self::Allow => 0,
            Self::Deny => 1,
        }
    }
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::Allow),
            1 => Some(Self::Deny),
            _ => None,
        }
    }
    pub const fn keyword(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Deny => "deny",
        }
    }
}

/// ADR-089 决定 2: the kind of one layer activation increment. Mirrors
/// `zos::layer::LayerFrame`: `Activate` from `(with-layers [L…])`,
/// `Mask` from `(without-layers [L…])`, `MaskAll` from the
/// `(without-layers :all …)` barrier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayerOp {
    Activate,
    Mask,
    MaskAll,
}

impl LayerOp {
    /// Wire/convert code: 0 = `:activate`, 1 = `:mask`, 2 = `:mask-all`.
    pub const fn code(self) -> u8 {
        match self {
            Self::Activate => 0,
            Self::Mask => 1,
            Self::MaskAll => 2,
        }
    }
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::Activate),
            1 => Some(Self::Mask),
            2 => Some(Self::MaskAll),
            _ => None,
        }
    }
    pub const fn keyword(self) -> &'static str {
        match self {
            Self::Activate => "activate",
            Self::Mask => "mask",
            Self::MaskAll => "mask-all",
        }
    }

    pub fn from_keyword(keyword: &str) -> Option<Self> {
        match keyword {
            "activate" => Some(Self::Activate),
            "mask" => Some(Self::Mask),
            "mask-all" => Some(Self::MaskAll),
            _ => None,
        }
    }
}

/// ADR-088 §1.1: the frozen state seed an extracted `#'resume` handle
/// carries. `source_identity` is the identity of the state context the
/// alias was extracted under; `values` are slot-ordered (slot, cell)
/// pairs — the resolved cells at extraction time. Every `call` of the
/// handle forks independent branch cells from this seed (shallow value
/// clones — the stored values stay shared by reference); siblings never
/// share it, and the compose fork keys the branch's derived mapping on
/// `source_identity` so pre-resume closures map onto the branch.
#[derive(Debug, Clone)]
pub(crate) struct SeedFork {
    pub source_identity: u64,
    pub values: Vec<(u32, Gc<RefCell<BindingCell>>)>,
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
    Declare(Box<(usize, String, Option<BindingSource>)>),
    /// Read a global by call-site slot (ADR-039). The operand indexes the
    /// module's slot table, which owns the name and the generation-checked
    /// cached resolution; the wire form stays `[:global "name"]`. Slot
    /// access that fails verification falls back silently to by-name
    /// lookup — it never errors because of the cache.
    Global(u32),
    /// Read a global in the FUNCTION namespace (ADR-044): head positions
    /// and `(function x)`. The slot resolves through function slots only.
    /// Wire form stays `[:global-fn "name"]`.
    GlobalFn(u32),
    /// Read a global at a CALL HEAD. The `SlotNs::Call` walk resolves only
    /// function slots; lexical function bindings compile to local loads.
    /// Wire form stays `[:global-call "name"]`.
    GlobalCall(u32),
    /// ADR-072 strict Lisp-2: raise the typed head error for a symbol head
    /// the compiler knows is a LEXICAL value binding (let / loop / params
    /// / local def) with no function-slot shadow. Raised at RUNTIME (not a
    /// compile rejection) so every face reports the same catchable
    /// `symbol-not-found` error with the `call` hint. Wire form
    /// `[:head-not-function "name"]`.
    HeadNotFunction(Box<String>),
    /// Same strict-head rejection, but the compiler retained the lexical
    /// value slot so ADR-062 can report a pending definition first.
    HeadNotFunctionBinding(Box<(BindingSource, String)>),
    SetGlobal(Box<String>),
    /// Begin a value definition before evaluating its initializer (ADR-062).
    DefineBegin(Box<String>),
    /// Begin a reserved lexical definition in the existing local cell.
    DefineBeginLocal(Box<(usize, String)>),
    /// `defvar` check: skip the initializer and leave the current value on
    /// the stack when bound, otherwise reserve the name and continue.
    DefineIfUnboundBegin(Box<(String, usize)>),
    Define(Box<String>),
    /// Write the function slot (ADR-044 `defun`): the value on top of the
    /// stack becomes the head-namespace binding of `name`. Wire form
    /// `[:define-fn "name"]`.
    DefineFn(Box<String>),
    /// ADR-044 B4 `defvar`: the value on top of the stack installs ONLY
    /// when `name` is unbound (chain-wide); either way the CURRENT value
    /// is pushed. The init form has already run — the compiled face's
    /// documented divergence from CL's never-evaluate (the binding
    /// OUTCOME is CL-correct). Wire form `[:define-if-unbound "name"]`.
    DefineIfUnbound(Box<String>),
    /// R-EVAL-10 `defconstant`: the value on top of the stack installs
    /// only when `name` is unbound chain-wide; an already-bound name
    /// keeps its binding when the new value is EQUAL (same-value
    /// redefinition is idempotent — the CURRENT value is pushed, and the
    /// optional doc index is attached only on the fresh-bind path, never
    /// overwriting an existing binding's doc), and a different value is
    /// the same typed invalid-form rejection as the AST face ("already
    /// bound to a different value"). The initializer has already
    /// evaluated — CL defconstant re-evaluates too. Wire form
    /// `[:define-constant "name" doc-index-or-nil]`.
    DefineConstant(Box<(String, Option<usize>)>),
    /// R-EVAL-10 `defconstant` in a LEXICAL scope: the local slot was
    /// reserved by the compiler (`zc-reserve`, so an unbound cell falls
    /// back to the outer binding). The value on top of the stack is
    /// compared with the chain-wide existing value read through the
    /// slot: equal → idempotent keep (the slot stays as-is, the current
    /// value is pushed), different → the typed rejection, unbound → the
    /// value installs into the slot. Wire form
    /// `[:define-constant-local slot "name"]`.
    DefineConstantLocal(Box<(usize, String)>),
    /// ADR-087 D1: a compound call head that is neither a symbol, a
    /// `(fn …)` form nor a keyword. Raised at RUNTIME at the
    /// head position — before the head expression and any argument
    /// evaluate — so all three faces agree, including on unreachable
    /// branches and inside try. Catchable as `invalid-form`; the message
    /// carries the `call` hint. Wire form `[:head-not-callable]`.
    HeadNotCallable,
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
    /// Protect a stack region. Targets are tested in the compiler's order
    /// (written order — ADR-087 决定 2: category and class clauses mix in
    /// one pass, first match wins); the catch gets a child `*error*`
    /// binding. Each entry optionally names the three-element catch
    /// binding — when present, the dispatch binds it to the error object
    /// exactly like the Rust special form does (FIX-CATCH-BIND). A
    /// [`CatchSelector::Class`] entry matches against the selector VALUE
    /// the compiler pushed before this instruction (the k-th class entry
    /// consumes the k-th pushed value, written order).
    Handler(Box<Vec<(CatchSelector, usize, Option<String>)>>),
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
    RestartCase(Box<Vec<(String, usize, usize)>>),
    EndRestartCase,
    /// `(unwind-protect body cleanup...)` — run every cleanup on any exit
    /// from the body (contract §5). `cleanup_fns` are zero-arg function
    /// records in this module, one per cleanup form, evaluated lazily by
    /// `EndUnwindProtect` and by error unwinding. A failing cleanup form
    /// never suppresses the original exit cause.
    UnwindProtect(Box<Vec<usize>>),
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
    /// ADR-089 决定 2: `(with-layers [L1 L2 …] body…)` / `(without-layers
    /// [L1 …] body…)` / `(without-layers :all body…)`. Pops the evaluated
    /// layer list (a vector of layer values, `nil` for the `:all`
    /// barrier), pushes the matching `LayerFrame` increment onto the
    /// engine's layer chain and a `DynFrame::Layer` owner frame; the body
    /// follows INLINE and `LayerEnd` pops both on every exit path,
    /// error unwinding included.
    LayerBegin(LayerOp),
    /// Closes the innermost compiled layer increment (the `LayerBegin`
    /// owner twin). The body's value is already on the operand stack.
    LayerEnd,
    /// `%with-extent {:cleanup … :reentry … :before … :after …} body…` —
    /// the VM's extent primitive (ADR-088 §5.1, ADR-091 §2.3). Pops
    /// `after` then `before` (`after` on top, both possibly `nil`), calls
    /// `before` while no extent exists yet, and opens a policy-carrying
    /// `DynFrame::Wind`; the body follows inline and `EndDynamicWind`
    /// closes it. `:cleanup :each-exit` × `:reentry :deny` is refused
    /// here, before install, with `invalid-extent-option-combination`.
    WithExtent(ExtentCleanup, ExtentReentry),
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
    Metadata(Box<String>),
    Macro(Box<String>),
    MacroRules(Box<String>),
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
    /// Attach the optional normal-completion clause closure to the newest
    /// effect handler. The closure is evaluated at handler installation.
    SetEffectHandlerReturn,
    /// Attach the optional `&else` fallback clause closure (ADR-088 §1)
    /// to the newest effect handler. Evaluated at handler installation;
    /// dispatch consults it only when no exact op clause in the same
    /// handler matches, before looking at outer handlers.
    SetEffectHandlerElse,
    /// Mark clause `index` of the newest effect handler as an ADR-088 §1
    /// `&once` clause: its slice continuation gets the shared
    /// single-consumption gate at dispatch.
    SetEffectHandlerOnce(usize),
    /// Declare the newest effect handler shallow (ADR-088 §1): the first
    /// hit unloads its dispatch eligibility and `&result` adapter.
    SetEffectHandlerShallow,
    /// Prepare the current handler's `:return` clause as the callee for the
    /// following ordinary `Call(1)`. The handler stays inactive until the
    /// paired EndEffectHandlerReturn instruction.
    RunEffectHandlerReturn,
    /// Reactivate the handler after its `:return` clause completes.
    EndEffectHandlerReturn,
    /// ADR-088 §1.1 `&state`: the ATOMIC stateful install — one opcode
    /// pops the `states` ALREADY-EVALUATED init values (each compiled and
    /// executed as an ordinary zero-arg call BEFORE this instruction,
    /// left-to-right, so an initform `perform` dispatches to the handlers
    /// outside the install point and a resume into it runs through the
    /// normal call machinery) and the `2 × clauses` `[op, clause]` pair
    /// values, then installs ONE prompt whose fresh activation carries
    /// the state cells minted from those values. ATOMIC because a
    /// staging-plus-consume pair across two opcodes could lose the staged
    /// values or attach them to a foreign prompt across a fuel/host
    /// pause, a continuation transfer, or a jump — adjacency validation
    /// cannot rule out a stop/resume between the two dispatches. The
    /// engine arm reuses the existing `EffectHandler` install path.
    /// Stateless handlers keep emitting the plain `[:effect-handler n]`
    /// opcode — old wire and layout untouched.
    EffectHandlerWithStates(Box<(usize, usize)>),
    /// ADR-088 §1.1: read the state slot whose descriptor cell lives at
    /// `local`. The descriptor (`BindingCell::State`: source identity,
    /// slot, origin cell) resolves innermost-first through the dynamic
    /// chain — a frame carrying the descriptor's identity serves its own
    /// cell, a forked frame's derived mapping (keyed by SOURCE identity +
    /// slot, folded over the fork's ancestor chain so closures survive at
    /// least three derivation levels, never carrying siblings) serves the
    /// branch cell, and a full miss falls back to the descriptor's origin
    /// cell — the closure's own original slot, alive as long as the
    /// closure.
    StateLoad(usize),
    /// ADR-088 §1.1: assign through the same resolution as `StateLoad`;
    /// the write lands in the resolved branch/activation cell. Isolation
    /// is slot-level only — the stored value is shared by reference, and
    /// normal mutable lexicals keep their untouched `Shared` semantics.
    StateStore(usize),
    /// ADR-088 §1.1: the VALUE-POSITION reference of a clause-local
    /// `resume` fn slot (`#'resume`; any flet/let shadow named `resume`
    /// compiles as an ordinary binding and never reaches here). Loads the
    /// raw `%effect-k` continuation from `cont` and mints the extracted
    /// handle: a continuation that shares every captured segment and the
    /// `&once` gate but carries its OWN state seed — the (identity,
    /// value) snapshot of the `states` locals (operand
    /// `[cont-local, [[slot state-local] …]]`) resolved at THIS reference
    /// point. Every `call` of the handle forks independent branch cells
    /// from that frozen seed; the raw continuation keeps forking live at
    /// its call points. The engine arm shares the captured frames instead
    /// of deep-cloning them — allocation is the seed only.
    ExtractResume(Box<(usize, Vec<(u32, usize)>)>),
    /// `(perform (op arg...))` — raise a computational effect (ADR-043
    /// S1). Pops `n` args then the op symbol (op evaluated first, args
    /// left-to-right); dispatches to the nearest dynamic EffectHandler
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
    DocumentationName(Box<String>),
    /// ADR-080 `(documentation expr)` for an arbitrary expression on stack top.
    DocumentationValue,
    /// ADR-080 `(set-documentation sym doc)` for a named binding.
    SetDocumentationName(Box<String>),
    /// ADR-080 `(set-documentation expr doc)` for an arbitrary target and doc on stack.
    SetDocumentationValue,
    /// ADR-080: attach `docs[idx]` to the binding `name` in the current env.
    AttachBindingDoc(Box<(String, usize)>),
    /// ADR-080: attach `docs[idx]` to the value on top of the stack (e.g. `syntax-rules` macro).
    AttachValueDoc(usize),
    /// ADR-080: attach `docs[idx]` to the value bound at `name` (e.g. `defgeneric`).
    AttachNameDoc(Box<(String, usize)>),
    /// ADR-080: attach class doc and slot docs to the class instance on top of the stack.
    AttachClassDoc(Box<(Option<usize>, Vec<Option<usize>>)>),
    /// ADR-080: install method with `docs[idx]`.
    MethodDoc(usize),
    /// ADR-080: install module with `docs[idx]`.
    ModuleDoc(usize),
}

/// Compact runtime instruction gate: cold metadata/definition/handler payloads
/// stay boxed behind thin 8-byte pointers so `size_of::<Instruction>()` stays
/// <= 16 bytes (down from 72 bytes — 4 instructions per 64B L1 cache line).
const _: () = assert!(
    std::mem::size_of::<Instruction>() <= 16,
    "Instruction must stay <= 16 bytes"
);

/// One catch-table entry's selector (ADR-087 决定 2 / R-ERR-08/09): a
/// legacy R-ERR-05 category name, or a class selector whose value rides
/// the operand stack at install time.
#[derive(Debug, Clone, PartialEq)]
pub enum CatchSelector {
    /// A frozen R-ERR-05 category name (`extract_error_type` output, or
    /// the wildcard `any`). Matched against the error's category exactly
    /// as before.
    Category(String),
    /// A class selector: matches when the error projects onto a kernel
    /// Error-family instance whose class is the selector class or
    /// inherits from it (`is_subclass_of`, the same judgment the ONE
    /// effect selection uses). The selector VALUE is not on the wire or
    /// in this entry — the compiler evaluates it (ordinary value
    /// resolution, never compile-time eval) and pushes it before the
    /// `handler` instruction; the install pops the values into the
    /// frame in written order.
    Class,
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

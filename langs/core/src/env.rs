use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::Ordering;

// ADR-076/077: espidf (riscv32imc) has no AtomicU64 in std.
#[cfg(target_os = "espidf")]
use portable_atomic::AtomicU64;
#[cfg(not(target_os = "espidf"))]
use std::sync::atomic::AtomicU64;

use crate::error::EvalError;
use crate::gc::{Gc, Trace};
use crate::span::Span;
use crate::value::Value;
use im::Vector;

/// Identity source for environments. Ids are never reused, so a slot cache
/// (ADR-039) can key on one without pinning the env alive or risking a
/// freed-and-reallocated collision.
static ENV_SEQ: AtomicU64 = AtomicU64::new(1);

/// Direct-mapped breadth of an env's slot-value store (ADR-039): the number
/// of distinct call sites one env can hold cached resolutions for before a
/// capture replaces another's entry. A displaced site simply falls back to
/// by-name lookup and re-captures — replacement is silent and correct, and
/// costs the same as the pre-slot by-name path (the capture reuses the
/// site's existing evidence storage, so a displaced site pays no
/// allocation).
const SLOT_VALUE_BUCKETS: usize = 128;
const _: () = assert!(SLOT_VALUE_BUCKETS.is_power_of_two());

/// One cached global call-site resolution (ADR-039). Values live in the
/// capturing env — Gc-traced storage — and never inside the artifact: an
/// `Arc<ModuleArtifact>` holding a cached closure of its own module would
/// pin the module through the closure's artifact handle, an uncollectable
/// cycle. Keyed by the site's never-reused identity; a same-bucket capture
/// from another site replaces the entry.
pub(crate) struct SlotValueEntry {
    pub(crate) site: u64,
    pub(crate) value: Value,
}

/// The pre-install state of one import slot (R-MOD-13 回滚保真): a
/// require that fails half-way restores the slots it overwrote —
/// including the refresh path of a repeated require, where the earlier
/// import must come back, not an empty slot.
#[derive(Debug, Clone)]
pub struct ImportSlotSnapshot {
    /// Function-slot value before the install (None: the slot was empty).
    pub fn_value: Option<Value>,
    /// Value-slot value before the install.
    pub value: Option<Value>,
    /// The import-ledger entry before the install (None: not an import).
    pub import_source: Option<String>,
}
unsafe impl Trace for SlotValueEntry {
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        self.value.trace(visit);
    }
}

/// Only module scopes need an undo list. Keep it out of ordinary lexical
/// frames and out of the serializable ModuleScope descriptor.
#[derive(Default)]
struct ScopeState {
    scope: crate::module::ModuleScope,
    pending_methods: Option<Vec<crate::zos::gf::MethodRegistration>>,
}

pub struct Env {
    data: RefCell<HashMap<String, Value>>,
    /// Names whose definition has begun but whose initializer has not
    /// completed yet (ADR-062). Boxed and lazy so ordinary frame envs pay
    /// only one pointer; values stay out of `data` until initialization.
    #[allow(clippy::box_collection)]
    pending: RefCell<Option<Box<HashMap<String, Option<Span>>>>>,
    /// Names whose function definition is reserved but not initialized.
    /// Kept separate from value-slot pending state so a same-name `def`
    /// cannot block a function read (and vice versa).
    #[allow(clippy::box_collection)]
    pending_fns: RefCell<Option<Box<HashMap<String, Option<Span>>>>>,
    /// Function-slot bindings (ADR-044 Lisp-2): written by `defun` /
    /// `defgeneric` / `defmethod` / `defmacro`, read by head-position
    /// resolution and `(function x)` — always BEFORE the value namespace
    /// (two-pass: the whole chain's function slots, then the whole
    /// chain's values, so a lexical value binding never shadows a global
    /// function). Same Gc-traced value storage as `data`. Boxed and
    /// lazily allocated: frame envs allocate thousands of times per run
    /// and almost none of them ever binds a function — the field costs
    /// one pointer until the first `set_fn` (a plain `Option<HashMap>`
    /// would tax every frame env with the map's size; B2 measured the
    /// effect on the anchor chain, ADR-044).
    #[allow(clippy::box_collection)]
    fns: RefCell<Option<Box<HashMap<String, Value>>>>,
    /// Binding documentation (ADR-080): the per-name side table that
    /// carries the doc of a binding whose *value* has no doc slot of its
    /// own — the `defvar` family, whose values are arbitrary (an
    /// integer cannot hold a doc). The `fns` side table is the
    /// precedent: boxed and lazily allocated, so a frame env that never
    /// binds a documented name pays nothing. Plain data, never
    /// language values, so `Trace` ignores it.
    #[allow(clippy::box_collection)]
    docs: RefCell<Option<Box<HashMap<String, crate::doc::Doc>>>>,
    /// Import ledger (WP-07 slice 1, ADR-024 细则): binding name → source
    /// module display name for bindings installed by `require`. Plain data,
    /// never language values, so the `Trace` impl ignores it. A local
    /// definition removes the mark; the ledger only drives import-conflict
    /// detection, not lookup.
    imports: RefCell<HashMap<String, String>>,
    /// Modules whose require has completed into this env. Distinguishes a
    /// first-time install (collision = typed error) from an idempotent
    /// re-require (a local definition on a formerly imported name is
    /// skipped, not overwritten — ADR-024 细则 定义遮蔽导入).
    required: RefCell<HashSet<String>>,
    /// R-MOD-13: the declarative module scope gating qualified `a/b`
    /// access from this env — the prefix table a v1 module header or a
    /// v1 `require` installs, plus transient method registrations. Boxed
    /// and lazy like `fns`: a frame env pays one pointer until a scope
    /// is actually attached.
    #[allow(clippy::box_collection)]
    scope: RefCell<Option<Box<ScopeState>>>,
    outer: Option<Gc<Env>>,
    /// TRUE when this env is a lexical binding frame (parameters, let/loop,
    /// flet/labels, catch, multiple-value-bind, or a meta-evaluator frame).
    /// Function-head lookup ignores every value slot; function bindings are
    /// stored separately in `fns` for all environment tiers.
    frame: Cell<bool>,
    /// Unique, never-reused identity (see `ENV_SEQ`). Read-only after
    /// construction; single-threaded heaps make plain `u64` sound.
    id: u64,
    /// Binding-set generation (ADR-039): bumped by every mutation that can
    /// change what a name resolves to from this env — `set` (def/re-def/
    /// macro install), `set_imported` (require/:refer installs),
    /// `delete_owned` (undefine) and a `set_global` hit on this env
    /// (set! of a global). Call-site slot caches verify by comparing this
    /// counter; a miss falls back to by-name lookup. Not a resolution
    /// input itself, so `Trace` ignores it.
    generation: Cell<u64>,
    /// Cached resolutions of global call-site slots captured against this
    /// env, direct-mapped by site id. Empty (no allocation) until a first
    /// capture lands here — interpreter frames never capture, so per-call
    /// envs pay nothing. Gc-traced: entries hold language values.
    /// Definition-site lane (ADR-087 定义处卫生): private bindings a
    /// macro's definition env owns, keyed by the opaque lane key the
    /// hygiene expander mints. SEPARATE from `data`/`fns` on purpose —
    /// plain symbol resolution never consults this table, so no user
    /// spelling (source-typed, forged through string→symbol, or
    /// extracted from a published expansion) can ever address a private
    /// binding; only `Sexp::DsRef`/`Value::DsRef` routes resolve here.
    /// Boxed and lazy like `fns`: a frame env pays one pointer until a
    /// defsite reference resolves through it.
    #[allow(clippy::box_collection)]
    defsites: RefCell<Option<Box<HashMap<String, DefsiteSlot>>>>,
    /// Durable module identity (module display path) stamped at
    /// registration. Plain data, never language values, so `Trace`
    /// ignores it. The defsite lane key derives from this — never from
    /// the process-internal `id` alone — so a compiled artifact's
    /// `[:ds …]` references survive a wire reload, which mints fresh
    /// env ids.
    durable: RefCell<Option<String>>,
    /// Whether that durable identity is digest-backed — a locked pack
    /// whose lock tuple carries the content sha256 (ADR-087 D5.3).
    /// `false` for a project-tree module (display path only: a same-path
    /// revision would collide) and for a script env (process-internal).
    /// The assembly declaration registry (ADR-089 §2.3) derives its
    /// PORTABLE declaration identity from this: only digest-backed
    /// identities are content-linked and survive a wire reload.
    durable_locked: Cell<bool>,
    slot_values: RefCell<Vec<Option<SlotValueEntry>>>,
    /// The kernel-root registry (ADR-088 §2) the bootstrap installed
    /// into THIS env — only a bootstrapped base env carries one.
    /// Env-owned, never a thread-local: two live contexts on one thread
    /// each keep their own roots, a boot cannot mutate another
    /// context's, and the roots die with the env (WP-05). Boxed and
    /// lazy like `fns`: a non-base env pays one pointer. Gc-traced.
    #[allow(clippy::box_collection)]
    kernel_roots: RefCell<Option<Box<crate::zos::class::KernelRoots>>>,
    /// Session-scoped AMOP fast-path invalidation bitmap (ADR-011 / R-ZOS-10).
    /// Shared by `Rc<Cell<u32>>` across all envs in the same session so O(1)
    /// fast-path checks never walk the env chain and never leak across sessions.
    amop_flags: std::rc::Rc<Cell<u32>>,
    /// Session-scoped singleton cache for built-in value class objects (ADR-011 D6 / R-ZOS-04).
    /// Stored ONLY on the root `Env` (`outer.is_none()`) so GC `Trace` visits each cached
    /// singleton exact-once and ordinary frame envs pay only one `None` pointer.
    #[allow(clippy::box_collection)]
    builtin_classes: RefCell<Option<Box<HashMap<String, Value>>>>,
    /// Session-scoped registry for AMOP method combinations (ADR-011 / R-ZOS-10).
    /// Stored ONLY on the root `Env` (`outer.is_none()`), GC-traced, zero overhead on frames.
    #[allow(clippy::box_collection)]
    method_combinations: RefCell<Option<Box<HashMap<String, Value>>>>,
}

/// One private lane binding (ADR-087 定义处卫生): the owned slots the
/// definition env holds under the binding's real name, mirrored here
/// under the opaque lane key. Same Gc values as the definition env —
/// one ABI, no copies.
#[derive(Debug, Clone)]
pub struct DefsiteSlot {
    pub(crate) fn_value: Option<Value>,
    pub(crate) value: Option<Value>,
}

unsafe impl Trace for DefsiteSlot {
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        self.fn_value.trace(visit);
        self.value.trace(visit);
    }
}

/// Bounded `Debug`: an environment cycle (a `fn` closes over the scope
/// that defines it) sent the derived impl through Function → Env →
/// Function until the stack died. The abort then ate the diagnostic
/// that was being formatted — panic messages on cyclic scopes killed
/// the process instead of printing. Binding names and the parent chain
/// shape are what a scope diagnostic needs; values are reached through
/// the language's own tools.
impl std::fmt::Debug for Env {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let seen = std::cell::RefCell::new(std::collections::HashSet::new());
        self.debug_chain(f, &seen)
    }
}

impl Env {
    fn debug_chain(
        &self,
        f: &mut std::fmt::Formatter<'_>,
        seen: &std::cell::RefCell<std::collections::HashSet<usize>>,
    ) -> std::fmt::Result {
        // Identity is the cell address: handles in one chain are alive
        // while the chain is formatted, so cell ids distinguish distinct
        // scopes and catch the cycle.
        if !seen.borrow_mut().insert(std::ptr::from_ref(self) as usize) {
            return f.write_str("#<Env cycle>");
        }
        let data = self.data.borrow();
        let mut names: Vec<&str> = data.keys().map(String::as_str).collect();
        names.sort_unstable();
        let mut s = f.debug_struct("Env");
        s.field("bindings", &names);
        match &self.outer {
            Some(outer) => s.field("outer", &EnvDebug { env: outer, seen }),
            None => s.field("outer", &Option::<&Env>::None),
        };
        s.finish()
    }
}

/// Binds a parent scope to the seen-set of the chain being formatted.
struct EnvDebug<'a> {
    env: &'a Gc<Env>,
    seen: &'a std::cell::RefCell<std::collections::HashSet<usize>>,
}

impl std::fmt::Debug for EnvDebug<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.env.debug_chain(f, self.seen)
    }
}

unsafe impl Trace for Env {
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        self.data.trace(visit);
        self.fns.trace(visit);
        self.defsites.trace(visit);
        self.outer.trace(visit);
        self.slot_values.trace(visit);
        self.kernel_roots.trace(visit);
        self.builtin_classes.trace(visit);
        self.method_combinations.trace(visit);
        if let Some(state) = self.scope.borrow().as_ref() {
            state.pending_methods.trace(visit);
        }
    }
}

impl Env {
    pub fn new(outer: Option<Gc<Env>>) -> Self {
        let amop_flags = outer
            .as_ref()
            .map(|p| p.amop_flags.clone())
            .unwrap_or_else(|| std::rc::Rc::new(Cell::new(0)));
        Self {
            data: RefCell::new(HashMap::new()),
            pending: RefCell::new(None),
            pending_fns: RefCell::new(None),
            fns: RefCell::new(None),
            docs: RefCell::new(None),
            imports: RefCell::new(HashMap::new()),
            required: RefCell::new(HashSet::new()),
            scope: RefCell::new(None),
            outer,
            frame: Cell::new(false),
            id: ENV_SEQ.fetch_add(1, Ordering::Relaxed),
            generation: Cell::new(0),
            defsites: RefCell::new(None),
            durable: RefCell::new(None),
            durable_locked: Cell::new(false),
            slot_values: RefCell::new(Vec::new()),
            kernel_roots: RefCell::new(None),
            amop_flags,
            builtin_classes: RefCell::new(None),
            method_combinations: RefCell::new(None),
        }
    }

    /// Session-scoped AMOP fast-path bitmap handle (ADR-011 / R-ZOS-10).
    pub(crate) fn amop_flags(&self) -> std::rc::Rc<Cell<u32>> {
        self.amop_flags.clone()
    }

    /// Current AMOP fast-path bitmap bits for O(1) guard checks.
    #[inline]
    pub(crate) fn amop_flags_bits(&self) -> u32 {
        self.amop_flags.get()
    }

    /// Return the session-cached singleton class object for a built-in value type
    /// (ADR-011 D6 / R-ZOS-04), creating and caching it on the root `Env` on first access.
    pub(crate) fn get_or_insert_builtin_class(
        &self,
        name: &str,
        make: impl FnOnce() -> Value,
    ) -> Value {
        if let Some(outer) = &self.outer {
            return outer.get_or_insert_builtin_class(name, make);
        }
        if let Some(existing) = self
            .builtin_classes
            .borrow()
            .as_ref()
            .and_then(|map| map.get(name).cloned())
        {
            return existing;
        }
        let created = make();
        let mut slot = self.builtin_classes.borrow_mut();
        let map = slot.get_or_insert_with(|| Box::new(HashMap::new()));
        map.entry(name.to_string())
            .or_insert_with(|| created)
            .clone()
    }

    /// Register a session-scoped AMOP method combination on the root `Env`.
    pub(crate) fn register_method_combination(&self, name: &str, combo: Value) {
        if let Some(outer) = &self.outer {
            outer.register_method_combination(name, combo);
            return;
        }
        let mut slot = self.method_combinations.borrow_mut();
        let map = slot.get_or_insert_with(|| Box::new(HashMap::new()));
        map.insert(name.to_string(), combo);
    }

    /// Look up a session-scoped AMOP method combination by name on the root `Env`.
    pub(crate) fn get_method_combination(&self, name: &str) -> Option<Value> {
        if let Some(outer) = &self.outer {
            return outer.get_method_combination(name);
        }
        self.method_combinations
            .borrow()
            .as_ref()
            .and_then(|map| map.get(name).cloned())
    }

    /// Snapshot of AMOP method combinations registered directly on this `Env`.
    pub(crate) fn owned_method_combinations(&self) -> Vec<(String, Value)> {
        self.method_combinations
            .borrow()
            .as_ref()
            .map(|map| map.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
            .unwrap_or_default()
    }

    /// Snapshot of session-scoped AMOP method combinations registered on the root `Env`.
    pub(crate) fn root_method_combinations(&self) -> Vec<(String, Value)> {
        if let Some(outer) = &self.outer {
            return outer.root_method_combinations();
        }
        self.owned_method_combinations()
    }

    /// Install the kernel-root registry (ADR-088 §2). Only the
    /// bootstrap's `install_effect_roots` calls this, on the base env
    /// it owns.
    pub(crate) fn install_kernel_roots(&self, roots: crate::zos::class::KernelRoots) {
        *self.kernel_roots.borrow_mut() = Some(Box::new(roots));
    }

    /// The kernel-root registry installed in THIS env, if any — only a
    /// bootstrapped base env carries one.
    pub(crate) fn kernel_roots(&self) -> Option<crate::zos::class::KernelRoots> {
        self.kernel_roots.borrow().as_deref().cloned()
    }

    /// ADR-072: mark this env as a lexical binding frame. Called by the
    /// frame-creating constructors (`Env::bind`, `let`/`loop` scopes,
    /// `flet`/`labels`, `catch`, the meta evaluator's `:new`) before the
    /// env becomes reachable, so head-position resolution can tell frame
    /// value slots (never callable in head position) from the global tier.
    pub fn mark_frame(&self) {
        self.frame.set(true);
    }

    /// ADR-072: is this env a lexical binding frame (see [`Env::mark_frame`])?
    pub fn is_frame(&self) -> bool {
        self.frame.get()
    }
    pub fn set(&self, key: String, value: Value) {
        self.data.borrow_mut().insert(key.clone(), value);
        if let Some(pending) = self.pending.borrow_mut().as_mut() {
            pending.remove(&key);
        }
        // A definition replaces whatever the name was — an import re-bound
        // by `def` stops being an import (ADR-024 细则: 定义遮蔽导入).
        self.imports.borrow_mut().remove(&key);
        self.bump();
    }

    /// R-MOD-13 遮蔽登记 checkpoint: ONE gate for every module top-level
    /// user definition (value, function, macro, top-level class/generic).
    /// A definition landing on a name that is still an explicit
    /// `:refer`/`:rename` import is a typed conflict UNLESS the module
    /// header declared it `(shadow [name …])`. A script-level scope
    /// (`module: None`) keeps the ADR-024 定义遮蔽导入 behavior — the
    /// gate exists for module definitions only. Runs BEFORE the
    /// definition installs, so a rejected form never executes past its
    /// own definition and later body forms never see a half-shadowed
    /// name. The plain `set`/`set_fn` setters stay infallible: only
    /// definition forms pay the check.
    pub fn check_definition_shadow(&self, key: &str) -> Result<(), EvalError> {
        let Some(source) = self.imports.borrow().get(key).cloned() else {
            return Ok(());
        };
        let gated = self.module_scope().is_some_and(|scope| {
            scope.module.is_some() && !scope.shadow.iter().any(|name| name == key)
        });
        if gated {
            return Err(EvalError::custom(format!(
                "definition conflict: module top-level {key} collides with the import from {source}; declare (shadow [{key}]) in the module header to shadow it"
            )));
        }
        Ok(())
    }

    /// Mark a name as present before its initializer runs (ADR-062). Reads
    /// through this scope now report `UninitializedBinding` instead of
    /// falling through to an outer binding or reporting `SymbolNotFound`.
    /// Fallible since R-MOD-13: the call is the value-definition shadow
    /// checkpoint, so a definition over an unshadowed import is refused
    /// before the initializer even evaluates.
    pub fn begin_definition(
        &self,
        key: String,
        definition_site: Option<Span>,
    ) -> Result<(), EvalError> {
        // ADR-087 定义处卫生: a lane key is never a bindable name. The
        // check rides the definition checkpoint every binding form pays
        // (`def`/`defvar` family here, the meta `:begin-define`), before
        // any initializer runs.
        crate::hygiene::check_defsite_binder(&key, definition_site)?;
        self.check_definition_shadow(&key)?;
        self.data.borrow_mut().remove(&key);
        self.imports.borrow_mut().remove(&key);
        self.pending
            .borrow_mut()
            .get_or_insert_with(Box::default)
            .insert(key, definition_site);
        self.bump();
        Ok(())
    }

    /// Reserve a definition at lexical-scope entry. Unlike `begin_definition`,
    /// this keeps an existing owned binding (for example a parameter) intact;
    /// a later initializer resets it at the actual definition site.
    pub fn reserve_definition(&self, key: String, definition_site: Option<Span>) {
        if self.data.borrow().contains_key(&key) || self.is_pending_owned(&key) {
            return;
        }
        self.pending
            .borrow_mut()
            .get_or_insert_with(Box::default)
            .insert(key, definition_site);
        self.bump();
    }

    /// Reserve a local function definition independently of a same-name
    /// value definition. Function reads then report the pending function
    /// state without hiding the value namespace. Fallible since R-MOD-13:
    /// reserving a function definition IS the definition reaching this
    /// scope — an unshadowed import conflict is refused here, before the
    /// import mark would have been dropped.
    pub fn reserve_fn_definition(
        &self,
        key: String,
        definition_site: Option<Span>,
    ) -> Result<(), EvalError> {
        if self
            .pending_fns
            .borrow()
            .as_ref()
            .is_some_and(|bindings| bindings.contains_key(&key))
        {
            return Ok(());
        }
        self.check_definition_shadow(&key)?;
        self.imports.borrow_mut().remove(&key);
        self.pending_fns
            .borrow_mut()
            .get_or_insert_with(Box::default)
            .insert(key, definition_site);
        self.bump();
        Ok(())
    }

    /// The env's unique identity. Stable for the env's lifetime, never
    /// reused by a later env — safe as a cache key without pinning.
    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    /// Stamp the durable module identity (ModuleTable registration).
    /// Idempotent: the first stamp wins — a module's display name is
    /// fixed at registration. `locked` records whether that identity is
    /// digest-backed (a locked pack's lock tuple), which decides whether
    /// declaration identities derived from it are portable.
    pub(crate) fn set_durable_identity(&self, name: &str, locked: bool) {
        let mut durable = self.durable.borrow_mut();
        if durable.is_none() {
            *durable = Some(name.to_string());
            self.durable_locked.set(locked);
        }
    }

    /// The durable module identity, when this env owns a module. The
    /// defsite lane key derives from it so compiled `[:ds …]` references
    /// survive a wire reload (fresh process, fresh env ids, same module
    /// names).
    pub fn durable_identity(&self) -> Option<String> {
        self.durable.borrow().clone()
    }

    /// Whether the durable identity is digest-backed (a locked pack).
    /// `false` means every declaration identity derived from this env is
    /// process-local and must be refused across a wire boundary.
    pub fn durable_identity_locked(&self) -> bool {
        self.durable_locked.get()
    }

    /// The identity the defsite lane key derives from for this env: the
    /// durable module display path when stamped, otherwise the
    /// process-internal env id (a script env has no module name; its
    /// keys are process-local, exactly like the pre-lane mirror
    /// spellings were).
    pub fn defsite_identity(&self) -> String {
        self.durable_identity()
            .unwrap_or_else(|| format!("env{}", self.id()))
    }

    /// Install one private lane binding under the opaque lane key.
    /// Idempotent per key: an unchanged entry is not rewritten, so
    /// repeated expansions/installs never bump the generation.
    pub fn set_defsite(&self, key: &str, fn_value: Option<Value>, value: Option<Value>) {
        if let Some(existing) = self.defsites.borrow().as_ref().and_then(|m| m.get(key)) {
            if existing.fn_value == fn_value && existing.value == value {
                return;
            }
        }
        self.defsites
            .borrow_mut()
            .get_or_insert_with(Box::default)
            .insert(key.to_string(), DefsiteSlot { fn_value, value });
    }

    /// Read ONLY this env's lane table.
    pub fn get_defsite_owned(&self, key: &str) -> Option<(Option<Value>, Option<Value>)> {
        self.defsites
            .borrow()
            .as_ref()
            .and_then(|m| m.get(key))
            .map(|slot| (slot.fn_value.clone(), slot.value.clone()))
    }

    /// Chain-walking lane read (the `Sexp::DsRef`/`Value::DsRef`
    /// resolution route). The lane is never consulted by plain symbol
    /// resolution, so this is the ONLY path to a private binding.
    pub fn get_defsite(&self, key: &str) -> Option<(Option<Value>, Option<Value>)> {
        if let Some(slots) = self.get_defsite_owned(key) {
            return Some(slots);
        }
        self.outer.as_ref().and_then(|outer| outer.get_defsite(key))
    }

    /// ADR-089 §2.3: the env that OWNS the global binding `name`
    /// resolves to (the same ownership walk `set_global` uses), paired
    /// with the assembly declaration registered in ITS defsite lane —
    /// the registry lives in the owning env, keeps only the CURRENT
    /// registration (a redefinition replaces the entry, nothing
    /// historical survives), and dies with the env: no process-global
    /// table, no retained historical values or handlers.
    pub(crate) fn resolve_declaration_owner(&self, name: &str) -> Option<(String, Option<Value>)> {
        if self.data.borrow().contains_key(name) {
            let identity = self.defsite_identity();
            let lane = format!("{name}{}asm-{}", crate::hygiene::DEFSITE_MARK, identity);
            let registered = self.get_defsite_owned(&lane).and_then(|(_, value)| value);
            return Some((identity, registered));
        }
        self.outer
            .as_ref()
            .and_then(|outer| outer.resolve_declaration_owner(name))
    }

    /// The binding-set generation: changes whenever any mutation could
    /// change name resolution through this env (ADR-039).
    pub(crate) fn generation(&self) -> u64 {
        self.generation.get()
    }

    fn bump(&self) {
        self.generation.set(self.generation.get() + 1);
    }

    /// The cached resolution of global call-site `site` captured against
    /// this env, when the entry is still this site's (a direct-mapped
    /// capture from another site displaces it — the caller falls back to
    /// by-name lookup and re-captures, ADR-039).
    #[inline]
    pub(crate) fn slot_value(&self, site: u64) -> Option<Value> {
        let slots = self.slot_values.borrow();
        match slots.get((site as usize) & (SLOT_VALUE_BUCKETS - 1))? {
            Some(entry) if entry.site == site => Some(entry.value.clone()),
            _ => None,
        }
    }

    /// Borrow the cached slot value in place without cloning `Value` / `Gc`.
    #[inline]
    pub(crate) fn with_slot_value<R>(&self, site: u64, f: impl FnOnce(&Value) -> R) -> Option<R> {
        let slots = self.slot_values.borrow();
        match slots.get((site as usize) & (SLOT_VALUE_BUCKETS - 1))? {
            Some(entry) if entry.site == site => Some(f(&entry.value)),
            _ => None,
        }
    }

    /// Store a slot resolution captured against this env. Validity is not
    /// recorded here: the owning slot's evidence carries this env's
    /// generation at capture, and any later mutation bumps it, so the
    /// evidence check gates every read of the entry.
    pub(crate) fn set_slot_value(&self, site: u64, value: Value) {
        let mut slots = self.slot_values.borrow_mut();
        let index = (site as usize) & (SLOT_VALUE_BUCKETS - 1);
        if slots.len() <= index {
            slots.resize_with(index + 1, || None);
        }
        slots[index] = Some(SlotValueEntry { site, value });
    }

    /// Install a binding produced by `require`: an export of `source`, or
    /// the alias map for `source`. A collision with an existing owned
    /// binding is a typed error, with two exceptions (ADR-024 细则): an
    /// import from the same module refreshes idempotently, and — when
    /// `re_import` says this module was required here before — a name
    /// carried by a local definition is skipped (`Ok(false)`), never
    /// overwritten (定义遮蔽导入).
    pub fn set_imported(
        &self,
        key: String,
        value: Value,
        source: &str,
        re_import: bool,
    ) -> Result<bool, EvalError> {
        let existing_source = self.imports.borrow().get(&key).cloned();
        match existing_source {
            Some(from) if from == source => {
                if let Some(bindings) = self.pending.borrow_mut().as_mut() {
                    bindings.remove(&key);
                }
                self.fns
                    .borrow_mut()
                    .as_mut()
                    .and_then(|fns| fns.remove(&key));
                self.data.borrow_mut().insert(key, value);
                self.bump();
                Ok(true)
            }
            Some(from) => Err(EvalError::custom(format!(
                "import conflict: requiring {source} would install {key}, but {key} is already imported from {from}; use :as or a narrower :refer"
            ))),
            None if self.data.borrow().contains_key(&key)
                || self.is_pending_owned(&key)
                || self
                    .pending_fns
                    .borrow()
                    .as_ref()
                    .is_some_and(|bindings| bindings.contains_key(&key))
                || self.get_fn_owned(&key).is_some() =>
            {
                if re_import {
                    Ok(false)
                } else {
                    Err(EvalError::custom(format!(
                        "import conflict: requiring {source} would install {key}, but {key} is already defined in this scope; use :as or a narrower :refer"
                    )))
                }
            }
            None => {
                self.data.borrow_mut().insert(key.clone(), value);
                self.imports.borrow_mut().insert(key, source.to_string());
                self.bump();
                Ok(true)
            }
        }
    }

    /// Install a required export in the function namespace. The import
    /// ledger is shared with value imports; local function definitions
    /// clear it through `set_fn`.
    pub fn set_imported_fn(
        &self,
        key: String,
        value: Value,
        source: &str,
        re_import: bool,
    ) -> Result<bool, EvalError> {
        let existing_source = self.imports.borrow().get(&key).cloned();
        match existing_source {
            Some(from) if from == source => {
                if let Some(bindings) = self.pending_fns.borrow_mut().as_mut() {
                    bindings.remove(&key);
                }
                self.data.borrow_mut().remove(&key);
                self.fns
                    .borrow_mut()
                    .get_or_insert_with(Box::default)
                    .insert(key, value);
                self.bump();
                Ok(true)
            }
            Some(from) => Err(EvalError::custom(format!(
                "import conflict: requiring {source} would install {key}, but {key} is already imported from {from}; use :as or a narrower :refer"
            ))),
            None if self.data.borrow().contains_key(&key)
                || self.is_pending_owned(&key)
                || self
                    .pending_fns
                    .borrow()
                    .as_ref()
                    .is_some_and(|bindings| bindings.contains_key(&key))
                || self.get_fn_owned(&key).is_some() =>
            {
                if re_import {
                    Ok(false)
                } else {
                    Err(EvalError::custom(format!(
                        "import conflict: requiring {source} would install {key}, but {key} is already defined in this scope; use :as or a narrower :refer"
                    )))
                }
            }
            None => {
                self.fns
                    .borrow_mut()
                    .get_or_insert_with(Box::default)
                    .insert(key.clone(), value);
                self.imports.borrow_mut().insert(key, source.to_string());
                self.bump();
                Ok(true)
            }
        }
    }

    /// Record that `source` completed a require into this env.
    pub fn note_required(&self, source: &str) {
        self.required.borrow_mut().insert(source.to_string());
    }

    /// Whether `source` was required into this env before.
    pub fn is_required(&self, source: &str) -> bool {
        self.required.borrow().contains(source)
    }

    /// Record import provenance without conflict checks — image restore
    /// re-establishes a ledger that was validated when the import ran.
    pub fn mark_import(&self, key: &str, source: &str) {
        self.imports
            .borrow_mut()
            .insert(key.to_string(), source.to_string());
    }

    /// The source module a binding was imported from, if it still is an
    /// import (a local definition clears the mark).
    pub fn import_source(&self, key: &str) -> Option<String> {
        self.imports.borrow().get(key).cloned()
    }

    /// The ledger snapshot, for image encoding.
    #[cfg(feature = "json")]
    pub(crate) fn import_ledger(&self) -> Vec<(String, String)> {
        self.imports
            .borrow()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }

    /// Attach (or replace) this env's declarative module scope.
    pub fn set_module_scope(&self, scope: crate::module::ModuleScope) {
        self.scope
            .borrow_mut()
            .get_or_insert_with(Box::default)
            .scope = scope;
    }

    pub(crate) fn begin_module_methods(&self) {
        self.scope
            .borrow_mut()
            .as_mut()
            .expect("open module")
            .pending_methods = Some(Vec::new());
    }

    pub(crate) fn record_method(&self, registration: crate::zos::gf::MethodRegistration) {
        if let Some(pending) = self
            .scope
            .borrow_mut()
            .as_mut()
            .and_then(|s| s.pending_methods.as_mut())
        {
            pending.push(registration);
        }
    }

    pub(crate) fn finish_module_methods(&self, success: bool) {
        let pending = self
            .scope
            .borrow_mut()
            .as_mut()
            .and_then(|s| s.pending_methods.take());
        if !success {
            for method in pending.into_iter().flatten().rev() {
                method.undo();
            }
        }
    }

    /// This env's own module scope, if one is attached.
    pub fn module_scope(&self) -> Option<std::cell::Ref<'_, crate::module::ModuleScope>> {
        std::cell::Ref::filter_map(self.scope.borrow(), |state| {
            state.as_ref().map(|s| &s.scope)
        })
        .ok()
    }

    /// Whether a module scope is attached here (cheap probe for chain
    /// walks, no `Ref` guard kept alive).
    pub fn has_module_scope(&self) -> bool {
        self.scope.borrow().is_some()
    }

    /// ADR-087 prelude 定制: does THIS env's module scope hide `key`
    /// from the prelude tier? Scopes without a mask (script-level
    /// require scopes, frame envs) never hide.
    pub fn scope_hides(&self, key: &str) -> bool {
        self.module_scope()
            .is_some_and(|scope| scope.prelude_hides(key))
    }

    /// ADR-087 prelude 定制: whether a prelude mask on this chain hides
    /// `key` from lookups STARTING at `self`. Gates the engine-root
    /// fallback walks (interpreter ops, VM slot resolution), which
    /// otherwise re-enter the prelude tier behind the module env that
    /// owns the mask.
    pub fn prelude_hides_from(&self, key: &str) -> bool {
        if self.scope_hides(key) {
            return true;
        }
        self.outer
            .as_ref()
            .is_some_and(|outer| outer.prelude_hides_from(key))
    }

    /// ADR-098 决定 3: whether this lexical chain runs inside a MODULE
    /// body — a module scope that NAMES a module (a script's require
    /// scope names none, so a script keeps the plain fallback). Gates
    /// the engine-root fallback walks: inside a module the requiring
    /// scope's private bindings are not an intervening tier the module
    /// may see.
    pub(crate) fn in_module_scope(&self) -> bool {
        let own = self
            .module_scope()
            .is_some_and(|scope| scope.module.is_some());
        own || self
            .outer
            .as_ref()
            .is_some_and(|outer| outer.in_module_scope())
    }

    /// Snapshot of this env's module scope, when one is attached — the
    /// image encoder's read side (plain data, so a plain clone).
    #[cfg(feature = "json")]
    pub(crate) fn owned_scope(&self) -> Option<crate::module::ModuleScope> {
        self.module_scope().as_deref().cloned()
    }

    /// Mutate this env's module scope, creating an empty one when absent
    /// — how a top-level v1 `require` attaches a scope to a script env.
    pub fn update_module_scope<R>(
        &self,
        f: impl FnOnce(&mut crate::module::ModuleScope) -> R,
    ) -> R {
        let mut guard = self.scope.borrow_mut();
        f(&mut guard.get_or_insert_with(Box::default).scope)
    }

    /// Probe an import install WITHOUT writing it (R-MOD-13 冲突预检):
    /// the two conflict rules `set_imported_slots` applies, checked
    /// without mutating anything. A caller that installs MANY names
    /// (a `:refer` list) validates every name first, so a conflict in
    /// the last name never leaves the earlier names half-installed.
    pub fn check_import_slot(
        &self,
        key: &str,
        source: &str,
        re_import: bool,
    ) -> Result<(), EvalError> {
        match self.import_source(key) {
            Some(from) if from != source => Err(EvalError::custom(format!(
                "import conflict: requiring {source} would install {key}, but {key} is already imported from {from}; use :as or a narrower :refer"
            ))),
            Some(_) => Ok(()),
            None if self.data.borrow().contains_key(key)
                || self.is_pending_owned(key)
                || self
                    .pending_fns
                    .borrow()
                    .as_ref()
                    .is_some_and(|bindings| bindings.contains_key(key))
                || self.get_fn_owned(key).is_some() =>
            {
                if re_import {
                    Ok(())
                } else {
                    Err(EvalError::custom(format!(
                        "import conflict: requiring {source} would install {key}, but {key} is already defined in this scope; use :as or a narrower :refer"
                    )))
                }
            }
            None => Ok(()),
        }
    }
    /// Whether `key` occupies a slot in THIS env (an owned definition or
    /// a binding an earlier install wrote) — the occupancy probe behind
    /// `check_import_slot`'s defined-in-scope branch, exposed for the
    /// shape fallback supply (ADR-087 §3): a fallback spec skips names
    /// something else already claimed instead of conflicting.
    pub fn slot_occupied(&self, key: &str) -> bool {
        self.data.borrow().contains_key(key)
            || self.is_pending_owned(key)
            || self
                .pending_fns
                .borrow()
                .as_ref()
                .is_some_and(|bindings| bindings.contains_key(key))
            || self.get_fn_owned(key).is_some()
    }

    /// Snapshot one name's import state (function slot, value slot and
    /// the import ledger) so a failed require can restore it exactly.
    pub fn snapshot_import_slot(&self, key: &str) -> ImportSlotSnapshot {
        ImportSlotSnapshot {
            fn_value: self.get_fn_owned(key),
            value: self.get_owned(key),
            import_source: self.import_source(key),
        }
    }

    /// Restore one name's import state from a snapshot (R-MOD-13 回滚
    /// 保真): the function and value slots go back to their snapshot
    /// contents and the ledger entry is reinstated (or cleared). A
    /// repeated require that overwrote an earlier import restores the
    /// earlier import, not an empty slot.
    pub fn restore_import_slot(&self, key: &str, snapshot: &ImportSlotSnapshot) {
        match &snapshot.fn_value {
            Some(value) => {
                self.fns
                    .borrow_mut()
                    .get_or_insert_with(Box::default)
                    .insert(key.to_string(), value.clone());
            }
            None => {
                self.fns
                    .borrow_mut()
                    .as_mut()
                    .and_then(|fns| fns.remove(key));
            }
        }
        match &snapshot.value {
            Some(value) => {
                self.data
                    .borrow_mut()
                    .insert(key.to_string(), value.clone());
            }
            None => {
                self.data.borrow_mut().remove(key);
            }
        }
        match &snapshot.import_source {
            Some(source) => {
                self.imports
                    .borrow_mut()
                    .insert(key.to_string(), source.clone());
            }
            None => {
                self.imports.borrow_mut().remove(key);
            }
        }
        self.bump();
    }

    /// Install a required export in BOTH namespaces it occupies in the
    /// source module (R-MOD-13 双槽保真): a name exported as a function
    /// and as a value arrives in both slots here. Conflict rules match
    /// `set_imported` (ADR-024 细则); `None` clears that slot on refresh.
    pub fn set_imported_slots(
        &self,
        key: String,
        fn_value: Option<Value>,
        value: Option<Value>,
        source: &str,
        re_import: bool,
    ) -> Result<bool, EvalError> {
        let existing_source = self.imports.borrow().get(&key).cloned();
        match existing_source {
            Some(from) if from == source => {
                if let Some(bindings) = self.pending.borrow_mut().as_mut() {
                    bindings.remove(&key);
                }
                if let Some(bindings) = self.pending_fns.borrow_mut().as_mut() {
                    bindings.remove(&key);
                }
                match fn_value {
                    Some(v) => {
                        self.fns
                            .borrow_mut()
                            .get_or_insert_with(Box::default)
                            .insert(key.clone(), v);
                    }
                    None => {
                        self.fns
                            .borrow_mut()
                            .as_mut()
                            .and_then(|fns| fns.remove(&key));
                    }
                }
                match value {
                    Some(v) => {
                        self.data.borrow_mut().insert(key.clone(), v);
                    }
                    None => {
                        self.data.borrow_mut().remove(&key);
                    }
                }
                self.bump();
                Ok(true)
            }
            Some(from) => Err(EvalError::custom(format!(
                "import conflict: requiring {source} would install {key}, but {key} is already imported from {from}; use :as or a narrower :refer"
            ))),
            None if self.data.borrow().contains_key(&key)
                || self.is_pending_owned(&key)
                || self
                    .pending_fns
                    .borrow()
                    .as_ref()
                    .is_some_and(|bindings| bindings.contains_key(&key))
                || self.get_fn_owned(&key).is_some() =>
            {
                if re_import {
                    Ok(false)
                } else {
                    Err(EvalError::custom(format!(
                        "import conflict: requiring {source} would install {key}, but {key} is already defined in this scope; use :as or a narrower :refer"
                    )))
                }
            }
            None => {
                if fn_value.is_none() && value.is_none() {
                    return Ok(false);
                }
                if let Some(v) = fn_value {
                    self.fns
                        .borrow_mut()
                        .get_or_insert_with(Box::default)
                        .insert(key.clone(), v);
                }
                if let Some(v) = value {
                    self.data.borrow_mut().insert(key.clone(), v);
                }
                self.imports.borrow_mut().insert(key, source.to_string());
                self.bump();
                Ok(true)
            }
        }
    }

    /// Roll back an import this env holds from `source` (R-MOD-13 冲突回滚):
    /// a later name of the same require failing must not leave the
    /// earlier names of that require installed. Only names whose ledger
    /// entry says `source` are touched — a locally defined name survives.
    pub fn remove_import_from(&self, key: &str, source: &str) {
        let ledger = self.imports.borrow();
        if ledger.get(key).map(String::as_str) != Some(source) {
            return;
        }
        drop(ledger);
        self.imports.borrow_mut().remove(key);
        self.fns
            .borrow_mut()
            .as_mut()
            .and_then(|fns| fns.remove(key));
        self.data.borrow_mut().remove(key);
        self.bump();
    }
    /// Walk the scope chain and update the binding for `key` to `value`.
    /// Returns true if a binding was found and updated, false otherwise.
    /// The owning env's generation is bumped: a cached slot value for any
    /// name of that env is stale the moment this write lands (ADR-039).
    pub fn set_global(&self, key: &str, value: Value) -> bool {
        let owned = self.data.borrow().contains_key(key);
        let pending = self
            .pending
            .borrow()
            .as_ref()
            .is_some_and(|bindings| bindings.contains_key(key));
        if owned || pending {
            if let Some(bindings) = self.pending.borrow_mut().as_mut() {
                bindings.remove(key);
            }
            self.data.borrow_mut().insert(key.to_string(), value);
            self.bump();
            return true;
        }
        if let Some(outer) = &self.outer {
            return outer.set_global(key, value);
        }
        false
    }

    /// Read a binding and preserve the three states missing / pending /
    /// initialized. A pending name shadows outer scopes and reports the
    /// definition site that owns the uninitialized state.
    pub fn get_checked(&self, key: &str) -> Result<Option<Value>, EvalError> {
        self.get_checked_gated(key, false)
    }

    /// Chain walk with an explicit prelude mask flag (ADR-087 prelude
    /// 定制): `hide_prelude` is the OR of every module scope's mask on the
    /// chain BELOW this env. The mask filters ONLY the prelude tier — the
    /// shared base env at the chain's outermost frame — so a masked
    /// module still resolves the same name through an intervening
    /// non-prelude scope (the defining script's own globals, an enclosing
    /// module's definitions) while the base env's binding stays out of
    /// the resolution. The engine-root fallback walks pass the frame
    /// chain's mask in through this entry point.
    pub(crate) fn get_checked_gated(
        &self,
        key: &str,
        hide_prelude: bool,
    ) -> Result<Option<Value>, EvalError> {
        if hide_prelude && self.outer.is_none() {
            // The base env IS the prelude tier and the chain below it
            // hides this name: its own bindings stay out of the
            // resolution.
            return Ok(None);
        }
        let pending = self
            .pending
            .borrow()
            .as_ref()
            .and_then(|bindings| bindings.get(key).copied());
        if let Some(definition_site) = pending {
            return Err(EvalError::uninitialized_binding(key, definition_site));
        }
        if let Some(value) = self.data.borrow().get(key) {
            return Ok(Some(value.clone()));
        }
        // The mask accumulates only AFTER this env's own slots were
        // consulted: module definitions and landed imports keep winning
        // over the mask that the module itself installed.
        let hide = hide_prelude || self.scope_hides(key);
        match &self.outer {
            Some(outer) => outer.get_checked_gated(key, hide),
            None => Ok(None),
        }
    }

    /// Compatibility lookup for non-evaluation probes. Pending bindings are
    /// hidden rather than exposing a stale previous value; language reads
    /// must use `get_checked` to report the typed state.
    pub fn get(&self, key: &str) -> Option<Value> {
        self.get_gated(key, false)
    }

    /// `get` with an explicit prelude mask flag — same base-env-only
    /// filtering contract as `get_checked_gated`.
    pub(crate) fn get_gated(&self, key: &str, hide_prelude: bool) -> Option<Value> {
        if hide_prelude && self.outer.is_none() {
            return None;
        }
        if self
            .pending
            .borrow()
            .as_ref()
            .is_some_and(|bindings| bindings.contains_key(key))
        {
            return None;
        }
        if let Some(value) = self.data.borrow().get(key) {
            return Some(value.clone());
        }
        let hide = hide_prelude || self.scope_hides(key);
        self.outer
            .as_ref()
            .and_then(|outer| outer.get_gated(key, hide))
    }

    /// Install a function-slot binding (ADR-087): named functions, macros,
    /// generics, local functions and native callables live here exclusively.
    /// Completing a reserved definition clears its pending state.
    pub fn set_fn(&self, key: String, value: Value) {
        self.fns
            .borrow_mut()
            .get_or_insert_with(Box::default)
            .insert(key.clone(), value);
        if let Some(pending) = self.pending_fns.borrow_mut().as_mut() {
            pending.remove(&key);
        }
        self.imports.borrow_mut().remove(&key);
        self.bump();
    }

    /// Two-pass head-order read (ADR-044): this scope's function slot,
    /// then the rest of the chain's function slots.
    pub fn get_fn(&self, key: &str) -> Option<Value> {
        self.get_fn_gated(key, false)
    }

    /// `get_fn` with an explicit prelude mask flag — same base-env-only
    /// filtering contract as `get_checked_gated`.
    pub(crate) fn get_fn_gated(&self, key: &str, hide_prelude: bool) -> Option<Value> {
        if hide_prelude && self.outer.is_none() {
            return None;
        }
        {
            let fns = self.fns.borrow();
            // None (never bound here) and is_empty() both skip without
            // hashing the key — the overwhelming common case on frame envs.
            if let Some(fns) = fns.as_ref() {
                if !fns.is_empty() {
                    if let Some(value) = fns.get(key) {
                        return Some(value.clone());
                    }
                }
            }
        }
        let hide = hide_prelude || self.scope_hides(key);
        self.outer
            .as_ref()
            .and_then(|outer| outer.get_fn_gated(key, hide))
    }

    /// Chain-walking function read that keeps ADR-062's typed pending
    /// state: a reserved local definition in head position reports
    /// UninitializedBinding instead of the Lisp-2 head rejection.
    pub fn get_fn_checked(&self, key: &str) -> Result<Option<Value>, EvalError> {
        self.get_fn_checked_gated(key, false)
    }

    /// `get_fn_checked` with an explicit prelude mask flag — same
    /// base-env-only filtering contract as `get_checked_gated`.
    pub(crate) fn get_fn_checked_gated(
        &self,
        key: &str,
        hide_prelude: bool,
    ) -> Result<Option<Value>, EvalError> {
        if hide_prelude && self.outer.is_none() {
            return Ok(None);
        }
        if let Some(value) = self.get_fn_owned_checked(key)? {
            return Ok(Some(value));
        }
        let hide = hide_prelude || self.scope_hides(key);
        match &self.outer {
            Some(outer) => outer.get_fn_checked_gated(key, hide),
            None => Ok(None),
        }
    }

    /// Read this scope's function slot and pending-definition state without
    /// walking outward. Runtime resolution uses this while recording cache
    /// evidence for each environment it actually visits.
    pub fn get_fn_owned_checked(&self, key: &str) -> Result<Option<Value>, EvalError> {
        let pending = self.pending_fns.borrow();
        if let Some(bindings) = pending.as_ref() {
            if bindings.contains_key(key) {
                return Err(EvalError::uninitialized_binding(
                    key,
                    bindings.get(key).copied().flatten(),
                ));
            }
        }
        Ok(self.get_fn_owned(key))
    }

    /// Read only this scope's function slot.
    pub fn get_fn_owned(&self, key: &str) -> Option<Value> {
        self.fns
            .borrow()
            .as_ref()
            .and_then(|fns| fns.get(key).cloned())
    }

    /// Snapshot of this scope's own function-slot bindings, unordered.
    /// Image encoding sorts for determinism.
    pub(crate) fn owned_fn_bindings(&self) -> Vec<(String, Value)> {
        match self.fns.borrow().as_ref() {
            Some(fns) => fns
                .iter()
                .map(|(name, value)| (name.clone(), value.clone()))
                .collect(),
            None => Vec::new(),
        }
    }

    /// Restore a function-slot binding during image decode (validated when
    /// the image was written; no conflict rules on restore).
    pub fn restore_fn(&self, key: String, value: Value) {
        self.fns
            .borrow_mut()
            .get_or_insert_with(Box::default)
            .insert(key, value);
    }

    /// Read only this scope, preserving an uninitialized binding error.
    pub fn get_owned_checked(&self, key: &str) -> Result<Option<Value>, EvalError> {
        let pending = self
            .pending
            .borrow()
            .as_ref()
            .and_then(|bindings| bindings.get(key).copied());
        if let Some(definition_site) = pending {
            return Err(EvalError::uninitialized_binding(key, definition_site));
        }
        Ok(self.data.borrow().get(key).cloned())
    }

    /// Non-evaluation probe for this scope only. Language reads should use
    /// `get_owned_checked` so a pending name is not mistaken for a miss.
    pub fn get_owned(&self, key: &str) -> Option<Value> {
        if self.is_pending_owned(key) {
            return None;
        }
        self.data.borrow().get(key).cloned()
    }

    /// Whether this exact scope has an initializer in progress for `key`.
    pub fn is_pending_owned(&self, key: &str) -> bool {
        self.pending
            .borrow()
            .as_ref()
            .is_some_and(|bindings| bindings.contains_key(key))
    }

    /// Snapshot of this scope's own bindings, unordered. Image encoding
    /// sorts for determinism; evaluation order never depends on it.
    /// B5 (ADR-044): function-slot bindings are part of the scope's
    /// surface too — defun names are root-visible symbols (apropos, the
    /// symbol map, image encoding all enumerate them). A name bound in
    /// BOTH slots appears twice; consumers key by name and the closest
    /// scope wins, so the duplication is benign there.
    pub(crate) fn owned_bindings(&self) -> Vec<(String, Value)> {
        let mut out: Vec<(String, Value)> = self
            .data
            .borrow()
            .iter()
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect();
        if let Some(fns) = self.fns.borrow().as_ref() {
            for (name, value) in fns.iter() {
                out.push((name.clone(), value.clone()));
            }
        }
        out
    }

    /// Bind a documentation to a name in *this* scope (ADR-080). `None`
    /// clears the binding's doc.
    pub fn set_doc(&self, key: &str, doc: Option<crate::doc::Doc>) {
        let mut slot = self.docs.borrow_mut();
        match doc {
            Some(doc) => {
                slot.get_or_insert_with(|| Box::new(HashMap::new()))
                    .insert(key.to_string(), doc);
            }
            None => {
                if let Some(map) = slot.as_mut() {
                    map.remove(key);
                }
            }
        }
    }

    /// The documentation bound to `key` in this scope chain. The doc
    /// rides the *binding* (the ADR-080 exception to the value-borne
    /// rule): a redefinition replaces it.
    pub fn doc(&self, key: &str) -> Option<crate::doc::Doc> {
        if let Some(map) = self.docs.borrow().as_ref()
            && let Some(doc) = map.get(key)
        {
            return Some(doc.clone());
        }
        self.outer.as_ref().and_then(|outer| outer.doc(key))
    }

    /// Bind a documentation to the scope that *owns* the binding named
    /// `key`, so the doc travels with the binding unit rather than with
    /// the scope that happened to define it. Falls back to this scope
    /// when no scope in the chain owns the name.
    pub fn set_binding_doc(&self, key: &str, doc: Option<crate::doc::Doc>) {
        if self.get_owned(key).is_some() || self.get_fn_owned(key).is_some() {
            self.set_doc(key, doc);
            return;
        }
        match self.outer.as_ref() {
            Some(outer) => outer.set_binding_doc(key, doc),
            None => self.set_doc(key, doc),
        }
    }

    /// This scope's own binding docs, unordered. Image encoding sorts
    /// for determinism.
    #[cfg(feature = "json")]
    pub(crate) fn owned_docs(&self) -> Vec<(String, crate::doc::Doc)> {
        match self.docs.borrow().as_ref() {
            Some(map) => map
                .iter()
                .map(|(name, doc)| (name.clone(), doc.clone()))
                .collect(),
            None => Vec::new(),
        }
    }

    /// The enclosing scope, when this is not the root. Public so hosts
    /// and contract tests can walk a restored env chain (e.g. to the
    /// module scope a captured closure keeps alive).
    pub fn parent(&self) -> Option<Gc<Env>> {
        self.outer.clone()
    }

    /// Borrowed view of the enclosing scope, for chain walks that must
    /// not pay a handle clone per hop (P-1 / PF-6); the walk keeps the
    /// `&Gc` alive only inside the caller's borrow of the chain root.
    pub(crate) fn parent_handle(&self) -> Option<&Gc<Env>> {
        self.outer.as_ref()
    }

    /// Remove `key` from this scope only. Inherited bindings are left
    /// alone: a definition installed later re-binds the name here, so a
    /// stale same-scope binding can be cleared without touching outer
    /// capabilities.
    pub fn delete_owned(&self, key: &str) -> Option<Value> {
        self.imports.borrow_mut().remove(key);
        let removed_pending = self
            .pending
            .borrow_mut()
            .as_mut()
            .and_then(|bindings| bindings.remove(key))
            .is_some();
        let removed_pending_fn = self
            .pending_fns
            .borrow_mut()
            .as_mut()
            .and_then(|bindings| bindings.remove(key))
            .is_some();
        let removed = self.data.borrow_mut().remove(key);
        // B5 (ADR-044): an undefine clears BOTH slots — a defun binding
        // vanishes with the name, not just a def one. The install path
        // of the compiled compiler bundle relies on this: the deleted
        // stage-0 helper must not survive in the function slot and lend
        // itself to a renamed-away artifact.
        let removed_fn = self
            .fns
            .borrow_mut()
            .as_mut()
            .and_then(|fns| fns.remove(key));
        if removed.is_some() || removed_fn.is_some() || removed_pending || removed_pending_fn {
            self.bump();
        }
        removed.or(removed_fn)
    }

    /// Bind parameters to arguments in a new child environment.
    pub fn bind(
        outer: &Gc<Env>,
        params: &Vector<String>,
        args: &[Value],
    ) -> Result<Gc<Env>, EvalError> {
        if params.len() != args.len() {
            return Err(EvalError::wrong_arg_count(params.len(), args.len()));
        }
        let env = Gc::new(Env::new(Some(outer.clone())));
        env.mark_frame();
        for (p, a) in params.iter().zip(args.iter()) {
            env.set(p.clone(), a.clone());
        }
        Ok(env)
    }

    /// Bind parameters with a rest parameter (variadic).
    /// Extra arguments are collected into a list and bound to `rest_param`.
    pub fn bind_variadic(
        outer: &Gc<Env>,
        params: &Vector<String>,
        rest_param: &Option<String>,
        args: &[Value],
    ) -> Result<Gc<Env>, EvalError> {
        let min_args = params.len();
        if args.len() < min_args {
            // ADR-044 L1 增补注: parameter-binding under-min carries the
            // typed CL name (missing-required-arg); the generic min-arity
            // error keeps serving native/macro arity checks.
            return Err(EvalError::missing_required_arg(min_args, args.len()));
        }
        let env = Gc::new(Env::new(Some(outer.clone())));
        env.mark_frame();
        // Bind named params
        for (i, p) in params.iter().enumerate() {
            env.set(p.clone(), args[i].clone());
        }
        // Bind rest args as a list
        if let Some(rest) = rest_param {
            let rest_list: Vector<Value> = args.iter().skip(min_args).cloned().collect();
            env.set(rest.clone(), Value::from_spine(Arc::new(rest_list)));
        }
        Ok(env)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use im::vector;

    #[test]
    fn test_env_set_get() {
        let env = Gc::new(Env::new(None));
        env.set("x".to_string(), Value::Integer(10));
        assert_eq!(env.get("x"), Some(Value::Integer(10)));
    }

    #[test]
    fn test_env_lexical_scoping() {
        let outer = Gc::new(Env::new(None));
        outer.set("x".to_string(), Value::Integer(10));
        outer.set("y".to_string(), Value::Integer(20));

        let inner = Gc::new(Env::new(Some(outer.clone())));
        inner.set("x".to_string(), Value::Integer(30));

        assert_eq!(inner.get("x"), Some(Value::Integer(30)));
        assert_eq!(inner.get("y"), Some(Value::Integer(20)));
        assert_eq!(outer.get("x"), Some(Value::Integer(10)));
    }

    #[test]
    fn test_bind() {
        let outer = Gc::new(Env::new(None));
        let params = vector!["a".to_string(), "b".to_string()];
        let args = vec![Value::Integer(1), Value::Integer(2)];
        let env = Env::bind(&outer, &params, &args).unwrap();
        assert_eq!(env.get("a"), Some(Value::Integer(1)));
        assert_eq!(env.get("b"), Some(Value::Integer(2)));
    }

    #[test]
    fn test_bind_arity_error() {
        let outer = Gc::new(Env::new(None));
        let params = vector!["a".to_string(), "b".to_string()];
        let args = vec![Value::Integer(1)];
        let result = Env::bind(&outer, &params, &args);
        assert!(result.is_err());
    }

    #[test]
    fn test_bind_variadic() {
        let outer = Gc::new(Env::new(None));
        let params = vector!["a".to_string()];
        let args = vec![Value::Integer(1), Value::Integer(2), Value::Integer(3)];
        let env = Env::bind_variadic(&outer, &params, &Some("rest".to_string()), &args).unwrap();
        assert_eq!(env.get("a"), Some(Value::Integer(1)));
        assert_eq!(
            env.get("rest"),
            Some(Value::from_spine(Arc::new(vector![
                Value::Integer(2),
                Value::Integer(3)
            ])))
        );
    }

    #[test]
    fn test_bind_variadic_no_rest() {
        let outer = Gc::new(Env::new(None));
        let params = vector!["a".to_string(), "b".to_string()];
        let args = vec![Value::Integer(1), Value::Integer(2)];
        let env = Env::bind_variadic(&outer, &params, &None, &args).unwrap();
        assert_eq!(env.get("a"), Some(Value::Integer(1)));
        assert_eq!(env.get("b"), Some(Value::Integer(2)));
    }

    #[test]
    fn test_bind_variadic_too_few() {
        let outer = Gc::new(Env::new(None));
        let params = vector!["a".to_string(), "b".to_string()];
        let args = vec![Value::Integer(1)];
        let result = Env::bind_variadic(&outer, &params, &Some("rest".to_string()), &args);
        assert!(result.is_err());
    }
}

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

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

unsafe impl Trace for SlotValueEntry {
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        self.value.trace(visit);
    }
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
    slot_values: RefCell<Vec<Option<SlotValueEntry>>>,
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
        self.outer.trace(visit);
        self.slot_values.trace(visit);
    }
}

impl Env {
    pub fn new(outer: Option<Gc<Env>>) -> Self {
        Self {
            data: RefCell::new(HashMap::new()),
            pending: RefCell::new(None),
            pending_fns: RefCell::new(None),
            fns: RefCell::new(None),
            docs: RefCell::new(None),
            imports: RefCell::new(HashMap::new()),
            required: RefCell::new(HashSet::new()),
            outer,
            frame: Cell::new(false),
            id: ENV_SEQ.fetch_add(1, Ordering::Relaxed),
            generation: Cell::new(0),
            slot_values: RefCell::new(Vec::new()),
        }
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

    /// Mark a name as present before its initializer runs (ADR-062). Reads
    /// through this scope now report `UninitializedBinding` instead of
    /// falling through to an outer binding or reporting `SymbolNotFound`.
    pub fn begin_definition(&self, key: String, definition_site: Option<Span>) {
        self.data.borrow_mut().remove(&key);
        self.imports.borrow_mut().remove(&key);
        self.pending
            .borrow_mut()
            .get_or_insert_with(Box::default)
            .insert(key, definition_site);
        self.bump();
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
    /// state without hiding the value namespace.
    pub fn reserve_fn_definition(&self, key: String, definition_site: Option<Span>) {
        if self
            .pending_fns
            .borrow()
            .as_ref()
            .is_some_and(|bindings| bindings.contains_key(&key))
        {
            return;
        }
        self.imports.borrow_mut().remove(&key);
        self.pending_fns
            .borrow_mut()
            .get_or_insert_with(Box::default)
            .insert(key, definition_site);
        self.bump();
    }

    /// The env's unique identity. Stable for the env's lifetime, never
    /// reused by a later env — safe as a cache key without pinning.
    pub(crate) fn id(&self) -> u64 {
        self.id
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
    pub(crate) fn slot_value(&self, site: u64) -> Option<Value> {
        let slots = self.slot_values.borrow();
        match slots.get((site as usize) % SLOT_VALUE_BUCKETS)? {
            Some(entry) if entry.site == site => Some(entry.value.clone()),
            _ => None,
        }
    }

    /// Store a slot resolution captured against this env. Validity is not
    /// recorded here: the owning slot's evidence carries this env's
    /// generation at capture, and any later mutation bumps it, so the
    /// evidence check gates every read of the entry.
    pub(crate) fn set_slot_value(&self, site: u64, value: Value) {
        let mut slots = self.slot_values.borrow_mut();
        let index = (site as usize) % SLOT_VALUE_BUCKETS;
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
    pub(crate) fn import_ledger(&self) -> Vec<(String, String)> {
        self.imports
            .borrow()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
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
        match &self.outer {
            Some(outer) => outer.get_checked(key),
            None => Ok(None),
        }
    }

    /// Compatibility lookup for non-evaluation probes. Pending bindings are
    /// hidden rather than exposing a stale previous value; language reads
    /// must use `get_checked` to report the typed state.
    pub fn get(&self, key: &str) -> Option<Value> {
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
        self.outer.as_ref().and_then(|outer| outer.get(key))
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
        if let Some(outer) = &self.outer {
            return outer.get_fn(key);
        }
        None
    }

    /// Chain-walking function read that keeps ADR-062's typed pending
    /// state: a reserved local definition in head position reports
    /// UninitializedBinding instead of the Lisp-2 head rejection.
    pub fn get_fn_checked(&self, key: &str) -> Result<Option<Value>, EvalError> {
        if let Some(value) = self.get_fn_owned_checked(key)? {
            return Ok(Some(value));
        }
        match &self.outer {
            Some(outer) => outer.get_fn_checked(key),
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
    pub(crate) fn owned_docs(&self) -> Vec<(String, crate::doc::Doc)> {
        match self.docs.borrow().as_ref() {
            Some(map) => map
                .iter()
                .map(|(name, doc)| (name.clone(), doc.clone()))
                .collect(),
            None => Vec::new(),
        }
    }

    /// The enclosing scope, when this is not the root.
    pub(crate) fn parent(&self) -> Option<Gc<Env>> {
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

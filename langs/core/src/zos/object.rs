use std::any::Any;

use crate::gc::{Gc, Trace};
use crate::value::Value;

/// Flags for ObjectHeader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ObjectFlags(u8);

impl ObjectFlags {
    pub const NONE: ObjectFlags = ObjectFlags(0);
    pub const MUTABLE: ObjectFlags = ObjectFlags(1);
    /// ADR-068: the object is a CLASS object (the value bound to a class
    /// name), not an instance of a user class. Class objects carry the
    /// class they name; they are not instances of it and never migrate.
    pub const CLASS_OBJECT: ObjectFlags = ObjectFlags(2);
    /// ADR-093 L1: the object is a kernel type descriptor (an instance of
    /// the canonical kernel `Type` class built by `builtins::types`). The
    /// flag — not the class name — is what makes the object a descriptor,
    /// so a user `defclass Type` cannot forge one, and an image restore
    /// can rebind the instance onto the target session's kernel class.
    pub const TYPE_DESCRIPTOR: ObjectFlags = ObjectFlags(4);
    /// ADR-093 L1: the object is a kernel protocol record (an instance of
    /// the canonical kernel `Protocol` class built by
    /// `builtins::protocols`). Same forgery cut as `TYPE_DESCRIPTOR`.
    pub const PROTOCOL_OBJECT: ObjectFlags = ObjectFlags(8);
    /// ADR-088 §2: the object is a `make-effect` LEXICAL LABEL — the
    /// kernel-minted tag instance of the `Effect` root. The bit is set
    /// ONLY by `make-effect` at minting time (language construction
    /// paths — `make-instance` included — never set it), so the
    /// label/real-instance split is the constructor's mark, never the
    /// class identity: a real `(make-instance Effect)` is a real
    /// instance that delivers itself. The bit rides the portable
    /// image's flag word (saved/restored verbatim), so a restored
    /// label stays a label and a restored real instance stays real.
    pub const EFFECT_TAG: ObjectFlags = ObjectFlags(16);

    /// Raw bits for image encoding; `from_bits` rebuilds them.
    #[cfg(feature = "json")]
    pub(crate) fn bits(self) -> u8 {
        self.0
    }

    #[cfg(feature = "json")]
    pub(crate) fn from_bits(bits: u8) -> Self {
        ObjectFlags(bits)
    }

    /// Is this flag set?
    pub fn contains(self, other: ObjectFlags) -> bool {
        self.0 & other.0 == other.0
    }

    /// Add a flag.
    pub fn with(self, other: ObjectFlags) -> ObjectFlags {
        ObjectFlags(self.0 | other.0)
    }
}

/// Header shared by all heap-allocated ZOS objects.
#[derive(Debug, Clone)]
pub struct ObjectHeader {
    /// The class of this object (or metaclass for class objects).
    pub class: ClassRef,
    /// Object flags (mutable, etc.)
    pub flags: ObjectFlags,
    /// Unique per-instance identity (ADR-087 决定 3): minted at
    /// construction, never reused, and always fresh in a new run.
    /// `None` only for non-instance heap objects (generic functions,
    /// foreign hosts).
    pub identity: Option<u64>,
    /// The identity the image recorded for this object — a *persistent
    /// label*, not the run identity. It survives save/restore as the
    /// object's stable name across runs, while `identity` stays unique
    /// inside a run. Two restores of one image therefore produce two
    /// distinct live objects that share this label.
    pub persistent_id: Option<u64>,
}

/// A reference to a ZOS Class (thread-safe, shared).
pub type ClassRef = Gc<Class>;

/// Trait for all heap-allocated ZOS objects.
pub trait ZosObject: std::fmt::Debug {
    fn header(&self) -> &ObjectHeader;
    fn as_any(&self) -> &dyn Any;
    /// Clone into a new Box. Required because `dyn ZosObject` is not Clone.
    fn clone_box(&self) -> Box<dyn ZosObject>;
    /// Enumerate the `Gc` cells directly reachable from this object's
    /// own contents (the `gc::Trace` contract routed through the trait
    /// object).
    ///
    /// The header's class edge is NOT part of this: `ObjectCell::trace`
    /// reports it once for every heap object, so an impl that repeated
    /// it would double-count the edge and make the class look
    /// outside-rooted.
    fn trace(&self, visit: &mut dyn FnMut(usize));
}

/// ZOS object equality: same registered identity and class name. Shared by
/// the `Box<dyn ZosObject>` impl and the `ObjectCell` wrapper.
pub fn zos_object_eq(a: &dyn ZosObject, b: &dyn ZosObject) -> bool {
    a.header().identity == b.header().identity && a.header().class.name == b.header().class.name
}

/// Helper to clone a Box<dyn ZosObject>.
impl Clone for Box<dyn ZosObject> {
    fn clone(&self) -> Self {
        self.clone_box()
    }
}

impl PartialEq for Box<dyn ZosObject> {
    fn eq(&self, other: &Self) -> bool {
        zos_object_eq(&**self, &**other)
    }
}

impl std::hash::Hash for Box<dyn ZosObject> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.header().identity.hash(state);
        self.header().class.name.hash(state);
    }
}

// ── Forward declarations (defined in class.rs) ─────────────────

/// The storage scope of a slot (ADR-089 决定 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotScope {
    /// Each instance carries its own value (the default).
    Instance,
    /// All instances share one value; the storage belongs to the
    /// declaring class revision's ClassVersion.
    Class,
}

/// A ZOS Class definition.
#[derive(Clone)]
pub struct Class {
    pub name: String,
    /// Direct superclasses (Vec for multiple inheritance).
    pub superclasses: Vec<ClassRef>,
    pub slots: Vec<SlotDefinition>,
    /// C3 linearized class precedence list (computed at defclass time).
    pub cpl: Vec<String>,
    /// The documentation attached to this class (ADR-080). The doc
    /// belongs to the class value, so every alias of the class shares
    /// one payload.
    pub doc: std::cell::RefCell<Option<crate::doc::Doc>>,
    /// ADR-089 决定 3: the storage of `:scope :class` slots. It belongs
    /// to this revision's ClassVersion — a committed redefinition seeds
    /// the new revision's storage once (carried values, migration
    /// functions evaluated once at commit, or the `:init`), and reads
    /// resolve through the pinned/committed revision chain.
    pub shared: std::cell::RefCell<std::collections::HashMap<String, Value>>,
    /// ADR-068: the versioned identity of this class. `None` for the
    /// synthetic classes (built-in types, dispatch fallbacks) — they are
    /// never redefined, so they carry no revision.
    pub version: Option<ClassVersion>,
    /// ADR-089 元对象闭环: the metaclass this class is an instance of.
    /// `None` means the standard metaclass (`StandardClass`); only an
    /// explicit `(:metaclass MC)` defclass option records a class here.
    /// Interior so an image restore can link it after the metaclass
    /// node itself is published (a class may be its own metaclass).
    pub metaclass: std::cell::RefCell<Option<ClassRef>>,
    /// ADR-011 D5: closed-layout class hint. A sealed class forbids
    /// subclassing, custom metaclasses, and layout-mutating updates so
    /// the VM and JIT can resolve its slots at fixed offsets.
    pub sealed: bool,
}

impl Class {
    /// Whether this class was declared `(:sealed true)` (ADR-011 D5).
    pub fn is_sealed(&self) -> bool {
        self.sealed
    }

    /// Whether this class guarantees a closed, non-extensible slot layout
    /// suitable for dense fixed-offset storage and JIT/AOT slot reads (ADR-011 D5).
    /// Requires both `(:sealed true)` and no superclasses so no open ancestor
    /// can alter the effective slot layout via `defclass` redefinition.
    pub fn is_layout_closed(&self) -> bool {
        self.sealed && self.superclasses.is_empty()
    }

    /// Number of instance-scoped slots for a closed-layout class, or `None`
    /// if the class layout is open.
    pub fn fixed_slot_count(&self) -> Option<usize> {
        if !self.is_layout_closed() {
            return None;
        }
        Some(
            self.slots
                .iter()
                .filter(|s| s.scope == SlotScope::Instance)
                .count(),
        )
    }

    /// Deterministic instance-slot offset for a closed-layout class, or
    /// `None` if the class is open or the slot is not an instance slot.
    pub fn fixed_slot_index(&self, slot_name: &str) -> Option<usize> {
        if !self.is_layout_closed() {
            return None;
        }
        self.slots
            .iter()
            .filter(|s| s.scope == SlotScope::Instance)
            .position(|s| s.name == slot_name)
    }
}

/// The class, its revision and its identity form a cycle (a revision
/// points back at the identity, the identity at the committed
/// revision). The derived `Debug` would recurse forever on that
/// cycle, so the revision is printed by its number and name only.
impl std::fmt::Debug for Class {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Class")
            .field("name", &self.name)
            .field("superclasses", &self.superclasses)
            .field("slots", &self.slots)
            .field("cpl", &self.cpl)
            .field(
                "revision",
                &self.version.as_ref().map(|version| version.number),
            )
            .field("sealed", &self.sealed)
            .finish()
    }
}

unsafe impl Trace for Class {
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        for superclass in &self.superclasses {
            superclass.trace(visit);
        }
        for slot in &self.slots {
            slot.initform.trace(visit);
            slot.type_spec.trace(visit);
            if let Some(env) = &slot.type_env {
                env.trace(visit);
            }
            if let Some(env) = &slot.initform_env {
                env.trace(visit);
            }
        }
        self.shared.trace(visit);
        self.metaclass.trace(visit);
        if let Some(version) = &self.version {
            version.trace(visit);
        }
    }
}

/// The logical identity of a class (ADR-068).
///
/// A class *name* denotes one logical class; every redefinition of that
/// name produces a new *revision* of the same identity. The identity
/// owns the current-revision pointer — the single atomic switch an
/// `update-class` transaction performs.
#[derive(Debug)]
pub struct ClassIdentity {
    pub name: String,
    /// The committed revision. Committing a transaction swaps this
    /// pointer in one step (ADR-068 决定 1); a rejected transaction
    /// leaves it exactly as it was (回滚：旧版本原样生效).
    pub current: std::cell::RefCell<Option<ClassRef>>,
    /// The next revision number to hand out.
    pub next_number: std::cell::Cell<u64>,
    /// The kernel-root mark (ADR-088 §2), set only by the bootstrap that
    /// creates the root identities. The mark — not the name — is what
    /// every membership check compares, so an arbitrary same-name class
    /// can never pass for a root, and because the mark rides the
    /// identity instead of a thread-local table, two live contexts on
    /// one thread each keep their own roots and a boot cannot mutate
    /// another context's. Plain `Copy` data; `Trace` ignores it.
    pub kernel: std::cell::Cell<Option<crate::zos::class::KernelRoot>>,
    /// ADR-011 D1 (超类变更级联重算): the identities of every class
    /// committed with this identity among its direct superclasses —
    /// the subclass registry a superclass change walks to relinearize
    /// the descendants' CPLs. Registered by `commit` only, so a
    /// rejected transaction never records a child.
    pub subclasses: std::cell::RefCell<Vec<ClassIdentityRef>>,
}

impl ClassIdentity {
    /// The committed revision. Every identity has one — the identity is
    /// created together with its first revision.
    pub fn current(&self) -> ClassRef {
        self.current
            .borrow()
            .clone()
            .expect("a class identity always has a current revision")
    }
    /// The committed revision, if one has been committed. A pending
    /// candidate (a revision built for validation but not yet committed)
    /// observes an identity with `None` here — its first definition has
    /// no committed revision to fall back to.
    pub fn current_opt(&self) -> Option<ClassRef> {
        self.current.borrow().clone()
    }

    /// The kernel-root mark (ADR-088 §2), if this identity is one.
    pub fn kernel_root(&self) -> Option<crate::zos::class::KernelRoot> {
        self.kernel.get()
    }
}

unsafe impl Trace for ClassIdentity {
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        // The current pointer is swapped by a commit; a trace that runs
        // while the swap is in flight must not panic on the borrow.
        if let Ok(current) = self.current.try_borrow() {
            current.trace(visit);
        }
        if let Ok(subclasses) = self.subclasses.try_borrow() {
            for child in &*subclasses {
                child.trace(visit);
            }
        }
    }
}

/// A reference to a class identity (shared across all its revisions).
pub type ClassIdentityRef = Gc<ClassIdentity>;

/// The migration plan that upgrades an instance from the previous
/// revision into this one (ADR-068 决定 3).
///
/// One function per changed slot. The function takes the OLD slot map
/// (keyword keys) and returns the slot's new value; a function
/// registered for a slot the new revision does not have is the
/// acknowledgement of that removal (its result is discarded).
#[derive(Debug, Clone)]
pub struct MigrationPlan {
    pub functions: Vec<(String, Value)>,
}

impl MigrationPlan {
    /// The migration function for a slot, if the plan has one.
    pub fn function(&self, slot: &str) -> Option<&Value> {
        self.functions
            .iter()
            .find(|(name, _)| name == slot)
            .map(|(_, f)| f)
    }
}

unsafe impl Trace for MigrationPlan {
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        for (_, function) in &self.functions {
            function.trace(visit);
        }
    }
}

/// The revision stamp of a class (ADR-068).
#[derive(Debug, Clone)]
pub struct ClassVersion {
    /// The logical identity this revision belongs to.
    pub identity: ClassIdentityRef,
    /// The revision number (1 for the first definition).
    pub number: u64,
    /// The revision this one replaced — the migration source.
    pub previous: Option<ClassRef>,
    /// The plan that migrates an instance from `previous` to this
    /// revision.
    pub migration: Option<Box<MigrationPlan>>,
}

unsafe impl Trace for ClassVersion {
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        self.identity.trace(visit);
        self.previous.trace(visit);
        if let Some(migration) = &self.migration {
            migration.trace(visit);
        }
    }
}

/// The lazily-migrated view of an instance (ADR-068 决定 3).
///
/// An instance carries the revision it was born with. After a class
/// commit it is upgraded on its first touch — the view is the upgraded
/// revision and its slot values, computed once and cached.
#[derive(Debug, Clone)]
pub struct InstanceView {
    /// The revision the instance presents after the migration.
    pub class: ClassRef,
    /// The revision number of that revision.
    pub number: u64,
    /// The slot values after the migration.
    pub slots: std::collections::HashMap<String, Value>,
}

unsafe impl Trace for InstanceView {
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        self.class.trace(visit);
        self.slots.trace(visit);
    }
}

/// A slot (instance variable) definition.
///
/// ## Slot Protocol 5-State Contract (ADR-085, writes via ADR-089 `set-slot!`)
///
/// Reading a slot via `(slot-value instance slot)` distinguishes five states:
/// 1. **Missing** (not in the class's effective slot table) -> `slot not found: <name>`.
/// 2. **Unbound** (exists on the class, neither supplied by `:initarg` nor
///    initialized by `:init`) -> `EvalError::UninitializedBinding { name, definition_site }`
///    (same family as ADR-062; unbound is not a value, never `nil`).
/// 3. **Nil** (exists and bound to `Value::Nil`, e.g. `:initarg :x nil` or
///    `:init nil`) -> returns `Value::Nil`.
/// 4. **Read-only** (`:readonly true`: reads succeed; `set-slot!` after the
///    initial binding, and any write to an already-bound readonly shared
///    slot, raise a typed read-only error — ADR-089 决定 3).
/// 5. **Denied** (carrier not yet reached in Tier1: no slot-level policy
///    or capability restriction exists in Tier1).
#[derive(Debug, Clone)]
pub struct SlotDefinition {
    pub name: String,
    pub initargs: Vec<String>,
    /// Unevaluated `:initform` expression stored as a `Value` (ADR-085).
    /// `None` means no `:initform` was supplied (the slot remains unbound
    /// unless an `:initarg` supplies a value); `Some(Value::Nil)` represents
    /// `:initform nil`, distinct from unbound.
    pub initform: Option<Value>,
    /// Span-preserving `Sexp` for `:initform` when parsed from source
    /// (AST/Meta), so errors during `:initform` evaluation retain source
    /// locations. Falls back to `macros::value_to_sexp` when `None` (VM
    /// constant payload or restored image).
    pub initform_sexp: Option<crate::sexp::Sexp>,
    /// Lexical environment captured at `defclass` / `update-class` time for
    /// evaluating `:initform` at `make-instance` time. Falls back to
    /// `engine.env()` when `None`.
    pub initform_env: Option<Gc<crate::env::Env>>,
    /// Source span of the slot definition (ADR-085 / ADR-062), reported as
    /// `definition_site` when reading an unbound slot raises
    /// `UninitializedBinding`.
    pub definition_site: Option<crate::span::Span>,
    pub accessor: Option<String>,
    /// `:reader fn` / `:writer fn` (ADR-089): the classic accessor names
    /// are accepted and retained on the definition; the default surface
    /// stays `slot-value` / `set-slot!`, so no extra named function is
    /// generated.
    pub reader: Option<String>,
    pub writer: Option<String>,
    /// ADR-089: the definition BARS the constructor argument (`:arg
    /// nil`). An inherited definition must not re-introduce an alias
    /// past that ban.
    pub arg_banned: bool,
    /// ADR-011 D4: the definition SPOKE about its constructor surface
    /// (`:arg …` / `:initarg …`), so its `initargs` are the whole
    /// surface — a parent's (inferred or explicit) aliases are not merged
    /// in. `false` when the initarg was auto-inferred as `:<slot-name>`.
    pub arg_given: bool,
    /// ADR-089: storage scope — `:scope :instance` (default) or
    /// `:scope :class`.
    pub scope: SlotScope,
    /// ADR-089: `:required true` — construction must supply an explicit
    /// initarg for this slot; the `:init` default does not satisfy it.
    pub required: bool,
    /// ADR-089: `:readonly true` — only the initial binding may write
    /// (see the 5-state contract above).
    pub readonly: bool,
    /// The declared type of the slot, when the definition gives one
    /// (`:type Integer`). The declaration is advisory — Zio has no
    /// static type system — but it is part of the class's contract, so
    /// a redefinition that changes it is an incompatible change
    /// (ADR-068 决定 1: 槽增/删/类型变).
    pub type_name: Option<String>,
    /// ADR-093 L1: the declared type RESOLVED once at the definition
    /// site. A leaf keeps its name symbol — judgment resolves leaf names
    /// through the environment at check time, so a `deftype` or user
    /// class defined after this class still judges correctly — and every
    /// `Where` predicate position of a combinator form is evaluated once,
    /// lexically, into a callable over the definition environment
    /// (definition-site capture: a module-private alias must not be
    /// re-bound at the write site). `None` = no `:type` declared. Judged
    /// by `builtins::types::type_matches` on construction, class-shared
    /// seeding and every slot write; refusals are the `type-error`
    /// family (ADR-093 决定 7, same family as `check-type`).
    pub type_spec: Option<Value>,
    /// The lexical environment the declared type was resolved in (the
    /// `defclass`/`update-class` site). A leaf name the definition site
    /// binds (a module-private `deftype` descriptor or class) judges as
    /// THAT binding, so a same-name re-binding at the write site cannot
    /// replace it. Falls back to `engine.env()` when `None` (restored
    /// image — the `initform_env` degradation precedent).
    pub type_env: Option<Gc<crate::env::Env>>,
    /// The documentation attached to this slot (ADR-080): the `;;` block
    /// written immediately above the slot form inside the class's slot
    /// list.
    pub doc: std::cell::RefCell<Option<crate::doc::Doc>>,
}

impl SlotDefinition {
    /// Return the unevaluated `:initform` as a `Sexp` for evaluation at
    /// `make-instance` time, preserving source spans when available.
    pub fn initform_as_sexp(&self) -> Result<Option<crate::sexp::Sexp>, crate::error::EvalError> {
        if let Some(sexp) = &self.initform_sexp {
            return Ok(Some(sexp.clone()));
        }
        match &self.initform {
            Some(val) => Ok(Some(crate::macros::value_to_sexp(val)?)),
            None => Ok(None),
        }
    }
}

/// Convert a Value to a displayable string for debugging.
pub fn value_short(v: &Value) -> String {
    match v {
        Value::Nil => "nil".into(),
        Value::Integer(i) => format!("{i}"),
        Value::Symbol(s) => (s.clone()).to_string(),
        Value::Keyword(k) => format!(":{k}"),
        Value::String(s) => format!("\"{s}\""),
        Value::Object(o) => format!("#<{}>", o.header().class.name),
        _ => format!("{v}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn class_superclass_chain_traces() {
        // Sanity: Trace for Class compiles and runs over a small chain.
        let base = Gc::new(Class {
            version: None,
            name: "base".into(),
            superclasses: vec![],
            slots: vec![],
            cpl: vec!["base".into()],
            shared: Default::default(),
            metaclass: Default::default(),
            sealed: false,
            doc: Default::default(),
        });
        let sub = Gc::new(Class {
            version: None,
            name: "sub".into(),
            superclasses: vec![base.clone()],
            slots: vec![],
            cpl: vec!["sub".into(), "base".into()],
            shared: Default::default(),
            metaclass: Default::default(),
            sealed: false,
            doc: Default::default(),
        });
        let mut seen = 0usize;
        sub.trace(&mut |_| seen += 1);
        assert!(seen >= 1, "superclass link traced");
    }
}

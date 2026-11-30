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

    /// Raw bits for image encoding; `from_bits` rebuilds them.
    pub(crate) fn bits(self) -> u8 {
        self.0
    }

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
    /// Optional unique identity (for entity tracking).
    pub identity: Option<u64>,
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
    /// contents (the `gc::Trace` contract routed through the trait object).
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

/// A ZOS Class definition.
#[derive(Debug, Clone)]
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
    /// ADR-068: the versioned identity of this class. `None` for the
    /// synthetic classes (built-in types, dispatch fallbacks) — they are
    /// never redefined, so they carry no revision.
    pub version: Option<ClassVersion>,
}

unsafe impl Trace for Class {
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        for superclass in &self.superclasses {
            superclass.trace(visit);
        }
        for slot in &self.slots {
            slot.initform.trace(visit);
            if let Some(env) = &slot.initform_env {
                env.trace(visit);
            }
        }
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
}

unsafe impl Trace for ClassIdentity {
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        // The current pointer is swapped by a commit; a trace that runs
        // while the swap is in flight must not panic on the borrow.
        if let Ok(current) = self.current.try_borrow() {
            current.trace(visit);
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
/// ## Slot Protocol 5-State Contract (ADR-085)
///
/// Reading a slot via `(slot-value instance slot)` distinguishes five states:
/// 1. **Missing** (not in the class's effective slot table) -> `slot not found: <name>`.
/// 2. **Unbound** (exists on the class, neither supplied by `:initarg` nor
///    initialized by `:initform`) -> `EvalError::UninitializedBinding { name, definition_site }`
///    (same family as ADR-062; unbound is not a value, never `nil`).
/// 3. **Nil** (exists and bound to `Value::Nil`, e.g. `:initarg :x nil` or
///    `:initform nil`) -> returns `Value::Nil`.
/// 4. **Read-only** (carrier not yet reached in Tier1: no slot write
///    primitive exists in Tier1; reads succeed).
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
    /// The declared type of the slot, when the definition gives one
    /// (`:type Integer`). The declaration is advisory — Zio has no
    /// static type system — but it is part of the class's contract, so
    /// a redefinition that changes it is an incompatible change
    /// (ADR-068 决定 1: 槽增/删/类型变).
    pub type_name: Option<String>,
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
        Value::Symbol(s) => s.clone(),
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
            doc: Default::default(),
        });
        let sub = Gc::new(Class {
            version: None,
            name: "sub".into(),
            superclasses: vec![base.clone()],
            slots: vec![],
            cpl: vec!["sub".into(), "base".into()],
            doc: Default::default(),
        });
        let mut seen = 0usize;
        sub.trace(&mut |_| seen += 1);
        assert!(seen >= 1, "superclass link traced");
    }
}

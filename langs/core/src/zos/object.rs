use std::any::Any;

use crate::gc::{Gc, Trace};
use crate::value::Value;

/// Flags for ObjectHeader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ObjectFlags(u8);

impl ObjectFlags {
    pub const NONE: ObjectFlags = ObjectFlags(0);
    pub const MUTABLE: ObjectFlags = ObjectFlags(1);

    /// Raw bits for image encoding; `from_bits` rebuilds them.
    pub(crate) fn bits(self) -> u8 {
        self.0
    }

    pub(crate) fn from_bits(bits: u8) -> Self {
        ObjectFlags(bits)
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
}

unsafe impl Trace for Class {
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        for superclass in &self.superclasses {
            superclass.trace(visit);
        }
        for slot in &self.slots {
            slot.initform.trace(visit);
        }
    }
}

/// A slot (instance variable) definition.
#[derive(Debug, Clone)]
pub struct SlotDefinition {
    pub name: String,
    pub initargs: Vec<String>,
    pub initform: Option<Value>,
    pub accessor: Option<String>,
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
            name: "base".into(),
            superclasses: vec![],
            slots: vec![],
            cpl: vec!["base".into()],
        });
        let sub = Gc::new(Class {
            name: "sub".into(),
            superclasses: vec![base.clone()],
            slots: vec![],
            cpl: vec!["sub".into(), "base".into()],
        });
        let mut seen = 0usize;
        sub.trace(&mut |_| seen += 1);
        assert!(seen >= 1, "superclass link traced");
    }
}

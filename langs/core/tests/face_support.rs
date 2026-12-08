//! Shared support for the three-face contract tests (AST / Meta / VM).
//!
//! ## Why object results are compared by observable state
//!
//! ADR-087 决定 3 gives every ZOS instance a unique run identity, and
//! `eq?` compares that identity — so two instances built by two
//! different faces are two DIFFERENT objects, exactly as two
//! `make-instance` calls in one program are. A face-parity test that
//! compared object results by `Value` equality would therefore fail
//! for the wrong reason: it would demand that two runs produce the
//! same object, which the identity contract forbids.
//!
//! What a face-parity test actually demands is that the three faces
//! OBSERVE the same thing. So an object result is compared by its
//! observable state — the class it presents and the slot values it
//! carries — and everything else keeps the ordinary structural
//! comparison.

use zio_core::value::Value;

/// Compare two face results for parity.
///
/// Objects compare by observable state (class name plus the slot
/// values they present); every other value compares structurally.
pub fn assert_same_observation(left: &Value, right: &Value, context: &str) {
    match (left, right) {
        (Value::Object(a), Value::Object(b)) => {
            let a = a.inner();
            let b = b.inner();
            assert_eq!(
                a.header().class.name,
                b.header().class.name,
                "{context}: the two faces present different classes"
            );
            let a_slots = observable_slots(a);
            let b_slots = observable_slots(b);
            let names: Vec<&String> = a_slots.keys().chain(b_slots.keys()).collect();
            let mut names: Vec<&String> = names;
            names.sort();
            names.dedup();
            for name in names {
                let a_value = a_slots.get(name);
                let b_value = b_slots.get(name);
                assert_eq!(
                    a_value, b_value,
                    "{context}: the two faces disagree on slot '{name}'"
                );
            }
        }
        _ => assert_eq!(left, right, "{context}"),
    }
}

/// The slot values an object presents, without the class-object
/// bookkeeping slot (a class object's own name is an implementation
/// detail of the binding, not observable state of the class).
fn observable_slots(
    object: &dyn zio_core::zos::object::ZosObject,
) -> std::collections::HashMap<String, Value> {
    let Some(instance) = object
        .as_any()
        .downcast_ref::<zio_core::value::ZosInstance>()
    else {
        return std::collections::HashMap::new();
    };
    zio_core::zos::class::instance_view_slots(instance)
        .into_iter()
        .filter(|(name, _)| name != "__class_name__")
        .collect()
}

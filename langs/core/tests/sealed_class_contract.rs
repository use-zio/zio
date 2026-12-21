//! ADR-011 D5 contract: `defclass (:sealed true)` closed-layout classes.
//!
//! Verifies across both AST and VM faces:
//! 1. `(:sealed true)` / `(:sealed false)` option parsing and `sealed-class?` reflection.
//! 2. Sealed classes work with `#{Class :k v}` construction, slot reads, and generic dispatch.
//! 3. Subclassing a sealed class is rejected.
//! 4. Combining `(:sealed true)` with a custom `:metaclass` is rejected, while explicit
//!    `(:metaclass StandardClass)` is accepted.
//! 5. Redefining or `update-class`-ing a sealed class (or sealing an already-open class) is rejected.
//! 6. Invalid `:sealed` option shapes are rejected with typed `invalid-form` errors.
//! 7. `Class::is_layout_closed()` and `Class::fixed_slot_index()` expose deterministic offsets
//!    for sealed classes and `None` for open classes.

use std::sync::Arc;
use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::bytecode;
use zio_core::value::Value;

fn ast_eval(source: &str) -> Result<Value, String> {
    let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("bootstrap context");
    bootstrap::eval_source(&ctx, "sealed-ast.zio", source).map_err(|e| e.to_string())
}

fn vm_eval(source: &str) -> Result<Value, String> {
    let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("bootstrap context");
    bytecode::run_source(&ctx, "sealed-vm.zio", source).map_err(|e| e.to_string())
}

fn assert_both_ok(source: &str, expected: Value) {
    let ast = ast_eval(source).unwrap_or_else(|e| panic!("AST failed: {e}"));
    let vm = vm_eval(source).unwrap_or_else(|e| panic!("VM failed: {e}"));
    assert_eq!(ast, expected, "AST mismatch");
    assert_eq!(vm, expected, "VM mismatch");
}

fn assert_both_err_contains(source: &str, needle: &str) {
    let ast_err = ast_eval(source).expect_err("AST must reject");
    let vm_err = vm_eval(source).expect_err("VM must reject");
    assert!(
        ast_err.contains(needle),
        "AST error expected {needle:?}, got: {ast_err}"
    );
    assert!(
        vm_err.contains(needle),
        "VM error expected {needle:?}, got: {vm_err}"
    );
}

#[test]
fn sealed_class_construction_reflection_and_dispatch() {
    let src = r#"
        (defclass Point ()
          ((x :initarg :x :readonly true)
           (y :initarg :y :readonly true))
          (:sealed true))
        (defclass OpenBox () ((v :initarg :v)))
        (defclass ExplicitOpen () ((v :initarg :v)) (:sealed false))
        (defgeneric manhattan (p))
        (defmethod manhattan ((p Point))
          (+ (slot-value p 'x) (slot-value p 'y)))
        (def p #{Point :x 3 :y 4})
        [(sealed-class? Point)
         (sealed-class? OpenBox)
         (sealed-class? ExplicitOpen)
         (manhattan p)]
    "#;
    assert_both_ok(
        src,
        Value::Vector(Arc::new(im::Vector::from(vec![
            Value::Boolean(true),
            Value::Boolean(false),
            Value::Boolean(false),
            Value::Integer(7),
        ]))),
    );
}

#[test]
fn subclassing_a_sealed_class_is_rejected_while_explicit_open_allows_it() {
    assert_both_err_contains(
        r#"
            (defclass Token () ((kind :initarg :kind)) (:sealed true))
            (defclass SubToken (Token) ())
        "#,
        "cannot inherit from sealed class Token",
    );

    assert_both_ok(
        r#"
            (defclass Base () ((x :initarg :x)) (:sealed false))
            (defclass Child (Base) ((y :initarg :y)) (:sealed true))
            (def c #{Child :x 10 :y 20})
            [(sealed-class? Base) (sealed-class? Child) (+ (slot-value c 'x) (slot-value c 'y))]
        "#,
        Value::Vector(Arc::new(im::Vector::from(vec![
            Value::Boolean(false),
            Value::Boolean(true),
            Value::Integer(30),
        ]))),
    );
}

#[test]
fn sealed_class_rejects_custom_metaclass_but_accepts_standard_class() {
    assert_both_err_contains(
        r#"
            (defclass CustomMC (StandardClass) ())
            (defclass Bad () () (:metaclass CustomMC) (:sealed true))
        "#,
        "cannot use custom metaclass CustomMC",
    );

    assert_both_ok(
        r#"
            (defclass OkSealed () ((v :initarg :v)) (:metaclass StandardClass) (:sealed true))
            (sealed-class? OkSealed)
        "#,
        Value::Boolean(true),
    );
}

#[test]
fn sealed_class_forbids_redefinition_update_class_and_retroactive_sealing() {
    assert_both_err_contains(
        r#"
            (defclass Point () ((x :initarg :x)) (:sealed true))
            (defclass Point () ((x :initarg :x)) (:sealed true))
        "#,
        "is sealed and cannot be redefined",
    );

    assert_both_err_contains(
        r#"
            (defclass Point () ((x :initarg :x)) (:sealed true))
            (update-class Point () ((x :initarg :x) (y :init 0)) {})
        "#,
        "is sealed and cannot be updated with update-class",
    );

    assert_both_err_contains(
        r#"
            (defclass OpenPoint () ((x :initarg :x)))
            (defclass OpenPoint () ((x :initarg :x)) (:sealed true))
        "#,
        "cannot change :sealed on redefinition",
    );
}

#[test]
fn invalid_sealed_option_shapes_are_rejected() {
    for bad in [
        "(defclass Bad () () (:sealed))",
        "(defclass Bad () () (:sealed 1))",
        "(defclass Bad () () (:sealed true false))",
    ] {
        assert_both_err_contains(bad, "(:sealed bool) requires true or false");
    }

    assert_both_err_contains(
        "(defclass Bad () () (:sealed true) (:sealed false))",
        ":sealed given twice in one defclass",
    );
}

#[test]
fn sealed_class_exposes_closed_layout_and_deterministic_slot_indices() {
    let val = vm_eval(
        r#"
            (defclass Vec2 ()
              ((count :scope :class :init 0)
               (x :initarg :x :readonly true)
               (y :initarg :y :readonly true))
              (:sealed true))
            Vec2
        "#,
    )
    .expect("sealed Vec2 class");
    let Value::Object(obj) = val else {
        panic!("expected class object");
    };
    let cls = &obj.header().class;
    assert!(cls.is_sealed());
    assert!(cls.is_layout_closed());
    assert_eq!(cls.fixed_slot_index("x"), Some(0));
    assert_eq!(cls.fixed_slot_index("y"), Some(1));
    assert_eq!(cls.fixed_slot_index("count"), None); // class-scoped, not instance slot
    assert_eq!(cls.fixed_slot_index("z"), None);

    let open_val = vm_eval("(defclass Open2 () ((x :initarg :x))) Open2").expect("open class");
    let Value::Object(open_obj) = open_val else {
        panic!("expected class object");
    };
    let open_cls = &open_obj.header().class;
    assert!(!open_cls.is_sealed());
    assert!(!open_cls.is_layout_closed());
    assert_eq!(open_cls.fixed_slot_index("x"), None);
}

#[test]
fn sealed_root_instance_uses_dense_slots_without_hashmap_or_migration() {
    let val = vm_eval(
        r#"
            (defclass Counter ()
              ((tag :scope :class :init :ok)
               (n :initarg :n :init 0 :accessor counter-n)
               (label :initarg :label :readonly true))
              (:sealed true))
            (def c #{Counter :n 10 :label "hits"})
            (set-slot! c 'n 42)
            (counter-n c 99)
            c
        "#,
    )
    .expect("dense sealed instance");

    let Value::Object(obj) = &val else {
        panic!("expected ZosInstance object");
    };
    let inst = obj
        .inner()
        .as_any()
        .downcast_ref::<zio_core::value::ZosInstance>()
        .expect("ZosInstance");

    assert!(inst.header.class.is_layout_closed());
    assert!(inst.is_dense(), "root sealed instance must use dense_slots");
    assert!(
        inst.slots.borrow().is_empty(),
        "root sealed instance must not allocate HashMap entries"
    );
    assert!(
        inst.migrated.borrow().is_none(),
        "in-place dense set-slot! must not materialize an InstanceView"
    );
    assert_eq!(inst.get_slot_raw("n"), Some(Value::Integer(99)));
    assert_eq!(
        inst.get_slot_raw("label"),
        Some(Value::String("hits".into()))
    );

    // Sealed subclass of an open base stays sealed, but falls back safely to open layout.
    let sub_val = vm_eval(
        r#"
            (defclass OpenBase () ((a :initarg :a)))
            (defclass SealedSub (OpenBase) ((b :initarg :b)) (:sealed true))
            #{SealedSub :a 1 :b 2}
        "#,
    )
    .expect("sealed subclass instance");
    let Value::Object(sub_obj) = &sub_val else {
        panic!("expected ZosInstance object");
    };
    let sub_inst = sub_obj
        .inner()
        .as_any()
        .downcast_ref::<zio_core::value::ZosInstance>()
        .expect("ZosInstance");
    assert!(sub_inst.header.class.is_sealed());
    assert!(!sub_inst.header.class.is_layout_closed());
    assert!(!sub_inst.is_dense());
}

#[test]
fn sealed_dense_slots_enforce_readonly_types_class_scope_and_unbound() {
    assert_both_err_contains(
        r#"
            (defclass Frozen () ((x :initarg :x :readonly true)) (:sealed true))
            (def f #{Frozen :x 1})
            (set-slot! f 'x 2)
        "#,
        "read-only",
    );

    assert_both_err_contains(
        r#"
            (defclass Typed () ((x :initarg :x :type Int)) (:sealed true))
            (def t #{Typed :x 1})
            (set-slot! t 'x "oops")
        "#,
        "Int",
    );

    assert_both_err_contains(
        r#"
            (defclass Partial () ((x :initarg :x)) (:sealed true))
            (def p #{Partial})
            (slot-value p 'x)
        "#,
        "x",
    );

    assert_both_ok(
        r#"
            (defclass WithShared ()
              ((shared-v :scope :class :init 10)
               (x :initarg :x :init 5))
              (:sealed true))
            (def a #{WithShared})
            (def b #{WithShared :x 20})
            (set-slot! a 'shared-v 77)
            [(slot-value a 'x) (slot-value b 'x) (slot-value b 'shared-v)]
        "#,
        Value::Vector(Arc::new(im::Vector::from(vec![
            Value::Integer(5),
            Value::Integer(20),
            Value::Integer(77),
        ]))),
    );
}

#[test]
fn sealed_dense_instance_survives_image_save_and_restore() {
    use zio_core::image::{self, ImageLimits, restore};

    let ctx1 = bootstrap::language_context(ModuleRoots::empty()).expect("ctx1");
    let inst_val = bytecode::run_source(
        &ctx1,
        "sealed-img.zio",
        r#"
            (defclass Point3D ()
              ((x :initarg :x)
               (y :initarg :y)
               (z :initarg :z :init 0))
              (:sealed true))
            (def p #{Point3D :x 1 :y 2})
            (set-slot! p 'z 3)
            p
        "#,
    )
    .expect("create sealed point");

    let encoded = image::encode_graph(&[inst_val], &ImageLimits::default()).expect("encode");
    let ctx2 = bootstrap::language_context(ModuleRoots::empty()).expect("ctx2");
    let restored =
        restore::restore_image(&ctx2, &encoded, &ImageLimits::default()).expect("restore");
    assert_eq!(restored.len(), 1);

    let Value::Object(obj) = &restored[0] else {
        panic!("expected restored object");
    };
    let inst = obj
        .inner()
        .as_any()
        .downcast_ref::<zio_core::value::ZosInstance>()
        .expect("restored ZosInstance");
    assert!(inst.header.class.is_sealed());
    assert!(inst.header.class.is_layout_closed());
    assert!(
        inst.is_dense(),
        "restored sealed instance must use dense_slots"
    );
    assert!(inst.slots.borrow().is_empty());
    assert_eq!(
        zio_core::zos::class::read_instance_slot(inst, "x").unwrap(),
        Value::Integer(1)
    );
    assert_eq!(
        zio_core::zos::class::read_instance_slot(inst, "y").unwrap(),
        Value::Integer(2)
    );
    assert_eq!(
        zio_core::zos::class::read_instance_slot(inst, "z").unwrap(),
        Value::Integer(3)
    );
}

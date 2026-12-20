//! ADR-081 contract: the generic-function extension point boundary.
//!
//! 「可见即可扩展」: `defmethod` resolves its target by name in the value
//! slot, and a resolved generic function may be extended by anyone who
//! can see it. The extension is an APPEND (existing method bodies keep
//! participating), the method set is shared globally (a method added in
//! one module is visible to every user of that generic function), a call
//! in flight keeps the method table it entered with, and the target
//! resolution fails in two distinct typed shapes.

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::bytecode;
use zio_core::context::EvalContext;
use zio_core::error::EvalError;
use zio_core::interpreter;
use zio_core::value::Value;

use crate::face_support;

#[derive(Debug, Clone, Copy)]
enum Face {
    Ast,
    Meta,
    Vm,
}

const FACES: [Face; 3] = [Face::Ast, Face::Meta, Face::Vm];

fn context() -> EvalContext {
    bootstrap::language_context(ModuleRoots::empty()).expect("language context")
}

fn run(face: Face, ctx: &EvalContext, source: &str) -> Result<Value, EvalError> {
    match face {
        Face::Ast => bootstrap::eval_source(ctx, "amop.zio", source),
        Face::Meta => interpreter::eval_source(ctx, "amop.zio", source),
        Face::Vm => bytecode::run_source(ctx, "amop.zio", source),
    }
}

fn value(source: &str) -> Value {
    let mut result: Option<Value> = None;
    for face in FACES {
        let ctx = context();
        let value = run(face, &ctx, source)
            .unwrap_or_else(|error| panic!("{face:?}: {source} failed: {error}"));
        match &result {
            None => result = Some(value),
            Some(first) => {
                face_support::assert_same_observation(first, &value, &format!("{face:?}: {source}"))
            }
        }
    }
    result.expect("at least one face")
}

/// Evaluate a module source unit and then a consumer script in the SAME
/// context per face (ADR-098: a unit whose first form is the module
/// header registers the module; the consumer requires it explicitly).
fn value_with_module(module_src: &str, script: &str) -> Value {
    let mut result: Option<Value> = None;
    for face in FACES {
        let ctx = context();
        run(face, &ctx, module_src)
            .unwrap_or_else(|error| panic!("{face:?}: module unit failed: {error}"));
        let value = run(face, &ctx, script)
            .unwrap_or_else(|error| panic!("{face:?}: {script} failed: {error}"));
        match &result {
            None => result = Some(value),
            Some(first) => {
                face_support::assert_same_observation(first, &value, &format!("{face:?}: {script}"))
            }
        }
    }
    result.expect("at least one face")
}

fn error(source: &str) -> String {
    let mut message = String::new();
    for (index, face) in FACES.iter().enumerate() {
        let ctx = context();
        let error = run(*face, &ctx, source)
            .err()
            .unwrap_or_else(|| panic!("{face:?}: {source} unexpectedly succeeded"));
        if index == 0 {
            message = error.to_string();
        }
    }
    message
}

/// The catch category of a failure — the named shape a program can
/// branch on.
fn category(source: &str) -> String {
    let mut seen: Option<String> = None;
    for face in FACES.iter() {
        let ctx = context();
        let caught = run(
            *face,
            &ctx,
            &format!("(try {source} (catch any e (get e :type)))"),
        )
        .unwrap_or_else(|error| panic!("{face:?}: {source} failed: {error}"));
        let Value::String(category) = caught else {
            panic!("{face:?}: expected the error type, got {caught:?}");
        };
        match &seen {
            None => seen = Some((category).to_string()),
            Some(first) => assert_eq!(first, &category, "{face:?}: {source}"),
        }
    }
    seen.expect("at least one face")
}

fn kw(name: &str) -> Value {
    Value::Keyword((name.to_string()).into())
}

#[test]
fn a_method_added_in_one_module_is_visible_to_every_user_of_that_generic_function() {
    // ADR-081 决定 3: the method set is global. The provider module's own
    // caller (its exported probe) hits the extension added outside the
    // module — the generic function object is shared, not copied.
    //
    // The probe calls through `funcall` on purpose: a head call to a
    // module-local value is a three-face divergence that predates this
    // ADR (the meta face treats the module env as a lexical frame, the
    // AST and instruction faces do not — see the plan's cross-face
    // divergence list). The extension point itself is what this
    // contract pins.
    let v = value_with_module(
        "(module amop/provider (export [render probe]))\n\
         (defgeneric render (x))\n\
         (defmethod render ((x Integer)) :int)\n\
         (def probe (fn () (call #'render \"s\")))",
        "(require [amop/provider :refer [render probe]])\n\
         (defmethod render ((x String)) :str)\n\
         [(call probe) (call #'render 1) (call #'render \"s\")]",
    );
    let Value::Vector(items) = &v else {
        panic!("expected the observation vector, got {v:?}");
    };
    assert_eq!(
        items.iter().next(),
        Some(&kw("str")),
        "the original module's caller hits the extension"
    );
    assert_eq!(
        items.iter().nth(1),
        Some(&kw("int")),
        "the original method still applies"
    );
    assert_eq!(items.iter().nth(2), Some(&kw("str")));
}

#[test]
fn adding_a_method_recomputes_the_dispatch_for_existing_callers() {
    // ADR-081 决定 2: the extension is an append, and the existing call
    // points recompute against the new method table (the dispatch cache
    // is invalidated on the append).
    let v = value(
        "(defclass Base () ())\n\
         (defclass Derived (Base) ())\n\
         (defgeneric g (x))\n\
         (defmethod g ((x Base)) :base)\n\
         (def before (g (make-instance 'Derived)))\n\
         (defmethod g ((x Derived)) :derived)\n\
         (def after (g (make-instance 'Derived)))\n\
         [before after]",
    );
    let Value::Vector(items) = &v else {
        panic!("expected the observation vector, got {v:?}");
    };
    assert_eq!(
        items.iter().next(),
        Some(&kw("base")),
        "before the extension the general method applies"
    );
    assert_eq!(
        items.iter().nth(1),
        Some(&kw("derived")),
        "the cached entry was invalidated, so the new method applies"
    );
}

#[test]
fn an_in_flight_call_keeps_the_method_table_it_entered_with() {
    // ADR-081 决定 4: a call uses the method table snapshot it entered
    // with; a method added while the call is running does not change
    // this combination.
    let v = value(
        "(defclass Base () ())\n\
         (defclass Other () ())\n\
         (defgeneric g (x))\n\
         (defmethod g ((x Base)) (defmethod g ((x Other)) :other) :base)\n\
         (g (make-instance 'Base))",
    );
    assert_eq!(v, kw("base"), "the in-flight combination is unchanged");
}

#[test]
fn two_methods_with_the_same_specializer_are_an_ambiguity_not_a_pick() {
    // ADR-081 决定 5: the ambiguity rule survives — registration order
    // never decides the result.
    let message = error(
        "(defclass A () ())\n\
         (defgeneric g (x))\n\
         (defmethod g ((x A)) :first)\n\
         (defmethod g ((x A)) :second)\n\
         (g (make-instance 'A))",
    );
    assert!(
        message.contains("ambiguous applicable methods"),
        "the ambiguity is named, not silently resolved: {message}"
    );
}

#[test]
fn the_target_resolution_distinguishes_missing_from_not_a_generic_function() {
    // ADR-081 决定 7: two typed shapes. The name is not bound at all →
    // `symbol-not-found`; the name IS bound to something else → a
    // `type-error` that points at `defgeneric`.
    let missing = error("(defmethod nowhere ((x Integer)) :x)");
    assert!(
        missing.contains("generic function not found: nowhere"),
        "the missing target is named: {missing}"
    );
    assert_eq!(
        category("(defmethod nowhere ((x Integer)) :x)"),
        "symbol-not-found"
    );

    let not_a_gf = error("(def value 42) (defmethod value ((x Integer)) :x)");
    assert!(
        not_a_gf.contains("value is not a generic function") && not_a_gf.contains("defgeneric"),
        "the wrong-kind target says what it found and what to do: {not_a_gf}"
    );
    assert_eq!(
        category("(def value 42) (defmethod value ((x Integer)) :x)"),
        "type-error"
    );
}

#[test]
fn the_builtin_surface_has_no_open_extension_point() {
    // ADR-081 决定 6: built-in and host generic functions have their
    // extension points closed by default. There is no built-in generic
    // function today, so the reservation shows as the refusal to extend
    // a built-in native — the shape a future built-in GF must keep.
    let message = error("(defmethod map ((x Integer)) :x)");
    assert!(
        message.contains("map is not a generic function"),
        "a built-in native is not an open extension point: {message}"
    );
    assert_eq!(category("(defmethod map ((x Integer)) :x)"), "type-error");
}
// ── ADR-089: the metaclass closure ─────────────────────────────────

#[test]
fn standard_class_is_its_own_class() {
    // 元对象闭环的底：StandardClass 自身为自身的类。
    let v = value("(eq? (class-of StandardClass) StandardClass)");
    assert_eq!(v, Value::Boolean(true), "the meta bottom closes on itself");
}

#[test]
fn an_ordinary_class_is_an_instance_of_the_standard_metaclass() {
    // 普通类的元类是 canonical StandardClass，且 (class-of …) 返回的
    // 就是程序里 StandardClass 名字绑定的那个对象（真实、稳定）。
    let v = value("(defclass Point () ()) (eq? (class-of Point) StandardClass)");
    assert_eq!(v, Value::Boolean(true));
}

#[test]
fn the_legacy_class_surface_is_unchanged_for_instances() {
    // 实例路径保持 legacy：(class-of instance) 仍是类名 symbol，
    // 构造/槽读取不受元对象层影响。
    let v = value(
        "(defclass Point () ((x :initarg :x)))\n\
         [(class-of (make-instance Point :x 5)) (class-of \"hi\")]",
    );
    let Value::Vector(items) = &v else {
        panic!("expected the observation vector, got {v:?}");
    };
    assert_eq!(
        items.iter().next(),
        Some(&Value::Symbol("Point".into())),
        "an instance still reports its class NAME"
    );
    assert_eq!(
        items.iter().nth(1),
        Some(&Value::Symbol("String".into())),
        "built-in values keep the legacy reflection"
    );
}

#[test]
fn generic_dispatch_on_a_class_object_goes_through_its_metaclass() {
    // 类对象作为泛型参数时分派到它的元类：用户元类方法比标准方法更特
    // 殊（CPL 序），这正是元类定制的真实类协议用途。
    let v = value(
        "(defclass MC (StandardClass) ())\n\
         (defclass Foo () () (:metaclass MC))\n\
         (defclass Plain () ())\n\
         (defgeneric meta-of (c))\n\
         (defmethod meta-of ((c StandardClass)) :standard)\n\
         (defmethod meta-of ((c MC)) :custom)\n\
         [(meta-of Foo) (meta-of Plain)]",
    );
    let Value::Vector(items) = &v else {
        panic!("expected the observation vector, got {v:?}");
    };
    assert_eq!(
        items.iter().next(),
        Some(&kw("custom")),
        "the class defined with (get MC :metaclass) dispatches to the MC method"
    );
    assert_eq!(
        items.iter().nth(1),
        Some(&kw("standard")),
        "a plain class still dispatches to the standard method"
    );
}

#[test]
fn a_metaclass_can_reject_a_superclass_at_definition_time() {
    // validate-superclass 拒绝：定义期 typed error，类从未存在。
    // AMOP 语义：两个参数都是类对象，分派走各自的元类——所以对普通
    // 超类的元类（StandardClass）特化，在体内按类名裁决。
    let message = error(
        "(defclass Primitive () ())\n\
         (defclass Guarded (StandardClass) ())\n\
         (defmethod validate-superclass ((c Guarded) (s StandardClass))\n\
           (not (eq? (class-name s) 'Primitive)))\n\
         (defclass Bad (Primitive) () (:metaclass Guarded))",
    );
    assert!(
        message.contains("validate-superclass rejected"),
        "the rejection names the hook, not a generic failure: {message}"
    );
}

#[test]
fn a_rejected_transaction_keeps_the_old_revision_in_effect() {
    // AMOP 分派：超类参数按其元类（StandardClass）特化，体内按类名拒绝。
    // 失效/回滚：update-class 被元类拒绝后旧 revision 原样生效，
    // 实例不受影响；随后一次被接受的 update 正常提交。
    let v = value(
        "(defclass Shape () ())\n\
         (defclass Primitive () ())\n\
         (defclass Guarded (StandardClass) ())\n\
         (defclass Widget (Shape) () (:metaclass Guarded))\n\
         (defmethod validate-superclass ((c Guarded) (s StandardClass))
           (not (eq? (class-name s) 'Primitive)))
         (def instance (make-instance Widget))\n\
         (def rejected\n           (try (update-class Widget (Shape Primitive) () {})\n\
             (catch any e :rejected)))\n\
         [(is-a instance Shape) rejected]",
    );
    let Value::Vector(items) = &v else {
        panic!("expected the observation vector, got {v:?}");
    };
    assert_eq!(
        items.iter().next(),
        Some(&Value::Boolean(true)),
        "the old revision still governs existing instances"
    );
    assert_eq!(items.iter().nth(1), Some(&kw("rejected")));
}

#[test]
fn a_rejected_transaction_does_not_consume_a_revision_number() {
    // AMOP 分派：超类参数按其元类特化，体内按类名拒绝。
    // ADR-068 决定 1 事务性：被拒事务不耗版本号——旧实例保持旧值，
    // 之后被接受的 update 提交为紧接着的下一个 revision。
    let v = value(
        "(defclass Forbidden () ())\n\
         (defclass Guarded (StandardClass) ())\n\
         (defmethod validate-superclass ((c Guarded) (s StandardClass))
           (not (eq? (class-name s) 'Forbidden)))
         (defclass C () ((x :init 1)) (:metaclass Guarded))\n\
         (def old (make-instance C))
         (def rejected\n           (try (update-class C (Forbidden) ((x :init 2)) {})\n\
             (catch any e :rejected)))\n\
         (update-class C () ((x :init 2)) {})\n\
         [(slot-value old :x) (slot-value (make-instance C) :x) rejected]",
    );
    let Value::Vector(items) = &v else {
        panic!("expected the observation vector, got {v:?}");
    };
    assert_eq!(
        items.iter().next(),
        Some(&Value::Integer(1)),
        "the rejected transaction changed nothing for existing instances"
    );
    assert_eq!(
        items.iter().nth(1),
        Some(&Value::Integer(2)),
        "the next accepted transaction commits normally"
    );
    assert_eq!(items.iter().nth(2), Some(&kw("rejected")));
}

#[test]
fn a_redefinition_cannot_swap_the_metaclass() {
    // 元类是类身份的一部分：重定义不能换元类，旧 revision 原样生效。
    let message = error(
        "(defclass MC (StandardClass) ())\n\
         (defclass Other (StandardClass) ())\n\
         (defclass W () () (:metaclass MC))\n\
         (defclass W () () (:metaclass Other))",
    );
    assert!(
        message.contains("cannot change the metaclass"),
        "the swap is named as such: {message}"
    );
}

#[test]
fn an_explicit_standard_metaclass_is_accepted() {
    // 显式 (:metaclass StandardClass) 与默认等价——首次定义与重定义都接受。
    let v = value(
        "(defclass P () ())\n\
         (defclass P () () (:metaclass StandardClass))\n\
         (eq? (class-of P) StandardClass)",
    );
    assert_eq!(v, Value::Boolean(true));
}

#[test]
fn a_metaclass_option_must_name_a_class_object() {
    let message = error("(defclass X () () (:metaclass not-a-class))");
    assert!(
        message.contains("metaclass not found"),
        "an unbound metaclass name is named: {message}"
    );
    let message = error("(defclass X () () (:metaclass 42))");
    assert!(
        message.contains("names a class"),
        "a non-symbol metaclass is rejected at parse: {message}"
    );
}

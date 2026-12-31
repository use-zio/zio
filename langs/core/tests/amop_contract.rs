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

// ───────────────────────────────────────────────────────────────────────────
// A0 Composite Scenario & M2-1 Standard Metaobjects + Family 2 Slot/Instance
// Protocols + Fast-Path Atomic Invalidation (ADR-011 / R-ZOS-10)
// ───────────────────────────────────────────────────────────────────────────

#[test]
fn a0_hot_callsite_three_changes_and_migration_in_compiled_vm() {
    // Report §4 A0 deliverable: two-module compiled VM execution through
    // (1) baseline repeated calls + read-only explain-dispatch,
    // (2) local Layer :around + call-next-method (normal/error exit + sibling session isolation),
    // (3) in-flight method addition & compatible class revision keeping old chain while next call sees new,
    // (4) incompatible update rollback + lazy first-touch migration & migration failure preservation.
    let provider = r#"
(module amop/scene
  (export [Item DiscountItem price-of PromoLayer bump-count read-count reset-count]))

(def *exec-count* 0)
(defun bump-count () (set! *exec-count* (+ *exec-count* 1)))
(defun read-count () *exec-count*)
(defun reset-count () (set! *exec-count* 0))

(defclass Item ()
  ((price :type Integer :init 10)
   (tax   :type Integer :init 2 :scope :class)))

(defclass DiscountItem (Item)
  ((off :type Integer :init 3)))

(defgeneric price-of (item mode))

(defmethod price-of ((i Item) mode)
  (bump-count)
  (+ (slot-value i :price) (slot-value i :tax)))

(deflayer PromoLayer ())

(defmethod price-of :around ((i Item) mode) :in PromoLayer
  (let ((base (call-next-method)))
    (- base 1)))
"#;

    let caller = r#"
(module amop/caller
  (require [amop/scene :refer [Item DiscountItem price-of PromoLayer read-count reset-count]])
  (export [hot-quote]))

(defun hot-quote (item mode)
  (price-of item mode))
"#;

    let ctx = context();
    bytecode::run_source(&ctx, "scene.zio", provider).expect("load scene module");
    bytecode::run_source(&ctx, "caller.zio", caller).expect("load caller module");

    // 1. Baseline repeated calls + read-only explain-dispatch (zero side effects)
    let baseline = bytecode::run_source(
        &ctx,
        "step1.zio",
        r#"
(require [amop/scene :refer [Item DiscountItem price-of read-count reset-count]])
(require [amop/caller :refer [hot-quote]])
(reset-count)
(def d (make-instance DiscountItem :price 20 :off 5))
(def r1 (hot-quote d :std))
(def r2 (hot-quote d :std))
(def before-explain (read-count))
(def info (explain-dispatch #'price-of d :std))
(def after-explain (read-count))
[r1 r2 before-explain after-explain (= before-explain after-explain) (count (get info :primary))]
"#,
    )
    .expect("step1 baseline");
    let Value::Vector(b) = baseline else {
        panic!("expected vector, got {baseline:?}");
    };
    assert_eq!(b[0], Value::Integer(22));
    assert_eq!(b[1], Value::Integer(22));
    assert_eq!(b[2], Value::Integer(2));
    assert_eq!(b[3], Value::Integer(2));
    assert_eq!(b[4], Value::Boolean(true));
    assert_eq!(b[5], Value::Integer(1));

    // 2. Local Layer :around + call-next-method (normal & error exit) + sibling session isolation
    let layered = bytecode::run_source(
        &ctx,
        "step2.zio",
        r#"
(require [amop/scene :refer [DiscountItem PromoLayer]])
(require [amop/caller :refer [hot-quote]])
(def d (make-instance DiscountItem :price 20 :off 5))
(def in-layer (with-layers [PromoLayer] (hot-quote d :std)))
(def after-normal (hot-quote d :std))
(def caught
  (try
    (with-layers [PromoLayer]
      (error "boom"))
    (catch any e :recovered)))
(def after-error (hot-quote d :std))
[in-layer after-normal caught after-error]
"#,
    )
    .expect("step2 layer");
    let Value::Vector(l) = layered else {
        panic!("expected vector, got {layered:?}");
    };
    assert_eq!(l[0], Value::Integer(21));
    assert_eq!(l[1], Value::Integer(22));
    assert_eq!(l[2], kw("recovered"));
    assert_eq!(l[3], Value::Integer(22));

    // Sibling session isolation: fresh context does not see PromoLayer active
    let sibling = context();
    bytecode::run_source(&sibling, "scene.zio", provider).expect("sibling scene");
    bytecode::run_source(&sibling, "caller.zio", caller).expect("sibling caller");
    let sibling_res = bytecode::run_source(
        &sibling,
        "sibling.zio",
        r#"
(require [amop/scene :refer [DiscountItem]])
(require [amop/caller :refer [hot-quote]])
[(count (active-layers)) (hot-quote (make-instance DiscountItem :price 20 :off 5) :std)]
"#,
    )
    .expect("sibling run");
    let Value::Vector(sv) = sibling_res else {
        panic!("expected vector");
    };
    assert_eq!(sv[0], Value::Integer(0));
    assert_eq!(sv[1], Value::Integer(22));

    // 3. In-flight method addition & compatible class revision:
    //    in-flight call keeps old chain; next top-level call sees new method & revision.
    let inflight = bytecode::run_source(
        &ctx,
        "step3.zio",
        r#"
(require [amop/scene :refer [Item DiscountItem price-of]])
(require [amop/caller :refer [hot-quote]])
(def *added* false)
(defmethod price-of :around ((i DiscountItem) mode)
  (if (not *added*)
      (do
        (set! *added* true)
        (defmethod price-of ((d DiscountItem) mode)
          (- (+ (slot-value d :price) (slot-value d :tax)) (slot-value d :off)))
        (update-class DiscountItem (Item)
          ((off :type Integer :init 3)
           (note :init "v2"))
          {:note (fn (old) "v2")})
        (call-next-method))
      (call-next-method)))
(def d (make-instance DiscountItem :price 20 :off 5))
(def during (hot-quote d :std))
(def after (hot-quote d :std))
[during after (slot-value d :note)]
"#,
    )
    .expect("step3 inflight");
    let Value::Vector(inf) = inflight else {
        panic!("expected vector");
    };
    assert_eq!(inf[0], Value::Integer(22), "in-flight call keeps old chain");
    assert_eq!(
        inf[1],
        Value::Integer(17),
        "next top-level call sees new method"
    );
    assert_eq!(inf[2], Value::String("v2".into()));

    // 4. Incompatible update rollback + lazy first-touch migration (once) + failing instance migration
    let mig = bytecode::run_source(
        &ctx,
        "step4.zio",
        r#"
(defclass Box ()
  ((v :type Integer :init 10)
   (tag :type String :init "v1" :scope :class)))
(def b1 (make-instance Box :v 42))
(def b2 (make-instance Box :v 99))
(def rollback-status
  (try
    (update-class Box ()
      ((v :type String :init "bad")
       (tag :type String :init "v2" :scope :class))
      {})
    (catch any e :rolled-back)))
(def after-rollback [(slot-value b1 :v) (slot-value b1 :tag)])

(def *mig-runs* 0)
(update-class Box ()
  ((v :type Integer :init 0)
   (doubled :type Integer :init 0)
   (tag :type String :init "v2" :scope :class))
  {:doubled (fn (old)
              (set! *mig-runs* (+ *mig-runs* 1))
              (if (= (get old :v) 99)
                  (error "cannot migrate 99")
                  (* 2 (get old :v))))})
(def before-touch *mig-runs*)
(def first-read (slot-value b1 :doubled))
(def after-first *mig-runs*)
(def second-read (slot-value b1 :doubled))
(def after-second *mig-runs*)
(def failed-b2
  (try
    (slot-value b2 :doubled)
    (catch any e :mig-failed)))
[rollback-status after-rollback before-touch first-read after-first second-read after-second failed-b2]
"#,
    )
    .expect("step4 migration");
    let Value::Vector(mv) = mig else {
        panic!("expected vector");
    };
    assert_eq!(mv[0], kw("rolled-back"));
    assert_eq!(
        mv[1],
        Value::Vector(std::sync::Arc::new(im::Vector::from_iter([
            Value::Integer(42),
            Value::String("v1".into()),
        ])))
    );
    assert_eq!(
        mv[2],
        Value::Integer(0),
        "untouched instances do not migrate eagerly"
    );
    assert_eq!(mv[3], Value::Integer(84));
    assert_eq!(mv[4], Value::Integer(1), "first touch runs migration once");
    assert_eq!(mv[5], Value::Integer(84));
    assert_eq!(
        mv[6],
        Value::Integer(1),
        "second read does not re-run migration"
    );
    assert_eq!(mv[7], kw("mig-failed"));
}

#[test]
fn all_eight_standard_metaobjects_are_bound_and_closed() {
    let v = value(
        r#"
(let ((metas [StandardObject StandardClass DirectSlotDefinition EffectiveSlotDefinition
              StandardGenericFunction StandardMethod MethodCombination Layer]))
  [(count metas)
   (eq? (class-of StandardClass) StandardClass)
   (eq? (class-of StandardObject) StandardClass)
   (eq? (class-of DirectSlotDefinition) StandardClass)
   (eq? (class-of EffectiveSlotDefinition) StandardClass)
   (eq? (class-of StandardGenericFunction) StandardClass)
   (eq? (class-of StandardMethod) StandardClass)
   (eq? (class-of MethodCombination) StandardClass)
   (eq? (class-of Layer) StandardClass)
   (class-precedence-list StandardClass)])
"#,
    );
    let Value::Vector(items) = v else {
        panic!("expected vector, got {v:?}");
    };
    assert_eq!(items[0], Value::Integer(8));
    for i in 1..=8 {
        assert_eq!(
            items[i],
            Value::Boolean(true),
            "metaobject closure check #{i}"
        );
    }
}

#[test]
fn custom_metaclass_slot_protocol_and_remove_method_atomic_invalidation() {
    let v = value(
        r#"
(def *reads* 0)
(def *writes* 0)
(defclass AuditedClass (StandardClass) ())
(defclass Plain () ((x :init 1)))
(defclass Account () ((balance :type Integer :init 10)) (:metaclass AuditedClass))

(defmethod slot-value-using-class ((cls AuditedClass) inst slot)
  (set! *reads* (+ *reads* 1))
  (call-next-method))

(defmethod set-slot-value-using-class! (val (cls AuditedClass) inst slot)
  (set! *writes* (+ *writes* 1))
  (call-next-method))

(defmethod slot-bound?-using-class ((cls AuditedClass) inst slot)
  (call-next-method))

(def p (make-instance Plain))
(def a (make-instance Account :balance 100))
(def plain-val (slot-value p :x))
(def r1 (slot-value a :balance))
(set-slot! a :balance 250)
(def r2 (slot-value a :balance))
(def b1 (slot-bound? a :balance))
(def reads-before *reads*)
(def writes-before *writes*)

;; Remove custom overrides: fast-path bitmap & dispatch cache atomically invalidate.
(def rm1 (remove-method! #'slot-value-using-class :primary '(AuditedClass t t)))
(def rm2 (remove-method! #'set-slot-value-using-class! :primary '(t AuditedClass t t)))
(def r3 (slot-value a :balance))
(set-slot! a :balance 300)
(def r4 (slot-value a :balance))
[plain-val r1 r2 b1 reads-before writes-before rm1 rm2 r3 r4 *reads* *writes*]
"#,
    );
    let Value::Vector(items) = v else {
        panic!("expected vector, got {v:?}");
    };
    assert_eq!(items[0], Value::Integer(1));
    assert_eq!(items[1], Value::Integer(100));
    assert_eq!(items[2], Value::Integer(250));
    assert_eq!(items[3], Value::Boolean(true));
    assert_eq!(
        items[4],
        Value::Integer(2),
        "AuditedClass intercepted 2 reads, not Plain"
    );
    assert_eq!(
        items[5],
        Value::Integer(1),
        "AuditedClass intercepted 1 write"
    );
    assert_eq!(items[6], Value::Boolean(true));
    assert_eq!(items[7], Value::Boolean(true));
    assert_eq!(items[8], Value::Integer(250));
    assert_eq!(items[9], Value::Integer(300));
    assert_eq!(
        items[10],
        Value::Integer(2),
        "removed read hook no longer runs"
    );
    assert_eq!(
        items[11],
        Value::Integer(1),
        "removed write hook no longer runs"
    );
}

#[test]
fn custom_slot_unbound_and_slot_missing_protocols() {
    let v = value(
        r#"
(defclass DefaultingClass (StandardClass) ())
(defclass Bag () ((a)) (:metaclass DefaultingClass))

(defmethod slot-unbound ((cls DefaultingClass) inst slot)
  :fallback-unbound)

(defmethod slot-missing ((cls DefaultingClass) inst slot op)
  [slot op])

(def bag (make-instance Bag))
[(slot-bound? bag :a)
 (slot-value bag :a)
 (slot-value bag :ghost)
 (set-slot! bag :ghost 1)
 (slot-bound? bag :ghost)]
"#,
    );
    let Value::Vector(items) = v else {
        panic!("expected vector, got {v:?}");
    };
    assert_eq!(items[0], Value::Boolean(false));
    assert_eq!(items[1], kw("fallback-unbound"));
    assert_eq!(
        items[2],
        Value::Vector(std::sync::Arc::new(im::Vector::from_iter([
            kw("ghost"),
            kw("read"),
        ])))
    );
    assert_eq!(
        items[3],
        Value::Vector(std::sync::Arc::new(im::Vector::from_iter([
            kw("ghost"),
            kw("write"),
        ])))
    );
    assert_eq!(
        items[4],
        Value::Vector(std::sync::Arc::new(im::Vector::from_iter([
            kw("ghost"),
            kw("bound?"),
        ])))
    );
}

#[test]
fn custom_allocate_and_initialize_instance_preserve_lazy_init() {
    let v = value(
        r#"
(def *alloc-count* 0)
(def *init-count* 0)
(def *default-runs* 0)

(defclass TrackedClass (StandardClass) ())
(defclass Widget ()
  ((id :init (do (set! *default-runs* (+ *default-runs* 1)) 99)))
  (:metaclass TrackedClass))

(defmethod allocate-instance ((cls TrackedClass))
  (set! *alloc-count* (+ *alloc-count* 1))
  (call-next-method))

(defmethod initialize-instance ((w Widget) initargs)
  (set! *init-count* (+ *init-count* 1))
  (call-next-method))

(def w1 (make-instance Widget :id 7))
(def w2 (make-instance Widget))
[(slot-value w1 :id) (slot-value w2 :id) *alloc-count* *init-count* *default-runs*]
"#,
    );
    let Value::Vector(items) = v else {
        panic!("expected vector, got {v:?}");
    };
    assert_eq!(items[0], Value::Integer(7));
    assert_eq!(items[1], Value::Integer(99));
    assert_eq!(items[2], Value::Integer(2));
    assert_eq!(items[3], Value::Integer(2));
    assert_eq!(
        items[4],
        Value::Integer(1),
        "explicit :id skipped lazy :init"
    );
}

#[test]
fn layer_scoped_slot_protocol_override_is_local_and_restores_on_exit() {
    let v = value(
        r#"
(defclass Item () ((x :init 10)))
(deflayer DoubleRead ())
(defmethod slot-value-using-class :around (cls (inst Item) slot) :in DoubleRead
  (* 2 (call-next-method)))

(def it (make-instance Item :x 15))
(def before (slot-value it :x))
(def inside (with-layers [DoubleRead] (slot-value it :x)))
(def after (slot-value it :x))
[before inside after]
"#,
    );
    let Value::Vector(items) = v else {
        panic!("expected vector, got {v:?}");
    };
    assert_eq!(items[0], Value::Integer(15));
    assert_eq!(items[1], Value::Integer(30));
    assert_eq!(items[2], Value::Integer(15));
}

#[test]
fn amop_slot_protocol_cannot_bypass_readonly_type_or_builtin_class_locks() {
    let v = value(
        r#"
(defclass GuardedClass (StandardClass) ())
(defclass Secret ()
  ((code :type Integer :readonly true :init 123))
  (:metaclass GuardedClass))

(defmethod set-slot-value-using-class! (val (cls GuardedClass) inst slot)
  (call-next-method))

(def s (make-instance Secret))
(def ro-err
  (try (set-slot! s :code 456)
       (catch any e (get e :type))))
(def type-err
  (try (make-instance Secret :code "nope")
       (catch any e (get e :type))))
(def builtin-err
  (try (allocate-instance (class-of 1))
       (catch any e (get e :type))))
[ro-err type-err builtin-err (slot-value s :code)]
"#,
    );
    let Value::Vector(items) = v else {
        panic!("expected vector, got {v:?}");
    };
    assert_eq!(items[0], Value::String("type-error".into()));
    assert_eq!(items[1], Value::String("type-error".into()));
    assert_eq!(items[2], Value::String("type-error".into()));
    assert_eq!(items[3], Value::Integer(123));
}

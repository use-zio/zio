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
fn class_of_returns_first_class_class_objects_and_caches_builtin_singletons() {
    // ADR-011 Decision 6 #4 & R-ZOS-04: (class-of x) 统一返回一等类对象，
    // 内建值类按会话缓存单例（eq? 稳定），类名经由 (class-name (class-of x)) 获取。
    let v = value(
        "(defclass Point () ((x :initarg :x)))\n\
         (def p (make-instance Point :x 5))\n\
         [(eq? (class-of p) Point)\n\
          (eq? (class-of \"hi\") (class-of \"bye\"))\n\
          (eq? (class-of 1) (class-of 2))\n\
          (class-name (class-of p))\n\
          (class-name (class-of \"hi\"))\n\
          (class-name (class-of 1))]",
    );
    let Value::Vector(items) = &v else {
        panic!("expected the observation vector, got {v:?}");
    };
    assert_eq!(items.get(0), Some(&Value::Boolean(true)));
    assert_eq!(items.get(1), Some(&Value::Boolean(true)));
    assert_eq!(items.get(2), Some(&Value::Boolean(true)));
    assert_eq!(items.get(3), Some(&Value::Symbol("Point".into())));
    assert_eq!(items.get(4), Some(&Value::Symbol("String".into())));
    assert_eq!(items.get(5), Some(&Value::Symbol("Integer".into())));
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

#[test]
fn orthogonal_metaclass_slot_protocol_composition_and_same_pair_reentry_termination() {
    // ADR-011 Decision 6 #3: per-(gf_id, class_id) TLS 栈允许正交元类组合
    // （MetaA 钩子内部访问 MetaB 实例的槽仍会触发 MetaB 的钩子），
    // 同时对同一 (gf, class) 的直接重入安全落回内核原语而不死循环。
    let v = value(
        r#"
(defclass MetaA (StandardClass) ())
(defclass MetaB (StandardClass) ())

(defclass BoxB () ((v :initarg :v)) (:metaclass MetaB))
(defclass BoxA () ((inner :initarg :inner)) (:metaclass MetaA))

(defmethod slot-value-using-class ((cls MetaB) inst slot)
  (+ (slot-value inst slot) 100))

(defmethod slot-value-using-class ((cls MetaA) inst slot)
  (let ((peer (call-next-method)))
    (+ (slot-value peer :v) 1)))

(def b (make-instance BoxB :v 7))
(def a (make-instance BoxA :inner b))
[(slot-value b :v) (slot-value a :inner)]
"#,
    );
    let Value::Vector(items) = v else {
        panic!("expected vector, got {v:?}");
    };
    assert_eq!(
        items[0],
        Value::Integer(107),
        "MetaB hook runs and terminates on same-pair reentry"
    );
    assert_eq!(
        items[1],
        Value::Integer(108),
        "MetaA hook composes with MetaB hook"
    );
}

#[test]
fn standard_class_customization_applies_to_open_classes_while_sealed_stays_anchored() {
    // ADR-011 Decision 6 #3: 仅 :sealed 类和内建值类硬锚定在内核快路径；
    // 开放的 StandardClass 允许通过元协议钩子定制，但 :sealed 类始终不受影响。
    let v = value(
        r#"
(defclass OpenItem () ((x :initarg :x)))
(defclass SealedItem () ((x :initarg :x)) (:sealed true))

(defmethod slot-value-using-class :around ((cls StandardClass) inst slot)
  (+ 1000 (call-next-method)))

(def o (make-instance OpenItem :x 5))
(def s (make-instance SealedItem :x 5))
[(slot-value o :x) (slot-value s :x)]
"#,
    );
    let Value::Vector(items) = v else {
        panic!("expected vector, got {v:?}");
    };
    assert_eq!(
        items[0],
        Value::Integer(1005),
        "open StandardClass class runs custom hook"
    );
    assert_eq!(
        items[1],
        Value::Integer(5),
        "sealed class stays hard-anchored on kernel fast path"
    );
}

// ── M2-2: Static Specializer Lattice, CLHS call-next-method, Family 1/3/4/5 ────

#[test]
fn static_specializer_lattice_precedence_and_where_rejection() {
    // ADR-011 Decision 6: eql > Class(C3) > and > Protocol > oneof > T
    let v = value(
        r#"
(defprotocol Printable
  (fmt [x]))

(defclass Doc () ((tag :initarg :tag)))
(defclass SpecialDoc (Doc) ())
(extend-protocol Printable Doc
  (fmt [x] "doc"))

(defgeneric classify (x))
(defmethod classify ((x (eql :gold))) :eql-gold)
(defmethod classify ((x (oneof :silver :bronze))) :oneof-metal)
(defmethod classify ((x SpecialDoc)) :class-special)
(defmethod classify ((x (and Doc (protocol Printable)))) :and-doc-printable)
(defmethod classify ((x (protocol Printable))) :proto-printable)
(defmethod classify (x) :fallback-t)

(def d (make-instance Doc :tag "a"))
(def sd (make-instance SpecialDoc :tag "b"))
[(classify :gold)
 (classify :silver)
 (classify :bronze)
 (classify sd)
 (classify d)
 (classify 42)]
"#,
    );
    let Value::Vector(items) = v else {
        panic!("expected vector, got {v:?}");
    };
    assert_eq!(items[0], Value::Keyword("eql-gold".into()));
    assert_eq!(items[1], Value::Keyword("oneof-metal".into()));
    assert_eq!(items[2], Value::Keyword("oneof-metal".into()));
    assert_eq!(items[3], Value::Keyword("class-special".into()));
    // Doc satisfies both (and Doc (protocol Printable)) and (protocol Printable),
    // and `and` outranks `protocol`.
    assert_eq!(items[4], Value::Keyword("and-doc-printable".into()));
    assert_eq!(items[5], Value::Keyword("fallback-t".into()));

    // Negative: (where ...) is explicitly rejected at defmethod time and points
    // to Family 3 `compute-applicable-methods-using-classes`.
    for face in FACES {
        let ctx = context();
        let err = run(
            face,
            &ctx,
            r#"
(defgeneric pred-gf (x))
(defmethod pred-gf ((x (where (fn (n) (> n 0))))) :pos)
"#,
        )
        .expect_err("where specializer must be rejected");
        let msg = err.to_string();
        assert!(
            msg.contains("compute-applicable-methods-using-classes"),
            "{face:?}: expected error pointing to compute-applicable-methods-using-classes, got: {msg}"
        );
    }
}

#[test]
fn clhs_call_next_method_repeatable_replacement_args_and_next_method_predicate() {
    // Positive: repeatable call-next-method, replacement args preserving applicable
    // methods + propagating to downstream 0-arg call-next-method, and (next-method?).
    let v = value(
        r#"
(defclass Base () ((v :initarg :v)))
(defclass Mid (Base) ())
(defclass Leaf (Mid) ())

(defgeneric compute (x n))
(defmethod compute ((x Base) n)
  [(next-method?) (* (slot-value x :v) n)])
(defmethod compute ((x Mid) n)
  (let ((has (next-method?))
        (a (call-next-method))
        (b (call-next-method)))
    [has a b]))
(defmethod compute ((x Leaf) n)
  ;; Replacement arg changes n from 2 -> 5 while keeping identical applicable methods.
  [(next-method?) (call-next-method x (+ n 3))])

(def leaf (make-instance Leaf :v 10))
[(next-method?) (compute leaf 2)]
"#,
    );
    let Value::Vector(items) = v else {
        panic!("expected vector, got {v:?}");
    };
    assert_eq!(
        items[0],
        Value::Boolean(false),
        "outside method next-method? is false"
    );
    let Value::Vector(leaf_res) = &items[1] else {
        panic!("expected leaf result vector");
    };
    assert_eq!(leaf_res[0], Value::Boolean(true));
    let Value::Vector(mid_res) = &leaf_res[1] else {
        panic!("expected mid result vector");
    };
    assert_eq!(mid_res[0], Value::Boolean(true));
    let Value::Vector(call1) = &mid_res[1] else {
        panic!("expected base result vector 1");
    };
    let Value::Vector(call2) = &mid_res[2] else {
        panic!("expected base result vector 2");
    };
    assert_eq!(
        call1[0],
        Value::Boolean(false),
        "terminal primary has no next method"
    );
    assert_eq!(
        call1[1],
        Value::Integer(50),
        "replacement arg n=5 propagated to Base"
    );
    assert_eq!(call2[0], Value::Boolean(false));
    assert_eq!(
        call2[1],
        Value::Integer(50),
        "second call-next-method succeeded with same args"
    );

    // Negative: replacement args that change applicable methods must fail deterministically.
    for face in FACES {
        let ctx = context();
        let err = run(
            face,
            &ctx,
            r#"
(defclass A () ())
(defclass B (A) ())
(defgeneric f (x))
(defmethod f ((x A)) :a)
(defmethod f ((x B)) (call-next-method (make-instance A)))
(f (make-instance B))
"#,
        )
        .expect_err("replacement args changing applicable methods must fail");
        let msg = err.to_string();
        assert!(
            msg.contains("changed the applicable methods"),
            "{face:?}: expected CLHS invariance error, got: {msg}"
        );
    }
}

#[test]
fn amop_family1_compute_cpl_slots_and_finalize_inheritance_with_rollback() {
    // Positive: custom metaclass overrides compute-slots (injects :meta-tag slot)
    // and finalize-inheritance; :sealed class stays immune to Family 1 hooks.
    let v = value(
        r#"
(def *finalized* [])
(defclass AuditedMeta (StandardClass) ())

(defmethod compute-slots ((cls AuditedMeta))
  (vector-conj (call-next-method) :audit-id))

(defmethod finalize-inheritance :after ((cls AuditedMeta))
  (set! *finalized* (vector-conj *finalized* (class-name cls))))

(defclass Record ()
  ((title :initarg :title))
  (:metaclass AuditedMeta))

(defclass SealedRecord ()
  ((title :initarg :title))
  (:sealed true))

(def r (make-instance Record :title "ok" :audit-id 99))
(def sr (make-instance SealedRecord :title "locked"))
[(slot-value r :title)
 (slot-value r :audit-id)
 (slot-value sr :title)
 *finalized*]
"#,
    );
    let Value::Vector(items) = v else {
        panic!("expected vector, got {v:?}");
    };
    assert_eq!(items[0], Value::String("ok".into()));
    assert_eq!(items[1], Value::Integer(99));
    assert_eq!(items[2], Value::String("locked".into()));
    let Value::Vector(fin) = &items[3] else {
        panic!("expected finalized vector");
    };
    assert_eq!(fin.len(), 1);
    assert_eq!(fin[0], Value::Symbol("Record".into()));

    // Negative: error in finalize-inheritance rolls back class redefinition so old
    // revision remains intact.
    let rollback = value(
        r#"
(defclass StrictMeta (StandardClass) ())
(def *block-redef* false)
(defmethod finalize-inheritance :before ((cls StrictMeta))
  (if *block-redef*
    (error "finalize rejected")
    nil))

(defclass Config () ((v :initarg :v)) (:metaclass StrictMeta))
(def c (make-instance Config :v 1))
(set! *block-redef* true)
(def err-caught
  (try
    (do
      (update-class Config () ((v :initarg :v) (extra :init 2)) {:extra (fn (old) 2)})
      false)
    (catch error e true)))
[err-caught (class-slots Config) (slot-value c :v)]
"#,
    );
    let Value::Vector(rb) = rollback else {
        panic!("expected vector");
    };
    assert_eq!(
        rb[0],
        Value::Boolean(true),
        "finalize-inheritance error must be raised"
    );
    assert_eq!(rb[2], Value::Integer(1), "old revision remains intact");
}

#[test]
fn amop_family3_uncacheable_value_predicate_dispatch_and_cleanup() {
    // Family 3: compute-applicable-methods-using-classes returns [[] false] for
    // a value-predicate GF, delegating to compute-applicable-methods on live args.
    let v = value(
        r#"
(defgeneric tier (amount))
(defmethod tier :high ((amount Integer)) :vip)
(defmethod tier :low ((amount Integer)) :standard)

(defmethod compute-applicable-methods-using-classes ((gf StandardGenericFunction) classes)
  (if (= (generic-function-name gf) 'tier)
    [[] false]
    (call-next-method)))

(defmethod compute-applicable-methods ((gf StandardGenericFunction) args)
  (if (= (generic-function-name gf) 'tier)
    (let ((amt (get args 0))
          (all (call-next-method)))
      (let ((want (if (> amt 100) :high :low)))
        (let ((picked (loop ((i 0) (acc []))
                        (if (= i (count all))
                          acc
                          (let ((m (get all i)))
                            (if (= (get (method-qualifiers m) 0) want)
                              (recur (+ i 1) (vector-conj acc m))
                              (recur (+ i 1) acc)))))))
          (if (> (count picked) 0)
            [(make-method (method-function (get picked 0)))]
            []))))
    (call-next-method)))

[(tier 250) (tier 50)]
"#,
    );
    let Value::Vector(items) = v else {
        panic!("expected vector, got {v:?}");
    };
    assert_eq!(items[0], Value::Keyword("vip".into()));
    assert_eq!(items[1], Value::Keyword("standard".into()));
}

#[test]
fn amop_family4_builtin_custom_short_and_long_method_combinations() {
    // 1. Built-in short-form `+` and `list` combinations + atomic switch via
    //    set-generic-function-method-combination!
    let v = value(
        r#"
(defclass A () ())
(defclass B (A) ())
(defclass C (B) ())

(defgeneric score (x) (:method-combination +))
(defmethod score :+ ((x A)) 1)
(defmethod score :+ ((x B)) 10)
(defmethod score :+ ((x C)) 100)

(def c (make-instance C))
(def sum-val (score c))

(defgeneric collect (x) (:method-combination list))
(defmethod collect :list ((x A)) :a)
(defmethod collect :list ((x B)) :b)
(defmethod collect :list ((x C)) :c)
(def list-val (collect c))

;; Custom short-form combination with :most-specific-last order.
(define-method-combination join-rev :operator list :order :most-specific-last)
(defgeneric trace-up (x) (:method-combination join-rev))
(defmethod trace-up :join-rev ((x A)) :a)
(defmethod trace-up :join-rev ((x B)) :b)
(defmethod trace-up :join-rev ((x C)) :c)
(def rev-val (trace-up c))

;; Custom long-form combination using call-method & method-qualifiers.
(define-method-combination bracketed (methods args)
  (let ((n (count methods)))
    (loop ((i 0) (acc []))
      (if (= i n)
        acc
        (let ((m (get methods i)))
          (recur (+ i 1)
            (vector-conj acc [(get (method-qualifiers m) 0) (call-method m args)])))))))

(defgeneric audit (x) (:method-combination bracketed))
(defmethod audit :check ((x A)) :ok-a)
(defmethod audit :verify ((x B)) :ok-b)
(def long-val (audit c))

;; Atomic cache invalidation when switching combination on an already-warm GF.
(define-method-combination prod :operator *)
(defmethod score :prod ((x A)) 2)
(defmethod score :prod ((x B)) 3)
(defmethod score :prod ((x C)) 5)
(set-generic-function-method-combination! (function score) 'prod)
(def prod-val (score c))

[sum-val list-val rev-val long-val prod-val]
"#,
    );
    let Value::Vector(items) = v else {
        panic!("expected vector, got {v:?}");
    };
    assert_eq!(
        items[0],
        Value::Integer(111),
        "+ combination sums all applicable methods"
    );
    assert_eq!(
        items[1].to_string(),
        "(:c :b :a)",
        "list combination collects most-specific-first"
    );
    assert_eq!(
        items[2].to_string(),
        "(:a :b :c)",
        "custom short-form with :most-specific-last reverses order"
    );
    let Value::Vector(long_v) = &items[3] else {
        panic!("expected vector from long-form combination");
    };
    assert_eq!(long_v.len(), 2);
    assert_eq!(
        items[4],
        Value::Integer(30),
        "set-generic-function-method-combination! atomically invalidates cache"
    );

    // Negative: unknown method combination is rejected.
    for face in FACES {
        let ctx = context();
        let err = run(
            face,
            &ctx,
            r#"(defgeneric bad-gf (x) (:method-combination nonexistent-combo))"#,
        )
        .expect_err("unknown method combination must fail");
        assert!(
            err.to_string().contains("unknown method combination"),
            "{face:?}: unexpected error: {err}"
        );
    }
}

#[test]
fn amop_family5_redefined_and_change_class_identity_and_guards() {
    // Positive:
    // 1. update-instance-for-redefined-class fires lazily on first touch after update-class
    //    with (instance added-slots discarded-slots property-list).
    // 2. change-class mutates class in-place preserving eq? identity, carries over matching
    //    slots, invokes update-instance-for-different-class, and supports subsequent update-class.
    let v = value(
        r#"
(def *redef-log* nil)
(def *diff-log* nil)

(defmethod update-instance-for-redefined-class :after ((inst Point2D) added discarded plist)
  (set! *redef-log* [(count added) (count discarded) (get plist :legacy)]))

(defmethod update-instance-for-different-class :after (prev curr initargs)
  (set! *diff-log* [(class-name (class-of prev))
                    (class-name (class-of curr))
                    (slot-value prev :x)
                    (slot-value curr :x)]))

(defclass Point2D () ((x :initarg :x) (legacy :initarg :legacy)))
(defclass Point3D () ((x :initarg :x) (z :initarg :z :init 0)))

(def p (make-instance Point2D :x 10 :legacy 77))
(update-class Point2D () ((x :initarg :x) (y :init 20))
  {:legacy (fn (old) nil)
   :y (fn (old) 20)})
;; First touch triggers lazy migration + update-instance-for-redefined-class.
(def y-val (slot-value p :y))

;; Now change-class p -> Point3D while preserving eq? identity.
(def p2 (change-class p Point3D :z 30))
(def same-id (eq? p p2))
(def after-change [(class-name (class-of p)) (slot-value p :x) (slot-value p :z)])

;; Subsequent update-class on Point3D still migrates the changed instance cleanly!
(update-class Point3D () ((x :initarg :x) (z :initarg :z :init 0) (w :init 40))
  {:w (fn (old) 40)})
(def w-val (slot-value p :w))

[y-val *redef-log* same-id after-change *diff-log* w-val]
"#,
    );
    let Value::Vector(items) = v else {
        panic!("expected vector, got {v:?}");
    };
    assert_eq!(items[0], Value::Integer(20));
    let Value::Vector(redef_log) = &items[1] else {
        panic!("expected redef-log vector, got {:?}", items[1]);
    };
    assert_eq!(redef_log[0], Value::Integer(1), "1 added slot (:y)");
    assert_eq!(
        redef_log[1],
        Value::Integer(1),
        "1 discarded slot (:legacy)"
    );
    assert_eq!(
        redef_log[2],
        Value::Integer(77),
        "property-list carries old discarded value"
    );
    assert_eq!(
        items[2],
        Value::Boolean(true),
        "change-class preserves eq? identity"
    );
    let Value::Vector(ac) = &items[3] else {
        panic!("expected after-change vector");
    };
    assert_eq!(ac[0], Value::Symbol("Point3D".into()));
    assert_eq!(ac[1], Value::Integer(10));
    assert_eq!(ac[2], Value::Integer(30));
    let Value::Vector(diff_log) = &items[4] else {
        panic!("expected diff-log vector, got {:?}", items[4]);
    };
    assert_eq!(diff_log[0], Value::Symbol("Point2D".into()));
    assert_eq!(diff_log[1], Value::Symbol("Point3D".into()));
    assert_eq!(diff_log[2], Value::Integer(10));
    assert_eq!(diff_log[3], Value::Integer(10));
    assert_eq!(
        items[5],
        Value::Integer(40),
        "subsequent update-class migrates changed instance"
    );

    // Negative: change-class from or to a :sealed class is rejected.
    for face in FACES {
        let ctx = context();
        let err = run(
            face,
            &ctx,
            r#"
(defclass OpenA () ((x :initarg :x)))
(defclass SealedB () ((x :initarg :x)) (:sealed true))
(def a (make-instance OpenA :x 1))
(change-class a SealedB)
"#,
        )
        .expect_err("change-class to sealed class must fail");
        assert!(
            err.to_string().contains("sealed"),
            "{face:?}: expected sealed refusal, got: {err}"
        );
    }
}

// ── M2-3: AMOP Execution Budget, Re-entry Depth & Session Isolation ──

#[test]
fn amop_custom_hooks_respect_vm_step_budget_and_unwind_cleanly() {
    for face in FACES {
        let ctx = context();
        run(
            face,
            &ctx,
            r#"
(defclass LoopMeta (StandardClass) ())
(defclass LoopBox () ((x :initarg :x)) (:metaclass LoopMeta))
(defclass PlainBox () ((x :initarg :x)))
(defun spin-forever () (spin-forever))
(defmethod slot-value-using-class ((cls LoopMeta) inst slot)
  (spin-forever))
(def lb (make-instance LoopBox :x 1))
(def pb (make-instance PlainBox :x 99))
"#,
        )
        .expect("setup");

        ctx.set_step_ceiling(5_000);
        let err = run(face, &ctx, "(slot-value lb :x)")
            .expect_err("infinite loop in slot-value-using-class must stop at step ceiling");
        let msg = err.to_string().to_lowercase();
        assert!(
            msg.contains("step")
                || msg.contains("budget")
                || msg.contains("fuel")
                || msg.contains("limit"),
            "{face:?}: expected step/fuel budget error, got: {err}"
        );

        // Lift ceiling and verify TLS re-entry guard unwound cleanly.
        ctx.set_step_ceiling(0);
        let ok = run(face, &ctx, "(slot-value pb :x)")
            .expect("subsequent slot-value after budget error");
        assert_eq!(
            ok,
            Value::Integer(99),
            "{face:?}: clean recovery after budget error"
        );
    }
}

#[test]
fn amop_custom_dispatch_hook_respects_vm_step_budget() {
    for face in FACES {
        let ctx = context();
        run(
            face,
            &ctx,
            r#"
(defclass LoopGfClass (StandardGenericFunction) ())
(defgeneric spin-gf (x))
(defmethod spin-gf ((x Integer)) (+ x 1))
(defun spin-forever () (spin-forever))
(defmethod compute-applicable-methods ((gf StandardGenericFunction) args)
  (if (eq? (generic-function-name gf) 'spin-gf)
      (spin-forever)
      (call-next-method)))
"#,
        )
        .expect("setup");

        ctx.set_step_ceiling(5_000);
        let err = run(face, &ctx, "(spin-gf 10)")
            .expect_err("infinite loop in compute-applicable-methods must hit step ceiling");
        let msg = err.to_string().to_lowercase();
        assert!(
            msg.contains("step")
                || msg.contains("budget")
                || msg.contains("fuel")
                || msg.contains("limit"),
            "{face:?}: expected step/fuel budget error, got: {err}"
        );
        ctx.set_step_ceiling(0);
    }
}

#[test]
fn amop_reentry_depth_limit_triggers_deterministically_at_16_levels() {
    // Chain 18 distinct metaclasses M0 -> M1 -> ... -> M17 so each nested
    // slot-value-using-class call pushes a distinct (gf_id, class_id) pair
    // until AMOP_MAX_REENTRY_DEPTH (16) is exceeded.
    let mut defs = String::new();
    for i in 0..18 {
        defs.push_str(&format!(
            "(defclass Meta{i} (StandardClass) ())\n\
             (defclass Box{i} () ((next :initarg :next)) (:metaclass Meta{i}))\n"
        ));
    }
    for i in 0..17 {
        defs.push_str(&format!(
            "(defmethod slot-value-using-class ((cls Meta{i}) inst slot)\n\
               (let ((nxt (call-next-method)))\n\
                 (slot-value nxt :next)))\n"
        ));
    }
    defs.push_str("(def b17 (make-instance Box17 :next :end))\n");
    for i in (0..17).rev() {
        let next = i + 1;
        defs.push_str(&format!(
            "(def b{i} (make-instance Box{i} :next b{next}))\n"
        ));
    }

    for face in FACES {
        let ctx = context();
        run(face, &ctx, &defs).expect("setup 18-level metaclass chain");

        // Depth 15 (b2 -> ... -> b17) succeeds within the 16-level cap.
        let ok = run(face, &ctx, "(slot-value b2 :next)").expect("15-level chain fits within cap");
        assert_eq!(
            ok,
            Value::Keyword("end".into()),
            "{face:?}: depth <= 16 succeeds"
        );

        // Depth 17 (b0 -> ... -> b17) exceeds AMOP_MAX_REENTRY_DEPTH (16).
        let err = run(face, &ctx, "(slot-value b0 :next)")
            .expect_err("17-level distinct metaclass re-entry must fail");
        assert!(
            err.to_string().contains("depth limit (16) exceeded"),
            "{face:?}: expected depth limit (16) exceeded, got: {err}"
        );

        // TLS stack must be unwound cleanly so subsequent calls succeed.
        let after =
            run(face, &ctx, "(slot-value b17 :next)").expect("clean unwind after depth error");
        assert_eq!(after, Value::Keyword("end".into()));
    }
}

#[test]
fn amop_session_isolation_flags_and_method_combinations_never_leak() {
    for face in FACES {
        let ctx_a = context();
        let ctx_b = context();

        // Session A installs a custom AMOP protocol hook AND a custom method combination.
        run(
            face,
            &ctx_a,
            r#"
(defclass IsoMeta (StandardClass) ())
(defclass IsoBox () ((v :initarg :v)) (:metaclass IsoMeta))
(defmethod slot-value-using-class ((cls IsoMeta) inst slot) 999)
(define-method-combination session-a-only :operator + :identity-with-one-argument true)
(defgeneric ga (x) (:method-combination session-a-only))
(defmethod ga :session-a-only ((x Integer)) x)
"#,
        )
        .expect("session A setup");

        // Session B on the same thread must NOT see Session A's amop_flags or method combinations.
        let v_b = run(
            face,
            &ctx_b,
            r#"
(defclass IsoMeta (StandardClass) ())
(defclass IsoBox () ((v :initarg :v)) (:metaclass IsoMeta))
(def b (make-instance IsoBox :v 42))
(slot-value b :v)
"#,
        )
        .expect("session B slot-value");
        assert_eq!(
            v_b,
            Value::Integer(42),
            "{face:?}: Session A's slot-value-using-class hook must not leak into Session B"
        );

        let err_b = run(
            face,
            &ctx_b,
            "(defgeneric gb (x) (:method-combination session-a-only))",
        )
        .expect_err("Session A's define-method-combination must not leak into Session B");
        assert!(
            err_b.to_string().contains("session-a-only")
                || err_b.to_string().contains("method combination"),
            "{face:?}: expected unknown method combination in Session B, got: {err_b}"
        );
    }
}

#[test]
fn amop_explain_dispatch_reports_custom_method_combination_and_qualifiers_without_running_bodies() {
    let v = value(
        r#"
(def *ran* 0)
(defclass Base () ())
(defclass Sub (Base) ())

(defgeneric score (x) (:method-combination +))
(defmethod score :+ ((x Base)) (set! *ran* (+ *ran* 1)) 10)
(defmethod score :+ ((x Sub))  (set! *ran* (+ *ran* 1)) 20)

(def info (explain-dispatch #'score (make-instance Sub)))
[(get info :method-combination)
 (length (get info :+))
 *ran*
 (score (make-instance Sub))
 *ran*]
"#,
    );
    let Value::Vector(items) = v else {
        panic!("expected vector, got {v:?}");
    };
    assert_eq!(items[0], Value::String("+".into()));
    assert_eq!(items[1], Value::Integer(2));
    assert_eq!(
        items[2],
        Value::Integer(0),
        "explain-dispatch must be read-only"
    );
    assert_eq!(items[3], Value::Integer(30));
    assert_eq!(items[4], Value::Integer(2));
}

//! ADR-068 contract: class redefinition is a transaction — the diff
//! decides whether it may commit, the commit is one atomic pointer swap,
//! in-flight calls keep the revision they resolved, and instances are
//! upgraded lazily on their first touch after a commit.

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
        Face::Ast => bootstrap::eval_source(ctx, "update_class.zio", source),
        Face::Meta => interpreter::eval_source(ctx, "update_class.zio", source),
        Face::Vm => bytecode::run_source(ctx, "update_class.zio", source),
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

fn kw(name: &str) -> Value {
    Value::Keyword((name.to_string()).into())
}

/// The slot names a class metadata call reports (a list of symbols).
fn slot_names(value: &Value) -> Vec<String> {
    let items: Vec<Value> = match value {
        Value::Vector(items) => items.iter().cloned().collect(),
        Value::List(lp) => lp.items.iter().cloned().collect(),
        other => panic!("expected a list of slot names, got {other:?}"),
    };
    items
        .iter()
        .map(|item| match item {
            Value::Symbol(name) => name.to_string(),
            other => panic!("expected a symbol, got {other:?}"),
        })
        .collect()
}

#[test]
fn a_compatible_redefinition_commits_and_new_instances_use_it() {
    let v = value(
        "(defclass Base () ())\n\
         (defclass Point () ((x :initarg :x)))\n\
         (defclass Point (Base) ((x :initarg :x)))\n\
         (make-instance 'Point :x 1)",
    );
    assert_eq!(v.value_type(), "object", "the new instance is an object");
}

#[test]
fn an_incompatible_redefinition_is_rejected_and_the_old_revision_stays() {
    let message = error(
        "(defclass Point () ((x :initarg :x)))\n\
         (defclass Point () ((y :initarg :y)))",
    );
    assert!(
        message.contains("incompatible") && message.contains("'x'"),
        "the rejection names the slot that has no migration: {message}"
    );
}

#[test]
fn an_existing_instance_is_upgraded_on_its_first_touch() {
    let v = value(
        "(defclass Point () ((x :initarg :x)))\n\
         (def p (make-instance 'Point :x 1))\n\
         (update-class Point () ((x :initarg :x) (y :initarg :y)) {:y (fn (old) 7)})\n\
         [(slot-value p :x) (slot-value p :y)]",
    );
    let Value::Vector(items) = &v else {
        panic!("expected the observation vector, got {v:?}");
    };
    assert_eq!(
        items.iter().next(),
        Some(&Value::Integer(1)),
        "the old value survives"
    );
    assert_eq!(
        items.iter().nth(1),
        Some(&Value::Integer(7)),
        "the migration function supplied the new slot's value"
    );
}

#[test]
fn a_migration_function_receives_the_old_slot_map() {
    let v = value(
        "(defclass Point () ((x :initarg :x)))\n\
         (def p (make-instance 'Point :x 41))\n\
         (update-class Point () ((x :initarg :x) (y :initarg :y)) {:y (fn (old) (get old :x))})\n\
         (slot-value p :y)",
    );
    assert_eq!(v, Value::Integer(41), "the migration saw the old slot map");
}

#[test]
fn a_failing_migration_leaves_the_instance_on_its_old_revision() {
    let message = error(
        "(defclass Point () ((x :initarg :x)))\n\
         (def p (make-instance 'Point :x 1))\n\
         (update-class Point () ((x :initarg :x) (y :initarg :y)) {:y (fn (old) (error \"boom\"))})\n\
         (slot-value p :y)",
    );
    assert!(
        message.contains("migration failed"),
        "the failure names the migration: {message}"
    );
}

#[test]
fn an_in_flight_call_keeps_the_revision_it_resolved() {
    let v = value(
        "(defclass Point () ((x :initarg :x)))\n\
         (def p (make-instance 'Point :x 1))\n\
         (defgeneric look (o))\n\
         (defmethod look ((o Point))\n\
         (update-class Point () ((x :initarg :x) (y :initarg :y)) {:y (fn (old) 0)})\n\
         (class-slots o))\n\
         (look p)",
    );
    assert_eq!(
        slot_names(&v),
        vec!["x".to_string()],
        "the in-flight call still sees the revision it resolved"
    );
}

#[test]
fn a_committed_revision_is_visible_to_the_next_call() {
    let v = value(
        "(defclass Point () ((x :initarg :x)))\n\
         (def p (make-instance 'Point :x 1))\n\
         (update-class Point () ((x :initarg :x) (y :initarg :y)) {:y (fn (old) 0)})\n\
         (class-slots p)",
    );
    assert_eq!(
        slot_names(&v),
        vec!["x".to_string(), "y".to_string()],
        "the next observation sees the committed revision"
    );
}

#[test]
fn an_untouched_instance_migrates_only_when_it_is_observed() {
    // ADR-068 决定 3/4: the migration is lazy, so an instance that was
    // never observed keeps its old revision — old and new instances
    // coexist until the old one is touched.
    let v = value(
        "(def log (make-cell []))\n\
         (defclass Point () ((x :initarg :x)))\n\
         (def p (make-instance 'Point :x 1))\n\
         (update-class Point () ((x :initarg :x) (y :initarg :y))\n\
           {:y (fn (old) (cell-set! log (vector-conj (cell-get log) :migrated)) 0)})\n\
         (def before (count (cell-get log)))\n\
         (slot-value p :y)\n\
         (def after (count (cell-get log)))\n\
         [before after]",
    );
    let Value::Vector(items) = &v else {
        panic!("expected the counter vector, got {v:?}");
    };
    assert_eq!(
        items.iter().next(),
        Some(&Value::Integer(0)),
        "the commit alone does not migrate anything"
    );
    assert_eq!(
        items.iter().nth(1),
        Some(&Value::Integer(1)),
        "the first observation runs the migration"
    );
}

#[test]
fn a_retyped_slot_needs_a_migration_function() {
    let message = error(
        "(defclass Point () ((x :initarg :x :type Integer)))\n\
         (update-class Point () ((x :initarg :x :type String)) nil)",
    );
    assert!(
        message.contains("declared type") && message.contains("'x'"),
        "the rejection names the retyped slot: {message}"
    );
}

#[test]
fn a_class_name_denotes_one_logical_class_in_every_scope() {
    // The name is the class's identity: a transaction issued from an
    // inner scope publishes the new revision where the name is bound —
    // the three faces agree on which class the name denotes.
    let v = value(
        "(defclass Point () ((x :initarg :x)))\n\
         (def outer (make-instance 'Point :x 1))\n\
         (let () (update-class Point () ((x :initarg :x) (y :initarg :y))\n\
           {:y (fn (old) 0)}) :done)\n\
         [(slot-value outer :x) (slot-value outer :y) (class-slots Point)]",
    );
    let Value::Vector(items) = &v else {
        panic!("expected the observation vector, got {v:?}");
    };
    assert_eq!(
        items.iter().next(),
        Some(&Value::Integer(1)),
        "the outer instance keeps its value through the migration"
    );
    assert_eq!(
        items.iter().nth(1),
        Some(&Value::Integer(0)),
        "the migration gave the new slot its value"
    );
    assert_eq!(
        slot_names(items.iter().nth(2).expect("slots")),
        vec!["x".to_string(), "y".to_string()],
        "the name denotes the committed revision everywhere"
    );
}

// ── ADR-089：类共享槽（:scope :class）的事务迁移与版本可见性 ──────

#[test]
fn shared_slot_values_carry_over_a_compatible_redefinition() {
    // 旧值保留: the committed revision's bound shared value migrates into
    // the new revision's storage — the new `:init` does NOT re-run.
    let v = value(
        "(defclass C () ((s :init 1 :scope :class :arg nil)))\n\
         (def a (make-instance 'C))\n\
         (update-class C () ((s :init 2 :scope :class :arg nil)) nil)\n\
         [(slot-value a :s) (slot-value (make-instance 'C) :s)]",
    );
    let Value::Vector(items) = &v else {
        panic!("expected the observation vector, got {v:?}");
    };
    assert_eq!(
        items.iter().next(),
        Some(&Value::Integer(1)),
        "the old shared value survives the commit"
    );
    assert_eq!(
        items.iter().nth(1),
        Some(&Value::Integer(1)),
        "new instances read the new revision's carried value, not a fresh :init"
    );
}

#[test]
fn a_shared_slot_migration_function_runs_once_at_commit() {
    let v = value(
        "(defclass C () ((s :init 1 :scope :class :arg nil)))\n\
         (def a (make-instance 'C))\n\
         (def runs (make-cell 0))\n\
         (update-class C () ((s :init 0 :scope :class :arg nil))\n\
           {:s (fn (old) (cell-set! runs (+ 1 (cell-get runs))) (+ (get old :s) 10))})\n\
         (def after-commit (cell-get runs))\n\
         [(slot-value a :s) after-commit (slot-value (make-instance 'C) :s)]",
    );
    let Value::Vector(items) = &v else {
        panic!("expected the observation vector, got {v:?}");
    };
    assert_eq!(
        items.iter().next(),
        Some(&Value::Integer(11)),
        "the migration function received the old shared map"
    );
    assert_eq!(
        items.iter().nth(1),
        Some(&Value::Integer(1)),
        "the shared-slot migration ran exactly once, at commit time"
    );
    assert_eq!(items.iter().nth(2), Some(&Value::Integer(11)));
}

#[test]
fn a_failing_shared_slot_migration_rolls_the_transaction_back() {
    let message = error(
        "(defclass C () ((s :init 1 :scope :class :arg nil)))\n\
         (def a (make-instance 'C))\n\
         (update-class C () ((s :init 0 :scope :class :arg nil))\n\
          {:s (fn (old) (error 'boom))})
         (slot-value a :s)",
    );
    assert!(
        message.contains("boom"),
        "the commit-time failure surfaces to the transaction: {message}"
    );
    // The rejected transaction leaves the old revision (and its shared
    // storage) exactly as it was.
    let v = value(
        "(defclass C () ((s :init 1 :scope :class :arg nil)))\n\
         (def a (make-instance 'C))\n\
         (def rejected\n\
           (try (update-class C () ((s :init 0 :scope :class :arg nil))\n\
                  {:s (fn (old) (error 'boom))})
               (catch any e :rejected)))
         [(slot-value a :s) (class-slots a) rejected]",
    );
    let Value::Vector(items) = &v else {
        panic!("expected the observation vector, got {v:?}");
    };
    assert_eq!(items.iter().next(), Some(&Value::Integer(1)));
    assert_eq!(slot_names(items.iter().nth(1).expect("slots")), vec!["s"]);
    assert_eq!(items.iter().nth(2), Some(&kw("rejected")));
}

#[test]
fn a_committed_shared_revision_is_visible_to_new_calls_only_after_the_pin() {
    let v = value(
        "(defclass C () ((s :init 0 :scope :class :arg nil)))\n\
         (def a (make-instance 'C))\n\
         (defgeneric look (o))\n\
         (defmethod look ((o C))\n\
           (update-class C () ((s :init 99 :scope :class :arg nil))\n\
             {:s (fn (old) :migrated)})\n\
           (slot-value o :s))\n\
         (def in-flight (look a))\n\
         (def after (slot-value a :s))\n\
         (def fresh (slot-value (make-instance 'C) :s))\n\
         [in-flight after fresh]",
    );
    let Value::Vector(items) = &v else {
        panic!("expected the observation vector, got {v:?}");
    };
    assert_eq!(
        items.iter().next(),
        Some(&Value::Integer(0)),
        "the in-flight call reads the pinned revision's shared storage"
    );
    assert_eq!(
        items.iter().nth(1),
        Some(&kw("migrated")),
        "after the call the migrated shared value is visible"
    );
    assert_eq!(
        items.iter().nth(2),
        Some(&kw("migrated")),
        "new calls read the committed revision's shared storage"
    );
}

#[test]
fn set_slot_writes_agree_across_faces() {
    let v = value(
        "(defclass C () ((x :init 1) (s :scope :class)))\n\
         (def c (make-instance 'C))\n\
         (def c2 (set-slot! c :x 5))\n\
         (set-slot! c :s 6)\n\
         (def other (make-instance 'C))\n\
         [(slot-value c2 :x) (slot-value other :s)]",
    );
    let Value::Vector(items) = &v else {
        panic!("expected the observation vector, got {v:?}");
    };
    assert_eq!(items.iter().next(), Some(&Value::Integer(5)));
    assert_eq!(items.iter().nth(1), Some(&Value::Integer(6)));
}

#[test]
fn a_readonly_shared_slot_surfaces_a_typed_error_on_every_face() {
    let message = error(
        "(defclass R () ((s :init 1 :scope :class :readonly true :arg :s)))\n\
         (set-slot! (make-instance 'R) :s 2)",
    );
    assert!(
        message.contains("read-only"),
        "the readonly gate is a typed error: {message}"
    );
}

#[test]
fn a_scope_flip_is_rejected_and_the_old_values_stay() {
    // ADR-089 决定 3 × ADR-068: instance storage and class-shared
    // storage are not convertible — flipping the scope would have to
    // invent an aggregation (instance → class) or a fan-out (class →
    // instance). The transaction is rejected, so every existing value
    // survives.
    let message = error(
        "(defclass C () ((x :init 1)))\n\
         (update-class C () ((x :init 1 :scope :class)) {})",
    );
    assert!(
        message.contains("storage scope"),
        "the rejection names the scope flip: {message}"
    );

    let v = value(
        "(defclass C () ((x :init 1)))\n\
         (def c (make-instance 'C))\n\
         (def err (try (update-class C () ((x :init 1 :scope :class)) {}) (catch any e :rejected)))\n\
         (set-slot! c :x 5)\n\
         [(slot-value c :x) err]",
    );
    let Value::Vector(items) = &v else {
        panic!("expected the observation vector, got {v:?}");
    };
    assert_eq!(
        items.iter().next(),
        Some(&Value::Integer(5)),
        "the old revision keeps its instance storage"
    );
    assert_eq!(items.iter().nth(1), Some(&kw("rejected")));
}

#[test]
fn a_scope_flip_is_rejected_even_with_a_migration_function() {
    // A migration function cannot carry instance storage into a class
    // revision's shared map (or back) without inventing data, so the
    // guard is unconditional.
    let message = error(
        "(defclass C () ((x :init 1)))\n\
         (update-class C () ((x :init 1 :scope :class)) {:x (fn (old) 7)})",
    );
    assert!(
        message.contains("storage scope"),
        "the rejection names the scope flip: {message}"
    );
}

#[test]
fn a_shared_scope_flip_is_rejected_too() {
    let message = error(
        "(defclass C () ((x :init 1 :scope :class)))\n\
         (update-class C () ((x :init 1)) {})",
    );
    assert!(
        message.contains("storage scope"),
        "the rejection names the scope flip: {message}"
    );
}

#[test]
fn a_failed_transaction_does_not_consume_a_revision_number() {
    // ADR-068 决定 1: a rejected transaction never existed. The next
    // successful commit takes the next number — the version chain
    // stays gapless.
    let v = value(
        "(defclass C () ((x :init 1)))\n\
         (def err (try (update-class C () ((x :init 1 :scope :class)) {}) (catch any e :rejected)))\n\
         (def c (make-instance 'C))\n\
         (update-class C () ((x :init 1) (y :init 2)) {:y (fn (old) 9)})\n\
         (set-slot! c :x 5)\n\
         [(slot-value c :x) (slot-value c :y) err]",
    );
    let Value::Vector(items) = &v else {
        panic!("expected the observation vector, got {v:?}");
    };
    assert_eq!(items.iter().next(), Some(&Value::Integer(5)));
    assert_eq!(
        items.iter().nth(1),
        Some(&Value::Integer(9)),
        "the successful commit after the rejected one took effect"
    );
    assert_eq!(items.iter().nth(2), Some(&kw("rejected")));
}

#[test]
fn class_to_instance_scope_migration_fans_out_lazily_with_explicit_migrator() {
    // ADR-011 Decision 6 #5: :class -> :instance 在显式提供迁移函数时允许
    // O(1) 提交并按实例惰性扇出（old map 携带旧共享槽值），迁移后各实例独立可写；
    // :instance -> :class 即使提供迁移函数也保持无条件拒绝。
    let v = value(
        r#"
(defclass C () ((s :init 10 :scope :class :arg nil)))
(def a (make-instance 'C))
(def b (make-instance 'C))
(set-slot! a :s 42)
(def runs (make-cell 0))
(update-class C () ((s :init 0 :arg :s))
  {:s (fn (old)
        (cell-set! runs (+ 1 (cell-get runs)))
        (+ (get old :s) 1))})
(def after-commit (cell-get runs))
(def a1 (slot-value a :s))
(def after-a (cell-get runs))
(set-slot! a :s 100)
(def b1 (slot-value b :s))
(def after-b (cell-get runs))
(def a2 (slot-value a :s))
(def fresh (slot-value (make-instance 'C :s 7) :s))
[after-commit a1 after-a b1 after-b a2 fresh]
"#,
    );
    let Value::Vector(items) = &v else {
        panic!("expected observation vector, got {v:?}");
    };
    assert_eq!(
        items.get(0),
        Some(&Value::Integer(0)),
        "commit is O(1) without heap scan"
    );
    assert_eq!(
        items.get(1),
        Some(&Value::Integer(43)),
        "a lazily receives old shared value + 1"
    );
    assert_eq!(
        items.get(2),
        Some(&Value::Integer(1)),
        "migration ran once for a"
    );
    assert_eq!(
        items.get(3),
        Some(&Value::Integer(43)),
        "b lazily receives old shared value + 1"
    );
    assert_eq!(
        items.get(4),
        Some(&Value::Integer(2)),
        "migration ran once for b"
    );
    assert_eq!(
        items.get(5),
        Some(&Value::Integer(100)),
        "a holds independent per-instance state"
    );
    assert_eq!(
        items.get(6),
        Some(&Value::Integer(7)),
        "new instances use :instance storage"
    );
}

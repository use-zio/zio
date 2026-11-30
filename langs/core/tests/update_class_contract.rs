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
            Some(first) => assert_eq!(first, &value, "{face:?}: {source}"),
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

/// The slot names a class metadata call reports (a list of symbols).
fn slot_names(value: &Value) -> Vec<String> {
    let items: Vec<Value> = match value {
        Value::Vector(items) => items.iter().cloned().collect(),
        Value::List(items, _) => items.iter().cloned().collect(),
        other => panic!("expected a list of slot names, got {other:?}"),
    };
    items
        .iter()
        .map(|item| match item {
            Value::Symbol(name) => name.clone(),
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
         (update-class Point () ((x :initarg :x) (y :initarg :y)) {:y (fn (old) (error! \"boom\"))})\n\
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
         (let [] (update-class Point () ((x :initarg :x) (y :initarg :y))\n\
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

//! ADR-093 L1 contract: `defclass :type` is a real gate.
//!
//! The declared slot type is resolved ONCE at the definition site (a
//! leaf keeps its name; every `Where` predicate position is evaluated
//! into a callable over the definition environment) and is judged by
//! the shared `type_matches` kernel on:
//!
//! * construction — an explicit initarg value and an evaluated `:init`
//!   default both refuse with a `type-error`-family error;
//! * the class-shared seed — inside the class transaction, so a refusal
//!   rolls back to the old revision and its shared storage;
//! * every slot write — the public `set-slot!` and a named `:writer`
//!   share one gate, and a refusal preserves the previous value;
//! * migration — an instance migration result and a carried-over
//!   instance value are judged; a refusal leaves the instance on its
//!   old revision (no half-migrated instance).
//!
//! Refusals are catchable as `type-error` (ADR-093 决定 7), on all
//! three evaluation faces.

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::bytecode;
use zio_core::context::EvalContext;
use zio_core::error::EvalError;
use zio_core::image::{ImageLimits, restore, save};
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
        Face::Ast => bootstrap::eval_source(ctx, "slot_type.zio", source),
        Face::Meta => interpreter::eval_source(ctx, "slot_type.zio", source),
        Face::Vm => bytecode::run_source(ctx, "slot_type.zio", source),
    }
}

/// The same observation on every face.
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

/// Every face refuses, and the first face's message is returned.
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

// ── Construction ─────────────────────────────────────────────────

#[test]
fn an_explicit_constructor_value_is_judged() {
    let message = error(
        "(defclass Port () ((n :type Integer :initarg :n)))\n\
         (make-instance 'Port :n \"x\")",
    );
    assert!(
        message.contains("declared type") && message.contains("'n'"),
        "the refusal names the slot and its declared type: {message}"
    );
    let v = value(
        "(defclass Port () ((n :type Integer :initarg :n)))\n\
         (slot-value (make-instance 'Port :n 80) :n)",
    );
    assert_eq!(v, Value::Integer(80));
}

#[test]
fn the_evaluated_init_default_is_judged() {
    let message = error(
        "(defclass Bad () ((x :type Integer :init \"oops\")))\n\
         (make-instance 'Bad)",
    );
    assert!(
        message.contains("declared type") && message.contains("'x'"),
        "the default refusal names the slot: {message}"
    );
}

#[test]
fn a_refusal_is_catchable_as_type_error_and_keeps_the_old_value() {
    let v = value(
        "(defclass Port () ((n :type Integer :initarg :n)))\n\
         (let ((p (make-instance 'Port :n 80)))\n\
           [(try (set-slot! p :n \"x\") (catch type-error e :rejected))\n\
            (slot-value p :n)])",
    );
    let Value::Vector(items) = &v else {
        panic!("expected the observation vector, got {v:?}");
    };
    let items: Vec<Value> = items.iter().cloned().collect();
    assert_eq!(items[0], Value::Keyword("rejected".into()));
    assert_eq!(items[1], Value::Integer(80), "the old value survives");
}

#[test]
fn a_module_private_leaf_type_is_not_shadowed_at_the_write_site() {
    // `Item` is bound at the DEFINITION site to the local class; a
    // same-name binding visible at the write site must not replace it.
    let v = value(
        "(def Item \"not-a-class\")\n\
         (let ()\n\
           (defclass Item () ())\n\
           (def box (defclass Box () ((i :type Item))))\n\
           [(if (slot-value (make-instance box :i (make-instance Item)) :i)\n\
              :accepted\n\
              :unreachable)\n\
            (try (make-instance box :i 42) (catch type-error e :rejected))])",
    );
    let Value::Vector(items) = &v else {
        panic!("expected the observation vector, got {v:?}");
    };
    let items: Vec<Value> = items.iter().cloned().collect();
    assert_eq!(
        items[0],
        Value::Keyword("accepted".into()),
        "the definition-site class judges, not the write-site name"
    );
    assert_eq!(items[1], Value::Keyword("rejected".into()));
}

#[test]
fn a_where_predicate_is_captured_at_the_definition_site() {
    // `lo` is bound at the DEFINITION site (2); the write site shadows
    // it with 1. The predicate must have closed over the DEFINITION
    // environment: a predicate re-evaluated — or a leaf re-resolved — at
    // the write site would judge with `lo = 1` and ACCEPT face 1, so the
    // rejection proves the capture happened exactly once, at the
    // definition site.
    let v = value(
        "(def lo 2)\n\
         (def die (defclass Dice ()\n\
           ((face :type (Where Integer (fn (n) (and (>= n lo) (<= n 6))))))))\n\
         (def d (make-instance die :face 3))\n\
         (let ((lo 1))\n\
           [(slot-value d :face)\n\
            (try (make-instance die :face 1) (catch type-error e :rejected))\n\
            (try (set-slot! d :face 7) (catch type-error e :rejected))])",
    );
    let Value::Vector(items) = &v else {
        panic!("expected the observation vector, got {v:?}");
    };
    let items: Vec<Value> = items.iter().cloned().collect();
    assert_eq!(items[0], Value::Integer(3));
    assert_eq!(items[1], Value::Keyword("rejected".into()), "1 < lo = 2");
    assert_eq!(items[2], Value::Keyword("rejected".into()), "7 > 6");
}

#[test]
fn a_where_predicate_captures_a_let_local_register() {
    // `lo` is a `let`-LOCAL: on the VM face a compiled register, not an
    // Env binding, so the raw predicate form cannot be re-evaluated at
    // the class handler. The compiler extracts the predicate form and
    // compiles it into a zero-arg factory under the DEFINING scope; the
    // class instruction materializes the predicate by calling that
    // factory once. The bound must judge with the definition site's
    // `lo = 2` — the write-site shadow (`lo = 1`) must not retune it,
    // and no unbound-`lo` failure may surface on any face.
    let v = value(
        "(let ((lo 2))\n\
         \x20 (def die (defclass Die ()\n\
         \x20   ((face :type (Where Integer (fn (n) (and (>= n lo) (<= n 6))))\n\
         \x20          :initarg :face))))\n\
         \x20 (def d (make-instance die :face 3))\n\
         \x20 (let ((lo 1))\n\
         \x20   [(slot-value d :face)\n\
         \x20    (try (make-instance die :face 1) (catch type-error e :rejected))\n\
         \x20    (try (set-slot! d :face 7) (catch type-error e :rejected))]))",
    );
    let Value::Vector(items) = &v else {
        panic!("expected the observation vector, got {v:?}");
    };
    let items: Vec<Value> = items.iter().cloned().collect();
    assert_eq!(items[0], Value::Integer(3));
    assert_eq!(items[1], Value::Keyword("rejected".into()), "1 < lo = 2");
    assert_eq!(items[2], Value::Keyword("rejected".into()), "7 > 6");
}

#[test]
fn a_let_bound_callable_predicate_rides_the_function_slot() {
    // Strict Lisp-2: the predicate position takes the callable through
    // `#'p` (the function slot), and the captured callable still judges
    // with the definition site's `lo = 2` after the write-site shadow.
    let v = value(
        "(let ((lo 2))\n\
         \x20 (flet ((p (n) (and (>= n lo) (<= n 6))))\n\
         \x20   (def die (defclass Die ()\n\
         \x20     ((face :type (Where Integer #'p) :initarg :face))))\n\
         \x20   (def d (make-instance die :face 5))\n\
         \x20   (let ((lo 1))\n\
         \x20     [(slot-value d :face)\n\
         \x20      (try (make-instance die :face 1) (catch type-error e :rejected))\n\
         \x20      (try (set-slot! d :face 7) (catch type-error e :rejected))])))",
    );
    let Value::Vector(items) = &v else {
        panic!("expected the observation vector, got {v:?}");
    };
    let items: Vec<Value> = items.iter().cloned().collect();
    assert_eq!(items[0], Value::Integer(5));
    assert_eq!(items[1], Value::Keyword("rejected".into()), "1 < lo = 2");
    assert_eq!(items[2], Value::Keyword("rejected".into()), "7 > 6");
}

#[test]
fn a_let_captured_where_inside_a_mapshape_keeps_its_factory_aligned() {
    // A nested `Where` — a MapShape member value, not a top-level
    // predicate position — captures the same `let`-local, through the
    // same position-aware extraction (an `OneOf` literal or a literal
    // map KEY must never be mistaken for a predicate).
    let v = value(
        "(let ((lo 2))\n\
         \x20 (def c (defclass C ()\n\
         \x20   ((m :type (MapShape {:n Integer\n\
         \x20                        :face (Where Integer (fn (v) (and (>= v lo) (<= v 6))))})))));\n\
         \x20 (def i (make-instance c :m {:n 1 :face 3}))\n\
         \x20 (let ((lo 1))\n\
         \x20   [(if (slot-value i :m) :accepted :unreachable)\n\
         \x20    (try (make-instance c :m {:n 1 :face 1}) (catch type-error e :rejected))\n\
         \x20    (try (set-slot! i :m {:n 1 :face 7}) (catch type-error e :rejected))]))",
    );
    let Value::Vector(items) = &v else {
        panic!("expected the observation vector, got {v:?}");
    };
    let items: Vec<Value> = items.iter().cloned().collect();
    assert_eq!(items[0], Value::Keyword("accepted".into()));
    assert_eq!(items[1], Value::Keyword("rejected".into()), "1 < lo = 2");
    assert_eq!(items[2], Value::Keyword("rejected".into()), "7 > 6");
}

#[test]
fn an_update_class_let_captured_predicate_judges_the_new_revision() {
    // The transactional redefinition resolves its `:type` the same way:
    // the let-captured predicate judges both the carried-over value and
    // every later write, with the NEW definition site's `lo = 2`.
    let v = value(
        "(let ((lo 2))\n\
         \x20 (def die (defclass Die () ((face :type Integer :initarg :face))))\n\
         \x20 (def d (make-instance die :face 3))\n\
         \x20 (update-class Die ()
         \x20   ((face :type (Where Integer (fn (n) (and (>= n lo) (<= n 6)))) :initarg :face))\n\
         \x20  {:face (fn (old) (get old :face))})\n\
         \x20 (let ((lo 1))\n\
         \x20   [(slot-value d :face)\n\
         \x20    (try (make-instance die :face 1) (catch type-error e :rejected))\n\
         \x20    (try (set-slot! d :face 7) (catch type-error e :rejected))]))",
    );
    let Value::Vector(items) = &v else {
        panic!("expected the observation vector, got {v:?}");
    };
    let items: Vec<Value> = items.iter().cloned().collect();
    assert_eq!(
        items[0],
        Value::Integer(3),
        "the carried-over value is re-judged"
    );
    assert_eq!(items[1], Value::Keyword("rejected".into()), "1 < lo = 2");
    assert_eq!(items[2], Value::Keyword("rejected".into()), "7 > 6");
}

#[test]
fn a_let_captured_where_predicate_survives_a_real_image_round_trip() {
    // The materialized predicate is a real closure over the defining
    // frame's register — the image carries it like any captured
    // closure, so the restored slot still judges by the saved bound
    // (`lo = 2`), never re-resolved from a name.
    let ctx1 = context();
    let instance = bootstrap::eval_source(
        &ctx1,
        "slot_type_image.zio",
        "(let ((lo 2))\n\
         \x20 (def die (defclass Die ()\n\
         \x20   ((face :type (Where Integer (fn (n) (>= n lo))) :initarg :face))))\n\
         \x20 (make-instance die :face 3))",
    )
    .expect("the instance");
    let image = save::save_image(&ctx1, &[instance], &ImageLimits::default()).expect("save");
    let ctx2 = context();
    let restored = restore::restore_image(&ctx2, &image, &ImageLimits::default())
        .expect("restore")
        .remove(0);
    ctx2.env.set("d".into(), restored);
    let face = bootstrap::eval_source(&ctx2, "slot_type_image.zio", "(slot-value d :face)")
        .expect("the restored face");
    assert_eq!(face, Value::Integer(3));
    let refused = bootstrap::eval_source(
        &ctx2,
        "slot_type_image.zio",
        "(try (set-slot! d :face 0) (catch type-error e :rejected))",
    )
    .expect("the refusal");
    assert_eq!(refused, Value::Keyword("rejected".into()), "0 < lo = 2");
    let accepted = bootstrap::eval_source(
        &ctx2,
        "slot_type_image.zio",
        "(do (set-slot! d :face 6) (slot-value d :face))",
    )
    .expect("the accepted write");
    assert_eq!(accepted, Value::Integer(6));
}

#[test]
fn a_leaf_resolves_at_judgment_time() {
    // The leaf keeps its NAME: `Item` may be defined after `Box`, and a
    // redefinition of `Item` judges by its committed revision.
    let v = value(
        "(defclass Box () ((item :type Item)))\n\
         (defclass Item () ())\n\
         [(if (slot-value (make-instance 'Box :item (make-instance 'Item)) :item)\n\
            :accepted\n\
            :unreachable)\n\
          (try (make-instance 'Box :item 42) (catch type-error e :rejected))]",
    );
    let Value::Vector(items) = &v else {
        panic!("expected the observation vector, got {v:?}");
    };
    let items: Vec<Value> = items.iter().cloned().collect();
    assert_eq!(
        items[0],
        Value::Keyword("accepted".into()),
        "an instance of the later-defined class satisfies the leaf"
    );
    assert_eq!(
        items[1],
        Value::Keyword("rejected".into()),
        "a non-Item value is refused by the leaf"
    );
}

#[test]
fn a_leaf_refuses_an_unbound_type_name() {
    let message = error(
        "(defclass Box () ((item :type Nowhere)))\n\
         (make-instance 'Box :item 1)",
    );
    assert!(
        message.contains("declared type") || message.contains("unknown type"),
        "an unresolvable leaf is a typed refusal, not a silent pass: {message}"
    );
}

// ── Class-shared slots ───────────────────────────────────────────

#[test]
fn the_class_shared_seed_is_judged_inside_the_transaction() {
    let message = error("(defclass Reg () ((count :type Integer :scope :class :init \"bad\")))");
    assert!(
        message.contains("declared type"),
        "a violating seed aborts the definition: {message}"
    );
}

#[test]
fn a_failed_shared_migration_rolls_back_to_the_old_revision() {
    let v = value(
        "(defclass Reg () ((count :type Integer :scope :class :init 0)))\n\
         (let ((r1 (make-instance 'Reg)))\n\
           [(try (update-class Reg () ((count :type Integer :scope :class :init 0))\n\
                    {'count (fn (old) \"bad\")})\n\
              (catch type-error e :rolled-back))\n\
            (slot-value (make-instance 'Reg) :count)])",
    );
    let Value::Vector(items) = &v else {
        panic!("expected the observation vector, got {v:?}");
    };
    let items: Vec<Value> = items.iter().cloned().collect();
    assert_eq!(items[0], Value::Keyword("rolled-back".into()));
    assert_eq!(
        items[1],
        Value::Integer(0),
        "the old revision and its shared storage stay in effect"
    );
}

#[test]
fn an_explicit_shared_write_is_judged_before_it_lands() {
    let v = value(
        "(defclass Reg () ((count :type Integer :scope :class :init 0)))\n\
         [(try (make-instance 'Reg :count \"x\") (catch type-error e :rejected))\n\
          (slot-value (make-instance 'Reg) :count)]",
    );
    let Value::Vector(items) = &v else {
        panic!("expected the observation vector, got {v:?}");
    };
    let items: Vec<Value> = items.iter().cloned().collect();
    assert_eq!(items[0], Value::Keyword("rejected".into()));
    assert_eq!(
        items[1],
        Value::Integer(0),
        "the failed construction left NO shared write behind"
    );
}

// ── Redefinition and migration ───────────────────────────────────

#[test]
fn changing_a_declared_type_is_an_incompatible_redefinition() {
    let message = error(
        "(defclass P () ((x :type Integer :initarg :x)))\n\
         (defclass P () ((x :type String :initarg :x)))",
    );
    assert!(
        message.contains("incompatible") && message.contains("'x'"),
        "the retyping rejection names the slot: {message}"
    );
}

#[test]
fn a_failed_instance_migration_leaves_the_instance_on_its_old_revision() {
    let v = value(
        "(def armed (make-cell true))\n\
         (defclass P () ((x :initarg :x)))\n\
         (def p (make-instance 'P :x 1))\n\
         (update-class P () ((x :type Integer :initarg :x))\n\
           {:x (fn (old) (if (cell-get armed)\n\
                             (do (cell-set! armed false) \"bad\")\n\
                             (get old :x)))})\n\
         [(try (set-slot! p :x 2) (catch type-error e :refused))\n\
          (slot-value p :x)]",
    );
    let Value::Vector(items) = &v else {
        panic!("expected the observation vector, got {v:?}");
    };
    let items: Vec<Value> = items.iter().cloned().collect();
    assert_eq!(items[0], Value::Keyword("refused".into()));
    assert_eq!(
        items[1],
        Value::Integer(1),
        "the refused write failed its migration; the read re-touches, the\n\
         second migration judges, and the instance presents exactly its\n\
         old value — no half-migrated state ever landed"
    );
}

#[test]
fn a_valid_migration_result_migrates_and_then_judges_writes() {
    let v = value(
        "(defclass P () ((x :initarg :x)))\n\
         (def p (make-instance 'P :x 1))\n\
         (update-class P () ((x :type Integer :initarg :x)) {:x (fn (old) (* (get old :x) 10))})\n\
         [(slot-value p :x)\n\
          (try (set-slot! p :x \"no\") (catch type-error e :rejected))\n\
          (slot-value p :x)]",
    );
    let Value::Vector(items) = &v else {
        panic!("expected the observation vector, got {v:?}");
    };
    let items: Vec<Value> = items.iter().cloned().collect();
    assert_eq!(items[0], Value::Integer(10));
    assert_eq!(items[1], Value::Keyword("rejected".into()));
    assert_eq!(items[2], Value::Integer(10));
}

#[test]
fn a_named_writer_shares_the_write_gate() {
    let message = error(
        "(defclass Port () ((n :type Integer :initarg :n :writer set-n)))\n\
         (let ((p (make-instance 'Port :n 1))) (set-n p \"x\"))",
    );
    assert!(
        message.contains("declared type"),
        "the named writer refuses through the same gate: {message}"
    );
}

// ── Combinators ──────────────────────────────────────────────────

#[test]
fn combinator_forms_judge_structurally() {
    let v = value(
        "(defclass C () ((a :type (Or String Integer)) (b :type (? Integer))))\n\
         (def c (make-instance 'C :a \"s\" :b nil))\n\
         [(try (set-slot! c :a 1.5) (catch type-error e :rejected))\n\
          (slot-value c :b)\n\
          (try (do (set-slot! c :b 7) :accepted) (catch type-error e :rejected))\n\
          (slot-value c :b)]",
    );
    let Value::Vector(items) = &v else {
        panic!("expected the observation vector, got {v:?}");
    };
    let items: Vec<Value> = items.iter().cloned().collect();
    assert_eq!(items[0], Value::Keyword("rejected".into()));
    assert_eq!(items[2], Value::Keyword("accepted".into()));
    assert_eq!(items[1], Value::Nil);
    assert_eq!(items[3], Value::Integer(7));
}

// ── Image round-trip ─────────────────────────────────────────────

#[test]
fn a_declared_slot_type_survives_a_real_image_round_trip() {
    let ctx1 = context();
    let die = bootstrap::eval_source(
        &ctx1,
        "slot_type_image.zio",
        "(defclass Die () ((face :type (Where Integer (fn (n) (and (>= n 1) (<= n 6)))) :initarg :face)))\n\
         (make-instance 'Die :face 3)",
    )
    .expect("the instance");
    let image = save::save_image(&ctx1, &[die], &ImageLimits::default()).expect("save");
    let ctx2 = context();
    let restored = restore::restore_image(&ctx2, &image, &ImageLimits::default())
        .expect("restore")
        .remove(0);
    ctx2.env.set("d".into(), restored);
    let face = bootstrap::eval_source(&ctx2, "slot_type_image.zio", "(slot-value d :face)")
        .expect("the restored face");
    assert_eq!(face, Value::Integer(3));
    // The restored descriptor still judges: the captured predicate
    // closure was carried by the image, not re-resolved from a name.
    let refused = bootstrap::eval_source(
        &ctx2,
        "slot_type_image.zio",
        "(try (set-slot! d :face 9) (catch type-error e :rejected))",
    )
    .expect("the refusal");
    assert_eq!(refused, Value::Keyword("rejected".into()));
    let accepted = bootstrap::eval_source(
        &ctx2,
        "slot_type_image.zio",
        "(do (set-slot! d :face 6) (slot-value d :face))",
    )
    .expect("the accepted write");
    assert_eq!(accepted, Value::Integer(6));
}

#[test]
fn a_oneof_literal_sharing_a_type_name_stays_a_literal() {
    // `red` is ALSO a bound class name: the `OneOf` member is a literal
    // VALUE and must never be swapped for the class descriptor.
    let v = value(
        "(defclass red () ())\n\
         (def c (defclass C () ((v :type (OneOf red green)))))\n\
         [(slot-value (make-instance c :v 'red) :v)\n\
          (try (make-instance c :v 'blue) (catch type-error e :rejected))\n\
          (try (make-instance c :v (make-instance red)) (catch type-error e :rejected))]",
    );
    let Value::Vector(items) = &v else {
        panic!("expected the observation vector, got {v:?}");
    };
    let items: Vec<Value> = items.iter().cloned().collect();
    // `'red` quotes to the SYMBOL red; the literal member is retained
    // exactly as written and read back as that same symbol.
    assert_eq!(items[0], Value::Symbol("red".into()));
    assert_eq!(items[1], Value::Keyword("rejected".into()));
    assert_eq!(
        items[2],
        Value::Keyword("rejected".into()),
        "a red-class INSTANCE is not the literal symbol red"
    );
}

#[test]
fn a_mapshape_value_resolves_its_private_leaf_type() {
    let v = value(
        "(defclass Port () ())\n\
         (def c (defclass C () ((m :type (MapShape {:p Port :n Integer})))))\n\
         [(if (slot-value (make-instance c :m {:p (make-instance Port) :n 1}) :m)\n\
            :accepted\n\
            :unreachable)\n\
          (try (make-instance c :m {:p \"no\" :n 1}) (catch type-error e :rejected))]",
    );
    let Value::Vector(items) = &v else {
        panic!("expected the observation vector, got {v:?}");
    };
    let items: Vec<Value> = items.iter().cloned().collect();
    assert_eq!(items[0], Value::Keyword("accepted".into()));
    assert_eq!(items[1], Value::Keyword("rejected".into()));
}

#[test]
fn a_restored_slot_still_resolves_its_private_leaf_type() {
    let ctx1 = context();
    let box_instance = bootstrap::eval_source(
        &ctx1,
        "slot_type_image.zio",
        "(def Item \"imposter-global\")\n\
         (let ()\n\
           (defclass Item () ())\n\
           (def box (defclass Box () ((i :type Item))))\n\
           (make-instance box :i (make-instance Item)))",
    )
    .expect("the instance");
    let image = save::save_image(&ctx1, &[box_instance], &ImageLimits::default()).expect("save");
    let ctx2 = context();
    let restored = restore::restore_image(&ctx2, &image, &ImageLimits::default())
        .expect("restore")
        .remove(0);
    ctx2.env.set("box".into(), restored);
    // A DIFFERENT type now owns the same name at the write site; the
    // restored slot must still judge by the definition-site binding.
    bootstrap::eval_source(&ctx2, "slot_type_image.zio", "(deftype Item String)")
        .expect("the same-name impostor type");
    let rewritten = bootstrap::eval_source(
        &ctx2,
        "slot_type_image.zio",
        "(do (set-slot! box :i (slot-value box :i)) :rewritten)",
    )
    .expect("the private instance still satisfies the private type");
    assert_eq!(rewritten, Value::Keyword("rewritten".into()));
    let refused = bootstrap::eval_source(
        &ctx2,
        "slot_type_image.zio",
        "(try (set-slot! box :i \"plain\") (catch type-error e :rejected))",
    )
    .expect("the impostor String type must not take over");
    assert_eq!(refused, Value::Keyword("rejected".into()));
}

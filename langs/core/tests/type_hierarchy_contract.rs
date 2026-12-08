//! ADR-085 contract: type hierarchy single entry point (`is-a`), slot protocol
//! 5-state reading, `:initform` evaluation timing, `:initarg` precedence,
//! dynamic conditional branches with runtime dispatch, and `update-class`
//! committed-revision checks across AST, Meta, and VM faces.

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::bytecode;
use zio_core::context::EvalContext;
use zio_core::error::EvalError;
use zio_core::interpreter;
use zio_core::value::Value;
use zio_core::{CapabilitySet, Session, SessionDefaults};

#[path = "face_support.rs"]
mod face_support;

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
        Face::Ast => bootstrap::eval_source(ctx, "type_hierarchy.zio", source),
        Face::Meta => interpreter::eval_source(ctx, "type_hierarchy.zio", source),
        Face::Vm => bytecode::run_source(ctx, "type_hierarchy.zio", source),
    }
}

fn value(source: &str) -> Value {
    let mut result: Option<Value> = None;
    for face in FACES {
        let ctx = context();
        let val = run(face, &ctx, source)
            .unwrap_or_else(|error| panic!("{face:?}: {source} failed: {error}"));
        match &result {
            None => result = Some(val),
            Some(first) => {
                face_support::assert_same_observation(first, &val, &format!("{face:?}: {source}"))
            }
        }
    }
    result.expect("at least one face")
}

fn error(source: &str) -> String {
    let mut message = String::new();
    for (index, face) in FACES.iter().enumerate() {
        let ctx = context();
        let err = run(*face, &ctx, source)
            .err()
            .unwrap_or_else(|| panic!("{face:?}: {source} unexpectedly succeeded"));
        if index == 0 {
            message = err.to_string();
        }
    }
    message
}

fn kw(name: &str) -> Value {
    Value::Keyword(name.to_string())
}

// ── 1. 类型判定唯一入口 `is-a` ────────────────────────────────────────

#[test]
fn is_a_checks_class_identity_c3_inheritance_and_builtin_types() {
    let v = value(
        "(defclass O () ())\n\
         (defclass A (O) ())\n\
         (defclass B (O) ())\n\
         (defclass C (A B) ())\n\
         (defclass Unrelated () ())\n\
         (def c (make-instance 'C))\n\
         [(is-a c 'C)\n\
          (is-a c C)\n\
          (is-a c 'A)\n\
          (is-a c A)\n\
          (is-a c 'B)\n\
          (is-a c 'O)\n\
          (is-a c (class-of c))\n\
          (is-a c 'Unrelated)\n\
          (is-a c Unrelated)\n\
          (is-a 42 'Integer)\n\
          (is-a 42 'TObject)\n\
          (is-a 42 'String)\n\
          (is-a \"hi\" 'String)\n\
          (is-a \"hi\" 'TObject)\n\
          (is-a nil 'Nil)\n\
          (is-a nil 'TObject)]",
    );
    let Value::Vector(items) = &v else {
        panic!("expected vector, got {v:?}");
    };
    let expected = [
        true, true, true, true, true, true, true, false, false, true, true, false, true, true,
        true, true,
    ];
    let actual: Vec<bool> = items
        .iter()
        .map(|item| match item {
            Value::Boolean(b) => *b,
            other => panic!("is-a must return Boolean, got {other:?}"),
        })
        .collect();
    assert_eq!(actual, expected);

    // Invalid second argument must fail with type-error.
    let err = error("(is-a 42 123)");
    assert!(
        err.contains("type error"),
        "non-class/non-symbol target must be a type error: {err}"
    );
}

// ── 2 & 3. 槽协议五态读取与 UninitializedBinding ──────────────────────

#[test]
fn slot_five_states_distinguish_missing_unbound_nil_and_tier1_unreached() {
    // State 1: missing slot -> `slot not found`
    let missing_err = error(
        "(defclass Box () ((x :initarg :x)))\n\
         (def b (make-instance 'Box :x 1))\n\
         (slot-value b :missing)",
    );
    assert!(
        missing_err.contains("slot not found: missing"),
        "missing slot must report slot not found: {missing_err}"
    );

    // State 2 & Contract item 3: unbound slot -> UninitializedBinding (NOT nil),
    // retaining both definition site and read site across all 3 faces, and
    // catchable under `uninitialized-binding`.
    for face in FACES {
        let ctx = context();
        let err = run(
            face,
            &ctx,
            "(defclass Box () ((x :initarg :x)))\n\
             (def b (make-instance 'Box))\n\
             (slot-value b :x)",
        )
        .expect_err("reading an unbound slot must return UninitializedBinding");
        match err {
            EvalError::UninitializedBinding {
                name,
                definition_site,
                span,
            } => {
                assert_eq!(name, "x", "{face:?}");
                assert!(
                    definition_site.is_some(),
                    "{face:?}: definition_site must be retained"
                );
                assert!(span.span.is_some(), "{face:?}: read span must be retained");
            }
            other => panic!("{face:?}: expected UninitializedBinding, got {other:?}"),
        }
    }

    let caught = value(
        "(defclass Box () ((x :initarg :x)))\n\
         (def b (make-instance 'Box))\n\
         (try (slot-value b :x)\n\
              (catch uninitialized-binding e (get e :type)))",
    );
    assert_eq!(
        caught,
        Value::String("uninitialized-binding".into()),
        "unbound slot must be catchable as uninitialized-binding"
    );

    // State 3: explicit `nil` (via :initarg or :initform nil) -> returns nil (distinct from unbound)
    let nil_val = value(
        "(defclass Box () ((x :initarg :x) (y :initarg :y :initform nil)))\n\
         (def b1 (make-instance 'Box :x nil))\n\
         [(slot-value b1 :x) (slot-value b1 :y)]",
    );
    let Value::Vector(items) = &nil_val else {
        panic!("expected vector, got {nil_val:?}");
    };
    assert_eq!(items.iter().next(), Some(&Value::Nil));
    assert_eq!(items.iter().nth(1), Some(&Value::Nil));

    // State 4 (read-only): carrier not yet reached in Tier1 — no slot write primitive exists.
    let no_write = error(
        "(defclass Box () ((x :initarg :x)))\n\
         (def b (make-instance 'Box :x 1))\n\
         (set-slot-value b :x 2)",
    );
    assert!(
        no_write.contains("undefined function") || no_write.contains("symbol not found"),
        "Tier1 read-only carrier is absent: {no_write}"
    );

    // State 5 (denied): carrier not yet reached in Tier1 — empty CapabilitySet does not deny slot reads.
    let session = Session::new(CapabilitySet::empty(), SessionDefaults::default());
    let res = session.eval(
        "denied_carrier.zio",
        "(defclass Box () ((x :initarg :x)))\n\
         (def b (make-instance 'Box :x 99))\n\
         (slot-value b :x)",
    );
    assert!(res.error.is_none(), "unexpected error: {:?}", res.error);
    assert_eq!(res.value, Some(Value::Integer(99)));
}

// ── 4. `:initform` 求值时机与构造原子性 ───────────────────────────────

#[test]
fn initform_evaluates_at_make_instance_time_and_failure_aborts_construction() {
    // Must NOT evaluate at `defclass` definition time; evaluates on each `make-instance`.
    let v = value(
        "(def log (make-cell 0))\n\
         (defclass Item ()\n\
           ((id :initarg :id :initform (do (cell-set! log (+ (cell-get log) 1)) (cell-get log)))))\n\
         (def after-def (cell-get log))\n\
         (def a (make-instance 'Item))\n\
         (def b (make-instance 'Item))\n\
         (def c (make-instance 'Item :id 99))\n\
         [after-def (slot-value a :id) (slot-value b :id) (slot-value c :id) (cell-get log)]",
    );
    let Value::Vector(items) = &v else {
        panic!("expected vector, got {v:?}");
    };
    let nums: Vec<i64> = items
        .iter()
        .map(|x| match x {
            Value::Integer(n) => *n,
            other => panic!("expected integer, got {other:?}"),
        })
        .collect();
    assert_eq!(
        nums,
        vec![0, 1, 2, 99, 2],
        "defclass does not evaluate initform; make-instance evaluates once per missing initarg"
    );

    // A failing initform succeeds at `defclass` time and aborts `make-instance` cleanly.
    let v2 = value(
        "(def holder (make-cell :unchanged))\n\
         (defclass Bomb ()\n\
           ((ok :initarg :ok :initform 1)\n\
            (bad :initform (error! \"initform-boom\"))))\n\
         (def res (try (do (cell-set! holder (make-instance 'Bomb)) :ok)\n\
                       (catch any e :failed)))\n\
         [res (cell-get holder)]",
    );
    let Value::Vector(items) = &v2 else {
        panic!("expected vector, got {v2:?}");
    };
    assert_eq!(items.iter().next(), Some(&kw("failed")));
    assert_eq!(
        items.iter().nth(1),
        Some(&kw("unchanged")),
        "failing initform must abort without producing a half-initialized instance"
    );
}

// ── 5. `:initarg` 优先级、重复后者覆盖、未知拒绝 ──────────────────────

#[test]
fn initarg_overrides_initform_last_wins_on_duplicates_and_rejects_unknown() {
    let v = value(
        "(defclass Base () ((b :initarg :b :initform 10)))\n\
         (defclass Point (Base)\n\
           ((x :initarg :x :initform 100)\n\
            (y :initarg :y :initform 200)))\n\
         (def p (make-instance 'Point :x 1 :x 2 :y nil :b 42))\n\
         [(slot-value p :x) (slot-value p :y) (slot-value p :b)]",
    );
    let Value::Vector(items) = &v else {
        panic!("expected vector, got {v:?}");
    };
    assert_eq!(items.iter().next(), Some(&Value::Integer(2)));
    assert_eq!(items.iter().nth(1), Some(&Value::Nil));
    assert_eq!(items.iter().nth(2), Some(&Value::Integer(42)));

    let err = error(
        "(defclass Point () ((x :initarg :x)))\n\
         (make-instance 'Point :bogus 1)",
    );
    assert!(
        err.contains("unknown initarg") && err.contains("bogus"),
        "unknown initarg must be rejected with a typed error: {err}"
    );
}

// ── 6. 条件分支返回不同类型合法 + 按实际类动态分派 ────────────────────

#[test]
fn conditional_branches_may_return_different_types_and_dispatch_by_runtime_class() {
    let v = value(
        "(defclass Dog () ())\n\
         (defclass Cat () ())\n\
         (defgeneric speak (x))\n\
         (defmethod speak ((x Dog)) :woof)\n\
         (defmethod speak ((x Cat)) :meow)\n\
         (defmethod speak ((x Integer)) :int)\n\
         (defmethod speak ((x String)) :str)\n\
         (defn choose-animal [flag]\n\
           (if flag (make-instance 'Dog) (make-instance 'Cat)))\n\
         (defn choose-scalar [flag]\n\
           (if flag 7 \"seven\"))\n\
         [(speak (choose-animal true))\n\
          (speak (choose-animal false))\n\
          (speak (choose-scalar true))\n\
          (speak (choose-scalar false))\n\
          (is-a (choose-animal true) 'Dog)\n\
          (is-a (choose-scalar false) 'String)]",
    );
    let Value::Vector(items) = &v else {
        panic!("expected vector, got {v:?}");
    };
    assert_eq!(items.iter().next(), Some(&kw("woof")));
    assert_eq!(items.iter().nth(1), Some(&kw("meow")));
    assert_eq!(items.iter().nth(2), Some(&kw("int")));
    assert_eq!(items.iter().nth(3), Some(&kw("str")));
    assert_eq!(items.iter().nth(4), Some(&Value::Boolean(true)));
    assert_eq!(items.iter().nth(5), Some(&Value::Boolean(true)));
}

// ── 7. `update-class` 重定义后 `is-a` 按提交后版本判定 ────────────────

#[test]
fn is_a_evaluates_against_committed_revision_after_update_class() {
    let v = value(
        "(defclass Base () ())\n\
         (defclass Extra () ())\n\
         (defclass Widget () ((pos :initarg :pos)))\n\
         (def old (make-instance 'Widget :pos 1))\n\
         (def before-base (is-a old 'Base))\n\
         (update-class Widget (Base) ((label :initarg :label))\n\
           {:pos (fn (old) nil) :label (fn (old) (get old :pos))})\n\
         (def after-base-sym (is-a old 'Base))\n\
         (def after-base-obj (is-a old Base))\n\
         (def after-widget (is-a old 'Widget))\n\
         (update-class Widget (Extra) ((label :initarg :label)) nil)\n\
         (def dropped-base (is-a old 'Base))\n\
         (def gained-extra (is-a old 'Extra))\n\
         [before-base after-base-sym after-base-obj after-widget dropped-base gained-extra]",
    );
    let Value::Vector(items) = &v else {
        panic!("expected vector, got {v:?}");
    };
    let actual: Vec<bool> = items
        .iter()
        .map(|item| match item {
            Value::Boolean(b) => *b,
            other => panic!("expected Boolean, got {other:?}"),
        })
        .collect();
    assert_eq!(actual, vec![false, true, true, true, false, true]);
}

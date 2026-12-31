//! ADR-093 Stage 1 (L1) contract: the macro surface in `core.zio`
//! (`deftype` / `the` / the algebra combinators `Or` `?` `And` `Not`
//! `OneOf` `Vector` `List` `Set` `Map` `Tuple` `MapShape` `Fn` `Where`)
//! over the first-class descriptor natives, the unified judgment
//! primitives (`type?` / `check-type`), and the `the` assertion — across
//! AST, Meta, and VM faces, plus a real ZOS image roundtrip of
//! descriptors and their captured predicates.
//!
//! Pinned semantics (decided for Stage 1, per the ADR-093 §2 text and the
//! main-agent ruling):
//! * Every type form is an ordinary macro over `types-make` /
//!   `types-named` / `check-type` — zero new core special forms
//!   (ADR-093 铁律 1).
//! * Type descriptors are first-class ZOS objects (instances of the builtin
//!   `Type` class); quoted type forms (symbols and combinator lists) are
//!   the literal syntax the judgment primitives interpret.
//! * Macro leaf positions are quoted (resolved through the environment at
//!   judgment time); the `Where` predicate position and the `MapShape`
//!   shape map are literal positions.
//! * Leaf comparison uses the ACTUAL value variant mapping
//!   (`value_class_name`: BigInt ∈ Integer, Rational/Complex/Float distinct).
//! * MapShape allows extra keys; a key may be absent only when its declared
//!   type is an optional (`(? T)`).
//! * `Where` predicates are called with one argument, pass on any non-nil,
//!   and a predicate that returns nil/false is a type mismatch; a predicate
//!   that RAISES propagates its own runtime error category (budget,
//!   cancellation, permission — never swallowed into `type-error`).
//! * `Fn` descriptors Stage 1 verify callable-ness (signatures deep-check
//!   only when L2 evidence machinery exists); `:effects` are stored, not
//!   consumed.
//! * `the` asserts (always, Stage 1 — safety gating is L2), preserves the
//!   value, and evaluates its expression exactly once.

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
        Face::Ast => bootstrap::eval_source(ctx, "type_algebra.zio", source),
        Face::Meta => interpreter::eval_source(ctx, "type_algebra.zio", source),
        Face::Vm => bytecode::run_source(ctx, "type_algebra.zio", source),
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

fn booleans(items: &[bool]) -> Value {
    Value::Vector(std::sync::Arc::new(
        items.iter().map(|b| Value::Boolean(*b)).collect(),
    ))
}

fn vector_of(items: impl IntoIterator<Item = Value>) -> Value {
    Value::Vector(std::sync::Arc::new(items.into_iter().collect()))
}

// ── 1. 叶子判定按实际 Value 变体 ──────────────────────────────────────

#[test]
fn type_q_leaf_matrix_follows_actual_value_variants() {
    let v = value(
        "(vector (type? 1 'Integer)\
        \n         (type? 99999999999999999999 'Integer)\
        \n         (type? 1 'Float)\
        \n         (type? 1.5 'Float)\
        \n         (type? (/ 1 3) 'Rational)\
        \n         (type? \"x\" 'String)\
        \n         (type? nil 'Nil)\
        \n         (type? :k 'Keyword)\
        \n         (type? 'a 'Symbol)\
        \n         (type? [1 2] 'Vector)\
        \n         (type? (list 1 2) 'List)\
        \n         (type? {:a 1} 'Map)\
        \n         (type? #(1 2) 'Set)\
        \n         (type? true 'Boolean)\
        \n         (type? (fn (x) x) 'Function))",
    );
    assert_eq!(
        v,
        booleans(&[
            true, true, false, true, true, true, true, true, true, true, true, true, true, true,
            true
        ])
    );
}

#[test]
fn is_a_stays_the_nominal_entry_point_alongside_type_q() {
    // ADR-093 §2: `is-a` remains the nominal-class entry; `type?` is the
    // descriptor entry. Both agree on leaf class names.
    let v = value(
        "(vector (is-a 42 'Integer) (type? 42 'Integer) (is-a 42 'String) (type? 42 'String))",
    );
    assert_eq!(v, booleans(&[true, true, false, false]));
}

// ── 2. check-type 断言与 type-error 类别 ─────────────────────────────

#[test]
fn check_type_returns_the_value_on_success() {
    assert_eq!(value("(check-type 42 'Integer)"), Value::Integer(42));
    assert_eq!(
        value("(check-type [1 2] (Vector Integer))"),
        vector_of([Value::Integer(1), Value::Integer(2)])
    );
}

#[test]
fn check_type_failure_is_a_catchable_type_error_naming_expected_and_got() {
    let message = error("(check-type \"x\" 'Integer)");
    assert!(message.contains("Integer"), "message: {message}");
    assert!(message.contains("String"), "message: {message}");

    let caught = value("(try (check-type \"x\" 'Integer) (catch type-error e (get e :type)))");
    assert_eq!(caught, Value::String("type-error".into()));

    // The error object carries the declared type and the offending class.
    // The AST and VM faces bind the shared error object (zos_forms.rs);
    // the meta face's self-hosted catch builds its own map in
    // evaluator.zio, so the field surface is asserted where it exists.
    for face in [Face::Ast, Face::Vm] {
        let ctx = context();
        let fields = run(
            face,
            &ctx,
            "(try (check-type \"x\" 'Integer) (catch type-error e (vector (get e :expected) (get e :got))))",
        )
        .expect("typed error object fields");
        let Value::Vector(parts) = &fields else {
            panic!("expected a vector of fields, got {fields:?}");
        };
        assert!(
            parts.iter().any(|p| p.to_string().contains("Integer")),
            "expected must mention the declared type: {parts:?}"
        );
        assert!(
            parts.iter().any(|p| p.to_string().contains("String")),
            "got must mention the offending class: {parts:?}"
        );
    }
}

#[test]
fn type_q_rejects_an_unresolvable_leaf_name_as_a_typed_error() {
    let message = error("(type? 1 'NoSuchType)");
    assert!(message.contains("NoSuchType"), "message: {message}");
    let caught = value("(try (type? 1 'NoSuchType) (catch type-error e (get e :type)))");
    assert_eq!(caught, Value::String("type-error".into()));
}

// ── 3. 代数组合子（宏表面，叶子引用） ────────────────────────────────

#[test]
fn union_optional_and_enumeration_combinators() {
    let v = value(
        "(vector (type? 3 (Or Integer String))\
        \n         (type? 3.5 (Or Integer String))\
        \n         (type? nil (? Integer))\
        \n         (type? 5 (? Integer))\
        \n         (type? \"x\" (? Integer))\
        \n         (type? :read (OneOf :read :write :append))\
        \n         (type? :exec (OneOf :read :write))\
        \n         (type? 5 (Not String))\
        \n         (type? \"x\" (Not String)))",
    );
    assert_eq!(
        v,
        booleans(&[true, false, true, true, false, true, false, true, false])
    );
}

#[test]
fn intersection_and_refinement_combinators() {
    let v = value(
        "(vector (type? 5 (And Integer (Where Integer (fn (n) (> n 0)))))\
        \n         (type? -1 (And Integer (Where Integer (fn (n) (> n 0)))))\
        \n         (type? \"x\" (And Integer (Where Integer (fn (n) (> n 0))))))",
    );
    assert_eq!(v, booleans(&[true, false, false]));
}

#[test]
fn parameterized_container_combinators() {
    let v = value(
        "(vector (type? [1 2 3] (Vector Integer))\
        \n         (type? [1 \"a\"] (Vector Integer))\
        \n         (type? [] (Vector Integer))\
        \n         (type? (list 1 2) (List Integer))\
        \n         (type? (list 1 \"a\") (List Integer))\
        \n         (type? #(1 2) (Set Integer))\
        \n         (type? {:a 1 :b 2} (Map Keyword Integer))\
        \n         (type? {:a 1 :b \"x\"} (Map Keyword Integer)))",
    );
    assert_eq!(
        v,
        booleans(&[true, false, true, true, false, true, true, false])
    );
}

#[test]
fn tuple_and_map_shape_combinators() {
    let v = value(
        "(vector (type? (list 1 \"a\") (Tuple Integer String))\
        \n         (type? (list 1) (Tuple Integer String))\
        \n         (type? [1 \"a\"] (Tuple Integer String))\
        \n         (type? {:host \"h\" :port 80 :tls true} (MapShape {:host String :port Integer :tls (? Boolean)}))\
        \n         (type? {:host \"h\" :port 80} (MapShape {:host String :port Integer :tls (? Boolean)}))\
        \n         (type? {:host \"h\"} (MapShape {:host String :port Integer :tls (? Boolean)}))\
        \n         (type? {:port 80} (MapShape {:host String :port Integer :tls (? Boolean)}))\
        \n         (type? {:host \"h\" :port 80 :extra 1} (MapShape {:host String :port Integer :tls (? Boolean)})))",
    );
    // Tuple matches only a proper LIST with the exact arity.
    assert_eq!(
        v,
        booleans(&[true, false, false, true, true, false, false, true])
    );
}

#[test]
fn fn_descriptors_stage_1_verify_callable_evidence_only() {
    let v = value(
        "(vector (type? (fn (x) x) (Fn (Integer) Boolean))\
        \n         (type? (fn (x y) x) (Fn (Integer) Boolean))\
        \n         (type? 5 (Fn (Integer) Boolean))\
        \n         (type? \"s\" (Fn (Integer) Boolean)))",
    );
    assert_eq!(v, booleans(&[true, false, false, false]));
}

#[test]
fn quoted_type_forms_judge_like_the_macro_surface() {
    // `type?` / `check-type` also accept the quoted literal syntax of a
    // type — the same combinator names the macros carry, judged through
    // the shared kernel.
    let v = value(
        "(vector (type? 3 '(Or Integer String))\
        \n         (type? [1 2] '(Vector Integer))\
        \n         (type? nil '(? Integer))\
        \n         (type? :read '(OneOf :read :write)))",
    );
    assert_eq!(v, booleans(&[true, true, true, true]));

    let message = error("(check-type \"x\" '(Or Integer Symbol))");
    assert!(message.contains("(or"), "message: {message}");
}

// ── 4. Where 谓词的求值纪律 ──────────────────────────────────────────

#[test]
fn where_predicate_false_is_a_mismatch_but_its_errors_keep_their_own_type() {
    // nil/false from the predicate is an ordinary mismatch.
    let message = error("(check-type 5 (Where Integer (fn (n) nil)))");
    assert!(message.contains("Integer"), "message: {message}");

    // A predicate that RAISES propagates its own error category — the
    // runtime error family (budget/cancel/permission) is never swallowed
    // into type-error (main-agent ruling on ADR-093 §4.4). The rendered
    // span of a judgment-time form differs per face, so each face is
    // checked for the raise without pinning its column.
    for face in FACES {
        let ctx = context();
        let caught = run(
            face,
            &ctx,
            "(try (check-type 5 (Where Integer (fn (n) (error \"boom\"))))\
            \n       (catch type-error e :wrongly-typed)\
            \n       (catch any e (get e :message)))",
        )
        .expect("the predicate's own error propagates");
        assert!(caught.to_string().contains("boom"), "{face:?}: {caught}");
    }
}

// ── 5. deftype 具名类型与定义处捕获 ──────────────────────────────────

const PORT_DEF: &str = "(deftype Port (Where Integer (fn (n) (and (>= n 1) (<= n 65535)))))\n";

#[test]
fn deftype_names_a_first_class_type_object() {
    let v = value(&format!(
        "{PORT_DEF}\
        \n(vector (type? 80 'Port) (type? 0 'Port) (type? 70000 'Port) (type? \"80\" 'Port)\
        \n         (type-kind Port) (class-name (class-of Port)))"
    ));
    let Value::Vector(parts) = &v else {
        panic!("expected a vector, got {v:?}");
    };
    let expected = booleans(&[true, false, false, false]);
    assert_eq!(
        Value::Vector(std::sync::Arc::new((**parts).clone().take(4))),
        expected
    );
    assert_eq!(parts[4], Value::Keyword("named".into()));
    assert_eq!(parts[5], Value::Symbol("Type".into()));
}

#[test]
fn deftype_name_composes_inside_combinators() {
    let v = value(&format!(
        "{PORT_DEF}\
        \n(vector (type? [80 443] (Vector Port))\
        \n         (type? [80 0] (Vector Port))\
        \n         (type? {{:port 80}} (MapShape {{:port Port}})))"
    ));
    assert_eq!(v, booleans(&[true, false, true]));
}

#[test]
fn check_type_against_a_named_type_names_it_in_the_error() {
    let message = error(&format!("{PORT_DEF}(check-type 0 'Port)"));
    assert!(message.contains("Port"), "message: {message}");
}

// ── 6. the 断言 ──────────────────────────────────────────────────────

#[test]
fn the_asserts_and_preserves_the_value() {
    assert_eq!(value("(the Integer 5)"), Value::Integer(5));
    assert_eq!(
        value("(the (Vector Integer) [1 2 3])"),
        vector_of([Value::Integer(1), Value::Integer(2), Value::Integer(3)])
    );
    assert_eq!(
        value(&format!("{PORT_DEF}(the Port 80)")),
        Value::Integer(80)
    );

    let message = error("(the Integer \"x\")");
    assert!(message.contains("Integer"), "message: {message}");
    assert!(message.contains("String"), "message: {message}");

    let caught = value("(try (the Integer \"x\") (catch type-error e (get e :type)))");
    assert_eq!(caught, Value::String("type-error".into()));
}

#[test]
fn the_evaluates_its_expression_exactly_once() {
    let v = value(
        "(def evals 0)\
        \n(def result (the Integer (do (set! evals (+ evals 1)) 42)))\
        \n(vector result evals)",
    );
    assert_eq!(v, vector_of([Value::Integer(42), Value::Integer(1)]));
}

// ── 7. 描述符反射与 image 往返 ───────────────────────────────────────

#[test]
fn descriptors_expose_kind_and_parts_for_reflection() {
    let v = value(
        "(vector (type-kind (Or Integer String))\
        \n         (type-kind (Vector Integer))\
        \n         (type-parts (OneOf :read :write)))",
    );
    assert_eq!(
        v,
        vector_of([
            Value::Keyword("or".into()),
            Value::Keyword("vector".into()),
            vector_of([
                Value::Keyword("read".into()),
                Value::Keyword("write".into())
            ])
        ])
    );
}

#[test]
fn deftype_captures_a_named_predicate_at_the_definition_site() {
    // The predicate position is an ordinary value expression (strict
    // Lisp-2): a bare name reads the VALUE slot, `#'name` the function
    // slot. The captured CALLABLE is stored at the definition site, so a
    // later rebinding cannot change what the type means.
    let v = value(
        "(def ok? (fn (n) (> n 0)))\
        \n(defun nonneg-fn? (n) (>= n 0))\
        \n(deftype Pos (Where Integer ok?))\
        \n(deftype NonNeg (Where Integer #'nonneg-fn?))\
        \n(def ok? (fn (n) true))\
        \n(vector (type? 5 'Pos) (type? -1 'Pos) (type? 0 'NonNeg) (type? -1 'NonNeg))",
    );
    assert_eq!(v, booleans(&[true, false, true, false]));

    // A bare function-slot-only name is a typed refusal hinting #'.
    let message = error("(defun f? (n) true)(deftype Bad (Where Integer f?))");
    assert!(message.contains("#'f?"), "message: {message}");
}

#[test]
fn where_predicate_names_follow_strict_lisp_2() {
    // Same name in BOTH slots: the value binding (false) and the
    // function binding (true) must not double for each other, on the
    // direct form, the nested `the`, the quoted literal, and a deftype.
    let v = value(
        "(def p (fn (n) false))\
        \n(defun p (n) true)\
        \n(deftype QP (Where Integer p))\
        \n(deftype QF (Where Integer #'p))\
        \n(vector (type? 5 (Where Integer p))\
        \n        (type? 5 (Where Integer #'p))\
        \n        (the (Where Integer #'p) 5)\
        \n        (type? 5 '(Where Integer p))\
        \n        (type? 5 '(Where Integer #'p))\
        \n        (type? 5 'QP)\
        \n        (type? 5 'QF))",
    );
    let Value::Vector(parts) = &v else {
        panic!("expected a vector, got {v:?}");
    };
    assert_eq!(parts[0], Value::Boolean(false));
    assert_eq!(parts[1], Value::Boolean(true));
    assert_eq!(parts[2], Value::Integer(5));
    assert_eq!(parts[3], Value::Boolean(false));
    assert_eq!(parts[4], Value::Boolean(true));
    assert_eq!(parts[5], Value::Boolean(false));
    assert_eq!(parts[6], Value::Boolean(true));
}

#[test]
fn fn_keys_live_inside_the_argument_list_and_effects_follow_the_return_type() {
    // ADR-093 §2.3: `&key` inside the argument list (key arguments are
    // never positional), `:effects (E…)` after the return type. The
    // provable arity is the POSITIONAL count only, on both faces of a
    // signature — the descriptor object and the quoted form.
    let v = value(
        "(vector (type? (fn (s p) s) (Fn (String Port &key (:timeout-ms (? Integer))) String))\
        \n         (type? (fn (s p &key (t 3)) s) (Fn (String Port &key (:timeout-ms (? Integer))) String))\
        \n         (type? (fn (s p q) s) (Fn (String Port &key (:timeout-ms (? Integer))) String))\
        \n         (type? (fn (s p) s) '(Fn (String Port &key (:timeout-ms (? Integer))) String))\
        \n         (type? (fn (x) x) (Fn (Integer) Boolean)))",
    );
    assert_eq!(v, booleans(&[true, true, false, true, true]));
}

#[test]
fn fn_signature_reflects_the_canonical_shape() {
    // The L2 checker's input surface: positional args, the return type,
    // the &key table, and the declared (closed) or absent (open) effects.
    let v = value(
        "(let ((sig (fn-signature (Fn (String Port &key (:timeout-ms (? Integer))) String :effects (NetEffect StreamEffect)))))\n  (vector (count (get sig :args))\
        \n          (get sig :ret)\
        \n          (get sig :closed)\
        \n          (count (get sig :keys))\
        \n          (count (get sig :effects))))",
    );
    assert_eq!(
        v,
        vector_of([
            Value::Integer(2),
            Value::Symbol("String".into()),
            Value::Boolean(true),
            Value::Integer(1),
            Value::Integer(2),
        ])
    );

    // An open signature: no :effects clause, empty effect vector, and
    // the quoted form reflects like the descriptor object.
    let v = value(
        "(let ((sig (fn-signature '(Fn (Integer) Boolean))))\n  (vector (count (get sig :args)) (get sig :closed) (count (get sig :effects))))",
    );
    assert_eq!(
        v,
        vector_of([Value::Integer(1), Value::Boolean(false), Value::Integer(0)])
    );
}

#[test]
fn deftype_predicates_and_descriptors_survive_a_real_image_roundtrip() {
    let ctx1 = context();
    let root = bootstrap::eval_source(
        &ctx1,
        "type_image.zio",
        &format!("{PORT_DEF}{{:port Port :desc (Vector Port)}}"),
    )
    .expect("build descriptors");
    let image =
        zio_core::image::save::save_image(&ctx1, &[root], &zio_core::image::ImageLimits::default())
            .expect("save image");

    let ctx2 = context();
    let restored = zio_core::image::restore::restore_image(
        &ctx2,
        &image,
        &zio_core::image::ImageLimits::default(),
    )
    .expect("restore image");
    let Value::Map(entries) = &restored[0] else {
        panic!("expected the root map");
    };
    let port = entries
        .get(&Value::Keyword("port".into()))
        .cloned()
        .expect(":port root");
    let desc = entries
        .get(&Value::Keyword("desc".into()))
        .cloned()
        .expect(":desc root");
    ctx2.env.set("Port".into(), port);
    ctx2.env.set("desc".into(), desc);

    let v = bootstrap::eval_source(
        &ctx2,
        "after.zio",
        "(vector (type? 80 Port) (type? 0 Port) (type? [80 443] desc) (type? [80 0] desc))",
    )
    .expect("post-restore judgment");
    assert_eq!(v, booleans(&[true, false, true, false]));

    // The captured predicate still runs: the mismatch names Port.
    let err = bootstrap::eval_source(&ctx2, "after2.zio", "(check-type 0 Port)")
        .err()
        .expect("mismatch after restore");
    assert!(err.to_string().contains("Port"), "message: {err}");
}

#[test]
fn persistent_container_witness_cache_hits_o1_for_immutable_containers() {
    use zio_core::builtins::types::{reset_type_witness_cache_stats, type_witness_cache_stats};

    let ctx = context();
    reset_type_witness_cache_stats();

    let res = bootstrap::eval_source(
        &ctx,
        "witness_hit.zio",
        r#"
        (def big-vec [1 2 3 4 5 6 7 8 9 10])
        (def big-map {:a "x" :b "y" :c "z"})
        (def big-set (set 1 2 3 4 5))
        (def big-list '(1 2 3 4))
        (def bad-vec [1 "oops" 3])
        (vector
          (type? big-vec '(Vector Integer))
          (type? big-vec '(Vector Integer))
          (type? big-vec '(Vector Integer))
          (type? big-map '(Map Keyword String))
          (type? big-map '(Map Keyword String))
          (type? big-set '(Set Integer))
          (type? big-set '(Set Integer))
          (type? big-list '(List Integer))
          (type? big-list '(List Integer))
          (type? bad-vec '(Vector Integer))
          (type? bad-vec '(Vector Integer)))
        "#,
    )
    .expect("witness cache checks");

    assert_eq!(
        res,
        booleans(&[
            true, true, true, true, true, true, true, true, true, false, false
        ])
    );
    let (hits, misses) = type_witness_cache_stats();
    assert!(
        hits >= 6,
        "expected >= 6 O(1) witness cache hits across repeated container checks, got hits={hits} misses={misses}"
    );
    assert!(
        misses >= 5,
        "expected >= 5 initial misses for distinct containers, got hits={hits} misses={misses}"
    );
}

#[test]
fn persistent_container_witness_cache_invalidates_on_class_protocol_and_deftype_epoch() {
    use zio_core::builtins::types::{
        reset_type_witness_cache_stats, type_witness_cache_stats, type_witness_epoch,
    };

    let ctx = context();
    reset_type_witness_cache_stats();

    // 1. change-class on an instance stored inside a Vector invalidates the Vector witness.
    let e0 = type_witness_epoch();
    let res = bootstrap::eval_source(
        &ctx,
        "witness_invalidation.zio",
        r#"
        (defclass Alpha () ((x :initform 1)))
        (defclass Beta () ((x :initform 2)))
        (def a (make-instance Alpha))
        (def v [a])
        (def before1 (type? v (Vector Alpha)))
        (def before2 (type? v (Vector Alpha)))
        (change-class a Beta)
        (def after-alpha (type? v (Vector Alpha)))
        (def after-beta (type? v (Vector Beta)))
        (vector before1 before2 after-alpha after-beta)
        "#,
    )
    .expect("change-class invalidation");
    assert_eq!(res, booleans(&[true, true, false, true]));
    let e1 = type_witness_epoch();
    assert!(
        e1 > e0,
        "defclass + change-class must advance witness epoch"
    );

    // 2. deftype redefinition advances epoch and never serves stale cached witnesses.
    let res2 = bootstrap::eval_source(
        &ctx,
        "witness_deftype.zio",
        r#"
        (deftype NumOrStr Integer)
        (def xs [1 2 3])
        (def first-check (type? xs '(Vector NumOrStr)))
        (deftype NumOrStr String)
        (def second-check (type? xs '(Vector NumOrStr)))
        (vector first-check second-check)
        "#,
    )
    .expect("deftype redefinition invalidation");
    assert_eq!(res2, booleans(&[true, false]));
    let e2 = type_witness_epoch();
    assert!(e2 > e1, "deftype redefinition must advance witness epoch");

    // 3. extend-protocol advances epoch.
    let _ = bootstrap::eval_source(
        &ctx,
        "witness_proto.zio",
        r#"
        (defprotocol P (p-op (self)))
        (extend-protocol P Beta (p-op (self) 1))
        "#,
    )
    .expect("extend-protocol");
    let e3 = type_witness_epoch();
    assert!(e3 > e2, "extend-protocol must advance witness epoch");

    let (hits, _misses) = type_witness_cache_stats();
    assert!(
        hits >= 1,
        "before2 should have hit the cache before change-class"
    );
}

#[test]
fn persistent_container_witness_cache_never_bypasses_where_predicates_or_lexical_shadowing() {
    let ctx = context();

    // Negative 1: Where predicates with side effects MUST execute on every check.
    let calls = bootstrap::eval_source(
        &ctx,
        "witness_where.zio",
        r#"
        (def calls 0)
        (def PosInt (Where Integer (fn (x) (set! calls (+ calls 1)) (> x 0))))
        (def xs [1 2 3])
        (type? xs (Vector PosInt))
        (type? xs (Vector PosInt))
        calls
        "#,
    )
    .expect("where predicate non-caching");
    assert_eq!(
        calls,
        Value::Integer(6),
        "Where predicate must run for all 3 items on both calls (never cached)"
    );

    // Negative 2: Rebinding a type alias via set! (without deftype epoch bump)
    // still resolves to a distinct canonical descriptor key and never collides.
    let shadow = bootstrap::eval_source(
        &ctx,
        "witness_shadow.zio",
        r#"
        (def xs [1 2 3])
        (def Alias (Or Integer))
        (def r1 (type? xs '(Vector Alias)))
        (set! Alias (Or String))
        (def r2 (type? xs '(Vector Alias)))
        (vector r1 r2)
        "#,
    )
    .expect("rebound type alias isolation");
    assert_eq!(shadow, booleans(&[true, false]));
}

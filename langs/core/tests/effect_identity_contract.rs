//! ADR-088 §2 instance-effect identity contract: the kernel
//! Effect/Condition/Error canonical roots, their readonly relations, and
//! the `(make-effect [name])` lexical-tag surface.
//!
//! Scope split: this file owns the class bootstrap/validation pieces
//! (root identity, redefinition refusals, label allocation). The
//! dispatch faces (instance `perform`, class-clause selection,
//! `handles-effect?` over instances) live in `effect_contract.rs` once
//! the engine selection helper lands.
//!
//! Identity, never names: the roots are checked against the bootstrap
//! registry by cell identity, so every test here also pins that a
//! same-name user binding cannot substitute for a root.

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::error::EvalError;
use zio_core::value::Value;
use zio_core::{CapabilitySet, Session, SessionDefaults};

fn bootstrap_eval(name: &str, src: &str) -> Result<Value, EvalError> {
    let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("language context");
    bootstrap::eval_source(&ctx, name, src)
}

fn session() -> Session {
    Session::new(CapabilitySet::empty(), SessionDefaults::default())
}

fn vm_eval(name: &str, src: &str) -> Result<Value, String> {
    let r = session().eval(name, src);
    match r.error {
        Some(error) => Err(format!("{error}")),
        None => Ok(r.value.expect("vm eval must produce a value")),
    }
}

fn vm_value(src: &str) -> Value {
    vm_eval("fx", src).unwrap_or_else(|e| panic!("vm: {e}"))
}

// ── 1. The canonical roots and their relations ──────────────────────────

fn assert_text(value: &Value, needle: &str) {
    let text = format!("{value:?}");
    assert!(text.contains(needle), "expected {needle:?} in {text}");
}

/// The roots are bound as class objects at bootstrap, related
/// `Error <: Condition <: Effect <: TObject` through the C3 chain.

#[test]
fn kernel_roots_bind_and_relate() {
    let value = vm_value("[(is-a Condition Effect) (is-a Error Condition) (is-a Error Effect)]");
    let text = format!("{value:?}");
    assert_eq!(text.matches("Boolean(true)").count(), 3, "{text}");
}

/// Every root is its own class: `(is-a X X)` holds for each, and the
/// relations do NOT run upwards (Effect is not a Condition).
#[test]
fn kernel_root_relations_are_not_reversible() {
    let value = vm_value(
        "[(is-a Effect Effect) (is-a Condition Condition) (is-a Error Error) \
         (is-a Effect Condition) (is-a Condition Error)]",
    );
    let text = format!("{value:?}");
    assert_eq!(text.matches("Boolean(true)").count(), 3, "{text}");
    assert_eq!(text.matches("Boolean(false)").count(), 2, "{text}");
}

/// The kernel roots resolve through the environment as the SAME class
/// objects dispatch sees: a made label is-a the bound `Effect` root.
#[test]
fn effect_instance_class_of_is_the_bound_root() {
    let value = vm_value("(is-a (make-effect :count) Effect)");
    assert!(matches!(value, Value::Boolean(true)), "{value:?}");
}

/// Business classes join the effect family by explicit inheritance, and
/// the join is C3: a diamond under `Effect` linearizes and stays
/// performable-family.
#[test]
fn business_classes_join_through_explicit_inheritance() {
    let value = vm_value(
        "(do (defclass Tx (Effect) ()) \
             (defclass Named (Effect) ()) \
             (defclass Sync (Tx Named) ()) \
             [(is-a (make-instance 'Sync) Effect) \
              (is-a (make-instance 'Sync) Condition) \
              (is-a (make-instance 'Tx) Effect)])",
    );
    let text = format!("{value:?}");
    assert_eq!(text.matches("Boolean(true)").count(), 2, "{text}");
    assert_eq!(text.matches("Boolean(false)").count(), 1, "{text}");
}

// ── 2. Readonly root relations ──────────────────────────────────────────

/// A redefinition transaction on a kernel root is refused, and the
/// refusal names the readonly-root rule.
#[test]
fn kernel_root_redefinition_is_refused() {
    for form in [
        "(defclass Effect () ())",
        "(defclass Condition (Effect) ())",
        "(defclass Condition (Error) ())",
        "(defclass Error (Condition) ())",
        "(defclass Error () ())",
    ] {
        let error = vm_eval("fx", form).unwrap_err();
        assert!(error.contains("readonly kernel root"), "{form}: {error}");
    }
}

/// The refusal is transactional: after a refused redefinition the root
/// still relates exactly as before.
#[test]
fn refused_root_redefinition_keeps_the_old_relations() {
    let error = vm_eval("fx", "(do (defclass Condition () ()) nil)").unwrap_err();
    assert!(error.contains("readonly kernel root"), "{error}");
    let value = vm_value("(is-a Condition Effect)");
    assert!(matches!(value, Value::Boolean(true)), "{value:?}");
}

/// `update-class` on a root is refused the same way.
#[test]
fn update_class_on_a_kernel_root_is_refused() {
    let error = vm_eval("fx", "(update-class Effect () () {})").unwrap_err();
    assert!(error.contains("readonly kernel root"), "{error}");
}

// ── 3. (make-effect [name]) — lexical labels ────────────────────────────

/// Every call allocates a fresh identity: two labels made with the same
/// diagnostic name are distinct (eq?/equal? both false), while keyword
/// and symbol ids of the same spelling stay independent of the labels
/// and of each other.
#[test]
fn make_effect_allocates_distinct_labels() {
    let value = vm_value(
        "(let* ((a (make-effect :count)) \
                (b (make-effect :count))) \
           [(eq? a b) (eq? a :count) (eq? b 'count) (eq? :count 'count)])",
    );
    let text = format!("{value:?}");
    assert!(!text.contains("Boolean(true)"), "{text}");
}

/// The name is diagnostics only and lands in the (readonly) `name` slot.
#[test]
fn make_effect_records_a_readonly_diagnostic_name() {
    let value = vm_value("(slot-value (make-effect :count) 'name)");
    assert!(
        matches!(&value, Value::Keyword(k) if k == "count"),
        "{value:?}"
    );
    let error = vm_eval("fx", "(set-slot! (make-effect :count) 'name :other)").unwrap_err();
    assert!(
        error.to_lowercase().contains("read-only") || error.to_lowercase().contains("readonly"),
        "{error}"
    );
}

/// A label's USER-FACING display names the kernel root and never the
/// diagnostic name; the Rust `Debug` of two distinct objects is NOT
/// pinned equal (identity numbers may differ) — the identity contract
/// itself is per-allocation distinctness, the name is diagnostics only
/// (ADR-088 §2).
#[test]
fn made_labels_display_equal_and_name_the_root() {
    let a = vm_value("(str (make-effect :count))");
    let b = vm_value("(str (make-effect :tally))");
    assert!(
        matches!(&a, Value::String(s) if s.contains("Effect")),
        "display names the kernel root: {a:?}"
    );
    assert_eq!(a, b, "labels display equally");
    assert!(
        !matches!(&a, Value::String(s) if s.contains("count")),
        "display never leaks the diagnostic name: {a:?}"
    );
    let distinct = vm_value("(eq? (make-effect :x) (make-effect :x))");
    assert_eq!(distinct, Value::Boolean(false), "{distinct:?}");
}

/// Arity and shape refusals at the allocation surface.
#[test]
fn make_effect_rejects_bad_shapes() {
    let arity = vm_eval("fx", "(make-effect :a :b)").unwrap_err();
    assert!(
        arity.contains("argument") || arity.contains("arity"),
        "{arity}"
    );
    let shape = vm_eval("fx", "(make-effect 5)").unwrap_err();
    assert!(shape.contains("make-effect name"), "{shape}");
}

/// The no-name form is legal and its name slot is unbound-free: reading
/// it yields nil (the label exists; the name is optional diagnostics).
#[test]
fn make_effect_without_a_name_is_legal() {
    let value = vm_value("(slot-value (make-effect) 'name)");
    assert!(matches!(value, Value::Nil), "{value:?}");
}

/// A fresh session bootstraps cleanly twice on one thread — each
/// session keeps its OWN env-owned roots, neither mutating the other's
/// — and the roots of the new session relate as before.
#[test]
fn repeated_bootstrap_on_one_thread_classifies_the_new_session_roots() {
    let first = vm_value("(is-a Error Condition)");
    assert!(matches!(first, Value::Boolean(true)), "{first:?}");
    let second = bootstrap_eval("fx", "(is-a Error Effect)").expect("second bootstrap");
    assert!(matches!(second, Value::Boolean(true)), "{second:?}");
}

// ── 4. Instance dispatch (ADR-088 §2 faces) ─────────────────────────────

/// An instance event dispatches on the inner prompt; within it the
/// exact kind (the instance itself) beats a class clause, and a class
/// clause beats `&else`. A REAL instance — a class under the root via
/// `make-instance` — delivers itself as the clause's sole argument.
#[test]
fn instance_perform_selects_exact_identity_then_class_then_else() {
    let value = vm_value(
        "(do (defclass Tick (Effect) ()) \
           (let ((op (make-instance 'Tick))) \
             (handle (perform op) \
               (op (e) :exact) \
               (Effect (e) :class) \
               (&else (o args) :else))))",
    );
    assert_text(&value, "exact");
    let value = vm_value(
        "(do (defclass Tick (Effect) ()) \
           (let ((op (make-instance 'Tick))) \
             (handle (perform op) \
               (Effect (e) :class) \
               (&else (o args) :else))))",
    );
    assert_text(&value, "class");
    let value = vm_value(
        "(do (defclass Tick (Effect) ()) \
           (let ((op (make-instance 'Tick))) \
             (handle (perform op) (&else (o args) :else))))",
    );
    assert_text(&value, "else");
}

/// A REAL instance event delivers the instance as the clause's sole
/// argument, and the clause can identify it.
#[test]
fn instance_clause_receives_the_instance_alone() {
    let value = vm_value(
        "(do (defclass Tally (Effect) ()) \
           (let ((op (make-instance 'Tally))) \
             (handle (perform op) \
               (Effect (e) [(eq? e op) (class-name e)]))))",
    );
    let text = format!("{value:?}");
    assert!(text.contains("Boolean(true)"), "{text}");
    assert!(text.contains("Tally"), "{text}");
}

/// A `make-effect` lexical label is an identity tag, not a real
/// instance: it matches its exact clause with the user payload as-is
/// (zero arguments included — the ADR-088 §3.1 manual shape), passes a
/// multi-argument payload to the clause parameters, and its `&else`
/// receives (op payload) untouched. Class clauses are for REAL
/// instances: a label matches none and falls to `&else`.
#[test]
fn lexical_label_matches_by_identity_and_passes_payload() {
    // Zero-arg exact clause — the manual example shape.
    let value = vm_value(
        "(let ((op (make-effect :x))) \
           (handle (perform op) (op () :zero)))",
    );
    assert_text(&value, "zero");
    // The user payload reaches the clause parameters untouched.
    let value = vm_value(
        "(let ((op (make-effect :x))) \
           (handle (perform op 3 4) (op (a b) (+ a b))))",
    );
    assert_text(&value, "7");
    // &else: the op and the payload list, 原样.
    let value = vm_value(
        "(let ((op (make-effect :x))) \
           (handle (perform op 5) (&else (o args) [(eq? o op) args])))",
    );
    let text = format!("{value:?}");
    assert!(text.contains("Boolean(true)"), "{text}");
    assert!(text.contains("5"), "{text}");
    // A class clause does not classify a label; &else speaks.
    let value = vm_value(
        "(let ((op (make-effect :x))) \
           (handle (perform op) (Effect (e) :class) (&else (o args) :else)))",
    );
    assert_text(&value, "else");
}

/// A REAL instance of the ROOT itself — `(make-instance Effect)` is a
/// legal construction (only the Type/Protocol kernels are banned) — is
/// NOT a label: the split is the minting mark, never the class
/// identity. A root instance hits the Effect class clause receiving
/// itself and refuses extra arguments, exactly like any real instance.
#[test]
fn root_instance_is_a_real_instance_not_a_label() {
    let value = vm_value(
        "(let ((op (make-instance 'Effect))) \
           (handle (perform op) (Effect (e) (eq? e op))))",
    );
    assert_eq!(value, Value::Boolean(true), "{value:?}");
    let value = vm_value(
        "(let ((op (make-instance 'Effect))) \
           (handle (perform op) (Effect (e) :class) (&else (o args) :else)))",
    );
    assert_text(&value, "class");
    let error = vm_eval("fx", "(perform (make-instance 'Effect) 1)").unwrap_err();
    assert!(error.contains("argument"), "{error}");
}

/// Subclass instances match a class clause through the C3 chain; among
/// several matching class clauses the FIRST WRITTEN wins (C3 never
/// reorders source clauses).
#[test]
fn instance_class_clauses_match_by_cpl_in_written_order() {
    let value = vm_value(
        "(do (defclass Base (Effect) ()) \
             (defclass Leaf (Base) ()) \
             (handle (perform (make-instance 'Leaf)) \
               (Leaf (e) :leaf) \
               (Base (e) :base)))",
    );
    assert_text(&value, "leaf");
    // Swapped written order: still the first written.
    let value = vm_value(
        "(do (defclass Base2 (Effect) ()) \
             (defclass Leaf2 (Base2) ()) \
             (handle (perform (make-instance 'Leaf2)) \
               (Base2 (e) :base) \
               (Leaf2 (e) :leaf)))",
    );
    assert_text(&value, "base");
}

/// An instance op falls to the inner prompt's &else before any outer
/// prompt's exact clause.
#[test]
fn instance_inner_else_outranks_outer_exact_clause() {
    let value = vm_value(
        "(let* ((op (make-effect :tick))) \
           (handle \
             (handle (perform op) (&else (o args) :inner-else)) \
             (Effect (e) :outer-class)))",
    );
    assert_text(&value, "inner-else");
}

/// A keyword payload perform keeps working beside the instance face,
/// and the two id kinds stay independent (a made label never matches a
/// keyword clause of the same spelling).
#[test]
fn keyword_payload_and_label_kinds_stay_independent() {
    let value = vm_value("(handle (perform :ask 7) (:ask (n) (* n 2)))");
    assert_text(&value, "14");
    let value = vm_value(
        "(handle (perform (make-effect :count)) \
           (:count () :keyword-clause) \
           (&else (o args) :fell-through))",
    );
    assert_text(&value, "fell-through");
}

/// Instance perform takes NO payload: extra arguments are an arity
/// refusal; non-effect values (including class objects and business
/// instances) are the typed invalid-effect-id refusal.
#[test]
fn instance_perform_arity_and_type_refusals() {
    let arity = vm_eval(
        "fx",
        "(do (defclass Rich (Effect) ()) (perform (make-instance 'Rich) 1))",
    )
    .unwrap_err();
    assert!(arity.contains("argument"), "{arity}");
    let class_object = vm_eval("fx", "(perform Effect)").unwrap_err();
    assert!(class_object.contains("invalid-effect-id"), "{class_object}");
    let business = vm_eval(
        "fx",
        "(do (defclass Plain () ()) (perform (make-instance 'Plain)))",
    )
    .unwrap_err();
    assert!(business.contains("invalid-effect-id"), "{business}");
    let number = vm_eval("fx", "(perform 42)").unwrap_err();
    assert!(number.contains("invalid-effect-id"), "{number}");
}

/// `handles-effect?` uses the same dispatch rule over instances — and
/// the clause already selected is not visible to its own handler's
/// query (ADR-088 §2: a clause runs outside its own handler). An outer
/// prompt's class or keyword clause still shows from inside an inner
/// clause body; the op's own clause and the fully outside chain do not.
#[test]
fn handles_effect_query_follows_instance_dispatch() {
    // Outer prompt owns the matching class clause: the inner clause
    // body sees it.
    let value = vm_value(
        "(do (defclass Probe (Effect) ()) \
           (let ((op (make-instance 'Probe))) \
             (handle \
               (handle (perform op) (Effect (e) (%handles-effect? op))) \
               (Effect (e) :outer))))",
    );
    assert_eq!(value, Value::Boolean(true), "{value:?}");
    // Same visibility for an outer KEYWORD clause.
    let value = vm_value(
        "(handle \
           (handle (perform :kw) (:kw () (%handles-effect? :kw))) \
           (:kw () :outer))",
    );
    assert_eq!(value, Value::Boolean(true), "{value:?}");
    // The op's OWN clause is invisible to its own handler query...
    let value = vm_value(
        "(do (defclass Probe2 (Effect) ()) \
           (let ((op (make-instance 'Probe2))) \
             (handle (perform op) (Effect (e) (%handles-effect? op)))))",
    );
    assert_eq!(value, Value::Boolean(false), "{value:?}");
    let value = vm_value("(handle (perform :kw) (:kw () (%handles-effect? :kw)))");
    assert_eq!(value, Value::Boolean(false), "{value:?}");
    // ...and the fully outside chain dispatches nothing.
    let value = vm_value("(let* ((op (make-effect :probe))) (%handles-effect? op))");
    assert_eq!(value, Value::Boolean(false), "{value:?}");
    let refused = vm_eval("fx", "(%handles-effect? Effect)").unwrap_err();
    assert!(refused.contains("invalid-effect-id"), "{refused}");
}

/// Duplicate class selectors for one class identity are refused at
/// install; the message names the first clause's position.
#[test]
fn duplicate_class_selectors_are_refused() {
    let error = vm_eval(
        "fx",
        "(handle (perform (make-effect :x)) (Effect (e) :a) (Effect (e) :b))",
    )
    .unwrap_err();
    assert!(error.contains("duplicate-effect-clause"), "{error}");
}

/// A made label as a clause key matches exactly that label — another
/// label of the same diagnostic name does not.
#[test]
fn label_clause_keys_match_by_identity() {
    let value = vm_value(
        "(let* ((a (make-effect :same)) (b (make-effect :same))) \
           (handle (perform b) (a () :wrong-label) (&else (o args) :right)))",
    );
    assert_text(&value, "right");
}

// ── 5. Clause-selector admission and duplicate identities (ADR-088 §2) ──

/// A clause key is a RULE, not an event: an ordinary ZOS object — one
/// outside the effect family — can never select a clause, and neither
/// can a plain value. The refusal is the typed `invalid-effect-id`
/// category the perform face already uses for an illegal identity.
#[test]
fn an_ordinary_object_is_not_a_clause_selector() {
    let error = vm_eval(
        "fx",
        "(do (defclass Plain () ()) \
             (let ((inst (make-instance 'Plain))) \
               (handle (perform :x) (inst (e) :a))))",
    )
    .unwrap_err();
    assert!(error.contains("invalid-effect-id"), "{error}");
    assert!(error.contains("cannot be a clause selector"), "{error}");
    // A plain value is refused the same way.
    let error = vm_eval("fx", "(handle (perform :x) (42 (e) :a))").unwrap_err();
    assert!(error.contains("invalid-effect-id"), "{error}");
}

/// A REAL instance under the effect family IS a legal clause selector:
/// it matches exactly THAT instance (ADR-088 §2: 同一 Prompt 中精确身份
/// 查找独立于实例分类). The install admits it and the dispatch's exact
/// identity walk picks it.
#[test]
fn an_effect_instance_is_a_legal_exact_selector() {
    let value = vm_value(
        "(do (defclass Tick (Effect) ()) \
             (let ((op (make-instance 'Tick))) \
               (handle (perform op) (op (e) :exact) (Effect (e) :class))))",
    );
    assert_text(&value, "exact");
}

/// Two clauses whose DYNAMICALLY EVALUATED selectors carry ONE identity
/// are a duplicate — the source text of the two op-exprs differs (two
/// aliases), the identity does not. The runtime refusal names BOTH
/// positions: the first clause and the secondary one.
#[test]
fn dynamically_evaluated_duplicate_selectors_are_refused() {
    for source in [
        // The same SYMBOL value through two aliases.
        "(let* ((s 'dup) (t s)) (handle (perform :x) (s () :first) (t () :second)))",
        // The same KEYWORD value through two aliases.
        "(let* ((k :dup) (j k)) (handle (perform :x) (k () :first) (j () :second)))",
        // The same LEXICAL LABEL through two aliases.
        "(let* ((l (make-effect :tag)) (m l)) (handle (perform :x) (l () :first) (m () :second)))",
        // The same REAL INSTANCE through two aliases.
        "(do (defclass Tick2 (Effect) ()) \
             (let* ((i (make-instance 'Tick2)) (j i)) \
               (handle (perform :x) (i () :first) (j () :second))))",
    ] {
        let error = vm_eval("fx", source).unwrap_err();
        assert!(
            error.contains("duplicate-effect-clause"),
            "{source}: {error}"
        );
        assert!(error.contains("clause 0 and clause 1"), "{source}: {error}");
    }
}

/// Two labels minted with the SAME diagnostic name are DIFFERENT
/// identities (ADR-088 §2: 名称仅供诊断,匹配用身份): the install accepts
/// both clauses, and the dispatch picks the one the operation names.
#[test]
fn same_name_minted_labels_stay_distinct_selectors() {
    let value = vm_value(
        "(let* ((l1 (make-effect :same)) (l2 (make-effect :same))) \
           (handle (perform l1) (l1 () :first) (l2 () :second)))",
    );
    assert_text(&value, "first");
    let value = vm_value(
        "(let* ((l1 (make-effect :same)) (l2 (make-effect :same))) \
           (handle (perform l2) (l1 () :first) (l2 () :second)))",
    );
    assert_text(&value, "second");
}

/// Class selectors compare by their STABLE class identity, never by the
/// class object's own identity: two DISTINCT class objects of one class
/// are the same rule (a duplicate), while a class object and an
/// INSTANCE of that class are two different identities — not a
/// duplicate.
#[test]
fn class_selectors_compare_by_stable_class_identity() {
    // Two DISTINCT class objects of ONE class identity: `update-class`
    // publishes a new revision under the same identity and binds a NEW
    // class object, so the two clause keys are different objects but the
    // same rule — the install refuses the pair.
    let error = vm_eval(
        "fx",
        "(do (defclass Dual (Effect) ()) \
             (let ((C1 Dual)) \
               (update-class Dual (Effect) () nil) \
               (let ((C2 Dual)) \
                 (handle (perform (make-effect :x)) (C1 (e) :a) (C2 (e) :b)))))",
    )
    .unwrap_err();
    assert!(error.contains("duplicate-effect-clause"), "{error}");
    // A class object and an instance of that class: two identities, so
    // the install admits both clauses.
    let value = vm_value(
        "(do (defclass Tick (Effect) ()) \
             (let ((op (make-instance 'Tick))) \
               (handle (perform op) (op (e) :exact) (Effect (e) :class))))",
    );
    assert_text(&value, "exact");
}

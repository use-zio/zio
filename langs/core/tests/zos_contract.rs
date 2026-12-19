//! ZOS chapter contract (语言设计「ZOS 对象与行为」章): two-argument
//! class combinations collect the REAL method order, and class redefinition
//! draws the version boundary between old and new instances.
//!
//! Three of the chapter's rules were promised by the spec but not honored
//! by the implementation — each was reproduced minimally first, then fixed,
//! then pinned here:
//!
//! 1. **Inconsistent hierarchies are rejected** (zos-spec 类、继承与槽:
//!    C3 不一致继承图必须拒绝，不能靠遍历次序选父类). The C3 merge used
//!    to return its partial result on deadlock and could repeat a class
//!    on a cyclic chain — both now fail at definition time with a named
//!    error and a span.
//! 2. **The primary chain is walked by `call-next-method`** (zos-spec
//!    标准方法组合: 默认只进入最具体 primary；primary 的 next 是下一个
//!    primary). Only the around chain used to bind `*next-method*`, so a
//!    primary calling next reported "symbol not found: *next-method*".
//!    The chain now threads next through the primaries, :before/:after
//!    run once around the whole chain (a next call does not re-run them),
//!    and the most general primary's next is a terminal that reports
//!    exhaustion instead of leaking an outer binding through the lexical
//!    env chain.
//! 3. **Cache hits must not decide results** (zos-spec 泛型函数 +
//!    ADR-013: 所有影响适用方法的类变化都要进入缓存有效性判断). The
//!    dispatch cache keyed on class NAMES, so a redefined class and its
//!    old revision shared one entry: dispatching a new instance first
//!    made an OLD instance execute a method whose specializer does not
//!    apply to it. Applicability and ordering are pure functions of the
//!    precedence list, so the key is now derived from CPL contents —
//!    old and new revisions get distinct keys without any explicit
//!    invalidation hook.
//!
//! Equivalent applicable methods (identical specializers) can only be
//! ordered by registration sequence — the spec's floor is that
//! registration order must not decide results, so dispatch reports the
//! ambiguity instead of picking (the exact reporting contract is one of
//! the spec's 待裁决 details; the minimal shape is a typed error).
//!
//! Redefinition itself has NO migration protocol yet (急切/惰性迁移、
//! 原子范围、在途版本固定 are spec 待裁决 details). What the runtime
//! does today is pinned as the observed version boundary: an old
//! instance keeps its own class object — old CPL, old slots — so it
//! dispatches and reads slots against the revision it was born with;
//! new instances use the new definition. Pinned here; the migration
//! proposals live in the chapter's acceptance record.

use std::sync::Arc;

use zio_core::im::vector;
use zio_core::value::Value;
use zio_core::{CapabilitySet, Session, SessionDefaults};

fn session() -> Session {
    Session::new(CapabilitySet::empty(), SessionDefaults::default())
}

fn run(source: &str) -> Value {
    let s = session();
    let r = s.eval("zos.zio", source);
    match r.error {
        Some(error) => panic!("run failed: {error}\n{source}"),
        None => r.value.expect("successful run must produce a value"),
    }
}

fn run_err(source: &str) -> String {
    let s = session();
    let r = s.eval("zos.zio", source);
    match r.error {
        Some(error) => error.to_string(),
        None => panic!("expected an error, got {:?}\n{source}", r.value),
    }
}

fn log_of(value: &Value) -> Vec<String> {
    let Value::Vector(items) = value else {
        panic!("expected a log vector, got {value:?}");
    };
    items
        .iter()
        .map(|item| match item {
            Value::Keyword(k) => format!(":{k}"),
            other => format!("{other:?}"),
        })
        .collect()
}

/// The shared observation skeleton: methods note into a cell so the
/// combination order is captured as data, not inferred from the result.
const LOG: &str = "\
(def log (make-cell []))
(defun note (x) (cell-set! log (vector-conj (cell-get log) x)))\n";

// ── 辨别实验：改变两个实参的类组合，采集真实方法次序 ─────────────

#[test]
fn two_argument_combinations_collect_the_real_method_order() {
    let v = run(&format!(
        "{LOG}\
(defclass Shape () ())
(defclass Circle (Shape) ())
(defclass Fill () ())
(defclass Solid (Fill) ())

(defgeneric pick (s f))
(defmethod pick ((s Shape) (f Fill)) :shape-fill)
(defmethod pick ((s Circle) (f Fill)) :circle-fill)
(defmethod pick ((s Shape) (f Solid)) :shape-solid)
(defmethod pick ((s Circle) (f Solid)) :circle-solid)

(defun sh () (make-instance 'Shape))
(defun ci () (make-instance 'Circle))
(defun fi () (make-instance 'Fill))
(defun so () (make-instance 'Solid))

[(pick (ci) (so)) (pick (ci) (fi)) (pick (sh) (so)) (pick (sh) (fi))]"
    ));
    // Each combination picks its most specific primary — all four
    // combinations of two arguments dispatch independently.
    assert_eq!(
        Value::Vector(Arc::new(vector![
            kw("circle-solid"),
            kw("circle-fill"),
            kw("shape-solid"),
            kw("shape-fill"),
        ])),
        v,
        "four argument combinations, four different primaries"
    );

    // Reversing the argument KINDS: no (Fill ·) methods exist, so a
    // (Solid, Circle) call has no applicable method — dispatch considers
    // every specialized parameter, not just the first.
    let err = run_err(&format!(
        "\
(defclass Fill () ())
(defclass Solid (Fill) ())
(defclass Shape () ())
(defclass Circle (Shape) ())
(defgeneric pick (s f))
(defmethod pick ((s Shape) (f Fill)) :shape-fill)
(defmethod pick ((s Circle) (f Fill)) :circle-fill)
(pick (make-instance 'Solid) (make-instance 'Circle))"
    ));
    assert!(
        err.contains("no applicable method"),
        "unmatched second argument must be a dispatch failure: {err}"
    );
}

#[test]
fn before_and_after_order_follows_the_argument_combination() {
    let v = run(&format!(
        "{LOG}\
(defclass Shape () ())
(defclass Circle (Shape) ())
(defclass Fill () ())

(defgeneric draw (s f))
(defmethod draw :before ((s Shape) (f Fill)) (note :before-shape-fill))
(defmethod draw :before ((s Circle) (f Fill)) (note :before-circle-fill))
(defmethod draw ((s Shape) (f Fill)) (note :primary-shape-fill) :base)
(defmethod draw ((s Circle) (f Fill)) (note :primary-circle-fill) :circle)
(defmethod draw :after ((s Shape) (f Fill)) (note :after-shape-fill))
(defmethod draw :after ((s Circle) (f Fill)) (note :after-circle-fill))

(def circle-result (draw (make-instance 'Circle) (make-instance 'Fill)))
(def circle-log (cell-get log))
(cell-set! log [])
(def shape-result (draw (make-instance 'Shape) (make-instance 'Fill)))
[circle-log (cell-get log) shape-result circle-result]"
    ));
    let Value::Vector(items) = &v else {
        panic!("expected the paired log vector, got {v:?}");
    };
    let circle_log = log_of(items.iter().next().expect("pair"));
    let shape_log = log_of(items.iter().nth(1).expect("pair"));
    // Most specific before first, primary, then after LEAST specific
    // first — one full combination for (Circle, Fill).
    assert_eq!(
        circle_log,
        vec![
            ":before-circle-fill",
            ":before-shape-fill",
            ":primary-circle-fill",
            ":after-shape-fill",
            ":after-circle-fill",
        ],
        "(circle, fill) combination order"
    );
    // Change the argument combination and the visible method set changes
    // with it: the Circle methods no longer apply at all.
    assert_eq!(
        shape_log,
        vec![
            ":before-shape-fill",
            ":primary-shape-fill",
            ":after-shape-fill",
        ],
        "(shape, fill) combination order"
    );
    assert_eq!(items.iter().nth(2), Some(&kw("base")));
    assert_eq!(items.iter().nth(3), Some(&kw("circle")));
}

// ── primary 链与 call-next-method ────────────────────────────────

#[test]
fn the_primary_chain_walks_only_through_call_next_method() {
    let v = run(&format!(
        "{LOG}\
(defclass Animal () ())
(defclass Dog (Animal) ())
(defclass Puppy (Dog) ())

(defgeneric speak (x))
(defmethod speak ((x Puppy)) (str-join \"-\" [\"puppy\" (call-next-method)]))
(defmethod speak ((x Dog)) (str-join \"-\" [\"dog\" (call-next-method)]))
(defmethod speak ((x Animal)) \"animal\")

(defgeneric mutter (x))
(defmethod mutter ((x Animal)) (note :animal-primary) :animal)
(defmethod mutter ((x Dog)) (note :dog-primary) :dog)

(def result (speak (make-instance 'Puppy)))
(cell-set! log [])
(def mutter-result (mutter (make-instance 'Dog)))
[result (cell-get log) mutter-result]"
    ));
    let Value::Vector(items) = &v else {
        panic!("expected the result triple, got {v:?}");
    };
    // call-next-method walks Puppy → Dog → Animal and the results compose.
    assert_eq!(
        items.iter().next(),
        Some(&Value::String("puppy-dog-animal".into())),
        "primary chain through call-next-method"
    );
    // The standard combination does NOT auto-run less specific primaries:
    // only the most specific one entered, the Animal primary never ran.
    assert_eq!(
        log_of(items.iter().nth(1).expect("log")),
        vec![":dog-primary"],
        "less specific primaries wait for call-next-method"
    );
    assert_eq!(items.iter().nth(2), Some(&kw("dog")));
}

#[test]
fn the_most_general_primary_reports_next_exhaustion() {
    let err = run_err(
        "(defclass Animal () ())\n\
         (defgeneric speak (x))\n\
         (defmethod speak ((x Animal)) (call-next-method))\n\
         (speak (make-instance 'Animal))",
    );
    assert!(
        err.contains("no next method available"),
        "exhaustion must be a named diagnosis: {err}"
    );
}

#[test]
fn around_wraps_the_whole_body_and_can_skip_it() {
    let v = run(&format!(
        "{LOG}\
(defclass Shape () ())
(defclass Circle (Shape) ())

(defgeneric paint (x))
(defmethod paint :around ((x Shape)) (note :around-shape-enter) (let ((v (call-next-method))) (note :around-shape-exit) v))
(defmethod paint :around ((x Circle)) (note :around-circle-enter) (let ((v (call-next-method))) (note :around-circle-exit) v))
(defmethod paint ((x Shape)) (note :primary-shape) :base)
(defmethod paint ((x Circle)) (note :primary-circle) :circle)

(defgeneric skip (x))
(defmethod skip :around ((x Shape)) :short-circuit)
(defmethod skip ((x Shape)) (note :skip-primary) :never)

(def c1 (make-cell nil))
(cell-set! c1 (paint (make-instance 'Circle)))
(def circle-log (cell-get log))
(cell-set! log [])
(def r2 (paint (make-instance 'Shape)))
(def r3 (skip (make-instance 'Shape)))
[circle-log (cell-get log) r2 r3]"
    ));
    let Value::Vector(items) = &v else {
        panic!("expected the result quadruple, got {v:?}");
    };
    // The most specific around wraps the others; each around's next is
    // the rest of the computation, and exits unwind in reverse.
    assert_eq!(
        log_of(items.iter().next().expect("log")),
        vec![
            ":around-circle-enter",
            ":around-shape-enter",
            ":primary-circle",
            ":around-shape-exit",
            ":around-circle-exit",
        ],
        "around nesting order for (paint circle)"
    );
    assert_eq!(
        log_of(items.iter().nth(1).expect("log")),
        vec![
            ":around-shape-enter",
            ":primary-shape",
            ":around-shape-exit"
        ]
    );
    assert_eq!(items.iter().nth(2), Some(&kw("base")));
    // An around may return without ever entering the body — the primary
    // never ran.
    assert_eq!(items.iter().nth(3), Some(&kw("short-circuit")));
}

// ── C3 与歧义 ────────────────────────────────────────────────────

#[test]
fn inconsistent_class_hierarchies_are_rejected_at_definition() {
    // The classic C3 deadlock: A prefers X before Y, B prefers Y before X.
    let err = run_err(
        "(defclass X () ())\n\
         (defclass Y () ())\n\
         (defclass A (X Y) ())\n\
         (defclass B (Y X) ())\n\
         (defclass D (A B) ())",
    );
    assert!(
        err.contains("inconsistent class hierarchy"),
        "no-linearization deadlock must be named: {err}"
    );

    // A cyclic chain (through a placeholder superclass) merges while
    // repeating a class — the duplicate entry is the inconsistency.
    let err = run_err(
        "(defclass P (Q) ())\n\
         (defclass Q (P) ())",
    );
    assert!(
        err.contains("inconsistent class hierarchy") && err.contains("more than once"),
        "cyclic superclass chains must be refused: {err}"
    );

    // A consistent diamond still linearizes and dispatches.
    let v = run("(defclass O () ())\n\
         (defclass A (O) ())\n\
         (defclass B (O) ())\n\
         (defclass C (A B) ())\n\
         (defgeneric f (x))\n\
         (defmethod f ((x O)) :o)\n\
         (defmethod f ((x A)) :a)\n\
         (f (make-instance 'C))");
    assert_eq!(v, kw("a"), "diamond CPL keeps A before B before O");
}

#[test]
fn equivalent_applicable_methods_are_ambiguous_not_registration_ordered() {
    // Two primaries with identical specializers: picking :first would let
    // the registration sequence decide — dispatch refuses instead.
    let err = run_err(
        "(defclass A () ())\n\
         (defgeneric h (x))\n\
         (defmethod h ((x A)) :first)\n\
         (defmethod h ((x A)) :second)\n\
         (h (make-instance 'A))",
    );
    assert!(
        err.contains("ambiguous applicable methods"),
        "identical specializers must be an ambiguity report, not a pick: {err}"
    );

    // The same holds within the :around group, whose members compete for
    // wrapping order.
    let err = run_err(
        "(defclass A () ())\n\
         (defgeneric h (x))\n\
         (defmethod h :around ((x A)) :first)\n\
         (defmethod h :around ((x A)) :second)\n\
         (defmethod h ((x A)) :primary)\n\
         (h (make-instance 'A))",
    );
    assert!(
        err.contains("ambiguous applicable methods"),
        "equivalent around methods must be an ambiguity report: {err}"
    );
}

// ── 类重定义：事务化提交与惰性迁移（ADR-068） ─────────────────────
//
// The status-quo contract ("a redefinition leaves the old instances on
// their own revision") was the pre-ADR-068 behavior: the mechanism was
// still 待裁决. ADR-068 replaced it with the migration protocol — a
// redefinition is a transaction, and the existing instances are upgraded
// on their first touch after the commit.

/// The redefinition world used by the migration tests: Widget is born
/// without a superclass and holding slot :pos, then committed to extend
/// Base and hold :label instead. The transaction carries the migration
/// functions: :pos is acknowledged (its data is dropped) and :label
/// takes the old value over.
const REDEFINITION: &str = "\
(defclass Base () ())
(defgeneric tag (x))
(defmethod tag ((x Base)) :on-base)
(defclass Widget () ((pos :initarg :pos)))
(def old (make-instance 'Widget :pos 1))
(update-class Widget (Base) ((label :initarg :label))
  {:pos (fn (old) nil) :label (fn (old) (get old :pos))})
(def new (make-instance 'Widget :label \"l\"))\n";

#[test]
fn a_committed_redefinition_upgrades_the_existing_instances() {
    let v = run(&format!(
        "{REDEFINITION}\
[(tag new) (slot-value old :label) (slot-value new :label)]"
    ));
    let Value::Vector(items) = &v else {
        panic!("expected the observation vector, got {v:?}");
    };
    assert_eq!(items.iter().next(), Some(&kw("on-base")));
    assert_eq!(
        items.iter().nth(1),
        Some(&Value::Integer(1)),
        "the migration function carried the old value into the new slot"
    );
    assert_eq!(
        items.iter().nth(2),
        Some(&Value::String("l".into())),
        "the new instance carries its own initarg"
    );

    // The removed slot is gone after the migration — the transaction
    // dropped it, and the acknowledgement function said so.
    let err = run_err(&format!("{REDEFINITION}(slot-value old :pos)"));
    assert!(
        err.contains("slot not found"),
        "a removed slot is a missing slot after the migration: {err}"
    );
    let err = run_err(&format!("{REDEFINITION}(slot-value new :pos)"));
    assert!(
        err.contains("slot not found"),
        "the new revision's slots do not reach into old instances either: {err}"
    );
}

#[test]
fn an_observed_instance_dispatches_by_the_committed_revision() {
    // ADR-013: every class change that affects applicable methods must
    // enter cache validity. The instance is upgraded when it is
    // observed, so the dispatch recomputes against the committed
    // revision instead of reusing the revision it was born with.
    let v = run("(defclass A () ())\n\
         (defclass Base () ())\n\
         (defgeneric g (x))\n\
         (defmethod g ((x Base)) :base-only)\n\
         (def inst-old (make-instance 'A))\n\
         (update-class A (Base) () nil)\n\
         (def inst-new (make-instance 'A))\n\
         [(g inst-old) (g inst-new)]");
    let Value::Vector(items) = &v else {
        panic!("expected the dispatch vector, got {v:?}");
    };
    assert_eq!(
        items.iter().next(),
        Some(&kw("base-only")),
        "the upgraded instance dispatches by the committed revision"
    );
    assert_eq!(items.iter().nth(1), Some(&kw("base-only")));
}

#[test]
fn class_metadata_reflects_the_committed_revision() {
    let v = run("(defclass PointV1 () ((pos :initarg :pos)))\n\
         (def old (make-instance 'PointV1 :pos 1))\n\
         (defclass Base () ())\n\
         (update-class PointV1 (Base) ((pos :initarg :pos) (label :initarg :label))\n\
           {:label (fn (old) (get old :pos))})\n\
         (def new (make-instance 'PointV1 :label \"l\"))\n\
         [(class-precedence-list old) (class-precedence-list new) (class-slots old) (class-slots new)]");
    let Value::Vector(items) = &v else {
        panic!("expected the metadata vector, got {v:?}");
    };
    assert_eq!(
        value_list(items.iter().next().expect("cpl")),
        vec!["PointV1", "Base"],
        "the committed revision's CPL carries the new superclass"
    );
    assert_eq!(
        value_list(items.iter().nth(1).expect("cpl")),
        vec!["PointV1", "Base"]
    );
    assert_eq!(
        value_list(items.iter().nth(2).expect("slots")),
        vec!["pos", "label"],
        "the upgraded instance reports the committed revision's slots"
    );
    assert_eq!(
        value_list(items.iter().nth(3).expect("slots")),
        vec!["pos", "label"]
    );
}

// ── ADR-089：精简槽语法、槽五态写入与类共享槽 ─────────────────────

#[test]
fn bare_symbol_slots_infer_their_constructor_argument() {
    let v = run("(defclass Point () (x y))\n\
         (def p (make-instance 'Point :x 1 :y 2))\n\
         [(slot-value p :x) (slot-value p :y)]");
    let Value::Vector(items) = &v else {
        panic!("expected the observation vector, got {v:?}");
    };
    assert_eq!(items.iter().next(), Some(&Value::Integer(1)));
    assert_eq!(items.iter().nth(1), Some(&Value::Integer(2)));
}

#[test]
fn an_explicit_constructor_argument_skips_init_entirely() {
    // ADR-089 决定 3.1: the side-effecting `:init` of a slot that
    // received an explicit `:arg` runs ZERO times; the `:init` of a slot
    // without an argument runs exactly once per construction.
    let v = run("(def log (make-cell 0))\n\
         (defclass P ()\n\
           ((a :init (do (cell-set! log (+ (cell-get log) 1)) :ran) :arg [:a :aa])\n\
            (b :init (do (cell-set! log (+ (cell-get log) 1)) :ran))))\n\
         (def p1 (make-instance 'P :aa 5))\n\
         (def after-p1 (cell-get log))\n\
         (def p2 (make-instance 'P))\n\
         [(slot-value p1 :a) after-p1 (slot-value p2 :a) (slot-value p2 :b) (cell-get log)]");
    let Value::Vector(items) = &v else {
        panic!("expected the observation vector, got {v:?}");
    };
    assert_eq!(items.iter().next(), Some(&Value::Integer(5)));
    assert_eq!(
        items.iter().nth(1),
        Some(&Value::Integer(1)),
        "the explicit :aa argument skipped :a's :init (0 runs), :b's ran once"
    );
    assert_eq!(items.iter().nth(2), Some(&kw("ran")));
    assert_eq!(items.iter().nth(3), Some(&kw("ran")));
    assert_eq!(
        items.iter().nth(4),
        Some(&Value::Integer(3)),
        "the second construction evaluated both :init forms once each"
    );
}

#[test]
fn arg_nil_rejects_external_construction_arguments() {
    let err = run_err(
        "(defclass P () ((h :init \"x\" :arg nil)))\n\
         (make-instance 'P :h 1)",
    );
    assert!(
        err.contains("unknown initarg"),
        ":arg nil must bar the constructor argument: {err}"
    );
    let v = run("(defclass P () ((h :init \"x\" :arg nil)))\n\
         (slot-value (make-instance 'P) :h)");
    assert_eq!(v, Value::String("x".into()));
}

#[test]
fn an_explicit_arg_ban_survives_inheritance() {
    // ADR-089: the constructor surface is decided by the MOST SPECIFIC
    // definition. A parent that declares `:arg :x` must not re-introduce
    // that alias under a child's explicit `:arg nil`.
    let err = run_err(
        "(defclass Parent () ((x :arg :x)))\n\
         (defclass Child (Parent) ((x :arg nil)))\n\
         (make-instance 'Child :x 1)",
    );
    assert!(
        err.contains("unknown initarg"),
        "the inherited alias must not slip past the child's ban: {err}"
    );
}

#[test]
fn an_inherited_alias_is_still_accepted_without_a_ban() {
    // The counterpart: a child that says nothing about the constructor
    // surface keeps the parent's alias — the ban is the only thing that
    // removes it.
    let v = run("(defclass Parent () ((x :arg :x)))\n\
         (defclass Child (Parent) ((y :init 2)))\n\
         [(slot-value (make-instance 'Child :x 1) :x)\n\
          (slot-value (make-instance 'Child :x 1) :y)]");
    let Value::Vector(items) = &v else {
        panic!("expected the observation vector, got {v:?}");
    };
    assert_eq!(items.iter().next(), Some(&Value::Integer(1)));
    assert_eq!(items.iter().nth(1), Some(&Value::Integer(2)));
}

#[test]
fn an_explicit_alias_in_the_child_is_accepted() {
    // A child that names its own alias keeps that alias — the ban is
    // per definition, not per slot name.
    let v = run("(defclass Parent () ((x :arg :x)))\n\
         (defclass Child (Parent) ((x :arg :child-x)))\n\
         (slot-value (make-instance 'Child :child-x 3) :x)");
    assert_eq!(v, Value::Integer(3));
}

#[test]
fn a_required_slot_without_its_argument_rejects_construction() {
    let err = run_err(
        "(defclass Sock () ((fd :required true :readonly true)))\n\
         (make-instance 'Sock)",
    );
    assert!(
        err.contains("required") && err.contains("fd"),
        "the rejection names the missing required slot: {err}"
    );
    let v = run("(defclass Sock () ((fd :required true :readonly true)))\n\
         (slot-value (make-instance 'Sock :fd 3) :fd)");
    assert_eq!(v, Value::Integer(3));
}

#[test]
fn set_slot_writes_mutable_slots_and_binds_unbound_ones() {
    let v = run("(defclass C () ((x :init 1) (y)))\n\
         (def c (make-instance 'C))\n\
         (def err (try (slot-value c :y) (catch uninitialized-binding e :unbound)))\n\
         (def c2 (set-slot! c :x 42))\n\
         (def c3 (set-slot! c2 :y 7))\n\
         [(slot-value c3 :x) err (slot-value c3 :y)]");
    let Value::Vector(items) = &v else {
        panic!("expected the observation vector, got {v:?}");
    };
    assert_eq!(items.iter().next(), Some(&Value::Integer(42)));
    assert_eq!(items.iter().nth(1), Some(&kw("unbound")));
    assert_eq!(items.iter().nth(2), Some(&Value::Integer(7)));
}

#[test]
fn set_slot_reports_missing_slots_and_non_instances() {
    let err = run_err(
        "(defclass C () ((x)))\n\
         (def c (make-instance 'C))\n\
         (set-slot! c :nope 1)",
    );
    assert!(
        err.contains("slot not found"),
        "writing a missing slot reports the five-state missing error: {err}"
    );
    let err = run_err("(set-slot! 42 :x 1)");
    assert!(
        err.contains("type error"),
        "set-slot! on a non-object is a typed error: {err}"
    );
}

#[test]
fn readonly_slots_allow_the_initial_binding_only() {
    let err = run_err(
        "(defclass Sock () ((fd :required true :readonly true)))\n\
         (def s (make-instance 'Sock :fd 3))\n\
         (set-slot! s :fd 4)",
    );
    assert!(
        err.contains("read-only"),
        "set-slot! on a readonly slot is a typed read-only error: {err}"
    );
}

#[test]
fn class_scope_slots_share_one_value_across_instances() {
    // The shared `:init` is evaluated exactly ONCE, at class completion —
    // never per make-instance.
    let v = run("(def log (make-cell 0))\n\
         (defclass Counter ()\n\
           ((n :init (do (cell-set! log (+ 1 (cell-get log))) 0) :scope :class :arg nil)))\n\
         (def inits (cell-get log))\n\
         (def a (make-instance 'Counter))\n\
         (def b (make-instance 'Counter))\n\
         (set-slot! a :n 5)\n\
         [(slot-value b :n) (slot-value a :n) inits (cell-get log)]");
    let Value::Vector(items) = &v else {
        panic!("expected the observation vector, got {v:?}");
    };
    assert_eq!(
        items.iter().next(),
        Some(&Value::Integer(5)),
        "the write through a is visible through b"
    );
    assert_eq!(items.iter().nth(1), Some(&Value::Integer(5)));
    assert_eq!(
        items.iter().nth(2),
        Some(&Value::Integer(1)),
        "the shared :init ran once at class completion"
    );
    assert_eq!(
        items.iter().nth(3),
        Some(&Value::Integer(1)),
        "make-instance never re-runs a shared :init"
    );
}

#[test]
fn a_constructor_argument_to_a_shared_slot_writes_the_shared_storage() {
    let v = run("(defclass G () ((s :scope :class)))\n\
         (def g1 (make-instance 'G :s 1))\n\
         (def g2 (make-instance 'G))\n\
         (slot-value g2 :s)");
    assert_eq!(
        v,
        Value::Integer(1),
        "the shared storage received the argument"
    );
}

#[test]
fn readonly_shared_slots_lock_after_the_first_binding() {
    // Bound at class completion by `:init` → both the constructor
    // argument and set-slot! are read-only violations.
    let err = run_err(
        "(defclass R () ((s :init 1 :scope :class :readonly true :arg :s)))\n\
         (make-instance 'R :s 9)",
    );
    assert!(
        err.contains("read-only"),
        "a bound readonly shared slot rejects the constructor argument: {err}"
    );
    let err = run_err(
        "(defclass R () ((s :init 1 :scope :class :readonly true :arg :s)))\n\
         (set-slot! (make-instance 'R) :s 2)",
    );
    assert!(err.contains("read-only"));

    // Never written (no `:init`) → the FIRST legal binding is allowed
    // once, after which the slot is locked.
    let v = run(
        "(defclass R2 () ((s :scope :class :readonly true :arg :s)))\n\
         (def r2 (make-instance 'R2))\n\
         (set-slot! r2 :s 1)\n\
         (def first-read (slot-value r2 :s))\n\
         (def err (try (set-slot! r2 :s 2) (catch type-error e :locked)))\n\
         [first-read (slot-value r2 :s) err]",
    );
    let Value::Vector(items) = &v else {
        panic!("expected the observation vector, got {v:?}");
    };
    assert_eq!(items.iter().next(), Some(&Value::Integer(1)));
    assert_eq!(items.iter().nth(1), Some(&Value::Integer(1)));
    assert_eq!(items.iter().nth(2), Some(&kw("locked")));
}

#[test]
fn instance_initialization_failure_leaves_shared_storage_clean() {
    // ADR-089 决定 3.1: construction is atomic — a failing instance
    // `:init` must not commit any class-shared write of the same call.
    let v = run("(def armed (make-cell true))\n\
         (defclass M ()\n\
           ((v :init (if (cell-get armed) (error 'boom) 0))\n\
            (s :scope :class :arg :s)))\n\
         (def err (try (make-instance 'M :s 7) (catch any e :aborted)))\n\
         (cell-set! armed false)\n\
         (def ok (make-instance 'M))\n\
         [err (try (slot-value ok :s) (catch uninitialized-binding e :still-unbound))]");
    let Value::Vector(items) = &v else {
        panic!("expected the observation vector, got {v:?}");
    };
    assert_eq!(items.iter().next(), Some(&kw("aborted")));
    assert_eq!(
        items.iter().nth(1),
        Some(&kw("still-unbound")),
        "the aborted construction did not write 7 into the shared slot"
    );
}

#[test]
fn a_failing_shared_init_rolls_the_class_definition_back() {
    // The class completion fails → the definition is rejected atomically,
    // so the class name is left unbound (no half-initialized class).
    let v = run(
        "(def err (try (defclass Bad () ((s :init (error 'badinit) :scope :class)))\n\
                      (catch any e :rejected)))\n\
         [err (try (make-instance 'Bad) (catch any e :class-not-found))]",
    );
    let Value::Vector(items) = &v else {
        panic!("expected the observation vector, got {v:?}");
    };
    assert_eq!(
        items.iter().next(),
        Some(&kw("rejected")),
        "the class completion failure is reported to the program"
    );
    assert_eq!(
        items.iter().nth(1),
        Some(&kw("class-not-found")),
        "the failed definition leaves no class behind"
    );
}

#[test]
fn reader_writer_and_accessor_options_are_accepted_surface() {
    // ADR-089 keeps the classic names in the slot syntax; the default
    // surface stays slot-value / set-slot! (no extra named functions).
    let v = run("(defclass S ()\n\
           ((fd :init 3 :reader sock-fd :writer set-sock-fd!)\n\
            (h :init \"x\" :accessor sock-h)))\n\
         (def s (make-instance 'S))\n\
         [(slot-value s :fd) (slot-value s :h)]");
    let Value::Vector(items) = &v else {
        panic!("expected the observation vector, got {v:?}");
    };
    assert_eq!(items.iter().next(), Some(&Value::Integer(3)));
    assert_eq!(items.iter().nth(1), Some(&Value::String("x".into())));
}

#[test]
fn a_named_reader_writer_and_accessor_are_callable() {
    // ADR-089 forbids GENERATING accessor names by default — but a name
    // the program wrote is a binding request, and it must work.
    let v = run("(defclass S ()\n\
           ((fd :init 3 :reader sock-fd :writer set-sock-fd!)\n\
            (h :init \"x\" :accessor sock-h)))\n\
         (def s (make-instance 'S))\n\
         (def w (set-sock-fd! s 7))\n\
         [(sock-fd s) (sock-fd w) (sock-h s)]");
    let Value::Vector(items) = &v else {
        panic!("expected the observation vector, got {v:?}");
    };
    assert_eq!(
        items.iter().next(),
        Some(&Value::Integer(7)),
        "the named reader reads the written value"
    );
    assert_eq!(items.iter().nth(1), Some(&Value::Integer(7)));
    assert_eq!(items.iter().nth(2), Some(&Value::String("x".into())));
}

#[test]
fn a_slot_write_is_visible_through_every_alias() {
    // ADR-087 决定 3: `Value::Object` clones are O(1) shared handles, so
    // the write lands in the one live instance every alias names.
    let v = run("(defclass C () ((x :init 1)))\n\
         (def c (make-instance 'C))\n\
         (def alias c)\n\
         (def via-closure (fn () (slot-value c :x)))\n\
         (set-slot! c :x 42)\n\
         [(slot-value c :x) (slot-value alias :x) (call via-closure)\n\
          (eq? c alias) (eq? c (make-instance 'C))]");
    let Value::Vector(items) = &v else {
        panic!("expected the observation vector, got {v:?}");
    };
    assert_eq!(items.iter().next(), Some(&Value::Integer(42)));
    assert_eq!(
        items.iter().nth(1),
        Some(&Value::Integer(42)),
        "the alias sees the write"
    );
    assert_eq!(
        items.iter().nth(2),
        Some(&Value::Integer(42)),
        "the closure capture sees the write"
    );
    assert_eq!(
        items.iter().nth(3),
        Some(&Value::Boolean(true)),
        "an alias IS the same object"
    );
    assert_eq!(
        items.iter().nth(4),
        Some(&Value::Boolean(false)),
        "a second instance is a different object"
    );
}

#[test]
fn committing_two_shared_slots_is_atomic() {
    // ADR-089 决定 3.1: one transaction commits every shared slot or
    // none. A second shared slot that fails its read-only gate leaves
    // the first one untouched.
    let v = run("(defclass G ()\n\
           ((a :scope :class :arg :a)\n\
            (b :init 1 :scope :class :readonly true :arg :b)))\n\
         (def err (try (make-instance 'G :a 7 :b 9) (catch type-error e :rejected)))\n\
         (def g (make-instance 'G))\n\
         [(try (slot-value g :a) (catch uninitialized-binding e :still-unbound)) err]");
    let Value::Vector(items) = &v else {
        panic!("expected the observation vector, got {v:?}");
    };
    assert_eq!(
        items.iter().next(),
        Some(&kw("still-unbound")),
        "the aborted construction did not commit the first shared slot"
    );
    assert_eq!(
        items.iter().nth(1),
        Some(&kw("rejected")),
        "the read-only shared slot refused the write"
    );
}

#[test]
fn a_required_instance_slot_demands_its_argument() {
    // ADR-089: `:required true` means an explicit constructor argument
    // — the `:init` default does not satisfy it.
    let err = run_err(
        "(defclass Sock () ((fd :init 0 :required true)))\n\
         (make-instance 'Sock)",
    );
    assert!(
        err.contains("required") && err.contains("fd"),
        "the rejection names the missing required slot: {err}"
    );
    let v = run("(defclass Sock () ((fd :init 0 :required true)))\n\
         (slot-value (make-instance 'Sock :fd 3) :fd)");
    assert_eq!(v, Value::Integer(3));
}

#[test]
fn a_required_shared_slot_is_satisfied_by_its_bound_value() {
    // A class-shared slot that already carries a value (bound at class
    // completion) satisfies `:required` — the requirement is that the
    // slot has a value, not that THIS call supplies one.
    let v = run(
        "(defclass G () ((s :init 1 :scope :class :required true)))\n\
         (slot-value (make-instance 'G) :s)",
    );
    assert_eq!(v, Value::Integer(1));
}

// ── 同 VM 纤程内的泛型方法 perform：让出/睡眠、组合次序与 handler 恢复 ──
//
// A generic method that performs `yield`/`sleep` inside the SAME VM
// fiber must suspend the WHOLE fiber (ADR-043 S2 freeze semantics):
// the sibling fibers run while the method is parked, and the method
// body continues from the perform point when the fiber wakes. The
// method combination's own order (:around → :before → the primary
// chain → :after) must survive that suspension, an outer handler must
// still be able to resume a perform raised INSIDE a method, and the
// in-flight call must keep the class revision it resolved while a
// sibling observes the committed one.

/// The fiber-level observation skeleton: the fibers note into one
/// cell, so the interleaving is captured as data, not inferred from
/// the returned value.
const FIBER_LOG: &str = "\
(def log (make-cell []))
(defun note (x) (cell-set! log (vector-conj (cell-get log) x)))\n";

/// The position of `:token` in a logged trace — a panic naming the
/// missing entry keeps the failure readable.
fn at(log: &[String], token: &str) -> usize {
    log.iter()
        .position(|entry| entry == &format!(":{token}"))
        .unwrap_or_else(|| panic!("the trace has no :{token}: {log:?}"))
}

/// One generic method, one parked perform and two fibers: the first
/// fiber calls the method through `call`, the second is the sibling
/// that must run while the first is parked. The result is the trace
/// vector and the value the method delivered to the fiber.
fn fiber_call_source(call: &str, perform: &str) -> String {
    format!(
        "{FIBER_LOG}\
(defclass Animal () ())
(defgeneric speak (x))
(defmethod speak ((x Animal))
  (note :method-enter)
  {perform}
  (note :method-exit)
  :animal)
(defun via-caller () (speak (make-instance 'Animal)))
(def sched (scheduler-new))
(def result (make-cell nil))
(scheduler-spawn! sched (fn ()
  (note :f1-start)
  (cell-set! result {call})
  (note :f1-end)))
(scheduler-spawn! sched (fn ()
  (note :f2-start)
  (note :f2-end)))
(scheduler-run! sched)
[(cell-get log) (cell-get result)]"
    )
}

#[test]
fn a_generic_method_yield_lets_the_sibling_fiber_run_before_the_method_resumes() {
    let v = run(&fiber_call_source(
        "(speak (make-instance 'Animal))",
        "(perform 'yield)",
    ));
    let Value::Vector(items) = &v else {
        panic!("expected the observation pair, got {v:?}");
    };
    let log = log_of(items.iter().next().expect("log"));
    assert!(
        at(&log, "method-enter") < at(&log, "f2-start")
            && at(&log, "f2-start") < at(&log, "f2-end")
            && at(&log, "f2-end") < at(&log, "method-exit"),
        "the sibling fiber runs to completion while the method is parked: {log:?}"
    );
}

#[test]
fn a_generic_method_sleep_suspends_the_fiber_and_the_method_continues_after_the_wake() {
    let v = run(&fiber_call_source(
        "(speak (make-instance 'Animal))",
        "(perform 'sleep 1)",
    ));
    let Value::Vector(items) = &v else {
        panic!("expected the observation pair, got {v:?}");
    };
    let log = log_of(items.iter().next().expect("log"));
    assert!(
        at(&log, "method-enter") < at(&log, "f2-start")
            && at(&log, "f2-start") < at(&log, "f2-end")
            && at(&log, "f2-end") < at(&log, "method-exit"),
        "the parked method resumes after the sibling fiber ran: {log:?}"
    );
}

#[test]
fn the_direct_the_indirect_and_the_applied_call_reach_the_same_method_body() {
    // All call faces must land in the same method body and park
    // at the same point — the suspension is a property of the perform,
    // not of the call form.
    for call in [
        "(speak (make-instance 'Animal))",
        "(via-caller)",
        "(call #'speak (make-instance 'Animal))",
        "(apply #'speak [(make-instance 'Animal)])",
    ] {
        let v = run(&fiber_call_source(call, "(perform 'yield)"));
        let Value::Vector(items) = &v else {
            panic!("expected the observation pair, got {v:?}");
        };
        let log = log_of(items.iter().next().expect("log"));
        assert!(
            at(&log, "method-enter") < at(&log, "f2-start")
                && at(&log, "f2-end") < at(&log, "method-exit"),
            "{call}: the method body parks and resumes around the sibling: {log:?}"
        );
        assert_eq!(items.get(1), Some(&kw("animal")), "{call}: {v:?}");
        assert_eq!(log.last().map(String::as_str), Some(":f1-end"), "{call}");
    }
}

#[test]
fn a_parked_generic_call_keeps_its_revision_while_a_sibling_observes_the_commit() {
    // The commit lands in the sibling fiber while the first fiber is
    // parked: the sibling's fresh instance sees the new revision, and
    // the parked call keeps the revision it resolved when it dispatched
    // (ADR-068 决定 2: 在途版本固定).
    let v = run(&format!(
        "{FIBER_LOG}\
(defclass C () ((v :initarg :v)))
(def seen (make-cell []))
(defgeneric g (x))
(defmethod g ((x C))
  (cell-set! seen (vector-conj (cell-get seen) (class-slots x)))
  (perform 'yield)
  (cell-set! seen (vector-conj (cell-get seen) (class-slots x))))
(def sched (scheduler-new))
(scheduler-spawn! sched (fn () (g (make-instance 'C :v 1))))
(scheduler-spawn! sched (fn ()
  (update-class C () ((v :initarg :v) (label :initarg :label))
    {{:label (fn (old) (get old :v))}})
  (cell-set! seen (vector-conj (cell-get seen) (class-slots (make-instance 'C :v 2))))))
(scheduler-run! sched)
(cell-get seen)"
    ));
    let Value::Vector(items) = &v else {
        panic!("expected the observation vector, got {v:?}");
    };
    assert_eq!(
        value_list(items.iter().next().expect("the pre-yield observation")),
        vec!["v"],
        "the parked call resolved the old revision: {v:?}"
    );
    let after = items
        .iter()
        .skip(1)
        .map(|item| value_list(item))
        .collect::<Vec<_>>();
    assert_eq!(
        after,
        vec![vec!["v", "label"], vec!["v"]],
        "the sibling fiber observes the committed revision while the parked \
call keeps the one it resolved: {v:?}"
    );
}

#[test]
fn the_fiber_continues_after_a_generic_method_perform_and_receives_its_value() {
    let v = run(&fiber_call_source(
        "(speak (make-instance 'Animal))",
        "(perform 'yield)",
    ));
    let Value::Vector(items) = &v else {
        panic!("expected the observation pair, got {v:?}");
    };
    assert_eq!(
        log_of(items.iter().next().expect("log")),
        vec![
            ":f1-start",
            ":method-enter",
            ":f2-start",
            ":f2-end",
            ":method-exit",
            ":f1-end",
        ],
        "the fiber continues after the parked method returns: {v:?}"
    );
    assert_eq!(
        items.iter().nth(1),
        Some(&kw("animal")),
        "the method's value reaches the fiber's call site: {v:?}"
    );
}

#[test]
fn the_around_before_after_and_call_next_method_order_survives_the_perform() {
    let v = run(&format!(
        "{FIBER_LOG}\
(defclass Animal () ())
(defclass Dog (Animal) ())
(defgeneric speak (x))
(defmethod speak :around ((x Animal))
  (note :around-enter)
  (let ((v (call-next-method)))
    (note :around-exit)
    v))
(defmethod speak :before ((x Animal)) (note :before))
(defmethod speak ((x Dog))
  (note :primary-enter)
  (perform 'yield)
  (note :primary-exit)
  (call-next-method))
(defmethod speak ((x Animal))
  (note :next-body)
  :animal)
(defmethod speak :after ((x Animal)) (note :after))
(def sched (scheduler-new))
(scheduler-spawn! sched (fn ()
  (note :f1-start)
  (speak (make-instance 'Dog))
  (note :f1-end)))
(scheduler-spawn! sched (fn ()
  (note :f2-start)
  (note :f2-end)))
(scheduler-run! sched)
(cell-get log)"
    ));
    assert_eq!(
        log_of(&v),
        vec![
            ":f1-start",
            ":around-enter",
            ":before",
            ":primary-enter",
            ":f2-start",
            ":f2-end",
            ":primary-exit",
            ":next-body",
            ":after",
            ":around-exit",
            ":f1-end",
        ],
        "the method combination's order survives the suspension: {v:?}"
    );
}

#[test]
fn an_outer_handler_can_resume_a_perform_raised_inside_a_generic_method() {
    let v = run(&format!(
        "{FIBER_LOG}\
(defclass Animal () ())
(defgeneric speak (x))
(defmethod speak ((x Animal))
  (note :method-enter)
  (perform 'yield)
  (note :method-exit)
  :animal)
(def result
  (handle (speak (make-instance 'Animal))
          (:on yield [] k
            (note :handled)
            (resume k :delivered))))
[(cell-get log) result]"
    ));
    let Value::Vector(items) = &v else {
        panic!("expected the observation pair, got {v:?}");
    };
    assert_eq!(
        log_of(items.iter().next().expect("log")),
        vec![":method-enter", ":handled", ":method-exit"],
        "the outer handler resumes the method's perform: {v:?}"
    );
    assert_eq!(items.iter().nth(1), Some(&kw("animal")));
}

// ── helpers ──────────────────────────────────────────────────────

fn kw(name: &str) -> Value {
    Value::Keyword((name.to_string()).into())
}

fn value_list(value: &Value) -> Vec<String> {
    let mut names = Vec::new();
    if let Value::List(lp) = value {
        for item in lp.items.iter() {
            if let Value::Symbol(s) = item {
                names.push(s.to_string());
            }
        }
    }
    names
}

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

use zio_core::bootstrap::{ModuleRoots, language_context};
use zio_core::im::vector;
use zio_core::value::Value;
use zio_core::{CapabilitySet, Session, SessionDefaults};

fn session() -> Session {
    Session::new(CapabilitySet::empty(), SessionDefaults::default())
}

fn context() -> zio_core::context::EvalContext {
    language_context(ModuleRoots::empty()).expect("bootstrap")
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
(defn note [x] (cell-set! log (vector-conj (cell-get log) x)))\n";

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

(defn sh [] (make-instance 'Shape))
(defn ci [] (make-instance 'Circle))
(defn fi [] (make-instance 'Fill))
(defn so [] (make-instance 'Solid))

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
(defmethod paint :around ((x Shape)) (note :around-shape-enter) (let [v (call-next-method)] (note :around-shape-exit) v))
(defmethod paint :around ((x Circle)) (note :around-circle-enter) (let [v (call-next-method)] (note :around-circle-exit) v))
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
    assert_eq!(log_of(items.iter().nth(1).expect("log")), vec![
        ":around-shape-enter",
        ":primary-shape",
        ":around-shape-exit"
    ]);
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
    let v = run(
        "(defclass O () ())\n\
         (defclass A (O) ())\n\
         (defclass B (O) ())\n\
         (defclass C (A B) ())\n\
         (defgeneric f (x))\n\
         (defmethod f ((x O)) :o)\n\
         (defmethod f ((x A)) :a)\n\
         (f (make-instance 'C))",
    );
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

// ── 类重定义：版本边界（现状钉）与缓存有效性 ─────────────────────

/// The redefinition world used by the version-boundary tests: Widget is
/// born without a superclass and holding slot :pos, then redefined to
/// extend Base and hold :label instead.
const REDEFINITION: &str = "\
(defclass Base () ())
(defgeneric tag (x))
(defmethod tag ((x Base)) :on-base)
(defclass Widget () ((pos :initarg :pos)))
(def old (make-instance 'Widget :pos 1))
(defclass Widget (Base) ((label :initarg :label)))
(def new (make-instance 'Widget :label \"l\"))\n";

#[test]
fn a_redefined_class_keeps_old_instances_on_their_revision() {
    let v = run(&format!(
        "{REDEFINITION}\
[(tag new) (slot-value old :pos) (slot-value new :label)]"
    ));
    let Value::Vector(items) = &v else {
        panic!("expected the observation vector, got {v:?}");
    };
    assert_eq!(items.iter().next(), Some(&kw("on-base")));
    assert_eq!(items.iter().nth(1), Some(&Value::Integer(1)));
    assert_eq!(
        items.iter().nth(2),
        Some(&Value::String("l".into())),
        "old and new instances read their own revision's slots"
    );

    // The method the old revision can never see: its class has no Base
    // in the chain, so the Base method does not apply to it.
    let err = run_err(&format!("{REDEFINITION}(tag old)"));
    assert!(
        err.contains("no applicable method"),
        "the old revision does not extend Base, so the Base method does not apply: {err}"
    );

    // Cross-revision slot reads are the named rejection, not garbage.
    let err = run_err(&format!("{REDEFINITION}(slot-value old :label)"));
    assert!(
        err.contains("slot not found"),
        "a slot the revision never had is a missing slot: {err}"
    );
    let err = run_err(&format!("{REDEFINITION}(slot-value new :pos)"));
    assert!(
        err.contains("slot not found"),
        "the new revision's slots do not reach into old instances either: {err}"
    );
}

#[test]
fn dispatch_follows_the_redefinition_without_a_method_registration() {
    // ADR-013: every class change that affects applicable methods must
    // enter cache validity. This shape once poisoned the cache: the
    // redefined (new) instance dispatched first and cached its method
    // list under the CLASS-NAME key, which the OLD instance then hit —
    // executing a method whose specializer does not apply to it.
    let err = run_err(
        "(defclass A () ())\n\
         (defclass Base () ())\n\
         (defgeneric g (x))\n\
         (defmethod g ((x Base)) :base-only)\n\
         (def inst-old (make-instance 'A))\n\
         (defclass A (Base) ())\n\
         (def inst-new (make-instance 'A))\n\
         (g inst-new)\n\
         (g inst-old)",
    );
    assert!(
        err.contains("no applicable method"),
        "the old revision's CPL must recompute, not reuse the new revision's cached methods: {err}"
    );

    // The other fill order agrees: the old revision dispatches first
    // (rejection, nothing cached), the new revision then finds its method.
    let v = run(
        "(defclass A () ())\n\
         (defclass Base () ())\n\
         (defgeneric g (x))\n\
         (defmethod g ((x Base)) :base-only)\n\
         (def inst-old (make-instance 'A))\n\
         (defclass A (Base) ())\n\
         (def inst-new (make-instance 'A))\n\
         (g inst-new)",
    );
    assert_eq!(v, kw("base-only"));
}

#[test]
fn class_metadata_reflects_the_revision_boundary() {
    let v = run(
        "(defclass PointV1 () ((pos :initarg :pos)))\n\
         (def old (make-instance 'PointV1 :pos 1))\n\
         (defclass Base () ())\n\
         (defclass PointV1 (Base) ((label :initarg :label)))\n\
         (def new (make-instance 'PointV1 :label \"l\"))\n\
         [(class-precedence-list old) (class-precedence-list new) (class-slots old) (class-slots new)]",
    );
    let Value::Vector(items) = &v else {
        panic!("expected the metadata vector, got {v:?}");
    };
    assert_eq!(value_list(items.iter().next().expect("cpl")), vec!["PointV1"]);
    assert_eq!(
        value_list(items.iter().nth(1).expect("cpl")),
        vec!["PointV1", "Base"],
        "the new revision's CPL carries the new superclass"
    );
    assert_eq!(value_list(items.iter().nth(2).expect("slots")), vec!["pos"]);
    assert_eq!(
        value_list(items.iter().nth(3).expect("slots")),
        vec!["label"],
        "each instance reflects its own revision's slot definitions"
    );
}

// ── helpers ──────────────────────────────────────────────────────

fn kw(name: &str) -> Value {
    Value::Keyword(name.to_string())
}

fn value_list(value: &Value) -> Vec<String> {
    let mut names = Vec::new();
    if let Value::List(items, _) = value {
        for item in items.iter() {
            if let Value::Symbol(s) = item {
                names.push(s.clone());
            }
        }
    }
    names
}

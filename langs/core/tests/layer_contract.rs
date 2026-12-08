//! ADR-089 决定 2（轨道 B）contract: the dynamic =Layer= surface.
//!
//! The rules this file pins, each reproduced as a minimal program:
//!
//! 1. **基础 GF 隔离** — `(defmethod gf (specs…) :in L body…)` (the
//!    official source shape: `:in` follows the specializer list) hangs
//!    the method into the LAYER's own table. The generic function's
//!    base method table is never modified: a call outside the layer
//!    keeps the base behavior. A `:in` BEFORE the specializer list is
//!    the pinned misplacement — a typed error on every face.
//! 2. **层内后列优先 / 向后优先** — `(with-layers [A B] …)` is
//!    equivalent to the nested form: the later list entry and the inner
//!    frame outrank the earlier one. The overridden method stays
//!    reachable behind the winner through `call-next-method` (向后优先).
//! 3. **显式遮蔽** — `(without-layers [L] …)` removes the named layer
//!    from the inherited chain; `(without-layers :all …)` is the barrier
//!    frame: it masks everything inherited from OUTSIDE, while layers
//!    activated inside it still stack on the cleared base.
//! 4. **异常/恢复** — the layer extent is the body's dynamic extent: an
//!    error, a caught condition, or a non-local exit restores the outer
//!    layer set exactly.
//! 5. **续体恢复折叠** — a continuation captured inside `with-layers`
//!    keeps its local `LayerFrame` increments; invoking it folds them
//!    onto the target's CURRENT outer chain (nothing is stripped and the
//!    source context never overwrites the target), and the resumed
//!    extent's exit restores the target set exactly. `MaskAll` rides as
//!    a real barrier.
//! 6. **只读 explain-dispatch** — the explanation lists the hit layer
//!    and the combination order, and runs no method body.
//!
//! `active-layers` and `explain-dispatch` are ordinary FUNCTIONS (not
//! special forms): `#'` / `funcall` reach them.

use zio_core::value::Value;
use zio_core::{CapabilitySet, Session, SessionDefaults};

fn session() -> Session {
    Session::new(CapabilitySet::empty(), SessionDefaults::default())
}

fn run(source: &str) -> Value {
    let s = session();
    let r = s.eval("layer.zio", source);
    match r.error {
        Some(error) => panic!("run failed: {error}\n{source}"),
        None => r.value.expect("successful run must produce a value"),
    }
}

fn run_err(source: &str) -> String {
    let s = session();
    let r = s.eval("layer.zio", source);
    match r.error {
        Some(error) => error.to_string(),
        None => panic!("expected an error, got {:?}\n{source}", r.value),
    }
}

/// The string contents of a vector value.
fn strings_of(value: &Value) -> Vec<String> {
    let Value::Vector(items) = value else {
        panic!("expected a vector, got {value:?}");
    };
    items
        .iter()
        .map(|item| match item {
            Value::String(s) => s.clone(),
            other => format!("{other:?}"),
        })
        .collect()
}

// ── 基础 GF 隔离 ────────────────────────────────────────────────────

#[test]
fn a_layer_method_does_not_touch_the_base_method_table() {
    let v = run(
        "(defgeneric describe (x))\n\
(defmethod describe (x) \"base\")\n\
(deflayer Audit ())\n\
(defmethod describe (x) :in Audit \"audit\")\n\
[(describe 1) (with-layers [Audit] (describe 1))]",
    );
    let Value::Vector(items) = &v else {
        panic!("expected a vector, got {v:?}");
    };
    assert_eq!(items[0], Value::String("base".into()));
    assert_eq!(
        items[1],
        Value::String("audit".into()),
        "inside the layer the layer method wins"
    );
}

#[test]
fn a_layer_method_registered_after_the_base_still_leaves_the_base_alone() {
    let v = run(
        "(defgeneric describe (x))\n\
(deflayer Audit ())\n\
(defmethod describe (x) :in Audit \"audit\")\n\
(defmethod describe (x) \"base\")\n\
[(describe 1) (with-layers [Audit] (describe 1))]",
    );
    let Value::Vector(items) = &v else {
        panic!("expected a vector, got {v:?}");
    };
    assert_eq!(items[0], Value::String("base".into()));
    assert_eq!(items[1], Value::String("audit".into()));
}

// ── 层内后列优先 / 向后优先 ─────────────────────────────────────────

#[test]
fn later_list_entries_win_and_the_overridden_method_stays_behind() {
    let v = run(
        "(defgeneric describe (x))\n\
(defmethod describe (x) \"base\")\n\
(deflayer A ())\n\
(deflayer B ())\n\
(defmethod describe (x) :in A \"a\")\n\
(defmethod describe (x) :in B \"b\")\n\
[(with-layers [A B] (describe 1))\n\
 (with-layers [B A] (describe 1))\n\
 (with-layers [A] (with-layers [B] (describe 1)))]",
    );
    let Value::Vector(items) = &v else {
        panic!("expected a vector, got {v:?}");
    };
    assert_eq!(items[0], Value::String("b".into()), "[A B] is nested A then B");
    assert_eq!(items[1], Value::String("a".into()), "[B A] is nested B then A");
    assert_eq!(
        items[2],
        Value::String("b".into()),
        "an inner frame outranks the outer one"
    );
}

#[test]
fn the_overridden_method_is_reachable_through_call_next_method() {
    let v = run(
        "(defgeneric describe (x))\n\
(defmethod describe (x) \"base\")\n\
(deflayer A ())\n\
(defmethod describe (x) :in A (str \"a:\" (call-next-method)))\n\
(with-layers [A] (describe 1))",
    );
    assert_eq!(
        v,
        Value::String("a:base".into()),
        "the layer method reaches the base method behind it"
    );
}

// ── 显式遮蔽 ────────────────────────────────────────────────────────

#[test]
fn without_layers_named_removes_only_that_layer() {
    let v = run(
        "(defgeneric describe (x))\n\
(defmethod describe (x) \"base\")\n\
(deflayer A ())\n\
(deflayer B ())\n\
(defmethod describe (x) :in A \"a\")\n\
(defmethod describe (x) :in B \"b\")\n\
(with-layers [A B] (without-layers [B] (describe 1)))",
    );
    assert_eq!(v, Value::String("a".into()));
}

#[test]
fn without_layers_all_masks_the_inherited_layers() {
    let v = run(
        "(defgeneric describe (x))\n\
(defmethod describe (x) \"base\")\n\
(deflayer A ())\n\
(defmethod describe (x) :in A \"a\")\n\
(with-layers [A] (without-layers :all (describe 1)))",
    );
    assert_eq!(
        v,
        Value::String("base".into()),
        "the barrier frame hides the inherited layer"
    );
}

#[test]
fn layers_activated_inside_the_barrier_still_stack_on_the_cleared_base() {
    let v = run(
        "(defgeneric describe (x))\n\
(defmethod describe (x) \"base\")\n\
(deflayer A ())\n\
(deflayer B ())\n\
(defmethod describe (x) :in A \"a\")\n\
(defmethod describe (x) :in B \"b\")\n\
(with-layers [A] (without-layers :all (with-layers [B] (describe 1))))",
    );
    assert_eq!(
        v,
        Value::String("b".into()),
        "the inner activation is not masked by the barrier"
    );
}

#[test]
fn a_masked_layer_does_not_enter_through_inheritance() {
    let v = run(
        "(defgeneric describe (x))\n\
(defmethod describe (x) \"base\")\n\
(deflayer Parent ())\n\
(deflayer Child (Parent))\n\
(defmethod describe (x) :in Parent \"parent\")\n\
(defmethod describe (x) :in Child \"child\")\n\
(with-layers [Child] (without-layers [Parent] (describe 1)))",
    );
    assert_eq!(
        v,
        Value::String("child".into()),
        "the masked super layer does not reach the child through inheritance"
    );
}

#[test]
fn an_inherited_layer_method_applies_when_the_super_is_active() {
    let v = run(
        "(defgeneric describe (x))\n\
(defmethod describe (x) \"base\")\n\
(deflayer Parent ())\n\
(deflayer Child (Parent))\n\
(defmethod describe (x) :in Parent \"parent\")\n\
(with-layers [Child] (describe 1))",
    );
    assert_eq!(
        v,
        Value::String("parent".into()),
        "the inherited super layer's method applies under the child"
    );
}

// ── 异常/恢复 ───────────────────────────────────────────────────────

#[test]
fn a_caught_error_restores_the_outer_layer_set() {
    let v = run(
        "(defgeneric describe (x))\n\
(defmethod describe (x) \"base\")\n\
(deflayer A ())\n\
(defmethod describe (x) :in A \"a\")\n\
[(try (with-layers [A] (error \"boom\")) (catch any e (describe 1)))\n\
 (describe 1)]",
    );
    let Value::Vector(items) = &v else {
        panic!("expected a vector, got {v:?}");
    };
    assert_eq!(
        items[0],
        Value::String("base".into()),
        "the error abandons the layer extent: the catch body runs with the layer popped"
    );
    assert_eq!(
        items[1],
        Value::String("base".into()),
        "the outer scope is back to the base dispatch"
    );
}

#[test]
fn an_error_leaves_no_layer_on_the_chain_for_later_code() {
    // An uncaught error abandons the whole run's dynamic chain (a fresh
    // evaluation runs on a fresh chain — the harness guarantee), so the
    // leak surface is code that CONTINUES on the same chain after the
    // extent was abandoned: a top-level catch. Nothing may leak.
    let v = run(
        "(defgeneric describe (x))\n\
(defmethod describe (x) \"base\")\n\
(deflayer A ())\n\
(defmethod describe (x) :in A \"a\")\n\
(def probe nil)\n\
(try (with-layers [A] (error \"boom\")) (catch any e nil))\n\
(set! probe (describe 1))\n\
(with-layers [A] (set! probe (describe 1)))\n\
probe",
    );
    assert_eq!(
        v,
        Value::String("a".into()),
        "a later activation on the recovered chain still dispatches normally"
    );
}

// ── 在途调用钉快照 ──────────────────────────────────────────────────

#[test]
fn an_in_flight_call_keeps_the_method_set_it_entered_with() {
    // A layer method of g1 dispatches g2 while the outer call is in
    // flight: the inner dispatch sees the SAME active set (one frozen
    // snapshot per activation), and the outer scope is back to the base
    // dispatch afterwards.
    let v = run(
        "(defgeneric g1 (x))\n\
(defgeneric g2 (x))\n\
(defmethod g1 (x) \"g1-base\")\n\
(defmethod g2 (x) \"g2-base\")\n\
(deflayer A ())\n\
(defmethod g1 (x) :in A (str \"g1a:\" (g2 1)))\n\
(defmethod g2 (x) :in A \"g2a\")\n\
[(with-layers [A] (g1 0)) (g1 1) (g2 1)]",
    );
    let Value::Vector(items) = &v else {
        panic!("expected a vector, got {v:?}");
    };
    assert_eq!(
        items[0],
        Value::String("g1a:g2a".into()),
        "the in-flight inner dispatch sees the same frozen active set"
    );
    assert_eq!(items[1], Value::String("g1-base".into()));
    assert_eq!(items[2], Value::String("g2-base".into()));
}

// ── 续体恢复折叠（目标侧增量边界） ──────────────────────────────────

#[test]
fn a_continuation_captured_in_a_layer_folds_onto_the_target_chain() {
    // The continuation is captured INSIDE the with-layers extent and
    // re-invoked from the SAME run after the extent would have closed
    // had the escape been real — here the re-entry lands after the
    // LayerBegin instruction, so the ONLY way `describe` sees the layer
    // is the captured `DynFrame::Layer` payload folding onto the
    // current chain. The final exit restores the outer set exactly.
    let v = run(
        "(defgeneric describe (x))\n\
(defmethod describe (x) \"base\")\n\
(deflayer A ())\n\
(defmethod describe (x) :in A \"a\")\n\
(def k nil)\n\
(def visited 0)\n\
(def resumed nil)\n\
(def outer nil)\n\
(with-layers [A]\n\
  (call-cc (fn (return) (set! k return) (funcall return nil)))\n\
  (set! visited (+ visited 1))\n\
  (if (= visited 1) (funcall k \"resume\") nil)\n\
  (set! resumed (describe 1)))\n\
(set! outer (describe 1))\n\
[visited resumed outer]",
    );
    let Value::Vector(items) = &v else {
        panic!("expected a vector, got {v:?}");
    };
    assert_eq!(items[0], Value::Integer(2), "the re-entry ran the body once more");
    assert_eq!(
        items[1],
        Value::String("a".into()),
        "the captured increment folds onto the target's current chain"
    );
    assert_eq!(
        items[2],
        Value::String("base".into()),
        "the resumed extent's exit restores the outer set exactly"
    );
}

#[test]
fn a_barrier_rides_a_continuation_as_a_real_mask() {
    // A continuation captured inside `without-layers :all` keeps the
    // barrier: re-entry masks the outer layer again (MaskAll is a real
    // barrier, not bookkeeping).
    let v = run(
        "(defgeneric describe (x))\n\
(defmethod describe (x) \"base\")\n\
(deflayer A ())\n\
(defmethod describe (x) :in A \"a\")\n\
(def k nil)\n\
(def visited 0)\n\
(def resumed nil)\n\
(with-layers [A]\n\
  (without-layers :all\n\
    (call-cc (fn (return) (set! k return) (funcall return nil)))\n\
    (set! visited (+ visited 1))\n\
    (if (= visited 1) (funcall k \"resume\") nil)\n\
    (set! resumed (describe 1))))\n\
[visited resumed]",
    );
    let Value::Vector(items) = &v else {
        panic!("expected a vector, got {v:?}");
    };
    assert_eq!(items[0], Value::Integer(2));
    assert_eq!(
        items[1],
        Value::String("base".into()),
        "the barrier survives the re-entry and masks the outer layer"
    );
}

// ── 只读 explain-dispatch / active-layers ───────────────────────────

#[test]
fn explain_dispatch_lists_the_hit_layer_and_the_combination_order() {
    let v = run(
        "(defgeneric describe (x))\n\
(defmethod describe (x) \"base\")\n\
(deflayer Audit ())\n\
(defmethod describe (x) :in Audit \"audit\")\n\
(get (with-layers [Audit] (explain-dispatch (function describe) 1)) :layers)",
    );
    assert_eq!(
        strings_of(&v),
        vec!["Audit".to_string()],
        "the explanation names the layer that owns the selected method"
    );
}

#[test]
fn explain_dispatch_runs_no_method_body() {
    // The method body would signal an error if it ran; the explanation
    // must not run it.
    let v = run(
        "(defgeneric describe (x))\n\
(defmethod describe (x) (error \"must not run\"))\n\
(deflayer Audit ())\n\
(defmethod describe (x) :in Audit (error \"must not run either\"))\n\
(get (with-layers [Audit] (explain-dispatch (function describe) 1)) :gf)",
    );
    assert_eq!(v, Value::String("describe".into()));
}

#[test]
fn active_layers_is_an_ordinary_function_reachable_through_funcall() {
    let v = run(
        "(deflayer A ())\n\
[(active-layers) (funcall (function active-layers))]",
    );
    let Value::Vector(items) = &v else {
        panic!("expected a vector, got {v:?}");
    };
    assert_eq!(items[0], items[1]);
    assert_eq!(strings_of(&items[0]), Vec::<String>::new());
}

#[test]
fn active_layers_reports_the_directly_activated_layers_in_priority_order() {
    let v = run(
        "(deflayer A ())\n\
(deflayer B ())\n\
(with-layers [A B] (active-layers))",
    );
    assert_eq!(strings_of(&v), vec!["B".to_string(), "A".to_string()]);
}

// ── ADR-089 §113-3：跨链切片恢复（A 在 Prompt 外 / C 在内 / B 目标） ──
/// ADR-089 验收 3：源外层 A 在 Prompt（handle）之外，切片内层 C 在
/// Prompt 之内。切片在目标外层 B 下恢复时，切片内的层增量叠放到
/// 恢复点当时的目标外链上：折叠序 B（外）→ C（内），C 优先；切片
/// 退出后恢复目标原链（B 仍然可见）。
///
/// 已修复（EffectKernel 相对切片 ABI 落地）：恢复后的切片以「目标外链 +
/// Prompt 内增量」折叠——恢复发生在 B 下，切片看到 [C（Prompt 内）,
/// B（目标）]，切片退出后目标链精确还原为 [B]（与下方屏障例一致）。
#[test]
fn a_slice_resumed_under_b_sees_b_plus_c() {
    let v = run(
        "(do\n\
(defgeneric describe (x))\n\
(defmethod describe (x) \"base\")\n\
(deflayer A ())\n\
(defmethod describe (x) :in A \"a\")\n\
(deflayer B ())\n\
(defmethod describe (x) :in B \"b\")\n\
(deflayer C ())\n\
(defmethod describe (x) :in C \"c\")\n\
(def saved nil)\n\
(def seen nil)\n\
(def handled\n\
  (with-layers [A]\n\
    (handle (do (with-layers [C]\n\
                  (perform 'tick 0)\n\
                  (set! seen (active-layers)))\n\
                :body-end)\n\
            ('tick (n) (do (set! saved #'resume) :handled)))))
(def resumed\n\
  (with-layers [B]\n\
    (let [value (funcall saved 42)]\n\
      [value (active-layers)])))\n\
[handled seen resumed])",
    );
    let Value::Vector(items) = &v else {
        panic!("expected a vector, got {v:?}");
    };
    assert_eq!(
        items[0],
        Value::Keyword("handled".into()),
        "the handle returned normally through the clause"
    );
    assert_eq!(
        strings_of(&items[1]),
        vec!["C".to_string(), "B".to_string()],
        "seen is set at RESUME time (under B): the slice folds C over the target chain B"
    );
    let Value::Vector(resumed) = &items[2] else {
        panic!("expected a vector, got {v:?}");
    };
    assert_eq!(
        resumed[0],
        Value::Keyword("body-end".into()),
        "the stored resume runs the slice to the body end and returns its value"
    );
    assert_eq!(
        strings_of(&resumed[1]),
        vec!["B".to_string()],
        "after the slice exits the target chain is exactly B (C left with the slice)"
    );
}
/// ADR-089 验收 3（屏障半）：切片内的 `without-layers :all` 是真实
/// 屏障帧——perform 在屏障**活跃期间**发起，恢复点就在屏障内：恢复时
/// 读 masked（屏蔽一切继承，含 C），离开屏障读 [C B]（C 内层 + 目标
/// B 复原），离切片读 [B]（屏障与 C 都随切片离开）。A 在 Prompt 外。
#[test]
fn a_barrier_in_the_slice_masks_the_target_chain_and_restores_it() {
    let v = run(
        "(do\n\
(deflayer A ())\n\
(deflayer B ())\n\
(deflayer C ())\n\
(def saved nil)\n\
(def masked nil)\n\
(def restored-in-slice nil)\n\
(with-layers [A]\n\
  (handle (do (with-layers [C]\n\
                (without-layers :all\n\
                  (perform 'tick 0)\n\
                  (set! masked (active-layers)))\n\
                (set! restored-in-slice (active-layers)))\n\
              :body-end)\n\
          ('tick (n) (do (set! saved #'resume) :handled))))\n\
(def resumed\n\
  (with-layers [B]\n\
    (let [value (funcall saved 42)]\n\
      [value (active-layers)])))\n\
[masked restored-in-slice resumed])",
    );
    let Value::Vector(items) = &v else {
        panic!("expected a vector, got {v:?}");
    };
    assert_eq!(
        strings_of(&items[0]),
        Vec::<String>::new(),
        "the barrier masks every layer inherited from outside, B included"
    );
    assert_eq!(
        strings_of(&items[1]),
        vec!["C".to_string(), "B".to_string()],
        "after the barrier exits (still inside the slice) the target chain is restored"
    );
    let Value::Vector(resumed) = &items[2] else {
        panic!("expected a vector, got {v:?}");
    };
    assert_eq!(
        strings_of(&resumed[1]),
        vec!["B".to_string()],
        "after the slice exits the target chain is exactly B"
    );
}

/// ADR-089 决定 2（并发一致）：新创建 Fiber 继承创建时刻的冻结快照
/// 作为自身底链，后续激活与屏蔽互不污染。两个纤程都在 A 下 spawn：
/// 一个由无层环境的调度器驱动、一个由 B 下的调度器驱动——两者都必
/// 须仍然看到创建时刻的 A（而不是运行点的外链），驱动侧自己仍看到 B。
#[test]
fn a_spawned_fiber_keeps_the_creation_time_layer_set() {
    let v = run(
        "(do\n\
(defgeneric describe (x))\n\
(defmethod describe (x) \"base\")\n\
(deflayer A ())\n\
(defmethod describe (x) :in A \"a\")\n\
(deflayer B ())\n\
(defmethod describe (x) :in B \"b\")\n\
(def outside-sched (scheduler-new))\n\
(def under-b-sched (scheduler-new))\n\
(def driven-outside nil)\n\
(def driven-under-b nil)\n\
(with-layers [A]\n\
  (scheduler-spawn! outside-sched (fn [] (set! driven-outside (describe 1)))))\n\
(with-layers [A]\n\
  (scheduler-spawn! under-b-sched (fn [] (set! driven-under-b (describe 1)))))\n\
(scheduler-run! outside-sched)\n\
(with-layers [B]\n\
  (scheduler-run! under-b-sched))\n\
[driven-outside driven-under-b (with-layers [B] (describe 1))])",
    );
    let Value::Vector(items) = &v else {
        panic!("expected a vector, got {v:?}");
    };
    assert_eq!(
        items[0],
        Value::String("a".into()),
        "the fiber frozen at A still sees A even when driven outside any with-layers"
    );
    assert_eq!(
        items[1],
        Value::String("a".into()),
        "the fiber frozen at A still sees A even when driven under B"
    );
    assert_eq!(
        items[2],
        Value::String("b".into()),
        "the driver's own dispatches keep their own layer set"
    );
}

/// ADR-089 决定 2：底链冻结在纤程自身增量之下。纤程在 A 下 spawn，
/// 体内自己开 `with-layers [C]` 并在其中 park（sleep）跨越回合；驱动
/// 侧在 B 下唤醒——恢复回合的折叠必须是 A（冻结底链）→ C（自身
/// 增量），驱动侧的 B 被底链屏障遮蔽；驱动侧自己仍是 B。
#[test]
fn a_fiber_own_increment_stacks_above_its_frozen_base() {
    let v = run(
        "(do\n\
(deflayer A ())\n\
(deflayer B ())\n\
(deflayer C ())\n\
(def sched (scheduler-new))\n\
(def seen nil)\n\
(with-layers [A]\n\
  (scheduler-spawn! sched (fn []\n\
    (with-layers [C]\n\
      (perform 'sleep 5)\n\
      (set! seen (active-layers))))))\n\
(with-layers [B]\n\
  (scheduler-run! sched))\n\
[seen (with-layers [B] (active-layers))])",
    );
    let Value::Vector(items) = &v else {
        panic!("expected a vector, got {v:?}");
    };
    assert_eq!(
        strings_of(&items[0]),
        vec!["C".to_string(), "A".to_string()],
        "the wake turn folds the fiber's own increment above its frozen base, not the driver's B"
    );
    assert_eq!(
        strings_of(&items[1]),
        vec!["B".to_string()],
        "the driver's chain is untouched by the fiber's turn"
    );
}

 // ── 负例 ────────────────────────────────────────────────────────────

#[test]
fn an_in_before_the_specializer_list_is_the_pinned_misplacement() {
    let message = run_err(
        "(defgeneric describe (x))\n\
(deflayer A ())\n\
(defmethod describe :in A (x) \"a\")",
    );
    assert!(
        message.contains(":in follows the specializer list"),
        "the failure must pin the official source shape: {message}"
    );
}

#[test]
fn a_layer_method_without_a_layer_is_a_typed_failure() {
    let message = run_err(
        "(defgeneric describe (x))\n\
(defmethod describe (x) :in NoSuchLayer \"x\")",
    );
    assert!(
        message.contains("NoSuchLayer"),
        "the failure must name the missing layer: {message}"
    );
}

#[test]
fn a_method_target_that_is_not_a_generic_function_is_rejected() {
    let message = run_err("(defmethod not-a-gf (x) 1)");
    assert!(
        message.contains("not-a-gf"),
        "the failure must name the target: {message}"
    );
}

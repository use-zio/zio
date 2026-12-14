//! ADR-067 合同面：future-call 的并发语义与宿主降级。
//!
//! ADR-067（`docs/design/adrs.org`，OPEN-7 裁决）把 `future-call` 从
//! ADR-012 的同步占位改判为并发原语，裁决五条：
//!
//! 1. 主语义：`future-call` 把 thunk 交给 ADR-032 调度器（fiber 执行）；
//!    返回的 future 是已启动计算的唯一句柄；`deref` park 调用 fiber 直至
//!    交付；错误存槽、`deref` 处重抛；取消传播到 thunk 的 fiber。
//! 2. 自 deref（future 所属 fiber 内 deref 自身）→ 类型化死锁错误
//!    `{:type :deadlock :future <id>}`，非阻塞挂起。
//! 3. 宿主降级条款：无调度器的宿主允许急切求值降级；deref 的可观测合同
//!    （交付值/重抛错误/未交付即错误）两面统一不变。
//! 4. `deref` 语义随 `pause_resume_contract` 一致定义 park；
//!    promise/deliver/deref 原语合同不变。
//! 5. 合同清单：并发面（host）spawn-交付、错误重抛、取消传播、自 deref
//!    死锁；降级面沿用 FIX-CONC-1 三面合同。
//!
//! 降级面（无调度器）的急切求值合同仍由 `concurrency_contract.rs` 的
//! FIX-CONC-1 三面钉绿，本文件只钉降级面的**可观测差异**（何时计算、
//! 死锁不可能）。

use zio_core::value::Value;
use zio_core::{CapabilitySet, Session, SessionDefaults};

/// Run a program on the instruction VM (the face the scheduler lives on).
fn run(source: &str) -> Result<Value, String> {
    let session = Session::new(CapabilitySet::empty(), SessionDefaults::default());
    let result = session.eval("future.zio", source);
    match result.error {
        Some(error) => Err(format!("{error}")),
        None => Ok(result.value.expect("a successful run must produce a value")),
    }
}

/// Run a program that is expected to fail, and hand back the message.
fn run_err(source: &str) -> String {
    run(source).expect_err("the program must fail")
}

/// The keywords of a log vector, in order.
fn log_of(value: &Value) -> Vec<String> {
    let Value::Vector(items) = value else {
        panic!("expected a log vector, got {value:?}");
    };
    items
        .iter()
        .map(|item| match item {
            Value::Keyword(k) => format!(":{k}"),
            Value::Nil => "nil".to_string(),
            Value::Integer(n) => format!("{n}"),
            other => format!("{other:?}"),
        })
        .collect()
}

// ── 1. spawn-交付：the future is the handle, the deref delivers ────────

/// ADR-067 §1: inside a scheduler fiber the thunk runs as a fiber of that
/// scheduler and the returned future is the only handle to the running
/// computation; the `deref` parks the calling fiber until the delivery.
#[test]
fn a_deref_in_a_scheduler_fiber_delivers_the_thunk_value() {
    let value = run(r#"(def sched (scheduler-new))
(def out (make-cell nil))
(scheduler-spawn! sched (fn ()
  (cell-set! out (deref (future-call (fn () 42))))))
(scheduler-run! sched)
(cell-get out)"#)
    .expect("the fiber must complete");
    assert_eq!(
        value,
        Value::Integer(42),
        "the deref delivers the thunk's value"
    );
}

/// The same computation on the degraded face (no scheduler) delivers the
/// same value — ADR-067 §3: the observable contract is identical, only
/// *when* the computation runs differs.
#[test]
fn the_degraded_face_delivers_the_same_value() {
    let value = run("(deref (future-call (fn () 42)))").expect("the degraded face must deliver");
    assert_eq!(value, Value::Integer(42));
}

// ── 2. park 口径：the deref parks, it does not busy-wait ────────────────

/// ADR-067 §1/§4: the `deref` parks the calling fiber (ADR-079's park row:
/// a freeze — no cleanup, no wind thunk) and the computation runs in its
/// own fiber meanwhile. The log order is the evidence: the thunk ran
/// AFTER the `future-call` returned and BETWEEN the two notes around the
/// `deref` — a busy-wait could not produce that order, and an eager
/// evaluation could not either (the thunk would have run before the
/// `future-call` returned).
#[test]
fn the_deref_parks_the_calling_fiber_while_the_thunk_runs() {
    let value = run(r#"(def sched (scheduler-new))
(def log (make-cell []))
(defun note (x) (cell-set! log (vector-conj (cell-get log) x)))
(scheduler-spawn! sched (fn ()
  (note :before-deref)
  (let ((f (future-call (fn () (note :thunk-ran) 7))))
    (note :after-future-call)
    (let ((v (deref f)))
      (note v)))))
(scheduler-run! sched)
(cell-get log)"#)
    .expect("the fiber must complete");
    assert_eq!(
        log_of(&value),
        [":before-deref", ":after-future-call", ":thunk-ran", "7"],
        "the deref suspended the fiber: the thunk ran in between, and the \
         deref resumed at its call site"
    );
}

/// ADR-079's park row on the deref park: the park is a FREEZE — the
/// fiber's dynamic extent is not unwound while it waits, and the
/// after-thunk runs only after the delivery resumed the fiber.
#[test]
fn the_deref_park_does_not_unwind_the_fiber_extent() {
    let value = run(r#"(def sched (scheduler-new))
(def log (make-cell []))
(defun note (x) (cell-set! log (vector-conj (cell-get log) x)))
(scheduler-spawn! sched (fn ()
  (let ((f (future-call (fn () (note :thunk-ran) 1))))
    (dynamic-wind
      (fn () (note :enter))
      (fn () (let ((v (deref f))) (note v)))
      (fn () (note :exit))))))
(scheduler-run! sched)
(cell-get log)"#)
    .expect("the fiber must complete");
    assert_eq!(
        log_of(&value),
        [":enter", ":thunk-ran", "1", ":exit"],
        "the park froze the extent: the after-thunk ran after the \
         delivery, not at the park"
    );
}

// ── 3. 错误重抛：the thunk's error rides the slot ───────────────────────

/// ADR-067 §1: the error is stored in the slot and rethrown at the
/// `deref` ("the error is the call's error"). The `future-call` itself
/// succeeds — the thunk ran in its own fiber — and the failure surfaces
/// where the value would have been delivered.
#[test]
fn a_failing_thunk_rethrows_its_error_at_the_deref() {
    let value = run(r#"(def sched (scheduler-new))
(def out (make-cell :none))
(def err (make-cell :none))
(scheduler-spawn! sched (fn ()
  (let ((f (future-call (fn () (error "boom")))))
    (cell-set! out :future-call-returned)
    (cell-set! out (deref f)))))
(try (scheduler-run! sched) (catch error (cell-set! err *error*)))
[(cell-get out) (cell-get err)]"#)
    .expect("the run must complete");
    let Value::Vector(items) = &value else {
        panic!("expected a vector, got {value:?}");
    };
    assert_eq!(
        items[0],
        Value::Keyword("future-call-returned".into()),
        "the future-call itself succeeded: the thunk ran in its own fiber"
    );
    let message = format!("{:?}", items[1]);
    assert!(
        message.contains("boom"),
        "the thunk's error is rethrown at the deref, got: {message}"
    );
}

// ── 4. 取消传播：the cancellation reaches the thunk's fiber ─────────────

/// ADR-067 §1: the cancellation propagates to the thunk's fiber. A
/// computed future whose fiber is harvested can never deliver, so the
/// cell is cancelled and the parked waiter wakes with the cancellation
/// instead of waiting for a delivery that will never come.
///
/// The waiter sits in a scope of its own, so the cancellation of the
/// thunk's scope harvests the thunk (and cancels the future) while the
/// waiter survives and is woken. If the waiter were not woken, the run
/// would end quietly and the recorded error would stay `:none`.
#[test]
fn cancelling_the_thunk_scope_cancels_the_future_and_wakes_the_waiter() {
    let value = run(r#"(def sched (scheduler-new))
(def thunk-scope (scope-new sched 0))
(def waiter-scope (scope-new sched 0))
(def box (make-cell nil))
(def err (make-cell :none))
(scheduler-spawn! sched (fn ()
  (scope-enter! sched thunk-scope)
  (cell-set! box (future-call (fn ()
    (scope-enter! sched thunk-scope)
    (perform 'sleep 30000)
    :never-delivered)))))
(scheduler-spawn! sched (fn ()
  (scope-enter! sched waiter-scope)
  (deref (cell-get box))))
(scheduler-spawn! sched (fn ()
  (perform 'sleep 30)
  (scope-cancel! sched thunk-scope)))
(try (scheduler-run! sched) (catch error (cell-set! err *error*)))
(cell-get err)"#)
    .expect("the run must complete");
    let message = format!("{value:?}");
    assert!(
        message.contains("cancel"),
        "the waiter must wake with the cancellation, got: {message}"
    );
}

// ── 5. 自 deref 死锁：a typed deadlock, never a hang ───────────────────

/// ADR-067 §2: the fiber that computes a future and derefs that very
/// future gets a typed deadlock error `{:type :deadlock :future <id>}` —
/// not a blocking suspension (the delivery can never come, so waiting
/// would hang forever).
#[test]
fn a_self_deref_is_a_typed_deadlock_not_a_hang() {
    let value = run(r#"(def sched (scheduler-new))
(def box (make-cell nil))
(def out (make-cell :none))
(scheduler-spawn! sched (fn ()
  (let ((f (future-call (fn () (deref (cell-get box))))))
    (cell-set! box f)
    (cell-set! out (try (deref f) (catch error e e))))))
(scheduler-run! sched)
(cell-get out)"#)
    .expect("the run must complete");
    let Value::Map(object) = &value else {
        panic!("expected the error object, got {value:?}");
    };
    assert_eq!(
        object.get(&Value::Keyword("type".into())),
        Some(&Value::String("deadlock".into())),
        "the deadlock error object names its type"
    );
    match object.get(&Value::Keyword("future".into())) {
        Some(Value::Integer(id)) => assert!(*id > 0, "the deadlock names the future: {id}"),
        other => panic!("the deadlock names the future it is about, got {other:?}"),
    }
    let message = format!("{value:?}");
    assert!(
        message.contains("deadlock"),
        "the message says what happened, got: {message}"
    );
}

/// ADR-067 §2 again, from the other side: a deref of a future that is
/// merely *not* the caller's own never deadlocks — it parks and waits
/// for the delivery. Only the self-deref is a deadlock.
#[test]
fn a_deref_of_another_fiber_future_is_not_a_deadlock() {
    let value = run(r#"(def sched (scheduler-new))
(def out (make-cell nil))
(scheduler-spawn! sched (fn ()
  (cell-set! out (deref (future-call (fn () 5))))))
(scheduler-run! sched)
(cell-get out)"#)
    .expect("the fiber must complete");
    assert_eq!(value, Value::Integer(5), "a cross-fiber deref delivers");
}

// ── 6. 跨 scheduler 归属：a foreign future is never parked on ──────────

/// ADR-067 §1 (the future belongs to the scheduler that runs its fiber):
/// a `deref` may only park on a future the current scheduler can actually
/// complete. A future owned by another scheduler is not parked on — the
/// deref reports the situation instead of parking forever.
///
/// The fixture leaves a genuinely *pending* future behind: two fibers of
/// the owner scheduler each start a future whose thunk waits for the
/// other one, so neither ever delivers and the owner's run ends
/// quiescent with both futures pending. The foreign scheduler then
/// derefs one of them.
#[test]
fn a_future_of_another_scheduler_is_never_parked_on() {
    let value = run(r#"(def owner (scheduler-new))
(def other (scheduler-new))
(def b1 (make-cell nil))
(def b2 (make-cell nil))
(scheduler-spawn! owner (fn ()
  (cell-set! b1 (future-call (fn () (deref (cell-get b2)))))))
(scheduler-spawn! owner (fn ()
  (cell-set! b2 (future-call (fn () (deref (cell-get b1)))))))
(scheduler-run! owner)
(def out (make-cell :none))
(scheduler-spawn! other (fn ()
  (cell-set! out (try (deref (cell-get b1)) (catch error *error*)))))
(scheduler-run! other)
(cell-get out)"#)
    .expect("the run must complete");
    let message = format!("{value:?}");
    assert!(
        message.contains("cannot complete it"),
        "a foreign future must not park the deref, got: {message}"
    );
    assert!(
        !message.contains(":none"),
        "the deref must report the situation instead of parking, got: {message}"
    );
}

// ── 7. 降级面：no scheduler, eager evaluation ─────────────────────────

/// ADR-067 §3: without a scheduler the host degrades to eager evaluation.
/// The observable difference is *when* the computation runs: on the
/// degraded face the thunk runs during the `future-call` itself, so the
/// log shows the computation BEFORE the call returns — the opposite of
/// the concurrent face.
#[test]
fn the_degraded_face_computes_eagerly() {
    let value = run(r#"(def log (make-cell []))
(defun note (x) (cell-set! log (vector-conj (cell-get log) x)))
(def f (future-call (fn () (note :computed) 42)))
(note :after-future-call)
[(cell-get log) (deref f)]"#)
    .expect("the degraded face must deliver");
    let Value::Vector(items) = &value else {
        panic!("expected a vector, got {value:?}");
    };
    assert_eq!(
        log_of(&items[0]),
        [":computed", ":after-future-call"],
        "the degraded face computes during the future-call"
    );
    assert_eq!(
        items[1],
        Value::Integer(42),
        "the degraded face delivers the same value"
    );
}

/// ADR-067 §3: the degraded face rethrows the same error (FIX-CONC-1's
/// three-face contract pins WHERE it surfaces: the `future-call` call
/// itself). The message is the thunk's error, unchanged.
#[test]
fn the_degraded_face_rethrows_the_same_error() {
    let message = run_err("(future-call (fn () (error \"boom\")))");
    assert!(
        message.contains("boom"),
        "the thunk's error surfaces unchanged, got: {message}"
    );
}

/// ADR-067 §3: "a deadlock is impossible" on the degraded face. The
/// future-call evaluates the thunk eagerly, so no future can exist that
/// its own thunk derefs — the deref's "not delivered" rejection is the
/// only failure a pending future can produce.
#[test]
fn the_degraded_face_cannot_deadlock() {
    let message = run_err("(deref (promise))");
    assert!(
        message.contains("not delivered"),
        "an undelivered future is an error, never a deadlock, got: {message}"
    );
    assert!(
        !message.contains("deadlock"),
        "the degraded face has no deadlock error, got: {message}"
    );
}

// ── 8. promise/deliver/deref 原语合同不变（ADR-067 §4） ────────────────

/// ADR-067 §4: the promise/deliver/deref primitive contracts are
/// unchanged — a promise is delivered by hand, the first delivery wins,
/// and a deref of a promise that was never delivered is an error (not a
/// park: a bare promise has no owning fiber to wait for).
#[test]
fn the_promise_primitives_are_unchanged() {
    let value = run("(deref (deliver (promise) 7))").expect("delivered promise");
    assert_eq!(value, Value::Integer(7));
    let value = run("(def p (promise)) (deliver p 1) (deliver p 2) (deref p)").expect("first wins");
    assert_eq!(value, Value::Integer(1), "the first delivery wins");
}

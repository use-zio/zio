//! Future/promise and CSP channel builtins.
//!
//! ADR-067: `future-call` has two faces with one observable contract.
//!
//! - the concurrent face: inside a scheduler fiber the thunk is handed
//!   to that scheduler (it runs as a fiber of its own) and the returned
//!   future is the only handle to the running computation. A `deref`
//!   parks the calling fiber until the delivery; the thunk's error is
//!   stored in the slot and rethrown at the deref; a scope cancellation
//!   propagates to the thunk's fiber.
//! - the degraded face: a host without a scheduler (a single-threaded
//!   wasm host, the AST/meta faces) evaluates the thunk eagerly on the
//!   calling thread. The observable contract is the same — the deref
//!   delivers the same value and rethrows the same error — the
//!   differences are only *when* the computation runs and that a
//!   deadlock is impossible.
//!
//! Heap note (WP-05, ADR-031): futures and channels are heap cells so the
//! collector can trace the values they hold — a queued value can reference
//! an object that references the channel, and that cycle must be visible.
//! The channel queue is a `VecDeque` (traceable in place) instead of an
//! opaque `mpsc` queue. Two observable differences from the `mpsc` shape,
//! both converting a same-thread hang into a structured error: `send!` on a
//! full bounded channel errors instead of blocking forever, and `recv!` on
//! an empty channel returns `nil` instead of blocking forever.

use crate::context::EvalEngine;
use crate::env::Env;
use crate::error::EvalError;
use crate::gc::Gc;
use crate::value::{FutureCell, FutureOwner, FutureStatus, NativeFn, NativeMetadata, Value};

// future-call 经 crate::vm::engine::call_value 统一调函数值（FIX-CONC-1）：
// 编译面函数 body 是 Sexp::Nil，只有 compiled 产物有效，手工 eval_expr 会静默求值 nil。

// ── Registration metadata (L7 第二批) ───────────────────────────────
// doc 首行 `(name args) — 中文摘要`，缩进行为说明与 `;; => 结果` 示例，
// 约定见 docs/libdoc-convention.md。future-call 有两面（ADR-067）：调度器
// 纤程里交给调度器执行，无调度器的宿主降级为急切求值；通道面向同线程
// 缓冲与宿主驱动。

static FUTURE_CALL_META: NativeMetadata = NativeMetadata {
    params: &["f"],
    rest: None,
    doc: "(future-call f) — 把 thunk f 交给调度器执行，返回这次计算的 future。
在调度器纤程里：f 作为该调度器的一个纤程运行，返回的 future 是这次计算
的唯一句柄，deref 挂起调用方纤程直至交付（ADR-067）。无调度器的宿主
（wasm 单线程、AST/meta 面）降级为急切求值：f 在当前线程上立即求值，
求值错误直接作为本次调用的错误抛出（不会被吞成 nil）。参数必须是函数。

  (future-call (fn () 42))
  ;; => #<future>（deref 得 42）",
    category: "concurrency",
};

static PROMISE_META: NativeMetadata = NativeMetadata {
    params: &[],
    rest: None,
    doc: "(promise) — 创建一个未交付的 promise（future 值）并返回。
不支持参数（多余的参数被忽略）；用 deliver 交付值，用 deref 取值。

  (def p (promise))
  ;; => #<future>",
    category: "concurrency",
};

static DELIVER_META: NativeMetadata = NativeMetadata {
    params: &["promise", "val"],
    rest: None,
    doc: "(deliver promise val) — 把值 val 交付给 promise，返回该 promise 自身。
第一个参数必须是 future/promise；重复 deliver 以第一次为准。

  (deliver (promise) 1)
  ;; => #<future>",
    category: "concurrency",
};

static DEREF_META: NativeMetadata = NativeMetadata {
    params: &["future"],
    rest: None,
    doc: "(deref future) — 返回 future 中已交付的值。
已交付立即返回；计算失败的 future 在 deref 处重抛那次调用的错误
（ADR-067）。在调度器纤程里，deref 一个尚未交付的计算型 future 会按
park 行口径挂起该纤程直至交付（取消则报取消）；未交付的 promise 没有
归属纤程可等，deref 报错而不阻塞。非 future 参数按类型拒绝。

  (deref (future-call (fn () 42)))
  ;; => 42",
    category: "concurrency",
};

static CHAN_META: NativeMetadata = NativeMetadata {
    params: &["capacity?"],
    rest: None,
    doc: "(chan capacity?) — 创建一个通道，可选容量 capacity。
不给容量即无界；容量必须是不小于 1 的整数。通道是堆上的可追踪单元，
供同线程缓冲或宿主（JS、原生嵌入器）驱动另一端。

  (def c (chan 2))
  ;; => #<channel>",
    category: "concurrency",
};

static SEND_META: NativeMetadata = NativeMetadata {
    params: &["chan", "val"],
    rest: None,
    doc: "(send! chan val) — 把值 val 放入通道 chan，返回 nil。
第一个参数必须是通道；有界通道已满时报错而不是永久阻塞（ADR-012
把同线程挂起转成结构化错误）。

  (send! c 1)
  ;; => nil",
    category: "concurrency",
};

static RECV_META: NativeMetadata = NativeMetadata {
    params: &["chan"],
    rest: None,
    doc: "(recv! chan) — 从通道 chan 取出一个值。
通道为空时返回 nil 而不是阻塞（ADR-012）；参数必须是通道。

  (recv! c)
  ;; => 队首的值，空通道为 nil",
    category: "concurrency",
};
use std::sync::Arc;

/// (future-call f) → future — ADR-067.
///
/// Two faces, one observable contract:
///
/// - the concurrent face: inside a scheduler fiber the thunk is handed
///   to that scheduler (it runs as a fiber of its own) and the returned
///   future is the only handle to the running computation. A `deref`
///   parks the calling fiber until the delivery.
/// - the degraded face: a host without a scheduler (a single-threaded
///   wasm host, the AST/meta faces) evaluates the thunk eagerly on the
///   calling thread. The observable contract is the same — the deref
///   delivers the same value and rethrows the same error — the
///   differences are only *when* the computation runs and that a
///   deadlock is impossible.
pub fn future_call_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let func = match &args[0] {
        Value::Function(f) => f.clone(),
        other => return Err(EvalError::type_error("function", other.value_type())),
    };

    let pair = Gc::new(FutureCell::new());

    // ADR-067: the concurrent face. A scheduler fiber is running on this
    // thread — the thunk becomes a fiber of that scheduler and the future
    // is the handle to it.
    if let Some(sched) = crate::vm::scheduler::current_scheduler() {
        if crate::vm::scheduler::current_fiber().is_some() {
            let (identity, scheduler) = {
                let mut state = sched.borrow_mut();
                (
                    state.spawn_future(Value::Function(func), pair.clone()),
                    state.id,
                )
            };
            pair.set_owner(FutureOwner {
                fiber: identity,
                scheduler,
            });
            return Ok(Value::Future(pair));
        }
    }

    // The degraded face (ADR-067): no scheduler to run the thunk in, so
    // it is evaluated eagerly right here.
    //
    // FIX-CONC-1: invoke through the shared call entry instead of
    // `eval_expr(&func.body)` — a compiled function's `body` is `Sexp::Nil`
    // (only its `compiled` artifact is valid), so the old path evaluated
    // nothing and deref saw nil. `call_value` dispatches compiled functions
    // to the VM, interpreted ones through `eval::apply`, and trampolines
    // tail calls (the old `.into_value()` would have panicked on TailCall).
    // Eager evaluation: an eval error IS this call's error (FIX-CONC-1's
    // three-face contract) — swallow-to-nil would hide it. The same error
    // also rides the cell's error slot, so both faces carry one error.
    match crate::vm::engine::call_value(Value::Function(func), Vec::new(), engine) {
        Ok(val) => {
            pair.deliver(val);
            Ok(Value::Future(pair))
        }
        Err(error) => {
            pair.fail(error.clone());
            Err(error)
        }
    }
}

pub fn promise_fn(_args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    let pair = Gc::new(FutureCell::new());
    Ok(Value::Future(pair))
}

pub fn deliver_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let pair = match &args[0] {
        Value::Future(p) => p.clone(),
        other => {
            return Err(EvalError::type_error(
                "future or promise",
                other.value_type(),
            ));
        }
    };
    let val = args[1].clone();
    pair.deliver(val);
    // ADR-067: a hand delivery wakes the fibers parked on the cell (a
    // `deref` park waits for exactly this).
    if let Some(sched) = crate::vm::scheduler::current_scheduler() {
        crate::vm::scheduler::wake_waiters(&sched, &pair);
    }
    Ok(Value::Future(pair))
}

pub fn deref_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    match &args[0] {
        Value::Future(pair) => match pair.status() {
            FutureStatus::Delivered => Ok(pair.value().unwrap_or(Value::Nil)),
            // ADR-067: the error slot — the thunk's error is rethrown
            // where the value would have been delivered.
            FutureStatus::Failed => Err(pair
                .failure()
                .unwrap_or_else(|| EvalError::custom("deref: the future failed"))),
            // ADR-067: cancellation propagated to the thunk's fiber — the
            // delivery will never come, so the deref reports it.
            FutureStatus::Cancelled => Err(EvalError::custom(format!(
                "deref: future {} was cancelled",
                pair.id()
            ))),
            FutureStatus::Pending => {
                // ADR-067: a computed future parks the calling fiber until
                // the delivery. A promise (no owner) keeps the ADR-012
                // contract: the deref reports the missing delivery instead
                // of blocking forever.
                if let Some(owner) = pair.owner() {
                    let scheduler_id =
                        crate::vm::scheduler::current_scheduler().map(|s| s.borrow().id);
                    match scheduler_id {
                        // The owning scheduler: the deref may park on it.
                        Some(id) if id == owner.scheduler => {
                            // The self-deref deadlock: the fiber that computes
                            // the future derefs it, so the delivery can never
                            // come. Typed, never a blocking suspension.
                            if crate::vm::scheduler::current_fiber() == Some(owner.fiber) {
                                return Err(EvalError::future_deadlock(pair.id()));
                            }
                            // Park: the VM captures the call site and the
                            // scheduler resumes this fiber when the future
                            // delivers (or fails, or is cancelled).
                            return Err(EvalError::future_park(Value::Future(pair.clone())));
                        }
                        // Another scheduler owns the future: this one cannot
                        // complete it, so parking here would hang forever.
                        Some(id) => {
                            return Err(EvalError::custom(format!(
                                "deref: future {} belongs to scheduler {} — this scheduler \
                                 ({}) cannot complete it",
                                pair.id(),
                                owner.scheduler,
                                id
                            )));
                        }
                        // No scheduler at all (the host-degradation face).
                        None => {
                            return Err(EvalError::custom(format!(
                                "deref: future {} belongs to scheduler {} — this host has no \
                                 scheduler to wait on it",
                                pair.id(),
                                owner.scheduler
                            )));
                        }
                    }
                }
                Err(EvalError::custom(
                    "deref: promise not delivered (no scheduler fiber can wait for it)",
                ))
            }
        },
        other => Err(EvalError::type_error(
            "future or promise",
            other.value_type(),
        )),
    }
}

pub fn chan_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    let capacity = if args.len() == 1 {
        match &args[0] {
            Value::Integer(n) if *n >= 1 => Some(*n as usize),
            other => {
                return Err(EvalError::type_error(
                    "integer capacity",
                    other.value_type(),
                ));
            }
        }
    } else {
        None
    };
    let pair = Gc::new(crate::value::ChannelPair::new(capacity));
    Ok(Value::Channel(pair))
}

pub fn send_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let chan = match &args[0] {
        Value::Channel(c) => c,
        other => return Err(EvalError::type_error("channel", other.value_type())),
    };
    let val = args[1].clone();
    chan.send(val)
        .map_err(|e| EvalError::custom(format!("send! error: {e}")))?;
    Ok(Value::Nil)
}

pub fn recv_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let chan = match &args[0] {
        Value::Channel(c) => c,
        other => return Err(EvalError::type_error("channel", other.value_type())),
    };
    Ok(chan.recv())
}

static VM_RUN_ISOLATED_META: NativeMetadata = NativeMetadata {
    params: &["code", "payload"],
    rest: None,
    doc: "(vm--run-isolated code payload) — 在独立 VM 实例（独立堆、全新根处理器、零父授权）中执行纯源码 `code`，传入深拷贝的可传输纯数据 `payload`（绑定为 `*task-payload*`），并校验返回值可传输后回传。拒绝父闭包、同步 chan、活动句柄、借用视图与构建区。",
    category: "concurrency",
};

/// Deeply validate and clone a pure transferable value across VM heaps.
/// Rejects parent closures, channels, futures, continuations, active handles,
/// mutable buffers/builders, byte views, and objects so no parent heap object
/// or capability can ever cross the isolation boundary.
fn clone_transferable_value(v: &Value, depth: usize) -> Result<Value, EvalError> {
    if depth > 64 {
        return Err(EvalError::custom(
            "isolation-violation: transferable payload exceeds nesting limit",
        ));
    }
    match v {
        Value::Nil => Ok(Value::Nil),
        Value::Boolean(b) => Ok(Value::Boolean(*b)),
        Value::Integer(n) => Ok(Value::Integer(*n)),
        Value::BigInt(bi) => Ok(Value::BigInt(Arc::new((**bi).clone()))),
        Value::Float(f) => Ok(Value::Float(*f)),
        Value::Rational(r) => Ok(Value::Rational(Arc::new((**r).clone()))),
        Value::Complex(c) => {
            let re = clone_transferable_value(&c.0, depth + 1)?;
            let im = clone_transferable_value(&c.1, depth + 1)?;
            Ok(Value::Complex(Arc::new((re, im))))
        }
        Value::Char(c) => Ok(Value::Char(*c)),
        Value::String(s) => Ok(Value::String(s.as_str().into())),
        Value::Symbol(s) => Ok(Value::Symbol(*s)),
        Value::Keyword(k) => Ok(Value::Keyword(*k)),
        Value::Bytes(b) => Ok(Value::Bytes(Arc::new((**b).clone()))),
        Value::Vector(items) => {
            let mut out = im::Vector::new();
            for item in items.iter() {
                out.push_back(clone_transferable_value(item, depth + 1)?);
            }
            Ok(Value::Vector(Arc::new(out)))
        }
        Value::List(pair) => {
            let mut out = im::Vector::new();
            for item in pair.items.iter() {
                out.push_back(clone_transferable_value(item, depth + 1)?);
            }
            let tail = match &pair.tail {
                Some(t) => Some(clone_transferable_value(t, depth + 1)?),
                None => None,
            };
            Ok(match tail {
                Some(t) => Value::dotted(out, t),
                None => Value::from_spine(Arc::new(out)),
            })
        }
        Value::Set(set) => {
            let mut out = Vec::with_capacity(set.len());
            for item in set.items().iter() {
                out.push(clone_transferable_value(item, depth + 1)?);
            }
            Ok(Value::set(out))
        }
        Value::Map(m) => {
            if let Some(Value::Keyword(zt)) = m.get(&Value::Keyword("zbw/type".into()))
                && (zt.as_str() == "foreign-handle" || zt.as_str() == "shm-view")
            {
                return Err(EvalError::custom(format!(
                    "isolation-violation: isolated VM rejects active foreign resource :{zt}"
                )));
            }
            let mut out = im::HashMap::new();
            for (k, val) in m.iter() {
                out.insert(
                    clone_transferable_value(k, depth + 1)?,
                    clone_transferable_value(val, depth + 1)?,
                );
            }
            Ok(Value::Map(Arc::new(out)))
        }
        Value::Function(_) | Value::NativeFunction(_) | Value::Macro(_) => Err(EvalError::custom(
            "isolation-violation: isolated VM rejects parent closure or function value",
        )),
        Value::Channel(_) => Err(EvalError::custom(
            "isolation-violation: isolated VM rejects synchronous channel across isolate boundary",
        )),
        Value::Future(_) | Value::Continuation(_) => Err(EvalError::custom(format!(
            "isolation-violation: isolated VM rejects active control handle ({})",
            v.value_type()
        ))),
        Value::ByteView(_) | Value::ByteBuilder(_) | Value::Buffer(_) => {
            Err(EvalError::custom(format!(
                "isolation-violation: isolated VM rejects mutable or borrowed byte handle ({})",
                v.value_type()
            )))
        }
        Value::OpaqueHandle(_)
        | Value::Object(_)
        | Value::Package(_)
        | Value::Condition(_)
        | Value::DsRef(_) => Err(EvalError::custom(format!(
            "isolation-violation: isolated VM rejects non-transferable value ({})",
            v.value_type()
        ))),
    }
}

pub fn vm_run_isolated_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let code = match &args[0] {
        Value::String(s) => s.as_str().to_owned(),
        other => return Err(EvalError::type_error("source string", other.value_type())),
    };
    let payload = clone_transferable_value(&args[1], 0)?;

    // Launch a genuinely fresh, independent VM context with its own heap,
    // fresh root handlers, and zero inherited capability grants.
    let child_ctx = crate::bootstrap::language_context(crate::bootstrap::ModuleRoots::empty())?;
    child_ctx.env.set("*task-payload*".into(), payload);
    let raw_result = crate::bytecode::run_source(&child_ctx, "<isolated-vm>", &code)?;
    clone_transferable_value(&raw_result, 0)
}

pub fn register(env: &Gc<Env>) {
    env.set_fn(
        "future-call".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("future-call", future_call_fn).with_metadata(&FUTURE_CALL_META),
        )),
    );
    env.set_fn(
        "promise".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("promise", promise_fn).with_metadata(&PROMISE_META),
        )),
    );
    env.set_fn(
        "deliver".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("deliver", deliver_fn).with_metadata(&DELIVER_META),
        )),
    );
    env.set_fn(
        "deref".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("deref", deref_fn).with_metadata(&DEREF_META),
        )),
    );
    env.set_fn(
        "chan".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("chan", chan_fn).with_metadata(&CHAN_META),
        )),
    );
    env.set_fn(
        "send!".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("send!", send_fn).with_metadata(&SEND_META),
        )),
    );
    env.set_fn(
        "recv!".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("recv!", recv_fn).with_metadata(&RECV_META),
        )),
    );
    env.set_fn(
        "vm--run-isolated".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("vm--run-isolated", vm_run_isolated_fn)
                .with_metadata(&VM_RUN_ISOLATED_META),
        )),
    );
}

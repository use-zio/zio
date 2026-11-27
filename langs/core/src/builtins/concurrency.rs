//! Future/promise and CSP channel builtins.
//!
//! ⚠ Synchronous placeholder semantics (ADR-012): `EvalContext` is `!Send`
//! (its `Env` chain uses `RefCell`), so nothing here spawns a thread today.
//! `future-call` evaluates eagerly on the calling thread and wraps the
//! finished value; `deref` on such a future never blocks in practice.
//! Channels work for same-thread buffering and for hosts (JS, native
//! embedders) that drive the other end. Real concurrency is a deliberate
//! future decision (see ADR-012 in docs/design/adrs.org).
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
use crate::value::{FutureCell, NativeFn, NativeMetadata, Value};

// future-call 经 crate::vm::engine::call_value 统一调函数值（FIX-CONC-1）：
// 编译面函数 body 是 Sexp::Nil，只有 compiled 产物有效，手工 eval_expr 会静默求值 nil。

// ── Registration metadata (L7 第二批) ───────────────────────────────
// doc 首行 `(name args) — 中文摘要`，缩进行为说明与 `;; => 结果` 示例，
// 约定见 docs/libdoc-convention.md。本域全部是同步占位语义（ADR-012）：
// 没有后台线程，future 在调用线程上立即求值，通道面向同线程缓冲与宿主驱动。

static FUTURE_CALL_META: NativeMetadata = NativeMetadata {
    params: &["f"],
    rest: None,
    doc: "(future-call f) — 立即在当前线程上求值 f 并把结果包成 future 返回。
同步占位实现（ADR-012）：没有后台线程，f 的求值错误直接作为本次
调用的错误抛出（不会被吞成 nil）。参数必须是函数。

  (future-call (fn [] 42))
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
已交付（含 future-call 的结果）立即返回；未交付的 promise 报错而不阻塞——
单线程运行时（ADR-012）阻塞等于永久死锁。非 future 参数按类型拒绝。

  (deref (future-call (fn [] 42)))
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

/// (future-call f) → future — SYNCHRONOUS PLACEHOLDER (ADR-012).
/// Evaluates f immediately on the calling thread and wraps the result in a
/// Future value. There is no background thread.
pub fn future_call_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let func = match &args[0] {
        Value::Function(f) => f.clone(),
        other => return Err(EvalError::type_error("function", other.value_type())),
    };

    // FIX-CONC-1: invoke through the shared call entry instead of
    // `eval_expr(&func.body)` — a compiled function's `body` is `Sexp::Nil`
    // (only its `compiled` artifact is valid), so the old path evaluated
    // nothing and deref saw nil. `call_value` dispatches compiled functions
    // to the VM, interpreted ones through `eval::apply`, and trampolines
    // tail calls (the old `.into_value()` would have panicked on TailCall).
    // Synchronous placeholder (ADR-012): f runs on this thread right now, so
    // an eval error IS this call's error — swallow-to-nil would hide it.
    let val = crate::vm::engine::call_value(Value::Function(func), Vec::new(), engine)?;
    let pair = Gc::new(FutureCell::new());
    pair.deliver(val);
    Ok(Value::Future(pair))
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
    Ok(Value::Future(pair))
}

pub fn deref_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    match &args[0] {
        Value::Future(pair) => {
            // The runtime is single-threaded (ADR-012): nothing can deliver
            // this promise while we wait, so blocking would deadlock forever.
            // Fail fast instead; delivered futures (future-call results)
            // return immediately as before.
            match pair.value() {
                Some(v) => Ok(v),
                None => Err(EvalError::custom(
                    "deref: promise not delivered (sync runtime cannot block)",
                )),
            }
        }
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

pub fn register(env: &Gc<Env>) {
    env.set(
        "future-call".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("future-call", future_call_fn).with_metadata(&FUTURE_CALL_META),
        )),
    );
    env.set(
        "promise".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("promise", promise_fn).with_metadata(&PROMISE_META),
        )),
    );
    env.set(
        "deliver".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("deliver", deliver_fn).with_metadata(&DELIVER_META),
        )),
    );
    env.set(
        "deref".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("deref", deref_fn).with_metadata(&DEREF_META),
        )),
    );
    env.set(
        "chan".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("chan", chan_fn).with_metadata(&CHAN_META),
        )),
    );
    env.set(
        "send!".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("send!", send_fn).with_metadata(&SEND_META),
        )),
    );
    env.set(
        "recv!".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("recv!", recv_fn).with_metadata(&RECV_META),
        )),
    );
}

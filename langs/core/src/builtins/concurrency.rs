//! Future/promise and CSP channel builtins.
//!
//! ⚠ Synchronous placeholder semantics (ADR-012): `EvalContext` is `!Send`
//! (its `Env` chain uses `RefCell`), so nothing here spawns a thread today.
//! `future-call` evaluates eagerly on the calling thread and wraps the
//! finished value; `deref` on such a future never blocks in practice.
//! Channels work for same-thread buffering and for hosts (JS, native
//! embedders) that drive the other end. Real concurrency is a deliberate
//! future decision — see docs/adrs.md ADR-012.
//!
//! Heap note (WP-05, ADR-031): futures and channels are heap cells so the
//! collector can trace the values they hold — a queued value can reference
//! an object that references the channel, and that cycle must be visible.
//! The channel queue is a `VecDeque` (traceable in place) instead of an
//! opaque `mpsc` queue. Two observable differences from the `mpsc` shape,
//! both converting a same-thread hang into a structured error: `send!` on a
//! full bounded channel errors instead of blocking forever, and `recv!` on
//! an empty channel returns `nil` instead of blocking forever.

use im::Vector;

use crate::context::EvalEngine;
use crate::env::Env;
use crate::error::EvalError;
use crate::gc::Gc;
use crate::value::{FutureCell, NativeFn, Value};
use std::collections::VecDeque;

/// (future-call f) → future — SYNCHRONOUS PLACEHOLDER (ADR-012).
/// Evaluates f immediately on the calling thread and wraps the result in a
/// Future value. There is no background thread.
pub fn future_call_fn(args: Vector<Value>, engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let func = match &args[0] {
        Value::Function(f) => f.clone(),
        other => return Err(EvalError::type_error("function", other.value_type())),
    };

    let pair = Gc::new(FutureCell::new());
    let env = Env::bind(&func.env, &func.params, &im::vector![])?;
    // Synchronous placeholder (ADR-012): f runs on this thread right now, so
    // an eval error IS this call's error — swallow-to-nil would hide it.
    let val = engine.eval_expr(&func.body, &env, false)?.into_value();
    pair.deliver(val);
    Ok(Value::Future(pair))
}

pub fn promise_fn(_args: Vector<Value>, _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    let pair = Gc::new(FutureCell::new());
    Ok(Value::Future(pair))
}

pub fn deliver_fn(args: Vector<Value>, _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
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

pub fn deref_fn(args: Vector<Value>, _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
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

pub fn chan_fn(args: Vector<Value>, _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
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

pub fn send_fn(args: Vector<Value>, _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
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

pub fn recv_fn(args: Vector<Value>, _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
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
        Value::NativeFunction(NativeFn::new("future-call", future_call_fn)),
    );
    env.set(
        "promise".into(),
        Value::NativeFunction(NativeFn::new("promise", promise_fn)),
    );
    env.set(
        "deliver".into(),
        Value::NativeFunction(NativeFn::new("deliver", deliver_fn)),
    );
    env.set(
        "deref".into(),
        Value::NativeFunction(NativeFn::new("deref", deref_fn)),
    );
    env.set(
        "chan".into(),
        Value::NativeFunction(NativeFn::new("chan", chan_fn)),
    );
    env.set(
        "send!".into(),
        Value::NativeFunction(NativeFn::new("send!", send_fn)),
    );
    env.set(
        "recv!".into(),
        Value::NativeFunction(NativeFn::new("recv!", recv_fn)),
    );
}

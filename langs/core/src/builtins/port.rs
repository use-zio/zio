//! Port builtins (Port spec, 2026-11-03): handle-typed byte endpoints.

use std::sync::Arc;

use im::Vector;

use crate::context::EvalEngine;
use crate::env::Env;
use crate::error::EvalError;
use crate::io::{PortMode, PortState};
use crate::value::{NativeFn, Value};

use parking_lot::Mutex;

fn port_value(args: &Vector<Value>, _what: &str) -> Result<Arc<Mutex<PortState>>, EvalError> {
    match &args[0] {
        Value::Port(p) => Ok(p.clone()),
        other => Err(EvalError::type_error("port", other.value_type())),
    }
}

fn engine_byte_io<'a>(
    engine: &'a dyn EvalEngine,
    what: &str,
) -> Result<&'a dyn crate::io::ByteFileHost, EvalError> {
    engine.byte_io().ok_or_else(|| {
        EvalError::custom(format!(
            "{what}: host does not grant byte-level file access"
        ))
    })
}

fn path_arg(args: &Vector<Value>) -> Result<String, EvalError> {
    match &args[0] {
        Value::String(s) => Ok(s.clone()),
        other => Err(EvalError::type_error("string", other.value_type())),
    }
}

pub fn port_open_read_fn(args: Vector<Value>, engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let path = path_arg(&args)?;
    let state = engine_byte_io(engine, "port-open-read")?
        .open_port(&path, PortMode::Read)
        .map_err(|e| match e {
            err @ EvalError::CapabilityDenied { .. } => err,
            other => EvalError::custom(format!("port-open-read error: {other}")),
        })?;
    Ok(Value::Port(Arc::new(Mutex::new(state))))
}

pub fn port_open_write_fn(
    args: Vector<Value>,
    engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let path = path_arg(&args)?;
    let state = engine_byte_io(engine, "port-open-write")?
        .open_port(&path, PortMode::Write)
        .map_err(|e| match e {
            err @ EvalError::CapabilityDenied { .. } => err,
            other => EvalError::custom(format!("port-open-write error: {other}")),
        })?;
    Ok(Value::Port(Arc::new(Mutex::new(state))))
}

pub fn port_open_append_fn(
    args: Vector<Value>,
    engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let path = path_arg(&args)?;
    let state = engine_byte_io(engine, "port-open-append")?
        .open_port(&path, PortMode::Append)
        .map_err(|e| match e {
            err @ EvalError::CapabilityDenied { .. } => err,
            other => EvalError::custom(format!("port-open-append error: {other}")),
        })?;
    Ok(Value::Port(Arc::new(Mutex::new(state))))
}

/// (port-read p len) → buffer — up to len bytes from the cursor; empty
/// buffer at EOF; the cursor advances by the bytes actually read.
pub fn port_read_fn(args: Vector<Value>, _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let port = port_value(&args, "port-read")?;
    let Value::Integer(len) = &args[1] else {
        return Err(EvalError::type_error("integer", args[1].value_type()));
    };
    if *len < 0 {
        return Err(EvalError::custom("port-read: length must be non-negative"));
    }
    let mut state = port.lock();
    let data = state.read(*len as usize)?;
    Ok(Value::Buffer(Arc::new(Mutex::new(data))))
}

/// (port-write p buf) → integer — write all bytes at the cursor.
pub fn port_write_fn(args: Vector<Value>, _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let port = port_value(&args, "port-write")?;
    let data = match &args[1] {
        Value::Buffer(b) => b.lock().clone(),
        other => return Err(EvalError::type_error("buffer", other.value_type())),
    };
    let mut state = port.lock();
    let written = state.write(&data)?;
    Ok(Value::Integer(written as i64))
}

/// (port-position p) → integer — current byte cursor.
pub fn port_position_fn(args: Vector<Value>, _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let port = port_value(&args, "port-position")?;
    let state = port.lock();
    if state.closed {
        return Err(EvalError::custom("port operation on closed port"));
    }
    Ok(Value::Integer(state.cursor as i64))
}

/// (port-close p) → :closed | :already-closed — idempotent close.
pub fn port_close_fn(args: Vector<Value>, _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let port = port_value(&args, "port-close")?;
    let mut state = port.lock();
    Ok(Value::Keyword(if state.close() {
        "closed".into()
    } else {
        "already-closed".into()
    }))
}

/// (port-closed? p) → boolean.
pub fn port_closed_fn(args: Vector<Value>, _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let port = port_value(&args, "port-closed?")?;
    Ok(Value::Boolean(port.lock().closed))
}

pub fn register(env: &Arc<Env>) {
    env.set(
        "port-open-read".into(),
        Value::NativeFunction(NativeFn::new("port-open-read", port_open_read_fn)),
    );
    env.set(
        "port-open-write".into(),
        Value::NativeFunction(NativeFn::new("port-open-write", port_open_write_fn)),
    );
    env.set(
        "port-open-append".into(),
        Value::NativeFunction(NativeFn::new("port-open-append", port_open_append_fn)),
    );
    env.set(
        "port-read".into(),
        Value::NativeFunction(NativeFn::new("port-read", port_read_fn)),
    );
    env.set(
        "port-write".into(),
        Value::NativeFunction(NativeFn::new("port-write", port_write_fn)),
    );
    env.set(
        "port-position".into(),
        Value::NativeFunction(NativeFn::new("port-position", port_position_fn)),
    );
    env.set(
        "port-close".into(),
        Value::NativeFunction(NativeFn::new("port-close", port_close_fn)),
    );
    env.set(
        "port-closed?".into(),
        Value::NativeFunction(NativeFn::new("port-closed?", port_closed_fn)),
    );
}

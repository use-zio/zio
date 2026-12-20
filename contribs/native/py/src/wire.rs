//! The binary envelope of the NDJSON protocol.
//!
//! A `Value::Buffer` has no JSON counterpart, so it crosses as the
//! reserved object `{"__zio_bytes__": "<standard base64>"}`. The bridge
//! (`contribs/python/bridge.py`) owns the other half of the contract: it
//! turns the envelope back into `bytes` inside arguments and wraps
//! `bytes`/`bytearray` results the same way. The key is reserved in both
//! directions — a user map that uses it is refused here, and a Python
//! dict that uses it is refused by the bridge — so a map can never be
//! misread as bytes, and bytes can never be misread as a map.
//!
//! Everything that is not a Buffer still goes through zio-core's strict
//! JSON profile: integers stay exact within `i64`, non-finite floats are
//! refused by name, and the tag forms for keywords, symbols and
//! rationals are unchanged. Only the container walk lives here, because a
//! Buffer can sit anywhere inside one.

use std::sync::Arc;

use serde_json::Value as Json;
use zio_core::error::EvalError;
use zio_core::im::{HashMap, Vector};
use zio_core::value::Value;

/// The reserved object key of a binary envelope.
pub(crate) const BYTES_KEY: &str = "__zio_bytes__";

/// How deep a value may nest before the boundary refuses it. Envelopes
/// live in a tree and both sides walk it recursively, so the limit is
/// fixed here instead of being left to each interpreter's recursion cap.
pub(crate) const MAX_DEPTH: usize = 64;

fn invalid(message: impl AsRef<str>) -> EvalError {
    EvalError::custom(format!("invalid-input: {}", message.as_ref()))
}

fn protocol(message: impl AsRef<str>) -> EvalError {
    EvalError::custom(format!("protocol-error: {}", message.as_ref()))
}

/// A zio value as the wire's JSON: Buffers become envelopes, everything
/// else keeps the strict JSON profile.
pub(crate) fn to_wire(value: &Value) -> Result<Json, EvalError> {
    zio_core::builtins::json::to_json(&prepare(value, 0)?)
}

/// Replace every Buffer with its envelope and refuse a user map that
/// already uses the reserved key. Core's `to_json` then does the actual
/// encoding, so the JSON profile itself is never duplicated here.
fn prepare(value: &Value, depth: usize) -> Result<Value, EvalError> {
    if depth > MAX_DEPTH {
        return Err(invalid(format!(
            "value nests deeper than the wire limit of {MAX_DEPTH}"
        )));
    }
    Ok(match value {
        Value::Buffer(bytes) => {
            let mut envelope = HashMap::new();
            envelope.insert(
                Value::String(BYTES_KEY.into()),
                Value::String(zio_core::bundle::base64_encode(&bytes.lock()).into()),
            );
            Value::Map(Arc::new(envelope))
        }
        Value::Vector(items) => Value::Vector(Arc::new(
            items
                .iter()
                .map(|item| prepare(item, depth + 1))
                .collect::<Result<Vector<Value>, EvalError>>()?,
        )),
        Value::List(lp) => Value::List(Arc::new(zio_core::ListPair {
            items: Arc::new(
                lp.items
                    .iter()
                    .map(|item| prepare(item, depth + 1))
                    .collect::<Result<Vector<Value>, EvalError>>()?,
            ),
            tail: lp.tail.clone(),
        })),
        Value::Map(items) => {
            let mut prepared = HashMap::new();
            for (key, item) in items.iter() {
                if matches!(key, Value::String(name) if name == BYTES_KEY)
                    || matches!(key, Value::Keyword(name) if name == BYTES_KEY)
                {
                    return Err(invalid(format!(
                        "reserved JSON object key: {BYTES_KEY} (it marks a binary envelope)"
                    )));
                }
                prepared.insert(key.clone(), prepare(item, depth + 1)?);
            }
            Value::Map(Arc::new(prepared))
        }
        other => other.clone(),
    })
}

/// A reply's JSON as a zio value: envelopes become Buffers, everything
/// else goes through the strict JSON profile.
pub(crate) fn from_wire(value: Json) -> Result<Value, EvalError> {
    decode(zio_core::builtins::json::from_json(value)?, 0)
}

fn decode(value: Value, depth: usize) -> Result<Value, EvalError> {
    if depth > MAX_DEPTH {
        return Err(protocol(format!(
            "python reply nests deeper than the wire limit of {MAX_DEPTH}"
        )));
    }
    Ok(match value {
        Value::Vector(items) => Value::Vector(Arc::new(
            Arc::unwrap_or_clone(items)
                .into_iter()
                .map(|item| decode(item, depth + 1))
                .collect::<Result<Vector<Value>, EvalError>>()?,
        )),
        Value::Map(items) => {
            let items = Arc::unwrap_or_clone(items);
            if items.contains_key(&Value::String(BYTES_KEY.into())) {
                return envelope(items);
            }
            let mut decoded = HashMap::new();
            for (key, item) in items {
                decoded.insert(key, decode(item, depth + 1)?);
            }
            Value::Map(Arc::new(decoded))
        }
        other => other,
    })
}

/// One binary envelope: exactly the reserved key, holding a base64 string.
fn envelope(mut items: HashMap<Value, Value>) -> Result<Value, EvalError> {
    if items.len() != 1 {
        return Err(protocol("a binary envelope must be the object's only key"));
    }
    let Some(Value::String(encoded)) = items.remove(&Value::String(BYTES_KEY.into())) else {
        return Err(protocol(
            "a binary envelope payload must be a base64 string",
        ));
    };
    let bytes = zio_core::bundle::base64_decode(&encoded)
        .map_err(|error| protocol(format!("a binary envelope payload is not base64: {error}")))?;
    Ok(Value::Buffer(Arc::new(parking_lot::Mutex::new(bytes))))
}

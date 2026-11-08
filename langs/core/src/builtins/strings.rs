//! String operation builtins.


use im::Vector;

use crate::context::EvalEngine;
use crate::env::Env;
use crate::error::EvalError;
use crate::value::{NativeFn, Value};
use crate::gc::Gc;
use std::sync::Arc;

/// (str-join separator strings...) — join strings with separator.
pub fn str_join(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() < 1 {
        return Err(EvalError::wrong_arg_count_min(1, 0));
    }
    let sep = match &args[0] {
        Value::String(s) => s.clone(),
        other => return Err(EvalError::type_error("string", format!("{other}"))),
    };
    let parts: Vec<String> = args
        .iter()
        .skip(1)
        .map(|v| match v {
            Value::String(s) => s.clone(),
            other => format!("{other}"),
        })
        .collect();
    Ok(Value::String(parts.join(&sep)))
}

/// (str-split separator string) → vector — split string on separator.
pub fn str_split(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let sep = match &args[0] {
        Value::String(s) => s.clone(),
        other => return Err(EvalError::type_error("string", format!("{other}"))),
    };
    let s = match &args[1] {
        Value::String(s) => s.clone(),
        other => return Err(EvalError::type_error("string", format!("{other}"))),
    };
    let parts: Vector<Value> = s
        .split(&sep)
        .map(|p| Value::String(p.to_string()))
        .collect();
    Ok(Value::Vector(Arc::new(parts)))
}

/// (str-trim string) → string — trim whitespace.
pub fn str_trim(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    match &args[0] {
        Value::String(s) => Ok(Value::String(s.trim().to_string())),
        other => Err(EvalError::type_error("string", format!("{other}"))),
    }
}

/// (str-contains? haystack needle) → boolean — substring check.
pub fn str_contains(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let haystack = match &args[0] {
        Value::String(s) => s.clone(),
        other => return Err(EvalError::type_error("string", format!("{other}"))),
    };
    let needle = match &args[1] {
        Value::String(s) => s.clone(),
        other => return Err(EvalError::type_error("string", format!("{other}"))),
    };
    Ok(Value::Boolean(haystack.contains(&needle)))
}

/// (str-starts-with? s prefix) → boolean.
pub fn str_starts_with(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let s = match &args[0] {
        Value::String(s_val) => s_val.clone(),
        other => return Err(EvalError::type_error("string", format!("{other}"))),
    };
    let prefix = match &args[1] {
        Value::String(p) => p.clone(),
        other => return Err(EvalError::type_error("string", format!("{other}"))),
    };
    Ok(Value::Boolean(s.starts_with(&prefix)))
}

/// (str-ends-with? s suffix) → boolean.
pub fn str_ends_with(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let s = match &args[0] {
        Value::String(s_val) => s_val.clone(),
        other => return Err(EvalError::type_error("string", format!("{other}"))),
    };
    let suffix = match &args[1] {
        Value::String(suf) => suf.clone(),
        other => return Err(EvalError::type_error("string", format!("{other}"))),
    };
    Ok(Value::Boolean(s.ends_with(&suffix)))
}

/// (char->string c) → string — the single-character string holding c.
/// ADR-033: the explicit char→string conversion; `str` keeps returning
/// the readable form ("#\a") for all values, so machine encodings that
/// need the raw scalar go through this native.
pub fn char_to_string(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    match &args[0] {
        Value::Char(c) => Ok(Value::String(c.to_string())),
        other => Err(EvalError::type_error("character", other.value_type())),
    }
}

/// (string->char s) → char — the single scalar of a one-character
/// string. Empty and multi-character strings are typed rejections
/// (ADR-033); codepoint→char conversion stays with integer->char.
pub fn string_to_char(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    match &args[0] {
        Value::String(s) => {
            let mut chars = s.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) => Ok(Value::Char(c)),
                _ => Err(EvalError::type_error(
                    "one-character string",
                    format!("{}", args[0]),
                )),
            }
        }
        other => Err(EvalError::type_error("string", other.value_type())),
    }
}

pub fn register(env: &Gc<Env>) {
    env.set(
        "char->string".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("char->string", char_to_string))),
    );
    env.set(
        "string->char".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("string->char", string_to_char))),
    );
    env.set(
        "str-join".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("str-join", str_join))),
    );
    env.set(
        "str-split".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("str-split", str_split))),
    );
    env.set(
        "str-trim".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("str-trim", str_trim))),
    );
    env.set(
        "str-contains?".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("str-contains?", str_contains))),
    );
    env.set(
        "str-starts-with?".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("str-starts-with?", str_starts_with))),
    );
    env.set(
        "str-ends-with?".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("str-ends-with?", str_ends_with))),
    );
}

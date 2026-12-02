//! Strict, deterministic JSON conversion. Object keys normalize strings and keywords only.
use crate::context::EvalEngine;
use crate::env::Env;
use crate::error::EvalError;
use crate::gc::Gc;
use crate::value::{NativeFn, NativeMetadata, Value};

// ── Registration metadata (L7 第二批) ───────────────────────────────
// doc 首行 `(name args) — 中文摘要`，缩进行为说明与 `;; => 结果` 示例，
// 约定见 docs/libdoc-convention.md。转换严格且确定：对象键只接受
// 字符串与 keyword，数值按 i64/浮点互换轮廓（WP-01，ADR-028 细则）。

static JSON_STRINGIFY_META: NativeMetadata = NativeMetadata {
    params: &["v"],
    rest: None,
    doc: "(json-stringify v) — 把值 v 编码为 JSON 字符串并返回。
对象键只接受字符串与 keyword（keyword 在数组位置按其名字编码）；
keyword/符号在对象值位置编码为 {\"$keyword\":...}/{\"$symbol\":...} 标签形式，
映射键按名排序，键冲突与 $ 前缀键被拒绝；超出 i64 的 bigint、
非有限数与不支持的类型报错。

  (json-stringify {:a 1})
  ;; => \"{\\\"a\\\":1}\"",
    category: "json",
};

static JSON_PARSE_META: NativeMetadata = NativeMetadata {
    params: &["s"],
    rest: None,
    doc: "(json-parse s) — 把 JSON 字符串 s 解码为语言值。
数组得到向量；带单个 $ 前缀键的对象还原为 keyword/符号；
能放进 i64 的整数精确解码，2^63..2^64 的整数被拒绝，其余数字按浮点。
非字符串参数按类型拒绝，解析失败带错误位置信息。

  (json-parse \"{\\\"a\\\":1}\")
  ;; => {\"a\" 1}",
    category: "json",
};
use std::sync::Arc;

pub fn to_json(value: &Value) -> Result<serde_json::Value, EvalError> {
    use num_traits::ToPrimitive;
    use serde_json::Value as Json;
    Ok(match value {
        Value::Nil => Json::Null,
        Value::Boolean(v) => Json::Bool(*v),
        Value::Integer(v) => Json::Number((*v).into()),
        // Symmetric with json-parse's documented boundary: exact within
        // i64, typed refusal beyond — never an approximate float
        // (ADR-028 细则).
        Value::BigInt(v) => match v.to_i64() {
            Some(narrow) => Json::Number(narrow.into()),
            None => {
                return Err(EvalError::custom(
                    "json-serialize: bigint beyond the 64-bit JSON profile; exchange it as a string",
                ));
            }
        },
        Value::Float(v) => Json::Number(
            serde_json::Number::from_f64(*v)
                .ok_or_else(|| EvalError::custom("JSON requires finite numbers"))?,
        ),
        Value::String(v) => Json::String(v.clone()),
        Value::List(items, _) | Value::Vector(items) => {
            Json::Array(items.iter().map(to_json).collect::<Result<_, _>>()?)
        }
        Value::Map(items) => {
            // Sort explicitly even when a consumer enables
            // serde_json/preserve_order.
            let mut ordered = std::collections::BTreeMap::new();
            for (key, value) in items {
                let key = match key {
                    Value::String(s) | Value::Keyword(s) => s.clone(),
                    other => {
                        return Err(EvalError::custom(format!(
                            "unsupported JSON object key: {}",
                            other.value_type()
                        )));
                    }
                };
                // `$` introduces the tag for a keyword or symbol in
                // *value* position. A key using it would decode back as
                // a tagged value rather than as a member of this object,
                // so it is refused where the ambiguity would start.
                if key.starts_with('$') {
                    return Err(EvalError::custom(format!(
                        "reserved JSON object key prefix: {key}"
                    )));
                }
                // A keyword or symbol sitting in value position has no
                // JSON counterpart that keeps its kind, so it is
                // tagged. A keyword as a *key* needs no tag: the key
                // position is unambiguous and every existing consumer
                // already reads it as a string.
                let encoded = match value {
                    Value::Keyword(name) => tagged("$keyword", name),
                    Value::Symbol(name) => tagged("$symbol", name),
                    other => to_json(other)?,
                };
                if ordered.insert(key.clone(), encoded).is_some() {
                    return Err(EvalError::custom(format!(
                        "colliding normalized JSON object key: {key}"
                    )));
                }
            }
            Json::Object(ordered.into_iter().collect())
        }
        // In array position a keyword is unambiguous — there is no key
        // it could be confused with — so it encodes as its plain string.
        // Tagging it would turn `[:teacher-label]` into
        // `[{"$keyword":"teacher-label"}]` and break every consumer that
        // already reads such a list.
        Value::Keyword(name) => Json::String(name.clone()),
        Value::Symbol(name) => Json::String(name.clone()),
        other => {
            return Err(EvalError::custom(format!(
                "unsupported JSON value: {}",
                other.value_type()
            )));
        }
    })
}

/// The tagged form of a keyword or symbol in JSON value position.
fn tagged(tag: &str, name: &str) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    map.insert(tag.to_string(), serde_json::Value::String(name.to_string()));
    serde_json::Value::Object(map)
}

pub fn from_json(value: serde_json::Value) -> Result<Value, EvalError> {
    use serde_json::Value as Json;
    Ok(match value {
        Json::Null => Value::Nil,
        Json::Bool(v) => Value::Boolean(v),
        // JSON numeric profile (WP-01): an integer that fits i64 arrives
        // exact; 2^63..2^64 was unambiguously written as digits, so it is
        // refused rather than silently retyped as a float; anything wider
        // serde has already reduced to an f64, which this profile treats
        // as the JSON interchange type (matching every mainstream JSON
        // consumer) — `json-stringify` round-trips those floats.
        Json::Number(v) => {
            if let Some(n) = v.as_i64() {
                Value::Integer(n)
            } else if v.is_u64() {
                return Err(EvalError::custom(
                    "JSON integer exceeds signed 64-bit range",
                ));
            } else {
                Value::Float(
                    v.as_f64()
                        .filter(|n| n.is_finite())
                        .ok_or_else(|| EvalError::custom("JSON requires finite numbers"))?,
                )
            }
        }
        Json::String(v) => Value::String(v),
        Json::Array(items) => Value::Vector(Arc::new(
            items.into_iter().map(from_json).collect::<Result<_, _>>()?,
        )),
        Json::Object(items) => {
            // Reverse the tagged encoding. An object with exactly one
            // `$`-prefixed key is a tagged keyword or symbol; a real
            // object never has one, because `to_json` refuses such a key.
            if items.len() == 1 {
                if let Some(Json::String(name)) = items.get("$keyword") {
                    return Ok(Value::Keyword(name.clone()));
                }
                if let Some(Json::String(name)) = items.get("$symbol") {
                    return Ok(Value::Symbol(name.clone()));
                }
            }
            Value::Map(
                items
                    .into_iter()
                    .map(|(k, v)| Ok((Value::String(k), from_json(v)?)))
                    .collect::<Result<_, EvalError>>()?,
            )
        }
    })
}

pub fn json_stringify_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    serde_json::to_string(&to_json(&args[0])?)
        .map(Value::String)
        .map_err(|e| EvalError::custom(format!("JSON encoding error: {e}")))
}

pub fn json_parse_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let Value::String(source) = &args[0] else {
        return Err(EvalError::type_error("string", args[0].value_type()));
    };
    let json = serde_json::from_str(source)
        .map_err(|e| EvalError::custom(format!("JSON parse error: {e}")))?;
    from_json(json)
}

pub fn register(env: &Gc<Env>) {
    env.set_fn(
        "json-stringify".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("json-stringify", json_stringify_fn).with_metadata(&JSON_STRINGIFY_META),
        )),
    );
    env.set_fn(
        "json-parse".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("json-parse", json_parse_fn).with_metadata(&JSON_PARSE_META),
        )),
    );
}

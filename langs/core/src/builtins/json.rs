//! Strict, deterministic JSON conversion (optional `json` feature, transitional Rust glue).
//!
//! Pure-Zio RFC 8259 implementation lives in `libs/zio/json.zio` (verified for byte-for-byte
//! parity in `langs/core/tests/pure_zio_libs_contract.rs`). Object keys normalize strings and
//! keywords only.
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
有理数没有保真的 JSON 数字形态（json-parse 读回浮点，1/3 没有精确浮点），
编码为 {\"$rational\":\"1/2\"} 标签形式（与 keyword/符号同一约定，可无损读回）；
超出 i64 的 bigint、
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
单个 $rational 键且文本是既约非整数的规范形（如 \"-3/4\"）时还原为精确有理数，
文本不合规范形或对象带多余键时按普通映射解析（与 keyword/符号同一纪律）；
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
        // ADR-087 决定 3: an exact rational has no JSON number form
        // that survives a round trip (json-parse reads numbers as
        // floats, and 1/3 has no exact float), so it encodes as the
        // tagged form the keyword/symbol values use — the rational
        // reads back exactly, with no value drift.
        Value::Rational(r) => tagged("$rational", &r.to_string()),
        Value::String(v) => Json::String(v.to_string()),
        seq if seq.seq_items().is_some() => Json::Array(
            seq.seq_items()
                .unwrap()
                .iter()
                .map(to_json)
                .collect::<Result<_, _>>()?,
        ),
        Value::Map(items) => {
            // Sort explicitly even when a consumer enables
            // serde_json/preserve_order.
            let mut ordered = std::collections::BTreeMap::new();
            for (key, value) in items.iter() {
                let key = match key {
                    Value::String(s) => s.to_string(),
                    Value::Keyword(s) => s.to_string(),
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
                    Value::Keyword(name) => tagged("$keyword", name.as_str()),
                    Value::Symbol(name) => tagged("$symbol", name.as_str()),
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
        Value::Keyword(name) => Json::String(name.to_string()),
        Value::Symbol(name) => Json::String(name.to_string()),
        other => {
            return Err(EvalError::custom(format!(
                "unsupported JSON value: {}",
                other.value_type()
            )));
        }
    })
}

/// Read a canonical rational display ("-3/4") back as the exact
/// value. `None` for anything that is not one — a plain string stays
/// a plain string.
fn rational_from_display(text: &str) -> Option<num_rational::Ratio<num_bigint::BigInt>> {
    let (numerator, denominator) = text.split_once('/')?;
    if numerator.is_empty() || denominator.is_empty() {
        return None;
    }
    let numerator: num_bigint::BigInt = numerator.parse().ok()?;
    let denominator: num_bigint::BigInt = denominator.parse().ok()?;
    if denominator == num_bigint::BigInt::from(0u8) {
        return None;
    }
    let ratio = num_rational::Ratio::new(numerator, denominator);
    // The canonical form is the reduced one: "2/4" is not a rational
    // display, it is two numbers around a slash.
    if ratio.to_string() != text {
        return None;
    }
    Some(ratio)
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
        Json::String(v) => Value::String(v.into()),
        Json::Array(items) => Value::Vector(Arc::new(
            items.into_iter().map(from_json).collect::<Result<_, _>>()?,
        )),
        Json::Object(items) => {
            // Reverse the tagged encoding. An object with exactly one
            // `$`-prefixed key is a tagged keyword or symbol; a real
            // object never has one, because `to_json` refuses such a key.
            if items.len() == 1 {
                if let Some(Json::String(name)) = items.get("$keyword") {
                    return Ok(Value::Keyword(name.into()));
                }
                if let Some(Json::String(name)) = items.get("$symbol") {
                    return Ok(Value::Symbol(name.into()));
                }
                if let Some(Json::String(display)) = items.get("$rational") {
                    if let Some(rational) = rational_from_display(display) {
                        return Ok(Value::Rational(Arc::new(rational)));
                    }
                }
            }
            Value::Map(Arc::new(
                items
                    .into_iter()
                    .map(|(k, v)| Ok((Value::String(k.into()), from_json(v)?)))
                    .collect::<Result<_, EvalError>>()?,
            ))
        }
    })
}

/// The library face of `json-parse`: a host that must read a JSON
/// document itself (the vendored foreign package manifest, ADR-087
/// D4.3/D6) parses through the same engine as the binding, so the two
/// faces cannot drift on what JSON means.
pub fn parse_str(source: &str) -> Result<serde_json::Value, EvalError> {
    serde_json::from_str(source).map_err(|e| EvalError::custom(format!("JSON parse error: {e}")))
}

pub fn json_stringify_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    serde_json::to_string(&to_json(&args[0])?)
        .map(|s| Value::String(s.into()))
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

#[cfg(test)]
mod pure_zio_json_tests {
    #[test]
    fn pure_zio_json_module_roundtrips_and_enforces_rfc8259() {
        use std::path::PathBuf;
        let libs_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../libs");
        let roots = crate::bootstrap::ModuleRoots::new(vec![libs_dir]).expect("roots");
        let ctx = crate::bootstrap::language_context(roots).expect("context");
        let program = r#"
(require [std/json :refer [json-stringify json-parse]])

(defun expect-err (tag thunk)
  (with-handlers ((JsonParseError (fn (_) tag))
                  (JsonEncodeError (fn (_) tag)))
    (restart-case (thunk)
      (fail () tag))))

;; 1. Deterministic sorted keys + tagged keyword/symbol + array keyword + escapes
(def sample
  (hash-map :z "hello\n\"world\"\\"
            :a (vector 1 -2 3.5 true false nil :tag)
            :k :my-kw
            :s 'my-sym))
(def encoded (json-stringify sample))
(def decoded (json-parse encoded))

;; 2. Unicode \uXXXX and surrogate pair (U+1F600 grinning face)
(def uni (json-parse "\"\\u4e2d\\u6587-\\uD83D\\uDE00\""))

;; 3. Negative exponent & scientific notation
(def sci (json-parse "1.25e2"))

(list encoded
      (get decoded "z")
      (get decoded "k")
      (get decoded "s")
      (nth (get decoded "a") 6)
      uni
      sci)
"#;
        let val = crate::bytecode::run_source(&ctx, "zio-json-test", program)
            .expect("libs/zio/json.zio executes");
        let text = val.to_string();
        assert!(
            text.contains(r#"{\"a\":[1,-2,3.5,true,false,null,\"tag\"],\"k\":{\"$keyword\":\"my-kw\"},\"s\":{\"$symbol\":\"my-sym\"},\"z\":\"hello\\n\\\"world\\\"\\\\\"}"#),
            "unexpected encoded JSON: {text}"
        );
        assert!(text.contains(":my-kw"), "keyword tag not restored: {text}");
        assert!(text.contains("my-sym"), "symbol tag not restored: {text}");
        assert!(
            text.contains("中文-😀"),
            "unicode/surrogate decode failed: {text}"
        );

        // Strict RFC 8259 rejections
        for bad in [
            r#"(json-parse "[1, 2,]")"#,
            r#"(json-parse "01")"#,
            r#"(json-parse "123 trailing")"#,
            r#"(json-stringify (hash-map "$bad" 1))"#,
        ] {
            let src = format!("(require [std/json :refer [json-stringify json-parse]]) {bad}");
            assert!(
                crate::bytecode::run_source(&ctx, "zio-json-bad", &src).is_err(),
                "expected error for {bad}"
            );
        }
    }
}

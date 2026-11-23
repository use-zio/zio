//! String operation builtins.

use im::Vector;

use crate::context::EvalEngine;
use crate::env::Env;
use crate::error::EvalError;
use crate::gc::Gc;
use crate::value::{NativeFn, NativeMetadata, Value};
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

// ── 0.3 L2: case-mapping / search / slicing natives ──────────────────
// Every function here iterates by Unicode scalar value (`char`), never
// by byte: byte indexing would split multi-byte UTF-8 sequences
// ("héllo", "你好"). Char indexes are produced with `char_indices` /
// `chars().count()` conversions and consumed through `Vec<char>` slices
// on char boundaries only.

static STR_UPPER_META: NativeMetadata = NativeMetadata {
    params: &["s"],
    rest: None,
    doc: "(str-upper s) — return s with every character mapped to its Unicode uppercase form. Iteration is by character (Unicode scalar value), never by byte, so multi-byte text keeps its shape. Example: (str-upper \"héllo\") => \"HÉLLO\". A non-string argument is a typed rejection.",
    category: "strings",
};

static STRING_UPCASE_META: NativeMetadata = NativeMetadata {
    params: &["s"],
    rest: None,
    doc: "(string-upcase s) — CL 拼写别名（ADR-053 别名层）：与 str-upper 同一 Unicode 大写映射，逐字符迭代，非字符串类型化拒绝。
  (string-upcase \"héllo\")
  ;; => \"HÉLLO\"",
    category: "strings",
};

static STR_LOWER_META: NativeMetadata = NativeMetadata {
    params: &["s"],
    rest: None,
    doc: "(str-lower s) — return s with every character mapped to its Unicode lowercase form. Iteration is by character (Unicode scalar value), never by byte. Example: (str-lower \"HÉLLO\") => \"héllo\". A non-string argument is a typed rejection.",
    category: "strings",
};

static STR_CAPITALIZE_META: NativeMetadata = NativeMetadata {
    params: &["s"],
    rest: None,
    doc: "(str-capitalize s) — return s with only its first character uppercased; every following character is left unchanged (not lowercased). The empty string maps to itself. Examples: (str-capitalize \"hello world\") => \"Hello world\"; (str-capitalize \"eXpanded\") => \"EXpanded\". A non-string argument is a typed rejection.",
    category: "strings",
};

static STR_REPLACE_META: NativeMetadata = NativeMetadata {
    params: &["s", "from", "to"],
    rest: None,
    doc: "(str-replace s from to) — return s with every occurrence of from replaced by to, scanning left to right without overlaps; an absent from returns s unchanged. The search string must not be empty — (str-replace \"a\" \"\" \"x\") is a typed rejection — while an empty to deletes occurrences. Example: (str-replace \"hello world\" \"o\" \"0\") => \"hell0 w0rld\". A non-string argument is a typed rejection.",
    category: "strings",
};

static STR_INDEX_OF_META: NativeMetadata = NativeMetadata {
    params: &["s", "needle"],
    rest: None,
    doc: "(str-index-of s needle) — return the character index (not the byte offset) of the first occurrence of needle in s, or -1 when needle does not occur. Indexes count characters, so (str-index-of \"你好世界\" \"世\") => 2. An empty needle matches at index 0. Example: (str-index-of \"hello\" \"l\") => 2. A non-string argument is a typed rejection.",
    category: "strings",
};

static SUBS_META: NativeMetadata = NativeMetadata {
    params: &["s", "start", "end?"],
    rest: None,
    doc: "(subs s start end?) — return the substring of s from character index start up to (excluding) character index end; with two arguments end defaults to the character length of s. Indexes count characters, not bytes: (subs \"你好世界\" 1 3) => \"好世\". start equal to the length yields the empty string; a bound beyond the length is the typed index-out-of-bounds error carrying the length; a negative bound or end before start is rejected. Examples: (subs \"hello\" 1 3) => \"el\"; (subs \"hello\" 2) => \"llo\". A non-string or non-integer argument is a typed rejection.",
    category: "strings",
};

static STR_REVERSE_META: NativeMetadata = NativeMetadata {
    params: &["s"],
    rest: None,
    doc: "(str-reverse s) — return s with its characters in reverse order. Reversal is by character (Unicode scalar value), never by byte, so multi-byte text comes back intact: (str-reverse \"你好\") => \"好你\". Combining marks are not grapheme-clustered — a decomposed accented character reverses as separate scalars. Example: (str-reverse \"hello\") => \"olleh\". A non-string argument is a typed rejection.",
    category: "strings",
};

static CHAR_TO_STRING_META: NativeMetadata = NativeMetadata {
    params: &["c"],
    rest: None,
    doc: "(char->string c) — 返回只含字符 c 的单字符字符串。
ADR-033 的显式 char→string 转换；str 对所有值返回可读形式（如 \"#\\a\"），
需要原始标量的机器编码走这里。非字符参数按类型拒绝。

  (char->string #\\a)
  ;; => \"a\"",
    category: "strings",
};

static STRING_TO_CHAR_META: NativeMetadata = NativeMetadata {
    params: &["s"],
    rest: None,
    doc: "(string->char s) — 返回单字符字符串 s 中的那个标量字符。
空串与多字符字符串按类型拒绝（ADR-033）；码点整数转字符用 integer->char。

  (string->char \"a\")
  ;; => #\\a",
    category: "strings",
};

static STR_JOIN_META: NativeMetadata = NativeMetadata {
    params: &["sep"],
    rest: Some("part ..."),
    doc: "(str-join sep part ...) — 用分隔符 sep 把各部分连接成一个字符串。
sep 必须是字符串；其余部分中的字符串原样参与，其他值按其可读形式
（Display）转为字符串。至少要有一个参数。

  (str-join \", \" \"a\" \"b\")
  ;; => \"a, b\"
  (str-join \"-\" 1 :x)
  ;; => \"1-:x\"",
    category: "strings",
};

static STR_SPLIT_META: NativeMetadata = NativeMetadata {
    params: &["sep", "s"],
    rest: None,
    doc: "(str-split sep s) — 用分隔符 sep 切分字符串 s，返回片段组成的向量。
sep 与 s 都必须是字符串；sep 不会按正则解释，就是字面子串。
相邻分隔符产生空片段。

  (str-split \",\" \"a,b,c\")
  ;; => [\"a\" \"b\" \"c\"]",
    category: "strings",
};

static STR_TRIM_META: NativeMetadata = NativeMetadata {
    params: &["s"],
    rest: None,
    doc: "(str-trim s) — 去掉字符串 s 首尾的空白字符，返回新字符串。
参数必须是字符串。

  (str-trim \"  hi  \")
  ;; => \"hi\"",
    category: "strings",
};

static STR_CONTAINS_META: NativeMetadata = NativeMetadata {
    params: &["haystack", "needle"],
    rest: None,
    doc: "(str-contains? haystack needle) — 返回 needle 是否为 haystack 的子串。
两个参数都必须是字符串；按字符序列判断，不做大小写折叠。

  (str-contains? \"hello\" \"ell\")
  ;; => true",
    category: "strings",
};

static STR_STARTS_WITH_META: NativeMetadata = NativeMetadata {
    params: &["s", "prefix"],
    rest: None,
    doc: "(str-starts-with? s prefix) — 返回字符串 s 是否以 prefix 开头。
两个参数都必须是字符串；空 prefix 恒为 true。

  (str-starts-with? \"hello\" \"he\")
  ;; => true",
    category: "strings",
};

static STR_ENDS_WITH_META: NativeMetadata = NativeMetadata {
    params: &["s", "suffix"],
    rest: None,
    doc: "(str-ends-with? s suffix) — 返回字符串 s 是否以 suffix 结尾。
两个参数都必须是字符串；空 suffix 恒为 true。

  (str-ends-with? \"hello\" \"lo\")
  ;; => true",
    category: "strings",
};

/// (str-upper s) → string — the Unicode uppercase form of s, per char.
pub fn str_upper(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    match &args[0] {
        Value::String(s) => Ok(Value::String(s.to_uppercase())),
        other => Err(EvalError::type_error("string", format!("{other}"))),
    }
}

/// (string-upcase s) → string — the CL spelling (ADR-053 别名层) of the
/// same Unicode uppercase mapping `str-upper` performs, one argument.
pub fn string_upcase(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    str_upper(args, engine)
}

/// (str-lower s) → string — the Unicode lowercase form of s, per char.
pub fn str_lower(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    match &args[0] {
        Value::String(s) => Ok(Value::String(s.to_lowercase())),
        other => Err(EvalError::type_error("string", format!("{other}"))),
    }
}

/// (str-capitalize s) → string — first char uppercased, the rest left
/// exactly as given (no lowercasing of the tail). The tail is borrowed
/// from the original string, so multi-byte sequences are never cut.
pub fn str_capitalize(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    match &args[0] {
        Value::String(s) => {
            let mut chars = s.chars();
            match chars.next() {
                None => Ok(Value::String(String::new())),
                Some(first) => {
                    let mut out: String = first.to_uppercase().collect();
                    out.push_str(chars.as_str());
                    Ok(Value::String(out))
                }
            }
        }
        other => Err(EvalError::type_error("string", format!("{other}"))),
    }
}

/// (str-replace s from to) → string — replace every occurrence of from
/// (left-to-right, non-overlapping). An empty from is a typed rejection
/// rather than a silent insertion at every char boundary.
pub fn str_replace(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 3 {
        return Err(EvalError::wrong_arg_count(3, args.len()));
    }
    let s = match &args[0] {
        Value::String(s) => s.clone(),
        other => return Err(EvalError::type_error("string", format!("{other}"))),
    };
    let from = match &args[1] {
        Value::String(s) => s.clone(),
        other => return Err(EvalError::type_error("string", format!("{other}"))),
    };
    let to = match &args[2] {
        Value::String(s) => s.clone(),
        other => return Err(EvalError::type_error("string", format!("{other}"))),
    };
    if from.is_empty() {
        return Err(EvalError::type_error(
            "non-empty string (search)",
            format!("{from:?}"),
        ));
    }
    Ok(Value::String(s.replace(&from, &to)))
}

/// (str-index-of s needle) → integer — the char index of the first
/// occurrence of needle, or -1. The match is found at a byte offset and
/// converted to a char index by counting the chars before it; an empty
/// needle matches at index 0.
pub fn str_index_of(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let s = match &args[0] {
        Value::String(s) => s.clone(),
        other => return Err(EvalError::type_error("string", format!("{other}"))),
    };
    let needle = match &args[1] {
        Value::String(s) => s.clone(),
        other => return Err(EvalError::type_error("string", format!("{other}"))),
    };
    let index = match s.find(&needle) {
        Some(byte_offset) => s[..byte_offset].chars().count() as i64,
        None => -1,
    };
    Ok(Value::Integer(index))
}

/// (subs s start [end]) → string — char-indexed substring, end
/// exclusive, end defaulting to the char length. Bounds are validated
/// against the char length and reported with it; slicing always lands
/// on char boundaries.
pub fn subs(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() < 2 || args.len() > 3 {
        return Err(EvalError::wrong_arg_count_range(2, 3, args.len()));
    }
    let s = match &args[0] {
        Value::String(s) => s.clone(),
        other => return Err(EvalError::type_error("string", format!("{other}"))),
    };
    let start = match &args[1] {
        Value::Integer(i) => *i,
        other => return Err(EvalError::type_error("integer start", other.value_type())),
    };
    let end = match args.get(2) {
        Some(Value::Integer(i)) => *i,
        Some(other) => return Err(EvalError::type_error("integer end", other.value_type())),
        None => s.chars().count() as i64,
    };
    let chars: Vec<char> = s.chars().collect();
    let len = chars.len() as i64;
    if start < 0 {
        return Err(EvalError::custom(format!(
            "subs: start index {start} is negative (string length is {len})"
        )));
    }
    if start > len {
        return Err(EvalError::index_out_of_bounds(start as usize, len as usize));
    }
    if end < start {
        return Err(EvalError::custom(format!(
            "subs: end index {end} is before start index {start}"
        )));
    }
    if end > len {
        return Err(EvalError::index_out_of_bounds(end as usize, len as usize));
    }
    Ok(Value::String(
        chars[start as usize..end as usize].iter().collect(),
    ))
}

/// (str-reverse s) → string — the chars of s in reverse order. Char
/// (scalar value) reversal: multi-byte text is preserved; grapheme
/// clustering of combining marks is out of scope by design.
pub fn str_reverse(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    match &args[0] {
        Value::String(s) => Ok(Value::String(s.chars().rev().collect())),
        other => Err(EvalError::type_error("string", format!("{other}"))),
    }
}

pub fn register(env: &Gc<Env>) {
    env.set(
        "char->string".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("char->string", char_to_string).with_metadata(&CHAR_TO_STRING_META),
        )),
    );
    env.set(
        "string->char".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("string->char", string_to_char).with_metadata(&STRING_TO_CHAR_META),
        )),
    );
    env.set(
        "str-join".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("str-join", str_join).with_metadata(&STR_JOIN_META),
        )),
    );
    env.set(
        "str-split".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("str-split", str_split).with_metadata(&STR_SPLIT_META),
        )),
    );
    env.set(
        "str-trim".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("str-trim", str_trim).with_metadata(&STR_TRIM_META),
        )),
    );
    env.set(
        "str-contains?".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("str-contains?", str_contains).with_metadata(&STR_CONTAINS_META),
        )),
    );
    env.set(
        "str-starts-with?".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("str-starts-with?", str_starts_with).with_metadata(&STR_STARTS_WITH_META),
        )),
    );
    env.set(
        "str-ends-with?".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("str-ends-with?", str_ends_with).with_metadata(&STR_ENDS_WITH_META),
        )),
    );

    // 0.3 L2: char-aware string operations (metadata-annotated batch —
    // the format model for later batches, full coverage lands with L7).
    env.set(
        "str-upper".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("str-upper", str_upper).with_metadata(&STR_UPPER_META),
        )),
    );
    env.set(
        "string-upcase".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("string-upcase", string_upcase).with_metadata(&STRING_UPCASE_META),
        )),
    );
    env.set(
        "str-lower".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("str-lower", str_lower).with_metadata(&STR_LOWER_META),
        )),
    );
    env.set(
        "str-capitalize".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("str-capitalize", str_capitalize).with_metadata(&STR_CAPITALIZE_META),
        )),
    );
    env.set(
        "str-replace".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("str-replace", str_replace).with_metadata(&STR_REPLACE_META),
        )),
    );
    env.set(
        "str-index-of".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("str-index-of", str_index_of).with_metadata(&STR_INDEX_OF_META),
        )),
    );
    env.set(
        "subs".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("subs", subs).with_metadata(&SUBS_META),
        )),
    );
    env.set(
        "str-reverse".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("str-reverse", str_reverse).with_metadata(&STR_REVERSE_META),
        )),
    );
}

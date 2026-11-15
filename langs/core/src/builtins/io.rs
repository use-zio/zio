//! Printing, reading, and file I/O builtins (through the injectable IoHost
//! where applicable; file operations use the host filesystem directly).

use crate::context::EvalEngine;
use crate::env::Env;
use crate::error::EvalError;
use crate::gc::Gc;
use crate::value::{NativeFn, NativeMetadata, Value};
use std::sync::Arc;

/// How `print` and `println` render one argument.
///
/// A string prints as itself. `Display` escapes it, which is right for
/// `str` (where the value has to be readable as a literal) and wrong for
/// `print` (where the caller has a string in hand and wants it on the
/// line). `prn` is the one that escapes.
fn print_arg(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => format!("{other}"),
    }
}

// ── Registration metadata (L7 第二批) ───────────────────────────────
// doc 首行 `(name args) — 中文摘要`，缩进行为说明与 `;; => 结果` 示例，
// 约定见 docs/libdoc-convention.md。

static PRINT_META: NativeMetadata = NativeMetadata {
    params: &[],
    rest: Some("x ..."),
    doc: "(print x ...) — 把各参数写到标准输出，不换行，返回 nil。
参数以单个空格连接；字符串按原样输出（不带引号），其他值用可读形式。
输出经由宿主 IoHost（ADR-011）。

  (print \"a\" 1)
  ;; 输出 a 1，无换行",
    category: "io",
};

static PRINTLN_META: NativeMetadata = NativeMetadata {
    params: &[],
    rest: Some("x ..."),
    doc: "(println x ...) — 把各参数写到标准输出并换行，返回 nil。
参数以单个空格连接；字符串按原样输出（不带引号），其他值用可读形式。

  (println \"a\" 1)
  ;; 输出 a 1 后换行",
    category: "io",
};

static PRN_META: NativeMetadata = NativeMetadata {
    params: &[],
    rest: Some("x ..."),
    doc: "(prn x ...) — 把各参数的可读形式写到标准输出并换行，返回 nil。
与 println 的区别：字符串带引号输出（可重新读回），集合保持可检视形式。

  (prn \"a\")
  ;; 输出 \"a\" 后换行",
    category: "io",
};

static READ_LINE_META: NativeMetadata = NativeMetadata {
    params: &[],
    rest: None,
    doc: "(read-line) — 从标准输入读一行，返回去掉行尾换行的字符串。
输入结束或读取失败时返回 nil（不报错）。经由宿主 IoHost 读取。

  (read-line)
  ;; 输入 hello => \"hello\"",
    category: "io",
};

static PPRINT_META: NativeMetadata = NativeMetadata {
    params: &["value"],
    rest: None,
    doc: "(pprint value) — 以缩进的美化形式打印 value 并换行，返回 nil。
恰好一个参数；格式化失败按错误拒绝。

  (pprint {:a 1})
  ;; 输出美化后的映射",
    category: "io",
};

static FILE_EXISTS_META: NativeMetadata = NativeMetadata {
    params: &["path"],
    rest: None,
    doc: "(file-exists? path) — 返回路径 path 是否存在。
path 必须是字符串；存在性判断经由宿主 IoHost。

  (file-exists? \"./README.md\")
  ;; => true 或 false",
    category: "io",
};

static READ_STRING_META: NativeMetadata = NativeMetadata {
    params: &["s"],
    rest: None,
    doc: "(read-string s) — 把字符串 s 读成一个形式（代码数据），返回其值。
只读第一个形式，不求值；解析失败按错误拒绝。求值请用 eval。

  (read-string \"(+ 1 2)\")
  ;; => (+ 1 2)",
    category: "io",
};

static LOAD_META: NativeMetadata = NativeMetadata {
    params: &["path"],
    rest: None,
    doc: "(load path) — 读取并求值文件 path 中的每个顶层形式，返回最后一个形式的值。
相对路径先相对当前来源文件所在目录解析，找不到再退回工作目录；
路径解析与文件访问经由宿主 IoHost（ADR-011），来源登记进 SourceMap
以携带行列信息。

  (load \"contracts.zio\")
  ;; => 文件最后一个顶层形式的值",
    category: "io",
};

static SLURP_META: NativeMetadata = NativeMetadata {
    params: &["path"],
    rest: None,
    doc: "(slurp path) — 把整个文件 path 读成一个字符串并返回。
恰好一个字符串参数；能力拒绝（CapabilityDenied）按类型化合同信号透传，
其他 I/O 错误带 slurp 前缀。

  (slurp \"notes.txt\")
  ;; => \"...文件内容...\"",
    category: "io",
};

static SPIT_META: NativeMetadata = NativeMetadata {
    params: &["path", "content"],
    rest: None,
    doc: "(spit path content) — 把字符串 content 写入文件 path，返回 nil。
两个参数都必须是字符串；能力拒绝按类型化合同信号透传，其他 I/O 错误
带 spit 前缀。

  (spit \"out.txt\" \"hi\")
  ;; => nil",
    category: "io",
};

pub fn print_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    let s: String = args.iter().map(print_arg).collect::<Vec<_>>().join(" ");
    engine.io().print(&s)?;
    Ok(Value::Nil)
}

pub fn println(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    let s: String = args.iter().map(print_arg).collect::<Vec<_>>().join(" ");
    engine.io().println(&s)?;
    Ok(Value::Nil)
}

pub fn prn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    // `prn` prints the readable form: a string keeps its quotes, a
    // nested value stays inspectable. `Debug` on `Value` would print the
    // enum variant instead, which is what the derive does — so a quoted
    // string is built here rather than delegated.
    let render = |value: &Value| -> String {
        match value {
            Value::String(text) => {
                serde_json::to_string(text).unwrap_or_else(|_| format!("{text:?}"))
            }
            Value::List(_) | Value::Vector(_) | Value::Map(_) => {
                let mut text = String::new();
                let _ = value.pretty_print(&mut text, 0);
                text
            }
            other => format!("{other}"),
        }
    };
    let s: String = args.iter().map(render).collect::<Vec<_>>().join(" ");
    engine.io().println(&s)?;
    Ok(Value::Nil)
}

pub fn read_line(_args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    match engine.io().read_line() {
        Err(_) => Ok(Value::Nil),
        Ok(input) => {
            let trimmed = input.trim_end_matches('\n').trim_end_matches('\r');
            Ok(Value::String(trimmed.to_string()))
        }
    }
}

/// (pprint value) → nil — pretty-print a value with indentation.
pub fn pprint_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let mut output = String::new();
    args[0]
        .pretty_print(&mut output, 0)
        .map_err(|_| EvalError::custom("pprint formatting error"))?;
    engine.io().println(&output)?;
    Ok(Value::Nil)
}

pub fn file_exists_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let path = match &args[0] {
        Value::String(s) => s,
        other => return Err(EvalError::type_error("string path", other.value_type())),
    };
    Ok(Value::Boolean(engine.io().file_exists(path)?))
}

pub fn read_string_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let s = match &args[0] {
        Value::String(s) => s,
        other => return Err(EvalError::type_error("string", other.value_type())),
    };
    let sexp = crate::reader::reader::read(s).map_err(|e| EvalError::custom(e.to_string()))?;
    Ok(Value::from(sexp))
}

// ── File Loading ──────────────────────────────────────────────────

/// (load path) → last value — read and evaluate a file.
/// Path resolution and file access go through the host's IoHost (ADR-011).
fn resolve_builtin_path(
    path: &str,
    engine: &dyn EvalEngine,
) -> Result<std::path::PathBuf, EvalError> {
    let p = std::path::PathBuf::from(path);
    if p.is_absolute() || (cfg!(target_arch = "wasm32") && path.starts_with('/')) {
        return Ok(p);
    }
    // The source's own directory first, then the working directory.
    // An installed application is launched from wherever the user
    // happens to be, so a sibling `(load "contracts.zio")` has to
    // resolve against the tree it ships in rather than the shell's
    // position; the CWD stays as the fallback for a script that
    // deliberately loads by relative path.
    if let Some(base) = engine.source_dir() {
        let candidate = base.join(&p);
        if engine.io().file_exists(&candidate.to_string_lossy())? {
            return Ok(candidate);
        }
    }
    let cwd = engine.io().current_dir()?;
    Ok(std::path::PathBuf::from(cwd).join(p))
}

pub fn do_load(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let path = match &args[0] {
        Value::String(s) => s.clone(),
        other => return Err(EvalError::type_error("string", other.value_type())),
    };
    let resolved = resolve_builtin_path(&path, engine)?;
    let source = engine.io().read_file(&resolved.to_string_lossy())?;
    // Evaluate every top-level form, not just the first. Spans are kept and
    // registered in the context's SourceMap so runtime errors inside the
    // file carry line/column information.
    let source_id = engine
        .source_map()
        .register(resolved.to_string_lossy().into_owned(), source.clone());
    let forms = crate::reader::reader::read_program_with_source(&source, source_id)
        .map_err(|e| EvalError::custom(format!("parse error in {}: {e}", resolved.display())))?;
    let env = engine.env();
    let mut last = Value::Nil;
    for sexp in forms {
        last = engine.eval_expr(&sexp, env, false)?.into_value();
    }
    Ok(last)
}

// ── File I/O ──────────────────────────────────────────────────────

/// (slurp path) → string — read entire file into a string (via IoHost).
pub fn slurp(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let path = match &args[0] {
        Value::String(s) => s.clone(),
        other => return Err(EvalError::type_error("string", format!("{other}"))),
    };
    // A capability denial is a typed contract signal (harness contract
    // §10/§12); other I/O errors get a call-site prefix.
    match engine.io().read_file(&path) {
        Ok(text) => Ok(Value::String(text)),
        Err(err @ EvalError::CapabilityDenied { .. }) => Err(err),
        Err(e) => Err(EvalError::custom(format!("slurp error: {e}"))),
    }
}

/// (spit path content) → nil — write a string to a file (via IoHost).
pub fn spit(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let path = match &args[0] {
        Value::String(s) => s.clone(),
        other => return Err(EvalError::type_error("string", format!("{other}"))),
    };
    let content = match &args[1] {
        Value::String(s) => s.clone(),
        other => return Err(EvalError::type_error("string", format!("{other}"))),
    };
    // Capability denials are typed contract signals (harness contract
    // §10/§12); other I/O errors get a call-site prefix.
    match engine.io().write_file(&path, &content) {
        Ok(()) => Ok(Value::Nil),
        Err(err @ EvalError::CapabilityDenied { .. }) => Err(err),
        Err(e) => Err(EvalError::custom(format!("spit error: {e}"))),
    }
}

pub fn register(env: &Gc<Env>) {
    env.set(
        "print".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("print", print_fn).with_metadata(&PRINT_META),
        )),
    );
    env.set(
        "println".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("println", println).with_metadata(&PRINTLN_META),
        )),
    );
    env.set(
        "prn".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("prn", prn).with_metadata(&PRN_META))),
    );
    env.set(
        "read-line".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("read-line", read_line).with_metadata(&READ_LINE_META),
        )),
    );
    env.set(
        "pprint".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("pprint", pprint_fn).with_metadata(&PPRINT_META),
        )),
    );
    env.set(
        "file-exists?".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("file-exists?", file_exists_fn).with_metadata(&FILE_EXISTS_META),
        )),
    );
    env.set(
        "read-string".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("read-string", read_string_fn).with_metadata(&READ_STRING_META),
        )),
    );
    env.set(
        "load".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("load", do_load).with_metadata(&LOAD_META),
        )),
    );
    env.set(
        "slurp".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("slurp", slurp).with_metadata(&SLURP_META),
        )),
    );
    env.set(
        "spit".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("spit", spit).with_metadata(&SPIT_META),
        )),
    );
}

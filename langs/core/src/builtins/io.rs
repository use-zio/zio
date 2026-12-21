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
        Value::String(text) => (text.clone()).to_string(),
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

const WRITE_STDOUT_META: NativeMetadata = NativeMetadata {
    params: &["s"],
    rest: None,
    doc: "(write-stdout s) — 把字符串 s 直接写入进程 stdout 并立即 flush，绕过求值器的输出面。协议服务器用。",
    category: "io",
};
const READ_STDIN_BYTES_META: NativeMetadata = NativeMetadata {
    params: &["n"],
    rest: None,
    doc: "(read-stdin-bytes n) — 从标准输入精确读取 n 个 UTF-8 字节并返回字符串；短读或非 UTF-8 报错。用于 LSP Content-Length 等帧协议。",
    category: "io",
};
const READ_LINE_META: NativeMetadata = NativeMetadata {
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
两个参数都必须是字符串；能力拒绝、只读路径、配额超限按类型化合同
信号透传，其他 I/O 错误带 spit 前缀。

  (spit \"out.txt\" \"hi\")
  ;; => nil",
    category: "io",
};

static SLURP_BYTES_META: NativeMetadata = NativeMetadata {
    params: &["path"],
    rest: None,
    doc: "(slurp-bytes path) — 把整个文件 path 读成字节缓冲区并返回。
恰好一个字符串参数；二进制内容不经字符串往返（ADR-046 字节文件）。
能力拒绝、只读路径、配额超限按类型化合同信号透传，其他 I/O 错误
带 slurp-bytes 前缀。

  (slurp-bytes \"logo.png\")
  ;; => 含 PNG 字节的缓冲区",
    category: "io",
};

static SPIT_BYTES_META: NativeMetadata = NativeMetadata {
    params: &["path", "data"],
    rest: None,
    doc: "(spit-bytes path data) — 把字节缓冲区 data 写入文件 path，返回 nil。
path 必须是字符串，data 必须是缓冲区；能力拒绝、只读路径、配额超限
按类型化合同信号透传，其他 I/O 错误带 spit-bytes 前缀。

  (spit-bytes \"out.bin\" (bytes \"hi\"))
  ;; => nil",
    category: "io",
};

static RESOURCE_SLURP_META: NativeMetadata = NativeMetadata {
    params: &["name"],
    rest: None,
    doc: "(resource-slurp name) — 按归档条目名从镜像挂载读取资源，返回字节缓冲区。
镜像资源读取属镜像数据访问，不需要 FileRead 能力（ADR-046）；
条目不存在是不存在错误，绝不回退宿主文件系统；名称遵循归档路径规范
（UTF-8、NFC、大小写敏感、/ 分隔）。

  (resource-slurp \"res/x.png\")
  ;; => 含镜像内 PNG 字节的缓冲区",
    category: "io",
};

static RESOURCE_LIST_META: NativeMetadata = NativeMetadata {
    params: &[],
    rest: None,
    doc: "(resource-list) — 列出镜像挂载的全部资源条目名，按名排序返回向量。
无镜像挂载时类型化拒绝。

  (resource-list)
  ;; => (\"assets/i18n.json\" \"res/readme.txt\" \"res/x.png\")",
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
            Value::String(text) => quote_json_string(text),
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
            Ok(Value::String((trimmed.to_string()).into()))
        }
    }
}

/// (write-stdout s) — write s to the process stdout and flush, bypassing
/// the evaluator's output surface. Protocol servers need exact framed
/// bytes: a captured or effect-buffered `print` would delay a response.
pub fn write_stdout(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let Value::String(text) = &args[0] else {
        return Err(EvalError::type_error("string", args[0].value_type()));
    };
    use std::io::Write;
    let mut out = std::io::stdout().lock();
    out.write_all(text.as_bytes())
        .and_then(|()| out.flush())
        .map_err(|e| EvalError::custom(format!("stdout write error: {e}")))?;
    Ok(Value::Nil)
}

/// (read-stdin-bytes n) — exact framed read for protocol servers.
const MAX_STDIN_FRAME: usize = 16 * 1024 * 1024;

pub fn read_stdin_bytes(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let Value::Integer(n) = args[0] else {
        return Err(EvalError::type_error("integer", args[0].value_type()));
    };
    if n < 0 || n as usize > MAX_STDIN_FRAME {
        return Err(EvalError::invalid_form(format!(
            "read-stdin-bytes: n must be between 0 and {MAX_STDIN_FRAME}"
        )));
    }
    engine
        .io()
        .read_stdin_bytes(n as usize)
        .map(|s| Value::String(s.into()))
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
    // The loaded file runs on the SCRIPT face (ADR-098): `load` splices
    // text and never establishes a module identity, so a module header is
    // refused before any side effect. Everything else stays the compiled
    // per-form path (ADR-021): run_source registers the text in the
    // SourceMap and the frontend reader parses it, so spans attribute to
    // the file, and each top-level form compiles only after the previous
    // form's defs — a `(load ...)` or in-file `defmacro` is installed by
    // the time the next form compiles, exactly as sequential evaluation
    // behaved. The Rust reader no longer sees loaded text twice: the
    // frontend reader is the production parse.
    //
    // While this file is being evaluated, its own directory is where its
    // nested `(load "sibling.zio")` calls resolve — the same relocation
    // rule module evaluation already applies (bootstrap source_dir).
    // set_source_dir swaps the directory for the body below and restores
    // the previous one when evaluation returns or errors, so an outer
    // script keeps resolving against wherever it was loading from; the
    // CWD fallback in resolve_builtin_path is untouched. Engines that
    // keep no source directory no-op here (default impl), which
    // preserves the pre-existing resolution behavior for external
    // engines. If evaluation unwinds (panic), the swap leaks for the
    // process lifetime — same exposure as any RefCell field mutation
    // during a panic; the loader does not catch-and-continue across
    // load boundaries.
    let prev_source_dir = engine.source_dir();
    engine.set_source_dir(resolved.parent().map(|dir| dir.to_path_buf()));
    let result = crate::bytecode::run_script_source(engine, &resolved.to_string_lossy(), &source);
    engine.set_source_dir(prev_source_dir);
    result
}

// ── File I/O ──────────────────────────────────────────────────────

/// The typed I/O-model contract signals a file native passes through
/// verbatim (harness contract §10/§12 + ADR-046): capability denials,
/// read-only mount routes, workspace quota breaches, and named encoding
/// refusals. Every other I/O failure gets a call-site prefix.
fn is_typed_io_signal(err: &EvalError) -> bool {
    matches!(
        err,
        EvalError::CapabilityDenied { .. }
            | EvalError::ReadOnlyPath { .. }
            | EvalError::QuotaExceeded { .. }
    )
}

/// (slurp path) → string — read entire file into a string (via IoHost).
pub fn slurp(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let path = match &args[0] {
        Value::String(s) => s.clone(),
        other => return Err(EvalError::type_error("string", format!("{other}"))),
    };
    match engine.io().read_file(&path) {
        Ok(text) => Ok(Value::String((text).into())),
        Err(err) if is_typed_io_signal(&err) || matches!(err, EvalError::EncodingError { .. }) => {
            Err(err)
        }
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
    match engine.io().write_file(&path, &content) {
        Ok(()) => Ok(Value::Nil),
        Err(err) if is_typed_io_signal(&err) => Err(err),
        Err(e) => Err(EvalError::custom(format!("spit error: {e}"))),
    }
}

/// (slurp-bytes path) → buffer — read entire file as bytes (via IoHost).
pub fn slurp_bytes(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let path = match &args[0] {
        Value::String(s) => s.clone(),
        other => return Err(EvalError::type_error("string", format!("{other}"))),
    };
    match engine.io().read_file_bytes(&path) {
        Ok(bytes) => Ok(Value::Buffer(Arc::new(parking_lot::Mutex::new(bytes)))),
        Err(err) if is_typed_io_signal(&err) => Err(err),
        Err(e) => Err(EvalError::custom(format!("slurp-bytes error: {e}"))),
    }
}

/// (spit-bytes path data) → nil — write a buffer to a file (via IoHost).
pub fn spit_bytes(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let path = match &args[0] {
        Value::String(s) => s.clone(),
        other => return Err(EvalError::type_error("string", format!("{other}"))),
    };
    let data = match &args[1] {
        Value::Buffer(buf) => buf.lock().clone(),
        other => return Err(EvalError::type_error("buffer", format!("{other}"))),
    };
    match engine.io().write_file_bytes(&path, &data) {
        Ok(()) => Ok(Value::Nil),
        Err(err) if is_typed_io_signal(&err) => Err(err),
        Err(e) => Err(EvalError::custom(format!("spit-bytes error: {e}"))),
    }
}

/// (resource-slurp name) → buffer — read one mirror resource by entry
/// name. Mirror data access, not a filesystem grant (ADR-046): the call
/// carries no capability gate, a miss is a not-found error, and there is
/// no host fallback.
pub fn resource_slurp(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let name = match &args[0] {
        Value::String(s) => s.clone(),
        other => return Err(EvalError::type_error("string", format!("{other}"))),
    };
    let bytes = engine.io().read_resource(&name)?;
    Ok(Value::Buffer(Arc::new(parking_lot::Mutex::new(bytes))))
}

/// (resource-list) → vector of entry names, sorted.
pub fn resource_list(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if !args.is_empty() {
        return Err(EvalError::wrong_arg_count(0, args.len()));
    }
    let names = engine.io().list_resources()?;
    Ok(Value::Vector(Arc::new(
        names.into_iter().map(|s| Value::String(s.into())).collect(),
    )))
}

pub fn register(env: &Gc<Env>) {
    env.set_fn(
        "print".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("print", print_fn).with_metadata(&PRINT_META),
        )),
    );
    env.set_fn(
        "println".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("println", println).with_metadata(&PRINTLN_META),
        )),
    );
    env.set_fn(
        "prn".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("prn", prn).with_metadata(&PRN_META))),
    );
    env.set_fn(
        "read-line".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("read-line", read_line).with_metadata(&READ_LINE_META),
        )),
    );
    env.set_fn(
        "write-stdout".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("write-stdout", write_stdout).with_metadata(&WRITE_STDOUT_META),
        )),
    );
    env.set_fn(
        "read-stdin-bytes".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("read-stdin-bytes", read_stdin_bytes)
                .with_metadata(&READ_STDIN_BYTES_META),
        )),
    );
    env.set_fn(
        "pprint".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("pprint", pprint_fn).with_metadata(&PPRINT_META),
        )),
    );
    env.set_fn(
        "file-exists?".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("file-exists?", file_exists_fn).with_metadata(&FILE_EXISTS_META),
        )),
    );
    env.set_fn(
        "read-string".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("read-string", read_string_fn).with_metadata(&READ_STRING_META),
        )),
    );
    env.set_fn(
        "load".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("load", do_load).with_metadata(&LOAD_META),
        )),
    );
    env.set_fn(
        "slurp".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("slurp", slurp).with_metadata(&SLURP_META),
        )),
    );
    env.set_fn(
        "spit".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("spit", spit).with_metadata(&SPIT_META),
        )),
    );
    env.set_fn(
        "slurp-bytes".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("slurp-bytes", slurp_bytes).with_metadata(&SLURP_BYTES_META),
        )),
    );
    env.set_fn(
        "spit-bytes".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("spit-bytes", spit_bytes).with_metadata(&SPIT_BYTES_META),
        )),
    );
    env.set_fn(
        "resource-slurp".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("resource-slurp", resource_slurp).with_metadata(&RESOURCE_SLURP_META),
        )),
    );
    env.set_fn(
        "resource-list".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("resource-list", resource_list).with_metadata(&RESOURCE_LIST_META),
        )),
    );
}

/// Zero-dependency RFC 8259 JSON string escaper (replaces `serde_json::to_string`
/// for `prn`, per `docs/design/binary-wire-v1.org` Stage 2).
pub(crate) fn quote_json_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000C}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod quote_tests {
    use super::quote_json_string;

    #[test]
    fn quote_json_string_matches_rfc8259() {
        assert_eq!(quote_json_string("hello"), "\"hello\"");
        assert_eq!(
            quote_json_string("a\"b\\c\nd\te\rf"),
            "\"a\\\"b\\\\c\\nd\\te\\rf\""
        );
        assert_eq!(
            quote_json_string("\u{0000}\u{0008}\u{000c}\u{001f}"),
            "\"\\u0000\\b\\f\\u001f\""
        );
        assert_eq!(quote_json_string("中文🚀"), "\"中文🚀\"");
    }
}

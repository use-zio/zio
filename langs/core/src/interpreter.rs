//! Native storage and capability mechanisms for the source-defined interpreter.
//! Only the embedded implementation sources cross the Rust reader/evaluator.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use im::{HashMap, Vector, vector};

use crate::context::{EvalContext, EvalEngine, EvalRuntime, ModuleRegistry};
use crate::env::Env;
use crate::error::{EvalError, ReaderError, SpanContext};
use crate::gc::Gc;
use crate::module::Module;
use crate::sexp::Sexp;
use crate::span::{BytePos, SourceId, SourceMap, Span};
use crate::special::TailResult;
use crate::syntax::SyntaxNode;
use crate::value::{Condition, Function, Macro, NativeFn, NativeMetadata, Value};

const SOURCES: [(&str, &str); 3] = [
    (
        "<zio-interpreter/reader>",
        include_str!("../assets/interpreter/reader.zio"),
    ),
    (
        "<zio-interpreter/expand>",
        include_str!("../assets/interpreter/expand.zio"),
    ),
    (
        "<zio-interpreter/evaluator>",
        include_str!("../assets/interpreter/evaluator.zio"),
    ),
];

struct State {
    implementation: Gc<Env>,
    installed: Cell<bool>,
    installing: Cell<bool>,
    raw_reader: Cell<bool>,
    source_ids: RefCell<HashSet<SourceId>>,
    // Mechanism descriptors use integer handles within one frontend call.
    // The active call owns these roots, including across callbacks.
    environments: RefCell<Vec<Gc<Env>>>,
    environment_ids: RefCell<std::collections::HashMap<usize, usize>>,
    intrinsic_ids: HashSet<usize>,
    errors: RefCell<Vec<Option<EvalError>>>,
    loader_scope: Rc<Cell<usize>>,
}

impl State {
    fn retain_env(&self, env: &Gc<Env>) -> Value {
        let identity = env.cell_id();
        if let Some(index) = self.environment_ids.borrow().get(&identity) {
            return Value::Integer(*index as i64);
        }
        let mut environments = self.environments.borrow_mut();
        environments.push(env.clone());
        let index = environments.len();
        self.environment_ids.borrow_mut().insert(identity, index);
        Value::Integer(index as i64)
    }

    fn env(&self, handle: &Value, engine: &dyn EvalEngine) -> Result<Gc<Env>, EvalError> {
        let handle = integer(handle)?;
        if handle == 0 {
            return Ok(engine.env().clone());
        }
        self.environments
            .borrow()
            .get(handle - 1)
            .cloned()
            .ok_or_else(|| EvalError::invalid_form("invalid interpreter environment handle"))
    }

    fn install(&self, engine: &dyn EvalEngine) -> Result<(), EvalError> {
        if self.installed.get() {
            return Ok(());
        }
        if self.installing.replace(true) {
            return Err(EvalError::invalid_form(
                "recursive interpreter installation",
            ));
        }
        let reset = RestoreBool(&self.installing, false);
        crate::builtins::setup_env(&self.implementation);
        crate::syntax::register(&self.implementation);
        self.install_source(engine, "<zio-interpreter/core>", crate::stdlib_source())?;
        for (name, source) in SOURCES {
            self.install_source(engine, name, source)?;
        }
        for name in [
            "zi-read",
            "zi-eval",
            "zi-apply",
            "zi-expand",
            "zi-expand-data",
        ] {
            let bound = self.implementation.get_fn(name);
            if !matches!(bound, Some(Value::Function(_))) {
                return Err(EvalError::invalid_form(format!(
                    "interpreter implementation missing {name}"
                )));
            }
        }
        self.installed.set(true);
        drop(reset);
        Ok(())
    }

    fn install_source(
        &self,
        engine: &dyn EvalEngine,
        name: &str,
        source: &str,
    ) -> Result<(), EvalError> {
        let id = engine.source_map().register(name.into(), source.into());
        self.source_ids.borrow_mut().insert(id);
        let forms = crate::reader::reader::read_program_with_source(source, id)
            .map_err(|error| error.into_eval(name))?;
        let implementation = RootEngine {
            underlying: engine,
            root: &self.implementation,
        };
        for form in forms {
            crate::eval::eval(&form, &implementation)?;
        }
        Ok(())
    }

    fn implementation_call(
        &self,
        name: &str,
        args: Vec<Value>,
        engine: &dyn EvalEngine,
    ) -> Result<Value, EvalError> {
        self.install(engine)?;
        let function = self
            .implementation
            .get_fn(name)
            .ok_or_else(|| EvalError::function_hint(name))?;
        finish(crate::eval::apply(function, args, engine)?, engine)
    }

    fn envelope(
        &self,
        result: Result<Value, EvalError>,
        fallback: Option<Span>,
        engine: &dyn EvalEngine,
    ) -> Value {
        match result {
            Ok(value) => map([("ok", Value::Boolean(true)), ("value", value)]),
            Err(mut error) => {
                let context = error_context_mut(&mut error);
                if context.span.is_some_and(|span| {
                    // Implementation sources only, by exact registration:
                    // the private interpreter sources and the compiler
                    // bundle (interpreted bootstrap parts or an installed
                    // compiled artifact's provenance). A user file that
                    // merely shares a bundle filename keeps its spans, as
                    // does a user-defined macro body failing mid-expansion.
                    self.source_ids.borrow().contains(&span.source_id)
                        || crate::bytecode::is_compiler_bundle_source(
                            engine.source_map(),
                            span.source_id,
                        )
                }) {
                    context.span = None;
                }
                error = error.with_fallback_span(fallback);
                let kind = crate::special::zos_forms::extract_error_type(&error);
                let message = error.to_string();
                let restart_fields = match &error {
                    EvalError::RestartRequested { name, args, .. } => Some((
                        Value::Symbol(name.to_string()),
                        Value::Vector(Arc::new(args.as_ref().clone())),
                    )),
                    _ => None,
                };
                let mut errors = self.errors.borrow_mut();
                let handle = errors.len();
                errors.push(Some(error));
                if let Some((name, args)) = restart_fields {
                    map([
                        ("ok", Value::Boolean(false)),
                        ("error", Value::Integer(handle as i64)),
                        ("type", keyword(kind)),
                        ("message", Value::String(message)),
                        ("restart-name", name),
                        ("restart-args", args),
                    ])
                } else {
                    map([
                        ("ok", Value::Boolean(false)),
                        ("error", Value::Integer(handle as i64)),
                        ("type", keyword(kind)),
                        ("message", Value::String(message)),
                    ])
                }
            }
        }
    }
}

struct RestoreBool<'a>(&'a Cell<bool>, bool);
impl Drop for RestoreBool<'_> {
    fn drop(&mut self) {
        self.0.set(self.1);
    }
}

struct HandleCheckpoint {
    state: Rc<State>,
    env_len: usize,
    error_len: usize,
}

thread_local! {
    static HANDLE_CHECKPOINTS: RefCell<Option<Vec<HandleCheckpoint>>> = const { RefCell::new(None) };
}

/// Scope interpreter mechanism handles to a compiler or meta frontend call.
/// A nested callback can use its caller's handles and releases its own on exit.
pub(crate) struct HandleScope(Option<Vec<HandleCheckpoint>>);

impl HandleScope {
    pub(crate) fn enter() -> Self {
        Self(HANDLE_CHECKPOINTS.with(|active| active.replace(Some(Vec::new()))))
    }

    fn track(state: &Rc<State>) {
        HANDLE_CHECKPOINTS.with(|active| {
            if let Some(checkpoints) = active.borrow_mut().as_mut() {
                if !checkpoints
                    .iter()
                    .any(|entry| Rc::ptr_eq(&entry.state, state))
                {
                    checkpoints.push(HandleCheckpoint {
                        state: state.clone(),
                        env_len: state.environments.borrow().len(),
                        error_len: state.errors.borrow().len(),
                    });
                }
            }
        });
    }
}

impl Drop for HandleScope {
    fn drop(&mut self) {
        let checkpoints = HANDLE_CHECKPOINTS.with(|active| active.replace(self.0.take()));
        for checkpoint in checkpoints.into_iter().flatten() {
            let mut ids = checkpoint.state.environment_ids.borrow_mut();
            for env in checkpoint
                .state
                .environments
                .borrow_mut()
                .drain(checkpoint.env_len..)
            {
                ids.remove(&env.cell_id());
            }
            checkpoint
                .state
                .errors
                .borrow_mut()
                .truncate(checkpoint.error_len);
        }
    }
}

struct Entry<'a> {
    state: &'a State,
    _handles: HandleScope,
}

impl<'a> Entry<'a> {
    fn enter(state: &'a Rc<State>) -> Self {
        let handles = HandleScope::enter();
        HandleScope::track(state);
        state.loader_scope.set(state.loader_scope.get() + 1);
        Self {
            state,
            _handles: handles,
        }
    }
}

impl Drop for Entry<'_> {
    fn drop(&mut self) {
        self.state
            .loader_scope
            .set(self.state.loader_scope.get() - 1);
    }
}

// ─── Mechanism metadata (L7) ────────────────────────────────────────────
// 自举解释器的机制原语文档。这些是内部面 API（implementation 域与
// compiled frontend 的管道），doc 明确标注用途与协议边界。

macro_rules! imeta {
    ($id:ident, $params:expr, $rest:expr, $doc:expr) => {
        static $id: NativeMetadata = NativeMetadata {
            params: $params,
            rest: $rest,
            doc: $doc,
            category: "internal",
        };
    };
}

imeta!(
    CHARS_META,
    &["s"],
    None,
    "interpreter/chars (s) — 逐 Unicode 标量拆分字符串为记录向量，每项含 text/byte/line/col/space（行列按 UTF-8 推进）。自举 reader 的字符级定位依赖它。"
);
imeta!(
    BYTE_COUNT_META,
    &["s"],
    None,
    "interpreter/byte-count (s) — 返回字符串 UTF-8 编码的字节长度。\n  ;; => (interpreter/byte-count \"你好\") => 6"
);
imeta!(
    SCALAR_META,
    &["kind", "text"],
    None,
    "interpreter/scalar (kind text) — 按 kind 把文本解析为标量：integer/float/integer-text/float-text/integer-syntax/float-syntax/integer-literal 等。\n  超出机器范围的整数语法按 ADR-028 返回精确 BigInt；非法形状返回 Nil，数字形但分组成违例的返回 :malformed（ADR-037）。"
);
imeta!(
    REGISTER_SOURCE_META,
    &["source", "name"],
    None,
    "interpreter/register-source (source name) — 把 source 以 name 注册进 source_map，返回 source id 整数。"
);
imeta!(
    READER_ERROR_META,
    &["kind", "detail", "position"],
    None,
    "interpreter/reader-error (kind detail position) — 以指定 kind 构造 reader 错误并抛出。\n  kind ∈ eof/token/dispatch/odd-map/quote/string/number/malformed-number/unterminated-block-comment；raw-reader 模式下降级为普通错误文本。"
);
imeta!(
    ENV_META,
    &["op"],
    Some("args"),
    "interpreter/env (op & args) — 关键字分发的环境机制操作：root/new/get/owned/lookup/lookup-fn/lookup-callable/get-callable/set 等。\n  环境句柄是不透明整数，只能由本族原语产生，勿手工构造。"
);
imeta!(
    CALLABLE_INFO_META,
    &["callable"],
    None,
    "interpreter/callable-info (callable) — 返回 callable 的结构信息 map：kind/name/params/rest/env/body；编译宏附 compiled-callable。"
);
imeta!(
    FUTURE_INFO_META,
    &["function"],
    None,
    "interpreter/future-info (function) — 返回函数的结构 {params env body}（body 为语法节点向量）。"
);
imeta!(
    VECTOR_SWAP_META,
    &["v", "i", "j"],
    None,
    "interpreter/vector-swap (v i j) — 返回 i/j 两元素交换后的新向量；越界报错，i=j 时返回原样拷贝。"
);
imeta!(
    PROTECT_META,
    &["function", "args", "position"],
    None,
    "interpreter/protect (function args position) — 调用解释器实现域函数，结果包成 [ok? value] 信封；非实现域函数（含用户函数）一律拒绝。"
);
imeta!(
    READER_PROTECT_META,
    &["function", "args", "position"],
    None,
    "interpreter/reader-protect (function args position) — 同 protect 的信封调用，但期间进入 raw-reader 模式（错误不带跨位装帧）。"
);
imeta!(
    RAISE_META,
    &["handle"],
    None,
    "interpreter/raise (handle) — 取回已存储的错误句柄并重新抛出（与 protect 信封协议配套）。"
);
imeta!(
    ERROR_META,
    &["kind", "detail", "position"],
    None,
    "interpreter/error (kind detail position) — 构造带类型与可选跨度的错误并抛出。"
);
imeta!(
    CONDITION_META,
    &["op"],
    Some("args"),
    "interpreter/condition (op & args) — 关键字分发的条件机制：make/predicate/name/uncaught/restart/callable 等。"
);
imeta!(
    MODULE_META,
    &["op"],
    Some("args"),
    "interpreter/module (op & args) — 关键字分发的模块机制：push-exports/add-export/take-exports/register/require 等。"
);
imeta!(
    ZOS_META,
    &["op"],
    Some("args"),
    "interpreter/zos (op & args) — 关键字分发的 ZOS（CLOS 面）机制：class/generic/method/next/package 等；方法限定符与特化符在此校验。"
);
imeta!(
    SOURCE_META,
    &["path"],
    None,
    "interpreter/source (path) — 读取路径源码并注册 source_map，返回 {source source-id}；相对路径依次尝试当前源目录与 cwd。"
);
imeta!(
    FUNCTION_META,
    &["params", "rest", "body", "env"],
    None,
    "interpreter/function (params rest body env) — 由结构（参数表/rest 名/body 语法节点/env 句柄）构造普通函数对象，自举编译器建函数用。"
);
imeta!(
    MACRO_META,
    &["name", "params", "rest", "body", "env"],
    None,
    "interpreter/macro (name params rest body env) — 由结构构造宏对象。"
);
imeta!(
    CALL_META,
    &["callable", "args", "env", "position"],
    None,
    "interpreter/call (callable args env position) — 在指定 env 句柄上下文（MetaEngine）中调用 callable，position 为错误兜底 span。"
);
imeta!(
    DOC_META,
    &["op"],
    Some("args"),
    "interpreter/doc (op & args) — 关键字分发的文档机制：lookup/of-value/set-name/set-value/attach-value/attach-binding（ADR-080）。"
);

fn interp_meta(name: &str) -> &'static NativeMetadata {
    match name {
        "chars" => &CHARS_META,
        "byte-count" => &BYTE_COUNT_META,
        "scalar" => &SCALAR_META,
        "register-source" => &REGISTER_SOURCE_META,
        "reader-error" => &READER_ERROR_META,
        "env" => &ENV_META,
        "callable-info" => &CALLABLE_INFO_META,
        "future-info" => &FUTURE_INFO_META,
        "vector-swap" => &VECTOR_SWAP_META,
        "protect" => &PROTECT_META,
        "reader-protect" => &READER_PROTECT_META,
        "raise" => &RAISE_META,
        "error" => &ERROR_META,
        "condition" => &CONDITION_META,
        "module" => &MODULE_META,
        "zos" => &ZOS_META,
        "source" => &SOURCE_META,
        "function" => &FUNCTION_META,
        "macro" => &MACRO_META,
        "call" => &CALL_META,
        "doc" => &DOC_META,
        _ => &CALL_META, // 注册列表固定，此臂仅为穷尽性
    }
}

const ZIO_META_READ_META: NativeMetadata = NativeMetadata {
    params: &["source", "name"],
    rest: None,
    doc: "zio-meta-read (source name) — 元面入口：经源定义的 reader 把 source 读为严格语法节点向量（不求值）；先安装解释器实现。",
    category: "meta",
};

const ZIO_META_EVAL_META: NativeMetadata = NativeMetadata {
    params: &["source", "name"],
    rest: None,
    doc: "zio-meta-eval (source name) — 元面入口：经源定义的 reader+evaluator 求值 source，永不走 Rust 目标 eval。",
    category: "meta",
};

/// Register lazy public entries and storage/capability primitives in this context.
pub fn register(ctx: &EvalContext) {
    // The mechanism natives live in the shared base env (WP-02); the
    // idempotence check must consult the same surface registration
    // targets, or every call would stack a fresh State whose loader
    // scope is a fresh counter, and `require` inside a meta evaluation
    // would stop seeing the active meta scope.
    if matches!(
        &crate::bootstrap::base_env(ctx).get_fn_owned("zio-meta-eval"),
        Some(Value::NativeFunction(f)) if f.name() == "zio-meta-eval"
    ) {
        return;
    }
    register_with_scope(ctx, Rc::new(Cell::new(0)));
}

pub(crate) fn register_with_scope(ctx: &EvalContext, loader_scope: Rc<Cell<usize>>) {
    let state = Rc::new(State {
        implementation: Gc::new(Env::new(None)),
        installed: Cell::new(false),
        installing: Cell::new(false),
        raw_reader: Cell::new(false),
        source_ids: RefCell::new(HashSet::new()),
        environments: RefCell::new(Vec::new()),
        environment_ids: RefCell::new(std::collections::HashMap::new()),
        intrinsic_ids: [
            "eval",
            "macroexpand",
            "macroexpand-1",
            "read-syntax",
            "read-string",
            "load",
            "apply",
            "funcall",
            "map",
            "filter",
            "reduce",
            "sort",
            "future-call",
        ]
        .into_iter()
        .filter_map(
            |name| match ctx.env.get(name).or_else(|| ctx.env.get_fn(name)) {
                Some(Value::NativeFunction(function)) => Some(function.id()),
                _ => None,
            },
        )
        .collect(),
        errors: RefCell::new(Vec::new()),
        loader_scope,
    });
    for name in [
        "chars",
        "byte-count",
        "scalar",
        "reader-error",
        "env",
        "callable-info",
        "function",
        "macro",
        "call",
        "protect",
        "reader-protect",
        "raise",
        "error",
        "condition",
        "module",
        "zos",
        "source",
        "register-source",
        "future-info",
        "vector-swap",
        "doc",
    ] {
        let weak = Rc::downgrade(&state);
        let full_name = format!("interpreter/{name}");
        let function = Value::NativeFunction(Arc::new(
            NativeFn::new(full_name.clone(), move |args, engine| {
                let state = weak
                    .upgrade()
                    .ok_or_else(|| EvalError::invalid_form("expired interpreter context"))?;
                HandleScope::track(&state);
                mechanism(&state, name, args.to_vec(), engine)
            })
            .with_metadata(interp_meta(name)),
        ));
        // Mechanism natives register in the shared base env (WP-02): the
        // compiled frontend resolves them through its lexical chain, and
        // user code still reaches them through the root env's parent.
        // ADR-087: they are callables, so they occupy the FUNCTION slot —
        // the interpreter assets head-call `interpreter/<name>`.
        crate::bootstrap::base_env(ctx).set_fn(full_name.clone(), function.clone());
        state.implementation.set_fn(full_name, function);
    }

    for (name, evaluate) in [("zio-meta-read", false), ("zio-meta-eval", true)] {
        let state = state.clone();
        let meta = if evaluate {
            &ZIO_META_EVAL_META
        } else {
            &ZIO_META_READ_META
        };
        crate::bootstrap::base_env(ctx).set_fn(
            name.into(),
            Value::NativeFunction(Arc::new(
                NativeFn::new(name, move |args, engine| {
                    arity(&args, 2)?;
                    let source = string(&args[0])?;
                    let name = string(&args[1])?;
                    let _entry = Entry::enter(&state);
                    state.install(engine)?;
                    let id = engine.source_map().register(name.into(), source.into());
                    let nodes = state.implementation_call(
                        "zi-read",
                        vec![Value::String(source.into()), Value::Integer(id.0 as i64)],
                        engine,
                    )?;
                    validate_nodes(&nodes, engine)?;
                    if evaluate {
                        state.implementation_call("zi-eval", vec![nodes, Value::Integer(0)], engine)
                    } else {
                        Ok(nodes)
                    }
                })
                .with_metadata(meta),
            )),
        );
    }
}

/// Execute source through the source-defined reader and evaluator, never Rust target eval.
pub fn eval_source(ctx: &EvalContext, name: &str, source: &str) -> Result<Value, EvalError> {
    public_entry(ctx, "zio-meta-eval", name, source)
}

/// Read source through the source-defined lexer/reader into strict syntax nodes.
pub fn read_source(ctx: &EvalContext, name: &str, source: &str) -> Result<Value, EvalError> {
    public_entry(ctx, "zio-meta-read", name, source)
}

fn public_entry(
    ctx: &EvalContext,
    entry: &str,
    name: &str,
    source: &str,
) -> Result<Value, EvalError> {
    register(ctx);
    let function = crate::bootstrap::base_env(ctx)
        .get_fn(entry)
        .ok_or_else(|| EvalError::symbol_not_found(entry))?;
    finish(
        crate::eval::apply(
            function,
            vec![Value::String(source.into()), Value::String(name.into())],
            ctx,
        )?,
        ctx,
    )
}

fn mechanism(
    state: &State,
    name: &str,
    args: Vec<Value>,
    engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    match name {
        "chars" => {
            arity(&args, 1)?;
            let mut line = 1;
            let mut col = 1;
            let mut output = Vector::new();
            for (byte, scalar) in string(&args[0])?.char_indices() {
                output.push_back(map([
                    ("text", Value::String(scalar.to_string())),
                    ("byte", Value::Integer(byte as i64)),
                    ("line", Value::Integer(line)),
                    ("col", Value::Integer(col)),
                    ("space", Value::Boolean(scalar.is_whitespace())),
                ]));
                if scalar == '\n' {
                    line += 1;
                    col = 1;
                } else {
                    col += scalar.len_utf8() as i64;
                }
            }
            Ok(Value::Vector(Arc::new(output)))
        }
        "byte-count" => {
            arity(&args, 1)?;
            Ok(Value::Integer(string(&args[0])?.len() as i64))
        }
        "scalar" => {
            arity(&args, 2)?;
            scalar(keyword_text(&args[0])?, string(&args[1])?)
        }
        "register-source" => {
            arity(&args, 2)?;
            Ok(Value::Integer(
                engine
                    .source_map()
                    .register(string(&args[1])?.into(), string(&args[0])?.into())
                    .0 as i64,
            ))
        }
        "reader-error" => {
            arity(&args, 3)?;
            let error = match keyword_text(&args[0])? {
                "eof" => ReaderError::UnexpectedEOF,
                "token" => ReaderError::UnexpectedToken(string(&args[1])?.into()),
                "dispatch" => ReaderError::UnknownDispatch(string(&args[1])?.into()),
                "odd-map" => ReaderError::OddMapElements,
                "quote" => ReaderError::MissingQuoteExpr,
                "string" => ReaderError::MalformedString(string(&args[1])?.into()),
                "number" => ReaderError::IntegerOutOfRange(string(&args[1])?.into()),
                // ADR-037: number-shaped tokens that violate the
                // grouping/radix rules, and `#|` comments that never
                // reach their `|#`.
                "malformed-number" => ReaderError::MalformedNumber(string(&args[1])?.into()),
                "unterminated-block-comment" => ReaderError::UnterminatedBlockComment,
                // ADR-053: the meta reader refuses the new literal
                // syntax instead of diverging silently.
                "meta-unsupported" => ReaderError::MetaFaceUnsupported(string(&args[1])?.into()),
                _ => {
                    return Err(EvalError::invalid_form(
                        "unknown interpreter reader error kind",
                    ));
                }
            };
            let span = span(&args[2], engine)?;
            let name = span
                .map(|span| engine.source_map().source_name(span.source_id))
                .unwrap_or_else(|| "<source>".into());
            let error = match span {
                Some(span) => error.at(span),
                None => error,
            };
            Err(if state.raw_reader.get() {
                EvalError::custom(error.to_string())
            } else {
                error.into_eval(&name)
            })
        }
        "env" => environment(state, &args, engine),
        "callable-info" => {
            arity(&args, 1)?;
            callable_info(state, &args[0], engine)
        }
        "future-info" => {
            arity(&args, 1)?;
            let function = match &args[0] {
                Value::Function(function) => function,
                other => return Err(EvalError::type_error("function", other.value_type())),
            };
            let body = SyntaxNode::from_sexp(&function.body);
            validate_node(&body, engine)?;
            Ok(map([
                (
                    "params",
                    Value::Vector(Arc::new(
                        function.params.iter().cloned().map(Value::String).collect(),
                    )),
                ),
                ("env", state.retain_env(&function.env)),
                ("body", Value::Vector(Arc::new(vector![body.to_value()]))),
            ]))
        }
        "vector-swap" => {
            arity(&args, 3)?;
            let input = vector_value(&args[0])?;
            let left = integer(&args[1])?;
            let right = integer(&args[2])?;
            let left_value = input
                .get(left)
                .ok_or_else(|| EvalError::index_out_of_bounds(left, input.len()))?
                .clone();
            let right_value = input
                .get(right)
                .ok_or_else(|| EvalError::index_out_of_bounds(right, input.len()))?
                .clone();
            let mut output = input.clone();
            if left != right {
                output[left] = right_value;
                output[right] = left_value;
            }
            Ok(Value::Vector(Arc::new(output)))
        }
        "function" | "macro" => {
            let offset = usize::from(name == "macro");
            arity(&args, 4 + offset)?;
            let params = strings(&args[offset])?;
            let rest_param = optional_string(&args[offset + 1])?;
            let body = stored_body(&args[offset + 2], engine)?;
            let env = state.env(&args[offset + 3], engine)?;
            if offset == 0 {
                Ok(Value::Function(Gc::new(Function {
                    params,
                    rest_param,
                    body,
                    env,
                    compiled: None,
                    doc: Default::default(),
                })))
            } else {
                Ok(Value::Macro(Gc::new(Macro {
                    name: string(&args[0])?.into(),
                    params,
                    rest_param,
                    body,
                    env,
                    compiled: None,
                    doc: Default::default(),
                })))
            }
        }
        "call" => {
            arity(&args, 4)?;
            let env = state.env(&args[2], engine)?;
            let fallback = span(&args[3], engine)?;
            let meta = MetaEngine {
                underlying: engine,
                state,
                root: env,
            };
            let result = target_call(
                state,
                args[0].clone(),
                vector_value(&args[1])?.iter().cloned().collect(),
                &meta,
            );
            Ok(state.envelope(result, fallback, engine))
        }
        "protect" | "reader-protect" => {
            arity(&args, 3)?;
            let fallback = span(&args[2], engine)?;
            let function = match &args[0] {
                Value::Function(function)
                    if crate::gc::ptr_eq(&function.env, &state.implementation)
                        || engine.is_compiler_bundle_function(function) =>
                {
                    args[0].clone()
                }
                _ => {
                    return Err(EvalError::invalid_form(
                        "protect requires an interpreter implementation function",
                    ));
                }
            };
            let _raw_reader = if name == "reader-protect" {
                Some(RestoreBool(
                    &state.raw_reader,
                    state.raw_reader.replace(true),
                ))
            } else {
                None
            };
            let result = crate::eval::apply(
                function,
                vector_value(&args[1])?.iter().cloned().collect(),
                engine,
            )
            .and_then(|result| finish(result, engine));
            Ok(state.envelope(result, fallback, engine))
        }
        "raise" => {
            arity(&args, 1)?;
            let handle = integer(&args[0])?;
            let error = state
                .errors
                .borrow_mut()
                .get_mut(handle)
                .and_then(Option::take)
                .ok_or_else(|| EvalError::invalid_form("invalid interpreter error handle"))?;
            Err(error)
        }
        "error" => {
            arity(&args, 3)?;
            Err(typed_error(&args[0], &args[1])?.with_opt_span(span(&args[2], engine)?))
        }
        "condition" => condition(state, &args, engine),
        "module" => module(state, &args, engine),
        "zos" => zos(state, &args, engine),
        "doc" => doc_mechanism(state, &args, engine),
        "source" => {
            arity(&args, 1)?;
            let path = PathBuf::from(string(&args[0])?);
            let path = if path.is_absolute() {
                path
            } else if let Some(base) = engine.source_dir() {
                let candidate = base.join(&path);
                if engine.io().file_exists(&candidate.to_string_lossy())? {
                    candidate
                } else {
                    PathBuf::from(engine.io().current_dir()?).join(path)
                }
            } else {
                PathBuf::from(engine.io().current_dir()?).join(path)
            };
            let source = engine.io().read_file(&path.to_string_lossy())?;
            let id = engine
                .source_map()
                .register(path.to_string_lossy().into_owned(), source.clone());
            Ok(map([
                ("source", Value::String(source)),
                ("source-id", Value::Integer(id.0 as i64)),
            ]))
        }
        _ => Err(EvalError::invalid_form("unknown interpreter mechanism")),
    }
}

fn environment(state: &State, args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    minimum(args, 2)?;
    let op = keyword_text(&args[0])?;
    if op == "root" {
        arity(args, 2)?;
        return Ok(Value::Integer(0));
    }
    if op == "new" {
        arity(args, 2)?;
        let outer = if args[1] == Value::Nil {
            None
        } else {
            Some(state.env(&args[1], engine)?)
        };
        let is_frame = outer.is_some();
        let env = Gc::new(Env::new(outer));
        // ADR-072: the meta evaluator's `:new` scopes are lexical binding
        // frames (let / fn / loop frames), so head resolution treats their
        // value slots as frame slots — never a silent head fallback.
        // A `nil` outer creates a fresh root, which stays global-tier.
        if is_frame {
            env.mark_frame();
        }
        return Ok(state.retain_env(&env));
    }
    let env = state.env(&args[1], engine)?;
    match op {
        "reserve-definitions" => {
            arity(args, 3)?;
            let nodes = vector_value(&args[2])?;
            let mut forms = Vec::with_capacity(nodes.len());
            for value in nodes {
                let node = crate::syntax::SyntaxNode::from_value(value)
                    .ok_or_else(|| EvalError::invalid_form("malformed definition syntax node"))?;
                forms.push(node.to_sexp()?);
            }
            crate::special::reserve_local_definitions(&forms, &env);
            Ok(Value::Nil)
        }
        "get" => {
            arity(args, 3)?;
            let name = string(&args[2])?;
            env.get_checked(name)?
                .or_else(|| crate::special::module_forms::resolve_qualified(engine, name))
                .ok_or_else(|| {
                    // ADR-044 L1 增补注: the value-position hint matches the
                    // AST/VM faces — a name that only exists in the function
                    // slot (defun, flet, labels) reads with #'name. A
                    // special-form name gets the introspection hint instead.
                    if env.get_fn(name).is_some() {
                        EvalError::function_hint(name)
                    } else if crate::special::is_special_form_name(name) {
                        EvalError::special_form_hint(name)
                    } else {
                        EvalError::symbol_not_found(name)
                    }
                })
        }
        "owned" => {
            arity(args, 3)?;
            let value = env.get_owned_checked(string(&args[2])?)?;
            Ok(Value::Vector(Arc::new(vector![
                Value::Boolean(value.is_some()),
                value.unwrap_or(Value::Nil)
            ])))
        }
        "lookup" => {
            arity(args, 3)?;
            let name = string(&args[2])?;
            let value = env
                .get_checked(name)?
                .or_else(|| crate::special::module_forms::resolve_qualified(engine, name));
            Ok(Value::Vector(Arc::new(vector![
                Value::Boolean(value.is_some()),
                value.unwrap_or(Value::Nil)
            ])))
        }
        // ADR-044: function-slot-only lookup ([exists, value]) — the
        // compiler's compile-time test for "is there a global defun of
        // this name" decides local-slot vs global-fn emission for local
        // heads.
        "lookup-fn" => {
            arity(args, 3)?;
            let name = string(&args[2])?;
            let root = engine.env();
            let value = env
                .get_fn(name)
                .or_else(|| root.get_fn(name))
                .or_else(|| crate::special::module_forms::resolve_qualified_fn(engine, name));
            Ok(Value::Vector(Arc::new(vector![
                Value::Boolean(value.is_some()),
                value.unwrap_or(Value::Nil)
            ])))
        }
        // Function reads and function-call heads resolve only through
        // function slots, then qualified module functions.
        "lookup-callable" | "get-callable" => {
            arity(args, 3)?;
            let name = string(&args[2])?;
            let root = engine.env();
            let value = env
                .get_fn(name)
                .or_else(|| root.get_fn(name))
                .or_else(|| crate::special::module_forms::resolve_qualified_fn(engine, name));
            if op == "lookup-callable" {
                Ok(Value::Vector(Arc::new(vector![
                    Value::Boolean(value.is_some()),
                    value.unwrap_or(Value::Nil)
                ])))
            } else {
                // ADR-044 L1 增补注: all resolution misses keep the WP-07
                // wording "symbol not found" on every face (the meta face
                // said "undefined function" — a cross-face divergence). A
                // special-form name is not a miss but a non-function read:
                // same catch category, message teaches the introspection path.
                if value.is_none() && crate::special::is_special_form_name(&name) {
                    return Err(EvalError::special_form_hint(name));
                }
                value.ok_or_else(|| EvalError::function_hint(name))
            }
        }
        // Strict Lisp-2 call-head lookup: lexical/global function slots,
        // then qualified module functions. Value bindings never participate.
        "get-head-callable" => {
            arity(args, 3)?;
            let name = string(&args[2])?;
            let root = engine.env();
            if let Some(value) = env.get_fn_checked(name)? {
                return Ok(value);
            }
            if let Some(value) = root.get_fn_checked(name)? {
                return Ok(value);
            }
            if let Some(value) = crate::special::module_forms::resolve_qualified_fn(engine, name) {
                return Ok(value);
            }
            if env.get_checked(name)?.is_some() || root.get_checked(name)?.is_some() {
                Err(EvalError::head_value_hint(name))
            } else if crate::special::is_special_form_name(name) {
                Err(EvalError::special_form_hint(name))
            } else {
                Err(EvalError::symbol_not_found(name))
            }
        }
        "begin-define" => {
            arity(args, 4)?;
            let name = string(&args[2])?;
            env.begin_definition(name.to_string(), span(&args[3], engine)?);
            Ok(Value::Nil)
        }
        "set" | "update" => {
            arity(args, 4)?;
            let name = string(&args[2])?;
            if op == "set" || !env.set_global(name, args[3].clone()) {
                env.set(name.into(), args[3].clone());
            }
            Ok(args[3].clone())
        }
        // ADR-044: install a function-slot binding (self-hosted defun).
        "set-fn" => {
            arity(args, 4)?;
            let name = string(&args[2])?;
            env.set_fn(name.into(), args[3].clone());
            Ok(args[3].clone())
        }
        // ADR-083 决议 3: require/:refer installs go through the same
        // conflict-checked path as the AST face's do_require — import
        // provenance recorded, collisions typed, re-require idempotent.
        "set-imported" | "set-imported-fn" => {
            arity(args, 5)?;
            let name = string(&args[2])?;
            let source = string(&args[4])?;
            let re_import = env.is_required(&source);
            if op == "set-imported-fn" {
                env.set_imported_fn(name.to_string(), args[3].clone(), &source, re_import)?;
            } else {
                env.set_imported(name.to_string(), args[3].clone(), &source, re_import)?;
            }
            Ok(args[3].clone())
        }
        "note-required" => {
            arity(args, 3)?;
            env.note_required(string(&args[2])?);
            Ok(Value::Nil)
        }
        _ => Err(EvalError::invalid_form(
            "unknown interpreter environment operation",
        )),
    }
}

fn condition(state: &State, args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    minimum(args, 2)?;
    match keyword_text(&args[0])? {
        "make" => {
            arity(args, 4)?;
            let name = match &args[1] {
                Value::Symbol(name) => name.clone(),
                other => return Err(EvalError::type_error("symbol", other.value_type())),
            };
            let payload = vector_value(&args[2])?.clone();
            Ok(Value::Condition(Gc::new(Condition::new(
                name,
                payload,
                span(&args[3], engine)?,
            ))))
        }
        "predicate" => {
            arity(args, 2)?;
            Ok(Value::Boolean(matches!(args[1], Value::Condition(_))))
        }
        "name" => {
            arity(args, 2)?;
            match &args[1] {
                Value::Condition(condition) => Ok(Value::Symbol(condition.name.clone())),
                other => Err(EvalError::type_error("condition", other.value_type())),
            }
        }
        "uncaught" => {
            arity(args, 2)?;
            let condition = match &args[1] {
                Value::Condition(condition) => condition.clone(),
                other => return Err(EvalError::type_error("condition", other.value_type())),
            };
            // EvalError::condition seeds the error span from the
            // condition's own target span; no dispatch happens here.
            Err(EvalError::condition(Value::Condition(condition)))
        }
        "restart" => {
            arity(args, 4)?;
            let name = match &args[1] {
                Value::Symbol(name) => name.clone(),
                other => return Err(EvalError::type_error("symbol", other.value_type())),
            };
            let restart_args = vector_value(&args[2])?.clone();
            Err(EvalError::restart_requested(name, restart_args)
                .with_opt_span(span(&args[3], engine)?))
        }
        "callable" => {
            arity(args, 2)?;
            let name = match &args[1] {
                Value::Symbol(name) => name.clone(),
                other => return Err(EvalError::type_error("symbol", other.value_type())),
            };
            let captured = name;
            Ok(Value::NativeFunction(Arc::new(NativeFn::new(
                format!("restart:{captured}"),
                move |call_args, _| {
                    Err(EvalError::restart_requested(
                        &captured,
                        call_args.iter().cloned().collect(),
                    ))
                },
            ))))
        }
        "cleanup" => {
            arity(args, 4)?;
            let cause_handle = integer(&args[1])?;
            let cleanup_handle = integer(&args[2])?;
            let errors = state.errors.borrow();
            let cause = errors
                .get(cause_handle)
                .and_then(Option::as_ref)
                .ok_or_else(|| EvalError::invalid_form("invalid interpreter error handle"))?
                .clone();
            let cleanup = errors
                .get(cleanup_handle)
                .and_then(Option::as_ref)
                .ok_or_else(|| EvalError::invalid_form("invalid interpreter error handle"))?
                .clone();
            drop(errors);
            let context = cause.span_context().clone();
            Err(EvalError::WithCleanupError {
                cause: Box::new(cause),
                cleanup: Box::new(cleanup),
                span: context,
            }
            .with_opt_span(span(&args[3], engine)?))
        }
        _ => Err(EvalError::invalid_form(
            "unknown interpreter condition operation",
        )),
    }
}

fn callable_info(
    state: &State,
    value: &Value,
    engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    if let Value::Macro(mac) = value {
        if let Some(compiled) = &mac.compiled {
            let callable = Value::Function(Gc::new(Function {
                params: mac.params.clone(),
                rest_param: mac.rest_param.clone(),
                body: mac.body.clone(),
                env: mac.env.clone(),
                compiled: Some(compiled.clone()),
                doc: Default::default(),
            }));
            let body = if matches!(mac.body, Sexp::Nil) {
                Vector::new()
            } else {
                let node = SyntaxNode::from_sexp(&mac.body);
                validate_node(&node, engine)?;
                vector![node.to_value()]
            };
            return Ok(map([
                ("kind", keyword("macro")),
                ("name", Value::String(mac.name.clone())),
                (
                    "params",
                    Value::Vector(Arc::new(
                        mac.params.iter().cloned().map(Value::String).collect(),
                    )),
                ),
                (
                    "rest",
                    mac.rest_param.clone().map_or(Value::Nil, Value::String),
                ),
                ("env", state.retain_env(&mac.env)),
                ("body", Value::Vector(Arc::new(body))),
                ("compiled-callable", callable),
            ]));
        }
    }
    let (kind, name, params, rest, body, env) = match value {
        Value::Function(function) if function.compiled.is_none() => (
            "function",
            "",
            &function.params,
            &function.rest_param,
            &function.body,
            &function.env,
        ),
        Value::Macro(mac) if mac.compiled.is_none() => (
            "macro",
            mac.name.as_str(),
            &mac.params,
            &mac.rest_param,
            &mac.body,
            &mac.env,
        ),
        Value::NativeFunction(function) => {
            return Ok(map([
                ("kind", keyword("native")),
                ("name", Value::String(function.name().into())),
                ("callable", value.clone()),
                (
                    "intrinsic",
                    Value::Boolean(state.intrinsic_ids.contains(&function.id())),
                ),
            ]));
        }
        _ => return Ok(Value::Nil),
    };
    let syntax = SyntaxNode::from_sexp(body);
    validate_node(&syntax, engine)?;
    Ok(map([
        ("kind", keyword(kind)),
        ("name", Value::String(name.into())),
        (
            "params",
            Value::Vector(Arc::new(
                params.iter().cloned().map(Value::String).collect(),
            )),
        ),
        ("rest", rest.clone().map_or(Value::Nil, Value::String)),
        ("body", Value::Vector(Arc::new(vector![syntax.to_value()]))),
        ("env", state.retain_env(env)),
    ]))
}

fn target_call(
    state: &State,
    callable: Value,
    args: Vec<Value>,
    engine: &MetaEngine<'_>,
) -> Result<Value, EvalError> {
    if matches!(callable, Value::Macro(_)) {
        return Err(EvalError::invalid_form(
            "target macro must be expanded by zi-expand",
        ));
    }
    if let Value::NativeFunction(function) = &callable {
        if state.intrinsic_ids.contains(&function.id()) {
            let descriptor = callable_info(state, &callable, engine.underlying)?;
            return state.implementation_call(
                "zi-apply",
                vec![
                    descriptor,
                    Value::Vector(Arc::new(args.into_iter().collect())),
                ],
                engine.underlying,
            );
        }
    }
    finish(crate::eval::apply(callable, args, engine)?, engine)
}

fn stored_body(value: &Value, engine: &dyn EvalEngine) -> Result<Sexp, EvalError> {
    let nodes = validate_nodes(value, engine)?;
    if nodes.is_empty() {
        return Ok(Sexp::Nil);
    }
    if nodes.len() == 1 {
        return nodes[0].to_sexp();
    }
    let mut expressions = Vector::new();
    expressions.push_back(Sexp::Symbol("do".into(), None));
    for node in nodes {
        expressions.push_back(node.to_sexp()?);
    }
    Ok(Sexp::List(expressions, None))
}

fn validate_nodes(value: &Value, engine: &dyn EvalEngine) -> Result<Vec<SyntaxNode>, EvalError> {
    vector_value(value)?
        .iter()
        .map(|value| {
            let node = SyntaxNode::from_value(value)
                .ok_or_else(|| EvalError::invalid_form("malformed syntax node"))?;
            validate_node(&node, engine)?;
            Ok(node)
        })
        .collect()
}

fn validate_node(node: &SyntaxNode, engine: &dyn EvalEngine) -> Result<(), EvalError> {
    node.validate()?;
    validate_locations(node, engine)
}

fn validate_locations(node: &SyntaxNode, engine: &dyn EvalEngine) -> Result<(), EvalError> {
    if let Some(location) = node.span {
        validate_span(location, engine)?;
    }
    if let crate::syntax::Origin::MacroCall {
        call_site: Some(location),
        ..
    } = &node.origin
    {
        validate_span(*location, engine)?;
    }
    for child in &node.children {
        validate_locations(child, engine)?;
    }
    Ok(())
}

fn span(value: &Value, engine: &dyn EvalEngine) -> Result<Option<Span>, EvalError> {
    if value == &Value::Nil {
        return Ok(None);
    }
    let fields = match value {
        Value::Map(fields) if fields.len() == 5 => fields,
        _ => return Err(EvalError::invalid_form("malformed interpreter span")),
    };
    let field = |name| {
        integer(
            fields
                .get(&keyword(name))
                .ok_or_else(|| EvalError::invalid_form("malformed interpreter span"))?,
        )
    };
    let location = Span::new(
        SourceId(field("source")?),
        BytePos(field("start")?),
        BytePos(field("end")?),
        field("line")?,
        field("col")?,
    );
    validate_span(location, engine)?;
    Ok(Some(location))
}

fn validate_span(span: Span, engine: &dyn EvalEngine) -> Result<(), EvalError> {
    if span.start > span.end || span.line == 0 || span.col == 0 {
        return Err(EvalError::invalid_form("malformed interpreter span"));
    }
    if span.source_id == SourceId::NONE {
        return Ok(());
    }
    if !engine.source_map().valid_span(span) {
        return Err(EvalError::invalid_form("malformed interpreter span"));
    }
    Ok(())
}

/// ADR-070: float scalar materialization — accepts the non-finite
/// dispatch forms (`#f(inf)`, `#f(-inf)`, `#f(nan)`, `#f(-nan)`) in
/// addition to every text Rust's f64 parser takes, so the value→syntax
/// round trip through Display text stays strict in the meta face.
fn parse_float_scalar(text: &str) -> Value {
    match crate::reader::parse_nonfinite_float_text(text) {
        Some(f) => Value::Float(f),
        None => text.parse::<f64>().map_or(Value::Nil, Value::Float),
    }
}

fn scalar(kind: &str, text: &str) -> Result<Value, EvalError> {
    Ok(match kind {
        "integer" => match text.parse::<i64>() {
            Ok(v) => Value::Integer(v),
            // ADR-028 细则: integer syntax beyond the machine range is an
            // exact bigint value; anything else is not an integer node.
            Err(_) => {
                if crate::reader::is_integer_syntax(text) {
                    text.parse::<num_bigint::BigInt>()
                        .map(|b| Value::BigInt(std::sync::Arc::new(b)))
                        .unwrap_or(Value::Nil)
                } else {
                    Value::Nil
                }
            }
        },
        // ADR-070: the float channel accepts the non-finite dispatch
        // forms too — value→syntax回转 (macro expansion, Display) now
        // emits `#f(inf)`-shaped text, and the same text must read back
        // through the scalar channel in the meta face.
        "float" => parse_float_scalar(text),
        "integer-text" => text
            .parse::<i64>()
            .map_or(Value::Nil, |value| Value::String(value.to_string())),
        "float-text" => text
            .parse::<f64>()
            .map_or(Value::Nil, |value| Value::String(value.to_string())),
        // Syntax classification for the Zio reader's literal policy: an
        // integer-syntax token outside i64 must be refused there, not
        // silently re-read as an approximate float.
        "integer-syntax" => Value::Boolean(crate::reader::is_integer_syntax(text)),
        "float-syntax" => Value::Boolean(crate::reader::is_float_syntax(text)),
        // ADR-053: the rational literal syntax `[+-]?d+/d+` — the meta
        // reader refuses it (the native reader builds the value).
        "rational-syntax" => Value::Boolean(crate::reader::is_rational_syntax(text)),
        // ADR-053: the canonical text of a rational literal. An
        // INTEGRAL ratio is an integer in the tower, so the text comes
        // back as the integer's decimal text and the reader makes an
        // integer node.
        "rational-text" => match crate::reader::parse_rational_text(text) {
            Some(text) => Value::String(text),
            None => Value::Nil,
        },
        // ADR-037 integer-literal classification for the Zio reader:
        // `nil` — not an integer literal (float/symbol path); the
        // `:malformed` keyword — number-shaped but ill-formed grouping or
        // radix (the reader refuses it with the token's span); otherwise
        // the exact value as canonical decimal text, which is what the
        // native reader's integer nodes carry too.
        "integer-literal" => match crate::reader::classify_integer_literal(text) {
            crate::reader::IntegerLiteral::Valid { digits, radix } => {
                match i64::from_str_radix(&digits, radix) {
                    Ok(v) => Value::String(v.to_string()),
                    Err(_) => num_bigint::BigInt::parse_bytes(digits.as_bytes(), radix)
                        .map_or(Value::Nil, |b| Value::String(b.to_string())),
                }
            }
            crate::reader::IntegerLiteral::Malformed => Value::Keyword("malformed".into()),
            crate::reader::IntegerLiteral::NotInteger => Value::Nil,
        },
        "string-debug" => Value::String(format!("{text:?}")),
        "symbol" if !text.is_empty() => Value::Symbol(text.into()),
        "keyword" => Value::Keyword(text.into()),
        "string" => Value::String(text.into()),
        "nil" if text.is_empty() || text == "nil" => Value::Nil,
        "boolean" if text == "true" => Value::Boolean(true),
        "boolean" if text == "false" => Value::Boolean(false),
        "char" | "char-code" if text.chars().count() == 1 => {
            let character = text.chars().next().expect("one scalar");
            if kind == "char" {
                Value::Char(character)
            } else {
                Value::Integer(character as i64)
            }
        }
        _ => return Err(EvalError::invalid_form("invalid interpreter scalar")),
    })
}

fn typed_error(kind: &Value, payload: &Value) -> Result<EvalError, EvalError> {
    let error = match keyword_text(kind)? {
        "symbol" => EvalError::symbol_not_found(string(payload)?),
        "invalid-form" => EvalError::invalid_form(string(payload)?),
        "macro" => EvalError::macro_error(string(payload)?),
        "custom" => EvalError::custom(string(payload)?),
        "not-function" => EvalError::not_a_function(string(payload)?),
        "missing-required-arg" => {
            let values: Vec<Value> = vector_value(payload)?.iter().cloned().collect();
            arity(&values, 2)?;
            EvalError::missing_required_arg(integer(&values[0])?, integer(&values[1])?)
        }
        "recur-not-tail" => EvalError::recur_not_tail(),
        "recur-without-loop" => EvalError::recur_without_loop(),
        "arity" | "min-arity" | "range-arity" => {
            let values = vector_value(payload)?;
            let values: Vec<Value> = values.iter().cloned().collect();
            match keyword_text(kind)? {
                "arity" => {
                    arity(&values, 2)?;
                    EvalError::wrong_arg_count(integer(&values[0])?, integer(&values[1])?)
                }
                "min-arity" => {
                    arity(&values, 2)?;
                    EvalError::wrong_arg_count_min(integer(&values[0])?, integer(&values[1])?)
                }
                _ => {
                    arity(&values, 3)?;
                    EvalError::wrong_arg_count_range(
                        integer(&values[0])?,
                        integer(&values[1])?,
                        integer(&values[2])?,
                    )
                }
            }
        }
        "type" => {
            let values = vector_value(payload)?;
            let values: Vec<Value> = values.iter().cloned().collect();
            arity(&values, 2)?;
            let expected = match string(&values[0])? {
                "string" => "string",
                "symbol" => "symbol",
                "keyword" => "keyword",
                "number" => "number",
                "integer" => "integer",
                "boolean" => "boolean",
                "character" => "character",
                "list" => "list",
                "vector" => "vector",
                "map" => "map",
                "function" => "function",
                "callable" => "callable",
                "list or vector" => "list or vector",
                "keyword or symbol" => "keyword or symbol",
                "GenericFunction" => "GenericFunction",
                "class" => "class",
                "syntax node" => "syntax node",
                "sequence" => "sequence",
                "sequential" => "sequential",
                _ => {
                    return Err(EvalError::invalid_form(
                        "unsupported interpreter type expectation",
                    ));
                }
            };
            EvalError::type_error(expected, string(&values[1])?)
        }
        _ => return Err(EvalError::invalid_form("unknown interpreter error kind")),
    };
    Ok(error)
}

fn module(state: &State, args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    minimum(args, 2)?;
    let env = state.env(&args[1], engine)?;
    match keyword_text(&args[0])? {
        "begin-defining" => {
            arity(args, 3)?;
            // ADR-083 决议 1: the meta face marks a module body mid-definition
            // exactly like the AST/VM faces, so `require` of this name inside
            // the body is the shared circular error, never a loader miss.
            engine.begin_module_definition(&module_name(string(&args[2])?)?);
            Ok(Value::Nil)
        }
        "end-defining" => {
            arity(args, 3)?;
            engine.end_module_definition(&module_name(string(&args[2])?)?);
            Ok(Value::Nil)
        }
        "push-exports" => {
            arity(args, 2)?;
            engine.push_module_exports();
            Ok(Value::Nil)
        }
        "add-export" => {
            arity(args, 3)?;
            engine.add_module_export(string(&args[2])?.into());
            Ok(Value::Nil)
        }
        "take-exports" => {
            arity(args, 2)?;
            Ok(Value::Vector(Arc::new(
                engine
                    .take_module_exports()
                    .into_iter()
                    .map(Value::String)
                    .collect(),
            )))
        }
        "register" => {
            arity(args, 6)?;
            let name = module_name(string(&args[2])?)?;
            let exports = strings(&args[3])?.into_iter().collect();
            let source = if args[4] == Value::Nil {
                None
            } else {
                let id = SourceId(integer(&args[4])?);
                if engine.source_map().get(id).is_none() {
                    return Err(EvalError::invalid_form("unregistered module source"));
                }
                Some(id)
            };
            let doc = crate::reader::doc::attached_module(engine, span(&args[5], engine)?);
            let module = Module {
                name,
                env,
                exports,
                source,
                doc: std::cell::RefCell::new(doc),
            };
            module.validate_exports()?;
            engine.register_module(module);
            Ok(Value::Nil)
        }
        "require" => {
            arity(args, 3)?;
            let name = module_name(string(&args[2])?)?;
            // ADR-024 细则循环政策 (ADR-083 决议 1/2): a module
            // mid-definition is not loadable on any face — this catches
            // self-reference and definition-time cycles with the same typed
            // message the AST face raises, never a misleading loader miss.
            if engine.is_module_defining(&name) {
                return Err(EvalError::custom(format!(
                    "circular require: module {} is still being defined",
                    name.join(".")
                )));
            }
            let module = if let Some(module) = engine.find_module(&name) {
                module
            } else {
                let loaded = engine.call_loader(&name, "", &env).ok_or_else(|| {
                    EvalError::custom(format!(
                        "module not found: {} (no module loader configured)",
                        name.join(".")
                    ))
                })??;
                loaded.validate_exports()?;
                engine.register_module(loaded.clone());
                loaded
            };
            module.validate_exports()?;
            let mut exports = HashMap::new();
            for name in &module.exports {
                exports.insert(
                    Value::String(name.clone()),
                    module
                        .exported(name)
                        .ok_or_else(|| EvalError::symbol_not_found(name))?,
                );
            }
            Ok(map([
                // ADR-083 决议 3: the display name rides back so the
                // evaluator installs imports with do_require's exact
                // provenance source.
                ("name", Value::String(module.display_name())),
                ("exports", Value::Map(exports)),
                (
                    "names",
                    Value::Vector(Arc::new(
                        module.exports.iter().cloned().map(Value::String).collect(),
                    )),
                ),
                (
                    "function-names",
                    Value::Vector(Arc::new(
                        module
                            .exports
                            .iter()
                            .filter(|name| module.env.get_fn_owned(name).is_some())
                            .cloned()
                            .map(Value::String)
                            .collect(),
                    )),
                ),
                ("env", state.retain_env(&module.env)),
            ]))
        }
        _ => Err(EvalError::invalid_form(
            "unknown interpreter module operation",
        )),
    }
}

fn module_name(name: &str) -> Result<Vec<String>, EvalError> {
    let parts: Vec<String> = name.split('.').map(str::to_string).collect();
    if parts
        .iter()
        .any(|part| part.is_empty() || part.contains(['/', '\\', ':']))
    {
        return Err(EvalError::custom(format!("invalid module name: {name}")));
    }
    Ok(parts)
}

fn zos(state: &State, args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    use crate::zos::gf::{GFObject, GenericFunction, Method, MethodQualifier, Specializer};
    minimum(args, 2)?;
    let env = state.env(&args[1], engine)?;
    match keyword_text(&args[0])? {
        "class" => {
            arity(args, 6)?;
            let name = string(&args[2])?.to_string();
            let parent_names = strings(&args[3])?;
            let parents = crate::zos::class::resolve_super_names(&env, parent_names.iter());
            let slots = interpreter_slots(&args[4], &env, engine)?;
            let doc = crate::reader::doc::attached(engine, span(&args[5], engine)?);
            // The class identity, the revision chain and the transaction
            // live in the ZOS layer (ADR-068) — the meta face shares them
            // with the AST and instruction faces.
            let class = crate::zos::class::define_class(&env, &name, parents, slots, doc)?;
            Ok(Value::object(Box::new(crate::value::ZosInstance::new(
                class,
            ))))
        }
        "update-class" => {
            arity(args, 6)?;
            let name = string(&args[2])?.to_string();
            let parent_names = strings(&args[3])?;
            let parents = crate::zos::class::resolve_super_names(&env, parent_names.iter());
            let slots = interpreter_slots(&args[4], &env, engine)?;
            let migrations = crate::special::zos_forms::migration_map_from_value(&args[5])?;
            let class =
                crate::zos::class::update_class(&env, &name, parents, slots, migrations, None)?;
            Ok(Value::object(Box::new(crate::value::ZosInstance::new(
                class,
            ))))
        }
        "generic" => {
            arity(args, 5)?;
            let name = string(&args[2])?.to_string();
            let gf = GenericFunction::new(name.clone(), strings(&args[3])?.into_iter().collect());
            *gf.doc.borrow_mut() = crate::reader::doc::attached(engine, span(&args[4], engine)?);
            let generic = Value::object(Box::new(GFObject::new(gf)));
            env.set_fn(name, generic.clone());
            Ok(generic)
        }
        "method" => {
            arity(args, 8)?;
            let name = string(&args[2])?;
            let qualifier = match keyword_text(&args[3])? {
                "primary" => MethodQualifier::Primary,
                "before" => MethodQualifier::Before,
                "after" => MethodQualifier::After,
                "around" => MethodQualifier::Around,
                _ => return Err(EvalError::invalid_form("invalid method qualifier")),
            };
            let mut specializers = Vec::new();
            for specializer in vector_value(&args[4])? {
                specializers.push(match specializer {
                    Value::Keyword(name) if name == "t" => Specializer::T,
                    Value::String(name) => Specializer::Exact(name.clone()),
                    _ => return Err(EvalError::invalid_form("invalid method specializer")),
                });
            }
            let params = strings(&args[5])?;
            if params.len() != specializers.len() {
                return Err(EvalError::invalid_form(
                    "method specializer/parameter count mismatch",
                ));
            }
            let doc = crate::reader::doc::attached(engine, span(&args[7], engine)?);
            let method = Gc::new(Method {
                doc: std::cell::RefCell::new(doc),
                specializers,
                qualifier,
                body: Gc::new(Function {
                    params,
                    rest_param: None,
                    body: stored_body(&args[6], engine)?,
                    env: env.clone(),
                    compiled: None,
                    doc: Default::default(),
                }),
            });
            // ADR-081 决定 7: the same typed target failures as the AST
            // and instruction faces.
            let generic = crate::zos::gf::resolve_method_target(&env, name)?;
            generic.add_method(method);
            Ok(Value::Nil)
        }
        "next" => {
            arity(args, 2)?;
            let next = env.get("*next-method*").ok_or_else(|| {
                EvalError::custom("no next method available (call-next-method outside method)")
            })?;
            if !matches!(next, Value::NativeFunction(_)) {
                return Err(EvalError::custom("*next-method* is not a function"));
            }
            target_call(
                state,
                next,
                Vec::new(),
                &MetaEngine {
                    underlying: engine,
                    state,
                    root: env,
                },
            )
        }
        "package" => {
            // Real first-class package through the underlying engine
            // (WP-07 slice 2, ADR-024 细则 2): the same semantics as the
            // compiled surface's defpackage, so both paths share one
            // name system instead of a second stub.
            arity(args, 5)?;
            let name = string(&args[2])?.to_string();
            let uses = strings(&args[3])?;
            let exports = strings(&args[4])?;
            let pkg = match engine.find_package(&name) {
                Some(existing) => {
                    let carried = existing.interned();
                    let fresh = Gc::new(crate::zos::package::Package::new(name.clone()));
                    for interned in carried {
                        fresh.intern(&interned);
                    }
                    fresh
                }
                None => Gc::new(crate::zos::package::Package::new(name.clone())),
            };
            for use_name in &uses {
                let target = engine.find_package(use_name).ok_or_else(|| {
                    EvalError::custom(format!(
                        "defpackage :{name} uses :{use_name}, but no package with that name is registered"
                    ))
                })?;
                crate::zos::package::Package::add_use(&pkg, &target).map_err(EvalError::custom)?;
            }
            for sym in &exports {
                pkg.intern(sym);
                pkg.export(sym).map_err(EvalError::custom)?;
            }
            engine.register_package(pkg.clone());
            Ok(Value::Package(pkg))
        }
        _ => Err(EvalError::invalid_form(
            "unknown interpreter object operation",
        )),
    }
}

fn doc_mechanism(
    state: &State,
    args: &[Value],
    engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    minimum(args, 2)?;
    match keyword_text(&args[0])? {
        "lookup" => {
            arity(args, 3)?;
            let env = state.env(&args[1], engine)?;
            let name = string(&args[2])?;
            Ok(crate::special::doc_forms::documentation_for_name(
                name, &env, engine,
            ))
        }
        "of-value" => {
            arity(args, 3)?;
            let env = state.env(&args[1], engine)?;
            Ok(crate::special::doc_forms::documentation_for_value(
                &args[2], &env, engine,
            ))
        }
        "set-name" => {
            arity(args, 4)?;
            let env = state.env(&args[1], engine)?;
            let name = string(&args[2])?;
            crate::special::doc_forms::set_by_name(name, &args[3], &env, engine)
        }
        "set-value" => {
            arity(args, 4)?;
            let env = state.env(&args[1], engine)?;
            crate::special::doc_forms::set_on_value(&args[2], &args[3], &env, engine)
        }
        "attach-value" => {
            arity(args, 3)?;
            let doc = crate::reader::doc::attached(engine, span(&args[2], engine)?);
            crate::doc::set_value_documentation(&args[1], doc);
            Ok(args[1].clone())
        }
        "attach-binding" => {
            arity(args, 4)?;
            let env = state.env(&args[1], engine)?;
            let name = string(&args[2])?;
            let doc = crate::reader::doc::attached(engine, span(&args[3], engine)?);
            env.set_doc(name, doc);
            Ok(Value::Nil)
        }
        _ => Err(EvalError::invalid_form("unknown interpreter doc operation")),
    }
}

struct RootEngine<'a> {
    underlying: &'a dyn EvalEngine,
    root: &'a Gc<Env>,
}
impl EvalRuntime for RootEngine<'_> {
    fn eval_expr(
        &self,
        expression: &Sexp,
        env: &Gc<Env>,
        tail: bool,
    ) -> Result<TailResult, EvalError> {
        self.underlying.eval_expr(expression, env, tail)
    }
    fn env(&self) -> &Gc<Env> {
        self.root
    }
    fn source_map(&self) -> &Arc<SourceMap> {
        self.underlying.source_map()
    }
    fn source_dir(&self) -> Option<PathBuf> {
        self.underlying.source_dir()
    }
    fn set_source_dir(&self, dir: Option<PathBuf>) {
        self.underlying.set_source_dir(dir)
    }
    fn io(&self) -> &dyn crate::io::IoHost {
        self.underlying.io()
    }
    fn observation(&self) -> &crate::observer::Observation {
        self.underlying.observation()
    }
    fn spend(&self, units: u64) -> Result<(), EvalError> {
        self.underlying.spend(units)
    }
}

struct MetaEngine<'a> {
    underlying: &'a dyn EvalEngine,
    state: &'a State,
    root: Gc<Env>,
}
impl EvalRuntime for MetaEngine<'_> {
    fn eval_expr(
        &self,
        expression: &Sexp,
        env: &Gc<Env>,
        _tail: bool,
    ) -> Result<TailResult, EvalError> {
        let syntax = SyntaxNode::from_sexp(expression);
        validate_node(&syntax, self.underlying)?;
        let handle = self.state.retain_env(env);
        self.state
            .implementation_call(
                "zi-eval",
                vec![Value::Vector(Arc::new(vector![syntax.to_value()])), handle],
                self.underlying,
            )
            .map(TailResult::Value)
    }
    fn env(&self) -> &Gc<Env> {
        &self.root
    }
    fn source_map(&self) -> &Arc<SourceMap> {
        self.underlying.source_map()
    }
    fn source_dir(&self) -> Option<PathBuf> {
        self.underlying.source_dir()
    }
    fn set_source_dir(&self, dir: Option<PathBuf>) {
        self.underlying.set_source_dir(dir)
    }
    fn io(&self) -> &dyn crate::io::IoHost {
        self.underlying.io()
    }
    fn observation(&self) -> &crate::observer::Observation {
        self.underlying.observation()
    }
    fn spend(&self, units: u64) -> Result<(), EvalError> {
        self.underlying.spend(units)
    }
}

macro_rules! delegate_modules {
    ($engine:ty) => {
        impl ModuleRegistry for $engine {
            fn register_module(&self, module: Module) {
                self.underlying.register_module(module);
            }
            fn find_module(&self, name: &[String]) -> Option<Module> {
                self.underlying.find_module(name)
            }
            fn is_module_loaded(&self, name: &[String]) -> bool {
                self.underlying.is_module_loaded(name)
            }
            fn call_loader(
                &self,
                name: &[String],
                source: &str,
                parent: &Gc<Env>,
            ) -> Option<Result<Module, EvalError>> {
                self.underlying.call_loader(name, source, parent)
            }
            fn begin_loading(&self, path: &Path) -> Result<(), EvalError> {
                self.underlying.begin_loading(path)
            }
            fn end_loading(&self, path: &Path) {
                self.underlying.end_loading(path);
            }
            fn push_module_exports(&self) {
                self.underlying.push_module_exports();
            }
            fn add_module_export(&self, name: String) {
                self.underlying.add_module_export(name);
            }
            fn take_module_exports(&self) -> Vec<String> {
                self.underlying.take_module_exports()
            }
            fn begin_module_definition(&self, name: &[String]) {
                self.underlying.begin_module_definition(name);
            }
            fn end_module_definition(&self, name: &[String]) {
                self.underlying.end_module_definition(name);
            }
            fn is_module_defining(&self, name: &[String]) -> bool {
                self.underlying.is_module_defining(name)
            }
            fn register_package(&self, pkg: Gc<crate::zos::package::Package>) {
                self.underlying.register_package(pkg);
            }
            fn find_package(&self, name: &str) -> Option<Gc<crate::zos::package::Package>> {
                self.underlying.find_package(name)
            }
            fn current_package(&self) -> Option<Gc<crate::zos::package::Package>> {
                self.underlying.current_package()
            }
            fn set_current_package(&self, pkg: Option<Gc<crate::zos::package::Package>>) {
                self.underlying.set_current_package(pkg);
            }
        }
    };
}
delegate_modules!(RootEngine<'_>);
delegate_modules!(MetaEngine<'_>);

impl EvalEngine for RootEngine<'_> {
    fn compiler_env(&self) -> Option<Gc<Env>> {
        self.underlying.compiler_env()
    }

    fn intercept_native(
        &self,
        function: &NativeFn,
        args: &[Value],
    ) -> Option<Result<Value, EvalError>> {
        self.underlying.intercept_native(function, args)
    }
    fn intercept_macro(&self, mac: &Gc<Macro>, args: &[Value]) -> Option<Result<Value, EvalError>> {
        self.underlying.intercept_macro(mac, args)
    }
}

impl EvalEngine for MetaEngine<'_> {
    fn compiler_env(&self) -> Option<Gc<Env>> {
        self.underlying.compiler_env()
    }

    fn intercept_native(
        &self,
        function: &NativeFn,
        args: &[Value],
    ) -> Option<Result<Value, EvalError>> {
        if !self.state.intrinsic_ids.contains(&function.id()) {
            return None;
        }
        Some(
            callable_info(
                self.state,
                &Value::NativeFunction(Arc::new(function.clone())),
                self.underlying,
            )
            .and_then(|descriptor| {
                self.state.implementation_call(
                    "zi-apply",
                    vec![
                        descriptor,
                        Value::Vector(Arc::new(args.iter().cloned().collect())),
                    ],
                    self.underlying,
                )
            }),
        )
    }
    fn intercept_macro(&self, mac: &Gc<Macro>, args: &[Value]) -> Option<Result<Value, EvalError>> {
        Some((|| {
            let descriptor =
                callable_info(self.state, &Value::Macro(mac.clone()), self.underlying)?;
            let mut call_data = vector![Value::Symbol(mac.name.clone())];
            call_data.extend(args.iter().cloned());
            let call_node = self.state.implementation_call(
                "zi-expand-data",
                vec![
                    Value::from_spine(Arc::new(call_data)),
                    Value::String(mac.name.clone()),
                    Value::Nil,
                ],
                self.underlying,
            )?;
            let node = SyntaxNode::from_value(&call_node)
                .ok_or_else(|| EvalError::invalid_form("malformed macro callback syntax"))?;
            let arguments = Value::Vector(Arc::new(
                node.children
                    .iter()
                    .skip(1)
                    .map(SyntaxNode::to_value)
                    .collect(),
            ));
            let expanded = self.state.implementation_call(
                "zi-expand",
                vec![descriptor, arguments, call_node],
                self.underlying,
            )?;
            self.state
                .implementation_call("syntax->data", vec![expanded], self.underlying)
        })())
    }
}

fn finish(mut result: TailResult, engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    loop {
        match result {
            TailResult::Value(value) => return Ok(value),
            TailResult::TailCall(function, args) => {
                result = crate::eval::apply(function, args, engine)?
            }
            TailResult::Recur(_) => return Err(EvalError::recur_without_loop()),
        }
    }
}

fn error_context_mut(error: &mut EvalError) -> &mut SpanContext {
    match error {
        EvalError::SymbolNotFound(_, context)
        | EvalError::GenericFunctionNotFound(_, context)
        | EvalError::UndefinedFunction(_, context)
        | EvalError::FunctionHint(_, context)
        | EvalError::HeadValueHint(_, context)
        | EvalError::SpecialFormHint(_, context)
        | EvalError::UnhandledEffect(_, context)
        | EvalError::InvalidForm(_, context)
        | EvalError::MacroError(_, context)
        | EvalError::Custom(_, context)
        | EvalError::ContinuationTransfer { span: context, .. }
        | EvalError::Paused { span: context, .. } => context,
        EvalError::ParkEffect(p) => &mut p.span,
        EvalError::NotAFunction { span, .. }
        | EvalError::WrongArgCount { span, .. }
        | EvalError::WrongArgCountMin { span, .. }
        | EvalError::MissingRequiredArg { span, .. }
        | EvalError::WrongArgCountRange { span, .. }
        | EvalError::IndexOutOfBounds { span, .. }
        | EvalError::TypeError { span, .. }
        | EvalError::DivisionByZero { span }
        | EvalError::RecurNotTail { span }
        | EvalError::RecurWithoutLoop { span }
        | EvalError::Cancelled { span, .. }
        | EvalError::CapabilityDenied { span, .. }
        | EvalError::ContinuationBarrier { span, .. }
        | EvalError::TimedOut { span, .. }
        | EvalError::LoadError(_, span)
        | EvalError::Condition { span, .. }
        | EvalError::RestartRequested { span, .. }
        | EvalError::WithCleanupError { span, .. }
        | EvalError::ReadOnlyPath { span, .. }
        | EvalError::QuotaExceeded { span, .. }
        | EvalError::EncodingError { span, .. }
        | EvalError::Cffi { span, .. } => span,
        EvalError::UninitializedBinding { span, .. } => span,
        EvalError::NotAGenericFunction { span, .. } => span,
        EvalError::PerformRequest(p) => &mut p.span,
        EvalError::EffectContinuationWrongRun { span, .. }
        | EvalError::EffectContinuationWrongFiber { span, .. }
        | EvalError::CompilerDiagnostic { span, .. } => span,
        EvalError::FuturePark { span, .. } | EvalError::FutureDeadlock { span, .. } => span,
    }
}

fn keyword(name: &str) -> Value {
    Value::Keyword(name.into())
}
fn map<const N: usize>(entries: [(&str, Value); N]) -> Value {
    Value::Map(
        entries
            .into_iter()
            .map(|(name, value)| (keyword(name), value))
            .collect(),
    )
}
fn string(value: &Value) -> Result<&str, EvalError> {
    match value {
        Value::String(text) => Ok(text),
        _ => Err(EvalError::type_error("string", value.value_type())),
    }
}
fn optional_string(value: &Value) -> Result<Option<String>, EvalError> {
    if value == &Value::Nil {
        Ok(None)
    } else {
        Ok(Some(string(value)?.into()))
    }
}
fn keyword_text(value: &Value) -> Result<&str, EvalError> {
    match value {
        Value::Keyword(text) => Ok(text),
        _ => Err(EvalError::type_error("keyword", value.value_type())),
    }
}
fn integer(value: &Value) -> Result<usize, EvalError> {
    match value {
        Value::Integer(number) => usize::try_from(*number)
            .map_err(|_| EvalError::invalid_form("negative interpreter index")),
        _ => Err(EvalError::type_error("integer", value.value_type())),
    }
}
fn vector_value(value: &Value) -> Result<&Vector<Value>, EvalError> {
    match value {
        Value::Vector(values) => Ok(values),
        _ => Err(EvalError::type_error("vector", value.value_type())),
    }
}

/// Slot definitions carried by the meta face's slot metadata: a vector
/// of maps with `name`, `initargs` and `accessor` (and an optional
/// `type` — ADR-068's declared slot type).
fn interpreter_slots(
    value: &Value,
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Result<Vec<crate::zos::object::SlotDefinition>, EvalError> {
    let mut slots = Vec::new();
    for slot in vector_value(value)? {
        let fields = match slot {
            Value::Map(fields) if fields.len() >= 3 => fields,
            _ => {
                return Err(EvalError::invalid_form(
                    "malformed interpreter slot metadata",
                ));
            }
        };
        let field = |name| {
            fields
                .get(&keyword(name))
                .ok_or_else(|| EvalError::invalid_form("malformed interpreter slot metadata"))
        };
        let type_name = match fields.get(&keyword("type")) {
            Some(value) => optional_string(value)?,
            None => None,
        };
        let has_initform = matches!(
            fields.get(&keyword("has-initform")),
            Some(Value::Boolean(true))
        );
        let (initform, initform_sexp, initform_env) = if has_initform {
            let init_val = field("initform")?;
            let node = SyntaxNode::from_value(init_val)
                .ok_or_else(|| EvalError::invalid_form("malformed interpreter slot initform"))?;
            validate_node(&node, engine)?;
            let sexp = node.to_sexp()?;
            (
                Some(Value::from(sexp.clone())),
                Some(sexp),
                Some(env.clone()),
            )
        } else {
            (None, None, None)
        };
        let definition_site = match fields.get(&keyword("span")) {
            Some(value) => span(value, engine)?,
            None => None,
        };
        let slot_doc = crate::reader::doc::attached(engine, definition_site);
        slots.push(crate::zos::object::SlotDefinition {
            doc: std::cell::RefCell::new(slot_doc),
            name: string(field("name")?)?.into(),
            initargs: strings(field("initargs")?)?.into_iter().collect(),
            accessor: optional_string(field("accessor")?)?,
            type_name,
            initform,
            initform_sexp,
            initform_env,
            definition_site,
        });
    }
    Ok(slots)
}
fn strings(value: &Value) -> Result<Vector<String>, EvalError> {
    vector_value(value)?
        .iter()
        .map(|value| string(value).map(str::to_string))
        .collect()
}
fn arity(args: &[Value], expected: usize) -> Result<(), EvalError> {
    if args.len() == expected {
        Ok(())
    } else {
        Err(EvalError::wrong_arg_count(expected, args.len()))
    }
}
fn minimum(args: &[Value], expected: usize) -> Result<(), EvalError> {
    if args.len() >= expected {
        Ok(())
    } else {
        Err(EvalError::wrong_arg_count_min(expected, args.len()))
    }
}

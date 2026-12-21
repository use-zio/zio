//! Native storage and capability mechanisms for the source-defined interpreter.
//! Only the embedded implementation sources cross the Rust reader/evaluator.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use im::{Vector, vector};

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

const SOURCES: [(&str, &str); 2] = [
    (
        "<zio-interpreter/reader>",
        include_str!("../assets/interpreter/reader.zio"),
    ),
    (
        "<zio-interpreter/expand>",
        include_str!("../assets/interpreter/expand.zio"),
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
    // ADR-087 S6b: the compiled map/reduce/mapcar closures replaced the
    // Rust traversal natives, but they carry no name metadata a descriptor
    // could read. Registration captures their identities so the meta face
    // keeps routing their walks in-machine (zi-e-hof) instead of across a
    // nested host machine boundary that drops :handlers/:restarts frames.
    hof_ids: std::collections::HashMap<usize, &'static str>,
    errors: RefCell<Vec<Option<EvalError>>>,
    // ADR-087 决定 2: the meta face's class-catch projection, memoized
    // per retained error handle — one episode projects its condition
    // instance exactly once (the VM keeps the same per-episode cache).
    catch_conditions: RefCell<std::collections::HashMap<usize, Option<Value>>>,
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
        crate::bootstrap::bind_dot_mechanism_macro(&self.implementation);
        for (name, source) in SOURCES {
            self.install_source(engine, name, source)?;
        }
        for name in ["zi-read", "zi-apply", "zi-expand", "zi-expand-data"] {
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
                        Value::Symbol((name.to_string()).into()),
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
                        ("message", Value::String((message).into())),
                        ("restart-name", name),
                        ("restart-args", args),
                    ])
                } else {
                    map([
                        ("ok", Value::Boolean(false)),
                        ("error", Value::Integer(handle as i64)),
                        ("type", keyword(kind)),
                        ("message", Value::String((message).into())),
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
    "interpreter/env (op & args) — 关键字分发的环境机制操作：root/new/get/owned/lookup/lookup-fn/lookup-prelude-fn/lookup-callable/get-callable/set 等。\n  环境句柄是不透明整数，只能由本族原语产生，勿手工构造。\n  lookup-prelude-fn 只读链路最外层的 prelude 根（模块体的 live-env 回退用），不经过用户 root 也不走限定名。"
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

/// Opt-in: alias the public reference entries (`zio-meta-read`,
/// `zio-meta-eval`) into the shared base env, bound to the SAME
/// interpreter State the private compiler-env entries use. The default
/// assembly (`language_context*`) installs only the mechanism natives
/// the compiled frontend calls plus the private track — the
/// metacircular surface is a reference face, not a production entry.
/// Hosts that document it (the CLI tool surface) and reference tests
/// that drive the entries from Zio source call this explicitly.
pub fn register(ctx: &EvalContext) {
    if ctx.compiler_env.get_fn("zio--meta-eval").is_none() {
        register_with_scope(ctx, Rc::new(Cell::new(0)));
    }
    let base = crate::bootstrap::base_env(ctx);
    for (public, private) in [
        ("zio-meta-read", "zio--meta-read"),
        ("zio-meta-eval", "zio--meta-eval"),
    ] {
        if let Some(function) = ctx.compiler_env.get_fn(private) {
            base.set_fn(public.to_string(), function);
        }
    }
}

/// The definition-site lane ops (ADR-087 privacy seam): reachable ONLY
/// through the private `zio--env` binding in the compiler bundle's env
/// and the meta-interpreter's implementation env. The public
/// `interpreter/env` refuses them — the gate is the op NAME itself, never
/// a user-controlled span, env handle, source name or provenance flag
/// (procedural macro callbacks run inside expansion, so no such flag
/// can distinguish a user caller).
fn gated_lane_op(arg: Option<&Value>) -> Option<&'static str> {
    const LANE_OPS: [&str; 7] = [
        "defsite",
        "defsite-fn",
        "defsite-set",
        "fn-owned",
        "owned",
        "identity",
        "macro-arg-data",
    ];
    match arg {
        Some(Value::Keyword(op)) => LANE_OPS.iter().copied().find(|lane| lane == op),
        _ => None,
    }
}

pub(crate) fn register_with_scope(ctx: &EvalContext, loader_scope: Rc<Cell<usize>>) {
    // One State per context chain: a module require inside a meta
    // evaluation builds its child context on the SAME base and compiler
    // envs, and re-registering here would swap a fresh State under the
    // live private lane mid-evaluation. The first install wins; the
    // profile's loader scope is already baked into it.
    if ctx.compiler_env.get_fn("zio--meta-eval").is_some() {
        return;
    }
    let base = crate::bootstrap::base_env(ctx);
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
            "call",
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
        hof_ids: ["map", "reduce", "mapcar"]
            .into_iter()
            .filter_map(|name| match base.get_fn(name) {
                Some(Value::Function(function)) if function.compiled.is_some() => {
                    Some((function.cell_id(), name))
                }
                _ => None,
            })
            .collect(),
        errors: RefCell::new(Vec::new()),
        catch_conditions: RefCell::new(std::collections::HashMap::new()),
        loader_scope,
    });
    for name in [
        "chars",
        "byte-count",
        "scalar",
        "reader-error",
        "env",
        "callable-info",
        "apply-macro",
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
                // ADR-087 privacy seam: the definition-site lane is
                // private to the compiler bundle and the meta-interpreter.
                // The PUBLIC surface refuses its ops outright — no env
                // handle, no user-controlled span or source name decides
                // anything; the ops simply do not exist here. The private
                // routes reach the SAME dispatch through `zio--env`,
                // registered only in the two private environments below.
                if name == "env" {
                    if let Some(op) = gated_lane_op(args.first()) {
                        return Err(EvalError::custom(format!(
                            "definition-site lane is private: interpreter/env {op} \
                             is not reachable from user code"
                        )));
                    }
                }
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

    // The private lane dispatch: the SAME `env` mechanism without the
    // public gate, registered ONLY in the two private environments —
    // the meta-interpreter's implementation env and the compiler
    // bundle's env (a sibling of the user root, never in its chain).
    // User code reaches neither, so no spelling, handle or handle
    // forgery routes a lane op; the public `interpreter/env` above
    // refuses the lane ops outright. The lane keeps only a Weak handle:
    // the private reference entries below (and the public aliases when
    // a host opts in) are the strong owners, so no Rc cycle forms
    // through State → implementation env → lane.
    let weak = Rc::downgrade(&state);
    let lane = Value::NativeFunction(Arc::new(
        NativeFn::new("zio--env", move |args, engine| {
            let state = weak
                .upgrade()
                .ok_or_else(|| EvalError::invalid_form("expired interpreter context"))?;
            HandleScope::track(&state);
            mechanism(&state, "env", args.to_vec(), engine)
        })
        .with_metadata(interp_meta("env")),
    ));
    state
        .implementation
        .set_fn("zio--env".to_string(), lane.clone());
    ctx.compiler_env.set_fn("zio--env".to_string(), lane);

    // The reference track: PRIVATE compiler-env entries (WP-02). The
    // default assembly installs no `zio-meta-*` binding in the base
    // env — `interpreter::register` is the explicit opt-in that
    // aliases these same closures (same State, same loader scope)
    // into the base env, and the Rust `eval_source`/`read_source`
    // API drives the private names directly.
    for (name, evaluate) in [("zio--meta-read", false), ("zio--meta-eval", true)] {
        let state = state.clone();
        let meta = if evaluate {
            &ZIO_META_EVAL_META
        } else {
            &ZIO_META_READ_META
        };
        ctx.compiler_env.set_fn(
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

/// Execute source through the authoritative bytecode VM (ADR-001: evaluator.zio retired).
pub fn eval_source(ctx: &EvalContext, name: &str, source: &str) -> Result<Value, EvalError> {
    crate::bytecode::run_source(ctx, name, source)
}

/// Read source through the source-defined lexer/reader into strict syntax nodes.
pub fn read_source(ctx: &EvalContext, name: &str, source: &str) -> Result<Value, EvalError> {
    public_entry(ctx, "zio--meta-read", name, source)
}

fn public_entry(
    ctx: &EvalContext,
    entry: &str,
    name: &str,
    source: &str,
) -> Result<Value, EvalError> {
    // The Rust reference API drives the PRIVATE compiler-env entries
    // directly: no public alias has to exist in the base env. A context
    // assembled without the interpreter (a bare test context) installs
    // on first use, with a fresh loader scope — the reference track it
    // serves never requires through a profile meta scope.
    let function = match ctx.compiler_env.get_fn(entry) {
        Some(function) => function,
        None => {
            register_with_scope(ctx, Rc::new(Cell::new(0)));
            ctx.compiler_env
                .get_fn(entry)
                .ok_or_else(|| EvalError::symbol_not_found(entry))?
        }
    };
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
                    ("text", Value::String((scalar.to_string()).into())),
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
                "empty-keyword" => ReaderError::EmptyKeyword(string(&args[1])?.into()),
                "number" => ReaderError::IntegerOutOfRange(string(&args[1])?.into()),
                // ADR-037: number-shaped tokens that violate the
                // grouping/radix rules, and `#|` comments that never
                // reach their `|#`.
                "malformed-number" => ReaderError::MalformedNumber(string(&args[1])?.into()),
                "unterminated-block-comment" => ReaderError::UnterminatedBlockComment,
                // ADR-090: raw foreign/DSL blocks whose symmetric
                // closer never arrives before EOF.
                "unterminated-raw-block" => ReaderError::UnterminatedRawBlock,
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
        "apply-macro" => {
            arity(&args, 2)?;
            let Value::Map(desc) = &args[0] else {
                return Err(EvalError::type_error(
                    "macro descriptor map",
                    args[0].value_type(),
                ));
            };
            let call_args: Vec<Value> = match &args[1] {
                Value::Vector(v) => v.iter().cloned().collect(),
                Value::List(pair) => pair.items.iter().cloned().collect(),
                Value::Nil => Vec::new(),
                other => return Err(EvalError::type_error("vector", other.value_type())),
            };
            let callable = desc
                .get(&Value::Keyword("compiled-callable".into()))
                .or_else(|| desc.get(&Value::Keyword("callable".into())))
                .cloned()
                .ok_or_else(|| EvalError::invalid_form("macro descriptor missing callable"))?;
            crate::bytecode::call_value(callable, call_args, engine)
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
                        function
                            .params
                            .iter()
                            .cloned()
                            .map(|s| Value::String(s.into()))
                            .collect(),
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
                ("source", Value::String((source).into())),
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
    if op == "macro-arg-data" {
        arity(args, 2)?;
        let node = crate::syntax::SyntaxNode::from_value(&args[1])
            .ok_or_else(|| EvalError::invalid_form("malformed macro argument syntax node"))?;
        return Ok(Value::from(node.to_sexp()?));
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
        // The REAL environment identity behind a retained handle. The
        // portable defsite pass (expand.zio zi--hyg-defsite-bind) mints
        // its operational spelling from this — the SAME reference
        // identity the Rust hygiene layer uses (`name__ds<Env::id>`),
        // so a cross-module require install and a VM/meta-face
        // expansion agree on one mirror per private binding, never two
        // alias sets at the caller.
        "id" => {
            arity(args, 2)?;
            Ok(Value::Integer(env.id() as i64))
        }
        // The DURABLE identity the defsite lane key derives from
        // (ADR-087 定义处卫生): the module display path when this env
        // owns a module, else the process-internal env id. The portable
        // defsite pass (expand.zio zi--hyg-defsite-bind) mints its lane
        // key from this, and the Rust hygiene layer mints the same key
        // from `Env::defsite_identity` — one key per private binding,
        // never two alias sets.
        "identity" => {
            arity(args, 2)?;
            Ok(Value::String((env.defsite_identity()).into()))
        }
        // The private lane (ADR-087 定义处卫生 scoped route): the ONLY
        // resolution path to a definition-site private binding. Plain
        // symbol resolution never consults the lane, so no user
        // spelling — source-typed, forged through string→symbol, or
        // extracted from a published expansion — can address it.
        "defsite" => {
            arity(args, 3)?;
            let key = string(&args[2])?;
            let value = env
                .get_defsite(&key)
                .or_else(|| crate::special::module_forms::defsite_relocate(engine, &key))
                .and_then(|(_, v)| v);
            Ok(Value::Vector(Arc::new(vector![
                Value::Boolean(value.is_some()),
                value.unwrap_or(Value::Nil)
            ])))
        }
        // The lane's FUNCTION slot — the strict Lisp-2 head route.
        "defsite-fn" => {
            arity(args, 3)?;
            let key = string(&args[2])?;
            let fn_value = env
                .get_defsite(&key)
                .or_else(|| crate::special::module_forms::defsite_relocate(engine, &key))
                .and_then(|(f, _)| f);
            Ok(Value::Vector(Arc::new(vector![
                Value::Boolean(fn_value.is_some()),
                fn_value.unwrap_or(Value::Nil)
            ])))
        }
        // Register one private binding in this env's lane. The portable
        // defsite pass calls it on the DEFINITION env (same-file
        // resolution); the require install calls it on the IMPORTING env
        // (cross-module resolution). Idempotent per key.
        "defsite-set" => {
            arity(args, 5)?;
            let key = string(&args[2])?;
            let fn_value = match &args[3] {
                Value::Nil => None,
                other => Some(other.clone()),
            };
            let value = match &args[4] {
                Value::Nil => None,
                other => Some(other.clone()),
            };
            env.set_defsite(&key, fn_value, value);
            Ok(Value::Nil)
        }
        // Strictly-owned function-slot probe ([exists, value]) — NO
        // root fallback. The defsite ownership test (expand.zio
        // zi--hyg-defsite-fn-owned) must mistake neither a root/core
        // binding nor another module's export for a definition-site
        // dependency: only bindings the DEFINITION env owns are
        // mirrored, matching hygiene.rs defsite_slots (get_fn_owned).
        "fn-owned" => {
            arity(args, 3)?;
            let name = string(&args[2])?;
            let value = env.get_fn_owned(name);
            Ok(Value::Vector(Arc::new(vector![
                Value::Boolean(value.is_some()),
                value.unwrap_or(Value::Nil)
            ])))
        }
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
            // ADR-087 定义处卫生: a plain symbol spelling of a lane key
            // is never a route — the lane is reachable only through the
            // expander's dsref node. A user-supplied spelling (forged
            // via string→symbol or extracted from a published expansion)
            // gets the typed capture-conflict refusal.
            if crate::hygiene::is_defsite_spelling(&name) {
                return Err(crate::hygiene::defsite_capture_conflict(&name));
            }
            env.get_checked(name)?
                .or_else(|| crate::special::module_forms::resolve_qualified_in(engine, &env, name))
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
                .or_else(|| crate::special::module_forms::resolve_qualified_in(engine, &env, name));
            Ok(Value::Vector(Arc::new(vector![
                Value::Boolean(value.is_some()),
                value.unwrap_or(Value::Nil)
            ])))
        }
        // ADR-044: function-slot-only lookup ([exists, value]) — the
        // compiler's compile-time test for "is there a global defun of
        // this name" decides local-slot vs global-fn emission for local
        // heads.
        "lookup-fn" | "lookup-prelude-fn" => {
            // Arity 3 is the plain probe; arity 4 carries an explicit
            // prelude-hide flag (ADR-087 prelude 定制) — the compile
            // face's mask table rides THIS flag into the same gated
            // lookup the runtime uses, so a module's prelude mask hides
            // only the base tier while script and enclosing-module
            // macros keep expanding. No second table, no new visibility.
            if args.len() != 3 && args.len() != 4 {
                return Err(EvalError::invalid_form(
                    "lookup-fn expects [env name] with an optional hide-prelude flag",
                ));
            }
            let name = string(&args[2])?;
            let explicit_hide = args
                .get(3)
                .is_some_and(|flag| matches!(flag, Value::Boolean(true)));
            let root = engine.env();
            // ONE mask for both legs: the frame chain's own mask OR the
            // compile face's explicit flag. Both filter only the shared
            // base env at the walk's outermost frame.
            let hide = env.prelude_hides_from(name) || explicit_hide;
            if op == "lookup-prelude-fn" {
                // ADR-098 决定 3: the module body's live-env fallback
                // reads the PRELUDE TIER only — the outermost env of the
                // chain — never the user root and never a qualified
                // module name. The prelude mask still applies: a masked
                // name drops out here too.
                let prelude = crate::special::module_forms::prelude_env(engine);
                let value = prelude.get_fn_gated(name, hide);
                return Ok(Value::Vector(Arc::new(vector![
                    Value::Boolean(value.is_some()),
                    value.unwrap_or(Value::Nil)
                ])));
            }
            let value = env
                .get_fn_gated(name, hide)
                .or_else(|| {
                    // ADR-098 决定 3: a module body never reaches the
                    // requiring scope's private bindings through the
                    // engine root. The probe runs only on the miss leg.
                    if env.in_module_scope() {
                        return None;
                    }
                    root.get_fn_gated(name, hide)
                })
                .or_else(|| {
                    crate::special::module_forms::resolve_qualified_fn_in(engine, &env, name)
                });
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
            // ADR-098 决定 3: the engine-root walk stops at the module's
            // own visible face — one probe for both walks.
            let in_module = env.in_module_scope();
            let value = env
                .get_fn(name)
                .or_else({
                    // ADR-087 prelude 定制: same root-walk gate as
                    // `lookup-fn`.
                    let hide = env.prelude_hides_from(name);
                    move || {
                        if in_module {
                            return None;
                        }
                        root.get_fn_gated(name, hide)
                    }
                })
                .or_else(|| {
                    crate::special::module_forms::resolve_qualified_fn_in(engine, &env, name)
                });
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
            // ADR-087 定义处卫生: the head position never resolves a
            // lane-key spelling as a plain symbol — the dsref node is the
            // only route (see the :dsref branch of zi-e-evaluate).
            if crate::hygiene::is_defsite_spelling(&name) {
                return Err(crate::hygiene::defsite_capture_conflict(&name));
            }
            let root = engine.env();
            // ADR-098 决定 3: inside a module body the engine-root walk
            // is closed — the requiring scope's private bindings are not
            // a tier the module may see.
            let in_module = env.in_module_scope();
            if let Some(value) = env.get_fn_checked(name)? {
                return Ok(value);
            }
            // ADR-087 prelude 定制: the root walk re-enters the prelude
            // tier behind the module env that owns the mask.
            if !in_module {
                if let Some(value) =
                    root.get_fn_checked_gated(name, env.prelude_hides_from(name))?
                {
                    return Ok(value);
                }
            }
            if let Some(value) =
                crate::special::module_forms::resolve_qualified_fn_in(engine, &env, name)
            {
                return Ok(value);
            }
            if env.get_checked(name)?.is_some()
                || (!in_module
                    && root
                        .get_checked_gated(name, env.prelude_hides_from(name))?
                        .is_some())
            {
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
            env.begin_definition(name.to_string(), span(&args[3], engine)?)?;
            Ok(Value::Nil)
        }
        "set" | "update" => {
            arity(args, 4)?;
            let name = string(&args[2])?;
            // ADR-087 定义处卫生: a lane key is never a bindable or
            // assignable name — the meta write seam matches the VM's
            // SetGlobal guard.
            if crate::hygiene::is_defsite_spelling(&name) {
                return Err(crate::hygiene::defsite_capture_conflict(&name));
            }
            if op == "set" || !env.set_global(name, args[3].clone()) {
                env.set(name.into(), args[3].clone());
            }
            Ok(args[3].clone())
        }
        // ADR-044: install a function-slot binding (self-hosted defun).
        "set-fn" => {
            arity(args, 4)?;
            let name = string(&args[2])?;
            // ADR-087 定义处卫生: a lane key is never a bindable name —
            // the meta function-slot install matches the VM's DefineFn
            // guard.
            if crate::hygiene::is_defsite_spelling(&name) {
                return Err(crate::hygiene::defsite_capture_conflict(&name));
            }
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
                Value::Symbol(name) => *name,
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
                Value::Condition(condition) => Ok(Value::Symbol((condition.name.clone()).into())),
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
                Value::Symbol(name) => *name,
                other => return Err(EvalError::type_error("symbol", other.value_type())),
            };
            let restart_args = vector_value(&args[2])?.clone();
            Err(EvalError::restart_requested(name, restart_args)
                .with_opt_span(span(&args[3], engine)?))
        }
        "callable" => {
            arity(args, 2)?;
            let name = match &args[1] {
                Value::Symbol(name) => *name,
                other => return Err(EvalError::type_error("symbol", other.value_type())),
            };
            let captured = name;
            Ok(Value::NativeFunction(Arc::new(NativeFn::new(
                format!("restart:{captured}"),
                move |call_args, _| {
                    Err(EvalError::restart_requested(
                        captured,
                        call_args.iter().cloned().collect(),
                    ))
                },
            ))))
        }
        // ADR-087 决定 2: the meta face's class-catch plumbing. The three
        // ops read the RETAINED error handle (the envelope keeps it until
        // the meta evaluator re-raises) and route through the ONE shared
        // projection (zos_forms.rs catch_class_condition) — the same
        // judgment as the VM table dispatch and the AST face.
        "catch-select" => {
            arity(args, 2)?;
            // Validation only: the resolved selector must be a class
            // object under the kernel Error root — the typed rejection
            // BEFORE the protected body.
            if crate::zos::class::class_object_ref(&args[1])
                .is_none_or(|class| !crate::zos::class::is_error_class(&class))
            {
                Err(crate::special::zos_forms::catch_class_selector_error(
                    &args[1],
                ))
            } else {
                Ok(Value::Boolean(true))
            }
        }
        "catch-match" => {
            arity(args, 3)?;
            let handle = integer(&args[1])?;
            // ADR-087 决定 2: the projection is lazy and memoized per
            // error handle — every class clause of one episode matches
            // against (and the matched clause binds) the SAME projected
            // instance, computed exactly once, like the VM's per-episode
            // cache and the AST face's per-try memo. Returns the matched
            // instance (truthy) or nil, so the meta dispatch binds the
            // object the match tested without a second projection.
            if !state.catch_conditions.borrow().contains_key(&handle) {
                let error = state
                    .errors
                    .borrow()
                    .get(handle)
                    .and_then(Option::as_ref)
                    .ok_or_else(|| EvalError::invalid_form("invalid interpreter error handle"))?
                    .clone();
                let projected =
                    crate::special::zos_forms::catch_class_condition(&error, engine.env());
                state
                    .catch_conditions
                    .borrow_mut()
                    .insert(handle, projected);
            }
            let projected = state
                .catch_conditions
                .borrow()
                .get(&handle)
                .cloned()
                .unwrap_or(None);
            Ok(projected
                .and_then(|instance| {
                    crate::zos::class::effect_instance_class(&instance).and_then(|instance_class| {
                        crate::zos::class::class_object_ref(&args[2]).and_then(|selector_class| {
                            crate::zos::class::is_subclass_of(&instance_class, &selector_class)
                                .then_some(instance)
                        })
                    })
                })
                .unwrap_or(Value::Nil))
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
                ("name", Value::String((mac.name.clone()).into())),
                (
                    "params",
                    Value::Vector(Arc::new(
                        mac.params
                            .iter()
                            .cloned()
                            .map(|s| Value::String(s.into()))
                            .collect(),
                    )),
                ),
                (
                    "rest",
                    mac.rest_param
                        .clone()
                        .map_or(Value::Nil, |s| Value::String(s.into())),
                ),
                ("env", state.retain_env(&mac.env)),
                ("body", Value::Vector(Arc::new(body))),
                ("compiled-callable", callable),
            ]));
        }
    }
    // ADR-087 S6b: the compiled map/reduce/mapcar closures carry no name
    // metadata, so without this capture the meta face would dispatch their
    // callbacks through a nested host machine and drop the machine's
    // :handlers/:restarts frames mid-transfer. The registration-time
    // identities re-arm the in-machine zi-e-hof route: the three closures
    // present as intrinsics, exactly like the deleted Rust natives did.
    if let Value::Function(function) = value {
        if function.compiled.is_some() {
            if let Some(name) = state.hof_ids.get(&function.cell_id()) {
                return Ok(map([
                    ("kind", keyword("native")),
                    ("name", Value::String(((*name).to_string()).into())),
                    ("callable", value.clone()),
                    ("intrinsic", Value::Boolean(true)),
                ]));
            }
            return Ok(Value::Nil);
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
    let callable = Value::Function(Gc::new(Function {
        params: params.clone(),
        rest_param: rest.clone(),
        body: body.clone(),
        env: env.clone(),
        compiled: None,
        doc: Default::default(),
    }));
    Ok(map([
        ("kind", keyword(kind)),
        ("name", Value::String(name.into())),
        (
            "params",
            Value::Vector(Arc::new(
                params
                    .iter()
                    .cloned()
                    .map(|s| Value::String(s.into()))
                    .collect(),
            )),
        ),
        (
            "rest",
            rest.clone().map_or(Value::Nil, |s| Value::String(s.into())),
        ),
        ("body", Value::Vector(Arc::new(vector![syntax.to_value()]))),
        ("env", state.retain_env(env)),
        ("callable", callable),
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
        "integer-text" => text.parse::<i64>().map_or(Value::Nil, |value| {
            Value::String((value.to_string()).into())
        }),
        "float-text" => match text.parse::<f64>() {
            Ok(value) if value.is_finite() => {
                Value::String(crate::value::format_finite_float(value).into())
            }
            Ok(_) => Value::Keyword("overflow".into()),
            Err(_) => Value::Nil,
        },
        "unescape-string" => match crate::reader::reader::unescape_string_literal(text) {
            Ok(s) => Value::String(s.into()),
            Err(ReaderError::MalformedString(msg)) => Value::Vector(Arc::new(im::vector![
                Value::Keyword("err".into()),
                Value::String(msg.into()),
            ])),
            Err(other) => Value::Vector(Arc::new(im::vector![
                Value::Keyword("err".into()),
                Value::String(other.to_string().into()),
            ])),
        },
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
            Some(text) => Value::String((text).into()),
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
                    Ok(v) => Value::String((v.to_string()).into()),
                    Err(_) => num_bigint::BigInt::parse_bytes(digits.as_bytes(), radix)
                        .map_or(Value::Nil, |b| Value::String((b.to_string()).into())),
                }
            }
            crate::reader::IntegerLiteral::Malformed => Value::Keyword("malformed".into()),
            crate::reader::IntegerLiteral::NotInteger => Value::Nil,
        },
        "string-debug" => Value::String(crate::value::format_escaped_string(text).into()),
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
                    .map(|s| Value::String(s.into()))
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
        // R-MOD-13 / ADR-087 D4.3: one require spec `[path :as alias
        // :refer [names]]` installs through the SAME declarative parser
        // and transactional install the AST and VM faces run — the meta
        // face keeps no second resolution path.
        "require" => {
            arity(args, 3)?;
            let spec = crate::module::parse_require_spec(&crate::macros::value_to_sexp(&args[2])?)?;
            let mut scope = env
                .module_scope()
                .map(|scope| (*scope).clone())
                .unwrap_or_default();
            crate::special::module_forms::install_require_spec(&spec, &mut scope, &env, engine)?;
            env.set_module_scope(scope);
            Ok(Value::Nil)
        }
        // R-MOD-13 v1 / ADR-098 决定 1-3: the meta face's module header —
        // the SAME `open_module` the AST and VM faces run, so the module
        // env hangs under the prelude tier (never the submitting scope),
        // the header's requires/shadow/prelude/reexports install before
        // the body, and the export surface rides back for the register.
        // The caller's env handle is part of the mechanism shape and is
        // deliberately unused: a module never inherits it.
        "install-scope" => {
            arity(args, 4)?;
            let name = module_name(string(&args[2])?)?;
            let clauses = vector_value(&args[3])?;
            let mut datums = Vec::with_capacity(clauses.len());
            for value in clauses.iter() {
                datums.push(crate::macros::value_to_sexp(value)?);
            }
            let header = crate::module::parse_header_clauses(&datums)?;
            let (module_env, exports) =
                crate::special::module_forms::open_module(engine, &name, &header)?;
            Ok(Value::Vector(Arc::new(vector![
                state.retain_env(&module_env),
                Value::Vector(Arc::new(
                    exports
                        .into_iter()
                        .map(|s| Value::String(s.into()))
                        .collect()
                )),
            ])))
        }
        _ => Err(EvalError::invalid_form(
            "unknown interpreter module operation",
        )),
    }
}

fn module_name(name: &str) -> Result<Vec<String>, EvalError> {
    // R-MOD-13 v1 统一: the meta face's module header path normalizes
    // names through the SAME resolution as module_forms and the VM —
    // `crate::module::module_path_segments`, one segment family for
    // legacy dotted spellings and v1 `/`-paths (`m/t` and `m.t` map to
    // the same segments). No extra rejection on this face: whatever the
    // VM/AST declarative and legacy paths accept, the meta path accepts
    // with the same segmentation, and only the empty segmentation is a
    // typed refusal here.
    let parts = crate::module::module_path_segments(name);
    if parts.is_empty() {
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
            // Arity 6 is the plain definition; arity 7 carries the
            // `(:metaclass MC)` option as the metaclass NAME (nil =
            // the standard metaclass), resolved to the class object
            // where the class identity lives (ADR-089).
            if args.len() < 6 || args.len() > 8 {
                return Err(EvalError::wrong_arg_count_range(6, 8, args.len()));
            }
            let metaclass = if args.len() >= 7 {
                match &args[6] {
                    Value::Nil => None,
                    other => Some(crate::zos::class::resolve_metaclass(&env, string(other)?)?),
                }
            } else {
                None
            };
            let sealed = if args.len() == 8 {
                match &args[7] {
                    Value::Boolean(b) => *b,
                    other => {
                        return Err(EvalError::type_error("boolean", format!("{other}")));
                    }
                }
            } else {
                false
            };
            let name = string(&args[2])?.to_string();
            let parent_names = strings(&args[3])?;
            let parents = crate::zos::class::resolve_super_names(&env, parent_names.iter());
            let slots = interpreter_slots(&args[4], &env, engine)?;
            let doc = crate::reader::doc::attached(engine, span(&args[5], engine)?);
            // The class identity, the revision chain and the transaction
            // live in the ZOS layer (ADR-068) — the meta face shares them
            // with the AST and instruction faces.
            let class = crate::zos::class::define_class(
                &env, &name, parents, slots, doc, metaclass, sealed, engine,
            )?;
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
            let class = crate::zos::class::update_class(
                &env, &name, parents, slots, migrations, None, None, engine,
            )?;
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
                    Value::String(name) => Specializer::Exact((name.clone()).to_string()),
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
            fn call_path_loader(
                &self,
                query: &crate::context::PathRequireQuery,
            ) -> Option<Result<Module, EvalError>> {
                self.underlying.call_path_loader(query)
            }
            fn call_foreign_loader(
                &self,
                query: &crate::context::ForeignRequireQuery,
            ) -> Option<Result<Module, EvalError>> {
                self.underlying.call_foreign_loader(query)
            }
            fn is_module_file(&self) -> bool {
                self.underlying.is_module_file()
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
            fn begin_module_definition(&self, name: &[String]) -> Result<(), EvalError> {
                self.underlying.begin_module_definition(name)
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
    fn root_io_handler(&self) -> Option<Value> {
        self.underlying.root_io_handler()
    }

    fn assemble_root_io_handler(&self, op: &Value) -> Result<Option<Value>, EvalError> {
        self.underlying.assemble_root_io_handler(op)
    }

    fn ensure_host_stream_class(&self) -> Result<Option<Value>, EvalError> {
        self.underlying.ensure_host_stream_class()
    }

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
    fn root_io_handler(&self) -> Option<Value> {
        self.underlying.root_io_handler()
    }

    fn assemble_root_io_handler(&self, op: &Value) -> Result<Option<Value>, EvalError> {
        self.underlying.assemble_root_io_handler(op)
    }

    fn ensure_host_stream_class(&self) -> Result<Option<Value>, EvalError> {
        self.underlying.ensure_host_stream_class()
    }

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
            let mut call_data = vector![Value::Symbol((mac.name.clone()).into())];
            call_data.extend(args.iter().cloned());
            let call_node = self.state.implementation_call(
                "zi-expand-data",
                vec![
                    Value::from_spine(Arc::new(call_data)),
                    Value::String((mac.name.clone()).into()),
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
            // The private implementation route converts in Rust and
            // keeps the token: the expansion's `Sexp::DsRef` lanes must
            // survive as `Value::DsRef` (the public `syntax->data`
            // degrades them to refused marker spellings, which would
            // break the meta face's defsite resolution).
            let expanded_node = SyntaxNode::from_value(&expanded)
                .ok_or_else(|| EvalError::invalid_form("malformed macro expansion node"))?;
            Ok(Value::from(expanded_node.to_sexp()?))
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
        EvalError::ResumeWithRequest { span: context, .. } => context,
        EvalError::NotAFunction { span, .. }
        | EvalError::WrongArgCount { span, .. }
        | EvalError::WrongArgCountMin { span, .. }
        | EvalError::MissingRequiredArg { span, .. }
        | EvalError::WrongArgCountRange { span, .. }
        | EvalError::IndexOutOfBounds { span, .. }
        | EvalError::TypeError { span, .. }
        | EvalError::TypeCheck { span, .. }
        | EvalError::DivisionByZero { span }
        | EvalError::RecurNotTail { span }
        | EvalError::RecurWithoutLoop { span }
        | EvalError::Cancelled { span, .. }
        | EvalError::FiberCancelled { span, .. }
        | EvalError::CleanupSuspensionRefused { span, .. }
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
        | EvalError::Cffi { span, .. }
        | EvalError::ReleasedResourceReentered { span, .. }
        | EvalError::EffectCannotResume { span }
        | EvalError::InvalidExtentOptionCombination { span, .. } => span,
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
    Value::Map(Arc::new(
        entries
            .into_iter()
            .map(|(name, value)| (keyword(name), value))
            .collect(),
    ))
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
        // ADR-093 L1: the declared slot type. A leaf arrives as its name
        // (symbol or string); a combinator form arrives as the raw syntax
        // node (the `:initform` precedent). Either way it resolves ONCE,
        // at this definition site.
        let (type_name, type_spec) = match fields.get(&keyword("type")) {
            Some(map @ Value::Map(_)) => {
                let node = SyntaxNode::from_value(map).ok_or_else(|| {
                    EvalError::invalid_form("malformed interpreter slot type form")
                })?;
                validate_node(&node, engine)?;
                let form = Value::from(node.to_sexp()?);
                (
                    Some(crate::builtins::types::render_descriptor(&form)),
                    Some(crate::zos::slot_type::resolve(&form, env, engine)?),
                )
            }
            Some(Value::Symbol(name)) => {
                let name = name.trim_start_matches(':').to_string();
                (
                    Some(name.clone()),
                    Some(crate::zos::slot_type::resolve(
                        &Value::Symbol((name).into()),
                        env,
                        engine,
                    )?),
                )
            }
            Some(value) => match optional_string(value)? {
                Some(name) => (
                    Some(name.clone()),
                    Some(crate::zos::slot_type::resolve(
                        &Value::Symbol((name).into()),
                        env,
                        engine,
                    )?),
                ),
                None => (None, None),
            },
            None => (None, None),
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
            // ADR-089: `:arg nil` bars the constructor argument; an
            // inherited alias must not slip past that ban.
            arg_banned: matches!(
                fields.get(&keyword("arg-banned")),
                Some(Value::Boolean(true))
            ),
            // ADR-011 D4: an explicit `:arg` spec is the slot's whole
            // constructor surface — parent aliases are not merged in.
            arg_given: matches!(
                fields.get(&keyword("arg-given")),
                Some(Value::Boolean(true))
            ),
            reader: match fields.get(&keyword("reader")) {
                Some(value) => optional_string(value)?,
                None => None,
            },
            writer: match fields.get(&keyword("writer")) {
                Some(value) => optional_string(value)?,
                None => None,
            },
            scope: match fields.get(&keyword("scope")) {
                Some(value) if optional_string(value)?.as_deref() == Some("class") => {
                    crate::zos::object::SlotScope::Class
                }
                _ => crate::zos::object::SlotScope::Instance,
            },
            required: matches!(fields.get(&keyword("required")), Some(Value::Boolean(true))),
            readonly: matches!(fields.get(&keyword("readonly")), Some(Value::Boolean(true))),
            type_name,
            type_spec,
            type_env: if fields.contains_key(&keyword("type")) {
                Some(env.clone())
            } else {
                None
            },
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

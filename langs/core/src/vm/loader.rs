//! Source loading entry points (ADR-021): the compiled default path.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use im::vector;

use crate::context::{EvalContext, EvalRuntime};
use crate::error::EvalError;
use crate::sexp::Sexp;
use crate::value::{NativeFn, NativeMetadata, Value};

// ─── compiler/* mechanism metadata (L7) ─────────────────────────────────
// 自举编译器（compiler.zio）依赖的宿主钩子。内部面 API：句柄与协议形状
// 由编译器前端约定，用户代码一般不应直接调用。

const fn cmeta(params: &'static [&'static str], doc: &'static str) -> NativeMetadata {
    NativeMetadata {
        params,
        rest: None,
        doc,
        category: "internal",
    }
}

const COMPILER_NAME_META: NativeMetadata = cmeta(
    &["node"],
    "compiler/name (node) — 取语法节点的符号/关键字文本；其他值返回其 repr。编译器展开用。",
);
const COMPILER_POSITION_META: NativeMetadata = cmeta(
    &["node"],
    "compiler/position (node) — 取语法节点跨度 [line col]，无跨度返回 Nil。",
);
const COMPILER_FORM_META: NativeMetadata = cmeta(
    &["node"],
    "compiler/form (node) — 语法节点 → 纯数据（list/vector/map）；非节点原样返回。",
);
const COMPILER_DATUM_META: NativeMetadata = cmeta(
    &["value"],
    "compiler/datum (value) — 递归剥离语法节点元数据为纯 datum（list/vector/map 深处理）。",
);
const COMPILER_ORDER_KEYS_META: NativeMetadata = cmeta(
    &["m"],
    "compiler/order-keys (m) — map 键按规范化稳定序排序返回向量（含类型标签）；编译期代码生成的确定性依赖它。",
);
const COMPILER_FLOAT_BITS_META: NativeMetadata = cmeta(
    &["number"],
    "compiler/float-bits (number) — 返回 IEEE-754 位型（整数先转 f64）。跨端浮点一致性用。",
);
const COMPILER_FAIL_META: NativeMetadata = cmeta(
    &["name", "position", "kind", "message"],
    "compiler/fail (name position kind message) — 抛编译期错误：kind ∈ recur-not-tail/recur-without-loop/invalid-form；position [line col] 回查源码 span。",
);
const COMPILER_INSTALL_RULES_META: NativeMetadata = cmeta(
    &["name", "body"],
    "compiler/install-rules (name body) — 把 body 安装为符号 name 的宏规则进根 env（自举编译器安装钩子）。",
);
const COMPILER_INSTALL_MACRO_META: NativeMetadata = cmeta(
    &["name", "artifact"],
    "compiler/install-macro (name artifact) — 安装编译好的宏模块 artifact 为宏函数；缺源码时补编译来源。",
);
const COMPILER_ATTACHED_DOC_META: NativeMetadata = cmeta(
    &["node", "module?"],
    "compiler/attached-doc (node module?) — 按 ADR-080 注释归附合同读取语法节点附带的文档载荷（{:text :format} 或 nil）。",
);

use super::*;
use crate::gc::Gc;

// ─── Bootstrap entry points ─────────────────────────────────────────────

/// Native host hooks the Zio compiler expects. Every name here is referenced
/// from `langs/core/assets/compiler/compiler.zio`. Names are kept under the `compiler/`
/// namespace to match the source.
pub fn register(ctx: &EvalContext) {
    // Mechanism natives live in the shared base env (WP-02): the compiled
    // frontend resolves them through its lexical chain
    // (compiler_env → base), so a user definition of the same name in the
    // root env cannot shadow them. The install hooks still capture the
    // root `env` — that is where user macros and rules must land so the
    // frontend's macro expansion (`interpreter/env :lookup 0`) sees them.
    // The context itself is not cloneable (the RefCells inside it would
    // alias), so only the `Gc<Env>` handles are captured, letting the
    // NativeFn closures outlive the `register` frame as `static`.
    let _env = ctx.env.clone();
    let base = crate::bootstrap::base_env(ctx);
    let register_into: &Gc<crate::env::Env> = &base;
    register_into.set_fn(
        "compiler/name".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("compiler/name", move |args, _| {
                Ok(Value::String(compiler_name(args)?))
            })
            .with_metadata(&COMPILER_NAME_META),
        )),
    );
    register_into.set_fn(
        "compiler/position".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("compiler/position", move |args, _| compiler_position(args))
                .with_metadata(&COMPILER_POSITION_META),
        )),
    );
    register_into.set_fn(
        "compiler/form".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("compiler/form", |args, _| {
                compiler_form(compiler_argument(&args)?)
            })
            .with_metadata(&COMPILER_FORM_META),
        )),
    );
    register_into.set_fn(
        "compiler/datum".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("compiler/datum", |args, _| {
                compiler_datum(compiler_argument(&args)?)
            })
            .with_metadata(&COMPILER_DATUM_META),
        )),
    );
    register_into.set_fn(
        "compiler/order-keys".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("compiler/order-keys", move |args, _| {
                compiler_order_keys(args)
            })
            .with_metadata(&COMPILER_ORDER_KEYS_META),
        )),
    );
    register_into.set_fn(
        "compiler/float-bits".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("compiler/float-bits", move |args, _| {
                Ok(Value::Integer(compiler_float_bits(args)?))
            })
            .with_metadata(&COMPILER_FLOAT_BITS_META),
        )),
    );
    register_into.set_fn(
        "compiler/fail".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("compiler/fail", move |args, engine| {
                Err(compiler_fail(args, engine)?)
            })
            .with_metadata(&COMPILER_FAIL_META),
        )),
    );
    // The install hooks resolve the target env from the calling engine at
    // call time (`engine.env()`): capturing the root env here would make
    // an opaque native closure an outside root for the context's whole
    // environment graph, and the collector could never see it die
    // (WP-05, ADR-031). Both hooks run with the installing engine, whose
    // root env is exactly the env the capture used to name.
    register_into.set_fn(
        "compiler/install-rules".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("compiler/install-rules", |args, engine| {
                install_rules(args, engine.env().clone())?;
                Ok(Value::Nil)
            })
            .with_metadata(&COMPILER_INSTALL_RULES_META),
        )),
    );
    register_into.set_fn(
        "compiler/install-macro".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("compiler/install-macro", |args, engine| {
                install_macro(args, engine.env().clone(), engine)?;
                Ok(Value::Nil)
            })
            .with_metadata(&COMPILER_INSTALL_MACRO_META),
        )),
    );
    register_into.set_fn(
        "compiler/attached-doc".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("compiler/attached-doc", |args, engine| {
                compiler_attached_doc(args, engine)
            })
            .with_metadata(&COMPILER_ATTACHED_DOC_META),
        )),
    );
}

/// Install the interpreted frontend bundle into `ctx`: every part is
/// parsed and run through the standard Rust loader exactly once per
/// registration, so `zi-read`, `zi-expand`, `zi-apply` and `zio--compile`
/// exist as ordinary globals. Each part's registration is recorded as a
/// trusted implementation source — exact ids, never filename guesses —
/// so diagnostics re-frontend span errors to the target form.
pub fn bootstrap_compiler(ctx: &EvalContext) -> Result<(), EvalError> {
    let mut names = Vec::new();
    for (name, part) in COMPILER_PARTS {
        let id = ctx
            .source_map()
            .register(name.to_string(), part.to_string());
        record_bundle_source(ctx.source_map(), id);
        let forms = crate::reader::reader::read_program_with_source(part, id)
            .map_err(|error| error.into_eval(name))?;
        for form in forms {
            if let Sexp::List(items, _) = &form {
                if let (Some(Sexp::Symbol(head, _)), Some(Sexp::Symbol(name, _))) =
                    (items.get(0), items.get(1))
                    && matches!(head.as_str(), "def" | "defn" | "defun" | "defmacro")
                {
                    names.push(name.clone());
                }
            }
            crate::eval::eval_in_env(&form, ctx, &ctx.compiler_env)?;
        }
    }
    *ctx.installed_bundle_names.borrow_mut() = names;
    Ok(())
}

fn call_frontend(function: Value, args: Vec<Value>, ctx: &EvalContext) -> Result<Value, EvalError> {
    let _handles = crate::interpreter::HandleScope::enter();
    call_value(function, args, ctx)
}

/// Run `source` against `ctx` through the compiled path (ADR-021: the
/// VM is the sole semantic authority for scripts, the REPL and
/// `require`; the AST evaluator remains only as the stage-0 mechanism
/// that installs the compiler itself).
///
/// Each top-level form is compiled and executed in order — the REPL
/// discipline. Compiling per form (not per file) keeps load-time
/// semantics: a `(load ...)` or in-file `defmacro` is *installed* by
/// the time the next form is compiled, exactly as sequential AST
/// evaluation behaved. Whole-file compilation stays available through
/// `compile_source` for AOT artifacts, where the file must satisfy the
/// usual compile-file rule that macros exist before use.
///
/// Top-level defs land in the ambient environment, so separately run
/// units share state the same way sequential AST evaluation did — see
/// `vm_loader_contract.rs`.
pub fn run_source(ctx: &EvalContext, name: &str, source: &str) -> Result<Value, EvalError> {
    let source_id = ctx
        .source_map()
        .register(name.to_string(), source.to_string());
    // The frontend lives in the private compiler env (WP-02): user
    // definitions in the root env cannot reach it.
    // B5 (ADR-044): bundle functions live in the function slot — head
    // order (fns first, value fallback for the pre-flip layout).
    let zi_read = ctx
        .compiler_env
        .get_fn("zi-read")
        .or_else(|| ctx.compiler_env.get("zi-read"))
        .ok_or_else(|| {
            EvalError::custom("zi-read is not bound; bootstrap_compiler was not called")
        })?;
    let _source_guard = CompilationSourceGuard::enter(ctx, source_id);
    let forms = call_frontend(
        zi_read,
        vec![
            Value::String(source.into()),
            Value::Integer(source_id.0 as i64),
        ],
        ctx,
    )?;
    let Value::Vector(forms) = forms else {
        return Err(EvalError::custom(
            "zi-read did not return a vector of forms",
        ));
    };
    if forms.is_empty() {
        return Ok(Value::Nil);
    }
    run_forms(ctx, name, source, &forms, 0, None)
}

/// Stamp a bare engine pause (WP-06 slice 3, ADR-032) with the program
/// bookmark: which source it belongs to and which form the run continues
/// from once the captured form's rest completes.
fn stamp_pause(
    state: &mut crate::vm::engine::PausedRunState,
    name: &str,
    source: &str,
    next_form: usize,
) -> EvalError {
    state.source_name = name.to_string();
    state.source_text = source.to_string();
    state.next_form = next_form;
    EvalError::Paused {
        state: Box::new(state.clone()),
        span: crate::error::SpanContext::DUMMY,
    }
}

/// The per-form execution loop shared by `run_source` and `resume_source`.
/// `start_form` is where the remaining-forms iteration begins; `resume`
/// carries the captured rest of an interrupted form, executed first. The
/// execution gate opens only around `execute_module`, so a pause requested
/// during compilation defers to the next execution checkpoint instead of
/// freezing the compiler mid-expansion (ADR-032).
fn run_forms(
    ctx: &EvalContext,
    name: &str,
    source: &str,
    forms: &im::Vector<Value>,
    start_form: usize,
    resume: Option<crate::vm::engine::Continuation>,
) -> Result<Value, EvalError> {
    let zio_compile = ctx
        .compiler_env
        .get_fn("zio--compile")
        .or_else(|| ctx.compiler_env.get("zio--compile"))
        .ok_or_else(|| {
            EvalError::custom("zio--compile is not bound; bootstrap_compiler was not called")
        })?;
    let pause_request = ctx.observation().pause_request();
    let mut last = Value::Nil;
    if let Some(continuation) = resume {
        last = match crate::vm::engine::run_loop_resumed(ctx, &continuation) {
            Ok(value) => value,
            Err(EvalError::Paused { state, .. }) => {
                let mut state = *state;
                let next = state.next_form;
                return Err(stamp_pause(&mut state, name, source, next));
            }
            Err(e) => return Err(e),
        };
    }
    for (index, form) in forms.iter().enumerate().skip(start_form) {
        // Every form compiles under the same unit name: the source's own
        // name. Provenance registration and error attribution then name
        // the file the programmer wrote, not an internal split.
        //
        // The depth ceiling is suspended for the compile call itself: the
        // frontend is trusted machinery whose own recursion must not eat
        // the host's budget for *user* nesting (the AST era armed budgets
        // only after bootstrap, for the same reason). Fuel stays armed —
        // it bounds user macro bodies expanding here, and is the hook the
        // complete compile-budget contract will tighten.
        let user_depth = ctx.observation().depth_ceiling();
        ctx.observation().set_depth_ceiling(0);
        if let Some(request) = &pause_request {
            request.exec_gate.store(false, Ordering::Relaxed);
        }
        let compiled = call_frontend(
            zio_compile.clone(),
            vec![
                Value::String(name.into()),
                Value::Vector(Arc::new(vector![form.clone()])),
            ],
            ctx,
        )
        .map_err(|error| refront_expansion_span(error, form, ctx));
        if let Some(request) = &pause_request {
            request.exec_gate.store(true, Ordering::Relaxed);
        }
        ctx.observation().set_depth_ceiling(user_depth);
        let compiled = compiled?;
        // Carry the full source text as provenance: span decoding and
        // error attribution need the whole file, not just this form.
        let Value::Map(mut module) = compiled else {
            return Err(EvalError::custom("compiler returned a non-module value"));
        };
        module.insert(
            Value::Keyword("source".into()),
            Value::String(source.into()),
        );
        last = match execute_module(ctx, &Value::Map(module)) {
            Ok(value) => value,
            Err(EvalError::Paused { state, .. }) => {
                let mut state = *state;
                let next = index + 1;
                return Err(stamp_pause(&mut state, name, source, next));
            }
            Err(e) => return Err(e),
        };
    }
    Ok(last)
}

/// 0.3 L5 (audit D.1): a compile-phase error whose span points OUTSIDE the
/// source being compiled is macro-expansion machinery — the frontend's own
/// frames (defect1a: a macro arity error raised inside the bundle's apply),
/// or a macro body defined in another module (a stdlib `case` clause error
/// landing on core.zio's line). The user is looking at THIS file: rebind
/// the span to the target form, the same re-frontend rule the interpreter
/// envelope applies for implementation sources — extended here to the
/// compiled frontend's compile boundary. Spans already inside the
/// compilation keep their precise position, and a form without a span
/// keeps the original (nothing better is available).
fn refront_expansion_span(error: EvalError, form: &Value, ctx: &EvalContext) -> EvalError {
    let Some(span) = error.span_context().span else {
        return error;
    };
    let Some(current) = super::types::active_compilation_source_id(ctx.source_map()) else {
        return error;
    };
    if span.source_id == current {
        return error;
    }
    let form_span = crate::syntax::SyntaxNode::from_value(form).and_then(|node| node.span);
    error.with_opt_span(form_span)
}

/// Resume a paused run (WP-06 slice 3, ADR-032): finish the captured
/// form's rest, then continue the source's remaining forms under the
/// usual per-form loading semantics. Same context, same thread, same
/// budgets — the caller (the session) enforces the state machine.
pub fn resume_source(
    ctx: &EvalContext,
    paused: crate::vm::engine::PausedRunState,
) -> Result<Value, EvalError> {
    let crate::vm::engine::PausedRunState {
        continuation,
        source_name,
        source_text,
        next_form,
    } = paused;
    let zi_read = ctx
        .compiler_env
        .get_fn("zi-read")
        .or_else(|| ctx.compiler_env.get("zi-read"))
        .ok_or_else(|| {
            EvalError::custom("zi-read is not bound; bootstrap_compiler was not called")
        })?;
    // Register the source text again: register always mints a fresh id,
    // so the remaining forms' spans attribute to a live entry rather than
    // guessing the paused run's id. The captured continuation keeps its
    // own (still-registered) id for its frames.
    let source_id = ctx
        .source_map()
        .register(source_name.clone(), source_text.clone());
    let _source_guard = CompilationSourceGuard::enter(ctx, source_id);
    let forms = call_frontend(
        zi_read,
        vec![
            Value::String(source_text.clone().into()),
            Value::Integer(source_id.0 as i64),
        ],
        ctx,
    )?;
    let Value::Vector(forms) = forms else {
        return Err(EvalError::custom(
            "zi-read did not return a vector of forms",
        ));
    };
    run_forms(
        ctx,
        &source_name,
        &source_text,
        &forms,
        next_form,
        Some(continuation),
    )
}

/// Compile `source` to a module artifact by calling the installed
/// frontend. The text is registered in the context's SourceMap and read
/// by the global `zi-read` — interpreted at stage 0, compiled after
/// `install_compiled_compiler` — and the resulting syntax nodes go to
/// `zio--compile` untouched. No Rust parser ever sees the target text.
pub fn compile_source(ctx: &EvalContext, name: &str, source: &str) -> Result<Value, EvalError> {
    let source_id = ctx
        .source_map()
        .register(name.to_string(), source.to_string());
    let zi_read = ctx
        .compiler_env
        .get_fn("zi-read")
        .or_else(|| ctx.compiler_env.get("zi-read"))
        .ok_or_else(|| {
            EvalError::custom("zi-read is not bound; bootstrap_compiler was not called")
        })?;
    let _source_guard = CompilationSourceGuard::enter(ctx, source_id);
    let forms = call_frontend(
        zi_read,
        vec![
            Value::String(source.into()),
            Value::Integer(source_id.0 as i64),
        ],
        ctx,
    )?;
    if !matches!(&forms, Value::Vector(_)) {
        return Err(EvalError::custom(
            "zi-read did not return a vector of forms",
        ));
    }
    let zio_compile = ctx
        .compiler_env
        .get_fn("zio--compile")
        .or_else(|| ctx.compiler_env.get("zio--compile"))
        .ok_or_else(|| {
            EvalError::custom("zio--compile is not bound; bootstrap_compiler was not called")
        })?;
    let compiled = call_frontend(zio_compile, vec![Value::String(name.into()), forms], ctx)?;
    let Value::Map(mut module) = compiled else {
        return Err(EvalError::custom("compiler returned a non-module value"));
    };
    module.insert(
        Value::Keyword("source".into()),
        Value::String(source.into()),
    );
    Ok(Value::Map(module))
}

/// Run an installed compiled module — the unit the compiler emits.
pub fn execute_module(ctx: &EvalContext, module: &Value) -> Result<Value, EvalError> {
    let artifact = value_to_artifact(module)?;
    run_artifact(ctx, &artifact)
}

/// Serialize a module value to its canonical JSON wire form.
/// Map-key kinds are preserved: keyword keys round-trip as keywords, not as
/// strings.
pub fn serialize_module(module: &Value) -> Result<String, EvalError> {
    let artifact = value_to_artifact(module)?;
    let wire = artifact.to_wire()?;
    serde_json::to_string(&wire).map_err(|e| EvalError::custom(format!("serialize: {e}")))
}

/// ADR-080 `--strip-doc`: remove the documentation text from a wire
/// artifact.
///
/// The documentation *slots* stay (as empty strings), so a restored
/// definition reports `:missing` (the doc was removed on purpose) and
/// never `:unknown` (there was never a doc). The symbol identity and
/// the signature are untouched.
pub fn strip_wire_docs(text: &str) -> Result<String, EvalError> {
    let mut wire: serde_json::Value =
        serde_json::from_str(text).map_err(|error| EvalError::custom(format!("wire: {error}")))?;
    if let Some(functions) = wire
        .get_mut("functions")
        .and_then(|value| value.as_array_mut())
    {
        for function in functions.iter_mut() {
            if let Some(record) = function.as_object_mut()
                && record.contains_key("doc")
            {
                record.insert("doc".into(), serde_json::Value::String(String::new()));
            }
        }
    }
    if let Some(docs) = wire.get_mut("docs").and_then(|value| value.as_array_mut()) {
        for doc in docs.iter_mut() {
            if let Some(record) = doc.as_object_mut()
                && record.contains_key("text")
            {
                record.insert("text".into(), serde_json::Value::String(String::new()));
            }
        }
    }
    serde_json::to_string(&wire).map_err(|error| EvalError::custom(format!("wire: {error}")))
}

/// ADR-080: serialize a module to wire JSON with `--strip-doc` applied.
pub fn serialize_module_with_strip_doc(module: &Value) -> Result<String, EvalError> {
    let wire = serialize_module(module)?;
    strip_wire_docs(&wire)
}

/// Reconstruct a module value from a wire JSON string. Performs bounded
/// validation: constant kind whitelist, max constant count, max code length,
/// max function count, max instruction arity. Anything malformed fails closed.
pub fn deserialize_module(text: &str) -> Result<Value, EvalError> {
    let wire: WireModule =
        serde_json::from_str(text).map_err(|e| EvalError::custom(format!("deserialize: {e}")))?;
    let artifact = ModuleArtifact::from_wire(&wire)?;
    Ok(artifact_to_value(&artifact))
}

/// Three-stage self-build of the frontend bundle. Stage 1 is the
/// interpreted frontend (stage 0) compiling the bundle; stage 2 is stage
/// 1's compiled frontend recompiling the same bundle in a fresh context;
/// stage 3 is stage 2's frontend doing the same again. Every transition
/// starts from a fresh language context, so no interpreted helper or
/// module cache from an earlier stage can survive into the next compile.
///
/// `normalized` holds each stage's canonical wire JSON; `equal` is direct
/// byte equality of all three. The `modules` vec holds the module value
/// from each stage.
pub struct SelfBuild {
    pub modules: Vec<Value>,
    pub normalized: Vec<String>,
    pub equal: bool,
}

/// A fresh context for the next self-build stage: empty module roots and
/// the caller's I/O authority. The bundle is pure source — it needs no
/// module access — so nothing ambient is invented or inherited.
pub(crate) fn self_build_context(ctx: &EvalContext) -> Result<EvalContext, EvalError> {
    crate::bootstrap::language_context_with_io(
        crate::bootstrap::ModuleRoots::empty(),
        Arc::clone(&ctx.io),
    )
}

pub fn self_build(ctx: &EvalContext) -> Result<SelfBuild, EvalError> {
    let source = compiler_source();
    // Stage 0: ensure the interpreted frontend is installed (language
    // contexts already bootstrap it; other callers get it here).
    if ctx.compiler_env.get_fn("zio--compile").is_none()
        && ctx.compiler_env.get("zio--compile").is_none()
    {
        bootstrap_compiler(ctx)?;
    }
    // Stage 1: the interpreted frontend compiles the bundle.
    let stage1 = compile_source(ctx, "compiler.zio", source)?;
    // Stage 2: fresh context, stage 1's compiled frontend installed.
    let stage2_ctx = self_build_context(ctx)?;
    install_compiled_compiler(&stage2_ctx, &stage1)?;
    let stage2 = compile_source(&stage2_ctx, "compiler.zio", source)?;
    // Stage 3: fresh context, stage 2's compiled frontend installed.
    let stage3_ctx = self_build_context(ctx)?;
    install_compiled_compiler(&stage3_ctx, &stage2)?;
    let stage3 = compile_source(&stage3_ctx, "compiler.zio", source)?;

    let norm = |m: &Value| -> Result<String, EvalError> {
        let art = value_to_artifact(m)?;
        let wire = art.to_wire();
        serde_json::to_string(&wire?).map_err(|e| EvalError::custom(format!("normalize: {e}")))
    };
    let n1 = norm(&stage1)?;
    let n2 = norm(&stage2)?;
    let n3 = norm(&stage3)?;
    let equal = n1 == n2 && n2 == n3;
    Ok(SelfBuild {
        modules: vec![stage1, stage2, stage3],
        normalized: vec![n1, n2, n3],
        equal,
    })
}

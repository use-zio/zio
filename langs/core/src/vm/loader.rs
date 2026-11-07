//! Source loading entry points (ADR-021): the compiled default path.

use std::sync::Arc;

use im::vector;

use crate::context::{EvalContext, EvalRuntime};
use crate::error::EvalError;
use crate::sexp::Sexp;
use crate::value::{NativeFn, Value};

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
    register_into.set(
        "compiler/name".into(),
        Value::NativeFunction(NativeFn::new("compiler/name", move |args, _| {
            Ok(Value::String(compiler_name(args)?))
        })),
    );
    register_into.set(
        "compiler/position".into(),
        Value::NativeFunction(NativeFn::new("compiler/position", move |args, _| {
            compiler_position(args)
        })),
    );
    register_into.set(
        "compiler/form".into(),
        Value::NativeFunction(NativeFn::new("compiler/form", |args, _| {
            compiler_form(compiler_argument(&args)?)
        })),
    );
    register_into.set(
        "compiler/datum".into(),
        Value::NativeFunction(NativeFn::new("compiler/datum", |args, _| {
            compiler_datum(compiler_argument(&args)?)
        })),
    );
    register_into.set(
        "compiler/order-keys".into(),
        Value::NativeFunction(NativeFn::new("compiler/order-keys", move |args, _| {
            compiler_order_keys(args)
        })),
    );
    register_into.set(
        "compiler/float-bits".into(),
        Value::NativeFunction(NativeFn::new("compiler/float-bits", move |args, _| {
            Ok(Value::Integer(compiler_float_bits(args)?))
        })),
    );
    register_into.set(
        "compiler/fail".into(),
        Value::NativeFunction(NativeFn::new("compiler/fail", move |args, engine| {
            Err(compiler_fail(args, engine)?)
        })),
    );
    // The install hooks resolve the target env from the calling engine at
    // call time (`engine.env()`): capturing the root env here would make
    // an opaque native closure an outside root for the context's whole
    // environment graph, and the collector could never see it die
    // (WP-05, ADR-031). Both hooks run with the installing engine, whose
    // root env is exactly the env the capture used to name.
    register_into.set(
        "compiler/install-rules".into(),
        Value::NativeFunction(NativeFn::new("compiler/install-rules", |args, engine| {
            install_rules(args, engine.env().clone())?;
            Ok(Value::Nil)
        })),
    );
    register_into.set(
        "compiler/install-macro".into(),
        Value::NativeFunction(NativeFn::new(
            "compiler/install-macro",
            |args, engine| {
                install_macro(args, engine.env().clone(), engine)?;
                Ok(Value::Nil)
            },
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
                    && matches!(
                        head.as_str(),
                        "def" | "defn" | "defmacro" | "defmacro-rules"
                    )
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
    let zi_read = ctx.compiler_env.get("zi-read").ok_or_else(|| {
        EvalError::custom("zi-read is not bound; bootstrap_compiler was not called")
    })?;
    let _source_guard = CompilationSourceGuard::enter(ctx, source_id);
    let forms = call_value(
        zi_read,
        vector![
            Value::String(source.into()),
            Value::Integer(source_id.0 as i64)
        ],
        ctx,
    )?;
    let Value::Vector(forms) = forms else {
        return Err(EvalError::custom("zi-read did not return a vector of forms"));
    };
    if forms.is_empty() {
        return Ok(Value::Nil);
    }
    let zio_compile = ctx.compiler_env.get("zio--compile").ok_or_else(|| {
        EvalError::custom("zio--compile is not bound; bootstrap_compiler was not called")
    })?;
    let mut last = Value::Nil;
    for form in forms.iter() {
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
        let compiled = call_value(
            zio_compile.clone(),
            vector![
                Value::String(name.into()),
                Value::Vector(vector![form.clone()])
            ],
            ctx,
        );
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
        last = execute_module(ctx, &Value::Map(module))?;
    }
    Ok(last)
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
    let zi_read = ctx.compiler_env.get("zi-read").ok_or_else(|| {
        EvalError::custom("zi-read is not bound; bootstrap_compiler was not called")
    })?;
    let _source_guard = CompilationSourceGuard::enter(ctx, source_id);
    let forms = call_value(
        zi_read,
        vector![
            Value::String(source.into()),
            Value::Integer(source_id.0 as i64)
        ],
        ctx,
    )?;
    if !matches!(&forms, Value::Vector(_)) {
        return Err(EvalError::custom(
            "zi-read did not return a vector of forms",
        ));
    }
    let zio_compile = ctx.compiler_env.get("zio--compile").ok_or_else(|| {
        EvalError::custom("zio--compile is not bound; bootstrap_compiler was not called")
    })?;
    let compiled = call_value(zio_compile, vector![Value::String(name.into()), forms], ctx)?;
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
    if ctx.compiler_env.get("zio--compile").is_none() {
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


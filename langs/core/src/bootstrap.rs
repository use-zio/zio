//! The one assembly path shared by the language CLI, the compiler front
//! end (T01), and every embedding that runs Zio code.
//!
//! Everything here is fail-closed: the standard library either loads
//! completely or the bootstrap fails, module resolution is limited to
//! explicitly granted roots, and a nested `require` shares the caller's
//! SourceMap and IoHost so a module body never quietly gets its own
//! filesystem or its own source registry.

use std::path::PathBuf;
use std::sync::Arc;

use unicode_normalization::UnicodeNormalization;

use crate::builtins;
use crate::context::{EvalContext, EvalRuntime, ModuleLoader, ModuleRegistry};
use crate::env::Env;
use crate::error::EvalError;
use crate::gc::Gc;
use crate::io::IoHost;
use crate::module::Module;
use crate::sexp::Sexp;
use crate::span::SourceMap;
use crate::value::Value;

/// Directories a runtime may load modules from. Nothing outside these
/// roots is reachable, and the ambient CWD / `ZIO_PATH` are never
/// consulted — a generated profile must not inherit whatever the process
/// happens to be sitting in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModuleRoots {
    roots: Vec<PathBuf>,
}

impl ModuleRoots {
    /// Grant explicit roots. Each must be an existing directory: a typo in
    /// a root is a configuration error, not a silently empty search path.
    pub fn new(roots: Vec<PathBuf>) -> Result<Self, EvalError> {
        Self::new_with_io(roots, &crate::io::StdIoHost)
    }

    pub fn new_with_io(roots: Vec<PathBuf>, io: &dyn IoHost) -> Result<Self, EvalError> {
        let mut canonical = Vec::new();
        for root in roots {
            let path = root.to_string_lossy();
            if !io.is_directory(&path)? {
                return Err(EvalError::custom(format!(
                    "module root is not a directory: {}",
                    root.display()
                )));
            }
            canonical.push(PathBuf::from(io.canonicalize_path(&path)?));
        }
        Ok(ModuleRoots { roots: canonical })
    }

    /// No roots at all: only inline `(module ...)` forms work.
    pub fn empty() -> Self {
        ModuleRoots { roots: Vec::new() }
    }

    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    /// Resolve `a.b.c` to a `.zio` file inside a granted root.
    ///
    /// A candidate outside the root is refused, including when a symlink
    /// points out: the path is canonicalized before the prefix check.
    pub fn resolve(&self, module_path: &str) -> Result<PathBuf, EvalError> {
        self.resolve_with_io(module_path, &crate::io::StdIoHost)
    }

    pub fn resolve_with_io(
        &self,
        module_path: &str,
        io: &dyn IoHost,
    ) -> Result<PathBuf, EvalError> {
        let parts: Vec<_> = module_path.split('.').collect();
        if parts
            .iter()
            .any(|p| p.is_empty() || p.contains('/') || p.contains('\\') || p.contains(':'))
        {
            return Err(EvalError::custom(format!(
                "invalid module name: {module_path}"
            )));
        }
        // 模块名与资源路径走同一规范（ADR-046 路径规范）：NFC、大小写
        // 敏感、`/` 分隔。一个读起来有两种拼法的模块名不是名字。
        if module_path.chars().nfc().ne(module_path.chars()) {
            return Err(EvalError::custom(format!(
                "module name {module_path:?} is not NFC-normalized"
            )));
        }
        let rel: PathBuf = parts.iter().collect();
        for root in &self.roots {
            let candidate = root.join(&rel).with_extension("zio");
            if !io.file_exists(&candidate.to_string_lossy())? {
                continue;
            }
            let real_root = PathBuf::from(io.canonicalize_path(&root.to_string_lossy())?);
            let real_file = PathBuf::from(io.canonicalize_path(&candidate.to_string_lossy())?);
            if !real_file.starts_with(&real_root) {
                return Err(EvalError::custom(format!(
                    "module {module_path} resolves outside the granted roots"
                )));
            }
            if real_file.extension().and_then(|e| e.to_str()) != Some("zio") {
                return Err(EvalError::custom(format!(
                    "module {module_path} does not name a .zio file"
                )));
            }
            return Ok(real_file);
        }
        Err(EvalError::custom(format!(
            "module not found: {module_path} (searched the granted roots only)"
        )))
    }
}

/// The shared assembly inputs a `require` loader needs: which roots it
/// may read, the SourceMap every source registers into, and the IoHost
/// all file access goes through. A nested module inherits all three.
#[derive(Clone)]
pub struct LoadProfile {
    roots: ModuleRoots,
    source_map: Arc<SourceMap>,
    io: Arc<dyn IoHost>,
    modules: std::rc::Rc<std::cell::RefCell<crate::module::ModuleTable>>,
    evaluator: SourceEvaluator,
    meta_scope: std::rc::Rc<std::cell::Cell<usize>>,
    /// The installing context's private compiler env (WP-02). Every
    /// module load builds a child context; without this handle the child
    /// would assemble its own empty compiler env and fail to find the
    /// frontend, and a per-load frontend would break module semantics.
    compiler_env: Option<Gc<Env>>,
}

pub type SourceEvaluator = fn(&EvalContext, &str, &str) -> Result<Value, EvalError>;

impl LoadProfile {
    pub fn new(roots: ModuleRoots, source_map: Arc<SourceMap>, io: Arc<dyn IoHost>) -> Self {
        LoadProfile {
            roots,
            source_map,
            io,
            modules: std::rc::Rc::new(std::cell::RefCell::new(crate::module::ModuleTable::new())),
            evaluator: crate::bytecode::run_source,
            meta_scope: std::rc::Rc::new(std::cell::Cell::new(0)),
            compiler_env: None,
        }
    }

    /// Share the installing context's compiler env with every module
    /// load this profile performs.
    pub fn with_compiler_env(mut self, compiler_env: Gc<Env>) -> Self {
        self.compiler_env = Some(compiler_env);
        self
    }

    pub fn source_map(&self) -> &Arc<SourceMap> {
        &self.source_map
    }

    pub fn with_evaluator(mut self, evaluator: SourceEvaluator) -> Self {
        self.evaluator = evaluator;
        self
    }

    pub fn with_modules(
        mut self,
        modules: std::rc::Rc<std::cell::RefCell<crate::module::ModuleTable>>,
    ) -> Self {
        self.modules = modules;
        self
    }

    /// Build the `require` loader for this profile.
    pub fn loader(&self) -> Box<ModuleLoader> {
        let profile = self.clone();
        Box::new(
            move |mod_name: &[String], _source: &str, parent_env: &Gc<Env>| {
                let name_str = mod_name.join(".");
                if let Some(module) = profile.modules.borrow().find(mod_name).cloned() {
                    return Ok(module);
                }
                let path = profile
                    .roots
                    .resolve_with_io(&name_str, profile.io.as_ref())?;
                profile.modules.borrow_mut().begin_loading(&path)?;
                let result = (|| {
                    let source = profile.io.read_file(&path.to_string_lossy())?;
                    let module_env = Gc::new(Env::new(Some(parent_env.clone())));
                    let ctx = EvalContext::with_shared_modules_and_compiler(
                        module_env.clone(),
                        profile.loader(),
                        Arc::clone(&profile.io),
                        Arc::clone(&profile.source_map),
                        profile.modules.clone(),
                        profile.compiler_env.clone(),
                    );
                    *ctx.source_dir.borrow_mut() = path.parent().map(|dir| dir.to_path_buf());
                    ctx.push_module_exports();
                    let evaluation = if profile.meta_scope.get() != 0 {
                        crate::interpreter::register_with_scope(&ctx, profile.meta_scope.clone());
                        crate::interpreter::eval_source(&ctx, &path.to_string_lossy(), &source)
                    } else {
                        (profile.evaluator)(&ctx, &path.to_string_lossy(), &source)
                    };
                    let exports = ctx.take_module_exports();
                    evaluation?;
                    // FIX-MOD-1: the file may have defined itself through the
                    // wrapped `(module :name :export [...] …)` form. That path
                    // already registered the real module into the shared table
                    // during evaluation (own child env owning the exported
                    // bindings + merged export surface). Reuse it instead of
                    // replacing it with the synthetic module below, whose
                    // surface only knows top-level `(export …)` calls and
                    // whose env is the file env — neither matches the wrapped
                    // form's owned bindings. (Stray loader-frame exports from
                    // outside the wrapper are dropped: they would fail
                    // `validate_exports` here anyway, since the file env does
                    // not own the module's bindings.)
                    if let Some(module) = profile.modules.borrow().find(mod_name).cloned() {
                        return Ok(module);
                    }
                    let module = Module {
                        name: mod_name.to_vec(),
                        env: module_env,
                        exports,
                        source: ctx.source_map.get_latest_id(&path.to_string_lossy()),
                        doc: std::cell::RefCell::new(None),
                    };
                    module.validate_exports()?;
                    Ok(module)
                })();
                profile.modules.borrow_mut().end_loading(&path);
                if let Ok(module) = &result {
                    profile.modules.borrow_mut().register(module.clone());
                }
                result
            },
        )
    }
}

/// The shared base environment: natives, syntax helpers and stdlib —
/// everything both user code and the compiler resolve mechanism names
/// through. It sits below the user root (`ctx.env`) and the compiler
/// env (`ctx.compiler_env`), so user definitions can never shadow what
/// the compiler needs (WP-02).
pub fn base_env(ctx: &EvalContext) -> Gc<Env> {
    ctx.env.parent().unwrap_or_else(|| ctx.env.clone())
}

/// Load the embedded core standard library into `ctx`.
///
/// Errors are returned, never downgraded to warnings: a half-loaded
/// stdlib makes every later symbol resolution a guess.
pub fn bootstrap(ctx: &EvalContext) -> Result<(), EvalError> {
    let base = base_env(ctx);
    bootstrap_source_in_kind(ctx, "core.zio", crate::stdlib_source(), &base, true)?;
    crate::syntax::register(&base);
    crate::bytecode::register(ctx);
    crate::bytecode::bootstrap_compiler(ctx)?;
    crate::interpreter::register(ctx);
    Ok(())
}

/// Parse and evaluate every top-level form of `source` into `env`,
/// registering it under `name` in the context's SourceMap. The
/// env-targeted form of [`bootstrap_source`] — the stdlib installs into
/// the base env, not the user root.
pub fn bootstrap_source_in(
    ctx: &EvalContext,
    name: &str,
    source: &str,
    env: &Gc<Env>,
) -> Result<(), EvalError> {
    bootstrap_source_in_kind(ctx, name, source, env, false)
}

/// [`bootstrap_source_in`] with a stdlib marker: `stdlib = true` flags the
/// registered source so error spans raised inside it re-attribute to the
/// caller's frame instead of the stdlib body (FIX-LIB-2). Only the
/// bootstrap's own `core.zio` passes `true`.
fn bootstrap_source_in_kind(
    ctx: &EvalContext,
    name: &str,
    source: &str,
    env: &Gc<Env>,
    stdlib: bool,
) -> Result<(), EvalError> {
    let forms = parse_source_kind(ctx, name, source, stdlib)?;
    for sexp in forms {
        crate::eval::eval_in_env(&sexp, ctx, env)?;
    }
    Ok(())
}

/// [`bootstrap_source_in`] targeting the context's base env — the form
/// embedders that assemble their own context use for the stdlib.
pub fn bootstrap_source(ctx: &EvalContext, name: &str, source: &str) -> Result<(), EvalError> {
    bootstrap_source_in(ctx, name, source, &base_env(ctx))
}

/// A language context: builtins, a granted-roots `require` loader sharing
/// this context's SourceMap and IoHost, and the core stdlib.
pub fn language_context(roots: ModuleRoots) -> Result<EvalContext, EvalError> {
    language_context_with_io(roots, Arc::new(crate::io::StdIoHost))
}

/// Same as [`language_context`] but with a caller-supplied IoHost, so a
/// sandboxed host keeps its own I/O while sharing the assembly.
pub fn language_context_with_io(
    roots: ModuleRoots,
    io: Arc<dyn IoHost>,
) -> Result<EvalContext, EvalError> {
    // Natives live in the shared base; the user root (`ctx.env`) is a
    // child of it, and the compiler env (built by `EvalContext`) is a
    // sibling — user definitions in the root never shadow what the
    // compiler resolves (WP-02).
    let base = Gc::new(Env::new(None));
    builtins::setup_env(&base);
    let env = Gc::new(Env::new(Some(base)));
    let ctx = EvalContext::with_io(env, Arc::clone(&io));
    let profile = LoadProfile::new(roots, Arc::clone(ctx.source_map()), io)
        .with_modules(ctx.modules.clone())
        .with_evaluator(crate::bytecode::run_source)
        .with_compiler_env(ctx.compiler_env.clone());
    *ctx.loader.borrow_mut() = Some(profile.loader());
    bootstrap(&ctx)?;
    crate::interpreter::register_with_scope(&ctx, profile.meta_scope.clone());
    Ok(ctx)
}

/// Evaluate every top-level form of `source` in `ctx`, returning the last
/// value. The single entry point for "run this Zio text".
pub fn eval_source(ctx: &EvalContext, name: &str, source: &str) -> Result<Value, EvalError> {
    let forms = parse_source(ctx, name, source)?;
    let mut last = Value::Nil;
    for sexp in forms {
        last = crate::eval::eval_in_context(&sexp, ctx)?;
    }
    Ok(last)
}

/// Parse `source` into forms without evaluating, registering the source.
/// This is the compiler front end's reader boundary (T01).
pub fn parse_source(ctx: &EvalContext, name: &str, source: &str) -> Result<Vec<Sexp>, EvalError> {
    parse_source_kind(ctx, name, source, false)
}

/// [`parse_source`] with a stdlib marker (FIX-LIB-2): the stdlib's own
/// source is flagged so span decoration can skip it and re-attribute
/// errors to the caller's frame.
fn parse_source_kind(
    ctx: &EvalContext,
    name: &str,
    source: &str,
    stdlib: bool,
) -> Result<Vec<Sexp>, EvalError> {
    let source_id = if stdlib {
        ctx.source_map()
            .register_stdlib(name.to_string(), source.to_string())
    } else {
        ctx.source_map()
            .register(name.to_string(), source.to_string())
    };
    crate::reader::reader::read_program_with_source(source, source_id)
        .map_err(|e| e.into_eval(name))
}

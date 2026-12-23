//! The one assembly path shared by the language CLI, the compiler front
//! end (T01), and every embedding that runs Zio code.
//!
//! Everything here is fail-closed: the standard library either loads
//! completely or the bootstrap fails, module resolution is limited to
//! explicitly granted roots, and a nested `require` shares the caller's
//! SourceMap and IoHost so a module body never quietly gets its own
//! filesystem or its own source registry.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use unicode_normalization::UnicodeNormalization;

use crate::builtins;
use crate::context::{EvalContext, EvalRuntime, ModuleLoader, ModuleRegistry, PathModuleLoader};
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
        match self.probe_with_io(module_path, io)? {
            Some(file) => Ok(file),
            None => Err(EvalError::custom(format!(
                "module not found: {module_path} (searched the granted roots only)"
            ))),
        }
    }

    /// Resolution-only probe (ADR-091 §3.1 fallback gate): `Ok(Some(file))`
    /// names the file the loader would read; `Ok(None)` is ONLY the
    /// canonical not-found — the name addresses no `.zio` file under any
    /// granted root. Every other refusal (invalid name, non-NFC spelling,
    /// outside the roots, IO failure) is `Err`. The probe never reads,
    /// evaluates or registers anything, so a caller can gate a fallback on
    /// it without folding real failures into not-found.
    pub fn probe_with_io(
        &self,
        module_path: &str,
        io: &dyn IoHost,
    ) -> Result<Option<PathBuf>, EvalError> {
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
        let pkg_src_rel: Option<PathBuf> = if parts.len() >= 2 {
            let mut p = PathBuf::from(parts[0]);
            p.push("src");
            for seg in &parts[1..] {
                p.push(seg);
            }
            Some(p)
        } else {
            None
        };
        for root in &self.roots {
            let direct = root.join(&rel).with_extension("zio");
            let candidate = if io.file_exists(&direct.to_string_lossy())? {
                direct
            } else if let Some(ref src_rel) = pkg_src_rel {
                let pkg_candidate = root.join(src_rel).with_extension("zio");
                if io.file_exists(&pkg_candidate.to_string_lossy())? {
                    pkg_candidate
                } else {
                    continue;
                }
            } else {
                continue;
            };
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
            return Ok(Some(real_file));
        }
        Ok(None)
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
    run_observation: Option<std::rc::Rc<crate::observer::Observation>>,
    // Module source authority is independent of the program's file grants.
    module_io: Arc<dyn IoHost>,
    modules: std::rc::Rc<std::cell::RefCell<crate::module::ModuleTable>>,
    meta_scope: std::rc::Rc<std::cell::Cell<usize>>,
    /// The installing context's private compiler env (WP-02). Every
    /// module load builds a child context; without this handle the child
    /// would assemble its own empty compiler env and fail to find the
    /// frontend, and a per-load frontend would break module semantics.
    compiler_env: Option<Gc<Env>>,
    /// ADR-087 D4/D5: the package resolution graph, when the host
    /// assembled one. Present arms the package-aware require loader;
    /// absent keeps the legacy name-based resolution.
    packages: Option<std::rc::Rc<crate::module::PackageGraph>>,
    /// ADR-087 D4.3/D6: the HOST's foreign-module loader slot, shared
    /// with every module load this profile performs. The host arms it
    /// explicitly (`--grant js`, a Python grant); a module load that
    /// does not see the same handle would refuse a header's foreign
    /// require the host itself is entitled to resolve. The slot is
    /// shared, never copied: an unarmed run stays unarmed, so a foreign
    /// require without a grant still refuses by name.
    foreign_loader: crate::context::ForeignLoaderSlot,
    layer_registry: std::rc::Rc<std::cell::RefCell<crate::zos::layer::LayerRegistry>>,
}

impl LoadProfile {
    pub fn new(roots: ModuleRoots, source_map: Arc<SourceMap>, io: Arc<dyn IoHost>) -> Self {
        LoadProfile {
            roots,
            source_map,
            module_io: Arc::clone(&io),
            run_observation: None,
            io,
            modules: std::rc::Rc::new(std::cell::RefCell::new(crate::module::ModuleTable::new())),
            meta_scope: std::rc::Rc::new(std::cell::Cell::new(0)),
            compiler_env: None,
            packages: None,
            foreign_loader: std::rc::Rc::new(std::cell::RefCell::new(None)),
            layer_registry: std::rc::Rc::new(std::cell::RefCell::new(
                crate::zos::layer::LayerRegistry::new(),
            )),
        }
    }

    pub(crate) fn with_module_io(mut self, io: Arc<dyn IoHost>) -> Self {
        self.module_io = io;
        self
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

    pub fn with_modules(
        mut self,
        modules: std::rc::Rc<std::cell::RefCell<crate::module::ModuleTable>>,
    ) -> Self {
        self.modules = modules;
        self
    }

    /// Arm package-aware require resolution (ADR-087 D4/D5).
    pub fn with_package_graph(mut self, graph: std::rc::Rc<crate::module::PackageGraph>) -> Self {
        self.packages = Some(graph);
        self
    }

    pub fn package_graph(&self) -> Option<&std::rc::Rc<crate::module::PackageGraph>> {
        self.packages.as_ref()
    }

    /// Share the host's foreign-module loader slot with every module
    /// load this profile performs (ADR-087 D4.3/D6). The slot is
    /// shared, not copied: a loader the host arms later is visible to
    /// a module load's header require, and an unarmed slot stays
    /// unarmed.
    pub(crate) fn with_foreign_loader(mut self, loader: crate::context::ForeignLoaderSlot) -> Self {
        self.foreign_loader = loader;
        self
    }

    pub(crate) fn with_layer_registry(
        mut self,
        layer_registry: std::rc::Rc<std::cell::RefCell<crate::zos::layer::LayerRegistry>>,
    ) -> Self {
        self.layer_registry = layer_registry;
        self
    }

    /// The child context every load builds: shared modules table,
    /// compiler env, SourceMap and IoHost, plus the package-aware
    /// loader when this profile carries a package graph.
    fn load_context(&self, module_env: Gc<Env>, path: &Path) -> EvalContext {
        let mut ctx = EvalContext::with_shared_modules_and_compiler(
            module_env,
            self.loader(),
            Arc::clone(&self.io),
            Arc::clone(&self.source_map),
            self.modules.clone(),
            self.compiler_env.clone(),
        );
        if self.packages.is_some() {
            ctx.set_path_loader(self.path_loader());
        }
        // The module load inherits the host's foreign-module loader
        // slot: the host's grant is what makes a header's foreign
        // require resolvable, and the load must not lose it.
        ctx.foreign_loader = self.foreign_loader.clone();
        ctx.layer_registry = self.layer_registry.clone();
        if let Some(run) = &self.run_observation {
            ctx.observation = run.as_ref().clone();
        }
        *ctx.source_dir.borrow_mut() = path.parent().map(|dir| dir.to_path_buf());
        ctx.module_file.set(true);
        ctx
    }

    /// Load a module by segmented name through the granted roots —
    /// the name resolution path, shared by the name loader and the
    /// package loader's `Plain` fallback.
    fn load_by_name(&self, mod_name: &[String], parent_env: &Gc<Env>) -> Result<Module, EvalError> {
        let name_str = mod_name.join(".");
        if let Some(module) = self.modules.borrow().find(mod_name).cloned() {
            return Ok(module);
        }
        let path = self
            .roots
            .resolve_with_io(&name_str, self.module_io.as_ref())?;
        self.modules.borrow_mut().begin_loading(&path)?;
        let result = self.load_module_file(mod_name, &path, parent_env);
        self.modules.borrow_mut().end_loading(&path);
        // A subsequent self/ or relative import of this project file is the same load.
        if result.is_ok()
            && let Some(root) = self.packages.as_ref().and_then(|g| g.project_root.as_ref())
            && path
                == root
                    .join(mod_name.iter().collect::<PathBuf>())
                    .with_extension("zio")
        {
            self.modules.borrow_mut().register_identity(
                crate::module::ModuleIdentity {
                    package: root.to_string_lossy().into_owned(),
                    major: 0,
                    sha256: String::new(),
                    path: mod_name.join("/"),
                },
                mod_name,
            );
        }
        // The file's own header registered the module under this name
        // during the load; publishing it again here would re-enter the
        // same-name gate for no reason.
        result
    }

    /// Load one resolved module file under its identity (ADR-087
    /// D4/D5): the file is registered under the resolved display name
    /// (pack majors suffixed) and cached by the identity tuple, so two
    /// majors of one package load side by side and the same identity
    /// loads once.
    fn load_resolved(
        &self,
        resolved: &crate::module::ResolvedModule,
        parent_env: &Gc<Env>,
    ) -> Result<Module, EvalError> {
        let path = resolved.file.clone();
        let written = crate::module::module_path_segments(&resolved.identity.path);
        self.modules.borrow_mut().begin_loading(&path)?;
        let result = self
            .load_module_file(&written, &path, parent_env)
            .map(|mut module| {
                // Pack majors never share a table entry: the resolved
                // display name is the registered one.
                module.name = resolved.display.clone();
                module
            });
        self.modules.borrow_mut().end_loading(&path);
        if let Ok(module) = &result {
            let mut table = self.modules.borrow_mut();
            // The transient written-name entry the header registered is
            // NOT published: a plain require could otherwise resolve it
            // back to this major (or clobber the other major's entry).
            // Only the resolved display name and the identity tuple
            // survive the load.
            table.remove(&written);
            table.register_with_identity(module.clone(), Some(&resolved.identity));
            table.register_identity(resolved.identity.clone(), &module.name);
        }
        result
    }

    /// ADR-098: load one module file under the file contract.
    ///
    /// The file must start with the unique literal module header, the
    /// header must name the module it is loaded as (路径即路径), and the
    /// body must not declare modules or exports. All of it is checked
    /// BEFORE the body runs. A headerless file is a script — it is
    /// never an importable module, and `load` does not change that.
    fn load_module_file(
        &self,
        expected: &[String],
        path: &std::path::Path,
        parent_env: &Gc<Env>,
    ) -> Result<Module, EvalError> {
        let label = path.to_string_lossy().to_string();
        let source = self.module_io.read_file(&label)?;
        let forms = crate::reader::reader::read_program(&source)
            .map_err(|error| error.into_eval(&label))?;
        let unit = crate::module::scan_source_unit(&forms)?;
        let Some(declaration) = unit.module else {
            return Err(EvalError::custom(format!(
                "{label}: not an importable module — a module file starts with the unique literal module header (ADR-098)"
            )));
        };
        if declaration.segments != expected {
            return Err(EvalError::custom(format!(
                "{label}: module header declares {} but the file is loaded as {} (ADR-098 路径即路径)",
                declaration.path,
                expected.join("/")
            )));
        }
        // ADR-098 决定 3: the module sees the prelude, its explicit
        // requires and its own definitions — never the requiring
        // scope's private bindings.
        let module_env = Gc::new(Env::new(Some(Self::prelude_root(parent_env.clone()))));
        let ctx = self.load_context(module_env, path);
        let evaluation = if self.meta_scope.get() != 0 {
            crate::interpreter::eval_source(&ctx, &label, &source)
        } else {
            crate::bytecode::run_source(&ctx, &label, &source)
        };
        evaluation?;
        // The file's own header registers the module under its declared
        // name; under the file contract that record IS the module. The
        // record keeps the SourceId THIS load's context registered for
        // the file — the original text a frozen image keeps for doc
        // queries. Never a re-read, never a fresh registration.
        let source_id = ctx.source_map.get_latest_id(&label);
        let mut table = self.modules.borrow_mut();
        let module = table.find_mut(&declaration.segments).ok_or_else(|| {
            EvalError::custom(format!(
                "{label}: module {} did not register; its header must be the file's first form (ADR-098)",
                declaration.path
            ))
        })?;
        if module.source.is_none() {
            module.source = source_id;
        }
        Ok(module.clone())
    }

    /// The prelude tier a module env hangs under: the outermost env of
    /// the requiring chain (ADR-098 决定 3).
    fn prelude_root(mut env: Gc<Env>) -> Gc<Env> {
        while let Some(parent) = env.parent() {
            env = parent;
        }
        env
    }

    /// Build the package-aware `require` loader for this profile
    /// (ADR-087 D4/D5). It answers for every v1 spec path shape:
    /// package-relative, root-anchored and version-suffixed paths
    /// resolve through the package graph; a plain path that names no
    /// locked package falls back to the legacy granted-roots loader.
    pub fn path_loader(&self) -> Box<PathModuleLoader> {
        let profile = self.clone();
        Box::new(move |query: &crate::context::PathRequireQuery| {
            let Some(graph) = &profile.packages else {
                return Err(EvalError::custom(format!(
                    "no package graph assembled: require spec {} cannot be resolved",
                    query.path
                )));
            };
            match graph.resolve(
                &query.path,
                query.source_dir.as_deref(),
                query.file_backed,
                profile.module_io.as_ref(),
            )? {
                crate::module::Resolution::Plain(segments) => {
                    profile.load_by_name(&segments, &query.parent_env)
                }
                crate::module::Resolution::Graph(resolved) => {
                    // Cache first: the identity tuple is the module
                    // cache key (ADR-087 D5.3) — same content, same
                    // identity, one loaded module.
                    let cached = {
                        let table = profile.modules.borrow();
                        table
                            .identity_name(&resolved.identity)
                            .and_then(|name| table.find(name))
                            .cloned()
                    };
                    if let Some(module) = cached {
                        return Ok(module);
                    }
                    if profile.modules.borrow().is_defining(&resolved.display) {
                        return Err(EvalError::custom(format!(
                            "circular require: module {} is still being defined",
                            resolved.display.join(".")
                        )));
                    }
                    profile.load_resolved(&resolved, &query.parent_env)
                }
            }
        })
    }

    /// Build the `require` loader for this profile.
    pub fn loader(&self) -> Box<ModuleLoader> {
        let profile = self.clone();
        Box::new(
            move |mod_name: &[String], _source: &str, parent_env: &Gc<Env>| {
                profile.load_by_name(mod_name, parent_env)
            },
        )
    }

    /// The resolution-only probe the root-IO installer gates its
    /// documented not-found fallback on (ADR-091 §3.1): `Ok(false)` is
    /// ONLY `mod_name`'s canonical not-found under the granted roots
    /// (or its absence from the shared table). A module that resolves
    /// reports `Ok(true)` whether or not its body or its own
    /// dependencies load — those failures surface from the real load,
    /// never folded into the fallback.
    pub fn resolves(&self, mod_name: &[String]) -> Result<bool, EvalError> {
        if self.modules.borrow().find(mod_name).is_some() {
            return Ok(true);
        }
        Ok(self
            .roots
            .probe_with_io(&mod_name.join("."), self.module_io.as_ref())?
            .is_some())
    }

    /// Box the probe for the context slot the root-IO installer reads.
    pub fn root_resolver(&self) -> Box<crate::context::RootModuleResolver> {
        let profile = self.clone();
        Box::new(move |mod_name: &[String]| profile.resolves(mod_name))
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

/// ADR-087 D6: bind the `.` interop mechanism macro's literal spelling.
/// The stdlib defines the macro under `core--dot` — the bare dot cannot
/// name a `defmacro` (the same token is the dotted-pair marker) — so the
/// bootstrap binds the spelling the reader produces for a head-dot call
/// to a renamed copy: `macroexpand` and the observer report `.`, not the
/// internal name, and user code cannot accidentally rebind the internal
/// one and change `.`'s meaning.
pub fn bind_dot_mechanism_macro(env: &Gc<Env>) {
    let Some(Value::Macro(mac)) = env.get_fn("core--dot") else {
        return;
    };
    let mut aliased = (*mac).clone();
    aliased.name = ".".into();
    env.set_fn(".".into(), Value::Macro(Gc::new(aliased)));
}

/// Load the embedded core standard library into `ctx`.
///
/// Errors are returned, never downgraded to warnings: a half-loaded
/// stdlib makes every later symbol resolution a guess.
pub fn bootstrap(ctx: &EvalContext) -> Result<(), EvalError> {
    bootstrap_with_scope(ctx, std::rc::Rc::new(std::cell::Cell::new(0)))
}

/// [`bootstrap`] with an explicit interpreter loader scope: the standard
/// bootstrap steps, then the interpreter mechanism registration bound to
/// `scope`, then the prelude module record. The record derives its export
/// surface from the base env's owned bindings, so it assembles AFTER the
/// registration — the `interpreter/*` mechanism natives are part of the
/// published prelude face (they are not mechanism-spelled). The default
/// scope keeps the reference track private; `language_context_full`
/// passes the load profile's shared scope so a require inside a meta
/// evaluation loads at the meta level.
fn bootstrap_with_scope(
    ctx: &EvalContext,
    scope: std::rc::Rc<std::cell::Cell<usize>>,
) -> Result<(), EvalError> {
    let base = base_env(ctx);
    crate::zos::class::install_meta_protocol(&base);
    // ADR-088 §2: the kernel Effect/Condition/Error roots — after the
    // metaclass protocol (the roots' reflection resolves the canonical
    // StandardClass), before any source can define a class.
    crate::zos::class::install_effect_roots(&base);
    // The canonical compiled prelude replaces the interpreted stage-0
    // load: the wire artifact deserializes and binds without a compiler
    // run, so the public runtime prelude is bytecode from the first call
    // and no interpreted copy runs at startup (see `prelude_artifact`).
    crate::prelude_artifact::install(ctx)?;
    bind_dot_mechanism_macro(&base);
    crate::syntax::register(&base);
    crate::bytecode::register(ctx);
    // ADR-087 S6b: the compiled Zio map/reduce/mapcar replace the deleted
    // Rust natives BEFORE anything can resolve them — the wire artifact
    // deserializes and binds without a compiler run, so there is no
    // stage-0 self-dependence and no native callback boundary left on
    // the runtime path.
    crate::hof::install(ctx)?;
    crate::bytecode::bootstrap_compiler(ctx)?;
    crate::interpreter::register_with_scope(ctx, scope);
    register_prelude_module(ctx);
    Ok(())
}

/// ADR-087: the public prelude surface is addressable as the `zio/core`
/// module. The record reuses the ONE shared base env — the very bindings
/// the prelude tier resolves through — so an explicit require never
/// copies the prelude and the require route cannot drift from the
/// prelude tier. The export list is derived
/// (`ModuleScope::prelude_export_names`), never a second table of
/// installed primitives. Registered last so every bootstrap install
/// (stdlib, syntax, bytecode, HOF) is already on the surface.
fn register_prelude_module(ctx: &EvalContext) {
    let base = base_env(ctx);
    let module = crate::module::Module {
        name: vec!["zio".into(), "core".into()],
        exports: crate::module::ModuleScope::prelude_export_names(&base),
        env: base,
        source: None,
        doc: std::cell::RefCell::new(None),
    };
    if let Err(error) = module.validate_exports() {
        // A derived surface cannot miss its own bindings; a failure here
        // is a bootstrap assembly bug and must be loud, not a half-prelude.
        panic!("zio/core prelude surface failed to validate: {error}");
    }
    ctx.register_module(module);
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
    crate::eval::eval_source_unit(ctx, name, &forms, env)?;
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
    language_context_with_graph(roots, None)
}

/// Same as [`language_context`] but with a caller-supplied IoHost, so a
/// sandboxed host keeps its own I/O while sharing the assembly.
pub fn language_context_with_io(
    roots: ModuleRoots,
    io: Arc<dyn IoHost>,
) -> Result<EvalContext, EvalError> {
    language_context_full(roots, io, None, None)
}

/// [`language_context_with_io`] with a package resolution graph
/// (ADR-087 D4/D5): a launcher that owns both the IoHost composition
/// and the project graph assembles the context in one step — the
/// loader profile captures the SAME host the context exposes, so
/// module source reads and the run-time `ctx.io` face never diverge.
pub fn language_context_with_io_and_graph(
    roots: ModuleRoots,
    io: Arc<dyn IoHost>,
    graph: Option<std::rc::Rc<crate::module::PackageGraph>>,
) -> Result<EvalContext, EvalError> {
    language_context_full(roots, io, graph, None)
}

/// [`language_context`] with a package resolution graph (ADR-087
/// D4/D5): v1 require spec paths resolve package-relative, root
/// anchored and version-suffixed spellings through the graph, and
/// module identity keys the cache. `None` keeps the legacy name-based
/// resolution exactly.
pub fn language_context_with_graph(
    roots: ModuleRoots,
    graph: Option<std::rc::Rc<crate::module::PackageGraph>>,
) -> Result<EvalContext, EvalError> {
    language_context_full(roots, Arc::new(crate::io::StdIoHost), graph, None)
}

/// Assemble a bounded run. Only the loader can use `module_io`. Arm the
/// observation before assembly: clones share step and depth counters and
/// copy the original deadline. Bootstrap runs outside candidate fuel.
pub fn bounded_language_context(
    roots: ModuleRoots,
    io: Arc<dyn IoHost>,
    module_io: Arc<dyn IoHost>,
    run: &crate::observer::Observation,
) -> Result<EvalContext, EvalError> {
    language_context_full(roots, io, None, Some((module_io, run)))
}

fn language_context_full(
    roots: ModuleRoots,
    io: Arc<dyn IoHost>,
    graph: Option<std::rc::Rc<crate::module::PackageGraph>>,
    bounded: Option<(Arc<dyn IoHost>, &crate::observer::Observation)>,
) -> Result<EvalContext, EvalError> {
    // Natives live in the shared base; the user root (`ctx.env`) is a
    // child of it, and the compiler env (built by `EvalContext`) is a
    // sibling — user definitions in the root never shadow what the
    // compiler resolves (WP-02).
    let base = Gc::new(Env::new(None));
    builtins::setup_env(&base);
    let env = Gc::new(Env::new(Some(base)));
    let mut ctx = EvalContext::with_io(env, Arc::clone(&io));
    let mut profile = LoadProfile::new(roots, Arc::clone(ctx.source_map()), io)
        .with_modules(ctx.modules.clone())
        .with_compiler_env(ctx.compiler_env.clone())
        // The profile's module loads share the CONTEXT's foreign-loader
        // slot, so a loader the host arms after the context exists
        // (`--grant js`, a Python grant) is visible to a module load's
        // header require. An unarmed slot stays unarmed — the refusal
        // without a grant is unchanged.
        .with_foreign_loader(ctx.foreign_loader.clone())
        .with_layer_registry(ctx.layer_registry.clone());
    if let Some(graph) = graph {
        profile = profile.with_package_graph(graph);
    }
    if let Some((module_io, run)) = bounded {
        profile = profile.with_module_io(module_io);
        profile.run_observation = Some(std::rc::Rc::new(run.clone()));
    }
    *ctx.loader.borrow_mut() = Some(profile.loader());
    // The root-IO installer's fallback gate reads the SAME granted
    // roots the loader resolves through — one authority, one probe.
    *ctx.root_resolver.borrow_mut() = Some(profile.root_resolver());
    // The top-level script/REPL context answers v1 require spec paths
    // through the same package-aware loader module loads use (ADR-087
    // D4/D5): version-suffixed spellings, undeclared-pack refusals and
    // `self/…` anchoring are graph decisions, not name-loader guesses.
    // Without a graph nothing is installed and the legacy refusals hold.
    if profile.packages.is_some() {
        ctx.set_path_loader(profile.path_loader());
    }
    // One assembly, one scope: the profile's meta scope rides into the
    // bootstrap so the interpreter mechanisms, the private reference
    // track and the prelude module record install in the canonical
    // order. The PUBLIC reference aliases (`zio-meta-eval`,
    // `zio-meta-read`) are NOT part of the default assembly — they are
    // opt-in via `interpreter::register` for hosts and reference tests
    // that document the metacircular surface.
    bootstrap_with_scope(&ctx, profile.meta_scope.clone())?;
    if let Some(run) = profile.run_observation {
        ctx.observation = run.as_ref().clone();
    }
    Ok(ctx)
}

/// Evaluate every top-level form of `source` in `ctx` on the REFERENCE
/// AST evaluator (the stage-0 face), returning the last value. NOT the
/// production script/module entry: the VM is the sole semantic authority
/// for scripts, the REPL and `require` (ADR-021) — production hosts run
/// `crate::bytecode::run_source`. This face stays public for the
/// bootstrap itself and for reference tests that pin language behavior.
pub fn eval_source(ctx: &EvalContext, name: &str, source: &str) -> Result<Value, EvalError> {
    let forms = parse_source(ctx, name, source)?;
    crate::eval::eval_source_unit(ctx, name, &forms, ctx.env())
}

/// Parse `source` into forms without evaluating, registering the source.
/// The reader boundary of the REFERENCE AST face: `eval_source` (stage-0
/// bootstrap, reference tests) and the isolated candidate runner in
/// `zio-host` (which deliberately evaluates without the compiler bundle)
/// parse here. The production front end reads through the compiler
/// bundle (`zi-read`), not this face.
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

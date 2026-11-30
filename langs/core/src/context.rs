use std::path::Path;
use std::sync::Arc;

use im::Vector;

use crate::env::Env;
use crate::error::EvalError;
use crate::gc::Gc;
use crate::harness::{Capability, CapabilitySet};
use crate::module::{Module, ModuleTable};
use crate::sexp::Sexp;
use crate::special::TailResult;
use crate::value::{Function, Value};

/// One `(with-handlers)` clause: a condition name and its handler
/// function. Lives on the engine's dynamic handler chain, not in the
/// lexical env (condition contract §3).
#[derive(Debug, Clone)]
pub struct HandlerFrame {
    pub name: String,
    pub handler: Value,
}

/// One `(restart-case)` clause: restart name, argument contract, body,
/// and the lexical env in which the restart was established. Restart
/// invocation transfers control back to the binding restart-case, which
/// binds its params to the invoke args and evaluates the body (contract
/// §4).
#[derive(Debug, Clone)]
pub struct RestartFrame {
    pub name: String,
    pub params: Vector<String>,
    pub body: Vec<Sexp>,
    pub env: Gc<Env>,
}

/// Minimal evaluation capability — eval and environment access.
/// Embedding scenarios that don't need modules or ZOS only need this trait.
pub trait EvalRuntime {
    /// Evaluate an S-expression in a given environment, with tail-position tracking.
    fn eval_expr(&self, expr: &Sexp, env: &Gc<Env>, tail: bool) -> Result<TailResult, EvalError>;

    /// Get the current (root/top-level) environment for this execution context.
    fn env(&self) -> &Gc<Env>;

    /// The source map this context registers parsed sources into, so that
    /// spans from every loaded file resolve against one registry.
    fn source_map(&self) -> &Arc<crate::span::SourceMap>;

    /// The directory a `load`ed relative path resolves against.
    ///
    /// `None` means the host named none, and resolution falls back to
    /// the process working directory. An installed application sets
    /// this so a `(load "contracts.zio")` finds the sibling it shipped
    /// with, whichever directory the launcher was run from.
    fn source_dir(&self) -> Option<std::path::PathBuf> {
        None
    }

    /// Switch the directory nested `load` calls resolve against. The
    /// default is a no-op `Ok`: engines that keep no source directory
    /// keep the previous resolution behavior exactly (the CWD fallback),
    /// so external engines never regress. `EvalContext` replaces its
    /// RefCell field; wrapper engines (RootEngine/MetaEngine) delegate
    /// to their underlying engine. The caller reads `source_dir` first
    /// and restores it after evaluation, on success and on error alike.
    fn set_source_dir(&self, _dir: Option<std::path::PathBuf>) {}

    /// Get the host I/O implementation for this evaluation runtime (ADR-011).
    fn io(&self) -> &dyn crate::io::IoHost {
        &DEFAULT_STD_IO
    }

    /// This runtime's execution observation port, so a special form can
    /// report the branch it took without knowing what kind of runtime it
    /// is running in. Inert when no observer is attached.
    fn observation(&self) -> &crate::observer::Observation {
        crate::observer::inert()
    }

    /// The armed pause request, if the runtime supports host pauses
    /// (WP-06 slice 3, ADR-032). Default: none — the VM's capture
    /// checkpoint is one branch when unarmed. This is trait-level, not
    /// `observation()`, because the default observation port is the inert
    /// shared instance while budget-arming runtimes hold their own.
    fn pause_request(&self) -> Option<std::sync::Arc<crate::observer::PauseRequest>> {
        None
    }

    /// Charge `units` of execution against this runtime's ceiling.
    ///
    /// Every path that does work charges here: the tree-walking
    /// evaluator, macro expansion, a native callback re-entering the
    /// evaluator, and the compiled instruction loop. A ceiling that only
    /// one of those paths honours is not a ceiling — it is a number in
    /// a report. A runtime with no ceiling accepts the charge and
    /// returns `Ok`.
    fn spend(&self, units: u64) -> Result<(), EvalError> {
        let _ = units;
        Ok(())
    }
}

static DEFAULT_STD_IO: crate::io::StdIoHost = crate::io::StdIoHost;

/// Module registry — loading, caching, and dependency tracking for modules.
/// Independent from evaluation; embedders that don't load modules skip this.
pub trait ModuleRegistry {
    fn register_module(&self, m: Module);
    fn find_module(&self, name: &[String]) -> Option<Module>;
    fn is_module_loaded(&self, name: &[String]) -> bool;
    fn call_loader(
        &self,
        name: &[String],
        source: &str,
        parent_env: &Gc<Env>,
    ) -> Option<Result<Module, EvalError>>;
    fn begin_loading(&self, path: &Path) -> Result<(), EvalError>;
    fn end_loading(&self, path: &Path);

    /// Export accumulator for the module being defined (see the `export`
    /// form). Loaders and `module` push before evaluating a body and take
    /// the collected names afterwards.
    fn push_module_exports(&self);
    fn add_module_export(&self, name: String);
    fn take_module_exports(&self) -> Vec<String>;

    /// Mark a module body as mid-definition (ADR-024 细则循环政策):
    /// requires of a defining module — including self-reference — are
    /// typed errors. Engines without the tracking simply never report a
    /// defining module.
    fn begin_module_definition(&self, _name: &[String]) {}
    fn end_module_definition(&self, _name: &[String]) {}
    fn is_module_defining(&self, _name: &[String]) -> bool {
        false
    }

    /// First-class symbol packages (WP-07 slice 2, ADR-024 细则 2).
    /// Registering a same-name package replaces it; engines without
    /// package support find nothing.
    fn register_package(&self, _pkg: Gc<crate::zos::package::Package>) {}
    fn find_package(&self, _name: &str) -> Option<Gc<crate::zos::package::Package>> {
        None
    }

    /// The current-package dynamic context (WP-07 slice 3, ADR-024
    /// 细则 3): the default target of one-argument `intern`. Engines
    /// without package support have none.
    fn current_package(&self) -> Option<Gc<crate::zos::package::Package>> {
        None
    }
    fn set_current_package(&self, _pkg: Option<Gc<crate::zos::package::Package>>) {}
}

/// The evaluation engine — abstract interface for the recursive eval loop.
///
/// Combines `EvalRuntime` and `ModuleRegistry`. Special forms receive a
/// `&dyn EvalEngine`, which can be coerced to either sub-trait as needed.
///
/// ADR-005 split: embedders can implement `EvalRuntime` alone when modules
/// are not needed; CLI and ZOS scenarios implement all three traits.
pub trait EvalEngine: EvalRuntime + ModuleRegistry {
    /// Whether an armed pause request is due for capture right now
    /// (WP-06 slice 3, ADR-032) — the per-instruction poll half of the
    /// dispatch checkpoint, split out of the AR-09 fused `tick` by the
    /// P-4 block charging revision: the fuel charge moved to block
    /// granularity in the dispatch loop (charged through `spend` at
    /// every `FUEL_BLOCK`-th instruction), while the pause poll stays
    /// per-instruction so the freeze capture point is unchanged. At a
    /// block boundary the charge still strictly precedes the poll, so a
    /// refused charge still stops before any pause capture; between
    /// boundaries no charge is due and the poll alone is the checkpoint.
    /// The `bool` replaces the `Option<Arc>` handle: the dispatch loop
    /// only ever asked whether a capture is due, never kept the request.
    ///
    /// Default: exactly the poll sequence the fused tick ran, so engines
    /// that do not override observe the same readiness signal.
    fn pause_due(&self) -> bool {
        self.pause_request()
            .is_some_and(|request| request.capture_ready())
    }

    /// The private compiler environment (WP-02): where the self-hosted
    /// frontend bundle and its helpers resolve. Engines that never install
    /// the compiler return `None`, and callers fail closed on it.
    fn compiler_env(&self) -> Option<Gc<Env>> {
        None
    }

    /// Whether this function cell is one of the compiler bundle's protected
    /// entry functions installed in this engine's own compiler env. The
    /// authorization is derived on demand from the env — no registry may
    /// retain the functions beyond the engine's life (WP-05, ADR-031).
    fn is_compiler_bundle_function(&self, _function: &Gc<Function>) -> bool {
        false
    }

    /// Allow an execution surface to retain its semantics when a native
    /// higher-order function invokes a reader, evaluator, or loader callback.
    /// Ordinary engines leave the native implementation unchanged.
    fn intercept_native(
        &self,
        _function: &crate::value::NativeFn,
        _args: &[Value],
    ) -> Option<Result<Value, EvalError>> {
        None
    }

    /// Preserve the execution surface when native higher-order code expands
    /// a macro value rather than invoking it as an ordinary function.
    fn intercept_macro(
        &self,
        _mac: &Gc<crate::value::Macro>,
        _args: &[Value],
    ) -> Option<Result<Value, EvalError>> {
        None
    }

    // ── dynamic condition / restart chain (condition contract §2–§5) ──

    /// Push a handler frame for the duration of a `with-handlers` body.
    /// Engines without condition support ignore the frame.
    fn push_handler_frame(&self, _frame: HandlerFrame) {}
    fn pop_handler_frame(&self) {}

    /// Push a restart frame for the duration of a `restart-case` body.
    fn push_restart_frame(&self, _frame: RestartFrame) {}
    fn pop_restart_frame(&self) {}

    /// Signal a condition: walk the dynamic handler chain innermost-first
    /// and invoke the first name-matching handler. `Ok(())` means every
    /// matching handler declined (returned normally) or none matched, so
    /// the condition continues outward; an `Err` is either the handler's
    /// chosen recovery (`RestartRequested`), a re-signal, or a handler
    /// failure. The default engine has no dynamic handlers: the condition
    /// is uncaught.
    fn signal_condition(&self, condition: crate::value::Condition) -> Result<(), EvalError> {
        Err(EvalError::condition(Value::Condition(Gc::new(condition))))
    }

    /// Raise the control transfer for `invoke-restart`: finds the nearest
    /// dynamic restart with this name. The binding `restart-case` catches
    /// the transfer and runs the restart body under the invoke args. The
    /// default engine has no restarts: this errors.
    fn invoke_restart(&self, name: &str, _args: Vector<Value>) -> Result<(), EvalError> {
        Err(EvalError::custom(format!("no restart named '{name}'")))
    }

    /// Find a restart by name: returns the restart function, or `nil` when
    /// no restart with that name is in scope (contract §4). The default
    /// engine has no restarts.
    fn find_restart(&self, _name: &str) -> Result<Value, EvalError> {
        Ok(Value::Nil)
    }
}

/// Type for the injectable module loader function.
pub type ModuleLoader = dyn Fn(&[String], &str, &Gc<Env>) -> Result<Module, EvalError>;

/// Evaluation context — holds all mutable state needed during eval.
pub struct EvalContext {
    pub env: Gc<Env>,
    /// Private compiler environment (WP-02): the self-hosted frontend
    /// bundle installs here, as a sibling of `env` under the same base
    /// environment (natives, stdlib). User definitions in `env` can
    /// never shadow what the compiler resolves through `compiler_env`;
    /// the compiler reaches user macros only through the engine's root
    /// `env` during macro expansion.
    pub compiler_env: Gc<Env>,
    pub modules: std::rc::Rc<std::cell::RefCell<ModuleTable>>,
    pub loader: std::cell::RefCell<Option<Box<ModuleLoader>>>,
    pub io: Arc<dyn crate::io::IoHost>,
    /// Registry of parsed sources; spans from eval errors resolve here.
    pub source_map: Arc<crate::span::SourceMap>,
    /// Directory a `load`ed path is resolved against, when the host
    /// named one.
    ///
    /// An installed application is launched from wherever the user
    /// happens to be, so resolving `(load "contracts.zio")` against the
    /// process CWD finds nothing the moment the launcher is run from
    /// another directory. Resolving against the source's own directory
    /// is what makes an application relocatable.
    pub source_dir: std::cell::RefCell<Option<std::path::PathBuf>>,
    /// Stack of export accumulators for modules being defined. The
    /// `(export a b)` form appends to the top; `module` forms and module
    /// loaders push before evaluating a body and take the result after.
    pub module_exports: std::cell::RefCell<Vec<Vec<String>>>,
    /// Execution observation. Absent unless a host attached one, in which
    /// case every branch, call, error, and macro expansion is reported as
    /// it happens. See [`crate::observer`].
    pub observation: crate::observer::Observation,
    /// Dynamic handler frames for `with-handlers` (contract §3): pushed at
    /// entry, popped when the body exits. Walked innermost-first at signal
    /// time. Distinct from the lexical env chain; no new binding mode.
    pub handler_frames: std::cell::RefCell<Vec<HandlerFrame>>,
    /// Dynamic restart frames for `restart-case` (contract §4).
    pub restart_frames: std::cell::RefCell<Vec<RestartFrame>>,
    /// Binding names installed by the compiler bundle into `compiler_env`,
    /// so a reinstall can remove helpers the new artifact omits. Lives on
    /// the context — the thread-local registry it replaces retained the
    /// bundle's function values after the context died (WP-05).
    pub installed_bundle_names: std::cell::RefCell<Vec<String>>,
    /// The current package for package-contextual operations (WP-07
    /// slice 3, ADR-024 细则 3): the default target of one-argument
    /// `intern`. Not a name-resolution input — reading and value lookup
    /// stay spelling-based (细则 1 boundary). Absent until `in-package`.
    pub current_package: std::cell::RefCell<Option<Gc<crate::zos::package::Package>>>,
    /// Capabilities the launcher granted to this context (ADR-084).
    /// Default empty: a context built by `language_context` holds no
    /// authority. The harness copies the session's fixed set here so
    /// capability-gated bindings can consult the same introspectable
    /// state the run envelope reports, and `require`/`import` never
    /// adds to it (decision 5).
    capabilities: std::cell::RefCell<CapabilitySet>,
}

impl EvalContext {
    fn build(
        env: Gc<Env>,
        io: Arc<dyn crate::io::IoHost>,
        source_map: Arc<crate::span::SourceMap>,
    ) -> Self {
        // The compiler env shares the caller env's base (its parent chain
        // holds natives and stdlib) so the frontend resolves mechanism
        // names, while sitting outside the env user definitions land in.
        // A parentless env is its own base.
        let base = env.parent().unwrap_or_else(|| env.clone());
        EvalContext {
            compiler_env: Gc::new(Env::new(Some(base))),
            env,
            modules: std::rc::Rc::new(std::cell::RefCell::new(ModuleTable::new())),
            loader: std::cell::RefCell::new(None),
            io,
            source_map,
            source_dir: std::cell::RefCell::new(None),
            module_exports: std::cell::RefCell::new(Vec::new()),
            observation: crate::observer::Observation::default(),
            handler_frames: std::cell::RefCell::new(Vec::new()),
            restart_frames: std::cell::RefCell::new(Vec::new()),
            installed_bundle_names: std::cell::RefCell::new(Vec::new()),
            current_package: std::cell::RefCell::new(None),
            capabilities: std::cell::RefCell::new(CapabilitySet::empty()),
        }
    }

    /// The capabilities this context may exercise (ADR-084 decision 6).
    /// Empty by default; set once by the launcher before evaluation.
    pub fn capabilities(&self) -> CapabilitySet {
        self.capabilities.borrow().clone()
    }

    /// Replace the granted set. Only a launcher calls this: candidate
    /// code, modules, and macros have no path to it (decision 5).
    pub fn set_capabilities(&self, capabilities: CapabilitySet) {
        *self.capabilities.borrow_mut() = capabilities;
    }

    /// Whether `bit` is granted. The query a capability-gated binding
    /// makes at its call site.
    pub fn has_capability(&self, bit: Capability) -> bool {
        self.capabilities.borrow().contains(bit)
    }

    pub fn new(env: Gc<Env>) -> Self {
        Self::build(
            env,
            Arc::new(crate::io::StdIoHost),
            Arc::new(crate::span::SourceMap::new()),
        )
    }

    /// Attach an execution observer. See [`crate::observer`]: this is the
    /// only way execution evidence enters the system, and the evaluator
    /// is the only thing that can produce it.
    pub fn attach_observer(&self, observer: Arc<dyn crate::observer::Observer>) {
        self.observation.attach(observer);
    }

    /// Payloads this context's observer has built. Zero while no observer
    /// is attached.
    pub fn payloads_built(&self) -> u64 {
        self.observation.payloads_built()
    }

    /// Bound evaluation to `ceiling` nodes, enforced by the evaluator.
    /// `0` is unbounded. A host running code it did not write sets this
    /// so a non-terminating program is stopped instead of the machine.
    pub fn set_step_ceiling(&self, ceiling: u64) {
        self.observation.set_fuel_ceiling(ceiling);
    }

    /// Nodes evaluated against the current ceiling.
    pub fn steps_spent(&self) -> u64 {
        self.observation.fuel_spent()
    }

    /// Bound evaluation to `ceiling` nested evaluation frames, enforced
    /// by the evaluator. `0` is unbounded. A host running code it did
    /// not write sets this so runaway recursion reports a structured
    /// error instead of aborting the process.
    pub fn set_depth_ceiling(&self, ceiling: u64) {
        self.observation.set_depth_ceiling(ceiling);
    }

    /// Current evaluation nesting against the ceiling.
    pub fn depth_reached(&self) -> u64 {
        self.observation.depth_reached()
    }

    /// Charge `units` of execution. Every evaluator path funnels
    /// through here so a ceiling cannot be side-stepped by taking a
    /// different route through the same program.
    pub fn spend(&self, units: u64) -> Result<(), EvalError> {
        if self.observation.spend_fuel_by(units) {
            Ok(())
        } else {
            Err(EvalError::custom("execution stopped: step ceiling reached"))
        }
    }

    pub fn with_io(env: Gc<Env>, io: Arc<dyn crate::io::IoHost>) -> Self {
        Self::build(env, io, Arc::new(crate::span::SourceMap::new()))
    }

    /// Full assembly: loader, I/O, and the SourceMap a nested module
    /// registers its own source into, so every span — script, REPL input,
    /// or required module — resolves against one registry. Module loading
    /// only ever happens with an explicit SourceMap and IoHost, so this is
    /// the single way to build a loading context.
    pub fn with_loader_and_io(
        env: Gc<Env>,
        loader: Box<ModuleLoader>,
        io: Arc<dyn crate::io::IoHost>,
        source_map: Arc<crate::span::SourceMap>,
    ) -> Self {
        let ctx = Self::build(env, io, source_map);
        *ctx.loader.borrow_mut() = Some(loader);
        ctx
    }

    pub fn with_shared_modules(
        env: Gc<Env>,
        loader: Box<ModuleLoader>,
        io: Arc<dyn crate::io::IoHost>,
        source_map: Arc<crate::span::SourceMap>,
        modules: std::rc::Rc<std::cell::RefCell<ModuleTable>>,
    ) -> Self {
        let mut ctx = Self::with_loader_and_io(env, loader, io, source_map);
        ctx.modules = modules;
        ctx
    }

    /// Module-load constructor: shares the installing context's compiler
    /// env so the loaded module compiles through the same frontend (WP-02)
    /// instead of assembling a private empty one.
    pub fn with_shared_modules_and_compiler(
        env: Gc<Env>,
        loader: Box<ModuleLoader>,
        io: Arc<dyn crate::io::IoHost>,
        source_map: Arc<crate::span::SourceMap>,
        modules: std::rc::Rc<std::cell::RefCell<ModuleTable>>,
        compiler_env: Option<Gc<Env>>,
    ) -> Self {
        let mut ctx = Self::with_shared_modules(env, loader, io, source_map, modules);
        if let Some(compiler_env) = compiler_env {
            ctx.compiler_env = compiler_env;
        }
        ctx
    }
}

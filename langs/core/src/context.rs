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

    /// ADR-091 §3.3: the host's asynchronous FS backend, when the
    /// launcher installed one. `None` keeps the synchronous root-handler
    /// face — WASI, the browser and plain script runs never park on IO.
    fn async_fs(&self) -> Option<Arc<dyn crate::io::AsyncFsHost>> {
        None
    }

    fn async_net(&self) -> Option<Arc<dyn crate::io::AsyncNetHost>> {
        None
    }

    /// ADR-091 §3.3 / ADR-092 L0: the host's asynchronous process
    /// backend, when the launcher installed one. `None` keeps the
    /// synchronous root-handler face, which refuses typed when the
    /// launcher granted no process capability.
    fn async_proc(&self) -> Option<Arc<dyn crate::io::AsyncProcHost>> {
        None
    }

    fn io_wake(&self) -> Option<Arc<crate::io::IoWake>> {
        None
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
    ///
    /// ADR-087 D4.5 热重载边界: this entry is also the re-registration
    /// gate. It runs BEFORE the new body (and its header requires)
    /// evaluate, so a refused same-name re-definition leaves no side
    /// effects. The default allows every definition; hosts that own a
    /// real module table enforce the production refusal themselves.
    fn begin_module_definition(&self, _name: &[String]) -> Result<(), EvalError> {
        Ok(())
    }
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
    /// The foreign-module require loader seam (ADR-087 D4.3/D6), when
    /// the host armed one. `None` refuses every foreign require by
    /// name — foreign code never resolves through the module roots or
    /// the package graph's Zio packs, and there is no fallback.
    fn call_foreign_loader(
        &self,
        _query: &ForeignRequireQuery,
    ) -> Option<Result<Module, EvalError>> {
        None
    }

    /// The package-aware require loader seam (ADR-087 D4/D5), when the
    /// host assembled a package graph. `None` keeps the legacy
    /// name-based resolution and its refusal of relative/self paths.
    fn call_path_loader(&self, _query: &PathRequireQuery) -> Option<Result<Module, EvalError>> {
        None
    }

    /// Whether this context evaluates the body of a module file the
    /// loader loaded from disk (ADR-087 D4). Only such a context
    /// resolves package-relative requires.
    fn is_module_file(&self) -> bool {
        false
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
    /// The installed root IO handler (ADR-091 §3.1), if the host assembled
    /// one. The effect dispatch's no-clause fallback consults it after the
    /// language handler chain and the scheduler fallback decline; `None`
    /// fails closed with the typed unhandled-effect error.
    fn root_io_handler(&self) -> Option<Value> {
        None
    }
    /// The live host stream behind a minted handle identity, if THIS
    /// engine's context opened it (ADR-091 §3.2). The root handler's
    /// bridge resolves `FileStream` handles through here, so ownership
    /// follows the context that opened the stream: forged values,
    /// foreign-context handles and closed handles all read `None` and
    /// refuse typed. Default `None` — engines without a context-owned
    /// registry have no host stream face.
    fn host_stream(&self, _identity: u64) -> Option<Arc<dyn crate::io::HostStream>> {
        None
    }
    /// Register a stream under a minted handle identity (the open path).
    fn host_stream_put(&self, _identity: u64, _stream: Arc<dyn crate::io::HostStream>) {}
    /// Take a stream out of the registry (the close path).
    fn host_stream_take(&self, _identity: u64) -> Option<Arc<dyn crate::io::HostStream>> {
        None
    }
    /// ADR-091 §3.1 lazy-once root IO assembly: consulted by the
    /// dispatch's no-clause fallback when `root_io_handler()` is `None`.
    /// The unmatched op value lets the assembler judge — from the
    /// loader's committed module identity and the module env's committed
    /// class objects, never user bindings or bare names — whether this
    /// is a real IO op worth assembling for. Default `Ok(None)`: the
    /// typed unhandled-effect refusal stands.
    fn assemble_root_io_handler(&self, _op: &Value) -> Result<Option<Value>, EvalError> {
        Ok(None)
    }

    /// ADR-091 §3.2: the private zero-slot handle class an asynchronous
    /// completion mints its capability value from, assembled once per
    /// context. `None` (the default) refuses the parked open: a host
    /// without a context-owned registry has no handle face.
    fn ensure_host_stream_class(&self) -> Result<Option<Value>, EvalError> {
        Ok(None)
    }

    /// The grants this engine actually holds, for capability-gated
    /// bindings called through `&dyn EvalEngine` (the CFFI call-site
    /// gate). Default `false` keeps every other engine fail-closed.
    fn has_capability(&self, _capability: Capability) -> bool {
        false
    }

    /// ADR-091 §3.3: whether the installed root IO handler is the DEFAULT
    /// substrate assembly — the only lane the asynchronous FSOpen fast
    /// path may take over. Default `false` keeps every other engine on
    /// the synchronous consult.
    fn root_io_handler_trusted(&self) -> bool {
        false
    }

    /// ADR-091 §3.3: whether the default root IO assembly already failed.
    /// The asynchronous lane never bypasses a cached failure.
    fn root_io_assembly_failed(&self) -> bool {
        false
    }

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

    // ── dynamic Layer activation chain (ADR-089 决定 2) ──

    /// The active layer snapshot, if any layer increment is open.
    /// Engines without layer support return `None` — the layer-free
    /// base dispatch path.
    fn active_layers(&self) -> Option<std::rc::Rc<crate::zos::layer::ActiveLayers>> {
        None
    }

    /// Push one `with-layers` / `without-layers` increment for the
    /// dynamic extent of its body. Engines without layer support ignore
    /// the frame.
    fn push_layer_frame(&self, _frame: crate::zos::layer::LayerFrame) {}

    /// Pop the innermost layer increment when the body exits, on every
    /// exit path.
    fn pop_layer_frame(&self) {}

    /// Per-session Layer registry (ADR-009 D1): isolates layer definitions
    /// and interned active sets across independent contexts.
    fn layer_registry(
        &self,
    ) -> Option<std::rc::Rc<std::cell::RefCell<crate::zos::layer::LayerRegistry>>> {
        None
    }

    // ── host-only default tag-handler registry (ADR-090 §2.1) ──

    /// The host-installed default tag handler for a raw foreign block
    /// tag (`#js<…>#`), consulted by the compiler's `%raw-block` seam
    /// only after every lexical `with-syntax` / `with-assembly` frame
    /// missed. Engines without a host assembly return `None` — the
    /// unassembled-tag typed refusal stands. The registry is written
    /// only through the host's Rust API
    /// ([`EvalContext::set_tag_default`]); no native binding reaches
    /// it, so a program can never forge an implicit global default by
    /// defining a same-named function.
    fn tag_default(&self, _tag: &str) -> Option<Value> {
        None
    }

    /// Default compile-time typecheck mode when a source unit does not
    /// explicitly declare `(typecheck :off|:warn|:strict)`. Plain scripts
    /// default to `None` (`:off`); `zio check`, `zio test`, REPL and MCP opt
    /// into `Some("warn")` (ADR-012 D4).
    fn default_typecheck_mode(&self) -> Option<&'static str> {
        None
    }

    /// Emit a compile-time `:warn` diagnostic. Warnings MUST go to stderr or
    /// the host's structured diagnostics collector, never stdout (ADR-012 D4).
    fn emit_compile_warning(&self, message: &str) {
        eprintln!("warning: {message}");
    }
}

/// ADR-087 D4/D5: the query a package-aware require loader answers.
/// The name-based [`ModuleLoader`] sees only segmented module names; a
/// v1 require spec path carries package-relative (`./util`), root
/// anchored (`self/config`) and version-suffixed (`vendor/http/client@2`)
/// spellings whose resolution needs the requiring context.
pub struct PathRequireQuery {
    /// The v1 require path exactly as written.
    pub path: String,
    /// Directory of the source whose body is requiring, when the host
    /// named one.
    pub source_dir: Option<std::path::PathBuf>,
    /// Whether this context evaluates a module file the loader loaded
    /// from disk. Package-relative requires are a module-file
    /// capability: inline forms and scripts never resolve one.
    pub file_backed: bool,
    /// The requiring environment; a loaded module's env hangs off it.
    pub parent_env: Gc<Env>,
}

/// ADR-087 D4.3/D6: the query a foreign-module require loader answers.
/// A `#js"lodash-es"` specifier reads as the node
/// `(%foreign-module :js "lodash-es")`; a require spec whose head
/// carries it is a vendored foreign dependency the host runtime
/// executes. Resolution is never the reader's or the evaluator's
/// business: the loader the host armed owns the lock identity, the
/// artifact digest, the launcher grant and the engine.
pub struct ForeignRequireQuery {
    /// The ecosystem tag: `js` for `#js"…"`.
    pub ecosystem: String,
    /// The package name exactly as written, scope included (`@scope/kit`).
    pub package: String,
    /// The requiring environment; the foreign module's bindings install
    /// into a child of it.
    pub parent_env: Gc<Env>,
    /// ADR-087 D4.3: the require specifier exactly as written, for
    /// error messages (`#js"lodash-es"`).
    pub specifier: String,
}

/// Type for the injectable foreign-module require loader (ADR-087 D4.3).
pub type ForeignModuleLoader = dyn Fn(&ForeignRequireQuery) -> Result<Module, EvalError>;

/// The shared foreign-loader slot (ADR-087 D4.3/D6): a host arms it
/// explicitly, and every module load the host's profile performs shares
/// the SAME slot, so a loader armed after the context exists is visible
/// to a module load's header require. An unarmed slot stays unarmed — a
/// foreign require without a grant refuses by name.
pub(crate) type ForeignLoaderSlot =
    std::rc::Rc<std::cell::RefCell<Option<std::rc::Rc<ForeignModuleLoader>>>>;

/// Type for the injectable package-aware require loader (ADR-087 D4).
pub type PathModuleLoader = dyn Fn(&PathRequireQuery) -> Result<Module, EvalError>;

/// Type for the injectable module loader function.
pub type ModuleLoader = dyn Fn(&[String], &str, &Gc<Env>) -> Result<Module, EvalError>;

/// ADR-091 §3.1: resolution-only probe over the granted module roots,
/// armed by the same assembly that installs the name loader.
/// `Ok(false)` is ONLY the exact module's canonical not-found; every
/// other refusal (outside the roots, invalid name, IO failure) is
/// `Err`. The root-IO installer gates its documented no-library
/// fallback on it — the probe never reads, evaluates or registers
/// anything, so real failures never fold into not-found.
pub type RootModuleResolver = dyn Fn(&[String]) -> Result<bool, EvalError>;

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
    /// Foreign-module loader (foreign syntax DSL requires); installed by
    /// the host, consulted when the path loader has no binding.
    pub foreign_loader: ForeignLoaderSlot,
    /// Package-aware require loader (ADR-087 D4/D5); installed only by
    /// an assembly that built a package graph. Absent keeps the legacy
    /// name-based loader and its refusals of relative/self paths.
    pub path_loader: std::cell::RefCell<Option<Box<PathModuleLoader>>>,
    /// ADR-091 §3.1: the resolution-only module probe (see
    /// [`RootModuleResolver`]), armed beside the name loader. Absent:
    /// the root-IO installer treats every load error as real — it never
    /// guesses a fallback.
    pub root_resolver: std::cell::RefCell<Option<Box<RootModuleResolver>>>,
    /// Whether this context evaluates the body of a module file the
    /// loader loaded from disk (ADR-087 D4). Package-relative requires
    /// are a module-file capability.
    pub module_file: std::cell::Cell<bool>,
    /// ADR-087 D4.5 热重载边界: whether same-name module re-registration
    /// is allowed in this run. Production by default — a repeated
    /// registration is refused before the new body runs. A development
    /// launcher (REPL, `--watch`) opts in. Loader-created module-file
    /// contexts are exempt regardless: the loader, not this gate, owns
    /// identity dedup, and distinct locked identities (pack majors)
    /// legitimately re-enter their written module name.
    pub dev_module_reload: std::cell::Cell<bool>,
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
    /// ADR-089 决定 2: the dynamic Layer activation chain
    /// (`with-layers` / `without-layers` increments, outermost first)
    /// and the folded active-layer snapshot recomputed on every
    /// push/pop. Never a thread-local "current layer" global: the state
    /// lives on the evaluation context and is read through the engine
    /// handle at dispatch time, so GC, fibers, pauses and exception
    /// re-entry see one consistent snapshot.
    pub layer_frames: std::cell::RefCell<Vec<crate::zos::layer::LayerFrame>>,
    pub active_layers: std::cell::RefCell<Option<std::rc::Rc<crate::zos::layer::ActiveLayers>>>,
    /// Per-session Layer registry (ADR-009 D1): shared across module loads
    /// within one session, isolated across independent contexts.
    pub layer_registry: std::rc::Rc<std::cell::RefCell<crate::zos::layer::LayerRegistry>>,
    /// ADR-091 §3.2: the host stream handles opened by THIS context,
    /// keyed by the minted opaque handle object's run identity. The
    /// only reader is the root handler's bridge, which resolves a
    /// `FileStream`'s `:handle` through the CURRENT context's registry —
    /// so a handle is a capability: a forged or foreign-context handle
    /// value has no entry here and refuses typed. Dropping the context
    /// drops the registry, and with it every still-open stream (the
    /// OS descriptor closes / the buffer commits on drop) — the
    /// context-exit release path.
    host_streams:
        std::cell::RefCell<std::collections::HashMap<u64, Arc<dyn crate::io::HostStream>>>,
    /// ADR-091 §3.1: the installed root-level `HostIOHandler` value.
    /// Set by `crate::hostio::install_root_io_handler` (eager launchers)
    /// or by the lazy-once `ensure_root_io_handler` on the first
    /// unmatched real IO op (the script-run launcher defers — a normal
    /// run never pays the full-library load it never uses); the effect
    /// dispatch's no-clause fallback consults it after the language
    /// handler chain and the scheduler fallback decline. Absent: every
    /// FS/stream `perform` refuses with the typed unhandled-effect
    /// error — no implicit backend.
    root_io_handler: std::cell::RefCell<Option<Value>>,
    /// ADR-091 §3.3: whether the installed root IO handler is the DEFAULT
    /// substrate assembly. `install_root_io_handler` (the lazy-once
    /// default) stamps true; the public `set_root_io_handler` — a host's
    /// own handler choice — stamps false. The asynchronous FSOpen lane
    /// is the default substrate's fast path and never bypasses a host's
    /// own handler.
    root_io_handler_is_default: std::cell::Cell<bool>,
    /// ADR-091 §3.1 lazy-once assembly: a REAL failure of the one
    /// assembly attempt, cached so later unmatched IO ops re-raise the
    /// same error instead of re-running an expensive broken load.
    /// `Ok(None)` outcomes never latch.
    root_io_failure: std::cell::RefCell<Option<EvalError>>,
    /// ADR-091 §3.3: the host's asynchronous FS backend, when the
    /// launcher installed one. `None` keeps the synchronous root-handler
    /// face (WASI, the browser, plain script runs).
    async_fs: std::cell::RefCell<Option<Arc<dyn crate::io::AsyncFsHost>>>,
    async_net: std::cell::RefCell<Option<Arc<dyn crate::io::AsyncNetHost>>>,
    async_proc: std::cell::RefCell<Option<Arc<dyn crate::io::AsyncProcHost>>>,
    pub(crate) io_wake: std::cell::RefCell<Option<Arc<crate::io::IoWake>>>,
    /// ADR-091 §3.2: the private zero-slot handle class the parked
    /// completion mints from. Assembled lazily, once per context, from
    /// the same source the root handler's private env uses — both faces
    /// mint the same kind of capability value, and registry membership
    /// behind the minted identity (not the class) stays the authority.
    host_stream_class: std::cell::RefCell<Option<Value>>,
    /// ADR-090 §2.1 模块默认装配: host-installed default tag handlers
    /// for raw foreign blocks, keyed by tag. Written only through the
    /// host-only [`EvalContext::set_tag_default`] — never from a native
    /// binding or Zio code — so the default is exactly what the host
    /// assembled, never a program-minted env name.
    pub(crate) tag_defaults: std::cell::RefCell<std::collections::BTreeMap<String, Value>>,
    /// Default typecheck mode when a unit omits `(typecheck ...)`: `None`
    /// means `:off` (plain scripts); `zio check` / `zio test` / REPL / MCP
    /// set `Some("warn")`.
    pub default_typecheck_mode: std::cell::Cell<Option<&'static str>>,
    /// Compile-time `:warn` messages collected during compilation.
    pub compile_warnings: std::cell::RefCell<Vec<String>>,
    /// When true, `emit_compile_warning` buffers warnings into
    /// `compile_warnings` without writing to stderr (for `--json` / MCP).
    pub capture_warnings_only: std::cell::Cell<bool>,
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
            path_loader: std::cell::RefCell::new(None),
            root_resolver: std::cell::RefCell::new(None),
            root_io_failure: std::cell::RefCell::new(None),
            foreign_loader: std::rc::Rc::new(std::cell::RefCell::new(None)),
            module_file: std::cell::Cell::new(false),
            dev_module_reload: std::cell::Cell::new(false),
            io,
            source_map,
            source_dir: std::cell::RefCell::new(None),
            module_exports: std::cell::RefCell::new(Vec::new()),
            observation: crate::observer::Observation::default(),
            handler_frames: std::cell::RefCell::new(Vec::new()),
            restart_frames: std::cell::RefCell::new(Vec::new()),
            layer_frames: std::cell::RefCell::new(Vec::new()),
            active_layers: std::cell::RefCell::new(None),
            layer_registry: std::rc::Rc::new(std::cell::RefCell::new(
                crate::zos::layer::LayerRegistry::new(),
            )),
            installed_bundle_names: std::cell::RefCell::new(Vec::new()),
            current_package: std::cell::RefCell::new(None),
            capabilities: std::cell::RefCell::new(CapabilitySet::empty()),
            root_io_handler: std::cell::RefCell::new(None),
            async_fs: std::cell::RefCell::new(None),
            async_net: std::cell::RefCell::new(None),
            async_proc: std::cell::RefCell::new(None),
            io_wake: std::cell::RefCell::new(None),
            root_io_handler_is_default: std::cell::Cell::new(false),
            host_stream_class: std::cell::RefCell::new(None),
            host_streams: std::cell::RefCell::new(std::collections::HashMap::new()),
            tag_defaults: std::cell::RefCell::new(std::collections::BTreeMap::new()),
            default_typecheck_mode: std::cell::Cell::new(None),
            compile_warnings: std::cell::RefCell::new(Vec::new()),
            capture_warnings_only: std::cell::Cell::new(false),
        }
    }

    /// The capabilities this context may exercise (ADR-084 decision 6).
    /// Empty by default; set once by the launcher before evaluation.
    pub fn capabilities(&self) -> CapabilitySet {
        self.capabilities.borrow().clone()
    }

    /// ADR-089 决定 2: re-fold the activation chain into the active
    /// layer snapshot. Runs on every push/pop — never per dispatch — so
    /// a layer-free program interns nothing and a layered one reads a
    /// frozen `Rc` per call.
    pub(crate) fn refresh_active_layers(&self) {
        *self.active_layers.borrow_mut() = crate::zos::layer::snapshot(&self.layer_frames.borrow());
    }

    /// Replace the granted set. Only a launcher calls this: candidate
    /// code, modules, and macros have no path to it (decision 5).
    pub fn set_capabilities(&self, capabilities: CapabilitySet) {
        *self.capabilities.borrow_mut() = capabilities;
    }
    /// ADR-090 §2.1: install the host's default tag handler for a raw
    /// foreign block tag. Host-only: the embedding runtime calls this
    /// once per registered backend (e.g. the native JS engine); no
    /// native binding reaches it, so a program cannot mint its own
    /// default. The handler is a function value the `%raw-block` seam
    /// applies at compile time after every lexical frame missed.
    pub fn set_tag_default(&self, tag: impl Into<String>, handler: Value) {
        self.tag_defaults.borrow_mut().insert(tag.into(), handler);
    }
    /// ADR-087 D4.5: opt this run into same-name module re-registration
    /// (hot reload). Only a development launcher (REPL, `--watch`) calls
    /// this; script and application contexts keep the production refusal.
    pub fn set_dev_module_reload(&self, allowed: bool) {
        self.dev_module_reload.set(allowed);
    }

    /// Set the default compile-time typecheck mode when a source unit does not
    /// declare `(typecheck ...)` (e.g. `Some("warn")` for `zio check` / `zio test` / REPL).
    pub fn set_default_typecheck_mode(&self, mode: Option<&'static str>) {
        self.default_typecheck_mode.set(mode);
    }

    /// Buffer compile warnings silently (for `--json` / MCP structured output)
    /// instead of echoing to stderr.
    pub fn set_capture_warnings_only(&self, capture: bool) {
        self.capture_warnings_only.set(capture);
    }

    /// Drain all compile warnings emitted on this context so far.
    pub fn take_compile_warnings(&self) -> Vec<String> {
        std::mem::take(&mut *self.compile_warnings.borrow_mut())
    }

    /// Install the root-level IO handler (ADR-091 §3.1). Only the
    /// launcher's host assembly calls this — user code has no path to
    /// the slot, so every FS/stream operation still reaches the host
    /// substrate through `perform` only.
    pub fn set_root_io_handler(&self, handler: Value) {
        *self.root_io_handler.borrow_mut() = Some(handler);
        // A host's own handler choice is never the default assembly: the
        // asynchronous FSOpen lane keeps its synchronous consult.
        self.root_io_handler_is_default.set(false);
    }

    /// The installed root IO handler, if any (ADR-091 §3.1). Read by
    /// the effect dispatch's no-clause fallback.
    pub fn root_io_handler(&self) -> Option<Value> {
        self.root_io_handler.borrow().clone()
    }

    /// ADR-091 §3.3: install the root IO handler as the DEFAULT
    /// substrate assembly (the asynchronous FSOpen lane may take over
    /// its FSOpen face). Only `hostio::install_root_io_handler` calls
    /// this.
    pub(crate) fn install_default_root_io_handler(&self, handler: Value) {
        self.set_root_io_handler(handler);
        self.root_io_handler_is_default.set(true);
    }

    /// Whether the installed root IO handler is the default assembly.
    pub fn root_io_handler_trusted(&self) -> bool {
        self.root_io_handler_is_default.get()
    }

    /// ADR-091 §3.3: whether the one default assembly attempt already
    /// failed. The asynchronous FSOpen lane never bypasses a cached
    /// failure — the consult re-raises it for a real IO op.
    pub fn root_io_assembly_failed(&self) -> bool {
        self.root_io_failure().is_some()
    }
    /// ADR-091 §3.1 lazy-once assembly: cache a REAL assembly failure.
    /// Only `hostio::ensure_root_io_handler` writes this.
    pub(crate) fn cache_root_io_failure(&self, error: EvalError) {
        *self.root_io_failure.borrow_mut() = Some(error);
    }

    /// ADR-091 §3.1 lazy-once assembly: the cached real failure, if the
    /// one attempt already failed. Later unmatched IO ops re-raise it —
    /// never a second expensive load.
    pub(crate) fn root_io_failure(&self) -> Option<EvalError> {
        self.root_io_failure.borrow().clone()
    }

    /// Register a host stream under a minted handle object's identity
    /// (ADR-091 §3.2). Only the root handler's bridge calls this.
    pub fn host_stream_put(&self, identity: u64, stream: Arc<dyn crate::io::HostStream>) {
        self.host_streams.borrow_mut().insert(identity, stream);
    }

    /// The live stream behind a handle identity, if THIS context opened
    /// it. `None` for forged values, foreign-context handles and handles
    /// already taken by close — all refuse typed at the bridge.
    pub fn host_stream(&self, identity: u64) -> Option<Arc<dyn crate::io::HostStream>> {
        self.host_streams.borrow().get(&identity).cloned()
    }

    /// Take a stream out of the registry (the close path). Idempotent:
    /// an already-taken identity returns `None` and closes nothing.
    pub fn host_stream_take(&self, identity: u64) -> Option<Arc<dyn crate::io::HostStream>> {
        self.host_streams.borrow_mut().remove(&identity)
    }

    /// ADR-091 §3.3: install the host's asynchronous FS backend. Only
    /// the launcher's host assembly calls this. The backend performs the
    /// SAME `IoHost::open_file` boundary, so installing it widens no
    /// authority — it only moves where the blocking call runs.
    pub fn set_async_fs(&self, backend: Arc<dyn crate::io::AsyncFsHost>) {
        *self.async_fs.borrow_mut() = Some(backend);
        self.share_io_wake();
    }

    /// The installed asynchronous FS backend, if any.
    pub fn async_fs_backend(&self) -> Option<Arc<dyn crate::io::AsyncFsHost>> {
        self.async_fs.borrow().clone()
    }

    /// Install the TCP backend selected by the launcher before evaluation.
    pub fn set_async_net(&self, backend: Arc<dyn crate::io::AsyncNetHost>) {
        *self.async_net.borrow_mut() = Some(backend);
        self.share_io_wake();
    }

    pub(crate) fn async_net_backend(&self) -> Option<Arc<dyn crate::io::AsyncNetHost>> {
        self.async_net.borrow().clone()
    }

    /// Install the process backend selected by the launcher before
    /// evaluation. It spawns only through the same authorized jail
    /// boundary, so installing it widens no authority.
    pub fn set_async_proc(&self, backend: Arc<dyn crate::io::AsyncProcHost>) {
        *self.async_proc.borrow_mut() = Some(backend);
        self.share_io_wake();
    }

    pub(crate) fn async_proc_backend(&self) -> Option<Arc<dyn crate::io::AsyncProcHost>> {
        self.async_proc.borrow().clone()
    }

    /// One wake handle shared by every installed backend, so the
    /// scheduler sleeps on a single signal. With fewer than two
    /// backends the single backend's own `wait` is already a deadline
    /// bound, and its behavior is unchanged.
    fn share_io_wake(&self) {
        let fs = self.async_fs.borrow();
        let net = self.async_net.borrow();
        let proc = self.async_proc.borrow();
        let count = fs.is_some() as u8 + net.is_some() as u8 + proc.is_some() as u8;
        let shared = (count >= 2).then(|| Arc::new(crate::io::IoWake::default()));
        let shared = shared.filter(|wake| {
            fs.as_ref().is_none_or(|b| b.set_wake(Arc::clone(wake)))
                && net.as_ref().is_none_or(|b| b.set_wake(Arc::clone(wake)))
                && proc.as_ref().is_none_or(|b| b.set_wake(Arc::clone(wake)))
        });
        *self.io_wake.borrow_mut() = shared;
    }

    /// ADR-091 §3.2: the private handle class, assembled once per
    /// context from `hostio::ROOT_IO_HANDLER_CLASS`. The bridge's
    /// synchronous open and the parked completion mint from the same
    /// class; the registry membership behind the minted identity is the
    /// capability, never the class.
    pub fn ensure_host_stream_class(&self) -> Result<Option<Value>, EvalError> {
        if let Some(class) = self.host_stream_class.borrow().clone() {
            return Ok(Some(class));
        }
        let env = Gc::new(Env::new(Some(self.env.clone())));
        let module = crate::bytecode::compile_source(
            self,
            "zio-host-stream-class",
            crate::hostio::ROOT_IO_HANDLER_CLASS,
        )?;
        crate::vm::loader::execute_module_in(self, &module, &env)?;
        let class = env.get("zio--host-stream");
        self.host_stream_class.borrow_mut().clone_from(&class);
        Ok(class)
    }

    pub fn with_io(env: Gc<Env>, io: Arc<dyn crate::io::IoHost>) -> Self {
        Self::build(env, io, Arc::new(crate::span::SourceMap::new()))
    }

    /// Install the package-aware require loader (ADR-087 D4/D5). Only
    /// an assembly that built a package graph calls this; without it
    /// `require` keeps the legacy name-based loader and its refusals.
    pub fn set_path_loader(&self, loader: Box<PathModuleLoader>) {
        *self.path_loader.borrow_mut() = Some(loader);
    }

    /// Arm the foreign-module require loader (ADR-087 D4.3/D6). Only a
    /// host that owns the vendored foreign runtime calls this; without
    /// it every foreign require refuses by name.
    pub fn set_foreign_loader(&self, loader: Box<ForeignModuleLoader>) {
        *self.foreign_loader.borrow_mut() = Some(std::rc::Rc::from(loader));
    }

    /// Whether a package graph is assembled for this context.
    pub fn has_path_loader(&self) -> bool {
        self.path_loader.borrow().is_some()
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

    /// Impose a wall-clock deadline on this context, independent of step
    /// and depth ceilings.
    pub fn set_deadline(&self, duration: std::time::Duration) {
        self.observation.set_deadline(duration);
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
        } else if self.observation.is_deadline_expired() {
            Err(EvalError::custom("execution stopped: timeout exceeded"))
        } else {
            Err(EvalError::custom("execution stopped: step ceiling reached"))
        }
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
    /// Arm the stop tokens a host runner shares across one untrusted
    /// run and every module load it performs: cooperative cancellation
    /// plus a wall-clock deadline anchored at `started`. The fuel
    /// checkpoint — the AST evaluator and the VM dispatch loop alike —
    /// refuses work once the token flips or the deadline expires, so a
    /// pure loop that never touches the IoHost is still bounded by the
    /// clock. Fuel and deadline stay independent: this arms no ceiling
    /// and grants no fuel.
    pub fn arm_run_stops(
        &mut self,
        cancel: Arc<std::sync::atomic::AtomicBool>,
        started: std::time::Instant,
        budget: std::time::Duration,
    ) {
        self.observation.set_cancel_token(cancel);
        let remaining = budget.saturating_sub(started.elapsed());
        self.observation.set_deadline(remaining);
    }
}

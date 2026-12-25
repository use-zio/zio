use std::sync::Arc;

use im::Vector;

use crate::context::{EvalContext, EvalEngine, EvalRuntime, ModuleRegistry};
use crate::env::Env;
use crate::error::EvalError;
use crate::gc::Gc;
use crate::macros;
use crate::observer::{TEACH_MAX_ARGS, TeachingCall, teach_render};
use crate::sexp::Sexp;
use crate::span::Span;
use crate::special::{TailResult, eval_special_form};
use crate::value::{Function, Value};

// ── EvalRuntime implementation for EvalContext ───────────────────

impl EvalRuntime for EvalContext {
    fn pause_request(&self) -> Option<std::sync::Arc<crate::observer::PauseRequest>> {
        self.observation.pause_request()
    }

    fn spend(&self, units: u64) -> Result<(), EvalError> {
        // Delegate to the inherent, ceiling-checked charge. Before
        // ADR-021 this override was missing: the trait default no-op
        // applied through `&dyn EvalEngine`, so the VM's per-instruction
        // charge never hit any ceiling — masked while VM execution only
        // happened behind explicit artifacts whose ceilings fired during
        // interpreted compilation. Surfaced the moment the VM became the
        // default loader.
        EvalContext::spend(self, units)
    }

    fn source_dir(&self) -> Option<std::path::PathBuf> {
        self.source_dir.borrow().clone()
    }

    // Replace the directory nested `load` calls resolve against. The
    // caller (do_load) reads the previous value via source_dir first and
    // restores it after evaluation — on success and on error alike.
    fn set_source_dir(&self, dir: Option<std::path::PathBuf>) {
        *self.source_dir.borrow_mut() = dir;
    }

    fn eval_expr(&self, expr: &Sexp, env: &Gc<Env>, tail: bool) -> Result<TailResult, EvalError> {
        eval_inner(expr, env, tail, self)
    }

    fn env(&self) -> &Gc<Env> {
        &self.env
    }

    fn source_map(&self) -> &Arc<crate::span::SourceMap> {
        &self.source_map
    }

    fn io(&self) -> &dyn crate::io::IoHost {
        &*self.io
    }

    fn async_fs(&self) -> Option<Arc<dyn crate::io::AsyncFsHost>> {
        EvalContext::async_fs_backend(self)
    }

    fn async_net(&self) -> Option<Arc<dyn crate::io::AsyncNetHost>> {
        EvalContext::async_net_backend(self)
    }
    fn async_proc(&self) -> Option<Arc<dyn crate::io::AsyncProcHost>> {
        EvalContext::async_proc_backend(self)
    }

    fn io_wake(&self) -> Option<Arc<crate::io::IoWake>> {
        self.io_wake.borrow().clone()
    }

    fn observation(&self) -> &crate::observer::Observation {
        &self.observation
    }
}

// ── ModuleRegistry implementation for EvalContext ─────────────────

impl ModuleRegistry for EvalContext {
    fn register_module(&self, m: crate::module::Module) {
        self.modules.borrow_mut().register(m);
    }

    fn find_module(&self, name: &[String]) -> Option<crate::module::Module> {
        self.modules.borrow().find(name).cloned()
    }

    fn is_module_loaded(&self, name: &[String]) -> bool {
        self.modules.borrow().is_loaded(name)
    }

    fn call_loader(
        &self,
        name: &[String],
        source: &str,
        parent_env: &Gc<Env>,
    ) -> Option<Result<crate::module::Module, EvalError>> {
        let guard = self.loader.borrow();
        guard
            .as_ref()
            .map(|loader| loader(name, source, parent_env))
    }

    fn call_path_loader(
        &self,
        query: &crate::context::PathRequireQuery,
    ) -> Option<Result<crate::module::Module, EvalError>> {
        let guard = self.path_loader.borrow();
        guard.as_ref().map(|loader| loader(query))
    }

    fn call_foreign_loader(
        &self,
        query: &crate::context::ForeignRequireQuery,
    ) -> Option<Result<crate::module::Module, EvalError>> {
        let guard = self.foreign_loader.borrow();
        guard.as_ref().map(|loader| loader.as_ref()(query))
    }

    fn is_module_file(&self) -> bool {
        self.module_file.get()
    }

    fn begin_loading(&self, path: &std::path::Path) -> Result<(), EvalError> {
        self.modules.borrow_mut().begin_loading(path)
    }

    fn end_loading(&self, path: &std::path::Path) {
        self.modules.borrow_mut().end_loading(path);
    }

    fn push_module_exports(&self) {
        self.module_exports.borrow_mut().push(Vec::new());
    }

    fn add_module_export(&self, name: String) {
        if let Some(top) = self.module_exports.borrow_mut().last_mut() {
            top.push(name);
        }
    }

    fn take_module_exports(&self) -> Vec<String> {
        self.module_exports.borrow_mut().pop().unwrap_or_default()
    }

    fn begin_module_definition(&self, name: &[String]) -> Result<(), EvalError> {
        // ADR-087 D4.5 热重载边界: same-name re-registration is a
        // development-run capability. A production run refuses BEFORE the
        // new body (and its header requires) evaluate, so a refused
        // re-definition leaves no side effects. Loader-loaded module files
        // stay exempt — the loader, not this gate, owns identity dedup,
        // and distinct locked identities (pack majors) legitimately
        // re-enter their written module name.
        if !self.dev_module_reload.get() && !self.module_file.get() {
            let table = self.modules.borrow();
            if table.is_defining(name) {
                return Err(EvalError::custom(format!(
                    "module-redefine: module {} is still being defined; \
                     a production run refuses a nested re-definition (ADR-087 D4.5)",
                    name.join(".")
                )));
            }
            if table.is_loaded(name) {
                return Err(EvalError::custom(format!(
                    "module-redefine: module {} is already registered; \
                     re-registering a same-name module is only allowed in a \
                     development run (REPL, --watch) (ADR-087 D4.5)",
                    name.join(".")
                )));
            }
        }
        self.modules.borrow_mut().begin_defining(name);
        Ok(())
    }

    fn end_module_definition(&self, name: &[String]) {
        self.modules.borrow_mut().end_defining(name);
    }

    fn is_module_defining(&self, name: &[String]) -> bool {
        self.modules.borrow().is_defining(name)
    }

    fn register_package(&self, pkg: Gc<crate::zos::package::Package>) {
        self.modules.borrow_mut().register_package(pkg);
    }

    fn find_package(&self, name: &str) -> Option<Gc<crate::zos::package::Package>> {
        self.modules.borrow().find_package(name)
    }

    fn current_package(&self) -> Option<Gc<crate::zos::package::Package>> {
        self.current_package.borrow().clone()
    }

    fn set_current_package(&self, pkg: Option<Gc<crate::zos::package::Package>>) {
        *self.current_package.borrow_mut() = pkg;
    }
}

// ── EvalEngine marker supertrait for backward compat ──────────────

impl EvalEngine for EvalContext {
    fn root_io_handler(&self) -> Option<Value> {
        // The inherent slot accessor (ADR-091 §3.1) — the qualified path
        // names the inherent method, never this trait method.
        EvalContext::root_io_handler(self)
    }

    fn assemble_root_io_handler(&self, op: &Value) -> Result<Option<Value>, EvalError> {
        crate::hostio::ensure_root_io_handler(self, op)
    }

    fn host_stream(&self, identity: u64) -> Option<Arc<dyn crate::io::HostStream>> {
        EvalContext::host_stream(self, identity)
    }

    fn host_stream_put(&self, identity: u64, stream: Arc<dyn crate::io::HostStream>) {
        EvalContext::host_stream_put(self, identity, stream)
    }

    fn host_stream_take(&self, identity: u64) -> Option<Arc<dyn crate::io::HostStream>> {
        EvalContext::host_stream_take(self, identity)
    }

    fn ensure_host_stream_class(&self) -> Result<Option<Value>, EvalError> {
        EvalContext::ensure_host_stream_class(self)
    }

    fn has_capability(&self, capability: crate::harness::Capability) -> bool {
        EvalContext::has_capability(self, capability)
    }

    fn root_io_handler_trusted(&self) -> bool {
        EvalContext::root_io_handler_trusted(self)
    }

    fn root_io_assembly_failed(&self) -> bool {
        EvalContext::root_io_assembly_failed(self)
    }

    fn pause_due(&self) -> bool {
        // The clone-free pause poll (AR-09): reads the same two flags the
        // default's `pause_request().capture_ready()` sequence reads, in
        // the same order, minus the per-instruction refcount traffic the
        // handle clone cost. The charge half of the AR-09 fused tick
        // moved to block granularity in the dispatch loop (P-4) and
        // funnels through the `spend` override below, unchanged.
        self.observation.pause_due()
    }

    fn compiler_env(&self) -> Option<Gc<Env>> {
        Some(self.compiler_env.clone())
    }

    fn is_compiler_bundle_function(&self, function: &Gc<Function>) -> bool {
        // Derived on demand: the bundle's protected entries are exactly the
        // current cells bound under their names in this engine's private
        // compiler env. No registry holds them between runs (WP-05).
        ["zi-read-one"].iter().any(|name| {
            // Compiler bundle entries occupy function slots exclusively.
            let candidate = self.compiler_env.get_fn(name);
            matches!(candidate, Some(Value::Function(candidate))
                if candidate.cell_id() == function.cell_id())
        })
    }

    fn push_handler_frame(&self, frame: crate::context::HandlerFrame) {
        self.handler_frames.borrow_mut().push(frame);
    }

    fn pop_handler_frame(&self) {
        self.handler_frames.borrow_mut().pop();
    }

    fn push_restart_frame(&self, frame: crate::context::RestartFrame) {
        self.restart_frames.borrow_mut().push(frame);
    }

    fn pop_restart_frame(&self) {
        self.restart_frames.borrow_mut().pop();
    }

    // ── dynamic Layer activation chain (ADR-089 决定 2) ──

    fn active_layers(&self) -> Option<std::rc::Rc<crate::zos::layer::ActiveLayers>> {
        // ADR-089 决定 2: the VM dynamic-frame chain is the ONE storage —
        // its `DynFrame::Layer` payloads are the increments, so restore,
        // pause, cancel and unwind all move them through the existing
        // machinery. The context chain below is only the fallback for
        // chain-less AST evaluation (no run loop on this thread).
        if let Some(frames) = crate::vm::engine::current_layer_frames() {
            return crate::zos::layer::snapshot(&frames);
        }
        self.active_layers.borrow().clone()
    }

    fn push_layer_frame(&self, frame: crate::zos::layer::LayerFrame) {
        self.layer_frames.borrow_mut().push(frame);
        self.refresh_active_layers();
    }

    fn pop_layer_frame(&self) {
        self.layer_frames.borrow_mut().pop();
        self.refresh_active_layers();
    }

    fn layer_registry(
        &self,
    ) -> Option<std::rc::Rc<std::cell::RefCell<crate::zos::layer::LayerRegistry>>> {
        Some(std::rc::Rc::clone(&self.layer_registry))
    }

    fn tag_default(&self, tag: &str) -> Option<Value> {
        self.tag_defaults.borrow().get(tag).cloned()
    }

    fn default_typecheck_mode(&self) -> Option<&'static str> {
        self.default_typecheck_mode.get()
    }

    fn emit_compile_warning(&self, message: &str) {
        self.compile_warnings.borrow_mut().push(message.to_string());
        if !self.capture_warnings_only.get() {
            eprintln!("warning: {message}");
        }
    }

    fn signal_condition(&self, condition: crate::value::Condition) -> Result<(), EvalError> {
        // Snapshot before invoking: a handler may itself push more frames.
        let frames: Vec<crate::context::HandlerFrame> =
            self.handler_frames.borrow().iter().cloned().collect();
        for frame in frames.iter().rev() {
            if frame.name != condition.name {
                continue;
            }
            let cond = Value::Condition(Gc::new(condition.clone()));
            let mut result = apply(frame.handler.clone(), vec![cond], self)?;
            // A handler that returns (or whose tail call returns) declines:
            // continue the walk outward. A TailCall is executed because it is
            // the handler body's behaviour, not a value it produced.
            loop {
                match result {
                    TailResult::Value(_) => break,
                    TailResult::TailCall(func, args) => result = apply(func, args, self)?,
                    TailResult::Recur(_) => break,
                }
            }
        }
        Err(EvalError::condition(Value::Condition(Gc::new(condition))))
    }

    fn invoke_restart(&self, name: &str, args: Vector<Value>) -> Result<(), EvalError> {
        let found = self
            .restart_frames
            .borrow()
            .iter()
            .rev()
            .any(|f| f.name == name);
        if !found {
            return Err(EvalError::custom(format!("no restart named '{name}'")));
        }
        Err(EvalError::restart_requested(name, args))
    }

    fn find_restart(&self, name: &str) -> Result<Value, EvalError> {
        let found = self
            .restart_frames
            .borrow()
            .iter()
            .rev()
            .any(|f| f.name == name);
        if !found {
            return Ok(Value::Nil);
        }
        let captured = name.to_string();
        Ok(Value::NativeFunction(Arc::new(
            crate::value::NativeFn::new(format!("restart:{captured}"), move |args, _| {
                Err(EvalError::restart_requested(
                    &captured,
                    args.iter().cloned().collect(),
                ))
            }),
        )))
    }
}

/// Public API: evaluate an S-expression in the given context.
/// Uses a trampoline loop for proper tail-call optimization.
pub fn eval(expr: &Sexp, ctx: &dyn EvalEngine) -> Result<Value, EvalError> {
    eval_in_env(expr, ctx, ctx.env())
}

/// Evaluate against an explicit environment instead of the engine's root
/// env — how bootstrap installs the stdlib into the base env and the
/// frontend bundle into the private compiler env (WP-02).
pub fn eval_in_env(expr: &Sexp, ctx: &dyn EvalEngine, env: &Gc<Env>) -> Result<Value, EvalError> {
    let _layer_reg = ctx
        .layer_registry()
        .map(crate::zos::layer::ScopedLayerRegistry::enter);
    let mut result = eval_inner(expr, env, false, ctx)?;
    loop {
        match result {
            TailResult::Value(v) => return Ok(v),
            TailResult::Recur(_) => return Err(EvalError::custom("recur without loop frame")),
            TailResult::TailCall(func, args) => result = apply(func, args, ctx)?,
        }
    }
}

/// Public convenience: evaluate with an EvalContext directly.
pub fn eval_in_context(expr: &Sexp, ctx: &EvalContext) -> Result<Value, EvalError> {
    eval(expr, ctx)
}

/// Backward-compatible convenience: evaluate with a bare env (no context).
/// Creates a throwaway EvalContext internally.
pub fn eval_bare(expr: &Sexp, env: &Gc<Env>) -> Result<Value, EvalError> {
    let ctx = EvalContext::new(env.clone());
    eval(expr, &ctx)
}

/// ADR-098: evaluate one source unit — a file's or a host-submitted
/// unit's top-level forms — under the file contract.
///
/// A unit whose first form is the literal module header runs as a
/// module: the header's requires, reexports and prelude mask install
/// into a fresh module env before the body runs, the sibling top-level
/// forms are the module body, and the module registers under its
/// declared name with the header's export surface. A headerless unit
/// runs as a script in `env`, where a top-level `require` is legal.
/// Shape errors (a second header, a nested header, a declaration in the
/// body, the retired wrapped form) are refused before the body runs.
pub fn eval_source_unit(
    ctx: &dyn EvalEngine,
    name: &str,
    forms: &[Sexp],
    env: &Gc<Env>,
) -> Result<Value, EvalError> {
    let unit = crate::module::scan_source_unit(forms)?;
    match &unit.module {
        Some(declaration) => {
            let doc = forms
                .first()
                .and_then(|form| crate::reader::doc::attached_module(ctx, form.span()));
            // The module record keeps the SourceId THIS context already
            // registered for the unit — the original text a frozen image
            // needs for doc queries. No re-read, no fresh registration.
            let source = ctx.source_map().get_latest_id(name);
            crate::special::module_forms::run_module_unit(
                ctx,
                declaration,
                &forms[unit.body_start..],
                doc,
                source,
            )
        }
        None => {
            let mut last = Value::Nil;
            for form in forms {
                last = eval_in_env(form, ctx, env)?;
            }
            Ok(last)
        }
    }
}

/// Internal evaluator with tail-position tracking.
///
/// Errors are reported here rather than at each raising form: a raise is
/// a fact about the expression that raised it, and one place means no
/// form can forget to report.
fn eval_inner(
    expr: &Sexp,
    env: &Gc<Env>,
    tail: bool,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    let observation = engine.observation();
    // Every evaluated node passes here, so this is the one place a
    // runaway program can be stopped. A host that did not ask for a
    // bound gets no bound: the cost is one relaxed atomic add.
    if !observation.spend_fuel() {
        if observation.is_deadline_expired() {
            return Err(EvalError::custom("execution stopped: timeout exceeded"));
        }
        return Err(EvalError::step_limit_exhausted(observation.fuel_spent()));
    }
    let result = eval_inner_observed(expr, env, tail, engine);
    // FIX-LIB-2: a form inside engine-shipped stdlib source does not claim
    // the error — the span stays unset so the error surfaces at the first
    // non-stdlib frame (the user's call site), matching R-ERR-02's
    // call-site attribution for code the user did not write.
    let result = result.map_err(|error| {
        let span = expr
            .span()
            .filter(|span| !engine.source_map().is_stdlib(span.source_id));
        error.with_fallback_span(span)
    });
    if observation.is_active() {
        if let Err(error) = &result {
            let message = error.to_string();
            observation.report(crate::observer::EventKind::Error, || message, expr.span());
        }
    }
    result
}

/// Stack bytes that must remain before the evaluator reuses the current
/// stack segment; below this, `maybe_grow` allocates a fresh segment of
/// [`EVAL_STACK_SEGMENT`] bytes. The red zone is small because eval
/// frames are individually small; the segment is what a deep-but-flat
/// recursion burst allocates at once. wasm32 and ESP-IDF have no segment
/// machinery, so both bound depth explicitly instead (see the apply arm
/// below and docs/plan/platforms.md).
#[cfg(not(any(target_arch = "wasm32", target_os = "espidf")))]
const EVAL_RED_ZONE: usize = 64 * 1024;
#[cfg(not(any(target_arch = "wasm32", target_os = "espidf")))]
const EVAL_STACK_SEGMENT: usize = 32 * 1024 * 1024;

fn eval_inner_observed(
    expr: &Sexp,
    env: &Gc<Env>,
    tail: bool,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    match expr {
        // Self-evaluating types
        Sexp::Nil => Ok(TailResult::Value(Value::Nil)),
        // ADR-053: `(a . b)` is data syntax — it refuses in form position
        // instead of silently reading as a degenerate list.
        Sexp::Dotted(_, _, _) => Err(EvalError::custom(
            "dotted pair in form position; quote it to use it as data",
        )),
        Sexp::Boolean(b) => Ok(TailResult::Value(Value::Boolean(*b))),
        Sexp::Integer(i, _) => Ok(TailResult::Value(Value::Integer(*i))),
        Sexp::BigInt(b, _) => Ok(TailResult::Value(Value::BigInt(std::sync::Arc::new(
            b.clone(),
        )))),
        Sexp::Rational(r, _) => Ok(TailResult::Value(Value::Rational(std::sync::Arc::new(
            r.clone(),
        )))),
        Sexp::Float(f, _) => Ok(TailResult::Value(Value::Float(*f))),
        // #C parts arrive from the reader as numeric atoms (ADR-053),
        // so the conversion needs no environment.
        // ADR-053: the literal goes through the shared complex
        // constructor, so `#C(3 0)` is the real 3 and `#C(1.0 2)` floats
        // both halves.
        Sexp::Complex(a, b, _) => Ok(TailResult::Value(Value::complex(
            Value::from((**a).clone()),
            Value::from((**b).clone()),
        ))),
        Sexp::String(s, _) => Ok(TailResult::Value(Value::String((s.clone()).into()))),
        // ADR-087 §4.3 (R-MOD-13): `::foo` / `::alias/foo` arrive with
        // their leading colon preserved in the keyword text. Resolve at
        // this value-production seam under the defining module's lexical
        // scope — spans intact — so every evaluation position (operands,
        // map keys, vector elements, `get`'s key argument) shares one
        // normalization. Plain `:foo` never enters this branch.
        Sexp::Keyword(k, span) if k.starts_with(':') => {
            let expanded = crate::special::module_forms::expand_ns_keyword_in_env(k, env)
                .map_err(|error| error.with_opt_span(*span))?;
            Ok(TailResult::Value(Value::Keyword((expanded).into())))
        }
        Sexp::Keyword(k, _) => Ok(TailResult::Value(Value::Keyword((k.clone()).into()))),
        Sexp::Char(c, _) => Ok(TailResult::Value(Value::Char(*c))),

        // ADR-087 定义处卫生 scoped route: a hygiene-lowered defsite
        // reference resolves ONLY through the env lane — the one path to
        // a private binding. Value namespace first; a fn-slot-only
        // binding reports the Lisp-2 hint like any symbol read.
        Sexp::DsRef(key, span) => {
            let slots = env
                .get_defsite(key)
                .or_else(|| crate::special::module_forms::defsite_relocate(engine, key));
            let (_, value) = slots
                .as_ref()
                .ok_or_else(|| defsite_lane_miss(key).with_opt_span(*span))?;
            match value {
                Some(value) => Ok(TailResult::Value(value.clone())),
                None => {
                    let fn_only = slots.as_ref().and_then(|(f, _)| f.as_ref()).is_some();
                    Err(if fn_only {
                        EvalError::function_hint(key.clone()).with_opt_span(*span)
                    } else {
                        defsite_lane_miss(key).with_opt_span(*span)
                    })
                }
            }
        }
        Sexp::Symbol(s, span) => {
            if let Some(v) = env.get_checked(s)? {
                return Ok(TailResult::Value(v));
            }
            if let Some(v) = crate::special::module_forms::resolve_qualified_in(engine, env, s) {
                return Ok(TailResult::Value(v));
            }
            #[cfg(feature = "wasm")]
            if let Some(v) = crate::wasm::resolve_js_symbol(s) {
                return Ok(TailResult::Value(v));
            }
            // The defsite lane seam sits between the binding routes and
            // the sugar: a REAL minted key resolves as data through the
            // env walk above (the lane table answers get_checked), so it
            // stays honest display/route data; a fabricated marker —
            // the `,` mark no source atom can carry — misses every
            // binding route and takes the shared typed refusal here,
            // before the chain rewrite can split it into a receiver.
            if crate::hygiene::is_defsite_spelling(s) {
                return Err(crate::hygiene::defsite_capture_conflict(s).with_opt_span(*span));
            }
            // ADR-087 D6: the a.b.c value chain — a dotted symbol that
            // names no value binding (and no module export) reads as the
            // property chain (. a b c), through the same mechanism macro
            // the explicit spelling uses. Slashed names keep the
            // module-qualified face above; an explicit value binding of
            // the full name shadows the chain (checked above); numbers
            // never reach here and quoted data keeps the symbol.
            if let Some(rewritten) = crate::macros::dot_chain_value_rewrite(s, *span) {
                return eval_inner(&rewritten, env, tail, engine);
            }
            // ADR-044: a value read of a name that only exists in the
            // function slot keeps the `symbol-not-found` catch category but
            // says what Lisp-2 knows — use #'name. A special-form name is
            // not a value at all: the message teaches the introspection
            // path instead.
            // ADR-098 决定 3: inside a module body the requiring scope's
            // private bindings are NOT an intervening tier the module may
            // see — the engine-root fallback stays off there, so the name
            // reports a typed miss instead of the script's own binding.
            let hinted = !s.contains('/')
                && (env.get_fn(s).is_some()
                    || (!env.in_module_scope()
                        && engine
                            .env()
                            .get_fn_gated(s, env.prelude_hides_from(s))
                            .is_some()));
            Err(if hinted {
                EvalError::function_hint(s.clone()).with_opt_span(*span)
            } else if crate::special::is_special_form_name(s) {
                EvalError::special_form_hint(s.clone()).with_opt_span(*span)
            } else {
                EvalError::symbol_not_found(s.clone()).with_opt_span(*span)
            })
        }

        // Empty list evaluates to nil
        Sexp::List(list, _) if list.is_empty() => Ok(TailResult::Value(Value::Nil)),

        // List: special form, macro, or function call
        Sexp::List(list, span) => eval_list(list, *span, env, tail, engine),

        // Vector: evaluate each element
        Sexp::Vector(v, _) => eval_vector(v, env, engine),

        // Set: evaluate each element left-to-right into a Value::Set
        Sexp::Set(s, _) => eval_set(s, env, engine),

        // Map: evaluate each key and value in source order
        Sexp::Map(m, _) => eval_map(m, env, engine),
    }
}

// Scalar evaluation must not reserve the larger call branch's stack frame.
/// ADR-087 D1: the shared compound-head refusal, raised at RUNTIME at the
/// head position on every face — the compiled face emits
/// `[:head-not-callable]` and the meta face fails with the same text, so
/// unreachable branches and try bodies behave identically.
pub(crate) const COMPOUND_HEAD_MSG: &str = "compound call head: a call head must be a symbol or a (fn …) expression — call function values with (call f ...)";
/// ADR-087 strict Lisp-2 head resolution: function slots across the entire
/// lexical chain, followed by qualified module functions. Value slots never
/// supply a call head; function-valued variables must use `call`.
pub(crate) fn eval_head(
    first: &Sexp,
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    // ADR-087 定义处卫生 scoped route: the head position reads the lane's
    // FUNCTION slot only — strict Lisp-2, like a symbol head.
    if let Sexp::DsRef(key, span) = first {
        let (fn_value, _) = env
            .get_defsite(key)
            .or_else(|| crate::special::module_forms::defsite_relocate(engine, key))
            .ok_or_else(|| defsite_lane_miss(key).with_opt_span(*span))?;
        return fn_value.ok_or_else(|| EvalError::function_hint(key.clone()).with_opt_span(*span));
    }
    if let Sexp::Symbol(name, span) = first {
        if crate::hygiene::is_defsite_spelling(name) {
            return Err(crate::hygiene::defsite_capture_conflict(name).with_opt_span(*span));
        }
        if let Some(value) = env.get_fn_checked(name)? {
            return Ok(value);
        }
        // ADR-098 决定 3: a module body never reaches the requiring
        // scope's private bindings through the engine root.
        if !env.in_module_scope() {
            if let Some(value) = engine
                .env()
                .get_fn_gated(name, env.prelude_hides_from(name))
            {
                return Ok(value);
            }
        }
        if let Some(value) =
            crate::special::module_forms::resolve_qualified_fn_in(engine, env, name)
        {
            return Ok(value);
        }
        #[cfg(feature = "wasm")]
        if let Some(value) = crate::wasm::resolve_js_symbol(name) {
            return Ok(value);
        }
        if env.get_checked(name)?.is_some()
            || (!env.in_module_scope()
                && engine
                    .env()
                    .get_checked_gated(name, env.prelude_hides_from(name))?
                    .is_some())
            || crate::special::module_forms::resolve_qualified_in(engine, env, name).is_some()
        {
            Err(EvalError::head_value_hint(name.clone()).with_opt_span(*span))
        } else if crate::special::is_special_form_name(name) {
            Err(EvalError::special_form_hint(name.clone()).with_opt_span(*span))
        } else {
            Err(EvalError::symbol_not_found(name.clone()).with_opt_span(*span))
        }
    } else if let Sexp::List(items, span) = first {
        if let Some(Sexp::Symbol(name, _)) = items.front() {
            if name == "fn" {
                // The one syntactic non-symbol head: the anonymous function
                // itself evaluates, the call applies its value.
                return eval_inner(first, env, false, engine).map(|r| r.into_value());
            }
        }
        Err(EvalError::invalid_form(COMPOUND_HEAD_MSG).with_opt_span(*span))
    } else {
        Err(EvalError::invalid_form(COMPOUND_HEAD_MSG))
    }
}

/// The typed miss for a lane key with no lane entry: the private
/// binding was never installed in this process (the def module moved on
/// without re-running the require install).
fn defsite_lane_miss(key: &str) -> EvalError {
    EvalError::symbol_not_found(key)
}

fn eval_list(
    list: &Vector<Sexp>,
    span: Option<Span>,
    env: &Gc<Env>,
    tail: bool,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    let first = &list[0];
    // ADR-096 决定 6: a keyword is not a call head. `(:k m)` is retired;
    // the main spelling is `(get m :k)`.
    if let Sexp::Keyword(_, _) = first {
        return Err(EvalError::invalid_form(
            "a keyword is not a call head (ADR-096 S6): write (get m :k)",
        )
        .with_opt_span(span));
    }
    // Materialized argument forms are needed only by special forms and
    // macros (`&[Sexp]` contracts). A plain call — the common case —
    // evaluates the operator and arguments straight off the list, with
    // no Vec of cloned forms per call.
    // ADR-087 D6: the (.method obj args…) head sugar. A dot-initial head
    // symbol that names no function binding rewrites — at node level,
    // spans riding the original forms — to (. obj (method args…)).
    // Quote and the formatter keep the source spelling: this runs only
    // where a call head executes, and an explicit function binding of
    // the same name shadows the sugar.
    if let Sexp::Symbol(name, _) = first {
        // The defsite lane seam runs before every sugar: a marker
        // spelling embeds the `,` mark no source atom can carry, so a
        // marker head is fabricated display data from a published
        // expansion — it takes the shared typed refusal, never the dot
        // faces and never a trusted-binding lookup.
        if crate::hygiene::is_defsite_spelling(name) {
            return Err(crate::hygiene::defsite_capture_conflict(name).with_opt_span(span));
        }
        if crate::macros::dot_head_member(name).is_some() {
            let bound = env
                .get_fn_checked(name)?
                .or_else(|| {
                    // ADR-098 决定 3: a module body never reaches the
                    // requiring scope's private bindings through the
                    // engine root.
                    if env.in_module_scope() {
                        return None;
                    }
                    engine
                        .env()
                        .get_fn_checked_gated(name, env.prelude_hides_from(name))
                        .ok()
                        .flatten()
                })
                .is_some();
            if !bound {
                let Some(rewritten) = crate::macros::dot_head_rewrite(name, list, span) else {
                    return Err(EvalError::invalid_form(format!(
                        "({name} …) needs a target: ({name} obj args…)"
                    ))
                    .with_opt_span(span));
                };
                return eval_inner(&rewritten, env, tail, engine);
            }
        } else if crate::macros::dot_chain_segments(name).is_some() {
            // ADR-087 D6: the a.b.c head chain — (a.b.c x y) reads as
            // (. a b (c x y)): the receiver chain evaluates once and the
            // last member stays a method call with its this binding. An
            // explicit function binding of the full name shadows the
            // chain; a slashed name keeps the module-qualified face; a
            // VALUE binding of the full name keeps the D1 typed head
            // refusal (the chain never supplies a callee).
            let bound = env
                .get_fn_checked(name)?
                .or_else(|| {
                    // ADR-098 决定 3: a module body never reaches the
                    // requiring scope's private bindings through the
                    // engine root.
                    if env.in_module_scope() {
                        return None;
                    }
                    engine
                        .env()
                        .get_fn_checked_gated(name, env.prelude_hides_from(name))
                        .ok()
                        .flatten()
                })
                .is_some();
            if !bound {
                let valued = env.get_checked(name)?.is_some()
                    || (!env.in_module_scope() && engine.env().get_checked(name)?.is_some())
                    || crate::special::module_forms::resolve_qualified_in(engine, env, name)
                        .is_some();
                if !valued {
                    if let Some(rewritten) = crate::macros::dot_chain_head_rewrite(name, list, span)
                    {
                        return eval_inner(&rewritten, env, tail, engine);
                    }
                }
            }
        }
    }
    let needs_forms = match first {
        Sexp::Symbol(name, _) => {
            crate::special::is_special_form_name(name)
                || crate::special::internal_primitive_handler(name).is_some()
                || name == "reexport"
        }
        _ => false,
    };
    if needs_forms {
        let args: Vec<Sexp> = list.iter().skip(1).cloned().collect();
        if let Sexp::Symbol(name, _) = first {
            // ADR-080: the documentation attached to this form, read
            // through the reader's attachment rules. Only the def family
            // lifts a doc onto a value, so the lookup stays off the hot
            // path for every other special form.
            let doc = form_doc(name, span, engine);
            // The definition site of a `def` form: the anchor the query
            // face uses to find the definition in the source text. A
            // macro-expanded definition (`defun` → `(def (function
            // name) …)`) carries no span of its own, so this is the
            // only way back to the `defun` form's own position.
            let _def_site = (name == "def").then(|| crate::special::bindings::push_def_site(span));
            if let Some(result) = eval_special_form(name, &args, &doc, env, tail, engine)? {
                return Ok(result);
            }
        }
        let func_val = eval_head(first, env, engine)?;
        if let Value::Macro(m) = &func_val {
            return eval_macro(m, first, &args, span, env, tail, engine);
        }
        let evaled_args = eval_arguments(&args, env, engine)?;
        return call_with_report(func_val, evaled_args, first, tail, engine);
    }
    let func_val = eval_head(first, env, engine)?;
    if let Value::Macro(m) = &func_val {
        let args: Vec<Sexp> = list.iter().skip(1).cloned().collect();
        return eval_macro(m, first, &args, span, env, tail, engine);
    }
    let mut evaled_args = Vec::new();
    for item in list.iter().skip(1) {
        evaled_args.push(eval_inner(item, env, false, engine)?.into_value());
        // ADR-066: each operand position consumes a single value — seal.
        crate::mvalues::clear();
    }
    call_with_report(func_val, evaled_args, first, tail, engine)
}

/// The documentation attached to the form at `span` (ADR-080).
///
/// The reader owns the attachment rules: a `;;` block written
/// immediately above the form is the form's documentation. Only the def
/// family reads it — every other special form pays nothing.
fn form_doc(name: &str, span: Option<Span>, engine: &dyn EvalEngine) -> Option<crate::doc::Doc> {
    if !crate::doc::lifts_doc(name) {
        return None;
    }
    if name == "module" {
        // A module's documentation is the file header block when the
        // module form carries none of its own.
        return crate::reader::doc::attached_module(engine, span);
    }
    crate::reader::doc::attached(engine, span)
}

/// Report the call (when somebody is watching) and hand it to `finish_call`.
fn call_with_report(
    func_val: Value,
    evaled_args: Vec<Value>,
    first: &Sexp,
    tail: bool,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    let observation = engine.observation();
    if observation.is_active() {
        let name = match first {
            Sexp::Symbol(name, _) => name.clone(),
            other => other.to_string(),
        };
        observation.report(crate::observer::EventKind::Call, || name, first.span());
    }
    if observation.teaching_active() {
        // Compiled callees are reported by the VM at its own call
        // instruction, which knows the callee's compiled name; the
        // interpreted side reports everything else here, keyed by the
        // call-site symbol. Arguments render under the teaching caps
        // and only after the activity check.
        let compiled = matches!(&func_val, Value::Function(f) if f.compiled.is_some());
        if !compiled {
            let name = match first {
                Sexp::Symbol(name, _) => name.clone(),
                other => other.to_string(),
            };
            let mut truncated = false;
            let args: Vec<String> = evaled_args
                .iter()
                .take(TEACH_MAX_ARGS)
                .map(|arg| teach_render(arg, 0, &mut truncated))
                .collect();
            let truncated = truncated || evaled_args.len() > TEACH_MAX_ARGS;
            let (line, col, module) = match first.span() {
                Some(span) => (
                    span.line,
                    span.col,
                    engine.source_map().source_name(span.source_id),
                ),
                None => (0, 0, String::from("<unknown>")),
            };
            observation.report_teaching_call(&mut TeachingCall {
                sequence: 0,
                name,
                module,
                line,
                col,
                depth: observation.depth_reached() as usize,
                tail,
                args,
                truncated,
            });
        }
    }
    finish_call(func_val, evaled_args, tail, engine)
}

fn eval_vector(
    items: &Vector<Sexp>,
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    let mut values = Vector::new();
    for item in items {
        values.push_back(eval_inner(item, env, false, engine)?.into_value());
    }
    Ok(TailResult::Value(Value::Vector(Arc::new(values))))
}

fn eval_set(
    items: &Vector<Sexp>,
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    let mut values = Vec::with_capacity(items.len());
    for item in items {
        values.push(eval_inner(item, env, false, engine)?.into_value());
    }
    Ok(TailResult::Value(Value::set(values)))
}

fn eval_map(
    items: &Vector<(Sexp, Sexp)>,
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    let mut values = im::HashMap::new();
    for (key, value) in items {
        let key = eval_inner(key, env, false, engine)?.into_value();
        let value = eval_inner(value, env, false, engine)?.into_value();
        values.insert(key, value);
    }
    Ok(TailResult::Value(Value::Map(std::sync::Arc::new(values))))
}

fn eval_arguments(
    items: &[Sexp],
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Result<Vec<Value>, EvalError> {
    let mut values = Vec::new();
    for item in items {
        values.push(eval_inner(item, env, false, engine)?.into_value());
        // ADR-066: each operand position consumes a single value — seal.
        crate::mvalues::clear();
    }
    Ok(values)
}

fn attach_macro_span(
    expanded: Sexp,
    first: &Sexp,
    orig_args: &[Sexp],
    call_span: Option<Span>,
) -> Sexp {
    match expanded {
        Sexp::List(mut items, sp) => {
            let is_direct_wrapper =
                if let (Some(Sexp::Symbol(exp_head, _)), Sexp::Symbol(orig_head, _)) =
                    (items.front(), first)
                {
                    let direct_pct = (exp_head.starts_with('%')
                        && &exp_head[1..] == orig_head.as_str())
                        || matches!(
                            (exp_head.as_str(), orig_head.as_str()),
                            ("%define-layer", "deflayer")
                                | ("%with-layer-frame", "with-layers")
                                | ("%without-layer-frame", "without-layers")
                                | ("%define-assembly", "defassembly")
                        );
                    let direct = direct_pct
                        || (exp_head == "def"
                            && matches!(orig_head.as_str(), "defparameter" | "defun"));
                    if direct_pct && items.len() == orig_args.len() + 1 {
                        let head = items[0].clone();
                        let mut preserved = Vec::with_capacity(items.len());
                        preserved.push(head);
                        preserved.extend_from_slice(orig_args);
                        items = preserved.into();
                    }
                    direct
                } else {
                    false
                };
            Sexp::List(
                items,
                if is_direct_wrapper {
                    sp.or(call_span)
                } else {
                    sp
                },
            )
        }
        other => other,
    }
}

thread_local! {
    static MACRO_EXPANSION_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

struct MacroExpansionGuard;

impl MacroExpansionGuard {
    fn enter(call_span: Option<Span>) -> Result<Self, EvalError> {
        let next = MACRO_EXPANSION_DEPTH.with(|d| {
            let cur = d.get();
            if cur >= macros::MAX_MACRO_EXPANSIONS {
                None
            } else {
                d.set(cur + 1);
                Some(cur + 1)
            }
        });
        if next.is_none() {
            return Err(EvalError::macro_error(format!(
                "macro expansion limit exceeded ({})",
                macros::MAX_MACRO_EXPANSIONS
            ))
            .with_opt_span(call_span));
        }
        Ok(MacroExpansionGuard)
    }
}

impl Drop for MacroExpansionGuard {
    fn drop(&mut self) {
        MACRO_EXPANSION_DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
    }
}

fn eval_macro(
    mac: &crate::value::Macro,
    first: &Sexp,
    args: &[Sexp],
    call_span: Option<Span>,
    env: &Gc<Env>,
    tail: bool,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    let _guard = MacroExpansionGuard::enter(call_span)?;
    let observation = engine.observation();
    if observation.is_active() {
        let name = mac.name.clone();
        observation.report(
            crate::observer::EventKind::MacroExpansion,
            || name,
            first.span(),
        );
    }
    let _zos_doc_guard =
        crate::special::zos_forms::push_pending_zos_docs(first, args, call_span, engine);
    if let Sexp::Symbol(name, _) = first {
        if let Some(expanded) = macros::try_expand_by_name_at(name, args, call_span, env, engine)? {
            let expanded = attach_macro_span(expanded, first, args, call_span);
            return eval_inner(&expanded, env, tail, engine);
        }
    }
    let expanded = macros::apply_macro_at(mac, args, call_span, env, engine)?;
    let expanded = attach_macro_span(expanded, first, args, call_span);
    eval_inner(&expanded, env, tail, engine)
}

pub(crate) fn finish_call(
    function: Value,
    args: Vec<Value>,
    tail: bool,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    // Native calls finish here and retain their source span. Only Zio
    // functions need trampoline re-entry.
    if tail && matches!(function, Value::Function(_)) {
        let observation = engine.observation();
        if observation.is_active() {
            observation.report(
                crate::observer::EventKind::TailCall,
                || "function".to_string(),
                None,
            );
        }
        return Ok(TailResult::TailCall(function, args));
    }
    let mut result = apply(function, args, engine)?;
    loop {
        match result {
            TailResult::Value(_) => {
                let observation = engine.observation();
                if observation.is_active() {
                    let kind = match &result {
                        TailResult::Value(v) => v.value_type().to_string(),
                        _ => String::from("value"),
                    };
                    observation.report(crate::observer::EventKind::Return, || kind, None);
                }
                return Ok(result);
            }
            TailResult::TailCall(function, args) => result = apply(function, args, engine)?,
            TailResult::Recur(_) => return Err(EvalError::custom("unexpected recur")),
        }
    }
}
/// Apply a function value to arguments.
/// Handles GF dispatch for ZOS generic functions.
pub fn apply(
    func: Value,
    args: Vec<Value>,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    // ADR-050 §3: call entry clears the values register (the callee's own
    // `values` delivery re-sets it; call/apply callers read after).
    crate::mvalues::clear();
    match func {
        Value::Function(f) => {
            if f.compiled.is_some() {
                return crate::bytecode::invoke_function(&f, args, engine).map(TailResult::Value);
            }
            // One unit per interpreted call frame: this is the only
            // arm whose nesting grows the host stack (the VM keeps its
            // frames on the heap). A tail loop hops through here
            // without nesting, so its depth hovers near one; genuine
            // recursion climbs to the host's ceiling and is refused
            // with a structured error instead of a stack abort. The
            // segment grower keeps those frames off the thread's
            // initial stack, so the depth ceiling — not the OS stack
            // limit — is the binding constraint. wasm32 and ESP-IDF
            // have no segment machinery; their hosts bound depth
            // explicitly. Expression nesting is bounded by the
            // reader's nesting ceiling, so the grower is not needed
            // per evaluated node.
            let observation = engine.observation();
            let _depth = match observation.enter_depth() {
                Ok(guard) => guard,
                Err(()) => {
                    return Err(EvalError::stack_depth_exhausted(
                        observation.depth_reached(),
                        observation.depth_ceiling(),
                    ));
                }
            };
            #[cfg(not(any(target_arch = "wasm32", target_os = "espidf")))]
            return stacker::maybe_grow(EVAL_RED_ZONE, EVAL_STACK_SEGMENT, || {
                let env = if f.rest_param.is_some() {
                    Env::bind_variadic(&f.env, &f.params, &f.rest_param, &args)?
                } else {
                    Env::bind(&f.env, &f.params, &args)?
                };
                engine.eval_expr(&f.body, &env, true)
            });
            #[cfg(any(target_arch = "wasm32", target_os = "espidf"))]
            {
                let env = if f.rest_param.is_some() {
                    Env::bind_variadic(&f.env, &f.params, &f.rest_param, &args)?
                } else {
                    Env::bind(&f.env, &f.params, &args)?
                };
                engine.eval_expr(&f.body, &env, true)
            }
        }
        Value::NativeFunction(nf) => {
            // ADR-065 / ADR-079 §9.1: the native-function callback face
            // is the rs host's cross-host boundary — the dynamic range
            // of this call is a barrier domain (gate 1 marks a capture
            // inside it; gate 2 refuses an out-of-domain re-entry).
            let _barrier = crate::barrier::enter(crate::barrier::Boundary::HostCallback);
            let result = match nf.call(&args, engine) {
                Ok(result) => result,
                Err(EvalError::PerformRequest(request)) if request.root_consult => {
                    // ADR-091 §3.1: this request is the root IO consult's
                    // OWN synthetic thunk, not a host callback. Its
                    // `root_consult` bit is set only by the VM dispatch's
                    // consult fallback; no user or host value can mint it.
                    // Propagate the request unchanged so the nearest VM
                    // call site routes it through `dispatch_perform` — the
                    // ONE place that consumes the trusted bit and marks
                    // the freshly installed consult prompt. Refusing here
                    // with the S1 boundary loses that mark on the
                    // `(call thunk)` route and the real bridge fails.
                    return Err(EvalError::PerformRequest(request));
                }
                Err(EvalError::PerformRequest(request)) => {
                    // ADR-088 §2: an abortive `error` delivery (an
                    // instance of the kernel Error root through `error`)
                    // has NO handle exit to reach — its unmatched outcome
                    // IS the typed propagation. Mirror the VM dispatch's
                    // no-selection branch exactly: the ORIGINAL instance
                    // propagates outward as the typed error, so a class
                    // catch binds it eq?-identical on every face.
                    if matches!(request.mode, crate::error::DeliveryMode::Error) {
                        return Err(EvalError::Condition {
                            condition: Box::new(request.op),
                            span: request.span,
                        });
                    }
                    // S2 普通函数化 (方案 A #622): a perform through the
                    // function slot reached a native HOF callback face
                    // (map/reduce/sort, a wind thunk) — that callback
                    // runs in a nested run_loop whose frame chain cannot
                    // reach the handle exit. The typed ADR-043 S1
                    // boundary, identical to the instruction face's
                    // refusal there. S6b (map/reduce 迁 core.zio 字节码)
                    // lifts the map/reduce instance of this boundary.
                    return Err(EvalError::invalid_form(
                        "perform requires the instruction VM (ADR-043); the AST evaluator is stage-0 mechanism only",
                    ));
                }
                Err(error) => return Err(error),
            };
            Ok(TailResult::Value(result))
        }
        // Continuations only resume on the instruction VM (WP-06): the AST
        // evaluator has no frame chain to reinstate, so it rejects with a
        // typed error instead of faking a second semantic surface.
        Value::Continuation(_) => Err(EvalError::invalid_form(
            "continuation invoked outside the instruction VM that captured it (ADR-021)",
        )),
        // ZOS heap objects delegate callability to the ZOS layer's apply
        // protocol — the eval loop stays ignorant of GF dispatch semantics.
        Value::Object(ref o) => {
            return match crate::zos::apply::try_apply(o.inner(), args, engine) {
                Some(result) => result,
                None => Err(EvalError::not_a_function(other_display(&func))),
            };
        }
        _ => Err(EvalError::not_a_function(other_display(&func))),
    }
}

/// Display a value for error messages (non-panicking).
fn other_display(v: &Value) -> String {
    match v {
        Value::Nil => "nil".into(),
        Value::Integer(i) => format!("integer {i}"),
        Value::Float(f) => format!("float {f}"),
        Value::String(s) => format!("string {s:?}"),
        Value::Function(_) => "#<function>".into(),
        Value::NativeFunction(nf) => format!("#<native {}>", nf.name()),
        Value::Macro(m) => format!("#<macro {}>", m.name),
        Value::Object(o) => format!("#<{}>", o.header().class.name),
        other => format!("{other}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builtins;
    use crate::env::Env;
    use im::vector;

    use crate::reader::reader::read as test_read;

    fn make_ctx() -> EvalContext {
        let env = Gc::new(Env::new(None));
        builtins::setup_env(&env);
        let ctx = EvalContext::new(env);
        crate::prelude_artifact::install(&ctx).expect("install prelude");
        ctx
    }

    /// A full language context: the real `bootstrap::language_context`
    /// assembly, whose BASE env carries the stdlib source and the compiled
    /// `map`/`reduce`/`mapcar` artifact (ADR-087 S6b). `make_ctx` installs
    /// only the builtins, so a stdlib-level test written against it sees
    /// neither `filter`/`defstruct` nor the higher-order traversals.
    fn language_ctx() -> EvalContext {
        crate::bootstrap::language_context(crate::bootstrap::ModuleRoots::empty())
            .expect("language context")
    }

    fn run(program: &str) -> Result<Value, EvalError> {
        let ctx = make_ctx();
        let sexp = test_read(program).map_err(|e| EvalError::custom(e.to_string()))?;
        eval_in_context(&sexp, &ctx)
    }

    #[test]
    fn test_self_evaluating() {
        assert_eq!(run("nil").unwrap(), Value::Nil);
        assert_eq!(run("true").unwrap(), Value::Boolean(true));
        assert_eq!(run("42").unwrap(), Value::Integer(42));
        assert_eq!(run("3.5").unwrap(), Value::Float(3.5));
    }

    #[test]
    fn test_arithmetic() {
        assert_eq!(run("(+ 1 2 3)").unwrap(), Value::Integer(6));
        assert_eq!(run("(- 10 3)").unwrap(), Value::Integer(7));
        assert_eq!(run("(* 2 3 4)").unwrap(), Value::Integer(24));
        assert_eq!(run("(/ 10 2)").unwrap(), Value::Integer(5));
    }

    #[test]
    fn test_quote() {
        assert_eq!(run("(quote 42)").unwrap(), Value::Integer(42));
        assert_eq!(
            run("(quote (1 2 3))").unwrap(),
            Value::from_spine(Arc::new(vector![
                Value::Integer(1),
                Value::Integer(2),
                Value::Integer(3)
            ]))
        );
    }

    #[test]
    fn test_quote_reader() {
        assert_eq!(run("'42").unwrap(), Value::Integer(42));
    }

    #[test]
    fn test_def_and_lookup() {
        let ctx = make_ctx();
        let sexp = test_read("(def x 42)").unwrap();
        assert_eq!(eval_in_context(&sexp, &ctx).unwrap(), Value::Integer(42));
        assert_eq!(ctx.env.get("x"), Some(Value::Integer(42)));
    }

    #[test]
    fn test_if() {
        assert_eq!(run("(if true 1 2)").unwrap(), Value::Integer(1));
        assert_eq!(run("(if false 1 2)").unwrap(), Value::Integer(2));
        assert_eq!(run("(if nil 1 2)").unwrap(), Value::Integer(2));
        assert_eq!(run("(if false 1)").unwrap(), Value::Nil);
    }

    #[test]
    fn test_do() {
        assert_eq!(run("(do 1 2 3)").unwrap(), Value::Integer(3));
    }

    #[test]
    fn test_fn_apply() {
        assert_eq!(run("((fn (x) (+ x 1)) 41)").unwrap(), Value::Integer(42));
    }

    #[test]
    fn test_closure() {
        let ctx = make_ctx();
        let s = test_read("(defun make-adder (x) (fn (y) (+ x y)))").unwrap();
        eval_in_context(&s, &ctx).unwrap();
        let s = test_read("(def add10 (call (function make-adder) 10))").unwrap();
        eval_in_context(&s, &ctx).unwrap();
        let s = test_read("(call add10 5)").unwrap();
        assert_eq!(eval_in_context(&s, &ctx).unwrap(), Value::Integer(15));
    }

    #[test]
    fn test_recursion() {
        let ctx = make_ctx();
        let program = r#"
            (defun fib (n)
                (if (< n 2)
                    n
                    (+ (fib (- n 1)) (fib (- n 2)))))
        "#;
        let s = test_read(program).unwrap();
        eval_in_context(&s, &ctx).unwrap();
        let s = test_read("(fib 10)").unwrap();
        assert_eq!(eval_in_context(&s, &ctx).unwrap(), Value::Integer(55));
    }

    #[test]
    fn test_defun() {
        let ctx = make_ctx();
        let s = test_read("(defun add (a b) (+ a b))").unwrap();
        eval_in_context(&s, &ctx).unwrap();
        let s = test_read("(add 3 4)").unwrap();
        assert_eq!(eval_in_context(&s, &ctx).unwrap(), Value::Integer(7));
    }

    #[test]
    fn test_let() {
        assert_eq!(
            run("(let ((x 10) (y 20)) (+ x y))").unwrap(),
            Value::Integer(30)
        );
    }

    #[test]
    fn test_let_star() {
        assert_eq!(
            run("(let* ((x 1) (y (+ x 1))) y)").unwrap(),
            Value::Integer(2)
        );
    }

    #[test]
    fn test_loop_recur() {
        assert_eq!(
            run("(loop ((i 0) (acc 0)) (if (< i 5) (recur (+ i 1) (+ acc i)) acc))").unwrap(),
            Value::Integer(10)
        );
    }

    #[test]
    fn test_macro() {
        let ctx = make_ctx();
        let s = test_read("(defmacro unless (test body) (list 'if test nil body))").unwrap();
        eval_in_context(&s, &ctx).unwrap();
        let s = test_read("(unless false 42)").unwrap();
        assert_eq!(eval_in_context(&s, &ctx).unwrap(), Value::Integer(42));
    }

    #[test]
    fn test_macroexpand_1() {
        let ctx = make_ctx();
        // Define a macro
        let s = test_read("(defmacro unless (test body) (list 'if test nil body))").unwrap();
        eval_in_context(&s, &ctx).unwrap();
        // macroexpand-1 the quoted form
        let s = test_read("(macroexpand-1 '(unless false 42))").unwrap();
        let result = eval_in_context(&s, &ctx).unwrap();
        // (unless false 42) expands to (if false nil 42)
        // nil and false are runtime values, not symbols
        assert_eq!(
            result,
            Value::from_spine(Arc::new(vector![
                Value::Symbol("if".into()),
                Value::Boolean(false),
                Value::Nil,
                Value::Integer(42)
            ]))
        );
    }

    #[test]
    fn test_macroexpand_non_macro() {
        let ctx = make_ctx();
        // macroexpand-1 on a non-macro form returns the form unchanged
        let s = test_read("(macroexpand-1 '(+ 1 2))").unwrap();
        let result = eval_in_context(&s, &ctx).unwrap();
        assert_eq!(
            result,
            Value::from_spine(Arc::new(vector![
                Value::Symbol("+".into()),
                Value::Integer(1),
                Value::Integer(2)
            ]))
        );
    }

    #[test]
    fn test_variadic_fn() {
        // `reduce` is the compiled higher-order artifact installed by the
        // language bootstrap, not a builtin `make_ctx` carries.
        let ctx = language_ctx();
        let s = test_read("(defun sum (&rest nums) (reduce (function +) 0 nums))").unwrap();
        eval_in_context(&s, &ctx).unwrap();
        let s = test_read("(sum 1 2 3 4)").unwrap();
        assert_eq!(eval_in_context(&s, &ctx).unwrap(), Value::Integer(10));
    }

    #[test]
    fn test_type_predicates() {
        assert_eq!(run("(nil? nil)").unwrap(), Value::Boolean(true));
        assert_eq!(run("(nil? 42)").unwrap(), Value::Boolean(false));
        assert_eq!(run("(number? 42)").unwrap(), Value::Boolean(true));
        assert_eq!(run("(string? \"hello\")").unwrap(), Value::Boolean(true));
        assert_eq!(run("(fn? (function +))").unwrap(), Value::Boolean(true));
        assert_eq!(run("(list? (list 1 2))").unwrap(), Value::Boolean(true));
    }

    #[test]
    fn test_map_filter_reduce() {
        // `filter` (via the stdlib source) and `map`/`reduce` (via the
        // compiled artifact) live in the language bootstrap's base env.
        let ctx = language_ctx();
        assert_eq!(
            eval_in_context(&test_read("(map (fn (x) (* x 2)) [1 2 3])").unwrap(), &ctx).unwrap(),
            Value::Vector(Arc::new(vector![
                Value::Integer(2),
                Value::Integer(4),
                Value::Integer(6)
            ]))
        );
        assert_eq!(
            eval_in_context(
                &test_read("(filter (fn (x) (< x 3)) [1 2 3 4])").unwrap(),
                &ctx
            )
            .unwrap(),
            Value::Vector(Arc::new(vector![Value::Integer(1), Value::Integer(2)]))
        );
        assert_eq!(
            eval_in_context(
                &test_read("(reduce (function +) 0 [1 2 3 4])").unwrap(),
                &ctx
            )
            .unwrap(),
            Value::Integer(10)
        );
    }

    #[test]
    fn test_cons_car_cdr() {
        assert_eq!(
            run("(cons 1 (list 2 3))").unwrap(),
            Value::from_spine(Arc::new(vector![
                Value::Integer(1),
                Value::Integer(2),
                Value::Integer(3)
            ]))
        );
        assert_eq!(run("(car (list 1 2 3))").unwrap(), Value::Integer(1));
        assert_eq!(
            run("(cdr (list 1 2 3))").unwrap(),
            Value::from_spine(Arc::new(vector![Value::Integer(2), Value::Integer(3)]))
        );
    }

    #[test]
    fn test_eval_context_construction() {
        let _ctx = make_ctx();
    }

    #[test]
    fn test_new_builtins() {
        let ctx = make_ctx();
        let stdlib = include_str!("../assets/std/core.zio");
        let stdlib = test_read(&format!("(do\n{stdlib}\n)")).unwrap();
        eval_in_context(&stdlib, &ctx).unwrap();
        // apply
        assert_eq!(
            run("(apply (function +) (list 1 2 3))").unwrap(),
            Value::Integer(6)
        );
        assert_eq!(
            run("(apply (function list) (list 1 2 3))").unwrap(),
            Value::from_spine(Arc::new(vector![
                Value::Integer(1),
                Value::Integer(2),
                Value::Integer(3)
            ]))
        );

        // get
        assert_eq!(run("(get (list 10 20 30) 1)").unwrap(), Value::Integer(20));
        assert_eq!(run("(get [1 2 3] 2)").unwrap(), Value::Integer(3));

        // count
        assert_eq!(run("(count (list 1 2 3))").unwrap(), Value::Integer(3));
        assert_eq!(run("(count \"hello\")").unwrap(), Value::Integer(5));

        // type
        assert_eq!(run("(type 42)").unwrap(), Value::Keyword("integer".into()));
        assert_eq!(
            run("(type \"hello\")").unwrap(),
            Value::Keyword("string".into())
        );
        assert_eq!(
            run("(type true)").unwrap(),
            Value::Keyword("boolean".into())
        );
        assert_eq!(run("(type nil)").unwrap(), Value::Keyword("nil".into()));
        assert_eq!(
            run("(type (fn (x) x))").unwrap(),
            Value::Keyword("fn".into())
        );

        // mod
        assert_eq!(run("(mod 10 3)").unwrap(), Value::Integer(1));
        assert_eq!(run("(mod 7 2)").unwrap(), Value::Integer(1));
        assert_eq!(run("(mod 4 2)").unwrap(), Value::Integer(0));

        // String operations
        assert_eq!(
            run("(str-trim \"  hello  \")").unwrap(),
            Value::String("hello".into())
        );
        assert_eq!(
            eval_in_context(
                &test_read("(str-join \", \" [\"a\" \"b\" \"c\"])").unwrap(),
                &ctx,
            )
            .unwrap(),
            Value::String("a, b, c".into())
        );
        assert_eq!(
            run("(str-split \",\" \"a,b,c\")").unwrap(),
            Value::Vector(Arc::new(vector![
                Value::String("a".into()),
                Value::String("b".into()),
                Value::String("c".into()),
            ]))
        );
        assert_eq!(
            run("(str-contains? \"hello world\" \"world\")").unwrap(),
            Value::Boolean(true)
        );
        assert_eq!(
            run("(str-contains? \"hello world\" \"xyz\")").unwrap(),
            Value::Boolean(false)
        );
        assert_eq!(
            run("(str-starts-with? \"hello\" \"hel\")").unwrap(),
            Value::Boolean(true)
        );
        assert_eq!(
            run("(str-starts-with? \"hello\" \"xyz\")").unwrap(),
            Value::Boolean(false)
        );
        assert_eq!(
            run("(str-ends-with? \"hello\" \"llo\")").unwrap(),
            Value::Boolean(true)
        );
        assert_eq!(
            run("(str-ends-with? \"hello\" \"xyz\")").unwrap(),
            Value::Boolean(false)
        );

        // range
        assert_eq!(
            run("(range 5)").unwrap(),
            Value::Vector(Arc::new(vector![
                Value::Integer(0),
                Value::Integer(1),
                Value::Integer(2),
                Value::Integer(3),
                Value::Integer(4),
            ]))
        );
        assert_eq!(
            run("(range 2 5)").unwrap(),
            Value::Vector(Arc::new(vector![
                Value::Integer(2),
                Value::Integer(3),
                Value::Integer(4),
            ]))
        );

        // sort (pure Zio in assets/std/hof.zio, Cut 33)
        assert_eq!(
            eval_in_context(
                &test_read("(sort (function <) [3 1 2])").unwrap(),
                &language_ctx()
            )
            .unwrap(),
            Value::Vector(Arc::new(vector![
                Value::Integer(1),
                Value::Integer(2),
                Value::Integer(3),
            ]))
        );
    }

    #[test]
    fn test_error_span_display() {
        // Verify that EvalError Display includes span info when available.
        // This tests the with_opt_span mechanism.
        use crate::span::{BytePos, SourceId, Span};
        let span = Span {
            source_id: SourceId::NONE,
            start: BytePos(5),
            end: BytePos(8),
            line: 1,
            col: 6,
        };
        let err = EvalError::symbol_not_found("foo").with_opt_span(Some(span));
        let msg = err.to_string();
        assert!(msg.contains("symbol not found: foo"), "msg: {msg}");
        assert!(
            msg.contains("at line 1, col 6"),
            "msg should contain position, got: {msg}"
        );
    }
    #[test]
    fn test_tco_mutual_recursion() {
        // Tail-call optimization for mutual recursion.
        // Without TCO, (even? 100000) overflows the Rust stack.
        let ctx = make_ctx();
        // Builtins don't include zero?/dec, so define them inline.
        let s = test_read("(defun zero? (n) (= n 0))").unwrap();
        eval_in_context(&s, &ctx).unwrap();
        let s = test_read("(defun dec (n) (- n 1))").unwrap();
        eval_in_context(&s, &ctx).unwrap();
        let s = test_read("(defun even? (n) (if (zero? n) true (odd? (dec n))))").unwrap();
        eval_in_context(&s, &ctx).unwrap();
        let s = test_read("(defun odd? (n) (if (zero? n) false (even? (dec n))))").unwrap();
        eval_in_context(&s, &ctx).unwrap();
        let s = test_read("(even? 100000)").unwrap();
        let result = eval_in_context(&s, &ctx).unwrap();
        assert_eq!(result.to_string(), "true");
        let s = test_read("(odd? 100001)").unwrap();
        let result = eval_in_context(&s, &ctx).unwrap();
        assert_eq!(result.to_string(), "true");
    }

    #[test]
    fn test_defstruct() {
        // defstruct creates constructor + accessors via the stdlib macro,
        // whose expansion calls the compiled `map` traversal — both come
        // from the language bootstrap's base env.
        let ctx = language_ctx();

        // Define a struct and use it
        let s = test_read("(defstruct point [x y])").unwrap();
        eval_in_context(&s, &ctx).unwrap();
        let s = test_read("(def p (point 10 20))").unwrap();
        eval_in_context(&s, &ctx).unwrap();

        let s = test_read("(point-x p)").unwrap();
        let result = eval_in_context(&s, &ctx).unwrap();
        assert_eq!(result, Value::Integer(10), "point-x should be 10");

        let s = test_read("(point-y p)").unwrap();
        let result = eval_in_context(&s, &ctx).unwrap();
        assert_eq!(result, Value::Integer(20), "point-y should be 20");

        // Verify it's a map
        let s = test_read("(map? p)").unwrap();
        let result = eval_in_context(&s, &ctx).unwrap();
        assert_eq!(result, Value::Boolean(true), "struct should be a map");
    }

    #[test]
    fn test_stdlib_nth_and_last_use_function_tail_calls() {
        let ctx = make_ctx();
        let stdlib = include_str!("../assets/std/core.zio");
        let stdlib = test_read(&format!("(do\n{stdlib}\n)")).unwrap();
        eval_in_context(&stdlib, &ctx).unwrap();

        for (input, expected) in [
            ("(apply #'+ [10 20])", Value::Integer(30)),
            ("(nth (list 10 20 30) 1)", Value::Integer(20)),
            ("(last (list 10 20 30))", Value::Integer(30)),
            ("(nth (list 10 20 30) 99 nil)", Value::Nil),
        ] {
            let expression = test_read(input).unwrap();
            assert_eq!(eval_in_context(&expression, &ctx).unwrap(), expected);
        }
    }

    #[test]
    fn test_macro_example_generates_variadic_logger_functions() {
        let ctx = make_ctx();
        let stdlib = include_str!("../assets/std/core.zio");
        let stdlib = test_read(&format!("(do\n{stdlib}\n)")).unwrap();
        eval_in_context(&stdlib, &ctx).unwrap();

        let example = include_str!("../assets/tests/macros.zio");
        let example = test_read(&format!("(do\n{example}\n)")).unwrap();

        assert_eq!(eval_in_context(&example, &ctx).unwrap(), Value::Nil);
    }

    #[test]
    fn test_syntax_rules_macro() {
        let ctx = make_ctx();

        // (unless test body) → (if test nil body)
        let s = test_read(
            "(defmacro unless
          (syntax-rules ()
            ((_ test body) (if test nil body))))",
        )
        .unwrap();
        eval_in_context(&s, &ctx).unwrap();

        let s = test_read("(unless false 42)").unwrap();
        let result = eval_in_context(&s, &ctx).unwrap();
        assert_eq!(result, Value::Integer(42));

        let s = test_read("(unless true 42)").unwrap();
        let result = eval_in_context(&s, &ctx).unwrap();
        assert_eq!(result, Value::Nil);

        // Macro with literal symbol matching
        // (define name value) → (def name value)
        let s = test_read(
            "(defmacro define
          (syntax-rules ()
            ((_ name value) (def name value))))",
        )
        .unwrap();
        eval_in_context(&s, &ctx).unwrap();

        let s = test_read("(define x 42)").unwrap();
        let result = eval_in_context(&s, &ctx).unwrap();
        assert_eq!(result, Value::Integer(42));

        let s = test_read("x").unwrap();
        let result = eval_in_context(&s, &ctx).unwrap();
        assert_eq!(result, Value::Integer(42));
    }

    #[test]
    fn test_zos_defclass_and_make_instance() {
        let ctx = make_ctx();

        // Define a class
        let s = test_read(
            "(defclass point nil ((x :initarg :x :accessor point-x)
                                                (y :initarg :y :accessor point-y)))",
        )
        .unwrap();
        eval_in_context(&s, &ctx).unwrap();

        // Create an instance
        let s = test_read("(def p (make-instance point :x 10 :y 20))").unwrap();
        eval_in_context(&s, &ctx).unwrap();

        let s = test_read("(slot-value p :x)").unwrap();
        let result = eval_in_context(&s, &ctx).unwrap();
        assert_eq!(result, Value::Integer(10), "slot-value :x should be 10");

        let s = test_read("(slot-value p :y)").unwrap();
        let result = eval_in_context(&s, &ctx).unwrap();
        assert_eq!(result, Value::Integer(20), "slot-value :y should be 20");
    }

    #[test]
    fn test_zos_generic_function() {
        // Test defgeneric, defmethod, and dispatch
        let ctx = make_ctx();

        // Define classes
        let s = test_read("(defclass shape nil ())").unwrap();
        eval_in_context(&s, &ctx).unwrap();
        let s = test_read("(defclass circle shape ())").unwrap();
        eval_in_context(&s, &ctx).unwrap();

        // Define GF and methods
        let s = test_read("(defgeneric draw (x))").unwrap();
        eval_in_context(&s, &ctx).unwrap();
        let s = test_read("(defmethod draw ((x shape)) (str \"Drawing a shape\"))").unwrap();
        eval_in_context(&s, &ctx).unwrap();
        let s = test_read("(defmethod draw ((x circle)) (str \"Drawing a circle\"))").unwrap();
        eval_in_context(&s, &ctx).unwrap();

        // Test dispatch
        let s = test_read("(draw (make-instance shape))").unwrap();
        let result = eval_in_context(&s, &ctx).unwrap();
        assert!(
            result.to_string().contains("shape"),
            "shape method should be called, got: {result}"
        );

        let s = test_read("(draw (make-instance circle))").unwrap();
        let result = eval_in_context(&s, &ctx).unwrap();
        assert!(
            result.to_string().contains("circle"),
            "circle method should be called, got: {result}"
        );
    }

    #[test]
    fn test_zos_method_combination() {
        // Test :around and call-next-method
        let ctx = make_ctx();

        let s = test_read("(defclass thing nil ())").unwrap();
        eval_in_context(&s, &ctx).unwrap();
        let s = test_read("(defgeneric process (x))").unwrap();
        eval_in_context(&s, &ctx).unwrap();

        // Primary method
        let s = test_read("(defmethod process ((x thing)) (str \"primary\"))").unwrap();
        eval_in_context(&s, &ctx).unwrap();

        // Around method with call-next-method
        let s = test_read("(defmethod process :around ((x thing)) (str \"before-\" (call-next-method) \"-after\"))").unwrap();
        eval_in_context(&s, &ctx).unwrap();

        let s = test_read("(process (make-instance thing))").unwrap();
        let result = eval_in_context(&s, &ctx).unwrap();
        let result_str = result.to_string();
        assert!(
            result_str.contains("before"),
            "should contain 'before', got: {result_str}"
        );
        assert!(
            result_str.contains("primary"),
            "should contain 'primary', got: {result_str}"
        );
        assert!(
            result_str.contains("after"),
            "should contain 'after', got: {result_str}"
        );
    }

    #[test]
    fn test_try_catch() {
        let ctx = make_ctx();

        // try with no error
        let s = test_read("(try 42)").unwrap();
        let result = eval_in_context(&s, &ctx).unwrap();
        assert_eq!(result, Value::Integer(42));

        // try/catch with caught error
        let s = test_read("(try (error \"oops\") (catch any \"caught\"))").unwrap();
        let result = eval_in_context(&s, &ctx);
        match result {
            Ok(v) => assert_eq!(v.to_string(), "\"caught\""),
            Err(e) => panic!("try/catch should catch error, got: {e}"),
        }
    }

    #[test]
    fn test_defpackage() {
        let ctx = make_ctx();

        // The adopted surface (WP-07 slice 2, ADR-024 细则 2): keyword
        // clauses, a first-class package value, registered by name.
        let s = test_read("(make-package :my-pkg :export '[my-fn])").unwrap();
        let result = eval_in_context(&s, &ctx).unwrap();
        match &result {
            Value::Package(pkg) => assert_eq!(pkg.name, "my-pkg"),
            other => panic!("defpackage returns the package value, got {other}"),
        }

        // Registered: find-package returns the registered name.
        let s = test_read("(package-name (find-package :my-pkg))").unwrap();
        let found = eval_in_context(&s, &ctx).unwrap();
        assert_eq!(found, Value::Keyword("my-pkg".into()));

        // The exported name is interned and external.
        let s = test_read("(package-lookup (find-package :my-pkg) 'my-fn)").unwrap();
        let status = eval_in_context(&s, &ctx).unwrap();
        assert_eq!(status, Value::Keyword("external".into()));
    }

    #[test]
    fn test_c3_linearization() {
        // Test C3 linearization via multi-inheritance classes
        let ctx = make_ctx();

        // Define a simple hierarchy with multiple inheritance
        //   A
        //  / \
        // B   C
        //  \ /
        //   D
        let s = test_read("(defclass a nil ())").unwrap();
        eval_in_context(&s, &ctx).unwrap();
        let s = test_read("(defclass b (a) ())").unwrap();
        eval_in_context(&s, &ctx).unwrap();
        let s = test_read("(defclass c (a) ())").unwrap();
        eval_in_context(&s, &ctx).unwrap();
        let s = test_read("(defclass d (b c) ())").unwrap();
        eval_in_context(&s, &ctx).unwrap();

        // Verify inheritance works via GF dispatch
        let s = test_read("(defgeneric identify (x))").unwrap();
        eval_in_context(&s, &ctx).unwrap();
        let s = test_read("(defmethod identify ((x a)) (str \"A\"))").unwrap();
        eval_in_context(&s, &ctx).unwrap();
        let s = test_read("(defmethod identify ((x d)) (str \"D\"))").unwrap();
        eval_in_context(&s, &ctx).unwrap();

        // D's method should be preferred over A's
        let s = test_read("(identify (make-instance d))").unwrap();
        let result = eval_in_context(&s, &ctx).unwrap();
        assert_eq!(
            result.to_string(),
            "\"D\"",
            "D's method should be preferred"
        );
    }

    #[test]
    fn test_reflection_class_of() {
        // Test basic reflection: class-of via type
        let ctx = make_ctx();
        let s = test_read("(type 42)").unwrap();
        let result = eval_in_context(&s, &ctx).unwrap();
        assert_eq!(result, Value::Keyword("integer".into()));

        let s = test_read("(type \"hello\")").unwrap();
        let result = eval_in_context(&s, &ctx).unwrap();
        assert_eq!(result, Value::Keyword("string".into()));
    }

    #[test]
    fn test_reflection_class_metadata() {
        let ctx = make_ctx();
        let s = test_read("(defclass my-obj nil ((x :initarg :x)))").unwrap();
        eval_in_context(&s, &ctx).unwrap();

        // class-name on an instance
        let s = test_read("(class-name (make-instance my-obj :x 42))").unwrap();
        let result = eval_in_context(&s, &ctx).unwrap();
        assert_eq!(result, Value::Symbol("my-obj".into()));

        // class-precedence-list
        let s = test_read("(class-precedence-list (make-instance my-obj))").unwrap();
        let result = eval_in_context(&s, &ctx).unwrap();
        assert!(matches!(result, Value::List(_)), "CPL should be a list");

        // class-slots
        let s = test_read("(class-slots (make-instance my-obj))").unwrap();
        let result = eval_in_context(&s, &ctx).unwrap();
        assert!(matches!(result, Value::List(_)), "slots should be a list");
    }

    #[test]
    fn test_multi_dispatch() {
        let ctx = make_ctx();

        // Define a class hierarchy
        let s = test_read("(defclass vehicle nil ())").unwrap();
        eval_in_context(&s, &ctx).unwrap();
        let s = test_read("(defclass car (vehicle) ())").unwrap();
        eval_in_context(&s, &ctx).unwrap();
        let s = test_read("(defclass truck (vehicle) ())").unwrap();
        eval_in_context(&s, &ctx).unwrap();

        // Multi-dispatch GF
        let s = test_read("(defgeneric collide (a b))").unwrap();
        eval_in_context(&s, &ctx).unwrap();
        let s =
            test_read("(defmethod collide ((a vehicle) (b vehicle)) (str \"generic\"))").unwrap();
        eval_in_context(&s, &ctx).unwrap();
        let s = test_read("(defmethod collide ((a car) (b truck)) (str \"car-truck\"))").unwrap();
        eval_in_context(&s, &ctx).unwrap();

        // Test dispatch
        let s = test_read("(call (function collide) (make-instance car) (make-instance truck))")
            .unwrap();
        let result = eval_in_context(&s, &ctx).unwrap();
        assert_eq!(
            result.to_string(),
            "\"car-truck\"",
            "car-truck method should be preferred"
        );

        // GF methods reflection
        let s = test_read("(generic-function-methods (function collide))").unwrap();
        let result = eval_in_context(&s, &ctx).unwrap();
        assert!(matches!(result, Value::List(_)), "methods should be a list");
    }
    #[test]
    fn test_io_host_capture() {
        use crate::io::BufferIoHost;
        use std::sync::Arc;

        let env = Gc::new(Env::new(None));
        builtins::setup_env(&env);
        let io = Arc::new(BufferIoHost::with_input(vec!["test-input-line\n".into()]));
        let ctx = EvalContext::with_io(env.clone(), io.clone());

        let expr = test_read("(println \"hello\" \"world\")").unwrap();
        eval_in_context(&expr, &ctx).unwrap();

        let expr = test_read("(print \"foo\")").unwrap();
        eval_in_context(&expr, &ctx).unwrap();

        // `print`/`println` write a string as itself; `prn` is the one
        // that quotes. The distinction matters because a program that
        // prints a computed line should not get escaped quotes in it.
        assert_eq!(io.get_output(), "hello world\nfoo");

        let prn = Arc::new(BufferIoHost::with_input(vec![]));
        let ctx = EvalContext::with_io(env.clone(), prn.clone());
        eval_in_context(&test_read("(prn \"hello\")").unwrap(), &ctx).unwrap();
        assert_eq!(prn.get_output(), "\"hello\"\n");

        // `read-line` gets its own host: the one above has no input, and
        // a context does not share an IoHost unless it is handed one.
        let input = Arc::new(BufferIoHost::with_input(vec!["test-input-line\n".into()]));
        let ctx = EvalContext::with_io(env, input);
        let val = eval_in_context(&test_read("(read-line)").unwrap(), &ctx).unwrap();
        assert_eq!(val, Value::String("test-input-line".into()));
    }
    #[test]
    fn test_syntax_rules_eval() {
        let ctx = make_ctx();
        let s = test_read(
            "(defmacro my-unless (syntax-rules () ((my-unless test body) (if test nil body))))",
        )
        .unwrap();
        eval_in_context(&s, &ctx).unwrap();

        let s = test_read("(my-unless false 42)").unwrap();
        let val = eval_in_context(&s, &ctx).unwrap();
        assert_eq!(val, Value::Integer(42));

        let s = test_read("(my-unless true 42)").unwrap();
        let val = eval_in_context(&s, &ctx).unwrap();
        assert_eq!(val, Value::Nil);
    }
    #[test]
    fn test_buffer_eval() {
        let ctx = make_ctx();
        let s = test_read("(def buf (bytes \"hello\"))").unwrap();
        eval_in_context(&s, &ctx).unwrap();

        let s = test_read("(buffer-length buf)").unwrap();
        let val = eval_in_context(&s, &ctx).unwrap();
        assert_eq!(val, Value::Integer(5));

        let s = test_read("(buffer-get buf 0)").unwrap();
        let val = eval_in_context(&s, &ctx).unwrap();
        assert_eq!(val, Value::Integer(b'h' as i64));

        let s = test_read("(buffer-set! buf 0 74)").unwrap(); // 'J'
        eval_in_context(&s, &ctx).unwrap();

        let s = test_read("(buffer-get buf 0)").unwrap();
        let val = eval_in_context(&s, &ctx).unwrap();
        assert_eq!(val, Value::Integer(74));
    }

    #[test]
    fn test_load_evaluates_all_top_level_forms() {
        // ADR-021: `load` re-enters the compiled frontend, which only the
        // full language context installs; the builtins-only `make_ctx` cannot
        // satisfy it.
        let ctx = language_ctx();
        let mut path = std::env::temp_dir();
        path.push("zio_load_multi_form_test.zio");
        std::fs::write(
            &path,
            "(def loaded-a 1)\n(def loaded-b 2)\n(def loaded-c (+ loaded-a loaded-b))\n",
        )
        .expect("write load test file");
        let s = test_read(&format!("(load {:?})", path.to_string_lossy())).unwrap();
        eval_in_context(&s, &ctx).unwrap();
        assert_eq!(
            ctx.env.get("loaded-c"),
            Some(Value::Integer(3)),
            "load must evaluate every top-level form in the file"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn test_map_iteration_and_updates() {
        // keys / vals — order is not defined, so assert membership and count
        let result = run("(count (keys {:a 1 :b 2}))").unwrap();
        assert_eq!(result, Value::Integer(2));
        let result = run("(count (vals {:a 1 :b 2}))").unwrap();
        assert_eq!(result, Value::Integer(2));
        // single-key map: index 0 is deterministic
        assert_eq!(
            run("(get (keys {:a 1}) 0)").unwrap(),
            Value::Keyword("a".into())
        );
        assert_eq!(run("(get (vals {:a 1}) 0)").unwrap(), Value::Integer(1));

        // dissoc — single and multiple keys
        assert_eq!(
            run("(get (dissoc {:a 1 :b 2} :a) :a :gone)").unwrap(),
            Value::Keyword("gone".into())
        );
        assert_eq!(
            run("(get (dissoc {:a 1 :b 2} :a) :b)").unwrap(),
            Value::Integer(2)
        );
        assert_eq!(
            run("(get (dissoc {:a 1 :b 2 :c 3} :a :b) :c)").unwrap(),
            Value::Integer(3)
        );
    }

    #[test]
    fn test_slice() {
        assert_eq!(
            run("(slice [0 1 2 3 4] 1 3)").unwrap(),
            Value::Vector(Arc::new(vector![Value::Integer(1), Value::Integer(2)]))
        );
        assert_eq!(
            run("(slice '(0 1 2 3 4) 0 2)").unwrap(),
            Value::from_spine(Arc::new(vector![Value::Integer(0), Value::Integer(1)]))
        );
        // clamped out-of-range bounds
        assert_eq!(
            run("(slice [1 2 3] 5 9)").unwrap(),
            Value::Vector(Arc::new(vector![]))
        );
    }

    /// Like `run`, but against the full language bootstrap — the context
    /// the stdlib-level functions (`assoc`, `reduce-kv`, `last`, `empty?`)
    /// and the compiled `map`/`reduce` traversals actually resolve in.
    fn run_std(program: &str) -> Result<Value, EvalError> {
        let ctx = language_ctx();
        let sexp = test_read(program).map_err(|e| EvalError::custom(e.to_string()))?;
        eval_in_context(&sexp, &ctx)
    }

    #[test]
    fn test_variadic_assoc_and_reduce_kv() {
        // multi-pair assoc (Clojure-style), stdlib-level
        assert_eq!(
            run_std("(get (assoc {} :a 1 :b 2) :b)").unwrap(),
            Value::Integer(2)
        );
        // odd argument count is an error
        assert!(run_std("(assoc {} :a)").is_err());
        // single pair still works
        assert_eq!(
            run_std("(get (assoc {} :a 1) :a)").unwrap(),
            Value::Integer(1)
        );

        // reduce-kv
        assert_eq!(
            run_std("(reduce-kv (fn (acc k v) (+ acc v)) 0 {:a 1 :b 2})").unwrap(),
            Value::Integer(3)
        );
    }

    #[test]
    fn test_stdlib_last_and_empty_for_lists_and_vectors() {
        assert_eq!(run_std("(last [1 2 3])").unwrap(), Value::Integer(3));
        assert_eq!(run_std("(last '(1 2 3))").unwrap(), Value::Integer(3));
        assert_eq!(run_std("(empty? '())").unwrap(), Value::Boolean(true));
        assert_eq!(run_std("(empty? '(1))").unwrap(), Value::Boolean(false));
        assert_eq!(run_std("(empty? [])").unwrap(), Value::Boolean(true));
    }

    #[test]
    fn test_load_errors_carry_real_line_numbers() {
        // See test_load_evaluates_all_top_level_forms: load needs the full
        // language context's compiled frontend.
        let ctx = language_ctx();
        let mut path = std::env::temp_dir();
        path.push("zio_load_span_test.zio");
        std::fs::write(&path, "(def ok 1)\n(missing-symbol-here)\n").expect("write span test file");
        let s = test_read(&format!("(load {:?})", path.to_string_lossy())).unwrap();
        let err = eval_in_context(&s, &ctx).expect_err("load should propagate the error");
        assert!(
            err.to_string().contains("line 2"),
            "error from loaded file should report its real line, got: {err}"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn test_cons_accepts_nil_as_empty_list() {
        // (cons x nil) → (x): nil is the empty list. This is the
        // fundamental list-building idiom, since (cdr '(x)) is nil.
        assert_eq!(
            run("(cons 1 nil)").unwrap(),
            Value::from_spine(Arc::new(vector![Value::Integer(1)]))
        );
        assert_eq!(
            run("(cons 1 (cdr (list 9)))").unwrap(),
            Value::from_spine(Arc::new(vector![Value::Integer(1)]))
        );
    }

    #[test]
    fn test_and_or_tail_calls_in_tail_position() {
        // Regression: and/or used to into_value() the tail-position last
        // operand, panicking on TailCall.
        let ctx = make_ctx();
        for def in [
            "(defun f-or () (or nil (= 1 1)))",
            "(defun f-and () (and true (= 1 1)))",
        ] {
            let s = test_read(def).unwrap();
            eval_in_context(&s, &ctx).unwrap();
        }
        let s = test_read("(f-or)").unwrap();
        assert_eq!(eval_in_context(&s, &ctx).unwrap(), Value::Boolean(true));
        let s = test_read("(f-and)").unwrap();
        assert_eq!(eval_in_context(&s, &ctx).unwrap(), Value::Boolean(true));
        // short-circuit still returns the deciding value
        assert_eq!(run("(or 7 (crash))").unwrap(), Value::Integer(7));
        assert_eq!(run("(and false (crash))").unwrap(), Value::Boolean(false));
    }

    #[test]
    fn test_defmacro_multi_expression_body() {
        // Regression: multi-form defmacro bodies used to be evaluated as a
        // call whose head was the first form, panicking with
        // "not a function: nil".
        let ctx = make_ctx();
        let s = test_read("(defmacro twice-inc (x) (println \"side\") (+ x 2))").unwrap();
        eval_in_context(&s, &ctx).unwrap();
        let s = test_read("(twice-inc 40)").unwrap();
        assert_eq!(eval_in_context(&s, &ctx).unwrap(), Value::Integer(42));
    }

    /// ADR-098: a module header opens its own source unit, so a module
    /// and the `require` that consumes it are two submissions on one
    /// context. The reference AST face classifies each unit the same way
    /// the production faces do.
    fn run_unit(ctx: &EvalContext, program: &str) -> Result<Value, EvalError> {
        crate::bootstrap::eval_source(ctx, "unit", program)
    }

    #[test]
    fn test_module_export_and_require() {
        let ctx = make_ctx();
        run_unit(
            &ctx,
            "(module app/demo (export [greet]))\n\
             (defun greet (x) (+ 1 x))\n\
             (defun hidden (x) x)\n\
             (def private-val 99)\n",
        )
        .unwrap();
        run_unit(&ctx, "(require [app/demo :refer [greet]])").unwrap();

        // the header's export lands bare through :refer
        let s = test_read("(greet 41)").unwrap();
        assert_eq!(eval_in_context(&s, &ctx).unwrap(), Value::Integer(42));

        // non-exported names stay confined
        let s = test_read("(hidden 1)").unwrap();
        assert!(
            eval_in_context(&s, &ctx).is_err(),
            "hidden should not be imported"
        );
    }

    #[test]
    fn test_require_refer_enforces_exports() {
        let ctx = make_ctx();
        run_unit(
            &ctx,
            "(module app/strict (export [public-fn]))\n\
             (defun public-fn () 1)\n\
             (defun secret () 2)\n",
        )
        .unwrap();
        let err = run_unit(&ctx, "(require [app/strict :refer [secret]])")
            .expect_err("refer of non-exported symbol must fail");
        assert!(
            err.to_string().contains("does not export"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn test_require_alias_and_qualified_access() {
        let ctx = make_ctx();
        run_unit(
            &ctx,
            "(module app/math-utils (export [double]))\n\
             (defun double (x) (* 2 x))\n\
             (defun triple (x) (* 3 x))\n",
        )
        .unwrap();
        run_unit(&ctx, "(require [app/math-utils])").unwrap();
        run_unit(&ctx, "(require [app/math-utils :as mu])").unwrap();

        // qualified access through the require path
        let s = test_read("(app/math-utils/double 21)").unwrap();
        assert_eq!(eval_in_context(&s, &ctx).unwrap(), Value::Integer(42));

        // ... and through the :as alias: a prefix, never a bare name
        let s = test_read("(mu/double 21)").unwrap();
        assert_eq!(eval_in_context(&s, &ctx).unwrap(), Value::Integer(42));

        // non-exported symbol is invisible even qualified
        let s = test_read("(app/math-utils/triple 1)").unwrap();
        assert!(eval_in_context(&s, &ctx).is_err());
    }

    #[test]
    fn self_referential_closure_cycle_is_collected() {
        // Memory-model audit (WP-05, ADR-031): a def that references itself
        // creates the cycle env -> f -> Function -> env. Under the traced
        // heap the cycle is unreachable once the context is dropped, and
        // the collector reclaims it — the assertion flipped from the
        // ADR-015 leak audit exactly as that audit anticipated.
        let ctx = make_ctx();
        let s = test_read("(def f (fn () f))").unwrap();
        eval_in_context(&s, &ctx).unwrap();
        drop(ctx);
        crate::gc::force_collect();
        let stats = crate::gc::thread_heap_stats();
        assert!(
            stats.total_collected >= 1,
            "expected the closure cycle to be collected"
        );
    }

    #[test]
    fn test_eval_code_as_data() {
        // The homoiconicity primitive: data becomes running code.
        assert_eq!(run_std("(eval (list '+ 1 2))").unwrap(), Value::Integer(3));
        assert_eq!(
            run_std("(eval (list 'let (list (list 'x 5)) (list '* 'x 'x)))").unwrap(),
            Value::Integer(25)
        );
        // round trip: code -> data -> code
        assert_eq!(
            run_std("(eval (car (list '(+ 40 2))))").unwrap(),
            Value::Integer(42)
        );
        // runtime-constructed function is callable — through `call`:
        // after ADR-087 a call head must be a symbol or `(fn …)`, never an
        // arbitrary expression.
        assert_eq!(
            run_std("(call (eval (list 'fn '(x) (list '* 2 'x))) 21)").unwrap(),
            Value::Integer(42)
        );
        // eval runs in the global env: caller locals are not visible
        assert!(run_std("(let ((x 5)) (eval 'x))").is_err());
    }

    #[test]
    fn test_future_promise_eval() {
        let ctx = make_ctx();
        let s = test_read("(def p (promise))").unwrap();
        eval_in_context(&s, &ctx).unwrap();

        let s = test_read("(deliver p 42)").unwrap();
        eval_in_context(&s, &ctx).unwrap();

        let s = test_read("(deref p)").unwrap();
        let val = eval_in_context(&s, &ctx).unwrap();
        assert_eq!(val, Value::Integer(42));
    }

    #[test]
    fn test_channel_csp_eval() {
        let ctx = make_ctx();
        let s = test_read("(def c (chan 10))").unwrap();
        eval_in_context(&s, &ctx).unwrap();

        let s = test_read("(send! c \"message\")").unwrap();
        eval_in_context(&s, &ctx).unwrap();

        let s = test_read("(recv! c)").unwrap();
        let val = eval_in_context(&s, &ctx).unwrap();
        assert_eq!(val, Value::String("message".into()));
    }
}

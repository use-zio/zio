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

    fn begin_module_definition(&self, name: &[String]) {
        self.modules.borrow_mut().begin_defining(name);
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
        ["zi-read-one", "zi-e-step"].iter().any(|name| {
            // B5 (ADR-044): bundle functions live in the function slot —
            // head order, with the value fallback for pre-flip layouts.
            let candidate = self
                .compiler_env
                .get_fn(name)
                .or_else(|| self.compiler_env.get_owned(name));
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
/// recursion burst allocates at once.
#[cfg(not(target_arch = "wasm32"))]
const EVAL_RED_ZONE: usize = 64 * 1024;
#[cfg(not(target_arch = "wasm32"))]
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
        Sexp::String(s, _) => Ok(TailResult::Value(Value::String(s.clone()))),
        Sexp::Keyword(k, _) => Ok(TailResult::Value(Value::Keyword(k.clone()))),
        Sexp::Char(c, _) => Ok(TailResult::Value(Value::Char(*c))),

        // Symbol lookup — with module-qualified fallback for `ns/name`
        // symbols that are not plain bindings.
        Sexp::Symbol(s, span) => {
            if let Some(v) = env.get_checked(s)? {
                return Ok(TailResult::Value(v));
            }
            if let Some(v) = crate::special::module_forms::resolve_qualified(engine, s) {
                return Ok(TailResult::Value(v));
            }
            #[cfg(feature = "wasm")]
            if let Some(v) = crate::wasm::resolve_js_symbol(s) {
                return Ok(TailResult::Value(v));
            }
            // ADR-044: a value read of a name that only exists in the
            // function slot keeps the `symbol-not-found` catch category but
            // says what Lisp-2 knows — use #'name. A special-form name is
            // not a value at all: the message teaches the introspection
            // path instead.
            let hinted =
                !s.contains('/') && (env.get_fn(s).is_some() || engine.env().get_fn(s).is_some());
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

        // Map: evaluate each key and value
        Sexp::Map(m, _) => eval_map(m, env, engine),
    }
}

// Scalar evaluation must not reserve the larger call branch's stack frame.
/// ADR-072 strict Lisp-2 head-order resolution for a symbol in call
/// position: function slots across the whole lexical chain → engine root
/// function slot → THEN the value namespaces, strictly tiered —
///
/// 1. frame value slots (let / loop / params / flet-scope value bindings):
///    a hit is a typed [`EvalError::HeadValueHint`] rejection. A lexical
///    value binding never feeds a head call — the same call shape may not
///    silently change meaning with environment state (ADR-072 决定 1).
/// 2. global-tier value slots (root / base / module envs — every env on
///    the chain that is not a frame, plus the engine root beyond it): a
///    hit that IS callable (function, native, macro, continuation, ZOS
///    apply-able object) calls; a non-callable global value is the same
///    typed rejection with the funcall hint. This tier keeps defn names,
///    builtins and require imports head-callable until ADR-059 决定 1
///    (defn → function namespace) lands — separate acceptance.
/// 3. qualified modules → wasm symbols → miss (`symbol not found`, the
///    WP-07 wording, contract-pinned — ADR-044 增补注).
///
/// `#'x` / `(function x)` keeps the ADR-059 head order with the value
/// fallback (`do_function`); only call heads are strict.
fn eval_head(first: &Sexp, env: &Gc<Env>, engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if let Sexp::Symbol(name, span) = first {
        if let Some(v) = env.get_fn(name) {
            return Ok(v);
        }
        let root = engine.env();
        if let Some(v) = root.get_fn(name) {
            return Ok(v);
        }
        // Strict value tiers: frame slots reject, global-tier slots must
        // hold a callable. One walk covers both — every env reports which
        // tier it belongs to (Env::is_frame, ADR-072). The walk takes the
        // NEAREST value binding (lexical scope) and stops there: a frame
        // hit is the typed rejection, a global-tier hit goes through the
        // callability check.
        let mut cursor = Some(env);
        let mut global_hit: Option<Value> = None;
        while let Some(scope) = cursor {
            if let Some(v) = scope.get_owned_checked(name)? {
                if scope.is_frame() {
                    // A lexical value binding of the head name: the head
                    // refers to it (Lisp-2 names are lexically scoped), it
                    // is not callable in head position, and the walk does
                    // NOT fall through to outer namespaces.
                    return Err(EvalError::head_value_hint(name.clone()).with_opt_span(*span));
                }
                global_hit = Some(v);
                break;
            }
            cursor = scope.parent_handle();
        }
        // Engine root beyond the chain (REPL-style reads on a root the
        // closures do not capture) — same global-tier rule.
        if global_hit.is_none() {
            if let Some(v) = root.get_checked(name)? {
                global_hit = Some(v);
            }
        }
        if let Some(v) = global_hit {
            if is_head_callable(&v) {
                return Ok(v);
            }
            return Err(EvalError::head_value_hint(name.clone()).with_opt_span(*span));
        }
        if let Some(v) = crate::special::module_forms::resolve_qualified(engine, name) {
            return Ok(v);
        }
        #[cfg(feature = "wasm")]
        if let Some(v) = crate::wasm::resolve_js_symbol(name) {
            return Ok(v);
        }
        // All head misses keep the WP-07 wording "symbol not found"
        // (contract-pinned); see ADR-044 增补注.
        Err(EvalError::symbol_not_found(name.clone()).with_opt_span(*span))
    } else {
        eval_inner(first, env, false, engine).map(|t| t.into_value())
    }
}

/// ADR-072: the global-tier head callable set — everything `apply` would
/// accept (plus macros, which expand in head position; and ZOS objects,
/// whose apply protocol decides). A non-member in the global value tier
/// is the typed ADR-072 rejection, not a silent call attempt.
pub(crate) fn is_head_callable(v: &Value) -> bool {
    matches!(
        v,
        Value::Function(_)
            | Value::NativeFunction(_)
            | Value::Macro(_)
            | Value::Continuation(_)
            | Value::Object(_)
    )
}

fn eval_list(
    list: &Vector<Sexp>,
    span: Option<Span>,
    env: &Gc<Env>,
    tail: bool,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    let first = &list[0];
    // Materialized argument forms are needed only by special forms and
    // macros (`&[Sexp]` contracts). A plain call — the common case —
    // evaluates the operator and arguments straight off the list, with
    // no Vec of cloned forms per call.
    let needs_forms = match first {
        Sexp::Symbol(name, _) => crate::special::is_special_form_name(name),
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
            if let Some(result) = eval_special_form(name, &args, &doc, env, tail, engine)? {
                return Ok(result);
            }
        }
        let func_val = eval_head(first, env, engine)?;
        if let Value::Macro(m) = &func_val {
            return eval_macro(m, first, &args, env, tail, engine);
        }
        let evaled_args = eval_arguments(&args, env, engine)?;
        return call_with_report(func_val, evaled_args, first, tail, engine);
    }
    let func_val = eval_head(first, env, engine)?;
    if let Value::Macro(m) = &func_val {
        let args: Vec<Sexp> = list.iter().skip(1).cloned().collect();
        return eval_macro(m, first, &args, env, tail, engine);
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

fn eval_map(
    items: &im::HashMap<Sexp, Sexp>,
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    let mut values = im::HashMap::new();
    for (key, value) in items {
        let key = eval_inner(key, env, false, engine)?.into_value();
        let value = eval_inner(value, env, false, engine)?.into_value();
        values.insert(key, value);
    }
    Ok(TailResult::Value(Value::Map(values)))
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

fn eval_macro(
    mac: &crate::value::Macro,
    first: &Sexp,
    args: &[Sexp],
    env: &Gc<Env>,
    tail: bool,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    let observation = engine.observation();
    if observation.is_active() {
        let name = mac.name.clone();
        observation.report(
            crate::observer::EventKind::MacroExpansion,
            || name,
            first.span(),
        );
    }
    if let Sexp::Symbol(name, _) = first {
        if let Some(expanded) = macros::try_expand_by_name(name, args, env, engine)? {
            return eval_inner(&expanded, env, tail, engine);
        }
    }
    let expanded = macros::apply_macro_for_value(mac, args, env, engine)?;
    eval_inner(&expanded, env, tail, engine)
}

fn finish_call(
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
    // `values` delivery re-sets it; funcall/apply callers read after).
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
            // limit — is the binding constraint. wasm32 has no segment
            // machinery; its hosts bound depth explicitly. Expression
            // nesting is bounded by the reader's nesting ceiling, so
            // the grower is not needed per evaluated node.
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
            #[cfg(not(target_arch = "wasm32"))]
            return stacker::maybe_grow(EVAL_RED_ZONE, EVAL_STACK_SEGMENT, || {
                let env = if f.rest_param.is_some() {
                    Env::bind_variadic(&f.env, &f.params, &f.rest_param, &args)?
                } else {
                    Env::bind(&f.env, &f.params, &args)?
                };
                engine.eval_expr(&f.body, &env, true)
            });
            #[cfg(target_arch = "wasm32")]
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
            let result = nf.call(&args, engine)?;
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

    use crate::error::ReaderError;
    // Shared minimal test reader (docs/plan/history/audit-remediation.md R3): one
    // implementation for the eval/control/letloop unit tests.
    use crate::testing::{test_read_tokens, test_tokenize};

    fn test_read(input: &str) -> Result<Sexp, ReaderError> {
        let tokens = test_tokenize(input);
        let mut tokens = tokens.into_iter().peekable();
        let (sexp, _) = test_read_tokens(&mut tokens)?;
        Ok(sexp)
    }

    fn make_ctx() -> EvalContext {
        let env = Gc::new(Env::new(None));
        builtins::setup_env(&env);
        EvalContext::new(env)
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
        assert_eq!(run("((fn [x] (+ x 1)) 41)").unwrap(), Value::Integer(42));
    }

    #[test]
    fn test_closure() {
        let ctx = make_ctx();
        let s = test_read("(def make-adder (fn [x] (fn [y] (+ x y))))").unwrap();
        eval_in_context(&s, &ctx).unwrap();
        let s = test_read("(def add10 (make-adder 10))").unwrap();
        eval_in_context(&s, &ctx).unwrap();
        let s = test_read("(add10 5)").unwrap();
        assert_eq!(eval_in_context(&s, &ctx).unwrap(), Value::Integer(15));
    }

    #[test]
    fn test_recursion() {
        let ctx = make_ctx();
        let program = r#"
            (def fib (fn [n]
                (if (< n 2)
                    n
                    (+ (fib (- n 1)) (fib (- n 2))))))
        "#;
        let s = test_read(program).unwrap();
        eval_in_context(&s, &ctx).unwrap();
        let s = test_read("(fib 10)").unwrap();
        assert_eq!(eval_in_context(&s, &ctx).unwrap(), Value::Integer(55));
    }

    #[test]
    fn test_defn() {
        let ctx = make_ctx();
        let s = test_read("(defn add [a b] (+ a b))").unwrap();
        eval_in_context(&s, &ctx).unwrap();
        let s = test_read("(add 3 4)").unwrap();
        assert_eq!(eval_in_context(&s, &ctx).unwrap(), Value::Integer(7));
    }

    #[test]
    fn test_let() {
        assert_eq!(
            run("(let [x 10 y 20] (+ x y))").unwrap(),
            Value::Integer(30)
        );
    }

    #[test]
    fn test_let_star() {
        assert_eq!(run("(let* [x 1 y (+ x 1)] y)").unwrap(), Value::Integer(2));
    }

    #[test]
    fn test_loop_recur() {
        assert_eq!(
            run("(loop [i 0 acc 0] (if (< i 5) (recur (+ i 1) (+ acc i)) acc))").unwrap(),
            Value::Integer(10)
        );
    }

    #[test]
    fn test_macro() {
        let ctx = make_ctx();
        let s = test_read("(defmacro unless [test body] (list 'if test nil body))").unwrap();
        eval_in_context(&s, &ctx).unwrap();
        let s = test_read("(unless false 42)").unwrap();
        assert_eq!(eval_in_context(&s, &ctx).unwrap(), Value::Integer(42));
    }

    #[test]
    fn test_macroexpand_1() {
        let ctx = make_ctx();
        // Define a macro
        let s = test_read("(defmacro unless [test body] (list 'if test nil body))").unwrap();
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
        let ctx = make_ctx();
        let s = test_read("(defn sum [& nums] (reduce + 0 nums))").unwrap();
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
        assert_eq!(run("(fn? +)").unwrap(), Value::Boolean(true));
        assert_eq!(run("(list? (list 1 2))").unwrap(), Value::Boolean(true));
    }

    #[test]
    fn test_map_filter_reduce() {
        assert_eq!(
            run("(map (fn [x] (* x 2)) [1 2 3])").unwrap(),
            Value::from_spine(Arc::new(vector![
                Value::Integer(2),
                Value::Integer(4),
                Value::Integer(6)
            ]))
        );
        assert_eq!(
            run("(filter (fn [x] (< x 3)) [1 2 3 4])").unwrap(),
            Value::from_spine(Arc::new(vector![Value::Integer(1), Value::Integer(2)]))
        );
        assert_eq!(run("(reduce + 0 [1 2 3 4])").unwrap(), Value::Integer(10));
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
        // apply
        assert_eq!(run("(apply + (list 1 2 3))").unwrap(), Value::Integer(6));
        assert_eq!(
            run("(apply list (list 1 2 3))").unwrap(),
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
        assert_eq!(
            run("(type 42)").unwrap(),
            Value::Keyword("integer".to_string())
        );
        assert_eq!(
            run("(type \"hello\")").unwrap(),
            Value::Keyword("string".to_string())
        );
        assert_eq!(
            run("(type true)").unwrap(),
            Value::Keyword("boolean".to_string())
        );
        assert_eq!(
            run("(type nil)").unwrap(),
            Value::Keyword("nil".to_string())
        );
        assert_eq!(
            run("(type (fn [x] x))").unwrap(),
            Value::Keyword("fn".to_string())
        );

        // mod
        assert_eq!(run("(mod 10 3)").unwrap(), Value::Integer(1));
        assert_eq!(run("(mod 7 2)").unwrap(), Value::Integer(1));
        assert_eq!(run("(mod 4 2)").unwrap(), Value::Integer(0));

        // String operations
        assert_eq!(
            run("(str-trim \"  hello  \")").unwrap(),
            Value::String("hello".to_string())
        );
        assert_eq!(
            run("(str-join \", \" \"a\" \"b\" \"c\")").unwrap(),
            Value::String("a, b, c".to_string())
        );
        assert_eq!(
            run("(str-split \",\" \"a,b,c\")").unwrap(),
            Value::Vector(Arc::new(vector![
                Value::String("a".to_string()),
                Value::String("b".to_string()),
                Value::String("c".to_string()),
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

        // sort
        assert_eq!(
            run("(sort < [3 1 2])").unwrap(),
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
        let s = test_read("(defn zero? [n] (= n 0))").unwrap();
        eval_in_context(&s, &ctx).unwrap();
        let s = test_read("(defn dec [n] (- n 1))").unwrap();
        eval_in_context(&s, &ctx).unwrap();
        let s = test_read("(defn even? [n] (if (zero? n) true (odd? (dec n))))").unwrap();
        eval_in_context(&s, &ctx).unwrap();
        let s = test_read("(defn odd? [n] (if (zero? n) false (even? (dec n))))").unwrap();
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
        // defstruct creates constructor + accessors via stdlib macro.
        // Load the full stdlib wrapped in (do ...) like the CLI does.
        let ctx = make_ctx();
        let stdlib = include_str!("../assets/std/core.zio");
        let wrapped = format!("(do\n{stdlib}\n)");
        let s = test_read(&wrapped).unwrap();
        eval_in_context(&s, &ctx).unwrap();

        // Now define a struct and use it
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
            ("(nth (list 10 20 30) 1)", Value::Integer(20)),
            ("(last (list 10 20 30))", Value::Integer(30)),
            ("(nth (list 10 20 30) 99)", Value::Nil),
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
        let s = test_read("(defpackage :my-pkg :export [my-fn])").unwrap();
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
        assert!(matches!(result, Value::List(_, _)), "CPL should be a list");

        // class-slots
        let s = test_read("(class-slots (make-instance my-obj))").unwrap();
        let result = eval_in_context(&s, &ctx).unwrap();
        assert!(
            matches!(result, Value::List(_, _)),
            "slots should be a list"
        );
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
        let s = test_read("(collide (make-instance car) (make-instance truck))").unwrap();
        let result = eval_in_context(&s, &ctx).unwrap();
        assert_eq!(
            result.to_string(),
            "\"car-truck\"",
            "car-truck method should be preferred"
        );

        // GF methods reflection
        let s = test_read("(generic-function-methods collide)").unwrap();
        let result = eval_in_context(&s, &ctx).unwrap();
        assert!(
            matches!(result, Value::List(_, _)),
            "methods should be a list"
        );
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
        let ctx = make_ctx();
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

    /// Like `run`, but with the stdlib loaded — needed for tests that
    /// exercise stdlib-level functions (assoc, reduce-kv, last, empty?).
    fn run_std(program: &str) -> Result<Value, EvalError> {
        let ctx = make_ctx();
        let stdlib = include_str!("../assets/std/core.zio");
        let s = test_read(&format!("(do\n{stdlib}\n{program}\n)")).unwrap();
        eval_in_context(&s, &ctx)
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
            run_std("(reduce-kv (fn [acc k v] (+ acc v)) 0 {:a 1 :b 2})").unwrap(),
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
        let ctx = make_ctx();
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
            "(defn f-or [] (or nil (= 1 1)))",
            "(defn f-and [] (and true (= 1 1)))",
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
        let s = test_read("(defmacro twice-inc [x] (println \"side\") (+ x 2))").unwrap();
        eval_in_context(&s, &ctx).unwrap();
        let s = test_read("(twice-inc 40)").unwrap();
        assert_eq!(eval_in_context(&s, &ctx).unwrap(), Value::Integer(42));
    }

    #[test]
    fn test_module_export_and_require() {
        let ctx = make_ctx();
        let program = r#"
            (do
              (module :demo
                (defn greet [x] (+ 1 x))
                (defn hidden [x] x)
                (def private-val 99)
                (export greet))
              (require :demo))"#;
        let s = test_read(program).unwrap();
        eval_in_context(&s, &ctx).unwrap();

        // exported (via clause and via (export ...)) names are imported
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
        let program = r#"
            (do
              (module :strict (export [public-fn])
                (defn public-fn [] 1)
                (defn secret [] 2))
              (require :strict :refer [secret]))"#;
        let s = test_read(program).unwrap();
        let err = eval_in_context(&s, &ctx).expect_err("refer of non-exported symbol must fail");
        assert!(
            err.to_string().contains("does not export"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn test_require_alias_and_qualified_access() {
        let ctx = make_ctx();
        let program = r#"
            (do
              (module :math-utils (export [double])
                (defn double [x] (* 2 x))
                (defn triple [x] (* 3 x)))
              (require :math-utils)
              (require :math-utils :as mu))"#;
        let s = test_read(program).unwrap();
        eval_in_context(&s, &ctx).unwrap();

        // qualified access: exported symbol via ns/name
        let s = test_read("(math-utils/double 21)").unwrap();
        assert_eq!(eval_in_context(&s, &ctx).unwrap(), Value::Integer(42));

        // non-exported symbol is invisible even qualified
        let s = test_read("(math-utils/triple 1)").unwrap();
        assert!(eval_in_context(&s, &ctx).is_err());

        // alias map exposes exports by keyword
        let s = test_read("(get mu :double)").unwrap();
        let v = eval_in_context(&s, &ctx).unwrap();
        assert!(
            matches!(v, Value::Function(_)),
            "alias map should hold the function, got {v}"
        );
    }

    #[test]
    fn self_referential_closure_cycle_is_collected() {
        // Memory-model audit (WP-05, ADR-031): a def that references itself
        // creates the cycle env -> f -> Function -> env. Under the traced
        // heap the cycle is unreachable once the context is dropped, and
        // the collector reclaims it — the assertion flipped from the
        // ADR-015 leak audit exactly as that audit anticipated.
        let ctx = make_ctx();
        let s = test_read("(def f (fn [] f))").unwrap();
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
        assert_eq!(run("(eval (list '+ 1 2))").unwrap(), Value::Integer(3));
        assert_eq!(
            run("(eval (list 'let (list 'x 5) (list '* 'x 'x)))").unwrap(),
            Value::Integer(25)
        );
        // round trip: code -> data -> code
        assert_eq!(
            run("(eval (car (list '(+ 40 2))))").unwrap(),
            Value::Integer(42)
        );
        // runtime-constructed function is callable
        assert_eq!(
            run("((eval (list 'fn '[x] (list '* 2 'x))) 21)").unwrap(),
            Value::Integer(42)
        );
        // eval runs in the global env: caller locals are not visible
        assert!(run("(let [x 5] (eval 'x))").is_err());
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

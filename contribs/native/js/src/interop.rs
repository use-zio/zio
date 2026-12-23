//! Zio-facing bindings for the native JS engine. The engine stays in
//! `zio_js`; this module is the language surface: `js/eval`, `js/call`,
//! `js/get`, `js/set`, `js/on` and — for ADR-090's managed foreign
//! blocks — `js/block-compile`. Everything crosses through the same
//! boundary rules the engine enforces, and a handle is opaque — the only
//! way to touch a JS object is through these operations.
//!
//! `js/handle-*` is the handle-only face of that surface: a value that
//! crossed as `#js<engine>:<slot>` names its own realm, so the same
//! handle goes back into a JS call as the object it names — identity
//! preserved, never a copy — and can be typed, read, written, called,
//! rendered and released without an engine-id argument.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};

use crate::block::{BlockFailure, CompiledBlock, TrustedBlockArtifact, encode_artifact};
use crate::{BoundaryError, Engine, Handle, JsArg, JsOutcome};
use std::sync::Arc;
use zio_core::bootstrap::base_env;
use zio_core::context::EvalContext;
use zio_core::error::EvalError;
use zio_core::eval::apply;
use zio_core::harness::Capability;
use zio_core::span::{BytePos, SourceId, Span};
use zio_core::value::{NativeFn, Value};

/// The host-reserved defsite lane key for the managed-block native
/// (ADR-087 定义处卫生 lane, ADR-090 §2.1). FIXED — never a process env
/// id — so a compiled wire (image/module artifact) carrying the default
/// expansion's dsref marker reloads into ANY fresh context this host
/// has registered with the same backend, and rebinds the lane per
/// context. Without a registered backend the lane does not exist and
/// the marker resolves to nothing: the typed refusal is fail-closed.
/// The spelling is unreachable from source (the lexer terminates atoms
/// at the marker) and the lane is writable only by the trusted host
/// registration; the `JsEngine` grant is still re-checked at compile,
/// load and every call.
const MANAGED_BLOCK_LANE_KEY: &str = "js/block-compile,ds-host";

/// Live engines plus every handle handed to Zio. QuickJS contexts are
/// single-threaded (`Rc`-backed, not `Send`), so this table is an `Rc`
/// side table shared by the `js/*` closures rather than anything
/// cross-thread. Handles are namespaced by engine id, so two engines can
/// never hand each other's values back.
#[derive(Clone, Default)]
struct Engines {
    inner: Rc<RefCell<HashMap<u64, Rc<Engine>>>>,
    /// The realm managed foreign blocks compile into: one lazily
    /// created engine per context, separate from any `js/new` engine.
    block_engine: Rc<RefCell<Option<Rc<Engine>>>>,
    /// Block artifacts the *host* vouched for, keyed by the digest the
    /// host computed over the bytes. The only writer is the host
    /// resource provider through [`BlockHost`] — no `js/*` binding
    /// reaches this table, so Zio code can name a digest but never
    /// mint one or supply bytes.
    trusted_blocks: Rc<RefCell<HashMap<String, TrustedBlockArtifact>>>,
}

impl Engines {
    fn engine(&self, id: i64) -> Result<Rc<Engine>, EvalError> {
        self.inner
            .borrow()
            .get(&(id as u64))
            .cloned()
            .ok_or_else(|| EvalError::custom(format!("no JS engine with id {id}")))
    }

    fn add(&self, engine: Rc<Engine>) -> Result<i64, EvalError> {
        let id = engine.id();
        self.inner.borrow_mut().insert(id, engine);
        Ok(id as i64)
    }
    /// The managed block realm, created on first use.
    fn block_engine(&self) -> Result<Rc<Engine>, EvalError> {
        if let Some(engine) = self.block_engine.borrow().as_ref() {
            return Ok(Rc::clone(engine));
        }
        let engine = Rc::new(Engine::new().map_err(js_error)?);
        *self.block_engine.borrow_mut() = Some(Rc::clone(&engine));
        self.inner
            .borrow_mut()
            .insert(engine.id(), Rc::clone(&engine));
        Ok(engine)
    }
}

thread_local! {
    /// The engine table of each session on this thread, keyed by the
    /// context's allocation address. `register` installs the `js/*`
    /// bindings over one table and `vendor_module_slots` reaches that
    /// same table for the context it loads into, so a vendored engine's
    /// handles resolve by id beside the `js/new` ones. An entry whose
    /// context is gone is pruned before the next lookup, and the `Weak`
    /// is what keeps a dead context's address from being mistaken for a
    /// fresh one.
    static SESSIONS: RefCell<HashMap<usize, (Weak<EvalContext>, Engines)>> =
        RefCell::new(HashMap::new());
}

/// The engine table of `ctx`, created on first use: the `js/*`
/// registration and the vendor loader both go through it, so neither
/// order of the two can leave the other with a table of its own.
fn session_engines(ctx: &Rc<EvalContext>) -> Engines {
    let key = Rc::as_ptr(ctx) as usize;
    SESSIONS.with(|sessions| {
        let mut sessions = sessions.borrow_mut();
        sessions.retain(|_, (context, _)| context.strong_count() > 0);
        if let Some((_, engines)) = sessions.get(&key) {
            return engines.clone();
        }
        let engines = Engines::default();
        sessions.insert(key, (Rc::downgrade(ctx), engines.clone()));
        engines
    })
}

/// Install the `js/*` bindings over `ctx`. One engine per context is
/// created lazily, so a program that never touches JS pays nothing.
///
/// `ctx` is an `Rc` because a `js/on` callback re-enters the evaluator
/// from inside a QuickJS native call and must *own* the context it calls
/// back into — QuickJS contexts are single-threaded, so an `Rc` is the
/// right handle and no reference is borrowed for the callback's
/// `'static` lifetime. The caller keeps its own `Rc` and evaluates
/// through it.
pub fn register(ctx: Rc<EvalContext>) -> BlockHost {
    let engines = session_engines(&ctx);
    // Every host native lands in the context's BASE env — the prelude
    // tier, the one tier a module env hangs under (ADR-098 决定 3). The
    // script root (`ctx.env`) is NOT where a host binding belongs: a
    // module body never inherits it, so a `js/*` native parked there
    // would be invisible to every module (ADR-090 §2.1 默认装配). The
    // base env is this context's own prelude tier, so the registration
    // happens once per context — the user's own bindings stay in
    // `ctx.env`, where they remain ordinary rebindable names that
    // shadow the host face.
    let base = base_env(&ctx);
    let engines_for_new = engines.clone();
    base.set_fn(
        "js/new".into(),
        native("js/new", move |args, _| {
            expect(args, 0)?;
            let engine = Rc::new(Engine::new().map_err(js_error)?);
            Ok(Value::Integer(engines_for_new.add(engine)?))
        }),
    );

    let engines_for_eval = engines.clone();
    base.set_fn(
        "js/eval".into(),
        native("js/eval", move |args, _| {
            expect(args, 2)?;
            let engine = engines_for_eval.engine(integer(&args[0])?)?;
            let outcome = engine
                .eval(&text(&args[1])?)
                .map_err(|error| js_error(error))?;
            outcome_value(&outcome)
        }),
    );

    let engines_for_call = engines.clone();
    base.set_fn(
        "js/call".into(),
        native("js/call", move |args, _engine| {
            expect(args, 2)?;
            let js = engines_for_call.engine(integer(&args[0])?)?;
            let function = handle(&args[1])?;
            let call_args = match args.get(2).and_then(Value::seq_items) {
                Some(items) => items
                    .iter()
                    .map(|item| js_arg(&js, item))
                    .collect::<Result<Vec<_>, _>>()?,
                None => Vec::new(),
            };
            let outcome = js.call(function, &call_args).map_err(js_error)?;
            outcome_value(&outcome)
        }),
    );

    let engines_for_call_this = engines.clone();
    base.set_fn(
        "js/call-this".into(),
        native("js/call-this", move |args, _engine| {
            expect(args, 4)?;
            let js = engines_for_call_this.engine(integer(&args[0])?)?;
            let receiver = handle(&args[1])?;
            let function = handle(&args[2])?;
            let call_args = match args.get(3).and_then(Value::seq_items) {
                Some(items) => items
                    .iter()
                    .map(|item| js_arg(&js, item))
                    .collect::<Result<Vec<_>, _>>()?,
                None => Vec::new(),
            };
            let outcome = js
                .call_with_this(receiver, function, &call_args)
                .map_err(js_error)?;
            outcome_value(&outcome)
        }),
    );

    let engines_for_get = engines.clone();
    base.set_fn(
        "js/get".into(),
        native("js/get", move |args, _| {
            expect(args, 3)?;
            let js = engines_for_get.engine(integer(&args[0])?)?;
            let outcome = js
                .get_property(handle(&args[1])?, &text(&args[2])?)
                .map_err(js_error)?;
            outcome_value(&outcome)
        }),
    );

    let engines_for_set = engines.clone();
    base.set_fn(
        "js/set".into(),
        native("js/set", move |args, _| {
            expect(args, 4)?;
            let js = engines_for_set.engine(integer(&args[0])?)?;
            let target = handle(&args[1])?;
            let value = js_arg(&js, &args[3])?;
            js.set_property(target, &text(&args[2])?, value)
                .map_err(js_error)?;
            Ok(Value::Nil)
        }),
    );

    // The handle-only face: a value that crossed as `#js<engine>:<slot>`
    // names its own realm, so these entries take the handle alone — the
    // embedded engine id scopes the authority, and a `js/new` engine and
    // a vendored one are addressed the same way. Every entry re-checks
    // the `js` grant, fail closed.
    let engines_for_handle_type = engines.clone();
    let ctx_for_handle_type = Rc::clone(&ctx);
    base.set_fn(
        "js/handle-type".into(),
        native("js/handle-type", move |args, _| {
            require_js_capability(&ctx_for_handle_type)?;
            expect(args, 1)?;
            let (js, handle) = handle_target(&engines_for_handle_type, &args[0])?;
            let kind = js.handle_type(handle).map_err(js_error)?;
            Ok(Value::Keyword(kind.keyword().into()))
        }),
    );

    let engines_for_handle_get = engines.clone();
    let ctx_for_handle_get = Rc::clone(&ctx);
    base.set_fn(
        "js/handle-get".into(),
        native("js/handle-get", move |args, _| {
            require_js_capability(&ctx_for_handle_get)?;
            expect(args, 2)?;
            let (js, handle) = handle_target(&engines_for_handle_get, &args[0])?;
            let outcome = js
                .get_property(handle, &member_key(&args[1])?)
                .map_err(js_error)?;
            outcome_value(&outcome)
        }),
    );

    let engines_for_handle_set = engines.clone();
    let ctx_for_handle_set = Rc::clone(&ctx);
    base.set_fn(
        "js/handle-set".into(),
        native("js/handle-set", move |args, _| {
            require_js_capability(&ctx_for_handle_set)?;
            expect(args, 3)?;
            let (js, handle) = handle_target(&engines_for_handle_set, &args[0])?;
            let value = js_arg(&js, &args[2])?;
            js.set_property(handle, &member_key(&args[1])?, value)
                .map_err(js_error)?;
            Ok(Value::Nil)
        }),
    );

    let engines_for_handle_call = engines.clone();
    let ctx_for_handle_call = Rc::clone(&ctx);
    base.set_fn(
        "js/handle-call".into(),
        native("js/handle-call", move |args, _| {
            require_js_capability(&ctx_for_handle_call)?;
            expect(args, 1)?;
            let (js, handle) = handle_target(&engines_for_handle_call, &args[0])?;
            let call_args = match args.get(1) {
                Some(value) => value
                    .seq_items()
                    .ok_or_else(|| EvalError::type_error("vector", value.value_type()))?
                    .iter()
                    .map(|item| js_arg(&js, item))
                    .collect::<Result<Vec<_>, _>>()?,
                None => Vec::new(),
            };
            let outcome = js.call_handle(handle, &call_args).map_err(js_error)?;
            outcome_value(&outcome)
        }),
    );

    let engines_for_handle_length = engines.clone();
    let ctx_for_handle_length = Rc::clone(&ctx);
    base.set_fn(
        "js/handle-length".into(),
        native("js/handle-length", move |args, _| {
            require_js_capability(&ctx_for_handle_length)?;
            expect(args, 1)?;
            let (js, handle) = handle_target(&engines_for_handle_length, &args[0])?;
            let outcome = js.get_property(handle, "length").map_err(js_error)?;
            outcome_value(&outcome)
        }),
    );

    let engines_for_handle_keys = engines.clone();
    let ctx_for_handle_keys = Rc::clone(&ctx);
    base.set_fn(
        "js/handle-keys".into(),
        native("js/handle-keys", move |args, _| {
            require_js_capability(&ctx_for_handle_keys)?;
            expect(args, 1)?;
            let (js, handle) = handle_target(&engines_for_handle_keys, &args[0])?;
            let keys = js.handle_keys(handle).map_err(js_error)?;
            Ok(Value::Vector(std::sync::Arc::new(
                keys.into_iter()
                    .map(|key| Value::String(key.into()))
                    .collect(),
            )))
        }),
    );

    let engines_for_handle_json = engines.clone();
    let ctx_for_handle_json = Rc::clone(&ctx);
    base.set_fn(
        "js/handle-json".into(),
        native("js/handle-json", move |args, _| {
            require_js_capability(&ctx_for_handle_json)?;
            expect(args, 1)?;
            let (js, handle) = handle_target(&engines_for_handle_json, &args[0])?;
            Ok(Value::String(
                js.handle_json(handle).map_err(js_error)?.into(),
            ))
        }),
    );

    let engines_for_handle_release = engines.clone();
    let ctx_for_handle_release = Rc::clone(&ctx);
    base.set_fn(
        "js/handle-release".into(),
        native("js/handle-release", move |args, _| {
            require_js_capability(&ctx_for_handle_release)?;
            expect(args, 1)?;
            let (js, handle) = handle_target(&engines_for_handle_release, &args[0])?;
            js.release(handle).map_err(js_error)?;
            Ok(Value::Nil)
        }),
    );

    // js/on registers a Zio closure as a JS function. The callback is
    // synchronous: a JS promise around it is the caller's business.
    let engines_for_on = engines.clone();
    let ctx_for_callbacks = Rc::clone(&ctx);
    base.set_fn(
        "js/on".into(),
        native("js/on", move |args, _engine| {
            expect(args, 3)?;
            let js = engines_for_on.engine(integer(&args[0])?)?;
            let name = text(&args[1])?;
            let callback = args[2].clone();
            // The callback owns the context it re-enters.
            let ctx_engine = Rc::clone(&ctx_for_callbacks);
            js.register_callback(&name, move |call_args| {
                // ADR-065 / ADR-079 §9.1: the registered-callback domain
                // is a continuation barrier. The callback's dynamic
                // range — the JS call into Zio and back — is the domain:
                // a continuation captured inside it is marked (gate 1)
                // and may not be invoked after the callback returned
                // (gate 2, refused as `:js-callback`).
                let _domain = zio_core::barrier::enter(zio_core::barrier::Boundary::JsCallback);
                let mut zio_args = Vec::new();
                for arg in call_args {
                    zio_args.push(zio_value(arg));
                }
                let engine: &dyn zio_core::context::EvalEngine = &*ctx_engine;
                let value = match apply(callback.clone(), zio_args, engine)
                    .map_err(|error| BoundaryError::new(error.to_string()))?
                {
                    zio_core::special::TailResult::Value(value) => value,
                    _ => Value::Nil,
                };
                match value {
                    Value::Integer(inner) => Ok(JsArg::Int(inner)),
                    Value::Float(inner) => Ok(JsArg::Float(inner)),
                    Value::Boolean(inner) => Ok(JsArg::Bool(inner)),
                    Value::String(inner) => Ok(JsArg::String(inner.as_str().to_owned())),
                    Value::Nil => Ok(JsArg::Undefined),
                    other => Err(BoundaryError::new(format!(
                        "callback returned {}, which has no JS form",
                        other.value_type()
                    ))),
                }
            })
            .map_err(js_error)?;
            Ok(Value::Integer(js.id() as i64))
        }),
    );

    // ADR-090 managed blocks: `(js/block-compile params body span?)`
    // compiles the body once (the same validated signature and body
    // reuse the same compiled module) and returns a function value the
    // expansion can bind. Arguments cross at call time through the
    // value bridge — never spliced into the source — and failures are
    // anchored to the body's own span when the caller supplies one.
    let engines_for_block = engines.clone();
    // Weak on purpose (the same context-upgrade route the default
    // handler uses): the native lands in the context's env and defsite
    // lane, so a strong `Rc` capture would cycle context → env →
    // native → context and pin the session.
    let ctx_for_compile = Rc::downgrade(&ctx);
    let js_block_compile_native = Arc::new(NativeFn::new("js/block-compile", move |args, _| {
        let ctx = ctx_for_compile
            .upgrade()
            .ok_or_else(|| EvalError::custom("the JS block host context is gone"))?;
        require_js_capability(&ctx)?;
        expect(args, 2)?;
        if args.len() > 3 {
            return Err(EvalError::wrong_arg_count_range(2, 3, args.len()));
        }
        let params = block_params(&args[0])?;
        let body = text(&args[1])?;
        let span = body_span(args.get(2), &ctx)?;
        let engine = engines_for_block.block_engine()?;
        let block = engine
            .compile_block(&params, &body)
            .map_err(|failure| block_failure_error(failure, span, &ctx))?;
        Ok(block_callable(engine, block, span, &ctx))
    }));
    // The public binding stays the ordinary user-callable API, rebindable
    // like any fn. The trusted runtime route for the default assembly is
    // separate: the native also binds in the PRELUDE tier's private
    // defsite lane under the fixed host-reserved key
    // (`MANAGED_BLOCK_LANE_KEY`, ADR-087 定义处卫生). The prelude tier is
    // the outermost env (ADR-098 决定 3) — the one tier a module env hangs
    // under — so a module body reaches the host-authorized lane while
    // still inheriting nothing from the requiring scope: ordinary REPL
    // values, functions, macros and public rebinds stay on the user root
    // and never cross. Plain symbol resolution never consults the lane,
    // source cannot spell a lane key (the lexer terminates atoms at the
    // marker), and only a `Value::DsRef` — minted by this host-side
    // registration, never constructible from source or public natives —
    // addresses it. The key being fixed is what makes a compiled wire
    // portable across fresh registered contexts; without this registration
    // the lane does not exist in any tier and the marker stays fail-closed.
    // The grant is still re-checked on every call and load.
    let lane_key = MANAGED_BLOCK_LANE_KEY;
    base.set_defsite(
        lane_key,
        Some(Value::NativeFunction(Arc::clone(&js_block_compile_native))),
        None,
    );
    base.set_fn(
        "js/block-compile".into(),
        Value::NativeFunction(js_block_compile_native),
    );
    // ADR-090 relocation: `(js/block-load digest span?)` loads a block
    // artifact the *host* vouched for out of band. Zio code names a
    // digest and can never supply bytes — the table is written only
    // through [`BlockHost`], and loading re-verifies the digest
    // against the bytes before QuickJS sees any of it. The grant is
    // checked here and on every call of the returned callable, fail
    // closed: revoking it refuses the loaded block at the call path.
    let engines_for_load = engines.clone();
    let ctx_for_load = Rc::clone(&ctx);
    base.set_fn(
        "js/block-load".into(),
        native("js/block-load", move |args, _| {
            require_js_capability(&ctx_for_load)?;
            if args.is_empty() || args.len() > 2 {
                return Err(EvalError::wrong_arg_count_range(1, 2, args.len()));
            }
            let digest = text(&args[0])?;
            let span = body_span(args.get(1), &ctx_for_load)?;
            let artifact = engines_for_load
                .trusted_blocks
                .borrow()
                .get(&digest)
                .cloned()
                .ok_or_else(|| {
                    EvalError::invalid_form(format!(
                        "no host-vouched foreign block artifact for digest {digest}"
                    ))
                })?;
            let engine = engines_for_load.block_engine()?;
            let block = engine
                .load_block_artifact(&artifact)
                .map_err(|failure| block_failure_error(failure, span, &ctx_for_load))?;
            Ok(block_callable(engine, block, span, &ctx_for_load))
        }),
    );

    // ADR-087 D6 / R-FFI-11: the `.` mechanism macro's thin primitives.
    // Every host bridge registers the same three-name protocol —
    // `ffi/get`, `ffi/set!`, `ffi/invoke` — over its own handles, so a
    // `.` expansion is host-independent and this stdlib stays bridge-
    // free. Here they wrap the engine's existing property and
    // receiver-bound call paths — no new crossing rules — and the
    // JsEngine grant gates every entry, fail closed, checked on each
    // call so a mid-session revocation refuses the hit path too.
    let engines_for_ffi_get = engines.clone();
    let ctx_for_ffi_get = Rc::clone(&ctx);
    base.set_fn(
        "ffi/get".into(),
        native("ffi/get", move |args, _| {
            require_js_capability(&ctx_for_ffi_get)?;
            expect(args, 2)?;
            let target = handle(&args[0])?;
            let js = engines_for_ffi_get.engine(target.engine as i64)?;
            let outcome = js
                .get_property(target, &text(&args[1])?)
                .map_err(js_error)?;
            outcome_value(&outcome)
        }),
    );

    let engines_for_ffi_set = engines.clone();
    let ctx_for_ffi_set = Rc::clone(&ctx);
    base.set_fn(
        "ffi/set!".into(),
        native("ffi/set!", move |args, _| {
            require_js_capability(&ctx_for_ffi_set)?;
            expect(args, 3)?;
            let target = handle(&args[0])?;
            let js = engines_for_ffi_set.engine(target.engine as i64)?;
            let value = js_arg(&js, &args[2])?;
            js.set_property(target, &text(&args[1])?, value)
                .map_err(js_error)?;
            Ok(Value::Nil)
        }),
    );

    // The receiver-bound call: the property is read to its function
    // value and invoked with the object it was read from as `this` —
    // the way JS reached it, so `this`-sensitive methods see their
    // receiver. A non-function member is refused by name instead of
    // surfacing as the engine's own call failure.
    let engines_for_ffi_invoke = engines.clone();
    let ctx_for_ffi_invoke = Rc::clone(&ctx);
    base.set_fn(
        "ffi/invoke".into(),
        native("ffi/invoke", move |args, _| {
            require_js_capability(&ctx_for_ffi_invoke)?;
            expect(args, 2)?;
            let receiver = handle(&args[0])?;
            let js = engines_for_ffi_invoke.engine(receiver.engine as i64)?;
            let name = text(&args[1])?;
            let outcome = js.get_property(receiver, &name).map_err(js_error)?;
            let function = match outcome {
                JsOutcome::Handle(function) => function,
                _ => {
                    return Err(EvalError::invalid_form(format!(
                        "(ffi/invoke …) needs {name} to be a function member, got a plain value"
                    )));
                }
            };
            let call_args = args[2..]
                .iter()
                .map(|item| js_arg(&js, item))
                .collect::<Result<Vec<_>, EvalError>>()?;
            let outcome = js
                .call_with_this(receiver, function, &call_args)
                .map_err(js_error)?;
            outcome_value(&outcome)
        }),
    );

    // (ffi/new ctor arg…) — the thin construction primitive: the real
    // QuickJS `new` path over the engine's own handle, capability-gated
    // like every crossing.
    let engines_for_ffi_new = engines.clone();
    let ctx_for_ffi_new = Rc::clone(&ctx);
    base.set_fn(
        "ffi/new".into(),
        native("ffi/new", move |args, _| {
            require_js_capability(&ctx_for_ffi_new)?;
            expect(args, 1)?;
            let target = handle(&args[0])?;
            let js = engines_for_ffi_new.engine(target.engine as i64)?;
            let js_args = args[1..]
                .iter()
                .map(|item| js_arg(&js, item))
                .collect::<Result<Vec<_>, EvalError>>()?;
            let outcome = js.construct(target, &js_args).map_err(js_error)?;
            outcome_value(&outcome)
        }),
    );

    // (ffi/bind target name) — the thin bind primitive behind
    // #'(. target … name): the method VALUE is read once at reference
    // time and the returned callable carries both it and the receiver,
    // so a later property write never rebinds — true JS-bind
    // semantics. Every call re-checks the grant, fail closed.
    let engines_for_ffi_bind = engines.clone();
    let ctx_for_ffi_bind = Rc::clone(&ctx);
    base.set_fn(
        "ffi/bind".into(),
        native("ffi/bind", move |args, _| {
            require_js_capability(&ctx_for_ffi_bind)?;
            expect(args, 2)?;
            let receiver = handle(&args[0])?;
            let js = engines_for_ffi_bind.engine(receiver.engine as i64)?;
            let name = text(&args[1])?;
            let outcome = js.get_property(receiver, &name).map_err(js_error)?;
            let function = match outcome {
                JsOutcome::Handle(function) => function,
                _ => {
                    return Err(EvalError::invalid_form(format!(
                        "(ffi/bind …) needs {name} to be a function member, got a plain value"
                    )));
                }
            };
            let engines = engines_for_ffi_bind.clone();
            let ctx = Rc::clone(&ctx_for_ffi_bind);
            Ok(native("ffi/bound-method", move |call_args, _| {
                require_js_capability(&ctx)?;
                let js = engines.engine(receiver.engine as i64)?;
                let js_args = call_args
                    .iter()
                    .map(|item| js_arg(&js, item))
                    .collect::<Result<Vec<_>, EvalError>>()?;
                let outcome = js
                    .call_with_this(receiver, function, &js_args)
                    .map_err(js_error)?;
                outcome_value(&outcome)
            }))
        }),
    );

    // ADR-090 §2.1 模块默认装配: the host's default `js` tag handler,
    // installed into the context's host-only typed registry — no
    // `js/*` binding and no env name reaches it, so a program cannot
    // forge it. A bare `#!<js (params)> body <!js>#` then assembles through
    // the same managed realm and compile bridge `js/block-compile`
    // uses, while a lexical `with-syntax` / `with-assembly` frame
    // still outranks the default.
    // Weak on purpose: the native is stored on the context (the
    // host-only tag-default registry), so a strong `Rc` capture would
    // cycle context → registry → closure → context and pin the session.
    // The pre-existing `js/*` binding closures hold the same kind of
    // strong context reference (the same cycle shape); migrating those
    // is a separate end-to-end teardown decision, not silently changed
    // here. The lane key is the fixed host-reserved spelling, captured
    // by value — no shared mutable field.
    let engines_for_default = engines.clone();
    let ctx_for_default = Rc::downgrade(&ctx);
    let lane_key_for_default = MANAGED_BLOCK_LANE_KEY.to_string();
    let native = Arc::new(NativeFn::new("js-default-block", move |args, _| {
        let ctx = ctx_for_default
            .upgrade()
            .ok_or_else(|| EvalError::custom("the JS block host context is gone"))?;
        default_block_expansion(&ctx, &engines_for_default, &lane_key_for_default, args)
    }));
    ctx.set_tag_default("js", Value::NativeFunction(native));
    BlockHost { engines }
}

/// The host's trusted handle onto a registered context's managed block
/// realm (ADR-090 relocation): the trusted compile stage and the
/// host-vouching channel. No `js/*` binding reaches any of this —
/// Zio code cannot mint artifacts or vouch digests; only the embedding
/// host can, out of band.
pub struct BlockHost {
    engines: Engines,
}

impl BlockHost {
    /// The trusted compile stage: compile (or reuse) the block in this
    /// session's managed realm and return its artifact bytes. A block
    /// the session already compiled through `js/block-compile` is a
    /// cache hit — the artifact is exactly what that session runs.
    pub fn block_artifact(&self, params: &[&str], body: &str) -> Result<Vec<u8>, EvalError> {
        let engine = self.engines.block_engine()?;
        let params: Vec<String> = params.iter().map(|name| name.to_string()).collect();
        let block = engine.compile_block(&params, body).map_err(|failure| {
            EvalError::invalid_form(format!("cannot compile the block artifact: {failure}"))
        })?;
        Ok(encode_artifact(&block))
    }

    /// Vouch an artifact under the digest the host vouches for — the
    /// digest from the host's own verified lock, a channel the artifact
    /// bytes never write to. The two channels stay apart: bytes that do
    /// not match the vouched digest are stored under it all the same
    /// and refuse at load, before QuickJS sees any of the bytecode.
    pub fn trust(&self, artifact: TrustedBlockArtifact) {
        self.engines
            .trusted_blocks
            .borrow_mut()
            .insert(artifact.expected_sha256().to_string(), artifact);
    }
}

/// The Zio callable a compiled block becomes: the grant is re-checked
/// on every call path, and failures anchor to the use site's span —
/// the span belongs to the point of use, never to the artifact.
fn block_callable(
    engine: Rc<Engine>,
    block: CompiledBlock,
    span: Option<Span>,
    ctx: &Rc<EvalContext>,
) -> Value {
    let ctx = Rc::clone(ctx);
    Value::NativeFunction(Arc::new(NativeFn::new("js-block", move |call_args, _| {
        require_js_capability(&ctx)?;
        let js_args = call_args
            .iter()
            .map(|item| js_arg(&engine, item))
            .collect::<Result<Vec<_>, EvalError>>()?;
        let outcome = engine
            .call_block(&block, &js_args)
            .map_err(|failure| block_failure_error(failure, span, &ctx))?;
        outcome_value(&outcome)
    })))
}

/// `js/*` bindings are interpreter-local (they capture a `Rc` engine
/// table), so their native closures are `'static` but single-threaded.
fn native(
    name: &str,
    body: impl Fn(&[Value], &dyn zio_core::context::EvalEngine) -> Result<Value, EvalError> + 'static,
) -> Value {
    Value::NativeFunction(Arc::new(NativeFn::new(name, move |args, engine| {
        body(&args, engine)
    })))
}

fn expect(args: &[Value], minimum: usize) -> Result<(), EvalError> {
    if args.len() < minimum {
        return Err(EvalError::wrong_arg_count(minimum, args.len()));
    }
    Ok(())
}

fn integer(value: &Value) -> Result<i64, EvalError> {
    match value {
        Value::Integer(inner) => Ok(*inner),
        other => Err(EvalError::type_error("integer", other.value_type())),
    }
}

fn text(value: &Value) -> Result<String, EvalError> {
    match value {
        Value::String(inner) => Ok(inner.as_str().to_owned()),
        other => Err(EvalError::type_error("string", other.value_type())),
    }
}

/// Handles travel as `#js<engine>:<slot>` strings. The engine id in the
/// handle is what makes cross-engine use fail loudly instead of quietly.
fn parse_handle(raw: &str) -> Option<Handle> {
    let rest = raw.strip_prefix("#js")?;
    let (engine, slot) = rest.split_once(':')?;
    Some(Handle {
        engine: engine.parse().ok()?,
        slot: slot.parse().ok()?,
    })
}

fn handle(value: &Value) -> Result<Handle, EvalError> {
    let raw = text(value)?;
    parse_handle(&raw).ok_or_else(|| EvalError::invalid_form(format!("{raw} is not a JS handle")))
}

/// Resolve a handle string to the engine it names. The engine id inside
/// the handle is the whole authority: an engine this session never
/// registered is refused by name, and a handle the caller already
/// released is a typed `invalid-input`.
fn handle_target(engines: &Engines, value: &Value) -> Result<(Rc<Engine>, Handle), EvalError> {
    let handle = handle(value)?;
    let engine = engines.engine(handle.engine as i64)?;
    if engine.is_released(handle) {
        return Err(EvalError::custom(format!(
            "invalid-input: the handle #js{}:{} was released",
            handle.engine, handle.slot
        )));
    }
    Ok((engine, handle))
}

/// A member key: a string names the member, an integer is an index (an
/// array index is the own property JS spells in decimal).
fn member_key(value: &Value) -> Result<String, EvalError> {
    match value {
        Value::String(inner) => Ok(inner.as_str().to_owned()),
        Value::Integer(index) => Ok(index.to_string()),
        other => Err(EvalError::type_error(
            "string or integer",
            other.value_type(),
        )),
    }
}

fn js_error(error: BoundaryError) -> EvalError {
    EvalError::custom(error.message().to_string())
}

fn outcome_value(outcome: &JsOutcome) -> Result<Value, EvalError> {
    Ok(match outcome {
        JsOutcome::Nothing => Value::Nil,
        JsOutcome::Bool(inner) => Value::Boolean(*inner),
        JsOutcome::Integer(inner) | JsOutcome::BigInt(inner) => Value::Integer(*inner),
        JsOutcome::Float(inner) => Value::Float(*inner),
        JsOutcome::String(inner) => Value::String(inner.as_str().into()),
        JsOutcome::Handle(handle) => {
            Value::String(format!("#js{}:{}", handle.engine(), handle.slot()).into())
        }
    })
}
/// A Zio value crossing into JS as a boundary argument.
///
/// The five scalar forms cross directly. A *proper list* or a
/// *vector* crosses as a JS array and a *plain map* as a JS object
/// whose keys are ordinary own data properties — the mapping is a
/// value conversion, never a source serialization: no `eval`, no
/// string splicing, no `JSON.parse` of a rendered value. A key like
/// `__proto__` or `constructor` is therefore data like any other key.
///
/// A string of the exact `#js<engine>:<slot>` shape is a handle of the
/// engine performing the call: it crosses as the object it names, so a
/// value that came back from JS goes back in with its identity intact.
/// A handle of another engine is refused by name — no cross-engine
/// indexing.
///
/// Everything else (a function, a continuation, a dotted list, a set)
/// has no JS argument form and is refused by name.
fn js_arg(engine: &Engine, value: &Value) -> Result<JsArg, EvalError> {
    js_arg_at(engine, value, 0)
}

/// The recursive half of [`js_arg`]: `depth` bounds the nesting so
/// a pathological input cannot exhaust the engine's stack.
fn js_arg_at(engine: &Engine, value: &Value, depth: usize) -> Result<JsArg, EvalError> {
    if depth > crate::MAX_ARG_DEPTH {
        return Err(EvalError::invalid_form(format!(
            "the value nests deeper than the JS boundary allows ({} levels)",
            crate::MAX_ARG_DEPTH
        )));
    }
    Ok(match value {
        Value::Integer(inner) => JsArg::Int(*inner),
        Value::Float(inner) => JsArg::Float(*inner),
        Value::Boolean(inner) => JsArg::Bool(*inner),
        Value::Nil => JsArg::Null,
        Value::String(inner) => match parse_handle(inner) {
            Some(handle) if handle.engine == engine.id() => JsArg::Handle(handle),
            Some(handle) => {
                return Err(EvalError::invalid_form(format!(
                    "the handle {inner} belongs to engine {} and cannot cross into engine {}",
                    handle.engine,
                    engine.id()
                )));
            }
            None => JsArg::String(inner.as_str().to_owned()),
        },
        // Only a *proper* list has an array form; a dotted list's
        // tail is a value the JS array cannot carry.
        Value::List(pair) if pair.tail.is_none() => {
            JsArg::List(js_elements(engine, pair.items.iter(), depth)?)
        }
        Value::List(_) => {
            return Err(EvalError::invalid_form(
                "an improper list has no JS argument form",
            ));
        }
        Value::Vector(items) => JsArg::List(js_elements(engine, items.iter(), depth)?),
        Value::Map(entries) => {
            let mut seen = std::collections::HashSet::with_capacity(entries.len());
            let mut members: Vec<(String, JsArg)> = Vec::with_capacity(entries.len());
            for (key, item) in entries.iter() {
                // A JS object key is always a string; a Zio map key is
                // a name, so only the two name forms have a key form.
                let key = match key {
                    Value::String(name) => name.as_str().to_owned(),
                    Value::Keyword(name) => name.as_str().to_owned(),
                    other => {
                        return Err(EvalError::invalid_form(format!(
                            "a JS object key must be a string or a keyword, got {}",
                            other.value_type()
                        )));
                    }
                };
                // `:a` and `"a"` are distinct Zio keys but one JS key:
                // letting the second overwrite the first would lose a
                // value, so the collision is refused by name.
                if !seen.insert(key.clone()) {
                    return Err(EvalError::invalid_form(format!(
                        "two map keys normalize to the same JS key: {key}"
                    )));
                }
                members.push((key, js_arg_at(engine, item, depth + 1)?));
            }
            JsArg::Object(members)
        }
        other => {
            return Err(EvalError::invalid_form(format!(
                "{} has no JS argument form",
                other.value_type()
            )));
        }
    })
}

/// One sequence level: the shared body of the proper-list and vector
/// arms, so both cross by exactly the same rule.
fn js_elements<'a>(
    engine: &Engine,
    items: impl IntoIterator<Item = &'a Value>,
    depth: usize,
) -> Result<Vec<JsArg>, EvalError> {
    items
        .into_iter()
        .map(|item| js_arg_at(engine, item, depth + 1))
        .collect()
}

/// A JS argument crossing back into Zio. The composite forms are the
/// inverse of the argument mapping: an array is a vector, an object
/// is a map. The engine's callback face only ever produces the
/// scalar forms, so these arms are the inverse for completeness.
fn zio_value(arg: &JsArg) -> Value {
    match arg {
        JsArg::Int(inner) => Value::Integer(*inner),
        JsArg::Float(inner) => Value::Float(*inner),
        JsArg::Bool(inner) => Value::Boolean(*inner),
        JsArg::String(inner) => Value::String(inner.as_str().into()),
        JsArg::Undefined => Value::Nil,
        JsArg::Handle(handle) => {
            Value::String(format!("#js{}:{}", handle.engine, handle.slot).into())
        }
        JsArg::Null => Value::Nil,
        JsArg::List(items) => {
            Value::Vector(std::sync::Arc::new(items.iter().map(zio_value).collect()))
        }
        JsArg::Object(entries) => {
            let mut map = zio_core::im::HashMap::new();
            for (key, item) in entries {
                map.insert(Value::String(key.as_str().into()), zio_value(item));
            }
            Value::Map(Arc::new(map))
        }
    }
}

/// ADR-090: the managed block entry is capability-gated and fails
/// closed. The grant is checked at every entry — compile and each
/// call — so revoking it after warm-up refuses on the hit path too.
fn require_js_capability(ctx: &EvalContext) -> Result<(), EvalError> {
    if ctx.has_capability(Capability::JsEngine) {
        Ok(())
    } else {
        Err(EvalError::capability_denied("JsEngine"))
    }
}

/// ADR-090 §2.1: the default `js` tag handler the host registry holds.
/// The `%raw-block` seam applies it at COMPILE time with the block's own
/// `(tag params body provenance)` data, and the returned datum — never
/// the body — is what compiles.
///
/// Under the `JsEngine` grant it drives the body through the same
/// content-addressed compile bridge `js/block-compile` uses, so a bad
/// body is a compile-time diagnostic anchored to the body's own span,
/// and the runtime bind of the expansion below is a cache hit over the
/// warmed compile. Without the grant nothing warms: the refusal is typed
/// (`capability-denied` JsEngine) at the block's compile time, and a
/// warm cache never serves an unauthorized call — every runtime path
/// re-checks the grant, fail closed (ADR-090 §3.3).
///
/// The boundary this default provides is session-only managed compile:
/// the callable lives in this session's QuickJS realm and does not
/// enter the portable image wire. Relocation across sessions and
/// artifacts is the separate host-vouched digest channel —
/// [`BlockHost::block_artifact`] plus [`BlockHost::trust`] plus
/// `js/block-load` — which re-verifies the digest against the bytes
/// before QuickJS sees any of it and re-checks the grant on load and
/// every call.
fn default_block_expansion(
    ctx: &Rc<EvalContext>,
    engines: &Engines,
    lane_key: &str,
    args: &[Value],
) -> Result<Value, EvalError> {
    // Refuse unauthorized warm/cached before anything compiles. The
    // expansion's runtime route is the private defsite lane (see
    // `register`), so a program's rebind of the public
    // `js/block-compile` spelling — before or after this compiles, in a
    // local flet or at the root — never rewires the default lane; the
    // lexical `with-syntax` handler remains the supported override.
    require_js_capability(ctx)?;
    let params = match &args[1] {
        Value::Nil => Vec::new(),
        value => block_params(value)?,
    };
    let Value::String(body) = &args[2] else {
        return Err(EvalError::type_error(
            "raw block body string",
            args[2].value_type(),
        ));
    };
    // The compile-time anchor is the provenance map's `:body` half; the
    // same map, rewritten into the `:source-id` shape `js/block-compile`
    // reads, rides the expansion so runtime failures keep anchoring.
    let span = provenance_body_span(&args[3], ctx)?;
    let engine = engines.block_engine()?;
    engine
        .compile_block(&params, body)
        .map_err(|failure| block_failure_error(failure, span, ctx))?;
    // The expansion quotes the params datum verbatim — `nil` reads as
    // the parameterless shape, a list as the names — so nothing in it
    // ever compiles as a call.
    let quoted_params = Value::list(vec![Value::Symbol("quote".into()), args[1].clone()]);
    let mut expansion = Vec::new();
    expansion.push(Value::DsRef(lane_key.into()));
    expansion.push(quoted_params);
    expansion.push(args[2].clone());
    if let Some(span_map) = provenance_body_arg(&args[3]) {
        expansion.push(span_map);
    }
    Ok(Value::list(expansion))
}

/// The provenance map's `:body` half (`:source :start :end`) resolved
/// against the context's source map: the compile-time anchor for a
/// default-assembly failure. A missing body span stays `None` — the map
/// never invents offsets.
// The keys are `:keyword` identities and this rebuilt map is only read, so no
// key is ever mutated and its hash cannot change while it keys the map.
#[allow(clippy::mutable_key_type)]
fn provenance_body_span(value: &Value, ctx: &EvalContext) -> Result<Option<Span>, EvalError> {
    let Value::Map(map) = value else {
        return Err(EvalError::type_error(
            "block provenance map",
            value.value_type(),
        ));
    };
    // `:body` nil or absent is the no-span case (hand-assembled block
    // data carries none) — the map never invents offsets, so the anchor
    // simply stays `None`. Only a non-map provenance value is a shape
    // error.
    let body = match map.get(&Value::Keyword("body".into())) {
        Some(Value::Map(body)) => body
            .iter()
            .map(|(key, item)| (key.clone(), item.clone()))
            .collect::<std::collections::HashMap<_, _>>(),
        _ => return Ok(None),
    };
    let field = |name: &str| -> Result<usize, EvalError> {
        match body.get(&Value::Keyword(name.into())) {
            Some(Value::Integer(n)) if *n >= 0 => Ok(*n as usize),
            _ => Err(EvalError::invalid_form(format!(
                "the body span map needs an integer :{name}"
            ))),
        }
    };
    let source_id = field("source")?;
    let start = field("start")?;
    let end = field("end")?;
    let file = ctx.source_map.get(SourceId(source_id)).ok_or_else(|| {
        EvalError::invalid_form(format!(
            "the body span map names unknown source {source_id}"
        ))
    })?;
    if start > end || end > file.source.len() {
        return Err(EvalError::invalid_form(
            "the body span map does not fit its source",
        ));
    }
    Ok(Some(file.span(BytePos(start), BytePos(end))))
}

/// The expansion's span argument: the provenance map's `:body` half
/// rewritten into the `{:source-id n :start b :end e}` shape
/// `js/block-compile`'s span reader expects. `None` when the seam had no
/// body span, in which case the expansion keeps the two-argument shape.
// The keys are `:keyword` identities copied from the provenance map and never
// mutated, so the rebuilt map's hashes stay stable for its whole life.
#[allow(clippy::mutable_key_type)]
fn provenance_body_arg(value: &Value) -> Option<Value> {
    let body = provenance_body(value)?;
    let mut map = std::collections::HashMap::new();
    map.insert(
        Value::Keyword("source-id".into()),
        body.get(&Value::Keyword("source".into()))?.clone(),
    );
    map.insert(
        Value::Keyword("start".into()),
        body.get(&Value::Keyword("start".into()))?.clone(),
    );
    map.insert(
        Value::Keyword("end".into()),
        body.get(&Value::Keyword("end".into()))?.clone(),
    );
    Some(Value::Map(Arc::new(map.into())))
}

/// The `:body` half of the `%raw-block` provenance map, when it is a
/// span map at all.
fn provenance_body(value: &Value) -> Option<std::collections::HashMap<Value, Value>> {
    match value {
        Value::Map(map) => match map.get(&Value::Keyword("body".into()))? {
            Value::Map(body) => Some(
                body.iter()
                    .map(|(key, item)| (key.clone(), item.clone()))
                    .collect(),
            ),
            _ => None,
        },
        _ => None,
    }
}

/// The block's parameter names: symbols, keywords or strings.
fn block_params(value: &Value) -> Result<Vec<String>, EvalError> {
    // `nil` is the parameterless shape: the reader gives a parameterless
    // raw block a nil params node, and the default assembly quotes it
    // through to `js/block-compile` verbatim.
    let items = match value {
        Value::Nil => return Ok(Vec::new()),
        Value::List(pair) => &pair.items,
        Value::Vector(items) => items,
        other => return Err(EvalError::type_error("parameter list", other.value_type())),
    };
    items
        .iter()
        .map(|item| match item {
            Value::String(inner) => Ok(inner.as_str().to_owned()),
            Value::Symbol(inner) | Value::Keyword(inner) => Ok(inner.as_str().to_owned()),
            other => Err(EvalError::type_error("parameter name", other.value_type())),
        })
        .collect()
}

/// The block body's own span in the Zio source, reported by the caller
/// (the tag expansion) as `{:source-id n :start b :end e}`. With it,
/// every block failure is anchored to the original body span; without
/// it, failures still carry body-relative positions in their message.
fn body_span(value: Option<&Value>, ctx: &EvalContext) -> Result<Option<Span>, EvalError> {
    let Some(value) = value else {
        return Ok(None);
    };
    if matches!(value, Value::Nil) {
        return Ok(None);
    }
    let Value::Map(map) = value else {
        return Err(EvalError::type_error("body span map", value.value_type()));
    };
    let field = |name: &str| -> Result<usize, EvalError> {
        match map.get(&Value::Keyword(name.into())) {
            Some(Value::Integer(n)) if *n >= 0 => Ok(*n as usize),
            _ => Err(EvalError::invalid_form(format!(
                "the body span map needs an integer :{name}"
            ))),
        }
    };
    let source_id = field("source-id")?;
    let start = field("start")?;
    let end = field("end")?;
    let file = ctx.source_map.get(SourceId(source_id)).ok_or_else(|| {
        EvalError::invalid_form(format!(
            "the body span map names unknown source {source_id}"
        ))
    })?;
    if start > end || end > file.source.len() {
        return Err(EvalError::invalid_form(
            "the body span map does not fit its source",
        ));
    }
    Ok(Some(file.span(BytePos(start), BytePos(end))))
}

/// A block failure becomes a Zio error. The body-relative position is
/// always in the message, and with a body span the error is anchored to
/// the original body: to the failing line's start within it when the
/// engine mapped a position (ADR-090: 错误对原始 body span), to the
/// whole body otherwise.
fn block_failure_error(failure: BlockFailure, span: Option<Span>, ctx: &EvalContext) -> EvalError {
    let message = match failure.position {
        Some(position) => format!(
            "js-block {} error at body line {}, column {}, byte offset {}: {}",
            failure.kind.name(),
            position.line,
            position.column,
            position.offset,
            failure.message
        ),
        None => format!(
            "js-block {} error: {}",
            failure.kind.name(),
            failure.message
        ),
    };
    let anchor = match (span, failure.position) {
        (Some(body_span), Some(position)) => {
            let point = body_span.start.0.saturating_add(position.offset);
            match ctx.source_map.get(body_span.source_id) {
                // Resolve the anchored point's line/col through the
                // same source map the span came from.
                Some(file) if point <= file.source.len() => {
                    file.span(BytePos(point), BytePos(point))
                }
                _ => body_span,
            }
        }
        (Some(body_span), None) => body_span,
        (None, _) => return EvalError::custom(message),
    };
    EvalError::custom(message).with_span(anchor)
}

/// ADR-087 D4.3/D6: load one vendored ESM module into its own realm and
/// return its exports as Zio bindings. `verified` is the immutable
/// package snapshot the digest check produced (archive paths), `root`
/// the package root inside it: the realm's resolver and loader serve
/// the entry and every import from this snapshot alone — the engine
/// never re-reads a path. A function export becomes a callable that
/// captures the resolved JS function object once — a stable function
/// reference, invoked with the ESM-namespace `this` of `undefined` —
/// and re-checks the `JsEngine` grant on every call, fail closed.
/// Everything else crosses as a plain boundary value.
pub fn vendor_module_slots(
    ctx: &Rc<EvalContext>,
    verified: &std::collections::BTreeMap<std::path::PathBuf, Vec<u8>>,
    root: &std::path::Path,
    entry: &str,
) -> Result<Vec<(String, Value)>, EvalError> {
    require_js_capability(ctx)?;
    let mut files = std::collections::BTreeMap::new();
    for (path, bytes) in verified {
        let Some(relative) = path.strip_prefix(root).ok() else {
            continue; // outside the package root: not module surface
        };
        let Ok(source) = std::str::from_utf8(bytes) else {
            continue; // a non-UTF-8 payload is not a JS module surface
        };
        files.insert(relative.to_string_lossy().to_string(), source.to_string());
    }
    let source = files
        .get(entry)
        .ok_or_else(|| {
            EvalError::custom(format!(
                "the vendored entry {entry} is missing from the verified package"
            ))
        })?
        .clone();
    let engine = Rc::new(Engine::with_vendor_snapshot(files).map_err(js_error)?);
    // The vendored realm joins the session's engine table: its handles
    // resolve by the id they carry from the handle-only face, and the
    // table keeps the engine alive for the session.
    session_engines(ctx).add(Rc::clone(&engine))?;
    let namespace = engine.load_vendor_entry(entry, &source).map_err(js_error)?;
    let exports = engine.vendor_exports(namespace).map_err(js_error)?;
    let mut slots = Vec::with_capacity(exports.len());
    for (name, export) in exports {
        match export {
            crate::VendorExport::Function(handle) => {
                let engine = Rc::clone(&engine);
                let ctx = Rc::clone(ctx);
                slots.push((
                    name.clone(),
                    native(&format!("js/vendor:{name}"), move |call_args, _| {
                        require_js_capability(&ctx)?;
                        let js_args = call_args
                            .iter()
                            .map(|item| js_arg(&engine, item))
                            .collect::<Result<Vec<_>, EvalError>>()?;
                        let outcome = engine.call(handle, &js_args).map_err(js_error)?;
                        vendor_outcome_value(&ctx, &engine, &outcome)
                    }),
                ));
            }
            crate::VendorExport::Value(outcome) => {
                slots.push((name.clone(), outcome_value(&outcome)?));
            }
        }
    }
    Ok(slots)
}

/// ADR-087 D4.3/D6: a vendor call's result crosses as a callable when it
/// IS a function — a factory returning a closure hands the Zio caller a
/// real callable, not an opaque handle — and as a plain boundary value
/// otherwise. The grant is re-checked on every call of the returned
/// callable, fail closed.
fn vendor_outcome_value(
    ctx: &Rc<EvalContext>,
    engine: &Rc<Engine>,
    outcome: &JsOutcome,
) -> Result<Value, EvalError> {
    let JsOutcome::Handle(handle) = outcome else {
        return outcome_value(outcome);
    };
    let callable = match engine.handle_is_function(*handle) {
        Ok(true) => true,
        Ok(false) => false,
        Err(error) => return Err(js_error(error)),
    };
    if !callable {
        return outcome_value(outcome);
    }
    let engine = Rc::clone(engine);
    let ctx = Rc::clone(ctx);
    let handle = *handle;
    Ok(native("js/vendor:callable", move |call_args, _| {
        require_js_capability(&ctx)?;
        let js_args = call_args
            .iter()
            .map(|item| js_arg(&engine, item))
            .collect::<Result<Vec<_>, EvalError>>()?;
        let outcome = engine.call(handle, &js_args).map_err(js_error)?;
        vendor_outcome_value(&ctx, &engine, &outcome)
    }))
}

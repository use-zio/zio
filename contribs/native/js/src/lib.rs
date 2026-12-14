//! Native embedded JavaScript engine binding for Zio (QuickJS family,
//! rquickjs 0.11 — the maintained bellard-line bindings: the 0.14 fork
//! publishes no working Value/Function surface for this contract, and
//! the plain `quick-js` wrapper predates the interrupt and memory-limit
//! APIs this binding needs).
//!
//! One `Engine` owns one JS realm: a QuickJS runtime plus its context.
//! Handles carry their engine identity, so a value from engine A cannot
//! be used with engine B, and a handle dies with its engine. The engine
//! has no filesystem, network or process access — the host hands it
//! exactly what it hands over, plus the callbacks it registers.
//!
//! Crossing rules are explicit because JS and Zio disagree in ways that
//! silently corrupt data:
//!
//! - integers cross as i64; safe integers that arrive as floats come
//!   back as integers, and anything above 2^53 stays exact through
//!   BigInt — it never folds into a neighbouring integer;
//! - `undefined` and `null` both arrive as `nil`;
//! - non-finite numbers (NaN, ±Infinity) are refused by name;
//! - objects become opaque handles: mutation happens through the engine,
//!   never by copying a snapshot;
//! - promises are values, never awaited implicitly;
//! - runaway scripts are interrupted by the engine's interrupt handler
//!   and the heap is capped by its memory limit; both failures are
//!   named, and the context stays usable afterwards.

pub mod block;
pub mod interop;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rquickjs::{
    Context, Ctx, Module, Object, Persistent, Runtime, Value as JsValue,
    loader::{Loader, Resolver},
    module::Declared,
};

static NEXT_ENGINE: AtomicU64 = AtomicU64::new(1);

/// Why a boundary crossing failed, with the offending value named.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundaryError(String);

impl BoundaryError {
    pub fn new(message: impl Into<String>) -> Self {
        BoundaryError(message.into())
    }

    /// Public alias so embedders can raise a boundary error by name.
    pub fn from_message(message: impl Into<String>) -> Self {
        BoundaryError::new(message)
    }
    pub fn message(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for BoundaryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for BoundaryError {}

pub type Result<T, E = BoundaryError> = std::result::Result<T, E>;

const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

/// An opaque JS value living in its engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Handle {
    engine: u64,
    slot: u64,
}

impl Handle {
    pub fn engine(&self) -> u64 {
        self.engine
    }
    pub fn slot(&self) -> u64 {
        self.slot
    }
}

/// A Zio-shaped argument crossing into JS.
///
/// The composite forms are DATA, never source: a list crosses as a
/// JS array and a plain map as a JS object whose keys are ordinary
/// own properties. Nothing is ever spliced into a script, so a key
/// like `__proto__` or a value like `"; evil()"` stays data.
#[derive(Debug, Clone, PartialEq)]
pub enum JsArg {
    Int(i64),
    Float(f64),
    Bool(bool),
    String(String),
    Undefined,
    Null,
    /// A handle of the realm the call happens in: the object it names
    /// crosses as itself, so the JS side keeps identity — never a copy.
    Handle(Handle),
    /// A sequence: a JS array.
    List(Vec<JsArg>),
    /// A plain map: a JS object whose keys are own data properties.
    Object(Vec<(String, JsArg)>),
}

/// How deep a composite argument may nest. A collection crossing the
/// boundary is bounded so a pathological input cannot exhaust the
/// engine's stack (the crossing is recursive) — the ceiling is far
/// above any real payload and matches the reader's own nesting
/// ceiling.
pub const MAX_ARG_DEPTH: usize = 64;

/// The `js/handle-json` renderer. It walks the value it renders, so a
/// cycle is refused by name and a value nesting past the boundary
/// ceiling is refused before it can exhaust the engine's stack; the
/// text itself keeps `JSON.stringify`'s own semantics (functions and
/// `undefined` members are omitted, an array hole is `null`).
const JSON_HELPER: &str = r#"
(function (value, maxDepth) {
  var stack = [];
  function walk(node, depth) {
    if (depth > maxDepth) {
      return "the value nests deeper than the JSON boundary allows (" + maxDepth + " levels)";
    }
    if (node === null || typeof node !== "object") {
      return null;
    }
    if (stack.indexOf(node) >= 0) {
      return "the value has a cycle: JSON has no finite form for it";
    }
    stack.push(node);
    var problem = null;
    if (Array.isArray(node)) {
      for (var index = 0; index < node.length && problem === null; index += 1) {
        problem = walk(node[index], depth + 1);
      }
    } else {
      var keys = Object.keys(node);
      for (var at = 0; at < keys.length && problem === null; at += 1) {
        problem = walk(node[keys[at]], depth + 1);
      }
    }
    stack.pop();
    return problem;
  }
  var problem = walk(value, 0);
  if (problem !== null) {
    return { error: problem };
  }
  try {
    return { ok: JSON.stringify(value) };
  } catch (error) {
    return { error: String(error && error.message ? error.message : error) };
  }
})
"#;

/// What came back from the engine.
#[derive(Debug, Clone, PartialEq)]
pub enum JsOutcome {
    /// `undefined` or `null`.
    Nothing,
    Bool(bool),
    Integer(i64),
    Float(f64),
    /// A JS string: text data, not identity, so it crosses by value.
    String(String),
    /// An exact integer above the safe range, carried as BigInt.
    BigInt(i64),
    Handle(Handle),
}

/// The JS type behind a handle, as `js/handle-type` names it. The
/// spelling is the boundary's own naming, not a `typeof` answer: an
/// array is `:array`, and `:undefined` and `:null` stay distinct.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandleType {
    Undefined,
    Null,
    Boolean,
    Number,
    BigInt,
    String,
    Function,
    Object,
    Array,
}

impl HandleType {
    /// The Zio keyword text, without the leading colon.
    pub fn keyword(self) -> &'static str {
        match self {
            HandleType::Undefined => "undefined",
            HandleType::Null => "null",
            HandleType::Boolean => "boolean",
            HandleType::Number => "number",
            HandleType::BigInt => "bigint",
            HandleType::String => "string",
            HandleType::Function => "function",
            HandleType::Object => "object",
            HandleType::Array => "array",
        }
    }
}

/// One JS realm plus the handles it owns.
pub struct Engine {
    id: u64,
    // Declaration order is drop order: the context must die before the
    // runtime it was created from, and the handle slots are emptied in
    // `Drop` before either.
    context: Context,
    runtime: Runtime,
    context_lock: Mutex<()>,
    slots: Mutex<HashMap<u64, Persistent<JsValue<'static>>>>,
    /// Slots released explicitly (`js/handle-release`): a later use is
    /// named as a released handle, not as a slot that never existed.
    released: Mutex<HashSet<u64>>,
    /// The receiver each function handle was read from: a method called
    /// through `js/handle-call` keeps the `this` JS reached it with.
    receivers: Mutex<HashMap<u64, Handle>>,
    /// Content-addressed block cache: the same validated parameter
    /// signature and body compile exactly once per engine, and a
    /// loaded artifact joins the same cache.
    blocks: Mutex<HashMap<(Vec<String>, String), block::CompiledBlock>>,
    live: AtomicU64,
    deadline: Arc<Mutex<Option<Instant>>>,
    /// A host callback that failed since the last boundary crossing.
    /// QuickJS gives a native closure no way to raise a JS exception
    /// that the evaluator would report, so the failure is recorded here
    /// and raised on the Zio side: JS observes `undefined`, the host
    /// sees the error by name.
    callback_error: Arc<Mutex<Option<String>>>,
}

impl Drop for Engine {
    /// Persistent handles must die while the runtime is still alive:
    /// QuickJS asserts on a freed heap that still holds objects.
    fn drop(&mut self) {
        self.slots.get_mut().expect("slot map").clear();
    }
}

impl Engine {
    pub fn new() -> Result<Self> {
        let runtime = Runtime::new()
            .map_err(|error| BoundaryError::new(format!("cannot create a JS runtime: {error}")))?;
        let context = Context::full(&runtime)
            .map_err(|error| BoundaryError::new(format!("cannot create a JS context: {error}")))?;
        let engine = Engine {
            id: NEXT_ENGINE.fetch_add(1, Ordering::SeqCst),
            runtime,
            context,
            context_lock: Mutex::new(()),
            slots: Mutex::new(HashMap::new()),
            released: Mutex::new(HashSet::new()),
            receivers: Mutex::new(HashMap::new()),
            blocks: Mutex::new(HashMap::new()),
            live: AtomicU64::new(0),
            deadline: Arc::new(Mutex::new(None)),
            callback_error: Arc::new(Mutex::new(None)),
        };
        engine.install_interrupt();
        Ok(engine)
    }

    /// QuickJS asks the handler at its interrupt points; a passed
    /// deadline stops an infinite loop without touching the host.
    fn install_interrupt(&self) {
        let deadline = Arc::clone(&self.deadline);
        self.runtime
            .set_interrupt_handler(Some(Box::new(move || match deadline.lock() {
                Ok(guard) => guard.is_some_and(|limit| Instant::now() >= limit),
                Err(_) => false,
            })));
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    /// Interrupt any evaluation still running after `budget`.
    pub fn set_time_budget(&self, budget: Duration) {
        if let Ok(mut deadline) = self.deadline.lock() {
            *deadline = Some(Instant::now() + budget);
        }
    }

    /// Take the error a host callback left, if any.
    fn take_callback_error(&self) -> Result<(), BoundaryError> {
        match self.callback_error.lock() {
            Ok(mut slot) => match slot.take() {
                Some(message) => Err(BoundaryError::new(format!(
                    "host callback failed: {message}"
                ))),
                None => Ok(()),
            },
            Err(_) => Ok(()),
        }
    }

    /// Clear the deadline so later evaluations run freely.
    pub fn clear_time_budget(&self) {
        if let Ok(mut deadline) = self.deadline.lock() {
            *deadline = None;
        }
    }

    /// Cap the heap. Crossing the limit fails evaluation by name and
    /// the context survives.
    pub fn set_memory_limit(&self, bytes: usize) {
        self.runtime.set_memory_limit(bytes);
    }

    pub fn memory_usage(&self) -> usize {
        self.runtime.memory_usage().malloc_size as usize
    }

    fn intern<'js>(&self, ctx: &rquickjs::Ctx<'js>, value: JsValue<'js>) -> Handle {
        let slot = self.live.fetch_add(1, Ordering::SeqCst) + 1;
        self.slots
            .lock()
            .expect("slot map")
            .insert(slot, Persistent::save(ctx, value.clone()));
        Handle {
            engine: self.id,
            slot,
        }
    }

    fn resolve<'js>(&self, ctx: &rquickjs::Ctx<'js>, handle: Handle) -> Result<JsValue<'js>> {
        if handle.engine != self.id {
            return Err(BoundaryError::new(format!(
                "handle belongs to engine {} and cannot be used with engine {}",
                handle.engine, self.id
            )));
        }
        if self
            .released
            .lock()
            .expect("released set")
            .contains(&handle.slot)
        {
            return Err(BoundaryError::new(format!(
                "the handle #js{}:{} was released",
                handle.engine, handle.slot
            )));
        }
        let slot = self
            .slots
            .lock()
            .expect("slot map")
            .get(&handle.slot)
            .cloned()
            .ok_or_else(|| {
                BoundaryError::new(format!(
                    "handle {} is no longer live in engine {}",
                    handle.slot, self.id
                ))
            })?;
        slot.restore(ctx)
            .map_err(|error| BoundaryError::new(format!("handle {} is dead: {error}", handle.slot)))
    }

    pub fn live_handles(&self) -> usize {
        self.slots.lock().expect("slot map").len()
    }

    pub fn is_live(&self, handle: Handle) -> bool {
        handle.engine == self.id
            && self
                .slots
                .lock()
                .expect("slot map")
                .contains_key(&handle.slot)
    }

    /// Whether a handle refers to a JS function — a callable slot —
    /// rather than a plain object. A vendor export that RETURNS a
    /// function crosses as a callable too, so a Zio caller can hold it
    /// and call it, instead of receiving an opaque handle.
    pub fn handle_is_function(&self, handle: Handle) -> Result<bool> {
        let _serialized = self.context_lock.lock().map_err(poisoned)?;
        let context = &self.context;
        context.with(|ctx| {
            let ctx = &ctx;
            let value = self.resolve(ctx, handle)?;
            Ok(value.as_function().is_some())
        })
    }

    /// Evaluate `source` and translate the result at the boundary.
    pub fn eval(&self, source: &str) -> Result<JsOutcome> {
        let _serialized = self.context_lock.lock().map_err(poisoned)?;
        let context = &self.context;
        context.with(|ctx| {
            let ctx = &ctx;
            let value: JsValue = ctx
                .eval(source)
                .map_err(|error| BoundaryError::new(format!("js error: {error}")))?;
            self.take_callback_error()?;
            self.outcome(ctx, value)
        })
    }

    fn outcome<'js>(&self, ctx: &rquickjs::Ctx<'js>, value: JsValue<'js>) -> Result<JsOutcome> {
        if value.is_undefined() || value.is_null() {
            return Ok(JsOutcome::Nothing);
        }
        if let Some(inner) = value.as_bool() {
            return Ok(JsOutcome::Bool(inner));
        }
        if let Some(inner) = value.as_string() {
            return inner
                .to_string()
                .map(JsOutcome::String)
                .map_err(|error| BoundaryError::new(format!("cannot read a JS string: {error}")));
        }
        // BigInt first, read through its decimal text: the binding's
        // `to_i64` truncates silently and `as_number` widens to a double
        // — either would destroy the precision BigInt exists for.
        if value.as_big_int().is_some() {
            let to_text: JsValue = ctx
                .eval("(v => String(v))")
                .map_err(|error| BoundaryError::new(format!("cannot read a BigInt: {error}")))?;
            let stringify = to_text
                .as_function()
                .ok_or_else(|| BoundaryError::new("cannot read a BigInt"))?
                .clone();
            let mut call_args = rquickjs::function::Args::new(ctx.clone(), 1);
            call_args
                .push_arg(value.clone())
                .map_err(|error| BoundaryError::new(format!("cannot read a BigInt: {error}")))?;
            let text: rquickjs::String = stringify
                .call_arg(call_args)
                .map_err(|error| BoundaryError::new(format!("cannot read a BigInt: {error}")))?;
            let digits = text
                .to_string()
                .map_err(|error| BoundaryError::new(format!("cannot read a BigInt: {error}")))?;
            let number = digits.parse::<i64>().map_err(|_| {
                BoundaryError::new(format!("BigInt {digits} does not fit in an i64"))
            })?;
            return Ok(if number.abs() <= MAX_SAFE_INTEGER {
                JsOutcome::Integer(number)
            } else {
                JsOutcome::BigInt(number)
            });
        }
        // A JS number is a double: exact integers inside the safe range
        // become Zio integers, everything else stays a float — a value JS
        // already lost precision on is never pretended exact.
        if let Some(inner) = value.as_number() {
            if !inner.is_finite() {
                return Err(BoundaryError::new(format!(
                    "non-finite number {inner} has no Zio representation"
                )));
            }
            return Ok(
                if inner.fract() == 0.0 && inner.abs() <= MAX_SAFE_INTEGER as f64 {
                    JsOutcome::Integer(inner as i64)
                } else {
                    JsOutcome::Float(inner)
                },
            );
        }
        Ok(JsOutcome::Handle(self.intern(ctx, value)))
    }

    /// Call a handle as a function.
    pub fn call(&self, handle: Handle, args: &[JsArg]) -> Result<JsOutcome> {
        let _serialized = self.context_lock.lock().map_err(poisoned)?;
        let context = &self.context;
        context.with(|ctx| {
            let ctx = &ctx;
            let target = self.resolve(ctx, handle)?;
            let function = target
                .as_function()
                .ok_or_else(|| BoundaryError::new("handle is not a JS function"))?
                .clone();
            let mut call_args = rquickjs::function::Args::new(ctx.clone(), args.len());
            for arg in args {
                let value = arg.to_js_in(ctx, self)?;
                call_args
                    .push_arg(value)
                    .map_err(|error| BoundaryError::new(format!("js argument refused: {error}")))?;
            }
            let returned: JsValue = function
                .call_arg(call_args)
                .map_err(|error| BoundaryError::new(format!("js call failed: {error}")))?;
            self.take_callback_error()?;
            self.outcome(ctx, returned)
        })
    }

    /// Call a function handle with an explicit `this`, the way a method
    /// was actually reached in JS.
    pub fn call_with_this(
        &self,
        this: Handle,
        function: Handle,
        args: &[JsArg],
    ) -> Result<JsOutcome> {
        let _serialized = self.context_lock.lock().map_err(poisoned)?;
        let context = &self.context;
        context.with(|ctx| {
            let ctx = &ctx;
            let receiver: JsValue = self.resolve(ctx, this)?;
            let target = self.resolve(ctx, function)?;
            let function = target
                .as_function()
                .ok_or_else(|| BoundaryError::new("handle is not a JS function"))?
                .clone();
            let mut values: Vec<JsValue> = Vec::with_capacity(args.len());
            for arg in args {
                values.push(arg.to_js_in(ctx, self)?);
            }
            let returned: JsValue = function
                .call((
                    rquickjs::function::This(receiver),
                    rquickjs::function::Rest(values),
                ))
                .map_err(|error| BoundaryError::new(format!("js call failed: {error}")))?;
            self.take_callback_error()?;
            self.outcome(ctx, returned)
        })
    }

    /// Instantiate a constructor handle with `new` — the real QuickJS
    /// construction path (prototype, `new.target`, the works), not a
    /// plain call. A non-constructor handle is refused by name.
    pub fn construct(&self, handle: Handle, args: &[JsArg]) -> Result<JsOutcome> {
        let _serialized = self.context_lock.lock().map_err(poisoned)?;
        let context = &self.context;
        context.with(|ctx| {
            let ctx = &ctx;
            let target = self.resolve(ctx, handle)?;
            let function = target
                .as_function()
                .ok_or_else(|| BoundaryError::new("handle is not a JS constructor"))?
                .clone();
            if !function.is_constructor() {
                return Err(BoundaryError::new("handle is not a JS constructor"));
            }
            // rquickjs 0.11 publishes no Value → Constructor conversion;
            // the wrapper is `#[repr(transparent)]` over `Function`, so
            // the conversion is sound by the documented repr guarantee.
            let constructor: rquickjs::function::Constructor =
                unsafe { std::mem::transmute(function) };
            let mut call_args = rquickjs::function::Args::new(ctx.clone(), args.len());
            for arg in args {
                let value = arg.to_js_in(ctx, self)?;
                call_args
                    .push_arg(value)
                    .map_err(|error| BoundaryError::new(format!("js argument refused: {error}")))?;
            }
            let returned: JsValue = constructor
                .construct_args(call_args)
                .map_err(|error| BoundaryError::new(format!("js construction failed: {error}")))?;
            self.take_callback_error()?;
            self.outcome(ctx, returned)
        })
    }

    /// Read a property of an object handle.
    pub fn get_property(&self, handle: Handle, name: &str) -> Result<JsOutcome> {
        let _serialized = self.context_lock.lock().map_err(poisoned)?;
        let context = &self.context;
        context.with(|ctx| {
            let ctx = &ctx;
            let target = self.resolve(ctx, handle)?;
            let object = target
                .as_object()
                .ok_or_else(|| BoundaryError::new("handle is not a JS object"))?
                .clone();
            let value: JsValue = object
                .get(name)
                .map_err(|error| BoundaryError::new(format!("js property read failed: {error}")))?;
            let function = value.is_function();
            let outcome = self.outcome(ctx, value)?;
            if function {
                // A member read off its receiver keeps that receiver: a
                // later `js/handle-call` invokes the method the way JS
                // reached it, not as a bare function of the same realm.
                if let JsOutcome::Handle(member) = &outcome {
                    self.receivers
                        .lock()
                        .expect("receiver map")
                        .insert(member.slot(), handle);
                }
            }
            Ok(outcome)
        })
    }

    /// Write a property on an object handle.
    pub fn set_property(&self, handle: Handle, name: &str, value: JsArg) -> Result<()> {
        let _serialized = self.context_lock.lock().map_err(poisoned)?;
        let context = &self.context;
        context.with(|ctx| {
            let ctx = &ctx;
            let target = self.resolve(ctx, handle)?;
            let object = target
                .as_object()
                .ok_or_else(|| BoundaryError::new("handle is not a JS object"))?
                .clone();
            let value = value.to_js_in(ctx, self)?;
            object
                .set(name, value)
                .map_err(|error| BoundaryError::new(format!("js property write failed: {error}")))
        })
    }

    /// The JS type behind a handle, as `js/handle-type` spells it.
    pub fn handle_type(&self, handle: Handle) -> Result<HandleType> {
        let _serialized = self.context_lock.lock().map_err(poisoned)?;
        let context = &self.context;
        context.with(|ctx| {
            let value = self.resolve(&ctx, handle)?;
            Ok(if value.is_undefined() {
                HandleType::Undefined
            } else if value.is_null() {
                HandleType::Null
            } else if value.is_bool() {
                HandleType::Boolean
            } else if value.is_big_int() {
                HandleType::BigInt
            } else if value.is_number() {
                HandleType::Number
            } else if value.is_string() {
                HandleType::String
            } else if value.is_function() {
                HandleType::Function
            } else if value.is_array() {
                HandleType::Array
            } else {
                HandleType::Object
            })
        })
    }

    /// The own enumerable string keys of an object or array, sorted: a
    /// caller comparing two reads gets one stable order.
    pub fn handle_keys(&self, handle: Handle) -> Result<Vec<String>> {
        let _serialized = self.context_lock.lock().map_err(poisoned)?;
        let context = &self.context;
        context.with(|ctx| {
            let value = self.resolve(&ctx, handle)?;
            let object = value
                .as_object()
                .ok_or_else(|| BoundaryError::new("handle is not a JS object"))?;
            let mut keys: Vec<String> = object
                .own_keys::<String>(rquickjs::Filter::default())
                .collect::<std::result::Result<_, _>>()
                .map_err(|error| {
                    BoundaryError::new(format!("cannot read the object keys: {error}"))
                })?;
            keys.sort();
            Ok(keys)
        })
    }

    /// The JSON text of a value. A cycle is refused by name, and the
    /// depth ceiling is checked before `JSON.stringify` could exhaust
    /// the engine's stack on a pathological value.
    pub fn handle_json(&self, handle: Handle) -> Result<String> {
        let _serialized = self.context_lock.lock().map_err(poisoned)?;
        let context = &self.context;
        context.with(|ctx| {
            let ctx = &ctx;
            let value = self.resolve(ctx, handle)?;
            let helper: JsValue = ctx.eval(JSON_HELPER).map_err(|error| {
                BoundaryError::new(format!("cannot render the value as JSON: {error}"))
            })?;
            let helper = helper
                .as_function()
                .cloned()
                .ok_or_else(|| BoundaryError::new("cannot render the value as JSON"))?;
            let rendered: JsValue =
                helper
                    .call((value, MAX_ARG_DEPTH as i32))
                    .map_err(|error| {
                        BoundaryError::new(format!("cannot render the value as JSON: {error}"))
                    })?;
            let rendered = rendered
                .as_object()
                .ok_or_else(|| BoundaryError::new("cannot render the value as JSON"))?;
            let problem: Option<String> = rendered.get("error").map_err(|error| {
                BoundaryError::new(format!("cannot render the value as JSON: {error}"))
            })?;
            if let Some(problem) = problem {
                return Err(BoundaryError::new(problem));
            }
            rendered
                .get::<_, Option<String>>("ok")
                .map_err(|error| {
                    BoundaryError::new(format!("cannot render the value as JSON: {error}"))
                })?
                .ok_or_else(|| BoundaryError::new("the value has no JSON text"))
        })
    }

    /// Call a handle as a function. A function read off an object as a
    /// member keeps its receiver: the call happens the way JS reached
    /// the method, not as a bare function of the same realm.
    pub fn call_handle(&self, handle: Handle, args: &[JsArg]) -> Result<JsOutcome> {
        let receiver = self
            .receivers
            .lock()
            .ok()
            .and_then(|receivers| receivers.get(&handle.slot()).copied());
        match receiver {
            Some(receiver) => self.call_with_this(receiver, handle, args),
            None => self.call(handle, args),
        }
    }

    /// Release a handle now instead of at the engine's death. The slot
    /// is freed immediately and a later use is refused by name as a
    /// released handle, never resolved against a reused slot.
    pub fn release(&self, handle: Handle) -> Result<()> {
        let _serialized = self.context_lock.lock().map_err(poisoned)?;
        if handle.engine != self.id {
            return Err(BoundaryError::new(format!(
                "handle belongs to engine {} and cannot be used with engine {}",
                handle.engine, self.id
            )));
        }
        if self
            .released
            .lock()
            .expect("released set")
            .contains(&handle.slot)
        {
            return Err(BoundaryError::new(format!(
                "the handle #js{}:{} was released",
                handle.engine, handle.slot
            )));
        }
        let released = self.slots.lock().expect("slot map").remove(&handle.slot);
        if released.is_none() {
            return Err(BoundaryError::new(format!(
                "handle {} is not live in engine {}",
                handle.slot, self.id
            )));
        }
        self.released
            .lock()
            .expect("released set")
            .insert(handle.slot);
        self.receivers
            .lock()
            .expect("receiver map")
            .remove(&handle.slot);
        Ok(())
    }

    /// Whether the caller already released this handle.
    pub fn is_released(&self, handle: Handle) -> bool {
        handle.engine == self.id
            && self
                .released
                .lock()
                .expect("released set")
                .contains(&handle.slot)
    }

    /// Register a host closure as a JS function. It is synchronous:
    /// wrapping it in a promise is the caller's business, and nothing
    /// here awaits.
    ///
    /// The closure is `'static` but not `Send + Sync`: the engine is used
    /// behind a mutex on one thread (QuickJS contexts are not thread-safe),
    /// and a host callback naturally captures interpreter state that is
    /// likewise single-threaded.
    pub fn register_callback<F>(&self, name: &str, callback: F) -> Result<Handle>
    where
        F: Fn(&[JsArg]) -> Result<JsArg> + 'static,
    {
        let _serialized = self.context_lock.lock().map_err(poisoned)?;
        let context = &self.context;
        context.with(|ctx| {
            let raw = ctx.as_raw();
            let failure = Arc::clone(&self.callback_error);
            let function = rquickjs::Function::new(
                ctx.clone(),
                move |args: rquickjs::function::Rest<JsValue>| -> JsValue {
                    // The raw pointer is rebound per call instead of
                    // capturing a `Ctx`: a captured context would be
                    // duplicated into the JS-side closure and outlive
                    // the runtime at teardown. The engine outlives every
                    // callback it can invoke, which is what makes this
                    // rebinding sound.
                    let ctx = unsafe { rquickjs::Ctx::from_raw(raw) };
                    let ctx = &ctx;
                    let args = args.0;
                    let converted: Vec<JsArg> = match args
                        .iter()
                        .map(|value| {
                            if value.is_undefined() {
                                return Ok(JsArg::Undefined);
                            }
                            if value.is_null() {
                                return Ok(JsArg::Null);
                            }
                            if let Some(inner) = value.as_number() {
                                return Ok(
                                    if inner.fract() == 0.0
                                        && inner.abs() <= MAX_SAFE_INTEGER as f64
                                    {
                                        JsArg::Int(inner as i64)
                                    } else {
                                        JsArg::Float(inner)
                                    },
                                );
                            }
                            if let Some(inner) = value.as_bool() {
                                return Ok(JsArg::Bool(inner));
                            }
                            if let Some(inner) = value.as_string() {
                                return Ok(JsArg::String(inner.to_string()?));
                            }
                            Err(rquickjs::Error::new_from_js(
                                "callback",
                                "unsupported argument type",
                            ))
                        })
                        .collect::<std::result::Result<_, _>>()
                    {
                        Ok(args) => args,
                        Err(error) => {
                            let message = error.to_string();
                            let text = rquickjs::String::from_str(ctx.clone(), &message)
                                .map(JsValue::from)
                                .unwrap_or_else(|_| JsValue::new_undefined(ctx.clone()));
                            ctx.throw(text);
                            return JsValue::new_undefined(ctx.clone());
                        }
                    };
                    match callback(&converted) {
                        // The return crosses through the same conversion
                        // as an argument, so an exact integer stays
                        // exact (a BigInt outside the safe range) and a
                        // collection crosses as a real JS array or
                        // object rather than being flattened.
                        Ok(argument) => match argument.to_js(ctx) {
                            Ok(value) => value,
                            Err(_) => JsValue::new_undefined(ctx.clone()),
                        },
                        Err(error) => {
                            if let Ok(mut slot) = failure.lock() {
                                *slot = Some(error.message().to_string());
                            }
                            JsValue::new_undefined(ctx.clone())
                        }
                    }
                },
            );
            let function = function.map_err(|error| {
                BoundaryError::new(format!("cannot create the callback: {error}"))
            })?;
            let handle = self.intern(&ctx, function.clone().into());
            // The global is the callable itself; the host keeps the
            // handle so it can call it or replace it later.
            let callable: JsValue = self.resolve(&ctx, handle)?;
            let globals = ctx.globals();
            globals
                .set(name, callable)
                .map_err(|error| BoundaryError::new(format!("cannot install {name}: {error}")))?;
            Ok(handle)
        })
    }
}

/// One export of a vendored ESM module, classified at load (ADR-087
/// D4.3/D6): a function becomes a Zio callable, everything else crosses
/// as a plain value exactly like any boundary outcome.
pub enum VendorExport {
    Function(Handle),
    Value(JsOutcome),
}

/// The vendor realm's resolver: module names are package-root-relative
/// keys of one verified snapshot, and import specifiers resolve only
/// against that snapshot — never the filesystem. A bare specifier names
/// an external dependency — refused by name, because a vendor closure
/// is self-contained by contract; a `..` that climbs past the root is
/// a containment refusal, not a pop off an empty path.
struct VendorResolver {
    files: Arc<BTreeMap<String, String>>,
}

impl Resolver for VendorResolver {
    fn resolve<'js>(
        &mut self,
        _ctx: &Ctx<'js>,
        base: &str,
        name: &str,
    ) -> rquickjs::Result<String> {
        if !name.starts_with('.') {
            return Err(rquickjs::Error::new_resolving_message(
                base,
                name,
                format!(
                    "vendored bundle imports external dependency \"{name}\"; a vendor \
                     closure is self-contained by contract"
                ),
            ));
        }
        let mut segments: Vec<&str> = base.split('/').collect();
        segments.pop(); // the importing module's own file name
        let mut outside = false;
        for part in name.split('/') {
            match part {
                "" | "." => {}
                ".." => {
                    if segments.pop().is_none() {
                        outside = true;
                    }
                }
                other => segments.push(other),
            }
        }
        if outside {
            return Err(rquickjs::Error::new_resolving_message(
                base,
                name,
                format!("vendored import \"{name}\" resolves outside the package root"),
            ));
        }
        let candidate = segments.join("/");
        let candidates: Vec<String> =
            if !candidate.is_empty() && Path::new(&candidate).extension().is_some() {
                vec![candidate.clone()]
            } else {
                vec![
                    format!("{candidate}.js"),
                    format!("{candidate}.mjs"),
                    format!("{candidate}/index.js"),
                    format!("{candidate}/index.mjs"),
                ]
            };
        for found in candidates {
            if self.files.contains_key(&found) {
                return Ok(found);
            }
        }
        Err(rquickjs::Error::new_resolving_message(
            base,
            name,
            format!("vendored module \"{name}\" not found inside the package root"),
        ))
    }
}

/// The vendor realm's loader: a resolved module name is a key of the
/// verified snapshot; its source is served from the snapshot, never
/// from the disk.
struct VendorLoader {
    files: Arc<BTreeMap<String, String>>,
}

impl Loader for VendorLoader {
    fn load<'js>(&mut self, ctx: &Ctx<'js>, name: &str) -> rquickjs::Result<Module<'js, Declared>> {
        let source = self.files.get(name).ok_or_else(|| {
            rquickjs::Error::new_loading_message(
                name,
                format!("vendored module {name} is not in the verified package snapshot"),
            )
        })?;
        Module::declare(ctx.clone(), name, source.as_bytes())
    }
}

impl Engine {
    /// A vendor realm: a QuickJS realm whose module loader resolves
    /// imports only inside the one materialized vendor package root —
    /// the engine-compatible execution shape for a locked vendored ESM
    /// artifact (ADR-087 D4.3/D6). One package, one realm: packages
    /// cannot reach each other and the loader cannot be widened later.
    pub fn with_vendor_snapshot(files: BTreeMap<String, String>) -> Result<Self> {
        let engine = Engine::new()?;
        let files = Arc::new(files);
        engine.runtime.set_loader(
            VendorResolver {
                files: files.clone(),
            },
            VendorLoader { files },
        );
        Ok(engine)
    }

    /// Evaluate one vendored ESM entry and return its module namespace
    /// as a handle. Pending jobs are pumped so the module body settles;
    /// a module that never settles (top-level await over a pending
    /// promise) is refused by name rather than half-loaded.
    pub fn load_vendor_entry(&self, entry: &str, source: &str) -> Result<Handle> {
        let _serialized = self.context_lock.lock().map_err(poisoned)?;
        let context = &self.context;
        let name = entry.to_string();
        let source = source.as_bytes().to_vec();
        let (handle, promise_slot) = context.with(|ctx| {
            let ctx = &ctx;
            let module = Module::declare(ctx.clone(), name, source).map_err(|error| {
                BoundaryError::new(format!("vendored entry failed to declare: {error}"))
            })?;
            let (module, promise) = module
                .eval()
                .map_err(|error| BoundaryError::new(format!("vendored module failed: {error}")))?;
            let namespace: Object = module.namespace().map_err(|error| {
                BoundaryError::new(format!("vendored module namespace: {error}"))
            })?;
            let handle = self.intern(ctx, JsValue::from_object(namespace));
            // The promise is interned only to observe settledness; its
            // slot is dropped once the state has been read.
            let promise_handle = self.intern(ctx, JsValue::from_promise(promise));
            Ok((handle, promise_handle.slot))
        })?;
        // Pending jobs are pumped outside the context borrow: the job
        // executor takes the runtime wrapper lock that `context.with`
        // is already holding, so pumping inside would self-deadlock.
        while self
            .runtime
            .execute_pending_job()
            .map_err(|error| BoundaryError::new(format!("vendored module job: {error}")))?
        {}
        let settled = context.with(|ctx| {
            let ctx = &ctx;
            let value = self.resolve(
                ctx,
                Handle {
                    engine: self.id,
                    slot: promise_slot,
                },
            )?;
            let settled = matches!(
                value.as_promise().map(|promise| promise.state()),
                Some(rquickjs::promise::PromiseState::Resolved)
            );
            self.slots.lock().expect("slot map").remove(&promise_slot);
            Ok(settled)
        })?;
        if !settled {
            return Err(BoundaryError::new(
                "vendored module entry did not finish evaluating; \
                 a vendor entry must settle synchronously",
            ));
        }
        Ok(handle)
    }

    /// Enumerate a vendored module namespace: every export name, its
    /// value classified as a function handle or a boundary outcome.
    pub fn vendor_exports(&self, namespace: Handle) -> Result<Vec<(String, VendorExport)>> {
        let _serialized = self.context_lock.lock().map_err(poisoned)?;
        let context = &self.context;
        context.with(|ctx| {
            let ctx = &ctx;
            let ns_value = self.resolve(ctx, namespace)?;
            let object = ns_value
                .as_object()
                .ok_or_else(|| BoundaryError::new("vendored module namespace is not an object"))?
                .clone();
            let names: Vec<String> = object
                .keys::<String>()
                .collect::<std::result::Result<_, _>>()
                .map_err(|error| {
                    BoundaryError::new(format!("cannot read vendor export names: {error}"))
                })?;
            let mut exports = Vec::with_capacity(names.len());
            for name in names {
                let value: JsValue = object.get(&name).map_err(|error| {
                    BoundaryError::new(format!("cannot read vendor export {name}: {error}"))
                })?;
                if value.as_function().is_some() {
                    exports.push((name, VendorExport::Function(self.intern(ctx, value))));
                } else {
                    exports.push((name, VendorExport::Value(self.outcome(ctx, value)?)));
                }
            }
            Ok(exports)
        })
    }
}

impl JsArg {
    /// The conversion a host callback's return value takes: a callback
    /// cannot mint a handle, so a handle-shaped argument is refused by
    /// name instead of silently crossing as text.
    fn to_js<'a>(&self, ctx: &rquickjs::Ctx<'a>) -> Result<JsValue<'a>> {
        self.to_js_at(ctx, 0, &|_: &rquickjs::Ctx<'a>,
                                handle: Handle|
         -> Result<JsValue<'a>> {
            Err(BoundaryError::new(format!(
                "a host callback cannot return the JS handle #js{}:{}",
                handle.engine, handle.slot
            )))
        })
    }

    /// The conversion one engine's arguments take: a handle of that
    /// same realm crosses as the object it names — identity preserved,
    /// never a copy.
    fn to_js_in<'a>(&self, ctx: &rquickjs::Ctx<'a>, engine: &Engine) -> Result<JsValue<'a>> {
        self.to_js_at(ctx, 0, &|ctx, handle| engine.resolve(ctx, handle))
    }

    /// The recursive half of the conversions: `depth` bounds the
    /// nesting so a pathological argument cannot exhaust the stack, and
    /// `resolve` turns a handle into the value it names in the realm
    /// being written to.
    fn to_js_at<'a>(
        &self,
        ctx: &rquickjs::Ctx<'a>,
        depth: usize,
        resolve: &dyn Fn(&rquickjs::Ctx<'a>, Handle) -> Result<JsValue<'a>>,
    ) -> Result<JsValue<'a>> {
        if depth > MAX_ARG_DEPTH {
            return Err(BoundaryError::new(format!(
                "the argument nests deeper than the JS boundary allows ({MAX_ARG_DEPTH} levels)"
            )));
        }
        Ok(match self {
            JsArg::Int(value) => {
                // Outside JS's exact integer range the value goes in as
                // a BigInt so precision is never silently lost.
                if *value >= i32::MIN as i64 && *value <= i32::MAX as i64 {
                    JsValue::new_int(ctx.clone(), *value as i32)
                } else {
                    rquickjs::BigInt::from_i64(ctx.clone(), *value)
                        .map_err(|error| {
                            BoundaryError::new(format!("cannot pass {value} to JS: {error}"))
                        })?
                        .into()
                }
            }
            JsArg::Float(value) => JsValue::new_float(ctx.clone(), *value),
            JsArg::Bool(value) => JsValue::new_bool(ctx.clone(), *value),
            JsArg::String(value) => rquickjs::String::from_str(ctx.clone(), value)
                .map_err(|error| {
                    BoundaryError::new(format!("cannot pass a string to JS: {error}"))
                })?
                .into(),
            JsArg::Undefined => JsValue::new_undefined(ctx.clone()),
            JsArg::Null => JsValue::new_null(ctx.clone()),
            JsArg::Handle(handle) => resolve(ctx, *handle)?,
            JsArg::List(items) => {
                let array = rquickjs::Array::new(ctx.clone()).map_err(|error| {
                    BoundaryError::new(format!("cannot pass a list to JS: {error}"))
                })?;
                for (index, item) in items.iter().enumerate() {
                    let value = item.to_js_at(ctx, depth + 1, resolve)?;
                    array.set(index, value).map_err(|error| {
                        BoundaryError::new(format!("cannot pass a list to JS: {error}"))
                    })?;
                }
                array.into_value()
            }
            JsArg::Object(entries) => {
                let object = rquickjs::Object::new(ctx.clone()).map_err(|error| {
                    BoundaryError::new(format!("cannot pass a map to JS: {error}"))
                })?;
                for (key, item) in entries {
                    let value = item.to_js_at(ctx, depth + 1, resolve)?;
                    // `prop` DEFINES the property, it does not assign
                    // it: an assignment would route a `__proto__` key
                    // into the prototype setter and change the
                    // object's shape instead of storing data. A
                    // defined own property is plain data, exactly
                    // like any other key — and the C_W_E flags make
                    // it an ordinary enumerable member, so `Object.keys`
                    // sees it like every other key.
                    object
                        .prop(
                            key.as_str(),
                            rquickjs::object::Property::from(value)
                                .writable()
                                .enumerable()
                                .configurable(),
                        )
                        .map_err(|error| {
                            BoundaryError::new(format!("cannot pass a map to JS: {error}"))
                        })?;
                }
                object.into_value()
            }
        })
    }
}

fn poisoned<E>(_: E) -> BoundaryError {
    BoundaryError::new("the JS engine is poisoned by a previous panic")
}

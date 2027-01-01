//! Python sidecar bridge for Zio: the `py/` natives over an NDJSON stdio
//! protocol, following the trusted-tensor pattern (NDJSON frames, bounded
//! lifecycle, launcher-owned authority).
//!
//! Authority lives in [`PyPolicy`], which the embedding process constructs
//! and hands to [`install`]: the interpreter path, the bridge script path,
//! and optional launcher-approved bridge arguments and environment. Source
//! code and application data can never name either path — a `py/` native
//! without the grant is a refusal, and the grant names exactly what may
//! run. The bridge executes with the interpreter's full power: granting
//! `py/` is granting Python, so the launcher must make that decision, not
//! the program.
//!
//! Values cross the boundary as JSON-serializable data (numbers, strings,
//! booleans, nil, arrays, maps), converted through zio-core's strict JSON
//! profile: integers stay exact within i64, non-finite floats are refused
//! by name, and a value with no JSON counterpart (functions, objects) is
//! a typed error — never a `stringify` surrogate. The one exception is a
//! Buffer, which crosses as the reserved binary envelope
//! `{"__zio_bytes__": "<base64>"}` (see [`wire`]): the bridge unwraps it
//! into Python `bytes` and wraps `bytes` results the same way. Objects
//! arrive back as maps keyed by strings; keyword/symbol tags round-trip.
//! Python object references do not cross: the sidecar has no pickle and
//! no deserialization-driven execution.
//!
//! Concurrency discipline (ADR-014): the interpreter's values are
//! single-threaded, so a session handle is an `Rc<RefCell<…>>` living on
//! the evaluating thread, exactly like the tensor handle. An RPC that is
//! already active refuses re-entry with `resource-busy` instead of
//! interleaving frames; no Tokio, no blocking lock across the boundary.
//!
//! One session at a time (a singleton): `py/start` spawns or reattaches,
//! `py/eval` and `py/call` speak to it, `py/close` ends it, and a fresh
//! `py/start` after a close runs a new interpreter. A second interpreter
//! would double the granted authority without adding reach, so the
//! launcher grants one bridge and the natives keep it singular.
//!
//! Package mode ([`PyPackage`] + [`PyPolicy::with_import_roots`]) is the
//! same sidecar pinned further: `-I -S` plus launcher-named import roots,
//! one owned session per module, call-only (no eval route). It makes a
//! pinned package resolve to its pinned bytes; it is not a sandbox.

// `Value::NativeFunction` mandates `Arc<NativeFn>`, and `NativeFn` is
// `!Send + !Sync` by design — the same-thread discipline of ADR-014, the
// shape every other natives crate (tensor, storage, transport) uses. The
// Arc here is the API's spelling of a single-threaded handle, not a
// cross-thread claim, so the lint is unactionable for this crate.
#![allow(clippy::arc_with_non_send_sync)]

mod sidecar;
mod wire;
pub mod zbw2_session;

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value as Json, json};
use zio_core::bootstrap::base_env;
use zio_core::context::EvalContext;
use zio_core::error::EvalError;
use zio_core::value::{NativeFn, Value};

use crate::sidecar::{Reply, Sidecar};
use crate::wire::{from_wire, to_wire};

const HANDLE: &str = "py/session";
/// Correlation ids stay within the 2^53 JSON-safe range.
const MAX_ID: u64 = 1 << 53;
const MIN_FRAME_BYTES: usize = 256;
const MAX_FRAME_BYTES_LIMIT: usize = 16 << 20;
const MAX_ERROR_CHARS: usize = 8192;

/// The error classes the bridge may name in a reply envelope; anything
/// else is a protocol violation. The bridge's own copy lives in
/// `contribs/python/bridge.py` and must stay in lockstep.
const CLASSES: &[&str] = &[
    "invalid-input",
    "python-error",
    "unserializable",
    "nonfinite",
    "resource-limit",
    "protocol-error",
];

/// Errors that leave the channel consistent: the bridge refused the
/// operation (or the refusal happened before anything was written), so
/// the session stays open. Every other failure — transport, protocol,
/// deadline — ends it: a channel that just misdelivered one frame cannot
/// be trusted with the next.
const PRESERVED_CLASSES: &[&str] = &[
    "invalid-input",
    "python-error",
    "unserializable",
    "nonfinite",
    "resource-limit",
];

fn invalid(message: impl AsRef<str>) -> EvalError {
    EvalError::custom(format!("invalid-input: {}", message.as_ref()))
}

fn arity(args: &[Value], expected: usize) -> Result<(), EvalError> {
    if args.len() == expected {
        Ok(())
    } else {
        Err(EvalError::wrong_arg_count(expected, args.len()))
    }
}

fn string(value: &Value) -> Result<&str, EvalError> {
    match value {
        Value::String(text) => Ok(text),
        other => Err(EvalError::type_error("string", other.value_type())),
    }
}

/// Launcher-owned authority for the Python sidecar. Everything here is
/// decided by the embedding process; nothing is configurable from source
/// code, manifests, or application data.
#[derive(Clone, Debug)]
pub struct PyPolicy {
    /// The Python interpreter to spawn. Only this path starts.
    pub trusted_py_python: PathBuf,
    /// The bridge script this crate speaks the NDJSON protocol with.
    pub trusted_py_bridge: PathBuf,
    /// Extra launcher-approved arguments passed to the bridge script.
    /// They follow the script on the command line, so they can configure
    /// the bridge but never inject interpreter-level flags (`-c` and
    /// friends precede the script by construction and are fixed).
    pub argv: Vec<String>,
    /// Environment granted to the sidecar; the child sees nothing else.
    pub environment: BTreeMap<String, String>,
    /// Per-RPC deadline for eval/call.
    pub call_timeout_ms: u64,
    /// Deadline for writing one request frame.
    pub write_timeout_ms: u64,
    /// Whole-session lifetime; expiry kills the interpreter.
    pub session_lifetime_ms: u64,
    /// NDJSON frame cap, checked on both sides of the pipe.
    pub max_frame_bytes: usize,
    /// Package mode: the launcher's import roots, and only these. Empty
    /// (the `--app`/`py/eval` mode) spawns `-I -u` exactly as before;
    /// non-empty switches the spawn to `-I -S` and adds each root with
    /// `--site-dir`. See [`PyPolicy::with_import_roots`].
    pub import_roots: Vec<PathBuf>,
}

impl PyPolicy {
    pub fn new(python: impl Into<PathBuf>, bridge: impl Into<PathBuf>) -> Self {
        Self {
            trusted_py_python: python.into(),
            trusted_py_bridge: bridge.into(),
            argv: Vec::new(),
            environment: BTreeMap::new(),
            call_timeout_ms: 30_000,
            write_timeout_ms: 5_000,
            session_lifetime_ms: 300_000,
            max_frame_bytes: 1 << 20,
            import_roots: Vec::new(),
        }
    }

    /// Package mode: name the only import roots the sidecar may see. The
    /// paths are the launcher's decision (a CLI passes digest-validated
    /// private staged trees); no source code, manifest, or application
    /// data can add one. Each root must be an absolute, existing
    /// directory — it is canonicalized at spawn, and duplicates collapse
    /// to one entry.
    ///
    /// Non-empty roots mean the interpreter runs `-I -S`: `-I` already
    /// drops `PYTHONPATH`, the user site and the script directory, and
    /// `-S` drops the interpreter's own site-packages, so a pinned
    /// package resolves to the pinned bytes instead of whatever the host
    /// happens to have installed. This is reproducibility for a trusted
    /// package, **not** an OS sandbox — the interpreter keeps the host's
    /// privileges.
    pub fn with_import_roots(mut self, roots: impl IntoIterator<Item = PathBuf>) -> Self {
        self.import_roots = roots.into_iter().collect();
        self
    }

    fn spawn_config(
        &self,
    ) -> Result<(PathBuf, PathBuf, Vec<PathBuf>, Duration, Duration, Duration), EvalError> {
        let python = self.trusted_py_python.canonicalize().map_err(|error| {
            EvalError::custom(format!(
                "backend-failed: trusted Python interpreter: {error}"
            ))
        })?;
        let bridge = self.trusted_py_bridge.canonicalize().map_err(|error| {
            EvalError::custom(format!("backend-failed: trusted bridge script: {error}"))
        })?;
        // Package mode: the roots are the launcher's whole import surface,
        // so each one is resolved once, here, and a root that is not a
        // private directory is a launcher mistake — refused before any
        // interpreter starts, never silently dropped.
        let mut roots: Vec<PathBuf> = Vec::with_capacity(self.import_roots.len());
        for root in &self.import_roots {
            let canonical = root.canonicalize().map_err(|error| {
                invalid(format!(
                    "python import root {} is not reachable: {error}",
                    root.display()
                ))
            })?;
            if !canonical.is_dir() {
                return Err(invalid(format!(
                    "python import root {} is not a directory",
                    canonical.display()
                )));
            }
            if canonical == Path::new("/") {
                return Err(invalid(
                    "python import root must not be the filesystem root",
                ));
            }
            if !roots.contains(&canonical) {
                roots.push(canonical);
            }
        }
        if self.max_frame_bytes < MIN_FRAME_BYTES {
            return Err(invalid(format!(
                "max-frame-bytes must be at least {MIN_FRAME_BYTES}"
            )));
        }
        if self.max_frame_bytes > MAX_FRAME_BYTES_LIMIT {
            return Err(invalid(format!(
                "max-frame-bytes must be at most {MAX_FRAME_BYTES_LIMIT}"
            )));
        }
        if self.call_timeout_ms == 0
            || self.write_timeout_ms == 0
            || self.session_lifetime_ms < 1_000
        {
            return Err(invalid(
                "timeouts must be positive (session lifetime at least 1s)",
            ));
        }
        Ok((
            python,
            bridge,
            roots,
            Duration::from_millis(self.call_timeout_ms),
            Duration::from_millis(self.write_timeout_ms),
            Duration::from_millis(self.session_lifetime_ms),
        ))
    }
}

struct Session {
    sidecar: Sidecar,
    next_id: u64,
}

type SessionCell = Rc<RefCell<Option<Session>>>;

fn spawn_session(policy: &PyPolicy) -> Result<Session, EvalError> {
    let (python, bridge, roots, _, write_timeout, lifetime) = policy.spawn_config()?;
    // The bridge enforces the same frame cap the Rust side does; the cap
    // travels with the spawn so the two sides cannot drift apart.
    let mut argv = policy.argv.clone();
    argv.push("--max-frame-bytes".into());
    argv.push(policy.max_frame_bytes.to_string());
    let sidecar = Sidecar::spawn(
        &python,
        &bridge,
        &roots,
        &argv,
        &policy.environment,
        policy.max_frame_bytes,
        write_timeout,
        lifetime,
    )?;
    Ok(Session {
        sidecar,
        next_id: 1,
    })
}

/// One RPC over the singleton. Refusals that leave the channel consistent
/// preserve the session; transport and protocol failures end it.
fn rpc(session: &SessionCell, operation: Json, policy: &PyPolicy) -> Result<Value, EvalError> {
    // ADR-065 / ADR-079 §9.1: the sidecar round trip is the py face's
    // continuation barrier domain. Its dynamic range — the call into
    // Python and back — is the domain, so a continuation captured
    // inside it would be marked `:py-sidecar` and refused on an
    // out-of-domain re-entry. The face's JSON text boundary means no
    // continuation can be carried across it in the first place (the
    // value boundary refuses it), so the domain stays empty of
    // continuations by construction.
    let _domain = zio_core::barrier::enter(zio_core::barrier::Boundary::PySidecar);
    let mut guard = session
        .try_borrow_mut()
        .map_err(|_| EvalError::custom("resource-busy: python RPC is already active"))?;
    let session = guard
        .as_mut()
        .ok_or_else(|| EvalError::custom("resource-closed: python sidecar session"))?;
    if session.next_id >= MAX_ID {
        return Err(EvalError::custom(
            "resource-limit: python correlation counter exhausted",
        ));
    }
    let id = session.next_id;
    session.next_id += 1;
    let outcome = conduct(&mut session.sidecar, id, &operation, policy);
    if let Err(error) = &outcome
        && !preserved(error)
    {
        // Drop owns the sidecar; its Drop kills the process group.
        guard.take();
    }
    outcome
}

fn conduct(
    sidecar: &mut Sidecar,
    id: u64,
    operation: &Json,
    policy: &PyPolicy,
) -> Result<Value, EvalError> {
    sidecar.write(&json!({"id": id, "operation": operation}))?;
    match sidecar.read(Duration::from_millis(policy.call_timeout_ms))? {
        Reply::Frame(frame) => validate_reply(frame, id),
        Reply::Timeout => Err(EvalError::custom(
            "backend-timeout: python sidecar RPC deadline exceeded",
        )),
    }
}

fn validate_reply(frame: Json, id: u64) -> Result<Value, EvalError> {
    let object = frame
        .as_object()
        .ok_or_else(|| EvalError::custom("protocol-error: python reply must be an object"))?;
    if object.get("id").and_then(Json::as_u64) != Some(id) {
        return Err(EvalError::custom(
            "protocol-error: python reply correlation mismatch",
        ));
    }
    match object.get("ok").and_then(Json::as_bool) {
        Some(true) if object.len() == 3 && object.contains_key("result") => {
            from_wire(object["result"].clone())
        }
        Some(false) if object.len() == 3 && object.contains_key("error") => {
            let error = object["error"]
                .as_object()
                .ok_or_else(|| EvalError::custom("protocol-error: malformed python error"))?;
            let class = error
                .get("class")
                .and_then(Json::as_str)
                .filter(|class| CLASSES.contains(class))
                .ok_or_else(|| EvalError::custom("protocol-error: invalid python error class"))?;
            let message = error
                .get("message")
                .and_then(Json::as_str)
                .ok_or_else(|| EvalError::custom("protocol-error: python error message missing"))?;
            if error.len() != 2 || message.chars().count() > MAX_ERROR_CHARS {
                return Err(EvalError::custom(
                    "protocol-error: malformed python error envelope",
                ));
            }
            Err(EvalError::custom(format!("{class}: {message}")))
        }
        _ => Err(EvalError::custom(
            "protocol-error: invalid python reply envelope",
        )),
    }
}

fn preserved(error: &EvalError) -> bool {
    let message = error.to_string();
    PRESERVED_CLASSES
        .iter()
        .any(|class| message.starts_with(&format!("{class}:")))
}

/// End the session: graceful shutdown first (the bridge answers the
/// shutdown frame, then exits on stdin EOF), the group kill is the
/// fallback for a wedged interpreter.
fn close_session(session: &SessionCell) -> Result<Value, EvalError> {
    let mut guard = session
        .try_borrow_mut()
        .map_err(|_| EvalError::custom("resource-busy: python RPC is already active"))?;
    if let Some(mut session) = guard.take() {
        let outcome = session.sidecar.shutdown();
        outcome?;
    }
    Ok(Value::Nil)
}

fn session_handle(session: SessionCell) -> Value {
    Value::NativeFunction(Arc::new(NativeFn::new(HANDLE, move |args, _| {
        arity(args, 1)?;
        match string(&args[0])? {
            "close" => close_session(&session),
            _ => Err(invalid("unknown python session action")),
        }
    })))
}

/// A dotted Python module name the launcher fixed for a package session.
/// Every dot-separated segment must be an ASCII identifier, so a name can
/// never address the filesystem, a relative import, or a `-` keyword
/// argument form.
pub fn module_name(name: &str) -> Result<String, EvalError> {
    if name.is_empty() || name.split('.').any(|part| !identifier(part)) {
        return Err(invalid(format!(
            "python module {name:?} is not a dotted identifier"
        )));
    }
    Ok(name.to_string())
}

/// One export the host names on the fixed module. Same identifier rule as
/// [`module_name`], and a single segment: an export is an attribute of the
/// module, never a path into it.
pub fn export_name(name: &str) -> Result<String, EvalError> {
    if !identifier(name) {
        return Err(invalid(format!(
            "python export {name:?} is not an identifier"
        )));
    }
    Ok(name.to_string())
}

fn identifier(part: &str) -> bool {
    let mut chars = part.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphabetic() || first == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// One owned package session: a single interpreter whose import roots and
/// module are fixed by the launcher, able to invoke any export the host
/// names on that same module. One process per module — module-level state
/// (import side effects, caches, a lazily-built table) survives across
/// exports, and no per-export process is ever spawned.
///
/// The type has no eval method and the bridge refuses the eval op in
/// package mode, so an expression string cannot reach the interpreter
/// through this path at all. Values cross as strict JSON, exactly like
/// `py/call`.
///
/// Not an OS sandbox: `-I -S` plus the launcher's roots make a pinned
/// package resolve to its pinned bytes; the interpreter still runs with
/// the host's privileges.
pub struct PyPackage {
    module: String,
    session: SessionCell,
    policy: PyPolicy,
}

impl PyPackage {
    /// Spawn the sidecar in package mode. `policy` must carry at least one
    /// explicitly configured import root: package mode never falls back to
    /// the interpreter's ambient site-packages.
    pub fn start(policy: PyPolicy, module: &str) -> Result<Self, EvalError> {
        let module = module_name(module)?;
        if policy.import_roots.is_empty() {
            return Err(invalid(
                "python package mode requires at least one launcher import root",
            ));
        }
        let session = Rc::new(RefCell::new(Some(spawn_session(&policy)?)));
        Ok(PyPackage {
            module,
            session,
            policy,
        })
    }

    /// The module this session is pinned to.
    pub fn module(&self) -> &str {
        &self.module
    }

    /// Import the fixed module and call one host-named export with `args`.
    /// The arguments and the result cross through the strict JSON profile
    /// (`i64`-exact integers, non-finite floats, functions and objects
    /// refused by name; a Buffer crosses as the reserved binary envelope)
    /// — never a Python object reference, never pickle.
    pub fn call(&self, export: &str, args: Vec<Value>) -> Result<Value, EvalError> {
        let export = export_name(export)?;
        let arguments = args
            .iter()
            .map(to_wire)
            .collect::<Result<Vec<Json>, EvalError>>()?;
        rpc(
            &self.session,
            json!({
                "op": "call",
                "module": self.module,
                "function": export,
                "args": Json::Array(arguments),
            }),
            &self.policy,
        )
    }

    /// End the session; a later call is a typed `resource-closed` refusal.
    /// Idempotent, and also run by `Drop`.
    pub fn close(&self) -> Result<Value, EvalError> {
        close_session(&self.session)
    }
}

impl Drop for PyPackage {
    fn drop(&mut self) {
        let _ = close_session(&self.session);
    }
}

/// Install the `py/` natives. `policy` is the whole grant: without a
/// launcher-constructed [`PyPolicy`] none of these names would exist.
pub fn install(ctx: &EvalContext, policy: PyPolicy) {
    // The `py/` names live on the shared base env (the prelude tier), the
    // same place the `host/` face installs its names: a module body
    // reaches them lexically, so the sidecar is usable from a required
    // module and not only from the script root.
    let base = base_env(ctx);
    let session: SessionCell = Rc::new(RefCell::new(None));

    // (py/start) — spawn the singleton interpreter; returns an opaque
    // session handle whose one action is "close". Idempotent: a start on
    // a live session reattaches instead of doubling the authority.
    let start_session = Rc::clone(&session);
    let start_policy = policy.clone();
    base.set_fn(
        "py/start".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("py/start", move |args, _| {
            arity(args, 0)?;
            let mut guard = start_session
                .try_borrow_mut()
                .map_err(|_| EvalError::custom("resource-busy: python RPC is already active"))?;
            if guard.is_none() {
                *guard = Some(spawn_session(&start_policy)?);
            }
            drop(guard);
            Ok(session_handle(Rc::clone(&start_session)))
        }))),
    );

    // (py/eval expression) — evaluate one Python expression; the namespace
    // persists across evals of the session.
    let eval_session = Rc::clone(&session);
    let eval_policy = policy.clone();
    base.set_fn(
        "py/eval".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("py/eval", move |args, _| {
            arity(args, 1)?;
            let expression = string(&args[0])?;
            rpc(
                &eval_session,
                json!({"op": "eval", "expression": expression}),
                &eval_policy,
            )
        }))),
    );

    // (py/call module function args) — import `module`, call
    // `function(*args)`. Arguments convert through the strict JSON
    // profile before a frame is written, so an unconvertible argument is
    // a typed refusal and the session never sees a half-formed request.
    let call_session = Rc::clone(&session);
    let call_policy = policy.clone();
    base.set_fn(
        "py/call".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("py/call", move |args, _| {
            arity(args, 3)?;
            let module = string(&args[0])?;
            let function = string(&args[1])?;
            let arguments = match &args[2] {
                Value::Vector(_) | Value::List(_) => to_wire(&args[2])?,
                other => {
                    return Err(EvalError::type_error("vector or list", other.value_type()));
                }
            };
            rpc(
                &call_session,
                json!({
                    "op": "call",
                    "module": module,
                    "function": function,
                    "args": arguments,
                }),
                &call_policy,
            )
        }))),
    );

    // (py/close) — end the singleton session. Idempotent: closing a
    // session that is already closed (or was killed by a transport
    // failure) reports nil.
    let close = Rc::clone(&session);
    base.set_fn(
        "py/close".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("py/close", move |args, _| {
            arity(args, 0)?;
            close_session(&close)
        }))),
    );
}

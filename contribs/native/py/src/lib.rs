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
//! Values cross the boundary strictly as JSON-serializable data (numbers,
//! strings, booleans, nil, arrays, maps), converted through zio-core's
//! strict JSON profile: integers stay exact within i64, non-finite floats
//! are refused by name, and a value with no JSON counterpart (functions,
//! objects, buffers) is a typed error — never a `stringify` surrogate.
//! Objects arrive back as maps keyed by strings; keyword/symbol tags
//! round-trip. Python object references do not cross: the sidecar has no
//! pickle and no deserialization-driven execution.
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

// `Value::NativeFunction` mandates `Arc<NativeFn>`, and `NativeFn` is
// `!Send + !Sync` by design — the same-thread discipline of ADR-014, the
// shape every other natives crate (tensor, storage, transport) uses. The
// Arc here is the API's spelling of a single-threaded handle, not a
// cross-thread claim, so the lint is unactionable for this crate.
#![allow(clippy::arc_with_non_send_sync)]

mod sidecar;

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value as Json, json};
use zio_core::context::EvalContext;
use zio_core::error::EvalError;
use zio_core::value::{NativeFn, Value};

use crate::sidecar::{Reply, Sidecar};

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
        }
    }

    fn spawn_config(&self) -> Result<(PathBuf, PathBuf, Duration, Duration, Duration), EvalError> {
        let python = self.trusted_py_python.canonicalize().map_err(|error| {
            EvalError::custom(format!(
                "backend-failed: trusted Python interpreter: {error}"
            ))
        })?;
        let bridge = self.trusted_py_bridge.canonicalize().map_err(|error| {
            EvalError::custom(format!("backend-failed: trusted bridge script: {error}"))
        })?;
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
    let (python, bridge, _, write_timeout, lifetime) = policy.spawn_config()?;
    // The bridge enforces the same frame cap the Rust side does; the cap
    // travels with the spawn so the two sides cannot drift apart.
    let mut argv = policy.argv.clone();
    argv.push("--max-frame-bytes".into());
    argv.push(policy.max_frame_bytes.to_string());
    let sidecar = Sidecar::spawn(
        &python,
        &bridge,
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
            zio_core::builtins::json::from_json(object["result"].clone())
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

/// Install the `py/` natives. `policy` is the whole grant: without a
/// launcher-constructed [`PyPolicy`] none of these names would exist.
pub fn install(ctx: &EvalContext, policy: PyPolicy) {
    let session: SessionCell = Rc::new(RefCell::new(None));

    // (py/start) — spawn the singleton interpreter; returns an opaque
    // session handle whose one action is "close". Idempotent: a start on
    // a live session reattaches instead of doubling the authority.
    let start_session = Rc::clone(&session);
    let start_policy = policy.clone();
    ctx.env.set_fn(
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
    ctx.env.set_fn(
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
    ctx.env.set_fn(
        "py/call".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("py/call", move |args, _| {
            arity(args, 3)?;
            let module = string(&args[0])?;
            let function = string(&args[1])?;
            let arguments = match &args[2] {
                Value::Vector(_) | Value::List(_, _) => {
                    zio_core::builtins::json::to_json(&args[2])?
                }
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
    ctx.env.set_fn(
        "py/close".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("py/close", move |args, _| {
            arity(args, 0)?;
            close_session(&close)
        }))),
    );
}

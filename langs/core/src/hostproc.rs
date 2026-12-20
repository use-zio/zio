//! ADR-091 §3.3 / ADR-092 L0: the asynchronous process lane.
//!
//! Mirrors `hostnet`: a `perform` on a `zio.proc` effect instance is
//! submitted to the launcher's [`AsyncProcHost`] under a VM-minted
//! request identity; the host's process thread does the blocking call
//! and the completion returns as pure data. Without a scheduler (or
//! without an installed backend) the root handler's `%host-proc-*`
//! clause runs the SAME backend synchronously with a bounded wait, so a
//! script run refuses typed instead of silently degrading.

use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::context::EvalEngine;
use crate::env::Env;
use crate::error::EvalError;
use crate::gc::Gc;
use crate::hostio::{is_io_instance, read_limit, write_bytes};
use crate::io::{AsyncProcHost, HostFailure, ProcOutcome, ProcRead, ProcRequest};
use crate::value::Value;
use crate::vm::scheduler::{next_request_id, next_scheduler_id};

const STREAM_TIMEOUT: Duration = Duration::from_secs(30);
const SPAWN_TIMEOUT: Duration = Duration::from_secs(300);
/// One write is at most this many bytes, the same chunk the TCP lane
/// uses: a large Buffer is written by `process-write-chunk` in slices,
/// so no single blocking call is unbounded in size.
const WRITE_CHUNK: usize = 64 * 1024;

pub(crate) fn timeout() -> EvalError {
    EvalError::custom("timeout: process operation deadline exceeded")
}

fn failure(failure: HostFailure) -> EvalError {
    EvalError::custom(format!("{}: {}", failure.class, failure.message))
}

fn invalid(message: impl std::fmt::Display) -> EvalError {
    EvalError::custom(format!("invalid-input: {message}"))
}

fn deadline(duration: Duration) -> Result<Instant, EvalError> {
    Instant::now()
        .checked_add(duration)
        .ok_or_else(|| invalid("process timeout exceeds the platform clock range"))
}

/// Read one slot of an effect instance, ensuring it is migrated to this
/// engine's class revision first (the same discipline as the TCP lane).
fn slot(value: &Value, name: &str, engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    let Value::Object(object) = value else {
        return Err(invalid("process effect needs an instance"));
    };
    let instance = object
        .as_any()
        .downcast_ref::<crate::value::ZosInstance>()
        .ok_or_else(|| invalid("process effect needs a ZOS instance"))?;
    crate::zos::class::ensure_migrated(instance, engine)?;
    crate::zos::class::read_instance_slot(instance, name)
}

/// The process id behind an effect's `:process` slot.
fn process_id(engine: &dyn EvalEngine, op: &Value) -> Result<u64, EvalError> {
    let process = slot(op, "process", engine)?;
    match slot(&process, "handle", engine)? {
        Value::Integer(id) if id >= 0 => Ok(id as u64),
        other => Err(invalid(format!(
            "process effect needs a live process handle, got {}",
            other.value_type()
        ))),
    }
}

/// The spawn WAIT bound is the backend's bootstrap bound, independent of
/// the config's `:timeout-ms`: that key is the CHILD's whole-process
/// lifetime, enforced by the jail's monitor. Using it here cancelled the
/// spawn wait while the jail was still setting up (a `:timeout-ms 100`
/// config lost a legitimate spawn). A genuinely cancelled spawn still
/// lands in the backend's late-completion path: the Spawned outcome is
/// disposed through `close_process`, which kills and reaps the child.
const fn spawn_timeout() -> Duration {
    SPAWN_TIMEOUT
}

/// A stream operation's own deadline. The 30s constant is the fallback
/// when the effect carries no `:timeout-ms` (ADR-091 `StreamRead` /
/// `StreamWrite`).
fn stream_timeout(engine: &dyn EvalEngine, op: &Value) -> Result<Duration, EvalError> {
    match slot(op, "timeout-ms", engine) {
        Ok(Value::Integer(ms)) if ms >= 0 => Ok(Duration::from_millis(ms as u64)),
        Ok(Value::Nil) | Err(_) => Ok(STREAM_TIMEOUT),
        Ok(other) => Err(invalid(format!(
            "stream timeout must be a nonnegative integer, got {}",
            other.value_type()
        ))),
    }
}

fn operation(
    engine: &dyn EvalEngine,
    op: &Value,
    name: &str,
) -> Result<(ProcRequest, Duration), EvalError> {
    match name {
        "ProcSpawn" => {
            let config = slot(op, "config", engine)?;
            let duration = spawn_timeout();
            Ok((
                ProcRequest::Spawn {
                    config_json: crate::vm::WireValue::from_value(&config)?.to_json_string(),
                },
                duration,
            ))
        }
        "ProcRead" => {
            let process = process_id(engine, op)?;
            let max = read_limit(&slot(op, "max-bytes", engine)?)?.max(1);
            let stderr = match slot(op, "stream", engine)? {
                Value::Keyword(name) if name.as_str() == "stderr" => true,
                Value::Keyword(_) | Value::Nil => false,
                other => {
                    return Err(invalid(format!(
                        "process read stream must be :stdout or :stderr, got {}",
                        other.value_type()
                    )));
                }
            };
            let request = if stderr {
                ProcRequest::ReadStderr { process, max }
            } else {
                ProcRequest::ReadStdout { process, max }
            };
            Ok((request, stream_timeout(engine, op)?))
        }
        "ProcWrite" => {
            let process = process_id(engine, op)?;
            let bytes = write_bytes(&slot(op, "bytes", engine)?, WRITE_CHUNK)?;
            Ok((
                ProcRequest::WriteStdin { process, bytes },
                stream_timeout(engine, op)?,
            ))
        }
        "ProcCloseInput" => Ok((
            ProcRequest::CloseStdin {
                process: process_id(engine, op)?,
            },
            STREAM_TIMEOUT,
        )),
        "ProcWait" => Ok((
            ProcRequest::Wait {
                process: process_id(engine, op)?,
            },
            stream_timeout(engine, op)? + crate::io::PROC_WAIT_GRACE,
        )),
        "ProcKill" => Ok((
            ProcRequest::Kill {
                process: process_id(engine, op)?,
            },
            STREAM_TIMEOUT,
        )),
        other => Err(invalid(format!("unknown process operation: {other}"))),
    }
}

const NAMES: [&str; 6] = [
    "ProcSpawn",
    "ProcRead",
    "ProcWrite",
    "ProcCloseInput",
    "ProcWait",
    "ProcKill",
];

/// Submit an authorized process operation before the fiber parks. A
/// refusal (unauthorized child, bad config, backend limit) is raised at
/// the perform point, so the fiber never parks on it.
pub(crate) fn begin(
    engine: &dyn EvalEngine,
    env: &Gc<Env>,
    op: &Value,
    owner: u64,
) -> Result<Option<u64>, EvalError> {
    let Some(backend) = engine.async_proc() else {
        return Ok(None);
    };
    let Some(name) = NAMES.into_iter().find(|name| is_io_instance(op, env, name)) else {
        return Ok(None);
    };
    let (operation, duration) = operation(engine, op, name)?;
    let request = next_request_id();
    backend.submit(owner, request, operation, deadline(duration)?)?;
    Ok(Some(request))
}

/// The synchronous face: the root handler's `%host-proc-*` clause runs
/// the same backend and waits for its one completion, bounded by the
/// operation's deadline (mirrors `hostnet::run_endpoint`).
pub(crate) fn run_endpoint(
    engine: &dyn EvalEngine,
    op: &Value,
    name: &str,
) -> Result<Value, EvalError> {
    let backend = engine
        .async_proc()
        .ok_or_else(|| EvalError::custom("capability-denied: process"))?;
    let (operation, duration) = operation(engine, op, name)?;
    let outcome = execute(backend.as_ref(), operation, duration)?;
    outcome_value(engine, &backend, outcome)
}

fn execute(
    backend: &dyn AsyncProcHost,
    operation: ProcRequest,
    duration: Duration,
) -> Result<ProcOutcome, EvalError> {
    let owner = next_scheduler_id();
    let request = next_request_id();
    let deadline = deadline(duration)?;
    backend.submit(owner, request, operation, deadline)?;
    let result = loop {
        if let Some((_, outcome)) = backend.poll(owner).into_iter().next() {
            break Ok(outcome);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() || !backend.poll_expired(owner).is_empty() {
            break Err(timeout());
        }
        backend.wait(owner, remaining);
    };
    backend.reconcile(owner, &[]);
    result
}

/// A late spawn nobody will receive owns a live child: dispose it.
pub(crate) fn dispose(backend: &dyn AsyncProcHost, outcome: ProcOutcome) {
    if let ProcOutcome::Spawned { process, .. } = outcome {
        backend.close_process(process);
    }
}

fn exit_map(success: bool, code: Option<i32>, signal: Option<i32>, stderr_tail: &[u8]) -> Value {
    let opt = |value: Option<i32>| match value {
        Some(number) => Value::Integer(number as i64),
        None => Value::Nil,
    };
    let mut map = crate::im::HashMap::new();
    map.insert(Value::Keyword("success".into()), Value::Boolean(success));
    map.insert(Value::Keyword("code".into()), opt(code));
    map.insert(Value::Keyword("signal".into()), opt(signal));
    map.insert(
        Value::Keyword("stderr".into()),
        Value::Buffer(Arc::new(parking_lot::Mutex::new(stderr_tail.to_vec()))),
    );
    Value::Map(std::sync::Arc::new(map))
}

fn read_bytes(read: ProcRead) -> Result<Vec<u8>, EvalError> {
    match read {
        ProcRead::Bytes(bytes) => Ok(bytes),
        ProcRead::Eof => Ok(Vec::new()),
        ProcRead::Timeout => Err(timeout()),
    }
}

fn mint_process(
    engine: &dyn EvalEngine,
    backend: &Arc<dyn AsyncProcHost>,
    process: u64,
    pid: u32,
) -> Result<Value, EvalError> {
    let Some(module) = engine.find_module(&["zio".into(), "proc".into()]) else {
        backend.close_process(process);
        return Err(EvalError::custom(
            "backend-failed: the zio.proc module is no longer loaded",
        ));
    };
    let Some(class) = module.env.get_owned("Process") else {
        backend.close_process(process);
        return Err(EvalError::custom(
            "backend-failed: the zio.proc module does not define Process",
        ));
    };
    let result = crate::builtins::zos_access::make_instance_fn(
        &[
            class,
            Value::Keyword("handle".into()),
            Value::Integer(process as i64),
            Value::Keyword("pid".into()),
            Value::Integer(pid as i64),
        ],
        engine,
    );
    if result.is_err() {
        backend.close_process(process);
    }
    result
}

pub(crate) fn outcome_value(
    engine: &dyn EvalEngine,
    backend: &Arc<dyn AsyncProcHost>,
    outcome: ProcOutcome,
) -> Result<Value, EvalError> {
    match outcome {
        ProcOutcome::Spawned { process, pid } => mint_process(engine, backend, process, pid),
        ProcOutcome::Read(read) => Ok(Value::Buffer(Arc::new(parking_lot::Mutex::new(
            read_bytes(read)?,
        )))),
        ProcOutcome::Written(n) => Ok(Value::Integer(n as i64)),
        ProcOutcome::StdinClosed | ProcOutcome::Closed | ProcOutcome::WaitTimedOut => {
            Ok(Value::Nil)
        }
        ProcOutcome::Exited {
            success,
            code,
            signal,
            stderr_tail,
        }
        | ProcOutcome::Killed {
            success,
            code,
            signal,
            stderr_tail,
        } => Ok(exit_map(success, code, signal, &stderr_tail)),
        ProcOutcome::Failed(host) => Err(failure(host)),
    }
}

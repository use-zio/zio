//! ADR-091 §3 root-level `HostIOHandler` substrate.
//!
//! Three pieces, none of which is a user-visible entry point:
//!
//! 1. [`ScopedFsHost`] — the script-run IoHost composition: the stream
//!    face (print/stdin/cwd) and the legacy text/byte file face stay
//!    with the base host, so a script's current grants are unchanged;
//!    the ADR-091 FS face (open_file/stat/list/mkdir/remove/rename/
//!    atomic) delegates to the authorized file host (in the CLI crate:
//!    `zio_host::authority_file_host`, the same `Authority` openat
//!    descriptor boundary the mounts use).
//! 2. The host bridge natives (`%host-open`, `%host-read`, …). They are
//!    NOT registered in the builtin base env: they are bound only in
//!    the private env the root handler is built in, so user code has no
//!    path to a raw host primitive — every FS/stream operation must go
//!    through `perform` (ADR-091 §3.2 不可旁路铁律).
//! 3. [`install_root_io_handler`] — evaluates the root handler source
//!    in that private env and returns the handler value. Installing it
//!    as the outermost effect prompt is the ADR-088 dispatch's job (the
//!    no-clause fallback consults it); this module only constructs it.
//!
//! Error classes crossing the bridge are the typed host categories the
//! substrate already emits (`artifact-unavailable`, `already-exists`,
//! `invalid-input`, `stream-closed`, `backend-failed`,
//! `capability-denied` / `CapabilityDenied`). The CapabilityDenied
//! category is never folded into another class (ADR-091 §2.50).

use std::collections::HashMap;
use std::sync::Arc;

use crate::context::EvalContext;
use crate::context::EvalEngine;
use crate::env::Env;
use crate::error::EvalError;
use crate::gc::Gc;
use crate::io::{EntryKind, HostOpenOutcome, HostStream, OpenMode, StreamPos};
use crate::value::{NativeFn, Value};

// ── 1. Script-run host composition ──────────────────────────────────

/// The script-run composition: streams and the legacy text/byte file
/// face stay with the base host (current grants unchanged), the ADR-091
/// FS face delegates to the authorized file host. The file host's
/// authority (granted roots, capability bits) is enforced inside that
/// host — this composite adds no permissions of its own.
pub struct ScopedFsHost {
    base: Arc<dyn IoHost>,
    files: Arc<dyn IoHost>,
}

use crate::io::IoHost;

impl ScopedFsHost {
    pub fn new(base: Arc<dyn IoHost>, files: Arc<dyn IoHost>) -> Self {
        ScopedFsHost { base, files }
    }
}

impl IoHost for ScopedFsHost {
    fn print(&self, msg: &str) -> Result<(), EvalError> {
        self.base.print(msg)
    }

    fn println(&self, msg: &str) -> Result<(), EvalError> {
        self.base.println(msg)
    }

    fn read_line(&self) -> Result<String, EvalError> {
        self.base.read_line()
    }

    fn read_stdin_bytes(&self, n: usize) -> Result<String, EvalError> {
        self.base.read_stdin_bytes(n)
    }

    fn current_dir(&self) -> Result<String, EvalError> {
        self.base.current_dir()
    }

    // Legacy file faces keep the base host's authority.
    fn read_file(&self, path: &str) -> Result<String, EvalError> {
        self.base.read_file(path)
    }

    fn write_file(&self, path: &str, data: &str) -> Result<(), EvalError> {
        self.base.write_file(path, data)
    }

    fn file_exists(&self, path: &str) -> Result<bool, EvalError> {
        self.base.file_exists(path)
    }

    fn canonicalize_path(&self, path: &str) -> Result<String, EvalError> {
        self.base.canonicalize_path(path)
    }

    fn is_directory(&self, path: &str) -> Result<bool, EvalError> {
        self.base.is_directory(path)
    }

    fn read_file_bytes(&self, path: &str) -> Result<Vec<u8>, EvalError> {
        self.base.read_file_bytes(path)
    }

    fn write_file_bytes(&self, path: &str, data: &[u8]) -> Result<(), EvalError> {
        self.base.write_file_bytes(path, data)
    }

    fn read_resource(&self, name: &str) -> Result<Vec<u8>, EvalError> {
        self.base.read_resource(name)
    }

    fn list_resources(&self) -> Result<Vec<String>, EvalError> {
        self.base.list_resources()
    }

    // ── ADR-091 FS face: the authorized file host decides ────────────

    fn open_file(&self, path: &str, mode: OpenMode) -> Result<Arc<dyn HostStream>, EvalError> {
        self.files.open_file(path, mode)
    }

    fn stat_path(&self, path: &str) -> Result<crate::io::EntryMeta, EvalError> {
        self.files.stat_path(path)
    }

    fn list_dir(&self, path: &str) -> Result<Vec<String>, EvalError> {
        self.files.list_dir(path)
    }

    fn make_dir(&self, path: &str, recursive: bool) -> Result<(), EvalError> {
        self.files.make_dir(path, recursive)
    }

    fn remove_path(&self, path: &str, recursive: bool) -> Result<(), EvalError> {
        self.files.remove_path(path, recursive)
    }

    fn rename_path(&self, from: &str, to: &str) -> Result<(), EvalError> {
        self.files.rename_path(from, to)
    }

    fn write_file_bytes_atomic(&self, path: &str, data: &[u8]) -> Result<(), EvalError> {
        self.files.write_file_bytes_atomic(path, data)
    }
}

// ── 2. Opaque host stream handles (ADR-091 §3.2) ────────────────────
//
// The language value of an opened host stream is an opaque ZOS object
// minted by `%host-open` from a private class defined only in the root
// handler's env — the object carries NO readable payload: its run
// identity (minted by the object runtime, never reused, never
// forgeable as a value) is the registry key. The actual
// `Arc<dyn HostStream>` lives in the CURRENT context's registry
// (`EvalEngine::host_stream*`), so ownership follows the context that
// opened the stream:
//
// - a forged handle (a re-minted instance of the private class via
//   `class-of`, or any other value) has no registry entry and refuses
//   typed — possession of a genuinely minted handle is the capability;
// - a handle smuggled across contexts finds no entry in the other
//   context's registry — no cross-session indexing;
// - dropping the context drops the registry, and with it every
//   still-open stream (the descriptor closes / the buffer commits on
//   drop) — the context-exit release path.

/// The identity of a minted opaque handle object, or a typed refusal
/// for anything else.
fn handle_identity(value: &Value, what: &str) -> Result<u64, EvalError> {
    let identity = match value {
        Value::Object(cell) => cell.header().identity,
        other => {
            return Err(EvalError::custom(format!(
                "invalid-input: {what} needs an opaque host stream handle, got {}",
                other.value_type()
            )));
        }
    };
    identity.ok_or_else(|| {
        EvalError::custom(format!(
            "stream-closed: {what} handle object carries no run identity"
        ))
    })
}

/// The live stream behind a handle value — registry membership in the
/// CURRENT context is the authorization. Forged, foreign and closed
/// handles all refuse with the same class (no membership oracle).
pub(crate) fn live_stream(
    value: &Value,
    what: &str,
    engine: &dyn EvalEngine,
) -> Result<Arc<dyn HostStream>, EvalError> {
    let identity = handle_identity(value, what)?;
    engine.host_stream(identity).ok_or_else(|| {
        EvalError::custom(format!(
            "stream-closed: {what} handle is not a live host stream of this context"
        ))
    })
}

// ── 3. Bridge natives ───────────────────────────────────────────────

fn open_mode_of(mode: &Value) -> Result<OpenMode, EvalError> {
    match mode {
        Value::Keyword(k) => match k.as_str() {
            "read" => Ok(OpenMode::Read),
            "write" => Ok(OpenMode::Write),
            "append" => Ok(OpenMode::Append),
            "read-write" => Ok(OpenMode::ReadWrite),
            "create-new" => Ok(OpenMode::CreateNew),
            other => Err(EvalError::custom(format!(
                "invalid-input: FSOpen mode :{other} is not a host open mode"
            ))),
        },
        other => Err(EvalError::custom(format!(
            "invalid-input: FSOpen mode must be a keyword, got {}",
            other.value_type()
        ))),
    }
}

fn path_of(value: &Value, what: &str) -> Result<String, EvalError> {
    match value {
        Value::String(s) => Ok((s.clone()).to_string()),
        other => Err(EvalError::custom(format!(
            "invalid-input: {what} needs a path string, got {}",
            other.value_type()
        ))),
    }
}

fn host_open(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 3 {
        return Err(EvalError::wrong_arg_count(3, args.len()));
    }
    let path = path_of(&args[0], "%host-open")?;
    let mode = open_mode_of(&args[1])?;
    let handle = engine.io().open_file(&path, mode)?;
    mint_host_handle(&args[2], handle, engine)
}

/// Mint the opaque handle object for an opened stream and bind the
/// stream to its run identity in THIS context's registry (ADR-091
/// §3.2). The run identity the object runtime mints is the whole
/// capability: the object carries no readable payload, and registry
/// membership is what authorizes every later bridge call.
fn mint_host_handle(
    class: &Value,
    stream: Arc<dyn HostStream>,
    engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    let (object, identity) =
        match crate::builtins::zos_access::make_instance_fn(std::slice::from_ref(class), engine)
            .and_then(|object| {
                handle_identity(&object, "%host-open").map(|identity| (object, identity))
            }) {
            Ok(handle) => handle,
            Err(error) => {
                let _ = stream.close();
                return Err(error);
            }
        };
    engine.host_stream_put(identity, stream);
    Ok(object)
}

// ── ADR-091 §3.3: the asynchronous FSOpen seam ──────────────────────

/// Match against the class committed in the IO module's own environment.
pub(crate) fn is_io_instance(op: &Value, module_env: &Gc<Env>, name: &str) -> bool {
    let Some(class_value) = module_env.get_owned(name) else {
        return false;
    };
    let Some(open_class) = crate::zos::class::class_object_ref(&class_value) else {
        return false;
    };
    let Some(op_class) = crate::zos::class::effect_instance_class(op) else {
        return false;
    };
    crate::zos::class::is_subclass_of(
        &crate::zos::class::committed_class(&op_class),
        &crate::zos::class::committed_class(&open_class),
    )
}

/// Submit an authorized I/O operation before taking down the fiber frame.
/// Only the default root handler takes this path. A registration refusal
/// raises at the perform point without parking the fiber.
pub(crate) fn begin_async_host_op(
    engine: &dyn EvalEngine,
    op: &Value,
) -> Result<Option<u64>, EvalError> {
    if !crate::vm::scheduler::in_fiber_root_loop() {
        return Ok(None);
    }
    let Some(scheduler) = crate::vm::scheduler::current_scheduler() else {
        return Ok(None);
    };
    // Root precedence: only the default assembly's lane may park. An
    // uninstalled slot means the consult would lazily assemble the
    // default; a cached failure must surface through that same consult.
    match engine.root_io_handler() {
        Some(_) => {
            if !engine.root_io_handler_trusted() {
                return Ok(None);
            }
        }
        None => {
            if engine.root_io_assembly_failed() {
                return Ok(None);
            }
        }
    }
    let Some(module) = engine.find_module(&["std".into(), "io".into()]) else {
        return Ok(None);
    };
    let owner = scheduler.borrow().id;
    if !is_io_instance(op, &module.env, "FSOpen") {
        if engine.async_proc().is_some()
            && let Some(proc_module) = engine.find_module(&["std".into(), "proc".into()])
            && let Some(request) = crate::hostproc::begin(engine, &proc_module.env, op, owner)?
        {
            return Ok(Some(request));
        }
        if let Some(request) = crate::hostnet::begin(engine, &module.env, op, owner)? {
            return Ok(Some(request));
        }
        // The remaining FS face (the path operations and the file
        // stream's read/write) rides the SAME disk queue as the open.
        return begin_async_fs_op(engine, &module.env, op, owner);
    }
    let Some(backend) = engine.async_fs() else {
        return Ok(None);
    };
    let instance = match op {
        Value::Object(object) => object
            .as_any()
            .downcast_ref::<crate::value::ZosInstance>()
            .ok_or_else(|| {
                EvalError::custom("invalid-input: FSOpen op is not a ZOS instance cell")
            })?,
        other => {
            return Err(EvalError::custom(format!(
                "invalid-input: FSOpen op must be an instance, got {}",
                other.value_type()
            )));
        }
    };
    crate::zos::class::ensure_migrated(instance, engine)?;
    let path = path_of(
        &crate::zos::class::read_instance_slot(instance, "path")?,
        "%host-open",
    )?;
    let mode = open_mode_of(&crate::zos::class::read_instance_slot(instance, "mode")?)?;
    // Scope guard (ADR-091 §2.1 :atomic): `:create-new` is the temp
    // acquisition `io--write-atomic` performs BEFORE its extent opens, so
    // a cancellation after the kernel created the file would close the
    // descriptor but leave the temp path with no owner — the pre-commit
    // cleanup owns that path and runs on the synchronous lane. General
    // modes keep the async lane; `:atomic` keeps its contract intact.
    if mode == OpenMode::CreateNew {
        return Ok(None);
    }
    if engine.ensure_host_stream_class()?.is_none() {
        return Ok(None);
    }
    let request = crate::vm::scheduler::next_request_id();
    backend.submit_open(owner, request, &path, mode)?;
    Ok(Some(request))
}

/// Submit one NON-open FS operation (the path operations and the file
/// stream's read/write) to the disk queue before the fiber frame comes
/// down. `Ok(None)` means the op is not an FS op this lane serves —
/// the caller keeps the synchronous root-handler face.
///
/// The stream operations resolve the handle from THIS context's
/// registry BEFORE the submission: registry membership IS the
/// capability, and the resolved `HostStream` is pure host data the
/// worker may carry. No Zio value, no GC handle and no continuation
/// crosses the thread boundary.
fn begin_async_fs_op(
    engine: &dyn EvalEngine,
    module_env: &Gc<Env>,
    op: &Value,
    owner: u64,
) -> Result<Option<u64>, EvalError> {
    let Some(backend) = engine.async_fs() else {
        return Ok(None);
    };
    if !backend.supports_fs_ops() {
        // The backend serves only the open: the other FS operations
        // keep the SYNCHRONOUS root-handler face.
        return Ok(None);
    }
    let request = match fs_op_of(engine, module_env, op)? {
        Some(request) => request,
        None => return Ok(None),
    };
    let identity = crate::vm::scheduler::next_request_id();
    backend.submit_op(owner, identity, request)?;
    Ok(Some(identity))
}

/// The FS request an op names, or `None` when the op is not one of
/// the FS operations this lane serves.
///
/// The class check comes FIRST: an op this lane does not serve must
/// DECLINE (`Ok(None)`), never raise. The perform point then keeps the
/// SYNCHRONOUS root-handler face, and an unrelated effect — a user
/// handler's own op, a process op — is never disturbed by this lane.
fn fs_op_of(
    engine: &dyn EvalEngine,
    module_env: &Gc<Env>,
    op: &Value,
) -> Result<Option<crate::io::HostFsOp>, EvalError> {
    use crate::io::HostFsOp;
    // The FAMILY check comes first — two lookups instead of eight. An op
    // outside the FS families is declined without touching the host.
    if !is_io_instance(op, module_env, "FSEffect")
        && !is_io_instance(op, module_env, "StreamEffect")
    {
        return Ok(None);
    }
    let stat = is_io_instance(op, module_env, "FSStat");
    let exists = is_io_instance(op, module_env, "FSExists");
    let list_dir = is_io_instance(op, module_env, "FSListDir");
    let mkdir = is_io_instance(op, module_env, "FSMkdir");
    let remove = is_io_instance(op, module_env, "FSRemove");
    let rename = is_io_instance(op, module_env, "FSRename");
    let read = is_io_instance(op, module_env, "StreamRead");
    let write = is_io_instance(op, module_env, "StreamWrite");
    if !(stat || exists || list_dir || mkdir || remove || rename || read || write) {
        // A member of an FS family this lane does not serve (a flush, a
        // seek, a close): DECLINE, never raise.
        return Ok(None);
    }
    // The op IS one of this lane's ops, so it is an effect instance by
    // construction — the downcast can only fail on a broken runtime.
    let instance = match op {
        Value::Object(object) => object
            .as_any()
            .downcast_ref::<crate::value::ZosInstance>()
            .ok_or_else(|| {
                EvalError::custom("invalid-input: an FS op is not a ZOS instance cell")
            })?,
        other => {
            return Err(EvalError::custom(format!(
                "invalid-input: an FS op must be an instance, got {}",
                other.value_type()
            )));
        }
    };
    crate::zos::class::ensure_migrated(instance, engine)?;
    let slot = |name: &str| -> Result<Value, EvalError> {
        crate::zos::class::read_instance_slot(instance, name)
    };
    // The shape refusals name the SAME bridge native the synchronous
    // face uses, so a malformed op reads identically on both lanes.
    let path =
        |name: &str, what: &str| -> Result<String, EvalError> { path_of(&slot(name)?, what) };
    let recursive = |name: &str, what: &str| -> Result<bool, EvalError> {
        match slot(name)? {
            Value::Boolean(value) => Ok(value),
            other => Err(EvalError::custom(format!(
                "invalid-input: {what} needs a boolean recursive flag, got {}",
                other.value_type()
            ))),
        }
    };
    if stat {
        return Ok(Some(HostFsOp::Stat {
            path: path("path", "%host-stat")?,
        }));
    }
    if exists {
        return Ok(Some(HostFsOp::Exists {
            path: path("path", "%host-exists")?,
        }));
    }
    if list_dir {
        return Ok(Some(HostFsOp::ListDir {
            path: path("path", "%host-list-dir")?,
        }));
    }
    if mkdir {
        return Ok(Some(HostFsOp::MakeDir {
            path: path("path", "%host-mkdir")?,
            recursive: recursive("recursive", "%host-mkdir")?,
        }));
    }
    if remove {
        return Ok(Some(HostFsOp::Remove {
            path: path("path", "%host-remove")?,
            recursive: recursive("recursive", "%host-remove")?,
        }));
    }
    if rename {
        // ADR-091 §2.1 `:atomic`: the rename IS the unique commit point
        // of `io--write-atomic`. Its pre-commit cleanup owns the temp
        // path and runs on the SYNCHRONOUS lane (a cleanup must never
        // park — see the perform point's refusal). Parking the rename
        // would put the commit point behind a suspension, so a
        // cancellation between the write and the rename could leave
        // the temp file owned by nobody. The rename therefore DECLINES
        // this lane and keeps the synchronous face: the commit point
        // stays exactly where the contract puts it.
        return Ok(None);
    }
    // The stream operations: only a FILE stream rides this lane. A TCP
    // or TLS stream belongs to the network substrate, and a stream this
    // context does not own is refused by the registry lookup — the
    // same membership check the synchronous bridge makes.
    let stream_value = slot("stream")?;
    let handle = match &stream_value {
        Value::Object(object) => object
            .as_any()
            .downcast_ref::<crate::value::ZosInstance>()
            .ok_or_else(|| {
                EvalError::custom("invalid-input: a stream op needs a stream instance")
            })?,
        other => {
            return Err(EvalError::custom(format!(
                "invalid-input: a stream op needs a stream instance, got {}",
                other.value_type()
            )));
        }
    };
    crate::zos::class::ensure_migrated(handle, engine)?;
    let handle_value = crate::zos::class::read_instance_slot(handle, "handle")?;
    let what = if read { "%host-read" } else { "%host-write" };
    let stream = live_stream(&handle_value, what, engine)?;
    if stream.tcp_handle().is_some() {
        // A TCP/TLS stream belongs to the network substrate, not the
        // disk queue: the lane declines and the network face keeps it.
        return Ok(None);
    }
    if read {
        let max_bytes = read_limit(&slot("max-bytes")?)?;
        let timeout = timeout_of(&slot("timeout-ms")?)?;
        return Ok(Some(HostFsOp::Read {
            stream,
            max_bytes,
            timeout,
        }));
    }
    let bytes = write_bytes(&slot("bytes")?, usize::MAX)?;
    let timeout = timeout_of(&slot("timeout-ms")?)?;
    Ok(Some(HostFsOp::Write {
        stream,
        bytes,
        timeout,
    }))
}
/// Mint the PUBLIC result a parked FS operation resumes with — the
/// SAME shape the root handler's synchronous clause returns. A refusal
/// comes back as the TYPED error the scheduler raises at the
/// suspension point (never a value sentinel).
pub(crate) fn fs_op_outcome_value(outcome: crate::io::HostFsOpOutcome) -> Result<Value, EvalError> {
    use crate::io::HostFsOpOutcome;
    match outcome {
        HostFsOpOutcome::Stat(meta) => {
            let kind = match meta.kind {
                EntryKind::File => Value::Keyword("file".into()),
                EntryKind::Directory => Value::Keyword("directory".into()),
                EntryKind::Other => Value::Keyword("other".into()),
            };
            // The keys are freshly minted `:keyword` values used as inert
            // identifiers here and never mutated, so hashing them cannot
            // change behind the map.
            #[allow(clippy::mutable_key_type)]
            let mut object = HashMap::new();
            object.insert(Value::Keyword("kind".into()), kind);
            object.insert(
                Value::Keyword("size".into()),
                Value::Integer(meta.size as i64),
            );
            object.insert(
                Value::Keyword("readonly".into()),
                Value::Boolean(meta.readonly),
            );
            object.insert(
                Value::Keyword("mtime-ms".into()),
                meta.modified_ms.map(Value::Integer).unwrap_or(Value::Nil),
            );
            Ok(Value::Map(std::sync::Arc::new(im::HashMap::from(object))))
        }
        HostFsOpOutcome::Exists(exists) => Ok(Value::Boolean(exists)),
        HostFsOpOutcome::ListDir(names) => Ok(Value::Vector(Arc::new(
            names
                .into_iter()
                .map(|s| Value::String(s.into()))
                .collect::<Vec<_>>()
                .into(),
        ))),
        HostFsOpOutcome::Done => Ok(Value::Nil),
        HostFsOpOutcome::Read(bytes) => Ok(Value::Buffer(Arc::new(parking_lot::Mutex::new(bytes)))),
        HostFsOpOutcome::Write(written) => Ok(Value::Integer(written as i64)),
        HostFsOpOutcome::Failed { class, message } => Err(typed_open_error(class, &message)),
    }
}

/// Mint the PUBLIC result the parked `FSOpen` perform resumes with — the
/// same shape the root handler's synchronous clause returns: a
/// `FileStream` whose `:handle` is the private capability object bound
/// in THIS context's registry and whose `:path` is the exact path the
/// outcome carried. A refusal comes back as the TYPED error the
/// scheduler raises at the suspension point (never a value sentinel).
pub(crate) fn open_outcome_value(
    engine: &dyn EvalEngine,
    outcome: HostOpenOutcome,
) -> Result<Value, EvalError> {
    let (path, stream) = match outcome {
        HostOpenOutcome::Opened { path, stream } => (path, stream),
        HostOpenOutcome::Failed { class, message } => {
            return Err(typed_open_error(class, &message));
        }
    };
    make_host_stream(
        engine,
        stream,
        "FileStream",
        "path",
        Value::String((path).into()),
    )
}

pub(crate) fn make_host_stream(
    engine: &dyn EvalEngine,
    stream: Arc<dyn HostStream>,
    class_name: &str,
    slot: &str,
    metadata: Value,
) -> Result<Value, EvalError> {
    let Some(module) = engine.find_module(&["std".into(), "io".into()]) else {
        let _ = stream.close();
        return Err(typed_open_error(
            "backend-failed",
            "the std.io module is no longer loaded",
        ));
    };
    let Some(stream_class) = module.env.get_owned(class_name) else {
        let _ = stream.close();
        return Err(typed_open_error(
            "backend-failed",
            &format!("the std.io module does not define {class_name}"),
        ));
    };
    let handle = match engine.ensure_host_stream_class() {
        Ok(Some(class)) => match mint_host_handle(&class, stream, engine) {
            Ok(object) => object,
            Err(error) => return Err(typed_open_error("backend-failed", &error.to_string())),
        },
        Ok(None) => {
            let _ = stream.close();
            return Err(typed_open_error(
                "backend-failed",
                "host stream handle class unavailable",
            ));
        }
        Err(error) => {
            let _ = stream.close();
            return Err(typed_open_error("backend-failed", &error.to_string()));
        }
    };
    let result = crate::builtins::zos_access::make_instance_fn(
        &[
            stream_class,
            Value::Keyword("handle".into()),
            handle.clone(),
            Value::Keyword(slot.into()),
            metadata,
        ],
        engine,
    );
    if result.is_err() {
        close_handle(engine, &handle);
    }
    result
}

/// Rebuild the substrate's typed error class on the VM thread: the
/// `class: detail` spelling every FS refusal already uses, so the
/// condition taxonomy and the tests' class assertions read it the same
/// way as a synchronous refusal.
fn typed_open_error(class: &str, message: &str) -> EvalError {
    EvalError::custom(format!("{class}: {message}"))
}

/// Explicitly dispose a finished open that no live wait will receive —
/// a cancellation or timeout that landed before the resume, or a wake
/// that lost its fiber. The opened descriptor closes exactly once; a
/// failure has nothing to release.
pub(crate) fn dispose_open_outcome(outcome: HostOpenOutcome) {
    if let HostOpenOutcome::Opened { stream, .. } = outcome {
        let _ = stream.close();
    }
}

/// Dispose the stream behind a DELIVERED but unadopted `FileStream` —
/// the fiber was cancelled between its wake and its next activation.
/// Reads the public result's `:handle` (the private capability object)
/// and closes the registry entry behind it: the descriptor's
/// exactly-once close, with no request-identity side table. `true` when
/// a live entry was found and closed.
pub(crate) fn dispose_delivered_open(engine: &dyn EvalEngine, delivered: &Value) -> bool {
    let Value::Object(object) = delivered else {
        return false;
    };
    let Some(instance) = object.as_any().downcast_ref::<crate::value::ZosInstance>() else {
        return false;
    };
    let Ok(handle) = crate::zos::class::read_instance_slot(instance, "handle") else {
        return false;
    };
    close_handle(engine, &handle)
}

fn close_handle(engine: &dyn EvalEngine, handle: &Value) -> bool {
    match handle_identity(handle, "%host-close") {
        Ok(identity) => match engine.host_stream_take(identity) {
            Some(stream) => {
                let _ = stream.close();
                true
            }
            None => false,
        },
        Err(_) => false,
    }
}

pub(crate) fn read_limit(value: &Value) -> Result<usize, EvalError> {
    match value {
        // max-bytes is an upper bound. Cap the allocation before converting to usize.
        Value::Integer(n) if *n >= 0 => Ok((*n).min(64 * 1024) as usize),
        other => Err(EvalError::custom(format!(
            "invalid-input: %host-read needs a non-negative byte count, got {}",
            other.value_type()
        ))),
    }
}

fn host_read(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 3 {
        return Err(EvalError::wrong_arg_count(3, args.len()));
    }
    let stream = live_stream(&args[0], "%host-read", engine)?;
    let bytes = stream.read_within(read_limit(&args[1])?, timeout_of(&args[2])?)?;
    Ok(Value::Buffer(Arc::new(parking_lot::Mutex::new(bytes))))
}

/// An op's `:timeout-ms` slot value (nil = the backend's own deadline).
fn timeout_of(value: &Value) -> Result<Option<std::time::Duration>, EvalError> {
    match value {
        Value::Nil => Ok(None),
        Value::Integer(ms) if *ms >= 0 => Ok(Some(std::time::Duration::from_millis(*ms as u64))),
        other => Err(EvalError::custom(format!(
            "invalid-input: a stream timeout must be a nonnegative integer or nil, got {}",
            other.value_type()
        ))),
    }
}

pub(crate) fn write_bytes(value: &Value, limit: usize) -> Result<Vec<u8>, EvalError> {
    match value {
        Value::Buffer(buffer) => {
            let bytes = buffer.lock();
            Ok(bytes[..bytes.len().min(limit)].to_vec())
        }
        other => Err(EvalError::custom(format!(
            "invalid-input: %host-write needs a Buffer, got {}",
            other.value_type()
        ))),
    }
}

fn host_write(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 3 {
        return Err(EvalError::wrong_arg_count(3, args.len()));
    }
    let stream = live_stream(&args[0], "%host-write", engine)?;
    let limit = if stream.tcp_handle().is_some() {
        crate::hostnet::TCP_WRITE_CHUNK
    } else {
        usize::MAX
    };
    let written = stream.write_within(&write_bytes(&args[1], limit)?, timeout_of(&args[2])?)?;
    Ok(Value::Integer(written as i64))
}

fn host_flush(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    live_stream(&args[0], "%host-flush", engine)?.flush()?;
    Ok(Value::Nil)
}

fn host_seek(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 3 {
        return Err(EvalError::wrong_arg_count(3, args.len()));
    }
    let stream = live_stream(&args[0], "%host-seek", engine)?;
    let offset = match &args[1] {
        Value::Integer(n) => *n,
        other => {
            return Err(EvalError::custom(format!(
                "invalid-input: %host-seek needs an integer offset, got {}",
                other.value_type()
            )));
        }
    };
    let pos = match &args[2] {
        Value::Keyword(k) => match k.as_str() {
            "start" => {
                if offset < 0 {
                    return Err(EvalError::custom(
                        "invalid-input: :start seek offset must not be negative",
                    ));
                }
                StreamPos::Start(offset as u64)
            }
            "current" => StreamPos::Current(offset),
            "end" => StreamPos::End(offset),
            other => {
                return Err(EvalError::custom(format!(
                    "invalid-input: seek whence :{other} must be :start :current or :end"
                )));
            }
        },
        other => {
            return Err(EvalError::custom(format!(
                "invalid-input: %host-seek needs a keyword whence, got {}",
                other.value_type()
            )));
        }
    };
    let position = stream.seek(pos)?;
    Ok(Value::Integer(position as i64))
}

fn host_close(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    // Close is idempotent: a handle already taken out of the registry
    // (or never owned by this context) closes nothing and succeeds —
    // the stream's own close is the exact-once point.
    let identity = handle_identity(&args[0], "%host-close")?;
    if let Some(handle) = engine.host_stream_take(identity) {
        handle.close()?;
    }
    Ok(Value::Nil)
}

fn host_stat(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let path = path_of(&args[0], "%host-stat")?;
    let meta = engine.io().stat_path(&path)?;
    let kind = match meta.kind {
        EntryKind::File => Value::Keyword("file".into()),
        EntryKind::Directory => Value::Keyword("directory".into()),
        EntryKind::Other => Value::Keyword("other".into()),
    };
    // The keys are freshly minted `:keyword` values used as inert identifiers
    // here and never mutated, so hashing them cannot change behind the map.
    #[allow(clippy::mutable_key_type)]
    let mut object = HashMap::new();
    object.insert(Value::Keyword("kind".into()), kind);
    object.insert(
        Value::Keyword("size".into()),
        Value::Integer(meta.size as i64),
    );
    object.insert(
        Value::Keyword("readonly".into()),
        Value::Boolean(meta.readonly),
    );
    object.insert(
        Value::Keyword("mtime-ms".into()),
        meta.modified_ms.map(Value::Integer).unwrap_or(Value::Nil),
    );
    Ok(Value::Map(std::sync::Arc::new(im::HashMap::from(object))))
}

fn host_exists(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let path = path_of(&args[0], "%host-exists")?;
    match engine.io().stat_path(&path) {
        Ok(_) => Ok(Value::Boolean(true)),
        Err(EvalError::Custom(message, _)) if message.starts_with("artifact-unavailable:") => {
            Ok(Value::Boolean(false))
        }
        Err(error) => Err(error),
    }
}

fn host_list_dir(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let path = path_of(&args[0], "%host-list-dir")?;
    let names = engine.io().list_dir(&path)?;
    Ok(Value::Vector(Arc::new(
        names
            .into_iter()
            .map(|s| Value::String(s.into()))
            .collect::<Vec<_>>()
            .into(),
    )))
}

fn host_mkdir(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let path = path_of(&args[0], "%host-mkdir")?;
    let recursive = match &args[1] {
        Value::Boolean(b) => *b,
        other => {
            return Err(EvalError::custom(format!(
                "invalid-input: %host-mkdir needs a boolean recursive flag, got {}",
                other.value_type()
            )));
        }
    };
    engine.io().make_dir(&path, recursive)?;
    Ok(Value::Nil)
}

fn host_remove(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let path = path_of(&args[0], "%host-remove")?;
    let recursive = match &args[1] {
        Value::Boolean(b) => *b,
        other => {
            return Err(EvalError::custom(format!(
                "invalid-input: %host-remove needs a boolean recursive flag, got {}",
                other.value_type()
            )));
        }
    };
    engine.io().remove_path(&path, recursive)?;
    Ok(Value::Nil)
}

fn host_rename(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let from = path_of(&args[0], "%host-rename")?;
    let to = path_of(&args[1], "%host-rename")?;
    engine.io().rename_path(&from, &to)?;
    Ok(Value::Nil)
}

/// Bind the bridge natives into `env`. Called only for the root
/// handler's private env — never the builtin base env — so user code
/// has no path to a raw host primitive.
fn register_bridge(env: &Gc<Env>) {
    type Bridge = fn(&[Value], &dyn EvalEngine) -> Result<Value, EvalError>;
    for (name, function) in [
        ("%host-open", host_open as Bridge),
        ("%host-read", host_read as Bridge),
        ("%host-write", host_write as Bridge),
        ("%host-flush", host_flush as Bridge),
        ("%host-seek", host_seek as Bridge),
        ("%host-close", host_close as Bridge),
        ("%host-stat", host_stat as Bridge),
        ("%host-exists", host_exists as Bridge),
        ("%host-list-dir", host_list_dir as Bridge),
        ("%host-mkdir", host_mkdir as Bridge),
        ("%host-remove", host_remove as Bridge),
        ("%host-rename", host_rename as Bridge),
    ] {
        env.set_fn(
            name.into(),
            Value::NativeFunction(Arc::new(NativeFn::new(name, function))),
        );
    }
    for (name, operation) in [
        ("%host-tcp-connect", "TCPConnect"),
        ("%host-tcp-listen", "TCPListen"),
        ("%host-tcp-accept", "TCPAccept"),
        ("%host-tls-upgrade", "TLSUpgrade"),
    ] {
        env.set_fn(
            name.into(),
            Value::NativeFunction(Arc::new(NativeFn::new(name, move |args, engine| {
                if args.len() != 1 {
                    return Err(EvalError::wrong_arg_count(1, args.len()));
                }
                crate::hostnet::run_endpoint(engine, &args[0], operation)
            }))),
        );
    }
    for (name, operation) in [
        ("%host-proc-spawn", "ProcSpawn"),
        ("%host-proc-read", "ProcRead"),
        ("%host-proc-write", "ProcWrite"),
        ("%host-proc-close-input", "ProcCloseInput"),
        ("%host-proc-wait", "ProcWait"),
        ("%host-proc-kill", "ProcKill"),
    ] {
        env.set_fn(
            name.into(),
            Value::NativeFunction(Arc::new(NativeFn::new(name, move |args, engine| {
                if args.len() != 1 {
                    return Err(EvalError::wrong_arg_count(1, args.len()));
                }
                crate::hostproc::run_endpoint(engine, &args[0], operation)
            }))),
        );
    }
}

// ── 4. Root handler construction ────────────────────────────────────

/// The root-level `HostIOHandler` definition (ADR-091 §3.1). Runs in the
/// instruction VM — `(handler …)` is a VM-only form the AST bootstrap
/// must not fake a second surface for — in a private env holding the
/// bridge natives; the `std.io` op classes are required first (the
/// fallback gate). The resulting handler value is the outermost
/// fallback every `perform` falls to when no user handler matches. Its
/// clauses only re-enter the host substrate — nothing here widens
/// authority.
///
/// The private handle-object class: defined ONLY in the root handler's
/// env, so user code has no binding for it. Instances carry no slots —
/// the run identity the object runtime mints is the whole capability,
/// and the bridge binds it to the opened stream in the context's
/// registry.
pub const ROOT_IO_HANDLER_CLASS: &str = r#"(defclass zio--host-stream nil ())"#;
pub const ROOT_IO_HANDLER_REQUIRE: &str = r#"(require [std/io
         :refer [FSOpen FSStat FSExists FSListDir FSMkdir FSRemove FSRename
                 StreamRead StreamWrite StreamFlush StreamSeek StreamClose
                 FileStream]])"#;
pub const ROOT_IO_HANDLER_SOURCE: &str = r#"
(def zio--root-io-handler
  (handler
    (FSOpen (ev)
      (resume (make-instance FileStream
                :handle (%host-open (slot-value ev :path) (slot-value ev :mode) zio--host-stream)
                :path (slot-value ev :path))))
    (StreamRead (ev)
      (resume (%host-read (slot-value (slot-value ev :stream) :handle)
                          (slot-value ev :max-bytes)
                          (slot-value ev :timeout-ms))))
    (StreamWrite (ev)
      (resume (%host-write (slot-value (slot-value ev :stream) :handle)
                           (slot-value ev :bytes)
                           (slot-value ev :timeout-ms))))
    (StreamFlush (ev)
      (resume (%host-flush (slot-value (slot-value ev :stream) :handle))))
    (StreamSeek (ev)
      (resume (%host-seek (slot-value (slot-value ev :stream) :handle)
                          (slot-value ev :offset)
                          (slot-value ev :whence))))
    (StreamClose (ev)
      (resume (%host-close (slot-value (slot-value ev :stream) :handle))))
    (FSStat (ev)
      (resume (%host-stat (slot-value ev :path))))
    (FSExists (ev)
      (resume (%host-exists (slot-value ev :path))))
    (FSListDir (ev)
      (resume (%host-list-dir (slot-value ev :path))))
    (FSMkdir (ev)
      (resume (%host-mkdir (slot-value ev :path) (slot-value ev :recursive))))
    (FSRemove (ev)
      (resume (%host-remove (slot-value ev :path) (slot-value ev :recursive))))
    (FSRename (ev)
      (resume (%host-rename (slot-value ev :from) (slot-value ev :to))))))
"#;

const TCP_ROOT_IO_CLAUSES: &str = r#"
    (TCPConnect (ev) (resume (%host-tcp-connect ev)))
    (TCPListen (ev) (resume (%host-tcp-listen ev)))
    (TCPAccept (ev) (resume (%host-tcp-accept ev)))
    (TLSUpgrade (ev) (resume (%host-tls-upgrade ev)))"#;

/// The process lane's clauses, sourced from `std.proc` (a separate
/// library that requires `std.io`). They are appended only when that
/// module resolves for this run, so a host shipping no process library
/// keeps the typed unhandled-effect refusal.
const PROC_ROOT_IO_CLAUSES: &str = r#"
    (ProcSpawn (ev) (resume (%host-proc-spawn ev)))
    (ProcRead (ev) (resume (%host-proc-read ev)))
    (ProcWrite (ev) (resume (%host-proc-write ev)))
    (ProcCloseInput (ev) (resume (%host-proc-close-input ev)))
    (ProcWait (ev) (resume (%host-proc-wait ev)))
    (ProcKill (ev) (resume (%host-proc-kill ev)))"#;

/// Build the root IO handler for `ctx` and install it in the context's
/// root-handler slot (ADR-091 §3.1). Two real-VM units run in one
/// private env (child of the context root) that carries the bridge
/// natives and nothing else:
///
/// 1. The `std.io` module itself, loaded through the context's own
///    loader (one resolution, reused by the require below via the
///    ModuleTable cache). `Ok(None)` means ONLY that the module is not
///    found for this run's roots — the documented no-IO-library
///    fallback: the slot stays empty and the first IO `perform`
///    refuses with a typed unhandled-effect error instead of pretending
///    a backend exists. A module that resolves but fails to load, or
///    any error after a successful load (broken body, bad dependency,
///    authorization, export conflict), is a REAL installation failure
///    and surfaces as `Err`.
/// 2. `ROOT_IO_HANDLER_REQUIRE` — installs the op classes into the
///    private env (the load above already cached the module).
/// 3. `ROOT_IO_HANDLER_CLASS` — the private zero-slot handle-object
///    class `zio--host-stream` (the capability value `%host-open`
///    mints; see section 2).
/// 4. `ROOT_IO_HANDLER_SOURCE` — the `(handler …)` definition, a
///    VM-only form (the AST evaluator refuses it). Any failure here is
///    a real installation failure and surfaces as `Err`.
///
/// The resulting handler value lands in
/// `EvalContext::set_root_io_handler`; the effect dispatch's no-clause
/// fallback consults that slot after the language handler chain and
/// the scheduler fallback decline — installing it there is the whole
/// installation; no other registration exists. `Ok(Some(handler)))`
/// also returns the handler for hosts that want to compose or log it.
pub fn install_root_io_handler(ctx: &EvalContext) -> Result<Option<Value>, EvalError> {
    let env = Gc::new(Env::new(Some(ctx.env.clone())));
    register_bridge(&env);
    let run_unit = |name: &str, source: &str| -> Result<Value, EvalError> {
        let module = crate::bytecode::compile_source(ctx, name, source)?;
        crate::vm::loader::execute_module_in(ctx, &module, &env)
    };
    // The fallback gate sits at the RESOLUTION seam, not around the
    // whole require unit: the armed resolver probe answers ONLY whether
    // `std.io` itself resolves under this run's granted roots — that,
    // and nothing else, is the documented no-IO-library fallback
    // (`Ok(None)`). A probe error is a real resolution refusal (outside
    // the roots, invalid name, IO failure) and surfaces; once the
    // module resolves, EVERY load error is the library being broken —
    // a missing transitive dependency, a broken body, an authorization
    // refusal, an export conflict — and surfaces as `Err`. The load
    // registers in the ModuleTable, so the require unit below reuses
    // the resolution instead of a second disk/authority walk.
    let zio_io: Vec<String> = vec!["std".into(), "io".into()];
    let loaded = ctx.modules.borrow().is_loaded(&zio_io);
    if !loaded {
        // Bundles can provide the module directly, without a filesystem root.
        let resolvable = match ctx.root_resolver.borrow().as_ref() {
            None => true,
            Some(probe) => probe(&zio_io)?,
        };
        if !resolvable {
            return Ok(None);
        }
        let loader = ctx.loader.borrow();
        match loader.as_ref() {
            None => return Ok(None),
            Some(load) => {
                load(&zio_io, "std/io", &env)?;
            }
        }
    }
    run_unit("zio-root-io-require", ROOT_IO_HANDLER_REQUIRE)?;
    let has_tcp = ctx
        .modules
        .borrow()
        .find(&zio_io)
        .is_some_and(|module| module.env.get_owned("TCPConnect").is_some());
    if has_tcp {
        run_unit(
            "zio-root-io-tcp-require",
            "(require [std/io :refer [TCPConnect TCPListen TCPAccept TLSUpgrade]])",
        )?;
    }
    // The process lane lives in `std/proc`, a separate library that
    // requires `std/io`. Load it only when it resolves for this run's
    // roots; a host that ships no process library keeps the typed
    // unhandled-effect refusal instead of a clause calling a native the
    // root handler cannot reach anyway.
    let zio_proc: Vec<String> = vec!["std".into(), "proc".into()];
    let proc_loaded = ctx.modules.borrow().is_loaded(&zio_proc);
    let proc_resolvable = match ctx.root_resolver.borrow().as_ref() {
        None => proc_loaded,
        Some(probe) => probe(&zio_proc)?,
    };
    if proc_resolvable && !proc_loaded {
        let loader = ctx.loader.borrow();
        match loader.as_ref() {
            None => {
                return Err(EvalError::custom(
                    "backend-failed: std.proc resolves but no module loader is installed",
                ));
            }
            Some(load) => {
                load(&zio_proc, "std/proc", &env)?;
            }
        }
    }
    let has_proc = proc_resolvable
        && ctx
            .modules
            .borrow()
            .find(&zio_proc)
            .is_some_and(|module| module.env.get_owned("ProcSpawn").is_some());
    if has_proc {
        run_unit(
            "zio-root-io-proc-require",
            "(require [std/proc :refer [ProcSpawn ProcRead ProcWrite ProcCloseInput ProcWait ProcKill]])",
        )?;
    }
    // The private zero-slot handle class is the SAME value the parked
    // asynchronous open mints from (`EvalContext::ensure_host_stream_class`
    // assembles it once per context); binding the cached value here keeps
    // one capability shape across both faces instead of compiling a
    // second, look-alike class.
    let handle_class = ctx.ensure_host_stream_class()?.ok_or_else(|| {
        EvalError::custom("invalid-input: the private host-stream class could not be assembled")
    })?;
    env.set("zio--host-stream".into(), handle_class);
    let mut clauses = String::new();
    if has_tcp {
        clauses.push_str(TCP_ROOT_IO_CLAUSES);
    }
    if has_proc {
        clauses.push_str(PROC_ROOT_IO_CLAUSES);
    }
    if clauses.is_empty() {
        run_unit("zio-root-io", ROOT_IO_HANDLER_SOURCE)?;
    } else {
        let source = ROOT_IO_HANDLER_SOURCE.replacen("(handler", &format!("(handler{clauses}"), 1);
        run_unit("zio-root-io", &source)?;
    }
    let handler = env.get("zio--root-io-handler").ok_or_else(|| {
        EvalError::custom("invalid-input: root IO handler source produced no handler value")
    })?;
    // The DEFAULT substrate assembly: the asynchronous FSOpen lane is
    // this handler's fast path (a host-configured handler via the public
    // setter keeps its synchronous consult instead).
    ctx.install_default_root_io_handler(handler.clone());
    Ok(Some(handler))
}

/// ADR-091 §3.1 lazy-once assembly, consulted by the dispatch's
/// no-clause fallback when the root slot is empty (the script-run
/// launcher defers the install — a normal run must not pay the
/// full-library load it never uses; measured: ~49s of eager `std.io`
/// compilation per CLI invocation under `--lib-dir`). The gates, in
/// order:
///
/// 1. installed — fast path;
/// 2. the authoritative `std.io` module is ALREADY loaded, by canonical
///    module identity in the shared table — an unmatched unknown
///    keyword/effect never triggers a library load here; absent →
///    `Ok(None)` and the typed unhandled-effect refusal stands;
/// 3. the op really is an IO op: its class chain hits the IOEffect
///    family as committed in the loaded module's OWN env — class
///    identity, never a name, so a user-defined same-named class never
///    passes and the check never reads a user-visible binding;
/// 4. a previous assembly failed — the SAME real error is raised
///    again (cached, never re-loaded) — and ONLY for such an op, so
///    the cached IO failure never leaks to an unrelated unmatched op;
/// 5. assemble once — the require unit reuses the table's cache, so
///    the whole assembly is the handler sources' compile, not a
///    second library load.
///
/// `Ok(None)` never latches: a module loaded (or such an op performed)
/// later assembles then. Only a real failure latches, via the cached
/// error on the context.
pub fn ensure_root_io_handler(ctx: &EvalContext, op: &Value) -> Result<Option<Value>, EvalError> {
    if let Some(handler) = ctx.root_io_handler() {
        return Ok(Some(handler));
    }
    // Judgments BEFORE the failure cache: the cache holds an IO
    // assembly failure, and it must re-surface only for an op this
    // lazy path would assemble for anyway — an unrelated unmatched op
    // (unknown keyword, foreign effect) keeps its own typed refusal
    // and never sees the IO error.
    let module = match ctx.modules.borrow().find(&["std".into(), "io".into()]) {
        Some(module) => module.clone(),
        None => return Ok(None),
    };
    if !op_is_io_effect(op, &module.env) {
        return Ok(None);
    }
    if let Some(failure) = ctx.root_io_failure() {
        return Err(failure);
    }
    match install_root_io_handler(ctx) {
        Ok(result) => Ok(result),
        Err(error) => {
            ctx.cache_root_io_failure(error.clone());
            Err(error)
        }
    }
}

/// Whether the unmatched op is a real IO op. The authority is the
/// `IOEffect` class committed in the loaded `std.io` module's OWN env —
/// `get_owned`, never the parent chain: the module env's parents are
/// user-visible space, and a root-level same-named binding there is
/// never the library's. The binding must be an actual class object,
/// judged at its committed revision; the op's own committed class (an
/// effect instance) walks the same committed ancestry via
/// `is_subclass_of`. A bare name, a non-class value, a non-effect op,
/// or a same-named user class never authorizes.
pub(crate) fn op_is_io_effect(op: &Value, module_env: &Gc<Env>) -> bool {
    let Some(root) = module_env.get_owned("IOEffect") else {
        return false;
    };
    let Some(root_class) = crate::zos::class::class_object_ref(&root) else {
        return false;
    };
    let Some(op_class) = crate::zos::class::effect_instance_class(op) else {
        return false;
    };
    crate::zos::class::is_subclass_of(
        &crate::zos::class::committed_class(&op_class),
        &crate::zos::class::committed_class(&root_class),
    )
}

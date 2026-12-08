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
use crate::io::{EntryKind, HostStream, OpenMode, StreamPos};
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
fn live_stream(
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
        Value::String(s) => Ok(s.clone()),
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
    // Mint the opaque handle object from the private class the clause
    // passes in (defined only in the root handler's env) and bind the
    // stream to its run identity in THIS context's registry.
    let object = crate::builtins::zos_access::make_instance_fn(&[args[2].clone()], engine)?;
    let identity = handle_identity(&object, "%host-open")?;
    engine.host_stream_put(identity, handle);
    Ok(object)
}

fn host_read(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let stream = live_stream(&args[0], "%host-read", engine)?;
    let max = match &args[1] {
        Value::Integer(n) if *n >= 0 => *n as usize,
        other => {
            return Err(EvalError::custom(format!(
                "invalid-input: %host-read needs a non-negative byte count, got {}",
                other.value_type()
            )));
        }
    };
    let bytes = stream.read(max)?;
    Ok(Value::Buffer(Arc::new(parking_lot::Mutex::new(bytes))))
}

fn host_write(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let stream = live_stream(&args[0], "%host-write", engine)?;
    let bytes = match &args[1] {
        Value::Buffer(b) => b.lock().clone(),
        other => {
            return Err(EvalError::custom(format!(
                "invalid-input: %host-write needs a Buffer, got {}",
                other.value_type()
            )));
        }
    };
    let written = stream.write(&bytes)?;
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
    Ok(Value::Map(im::HashMap::from(object)))
}

fn host_exists(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let path = path_of(&args[0], "%host-exists")?;
    Ok(Value::Boolean(engine.io().stat_path(&path).is_ok()))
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
            .map(Value::String)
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
}

// ── 4. Root handler construction ────────────────────────────────────

/// The root-level `HostIOHandler` definition (ADR-091 §3.1). Runs in the
/// instruction VM — `(handler …)` is a VM-only form the AST bootstrap
/// must not fake a second surface for — in a private env holding the
/// bridge natives; the `zio.io` op classes are required first (the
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
pub const ROOT_IO_HANDLER_REQUIRE: &str = r#"(require :zio.io
         :refer [FSOpen FSStat FSExists FSListDir FSMkdir FSRemove FSRename
                 StreamRead StreamWrite StreamFlush StreamSeek StreamClose
                 FileStream])"#;
pub const ROOT_IO_HANDLER_SOURCE: &str = r#"
(def zio--root-io-handler
  (handler
    (FSOpen (ev)
      (resume (make-instance FileStream
                :handle (%host-open (slot-value ev :path) (slot-value ev :mode) zio--host-stream)
                :path (slot-value ev :path))))
    (StreamRead (ev)
      (resume (%host-read (slot-value (slot-value ev :stream) :handle)
                          (slot-value ev :max-bytes))))
    (StreamWrite (ev)
      (resume (%host-write (slot-value (slot-value ev :stream) :handle)
                           (slot-value ev :bytes))))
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

/// Build the root IO handler for `ctx` and install it in the context's
/// root-handler slot (ADR-091 §3.1). Two real-VM units run in one
/// private env (child of the context root) that carries the bridge
/// natives and nothing else:
///
/// 1. The `zio.io` module itself, loaded through the context's own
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
    // `zio.io` itself resolves under this run's granted roots — that,
    // and nothing else, is the documented no-IO-library fallback
    // (`Ok(None)`). A probe error is a real resolution refusal (outside
    // the roots, invalid name, IO failure) and surfaces; once the
    // module resolves, EVERY load error is the library being broken —
    // a missing transitive dependency, a broken body, an authorization
    // refusal, an export conflict — and surfaces as `Err`. The load
    // registers in the ModuleTable, so the require unit below reuses
    // the resolution instead of a second disk/authority walk.
    let zio_io: Vec<String> = vec!["zio".into(), "io".into()];
    let resolvable = {
        let resolver = ctx.root_resolver.borrow();
        match resolver.as_ref() {
            // No armed probe: never guess a fallback — the load itself
            // decides, and every error it raises surfaces.
            None => true,
            Some(probe) => probe(&zio_io)?,
        }
    };
    if !resolvable {
        return Ok(None);
    }
    {
        let loader = ctx.loader.borrow();
        match loader.as_ref() {
            None => return Ok(None),
            Some(load) => {
                load(&zio_io, "zio/io", &env)?;
            }
        }
    }
    run_unit("zio-root-io-require", ROOT_IO_HANDLER_REQUIRE)?;
    run_unit("zio-root-io-class", ROOT_IO_HANDLER_CLASS)?;
    run_unit("zio-root-io", ROOT_IO_HANDLER_SOURCE)?;
    let handler = env.get("zio--root-io-handler").ok_or_else(|| {
        EvalError::custom("invalid-input: root IO handler source produced no handler value")
    })?;
    ctx.set_root_io_handler(handler.clone());
    Ok(Some(handler))
}

/// ADR-091 §3.1 lazy-once assembly, consulted by the dispatch's
/// no-clause fallback when the root slot is empty (the script-run
/// launcher defers the install — a normal run must not pay the
/// full-library load it never uses; measured: ~49s of eager `zio.io`
/// compilation per CLI invocation under `--lib-dir`). The gates, in
/// order:
///
/// 1. installed — fast path;
/// 2. the authoritative `zio.io` module is ALREADY loaded, by canonical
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
    let module = match ctx.modules.borrow().find(&["zio".into(), "io".into()]) {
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
/// `IOEffect` class committed in the loaded `zio.io` module's OWN env —
/// `get_owned`, never the parent chain: the module env's parents are
/// user-visible space, and a root-level same-named binding there is
/// never the library's. The binding must be an actual class object,
/// judged at its committed revision; the op's own committed class (an
/// effect instance) walks the same committed ancestry via
/// `is_subclass_of`. A bare name, a non-class value, a non-effect op,
/// or a same-named user class never authorizes.
fn op_is_io_effect(op: &Value, module_env: &Gc<Env>) -> bool {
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

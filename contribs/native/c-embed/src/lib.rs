//! C embedding SDK for the Zio runtime (ADR-094, C host embedding).
//!
//! The crate is the `zio_embed` rlib plus the C static and dynamic
//! libraries. Everything that crosses the ABI is a fixed-width scalar, a
//! pointer+len pair or an opaque id; no Rust type, allocator object or
//! stack frame is exposed. Every entry point catches Rust panics so no
//! unwind crosses the boundary.

#![allow(non_camel_case_types)]
// The exported C entry points cannot be Rust `unsafe fn`: the header, not
// Rust, is the caller contract. Each one validates NULL and length at the
// boundary before it touches a pointer (see `borrow_bytes`/`prepare`), so
// the lint's "might dereference" is the documented C side of the ABI, not
// an overlooked Rust caller.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{CStr, c_char, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use num_bigint::{BigInt, Sign};
use parking_lot::Mutex as ParkingMutex;
use zio_core::cffi::OpaqueHandle;
use zio_core::error::EvalError;
use zio_core::harness::{
    Budgets, Capability, CapabilitySet, ModuleSession, RunResult, Session, SessionDefaults,
};
use zio_core::value::{NativeFn, Value};

// ── ABI constants ──────────────────────────────────────────────────────

pub const ZIO_EMBED_ABI_MAJOR: u32 = 0;
pub const ZIO_EMBED_ABI_MINOR: u32 = 1;

const ZIO_VALUE_NIL: u32 = 0;
const ZIO_VALUE_BOOL: u32 = 1;
const ZIO_VALUE_INT64: u32 = 2;
const ZIO_VALUE_DOUBLE: u32 = 3;
const ZIO_VALUE_UTF8: u32 = 4;
const ZIO_VALUE_BYTES: u32 = 5;
const ZIO_VALUE_BIGINT: u32 = 6;
const ZIO_VALUE_HANDLE: u32 = 7;
const ZIO_VALUE_CALLBACK: u32 = 8;

const KNOWN_CAPABILITIES: u64 = (1u64 << 8) - 1;

#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum zio_status {
    ZIO_OK = 0,
    ZIO_ERR_INVALID_ARGUMENT = 1,
    ZIO_ERR_ABI_MISMATCH = 2,
    ZIO_ERR_OUT_OF_MEMORY = 3,
    ZIO_ERR_THREAD = 4,
    ZIO_ERR_SESSION_CLOSED = 5,
    ZIO_ERR_NOT_LOADED = 6,
    ZIO_ERR_EXPORT_NOT_FOUND = 7,
    ZIO_ERR_UNSUPPORTED_VALUE = 8,
    ZIO_ERR_STALE_HANDLE = 9,
    ZIO_ERR_BUDGET = 10,
    ZIO_ERR_CAPABILITY_DENIED = 11,
    ZIO_ERR_LOAD_FAILED = 12,
    ZIO_ERR_CALL_FAILED = 13,
    ZIO_ERR_BUSY = 14,
    ZIO_ERR_PANIC = 15,
    ZIO_ERR_INTERNAL = 16,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct zio_utf8 {
    pub ptr: *const c_char,
    pub len: usize,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct zio_bytes {
    pub ptr: *const u8,
    pub len: usize,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct zio_bigint {
    pub sign: i32,
    pub magnitude: *const u8,
    pub len: usize,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct zio_handle {
    pub session: u64,
    pub generation: u64,
}

pub type zio_callback_fn =
    unsafe extern "C" fn(*mut c_void, *const zio_value, usize, *mut zio_value) -> zio_status;

#[repr(C)]
#[derive(Copy, Clone)]
pub struct zio_callback {
    pub fn_: Option<zio_callback_fn>,
    pub user: *mut c_void,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub union zio_value_data {
    pub boolean: bool,
    pub int64: i64,
    pub double_: f64,
    pub utf8: zio_utf8,
    pub bytes: zio_bytes,
    pub bigint: zio_bigint,
    pub handle: zio_handle,
    pub callback: zio_callback,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct zio_value {
    pub kind: u32,
    pub data: zio_value_data,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct zio_session_options {
    pub struct_size: u32,
    pub abi_major: u32,
    pub abi_minor: u32,
    pub _reserved: u32,
    pub capabilities: u64,
    pub fuel: u64,
    pub max_duration_ms: u64,
    pub max_depth: u64,
    pub max_output_bytes: u64,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct zio_call_result {
    /// Caller-declared capacity of this struct (see the header). The
    /// library writes only the fields that fit.
    pub struct_size: u32,
    pub status: zio_status,
    pub value: zio_value,
    pub error_class: *mut c_char,
    pub error_message: *mut c_char,
    pub error_source: *mut c_char,
    pub fuel_spent: u64,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct zio_load_result {
    pub struct_size: u32,
    pub status: zio_status,
    pub module: *mut c_char,
    pub exports: *mut *mut c_char,
    pub export_count: usize,
    pub error_class: *mut c_char,
    pub error_message: *mut c_char,
    pub error_source: *mut c_char,
    pub fuel_spent: u64,
}

#[repr(C)]
pub struct zio_session {
    _private: [u8; 0],
}

impl zio_value {
    fn nil() -> Self {
        // SAFETY: every union field accepts the all-zero bit pattern
        // (null pointers, zero scalars, None for the optional fn pointer).
        unsafe { std::mem::zeroed() }
    }
}

impl zio_call_result {
    fn zeroed() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

impl zio_load_result {
    fn zeroed() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

// ── Result capacity (struct_size negotiation) ─────────────────────────

/// ABI 0.1 prefix of `zio_call_result`: struct_size + status + value.
const CALL_RESULT_PREFIX: usize =
    std::mem::offset_of!(zio_call_result, value) + std::mem::size_of::<zio_value>();
/// ABI 0.1 prefix of `zio_load_result`: struct_size + status.
const LOAD_RESULT_PREFIX: usize = std::mem::offset_of!(zio_load_result, module);

fn fits(capacity: usize, offset: usize, size: usize) -> bool {
    capacity >= offset + size
}

unsafe fn result_capacity<T>(out: *const T) -> Result<usize, zio_status> {
    let capacity = unsafe { std::ptr::read_unaligned(out as *const u32) } as usize;
    if capacity < std::mem::size_of::<u32>() {
        return Err(zio_status::ZIO_ERR_INVALID_ARGUMENT);
    }
    Ok(capacity)
}

unsafe fn publish_call_result(out: *mut zio_call_result, capacity: usize, local: zio_call_result) {
    let keep = capacity.min(std::mem::size_of::<zio_call_result>());
    unsafe {
        std::ptr::copy_nonoverlapping(
            &local as *const zio_call_result as *const u8,
            out as *mut u8,
            keep,
        )
    };
}

unsafe fn publish_load_result(out: *mut zio_load_result, capacity: usize, local: zio_load_result) {
    let keep = capacity.min(std::mem::size_of::<zio_load_result>());
    unsafe {
        std::ptr::copy_nonoverlapping(
            &local as *const zio_load_result as *const u8,
            out as *mut u8,
            keep,
        )
    };
}

unsafe fn prepare_call_result(out: *mut zio_call_result) -> Result<usize, zio_status> {
    let capacity = unsafe { result_capacity(out) }?;
    if capacity < CALL_RESULT_PREFIX {
        let mut refusal = zio_call_result::zeroed();
        refusal.struct_size = capacity as u32;
        refusal.status = zio_status::ZIO_ERR_INVALID_ARGUMENT;
        unsafe { publish_call_result(out, capacity, refusal) };
        return Err(zio_status::ZIO_ERR_INVALID_ARGUMENT);
    }
    Ok(capacity)
}

unsafe fn prepare_load_result(out: *mut zio_load_result) -> Result<usize, zio_status> {
    let capacity = unsafe { result_capacity(out) }?;
    if capacity < LOAD_RESULT_PREFIX {
        let mut refusal = zio_load_result::zeroed();
        refusal.struct_size = capacity as u32;
        refusal.status = zio_status::ZIO_ERR_INVALID_ARGUMENT;
        unsafe { publish_load_result(out, capacity, refusal) };
        return Err(zio_status::ZIO_ERR_INVALID_ARGUMENT);
    }
    Ok(capacity)
}

// ── Session registry ───────────────────────────────────────────────────
//
// Sessions are thread-affine (`ModuleSession` is `!Send`), so their state
// lives in the creating thread's TLS map. The process-wide map holds only
// the owner thread id, which is what a foreign-thread call reads before it
// touches any session state.

static NEXT_SESSION_ID: AtomicUsize = AtomicUsize::new(1);

struct HandleRegistry {
    next_generation: u64,
    by_generation: HashMap<u64, Arc<OpaqueHandle>>,
    by_handle: HashMap<u64, u64>,
}

impl Default for HandleRegistry {
    fn default() -> Self {
        HandleRegistry {
            next_generation: 1,
            by_generation: HashMap::new(),
            by_handle: HashMap::new(),
        }
    }
}

struct SessionState {
    id: u64,
    module: ModuleSession,
    eval: Session,
    handles: Rc<RefCell<HandleRegistry>>,
}

fn owners() -> &'static Mutex<HashMap<usize, std::thread::ThreadId>> {
    static OWNERS: LazyLock<Mutex<HashMap<usize, std::thread::ThreadId>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    &OWNERS
}

struct Sessions {
    map: HashMap<usize, SessionState>,
}

impl Drop for Sessions {
    /// An unclosed session whose owning thread exits must not leave its
    /// owner entry behind in the process-wide map.
    fn drop(&mut self) {
        if self.map.is_empty() {
            return;
        }
        let mut owners = owners().lock().unwrap();
        for id in self.map.keys() {
            owners.remove(id);
        }
    }
}

thread_local! {
    static SESSIONS: RefCell<Sessions> = RefCell::new(Sessions { map: HashMap::new() });
}

fn with_state<R>(
    session: *mut zio_session,
    f: impl FnOnce(&SessionState) -> Result<R, zio_status>,
) -> Result<R, zio_status> {
    let id = session as usize;
    if id == 0 {
        return Err(zio_status::ZIO_ERR_INVALID_ARGUMENT);
    }
    let owner = owners().lock().unwrap().get(&id).copied();
    let Some(owner) = owner else {
        return Err(zio_status::ZIO_ERR_SESSION_CLOSED);
    };
    if owner != std::thread::current().id() {
        return Err(zio_status::ZIO_ERR_THREAD);
    }
    SESSIONS.with(|cell| {
        let map = cell.borrow();
        match map.map.get(&id) {
            Some(state) => f(state),
            None => Err(zio_status::ZIO_ERR_SESSION_CLOSED),
        }
    })
}

// ── Value conversion ───────────────────────────────────────────────────

/// SAFETY: the caller guarantees `ptr` is readable for `len` bytes for the
/// duration of the call (inputs are borrowed by contract).
unsafe fn borrow_bytes<'a>(ptr: *const u8, len: usize) -> Result<&'a [u8], (zio_status, String)> {
    if len == 0 {
        return Ok(&[]);
    }
    if ptr.is_null() {
        return Err((
            zio_status::ZIO_ERR_INVALID_ARGUMENT,
            "null buffer with non-zero length".into(),
        ));
    }
    Ok(unsafe { std::slice::from_raw_parts(ptr, len) })
}

fn sign_to_i32(sign: Sign) -> i32 {
    match sign {
        Sign::Minus => -1,
        Sign::NoSign => 0,
        Sign::Plus => 1,
    }
}

fn c_to_value(
    value: &zio_value,
    session_id: u64,
    handles: &Rc<RefCell<HandleRegistry>>,
) -> Result<Value, (zio_status, String)> {
    match value.kind {
        ZIO_VALUE_NIL => Ok(Value::Nil),
        ZIO_VALUE_BOOL => Ok(Value::Boolean(unsafe { value.data.boolean })),
        ZIO_VALUE_INT64 => Ok(Value::Integer(unsafe { value.data.int64 })),
        ZIO_VALUE_DOUBLE => Ok(Value::Float(unsafe { value.data.double_ })),
        ZIO_VALUE_UTF8 => {
            let utf8 = unsafe { value.data.utf8 };
            let bytes = unsafe { borrow_bytes(utf8.ptr as *const u8, utf8.len) }?;
            match std::str::from_utf8(bytes) {
                Ok(text) => Ok(Value::String(text.to_string().into())),
                Err(_) => Err((
                    zio_status::ZIO_ERR_INVALID_ARGUMENT,
                    "UTF-8 value is not valid UTF-8".into(),
                )),
            }
        }
        ZIO_VALUE_BYTES => {
            let bytes = unsafe { value.data.bytes };
            let data = unsafe { borrow_bytes(bytes.ptr, bytes.len) }?.to_vec();
            Ok(Value::Buffer(Arc::new(ParkingMutex::new(data))))
        }
        ZIO_VALUE_BIGINT => {
            let big = unsafe { value.data.bigint };
            let magnitude = unsafe { borrow_bytes(big.magnitude, big.len) }?;
            let sign = match big.sign {
                -1 => Sign::Minus,
                0 => Sign::NoSign,
                1 => Sign::Plus,
                _ => {
                    return Err((
                        zio_status::ZIO_ERR_INVALID_ARGUMENT,
                        "bigint sign must be -1, 0 or 1".into(),
                    ));
                }
            };
            if sign == Sign::NoSign && !magnitude.is_empty() {
                return Err((
                    zio_status::ZIO_ERR_INVALID_ARGUMENT,
                    "bigint sign 0 requires an empty magnitude".into(),
                ));
            }
            let integer = if magnitude.is_empty() {
                BigInt::from(0)
            } else {
                BigInt::from_bytes_be(sign, magnitude)
            };
            Ok(Value::BigInt(Arc::new(integer)))
        }
        ZIO_VALUE_HANDLE => {
            let handle = unsafe { value.data.handle };
            handle_from_c(handle, session_id, handles)
        }
        ZIO_VALUE_CALLBACK => {
            let callback = unsafe { value.data.callback };
            Ok(callback_value(session_id, handles.clone(), callback))
        }
        other => Err((
            zio_status::ZIO_ERR_UNSUPPORTED_VALUE,
            format!("unsupported value kind {other}"),
        )),
    }
}

fn alloc_copy(bytes: &[u8]) -> Result<*mut u8, (zio_status, String)> {
    let size = bytes.len().max(1);
    let ptr = unsafe { libc::malloc(size) } as *mut u8;
    if ptr.is_null() {
        return Err((zio_status::ZIO_ERR_OUT_OF_MEMORY, "out of memory".into()));
    }
    if !bytes.is_empty() {
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len()) };
    }
    Ok(ptr)
}

fn alloc_c_str(text: &str) -> Result<*mut c_char, (zio_status, String)> {
    let bytes = text.as_bytes();
    let size = bytes.len() + 1;
    let ptr = unsafe { libc::malloc(size) } as *mut u8;
    if ptr.is_null() {
        return Err((zio_status::ZIO_ERR_OUT_OF_MEMORY, "out of memory".into()));
    }
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
        *ptr.add(bytes.len()) = 0;
    }
    Ok(ptr as *mut c_char)
}

fn value_to_c(
    value: &Value,
    session_id: u64,
    handles: &Rc<RefCell<HandleRegistry>>,
) -> Result<zio_value, (zio_status, String)> {
    let mut out = zio_value::nil();
    match value {
        Value::Nil => {}
        Value::Boolean(flag) => {
            out.kind = ZIO_VALUE_BOOL;
            out.data.boolean = *flag;
        }
        Value::Integer(integer) => {
            out.kind = ZIO_VALUE_INT64;
            out.data.int64 = *integer;
        }
        Value::Float(float) => {
            out.kind = ZIO_VALUE_DOUBLE;
            out.data.double_ = *float;
        }
        Value::String(text) => {
            out.kind = ZIO_VALUE_UTF8;
            out.data.utf8 = zio_utf8 {
                ptr: alloc_c_str(text)?,
                len: text.len(),
            };
        }
        Value::Buffer(buffer) => {
            let guard = buffer.lock();
            out.kind = ZIO_VALUE_BYTES;
            out.data.bytes = zio_bytes {
                ptr: alloc_copy(&guard)?,
                len: guard.len(),
            };
        }
        Value::BigInt(integer) => {
            let (sign, magnitude) = integer.to_bytes_be();
            out.kind = ZIO_VALUE_BIGINT;
            out.data.bigint = zio_bigint {
                sign: sign_to_i32(sign),
                magnitude: alloc_copy(&magnitude)?,
                len: magnitude.len(),
            };
        }
        Value::OpaqueHandle(handle) => {
            out.kind = ZIO_VALUE_HANDLE;
            out.data.handle = handle_to_c(handle, session_id, handles);
        }
        other => {
            return Err((
                zio_status::ZIO_ERR_UNSUPPORTED_VALUE,
                format!("unsupported Zio value kind: {}", other.value_type()),
            ));
        }
    }
    Ok(out)
}

fn handle_to_c(
    handle: &Arc<OpaqueHandle>,
    session_id: u64,
    handles: &Rc<RefCell<HandleRegistry>>,
) -> zio_handle {
    let mut registry = handles.borrow_mut();
    let generation = match registry.by_handle.get(&handle.id()) {
        Some(generation) => *generation,
        None => {
            let generation = registry.next_generation;
            registry.next_generation += 1;
            registry.by_handle.insert(handle.id(), generation);
            registry.by_generation.insert(generation, handle.clone());
            generation
        }
    };
    zio_handle {
        session: session_id,
        generation,
    }
}

fn handle_from_c(
    handle: zio_handle,
    session_id: u64,
    handles: &Rc<RefCell<HandleRegistry>>,
) -> Result<Value, (zio_status, String)> {
    if handle.session != session_id {
        return Err((
            zio_status::ZIO_ERR_STALE_HANDLE,
            "handle belongs to another session".into(),
        ));
    }
    let registry = handles.borrow();
    let Some(opaque) = registry.by_generation.get(&handle.generation) else {
        return Err((
            zio_status::ZIO_ERR_STALE_HANDLE,
            "unknown or released handle".into(),
        ));
    };
    if opaque.is_freed() {
        return Err((
            zio_status::ZIO_ERR_STALE_HANDLE,
            "handle was released".into(),
        ));
    }
    Ok(Value::OpaqueHandle(opaque.clone()))
}

/// Convert a C callback value into a Zio native function that invokes the C
/// pointer synchronously on the calling VM thread. A re-entrant session
/// call from inside it is refused by `ModuleSession`'s busy guard.
fn callback_value(
    session_id: u64,
    handles: Rc<RefCell<HandleRegistry>>,
    callback: zio_callback,
) -> Value {
    let func = callback.fn_;
    let user = callback.user;
    let native = NativeFn::new("zio-embed-host-callback", move |args, _engine| {
        let Some(func) = func else {
            return Err(EvalError::custom(
                "host-callback-failed: the callback function pointer is null",
            ));
        };
        // Borrowed views for the duration of the C call: the guarded Vec
        // data and the String contents stay put while these are alive.
        let mut guards: Vec<parking_lot::MutexGuard<'_, Vec<u8>>> = Vec::new();
        let mut magnitudes: Vec<Vec<u8>> = Vec::new();
        let mut cvalues: Vec<zio_value> = Vec::with_capacity(args.len());
        for arg in args {
            let mut value = zio_value::nil();
            match arg {
                Value::Nil => {}
                Value::Boolean(flag) => {
                    value.kind = ZIO_VALUE_BOOL;
                    value.data.boolean = *flag;
                }
                Value::Integer(integer) => {
                    value.kind = ZIO_VALUE_INT64;
                    value.data.int64 = *integer;
                }
                Value::Float(float) => {
                    value.kind = ZIO_VALUE_DOUBLE;
                    value.data.double_ = *float;
                }
                Value::String(text) => {
                    value.kind = ZIO_VALUE_UTF8;
                    value.data.utf8 = zio_utf8 {
                        ptr: text.as_ptr() as *const c_char,
                        len: text.len(),
                    };
                }
                Value::Buffer(buffer) => {
                    guards.push(buffer.lock());
                    let guard = guards.last().expect("guard just pushed");
                    value.kind = ZIO_VALUE_BYTES;
                    value.data.bytes = zio_bytes {
                        ptr: guard.as_ptr(),
                        len: guard.len(),
                    };
                }
                Value::BigInt(integer) => {
                    let (sign, magnitude) = integer.to_bytes_be();
                    magnitudes.push(magnitude);
                    let magnitude = magnitudes.last().expect("magnitude just pushed");
                    value.kind = ZIO_VALUE_BIGINT;
                    value.data.bigint = zio_bigint {
                        sign: sign_to_i32(sign),
                        magnitude: magnitude.as_ptr(),
                        len: magnitude.len(),
                    };
                }
                Value::OpaqueHandle(handle) => {
                    value.kind = ZIO_VALUE_HANDLE;
                    value.data.handle = handle_to_c(handle, session_id, &handles);
                }
                other => {
                    return Err(EvalError::custom(format!(
                        "host-callback-failed: unsupported argument kind {}",
                        other.value_type()
                    )));
                }
            }
            cvalues.push(value);
        }
        let mut out = zio_value::nil();
        let status = unsafe { func(user, cvalues.as_ptr(), cvalues.len(), &mut out) };
        if status != zio_status::ZIO_OK {
            return Err(EvalError::custom(format!(
                "host-callback-failed: status {}",
                status as u32
            )));
        }
        c_to_value(&out, session_id, &handles)
            .map_err(|(_, message)| EvalError::custom(format!("host-callback-failed: {message}")))
    });
    Value::NativeFunction(Arc::new(native))
}

impl SessionState {
    fn to_c(&self, value: &Value) -> Result<zio_value, (zio_status, String)> {
        value_to_c(value, self.id, &self.handles)
    }
}

// ── Error classification ───────────────────────────────────────────────

fn classify(err: &EvalError) -> String {
    match err {
        EvalError::Custom(message, _) => {
            for known in [
                "module-session-busy",
                "module-session-closed",
                "module-session-unloaded",
            ] {
                if message.starts_with(known) {
                    return known.to_string();
                }
            }
            if message.contains("does not declare") {
                return "export-not-found".into();
            }
            if message.starts_with("artifact declares no module") {
                return "module-not-found".into();
            }
            if message.starts_with("artifact is not UTF-8") || message.starts_with("deserialize:") {
                return "load-error".into();
            }
            if message.starts_with("execution stopped: step ceiling")
                || message.starts_with("step limit exhausted")
            {
                return "fuel-exhausted".into();
            }
            if message.starts_with("execution stopped: call depth") {
                return "depth-exhausted".into();
            }
            if message.starts_with("host-callback-failed") {
                return "host-callback-failed".into();
            }
            "error".into()
        }
        EvalError::CapabilityDenied { .. } => "capability-denied".into(),
        EvalError::TimedOut { .. } => "timed-out".into(),
        EvalError::Cancelled { .. } => "cancelled".into(),
        EvalError::TypeError { .. } | EvalError::TypeCheck { .. } => "type-error".into(),
        EvalError::SymbolNotFound(..)
        | EvalError::UndefinedFunction(..)
        | EvalError::FunctionHint(..)
        | EvalError::HeadValueHint(..)
        | EvalError::SpecialFormHint(..)
        | EvalError::GenericFunctionNotFound(..) => "symbol-not-found".into(),
        EvalError::WrongArgCount { .. }
        | EvalError::WrongArgCountMin { .. }
        | EvalError::WrongArgCountRange { .. }
        | EvalError::MissingRequiredArg { .. } => "wrong-arg-count".into(),
        EvalError::DivisionByZero { .. } => "division-by-zero".into(),
        EvalError::Condition { .. } => "uncaught-condition".into(),
        EvalError::LoadError(..) => "load-error".into(),
        EvalError::Cffi { kind, .. } => format!("cffi-{kind}"),
        _ => "error".into(),
    }
}

fn status_for_class(class: &str) -> zio_status {
    match class {
        "module-session-busy" => zio_status::ZIO_ERR_BUSY,
        "module-session-closed" => zio_status::ZIO_ERR_SESSION_CLOSED,
        "module-session-unloaded" | "module-not-found" => zio_status::ZIO_ERR_NOT_LOADED,
        "export-not-found" => zio_status::ZIO_ERR_EXPORT_NOT_FOUND,
        "capability-denied" => zio_status::ZIO_ERR_CAPABILITY_DENIED,
        "fuel-exhausted" | "timed-out" | "depth-exhausted" | "cancelled" => {
            zio_status::ZIO_ERR_BUDGET
        }
        "load-error" => zio_status::ZIO_ERR_LOAD_FAILED,
        _ => zio_status::ZIO_ERR_CALL_FAILED,
    }
}

fn error_parts(err: &EvalError) -> (String, String, Option<String>) {
    let class = classify(err);
    let message = err.to_string();
    let source = err
        .span_context()
        .span
        .map(|span| format!("line {}, col {}", span.line, span.col));
    (class, message, source)
}

fn dup_c_str(text: &str) -> *mut c_char {
    alloc_c_str(text).unwrap_or(std::ptr::null_mut())
}

fn free_c_str(ptr: *mut c_char) {
    if !ptr.is_null() {
        unsafe { libc::free(ptr as *mut c_void) };
    }
}

// ── Result filling ─────────────────────────────────────────────────────

/// Write the three error fields of a call result only when they fit the
/// caller's declared capacity.
unsafe fn fill_call_error(local: &mut zio_call_result, capacity: usize, err: &EvalError) {
    let (class, message, source) = error_parts(err);
    if fits(
        capacity,
        std::mem::offset_of!(zio_call_result, error_class),
        std::mem::size_of::<*mut c_char>(),
    ) {
        local.error_class = dup_c_str(&class);
    }
    if fits(
        capacity,
        std::mem::offset_of!(zio_call_result, error_message),
        std::mem::size_of::<*mut c_char>(),
    ) {
        local.error_message = dup_c_str(&message);
    }
    if fits(
        capacity,
        std::mem::offset_of!(zio_call_result, error_source),
        std::mem::size_of::<*mut c_char>(),
    ) {
        local.error_source = source
            .map(|text| dup_c_str(&text))
            .unwrap_or(std::ptr::null_mut());
    }
}

unsafe fn fill_call_result(
    state: &SessionState,
    run: RunResult,
    out: *mut zio_call_result,
    capacity: usize,
) {
    let mut local = zio_call_result::zeroed();
    local.struct_size = capacity as u32;
    local.fuel_spent = run.fuel_spent;
    if let Some(err) = run.error.as_ref() {
        local.status = status_for_class(&classify(err));
        unsafe { fill_call_error(&mut local, capacity, err) };
    } else {
        match run.value {
            Some(value) => match state.to_c(&value) {
                Ok(converted) => {
                    local.value = converted;
                    local.status = zio_status::ZIO_OK;
                }
                Err((status, message)) => {
                    local.status = status;
                    if fits(
                        capacity,
                        std::mem::offset_of!(zio_call_result, error_class),
                        std::mem::size_of::<*mut c_char>(),
                    ) {
                        local.error_class = dup_c_str("unsupported-value");
                    }
                    if fits(
                        capacity,
                        std::mem::offset_of!(zio_call_result, error_message),
                        std::mem::size_of::<*mut c_char>(),
                    ) {
                        local.error_message = dup_c_str(&message);
                    }
                }
            },
            None => {
                local.status = zio_status::ZIO_ERR_CALL_FAILED;
                if fits(
                    capacity,
                    std::mem::offset_of!(zio_call_result, error_class),
                    std::mem::size_of::<*mut c_char>(),
                ) {
                    local.error_class = dup_c_str("error");
                }
                if fits(
                    capacity,
                    std::mem::offset_of!(zio_call_result, error_message),
                    std::mem::size_of::<*mut c_char>(),
                ) {
                    local.error_message = dup_c_str("the operation produced no value");
                }
            }
        }
    }
    unsafe { publish_call_result(out, capacity, local) };
}

unsafe fn set_status(out: *mut zio_call_result, capacity: usize, status: zio_status) {
    let mut local = zio_call_result::zeroed();
    local.struct_size = capacity as u32;
    local.status = status;
    if fits(
        capacity,
        std::mem::offset_of!(zio_call_result, error_class),
        std::mem::size_of::<*mut c_char>(),
    ) {
        local.error_class = dup_c_str(&format!("status-{}", status as u32));
    }
    unsafe { publish_call_result(out, capacity, local) };
}

unsafe fn set_load_status(out: *mut zio_load_result, capacity: usize, status: zio_status) {
    let mut local = zio_load_result::zeroed();
    local.struct_size = capacity as u32;
    local.status = status;
    unsafe { publish_load_result(out, capacity, local) };
}

// ── Options ────────────────────────────────────────────────────────────

unsafe fn read_field<T: Copy>(base: *const u8, offset: usize) -> Option<T> {
    let struct_size = unsafe { std::ptr::read_unaligned(base as *const u32) } as usize;
    if struct_size >= offset + std::mem::size_of::<T>() {
        Some(unsafe { std::ptr::read_unaligned(base.add(offset) as *const T) })
    } else {
        None
    }
}

fn read_options(
    options: *const zio_session_options,
) -> Result<(CapabilitySet, SessionDefaults), zio_status> {
    if options.is_null() {
        // The documented NULL options mean a zero-grant, default-budget
        // session.
        return Ok((CapabilitySet::empty(), SessionDefaults::default()));
    }
    let base = options as *const u8;
    let struct_size = unsafe { read_field::<u32>(base, 0) }.unwrap_or(0);
    if struct_size < 16 {
        return Err(zio_status::ZIO_ERR_INVALID_ARGUMENT);
    }
    let abi_major = unsafe { read_field::<u32>(base, 4) }.unwrap_or(0);
    let abi_minor = unsafe { read_field::<u32>(base, 8) }.unwrap_or(0);
    let reserved = unsafe { read_field::<u32>(base, 12) }.unwrap_or(0);
    if abi_major != ZIO_EMBED_ABI_MAJOR || abi_minor > ZIO_EMBED_ABI_MINOR {
        return Err(zio_status::ZIO_ERR_ABI_MISMATCH);
    }
    if reserved != 0 {
        return Err(zio_status::ZIO_ERR_INVALID_ARGUMENT);
    }
    let capabilities = unsafe { read_field::<u64>(base, 16) }.unwrap_or(0);
    let fuel = unsafe { read_field::<u64>(base, 24) }.unwrap_or(0);
    let max_duration_ms = unsafe { read_field::<u64>(base, 32) }.unwrap_or(0);
    let max_depth = unsafe { read_field::<u64>(base, 40) }.unwrap_or(0);
    let max_output_bytes = unsafe { read_field::<u64>(base, 48) }.unwrap_or(0);

    if capabilities & !KNOWN_CAPABILITIES != 0 {
        return Err(zio_status::ZIO_ERR_INVALID_ARGUMENT);
    }
    let granted = CapabilitySet::from_bits(
        Capability::ALL
            .iter()
            .copied()
            .filter(|cap| capabilities & (1u64 << (*cap as u64)) != 0),
    );
    let defaults = SessionDefaults::with_budgets(Budgets {
        fuel: (fuel > 0).then_some(fuel),
        max_duration: (max_duration_ms > 0).then(|| Duration::from_millis(max_duration_ms)),
        max_output_bytes: (max_output_bytes > 0).then_some(max_output_bytes as usize),
        depth: (max_depth > 0).then_some(max_depth),
    });
    Ok((granted, defaults))
}

fn open_session(options: *const zio_session_options) -> Result<*mut zio_session, zio_status> {
    let (capabilities, defaults) = read_options(options)?;
    let module = ModuleSession::new(capabilities.clone(), defaults.clone())
        .map_err(|_| zio_status::ZIO_ERR_INTERNAL)?;
    let eval = Session::new(capabilities, defaults);
    let id = NEXT_SESSION_ID.fetch_add(1, Ordering::Relaxed);
    owners()
        .lock()
        .unwrap()
        .insert(id, std::thread::current().id());
    SESSIONS.with(|cell| {
        cell.borrow_mut().map.insert(
            id,
            SessionState {
                id: id as u64,
                module,
                eval,
                handles: Rc::new(RefCell::new(HandleRegistry::default())),
            },
        );
    });
    Ok(id as *mut zio_session)
}

// ── FFI entry points ───────────────────────────────────────────────────

#[unsafe(no_mangle)]
pub extern "C" fn zio_embed_abi_version() -> u32 {
    catch_unwind(|| (ZIO_EMBED_ABI_MAJOR << 16) | ZIO_EMBED_ABI_MINOR).unwrap_or_default()
}

#[unsafe(no_mangle)]
pub extern "C" fn zio_session_open(
    options: *const zio_session_options,
    out_session: *mut *mut zio_session,
) -> zio_status {
    if out_session.is_null() {
        return zio_status::ZIO_ERR_INVALID_ARGUMENT;
    }
    unsafe { *out_session = std::ptr::null_mut() };
    match catch_unwind(AssertUnwindSafe(|| open_session(options))) {
        Ok(Ok(session)) => {
            unsafe { *out_session = session };
            zio_status::ZIO_OK
        }
        Ok(Err(status)) => status,
        Err(_) => zio_status::ZIO_ERR_PANIC,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn zio_session_close(session: *mut zio_session) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let id = session as usize;
        if id == 0 {
            return;
        }
        let owner = owners().lock().unwrap().get(&id).copied();
        let Some(owner) = owner else {
            return; // already closed
        };
        if owner != std::thread::current().id() {
            // A foreign-thread close cannot drop a thread-affine context;
            // the state is released when the owning thread exits.
            return;
        }
        owners().lock().unwrap().remove(&id);
        SESSIONS.with(|cell| {
            cell.borrow_mut().map.remove(&id);
        });
    }));
}

fn read_c_string(ptr: *const c_char) -> Result<String, zio_status> {
    if ptr.is_null() {
        return Err(zio_status::ZIO_ERR_INVALID_ARGUMENT);
    }
    match unsafe { CStr::from_ptr(ptr) }.to_str() {
        Ok(text) => Ok(text.to_string()),
        Err(_) => Err(zio_status::ZIO_ERR_INVALID_ARGUMENT),
    }
}

fn dup_exports(names: &[String]) -> (*mut *mut c_char, usize) {
    if names.is_empty() {
        return (std::ptr::null_mut(), 0);
    }
    let bytes = names.len() * std::mem::size_of::<*mut c_char>();
    let array = unsafe { libc::malloc(bytes) } as *mut *mut c_char;
    if array.is_null() {
        return (std::ptr::null_mut(), 0);
    }
    for (index, name) in names.iter().enumerate() {
        unsafe { *array.add(index) = dup_c_str(name) };
    }
    (array, names.len())
}

fn load_impl(
    session: *mut zio_session,
    zioc: *const u8,
    len: usize,
    module: *const c_char,
    out: *mut zio_load_result,
) -> zio_status {
    if out.is_null() {
        return zio_status::ZIO_ERR_INVALID_ARGUMENT;
    }
    let capacity = match unsafe { prepare_load_result(out) } {
        Ok(capacity) => capacity,
        Err(status) => return status,
    };
    if len > 0 && zioc.is_null() {
        unsafe { set_load_status(out, capacity, zio_status::ZIO_ERR_INVALID_ARGUMENT) };
        return zio_status::ZIO_ERR_INVALID_ARGUMENT;
    }
    let module = match read_c_string(module) {
        Ok(module) => module,
        Err(status) => {
            unsafe { set_load_status(out, capacity, status) };
            return status;
        }
    };
    let artifact: &[u8] = if len == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(zioc, len) }
    };
    let result = with_state(session, |state| {
        let loaded = state.module.load(artifact, &module);
        let mut local = zio_load_result::zeroed();
        local.struct_size = capacity as u32;
        local.fuel_spent = loaded.fuel_spent;
        match loaded.error {
            Some(err) => {
                local.status = zio_status::ZIO_ERR_LOAD_FAILED;
                let (class, message, source) = error_parts(&err);
                if fits(
                    capacity,
                    std::mem::offset_of!(zio_load_result, error_class),
                    std::mem::size_of::<*mut c_char>(),
                ) {
                    local.error_class = dup_c_str(&class);
                }
                if fits(
                    capacity,
                    std::mem::offset_of!(zio_load_result, error_message),
                    std::mem::size_of::<*mut c_char>(),
                ) {
                    local.error_message = dup_c_str(&message);
                }
                if fits(
                    capacity,
                    std::mem::offset_of!(zio_load_result, error_source),
                    std::mem::size_of::<*mut c_char>(),
                ) {
                    local.error_source = source
                        .map(|text| dup_c_str(&text))
                        .unwrap_or(std::ptr::null_mut());
                }
            }
            None => {
                local.status = zio_status::ZIO_OK;
                if fits(
                    capacity,
                    std::mem::offset_of!(zio_load_result, module),
                    std::mem::size_of::<*mut c_char>(),
                ) {
                    local.module = dup_c_str(loaded.module.as_deref().unwrap_or(""));
                }
                if fits(
                    capacity,
                    std::mem::offset_of!(zio_load_result, exports),
                    std::mem::size_of::<*mut *mut c_char>(),
                ) && fits(
                    capacity,
                    std::mem::offset_of!(zio_load_result, export_count),
                    std::mem::size_of::<usize>(),
                ) {
                    let (exports, count) = dup_exports(&loaded.exports);
                    local.exports = exports;
                    local.export_count = count;
                }
            }
        }
        unsafe { publish_load_result(out, capacity, local) };
        Ok(unsafe { (*out).status })
    });
    match result {
        Ok(status) => status,
        Err(status) => {
            unsafe { set_load_status(out, capacity, status) };
            status
        }
    }
}

fn call_impl(
    session: *mut zio_session,
    module: *const c_char,
    export_name: *const c_char,
    args: *const zio_value,
    argc: usize,
    out: *mut zio_call_result,
) -> zio_status {
    if out.is_null() {
        return zio_status::ZIO_ERR_INVALID_ARGUMENT;
    }
    let capacity = match unsafe { prepare_call_result(out) } {
        Ok(capacity) => capacity,
        Err(status) => return status,
    };
    if argc > 0 && args.is_null() {
        unsafe { set_status(out, capacity, zio_status::ZIO_ERR_INVALID_ARGUMENT) };
        return zio_status::ZIO_ERR_INVALID_ARGUMENT;
    }
    let module = match read_c_string(module) {
        Ok(module) => module,
        Err(status) => {
            unsafe { set_status(out, capacity, status) };
            return status;
        }
    };
    let export_name = match read_c_string(export_name) {
        Ok(name) => name,
        Err(status) => {
            unsafe { set_status(out, capacity, status) };
            return status;
        }
    };
    let borrowed: Vec<zio_value> = if argc == 0 {
        Vec::new()
    } else {
        unsafe { std::slice::from_raw_parts(args, argc) }.to_vec()
    };
    let result = with_state(session, |state| {
        let mut values = Vec::with_capacity(borrowed.len());
        for value in &borrowed {
            match c_to_value(value, state.id, &state.handles) {
                Ok(value) => values.push(value),
                Err((status, message)) => {
                    let mut local = zio_call_result::zeroed();
                    local.struct_size = capacity as u32;
                    local.status = status;
                    if fits(
                        capacity,
                        std::mem::offset_of!(zio_call_result, error_class),
                        std::mem::size_of::<*mut c_char>(),
                    ) {
                        local.error_class = dup_c_str("invalid-argument");
                    }
                    if fits(
                        capacity,
                        std::mem::offset_of!(zio_call_result, error_message),
                        std::mem::size_of::<*mut c_char>(),
                    ) {
                        local.error_message = dup_c_str(&message);
                    }
                    unsafe { publish_call_result(out, capacity, local) };
                    return Ok(status);
                }
            }
        }
        let run = state.module.call(&module, &export_name, values);
        unsafe { fill_call_result(state, run, out, capacity) };
        Ok(unsafe { (*out).status })
    });
    match result {
        Ok(status) => status,
        Err(status) => {
            unsafe { set_status(out, capacity, status) };
            status
        }
    }
}

fn eval_impl(
    session: *mut zio_session,
    source: *const c_char,
    out: *mut zio_call_result,
) -> zio_status {
    if out.is_null() {
        return zio_status::ZIO_ERR_INVALID_ARGUMENT;
    }
    let capacity = match unsafe { prepare_call_result(out) } {
        Ok(capacity) => capacity,
        Err(status) => return status,
    };
    let source = match read_c_string(source) {
        Ok(source) => source,
        Err(status) => {
            unsafe { set_status(out, capacity, status) };
            return status;
        }
    };
    let result = with_state(session, |state| {
        let run = state.eval.eval("<embed>", &source);
        unsafe { fill_call_result(state, run, out, capacity) };
        Ok(unsafe { (*out).status })
    });
    match result {
        Ok(status) => status,
        Err(status) => {
            unsafe { set_status(out, capacity, status) };
            status
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn zio_session_load(
    session: *mut zio_session,
    zioc: *const u8,
    len: usize,
    module: *const c_char,
    out_result: *mut zio_load_result,
) -> zio_status {
    match catch_unwind(AssertUnwindSafe(|| {
        load_impl(session, zioc, len, module, out_result)
    })) {
        Ok(status) => status,
        Err(_) => {
            if !out_result.is_null() {
                if let Ok(capacity) = unsafe { result_capacity(out_result) } {
                    unsafe { set_load_status(out_result, capacity, zio_status::ZIO_ERR_PANIC) };
                }
            }
            zio_status::ZIO_ERR_PANIC
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn zio_session_call(
    session: *mut zio_session,
    module: *const c_char,
    export_name: *const c_char,
    args: *const zio_value,
    argc: usize,
    out_result: *mut zio_call_result,
) -> zio_status {
    match catch_unwind(AssertUnwindSafe(|| {
        call_impl(session, module, export_name, args, argc, out_result)
    })) {
        Ok(status) => status,
        Err(_) => {
            if !out_result.is_null() {
                if let Ok(capacity) = unsafe { result_capacity(out_result) } {
                    unsafe { set_status(out_result, capacity, zio_status::ZIO_ERR_PANIC) };
                }
            }
            zio_status::ZIO_ERR_PANIC
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn zio_session_eval(
    session: *mut zio_session,
    source: *const c_char,
    out_result: *mut zio_call_result,
) -> zio_status {
    match catch_unwind(AssertUnwindSafe(|| eval_impl(session, source, out_result))) {
        Ok(status) => status,
        Err(_) => {
            if !out_result.is_null() {
                if let Ok(capacity) = unsafe { result_capacity(out_result) } {
                    unsafe { set_status(out_result, capacity, zio_status::ZIO_ERR_PANIC) };
                }
            }
            zio_status::ZIO_ERR_PANIC
        }
    }
}

fn free_value(value: &mut zio_value) {
    unsafe {
        match value.kind {
            ZIO_VALUE_UTF8 => {
                let utf8 = value.data.utf8;
                if !utf8.ptr.is_null() {
                    libc::free(utf8.ptr as *mut c_void);
                }
            }
            ZIO_VALUE_BYTES => {
                let bytes = value.data.bytes;
                if !bytes.ptr.is_null() {
                    libc::free(bytes.ptr as *mut c_void);
                }
            }
            ZIO_VALUE_BIGINT => {
                let big = value.data.bigint;
                if !big.magnitude.is_null() {
                    libc::free(big.magnitude as *mut c_void);
                }
            }
            _ => {}
        }
    }
    *value = zio_value::nil();
}

unsafe fn free_call_result(result: *mut zio_call_result) {
    let capacity = match unsafe { result_capacity(result) } {
        Ok(capacity) => capacity,
        Err(_) => return,
    };
    if fits(
        capacity,
        std::mem::offset_of!(zio_call_result, value),
        std::mem::size_of::<zio_value>(),
    ) {
        unsafe { free_value(&mut (*result).value) };
    }
    if fits(
        capacity,
        std::mem::offset_of!(zio_call_result, error_class),
        std::mem::size_of::<*mut c_char>(),
    ) {
        unsafe { free_c_str((*result).error_class) };
    }
    if fits(
        capacity,
        std::mem::offset_of!(zio_call_result, error_message),
        std::mem::size_of::<*mut c_char>(),
    ) {
        unsafe { free_c_str((*result).error_message) };
    }
    if fits(
        capacity,
        std::mem::offset_of!(zio_call_result, error_source),
        std::mem::size_of::<*mut c_char>(),
    ) {
        unsafe { free_c_str((*result).error_source) };
    }
    let keep = capacity.min(std::mem::size_of::<zio_call_result>());
    unsafe { std::ptr::write_bytes(result as *mut u8, 0, keep) };
}

unsafe fn free_load_result(result: *mut zio_load_result) {
    let capacity = match unsafe { result_capacity(result) } {
        Ok(capacity) => capacity,
        Err(_) => return,
    };
    if fits(
        capacity,
        std::mem::offset_of!(zio_load_result, module),
        std::mem::size_of::<*mut c_char>(),
    ) {
        unsafe { free_c_str((*result).module) };
    }
    if fits(
        capacity,
        std::mem::offset_of!(zio_load_result, exports),
        std::mem::size_of::<*mut *mut c_char>(),
    ) && fits(
        capacity,
        std::mem::offset_of!(zio_load_result, export_count),
        std::mem::size_of::<usize>(),
    ) {
        unsafe {
            if !(*result).exports.is_null() {
                for index in 0..(*result).export_count {
                    free_c_str(*(*result).exports.add(index));
                }
                libc::free((*result).exports as *mut c_void);
            }
        }
    }
    if fits(
        capacity,
        std::mem::offset_of!(zio_load_result, error_class),
        std::mem::size_of::<*mut c_char>(),
    ) {
        unsafe { free_c_str((*result).error_class) };
    }
    if fits(
        capacity,
        std::mem::offset_of!(zio_load_result, error_message),
        std::mem::size_of::<*mut c_char>(),
    ) {
        unsafe { free_c_str((*result).error_message) };
    }
    if fits(
        capacity,
        std::mem::offset_of!(zio_load_result, error_source),
        std::mem::size_of::<*mut c_char>(),
    ) {
        unsafe { free_c_str((*result).error_source) };
    }
    let keep = capacity.min(std::mem::size_of::<zio_load_result>());
    unsafe { std::ptr::write_bytes(result as *mut u8, 0, keep) };
}

#[unsafe(no_mangle)]
pub extern "C" fn zio_result_free(result: *mut zio_call_result) {
    if result.is_null() {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| unsafe { free_call_result(result) }));
}

#[unsafe(no_mangle)]
pub extern "C" fn zio_load_result_free(result: *mut zio_load_result) {
    if result.is_null() {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| unsafe { free_load_result(result) }));
}

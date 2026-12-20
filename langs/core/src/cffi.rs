//! CFFI Tier1 — the first contract layer of the C ABI face (ADR-082).
//!
//! Direction is host-side only: Zio calls a C library through a bridge
//! generated at build time. The manifest is the declaration and therefore
//! the contract; this module validates it, renders an auditable bridge
//! (C header + Rust `extern "C"` block + a human-readable summary), maps
//! the frozen Tier1 value set, and owns the two runtime obligations:
//!
//! * C-allocated opaque handles are **not** GC-freed. Dropping a
//!   [`Value::OpaqueHandle`] never releases the C object; release is the
//!   explicit [`free_handle`] primitive. Use-after-free and double-free
//!   are typed [`EvalError::Cffi`] rejections.
//! * Installation is capability-gated and fail-closed: a manifest whose
//!   bindings declare a capability the session was not granted installs
//!   nothing and returns [`EvalError::CapabilityDenied`], the same shape
//!   the `host/` face uses.
//!
//! The C callback face is a host-callback boundary: [`invoke_c_callback`]
//! opens [`Boundary::CCallback`] around the Zio call, so a continuation
//! captured inside the callback and re-entered after it returns is the
//! ADR-079 §9.3 `{:type :continuation-barrier :boundary :c-callback}`
//! rejection. Tier1 forbids cross-thread callbacks (typed rejection).

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::{CString, c_void};
use std::fmt::Write as _;
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

// ADR-076/077: espidf (riscv32imc) has no AtomicU64 in std.
#[cfg(target_os = "espidf")]
use portable_atomic::AtomicU64;
#[cfg(not(target_os = "espidf"))]
use std::sync::atomic::AtomicU64;
use std::thread::ThreadId;

use crate::barrier::{self, Boundary};
use crate::context::EvalEngine;
use crate::env::Env;
use crate::error::EvalError;
use crate::gc::Gc;
use crate::harness::{Capability, CapabilitySet};
use crate::value::{NativeFn, Value};

/// Endianness the generated bridge declares. Tier1 carries raw bytes
/// with an explicit order rather than silently assuming one.
pub const BYTE_ORDER: &str = if cfg!(target_endian = "little") {
    "little"
} else {
    "big"
};

/// Floating-point representation the bridge declares (ADR-082 §8 value
/// mapping: precision is declared, not inferred).
pub const FLOAT_FORMAT: &str = "IEEE-754 binary32/binary64";

/// The Tier1 scalar/string/buffer/handle vocabulary (ADR-082 decision 3).
///
/// `OpaqueHandle` carries the declared handle kind (the C object's
/// contract name). `Void` is return-only.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CffiType {
    I8,
    I16,
    I32,
    I64,
    U8,
    U16,
    U32,
    U64,
    F32,
    F64,
    /// A NUL-terminated UTF-8 string.
    CString,
    /// `pointer + length` bytes; no NUL terminator.
    ByteBuffer,
    /// An opaque C allocation of the named kind.
    OpaqueHandle(String),
    /// Return-only.
    Void,
}

impl CffiType {
    /// Parse one declared type. Tier1 accepts exactly the frozen set;
    /// struct/union/VLA/function-pointer/bitfield and undeclared names
    /// are typed rejections that point at a wrapper package (ADR-082
    /// decision 3).
    pub fn parse(declared: &str) -> Result<Self, EvalError> {
        let text = declared.trim();
        let normalized = text.to_ascii_lowercase().replace(' ', "");
        match normalized.as_str() {
            "i8" | "int8" | "int8_t" => Ok(CffiType::I8),
            "i16" | "int16" | "int16_t" => Ok(CffiType::I16),
            "i32" | "int32" | "int32_t" => Ok(CffiType::I32),
            "i64" | "int64" | "int64_t" => Ok(CffiType::I64),
            "u8" | "uint8" | "uint8_t" => Ok(CffiType::U8),
            "u16" | "uint16" | "uint16_t" => Ok(CffiType::U16),
            "u32" | "uint32" | "uint32_t" => Ok(CffiType::U32),
            "u64" | "uint64" | "uint64_t" => Ok(CffiType::U64),
            "f32" | "float" => Ok(CffiType::F32),
            "f64" | "double" => Ok(CffiType::F64),
            "cstring" | "c-string" | "string" | "char*" | "constchar*" => Ok(CffiType::CString),
            "bytebuffer" | "byte-buffer" | "bytes" | "buffer" | "uint8_t*" | "constuint8_t*" => {
                Ok(CffiType::ByteBuffer)
            }
            "void" => Ok(CffiType::Void),
            _ => {
                let kind = if let Some(rest) = normalized.strip_prefix("opaque-handle") {
                    Some(rest)
                } else if let Some(rest) = normalized.strip_prefix("handle") {
                    Some(rest)
                } else {
                    normalized.strip_prefix("opaque")
                };
                if let Some(kind) = kind {
                    let kind = kind
                        .trim_start_matches(['(', ':', '<', '_'])
                        .trim_end_matches([')', '>', '_']);
                    if !kind.is_empty() {
                        return Ok(CffiType::OpaqueHandle(kind.to_string()));
                    }
                }
                Err(type_rejection(text))
            }
        }
    }

    /// The C spelling used by the generated header. Buffers add a
    /// companion `size_t <name>_len`; handles render as `void*` with
    /// the kind in an adjacent comment.
    pub fn c_type(&self) -> String {
        match self {
            CffiType::I8 => "int8_t".into(),
            CffiType::I16 => "int16_t".into(),
            CffiType::I32 => "int32_t".into(),
            CffiType::I64 => "int64_t".into(),
            CffiType::U8 => "uint8_t".into(),
            CffiType::U16 => "uint16_t".into(),
            CffiType::U32 => "uint32_t".into(),
            CffiType::U64 => "uint64_t".into(),
            CffiType::F32 => "float".into(),
            CffiType::F64 => "double".into(),
            CffiType::CString => "const char*".into(),
            CffiType::ByteBuffer => "const uint8_t*".into(),
            CffiType::OpaqueHandle(_) => "void*".into(),
            CffiType::Void => "void".into(),
        }
    }

    /// The Rust spelling used by the generated `extern "C"` block.
    pub fn rust_type(&self) -> &'static str {
        match self {
            CffiType::I8 => "i8",
            CffiType::I16 => "i16",
            CffiType::I32 => "i32",
            CffiType::I64 => "i64",
            CffiType::U8 => "u8",
            CffiType::U16 => "u16",
            CffiType::U32 => "u32",
            CffiType::U64 => "u64",
            CffiType::F32 => "f32",
            CffiType::F64 => "f64",
            CffiType::CString => "*const std::os::raw::c_char",
            CffiType::ByteBuffer => "*const u8",
            CffiType::OpaqueHandle(_) => "*mut std::ffi::c_void",
            CffiType::Void => "()",
        }
    }

    /// The audit label (`i32`, `cstring`, `opaque-handle(db)`, …).
    pub fn label(&self) -> String {
        match self {
            CffiType::I8 => "i8".into(),
            CffiType::I16 => "i16".into(),
            CffiType::I32 => "i32".into(),
            CffiType::I64 => "i64".into(),
            CffiType::U8 => "u8".into(),
            CffiType::U16 => "u16".into(),
            CffiType::U32 => "u32".into(),
            CffiType::U64 => "u64".into(),
            CffiType::F32 => "f32".into(),
            CffiType::F64 => "f64".into(),
            CffiType::CString => "cstring".into(),
            CffiType::ByteBuffer => "bytebuffer".into(),
            CffiType::OpaqueHandle(kind) => format!("opaque-handle({kind})"),
            CffiType::Void => "void".into(),
        }
    }

    pub fn is_buffer(&self) -> bool {
        matches!(self, CffiType::ByteBuffer)
    }

    pub fn is_handle(&self) -> bool {
        matches!(self, CffiType::OpaqueHandle(_))
    }

    /// Map one Zio value into the declared C representation. The
    /// conversion is exact for the declared width; an out-of-range
    /// integer, an interior NUL, or a freed handle is a typed rejection.
    pub fn from_zio(&self, value: &Value) -> Result<CValue, EvalError> {
        match self {
            CffiType::I8 => integer(value, "i8").and_then(|n| {
                i8::try_from(n)
                    .map(CValue::I8)
                    .map_err(|_| range_error("i8", n))
            }),
            CffiType::I16 => integer(value, "i16").and_then(|n| {
                i16::try_from(n)
                    .map(CValue::I16)
                    .map_err(|_| range_error("i16", n))
            }),
            CffiType::I32 => integer(value, "i32").and_then(|n| {
                i32::try_from(n)
                    .map(CValue::I32)
                    .map_err(|_| range_error("i32", n))
            }),
            CffiType::I64 => integer(value, "i64").map(CValue::I64),
            CffiType::U8 => integer(value, "u8").and_then(|n| {
                u8::try_from(n)
                    .map(CValue::U8)
                    .map_err(|_| range_error("u8", n))
            }),
            CffiType::U16 => integer(value, "u16").and_then(|n| {
                u16::try_from(n)
                    .map(CValue::U16)
                    .map_err(|_| range_error("u16", n))
            }),
            CffiType::U32 => integer(value, "u32").and_then(|n| {
                u32::try_from(n)
                    .map(CValue::U32)
                    .map_err(|_| range_error("u32", n))
            }),
            CffiType::U64 => integer(value, "u64").and_then(|n| {
                u64::try_from(n)
                    .map(CValue::U64)
                    .map_err(|_| range_error("u64", n))
            }),
            CffiType::F32 => match value {
                Value::Float(f) => Ok(CValue::F32(*f as f32)),
                other => Err(mismatch("f32", other)),
            },
            CffiType::F64 => match value {
                Value::Float(f) => Ok(CValue::F64(*f)),
                other => Err(mismatch("f64", other)),
            },
            CffiType::CString => match value {
                Value::String(text) if text.contains('\0') => Err(EvalError::cffi(
                    "type",
                    "cstring value contains an interior NUL byte; C strings are NUL-terminated",
                )),
                Value::String(text) => Ok(CValue::CString((text.clone()).to_string())),
                other => Err(mismatch("cstring", other)),
            },
            CffiType::ByteBuffer => match value {
                Value::Buffer(bytes) => Ok(CValue::ByteBuffer(bytes.lock().clone())),
                other => Err(mismatch("bytebuffer", other)),
            },
            CffiType::OpaqueHandle(kind) => match value {
                Value::OpaqueHandle(handle) => {
                    if handle.kind() != kind {
                        return Err(EvalError::cffi(
                            "type",
                            format!(
                                "opaque handle kind mismatch: declared {kind}, got {}",
                                handle.kind()
                            ),
                        ));
                    }
                    handle.ensure_live()?;
                    Ok(CValue::Handle(handle.clone()))
                }
                other => Err(mismatch(&format!("opaque-handle({kind})"), other)),
            },
            CffiType::Void => Err(EvalError::cffi(
                "type",
                "void is a return type in CFFI Tier1; it cannot carry a value",
            )),
        }
    }

    /// Map one C representation back into a Zio value (round-trip half).
    pub fn to_zio(&self, value: CValue) -> Result<Value, EvalError> {
        match (self, value) {
            (CffiType::I8, CValue::I8(n)) => Ok(Value::Integer(n as i64)),
            (CffiType::I16, CValue::I16(n)) => Ok(Value::Integer(n as i64)),
            (CffiType::I32, CValue::I32(n)) => Ok(Value::Integer(n as i64)),
            (CffiType::I64, CValue::I64(n)) => Ok(Value::Integer(n)),
            (CffiType::U8, CValue::U8(n)) => Ok(Value::Integer(n as i64)),
            (CffiType::U16, CValue::U16(n)) => Ok(Value::Integer(n as i64)),
            (CffiType::U32, CValue::U32(n)) => Ok(Value::Integer(n as i64)),
            (CffiType::U64, CValue::U64(n)) => i64::try_from(n)
                .map(Value::Integer)
                .map_err(|_| range_error("u64", n as i64)),
            (CffiType::F32, CValue::F32(n)) => Ok(Value::Float(n as f64)),
            (CffiType::F64, CValue::F64(n)) => Ok(Value::Float(n)),
            (CffiType::CString, CValue::CString(text)) if text.contains('\0') => Err(
                EvalError::cffi("type", "cstring value contains an interior NUL byte"),
            ),
            (CffiType::CString, CValue::CString(text)) => Ok(Value::String((text).into())),
            (CffiType::ByteBuffer, CValue::ByteBuffer(bytes)) => {
                Ok(Value::Buffer(Arc::new(parking_lot::Mutex::new(bytes))))
            }
            (CffiType::OpaqueHandle(kind), CValue::Handle(handle)) => {
                if handle.kind() != kind {
                    return Err(EvalError::cffi(
                        "type",
                        format!(
                            "opaque handle kind mismatch: declared {kind}, got {}",
                            handle.kind()
                        ),
                    ));
                }
                handle.ensure_live()?;
                Ok(Value::OpaqueHandle(handle))
            }
            (CffiType::Void, CValue::Void) => Ok(Value::Nil),
            (declared, value) => Err(EvalError::cffi(
                "type",
                format!(
                    "bridge value {:?} does not match declared type {}",
                    value,
                    declared.label()
                ),
            )),
        }
    }
}

fn type_rejection(declared: &str) -> EvalError {
    EvalError::cffi(
        "type",
        format!(
            "C type {declared:?} is not in the CFFI Tier1 allowed set \
             (i8/i16/i32/i64/u8/u16/u32/u64/f32/f64, cstring, bytebuffer, \
             opaque-handle, void return); struct/union/variable-length array/\
             function-pointer/bitfield and undeclared types are rejected — \
             declare a wrapper package for non-Tier1 C shapes"
        ),
    )
}

fn integer(value: &Value, ty: &str) -> Result<i64, EvalError> {
    match value {
        Value::Integer(n) => Ok(*n),
        other => Err(mismatch(ty, other)),
    }
}

fn mismatch(ty: &str, value: &Value) -> EvalError {
    EvalError::cffi(
        "type",
        format!(
            "value of type {} cannot cross the CFFI Tier1 boundary as {ty}",
            value.value_type()
        ),
    )
}

fn range_error(ty: &str, n: i64) -> EvalError {
    EvalError::cffi(
        "type",
        format!("integer {n} is outside the declared CFFI Tier1 width {ty}"),
    )
}

/// Explicit ownership of a value crossing the C bridge.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum CffiOwnership {
    /// The value is copied by the bridge; neither side owns the other.
    Copy,
    /// The callee borrows the value for the call only.
    Borrowed,
    /// The C side owns the allocation. ADR-082 decision 4 requires an
    /// explicit release binding; the GC never frees it.
    Owned,
}

impl CffiOwnership {
    pub fn label(self) -> &'static str {
        match self {
            CffiOwnership::Copy => "copy",
            CffiOwnership::Borrowed => "borrowed",
            CffiOwnership::Owned => "owned",
        }
    }
}

/// One declared parameter.
#[derive(Clone, Debug, PartialEq)]
pub struct CffiParam {
    pub name: String,
    pub ty: CffiType,
    pub ownership: CffiOwnership,
}

/// One declared C function. The manifest declaration IS the contract:
/// there is no implicit default for ownership, release, or capability.
#[derive(Clone, Debug, PartialEq)]
pub struct CffiFunctionDecl {
    /// Zio-visible name of the generated binding.
    pub name: String,
    /// C symbol the generated bridge links against.
    pub symbol: String,
    pub params: Vec<CffiParam>,
    pub returns: CffiType,
    pub returns_ownership: CffiOwnership,
    /// The explicit free primitive for every `Owned` value in this
    /// declaration. Required when any `Owned` appears; otherwise absent.
    pub release: Option<String>,
    /// Capabilities the session must hold for this binding to exist.
    pub capabilities: Vec<Capability>,
}

/// One declared C callback entry (C calls into Zio).
#[derive(Clone, Debug, PartialEq)]
pub struct CffiCallbackDecl {
    pub name: String,
    pub params: Vec<CffiType>,
    pub returns: CffiType,
    /// `true` requests a callback that C may invoke from any thread.
    /// CFFI Tier1 rejects it (ADR-082 decision 6).
    pub cross_thread: bool,
}

/// The build-time declaration of one C library bridge.
#[derive(Clone, Debug, PartialEq)]
pub struct CffiManifest {
    pub library: String,
    pub functions: Vec<CffiFunctionDecl>,
    pub callbacks: Vec<CffiCallbackDecl>,
}

impl CffiManifest {
    pub fn new(library: impl Into<String>) -> Self {
        CffiManifest {
            library: library.into(),
            functions: Vec::new(),
            callbacks: Vec::new(),
        }
    }

    /// Validate the whole manifest. Every rejection is typed and names
    /// the declaration that failed; there are no hidden defaults.
    pub fn validate(&self) -> Result<(), EvalError> {
        if self.library.trim().is_empty() {
            return Err(manifest_error("manifest library name is empty"));
        }
        // The library name is interpolated into the generated header's
        // comment; names and symbols are interpolated into C and Rust
        // source. Only spellings that cannot escape their position pass.
        if !is_comment_safe(&self.library) {
            return Err(manifest_error(format!(
                "library {:?} carries a comment terminator or control character; \
                 it is interpolated into generated source",
                self.library
            )));
        }
        let mut names = BTreeSet::new();
        let mut symbols = BTreeSet::new();
        for function in &self.functions {
            if !is_emitted_identifier(&function.symbol) {
                return Err(manifest_error(format!(
                    "C symbol {:?} is not an identifier the generated C/Rust source \
                     can carry",
                    function.symbol
                )));
            }
            if !names.insert(function.name.clone()) {
                return Err(manifest_error(format!(
                    "duplicate function name {:?}",
                    function.name
                )));
            }
            if !symbols.insert(function.symbol.clone()) {
                return Err(manifest_error(format!(
                    "duplicate C symbol {:?}",
                    function.symbol
                )));
            }
            let mut params = BTreeSet::new();
            for param in &function.params {
                if !is_emitted_identifier(&param.name) {
                    return Err(manifest_error(format!(
                        "function {:?} parameter {:?} is not an identifier the generated \
                         C/Rust source can carry",
                        function.name, param.name
                    )));
                }
                if !params.insert(param.name.clone()) {
                    return Err(manifest_error(format!(
                        "function {:?} declares parameter {:?} twice",
                        function.name, param.name
                    )));
                }
                if param.ty == CffiType::Void {
                    return Err(void_param_error(&function.name, &param.name));
                }
                if let CffiType::OpaqueHandle(kind) = &param.ty {
                    check_handle_kind(
                        kind,
                        &format!("function {:?} parameter {:?}", function.name, param.name),
                    )?;
                }
            }
            // A buffer emits a companion `<name>_len`; it must not collide
            // with another parameter's emitted name.
            for param in &function.params {
                if param.ty.is_buffer() && params.contains(&format!("{}_len", param.name)) {
                    return Err(manifest_error(format!(
                        "function {:?} buffer parameter {:?} collides with its generated \
                         companion {:?}_len",
                        function.name, param.name, param.name
                    )));
                }
            }
            if let CffiType::OpaqueHandle(kind) = &function.returns {
                check_handle_kind(kind, &format!("function {:?}", function.name))?;
            }
            if function.returns.is_buffer() {
                return Err(EvalError::cffi(
                    "type",
                    format!(
                        "function {:?} returns bytebuffer: a Tier1 return has no \
                         out-parameter channel, so declare a wrapper package",
                        function.name
                    ),
                ));
            }
            let mut seen_caps = Vec::new();
            for capability in &function.capabilities {
                if seen_caps.contains(capability) {
                    return Err(manifest_error(format!(
                        "function {:?} declares capability {} twice",
                        function.name,
                        capability_name(*capability)
                    )));
                }
                seen_caps.push(*capability);
            }

            let mut owned = Vec::new();
            if function.returns_ownership == CffiOwnership::Owned {
                if !function.returns.is_handle() {
                    return Err(ownership_error(format!(
                        "function {:?} declares an owned return that is not an opaque handle",
                        function.name
                    )));
                }
                owned.push("return".to_string());
            }
            for param in &function.params {
                if param.ownership == CffiOwnership::Owned {
                    if !param.ty.is_handle() {
                        return Err(ownership_error(format!(
                            "function {:?} parameter {:?} is owned but not an opaque handle",
                            function.name, param.name
                        )));
                    }
                    owned.push(param.name.clone());
                }
            }
            match (&function.release, owned.is_empty()) {
                (Some(_), true) => {
                    return Err(ownership_error(format!(
                        "function {:?} declares release but owns nothing",
                        function.name
                    )));
                }
                (None, false) => {
                    return Err(ownership_error(format!(
                        "function {:?} owns {} but declares no release binding; \
                         C-allocated objects are not freed by the GC",
                        function.name,
                        owned.join(", ")
                    )));
                }
                _ => {}
            }
        }

        for function in &self.functions {
            let Some(release) = &function.release else {
                continue;
            };
            let Some(free) = self.functions.iter().find(|other| &other.name == release) else {
                return Err(ownership_error(format!(
                    "function {:?} names release binding {release:?}, which is not declared",
                    function.name
                )));
            };
            let takes_handle = free.params.len() == 1 && free.params[0].ty.is_handle();
            if free.returns != CffiType::Void || !takes_handle {
                return Err(ownership_error(format!(
                    "release binding {release:?} must take exactly one opaque handle and return void"
                )));
            }
            // The deallocator must free the kind the owner returns, so a
            // token's kind names exactly one deallocator.
            if let (CffiType::OpaqueHandle(free_kind), CffiType::OpaqueHandle(owned_kind)) =
                (&free.params[0].ty, &function.returns)
            {
                if free_kind != owned_kind {
                    return Err(ownership_error(format!(
                        "release binding {release:?} frees opaque kind {free_kind:?}, \
                         but function {:?} owns kind {owned_kind:?}",
                        function.name
                    )));
                }
            }
        }

        let mut released_by: BTreeMap<String, String> = BTreeMap::new();
        for function in &self.functions {
            let (CffiType::OpaqueHandle(kind), Some(release)) =
                (&function.returns, &function.release)
            else {
                continue;
            };
            if function.returns_ownership != CffiOwnership::Owned {
                continue;
            }
            if let Some(previous) = released_by.insert(kind.clone(), release.clone()) {
                if previous != *release {
                    return Err(ownership_error(format!(
                        "opaque handle kind {kind:?} is released by both {previous:?} and \
                         {release:?}; a handle kind has exactly one deallocator"
                    )));
                }
            }
        }

        let mut callback_names = BTreeSet::new();
        for callback in &self.callbacks {
            if !is_c_identifier(&callback.name) {
                return Err(manifest_error(format!(
                    "callback name {:?} is not a C identifier; declaration names are \
                     interpolated into generated source",
                    callback.name
                )));
            }
            if !callback_names.insert(callback.name.clone()) {
                return Err(manifest_error(format!(
                    "duplicate callback name {:?}",
                    callback.name
                )));
            }
            if let CffiType::OpaqueHandle(kind) = &callback.returns {
                check_handle_kind(kind, &format!("callback {:?}", callback.name))?;
            }
            for ty in &callback.params {
                if let CffiType::OpaqueHandle(kind) = ty {
                    check_handle_kind(kind, &format!("callback {:?}", callback.name))?;
                }
            }
            validate_callback(callback)?;
        }
        Ok(())
    }

    /// The inspectable/auditable view of the generated bridge.
    pub fn summary(&self) -> Result<BridgeSummary, EvalError> {
        self.validate()?;
        Ok(BridgeSummary {
            library: self.library.clone(),
            byte_order: BYTE_ORDER,
            float_format: FLOAT_FORMAT,
            functions: self
                .functions
                .iter()
                .map(|function| FunctionSummary {
                    name: function.name.clone(),
                    symbol: function.symbol.clone(),
                    params: function
                        .params
                        .iter()
                        .map(|param| ParamSummary {
                            name: param.name.clone(),
                            ty: param.ty.label(),
                            ownership: param.ownership,
                        })
                        .collect(),
                    returns: function.returns.label(),
                    release: function.release.clone(),
                    capabilities: function
                        .capabilities
                        .iter()
                        .map(|capability| capability_name(*capability))
                        .collect(),
                })
                .collect(),
            callbacks: self
                .callbacks
                .iter()
                .map(|callback| CallbackSummary {
                    name: callback.name.clone(),
                    params: callback.params.iter().map(CffiType::label).collect(),
                    returns: callback.returns.label(),
                    cross_thread: callback.cross_thread,
                })
                .collect(),
        })
    }

    /// Build-time bridge generation: declaration → C header + Rust
    /// `extern "C"` block + summary. Deterministic for a given manifest.
    pub fn generate(&self) -> Result<GeneratedBridge, EvalError> {
        let summary = self.summary()?;
        let mut header = String::new();
        writeln!(
            header,
            "/* generated from the CFFI Tier1 manifest (ADR-082); do not edit */"
        )
        .ok();
        writeln!(header, "/* library: {} */", self.library).ok();
        writeln!(
            header,
            "/* byte-order: {BYTE_ORDER}; float: {FLOAT_FORMAT}; \
             strings: NUL-terminated UTF-8; buffers: pointer + length */"
        )
        .ok();
        writeln!(header, "#ifndef ZIO_CFFI_TIER1_GENERATED_H").ok();
        writeln!(header, "#define ZIO_CFFI_TIER1_GENERATED_H").ok();
        writeln!(header).ok();
        writeln!(header, "#include <stdint.h>").ok();
        writeln!(header, "#include <stddef.h>").ok();
        writeln!(header).ok();
        for callback in &self.callbacks {
            let params = if callback.params.is_empty() {
                "void".to_string()
            } else {
                callback
                    .params
                    .iter()
                    .map(|ty| ty.c_type())
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            writeln!(
                header,
                "typedef {} (*zio_{})({params});",
                callback_c_return(callback),
                callback.name,
            )
            .ok();
        }
        if !self.callbacks.is_empty() {
            writeln!(header).ok();
        }
        for function in &self.functions {
            let params = if function.params.is_empty() {
                "void".to_string()
            } else {
                function
                    .params
                    .iter()
                    .map(c_param)
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            writeln!(
                header,
                "{} {}({params});",
                function_c_return(function),
                function.symbol,
            )
            .ok();
        }
        writeln!(header).ok();
        writeln!(header, "#endif").ok();

        let mut rust = String::new();
        writeln!(
            rust,
            "//! Generated from the CFFI Tier1 manifest (ADR-082); do not edit."
        )
        .ok();
        writeln!(rust, "#[allow(non_snake_case, dead_code)]").ok();
        writeln!(rust, "pub mod generated {{").ok();
        for callback in &self.callbacks {
            writeln!(
                rust,
                "    pub type {} = unsafe extern \"C\" fn({}) -> {};",
                callback.name,
                callback
                    .params
                    .iter()
                    .map(|ty| ty.rust_type())
                    .collect::<Vec<_>>()
                    .join(", "),
                callback.returns.rust_type()
            )
            .ok();
        }
        writeln!(rust, "    unsafe extern \"C\" {{").ok();
        for function in &self.functions {
            let params = function
                .params
                .iter()
                .flat_map(rust_param)
                .collect::<Vec<_>>()
                .join(", ");
            let returns = if function.returns == CffiType::Void {
                String::new()
            } else {
                format!(" -> {}", function.returns.rust_type())
            };
            writeln!(
                rust,
                "        pub fn {}({params}){returns};",
                function.symbol
            )
            .ok();
        }
        writeln!(rust, "    }}").ok();
        writeln!(rust, "}}").ok();

        Ok(GeneratedBridge {
            header,
            rust,
            summary,
        })
    }

    /// Capability-gated installation (ADR-082 decision 5). Fail-closed:
    /// if any declared binding needs a capability the session lacks, the
    /// whole manifest installs nothing and returns
    /// [`EvalError::CapabilityDenied`] naming the missing bit.
    pub fn install(&self, granted: &CapabilitySet) -> Result<InstalledCffi, EvalError> {
        self.validate()?;
        for function in &self.functions {
            for capability in &function.capabilities {
                if !granted.contains(*capability) {
                    return Err(EvalError::capability_denied(capability_name(*capability)));
                }
            }
        }
        Ok(InstalledCffi {
            library: self.library.clone(),
            functions: self.functions.iter().map(|f| f.name.clone()).collect(),
            callbacks: self.callbacks.iter().map(|c| c.name.clone()).collect(),
        })
    }
}

fn validate_callback(callback: &CffiCallbackDecl) -> Result<(), EvalError> {
    if callback.cross_thread {
        return Err(EvalError::cffi(
            "type",
            format!(
                "callback {:?} requests cross-thread delivery; CFFI Tier1 forbids \
                 cross-thread callbacks — declare a wrapper package",
                callback.name
            ),
        ));
    }
    if callback.returns.is_buffer() {
        return Err(EvalError::cffi(
            "type",
            format!(
                "callback {:?} returns bytebuffer; Tier1 callback returns have no \
                 out-parameter channel — declare a wrapper package",
                callback.name
            ),
        ));
    }
    for ty in &callback.params {
        if *ty == CffiType::Void {
            return Err(EvalError::cffi(
                "type",
                format!(
                    "callback {:?} declares a void parameter; void is return-only in CFFI Tier1",
                    callback.name
                ),
            ));
        }
    }
    Ok(())
}

fn void_param_error(function: &str, param: &str) -> EvalError {
    EvalError::cffi(
        "type",
        format!(
            "function {function:?} parameter {param:?} is void; void is return-only in CFFI Tier1"
        ),
    )
}

fn manifest_error(message: impl Into<String>) -> EvalError {
    EvalError::cffi("manifest", message)
}

/// A declaration spelling safe to interpolate into generated C and Rust
/// source. Everything the generator emits as an identifier must pass this;
/// a name that would close a statement or a comment is never emitted.
fn is_c_identifier(text: &str) -> bool {
    let mut chars = text.chars();
    matches!(chars.next(), Some(c) if c == '_' || c.is_ascii_alphabetic())
        && chars.all(|c| c == '_' || c.is_ascii_alphanumeric())
}

/// C and Rust reserved words. An emitted name equal to one of these makes
/// the generated C prototype or Rust `extern` block syntactically invalid.
const RESERVED: &str = "\
    _Alignas _Alignof _Atomic _Bool _Complex _Generic _Imaginary _Noreturn _Static_assert \
    _Thread_local Self abstract as async auto await become box break case char const continue \
    crate default do double dyn else enum extern false final float fn for gen goto if impl in \
    inline int let long loop macro match mod move mut override priv pub ref register restrict \
    return self short signed sizeof static struct super switch trait true try type typedef \
    typeof union unsafe unsigned unsized use virtual void volatile where while yield";

fn is_emitted_identifier(text: &str) -> bool {
    is_c_identifier(text) && !RESERVED.split_whitespace().any(|word| word == text)
}

/// Text interpolated into a generated comment: it must not close the
/// comment or carry a control character.
fn is_comment_safe(text: &str) -> bool {
    !text.is_empty() && !text.contains("*/") && !text.chars().any(char::is_control)
}

fn check_handle_kind(kind: &str, owner: &str) -> Result<(), EvalError> {
    if is_comment_safe(kind) {
        Ok(())
    } else {
        Err(manifest_error(format!(
            "{owner} opaque handle kind {kind:?} carries a comment terminator or control \
             character; it is interpolated into the generated header's comment"
        )))
    }
}

fn registration_error(message: impl Into<String>) -> EvalError {
    EvalError::cffi("registration", message)
}

fn ownership_error(message: impl Into<String>) -> EvalError {
    EvalError::cffi("ownership", message)
}

fn function_c_return(function: &CffiFunctionDecl) -> String {
    function.returns.c_type()
}

fn callback_c_return(callback: &CffiCallbackDecl) -> String {
    callback.returns.c_type()
}

fn c_param(param: &CffiParam) -> String {
    match &param.ty {
        CffiType::ByteBuffer => format!("const uint8_t* {}, size_t {}_len", param.name, param.name),
        CffiType::OpaqueHandle(kind) => {
            format!("void* {} /* opaque: {kind} */", param.name)
        }
        other => format!("{} {}", other.c_type(), param.name),
    }
}

fn rust_param(param: &CffiParam) -> Vec<String> {
    match &param.ty {
        CffiType::ByteBuffer => vec![
            format!("{}: *const u8", param.name),
            format!("{}_len: usize", param.name),
        ],
        CffiType::OpaqueHandle(_) => vec![format!("{}: *mut std::ffi::c_void", param.name)],
        other => vec![format!("{}: {}", param.name, other.rust_type())],
    }
}

/// The audit view of a generated bridge. Every mapping decision (type,
/// ownership, capability, byte order) is listed; nothing is implicit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BridgeSummary {
    pub library: String,
    pub byte_order: &'static str,
    pub float_format: &'static str,
    pub functions: Vec<FunctionSummary>,
    pub callbacks: Vec<CallbackSummary>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FunctionSummary {
    pub name: String,
    pub symbol: String,
    pub params: Vec<ParamSummary>,
    pub returns: String,
    pub release: Option<String>,
    pub capabilities: Vec<&'static str>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParamSummary {
    pub name: String,
    pub ty: String,
    pub ownership: CffiOwnership,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallbackSummary {
    pub name: String,
    pub params: Vec<String>,
    pub returns: String,
    pub cross_thread: bool,
}

impl BridgeSummary {
    /// Deterministic, greppable text for build logs and audit review.
    pub fn render(&self) -> String {
        let mut out = String::new();
        writeln!(out, "cffi-tier1 bridge summary").ok();
        writeln!(out, "library: {}", self.library).ok();
        writeln!(out, "byte-order: {}", self.byte_order).ok();
        writeln!(out, "float: {}", self.float_format).ok();
        for function in &self.functions {
            let params = function
                .params
                .iter()
                .map(|param| format!("{}: {} {}", param.name, param.ty, param.ownership.label()))
                .collect::<Vec<_>>()
                .join(", ");
            let release = function
                .release
                .as_deref()
                .map(|release| format!(" release={release}"))
                .unwrap_or_default();
            let capabilities = if function.capabilities.is_empty() {
                String::new()
            } else {
                format!(" capabilities={}", function.capabilities.join(","))
            };
            writeln!(
                out,
                "function {} symbol={} ({params}) -> {}{release}{capabilities}",
                function.name, function.symbol, function.returns
            )
            .ok();
        }
        for callback in &self.callbacks {
            writeln!(
                out,
                "callback {} ({}) -> {} cross-thread={}",
                callback.name,
                callback.params.join(", "),
                callback.returns,
                callback.cross_thread
            )
            .ok();
        }
        out
    }
}

/// The auditable build artifact of one manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GeneratedBridge {
    pub header: String,
    pub rust: String,
    pub summary: BridgeSummary,
}

/// The installed view of a manifest: every listed binding exists, and
/// every declared capability was granted. Partial installation is not a
/// representable state (fail-closed).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledCffi {
    pub library: String,
    pub functions: Vec<String>,
    pub callbacks: Vec<String>,
}

/// The fixed Rust-side representation of a value crossing the Tier1
/// boundary. Numbers keep their declared width; strings are UTF-8 with
/// no NUL; buffers are copied bytes.
#[derive(Clone, Debug, PartialEq)]
pub enum CValue {
    I8(i8),
    I16(i16),
    I32(i32),
    I64(i64),
    U8(u8),
    U16(u16),
    U32(u32),
    U64(u64),
    F32(f32),
    F64(f64),
    CString(String),
    ByteBuffer(Vec<u8>),
    Handle(Arc<OpaqueHandle>),
    /// An owned allocation produced by a wrapper's `CffiCall::own`. It
    /// becomes a `Handle` only after the runtime has validated the
    /// declaration, so a failed wrapper never leaks a token.
    OwnedPointer {
        kind: String,
        pointer: NonNull<c_void>,
    },
    Void,
}

/// Encode a Zio string as C bytes: UTF-8, exactly one trailing NUL, and
/// no interior NUL (a C string cannot carry one).
pub fn encode_c_string(text: &str) -> Result<Vec<u8>, EvalError> {
    if text.contains('\0') {
        return Err(EvalError::cffi(
            "type",
            "cstring value contains an interior NUL byte",
        ));
    }
    let mut bytes = text.as_bytes().to_vec();
    bytes.push(0);
    Ok(bytes)
}

/// Decode C bytes into a Zio string. The final byte must be NUL, no
/// other NUL may appear, and the payload must be UTF-8.
pub fn decode_c_string(bytes: &[u8]) -> Result<String, EvalError> {
    let payload = bytes
        .strip_suffix(&[0])
        .ok_or_else(|| EvalError::cffi("type", "cstring bytes are not NUL-terminated"))?;
    if payload.contains(&0) {
        return Err(EvalError::cffi(
            "type",
            "cstring bytes contain an interior NUL byte",
        ));
    }
    String::from_utf8(payload.to_vec())
        .map_err(|_| EvalError::cffi("type", "cstring bytes are not valid UTF-8"))
}

/// An opaque C allocation.
///
/// The handle carries only host-side state: an identity, the declared
/// kind, and a released flag. The GC never sees a C pointer through it,
/// dropping a `Value::OpaqueHandle` never frees the C object, and the
/// handle deliberately has no `Drop` that could do so. [`free_handle`]
/// is the only release path.
#[derive(Debug)]
pub struct OpaqueHandle {
    id: u64,
    kind: String,
    freed: AtomicBool,
}

static NEXT_HANDLE_ID: AtomicU64 = AtomicU64::new(1);

impl PartialEq for OpaqueHandle {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Eq for OpaqueHandle {}

impl OpaqueHandle {
    /// Create a handle for a C allocation of `kind`. Allocation itself
    /// belongs to the generated bridge; this records the opaque value.
    pub fn new(kind: impl Into<String>) -> Arc<Self> {
        Arc::new(OpaqueHandle {
            id: NEXT_HANDLE_ID.fetch_add(1, Ordering::Relaxed),
            kind: kind.into(),
            freed: AtomicBool::new(false),
        })
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn kind(&self) -> &str {
        &self.kind
    }

    pub fn is_freed(&self) -> bool {
        self.freed.load(Ordering::Acquire)
    }

    /// Refuse any use of a released handle (ADR-082 decision 4).
    pub fn ensure_live(&self) -> Result<(), EvalError> {
        if self.is_freed() {
            return Err(EvalError::cffi(
                "use-after-free",
                format!(
                    "opaque handle {} ({}) was released; use-after-free is rejected",
                    self.id, self.kind
                ),
            ));
        }
        Ok(())
    }
}

/// The explicit free primitive (ADR-082 decision 4). C-allocated
/// objects are never freed by the GC; this is the only release path.
/// A second release is a typed `double-free` rejection.
pub fn free_handle(handle: &OpaqueHandle) -> Result<(), EvalError> {
    if handle.freed.swap(true, Ordering::AcqRel) {
        return Err(EvalError::cffi(
            "double-free",
            format!(
                "opaque handle {} ({}) was already released; double-free is rejected",
                handle.id, handle.kind
            ),
        ));
    }
    Ok(())
}

/// The typed host wrapper for one declared C function. The wrapper is
/// compiled against the concrete C signature; the bridge only marshals
/// declared Tier1 values and never reinterprets a function pointer.
///
/// Trusted-wrapper contract (the runtime cannot enforce it):
/// * resources allocated before an `Err` or a rejected return shape stay
///   the wrapper's to free — the runtime never saw the pointer;
/// * a release wrapper must deallocate the pointer it was handed and must
///   not re-enter the engine with that handle or retain the raw pointer:
///   the runtime consumes the handle at release entry, so only the C call
///   itself may use it.
type NativeInvoke = dyn for<'call, 'data> Fn(&'call CffiCall<'data>) -> Result<CValue, EvalError>;

/// One host registration: a declared function name and its typed wrapper.
/// Registration is build-time in shape but host-supplied in fact, so a
/// real package can install its own concrete C calls without a new
/// dependency or symbol lookup.
pub struct CffiBinding {
    name: String,
    invoke: Box<NativeInvoke>,
}

impl CffiBinding {
    pub fn new(
        name: impl Into<String>,
        invoke: impl for<'call, 'data> Fn(&'call CffiCall<'data>) -> Result<CValue, EvalError> + 'static,
    ) -> Self {
        CffiBinding {
            name: name.into(),
            invoke: Box::new(invoke),
        }
    }
}

/// One typed call view handed to a host wrapper. Every accessor exposes
/// only a declared Tier1 shape; an accessor that does not match its
/// declaration refuses typed instead of panicking, so a wrapper bug is an
/// error at the boundary, not a host abort.
pub struct CffiCall<'a> {
    function: &'a CffiFunctionDecl,
    args: &'a [CValue],
    handles: &'a HandleTable,
}

impl CffiCall<'_> {
    pub fn arg(&self, index: usize) -> Result<&CValue, EvalError> {
        self.args.get(index).ok_or_else(|| argument_error(index))
    }

    pub fn i32(&self, index: usize) -> Result<i32, EvalError> {
        match self.arg(index)? {
            CValue::I32(value) => Ok(*value),
            _ => Err(argument_error(index)),
        }
    }

    pub fn u64(&self, index: usize) -> Result<u64, EvalError> {
        match self.arg(index)? {
            CValue::U64(value) => Ok(*value),
            _ => Err(argument_error(index)),
        }
    }

    pub fn f64(&self, index: usize) -> Result<f64, EvalError> {
        match self.arg(index)? {
            CValue::F64(value) => Ok(*value),
            _ => Err(argument_error(index)),
        }
    }

    pub fn bytes(&self, index: usize) -> Result<&[u8], EvalError> {
        match self.arg(index)? {
            CValue::ByteBuffer(bytes) => Ok(bytes),
            _ => Err(argument_error(index)),
        }
    }

    /// The declared `cstring` as a NUL-terminated C string. The buffer
    /// lives for the wrapper call; the wrapper passes `as_ptr()` to its
    /// concrete C function and never keeps it past the call.
    pub fn c_string(&self, index: usize) -> Result<CString, EvalError> {
        match self.arg(index)? {
            CValue::CString(text) => CString::new(text.as_str())
                .map_err(|_| EvalError::cffi("type", "cstring contains an interior NUL byte")),
            _ => Err(argument_error(index)),
        }
    }

    /// The C pointer behind a declared opaque handle, resolved through
    /// this runtime's host-owned token table.
    pub fn handle_ptr(&self, index: usize) -> Result<*mut c_void, EvalError> {
        let CValue::Handle(handle) = self.arg(index)? else {
            return Err(argument_error(index));
        };
        self.handles
            .resolve(handle)
            .map(NonNull::as_ptr)
            .ok_or_else(|| {
                EvalError::cffi(
                    "ownership",
                    format!(
                        "opaque handle {} ({}) has no host allocation token",
                        handle.id(),
                        handle.kind()
                    ),
                )
            })
    }

    /// Declare the owned allocation the wrapper just made. The token is
    /// committed only after the runtime validates this result against the
    /// declaration, and a null pointer cannot be expressed. The wrapper is
    /// trusted for the error path: if it fails after allocating, it must
    /// free its own half-made allocation — the runtime never saw the
    /// pointer, so it cannot roll it back.
    pub fn own(&self, pointer: NonNull<c_void>) -> Result<CValue, EvalError> {
        let CffiType::OpaqueHandle(kind) = &self.function.returns else {
            return Err(ownership_error(format!(
                "function {:?} does not declare an opaque-handle return",
                self.function.name
            )));
        };
        if self.function.returns_ownership != CffiOwnership::Owned {
            return Err(ownership_error(format!(
                "function {:?} does not declare an owned return",
                self.function.name
            )));
        }
        Ok(CValue::OwnedPointer {
            kind: kind.clone(),
            pointer,
        })
    }
}

fn argument_error(index: usize) -> EvalError {
    EvalError::cffi(
        "type",
        format!("host wrapper read argument {index} as a shape its declaration does not carry"),
    )
}

/// Host-owned token table for declared opaque handles (ADR-082 decision
/// 4). A `Value::OpaqueHandle` never carries a C pointer: the pointer is
/// keyed by the handle's identity here, so the value layout is unchanged
/// and a handle with no host token refuses typed instead of being guessed.
#[derive(Default)]
struct HandleTable {
    tokens: RefCell<HashMap<u64, NonNull<c_void>>>,
}

impl HandleTable {
    fn register(&self, handle: &OpaqueHandle, pointer: NonNull<c_void>) {
        self.tokens.borrow_mut().insert(handle.id(), pointer);
    }

    fn resolve(&self, handle: &OpaqueHandle) -> Option<NonNull<c_void>> {
        self.tokens.borrow().get(&handle.id()).copied()
    }

    fn release(&self, handle: &OpaqueHandle) {
        self.tokens.borrow_mut().remove(&handle.id());
    }
}

/// The installed, callable bridge: exactly one typed wrapper per declared
/// function, the host grant ceiling fixed by [`CffiRuntime::install`], and
/// the token table that backs declared opaque handles. Not `Send`: host
/// wrappers are plain `Fn` values and an engine call happens on the
/// engine's own thread.
pub struct CffiRuntime {
    manifest: CffiManifest,
    installed: InstalledCffi,
    grants: CapabilitySet,
    bindings: BTreeMap<String, Box<NativeInvoke>>,
    /// Function names that are another declaration's explicit release.
    releases: BTreeSet<String>,
    handles: HandleTable,
}

impl std::fmt::Debug for CffiRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CffiRuntime")
            .field("library", &self.manifest.library)
            .field("functions", &self.manifest.functions.len())
            .finish_non_exhaustive()
    }
}

impl CffiRuntime {
    /// Validate the manifest, gate every declared capability, and require
    /// a typed wrapper for every declared function. Any failure installs
    /// nothing: there is no partially bound runtime value.
    pub fn install(
        manifest: CffiManifest,
        granted: &CapabilitySet,
        bindings: Vec<CffiBinding>,
    ) -> Result<Arc<Self>, EvalError> {
        // Reuse the accepted install gate: validation + fail-closed grants.
        let installed = manifest.install(granted)?;
        let mut registered: BTreeMap<String, Box<NativeInvoke>> = BTreeMap::new();
        for binding in bindings {
            if !manifest.functions.iter().any(|f| f.name == binding.name) {
                return Err(registration_error(format!(
                    "host registered {:?}, which the manifest does not declare",
                    binding.name
                )));
            }
            if registered
                .insert(binding.name.clone(), binding.invoke)
                .is_some()
            {
                return Err(registration_error(format!(
                    "host registered {:?} twice",
                    binding.name
                )));
            }
        }
        if let Some(missing) = manifest
            .functions
            .iter()
            .find(|function| !registered.contains_key(&function.name))
        {
            return Err(registration_error(format!(
                "declared function {:?} has no typed host wrapper; refusing partial installation",
                missing.name
            )));
        }
        let releases = manifest
            .functions
            .iter()
            .filter_map(|function| function.release.clone())
            .collect();
        Ok(Arc::new(CffiRuntime {
            manifest,
            installed,
            grants: granted.clone(),
            bindings: registered,
            releases,
            handles: HandleTable::default(),
        }))
    }

    /// Install every validated binding as a function-slot native in
    /// `env`. The runtime is already complete, so this cannot fail
    /// half-way and cannot leave a partial binding set.
    pub fn bind_to(self: &Arc<Self>, env: &Gc<Env>) -> InstalledCffi {
        for function in &self.manifest.functions {
            let runtime = Arc::clone(self);
            let name = function.name.clone();
            let native_name = name.clone();
            env.set_fn(
                native_name.clone(),
                Value::NativeFunction(Arc::new(NativeFn::new(native_name, move |args, engine| {
                    runtime.call(&name, args, engine)
                }))),
            );
        }
        self.installed.clone()
    }

    /// Invoke one declared binding by its Zio-visible name. The host
    /// wrapper runs only after the declaration's capabilities are checked
    /// against both the install ceiling and the invoking engine's grants,
    /// and every argument crossed the boundary.
    pub fn call(
        &self,
        name: &str,
        args: &[Value],
        engine: &dyn EvalEngine,
    ) -> Result<Value, EvalError> {
        let function = self
            .manifest
            .functions
            .iter()
            .find(|function| function.name == name)
            .ok_or_else(|| registration_error(format!("no declared C binding named {name:?}")))?;
        self.check_grants(function, engine)?;
        if args.len() != function.params.len() {
            return Err(EvalError::wrong_arg_count(
                function.params.len(),
                args.len(),
            ));
        }
        let mut values = Vec::with_capacity(args.len());
        for (param, value) in function.params.iter().zip(args) {
            let converted = param.ty.from_zio(value)?;
            if let CValue::Handle(handle) = &converted {
                if self.handles.resolve(handle).is_none() {
                    return Err(ownership_error(format!(
                        "opaque handle {} ({}) has no host allocation token in this runtime",
                        handle.id(),
                        handle.kind()
                    )));
                }
            }
            values.push(converted);
        }
        let invoke = self.bindings.get(name).ok_or_else(|| {
            registration_error(format!(
                "declared function {name:?} has no typed host wrapper"
            ))
        })?;
        // A release is consumed at invocation entry (ADR-082 decision 4):
        // the wrapper holds the only pointer and may deallocate before any
        // result shape is known, so the handle must never read as live once
        // its release ran — even when the wrapper errors or returns the
        // wrong shape. Marking it before the call also makes same-thread
        // re-entry through Zio refuse typed instead of passing a pointer
        // that is about to be freed. A wrapper that refuses without
        // deallocating leaks C memory by contract; the runtime never
        // trades that for a dangling live handle.
        let releasing = if self.releases.contains(name) {
            let mut releasing = Vec::new();
            for value in &values {
                if let CValue::Handle(handle) = value {
                    free_handle(handle)?;
                    releasing.push(handle.clone());
                }
            }
            releasing
        } else {
            Vec::new()
        };
        let produced = invoke(&CffiCall {
            function,
            args: &values,
            handles: &self.handles,
        });
        for handle in &releasing {
            self.handles.release(handle);
        }
        let produced = self.commit_owned_return(function, produced?)?;
        function.returns.to_zio(produced)
    }

    /// Turn a wrapper's declared owned allocation into a live handle.
    /// The token is inserted only here, after every declaration check
    /// passed, so a failed wrapper never leaves a half-registered token —
    /// but the wrapper owns that error-path rollback: a pointer it
    /// allocated and then did not return through `own` is never seen by
    /// the runtime, so the wrapper must free it itself. An owned
    /// declaration never accepts a pass-through handle: that would alias
    /// an existing allocation into a second ownership claim.
    fn commit_owned_return(
        &self,
        function: &CffiFunctionDecl,
        produced: CValue,
    ) -> Result<CValue, EvalError> {
        if function.returns_ownership != CffiOwnership::Owned {
            return match produced {
                CValue::OwnedPointer { .. } => Err(ownership_error(format!(
                    "function {:?} returned an owned pointer without an owned-return \
                     declaration",
                    function.name
                ))),
                other => Ok(other),
            };
        }
        let CffiType::OpaqueHandle(declared) = &function.returns else {
            return Err(ownership_error(format!(
                "function {:?} declares an owned return that is not an opaque handle",
                function.name
            )));
        };
        match produced {
            CValue::OwnedPointer { kind, pointer } => {
                if kind != *declared {
                    return Err(EvalError::cffi(
                        "type",
                        format!("owned pointer kind {kind:?} does not match declared {declared:?}"),
                    ));
                }
                let handle = OpaqueHandle::new(kind);
                self.handles.register(&handle, pointer);
                Ok(CValue::Handle(handle))
            }
            CValue::Handle(_) => Err(ownership_error(format!(
                "function {:?} declares an owned return; the host wrapper must mint it \
                 with CffiCall::own, not pass an existing handle",
                function.name
            ))),
            _ => Err(EvalError::cffi(
                "type",
                format!(
                    "function {:?} returned a value that is not an owned opaque handle",
                    function.name
                ),
            )),
        }
    }

    /// The call-site capability gate (ADR-084 decision 3 shape): a
    /// declared capability that either the install ceiling or the actual
    /// invoking engine lacks refuses before the wrapper runs.
    fn check_grants(
        &self,
        function: &CffiFunctionDecl,
        engine: &dyn EvalEngine,
    ) -> Result<(), EvalError> {
        for capability in &function.capabilities {
            if !self.grants.contains(*capability) || !engine.has_capability(*capability) {
                return Err(EvalError::capability_denied(capability_name(*capability)));
            }
        }
        Ok(())
    }
}

/// A registered C callback entry. The owner thread is recorded at
/// construction; Tier1 rejects delivery from any other thread.
#[derive(Debug)]
pub struct CffiCallback {
    decl: CffiCallbackDecl,
    owner: ThreadId,
}

impl CffiCallback {
    pub fn new(decl: CffiCallbackDecl) -> Result<Self, EvalError> {
        validate_callback(&decl)?;
        Ok(CffiCallback {
            decl,
            owner: std::thread::current().id(),
        })
    }

    pub fn decl(&self) -> &CffiCallbackDecl {
        &self.decl
    }

    /// Reject a callback entry from a thread other than the registering
    /// one (ADR-082 decision 6; thread ownership is out of Tier1 scope).
    pub fn ensure_calling_thread(&self) -> Result<(), EvalError> {
        if std::thread::current().id() != self.owner {
            return Err(EvalError::cffi(
                "cross-thread",
                format!(
                    "callback {:?} entered from another thread; CFFI Tier1 forbids \
                     cross-thread callbacks",
                    self.decl.name
                ),
            ));
        }
        Ok(())
    }
}

/// Enter the Zio side of a C callback (ADR-082 decision 6; ADR-079
/// §9.2 invoke point). The dynamic range of this call is a
/// [`Boundary::CCallback`] domain: a continuation captured inside and
/// re-entered after the callback returns is the typed
/// `{:type :continuation-barrier :boundary :c-callback}` rejection.
/// Normal returns and error propagation from the Zio function pass
/// through unchanged.
pub fn invoke_c_callback(
    callback: &CffiCallback,
    function: Value,
    args: Vec<Value>,
    engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    callback.ensure_calling_thread()?;
    if args.len() != callback.decl.params.len() {
        return Err(EvalError::wrong_arg_count(
            callback.decl.params.len(),
            args.len(),
        ));
    }
    let _domain = barrier::enter(Boundary::CCallback);
    crate::bytecode::call_value(function, args, engine)
}

/// The literal capability name used by the harness gates.
pub fn capability_name(capability: Capability) -> &'static str {
    match capability {
        Capability::FileRead => "FileRead",
        Capability::FileWrite => "FileWrite",
        Capability::Network => "Network",
        Capability::ProcessSpawn => "ProcessSpawn",
        Capability::JsEngine => "JsEngine",
        Capability::ContinuationEscape => "ContinuationEscape",
        Capability::Argv => "Argv",
        Capability::Exit => "Exit",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scalar_widths_reject_out_of_range() {
        assert!(CffiType::I8.from_zio(&Value::Integer(128)).is_err());
        assert!(CffiType::U8.from_zio(&Value::Integer(-1)).is_err());
        assert!(CffiType::I32.from_zio(&Value::Integer(7)).is_ok());
    }

    #[test]
    fn void_is_return_only() {
        assert!(CffiType::Void.from_zio(&Value::Nil).is_err());
    }
}

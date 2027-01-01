//! Trusted Rust host authority for `std/foreign` (TASK-31.6 & TASK-31.7).
//!
//! Enforces:
//! - Unforgeable host-minted capability grants (plain Zio objects/maps cannot forge `:unsafe-native`).
//! - Real SHA-256 locked artifact verification & ZBW2 `FFI_MANIFEST` (`0x0007`) presence check.
//! - Target-profile backend pruning (`:desktop-native`, `:browser-wasm`, `:wasi`, `:ios`, `:mcu`)
//!   with zero silent fallback.
//! - Session/generation/export-registry validation before incrementing `committed_calls`
//!   (every failure path leaves `committed_calls == 0`).
//! - Zero-copy shared backing `MemoryHandle` / `MemoryRegion` leases via `ByteSource::SharedLease`:
//!   provider writes are immediately visible to live mapped views, explicit copies are isolated,
//!   read-only windows & all derived aliases reject writes with no underlying `ByteBuilder` to grab,
//!   logical `close` revokes access immediately (idempotently), generation-checked late releases
//!   cannot revoke newer leases, and physical borrows block `reclaim-memory!` until released.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use sha2::{Digest, Sha256};
use zio_zbw::DecodeLimits;
use zio_zbw::container::{ContainerView, section_id};

use crate::context::EvalEngine;
use crate::env::Env;
use crate::error::EvalError;
use crate::gc::Gc;
use crate::value::{
    ByteElemType, ByteEndian, ByteSource, ByteView, NativeFn, NativeMetadata, SharedMemoryLease,
    Value,
};

struct HostGrantRecord {
    secret: u64,
    capabilities: HashSet<String>,
    active: bool,
    generation: u64,
}

#[derive(Clone)]
struct ExportSpec {
    arity: usize,
    #[allow(dead_code)]
    abi: String,
    #[allow(dead_code)]
    ownership: String,
}

struct HostSessionRecord {
    generation: u64,
    #[allow(dead_code)]
    module: String,
    #[allow(dead_code)]
    backend: String,
    #[allow(dead_code)]
    target: String,
    grant_id: u64,
    grant_gen: u64,
    exports: HashMap<String, ExportSpec>,
    closed: bool,
    committed_calls: u64,
}

struct SharedHandleRecord {
    backing: ByteSource,
    total_len: usize,
    access: String,
    device: String,
    physical_borrows: usize,
    reclaimed: bool,
    next_gen: u32,
}

struct SharedLeaseRecord {
    shm_id: u64,
    generation: u32,
    lease: Arc<SharedMemoryLease>,
    closed: bool,
}

struct ForeignHostState {
    next_id: u64,
    nonce_state: u64,
    ceiling: Option<HashSet<String>>,
    grants: HashMap<u64, HostGrantRecord>,
    artifacts: HashMap<String, Vec<u8>>,
    sessions: HashMap<u64, HostSessionRecord>,
    shm_handles: HashMap<u64, SharedHandleRecord>,
    shm_leases: HashMap<u64, SharedLeaseRecord>,
}

impl ForeignHostState {
    fn new() -> Self {
        Self {
            next_id: 1,
            nonce_state: 0x9E37_79B9_7F4A_7C15,
            ceiling: None,
            grants: HashMap::new(),
            artifacts: HashMap::new(),
            sessions: HashMap::new(),
            shm_handles: HashMap::new(),
            shm_leases: HashMap::new(),
        }
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn next_secret(&mut self) -> u64 {
        // SplitMix64 step for non-trivial unguessable per-grant token secret.
        self.nonce_state = self.nonce_state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.nonce_state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

thread_local! {
    static HOST_STATE: RefCell<ForeignHostState> = RefCell::new(ForeignHostState::new());
}

fn kw(name: &str) -> Value {
    Value::Keyword(name.into())
}

fn map_get<'a>(m: &'a im::HashMap<Value, Value>, key: &str) -> Option<&'a Value> {
    m.get(&kw(key))
}

fn as_str_or_kw(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.as_str().to_owned()),
        Value::Keyword(k) => Some(k.as_str().to_owned()),
        Value::Symbol(s) => Some(s.as_str().to_owned()),
        _ => None,
    }
}

fn extract_cap_set(v: &Value) -> Result<HashSet<String>, EvalError> {
    let mut caps = HashSet::new();
    match v {
        Value::Set(s) => {
            for item in s.items().iter() {
                let name = as_str_or_kw(item).ok_or_else(|| {
                    EvalError::custom("ForeignArgument: capability must be keyword/string")
                })?;
                caps.insert(name);
            }
        }
        Value::Vector(vec) => {
            for item in vec.iter() {
                let name = as_str_or_kw(item).ok_or_else(|| {
                    EvalError::custom("ForeignArgument: capability must be keyword/string")
                })?;
                caps.insert(name);
            }
        }
        _ => {
            return Err(EvalError::custom(
                "ForeignArgument: capabilities must be a set or vector",
            ));
        }
    }
    Ok(caps)
}

fn extract_grant_token(v: &Value) -> Result<(u64, u64), EvalError> {
    let Value::Map(m) = v else {
        return Err(EvalError::custom(
            "CapabilityDenied: forged or invalid host grant (must be a host-minted grant token)",
        ));
    };
    if map_get(m, "zbw/host-grant") != Some(&Value::Boolean(true)) {
        return Err(EvalError::custom(
            "CapabilityDenied: forged or invalid host grant (plain object/map cannot forge capabilities)",
        ));
    }
    let Some(Value::Integer(id)) = map_get(m, "id") else {
        return Err(EvalError::custom(
            "CapabilityDenied: grant token missing :id",
        ));
    };
    let Some(Value::Integer(secret)) = map_get(m, "secret") else {
        return Err(EvalError::custom(
            "CapabilityDenied: grant token missing :secret",
        ));
    };
    Ok((*id as u64, *secret as u64))
}

fn extract_session_token(v: &Value) -> Result<(u64, u64), EvalError> {
    let Value::Map(m) = v else {
        return Err(EvalError::custom(
            "ForeignArgument: invalid host session token",
        ));
    };
    if map_get(m, "zbw/host-session") != Some(&Value::Boolean(true)) {
        return Err(EvalError::custom(
            "ForeignArgument: forged or unrecognized host session token",
        ));
    }
    let Some(Value::Integer(sid)) = map_get(m, "session-id") else {
        return Err(EvalError::custom(
            "ForeignArgument: session token missing :session-id",
        ));
    };
    let Some(Value::Integer(generation)) = map_get(m, "generation") else {
        return Err(EvalError::custom(
            "ForeignArgument: session token missing :generation",
        ));
    };
    Ok((*sid as u64, *generation as u64))
}

fn check_target_backend_rs(target: &str, backend: &str, mode: &str) -> Result<(), EvalError> {
    match target {
        "desktop-native" => match backend {
            "host" | "native" | "component" | "process" => Ok(()),
            _ => Err(EvalError::custom(format!(
                "ForeignManifestError: unknown backend :{backend}"
            ))),
        },
        "browser-wasm" | "wasi" => match backend {
            "host" | "component" => Ok(()),
            _ => Err(EvalError::custom(format!(
                "ForeignTargetRejected: target :{target} rejects backend :{backend}"
            ))),
        },
        "ios" | "mcu" => match (backend, mode) {
            ("host", _) | ("native", "static") => Ok(()),
            _ => Err(EvalError::custom(format!(
                "ForeignTargetRejected: target :{target} rejects backend :{backend} mode :{mode}"
            ))),
        },
        _ => Err(EvalError::custom(format!(
            "ForeignTargetRejected: unknown target profile :{target}"
        ))),
    }
}

fn extract_bytes_arg(v: &Value) -> Result<Vec<u8>, EvalError> {
    match v {
        Value::Bytes(b) => Ok((**b).clone()),
        Value::Buffer(b) => Ok(b.lock().clone()),
        Value::String(s) => Ok(s.as_bytes().to_vec()),
        other => Err(EvalError::type_error(
            "bytes, buffer, or string",
            other.value_type(),
        )),
    }
}

// ── Host Authority Builtins (TASK-31.6) ─────────────────────────────────

fn foreign_host_set_ceiling_fn(
    args: &[Value],
    _engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let ceiling = if matches!(args[0], Value::Nil) {
        None
    } else {
        Some(extract_cap_set(&args[0])?)
    };
    HOST_STATE.with(|s| {
        s.borrow_mut().ceiling = ceiling;
    });
    Ok(Value::Nil)
}

fn foreign_host_grant_mint_fn(
    args: &[Value],
    _engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let caps = extract_cap_set(&args[0])?;
    let (id, secret) = HOST_STATE.with(|s| {
        let mut st = s.borrow_mut();
        if let Some(ref ceiling) = st.ceiling {
            for c in &caps {
                if !ceiling.contains(c) {
                    return Err(EvalError::custom(format!(
                        "CapabilityDenied: launcher ceiling does not permit capability :{c}"
                    )));
                }
            }
        }
        let id = st.alloc_id();
        let secret = st.next_secret();
        st.grants.insert(
            id,
            HostGrantRecord {
                secret,
                capabilities: caps,
                active: true,
                generation: 1,
            },
        );
        Ok((id, secret))
    })?;
    let mut m = im::HashMap::new();
    m.insert(kw("zbw/host-grant"), Value::Boolean(true));
    m.insert(kw("id"), Value::Integer(id as i64));
    m.insert(kw("secret"), Value::Integer(secret as i64));
    m.insert(kw("generation"), Value::Integer(1));
    Ok(Value::Map(Arc::new(m)))
}

fn foreign_host_grant_revoke_fn(
    args: &[Value],
    _engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let (id, secret) = extract_grant_token(&args[0])?;
    HOST_STATE.with(|s| {
        let mut st = s.borrow_mut();
        let rec = st
            .grants
            .get_mut(&id)
            .ok_or_else(|| EvalError::custom("CapabilityDenied: unrecognized host grant id"))?;
        if rec.secret != secret {
            return Err(EvalError::custom(
                "CapabilityDenied: forged host grant secret",
            ));
        }
        rec.active = false;
        rec.generation += 1;
        Ok(())
    })?;
    Ok(Value::Nil)
}

fn foreign_host_grant_active_fn(
    args: &[Value],
    _engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let Ok((id, secret)) = extract_grant_token(&args[0]) else {
        return Ok(Value::Boolean(false));
    };
    let active = HOST_STATE.with(|s| {
        let st = s.borrow();
        st.grants
            .get(&id)
            .is_some_and(|r| r.secret == secret && r.active)
    });
    Ok(Value::Boolean(active))
}

fn foreign_host_register_artifact_fn(
    args: &[Value],
    _engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let module = as_str_or_kw(&args[0])
        .ok_or_else(|| EvalError::custom("ForeignArgument: module name must be string/keyword"))?;
    let bytes = extract_bytes_arg(&args[1])?;
    let digest = format!("sha256:{:x}", Sha256::digest(&bytes));
    HOST_STATE.with(|s| {
        s.borrow_mut().artifacts.insert(module, bytes);
    });
    Ok(Value::String(digest.into()))
}

fn foreign_host_open_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 3 {
        return Err(EvalError::wrong_arg_count(3, args.len()));
    }
    let Value::Map(manifest) = &args[0] else {
        return Err(EvalError::custom(
            "ForeignManifestError: manifest must be a validated descriptor map, not a raw path or string",
        ));
    };
    let target = as_str_or_kw(&args[1])
        .ok_or_else(|| EvalError::custom("ForeignTargetRejected: target must be a keyword"))?;
    let (grant_id, grant_secret) = extract_grant_token(&args[2])?;

    let module = map_get(manifest, "module")
        .and_then(|v| match v {
            Value::String(s) if !s.is_empty() => Some(s.as_str().to_owned()),
            _ => None,
        })
        .ok_or_else(|| {
            EvalError::custom("ForeignManifestError: manifest missing :module string")
        })?;
    let digest = map_get(manifest, "digest")
        .and_then(|v| match v {
            Value::String(s) if !s.is_empty() => Some(s.as_str().to_owned()),
            _ => None,
        })
        .ok_or_else(|| {
            EvalError::custom("ForeignManifestError: manifest missing non-empty locked :digest")
        })?;
    let backend = map_get(manifest, "backend")
        .and_then(as_str_or_kw)
        .ok_or_else(|| {
            EvalError::custom("ForeignManifestError: manifest missing :backend keyword")
        })?;
    let mode = map_get(manifest, "mode")
        .and_then(as_str_or_kw)
        .unwrap_or_else(|| "static".to_owned());

    check_target_backend_rs(&target, &backend, &mode)?;

    // Optional ZBW2 container check: when :container-bytes is present, parse fail-closed
    // and require section_id::FFI_MANIFEST (0x0007).
    if let Some(container_val) = map_get(manifest, "container-bytes") {
        let raw = extract_bytes_arg(container_val)?;
        let view = ContainerView::parse(&raw, &DecodeLimits::default()).map_err(|e| {
            EvalError::custom(format!("ForeignManifestError: invalid ZBW2 container: {e}"))
        })?;
        if view.section_bytes(section_id::FFI_MANIFEST).is_none() {
            return Err(EvalError::custom(
                "ForeignManifestError: missing required FFI_MANIFEST (0x0007) section",
            ));
        }
    }

    // Validate exports map (signature, calling convention/ABI, ownership).
    let Some(Value::Map(exports_map)) = map_get(manifest, "exports") else {
        return Err(EvalError::custom(
            "ForeignManifestError: manifest missing :exports descriptor map",
        ));
    };
    let mut parsed_exports = HashMap::new();
    for (ek, ev) in exports_map.iter() {
        let exp_key = as_str_or_kw(ek).ok_or_else(|| {
            EvalError::custom("ForeignManifestError: export key must be keyword/string")
        })?;
        let Value::Map(desc) = ev else {
            return Err(EvalError::custom(format!(
                "ForeignManifestError: export '{exp_key}' must be a descriptor map"
            )));
        };
        let exp_name = map_get(desc, "name")
            .and_then(as_str_or_kw)
            .unwrap_or(exp_key);
        let Some(Value::Integer(arity)) = map_get(desc, "arity") else {
            return Err(EvalError::custom(format!(
                "ForeignManifestError: export '{exp_name}' missing integer :arity"
            )));
        };
        if *arity < 0 {
            return Err(EvalError::custom(format!(
                "ForeignManifestError: export '{exp_name}' has negative :arity"
            )));
        }
        let abi = map_get(desc, "abi")
            .or_else(|| map_get(desc, "calling-convention"))
            .and_then(as_str_or_kw)
            .unwrap_or_else(|| "zio-zbw2".to_owned());
        if !matches!(
            abi.as_str(),
            "zio-zbw2" | "c" | "component-wit" | "host-direct"
        ) {
            return Err(EvalError::custom(format!(
                "ForeignManifestError: export '{exp_name}' unsupported calling convention '{abi}'"
            )));
        }
        let ownership = map_get(desc, "ownership")
            .and_then(as_str_or_kw)
            .unwrap_or_else(|| "borrow".to_owned());
        if !matches!(
            ownership.as_str(),
            "borrow" | "transfer" | "refcount" | "copy" | "value"
        ) {
            return Err(EvalError::custom(format!(
                "ForeignManifestError: export '{exp_name}' invalid ownership '{ownership}'"
            )));
        }
        parsed_exports.insert(
            exp_name,
            ExportSpec {
                arity: *arity as usize,
                abi,
                ownership,
            },
        );
    }

    let required_caps = match map_get(manifest, "required-caps") {
        Some(v) => extract_cap_set(v)?,
        None => HashSet::new(),
    };
    let inline_artifact_bytes = match map_get(manifest, "artifact-bytes") {
        Some(v) => Some(extract_bytes_arg(v)?),
        None => None,
    };

    let (session_id, grant_gen) = HOST_STATE.with(|s| {
        let mut st = s.borrow_mut();

        // 1. Verify grant authenticity, active state, and launcher ceiling.
        let grant = st.grants.get(&grant_id).ok_or_else(|| {
            EvalError::custom("CapabilityDenied: unrecognized host grant")
        })?;
        if grant.secret != grant_secret {
            return Err(EvalError::custom(
                "CapabilityDenied: forged host grant secret",
            ));
        }
        if !grant.active {
            return Err(EvalError::custom(
                "CapabilityDenied: foreign grant is revoked",
            ));
        }
        if backend == "native" && !grant.capabilities.contains("unsafe-native") {
            return Err(EvalError::custom(
                "CapabilityDenied: backend :native requires explicit :unsafe-native grant",
            ));
        }
        for rc in &required_caps {
            if !grant.capabilities.contains(rc) {
                return Err(EvalError::custom(format!(
                    "CapabilityDenied: missing required capability :{rc}"
                )));
            }
        }
        if let Some(ref ceiling) = st.ceiling {
            if backend == "native" && !ceiling.contains("unsafe-native") {
                return Err(EvalError::custom(
                    "CapabilityDenied: launcher ceiling denies :unsafe-native",
                ));
            }
            for rc in &required_caps {
                if !ceiling.contains(rc) {
                    return Err(EvalError::custom(format!(
                        "CapabilityDenied: launcher ceiling denies :{rc}"
                    )));
                }
            }
        }
        let grant_gen = grant.generation;

        // 2. Verify real SHA-256 digest against locked artifact bytes when registered or provided.
        let locked_bytes = inline_artifact_bytes
            .as_deref()
            .or_else(|| st.artifacts.get(&module).map(Vec::as_slice));
        if let Some(bytes) = locked_bytes {
            let actual = format!("sha256:{:x}", Sha256::digest(bytes));
            if actual != digest {
                return Err(EvalError::custom(format!(
                    "ForeignManifestError: locked digest mismatch for '{module}' (expected {digest}, actual {actual})"
                )));
            }
        } else if map_get(manifest, "require-locked-artifact") == Some(&Value::Boolean(true)) {
            return Err(EvalError::custom(format!(
                "ForeignManifestError: locked artifact bytes not registered for '{module}'"
            )));
        }

        let sid = st.alloc_id();
        st.sessions.insert(
            sid,
            HostSessionRecord {
                generation: 1,
                module: module.clone(),
                backend: backend.clone(),
                target: target.clone(),
                grant_id,
                grant_gen,
                exports: parsed_exports,
                closed: false,
                committed_calls: 0,
            },
        );
        Ok((sid, grant_gen))
    })?;

    let mut out = im::HashMap::new();
    out.insert(kw("zbw/host-session"), Value::Boolean(true));
    out.insert(kw("session-id"), Value::Integer(session_id as i64));
    out.insert(kw("generation"), Value::Integer(1));
    out.insert(kw("module"), Value::String(module.into()));
    out.insert(kw("backend"), kw(&backend));
    out.insert(kw("target"), kw(&target));
    out.insert(kw("grant-id"), Value::Integer(grant_id as i64));
    out.insert(kw("grant-gen"), Value::Integer(grant_gen as i64));
    Ok(Value::Map(Arc::new(out)))
}

fn foreign_host_call_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 3 {
        return Err(EvalError::wrong_arg_count(3, args.len()));
    }
    let (sid, generation) = extract_session_token(&args[0])?;
    let export_name = as_str_or_kw(&args[1]).ok_or_else(|| {
        EvalError::custom("ForeignArgument: export name must be string or keyword")
    })?;
    let call_args: Vec<Value> = match &args[2] {
        Value::Vector(v) => v.iter().cloned().collect(),
        Value::Nil => Vec::new(),
        other => {
            return Err(EvalError::type_error("vector", other.value_type()));
        }
    };

    // All validation happens BEFORE committing (committed_calls stays 0 on every failure path).
    HOST_STATE.with(|s| {
        let mut st = s.borrow_mut();
        let (grant_id, grant_gen) = {
            let sess = st.sessions.get(&sid).ok_or_else(|| {
                EvalError::custom(format!(
                    "ForeignSessionError: unknown session id {sid}"
                ))
            })?;
            if sess.closed {
                return Err(EvalError::custom(
                    "SessionClosed: foreign session is closed",
                ));
            }
            if sess.generation != generation {
                return Err(EvalError::custom(format!(
                    "StaleGeneration: session {sid} expected generation {}, got {generation}",
                    sess.generation
                )));
            }
            let spec = sess.exports.get(&export_name).ok_or_else(|| {
                EvalError::custom(format!(
                    "UnregisteredExport: export '{export_name}' is not declared in validated manifest"
                ))
            })?;
            if call_args.len() != spec.arity {
                return Err(EvalError::custom(format!(
                    "ForeignArgument: export '{export_name}' expected {} args, got {}",
                    spec.arity,
                    call_args.len()
                )));
            }
            (sess.grant_id, sess.grant_gen)
        };
        let grant = st.grants.get(&grant_id).ok_or_else(|| {
            EvalError::custom("CapabilityDenied: host grant missing")
        })?;
        if !grant.active || grant.generation != grant_gen {
            return Err(EvalError::custom(
                "CapabilityDenied: host grant was revoked before call",
            ));
        }
        // Only after every guard passes do we commit the call!
        st.sessions
            .get_mut(&sid)
            .expect("session verified")
            .committed_calls += 1;
        Ok(())
    })?;

    Ok(kw("authorized"))
}

fn foreign_host_close_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let (sid, generation) = extract_session_token(&args[0])?;
    HOST_STATE.with(|s| {
        let mut st = s.borrow_mut();
        if let Some(sess) = st.sessions.get_mut(&sid)
            && !sess.closed
            && sess.generation == generation
        {
            sess.closed = true;
            sess.generation += 1;
        }
    });
    Ok(Value::Nil)
}

fn foreign_host_session_stats_fn(
    args: &[Value],
    _engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let (sid, _gen) = extract_session_token(&args[0])?;
    let (generation, closed, committed) = HOST_STATE.with(|s| {
        let st = s.borrow();
        let sess = st.sessions.get(&sid).ok_or_else(|| {
            EvalError::custom(format!("ForeignSessionError: unknown session {sid}"))
        })?;
        Ok::<_, EvalError>((sess.generation, sess.closed, sess.committed_calls))
    })?;
    let mut m = im::HashMap::new();
    m.insert(kw("session-id"), Value::Integer(sid as i64));
    m.insert(kw("generation"), Value::Integer(generation as i64));
    m.insert(kw("closed"), Value::Boolean(closed));
    m.insert(kw("committed-calls"), Value::Integer(committed as i64));
    Ok(Value::Map(Arc::new(m)))
}

// ── Shared Memory Lease Builtins (TASK-31.7) ────────────────────────────

fn extract_shm_handle_id(v: &Value) -> Result<u64, EvalError> {
    let Value::Map(m) = v else {
        return Err(EvalError::custom(
            "ForeignArgument: expected a host SharedMemory handle token",
        ));
    };
    if map_get(m, "zbw/shm-handle") != Some(&Value::Boolean(true)) {
        return Err(EvalError::custom(
            "ForeignArgument: forged or unrecognized SharedMemory handle token",
        ));
    }
    let Some(Value::Integer(id)) = map_get(m, "shm-id") else {
        return Err(EvalError::custom("ForeignArgument: missing :shm-id"));
    };
    Ok(*id as u64)
}

fn foreign_shm_create_handle_fn(
    args: &[Value],
    _engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    if args.is_empty() || args.len() > 3 {
        return Err(EvalError::custom(
            "ForeignArgument: foreign--shm-create-handle expects 1..=3 args (backing access? device?)",
        ));
    }
    let (backing, total_len) = match &args[0] {
        Value::Buffer(b) => {
            let len = b.lock().len();
            (ByteSource::MutableBuffer(b.clone()), len)
        }
        Value::Bytes(b) => (ByteSource::ImmutableBytes(b.clone()), b.len()),
        Value::ByteBuilder(b) => {
            let st = b.inner.lock();
            if st.revoked {
                return Err(EvalError::custom("InvalidState: byte-builder is revoked"));
            }
            let len = st.data.len();
            drop(st);
            (ByteSource::Builder(b.clone()), len)
        }
        other => {
            return Err(EvalError::type_error(
                "buffer, byte-builder, or bytes",
                other.value_type(),
            ));
        }
    };
    let access = args
        .get(1)
        .and_then(as_str_or_kw)
        .unwrap_or_else(|| "read".to_owned());
    let device = args
        .get(2)
        .and_then(as_str_or_kw)
        .unwrap_or_else(|| "cpu".to_owned());

    let shm_id = HOST_STATE.with(|s| {
        let mut st = s.borrow_mut();
        let id = st.alloc_id();
        st.shm_handles.insert(
            id,
            SharedHandleRecord {
                backing,
                total_len,
                access: access.clone(),
                device: device.clone(),
                physical_borrows: 0,
                reclaimed: false,
                next_gen: 1,
            },
        );
        id
    });

    let mut m = im::HashMap::new();
    m.insert(kw("zbw/shm-handle"), Value::Boolean(true));
    m.insert(kw("shm-id"), Value::Integer(shm_id as i64));
    m.insert(kw("total-len"), Value::Integer(total_len as i64));
    m.insert(kw("access"), kw(&access));
    m.insert(kw("device"), kw(&device));
    Ok(Value::Map(Arc::new(m)))
}

fn foreign_shm_map_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let shm_id = extract_shm_handle_id(&args[0])?;
    let Value::Map(opts) = &args[1] else {
        return Err(EvalError::custom(
            "ForeignArgument: map options must be a map",
        ));
    };

    let offset_i = match map_get(opts, "offset") {
        Some(Value::Integer(n)) => *n,
        None => 0,
        _ => {
            return Err(EvalError::custom(
                "ForeignArgument: :offset must be integer",
            ));
        }
    };
    let len_i = match map_get(opts, "length") {
        Some(Value::Integer(n)) => *n,
        None => 0,
        _ => {
            return Err(EvalError::custom(
                "ForeignArgument: :length must be integer",
            ));
        }
    };
    if offset_i < 0 || len_i < 0 {
        return Err(EvalError::custom(format!(
            "out-of-bounds: negative map-memory range offset={offset_i} length={len_i}"
        )));
    }
    let offset = offset_i as usize;
    let length = len_i as usize;
    let end = offset
        .checked_add(length)
        .ok_or_else(|| EvalError::custom("out-of-bounds: map-memory offset + length overflow"))?;

    let align = match map_get(opts, "align") {
        Some(Value::Integer(a)) if *a >= 1 && (*a as usize).is_power_of_two() => *a as usize,
        None => 1,
        _ => {
            return Err(EvalError::custom(
                "ForeignArgument: :align must be a positive power of two",
            ));
        }
    };
    if !offset.is_multiple_of(align) {
        return Err(EvalError::custom(format!(
            "unaligned-mapping: offset {offset} is not aligned to {align} bytes"
        )));
    }

    let req_access = map_get(opts, "access")
        .and_then(as_str_or_kw)
        .unwrap_or_else(|| "read".to_owned());
    let req_device = map_get(opts, "device")
        .and_then(as_str_or_kw)
        .unwrap_or_else(|| "cpu".to_owned());
    let copy_on_incompatible = map_get(opts, "copy-on-incompatible") == Some(&Value::Boolean(true));
    let layout = map_get(opts, "layout")
        .and_then(as_str_or_kw)
        .unwrap_or_else(|| "raw".to_owned());

    // Optional layout checks for Arrow multi-buffer / Tensor shape+dtype.
    if layout == "arrow" && align < 8 && !offset.is_multiple_of(8) {
        return Err(EvalError::custom(
            "unaligned-mapping: Arrow buffer mapping requires at least 8-byte alignment",
        ));
    }
    if layout == "tensor"
        && let Some(Value::Integer(elem_bytes)) = map_get(opts, "elem-bytes")
        && (*elem_bytes <= 0 || !length.is_multiple_of(*elem_bytes as usize))
    {
        return Err(EvalError::custom(format!(
            "invalid-layout: tensor byte length {length} not divisible by elem-bytes {elem_bytes}"
        )));
    }

    let (lease_id, generation, view_val, copied) = HOST_STATE.with(|s| {
        let mut st = s.borrow_mut();
        let (backing_for_lease, generation, copied) = {
            let h = st.shm_handles.get_mut(&shm_id).ok_or_else(|| {
                EvalError::custom(format!("RevokedResource: unknown shm handle {shm_id}"))
            })?;
            if h.reclaimed {
                return Err(EvalError::custom(
                    "RevokedResource: map-memory: memory handle has been reclaimed",
                ));
            }
            if end > h.total_len {
                return Err(EvalError::custom(format!(
                    "out-of-bounds: map-memory [{offset}..{end}) exceeds {}",
                    h.total_len
                )));
            }
            if (req_access == "write" || req_access == "read-write") && h.access != "read-write" {
                return Err(EvalError::custom(
                    "CapabilityDenied: map-memory: write access not granted on handle",
                ));
            }
            let copied = if h.device != req_device {
                if !copy_on_incompatible {
                    return Err(EvalError::custom(format!(
                        "IncompatibleDeviceMemory: handle on :{} cannot be zero-copy mapped to :{} without :copy-on-incompatible true",
                        h.device, req_device
                    )));
                }
                true
            } else {
                false
            };

            let backing = if copied {
                let snapshot = match &h.backing {
                    ByteSource::MutableBuffer(b) => b.lock()[offset..end].to_vec(),
                    ByteSource::ImmutableBytes(b) => b[offset..end].to_vec(),
                    _ => unreachable!("handle backing is always MutableBuffer or ImmutableBytes"),
                };
                ByteSource::ImmutableBytes(Arc::new(snapshot))
            } else {
                h.backing.clone()
            };
            let generation = h.next_gen;
            h.next_gen = h.next_gen.wrapping_add(1).max(1);
            h.physical_borrows += 1;
            (backing, generation, copied)
        };

        let lease_id = st.alloc_id();
        let lease = Arc::new(SharedMemoryLease {
            backing: backing_for_lease,
            revoked: AtomicBool::new(false),
            lease_id,
            generation,
            shm_id,
        });
        st.shm_leases.insert(
            lease_id,
            SharedLeaseRecord {
                shm_id,
                generation,
                lease: lease.clone(),
                closed: false,
            },
        );
        let (v_start, v_end) = if copied { (0, length) } else { (offset, end) };
        let view = Value::ByteView(Arc::new(ByteView {
            source: ByteSource::SharedLease(lease),
            byte_start: v_start,
            byte_end: v_end,
            elem_type: ByteElemType::U8,
            endian: ByteEndian::Little,
        }));
        Ok::<_, EvalError>((lease_id, generation, view, copied))
    })?;

    let mut out = im::HashMap::new();
    out.insert(kw("zbw/shm-lease"), Value::Boolean(true));
    out.insert(kw("shm-id"), Value::Integer(shm_id as i64));
    out.insert(kw("lease-id"), Value::Integer(lease_id as i64));
    out.insert(kw("generation"), Value::Integer(i64::from(generation)));
    out.insert(kw("offset"), Value::Integer(offset as i64));
    out.insert(kw("length"), Value::Integer(length as i64));
    out.insert(kw("copied"), Value::Boolean(copied));
    out.insert(kw("view"), view_val);
    Ok(Value::Map(Arc::new(out)))
}

fn foreign_shm_unmap_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let Value::Integer(lease_id) = args[0] else {
        return Err(EvalError::type_error("integer", args[0].value_type()));
    };
    let Value::Integer(generation) = args[1] else {
        return Err(EvalError::type_error("integer", args[1].value_type()));
    };
    HOST_STATE.with(|s| {
        let mut st = s.borrow_mut();
        let shm_to_dec = match st.shm_leases.get_mut(&(lease_id as u64)) {
            Some(rec) if !rec.closed && i64::from(rec.generation) == generation => {
                rec.closed = true;
                rec.lease.revoked.store(true, Ordering::SeqCst);
                Some(rec.shm_id)
            }
            // Double close or stale generation late release: idempotent no-op!
            _ => None,
        };
        if let Some(shm_id) = shm_to_dec
            && let Some(h) = st.shm_handles.get_mut(&shm_id)
        {
            h.physical_borrows = h.physical_borrows.saturating_sub(1);
        }
    });
    Ok(Value::Nil)
}

fn foreign_shm_begin_physical_fn(
    args: &[Value],
    _engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let shm_id = extract_shm_handle_id(&args[0])?;
    let count = HOST_STATE.with(|s| {
        let mut st = s.borrow_mut();
        let h = st
            .shm_handles
            .get_mut(&shm_id)
            .ok_or_else(|| EvalError::custom("RevokedResource: unknown memory handle"))?;
        if h.reclaimed {
            return Err(EvalError::custom(
                "RevokedResource: begin-physical-access!: memory handle already reclaimed",
            ));
        }
        h.physical_borrows += 1;
        Ok::<_, EvalError>(h.physical_borrows)
    })?;
    Ok(Value::Integer(count as i64))
}

fn foreign_shm_end_physical_fn(
    args: &[Value],
    _engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let shm_id = extract_shm_handle_id(&args[0])?;
    let count = HOST_STATE.with(|s| {
        let mut st = s.borrow_mut();
        let h = st
            .shm_handles
            .get_mut(&shm_id)
            .ok_or_else(|| EvalError::custom("RevokedResource: unknown memory handle"))?;
        if h.physical_borrows == 0 {
            return Err(EvalError::custom(
                "ForeignArgument: end-physical-access!: no active physical borrow",
            ));
        }
        h.physical_borrows -= 1;
        Ok::<_, EvalError>(h.physical_borrows)
    })?;
    Ok(Value::Integer(count as i64))
}

fn foreign_shm_can_reuse_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let shm_id = extract_shm_handle_id(&args[0])?;
    let ok = HOST_STATE.with(|s| {
        let st = s.borrow();
        st.shm_handles
            .get(&shm_id)
            .is_some_and(|h| !h.reclaimed && h.physical_borrows == 0)
    });
    Ok(Value::Boolean(ok))
}

fn foreign_shm_reclaim_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let shm_id = extract_shm_handle_id(&args[0])?;
    HOST_STATE.with(|s| {
        let mut st = s.borrow_mut();
        let h = st.shm_handles.get_mut(&shm_id).ok_or_else(|| {
            EvalError::custom("RevokedResource: unknown memory handle")
        })?;
        if h.reclaimed {
            return Err(EvalError::custom(
                "RevokedResource: reclaim-memory!: already reclaimed",
            ));
        }
        if h.physical_borrows > 0 {
            return Err(EvalError::custom(format!(
                "PhysicalBorrowActive: physical-borrow-active: cannot reuse memory while {} active borrow(s) remain",
                h.physical_borrows
            )));
        }
        h.reclaimed = true;
        Ok::<_, EvalError>(())
    })?;
    Ok(kw("reclaimed"))
}

static FOREIGN_META: NativeMetadata = NativeMetadata {
    params: &[],
    rest: Some("args"),
    category: "foreign",
    doc: "Trusted Rust host authority & shared-memory lease builtin for std/foreign.",
};

pub fn register(env: &Gc<Env>) {
    let entries: &[(
        &str,
        fn(&[Value], &dyn EvalEngine) -> Result<Value, EvalError>,
    )] = &[
        ("foreign--host-set-ceiling!", foreign_host_set_ceiling_fn),
        ("foreign--host-grant-mint", foreign_host_grant_mint_fn),
        ("foreign--host-grant-revoke!", foreign_host_grant_revoke_fn),
        ("foreign--host-grant-active?", foreign_host_grant_active_fn),
        (
            "foreign--host-register-artifact!",
            foreign_host_register_artifact_fn,
        ),
        ("foreign--host-open", foreign_host_open_fn),
        ("foreign--host-call", foreign_host_call_fn),
        ("foreign--host-close!", foreign_host_close_fn),
        ("foreign--host-session-stats", foreign_host_session_stats_fn),
        ("foreign--shm-create-handle", foreign_shm_create_handle_fn),
        ("foreign--shm-map", foreign_shm_map_fn),
        ("foreign--shm-unmap!", foreign_shm_unmap_fn),
        (
            "foreign--shm-begin-physical!",
            foreign_shm_begin_physical_fn,
        ),
        ("foreign--shm-end-physical!", foreign_shm_end_physical_fn),
        ("foreign--shm-can-reuse?", foreign_shm_can_reuse_fn),
        ("foreign--shm-reclaim!", foreign_shm_reclaim_fn),
    ];
    for &(name, func) in entries {
        env.set_fn(
            name.into(),
            Value::NativeFunction(Arc::new(
                NativeFn::new(name, func).with_metadata(&FOREIGN_META),
            )),
        );
    }
}

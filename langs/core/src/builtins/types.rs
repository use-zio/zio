//! ADR-093 Stage 1 (L1): first-class type descriptors and the unified
//! judgment primitives.
//!
//! A type descriptor is a first-class ZOS object — an instance of the
//! builtin `Type` class carrying an internal `kind` keyword and a `parts`
//! vector (private state; the public surface is the judgment primitives and
//! the `type-kind` / `type-parts` reflection). Descriptors therefore ride
//! the ordinary ZOS instance/class image channel unchanged and keep stable
//! identity across a save/restore roundtrip.
//!
//! The judgment primitives (`type?`, `check-type`) additionally accept the
//! *literal syntax* of a type: a quoted class-name symbol or a quoted
//! combinator form (`(Or Integer String)`, `(Vector Port)`, …). Forms are
//! interpreted structurally by the same kernel; `Where` predicate forms are
//! evaluated in the ambient environment at judgment time. `deftype` is the
//! definition-site capture: its predicate forms are evaluated once, when
//! the named `Type` object is built.
//!
//! Leaf comparison follows the actual `Value` variant mapping
//! (`value_class_name`): BigInt ∈ Integer, Rational/Complex/Float distinct.
//! An unresolvable leaf name is a typed refusal, never a silent `false`
//! (ADR-093 §2: 不默许错误).

use std::cell::RefCell;
use std::collections::HashMap as StdHashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};

use crate::env::Env;
use crate::error::EvalError;
use crate::gc::Gc;
use crate::special::TailResult;
use crate::value::{NativeFn, NativeMetadata, Value, ZosInstance};
use crate::zos::object::{ClassRef, ObjectFlags};

/// Nesting ceiling for descriptor interpretation: deeper structures are a
/// malformed descriptor, not a stack hazard.
const MAX_DEPTH: u32 = 64;

// ── R-ZOS-11: Epoch-bound O(1) persistent container type-witness cache ──

/// Global monotonic invalidation epoch for persistent container type witnesses.
/// Advanced whenever any class (`defclass` / `update-class`), instance class
/// (`change-class`), protocol extension (`extend-protocol`), or named type
/// (`deftype`) changes, immediately retiring all cached container witnesses.
static TYPE_WITNESS_EPOCH: AtomicU64 = AtomicU64::new(1);

/// Current global type-witness epoch.
pub fn type_witness_epoch() -> u64 {
    TYPE_WITNESS_EPOCH.load(Ordering::Acquire)
}

/// Advance the global type-witness epoch, invalidating cached container witnesses.
pub fn bump_type_witness_epoch() {
    TYPE_WITNESS_EPOCH.fetch_add(1, Ordering::AcqRel);
}

const WITNESS_CACHE_MAX: usize = 2048;

enum ContainerWeak {
    Vector(Weak<im::Vector<Value>>),
    List(Weak<crate::ListPair>),
    Set(Weak<crate::value::SetValue>),
    Map(Weak<im::HashMap<Value, Value>>),
}

impl ContainerWeak {
    fn is_alive(&self) -> bool {
        match self {
            Self::Vector(w) => w.strong_count() > 0,
            Self::List(w) => w.strong_count() > 0,
            Self::Set(w) => w.strong_count() > 0,
            Self::Map(w) => w.strong_count() > 0,
        }
    }
}

struct WitnessEntry {
    weak: ContainerWeak,
    matched: bool,
}

#[derive(Default)]
struct WitnessCache {
    epoch: u64,
    entries: StdHashMap<(usize, String), WitnessEntry>,
    hits: u64,
    misses: u64,
}

thread_local! {
    static WITNESS_CACHE: RefCell<WitnessCache> = RefCell::new(WitnessCache::default());
}

/// Diagnostic counters `(hits, misses)` for the current thread's persistent
/// container type-witness cache (used by R-ZOS-11 contract tests).
pub fn type_witness_cache_stats() -> (u64, u64) {
    WITNESS_CACHE.with(|c| {
        let c = c.borrow();
        (c.hits, c.misses)
    })
}

/// Reset the current thread's type-witness cache counters and entries.
pub fn reset_type_witness_cache_stats() {
    WITNESS_CACHE.with(|c| {
        let mut c = c.borrow_mut();
        c.entries.clear();
        c.hits = 0;
        c.misses = 0;
    });
}

fn witness_cache_get(container_ptr: usize, type_key: &str, epoch: u64) -> Option<bool> {
    WITNESS_CACHE.with(|c| {
        let mut c = c.borrow_mut();
        if c.epoch != epoch {
            c.entries.clear();
            c.epoch = epoch;
            c.misses += 1;
            return None;
        }
        // Lookup without allocating a new String when possible via linear key
        // check? HashMap requires &(usize, String), so allocate key only on lookup.
        let key = (container_ptr, type_key.to_string());
        if let Some(entry) = c.entries.get(&key) {
            if entry.weak.is_alive() {
                let matched = entry.matched;
                c.hits += 1;
                return Some(matched);
            }
            c.entries.remove(&key);
        }
        c.misses += 1;
        None
    })
}

fn witness_cache_put(
    container_ptr: usize,
    type_key: String,
    epoch: u64,
    weak: ContainerWeak,
    matched: bool,
) {
    if type_witness_epoch() != epoch {
        return;
    }
    WITNESS_CACHE.with(|c| {
        let mut c = c.borrow_mut();
        if c.epoch != epoch {
            c.entries.clear();
            c.epoch = epoch;
        } else if c.entries.len() >= WITNESS_CACHE_MAX {
            c.entries.retain(|_, v| v.weak.is_alive());
            if c.entries.len() >= WITNESS_CACHE_MAX {
                c.entries.clear();
            }
        }
        c.entries
            .insert((container_ptr, type_key), WitnessEntry { weak, matched });
    });
}

/// Build a canonical, environment-independent key for a pure structural type
/// descriptor. Returns `None` if the descriptor contains a `Where` predicate
/// (which may have side effects or inspect mutable state) or any uncacheable
/// construct, guaranteeing impure predicates are never bypassed.
fn canonical_descriptor_key(
    desc: &Value,
    engine: &dyn crate::context::EvalEngine,
    depth: u32,
) -> Option<String> {
    if depth > MAX_DEPTH {
        return None;
    }
    match desc {
        Value::Symbol(name) => {
            if *name == "Any" || *name == "Never" || BUILTIN_LEAF_NAMES.contains(&name.as_str()) {
                return Some(format!("B:{name}"));
            }
            let bound = engine.env().get(name)?;
            canonical_descriptor_key(&bound, engine, depth + 1)
        }
        Value::List(lp) if lp.tail.is_none() => {
            let Value::Symbol(head) = lp.items.front()? else {
                return None;
            };
            let parts: im::Vector<Value> = lp.items.iter().skip(1).cloned().collect();
            let kind = head_kind(head);
            canonical_kind_key(&kind, &parts, engine, depth + 1)
        }
        Value::Object(cell) => {
            if let Some(inst) = as_type_instance(desc) {
                let kind = descriptor_kind_of(inst).ok()?;
                let parts = descriptor_parts_of(inst).ok()?;
                return canonical_kind_key(&kind, &parts, engine, depth + 1);
            }
            let flags = cell.inner().header().flags;
            if flags.contains(ObjectFlags::CLASS_OBJECT) {
                let addr = &**cell as *const crate::value::ObjectCell as usize;
                return Some(format!("C:{}:{addr:x}", cell.inner().header().class.name));
            }
            if flags.contains(ObjectFlags::PROTOCOL_OBJECT) {
                let addr = &**cell as *const crate::value::ObjectCell as usize;
                return Some(format!("P:{addr:x}"));
            }
            None
        }
        _ => None,
    }
}

fn canonical_primitive_key(v: &Value) -> Option<String> {
    match v {
        Value::Nil => Some("nil".to_string()),
        Value::Boolean(b) => Some(format!("b:{b}")),
        Value::Integer(n) => Some(format!("i:{n}")),
        Value::Float(f) => Some(format!("f:{:x}", f.to_bits())),
        Value::String(s) => Some(format!("s:{}:{s}", s.len())),
        Value::Symbol(s) => Some(format!("y:{s}")),
        Value::Keyword(k) => Some(format!("k:{k}")),
        Value::Char(c) => Some(format!("c:{}", *c as u32)),
        _ => None,
    }
}

fn canonical_kind_key(
    kind: &str,
    parts: &im::Vector<Value>,
    engine: &dyn crate::context::EvalEngine,
    depth: u32,
) -> Option<String> {
    if depth > MAX_DEPTH {
        return None;
    }
    match kind {
        "where" => None, // Never cache user predicates
        "named" => {
            let Value::Symbol(name) = parts.front()? else {
                return None;
            };
            let inner = canonical_descriptor_key(parts.get(1)?, engine, depth + 1)?;
            Some(format!("N:{name}({inner})"))
        }
        "one-of" => {
            let mut buf = String::from("one-of(");
            for (i, p) in parts.iter().enumerate() {
                if i > 0 {
                    buf.push(',');
                }
                buf.push_str(&canonical_primitive_key(p)?);
            }
            buf.push(')');
            Some(buf)
        }
        "map-shape" => {
            let Value::Map(shape_entries) = parts.front()? else {
                return None;
            };
            let mut pairs: Vec<(String, String)> = Vec::with_capacity(shape_entries.len());
            for (k, v) in shape_entries.iter() {
                let kk = canonical_primitive_key(k)?;
                let vk = canonical_descriptor_key(v, engine, depth + 1)?;
                pairs.push((kk, vk));
            }
            pairs.sort_by(|a, b| a.0.cmp(&b.0));
            let mut buf = String::from("map-shape(");
            for (i, (kk, vk)) in pairs.into_iter().enumerate() {
                if i > 0 {
                    buf.push(',');
                }
                buf.push_str(&kk);
                buf.push('=');
                buf.push_str(&vk);
            }
            buf.push(')');
            Some(buf)
        }
        "fn" => {
            let sig = parse_fn_signature(parts).ok()?;
            Some(format!("fn({})", sig.args.len()))
        }
        "or" | "and" | "not" | "optional" | "vector" | "list" | "set" | "map" | "tuple" => {
            let mut buf = String::from(kind);
            buf.push('(');
            for (i, p) in parts.iter().enumerate() {
                if i > 0 {
                    buf.push(',');
                }
                buf.push_str(&canonical_descriptor_key(p, engine, depth + 1)?);
            }
            buf.push(')');
            Some(buf)
        }
        _ => None,
    }
}

fn check_container_witness<F>(
    container_ptr: usize,
    weak: impl FnOnce() -> ContainerWeak,
    kind: &str,
    parts: &im::Vector<Value>,
    engine: &dyn crate::context::EvalEngine,
    compute: F,
) -> Result<bool, EvalError>
where
    F: FnOnce() -> Result<bool, EvalError>,
{
    let Some(type_key) = canonical_kind_key(kind, parts, engine, 0) else {
        return compute();
    };
    let epoch = type_witness_epoch();
    if let Some(hit) = witness_cache_get(container_ptr, &type_key, epoch) {
        return Ok(hit);
    }
    let matched = compute()?;
    witness_cache_put(container_ptr, type_key, epoch, weak(), matched);
    Ok(matched)
}

/// The leaf class names a symbol may name (the ADR-089 nominal list plus
/// the remaining runtime classes). A leaf outside this set resolves through
/// the environment (user class or `deftype` name) or is a typed refusal.
const BUILTIN_LEAF_NAMES: &[&str] = &[
    "Nil",
    "Boolean",
    "Integer",
    "Float",
    "Rational",
    "Complex",
    "String",
    "Symbol",
    "Keyword",
    "Buffer",
    "Character",
    "List",
    "Vector",
    "Map",
    "Set",
    "Function",
    "NativeFunction",
    "Macro",
    "Condition",
    "Package",
    "Future",
    "Channel",
    "Continuation",
    "OpaqueHandle",
    "TObject",
];

// ── Descriptor construction ──────────────────────────────────────

/// The kernel `Type` class owns no slots; the descriptor payload lives in
/// the instance's private slot map (a real image roundtrip proves that
/// survives — see the type algebra contract).
/// The canonical kernel class of this session's runtime heap, by name.
/// One shared `Gc<Class>` per thread heap (the runtime boundary is one
/// heap per thread): every descriptor/protocol object of a run points at
/// the SAME class identity, so image restore can rebind onto it and a
/// user `defclass Type` cannot stand in for the kernel class (the
/// `TYPE_DESCRIPTOR` / `PROTOCOL_OBJECT` header flags, not the name, are
/// what the kernel checks).
pub fn kernel_class(name: &'static str) -> ClassRef {
    thread_local! {
        static KERNEL_CLASSES: std::cell::RefCell<std::collections::HashMap<&'static str, ClassRef>> =
            std::cell::RefCell::new(std::collections::HashMap::new());
    }
    KERNEL_CLASSES.with(|cache| {
        if let Some(class) = cache.borrow().get(name) {
            return class.clone();
        }
        let class = Gc::new(crate::zos::object::Class {
            shared: Default::default(),
            metaclass: Default::default(),
            sealed: false,
            version: None,
            doc: Default::default(),
            name: name.into(),
            superclasses: Vec::new(),
            slots: Vec::new(),
            cpl: vec![name.into()],
        });
        cache.borrow_mut().insert(name, class.clone());
        class
    })
}

/// The canonical kernel `Type` class every descriptor instantiates.
pub fn type_class() -> ClassRef {
    kernel_class("Type")
}

/// Build a descriptor: an ordinary `ZosInstance` of the kernel `Type`
/// class with the kind keyword and the parts payload in its private slot
/// map, stamped with the `TYPE_DESCRIPTOR` flag.
pub fn make_descriptor(kind: &str, parts: Vec<Value>) -> Value {
    let mut instance = ZosInstance::new(type_class());
    instance
        .slots
        .borrow_mut()
        .insert("kind".into(), Value::Keyword(kind.into()));
    instance.slots.borrow_mut().insert(
        "parts".into(),
        Value::Vector(Arc::new(parts.into_iter().collect())),
    );
    instance.header.flags = instance.header.flags.with(ObjectFlags::TYPE_DESCRIPTOR);
    Value::object(Box::new(instance))
}

/// Is this value a kernel type descriptor (flag-stamped instance of the
/// kernel `Type` class)? The flag, not the class name, is the identity
/// check: a user `defclass Type` produces instances without the stamp.
pub fn is_descriptor(value: &Value) -> bool {
    as_type_instance(value).is_some()
}

/// Is this value a descriptor instance? Requires BOTH the kernel class
/// identity (by flag, rechecked against the canonical class) and the
/// `TYPE_DESCRIPTOR` stamp.
fn as_type_instance(value: &Value) -> Option<&ZosInstance> {
    let Value::Object(cell) = value else {
        return None;
    };
    let obj = cell.inner();
    let inst = obj.as_any().downcast_ref::<ZosInstance>()?;
    (inst.header.flags.contains(ObjectFlags::TYPE_DESCRIPTOR)
        && inst.header.class.name == "Type"
        && !inst.header.flags.contains(ObjectFlags::CLASS_OBJECT))
    .then_some(inst)
}

fn descriptor_slot(instance: &ZosInstance, name: &str) -> Option<Value> {
    instance.slots.borrow().get(name).cloned()
}

/// The kind keyword of a descriptor instance (reflection surface).
fn descriptor_kind_of(instance: &ZosInstance) -> Result<String, EvalError> {
    match descriptor_slot(instance, "kind") {
        Some(Value::Keyword(k)) => Ok((k).to_string()),
        _ => Err(EvalError::custom("malformed type descriptor: missing kind")),
    }
}

fn descriptor_parts_of(instance: &ZosInstance) -> Result<im::Vector<Value>, EvalError> {
    match descriptor_slot(instance, "parts") {
        Some(Value::Vector(parts)) => Ok((*parts).clone()),
        _ => Err(EvalError::custom(
            "malformed type descriptor: missing parts",
        )),
    }
}

// ── Rendering (error messages) ───────────────────────────────────

/// Render a descriptor the way error messages name it: named types by
/// their name, forms in source shape, leaf symbols bare.
pub fn render_descriptor(desc: &Value) -> String {
    match desc {
        Value::Symbol(name) => (name.clone()).to_string(),
        Value::List(lp) => {
            let items = &lp.items;
            // A quoted form renders through its canonical kind, so a
            // `(Or Integer Symbol)` mismatch names the combinator the
            // object descriptor would name (`(or …)`), never the
            // source-spelled head.
            let head = items
                .front()
                .and_then(|v| match v {
                    Value::Symbol(s) => Some(head_kind((s).as_str())),
                    _ => None,
                })
                .unwrap_or_default();
            let inner: Vec<String> = items.iter().skip(1).map(render_descriptor).collect();
            format!("({head} {})", inner.join(" "))
        }
        Value::Object(_) => {
            let Some(inst) = as_type_instance(desc) else {
                return format!("{desc}");
            };
            let Ok(kind) = descriptor_kind_of(inst) else {
                return "#<Type>".into();
            };
            if kind == "named" {
                if let Ok(parts) = descriptor_parts_of(inst) {
                    if let Some(Value::Symbol(name)) = parts.front() {
                        return (name.clone()).to_string();
                    }
                }
            }
            let Ok(parts) = descriptor_parts_of(inst) else {
                return format!("#<{kind}>");
            };
            let inner: Vec<String> = parts.iter().map(render_descriptor).collect();
            format!("({kind} {})", inner.join(" "))
        }
        other => format!("{other}"),
    }
}

fn type_check_error(expected: impl std::fmt::Display, got: &Value) -> EvalError {
    EvalError::type_check_error(
        format!("{expected}"),
        crate::zos::class::value_class_name(got),
    )
}

// ── Judgment kernel ──────────────────────────────────────────────

/// The single judgment entry: does `value` belong to the type `desc`?
/// `desc` may be a `Type` descriptor object, a class-name symbol (builtin
/// leaf, user class or `deftype` name), or a quoted combinator form.
pub fn type_matches(
    desc: &Value,
    value: &Value,
    engine: &dyn crate::context::EvalEngine,
) -> Result<bool, EvalError> {
    type_matches_at(desc, value, engine, 0)
}

fn type_matches_at(
    desc: &Value,
    value: &Value,
    engine: &dyn crate::context::EvalEngine,
    depth: u32,
) -> Result<bool, EvalError> {
    if depth > MAX_DEPTH {
        return Err(EvalError::type_check_error(
            "a type descriptor within the nesting ceiling",
            format!("type nesting deeper than {MAX_DEPTH}"),
        ));
    }
    match desc {
        Value::Symbol(name) => leaf_matches(name, value, engine, depth),
        Value::List(lp) if lp.tail.is_none() => form_matches(&lp.items, value, engine, depth),
        Value::Object(_) => {
            if let Some(inst) = as_type_instance(desc) {
                let kind = descriptor_kind_of(inst)?;
                let parts = descriptor_parts_of(inst)?;
                return kind_matches(&kind, &parts, value, engine, depth);
            }
            // A class object judges nominally through the single `is-a`
            // entry (ADR-085 决定 2); anything else is a malformed type.
            if let Value::Object(cell) = desc {
                if cell
                    .inner()
                    .header()
                    .flags
                    .contains(ObjectFlags::CLASS_OBJECT)
                {
                    return crate::zos::class::is_a(value, desc, engine);
                }
            }
            Err(EvalError::type_check_error(
                "a Type object, class name or type form",
                crate::zos::class::value_class_name(value),
            ))
        }
        other => Err(EvalError::type_check_error(
            "a Type object, class name or type form",
            crate::zos::class::value_class_name(other),
        )),
    }
}

/// Leaf resolution: builtin class name → environment (deftype descriptor or
/// user class object) → typed refusal. `Any`/`Never` are universal leaves.
fn leaf_matches(
    name: &str,
    value: &Value,
    engine: &dyn crate::context::EvalEngine,
    depth: u32,
) -> Result<bool, EvalError> {
    if name == "Any" {
        return Ok(true);
    }
    if name == "Never" {
        return Ok(false);
    }
    if BUILTIN_LEAF_NAMES.contains(&name) {
        let value_class_name = crate::zos::class::value_class_name(value);
        if value_class_name == name {
            return Ok(true);
        }
        return Ok(crate::zos::class::is_subclass_of_name(
            &crate::zos::class::builtin_class_ref(&value_class_name),
            name,
        ));
    }
    match engine.env().get(name) {
        Some(bound) => {
            if as_type_instance(&bound).is_some() {
                return type_matches_at(&bound, value, engine, depth + 1);
            }
            if let Value::Object(cell) = &bound {
                if cell
                    .inner()
                    .header()
                    .flags
                    .contains(ObjectFlags::CLASS_OBJECT)
                {
                    return crate::zos::class::is_a(value, &bound, engine);
                }
            }
            Err(EvalError::type_check_error(
                "a type name bound to a Type object or class",
                format!("the name {name} is bound to something else"),
            ))
        }
        None => Err(EvalError::type_check_error(
            "a known type, class or deftype name",
            format!("unknown type name {name}"),
        )),
    }
}

/// Literal combinator form interpretation (the quoted syntax `the` and the
/// combinator macros produce). The head names the combinator; the same
/// rules as the object form apply.
fn form_matches(
    items: &im::Vector<Value>,
    value: &Value,
    engine: &dyn crate::context::EvalEngine,
    depth: u32,
) -> Result<bool, EvalError> {
    let Some(Value::Symbol(head)) = items.front() else {
        return Err(EvalError::type_check_error(
            "a type form headed by a combinator name",
            crate::zos::class::value_class_name(value),
        ));
    };
    let parts: im::Vector<Value> = items.iter().skip(1).cloned().collect();
    let kind = head_kind(head);
    kind_matches(&kind, &parts, value, engine, depth)
}

/// The canonical kind a quoted form's combinator head names. Source
/// surface writes the capitalized combinator names (ADR-093 §2.3, the
/// ADR-089 PascalCase rule); descriptor kinds are the lowercase
/// canonical keywords the object form carries. An already-canonical
/// kind passes through unchanged.
fn head_kind(head: &str) -> String {
    match head {
        "Or" => "or".into(),
        "And" => "and".into(),
        "Not" => "not".into(),
        "?" | "Optional" => "optional".into(),
        "OneOf" => "one-of".into(),
        "Vector" => "vector".into(),
        "List" => "list".into(),
        "Set" => "set".into(),
        "Map" => "map".into(),
        "Tuple" => "tuple".into(),
        "MapShape" => "map-shape".into(),
        "Fn" => "fn".into(),
        "Where" => "where".into(),
        other => other.into(),
    }
}

/// Shared combinator dispatch for both object descriptors and forms.
fn kind_matches(
    kind: &str,
    parts: &im::Vector<Value>,
    value: &Value,
    engine: &dyn crate::context::EvalEngine,
    depth: u32,
) -> Result<bool, EvalError> {
    let part = |index: usize| -> Result<&Value, EvalError> {
        parts.get(index).ok_or_else(|| {
            EvalError::type_check_error(
                format!("a ({kind} …) descriptor with its required parts"),
                format!("missing part {index}"),
            )
        })
    };
    match kind {
        "or" => {
            for p in parts.iter() {
                if type_matches_at(p, value, engine, depth + 1)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        "and" => {
            for p in parts.iter() {
                if !type_matches_at(p, value, engine, depth + 1)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        "not" => {
            let inner = part(0)?;
            Ok(!type_matches_at(inner, value, engine, depth + 1)?)
        }
        "optional" => {
            if matches!(value, Value::Nil) {
                return Ok(true);
            }
            let inner = part(0)?;
            type_matches_at(inner, value, engine, depth + 1)
        }
        "one-of" => Ok(parts.iter().any(|p| *p == *value)),
        "vector" => {
            let inner = part(0)?;
            match value {
                Value::Vector(items) => check_container_witness(
                    Arc::as_ptr(items) as usize,
                    || ContainerWeak::Vector(Arc::downgrade(items)),
                    kind,
                    parts,
                    engine,
                    || all_match(items.iter(), inner, engine, depth),
                ),
                _ => Ok(false),
            }
        }
        "list" => {
            let inner = part(0)?;
            match value {
                Value::Nil => Ok(true),
                Value::List(lp) if lp.tail.is_none() => check_container_witness(
                    Arc::as_ptr(lp) as usize,
                    || ContainerWeak::List(Arc::downgrade(lp)),
                    kind,
                    parts,
                    engine,
                    || all_match(lp.items.iter(), inner, engine, depth),
                ),
                _ => Ok(false),
            }
        }
        "set" => {
            let inner = part(0)?;
            match value {
                Value::Set(set) => check_container_witness(
                    Arc::as_ptr(set) as usize,
                    || ContainerWeak::Set(Arc::downgrade(set)),
                    kind,
                    parts,
                    engine,
                    || all_match(set.items().iter(), inner, engine, depth),
                ),
                _ => Ok(false),
            }
        }
        "map" => {
            let key_type = part(0)?;
            let value_type = part(1)?;
            match value {
                Value::Map(entries) => check_container_witness(
                    Arc::as_ptr(entries) as usize,
                    || ContainerWeak::Map(Arc::downgrade(entries)),
                    kind,
                    parts,
                    engine,
                    || {
                        for (k, v) in entries.iter() {
                            if !type_matches_at(key_type, k, engine, depth + 1)? {
                                return Ok(false);
                            }
                            if !type_matches_at(value_type, v, engine, depth + 1)? {
                                return Ok(false);
                            }
                        }
                        Ok(true)
                    },
                ),
                _ => Ok(false),
            }
        }
        "tuple" => match value {
            Value::List(lp) if lp.tail.is_none() => check_container_witness(
                Arc::as_ptr(lp) as usize,
                || ContainerWeak::List(Arc::downgrade(lp)),
                kind,
                parts,
                engine,
                || {
                    let items = &lp.items;
                    if items.len() != parts.len() {
                        return Ok(false);
                    }
                    for (item, expected) in items.iter().zip(parts.iter()) {
                        if !type_matches_at(expected, item, engine, depth + 1)? {
                            return Ok(false);
                        }
                    }
                    Ok(true)
                },
            ),
            _ => Ok(false),
        },
        "map-shape" => {
            let shape = part(0)?;
            let Value::Map(shape_entries) = shape else {
                return Err(EvalError::type_check_error(
                    "a (MapShape {…}) descriptor with a map shape",
                    crate::zos::class::value_class_name(shape),
                ));
            };
            let Value::Map(entries) = value else {
                return Ok(false);
            };
            check_container_witness(
                Arc::as_ptr(entries) as usize,
                || ContainerWeak::Map(Arc::downgrade(entries)),
                kind,
                parts,
                engine,
                || {
                    for (key, expected) in shape_entries.iter() {
                        match entries.get(key) {
                            Some(actual) => {
                                if !type_matches_at(expected, actual, engine, depth + 1)? {
                                    return Ok(false);
                                }
                            }
                            None => {
                                // A key may be absent only when its declared type
                                // accepts nil (`(? T)`); anything else is required.
                                if !is_optional_descriptor(expected) {
                                    return Ok(false);
                                }
                            }
                        }
                    }
                    Ok(true)
                },
            )
        }
        "fn" => {
            // Stage 1 evidence: callable-ness, plus the arity the callee's
            // own binding shape can prove. Signature deep-checking waits
            // for the L2 checker machinery (ADR-093 §4).
            let signature = parse_fn_signature(parts)?;
            let arg_count = signature.args.len();
            match value {
                Value::Function(f) => {
                    if f.rest_param.is_none() && f.params.len() != arg_count {
                        return Ok(false);
                    }
                    if f.rest_param.is_some() && f.params.len() > arg_count {
                        return Ok(false);
                    }
                    Ok(true)
                }
                Value::NativeFunction(nf) => {
                    if let Some(meta) = nf.metadata() {
                        if meta.rest.is_none() && meta.params.len() != arg_count {
                            return Ok(false);
                        }
                    }
                    Ok(true)
                }
                _ => Ok(false),
            }
        }
        "where" => {
            let base = part(0)?;
            let pred = part(1)?;
            if !type_matches_at(base, value, engine, depth + 1)? {
                return Ok(false);
            }
            call_predicate(pred, value, engine)
        }
        "named" => {
            // A named descriptor judges as its body; the name is identity,
            // not structure.
            let inner = part(1)?;
            type_matches_at(inner, value, engine, depth + 1)
        }
        other => Err(EvalError::type_check_error(
            "a known type combinator",
            format!("unknown type combinator {other}"),
        )),
    }
}

/// Does this descriptor accept nil (so a MapShape key may be absent)?
fn is_optional_descriptor(desc: &Value) -> bool {
    match desc {
        Value::Symbol(_) => false,
        Value::List(lp) if lp.tail.is_none() => matches!(
            lp.items.front(),
            Some(Value::Symbol(head)) if head == "?" || head == "Optional"
        ),
        Value::Object(_) => matches!(
            as_type_instance(desc)
                .and_then(|inst| descriptor_kind_of(inst).ok())
                .as_deref(),
            Some("optional")
        ),
        _ => false,
    }
}

// ── Fn signatures ────────────────────────────────────────────────

/// The parsed shape of a `Fn` signature (ADR-093 §2.3): positional
/// argument types, the return type, the `&key` specifications and the
/// declared effects. The object descriptor and the quoted literal form
/// parse through this ONE function, so the two faces never drift.
struct FnSignature {
    /// Positional argument types, in call order.
    args: Vec<Value>,
    /// The return type.
    ret: Value,
    /// The `&key` specifications: key name → declared type.
    keys: Vec<(Value, Value)>,
    /// The declared effect names; `None` means the signature declares no
    /// `:effects` clause — an OPEN effect set (ADR-093 §4.3).
    effects: Option<Vec<Value>>,
}

/// Parse a `Fn` signature from its descriptor parts / form tail:
/// `[(ArgTypes…) RetType …]`. The argument-type list carries an optional
/// `&key` section INSIDE it (`(String Port &key (:timeout-ms (? Integer)))`
/// — the key arguments never inflate the positional arity), and the
/// effects clause follows the return type as `:effects (E…)` — the ONE
/// canonical spelling (main-agent ruling on ADR-093 §2.3).
fn parse_fn_signature(parts: &im::Vector<Value>) -> Result<FnSignature, EvalError> {
    if parts.len() < 2 {
        return Err(EvalError::type_check_error(
            "a (Fn (ArgTypes…) RetType …) descriptor",
            format!("only {} part(s)", parts.len()),
        ));
    }
    let (args, keys) = split_fn_args(parts.front().expect("len checked"))?;
    let trailing: Vec<Value> = parts.iter().skip(2).cloned().collect();
    let effects = parse_fn_effects(&trailing)?;
    Ok(FnSignature {
        args,
        ret: parts.get(1).expect("len checked").clone(),
        keys,
        effects,
    })
}

/// Split the argument-type list into positional types and `&key`
/// specifications.
fn split_fn_args(arg_types: &Value) -> Result<(Vec<Value>, Vec<(Value, Value)>), EvalError> {
    let items = fn_items(arg_types, "a (Fn (ArgTypes…) …) argument-type list")?;
    let mut args = Vec::new();
    let mut keys = Vec::new();
    let mut in_keys = false;
    for item in items {
        if matches!(&item, Value::Symbol(name) if name == "&key") {
            in_keys = true;
            continue;
        }
        if in_keys {
            keys.push(fn_key_spec(item)?);
        } else {
            args.push(item);
        }
    }
    Ok((args, keys))
}

/// One `&key` specification: `(name Type)` — the type defaults to `Any`
/// when omitted — or a bare `name`. The key name is a keyword or a
/// symbol, kept exactly as written in the signature.
fn fn_key_spec(spec: Value) -> Result<(Value, Value), EvalError> {
    if matches!(spec, Value::Symbol(_) | Value::Keyword(_)) {
        return Ok((spec, Value::Symbol("Any".into())));
    }
    let items = fn_items(&spec, "a (Fn …) &key specification (name Type)")?;
    match items.first() {
        Some(name @ (Value::Symbol(_) | Value::Keyword(_))) => {
            let ty = items.get(1).cloned().unwrap_or(Value::Symbol("Any".into()));
            Ok((name.clone(), ty))
        }
        _ => Err(EvalError::type_check_error(
            "a (Fn …) &key specification (name Type)",
            "a specification without a key name",
        )),
    }
}

/// The trailing clauses after the return type. `:effects (E…)` declares a
/// CLOSED effect set — an empty list is a closed, pure signature; no
/// `:effects` clause leaves the effect set OPEN (ADR-093 §4.3). This is
/// the ONE canonical spelling (main-agent ruling): `&key` lives only
/// inside the argument-type list, never as a trailing marker.
fn parse_fn_effects(trailing: &[Value]) -> Result<Option<Vec<Value>>, EvalError> {
    let mut effects = None;
    let mut index = 0;
    while index < trailing.len() {
        match &trailing[index] {
            Value::Keyword(name) if name == "effects" => {
                let list = trailing.get(index + 1).ok_or_else(|| {
                    EvalError::type_check_error(
                        "a (Fn …) :effects clause with its effect list",
                        "a :effects clause without its effect list",
                    )
                })?;
                effects = Some(fn_items(list, "a (Fn …) :effects clause")?);
                index += 2;
            }
            other => {
                return Err(EvalError::type_check_error(
                    "a (Fn …) trailing clause (:effects (E…))",
                    crate::zos::class::value_class_name(other),
                ));
            }
        }
    }
    Ok(effects)
}

/// The list/vector items of a signature position (an empty list reads as
/// `Nil` through quote).
fn fn_items(value: &Value, expected: &str) -> Result<Vec<Value>, EvalError> {
    match value {
        Value::List(lp) => Ok(lp.items.iter().cloned().collect()),
        Value::Vector(items) => Ok(items.iter().cloned().collect()),
        Value::Nil => Ok(Vec::new()),
        other => Err(EvalError::type_check_error(
            expected,
            crate::zos::class::value_class_name(other),
        )),
    }
}

fn all_match<'a>(
    items: impl Iterator<Item = &'a Value>,
    desc: &Value,
    engine: &dyn crate::context::EvalEngine,
    depth: u32,
) -> Result<bool, EvalError> {
    for item in items {
        if !type_matches_at(desc, item, engine, depth + 1)? {
            return Ok(false);
        }
    }
    Ok(true)
}

// ── Where predicates ─────────────────────────────────────────────

/// Call a `Where` predicate with the candidate value, non-nil passing.
/// The predicate position is a LITERAL position (ADR-093 §2.3): the form
/// written there evaluates to the predicate where the `Where` form is
/// written — at definition time for a `deftype` (already captured as a
/// callable), at judgment time for a quoted form. A predicate that
/// RAISES propagates its own error: the runtime error families (budget,
/// cancellation, permission, …) are never re-typed as `type-error`
/// (main-agent ruling on ADR-093 §4.4); only a nil/false RESULT is a
/// type mismatch.
fn call_predicate(
    pred: &Value,
    value: &Value,
    engine: &dyn crate::context::EvalEngine,
) -> Result<bool, EvalError> {
    let verdict = match pred {
        Value::Function(_) | Value::NativeFunction(_) => drive(
            crate::eval::apply(pred.clone(), vec![value.clone()], engine)?,
            engine,
        )?,
        // A predicate NAMED by a symbol resolves in the ambient
        // environment: function slot first (Lisp-2), then the value slot.
        Value::Symbol(name) => {
            let callable = resolve_predicate_name(name, engine)?;
            drive(
                crate::eval::apply(callable, vec![value.clone()], engine)?,
                engine,
            )?
        }
        Value::List(_) => {
            let sexp = crate::macros::value_to_sexp(pred)?;
            // ADR-021: the predicate form evaluates on the compiled path
            // — the same reentry `eval` uses — never the stage-0 AST
            // evaluator. A compiler-less host refuses typed.
            match crate::bytecode::eval_datum(engine, "where", &sexp)? {
                // The form evaluated to the predicate: apply it.
                callable @ (Value::Function(_) | Value::NativeFunction(_)) => drive(
                    crate::eval::apply(callable, vec![value.clone()], engine)?,
                    engine,
                )?,
                // A form that already computes a verdict (rare, allowed).
                verdict => verdict,
            }
        }
        other => {
            return Err(EvalError::type_check_error(
                "a callable Where predicate or predicate form",
                crate::zos::class::value_class_name(other),
            ));
        }
    };
    Ok(!matches!(verdict, Value::Nil | Value::Boolean(false)))
}

/// Resolve a predicate named by a BARE symbol strictly through the value
/// slot (strict Lisp-2, main-agent ruling): the Where predicate position
/// is an ordinary value expression, so `p` reads the value binding and
/// `#'p` — which the Where macro leaves unquoted, so it evaluates to the
/// function-slot callable — references a `defun`. A name bound only in
/// the function slot is a typed refusal hinting `#'`.
fn resolve_predicate_name(
    name: &str,
    engine: &dyn crate::context::EvalEngine,
) -> Result<Value, EvalError> {
    match engine.env().get(name) {
        Some(callable @ (Value::Function(_) | Value::NativeFunction(_))) => Ok(callable),
        Some(other) => Err(EvalError::type_check_error(
            "a callable Where predicate",
            format!(
                "{name} is bound to {}",
                crate::zos::class::value_class_name(&other)
            ),
        )),
        None => {
            let detail = if engine.env().get_fn(name).is_some() {
                format!("{name} names a function; reference it as #'{name}")
            } else {
                format!("{name} is not bound in the value slot")
            };
            Err(EvalError::type_check_error(
                "a callable Where predicate",
                detail,
            ))
        }
    }
}

fn drive(
    mut result: TailResult,
    engine: &dyn crate::context::EvalEngine,
) -> Result<Value, EvalError> {
    loop {
        match result {
            TailResult::Value(v) => return Ok(v),
            TailResult::TailCall(f, a) => result = crate::eval::apply(f, a, engine)?,
            TailResult::Recur(_) => {
                return Err(EvalError::custom("unexpected recur in a type predicate"));
            }
        }
    }
}

// ── Natives ──────────────────────────────────────────────────────

/// `(type? val T)` → boolean. Judgment never mutates anything; only a
/// malformed descriptor raises (typed, `type-error`).
pub fn type_q_fn(
    args: &[Value],
    engine: &dyn crate::context::EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    Ok(Value::Boolean(type_matches(&args[1], &args[0], engine)?))
}

/// `(check-type val T)` → val. Failure raises a `TypeCheck` error carrying
/// the rendered descriptor and the offending value's class; catchable as
/// `type-error` (ADR-093 决定 7: the same error family as slot `:type`).
pub fn check_type_fn(
    args: &[Value],
    engine: &dyn crate::context::EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let (value, desc) = (&args[0], &args[1]);
    if type_matches(desc, value, engine)? {
        Ok(value.clone())
    } else {
        Err(type_check_error(render_descriptor(desc), value))
    }
}

/// `(type-kind T)` → keyword — the descriptor's kind (`:or`, `:named`, …).
pub fn type_kind_fn(
    args: &[Value],
    _engine: &dyn crate::context::EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let Some(inst) = as_type_instance(&args[0]) else {
        return Err(EvalError::type_check_error(
            "a Type descriptor object",
            crate::zos::class::value_class_name(&args[0]),
        ));
    };
    Ok(Value::Keyword((descriptor_kind_of(inst)?).into()))
}

/// `(type-parts T)` → vector — the descriptor's parts payload.
pub fn type_parts_fn(
    args: &[Value],
    _engine: &dyn crate::context::EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let Some(inst) = as_type_instance(&args[0]) else {
        return Err(EvalError::type_check_error(
            "a Type descriptor object",
            crate::zos::class::value_class_name(&args[0]),
        ));
    };
    Ok(Value::Vector(Arc::new(descriptor_parts_of(inst)?)))
}

/// `(types-make kind parts)` → Type object — the first-class constructor
/// behind the combinator macros. `kind` is a keyword; `parts` a vector of
/// sub-descriptors (symbols, forms or Type objects).
pub fn types_make_fn(
    args: &[Value],
    _engine: &dyn crate::context::EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let kind = match &args[0] {
        Value::Keyword(k) => *k,
        other => {
            return Err(EvalError::type_check_error(
                "a kind keyword",
                crate::zos::class::value_class_name(other),
            ));
        }
    };
    let parts = match &args[1] {
        Value::Vector(items) => (**items).clone(),
        other => {
            return Err(EvalError::type_check_error(
                "a parts vector",
                crate::zos::class::value_class_name(other),
            ));
        }
    };
    Ok(make_descriptor(&kind, parts.into_iter().collect()))
}

/// `(types-named 'Name TypeForm)` → Type object — the `deftype` engine.
/// Predicate forms inside `TypeForm` are evaluated ONCE, here, in the
/// definition environment, and the resulting callables are stored — that
/// is the definition-site capture ADR-093 §2 requires.
pub fn types_named_fn(
    args: &[Value],
    engine: &dyn crate::context::EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let name = match &args[0] {
        Value::Symbol(s) => *s,
        other => {
            return Err(EvalError::type_check_error(
                "a type name symbol",
                crate::zos::class::value_class_name(other),
            ));
        }
    };
    let inner = capture_predicates(&args[1], engine, 0)?;
    bump_type_witness_epoch();
    Ok(make_descriptor("named", vec![Value::Symbol(name), inner]))
}
/// `(fn-signature T)` → map — the canonical reflection of a `Fn`
/// signature: `:args` (the positional argument types), `:ret`, `:keys`
/// (the `&key` specifications, keyed by name), `:effects` (the declared
/// effect names, empty when the set is open) and `:closed` (whether the
/// signature declares `:effects`). Accepts a `Fn` descriptor or the
/// quoted `(Fn …)` form; this is the input surface the L2 static
/// checker reads (ADR-093 §4).
pub fn fn_signature_fn(
    args: &[Value],
    _engine: &dyn crate::context::EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let parts = match &args[0] {
        Value::Object(_) => {
            let Some(inst) = as_type_instance(&args[0]) else {
                return Err(EvalError::type_check_error(
                    "a Fn type descriptor or quoted (Fn …) form",
                    crate::zos::class::value_class_name(&args[0]),
                ));
            };
            let kind = descriptor_kind_of(inst)?;
            if kind != "fn" {
                return Err(EvalError::type_check_error(
                    "a Fn type descriptor or quoted (Fn …) form",
                    format!("a {kind} descriptor"),
                ));
            }
            descriptor_parts_of(inst)?
        }
        Value::List(lp) => {
            let items = &lp.items;
            let Some(Value::Symbol(head)) = items.front() else {
                return Err(EvalError::type_check_error(
                    "a Fn type descriptor or quoted (Fn …) form",
                    crate::zos::class::value_class_name(&args[0]),
                ));
            };
            if head_kind((head).as_str()) != "fn" {
                return Err(EvalError::type_check_error(
                    "a Fn type descriptor or quoted (Fn …) form",
                    format!("a ({head} …) form"),
                ));
            }
            items.iter().skip(1).cloned().collect()
        }
        other => {
            return Err(EvalError::type_check_error(
                "a Fn type descriptor or quoted (Fn …) form",
                crate::zos::class::value_class_name(other),
            ));
        }
    };
    let signature = parse_fn_signature(&parts)?;
    let mut keys = im::HashMap::new();
    for (key, ty) in signature.keys {
        keys.insert(key, ty);
    }
    let mut entries = im::HashMap::new();
    entries.insert(
        Value::Keyword("args".into()),
        Value::Vector(Arc::new(signature.args.into_iter().collect())),
    );
    entries.insert(Value::Keyword("ret".into()), signature.ret);
    entries.insert(
        Value::Keyword("keys".into()),
        Value::Map(std::sync::Arc::new(keys)),
    );
    entries.insert(
        Value::Keyword("effects".into()),
        Value::Vector(Arc::new(
            signature
                .effects
                .clone()
                .unwrap_or_default()
                .into_iter()
                .collect(),
        )),
    );
    entries.insert(
        Value::Keyword("closed".into()),
        Value::Boolean(signature.effects.is_some()),
    );
    Ok(Value::Map(std::sync::Arc::new(entries)))
}

/// Recursively turn predicate forms into evaluated callables, keeping
/// everything else (symbols, literals, sub-descriptors) as-is. This is the
/// definition-site capture: it runs once, when the descriptor is built.
fn capture_predicates(
    desc: &Value,
    engine: &dyn crate::context::EvalEngine,
    depth: u32,
) -> Result<Value, EvalError> {
    if depth > MAX_DEPTH {
        return Err(EvalError::type_check_error(
            "a type descriptor within the nesting ceiling",
            format!("type nesting deeper than {MAX_DEPTH}"),
        ));
    }
    match desc {
        Value::Symbol(_) | Value::Object(_) => Ok(desc.clone()),
        Value::List(lp) if lp.tail.is_none() => {
            let items = &lp.items;
            let Some(Value::Symbol(head)) = items.front() else {
                return Err(EvalError::type_check_error(
                    "a type form headed by a combinator name",
                    "a form without a combinator head",
                ));
            };
            let captured: Result<Vec<Value>, EvalError> = items
                .iter()
                .enumerate()
                .map(|(index, item)| {
                    if index == 0 {
                        return Ok(item.clone());
                    }
                    // Only the Where predicate position needs evaluation;
                    // every other position stays structural.
                    if head == "Where" && index == 2 {
                        return capture_predicate_value(item, engine);
                    }
                    capture_predicates(item, engine, depth + 1)
                })
                .collect();
            let captured = captured?;
            Ok(Value::list(captured))
        }
        other => Err(EvalError::type_check_error(
            "a type form or Type object",
            crate::zos::class::value_class_name(other),
        )),
    }
}

fn capture_predicate_value(
    item: &Value,
    engine: &dyn crate::context::EvalEngine,
) -> Result<Value, EvalError> {
    match item {
        Value::Function(_) | Value::NativeFunction(_) => Ok(item.clone()),
        // A predicate NAMED by a symbol is captured HERE, at the
        // definition site: the callable it names is stored, so a later
        // rebinding of that name cannot change what the type means.
        Value::Symbol(name) => resolve_predicate_name(name, engine),
        Value::List(_) => {
            let sexp = crate::macros::value_to_sexp(item)?;
            // ADR-021: the same compiled reentry `eval` uses — the
            // definition-site capture must not run the form on the
            // stage-0 AST evaluator.
            match crate::bytecode::eval_datum(engine, "where", &sexp)? {
                callable @ (Value::Function(_) | Value::NativeFunction(_)) => Ok(callable),
                other => Err(EvalError::type_check_error(
                    "a callable Where predicate",
                    crate::zos::class::value_class_name(&other),
                )),
            }
        }
        other => Err(EvalError::type_check_error(
            "a callable Where predicate or predicate form",
            crate::zos::class::value_class_name(other),
        )),
    }
}

// ── Registration ─────────────────────────────────────────────────

const TYPE_Q_META: NativeMetadata = NativeMetadata {
    params: &["val", "T"],
    rest: None,
    category: "types",
    doc: "(type? val T) — 判定值 val 是否属于类型描述符 T。
T 可以是 Type 对象、类名符号（内置类名 / 用户类名 / deftype 名）或引用的
组合子形式（(Or Integer String)、(Vector Port) 等）。叶子判定按实际值变体：
BigInt 属 Integer，Rational/Complex/Float 独立。不可解析的类型名报 type-error。
  (type? 42 'Integer)
  ;; => true",
};

const CHECK_TYPE_META: NativeMetadata = NativeMetadata {
    params: &["val", "T"],
    rest: None,
    category: "types",
    doc: "(check-type val T) — 断言 val 属于类型 T，成功原样返回 val。
失败抛 type-error（消息含 expected 描述符与 got 实际类），
与 defclass :type 写入校验同族（ADR-093 决定 7）。
  (check-type 42 'Integer)
  ;; => 42",
};

const TYPE_KIND_META: NativeMetadata = NativeMetadata {
    params: &["T"],
    rest: None,
    category: "types",
    doc: "(type-kind T) — 返回 Type 描述符的 kind 关键字（如 :or、:named）。
非描述符实参拒绝。
  (type-kind (Or 'Integer 'String))
  ;; => :or",
};

const TYPE_PARTS_META: NativeMetadata = NativeMetadata {
    params: &["T"],
    rest: None,
    category: "types",
    doc: "(type-parts T) — 返回 Type 描述符的 parts 向量（反射面）。
  (type-parts (OneOf :read :write))
  ;; => [:read :write]",
};

const FN_SIGNATURE_META: NativeMetadata = NativeMetadata {
    params: &["T"],
    rest: None,
    category: "types",
    doc: "(fn-signature T) — Fn 签名的规范反射面（L2 静态检查器的输入）。
T 是 Fn 描述符或引用的 (Fn …) 形式，返回 map：
:args 位置参数类型向量、:ret 返回类型、:keys（&key 名→类型 map，
键参数在形参表内部声明，不计入位置参数）、:effects 已声明的效应名
向量（开放签名时为空向量）、:closed 是否声明了 :effects 子句。
  (fn-signature (Fn (String Port &key (:timeout-ms (? Integer))) String :effects (NetEffect)))",
};

const TYPES_MAKE_META: NativeMetadata = NativeMetadata {
    params: &["kind", "parts"],
    rest: None,
    category: "types",
    doc: "(types-make kind parts) — 构造一等 Type 描述符对象。
kind 为组合子关键字（:or、:vector、:where…），parts 为子描述符向量。
组合子宏（Or/Vector/Where…）是它的语法糖；deftype 用 types-named。
  (types-make :or (vector 'Integer 'String))",
};

const TYPES_NAMED_META: NativeMetadata = NativeMetadata {
    params: &["name", "TypeForm"],
    rest: None,
    category: "types",
    doc: "(types-named 'Name TypeForm) — 定义具名类型的构造引擎（deftype 展开）。
TypeForm 中 Where 谓词形式在此求值一次并捕获（定义处捕获）。
  (types-named 'Port '(Where Integer (fn (n) …)))",
};

pub fn register(env: &Gc<Env>) {
    env.set_fn(
        "type?".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("type?", type_q_fn).with_metadata(&TYPE_Q_META),
        )),
    );
    env.set_fn(
        "check-type".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("check-type", check_type_fn).with_metadata(&CHECK_TYPE_META),
        )),
    );
    env.set_fn(
        "type-kind".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("type-kind", type_kind_fn).with_metadata(&TYPE_KIND_META),
        )),
    );
    env.set_fn(
        "type-parts".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("type-parts", type_parts_fn).with_metadata(&TYPE_PARTS_META),
        )),
    );
    env.set_fn(
        "types-make".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("types-make", types_make_fn).with_metadata(&TYPES_MAKE_META),
        )),
    );
    env.set_fn(
        "types-named".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("types-named", types_named_fn).with_metadata(&TYPES_NAMED_META),
        )),
    );
    env.set_fn(
        "fn-signature".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("fn-signature", fn_signature_fn).with_metadata(&FN_SIGNATURE_META),
        )),
    );
}

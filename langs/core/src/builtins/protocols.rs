//! ADR-093 Stage 1 (L1): the independent protocol entry —
//! `defprotocol` / `extend-protocol` / `satisfies?`.
//!
//! A protocol is a first-class ZOS object: an instance of the canonical
//! kernel `Protocol` class stamped with the `PROTOCOL_OBJECT` flag. Its
//! private slot map carries the declared method set and the implementation
//! table (`class name → { identity, method → callable }`). Extensions are
//! keyed by class NAME but pinned to the class IDENTITY that the name
//! resolved to at extension time, so a later, unrelated class reusing the
//! name cannot inherit the implementation (stable class identity, not a
//! name guess). Builtin leaf classes (no class object, no revision) keep
//! name-only identity, matching `class_identity_matches`.
//!
//! `satisfies?` judges protocol membership only; `is-a` keeps judging
//! nominal class membership. The two entries refuse each other's target
//! kind with a typed `type-error` — they are never silently interchangeable
//! (ADR-093 决定 2).

use std::sync::Arc;

use crate::env::Env;
use crate::error::EvalError;
use crate::gc::Gc;
use crate::special::TailResult;
use crate::value::{NativeFn, NativeMetadata, Value, ZosInstance};
use crate::zos::object::{ClassRef, ObjectFlags};

// ── Protocol objects ─────────────────────────────────────────────

/// The canonical kernel `Protocol` class (shared identity, see
/// `builtins::types::kernel_class`).
pub fn protocol_class() -> ClassRef {
    crate::builtins::types::kernel_class("Protocol")
}

fn private_slot(instance: &ZosInstance, name: &str) -> Option<Value> {
    instance.slots.borrow().get(name).cloned()
}

/// Is this value a kernel protocol record? The stamp, not the class name,
/// is the identity check.
pub fn is_protocol_object(value: &Value) -> bool {
    let Value::Object(cell) = value else {
        return false;
    };
    let Some(inst) = cell.inner().as_any().downcast_ref::<ZosInstance>() else {
        return false;
    };
    inst.header.flags.contains(ObjectFlags::PROTOCOL_OBJECT) && inst.header.class.name == "Protocol"
}

fn as_protocol(value: &Value) -> Result<&ZosInstance, EvalError> {
    if !is_protocol_object(value) {
        return Err(EvalError::type_check_error(
            "a protocol object (defprotocol)",
            // The rendered value names what stood in for a protocol — a
            // quoted class name, a plain value, an instance.
            crate::builtins::types::render_descriptor(value),
        ));
    }
    let Value::Object(cell) = value else {
        unreachable!("is_protocol_object checked the shape");
    };
    Ok(cell
        .inner()
        .as_any()
        .downcast_ref::<ZosInstance>()
        .expect("a protocol object is a ZosInstance"))
}

fn protocol_name(instance: &ZosInstance) -> String {
    match private_slot(instance, "name") {
        Some(Value::Symbol(name)) => (name.clone()).to_string(),
        _ => "?".into(),
    }
}

fn protocol_methods(instance: &ZosInstance) -> Result<Vec<String>, EvalError> {
    match private_slot(instance, "methods") {
        Some(Value::Vector(items)) => {
            let mut names = Vec::with_capacity(items.len());
            for item in items.iter() {
                match item {
                    Value::Symbol(name) => names.push(name.to_string()),
                    other => {
                        return Err(EvalError::type_check_error(
                            "a method name symbol",
                            crate::zos::class::value_class_name(other),
                        ));
                    }
                }
            }
            Ok(names)
        }
        _ => Err(EvalError::custom(
            "malformed protocol: missing method table",
        )),
    }
}

fn protocol_impls(instance: &ZosInstance) -> Result<im::HashMap<Value, Value>, EvalError> {
    match private_slot(instance, "impls") {
        Some(Value::Map(entries)) => Ok((*entries).clone()),
        _ => Err(EvalError::custom(
            "malformed protocol: missing implementation table",
        )),
    }
}

fn set_protocol_impls(instance: &ZosInstance, impls: im::HashMap<Value, Value>) {
    instance
        .slots
        .borrow_mut()
        .insert("impls".into(), Value::Map(std::sync::Arc::new(impls)));
}

// ── Identity pinning ─────────────────────────────────────────────

/// The identity token recorded for an extension target: a class object
/// (pinned Gc identity) or `Nil` (a builtin leaf class — name-only, no
/// class object exists to pin).
fn identity_of_class_object(target: &Value) -> Option<Value> {
    let Value::Object(cell) = target else {
        return None;
    };
    let inst = cell.inner().as_any().downcast_ref::<ZosInstance>()?;
    inst.header
        .flags
        .contains(ObjectFlags::CLASS_OBJECT)
        .then(|| target.clone())
}

/// Does the value's class match the identity recorded at extension time?
/// A pinned class object matches when the value's committed class IS that
/// class or SUBCLASSES it: an implementation is installed for a class and
/// its descendants, which is exactly the CPL walk dispatch performs.
/// Revisions of the same class match by identity (ADR-068); an unrelated
/// same-name class matches nothing. A `Nil` identity (builtin leaf)
/// matches by name — the CPL name lookup has already matched, the same
/// rule `class_identity_matches` uses for revision-less canonical entries.
fn identity_matches(recorded: &Value, value_class: &ClassRef) -> bool {
    let Value::Object(recorded_object) = recorded else {
        // `Nil` identity: a builtin leaf class — name-only match.
        return true;
    };
    let recorded_class = crate::zos::class::committed_class(&recorded_object.header().class);
    crate::zos::class::is_subclass_of(value_class, &recorded_class)
}

// ── Class resolution ─────────────────────────────────────────────

/// The class of a dispatch value with its CPL names, most specific first.
fn class_of(value: &Value, engine: &dyn crate::context::EvalEngine) -> Result<ClassRef, EvalError> {
    crate::zos::class::value_class_ref(value, engine)
}

// ── Natives ──────────────────────────────────────────────────────

/// `(protocol-make 'Name ['m1 …])` → protocol object. Each entry is a
/// method NAME symbol or a `(name …)` specification — anything else is a
/// typed refusal, and so is a duplicate method name: the declared method
/// set is the capability contract (ADR-093 §2.2), `extend-protocol`
/// refuses to install anything outside it.
pub fn protocol_make_fn(
    args: &[Value],
    _engine: &dyn crate::context::EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let name = match &args[0] {
        Value::Symbol(s) => s.clone(),
        other => {
            return Err(EvalError::type_check_error(
                "a protocol name symbol",
                crate::zos::class::value_class_name(other),
            ));
        }
    };
    let specs = match &args[1] {
        Value::Vector(items) => items.iter().cloned().collect::<Vec<_>>(),
        other => {
            return Err(EvalError::type_check_error(
                "a method specification vector",
                crate::zos::class::value_class_name(other),
            ));
        }
    };
    let mut methods: Vec<Value> = Vec::with_capacity(specs.len());
    for spec in &specs {
        let method = protocol_method_name(spec)?;
        if methods
            .iter()
            .any(|m| matches!(m, Value::Symbol(existing) if *existing == method))
        {
            return Err(EvalError::type_check_error(
                format!("a protocol {name} with distinct method names"),
                format!("duplicate method {method}"),
            ));
        }
        methods.push(Value::Symbol((method).into()));
    }
    let mut instance = ZosInstance::new(protocol_class());
    instance
        .slots
        .borrow_mut()
        .insert("name".into(), Value::Symbol(name));
    instance.slots.borrow_mut().insert(
        "methods".into(),
        Value::Vector(Arc::new(methods.into_iter().collect())),
    );
    instance
        .slots
        .borrow_mut()
        .insert("impls".into(), Value::Map(std::sync::Arc::new(im::HashMap::new())));
    instance
        .slots
        .borrow_mut()
        .insert("epoch".into(), Value::Integer(0));
    instance.header.flags = instance.header.flags.with(ObjectFlags::PROTOCOL_OBJECT);
    Ok(Value::object(Box::new(instance)))
}

/// The method name a declaration contributes: a bare symbol, or the head
/// of a `(name …)` specification. Anything else is a typed refusal.
fn protocol_method_name(spec: &Value) -> Result<String, EvalError> {
    match spec {
        Value::Symbol(name) => Ok((name.clone()).to_string()),
        Value::List(lp) => match lp.items.front() {
            Some(Value::Symbol(name)) => Ok((name.clone()).to_string()),
            _ => Err(EvalError::type_check_error(
                "a method name symbol or (name …) specification",
                crate::zos::class::value_class_name(spec),
            )),
        },
        other => Err(EvalError::type_check_error(
            "a method name symbol or (name …) specification",
            crate::zos::class::value_class_name(other),
        )),
    }
}

/// `(protocol-extend! protocol 'Class 'method fn)` → protocol. Pins the
/// class identity the name resolves to (a class object or a builtin leaf)
/// and records the implementation; bumps the protocol epoch so caches can
/// invalidate. Extension order: each call overwrites the method entry for
/// that class — last extension wins, deterministically.
pub fn protocol_extend_fn(
    args: &[Value],
    engine: &dyn crate::context::EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 4 {
        return Err(EvalError::wrong_arg_count(4, args.len()));
    }
    let protocol = as_protocol(&args[0])?;
    let class_target = &args[1];
    let method = match &args[2] {
        Value::Symbol(s) => s.clone(),
        other => {
            return Err(EvalError::type_check_error(
                "a method name symbol",
                crate::zos::class::value_class_name(other),
            ));
        }
    };
    let callable = &args[3];
    if !matches!(callable, Value::Function(_) | Value::NativeFunction(_)) {
        return Err(EvalError::type_check_error(
            "a callable implementation",
            crate::zos::class::value_class_name(callable),
        ));
    }
    let declared = protocol_methods(protocol)?;
    if !declared.iter().any(|m| m == method.as_str()) {
        return Err(EvalError::type_check_error(
            format!("a method declared by protocol {}", protocol_name(protocol)),
            format!("undeclared method {method}"),
        ));
    }
    // Resolve the class target: a class object directly, or a symbol
    // naming a bound class object — or a builtin leaf class name.
    let (class_name, identity) = match class_target {
        Value::Symbol(name) => {
            let bound = engine.env().get(name);
            match bound {
                Some(bound_value) => match identity_of_class_object(&bound_value) {
                    Some(identity) => (name.to_string(), identity),
                    None => {
                        return Err(EvalError::type_check_error(
                            "a class object or builtin class name",
                            format!("{name} is bound to something else"),
                        ));
                    }
                },
                None => (name.to_string(), Value::Nil),
            }
        }
        other => match identity_of_class_object(other) {
            Some(identity) => {
                let Value::Object(cell) = other else {
                    unreachable!("identity_of_class_object checked the shape");
                };
                let name = crate::zos::class::committed_class(&cell.inner().header().class)
                    .name
                    .clone();
                (name, identity)
            }
            None => {
                return Err(EvalError::type_check_error(
                    "a class object or class name symbol",
                    crate::zos::class::value_class_name(other),
                ));
            }
        },
    };
    let mut impls = protocol_impls(protocol)?;
    let mut entry = match impls.get(&Value::String(class_name.as_str().into())) {
        Some(Value::Map(entry)) => (**entry).clone(),
        _ => im::HashMap::new(),
    };
    entry.insert(Value::Symbol(method), callable.clone());
    entry.insert(Value::String("identity".into()), identity);
    impls.insert(Value::String(class_name.into()), Value::Map(std::sync::Arc::new(entry)));
    set_protocol_impls(protocol, impls);
    // Epoch bump: redefinition/extension invalidation hook (ADR-093 §2).
    let epoch = match private_slot(protocol, "epoch") {
        Some(Value::Integer(n)) => n,
        _ => 0,
    };
    protocol
        .slots
        .borrow_mut()
        .insert("epoch".into(), Value::Integer(epoch + 1));
    Ok(args[0].clone())
}

/// The implementation of `method` for `value`'s class: walk the class
/// precedence list, most specific first; an entry matches when its pinned
/// identity matches the value's committed class.
fn find_impl(
    protocol: &ZosInstance,
    method: &str,
    value: &Value,
    engine: &dyn crate::context::EvalEngine,
) -> Result<Option<Value>, EvalError> {
    let impls = protocol_impls(protocol)?;
    let value_class = class_of(value, engine)?;
    for name in &value_class.cpl {
        if let Some(Value::Map(entry)) = impls.get(&Value::String((name.clone()).into())) {
            let identity = entry.get(&Value::String("identity".into()));
            let identity_ok = match identity {
                Some(recorded) => identity_matches(recorded, &value_class),
                // Entries without an identity record predate the pinning
                // and match by name only.
                None => true,
            };
            if identity_ok {
                if let Some(impl_fn) = entry.get(&Value::Symbol(method.into())) {
                    return Ok(Some(impl_fn.clone()));
                }
            }
        }
    }
    Ok(None)
}

/// `(protocol-dispatch protocol 'method args…)` → the implementation's
/// result. The first argument's class selects the implementation; a class
/// with no applicable implementation is a typed refusal (`type-error`),
/// never a silent fallback.
pub fn protocol_dispatch_fn(
    args: &[Value],
    engine: &dyn crate::context::EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() < 3 {
        return Err(EvalError::wrong_arg_count_min(3, args.len()));
    }
    let protocol = as_protocol(&args[0])?;
    let method = match &args[1] {
        Value::Symbol(s) => s.clone(),
        other => {
            return Err(EvalError::type_check_error(
                "a method name symbol",
                crate::zos::class::value_class_name(other),
            ));
        }
    };
    let receiver = &args[2];
    let impl_fn = find_impl(protocol, &method, receiver, engine)?.ok_or_else(|| {
        EvalError::type_check_error(
            format!(
                "a class implementing protocol {} (method {method})",
                protocol_name(protocol)
            ),
            crate::zos::class::value_class_name(receiver),
        )
    })?;
    let rest: Vec<Value> = args[2..].to_vec();
    drive(crate::eval::apply(impl_fn, rest, engine)?, engine)
}

/// `(satisfies? value protocol)` → boolean. TRUE only when the value's
/// class (via its precedence list) implements EVERY method the protocol
/// declares. A non-protocol second argument is a typed refusal —
/// `satisfies?` never doubles as a class predicate (`is-a` keeps that
/// role), and vice versa.
pub fn satisfies_q_fn(
    args: &[Value],
    engine: &dyn crate::context::EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let (value, protocol_value) = (&args[0], &args[1]);
    let protocol = as_protocol(protocol_value)?;
    let impls = protocol_impls(protocol)?;
    let value_class = class_of(value, engine)?;
    for method in protocol_methods(protocol)? {
        let mut found = false;
        for name in &value_class.cpl {
            if let Some(Value::Map(entry)) = impls.get(&Value::String((name.clone()).into())) {
                let identity_ok = match entry.get(&Value::String("identity".into())) {
                    Some(recorded) => identity_matches(recorded, &value_class),
                    None => true,
                };
                if identity_ok && entry.get(&Value::Symbol(method.clone().into())).is_some() {
                    found = true;
                    break;
                }
            }
        }
        if !found {
            return Ok(Value::Boolean(false));
        }
    }
    Ok(Value::Boolean(true))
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
                return Err(EvalError::custom("unexpected recur in a protocol method"));
            }
        }
    }
}

// ── Registration ─────────────────────────────────────────────────

const PROTOCOL_MAKE_META: NativeMetadata = NativeMetadata {
    params: &["name", "methods"],
    rest: None,
    category: "protocols",
    doc: "(protocol-make 'Name ['m1 …]) — 构造一等协议对象（defprotocol 的引擎）。
每个条目是方法名符号或 (name …) 声明；非方法声明与重复方法名均报 type-error。
协议是能力契约，extend-protocol 只接受声明过的方法。
  (protocol-make 'Printable (vector 'print))",
};

const PROTOCOL_EXTEND_META: NativeMetadata = NativeMetadata {
    params: &["protocol", "class", "method", "fn"],
    rest: None,
    category: "protocols",
    doc: "(protocol-extend! protocol 'Class 'method fn) — 为类安装协议实现（extend-protocol 的引擎）。
类身份在扩展时钉住：同名的新类不会继承该实现；内置叶类按名匹配。
  (protocol-extend! Printable 'Integer 'print (fn (n) (str n)))",
};

const PROTOCOL_DISPATCH_META: NativeMetadata = NativeMetadata {
    params: &["protocol", "method"],
    rest: Some("args"),
    category: "protocols",
    doc: "(protocol-dispatch protocol 'method this args…) — 按第一个实参的类
沿 CPL（最具体优先）选择实现并调用；无可适用实现报 type-error。
  (protocol-dispatch Printable 'print 42)",
};

const SATISFIES_Q_META: NativeMetadata = NativeMetadata {
    params: &["value", "protocol"],
    rest: None,
    category: "protocols",
    doc: "(satisfies? value protocol) — 判定 value 的类（沿 CPL）是否实现了
protocol 声明的全部方法。第二实参必须是协议对象：satisfies? 与 is-a 分离，
互不代用，类别错误报 type-error。
  (satisfies? 42 Printable)",
};

pub fn register(env: &Gc<Env>) {
    env.set_fn(
        "protocol-make".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("protocol-make", protocol_make_fn).with_metadata(&PROTOCOL_MAKE_META),
        )),
    );
    env.set_fn(
        "protocol-extend!".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("protocol-extend!", protocol_extend_fn)
                .with_metadata(&PROTOCOL_EXTEND_META),
        )),
    );
    env.set_fn(
        "protocol-dispatch".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("protocol-dispatch", protocol_dispatch_fn)
                .with_metadata(&PROTOCOL_DISPATCH_META),
        )),
    );
    env.set_fn(
        "satisfies?".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("satisfies?", satisfies_q_fn).with_metadata(&SATISFIES_Q_META),
        )),
    );
}

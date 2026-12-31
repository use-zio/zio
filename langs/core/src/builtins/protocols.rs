//! ADR-093 / Issue #103: behavior protocols unified onto the ZOS
//! `GenericFunction` (`GFObject`) dispatch engine —
//! `defprotocol` / `extend-protocol` / `protocol-dispatch` /
//! `protocol-generic` / `satisfies?`.
//!
//! A protocol is a first-class ZOS object: an instance of the canonical
//! kernel `Protocol` class stamped with the `PROTOCOL_OBJECT` flag. Each
//! declared method is backed by a real private `GFObject` stored inside
//! the protocol's `"gfs"` slot — method names never pollute the global
//! function namespace, while dispatch, CPL ordering, monomorphic /
//! epoch-invalidated caching, `:before`/`:after`/`:around` method
//! combination, `Layer` scoping, and `explain-dispatch` all run on the
//! single ZOS generic-function engine.
//!
//! Extensions pin the class IDENTITY resolved at extension time in the
//! `"identities"` slot, so revisions of the same class keep the
//! implementation (ADR-068) while an unrelated same-name class cannot
//! inherit it. Builtin leaf classes (no class object, no revision) keep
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
use crate::sexp::Sexp;
use crate::special::TailResult;
use crate::value::{Function, NativeFn, NativeMetadata, Value, ZosInstance};
use crate::zos::gf::{GFObject, GenericFunction, Method, MethodQualifier, Specializer};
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

fn protocol_gfs(instance: &ZosInstance) -> Result<im::HashMap<Value, Value>, EvalError> {
    match private_slot(instance, "gfs") {
        Some(Value::Map(entries)) => Ok((*entries).clone()),
        _ => Err(EvalError::custom(
            "malformed protocol: missing generic function table",
        )),
    }
}

fn protocol_gf_value(instance: &ZosInstance, method: &str) -> Result<Option<Value>, EvalError> {
    let gfs = protocol_gfs(instance)?;
    Ok(gfs.get(&Value::Symbol(method.into())).cloned())
}

fn protocol_identities(instance: &ZosInstance) -> im::HashMap<Value, Value> {
    match private_slot(instance, "identities") {
        Some(Value::Map(entries)) => (*entries).clone(),
        _ => im::HashMap::new(),
    }
}

fn set_protocol_identities(instance: &ZosInstance, identities: im::HashMap<Value, Value>) {
    instance
        .slots
        .borrow_mut()
        .insert("identities".into(), Value::Map(Arc::new(identities)));
}

fn downcast_gf(value: &Value) -> Result<&GFObject, EvalError> {
    let Value::Object(cell) = value else {
        return Err(EvalError::custom(
            "malformed protocol: generic function entry is not an object",
        ));
    };
    cell.inner()
        .as_any()
        .downcast_ref::<GFObject>()
        .ok_or_else(|| {
            EvalError::custom("malformed protocol: generic function entry is not a GFObject")
        })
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

/// Check that the selected primary method's receiver specializer matches
/// the class identity pinned when that class was extended on `protocol`.
fn primary_identity_ok(
    identities: &im::HashMap<Value, Value>,
    primary: &Gc<Method>,
    value_class: &ClassRef,
) -> bool {
    match primary.specializers.first() {
        Some(Specializer::Exact(class_name)) => {
            match identities.get(&Value::String(class_name.as_str().into())) {
                Some(recorded) => identity_matches(recorded, value_class),
                // Methods added directly onto the underlying GF (e.g. via
                // add-method! or a layer) have no protocol identity pin and
                // follow standard ZOS dispatch rules.
                None => true,
            }
        }
        _ => true,
    }
}

/// Wrap a callable `Value` into a `Gc<Function>` suitable for a ZOS `Method`.
fn callable_to_method_body(
    callable: &Value,
    engine: &dyn crate::context::EvalEngine,
) -> Result<Gc<Function>, EvalError> {
    match callable {
        Value::Function(f) => Ok(f.clone()),
        Value::NativeFunction(_) => {
            let wrapper_env = Gc::new(Env::new(Some(engine.env().clone())));
            wrapper_env.set("__proto_native".into(), callable.clone());
            let body = Sexp::List(
                im::Vector::from_iter([
                    Sexp::Symbol("apply".into(), None),
                    Sexp::Symbol("__proto_native".into(), None),
                    Sexp::Symbol("__proto_args".into(), None),
                ]),
                None,
            );
            Ok(Gc::new(Function {
                params: im::Vector::new(),
                rest_param: Some("__proto_args".into()),
                body,
                env: wrapper_env,
                compiled: None,
                doc: Default::default(),
                definition_site: std::cell::RefCell::new(None),
            }))
        }
        other => Err(EvalError::type_check_error(
            "a callable implementation",
            crate::zos::class::value_class_name(other),
        )),
    }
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
///
/// Each declared method is backed by its own private ZOS `GFObject` stored
/// inside the protocol's `"gfs"` slot.
pub fn protocol_make_fn(
    args: &[Value],
    _engine: &dyn crate::context::EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let name = match &args[0] {
        Value::Symbol(s) => *s,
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
    let mut gfs: im::HashMap<Value, Value> = im::HashMap::new();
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
        let gf = GenericFunction::new(format!("{name}/{method}"), vec!["this".into()]);
        let method_sym = Value::Symbol(method.into());
        gfs.insert(
            method_sym.clone(),
            Value::object(Box::new(GFObject::new(gf))),
        );
        methods.push(method_sym);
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
        .insert("gfs".into(), Value::Map(Arc::new(gfs)));
    instance.slots.borrow_mut().insert(
        "identities".into(),
        Value::Map(Arc::new(im::HashMap::new())),
    );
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
/// and installs a real ZOS `Method` on the method's backing `GFObject`;
/// bumps both the GF's `gf_dispatch_epoch` and the protocol epoch so caches
/// invalidate. Extension order: last extension wins deterministically.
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
        Value::Symbol(s) => *s,
        other => {
            return Err(EvalError::type_check_error(
                "a method name symbol",
                crate::zos::class::value_class_name(other),
            ));
        }
    };
    let body = callable_to_method_body(&args[3], engine)?;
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
    let gf_val = protocol_gf_value(protocol, &method)?.ok_or_else(|| {
        EvalError::custom(format!(
            "malformed protocol {}: missing generic function for {method}",
            protocol_name(protocol)
        ))
    })?;
    let gf_obj = downcast_gf(&gf_val)?;
    let zos_method = Gc::new(Method {
        specializers: vec![Specializer::Exact(class_name.clone())],
        qualifier: MethodQualifier::Primary,
        body,
        doc: Default::default(),
    });
    gf_obj.gf.upsert_method(zos_method);

    let mut identities = protocol_identities(protocol);
    identities.insert(Value::String(class_name.into()), identity);
    set_protocol_identities(protocol, identities);

    // Epoch bump: redefinition/extension invalidation hook (ADR-093 §2).
    let epoch = match private_slot(protocol, "epoch") {
        Some(Value::Integer(n)) => n,
        _ => 0,
    };
    protocol
        .slots
        .borrow_mut()
        .insert("epoch".into(), Value::Integer(epoch + 1));
    crate::builtins::types::bump_type_witness_epoch();
    Ok(args[0].clone())
}

/// `(protocol-generic protocol 'method)` → the backing ZOS `GFObject`
/// for `method` on `protocol`. Enables `explain-dispatch`, `add-method!`,
/// `:around`/`:before`/`:after` combination, and `Layer` extensions
/// without polluting the global function namespace.
pub fn protocol_generic_fn(
    args: &[Value],
    _engine: &dyn crate::context::EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let protocol = as_protocol(&args[0])?;
    let method = match &args[1] {
        Value::Symbol(s) => *s,
        other => {
            return Err(EvalError::type_check_error(
                "a method name symbol",
                crate::zos::class::value_class_name(other),
            ));
        }
    };
    protocol_gf_value(protocol, &method)?.ok_or_else(|| {
        EvalError::type_check_error(
            format!("a method declared by protocol {}", protocol_name(protocol)),
            format!("undeclared method {method}"),
        )
    })
}

/// `(protocol-dispatch protocol 'method args…)` → the implementation's
/// result. Dispatches through the method's backing ZOS `GFObject` (CPL
/// precedence, monomorphic cache, `ActiveLayers`, method combination);
/// no applicable implementation or mismatched pinned class identity is a
/// catchable `type-error`, never a silent fallback.
pub fn protocol_dispatch_fn(
    args: &[Value],
    engine: &dyn crate::context::EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() < 3 {
        return Err(EvalError::wrong_arg_count_min(3, args.len()));
    }
    let protocol = as_protocol(&args[0])?;
    let method = match &args[1] {
        Value::Symbol(s) => *s,
        other => {
            return Err(EvalError::type_check_error(
                "a method name symbol",
                crate::zos::class::value_class_name(other),
            ));
        }
    };
    let receiver = &args[2];
    let gf_val = protocol_gf_value(protocol, &method)?.ok_or_else(|| {
        EvalError::type_check_error(
            format!(
                "a class implementing protocol {} (method {method})",
                protocol_name(protocol)
            ),
            crate::zos::class::value_class_name(receiver),
        )
    })?;
    let gf_obj = downcast_gf(&gf_val)?;
    let value_class = class_of(receiver, engine)?;
    let layers = engine.active_layers();
    let plan = gf_obj
        .gf
        .dispatch(std::slice::from_ref(&value_class), layers.as_deref())?;
    let identities = protocol_identities(protocol);
    let applicable = plan
        .primary
        .first()
        .is_some_and(|primary| primary_identity_ok(&identities, primary, &value_class));
    if !applicable {
        return Err(EvalError::type_check_error(
            format!(
                "a class implementing protocol {} (method {method})",
                protocol_name(protocol)
            ),
            crate::zos::class::value_class_name(receiver),
        ));
    }
    let rest: Vec<Value> = args[2..].to_vec();
    let Value::Object(cell) = &gf_val else {
        unreachable!("downcast_gf checked Value::Object");
    };
    let tail = crate::zos::apply::try_apply(cell.inner(), rest, engine)
        .expect("GFObject is always callable")?;
    drive(tail, engine)
}

/// `(satisfies? value protocol)` → boolean. TRUE only when the value's
/// class (via ZOS GF dispatch over its CPL and active layers) has an
/// applicable primary method for EVERY method the protocol declares, with
/// matching pinned class identity. A non-protocol second argument is a
/// typed refusal — `satisfies?` never doubles as a class predicate (`is-a`
/// keeps that role), and vice versa.
/// Check whether `value_class` satisfies the protocol bound to `proto_name`
/// in `env` under `layers`. Used by ZOS `Specializer::Protocol` dispatch.
pub(crate) fn class_satisfies_protocol_name(
    value_class: &ClassRef,
    proto_name: &str,
    env: &Gc<Env>,
    layers: Option<&crate::zos::layer::ActiveLayers>,
) -> Result<bool, EvalError> {
    let Some(protocol_value) = env.get(proto_name) else {
        return Ok(false);
    };
    let Ok(protocol) = as_protocol(&protocol_value) else {
        return Ok(false);
    };
    let gfs = protocol_gfs(protocol)?;
    let identities = protocol_identities(protocol);
    for method in protocol_methods(protocol)? {
        let Some(gf_val) = gfs.get(&Value::Symbol(method.into())) else {
            return Ok(false);
        };
        let gf_obj = downcast_gf(gf_val)?;
        let plan = gf_obj
            .gf
            .dispatch(std::slice::from_ref(value_class), layers)?;
        let applicable = plan
            .primary
            .first()
            .is_some_and(|primary| primary_identity_ok(&identities, primary, value_class));
        if !applicable {
            return Ok(false);
        }
    }
    Ok(true)
}

pub fn satisfies_q_fn(
    args: &[Value],
    engine: &dyn crate::context::EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let (value, protocol_value) = (&args[0], &args[1]);
    let protocol = as_protocol(protocol_value)?;
    let gfs = protocol_gfs(protocol)?;
    let identities = protocol_identities(protocol);
    let value_class = class_of(value, engine)?;
    let layers = engine.active_layers();
    for method in protocol_methods(protocol)? {
        let Some(gf_val) = gfs.get(&Value::Symbol(method.into())) else {
            return Ok(Value::Boolean(false));
        };
        let gf_obj = downcast_gf(gf_val)?;
        let plan = gf_obj
            .gf
            .dispatch(std::slice::from_ref(&value_class), layers.as_deref())?;
        let applicable = plan
            .primary
            .first()
            .is_some_and(|primary| primary_identity_ok(&identities, primary, &value_class));
        if !applicable {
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
每个声明的方法由独立的私有 ZOS 泛型函数对象承载，不污染全局函数槽。
  (protocol-make 'Printable (vector 'print))",
};

const PROTOCOL_EXTEND_META: NativeMetadata = NativeMetadata {
    params: &["protocol", "class", "method", "fn"],
    rest: None,
    category: "protocols",
    doc: "(protocol-extend! protocol 'Class 'method fn) — 为类安装协议实现（extend-protocol 的引擎）。
底层注册到对应方法的 ZOS 泛型函数并钉住类身份：同名的新类不会继承该实现；内置叶类按名匹配。
  (protocol-extend! Printable 'Integer 'print (fn (n) (str n)))",
};

const PROTOCOL_GENERIC_META: NativeMetadata = NativeMetadata {
    params: &["protocol", "method"],
    rest: None,
    category: "protocols",
    doc: "(protocol-generic protocol 'method) — 返回协议中指定方法背后的 ZOS 泛型函数对象，
可直接交给 explain-dispatch、add-method! 或 Layer 组合使用，而无需污染全局函数命名空间。
  (explain-dispatch (protocol-generic Printable 'print) 42)",
};

const PROTOCOL_DISPATCH_META: NativeMetadata = NativeMetadata {
    params: &["protocol", "method"],
    rest: Some("args"),
    category: "protocols",
    doc: "(protocol-dispatch protocol 'method this args…) — 通过方法背后的 ZOS 泛型函数
按第一个实参的类沿 CPL（含活跃 Layer 与方法组合）选择实现并调用；无可适用实现报 type-error。
  (protocol-dispatch Printable 'print 42)",
};

const SATISFIES_Q_META: NativeMetadata = NativeMetadata {
    params: &["value", "protocol"],
    rest: None,
    category: "protocols",
    doc: "(satisfies? value protocol) — 判定 value 的类（沿 CPL 与活跃 Layer）是否实现了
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
        "protocol-generic".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("protocol-generic", protocol_generic_fn)
                .with_metadata(&PROTOCOL_GENERIC_META),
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

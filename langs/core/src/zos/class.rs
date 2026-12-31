use crate::error::EvalError;
use crate::gc::{Gc, Trace};
use crate::value::Value;
use crate::zos::object::{Class, ClassRef};

/// Global registry of built-in classes.
#[derive(Debug)]
pub struct ClassRegistry {
    /// Built-in classes keyed by name.
    classes: Vec<ClassRef>,
}

impl ClassRegistry {
    pub fn new() -> Self {
        ClassRegistry {
            classes: Vec::new(),
        }
    }

    /// Register a class. Returns error if name already taken.
    pub fn register(&mut self, class: ClassRef) -> Result<(), EvalError> {
        if self.find_by_name(&class.name).is_some() {
            return Err(EvalError::custom(format!(
                "class already defined: {}",
                class.name
            )));
        }
        self.classes.push(class);
        Ok(())
    }

    /// Find a class by name.
    pub fn find_by_name(&self, name: &str) -> Option<ClassRef> {
        self.classes.iter().find(|c| c.name == name).cloned()
    }

    /// Get the class-of a Value (the most specific class).
    pub fn class_of(&self, val: &Value, top: &ClassRef) -> ClassRef {
        match val {
            Value::Nil => self.find_by_name("Nil").unwrap_or_else(|| top.clone()),
            Value::Boolean(_) => self.find_by_name("Boolean").unwrap_or_else(|| top.clone()),
            Value::Integer(_) | Value::BigInt(_) => {
                self.find_by_name("Integer").unwrap_or_else(|| top.clone())
            }
            Value::Float(_) => self.find_by_name("Float").unwrap_or_else(|| top.clone()),
            Value::Rational(_) => self.find_by_name("Rational").unwrap_or_else(|| top.clone()),
            Value::Complex(_) => self.find_by_name("Complex").unwrap_or_else(|| top.clone()),
            Value::String(_) => self.find_by_name("String").unwrap_or_else(|| top.clone()),
            Value::Symbol(_) | Value::DsRef(_) => {
                self.find_by_name("Symbol").unwrap_or_else(|| top.clone())
            }
            Value::Keyword(_) => self.find_by_name("Keyword").unwrap_or_else(|| top.clone()),
            Value::List(_) => self.find_by_name("List").unwrap_or_else(|| top.clone()),
            Value::Vector(_) => self.find_by_name("Vector").unwrap_or_else(|| top.clone()),
            Value::Map(_) => self.find_by_name("Map").unwrap_or_else(|| top.clone()),
            Value::Set(_) => self.find_by_name("Set").unwrap_or_else(|| top.clone()),
            Value::Function(_) => self.find_by_name("Function").unwrap_or_else(|| top.clone()),
            Value::Package(_) => self.find_by_name("Package").unwrap_or_else(|| top.clone()),
            Value::NativeFunction(_) => self
                .find_by_name("NativeFunction")
                .unwrap_or_else(|| top.clone()),
            Value::Macro(_) => self.find_by_name("Macro").unwrap_or_else(|| top.clone()),
            Value::Char(_) => self
                .find_by_name("Character")
                .unwrap_or_else(|| top.clone()),
            Value::Object(o) => o.header().class.clone(),
            Value::Condition(_) => self
                .find_by_name("Condition")
                .unwrap_or_else(|| top.clone()),
            Value::Buffer(_) => self.find_by_name("Buffer").unwrap_or_else(|| top.clone()),
            Value::Bytes(_) => self.find_by_name("Bytes").unwrap_or_else(|| top.clone()),
            Value::ByteView(_) => self.find_by_name("ByteView").unwrap_or_else(|| top.clone()),
            Value::ByteBuilder(_) => self
                .find_by_name("ByteBuilder")
                .unwrap_or_else(|| top.clone()),
            Value::Future(_) => self.find_by_name("Future").unwrap_or_else(|| top.clone()),
            Value::Channel(_) => self.find_by_name("Channel").unwrap_or_else(|| top.clone()),
            Value::Continuation(_) => self
                .find_by_name("Continuation")
                .unwrap_or_else(|| top.clone()),
            Value::OpaqueHandle(_) => top.clone(),
        }
    }
}

/// Create the built-in class hierarchy.
pub fn make_builtin_classes() -> Vec<ClassRef> {
    let mut classes = Vec::new();

    // Top class (TObject)
    let top = Gc::new(Class {
        shared: Default::default(),
        metaclass: Default::default(),
        sealed: false,
        version: None,
        doc: Default::default(),
        name: "TObject".into(),
        superclasses: Vec::new(),
        slots: Vec::new(),
        cpl: vec!["TObject".into()],
    });
    classes.push(top.clone());

    // Immediate type classes
    for name in &[
        "Nil",
        "Boolean",
        "Integer",
        "Float",
        "String",
        "Symbol",
        "Keyword",
        "List",
        "Vector",
        "Map",
        "Function",
        "NativeFunction",
        "Macro",
        "Character",
        "Buffer",
        "Future",
        "Channel",
    ] {
        let cpl = vec![name.to_string(), "TObject".into()];
        let c = Gc::new(Class {
            shared: Default::default(),
            metaclass: Default::default(),
            sealed: false,
            version: None,
            doc: Default::default(),
            name: name.to_string(),
            superclasses: vec![top.clone()],
            slots: Vec::new(),
            cpl,
        });
        classes.push(c);
    }

    classes
}

/// Resolve a class reference to its active revision: the revision pinned by
/// an in-flight generic call if one is active for this identity, otherwise the
/// identity's committed revision (ADR-068 / ADR-085).
///
/// A PENDING candidate — a revision built but not yet committed, the one a
/// `validate-superclass` hook observes — resolves to itself: the identity
/// has either no committed revision at all (a first definition) or one
/// older than the candidate, and in both cases the candidate is the only
/// revision that should be visible through it.
pub fn committed_class(class: &ClassRef) -> ClassRef {
    let Some(version) = class.version.as_ref() else {
        return class.clone();
    };
    let Some(current) = version.identity.current_opt() else {
        return class.clone();
    };
    let current_number = current.version.as_ref().map(|v| v.number).unwrap_or(0);
    if current_number <= version.number {
        return class.clone();
    }
    match pinned_version(&version.identity) {
        Some(pinned) => {
            let mut cursor = Some(current);
            while let Some(rev) = cursor {
                let Some(v) = rev.version.as_ref() else {
                    break;
                };
                if v.number == pinned {
                    return rev;
                }
                cursor = v.previous.clone();
            }
            version.identity.current()
        }
        None => version.identity.current(),
    }
}

/// Canonical built-in class hierarchy entry for a non-object value type
/// (with `TObject` as root, matching `make_builtin_classes`).
pub fn builtin_class_ref(name: &str) -> ClassRef {
    let tobject = Gc::new(Class {
        shared: Default::default(),
        metaclass: Default::default(),
        sealed: false,
        version: None,
        doc: Default::default(),
        name: "TObject".into(),
        superclasses: Vec::new(),
        slots: Vec::new(),
        cpl: vec!["TObject".into()],
    });
    if name == "TObject" {
        return tobject;
    }
    Gc::new(Class {
        shared: Default::default(),
        metaclass: Default::default(),
        sealed: false,
        version: None,
        doc: Default::default(),
        name: name.to_string(),
        superclasses: vec![tobject],
        slots: Vec::new(),
        cpl: vec![name.to_string(), "TObject".into()],
    })
}

/// The canonical `StandardClass` entry for a context with no bound
/// `StandardClass` (a bare evaluation host): synthesized on the fly and
/// revision-less, so two lookups compare equal by NAME
/// (`class_identity_matches` treats revision-less classes that way). A
/// bootstrapped session binds a real `StandardClass` object instead —
/// see `install_meta_protocol` — and every identity-bearing resolution
/// prefers it.
pub fn standard_class_ref() -> ClassRef {
    builtin_class_ref("StandardClass")
}

/// The session's canonical `StandardClass`: the class object the name is
/// bound to in the environment chain (ADR-089 元对象闭环). This is what
/// makes `(eq? (class-of C) StandardClass)` hold — the reflection
/// returns exactly the object the program's name denotes. `None` when no
/// environment carries the binding; the synthesized revision-less entry
/// keeps the protocol total there.
pub fn canonical_standard_class(env: &Gc<crate::env::Env>) -> Option<ClassRef> {
    let value = env.get("StandardClass")?;
    class_object_ref(&value)
}

/// The `ClassRef` a class OBJECT value denotes, if the value is one.
pub fn class_object_ref(value: &Value) -> Option<ClassRef> {
    let Value::Object(object) = value else {
        return None;
    };
    let instance = object
        .inner()
        .as_any()
        .downcast_ref::<crate::value::ZosInstance>()?;
    if !instance
        .header
        .flags
        .contains(crate::zos::object::ObjectFlags::CLASS_OBJECT)
    {
        return None;
    }
    Some(instance.header.class.clone())
}

/// The metaclass `class` is an instance of (ADR-089): the explicitly
/// recorded `(:metaclass MC)` resolved to its committed revision, or the
/// session's canonical `StandardClass` for every class that did not
/// name one.
pub fn effective_metaclass(class: &ClassRef, env: &Gc<crate::env::Env>) -> ClassRef {
    match class.metaclass.borrow().clone() {
        Some(metaclass) => committed_class(&metaclass),
        None => canonical_standard_class(env).unwrap_or_else(standard_class_ref),
    }
}

/// The metaclass name `class` presents to reflection (`class-of` on a
/// class object).
pub fn metaclass_name(class: &ClassRef, env: &Gc<crate::env::Env>) -> String {
    effective_metaclass(class, env).name.clone()
}

/// The class OBJECT the metaclass of `class` presents to reflection
/// (ADR-089): the object its name is bound to, so
/// `(eq? (class-of C) MC)` holds in every face. A metaclass that is not
/// bound in the environment (a synthetic canonical) presents a fresh
/// class object.
pub fn metaclass_object(class: &ClassRef, env: &Gc<crate::env::Env>) -> Result<Value, EvalError> {
    let metaclass = effective_metaclass(class, env);
    if let Some(value) = env.get(&metaclass.name) {
        if let Some(denoted) = class_object_ref(&value) {
            if class_identity_matches(&denoted, &metaclass) {
                return Ok(value);
            }
        }
    }
    Ok(new_class_object(&metaclass))
}

/// A fresh class OBJECT for a class (the `CLASS_OBJECT`-flagged instance
/// whose header denotes it) — the shape `bind_class` publishes.
pub fn new_class_object(class: &ClassRef) -> Value {
    let mut instance = crate::value::ZosInstance::new(class.clone());
    instance.header.flags = crate::zos::object::ObjectFlags::MUTABLE
        .with(crate::zos::object::ObjectFlags::CLASS_OBJECT);
    Value::object(Box::new(instance))
}

/// Resolve a `(:metaclass MC)` option name to the metaclass the class
/// will be an instance of. The name must denote a class object — a
/// wrong binding rejects the definition before any transaction starts.
pub fn resolve_metaclass(env: &Gc<crate::env::Env>, name: &str) -> Result<ClassRef, EvalError> {
    let value = env
        .get(name)
        .ok_or_else(|| EvalError::custom(format!("metaclass not found: {name}")))?;
    class_object_ref(&value)
        .ok_or_else(|| EvalError::custom(format!("metaclass must be a class object: {name}")))
}

/// Class-identity equality for metaclass options: the same revision of
/// one identity, or the same revision-less canonical entry by name.
pub fn same_class(a: &ClassRef, b: &Option<ClassRef>) -> bool {
    let Some(b) = b else {
        return false;
    };
    if ptr_eq(a, b) {
        return true;
    }
    match (&a.version, &b.version) {
        (Some(va), Some(vb)) => ptr_eq(&va.identity, &vb.identity),
        (None, None) => a.name == b.name,
        _ => false,
    }
}

thread_local! {
    /// Re-entrancy guard for the `validate-superclass` hook: a method
    /// body that defines a class skips the hook instead of recursing
    /// without a base case (ADR-089 元循环安全).
    static VALIDATING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Run the `validate-superclass` meta-protocol hook (ADR-089) for a
/// candidate class: for every direct superclass, the generic function
/// `validate-superclass` is called with the candidate class object and
/// the superclass object; any non-`true` result rejects the definition.
///
/// The rejection happens BEFORE anything is committed: the candidate's
/// revision number is not consumed (see `commit`), no binding changes,
/// and the old revision stays in effect (ADR-068 决定 1). With no
/// `validate-superclass` binding (or no methods on it) the hook is a
/// no-op — the protocol is opt-in through its methods.
pub fn validate_superclasses(class: &ClassRef, engine: &dyn EvalEngine) -> Result<(), EvalError> {
    if VALIDATING.with(std::cell::Cell::get) {
        return Ok(());
    }
    let Some(generic_value) = engine.env().get_fn("validate-superclass") else {
        return Ok(());
    };
    let Value::Object(cell) = &generic_value else {
        return Ok(());
    };
    let Some(generic) = crate::zos::gf::gf_shared(cell.inner()) else {
        return Ok(());
    };
    if generic.methods().is_empty() {
        return Ok(());
    }
    let candidate = new_class_object(class);
    VALIDATING.with(|guard| guard.set(true));
    let result = (|| -> Result<(), EvalError> {
        for superclass in &class.superclasses {
            let verdict = crate::bytecode::call_value(
                generic_value.clone(),
                vec![candidate.clone(), new_class_object(superclass)],
                engine,
            )?;
            if !matches!(verdict, Value::Boolean(true)) {
                return Err(EvalError::custom(format!(
                    "validate-superclass rejected class {} inheriting {}",
                    class.name, superclass.name
                )));
            }
        }
        Ok(())
    })();
    VALIDATING.with(|guard| guard.set(false));
    result
}

/// ADR-011 / R-ZOS-10 Family 1: run customizable class finalization meta-protocols
/// (`compute-class-precedence-list`, `compute-slots`, `finalize-inheritance`)
/// before committing a non-`:sealed` class revision. Any error aborts the
/// transaction so the old revision (if any) stays in effect.
fn run_class_finalization_protocols(
    class: ClassRef,
    engine: &dyn EvalEngine,
) -> Result<ClassRef, EvalError> {
    if class.sealed {
        return Ok(class);
    }
    let flags = engine.env().amop_flags_bits();
    if (flags & crate::zos::gf::AMOP_CLASS_FINALIZE_MASK) == 0 {
        return Ok(class);
    }
    let mut candidate = class;
    let reentry_key = crate::builtins::zos_access::class_reentry_key(&candidate);

    // 1. compute-class-precedence-list
    if (flags & crate::zos::gf::AMOP_COMPUTE_CPL) != 0 {
        if let Some(cpl_val) = crate::builtins::zos_access::try_call_amop_gf(
            "compute-class-precedence-list",
            reentry_key,
            vec![new_class_object(&candidate)],
            engine,
        )? {
            let items: Vec<Value> = match &cpl_val {
                Value::Vector(v) => v.iter().cloned().collect(),
                Value::List(lp) => lp.items.iter().cloned().collect(),
                other => {
                    return Err(EvalError::type_error(
                        "vector or list of class names",
                        other.value_type(),
                    ));
                }
            };
            let mut new_cpl = Vec::with_capacity(items.len());
            for item in items {
                match item {
                    Value::Symbol(s) => new_cpl.push(s.to_string()),
                    Value::String(s) => new_cpl.push(s.to_string()),
                    Value::Object(o) => new_cpl.push(o.header().class.name.clone()),
                    other => {
                        return Err(EvalError::type_error(
                            "symbol, string, or class",
                            other.value_type(),
                        ));
                    }
                }
            }
            if new_cpl.is_empty() {
                return Err(EvalError::custom(format!(
                    "compute-class-precedence-list returned empty CPL for {}",
                    candidate.name
                )));
            }
            if new_cpl != candidate.cpl {
                let updated = Gc::new(Class {
                    shared: RefCell::new(candidate.shared.borrow().clone()),
                    metaclass: RefCell::new(candidate.metaclass.borrow().clone()),
                    sealed: candidate.sealed,
                    version: candidate.version.clone(),
                    doc: RefCell::new(candidate.doc.borrow().clone()),
                    name: candidate.name.clone(),
                    superclasses: candidate.superclasses.clone(),
                    slots: candidate.slots.clone(),
                    cpl: new_cpl,
                });
                candidate = updated;
            }
        }
    }

    // 2. compute-slots
    if (flags & crate::zos::gf::AMOP_COMPUTE_SLOTS) != 0 {
        if let Some(slots_val) = crate::builtins::zos_access::try_call_amop_gf(
            "compute-slots",
            reentry_key,
            vec![new_class_object(&candidate)],
            engine,
        )? {
            let items: Vec<Value> = match &slots_val {
                Value::Vector(v) => v.iter().cloned().collect(),
                Value::List(lp) => lp.items.iter().cloned().collect(),
                Value::Nil => Vec::new(),
                other => {
                    return Err(EvalError::type_error(
                        "vector or list of slot definitions",
                        other.value_type(),
                    ));
                }
            };
            let existing = effective_slots(&candidate);
            let mut new_slots = Vec::with_capacity(items.len());
            let make_synth_slot =
                |name: String,
                 initargs: Vec<String>,
                 scope: SlotScope,
                 base: Option<&SlotDefinition>| SlotDefinition {
                    name,
                    initargs,
                    initform: base.and_then(|b| b.initform.clone()),
                    initform_sexp: base.and_then(|b| b.initform_sexp.clone()),
                    initform_env: base.and_then(|b| b.initform_env.clone()),
                    definition_site: base.and_then(|b| b.definition_site),
                    accessor: base.and_then(|b| b.accessor.clone()),
                    reader: base.and_then(|b| b.reader.clone()),
                    writer: base.and_then(|b| b.writer.clone()),
                    arg_banned: base.is_some_and(|b| b.arg_banned),
                    arg_given: base.is_some_and(|b| b.arg_given),
                    scope,
                    required: base.is_some_and(|b| b.required),
                    readonly: base.is_some_and(|b| b.readonly),
                    type_name: base.and_then(|b| b.type_name.clone()),
                    type_spec: base.and_then(|b| b.type_spec.clone()),
                    type_env: base.and_then(|b| b.type_env.clone()),
                    doc: RefCell::new(base.and_then(|b| b.doc.borrow().clone())),
                };
            for item in items {
                match item {
                    Value::Symbol(s) | Value::Keyword(s) => {
                        let name = s.to_string();
                        if let Some(found) = existing.iter().find(|d| d.name == name) {
                            new_slots.push(found.clone());
                        } else {
                            new_slots.push(make_synth_slot(
                                name.clone(),
                                vec![name],
                                SlotScope::Instance,
                                None,
                            ));
                        }
                    }
                    Value::String(s) => {
                        let name = s.to_string();
                        if let Some(found) = existing.iter().find(|d| d.name == name) {
                            new_slots.push(found.clone());
                        } else {
                            new_slots.push(make_synth_slot(
                                name.clone(),
                                vec![name],
                                SlotScope::Instance,
                                None,
                            ));
                        }
                    }
                    Value::Map(m) => {
                        let name = match m.get(&Value::Keyword("name".into())) {
                            Some(Value::Symbol(s)) | Some(Value::Keyword(s)) => s.to_string(),
                            Some(Value::String(s)) => s.to_string(),
                            _ => {
                                return Err(EvalError::invalid_form(
                                    "compute-slots map entry requires :name",
                                ));
                            }
                        };
                        let base = existing.iter().find(|d| d.name == name);
                        let initargs = match m.get(&Value::Keyword("initarg".into())) {
                            Some(Value::Symbol(s)) | Some(Value::Keyword(s)) => vec![s.to_string()],
                            Some(Value::String(s)) => vec![s.to_string()],
                            Some(Value::Nil) => Vec::new(),
                            _ => base
                                .map(|b| b.initargs.clone())
                                .unwrap_or_else(|| vec![name.clone()]),
                        };
                        let scope = match m.get(&Value::Keyword("allocation".into())) {
                            Some(Value::Keyword(k)) if k.as_str() == "class" => SlotScope::Class,
                            Some(Value::Keyword(k)) if k.as_str() == "instance" => {
                                SlotScope::Instance
                            }
                            _ => base.map_or(SlotScope::Instance, |b| b.scope),
                        };
                        new_slots.push(make_synth_slot(name, initargs, scope, base));
                    }
                    other => {
                        return Err(EvalError::type_error(
                            "slot name or slot definition map",
                            other.value_type(),
                        ));
                    }
                }
            }
            let updated = Gc::new(Class {
                shared: RefCell::new(candidate.shared.borrow().clone()),
                metaclass: RefCell::new(candidate.metaclass.borrow().clone()),
                sealed: candidate.sealed,
                version: candidate.version.clone(),
                doc: RefCell::new(candidate.doc.borrow().clone()),
                name: candidate.name.clone(),
                superclasses: candidate.superclasses.clone(),
                slots: new_slots,
                cpl: candidate.cpl.clone(),
            });
            candidate = updated;
        }
    }

    // 3. finalize-inheritance
    if (flags & crate::zos::gf::AMOP_FINALIZE_INHERITANCE) != 0 {
        let _ = crate::builtins::zos_access::try_call_amop_gf(
            "finalize-inheritance",
            reentry_key,
            vec![new_class_object(&candidate)],
            engine,
        )?;
    }

    Ok(candidate)
}

/// Bind the metaclass protocol into a base environment (ADR-089): the
/// canonical `StandardClass` — its own metaclass, so the meta-closure
/// bottom is `(class-of StandardClass)` is `StandardClass` — and the
/// `validate-superclass` generic function with its permissive default
/// method.
pub fn install_meta_protocol(env: &Gc<crate::env::Env>) {
    let tobject = builtin_class_ref("TObject");
    let standard_object = Gc::new(Class {
        shared: Default::default(),
        metaclass: Default::default(),
        sealed: false,
        version: None,
        doc: Default::default(),
        name: "StandardObject".into(),
        superclasses: vec![tobject.clone()],
        slots: Vec::new(),
        cpl: vec!["StandardObject".into(), "TObject".into()],
    });
    let standard = Gc::new(Class {
        shared: Default::default(),
        metaclass: Default::default(),
        sealed: false,
        version: None,
        doc: Default::default(),
        name: "StandardClass".into(),
        superclasses: vec![standard_object.clone()],
        slots: Vec::new(),
        cpl: vec![
            "StandardClass".into(),
            "StandardObject".into(),
            "TObject".into(),
        ],
    });
    *standard.metaclass.borrow_mut() = Some(standard.clone());
    *standard_object.metaclass.borrow_mut() = Some(standard.clone());
    bind_class(env, "StandardObject", &standard_object);
    bind_class(env, "StandardClass", &standard);

    // ADR-011 / R-ZOS-10: complete 8-class standard metaobject closure.
    for meta_name in [
        "DirectSlotDefinition",
        "EffectiveSlotDefinition",
        "StandardGenericFunction",
        "StandardMethod",
        "MethodCombination",
        "Layer",
    ] {
        let meta = Gc::new(Class {
            shared: Default::default(),
            metaclass: std::cell::RefCell::new(Some(standard.clone())),
            sealed: false,
            version: None,
            doc: Default::default(),
            name: meta_name.into(),
            superclasses: vec![standard_object.clone()],
            slots: Vec::new(),
            cpl: vec![meta_name.into(), "StandardObject".into(), "TObject".into()],
        });
        bind_class(env, meta_name, &meta);
    }

    use crate::zos::gf::{
        AMOP_ALLOCATE_INSTANCE, AMOP_COMPUTE_APPLICABLE_METHODS,
        AMOP_COMPUTE_APPLICABLE_METHODS_USING_CLASSES, AMOP_COMPUTE_CPL,
        AMOP_COMPUTE_EFFECTIVE_METHOD, AMOP_COMPUTE_SLOTS, AMOP_FINALIZE_INHERITANCE,
        AMOP_INITIALIZE_INSTANCE, AMOP_SET_SLOT_VALUE_USING_CLASS, AMOP_SHARED_INITIALIZE,
        AMOP_SLOT_BOUND_USING_CLASS, AMOP_SLOT_MISSING, AMOP_SLOT_UNBOUND,
        AMOP_SLOT_VALUE_USING_CLASS, AMOP_UPDATE_INSTANCE_DIFFERENT,
        AMOP_UPDATE_INSTANCE_REDEFINED, GFObject, GenericFunction, Method, MethodQualifier,
        Specializer,
    };
    let body = Gc::new(crate::value::Function {
        params: im::Vector::from_iter(["class".to_string(), "superclass".to_string()]),
        rest_param: None,
        body: crate::sexp::Sexp::Boolean(true),
        env: env.clone(),
        compiled: None,
        doc: Default::default(),
        definition_site: std::cell::RefCell::new(None),
    });
    let method = Gc::new(Method {
        specializers: vec![Specializer::T, Specializer::T],
        qualifier: MethodQualifier::Primary,
        body,
        doc: Default::default(),
    });
    let generic = GenericFunction::new(
        "validate-superclass".into(),
        vec!["class".into(), "superclass".into()],
    );
    generic.add_method(method);
    env.set_fn(
        "validate-superclass".to_string(),
        Value::object(Box::new(GFObject::new(generic))),
    );

    // Helper: install a customizable AMOP protocol generic function with a
    // default primary method delegating to a private kernel native function
    // (never exposed in the user environment) and bound to the session's
    // O(1) fast-path bitmap.
    let flags = env.amop_flags();
    let install_protocol_gf = |name: &str,
                               params: &[&str],
                               rest: Option<&str>,
                               bit: u32,
                               native: crate::value::NativeFn| {
        let closure_env = Gc::new(crate::env::Env::new(Some(env.clone())));
        let native_val = Value::NativeFunction(std::sync::Arc::new(native));
        closure_env.set("__amop_default_impl".into(), native_val.clone());
        closure_env.set_fn("__amop_default_impl".into(), native_val);
        let body_sexp = if let Some(rest_name) = rest {
            let mut apply_args = Vec::with_capacity(params.len() + 2);
            apply_args.push(crate::sexp::Sexp::Symbol("apply".into(), None));
            apply_args.push(crate::sexp::Sexp::Symbol(
                "__amop_default_impl".into(),
                None,
            ));
            for p in params {
                apply_args.push(crate::sexp::Sexp::Symbol((*p).into(), None));
            }
            apply_args.push(crate::sexp::Sexp::Symbol(rest_name.into(), None));
            crate::sexp::Sexp::List(im::Vector::from_iter(apply_args), None)
        } else {
            let mut call_args = Vec::with_capacity(params.len() + 1);
            call_args.push(crate::sexp::Sexp::Symbol(
                "__amop_default_impl".into(),
                None,
            ));
            for p in params {
                call_args.push(crate::sexp::Sexp::Symbol((*p).into(), None));
            }
            crate::sexp::Sexp::List(im::Vector::from_iter(call_args), None)
        };
        let default_fn = Gc::new(crate::value::Function {
            params: im::Vector::from_iter(params.iter().map(|s| (*s).to_string())),
            rest_param: rest.map(|s| s.to_string()),
            body: body_sexp,
            env: closure_env,
            compiled: None,
            doc: Default::default(),
            definition_site: std::cell::RefCell::new(None),
        });
        let default_method = Gc::new(Method {
            specializers: vec![Specializer::T; params.len()],
            qualifier: MethodQualifier::Primary,
            body: default_fn,
            doc: Default::default(),
        });
        let gf = GenericFunction::new(
            name.to_string(),
            params.iter().map(|s| (*s).to_string()).collect(),
        );
        gf.add_method(default_method);
        gf.bind_protocol_flag(flags.clone(), bit, 1);
        env.set_fn(name.to_string(), Value::object(Box::new(GFObject::new(gf))));
    };

    // ADR-011 / R-ZOS-10 Family 2: Instance & Slot customizable meta-protocols.
    install_protocol_gf(
        "slot-value-using-class",
        &["class", "instance", "slot"],
        None,
        AMOP_SLOT_VALUE_USING_CLASS,
        crate::builtins::zos_access::resolve_amop_default_native(
            "amop--default-slot-value-using-class",
        )
        .expect("amop default native"),
    );
    install_protocol_gf(
        "set-slot-value-using-class!",
        &["value", "class", "instance", "slot"],
        None,
        AMOP_SET_SLOT_VALUE_USING_CLASS,
        crate::builtins::zos_access::resolve_amop_default_native(
            "amop--default-set-slot-value-using-class!",
        )
        .expect("amop default native"),
    );
    install_protocol_gf(
        "slot-bound?-using-class",
        &["class", "instance", "slot"],
        None,
        AMOP_SLOT_BOUND_USING_CLASS,
        crate::builtins::zos_access::resolve_amop_default_native(
            "amop--default-slot-bound?-using-class",
        )
        .expect("amop default native"),
    );
    install_protocol_gf(
        "slot-unbound",
        &["class", "instance", "slot"],
        None,
        AMOP_SLOT_UNBOUND,
        crate::builtins::zos_access::resolve_amop_default_native("amop--default-slot-unbound")
            .expect("amop default native"),
    );
    install_protocol_gf(
        "slot-missing",
        &["class", "instance", "slot", "operation"],
        None,
        AMOP_SLOT_MISSING,
        crate::builtins::zos_access::resolve_amop_default_native("amop--default-slot-missing")
            .expect("amop default native"),
    );
    install_protocol_gf(
        "allocate-instance",
        &["class"],
        None,
        AMOP_ALLOCATE_INSTANCE,
        crate::builtins::zos_access::resolve_amop_default_native("amop--default-allocate-instance")
            .expect("amop default native"),
    );
    install_protocol_gf(
        "initialize-instance",
        &["instance", "initargs"],
        None,
        AMOP_INITIALIZE_INSTANCE,
        crate::builtins::zos_access::resolve_amop_default_native(
            "amop--default-initialize-instance",
        )
        .expect("amop default native"),
    );
    install_protocol_gf(
        "shared-initialize",
        &["instance", "slot-names", "initargs"],
        None,
        AMOP_SHARED_INITIALIZE,
        crate::builtins::zos_access::resolve_amop_default_native("amop--default-shared-initialize")
            .expect("amop default native"),
    );

    // ADR-011 / R-ZOS-10 Family 1: Class finalization & inheritance meta-protocols.
    install_protocol_gf(
        "compute-class-precedence-list",
        &["class"],
        None,
        AMOP_COMPUTE_CPL,
        crate::builtins::zos_access::resolve_amop_default_native(
            "amop--default-compute-class-precedence-list",
        )
        .expect("amop default native"),
    );
    install_protocol_gf(
        "compute-slots",
        &["class"],
        None,
        AMOP_COMPUTE_SLOTS,
        crate::builtins::zos_access::resolve_amop_default_native("amop--default-compute-slots")
            .expect("amop default native"),
    );
    install_protocol_gf(
        "finalize-inheritance",
        &["class"],
        None,
        AMOP_FINALIZE_INHERITANCE,
        crate::builtins::zos_access::resolve_amop_default_native(
            "amop--default-finalize-inheritance",
        )
        .expect("amop default native"),
    );

    // ADR-011 / R-ZOS-10 Family 3 & 4: Dispatch & method-combination meta-protocols.
    install_protocol_gf(
        "compute-applicable-methods",
        &["gf", "args"],
        None,
        AMOP_COMPUTE_APPLICABLE_METHODS,
        crate::builtins::zos_access::resolve_amop_default_native(
            "amop--default-compute-applicable-methods",
        )
        .expect("amop default native"),
    );
    install_protocol_gf(
        "compute-applicable-methods-using-classes",
        &["gf", "classes"],
        None,
        AMOP_COMPUTE_APPLICABLE_METHODS_USING_CLASSES,
        crate::builtins::zos_access::resolve_amop_default_native(
            "amop--default-compute-applicable-methods-using-classes",
        )
        .expect("amop default native"),
    );
    install_protocol_gf(
        "compute-effective-method",
        &["gf", "method-combination", "methods"],
        None,
        AMOP_COMPUTE_EFFECTIVE_METHOD,
        crate::builtins::zos_access::resolve_amop_default_native(
            "amop--default-compute-effective-method",
        )
        .expect("amop default native"),
    );

    // ADR-011 / R-ZOS-10 Family 5: Instance redefinition & class-change meta-protocols.
    install_protocol_gf(
        "update-instance-for-redefined-class",
        &[
            "instance",
            "added-slots",
            "discarded-slots",
            "property-list",
        ],
        None,
        AMOP_UPDATE_INSTANCE_REDEFINED,
        crate::builtins::zos_access::resolve_amop_default_native(
            "amop--default-update-instance-for-redefined-class",
        )
        .expect("amop default native"),
    );
    install_protocol_gf(
        "update-instance-for-different-class",
        &["previous", "current", "initargs"],
        None,
        AMOP_UPDATE_INSTANCE_DIFFERENT,
        crate::builtins::zos_access::resolve_amop_default_native(
            "amop--default-update-instance-for-different-class",
        )
        .expect("amop default native"),
    );
}

// ── ADR-088 §2: the kernel Effect / Condition / Error roots ─────────
//
// The roots' identity and inheritance promises are maintained by the
// kernel: `Effect` is the root every performable instance belongs to,
// `Condition` inherits `Effect`, `Error` inherits `Condition`. Ordinary
// business classes join through explicit inheritance (effective C3
// multiple inheritance included); a definition transaction that would
// redefine a root is refused — the root relations are readonly.
//
// Identity, not names: the roots are marked on their `ClassIdentity` at
// bootstrap (`ClassIdentity::kernel`), and every membership check below
// compares that mark. No code path may substitute a same-name class for
// a root (a user can shadow the base-env binding, but the mark — and
// therefore dispatch — is unaffected), and no thread-local table stands
// between contexts: each session's root handles live on its own base
// environment.

/// The kernel roots, in inheritance order (`Effect` → `Condition` →
/// `Error`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KernelRoot {
    Effect,
    Condition,
    Error,
}

/// The per-session kernel root handles (ADR-088 §2), owned by the base
/// environment the bootstrap installed them into. Never a thread-local
/// table: two live contexts on one thread each keep their own roots, a
/// boot cannot mutate another context's registry, and the handles die
/// with the environment (WP-05). Membership itself is the
/// `ClassIdentity::kernel` mark set at the identity's creation, so no
/// lookup ever depends on which session booted last.
#[derive(Debug, Clone)]
pub(crate) struct KernelRoots {
    effect: ClassRef,
    condition: ClassRef,
    error: ClassRef,
    /// The standard arithmetic chain's stable `DivisionByZero` identity
    /// (R-ERR-08/09). NOT a kernel mark — an ordinary redefinable class —
    /// but this is the handle the error projection reads, so `/`'s
    /// condition never depends on the writable name binding (a user
    /// shadowing `DivisionByZero` cannot substitute a same-name class).
    division_by_zero: ClassRef,
}

unsafe impl Trace for KernelRoots {
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        self.effect.trace(visit);
        self.condition.trace(visit);
        self.error.trace(visit);
        // The `DivisionByZero` handle is a REAL heap edge like the three
        // roots: it is one of this registry's four owned class handles.
        // Omitting it under-counts that class's incoming references, so
        // the collector reads it as outside-rooted and keeps it — with
        // its whole identity/superclass subgraph — alive for the life of
        // the process (WP-05 residual: 11 cells per dropped context).
        // A missed child is a conservative leak by the collector's own
        // contract; here it is neither missed nor conservative but exact:
        // the registry owns this handle, so it is always a child.
        self.division_by_zero.trace(visit);
    }
}

/// The committed `DivisionByZero` standard condition class (R-ERR-08/09),
/// resolved from the environment-owned handle to the identity's current
/// committed revision — NEVER by looking the writable name binding up at
/// a call site. `None` on a bare host with no bootstrapped roots.
pub fn division_by_zero_root(env: &Gc<crate::env::Env>) -> Option<ClassRef> {
    base_kernel_roots(env).map(|roots| committed_class(&roots.division_by_zero))
}

/// The kernel-root registry of the bootstrapped session `env` evaluates
/// in, found by walking the environment chain to the env that owns it.
fn base_kernel_roots(env: &Gc<crate::env::Env>) -> Option<KernelRoots> {
    let mut current = env.clone();
    loop {
        if let Some(roots) = current.kernel_roots() {
            return Some(roots);
        }
        current = current.parent()?;
    }
}

/// Whether `class`'s identity is a kernel root (the kernel mark on the
/// identity — never a name match).
pub fn is_kernel_root(class: &ClassRef) -> bool {
    class
        .version
        .as_ref()
        .is_some_and(|version| version.identity.kernel_root().is_some())
}

/// The committed kernel `Effect` root: every performable instance's
/// class must be this root or inherit from it (ADR-088 §2). Resolved
/// from the environment's own registry, so a user shadowing the
/// `Effect` binding cannot substitute a same-name class.
pub fn effect_root(env: &Gc<crate::env::Env>) -> Option<ClassRef> {
    base_kernel_roots(env).map(|roots| committed_class(&roots.effect))
}

/// Whether `class` is the kernel `Effect` root or inherits from it,
/// resolved through committed revisions along the superclass chain:
/// some class on the walk carries the kernel `Effect` identity mark.
/// Cycle-guarded pointer set only — no CPL vector, no clones; this is
/// the hot `perform`/class-clause dispatch probe.
pub fn is_effect_class(class: &ClassRef) -> bool {
    fn marked_effect(c: &ClassRef, visited: &mut std::collections::HashSet<usize>) -> bool {
        let resolved = committed_class(c);
        if !visited.insert(resolved.cell_id()) {
            return false;
        }
        resolved
            .version
            .as_ref()
            .is_some_and(|version| version.identity.kernel_root() == Some(KernelRoot::Effect))
            || resolved
                .superclasses
                .iter()
                .any(|sc| marked_effect(sc, visited))
    }
    marked_effect(class, &mut std::collections::HashSet::new())
}

/// Whether `value` is a `make-effect` lexical label: the kernel-minted
/// header mark (`ObjectFlags::EFFECT_TAG`), set only by `make-effect`
/// at minting time — never derivable from the class identity (a real
/// `(make-instance Effect)` is a REAL instance that delivers itself
/// and refuses extra arguments), never from a readable name or user
/// payload. The bit rides the portable image's flag word, so a
/// restored label stays a label and a restored real instance stays
/// real (ADR-088 §2).
pub fn is_lexical_effect_tag(value: &Value) -> bool {
    matches!(value, Value::Object(object)
        if object.header().flags.contains(crate::zos::object::ObjectFlags::EFFECT_TAG))
}

/// The committed kernel `Error` root (ADR-088 §2: `Error` inherits
/// `Condition` inherits `Effect`). Resolved from the environment's own
/// registry, so a user shadowing the `Error` binding cannot substitute a
/// same-name class.
pub fn error_root(env: &Gc<crate::env::Env>) -> Option<ClassRef> {
    base_kernel_roots(env).map(|roots| committed_class(&roots.error))
}

/// Whether `class` is the kernel `Error` root or inherits from it,
/// resolved through committed revisions along the superclass chain: some
/// class on the walk carries the kernel `Error` identity mark. Same
/// shape and cost discipline as [`is_effect_class`]. This is the `error`
/// face's admission test — a lexical user class that merely spells
/// `Error` never carries the mark (identity, never names).
pub fn is_error_class(class: &ClassRef) -> bool {
    fn marked_error(c: &ClassRef, visited: &mut std::collections::HashSet<usize>) -> bool {
        let resolved = committed_class(c);
        if !visited.insert(resolved.cell_id()) {
            return false;
        }
        resolved
            .version
            .as_ref()
            .is_some_and(|version| version.identity.kernel_root() == Some(KernelRoot::Error))
            || resolved
                .superclasses
                .iter()
                .any(|sc| marked_error(sc, visited))
    }
    marked_error(class, &mut std::collections::HashSet::new())
}

/// The committed class of `value` when the value is a performable
/// effect instance (ADR-088 §2): a ZOS instance — never a class object —
/// whose class is the kernel `Effect` root or inherits from it.
///
/// The read is migration-aware without touching migration
/// (`instance_view_class` presents the cached upgraded view when one
/// exists), so a probe does not mutate the instance.
pub fn effect_instance_class(value: &Value) -> Option<ClassRef> {
    let Value::Object(object) = value else {
        return None;
    };
    if object
        .header()
        .flags
        .contains(crate::zos::object::ObjectFlags::CLASS_OBJECT)
    {
        // A class object may be a clause SELECTOR but is never a
        // performable op (ADR-088 §2: 类对象可作子句选择器，作为 perform
        // 首参则拒绝).
        return None;
    }
    let Some(instance) = object
        .inner()
        .as_any()
        .downcast_ref::<crate::value::ZosInstance>()
    else {
        return None;
    };
    let class = instance_view_class(instance);
    is_effect_class(&class).then_some(class)
}

/// Whether `identity` is a kernel root identity.
fn is_kernel_root_identity(identity: &ClassIdentityRef) -> bool {
    identity.kernel_root().is_some()
}

/// The typed refusal for any transaction that would redefine a kernel
/// root (ADR-088 §2: readonly root relations — the old revision stays
/// in effect, nothing is committed).
fn kernel_root_refusal(name: &str) -> EvalError {
    EvalError::custom(format!(
        "readonly kernel root: {name} is maintained by the kernel (ADR-088 §2) — its identity and inheritance relations cannot be redefined"
    ))
}

/// Bind the kernel effect roots into a base environment (ADR-088 §2).
///
/// Each root is a real versioned identity at revision 1 — so a
/// `defclass`/`update-class` transaction on the name resolves the
/// redefinition path and is refused by the kernel-root guard, instead
/// of silently minting a shadow identity. The `Effect` root carries one
/// readonly `name` slot: `make-effect` fills it at construction purely
/// for diagnostics (matching is identity; the name is never read by
/// dispatch), and `set-slot!` refuses to overwrite it.
///
/// The `Condition` root carries the structured fields every condition
/// instance presents (R-ERR-08/09): `message` (plain text), `span`
/// (position), `data` (payload), each through its own initarg; `Error`
/// and the standard arithmetic chain installed here (`ArithmeticError`
/// → `DivisionByZero`, plain versioned identities — the kernel marks
/// stay the three roots) inherit them.
///
/// The handles live on the environment itself (the env-owned
/// `KernelRoots` registry, installed only here) — no thread-local table:
/// two live contexts keep independent roots, and the roots are
/// collected with the env (WP-05).
///
/// The metaclass is left unrecorded — the canonical `StandardClass`
/// (bound by `install_meta_protocol`, which must run first) presents
/// through reflection, same as every class that did not name one.
pub fn install_effect_roots(env: &Gc<crate::env::Env>) {
    let tobject = builtin_class_ref("TObject");
    let make_root = |kind: Option<KernelRoot>,
                     name: &str,
                     supers: Vec<ClassRef>,
                     cpl: Vec<String>,
                     slots: Vec<SlotDefinition>| {
        let identity = Gc::new(ClassIdentity {
            name: name.to_string(),
            current: std::cell::RefCell::new(None),
            next_number: std::cell::Cell::new(1),
            kernel: std::cell::Cell::new(kind),
            subclasses: RefCell::new(Vec::new()),
        });
        let class = Gc::new(Class {
            shared: Default::default(),
            metaclass: Default::default(),
            sealed: false,
            version: Some(ClassVersion {
                identity: identity.clone(),
                number: 1,
                previous: None,
                migration: None,
            }),
            doc: Default::default(),
            name: name.to_string(),
            superclasses: supers,
            slots,
            cpl,
        });
        *identity.current.borrow_mut() = Some(class.clone());
        class
    };
    let plain_slot = |name: &str, initarg: Option<&str>, readonly: bool| SlotDefinition {
        name: name.into(),
        initargs: initarg.map(|arg| vec![arg.to_string()]).unwrap_or_default(),
        initform: None,
        initform_sexp: None,
        initform_env: None,
        definition_site: None,
        accessor: None,
        reader: None,
        writer: None,
        arg_banned: false,
        arg_given: initarg.is_some(),
        scope: SlotScope::Instance,
        required: false,
        readonly,
        type_name: None,
        type_spec: None,
        type_env: None,
        doc: Default::default(),
    };
    let diagnostic_name = plain_slot("name", None, true);
    let effect = make_root(
        Some(KernelRoot::Effect),
        "Effect",
        vec![tobject.clone()],
        vec!["Effect".into(), "TObject".into()],
        vec![diagnostic_name],
    );
    // R-ERR-08/09: condition instances carry their fields as ordinary
    // slots — `message` (plain text), `span` (position), `data`
    // (payload) — each constructible through its initarg. `Error`
    // inherits them; a no-arg construction stays valid (the fields are
    // neither required nor defaulted: unbound is unbound, ADR-085).
    let condition_fields = vec![
        plain_slot("message", Some("message"), false),
        plain_slot("span", Some("span"), false),
        plain_slot("data", Some("data"), false),
    ];
    let condition = make_root(
        Some(KernelRoot::Condition),
        "Condition",
        vec![effect.clone()],
        vec!["Condition".into(), "Effect".into(), "TObject".into()],
        condition_fields,
    );
    let error = make_root(
        Some(KernelRoot::Error),
        "Error",
        vec![condition.clone()],
        vec![
            "Error".into(),
            "Condition".into(),
            "Effect".into(),
            "TObject".into(),
        ],
        Vec::new(),
    );
    // The standard arithmetic chain (R-ERR-08 的结构化条件层级):
    // ordinary versioned classes under the `Error` root — no kernel
    // mark of their own (the identity marks stay the three roots), so
    // they follow the normal redefinition contract while the message /
    // span / data fields arrive by inheritance through `Error`.
    let arithmetic = make_root(
        None,
        "ArithmeticError",
        vec![error.clone()],
        vec![
            "ArithmeticError".into(),
            "Error".into(),
            "Condition".into(),
            "Effect".into(),
            "TObject".into(),
        ],
        Vec::new(),
    );
    let division = make_root(
        None,
        "DivisionByZero",
        vec![arithmetic.clone()],
        vec![
            "DivisionByZero".into(),
            "ArithmeticError".into(),
            "Error".into(),
            "Condition".into(),
            "Effect".into(),
            "TObject".into(),
        ],
        Vec::new(),
    );
    env.install_kernel_roots(KernelRoots {
        effect: effect.clone(),
        condition: condition.clone(),
        error: error.clone(),
        division_by_zero: division.clone(),
    });
    bind_class(env, "Effect", &effect);
    bind_class(env, "Condition", &condition);
    bind_class(env, "Error", &error);
    bind_class(env, "ArithmeticError", &arithmetic);
    bind_class(env, "DivisionByZero", &division);
}

// ── ADR-087 决定 2 / R-ERR-09: the ONE shared condition projection ──
//
// 原生非致命 EvalError 与显式 `error` 在语言捕获面上统一为条件实例。
// 本节是唯一的 crate 内部构造入口：调用方（catch 分派、try lowering
// 等）拿 `Option<Value>` —— `None` 表示该错误不属于语言捕获（控制转移、
// 终止信封、暂停、预算），原始 `EvalError` 原样保留给旧节点与未命中
// 显示。已投影片面一律走已提交类版次的稳定身份，从不按名查找。

/// Project a native non-fatal `EvalError` into the language's condition
/// instance (ADR-087 决定 2 / R-ERR-09): the ONE crate-internal
/// projection every catch face shares.
///
/// The returned instance is an ordinary ZOS instance of the stable class
/// identity — the installed `DivisionByZero` for standard division by
/// zero, the kernel `Error` root for everything else catchable — with
/// the R-ERR-09 fields as ordinary slots: `:message` (plain text, NO
/// line/column suffix, no debug quotes on a message string), `:span`
/// (the position map), `:data` (the already-observable payload, when the
/// variant carries one). A slot with no observed value stays UNBOUND
/// (ADR-085) — nothing is minted that no observer needs.
///
/// `None` means "not a language capture": internal control transfers,
/// termination envelopes, pauses and budgets (see
/// `EvalError::is_language_catchable`), or a bare host with no
/// bootstrapped roots. The caller keeps the original `EvalError` in
/// every `None` case.
pub(crate) fn project_error_condition(e: &EvalError, env: &Gc<crate::env::Env>) -> Option<Value> {
    if !e.is_language_catchable() {
        return None;
    }
    match e {
        // An uncaught-condition error carries the condition value
        // itself. A real kernel `Error` instance IS the condition —
        // the same object, aliases share the one cell (ADR-087 决定 3);
        // nothing is cloned or re-minted. The legacy `Value::Condition`
        // face folds into the stable representation in
        // `special/condition.rs`, keeping name/payload as readable data.
        EvalError::Condition { condition, span } => match &**condition {
            Value::Condition(legacy) => {
                crate::special::condition::project_legacy_condition(legacy, span, env)
            }
            instance => Some(instance.clone()),
        },
        // A folded cleanup failure reports the ORIGINAL cause first
        // (R-ERR-07 / `run_cleanup_forms`): the projection is the
        // cause's, per the existing folding rule — the cleanup's own
        // failure is the secondary report, not the primary condition.
        EvalError::WithCleanupError { cause, .. } => project_error_condition(cause, env),
        // 标准除零：已安装的 `DivisionByZero` 稳定类身份（KernelRoots
        // 句柄 → 已提交版次），绝不按普通可写绑定按名查找。
        EvalError::DivisionByZero { span } => {
            let class = division_by_zero_root(env).or_else(|| error_root(env))?;
            Some(error_condition_instance(
                class,
                "division by zero",
                crate::error::condition_span_value(span.span),
                None,
            ))
        }
        // Every other catchable error is the stable `Error` root with
        // the message text and the error's own span.
        other => {
            let class = error_root(env)?;
            Some(error_condition_instance(
                class,
                &other.condition_message(),
                crate::error::condition_span_value(other.span_context().span),
                error_condition_data(other),
            ))
        }
    }
}

/// The already-observable structured payload an error carries into the
/// projected instance's `:data` slot — the same fields the current
/// error-object map exposes (`error_object` in special/zos_forms.rs:
/// a type error's declared/actual description, ADR-093 决定 7; the
/// deadlock's future id, ADR-067). Every other variant has no payload
/// beyond its message and leaves the slot UNBOUND.
fn error_condition_data(e: &EvalError) -> Option<Value> {
    let fields: Vec<(&str, Value)> = match e {
        EvalError::TypeError { expected, got, .. } => vec![
            ("expected", Value::String((expected.to_string()).into())),
            ("got", Value::String((got.clone()).into())),
        ],
        EvalError::TypeCheck { expected, got, .. } => vec![
            ("expected", Value::String((expected.clone()).into())),
            ("got", Value::String((got.clone()).into())),
        ],
        EvalError::FutureDeadlock { future, .. } => {
            vec![("future", Value::Integer(*future as i64))]
        }
        _ => return None,
    };
    let mut map = im::HashMap::new();
    for (key, value) in fields {
        map.insert(Value::Keyword(key.into()), value);
    }
    Some(Value::Map(std::sync::Arc::new(map)))
}

/// Mint the condition instance a projected error presents: an ordinary
/// `ZosInstance` of `class` carrying the kernel condition fields
/// (`message` / `span` / `data`) as instance slots, exactly the shape
/// `make-instance` and `slot-value` already serve — no special read
/// path, and the instance participates in GC through the ordinary
/// `ZosInstance::trace`. Only observed fields are written.
pub(crate) fn error_condition_instance(
    class: ClassRef,
    message: &str,
    span: Value,
    data: Option<Value>,
) -> Value {
    let instance = crate::value::ZosInstance::new(class);
    {
        let mut slots = instance.slots.borrow_mut();
        slots.insert(
            "message".to_string(),
            Value::String((message.to_string()).into()),
        );
        if !matches!(span, Value::Nil) {
            slots.insert("span".to_string(), span);
        }
        if let Some(data) = data {
            slots.insert("data".to_string(), data);
        }
    }
    Value::object(Box::new(instance))
}

/// Canonical class name for any `Value`.
pub fn value_class_name(v: &Value) -> String {
    match v {
        Value::Nil => "Nil".into(),
        Value::Boolean(_) => "Boolean".into(),
        Value::Integer(_) | Value::BigInt(_) => "Integer".into(),
        Value::Rational(_) => "Rational".into(),
        Value::Float(_) => "Float".into(),
        Value::Complex(_) => "Complex".into(),
        Value::String(_) => "String".into(),
        Value::Symbol(_) => "Symbol".into(),
        Value::DsRef(_) => "Symbol".into(),
        Value::Keyword(_) => "Keyword".into(),
        Value::List(_) => "List".into(),
        Value::Vector(_) => "Vector".into(),
        Value::Map(_) => "Map".into(),
        Value::Set(_) => "Set".into(),
        Value::Function(_) => "Function".into(),
        Value::NativeFunction(_) => "NativeFunction".into(),
        Value::Macro(_) => "Macro".into(),
        Value::Char(_) => "Character".into(),
        Value::Condition(_) => "Condition".into(),
        Value::Package(_) => "Package".into(),
        Value::Object(o) => o.header().class.name.clone(),
        Value::Buffer(_) => "Buffer".into(),
        Value::Bytes(_) => "Bytes".into(),
        Value::ByteView(_) => "ByteView".into(),
        Value::ByteBuilder(_) => "ByteBuilder".into(),
        Value::Future(_) => "Future".into(),
        Value::Channel(_) => "Channel".into(),
        Value::Continuation(_) => "Continuation".into(),
        Value::OpaqueHandle(_) => "OpaqueHandle".into(),
    }
}

/// Resolve the effective `ClassRef` of any `Value`, lazily migrating ZOS
/// instances to their class's committed revision (respecting ADR-068 pins).
///
/// A class object resolves to the metaclass it is an instance of
/// (ADR-089 元对象闭环): that is what lets a `defmethod` specialize on
/// the metaclass — `(defmethod validate-superclass ((c MC) ...))` — and
/// what the `class-of` reflection reports. The class a class object
/// DENOTES stays on its header and is read by the reflection entries
/// (`class-name`, `class-slots`, ...), never by this dispatch path.
pub fn value_class_ref(v: &Value, engine: &dyn EvalEngine) -> Result<ClassRef, EvalError> {
    if let Value::Object(o) = v {
        if let Some(instance) = o
            .inner()
            .as_any()
            .downcast_ref::<crate::value::ZosInstance>()
        {
            if instance.header.flags.contains(ObjectFlags::CLASS_OBJECT) {
                return Ok(effective_metaclass(&instance.header.class, engine.env()));
            }
            ensure_migrated_value(v, instance, engine)?;
            return Ok(instance_view_class(instance));
        }
        return Ok(committed_class(&o.header().class));
    }
    Ok(builtin_class_ref(&value_class_name(v)))
}

fn class_identity_matches(candidate: &ClassRef, target: &ClassRef) -> bool {
    match (&candidate.version, &target.version) {
        (Some(cv), Some(tv)) => ptr_eq(&cv.identity, &tv.identity),
        (None, None) => candidate.name == target.name,
        _ => false,
    }
}

/// Public face of [`class_identity_matches`] for callers outside this
/// module that compare two class OBJECTS' identities (e.g. the effect
/// clause-key duplicate check): the same revision of one identity, or
/// the same revision-less synthetic entry by name.
pub fn same_class_identity(a: &ClassRef, b: &ClassRef) -> bool {
    class_identity_matches(a, b)
}

fn is_class_or_subclass_inner(
    candidate: &ClassRef,
    target: &ClassRef,
    visited: &mut std::collections::HashSet<usize>,
) -> bool {
    let candidate = committed_class(candidate);
    if !visited.insert(candidate.cell_id()) {
        return false;
    }
    if class_identity_matches(&candidate, target) {
        return true;
    }
    if candidate.superclasses.is_empty() {
        return target.version.is_none() && candidate.cpl.iter().any(|n| n == &target.name);
    }
    for sc in &candidate.superclasses {
        if is_class_or_subclass_inner(sc, target, visited) {
            return true;
        }
    }
    false
}

/// Check if a class is a subclass of (or equal to) another, by identity + C3 chain.
pub fn is_subclass_of(c: &ClassRef, target: &ClassRef) -> bool {
    let target = committed_class(target);
    let mut visited = std::collections::HashSet::new();
    is_class_or_subclass_inner(c, &target, &mut visited)
}

fn is_subclass_of_name_inner(
    c: &ClassRef,
    name: &str,
    visited: &mut std::collections::HashSet<usize>,
) -> bool {
    let c = committed_class(c);
    if !visited.insert(c.cell_id()) {
        return false;
    }
    if c.name == name {
        return true;
    }
    if c.superclasses.is_empty() {
        return c.cpl.iter().any(|entry| entry == name);
    }
    for sc in &c.superclasses {
        if is_subclass_of_name_inner(sc, name, visited) {
            return true;
        }
    }
    false
}

/// Subclass check against a specializer or class name, walking the C3
/// inheritance chain through committed revisions.
pub fn is_subclass_of_name(c: &ClassRef, name: &str) -> bool {
    let mut visited = std::collections::HashSet::new();
    is_subclass_of_name_inner(c, name, &mut visited)
}

/// Single canonical type-check entry point (ADR-085 决定 2):
/// checks class identity + C3 inheritance chain (CPL) against the committed
/// class revision (ADR-068). Works for both ZOS instances and built-in types.
///
/// `(is-a Class Parent)` keeps subclass semantics on the class the class
/// object DENOTES — the metaclass redirect lives only in the dispatch
/// path (`value_class_ref`), not in the type predicate.
pub fn is_a(value: &Value, target: &Value, engine: &dyn EvalEngine) -> Result<bool, EvalError> {
    let value_class = if let Value::Object(o) = value {
        let is_class_object = o
            .inner()
            .as_any()
            .downcast_ref::<crate::value::ZosInstance>()
            .map(|instance| instance.header.flags.contains(ObjectFlags::CLASS_OBJECT))
            .unwrap_or(false);
        if is_class_object {
            committed_class(&o.header().class)
        } else {
            value_class_ref(value, engine)?
        }
    } else {
        value_class_ref(value, engine)?
    };
    match target {
        Value::Object(o) => {
            let target_class = committed_class(&o.header().class);
            Ok(is_subclass_of(&value_class, &target_class))
        }
        Value::Symbol(name) => {
            if let Some(Value::Object(o)) = engine.env().get(name) {
                if o.header().flags.contains(ObjectFlags::CLASS_OBJECT)
                    || o.header().class.name == *name
                {
                    let target_class = committed_class(&o.header().class);
                    return Ok(is_subclass_of(&value_class, &target_class));
                }
            }
            Ok(is_subclass_of_name(&value_class, name))
        }
        other => Err(EvalError::type_error(
            "class object or symbol",
            other.value_type(),
        )),
    }
}

/// The classes of `class`'s precedence walk, most specific first, each
/// resolved to its committed revision (or the revision pinned by an
/// in-flight call — ADR-068 决定 2).
fn precedence_revisions(class: &ClassRef) -> Vec<ClassRef> {
    fn collect_reachable(
        cls: &ClassRef,
        by_name: &mut HashMap<String, ClassRef>,
        visited_ptrs: &mut std::collections::HashSet<usize>,
    ) {
        let resolved = committed_class(cls);
        if !visited_ptrs.insert(resolved.cell_id()) {
            return;
        }
        by_name
            .entry(resolved.name.clone())
            .or_insert_with(|| resolved.clone());
        for sc in &resolved.superclasses {
            collect_reachable(sc, by_name, visited_ptrs);
        }
    }

    fn append_remaining(
        cls: &ClassRef,
        seen_names: &mut std::collections::HashSet<String>,
        visited: &mut Vec<ClassRef>,
        visited_ptrs: &mut std::collections::HashSet<usize>,
    ) {
        let resolved = committed_class(cls);
        if !visited_ptrs.insert(resolved.cell_id()) {
            return;
        }
        if seen_names.insert(resolved.name.clone()) {
            visited.push(resolved.clone());
        }
        for sc in &resolved.superclasses {
            append_remaining(sc, seen_names, visited, visited_ptrs);
        }
    }

    let root = committed_class(class);
    let mut by_name = HashMap::new();
    let mut visited_ptrs = std::collections::HashSet::new();
    collect_reachable(&root, &mut by_name, &mut visited_ptrs);

    let mut visited: Vec<ClassRef> = Vec::new();
    let mut seen_names = std::collections::HashSet::new();
    for name in &root.cpl {
        if let Some(cls) = by_name.get(name) {
            if seen_names.insert(cls.name.clone()) {
                visited.push(cls.clone());
            }
        }
    }
    let mut rem_ptrs = std::collections::HashSet::new();
    append_remaining(&root, &mut seen_names, &mut visited, &mut rem_ptrs);
    visited
}

/// Collect all effective slot definitions for `class`, walking the C3
/// precedence chain (most specific first) and resolving each ancestor to
/// its committed revision.
pub fn effective_slots(class: &ClassRef) -> Vec<SlotDefinition> {
    let mut effective: Vec<SlotDefinition> = Vec::new();
    for cls in precedence_revisions(class) {
        for slot in &cls.slots {
            if let Some(existing) = effective.iter_mut().find(|s| s.name == slot.name) {
                // A slot's constructor surface is decided by its MOST
                // SPECIFIC definition. An inherited definition may add
                // an alias only while the specific definition has not
                // spoken about the constructor surface at all. A
                // specific definition that says `:arg nil` BARS the
                // constructor argument — an inherited alias must not
                // slip past that ban (ADR-089 决定 3) — and one that
                // says `:arg :k` is the whole surface: a parent's
                // auto-inferred `:x` is not merged into it (ADR-011 D4).
                if !existing.arg_banned && !existing.arg_given {
                    for initarg in &slot.initargs {
                        if !existing.initargs.contains(initarg) {
                            existing.initargs.push(initarg.clone());
                        }
                    }
                }
                if existing.initform.is_none() && slot.initform.is_some() {
                    existing.initform = slot.initform.clone();
                    existing.initform_sexp = slot.initform_sexp.clone();
                    existing.initform_env = slot.initform_env.clone();
                }
            } else {
                effective.push(slot.clone());
            }
        }
    }
    effective
}

/// The most specific effective definition of `name` and the committed
/// revision that declares it. A `:scope :class` slot's shared storage
/// lives on the returned revision (ADR-089 决定 3).
pub fn find_effective_slot(class: &ClassRef, name: &str) -> Option<(SlotDefinition, ClassRef)> {
    precedence_revisions(class).into_iter().find_map(|cls| {
        cls.slots
            .iter()
            .find(|slot| slot.name == name)
            .map(|slot| (slot.clone(), cls.clone()))
    })
}

/// The typed read-only violation (ADR-089 决定 3: 只读槽的违约写报类型化
/// 错误 — catchable as `type-error`).
pub fn readonly_slot_error(slot: &str, class: &str) -> EvalError {
    EvalError::type_error(
        "writable slot",
        format!("read-only slot '{slot}' of class {class}"),
    )
}

/// ADR-085 槽协议五态读取入口:
/// 1. 不存在（不在类的有效槽表中）→ `slot not found: <name>`
/// 2. 存在未绑定（在类的有效槽表中，但实例无值）→ `UninitializedBinding`（同族 ADR-062）
/// 3. nil（绑定值为 `Value::Nil`）→ 返回 `Ok(Value::Nil)`
/// 4. 只读 → 读正常（违约写由 `set-slot!` 报类型化错误，ADR-089）
/// 5. 被拒 → Tier1 载体未达（无槽级授权策略）
#[inline]
pub fn is_up_to_date(instance: &crate::value::ZosInstance) -> bool {
    if instance.header.flags.contains(ObjectFlags::CLASS_OBJECT)
        || instance.header.class.is_layout_closed()
    {
        return true;
    }
    let Some(version) = instance.header.class.version.as_ref() else {
        return true;
    };
    if instance.migrated.borrow().is_some() {
        return false;
    }
    let current = version.identity.current();
    match current.version.as_ref() {
        Some(cv) => cv.number <= version.number,
        None => true,
    }
}

/// Check whether a slot on `instance` is bound (`Ok(true)`), unbound (`Ok(false)`),
/// or missing (`Err(slot not found)`). Shares exact lookup semantics with
/// [`read_instance_slot`].
pub fn is_slot_bound(
    instance: &crate::value::ZosInstance,
    slot_name: &str,
) -> Result<bool, EvalError> {
    match read_instance_slot(instance, slot_name) {
        Ok(_) => Ok(true),
        Err(EvalError::UninitializedBinding { .. }) => Ok(false),
        Err(other) => Err(other),
    }
}

pub fn read_instance_slot(
    instance: &crate::value::ZosInstance,
    slot_name: &str,
) -> Result<Value, EvalError> {
    // ADR-011 D5 closed-layout fast path: sealed root classes never migrate and
    // store instance-scoped slots in a dense fixed-offset Vec.
    if instance.header.class.is_layout_closed() {
        let mut dense_idx = 0usize;
        for slot_def in &instance.header.class.slots {
            if slot_def.name == slot_name {
                return match slot_def.scope {
                    SlotScope::Instance => {
                        let val = instance
                            .dense_slots
                            .borrow()
                            .as_ref()
                            .and_then(|v| v.get(dense_idx).and_then(|s| s.clone()));
                        match val {
                            Some(v) => Ok(v),
                            None => Err(EvalError::uninitialized_binding(
                                slot_name,
                                slot_def.definition_site,
                            )),
                        }
                    }
                    SlotScope::Class => {
                        let storage = committed_class(&instance.header.class);
                        match storage.shared.borrow().get(slot_name).cloned() {
                            Some(v) => Ok(v),
                            None => Err(EvalError::uninitialized_binding(
                                slot_name,
                                slot_def.definition_site,
                            )),
                        }
                    }
                };
            }
            if slot_def.scope == SlotScope::Instance {
                dense_idx += 1;
            }
        }
        return Err(EvalError::custom(format!("slot not found: {slot_name}")));
    }
    // Fast path: unmigrated instance reading a direct `:scope :instance` slot
    // on its own class — zero Vec<ClassRef> allocation and zero SlotDefinition clone.
    if instance.migrated.borrow().is_none() {
        if let Some(slot_def) = instance
            .header
            .class
            .slots
            .iter()
            .find(|slot| slot.name == slot_name)
        {
            if slot_def.scope == SlotScope::Instance {
                return match instance.slots.borrow().get(slot_name).cloned() {
                    Some(val) => Ok(val),
                    None => Err(EvalError::uninitialized_binding(
                        slot_name,
                        slot_def.definition_site,
                    )),
                };
            }
        }
    }
    let class = instance_view_class(instance);
    let Some((slot_def, owner)) = find_effective_slot(&class, slot_name) else {
        return Err(EvalError::custom(format!("slot not found: {slot_name}")));
    };
    let value = match slot_def.scope {
        // 类共享槽的存储归属声明它的已提交 ClassVersion；读取按当前
        // （或在途钉住的）版次解析（ADR-089 决定 3）。
        SlotScope::Class => {
            let storage = committed_class(&owner);
            storage.shared.borrow().get(slot_name).cloned()
        }
        SlotScope::Instance => instance_view_slot(instance, slot_name),
    };
    match value {
        Some(val) => Ok(val),
        None => Err(EvalError::uninitialized_binding(
            slot_name,
            slot_def.definition_site,
        )),
    }
}

/// ADR-089 R-ZOS-05: the engine of the public `(set-slot! obj slot val)`
/// primitive. Reading a slot is a migration touch (ADR-068 决定 3); the
/// write respects the slot's scope and read-only gate.
pub fn write_instance_slot(
    instance: &crate::value::ZosInstance,
    slot_name: &str,
    value: Value,
    engine: &dyn EvalEngine,
) -> Result<(), EvalError> {
    // ADR-011 D5 closed-layout fast path: sealed root classes cannot migrate,
    // so writes update dense_slots in place without allocating an InstanceView.
    if instance.header.class.is_layout_closed() {
        let mut dense_idx = 0usize;
        let mut found: Option<(SlotDefinition, usize)> = None;
        for slot_def in &instance.header.class.slots {
            if slot_def.name == slot_name {
                found = Some((slot_def.clone(), dense_idx));
                break;
            }
            if slot_def.scope == SlotScope::Instance {
                dense_idx += 1;
            }
        }
        let Some((slot_def, idx)) = found else {
            return Err(EvalError::custom(format!("slot not found: {slot_name}")));
        };
        crate::zos::slot_type::check_slot(&slot_def, &instance.header.class.name, &value, engine)?;
        match slot_def.scope {
            SlotScope::Class => {
                let storage = committed_class(&instance.header.class);
                if slot_def.readonly && storage.shared.borrow().contains_key(slot_name) {
                    return Err(readonly_slot_error(slot_name, &storage.name));
                }
                storage
                    .shared
                    .borrow_mut()
                    .insert(slot_name.to_string(), value);
            }
            SlotScope::Instance => {
                if slot_def.readonly {
                    return Err(readonly_slot_error(slot_name, &instance.header.class.name));
                }
                if let Some(dense) = instance.dense_slots.borrow_mut().as_mut() {
                    if idx < dense.len() {
                        dense[idx] = Some(value);
                        return Ok(());
                    }
                }
                instance
                    .slots
                    .borrow_mut()
                    .insert(slot_name.to_string(), value);
            }
        }
        return Ok(());
    }
    ensure_migrated(instance, engine)?;
    let class = instance_view_class(instance);
    let Some((slot_def, owner)) = find_effective_slot(&class, slot_name) else {
        return Err(EvalError::custom(format!("slot not found: {slot_name}")));
    };
    // ADR-093 L1: judge the declared slot type BEFORE the write lands —
    // for both storage scopes, so a named `:writer`/`:accessor` and the
    // public `set-slot!` share one gate. The `Where` predicate runs Zio,
    // so this runs while no storage borrow is held; a refusal leaves the
    // slot's previous value and all shared storage untouched.
    crate::zos::slot_type::check_slot(&slot_def, &class.name, &value, engine)?;
    match slot_def.scope {
        SlotScope::Class => {
            let storage = committed_class(&owner);
            // 只读守门：已绑定（含类完成时的 :init）→ 二次覆写拒绝；
            // 未写 :init 而初始未绑定时，允许首次合法绑定一次。
            if slot_def.readonly && storage.shared.borrow().contains_key(slot_name) {
                return Err(readonly_slot_error(slot_name, &storage.name));
            }
            storage
                .shared
                .borrow_mut()
                .insert(slot_name.to_string(), value);
        }
        SlotScope::Instance => {
            if slot_def.readonly {
                return Err(readonly_slot_error(slot_name, &class.name));
            }
            // Writes go through the presented view — materialize it for
            // an untouched instance so the view stays the single write
            // surface (the read path prefers the view too).
            if instance.migrated.borrow().is_none() {
                let number = instance
                    .header
                    .class
                    .version
                    .as_ref()
                    .map(|version| version.number)
                    .unwrap_or(0);
                *instance.migrated.borrow_mut() = Some(InstanceView {
                    class: instance.header.class.clone(),
                    number,
                    slots: instance.slots.borrow().clone(),
                });
            }
            if let Some(view) = &mut *instance.migrated.borrow_mut() {
                view.slots.insert(slot_name.to_string(), value);
            }
        }
    }
    Ok(())
}
/// Compute C3 linearization for a class given its superclasses.
/// An inconsistent hierarchy is REJECTED, never silently linearized
/// (zos-spec「类、继承与槽」: C3 要求单调性，不一致继承图必须拒绝，
/// 不能依靠注册或哈希遍历次序选取父类).
pub fn c3_linearize(class_name: &str, direct_supers: &[ClassRef]) -> Result<Vec<String>, String> {
    // Start with the class itself
    let mut result = vec![class_name.to_string()];

    // Compute CPL for each direct superclass
    let mut super_cpls: Vec<Vec<String>> = Vec::new();
    for sup in direct_supers {
        let cpl = if sup.cpl.is_empty() {
            vec![sup.name.clone()]
        } else {
            sup.cpl.clone()
        };
        super_cpls.push(cpl);
    }

    // Merge: C3 algorithm
    let merged = c3_merge(class_name, &mut super_cpls, direct_supers)?;
    result.extend(merged);
    // A cyclic hierarchy can "merge" while repeating a class — the CPL is
    // the dispatch ordering authority, so a duplicate entry is itself an
    // inconsistency and must be rejected at definition time.
    let mut seen = std::collections::HashSet::new();
    for name in &result {
        if !seen.insert(name.clone()) {
            return Err(format!(
                "inconsistent class hierarchy for {class_name}: {} appears more than once in the precedence list (cyclic superclass chain)",
                name
            ));
        }
    }
    Ok(result)
}

/// C3 merge algorithm: take lists of CPLs + direct superclasses as the last
/// list. Deadlock (no candidate selectable) is an inconsistency, reported
/// with the class name.
fn c3_merge(
    class_name: &str,
    cpls: &mut [Vec<String>],
    direct_supers: &[ClassRef],
) -> Result<Vec<String>, String> {
    let mut result = Vec::new();

    // Build the direct superclass name list (the last list in C3 merge)
    let direct_names: Vec<String> = direct_supers.iter().map(|c| c.name.clone()).collect();

    // Collect all lists: superclass CPLs + direct superclass list
    let mut all_lists: Vec<Vec<String>> = cpls.to_vec();
    all_lists.push(direct_names);

    // Remove any empty lists
    all_lists.retain(|l| !l.is_empty());

    while !all_lists.is_empty() {
        // Find a candidate: first element of any list that doesn't appear
        // in the tail of any other list
        let mut found: Option<String> = None;
        'candidate: for list in &all_lists {
            let candidate = &list[0];
            // Check that candidate is not in the tail of any list
            for other in &all_lists {
                if other.len() > 1 && other[1..].contains(candidate) {
                    continue 'candidate;
                }
            }
            found = Some(candidate.clone());
            break;
        }

        match found {
            Some(candidate) => {
                result.push(candidate.clone());
                // Remove candidate from all lists
                for list in &mut all_lists {
                    if list.first() == Some(&candidate) {
                        list.remove(0);
                    }
                }
                all_lists.retain(|l| !l.is_empty());
            }
            None => {
                // Inconsistent hierarchy — the ordering constraint has no
                // solution; refusing beats picking by traversal order.
                let stuck: Vec<String> = all_lists
                    .iter()
                    .filter(|l| !l.is_empty())
                    .map(|l| l[0].clone())
                    .collect();
                return Err(format!(
                    "inconsistent class hierarchy for {class_name}: no linearization orders {} consistently",
                    stuck.join(", ")
                ));
            }
        }
    }

    Ok(result)
}

// ── ADR-068：类重定义的事务化提交与惰性实例迁移 ──────────────────
//
// A class NAME denotes one logical class; every redefinition of that
// name produces a new REVISION of the same identity. The identity owns
// the current-revision pointer, and committing an `update-class`
// transaction swaps that pointer in one step. Instances carry the
// revision they were born with and are upgraded on their first touch
// after a commit (ADR-068 决定 1/3).

use crate::context::EvalEngine;
use crate::env::Env;
use crate::gc::ptr_eq;
use crate::value::NativeFn;
use crate::zos::object::{
    ClassIdentity, ClassIdentityRef, ClassVersion, InstanceView, MigrationPlan, ObjectFlags,
    SlotDefinition, SlotScope,
};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::Arc;

/// What changed about a slot between two revisions (ADR-068 决定 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotChange {
    /// The slot exists in both revisions with the same declared type.
    Unchanged,
    /// The new revision has a slot the old one did not.
    Added,
    /// The old revision had a slot the new one does not.
    Removed,
    /// The slot exists in both, but its declared type changed.
    Retyped,
    /// The slot changed scope from `:class` to `:instance` (ADR-011 D6).
    /// Allowed with an explicit migration function for O(1) commit + lazy
    /// per-instance fan-out (the migration receives the old class-shared value).
    RescopedClassToInstance,
    /// The slot changed scope from `:instance` to `:class` (ADR-011 D6).
    /// Unconditionally rejected: aggregating per-instance values into class
    /// storage would require a full heap scan or silently drop instance data.
    RescopedInstanceToClass,
}

impl SlotChange {
    fn describe(self) -> &'static str {
        match self {
            SlotChange::Unchanged => "unchanged",
            SlotChange::Added => "was added",
            SlotChange::Removed => "was removed",
            SlotChange::Retyped => "changed its declared type",
            SlotChange::RescopedClassToInstance => {
                "changed its storage scope (:class -> :instance)"
            }
            SlotChange::RescopedInstanceToClass => {
                "changed its storage scope (:instance -> :class)"
            }
        }
    }
}

/// The diff between two slot tables (ADR-068 决定 1: 槽增/删/类型变).
pub fn diff_slots(old: &[SlotDefinition], new: &[SlotDefinition]) -> Vec<(String, SlotChange)> {
    let mut changes = Vec::new();
    for slot in old {
        match new.iter().find(|candidate| candidate.name == slot.name) {
            None => changes.push((slot.name.clone(), SlotChange::Removed)),
            Some(candidate) => {
                if slot.scope != candidate.scope {
                    let change = match (slot.scope, candidate.scope) {
                        (SlotScope::Class, SlotScope::Instance) => {
                            SlotChange::RescopedClassToInstance
                        }
                        (SlotScope::Instance, SlotScope::Class) => {
                            SlotChange::RescopedInstanceToClass
                        }
                        _ => unreachable!(),
                    };
                    changes.push((slot.name.clone(), change));
                } else if slot.type_name != candidate.type_name {
                    changes.push((slot.name.clone(), SlotChange::Retyped));
                }
            }
        }
    }
    for slot in new {
        if !old.iter().any(|candidate| candidate.name == slot.name) {
            changes.push((slot.name.clone(), SlotChange::Added));
        }
    }
    changes.sort_by(|left, right| left.0.cmp(&right.0));
    changes
}

/// A change that the default (identity) slot mapping cannot carry over
/// safely: the program has to say what happens to the data.
fn is_incompatible(change: SlotChange) -> bool {
    !matches!(change, SlotChange::Unchanged)
}

/// Check that every incompatible change has a migration function.
///
/// A missing migration function makes the whole transaction a rejection
/// (ADR-068 决定 1: 不兼容重定义（缺迁移函数）→ 事务拒绝回滚，旧版本原样生效).
fn check_compatible(
    diff: &[(String, SlotChange)],
    migrations: &[(String, Value)],
    class_name: &str,
    form: &str,
) -> Result<(), EvalError> {
    for (slot, change) in diff {
        // A scope flip is guarded unconditionally (ADR-089 决定 3): even
        // a migration function cannot carry instance storage into a
        // class revision's shared map (or back) without inventing an
        // aggregation or a fan-out. The program re-scopes under a new
        // slot name instead; until then the old revision stays in
        // effect, so every existing value is preserved.
        if matches!(change, SlotChange::RescopedInstanceToClass) {
            return Err(EvalError::custom(format!(
                "class {class_name} redefinition is incompatible: slot '{slot}' changed its storage scope (:instance -> :class) — instance storage cannot be aggregated into class-shared storage without a heap scan; define the class slot under a new slot name"
            )));
        }
        if !is_incompatible(*change) {
            continue;
        }
        if migrations.iter().any(|(name, _)| name == slot) {
            continue;
        }
        return Err(EvalError::custom(format!(
            "class {class_name} redefinition is incompatible: slot '{slot}' {} but no migration function was given — use ({form} {class_name} … {{'{slot}' (fn (old) …)}})",
            change.describe()
        )));
    }
    Ok(())
}

/// Resolve superclass names to class references, creating a placeholder
/// for a name that is not bound yet (the current `defclass` contract:
/// 解析不到时铸同名占位 ClassRef 继续定义).
pub fn resolve_super_names<'a, I>(env: &Gc<Env>, names: I) -> Vec<ClassRef>
where
    I: IntoIterator<Item = &'a String>,
{
    let mut resolved: Vec<ClassRef> = Vec::new();
    for name in names {
        let existing = env.get(name).and_then(|value| match value {
            Value::Object(object) => Some(object.header().class.clone()),
            _ => None,
        });
        match existing {
            Some(class) if class.name == *name => resolved.push(class),
            _ => resolved.push(Gc::new(Class {
                shared: Default::default(),
                metaclass: Default::default(),
                sealed: false,
                version: None,
                doc: Default::default(),
                name: name.clone(),
                superclasses: Vec::new(),
                slots: Vec::new(),
                cpl: vec![name.clone()],
            })),
        }
    }
    resolved
}

/// Bind a class object under its name in the environment. The bound
/// value is the class object (ADR-044 的值槽), and it presents the
/// committed revision.
fn bind_class(env: &Gc<Env>, name: &str, class: &ClassRef) {
    let mut instance = crate::value::ZosInstance::new(class.clone());
    instance.header.flags = ObjectFlags::MUTABLE.with(ObjectFlags::CLASS_OBJECT);
    instance.slots.borrow_mut().insert(
        "__class_name__".into(),
        Value::Symbol((name.to_string()).into()),
    );
    env.set(name.to_string(), Value::object(Box::new(instance)));
}

/// Bind the explicitly named slot accessors of a class (ADR-089).
///
/// ADR-089 forbids *generating* accessor names by default — the
/// default surface stays `slot-value` / `set-slot!` — but a name the
/// program wrote (`:reader f` / `:writer f` / `:accessor f`) is a
/// binding request, and it must be callable. The reader reads the
/// slot; the writer writes it and returns the written instance; an
/// accessor provides both under the same name.
///
/// The binding is a function-slot binding (ADR-087 决定 1): an
/// accessor is a named function, never a value slot.
pub fn bind_slot_accessors(env: &Gc<Env>, slots: &[SlotDefinition]) {
    for slot in slots {
        // `:accessor f` is ONE name serving both directions: it reads
        // with one argument and writes with two. `:reader f` / `:writer
        // f` name the two directions separately.
        if let Some(name) = slot.accessor.clone() {
            env.set_fn(
                name.clone(),
                accessor_reader_writer(slot.name.clone(), name),
            );
            continue;
        }
        if let Some(name) = slot.reader.clone() {
            env.set_fn(name.clone(), accessor_reader(slot.name.clone(), name));
        }
        if let Some(name) = slot.writer.clone() {
            env.set_fn(name.clone(), accessor_writer(slot.name.clone(), name));
        }
    }
}

/// The reader half of a named accessor: `(f instance)` → the slot value.
fn accessor_reader(slot_name: String, name: String) -> Value {
    let label = name.clone();
    Value::NativeFunction(Arc::new(NativeFn::new(name, move |args, engine| {
        if args.len() != 1 {
            return Err(EvalError::wrong_arg_count(1, args.len()));
        }
        let read = [args[0].clone(), Value::Keyword((slot_name.clone()).into())];
        crate::builtins::zos_access::slot_value_fn(&read, engine).map_err(|error| {
            EvalError::custom(format!(
                "accessor '{label}' for slot '{slot_name}': {error}"
            ))
        })
    })))
}

/// The writer half of a named accessor: `(f instance value)` → the
/// written instance.
fn accessor_writer(slot_name: String, name: String) -> Value {
    let label = name.clone();
    Value::NativeFunction(Arc::new(NativeFn::new(name, move |args, engine| {
        if args.len() != 2 {
            return Err(EvalError::wrong_arg_count(2, args.len()));
        }
        let write = [
            args[0].clone(),
            Value::Keyword((slot_name.clone()).into()),
            args[1].clone(),
        ];
        crate::builtins::zos_access::set_slot_fn(&write, engine).map_err(|error| {
            EvalError::custom(format!("writer '{label}' for slot '{slot_name}': {error}"))
        })
    })))
}

/// A named `:accessor` serves both directions under one name: called
/// with the instance it READS the slot; called with the instance and a
/// value it WRITES the slot and returns the written instance.
fn accessor_reader_writer(slot_name: String, name: String) -> Value {
    let label = name.clone();
    Value::NativeFunction(Arc::new(NativeFn::new(
        name,
        move |args, engine| match args.len() {
            1 => {
                let read = [args[0].clone(), Value::Keyword((slot_name.clone()).into())];
                crate::builtins::zos_access::slot_value_fn(&read, engine).map_err(|error| {
                    EvalError::custom(format!(
                        "accessor '{label}' for slot '{slot_name}': {error}"
                    ))
                })
            }
            2 => {
                let write = [
                    args[0].clone(),
                    Value::Keyword((slot_name.clone()).into()),
                    args[1].clone(),
                ];
                crate::builtins::zos_access::set_slot_fn(&write, engine).map_err(|error| {
                    EvalError::custom(format!(
                        "accessor '{label}' for slot '{slot_name}': {error}"
                    ))
                })
            }
            other => Err(EvalError::wrong_arg_count_range(1, 2, other)),
        },
    )))
}

/// Evaluate a slot's unevaluated `:initform` (ADR-085/ADR-089): at
/// `make-instance` time for instance slots, once at class completion for
/// class-shared slots.
pub fn evaluate_initform(
    slot: &SlotDefinition,
    engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    let Some(sexp) = slot.initform_as_sexp()? else {
        return Ok(Value::Nil);
    };
    let eval_env = slot.initform_env.as_ref().unwrap_or_else(|| engine.env());
    let mut result = engine.eval_expr(&sexp, eval_env, false)?;
    crate::mvalues::clear();
    loop {
        match result {
            crate::special::TailResult::Value(value) => return Ok(value),
            crate::special::TailResult::TailCall(function, args) => {
                result = crate::eval::apply(function, args, engine)?;
                crate::mvalues::clear();
            }
            crate::special::TailResult::Recur(_) => {
                return Err(EvalError::recur_without_loop());
            }
        }
    }
}

/// The keyword-keyed map of a revision's bound shared-slot values — the
/// input a shared-slot migration function receives (ADR-089 决定 3).
fn shared_slot_map(class: &ClassRef) -> Value {
    let mut map = im::HashMap::new();
    for (name, value) in class.shared.borrow().iter() {
        map.insert(Value::Keyword((name.clone()).into()), value.clone());
    }
    Value::Map(std::sync::Arc::new(map))
}

/// Seed a revision's class-shared slot storage (ADR-089 决定 3): a
/// migration function for the slot runs ONCE at commit time over the old
/// revision's shared map; otherwise a bound old shared value is carried
/// over (旧值保留); otherwise the new `:init` is evaluated exactly once.
/// Any failure aborts the class transaction — nothing has been committed
/// yet, so the old revision stays in effect (回滚).
fn seed_shared_slots(
    class_name: &str,
    old: Option<&ClassRef>,
    new_slots: &[SlotDefinition],
    migrations: &[(String, Value)],
    engine: &dyn EvalEngine,
) -> Result<HashMap<String, Value>, EvalError> {
    let mut shared = HashMap::new();
    for slot in new_slots
        .iter()
        .filter(|slot| slot.scope == SlotScope::Class)
    {
        if let Some((_, function)) = migrations.iter().find(|(name, _)| name == &slot.name) {
            let old_map = old
                .map(shared_slot_map)
                .unwrap_or_else(|| Value::Map(std::sync::Arc::new(im::HashMap::new())));
            let value = crate::bytecode::call_value(function.clone(), vec![old_map], engine)
                .map_err(|error| {
                    EvalError::custom(format!(
                        "class {class_name} shared slot '{}' migration failed: {error}",
                        slot.name
                    ))
                })?;
            // ADR-093 L1: the migration result must satisfy the NEW
            // revision's declared type; a refusal aborts the transaction
            // before commit, so the old revision (and its shared
            // storage) stays in effect.
            crate::zos::slot_type::check_slot(slot, class_name, &value, engine)?;
            shared.insert(slot.name.clone(), value);
            continue;
        }
        if let Some(old_class) = old
            && let Some(old_slot) = old_class.slots.iter().find(|s| s.name == slot.name)
            && old_slot.scope == SlotScope::Class
            && let Some(value) = old_class.shared.borrow().get(&slot.name).cloned()
        {
            // ADR-093 L1: a carried-over shared value is judged by the
            // new revision's declared type inside the transaction — a
            // refusal rolls back to the old revision before anything
            // commits.
            crate::zos::slot_type::check_slot(slot, class_name, &value, engine)?;
            shared.insert(slot.name.clone(), value);
            continue;
        }
        if slot.initform.is_some() {
            let value = evaluate_initform(slot, engine).map_err(|error| {
                EvalError::custom(format!(
                    "class {class_name} shared slot '{}' initialization failed: {error}",
                    slot.name
                ))
            })?;
            // ADR-093 L1: the class-shared seed is judged inside the
            // transaction; a refusal aborts before commit (旧共享版本
            // 原样生效).
            crate::zos::slot_type::check_slot(slot, class_name, &value, engine)?;
            shared.insert(slot.name.clone(), value);
        }
    }
    Ok(shared)
}

/// Build the next revision of a class identity.
fn build_revision(
    identity: &ClassIdentityRef,
    previous: Option<ClassRef>,
    supers: Vec<ClassRef>,
    slots: Vec<SlotDefinition>,
    doc: Option<crate::doc::Doc>,
    metaclass: Option<ClassRef>,
    sealed: bool,
    migrations: Vec<(String, Value)>,
    engine: &dyn EvalEngine,
) -> Result<ClassRef, EvalError> {
    let name = identity.name.clone();
    // ADR-011 D5: reject inheriting from any sealed superclass.
    for superclass in &supers {
        if superclass.sealed {
            return Err(EvalError::custom(format!(
                "class {name} cannot inherit from sealed class {}",
                superclass.name
            )));
        }
    }
    // ADR-011 D5: a sealed class uses the standard closed layout and
    // rejects custom metaclasses (StandardClass is allowed).
    if sealed {
        if let Some(mc) = metaclass.as_ref() {
            if mc.name != "StandardClass" {
                return Err(EvalError::custom(format!(
                    "sealed class {name} cannot use custom metaclass {}",
                    mc.name
                )));
            }
        }
    }
    let cpl = if supers.is_empty() {
        vec![name.clone()]
    } else {
        c3_linearize(&name, &supers).map_err(EvalError::custom)?
    };
    let mut functions = migrations;
    functions.sort_by(|left, right| left.0.cmp(&right.0));
    // The seeding below can fail (a migration function or a shared
    // `:init` that errors) — and a failed transaction never existed, so
    // it must not consume a revision number: the next successful commit
    // takes the next number and the version chain stays gapless
    // (ADR-068 决定 1 事务性).
    let shared = seed_shared_slots(&name, previous.as_ref(), &slots, &functions, engine)?;
    // The number is only RESERVED here: a rejection after the build —
    // `validate-superclass`, or any later step before `commit` — must
    // not consume it, so `commit` advances the counter, and a failed
    // transaction leaves the chain gapless (ADR-068 决定 1 事务性).
    let number = identity.next_number.get();
    Ok(Gc::new(Class {
        shared: RefCell::new(shared),
        name,
        superclasses: supers,
        slots,
        cpl,
        doc: RefCell::new(doc),
        metaclass: RefCell::new(metaclass),
        sealed,
        version: Some(ClassVersion {
            identity: identity.clone(),
            number,
            previous,
            migration: if functions.is_empty() {
                None
            } else {
                Some(Box::new(MigrationPlan { functions }))
            },
        }),
    }))
}

/// The revision an instance presents right now: its migrated view when
/// it has one, its birth revision otherwise.
pub fn instance_view_class(instance: &crate::value::ZosInstance) -> ClassRef {
    match &*instance.migrated.borrow() {
        Some(view) => view.class.clone(),
        None => instance.header.class.clone(),
    }
}

/// The slot values an instance presents right now.
pub fn instance_view_slots(instance: &crate::value::ZosInstance) -> HashMap<String, Value> {
    match &*instance.migrated.borrow() {
        Some(view) => view.slots.clone(),
        None => instance.to_slot_map(),
    }
}

/// One slot value an instance presents right now — the read path does
/// not clone the whole slot map.
pub fn instance_view_slot(instance: &crate::value::ZosInstance, name: &str) -> Option<Value> {
    match &*instance.migrated.borrow() {
        Some(view) => view.slots.get(name).cloned(),
        None => instance.get_slot_raw(name),
    }
}

/// The scope that owns `name`, walking the environment chain.
fn owning_scope(env: &Gc<Env>, name: &str) -> Option<Gc<Env>> {
    let mut cursor = Some(env.clone());
    while let Some(scope) = cursor {
        if scope.get_owned(name).is_some() {
            return Some(scope);
        }
        cursor = scope.parent_handle().cloned();
    }
    None
}

/// Define a class — the `defclass` path.
///
/// A name that is not bound yet creates a fresh identity at revision 1.
/// A name that already denotes a class is a REDEFINITION: it produces the
/// next revision of the same identity, committed as one transaction.
/// A redefinition whose diff is incompatible (a slot added, removed or
/// retyped without a migration function) is rejected and the old
/// revision stays in effect (ADR-068 决定 1).
pub fn define_class(
    env: &Gc<Env>,
    name: &str,
    supers: Vec<ClassRef>,
    slots: Vec<SlotDefinition>,
    doc: Option<crate::doc::Doc>,
    metaclass: Option<ClassRef>,
    sealed: bool,
    engine: &dyn EvalEngine,
) -> Result<ClassRef, EvalError> {
    // A class NAME denotes one logical class: a definition for a name
    // that is already bound is a REDEFINITION of that class — the new
    // revision is published in the scope that owns the binding, so all
    // three faces agree on which class the name denotes (the VM binds
    // definitions in the lexical environment, the AST and meta faces in
    // a frame; the transaction's target is the same class either way).
    let owned = owning_scope(env, name).and_then(|scope| {
        scope.get_owned(name).and_then(|value| match value {
            Value::Object(object) => Some((scope, object.header().class.clone())),
            _ => None,
        })
    });

    match owned {
        Some((owner, class)) if class.version.is_some() => {
            let identity = class
                .version
                .as_ref()
                .expect("checked above")
                .identity
                .clone();
            // ADR-088 §2: a kernel root's identity and inheritance are
            // kernel-maintained and readonly — the transaction is
            // refused before anything is built or committed.
            if is_kernel_root_identity(&identity) {
                return Err(kernel_root_refusal(name));
            }
            let current = identity.current();
            // ADR-011 D5: sealed classes have an immutable closed layout —
            // neither redefining a sealed class nor sealing an already-open
            // class in-place is permitted.
            if current.sealed {
                return Err(EvalError::custom(format!(
                    "class {name} is sealed and cannot be redefined"
                )));
            }
            if sealed {
                return Err(EvalError::custom(format!(
                    "class {name} is already defined as open — cannot change :sealed on redefinition"
                )));
            }
            // ADR-089: a redefinition keeps the metaclass it committed
            // with — swapping a class's metaclass is not a slot change
            // and has no migration story, so it is refused (the old
            // revision stays in effect).
            let committed_metaclass = current
                .metaclass
                .borrow()
                .clone()
                .or_else(|| canonical_standard_class(env));
            // ADR-089: a redefinition keeps the metaclass it committed
            // with — swapping a class's metaclass is not a slot change
            // and has no migration story, so it is refused (the old
            // revision stays in effect). An unrecorded metaclass IS the
            // standard one, so an explicit `(:metaclass StandardClass)`
            // on such a class is accepted.
            if let Some(requested) = metaclass.as_ref() {
                if !same_class(requested, &committed_metaclass) {
                    return Err(EvalError::custom(format!(
                        "class {name} is already defined with metaclass {} — a redefinition cannot change the metaclass",
                        committed_metaclass
                            .as_ref()
                            .map(|meta| meta.name.clone())
                            .unwrap_or_else(|| "StandardClass".into())
                    )));
                }
            }
            let diff = diff_slots(&current.slots, &slots);
            check_compatible(&diff, &[], name, "update-class")?;
            let next = build_revision(
                &identity,
                Some(current.clone()),
                supers,
                slots,
                doc,
                committed_metaclass,
                false,
                Vec::new(),
                engine,
            )?;
            validate_superclasses(&next, engine)?;
            let next = run_class_finalization_protocols(next, engine)?;
            commit_transaction(env, &identity, &next)?;
            bind_class(&owner, name, &next);
            bind_slot_accessors(&owner, &next.slots);
            Ok(next)
        }
        _ => {
            let identity = Gc::new(ClassIdentity {
                name: name.to_string(),
                current: RefCell::new(None),
                next_number: Cell::new(1),
                kernel: Cell::new(None),
                subclasses: RefCell::new(Vec::new()),
            });
            let first = build_revision(
                &identity,
                None,
                supers,
                slots,
                doc,
                metaclass.or_else(|| canonical_standard_class(env)),
                sealed,
                Vec::new(),
                engine,
            )?;
            validate_superclasses(&first, engine)?;
            let first = run_class_finalization_protocols(first, engine)?;
            commit(&identity, &first);
            bind_class(env, name, &first);
            bind_slot_accessors(env, &first.slots);
            Ok(first)
        }
    }
}

/// The `update-class` transaction (ADR-068 决定 1).
///
/// Computes the diff between the committed revision and the new
/// definition, requires a migration function for every incompatible
/// change, and commits by swapping the identity's current-revision
/// pointer. A rejected transaction changes nothing: the old revision
/// stays in effect.
pub fn update_class(
    env: &Gc<Env>,
    name: &str,
    supers: Vec<ClassRef>,
    slots: Vec<SlotDefinition>,
    migrations: Vec<(String, Value)>,
    doc: Option<crate::doc::Doc>,
    metaclass: Option<ClassRef>,
    engine: &dyn EvalEngine,
) -> Result<ClassRef, EvalError> {
    // The transaction targets the class the name is bound to, wherever
    // that binding lives — and the new revision is published in the
    // scope that owns the binding.
    let found = owning_scope(env, name).and_then(|scope| {
        scope.get_owned(name).and_then(|value| match value {
            Value::Object(object) => Some((scope, object.header().class.clone())),
            _ => None,
        })
    });
    let (owner, class) = found.ok_or_else(|| {
        EvalError::custom(format!(
            "class not found: {name} — update-class redefines an existing class"
        ))
    })?;
    let identity = class
        .version
        .as_ref()
        .ok_or_else(|| {
            EvalError::custom(format!(
                "class {name} has no redefinable revision — built-in and synthetic classes are fixed"
            ))
        })?
        .identity
        .clone();
    // ADR-088 §2: readonly kernel roots — no transaction may publish a
    // revision that changes the root relations.
    if is_kernel_root_identity(&identity) {
        return Err(kernel_root_refusal(name));
    }
    let current = identity.current();
    // ADR-011 D5: sealed classes cannot be mutated by update-class.
    if current.sealed {
        return Err(EvalError::custom(format!(
            "class {name} is sealed and cannot be updated with update-class"
        )));
    }
    // ADR-089: the metaclass a class committed with is part of that
    // class's identity — a transaction cannot swap it (the old
    // revision stays in effect). An unrecorded metaclass IS the
    // standard one.
    let committed_metaclass = current
        .metaclass
        .borrow()
        .clone()
        .or_else(|| canonical_standard_class(env));
    if let Some(requested) = metaclass.as_ref() {
        if !same_class(requested, &committed_metaclass) {
            return Err(EvalError::custom(format!(
                "class {name} is already defined with metaclass {} — a redefinition cannot change the metaclass",
                committed_metaclass
                    .as_ref()
                    .map(|meta| meta.name.clone())
                    .unwrap_or_else(|| "StandardClass".into())
            )));
        }
    }
    let diff = diff_slots(&current.slots, &slots);
    check_compatible(&diff, &migrations, name, "update-class")?;
    let next = build_revision(
        &identity,
        Some(current.clone()),
        supers,
        slots,
        doc,
        committed_metaclass,
        false,
        migrations,
        engine,
    )?;
    validate_superclasses(&next, engine)?;
    let next = run_class_finalization_protocols(next, engine)?;
    commit_transaction(env, &identity, &next)?;
    bind_class(&owner, name, &next);
    bind_slot_accessors(&owner, &next.slots);
    Ok(next)
}

/// Commit a transaction (ADR-068 决定 1, ADR-011 D1): the candidate's
/// descendants are relinearized BEFORE anything is published, so an
/// inconsistent hierarchy rolls the whole transaction back with every
/// old revision still in effect; then the candidate and every cascaded
/// revision are published in one pass, each as a new revision of its own
/// identity. A call that pinned an older revision (ADR-068 决定 2) keeps
/// reading its own frozen precedence list. The new revisions are also
/// what retires the generic-function dispatch caches for the affected
/// classes: every cache key carries the argument class (its `Gc` identity
/// and its CPL contents), so no entry can serve a stale plan.
fn commit_transaction(
    env: &Gc<Env>,
    identity: &ClassIdentityRef,
    next: &ClassRef,
) -> Result<(), EvalError> {
    let cascaded = cascade_revisions(identity, next)?;
    commit(identity, next);
    for (child, revision) in cascaded {
        commit(&child, &revision);
        // The class object presents the committed revision, so the name
        // is re-published where it denotes THIS identity; an inner scope
        // shadowing the same name is another class and stays untouched.
        if let Some((scope, bound)) = bound_class_object(env, &revision.name)
            && class_identity_matches(&bound, &revision)
        {
            bind_class(&scope, &revision.name, &revision);
        }
    }
    Ok(())
}

/// The scope that binds the class object `name` denotes and the class
/// that object's header denotes — where a commit re-publishes the name.
fn bound_class_object(env: &Gc<Env>, name: &str) -> Option<(Gc<Env>, ClassRef)> {
    let scope = owning_scope(env, name)?;
    match scope.get_owned(name)? {
        Value::Object(object) => Some((scope, object.header().class.clone())),
        _ => None,
    }
}

/// Whether two direct-superclass lists denote the same classes in the same
/// order (one identity for versioned classes, the name otherwise).
fn same_supers(a: &[ClassRef], b: &[ClassRef]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| class_identity_matches(x, y))
}

/// ADR-011 D1 (超类变更级联重算): the revisions every defined descendant
/// of a superclass-changing candidate needs. Each descendant's CPL is
/// recomputed by C3 over the NEW precedence lists of its affected
/// ancestors — depth-first over the superclass direction, so an ancestor
/// is always relinearized before a class that inherits it — and a
/// descendant whose precedence list comes out unchanged is left alone.
/// Pure (nothing is committed here): an inconsistent hierarchy rejects
/// the whole transaction with every old revision still in effect (整体回滚).
fn cascade_revisions(
    identity: &ClassIdentityRef,
    next: &ClassRef,
) -> Result<Vec<(ClassIdentityRef, ClassRef)>, EvalError> {
    let Some(version) = next.version.as_ref() else {
        return Ok(Vec::new());
    };
    let Some(previous) = version.previous.as_ref() else {
        return Ok(Vec::new());
    };
    if same_supers(&previous.superclasses, &next.superclasses) || previous.cpl == next.cpl {
        return Ok(Vec::new());
    }
    // Every descendant identity, over the subclass registry.
    let mut affected: std::collections::HashSet<usize> = [identity.cell_id()].into();
    let mut descendants: Vec<ClassIdentityRef> = Vec::new();
    let mut queue: std::collections::VecDeque<ClassIdentityRef> =
        identity.subclasses.borrow().clone().into();
    while let Some(child) = queue.pop_front() {
        if !affected.insert(child.cell_id()) {
            continue;
        }
        queue.extend(child.subclasses.borrow().iter().cloned());
        descendants.push(child);
    }
    // The revision each affected identity contributes to a merge.
    let mut pending: HashMap<usize, ClassRef> = HashMap::from([(identity.cell_id(), next.clone())]);
    let mut cascaded = Vec::new();
    fn relinearize(
        child: &ClassIdentityRef,
        affected: &std::collections::HashSet<usize>,
        pending: &mut HashMap<usize, ClassRef>,
        cascaded: &mut Vec<(ClassIdentityRef, ClassRef)>,
        root: &str,
    ) -> Result<ClassRef, EvalError> {
        if let Some(done) = pending.get(&child.cell_id()) {
            return Ok(done.clone());
        }
        let current = child.current();
        let mut supers = Vec::with_capacity(current.superclasses.len());
        for superclass in &current.superclasses {
            let relinearized = superclass
                .version
                .as_ref()
                .filter(|version| affected.contains(&version.identity.cell_id()))
                .map(|version| relinearize(&version.identity, affected, pending, cascaded, root))
                .transpose()?;
            supers.push(relinearized.unwrap_or_else(|| committed_class(superclass)));
        }
        let cpl = c3_linearize(&current.name, &supers).map_err(|error| {
            EvalError::custom(format!(
                "class {root} redefinition is incompatible: {error}"
            ))
        })?;
        let revision = if cpl == current.cpl {
            current.clone()
        } else {
            // Same slots, supers and shared storage: only the precedence
            // list moves, so there is no migration plan.
            let revision = Gc::new(Class {
                shared: RefCell::new(current.shared.borrow().clone()),
                name: current.name.clone(),
                superclasses: current.superclasses.clone(),
                slots: current.slots.clone(),
                cpl,
                doc: RefCell::new(current.doc.borrow().clone()),
                metaclass: RefCell::new(current.metaclass.borrow().clone()),
                sealed: current.sealed,
                version: Some(ClassVersion {
                    identity: child.clone(),
                    number: child.next_number.get(),
                    previous: Some(current.clone()),
                    migration: None,
                }),
            });
            cascaded.push((child.clone(), revision.clone()));
            revision
        };
        pending.insert(child.cell_id(), revision.clone());
        Ok(revision)
    }
    for child in &descendants {
        relinearize(child, &affected, &mut pending, &mut cascaded, &next.name)?;
    }
    Ok(cascaded)
}

/// The atomic switch: one pointer swap publishes the new revision — and
/// only a commit consumes its revision number, so a rejected transaction
/// (a `validate-superclass` rejection included) leaves the version
/// chain gapless and the old revision in effect (ADR-068 决定 1).
fn commit(identity: &ClassIdentityRef, class: &ClassRef) {
    *identity.current.borrow_mut() = Some(class.clone());
    crate::builtins::types::bump_type_witness_epoch();
    if let Some(number) = class.version.as_ref().map(|version| version.number) {
        identity.next_number.set(number + 1);
    }
    // ADR-011 D1: record each committed direct-superclass relation in
    // the parent's subclass registry — the walk the CPL cascade makes.
    // Only a committed relation is recorded; a revision-less super (a
    // forward placeholder, a built-in) has no identity to register under.
    for superclass in &class.superclasses {
        let Some(version) = superclass.version.as_ref() else {
            continue;
        };
        let mut subclasses = version.identity.subclasses.borrow_mut();
        if !subclasses.iter().any(|child| ptr_eq(child, identity)) {
            subclasses.push(identity.clone());
        }
    }
}

// ── 惰性实例迁移 ──────────────────────────────────────────────────

thread_local! {
    /// The revisions pinned by in-flight generic calls (ADR-068 决定 2:
    /// 在途版本固定). The outermost pin for an identity wins — a nested
    /// call inside an in-flight call sees the same revision.
    static PINS: RefCell<Vec<(ClassIdentityRef, u64)>> = const { RefCell::new(Vec::new()) };
}

/// The revision an in-flight call pinned for this identity, if any.
///
/// TWO sources, the outermost wins: the interpreted generic-function
/// path's thread-local [`VersionPin`] (as before) and — when no
/// thread-local pin is live — the VM's current dynamic chain, which
/// carries the method scopes (ADR-068 决定 2 on the in-frame dispatch
/// path). The chain query needs no thread-local state of its own, so an
/// interleaved fiber never reads another fiber's pin, and a captured
/// scope stays pinned after its own frame was restored.
pub fn pinned_version(identity: &ClassIdentityRef) -> Option<u64> {
    let pinned = PINS.with(|pins| {
        pins.borrow()
            .iter()
            .find(|(pinned, _)| ptr_eq(pinned, identity))
            .map(|(_, version)| *version)
    });
    if pinned.is_some() {
        return pinned;
    }
    crate::vm::engine::outermost_method_pin(identity)
}

/// A pinned revision, released when the guard drops.
pub struct VersionPin {
    identity: ClassIdentityRef,
    pushed: bool,
}

impl VersionPin {
    /// Pin a revision for the duration of the guard. The outermost pin
    /// for an identity wins: a nested call does not unpin the revision
    /// the enclosing in-flight call resolved.
    pub fn push(identity: &ClassIdentityRef, version: u64) -> VersionPin {
        let pushed = PINS.with(|pins| {
            let mut pins = pins.borrow_mut();
            if pins.iter().any(|(pinned, _)| ptr_eq(pinned, identity)) {
                false
            } else {
                pins.push((identity.clone(), version));
                true
            }
        });
        VersionPin {
            identity: identity.clone(),
            pushed,
        }
    }
}

impl Drop for VersionPin {
    fn drop(&mut self) {
        if !self.pushed {
            return;
        }
        PINS.with(|pins| {
            let mut pins = pins.borrow_mut();
            if let Some(position) = pins
                .iter()
                .position(|(pinned, _)| ptr_eq(pinned, &self.identity))
            {
                pins.remove(position);
            }
        });
    }
}

/// The keyword-keyed map a migration function receives: the instance's
/// slot values before the migration.
fn slot_map(slots: &HashMap<String, Value>) -> Value {
    let mut map = im::HashMap::new();
    for (name, value) in slots {
        map.insert(Value::Keyword((name.clone()).into()), value.clone());
    }
    Value::Map(std::sync::Arc::new(map))
}

/// The revisions between `start` and `target`, oldest first.
fn revision_chain(current: &ClassRef, start: u64, target: u64) -> Vec<ClassRef> {
    let mut chain = Vec::new();
    let mut cursor = Some(current.clone());
    while let Some(class) = cursor {
        let Some(version) = class.version.as_ref() else {
            break;
        };
        if version.number <= start {
            break;
        }
        chain.push(class.clone());
        cursor = version.previous.clone();
    }
    chain.reverse();
    chain.retain(|class| {
        class
            .version
            .as_ref()
            .is_some_and(|version| version.number <= target)
    });
    chain
}

/// Apply one revision's migration plan to a slot map.
///
/// Class-shared slots never appear in an instance's slot map: their
/// migration runs ONCE at commit time (`seed_shared_slots`), so the
/// per-instance pass skips them entirely (ADR-089 决定 3).
fn apply_plan(
    revision: &ClassRef,
    slots: &HashMap<String, Value>,
    engine: &dyn EvalEngine,
) -> Result<HashMap<String, Value>, EvalError> {
    let plan = revision
        .version
        .as_ref()
        .and_then(|version| version.migration.as_ref());
    let active_slots = effective_slots(revision);
    // ADR-011 D6: for `:class -> :instance` lazy fan-out, expose the previous
    // revision's bound class-shared slot values in `old` so the migration
    // function `(fn (old) ...)` can read them directly with O(1) commit cost.
    let old = if let Some(prev) = revision
        .version
        .as_ref()
        .and_then(|version| version.previous.as_ref())
    {
        let mut combined = slots.clone();
        let prev_shared = prev.shared.borrow();
        for slot in &active_slots {
            if slot.scope == SlotScope::Instance
                && !combined.contains_key(&slot.name)
                && prev
                    .slots
                    .iter()
                    .any(|p| p.name == slot.name && p.scope == SlotScope::Class)
                && let Some(shared_val) = prev_shared.get(&slot.name)
            {
                combined.insert(slot.name.clone(), shared_val.clone());
            }
        }
        slot_map(&combined)
    } else {
        slot_map(slots)
    };
    let mut next: HashMap<String, Value> = HashMap::new();
    let instance_slot = |name: &str| {
        !active_slots
            .iter()
            .any(|slot| slot.name == name && slot.scope == SlotScope::Class)
    };
    if let Some(plan) = plan {
        for (name, function) in &plan.functions {
            // A class-shared slot's migration ran ONCE at commit time
            // (`seed_shared_slots`); the per-instance pass must not run
            // it again — the instance's slot map never carries the shared
            // value (ADR-089 决定 3).
            if !instance_slot(name) {
                continue;
            }
            let value = crate::bytecode::call_value(function.clone(), vec![old.clone()], engine)
                .map_err(|error| {
                    EvalError::custom(format!("class migration failed for slot '{name}': {error}"))
                })?;
            // A function registered for a slot the new revision does not
            // have is the acknowledgement of that removal — its result
            // is dropped, but the function still runs so the program can
            // archive the value elsewhere.
            if active_slots.iter().any(|slot| slot.name == *name) {
                next.insert(name.clone(), value);
            }
        }
    }
    for slot in &active_slots {
        if slot.scope == SlotScope::Class || next.contains_key(&slot.name) {
            continue;
        }
        if let Some(value) = slots.get(&slot.name) {
            next.insert(slot.name.clone(), value.clone());
        }
    }
    // ADR-093 L1: every value the revision presents — a migration
    // function's result or a carried-over value — must satisfy the
    // revision's declared slot type. The predicate runs Zio while no
    // borrow is held; a refusal leaves the instance on its old revision
    // (no half-migrated instance).
    for slot in &active_slots {
        if slot.scope == SlotScope::Class {
            continue;
        }
        if let Some(value) = next.get(&slot.name) {
            crate::zos::slot_type::check_slot(slot, &revision.name, value, engine)?;
        }
    }
    Ok(next)
}

/// Upgrade an instance to the current revision of its class (ADR-068
/// 决定 3: 首次触达时按迁移函数升级).
///
/// The upgrade is atomic per instance: a migration function that fails
/// leaves the instance on its old revision (no half-migrated instance)
/// and reports the failure to the caller. A revision pinned by an
/// in-flight call freezes the view (ADR-068 决定 2).
pub fn ensure_migrated(
    instance: &crate::value::ZosInstance,
    engine: &dyn EvalEngine,
) -> Result<(), EvalError> {
    ensure_migrated_inner(None, instance, engine)
}

pub fn ensure_migrated_value(
    instance_val: &Value,
    instance: &crate::value::ZosInstance,
    engine: &dyn EvalEngine,
) -> Result<(), EvalError> {
    ensure_migrated_inner(Some(instance_val), instance, engine)
}

fn ensure_migrated_inner(
    instance_val: Option<&Value>,
    instance: &crate::value::ZosInstance,
    engine: &dyn EvalEngine,
) -> Result<(), EvalError> {
    if instance.header.flags.contains(ObjectFlags::CLASS_OBJECT) {
        return Ok(());
    }
    let active_class = instance_view_class(instance);
    if active_class.is_layout_closed() {
        return Ok(());
    }
    let Some(version) = active_class.version.as_ref() else {
        return Ok(());
    };
    let current = version.identity.current();
    let Some(current_version) = current.version.as_ref() else {
        return Ok(());
    };
    // Fast path: check revision numbers BEFORE cloning the slot HashMap or querying TLS pins.
    let start = match &*instance.migrated.borrow() {
        Some(view) => view.number,
        None => {
            if current_version.number <= version.number {
                return Ok(());
            }
            version.number
        }
    };
    let identity = version.identity.clone();
    let pinned = pinned_version(&identity);
    let target = match pinned {
        Some(pinned) => pinned.min(current_version.number),
        None => current_version.number,
    };
    if target <= start {
        return Ok(());
    }
    let old_slots = match &*instance.migrated.borrow() {
        Some(view) => view.slots.clone(),
        None => instance.to_slot_map(),
    };
    let mut slots = old_slots.clone();
    for revision in revision_chain(&current, start, target) {
        slots = apply_plan(&revision, &slots, engine)?;
    }
    let run_amop_redefined =
        (engine.env().amop_flags_bits() & crate::zos::gf::AMOP_UPDATE_INSTANCE_REDEFINED) != 0;
    let prev_view = if run_amop_redefined {
        instance.migrated.borrow().clone()
    } else {
        None
    };
    *instance.migrated.borrow_mut() = Some(InstanceView {
        class: current.clone(),
        number: target,
        slots: slots.clone(),
    });
    if run_amop_redefined && let Some(inst_val) = instance_val {
        fn frozen_instance_slots(cls: &ClassRef, out: &mut std::collections::HashSet<String>) {
            for s in &cls.slots {
                if s.scope == SlotScope::Instance {
                    out.insert(s.name.clone());
                }
            }
            for sup in &cls.superclasses {
                frozen_instance_slots(sup, out);
            }
        }
        let mut old_effective = std::collections::HashSet::new();
        frozen_instance_slots(&active_class, &mut old_effective);
        let mut new_effective = std::collections::HashSet::new();
        frozen_instance_slots(&current, &mut new_effective);
        let added: Vec<Value> = new_effective
            .difference(&old_effective)
            .map(|name| Value::Keyword(name.as_str().into()))
            .collect();
        let mut discarded = Vec::new();
        let mut plist = im::HashMap::new();
        for name in old_effective.difference(&new_effective) {
            discarded.push(Value::Keyword(name.as_str().into()));
            if let Some(old_val) = old_slots.get(name) {
                plist.insert(Value::Keyword(name.as_str().into()), old_val.clone());
            }
        }
        let call_res = crate::builtins::zos_access::try_call_amop_gf(
            "update-instance-for-redefined-class",
            crate::builtins::zos_access::class_reentry_key(&current),
            vec![
                inst_val.clone(),
                Value::Vector(std::sync::Arc::new(added.into())),
                Value::Vector(std::sync::Arc::new(discarded.into())),
                Value::Map(std::sync::Arc::new(plist)),
            ],
            engine,
        );
        if let Err(err) = call_res {
            *instance.migrated.borrow_mut() = prev_view;
            return Err(err);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_c3_linearization_diamond() {
        // Class O (TObject)
        let o = Gc::new(Class {
            shared: Default::default(),
            metaclass: Default::default(),
            sealed: false,
            version: None,
            name: "O".into(),
            superclasses: vec![],
            slots: vec![],
            cpl: vec!["O".into()],
            doc: Default::default(),
        });
        // Class A extends O
        let a = Gc::new(Class {
            shared: Default::default(),
            metaclass: Default::default(),
            sealed: false,
            version: None,
            name: "A".into(),
            superclasses: vec![o.clone()],
            slots: vec![],
            cpl: vec!["A".into(), "O".into()],
            doc: Default::default(),
        });
        // Class B extends O
        let b = Gc::new(Class {
            shared: Default::default(),
            metaclass: Default::default(),
            sealed: false,
            version: None,
            name: "B".into(),
            superclasses: vec![o.clone()],
            slots: vec![],
            cpl: vec!["B".into(), "O".into()],
            doc: Default::default(),
        });
        // Class C extends A, B
        let cpl = c3_linearize("C", &[a, b]).expect("diamond linearizes");
        assert_eq!(cpl, vec!["C", "A", "B", "O"]);
    }

    #[test]
    fn test_inconsistent_ordering_is_rejected() {
        // A extends (X, Y); B extends (Y, X); D extends (A, B) — no C3
        // ordering exists, so definition must be refused, not guessed.
        let mk = |name: &str, supers: Vec<&Gc<Class>>| {
            let supers: Vec<ClassRef> = supers.into_iter().cloned().collect();
            let cpl = c3_linearize(name, &supers).expect("base class linearizes");
            Gc::new(Class {
                shared: Default::default(),
                metaclass: Default::default(),
                sealed: false,
                version: None,
                name: name.into(),
                superclasses: supers,
                slots: vec![],
                cpl,
                doc: Default::default(),
            })
        };
        let mk_root = |name: &str| {
            Gc::new(Class {
                shared: Default::default(),
                metaclass: Default::default(),
                sealed: false,
                version: None,
                name: name.into(),
                superclasses: vec![],
                slots: vec![],
                cpl: vec![name.into()],
                doc: Default::default(),
            })
        };
        let x = mk_root("X");
        let y = mk_root("Y");
        let a = mk("A", vec![&x, &y]);
        let b = mk("B", vec![&y, &x]);
        let supers: Vec<ClassRef> = vec![a, b];
        let err = c3_linearize("D", &supers).expect_err("conflicting order must be rejected");
        assert!(err.contains("inconsistent class hierarchy"), "{err}");
    }

    #[test]
    fn test_cyclic_superclass_chain_is_rejected() {
        // P extends Q (placeholder at definition time); Q extends P — the
        // merge "succeeds" but repeats Q, which the duplicate check refuses.
        let q_placeholder = Gc::new(Class {
            shared: Default::default(),
            metaclass: Default::default(),
            sealed: false,
            version: None,
            name: "Q".into(),
            superclasses: vec![],
            slots: vec![],
            cpl: vec!["Q".into()],
            doc: Default::default(),
        });
        let p = Gc::new(Class {
            shared: Default::default(),
            metaclass: Default::default(),
            sealed: false,
            version: None,
            name: "P".into(),
            superclasses: vec![q_placeholder],
            slots: vec![],
            cpl: vec!["P".into(), "Q".into()],
            doc: Default::default(),
        });
        let supers: Vec<ClassRef> = vec![p];
        let err = c3_linearize("Q", &supers).expect_err("cycle must be rejected");
        assert!(err.contains("more than once"), "{err}");
    }
}

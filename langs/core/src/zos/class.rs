use crate::error::EvalError;
use crate::gc::Gc;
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
            Value::Symbol(_) => self.find_by_name("Symbol").unwrap_or_else(|| top.clone()),
            Value::Keyword(_) => self.find_by_name("Keyword").unwrap_or_else(|| top.clone()),
            Value::List(_, _) => self.find_by_name("List").unwrap_or_else(|| top.clone()),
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
pub fn committed_class(class: &ClassRef) -> ClassRef {
    match class.version.as_ref() {
        Some(version) => {
            let current = version.identity.current();
            match pinned_version(&version.identity) {
                Some(pinned) => {
                    let mut cursor = Some(current.clone());
                    while let Some(rev) = cursor {
                        let Some(v) = rev.version.as_ref() else {
                            break;
                        };
                        if v.number == pinned {
                            return rev;
                        }
                        cursor = v.previous.clone();
                    }
                    current
                }
                None => current,
            }
        }
        None => class.clone(),
    }
}

/// Canonical built-in class hierarchy entry for a non-object value type
/// (with `TObject` as root, matching `make_builtin_classes`).
pub fn builtin_class_ref(name: &str) -> ClassRef {
    let tobject = Gc::new(Class {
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
        version: None,
        doc: Default::default(),
        name: name.to_string(),
        superclasses: vec![tobject],
        slots: Vec::new(),
        cpl: vec![name.to_string(), "TObject".into()],
    })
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
        Value::Keyword(_) => "Keyword".into(),
        Value::List(_, _) => "List".into(),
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
        Value::Future(_) => "Future".into(),
        Value::Channel(_) => "Channel".into(),
        Value::Continuation(_) => "Continuation".into(),
        Value::OpaqueHandle(_) => "OpaqueHandle".into(),
    }
}

/// Resolve the effective `ClassRef` of any `Value`, lazily migrating ZOS
/// instances to their class's committed revision (respecting ADR-068 pins).
pub fn value_class_ref(v: &Value, engine: &dyn EvalEngine) -> Result<ClassRef, EvalError> {
    if let Value::Object(o) = v {
        if let Some(instance) = o
            .inner()
            .as_any()
            .downcast_ref::<crate::value::ZosInstance>()
        {
            if instance.header.flags.contains(ObjectFlags::CLASS_OBJECT) {
                return Ok(committed_class(&instance.header.class));
            }
            ensure_migrated(instance, engine)?;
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
pub fn is_a(value: &Value, target: &Value, engine: &dyn EvalEngine) -> Result<bool, EvalError> {
    let value_class = value_class_ref(value, engine)?;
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

/// Collect all effective slot definitions for `class`, walking the C3
/// precedence chain (most specific first) and resolving each ancestor to
/// its committed revision.
pub fn effective_slots(class: &ClassRef) -> Vec<SlotDefinition> {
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

    let mut effective: Vec<SlotDefinition> = Vec::new();
    for cls in &visited {
        for slot in &cls.slots {
            if let Some(existing) = effective.iter_mut().find(|s| s.name == slot.name) {
                for initarg in &slot.initargs {
                    if !existing.initargs.contains(initarg) {
                        existing.initargs.push(initarg.clone());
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

/// ADR-085 槽协议五态读取入口:
/// 1. 不存在（不在类的有效槽表中）→ `slot not found: <name>`
/// 2. 存在未绑定（在类的有效槽表中，但实例无值）→ `UninitializedBinding`（同族 ADR-062）
/// 3. nil（绑定值为 `Value::Nil`）→ 返回 `Ok(Value::Nil)`
/// 4. 只读 / 5. 被拒 → Tier1 载体未达（无槽写入口 / 无槽级授权策略）
pub fn read_instance_slot(
    instance: &crate::value::ZosInstance,
    slot_name: &str,
) -> Result<Value, EvalError> {
    let class = instance_view_class(instance);
    let effective = effective_slots(&class);
    let Some(slot_def) = effective.iter().find(|s| s.name == slot_name) else {
        return Err(EvalError::custom(format!("slot not found: {slot_name}")));
    };
    match instance_view_slot(instance, slot_name) {
        Some(val) => Ok(val),
        None => Err(EvalError::uninitialized_binding(
            slot_name,
            slot_def.definition_site,
        )),
    }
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
use crate::zos::object::{
    ClassIdentity, ClassIdentityRef, ClassVersion, InstanceView, MigrationPlan, ObjectFlags,
    SlotDefinition,
};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;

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
}

impl SlotChange {
    fn describe(self) -> &'static str {
        match self {
            SlotChange::Unchanged => "unchanged",
            SlotChange::Added => "was added",
            SlotChange::Removed => "was removed",
            SlotChange::Retyped => "changed its declared type",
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
                if slot.type_name != candidate.type_name {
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
    instance
        .slots
        .insert("__class_name__".into(), Value::Symbol(name.to_string()));
    env.set(name.to_string(), Value::object(Box::new(instance)));
}

/// Build the next revision of a class identity.
fn build_revision(
    identity: &ClassIdentityRef,
    previous: Option<ClassRef>,
    supers: Vec<ClassRef>,
    slots: Vec<SlotDefinition>,
    doc: Option<crate::doc::Doc>,
    migrations: Vec<(String, Value)>,
) -> Result<ClassRef, EvalError> {
    let name = identity.name.clone();
    let cpl = if supers.is_empty() {
        vec![name.clone()]
    } else {
        c3_linearize(&name, &supers).map_err(EvalError::custom)?
    };
    let number = identity.next_number.get();
    identity.next_number.set(number + 1);
    let mut functions = migrations;
    functions.sort_by(|left, right| left.0.cmp(&right.0));
    Ok(Gc::new(Class {
        name,
        superclasses: supers,
        slots,
        cpl,
        doc: RefCell::new(doc),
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
        None => instance.slots.clone(),
    }
}

/// One slot value an instance presents right now — the read path does
/// not clone the whole slot map.
pub fn instance_view_slot(instance: &crate::value::ZosInstance, name: &str) -> Option<Value> {
    match &*instance.migrated.borrow() {
        Some(view) => view.slots.get(name).cloned(),
        None => instance.slots.get(name).cloned(),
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
            let current = identity.current();
            let diff = diff_slots(&current.slots, &slots);
            check_compatible(&diff, &[], name, "update-class")?;
            let next = build_revision(&identity, Some(current), supers, slots, doc, Vec::new())?;
            commit(&identity, &next);
            bind_class(&owner, name, &next);
            Ok(next)
        }
        _ => {
            let identity = Gc::new(ClassIdentity {
                name: name.to_string(),
                current: RefCell::new(None),
                next_number: Cell::new(1),
            });
            let first = build_revision(&identity, None, supers, slots, doc, Vec::new())?;
            commit(&identity, &first);
            bind_class(env, name, &first);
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
    let current = identity.current();
    let diff = diff_slots(&current.slots, &slots);
    check_compatible(&diff, &migrations, name, "update-class")?;
    let next = build_revision(&identity, Some(current), supers, slots, doc, migrations)?;
    commit(&identity, &next);
    bind_class(&owner, name, &next);
    Ok(next)
}

/// The atomic switch: one pointer swap publishes the new revision.
fn commit(identity: &ClassIdentityRef, class: &ClassRef) {
    *identity.current.borrow_mut() = Some(class.clone());
}

// ── 惰性实例迁移 ──────────────────────────────────────────────────

thread_local! {
    /// The revisions pinned by in-flight generic calls (ADR-068 决定 2:
    /// 在途版本固定). The outermost pin for an identity wins — a nested
    /// call inside an in-flight call sees the same revision.
    static PINS: RefCell<Vec<(ClassIdentityRef, u64)>> = const { RefCell::new(Vec::new()) };
}

/// The revision an in-flight call pinned for this identity, if any.
pub fn pinned_version(identity: &ClassIdentityRef) -> Option<u64> {
    PINS.with(|pins| {
        pins.borrow()
            .iter()
            .find(|(pinned, _)| ptr_eq(pinned, identity))
            .map(|(_, version)| *version)
    })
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
        map.insert(Value::Keyword(name.clone()), value.clone());
    }
    Value::Map(map)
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
fn apply_plan(
    revision: &ClassRef,
    slots: &HashMap<String, Value>,
    engine: &dyn EvalEngine,
) -> Result<HashMap<String, Value>, EvalError> {
    let plan = revision
        .version
        .as_ref()
        .and_then(|version| version.migration.as_ref());
    let old = slot_map(slots);
    let mut next: HashMap<String, Value> = HashMap::new();
    let active_slots = effective_slots(revision);
    if let Some(plan) = plan {
        for (name, function) in &plan.functions {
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
        if next.contains_key(&slot.name) {
            continue;
        }
        if let Some(value) = slots.get(&slot.name) {
            next.insert(slot.name.clone(), value.clone());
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
    if instance.header.flags.contains(ObjectFlags::CLASS_OBJECT) {
        return Ok(());
    }
    let Some(version) = instance.header.class.version.as_ref() else {
        return Ok(());
    };
    let identity = version.identity.clone();
    let current = identity.current();
    let Some(current_version) = current.version.as_ref() else {
        return Ok(());
    };
    let pinned = pinned_version(&identity);
    let target = match pinned {
        Some(pinned) => pinned.min(current_version.number),
        None => current_version.number,
    };
    let (start, mut slots) = match &*instance.migrated.borrow() {
        Some(view) => (view.number, view.slots.clone()),
        None => (version.number, instance.slots.clone()),
    };
    if target <= start {
        return Ok(());
    }
    for revision in revision_chain(&current, start, target) {
        slots = apply_plan(&revision, &slots, engine)?;
    }
    *instance.migrated.borrow_mut() = Some(InstanceView {
        class: current,
        number: target,
        slots,
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_c3_linearization_diamond() {
        // Class O (TObject)
        let o = Gc::new(Class {
            version: None,
            name: "O".into(),
            superclasses: vec![],
            slots: vec![],
            cpl: vec!["O".into()],
            doc: Default::default(),
        });
        // Class A extends O
        let a = Gc::new(Class {
            version: None,
            name: "A".into(),
            superclasses: vec![o.clone()],
            slots: vec![],
            cpl: vec!["A".into(), "O".into()],
            doc: Default::default(),
        });
        // Class B extends O
        let b = Gc::new(Class {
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
            version: None,
            name: "Q".into(),
            superclasses: vec![],
            slots: vec![],
            cpl: vec!["Q".into()],
            doc: Default::default(),
        });
        let p = Gc::new(Class {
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

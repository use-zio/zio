use crate::error::EvalError;
use crate::gc::{Gc, Trace};
use crate::sexp::Sexp;
use crate::value::Value;
use crate::zos::class::is_subclass_of_name;
use crate::zos::layer::ActiveLayers;
use crate::zos::object::ClassRef;
use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;

/// Session-scoped AMOP fast-path bitmap flags (ADR-011 / R-ZOS-10).
/// A bit is set iff the corresponding AMOP protocol generic function has at
/// least one user-registered method (in base or any layer) beyond its default
/// kernel method. Cleared atomically when custom methods are removed or undone.
// Family 2: Instance & Slot protocols
pub const AMOP_SLOT_VALUE_USING_CLASS: u32 = 1 << 0;
pub const AMOP_SET_SLOT_VALUE_USING_CLASS: u32 = 1 << 1;
pub const AMOP_SLOT_BOUND_USING_CLASS: u32 = 1 << 2;
pub const AMOP_SLOT_UNBOUND: u32 = 1 << 3;
pub const AMOP_SLOT_MISSING: u32 = 1 << 4;
pub const AMOP_ALLOCATE_INSTANCE: u32 = 1 << 5;
pub const AMOP_INITIALIZE_INSTANCE: u32 = 1 << 6;
pub const AMOP_SHARED_INITIALIZE: u32 = 1 << 7;
// Family 1: Class construction & inheritance protocols
pub const AMOP_COMPUTE_CPL: u32 = 1 << 8;
pub const AMOP_COMPUTE_SLOTS: u32 = 1 << 9;
pub const AMOP_FINALIZE_INHERITANCE: u32 = 1 << 10;
// Family 3 & 4: Generic dispatch & method combination protocols
pub const AMOP_COMPUTE_APPLICABLE_METHODS: u32 = 1 << 11;
pub const AMOP_COMPUTE_APPLICABLE_METHODS_USING_CLASSES: u32 = 1 << 12;
pub const AMOP_COMPUTE_EFFECTIVE_METHOD: u32 = 1 << 13;
// Family 5: Class redefinition & instance migration protocols
pub const AMOP_UPDATE_INSTANCE_REDEFINED: u32 = 1 << 14;
pub const AMOP_UPDATE_INSTANCE_DIFFERENT: u32 = 1 << 15;

pub const AMOP_SLOT_READ_MASK: u32 =
    AMOP_SLOT_VALUE_USING_CLASS | AMOP_SLOT_UNBOUND | AMOP_SLOT_MISSING;
pub const AMOP_SLOT_WRITE_MASK: u32 = AMOP_SET_SLOT_VALUE_USING_CLASS | AMOP_SLOT_MISSING;
pub const AMOP_INSTANCE_INIT_MASK: u32 =
    AMOP_ALLOCATE_INSTANCE | AMOP_INITIALIZE_INSTANCE | AMOP_SHARED_INITIALIZE;
pub const AMOP_CLASS_FINALIZE_MASK: u32 =
    AMOP_COMPUTE_CPL | AMOP_COMPUTE_SLOTS | AMOP_FINALIZE_INHERITANCE;
pub const AMOP_DISPATCH_PROTOCOL_MASK: u32 = AMOP_COMPUTE_APPLICABLE_METHODS
    | AMOP_COMPUTE_APPLICABLE_METHODS_USING_CLASSES
    | AMOP_COMPUTE_EFFECTIVE_METHOD;

/// The qualifier of a method in a generic function.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MethodQualifier {
    Primary,
    Before,
    After,
    Around,
    /// Custom qualifier for non-standard method combinations (e.g. `:+`, `:list`, `:validate`).
    Custom(String),
}

impl MethodQualifier {
    pub fn label(&self) -> &str {
        match self {
            Self::Primary => "primary",
            Self::Before => "before",
            Self::After => "after",
            Self::Around => "around",
            Self::Custom(name) => name.as_str(),
        }
    }

    pub fn from_keyword_str(raw: &str) -> Self {
        let stripped = raw.strip_prefix(':').unwrap_or(raw);
        match stripped {
            "primary" => Self::Primary,
            "before" => Self::Before,
            "after" => Self::After,
            "around" => Self::Around,
            other => Self::Custom(other.to_string()),
        }
    }

    pub fn to_keyword_value(&self) -> Value {
        Value::Keyword(self.label().into())
    }
}

/// A method belonging to a generic function.
#[derive(Debug, Clone)]
pub struct Method {
    pub specializers: Vec<Specializer>,
    pub qualifier: MethodQualifier,
    /// The function body as a Value::Function (captured at defmethod time).
    pub body: Gc<crate::value::Function>,
    /// The documentation attached to this method (ADR-080). A method doc
    /// is a *method restriction*: it documents this method only and is
    /// never merged into the generic function's own (general contract)
    /// documentation.
    pub doc: std::cell::RefCell<Option<crate::doc::Doc>>,
}

unsafe impl Trace for Method {
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        self.specializers.trace(visit);
        self.body.trace(visit);
    }
}

/// Static specializer lattice (ADR-011 Decision 6 #1 / R-ZOS-03):
/// `Eql > Exact (Class C3) > And > Protocol > OneOf > T`.
///
/// Arbitrary runtime value predicates (`where`) are intentionally excluded
/// from the static lattice and handled through AMOP Family 3
/// `compute-applicable-methods-using-classes` returning `cacheable? = false`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Specializer {
    /// `(eql value)` — exact value equality (highest specificity).
    Eql(Value),
    /// Accept only this exact class or its subclasses (by C3 CPL).
    Exact(String),
    /// `(and S1 S2 ...)` — intersection of static specializers.
    And(Vec<Specializer>),
    /// `(protocol ProtoName)` — matches any class satisfying `ProtoName`.
    Protocol(String),
    /// `(oneof v1 v2 ...)` — finite literal enumeration.
    OneOf(Vec<Value>),
    /// Accept any type (lowest specificity).
    T,
}

unsafe impl Trace for Specializer {
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        match self {
            Specializer::Eql(v) => v.trace(visit),
            Specializer::OneOf(vs) => {
                for v in vs {
                    v.trace(visit);
                }
            }
            Specializer::And(parts) => {
                for p in parts {
                    p.trace(visit);
                }
            }
            Specializer::Exact(_) | Specializer::Protocol(_) | Specializer::T => {}
        }
    }
}

impl Specializer {
    /// Static lattice rank: lower number = higher specificity.
    pub fn lattice_rank(&self) -> u8 {
        match self {
            Specializer::Eql(_) => 0,
            Specializer::Exact(_) => 1,
            Specializer::And(_) => 2,
            Specializer::Protocol(_) => 3,
            Specializer::OneOf(_) => 4,
            Specializer::T => 5,
        }
    }

    pub fn is_value_dependent(&self) -> bool {
        match self {
            Specializer::Eql(_) | Specializer::OneOf(_) => true,
            Specializer::And(parts) => parts.iter().any(Self::is_value_dependent),
            Specializer::Exact(_) | Specializer::Protocol(_) | Specializer::T => false,
        }
    }

    pub fn is_protocol_dependent(&self) -> bool {
        match self {
            Specializer::Protocol(_) => true,
            Specializer::And(parts) => parts.iter().any(Self::is_protocol_dependent),
            Specializer::Eql(_)
            | Specializer::Exact(_)
            | Specializer::OneOf(_)
            | Specializer::T => false,
        }
    }

    pub fn display_label(&self) -> String {
        match self {
            Specializer::T => String::from("t"),
            Specializer::Exact(name) => name.clone(),
            Specializer::Eql(v) => format!("(eql {v})"),
            Specializer::Protocol(p) => format!("(protocol {p})"),
            Specializer::OneOf(vs) => {
                let items: Vec<String> = vs.iter().map(|v| format!("{v}")).collect();
                format!("(oneof {})", items.join(" "))
            }
            Specializer::And(parts) => {
                let items: Vec<String> = parts.iter().map(Self::display_label).collect();
                format!("(and {})", items.join(" "))
            }
        }
    }

    pub fn to_value(&self) -> Value {
        match self {
            Specializer::T => Value::Keyword("t".into()),
            Specializer::Exact(name) => Value::Symbol(name.as_str().into()),
            Specializer::Eql(v) => Value::list([Value::Symbol("eql".into()), v.clone()]),
            Specializer::Protocol(p) => Value::list([
                Value::Symbol("protocol".into()),
                Value::Symbol(p.as_str().into()),
            ]),
            Specializer::OneOf(vs) => {
                let mut items = Vec::with_capacity(vs.len() + 1);
                items.push(Value::Symbol("oneof".into()));
                items.extend(vs.iter().cloned());
                Value::list(items)
            }
            Specializer::And(parts) => {
                let mut items = Vec::with_capacity(parts.len() + 1);
                items.push(Value::Symbol("and".into()));
                items.extend(parts.iter().map(Self::to_value));
                Value::list(items)
            }
        }
    }

    /// Parse a specializer from a runtime `Value` (used by `add-method!`, `remove-method!`).
    pub fn from_value(spec: &Value) -> Result<Self, EvalError> {
        match spec {
            Value::Symbol(s) if s.as_str() == "t" || s.as_str() == "T" => Ok(Specializer::T),
            Value::Keyword(k) if k.as_str() == "t" || k.as_str() == "T" => Ok(Specializer::T),
            Value::Boolean(true) => Ok(Specializer::T),
            Value::Symbol(s) => Ok(Specializer::Exact(s.to_string())),
            Value::List(lp) if !lp.items.is_empty() => {
                let head = match lp.items.front() {
                    Some(Value::Symbol(s)) => s.as_str(),
                    _ => {
                        return Err(EvalError::invalid_form(format!(
                            "invalid specializer: {spec}"
                        )));
                    }
                };
                match head {
                    "eql" => {
                        if lp.items.len() != 2 {
                            return Err(EvalError::invalid_form(
                                "eql specializer requires exactly 1 value: (eql value)",
                            ));
                        }
                        Ok(Specializer::Eql(lp.items[1].clone()))
                    }
                    "protocol" => {
                        if lp.items.len() != 2 {
                            return Err(EvalError::invalid_form(
                                "protocol specializer requires a protocol name: (protocol Name)",
                            ));
                        }
                        match &lp.items[1] {
                            Value::Symbol(name) => Ok(Specializer::Protocol(name.to_string())),
                            Value::String(name) => Ok(Specializer::Protocol(name.to_string())),
                            other => Err(EvalError::invalid_form(format!(
                                "protocol specializer expects a protocol name symbol, got {other}"
                            ))),
                        }
                    }
                    "oneof" => {
                        if lp.items.len() < 2 {
                            return Err(EvalError::invalid_form(
                                "oneof specializer requires at least 1 value: (oneof v1 ...)",
                            ));
                        }
                        let mut values = Vec::with_capacity(lp.items.len() - 1);
                        for v in lp.items.iter().skip(1) {
                            if !values.contains(v) {
                                values.push(v.clone());
                            }
                        }
                        Ok(Specializer::OneOf(values))
                    }
                    "and" => {
                        if lp.items.len() < 2 {
                            return Err(EvalError::invalid_form(
                                "and specializer requires at least 1 sub-specializer: (and S1 ...)",
                            ));
                        }
                        let mut parts = Vec::new();
                        for item in lp.items.iter().skip(1) {
                            match Self::from_value(item)? {
                                Specializer::And(inner) => parts.extend(inner),
                                Specializer::T => {}
                                other => parts.push(other),
                            }
                        }
                        if parts.is_empty() {
                            Ok(Specializer::T)
                        } else if parts.len() == 1 {
                            Ok(parts.remove(0))
                        } else {
                            Ok(Specializer::And(parts))
                        }
                    }
                    "where" => Err(EvalError::invalid_form(
                        "where value predicates are not part of the static specializer lattice; customize AMOP compute-applicable-methods-using-classes (returning cacheable? = false) and compute-applicable-methods instead",
                    )),
                    _ => Err(EvalError::invalid_form(format!(
                        "invalid specializer: {spec}"
                    ))),
                }
            }
            other => Err(EvalError::invalid_form(format!(
                "invalid specializer: {other}"
            ))),
        }
    }

    /// Parse a specializer from a source `Sexp` (used by `defmethod` in AST/VM).
    pub fn from_sexp(sexp: &Sexp) -> Result<Self, EvalError> {
        let val = sexp_to_literal_value(sexp)?;
        Self::from_value(&val)
    }

    /// Encode into a compact string for image serialization.
    pub fn encode_image_str(&self) -> String {
        match self {
            Specializer::T => "T".to_string(),
            Specializer::Exact(name) => format!("exact:{name}"),
            Specializer::Protocol(name) => format!("protocol:{name}"),
            Specializer::Eql(_) | Specializer::OneOf(_) | Specializer::And(_) => {
                format!("expr:{}", self.display_label())
            }
        }
    }

    /// Decode from an image string (backward-compatible with `"T"` and `"exact:Name"`).
    pub fn decode_image_str(s: &str) -> Self {
        if let Some(name) = s.strip_prefix("exact:") {
            Specializer::Exact(name.to_string())
        } else if let Some(name) = s.strip_prefix("protocol:") {
            Specializer::Protocol(name.to_string())
        } else if let Some(expr) = s.strip_prefix("expr:") {
            crate::reader::read(expr)
                .ok()
                .and_then(|sexp| Self::from_sexp(&sexp).ok())
                .unwrap_or(Specializer::T)
        } else {
            Specializer::T
        }
    }
}

fn sexp_to_literal_value(sexp: &Sexp) -> Result<Value, EvalError> {
    match sexp {
        Sexp::Nil => Ok(Value::Nil),
        Sexp::Boolean(b) => Ok(Value::Boolean(*b)),
        Sexp::Integer(n, _) => Ok(Value::Integer(*n)),
        Sexp::Float(f, _) => Ok(Value::Float(*f)),
        Sexp::String(s, _) => Ok(Value::String(s.as_str().into())),
        Sexp::Keyword(k, _) => {
            let stripped = k.strip_prefix(':').unwrap_or(k);
            Ok(Value::Keyword(stripped.into()))
        }
        Sexp::Symbol(s, _) => Ok(Value::Symbol(s.as_str().into())),
        Sexp::List(items, _)
            if items.len() == 2 && matches!(&items[0], Sexp::Symbol(s, _) if s == "quote") =>
        {
            sexp_to_literal_value(&items[1])
        }
        Sexp::List(items, _) => {
            let vals = items
                .iter()
                .map(sexp_to_literal_value)
                .collect::<Result<Vec<_>, _>>()?;
            Ok(Value::list(vals))
        }
        Sexp::Vector(items, _) => {
            let vals = items
                .iter()
                .map(sexp_to_literal_value)
                .collect::<Result<Vec<_>, _>>()?;
            Ok(Value::Vector(std::sync::Arc::new(vals.into())))
        }
        other => Err(EvalError::invalid_form(format!(
            "unsupported literal in specializer: {other}"
        ))),
    }
}

/// First-class method combination specification (ADR-011 / R-ZOS-10 Family 4).
#[derive(Debug, Clone)]
pub enum MethodCombinationKind {
    /// Standard CLOS combination: `:around` → `:before` → `:primary` chain → `:after`.
    Standard,
    /// Short-form operator combination: `(op m1 m2 ...)` over methods matching
    /// qualifier `operator` (or `:primary`), wrapped by any `:around` methods.
    ShortForm {
        operator: String,
        identity_with_one_argument: bool,
        most_specific_last: bool,
    },
    /// Long-form custom combination: `combiner` is called with `(methods-vec args-vec)`
    /// and returns the combined result.
    LongForm { combiner: Value },
}

unsafe impl Trace for MethodCombinationKind {
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        if let MethodCombinationKind::LongForm { combiner } = self {
            combiner.trace(visit);
        }
    }
}

#[derive(Debug, Clone)]
pub struct MethodCombination {
    pub name: String,
    pub kind: MethodCombinationKind,
}

unsafe impl Trace for MethodCombination {
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        self.kind.trace(visit);
    }
}

impl MethodCombination {
    pub fn standard() -> Self {
        Self {
            name: "standard".to_string(),
            kind: MethodCombinationKind::Standard,
        }
    }

    pub fn builtin_short(name: &str) -> Option<Self> {
        let (operator, identity_with_one_argument) = match name {
            "+" => ("+", true),
            "and" => ("and", true),
            "or" => ("or", true),
            "list" => ("list", false),
            "append" => ("append", true),
            "progn" | "do" => ("do", true),
            "min" => ("min", true),
            "max" => ("max", true),
            _ => return None,
        };
        Some(Self {
            name: name.to_string(),
            kind: MethodCombinationKind::ShortForm {
                operator: operator.to_string(),
                identity_with_one_argument,
                most_specific_last: false,
            },
        })
    }
}

/// A ZosObject wrapper for a `MethodCombination` (instance of `MethodCombination`).
#[derive(Debug, Clone)]
pub struct MethodCombinationObject {
    pub header: crate::zos::object::ObjectHeader,
    pub combo: Gc<MethodCombination>,
}

impl MethodCombinationObject {
    pub fn new(combo: MethodCombination) -> Self {
        Self {
            header: crate::zos::object::ObjectHeader {
                class: Gc::new(crate::zos::object::Class {
                    version: None,
                    shared: Default::default(),
                    metaclass: Default::default(),
                    sealed: false,
                    doc: Default::default(),
                    name: "MethodCombination".into(),
                    superclasses: Vec::new(),
                    slots: Vec::new(),
                    cpl: vec![
                        "MethodCombination".into(),
                        "StandardObject".into(),
                        "TObject".into(),
                    ],
                }),
                flags: crate::zos::object::ObjectFlags::NONE,
                identity: Some(crate::value::next_object_identity()),
                persistent_id: None,
            },
            combo: Gc::new(combo),
        }
    }
}

impl crate::zos::object::ZosObject for MethodCombinationObject {
    fn header(&self) -> &crate::zos::object::ObjectHeader {
        &self.header
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
    fn clone_box(&self) -> Box<dyn crate::zos::object::ZosObject> {
        Box::new(self.clone())
    }
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        self.combo.trace(visit);
    }
}

pub fn method_combination_shared(
    obj: &dyn crate::zos::object::ZosObject,
) -> Option<Gc<MethodCombination>> {
    obj.as_any()
        .downcast_ref::<MethodCombinationObject>()
        .map(|c| c.combo.clone())
}

/// First-class `StandardMethod` ZosObject wrapper for AMOP Family 3 & 4 protocols.
#[derive(Debug, Clone)]
pub struct MethodObject {
    pub header: crate::zos::object::ObjectHeader,
    pub method: Gc<Method>,
}

impl MethodObject {
    pub fn new(method: Gc<Method>) -> Self {
        Self {
            header: crate::zos::object::ObjectHeader {
                class: Gc::new(crate::zos::object::Class {
                    version: None,
                    shared: Default::default(),
                    metaclass: Default::default(),
                    sealed: false,
                    doc: Default::default(),
                    name: "StandardMethod".into(),
                    superclasses: Vec::new(),
                    slots: Vec::new(),
                    cpl: vec![
                        "StandardMethod".into(),
                        "StandardObject".into(),
                        "TObject".into(),
                    ],
                }),
                flags: crate::zos::object::ObjectFlags::NONE,
                identity: Some(crate::value::next_object_identity()),
                persistent_id: None,
            },
            method,
        }
    }
}

impl crate::zos::object::ZosObject for MethodObject {
    fn header(&self) -> &crate::zos::object::ObjectHeader {
        &self.header
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
    fn clone_box(&self) -> Box<dyn crate::zos::object::ZosObject> {
        Box::new(self.clone())
    }
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        self.method.trace(visit);
    }
}

pub fn method_shared(obj: &dyn crate::zos::object::ZosObject) -> Option<Gc<Method>> {
    obj.as_any()
        .downcast_ref::<MethodObject>()
        .map(|m| m.method.clone())
}

/// A generic function — dispatches to methods based on argument types.
/// Lives in a heap cell (a `GFObject` under `Value::Object`), so its
/// mutable parts are interior: a method body's environment can reach back
/// into this cell, and the collector must see through it (ADR-031).
#[derive(Debug, Clone)]
pub struct GenericFunction {
    pub name: String,
    methods: std::cell::RefCell<Vec<Gc<Method>>>,
    /// ADR-089 决定 2: layer-scoped methods, keyed by the layer's
    /// interned id. A layer registration never touches the base table
    /// above (基础 GF 隔离) — it adds one source ahead of it.
    layer_methods: std::cell::RefCell<HashMap<u32, Vec<Gc<Method>>>>,
    pub lambda_list: Vec<String>,
    /// Dispatch plans keyed by a content hash of the argument classes.
    /// Collisions are resolved by exact snapshot comparison, so the
    /// cache can never decide a result (zos-spec: 缓存命中与否不得
    /// 决定结果).
    dispatch_cache: std::cell::RefCell<HashMap<u64, Vec<CacheEntry>>>,
    /// 1-entry monomorphic fast cache keyed by exact `Gc<Class>` identity +
    /// `(layer_set, epoch)`. Avoids hashing and string CPL comparison on hot
    /// monomorphic single/multi-dispatch call sites; misses fall through to
    /// `dispatch_cache`.
    mono_cache: std::cell::RefCell<Option<MonoCacheEntry>>,
    /// ADR-089: the monotonic dispatch invalidation epoch
    /// (`gf_dispatch_epoch`). Every base or layer method registration
    /// bumps it and the fast-path key consumes it, so a stale plan can
    /// never be served after a method set change.
    epoch: Cell<u64>,
    /// The documentation attached to this definition (ADR-080). A generic
    /// function's doc is the *general contract*: the convention that
    /// holds for all of its methods. Method docs stay with their
    /// methods.
    pub doc: std::cell::RefCell<Option<crate::doc::Doc>>,
    /// Optional AMOP fast-path bitmap binding `(flags_cell, bit, baseline_count)`.
    /// Updated atomically on every method add, remove, or registration undo.
    protocol_flag: std::cell::RefCell<Option<(Rc<Cell<u32>>, u32, usize)>>,
    /// Optional custom method combination (`None` = standard combination).
    method_combination: std::cell::RefCell<Option<Gc<MethodCombination>>>,
    /// True iff any registered base or layer method uses value-dependent
    /// specializers (`Eql`, `OneOf`, or `And` containing one).
    has_value_specializers: Cell<bool>,
    /// True iff any registered base or layer method uses a `Protocol` specializer.
    has_protocol_specializers: Cell<bool>,
}

/// One cached dispatch plan. The validity check is EXACT and by value:
/// layer-set id, epoch, and the per-argument (class name, CPL contents)
/// snapshot. Never by object identity — builtin classes are minted per
/// lookup, so a pointer comparison would never hit.
#[derive(Debug, Clone)]
struct MonoCacheEntry {
    layer_set: u32,
    epoch: u64,
    classes: Vec<ClassRef>,
    plan: Rc<DispatchResult>,
}

#[derive(Debug, Clone)]
struct CacheEntry {
    layer_set: u32,
    epoch: u64,
    snapshot: Vec<(String, Vec<String>)>,
    plan: Rc<DispatchResult>,
}

/// Trace the plan's method handles. The plan is an `Rc` (a plain
/// reference-counted cache value), so it carries no `Trace` impl of its
/// own — the collector must still see through it to the method bodies.
fn trace_plan(plan: &DispatchResult, visit: &mut dyn FnMut(usize)) {
    for method in plan
        .around
        .iter()
        .chain(plan.before.iter())
        .chain(plan.primary.iter())
        .chain(plan.after.iter())
    {
        method.trace(visit);
    }
}

unsafe impl Trace for CacheEntry {
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        self.snapshot.trace(visit);
        trace_plan(&self.plan, visit);
    }
}

impl CacheEntry {
    fn snapshot(arg_classes: &[ClassRef]) -> Vec<(String, Vec<String>)> {
        arg_classes
            .iter()
            .map(|class| (class.name.clone(), class.cpl.clone()))
            .collect()
    }

    /// The validity comparison — the hot path. Allocates nothing.
    fn matches(&self, layer_set: u32, epoch: u64, arg_classes: &[ClassRef]) -> bool {
        self.layer_set == layer_set
            && self.epoch == epoch
            && self.snapshot.len() == arg_classes.len()
            && self
                .snapshot
                .iter()
                .zip(arg_classes)
                .all(|((name, cpl), class)| *name == class.name && *cpl == class.cpl)
    }
}

unsafe impl Trace for GenericFunction {
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        self.methods.trace(visit);
        for methods in self.layer_methods.borrow().values() {
            methods.trace(visit);
        }
        for entries in self.dispatch_cache.borrow().values() {
            for entry in entries {
                entry.trace(visit);
            }
        }
        if let Some(mono) = self.mono_cache.borrow().as_ref() {
            mono.classes.trace(visit);
            trace_plan(&mono.plan, visit);
        }
        self.method_combination.trace(visit);
    }
}

/// One dispatch source: the base method table or one layer's table.
#[derive(Debug)]
enum Source {
    Base,
    Layer(u32),
}

impl Source {
    fn display(&self) -> String {
        match self {
            Source::Base => String::from("the base method table"),
            Source::Layer(id) => match crate::zos::layer::layer_name(*id) {
                Some(name) => format!("layer {name}"),
                None => format!("layer #{id}"),
            },
        }
    }
}

impl Method {
    fn defining_module(&self) -> Option<String> {
        let owner = crate::special::module_forms::scope_owner(&self.body.env)?;
        let scope = owner.module_scope()?;
        scope.module.as_ref().map(|name| name.replace('.', "/"))
    }

    pub fn signature(&self) -> Vec<String> {
        self.specializers
            .iter()
            .map(Specializer::display_label)
            .collect()
    }
}

/// A module may use its own methods while it loads. If it fails, remove
/// only those exact entries, never another module's successful additions.
pub(crate) struct MethodRegistration {
    gf: Gc<GenericFunction>,
    layer: Option<u32>,
    method: Gc<Method>,
}

unsafe impl Trace for MethodRegistration {
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        self.gf.trace(visit);
        self.method.trace(visit);
    }
}

impl MethodRegistration {
    pub(crate) fn undo(self) {
        let keep = |m: &Gc<Method>| !crate::gc::ptr_eq(m, &self.method);
        if let Some(id) = self.layer {
            let mut tables = self.gf.layer_methods.borrow_mut();
            if let Some(table) = tables.get_mut(&id) {
                table.retain(keep);
                if table.is_empty() {
                    tables.remove(&id);
                }
            }
        } else {
            self.gf.methods.borrow_mut().retain(keep);
        }
        self.gf.invalidate();
    }
}

/// All language-level defmethod paths check the same table before
/// modifying either the method set or its dispatch epoch.
pub(crate) fn register_method(
    gf: Gc<GenericFunction>,
    layer: Option<u32>,
    method: Gc<Method>,
) -> Result<(), EvalError> {
    let check = |table: &[Gc<Method>]| {
        if let Some(existing) = table
            .iter()
            .find(|m| m.qualifier == method.qualifier && m.specializers == method.specializers)
        {
            let source = layer.map_or(Source::Base, Source::Layer);
            let origin = |m: &Method| m.defining_module().unwrap_or_else(|| "<script>".into());
            return Err(EvalError::invalid_form(format!(
                "ambiguous applicable methods for {}: {} ({}) in {} already defined by {}; duplicate from {}",
                gf.name,
                method.qualifier.label(),
                method.signature().join(", "),
                source.display(),
                origin(existing),
                origin(&method),
            )));
        }
        Ok(())
    };
    if let Some(id) = layer {
        if let Some(table) = gf.layer_methods.borrow().get(&id) {
            check(table)?;
        }
        gf.add_layer_method(id, method.clone());
    } else {
        check(&gf.methods.borrow())?;
        gf.add_method(method.clone());
    }
    if let Some(owner) = crate::special::module_forms::scope_owner(&method.body.env) {
        owner.record_method(MethodRegistration { gf, layer, method });
    }
    Ok(())
}

impl GenericFunction {
    pub fn new(name: String, lambda_list: Vec<String>) -> Self {
        GenericFunction {
            name,
            methods: std::cell::RefCell::new(Vec::new()),
            layer_methods: std::cell::RefCell::new(HashMap::new()),
            lambda_list,
            dispatch_cache: std::cell::RefCell::new(HashMap::new()),
            mono_cache: std::cell::RefCell::new(None),
            epoch: Cell::new(0),
            doc: std::cell::RefCell::new(None),
            protocol_flag: std::cell::RefCell::new(None),
            method_combination: std::cell::RefCell::new(None),
            has_value_specializers: Cell::new(false),
            has_protocol_specializers: Cell::new(false),
        }
    }

    pub fn method_combination(&self) -> Option<Gc<MethodCombination>> {
        self.method_combination.borrow().clone()
    }

    /// Replace this generic function's method combination, atomically bumping
    /// `gf_dispatch_epoch` and invalidating all dispatch caches.
    pub fn set_method_combination(&self, combo: Option<Gc<MethodCombination>>) {
        *self.method_combination.borrow_mut() = combo;
        self.invalidate();
    }

    pub fn has_value_specializers(&self) -> bool {
        self.has_value_specializers.get()
    }

    /// Bind this generic function to a session AMOP fast-path bitmap bit.
    pub fn bind_protocol_flag(&self, flags: Rc<Cell<u32>>, bit: u32, baseline: usize) {
        *self.protocol_flag.borrow_mut() = Some((flags, bit, baseline));
        self.sync_protocol_flag();
    }

    fn sync_protocol_flag(&self) {
        if let Some((flags, bit, baseline)) = self.protocol_flag.borrow().as_ref() {
            let customized =
                self.methods.borrow().len() > *baseline || !self.layer_methods.borrow().is_empty();
            let cur = flags.get();
            let next = if customized { cur | *bit } else { cur & !*bit };
            flags.set(next);
        }
    }

    fn sync_specializer_flags(&self) {
        let mut has_val = false;
        let mut has_proto = false;
        for m in self.methods.borrow().iter() {
            for s in &m.specializers {
                if s.is_value_dependent() {
                    has_val = true;
                }
                if s.is_protocol_dependent() {
                    has_proto = true;
                }
            }
        }
        if !has_val || !has_proto {
            for table in self.layer_methods.borrow().values() {
                for m in table {
                    for s in &m.specializers {
                        if s.is_value_dependent() {
                            has_val = true;
                        }
                        if s.is_protocol_dependent() {
                            has_proto = true;
                        }
                    }
                }
            }
        }
        self.has_value_specializers.set(has_val);
        self.has_protocol_specializers.set(has_proto);
    }

    /// Remove a method matching `(qualifier, specializers)` from the base table
    /// or a specific layer table, atomically bumping `epoch` and clearing caches.
    pub fn remove_method(
        &self,
        layer: Option<u32>,
        qualifier: MethodQualifier,
        specializers: &[Specializer],
    ) -> bool {
        let removed = if let Some(id) = layer {
            let mut tables = self.layer_methods.borrow_mut();
            if let Some(table) = tables.get_mut(&id) {
                let before = table.len();
                table.retain(|m| !(m.qualifier == qualifier && m.specializers == specializers));
                let changed = table.len() != before;
                if table.is_empty() {
                    tables.remove(&id);
                }
                changed
            } else {
                false
            }
        } else {
            let mut methods = self.methods.borrow_mut();
            let before = methods.len();
            methods.retain(|m| !(m.qualifier == qualifier && m.specializers == specializers));
            methods.len() != before
        };
        if removed {
            self.invalidate();
        }
        removed
    }

    /// Add a base method and invalidate every cached plan.
    pub fn add_method(&self, method: Gc<Method>) {
        self.methods.borrow_mut().push(method);
        self.invalidate();
    }

    /// Replace an existing base method matching `(qualifier, specializers)`
    /// or append a new one (last-wins semantics for protocol re-extension),
    /// and invalidate every cached dispatch plan.
    pub fn upsert_method(&self, method: Gc<Method>) {
        let mut methods = self.methods.borrow_mut();
        if let Some(slot) = methods
            .iter_mut()
            .find(|m| m.qualifier == method.qualifier && m.specializers == method.specializers)
        {
            *slot = method;
        } else {
            methods.push(method);
        }
        drop(methods);
        self.invalidate();
    }

    /// ADR-089 决定 2: hang a specialized method into a layer's own
    /// table for this generic function. The base method table is not
    /// modified; the dispatch epoch still advances because the *effective*
    /// method set of every call under that layer changes.
    pub fn add_layer_method(&self, layer_id: u32, method: Gc<Method>) {
        self.layer_methods
            .borrow_mut()
            .entry(layer_id)
            .or_default()
            .push(method);
        self.invalidate();
    }

    /// The layer methods registered for one layer, definition order.
    pub fn layer_methods(&self, layer_id: u32) -> Vec<Gc<Method>> {
        self.layer_methods
            .borrow()
            .get(&layer_id)
            .cloned()
            .unwrap_or_default()
    }

    /// The current dispatch epoch — the fast-path key's invalidation
    /// half (ADR-089: `(active_layer_id, gf_dispatch_epoch, class …)`).
    pub fn dispatch_epoch(&self) -> u64 {
        self.epoch.get()
    }

    fn invalidate(&self) {
        self.epoch.set(self.epoch.get() + 1);
        self.dispatch_cache.borrow_mut().clear();
        *self.mono_cache.borrow_mut() = None;
        self.sync_specializer_flags();
        self.sync_protocol_flag();
    }

    /// Snapshot of the registered methods, in definition order.
    pub fn methods(&self) -> Vec<Gc<Method>> {
        self.methods.borrow().clone()
    }

    /// Find applicable methods for the given argument types (class refs).
    /// Returns methods sorted by static lattice + CPL precedence (most specific first).
    pub fn find_applicable_methods(&self, arg_classes: &[ClassRef]) -> Vec<Gc<Method>> {
        let mut applicable: Vec<Gc<Method>> = Vec::new();
        for method in self.methods.borrow().iter() {
            if self
                .method_applies_ctx(method, arg_classes, None, None, None)
                .unwrap_or(false)
            {
                applicable.push(method.clone());
            }
        }
        self.sort_by_cpl(&mut applicable, arg_classes);
        applicable
    }

    /// Collect all applicable methods across all qualifiers in priority order
    /// (used by custom method combinations and AMOP Family 3).
    pub fn all_applicable_methods_with_context(
        &self,
        arg_classes: &[ClassRef],
        arg_values: Option<&[Value]>,
        env: Option<&Gc<crate::env::Env>>,
        layers: Option<&ActiveLayers>,
    ) -> Result<Vec<Gc<Method>>, EvalError> {
        let sources = self.dispatch_sources(layers);
        let mut out = Vec::new();
        for (_source, methods) in &sources {
            let mut applicable = Vec::new();
            for m in methods {
                if self.method_applies_ctx(m, arg_classes, arg_values, env, layers)? {
                    applicable.push(m.clone());
                }
            }
            self.sort_by_cpl(&mut applicable, arg_classes);
            out.extend(applicable);
        }
        Ok(out)
    }

    fn spec_applies(
        &self,
        specializer: &Specializer,
        arg_class: &ClassRef,
        arg_value: Option<&Value>,
        env: Option<&Gc<crate::env::Env>>,
        layers: Option<&ActiveLayers>,
    ) -> Result<bool, EvalError> {
        match specializer {
            Specializer::T => Ok(true),
            Specializer::Exact(name) => Ok(is_subclass_of_name(arg_class, name)),
            Specializer::Eql(expected) => Ok(arg_value.is_some_and(|v| v == expected)),
            Specializer::OneOf(values) => {
                Ok(arg_value.is_some_and(|v| values.iter().any(|candidate| candidate == v)))
            }
            Specializer::Protocol(proto_name) => {
                let Some(env) = env else {
                    return Ok(false);
                };
                crate::builtins::protocols::class_satisfies_protocol_name(
                    arg_class, proto_name, env, layers,
                )
            }
            Specializer::And(parts) => {
                for p in parts {
                    if !self.spec_applies(p, arg_class, arg_value, env, layers)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
        }
    }

    /// Check if a method applies to the given argument classes (and optional runtime values/env).
    fn method_applies_ctx(
        &self,
        method: &Gc<Method>,
        arg_classes: &[ClassRef],
        arg_values: Option<&[Value]>,
        env: Option<&Gc<crate::env::Env>>,
        layers: Option<&ActiveLayers>,
    ) -> Result<bool, EvalError> {
        if method.specializers.len() > arg_classes.len() {
            return Ok(false);
        }
        for (idx, (specializer, arg_class)) in method
            .specializers
            .iter()
            .zip(arg_classes.iter())
            .enumerate()
        {
            let val = arg_values.and_then(|vs| vs.get(idx));
            if !self.spec_applies(specializer, arg_class, val, env, layers)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Compare two specializers for one argument position under the static lattice:
    /// `Eql > Exact (C3 CPL) > And > Protocol > OneOf > T`.
    /// `Ordering::Less` means `a` is MORE specific than `b`.
    fn compare_spec(a: &Specializer, b: &Specializer, cpl: &[String]) -> std::cmp::Ordering {
        let ra = a.lattice_rank();
        let rb = b.lattice_rank();
        if ra != rb {
            return ra.cmp(&rb);
        }
        match (a, b) {
            (Specializer::Exact(na), Specializer::Exact(nb)) => {
                let pa = cpl.iter().position(|n| n == na);
                let pb = cpl.iter().position(|n| n == nb);
                match (pa, pb) {
                    (Some(ia), Some(ib)) => ia.cmp(&ib),
                    (Some(_), None) => std::cmp::Ordering::Less,
                    (None, Some(_)) => std::cmp::Ordering::Greater,
                    (None, None) => std::cmp::Ordering::Equal,
                }
            }
            (Specializer::And(pa), Specializer::And(pb)) => {
                // If one intersection is a strict superset of the other, the superset is more specific.
                let a_has_all_b = pb.iter().all(|s| pa.contains(s));
                let b_has_all_a = pa.iter().all(|s| pb.contains(s));
                match (a_has_all_b, b_has_all_a) {
                    (true, false) => std::cmp::Ordering::Less,
                    (false, true) => std::cmp::Ordering::Greater,
                    _ => std::cmp::Ordering::Equal,
                }
            }
            (Specializer::OneOf(va), Specializer::OneOf(vb)) => {
                let a_sub_b = va.iter().all(|v| vb.contains(v));
                let b_sub_a = vb.iter().all(|v| va.contains(v));
                match (a_sub_b, b_sub_a) {
                    (true, false) => std::cmp::Ordering::Less,
                    (false, true) => std::cmp::Ordering::Greater,
                    _ => std::cmp::Ordering::Equal,
                }
            }
            _ => std::cmp::Ordering::Equal,
        }
    }

    /// Compare two methods by static lattice + CPL precedence for multi-dispatch ordering.
    /// Lower = more specific.
    fn cpl_compare(
        &self,
        a: &Gc<Method>,
        b: &Gc<Method>,
        arg_classes: &[ClassRef],
    ) -> std::cmp::Ordering {
        let max_args = a
            .specializers
            .len()
            .max(b.specializers.len())
            .min(arg_classes.len());
        for i in 0..max_args {
            let a_spec = a.specializers.get(i).unwrap_or(&Specializer::T);
            let b_spec = b.specializers.get(i).unwrap_or(&Specializer::T);
            let arg_cpl: &[String] = arg_classes.get(i).map(|c| c.cpl.as_slice()).unwrap_or(&[]);
            let ord = Self::compare_spec(a_spec, b_spec, arg_cpl);
            if ord != std::cmp::Ordering::Equal {
                return ord;
            }
        }
        std::cmp::Ordering::Equal
    }

    fn sort_by_cpl(&self, methods: &mut [Gc<Method>], arg_classes: &[ClassRef]) {
        methods.sort_by(|a, b| self.cpl_compare(a, b, arg_classes));
    }

    fn class_cpl_hash(class: &ClassRef) -> u64 {
        let mut h = class.cpl.len() as u64;
        for name in &class.cpl {
            h = h.wrapping_mul(33).wrapping_add(simple_hash(name));
        }
        h
    }

    fn dispatch_hash(arg_classes: &[ClassRef], layer_set: u32, epoch: u64) -> u64 {
        let mut h = 0xcbf2_9ce4_8422_2325u64;
        for word in [layer_set as u64, epoch, arg_classes.len() as u64] {
            h = h.wrapping_mul(0x100_0000_01b3).wrapping_add(word);
        }
        for class in arg_classes {
            h = h
                .wrapping_mul(0x100_0000_01b3)
                .wrapping_add(Self::class_cpl_hash(class));
        }
        h
    }

    fn dispatch_sources(&self, layers: Option<&ActiveLayers>) -> Vec<(Source, Vec<Gc<Method>>)> {
        let mut sources = Vec::new();
        if let Some(layers) = layers {
            let table = self.layer_methods.borrow();
            for id in &layers.order {
                if let Some(methods) = table.get(id) {
                    sources.push((Source::Layer(*id), methods.clone()));
                }
            }
        }
        sources.push((Source::Base, self.methods.borrow().clone()));
        sources
    }

    fn plan_group<T>(
        &self,
        sources: &[(Source, Vec<Gc<Method>>)],
        arg_classes: &[ClassRef],
        arg_values: Option<&[Value]>,
        env: Option<&Gc<crate::env::Env>>,
        layers: Option<&ActiveLayers>,
        qualifier: &MethodQualifier,
        select: impl Fn(&Source, Gc<Method>) -> T,
    ) -> Result<Vec<T>, EvalError> {
        let mut group = Vec::new();
        for (source, methods) in sources {
            let mut applicable: Vec<Gc<Method>> = Vec::new();
            for m in methods {
                if &m.qualifier == qualifier
                    && self.method_applies_ctx(m, arg_classes, arg_values, env, layers)?
                {
                    applicable.push(m.clone());
                }
            }
            self.sort_by_cpl(&mut applicable, arg_classes);
            for pair in applicable.windows(2) {
                if self.cpl_compare(&pair[0], &pair[1], arg_classes) == std::cmp::Ordering::Equal {
                    return Err(EvalError::custom(format!(
                        "ambiguous applicable methods for {}: two {} methods have equally specific or incomparable specializers and cannot be ordered without registration sequence (in {})",
                        self.name,
                        qualifier.label(),
                        source.display()
                    )));
                }
            }
            for method in applicable {
                group.push(select(source, method));
            }
        }
        Ok(group)
    }

    fn plan_groups(
        &self,
        sources: &[(Source, Vec<Gc<Method>>)],
        arg_classes: &[ClassRef],
        arg_values: Option<&[Value]>,
        env: Option<&Gc<crate::env::Env>>,
        layers: Option<&ActiveLayers>,
    ) -> Result<DispatchResult, EvalError> {
        let around = self.plan_group(
            sources,
            arg_classes,
            arg_values,
            env,
            layers,
            &MethodQualifier::Around,
            |_, m| m,
        )?;
        let before = self.plan_group(
            sources,
            arg_classes,
            arg_values,
            env,
            layers,
            &MethodQualifier::Before,
            |_, m| m,
        )?;
        let primary = self.plan_group(
            sources,
            arg_classes,
            arg_values,
            env,
            layers,
            &MethodQualifier::Primary,
            |_, m| m,
        )?;
        let after = self.plan_group(
            sources,
            arg_classes,
            arg_values,
            env,
            layers,
            &MethodQualifier::After,
            |_, m| m,
        )?;
        let primary_uses_next = primary.first().is_none_or(|m| match &m.body.compiled {
            Some(closure) => closure
                .module
                .slots
                .iter()
                .any(|slot| slot.name == "*next-method*" || slot.name == "*has-next-method*"),
            None => true,
        });
        let uses_cnm_args = around
            .iter()
            .chain(primary.iter())
            .any(|m| method_uses_cnm_with_args(&m.body));
        Ok(DispatchResult {
            around,
            before,
            primary,
            after,
            primary_uses_next,
            uses_cnm_args,
        })
    }

    /// Dispatch with class-only context (backward-compatible fast path).
    pub fn dispatch(
        &self,
        arg_classes: &[ClassRef],
        layers: Option<&ActiveLayers>,
    ) -> Result<Rc<DispatchResult>, EvalError> {
        self.dispatch_with_context(arg_classes, None, None, layers)
    }

    /// Dispatch with full argument values and session env (for `Eql`, `OneOf`, `Protocol`).
    pub fn dispatch_with_context(
        &self,
        arg_classes: &[ClassRef],
        arg_values: Option<&[Value]>,
        env: Option<&Gc<crate::env::Env>>,
        layers: Option<&ActiveLayers>,
    ) -> Result<Rc<DispatchResult>, EvalError> {
        let can_cache = !self.has_value_specializers.get() && !self.has_protocol_specializers.get();
        if !can_cache {
            let sources = self.dispatch_sources(layers);
            return Ok(Rc::new(self.plan_groups(
                &sources,
                arg_classes,
                arg_values,
                env,
                layers,
            )?));
        }

        let layer_set = layers.map_or(0, |layers| layers.id);
        let epoch = self.epoch.get();

        // Monomorphic fast path: 3 integer/pointer comparisons, zero hashing.
        {
            let mono = self.mono_cache.borrow();
            if let Some(entry) = mono.as_ref() {
                if entry.layer_set == layer_set
                    && entry.epoch == epoch
                    && entry.classes.len() == arg_classes.len()
                    && entry
                        .classes
                        .iter()
                        .zip(arg_classes.iter())
                        .all(|(a, b)| crate::gc::ptr_eq(a, b))
                {
                    return Ok(Rc::clone(&entry.plan));
                }
            }
        }

        let hash = Self::dispatch_hash(arg_classes, layer_set, epoch);

        {
            let cache = self.dispatch_cache.borrow();
            if let Some(entries) = cache.get(&hash) {
                for entry in entries {
                    if entry.matches(layer_set, epoch, arg_classes) {
                        let plan = Rc::clone(&entry.plan);
                        drop(cache);
                        *self.mono_cache.borrow_mut() = Some(MonoCacheEntry {
                            layer_set,
                            epoch,
                            classes: arg_classes.to_vec(),
                            plan: Rc::clone(&plan),
                        });
                        return Ok(plan);
                    }
                }
            }
        }

        let sources = self.dispatch_sources(layers);
        let result = Rc::new(self.plan_groups(&sources, arg_classes, arg_values, env, layers)?);
        self.dispatch_cache
            .borrow_mut()
            .entry(hash)
            .or_default()
            .push(CacheEntry {
                layer_set,
                epoch,
                snapshot: CacheEntry::snapshot(arg_classes),
                plan: Rc::clone(&result),
            });
        *self.mono_cache.borrow_mut() = Some(MonoCacheEntry {
            layer_set,
            epoch,
            classes: arg_classes.to_vec(),
            plan: Rc::clone(&result),
        });
        Ok(result)
    }

    /// ADR-089 决定 2 可观测性: the read-only dispatch explanation.
    /// Runs the same source/applicability/ordering computation as
    /// `dispatch` but executes no method body.
    pub fn explain(
        &self,
        arg_classes: &[ClassRef],
        layers: Option<&ActiveLayers>,
    ) -> Result<Value, EvalError> {
        self.explain_with_context(arg_classes, None, None, layers)
    }

    pub fn explain_with_context(
        &self,
        arg_classes: &[ClassRef],
        arg_values: Option<&[Value]>,
        env: Option<&Gc<crate::env::Env>>,
        layers: Option<&ActiveLayers>,
    ) -> Result<Value, EvalError> {
        let sources = self.dispatch_sources(layers);
        let mut map = im::HashMap::new();
        map.insert(
            Value::Keyword("gf".into()),
            Value::String((self.name.clone()).into()),
        );
        let layer_names: Vec<Value> = sources
            .iter()
            .filter_map(|(source, _)| match source {
                Source::Layer(id) => Some(Value::String(
                    (crate::zos::layer::layer_name(*id).unwrap_or_else(|| format!("layer#{id}")))
                        .into(),
                )),
                Source::Base => None,
            })
            .collect();
        map.insert(
            Value::Keyword("layers".into()),
            Value::Vector(std::sync::Arc::new(layer_names.into())),
        );
        let combo_name = self
            .method_combination()
            .map(|c| c.name.clone())
            .unwrap_or_else(|| "standard".to_string());
        map.insert(
            Value::Keyword("method-combination".into()),
            Value::String(combo_name.into()),
        );
        let mut qualifiers = vec![
            MethodQualifier::Around,
            MethodQualifier::Before,
            MethodQualifier::Primary,
            MethodQualifier::After,
        ];
        let mut custom_names: std::collections::BTreeSet<String> =
            std::collections::BTreeSet::new();
        for (_, methods) in &sources {
            for m in methods {
                if let MethodQualifier::Custom(name) = &m.qualifier {
                    custom_names.insert(name.clone());
                }
            }
        }
        for name in custom_names {
            qualifiers.push(MethodQualifier::Custom(name));
        }
        for qualifier in qualifiers {
            let entries = self.plan_group(
                &sources,
                arg_classes,
                arg_values,
                env,
                layers,
                &qualifier,
                |source, method| {
                    let mut entry = im::HashMap::new();
                    entry.insert(
                        Value::Keyword("source".into()),
                        Value::String(source.display().into()),
                    );
                    if let Some(name) = method.defining_module() {
                        entry.insert(Value::Keyword("module".into()), Value::String(name.into()));
                    }
                    let specs = method
                        .signature()
                        .into_iter()
                        .map(|s| Value::String(s.into()))
                        .collect();
                    entry.insert(
                        Value::Keyword("specializers".into()),
                        Value::Vector(std::sync::Arc::new(specs)),
                    );
                    Value::Map(std::sync::Arc::new(entry))
                },
            )?;
            map.insert(
                Value::Keyword(qualifier.label().into()),
                Value::Vector(std::sync::Arc::new(entries.into())),
            );
        }
        Ok(Value::Map(std::sync::Arc::new(map)))
    }
}

/// Detect whether a compiled method body invokes `*next-method*` with replacement
/// arguments (`> 0` args) or references `*has-next-method*`.
/// Zero-arg `(call-next-method)` compiles to `Global("*next-method*")` immediately
/// followed by `Call(0)` or `TailCall(0)`, keeping it on the in-frame VM
/// `core--combine-methods` path for algebraic effect (`perform`/`resume`) continuity.
fn method_uses_cnm_with_args(func: &crate::value::Function) -> bool {
    let Some(closure) = &func.compiled else {
        return false;
    };
    let next_slot = closure
        .module
        .slots
        .iter()
        .position(|s| s.name == "*next-method*");
    let Some(next_slot_idx) = next_slot else {
        return false;
    };
    let Some(code_fn) = closure.module.functions.get(closure.fn_index) else {
        return false;
    };
    let code = &code_fn.code;
    for i in 0..code.len() {
        let loads_next = matches!(
            code[i],
            crate::vm::Instruction::Global(idx) | crate::vm::Instruction::GlobalCall(idx)
                if (idx as usize) == next_slot_idx
        );
        if loads_next {
            let immediate_zero_call = matches!(
                code.get(i + 1),
                Some(
                    crate::vm::Instruction::Call(0)
                        | crate::vm::Instruction::TailCall(0)
                        | crate::vm::Instruction::Call(1)
                        | crate::vm::Instruction::TailCall(1)
                )
            );
            if !immediate_zero_call {
                return true;
            }
        }
    }
    false
}

/// The result of dispatching a generic function.
#[derive(Debug, Clone)]
pub struct DispatchResult {
    pub around: Vec<Gc<Method>>,
    pub before: Vec<Gc<Method>>,
    pub primary: Vec<Gc<Method>>,
    pub after: Vec<Gc<Method>>,
    /// Conservative check: true if the most specific primary method (or its
    /// module) references `*next-method*` or `*has-next-method*`.
    pub primary_uses_next: bool,
    /// True if any compiled `:around` or `:primary` method passes replacement
    /// arguments to `call-next-method`, routing through CLHS-validated native dispatch.
    pub uses_cnm_args: bool,
}

/// Simple hash function for cache keys.
fn simple_hash(s: &str) -> u64 {
    let mut h: u64 = 5381;
    for b in s.bytes() {
        h = h.wrapping_mul(33).wrapping_add(b as u64);
    }
    h
}

// ── Runtime object form ────────────────────────────────────────────

/// A ZosObject wrapper for GenericFunction so it can be stored as
/// Value::Object. All downcasts to this type live in `zos::apply` —
/// the eval loop and builtins go through that protocol instead.
#[derive(Debug, Clone)]
pub struct GFObject {
    pub header: crate::zos::object::ObjectHeader,
    pub gf: Gc<GenericFunction>,
}

impl GFObject {
    pub fn new(gf: GenericFunction) -> Self {
        GFObject {
            header: crate::zos::object::ObjectHeader {
                class: Gc::new(crate::zos::object::Class {
                    version: None,
                    shared: Default::default(),
                    metaclass: Default::default(),
                    sealed: false,
                    doc: Default::default(),
                    name: "StandardGenericFunction".into(),
                    superclasses: Vec::new(),
                    slots: Vec::new(),
                    cpl: vec![
                        "StandardGenericFunction".into(),
                        "GenericFunction".into(),
                        "StandardObject".into(),
                        "TObject".into(),
                    ],
                }),
                flags: crate::zos::object::ObjectFlags::MUTABLE,
                identity: Some(crate::value::next_object_identity()),
                persistent_id: None,
            },
            gf: Gc::new(gf),
        }
    }
}

impl crate::zos::object::ZosObject for GFObject {
    fn header(&self) -> &crate::zos::object::ObjectHeader {
        &self.header
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
    fn clone_box(&self) -> Box<dyn crate::zos::object::ZosObject> {
        Box::new(self.clone())
    }
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        self.gf.trace(visit);
    }
}

/// ADR-087: resolve a `defmethod` target in the function namespace.
pub fn resolve_method_target(
    env: &crate::gc::Gc<crate::env::Env>,
    name: &str,
) -> Result<Gc<GenericFunction>, EvalError> {
    let value = match env.get_fn_checked(name)? {
        Some(value) => value,
        None => {
            if let Some(value) = env.get_checked(name)? {
                return Err(EvalError::not_a_generic_function(name, value.value_type()));
            }
            return Err(EvalError::generic_function_not_found(name));
        }
    };
    let Value::Object(object) = &value else {
        return Err(EvalError::not_a_generic_function(name, value.value_type()));
    };
    let gf = gf_shared(object.inner())
        .ok_or_else(|| EvalError::not_a_generic_function(name, "object"))?;
    Ok(gf)
}

/// Shared handle to the generic-function cell, if `obj` is a GF.
pub fn gf_shared(obj: &dyn crate::zos::object::ZosObject) -> Option<Gc<GenericFunction>> {
    obj.as_any()
        .downcast_ref::<GFObject>()
        .map(|g| g.gf.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::zos::object::Class;

    #[test]
    fn test_multi_dispatch_3_args() {
        let t_obj = Gc::new(Class {
            version: None,
            name: "TObject".into(),
            superclasses: vec![],
            slots: vec![],
            cpl: vec!["TObject".into()],
            doc: Default::default(),
            shared: Default::default(),
            metaclass: Default::default(),
            sealed: false,
        });
        let int_cls = Gc::new(Class {
            version: None,
            name: "Integer".into(),
            superclasses: vec![t_obj.clone()],
            slots: vec![],
            cpl: vec!["Integer".into(), "TObject".into()],
            doc: Default::default(),
            shared: Default::default(),
            metaclass: Default::default(),
            sealed: false,
        });
        let str_cls = Gc::new(Class {
            version: None,
            name: "String".into(),
            superclasses: vec![t_obj.clone()],
            slots: vec![],
            cpl: vec!["String".into(), "TObject".into()],
            doc: Default::default(),
            shared: Default::default(),
            metaclass: Default::default(),
            sealed: false,
        });

        let gf = GenericFunction::new("render-3d".into(), vec!["x".into(), "y".into(), "z".into()]);

        let m1 = Gc::new(Method {
            specializers: vec![
                Specializer::Exact("Integer".into()),
                Specializer::Exact("Integer".into()),
                Specializer::Exact("Integer".into()),
            ],
            qualifier: MethodQualifier::Primary,
            body: Gc::new(crate::value::Function {
                params: im::vector!["x".into(), "y".into(), "z".into()],
                rest_param: None,
                body: crate::sexp::Sexp::Nil,
                env: Gc::new(crate::env::Env::new(None)),
                compiled: None,
                doc: Default::default(),
                definition_site: Default::default(),
            }),
            doc: Default::default(),
        });

        gf.add_method(m1.clone());

        let res = gf
            .dispatch(&[int_cls.clone(), int_cls.clone(), int_cls.clone()], None)
            .expect("single applicable method");
        assert_eq!(res.primary.len(), 1);

        // Differs at 3rd arg: String instead of Integer -> no match
        let res2 = gf
            .dispatch(&[int_cls.clone(), int_cls.clone(), str_cls.clone()], None)
            .expect("empty dispatch is not an error");
        assert_eq!(res2.primary.len(), 0);
    }
}

use crate::error::EvalError;
use crate::gc::{Gc, Trace};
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
pub const AMOP_SLOT_VALUE_USING_CLASS: u32 = 1 << 0;
pub const AMOP_SET_SLOT_VALUE_USING_CLASS: u32 = 1 << 1;
pub const AMOP_SLOT_BOUND_USING_CLASS: u32 = 1 << 2;
pub const AMOP_SLOT_UNBOUND: u32 = 1 << 3;
pub const AMOP_SLOT_MISSING: u32 = 1 << 4;
pub const AMOP_ALLOCATE_INSTANCE: u32 = 1 << 5;
pub const AMOP_INITIALIZE_INSTANCE: u32 = 1 << 6;
pub const AMOP_SHARED_INITIALIZE: u32 = 1 << 7;

pub const AMOP_SLOT_READ_MASK: u32 =
    AMOP_SLOT_VALUE_USING_CLASS | AMOP_SLOT_UNBOUND | AMOP_SLOT_MISSING;
pub const AMOP_SLOT_WRITE_MASK: u32 = AMOP_SET_SLOT_VALUE_USING_CLASS | AMOP_SLOT_MISSING;
pub const AMOP_INSTANCE_INIT_MASK: u32 =
    AMOP_ALLOCATE_INSTANCE | AMOP_INITIALIZE_INSTANCE | AMOP_SHARED_INITIALIZE;

/// The qualifier of a method in a generic function.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MethodQualifier {
    Primary,
    Before,
    After,
    Around,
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
        self.body.trace(visit);
    }
}

/// Type specializer — specifies which argument types match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Specializer {
    /// Accept any type
    T,
    /// Accept only this exact class (by name)
    Exact(String),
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

    fn signature(&self) -> Vec<String> {
        self.specializers
            .iter()
            .map(|s| match s {
                Specializer::T => String::from("t"),
                Specializer::Exact(name) => name.clone(),
            })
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

impl MethodQualifier {
    fn label(self) -> &'static str {
        match self {
            Self::Primary => "primary",
            Self::Before => "before",
            Self::After => "after",
            Self::Around => "around",
        }
    }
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
        }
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
        self.sync_protocol_flag();
    }

    /// Snapshot of the registered methods, in definition order.
    pub fn methods(&self) -> Vec<Gc<Method>> {
        self.methods.borrow().clone()
    }

    /// Find applicable methods for the given argument types (class refs).
    /// Returns methods sorted by CPL precedence (most specific first).
    pub fn find_applicable_methods(&self, arg_classes: &[ClassRef]) -> Vec<Gc<Method>> {
        let mut applicable: Vec<Gc<Method>> = Vec::new();
        for method in self.methods.borrow().iter() {
            if self.method_applies(method, arg_classes) {
                applicable.push(method.clone());
            }
        }
        self.sort_by_cpl(&mut applicable, arg_classes);
        applicable
    }

    /// Check if a method applies to the given argument classes.
    fn method_applies(&self, method: &Gc<Method>, arg_classes: &[ClassRef]) -> bool {
        if method.specializers.len() > arg_classes.len() {
            return false;
        }
        for (specializer, arg_class) in method.specializers.iter().zip(arg_classes.iter()) {
            match specializer {
                Specializer::T => continue,
                Specializer::Exact(name) => {
                    if !is_subclass_of_name(arg_class, name) {
                        return false;
                    }
                }
            }
        }
        true
    }

    /// Compare two methods by CPL precedence for multi-dispatch ordering.
    /// For each argument position, compare the position of the specializer
    /// in the argument's CPL. Lower position = more specific.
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
            let a_spec = a.specializers.get(i);
            let b_spec = b.specializers.get(i);
            let arg_cpl = &arg_classes
                .get(i)
                .map(|c| &c.cpl)
                .cloned()
                .unwrap_or_default();

            let a_pos = a_spec.and_then(|s| self.spec_pos_in_cpl(s, arg_cpl));
            let b_pos = b_spec.and_then(|s| self.spec_pos_in_cpl(s, arg_cpl));

            match (a_pos, b_pos) {
                (Some(ap), Some(bp)) if ap != bp => return ap.cmp(&bp),
                (Some(_), None) => return std::cmp::Ordering::Less,
                (None, Some(_)) => return std::cmp::Ordering::Greater,
                _ => continue,
            }
        }
        std::cmp::Ordering::Equal
    }

    fn spec_pos_in_cpl(&self, spec: &Specializer, cpl: &[String]) -> Option<usize> {
        match spec {
            Specializer::T => Some(usize::MAX),
            Specializer::Exact(name) => cpl.iter().position(|n| n == name),
        }
    }

    fn sort_by_cpl(&self, methods: &mut [Gc<Method>], arg_classes: &[ClassRef]) {
        methods.sort_by(|a, b| self.cpl_compare(a, b, arg_classes));
    }

    /// Per-argument content hash: class name plus the full CPL contents —
    /// the same inputs the former key vector hashed, folded into one
    /// `u64` so the hot path never allocates a key. Dispatch semantics
    /// are a pure function of each argument's CPL: applicability
    /// (`is_subclass_of_name`) and specificity ordering
    /// (`spec_pos_in_cpl`) both read only the precedence list. Deriving
    /// validity from CPL CONTENTS (not just the name) is what keeps a
    /// redefined class from being served another revision's cached
    /// methods (zos-spec 泛型函数: 缓存命中与否不得决定结果); the
    /// exact comparison is the entry snapshot, so the hash only narrows
    /// the bucket and can never decide a result.
    fn class_cpl_hash(class: &ClassRef) -> u64 {
        // cpl[0] is the class itself; the fold mixes in every ancestor
        // name plus the list length (separates [A] from [A, A'] prefixes).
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

    /// The dispatch sources in priority order: every active layer that
    /// has methods for this GF (its inherited supers already expanded
    /// into the order), then the base method table. A layer registration
    /// never merges into the base table — the base is the LAST source,
    /// reachable behind the layer through `call-next-method` (基础 GF
    /// 隔离).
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

    /// One qualifier group of the effective method set: for every source
    /// in priority order, take its applicable methods CPL-ordered within
    /// that source. Two equally specific methods INSIDE one source have
    /// no ordering authority but the registration sequence — rejected
    /// (zos-spec: 不能让方法注册顺序决定结果). Across sources the
    /// earlier (higher-priority) source wins outright: that is the layer
    /// override, and the overridden source stays reachable behind it
    /// through `call-next-method` (向后优先).
    ///
    /// Project each selected method into either the executable plan or a
    /// read-only explanation. Normal dispatch never formats diagnostics.
    fn plan_group<T>(
        &self,
        sources: &[(Source, Vec<Gc<Method>>)],
        arg_classes: &[ClassRef],
        qualifier: MethodQualifier,
        select: impl Fn(&Source, Gc<Method>) -> T,
    ) -> Result<Vec<T>, EvalError> {
        let mut group = Vec::new();
        for (source, methods) in sources {
            let mut applicable: Vec<Gc<Method>> = methods
                .iter()
                .filter(|m| m.qualifier == qualifier && self.method_applies(m, arg_classes))
                .cloned()
                .collect();
            self.sort_by_cpl(&mut applicable, arg_classes);
            for pair in applicable.windows(2) {
                if self.cpl_compare(&pair[0], &pair[1], arg_classes) == std::cmp::Ordering::Equal {
                    return Err(EvalError::custom(format!(
                        "ambiguous applicable methods for {}: two {} methods have identical specializers and cannot be ordered without registration sequence (in {})",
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
    ) -> Result<DispatchResult, EvalError> {
        let methods = |qualifier| self.plan_group(sources, arg_classes, qualifier, |_, m| m);
        let around = methods(MethodQualifier::Around)?;
        let before = methods(MethodQualifier::Before)?;
        let primary = methods(MethodQualifier::Primary)?;
        let after = methods(MethodQualifier::After)?;
        let primary_uses_next = primary.first().is_none_or(|m| match &m.body.compiled {
            Some(closure) => closure
                .module
                .slots
                .iter()
                .any(|slot| slot.name == "*next-method*"),
            None => true,
        });
        Ok(DispatchResult {
            around,
            before,
            primary,
            after,
            primary_uses_next,
        })
    }

    /// Dispatch: compute the effective method set under the active
    /// layer snapshot and return the plan by qualifier.
    ///
    /// The layer-free path (`layers` empty) costs one zero comparison
    /// upstream and, on a warm cache, one content-hash computation plus
    /// one exact snapshot comparison — no allocation, no layer frames,
    /// no interning: the plan returns as an `Rc` (a reference-count
    /// clone, not a method-list copy).
    pub fn dispatch(
        &self,
        arg_classes: &[ClassRef],
        layers: Option<&ActiveLayers>,
    ) -> Result<Rc<DispatchResult>, EvalError> {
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

        // Separate lookup from insert to avoid a borrow conflict. A
        // hash collision falls through to a re-plan, and the exact
        // `matches` comparison decides validity — the hash can never
        // decide a result.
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
        let result = Rc::new(self.plan_groups(&sources, arg_classes)?);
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
        for qualifier in [
            MethodQualifier::Around,
            MethodQualifier::Before,
            MethodQualifier::Primary,
            MethodQualifier::After,
        ] {
            let entries = self.plan_group(&sources, arg_classes, qualifier, |source, method| {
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
            })?;
            map.insert(
                Value::Keyword(qualifier.label().into()),
                Value::Vector(std::sync::Arc::new(entries.into())),
            );
        }
        Ok(Value::Map(std::sync::Arc::new(map)))
    }
}

/// The result of dispatching a generic function.
#[derive(Debug, Clone)]
pub struct DispatchResult {
    pub around: Vec<Gc<Method>>,
    pub before: Vec<Gc<Method>>,
    pub primary: Vec<Gc<Method>>,
    pub after: Vec<Gc<Method>>,
    /// Conservative check: true if the most specific primary method (or its
    /// module) references `*next-method*`. When false and no qualifiers apply,
    /// `vm_method` invokes `primary[0]` directly with zero Env/terminal alloc.
    pub primary_uses_next: bool,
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
                    name: "GenericFunction".into(),
                    superclasses: Vec::new(),
                    slots: Vec::new(),
                    cpl: vec!["GenericFunction".into()],
                }),
                flags: crate::zos::object::ObjectFlags::MUTABLE,
                // ADR-087 决定 3: a generic function is an object with
                // its own identity — `identity: None` made every
                // generic function collide with every other one.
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
/// The one remaining downcast site is the `apply` protocol in `zos::apply`;
/// this helper is the supported access path for reflection builtins.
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

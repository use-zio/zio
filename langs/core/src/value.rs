use num_traits::{ToPrimitive, Zero};
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

// ADR-076/077: espidf (riscv32imc) has no AtomicU64 in std.
#[cfg(target_os = "espidf")]
use portable_atomic::AtomicU64;
#[cfg(not(target_os = "espidf"))]
use std::sync::atomic::AtomicU64;

use crate::context::EvalEngine;
use crate::env::Env;
use crate::error::EvalError;
use crate::gc::{Gc, Trace};
use crate::intern::{ListPair, Sym, ZStr};
use crate::sexp::Sexp;
use im::{HashMap, HashSet, Vector};
use num_rational::Ratio;

/// User-defined function.
#[derive(Debug, Clone)]
pub struct Function {
    pub params: Vector<String>,
    pub rest_param: Option<String>,
    pub body: Sexp,
    pub env: Gc<Env>,
    /// Present only for instruction-runtime functions. `body` is never evaluated.
    pub compiled: Option<Arc<crate::bytecode::Closure>>,
    /// The documentation attached to this definition (ADR-080). The doc
    /// belongs to the *value*, not to the name: aliases share one
    /// payload, and a redefinition starts a fresh one. Interior
    /// mutability so `(set-documentation x doc)` can write it; the
    /// payload itself is a heap record (`Arc<String>`), never inline in
    /// `sizeof(Value)`.
    pub doc: std::cell::RefCell<Option<crate::doc::Doc>>,
    /// The source span of the DEFINITION SITE this value was created
    /// at (ADR-047/ADR-080). The query face needs it to locate the
    /// definition in the source text: a macro-expanded definition
    /// (`defun` → `(def (function name) …)`) has no span of its own —
    /// the expansion is built from quoted data — so the definition site
    /// is the only anchor back to the source.
    ///
    /// `None` for a value with no source-backed definition site (a
    /// native, a value built at runtime). Interior mutability so the
    /// definition site can be filled in after the value is built.
    pub definition_site: std::cell::RefCell<Option<crate::span::Span>>,
}

/// Static metadata bound to a native function at its registration site
/// (query service, ZIO-004). Carried by `NativeFn` identity, never by
/// name lookup: an unannotated native stays explicitly unknown and never
/// borrows a same-name binding's data. The doc text follows
/// `docs/libdoc-convention.md` (`(name args) — summary` first line).
#[derive(Debug)]
pub struct NativeMetadata {
    /// Fixed parameter names, in call order. `[]` is a zero-arity native
    /// that is *known* to take no fixed arguments.
    pub params: &'static [&'static str],
    /// Rest parameter name, if the native takes a trailing rest.
    pub rest: Option<&'static str>,
    /// Human-readable documentation text.
    pub doc: &'static str,
    /// Static category tag naming the registration domain (e.g.
    /// `"numeric"`, `"predicates"`, `"query"`). The empty string means the
    /// registration site declared no category and query output omits the
    /// field — it is an organization aid, never a capability claim.
    pub category: &'static str,
}

/// Native (Rust-implemented) function.
/// The closure receives the args as a borrowed slice of the caller's
/// operand region and a reference to the eval engine, which is needed by
/// higher-order native functions like map/filter/reduce. A native that
/// must retain an argument beyond the call clones it explicitly — the
/// cost lands on the native that needs ownership, never on every caller
/// (ADR-038).
///
/// The closure is opaque to the heap: any language value it captures is an
/// explicit root (ADR-031) and lives as long as the native does.
/// Compact dispatch tag on `NativeFn` derived once at registration time
/// from `(name, metadata.category)` so the VM call site dispatches core
/// control primitives and pure leaf natives without string comparisons or
/// unnecessary host-callback barrier transitions.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum NativeKind {
    /// General native that may re-enter Zio or capture continuations.
    Normal,
    /// Leaf native guaranteed never to re-enter Zio or capture continuations
    /// (numeric, predicates, strings, types, buffer, symbols).
    Pure,
    /// Core Lisp-2 `call` primitive (`collections`).
    Call,
    /// Core Lisp-2 `apply` primitive (`collections`).
    Apply,
    /// Core `perform` primitive (`effects`).
    Perform,
    /// Core `with-handler` primitive (`effects`).
    WithHandler,
    /// Pure integer fast-path arithmetic & comparison primitives (`numeric`).
    Add,
    Sub,
    Mul,
    Div,
    Lt,
    Le,
    Gt,
    Ge,
    NumEq,
    OnePlus,
    /// ZOS `(slot-value instance slot)` with zero-barrier up-to-date fast path.
    SlotValue,
    /// Collection `(get coll key [default])` with inline vector/JIT fast path.
    Get,
    /// Collection `(count coll)` with inline fast path.
    Count,
}

impl NativeKind {
    fn from_registration(name: &str, category: &str) -> Self {
        match (category, name) {
            ("collections", "call") => Self::Call,
            ("collections", "apply") => Self::Apply,
            ("effects", "perform") => Self::Perform,
            ("effects", "with-handler") => Self::WithHandler,
            ("numeric", "+") => Self::Add,
            ("numeric", "-") => Self::Sub,
            ("numeric", "*") => Self::Mul,
            ("numeric", "/") => Self::Div,
            ("numeric", "<") => Self::Lt,
            ("numeric", "<=") => Self::Le,
            ("numeric", ">") => Self::Gt,
            ("numeric", ">=") => Self::Ge,
            ("numeric", "=") => Self::NumEq,
            ("numeric", "1+") => Self::OnePlus,
            ("zos-access", "slot-value") => Self::SlotValue,
            ("collections", "get") => Self::Get,
            ("collections", "count") => Self::Count,
            ("numeric" | "predicates" | "strings" | "types" | "buffer" | "symbols", _) => {
                Self::Pure
            }
            (
                "collections",
                "nth" | "first" | "rest" | "length" | "vector-conj" | "conj" | "cons" | "list"
                | "list*" | "vector" | "vec" | "empty?" | "assoc" | "dissoc" | "contains?" | "keys"
                | "vals" | "hash-map" | "set" | "concat" | "reverse" | "range" | "subvec" | "car"
                | "cdr" | "last" | "append" | "nthrest" | "second" | "third" | "disj" | "union"
                | "intersection" | "difference" | "subset?" | "superset?",
            ) => Self::Pure,
            _ => Self::Normal,
        }
    }
}

#[derive(Clone)]
pub struct NativeFn {
    id: usize,
    name: String,
    func: Arc<dyn Fn(&[Value], &dyn EvalEngine) -> Result<Value, EvalError>>,
    /// Registration-site metadata; absent means "unknown", never a
    /// zero-arity claim. Cloned/copied with the `NativeFn` itself.
    metadata: Option<&'static NativeMetadata>,
    kind: NativeKind,
}

impl std::fmt::Debug for NativeFn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativeFn")
            .field("id", &self.id)
            .field("name", &self.name)
            .finish()
    }
}

static NATIVE_ID_COUNTER: AtomicUsize = AtomicUsize::new(1);

impl NativeFn {
    pub fn new(
        name: impl Into<String>,
        f: impl Fn(&[Value], &dyn EvalEngine) -> Result<Value, EvalError> + 'static,
    ) -> Self {
        let id = NATIVE_ID_COUNTER.fetch_add(1, Ordering::Relaxed);
        NativeFn {
            id,
            name: name.into(),
            func: Arc::new(f),
            metadata: None,
            kind: NativeKind::Normal,
        }
    }

    /// Attach static registration metadata. Additive: identity, equality,
    /// and call semantics are unaffected.
    pub fn with_metadata(mut self, metadata: &'static NativeMetadata) -> Self {
        self.kind = NativeKind::from_registration(&self.name, metadata.category);
        self.metadata = Some(metadata);
        self
    }

    #[inline]
    pub(crate) fn kind(&self) -> NativeKind {
        self.kind
    }

    /// Registration-site metadata, if the native was annotated. `None`
    /// means the query layer must report the signature/docs as unknown
    /// (never as zero-arity).
    pub fn metadata(&self) -> Option<&'static NativeMetadata> {
        self.metadata
    }

    pub fn call(&self, args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
        if let Some(result) = engine.intercept_native(self, args) {
            return result;
        }
        (self.func)(args, engine)
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn id(&self) -> usize {
        self.id
    }
}

impl PartialEq for NativeFn {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Eq for NativeFn {}

impl Hash for NativeFn {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}

/// Macro defined via `defmacro`.
#[derive(Debug, Clone)]
pub struct Macro {
    pub name: String,
    pub params: Vector<String>,
    pub rest_param: Option<String>,
    pub body: Sexp,
    pub env: Gc<Env>,
    /// Procedural macros use the same compiled callable representation.
    pub compiled: Option<Arc<crate::bytecode::Closure>>,
    /// The documentation attached to this definition (ADR-080). Same
    /// value-borne contract as [`Function::doc`].
    pub doc: std::cell::RefCell<Option<crate::doc::Doc>>,
}

/// A ZOS instance — the most common heap object.
/// Stores slot values keyed by slot name.
///
/// The slot map is interior-mutable (ADR-087 决定 3: the object cell IS
/// the instance's identity and every alias shares it, so a write lands
/// in the one live instance). That is what lets an instance close a
/// cycle through its own slots — `(set-slot! b :next b)` — and it is
/// what the image restore fills after publishing the node.
#[derive(Debug)]
pub struct ZosInstance {
    pub header: crate::zos::object::ObjectHeader,
    pub slots: std::cell::RefCell<std::collections::HashMap<String, Value>>,
    /// ADR-011 D5: dense fixed-offset storage for closed-layout sealed
    /// classes (`class.is_layout_closed()`). When `Some`, instance-scoped
    /// slots live directly in this `Vec<Option<Value>>` indexed by
    /// `Class::fixed_slot_index`, avoiding `HashMap` allocation and
    /// `InstanceView` materialization on reads/writes.
    pub dense_slots: std::cell::RefCell<Option<Vec<Option<Value>>>>,
    /// ADR-068: the upgraded view of this instance. `None` until the
    /// first touch after its class was committed to a new revision; the
    /// upgrade is computed once and cached here.
    pub migrated: std::cell::RefCell<Option<crate::zos::object::InstanceView>>,
}

impl ZosInstance {
    pub fn new(class: crate::zos::object::ClassRef) -> Self {
        let dense_slots = class.fixed_slot_count().map(|count| vec![None; count]);
        let header = crate::zos::object::ObjectHeader {
            class,
            flags: crate::zos::object::ObjectFlags::NONE,
            // ADR-087 决定 3: every instance carries a unique identity —
            // `eq?` never confuses two instances, and the image graph
            // interns one node per live instance.
            identity: Some(next_object_identity()),
            persistent_id: None,
        };
        ZosInstance {
            header,
            slots: std::cell::RefCell::new(std::collections::HashMap::new()),
            dense_slots: std::cell::RefCell::new(dense_slots),
            migrated: std::cell::RefCell::new(None),
        }
    }

    /// Whether this instance uses dense fixed-offset slot storage (ADR-011 D5).
    pub fn is_dense(&self) -> bool {
        self.dense_slots.borrow().is_some()
    }

    /// Write a raw slot value directly into dense storage when available,
    /// falling back to the `HashMap` for open classes or metadata keys.
    pub fn set_slot_raw(&self, name: &str, value: Value) {
        if let Some(idx) = self.header.class.fixed_slot_index(name) {
            if let Some(dense) = self.dense_slots.borrow_mut().as_mut() {
                if idx < dense.len() {
                    dense[idx] = Some(value);
                    return;
                }
            }
        }
        self.slots.borrow_mut().insert(name.to_string(), value);
    }

    /// Read a raw slot value from dense storage when available, falling back
    /// to the `HashMap`.
    pub fn get_slot_raw(&self, name: &str) -> Option<Value> {
        if let Some(idx) = self.header.class.fixed_slot_index(name) {
            if let Some(dense) = self.dense_slots.borrow().as_ref() {
                return dense.get(idx).and_then(|v| v.clone());
            }
        }
        self.slots.borrow().get(name).cloned()
    }

    /// Materialize a `HashMap<String, Value>` view of all currently bound slots
    /// (used for image serialization and legacy view fallback).
    pub fn to_slot_map(&self) -> std::collections::HashMap<String, Value> {
        if let Some(dense) = self.dense_slots.borrow().as_ref() {
            let mut map = self.slots.borrow().clone();
            for (slot_def, maybe_val) in self
                .header
                .class
                .slots
                .iter()
                .filter(|s| s.scope == crate::zos::object::SlotScope::Instance)
                .zip(dense.iter())
            {
                if let Some(val) = maybe_val {
                    map.insert(slot_def.name.clone(), val.clone());
                }
            }
            return map;
        }
        self.slots.borrow().clone()
    }
}

/// The process-wide object identity counter (ADR-087 决定 3: every heap
/// object carries a unique identity, so `eq?` never confuses two of
/// them).
static NEXT_OBJECT_ID: AtomicU64 = AtomicU64::new(1);

/// Mint the next unique object identity.
pub fn next_object_identity() -> u64 {
    NEXT_OBJECT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

impl crate::zos::object::ZosObject for ZosInstance {
    fn header(&self) -> &crate::zos::object::ObjectHeader {
        &self.header
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
    fn clone_box(&self) -> Box<dyn crate::zos::object::ZosObject> {
        // The box clone is the LAST-RESORT deep copy of an object; the
        // ordinary `Value::Object` clone shares the cell (ADR-087
        // 决定 3), so this path exists only for the `Box<dyn
        // ZosObject>` clone impl.
        Box::new(ZosInstance {
            header: self.header.clone(),
            slots: std::cell::RefCell::new(self.slots.borrow().clone()),
            dense_slots: std::cell::RefCell::new(self.dense_slots.borrow().clone()),
            migrated: std::cell::RefCell::new(self.migrated.borrow().clone()),
        })
    }
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        self.slots.borrow().trace(visit);
        if let Some(dense) = self.dense_slots.borrow().as_ref() {
            for val in dense.iter().flatten() {
                val.trace(visit);
            }
        }
        if let Some(view) = &*self.migrated.borrow() {
            view.trace(visit);
        }
    }
}

impl std::fmt::Display for ZosInstance {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "#<{}>", self.header.class.name)
    }
}

/// A condition value (condition contract §2): a typed, named,
/// exception-like value that is *signalled* rather than returned. `name`
/// is the symbol dispatch key for `with-handlers`; `payload` holds the
/// values supplied at signalling; `span` carries source provenance when
/// known.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Condition {
    pub name: String,
    pub payload: Vector<Value>,
    pub span: Option<crate::span::Span>,
}

impl Condition {
    pub fn new(
        name: impl Into<String>,
        payload: Vector<Value>,
        span: Option<crate::span::Span>,
    ) -> Self {
        Condition {
            name: name.into(),
            payload,
            span,
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn payload(&self) -> &Vector<Value> {
        &self.payload
    }

    pub fn span(&self) -> Option<crate::span::Span> {
        self.span
    }
}

/// The heap-cell wrapper for ZOS objects. `Value::Object` holds a `Gc` to
/// one of these so the object participates in cycle collection; the boxed
/// trait object inside keeps the dynamic dispatch surface (`ZosObject`)
/// unchanged for every call site.
pub struct ObjectCell {
    inner: Box<dyn crate::zos::object::ZosObject>,
}

impl ObjectCell {
    pub fn new(inner: Box<dyn crate::zos::object::ZosObject>) -> Self {
        ObjectCell { inner }
    }

    pub fn inner(&self) -> &dyn crate::zos::object::ZosObject {
        &*self.inner
    }
}

impl std::ops::Deref for ObjectCell {
    type Target = dyn crate::zos::object::ZosObject + 'static;
    fn deref(&self) -> &(dyn crate::zos::object::ZosObject + 'static) {
        &*self.inner
    }
}

impl std::fmt::Debug for ObjectCell {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.inner.fmt(f)
    }
}

impl PartialEq for ObjectCell {
    fn eq(&self, other: &Self) -> bool {
        crate::zos::object::zos_object_eq(&*self.inner, &*other.inner)
    }
}

impl Hash for ObjectCell {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.inner.hash(state)
    }
}

/// ADR-067: the delivery state of a future cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FutureStatus {
    /// Nothing delivered yet — the computation (if any) is still running.
    Pending,
    /// A value was delivered; the deref hands it out.
    Delivered,
    /// The computation failed. The error rides the slot and is rethrown
    /// at the deref (ADR-067: the error is the call's error, stored and
    /// rethrown where the value would have been delivered).
    Failed,
    /// The computation was cancelled — ADR-067: cancellation propagates
    /// to the thunk's fiber, and the deref reports the cancellation
    /// instead of waiting for a delivery that will never come.
    Cancelled,
}

/// ADR-067: the owner of a computed future — the fiber that will deliver
/// into the cell, and the scheduler that fiber runs in. A bare promise
/// has no owner: it is delivered by hand, and its deref never parks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FutureOwner {
    /// The thunk's fiber id (the scheduler's token space).
    pub fiber: u64,
    /// The scheduler instance that runs the thunk's fiber.
    pub scheduler: u64,
}

/// The delivery slot of a future cell: the status, the delivered value,
/// the stored failure and the owner.
struct FutureSlot {
    status: FutureStatus,
    value: Option<Value>,
    error: Option<crate::error::EvalError>,
    owner: Option<FutureOwner>,
}

thread_local! {
    /// ADR-067: the future id counter — the id the typed deadlock error
    /// names (`{:type :deadlock :future <id>}`).
    static NEXT_FUTURE_ID: std::cell::Cell<u64> = const { std::cell::Cell::new(1) };
}

/// A delivered-or-pending future cell. The stored value participates in
/// tracing; delivery writes through the mutex exactly as before.
///
/// ADR-067 extends the cell with the concurrency contract's three extra
/// pieces of state: the status (pending / delivered / failed /
/// cancelled), the error slot (the thunk's error, rethrown at the
/// deref) and the owner (the thunk's fiber, for the self-deref
/// deadlock check and the cancellation propagation). The waiters list
/// holds the fibers parked on this cell by a deref.
pub struct FutureCell {
    slot: parking_lot::Mutex<FutureSlot>,
    waiters: parking_lot::Mutex<Vec<u64>>,
    done: parking_lot::Condvar,
    /// ADR-067: the future's id — the handle the typed deadlock error
    /// names.
    id: u64,
}

impl FutureCell {
    pub fn new() -> Self {
        let id = NEXT_FUTURE_ID.with(|counter| {
            let id = counter.get();
            counter.set(id + 1);
            id
        });
        FutureCell {
            slot: parking_lot::Mutex::new(FutureSlot {
                status: FutureStatus::Pending,
                value: None,
                error: None,
                owner: None,
            }),
            waiters: parking_lot::Mutex::new(Vec::new()),
            done: parking_lot::Condvar::new(),
            id,
        }
    }

    /// ADR-067: the future's id (the handle in the typed deadlock error).
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Deliver a value; the first delivery wins, later ones are no-ops.
    pub fn deliver(&self, value: Value) {
        let mut guard = self.slot.lock();
        if guard.status == FutureStatus::Pending {
            guard.status = FutureStatus::Delivered;
            guard.value = Some(value);
            self.done.notify_all();
        }
    }

    /// The delivered value, if any.
    pub fn value(&self) -> Option<Value> {
        self.slot.lock().value.clone()
    }

    /// ADR-067: the delivery status.
    pub fn status(&self) -> FutureStatus {
        self.slot.lock().status
    }

    /// ADR-067: the stored failure — the thunk's error, rethrown at the
    /// deref. `None` unless the cell failed.
    pub fn failure(&self) -> Option<crate::error::EvalError> {
        self.slot.lock().error.clone()
    }

    /// ADR-067: the owner (the thunk's fiber and its scheduler). `None`
    /// for a bare promise and for a future whose owner is not known.
    pub fn owner(&self) -> Option<FutureOwner> {
        self.slot.lock().owner
    }

    /// ADR-067: record the owner of a computed future.
    pub fn set_owner(&self, owner: FutureOwner) {
        self.slot.lock().owner = Some(owner);
    }

    /// ADR-067: store the thunk's error. The first failure wins.
    pub fn fail(&self, error: crate::error::EvalError) {
        let mut guard = self.slot.lock();
        if guard.status == FutureStatus::Pending {
            guard.status = FutureStatus::Failed;
            guard.error = Some(error);
            self.done.notify_all();
        }
    }

    /// ADR-067: mark the computation cancelled. The first terminal state
    /// wins; returns true when this call is the one that cancelled it.
    pub fn cancel(&self) -> bool {
        let mut guard = self.slot.lock();
        if guard.status == FutureStatus::Pending {
            guard.status = FutureStatus::Cancelled;
            self.done.notify_all();
            return true;
        }
        false
    }

    /// ADR-067: register a fiber parked on this cell (a deref park).
    pub fn add_waiter(&self, fiber: u64) {
        self.waiters.lock().push(fiber);
    }

    /// ADR-067: take the parked waiters — the delivery (or the
    /// cancellation) wakes them.
    pub fn take_waiters(&self) -> Vec<u64> {
        std::mem::take(&mut *self.waiters.lock())
    }
}

impl Default for FutureCell {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for FutureCell {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FutureCell").finish()
    }
}

/// A persistent set (ADR-069).
///
/// Two structures, one value: `items` keeps the members in the order
/// they were added — the order the `#{…}` literal had — and `index`
/// answers membership in O(log₃₂ n). Both are persistent, so `conj`
/// and `disj` share structure with the set they came from and never
/// mutate it.
///
/// The order is a *printing* contract, not an algebra one: two sets
/// with the same members are equal whatever order they were built in
/// (see the `PartialEq` impl below), and the hash folds the members
/// without regard to order. Keeping the order buys the literal round
/// trip — `#{1 2 3}` prints back as `#{1 2 3}` — for every member
/// type, without inventing a total order over all values.
#[derive(Clone, Debug)]
pub struct SetValue {
    items: Vector<Value>,
    index: HashSet<Value>,
}

impl SetValue {
    /// The empty set.
    pub fn empty() -> Self {
        SetValue {
            items: Vector::new(),
            index: HashSet::new(),
        }
    }

    /// A set holding `values`, in order, without duplicates.
    pub fn from_values(values: impl IntoIterator<Item = Value>) -> Self {
        let mut set = SetValue::empty();
        for value in values {
            set = set.insert(value);
        }
        set
    }

    /// The members, in insertion order.
    pub fn items(&self) -> &Vector<Value> {
        &self.items
    }

    /// How many members the set holds.
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// True when the set holds no members.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// True when `value` is a member.
    pub fn contains(&self, value: &Value) -> bool {
        self.index.contains(value)
    }

    /// The set with `value` added. Adding a member that is already
    /// there is a no-op: the member keeps its place and the set comes
    /// back equal to the one it came from.
    pub fn insert(&self, value: Value) -> Self {
        if self.index.contains(&value) {
            return self.clone();
        }
        SetValue {
            items: {
                let mut items = self.items.clone();
                items.push_back(value.clone());
                items
            },
            index: self.index.update(value),
        }
    }

    /// The set with `value` removed. Removing a member that is not
    /// there is a no-op — the absent key is idempotent (ADR-069).
    pub fn remove(&self, value: &Value) -> Self {
        if !self.index.contains(value) {
            return self.clone();
        }
        let items = self
            .items
            .iter()
            .filter(|item| *item != value)
            .cloned()
            .collect::<Vector<Value>>();
        SetValue {
            items,
            index: self.index.without(value),
        }
    }
}

impl PartialEq for SetValue {
    /// Set equality is membership equality: the same members in
    /// whatever order. The insertion order is a printing contract, not
    /// part of the value's identity.
    fn eq(&self, other: &Self) -> bool {
        self.items.len() == other.items.len()
            && self.items.iter().all(|item| other.index.contains(item))
    }
}

impl Eq for SetValue {}

impl Hash for SetValue {
    /// Order-independent, so equal sets hash equal: the members'
    /// hashes are summed (a commutative fold), so the order they were
    /// added in cannot change the result. Equal members hash equal
    /// (the `Value` impl below), which is what makes the sum agree
    /// with the membership equality above.
    fn hash<H: Hasher>(&self, state: &mut H) {
        let mut acc: u64 = 0;
        for item in self.items.iter() {
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            item.hash(&mut hasher);
            acc = acc.wrapping_add(hasher.finish());
        }
        acc.hash(state);
    }
}

unsafe impl Trace for SetValue {
    /// The members are the only thing worth visiting: the index holds
    /// the same values, so tracing the ordered members reaches every
    /// child exactly once.
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        for item in self.items.iter() {
            item.trace(visit);
        }
    }
}

/// Runtime value — the output of evaluation.
///
/// Representation contract (ADR-040): immediate values stay inline; the
/// measured-large payloads are pointer handles. `im::Vector<Value>` was
/// 64 bytes inline (72-byte `Value` memmoves on every stack push/pop
/// and clone), so `List`/`Vector` are `Arc`-boxed; `NativeFn` (56 bytes
/// inline) is `Arc`-boxed for the same reason. `im::HashMap` is
/// pointer-level already (Arc root, O(1) clone) and stays inline at 24
/// bytes, as do strings/symbols/keywords (ADR-031). The const assertion
/// below pins `size_of::<Value>()` at the 32-byte target.
/// Fixed-width element layout for read-only byte views (ADR-027).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ByteElemType {
    U8,
    I8,
    U16,
    I16,
    U32,
    I32,
    U64,
    I64,
    F32,
    F64,
}

impl ByteElemType {
    pub fn width(self) -> usize {
        match self {
            Self::U8 | Self::I8 => 1,
            Self::U16 | Self::I16 => 2,
            Self::U32 | Self::I32 | Self::F32 => 4,
            Self::U64 | Self::I64 | Self::F64 => 8,
        }
    }

    pub fn keyword_name(self) -> &'static str {
        match self {
            Self::U8 => "u8",
            Self::I8 => "i8",
            Self::U16 => "u16",
            Self::I16 => "i16",
            Self::U32 => "u32",
            Self::I32 => "i32",
            Self::U64 => "u64",
            Self::I64 => "i64",
            Self::F32 => "f32",
            Self::F64 => "f64",
        }
    }
}

/// Byte order for fixed-width byte views and codecs (ADR-027).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ByteEndian {
    Little,
    Big,
}

/// Mutable state of a scoped `with-buffer` builder (ADR-027).
#[derive(Debug)]
pub struct ByteBuilderState {
    pub data: Vec<u8>,
    pub capacity_limit: Option<usize>,
    pub revoked: bool,
}

/// Shared handle to a scoped `with-buffer` builder; revoked on publish or scope exit.
#[derive(Debug)]
pub struct ByteBuilderCell {
    pub inner: parking_lot::Mutex<ByteBuilderState>,
}

impl ByteBuilderCell {
    /// Creates a byte builder with a lazy backing `Vec` (zero pre-allocation) and an
    /// optional upper budget `capacity_limit`.
    pub fn new(capacity_limit: Option<usize>) -> Self {
        Self {
            inner: parking_lot::Mutex::new(ByteBuilderState {
                data: Vec::new(),
                capacity_limit,
                revoked: false,
            }),
        }
    }

    /// Creates a byte builder separating the hard `capacity_limit` budget from an
    /// optional `initial_capacity` pre-reservation, using fallible `try_reserve_exact`.
    pub fn try_new(
        capacity_limit: Option<usize>,
        initial_capacity: Option<usize>,
    ) -> Result<Self, String> {
        let mut data = Vec::new();
        if let Some(init) = initial_capacity {
            if let Some(limit) = capacity_limit
                && init > limit
            {
                return Err(format!(
                    "invalid-option: initial capacity {init} exceeds capacity limit {limit}"
                ));
            }
            if init > 0 {
                data.try_reserve_exact(init).map_err(|_| {
                    format!("allocation-failed: cannot reserve initial capacity of {init} bytes")
                })?;
            }
        }
        Ok(Self {
            inner: parking_lot::Mutex::new(ByteBuilderState {
                data,
                capacity_limit,
                revoked: false,
            }),
        })
    }
}

/// Revocable zero-copy shared-memory lease backing a read-only `ByteView` (TASK-31.7).
#[derive(Debug)]
pub struct SharedMemoryLease {
    pub backing: ByteSource,
    pub revoked: std::sync::atomic::AtomicBool,
    pub lease_id: u64,
    pub generation: u32,
    pub shm_id: u64,
}

/// Backing storage shared by a read-only `ByteView` (ADR-027).
#[derive(Debug, Clone)]
pub enum ByteSource {
    MutableBuffer(Arc<parking_lot::Mutex<Vec<u8>>>),
    ImmutableBytes(Arc<Vec<u8>>),
    Builder(Arc<ByteBuilderCell>),
    SharedLease(Arc<SharedMemoryLease>),
}

/// Read-only shared window over contiguous byte storage (ADR-027).
#[derive(Debug)]
pub struct ByteView {
    pub source: ByteSource,
    pub byte_start: usize,
    pub byte_end: usize,
    pub elem_type: ByteElemType,
    pub endian: ByteEndian,
}

impl ByteView {
    pub fn byte_len(&self) -> usize {
        self.byte_end - self.byte_start
    }

    pub fn elem_count(&self) -> usize {
        self.byte_len() / self.elem_type.width()
    }
}

#[derive(Debug)]
pub enum Value {
    Nil,
    Boolean(bool),
    Integer(i64),
    Float(f64),
    String(ZStr),
    Symbol(Sym),
    Keyword(Sym),
    /// Boxed (ADR-040): the persistent vector was 64B inline; the Arc
    /// clone is O(1) shared as before, and `Trace` dereferences through
    /// the handle so collection still reaches every element.
    ///
    /// ADR-053 pair representation: `items` is the spine, the optional
    /// `tail` is the improper part. `(a b)` is `List([a b], None)`,
    /// `(a b . c)` is `List([a b], Some(c))`. Construction goes through
    /// `Value::list` / `Value::dotted`, which enforce the normalization
    /// invariants: the spine is never empty (an empty proper list is
    /// `Nil` — CL `'()` = nil), and the tail is never `Nil` (stripped to
    /// proper) nor a `List` (flattened into the spine), so a dotted tail
    /// is always an atom and every pair chain has one representation.
    List(Arc<ListPair>),
    /// Boxed (ADR-040), same contract as `List`.
    Vector(Arc<Vector<Value>>),
    Map(Arc<HashMap<Value, Value>>),
    /// A persistent set (ADR-069): the value type the `#(…)` literal
    /// reads. Boxed behind an `Arc` handle like `List`/`Vector`, so
    /// the enum keeps its 32-byte budget; the handle is immutable
    /// shared structure (ADR-077's 不可变结构共享 class), never a
    /// write-barrier carrier (ADR-078).
    Set(Arc<SetValue>),
    Function(Gc<Function>),
    /// Boxed (ADR-040): `NativeFn` was 56B inline. Identity is the `id`
    /// counter (unchanged), so an `Arc` clone is the same native.
    NativeFunction(Arc<NativeFn>),
    Macro(Gc<Macro>),
    Char(char),
    /// A condition value (contract §2): named, carries payload + span.
    Condition(Gc<Condition>),
    /// A first-class symbol Package (WP-07 slice 2, ADR-024 细则 2):
    /// intern/export/use relationships over symbol names, no bindings.
    Package(Gc<crate::zos::package::Package>),
    /// ZOS heap object — entry point for the runtime object system.
    Object(Gc<ObjectCell>),
    /// Mutable byte vector (Buffer). Contents are pure bytes — no language
    /// values inside, so it stays an `Arc` and never joins a cycle.
    Buffer(Arc<parking_lot::Mutex<Vec<u8>>>),
    /// Immutable byte sequence (ADR-027, published by `with-buffer`).
    Bytes(Arc<Vec<u8>>),
    /// Read-only shared byte window (ADR-027 `view`).
    ByteView(Arc<ByteView>),
    /// Scoped mutable byte builder (ADR-027 `with-buffer`).
    ByteBuilder(Arc<ByteBuilderCell>),
    /// Asynchronous Future / Promise.
    Future(Gc<FutureCell>),
    /// CSP Channel for concurrent message passing.
    Channel(Gc<ChannelPair>),
    /// An exact arbitrary-precision integer (ADR-028 细则, 2026-11-07).
    /// Immutable, digit-only contents: no language values inside, so the
    /// collector never traces through it and sharing stays a plain `Arc`
    /// clone — the same rule that keeps strings and keywords inline.
    BigInt(Arc<num_bigint::BigInt>),
    /// An exact non-integral rational (ADR-053): always reduced with a
    /// positive denominator, integers absorbed into `Integer`/`BigInt` at
    /// construction. Digit-only contents, same `Arc`-clone rule as
    /// `BigInt`.
    Rational(Arc<Ratio<num_bigint::BigInt>>),
    /// A complex number (ADR-053): real and imaginary parts, each a REAL
    /// value (never itself `Complex`) of the same exactness class — both
    /// exact (Integer/BigInt/Rational) or both floats. An exactly-zero
    /// imaginary part is stripped to the real part at construction, so
    /// `Complex` always carries a genuinely two-part number.
    Complex(Arc<(Value, Value)>),
    /// A first-class continuation captured by `call-cc` (WP-06, ADR-023).
    /// Invocable only within the run that captured it; see
    /// `vm::engine::Continuation` for the captured state.
    Continuation(Gc<crate::vm::engine::Continuation>),
    /// An opaque C allocation (ADR-082 decision 4). The value is a
    /// host-owned handle: the collector never frees it, and dropping the
    /// value never releases the C object. Release goes through the
    /// generated bridge's explicit free primitive; after that, any use
    /// is a typed rejection and the value is refused by the image
    /// encoder (ADR-032: active external resources do not enter images).
    OpaqueHandle(Arc<crate::cffi::OpaqueHandle>),
    /// A definition-site binding reference (ADR-087 定义处卫生 scoped
    /// route): the compiler-internal name of a private binding owned by a
    /// macro's definition env. Never produced by the reader, never
    /// constructible from user data — only the hygiene expander's
    /// lowering mints one — so an extracted expansion cannot re-enter it
    /// through `eval`. The payload is the opaque lane key (the same
    /// string the `[:ds …]` instruction and the env lane table key on).
    DsRef(Sym),
}

/// ADR-040 hard gate: the value stays pointer-handle sized. Operand stack
/// push/pop, argument collection and value clones memmove exactly this
/// many bytes, so a new inline payload over 24 bytes (which would push the
/// enum past 32) must be justified against this ADR, not slipped in.
const _: () = assert!(
    std::mem::size_of::<Value>() == 16,
    "ADR-040 Phase 2: size_of::<Value>() must stay == 16 bytes"
);

// ADR-087 决定 3: a `Value::Object` clone is an O(1) shared handle —
// the object cell IS the instance's identity, so a clone aliases the
// same live object and slot writes are observable through every alias,
// binding and closure capture (the ADR-031 deep-copy rule is retired;
// unique per-instance identity makes sharing safe). The other heap
// handles share the same way.
//
// List/Vector/NativeFunction clones are `Arc` clones (ADR-040): O(1)
// shared handles, the same observable sharing semantics the persistent
// collections had, at a third of the bytes moved.
impl Clone for Value {
    fn clone(&self) -> Self {
        match self {
            Value::Object(o) => Value::Object(o.clone()),
            other => match other {
                Value::Nil => Value::Nil,
                Value::Boolean(b) => Value::Boolean(*b),
                Value::Integer(i) => Value::Integer(*i),
                Value::Float(f) => Value::Float(*f),
                Value::String(s) => Value::String(s.clone()),
                Value::Symbol(s) => Value::Symbol(*s),
                Value::Keyword(k) => Value::Keyword(*k),
                Value::List(p) => Value::List(p.clone()),
                Value::Vector(v) => Value::Vector(v.clone()),
                Value::Map(m) => Value::Map(m.clone()),
                Value::Set(s) => Value::Set(s.clone()),
                Value::Function(f) => Value::Function(f.clone()),
                Value::NativeFunction(n) => Value::NativeFunction(n.clone()),
                Value::Macro(m) => Value::Macro(m.clone()),
                Value::Char(c) => Value::Char(*c),
                Value::Condition(c) => Value::Condition(c.clone()),
                Value::Package(p) => Value::Package(p.clone()),
                Value::Buffer(b) => Value::Buffer(b.clone()),
                Value::Bytes(b) => Value::Bytes(b.clone()),
                Value::ByteView(v) => Value::ByteView(v.clone()),
                Value::ByteBuilder(b) => Value::ByteBuilder(b.clone()),
                Value::Future(f) => Value::Future(f.clone()),
                Value::Channel(c) => Value::Channel(c.clone()),
                Value::BigInt(b) => Value::BigInt(b.clone()),
                Value::Rational(r) => Value::Rational(r.clone()),
                Value::Complex(c) => Value::Complex(c.clone()),
                Value::Continuation(c) => Value::Continuation(c.clone()),
                Value::OpaqueHandle(h) => Value::OpaqueHandle(h.clone()),
                Value::DsRef(s) => Value::DsRef(*s),
                Value::Object(_) => unreachable!("handled above"),
            },
        }
    }
}

const _: () = assert!(std::mem::size_of::<Value>() == 16);

impl Value {
    /// Wrap a boxed ZOS object into a heap-tracked `Value::Object`.
    pub fn object(inner: Box<dyn crate::zos::object::ZosObject>) -> Value {
        Value::Object(Gc::new(ObjectCell::new(inner)))
    }

    /// Build a proper list (ADR-053). An empty spine is `Nil`: CL `'()`
    /// and nil are the same value, so list-producing operations return
    /// `Nil` for empty results and `(list)` reads as `nil`.
    pub fn list(items: impl IntoIterator<Item = Value>) -> Value {
        let items: Vector<Value> = items.into_iter().collect();
        if items.is_empty() {
            Value::Nil
        } else {
            Value::List(Arc::new(ListPair {
                items: Arc::new(items),
                tail: None,
            }))
        }
    }

    /// Wrap an existing spine as a proper list. The migration companion
    /// of `Value::list` for sites that already hold an `Arc<Vector>`:
    /// same normalization, an empty spine yields `Nil`.
    pub fn from_spine(items: Arc<Vector<Value>>) -> Value {
        if items.is_empty() {
            Value::Nil
        } else {
            Value::List(Arc::new(ListPair { items, tail: None }))
        }
    }

    /// A set holding `values` (ADR-069): the value type the `#(…)`
    /// literal reads and the value `conj`/`into` keep when the
    /// collection is a set.
    pub fn set(values: impl IntoIterator<Item = Value>) -> Value {
        Value::Set(Arc::new(SetValue::from_values(values)))
    }

    /// The set payload, when this value is a set.
    pub fn as_set(&self) -> Option<&SetValue> {
        match self {
            Value::Set(set) => Some(set),
            _ => None,
        }
    }

    /// Build a (possibly improper) list through the normalization
    /// invariants (ADR-053): a `Nil` tail makes the list proper, a `List`
    /// tail flattens into the spine (`(a . (b . c))` ≡ `(a b . c)`), an
    /// empty spine with an atom tail IS the tail (`(append nil 5)` → 5),
    /// and anything left has a non-empty spine with an atom tail.
    pub fn dotted(items: Vector<Value>, tail: Value) -> Value {
        match tail {
            Value::Nil => Value::list(items),
            Value::List(pair) => {
                let mut spine = items;
                spine.extend(pair.items.iter().cloned());
                match &pair.tail {
                    Some(t) => Value::dotted(spine, t.clone()),
                    None => Value::list(spine),
                }
            }
            atom => {
                if items.is_empty() {
                    atom
                } else {
                    Value::List(Arc::new(ListPair {
                        items: Arc::new(items),
                        tail: Some(atom),
                    }))
                }
            }
        }
    }

    /// Borrow the underlying spine `Arc<Vector<Value>>` for either a `Vector` or a `List`.
    #[inline]
    pub fn seq_items(&self) -> Option<&Arc<Vector<Value>>> {
        match self {
            Value::Vector(v) => Some(v),
            Value::List(p) => Some(&p.items),
            _ => None,
        }
    }

    /// The list spine and improper tail, if this value is a list at all.
    /// `nil` is the empty proper list.
    pub fn list_parts(&self) -> Option<(&Arc<Vector<Value>>, Option<&Value>)> {
        match self {
            Value::List(pair) => Some((&pair.items, pair.tail.as_ref())),
            Value::Nil => None,
            _ => None,
        }
    }

    /// The spine of a proper list, or `None` for an improper list / atom.
    /// Sequence operations take this arm and refuse dotted lists with a
    /// typed error.
    ///
    /// `nil` has no spine to borrow — callers that want nil-as-empty-list
    /// test `is_proper_list()` first or handle the `Nil` arm themselves.
    pub fn as_proper_list(&self) -> Option<&Arc<Vector<Value>>> {
        match self {
            Value::List(pair) if pair.tail.is_none() => Some(&pair.items),
            _ => None,
        }
    }

    /// True for a proper list, including `nil` (CL `list?`: `nil` is the
    /// empty list). Dotted pairs and atoms are false.
    /// Whether this value can be invoked as a function (or bound to a
    /// function slot via `(def #'name expr)`).
    pub fn is_callable(&self) -> bool {
        match self {
            Value::Function(_) | Value::NativeFunction(_) | Value::Continuation(_) => true,
            Value::Object(o) => crate::zos::apply::is_callable(o.inner()),
            _ => false,
        }
    }

    pub fn is_proper_list(&self) -> bool {
        matches!(self, Value::Nil) || matches!(self, Value::List(p) if p.tail.is_none())
    }

    /// Build a complex value (ADR-053): both parts are REAL. A float
    /// part floats BOTH parts (CL upcasting); an exactly-zero imaginary
    /// part strips the value to its real part (a float `0.0` part is
    /// kept — CL keeps the inexactness). The rule lives here, in the
    /// representation layer, so the reader's `#C(a b)` and the numeric
    /// tower's arithmetic normalize the same way.
    pub fn complex(real: Value, imag: Value) -> Value {
        if matches!(real, Value::Float(_)) || matches!(imag, Value::Float(_)) {
            let r = Value::real_to_f64(&real).unwrap_or(f64::INFINITY);
            let i = Value::real_to_f64(&imag).unwrap_or(f64::INFINITY);
            return Value::Complex(Arc::new((Value::Float(r), Value::Float(i))));
        }
        if Value::real_is_exact_zero(&imag) {
            return real;
        }
        Value::Complex(Arc::new((real, imag)))
    }

    /// The float value of a REAL part (integer / bigint / rational /
    /// float). `None` for a non-real value.
    pub fn real_to_f64(v: &Value) -> Option<f64> {
        match v {
            Value::Float(f) => Some(*f),
            Value::Integer(i) => Some(*i as f64),
            Value::BigInt(b) => b.to_f64(),
            Value::Rational(r) => r.to_f64(),
            _ => None,
        }
    }

    /// True for an exactly-zero REAL part (integer 0, bigint 0, rational
    /// 0) — a float `0.0` is NOT exact, so a complex keeps it.
    pub fn real_is_exact_zero(v: &Value) -> bool {
        match v {
            Value::Integer(i) => *i == 0,
            Value::BigInt(b) => b.is_zero(),
            Value::Rational(r) => r.is_zero(),
            _ => false,
        }
    }

    /// The flat argument sequence of a list value: spine items, then the
    /// dotted tail as the last argument (`(apply f '(1 2 . 3))` calls f
    /// with 1, 2, 3). `None` when the value is not a list.
    pub fn list_args(&self) -> Option<Vec<Value>> {
        match self {
            Value::List(pair) => {
                let (items, tail) = (&pair.items, &pair.tail);
                let mut out: Vec<Value> = items.iter().cloned().collect();
                if let Some(t) = tail {
                    out.push(t.clone());
                }
                Some(out)
            }
            Value::Nil => Some(Vec::new()),
            _ => None,
        }
    }
}

/// CSP channel cell. The queue is a traceable `VecDeque` (ADR-031): a
/// queued value can reference an object that references this channel, and
/// that cycle must be visible to the collector. `capacity` bounds the
/// queue; `None` is unbounded.
#[derive(Debug)]
pub struct ChannelPair {
    queue: parking_lot::Mutex<std::collections::VecDeque<Value>>,
    capacity: Option<usize>,
}

impl ChannelPair {
    pub fn new(capacity: Option<usize>) -> Self {
        ChannelPair {
            queue: parking_lot::Mutex::new(std::collections::VecDeque::new()),
            capacity,
        }
    }

    /// Enqueue a value. A full bounded channel errors instead of blocking:
    /// the runtime is single-threaded (ADR-012), so blocking would deadlock.
    pub fn send(&self, value: Value) -> Result<(), String> {
        let mut queue = self.queue.lock();
        if let Some(capacity) = self.capacity {
            if queue.len() >= capacity {
                return Err(format!(
                    "channel full (capacity {capacity}); sync runtime cannot block"
                ));
            }
        }
        queue.push_back(value);
        Ok(())
    }

    /// Dequeue a value; `nil` when empty (single-threaded: nothing can
    /// deliver concurrently, so blocking would deadlock).
    pub fn recv(&self) -> Value {
        self.queue.lock().pop_front().unwrap_or(Value::Nil)
    }
}

/// Float value equality under `=` / map keys (ADR-087 决定 3, R-VAL-11):
/// the two signed zeros are one value, and a NaN is its own equivalence
/// class — equal only to a NaN carrying the same bits, which is also
/// what the bit-pattern hash of R-VAL-10 hashes by.
pub(crate) fn float_value_eq(a: f64, b: f64) -> bool {
    if a.is_nan() {
        b.is_nan() && a.to_bits() == b.to_bits()
    } else {
        a == b
    }
}

impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Value::Nil, Value::Nil) => true,
            (Value::Boolean(a), Value::Boolean(b)) => a == b,
            (Value::Integer(a), Value::Integer(b)) => a == b,
            (Value::BigInt(a), Value::BigInt(b)) => a == b,
            // Cross-width integer identity (ADR-028 细则: = 按数值精确
            // 计算，同值跨宽度作为映射键命中): a machine integer and a
            // bignum holding the same value are the same key, so map
            // lookup and `equal?` compare numerically across variants.
            (Value::Integer(a), Value::BigInt(b)) => b.to_i64() == Some(*a),
            (Value::BigInt(a), Value::Integer(b)) => a.to_i64() == Some(*b),
            (Value::Float(a), Value::Float(b)) => float_value_eq(*a, *b),
            (Value::String(a), Value::String(b)) => a == b,
            (Value::Symbol(a), Value::Symbol(b)) => a == b,
            (Value::Keyword(a), Value::Keyword(b)) => a == b,
            // ADR-053: the spine and the improper tail compare together;
            // normalization makes the representation unique per chain, so
            // `(a b . c)` equals only itself.
            (Value::List(ap), Value::List(bp)) => {
                let (a, at, b, bt) = (&ap.items, &ap.tail, &bp.items, &bp.tail);
                a == b
                    && match (at, bt) {
                        (None, None) => true,
                        (Some(x), Some(y)) => x == y,
                        _ => false,
                    }
            }
            (Value::Rational(a), Value::Rational(b)) => a == b,
            // Ratios are normalized (integers absorbed), so an exact
            // rational never equals an Integer/BigInt structurally — the
            // `=` native carries the numeric cross-type comparison.
            (Value::Complex(a), Value::Complex(b)) => a.0 == b.0 && a.1 == b.1,
            (Value::Vector(a), Value::Vector(b)) => a == b,
            (Value::Map(a), Value::Map(b)) => a == b,
            // ADR-069: set equality is membership equality — the same
            // members in any order are the same set.
            (Value::Set(a), Value::Set(b)) => a == b,
            (Value::Function(a), Value::Function(b)) => crate::gc::ptr_eq(a, b),
            (Value::Macro(a), Value::Macro(b)) => crate::gc::ptr_eq(a, b),
            (Value::Char(a), Value::Char(b)) => a == b,
            (Value::Condition(a), Value::Condition(b)) => *a == *b,
            (Value::Package(a), Value::Package(b)) => crate::gc::ptr_eq(a, b),
            (Value::NativeFunction(a), Value::NativeFunction(b)) => a.eq(b),
            (Value::Object(a), Value::Object(b)) => *a == *b,
            (Value::Buffer(a), Value::Buffer(b)) => Arc::ptr_eq(a, b),
            (Value::Bytes(a), Value::Bytes(b)) => a.as_slice() == b.as_slice(),
            (Value::ByteView(a), Value::ByteView(b)) => Arc::ptr_eq(a, b),
            (Value::ByteBuilder(a), Value::ByteBuilder(b)) => Arc::ptr_eq(a, b),
            (Value::Future(a), Value::Future(b)) => crate::gc::ptr_eq(a, b),
            (Value::Channel(a), Value::Channel(b)) => crate::gc::ptr_eq(a, b),
            (Value::Continuation(a), Value::Continuation(b)) => crate::gc::ptr_eq(a, b),
            (Value::OpaqueHandle(a), Value::OpaqueHandle(b)) => Arc::ptr_eq(a, b),
            (Value::DsRef(a), Value::DsRef(b)) => a == b,
            _ => false,
        }
    }
}

impl Eq for Value {}

impl Hash for Value {
    fn hash<H: Hasher>(&self, state: &mut H) {
        // The discriminant folds into each branch (not a shared
        // prefix): a BigInt whose value fits in i64 must hash exactly
        // like the Integer it equals, so cross-width keys hit (the
        // PartialEq impl above seals the bucket match).
        match self {
            Value::Nil => {
                std::mem::discriminant(&Value::Nil).hash(state);
            }
            Value::Boolean(b) => {
                std::mem::discriminant(self).hash(state);
                b.hash(state);
            }
            Value::Integer(i) => {
                std::mem::discriminant(self).hash(state);
                i.hash(state);
            }
            Value::BigInt(b) => match b.as_ref().to_i64() {
                Some(i) => {
                    std::mem::discriminant(&Value::Integer(0)).hash(state);
                    i.hash(state);
                }
                None => {
                    std::mem::discriminant(self).hash(state);
                    b.hash(state);
                }
            },
            Value::Float(f) => {
                std::mem::discriminant(self).hash(state);
                // The signed zeros are one value under `=` (R-VAL-11),
                // bits (R-VAL-10: NaN 自等自散列).
                let bits = if *f == 0.0 {
                    0.0f64.to_bits()
                } else {
                    f.to_bits()
                };
                bits.hash(state);
            }
            Value::DsRef(s) => {
                std::mem::discriminant(self).hash(state);
                s.hash(state);
            }
            Value::String(s) => {
                std::mem::discriminant(self).hash(state);
                s.hash(state);
            }
            Value::Symbol(s) => {
                std::mem::discriminant(self).hash(state);
                s.hash(state);
            }
            Value::Keyword(k) => {
                std::mem::discriminant(self).hash(state);
                k.hash(state);
            }
            Value::List(pair) => {
                let (l, t) = (&pair.items, &pair.tail);
                l.hash(state);
                match t {
                    // The `None` arm hashes a discriminant so a proper
                    // list and a dotted list never share a bucket.
                    None => false.hash(state),
                    Some(t) => {
                        true.hash(state);
                        t.hash(state);
                    }
                }
            }
            Value::Rational(r) => {
                std::mem::discriminant(self).hash(state);
                r.numer().hash(state);
                r.denom().hash(state);
            }
            Value::Complex(c) => {
                std::mem::discriminant(self).hash(state);
                c.0.hash(state);
                c.1.hash(state);
            }
            Value::Vector(v) => v.hash(state),
            Value::Map(m) => m.hash(state),
            // ADR-069: the set's own hash folds its members without
            // regard to order, so equal sets hash equal.
            Value::Set(s) => {
                std::mem::discriminant(self).hash(state);
                s.hash(state);
            }
            Value::Function(f) => f.cell_id().hash(state),
            Value::Macro(m) => m.cell_id().hash(state),
            Value::NativeFunction(nf) => nf.hash(state),
            Value::Char(c) => c.hash(state),
            Value::Condition(c) => c.hash(state),
            Value::Package(p) => p.cell_id().hash(state),
            Value::Object(o) => o.hash(state),
            Value::Buffer(b) => Arc::as_ptr(b).hash(state),
            Value::Bytes(b) => {
                std::mem::discriminant(self).hash(state);
                b.as_slice().hash(state);
            }
            Value::ByteView(v) => Arc::as_ptr(v).hash(state),
            Value::ByteBuilder(b) => Arc::as_ptr(b).hash(state),
            Value::Future(f) => f.cell_id().hash(state),
            Value::Channel(c) => c.cell_id().hash(state),
            Value::Continuation(c) => c.cell_id().hash(state),
            Value::OpaqueHandle(h) => Arc::as_ptr(h).hash(state),
        }
    }
}

unsafe impl Trace for Value {
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        match self {
            Value::Nil
            | Value::Boolean(_)
            | Value::Integer(_)
            | Value::Float(_)
            | Value::String(_)
            | Value::Symbol(_)
            | Value::DsRef(_)
            | Value::Keyword(_)
            | Value::Char(_)
            | Value::NativeFunction(_)
            | Value::Buffer(_)
            | Value::Bytes(_)
            | Value::ByteView(_)
            | Value::ByteBuilder(_)
            | Value::BigInt(_)
            | Value::Rational(_)
            // ADR-082: the handle's contents are host-side (kind, id,
            // freed flag); there is no Zio value behind it to trace.
            | Value::OpaqueHandle(_) => {}
            Value::List(pair) => {
                let (l, t) = (&pair.items, &pair.tail);
                l.trace(visit);
                if let Some(t) = t {
                    t.trace(visit);
                }
            }
            // The parts are REAL values — a complex never contains
            // another complex, so tracing is flat, one level deep.
            Value::Complex(c) => {
                c.0.trace(visit);
                c.1.trace(visit);
            }
            Value::Vector(v) => v.trace(visit),
            Value::Map(m) => m.trace(visit),
            Value::Set(s) => s.trace(visit),
            Value::Function(f) => f.trace(visit),
            Value::Macro(m) => m.trace(visit),
            Value::Condition(c) => c.trace(visit),
            Value::Package(p) => p.trace(visit),
            Value::Object(o) => o.trace(visit),
            Value::Future(f) => f.trace(visit),
            Value::Channel(c) => c.trace(visit),
            Value::Continuation(c) => c.trace(visit),
        }
    }
}

unsafe impl Trace for Function {
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        self.env.trace(visit);
        if let Some(compiled) = &self.compiled {
            for capture in &compiled.captures {
                capture.trace(visit);
            }
        }
    }
}

unsafe impl Trace for Macro {
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        self.env.trace(visit);
        if let Some(compiled) = &self.compiled {
            for capture in &compiled.captures {
                capture.trace(visit);
            }
        }
    }
}

unsafe impl Trace for Condition {
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        self.payload.trace(visit);
    }
}

unsafe impl Trace for ObjectCell {
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        // The header's class edge is traced HERE, once, for every heap
        // object: an instance's `header.class` is a real heap edge (a
        // class-shared slot may hold an instance of that very class —
        // Class → Instance → Class), and leaving it out of the
        // accounting made the class look outside-rooted and kept the
        // whole cycle alive. The per-type `trace` impls list only
        // their own contents and must NOT repeat this edge.
        self.inner.header().class.trace(visit);
        self.inner.trace(visit);
    }
}

unsafe impl Trace for FutureCell {
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        let guard = self.slot.lock();
        // The delivered value is traced content.
        if let Some(value) = &guard.value {
            value.trace(visit);
        }
        // ADR-067: the failure rides the slot until the deref rethrows
        // it. A condition error carries a language value as its payload,
        // so that payload is traced content too — the cell is a traced
        // heap unit and the error lives inside it. The other error
        // variants hold no language value (names, messages, spans), and
        // the owner is a scheduler-local id.
        if let Some(crate::error::EvalError::Condition { condition, .. }) = &guard.error {
            condition.trace(visit);
        }
    }
}

unsafe impl Trace for ChannelPair {
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        self.queue.trace(visit);
    }
}

impl Value {
    /// Returns a human-readable type name for error messages.
    pub fn value_type(&self) -> &'static str {
        match self {
            Value::Nil => "nil",
            Value::Boolean(_) => "boolean",
            Value::Integer(_) | Value::Float(_) | Value::BigInt(_) => "number",
            Value::Rational(_) | Value::Complex(_) => "number",
            Value::String(_) => "string",
            Value::Symbol(_) => "symbol",
            Value::Keyword(_) => "keyword",
            Value::List(_) => "list",
            Value::Vector(_) => "vector",
            Value::Map(_) => "map",
            // ADR-069: the set has its own type name — `set?` and the
            // error messages call it "set", never "map".
            Value::Set(_) => "set",
            Value::Function(_) => "function",
            Value::NativeFunction(_) => "native-function",
            Value::Macro(_) => "macro",
            Value::Char(_) => "character",
            Value::Condition(_) => "condition",
            Value::Package(_) => "package",
            Value::Object(_) => "object",
            Value::Buffer(_) => "buffer",
            Value::Bytes(_) => "bytes",
            Value::ByteView(_) => "byte-view",
            Value::ByteBuilder(_) => "byte-builder",
            Value::Future(_) => "future",
            Value::Channel(_) => "channel",
            Value::Continuation(_) => "continuation",
            Value::DsRef(_) => "dsref",
            Value::OpaqueHandle(_) => "cffi-handle",
        }
    }
}

impl From<Sexp> for Value {
    fn from(s: Sexp) -> Self {
        match s {
            Sexp::Nil => Value::Nil,
            Sexp::Boolean(b) => Value::Boolean(b),
            Sexp::Integer(i, _) => Value::Integer(i),
            Sexp::BigInt(b, _) => Value::BigInt(Arc::new(b)),
            // The tower keeps integers OUT of the Rational layer: an
            // integral ratio absorbs back into the exact-integer
            // layers, whatever path built it (reader literal, syntax
            // bridge, image restore).
            Sexp::Rational(r, _) => {
                if r.is_integer() {
                    let exact = r.to_integer();
                    match num_traits::ToPrimitive::to_i64(&exact) {
                        Some(i) => Value::Integer(i),
                        None => Value::BigInt(Arc::new(exact)),
                    }
                } else {
                    Value::Rational(Arc::new(r))
                }
            }
            Sexp::Complex(a, b, _) => {
                Value::complex(Value::from((*a).clone()), Value::from((*b).clone()))
            }
            Sexp::Float(f, _) => Value::Float(f),
            Sexp::String(s, _) => Value::String(s.into()),
            Sexp::Symbol(s, _) => Value::Symbol(s.into()),
            Sexp::Keyword(k, _) => Value::Keyword(k.into()),
            Sexp::List(l, _) => Value::list(l.into_iter().map(Value::from)),
            Sexp::Dotted(l, t, _) => {
                let tail: Value = (*t).into();
                Value::dotted(l.into_iter().map(Value::from).collect(), tail)
            }
            Sexp::Vector(v, _) => Value::Vector(Arc::new(v.into_iter().map(Value::from).collect())),
            Sexp::Set(s, _) => Value::set(s.into_iter().map(Value::from)),
            Sexp::Map(m, _) => Value::Map(Arc::new(
                m.into_iter()
                    .map(|(k, v)| (Value::from(k), Value::from(v)))
                    .collect(),
            )),
            Sexp::DsRef(key, _) => Value::DsRef(key.into()),
            Sexp::Char(c, _) => Value::Char(c),
        }
    }
}

/// The Display spelling of a finite float (R-VAL-06): Rust's shortest
/// round-trip digits, always with a `.` so an integral float never
/// prints as an integer (`1.0`, never `1`); the signed zero is kept.
pub fn format_finite_float(fl: f64) -> String {
    if fl == 0.0 && fl.is_sign_negative() {
        return "-0.0".into();
    }
    let text = format!("{fl}");
    if text.contains('.') || text.contains('e') || text.contains('E') {
        text
    } else {
        format!("{text}.0")
    }
}

/// The Display spelling of a string (R-NOTA-08 / R-VAL-06): exactly the
/// escape set `unescape_string_literal` reads back, so printing round
/// trips through the reader — `\\` `\"` `\n` `\t` `\r` `\0`, every
/// other ASCII control character as `\xNN`, anything else verbatim.
pub fn write_escaped_string(f: &mut std::fmt::Formatter<'_>, s: &str) -> std::fmt::Result {
    f.write_str("\"")?;
    for c in s.chars() {
        match c {
            '\\' => f.write_str("\\\\")?,
            '"' => f.write_str("\\\"")?,
            '\n' => f.write_str("\\n")?,
            '\t' => f.write_str("\\t")?,
            '\r' => f.write_str("\\r")?,
            '\0' => f.write_str("\\0")?,
            c if (c as u32) < 0x20 || c as u32 == 0x7f => write!(f, "\\x{:02x}", c as u32)?,
            c => write!(f, "{c}")?,
        }
    }
    f.write_str("\"")
}

/// Format a string with canonical Zio escapes (R-NOTA-08 / R-VAL-06) into an
/// owned `String`.
pub fn format_escaped_string(s: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            '\0' => out.push_str("\\0"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                let _ = write!(out, "\\x{:02x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

impl std::fmt::Display for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Value::Nil => write!(f, "nil"),
            Value::Boolean(b) => write!(f, "{b}"),
            Value::Integer(i) => write!(f, "{i}"),
            Value::BigInt(b) => write!(f, "{b}"),
            // ADR-070: non-finite floats print in their dispatch reading
            // so Display stays strict round trip; finite ones always carry
            // a `.` (R-VAL-06: `1.0` never reads back as an integer).
            Value::Float(fl) if fl.is_nan() => {
                write!(f, "#f({}nan)", if fl.is_sign_negative() { "-" } else { "" })
            }
            Value::Float(fl) if fl.is_infinite() => {
                write!(f, "#f({}inf)", if fl.is_sign_negative() { "-" } else { "" })
            }
            Value::Float(fl) => write!(f, "{}", format_finite_float(*fl)),
            Value::Rational(r) => write!(f, "{r}"),
            Value::Complex(c) => write!(f, "#c({} {})", c.0, c.1),
            Value::String(s) => write_escaped_string(f, s),
            Value::Symbol(s) => write!(f, "{s}"),
            Value::Keyword(k) => write!(f, ":{k}"),
            Value::List(pair) => {
                let (l, t) = (&pair.items, &pair.tail);
                write!(f, "(")?;
                for (i, val) in l.iter().enumerate() {
                    if i > 0 {
                        write!(f, " ")?;
                    }
                    write!(f, "{val}")?;
                }
                if let Some(t) = t {
                    // The spine is non-empty by invariant, so the dot
                    // always has items before it.
                    write!(f, " . {t}")?;
                }
                write!(f, ")")
            }
            Value::Vector(v) => {
                write!(f, "[")?;
                for (i, val) in v.iter().enumerate() {
                    if i > 0 {
                        write!(f, " ")?;
                    }
                    write!(f, "{val}")?;
                }
                write!(f, "]")
            }
            Value::Map(m) => {
                // `Display` is documented as read syntax, so what it emits
                // has to read back. A `,` between entries is not a token
                // the reader produces — it turns the next key into part
                // of the previous value's form and the reparse fails.
                // One space separates entries; that is enough, and it
                // round-trips.
                write!(f, "{{")?;
                for (i, (k, v)) in m.iter().enumerate() {
                    if i > 0 {
                        write!(f, " ")?;
                    }
                    write!(f, "{k} {v}")?;
                }
                write!(f, "}}")
            }
            Value::Set(s) => {
                // ADR-097 决定 7/11: the printed form is the one Set
                // reading, `#(…)`, so a set reads back as the set it came
                // from. The members print in the order they were added,
                // which is the order the literal had.
                write!(f, "#(")?;
                for (i, val) in s.items().iter().enumerate() {
                    if i > 0 {
                        write!(f, " ")?;
                    }
                    write!(f, "{val}")?;
                }
                write!(f, ")")
            }
            Value::Function(fun) => {
                let mut parts: Vec<&str> = fun.params.iter().map(|p| p.as_str()).collect();
                if let Some(ref rest) = fun.rest_param {
                    parts.push("&rest");
                    parts.push(rest);
                }
                write!(f, "#<function ({})>", parts.join(" "))
            }
            Value::DsRef(key) => write!(f, "{key}"),
            Value::NativeFunction(nf) => write!(f, "#<native {}>", nf.name()),
            Value::Macro(m) => {
                let mut parts: Vec<&str> = m.params.iter().map(|p| p.as_str()).collect();
                if let Some(ref rest) = m.rest_param {
                    parts.push("&rest");
                    parts.push(rest);
                }
                write!(f, "#<macro {} ({})>", m.name, parts.join(" "))
            }
            Value::Char(c) => write!(f, "#\\{c}"),
            Value::Condition(c) => write!(f, "#<condition {}>", c.name),
            Value::Package(p) => write!(f, "#<package :{}>", p.name),
            Value::Object(o) => write!(f, "#<{}>", o.header().class.name),
            Value::Buffer(b) => {
                let len = b.lock().len();
                write!(f, "#<buffer len={len}>")
            }
            Value::Bytes(b) => write!(f, "#<bytes len={}>", b.len()),
            Value::ByteView(v) => write!(
                f,
                "#<byte-view len={} as=:{}>",
                v.byte_len(),
                v.elem_type.keyword_name()
            ),
            Value::ByteBuilder(b) => {
                let st = b.inner.lock();
                if st.revoked {
                    write!(f, "#<byte-builder revoked>")
                } else {
                    write!(f, "#<byte-builder len={}>", st.data.len())
                }
            }
            Value::Future(_) => write!(f, "#<future>"),
            Value::Channel(_) => write!(f, "#<channel>"),
            Value::Continuation(_) => write!(f, "#<continuation>"),
            Value::OpaqueHandle(h) => write!(f, "#<cffi-handle {} {}>", h.kind(), h.id()),
        }
    }
}
impl Value {
    /// Pretty-print this value with indentation for readability.
    pub fn pretty_print(&self, f: &mut impl std::fmt::Write, indent: usize) -> std::fmt::Result {
        match self {
            // Dotted lists ride the one-line Display form: pretty_seq owns
            // the closing paren, and an improper tail has no layout rule.
            Value::List(p) if p.tail.is_none() => pretty_seq(f, &p.items, '(', ')', indent),
            Value::Vector(v) => pretty_seq(f, v, '[', ']', indent),
            Value::Map(m) => {
                if m.is_empty() {
                    write!(f, "{{}}")
                } else if m.len() <= 3 {
                    write!(f, "{{")?;
                    for (i, (k, v)) in m.iter().enumerate() {
                        if i > 0 {
                            write!(f, " ")?;
                        }
                        k.pretty_print(f, indent + 1)?;
                        write!(f, " ")?;
                        v.pretty_print(f, indent + 1)?;
                    }
                    write!(f, "}}")
                } else {
                    writeln!(f, "{{")?;
                    for (k, v) in m.iter() {
                        write!(f, "{:indent$}", "", indent = indent + 2)?;
                        k.pretty_print(f, indent + 2)?;
                        write!(f, " ")?;
                        v.pretty_print(f, indent + 2)?;
                        writeln!(f)?;
                    }
                    write!(f, "{:indent$}}}", "", indent = indent)
                }
            }
            // ADR-069: a set pretty-prints like the map branch, with
            // the set's own brackets — `#{…}`.
            Value::Set(s) => {
                let items = s.items();
                if items.is_empty() {
                    write!(f, "#{{}}")
                } else if items.len() <= 3 {
                    write!(f, "#{{")?;
                    for (i, item) in items.iter().enumerate() {
                        if i > 0 {
                            write!(f, " ")?;
                        }
                        item.pretty_print(f, indent + 1)?;
                    }
                    write!(f, "}}")
                } else {
                    writeln!(f, "#{{")?;
                    for item in items.iter() {
                        write!(f, "{:indent$}", "", indent = indent + 2)?;
                        item.pretty_print(f, indent + 2)?;
                        writeln!(f)?;
                    }
                    write!(f, "{:indent$}}}", "", indent = indent)
                }
            }
            // Atoms: use Display
            _ => write!(f, "{self}"),
        }
    }
}

/// Shared body of the `pretty_print` List/Vector branches: identical
/// except for the bracket characters (docs/plan/history/audit-remediation.md R7).
fn pretty_seq(
    f: &mut impl std::fmt::Write,
    items: &Vector<Value>,
    open: char,
    close: char,
    indent: usize,
) -> std::fmt::Result {
    // Check if this is a "short" sequence (all atoms, ≤5 elements)
    let is_short = items.len() <= 5
        && items.iter().all(|v| {
            matches!(
                v,
                Value::Nil
                    | Value::Boolean(_)
                    | Value::Integer(_)
                    | Value::Float(_)
                    | Value::String(_)
                    | Value::Symbol(_)
                    | Value::Keyword(_)
                    | Value::Char(_)
            )
        });
    if is_short {
        write!(f, "{open}")?;
        for (i, val) in items.iter().enumerate() {
            if i > 0 {
                write!(f, " ")?;
            }
            val.pretty_print(f, indent + 1)?;
        }
        write!(f, "{close}")
    } else {
        writeln!(f, "{open}")?;
        for val in items.iter() {
            write!(f, "{:indent$}", "", indent = indent + 2)?;
            val.pretty_print(f, indent + 2)?;
            writeln!(f)?;
        }
        write!(f, "{:indent$}{close}", "", indent = indent)
    }
}

/// Check if a Value is truthy (everything except nil and false).
pub fn is_truthy(v: &Value) -> bool {
    !matches!(v, Value::Nil | Value::Boolean(false))
}

#[cfg(test)]
mod tests {
    use super::*;
    use im::vector;

    #[test]
    fn test_value_equality() {
        assert_eq!(Value::Nil, Value::Nil);
        assert_eq!(Value::Boolean(true), Value::Boolean(true));
        assert_ne!(Value::Boolean(true), Value::Boolean(false));
        assert_eq!(Value::Integer(42), Value::Integer(42));
        assert_ne!(Value::Integer(42), Value::Integer(43));
        assert_eq!(Value::Float(3.5), Value::Float(3.5));
        assert_eq!(Value::String("hello".into()), Value::String("hello".into()));
        assert_eq!(Value::Symbol("foo".into()), Value::Symbol("foo".into()));
        assert_eq!(Value::Keyword("bar".into()), Value::Keyword("bar".into()));
    }

    #[test]
    fn test_float_equality() {
        assert_eq!(Value::Float(f64::NAN), Value::Float(f64::NAN));
        // ADR-087 决定 3 / R-VAL-11: the two signed zeros are one value,
        // and a NaN is equal only to a same-bit NaN (asserted above).
        assert_eq!(Value::Float(0.0), Value::Float(-0.0));
    }

    #[test]
    fn test_collection_equality() {
        let v1 = Value::Vector(Arc::new(vector![Value::Integer(1), Value::Integer(2)]));
        let v2 = Value::Vector(Arc::new(vector![Value::Integer(1), Value::Integer(2)]));
        assert_eq!(v1, v2);

        let l1 = Value::list(vector![Value::Integer(1), Value::Integer(2)]);
        let l2 = Value::list(vector![Value::Integer(1), Value::Integer(2)]);
        assert_eq!(l1, l2);

        let mut hm1 = HashMap::new();
        hm1.insert(Value::Keyword("a".into()), Value::Integer(1));
        let m1 = Value::Map(Arc::new(hm1));
        let mut hm2 = HashMap::new();
        hm2.insert(Value::Keyword("a".into()), Value::Integer(1));
        let m2 = Value::Map(Arc::new(hm2));
        assert_eq!(m1, m2);
    }

    #[test]
    fn test_value_type() {
        assert_eq!(Value::Nil.value_type(), "nil");
        assert_eq!(Value::Integer(42).value_type(), "number");
        assert_eq!(Value::String("hi".into()).value_type(), "string");
    }

    #[test]
    fn test_truthy() {
        assert!(!is_truthy(&Value::Nil));
        assert!(!is_truthy(&Value::Boolean(false)));
        assert!(is_truthy(&Value::Boolean(true)));
        assert!(is_truthy(&Value::Integer(0)));
        assert!(is_truthy(&Value::String("".into())));
    }

    #[test]
    fn test_from_sexp() {
        let s = Sexp::List(
            vector![
                Sexp::Symbol("+".into(), None),
                Sexp::Integer(1, None),
                Sexp::Integer(2, None),
            ],
            None,
        );
        let v: Value = s.into();
        assert_eq!(
            v,
            Value::list(vector![
                Value::Symbol("+".into()),
                Value::Integer(1),
                Value::Integer(2)
            ])
        );
    }

    #[test]
    fn test_dotted_normalization() {
        // ADR-053 invariants: Nil tails strip, List tails flatten, empty
        // spines collapse, and the printed form is the dotted syntax.
        let a = Value::Symbol("a".into());
        let b = Value::Symbol("b".into());
        let c = Value::Symbol("c".into());
        // (a . nil) ≡ (a)
        assert_eq!(
            Value::dotted(vector![a.clone()], Value::Nil),
            Value::list([a.clone()])
        );
        // (a . (b . c)) ≡ (a b . c)
        let inner = Value::dotted(vector![b.clone()], c.clone());
        assert_eq!(
            Value::dotted(vector![a.clone()], inner),
            Value::List(Arc::new(crate::ListPair {
                items: Arc::new(vector![a.clone(), b.clone()]),
                tail: Some(c.clone()),
            }))
        );
        // (a . (b)) ≡ (a b)
        let proper_b = Value::list([b.clone()]);
        assert_eq!(
            Value::dotted(vector![a.clone()], proper_b),
            Value::list([a.clone(), b.clone()])
        );
        // Empty spine with atom tail IS the tail: (append nil 5) → 5.
        let five = Value::Integer(5);
        assert_eq!(Value::dotted(Vector::new(), five.clone()), five);
        // Display: (a b . c)
        let dotted = Value::dotted(vector![a, b], c);
        assert_eq!(dotted.to_string(), "(a b . c)");
        // Equality and hashing: distinct chains differ.
        let x = Value::dotted(vector![Value::Integer(1)], Value::Keyword("t".into()));
        let y = Value::list([Value::Integer(1)]);
        assert_ne!(x, y);
    }

    #[test]
    fn test_nil_is_empty_list() {
        // CL '() = nil: the empty proper list IS nil, list? is true for
        // it, and list_args yields the empty argument sequence.
        assert_eq!(Value::list(Vec::<Value>::new()), Value::Nil);
        assert!(Value::Nil.is_proper_list());
        assert_eq!(
            Value::Nil.list_args(),
            Some(Vec::<Value>::new()),
            "nil carries the empty argument sequence"
        );
        assert_eq!(Value::Nil.to_string(), "nil");
    }

    #[test]
    fn test_rational_complex_repr() {
        use num_bigint::BigInt;
        use num_rational::Ratio;
        let half = Value::Rational(Arc::new(Ratio::new(BigInt::from(1), BigInt::from(2))));
        assert_eq!(half.to_string(), "1/2");
        let one = Value::Rational(Arc::new(Ratio::new(BigInt::from(2), BigInt::from(2))));
        // NOTE: Value::Rational must never hold an integral ratio — the
        // numeric layer absorbs those; the Display just prints 1 here.
        assert_eq!(one.to_string(), "1");
        let c = Value::Complex(Arc::new((Value::Integer(1), Value::Integer(2))));
        assert_eq!(c.to_string(), "#c(1 2)");
        assert_eq!(c.value_type(), "number");
    }

    #[test]
    fn test_nativefn_eq_hash() {
        let a = NativeFn::new("test", |_, _| Ok(Value::Nil));
        let b = NativeFn::new("test", |_, _| Ok(Value::Nil));
        assert_ne!(a, b);
        assert_eq!(a, a);
    }

    #[test]
    fn test_object_clone_shares_the_cell_and_distinct_instances_differ() {
        let class = Gc::new(crate::zos::object::Class {
            version: None,
            name: "point".into(),
            superclasses: Vec::new(),
            slots: Vec::new(),
            cpl: vec!["point".into()],
            shared: Default::default(),
            doc: Default::default(),
            metaclass: Default::default(),
            sealed: false,
        });
        let a = Value::Object(Gc::new(ObjectCell::new(Box::new(ZosInstance::new(
            class.clone(),
        )))));
        let b = a.clone();
        let c = Value::Object(Gc::new(ObjectCell::new(Box::new(ZosInstance::new(class)))));
        // ADR-087 决定 3 (retires the ADR-031 anonymous deep copy): the
        // object cell IS the instance's identity, so a clone is an alias
        // of the same live object — one Gc cell, one identity.
        assert_eq!(a, b, "a clone is the same instance");
        let (Value::Object(x), Value::Object(y)) = (&a, &b) else {
            panic!("object values expected");
        };
        assert!(crate::gc::ptr_eq(x, y), "clone shares the cell");
        assert_eq!(x.cell_id(), y.cell_id());
        // Two independently constructed instances never share an
        // identity, even under the same class with the same slot state.
        assert_ne!(a, c, "distinct instances are distinct identities");
        let (Value::Object(x), Value::Object(z)) = (&a, &c) else {
            panic!("object values expected");
        };
        assert!(!crate::gc::ptr_eq(x, z));
        assert_ne!(x.cell_id(), z.cell_id());
    }
}

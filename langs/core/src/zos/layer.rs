//! ADR-089 决定 2（轨道 B）：动态 =Layer= 装配。
//!
//! A layer is a named, first-class behavior scope. `defmethod … :in L`
//! hangs a specialized method into L's *own* method table — the generic
//! function's base table is never touched (基础 GF 隔离). `with-layers`
//! activates a layer set for the dynamic extent of its body; layers
//! listed later win over earlier ones (后列优先，同构于嵌套), and
//! `without-layers :all` is a barrier frame that masks every layer
//! inherited from outside while layers activated inside it still stack
//! on the cleared base.
//!
//! Dynamic-state boundary (this slice): the activation chain lives on
//! the evaluation context (see `EvalEngine::push_layer_frame`), never in
//! a thread-local "current layer" global — the active set is read at
//! dispatch time through the engine handle, so GC, fiber, pause and
//! exception re-entry see one consistent snapshot. Fiber inheritance and
//! delimited-continuation slicing of these increments ride the ADR-088
//! Fluid chain and are the VM dynamic-frame slot's work (the data
//! contract is `LayerFrame` below).
//!
//! Every layer is interned to a process-unique `u32`; the *active set*
//! is interned to a `u32` too (empty set = 0), so a layer-free GF call
//! needs exactly one zero comparison and no allocation.

use crate::error::EvalError;
use crate::gc::Gc;
use crate::value::Value;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Mutex;

// ── Layer identity ─────────────────────────────────────────────────

/// Definition-time record of one layer. Plain data — no GC edges.
#[derive(Debug, Clone)]
struct LayerRecord {
    name: String,
    /// Super layers in declaration order (earlier = higher priority).
    supers: Vec<u32>,
}

/// Per-session Layer registry (ADR-009 D1: zero implicit process-global
/// mutable state across independent runtime sessions).
#[derive(Debug, Default)]
pub struct LayerRegistry {
    layers: HashMap<u32, LayerRecord>,
    /// Interned active-layer sets: canonical priority-ordered id list →
    /// set id. The empty list is never interned (its id is the fixed 0).
    sets: HashMap<Vec<u32>, u32>,
    next_layer: u32,
    next_set: u32,
}

impl LayerRegistry {
    pub fn new() -> Self {
        Self::default()
    }
}

/// Fallback registry used only by standalone unit tests that invoke
/// layer helpers outside any `EvalContext`.
static FALLBACK_REGISTRY: std::sync::LazyLock<Mutex<LayerRegistry>> =
    std::sync::LazyLock::new(|| Mutex::new(LayerRegistry::new()));

thread_local! {
    static ACTIVE_REGISTRY: RefCell<Option<Rc<RefCell<LayerRegistry>>>> = const { RefCell::new(None) };
}

/// RAII guard binding an `EvalContext`'s session-exclusive `LayerRegistry`
/// for the duration of an evaluation or VM run (ADR-009 D1).
pub struct ScopedLayerRegistry {
    prev: Option<Rc<RefCell<LayerRegistry>>>,
}

impl ScopedLayerRegistry {
    pub fn enter(registry: Rc<RefCell<LayerRegistry>>) -> Self {
        let prev = ACTIVE_REGISTRY.with(|slot| slot.borrow_mut().replace(registry));
        ScopedLayerRegistry { prev }
    }
}

impl Drop for ScopedLayerRegistry {
    fn drop(&mut self) {
        let prev = self.prev.take();
        ACTIVE_REGISTRY.with(|slot| {
            *slot.borrow_mut() = prev;
        });
    }
}

fn with_registry<R>(f: impl FnOnce(&mut LayerRegistry) -> R) -> R {
    ACTIVE_REGISTRY.with(|slot| {
        if let Some(rc) = slot.borrow().clone() {
            let mut reg = rc.borrow_mut();
            return f(&mut reg);
        }
        let mut reg = FALLBACK_REGISTRY.lock().expect("layer registry poisoned");
        f(&mut reg)
    })
}

/// Register a freshly defined layer and return its interned id.
pub fn define_layer(name: String, supers: Vec<u32>) -> u32 {
    with_registry(|registry| {
        registry.next_layer += 1;
        let id = registry.next_layer;
        registry.layers.insert(id, LayerRecord { name, supers });
        id
    })
}

/// The definition-time name of a layer id.
pub fn layer_name(id: u32) -> Option<String> {
    with_registry(|registry| registry.layers.get(&id).map(|record| record.name.clone()))
}

/// Intern a canonical priority-ordered layer-id set. The empty set is
/// the fixed id 0 and never enters the table (the layer-free fast path
/// stays a plain zero comparison).
pub fn intern_set(order: &[u32]) -> u32 {
    if order.is_empty() {
        return 0;
    }
    with_registry(|registry| {
        if let Some(id) = registry.sets.get(order) {
            return *id;
        }
        registry.next_set += 1;
        let id = registry.next_set;
        registry.sets.insert(order.to_vec(), id);
        id
    })
}

// ── Activation increments ──────────────────────────────────────────

/// One activation increment pushed by `with-layers` / `without-layers`.
/// Freezable by construction (`Clone`, no GC edges): the Fluid-chain
/// slot can freeze, fiber-inherit, and continuation-slice these frames
/// without a representation change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LayerFrame {
    /// `(with-layers [L1 L2 …])` — activates the named layers; later
    /// entries win (同构于嵌套).
    Activate { ids: Vec<u32> },
    /// `(without-layers [L1 …])` — masks the named layers out of the
    /// inherited chain.
    Mask { ids: Vec<u32> },
    /// `(without-layers :all)` — the barrier frame: masks every layer
    /// inherited from outside; layers activated inside still stack on
    /// the cleared base.
    MaskAll,
}

/// The folded active layer set, snapshotted at activation changes and
/// read once per dispatch. Holds only `u32`s — no GC edges, cheap to
/// pin for the duration of an in-flight call.
#[derive(Debug, Clone)]
pub struct ActiveLayers {
    /// Interned set id of [`order`](Self::order); 0 = empty.
    pub id: u32,
    /// Expanded priority order (index 0 = highest priority): each
    /// directly activated layer followed by its inherited supers,
    /// duplicates resolved to the first (highest-priority) occurrence.
    pub order: Vec<u32>,
    /// The directly activated layers (priority order, before
    /// inheritance expansion) — what `(active-layers)` reports.
    pub direct: Vec<u32>,
}

impl ActiveLayers {
    /// The layer-free base snapshot (interned id 0).
    pub fn empty() -> std::rc::Rc<ActiveLayers> {
        std::rc::Rc::new(ActiveLayers {
            id: 0,
            order: Vec::new(),
            direct: Vec::new(),
        })
    }
}

/// The folded result of an activation chain: the directly activated
/// layers in priority order, plus the layer identities that inheritance
/// must not reach.
#[derive(Debug, Clone, Default)]
pub struct LayerFold {
    /// Directly activated layer ids, highest priority first.
    pub direct: Vec<u32>,
    /// Layer ids excluded from INHERITANCE expansion. A layer masked
    /// this way can still be activated explicitly (an explicit
    /// activation wins over an earlier mask), but it is never pulled in
    /// as the super layer of another layer.
    pub masked: Vec<u32>,
}

/// Fold the activation chain (outermost frame first) into the directly
/// activated layer ids in priority order.
///
/// The increments apply OUTER → INNER, in that order:
///
/// * `Activate { ids }` — the frame's list is applied in list order and
///   each id is PREPENDED, so a later list entry outranks an earlier one
///   (后列优先) and an inner frame outranks an outer one — the nesting
///   equivalence `(with-layers [A B])` ≡ `(with-layers [A] { (with-layers
///   [B]) })`.
/// * `Mask { ids }` — the named layers leave the accumulated set AND are
///   excluded from inheritance expansion, so an explicitly masked layer
///   cannot re-enter through a super-layer relation. A later explicit
///   activation of the same layer wins again (the mask is not sticky
///   against an explicit activation).
/// * `MaskAll` — the barrier frame: every layer accumulated so far
///   leaves the set and is excluded from inheritance expansion. Layers
///   activated INSIDE the barrier still stack on the cleared base — the
///   barrier masks what was inherited, not what comes later.
pub fn fold(frames: &[LayerFrame]) -> LayerFold {
    let mut fold = LayerFold::default();
    for frame in frames {
        match frame {
            LayerFrame::Activate { ids } => {
                for id in ids {
                    fold.direct.retain(|active| active != id);
                    fold.direct.insert(0, *id);
                }
            }
            LayerFrame::Mask { ids } => {
                for id in ids {
                    if !fold.masked.contains(id) {
                        fold.masked.push(*id);
                    }
                    fold.direct.retain(|active| active != id);
                }
            }
            LayerFrame::MaskAll => {
                for id in &fold.direct {
                    if !fold.masked.contains(id) {
                        fold.masked.push(*id);
                    }
                }
                fold.direct.clear();
            }
        }
    }
    fold
}

/// Fold the activation chain into the directly activated layer ids in
/// priority order (the `direct` half of [`fold`]).
pub fn fold_direct(frames: &[LayerFrame]) -> Vec<u32> {
    fold(frames).direct
}

/// Fold a chain of increments (outermost first) into the frozen active
/// snapshot the dispatcher reads. `None` for an empty chain — the
/// layer-free base path interns and allocates nothing.
pub fn snapshot(frames: &[LayerFrame]) -> Option<std::rc::Rc<ActiveLayers>> {
    if frames.is_empty() {
        return None;
    }
    let fold = fold(frames);
    let order = expand_layers(&fold.direct, &fold.masked);
    Some(std::rc::Rc::new(ActiveLayers {
        id: intern_set(&order),
        order,
        direct: fold.direct,
    }))
}

/// Expand directly activated layers with inheritance: each layer is
/// followed by its super layers (depth-first, declaration order), with
/// duplicates resolved to the first (highest-priority) occurrence.
///
/// A masked layer never enters through INHERITANCE — a super layer that
/// was masked stays out even when another layer inherits it. A directly
/// activated layer is never dropped by the mask (an explicit activation
/// wins); the mask only stops the inheritance pull.
pub fn expand_layers(direct: &[u32], masked: &[u32]) -> Vec<u32> {
    fn push(id: u32, masked: &[u32], out: &mut Vec<u32>) {
        if out.contains(&id) {
            return;
        }
        out.push(id);
        let supers = with_registry(|registry| {
            registry
                .layers
                .get(&id)
                .map(|record| record.supers.clone())
                .unwrap_or_default()
        });
        for super_id in supers {
            if masked.contains(&super_id) {
                continue;
            }
            push(super_id, masked, out);
        }
    }
    let mut out = Vec::new();
    for id in direct {
        push(*id, masked, &mut out);
    }
    out
}

// ── Runtime object form ────────────────────────────────────────────

/// A ZosObject wrapper for a layer definition so it can be stored as
/// `Value::Object` and bound by `deflayer` (first-class layer objects,
/// ADR-089). A layer carries identity only — its methods live in the
/// generic functions it specializes, keyed by its interned id.
#[derive(Debug, Clone)]
pub struct LayerObject {
    pub header: crate::zos::object::ObjectHeader,
    pub id: u32,
    pub name: String,
}

impl LayerObject {
    pub fn new(id: u32, name: String) -> Self {
        LayerObject {
            header: crate::zos::object::ObjectHeader {
                class: Gc::new(crate::zos::object::Class {
                    version: None,
                    shared: Default::default(),
                    metaclass: Default::default(),
                    sealed: false,
                    doc: Default::default(),
                    name: "Layer".into(),
                    superclasses: Vec::new(),
                    slots: Vec::new(),
                    cpl: vec!["Layer".into()],
                }),
                flags: crate::zos::object::ObjectFlags::MUTABLE,
                // ADR-087 决定 3: a layer is an object with its own
                // identity, like a generic function.
                identity: Some(crate::value::next_object_identity()),
                persistent_id: None,
            },
            id,
            name,
        }
    }

    /// The interned layer id of a layer value, typed failure otherwise.
    pub fn layer_id(value: &Value) -> Result<u32, EvalError> {
        let Value::Object(object) = value else {
            return Err(EvalError::type_error("layer", value.value_type()));
        };
        object
            .inner()
            .as_any()
            .downcast_ref::<LayerObject>()
            .map(|layer| layer.id)
            .ok_or_else(|| {
                EvalError::type_error("layer", object.inner().header().class.name.clone())
            })
    }
}

impl crate::zos::object::ZosObject for LayerObject {
    fn header(&self) -> &crate::zos::object::ObjectHeader {
        &self.header
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
    fn clone_box(&self) -> Box<dyn crate::zos::object::ZosObject> {
        Box::new(self.clone())
    }
    fn trace(&self, _visit: &mut dyn FnMut(usize)) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_set_interns_to_zero_without_entering_the_table() {
        assert_eq!(intern_set(&[]), 0);
        assert_eq!(intern_set(&[]), 0);
    }

    #[test]
    fn later_list_entries_win_and_inner_frames_outrank_outer_ones() {
        let a = define_layer("A".into(), vec![]);
        let b = define_layer("B".into(), vec![]);
        // with-layers [A B] ≡ nested A { B { } } → B wins.
        let frames = vec![LayerFrame::Activate { ids: vec![a, b] }];
        assert_eq!(fold_direct(&frames), vec![b, a]);
    }

    #[test]
    fn mask_all_clears_inherited_layers_but_not_inner_activations() {
        let outer = define_layer("Outer".into(), vec![]);
        let inner = define_layer("Inner".into(), vec![]);
        let frames = vec![
            LayerFrame::Activate { ids: vec![outer] },
            LayerFrame::MaskAll,
            LayerFrame::Activate { ids: vec![inner] },
        ];
        assert_eq!(fold_direct(&frames), vec![inner]);
    }

    #[test]
    fn an_inner_mask_all_hides_the_outer_layer() {
        let outer = define_layer("Outer2".into(), vec![]);
        let frames = vec![
            LayerFrame::Activate { ids: vec![outer] },
            LayerFrame::MaskAll,
        ];
        assert_eq!(fold_direct(&frames), Vec::<u32>::new());
    }

    #[test]
    fn a_named_mask_removes_only_the_named_layers() {
        let a = define_layer("A2".into(), vec![]);
        let b = define_layer("B2".into(), vec![]);
        let frames = vec![
            LayerFrame::Activate { ids: vec![a, b] },
            LayerFrame::Mask { ids: vec![a] },
        ];
        assert_eq!(fold_direct(&frames), vec![b]);
    }

    #[test]
    fn an_explicit_activation_after_a_mask_wins_again() {
        let a = define_layer("A3".into(), vec![]);
        let frames = vec![
            LayerFrame::Activate { ids: vec![a] },
            LayerFrame::Mask { ids: vec![a] },
            LayerFrame::Activate { ids: vec![a] },
        ];
        assert_eq!(fold_direct(&frames), vec![a]);
    }

    #[test]
    fn inheritance_expands_supers_with_own_methods_first() {
        let parent = define_layer("Parent".into(), vec![]);
        let child = define_layer("Child".into(), vec![parent]);
        let expanded = expand_layers(&[child], &[]);
        assert_eq!(expanded, vec![child, parent]);
        // A duplicate super keeps its first (highest-priority) occurrence.
        let expanded2 = expand_layers(&[parent, child], &[]);
        assert_eq!(expanded2, vec![parent, child]);
    }

    #[test]
    fn a_masked_super_does_not_enter_through_inheritance() {
        let parent = define_layer("Parent2".into(), vec![]);
        let child = define_layer("Child2".into(), vec![parent]);
        let expanded = expand_layers(&[child], &[parent]);
        assert_eq!(expanded, vec![child]);
    }

    #[test]
    fn layer_registry_isolates_independent_sessions() {
        let reg_a = Rc::new(RefCell::new(LayerRegistry::new()));
        let reg_b = Rc::new(RefCell::new(LayerRegistry::new()));

        let id_a = {
            let _guard = ScopedLayerRegistry::enter(Rc::clone(&reg_a));
            let id = define_layer("SessionA".into(), vec![]);
            assert_eq!(layer_name(id).as_deref(), Some("SessionA"));
            id
        };
        {
            let _guard = ScopedLayerRegistry::enter(Rc::clone(&reg_b));
            // Independent session starts fresh and cannot see SessionA's layer.
            assert_eq!(layer_name(id_a), None);
            let id_b = define_layer("SessionB".into(), vec![]);
            assert_eq!(id_b, id_a);
            assert_eq!(layer_name(id_b).as_deref(), Some("SessionB"));
        }
        {
            let _guard = ScopedLayerRegistry::enter(Rc::clone(&reg_a));
            assert_eq!(layer_name(id_a).as_deref(), Some("SessionA"));
        }
    }
}

//! Traced heap: `Gc<T>` handles over a per-thread-instance registry with a
//! mark-sweep collector for unreachable cycles (ADR-031, the WP-05 heap).
//!
//! Strong references keep objects alive exactly like `Rc`/`Arc` did: a
//! dropped last handle frees immediately, `Clone` is `O(1)`, and values may
//! escape their creating context (`RunResult.value` keeps the heap alive via
//! the handle's heap reference). What reference counting cannot do — break
//! unreachable cycles (a closure closing over the scope that defines it, ZOS
//! instances referencing each other) — the collector does: periodically it
//! splits every tracked cell's strong count into references coming from
//! other cells of the same heap versus references from outside (Rust stack
//! locals, `EvalContext` fields, native closures, other heaps). Cells with
//! no outside reference and no path from any such cell are garbage, swept,
//! and returned to the registry.
//!
//! Two soundness rules follow, and both are structural:
//!
//! 1. **Cycle-capable storage must be heap cells.** A `Gc` handle inside a
//!    plain Rust container (an `Arc`, a struct field) looks like an outside
//!    reference and pins its target. Mutable shared structures that values
//!    can reach back into — environments, binding cells, ZOS objects, generic
//!    functions, classes — are therefore `Gc` cells, not `Rc`/`Arc`.
//!    Containers that legitimately root (native closures, registries,
//!    context fields) keep their handles as outside references on purpose.
//! 2. **`Trace` visits direct children only.** An implementation walks
//!    transparent containers and emits each direct `Gc` handle's cell
//!    address, never descending into a handle's target — the collector walks
//!    that itself. A missed child leaks conservatively; a visited non-child
//!    is the only way to corrupt memory, which is why the trait is `unsafe`
//!    and implementations live next to the types they trace.
//!
//! The heap is owned by the runtime instance: one registry per thread,
//! created on first allocation. Nested contexts on a thread (module loading)
//! share it; cross-thread value transfer stays forbidden (`Gc` is `!Send`,
//! like the `Value` it backs). Collection epochs are global, so marks from
//! one heap never collide with another heap's later collection view; a cell
//! referenced from another heap is conservatively kept by its outside
//! reference and re-derived by its owner's next collection.

use std::alloc::{Layout, dealloc};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::ptr::NonNull;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

// ADR-076/077: espidf (riscv32imc) has no AtomicU64 in std.
#[cfg(target_os = "espidf")]
use portable_atomic::AtomicU64;
#[cfg(not(target_os = "espidf"))]
use std::sync::atomic::AtomicU64;

// Set while tracing encounters a `RefCell`/`Mutex` it cannot read: the
// collection runs at an allocation inside that borrow, so the collection
// is deferred (see `collect`). Cleared at every collection start.
thread_local! {
    static TRACE_CONTENDED: Cell<bool> = const { Cell::new(false) };
}

/// Global collection epoch. Any collection marks with a fresh epoch, so a
/// cell marked while collecting heap A never looks marked to heap B's later
/// collection.
static COLLECT_EPOCH: AtomicU64 = AtomicU64::new(1);

/// Every cell carries this header before its value.
struct CellHeader {
    /// Owning heap pointer; one `Rc<Heap>` strong count is held per live cell
    /// (incremented in `Gc::in_heap`, decremented in `ErasedCell::dealloc`) so
    /// every `Gc<T>` handle stays a single 8-byte pointer (`size_of::<Value>() == 16`).
    heap: *const Heap,
    strong: Cell<usize>,
    /// Epoch of the last mark that reached this cell.
    epoch: Cell<u64>,
    /// Collection scratch: references to this cell from other cells of the
    /// same heap. `strong - incoming` is the outside-reference count.
    incoming: Cell<usize>,
    /// Scheduled for sweep; its value may already be dropped. Live handles
    /// to a dead cell cannot exist (that is what "unreachable" means), so
    /// the flag only guards handle drops during sweeping.
    dead: Cell<bool>,
    /// Value type name, for heap composition diagnostics only.
    type_name: &'static str,
}

/// Type-erased cell stored in the registry. The `Box` owns the header and
/// the value; dropping it drops both and frees the allocation — which is
/// why sweeping drops values through [`ErasedCell::drop_contents`] first
/// and releases memory through [`ErasedCell::dealloc`] only afterwards.
trait ErasedCell {
    fn header(&self) -> &CellHeader;
    /// Enumerate the addresses of cells this cell's value directly
    /// references. Cross-heap targets are reported too; the collector
    /// filters them by registry lookup.
    fn trace_contents(&self, visit: &mut dyn FnMut(usize));
    /// Drop the value inside the cell, leaving the header allocated.
    fn drop_contents(&mut self);
    /// Free the cell's memory. The value must already be dropped.
    fn dealloc(self: Box<Self>);
}

struct GcCell<T: ?Sized + Trace> {
    header: CellHeader,
    value: T,
}

impl<T: ?Sized + Trace> ErasedCell for GcCell<T> {
    fn header(&self) -> &CellHeader {
        &self.header
    }
    fn trace_contents(&self, visit: &mut dyn FnMut(usize)) {
        self.value.trace(visit);
    }
    fn drop_contents(&mut self) {
        // Safety: the value is valid and dropped exactly once; the header
        // (plain cells) needs no drop and stays allocated for `dealloc`.
        unsafe {
            std::ptr::drop_in_place(std::ptr::addr_of_mut!((*std::ptr::from_mut(self)).value));
        }
    }
    fn dealloc(self: Box<Self>) {
        let heap_ptr = self.header.heap;
        let ptr = Box::into_raw(self);
        // Safety: allocated by `Box::new(GcCell { .. })` with the global
        // allocator; the value was already dropped via `drop_contents`.
        // Decrement the per-cell `Rc<Heap>` count AFTER freeing the cell.
        unsafe {
            let layout = Layout::for_value(&*ptr);
            dealloc(std::ptr::from_mut(&mut *ptr).cast(), layout);
            Rc::decrement_strong_count(heap_ptr);
        }
    }
}

/// The collector contract: see the module docs. Implementors visit each
/// direct `Gc` child's cell address and do not descend into targets.
///
/// # Safety
///
/// Implementors must pass every directly held `Gc` child's cell address to
/// `visit`. Omitting a child under-counts that child's incoming references,
/// so the cell is conservatively retained — a leak, never a dangling free
/// (ADR-031: "遗漏只导致保守泄漏，不产生悬垂"). Passing a non-child address
/// over-counts incoming references and can free a live cell — that is the
/// memory-safety hazard which makes this trait `unsafe`. `visit` must only
/// observe addresses; retaining the visited cells is the collector's decision.
pub unsafe trait Trace {
    fn trace(&self, visit: &mut dyn FnMut(usize));
}

/// Immutable statistics for the owning heap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeapStats {
    /// Cells currently registered (allocated and not yet freed).
    pub live_cells: usize,
    /// Cells allocated since heap creation.
    pub total_allocated: usize,
    /// Cells freed by the sweep collector (not by ordinary refcount drops).
    pub total_collected: usize,
    /// Completed collections.
    pub collections: usize,
}

/// One runtime instance's traced heap. Owned collectively by the `Gc`
/// handles into it (each carries an `Rc<Heap>`), created lazily per thread.
pub struct Heap {
    cells: RefCell<HashMap<usize, Box<dyn ErasedCell>>>,
    total_allocated: AtomicUsize,
    total_collected: AtomicUsize,
    collections: AtomicUsize,
    allocations_since_collect: Cell<usize>,
    /// Cell count that sizes the next automatic collection trigger.
    collect_trigger: Cell<usize>,
    /// Reentrancy guard: sweeping drops handles; none of those drops
    /// allocate, but a `Gc::new` from a `Drop` impl must not re-enter.
    collecting: Cell<bool>,
    /// Automatic collection on allocation thresholds. Contract tests turn
    /// this off to control exactly when a collection runs.
    auto_collect: Cell<bool>,
}

impl Heap {
    fn new() -> Self {
        Heap {
            cells: RefCell::new(HashMap::new()),
            total_allocated: AtomicUsize::new(0),
            total_collected: AtomicUsize::new(0),
            collections: AtomicUsize::new(0),
            allocations_since_collect: Cell::new(0),
            collect_trigger: Cell::new(1024),
            collecting: Cell::new(false),
            auto_collect: Cell::new(true),
        }
    }

    pub fn stats(&self) -> HeapStats {
        HeapStats {
            live_cells: self.cells.borrow().len(),
            total_allocated: self.total_allocated.load(Ordering::Relaxed),
            total_collected: self.total_collected.load(Ordering::Relaxed),
            collections: self.collections.load(Ordering::Relaxed),
        }
    }

    pub fn set_auto_collect(&self, on: bool) {
        self.auto_collect.set(on);
    }

    /// Live cell counts by value type name. A diagnostics view for
    /// lifecycle contracts and host dashboards; not a language surface.
    pub fn live_cell_types(&self) -> Vec<(&'static str, usize)> {
        let mut counts: std::collections::HashMap<&'static str, usize> =
            std::collections::HashMap::new();
        for cell in self.cells.borrow().values() {
            *counts.entry(cell.header().type_name).or_insert(0) += 1;
        }
        let mut counts: Vec<(&'static str, usize)> = counts.into_iter().collect();
        counts.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
        counts
    }

    /// Run a collection now, regardless of thresholds.
    pub fn collect(&self) {
        if self.collecting.replace(true) {
            return;
        }
        let epoch = COLLECT_EPOCH.fetch_add(1, Ordering::Relaxed);
        let _ = TRACE_CONTENDED.try_with(|c| c.set(false));
        // 1. Reference accounting: for every cell, count references arriving
        //    from other cells of this heap. `strong - incoming` is the
        //    outside-reference count (Rust storage, foreign heaps).
        let cells = self.cells.borrow();
        for cell in cells.values() {
            cell.header().incoming.set(0);
        }
        for cell in cells.values() {
            cell.trace_contents(&mut |addr| {
                if let Some(target) = cells.get(&addr) {
                    let incoming = target.header().incoming.get();
                    target.header().incoming.set(incoming + 1);
                }
            });
        }
        if TRACE_CONTENDED.try_with(Cell::get).unwrap_or(false) {
            // A cell was borrowed at this safe point; its children could
            // not be seen, so no sweep decision this round is sound. The
            // epoch is spent (the next collection takes a fresh one) and
            // nothing was freed.
            self.collecting.set(false);
            return;
        }
        // 2. Mark from outside-rooted cells. Everything reachable from Rust
        //    storage or another heap stays alive; the rest are cycle members.
        let mut worklist: Vec<usize> = Vec::new();
        for (addr, cell) in cells.iter() {
            let header = cell.header();
            if header.strong.get() > header.incoming.get() {
                header.epoch.set(epoch);
                worklist.push(*addr);
            }
        }
        while let Some(addr) = worklist.pop() {
            cells[&addr].trace_contents(&mut |child| {
                if let Some(target) = cells.get(&child) {
                    let header = target.header();
                    if header.epoch.get() != epoch {
                        header.epoch.set(epoch);
                        worklist.push(child);
                    }
                }
            });
        }
        drop(cells);
        if TRACE_CONTENDED.try_with(Cell::get).unwrap_or(false) {
            self.collecting.set(false);
            return;
        }
        // 3. Sweep: unmarked cells with no outside references are garbage.
        //    Unmarked cells that *do* have outside references are kept —
        //    their holders are not visible to this heap's accounting (Rust
        //    stack locals, native captures), and dropping them would dangle
        //    those holders.
        let drained: Vec<(usize, Box<dyn ErasedCell>)> = self.cells.borrow_mut().drain().collect();
        let mut kept: HashMap<usize, Box<dyn ErasedCell>> = HashMap::with_capacity(drained.len());
        let mut swept: Vec<Box<dyn ErasedCell>> = Vec::new();
        let mut freed = 0usize;
        for (addr, cell) in drained {
            let header = cell.header();
            if header.epoch.get() != epoch && header.strong.get() == header.incoming.get() {
                header.dead.set(true);
                freed += 1;
                swept.push(cell);
            } else {
                kept.insert(addr, cell);
            }
        }
        *self.cells.borrow_mut() = kept;
        // 4. Drop every swept value while all headers are still allocated:
        //    one cell's contents may reference another swept cell, and the
        //    header decrements must see live memory. Handle drops inside
        //    swept values skip the registry through the dead flag; a handle
        //    to a live (marked or cross-heap) cell whose count reaches zero
        //    here is garbage with exactly one outside referent gone, and
        //    takes the ordinary refcount free path.
        self.total_collected.fetch_add(freed, Ordering::Relaxed);
        self.collections.fetch_add(1, Ordering::Relaxed);
        let mut swept = swept;
        for cell in swept.iter_mut() {
            cell.drop_contents();
        }
        // 5. Release memory now that every swept value is dropped. The
        //    boxes' default `Drop` would run the value's destructor a
        //    second time, so release through `dealloc`, which skips it.
        for cell in swept {
            cell.dealloc();
        }
        self.collecting.set(false);
        self.collect_trigger
            .set(std::cmp::max(1024, self.cells.borrow().len() * 2));
        self.allocations_since_collect.set(0);
    }

    fn erase(&self, addr: usize) {
        // Take the box out under the borrow, then release the borrow
        // BEFORE dropping it: dropping the box drops the value, whose
        // handles may free further cells — a recursive `erase` must not
        // find this map's borrow still held.
        let removed = self.cells.borrow_mut().remove(&addr);
        drop(removed);
    }

    fn maybe_collect(&self) {
        if self.auto_collect.get()
            && !self.collecting.get()
            && self.allocations_since_collect.get() >= self.collect_trigger.get()
        {
            self.collect();
        }
    }
}

struct ThreadHeap(Rc<Heap>);

impl Drop for ThreadHeap {
    fn drop(&mut self) {
        // Dropping a swept cell can release an opaque native root into
        // another cycle that this sweep had already marked. Keep collecting
        // while each pass frees cells, stopping at any remaining host roots.
        let mut live = self.0.cells.borrow().len();
        while live != 0 {
            self.0.collect();
            let remaining = self.0.cells.borrow().len();
            if remaining >= live {
                break;
            }
            live = remaining;
        }
    }
}

thread_local! {
    /// The current thread's runtime instance heap. Created on first
    /// allocation; every `Gc::new` on the thread allocates here.
    static THREAD_HEAP: ThreadHeap = ThreadHeap(Rc::new(Heap::new()));
}

/// Run `f` with this thread's runtime instance heap.
pub fn with_thread_heap<R>(f: impl FnOnce(&Heap) -> R) -> R {
    THREAD_HEAP.with(|heap| f(&heap.0))
}

/// Force a collection on this thread's heap. Contract tests and hosts use
/// this to make reclamation observable at a chosen point.
pub fn force_collect() {
    with_thread_heap(|heap| heap.collect());
}

/// Statistics for this thread's runtime instance heap.
pub fn thread_heap_stats() -> HeapStats {
    with_thread_heap(|heap| heap.stats())
}

/// Live cell type composition on this thread's heap.
pub fn thread_heap_cell_types() -> Vec<(&'static str, usize)> {
    with_thread_heap(|heap| heap.live_cell_types())
}

/// A traced heap handle. Cloning increments the strong count (the clone is
/// `O(1)` and shares the target, like `Arc`); dropping the last handle frees
/// the cell immediately. Unreachable cycles are reclaimed by the collector.
pub struct Gc<T: ?Sized + Trace + 'static> {
    /// The cell. Points at the header (which carries the owning `*const Heap`);
    /// for sized `T`, `size_of::<Gc<T>>() == 8`.
    cell: NonNull<GcCell<T>>,
    _not_send_sync: std::marker::PhantomData<Rc<Heap>>,
}

impl<T: ?Sized + Trace + 'static> Gc<T> {
    #[inline]
    fn cell_addr(&self) -> usize {
        std::ptr::from_ref::<GcCell<T>>(unsafe { self.cell.as_ref() }) as *const u8 as usize
    }

    #[inline]
    pub fn strong_count(&self) -> usize {
        unsafe { self.cell.as_ref().header.strong.get() }
    }

    /// The address of the target cell, for identity comparisons and
    /// handle-keyed maps. Stable for the cell's lifetime.
    #[inline]
    pub fn cell_id(&self) -> usize {
        self.cell_addr()
    }

    #[cold]
    #[inline(never)]
    fn drop_slow(&self) {
        unsafe {
            let heap_ptr = self.cell.as_ref().header.heap;
            // Hold a temporary strong ref to `Heap` across `erase()` so `dealloc`'s
            // decrement cannot drop `Heap` while `erase()` is still executing.
            Rc::increment_strong_count(heap_ptr);
            let heap = Rc::from_raw(heap_ptr);
            heap.erase(self.cell_addr());
        }
    }
}

impl<T: Trace + 'static> Gc<T> {
    pub fn new(value: T) -> Self {
        THREAD_HEAP.with(|heap| Gc::in_heap(&heap.0, value))
    }

    /// Allocate in an explicit heap. The public entry is [`Gc::new`], which
    /// uses the current thread's instance heap; keeping this private keeps
    /// the instance boundary single per thread for now.
    fn in_heap(heap: &Rc<Heap>, value: T) -> Self {
        let heap_ptr = Rc::as_ptr(heap);
        unsafe {
            Rc::increment_strong_count(heap_ptr);
        }
        let header = CellHeader {
            heap: heap_ptr,
            strong: Cell::new(1),
            epoch: Cell::new(0),
            incoming: Cell::new(0),
            dead: Cell::new(false),
            type_name: std::any::type_name::<T>(),
        };
        let boxed: Box<GcCell<T>> = Box::new(GcCell { header, value });
        let cell = NonNull::from(Box::leak(boxed));
        let addr = std::ptr::from_ref::<GcCell<T>>(unsafe { cell.as_ref() }) as *const u8 as usize;
        heap.total_allocated.fetch_add(1, Ordering::Relaxed);
        heap.allocations_since_collect
            .set(heap.allocations_since_collect.get() + 1);
        heap.cells
            .borrow_mut()
            .insert(addr, unsafe { Box::from_raw(cell.as_ptr()) });
        heap.maybe_collect();
        Gc {
            cell,
            _not_send_sync: std::marker::PhantomData,
        }
    }
}

impl<T: ?Sized + Trace + 'static> Clone for Gc<T> {
    #[inline]
    fn clone(&self) -> Self {
        let cell = unsafe { self.cell.as_ref() };
        cell.header.strong.set(cell.header.strong.get() + 1);
        Gc {
            cell: self.cell,
            _not_send_sync: std::marker::PhantomData,
        }
    }
}

impl<T: ?Sized + Trace + 'static> Drop for Gc<T> {
    #[inline]
    fn drop(&mut self) {
        // Safety: we hold a strong reference, so the cell is alive; strong
        // was at least 1 (ours).
        let cell = unsafe { self.cell.as_ref() };
        let strong = cell.header.strong.get() - 1;
        cell.header.strong.set(strong);
        if strong == 0 && !cell.header.dead.get() {
            // Last handle gone and not scheduled for sweep: free now, the
            // way an `Rc` would. During a sweep this path also handles
            // cross-heap cells whose only referent was garbage.
            self.drop_slow();
        }
    }
}

impl<T: ?Sized + Trace + 'static> std::ops::Deref for Gc<T> {
    type Target = T;
    #[inline]
    fn deref(&self) -> &T {
        unsafe { &self.cell.as_ref().value }
    }
}

impl<T: ?Sized + Trace + 'static> std::fmt::Debug for Gc<T>
where
    T: std::fmt::Debug,
{
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        (**self).fmt(f)
    }
}

/// Safety: a handle's target is enumerated as the child address; the
/// collector walks the target's own contents through the registry.
unsafe impl<T: ?Sized + Trace + 'static> Trace for Gc<T> {
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        visit(self.cell_addr());
    }
}

impl<T: ?Sized + Trace + 'static> PartialEq for Gc<T>
where
    T: PartialEq,
{
    fn eq(&self, other: &Self) -> bool {
        crate::gc::ptr_eq(self, other) || **self == **other
    }
}

impl<T: ?Sized + Trace + 'static> Eq for Gc<T> where T: Eq {}

impl<T: ?Sized + Trace + 'static> Hash for Gc<T>
where
    T: Hash,
{
    fn hash<H: Hasher>(&self, state: &mut H) {
        (**self).hash(state)
    }
}

/// Identity comparison: two handles are the same object iff they point at
/// the same cell. This replaces `Arc::ptr_eq` at call sites.
#[inline]
pub fn ptr_eq<T: ?Sized + Trace + 'static, U: ?Sized + Trace + 'static>(
    a: &Gc<T>,
    b: &Gc<U>,
) -> bool {
    a.cell_addr() == b.cell_addr()
}

// ── Trace for the plumbing types the language types are built from ──────

unsafe impl Trace for u8 {
    fn trace(&self, _visit: &mut dyn FnMut(usize)) {}
}
unsafe impl Trace for i64 {
    fn trace(&self, _visit: &mut dyn FnMut(usize)) {}
}
unsafe impl Trace for u64 {
    fn trace(&self, _visit: &mut dyn FnMut(usize)) {}
}
unsafe impl Trace for usize {
    fn trace(&self, _visit: &mut dyn FnMut(usize)) {}
}
unsafe impl Trace for f64 {
    fn trace(&self, _visit: &mut dyn FnMut(usize)) {}
}
unsafe impl Trace for bool {
    fn trace(&self, _visit: &mut dyn FnMut(usize)) {}
}
unsafe impl Trace for char {
    fn trace(&self, _visit: &mut dyn FnMut(usize)) {}
}
unsafe impl Trace for String {
    fn trace(&self, _visit: &mut dyn FnMut(usize)) {}
}
unsafe impl Trace for () {
    fn trace(&self, _visit: &mut dyn FnMut(usize)) {}
}

unsafe impl<T: Trace> Trace for Option<T> {
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        if let Some(inner) = self {
            inner.trace(visit);
        }
    }
}

unsafe impl<T: Trace> Trace for Box<T> {
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        (**self).trace(visit);
    }
}

unsafe impl<T: Trace> Trace for std::cell::RefCell<T> {
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        match self.try_borrow() {
            Ok(inner) => inner.trace(visit),
            Err(_) => {
                let _ = TRACE_CONTENDED.try_with(|c| c.set(true));
            }
        }
    }
}

unsafe impl<T: Trace> Trace for parking_lot::Mutex<T> {
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        match self.try_lock() {
            Some(guard) => guard.trace(visit),
            None => {
                let _ = TRACE_CONTENDED.try_with(|c| c.set(true));
            }
        }
    }
}

unsafe impl<T: Trace> Trace for Vec<T> {
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        for item in self {
            item.trace(visit);
        }
    }
}

/// ADR-040: boxed value payloads (`Arc<im::Vector<Value>>`) must remain
/// reachable to the collector, so tracing dereferences the handle. Sound:
/// an `Arc` shared between values is immutable here (mutation goes through
/// the Gc-cell discipline), so it cannot create a cycle by itself — it
/// just has to be *visible* to the traversal, exactly like an inline
/// collection would be.
unsafe impl<T: Trace + ?Sized> Trace for Arc<T> {
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        (**self).trace(visit);
    }
}

unsafe impl<T: Trace + Clone> Trace for im::Vector<T> {
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        for item in self.iter() {
            item.trace(visit);
        }
    }
}

unsafe impl<K: Trace + Clone + Eq + std::hash::Hash, V: Trace> Trace for im::HashMap<K, V> {
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        for (k, v) in self.iter() {
            k.trace(visit);
            v.trace(visit);
        }
    }
}

unsafe impl<T: Trace> Trace for std::collections::VecDeque<T> {
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        for item in self {
            item.trace(visit);
        }
    }
}

unsafe impl<K: Trace, V: Trace> Trace for std::collections::HashMap<K, V> {
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        for (k, v) in self.iter() {
            k.trace(visit);
            v.trace(visit);
        }
    }
}

macro_rules! trace_tuple {
    ($($name:ident),+) => {
        #[allow(non_snake_case)]
        unsafe impl<$($name: Trace),+> Trace for ($($name,)+) {
            fn trace(&self, visit: &mut dyn FnMut(usize)) {
                let ($($name,)+) = self;
                $($name.trace(visit);)+
            }
        }
    };
}

trace_tuple!(A, B);
trace_tuple!(A, B, C);
trace_tuple!(A, B, C, D);

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// A test value that can form cycles: `next`/`other` may point at other
    /// nodes or back at this one.
    struct Node {
        next: RefCell<Option<Gc<Node>>>,
        other: RefCell<Option<Gc<Node>>>,
        payload: usize,
        dropped: Rc<Cell<bool>>,
    }

    impl Drop for Node {
        fn drop(&mut self) {
            self.dropped.set(true);
        }
    }

    unsafe impl Trace for Node {
        fn trace(&self, visit: &mut dyn FnMut(usize)) {
            self.next.trace(visit);
            self.other.trace(visit);
        }
    }

    fn node(payload: usize) -> Gc<Node> {
        Gc::new(Node {
            next: RefCell::new(None),
            other: RefCell::new(None),
            payload,
            dropped: Rc::new(Cell::new(false)),
        })
    }

    /// Observe an object's drop through the `dropped` flag after the handle
    /// is gone (the flag is an `Rc`, not a `Gc`, so it survives).
    fn dropped_flag(handle: &Gc<Node>) -> Rc<Cell<bool>> {
        handle.dropped.clone()
    }

    #[test]
    fn strong_refcount_frees_immediately() {
        let n = node(1);
        let flag = dropped_flag(&n);
        let clone = n.clone();
        assert_eq!(n.strong_count(), 2);
        drop(clone);
        assert!(!flag.get());
        drop(n);
        assert!(flag.get(), "last handle drop frees the cell");
    }

    #[test]
    fn self_cycle_is_collected() {
        let n = node(7);
        let flag = dropped_flag(&n);
        *n.next.borrow_mut() = Some(n.clone()); // self-reference
        drop(n);
        assert!(!flag.get(), "cycle keeps itself alive before collection");
        force_collect();
        assert!(flag.get(), "collector reclaims the unreachable self-cycle");
    }

    #[test]
    fn two_node_cycle_is_collected() {
        let a = node(1);
        let b = node(2);
        let flag_a = dropped_flag(&a);
        let flag_b = dropped_flag(&b);
        *a.next.borrow_mut() = Some(b.clone());
        *b.next.borrow_mut() = Some(a.clone());
        drop(a);
        drop(b);
        force_collect();
        assert!(flag_a.get() && flag_b.get());
    }

    #[test]
    fn shared_object_survives_a_collector_peer() {
        let shared = node(3);
        let flag = dropped_flag(&shared);
        let a = node(10);
        let b = node(11);
        *a.next.borrow_mut() = Some(shared.clone());
        *b.next.borrow_mut() = Some(shared.clone());
        // `a` and `b` form no cycle; both handles drop. `shared` still has
        // one strong reference (itself rooted on the stack), so the
        // collection must not touch it.
        drop(a);
        drop(b);
        force_collect();
        assert!(!flag.get());
        drop(shared);
        assert!(flag.get());
    }

    #[test]
    fn outside_reference_keeps_an_unmarked_cycle_member() {
        // A cycle whose one member is also held by a (dropped-later) Rust
        // local must stay intact across collections.
        let a = node(1);
        let b = node(2);
        *a.next.borrow_mut() = Some(b.clone());
        *b.next.borrow_mut() = Some(a.clone());
        let anchor = a.clone(); // Rust-local outside reference
        drop(a);
        drop(b);
        force_collect();
        assert_eq!(anchor.payload, 1);
        assert_eq!(anchor.next.borrow().as_ref().unwrap().payload, 2);
    }

    #[test]
    fn cycle_held_through_a_kept_cell_is_kept() {
        // A cycle reachable from an outside-rooted cell must not be swept.
        let root = node(0);
        let a = node(1);
        let b = node(2);
        *a.next.borrow_mut() = Some(b.clone());
        *b.next.borrow_mut() = Some(a.clone());
        *root.next.borrow_mut() = Some(a.clone());
        let root_flag = dropped_flag(&root);
        let a_flag = dropped_flag(&a);
        drop(a);
        drop(b);
        force_collect();
        assert!(!root_flag.get());
        assert!(!a_flag.get(), "cycle reachable from a rooted cell survives");
        drop(root);
        force_collect();
        assert!(a_flag.get(), "cycle goes once its rooted path goes");
    }

    #[test]
    fn sweep_does_not_free_a_cell_held_from_outside_the_set() {
        // Cycle x1↔x2 that also references y; y additionally held by a
        // Rust local. The cycle must be swept; y must survive.
        let y = node(9);
        let y_flag = dropped_flag(&y);
        let x1 = node(1);
        let x2 = node(2);
        let x1_flag = dropped_flag(&x1);
        *x1.next.borrow_mut() = Some(x2.clone());
        *x2.next.borrow_mut() = Some(x1.clone());
        *x2.other.borrow_mut() = Some(y.clone());
        drop(x1);
        drop(x2);
        force_collect();
        assert!(x1_flag.get(), "pure cycle is swept");
        assert!(!y_flag.get(), "cell with an outside reference survives");
        assert_eq!(y.payload, 9);
        drop(y);
        assert!(y_flag.get());
    }

    #[test]
    fn stats_count_allocations_and_sweeps() {
        let before = thread_heap_stats();
        let a = node(1);
        let b = node(2);
        *a.next.borrow_mut() = Some(b.clone());
        *b.next.borrow_mut() = Some(a.clone());
        drop(a);
        drop(b);
        force_collect();
        let after = thread_heap_stats();
        assert!(after.total_allocated >= before.total_allocated + 2);
        assert!(after.total_collected >= before.total_collected + 2);
        assert!(after.collections > before.collections);
    }

    #[test]
    fn automatic_collection_runs_at_threshold() {
        with_thread_heap(|heap| heap.set_auto_collect(true));
        let before = with_thread_heap(|heap| heap.stats().collections);
        // Pure cycles dropped immediately: the next automatic collection
        // triggered by later allocations must reclaim them.
        for _ in 0..2048 {
            let a = node(1);
            let b = node(2);
            *a.next.borrow_mut() = Some(b.clone());
            *b.next.borrow_mut() = Some(a.clone());
        }
        let after = with_thread_heap(|heap| heap.stats().collections);
        assert!(after > before, "threshold-triggered collection ran");
    }
}

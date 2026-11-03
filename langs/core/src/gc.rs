//! Cycle collection prototype (R01 phase 1, spec:
//! docs/superpowers/specs/2026-11-03-r01-reclamation-design.md).
//!
//! Reference counting cannot reclaim env↔function cycles; this module
//! adds an opt-in mark-and-sweep over *tracked envs* (weak registry in
//! `env.rs`): mark everything reachable from the context's roots, then
//! clear the bindings of tracked envs no root reaches. Clearing the data
//! breaks the cycle's internal edges, so the reference counts unwind and
//! the subgraph drops.
//!
//! Safety posture (prototype):
//! - **Off by default.** A host must call
//!   [`EvalContext::enable_cycle_collection`] before `(gc-collect!)`
//!   does anything; every existing consumer keeps today's behavior.
//! - **Missed roots are data loss**, so the root set is deliberately
//!   small and fixed: the root env, module envs/exports, handler and
//!   restart frames, and everything those values reach. Meta evaluation
//!   sets a guard that disables collection while interpreter state holds
//!   env handles. ZOS objects abort the sweep conservatively (their slot
//!   traversal is not wired yet).
//! - Untracked envs are never swept — registration gaps cost collection
//!   coverage, never correctness.

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;

// macOS libmalloc: return free pages to the OS after a sweep.
#[cfg(all(not(target_arch = "wasm32"), target_os = "macos"))]
unsafe extern "C" {
    fn malloc_default_zone() -> *mut libc::c_void;
    fn malloc_zone_pressure_relief(zone: *mut libc::c_void, len: usize, all: i32);
}

use crate::bytecode::{CellReachability, Closure};
use crate::context::EvalContext;
use crate::env::Env;
use crate::value::Value;

thread_local! {
    /// Set while meta evaluation has interpreter state alive that holds
    /// env handles outside the traced root set.
    static META_EVALUATION_ACTIVE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Guard keeping collection disabled while interpreter state retains env
/// handles outside the traced roots.
pub(crate) struct MetaCollectionGuard;

impl MetaCollectionGuard {
    pub(crate) fn enter() -> Self {
        META_EVALUATION_ACTIVE.with(|flag| flag.set(true));
        MetaCollectionGuard
    }
}

impl Drop for MetaCollectionGuard {
    fn drop(&mut self) {
        META_EVALUATION_ACTIVE.with(|flag| flag.set(false));
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CollectionStatus {
    /// Sweep ran; envs cleared.
    Collected(usize),
    /// The host has not enabled collection for this context.
    Disabled,
    /// Meta evaluation is live; env handles exist outside the root set.
    DeferredMeta,
    /// The reachable graph contains a node traversal cannot see through
    /// (ZOS object slots); nothing was touched.
    AbortedOpaque,
}

struct Collector {
    marked: HashSet<*const Env>,
    aborted: bool,
}

impl Collector {
    fn new() -> Self {
        Collector {
            marked: HashSet::new(),
            aborted: false,
        }
    }

    fn mark_env(&mut self, env: &Arc<Env>) {
        if self.aborted {
            return;
        }
        let key = Arc::as_ptr(env);
        if self.marked.insert(key) {
            if let Some(outer) = env.outer_env() {
                self.mark_env(outer);
            }
            env.for_each_value(&mut |value: &Value| self.mark_value(value));
        }
    }

    fn mark_value(&mut self, value: &Value) {
        if self.aborted {
            return;
        }
        match value {
            Value::List(items) | Value::Vector(items) => {
                for item in items.iter() {
                    self.mark_value(item);
                }
            }
            Value::Map(entries) => {
                for (key, entry) in entries.iter() {
                    self.mark_value(key);
                    self.mark_value(entry);
                }
            }
            Value::Function(f) => {
                self.mark_env(&f.env);
                if let Some(closure) = &f.compiled {
                    self.mark_closure(closure);
                }
            }
            Value::Macro(m) => self.mark_env(&m.env),
            Value::Condition(c) => {
                for item in &c.payload {
                    self.mark_value(item);
                }
            }
            // Slot traversal is not wired yet: any ZOS object in the
            // reachable graph aborts the sweep untouched.
            Value::Object(_) => self.aborted = true,
            // Leaf or opaque-without-env values.
            _ => {}
        }
    }

    fn mark_closure(&mut self, closure: &Arc<Closure>) {
        for cell in &closure.captures {
            self.mark_cell(cell);
        }
    }

    fn mark_cell(&mut self, cell: &Rc<RefCell<crate::bytecode::BindingCell>>) {
        if self.aborted {
            return;
        }
        match cell.borrow().reachability() {
            CellReachability::Bound(value) => self.mark_value(value),
            CellReachability::Cell(inner) => self.mark_cell(inner),
            CellReachability::Global(env) => self.mark_env(env),
            CellReachability::Empty => {}
        }
    }
}

/// Mark from the context's roots and clear the bindings of tracked envs
/// nothing reaches. Returns the sweep verdict; see [`CollectionStatus`].
pub fn collect(ctx: &EvalContext) -> CollectionStatus {
    if !ctx.cycle_collection.get() {
        return CollectionStatus::Disabled;
    }
    if META_EVALUATION_ACTIVE.with(|flag| flag.get()) {
        return CollectionStatus::DeferredMeta;
    }

    let mut collector = Collector::new();
    collector.mark_env(&ctx.env);
    for module in ctx.modules.borrow().modules.iter() {
        collector.mark_env(&module.env);
        for export in &module.exports {
            if let Some(value) = module.env.get_owned(export) {
                collector.mark_value(&value);
            }
        }
    }
    for frame in ctx.handler_frames.borrow().iter() {
        collector.mark_value(&frame.handler);
    }
    for frame in ctx.restart_frames.borrow().iter() {
        collector.mark_env(&frame.env);
    }
    if collector.aborted {
        return CollectionStatus::AbortedOpaque;
    }

    let mut swept = 0usize;
    let debug = std::env::var_os("ZIO_GC_DEBUG").is_some();
    crate::env::with_env_registry(|registry| {
        registry.retain(|weak| weak.strong_count() > 0);
        if debug {
            eprintln!(
                "[gc] tracked={} marked={}",
                registry.len(),
                collector.marked.len()
            );
        }
        for weak in registry.iter() {
            if let Some(env) = weak.upgrade() {
                if !collector.marked.contains(&Arc::as_ptr(&env)) {
                    env.clear_bindings();
                    swept += 1;
                }
            }
        }
    });
    if debug {
        eprintln!("[gc] swept={swept}");
    }
    // macOS libmalloc keeps freed small blocks resident, so without this
    // the process RSS never reflects a sweep (measurement caveat in the
    // R01 doc). Pressure relief returns free pages to the OS.
    #[cfg(all(not(target_arch = "wasm32"), target_os = "macos"))]
    if swept > 0 {
        unsafe { malloc_zone_pressure_relief(malloc_default_zone(), 0, 1) };
    }
    CollectionStatus::Collected(swept)
}

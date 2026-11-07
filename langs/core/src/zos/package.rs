use std::cell::RefCell;
use std::collections::HashSet;

use crate::gc::{Gc, Trace};

/// A first-class symbol Package (WP-07 slice 2, ADR-024 细则 2).
///
/// Packages manage symbol-visibility identity: which names are interned
/// (owned), which are exported, and which packages they use. A package
/// holds no binding values — values live in environments; the package is
/// the carrier of the use/export relationships. Packages are identity
/// values: equality is the heap cell, never structure.
pub struct Package {
    pub name: String,
    /// Interned (owned) symbol names.
    symbols: RefCell<HashSet<String>>,
    /// Exported symbol names (a subset of `symbols`).
    exports: RefCell<HashSet<String>>,
    /// Directly used packages. Packages may form cycles — they live in
    /// the Gc heap, whose collector exists for exactly that.
    uses: RefCell<Vec<Gc<Package>>>,
}

// Symbols/exports are plain strings (no language values); only the use
// list holds Gc references and needs tracing.
unsafe impl Trace for Package {
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        self.uses.trace(visit);
    }
}

impl std::fmt::Debug for Package {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Bounded on purpose: use chains can cycle, and a derived impl
        // would recurse through Gc<Package> forever (same reason Env has
        // a bounded Debug).
        write!(
            f,
            "#<package :{} ({} interned, {} exported, {} used)>",
            self.name,
            self.symbols.borrow().len(),
            self.exports.borrow().len(),
            self.uses.borrow().len()
        )
    }
}

/// Result of resolving a symbol name against a package's visibility
/// rules (ADR-024 细则 2): own and exported, own and internal, inherited
/// from a used package's exports, or absent. An ambiguous inherited name
/// is a typed error at the lookup site, not a status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SymbolStatus {
    External,
    Internal,
    Inherited,
}

impl Package {
    pub fn new(name: String) -> Self {
        Package {
            name,
            symbols: RefCell::new(HashSet::new()),
            exports: RefCell::new(HashSet::new()),
            uses: RefCell::new(Vec::new()),
        }
    }

    /// Intern a symbol name as owned. Idempotent; returns whether the
    /// name was newly interned.
    pub fn intern(&self, name: &str) -> bool {
        self.symbols.borrow_mut().insert(name.to_string())
    }

    /// Whether the name is interned (owned) here.
    pub fn owns(&self, name: &str) -> bool {
        self.symbols.borrow().contains(name)
    }

    /// Export an owned symbol. Exporting a name that is not interned is
    /// a typed error — the caller decides whether to intern first.
    pub fn export(&self, name: &str) -> Result<(), String> {
        if !self.symbols.borrow().contains(name) {
            return Err(format!(
                "package :{} cannot export {name}: it is not interned here",
                self.name
            ));
        }
        self.exports.borrow_mut().insert(name.to_string());
        Ok(())
    }

    /// Owned-and-exported names, sorted for deterministic surfaces
    /// (encoding, queries); evaluation never depends on the order.
    pub fn exports(&self) -> Vec<String> {
        let mut names: Vec<String> = self.exports.borrow().iter().cloned().collect();
        names.sort();
        names
    }

    /// Interned names, sorted (same determinism rule as `exports`).
    pub fn interned(&self) -> Vec<String> {
        let mut names: Vec<String> = self.symbols.borrow().iter().cloned().collect();
        names.sort();
        names
    }

    /// Directly used packages, in declaration order, deduplicated.
    pub fn uses(&self) -> Vec<Gc<Package>> {
        self.uses.borrow().clone()
    }

    /// Add `pkg` to `this`'s use list. Idempotent; using oneself is a
    /// typed error. Associated on `Package` (not a method) so the owner's
    /// handle is available for the identity comparison.
    pub fn add_use(this: &Gc<Package>, pkg: &Gc<Package>) -> Result<(), String> {
        if crate::gc::ptr_eq(this, pkg) {
            return Err(format!("package :{} cannot use itself", this.name));
        }
        let mut uses = this.uses.borrow_mut();
        if uses.iter().any(|u| crate::gc::ptr_eq(u, pkg)) {
            return Ok(());
        }
        uses.push(pkg.clone());
        Ok(())
    }

    /// Resolve a symbol name against `this`'s visibility rules. Own
    /// names shadow inherited ones; an inherited name reachable through
    /// two or more used packages is an ambiguity naming every source.
    /// The use list is direct (one level); the visited set guards
    /// declaration cycles, not transitive inheritance.
    pub fn lookup(this: &Gc<Package>, name: &str) -> Result<Option<SymbolStatus>, String> {
        if this.exports.borrow().contains(name) {
            return Ok(Some(SymbolStatus::External));
        }
        if this.symbols.borrow().contains(name) {
            return Ok(Some(SymbolStatus::Internal));
        }
        let mut visited: HashSet<usize> = HashSet::new();
        visited.insert(this.cell_id());
        let mut sources: Vec<String> = Vec::new();
        for used in this.uses.borrow().iter() {
            if !visited.insert(used.cell_id()) {
                continue;
            }
            if used.exports.borrow().contains(name) {
                sources.push(used.name.clone());
            }
        }
        match sources.len() {
            0 => Ok(None),
            1 => Ok(Some(SymbolStatus::Inherited)),
            _ => Err(format!(
                "ambiguous symbol {name}: exported by used packages {}",
                sources.join(", ")
            )),
        }
    }
}

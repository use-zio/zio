use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use crate::error::EvalError;
use crate::gc::{Gc, Trace};
use crate::value::Value;
use im::Vector;

pub struct Env {
    data: RefCell<HashMap<String, Value>>,
    /// Import ledger (WP-07 slice 1, ADR-024 细则): binding name → source
    /// module display name for bindings installed by `require`. Plain data,
    /// never language values, so the `Trace` impl ignores it. A local
    /// definition removes the mark; the ledger only drives import-conflict
    /// detection, not lookup.
    imports: RefCell<HashMap<String, String>>,
    /// Modules whose require has completed into this env. Distinguishes a
    /// first-time install (collision = typed error) from an idempotent
    /// re-require (a local definition on a formerly imported name is
    /// skipped, not overwritten — ADR-024 细则 定义遮蔽导入).
    required: RefCell<HashSet<String>>,
    outer: Option<Gc<Env>>,
}

/// Bounded `Debug`: an environment cycle (a `fn` closes over the scope
/// that defines it) sent the derived impl through Function → Env →
/// Function until the stack died. The abort then ate the diagnostic
/// that was being formatted — panic messages on cyclic scopes killed
/// the process instead of printing. Binding names and the parent chain
/// shape are what a scope diagnostic needs; values are reached through
/// the language's own tools.
impl std::fmt::Debug for Env {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let seen = std::cell::RefCell::new(std::collections::HashSet::new());
        self.debug_chain(f, &seen)
    }
}

impl Env {
    fn debug_chain(
        &self,
        f: &mut std::fmt::Formatter<'_>,
        seen: &std::cell::RefCell<std::collections::HashSet<usize>>,
    ) -> std::fmt::Result {
        // Identity is the cell address: handles in one chain are alive
        // while the chain is formatted, so cell ids distinguish distinct
        // scopes and catch the cycle.
        if !seen.borrow_mut().insert(std::ptr::from_ref(self) as usize) {
            return f.write_str("#<Env cycle>");
        }
        let data = self.data.borrow();
        let mut names: Vec<&str> = data.keys().map(String::as_str).collect();
        names.sort_unstable();
        let mut s = f.debug_struct("Env");
        s.field("bindings", &names);
        match &self.outer {
            Some(outer) => s.field("outer", &EnvDebug { env: outer, seen }),
            None => s.field("outer", &Option::<&Env>::None),
        };
        s.finish()
    }
}

/// Binds a parent scope to the seen-set of the chain being formatted.
struct EnvDebug<'a> {
    env: &'a Gc<Env>,
    seen: &'a std::cell::RefCell<std::collections::HashSet<usize>>,
}

impl std::fmt::Debug for EnvDebug<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.env.debug_chain(f, self.seen)
    }
}

unsafe impl Trace for Env {
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        self.data.trace(visit);
        self.outer.trace(visit);
    }
}

impl Env {
    pub fn new(outer: Option<Gc<Env>>) -> Self {
        Self {
            data: RefCell::new(HashMap::new()),
            imports: RefCell::new(HashMap::new()),
            required: RefCell::new(HashSet::new()),
            outer,
        }
    }
    pub fn set(&self, key: String, value: Value) {
        self.data.borrow_mut().insert(key.clone(), value);
        // A definition replaces whatever the name was — an import re-bound
        // by `def` stops being an import (ADR-024 细则: 定义遮蔽导入).
        self.imports.borrow_mut().remove(&key);
    }

    /// Install a binding produced by `require`: an export of `source`, or
    /// the alias map for `source`. A collision with an existing owned
    /// binding is a typed error, with two exceptions (ADR-024 细则): an
    /// import from the same module refreshes idempotently, and — when
    /// `re_import` says this module was required here before — a name
    /// carried by a local definition is skipped (`Ok(false)`), never
    /// overwritten (定义遮蔽导入).
    pub fn set_imported(
        &self,
        key: String,
        value: Value,
        source: &str,
        re_import: bool,
    ) -> Result<bool, EvalError> {
        let existing_source = self.imports.borrow().get(&key).cloned();
        match existing_source {
            Some(from) if from == source => {
                self.data.borrow_mut().insert(key, value);
                Ok(true)
            }
            Some(from) => Err(EvalError::custom(format!(
                "import conflict: requiring {source} would install {key}, but {key} is already imported from {from}; use :as or a narrower :refer"
            ))),
            None if self.data.borrow().contains_key(&key) => {
                if re_import {
                    Ok(false)
                } else {
                    Err(EvalError::custom(format!(
                        "import conflict: requiring {source} would install {key}, but {key} is already defined in this scope; use :as or a narrower :refer"
                    )))
                }
            }
            None => {
                self.data.borrow_mut().insert(key.clone(), value);
                self.imports.borrow_mut().insert(key, source.to_string());
                Ok(true)
            }
        }
    }

    /// Record that `source` completed a require into this env.
    pub fn note_required(&self, source: &str) {
        self.required.borrow_mut().insert(source.to_string());
    }

    /// Whether `source` was required into this env before.
    pub fn is_required(&self, source: &str) -> bool {
        self.required.borrow().contains(source)
    }

    /// Record import provenance without conflict checks — image restore
    /// re-establishes a ledger that was validated when the import ran.
    pub fn mark_import(&self, key: &str, source: &str) {
        self.imports
            .borrow_mut()
            .insert(key.to_string(), source.to_string());
    }

    /// The source module a binding was imported from, if it still is an
    /// import (a local definition clears the mark).
    pub fn import_source(&self, key: &str) -> Option<String> {
        self.imports.borrow().get(key).cloned()
    }

    /// The ledger snapshot, for image encoding.
    pub(crate) fn import_ledger(&self) -> Vec<(String, String)> {
        self.imports
            .borrow()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }

    /// Walk the scope chain and update the binding for `key` to `value`.
    /// Returns true if a binding was found and updated, false otherwise.
    pub fn set_global(&self, key: &str, value: Value) -> bool {
        if self.data.borrow().contains_key(key) {
            self.data.borrow_mut().insert(key.to_string(), value);
            return true;
        }
        if let Some(outer) = &self.outer {
            return outer.set_global(key, value);
        }
        false
    }

    pub fn get(&self, key: &str) -> Option<Value> {
        let data = self.data.borrow();
        if let Some(value) = data.get(key) {
            return Some(value.clone());
        }
        drop(data);
        if let Some(outer) = &self.outer {
            return outer.get(key);
        }
        None
    }

    /// Read only this scope, never an inherited capability or binding.
    pub fn get_owned(&self, key: &str) -> Option<Value> {
        self.data.borrow().get(key).cloned()
    }

    /// Snapshot of this scope's own bindings, unordered. Image encoding
    /// sorts for determinism; evaluation order never depends on it.
    pub(crate) fn owned_bindings(&self) -> Vec<(String, Value)> {
        self.data
            .borrow()
            .iter()
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect()
    }

    /// The enclosing scope, when this is not the root.
    pub(crate) fn parent(&self) -> Option<Gc<Env>> {
        self.outer.clone()
    }

    /// Remove `key` from this scope only. Inherited bindings are left
    /// alone: a definition installed later re-binds the name here, so a
    /// stale same-scope binding can be cleared without touching outer
    /// capabilities.
    pub fn delete_owned(&self, key: &str) -> Option<Value> {
        self.imports.borrow_mut().remove(key);
        self.data.borrow_mut().remove(key)
    }

    /// Bind parameters to arguments in a new child environment.
    pub fn bind(
        outer: &Gc<Env>,
        params: &Vector<String>,
        args: &Vector<Value>,
    ) -> Result<Gc<Env>, EvalError> {
        if params.len() != args.len() {
            if std::env::var_os("ZIO_PROBE_ARITY").is_some() {
                eprintln!("[bind] params={params:?} args={args:?}");
            }
            return Err(EvalError::wrong_arg_count(params.len(), args.len()));
        }
        let env = Gc::new(Env::new(Some(outer.clone())));
        for (p, a) in params.iter().zip(args.iter()) {
            env.set(p.clone(), a.clone());
        }
        Ok(env)
    }

    /// Bind parameters with a rest parameter (variadic).
    /// Extra arguments are collected into a list and bound to `rest_param`.
    pub fn bind_variadic(
        outer: &Gc<Env>,
        params: &Vector<String>,
        rest_param: &Option<String>,
        args: &Vector<Value>,
    ) -> Result<Gc<Env>, EvalError> {
        let min_args = params.len();
        if args.len() < min_args {
            return Err(EvalError::wrong_arg_count_min(min_args, args.len()));
        }
        let env = Gc::new(Env::new(Some(outer.clone())));
        // Bind named params
        for (i, p) in params.iter().enumerate() {
            env.set(p.clone(), args[i].clone());
        }
        // Bind rest args as a list
        if let Some(rest) = rest_param {
            let rest_list: Vector<Value> = args.iter().skip(min_args).cloned().collect();
            env.set(rest.clone(), Value::List(rest_list));
        }
        Ok(env)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use im::vector;

    #[test]
    fn test_env_set_get() {
        let env = Gc::new(Env::new(None));
        env.set("x".to_string(), Value::Integer(10));
        assert_eq!(env.get("x"), Some(Value::Integer(10)));
    }

    #[test]
    fn test_env_lexical_scoping() {
        let outer = Gc::new(Env::new(None));
        outer.set("x".to_string(), Value::Integer(10));
        outer.set("y".to_string(), Value::Integer(20));

        let inner = Gc::new(Env::new(Some(outer.clone())));
        inner.set("x".to_string(), Value::Integer(30));

        assert_eq!(inner.get("x"), Some(Value::Integer(30)));
        assert_eq!(inner.get("y"), Some(Value::Integer(20)));
        assert_eq!(outer.get("x"), Some(Value::Integer(10)));
    }

    #[test]
    fn test_bind() {
        let outer = Gc::new(Env::new(None));
        let params = vector!["a".to_string(), "b".to_string()];
        let args = vector![Value::Integer(1), Value::Integer(2)];
        let env = Env::bind(&outer, &params, &args).unwrap();
        assert_eq!(env.get("a"), Some(Value::Integer(1)));
        assert_eq!(env.get("b"), Some(Value::Integer(2)));
    }

    #[test]
    fn test_bind_arity_error() {
        let outer = Gc::new(Env::new(None));
        let params = vector!["a".to_string(), "b".to_string()];
        let args = vector![Value::Integer(1)];
        let result = Env::bind(&outer, &params, &args);
        assert!(result.is_err());
    }

    #[test]
    fn test_bind_variadic() {
        let outer = Gc::new(Env::new(None));
        let params = vector!["a".to_string()];
        let args = vector![Value::Integer(1), Value::Integer(2), Value::Integer(3)];
        let env =
            Env::bind_variadic(&outer, &params, &Some("rest".to_string()), &args).unwrap();
        assert_eq!(env.get("a"), Some(Value::Integer(1)));
        assert_eq!(
            env.get("rest"),
            Some(Value::List(vector![Value::Integer(2), Value::Integer(3)]))
        );
    }

    #[test]
    fn test_bind_variadic_no_rest() {
        let outer = Gc::new(Env::new(None));
        let params = vector!["a".to_string(), "b".to_string()];
        let args = vector![Value::Integer(1), Value::Integer(2)];
        let env = Env::bind_variadic(&outer, &params, &None, &args).unwrap();
        assert_eq!(env.get("a"), Some(Value::Integer(1)));
        assert_eq!(env.get("b"), Some(Value::Integer(2)));
    }

    #[test]
    fn test_bind_variadic_too_few() {
        let outer = Gc::new(Env::new(None));
        let params = vector!["a".to_string(), "b".to_string()];
        let args = vector![Value::Integer(1)];
        let result = Env::bind_variadic(&outer, &params, &Some("rest".to_string()), &args);
        assert!(result.is_err());
    }
}

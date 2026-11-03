use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{Arc, Weak};

use crate::error::EvalError;
use crate::value::Value;
use im::Vector;

thread_local! {
    /// Weak registry of every tracked Env (R01 cycle-collection
    /// prototype). Weak references never keep an env alive, so escapes
    /// and lifetimes are unchanged; a site that does not track simply
    /// stays uncollected, which is safe — only *missed roots* during a
    /// sweep could corrupt data, and the sweep's root set is fixed in
    /// `gc.rs`. Collection compacts the registry.
    static ENV_REGISTRY: RefCell<Vec<Weak<Env>>> = const { RefCell::new(Vec::new()) };
}

pub(crate) fn track_env(env: &Arc<Env>) {
    ENV_REGISTRY.with(|registry| registry.borrow_mut().push(Arc::downgrade(env)));
}

pub(crate) fn with_env_registry<R>(f: impl FnOnce(&mut Vec<Weak<Env>>) -> R) -> R {
    ENV_REGISTRY.with(|registry| f(&mut registry.borrow_mut()))
}

pub struct Env {
    data: RefCell<HashMap<String, Value>>,
    outer: Option<Arc<Env>>,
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
    /// Parent chain link (cycle-collection traversal).
    pub(crate) fn outer_env(&self) -> Option<&Arc<Env>> {
        self.outer.as_ref()
    }

    /// Visit every value bound in this scope (cycle-collection traversal).
    pub(crate) fn for_each_value(&self, mut f: impl FnMut(&Value)) {
        for value in self.data.borrow().values() {
            f(value);
        }
    }

    /// Drop every binding in this scope. Only ever called on envs a full
    /// mark phase proved unreachable from the roots (R01 sweep): the
    /// values may still be shared elsewhere, in which case their other
    /// references keep them alive.
    pub(crate) fn clear_bindings(&self) {
        self.data.borrow_mut().clear();
    }

    fn debug_chain(
        &self,
        f: &mut std::fmt::Formatter<'_>,
        seen: &std::cell::RefCell<std::collections::HashSet<usize>>,
    ) -> std::fmt::Result {
        // Identity is the allocation address: Arcs in one chain are
        // alive while the chain is formatted, so addresses distinguish
        // distinct scopes and catch the cycle.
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
    env: &'a Arc<Env>,
    seen: &'a std::cell::RefCell<std::collections::HashSet<usize>>,
}

impl std::fmt::Debug for EnvDebug<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.env.debug_chain(f, self.seen)
    }
}

impl Env {
    pub fn new(outer: Option<Arc<Env>>) -> Self {
        Self {
            data: RefCell::new(HashMap::new()),
            outer,
        }
    }
    pub fn set(&self, key: String, value: Value) {
        self.data.borrow_mut().insert(key, value);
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
    pub(crate) fn parent(&self) -> Option<Arc<Env>> {
        self.outer.clone()
    }

    /// Remove `key` from this scope only. Inherited bindings are left
    /// alone: a definition installed later re-binds the name here, so a
    /// stale same-scope binding can be cleared without touching outer
    /// capabilities.
    pub fn delete_owned(&self, key: &str) -> Option<Value> {
        self.data.borrow_mut().remove(key)
    }

    /// Bind parameters to arguments in a new child environment.
    pub fn bind(
        outer: &Arc<Env>,
        params: &Vector<String>,
        args: &Vector<Value>,
    ) -> Result<Arc<Env>, EvalError> {
        if params.len() != args.len() {
            if std::env::var_os("ZIO_PROBE_ARITY").is_some() {
                eprintln!("[bind] params={params:?} args={args:?}");
            }
            return Err(EvalError::wrong_arg_count(params.len(), args.len()));
        }
        let env = Arc::new(Env::new(Some(outer.clone())));
        for (p, a) in params.iter().zip(args.iter()) {
            env.set(p.clone(), a.clone());
        }
        track_env(&env);
        Ok(env)
    }

    /// Bind parameters with a rest parameter (variadic).
    /// Extra arguments are collected into a list and bound to `rest_param`.
    pub fn bind_variadic(
        outer: &Arc<Env>,
        params: &Vector<String>,
        rest_param: &Option<String>,
        args: &Vector<Value>,
    ) -> Result<Arc<Env>, EvalError> {
        let min_args = params.len();
        if args.len() < min_args {
            return Err(EvalError::wrong_arg_count_min(min_args, args.len()));
        }
        let env = Arc::new(Env::new(Some(outer.clone())));
        track_env(&env);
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
        let env = Env::new(None);
        env.set("x".to_string(), Value::Integer(10));
        assert_eq!(env.get("x"), Some(Value::Integer(10)));
    }

    #[test]
    fn test_env_lexical_scoping() {
        let outer = Arc::new(Env::new(None));
        outer.set("x".to_string(), Value::Integer(10));
        outer.set("y".to_string(), Value::Integer(20));

        let inner = Env::new(Some(outer.clone()));
        inner.set("x".to_string(), Value::Integer(30));

        assert_eq!(inner.get("x"), Some(Value::Integer(30)));
        assert_eq!(inner.get("y"), Some(Value::Integer(20)));
        assert_eq!(outer.get("x"), Some(Value::Integer(10)));
    }

    #[test]
    fn test_bind() {
        let outer = Arc::new(Env::new(None));
        let params = vector!["a".to_string(), "b".to_string()];
        let args = vector![Value::Integer(1), Value::Integer(2)];
        let env = Env::bind(&outer, &params, &args).unwrap();
        assert_eq!(env.get("a"), Some(Value::Integer(1)));
        assert_eq!(env.get("b"), Some(Value::Integer(2)));
    }

    #[test]
    fn test_bind_arity_error() {
        let outer = Arc::new(Env::new(None));
        let params = vector!["a".to_string(), "b".to_string()];
        let args = vector![Value::Integer(1)];
        let result = Env::bind(&outer, &params, &args);
        assert!(result.is_err());
    }

    #[test]
    fn test_bind_variadic() {
        let outer = Arc::new(Env::new(None));
        let params = vector!["a".to_string()];
        let args = vector![Value::Integer(1), Value::Integer(2), Value::Integer(3)];
        let env = Env::bind_variadic(&outer, &params, &Some("rest".to_string()), &args).unwrap();
        assert_eq!(env.get("a"), Some(Value::Integer(1)));
        assert_eq!(
            env.get("rest"),
            Some(Value::List(vector![Value::Integer(2), Value::Integer(3)]))
        );
    }

    #[test]
    fn test_bind_variadic_no_rest() {
        let outer = Arc::new(Env::new(None));
        let params = vector!["a".to_string(), "b".to_string()];
        let args = vector![Value::Integer(1), Value::Integer(2)];
        let env = Env::bind_variadic(&outer, &params, &None, &args).unwrap();
        assert_eq!(env.get("a"), Some(Value::Integer(1)));
        assert_eq!(env.get("b"), Some(Value::Integer(2)));
    }

    #[test]
    fn test_bind_variadic_too_few() {
        let outer = Arc::new(Env::new(None));
        let params = vector!["a".to_string(), "b".to_string()];
        let args = vector![Value::Integer(1)];
        let result = Env::bind_variadic(&outer, &params, &Some("rest".to_string()), &args);
        assert!(result.is_err());
    }
}

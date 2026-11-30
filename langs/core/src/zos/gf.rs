use crate::error::EvalError;
use crate::gc::{Gc, Trace};
use crate::value::Value;
use crate::zos::class::is_subclass_of_name;
use crate::zos::object::ClassRef;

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
#[derive(Debug, Clone)]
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
    pub lambda_list: Vec<String>,
    // Dispatch cache: sequence of hashed argument class names → methods list
    dispatch_cache: std::cell::RefCell<std::collections::HashMap<Vec<u64>, Vec<Gc<Method>>>>,
    /// The documentation attached to this definition (ADR-080). A generic
    /// function's doc is the *general contract*: the convention that
    /// holds for all of its methods. Method docs stay with their
    /// methods.
    pub doc: std::cell::RefCell<Option<crate::doc::Doc>>,
}

unsafe impl Trace for GenericFunction {
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        self.methods.trace(visit);
        self.dispatch_cache.trace(visit);
    }
}

impl GenericFunction {
    pub fn new(name: String, lambda_list: Vec<String>) -> Self {
        GenericFunction {
            name,
            methods: std::cell::RefCell::new(Vec::new()),
            lambda_list,
            dispatch_cache: std::cell::RefCell::new(std::collections::HashMap::new()),
            doc: std::cell::RefCell::new(None),
        }
    }

    /// Add a method to this GF and invalidate the cache.
    pub fn add_method(&self, method: Gc<Method>) {
        self.methods.borrow_mut().push(method);
        self.dispatch_cache.borrow_mut().clear();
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

    /// Build a cache key from argument class precedence lists.
    ///
    /// Dispatch semantics are a pure function of each argument's CPL:
    /// applicability (`is_subclass_of_name`) and specificity ordering
    /// (`spec_pos_in_cpl`) both read only the precedence list. Deriving the
    /// key from CPL CONTENTS (not just the name) is what keeps a redefined
    /// class from being served another revision's cached methods — old
    /// instances hold the old class object (old CPL), new instances the
    /// new one, and ADR-013 requires every class change that affects
    /// applicable methods to enter cache validity (zos-spec 泛型函数: 缓存
    /// 命中与否不得决定结果).
    fn cache_key(&self, arg_classes: &[ClassRef]) -> Vec<u64> {
        arg_classes
            .iter()
            .map(|c| {
                // cpl[0] is the class itself; the fold mixes in every
                // ancestor name plus the list length (separates [A] from
                // [A, A'] prefixes).
                let mut h = c.cpl.len() as u64;
                for name in &c.cpl {
                    h = h.wrapping_mul(33).wrapping_add(simple_hash(name));
                }
                h
            })
            .collect()
    }
    /// Dispatch: find and sort applicable methods, return by qualifier.
    /// Two applicable methods with identical specializers can only be
    /// ordered by registration sequence — that is an ambiguity (zos-spec:
    /// 不能让方法注册顺序决定结果), reported as an error per qualifier
    /// group where methods actually compete for selection.
    pub fn dispatch(&self, arg_classes: &[ClassRef]) -> Result<DispatchResult, EvalError> {
        let key = self.cache_key(arg_classes);

        // Check cache first (separate lookup from insert to avoid borrow conflict)
        if !self.dispatch_cache.borrow().contains_key(&key) {
            let methods = self.find_applicable_methods(arg_classes);
            self.dispatch_cache
                .borrow_mut()
                .insert(key.clone(), methods);
        }

        let methods = self.dispatch_cache.borrow().get(&key).unwrap().clone();

        let mut around = Vec::new();
        let mut before = Vec::new();
        let mut primary = Vec::new();
        let mut after = Vec::new();

        for m in methods.iter() {
            match m.qualifier {
                MethodQualifier::Around => around.push(m.clone()),
                MethodQualifier::Before => before.push(m.clone()),
                MethodQualifier::Primary => primary.push(m.clone()),
                MethodQualifier::After => after.push(m.clone()),
            }
        }

        // Within a qualifier group every method is selected together, so
        // equal-specificity members have no ordering authority but the
        // registration sequence — reject instead of silently picking.
        for (label, group) in [
            ("around", &around),
            ("before", &before),
            ("primary", &primary),
            ("after", &after),
        ] {
            for pair in group.windows(2) {
                if self.cpl_compare(&pair[0], &pair[1], arg_classes) == std::cmp::Ordering::Equal {
                    return Err(EvalError::custom(format!(
                        "ambiguous applicable methods for {}: two {} methods have identical specializers and cannot be ordered without registration sequence",
                        self.name, label
                    )));
                }
            }
        }

        Ok(DispatchResult {
            around,
            before,
            primary,
            after,
        })
    }
}

/// The result of dispatching a generic function.
#[derive(Debug, Clone)]
pub struct DispatchResult {
    pub around: Vec<Gc<Method>>,
    pub before: Vec<Gc<Method>>,
    pub primary: Vec<Gc<Method>>,
    pub after: Vec<Gc<Method>>,
}

/// Simple hash function for cache keys.
fn simple_hash(s: &str) -> u64 {
    let mut h: u64 = 5381;
    for b in s.bytes() {
        h = h.wrapping_mul(33).wrapping_add(b as u64);
    }
    h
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
        });
        let int_cls = Gc::new(Class {
            version: None,
            name: "Integer".into(),
            superclasses: vec![t_obj.clone()],
            slots: vec![],
            cpl: vec!["Integer".into(), "TObject".into()],
            doc: Default::default(),
        });
        let str_cls = Gc::new(Class {
            version: None,
            name: "String".into(),
            superclasses: vec![t_obj.clone()],
            slots: vec![],
            cpl: vec!["String".into(), "TObject".into()],
            doc: Default::default(),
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
            }),
            doc: Default::default(),
        });

        gf.add_method(m1.clone());

        let res = gf
            .dispatch(&[int_cls.clone(), int_cls.clone(), int_cls.clone()])
            .expect("single applicable method");
        assert_eq!(res.primary.len(), 1);

        // Differs at 3rd arg: String instead of Integer -> no match
        let res2 = gf
            .dispatch(&[int_cls.clone(), int_cls.clone(), str_cls.clone()])
            .expect("empty dispatch is not an error");
        assert_eq!(res2.primary.len(), 0);
    }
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
                    doc: Default::default(),
                    name: "GenericFunction".into(),
                    superclasses: Vec::new(),
                    slots: Vec::new(),
                    cpl: vec!["GenericFunction".into()],
                }),
                flags: crate::zos::object::ObjectFlags::MUTABLE,
                identity: None,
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

/// ADR-081 决定 7: resolve a `defmethod` target by name in the value
/// slot.
///
/// Two typed failures, kept apart on purpose: the name is not bound at
/// all (`GenericFunctionNotFound`, catchable as `symbol-not-found`), or
/// it IS bound to something that is not a generic function — a native, a
/// plain function, a value (`NotAGenericFunction`, catchable as
/// `type-error`, and the message points at `defgeneric`).
pub fn resolve_method_target(
    env: &crate::gc::Gc<crate::env::Env>,
    name: &str,
) -> Result<Gc<GenericFunction>, EvalError> {
    let value = env
        .get(name)
        .ok_or_else(|| EvalError::generic_function_not_found(name))?;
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

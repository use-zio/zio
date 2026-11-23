use crate::error::EvalError;
use crate::gc::Gc;
use crate::value::Value;
use crate::zos::object::{Class, ClassRef};

/// Global registry of built-in classes.
#[derive(Debug)]
pub struct ClassRegistry {
    /// Built-in classes keyed by name.
    classes: Vec<ClassRef>,
}

impl ClassRegistry {
    pub fn new() -> Self {
        ClassRegistry {
            classes: Vec::new(),
        }
    }

    /// Register a class. Returns error if name already taken.
    pub fn register(&mut self, class: ClassRef) -> Result<(), EvalError> {
        if self.find_by_name(&class.name).is_some() {
            return Err(EvalError::custom(format!(
                "class already defined: {}",
                class.name
            )));
        }
        self.classes.push(class);
        Ok(())
    }

    /// Find a class by name.
    pub fn find_by_name(&self, name: &str) -> Option<ClassRef> {
        self.classes.iter().find(|c| c.name == name).cloned()
    }

    /// Get the class-of a Value (the most specific class).
    pub fn class_of(&self, val: &Value, top: &ClassRef) -> ClassRef {
        match val {
            Value::Nil => self.find_by_name("Nil").unwrap_or_else(|| top.clone()),
            Value::Boolean(_) => self.find_by_name("Boolean").unwrap_or_else(|| top.clone()),
            Value::Integer(_) | Value::BigInt(_) => {
                self.find_by_name("Integer").unwrap_or_else(|| top.clone())
            }
            Value::Float(_) => self.find_by_name("Float").unwrap_or_else(|| top.clone()),
            Value::Rational(_) => self.find_by_name("Rational").unwrap_or_else(|| top.clone()),
            Value::Complex(_) => self.find_by_name("Complex").unwrap_or_else(|| top.clone()),
            Value::String(_) => self.find_by_name("String").unwrap_or_else(|| top.clone()),
            Value::Symbol(_) => self.find_by_name("Symbol").unwrap_or_else(|| top.clone()),
            Value::Keyword(_) => self.find_by_name("Keyword").unwrap_or_else(|| top.clone()),
            Value::List(_, _) => self.find_by_name("List").unwrap_or_else(|| top.clone()),
            Value::Vector(_) => self.find_by_name("Vector").unwrap_or_else(|| top.clone()),
            Value::Map(_) => self.find_by_name("Map").unwrap_or_else(|| top.clone()),
            Value::Function(_) => self.find_by_name("Function").unwrap_or_else(|| top.clone()),
            Value::Package(_) => self.find_by_name("Package").unwrap_or_else(|| top.clone()),
            Value::NativeFunction(_) => self
                .find_by_name("NativeFunction")
                .unwrap_or_else(|| top.clone()),
            Value::Macro(_) => self.find_by_name("Macro").unwrap_or_else(|| top.clone()),
            Value::Char(_) => self
                .find_by_name("Character")
                .unwrap_or_else(|| top.clone()),
            Value::Object(o) => o.header().class.clone(),
            Value::Condition(_) => self
                .find_by_name("Condition")
                .unwrap_or_else(|| top.clone()),
            Value::Buffer(_) => self.find_by_name("Buffer").unwrap_or_else(|| top.clone()),
            Value::Future(_) => self.find_by_name("Future").unwrap_or_else(|| top.clone()),
            Value::Channel(_) => self.find_by_name("Channel").unwrap_or_else(|| top.clone()),
            Value::Continuation(_) => self
                .find_by_name("Continuation")
                .unwrap_or_else(|| top.clone()),
        }
    }
}

/// Create the built-in class hierarchy.
pub fn make_builtin_classes() -> Vec<ClassRef> {
    let mut classes = Vec::new();

    // Top class (TObject)
    let top = Gc::new(Class {
        name: "TObject".into(),
        superclasses: Vec::new(),
        slots: Vec::new(),
        cpl: vec!["TObject".into()],
    });
    classes.push(top.clone());

    // Immediate type classes
    for name in &[
        "Nil",
        "Boolean",
        "Integer",
        "Float",
        "String",
        "Symbol",
        "Keyword",
        "List",
        "Vector",
        "Map",
        "Function",
        "NativeFunction",
        "Macro",
        "Character",
        "Buffer",
        "Future",
        "Channel",
    ] {
        let cpl = vec![name.to_string(), "TObject".into()];
        let c = Gc::new(Class {
            name: name.to_string(),
            superclasses: vec![top.clone()],
            slots: Vec::new(),
            cpl,
        });
        classes.push(c);
    }

    classes
}

/// Check if a class is a subclass of (or equal to) another, by name.
pub fn is_subclass_of(c: &ClassRef, target: &ClassRef) -> bool {
    is_subclass_of_name(c, &target.name)
}

/// Subclass check against a specializer name, without materializing a
/// throwaway class per dispatch check.
pub fn is_subclass_of_name(c: &ClassRef, name: &str) -> bool {
    if c.name == name {
        return true;
    }
    for sc in &c.superclasses {
        if is_subclass_of_name(sc, name) {
            return true;
        }
    }
    false
}

/// Compute C3 linearization for a class given its superclasses.
/// An inconsistent hierarchy is REJECTED, never silently linearized
/// (zos-spec「类、继承与槽」: C3 要求单调性，不一致继承图必须拒绝，
/// 不能依靠注册或哈希遍历次序选取父类).
pub fn c3_linearize(class_name: &str, direct_supers: &[ClassRef]) -> Result<Vec<String>, String> {
    // Start with the class itself
    let mut result = vec![class_name.to_string()];

    // Compute CPL for each direct superclass
    let mut super_cpls: Vec<Vec<String>> = Vec::new();
    for sup in direct_supers {
        let cpl = if sup.cpl.is_empty() {
            vec![sup.name.clone()]
        } else {
            sup.cpl.clone()
        };
        super_cpls.push(cpl);
    }

    // Merge: C3 algorithm
    let merged = c3_merge(class_name, &mut super_cpls, direct_supers)?;
    result.extend(merged);
    // A cyclic hierarchy can "merge" while repeating a class — the CPL is
    // the dispatch ordering authority, so a duplicate entry is itself an
    // inconsistency and must be rejected at definition time.
    let mut seen = std::collections::HashSet::new();
    for name in &result {
        if !seen.insert(name.clone()) {
            return Err(format!(
                "inconsistent class hierarchy for {class_name}: {} appears more than once in the precedence list (cyclic superclass chain)",
                name
            ));
        }
    }
    Ok(result)
}

/// C3 merge algorithm: take lists of CPLs + direct superclasses as the last
/// list. Deadlock (no candidate selectable) is an inconsistency, reported
/// with the class name.
fn c3_merge(
    class_name: &str,
    cpls: &mut [Vec<String>],
    direct_supers: &[ClassRef],
) -> Result<Vec<String>, String> {
    let mut result = Vec::new();

    // Build the direct superclass name list (the last list in C3 merge)
    let direct_names: Vec<String> = direct_supers.iter().map(|c| c.name.clone()).collect();

    // Collect all lists: superclass CPLs + direct superclass list
    let mut all_lists: Vec<Vec<String>> = cpls.to_vec();
    all_lists.push(direct_names);

    // Remove any empty lists
    all_lists.retain(|l| !l.is_empty());

    while !all_lists.is_empty() {
        // Find a candidate: first element of any list that doesn't appear
        // in the tail of any other list
        let mut found: Option<String> = None;
        'candidate: for list in &all_lists {
            let candidate = &list[0];
            // Check that candidate is not in the tail of any list
            for other in &all_lists {
                if other.len() > 1 && other[1..].contains(candidate) {
                    continue 'candidate;
                }
            }
            found = Some(candidate.clone());
            break;
        }

        match found {
            Some(candidate) => {
                result.push(candidate.clone());
                // Remove candidate from all lists
                for list in &mut all_lists {
                    if list.first() == Some(&candidate) {
                        list.remove(0);
                    }
                }
                all_lists.retain(|l| !l.is_empty());
            }
            None => {
                // Inconsistent hierarchy — the ordering constraint has no
                // solution; refusing beats picking by traversal order.
                let stuck: Vec<String> = all_lists
                    .iter()
                    .filter(|l| !l.is_empty())
                    .map(|l| l[0].clone())
                    .collect();
                return Err(format!(
                    "inconsistent class hierarchy for {class_name}: no linearization orders {} consistently",
                    stuck.join(", ")
                ));
            }
        }
    }

    Ok(result)
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_c3_linearization_diamond() {
        // Class O (TObject)
        let o = Gc::new(Class {
            name: "O".into(),
            superclasses: vec![],
            slots: vec![],
            cpl: vec!["O".into()],
        });
        // Class A extends O
        let a = Gc::new(Class {
            name: "A".into(),
            superclasses: vec![o.clone()],
            slots: vec![],
            cpl: vec!["A".into(), "O".into()],
        });
        // Class B extends O
        let b = Gc::new(Class {
            name: "B".into(),
            superclasses: vec![o.clone()],
            slots: vec![],
            cpl: vec!["B".into(), "O".into()],
        });
        // Class C extends A, B
        let cpl = c3_linearize("C", &[a, b]).expect("diamond linearizes");
        assert_eq!(cpl, vec!["C", "A", "B", "O"]);
    }

    #[test]
    fn test_inconsistent_ordering_is_rejected() {
        // A extends (X, Y); B extends (Y, X); D extends (A, B) — no C3
        // ordering exists, so definition must be refused, not guessed.
        let mk = |name: &str, supers: Vec<&Gc<Class>>| {
            let supers: Vec<ClassRef> = supers.into_iter().cloned().collect();
            let cpl = c3_linearize(name, &supers).expect("base class linearizes");
            Gc::new(Class {
                name: name.into(),
                superclasses: supers,
                slots: vec![],
                cpl,
            })
        };
        let mk_root = |name: &str| {
            Gc::new(Class {
                name: name.into(),
                superclasses: vec![],
                slots: vec![],
                cpl: vec![name.into()],
            })
        };
        let x = mk_root("X");
        let y = mk_root("Y");
        let a = mk("A", vec![&x, &y]);
        let b = mk("B", vec![&y, &x]);
        let supers: Vec<ClassRef> = vec![a, b];
        let err = c3_linearize("D", &supers).expect_err("conflicting order must be rejected");
        assert!(err.contains("inconsistent class hierarchy"), "{err}");
    }

    #[test]
    fn test_cyclic_superclass_chain_is_rejected() {
        // P extends Q (placeholder at definition time); Q extends P — the
        // merge "succeeds" but repeats Q, which the duplicate check refuses.
        let q_placeholder = Gc::new(Class {
            name: "Q".into(),
            superclasses: vec![],
            slots: vec![],
            cpl: vec!["Q".into()],
        });
        let p = Gc::new(Class {
            name: "P".into(),
            superclasses: vec![q_placeholder],
            slots: vec![],
            cpl: vec!["P".into(), "Q".into()],
        });
        let supers: Vec<ClassRef> = vec![p];
        let err = c3_linearize("Q", &supers).expect_err("cycle must be rejected");
        assert!(err.contains("more than once"), "{err}");
    }
}

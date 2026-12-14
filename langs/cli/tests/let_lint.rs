use std::collections::HashSet;
use std::path::{Path, PathBuf};
use zio_core::reader;
use zio_core::sexp::Sexp;

/// Enforced lint for sibling-reference violations in binding forms.
///
/// ADR-051: `let` binds in parallel — every initializer is evaluated in
/// the outer environment, so a reference to an earlier sibling binding is
/// unbound at evaluation time. `fn`/`defun`/`defmacro` bodies inside an
/// initializer descend too: the closure captures the OUTER environment,
/// so a sibling reference is equally unbound at call time. `loop` has
/// always bound its entry bindings in parallel on every face. Sequential
/// dependency is `let*`'s explicit contract.
///
/// Scans every workspace `.zio` source (grouped `((x 1) (y 2))` and flat
/// `[x 1 y 2]` sections alike). `quote`/quasiquote templates are data;
/// `defmacro` bodies are scanned while their templates stay skipped.
fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("zio package lives at langs/cli below workspace root")
        .to_path_buf()
}

fn zio_sources(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let skip = |p: std::path::Component| {
        let s = p.as_os_str().to_string_lossy();
        // `tmp/` and `dist/` are scratch/build output, not tracked
        // workspace sources; an untracked probe there must not fail the
        // workspace lint for code the repository does not carry.
        s == "target" || s == ".git" || s == "node_modules" || s == "tmp" || s == "dist"
    };
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(e) => e,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if path.components().next_back().map(skip).unwrap_or(false) {
                    continue;
                }
                // Conformance fixtures are deliberate samples: the negative
                // cases encode programs the language must reject (including
                // parallel-let sibling references), so linting them as
                // workspace sources would flag the tests themselves.
                let is_fixture_dir = path
                    .to_string_lossy()
                    .replace('\\', "/")
                    .ends_with("tests/conformance");
                if is_fixture_dir {
                    continue;
                }
                stack.push(path);
            } else if path.extension().map(|e| e == "zio").unwrap_or(false) {
                out.push(path);
            }
        }
    }
    out.sort();
    out
}

fn head_symbol(items: &im::Vector<Sexp>) -> Option<String> {
    match items.front() {
        Some(Sexp::Symbol(s, _)) => Some(s.clone()),
        _ => None,
    }
}

/// Canonical (name, init) pairs for a bindings section — grouped paren
/// sections `((x 1) (y 2))` and flat even-length sections both flatten
/// here, mirroring `binding_pairs` in the Rust special forms.
fn binding_pairs(section: &Sexp) -> Option<Vec<(Sexp, Sexp)>> {
    let (items, grouped) = match section {
        Sexp::Vector(v, _) => (v.iter().cloned().collect::<Vec<_>>(), false),
        Sexp::List(l, _) => (l.iter().cloned().collect::<Vec<_>>(), true),
        _ => return None,
    };
    let first_is_paren_list = matches!(items.first(), Some(Sexp::List(..)));
    if grouped && first_is_paren_list {
        let mut pairs = Vec::new();
        for member in items {
            let Sexp::List(members, _) = &member else {
                return None;
            };
            if members.len() != 2 {
                return None;
            }
            pairs.push((members[0].clone(), members[1].clone()));
        }
        Some(pairs)
    } else {
        if items.len() % 2 != 0 {
            return None;
        }
        Some(
            items
                .chunks(2)
                .map(|c| (c[0].clone(), c[1].clone()))
                .collect(),
        )
    }
}

/// Collect the names one binding pattern introduces: a name, `_` (the
/// ignore marker, which binds nothing), a `[…]` sequence pattern or a
/// `{:keys […]}` map pattern (ADR-097 decision 2).
fn collect_pattern_names(pattern: &Sexp, names: &mut HashSet<String>) {
    match pattern {
        Sexp::Symbol(s, _) if !s.starts_with('&') && s != "_" => {
            names.insert(s.clone());
        }
        Sexp::Vector(items, _) => {
            for item in items {
                collect_pattern_names(item, names);
            }
        }
        Sexp::Map(pairs, _) => {
            for (_, value) in pairs {
                collect_pattern_names(value, names);
            }
        }
        _ => {}
    }
}

/// The parameter names a function form binds, for both shapes ADR-096 S3
/// / ADR-097 allow: the single parameter table `(x y &rest r)` and the
/// multi-branch clauses `((x) …) ((x y) …)`. A branch is recognised by
/// its first table item being itself a guarded list.
fn fn_params(form: &Sexp) -> HashSet<String> {
    let mut names = HashSet::new();
    let Sexp::List(items, _) = form else {
        return names;
    };
    let table = match head_symbol(items).as_deref() {
        Some("defun") | Some("defmacro") | Some("defsyntax") => items.get(2),
        _ => items.get(1),
    };
    let Some(Sexp::List(table, _)) = table else {
        return names;
    };
    if matches!(table.front(), Some(Sexp::List(_, _))) {
        for branch in table.iter() {
            let Sexp::List(branch_items, _) = branch else {
                continue;
            };
            if let Some(params) = branch_items.front() {
                collect_pattern_names(params, &mut names);
            }
        }
    } else {
        for pattern in table.iter() {
            collect_pattern_names(pattern, &mut names);
        }
    }
    names
}

/// The body forms of a function form, for both parameter shapes: the
/// forms after a single table, or each branch's forms after its own
/// table.
fn function_bodies(form: &Sexp) -> Vec<&Sexp> {
    let Sexp::List(items, _) = form else {
        return Vec::new();
    };
    let start = match head_symbol(items).as_deref() {
        Some("defun") | Some("defmacro") | Some("defsyntax") => 3,
        _ => 2,
    };
    if let Some(Sexp::List(table, _)) = items.get(start - 1) {
        if matches!(table.front(), Some(Sexp::List(_, _))) {
            let mut bodies = Vec::new();
            for branch in table.iter() {
                if let Sexp::List(branch_items, _) = branch {
                    bodies.extend(branch_items.iter().skip(1));
                }
            }
            return bodies;
        }
    }
    items.iter().skip(start).collect()
}

/// Symbol references in `expr` that are still in `names` — every binding
/// or parameter scope subtracts its own names first. `quote` is data.
fn free_refs(expr: &Sexp, names: &HashSet<String>) -> Vec<String> {
    match expr {
        Sexp::Symbol(s, _) => {
            if names.contains(s) {
                vec![s.clone()]
            } else {
                Vec::new()
            }
        }
        Sexp::List(items, _) => match head_symbol(items).as_deref() {
            Some("quote") => Vec::new(),
            Some("fn") | Some("defmacro") | Some("defun") => {
                let mut remaining = names.clone();
                for p in fn_params(expr) {
                    remaining.remove(&p);
                }
                function_bodies(expr)
                    .into_iter()
                    .flat_map(|sub| free_refs(sub, &remaining))
                    .collect()
            }
            Some("let") | Some("let*") | Some("loop") => {
                let mut remaining = names.clone();
                let mut pairs_inits = Vec::new();
                if let Some(section) = items.get(1) {
                    if let Some(pairs) = binding_pairs(section) {
                        for (name, init) in &pairs {
                            if let Sexp::Symbol(s, _) = name {
                                remaining.remove(s);
                            }
                            pairs_inits.push(init.clone());
                        }
                    }
                }
                let mut found: Vec<String> = pairs_inits
                    .iter()
                    .flat_map(|init| free_refs(init, &remaining))
                    .collect();
                found.extend(
                    items
                        .iter()
                        .skip(2)
                        .flat_map(|sub| free_refs(sub, &remaining)),
                );
                found
            }
            _ => items.iter().flat_map(|sub| free_refs(sub, names)).collect(),
        },
        Sexp::Vector(items, _) => items.iter().flat_map(|sub| free_refs(sub, names)).collect(),
        Sexp::Map(pairs, _) => pairs
            .iter()
            .flat_map(|(k, v)| {
                let mut out = free_refs(k, names);
                out.extend(free_refs(v, names));
                out
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn flag_lets(rel: &str, expr: &Sexp, out: &mut Vec<String>) {
    match expr {
        Sexp::List(items, _) => {
            match head_symbol(items).as_deref() {
                Some("quote") => return,
                Some("let") => {
                    if let Some(section) = items.get(1) {
                        if let Some(pairs) = binding_pairs(section) {
                            for (i, (name, init)) in pairs.iter().enumerate() {
                                let earlier: HashSet<String> = pairs[..i]
                                    .iter()
                                    .filter_map(|(n, _)| match n {
                                        Sexp::Symbol(s, _) => Some(s.clone()),
                                        _ => None,
                                    })
                                    .collect();
                                for violated in free_refs(init, &earlier) {
                                    let name = match name {
                                        Sexp::Symbol(s, _) => s.clone(),
                                        other => format!("{}", other.kind()),
                                    };
                                    out.push(format!(
                                        "{rel}: parallel `let` binding '{name}' references \
                                         earlier sibling '{violated}' — use `let*` (ADR-051)"
                                    ));
                                }
                            }
                        }
                    }
                    // Descent: nested lets in the bindings' inits and the body.
                    if let Some(section) = items.get(1) {
                        if let Some(pairs) = binding_pairs(section) {
                            for (_, init) in &pairs {
                                flag_lets(rel, init, out);
                            }
                        }
                    }
                    for sub in items.iter().skip(2) {
                        flag_lets(rel, sub, out);
                    }
                    return;
                }
                Some("loop") => {
                    if let Some(section) = items.get(1) {
                        if let Some(pairs) = binding_pairs(section) {
                            for (i, (name, init)) in pairs.iter().enumerate() {
                                let earlier: HashSet<String> = pairs[..i]
                                    .iter()
                                    .filter_map(|(n, _)| match n {
                                        Sexp::Symbol(s, _) => Some(s.clone()),
                                        _ => None,
                                    })
                                    .collect();
                                for violated in free_refs(init, &earlier) {
                                    let name = match name {
                                        Sexp::Symbol(s, _) => s.clone(),
                                        other => format!("{}", other.kind()),
                                    };
                                    out.push(format!(
                                        "{rel}: `loop` binding '{name}' references \
                                         earlier sibling '{violated}' — loop entry bindings \
                                         are parallel on every face"
                                    ));
                                }
                            }
                            for (_, init) in &pairs {
                                flag_lets(rel, init, out);
                            }
                        }
                    }
                    for sub in items.iter().skip(2) {
                        flag_lets(rel, sub, out);
                    }
                    return;
                }
                Some("defmacro") | Some("defun") | Some("fn") => {
                    // The parameter table is data; scan the expansion or
                    // function code in both ADR-097 shapes.
                    for sub in function_bodies(expr) {
                        flag_lets(rel, sub, out);
                    }
                    return;
                }
                _ => {}
            }
            for sub in items.iter() {
                flag_lets(rel, sub, out);
            }
        }
        Sexp::Vector(items, _) => {
            for sub in items.iter() {
                flag_lets(rel, sub, out);
            }
        }
        Sexp::Map(pairs, _) => {
            for (k, v) in pairs.iter() {
                flag_lets(rel, k, out);
                flag_lets(rel, v, out);
            }
        }
        _ => {}
    }
}

#[test]
fn workspace_sources_have_no_sibling_binding_violations() {
    let root = workspace_root();
    let mut violations = Vec::new();
    let mut scanned = 0usize;
    for path in zio_sources(&root) {
        // Dockerfile.zio is Docker syntax wearing a .zio name — `#` is a
        // Docker comment, a Zio dispatch. Not a Zio source.
        if path
            .file_name()
            .map(|n| n == "Dockerfile.zio")
            .unwrap_or(false)
        {
            continue;
        }
        let rel = path
            .strip_prefix(&root)
            .unwrap_or(&path)
            .to_string_lossy()
            .to_string();
        let source = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {rel}: {e}"));
        let forms =
            reader::reader::read_program(&source).unwrap_or_else(|e| panic!("parse {rel}: {e}"));
        scanned += 1;
        for form in forms {
            flag_lets(&rel, &form, &mut violations);
        }
    }
    assert!(
        scanned > 50,
        "lint scanned only {scanned} sources — the workspace walk is broken"
    );
    assert!(
        violations.is_empty(),
        "sibling-binding violations found:\n{}",
        violations.join("\n")
    );
}

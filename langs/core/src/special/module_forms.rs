use crate::context::EvalEngine;
use crate::env::Env;
use crate::error::EvalError;
use crate::gc::Gc;
use crate::sexp::Sexp;
use crate::special::{FormDoc, TailResult, eval_last_body};
use crate::value::Value;

// ── module ────────────────────────────────────────────────────────

/// (module name ...)
/// Declare a module with optional :export clause.
/// (module :zio.math (:export :pi :sin :cos) body...)
pub fn do_module(
    args: &[Sexp],
    doc: &FormDoc,
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    if args.is_empty() {
        return Err(EvalError::invalid_form("module requires a name"));
    }

    let module_name = match &args[0] {
        Sexp::Keyword(s, _) => s.split('.').map(|p| p.to_string()).collect::<Vec<_>>(),
        Sexp::Symbol(s, _) => s.split('.').map(|p| p.to_string()).collect::<Vec<_>>(),
        other => {
            return Err(EvalError::invalid_form(format!(
                "module name must be a keyword or symbol, got {}",
                other.kind()
            )));
        }
    };

    if module_name.is_empty() {
        return Err(EvalError::invalid_form("module name cannot be empty"));
    }

    // Parse optional :export clause
    let mut body_start = 1;
    let mut exports = Vec::new();
    if args.len() > 1 {
        if let Sexp::Keyword(k, _) = &args[1] {
            if k == "export" || k == ":export" {
                if args.len() < 3 {
                    return Err(EvalError::invalid_form(
                        "module :export requires a list of symbols",
                    ));
                }
                let export_list = match &args[2] {
                    Sexp::List(list, _) | Sexp::Vector(list, _) => list,
                    other => {
                        return Err(EvalError::invalid_form(format!(
                            "module :export must be a list or vector, got {}",
                            other.kind()
                        )));
                    }
                };
                for sym in export_list {
                    match sym {
                        Sexp::Keyword(s, _) => exports.push(s.clone()),
                        Sexp::Symbol(s, _) => exports.push(s.clone()),
                        other => {
                            return Err(EvalError::invalid_form(format!(
                                "module export symbols must be keywords or symbols, got {}",
                                other.kind()
                            )));
                        }
                    }
                }
                body_start = 3;
            }
        }
    }

    let module_env = Gc::new(Env::new(Some(env.clone())));

    // Body forms may call (export a b ...) — collect those names too.
    // The body runs with the module marked as defining: a require of this
    // name during the body (self-reference) is a typed circular error
    // (ADR-024 细则).
    engine.begin_module_definition(&module_name);
    engine.push_module_exports();
    let body = &args[body_start..];
    let result = if body.is_empty() {
        Ok(TailResult::Value(Value::Nil))
    } else {
        eval_last_body(body, &module_env, false, engine)
    };
    let declared = engine.take_module_exports();
    engine.end_module_definition(&module_name);
    let result = result?;
    let mut all_exports = exports;
    for name in declared {
        if !all_exports.contains(&name) {
            all_exports.push(name);
        }
    }

    let module = crate::module::Module {
        name: module_name,
        env: module_env,
        exports: all_exports,
        source: None,
        // ADR-080: the module record carries the module's documentation.
        doc: std::cell::RefCell::new(doc.clone()),
    };
    module.validate_exports()?;
    engine.register_module(module);
    Ok(result)
}

// ── export ────────────────────────────────────────────────────────

/// (export a b c) — declare exported symbols inside a module body.
/// Appends to the export list of the module currently being defined
/// (an inline `module` form, or a file being loaded by a module loader).
pub fn do_export(
    args: &[Sexp],
    _env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    // (export [a b]) / (export (a b)) — list or vector of names as sugar
    if args.len() == 1 {
        if let Sexp::List(list, _) | Sexp::Vector(list, _) = &args[0] {
            for sym in list {
                match sym {
                    Sexp::Symbol(s, _) => engine.add_module_export(s.clone()),
                    Sexp::Keyword(k, _) => engine.add_module_export(k.clone()),
                    other => {
                        return Err(EvalError::invalid_form(format!(
                            "export symbols must be symbols or keywords, got {}",
                            other.kind()
                        )));
                    }
                }
            }
            return Ok(TailResult::Value(Value::Nil));
        }
    }
    // (export a b c) — names as direct arguments
    for arg in args {
        match arg {
            Sexp::Symbol(s, _) => engine.add_module_export(s.clone()),
            Sexp::Keyword(k, _) => engine.add_module_export(k.clone()),
            other => {
                return Err(EvalError::invalid_form(format!(
                    "export symbols must be symbols or keywords, got {}",
                    other.kind()
                )));
            }
        }
    }
    Ok(TailResult::Value(Value::Nil))
}

// ── require ───────────────────────────────────────────────────────

/// Normalize the head of a `require` argument list (ADR-024 细则 spec
/// sugar): a (possibly quote-wrapped) list or vector first argument is a
/// spec — `[mod :as a :refer [x]]` — spliced in place of the flat form.
/// One `require` carries one spec; multiple modules use multiple
/// requires.
fn normalize_require_args(args: &[Sexp]) -> Result<Vec<Sexp>, EvalError> {
    let mut out: Vec<Sexp> = Vec::new();
    let mut rest: &[Sexp] = args;
    if let Some(Sexp::List(items, _) | Sexp::Vector(items, _)) = args.first() {
        let items = items.clone();
        // `'[...]` reads as (quote [...]): unwrap the quote form; a bare
        // list or vector is the spec itself.
        let spec = match (items.front(), items.len()) {
            (Some(Sexp::Symbol(q, _)), 2) if q == "quote" => match &items[1] {
                Sexp::List(inner, _) | Sexp::Vector(inner, _) => inner.clone(),
                other => {
                    return Err(EvalError::invalid_form(format!(
                        "require spec must be a list or vector, got {}",
                        other.kind()
                    )));
                }
            },
            _ => items,
        };
        if spec.is_empty() {
            return Err(EvalError::invalid_form("require spec needs a module name"));
        }
        out.extend(spec.iter().cloned());
        rest = &args[1..];
    }
    out.extend(rest.iter().cloned());
    Ok(out)
}

/// (require :module.name)
/// (require :module.name :refer [sym1 sym2])
/// (require :module.name :as alias)
/// (require :module.name :as alias :refer [sym1 sym2])
/// (require '[module.name :as alias :refer [sym1 sym2]]) — spec sugar
///
/// Loads a module and optionally imports symbols into the current env.
/// :as creates an alias map in the current env for prefix access.
/// :refer selectively imports named symbols into the current env.
///
/// Imports are conflict-checked (ADR-024 细则): installing a name that is
/// already an owned binding here is a typed error, unless the existing
/// binding is itself an import from the same module (idempotent refresh).
pub fn do_require(
    args: &[Sexp],
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    let args = normalize_require_args(args)?;
    if args.is_empty() {
        return Err(EvalError::invalid_form("require requires a module name"));
    }

    let module_name = match &args[0] {
        Sexp::Keyword(s, _) => s.split('.').map(|p| p.to_string()).collect::<Vec<_>>(),
        Sexp::Symbol(s, _) => s.split('.').map(|p| p.to_string()).collect::<Vec<_>>(),
        other => {
            return Err(EvalError::invalid_form(format!(
                "require requires a module name (keyword or symbol), got {}",
                other.kind()
            )));
        }
    };

    // ADR-024 细则循环政策: a module mid-definition is not loadable —
    // this catches self-reference and definition-time cycles with a
    // message that says what actually happened.
    if engine.is_module_defining(&module_name) {
        return Err(EvalError::custom(format!(
            "circular require: module {} is still being defined",
            module_name.join(".")
        )));
    }

    // Parse :as and :refer
    let mut alias: Option<String> = None;
    let mut refer: Option<Vec<String>> = None;
    let mut i = 1;
    while i < args.len() {
        match &args[i] {
            Sexp::Keyword(k, _) | Sexp::Symbol(k, _) if k == "as" || k == ":as" => {
                i += 1;
                if i >= args.len() {
                    return Err(EvalError::invalid_form("require :as expects an alias name"));
                }
                alias = Some(match &args[i] {
                    Sexp::Symbol(s, _) => s.clone(),
                    other => {
                        return Err(EvalError::invalid_form(format!(
                            "require :as expects a symbol, got {}",
                            other.kind()
                        )));
                    }
                });
                i += 1;
            }
            Sexp::Keyword(k, _) | Sexp::Symbol(k, _) if k == "refer" || k == ":refer" => {
                i += 1;
                if i >= args.len() {
                    return Err(EvalError::invalid_form(
                        "require :refer expects a list of symbols",
                    ));
                }
                let sym_list = match &args[i] {
                    Sexp::List(list, _) | Sexp::Vector(list, _) => list,
                    other => {
                        return Err(EvalError::invalid_form(format!(
                            "require :refer expects a list or vector, got {}",
                            other.kind()
                        )));
                    }
                };
                let mut syms = Vec::new();
                for sym in sym_list {
                    match sym {
                        Sexp::Keyword(s, _) => syms.push(s.clone()),
                        Sexp::Symbol(s, _) => syms.push(s.clone()),
                        _other => {
                            return Err(EvalError::invalid_form(format!(
                                "require :refer list items must be symbols or keywords"
                            )));
                        }
                    }
                }
                refer = Some(syms);
                i += 1;
            }
            other => {
                return Err(EvalError::invalid_form(format!(
                    "require: unexpected argument {}, expected :as or :refer",
                    other.kind()
                )));
            }
        }
    }

    // Auto-load from disk if not already loaded
    if !engine.is_module_loaded(&module_name) {
        let name_str = module_name.join(".");
        let result = engine.call_loader(&module_name, &name_str, engine.env());
        match result {
            None => {
                return Err(EvalError::custom(format!(
                    "no loader registered for modules and module not found: {name_str}"
                )));
            }
            Some(Ok(module)) => {
                engine.register_module(module);
            }
            Some(Err(e)) => return Err(e),
        }
    }

    let module = engine.find_module(&module_name).ok_or_else(|| {
        EvalError::custom(format!(
            "module not found after load: {}",
            module_name.join(".")
        ))
    })?;

    // The ledger key is the module's display name: it appears in conflict
    // errors and rides through image encode/restore (ADR-024 细则).
    let source = module.display_name();
    // A re-require of a module already imported into this env refreshes;
    // names a local definition has taken over are skipped, not rewritten.
    let re_import = env.is_required(&source);

    // An empty export list exposes nothing, including explicit :refer.
    let target_syms = refer.unwrap_or_else(|| module.exports.clone());
    for name in &target_syms {
        let function_slot = module.env.get_fn_owned(name).is_some();
        let value = module.exported(name).ok_or_else(|| {
            EvalError::custom(format!(
                "module {} does not export owned binding {name}",
                module.display_name()
            ))
        })?;
        if function_slot {
            env.set_imported_fn(name.clone(), value, &source, re_import)?;
        } else {
            env.set_imported(name.clone(), value, &source, re_import)?;
        }
    }
    if let Some(alias_name) = alias {
        let mut map = im::HashMap::new();
        for name in &module.exports {
            let value = module.exported(name).ok_or_else(|| {
                EvalError::custom(format!(
                    "module {} does not export owned binding {name}",
                    module.display_name()
                ))
            })?;
            map.insert(Value::Keyword(name.clone()), value);
        }
        env.set_imported(alias_name, Value::Map(map), &source, re_import)?;
    }
    env.note_required(&source);

    Ok(TailResult::Value(Value::Nil))
}

/// Resolve a `ns/name` symbol against loaded modules, used as a fallback
/// when plain environment lookup fails. Only owned, explicitly exported
/// symbols are visible; an empty export set exposes nothing.
fn resolve_qualified_module(
    engine: &dyn EvalEngine,
    symbol: &str,
) -> Option<(crate::module::Module, String)> {
    let (ns, name) = symbol.rsplit_once('/')?;
    if ns.is_empty() || name.is_empty() || ns.contains('/') {
        return None;
    }
    let module_path: Vec<String> = ns.split('.').map(|part| part.to_string()).collect();
    let module = engine.find_module(&module_path)?;
    module
        .exports
        .iter()
        .any(|export| export == name)
        .then(|| (module, name.to_string()))
}

/// Resolve an explicitly exported module value, never a function-slot-only
/// export. Call heads and `#'` use `resolve_qualified_fn` instead.
pub fn resolve_qualified(engine: &dyn EvalEngine, symbol: &str) -> Option<Value> {
    let (module, name) = resolve_qualified_module(engine, symbol)?;
    module.env.get_owned(&name)
}

/// Resolve an explicitly exported module function, never a value-slot-only
/// export. This keeps qualified names inside the same Lisp-2 boundary as
/// unqualified identifiers.
pub fn resolve_qualified_fn(engine: &dyn EvalEngine, symbol: &str) -> Option<Value> {
    let (module, name) = resolve_qualified_module(engine, symbol)?;
    module.env.get_fn_owned(&name)
}

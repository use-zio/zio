use crate::context::EvalEngine;
use crate::env::Env;
use crate::error::EvalError;
use crate::sexp::Sexp;
use crate::special::{TailResult, eval_last_body};
use crate::value::Value;
use std::sync::Arc;

// ── module ────────────────────────────────────────────────────────

/// (module name ...)
/// Declare a module with optional :export clause.
/// (module :zio.math (:export :pi :sin :cos) body...)
pub fn do_module(
    args: &[Sexp],
    env: &Arc<Env>,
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

    let module_env = Arc::new(Env::new(Some(env.clone())));

    // Body forms may call (export a b ...) — collect those names too.
    engine.push_module_exports();
    let body = &args[body_start..];
    let result = if body.is_empty() {
        Ok(TailResult::Value(Value::Nil))
    } else {
        eval_last_body(body, &module_env, false, engine)
    };
    let declared = engine.take_module_exports();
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
    _env: &Arc<Env>,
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

/// (require :module.name)
/// (require :module.name :refer [sym1 sym2])
/// (require :module.name :as alias)
/// (require :module.name :as alias :refer [sym1 sym2])
///
/// Loads a module and optionally imports symbols into the current env.
/// :as creates an alias map in the current env for prefix access.
/// :refer selectively imports named symbols into the current env.
pub fn do_require(
    args: &[Sexp],
    env: &Arc<Env>,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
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

    // An empty export list exposes nothing, including explicit :refer.
    let target_syms = refer.unwrap_or_else(|| module.exports.clone());
    for name in &target_syms {
        check_not_compiler_reserved(name)?;
        let value = module.exported(name).ok_or_else(|| {
            EvalError::custom(format!(
                "module {} does not export owned binding {name}",
                module.display_name()
            ))
        })?;
        env.set(name.clone(), value);
    }
    if let Some(alias_name) = alias {
        check_not_compiler_reserved(&alias_name)?;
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
        env.set(alias_name, Value::Map(map));
    }

    Ok(TailResult::Value(Value::Nil))
}

/// Symbols the compiled frontend itself resolves through the shared
/// global environment: the stage-0 compiler bundle and the meta-evaluator
/// sources call these as ordinary globals from within the same env the
/// user's code runs in (ADR-021). `require` therefore refuses to shadow
/// them — a 2-arity library `get` would break every internal
/// `(get a b)` call the frontend makes while compiling the next form.
/// Precedent: Racket reserves `#%app` and friends for the same reason.
/// The set is the exact global-reference surface of
/// `langs/core/assets/{compiler,interpreter}/*.zio`, anchored by the
/// `refer_never_shadows_frontend_globals` contract test.
const COMPILER_RESERVED: &[&str] = &[
    "get", "count", "put", "str", "reduce", "nil?", "list?", "first",
    "vector?", "map?", "name", "apply", "string?", "slice", "mod",
    "type", "symbol", "map", "list", "keys", "vals", "sort", "rest",
    "nth", "keyword", "fn?", "number?", "boolean?", "error!",
];

fn check_not_compiler_reserved(name: &str) -> Result<(), EvalError> {
    if COMPILER_RESERVED.contains(&name) {
        return Err(EvalError::invalid_form(format!(
            "require cannot shadow `{name}`: the compiled frontend resolves it globally, and shadowing it breaks compilation (ADR-021). Access it via a namespace-qualified symbol like `{name}/...` or a :as alias on another name"
        )));
    }
    Ok(())
}

/// Resolve a `ns/name` symbol against loaded modules, used as a fallback
/// when plain environment lookup fails. Only owned, explicitly exported
/// symbols are visible; an empty export set exposes nothing.
pub fn resolve_qualified(engine: &dyn EvalEngine, symbol: &str) -> Option<Value> {
    let (ns, name) = symbol.rsplit_once('/')?;
    if ns.is_empty() || name.is_empty() || ns.contains('/') {
        return None;
    }
    let module_path: Vec<String> = ns.split('.').map(|p| p.to_string()).collect();
    let module = engine.find_module(&module_path)?;
    module.exported(name)
}

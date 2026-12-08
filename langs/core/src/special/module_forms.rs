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

    // R-MOD-13 v1: a colon-free `/`-path name with a run of literal
    // leading clauses is the declarative module form.
    if let Some((header, body_start)) = crate::module::parse_declarative_header(args)? {
        return do_module_v1(args, &header, body_start, doc, env, engine);
    }

    let module_name = match &args[0] {
        Sexp::Keyword(s, _) | Sexp::Symbol(s, _) => crate::module::module_path_segments(s),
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
    engine.begin_module_definition(&module_name)?;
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

/// The v1 declarative module form (R-MOD-13): the header was parsed by
/// `parse_declarative_header`; the requires install into the module
/// scope before the body runs, so qualified access inside the body is
/// gated from the first form on.
fn do_module_v1(
    args: &[Sexp],
    header: &crate::module::ModuleHeader,
    body_start: usize,
    doc: &FormDoc,
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    let name_text = match &args[0] {
        Sexp::Symbol(s, _) => s.clone(),
        _ => return Err(EvalError::invalid_form("module requires a name")),
    };
    let module_name = crate::module::module_path_segments(&name_text);
    let module_env = Gc::new(Env::new(Some(env.clone())));

    // The module is marked defining BEFORE its header requires run
    // (R-MOD-13 循环): a header require of this name — direct, or
    // through the A→B→A chain — hits the typed circular error instead
    // of re-entering the loader and recursing to a stack overflow.
    // A failed install ends the definition so a retry starts clean.
    engine.begin_module_definition(&module_name)?;

    let mut scope = crate::module::ModuleScope {
        module: Some(module_name.join(".")),
        ..Default::default()
    };
    if let Err(error) = (|| -> Result<(), EvalError> {
        for spec in &header.requires {
            install_require_spec(spec, &mut scope, &module_env, engine)?;
        }
        scope.shadow.extend(header.shadow.iter().cloned());
        install_prelude_mask(header, &mut scope, engine)?;
        module_env.set_module_scope(scope);
        Ok(())
    })() {
        engine.end_module_definition(&module_name);
        return Err(error);
    }

    let mut reexported: Vec<String> = Vec::new();
    if let Err(error) = (|| -> Result<(), EvalError> {
        for reexport in &header.reexports {
            reexported.extend(install_reexport(&module_env, reexport, engine)?);
        }
        Ok(())
    })() {
        engine.end_module_definition(&module_name);
        return Err(error);
    }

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

    let mut all_exports = header.exports.clone();
    for name in reexported {
        if !all_exports.contains(&name) {
            all_exports.push(name);
        }
    }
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

/// Load (or find) a module by path segments, shared by the legacy and
/// v1 `require` paths. `raw_path` carries the v1 spec path as written;
/// when the host assembled a package-aware loader (ADR-087 D4/D5) the
/// raw path resolves through it — package-relative, root-anchored and
/// version-suffixed spellings never survive segmentation. Without one,
/// relative and root-anchored paths stay refused (never resolved
/// against the CWD or a granted root) and plain names keep the legacy
/// loader.
pub(crate) fn ensure_module_loaded(
    engine: &dyn EvalEngine,
    raw_path: Option<&str>,
    module_name: &[String],
) -> Result<crate::module::Module, EvalError> {
    // ADR-024 细则循环政策: a module mid-definition is not loadable —
    // this catches self-reference and definition-time cycles with a
    // message that says what actually happened.
    if engine.is_module_defining(module_name) {
        return Err(EvalError::custom(format!(
            "circular require: module {} is still being defined",
            module_name.join(".")
        )));
    }
    if engine.is_module_loaded(module_name) {
        return engine.find_module(module_name).ok_or_else(|| {
            EvalError::custom(format!(
                "module not found after load: {}",
                module_name.join(".")
            ))
        });
    }
    if let Some(path) = raw_path {
        let query = crate::context::PathRequireQuery {
            path: path.to_string(),
            source_dir: engine.source_dir(),
            file_backed: engine.is_module_file(),
            parent_env: engine.env().clone(),
        };
        if let Some(result) = engine.call_path_loader(&query) {
            let module = result?;
            let name = module.name.clone();
            engine.register_module(module);
            return engine.find_module(&name).ok_or_else(|| {
                EvalError::custom(format!(
                    "module not found after load: {}",
                    name.join(".")
                ))
            });
        }
        // No package-aware loader: the legacy refusals hold.
        crate::module::check_v1_require_path(path)?;
    }
    let name_str = module_name.join(".");
    match engine.call_loader(module_name, &name_str, engine.env()) {
        None => Err(EvalError::custom(format!(
            "no loader registered for modules and module not found: {name_str}"
        ))),
        Some(Ok(module)) => {
            engine.register_module(module);
            engine.find_module(module_name).ok_or_else(|| {
                EvalError::custom(format!(
                    "module not found after load: {}",
                    module_name.join(".")
                ))
            })
        }
        Some(Err(e)) => Err(e),
    }
}

/// Install one v1 require spec into `scope` and `env` (R-MOD-13): the
/// module's own path and an explicit `:as` alias become the only
/// qualified-access routes; bare names arrive only through `:refer`
/// (or `:refer :all`), in both slots the export occupies (双槽保真).
///
/// The install is transactional: every prefix, every source export and
/// every conflict is checked BEFORE the first binding lands, and a
/// failure restores the slots it overwrote — so a failed require leaves
/// no half-imported name and no stray prefix behind.
pub(crate) fn install_require_spec(
    spec: &crate::module::RequireSpec,
    scope: &mut crate::module::ModuleScope,
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Result<(), EvalError> {
    // ADR-087 D4.3: a foreign spec — from a declarative header or a
    // body require, both parsed by `parse_require_spec` — resolves
    // through the same armed foreign loader and the same query type,
    // then shares the transactional install below: the registered
    // module name answers `ensure_module_loaded` like any loaded
    // module, so `:as` qualification, prefixes and rollback are the
    // ONE mechanism on both faces.
    if let Some(foreign) = &spec.foreign {
        let query = crate::context::ForeignRequireQuery {
            ecosystem: foreign.ecosystem.clone(),
            package: foreign.package.clone(),
            specifier: foreign.specifier.clone(),
            parent_env: env.clone(),
        };
        let Some(result) = engine.call_foreign_loader(&query) else {
            return Err(EvalError::custom(format!(
                "require {}: no foreign-module runtime is armed here; a vendored \
                 foreign dependency only resolves where the launcher assembled one",
                query.specifier
            )));
        };
        let module = result?;
        engine.register_module(module);
    }
    // R-MOD-13 路径合同 + ADR-087 D4/D5: the raw spec path resolves
    // through the package-aware loader when one is assembled — that is
    // where package-relative, root-anchored and version-suffixed
    // spellings are authorized or refused. Without one the legacy
    // refusals hold (checked in `ensure_module_loaded`).
    let segments = crate::module::module_path_segments(&spec.path);
    if segments.is_empty() {
        return Err(EvalError::invalid_form(format!(
            "require spec needs a module name: [{}]",
            spec.path
        )));
    }
    let module = ensure_module_loaded(engine, Some(&spec.path), &segments)?;
    let source = module.display_name();
    let re_import = env.is_required(&source);

    // Prefix pre-check: BOTH prefixes are validated before either is
    // registered, so an alias conflict never leaves the own-path prefix
    // installed — and the rollback only ever drops a prefix this call
    // actually added.
    scope.check_prefix(&spec.path, &source)?;
    if let Some(alias) = &spec.alias {
        scope.check_prefix(alias, &source)?;
    }

    // Selection: the SOURCE name is the export the module owns; the
    // TARGET name is what lands here. `landing_names` is the ONE
    // selection function (RequireSpec::landing_names) — `:refer`/
    // `:refer :all` minus `:exclude`, `:rename` applied to the landing
    // spelling — shared with the compile-time import claims so the two
    // faces cannot drift on what "landed" means. The slot lookup below
    // still reads the SOURCE name: a renamed import resolves the export
    // the module published, not a name that shares the target spelling.
    let selected: Vec<String> = spec.landing_names(&module.exports);

    // Every name is resolved against the module's EXPORT SURFACE and
    // every conflict is checked before the first binding lands: a
    // `:refer` list naming a private binding is refused, and a
    // conflicting target never leaves the earlier names installed.
    // One vector carries the whole plan — the target name and the two
    // slot values — so the install loop consumes it by value.
    let mut resolved: Vec<(String, Option<Value>, Option<Value>)> =
        Vec::with_capacity(selected.len());
    for target_name in selected {
        let source_name = if spec.rename.iter().any(|(_, to)| *to == target_name) {
            spec.rename
                .iter()
                .find(|(_, to)| to.as_str() == target_name)
                .map(|(from, _)| from.clone())
                .unwrap_or_else(|| target_name.clone())
        } else {
            target_name.clone()
        };
        if resolved.iter().any(|(target, _, _)| *target == target_name) {
            return Err(EvalError::custom(format!(
                "import conflict: require spec [{}] installs {target_name} twice",
                spec.path
            )));
        }
        if !module.exports.iter().any(|export| export == &source_name) {
            return Err(EvalError::custom(format!(
                "module {} does not export owned binding {source_name}",
                module.display_name()
            )));
        }
        let fn_value = module.env.get_fn_owned(&source_name);
        let value = module.env.get_owned(&source_name);
        if fn_value.is_none() && value.is_none() {
            return Err(EvalError::custom(format!(
                "module {} does not export owned binding {source_name}",
                module.display_name()
            )));
        }
        // ADR-087 §3 Shape 供给回退: the shape-generated spec (and only
        // it) SKIPS a name something else already claimed — an earlier
        // spec's import (explicit `:refer` or a `:refer :all`
        // selection) or an occupied slot — instead of raising an import
        // conflict. The Shape supplies only what nothing else claimed;
        // `re_import` refreshes keep their idempotent path.
        if spec.fallback
            && !re_import
            && match env.import_source(&target_name) {
                Some(from) => from != source,
                None => env.slot_occupied(&target_name),
            }
        {
            continue;
        }
        env.check_import_slot(&target_name, &source, re_import)?;
        resolved.push((target_name, fn_value, value));
    }

    let mut snapshots: Vec<(String, crate::env::ImportSlotSnapshot)> =
        Vec::with_capacity(resolved.len());
    let mut defsite_macros: Vec<Value> = Vec::new();
    for (target, fn_value, value) in resolved {
        snapshots.push((target.clone(), env.snapshot_import_slot(&target)));
        // An imported defsyntax macro carries definition-site
        // dependencies (ADR-087 定义处卫生): collect them during the
        // install so they go in AFTER every export slot landed, keyed
        // by their mangled operational names — implementation details,
        // never user-visible bare names.
        let macro_value = fn_value
            .as_ref()
            .filter(|v| is_hygienic_rules_macro(v))
            .or_else(|| value.as_ref().filter(|v| is_hygienic_rules_macro(v)))
            .cloned();
        if let Some(macro_value) = macro_value {
            defsite_macros.push(macro_value);
        }
        if let Err(error) =
            env.set_imported_slots(target, fn_value, value, &source, re_import)
        {
            for (name, snapshot) in &snapshots {
                env.restore_import_slot(name, snapshot);
            }
            return Err(error);
        }
    }
    for macro_value in &defsite_macros {
        install_defsite_deps(env, macro_value);
    }

    // Prefixes last: by now every name is installed, so a registration
    // cannot fail halfway through the spec.
    scope.require_prefix(&spec.path, &source)?;
    if let Some(alias) = &spec.alias {
        scope.require_prefix(alias, &source)?;
    }
    env.note_required(&source);
    Ok(())
}

/// Install an imported defsyntax macro's definition-site dependencies
/// into the importing env (ADR-087 定义处卫生): the macro's free
/// template identifiers resolve against its captured definition env,
/// so a cross-module caller needs the owned bindings re-installed here
/// under their mangled operational spellings (`name__ds<env-id>`).
/// Same-file/same-module resolution is covered by the expansion-time
/// mirror install and needs nothing from this path.
///
/// The install is idempotent per (name, definition env): the owned slot
/// is written only when its content differs, so a repeated require
/// never bumps the env generation.
/// Whether the value is a defsyntax macro whose rules the hygiene
/// layer expands (ADR-087): the body head is the hygienic rules form.
fn is_hygienic_rules_macro(value: &Value) -> bool {
    let crate::value::Value::Macro(macro_val) = value else {
        return false;
    };
    let crate::sexp::Sexp::List(items, _) = &macro_val.body else {
        return false;
    };
    matches!(
        items.front(),
        Some(crate::sexp::Sexp::Symbol(head, _))
            if head == crate::hygiene::HYGIENIC_RULES_HEAD
    )
}

/// Install an imported defsyntax macro's definition-site dependencies
/// into the importing env (ADR-087 定义处卫生): the macro's free
/// template identifiers resolve against its captured definition env,
/// so a cross-module caller needs the owned bindings re-established
/// HERE — in the caller env's private lane under the opaque lane keys
/// the expander minted (`name,ds-<module identity>`). The lane is a
/// separate table plain symbol resolution never consults, so no public
/// namespace grows and no spelling addresses a private binding; only
/// the expansion's `Sexp::DsRef` routes resolve through it. Same-file
/// resolution is covered by the expansion-time lane registration and
/// needs nothing from this path.
///
/// The install is idempotent per key: the entry is written only when
/// its content differs, so a repeated require never bumps the env
/// generation.
fn install_defsite_deps(env: &Gc<Env>, macro_value: &Value) {
    if !is_hygienic_rules_macro(macro_value) {
        return;
    }
    let crate::value::Value::Macro(macro_val) = macro_value else {
        return;
    };
    for dep in crate::hygiene::defsite_deps(&macro_val.body, &macro_val.env) {
        env.set_defsite(&dep.operational, dep.fn_value, dep.value);
    }
}

/// Install one v1 `reexport` entry (R-MOD-13): the re-exported names
/// land in this module's env as imports and join its export table.
/// Returns the names to export.
///
/// Transactional like `install_require_spec`: every name is checked
/// against the source module's export surface and against this env's
/// bindings before the first import lands, and a failure restores the
/// slots it overwrote.

/// ADR-087 prelude 定制: install the header's prelude mask into `scope`,
/// validating every `:exclude` name against the ONE published prelude
/// surface — the shared base env the bootstrap assembles. A name that is
/// not a mechanism spelling and is owned by the base env is user-facing
/// prelude; anything else is a typed error, so
/// `(prelude :exclude [compiler/form])` can never silently break
/// compilation and a typo can never pass as a no-op. The mask is a
/// filter, never a claim (module.rs Main 裁定).
pub(crate) fn install_prelude_mask(
    header: &crate::module::ModuleHeader,
    scope: &mut crate::module::ModuleScope,
    engine: &dyn EvalEngine,
) -> Result<(), EvalError> {
    scope.prelude_none = header.prelude_none;
    scope.prelude_hidden = header.prelude_exclude.clone();
    if scope.prelude_hidden.is_empty() {
        return Ok(());
    }
    // The prelude tier is the OUTERMOST env of the engine's chain — the
    // base env below the user root (bootstrap.rs base_env). Its OWN
    // bindings are the published surface; nothing above the user root
    // counts, and the mask never claims a name for this module.
    let mut base = engine.env().clone();
    while let Some(outer) = base.parent() {
        base = outer;
    }
    for name in &scope.prelude_hidden {
        if crate::module::ModuleScope::is_mechanism_name(name) {
            return Err(EvalError::custom(format!(
                "module header prelude :exclude cannot name a mechanism binding: {name}"
            )));
        }
        if base.get_fn_owned(name).is_none() && base.get_owned(name).is_none() {
            return Err(EvalError::custom(format!(
                "module header prelude :exclude names no prelude binding: {name}"
            )));
        }
    }
    Ok(())
}
pub(crate) fn install_reexport(
    env: &Gc<Env>,
    reexport: &crate::module::ReexportSpec,
    engine: &dyn EvalEngine,
) -> Result<Vec<String>, EvalError> {
    let segments = crate::module::module_path_segments(&reexport.path);
    let module = ensure_module_loaded(engine, Some(&reexport.path), &segments)?;
    let source = module.display_name();
    let names = if reexport.names.is_empty() {
        module.exports.clone()
    } else {
        reexport.names.clone()
    };
    let re_import = env.is_required(&source);
    let mut resolved: Vec<(String, Option<Value>, Option<Value>)> =
        Vec::with_capacity(names.len());
    for name in &names {
        if !module.exports.contains(name) {
            return Err(EvalError::custom(format!(
                "module {} does not export {name}; it cannot be re-exported",
                module.display_name()
            )));
        }
        let fn_value = module.env.get_fn_owned(name);
        let value = module.env.get_owned(name);
        if fn_value.is_none() && value.is_none() {
            return Err(EvalError::custom(format!(
                "module {} does not export {name}; it cannot be re-exported",
                module.display_name()
            )));
        }
        env.check_import_slot(name, &source, re_import)?;
        resolved.push((name.clone(), fn_value, value));
    }
    let mut snapshots: Vec<(String, crate::env::ImportSlotSnapshot)> =
        Vec::with_capacity(resolved.len());
    let mut installed: Vec<String> = Vec::with_capacity(resolved.len());
    let mut defsite_macros: Vec<Value> = Vec::new();
    for (name, fn_value, value) in resolved {
        snapshots.push((name.clone(), env.snapshot_import_slot(&name)));
        if let Some(macro_value) =
            fn_value.as_ref().filter(|v| is_hygienic_rules_macro(v))
        {
            defsite_macros.push(macro_value.clone());
        } else if let Some(macro_value) =
            value.as_ref().filter(|v| is_hygienic_rules_macro(v))
        {
            defsite_macros.push(macro_value.clone());
        }
        if let Err(error) =
            env.set_imported_slots(name.clone(), fn_value, value, &source, re_import)
        {
            for (restored, snapshot) in &snapshots {
                env.restore_import_slot(restored, snapshot);
            }
            return Err(error);
        }
        installed.push(name);
    }
    for macro_value in &defsite_macros {
        install_defsite_deps(env, macro_value);
    }
    env.note_required(&source);
    Ok(installed)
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
        // ADR-087 D4.3: a foreign module specifier node stays whole — it
        // is the spec's module name, not sugar to splice. Its own
        // options follow it unchanged.
        if matches!(spec.front(), Some(Sexp::List(_, _))) {
            out.push(spec[0].clone());
            out.extend(spec.iter().skip(1).cloned());
        } else {
            out.extend(spec.iter().cloned());
        }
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
/// R-MOD-13 v1 spec: `(require [pkg/util :as u :refer [f]])` — a
/// colon-free `/`-path name — selects the declarative semantics: no
/// bare name is imported without `:refer`, and qualified access through
/// the module's own path or an alias is gated by this require.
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

    // v1 declarative spec: a colon-free symbol head — a `/`-path, or a
    // single segment (`[app :as m]`, ADR-087 D4). Both spellings select
    // the declarative semantics: the same `parse_require_spec` and
    // `install_require_spec` the module header rides, so `:as` is a
    // scope prefix and no bare name lands without `:refer`. Legacy
    // dotted and keyword heads keep the pre-v1 branch below.
    if let Sexp::Symbol(path, _) = &args[0]
        && (crate::module::is_v1_module_name(path)
            || (!path.contains(':') && !path.contains('.') && !path.contains('/')))
    {
        let spec_form = Sexp::List(args.iter().cloned().collect(), None);
        let spec = crate::module::parse_require_spec(&spec_form)?;
        let mut scope = match env.module_scope() {
            Some(existing) => existing.clone(),
            None => crate::module::ModuleScope::default(),
        };
        install_require_spec(&spec, &mut scope, env, engine)?;
        env.set_module_scope(scope);
        return Ok(TailResult::Value(Value::Nil));
    }

    // ADR-087 D4.3/D6: a foreign module specifier (`#js"lodash-es"`) as
    // the spec head is a vendored foreign dependency. The host's armed
    // foreign loader owns the whole runtime path — lock identity,
    // artifact digest, launcher grant, engine — and the install keeps
    // the declarative shape: `:as` qualification only, nothing lands
    // bare. Parsing and install ride the same seams a declarative
    // header uses (`parse_require_spec` + `install_require_spec`).
    if crate::module::foreign_spec_parts(&args[0]).is_some() {
        let spec_form = Sexp::List(args.iter().cloned().collect(), None);
        let spec = crate::module::parse_require_spec(&spec_form)?;
        let mut scope = match env.module_scope() {
            Some(existing) => existing.clone(),
            None => crate::module::ModuleScope::default(),
        };
        install_require_spec(&spec, &mut scope, env, engine)?;
        env.set_module_scope(scope);
        return Ok(TailResult::Value(Value::Nil));
    }

    let module_name = match &args[0] {
        Sexp::Keyword(s, _) | Sexp::Symbol(s, _) => crate::module::module_path_segments(s),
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
            let is_macro = is_hygienic_rules_macro(&value);
            env.set_imported_fn(name.clone(), value.clone(), &source, re_import)?;
            if is_macro {
                install_defsite_deps(env, &value);
            }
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
    // R-MOD-13 成员名: the member follows the LAST `/`; a trailing
    // `//` is the member named `/` (`m//` is module m's own division),
    // coexisting with the core's standalone `/` function.
    let (ns, name) = match symbol.strip_suffix("//") {
        Some(prefix) => (prefix, "/"),
        None => symbol.rsplit_once('/')?,
    };
    if ns.is_empty() || name.is_empty() {
        return None;
    }
    // R-MOD-13 全/路径统一: the namespace half of a qualified name is a
    // module path in either spelling (`pkg.util/f`, `pkg/util/f`).
    let module_path = crate::module::module_path_segments(ns);
    if module_path.is_empty() {
        return None;
    }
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

/// Lane-miss relocation (ADR-087 定义处卫生). A lane key embeds the
/// DEFINITION env's durable identity (`name,ds-<identity>`). When the
/// caller's env chain cannot answer — the defining module's lane sits
/// OFF the caller's chain (a script against the stdlib module, a
/// cross-unit use) — the identity suffix names the module whose lane
/// holds the entry: the key IS the address, so this is the same trusted
/// relocation the require install performs eagerly, just lazy. The
/// pack lock tail (`path@major:sha256`) is not a module name; the
/// registered display name is the path@major half. Reachable ONLY
/// through the scoped dsref/marker route — plain symbol reads refuse
/// marker spellings before any lookup — so no user spelling can
/// address a lane through it.
pub(crate) fn defsite_relocate(
    engine: &dyn EvalEngine,
    key: &str,
) -> Option<(Option<Value>, Option<Value>)> {
    let (_, rest) = key.split_once(crate::hygiene::DEFSITE_MARK)?;
    let identity = rest.strip_prefix("ds-")?;
    if identity.is_empty() {
        return None;
    }
    let display = identity
        .split_once(':')
        .map_or(identity, |(display, _digest)| display);
    let module = engine.find_module(&crate::module::module_path_segments(display))?;
    module.env.get_defsite_owned(key)
}

/// Resolve an explicitly exported module function, never a value-slot-only
/// export. This keeps qualified names inside the same Lisp-2 boundary as
/// unqualified identifiers.
pub fn resolve_qualified_fn(engine: &dyn EvalEngine, symbol: &str) -> Option<Value> {
    let (module, name) = resolve_qualified_module(engine, symbol)?;
    module.env.get_fn_owned(&name)
}

/// The nearest env on the chain (this scope outward) that owns a module
/// scope — the scope that gates qualified `a/b` access here.
fn scope_owner(env: &Gc<Env>) -> Option<Gc<Env>> {
    let mut current = env.clone();
    loop {
        if current.has_module_scope() {
            return Some(current);
        }
        match current.parent() {
            Some(outer) => current = outer,
            None => return None,
        }
    }
}

/// Resolve a namespace keyword (`::foo` / `::alias/foo`, whose stored
/// keyword text keeps the leading colon) under the NEAREST module
/// lexical scope of `env` — the defining module of the code running
/// here, never a dynamic caller's scope. The prefix table read from
/// that scope is the loader-verified one installed by the header.
pub(crate) fn expand_ns_keyword_in_env(raw: &str, env: &Gc<Env>) -> Result<String, EvalError> {
    // The scope is cloned out of the borrow before the owning `Gc`
    // temporary drops: `module_scope()` hands out a `Ref` tied to it.
    let scope = scope_owner(env).and_then(|owner| owner.module_scope().map(|scope| (*scope).clone()));
    match scope {
        Some(scope) => crate::module::expand_namespace_keyword(raw, Some(&scope)),
        None => crate::module::expand_namespace_keyword(raw, None),
    }
}

/// Resolve a qualified `ns/name` symbol for evaluation in `env`
/// (R-MOD-13 限定访问): when the chain carries a module scope, only a
/// prefix that scope required resolves — a prefix naming a loaded but
/// unrequired module is refused rather than falling back to the global
/// table (禁止绕过 require 查全局 ModuleTable). Without any module
/// scope on the chain the lookup is the legacy one (R-MOD-06).
///
/// Host namespaces (`host/argv`, …) are not module-qualified names:
/// they resolve from the env's function slot by their full slashed
/// name (Env::get_fn) before this lookup is consulted, so no module
/// fallback is needed for them here.
fn resolve_qualified_scoped(
    engine: &dyn EvalEngine,
    env: &Gc<Env>,
    symbol: &str,
) -> Option<(crate::module::Module, String)> {
    let Some(owner) = scope_owner(env) else {
        return resolve_qualified_module(engine, symbol);
    };
    // Same member rule as `resolve_qualified_module` (R-MOD-13): the
    // member follows the LAST `/`; a trailing `//` is the member named
    // `/` (`m//` is module m's own division).
    let (ns, name) = match symbol.strip_suffix("//") {
        Some(prefix) => (prefix, "/"),
        None => symbol.rsplit_once('/')?,
    };
    if ns.is_empty() || name.is_empty() {
        return None;
    }
    let module_path = owner
        .module_scope()
        .and_then(|scope| scope.allow(ns).map(str::to_string));
    let path = module_path?;
    let segments = crate::module::module_path_segments(&path);
    let module = engine.find_module(&segments)?;
    module
        .exports
        .iter()
        .any(|export| export == name)
        .then(|| (module, name.to_string()))
}

/// Scoped value read of an explicitly exported module value, never a
/// function-slot-only export. Evaluation in `env` uses this instead of
/// the unscoped `resolve_qualified`.
pub fn resolve_qualified_in(engine: &dyn EvalEngine, env: &Gc<Env>, symbol: &str) -> Option<Value> {
    let (module, name) = resolve_qualified_scoped(engine, env, symbol)?;
    module.env.get_owned(&name)
}

/// Scoped call-head read of an explicitly exported module function,
/// never a value-slot-only export (Lisp-2 boundary as unqualified heads).
pub fn resolve_qualified_fn_in(
    engine: &dyn EvalEngine,
    env: &Gc<Env>,
    symbol: &str,
) -> Option<Value> {
    let (module, name) = resolve_qualified_scoped(engine, env, symbol)?;
    module.env.get_fn_owned(&name)
}

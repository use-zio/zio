use crate::context::EvalEngine;
use crate::env::Env;
use crate::error::EvalError;
use crate::gc::Gc;
use crate::sexp::Sexp;
use crate::special::{FormDoc, TailResult, eval_last_body};
use crate::value::Value;

// ── module ────────────────────────────────────────────────────────

/// ADR-098 决定 1: a module declaration is the FILE HEADER — the first
/// and only literal form of an importable source file. It is never an
/// expression: a module form in expression position, a wrapped body, a
/// second header, a nested header or a macro-produced header is refused
/// here, with the source-unit rule naming what is wrong.
pub fn do_module(
    _args: &[Sexp],
    _doc: &FormDoc,
    _env: &Gc<Env>,
    _engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    Err(EvalError::invalid_form(
        "module declaration must be the file's first and only header form; a module form in expression position is refused (ADR-098)",
    ))
}

/// The prelude tier a module env hangs under: the outermost env of the
/// engine's chain. ADR-098 决定 3: a module sees the prelude, its
/// explicit requires and its own definitions — never the requiring
/// scope's private bindings (a REPL session's, a script's).
pub(crate) fn prelude_env(engine: &dyn EvalEngine) -> Gc<Env> {
    let mut env = engine.env().clone();
    while let Some(parent) = env.parent() {
        env = parent;
    }
    env
}

/// ADR-098 决定 1/2: open one module unit — the header's requires,
/// reexports, shadow and prelude mask install into a fresh module env
/// (child of the prelude tier, never of the requiring scope) BEFORE the
/// body runs. Returns the module env and the export surface the close
/// must publish.
pub(crate) fn open_module(
    engine: &dyn EvalEngine,
    module_name: &[String],
    header: &crate::module::ModuleHeader,
) -> Result<(Gc<Env>, Vec<String>), EvalError> {
    let module_env = Gc::new(Env::new(Some(prelude_env(engine))));
    // The module is marked defining BEFORE its header requires run: a
    // header require of this name — direct or through a cycle — hits
    // the typed circular error instead of recursing through the loader.
    engine.begin_module_definition(module_name)?;
    let mut scope = crate::module::ModuleScope {
        module: Some(module_name.join(".")),
        ..Default::default()
    };
    let mut reexported: Vec<String> = Vec::new();
    if let Err(error) = (|| -> Result<(), EvalError> {
        for spec in &header.requires {
            install_require_spec(spec, &mut scope, &module_env, engine)?;
        }
        scope.shadow.extend(header.shadow.iter().cloned());
        install_prelude_mask(header, &mut scope, engine)?;
        for reexport in &header.reexports {
            reexported.extend(install_reexport(&module_env, reexport, engine)?);
        }
        module_env.set_module_scope(scope);
        Ok(())
    })() {
        engine.end_module_definition(module_name);
        return Err(error);
    }
    let mut exports = header.exports.clone();
    for name in reexported {
        if !exports.contains(&name) {
            exports.push(name);
        }
    }
    Ok((module_env, exports))
}

/// ADR-098: close one module unit — end the definition mark, validate
/// the header's export surface against the module env's owned bindings,
/// and register the module under its declared name. A validation
/// failure publishes nothing and leaves no defining mark behind.
pub(crate) fn close_module(
    engine: &dyn EvalEngine,
    module_name: &[String],
    module_env: Gc<Env>,
    exports: Vec<String>,
    doc: Option<crate::doc::Doc>,
    source: Option<crate::span::SourceId>,
) -> Result<(), EvalError> {
    engine.end_module_definition(module_name);
    let module = crate::module::Module {
        name: module_name.to_vec(),
        env: module_env,
        exports,
        // The SourceId the SAME context registered for this unit — the
        // original text a frozen image keeps for doc queries. Never a
        // re-read, never a fresh registration.
        source,
        doc: std::cell::RefCell::new(doc),
    };
    module.validate_exports()?;
    engine.register_module(module);
    Ok(())
}

/// ADR-098 决定 1/2 (reference AST face): run one module unit — the
/// header installs into a fresh module env before the body runs, the
/// body forms are the sibling top-level forms after the header, and the
/// module registers under its declared name with the header's export
/// surface.
pub(crate) fn run_module_unit(
    engine: &dyn EvalEngine,
    declaration: &crate::module::ModuleDeclaration,
    body: &[Sexp],
    doc: Option<crate::doc::Doc>,
    source: Option<crate::span::SourceId>,
) -> Result<Value, EvalError> {
    let (module_env, exports) = open_module(engine, &declaration.segments, &declaration.header)?;
    engine.push_module_exports();
    let result = if body.is_empty() {
        Ok(TailResult::Value(Value::Nil))
    } else {
        eval_last_body(body, &module_env, false, engine)
    };
    // The export accumulator stays empty by construction: a body-level
    // `(export …)` is refused (ADR-098 决定 2), so the header's export
    // surface is the module's only one.
    let _declared = engine.take_module_exports();
    let value = match result {
        Ok(value) => value.into_value(),
        Err(error) => {
            engine.end_module_definition(&declaration.segments);
            return Err(error);
        }
    };
    close_module(
        engine,
        &declaration.segments,
        module_env,
        exports,
        doc,
        source,
    )?;
    Ok(value)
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
                EvalError::custom(format!("module not found after load: {}", name.join(".")))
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
        if let Err(error) = env.set_imported_slots(target, fn_value, value, &source, re_import) {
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

/// Install one v1 `reexport` entry (R-MOD-13): the re-exported names
/// land in this module's env as imports and join its export table.
/// Returns the names to export.
///
/// Transactional like `install_require_spec`: every name is checked
/// against the source module's export surface and against this env's
/// bindings before the first import lands, and a failure restores the
/// slots it overwrote.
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
    let mut resolved: Vec<(String, Option<Value>, Option<Value>)> = Vec::with_capacity(names.len());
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
        if let Some(macro_value) = fn_value.as_ref().filter(|v| is_hygienic_rules_macro(v)) {
            defsite_macros.push(macro_value.clone());
        } else if let Some(macro_value) = value.as_ref().filter(|v| is_hygienic_rules_macro(v)) {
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

/// ADR-098 决定 2: declarations live in the module header only. The
/// `export` form is the retired body-level spelling — the header's
/// `(export [names])` clause is the one export surface, and a source
/// without a header is a script that exports nothing.
pub fn do_export(
    _args: &[Sexp],
    _env: &Gc<Env>,
    _engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    Err(EvalError::invalid_form(
        "export declarations belong in the module header, not in the module body (ADR-098)",
    ))
}

/// ADR-098 决定 2: `reexport` is a header clause only. A bare
/// `(reexport …)` form is the retired body-level spelling and is
/// refused wherever it is evaluated.
pub fn do_reexport(
    _args: &[Sexp],
    _env: &Gc<Env>,
    _engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    Err(EvalError::invalid_form(
        "reexport declarations belong in the module header, not in the module body (ADR-098)",
    ))
}

// ── require ───────────────────────────────────────────────────────

/// ADR-098 决定 2: a require is one `[path :as alias :refer [names]]`
/// spec — the declarative shape the module header and a script's top
/// level share. The retired flat form (a bare keyword or dotted module
/// name) is refused by name, never reinterpreted, and one require
/// carries one spec: extra arguments are refused too.
///
/// The install rides the same `parse_require_spec` +
/// `install_require_spec` seams the header uses, so `:as` is a scope
/// prefix and no bare name lands without `:refer`.
pub fn do_require(
    args: &[Sexp],
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    if !matches!(args.first(), Some(Sexp::List(_, _) | Sexp::Vector(_, _))) {
        return Err(EvalError::invalid_form(
            "require takes one [path :as alias :refer [names]] spec; the flat module-name form is retired (ADR-098)",
        ));
    }
    if args.len() > 1 {
        return Err(EvalError::invalid_form(
            "require takes one [path :as alias :refer [names]] spec; \
             extra arguments are refused (ADR-098)",
        ));
    }
    let args = crate::module::normalize_require_args(args)?;
    if args.is_empty() {
        return Err(EvalError::invalid_form("require requires a module name"));
    }
    // ADR-098 决定 2: declarations live in the module header. A require
    // under a module env's scope — `(do (require …))`, a function body,
    // anywhere in a module body — is a declaration in the wrong place.
    // A script's top-level require (a scope without a module) stays
    // legal.
    if in_module_body(env) {
        return Err(EvalError::invalid_form(
            "require declarations belong in the module header, not in the module body (ADR-098)",
        ));
    }
    // ADR-087 D4.3/D6: a foreign module specifier (`#js"lodash-es"`) as
    // the spec head is a vendored foreign dependency. The host's armed
    // foreign loader owns the whole runtime path — lock identity,
    // artifact digest, launcher grant, engine — and the install keeps
    // the declarative shape: `:as` qualification only, nothing lands
    // bare.
    let foreign = crate::module::foreign_spec_parts(&args[0]).is_some();
    match &args[0] {
        Sexp::Symbol(path, _) => crate::module::check_require_path_shape(path)?,
        Sexp::Keyword(path, _) => {
            return Err(EvalError::invalid_form(format!(
                "require path :{path} is not a /-path; the keyword spelling is retired (ADR-098) — write it as app/util"
            )));
        }
        _ if foreign => {}
        other => {
            return Err(EvalError::invalid_form(format!(
                "require requires a module path, got {}",
                other.kind()
            )));
        }
    }
    let spec_form = Sexp::List(args.iter().cloned().collect(), None);
    let spec = crate::module::parse_require_spec(&spec_form)?;
    let mut scope = match env.module_scope() {
        Some(existing) => existing.clone(),
        None => crate::module::ModuleScope::default(),
    };
    install_require_spec(&spec, &mut scope, env, engine)?;
    env.set_module_scope(scope);
    Ok(TailResult::Value(Value::Nil))
}

/// Whether `env` sits inside a module body: the nearest module scope on
/// the chain names a module (a script's require scope names none).
fn in_module_body(env: &Gc<Env>) -> bool {
    scope_owner(env)
        .and_then(|owner| owner.module_scope().map(|scope| scope.module.is_some()))
        .unwrap_or(false)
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
    let scope =
        scope_owner(env).and_then(|owner| owner.module_scope().map(|scope| (*scope).clone()));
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
    let module_path = owner.module_scope().and_then(|scope| {
        // A module always names its own exports through its own path
        // (R-MOD-13): the wrapped `(module zio/io …)` file's macros
        // expand to `zio/io/open-file` inside that same module, where
        // no require registered the prefix.
        scope.allow(ns).map(str::to_string).or_else(|| {
            let own = scope.module.as_deref()?;
            (crate::module::module_path_segments(own) == crate::module::module_path_segments(ns))
                .then(|| own.to_string())
        })
    });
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

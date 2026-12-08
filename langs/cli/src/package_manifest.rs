//! Bootstrap the package manifest validator with no project module roots.

use std::path::{Path, PathBuf};
use std::{collections::BTreeMap, fs, sync::Arc};

use crate::pkg::parse_constraint;
use zio_core::bootstrap::{ModuleRoots, language_context};
use zio_core::bytecode::run_source;
use zio_core::reader::reader::read_package_manifest;
use zio_core::syntax::SyntaxNode;
use zio_core::value::Value;

use crate::package_target::{CapabilityName, IOProfile, TargetDeclaration};

// Cargo packages the linked file as a regular asset. The original lives
// with the package tooling under libs/pkg.
const VALIDATOR: &str = include_str!("package-manifest.zio");

pub(crate) fn check(args: &[String]) -> Result<(), String> {
    let given = match args {
        [] => "package.zio",
        [path] => path,
        _ => return Err("usage: zio pkg check [path]".to_string()),
    };
    // A directory names the package: check its package.zio. The file
    // form stays accepted for callers that already resolved the path.
    let given_path = Path::new(given);
    let path = if given_path.is_dir() {
        given_path.join("package.zio")
    } else {
        given_path.to_path_buf()
    };
    let manifest = validate(&path)?;
    let name = string_field(&manifest, "name")?;
    println!("package ok: {name}");
    Ok(())
}

/// Parse `package.zio` at `path` with the Zio validator and return the
/// normalized declaration tree. The validator only reads syntax; no
/// package code runs and no module root is mounted.
pub(crate) fn validate(path: &Path) -> Result<Value, String> {
    let label = path.display().to_string();
    let source =
        fs::read_to_string(path).map_err(|error| format!("cannot read {label}: {error}"))?;
    let ctx = language_context(ModuleRoots::empty()).map_err(|error| error.to_string())?;
    ctx.set_depth_ceiling(zio_core::harness::DEFAULT_RUN_DEPTH);
    run_source(&ctx, "libs/pkg/manifest.zio", VALIDATOR).map_err(|error| error.to_string())?;
    let source_id = ctx.source_map.register(label.clone(), source.clone());
    let forms = read_package_manifest(&source, source_id)
        .map_err(|error| error.into_eval(&label).to_string())?;
    let nodes = forms
        .iter()
        .map(|form| SyntaxNode::from_sexp(form).to_value());
    ctx.env.set(
        "manifest-nodes".into(),
        Value::Vector(Arc::new(nodes.collect())),
    );
    ctx.env
        .set("manifest-name".into(), Value::String(label.clone().into()));
    let manifest = run_source(
        &ctx,
        "pkg check",
        "(package-manifest-parse manifest-nodes manifest-name)",
    )
    .map_err(|error| error.to_string())?;
    check_targets(&label, &manifest)?;
    Ok(manifest)
}

fn field<'a>(node: &'a Value, key: &str) -> Result<&'a Value, String> {
    if let Value::Map(map) = node
        && let Some(value) = map.get(&Value::Keyword(key.into()))
    {
        return Ok(value);
    }
    Err(format!("package manifest validator returned no :{key}"))
}

fn string_field<'a>(node: &'a Value, key: &str) -> Result<&'a str, String> {
    match field(node, key)? {
        Value::String(text) => Ok(text),
        _ => Err(format!(
            "package manifest validator returned non-string :{key}"
        )),
    }
}

fn vector_field<'a>(node: &'a Value, key: &str) -> Result<&'a zio_core::im::Vector<Value>, String> {
    match field(node, key)? {
        Value::Vector(items) => Ok(items),
        _ => Err(format!(
            "package manifest validator returned non-vector :{key}"
        )),
    }
}

fn argument(node: &Value) -> Result<&str, String> {
    match vector_field(node, "arguments")?.front() {
        Some(Value::String(value)) => Ok(value),
        _ => Err("package manifest validator returned no declaration argument".into()),
    }
}

fn diagnostic(path: &str, node: &Value, message: &str) -> String {
    let coordinate = |key| match field(node, "span").and_then(|span| field(span, key)) {
        Ok(Value::Integer(value)) => *value,
        _ => 1,
    };
    format!(
        "{path}:{}:{}: {message}",
        coordinate("line"),
        coordinate("col")
    )
}

fn check_targets(path: &str, manifest: &Value) -> Result<(), String> {
    let mut names = std::collections::HashSet::new();
    for target in vector_field(manifest, "children")? {
        if string_field(target, "declaration")? != "target" {
            continue;
        }
        let name = argument(target)?;
        IOProfile::from_target(name).map_err(|message| diagnostic(path, target, &message))?;
        if !names.insert(name) {
            return Err(diagnostic(
                path,
                target,
                &format!("duplicate target `{name}`"),
            ));
        }
        let children = vector_field(target, "children")?;
        let mut profile = None;
        for child in children {
            if string_field(child, "declaration")? == "io" {
                if profile.is_some() {
                    return Err(diagnostic(path, child, "duplicate io declaration"));
                }
                profile = Some(
                    IOProfile::parse(argument(child)?)
                        .map_err(|message| diagnostic(path, child, &message))?,
                );
            }
        }
        let profile =
            profile.ok_or_else(|| diagnostic(path, target, "target requires an io declaration"))?;
        let mut declaration = TargetDeclaration::new(name, profile);
        for child in children {
            match string_field(child, "declaration")? {
                "feature" => declaration = declaration.with_feature(argument(child)?),
                "capability" => {
                    let cap = CapabilityName::parse(argument(child)?)
                        .map_err(|message| diagnostic(path, child, &message))?;
                    declaration = declaration.with_capability(cap);
                }
                _ => {}
            }
        }
        declaration.check().map_err(|messages| {
            messages
                .iter()
                .map(|message| diagnostic(path, target, message))
                .collect::<Vec<_>>()
                .join("\n")
        })?;
    }
    Ok(())
}

/// One declared file a packed archive ships.
pub(crate) struct PackFile {
    /// Path inside the archive, already namespaced by the package name.
    pub archive: PathBuf,
    /// Path relative to the package root.
    pub source: PathBuf,
}

/// The archive file set derived from `package.zio`.
pub(crate) struct PackSource {
    pub name: String,
    pub version: String,
    /// Declared `(edition N)`, defaulting to 1 — the edition the
    /// derived PACK.zio records and the lock pins.
    pub edition: u64,
    /// Declared `(dependency package constraint)` edges, keyed by
    /// package name — carried into PACK.zio `:deps` so resolution,
    /// lock and verify see one graph.
    pub deps: BTreeMap<String, String>,
    pub files: Vec<PackFile>,
}

/// Derive the archived file set from `package.zio` in `dir`.
///
/// `package.zio` is the authoring manifest (ADR-055). The archive keeps
/// the distribution manifest `PACK.zio`, so `pkg install`, the lock and
/// the extractor's entry policy stay unchanged. A module lands at the
/// namespace path its declared name implies: `(module rill.cli)` ships
/// as `zio/rill/cli.zio` and resolves through `(require :zio.rill.cli)`.
pub(crate) fn pack_source(dir: &Path) -> Result<PackSource, String> {
    let manifest_path = dir.join("package.zio");
    let label = manifest_path.display().to_string();
    let manifest = validate(&manifest_path)?;
    let package = string_field(&manifest, "name")?.to_string();
    let mut version = None;
    let mut edition = 1u64;
    let mut deps = BTreeMap::new();
    let mut files: BTreeMap<PathBuf, PathBuf> = BTreeMap::new();
    for child in vector_field(&manifest, "children")? {
        match string_field(child, "declaration")? {
            "version" => {
                if version.is_some() {
                    return Err(diagnostic(&label, child, "duplicate version declaration"));
                }
                version = Some(argument(child)?.to_string());
            }
            "module" => {
                let module = argument(child)?;
                let relative = module_path(&package, &label, child, module)?;
                let source = match child_source(child)? {
                    Some(source) => relative_path(&source, &label, child)?,
                    None => relative.clone(),
                };
                insert_pack_file(&mut files, &package, &label, child, &relative, &source)?;
            }
            "script" => {
                let script = argument_at(child, 1)?;
                let relative = relative_path(script, &label, child)?;
                insert_pack_file(
                    &mut files,
                    &package,
                    &label,
                    child,
                    &relative.clone(),
                    &relative,
                )?;
            }
            "edition" => {
                // The validator has already checked the literal's kind
                // (`:integer`); what arrives here is its text.
                let raw = argument_at(child, 0)?;
                match raw.parse::<u64>() {
                    Ok(number) if number >= 1 => {
                        if edition != 1 {
                            return Err(diagnostic(&label, child, "duplicate edition declaration"));
                        }
                        edition = number;
                    }
                    _ => {
                        return Err(diagnostic(&label, child, "edition expects an integer >= 1"));
                    }
                }
            }
            "dependency" => {
                let dep_package = argument_at(child, 0)?.to_string();
                let constraint = argument_at(child, 1)?.to_string();
                if dep_package.starts_with('#') {
                    return Err(diagnostic(
                        &label,
                        child,
                        "foreign dependencies are locked in the project zio.lock, not packed",
                    ));
                }
                parse_constraint(&constraint).map_err(|error| {
                    diagnostic(&label, child, &format!("dependency {dep_package}: {error}"))
                })?;
                if deps.insert(dep_package.clone(), constraint).is_some() {
                    return Err(diagnostic(
                        &label,
                        child,
                        &format!("duplicate dependency {dep_package}"),
                    ));
                }
            }
            _ => {}
        }
    }
    let version = version
        .ok_or_else(|| format!("{label}: package.zio needs a version declaration to pack"))?;
    // Check every declared source before the packer creates its output
    // file: a typo must not leave a truncated archive behind.
    let mut declared = Vec::with_capacity(files.len());
    for (archive, source) in files {
        let full = dir.join(&source);
        match fs::metadata(&full) {
            Ok(metadata) if metadata.is_file() => {}
            Ok(_) => {
                return Err(format!(
                    "{label}: declared source {} is not a file",
                    full.display()
                ));
            }
            Err(error) => {
                return Err(format!(
                    "{label}: cannot read declared source {}: {error}",
                    full.display()
                ));
            }
        }
        declared.push(PackFile { archive, source });
    }
    Ok(PackSource {
        name: package,
        version,
        edition,
        deps,
        files: declared,
    })
}

fn argument_at(node: &Value, index: usize) -> Result<&str, String> {
    match vector_field(node, "arguments")?.get(index) {
        Some(Value::String(value)) => Ok(value),
        _ => Err("package manifest validator returned no declaration argument".into()),
    }
}

fn child_source(node: &Value) -> Result<Option<String>, String> {
    for child in vector_field(node, "children")? {
        if string_field(child, "declaration")? == "source" {
            return Ok(Some(argument(child)?.to_string()));
        }
    }
    Ok(None)
}

/// `(module rill.cli)` in package `zio/rill` ships at `zio/rill/cli.zio`:
/// the module name is the installed path below the package namespace
/// (its leading package segment is not repeated), and the source path
/// only says where to read the file.
fn module_path(package: &str, label: &str, node: &Value, module: &str) -> Result<PathBuf, String> {
    let short = package.rsplit('/').next().unwrap_or(package);
    let segments: Vec<&str> = module.split('.').collect();
    let segments = match segments.as_slice() {
        [first, rest @ ..] if *first == short => rest,
        _ => &segments[..],
    };
    if segments.is_empty() {
        return Err(diagnostic(
            label,
            node,
            &format!("module name `{module}` needs a path below the package name"),
        ));
    }
    let mut relative = String::new();
    for segment in segments {
        if segment.is_empty()
            || !segment
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
        {
            return Err(diagnostic(
                label,
                node,
                &format!("invalid module name `{module}`"),
            ));
        }
        relative.push('/');
        relative.push_str(segment);
    }
    relative.push_str(".zio");
    Ok(PathBuf::from(relative.trim_start_matches('/')))
}

/// Reject absolute paths and parent traversal: an archived file must
/// stay under the package's own namespace directory.
fn relative_path(path: &str, label: &str, node: &Value) -> Result<PathBuf, String> {
    let candidate = PathBuf::from(path);
    if candidate.is_absolute()
        || candidate.components().any(|component| {
            matches!(
                component,
                std::path::Component::ParentDir | std::path::Component::RootDir
            )
        })
    {
        return Err(diagnostic(
            label,
            node,
            &format!("declared path `{path}` must stay inside the package"),
        ));
    }
    Ok(candidate)
}

fn insert_pack_file(
    files: &mut BTreeMap<PathBuf, PathBuf>,
    package: &str,
    label: &str,
    node: &Value,
    relative: &Path,
    source: &Path,
) -> Result<(), String> {
    let archive = Path::new(package).join(relative);
    if files
        .insert(archive.clone(), source.to_path_buf())
        .is_some()
    {
        return Err(diagnostic(
            label,
            node,
            &format!("duplicate archived file `{}`", archive.display()),
        ));
    }
    Ok(())
}

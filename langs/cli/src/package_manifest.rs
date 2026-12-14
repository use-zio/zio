//! Bootstrap the package manifest validator with no project module roots.

use std::path::{Path, PathBuf};
use std::{collections::BTreeMap, fs, sync::Arc};

use crate::pkg::parse_constraint;
use zio_core::bootstrap::{ModuleRoots, language_context};
use zio_core::bytecode::run_source;
use zio_core::reader::reader::read_package_manifest;
use zio_core::sexp::Sexp;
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
    /// The module header rewrite the archived copy needs, when the
    /// source writes the authoring spelling instead of the installed
    /// module path. `None` ships the source bytes unchanged.
    pub header: Option<HeaderRewrite>,
}

/// The installed module path written over a module header's local
/// spelling in the archive copy of the source (the declared source file
/// itself is never modified).
pub(crate) struct HeaderRewrite {
    /// Byte range of the header's name symbol, from the reader.
    pub start: usize,
    pub end: usize,
    /// The spelling the reader produced at that range.
    pub from: String,
    /// The installed module path to write there (`zio/rill/cli`).
    pub to: String,
}

impl HeaderRewrite {
    /// Apply the rewrite to the source text, guarding the byte range so
    /// a source edited between scanning and packing is refused rather
    /// than spliced at a stale offset.
    pub(crate) fn apply(&self, text: &str) -> Result<String, String> {
        if text.get(self.start..self.end) != Some(self.from.as_str()) {
            return Err(format!(
                "module header moved between packing scan and archive: expected {:?} at bytes {}..{}",
                self.from, self.start, self.end
            ));
        }
        Ok(format!(
            "{}{}{}",
            &text[..self.start],
            self.to,
            &text[self.end..]
        ))
    }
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
/// as `zio/rill/cli.zio`, its header rewritten to the installed path
/// `zio/rill/cli` in the archived copy.
pub(crate) fn pack_source(dir: &Path) -> Result<PackSource, String> {
    let manifest_path = dir.join("package.zio");
    let label = manifest_path.display().to_string();
    let manifest = validate(&manifest_path)?;
    let package = string_field(&manifest, "name")?.to_string();
    let mut version = None;
    let mut edition = 1u64;
    let mut deps = BTreeMap::new();
    let mut files: BTreeMap<PathBuf, (PathBuf, Option<HeaderRewrite>)> = BTreeMap::new();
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
                let installed = Path::new(&package).join(&relative);
                let header =
                    module_header_rewrite(dir, &label, child, module, &source, &installed)?;
                insert_pack_file(
                    &mut files, &package, &label, child, &relative, &source, header,
                )?;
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
                    None,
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
    for (archive, (source, header)) in files {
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
        declared.push(PackFile {
            archive,
            source,
            header,
        });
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
    files: &mut BTreeMap<PathBuf, (PathBuf, Option<HeaderRewrite>)>,
    package: &str,
    label: &str,
    node: &Value,
    relative: &Path,
    source: &Path,
    header: Option<HeaderRewrite>,
) -> Result<(), String> {
    let archive = Path::new(package).join(relative);
    if files
        .insert(archive.clone(), (source.to_path_buf(), header))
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

/// The module path a packed archive file installs as:
/// `zio/rill/cli.zio` → `zio/rill/cli`.
fn installed_module_path(archive: &Path) -> String {
    archive
        .with_extension("")
        .components()
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

/// Decide the header rewrite one declared module source needs.
///
/// ADR-098: an importable module file's header names the path it is
/// installed under. A source may write the manifest's module name
/// (`rill/cli`, from `(module rill.cli …)`) or already the installed
/// path (`zio/rill/cli`); the authoring spelling is rewritten to the
/// installed path in the ARCHIVED copy, the installed path is kept
/// verbatim, and any other header is refused. The declared source file
/// is never modified, and the header itself is validated by the
/// language's own declaration parser.
fn module_header_rewrite(
    dir: &Path,
    label: &str,
    node: &Value,
    declared: &str,
    source: &Path,
    installed: &Path,
) -> Result<Option<HeaderRewrite>, String> {
    let full = dir.join(source);
    let text = fs::read_to_string(&full).map_err(|error| {
        format!(
            "{label}: cannot read declared module source {}: {error}",
            full.display()
        )
    })?;
    // The rewrite splices a byte range the reader recorded: the located
    // reader must produce spans, or the header cannot be rewritten.
    let forms =
        zio_core::reader::reader::read_program_with_source(&text, zio_core::span::SourceId(0))
            .map_err(|error| {
                diagnostic(
                    label,
                    node,
                    &format!(
                        "cannot read declared module source {}: {error}",
                        full.display()
                    ),
                )
            })?;
    // A source that does not open with a module header has nothing to
    // rewrite: it ships unchanged and the language's own loader decides
    // whether it is importable.
    let Some(first) = forms.first() else {
        return Ok(None);
    };
    if !zio_core::module::is_module_header_form(first) {
        return Ok(None);
    }
    let Sexp::List(items, _) = first else {
        unreachable!("is_module_header_form checked the list shape");
    };
    let args: Vec<Sexp> = items.iter().skip(1).cloned().collect();
    // A header that IS present is held to the language's own rule: a
    // malformed declaration, a retired name spelling or a wrapped body
    // is refused rather than silently archived.
    zio_core::module::parse_module_declaration(&args)
        .map_err(|error| diagnostic(label, node, &error.to_string()))?;
    let (name, span) = match items.get(1) {
        Some(Sexp::Symbol(name, Some(span))) => (name.clone(), *span),
        _ => {
            return Err(diagnostic(
                label,
                node,
                &format!(
                    "declared module source {} has no readable header name position; cannot rewrite it to {installed:?}",
                    full.display()
                ),
            ));
        }
    };
    let installed = installed_module_path(installed);
    let written = zio_core::module::module_path_segments(&name);
    if written == zio_core::module::module_path_segments(&installed) {
        return Ok(None);
    }
    if written != zio_core::module::module_path_segments(declared) {
        return Err(diagnostic(
            label,
            node,
            &format!(
                "declared module source {} names module {name:?}, which is neither \
                 the manifest module {declared:?} nor its installed path {installed:?}",
                full.display()
            ),
        ));
    }
    Ok(Some(HeaderRewrite {
        start: span.start.0,
        end: span.end.0,
        from: name,
        to: installed,
    }))
}

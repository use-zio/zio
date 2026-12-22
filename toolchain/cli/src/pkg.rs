//! `zio pkg` — pack management: the distribution layer for capability
//! packs (WP-08, docs/design/packages.org).
//!
//! Project manifest (`zio.pkg`) declares deps; the resolver picks the
//! highest registry version satisfying each constraint; the lockfile
//! (`zio.lock`) records the chosen version and the archive's sha256 —
//! the content identity a reinstall must reproduce byte for byte.
//! Installing never grants anything: locked pack cache dirs become
//! ordinary module roots (the same `ModuleRoots` machinery as
//! `--lib-dir`), and pack code still runs under whatever capabilities
//! the launcher granted.
//!
//! Every file this layer reads or writes — manifest, lockfile, registry
//! index, pack manifest — is a zio data literal parsed by the same
//! reader as source code. One grammar, two consumers: the CLI here and
//! any zio tool can `(read-syntax)` all of them, with no conversion
//! layer in between. Emission is deterministic (keys sorted, fixed
//! layout) so a regenerate never diffs.
//!
//! Networking here is CLI-infrastructure — a dedicated agent with
//! redirects — deliberately separate from the language's zero-redirect
//! `host/http-request` capability surface. Local directory sources and
//! offline installs never touch the network at all.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use sha2::{Digest, Sha256};
use zio_core::reader;
use zio_core::sexp::Sexp;

const MANIFEST: &str = "zio.pkg";
const LOCK: &str = "zio.lock";
const PACK_MANIFEST: &str = "PACK.zio";
const REGISTRY_INDEX: &str = "packs.zio";
const REDIRECT_LIMIT: u32 = 5;

// ── Shared plumbing ─────────────────────────────────────────────

pub(crate) fn zio_home() -> PathBuf {
    if let Some(home) = std::env::var_os("ZIO_HOME") {
        return PathBuf::from(home);
    }
    std::env::var_os("HOME")
        .map(|home| PathBuf::from(home).join(".zio"))
        .unwrap_or_else(|| PathBuf::from(".zio"))
}

fn packs_dir() -> PathBuf {
    zio_home().join("packs")
}

/// The global manifest: `$ZIO_HOME/global.zio`, in the same zio-data
/// lock format as a project `zio.lock` (`:schema 1`, `:packs {…}`). A
/// global add writes version + sha256; a global remove deletes the
/// entry; `install -g` re-materializes every entry. Global packs never
/// touch a project's `zio.lock` and never widen the project lock's
/// pack roots — script authorization roots read the project lock only.
const GLOBAL_MANIFEST: &str = "global.zio";

fn global_manifest_path() -> PathBuf {
    zio_home().join(GLOBAL_MANIFEST)
}

/// Retained verified archives: the exact bytes each install validated
/// against the lock, kept so `pkg verify` can hold the cache tree
/// against a concrete authority instead of the (cache-resident, hence
/// forgeable) integrity sidecar.
fn archives_dir() -> PathBuf {
    zio_home().join("archives")
}

pub(crate) fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buf).map_err(|e| e.to_string())?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

// ── Data files: one zio data literal per file ───────────────────
//
// Manifest, lockfile, registry index and pack manifest share the
// language's reader — the grammar a manifest accepts is the grammar
// zio accepts, so there is no dialect to drift. The parse side is the
// real `zio_core::reader`; the write side is a fixed-layout emitter
// (sorted keys, 72-column inline budget) so regeneration is stable.

/// The data shapes pkg files may contain. Lists, symbols, floats and
/// nil are code-flavoured values, not pkg data, and are refused with
/// the reason — the contract is the same strictness the constraint
/// grammar keeps.
enum Data {
    Bool(bool),
    Int(i64),
    Str(String),
    Vec(Vec<Data>),
    Map(BTreeMap<String, Data>),
}

impl Data {
    fn get(&self, key: &str) -> Option<&Data> {
        match self {
            Data::Map(map) => map.get(key),
            _ => None,
        }
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            Data::Str(s) => Some(s),
            _ => None,
        }
    }

    fn as_int(&self) -> Option<i64> {
        match self {
            Data::Int(i) => Some(*i),
            _ => None,
        }
    }

    fn as_map(&self) -> Option<&BTreeMap<String, Data>> {
        match self {
            Data::Map(map) => Some(map),
            _ => None,
        }
    }
}

fn sexp_to_data(sexp: &Sexp, what: &str) -> Result<Data, String> {
    match sexp {
        Sexp::Boolean(b) => Ok(Data::Bool(*b)),
        Sexp::Integer(i, _) => Ok(Data::Int(*i)),
        Sexp::String(s, _) => Ok(Data::Str(s.clone())),
        Sexp::Vector(items, _) => Ok(Data::Vec(
            items
                .iter()
                .map(|item| sexp_to_data(item, what))
                .collect::<Result<Vec<_>, String>>()?,
        )),
        Sexp::Map(entries, _) => {
            let mut map = BTreeMap::new();
            for (key, value) in entries {
                let name = match key {
                    // Keyword keys are the house style; string keys are
                    // accepted for names a keyword cannot spell.
                    Sexp::Keyword(name, _) | Sexp::String(name, _) => name.clone(),
                    other => {
                        return Err(format!(
                            "{what}: map key {other:?} is not a keyword or string"
                        ));
                    }
                };
                map.insert(name, sexp_to_data(value, what)?);
            }
            Ok(Data::Map(map))
        }
        other => Err(format!(
            "{what}: {other:?} is not pkg data (strings, integers, booleans, vectors, keyword-keyed maps)"
        )),
    }
}

/// Parse a pkg file: exactly one data literal, comments allowed.
fn read_data(path: &Path) -> Result<Data, String> {
    let text =
        fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let what = path.display().to_string();
    let forms =
        reader::read_program(&text).map_err(|e| format!("{what} is not valid zio data: {e}"))?;
    if forms.len() != 1 {
        return Err(format!(
            "{what}: expected exactly one data literal, found {}",
            forms.len()
        ));
    }
    sexp_to_data(&forms[0], &what)
}

fn quote_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// A name spelled as a keyword when the reader is guaranteed to give
/// the same string back; anything else falls back to a string key.
fn key_token(name: &str) -> String {
    let keyword_safe = name.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "+._!?$&*-".contains(c));
    if keyword_safe {
        format!(":{name}")
    } else {
        quote_string(name)
    }
}

/// Inline rendering for small values; `None` once the line passes the
/// budget, which is what pushes nested maps onto their own lines.
fn render_inline(value: &Data) -> Option<String> {
    const INLINE_BUDGET: usize = 72;
    let text = match value {
        Data::Bool(b) => b.to_string(),
        Data::Int(i) => i.to_string(),
        Data::Str(s) => quote_string(s),
        Data::Vec(items) => {
            let mut out = String::from("[");
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(' ');
                }
                out.push_str(&render_inline(item)?);
            }
            out.push(']');
            out
        }
        Data::Map(map) => {
            let mut out = String::from("{");
            for (index, (key, value)) in map.iter().enumerate() {
                if index > 0 {
                    out.push(' ');
                }
                out.push_str(&key_token(key));
                out.push(' ');
                out.push_str(&render_inline(value)?);
            }
            out.push('}');
            out
        }
    };
    (text.len() <= INLINE_BUDGET).then_some(text)
}

/// Pretty rendering: the first key hugs the opening brace, later keys
/// hang at one space past it, and a child too wide for inline sits at
/// the same column — `{:packs {:mcp {:version "…"}}}` prints as
/// `{:packs\n {:mcp\n  {:version "…"}}}`.
fn render_pretty(value: &Data, brace_col: usize) -> String {
    match value {
        Data::Map(map) => {
            let entry_col = brace_col + 1;
            let mut out = String::from("{");
            for (index, (key, value)) in map.iter().enumerate() {
                if index > 0 {
                    out.push('\n');
                    out.push_str(&" ".repeat(entry_col));
                }
                out.push_str(&key_token(key));
                match render_inline(value) {
                    Some(inline) => {
                        out.push(' ');
                        out.push_str(&inline);
                    }
                    None => {
                        out.push('\n');
                        out.push_str(&" ".repeat(entry_col));
                        out.push_str(&render_pretty(value, entry_col));
                    }
                }
            }
            out.push('}');
            out
        }
        Data::Vec(items) => {
            let item_col = brace_col + 1;
            let mut out = String::from("[");
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push('\n');
                    out.push_str(&" ".repeat(item_col));
                }
                match render_inline(item) {
                    Some(inline) => {
                        out.push_str(&inline);
                    }
                    None => {
                        out.push_str(&" ".repeat(item_col + 1));
                        out.push_str(&render_pretty(item, item_col + 1));
                    }
                }
            }
            out.push(']');
            out
        }
        _ => unreachable!("leaves always render inline"),
    }
}

/// Render a data file: optional comment header, pretty layout, newline.
fn render_data_text(header: Option<&str>, value: &Data) -> String {
    let mut text = String::new();
    if let Some(header) = header {
        text.push_str(&format!(";; {header}\n"));
    }
    text.push_str(&render_pretty(value, 0));
    text.push('\n');
    text
}

fn write_data(path: &Path, header: Option<&str>, value: &Data) -> Result<(), String> {
    fs::write(path, render_data_text(header, value))
        .map_err(|e| format!("cannot write {}: {e}", path.display()))
}

// ── Version constraints ─────────────────────────────────────────
// Three forms only (docs/design/packages.org): exact "X.Y.Z", caret
// "^X" / "^X.Y" / "^X.Y.Z" (>= floor, same major), and the implicit
// "any" an unconstrained `pkg add NAME` produces. Anything else is
// rejected — the grammar is a contract, not a measure of parser
// tolerance.

type Version = (u64, u64, u64);

pub(crate) fn parse_version(text: &str) -> Result<Version, String> {
    let parts: Vec<&str> = text.split('.').collect();
    if parts.len() != 3 {
        return Err(format!("version \"{text}\" is not X.Y.Z"));
    }
    let mut out = [0u64; 3];
    for (index, part) in parts.iter().enumerate() {
        out[index] = part
            .parse::<u64>()
            .map_err(|_| format!("version \"{text}\" component \"{part}\" is not a number"))?;
    }
    Ok((out[0], out[1], out[2]))
}

fn format_version(version: &Version) -> String {
    format!("{}.{}.{}", version.0, version.1, version.2)
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Constraint {
    Exact(Version),
    Caret(Version),
    Any,
}

pub(crate) fn parse_constraint(text: &str) -> Result<Constraint, String> {
    if let Some(rest) = text.strip_prefix('^') {
        // "^X" and "^X.Y" are the common shorthands: floor X.0.0 /
        // X.Y.0, same major.
        let parts: Vec<&str> = rest.split('.').collect();
        if parts.len() == 1 {
            let major = parts[0]
                .parse::<u64>()
                .map_err(|_| format!("constraint \"{text}\" component is not a number"))?;
            return Ok(Constraint::Caret((major, 0, 0)));
        }
        if parts.len() == 2 {
            let major = parts[0]
                .parse::<u64>()
                .map_err(|_| format!("constraint \"{text}\" component is not a number"))?;
            let minor = parts[1]
                .parse::<u64>()
                .map_err(|_| format!("constraint \"{text}\" component is not a number"))?;
            return Ok(Constraint::Caret((major, minor, 0)));
        }
        return Ok(Constraint::Caret(parse_version(rest)?));
    }
    Ok(Constraint::Exact(parse_version(text)?))
}

fn constraint_matches(constraint: &Constraint, version: &Version) -> bool {
    match constraint {
        Constraint::Exact(want) => want == version,
        // Caret upgrades within one major version: >= floor, < next major.
        Constraint::Caret(floor) => version.0 == floor.0 && *version >= *floor,
        Constraint::Any => true,
    }
}

// ── Manifest and lockfile ───────────────────────────────────────

fn read_manifest(project: &Path) -> Result<Data, String> {
    let path = project.join(MANIFEST);
    let value = read_data(&path)?;
    if value.get("schema").and_then(Data::as_int) != Some(1) {
        return Err(format!("{}: unsupported schema (want 1)", path.display()));
    }
    Ok(value)
}

fn require_manifest(project: &Path) -> Result<(), String> {
    if project.join(MANIFEST).exists() {
        Ok(())
    } else {
        Err(format!(
            "no {MANIFEST} in {}; run `zio pkg init` first",
            project.display()
        ))
    }
}

/// A declared dependency: target package plus constraint. Two spellings
/// (docs/design/packages.org): the plain `{:rill "^0.5"}` form — the
/// package is the alias — and the renamed `{:http {:package
/// "vendor/http" :version "^2"}}` form that separates the local name
/// the project writes in source from the package that ships it.
#[derive(Clone, Debug, PartialEq)]
struct DepSpec {
    package: String,
    constraint: String,
}

fn parse_dep_spec(alias: &str, value: &Data, what: &str) -> Result<DepSpec, String> {
    match value {
        Data::Str(constraint) => Ok(DepSpec {
            package: alias.to_string(),
            constraint: constraint.clone(),
        }),
        Data::Map(_) => {
            let package = value.get("package").and_then(Data::as_str).unwrap_or(alias);
            let constraint = value
                .get("version")
                .and_then(Data::as_str)
                .ok_or_else(|| {
                    format!("{what}: dependency \"{alias}\" has no :version constraint")
                })?
                .to_string();
            Ok(DepSpec {
                package: package.to_string(),
                constraint,
            })
        }
        _ => Err(format!(
            "{what}: dependency \"{alias}\" is neither a constraint string nor a {{:package :version}} map"
        )),
    }
}

/// A dependency's lock key: the package pinned to the major its
/// constraint implies. Two majors of one package are two keys — that
/// is the coexistence contract; one major is one key, whatever the
/// aliases pointing at it.
fn dep_key(spec: &DepSpec) -> Result<String, String> {
    let constraint = parse_constraint(&spec.constraint)
        .map_err(|error| format!("dependency {}: {error}", spec.package))?;
    let major = match constraint {
        Constraint::Exact(version) | Constraint::Caret(version) => version.0,
        Constraint::Any => {
            return Err(format!(
                "dependency {}: no version constraint; add one with `zio pkg add {}@^X.Y`",
                spec.package, spec.package
            ));
        }
    };
    Ok(pack_key(&spec.package, major))
}

fn pack_key(package: &str, major: u64) -> String {
    format!("{package}@{major}")
}

/// Split `"package@major"` back into its parts.
fn split_pack_key(key: &str) -> Result<(String, u64), String> {
    let Some((package, major)) = key.rsplit_once('@') else {
        return Err(format!("pack key \"{key}\" is not package@major"));
    };
    if package.is_empty() || major.is_empty() || !major.chars().all(|c| c.is_ascii_digit()) {
        return Err(format!("pack key \"{key}\" is not package@major"));
    }
    let major = major
        .parse::<u64>()
        .map_err(|_| format!("pack key \"{key}\" has a major that is not a number"))?;
    Ok((package.to_string(), major))
}
/// A foreign dependency reference: `#js/lodash-es` or the scoped
/// `#js@scope/name`. The head names the ecosystem; the rest is the
/// real upstream package name — the `@` of a scope belongs to the
/// name and is never dropped.
fn foreign_ref(reference: &str) -> Result<Option<(String, String)>, String> {
    let Some(rest) = reference.strip_prefix('#') else {
        return Ok(None);
    };
    let Some(sep) = rest.find(['/', '@']) else {
        return Err(format!(
            "foreign dependency \"{reference}\" is not #<ecosystem>/<name>"
        ));
    };
    let ecosystem = &rest[..sep];
    let package = match rest.as_bytes()[sep] {
        b'@' => &rest[sep..],  // `#js@scope/name` -> `@scope/name`
        _ => &rest[sep + 1..], // `#js/lodash-es` -> `lodash-es`
    };
    if ecosystem.is_empty()
        || package.is_empty()
        || package == "@"
        || !ecosystem.bytes().all(|b| b.is_ascii_alphanumeric())
    {
        return Err(format!(
            "foreign dependency \"{reference}\" is not #<ecosystem>/<name>"
        ));
    }
    if package.split('/').any(|part| part == "..") || package.starts_with('.') {
        return Err(format!(
            "foreign dependency \"{reference}\": invalid package name"
        ));
    }
    Ok(Some((ecosystem.to_string(), package.to_string())))
}

/// The project roots partitioned: pack roots feed the resolution
/// fixpoint; foreign references (`#js/...`) are graph leaves resolved
/// against the registry's audited foreign section. The foreign tuple
/// is (alias, ecosystem, package, spec).
fn partition_roots(
    roots: &BTreeMap<String, DepSpec>,
) -> Result<
    (
        BTreeMap<String, DepSpec>,
        Vec<(String, String, String, DepSpec)>,
    ),
    String,
> {
    let mut packs = BTreeMap::new();
    let mut foreign = Vec::new();
    for (alias, spec) in roots {
        match foreign_ref(&spec.package)? {
            Some((ecosystem, package)) => {
                foreign.push((alias.clone(), ecosystem, package, spec.clone()));
            }
            None => {
                packs.insert(alias.clone(), spec.clone());
            }
        }
    }
    Ok((packs, foreign))
}

fn manifest_deps(project: &Path) -> Result<BTreeMap<String, DepSpec>, String> {
    let manifest = read_manifest(project)?;
    let mut deps = BTreeMap::new();
    match manifest.get("deps") {
        Some(Data::Map(map)) => {
            for (name, value) in map {
                deps.insert(name.clone(), parse_dep_spec(name, value, MANIFEST)?);
            }
        }
        Some(_) => return Err(format!("{MANIFEST}: \"deps\" must be a map")),
        None => {}
    }
    Ok(deps)
}

fn manifest_registry(project: &Path) -> Result<Option<String>, String> {
    let manifest = read_manifest(project)?;
    Ok(manifest
        .get("registry")
        .and_then(Data::as_str)
        .map(str::to_string))
}

/// The language edition the project accepts. A dependency whose own
/// edition is newer than this is refused: edition gating is what makes
/// a future incompatible syntax change a resolution error instead of
/// a runtime surprise. Absent means edition 1.
fn manifest_edition(project: &Path) -> Result<u64, String> {
    let manifest = read_manifest(project)?;
    match manifest.get("edition") {
        None => Ok(1),
        Some(Data::Int(number)) if *number >= 1 => Ok(*number as u64),
        Some(_) => Err(format!("{MANIFEST}: \"edition\" must be an integer >= 1")),
    }
}

/// One locked pack: the resolved identity a reinstall must reproduce.
#[derive(Clone)]
struct LockPack {
    package: String,
    major: u64,
    version: String,
    sha256: String,
    edition: u64,
    /// Dependency edges: local alias -> child lock key.
    deps: BTreeMap<String, String>,
}

/// The project lockfile. Schema 2 (ADR-087 D5): `:packs` keyed by
/// `package@major`, each entry recording `:version`, `:sha256`,
/// `:edition` and its `:deps` edges, plus a `:foreign` section per
/// ecosystem. Schema 1 files read as before and upgrade on the next
/// write: the key loses nothing (package = key, major = the version's
/// major), edges and editions default empty / 1.
#[derive(Clone, Default)]
struct LockFile {
    /// The schema the file declared: 1 (legacy), 2, or 0 when no file
    /// exists yet. Writes always emit schema 2; the field only tells
    /// consumers how much of the entry they may trust.
    schema: u64,
    packs: BTreeMap<String, LockPack>,
    /// ecosystem -> package -> (version, integrity). Only entries with
    /// a complete identity and digest are ever accepted — a foreign
    /// line without both is refused with the cause, never carried.
    foreign: BTreeMap<String, BTreeMap<String, (String, String)>>,
}

fn parse_foreign(
    value: &Data,
    what: &str,
) -> Result<BTreeMap<String, BTreeMap<String, (String, String)>>, String> {
    let mut out = BTreeMap::new();
    let Some(Data::Map(sections)) = value.get("foreign") else {
        if value.get("foreign").is_some() {
            return Err(format!("{what}: \"foreign\" must be a map"));
        }
        return Ok(out);
    };
    for (ecosystem, names) in sections {
        let Data::Map(names) = names else {
            return Err(format!("{what}: foreign \"{ecosystem}\" must be a map"));
        };
        let mut section = BTreeMap::new();
        for (name, entry) in names {
            let version = entry
                .get("version")
                .and_then(Data::as_str)
                .filter(|text| !text.is_empty())
                .ok_or_else(|| format!("{what}: foreign {ecosystem}/{name} has no :version"))?
                .to_string();
            let integrity = entry
                .get("integrity")
                .and_then(Data::as_str)
                .filter(|text| !text.is_empty())
                .ok_or_else(|| {
                    format!(
                        "{what}: foreign {ecosystem}/{name} has no :integrity — only entries with a complete identity and digest are accepted"
                    )
                })?
                .to_string();
            section.insert(name.clone(), (version, integrity));
        }
        out.insert(ecosystem.clone(), section);
    }
    Ok(out)
}

/// Locked packs: key -> identity. An empty map with no file.
fn read_lock(project: &Path) -> Result<LockFile, String> {
    let path = project.join(LOCK);
    if !path.exists() {
        return Ok(LockFile::default());
    }
    read_lock_value(&read_data(&path)?, &path)
}

fn read_lock_value(value: &Data, path: &Path) -> Result<LockFile, String> {
    let what = path.display().to_string();
    let mut lock = LockFile {
        schema: value.get("schema").and_then(Data::as_int).unwrap_or(0) as u64,
        ..LockFile::default()
    };
    match value.get("schema").and_then(Data::as_int) {
        Some(1) | Some(2) => {}
        other => {
            return Err(format!(
                "{what}: unsupported schema (want 1 or 2, got {})",
                other
                    .map(|n| n.to_string())
                    .unwrap_or_else(|| "none".to_string())
            ));
        }
    }
    match value.get("packs") {
        Some(Data::Map(map)) => {
            for (key, entry) in map {
                let version = entry
                    .get("version")
                    .and_then(Data::as_str)
                    .ok_or_else(|| format!("{what}: pack \"{key}\" has no version"))?
                    .to_string();
                let sha256 = entry
                    .get("sha256")
                    .and_then(Data::as_str)
                    .ok_or_else(|| format!("{what}: pack \"{key}\" has no sha256"))?
                    .to_string();
                // Schema 2 keys are `package@major`; schema 1 spelled
                // the bare package and the major rides on the version.
                let (package, major) = match split_pack_key(key) {
                    Ok(parts) => parts,
                    Err(error) if lock.schema >= 2 => return Err(format!("{what}: {error}")),
                    Err(_) => {
                        let parsed = parse_version(&version)
                            .map_err(|error| format!("{what}: pack \"{key}\": {error}"))?;
                        (key.clone(), parsed.0)
                    }
                };
                check_pack_name(&package)?;
                if lock.schema >= 2 && *key != pack_key(&package, major) {
                    return Err(format!("{what}: noncanonical pack key {key}"));
                }
                if major != parse_version(&version)?.0 {
                    return Err(format!(
                        "{what}: pack \"{key}\" declares version {version} but its key pins major {major}"
                    ));
                }
                let edition = match entry.get("edition") {
                    None => 1,
                    Some(Data::Int(n)) if *n >= 1 => *n as u64,
                    Some(_) => {
                        return Err(format!(
                            "{what}: pack \"{key}\" edition must be an integer >= 1"
                        ));
                    }
                };
                let mut deps = BTreeMap::new();
                match entry.get("deps") {
                    None => {}
                    Some(Data::Map(edges)) => {
                        for (alias, child) in edges {
                            let child = child.as_str().ok_or_else(|| {
                                format!("{what}: pack \"{key}\" edge \"{alias}\" is not a lock key")
                            })?;
                            split_pack_key(child).map_err(|error| {
                                format!("{what}: pack \"{key}\" edge \"{alias}\": {error}")
                            })?;
                            deps.insert(alias.clone(), child.to_string());
                        }
                    }
                    Some(_) => {
                        return Err(format!("{what}: pack \"{key}\" \"deps\" must be a map"));
                    }
                }
                lock.packs.insert(
                    pack_key(&package, major),
                    LockPack {
                        package,
                        major,
                        version,
                        sha256,
                        edition,
                        deps,
                    },
                );
            }
        }
        Some(_) => return Err(format!("{what}: \"packs\" must be a map")),
        None => {}
    }
    lock.foreign = parse_foreign(value, &what)?;
    Ok(lock)
}

fn lock_data(lock: &LockFile) -> Data {
    let mut packs = BTreeMap::new();
    for (key, pack) in &lock.packs {
        let mut entry = BTreeMap::new();
        entry.insert(
            "deps".to_string(),
            Data::Map(
                pack.deps
                    .iter()
                    .map(|(alias, child)| (alias.clone(), Data::Str(child.clone())))
                    .collect(),
            ),
        );
        entry.insert("edition".to_string(), Data::Int(pack.edition as i64));
        entry.insert("sha256".to_string(), Data::Str(pack.sha256.clone()));
        entry.insert("version".to_string(), Data::Str(pack.version.clone()));
        packs.insert(key.clone(), Data::Map(entry));
    }
    let mut top = BTreeMap::new();
    top.insert("packs".to_string(), Data::Map(packs));
    top.insert("schema".to_string(), Data::Int(2));
    if !lock.foreign.is_empty() {
        top.insert(
            "foreign".to_string(),
            Data::Map(
                lock.foreign
                    .iter()
                    .map(|(ecosystem, names)| {
                        (
                            ecosystem.clone(),
                            Data::Map(
                                names
                                    .iter()
                                    .map(|(name, (version, integrity))| {
                                        (
                                            name.clone(),
                                            Data::Map(BTreeMap::from([
                                                (
                                                    "integrity".to_string(),
                                                    Data::Str(integrity.clone()),
                                                ),
                                                ("version".to_string(), Data::Str(version.clone())),
                                            ])),
                                        )
                                    })
                                    .collect(),
                            ),
                        )
                    })
                    .collect(),
            ),
        );
    }
    Data::Map(top)
}

fn render_lock(lock: &LockFile) -> String {
    render_data_text(
        Some("Generated by zio pkg — resolve deps in zio.pkg, not here."),
        &lock_data(lock),
    )
}

/// Write the lock only when the rendered bytes differ from what is on
/// disk — regeneration must not diff, and a no-op install must not
/// touch the file at all. A failed update never reaches this call, so
/// the previous lock survives untouched.
fn write_lock_if_changed(project: &Path, lock: &LockFile) -> Result<(), String> {
    let text = render_lock(lock);
    let path = project.join(LOCK);
    if path.exists()
        && fs::read_to_string(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?
            == text
    {
        return Ok(());
    }
    fs::write(&path, text).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// Global packs, in the same shape as a project lockfile but stored at
/// `$ZIO_HOME/global.zio`. Missing file = empty map, so a first global
/// add never needs an init step.
fn read_global_lock() -> Result<BTreeMap<String, (String, String)>, String> {
    let path = global_manifest_path();
    if !path.exists() {
        return Ok(BTreeMap::new());
    }
    let value = read_data(&path)?;
    if value.get("schema").and_then(Data::as_int) != Some(1) {
        return Err(format!("{}: unsupported schema (want 1)", path.display()));
    }
    let mut packs = BTreeMap::new();
    match value.get("packs") {
        Some(Data::Map(map)) => {
            for (name, entry) in map {
                let version = entry
                    .get("version")
                    .and_then(Data::as_str)
                    .ok_or_else(|| format!("{GLOBAL_MANIFEST}: pack \"{name}\" has no version"))?
                    .to_string();
                let sha256 = entry
                    .get("sha256")
                    .and_then(Data::as_str)
                    .ok_or_else(|| format!("{GLOBAL_MANIFEST}: pack \"{name}\" has no sha256"))?
                    .to_string();
                packs.insert(name.clone(), (version, sha256));
            }
        }
        Some(_) => return Err(format!("{GLOBAL_MANIFEST}: \"packs\" must be a map")),
        None => {}
    }
    Ok(packs)
}

fn write_global_lock(packs: &BTreeMap<String, (String, String)>) -> Result<(), String> {
    let mut entries = BTreeMap::new();
    for (name, (version, sha256)) in packs {
        entries.insert(
            name.clone(),
            Data::Map(BTreeMap::from([
                ("version".to_string(), Data::Str(version.clone())),
                ("sha256".to_string(), Data::Str(sha256.clone())),
            ])),
        );
    }
    let lock = Data::Map(BTreeMap::from([
        ("schema".to_string(), Data::Int(1)),
        ("packs".to_string(), Data::Map(entries)),
    ]));
    write_data(
        &global_manifest_path(),
        Some("Generated by zio — global pack manifest; project zio.lock files are separate."),
        &lock,
    )
}

/// Rewrite the manifest with one dep added. Unknown keys survive the
/// round trip; formatting is normalized by the emitter.
fn set_manifest_dep(project: &Path, name: &str, constraint: &str) -> Result<(), String> {
    let path = project.join(MANIFEST);
    let mut manifest = match read_data(&path)? {
        Data::Map(map) => map,
        _ => return Err(format!("{MANIFEST} is not a map")),
    };
    let deps = manifest
        .entry("deps".to_string())
        .or_insert_with(|| Data::Map(BTreeMap::new()));
    match deps {
        Data::Map(map) => {
            map.insert(name.to_string(), Data::Str(constraint.to_string()));
        }
        _ => return Err(format!("{MANIFEST}: \"deps\" must be a map")),
    }
    write_data(&path, None, &Data::Map(manifest))
}

fn drop_manifest_dep(project: &Path, name: &str) -> Result<(), String> {
    let path = project.join(MANIFEST);
    let mut manifest = match read_data(&path)? {
        Data::Map(map) => map,
        _ => return Err(format!("{MANIFEST} is not a map")),
    };
    if let Some(Data::Map(deps)) = manifest.get_mut("deps") {
        deps.remove(name);
    }
    write_data(&path, None, &Data::Map(manifest))
}

// ── Lock → language boundary: module identity queries ───────────

/// One locked pack as the language layer sees it. The module identity
/// tuple (ADR-087 D5.3) is (package, major, sha256, module path): the
/// first three plus the authorization root live here, the path is the
/// module's own location under `root`.
pub struct LockedPack {
    pub package: String,
    pub major: u64,
    pub sha256: String,
    /// Cache root the loader mounts for this pack.
    pub root: PathBuf,
    /// Dependency edges: local alias -> child lock key. The graph stays
    /// queryable so a resolver can scope requires to the edges instead
    /// of flat-granting every locked root, and disambiguate same-name
    /// majors by the (package, major) identity.
    pub deps: BTreeMap<String, String>,
}

/// A foreign dependency pinned in the lock's `:foreign` section.
pub struct ForeignLock {
    pub ecosystem: String,
    pub name: String,
    pub version: String,
    pub integrity: String,
}

/// The locked graph, queryable exactly like the schema-2 lock: packs
/// by key with their alias edges, the project's root aliases resolved
/// to nodes, and the foreign section. Each pack's `root` is its flat
/// cache root; consumers that must respect dependency edges (module
/// identity, same-name major disambiguation) read this graph.
pub struct LockedGraph {
    pub packs: BTreeMap<String, LockedPack>,
    /// Manifest alias -> lock key, for the roots the project declared.
    pub roots: BTreeMap<String, String>,
    pub foreign: Vec<ForeignLock>,
    /// The canonical project root, when this path owns a project. A
    /// project with no lock still has one — `self/…` anchors there.
    pub project_root: Option<PathBuf>,
}

/// The locked graph of one project, audited before it is handed to the
/// language layer.
///
/// Every refusal here happens BEFORE any code runs: a missing pack, a
/// digest that does not match the cache, an edge that dangles, a
/// dependency the lock does not answer, or a project tree that
/// shadows a locked package root. A runtime that resolves against a
/// damaged lock resolves against a fiction.
pub fn locked_graph(project: &Path) -> Result<LockedGraph, String> {
    if crate::pkg_git::is_lock_v3(project)?
        || (crate::pkg_git::has_package_zio(project) && !project.join(MANIFEST).exists())
    {
        return crate::pkg_git::locked_graph_v3(project);
    }
    let has_lock = project.join(LOCK).try_exists().map_err(|e| e.to_string())?;
    let has_manifest = project
        .join(MANIFEST)
        .try_exists()
        .map_err(|e| e.to_string())?;
    let mut graph = LockedGraph {
        packs: BTreeMap::new(),
        roots: BTreeMap::new(),
        foreign: Vec::new(),
        project_root: None,
    };
    // A project root is a project even with no lock: `self/…` anchors
    // there, and the pack graph is simply empty.
    if has_lock || has_manifest {
        graph.project_root = Some(
            project
                .canonicalize()
                .map_err(|e| format!("{}: {e}", project.display()))?,
        );
    }
    if !has_lock {
        // A manifest that declares dependencies without a lock is a
        // project whose identity is unknown: resolving it against
        // whatever the cache happens to hold would be a guess.
        if has_manifest {
            let deps = manifest_deps(project)?;
            if !deps.is_empty() {
                return Err(format!(
                    "{MANIFEST} declares dependencies but {LOCK} is missing; run `zio pkg install`"
                ));
            }
        }
        return Ok(graph);
    }
    let lock = read_lock(project)?;
    require_manifest(project)?;
    let (roots, foreign) = partition_roots(&manifest_deps(project)?)?;
    let problems = validate_pack_roots(&lock, &roots, manifest_edition(project)?)?;
    if let Some(problem) = problems.first() {
        return Err(problem.clone());
    }
    for (alias, spec) in roots {
        graph.roots.insert(alias, dep_key(&spec)?);
    }
    for (alias, ecosystem, package, spec) in foreign {
        let (version, _) = lock
            .foreign
            .get(&ecosystem)
            .and_then(|m| m.get(&package))
            .ok_or_else(|| format!("{MANIFEST} dependency {alias} is missing from {LOCK}"))?;
        if !constraint_matches(
            &parse_constraint(&spec.constraint)?,
            &parse_version(version)?,
        ) {
            return Err(format!(
                "{alias}: locked version {version} does not satisfy {}",
                spec.constraint
            ));
        }
    }
    for (key, pack) in &lock.packs {
        // The cache is the lock's materialization: missing, damaged or
        // disagreeing with the lock's own edges is a refusal, not a
        // degraded run.
        audit_locked_pack(key, pack, &lock)?;
        graph.packs.insert(
            key.clone(),
            LockedPack {
                package: pack.package.clone(),
                major: pack.major,
                sha256: pack.sha256.clone(),
                root: packs_dir().join(&pack.package).join(&pack.version),
                deps: pack.deps.clone(),
            },
        );
    }
    // A directory in the project tree named like a locked package is a
    // same-name forgery: the loader would have two roots for one
    // identity, and the project one is the one the program wrote.
    for (key, pack) in &lock.packs {
        let forged = project.join(&pack.package);
        if forged.exists() {
            return Err(format!(
                "{key}: the project root holds {} which shadows the locked package root",
                forged.display()
            ));
        }
    }
    for (ecosystem, names) in &lock.foreign {
        for (name, (version, integrity)) in names {
            graph.foreign.push(ForeignLock {
                ecosystem: ecosystem.clone(),
                name: name.clone(),
                version: version.clone(),
                integrity: integrity.clone(),
            });
        }
    }
    Ok(graph)
}

// ── Registry ────────────────────────────────────────────────────

enum RegistryLocation {
    /// A local directory: index at <dir>/packs.zio, archives beside it.
    Dir(PathBuf),
    /// An explicit local index file; archives live beside it.
    File(PathBuf),
    /// An index URL; the "source" template names archive URLs.
    Url(String),
}

impl RegistryLocation {
    fn parse(value: &str) -> RegistryLocation {
        if value.starts_with("http://") || value.starts_with("https://") {
            return RegistryLocation::Url(value.to_string());
        }
        let path = PathBuf::from(value);
        if path.is_dir() {
            RegistryLocation::Dir(path)
        } else {
            RegistryLocation::File(path)
        }
    }
}

fn resolve_registry(project: Option<&Path>) -> Result<RegistryLocation, String> {
    if let Ok(value) = std::env::var("ZIO_REGISTRY") {
        return Ok(RegistryLocation::parse(&value));
    }
    if let Some(project) = project {
        if let Some(value) = manifest_registry(project)? {
            return Ok(RegistryLocation::parse(&value));
        }
    }
    // Installed tree first (ZIO_PATH names its share root), then a
    // repository checkout.
    if let Some(paths) = std::env::var_os("ZIO_PATH") {
        if let Some(first) = std::env::split_paths(&paths).next() {
            let candidate = first.join(format!("registry/{REGISTRY_INDEX}"));
            if candidate.exists() {
                return Ok(RegistryLocation::File(candidate));
            }
        }
    }
    let checkout = PathBuf::from("registry").join(REGISTRY_INDEX);
    if checkout.exists() {
        return Ok(RegistryLocation::File(checkout));
    }
    Err("no registry: set ZIO_REGISTRY, \"registry\" in zio.pkg, or install a tree with share/zio/registry".to_string())
}

/// Parse a registry body fetched over HTTP (same one-literal contract
/// as `read_data`, minus the filesystem).
fn parse_registry_body(url: &str, body: &[u8]) -> Result<Data, String> {
    let text = std::str::from_utf8(body)
        .map_err(|_| format!("registry {url} is not valid zio data: not UTF-8"))?;
    let forms = reader::read_program(text)
        .map_err(|e| format!("registry {url} is not valid zio data: {e}"))?;
    if forms.len() != 1 {
        return Err(format!(
            "registry {url}: expected exactly one data literal, found {}",
            forms.len()
        ));
    }
    sexp_to_data(&forms[0], &format!("registry {url}"))
}

fn load_registry(project: Option<&Path>) -> Result<(Data, RegistryLocation), String> {
    let location = resolve_registry(project)?;
    match &location {
        RegistryLocation::Url(url) => {
            let body = http_get(url)?;
            let value = parse_registry_body(url, &body)?;
            Ok((value, location))
        }
        RegistryLocation::File(path) => {
            if !path.exists() {
                return Err(format!("registry index not found: {}", path.display()));
            }
            let value = read_data(path)?;
            Ok((value, location))
        }
        RegistryLocation::Dir(dir) => {
            let index = dir.join(REGISTRY_INDEX);
            if !index.exists() {
                return Err(format!("registry index not found: {}", index.display()));
            }
            let value = read_data(&index)?;
            Ok((value, location))
        }
    }
}

enum Source {
    Dir(PathBuf),
    Url(String),
}

/// The index file may carry its own "source" template; a local registry
/// falls back to serving archives from its own directory.
fn registry_source(value: &Data, location: &RegistryLocation) -> Result<Source, String> {
    if let Some(template) = value.get("source").and_then(Data::as_str) {
        return Ok(Source::Url(template.to_string()));
    }
    match location {
        RegistryLocation::Dir(dir) => Ok(Source::Dir(dir.clone())),
        RegistryLocation::File(path) => Ok(Source::Dir(
            path.parent().unwrap_or(Path::new(".")).to_path_buf(),
        )),
        RegistryLocation::Url(_) => {
            Err("registry index came from a URL and carries no \"source\" template".to_string())
        }
    }
}

struct ArchiveRef {
    archive: String,
    sha256: String,
}

fn archive_of(entry: &Data, name: &str, version: &str) -> Result<ArchiveRef, String> {
    Ok(ArchiveRef {
        archive: entry
            .get("archive")
            .and_then(Data::as_str)
            .ok_or_else(|| format!("pack {name} {version}: entry has no archive"))?
            .to_string(),
        sha256: entry
            .get("sha256")
            .and_then(Data::as_str)
            .ok_or_else(|| format!("pack {name} {version}: entry has no sha256"))?
            .to_string(),
    })
}

fn current_target() -> String {
    let arch = std::env::consts::ARCH;
    match std::env::consts::OS {
        "macos" => format!("{arch}-apple-darwin"),
        "linux" => format!("{arch}-unknown-linux-gnu"),
        other => format!("{arch}-unknown-{other}"),
    }
}

/// Pick the highest version satisfying ALL the constraints and locate
/// its archive: per-target builds first (exact triple, then
/// universal), then a universal entry.
fn find_archive_all(
    registry: &Data,
    name: &str,
    constraints: &[Constraint],
) -> Result<(String, ArchiveRef), String> {
    let pack = registry
        .get("packs")
        .and_then(|packs| packs.get(name))
        .ok_or_else(|| format!("registry has no pack \"{name}\""))?;
    let versions = pack
        .get("versions")
        .and_then(Data::as_map)
        .ok_or_else(|| format!("registry pack \"{name}\" has no versions"))?;
    let mut candidates: Vec<Version> = Vec::new();
    for key in versions.keys() {
        let version = parse_version(key)?;
        if constraints.iter().all(|c| constraint_matches(c, &version)) {
            candidates.push(version);
        }
    }
    candidates.sort();
    candidates.reverse();
    let chosen = match candidates.first() {
        Some(version) => *version,
        None => {
            let mut all: Vec<&String> = versions.keys().collect();
            all.sort();
            let wanted = constraints
                .iter()
                .map(format_constraint)
                .collect::<Vec<_>>()
                .join(", ");
            let noun = if constraints.len() == 1 {
                "constraint"
            } else {
                "constraints"
            };
            return Err(format!(
                "pack \"{name}\": no version satisfies the {noun} {wanted} (available: {})",
                all.into_iter().cloned().collect::<Vec<_>>().join(", ")
            ));
        }
    };
    let version = format_version(&chosen);
    let entry = &versions[&version];
    let target = current_target();
    let archive_ref = if let Some(targets) = entry.get("targets").and_then(Data::as_map) {
        match targets.get(&target) {
            Some(entry) => archive_of(entry, name, &version)?,
            None => match entry.get("universal") {
                Some(entry) => archive_of(entry, name, &version)?,
                None => {
                    return Err(format!(
                        "pack \"{name}\" {version}: no build for {target} and no universal"
                    ));
                }
            },
        }
    } else if let Some(universal) = entry.get("universal") {
        archive_of(universal, name, &version)?
    } else {
        return Err(format!(
            "pack \"{name}\" {version}: neither targets nor universal"
        ));
    };
    Ok((version, archive_ref))
}

fn find_archive(
    registry: &Data,
    name: &str,
    constraint: &Constraint,
) -> Result<(String, ArchiveRef), String> {
    find_archive_all(registry, name, std::slice::from_ref(constraint))
}
/// Pick the highest foreign version satisfying the constraint from the
/// registry index's `:foreign` section. A foreign artifact is a
/// vendored bundle whose digest covers the whole external dependency
/// closure; it is universal by construction — a per-target entry is an
/// ADR-090 backend artifact, a different digest kind, and is refused
/// here rather than conflated under one (ecosystem, name, version).
fn find_foreign(
    registry: &Data,
    ecosystem: &str,
    package: &str,
    constraint: &Constraint,
) -> Result<(String, ArchiveRef), String> {
    let section = registry
        .get("foreign")
        .and_then(|foreign| foreign.get(ecosystem))
        .and_then(Data::as_map)
        .ok_or_else(|| {
            format!("registry has no foreign {ecosystem} section (looking for \"{package}\")")
        })?;
    let entry = section
        .get(package)
        .ok_or_else(|| format!("registry foreign {ecosystem} has no \"{package}\""))?;
    let versions = entry
        .get("versions")
        .and_then(Data::as_map)
        .ok_or_else(|| format!("foreign {ecosystem}/{package}: registry entry has no versions"))?;
    let mut candidates: Vec<Version> = Vec::new();
    for key in versions.keys() {
        let version = parse_version(key)?;
        if constraint_matches(constraint, &version) {
            candidates.push(version);
        }
    }
    candidates.sort();
    candidates.reverse();
    let chosen = match candidates.first() {
        Some(version) => *version,
        None => {
            let mut all: Vec<&String> = versions.keys().collect();
            all.sort();
            return Err(format!(
                "foreign {ecosystem}/{package}: no version satisfies {} (available: {})",
                format_constraint(constraint),
                all.into_iter().cloned().collect::<Vec<_>>().join(", ")
            ));
        }
    };
    let version = format_version(&chosen);
    let artifact = versions[&version].get("universal").ok_or_else(|| {
        format!(
            "foreign {ecosystem}/{package} {version}: a per-target entry is a backend \
                 artifact, not a vendored closure; only :universal is lockable"
        )
    })?;
    let archive_ref = archive_of(artifact, package, &version)?;
    Ok((version, archive_ref))
}

fn format_constraint(constraint: &Constraint) -> String {
    match constraint {
        Constraint::Exact(version) => format_version(version),
        Constraint::Caret(version) => format!("^{}", format_version(version)),
        Constraint::Any => "any".to_string(),
    }
}

fn find_locked_archive(
    registry: &Data,
    name: &str,
    version: &str,
    locked_sha: &str,
) -> Result<ArchiveRef, String> {
    let entry = registry
        .get("packs")
        .and_then(|packs| packs.get(name))
        .and_then(|pack| pack.get("versions"))
        .and_then(|versions| versions.get(version))
        .ok_or_else(|| format!("registry has no {name} {version} (locked)"))?;
    let target = current_target();
    let picked = if let Some(targets) = entry.get("targets").and_then(Data::as_map) {
        targets.get(&target).or_else(|| entry.get("universal"))
    } else {
        entry.get("universal")
    };
    let mut archive_ref = archive_of(
        picked.ok_or_else(|| format!("registry {name} {version}: no build for {target}"))?,
        name,
        version,
    )?;
    // The lockfile's sha is authoritative for reinstalls. Release CI
    // validates registry and lock agree; if they disagree here, the
    // lock wins and the mismatch is what the checksum check will catch.
    archive_ref.sha256 = locked_sha.to_string();
    Ok(archive_ref)
}

// ── Fetch and verify ────────────────────────────────────────────

/// A verified archive, still in whatever form the fetch produced it.
/// A directory registry hands back the file in place; a URL registry
/// hands back the downloaded bytes — there is no shared temp-file name
/// to collide on, tear, or leak behind a failed extraction.
enum FetchedArchive {
    Path(PathBuf),
    Bytes(Vec<u8>),
}

impl FetchedArchive {
    fn reader(&self) -> Result<Box<dyn Read + '_>, String> {
        Ok(match self {
            FetchedArchive::Path(path) => Box::new(
                File::open(path).map_err(|e| format!("cannot open {}: {e}", path.display()))?,
            ),
            FetchedArchive::Bytes(bytes) => Box::new(&bytes[..]),
        })
    }

    fn write_to(&self, path: &Path) -> Result<(), String> {
        match self {
            // Copy to a fresh path; the source is a registry file the
            // caller does not own, so `fs::copy` never aliases.
            FetchedArchive::Path(source) => fs::copy(source, path).map(|_| ()),
            FetchedArchive::Bytes(bytes) => fs::write(path, bytes),
        }
        .map_err(|e| format!("cannot write {}: {e}", path.display()))
    }
}

fn fetch_archive(
    source: &Source,
    archive: &str,
    expected_sha: &str,
) -> Result<FetchedArchive, String> {
    match source {
        Source::Dir(dir) => {
            let path = dir.join(archive);
            if !path.exists() {
                return Err(format!(
                    "archive {archive} not found in local registry {}",
                    dir.display()
                ));
            }
            let actual = sha256_file(&path)?;
            if actual != expected_sha {
                return Err(format!(
                    "checksum mismatch for {archive}: expected {expected_sha}, got {actual}"
                ));
            }
            Ok(FetchedArchive::Path(path))
        }
        Source::Url(template) => {
            if !template.contains("{archive}") {
                return Err("registry \"source\" template lacks {archive}".to_string());
            }
            let url = template.replace("{archive}", archive);
            let body = http_get(&url)?;
            let actual = format!("{:x}", Sha256::digest(&body));
            if actual != expected_sha {
                return Err(format!(
                    "checksum mismatch for {archive}: expected {expected_sha}, got {actual}"
                ));
            }
            Ok(FetchedArchive::Bytes(body))
        }
    }
}

#[cfg(feature = "host-platform")]
fn http_get(url: &str) -> Result<Vec<u8>, String> {
    // CLI infrastructure networking: bounded redirects (release assets
    // redirect), bounded timeout, no ambient proxy. This is NOT the
    // language's host/http-request capability surface.
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(120))
        .redirects(REDIRECT_LIMIT)
        .try_proxy_from_env(false)
        .build();
    let response = agent
        .get(url)
        .call()
        .map_err(|e| format!("download {url}: {e}"))?;
    let mut body = Vec::new();
    response
        .into_reader()
        .read_to_end(&mut body)
        .map_err(|e| format!("download {url}: {e}"))?;
    Ok(body)
}

#[cfg(not(feature = "host-platform"))]
fn http_get(url: &str) -> Result<Vec<u8>, String> {
    Err(format!(
        "download {url} requires a build with the host-platform feature; use a local registry or --offline"
    ))
}

// ── Cache integrity ─────────────────────────────────────────────
//
// A cache hit must mean "the locked tree, byte for byte", not "the
// directory exists". At extract time the freshly unpacked staging
// tree is walked and `.zio-integrity.zio` is written beside it: every
// file with its sha256 and executable bit, the directory shape, bound
// to the archive sha256 that was just verified. The sidecar travels
// through the same staging rename as the tree it describes, so a
// cache directory is only ever visible complete-or-absent.
//
// Trust boundary — why the lockfile sha, not the sidecar, is the
// anchor: the sidecar lives inside the same writable cache as the
// tree, so a writer can rewrite both. The sidecar detects *accidents*
// cheaply (an edit that does not also rewrite the manifest, a
// half-copied tree, a planted symlink). Before reuse, compare the
// scanned hashes with the archive pinned by the lock as well.

const CACHE_INTEGRITY: &str = ".zio-integrity.zio";

/// The executable bit of an entry. Unix reads it from the mode bits;
/// Windows has no such bit in the filesystem metadata, so the answer is
/// "not executable" there — the pack format's functional mode stays a
/// Unix concept and the launcher bit is carried by the archive itself.
fn is_executable(metadata: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        false
    }
}

/// Walk a tree collecting relative paths: files → (sha256, exec bit),
/// directory paths, symlink paths. Symlinks are reported, never
/// followed — the extractor lays none down and the gate accepts none.
fn scan_tree(
    base: &Path,
    dir: &Path,
    files: &mut BTreeMap<String, (String, bool)>,
    dirs: &mut Vec<String>,
    links: &mut Vec<String>,
) -> Result<(), String> {
    for entry in fs::read_dir(dir).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        let rel = path
            .strip_prefix(base)
            .map_err(|e| e.to_string())?
            .to_string_lossy()
            .to_string();
        let meta = fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
        if meta.is_symlink() {
            links.push(rel);
        } else if meta.is_dir() {
            dirs.push(rel);
            scan_tree(base, &path, files, dirs, links)?;
        } else if meta.is_file() {
            let sha256 = sha256_file(&path)?;
            let exec = is_executable(&meta);
            files.insert(rel, (sha256, exec));
        } else {
            return Err(format!("non-regular cache entry {rel}"));
        }
    }
    Ok(())
}

/// The integrity sidecar for a freshly extracted staging tree.
fn build_integrity_manifest(staging: &Path, archive_sha256: &str) -> Result<Data, String> {
    let mut files = BTreeMap::new();
    let mut dirs = Vec::new();
    let mut links = Vec::new();
    scan_tree(staging, staging, &mut files, &mut dirs, &mut links)?;
    if let Some(rel) = links.first() {
        return Err(format!("staging tree has a symlink entry: {rel}"));
    }
    dirs.sort();
    let files: BTreeMap<String, Data> = files
        .into_iter()
        .map(|(rel, (sha256, exec))| (rel, Data::Vec(vec![Data::Str(sha256), Data::Bool(exec)])))
        .collect();
    Ok(Data::Map(BTreeMap::from([
        ("schema".to_string(), Data::Int(1)),
        (
            "archive-sha256".to_string(),
            Data::Str(archive_sha256.to_string()),
        ),
        ("files".to_string(), Data::Map(files)),
        (
            "dirs".to_string(),
            Data::Vec(dirs.into_iter().map(Data::Str).collect()),
        ),
    ])))
}

/// What a cache directory's sidecar records.
struct CacheIntegrity {
    archive_sha256: String,
    files: BTreeMap<String, (String, bool)>,
    dirs: Vec<String>,
}

fn read_integrity(cache: &Path) -> Result<CacheIntegrity, String> {
    let path = cache.join(CACHE_INTEGRITY);
    let value = read_data(&path)?;
    if value.get("schema").and_then(Data::as_int) != Some(1) {
        return Err(format!("{}: unsupported schema (want 1)", path.display()));
    }
    let archive_sha256 = value
        .get("archive-sha256")
        .and_then(Data::as_str)
        .ok_or_else(|| format!("{}: no archive-sha256", path.display()))?
        .to_string();
    let mut files = BTreeMap::new();
    if let Some(Data::Map(raw)) = value.get("files") {
        for (rel, entry) in raw {
            let Data::Vec(parts) = entry else {
                return Err(format!(
                    "{}: file \"{rel}\" is not [sha256 exec]",
                    path.display()
                ));
            };
            let sha256 = match parts.first() {
                Some(Data::Str(sha256)) => sha256.clone(),
                _ => return Err(format!("{}: file \"{rel}\" has no sha256", path.display())),
            };
            let exec = match parts.get(1) {
                Some(Data::Bool(exec)) => *exec,
                _ => {
                    return Err(format!(
                        "{}: file \"{rel}\" has no exec bit",
                        path.display()
                    ));
                }
            };
            files.insert(rel.clone(), (sha256, exec));
        }
    }
    let mut dirs = Vec::new();
    if let Some(Data::Vec(raw)) = value.get("dirs") {
        for entry in raw {
            match entry.as_str() {
                Some(rel) => dirs.push(rel.to_string()),
                None => return Err(format!("{}: dirs entry is not a string", path.display())),
            }
        }
    }
    Ok(CacheIntegrity {
        archive_sha256,
        files,
        dirs,
    })
}

fn check_pack_name(name: &str) -> Result<(), String> {
    if name.contains(['\\', ':', '@']) || name.split('/').any(|s| matches!(s, "" | "." | "..")) {
        return Err(format!("invalid package name {name:?}"));
    }
    Ok(())
}

// Hash exactly the compressed bytes consumed by the bounded tar reader.
struct ArchiveReader {
    file: File,
    digest: Sha256,
}

impl Read for ArchiveReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let count = self.file.read(buf)?;
        self.digest.update(&buf[..count]);
        Ok(count)
    }
}

/// Why a cache directory does not count as the locked tree, or None
/// when it does: sidecar present and readable, bound to the expected
/// archive sha, every recorded file present/unmodified/same exec bit,
/// no symlink, nothing extra, same directory shape.
fn cache_mismatch(
    cache: &Path,
    name: &str,
    version: &str,
    expected_archive_sha: &str,
) -> Result<Option<String>, String> {
    check_pack_name(name)?;
    if expected_archive_sha.contains(['/', '\\', ':']) {
        return Err(format!("invalid archive digest for {name} {version}"));
    }
    if cache.is_symlink() || cache.join(CACHE_INTEGRITY).is_symlink() {
        return Ok(Some("symlink in cache or integrity manifest".into()));
    }
    let integrity = match read_integrity(cache) {
        Ok(integrity) => integrity,
        Err(error) => {
            let reason = if cache.join(CACHE_INTEGRITY).exists() {
                format!("integrity manifest unreadable: {error}")
            } else {
                "no integrity manifest (pre-integrity cache)".to_string()
            };
            return Ok(Some(reason));
        }
    };
    let mut files = BTreeMap::new();
    let mut dirs = Vec::new();
    let mut links = Vec::new();
    scan_tree(cache, cache, &mut files, &mut dirs, &mut links)?;
    // The sidecar is pkg-owned infrastructure, not archive content —
    // it must not appear as an unlisted entry in its own audit.
    files.remove(CACHE_INTEGRITY);
    if let Some(rel) = links.first() {
        return Ok(Some(format!("symlink entry {rel}")));
    }
    if integrity.archive_sha256 != expected_archive_sha {
        return Ok(Some(format!(
            "cache was extracted from archive {}, lock pins {}",
            integrity.archive_sha256, expected_archive_sha
        )));
    }
    for (rel, (sha256, exec)) in &integrity.files {
        match files.get(rel) {
            Some((actual, actual_exec)) if actual == sha256 && actual_exec == exec => {}
            _ => return Ok(Some(format!("file {rel} modified"))),
        }
    }
    for rel in files.keys() {
        if !integrity.files.contains_key(rel) {
            return Ok(Some(format!("unlisted entry {rel}")));
        }
    }
    dirs.sort();
    if dirs != integrity.dirs {
        return Ok(Some("directory shape changed".to_string()));
    }
    let retained = retained_archive_path(name, version, expected_archive_sha);
    if !retained.is_file() || retained.is_symlink() {
        return Ok(Some("no retained archive for verification".into()));
    }
    let mut archive = ArchiveReader {
        file: File::open(&retained).map_err(|error| format!("{}: {error}", retained.display()))?,
        digest: Sha256::new(),
    };
    let comparison = zio_core::archive_tar::visit_tar_gz(
        &mut archive,
        &pack_entry_allow(name),
        &Default::default(),
        "locked pack",
        |path, file| {
            let Some((contents, mode)) = file else {
                return Ok(());
            };
            let rel = path.to_string_lossy();
            let Some((sha, executable)) = files.remove(rel.as_ref()) else {
                return Err(zio_core::error::EvalError::custom(format!("missing {rel}")));
            };
            if executable != (cfg!(unix) && mode & 0o111 != 0)
                || sha != format!("{:x}", Sha256::digest(contents))
            {
                return Err(zio_core::error::EvalError::custom(format!(
                    "file {rel} modified"
                )));
            }
            Ok(())
        },
    );
    // Tar can stop before the gzip trailer or on a mismatching entry.
    std::io::copy(&mut archive, &mut std::io::sink()).map_err(|error| error.to_string())?;
    let actual = format!("{:x}", archive.digest.finalize());
    if actual != expected_archive_sha {
        return Ok(Some(format!(
            "retained archive hashes to {actual}, lock pins {expected_archive_sha}"
        )));
    }
    if let Err(error) = comparison {
        return Ok(Some(error.to_string()));
    }
    if let Some(rel) = files.keys().next() {
        return Ok(Some(format!("unlisted entry {rel}")));
    }
    Ok(None)
}

/// The offline refusal when a locked cache entry is missing or fails
/// its integrity check. Two causes, two messages: "not in the cache"
/// is a cold HOME, an integrity failure is damage — both forbid the
/// silent fallback an offline install would otherwise be tempted by.
fn offline_cache_refusal(name: &str, version: &str, cache: &Path, reason: &str) -> String {
    if !cache.exists() {
        format!("pack {name} {version} is not in the cache and --offline forbids downloads")
    } else {
        format!(
            "pack {name} {version} failed the cache integrity check ({reason}) \
             and --offline forbids downloads"
        )
    }
}

// ── Unpack ──────────────────────────────────────────────────────

/// The pack-entry allow list shared by every extraction of a pack
/// archive (install and verify alike): `PACK.zio`, the pack's own
/// directory and `bin/`, nothing else.
fn pack_entry_allow(name: &str) -> impl Fn(&Path) -> Result<(), zio_core::error::EvalError> + '_ {
    move |path: &Path| {
        let legal =
            path == Path::new(PACK_MANIFEST) || path.starts_with(name) || path.starts_with("bin");
        if legal {
            Ok(())
        } else {
            Err(zio_core::error::EvalError::invalid_form(format!(
                "archive entry {path:?} is outside PACK.zio / {name}/ / bin/"
            )))
        }
    }
}

/// Extract a pack archive into `staging` and check the laid-down
/// PACK.zio agrees with the request before publishing the tree.
fn extract_pack_archive<R: Read>(
    archive: R,
    name: &str,
    version: &str,
    staging: &Path,
) -> Result<(), String> {
    zio_core::archive_tar::extract_tar_gz(
        archive,
        staging,
        &pack_entry_allow(name),
        &zio_core::archive_tar::TarLimits::default(),
        "zio pkg install",
    )
    .map_err(|e| e.to_string())?;

    let pack_manifest = staging.join(PACK_MANIFEST);
    if !pack_manifest.exists() {
        return Err(format!(
            "archive has no PACK.zio (expected for {name} {version})"
        ));
    }
    let pack = read_data(&pack_manifest)?;
    let declared_name = pack.get("name").and_then(Data::as_str).unwrap_or("");
    let declared_version = pack.get("version").and_then(Data::as_str).unwrap_or("");
    if declared_name != name || declared_version != version {
        return Err(format!(
            "PACK.zio declares {declared_name} {declared_version}, requested {name} {version}"
        ));
    }
    Ok(())
}

/// The pack metadata resolution and verify consume from an installed
/// pack: its edition and its own dependency declarations. The archive
/// is the authority — a lock's edges and edition are derived from this
/// file, and verify holds the two against each other.
struct PackMeta {
    edition: u64,
    deps: BTreeMap<String, DepSpec>,
}

fn read_pack_meta(cache: &Path, package: &str, version: &str) -> Result<PackMeta, String> {
    let path = cache.join(PACK_MANIFEST);
    let pack = read_data(&path)?;
    let name = pack.get("name").and_then(Data::as_str).unwrap_or("");
    let declared = pack.get("version").and_then(Data::as_str).unwrap_or("");
    if name != package || declared != version {
        return Err(format!(
            "{PACK_MANIFEST} declares {name} {declared}, expected {package} {version}"
        ));
    }
    let edition = match pack.get("edition") {
        None => 1,
        Some(Data::Int(n)) if *n >= 1 => *n as u64,
        Some(_) => return Err(format!("{PACK_MANIFEST}: edition must be an integer >= 1")),
    };
    let mut deps = BTreeMap::new();
    match pack.get("deps") {
        Some(Data::Map(map)) => {
            for (alias, value) in map {
                deps.insert(alias.clone(), parse_dep_spec(alias, value, PACK_MANIFEST)?);
            }
        }
        Some(_) => return Err(format!("{PACK_MANIFEST}: \"deps\" must be a map")),
        None => {}
    }
    Ok(PackMeta { edition, deps })
}

/// Unpack a pack archive into `<cache>/<name>/<version>/`.
///
/// The per-entry defense line (no absolute paths, no `..`, no links, no
/// NFC collisions, bounded sizes, mode preservation) is the shared
/// `zio_core::archive_tar` extraction — the same code the zioge archive
/// provider runs, so the pack cache and the resource mounts cannot
/// drift apart. Pack-specific policy lives here as the allow list: the
/// only legal entries are `PACK.zio`, the pack's own directory and
/// `bin/`. The laid-down PACK.zio must agree with the request.
///
/// Publish protocol: the verified tree, its integrity sidecar and a
/// retained copy of the verified archive bytes (the authority
/// `pkg verify` audits against) are prepared under staging names and
/// renamed into place — the old directory is only removed after the
/// replacement exists, so a failed or concurrent extraction can never
/// leave the cache empty, and an existing healthy tree survives its
/// own rebuild. `archive_sha256` is the archive identity that was just
/// verified by the checksum gate; the sidecar binds the tree to it and
/// the retained copy is keyed by it.
fn unpack(
    archive: &FetchedArchive,
    name: &str,
    version: &str,
    archive_sha256: &str,
) -> Result<PathBuf, String> {
    let final_dir = packs_dir().join(name).join(version);
    if cache_mismatch(&final_dir, name, version, archive_sha256)?.is_none() {
        return Ok(final_dir);
    }
    // Disqualified (damaged, foreign, or pre-integrity): rebuild from
    // the verified archive. The rebuild IS the migration for legacy
    // caches and the repair for damaged ones. A concurrent builder's
    // finished staging (same version → same pinned archive sha → same
    // tree) is adopted instead of extracted again.
    let staging = final_dir.with_file_name(format!("{version}.tmp-{}", std::process::id()));
    let _ = fs::remove_dir_all(&staging);

    let result = (|| {
        extract_pack_archive(archive.reader()?, name, version, &staging)?;
        let integrity = build_integrity_manifest(&staging, archive_sha256)?;
        write_data(
            &staging.join(CACHE_INTEGRITY),
            Some("Cache integrity — written by zio pkg at extract time; do not edit."),
            &integrity,
        )?;
        // Retain the verified bytes this tree came from before the tree
        // is published: a cache entry without its authority would make
        // `pkg verify` guess.
        retain_archive(archive, name, version, archive_sha256)?;
        Ok(())
    })();
    if let Err(error) = result {
        let _ = fs::remove_dir_all(&staging);
        return Err(error);
    }

    publish_staging(&staging, &final_dir)?;
    Ok(final_dir)
}

/// Keep the exact archive bytes an install verified under
/// `<archives>/<name>/<version>/<sha256>.tar.gz`.
///
/// Keying by the content sha — not just name/version — makes two
/// installs of "the same version" from different bytes distinct
/// authorities instead of racing over one filename, and makes the
/// staged write safe to publish by rename: identical bytes converge on
/// the same path, different bytes never overwrite each other.
fn retain_archive(
    archive: &FetchedArchive,
    name: &str,
    version: &str,
    sha256: &str,
) -> Result<PathBuf, String> {
    let retained = retained_archive_path(name, version, sha256);
    if retained.exists() && sha256_file(&retained).ok().as_deref() == Some(sha256) {
        return Ok(retained);
    }
    let parent = retained.parent().expect("retained path has a parent");
    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let staging = retained.with_extension(format!("tmp-{}", std::process::id()));
    let result = (|| {
        archive.write_to(&staging)?;
        let actual = sha256_file(&staging)?;
        if actual != sha256 {
            return Err(format!(
                "archive for {name} {version} hashes to {actual} after staging, expected {sha256}"
            ));
        }
        fs::rename(&staging, &retained)
            .map_err(|e| format!("cannot retain archive {}: {e}", retained.display()))
    })();
    if result.is_err() {
        let _ = fs::remove_file(&staging);
    }
    result.map(|()| retained)
}

/// Swap a finished staging directory into `final_dir`, keeping the
/// old tree until the new one is fully in place: rename the current
/// resident aside, rename staging in, only then drop the old tree. A
/// failure at any point restores the old tree rather than leaving a
/// hole. Concurrent installers serialize on the aside-name: the loser
/// of the first rename retries the (now healthy) cache check.
fn publish_staging(staging: &Path, final_dir: &Path) -> Result<(), String> {
    let aside = final_dir.with_file_name(format!(
        "{}.old-{}",
        final_dir
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default(),
        std::process::id()
    ));
    // Nothing resident (first install) is the common case; any other
    // rename failure just means no tree to set aside.
    let _ = fs::rename(final_dir, &aside);
    match fs::rename(staging, final_dir) {
        Ok(()) => {
            let _ = fs::remove_dir_all(&aside);
            Ok(())
        }
        Err(error) => {
            let _ = fs::rename(&aside, final_dir); // restore the resident tree
            let _ = fs::remove_dir_all(staging);
            Err(format!(
                "cannot finalize cache {}: {error}",
                final_dir.display()
            ))
        }
    }
}

/// Where the verified archive copy for a cache entry lives:
/// `<name>/<version>/<sha256>.tar.gz`. The content sha is part of the
/// path so the authority for a given lock line can never be confused
/// with a different archive of the same name and version.
fn retained_archive_path(name: &str, version: &str, sha256: &str) -> PathBuf {
    archives_dir()
        .join(name)
        .join(version)
        .join(format!("{sha256}.tar.gz"))
}

// ── Core operations ─────────────────────────────────────────────

fn resolve_and_install(
    project: Option<&Path>,
    name: &str,
    constraint_text: &str,
    offline: bool,
) -> Result<(String, String), String> {
    let constraint = parse_constraint(constraint_text)?;
    let (registry, location) = load_registry(project)?;
    let (version, archive_ref) = find_archive(&registry, name, &constraint)?;
    let cache = packs_dir().join(name).join(&version);
    match cache_mismatch(&cache, name, &version, &archive_ref.sha256)? {
        None => return Ok((version, archive_ref.sha256)),
        Some(reason) if offline => {
            return Err(offline_cache_refusal(name, &version, &cache, &reason));
        }
        Some(_) => {}
    }
    let source = registry_source(&registry, &location)?;
    let archive = fetch_archive(&source, &archive_ref.archive, &archive_ref.sha256)?;
    unpack(&archive, name, &version, &archive_ref.sha256)?;
    Ok((version, archive_ref.sha256))
}

/// One resolved group identity.
#[derive(Clone)]
struct Chosen {
    version: String,
    sha256: String,
    edition: u64,
}

/// Materialize one locked identity: a cache hit is reused, anything
/// else is refetched by the LOCKED sha — the lock is the identity a
/// reproducible install must hit. The registry index loads lazily, so
/// a fully cached install never touches it. Returns false on a hit.
fn materialize_locked(
    project: Option<&Path>,
    package: &str,
    version: &str,
    sha256: &str,
    offline: bool,
    registry: &mut Option<(Data, RegistryLocation)>,
    announce: bool,
) -> Result<bool, String> {
    let cache = packs_dir().join(package).join(version);
    match cache_mismatch(&cache, package, version, sha256)? {
        None => {
            if announce {
                println!("{package} {version}: cached");
            }
            return Ok(false);
        }
        Some(reason) if offline => {
            return Err(offline_cache_refusal(package, version, &cache, &reason));
        }
        Some(_) => {}
    }
    if registry.is_none() {
        *registry = Some(load_registry(project)?);
    }
    let (index, location) = registry.as_ref().unwrap();
    let entry = find_locked_archive(index, package, version, sha256)?;
    let source = registry_source(index, location)?;
    let archive = fetch_archive(&source, &entry.archive, sha256)?;
    unpack(&archive, package, version, sha256)?;
    if announce {
        println!("{package} {version}: installed");
    }
    Ok(true)
}
/// The foreign references the project manifest declares, as
/// (ecosystem, package) pairs — the declared-dependency authority the
/// runtime require path re-checks before any vendored artifact is
/// touched (ADR-087 D4.3/D6). A malformed foreign reference is an
/// error, never a silently skipped declaration.
pub(crate) fn declared_foreign(project: &Path) -> Result<Vec<(String, String)>, String> {
    if !project.join(MANIFEST).exists() {
        return Ok(Vec::new());
    }
    let mut declared = Vec::new();
    for (_alias, spec) in manifest_deps(project)? {
        if let Some((ecosystem, package)) = foreign_ref(&spec.package)? {
            declared.push((ecosystem, package));
        }
    }
    Ok(declared)
}

/// The retained vendor artifact for a locked foreign entry: a
/// digest-named archive in the same retained store the pack archives
/// use, so an offline verify re-hashes it against the lock with no
/// registry index or network involved.
pub(crate) fn foreign_artifact_path(
    ecosystem: &str,
    package: &str,
    version: &str,
    integrity: &str,
) -> PathBuf {
    retained_archive_path(
        &format!("foreign/{ecosystem}/{package}"),
        version,
        integrity,
    )
}

/// Retain one foreign artifact under its digest: a digest-matching
/// retained copy is reused; anything else is fetched through the
/// audited registry channel, whose sha256 must agree with the lock's
/// integrity — two channels claiming one identity with different bytes
/// is exactly the drift this layer exists to refuse. The artifact is
/// kept as the original archive: it is data for the build-time vendor
/// step, never executed by the package layer.
fn retain_foreign_artifact(
    project: Option<&Path>,
    ecosystem: &str,
    package: &str,
    version: &str,
    integrity: &str,
    offline: bool,
    registry: &mut Option<(Data, RegistryLocation)>,
    announce: bool,
) -> Result<(), String> {
    let retained = foreign_artifact_path(ecosystem, package, version, integrity);
    if retained.exists() && sha256_file(&retained)? == integrity {
        if announce {
            println!("foreign {ecosystem}/{package} {version}: cached");
        }
        return Ok(());
    }
    if offline {
        return Err(format!(
            "foreign {ecosystem}/{package} {version} is not retained at its locked integrity and --offline forbids downloads"
        ));
    }
    if registry.is_none() {
        *registry = Some(load_registry(project)?);
    }
    let (index, location) = registry.as_ref().unwrap();
    let wanted = Constraint::Exact(parse_version(version)?);
    let (_locked_version, archive_ref) = find_foreign(index, ecosystem, package, &wanted)?;
    if archive_ref.sha256 != integrity {
        return Err(format!(
            "foreign {ecosystem}/{package} {version}: registry sha256 {} disagrees with the locked integrity {integrity}",
            archive_ref.sha256
        ));
    }
    let source = registry_source(index, location)?;
    let artifact = fetch_archive(&source, &archive_ref.archive, integrity)?;
    let parent = retained
        .parent()
        .ok_or_else(|| format!("cannot retain {}: no parent", retained.display()))?;
    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    artifact.write_to(&retained)?;
    if announce {
        println!("foreign {ecosystem}/{package} {version}: installed");
    }
    Ok(())
}

/// Every lock key reachable from the root keys over the resolved edges.
fn reachable_from(
    root_keys: &[String],
    edges: &BTreeMap<String, BTreeMap<String, (String, DepSpec)>>,
) -> Vec<String> {
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut queue: VecDeque<String> = root_keys.iter().cloned().collect();
    while let Some(key) = queue.pop_front() {
        if !seen.insert(key.clone()) {
            continue;
        }
        if let Some(specs) = edges.get(&key) {
            for (child, _) in specs.values() {
                queue.push_back(child.clone());
            }
        }
    }
    seen.into_iter().collect()
}

fn roots_keys(roots: &BTreeMap<String, DepSpec>) -> Result<Vec<String>, String> {
    roots.values().map(dep_key).collect()
}

/// Entries reachable from the manifest roots over the LOCK's edges,
/// plus the edges that dangle (point outside the lock). Frozen treats
/// a dangling edge as a broken lock; list and remove just report or
/// prune around it.
fn walk_from_roots(
    lock: &LockFile,
    roots: &BTreeMap<String, DepSpec>,
) -> Result<(BTreeSet<String>, Vec<String>), String> {
    let mut seen = BTreeSet::new();
    let mut dangling = Vec::new();
    let mut queue: VecDeque<String> = VecDeque::new();
    for spec in roots.values() {
        queue.push_back(dep_key(spec)?);
    }
    while let Some(key) = queue.pop_front() {
        if !seen.insert(key.clone()) {
            continue;
        }
        let Some(pack) = lock.packs.get(&key) else {
            dangling.push(key);
            continue;
        };
        for child in pack.deps.values() {
            queue.push_back(child.clone());
        }
    }
    Ok((seen, dangling))
}
/// The constraints pointing at each group under the current graph: the
/// project roots plus the outgoing edges of the packs the graph still
/// reaches. A node the graph no longer reaches contributes nothing —
/// an orphan's own dependencies must not constrain the solve.
fn incoming_constraints(
    roots: &BTreeMap<String, DepSpec>,
    edges: &BTreeMap<String, BTreeMap<String, (String, DepSpec)>>,
    keep: &BTreeSet<String>,
) -> Result<BTreeMap<String, Vec<Constraint>>, String> {
    let mut incoming: BTreeMap<String, Vec<Constraint>> = BTreeMap::new();
    for spec in roots.values() {
        let constraint = parse_constraint(&spec.constraint)
            .map_err(|error| format!("dependency {}: {error}", spec.package))?;
        incoming.entry(dep_key(spec)?).or_default().push(constraint);
    }
    for key in keep {
        let Some(specs) = edges.get(key) else {
            continue;
        };
        for (_, spec) in specs.values() {
            let constraint = parse_constraint(&spec.constraint)
                .map_err(|error| format!("dependency {}: {error}", spec.package))?;
            incoming.entry(dep_key(spec)?).or_default().push(constraint);
        }
    }
    Ok(incoming)
}

/// The normalized form of a constraint set: sorted and deduplicated, so
/// two rounds that see the same requirements compare equal.
fn normalized_constraints(constraints: &[Constraint]) -> Vec<Constraint> {
    let mut out = constraints.to_vec();
    out.sort();
    out.dedup();
    out
}
/// The distance from the roots to each key over the current edges.
/// A parent is always closer to the roots than its child, so ordering
/// the work by depth lets a parent be re-resolved before its children
/// are read — a child the re-resolved parent dropped is then dropped
/// before it is ever materialized.
fn depths_from_roots(
    root_keys: &[String],
    edges: &BTreeMap<String, BTreeMap<String, (String, DepSpec)>>,
) -> BTreeMap<String, usize> {
    let mut depth: BTreeMap<String, usize> = BTreeMap::new();
    let mut queue: VecDeque<String> = VecDeque::new();
    for key in root_keys {
        depth.entry(key.clone()).or_insert(0);
        queue.push_back(key.clone());
    }
    while let Some(key) = queue.pop_front() {
        let Some(specs) = edges.get(&key) else {
            continue;
        };
        let here = depth.get(&key).copied().unwrap_or(0);
        for (child, _) in specs.values() {
            let next = here + 1;
            match depth.get(child) {
                Some(existing) if *existing <= next => {}
                _ => {
                    depth.insert(child.clone(), next);
                    queue.push_back(child.clone());
                }
            }
        }
    }
    depth
}

/// The resolution fixpoint (ADR-087 D5.1): every (package, major) pair
/// requested anywhere in the graph is one group, and the group resolves
/// to the highest registry version satisfying ALL constraints pointing
/// at it. Each group's choice is read back from its installed PACK.zio —
/// the archive is the authority for a pack's own dependency edges and
/// edition — and the loop runs until no choice is invalidated by a new
/// edge.
///
/// Three disciplines keep the fixpoint honest:
///
/// * Reachability first. Constraints are accumulated over the edges of
///   the packs the CURRENT graph still reaches, and the work is ordered
///   by distance from the roots, so a parent is re-resolved before its
///   children are read. A child the re-resolved parent dropped is
///   dropped before it is ever materialized: an orphan contributes no
///   constraint, is not written to the lock, and never raises a named
///   refusal on behalf of a pack the final lock does not contain.
/// * A changed constraint set re-estimates. A group is re-resolved when
///   the set of constraints pointing at it changed, not merely when its
///   current pick still satisfies them. A parent that relaxes its
///   requirement (an exact pin becoming a caret) therefore lets its
///   child rise to the highest compatible version instead of keeping
///   the pick made under the old, stricter constraint.
/// * The stable-lock discipline applies across runs. A legal entry of
///   the old lockfile is preferred over the registry tip, so an install
///   keeps a healthy lock stable and works offline. `refresh`
///   (`zio pkg update`) drops that preference and re-resolves at the
///   tip.
fn resolve_graph(
    project: Option<&Path>,
    roots: &BTreeMap<String, DepSpec>,
    old: &LockFile,
    offline: bool,
    refresh: bool,
    announce: bool,
) -> Result<LockFile, String> {
    let mut chosen: BTreeMap<String, Chosen> = BTreeMap::new();
    // parent key -> (alias -> child key, child spec)
    let mut edges: BTreeMap<String, BTreeMap<String, (String, DepSpec)>> = BTreeMap::new();
    // The constraint set each group's CURRENT pick was selected under.
    // A set that differs from this one is a change to react to.
    let mut settled: BTreeMap<String, Vec<Constraint>> = BTreeMap::new();
    // Groups whose current pick is a legal entry of the old lockfile.
    // Such a pin survives a changed constraint set — an install keeps a
    // healthy lock stable — while a value THIS run chose is re-estimated
    // when the requirements around it change.
    let mut pinned: BTreeSet<String> = BTreeSet::new();
    let mut registry: Option<(Data, RegistryLocation)> = None;
    // Edition gate: a pack declaring a newer edition than the project
    // accepts is refused by name, before it enters the graph.
    let accepted_edition = match project {
        Some(path) => manifest_edition(path)?,
        None => u64::MAX,
    };
    let (pack_roots, foreign_roots) = partition_roots(roots)?;
    let root_keys = roots_keys(&pack_roots)?;

    for _round in 0..64 {
        // The graph as it stands: the packs the roots still reach over
        // the edges chosen so far. A node the graph no longer reaches
        // contributes nothing — an orphan's own dependencies must not
        // constrain the solve.
        let keep: BTreeSet<String> = reachable_from(&root_keys, &edges).into_iter().collect();
        let incoming = incoming_constraints(&pack_roots, &edges, &keep)?;
        let mut todo: Vec<String> = Vec::new();
        for (key, constraints) in &incoming {
            let normalized = normalized_constraints(constraints);
            let satisfied = match chosen.get(key) {
                Some(picked) => {
                    let version = parse_version(&picked.version)?;
                    constraints
                        .iter()
                        .all(|constraint| constraint_matches(constraint, &version))
                }
                None => false,
            };
            if !satisfied {
                todo.push(key.clone());
            } else if settled.get(key) != Some(&normalized) && !pinned.contains(key) {
                // This run chose this value under a different constraint
                // set: re-estimate it against the new set, so a parent
                // that relaxes its requirement lets its child rise to
                // the highest compatible version.
                todo.push(key.clone());
            }
        }
        if todo.is_empty() {
            // Converged: assemble the reachable graph. Groups nothing
            // points at anymore (a re-resolved parent dropped them) are
            // left out — install reconciles, it never leaves orphans.
            let keep = reachable_from(&root_keys, &edges);
            let mut lock = LockFile::default();
            for key in keep {
                let Some(picked) = chosen.get(&key) else {
                    continue;
                };
                let (package, major) = split_pack_key(&key)?;
                let mut deps = BTreeMap::new();
                if let Some(specs) = edges.get(&key) {
                    for (alias, (child, _)) in specs {
                        deps.insert(alias.clone(), child.clone());
                    }
                }
                lock.packs.insert(
                    key,
                    LockPack {
                        package,
                        major,
                        version: picked.version.clone(),
                        sha256: picked.sha256.clone(),
                        edition: picked.edition,
                        deps,
                    },
                );
            }
            // Foreign dependencies are graph leaves: they never enter
            // the pack fixpoint above. Each declared reference resolves
            // against the registry's audited foreign section — the
            // locked choice kept while it still satisfies, the tip
            // otherwise — and the vendor artifact (whose digest covers
            // the whole external dependency closure) is retained under
            // its digest. References the manifest no longer declares
            // drop out, exactly like unreachable packs.
            let mut foreign: BTreeMap<String, BTreeMap<String, (String, String)>> = BTreeMap::new();
            for (alias, ecosystem, package, spec) in &foreign_roots {
                let constraint = parse_constraint(&spec.constraint)
                    .map_err(|error| format!("{MANIFEST}: dependency {alias}: {error}"))?;
                let mut locked = None;
                if !refresh {
                    if let Some((version, integrity)) = old
                        .foreign
                        .get(ecosystem)
                        .and_then(|names| names.get(package))
                    {
                        if parse_version(version)
                            .map(|parsed| constraint_matches(&constraint, &parsed))
                            == Ok(true)
                        {
                            locked = Some((version.clone(), integrity.clone()));
                        }
                    }
                }
                let (version, integrity) = match locked {
                    Some((version, integrity)) => {
                        retain_foreign_artifact(
                            project,
                            ecosystem,
                            package,
                            &version,
                            &integrity,
                            offline,
                            &mut registry,
                            announce,
                        )?;
                        (version, integrity)
                    }
                    None => {
                        if offline {
                            return Err(format!(
                                "dependency {}: no locked version satisfies {} and --offline forbids downloads",
                                spec.package,
                                format_constraint(&constraint)
                            ));
                        }
                        if registry.is_none() {
                            registry = Some(load_registry(project)?);
                        }
                        let (index, _location) = registry.as_ref().unwrap();
                        let (version, archive_ref) =
                            find_foreign(index, ecosystem, package, &constraint)?;
                        retain_foreign_artifact(
                            project,
                            ecosystem,
                            package,
                            &version,
                            &archive_ref.sha256,
                            offline,
                            &mut registry,
                            announce,
                        )?;
                        (version, archive_ref.sha256)
                    }
                };
                foreign
                    .entry(ecosystem.clone())
                    .or_default()
                    .insert(package.clone(), (version, integrity));
            }
            lock.foreign = foreign;
            return Ok(lock);
        }
        // Shallowest first: a parent is re-resolved before its children
        // are read, so a child the re-resolved parent dropped is dropped
        // before it is ever materialized.
        let depth = depths_from_roots(&root_keys, &edges);
        todo.sort_by_key(|key| (depth.get(key).copied().unwrap_or(usize::MAX), key.clone()));
        for key in todo {
            // Re-read the graph: a parent resolved earlier in this round
            // may have dropped this node, and the constraints around it
            // may have changed.
            let keep: BTreeSet<String> = reachable_from(&root_keys, &edges).into_iter().collect();
            if !keep.contains(&key) {
                continue;
            }
            let incoming = incoming_constraints(&pack_roots, &edges, &keep)?;
            let Some(constraints) = incoming.get(&key) else {
                continue;
            };
            let normalized = normalized_constraints(constraints);
            let satisfied = match chosen.get(&key) {
                Some(picked) => {
                    let version = parse_version(&picked.version)?;
                    constraints
                        .iter()
                        .all(|constraint| constraint_matches(constraint, &version))
                }
                None => false,
            };
            let changed = settled.get(&key) != Some(&normalized);
            if satisfied && (!changed || pinned.contains(&key)) {
                continue;
            }
            let package = split_pack_key(&key)?.0;
            // Candidate order: the old lockfile's entry when it is
            // legal — a healthy lock stays stable and offline-friendly —
            // then the registry tip: the highest version satisfying ALL
            // the constraints pointing at this group.
            let mut candidate = None;
            if !refresh {
                if let Some(entry) = old.packs.get(&key) {
                    let version = parse_version(&entry.version)?;
                    if constraints.iter().all(|c| constraint_matches(c, &version)) {
                        candidate = Some((entry.version.clone(), entry.sha256.clone()));
                    }
                }
            }
            let from_lock = candidate.is_some();
            let (version, sha256) = match candidate {
                Some((version, sha256)) => (version, sha256),
                None => {
                    if registry.is_none() {
                        registry = Some(load_registry(project)?);
                    }
                    let (index, _location) = registry.as_ref().unwrap();
                    let (version, archive_ref) = find_archive_all(index, &package, &constraints)?;
                    (version, archive_ref.sha256)
                }
            };
            materialize_locked(
                project,
                &package,
                &version,
                &sha256,
                offline,
                &mut registry,
                announce,
            )?;
            let cache = packs_dir().join(&package).join(&version);
            let meta = read_pack_meta(&cache, &package, &version)?;
            if meta.edition > accepted_edition {
                return Err(format!(
                    "pack {package} {version} declares edition {} but the project accepts edition {accepted_edition}",
                    meta.edition
                ));
            }
            let mut pack_edges = BTreeMap::new();
            for (alias, spec) in &meta.deps {
                pack_edges.insert(alias.clone(), (dep_key(spec)?, spec.clone()));
            }
            chosen.insert(
                key.clone(),
                Chosen {
                    version,
                    sha256,
                    edition: meta.edition,
                },
            );
            edges.insert(key.clone(), pack_edges);
            settled.insert(key.clone(), normalized);
            if from_lock {
                pinned.insert(key.clone());
            } else {
                pinned.remove(&key);
            }
        }
    }
    Err("dependency graph did not converge in 64 rounds — check for packages whose dependency edges flip-flop between versions".to_string())
}

fn cmd_init(project: &Path, args: &[String]) -> Result<(), String> {
    let explicit_domain_name = args
        .iter()
        .position(|a| a == "--name")
        .and_then(|i| args.get(i + 1))
        .is_some_and(|n| crate::pkg_git::looks_like_git_source(n));
    if args.iter().any(|a| a == "--workspace" || a == "--package") || explicit_domain_name {
        return crate::pkg_git::cmd_init_v3(project, args);
    }
    let name = match args
        .iter()
        .position(|a| a == "--name")
        .and_then(|i| args.get(i + 1))
    {
        Some(named) => named.clone(),
        None => project
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "project".to_string()),
    };
    let path = project.join(MANIFEST);
    if path.exists() {
        return Err(format!("{} already exists", path.display()));
    }
    let manifest = Data::Map(BTreeMap::from([
        ("schema".to_string(), Data::Int(1)),
        ("name".to_string(), Data::Str(name)),
        ("deps".to_string(), Data::Map(BTreeMap::new())),
    ]));
    write_data(&path, None, &manifest)?;
    println!(
        "wrote {} — add packs with `zio pkg add <name>[@constraint]`",
        path.display()
    );
    Ok(())
}

fn cmd_add(project: &Path, args: &[String]) -> Result<(), String> {
    if (crate::pkg_git::has_package_zio(project) && !project.join(MANIFEST).exists())
        || args
            .iter()
            .filter(|a| !a.starts_with("--"))
            .any(|a| crate::pkg_git::looks_like_git_source(a))
    {
        return crate::pkg_git::cmd_add_git(project, args);
    }
    let offline = args.iter().any(|a| a == "--offline");
    let target = args
        .iter()
        .find(|a| !a.starts_with("--"))
        .ok_or_else(|| "usage: zio pkg add <name>[@constraint] [--offline]".to_string())?;
    // A foreign reference owns its `@`: a scoped npm name is
    // `#js@scope/name`, so the constraint splits at the LAST `@` and
    // only when the head is still a valid reference.
    let (name, constraint) = if target.starts_with('#') {
        match target.rsplit_once('@') {
            Some((head, tail))
                if !tail.is_empty()
                    && matches!(foreign_ref(head), Ok(Some(_)))
                    && (tail.starts_with('^')
                        || (tail.starts_with(|c: char| c.is_ascii_digit())
                            && tail.bytes().all(|b| b.is_ascii_digit() || b == b'.'))) =>
            {
                // A constraint-shaped tail means the `@` is the
                // constraint separator: parse it or refuse by name —
                // never fall through and mangle the reference into a
                // package lookup that reports the wrong absence.
                parse_constraint(tail)
                    .map_err(|error| format!("foreign dependency \"{target}\": {error}"))?;
                (head.to_string(), tail.to_string())
            }
            _ => {
                if !matches!(foreign_ref(target), Ok(Some(_))) {
                    return Err(format!(
                        "foreign dependency \"{target}\" is not #<ecosystem>/<name>"
                    ));
                }
                (target.clone(), String::new())
            }
        }
    } else {
        match target.split_once('@') {
            Some((name, constraint)) => (name.to_string(), constraint.to_string()),
            None => (target.clone(), String::new()),
        }
    };
    require_manifest(project)?;
    // ADR-054 §4: an unconstrained add resolves the highest available
    // version and records ^X.Y in the manifest; only the lockfile pins
    // the exact version and content identity.
    let constraint = if constraint.is_empty() {
        if let Some((ecosystem, package)) = foreign_ref(&name)? {
            let (registry, _location) = load_registry(Some(project))?;
            let (version, _artifact) =
                find_foreign(&registry, &ecosystem, &package, &Constraint::Any)?;
            let parsed = parse_version(&version)?;
            format!("^{}.{}", parsed.0, parsed.1)
        } else {
            let (registry, _location) = load_registry(Some(project))?;
            let (version, _archive) = find_archive(&registry, &name, &Constraint::Any)?;
            let parsed = parse_version(&version)?;
            format!("^{}.{}", parsed.0, parsed.1)
        }
    } else {
        parse_constraint(&constraint)?; // reject early, before touching files
        constraint
    };
    // Adding a dependency resolves the WHOLE graph: the new root plus
    // every pack it transitively pulls in, on top of the existing roots.
    let mut roots = manifest_deps(project)?;
    roots.insert(
        name.clone(),
        DepSpec {
            package: name.clone(),
            constraint: constraint.clone(),
        },
    );
    let old = read_lock(project)?;
    let lock = resolve_graph(Some(project), &roots, &old, offline, false, false)?;
    if let Some((ecosystem, package)) = foreign_ref(&name)? {
        let (version, integrity) = lock
            .foreign
            .get(&ecosystem)
            .and_then(|names| names.get(&package))
            .ok_or_else(|| format!("dependency {name} did not resolve"))?;
        set_manifest_dep(project, &name, &constraint)?;
        write_lock_if_changed(project, &lock)?;
        println!("added {name} {version} (integrity {integrity})");
        return Ok(());
    }
    let key = dep_key(&DepSpec {
        package: name.clone(),
        constraint: constraint.clone(),
    })?;
    let resolved = lock
        .packs
        .get(&key)
        .ok_or_else(|| format!("dependency {name} did not resolve"))?;
    set_manifest_dep(project, &name, &constraint)?;
    write_lock_if_changed(project, &lock)?;
    println!(
        "added {name} {} (sha256 {})",
        resolved.version, resolved.sha256
    );
    Ok(())
}

fn cmd_remove(project: &Path, args: &[String]) -> Result<(), String> {
    if crate::pkg_git::has_package_zio(project) && !project.join(MANIFEST).exists() {
        return crate::pkg_git::cmd_remove_git(project, args);
    }
    let name = args
        .iter()
        .find(|a| !a.starts_with("--"))
        .ok_or_else(|| "usage: zio pkg remove <name>".to_string())?;
    if let Some((ecosystem, package)) = foreign_ref(name)? {
        let roots = manifest_deps(project)?;
        if !roots.contains_key(name) {
            return Err(format!(
                "foreign dependency \"{name}\" is not in {}",
                project.join(MANIFEST).display()
            ));
        }
        drop_manifest_dep(project, name)?;
        let mut lock = read_lock(project)?;
        if let Some(names) = lock.foreign.get_mut(&ecosystem) {
            names.remove(&package);
            if names.is_empty() {
                lock.foreign.remove(&ecosystem);
            }
        }
        write_lock_if_changed(project, &lock)?;
        println!("removed {name} (retained artifact kept: content-addressed, no GC)");
        return Ok(());
    }
    let mut roots = manifest_deps(project)?;
    if !project.join(LOCK).exists() {
        return Err(format!(
            "pack \"{name}\" is not in {}",
            project.join(LOCK).display()
        ));
    }
    // Validate and compute the pruned lock before touching the
    // manifest: a broken lock or a broken remaining graph refuses with
    // the manifest untouched. The dropped dependency must leave the
    // root set first, or the walk keeps the removed pack pinned in the
    // lock; every other root keeps its own subtree.
    let mut lock = read_lock(project)?;
    roots.remove(name);
    let (keep, _) = walk_from_roots(&lock, &roots)?;
    lock.packs.retain(|key, _| keep.contains(key));
    write_lock_if_changed(project, &lock)?;
    drop_manifest_dep(project, name)?;
    println!("removed {name} (cache kept: packs are content-addressed, no GC)");
    Ok(())
}

fn cmd_update(project: &Path, args: &[String]) -> Result<(), String> {
    let offline = args.iter().any(|a| a == "--offline");
    require_manifest(project)?;
    let roots = manifest_deps(project)?;
    let old = read_lock(project)?;
    // Refresh: re-resolve every root at the registry tip instead of
    // keeping the locked choice; majors still come from the manifest
    // constraints, so an update never jumps majors.
    let lock = resolve_graph(Some(project), &roots, &old, offline, true, true)?;
    write_lock_if_changed(project, &lock)?;
    if lock.packs.is_empty() && lock.foreign.is_empty() {
        println!("nothing to update");
    }
    Ok(())
}

/// The graph facts a lock must hold to answer the manifest: every root
/// answered by a node satisfying its constraint, every node reachable
/// from a root, no edge pointing outside the lock, and no node
/// declaring an edition the project does not accept.
///
/// Every disagreement is returned, not just the first: a caller that
/// reports (verify) shows the whole drift, and a caller that refuses
/// (a frozen install) takes the first. A malformed constraint or
/// version is a manifest/lock error rather than a drift, and comes
/// back as the error itself.
fn validate_pack_roots(
    lock: &LockFile,
    roots: &BTreeMap<String, DepSpec>,
    accepted_edition: u64,
) -> Result<Vec<String>, String> {
    let mut problems = Vec::new();
    for (alias, spec) in roots {
        let key = dep_key(spec)?;
        let Some(pack) = lock.packs.get(&key) else {
            problems.push(format!(
                "{alias}: dependency {key} ({}) is missing from {LOCK}; run `zio pkg install`",
                spec.constraint
            ));
            continue;
        };
        if !constraint_matches(
            &parse_constraint(&spec.constraint)?,
            &parse_version(&pack.version)?,
        ) {
            problems.push(format!(
                "{alias}: locked version {} does not satisfy {}; run `zio pkg install`",
                pack.version, spec.constraint
            ));
        }
    }
    let (reachable, dangling) = walk_from_roots(lock, roots)?;
    if let Some(key) = dangling.first() {
        problems.push(format!(
            "dependency edge points at {key} which is not in {LOCK}; run `zio pkg install`"
        ));
    }
    for (key, pack) in &lock.packs {
        if !reachable.contains(key) {
            problems.push(format!(
                "{key} is in {LOCK} but unreachable from {MANIFEST}; run `zio pkg install`"
            ));
        }
        if pack.edition > accepted_edition {
            problems.push(format!(
                "pack {} {} declares edition {} but the project accepts edition {accepted_edition}; run `zio pkg install`",
                pack.package, pack.version, pack.edition
            ));
        }
    }
    Ok(problems)
}

/// One disagreement between the manifest's foreign references and the
/// lock's `:foreign` section. Foreign leaves answer the manifest the
/// way packs do, so the graph facts a frozen install refuses on and a
/// verify reports are the same facts — named, so a refusal can say
/// which one broke.
enum ForeignDrift {
    /// The lock does not answer a declared foreign reference.
    Missing { alias: String },
    /// The locked version no longer satisfies the declared constraint.
    Constraint {
        alias: String,
        version: String,
        constraint: String,
    },
    /// The lock records a foreign leaf the manifest does not declare.
    Orphan { ecosystem: String, name: String },
}

impl ForeignDrift {
    /// The refusal both `--frozen` and `verify` speak.
    fn message(&self) -> String {
        match self {
            ForeignDrift::Missing { alias } => {
                format!("{alias}: dependency is missing from {LOCK}; run `zio pkg install`")
            }
            ForeignDrift::Constraint {
                alias,
                version,
                constraint,
            } => format!(
                "{alias}: locked version {version} does not satisfy {constraint}; run `zio pkg install`"
            ),
            ForeignDrift::Orphan { ecosystem, name } => format!(
                "foreign {ecosystem}/{name} is in {LOCK} but not in {MANIFEST}; run `zio pkg install`"
            ),
        }
    }
}

/// Reconcile the manifest's foreign references against the lock's
/// `:foreign` section: every declared reference must be answered by
/// the lock with a version satisfying its constraint, and every locked
/// leaf must be declared.
///
/// Every disagreement is returned, so a caller that reports (verify)
/// sees them all and a caller that refuses (a frozen install) can
/// take the first. A malformed constraint is a manifest error rather
/// than a drift, and comes back as the error itself.
fn foreign_drift(
    lock: &LockFile,
    foreign_roots: &[(String, String, String, DepSpec)],
) -> Result<Vec<ForeignDrift>, String> {
    let mut drifts = Vec::new();
    let mut declared: BTreeSet<(String, String)> = BTreeSet::new();
    for (alias, ecosystem, package, spec) in foreign_roots {
        let constraint = parse_constraint(&spec.constraint)
            .map_err(|error| format!("{MANIFEST}: dependency {alias}: {error}"))?;
        declared.insert((ecosystem.clone(), package.clone()));
        let Some((version, _integrity)) = lock
            .foreign
            .get(ecosystem)
            .and_then(|names| names.get(package))
        else {
            drifts.push(ForeignDrift::Missing {
                alias: alias.clone(),
            });
            continue;
        };
        if !constraint_matches(&constraint, &parse_version(version)?) {
            drifts.push(ForeignDrift::Constraint {
                alias: alias.clone(),
                version: version.clone(),
                constraint: spec.constraint.clone(),
            });
        }
    }
    for (ecosystem, names) in &lock.foreign {
        for name in names.keys() {
            if !declared.contains(&(ecosystem.clone(), name.clone())) {
                drifts.push(ForeignDrift::Orphan {
                    ecosystem: ecosystem.clone(),
                    name: name.clone(),
                });
            }
        }
    }
    Ok(drifts)
}

fn cmd_install(project: &Path, args: &[String]) -> Result<(), String> {
    if crate::pkg_git::is_lock_v3(project)?
        || (crate::pkg_git::has_package_zio(project) && !project.join(MANIFEST).exists())
    {
        return crate::pkg_git::cmd_install_v3(project, args);
    }
    let offline = args.iter().any(|a| a == "--offline");
    let frozen = args.iter().any(|a| a == "--frozen");
    require_manifest(project)?;
    let roots = manifest_deps(project)?;
    let lock_exists = project.join(LOCK).try_exists().map_err(|e| e.to_string())?;
    if frozen && !lock_exists {
        return Err(format!(
            "--frozen requires {LOCK}; run `zio pkg install` first"
        ));
    }
    let lock = read_lock(project)?;
    if frozen {
        // The edition gate applies to a frozen install exactly as it
        // applies to a fresh resolve: a lock that pins a pack the
        // project cannot accept is a broken lock, and refusing it
        // before anything is written keeps the promise that a refused
        // install changes nothing on disk.
        let accepted_edition = manifest_edition(project)?;
        let (pack_roots, foreign_roots) = partition_roots(&roots)?;
        // The graph the lock claims must answer the manifest BEFORE
        // anything is materialized: a lock whose roots are missing,
        // whose nodes are unreachable, or whose foreign leaves drift
        // from the manifest is broken, and refusing it here keeps the
        // promise that a refused install changes nothing on disk.
        if let Some(problem) = validate_pack_roots(&lock, &pack_roots, accepted_edition)?.first() {
            return Err(format!("--frozen: {problem}"));
        }
        if let Some(drift) = foreign_drift(&lock, &foreign_roots)?.first() {
            return Err(format!("--frozen: {}", drift.message()));
        }
        let mut registry = None;
        for (key, pack) in &lock.packs {
            materialize_locked(
                Some(project),
                &pack.package,
                &pack.version,
                &pack.sha256,
                offline,
                &mut registry,
                true,
            )?;
            let meta = audit_pack_metadata(pack, &lock)
                .map_err(|error| format!("--frozen: {key} {}: {error}", pack.version))?;
            if meta.edition > accepted_edition {
                return Err(format!(
                    "--frozen: pack {} {} declares edition {} but the project accepts edition {accepted_edition}; run `zio pkg install`",
                    pack.package, pack.version, meta.edition
                ));
            }
        }
        // Foreign leaves answer the manifest the same way packs do,
        // and the frozen promise is identical: the retained artifact
        // must already hash to the locked integrity, and nothing is
        // written.
        for (_, ecosystem, package, _) in &foreign_roots {
            let Some((version, integrity)) = lock
                .foreign
                .get(ecosystem)
                .and_then(|names| names.get(package))
            else {
                // Unreachable: the drift check above refused every
                // declared leaf the lock does not answer.
                continue;
            };
            let retained = foreign_artifact_path(ecosystem, package, version, integrity);
            match sha256_file(&retained) {
                Ok(actual) if actual == *integrity => {}
                Ok(actual) => {
                    return Err(format!(
                        "--frozen: foreign {ecosystem}/{package} {version}: retained artifact hashes to {actual}, lock pins {integrity}; run `zio pkg install`"
                    ));
                }
                Err(reason) => {
                    return Err(format!(
                        "--frozen: foreign {ecosystem}/{package} {version}: {reason}; run `zio pkg install`"
                    ));
                }
            }
        }
        if lock.packs.is_empty() && lock.foreign.is_empty() {
            println!("nothing to install");
        }
        return Ok(());
    }
    let new_lock = resolve_graph(Some(project), &roots, &lock, offline, false, true)?;
    write_lock_if_changed(project, &new_lock)?;
    if new_lock.packs.is_empty() && new_lock.foreign.is_empty() {
        println!("nothing to install");
    }
    Ok(())
}

fn cmd_list(project: &Path) -> Result<(), String> {
    // A directory without a manifest is an empty project, not an error:
    // `list` reports facts, and "nothing" is a fact.
    let deps = if project.join(MANIFEST).exists() {
        manifest_deps(project)?
    } else {
        BTreeMap::new()
    };
    let lock = read_lock(project)?;
    let cache_state = |pack: &LockPack| {
        if packs_dir()
            .join(&pack.package)
            .join(&pack.version)
            .join(PACK_MANIFEST)
            .exists()
        {
            "yes"
        } else {
            "no"
        }
    };
    println!("{:<16} {:<10} {:<10} cache", "pack", "constraint", "locked");
    let mut covered = BTreeSet::new();
    for (alias, spec) in &deps {
        let key = dep_key(spec)?;
        covered.insert(key.clone());
        let pack = lock.packs.get(&key);
        let name = if spec.package == *alias {
            alias.clone()
        } else {
            format!("{alias} ({})", spec.package)
        };
        println!(
            "{:<16} {:<10} {:<10} {}",
            name,
            spec.constraint,
            pack.map(|p| p.version.clone())
                .unwrap_or_else(|| "-".to_string()),
            pack.map(cache_state).unwrap_or("-"),
        );
    }
    // Transitive entries show how they got there ("-": a dependency
    // edge); anything no edge reaches anymore is an honest orphan.
    let (reachable, _) = walk_from_roots(&lock, &deps)?;
    for (key, pack) in &lock.packs {
        if covered.contains(key) {
            continue;
        }
        let constraint = if reachable.contains(key) {
            "-"
        } else {
            "(orphan)"
        };
        println!(
            "{:<16} {:<10} {:<10} {}",
            key,
            constraint,
            pack.version,
            cache_state(pack)
        );
    }
    // Foreign leaves: the dependency key as declared, the locked
    // upstream version, and whether the digest-named artifact is
    // retained.
    for (ecosystem, names) in &lock.foreign {
        for (name, (version, integrity)) in names {
            let retained = foreign_artifact_path(ecosystem, name, version, integrity);
            println!(
                "{:<16} {:<10} {:<10} {}",
                format!("{ecosystem}/{name}"),
                "-",
                version,
                if retained.exists() {
                    format!("retained ({integrity})")
                } else {
                    "-".to_string()
                }
            );
        }
    }
    Ok(())
}

fn cmd_pack(args: &[String]) -> Result<(), String> {
    let mut dir: Option<String> = None;
    let mut out: Option<String> = None;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "-o" {
            out = iter.next().cloned();
        } else if dir.is_none() {
            dir = Some(arg.clone());
        }
    }
    let dir = PathBuf::from(
        dir.ok_or_else(|| "usage: zio pkg pack <dir> -o <archive.tar.gz>".to_string())?,
    );
    let out_path = PathBuf::from(
        out.ok_or_else(|| "usage: zio pkg pack <dir> -o <archive.tar.gz>".to_string())?,
    );

    let pack_manifest = dir.join(PACK_MANIFEST);
    let package_source = if pack_manifest.exists() {
        None
    } else if dir.join("package.zio").exists() {
        Some(crate::package_manifest::pack_source(&dir)?)
    } else {
        return Err(format!(
            "cannot read {}: a pack needs PACK.zio (distribution) or package.zio (authoring)",
            pack_manifest.display()
        ));
    };
    let (name, version) = match &package_source {
        Some(source) => (source.name.clone(), source.version.clone()),
        None => {
            let pack = read_data(&pack_manifest)?;
            let name = pack
                .get("name")
                .and_then(Data::as_str)
                .ok_or_else(|| "PACK.zio has no name".to_string())?
                .to_string();
            let version = pack
                .get("version")
                .and_then(Data::as_str)
                .ok_or_else(|| "PACK.zio has no version".to_string())?
                .to_string();
            (name, version)
        }
    };
    parse_version(&version)?;

    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let gz = flate2::write::GzEncoder::new(
        File::create(&out_path).map_err(|e| e.to_string())?,
        flate2::Compression::default(),
    );
    let mut builder = tar::Builder::new(gz);
    // Deterministic layout (ADR-054 §3): PACK.zio first, then the whole
    // tree in sorted order, every header rebuilt from fixed values —
    // the same input always produces the same archive bytes.
    match &package_source {
        Some(source) => {
            // package.zio is the authoring manifest: the archive keeps
            // the distribution manifest PACK.zio, derived here, so
            // install, lock and the extractor's entry policy are the
            // same as for a hand-written pack.
            let mut distribution = std::collections::BTreeMap::new();
            distribution.insert("capabilities".to_string(), Data::Vec(Vec::new()));
            if !source.deps.is_empty() {
                distribution.insert(
                    "deps".to_string(),
                    Data::Map(
                        source
                            .deps
                            .iter()
                            .map(|(package, constraint)| {
                                (package.clone(), Data::Str(constraint.clone()))
                            })
                            .collect(),
                    ),
                );
            }
            distribution.insert("edition".to_string(), Data::Int(source.edition as i64));
            distribution.insert("name".to_string(), Data::Str(source.name.clone()));
            distribution.insert("version".to_string(), Data::Str(source.version.clone()));
            let mut text = render_pretty(&Data::Map(distribution), 0);
            text.push('\n');
            append_bytes(
                &mut builder,
                text.as_bytes(),
                Path::new(PACK_MANIFEST),
                0o644,
            )?;
            for file in &source.files {
                let full = dir.join(&file.source);
                match &file.header {
                    None => append_declared(&mut builder, &full, &file.archive)?,
                    // ADR-098: the archived copy names the installed
                    // module path; the declared source stays untouched.
                    Some(rewrite) => {
                        let text = fs::read_to_string(&full)
                            .map_err(|error| format!("cannot read {}: {error}", full.display()))?;
                        let rewritten = rewrite
                            .apply(&text)
                            .map_err(|error| format!("{}: {error}", full.display()))?;
                        // The rewrite changes bytes, not the file's
                        // functional mode: an executable module source
                        // still packs as one.
                        let metadata = fs::metadata(&full)
                            .map_err(|error| format!("cannot read {}: {error}", full.display()))?;
                        append_bytes(
                            &mut builder,
                            rewritten.as_bytes(),
                            &file.archive,
                            functional_mode(&metadata),
                        )?;
                    }
                }
            }
        }
        None => {
            append_deterministic(&mut builder, &dir, Path::new(PACK_MANIFEST))?;
            let mut entries: Vec<PathBuf> = Vec::new();
            collect_tree(&dir, &dir, &mut entries)?;
            // PACK.zio is emitted above. The extractor creates namespace
            // parent directories while unpacking the package's own subtree.
            let pack_path = Path::new(&name);
            entries.retain(|rel| {
                let namespace_dir =
                    rel != pack_path && pack_path.starts_with(rel) && dir.join(rel).is_dir();
                rel != Path::new(PACK_MANIFEST) && !namespace_dir
            });
            entries.sort();
            for rel in entries {
                append_deterministic(&mut builder, &dir, &rel)?;
            }
        }
    }
    let gz = builder.into_inner().map_err(|e| e.to_string())?;
    gz.finish().map_err(|e| e.to_string())?;
    let sha256 = sha256_file(&out_path)?;
    println!(
        "packed {name} {version} -> {} (sha256 {sha256})",
        out_path.display()
    );
    Ok(())
}

fn audit_pack_metadata(pack: &LockPack, lock: &LockFile) -> Result<PackMeta, String> {
    let cache = packs_dir().join(&pack.package).join(&pack.version);
    let meta = read_pack_meta(&cache, &pack.package, &pack.version)?;
    if lock.schema < 2 {
        return Ok(meta);
    }
    if meta.edition != pack.edition {
        return Err(format!(
            "lock pins edition {}, {PACK_MANIFEST} declares {}",
            pack.edition, meta.edition
        ));
    }
    if meta.deps.len() != pack.deps.len() {
        return Err(format!(
            "lock edges disagree with {PACK_MANIFEST} dependencies"
        ));
    }
    for (alias, spec) in &meta.deps {
        let child = dep_key(spec)?;
        if pack.deps.get(alias) != Some(&child) {
            return Err(format!(
                "lock edges disagree with {PACK_MANIFEST} dependency {alias}"
            ));
        }
        let target = lock
            .packs
            .get(&child)
            .ok_or_else(|| format!("edge {alias} points at {child} which is not in {LOCK}"))?;
        if !constraint_matches(
            &parse_constraint(&spec.constraint)?,
            &parse_version(&target.version)?,
        ) {
            return Err(format!(
                "{child} {} does not satisfy {PACK_MANIFEST} constraint {}",
                target.version, spec.constraint
            ));
        }
    }
    Ok(meta)
}

fn audit_locked_pack(key: &str, pack: &LockPack, lock: &LockFile) -> Result<(), String> {
    let name = &pack.package;
    let version = &pack.version;
    let cache = packs_dir().join(name).join(version);
    if !cache.exists() {
        return Err(format!(
            "{key} {version}: not in the cache — run `zio pkg install`"
        ));
    }
    if let Some(reason) = cache_mismatch(&cache, name, version, &pack.sha256)? {
        return Err(format!(
            "{key} {version}: {reason} — run `zio pkg install` to repair"
        ));
    }
    audit_pack_metadata(pack, lock)
        .map(|_| ())
        .map_err(|reason| format!("{key} {version}: {reason}"))
}

/// Audit the lock against the cache without registry or network access.
fn cmd_verify(project: &Path, args: &[String]) -> Result<(), String> {
    if crate::pkg_git::is_lock_v3(project)?
        || (crate::pkg_git::has_package_zio(project) && !project.join(MANIFEST).exists())
    {
        return crate::pkg_git::cmd_verify_v3(project, args);
    }
    // verify is offline by construction: nothing below reads the
    // registry or the network. --offline exists so scripts can say so
    // explicitly; it is parsed and then deliberately unused.
    let _offline = args.iter().any(|a| a == "--offline");
    if let Some(arg) = args.iter().find(|a| *a != "--offline") {
        return Err(format!(
            "pkg verify: unknown flag {arg}; usage: zio pkg verify [--offline]"
        ));
    }
    require_manifest(project)?;
    let lock = read_lock(project)?;
    // The graph the lock claims must answer the manifest: every root
    // answered by a node satisfying its constraint, every node
    // reachable, no edge pointing outside the lock, and every foreign
    // leaf declared. A lock that drifts from the manifest is a broken
    // lock, and a verify that only looked at the cache would call it
    // healthy — so the drift is reported alongside the per-pack
    // audit, never instead of it.
    let mut failures: Vec<String> = Vec::new();
    let (pack_roots, foreign_roots) = partition_roots(&manifest_deps(project)?)?;
    failures.extend(validate_pack_roots(
        &lock,
        &pack_roots,
        manifest_edition(project)?,
    )?);
    for drift in foreign_drift(&lock, &foreign_roots)? {
        failures.push(drift.message());
    }
    // An empty lock answers an empty manifest: a project that declares
    // nothing has nothing to verify. An empty lock that leaves a
    // declared root unanswered is a drift, and the refusal above has
    // already named it.
    if lock.packs.is_empty() && lock.foreign.is_empty() && failures.is_empty() {
        println!("nothing locked");
        return Ok(());
    }
    for (key, pack) in &lock.packs {
        match audit_locked_pack(key, pack, &lock) {
            Ok(()) => println!("{key} {}: ok", pack.version),
            Err(reason) => failures.push(reason),
        }
    }
    // Foreign leaves are verified the same self-sufficient way: the
    // retained, digest-named artifact is the authority, and re-hashing
    // it against the lock needs no registry index or network.
    for (ecosystem, names) in &lock.foreign {
        for (name, (version, integrity)) in names {
            let retained = foreign_artifact_path(ecosystem, name, version, integrity);
            if !retained.exists() {
                // A digest-named sibling under the same version tells
                // the truth about what is retained: a lock whose
                // integrity lies is reported as the mismatch it is,
                // not as a bare miss.
                let mut sibling = None;
                if let Some(version_dir) = retained.parent() {
                    if let Ok(entries) = fs::read_dir(version_dir) {
                        let archives: Vec<PathBuf> = entries
                            .flatten()
                            .map(|entry| entry.path())
                            .filter(|path| {
                                path.file_name()
                                    .map(|name| name.to_string_lossy().ends_with(".tar.gz"))
                                    .unwrap_or(false)
                            })
                            .collect();
                        if archives.len() == 1 {
                            sibling = archives.into_iter().next();
                        }
                    }
                }
                match sibling {
                    Some(path) => match sha256_file(&path) {
                        Ok(actual) => failures.push(format!(
                            "foreign {ecosystem}/{name} {version}: retained artifact hashes to {actual}, lock pins {integrity} — run `zio pkg install` to repair"
                        )),
                        Err(reason) => {
                            failures.push(format!("foreign {ecosystem}/{name} {version}: {reason}"))
                        }
                    },
                    None => failures.push(format!(
                        "foreign {ecosystem}/{name} {version}: not retained — run `zio pkg install`"
                    )),
                }
                continue;
            }
            match sha256_file(&retained) {
                Ok(actual) if actual == *integrity => {
                    println!("foreign {ecosystem}/{name} {version}: ok");
                }
                Ok(actual) => failures.push(format!(
                    "foreign {ecosystem}/{name} {version}: retained artifact hashes to {actual}, lock pins {integrity} — run `zio pkg install` to repair"
                )),
                Err(reason) => {
                    failures.push(format!("foreign {ecosystem}/{name} {version}: {reason}"))
                }
            }
        }
    }
    if failures.is_empty() {
        println!("all locked packs verified against the cache");
        Ok(())
    } else {
        Err(failures.join("\n"))
    }
}

// ── Deterministic packing ───────────────────────────────────────
//
// ADR-054 §3: "归档构建固定条目顺序和时间、所有者等非内容元数据，同
// 一输入生成相同字节。" Repacking the same content must reproduce the
// archive byte for byte, so the tar header carries only what the entry
// IS, not how it happened to be created: mtime, uid and gid are zeroed
// and entry order is sorted. Mode keeps its functional meaning only —
// directories 0o755, executables 0o755, plain files 0o644 — so an
// installed bin launcher still runs while chmod variations on ordinary
// files (0600 vs 0644) cannot perturb the content identity.

/// Functional mode of an entry: directories and executables keep 0o755,
/// plain files normalize to 0o644. The executable classification is
/// the bit that has to survive pack → unpack for `bin/` launchers.
fn functional_mode(metadata: &fs::Metadata) -> u32 {
    if metadata.is_dir() || is_executable(metadata) {
        0o755
    } else {
        0o644
    }
}

fn append_deterministic(
    builder: &mut tar::Builder<flate2::write::GzEncoder<File>>,
    base: &Path,
    rel: &Path,
) -> Result<(), String> {
    let full = base.join(rel);
    let metadata = fs::metadata(&full).map_err(|e| e.to_string())?;
    let entry_type = if metadata.is_dir() {
        tar::EntryType::Directory
    } else {
        tar::EntryType::Regular
    };
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(entry_type);
    header.set_mode(functional_mode(&metadata));
    header.set_uid(0);
    header.set_gid(0);
    header.set_mtime(0);
    header.set_size(if metadata.is_dir() { 0 } else { metadata.len() });
    // append_data sets the path and checksum itself; metadata reads
    // through symlinks (the pack layer's long-standing follow
    // behavior), so a linked source packs as the content it names.
    if metadata.is_dir() {
        builder
            .append_data(&mut header, rel, std::io::empty())
            .map_err(|e| e.to_string())?;
    } else {
        let file = File::open(&full).map_err(|e| e.to_string())?;
        builder
            .append_data(&mut header, rel, file)
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn append_bytes(
    builder: &mut tar::Builder<flate2::write::GzEncoder<File>>,
    bytes: &[u8],
    rel: &Path,
    mode: u32,
) -> Result<(), String> {
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Regular);
    header.set_mode(mode);
    header.set_uid(0);
    header.set_gid(0);
    header.set_mtime(0);
    header.set_size(bytes.len() as u64);
    builder
        .append_data(&mut header, rel, bytes)
        .map_err(|e| e.to_string())
}

fn append_declared(
    builder: &mut tar::Builder<flate2::write::GzEncoder<File>>,
    source: &Path,
    rel: &Path,
) -> Result<(), String> {
    let metadata = fs::metadata(source)
        .map_err(|error| format!("cannot read {}: {error}", source.display()))?;
    if !metadata.is_file() {
        return Err(format!(
            "declared package source {} is not a file",
            source.display()
        ));
    }
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Regular);
    header.set_mode(functional_mode(&metadata));
    header.set_uid(0);
    header.set_gid(0);
    header.set_mtime(0);
    header.set_size(metadata.len());
    let file =
        File::open(source).map_err(|error| format!("cannot read {}: {error}", source.display()))?;
    builder
        .append_data(&mut header, rel, file)
        .map_err(|e| e.to_string())
}

fn collect_tree(base: &Path, dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    for entry in fs::read_dir(dir).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        let rel = path
            .strip_prefix(base)
            .map_err(|e| e.to_string())?
            .to_path_buf();
        if path.is_dir() {
            out.push(rel.clone());
            collect_tree(base, &path, out)?;
        } else {
            out.push(rel);
        }
    }
    Ok(())
}

// ── Entry points ────────────────────────────────────────────────

const PKG_USAGE: &str = "Usage: zio pkg <command>\n\
       zio pkg init [--name NAME]\n\
       zio pkg check [path]\n\
       zio pkg add <name>[@constraint] [--offline]\n\
       zio pkg remove <name>\n\
       zio pkg update [--offline]\n\
       zio pkg install [--offline] [--frozen]\n\
       zio pkg verify [--offline]      按锁审计缓存完整性（离线，默认）\n\
       zio pkg list\n\
       zio pkg search <keyword>\n\
       zio pkg pack <dir> -o <archive.tar.gz>";

pub fn run(args: &[String]) -> Result<(), String> {
    let project = std::env::current_dir().map_err(|e| e.to_string())?;
    let (command, rest) = match args.split_first() {
        Some((command, rest)) => (command.as_str(), rest),
        None => {
            println!("{PKG_USAGE}");
            return Ok(());
        }
    };
    match command {
        "init" => cmd_init(&project, rest)?,
        "check" => crate::package_manifest::check(rest)?,
        "add" => cmd_add(&project, rest)?,
        "remove" => cmd_remove(&project, rest)?,
        "update" => cmd_update(&project, rest)?,
        "install" => cmd_install(&project, rest)?,
        "verify" => cmd_verify(&project, rest)?,
        "list" => cmd_list(&project)?,
        "pack" => cmd_pack(rest)?,
        "search" => cmd_search(rest)?,
        other => {
            eprintln!("{PKG_USAGE}");
            return Err(format!("unknown pkg command: {other}"));
        }
    }
    Ok(())
}

/// The shared command body behind `zio pkg <cmd>` and the top-level
/// verbs. `pkg` compat is byte-for-byte: `run()` and the top-level
/// dispatch call this with the same argument slices, so the only
/// difference between the two spellings is which argv slice arrives.
fn dispatch(command: &str, rest: &[String], project: &Path) -> Result<bool, String> {
    match command {
        "init" => cmd_init(project, rest)?,
        "check" => crate::package_manifest::check(rest)?,
        "add" => cmd_add(project, rest)?,
        "remove" => cmd_remove(project, rest)?,
        "update" => cmd_update(project, rest)?,
        "install" => cmd_install(project, rest)?,
        "verify" => cmd_verify(project, rest)?,
        "list" => cmd_list(project)?,
        "pack" => cmd_pack(rest)?,
        "search" => cmd_search(rest)?,
        // Not a pkg-family verb: tell the caller to try the next
        // interpreter (script path, REPL, …). True = handled here.
        _ => return Ok(false),
    }
    Ok(true)
}

/// Top-level verbs: `zio install`, `zio add`, `zio remove`/`rm`,
/// `zio upgrade`, `zio list`, `zio verify`, `zio search`, `zio init`,
/// `zio pack`, `zio check`. `zio pkg <command>` keeps running through
/// `run()` with identical behavior and output.
///
/// Returns false when the first argument is not a pkg verb, so main()
/// falls through to the script runner unchanged.
pub fn run_top_level(args: &[String]) -> Result<bool, String> {
    let Some((first, rest)) = args.split_first() else {
        return Ok(false);
    };
    // `install` with a name argument means "add": `zio install rill`
    // installs into the current project, exactly like `zio add rill`.
    // A bare `install` (flags or nothing) keeps the repair semantics.
    // The remap checks the single-dash form too: `zio install -g`
    // must stay a global repair, not lose its name-lessness.
    let global_scope = rest.iter().any(|a| a == "-g" || a == "--global");
    let (command, rest): (&str, &[String]) = match first.as_str() {
        "install" => match rest.first() {
            Some(arg) if !arg.starts_with('-') && !global_scope => ("add", rest),
            _ => ("install", rest),
        },
        "upgrade" => ("update", rest),
        "rm" => ("remove", rest),
        other => (other, rest),
    };
    let handled = match command {
        "add" | "install" | "remove" | "update" | "verify" | "list" | "search" => {
            // -g routes the same command body at the $ZIO_HOME-level
            // manifest instead of the project lockfile.
            if global_scope {
                global(command, rest)?;
                true
            } else {
                let project = std::env::current_dir().map_err(|e| e.to_string())?;
                dispatch(command, rest, &project)?
            }
        }
        "init" | "pack" | "check" => {
            let project = std::env::current_dir().map_err(|e| e.to_string())?;
            dispatch(command, rest, &project)?
        }
        _ => false,
    };
    Ok(handled)
}

/// The `-g/--global` path: add/remove/install/update/list against the
/// `$ZIO_HOME/global.zio` manifest — the same zio-data lock shape as a
/// project `zio.lock` (`:schema 1`, `:packs {name {:version … :sha256 …}}`),
/// written by `add` with version + sha256, shrunk by `remove`,
/// re-materialized by `install`. No project `zio.pkg`/`zio.lock` is
/// read or written, and the script-authorization roots still come from
/// the project lock only, so a global install never widens them.
fn global(command: &str, args: &[String]) -> Result<(), String> {
    let rest: Vec<String> = args
        .iter()
        .filter(|a| *a != "-g" && *a != "--global")
        .cloned()
        .collect();
    match command {
        "add" | "install" | "remove" | "update" | "list" => {}
        "verify" | "search" | "init" | "pack" | "check" => {
            return Err(format!("zio {command} has no -g/--global form"));
        }
        _ => unreachable!("global() only sees pkg verbs"),
    }
    match command {
        "add" => global_add(&rest),
        "install" => global_install(&rest),
        "remove" => global_remove(&rest),
        "update" => global_update(&rest),
        "list" => list_global(&rest),
        _ => unreachable!("filtered above"),
    }
}

/// `zio add -g <name>[@constraint] [--offline]` — resolve against the
/// registry the current directory's chain resolves to (ZIO_REGISTRY
/// wins first), unpack into the shared cache, and record version +
/// sha256 in `$ZIO_HOME/global.zio`.
fn global_add(args: &[String]) -> Result<(), String> {
    let offline = args.iter().any(|a| a == "--offline");
    let target = args
        .iter()
        .find(|a| !a.starts_with("-"))
        .ok_or_else(|| "usage: zio add -g <name>[@constraint] [--offline]".to_string())?;
    let (name, constraint_text) = match target.split_once('@') {
        Some((name, constraint)) => (name.to_string(), constraint.to_string()),
        None => (target.clone(), String::new()),
    };
    if !constraint_text.is_empty() {
        parse_constraint(&constraint_text)?; // reject early, before touching files
    }
    let mut packs = read_global_lock()?;
    // Unconstrained add: highest available version, like the project
    // path's first branch. The cache gate runs inside resolve_and_install.
    let (version, sha256) = if constraint_text.is_empty() {
        let (registry, location) = load_registry(None)?;
        let (version, archive_ref) = find_archive(&registry, &name, &Constraint::Any)?;
        let cache = packs_dir().join(&name).join(&version);
        match cache_mismatch(&cache, &name, &version, &archive_ref.sha256)? {
            None => (version, archive_ref.sha256),
            Some(_) if offline => {
                return Err(format!(
                    "pack {name} {version} is not in the cache and --offline forbids downloads"
                ));
            }
            Some(_) => {
                let source = registry_source(&registry, &location)?;
                let archive = fetch_archive(&source, &archive_ref.archive, &archive_ref.sha256)?;
                unpack(&archive, &name, &version, &archive_ref.sha256)?;
                (version, archive_ref.sha256)
            }
        }
    } else {
        resolve_and_install(None, &name, &constraint_text, offline)?
    };
    packs.insert(name.clone(), (version.clone(), sha256.clone()));
    write_global_lock(&packs)?;
    println!("added {name} {version} (sha256 {sha256})");
    Ok(())
}

/// `zio remove -g <name>` — delete the entry from the global manifest.
/// The cache is content-addressed and shared with project installs, so
/// nothing is garbage-collected here.
fn global_remove(args: &[String]) -> Result<(), String> {
    let name = args
        .iter()
        .find(|a| !a.starts_with('-'))
        .ok_or_else(|| "usage: zio remove -g <name>".to_string())?;
    let mut packs = read_global_lock()?;
    if packs.remove(name).is_none() {
        return Err(format!(
            "pack \"{name}\" is not in {}",
            global_manifest_path().display()
        ));
    }
    write_global_lock(&packs)?;
    println!("removed {name}");
    Ok(())
}

/// `zio install -g` — repair every global pack: re-check the cache
/// against the recorded sha256 and re-fetch what failed. `--offline`
/// refuses loudly instead of silently skipping.
fn global_install(args: &[String]) -> Result<(), String> {
    let offline = args.iter().any(|a| a == "--offline");
    let packs = read_global_lock()?;
    for (name, (version, sha256)) in &packs {
        let cache = packs_dir().join(name).join(version);
        match cache_mismatch(&cache, name, version, sha256)? {
            None => {
                println!("{name} {version}: cached");
                continue;
            }
            Some(reason) if offline => {
                return Err(offline_cache_refusal(name, version, &cache, &reason));
            }
            Some(_) => {}
        }
        let (registry, location) = load_registry(None)?;
        let entry = find_locked_archive(&registry, name, version, sha256)?;
        let source = registry_source(&registry, &location)?;
        let archive = fetch_archive(&source, &entry.archive, sha256)?;
        unpack(&archive, name, version, sha256)?;
        println!("{name} {version}: installed");
    }
    if packs.is_empty() {
        println!("nothing to install");
    }
    Ok(())
}

/// `zio upgrade -g` — re-resolve every global pack at its highest
/// `^major.minor` version. Entries stay compatible-with-recorded;
/// the registry tip is only taken when it satisfies that.
fn global_update(args: &[String]) -> Result<(), String> {
    let offline = args.iter().any(|a| a == "--offline");
    let packs = read_global_lock()?;
    let mut updated = BTreeMap::new();
    for (name, (recorded_version, _)) in &packs {
        let parsed = parse_version(recorded_version)?;
        // "^X.Y" shorthand: floor at the recorded major.minor, same
        // major — the entry can move within its line but not break it.
        let constraint_text = format!("^.{}", format_version(&parsed));
        let (version, sha256) = resolve_and_install(None, name, &constraint_text, offline)?;
        println!("{name} -> {version}");
        updated.insert(name.clone(), (version, sha256));
    }
    write_global_lock(&updated)?;
    Ok(())
}

/// `zio list -g`: the global manifest's packs and their cache state.
fn list_global(args: &[String]) -> Result<(), String> {
    if let Some(arg) = args.iter().find(|a| !a.starts_with('-')) {
        return Err(format!("usage: zio list -g (unexpected argument {arg})"));
    }
    let packs = read_global_lock()?;
    println!("{:<16} {:<10} cache", "pack", "locked");
    for (name, (version, sha256)) in &packs {
        let cached = if packs_dir()
            .join(name)
            .join(version)
            .join(PACK_MANIFEST)
            .exists()
        {
            "yes"
        } else {
            "no"
        };
        let _ = sha256;
        println!("{:<16} {:<10} {}", name, version, cached);
    }
    Ok(())
}

/// `zio search <keyword>` — scan the registry index for name or
/// description substrings. Reads only the index; archives are never
/// touched. Exit 1 (Err return) on no match; a reachable-but-unreadable
/// index reports the cause.
fn cmd_search(args: &[String]) -> Result<(), String> {
    let keyword = args
        .iter()
        .find(|a| !a.starts_with("--"))
        .ok_or_else(|| "usage: zio search <keyword>".to_string())?;
    if args.iter().any(|a| a.starts_with("--")) {
        return Err("usage: zio search <keyword>".to_string());
    }
    if let Some(found) = crate::pkg_git::try_search_registry_v1(keyword)? {
        if found == 0 {
            return Err(format!("no package matching \"{keyword}\" in the registry"));
        }
        return Ok(());
    }
    // The registry is a CLI-level concern: resolve it the way add does
    // (env var → project manifest → installed tree → checkout). The
    // current directory may carry the manifest that names one.
    let project = std::env::current_dir().ok();
    let registry = match load_registry(project.as_deref()) {
        Ok((registry, _)) => registry,
        Err(error) => {
            return Err(format!(
                "cannot search: {error} (set ZIO_REGISTRY or add \"registry\" to zio.pkg)"
            ));
        }
    };
    let packs = registry
        .get("packs")
        .and_then(Data::as_map)
        .ok_or_else(|| "registry index has no :packs map".to_string())?;
    let needle = keyword.to_lowercase();
    let mut found = 0usize;
    for (name, pack) in packs {
        let description = pack.get("description").and_then(Data::as_str).unwrap_or("");
        let versions = pack.get("versions").and_then(Data::as_map);
        let latest = versions
            .map(|versions| {
                versions
                    .keys()
                    .filter_map(|key| parse_version(key).ok())
                    .max()
                    .map(|version| format_version(&version))
                    .unwrap_or_else(|| "-".to_string())
            })
            .unwrap_or_else(|| "-".to_string());
        if name.to_lowercase().contains(&needle) || description.to_lowercase().contains(&needle) {
            println!("{:<16} {:<10} {}", name, latest, description);
            found += 1;
        }
    }
    if found == 0 {
        return Err(format!("no pack matching \"{keyword}\" in the registry"));
    }
    Ok(())
}

/// `zio mcp` — launch the MCP execution service from the locked pack.
/// stdio passes straight through: this command is a launcher, not a
/// proxy, and its exit code is the service's.
pub fn run_mcp(args: &[String]) -> Result<(), String> {
    let project = std::env::current_dir().map_err(|e| e.to_string())?;
    let lock = read_lock(&project)?;
    let (_key, pack) = lock
        .packs
        .get_key_value("zio/mcp@1")
        .or_else(|| lock.packs.get_key_value("mcp@1"))
        .or_else(|| {
            lock.packs
                .iter()
                .find(|(key, _)| key.starts_with("zio/mcp@"))
        })
        .or_else(|| lock.packs.iter().find(|(key, _)| key.starts_with("mcp@")))
        .ok_or_else(|| {
            "no zio/mcp pack in zio.lock — install it with `zio pkg add zio/mcp`".to_string()
        })?;
    let name = &pack.package;
    let version = &pack.version;
    let bin = packs_dir().join(name).join(version).join("bin/zio-mcp");
    if !bin.exists() {
        return Err(format!(
            "mcp {version} is locked but not installed — run `zio pkg install` first (missing {})",
            bin.display()
        ));
    }
    let mut command = Command::new(&bin);
    command.args(args);
    let mut child = command
        .spawn()
        .map_err(|e| format!("cannot launch {}: {e}", bin.display()))?;
    let status = child.wait().map_err(|e| e.to_string())?;
    std::process::exit(status.code().unwrap_or(1));
}

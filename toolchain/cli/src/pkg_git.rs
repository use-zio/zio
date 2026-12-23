//! Go-style full-domain Git-source package manager on `package.zio` + `zio.lock` schema 3.
//!
//! Core invariants (docs/design/packages.org):
//! - Single author manifest `package.zio` (no `zio.pkg` or hand-written `PACK.zio`).
//! - Full-domain Git source coordinates (`<host>/<owner>/<repo>[/<subdir>]`) live in
//!   `package.zio` and `zio.lock`, mapped to clean local short aliases so `.zio`
//!   source imports stay domain-free (`(require [rill/cli :as cli])`).
//! - Content-addressed immutable cache at `$ZIO_HOME/cache/pkg/<tree-sha256>/`.
//! - Deterministic `zio.lock` schema 3 pinning `source`, `subdir`, `ref`, immutable
//!   40-char `commit`, and normalized `tree-sha256`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use sha2::{Digest, Sha256};

use crate::package_manifest;
use crate::pkg::{ForeignLock, LockedGraph, LockedPack, zio_home};
use zio_core::reader::reader::read_program;
use zio_core::sexp::Sexp;
use zio_core::value::Value;

pub(crate) const PACKAGE_MANIFEST: &str = "package.zio";
pub(crate) const LOCK_FILE: &str = "zio.lock";
pub(crate) const LOCK_SCHEMA_V3: i64 = 3;

/// Parsed full-domain Git source coordinate: `<host>/<owner>/<repo>[/<subdir>]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GitSource {
    pub host: String,
    pub owner: String,
    pub repo: String,
    pub subdir: Option<String>,
}

impl GitSource {
    pub(crate) fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty()
            || trimmed.starts_with('/')
            || trimmed.ends_with('/')
            || trimmed.contains("://")
            || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(format!(
                "invalid package source {raw:?}: expected full-domain <host>/<owner>/<repo>[/<subdir>]"
            ));
        }
        let parts: Vec<&str> = trimmed.split('/').collect();
        if parts.len() < 3
            || parts
                .iter()
                .any(|p| p.is_empty() || *p == "." || *p == "..")
        {
            return Err(format!(
                "invalid package source {raw:?}: expected full-domain <host>/<owner>/<repo>[/<subdir>]"
            ));
        }
        let host = parts[0];
        if !host.contains('.') || host.starts_with('.') || host.ends_with('.') {
            return Err(format!(
                "invalid package source {raw:?}: host {host:?} must be a full domain (e.g. github.com)"
            ));
        }
        let subdir = if parts.len() > 3 {
            Some(parts[3..].join("/"))
        } else {
            None
        };
        Ok(GitSource {
            host: host.to_string(),
            owner: parts[1].to_string(),
            repo: parts[2].to_string(),
            subdir,
        })
    }

    pub(crate) fn repo_id(&self) -> String {
        format!("{}/{}/{}", self.host, self.owner, self.repo)
    }

    pub(crate) fn canonical_id(&self) -> String {
        match &self.subdir {
            Some(sub) => format!("{}/{}/{}/{}", self.host, self.owner, self.repo, sub),
            None => self.repo_id(),
        }
    }

    pub(crate) fn https_clone_url(&self) -> String {
        format!("https://{}/{}/{}.git", self.host, self.owner, self.repo)
    }
}

/// One declared dependency from `package.zio`:
/// `(dep <alias> "<full-domain-source>" "<ref>")`
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DeclaredDep {
    pub alias: String,
    pub source: String,
    pub version_ref: String,
    pub workspace: bool,
}

/// One locked package entry in `zio.lock` schema 3.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LockV3Package {
    pub source: String,
    pub subdir: String,
    pub version: String,
    pub git_ref: String,
    pub commit: String,
    pub tree_sha256: String,
    pub edition: u64,
    pub deps: BTreeMap<String, String>,
}

/// One declared foreign dependency from `package.zio`:
/// `(dependency #js/lodash-es "^4.17.0")` or `(package/js lodash-es "^4.17.0")`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DeclaredForeign {
    pub ecosystem: String,
    pub package: String,
    pub constraint: String,
}

/// Parsed `zio.lock` schema 3.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct LockV3 {
    pub packages: BTreeMap<String, LockV3Package>,
    pub root_aliases: BTreeMap<String, String>,
    /// ecosystem -> package -> (version, sha256 integrity).
    pub foreign: BTreeMap<String, BTreeMap<String, (String, String)>>,
}

#[allow(dead_code)]
pub(crate) fn zio_home_dir() -> PathBuf {
    zio_home()
}

/// Retained vendor archive path for a pinned foreign dependency:
/// `$ZIO_HOME/archives/foreign/<ecosystem>/<package>/<version>/<integrity>.tar.gz`.
pub(crate) fn foreign_artifact_path(
    ecosystem: &str,
    package: &str,
    version: &str,
    integrity: &str,
) -> PathBuf {
    zio_home()
        .join("archives")
        .join("foreign")
        .join(ecosystem)
        .join(package)
        .join(version)
        .join(format!("{integrity}.tar.gz"))
}

/// Parse a foreign dependency reference (`#js/lodash-es`, `#js@scope/pkg`, `#py/demo`).
pub(crate) fn parse_foreign_ref(reference: &str) -> Result<Option<(String, String)>, String> {
    let Some(rest) = reference.strip_prefix('#') else {
        return Ok(None);
    };
    let Some(sep) = rest.find(['/', '@']) else {
        return Err(format!(
            "foreign dependency `{reference}` is not #<ecosystem>/<name>"
        ));
    };
    let ecosystem = &rest[..sep];
    let package = match rest.as_bytes()[sep] {
        b'@' => &rest[sep..],
        _ => &rest[sep + 1..],
    };
    if ecosystem.is_empty()
        || package.is_empty()
        || package == "@"
        || !ecosystem.bytes().all(|b| b.is_ascii_alphanumeric())
    {
        return Err(format!(
            "foreign dependency `{reference}` is not #<ecosystem>/<name>"
        ));
    }
    if package.split('/').any(|part| part == "..") || package.starts_with('.') {
        return Err(format!(
            "foreign dependency `{reference}`: invalid package name"
        ));
    }
    Ok(Some((ecosystem.to_string(), package.to_string())))
}

/// Verify that a pinned foreign vendor archive exists and hashes to its locked SHA-256.
pub(crate) fn verify_foreign_artifact(
    ecosystem: &str,
    package: &str,
    version: &str,
    integrity: &str,
) -> Result<(), String> {
    let retained = foreign_artifact_path(ecosystem, package, version, integrity);
    if !retained.is_file() {
        return Err(format!(
            "foreign {ecosystem}/{package} {version}: retained archive {} is missing; run `zio pkg install`",
            retained.display()
        ));
    }
    let bytes = fs::read(&retained)
        .map_err(|e| format!("foreign {ecosystem}/{package} {version}: cannot read {}: {e}", retained.display()))?;
    let actual = format!("{:x}", Sha256::digest(&bytes));
    if actual != integrity {
        return Err(format!(
            "foreign {ecosystem}/{package} {version}: integrity mismatch: retained archive hashes to {actual}, lock pins {integrity}"
        ));
    }
    Ok(())
}

/// Immutable content-addressed package cache root: `$ZIO_HOME/cache/pkg/`.
pub(crate) fn pkg_cache_root() -> PathBuf {
    zio_home().join("cache").join("pkg")
}

pub(crate) fn cache_dir_for(tree_sha256: &str) -> PathBuf {
    pkg_cache_root().join(tree_sha256)
}

/// Compute the deterministic normalized content-tree SHA-256 of `dir`.
/// Walks all non-`.git` files sorted by NFC UTF-8 relative path, hashing
/// path, executable bit, byte length, and raw bytes. Refuses symlinks
/// pointing outside `dir`.
pub(crate) fn tree_sha256(dir: &Path) -> Result<String, String> {
    let canonical_root = dir
        .canonicalize()
        .map_err(|e| format!("cannot canonicalize {}: {e}", dir.display()))?;
    let mut entries: Vec<(String, PathBuf)> = Vec::new();
    collect_files(&canonical_root, &canonical_root, &mut entries)?;
    entries.sort_by(|a, b| a.0.cmp(&b.0));

    let mut hasher = Sha256::new();
    hasher.update(b"zio-pkg-tree-v1\n");
    for (rel, path) in entries {
        let meta =
            fs::metadata(&path).map_err(|e| format!("cannot stat {}: {e}", path.display()))?;
        #[cfg(unix)]
        let exec_bit = {
            use std::os::unix::fs::PermissionsExt;
            if meta.permissions().mode() & 0o111 != 0 {
                1u8
            } else {
                0u8
            }
        };
        #[cfg(not(unix))]
        let exec_bit = 0u8;

        let bytes = fs::read(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        hasher.update(rel.as_bytes());
        hasher.update([0u8, exec_bit, 0u8]);
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(&bytes);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn collect_files(
    root: &Path,
    current: &Path,
    out: &mut Vec<(String, PathBuf)>,
) -> Result<(), String> {
    let rd = fs::read_dir(current)
        .map_err(|e| format!("cannot read directory {}: {e}", current.display()))?;
    for entry in rd {
        let entry = entry.map_err(|e| format!("directory entry error: {e}"))?;
        let name = entry.file_name();
        if name == ".git" || name == ".DS_Store" {
            continue;
        }
        let path = entry.path();
        let sym_meta = fs::symlink_metadata(&path)
            .map_err(|e| format!("cannot stat {}: {e}", path.display()))?;
        if sym_meta.file_type().is_symlink() {
            let target = path
                .canonicalize()
                .map_err(|e| format!("broken symlink {}: {e}", path.display()))?;
            if !target.starts_with(root) {
                return Err(format!("symlink escapes package root: {}", path.display()));
            }
            if target.is_dir() {
                return Err(format!(
                    "directory symlink not allowed in package tree: {}",
                    path.display()
                ));
            }
        }
        if sym_meta.is_dir() {
            collect_files(root, &path, out)?;
        } else if sym_meta.is_file() || sym_meta.file_type().is_symlink() {
            let rel = path
                .strip_prefix(root)
                .map_err(|e| e.to_string())?
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            out.push((rel, path));
        }
    }
    Ok(())
}

/// Safely copy a package directory into a target directory (excluding `.git`).
fn copy_package_tree(src: &Path, dest: &Path) -> Result<(), String> {
    let canonical_src = src
        .canonicalize()
        .map_err(|e| format!("cannot canonicalize {}: {e}", src.display()))?;
    let mut files = Vec::new();
    collect_files(&canonical_src, &canonical_src, &mut files)?;
    fs::create_dir_all(dest).map_err(|e| format!("cannot create {}: {e}", dest.display()))?;
    for (rel, path) in files {
        let target = dest.join(&rel);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
        }
        fs::copy(&path, &target).map_err(|e| {
            format!(
                "cannot copy {} to {}: {e}",
                path.display(),
                target.display()
            )
        })?;
    }
    Ok(())
}

/// Detect whether `project` uses `package.zio` (single-manifest mode).
pub(crate) fn has_package_zio(project: &Path) -> bool {
    project.join(PACKAGE_MANIFEST).is_file()
}

/// Detect whether `project/zio.lock` exists and is schema 3.
pub(crate) fn is_lock_v3(project: &Path) -> Result<bool, String> {
    let path = project.join(LOCK_FILE);
    if !path.is_file() {
        return Ok(false);
    }
    let text =
        fs::read_to_string(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let forms = read_program(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    if let Some(Sexp::Map(entries, _)) = forms.first() {
        for (k, v) in entries {
            if matches!(k, Sexp::Keyword(name, _) if name == "schema") {
                return Ok(matches!(v, Sexp::Integer(n, _) if *n == LOCK_SCHEMA_V3));
            }
        }
    }
    Ok(false)
}

/// Detect whether `arg` (optionally with `@ref`) is a full-domain Git package source.
pub(crate) fn looks_like_git_source(arg: &str) -> bool {
    let raw = arg.split_once('@').map(|(s, _)| s).unwrap_or(arg);
    GitSource::parse(raw).is_ok()
}

/// Fast Rust-side reader for `(dep ...)` entries in `project/package.zio`.
/// Avoids spinning up a nested Zio interpreter on every `zio` script startup
/// while `zio pkg check`/`add`/`install` still run the full manifest validator.
pub(crate) fn read_package_zio_deps(
    project: &Path,
) -> Result<(String, u64, Vec<DeclaredDep>), String> {
    let path = project.join(PACKAGE_MANIFEST);
    let text =
        fs::read_to_string(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let forms = read_program(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    let Some(Sexp::List(items, _)) = forms.first() else {
        return Err(format!(
            "{}: expected (package ...) or (workspace ...)",
            path.display()
        ));
    };
    let head = match items.front() {
        Some(Sexp::Symbol(s, _)) => s.as_str(),
        _ => {
            return Err(format!(
                "{}: expected (package ...) or (workspace ...)",
                path.display()
            ));
        }
    };
    let (pkg_name, children_start) = match head {
        "package" => {
            let name = match items.get(1) {
                Some(Sexp::Symbol(s, _)) | Some(Sexp::String(s, _)) => s.clone(),
                _ => "package".to_string(),
            };
            (name, 2usize)
        }
        "workspace" => ("workspace".to_string(), 1usize),
        _ => {
            return Err(format!(
                "{}: unexpected top-level declaration {head:?}",
                path.display()
            ));
        }
    };
    let mut edition = 1u64;
    let mut deps = Vec::new();
    for child in items.iter().skip(children_start) {
        let Sexp::List(citems, _) = child else {
            continue;
        };
        let Some(Sexp::Symbol(decl, _)) = citems.front() else {
            continue;
        };
        match decl.as_str() {
            "edition" => {
                if let Some(Sexp::Integer(n, _)) = citems.get(1)
                    && *n > 0
                {
                    edition = *n as u64;
                }
            }
            "dep" => {
                if citems.len() < 4 {
                    continue;
                }
                let alias = match &citems[1] {
                    Sexp::Symbol(s, _) | Sexp::String(s, _) => s.clone(),
                    _ => continue,
                };
                let source = match &citems[2] {
                    Sexp::String(s, _) | Sexp::Symbol(s, _) => s.clone(),
                    _ => continue,
                };
                let version_ref = match &citems[3] {
                    Sexp::String(s, _) | Sexp::Symbol(s, _) => s.clone(),
                    _ => continue,
                };
                let mut workspace = false;
                for sub in citems.iter().skip(4) {
                    if let Sexp::List(sitems, _) = sub
                        && matches!(sitems.front(), Some(Sexp::Symbol(d, _)) if d == "source")
                        && matches!(sitems.get(1), Some(Sexp::Keyword(k, _)) if k == "workspace")
                    {
                        workspace = true;
                    }
                }
                if source.starts_with('#') {
                    continue;
                }
                deps.push(DeclaredDep {
                    alias,
                    source,
                    version_ref,
                    workspace,
                });
            }
            _ => {}
        }
    }
    Ok((pkg_name, edition, deps))
}

/// Fast Rust-side reader for foreign dependencies in `project/package.zio`:
/// `(dependency #js/lodash-es "^4.17.0")`, `(dependency #py/demo "^1.0.0")`,
/// and `(package/js lodash-es "^4.17.0")`.
pub(crate) fn read_package_zio_foreign(project: &Path) -> Result<Vec<DeclaredForeign>, String> {
    let path = project.join(PACKAGE_MANIFEST);
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let text =
        fs::read_to_string(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let forms = read_program(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    let Some(Sexp::List(items, _)) = forms.first() else {
        return Ok(Vec::new());
    };
    let head = match items.front() {
        Some(Sexp::Symbol(s, _)) => s.as_str(),
        _ => return Ok(Vec::new()),
    };
    if head != "package" {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for child in items.iter().skip(2) {
        let Sexp::List(citems, _) = child else {
            continue;
        };
        let Some(Sexp::Symbol(decl, _)) = citems.front() else {
            continue;
        };
        match decl.as_str() {
            "dep" if citems.len() >= 4 => {
                let reference = match &citems[2] {
                    Sexp::String(s, _) | Sexp::Symbol(s, _) => s.as_str(),
                    _ => continue,
                };
                let constraint = match &citems[3] {
                    Sexp::String(s, _) | Sexp::Symbol(s, _) => s.clone(),
                    _ => continue,
                };
                if let Some((ecosystem, package)) = parse_foreign_ref(reference)? {
                    out.push(DeclaredForeign {
                        ecosystem,
                        package,
                        constraint,
                    });
                }
            }
            "dependency" if citems.len() >= 3 => {
                let reference = match &citems[1] {
                    Sexp::String(s, _) | Sexp::Symbol(s, _) => s.as_str(),
                    _ => continue,
                };
                let constraint = match &citems[2] {
                    Sexp::String(s, _) => s.clone(),
                    _ => continue,
                };
                if let Some((ecosystem, package)) = parse_foreign_ref(reference)? {
                    out.push(DeclaredForeign {
                        ecosystem,
                        package,
                        constraint,
                    });
                }
            }
            "package/js" | "package/py" if citems.len() >= 3 => {
                let eco = decl.strip_prefix("package/").unwrap();
                let raw = match &citems[1] {
                    Sexp::Symbol(s, _) | Sexp::String(s, _) => s.as_str(),
                    _ => continue,
                };
                let constraint = match &citems[2] {
                    Sexp::String(s, _) => s.clone(),
                    _ => continue,
                };
                let reference = if eco == "js" && raw.starts_with('@') {
                    format!("#js{raw}")
                } else {
                    format!("#{eco}/{raw}")
                };
                if let Some((ecosystem, package)) = parse_foreign_ref(&reference)? {
                    out.push(DeclaredForeign {
                        ecosystem,
                        package,
                        constraint,
                    });
                }
            }
            _ => {}
        }
    }
    Ok(out)
}

/// Declared `(ecosystem, package)` foreign dependencies for a project root.
/// Reads `package.zio` for v3 projects and falls back to legacy `zio.pkg` only
/// when a project still carries `zio.pkg` without `package.zio`.
pub(crate) fn declared_foreign(project: &Path) -> Result<Vec<(String, String)>, String> {
    if has_package_zio(project) && !project.join("zio.pkg").is_file() {
        return Ok(read_package_zio_foreign(project)?
            .into_iter()
            .map(|f| (f.ecosystem, f.package))
            .collect());
    }
    crate::pkg::declared_foreign(project)
}

/// Extract major version number from a version/tag string (e.g. "v0.5.0" -> 0, "1.2.3" -> 1).
fn major_from_version(v: &str) -> u64 {
    let trimmed = v.trim_start_matches('v');
    trimmed
        .split('.')
        .next()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0)
}

fn lock_key_for(canonical_source: &str, version: &str) -> String {
    format!("{canonical_source}@{}", major_from_version(version))
}

fn is_full_commit_sha(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Resolve an optional local mirror path for a full-domain Git repository.
/// Format of `ZIO_GIT_MIRROR`: `host/owner/repo=/local/git/path` (comma-separated).
fn mirror_repo_for(src: &GitSource) -> Option<PathBuf> {
    let env = std::env::var("ZIO_GIT_MIRROR").ok()?;
    let repo_id = src.repo_id();
    for entry in env.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        if let Some((key, val)) = entry.split_once('=')
            && key.trim() == repo_id
        {
            return Some(PathBuf::from(val.trim()));
        }
    }
    None
}

/// Fetch a Git source at `ref_spec`, extract its subdir (if any), validate its
/// `package.zio`, compute `tree-sha256`, and populate `$ZIO_HOME/cache/pkg/<tree-sha256>/`.
fn fetch_and_cache(
    src: &GitSource,
    ref_spec: &str,
    offline: bool,
) -> Result<LockV3Package, String> {
    let mirror = mirror_repo_for(src);
    if offline && mirror.is_none() {
        return Err(format!(
            "--offline: cannot fetch {}@{ref_spec} without network; populate cache first",
            src.canonical_id()
        ));
    }

    let tmp = std::env::temp_dir().join(format!(
        "zio-pkg-fetch-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).map_err(|e| format!("cannot create temp dir: {e}"))?;

    let result = (|| -> Result<LockV3Package, String> {
        let (resolved_ref, commit, extracted_root) = if let Some(local_repo) = mirror {
            fetch_from_local_git(&local_repo, src, ref_spec, &tmp)?
        } else {
            fetch_from_remote_git(src, ref_spec, &tmp)?
        };

        let pkg_dir = match &src.subdir {
            Some(sub) => {
                let candidate = extracted_root.join(sub);
                if !candidate.is_dir() {
                    return Err(format!(
                        "{}: subdir {:?} not found at commit {commit}",
                        src.canonical_id(),
                        sub
                    ));
                }
                candidate
            }
            None => extracted_root,
        };

        if !pkg_dir.join(PACKAGE_MANIFEST).is_file() {
            return Err(format!(
                "{}: missing {PACKAGE_MANIFEST} at commit {commit}",
                src.canonical_id()
            ));
        }

        // Validate the fetched package's manifest before caching anything.
        let manifest_val = package_manifest::validate(&pkg_dir.join(PACKAGE_MANIFEST))?;
        let version = extract_manifest_string(&manifest_val, "version")
            .unwrap_or_else(|| ref_spec.trim_start_matches('v').to_string());
        let edition = extract_manifest_string(&manifest_val, "edition")
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(1);

        let digest = tree_sha256(&pkg_dir)?;
        let cache_dir = cache_dir_for(&digest);
        if !cache_dir.exists() {
            let staging = pkg_cache_root().join(format!(".tmp-{digest}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&staging);
            copy_package_tree(&pkg_dir, &staging)?;
            if let Some(parent) = cache_dir.parent() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            match fs::rename(&staging, &cache_dir) {
                Ok(()) => {}
                Err(_) if cache_dir.exists() => {
                    let _ = fs::remove_dir_all(&staging);
                }
                Err(e) => {
                    let _ = fs::remove_dir_all(&staging);
                    return Err(format!("cannot commit cache {}: {e}", cache_dir.display()));
                }
            }
        }

        Ok(LockV3Package {
            source: src.repo_id(),
            subdir: src.subdir.clone().unwrap_or_default(),
            version,
            git_ref: resolved_ref,
            commit,
            tree_sha256: digest,
            edition,
            deps: BTreeMap::new(),
        })
    })();

    let _ = fs::remove_dir_all(&tmp);
    result
}

fn extract_manifest_string(manifest: &Value, decl_name: &str) -> Option<String> {
    let Value::Map(root) = manifest else {
        return None;
    };
    let Value::Vector(children) = root.get(&Value::Keyword("children".into()))? else {
        return None;
    };
    for child in children.iter() {
        let Value::Map(cmap) = child else { continue };
        if matches!(
            cmap.get(&Value::Keyword("declaration".into())),
            Some(Value::String(s)) if s.as_str() == decl_name
        ) && let Some(Value::Vector(args)) = cmap.get(&Value::Keyword("arguments".into()))
            && let Some(Value::String(val)) = args.front()
        {
            return Some(val.to_string());
        }
    }
    None
}

/// Resolve tag/ref & extract from a local git repository (`ZIO_GIT_MIRROR`).
fn fetch_from_local_git(
    repo: &Path,
    src: &GitSource,
    ref_spec: &str,
    tmp: &Path,
) -> Result<(String, String, PathBuf), String> {
    let mut candidates = Vec::new();
    if let Some(sub) = &src.subdir {
        candidates.push(format!("{sub}/{ref_spec}"));
    }
    candidates.push(ref_spec.to_string());
    if !ref_spec.starts_with('v') && !is_full_commit_sha(ref_spec) {
        if let Some(sub) = &src.subdir {
            candidates.push(format!("{sub}/v{ref_spec}"));
        }
        candidates.push(format!("v{ref_spec}"));
    }

    let mut chosen = None;
    for cand in &candidates {
        let out = Command::new("git")
            .args([
                "-C",
                &repo.to_string_lossy(),
                "rev-parse",
                "--verify",
                &format!("{cand}^{{commit}}"),
            ])
            .output()
            .map_err(|e| format!("failed to run git: {e}"))?;
        if out.status.success() {
            let sha = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if is_full_commit_sha(&sha) {
                chosen = Some((cand.clone(), sha));
                break;
            }
        }
    }
    let (resolved_ref, commit) = chosen.ok_or_else(|| {
        format!(
            "cannot resolve ref {ref_spec:?} in local git repo {}",
            repo.display()
        )
    })?;

    let archive_tar = tmp.join("repo.tar");
    let status = Command::new("git")
        .args([
            "-C",
            &repo.to_string_lossy(),
            "archive",
            "--format=tar",
            "-o",
            &archive_tar.to_string_lossy(),
            &commit,
        ])
        .status()
        .map_err(|e| format!("failed to run git archive: {e}"))?;
    if !status.success() {
        return Err(format!(
            "git archive failed for {}@{commit}",
            repo.display()
        ));
    }

    let extracted = tmp.join("extracted");
    fs::create_dir_all(&extracted).map_err(|e| e.to_string())?;
    let file = fs::File::open(&archive_tar).map_err(|e| e.to_string())?;
    let mut tar = tar::Archive::new(file);
    tar.unpack(&extracted)
        .map_err(|e| format!("cannot unpack git archive: {e}"))?;
    Ok((resolved_ref, commit, extracted))
}

/// Resolve ref via `git ls-remote` and fetch via GitHub tarball HTTP (or `git` fallback).
fn fetch_from_remote_git(
    src: &GitSource,
    ref_spec: &str,
    tmp: &Path,
) -> Result<(String, String, PathBuf), String> {
    let url = src.https_clone_url();
    let (resolved_ref, commit) = if is_full_commit_sha(ref_spec) {
        (ref_spec.to_string(), ref_spec.to_lowercase())
    } else {
        let mut candidates = Vec::new();
        if let Some(sub) = &src.subdir {
            candidates.push(format!("refs/tags/{sub}/{ref_spec}"));
        }
        candidates.push(format!("refs/tags/{ref_spec}"));
        candidates.push(format!("refs/heads/{ref_spec}"));
        let out = Command::new("git")
            .args(["ls-remote", &url])
            .output()
            .map_err(|e| format!("failed to run git ls-remote for {url}: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "git ls-remote failed for {url}: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        let stdout = String::from_utf8_lossy(&out.stdout);
        let mut map = BTreeMap::new();
        for line in stdout.lines() {
            if let Some((sha, rname)) = line.split_once('\t') {
                // Prefer peeled tag commit (`^{}`) over annotated tag object SHA.
                if let Some(base) = rname.strip_suffix("^{}") {
                    map.insert(base.to_string(), sha.trim().to_string());
                } else {
                    map.entry(rname.trim().to_string())
                        .or_insert_with(|| sha.trim().to_string());
                }
            }
        }
        candidates
            .into_iter()
            .find_map(|c| {
                map.get(&c).map(|sha| {
                    let short = c
                        .strip_prefix("refs/tags/")
                        .or_else(|| c.strip_prefix("refs/heads/"))
                        .unwrap_or(&c)
                        .to_string();
                    (short, sha.clone())
                })
            })
            .ok_or_else(|| format!("ref {ref_spec:?} not found in {url}"))?
    };

    // Fast path for github.com: download immutable commit tarball via HTTPS.
    #[cfg(feature = "host-platform")]
    if src.host == "github.com" {
        let tarball_url = format!(
            "https://github.com/{}/{}/archive/{commit}.tar.gz",
            src.owner, src.repo
        );
        if let Ok(resp) = ureq::get(&tarball_url).call() {
            let gz = flate2::read::GzDecoder::new(resp.into_reader());
            let mut archive = tar::Archive::new(gz);
            let extracted = tmp.join("gh-extracted");
            fs::create_dir_all(&extracted).map_err(|e| e.to_string())?;
            archive
                .unpack(&extracted)
                .map_err(|e| format!("cannot unpack tarball from {tarball_url}: {e}"))?;
            // GitHub tarballs wrap contents in one top-level `<repo>-<commit>/` folder.
            let mut dirs: Vec<PathBuf> = fs::read_dir(&extracted)
                .map_err(|e| e.to_string())?
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect();
            if dirs.len() == 1 {
                return Ok((resolved_ref, commit, dirs.remove(0)));
            }
            return Ok((resolved_ref, commit, extracted));
        }
    }

    // Fallback: shallow git clone + checkout immutable commit.
    let clone_dir = tmp.join("clone");
    let status = Command::new("git")
        .args(["clone", "--quiet", &url, &clone_dir.to_string_lossy()])
        .status()
        .map_err(|e| format!("failed to run git clone: {e}"))?;
    if !status.success() {
        return Err(format!("git clone failed for {url}"));
    }
    let co = Command::new("git")
        .args([
            "-C",
            &clone_dir.to_string_lossy(),
            "checkout",
            "--quiet",
            &commit,
        ])
        .status()
        .map_err(|e| format!("failed to run git checkout: {e}"))?;
    if !co.success() {
        return Err(format!("git checkout {commit} failed for {url}"));
    }
    Ok((resolved_ref, commit, clone_dir))
}

/// Deterministically serialize `zio.lock` schema 3.
pub(crate) fn write_lock_v3(project: &Path, lock: &LockV3) -> Result<(), String> {
    let mut out = String::new();
    out.push_str(";; Generated by zio pkg — edit package.zio, not this file.\n");
    out.push_str("{:schema 3\n");
    out.push_str(" :packages\n");
    if lock.packages.is_empty() {
        out.push_str(" {}\n");
    } else {
        out.push_str(" {");
        for (i, (key, pkg)) in lock.packages.iter().enumerate() {
            if i > 0 {
                out.push_str("\n  ");
            }
            let deps_str = if pkg.deps.is_empty() {
                "{}".to_string()
            } else {
                let pairs: Vec<String> = pkg
                    .deps
                    .iter()
                    .map(|(a, k)| format!("{a:?} {k:?}"))
                    .collect();
                format!("{{{}}}", pairs.join(" "))
            };
            out.push_str(&format!(
                "{:?}\n   {{:source {:?}\n    :subdir {:?}\n    :version {:?}\n    :ref {:?}\n    :commit {:?}\n    :tree-sha256 {:?}\n    :edition {}\n    :deps {deps_str}}}",
                key, pkg.source, pkg.subdir, pkg.version, pkg.git_ref, pkg.commit, pkg.tree_sha256, pkg.edition
            ));
        }
        out.push_str("}\n");
    }
    out.push_str(" :aliases\n");
    out.push_str(" {:root {");
    for (i, (alias, key)) in lock.root_aliases.iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        out.push_str(&format!("{:?} {:?}", alias, key));
    }
    out.push_str("}}\n");
    if lock.foreign.is_empty() {
        out.push_str(" :foreign {}}\n");
    } else {
        out.push_str(" :foreign\n {");
        for (ei, (eco, pkgs)) in lock.foreign.iter().enumerate() {
            if ei > 0 {
                out.push_str("\n  ");
            }
            let eco_key = if !eco.is_empty() && eco.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
                format!(":{eco}")
            } else {
                format!("{eco:?}")
            };
            out.push_str(&format!("{eco_key} {{"));
            for (pi, (pkg_name, (ver, integrity))) in pkgs.iter().enumerate() {
                if pi > 0 {
                    out.push_str("\n       ");
                }
                out.push_str(&format!(
                    "{pkg_name:?} {{:version {ver:?} :integrity {integrity:?}}}"
                ));
            }
            out.push('}');
        }
        out.push_str("}}\n");
    }

    let path = project.join(LOCK_FILE);
    fs::write(&path, out).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// Parse `zio.lock` schema 3.
pub(crate) fn read_lock_v3(project: &Path) -> Result<LockV3, String> {
    let path = project.join(LOCK_FILE);
    if !path.is_file() {
        return Ok(LockV3::default());
    }
    let text =
        fs::read_to_string(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let forms = read_program(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    let Some(Sexp::Map(entries, _)) = forms.first() else {
        return Err(format!("{}: lockfile must be a map", path.display()));
    };
    let mut lock = LockV3::default();
    let mut schema = None;
    for (k, v) in entries {
        let Sexp::Keyword(key, _) = k else { continue };
        match key.as_str() {
            "schema" => {
                if let Sexp::Integer(n, _) = v {
                    schema = Some(*n);
                }
            }
            "packages" => {
                let Sexp::Map(pkgs, _) = v else {
                    return Err(format!("{}: :packages must be a map", path.display()));
                };
                for (pk, pv) in pkgs {
                    let Sexp::String(pkg_key, _) = pk else {
                        continue;
                    };
                    let Sexp::Map(fields, _) = pv else { continue };
                    let mut entry = LockV3Package {
                        source: String::new(),
                        subdir: String::new(),
                        version: String::new(),
                        git_ref: String::new(),
                        commit: String::new(),
                        tree_sha256: String::new(),
                        edition: 1,
                        deps: BTreeMap::new(),
                    };
                    for (fk, fv) in fields {
                        let Sexp::Keyword(fname, _) = fk else {
                            continue;
                        };
                        match (fname.as_str(), fv) {
                            ("source", Sexp::String(s, _)) => entry.source = s.clone(),
                            ("subdir", Sexp::String(s, _)) => entry.subdir = s.clone(),
                            ("version", Sexp::String(s, _)) => entry.version = s.clone(),
                            ("ref", Sexp::String(s, _)) => entry.git_ref = s.clone(),
                            ("commit", Sexp::String(s, _)) => entry.commit = s.clone(),
                            ("tree-sha256", Sexp::String(s, _)) => entry.tree_sha256 = s.clone(),
                            ("edition", Sexp::Integer(n, _)) if *n > 0 => entry.edition = *n as u64,
                            ("deps", Sexp::Map(dep_pairs, _)) => {
                                for (dk, dv) in dep_pairs {
                                    if let (Sexp::String(a, _), Sexp::String(k, _)) = (dk, dv) {
                                        entry.deps.insert(a.clone(), k.clone());
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    lock.packages.insert(pkg_key.clone(), entry);
                }
            }
            "aliases" => {
                if let Sexp::Map(alias_sections, _) = v {
                    for (sk, sv) in alias_sections {
                        if matches!(sk, Sexp::Keyword(n, _) if n == "root")
                            && let Sexp::Map(pairs, _) = sv
                        {
                            for (ak, av) in pairs {
                                if let (Sexp::String(a, _), Sexp::String(k, _)) = (ak, av) {
                                    lock.root_aliases.insert(a.clone(), k.clone());
                                }
                            }
                        }
                    }
                }
            }
            "foreign" => {
                let Sexp::Map(sections, _) = v else {
                    return Err(format!("{}: :foreign must be a map", path.display()));
                };
                for (ek, ev) in sections {
                    let eco = match ek {
                        Sexp::Keyword(s, _) | Sexp::String(s, _) => s.clone(),
                        _ => continue,
                    };
                    let Sexp::Map(pkgs, _) = ev else {
                        return Err(format!("{}: :foreign :{eco} must be a map", path.display()));
                    };
                    let mut eco_map = BTreeMap::new();
                    for (pk, pv) in pkgs {
                        let pkg_name = match pk {
                            Sexp::String(s, _) | Sexp::Keyword(s, _) => s.clone(),
                            _ => continue,
                        };
                        let Sexp::Map(fields, _) = pv else {
                            return Err(format!(
                                "{}: :foreign {eco}/{pkg_name} must be a map",
                                path.display()
                            ));
                        };
                        let mut version = String::new();
                        let mut integrity = String::new();
                        for (fk, fv) in fields {
                            let Sexp::Keyword(fname, _) = fk else {
                                continue;
                            };
                            match (fname.as_str(), fv) {
                                ("version", Sexp::String(s, _)) => version = s.clone(),
                                ("integrity", Sexp::String(s, _)) => integrity = s.clone(),
                                _ => {}
                            }
                        }
                        if version.is_empty() {
                            return Err(format!(
                                "{}: foreign {eco}/{pkg_name} has no :version",
                                path.display()
                            ));
                        }
                        if integrity.len() != 64
                            || !integrity.bytes().all(|b| b.is_ascii_hexdigit())
                        {
                            return Err(format!(
                                "{}: foreign {eco}/{pkg_name} has invalid :integrity (expected 64-char sha256 hex)",
                                path.display()
                            ));
                        }
                        eco_map.insert(pkg_name, (version, integrity));
                    }
                    if !eco_map.is_empty() {
                        lock.foreign.insert(eco, eco_map);
                    }
                }
            }
            _ => {}
        }
    }
    if schema != Some(LOCK_SCHEMA_V3) {
        return Err(format!(
            "{}: expected :schema {LOCK_SCHEMA_V3}, got {schema:?}",
            path.display()
        ));
    }
    Ok(lock)
}

/// Audit a schema-3 `zio.lock` and return a `LockedGraph` for `PackageGraph` module resolution.
pub(crate) fn locked_graph_v3(project: &Path) -> Result<LockedGraph, String> {
    let lock_exists = project.join(LOCK_FILE).is_file();
    let (_, _, declared) = read_package_zio_deps(project)?;
    let declared_foreign = read_package_zio_foreign(project)?;
    let canonical_project = project
        .canonicalize()
        .map_err(|e| format!("{}: {e}", project.display()))?;

    if !lock_exists {
        if declared.iter().any(|d| !d.workspace) || !declared_foreign.is_empty() {
            return Err(format!(
                "{PACKAGE_MANIFEST} declares dependencies but {LOCK_FILE} is missing; run `zio pkg install`"
            ));
        }
        return Ok(LockedGraph {
            packs: BTreeMap::new(),
            roots: BTreeMap::new(),
            foreign: Vec::new(),
            project_root: Some(canonical_project),
        });
    }

    let lock = read_lock_v3(project)?;

    for dep in &declared {
        if !dep.workspace && !lock.root_aliases.contains_key(&dep.alias) {
            return Err(format!(
                "package.zio declares dep {:?} ({}) which is missing from {LOCK_FILE}; run `zio pkg install`",
                dep.alias, dep.source
            ));
        }
    }

    let mut packs = BTreeMap::new();
    for (key, pkg) in &lock.packages {
        if !is_full_commit_sha(&pkg.commit) {
            return Err(format!(
                "{LOCK_FILE}: package {key} has invalid commit SHA {:?}",
                pkg.commit
            ));
        }
        let cache_dir = cache_dir_for(&pkg.tree_sha256);
        if !cache_dir.is_dir() {
            return Err(format!(
                "{LOCK_FILE}: locked package {key} is not cached at {}; run `zio pkg install`",
                cache_dir.display()
            ));
        }
        let actual = tree_sha256(&cache_dir)?;
        if actual != pkg.tree_sha256 {
            return Err(format!(
                "{LOCK_FILE}: integrity mismatch for {key}: cached tree hashes to {actual}, lock pins {}",
                pkg.tree_sha256
            ));
        }
        let canonical_pkg = if pkg.subdir.is_empty() {
            pkg.source.clone()
        } else {
            format!("{}/{}", pkg.source, pkg.subdir)
        };
        packs.insert(
            key.clone(),
            LockedPack {
                package: canonical_pkg,
                major: major_from_version(&pkg.version),
                sha256: pkg.tree_sha256.clone(),
                root: cache_dir,
                deps: pkg.deps.clone(),
            },
        );
    }

    for (key, pkg) in &lock.packages {
        for (alias, dep_key) in &pkg.deps {
            if !lock.packages.contains_key(dep_key) {
                return Err(format!(
                    "{LOCK_FILE}: package {key} has dangling edge {alias:?} -> {dep_key} (not in :packages)"
                ));
            }
        }
    }
    for (alias, root_key) in &lock.root_aliases {
        if !lock.packages.contains_key(root_key) {
            return Err(format!(
                "{LOCK_FILE}: root alias {alias:?} has dangling edge -> {root_key} (not in :packages)"
            ));
        }
    }

    for fdep in &declared_foreign {
        let pinned = lock
            .foreign
            .get(&fdep.ecosystem)
            .and_then(|m| m.get(&fdep.package))
            .is_some();
        if !pinned {
            return Err(format!(
                "{PACKAGE_MANIFEST} declares foreign dependency #{}/{} which is missing from {LOCK_FILE}; run `zio pkg install`",
                fdep.ecosystem, fdep.package
            ));
        }
    }

    let mut foreign = Vec::new();
    for (ecosystem, pkgs) in lock.foreign {
        for (name, (version, integrity)) in pkgs {
            foreign.push(ForeignLock {
                ecosystem: ecosystem.clone(),
                name,
                version,
                integrity,
            });
        }
    }

    Ok(LockedGraph {
        packs,
        roots: lock.root_aliases,
        foreign,
        project_root: Some(canonical_project),
    })
}

/// `zio pkg init [--workspace] [--name <id>]` — create a clean `package.zio`.
pub(crate) fn cmd_init_v3(project: &Path, args: &[String]) -> Result<(), String> {
    let path = project.join(PACKAGE_MANIFEST);
    if path.exists() {
        return Err(format!("{} already exists", path.display()));
    }
    let is_workspace = args.iter().any(|a| a == "--workspace");
    if is_workspace {
        let content = "(workspace\n  (edition 1)\n  (runtime \">=0.1 <1.0\")\n  (members))\n";
        fs::write(&path, content).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        println!("wrote {} (workspace)", path.display());
        return Ok(());
    }
    let name = args
        .iter()
        .position(|a| a == "--name")
        .and_then(|i| args.get(i + 1))
        .cloned()
        .unwrap_or_else(|| {
            let dir = project
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "app".to_string());
            format!("github.com/example/{dir}")
        });
    let content = format!(
        "(package {name}\n  (version \"0.1.0\")\n  (edition 1)\n  (kind :app)\n  (runtime \">=0.1 <1.0\"))\n"
    );
    fs::write(&path, content).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    println!(
        "wrote {} — add dependencies with `zio pkg add <alias> <host>/<owner>/<repo>[@ref]`",
        path.display()
    );
    Ok(())
}

/// Insert or replace a `(dep <alias> "<source>" "<ref>")` line in `package.zio`.
fn upsert_dep_in_package_zio(
    project: &Path,
    alias: &str,
    source: &str,
    ref_spec: &str,
) -> Result<(), String> {
    let path = project.join(PACKAGE_MANIFEST);
    let text =
        fs::read_to_string(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let dep_line = format!("  (dep {alias} \"{source}\" \"{ref_spec}\")");
    let mut lines: Vec<String> = text.lines().map(String::from).collect();
    let needle = format!("(dep {alias} ");
    let mut replaced = false;
    for line in &mut lines {
        if line.trim_start().starts_with(&needle) {
            *line = dep_line.clone();
            replaced = true;
            break;
        }
    }
    let updated = if replaced {
        let mut s = lines.join("\n");
        s.push('\n');
        s
    } else {
        let trimmed = text.trim_end();
        let Some(pos) = trimmed.rfind(')') else {
            return Err(format!(
                "{}: malformed package.zio (missing closing paren)",
                path.display()
            ));
        };
        format!("{}\n{dep_line})\n", &trimmed[..pos])
    };
    fs::write(&path, updated).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    // Re-validate after rewriting so we never leave an invalid manifest behind.
    package_manifest::validate(&path)?;
    Ok(())
}

/// Canonical `<host>/<owner>/<repo>[/<subdir>]` ID of a locked package entry.
fn lock_pkg_canonical_id(pkg: &LockV3Package) -> String {
    if pkg.subdir.is_empty() {
        pkg.source.clone()
    } else {
        format!("{}/{}", pkg.source, pkg.subdir)
    }
}

/// Find a reusable, integrity-verified cached entry in `existing` matching `(canonical, ref_spec)`.
fn find_reusable_locked(
    existing: &LockV3,
    canonical: &str,
    ref_spec: &str,
) -> Option<LockV3Package> {
    existing
        .packages
        .values()
        .find(|p| lock_pkg_canonical_id(p) == canonical && p.git_ref == ref_spec)
        .filter(|p| {
            let dir = cache_dir_for(&p.tree_sha256);
            dir.is_dir() && tree_sha256(&dir).ok().as_deref() == Some(p.tree_sha256.as_str())
        })
        .cloned()
}

/// Recursively resolve transitive `(dep ...)` entries declared inside `pkg`'s cached `package.zio`,
/// populating `pkg.deps` and inserting every transitive package into `next_lock.packages`.
fn resolve_package_graph_v3(
    key: String,
    mut pkg: LockV3Package,
    existing_lock: &LockV3,
    next_lock: &mut LockV3,
    offline: bool,
    force_refresh: bool,
    visiting: &mut BTreeSet<String>,
) -> Result<(), String> {
    let canonical = lock_pkg_canonical_id(&pkg);
    if !visiting.insert(canonical.clone()) {
        return Err(format!("circular dependency detected involving {canonical}"));
    }

    let pkg_cache = cache_dir_for(&pkg.tree_sha256);
    let mut resolved_deps = BTreeMap::new();
    if pkg_cache.join(PACKAGE_MANIFEST).is_file() {
        let (_, _, sub_deps) = read_package_zio_deps(&pkg_cache)?;
        for sub in &sub_deps {
            if sub.workspace {
                continue;
            }
            let sub_src = GitSource::parse(&sub.source)?;
            let sub_canonical = sub_src.canonical_id();
            if visiting.contains(&sub_canonical) {
                return Err(format!(
                    "circular dependency detected: {canonical} -> {sub_canonical}"
                ));
            }
            let sub_pkg = if !force_refresh {
                match find_reusable_locked(existing_lock, &sub_canonical, &sub.version_ref) {
                    Some(reused) => reused,
                    None => fetch_and_cache(&sub_src, &sub.version_ref, offline)?,
                }
            } else {
                fetch_and_cache(&sub_src, &sub.version_ref, offline)?
            };
            let sub_key = lock_key_for(&sub_canonical, &sub_pkg.version);
            resolved_deps.insert(sub.alias.clone(), sub_key.clone());
            if !next_lock.packages.contains_key(&sub_key) {
                resolve_package_graph_v3(
                    sub_key,
                    sub_pkg,
                    existing_lock,
                    next_lock,
                    offline,
                    force_refresh,
                    visiting,
                )?;
            }
        }
    }

    visiting.remove(&canonical);
    pkg.deps = resolved_deps;
    next_lock.packages.insert(key, pkg);
    Ok(())
}

/// Return the set of lock package keys reachable from `lock.root_aliases`.
fn reachable_lock_keys(lock: &LockV3) -> BTreeSet<String> {
    let mut visited = BTreeSet::new();
    let mut stack: Vec<String> = lock.root_aliases.values().cloned().collect();
    while let Some(key) = stack.pop() {
        if !visited.insert(key.clone()) {
            continue;
        }
        if let Some(pkg) = lock.packages.get(&key) {
            for dep_key in pkg.deps.values() {
                if !visited.contains(dep_key) {
                    stack.push(dep_key.clone());
                }
            }
        }
    }
    visited
}

/// Resolve all declared root dependencies (plus their transitive dependencies) into a fresh `LockV3`.
fn resolve_all_v3(
    project: &Path,
    existing_lock: &LockV3,
    offline: bool,
    force_refresh: bool,
) -> Result<LockV3, String> {
    let (_, _, declared) = read_package_zio_deps(project)?;
    let mut next_lock = LockV3::default();
    let mut visiting = BTreeSet::new();
    for dep in &declared {
        if dep.workspace {
            continue;
        }
        let git_src = GitSource::parse(&dep.source)?;
        let canonical = git_src.canonical_id();
        let pkg = if !force_refresh {
            let reused = existing_lock
                .root_aliases
                .get(&dep.alias)
                .and_then(|k| existing_lock.packages.get(k))
                .filter(|p| lock_pkg_canonical_id(p) == canonical && p.git_ref == dep.version_ref)
                .filter(|p| {
                    let dir = cache_dir_for(&p.tree_sha256);
                    dir.is_dir() && tree_sha256(&dir).ok().as_deref() == Some(p.tree_sha256.as_str())
                })
                .cloned();
            match reused {
                Some(existing) => existing,
                None => fetch_and_cache(&git_src, &dep.version_ref, offline)?,
            }
        } else {
            fetch_and_cache(&git_src, &dep.version_ref, offline)?
        };
        let key = lock_key_for(&canonical, &pkg.version);
        next_lock
            .root_aliases
            .insert(dep.alias.clone(), key.clone());
        resolve_package_graph_v3(
            key,
            pkg,
            existing_lock,
            &mut next_lock,
            offline,
            force_refresh,
            &mut visiting,
        )?;
    }
    // Preserve pinned :foreign entries that remain declared in package.zio.
    for fdep in read_package_zio_foreign(project)? {
        if let Some((ver, integrity)) = existing_lock
            .foreign
            .get(&fdep.ecosystem)
            .and_then(|m| m.get(&fdep.package))
        {
            next_lock
                .foreign
                .entry(fdep.ecosystem)
                .or_default()
                .insert(fdep.package, (ver.clone(), integrity.clone()));
        }
    }
    Ok(next_lock)
}

/// `zio pkg add <alias> <host>/<owner>/<repo>[/<subdir>][@<ref>] [--offline]`
pub(crate) fn cmd_add_git(project: &Path, args: &[String]) -> Result<(), String> {
    let offline = args.iter().any(|a| a == "--offline");
    let positional: Vec<&str> = args
        .iter()
        .filter(|a| !a.starts_with("--"))
        .map(String::as_str)
        .collect();
    let (alias, spec) = match positional.as_slice() {
        [alias, spec] => ((*alias).to_string(), *spec),
        [spec] => {
            // Default alias is the last path segment of the source.
            let raw_src = spec.split_once('@').map(|(s, _)| s).unwrap_or(spec);
            let default_alias = raw_src.rsplit('/').next().unwrap_or("pkg").to_string();
            (default_alias, *spec)
        }
        _ => {
            return Err(
                "usage: zio pkg add [<alias>] <host>/<owner>/<repo>[/<subdir>][@<ref>] [--offline]"
                    .to_string(),
            );
        }
    };
    let (raw_source, ref_spec) = match spec.split_once('@') {
        Some((s, r)) if !r.is_empty() => (s, r),
        _ => (spec, "HEAD"),
    };
    let git_src = GitSource::parse(raw_source)?;
    if !has_package_zio(project) {
        return Err(format!(
            "no {PACKAGE_MANIFEST} in {}; run `zio pkg init` first",
            project.display()
        ));
    }

    let existing_lock = read_lock_v3(project)?;
    let mut lock = existing_lock.clone();
    let canonical = git_src.canonical_id();
    let pkg = if offline {
        // Offline add succeeds only if an existing lock entry matches the source and its cache is intact.
        let existing = lock
            .packages
            .values()
            .find(|p| lock_pkg_canonical_id(p) == canonical)
            .cloned()
            .ok_or_else(|| {
                format!("--offline: {canonical}@{ref_spec} is not in {LOCK_FILE} cache")
            })?;
        let dir = cache_dir_for(&existing.tree_sha256);
        if !dir.is_dir() || tree_sha256(&dir)? != existing.tree_sha256 {
            return Err(format!(
                "--offline: cached tree for {canonical} is missing or corrupted"
            ));
        }
        existing
    } else {
        fetch_and_cache(&git_src, ref_spec, false)?
    };

    let key = lock_key_for(&canonical, &pkg.version);
    upsert_dep_in_package_zio(project, &alias, &canonical, &pkg.git_ref)?;
    lock.root_aliases.insert(alias.clone(), key.clone());
    let mut visiting = BTreeSet::new();
    resolve_package_graph_v3(
        key,
        pkg.clone(),
        &existing_lock,
        &mut lock,
        offline,
        false,
        &mut visiting,
    )?;
    write_lock_v3(project, &lock)?;
    println!(
        "added {alias} -> {canonical} ({}, commit {}, tree {})",
        pkg.git_ref,
        &pkg.commit[..12],
        &pkg.tree_sha256[..12]
    );
    Ok(())
}

/// `zio pkg remove <alias>` on `package.zio` + `zio.lock` schema 3.
pub(crate) fn cmd_remove_git(project: &Path, args: &[String]) -> Result<(), String> {
    let alias = args
        .iter()
        .find(|a| !a.starts_with("--"))
        .ok_or_else(|| "usage: zio pkg remove <alias>".to_string())?;
    let path = project.join(PACKAGE_MANIFEST);
    let text =
        fs::read_to_string(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let needle = format!("(dep {alias} ");
    let mut removed = false;
    let kept: Vec<&str> = text
        .lines()
        .filter(|line| {
            if line.trim_start().starts_with(&needle) {
                removed = true;
                false
            } else {
                true
            }
        })
        .collect();
    if !removed {
        return Err(format!(
            "dependency {alias:?} is not declared in {}",
            path.display()
        ));
    }
    let mut updated = kept.join("\n");
    updated.push('\n');
    // If the removed line carried the closing `)` of `(package ...)`, re-append it.
    let open_parens = updated.chars().filter(|&c| c == '(').count();
    let close_parens = updated.chars().filter(|&c| c == ')').count();
    if open_parens > close_parens {
        let trimmed = updated.trim_end_matches('\n');
        updated = format!("{trimmed}{})\n", ")".repeat(open_parens - close_parens - 1));
    }
    fs::write(&path, updated).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    package_manifest::validate(&path)?;

    if project.join(LOCK_FILE).is_file() {
        let mut lock = read_lock_v3(project)?;
        lock.root_aliases.remove(alias);
        let reachable = reachable_lock_keys(&lock);
        lock.packages.retain(|k, _| reachable.contains(k));
        write_lock_v3(project, &lock)?;
    }
    println!("removed {alias} (cache kept: content-addressed)");
    Ok(())
}

/// `zio pkg install [--offline] [--frozen]` on `package.zio` + `zio.lock` schema 3.
pub(crate) fn cmd_install_v3(project: &Path, args: &[String]) -> Result<(), String> {
    let offline = args.iter().any(|a| a == "--offline");
    let frozen = args.iter().any(|a| a == "--frozen");
    let (_, _, declared) = read_package_zio_deps(project)?;
    let lock_path = project.join(LOCK_FILE);
    if frozen && !lock_path.is_file() {
        return Err(format!(
            "--frozen requires {LOCK_FILE}; run `zio pkg install` first"
        ));
    }

    let lock = read_lock_v3(project)?;
    if frozen {
        for dep in &declared {
            if dep.workspace {
                continue;
            }
            let Some(key) = lock.root_aliases.get(&dep.alias) else {
                return Err(format!(
                    "--frozen: dependency {:?} ({}) is missing from {LOCK_FILE}",
                    dep.alias, dep.source
                ));
            };
            if !lock.packages.contains_key(key) {
                return Err(format!(
                    "--frozen: alias {:?} points to missing lock key {key}",
                    dep.alias
                ));
            }
        }
        // Verify every locked package (direct + transitive) is cached and matches tree-sha256.
        for (key, pkg) in &lock.packages {
            let dir = cache_dir_for(&pkg.tree_sha256);
            if !dir.is_dir() {
                if offline {
                    return Err(format!(
                        "--frozen --offline: cached tree {} for {key} is missing",
                        pkg.tree_sha256
                    ));
                }
                let src = GitSource::parse(&lock_pkg_canonical_id(pkg))?;
                let fetched = fetch_and_cache(&src, &pkg.commit, false)?;
                if fetched.tree_sha256 != pkg.tree_sha256 {
                    return Err(format!(
                        "--frozen: fetched tree {} for {key} does not match locked {}",
                        fetched.tree_sha256, pkg.tree_sha256
                    ));
                }
            } else {
                let actual = tree_sha256(&dir)?;
                if actual != pkg.tree_sha256 {
                    return Err(format!(
                        "--frozen: integrity mismatch for {key}: cached {actual} != locked {}",
                        pkg.tree_sha256
                    ));
                }
            }
        }
        for fdep in read_package_zio_foreign(project)? {
            let Some((ver, integrity)) = lock
                .foreign
                .get(&fdep.ecosystem)
                .and_then(|m| m.get(&fdep.package))
            else {
                return Err(format!(
                    "--frozen: foreign dependency #{}/{} is missing from {LOCK_FILE}",
                    fdep.ecosystem, fdep.package
                ));
            };
            verify_foreign_artifact(&fdep.ecosystem, &fdep.package, ver, integrity)?;
        }
        for (eco, pkgs) in &lock.foreign {
            for (pkg_name, (ver, integrity)) in pkgs {
                verify_foreign_artifact(eco, pkg_name, ver, integrity)?;
            }
        }
        let foreign_count: usize = lock.foreign.values().map(BTreeMap::len).sum();
        if foreign_count > 0 {
            println!(
                "frozen install verified ({} packages, {} foreign)",
                lock.packages.len(),
                foreign_count
            );
        } else {
            println!("frozen install verified ({} packages)", lock.packages.len());
        }
        return Ok(());
    }

    let next_lock = resolve_all_v3(project, &lock, offline, false)?;
    write_lock_v3(project, &next_lock)?;
    println!(
        "installed {} packages into {}",
        next_lock.packages.len(),
        pkg_cache_root().display()
    );
    Ok(())
}

/// `zio pkg update [--offline]` on `package.zio` + `zio.lock` schema 3.
/// Re-resolves every declared ref and transitive dependency against its Git source.
pub(crate) fn cmd_update_v3(project: &Path, args: &[String]) -> Result<(), String> {
    if let Some(arg) = args.iter().find(|a| *a != "--offline") {
        return Err(format!(
            "pkg update: unknown flag {arg}; usage: zio pkg update [--offline]"
        ));
    }
    let offline = args.iter().any(|a| a == "--offline");
    if !has_package_zio(project) {
        return Err(format!(
            "no {PACKAGE_MANIFEST} in {}; run `zio pkg init` first",
            project.display()
        ));
    }
    let old_lock = read_lock_v3(project)?;
    let next_lock = resolve_all_v3(project, &old_lock, offline, true)?;
    write_lock_v3(project, &next_lock)?;
    if next_lock.packages.is_empty() {
        println!("nothing to update");
        return Ok(());
    }
    let mut changed = 0usize;
    for (key, pkg) in &next_lock.packages {
        let prev_commit = old_lock.packages.get(key).map(|p| p.commit.as_str());
        if prev_commit != Some(pkg.commit.as_str()) {
            changed += 1;
            println!(
                "updated {key} ({}, commit {}, tree {})",
                pkg.git_ref,
                &pkg.commit[..12.min(pkg.commit.len())],
                &pkg.tree_sha256[..12.min(pkg.tree_sha256.len())]
            );
        }
    }
    if changed == 0 {
        println!(
            "all {} packages already up to date",
            next_lock.packages.len()
        );
    }
    Ok(())
}

/// `zio pkg list` on `package.zio` + `zio.lock` schema 3.
pub(crate) fn cmd_list_v3(project: &Path) -> Result<(), String> {
    let declared = if has_package_zio(project) {
        read_package_zio_deps(project)?.2
    } else {
        Vec::new()
    };
    let lock = read_lock_v3(project)?;
    let cache_state = |pkg: &LockV3Package| {
        if cache_dir_for(&pkg.tree_sha256).is_dir() {
            "yes"
        } else {
            "no"
        }
    };
    println!(
        "{:<24} {:<12} {:<10} {:<12} cache",
        "package", "ref", "version", "commit"
    );
    let mut covered = BTreeSet::new();
    for dep in &declared {
        if dep.workspace {
            println!("{:<24} {:<12} {:<10} {:<12} workspace", dep.alias, "-", "-", "-");
            continue;
        }
        let key = lock.root_aliases.get(&dep.alias);
        let pkg = key.and_then(|k| {
            covered.insert(k.clone());
            lock.packages.get(k)
        });
        let commit_short = pkg
            .map(|p| p.commit.chars().take(12).collect::<String>())
            .unwrap_or_else(|| "-".to_string());
        println!(
            "{:<24} {:<12} {:<10} {:<12} {}",
            dep.alias,
            dep.version_ref,
            pkg.map(|p| p.version.as_str()).unwrap_or("-"),
            commit_short,
            pkg.map(cache_state).unwrap_or("-")
        );
    }
    let reachable = reachable_lock_keys(&lock);
    for (key, pkg) in &lock.packages {
        if covered.contains(key) {
            continue;
        }
        let role = if reachable.contains(key) {
            "(transitive)"
        } else {
            "(orphan)"
        };
        let commit_short: String = pkg.commit.chars().take(12).collect();
        println!(
            "{:<24} {:<12} {:<10} {:<12} {}",
            key,
            role,
            pkg.version,
            commit_short,
            cache_state(pkg)
        );
    }
    let declared_foreign = if has_package_zio(project) {
        read_package_zio_foreign(project)?
    } else {
        Vec::new()
    };
    let mut covered_foreign = BTreeSet::new();
    for fdep in &declared_foreign {
        let label = format!("#{}/{}", fdep.ecosystem, fdep.package);
        let pinned = lock
            .foreign
            .get(&fdep.ecosystem)
            .and_then(|m| m.get(&fdep.package));
        covered_foreign.insert((fdep.ecosystem.clone(), fdep.package.clone()));
        let (ver, digest_short, cached) = match pinned {
            Some((v, d)) => (
                v.as_str(),
                d.chars().take(12).collect::<String>(),
                if foreign_artifact_path(&fdep.ecosystem, &fdep.package, v, d).is_file() {
                    "yes"
                } else {
                    "no"
                },
            ),
            None => ("-", "-".to_string(), "-"),
        };
        println!(
            "{:<24} {:<12} {:<10} {:<12} {}",
            label, fdep.constraint, ver, digest_short, cached
        );
    }
    for (eco, pkgs) in &lock.foreign {
        for (pkg_name, (ver, digest)) in pkgs {
            if covered_foreign.contains(&(eco.clone(), pkg_name.clone())) {
                continue;
            }
            let label = format!("#{eco}/{pkg_name}");
            let digest_short: String = digest.chars().take(12).collect();
            let cached = if foreign_artifact_path(eco, pkg_name, ver, digest).is_file() {
                "yes"
            } else {
                "no"
            };
            println!(
                "{:<24} {:<12} {:<10} {:<12} {}",
                label, "(orphan)", ver, digest_short, cached
            );
        }
    }
    Ok(())
}

/// Intercept `zio pkg update/list` and top-level `zio update/upgrade/list` for `package.zio` /
/// `zio.lock` schema-3 projects so they dispatch cleanly to the v3 package manager.
pub(crate) fn try_dispatch_v3(args: &[String]) -> Result<bool, String> {
    let Some((first, rest)) = args.split_first() else {
        return Ok(false);
    };
    let (cmd, cmd_args) = if first == "pkg" {
        match rest.split_first() {
            Some((sub, sub_rest)) => (sub.as_str(), sub_rest),
            None => return Ok(false),
        }
    } else {
        if rest.iter().any(|a| a == "-g" || a == "--global") {
            return Ok(false);
        }
        match first.as_str() {
            "upgrade" => ("update", rest),
            "update" | "list" => (first.as_str(), rest),
            _ => return Ok(false),
        }
    };
    if cmd != "update" && cmd != "list" {
        return Ok(false);
    }
    let project = std::env::current_dir().map_err(|e| e.to_string())?;
    let is_v3 = is_lock_v3(&project)?
        || (has_package_zio(&project) && !project.join("zio.pkg").exists());
    if !is_v3 {
        return Ok(false);
    }
    match cmd {
        "update" => cmd_update_v3(&project, cmd_args)?,
        "list" => cmd_list_v3(&project)?,
        _ => return Ok(false),
    }
    Ok(true)
}

/// `zio pkg verify [--offline]` on `package.zio` + `zio.lock` schema 3.
pub(crate) fn cmd_verify_v3(project: &Path, args: &[String]) -> Result<(), String> {
    if let Some(arg) = args.iter().find(|a| *a != "--offline") {
        return Err(format!(
            "pkg verify: unknown flag {arg}; usage: zio pkg verify [--offline]"
        ));
    }
    let graph = locked_graph_v3(project)?;
    if graph.packs.is_empty() && graph.foreign.is_empty() {
        println!("nothing locked");
        return Ok(());
    }
    for (key, pack) in &graph.packs {
        println!("{key}: ok (tree {})", &pack.sha256[..12]);
    }
    for f in &graph.foreign {
        verify_foreign_artifact(&f.ecosystem, &f.name, &f.version, &f.integrity)?;
        println!(
            "foreign {}/{} {}: ok (sha256 {})",
            f.ecosystem,
            f.name,
            f.version,
            &f.integrity[..12.min(f.integrity.len())]
        );
    }
    Ok(())
}

fn url_encode_query(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                out.push_str(&format!("%{:02X}", b));
            }
        }
    }
    out
}

/// Parse a registry v1 S-expression (`{:schema 1 :packages [...]}`) and print matching packages.
fn search_registry_sexp(
    text: &str,
    keyword: &str,
    filter_locally: bool,
    origin: &str,
) -> Result<Option<usize>, String> {
    let forms = read_program(text).map_err(|e| format!("{origin}: {e}"))?;
    let Some(Sexp::Map(entries, _)) = forms.first() else {
        return Ok(None);
    };
    let Some((_, Sexp::Vector(pkgs, _))) = entries
        .iter()
        .find(|(k, _)| matches!(k, Sexp::Keyword(n, _) if n == "packages"))
    else {
        return Ok(None);
    };
    let needle = keyword.to_lowercase();
    let mut found = 0usize;
    for item in pkgs {
        let Sexp::Map(fields, _) = item else { continue };
        let mut source = String::new();
        let mut version = String::new();
        let mut summary = String::new();
        let mut tags = Vec::new();
        for (k, v) in fields {
            let Sexp::Keyword(name, _) = k else { continue };
            match (name.as_str(), v) {
                ("source", Sexp::String(s, _)) => source = s.clone(),
                ("version", Sexp::String(s, _)) => version = s.clone(),
                ("summary", Sexp::String(s, _)) => summary = s.clone(),
                ("tags", Sexp::Vector(ts, _)) => {
                    for t in ts {
                        if let Sexp::String(s, _) = t {
                            tags.push(s.clone());
                        }
                    }
                }
                _ => {}
            }
        }
        let matches = if filter_locally {
            let hay = format!("{source} {summary} {}", tags.join(" ")).to_lowercase();
            hay.contains(&needle)
        } else {
            true
        };
        if matches {
            println!("{:<36} v{:<8} {}", source, version, summary);
            found += 1;
        }
    }
    Ok(Some(found))
}

/// Search a read-only `packages.zio` registry index (`{:schema 1 :packages [...]}`),
/// supporting both remote HTTP registries (`ZIO_REGISTRY=https://...`) via `/api/search?q=...`
/// and local `packages.zio` files.
pub(crate) fn try_search_registry_v1(keyword: &str) -> Result<Option<usize>, String> {
    if let Ok(env) = std::env::var("ZIO_REGISTRY") {
        let trimmed = env.trim();
        if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
            #[cfg(feature = "host-platform")]
            {
                let base = trimmed.trim_end_matches('/');
                let url = format!("{base}/api/search?q={}", url_encode_query(keyword));
                let resp = ureq::get(&url)
                    .call()
                    .map_err(|e| format!("registry search failed ({url}): {e}"))?;
                let body = resp
                    .into_string()
                    .map_err(|e| format!("cannot read registry response ({url}): {e}"))?;
                return search_registry_sexp(&body, keyword, false, &url);
            }
            #[cfg(not(feature = "host-platform"))]
            {
                return Err(format!(
                    "HTTP registry search ({trimmed}) requires the host-platform feature"
                ));
            }
        }
    }

    let candidates: Vec<PathBuf> = {
        let mut v = Vec::new();
        if let Ok(env) = std::env::var("ZIO_REGISTRY") {
            let p = PathBuf::from(env);
            if p.is_file() {
                v.push(p);
            }
        }
        if let Ok(cwd) = std::env::current_dir() {
            let p = cwd.join("apps/registry/packages.zio");
            if p.is_file() {
                v.push(p);
            }
        }
        v
    };
    let Some(path) = candidates.into_iter().next() else {
        return Ok(None);
    };
    let text =
        fs::read_to_string(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    search_registry_sexp(&text, keyword, true, &path.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_v3_roundtrips_deps_map() {
        let tmp = std::env::temp_dir().join(format!("zio-lock-v3-deps-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        let mut lock = LockV3::default();
        lock.root_aliases
            .insert("a".to_string(), "github.com/acme/a@1".to_string());
        let mut a_deps = BTreeMap::new();
        a_deps.insert("b".to_string(), "github.com/acme/b@0".to_string());
        lock.packages.insert(
            "github.com/acme/a@1".to_string(),
            LockV3Package {
                source: "github.com/acme/a".to_string(),
                subdir: String::new(),
                version: "1.0.0".to_string(),
                git_ref: "v1.0.0".to_string(),
                commit: "a".repeat(40),
                tree_sha256: "1".repeat(64),
                edition: 1,
                deps: a_deps,
            },
        );
        lock.packages.insert(
            "github.com/acme/b@0".to_string(),
            LockV3Package {
                source: "github.com/acme/b".to_string(),
                subdir: String::new(),
                version: "0.2.0".to_string(),
                git_ref: "v0.2.0".to_string(),
                commit: "b".repeat(40),
                tree_sha256: "2".repeat(64),
                edition: 1,
                deps: BTreeMap::new(),
            },
        );

        write_lock_v3(&tmp, &lock).unwrap();
        let parsed = read_lock_v3(&tmp).unwrap();
        assert_eq!(parsed, lock);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn reachable_lock_keys_follows_transitive_edges() {
        let mut lock = LockV3::default();
        lock.root_aliases
            .insert("a".to_string(), "k/a@1".to_string());
        let mut a_deps = BTreeMap::new();
        a_deps.insert("b".to_string(), "k/b@1".to_string());
        lock.packages.insert(
            "k/a@1".to_string(),
            LockV3Package {
                source: "k/a".to_string(),
                subdir: String::new(),
                version: "1.0.0".to_string(),
                git_ref: "v1.0.0".to_string(),
                commit: "a".repeat(40),
                tree_sha256: "1".repeat(64),
                edition: 1,
                deps: a_deps,
            },
        );
        lock.packages.insert(
            "k/b@1".to_string(),
            LockV3Package {
                source: "k/b".to_string(),
                subdir: String::new(),
                version: "1.0.0".to_string(),
                git_ref: "v1.0.0".to_string(),
                commit: "b".repeat(40),
                tree_sha256: "2".repeat(64),
                edition: 1,
                deps: BTreeMap::new(),
            },
        );
        lock.packages.insert(
            "k/orphan@1".to_string(),
            LockV3Package {
                source: "k/orphan".to_string(),
                subdir: String::new(),
                version: "1.0.0".to_string(),
                git_ref: "v1.0.0".to_string(),
                commit: "c".repeat(40),
                tree_sha256: "3".repeat(64),
                edition: 1,
                deps: BTreeMap::new(),
            },
        );
        let reach = reachable_lock_keys(&lock);
        assert!(reach.contains("k/a@1"));
        assert!(reach.contains("k/b@1"));
        assert!(!reach.contains("k/orphan@1"));
    }

    #[test]
    fn search_registry_sexp_parses_http_api_response() {
        let body = r#"{:schema 1 :query "http" :packages [{:source "github.com/use-zio/rill" :version "0.1.0" :summary "HTTP router"}]}"#;
        let count = search_registry_sexp(body, "http", false, "http://test/api/search")
            .unwrap()
            .unwrap();
        assert_eq!(count, 1);
    }

    #[test]
    fn url_encode_query_escapes_special_chars() {
        assert_eq!(url_encode_query("hello world&q=1"), "hello%20world%26q%3D1");
    }

    #[test]
    fn lock_v3_roundtrips_foreign_section() {
        let tmp = std::env::temp_dir().join(format!("zio-lock-v3-foreign-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        let digest_js = "a".repeat(64);
        let digest_py = "b".repeat(64);
        let mut lock = LockV3::default();
        lock.foreign
            .entry("js".into())
            .or_default()
            .insert("lodash-es".into(), ("4.17.21".into(), digest_js.clone()));
        lock.foreign
            .entry("py".into())
            .or_default()
            .insert("demo".into(), ("1.0.0".into(), digest_py.clone()));

        write_lock_v3(&tmp, &lock).unwrap();
        let parsed = read_lock_v3(&tmp).unwrap();
        assert_eq!(parsed, lock);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn read_package_zio_foreign_parses_dependency_and_package_js() {
        let tmp = std::env::temp_dir().join(format!("zio-pkg-zio-foreign-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        fs::write(
            tmp.join(PACKAGE_MANIFEST),
            r##"(package github.com/acme/demo
  (version "0.1.0")
  (edition 1)
  (dep demo "#py/demo" "^1.0.0")
  (package/js lodash-es "^4.17.0")
  (package/js @scope/pkg "^2.0.0"))
"##,
        )
        .unwrap();

        let foreign = read_package_zio_foreign(&tmp).unwrap();
        assert_eq!(
            foreign,
            vec![
                DeclaredForeign {
                    ecosystem: "py".into(),
                    package: "demo".into(),
                    constraint: "^1.0.0".into(),
                },
                DeclaredForeign {
                    ecosystem: "js".into(),
                    package: "lodash-es".into(),
                    constraint: "^4.17.0".into(),
                },
                DeclaredForeign {
                    ecosystem: "js".into(),
                    package: "@scope/pkg".into(),
                    constraint: "^2.0.0".into(),
                },
            ]
        );
        let _ = fs::remove_dir_all(&tmp);
    }
}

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

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use sha2::{Digest, Sha256};

use crate::package_manifest;
use crate::pkg::{LockedGraph, LockedPack, zio_home};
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

/// Parsed `zio.lock` schema 3.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct LockV3 {
    pub packages: BTreeMap<String, LockV3Package>,
    pub root_aliases: BTreeMap<String, String>,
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
            out.push_str(&format!(
                "{:?}\n   {{:source {:?}\n    :subdir {:?}\n    :version {:?}\n    :ref {:?}\n    :commit {:?}\n    :tree-sha256 {:?}\n    :edition {}\n    :deps {{}}}}",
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
    out.push_str(" :foreign {}}\n");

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
    let canonical_project = project
        .canonicalize()
        .map_err(|e| format!("{}: {e}", project.display()))?;

    if !lock_exists {
        if declared.iter().any(|d| !d.workspace) {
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

    Ok(LockedGraph {
        packs,
        roots: lock.root_aliases,
        foreign: Vec::new(),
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

    let mut lock = read_lock_v3(project)?;
    let canonical = git_src.canonical_id();
    let pkg = if offline {
        // Offline add succeeds only if an existing lock entry matches the source and its cache is intact.
        let existing = lock
            .packages
            .values()
            .find(|p| {
                let id = if p.subdir.is_empty() {
                    p.source.clone()
                } else {
                    format!("{}/{}", p.source, p.subdir)
                };
                id == canonical
            })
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
    lock.packages.insert(key.clone(), pkg.clone());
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
        let kept_keys: std::collections::BTreeSet<String> =
            lock.root_aliases.values().cloned().collect();
        lock.packages.retain(|k, _| kept_keys.contains(k));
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

    let mut lock = read_lock_v3(project)?;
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
            let Some(pkg) = lock.packages.get(key) else {
                return Err(format!(
                    "--frozen: alias {:?} points to missing lock key {key}",
                    dep.alias
                ));
            };
            let dir = cache_dir_for(&pkg.tree_sha256);
            if !dir.is_dir() {
                if offline {
                    return Err(format!(
                        "--frozen --offline: cached tree {} for {key} is missing",
                        pkg.tree_sha256
                    ));
                }
                let src = GitSource::parse(&dep.source)?;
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
        println!("frozen install verified ({} packages)", lock.packages.len());
        return Ok(());
    }

    let mut next_lock = LockV3::default();
    for dep in &declared {
        if dep.workspace {
            continue;
        }
        let git_src = GitSource::parse(&dep.source)?;
        let canonical = git_src.canonical_id();
        // Reuse existing lock entry if already locked and cached cleanly.
        let reused = lock
            .root_aliases
            .get(&dep.alias)
            .and_then(|k| lock.packages.get(k))
            .filter(|p| {
                let id = if p.subdir.is_empty() {
                    p.source.clone()
                } else {
                    format!("{}/{}", p.source, p.subdir)
                };
                id == canonical && p.git_ref == dep.version_ref
            })
            .cloned();

        let pkg = match reused {
            Some(existing)
                if cache_dir_for(&existing.tree_sha256).is_dir()
                    && tree_sha256(&cache_dir_for(&existing.tree_sha256))
                        .ok()
                        .as_deref()
                        == Some(existing.tree_sha256.as_str()) =>
            {
                existing
            }
            _ => fetch_and_cache(&git_src, &dep.version_ref, offline)?,
        };
        let key = lock_key_for(&canonical, &pkg.version);
        next_lock
            .root_aliases
            .insert(dep.alias.clone(), key.clone());
        next_lock.packages.insert(key, pkg);
    }
    lock = next_lock;
    write_lock_v3(project, &lock)?;
    println!(
        "installed {} packages into {}",
        lock.packages.len(),
        pkg_cache_root().display()
    );
    Ok(())
}

/// `zio pkg verify [--offline]` on `package.zio` + `zio.lock` schema 3.
pub(crate) fn cmd_verify_v3(project: &Path, args: &[String]) -> Result<(), String> {
    if let Some(arg) = args.iter().find(|a| *a != "--offline") {
        return Err(format!(
            "pkg verify: unknown flag {arg}; usage: zio pkg verify [--offline]"
        ));
    }
    let graph = locked_graph_v3(project)?;
    if graph.packs.is_empty() {
        println!("nothing locked");
        return Ok(());
    }
    for (key, pack) in &graph.packs {
        println!("{key}: ok (tree {})", &pack.sha256[..12]);
    }
    Ok(())
}

/// Search a read-only `packages.zio` registry index (`{:schema 1 :packages [...]}`).
pub(crate) fn try_search_registry_v1(keyword: &str) -> Result<Option<usize>, String> {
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
    let forms = read_program(&text).map_err(|e| format!("{}: {e}", path.display()))?;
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
        let hay = format!("{source} {summary} {}", tags.join(" ")).to_lowercase();
        if hay.contains(&needle) {
            println!("{:<36} v{:<8} {}", source, version, summary);
            found += 1;
        }
    }
    Ok(Some(found))
}

//! Project manifest, dependency resolution and lockfile (E01/EKO-006).
//!
//! The manifest (`zio-project.zio`) is DATA — a map literal read through
//! the Zio reader and validated structurally; no expression is ever
//! evaluated. Resolution turns each dependency into a canonical module
//! root plus a content checksum; the lockfile (`zio-lock.zio`) records
//! exactly what resolution produced, and `verify` recomputes it. Package
//! resolution is an assembly-time concern: its only product is entries in
//! [`ModuleRoots`], and `require` semantics are untouched.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use sha2::{Digest, Sha256};

use zio_core::error::EvalError;
use zio_core::sexp::Sexp;
use zio_core::span::SourceMap;

pub const MANIFEST_NAME: &str = "zio-project.zio";
pub const LOCK_NAME: &str = "zio-lock.zio";
const LOCK_VERSION: i64 = 1;

/// One resolved dependency from the manifest.
#[derive(Debug, Clone)]
pub enum Dependency {
    Path { path: String },
    Git { url: String, rev: String },
}

#[derive(Debug, Default)]
pub struct Manifest {
    pub name: String,
    pub dependencies: BTreeMap<String, Dependency>,
}

/// One entry of a resolved lockfile.
#[derive(Debug, Clone)]
pub struct LockedPackage {
    pub root: PathBuf,
    pub checksum: String,
    pub git: Option<(String, String)>, // url, rev
}

#[derive(Debug, Default)]
pub struct Lockfile {
    pub packages: BTreeMap<String, LockedPackage>,
}

// ── Data-only manifest reading ───────────────────────────────────────

fn read_one_form(name: &str, text: &str) -> Result<Sexp, EvalError> {
    let source_map = SourceMap::new();
    let source_id = source_map.register(name.to_string(), text.to_string());
    let forms = zio_core::reader::reader::read_program_with_source(text, source_id)
        .map_err(|e| e.into_eval(name))?;
    if forms.len() != 1 {
        return Err(EvalError::custom(format!(
            "{name}: expected exactly one map literal, got {} forms",
            forms.len()
        )));
    }
    Ok(forms[0].clone())
}

/// Manifests and lockfiles are declarations: the reader output must be a
/// literal made only of data shapes. A symbol would mean executable
/// intent (`{:name (+ 1 2)}` must not run `(+ 1 2)`), so it refuses.
fn require_data(form: &Sexp, what: &str) -> Result<(), EvalError> {
    match form {
        Sexp::Nil
        | Sexp::Boolean(_)
        | Sexp::Integer(..)
        | Sexp::Float(..)
        | Sexp::String(..)
        | Sexp::Keyword(..) => Ok(()),
        Sexp::Symbol(s, _) => Err(EvalError::custom(format!(
            "{what}: manifests are data, not code: unexpected symbol {s}"
        ))),
        Sexp::List(items, _) | Sexp::Vector(items, _) => {
            items.iter().try_for_each(|i| require_data(i, what))
        }
        Sexp::Map(entries, _) => entries
            .iter()
            .try_for_each(|(k, v)| require_data(k, what).and_then(|_| require_data(v, what))),
        Sexp::Char(..) => Ok(()),
    }
}

fn expect_string(form: &Sexp, what: &str) -> Result<String, EvalError> {
    match form {
        Sexp::String(s, _) => Ok(s.clone()),
        other => Err(EvalError::custom(format!(
            "{what}: expected string, got {}",
            other
        ))),
    }
}

fn expect_keyword(form: &Sexp, what: &str) -> Result<String, EvalError> {
    match form {
        Sexp::Keyword(k, _) => Ok(k.clone()),
        other => Err(EvalError::custom(format!(
            "{what}: expected keyword, got {}",
            other
        ))),
    }
}

fn expect_map(form: &Sexp, what: &str) -> Result<im::HashMap<Sexp, Sexp>, EvalError> {
    match form {
        Sexp::Map(entries, _) => Ok(entries.clone()),
        other => Err(EvalError::custom(format!(
            "{what}: expected map, got {}",
            other
        ))),
    }
}

/// Parse and validate the manifest. Unknown keys and non-data shapes are
/// configuration errors, not warnings.
pub fn parse_manifest(text: &str) -> Result<Manifest, EvalError> {
    let form = read_one_form(MANIFEST_NAME, text)?;
    require_data(&form, MANIFEST_NAME)?;
    let entries = expect_map(&form, MANIFEST_NAME)?;
    let mut manifest = Manifest::default();
    for (key, value) in &entries {
        let key = expect_keyword(key, MANIFEST_NAME)?;
        match key.as_str() {
            "name" => manifest.name = expect_string(value, ":name")?,
            "version" | "language" => {
                expect_string(value, &format!(":{key}"))?;
            }
            "dependencies" => {
                let deps = expect_map(value, ":dependencies")?;
                for (dep_name, spec) in &deps {
                    let dep_name = expect_keyword(dep_name, ":dependencies")?;
                    let what = format!(":dependencies :{dep_name}");
                    let spec = expect_map(spec, &what)?;
                    // Map iteration order is arbitrary: collect the
                    // fields first, assemble and validate afterwards.
                    let mut path: Option<String> = None;
                    let mut url: Option<String> = None;
                    let mut rev: Option<String> = None;
                    for (spec_key, spec_value) in &spec {
                        let spec_key = expect_keyword(spec_key, &what)?;
                        match spec_key.as_str() {
                            "path" => {
                                path = Some(expect_string(spec_value, &format!("{what} :path"))?)
                            }
                            "git" => {
                                url = Some(expect_string(spec_value, &format!("{what} :git"))?)
                            }
                            "rev" => {
                                rev = Some(expect_string(spec_value, &format!("{what} :rev"))?)
                            }
                            other => {
                                return Err(EvalError::custom(format!(
                                    "{what}: unknown key :{other}"
                                )));
                            }
                        }
                    }
                    let dep = match (path, url, rev) {
                        (Some(_), Some(_), _) => {
                            return Err(EvalError::custom(format!(
                                "{what}: :path and :git are exclusive"
                            )));
                        }
                        (Some(path), None, _) => Dependency::Path { path },
                        (None, Some(url), Some(rev)) => Dependency::Git { url, rev },
                        (None, Some(_), None) => {
                            return Err(EvalError::custom(format!("{what}: :git requires :rev")));
                        }
                        (None, None, _) => {
                            return Err(EvalError::custom(format!(
                                "{what}: needs :path or :git/:rev"
                            )));
                        }
                    };
                    manifest.dependencies.insert(dep_name, dep);
                }
            }
            other => {
                return Err(EvalError::custom(format!(
                    "{MANIFEST_NAME}: unknown key :{other}"
                )));
            }
        }
    }
    if manifest.name.is_empty() {
        return Err(EvalError::custom(format!(
            "{MANIFEST_NAME}: :name is required"
        )));
    }
    Ok(manifest)
}

pub fn read_manifest(dir: &Path) -> Result<Option<Manifest>, EvalError> {
    let path = dir.join(MANIFEST_NAME);
    if !path.is_file() {
        return Ok(None);
    }
    let text = std::fs::read_to_string(&path)
        .map_err(|e| EvalError::custom(format!("cannot read {}: {e}", path.display())))?;
    parse_manifest(&text).map(Some)
}

// ── Content hashing ──────────────────────────────────────────────────

/// sha256 over the package's `*.zio` sources: relative path and length
/// prefix every file so renames and truncation both move the hash. The
/// walk is deterministic (sorted), skipping `.git`.
fn hash_zio_tree(root: &Path) -> Result<String, EvalError> {
    let mut files = Vec::new();
    collect_zio_files(root, root, &mut files)?;
    files.sort();
    let mut hasher = Sha256::new();
    for rel in &files {
        let contents = std::fs::read(root.join(rel)).map_err(|e| {
            EvalError::custom(format!("cannot read {}: {e}", root.join(rel).display()))
        })?;
        hasher.update(rel.to_string_lossy().as_bytes());
        hasher.update([0]);
        hasher.update((contents.len() as u64).to_le_bytes());
        hasher.update(&contents);
    }
    Ok(format!("sha256:{:x}", hasher.finalize()))
}

fn collect_zio_files(root: &Path, dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), EvalError> {
    let entries = std::fs::read_dir(dir)
        .map_err(|e| EvalError::custom(format!("cannot read {}: {e}", dir.display())))?;
    for entry in entries {
        let entry =
            entry.map_err(|e| EvalError::custom(format!("cannot read {}: {e}", dir.display())))?;
        let path = entry.path();
        let name = entry.file_name();
        if path.is_dir() {
            if name == ".git" {
                continue;
            }
            collect_zio_files(root, &path, out)?;
        } else if path.extension().is_some_and(|ext| ext == "zio") {
            let rel = path.strip_prefix(root).map_err(|e| {
                EvalError::custom(format!("cannot relativize {}: {e}", path.display()))
            })?;
            out.push(rel.to_path_buf());
        }
    }
    Ok(())
}

// ── Git cache ────────────────────────────────────────────────────────

pub fn cache_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("ZIO_CACHE") {
        return PathBuf::from(dir);
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    home.join(".cache").join("zio")
}

fn sanitize(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// The checkout for a pinned git dependency: cloned once into the offline
/// cache, then reused. Cache presence is proven by a marker file naming
/// url and rev, so an interrupted clone is not mistaken for a hit.
fn ensure_git_checkout(name: &str, url: &str, rev: &str) -> Result<PathBuf, EvalError> {
    let dir = cache_dir()
        .join("deps")
        .join(sanitize(name))
        .join(sanitize(rev));
    let marker = dir.join(".zio-dep-checkout");
    if marker.is_file() {
        let recorded = std::fs::read_to_string(&marker)
            .map_err(|e| EvalError::custom(format!("cannot read {}: {e}", marker.display())))?;
        if recorded.trim() == format!("{url} {rev}") {
            return Ok(dir);
        }
        return Err(EvalError::custom(format!(
            "dependency-unavailable: cache for {name} holds a different source ({})",
            recorded.trim()
        )));
    }
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)
        .map_err(|e| EvalError::custom(format!("cannot create {}: {e}", dir.display())))?;
    let run = |description: &str, mut command: Command| -> Result<(), EvalError> {
        let output = command
            .output()
            .map_err(|e| EvalError::custom(format!("git unavailable for {description}: {e}")))?;
        if !output.status.success() {
            return Err(EvalError::custom(format!(
                "dependency-unavailable: {description} failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        Ok(())
    };
    let mut clone = Command::new("git");
    clone.args(["clone", "--no-checkout", url]).arg(&dir);
    run(&format!("clone {url}"), clone)?;
    let mut checkout = Command::new("git");
    checkout
        .args(["checkout", "--detach", rev])
        .current_dir(&dir);
    run(&format!("checkout {rev}"), checkout)?;
    std::fs::write(&marker, format!("{url} {rev}"))
        .map_err(|e| EvalError::custom(format!("cannot write {}: {e}", marker.display())))?;
    Ok(dir)
}

// ── Lockfile ─────────────────────────────────────────────────────────

fn write_zio_string(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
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
}

/// Serialize the lockfile deterministically (sorted by package name).
pub fn serialize_lockfile(lock: &Lockfile) -> String {
    let mut out = String::new();
    out.push_str(&format!("{{:lock-version {LOCK_VERSION}\n :packages {{"));
    for (i, (name, package)) in lock.packages.iter().enumerate() {
        if i > 0 {
            out.push_str("\n            ");
        }
        out.push(':');
        out.push_str(name);
        out.push_str(" {:source ");
        match &package.git {
            Some((url, rev)) => {
                out.push_str("{:git ");
                write_zio_string(&mut out, url);
                out.push_str(" :rev ");
                write_zio_string(&mut out, rev);
                out.push('}');
            }
            None => {
                out.push_str("{:path ");
                write_zio_string(&mut out, &package.root.to_string_lossy());
                out.push('}');
            }
        }
        out.push_str(" :checksum ");
        write_zio_string(&mut out, &package.checksum);
        out.push('}');
    }
    out.push_str("}}\n");
    out
}

fn parse_lockfile(text: &str) -> Result<Lockfile, EvalError> {
    let form = read_one_form(LOCK_NAME, text)?;
    require_data(&form, LOCK_NAME)?;
    let entries = expect_map(&form, LOCK_NAME)?;
    let mut lock = Lockfile::default();
    for (key, value) in &entries {
        match expect_keyword(key, LOCK_NAME)?.as_str() {
            "lock-version" => match value {
                Sexp::Integer(v, _) if *v == LOCK_VERSION => {}
                other => {
                    return Err(EvalError::custom(format!(
                        "{LOCK_NAME}: unsupported lock-version {}",
                        other
                    )));
                }
            },
            "packages" => {
                let packages = expect_map(value, ":packages")?;
                for (name, package) in &packages {
                    let name = expect_keyword(name, ":packages")?;
                    let what = format!(":packages :{name}");
                    let fields = expect_map(package, &what)?;
                    let mut source: Option<(bool, String)> = None; // (is_git, value)
                    let mut rev: Option<String> = None;
                    let mut checksum: Option<String> = None;
                    for (field_key, field_value) in &fields {
                        match expect_keyword(field_key, &what)?.as_str() {
                            "source" => {
                                let source_fields =
                                    expect_map(field_value, &format!("{what} :source"))?;
                                for (sk, sv) in &source_fields {
                                    match expect_keyword(sk, &format!("{what} :source"))?.as_str() {
                                        "path" => {
                                            source = Some((false, expect_string(sv, "path")?))
                                        }
                                        "git" => source = Some((true, expect_string(sv, "git")?)),
                                        "rev" => rev = Some(expect_string(sv, "rev")?),
                                        other => {
                                            return Err(EvalError::custom(format!(
                                                "{what} :source: unknown key :{other}"
                                            )));
                                        }
                                    }
                                }
                            }
                            "checksum" => checksum = Some(expect_string(field_value, "checksum")?),
                            other => {
                                return Err(EvalError::custom(format!(
                                    "{what}: unknown key :{other}"
                                )));
                            }
                        }
                    }
                    let (is_git, source_value) = source
                        .ok_or_else(|| EvalError::custom(format!("{what}: missing :source")))?;
                    let checksum = checksum
                        .ok_or_else(|| EvalError::custom(format!("{what}: missing :checksum")))?;
                    let package = if is_git {
                        let rev = rev.ok_or_else(|| {
                            EvalError::custom(format!("{what}: git source needs :rev"))
                        })?;
                        LockedPackage {
                            root: ensure_git_checkout(&name, &source_value, &rev)?,
                            checksum,
                            git: Some((source_value, rev)),
                        }
                    } else {
                        LockedPackage {
                            root: PathBuf::from(&source_value),
                            checksum,
                            git: None,
                        }
                    };
                    lock.packages.insert(name, package);
                }
            }
            other => {
                return Err(EvalError::custom(format!(
                    "{LOCK_NAME}: unknown key :{other}"
                )));
            }
        }
    }
    Ok(lock)
}

pub fn read_lockfile(dir: &Path) -> Result<Option<Lockfile>, EvalError> {
    let path = dir.join(LOCK_NAME);
    if !path.is_file() {
        return Ok(None);
    }
    let text = std::fs::read_to_string(&path)
        .map_err(|e| EvalError::custom(format!("cannot read {}: {e}", path.display())))?;
    parse_lockfile(&text).map(Some)
}

/// Resolve one dependency to its checkout root and content checksum.
fn resolve_dependency(name: &str, dep: &Dependency) -> Result<LockedPackage, EvalError> {
    match dep {
        Dependency::Path { path } => {
            let root = Path::new(path).canonicalize().map_err(|e| {
                EvalError::custom(format!("dependency-unavailable: {name}: {path}: {e}"))
            })?;
            if !root.is_dir() {
                return Err(EvalError::custom(format!(
                    "dependency-unavailable: {name}: {path} is not a directory"
                )));
            }
            let checksum = hash_zio_tree(&root)?;
            Ok(LockedPackage {
                root,
                checksum,
                git: None,
            })
        }
        Dependency::Git { url, rev } => {
            let root = ensure_git_checkout(name, url, rev)?;
            let checksum = hash_zio_tree(&root)?;
            Ok(LockedPackage {
                root,
                checksum,
                git: Some((url.clone(), rev.clone())),
            })
        }
    }
}

/// Resolve the manifest into a fresh lockfile (writes nothing).
pub fn resolve(manifest: &Manifest) -> Result<Lockfile, EvalError> {
    let mut lock = Lockfile::default();
    for (name, dep) in &manifest.dependencies {
        let package = resolve_dependency(name, dep)?;
        lock.packages.insert(name.clone(), package);
    }
    Ok(lock)
}

/// Recompute every locked checksum and name the mismatches.
pub fn verify(lock: &Lockfile) -> Result<(), EvalError> {
    let mut problems = Vec::new();
    for (name, package) in &lock.packages {
        if !package.root.is_dir() {
            problems.push(format!(
                ":{} — checkout missing at {}",
                name,
                package.root.display()
            ));
            continue;
        }
        let actual = hash_zio_tree(&package.root).unwrap_or_else(|e| format!("unreadable: {e}"));
        if actual != package.checksum {
            problems.push(format!(
                ":{} — checksum mismatch (locked {}, now {})",
                name, package.checksum, actual
            ));
        }
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(EvalError::custom(format!(
            "project verify failed:\n  {}",
            problems.join("\n  ")
        )))
    }
}

/// Module roots the locked dependencies contribute (assembly-time only;
/// `require` semantics are untouched). Cache-missing git entries refuse
/// by name instead of silently narrowing the search path.
pub fn project_roots(dir: &Path) -> Result<Option<Vec<PathBuf>>, EvalError> {
    if read_manifest(dir)?.is_none() {
        return Ok(None);
    }
    let lock = read_lockfile(dir)?.ok_or_else(|| {
        EvalError::custom(format!(
            "project manifest present but {}: run `zio project resolve` first",
            LOCK_NAME
        ))
    })?;
    let mut roots = Vec::new();
    for (name, package) in &lock.packages {
        if !package.root.is_dir() {
            return Err(EvalError::custom(format!(
                "dependency-unavailable: :{} checkout missing at {}",
                name,
                package.root.display()
            )));
        }
        roots.push(package.root.clone());
    }
    Ok(Some(roots))
}

// ── CLI surface ──────────────────────────────────────────────────────

/// `zio project init|resolve|verify`
pub fn run_project(args: &[String]) -> Result<(), EvalError> {
    let sub = args.first().map(String::as_str).unwrap_or("");
    let cwd =
        std::env::current_dir().map_err(|e| EvalError::custom(format!("cannot get cwd: {e}")))?;
    match sub {
        "init" => {
            let name = args.get(1).cloned().unwrap_or_else(|| {
                cwd.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "unnamed".into())
            });
            let path = cwd.join(MANIFEST_NAME);
            if path.exists() {
                return Err(EvalError::custom(format!(
                    "refusing to overwrite {}",
                    path.display()
                )));
            }
            let mut manifest_text = String::from("{:name ");
            write_zio_string(&mut manifest_text, &name);
            manifest_text.push_str("\n :version \"0.1.0\"\n :dependencies {}}\n");
            std::fs::write(&path, manifest_text)
                .map_err(|e| EvalError::custom(format!("cannot write {}: {e}", path.display())))?;
            println!("wrote {}", path.display());
            Ok(())
        }
        "resolve" => {
            let manifest = read_manifest(&cwd)?.ok_or_else(|| {
                EvalError::custom(format!("no {MANIFEST_NAME} in {}", cwd.display()))
            })?;
            let lock = resolve(&manifest)?;
            let path = cwd.join(LOCK_NAME);
            std::fs::write(&path, serialize_lockfile(&lock))
                .map_err(|e| EvalError::custom(format!("cannot write {}: {e}", path.display())))?;
            println!(
                "resolved {} package(s) → {}",
                lock.packages.len(),
                path.display()
            );
            Ok(())
        }
        "verify" => {
            let lock = read_lockfile(&cwd)?.ok_or_else(|| {
                EvalError::custom(format!(
                    "no {LOCK_NAME} in {}: run `zio project resolve`",
                    cwd.display()
                ))
            })?;
            verify(&lock)?;
            println!("verified {} package(s)", lock.packages.len());
            Ok(())
        }
        other => {
            eprintln!("Usage: zio project init [NAME] | resolve | verify");
            Err(EvalError::custom(format!(
                "unknown project command: {other}"
            )))
        }
    }
}

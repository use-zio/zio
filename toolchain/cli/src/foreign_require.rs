//! ADR-087 D4.3/D6: the native runtime path for scoped foreign module
//! requires. A `#js"lodash-es"` specifier reads as a foreign module
//! node; the CLI arms the loader this module builds when it assembles a
//! script context over a project lock, and every require of one
//! resolves here.
//!
//! The authority chain is exact and has no fallback:
//!
//! - the project manifest is the declared-dependency authority: a
//!   package the manifest does not carry is refused by name, whatever
//!   the lock or a bare path says;
//! - the lock's `:foreign` section is the only identity authority:
//!   version and sha256 come from it, never from the bytes on disk. The
//!   retained vendor artifact under `$ZIO_HOME/archives` is re-hashed
//!   against the pinned digest — bytes that do not match the audited
//!   identity never reach the engine;
//! - the digest-checked bytes are the only source of the materialized
//!   tree: an existing `$ZIO_HOME/foreign` tree is reused only when it
//!   is byte-identical to a fresh extraction of those bytes, and the
//!   ESM entry runs in a dedicated QuickJS realm whose module loader
//!   resolves imports only inside the package root (a self-contained
//!   vendor closure; an external import is a typed refusal);
//! - the `JsEngine` capability is the launcher grant: no grant, no run,
//!   and every exported callable re-checks it on each call.
//!
//! Refusals are typed and name the package: undeclared dependency,
//! unsupported ecosystem or build profile, denied grant, missing
//! artifact, digest mismatch, unsupported `:refer`. There is no
//! download here, no permission expansion, and no bare-path require —
//! a package-manager fetch is the `pkg` command family's audited
//! channel, never the language runtime's.

#[cfg(any(feature = "js-engine", feature = "py-bridge"))]
use sha2::{Digest, Sha256};
#[cfg(any(feature = "js-engine", feature = "py-bridge"))]
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
#[cfg(feature = "py-bridge")]
use std::sync::Arc;

use zio_core::context::{EvalContext, ForeignRequireQuery};
#[cfg(any(feature = "js-engine", feature = "py-bridge"))]
use zio_core::env::Env;
use zio_core::error::EvalError;
#[cfg(any(feature = "js-engine", feature = "py-bridge"))]
use zio_core::gc::Gc;
use zio_core::module::{ForeignPin, Module, PackageGraph};
#[cfg(any(feature = "js-engine", feature = "py-bridge"))]
use zio_core::value::Value;

use crate::pkg_git;

/// Arm the foreign-module require loader over the package graph the run
/// assembled. Without a graph (a bare script, an app container) nothing
/// is armed and foreign requires refuse by name.
///
/// `py` is the launcher's Python grant: the interpreter and bridge paths,
/// both named by the launcher, or nothing at all. It is never read from a
/// manifest, a lock entry, or application data.
pub fn install(ctx: &Rc<EvalContext>, graph: &PackageGraph, py: Option<PyGrant>) {
    let pins: Vec<ForeignPin> = graph.foreign.clone();
    let project_root = graph.project_root.clone();
    let weak = Rc::downgrade(ctx);
    ctx.set_foreign_loader(Box::new(move |query: &ForeignRequireQuery| {
        foreign_require(&weak, &pins, project_root.as_deref(), py.as_ref(), query)
    }));
}

/// Resolve one foreign require: authority checks first, engine last.
fn foreign_require(
    ctx: &std::rc::Weak<EvalContext>,
    pins: &[ForeignPin],
    project_root: Option<&Path>,
    py: Option<&PyGrant>,
    query: &ForeignRequireQuery,
) -> Result<Module, EvalError> {
    let reference = format!("#{}/{}", query.ecosystem, query.package);
    // Unsupported profile first: only vendored js ESM bundles and a
    // launcher-granted Python package have a native runtime path. A lock
    // entry under another ecosystem names a different artifact kind and is
    // refused as such, never conflated.
    let python = match query.ecosystem.as_str() {
        "js" => false,
        "py" => true,
        other => {
            return Err(EvalError::custom(format!(
                "require {reference}: foreign ecosystem {other} has no native runtime \
                 require path; only vendored js ESM bundles and launcher-granted Python \
                 packages execute"
            )));
        }
    };
    // The Python grant is the launcher's, and it is checked before any
    // artifact is touched: no grant, nothing runs.
    if python && py.is_none() {
        return Err(EvalError::custom(format!(
            "require {reference}: the launcher granted no Python interpreter and bridge \
             (--py-python/--py-bridge); granting both is what arms this face"
        )));
    }
    let Some(pin) = pins
        .iter()
        .find(|pin| pin.ecosystem == query.ecosystem && pin.package == query.package)
    else {
        if let Some(other) = pins.iter().find(|pin| pin.package == query.package) {
            return Err(EvalError::custom(format!(
                "require {reference}: the lock pins {package} under foreign ecosystem \
                 {ecosystem}, which has no native runtime path in this run",
                package = other.package,
                ecosystem = other.ecosystem
            )));
        }
        return Err(EvalError::custom(format!(
            "require {reference}: {package} is not a declared foreign dependency of this \
             project (add it with `zio pkg add #{ecosystem}/{package}`)",
            package = query.package,
            ecosystem = query.ecosystem
        )));
    };
    // Declared dependency: the manifest must still carry the reference
    // the lock answers. A lock entry whose declaration was dropped is
    // drift, and the runtime does not honor it.
    let root = project_root.ok_or_else(|| {
        EvalError::custom(format!(
            "require {reference}: this run granted no project root, so the declared \
             dependency cannot be checked"
        ))
    })?;
    let declared = pkg_git::declared_foreign(root)
        .map_err(|error| EvalError::custom(format!("require {reference}: {error}")))?;
    if !declared
        .iter()
        .any(|(ecosystem, package)| ecosystem == &pin.ecosystem && package == &pin.package)
    {
        return Err(EvalError::custom(format!(
            "require {reference}: the project manifest no longer declares {package}; \
             a lock entry without its declaration is not authorization",
            package = pin.package
        )));
    }
    // Launcher grant, fail closed, before any artifact is touched.
    let Some(ctx) = ctx.upgrade() else {
        return Err(EvalError::custom(
            "the evaluation context is gone; the foreign require cannot run",
        ));
    };
    if python {
        #[cfg(feature = "py-bridge")]
        {
            let grant = py.expect("the grant was checked before the pin lookup");
            return load_package(query, pin, grant);
        }
        #[cfg(not(feature = "py-bridge"))]
        {
            let _ = py;
            return Err(EvalError::custom(format!(
                "require {reference}: this zio build has no Python sidecar linked; \
                 Python packages are an unsupported profile here"
            )));
        }
    }
    if !ctx.has_capability(zio_core::harness::Capability::JsEngine) {
        return Err(EvalError::capability_denied("JsEngine"));
    }
    load_vendored(&ctx, query, pin)
}

/// Read the retained, digest-named artifact for one pinned foreign entry
/// and return its verified contents — ONE snapshot, hashed and unpacked
/// once, which is the only bytes any engine is ever handed.
///
/// This is the trust boundary both faces share: the lock pins the
/// identity, the retained file is re-hashed against it, and the archive is
/// unpacked under the audited tar limits. A missing, unreadable, drifting
/// or malformed artifact is a refusal here, before any engine exists.
#[cfg(any(feature = "js-engine", feature = "py-bridge"))]
fn load_verified(
    pin: &ForeignPin,
    reference: &str,
) -> Result<BTreeMap<PathBuf, Vec<u8>>, EvalError> {
    let retained =
        pkg_git::foreign_artifact_path(&pin.ecosystem, &pin.package, &pin.version, &pin.integrity);
    if !retained.exists() {
        return Err(EvalError::custom(format!(
            "require {reference}: the retained vendor artifact {} is missing; run \
             `zio pkg install` to restore it",
            retained.display()
        )));
    }
    // The lock pins the identity; the bytes must re-hash to it. The
    // digest is never taken from the artifact itself, and the hash is
    // taken over one in-memory snapshot that is also what the engine
    // consumes — no check-then-reopen race can interleave different
    // bytes between verification and execution.
    let bytes = std::fs::read(&retained).map_err(|error| {
        EvalError::custom(format!(
            "require {reference}: cannot read {}: {error}",
            retained.display()
        ))
    })?;
    let actual = format!("{:x}", Sha256::digest(&bytes));
    if actual != pin.integrity {
        return Err(EvalError::custom(format!(
            "require {reference}: the retained vendor artifact hashes to {actual} but the \
                 lock pins {}; the vendored bytes are not the audited ones",
            pin.integrity
        )));
    }
    // ONE verified snapshot: the manifest, the entry and every import are
    // served from this map — nothing an engine executes is ever re-read
    // from a path after verification.
    let verified = zio_core::archive_tar::read_tar_gz_map(
        std::io::Cursor::new(&bytes),
        &zio_core::archive_tar::TarLimits::default(),
        "foreign vendor materialization",
    )
    .map_err(|error| EvalError::custom(format!("require {reference}: {error}")))?;
    Ok(verified)
}

/// the locked digest, materialize the package tree from those verified
/// bytes only, and run the
/// ESM entry in its own realm. Nothing here ever fetches — a missing
/// or drifting artifact is a refusal, and restoring it is `zio pkg
/// install`'s audited job.
#[cfg(feature = "js-engine")]
fn load_vendored(
    ctx: &Rc<EvalContext>,
    query: &ForeignRequireQuery,
    pin: &ForeignPin,
) -> Result<Module, EvalError> {
    let reference = format!("#{}/{}", pin.ecosystem, pin.package);
    let verified = load_verified(pin, &reference)?;
    let package_root = package_root_of(&verified).ok_or_else(|| {
        EvalError::custom(format!(
            "require {reference}: the vendored archive for {}/{}/{} lays down no \
             package.json",
            pin.ecosystem, pin.package, pin.version
        ))
    })?;
    materialize(&verified, pin)?;
    let entry = esm_entry(&verified, &package_root, &reference)?;
    let slots = zio_js::interop::vendor_module_slots(ctx, &verified, &package_root, &entry)?;
    // The module installs like any loaded module: an owned env under the
    // requiring env, exports named for the JS export surface. A function
    // export lands in the function slot (Lisp-2, so `(alias/fn …)` and
    // `call` work), a plain value in the value slot.
    let module_env = Gc::new(Env::new(Some(query.parent_env.clone())));
    let mut exports = Vec::with_capacity(slots.len());
    for (name, value) in slots {
        if matches!(value, Value::NativeFunction(_)) {
            module_env.set_fn(name.clone(), value);
        } else {
            module_env.set(name.clone(), value);
        }
        exports.push(name);
    }
    Ok(Module {
        name: zio_core::module::foreign_module_name(&pin.ecosystem, &pin.package),
        env: module_env,
        exports,
        source: None,
        doc: std::cell::RefCell::new(None),
    })
}

/// No native JS engine linked: the vendored runtime is an unsupported
/// profile of this build, refused by name — never a silent no-op.
#[cfg(not(feature = "js-engine"))]
fn load_vendored(
    _ctx: &Rc<EvalContext>,
    query: &ForeignRequireQuery,
    _pin: &ForeignPin,
) -> Result<Module, EvalError> {
    Err(EvalError::custom(format!(
        "require {}: this zio build has no native js engine; vendored foreign \
         dependencies are an unsupported profile here",
        query.specifier
    )))
}

/// The deterministic materialization root for one locked artifact:
/// `$ZIO_HOME/foreign/js/<package>/<version>/<integrity>/`. Same lock
/// identity, same tree — so a repeat require reuses the extracted
/// package offline and two different bytes of "the same version" can
/// never share a tree.
#[cfg(feature = "js-engine")]
fn foreign_cache_dir(pin: &ForeignPin) -> PathBuf {
    pkg_git::zio_home_dir()
        .join("foreign")
        .join(&pin.ecosystem)
        .join(&pin.package)
        .join(&pin.version)
        .join(&pin.integrity)
}

/// Publish the verified snapshot over the deterministic root. The
/// engine never reads this cache — the in-memory map is the whole
/// package surface — but the materialized tree is kept true to the pin:
/// an existing tree is reused only when byte-identical to the verified
/// snapshot, so a legacy or damaged cache is repaired, and the offline
/// disk state always mirrors what the lock pinned.
#[cfg(feature = "js-engine")]
fn materialize(verified: &BTreeMap<PathBuf, Vec<u8>>, pin: &ForeignPin) -> Result<(), EvalError> {
    let cache = foreign_cache_dir(pin);
    let staging = cache.with_file_name(format!(".{}.tmp-{}", pin.integrity, staging_tag()));
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging).map_err(|error| {
        EvalError::custom(format!(
            "cannot stage the vendored package at {}: {error}",
            staging.display()
        ))
    })?;
    let written = (|| -> Result<(), EvalError> {
        for (path, bytes) in verified {
            let target = staging.join(path);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).map_err(|error| {
                    EvalError::custom(format!("cannot stage {}: {error}", target.display()))
                })?;
            }
            std::fs::write(&target, bytes).map_err(|error| {
                EvalError::custom(format!("cannot stage {}: {error}", target.display()))
            })?;
        }
        Ok(())
    })();
    if let Err(error) = written {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(error);
    }
    if let Some(parent) = cache.parent() {
        std::fs::create_dir_all(parent).map_err(|error| {
            EvalError::custom(format!("cannot create {}: {error}", parent.display()))
        })?;
    }
    match publish_verified(&staging, &cache) {
        Ok(()) => Ok(()),
        Err(error) => {
            let _ = std::fs::remove_dir_all(&staging);
            Err(error)
        }
    }
}

/// Install the freshly extracted tree at the cache root: a published
/// tree byte-identical to the extraction is reused; anything else — a
/// legacy cache, a damaged or half-written tree — is replaced by
/// renaming the verified tree into place. `rename` never overwrites a
/// non-empty directory, so a concurrent publisher of the same artifact
/// either wins first (the loser then finds the identical tree already
/// in place) or the incumbent is swapped out and back atomically: the
/// cache root always holds one complete tree.
#[cfg(feature = "js-engine")]
fn publish_verified(staging: &Path, cache: &Path) -> Result<(), EvalError> {
    for _ in 0..4 {
        if dir_trees_identical(staging, cache) {
            let _ = std::fs::remove_dir_all(staging);
            return Ok(());
        }
        match std::fs::rename(staging, cache) {
            Ok(()) => return Ok(()),
            Err(_) => {
                let stale = cache.with_file_name(format!(
                    ".{}.stale-{}",
                    cache
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or("cache"),
                    staging_tag()
                ));
                if std::fs::rename(cache, &stale).is_ok() {
                    if std::fs::rename(staging, cache).is_ok() {
                        let _ = std::fs::remove_dir_all(&stale);
                        return Ok(());
                    }
                    // An extreme publish race: put the incumbent back
                    // rather than leave a gap at the cache root.
                    let _ = std::fs::rename(&stale, cache);
                }
            }
        }
    }
    Err(EvalError::custom(format!(
        "cannot publish the verified vendored package at {}: the cache path never accepted it",
        cache.display()
    )))
}

/// A unique suffix for this process's staging and swap names, so two
/// concurrent runs of the same artifact never collide on a temp path.
#[cfg(any(feature = "js-engine", feature = "py-bridge"))]
fn staging_tag() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NONCE: AtomicU64 = AtomicU64::new(0);
    format!(
        "{}-{}",
        std::process::id(),
        NONCE.fetch_add(1, Ordering::Relaxed)
    )
}

/// Digest every regular file under `root`, keyed by its path relative
/// to `root`. `None` means "cannot be compared" — a missing, unreadable
/// or oddly-shaped tree is never assumed identical.
#[cfg(feature = "js-engine")]
fn file_digests(root: &Path) -> Option<BTreeMap<PathBuf, String>> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, String>) -> Option<()> {
        for entry in std::fs::read_dir(dir).ok()? {
            let entry = entry.ok()?;
            let path = entry.path();
            let file_type = entry.file_type().ok()?;
            if file_type.is_dir() {
                walk(root, &path, out)?;
            } else if file_type.is_file() {
                let bytes = std::fs::read(&path).ok()?;
                out.insert(
                    path.strip_prefix(root).ok()?.to_path_buf(),
                    format!("{:x}", Sha256::digest(&bytes)),
                );
            } else {
                return None; // symlinks and specials never compare clean
            }
        }
        Some(())
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out)?;
    Some(out)
}

/// Byte-level tree identity via per-file digests: two trees match only
/// when they hold exactly the same files with exactly the same bytes.
#[cfg(feature = "js-engine")]
fn dir_trees_identical(a: &Path, b: &Path) -> bool {
    match (file_digests(a), file_digests(b)) {
        (Some(left), Some(right)) => left == right,
        _ => false,
    }
}

/// The directory holding `marker` inside the verified snapshot: the root
/// itself, or the single top-level directory a vendor tarball lays down
/// (npm's `package/`, a wheel's tree). `None` is a refusal — no marker, or
/// an ambiguous layout.
#[cfg(any(feature = "js-engine", feature = "py-bridge"))]
fn package_root_with(verified: &BTreeMap<PathBuf, Vec<u8>>, marker: &str) -> Option<PathBuf> {
    if verified.contains_key(Path::new(marker)) {
        return Some(PathBuf::new());
    }
    let mut found: Option<PathBuf> = None;
    for path in verified.keys() {
        let mut components = path.components();
        let Some(top) = components.next() else {
            continue;
        };
        if components.next() != Some(std::path::Component::Normal(std::ffi::OsStr::new(marker)))
            || components.next().is_some()
        {
            continue;
        }
        let dir = PathBuf::from(top.as_os_str());
        if found.is_some() {
            return None; // ambiguous layout — refuse rather than guess
        }
        found = Some(dir);
    }
    found
}

/// The directory holding `package.json` inside the verified snapshot.
#[cfg(feature = "js-engine")]
fn package_root_of(verified: &BTreeMap<PathBuf, Vec<u8>>) -> Option<PathBuf> {
    package_root_with(verified, "package.json")
}

/// The engine-compatible entry of a vendored package, resolved inside
/// the verified snapshot (never the disk): an explicit ESM entry wins,
/// then `main` unless the package declares itself CommonJS, then the
/// conventional index spellings. A package with no ESM entry is a typed
/// refusal — the native runtime claims only what it can execute.
#[cfg(feature = "js-engine")]
fn esm_entry(
    verified: &BTreeMap<PathBuf, Vec<u8>>,
    root: &Path,
    reference: &str,
) -> Result<String, EvalError> {
    let manifest_path = root.join("package.json");
    let bytes = verified.get(&manifest_path).ok_or_else(|| {
        EvalError::custom(format!(
            "{reference}: the vendored package has no readable package.json"
        ))
    })?;
    let text = std::str::from_utf8(bytes)
        .map_err(|_| EvalError::custom(format!("{reference}: package.json is not UTF-8")))?;
    let manifest = zio_core::builtins::json::parse_str(text).map_err(|error| {
        EvalError::custom(format!(
            "{reference}: package.json is not valid JSON: {error}"
        ))
    })?;
    let field = |name: &str| {
        manifest
            .get(name)
            .and_then(|value| value.as_str())
            .map(|value| value.trim_start_matches("./").to_string())
    };
    if field("type").as_deref() == Some("commonjs") && field("module").is_none() {
        return Err(EvalError::custom(format!(
            "{reference}: the vendored package declares \"type\": \"commonjs\"; only an \
             ESM entry has a native runtime path — vendor a bundle with a \"module\" entry"
        )));
    }
    let mut candidates: Vec<String> = Vec::new();
    if let Some(entry) = field("module") {
        candidates.push(entry);
    }
    if let Some(entry) = field("main") {
        candidates.push(entry);
    }
    candidates.push("index.mjs".into());
    candidates.push("index.js".into());
    for candidate in candidates {
        if verified.contains_key(&root.join(&candidate)) {
            return Ok(candidate);
        }
    }
    Err(EvalError::custom(format!(
        "{reference}: the vendored package names no ESM entry (package.json has neither \
         \"module\" nor \"main\" pointing at a file, and no index.mjs/index.js exists)"
    )))
}

// ── Python package face (pure Python, launcher-granted) ────────────
//
// The same authority chain as the ESM face — declared dependency, lock
// pin, digest-named retained archive, ONE verified snapshot — with two
// differences that come from Python itself:
//
// * an import needs a directory, so the verified bytes are staged into a
//   private tree that lives exactly as long as the module record's
//   session and is removed when that session ends;
// * the export surface is declared inside the vendored archive
//   (`zio-py.json`), exactly where `package.json` declares the ESM entry,
//   so the pinned bytes decide the names — never `dir(module)` and never
//   ambient site-packages (`PyPolicy` spawns `-I -S`).
//
// Reproducibility for a trusted package, not a sandbox: the interpreter
// keeps the host's OS privileges, and no wheel/native support is implied —
// the archive is ingested by the same audited tar path as every other
// foreign artifact.

/// The launcher's Python grant: both paths, or no grant at all. Naming the
/// interpreter and the bridge is the whole authorization; nothing in a
/// manifest, a lock entry, or application data can add to it.
#[cfg_attr(not(feature = "py-bridge"), allow(dead_code))]
pub struct PyGrant {
    pub python: PathBuf,
    pub bridge: PathBuf,
}

/// The run's staged trees and the live package sessions that use them.
///
/// A `PyPackage` is `!Send` (its sidecar handle is an `Rc`), so the
/// ownership is per thread — a thread-local, not a global mutex: the run
/// that staged a tree is the thread that closes its sessions and removes
/// the tree.
#[cfg(feature = "py-bridge")]
#[derive(Default)]
struct RunStaging {
    roots: Vec<PathBuf>,
    sessions: Vec<Rc<zio_py::PyPackage>>,
}

#[cfg(feature = "py-bridge")]
thread_local! {
    static RUN_STAGING: std::cell::RefCell<RunStaging> =
        std::cell::RefCell::new(RunStaging::default());
}

/// End the run's Python faces, then remove the trees they used.
///
/// Order matters: the sidecar interpreters are closed *before* the staged
/// bytes go, so no live session is left pointing at a directory that is
/// being removed under it. The module record's natives may still be alive
/// on the language heap — the session they hold is closed, and the tree is
/// gone; the interpreter itself dies with the process.
#[cfg(feature = "py-bridge")]
pub fn cleanup_staging() {
    let (roots, sessions) = RUN_STAGING.with(|staging| {
        let mut staging = staging.borrow_mut();
        (
            std::mem::take(&mut staging.roots),
            std::mem::take(&mut staging.sessions),
        )
    });
    for session in sessions {
        let _ = session.close();
    }
    for root in roots {
        let _ = std::fs::remove_dir_all(root);
    }
}

/// What a vendored Python package declares: the module this face imports
/// and the exports it binds as function slots.
#[cfg(feature = "py-bridge")]
struct PyDeclaration {
    module: String,
    exports: Vec<String>,
}

/// A private staged tree that removes itself when the last handle drops.
/// The module record's natives hold one clone each, so the tree outlives
/// the sidecar session and disappears with the module environment.
#[cfg(feature = "py-bridge")]
struct StagedTree {
    root: PathBuf,
}

#[cfg(feature = "py-bridge")]
impl Drop for StagedTree {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Read the declaration out of the verified snapshot (never the disk).
#[cfg(feature = "py-bridge")]
fn declaration_of(
    verified: &BTreeMap<PathBuf, Vec<u8>>,
    root: &Path,
    reference: &str,
) -> Result<PyDeclaration, EvalError> {
    let path = root.join("zio-py.json");
    let bytes = verified.get(&path).ok_or_else(|| {
        EvalError::custom(format!(
            "{reference}: the vendored Python package carries no zio-py.json declaring its \
             module and exports"
        ))
    })?;
    let text = std::str::from_utf8(bytes)
        .map_err(|_| EvalError::custom(format!("{reference}: zio-py.json is not UTF-8")))?;
    let manifest = zio_core::builtins::json::parse_str(text).map_err(|error| {
        EvalError::custom(format!(
            "{reference}: zio-py.json is not valid JSON: {error}"
        ))
    })?;
    let module = manifest
        .get("module")
        .and_then(|value| value.as_str())
        .ok_or_else(|| {
            EvalError::custom(format!(
                "{reference}: zio-py.json needs a string \"module\""
            ))
        })?;
    let module = zio_py::module_name(module)
        .map_err(|error| EvalError::custom(format!("{reference}: {error}")))?;
    let declared = manifest
        .get("exports")
        .and_then(|value| value.as_array())
        .ok_or_else(|| {
            EvalError::custom(format!(
                "{reference}: zio-py.json needs an \"exports\" array of identifiers"
            ))
        })?;
    let mut exports: Vec<String> = Vec::with_capacity(declared.len());
    for value in declared {
        let name = value.as_str().ok_or_else(|| {
            EvalError::custom(format!(
                "{reference}: every \"exports\" entry must be a string"
            ))
        })?;
        let name = zio_py::export_name(name)
            .map_err(|error| EvalError::custom(format!("{reference}: {error}")))?;
        if !exports.contains(&name) {
            exports.push(name);
        }
    }
    if exports.is_empty() {
        return Err(EvalError::custom(format!(
            "{reference}: zio-py.json declares no exports, so the module would bind nothing"
        )));
    }
    Ok(PyDeclaration { module, exports })
}

/// Create one private staging directory. The mode is 0700 and is applied by
/// the `mkdir` syscall itself (not by a later `chmod`), so the directory is
/// never observable with a wider mode — not even for the instant between
/// creation and a permission fix.
#[cfg(feature = "py-bridge")]
fn create_private_dir(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().mode(0o700).create(path)
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir(path)
    }
}

/// Create every missing directory of `path` with the 0700 mode, so a
/// staged tree is private all the way down.
#[cfg(feature = "py-bridge")]
fn create_private_dir_all(path: &Path) -> std::io::Result<()> {
    if path.is_dir() {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        create_private_dir_all(parent)?;
    }
    match create_private_dir(path) {
        Ok(()) => Ok(()),
        // A concurrent creator won the race: the directory exists, which is
        // all this needs.
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists && path.is_dir() => Ok(()),
        Err(error) => Err(error),
    }
}

/// Write the verified snapshot (relative to `package_root`) into a private
/// staging directory the interpreter can import from. The directory is
/// created with `create_dir` — not `create_dir_all` — so an existing path
/// is a hard error: this never writes into a directory it did not create.
#[cfg(feature = "py-bridge")]
fn stage_package(
    verified: &BTreeMap<PathBuf, Vec<u8>>,
    package_root: &Path,
    pin: &ForeignPin,
) -> Result<StagedTree, EvalError> {
    let base = pkg_git::zio_home_dir().join("foreign").join("py");
    std::fs::create_dir_all(&base).map_err(|error| {
        EvalError::custom(format!(
            "cannot create the Python staging root {}: {error}",
            base.display()
        ))
    })?;
    let root = base.join(format!(".stage-{}-{}", pin.integrity, staging_tag()));
    create_private_dir(&root).map_err(|error| {
        EvalError::custom(format!(
            "cannot stage the vendored Python package at {}: {error}",
            root.display()
        ))
    })?;
    // The language heap holds the module record's natives for the life of
    // the run, and a thread-local heap is not dropped on every thread exit,
    // so the tree is also tracked per thread for an explicit, run-scoped
    // teardown ([`cleanup_staging`]). The guard below stays as the
    // best-effort path when the heap does drop.
    RUN_STAGING.with(|staging| staging.borrow_mut().roots.push(root.clone()));
    let staged = StagedTree { root: root.clone() };
    for (path, bytes) in verified {
        let relative = path.strip_prefix(package_root).map_err(|_| {
            EvalError::custom(format!(
                "the vendored archive entry {} is outside its package root",
                path.display()
            ))
        })?;
        if relative.as_os_str().is_empty() {
            continue;
        }
        let target = root.join(relative);
        if !target.starts_with(&root) {
            return Err(EvalError::custom(format!(
                "the vendored archive entry {} escapes the staging root",
                path.display()
            )));
        }
        if let Some(parent) = target.parent() {
            // The staged tree is private: every directory in it is created
            // with the same 0700 mode, so no other user can read the
            // verified bytes while the interpreter runs.
            create_private_dir_all(parent).map_err(|error| {
                EvalError::custom(format!("cannot stage {}: {error}", target.display()))
            })?;
        }
        std::fs::write(&target, bytes).map_err(|error| {
            EvalError::custom(format!("cannot stage {}: {error}", target.display()))
        })?;
    }
    Ok(staged)
}

/// Resolve one `#py"…"` require: the declared dependency, the lock pin,
/// the retained digest-named archive, one verified snapshot, one private
/// staging tree, one owned sidecar session, and the declared exports as
/// function slots. Nothing here fetches and nothing reads ambient Python.
#[cfg(feature = "py-bridge")]
fn load_package(
    query: &ForeignRequireQuery,
    pin: &ForeignPin,
    grant: &PyGrant,
) -> Result<Module, EvalError> {
    let reference = format!("#{}/{}", pin.ecosystem, pin.package);
    let verified = load_verified(pin, &reference)?;
    let package_root = package_root_with(&verified, "zio-py.json").ok_or_else(|| {
        EvalError::custom(format!(
            "require {reference}: the vendored archive for {}/{}/{} lays down no \
             zio-py.json",
            pin.ecosystem, pin.package, pin.version
        ))
    })?;
    let declaration = declaration_of(&verified, &package_root, &reference)?;
    let staged = Rc::new(stage_package(&verified, &package_root, pin)?);
    let policy = zio_py::PyPolicy::new(grant.python.clone(), grant.bridge.clone())
        .with_import_roots([staged.root.clone()]);
    let package = Rc::new(
        zio_py::PyPackage::start(policy, &declaration.module)
            .map_err(|error| EvalError::custom(format!("require {reference}: {error}")))?,
    );
    // The live session is registered so the run's teardown closes it
    // *before* the staged tree is removed — a session must never outlive
    // the directory it imports from.
    RUN_STAGING.with(|staging| staging.borrow_mut().sessions.push(Rc::clone(&package)));
    // One owned session per module: every export is a native over the same
    // PyPackage, so module-level state survives across exports, and the
    // staging tree stays alive through the last of them.
    let module_env = Gc::new(Env::new(Some(query.parent_env.clone())));
    let mut exports = Vec::with_capacity(declaration.exports.len());
    for export in declaration.exports {
        let package = Rc::clone(&package);
        let staging = Rc::clone(&staged);
        let native_name = export.clone();
        let name = export.clone();
        let native = zio_core::value::NativeFn::new(native_name, move |args, _| {
            // The tree the interpreter imports from outlives the session.
            let _keep_alive = &staging;
            package.call(&name, args.to_vec())
        });
        module_env.set_fn(export.clone(), Value::NativeFunction(Arc::new(native)));
        exports.push(export);
    }
    Ok(Module {
        name: zio_core::module::foreign_module_name(&pin.ecosystem, &pin.package),
        env: module_env,
        exports,
        source: None,
        doc: std::cell::RefCell::new(None),
    })
}

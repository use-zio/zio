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

#[cfg(feature = "js-engine")]
use sha2::{Digest, Sha256};
#[cfg(feature = "js-engine")]
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use zio_core::context::{EvalContext, ForeignRequireQuery};
use zio_core::env::Env;
use zio_core::error::EvalError;
use zio_core::gc::Gc;
use zio_core::module::{ForeignPin, Module, PackageGraph};
use zio_core::value::Value;

use crate::pkg;

/// Arm the foreign-module require loader over the package graph the run
/// assembled. Without a graph (a bare script, an app container) nothing
/// is armed and foreign requires refuse by name.
pub fn install(ctx: &Rc<EvalContext>, graph: &PackageGraph) {
    let pins: Vec<ForeignPin> = graph.foreign.clone();
    let project_root = graph.project_root.clone();
    let weak = Rc::downgrade(ctx);
    ctx.set_foreign_loader(Box::new(move |query: &ForeignRequireQuery| {
        foreign_require(&weak, &pins, project_root.as_deref(), query)
    }));
}

/// Resolve one foreign require: authority checks first, engine last.
fn foreign_require(
    ctx: &std::rc::Weak<EvalContext>,
    pins: &[ForeignPin],
    project_root: Option<&Path>,
    query: &ForeignRequireQuery,
) -> Result<Module, EvalError> {
    let reference = format!("#{}/{}", query.ecosystem, query.package);
    // Unsupported profile first: only vendored js ESM bundles have a
    // native runtime path. A lock entry under another ecosystem names a
    // different artifact kind and is refused as such, never conflated.
    if query.ecosystem != "js" {
        return Err(EvalError::custom(format!(
            "require {reference}: foreign ecosystem {ecosystem} has no native runtime \
             require path; only vendored js ESM bundles execute",
            ecosystem = query.ecosystem
        )));
    }
    let Some(pin) = pins
        .iter()
        .find(|pin| pin.ecosystem == query.ecosystem && pin.package == query.package)
    else {
        if let Some(other) = pins.iter().find(|pin| pin.package == query.package) {
            return Err(EvalError::custom(format!(
                "require {reference}: the lock pins {package} under foreign ecosystem \
                 {ecosystem}, which has no native runtime require path",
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
    let declared = pkg::declared_foreign(root)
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
    if !ctx.has_capability(zio_core::harness::Capability::JsEngine) {
        return Err(EvalError::capability_denied("JsEngine"));
    }
    load_vendored(&ctx, query, pin)
}

/// the locked digest, materialize the package tree from those verified
/// bytes only, and run the
/// ESM entry in its own realm. Nothing here ever fetches — a missing or
/// drifting artifact is a refusal, and restoring it is `zio pkg
/// install`'s audited job.
#[cfg(feature = "js-engine")]
fn load_vendored(
    ctx: &Rc<EvalContext>,
    query: &ForeignRequireQuery,
    pin: &ForeignPin,
) -> Result<Module, EvalError> {
    let reference = format!("#{}/{}", pin.ecosystem, pin.package);
    let retained =
        pkg::foreign_artifact_path(&pin.ecosystem, &pin.package, &pin.version, &pin.integrity);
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
    // ONE verified snapshot: package.json, the entry and every import
    // are served from this map — nothing the engine executes is ever
    // re-read from a path after verification.
    let verified = zio_core::archive_tar::read_tar_gz_map(
        std::io::Cursor::new(&bytes),
        &zio_core::archive_tar::TarLimits::default(),
        "foreign vendor materialization",
    )
    .map_err(|error| EvalError::custom(format!("require {reference}: {error}")))?;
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
    // `funcall` work), a plain value in the value slot.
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
fn foreign_cache_dir(pin: &ForeignPin) -> PathBuf {
    pkg::zio_home()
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
#[cfg(feature = "js-engine")]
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

/// The directory holding `package.json` inside the verified snapshot:
/// the root itself, or the single top-level directory an npm-style
/// tarball lays down. `None` is a refusal — no manifest, or an
/// ambiguous layout.
#[cfg(feature = "js-engine")]
fn package_root_of(verified: &BTreeMap<PathBuf, Vec<u8>>) -> Option<PathBuf> {
    if verified.contains_key(Path::new("package.json")) {
        return Some(PathBuf::new());
    }
    let mut found: Option<PathBuf> = None;
    for path in verified.keys() {
        let mut components = path.components();
        let Some(top) = components.next() else {
            continue;
        };
        if components.next()
            != Some(std::path::Component::Normal(std::ffi::OsStr::new(
                "package.json",
            )))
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

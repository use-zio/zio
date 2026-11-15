//! `zio pkg` — pack management: the distribution layer for capability
//! packs (WP-08, docs/design/packages.org).
//!
//! Project manifest (`zio.json`) declares deps; the resolver picks the
//! highest registry version satisfying each constraint; the lockfile
//! (`zio.lock`) records the chosen version and the archive's sha256 —
//! the content identity a reinstall must reproduce byte for byte.
//! Installing never grants anything: locked pack cache dirs become
//! ordinary module roots (the same `ModuleRoots` machinery as
//! `--lib-dir`), and pack code still runs under whatever capabilities
//! the launcher granted.
//!
//! Networking here is CLI-infrastructure — a dedicated agent with
//! redirects — deliberately separate from the language's zero-redirect
//! `host/http-request` capability surface. Local directory sources and
//! offline installs never touch the network at all.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt as _;

use serde_json::Value as Json;
use sha2::{Digest, Sha256};

const MANIFEST: &str = "zio.json";
const LOCK: &str = "zio.lock";
const REDIRECT_LIMIT: u32 = 5;

// ── Shared plumbing ─────────────────────────────────────────────

fn zio_home() -> PathBuf {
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

fn sha256_file(path: &Path) -> Result<String, String> {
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

fn read_json(path: &Path) -> Result<Json, String> {
    let text =
        fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    serde_json::from_str(&text).map_err(|e| format!("{} is not valid JSON: {e}", path.display()))
}

fn write_json(path: &Path, value: &Json) -> Result<(), String> {
    let text = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    fs::write(path, text + "\n").map_err(|e| format!("cannot write {}: {e}", path.display()))
}

fn json_str<'a>(value: &'a Json, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Json::as_str)
}

// ── Version constraints ─────────────────────────────────────────
// Three forms only (docs/design/packages.org): exact "X.Y.Z", caret
// "^X.Y" / "^X.Y.Z" (>= floor, same major), and the implicit "any" an
// unconstrained `pkg add NAME` produces. Anything else is rejected —
// the grammar is a contract, not a measure of parser tolerance.

type Version = (u64, u64, u64);

fn parse_version(text: &str) -> Result<Version, String> {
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

#[derive(Debug, Clone, PartialEq)]
enum Constraint {
    Exact(Version),
    Caret(Version),
    Any,
}

fn parse_constraint(text: &str) -> Result<Constraint, String> {
    if let Some(rest) = text.strip_prefix('^') {
        // "^X.Y" is the common shorthand: floor X.Y.0, same major.
        let parts: Vec<&str> = rest.split('.').collect();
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

fn read_manifest(project: &Path) -> Result<Json, String> {
    let path = project.join(MANIFEST);
    let value = read_json(&path)?;
    if value.get("schema").and_then(Json::as_u64) != Some(1) {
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

fn manifest_deps(project: &Path) -> Result<BTreeMap<String, String>, String> {
    let manifest = read_manifest(project)?;
    let mut deps = BTreeMap::new();
    match manifest.get("deps") {
        Some(Json::Object(map)) => {
            for (name, constraint) in map {
                let constraint = constraint
                    .as_str()
                    .ok_or_else(|| format!("{MANIFEST}: dep \"{name}\" is not a string"))?;
                deps.insert(name.clone(), constraint.to_string());
            }
        }
        Some(_) => return Err(format!("{MANIFEST}: \"deps\" must be an object")),
        None => {}
    }
    Ok(deps)
}

fn manifest_registry(project: &Path) -> Result<Option<String>, String> {
    let manifest = read_manifest(project)?;
    Ok(json_str(&manifest, "registry").map(str::to_string))
}

/// Locked packs: name → (version, sha256). An empty map with no file.
fn read_lock(project: &Path) -> Result<BTreeMap<String, (String, String)>, String> {
    let path = project.join(LOCK);
    if !path.exists() {
        return Ok(BTreeMap::new());
    }
    let value = read_json(&path)?;
    if value.get("schema").and_then(Json::as_u64) != Some(1) {
        return Err(format!("{}: unsupported schema (want 1)", path.display()));
    }
    let mut packs = BTreeMap::new();
    match value.get("packs") {
        Some(Json::Object(map)) => {
            for (name, entry) in map {
                let version = json_str(entry, "version")
                    .ok_or_else(|| format!("{LOCK}: pack \"{name}\" has no version"))?
                    .to_string();
                let sha256 = json_str(entry, "sha256")
                    .ok_or_else(|| format!("{LOCK}: pack \"{name}\" has no sha256"))?
                    .to_string();
                packs.insert(name.clone(), (version, sha256));
            }
        }
        Some(_) => return Err(format!("{LOCK}: \"packs\" must be an object")),
        None => {}
    }
    Ok(packs)
}

fn write_lock(project: &Path, packs: &BTreeMap<String, (String, String)>) -> Result<(), String> {
    let mut map = serde_json::Map::new();
    for (name, (version, sha256)) in packs {
        map.insert(
            name.clone(),
            serde_json::json!({ "version": version, "sha256": sha256 }),
        );
    }
    write_json(
        &project.join(LOCK),
        &serde_json::json!({ "schema": 1, "packs": Json::Object(map) }),
    )
}

fn set_manifest_dep(project: &Path, name: &str, constraint: &str) -> Result<(), String> {
    let path = project.join(MANIFEST);
    let mut manifest = read_json(&path)?;
    let object = manifest
        .as_object_mut()
        .ok_or_else(|| format!("{MANIFEST} is not a JSON object"))?;
    let deps = object
        .entry("deps")
        .or_insert_with(|| Json::Object(serde_json::Map::new()));
    deps.as_object_mut()
        .ok_or_else(|| format!("{MANIFEST}: \"deps\" must be an object"))?
        .insert(name.to_string(), Json::String(constraint.to_string()));
    write_json(&path, &manifest)
}

fn drop_manifest_dep(project: &Path, name: &str) -> Result<(), String> {
    let path = project.join(MANIFEST);
    let mut manifest = read_json(&path)?;
    if let Some(deps) = manifest.get_mut("deps").and_then(Json::as_object_mut) {
        deps.remove(name);
    }
    write_json(&path, &manifest)
}

// ── Module roots: locked packs become granted roots ─────────────

/// Cache roots for every pack the project lockfile pins, in name order.
/// Called from `language_roots`, so a corrupt lockfile fails the run
/// instead of silently dropping the roots — a lockfile that lies about
/// its packs is exactly the wrong answer this layer exists to prevent.
pub fn locked_pack_roots(project: &Path) -> Result<Vec<PathBuf>, String> {
    let lock_path = project.join(LOCK);
    if !lock_path.exists() {
        return Ok(Vec::new());
    }
    let packs = read_lock(project)?;
    Ok(packs
        .keys()
        .map(|name| packs_dir().join(name).join(&packs[name].0))
        .collect())
}

// ── Registry ────────────────────────────────────────────────────

enum RegistryLocation {
    /// A local directory: index at <dir>/packs.json, archives beside it.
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
            let candidate = first.join("registry/packs.json");
            if candidate.exists() {
                return Ok(RegistryLocation::File(candidate));
            }
        }
    }
    let checkout = PathBuf::from("registry/packs.json");
    if checkout.exists() {
        return Ok(RegistryLocation::File(checkout));
    }
    Err("no registry: set ZIO_REGISTRY, \"registry\" in zio.json, or install a tree with share/zio/registry".to_string())
}

fn load_registry(project: Option<&Path>) -> Result<(Json, RegistryLocation), String> {
    let location = resolve_registry(project)?;
    match &location {
        RegistryLocation::Url(url) => {
            let body = http_get(url)?;
            let value: Json = serde_json::from_slice(&body)
                .map_err(|e| format!("registry {url} is not valid JSON: {e}"))?;
            Ok((value, location))
        }
        RegistryLocation::File(path) => {
            if !path.exists() {
                return Err(format!("registry index not found: {}", path.display()));
            }
            let value = read_json(path)?;
            Ok((value, location))
        }
        RegistryLocation::Dir(dir) => {
            let index = dir.join("packs.json");
            if !index.exists() {
                return Err(format!("registry index not found: {}", index.display()));
            }
            let value = read_json(&index)?;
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
fn registry_source(value: &Json, location: &RegistryLocation) -> Result<Source, String> {
    if let Some(template) = json_str(value, "source") {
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

fn archive_of(entry: &Json, name: &str, version: &str) -> Result<ArchiveRef, String> {
    Ok(ArchiveRef {
        archive: json_str(entry, "archive")
            .ok_or_else(|| format!("pack {name} {version}: entry has no archive"))?
            .to_string(),
        sha256: json_str(entry, "sha256")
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

/// Pick the highest version satisfying the constraint and locate its
/// archive: per-target builds first (exact triple, then universal),
/// then a universal entry.
fn find_archive(
    registry: &Json,
    name: &str,
    constraint: &Constraint,
) -> Result<(String, ArchiveRef), String> {
    let pack = registry
        .get("packs")
        .and_then(|packs| packs.get(name))
        .ok_or_else(|| format!("registry has no pack \"{name}\""))?;
    let versions = pack
        .get("versions")
        .and_then(Json::as_object)
        .ok_or_else(|| format!("registry pack \"{name}\" has no versions"))?;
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
                "pack \"{name}\": no version satisfies the constraint (available: {})",
                all.into_iter().cloned().collect::<Vec<_>>().join(", ")
            ));
        }
    };
    let version = format_version(&chosen);
    let entry = &versions[&version];
    let target = current_target();
    let archive_ref = if let Some(targets) = entry.get("targets").and_then(Json::as_object) {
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

fn find_locked_archive(
    registry: &Json,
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
    let picked = if let Some(targets) = entry.get("targets").and_then(Json::as_object) {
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

fn fetch_archive(source: &Source, archive: &str, expected_sha: &str) -> Result<PathBuf, String> {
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
            Ok(path)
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
            let staging = std::env::temp_dir().join(format!("zio-pkg-{archive}"));
            fs::write(&staging, &body).map_err(|e| e.to_string())?;
            Ok(staging)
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

// ── Unpack ──────────────────────────────────────────────────────

/// Unpack a pack archive into `<cache>/<name>/<version>/`.
///
/// Every entry is checked before extraction: no absolute paths, no `..`
/// components, no symlinks, and the only legal top-level entries are
/// `PACK.json`, the pack's own directory and `bin/`. The laid-down
/// PACK.json must agree with the request. The staging directory is
/// renamed into place only after all of that passes.
fn unpack(archive_path: &Path, name: &str, version: &str) -> Result<PathBuf, String> {
    let final_dir = packs_dir().join(name).join(version);
    if final_dir.join("PACK.json").exists() {
        // Already cached: the checksum gate ran at first install, and
        // the lockfile pins the identity — reuse without re-extracting.
        return Ok(final_dir);
    }
    let staging = final_dir.with_file_name(format!("{version}.tmp-{}", std::process::id()));
    let _ = fs::remove_dir_all(&staging);
    fs::create_dir_all(&staging).map_err(|e| e.to_string())?;

    let result = (|| {
        let gz = flate2::read::GzDecoder::new(File::open(archive_path).map_err(|e| e.to_string())?);
        let mut archive = tar::Archive::new(gz);
        for entry in archive
            .entries()
            .map_err(|e| format!("archive unreadable: {e}"))?
        {
            let mut entry = entry.map_err(|e| format!("archive entry unreadable: {e}"))?;
            let path = entry.path().map_err(|e| e.to_string())?.to_path_buf();
            if path.is_absolute()
                || path
                    .components()
                    .any(|c| c == std::path::Component::ParentDir)
            {
                return Err(format!("archive entry {path:?} escapes the pack directory"));
            }
            match entry.header().entry_type() {
                tar::EntryType::Symlink | tar::EntryType::Link => {
                    return Err(format!(
                        "archive entry {path:?} is a link; packs contain plain files only"
                    ));
                }
                tar::EntryType::Directory | tar::EntryType::Regular => {}
                other => {
                    return Err(format!(
                        "archive entry {path:?} has unsupported type {other:?}"
                    ));
                }
            }
            let legal =
                path == Path::new("PACK.json") || path.starts_with(name) || path.starts_with("bin");
            if !legal {
                return Err(format!(
                    "archive entry {path:?} is outside PACK.json / {name}/ / bin/"
                ));
            }
            let target = staging.join(&path);
            if entry.header().entry_type() == tar::EntryType::Directory {
                fs::create_dir_all(&target).map_err(|e| e.to_string())?;
                continue;
            }
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes).map_err(|e| e.to_string())?;
            fs::write(&target, bytes).map_err(|e| e.to_string())?;
            // Preserve the archive's mode bits: a binary pack's launcher
            // entry is only a launcher if it stays executable.
            #[cfg(unix)]
            if entry.header().entry_type() == tar::EntryType::Regular {
                let mode = entry.header().mode().unwrap_or(0o644) & 0o7777;
                let _ = fs::set_permissions(&target, fs::Permissions::from_mode(mode));
            }
        }

        let pack_json = staging.join("PACK.json");
        if !pack_json.exists() {
            return Err(format!(
                "archive has no PACK.json (expected for {name} {version})"
            ));
        }
        let pack = read_json(&pack_json)?;
        let declared_name = json_str(&pack, "name").unwrap_or("");
        let declared_version = json_str(&pack, "version").unwrap_or("");
        if declared_name != name || declared_version != version {
            return Err(format!(
                "PACK.json declares {declared_name} {declared_version}, requested {name} {version}"
            ));
        }
        Ok(())
    })();
    if let Err(error) = result {
        let _ = fs::remove_dir_all(&staging);
        return Err(error);
    }

    fs::rename(&staging, &final_dir).map_err(|e| {
        let _ = fs::remove_dir_all(&staging);
        format!("cannot finalize cache {}: {e}", final_dir.display())
    })?;
    Ok(final_dir)
}

// ── Core operations ─────────────────────────────────────────────

fn resolve_and_install(
    project: &Path,
    name: &str,
    constraint_text: &str,
    offline: bool,
) -> Result<(String, String), String> {
    let constraint = parse_constraint(constraint_text)?;
    let (registry, location) = load_registry(Some(project))?;
    let (version, archive_ref) = find_archive(&registry, name, &constraint)?;
    let cache = packs_dir().join(name).join(&version);
    if cache.join("PACK.json").exists() {
        // Cache hit: the checksum gate ran at first install.
        return Ok((version, archive_ref.sha256));
    }
    if offline {
        return Err(format!(
            "pack {name} {version} is not in the cache and --offline forbids downloads"
        ));
    }
    let source = registry_source(&registry, &location)?;
    let archive_path = fetch_archive(&source, &archive_ref.archive, &archive_ref.sha256)?;
    let staged = archive_path.parent() == Some(&*std::env::temp_dir());
    unpack(&archive_path, name, &version)?;
    if staged {
        let _ = fs::remove_file(&archive_path);
    }
    Ok((version, archive_ref.sha256))
}

fn cmd_init(args: &[String]) -> Result<(), String> {
    let name = match args
        .iter()
        .position(|a| a == "--name")
        .and_then(|i| args.get(i + 1))
    {
        Some(named) => named.clone(),
        None => std::env::current_dir()
            .ok()
            .and_then(|dir| dir.file_name().map(|n| n.to_string_lossy().to_string()))
            .unwrap_or_else(|| "project".to_string()),
    };
    let project = std::env::current_dir().map_err(|e| e.to_string())?;
    let path = project.join(MANIFEST);
    if path.exists() {
        return Err(format!("{} already exists", path.display()));
    }
    write_json(
        &path,
        &serde_json::json!({
            "schema": 1,
            "name": name,
            "deps": {},
        }),
    )?;
    println!(
        "wrote {} — add packs with `zio pkg add <name>[@constraint]`",
        path.display()
    );
    Ok(())
}

fn cmd_add(args: &[String]) -> Result<(), String> {
    let offline = args.iter().any(|a| a == "--offline");
    let target = args
        .iter()
        .find(|a| !a.starts_with("--"))
        .ok_or_else(|| "usage: zio pkg add <name>[@constraint] [--offline]".to_string())?;
    let (name, constraint) = match target.split_once('@') {
        Some((name, constraint)) => (name.to_string(), constraint.to_string()),
        None => (target.clone(), String::new()),
    };
    if constraint.is_empty() {
        // Unconstrained add: highest available version, recorded in the
        // lockfile as the exact one chosen.
        let project = std::env::current_dir().map_err(|e| e.to_string())?;
        require_manifest(&project)?;
        let mut packs = read_lock(&project)?;
        let (registry, location) = load_registry(Some(&project))?;
        let (version, archive_ref) = find_archive(&registry, &name, &Constraint::Any)?;
        if !packs_dir()
            .join(&name)
            .join(&version)
            .join("PACK.json")
            .exists()
        {
            if offline {
                return Err(format!(
                    "pack {name} {version} is not in the cache and --offline forbids downloads"
                ));
            }
            let source = registry_source(&registry, &location)?;
            let archive_path = fetch_archive(&source, &archive_ref.archive, &archive_ref.sha256)?;
            let staged = archive_path.parent() == Some(&*std::env::temp_dir());
            unpack(&archive_path, &name, &version)?;
            if staged {
                let _ = fs::remove_file(&archive_path);
            }
        }
        packs.insert(name.clone(), (version.clone(), archive_ref.sha256.clone()));
        set_manifest_dep(&project, &name, &version)?;
        write_lock(&project, &packs)?;
        println!("added {} {} (sha256 {})", name, version, archive_ref.sha256);
        return Ok(());
    }
    parse_constraint(&constraint)?; // reject early, before touching files
    let project = std::env::current_dir().map_err(|e| e.to_string())?;
    require_manifest(&project)?;
    let mut packs = read_lock(&project)?;
    let (version, sha256) = resolve_and_install(&project, &name, &constraint, offline)?;
    packs.insert(name.clone(), (version.clone(), sha256.clone()));
    set_manifest_dep(&project, &name, &constraint)?;
    write_lock(&project, &packs)?;
    println!("added {name} {version} (sha256 {sha256})");
    Ok(())
}

fn cmd_remove(args: &[String]) -> Result<(), String> {
    let name = args
        .iter()
        .find(|a| !a.starts_with("--"))
        .ok_or_else(|| "usage: zio pkg remove <name>".to_string())?;
    let project = std::env::current_dir().map_err(|e| e.to_string())?;
    let mut packs = read_lock(&project)?;
    if packs.remove(name).is_none() {
        return Err(format!(
            "pack \"{name}\" is not in {}",
            project.join(LOCK).display()
        ));
    }
    drop_manifest_dep(&project, name)?;
    write_lock(&project, &packs)?;
    println!("removed {name} (cache kept: packs are content-addressed, no GC)");
    Ok(())
}

fn cmd_update(args: &[String]) -> Result<(), String> {
    let offline = args.iter().any(|a| a == "--offline");
    let project = std::env::current_dir().map_err(|e| e.to_string())?;
    require_manifest(&project)?;
    let deps = manifest_deps(&project)?;
    let mut packs = BTreeMap::new();
    for (name, constraint) in &deps {
        let (version, sha256) = resolve_and_install(&project, name, constraint, offline)?;
        println!("{name} -> {version}");
        packs.insert(name.clone(), (version, sha256));
    }
    write_lock(&project, &packs)?;
    Ok(())
}

fn cmd_install(args: &[String]) -> Result<(), String> {
    let offline = args.iter().any(|a| a == "--offline");
    let frozen = args.iter().any(|a| a == "--frozen");
    let project = std::env::current_dir().map_err(|e| e.to_string())?;
    require_manifest(&project)?;
    let existing_lock = read_lock(&project)?;
    let packs = if existing_lock.is_empty() && !frozen {
        // No lockfile yet: resolve everything, then record it — this is
        // how a fresh checkout becomes reproducible.
        let deps = manifest_deps(&project)?;
        let mut resolved = BTreeMap::new();
        for (name, constraint) in &deps {
            let (version, sha256) = resolve_and_install(&project, name, constraint, offline)?;
            resolved.insert(name.clone(), (version, sha256));
        }
        write_lock(&project, &resolved)?;
        resolved
    } else {
        if frozen && existing_lock.is_empty() {
            return Err(format!("--frozen with no {LOCK}: nothing to install"));
        }
        existing_lock
    };
    if packs.is_empty() {
        println!("nothing to install");
        return Ok(());
    }
    for (name, (version, sha256)) in &packs {
        let cache = packs_dir().join(name).join(version);
        if cache.join("PACK.json").exists() {
            println!("{name} {version}: cached");
            continue;
        }
        if offline {
            return Err(format!(
                "pack {name} {version} is not in the cache and --offline forbids downloads"
            ));
        }
        // Reinstall path: fetch by the LOCKED sha, not the registry's —
        // the lockfile is the identity a reproducible install must hit.
        let (registry, location) = load_registry(Some(&project))?;
        let entry = find_locked_archive(&registry, name, version, sha256)?;
        let source = registry_source(&registry, &location)?;
        let archive_path = fetch_archive(&source, &entry.archive, sha256)?;
        let staged = archive_path.parent() == Some(&*std::env::temp_dir());
        unpack(&archive_path, name, version)?;
        if staged {
            let _ = fs::remove_file(&archive_path);
        }
        println!("{name} {version}: installed");
    }
    Ok(())
}

fn cmd_list() -> Result<(), String> {
    let project = std::env::current_dir().map_err(|e| e.to_string())?;
    // A directory without a manifest is an empty project, not an error:
    // `list` reports facts, and "nothing" is a fact.
    let deps = if project.join(MANIFEST).exists() {
        manifest_deps(&project)?
    } else {
        BTreeMap::new()
    };
    let lock = read_lock(&project)?;
    println!(
        "{:<16} {:<10} {:<10} {}",
        "pack", "constraint", "locked", "cache"
    );
    for (name, constraint) in &deps {
        let locked = lock
            .get(name)
            .map(|(version, _)| version.clone())
            .unwrap_or_else(|| "-".to_string());
        let cached = lock.get(name).map(|(version, _)| {
            if packs_dir()
                .join(name)
                .join(version)
                .join("PACK.json")
                .exists()
            {
                "yes".to_string()
            } else {
                "no".to_string()
            }
        });
        println!(
            "{:<16} {:<10} {:<10} {}",
            name,
            constraint,
            locked,
            cached.unwrap_or_else(|| "-".to_string())
        );
    }
    for (name, (version, _)) in &lock {
        if !deps.contains_key(name) {
            let cached = packs_dir()
                .join(name)
                .join(version)
                .join("PACK.json")
                .exists();
            println!(
                "{:<16} {:<10} {:<10} {}",
                name,
                "(orphan)",
                version,
                if cached { "yes" } else { "no" }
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

    let pack_json = read_json(&dir.join("PACK.json"))?;
    let name = json_str(&pack_json, "name")
        .ok_or_else(|| "PACK.json has no name".to_string())?
        .to_string();
    let version = json_str(&pack_json, "version")
        .ok_or_else(|| "PACK.json has no version".to_string())?
        .to_string();
    parse_version(&version)?;

    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let gz = flate2::write::GzEncoder::new(
        File::create(&out_path).map_err(|e| e.to_string())?,
        flate2::Compression::default(),
    );
    let mut builder = tar::Builder::new(gz);
    // Deterministic layout: PACK.json first, then the tree in sorted
    // order — the same input always produces the same archive bytes.
    append_into(&mut builder, &dir, Path::new("PACK.json"))?;
    let mut entries: Vec<PathBuf> = Vec::new();
    collect_tree(&dir, &dir, &mut entries)?;
    entries.sort();
    for rel in entries {
        append_into(&mut builder, &dir, &rel)?;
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

fn append_into(
    builder: &mut tar::Builder<flate2::write::GzEncoder<File>>,
    base: &Path,
    rel: &Path,
) -> Result<(), String> {
    let full = base.join(rel);
    let metadata = fs::metadata(&full).map_err(|e| e.to_string())?;
    if metadata.is_dir() {
        builder.append_dir(rel, &full).map_err(|e| e.to_string())?;
    } else {
        builder
            .append_path_with_name(&full, rel)
            .map_err(|e| e.to_string())?;
    }
    Ok(())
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
       zio pkg add <name>[@constraint] [--offline]\n\
       zio pkg remove <name>\n\
       zio pkg update [--offline]\n\
       zio pkg install [--offline] [--frozen]\n\
       zio pkg list\n\
       zio pkg pack <dir> -o <archive.tar.gz>";

pub fn run(args: &[String]) -> Result<(), String> {
    let (command, rest) = match args.split_first() {
        Some((command, rest)) => (command.as_str(), rest),
        None => {
            println!("{PKG_USAGE}");
            return Ok(());
        }
    };
    match command {
        "init" => cmd_init(rest),
        "add" => cmd_add(rest),
        "remove" => cmd_remove(rest),
        "update" => cmd_update(rest),
        "install" => cmd_install(rest),
        "list" => cmd_list(),
        "pack" => cmd_pack(rest),
        other => {
            eprintln!("{PKG_USAGE}");
            Err(format!("unknown pkg command: {other}"))
        }
    }
}

/// `zio mcp` — launch the MCP execution service from the locked pack.
/// stdio passes straight through: this command is a launcher, not a
/// proxy, and its exit code is the service's.
pub fn run_mcp(args: &[String]) -> Result<(), String> {
    let project = std::env::current_dir().map_err(|e| e.to_string())?;
    let lock = read_lock(&project)?;
    let (version, _) = lock
        .get("mcp")
        .ok_or_else(|| "no mcp pack in zio.lock — install it with `zio pkg add mcp`".to_string())?;
    let bin = packs_dir().join("mcp").join(version).join("bin/zio-mcp");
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

//! Minimal read-only runtime loader for `.zioge` containers (TASK-24).
//!
//! All packaging, manifest emission, legacy conversion, hook/external
//! orchestration, and deployment bindings live in the standalone `zio-zioge`
//! toolchain crate (`langs/zioge`). `zio-core` retains only this thin
//! read-only opener so `bundle`, `experiment`, and `harness::Session::run_image`
//! can validate and restore a `.zioge` snapshot graph without carrying the
//! orchestration layer.

use crate::archive::{ArchiveLimits, ArchiveReader};
use crate::error::EvalError;
use crate::reader;
use crate::sexp::Sexp;

use super::{ImageLimits, wire};

const MANIFEST_NAME: &str = "manifest.zio";

/// Minimal runtime compatibility rule (ADR-045): same major and minor are
/// compatible; non-semver strings require exact match.
pub fn runtime_compatible(image_runtime: &str) -> bool {
    let current = env!("CARGO_PKG_VERSION");
    if image_runtime == current {
        return true;
    }
    let prefix = |version: &str| -> Option<(u32, u32)> {
        let mut parts = version.split('.');
        let major = parts.next()?.parse::<u32>().ok()?;
        let minor = parts.next()?.parse::<u32>().ok()?;
        let _patch = parts.next()?;
        Some((major, minor))
    };
    matches!((prefix(image_runtime), prefix(current)), (Some(a), Some(b)) if a == b)
}

struct MinimalManifest {
    runtime: String,
    target: Option<String>,
    features: Vec<String>,
    snapshot_path: String,
    snapshot_sha: String,
    contents: Vec<(String, u64, String)>,
}

fn current_target_triple() -> String {
    let arch = std::env::consts::ARCH;
    match std::env::consts::OS {
        "macos" => format!("{arch}-apple-darwin"),
        "linux" => format!("{arch}-unknown-linux-gnu"),
        other => format!("{arch}-unknown-{other}"),
    }
}

static HOST_RUNNER_FEATURES: std::sync::OnceLock<Vec<&'static str>> =
    std::sync::OnceLock::new();

/// Register the full host runner feature list (e.g. `host-platform`,
/// `js-engine`, `py-bridge`) so the minimal runtime `.zioge` opener checks
/// against the host's real capabilities instead of only `zio-core` defaults.
pub fn register_runner_features(features: Vec<&'static str>) {
    let _ = HOST_RUNNER_FEATURES.set(features);
}

fn default_runner_features() -> Vec<&'static str> {
    let mut features = vec!["core", "archive"];
    if cfg!(all(feature = "jit", target_arch = "x86_64", unix)) {
        features.push("jit");
    }
    #[cfg(feature = "json")]
    features.push("json");
    features
}

fn current_runner_features() -> Vec<&'static str> {
    HOST_RUNNER_FEATURES
        .get()
        .cloned()
        .unwrap_or_else(default_runner_features)
}

fn check_runner_target(
    target: Option<&str>,
    runner_target: &str,
    what: &str,
) -> Result<(), EvalError> {
    match target {
        Some(required) if required != runner_target => Err(EvalError::invalid_form(format!(
            "{what}: target mismatch: image requires {required:?}, this runner is {runner_target:?}"
        ))),
        _ => Ok(()),
    }
}

fn check_runner_features(
    required: &[String],
    runner_features: &[&str],
    what: &str,
) -> Result<(), EvalError> {
    for feature in required {
        if !runner_features.contains(&feature.as_str()) {
            return Err(EvalError::invalid_form(format!(
                "{what}: missing runner feature: image requires {feature:?}, this runner has [{}]",
                runner_features.join(", ")
            )));
        }
    }
    Ok(())
}

/// Extract the minimal fields needed to verify and load a `.zioge` snapshot.
fn parse_minimal_manifest(
    text: &str,
    what: &str,
) -> Result<MinimalManifest, EvalError> {
    let forms = reader::read_program(text)
        .map_err(|e| EvalError::invalid_form(format!("{what}: malformed manifest: {e}")))?;
    if forms.len() != 1 {
        return Err(EvalError::invalid_form(format!(
            "{what}: manifest must be a single list form"
        )));
    }
    let pairs: Vec<(&Sexp, &Sexp)> = match &forms[0] {
        Sexp::Map(entries, _) => entries.iter().map(|(k, v)| (k, v)).collect(),
        Sexp::List(items, _) if items.len() % 2 == 0 => (0..items.len())
            .step_by(2)
            .map(|i| (&items[i], &items[i + 1]))
            .collect(),
        _ => {
            return Err(EvalError::invalid_form(format!(
                "{what}: manifest must be a map or key/value list"
            )));
        }
    };
    let mut runtime: Option<String> = None;
    let mut target: Option<String> = None;
    let mut features: Vec<String> = Vec::new();
    let mut snapshot_path: Option<String> = None;
    let mut snapshot_sha: Option<String> = None;
    let mut contents: Vec<(String, u64, String)> = Vec::new();

    for pair in pairs {
        let Sexp::Keyword(key, _) = pair.0 else {
            return Err(EvalError::invalid_form(format!(
                "{what}: manifest keys must be keywords"
            )));
        };
        match key.as_str() {
            "runtime" => {
                if let Sexp::String(s, _) = pair.1 {
                    runtime = Some(s.clone());
                }
            }
            "target" => match pair.1 {
                Sexp::String(s, _) => target = Some(s.clone()),
                _ => {
                    return Err(EvalError::invalid_form(format!(
                        "{what}: :target must be a string"
                    )));
                }
            },
            "features" => match pair.1 {
                Sexp::Vector(items, _) => {
                    for item in items {
                        if let Sexp::String(s, _) = item {
                            features.push(s.clone());
                        } else {
                            return Err(EvalError::invalid_form(format!(
                                "{what}: :features entries must be strings"
                            )));
                        }
                    }
                }
                _ => {
                    return Err(EvalError::invalid_form(format!(
                        "{what}: :features must be a vector"
                    )));
                }
            },
            "snapshot" => {
                if let Sexp::Map(entries, _) = pair.1 {
                    for (k, v) in entries {
                        if let Sexp::Keyword(mk, _) = k {
                            match (mk.as_str(), v) {
                                ("path", Sexp::String(s, _)) => snapshot_path = Some(s.clone()),
                                ("sha256", Sexp::String(s, _)) => snapshot_sha = Some(s.clone()),
                                _ => {}
                            }
                        }
                    }
                }
            }
            "contents" => {
                if let Sexp::Vector(entries, _) = pair.1 {
                    for entry in entries {
                        if let Sexp::Map(fields, _) = entry {
                            let mut path = None;
                            let mut size = None;
                            let mut sha = None;
                            for (k, v) in fields {
                                if let Sexp::Keyword(mk, _) = k {
                                    match (mk.as_str(), v) {
                                        ("path", Sexp::String(s, _)) => path = Some(s.clone()),
                                        ("size", Sexp::Integer(n, _)) if *n >= 0 => {
                                            size = Some(*n as u64)
                                        }
                                        ("sha256", Sexp::String(s, _)) => sha = Some(s.clone()),
                                        _ => {}
                                    }
                                }
                            }
                            if let (Some(p), Some(sz), Some(h)) = (path, size, sha) {
                                contents.push((p, sz, h));
                            } else {
                                return Err(EvalError::invalid_form(format!(
                                    "{what}: malformed :contents entry"
                                )));
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    let runtime =
        runtime.ok_or_else(|| EvalError::invalid_form(format!("{what}: missing :runtime")))?;
    let snapshot_path = snapshot_path
        .ok_or_else(|| EvalError::invalid_form(format!("{what}: missing :snapshot :path")))?;
    let snapshot_sha = snapshot_sha
        .ok_or_else(|| EvalError::invalid_form(format!("{what}: missing :snapshot :sha256")))?;
    Ok(MinimalManifest {
        runtime,
        target,
        features,
        snapshot_path,
        snapshot_sha,
        contents,
    })
}

/// Open and verify a `.zioge` container at runtime, returning its validated
/// logical snapshot graph (`wire::Image`).
pub fn open_zioge_graph(
    bytes: Vec<u8>,
    limits: &ImageLimits,
    what: &str,
) -> Result<wire::Image, EvalError> {
    let runner_features = current_runner_features();
    open_zioge_graph_with_features(bytes, limits, what, &runner_features)
}

/// Open and verify a `.zioge` container against an explicit runner feature set.
pub fn open_zioge_graph_with_features(
    bytes: Vec<u8>,
    limits: &ImageLimits,
    what: &str,
    runner_features: &[&str],
) -> Result<wire::Image, EvalError> {
    let mut reader = ArchiveReader::open_with_limits(
        bytes,
        ArchiveLimits {
            max_entry_bytes: limits.max_bytes as u64,
            ..ArchiveLimits::default()
        },
        what,
    )?;
    let manifest_bytes = reader.read(MANIFEST_NAME, what)?;
    let manifest_text = String::from_utf8(manifest_bytes)
        .map_err(|_| EvalError::invalid_form(format!("{what}: manifest is not valid UTF-8")))?;
    let MinimalManifest {
        runtime,
        target,
        features,
        snapshot_path,
        snapshot_sha,
        contents,
    } = parse_minimal_manifest(&manifest_text, what)?;
    if !runtime_compatible(&runtime) {
        return Err(EvalError::invalid_form(format!(
            "{what}: runtime compatibility mismatch: image requires {runtime}, this is {}",
            env!("CARGO_PKG_VERSION")
        )));
    }
    check_runner_target(target.as_deref(), &current_target_triple(), what)?;
    check_runner_features(&features, runner_features, what)?;
    let mut found_snapshot = false;
    for (path, size, sha256) in &contents {
        let entry_bytes = reader.read(path, what)?;
        if entry_bytes.len() as u64 != *size {
            return Err(EvalError::invalid_form(format!(
                "{what}: entry {path:?} size {} does not match manifest {size}",
                entry_bytes.len()
            )));
        }
        let digest = crate::archive::sha256_hex(&entry_bytes);
        if digest != *sha256 {
            return Err(EvalError::invalid_form(format!(
                "{what}: entry {path:?} digest mismatch (manifest {sha256}, actual {digest})"
            )));
        }
        if path == &snapshot_path {
            if *sha256 != snapshot_sha {
                return Err(EvalError::invalid_form(format!(
                    "{what}: snapshot digest disagrees between :snapshot and :contents"
                )));
            }
            found_snapshot = true;
        }
    }
    if !found_snapshot {
        return Err(EvalError::invalid_form(format!(
            "{what}: manifest contents do not list the snapshot {snapshot_path:?}"
        )));
    }
    let snapshot_bytes = reader.read(&snapshot_path, what)?;
    let graph: wire::Image = serde_json::from_slice(&snapshot_bytes)
        .map_err(|error| EvalError::invalid_form(format!("{what}: malformed snapshot: {error}")))?;
    graph.validate(limits)?;
    if graph.header.runtime != runtime {
        return Err(EvalError::invalid_form(format!(
            "{what}: graph runtime {:?} disagrees with manifest {:?}",
            graph.header.runtime, runtime
        )));
    }
    Ok(graph)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_runner_features_accepts_host_features_and_rejects_missing() {
        let host = ["core", "archive", "host-platform", "js-engine"];
        assert!(check_runner_features(
            &["core".into(), "host-platform".into()],
            &host,
            "test"
        )
        .is_ok());
        let err = check_runner_features(&["py-bridge".into()], &host, "test").unwrap_err();
        assert!(err.to_string().contains("missing runner feature"));
    }

    #[test]
    fn check_runner_target_enforces_exact_match() {
        let cur = current_target_triple();
        assert!(check_runner_target(None, &cur, "test").is_ok());
        assert!(check_runner_target(Some(&cur), &cur, "test").is_ok());
        let err = check_runner_target(Some("riscv32imc-unknown-none"), &cur, "test").unwrap_err();
        assert!(err.to_string().contains("target mismatch"));
    }
}

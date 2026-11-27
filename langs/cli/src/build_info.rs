//! Build provenance: which version this binary is, where its bytes came
//! from, and when they were produced. The release pipeline exports the
//! ZIO_BUILD_* variables while compiling; a local build without them
//! reports `dev` for those fields — a placeholder that claims nothing,
//! so `zio version` never states provenance it does not have.
//!
//! The stamp shape lives in `zio_core::build` so the CLI, the bundle
//! payloads and the WASM engine cannot drift apart. This module adds the
//! one thing the core cannot do: fill a compile-time gap from the working
//! tree at the moment an artifact is assembled.

use std::path::Path;
use std::process::Command;

use zio_core::build::epoch_to_iso8601;
pub use zio_core::build::{BuildInfo, UNKNOWN};

/// Provenance of this binary.
///
/// The compile-time stamp is authoritative when the pipeline injected
/// one. A local build has none, so the fields it cannot know keep the
/// `dev` placeholder.
pub fn current() -> BuildInfo {
    BuildInfo::compiled()
}

/// Fill the gaps in a compile-time stamp from the working tree.
///
/// A pipeline stamp is never overwritten: the pipeline knows the exact
/// commit that produced the artifact, while the working tree may have
/// moved on. Only fields the pipeline left at `dev` are filled here, and
/// only from facts this process can observe:
///
/// * `commit` — `git rev-parse HEAD`
/// * `ref` — the current branch, or the tag at HEAD
/// * `build_time` — `SOURCE_DATE_EPOCH` first (the reproducible-build
///   convention), then the commit's own timestamp, then the wall clock
///
/// The wall clock is the last resort: it is the only source that moves
/// between two builds of the same tree, so a caller that needs a stable
/// artifact supplies `SOURCE_DATE_EPOCH` instead.
pub fn resolve_from_worktree(info: BuildInfo, root: &Path) -> BuildInfo {
    let epoch = std::env::var("SOURCE_DATE_EPOCH")
        .ok()
        .and_then(|value| value.trim().parse::<i64>().ok());
    resolve_from_worktree_with_epoch(info, root, epoch)
}

/// The same resolution, with the reproducible-build epoch passed in
/// rather than read from the environment.
///
/// Taking the epoch as data keeps the resolution testable without
/// mutating process-wide state, and keeps the environment read in one
/// place.
fn resolve_from_worktree_with_epoch(
    mut info: BuildInfo,
    root: &Path,
    source_date_epoch: Option<i64>,
) -> BuildInfo {
    if !info.has_commit() {
        if let Some(commit) = git(root, &["rev-parse", "HEAD"]) {
            if zio_core::build::is_commit_hash(&commit) {
                info.commit = commit;
            }
        }
    }
    if !info.has_ref() {
        if let Some(branch) = git(root, &["branch", "--show-current"]) {
            if !branch.is_empty() {
                info.git_ref = branch;
            }
        } else if let Some(tag) = git(root, &["tag", "--points-at", "HEAD"]) {
            if !tag.is_empty() {
                info.git_ref = tag.lines().next().unwrap_or(UNKNOWN).to_string();
            }
        }
    }
    if !info.has_build_time() {
        if let Some(seconds) = source_date_epoch {
            if let Some(stamp) = epoch_to_iso8601(seconds) {
                info.build_time = stamp;
            }
        }
        if !info.has_build_time() {
            // The commit's own timestamp, as a Unix epoch: `%cI` would
            // print the committer's local offset, and a build time that
            // changes with the builder's timezone is not a timestamp.
            if let Some(seconds) = git(root, &["log", "-1", "--format=%ct"])
                .and_then(|value| value.trim().parse::<i64>().ok())
            {
                if let Some(stamp) = epoch_to_iso8601(seconds) {
                    info.build_time = stamp;
                }
            }
        }
        if !info.has_build_time() {
            if let Ok(seconds) = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|value| value.as_secs() as i64)
            {
                if let Some(stamp) = epoch_to_iso8601(seconds) {
                    info.build_time = stamp;
                }
            }
        }
    }
    info
}

/// The repository root to read provenance from: the nearest ancestor of
/// the working directory that holds a `.git` entry. When no such
/// ancestor exists the current directory is used — git then simply
/// cannot answer, and the stamp keeps its placeholders.
pub fn repo_root() -> std::path::PathBuf {
    let start = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    start
        .ancestors()
        .find(|path| path.join(".git").exists())
        .map(|path| path.to_path_buf())
        .unwrap_or(start)
}

/// Run git in `root` and return trimmed stdout, or `None` when git is
/// unavailable or the command fails.
fn git(root: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    let trimmed = text.trim().to_string();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_keeps_the_documented_field_names() {
        let info = BuildInfo {
            version: "0.6.0".to_string(),
            commit: "dev".to_string(),
            git_ref: "dev".to_string(),
            build_time: "dev".to_string(),
            target: "macos-arm64".to_string(),
            profile: "debug".to_string(),
        };
        let raw = info.to_json();
        for field in [
            "\"name\": \"zio\"",
            "\"version\": \"0.6.0\"",
            "\"commit\": \"dev\"",
            "\"ref\": \"dev\"",
            "\"build_time\": \"dev\"",
            "\"target\":",
            "\"profile\":",
        ] {
            assert!(raw.contains(field), "missing {field} in {raw}");
        }
    }

    #[test]
    fn the_worktree_fills_only_missing_fields() {
        let stamped = BuildInfo {
            version: "0.6.0".to_string(),
            commit: "a".repeat(40),
            git_ref: "v1.2.3".to_string(),
            build_time: "2026-11-17T00:00:00Z".to_string(),
            target: "linux-x86_64".to_string(),
            profile: "release".to_string(),
        };
        let resolved = resolve_from_worktree(stamped.clone(), Path::new("."));
        assert_eq!(
            resolved, stamped,
            "a pipeline stamp must never be overwritten"
        );
    }

    #[test]
    fn source_date_epoch_pins_the_build_time() {
        let info = BuildInfo {
            version: "0.6.0".to_string(),
            commit: "dev".to_string(),
            git_ref: "dev".to_string(),
            build_time: "dev".to_string(),
            target: "macos-arm64".to_string(),
            profile: "debug".to_string(),
        };
        // The epoch wins over every git fact, so the stamp stays
        // reproducible. The repository root is not consulted at all.
        let resolved = resolve_from_worktree_with_epoch(
            info,
            Path::new("/nonexistent-path"),
            Some(1_794_900_600),
        );
        assert_eq!(resolved.build_time, "2026-11-17T07:30:00Z");
    }

    #[test]
    fn an_unreadable_tree_keeps_the_placeholder() {
        let info = BuildInfo {
            version: "0.6.0".to_string(),
            commit: "dev".to_string(),
            git_ref: "dev".to_string(),
            build_time: "dev".to_string(),
            target: "macos-arm64".to_string(),
            profile: "debug".to_string(),
        };
        // No git, no epoch: the commit fields stay placeholders rather
        // than becoming invented values. The build time falls back to
        // the wall clock, which is a fact about now, not about a source.
        let resolved =
            resolve_from_worktree_with_epoch(info.clone(), Path::new("/nonexistent-path"), None);
        assert_eq!(resolved.commit, "dev");
        assert_eq!(resolved.git_ref, "dev");
        assert!(resolved.build_time != "dev");
    }
}

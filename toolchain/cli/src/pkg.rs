//! Package manager boundary and CLI dispatch (`package.zio` + `zio.lock` schema 3).
//!
//! All resolution, caching, lockfile serialization, and verification live in
//! [`crate::pkg_git`]; manifest validation lives in [`crate::package_manifest`].

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::pkg_git;

// ── Shared plumbing ─────────────────────────────────────────────

pub(crate) fn zio_home() -> PathBuf {
    if let Some(home) = std::env::var_os("ZIO_HOME") {
        return PathBuf::from(home);
    }
    std::env::var_os("HOME")
        .map(|home| PathBuf::from(home).join(".zio"))
        .unwrap_or_else(|| PathBuf::from(".zio"))
}

// ── Lock → language boundary: module identity queries ───────────

/// One locked package as the language layer sees it. The module identity
/// tuple (ADR-087 D5.3) is (package, major, sha256, module path): the
/// first three plus the authorization root live here, the path is the
/// module's own location under `root`.
pub struct LockedPack {
    pub package: String,
    pub major: u64,
    pub sha256: String,
    /// Content-addressed cache root the loader mounts for this package.
    pub root: PathBuf,
    /// Dependency edges: local alias -> child lock key.
    pub deps: BTreeMap<String, String>,
}

/// A foreign dependency pinned in the lock's `:foreign` section.
pub struct ForeignLock {
    pub ecosystem: String,
    pub name: String,
    pub version: String,
    pub integrity: String,
}

/// The audited lock graph handed to the language layer before any code runs.
pub struct LockedGraph {
    pub packs: BTreeMap<String, LockedPack>,
    /// Manifest alias -> lock key, for the roots the project declared.
    pub roots: BTreeMap<String, String>,
    pub foreign: Vec<ForeignLock>,
    /// Canonical project root when this directory owns a project (`package.zio`
    /// or `zio.lock`). Anchors `self/…` requires.
    pub project_root: Option<PathBuf>,
}

/// Audit `project/package.zio` and `project/zio.lock` (schema 3) before
/// handing the module graph to the language layer.
pub fn locked_graph(project: &Path) -> Result<LockedGraph, String> {
    if pkg_git::has_package_zio(project) || project.join(pkg_git::LOCK_FILE).is_file() {
        return pkg_git::locked_graph_v3(project);
    }
    Ok(LockedGraph {
        packs: BTreeMap::new(),
        roots: BTreeMap::new(),
        foreign: Vec::new(),
        project_root: None,
    })
}

// ── CLI entry points ────────────────────────────────────────────

const PKG_USAGE: &str = "\
usage: zio pkg init [--workspace] [--name <host/owner/repo>]
       zio pkg check [path]
       zio pkg add [<alias>] <host>/<owner>/<repo>[/<subdir>][@<ref>] [--offline]
       zio pkg remove <alias>
       zio pkg update [--offline]
       zio pkg install [--offline] [--frozen]
       zio pkg verify [--offline]
       zio pkg list
       zio pkg search <keyword>";

pub fn run(args: &[String]) -> Result<(), String> {
    let project = std::env::current_dir().map_err(|e| e.to_string())?;
    let (command, rest) = match args.split_first() {
        Some((command, rest)) => (command.as_str(), rest),
        None => {
            println!("{PKG_USAGE}");
            return Ok(());
        }
    };
    if !dispatch(command, rest, &project)? {
        eprintln!("{PKG_USAGE}");
        return Err(format!("unknown pkg command: {command}"));
    }
    Ok(())
}

fn dispatch(command: &str, rest: &[String], project: &Path) -> Result<bool, String> {
    match command {
        "init" => pkg_git::cmd_init_v3(project, rest)?,
        "check" => crate::package_manifest::check(rest)?,
        "add" => pkg_git::cmd_add_git(project, rest)?,
        "remove" => pkg_git::cmd_remove_git(project, rest)?,
        "update" => pkg_git::cmd_update_v3(project, rest)?,
        "install" => pkg_git::cmd_install_v3(project, rest)?,
        "verify" => pkg_git::cmd_verify_v3(project, rest)?,
        "list" => pkg_git::cmd_list_v3(project)?,
        "search" => pkg_git::cmd_search_v3(rest)?,
        _ => return Ok(false),
    }
    Ok(true)
}

/// Top-level verbs: `zio init`, `zio check`, `zio add`, `zio remove`/`rm`,
/// `zio update`/`upgrade`, `zio install`, `zio verify`, `zio list`, `zio search`.
///
/// Returns `Ok(false)` when the first argument is not a package verb so
/// `main()` falls through to script execution or REPL.
pub fn run_top_level(args: &[String]) -> Result<bool, String> {
    let Some((first, rest)) = args.split_first() else {
        return Ok(false);
    };
    let (command, rest): (&str, &[String]) = match first.as_str() {
        "install" => match rest.first() {
            Some(arg) if !arg.starts_with('-') => ("add", rest),
            _ => ("install", rest),
        },
        "upgrade" => ("update", rest),
        "rm" => ("remove", rest),
        other => (other, rest),
    };
    match command {
        "init" | "check" | "add" | "remove" | "update" | "install" | "verify" | "list"
        | "search" => {
            let project = std::env::current_dir().map_err(|e| e.to_string())?;
            dispatch(command, rest, &project)
        }
        _ => Ok(false),
    }
}

/// `zio mcp` — launch the MCP execution service from the locked schema-3 package.
/// stdio passes straight through and the exit code matches the child process.
pub fn run_mcp(args: &[String]) -> Result<(), String> {
    let project = std::env::current_dir().map_err(|e| e.to_string())?;
    let lock = pkg_git::read_lock_v3(&project)?;
    let mcp_pkg = lock
        .root_aliases
        .get("mcp")
        .and_then(|key| lock.packages.get(key))
        .or_else(|| {
            lock.packages.iter().find_map(|(key, pkg)| {
                let is_mcp = key.ends_with("/mcp")
                    || key.contains("/mcp@")
                    || pkg.source.ends_with("/mcp")
                    || pkg.subdir == "mcp"
                    || pkg.subdir.ends_with("/mcp");
                is_mcp.then_some(pkg)
            })
        })
        .ok_or_else(|| {
            "no mcp package in zio.lock — install it with `zio pkg add mcp <host>/<owner>/mcp[@ref]`"
                .to_string()
        })?;
    let bin = pkg_git::cache_dir_for(&mcp_pkg.tree_sha256).join("bin/zio-mcp");
    if !bin.exists() {
        return Err(format!(
            "mcp {} is locked but not installed — run `zio pkg install` first (missing {})",
            mcp_pkg.version,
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

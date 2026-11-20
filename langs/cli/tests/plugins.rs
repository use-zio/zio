//! Capability-pack contract: plugins are ordinary require-able packages
//! under `libs/plugins/`, loaded on demand (`:libs.plugins.<name>`), with
//! a `plugin-manifest` export as the introspection surface. The pack's
//! effects stay launcher-gated: without the host platform natives the
//! functions refuse (`symbol not found`), never silently degrade.

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

/// Repo root, so `ZIO_PATH` grants the real `libs/plugins/` tree the same
/// way `--lib-dir .` does for examples.
fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../")
        .canonicalize()
        .expect("repo root")
}

/// Tests run in parallel; each gets its own script path.
static SCRIPT_SEQ: AtomicU64 = AtomicU64::new(0);

/// Run a script with the repo root granted as the only module root: the
/// plugin surface comes from require, nothing else is ambient.
fn run_script(script: &str) -> (bool, String, String) {
    let dir = std::env::temp_dir().join(format!(
        "zio_plugins_test_{}_{}",
        std::process::id(),
        SCRIPT_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).expect("create plugin fixture dir");
    let script_path = dir.join("script.zio");
    std::fs::write(&script_path, script).expect("write script");
    let output = Command::new(env!("CARGO_BIN_EXE_zio-cli"))
        .arg(&script_path)
        .env("ZIO_PATH", repo_root())
        .output()
        .expect("run zio-cli");
    let _ = std::fs::remove_dir_all(&dir);
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

#[test]
fn gh_issues_plugin_manifest_is_queryable_on_demand() {
    let (ok, stdout, stderr) = run_script(
        r#"(require :libs.plugins.gh-issues :refer [plugin-manifest])
           (let [m (plugin-manifest)]
             (println "name:" (get m :name))
             (println "capabilities:" (count (get m :capabilities)))
             (println "surface:" (count (get m :functions))))"#,
    );
    assert!(ok, "plugin require must succeed: {stderr}");
    assert!(stdout.contains("name:"), "manifest name: {stdout}");
    assert!(
        stdout.contains("gh-issues"),
        "manifest name value: {stdout}"
    );
    assert!(
        stdout.contains("capabilities: 2"),
        "network + environment: {stdout}"
    );
    assert!(
        stdout.contains("surface: 4"),
        "four exported functions: {stdout}"
    );
}

#[test]
fn plugin_effects_refuse_without_host_platform() {
    // Plain script context: no host natives installed (that surface is
    // --app launcher-owned), so the pack loads but its effects refuse.
    let (ok, _stdout, stderr) = run_script(
        r#"(require :libs.plugins.gh-issues :refer [issues-list])
           (issues-list "use-zio/zio" {})"#,
    );
    assert!(!ok, "network call must refuse without the host platform");
    assert!(
        stderr.contains("host/getenv"),
        "refusal names the missing native: {stderr}"
    );
}

#[test]
fn module_exports_reports_plugin_load_state() {
    let (ok, stdout, stderr) = run_script(
        r#"(println "before:" (get (module-exports :libs.plugins.procs) :status))
           (require :libs.plugins.procs :refer [plugin-manifest])
           (println "after:" (count (get (module-exports :libs.plugins.procs) :exports)))"#,
    );
    assert!(ok, "module-exports probe must succeed: {stderr}");
    assert!(stdout.contains("before: :not-loaded"), "{stdout}");
    assert!(stdout.contains("after: 6"), "procs exports: {stdout}");
}

#[test]
fn language_capabilities_reports_engines_by_live_truth() {
    // The CLI script path registers the native JS interop (engine object
    // itself is built on first js/new); py/ and host/ are absent here.
    let (ok, stdout, stderr) = run_script(
        r#"(let* [caps (language-capabilities)
                 engines (get caps :engines)]
             (println "js:" (get engines :js))
             (println "py:" (get engines :py))
             (println "host:" (get engines :host))
             (println "schema:" (get caps :schema-version)))"#,
    );
    assert!(ok, "language-capabilities must succeed: {stderr}");
    assert!(
        stdout.contains("js: true"),
        "script path has js natives: {stdout}"
    );
    assert!(
        stdout.contains("py: false"),
        "no py bridge in plain cli: {stdout}"
    );
    assert!(
        stdout.contains("host: false"),
        "no host platform in plain cli: {stdout}"
    );
    assert!(
        stdout.contains("schema: 2"),
        "engines probe is schema 2: {stdout}"
    );
}

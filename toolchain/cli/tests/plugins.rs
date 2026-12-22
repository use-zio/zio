//! A capability pack is an ordinary module with a queryable manifest.
//! Its effects are authorized by the launcher at the call site.

use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

const PLUGIN: &str = r#"
(module plugin
  (export [plugin-manifest script-args]))
(defun plugin-manifest ()
  {:name :script-tools
   :capabilities [:argv]
   :host-natives ["host/argv"]
   :functions {:script-args "Read launcher arguments"}})
(defun script-args () (host/argv))
"#;

/// Tests run in parallel; each gets its own script path.
static SCRIPT_SEQ: AtomicU64 = AtomicU64::new(0);

fn run_script(script: &str, args: &[&str]) -> (bool, String, String) {
    let dir = std::env::temp_dir().join(format!(
        "zio_plugins_test_{}_{}",
        std::process::id(),
        SCRIPT_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).expect("create plugin fixture dir");
    std::fs::write(dir.join("plugin.zio"), PLUGIN).expect("write plugin module");
    let script_path = dir.join("script.zio");
    std::fs::write(&script_path, script).expect("write script");
    let output = Command::new(env!("CARGO_BIN_EXE_zio"))
        .arg(&script_path)
        .args(args)
        .env("ZIO_PATH", &dir)
        .output()
        .expect("run zio");
    let _ = std::fs::remove_dir_all(&dir);
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

#[test]
fn plugin_manifest_is_queryable_before_any_grant() {
    let (ok, stdout, stderr) = run_script(
        r#"(require [plugin :refer [plugin-manifest]])
           (let ((m (plugin-manifest)))
             (println [(get m :name) (get m :capabilities) (get m :host-natives)
                       (get (get m :functions) :script-args)]))"#,
        &[],
    );
    assert!(ok, "plugin require must succeed: {stderr}");
    assert_eq!(
        stdout.trim(),
        r#"[:script-tools [:argv] ["host/argv"] "Read launcher arguments"]"#,
    );
}

#[test]
fn plugin_effect_requires_launcher_grant() {
    let script = "(require [plugin :refer [script-args]]) (println (script-args))";
    let (ok, stdout, stderr) = run_script(script, &["--", "hello"]);
    assert!(!ok, "plugin call must refuse without the grant");
    assert!(stdout.is_empty(), "denied call must not print: {stdout}");
    assert!(stderr.contains("capability-denied: Argv"), "{stderr}");

    let (ok, stdout, stderr) = run_script(script, &["--grant", "argv", "--", "hello"]);
    assert!(ok, "plugin call with launcher grant failed: {stderr}");
    assert_eq!(stdout.trim(), r#"["hello"]"#);
}

#[test]
fn module_exports_reports_plugin_load_state() {
    let (ok, stdout, stderr) = run_script(
        r#"(println "before:" (get (module-exports :plugin) :status))
           (require [plugin :refer [plugin-manifest]])
           (println "after:" (get (module-exports :plugin) :status))"#,
        &[],
    );
    assert!(ok, "module-exports probe must succeed: {stderr}");
    assert!(stdout.contains("before: :not-loaded"), "{stdout}");
    assert!(stdout.contains("after: :found"), "{stdout}");
}

#[test]
fn language_capabilities_reports_engines_by_live_truth() {
    // The CLI script path registers the native JS interop (engine object
    // itself is built on first js/new); py/ and host/ are absent here.
    let (ok, stdout, stderr) = run_script(
        r#"(let* ((caps (language-capabilities))
                 (engines (get caps :engines)))
             (println "js:" (get engines :js))
             (println "py:" (get engines :py))
             (println "host:" (get engines :host))
             (println "schema:" (get caps :schema-version)))"#,
        &[],
    );
    assert!(ok, "language-capabilities must succeed: {stderr}");
    assert!(
        stdout.contains("js: true"),
        "script path has js natives: {stdout}"
    );
    assert!(
        stdout.contains("py: false"),
        "no py bridge in plain zio: {stdout}"
    );
    assert!(
        stdout.contains("host: false"),
        "no host platform in plain zio: {stdout}"
    );
    assert!(
        stdout.contains("schema: 2"),
        "engines probe is schema 2: {stdout}"
    );
}

//! The py/ engine family through the real app launcher: interpreter and
//! bridge are launcher grants (`--app-py-python` / `--app-py-bridge`),
//! the sidecar is a real python3 process speaking NDJSON, and the
//! session persists across evals until `py/close`. A half grant is a
//! launcher mistake, refused before any app code runs.

use std::path::PathBuf;
use std::process::Command;

/// The sidecar must be a real interpreter; macOS and CI runners ship one
/// at one of these fixed locations. No PATH search: the launcher grants
/// an absolute path, so the test grants exactly what it found.
fn python3() -> Option<PathBuf> {
    [
        "/usr/bin/python3",
        "/usr/local/bin/python3",
        "/opt/homebrew/bin/python3",
    ]
    .iter()
    .map(PathBuf::from)
    .find(|p| p.exists())
}

fn write_main(dir: &PathBuf, body: &str) -> PathBuf {
    std::fs::create_dir_all(dir).expect("create app dir");
    let path = dir.join("main.zio");
    std::fs::write(&path, body).expect("write main.zio");
    path
}

#[test]
fn py_sidecar_evals_and_calls_through_app_path() {
    let Some(python) = python3() else {
        eprintln!("skip: no python3 at the known absolute locations");
        return;
    };
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let bridge = root.join("contribs/python/bridge.py");
    assert!(bridge.exists(), "bridge script ships in the repo");
    let dir = std::env::temp_dir().join(format!("zio_py_app_{}", std::process::id()));
    let main = write_main(
        &dir,
        r#"(defn main [argv config]
             (py/start)
             (println "engine:" (get (get (language-capabilities) :engines) :py))
             (println "eval:" (py/eval "1 + 1"))
             (println "call:" (py/call "math" "gcd" [48 18]))
             (println "persist:" (do (py/eval "setattr(__import__('builtins'), 'zio_total', 40)")
                                     (py/eval "zio_total + 2")))
             (py/close)
             nil)"#,
    );
    let output = Command::new(env!("CARGO_BIN_EXE_zio-cli"))
        .arg("--app")
        .arg(&main)
        .arg("--app-root")
        .arg(&dir)
        .arg("--app-py-python")
        .arg(&python)
        .arg("--app-py-bridge")
        .arg(&bridge)
        .env("ZIO_APP_ENTRY", "main")
        .output()
        .expect("run zio-cli app");
    let _ = std::fs::remove_dir_all(&dir);
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(output.status.success(), "app run failed: {stderr}");
    assert!(stdout.contains("engine: true"), "engines probe: {stdout}");
    assert!(stdout.contains("eval: 2"), "py/eval arithmetic: {stdout}");
    assert!(stdout.contains("call: 6"), "py/call math.gcd: {stdout}");
    assert!(stdout.contains("persist: 42"), "session persists: {stdout}");
}

#[test]
fn half_py_grant_is_a_launcher_error() {
    let dir = std::env::temp_dir().join(format!("zio_py_half_{}", std::process::id()));
    let main = write_main(&dir, r#"(defn main [argv config] nil)"#);
    let output = Command::new(env!("CARGO_BIN_EXE_zio-cli"))
        .arg("--app")
        .arg(&main)
        .arg("--app-root")
        .arg(&dir)
        // Only the interpreter is named: a half grant is a launcher
        // mistake, not a default to guess.
        .arg("--app-py-python")
        .arg("/usr/bin/python3")
        .env("ZIO_APP_ENTRY", "main")
        .output()
        .expect("run zio-cli app");
    let _ = std::fs::remove_dir_all(&dir);
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(!output.status.success(), "half grant must refuse");
    assert!(
        stderr.contains("must be granted together"),
        "refusal names the rule: {stderr}"
    );
}

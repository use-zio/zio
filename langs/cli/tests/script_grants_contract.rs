//! Script-grant contract: `--grant argv|exit` vs. the capability-free default.
//!
//! The plain script surface stays capability-free by default — `host/argv`
//! and `host/exit` are always BOUND there, but invoking either without the
//! matching `--grant` bit is a typed `capability-denied` at the call site,
//! never `symbol not found` (ADR-084 decisions 2/3). The grant belongs to
//! the launcher, never to the source being run.
//!
//! `(host/argv)` returns the arguments after `--` as a string vector — the
//! same shape `libs/rill/cli.zio` `rill-run` parses. `(host/exit n)`
//! terminates the process with code n.
//!
//! Every behavior runs the real binary, the same discipline as
//! repl_history_contract.

use std::path::PathBuf;
use std::process::Command;

struct ScriptFixture {
    dir: PathBuf,
    script: PathBuf,
}

impl ScriptFixture {
    fn new(source: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "zio_script_grants_{}_{}",
            std::process::id(),
            source.len()
                + std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .expect("clock")
                    .subsec_nanos() as usize
        ));
        std::fs::create_dir_all(&dir).expect("create fixture dir");
        let script = dir.join("script.zio");
        std::fs::write(&script, source).expect("write script");
        ScriptFixture { dir, script }
    }

    fn run(&self, extra_args: &[&str]) -> (bool, i32, String, String) {
        let output = Command::new(env!("CARGO_BIN_EXE_zio-cli"))
            .arg(&self.script)
            .args(extra_args)
            .env_remove("ZIO_PATH")
            .env_remove("ZIO_HOME")
            .output()
            .expect("run zio-cli");
        (
            output.status.success(),
            output.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    }
}

impl Drop for ScriptFixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// ① `--grant argv`: the script sees exactly the post-`--` arguments, as a
/// string vector — asserted verbatim, including a token that looks like a
/// zio flag (the `--` split must protect it from the CLI's own parser).
#[test]
fn grant_argv_exposes_post_dash_dash_arguments_verbatim() {
    let fx = ScriptFixture::new("(println (host/argv))\n");
    let (ok, _code, out, err) = fx.run(&["--grant", "argv", "--", "a", "b", "--depth-limit"]);
    assert!(ok, "granted run failed: {out}{err}");
    assert_eq!(out.trim(), r#"["a" "b" "--depth-limit"]"#, "argv verbatim");

    // No `--` at all: the vector is empty, not an error.
    let (ok, _code, out, err) = fx.run(&["--grant", "argv"]);
    assert!(ok, "granted run without -- failed: {out}{err}");
    assert_eq!(out.trim(), "[]", "empty argv");
}

/// ② Default (no `--grant`): `host/argv` is bound, and the call is a
/// typed `capability-denied` — never `symbol not found` (ADR-084
/// decisions 2/3: the name exists, the authority does not).
#[test]
fn default_run_denies_host_argv_at_the_call_site() {
    let fx = ScriptFixture::new("(println (host/argv))\n");
    let (ok, code, out, err) = fx.run(&["--", "a"]);
    assert!(!ok, "default run must not grant host/argv: {out}{err}");
    assert_ne!(code, 0, "exit code must be nonzero");
    assert!(
        err.contains("capability-denied: Argv"),
        "wrong error: {err}"
    );
    assert!(
        !err.contains("symbol not found"),
        "an ungranted capability must not look like a missing name: {err}"
    );
}

/// ②bis The script face and the language face agree on the category:
/// the denial is catchable as `error` and NOT as `symbol-not-found` —
/// the two failures have different remedies (typo vs. authority).
#[test]
fn ungranted_call_catches_as_error_not_symbol_not_found() {
    let fx = ScriptFixture::new(
        "(println (try (host/argv)\n\
                     (catch symbol-not-found e \"symbol-not-found\")\n\
                     (catch error e \"error\")))\n",
    );
    let (ok, _code, out, err) = fx.run(&[]);
    assert!(ok, "the catch must recover the denial: {out}{err}");
    assert_eq!(out.trim(), "error", "wrong catch category: {err}");
}

/// ③ `--grant exit`: `(host/exit n)` terminates the process with code n.
/// The print before the exit must still land (stdout is flushed per print).
#[test]
fn grant_exit_terminates_with_the_given_code() {
    let fx = ScriptFixture::new("(println \"bye\")\n(host/exit 3)\n(println \"unreachable\")\n");
    let (ok, code, out, err) = fx.run(&["--grant", "exit"]);
    assert!(!ok, "host/exit must terminate the process");
    assert_eq!(code, 3, "exit code must pass through: {out}{err}");
    assert!(out.contains("bye"), "pre-exit print missing: {out}");
    assert!(!out.contains("unreachable"), "execution must stop: {out}");

    // The default run has no host/exit grant either — the name is bound
    // and the call is refused, never a missing symbol.
    let (ok, code, _out, err) = fx.run(&[]);
    assert!(!ok);
    assert_ne!(code, 0);
    assert!(
        err.contains("capability-denied: Exit"),
        "wrong error: {err}"
    );
    assert!(!err.contains("symbol not found"), "wrong error: {err}");
}

/// Grants compose: one `--grant` list can arm both, and unknown grant
/// names refuse the run instead of being ignored.
#[test]
fn grants_parse_strictly_and_compose() {
    let fx = ScriptFixture::new(
        "(if (= (first (host/argv)) \"fail\") (host/exit 7) (println \"ok\"))\n",
    );
    let (ok, code, out, err) = fx.run(&["--grant", "argv,exit", "--", "pass"]);
    assert!(ok, "combined grants failed: {out}{err}");
    assert_eq!(out.trim(), "ok", "combined run output");
    assert_eq!(code, 0, "success run exit code: {err}");

    let (_ok, code, _out, _err) = fx.run(&["--grant", "argv,exit", "--", "fail"]);
    assert_eq!(code, 7, "host/exit under combined grants");

    // An unknown grant name is a launcher error: the run is refused
    // BEFORE the script executes, so the script's own output never lands.
    let unknown = ScriptFixture::new("(println \"ran\")\n");
    let (ok, code, out, err) = unknown.run(&["--grant", "argv,fs"]);
    assert!(!ok, "unknown grant must refuse");
    assert_eq!(code, 2, "usage error exits 2: {out}{err}");
    assert!(!out.contains("ran"), "script must not execute: {out}");
    assert!(err.contains("unknown --grant fs"), "wrong error: {err}");
}

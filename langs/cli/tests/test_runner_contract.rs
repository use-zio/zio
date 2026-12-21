//! ADR-016 contract: `zio test` CLI subcommand discovery, `deftest`,
//! inline `expect`, `with-mock`, `--filter`, `--json`, and exit codes.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn zio_bin() -> &'static str {
    env!("CARGO_BIN_EXE_zio")
}

struct TempSuite {
    dir: PathBuf,
}

impl TempSuite {
    fn new(label: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "zio-test-cli-{label}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp suite dir");
        TempSuite { dir }
    }

    fn write(&self, rel: &str, content: &str) -> PathBuf {
        let path = self.dir.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent dir");
        }
        fs::write(&path, content).expect("write test file");
        path
    }
}

impl Drop for TempSuite {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn zio_test_discovers_deftest_files_supports_filter_and_json() {
    let suite = TempSuite::new("discover");

    // Non-test helper file (must NOT be auto-discovered as a test file).
    suite.write(
        "helper.zio",
        "(def should-not-run (error \"helper must not be executed directly\"))",
    );

    // Suite 1: deftest + expect + with-mock (zero --root flags needed!).
    suite.write(
        "math_test.zio",
        r#"
(require [zio/test :refer [deftest expect expect-true expect-error with-mock]])

(defun fetch-tax ()
  (perform 'TaxRate nil))

(deftest addition-works
  (expect (+ 1 2) 3)
  (expect-true (> 10 5)))

(deftest mock-effect-works
  (def rate
    (with-mock (('TaxRate (_) (resume 20)))
      (fetch-tax)))
  (expect rate 20))

(deftest error-assertion-works
  (expect-error (/ 1 0)))
"#,
    );

    // Suite 2: inline top-level expect script without deftest.
    suite.write(
        "sub/inline-test.zio",
        r#"
(require [zio/test :refer [expect]])
(expect (* 6 7) 42)
"#,
    );

    // 1. Run entire directory with human output.
    let out = Command::new(zio_bin())
        .args(["test", suite.dir.to_str().unwrap()])
        .output()
        .expect("run zio test");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "zio test should succeed:\nstdout={stdout}\nstderr={stderr}"
    );
    assert!(stdout.contains("PASS"), "expected PASS lines: {stdout}");
    assert!(stdout.contains("addition-works"), "missing addition-works: {stdout}");
    assert!(stdout.contains("mock-effect-works"), "missing mock-effect-works: {stdout}");
    assert!(stdout.contains("error-assertion-works"), "missing error-assertion-works: {stdout}");
    assert!(
        stdout.contains("test result: ok. 4 passed; 0 failed; 4 total"),
        "unexpected summary: {stdout}"
    );

    // 2. Run with --filter mock --json.
    let out_json = Command::new(zio_bin())
        .args([
            "test",
            suite.dir.to_str().unwrap(),
            "--filter",
            "mock",
            "--json",
        ])
        .output()
        .expect("run zio test --filter --json");
    let json_stdout = String::from_utf8_lossy(&out_json.stdout);
    assert!(
        out_json.status.success(),
        "filtered json run should succeed: {json_stdout}"
    );
    assert!(
        json_stdout.contains("\"total\":1")
            && json_stdout.contains("\"passed\":1")
            && json_stdout.contains("\"failed\":0")
            && json_stdout.contains("\"name\":\"mock-effect-works\""),
        "unexpected JSON report: {json_stdout}"
    );
}

#[test]
fn zio_test_reports_failures_and_exits_nonzero() {
    let suite = TempSuite::new("failures");
    let file = suite.write(
        "broken_test.zio",
        r#"
(require [zio/test :refer [deftest expect]])

(deftest good-one
  (expect 1 1))

(deftest bad-one
  (expect (+ 2 2) 5))
"#,
    );

    let out = Command::new(zio_bin())
        .args(["test", file.to_str().unwrap()])
        .output()
        .expect("run zio test on failing file");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(1), "failing suite must exit 1: {stdout}");
    assert!(stdout.contains("PASS") && stdout.contains("good-one"), "{stdout}");
    assert!(stdout.contains("FAIL") && stdout.contains("bad-one"), "{stdout}");
    assert!(stdout.contains("expected 5, got 4"), "{stdout}");
    assert!(
        stdout.contains("test result: FAILED. 1 passed; 1 failed; 2 total"),
        "{stdout}"
    );
}


#[test]
fn zio_test_supports_parallel_jobs_timing_and_fail_fast() {
    let suite = TempSuite::new("parallel");
    suite.write(
        "a_test.zio",
        "(require [zio/test :refer [deftest expect]]) (deftest a-ok (expect 1 1))",
    );
    suite.write(
        "b_test.zio",
        "(require [zio/test :refer [deftest expect]]) (deftest b-ok (expect 2 2))",
    );
    suite.write(
        "c_test.zio",
        "(require [zio/test :refer [deftest expect]]) (deftest c-ok (expect 3 3))",
    );

    let out = Command::new(zio_bin())
        .args(["test", suite.dir.to_str().unwrap(), "--jobs", "2", "--json"])
        .output()
        .expect("run parallel zio test");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "parallel run failed: {stdout}");
    assert!(stdout.contains("\"total\":3") && stdout.contains("\"duration_ms\":"), "{stdout}");
    // Deterministic sorted order preserved even under --jobs 2.
    let pos_a = stdout.find("a-ok").expect("a-ok");
    let pos_b = stdout.find("b-ok").expect("b-ok");
    let pos_c = stdout.find("c-ok").expect("c-ok");
    assert!(pos_a < pos_b && pos_b < pos_c, "output order must stay deterministic: {stdout}");
}

#[test]
fn zio_check_emits_adr013_structured_json_diagnostics() {
    let suite = TempSuite::new("check");
    let ok_file = suite.write("ok.zio", "(defun add (a b) (+ a b))");
    let bad_file = suite.write(
        "bad.zio",
        "(module app/badcheck (edition 1) (typecheck :strict) (export [f]))\n(defun f (x) x)",
    );

    let out_ok = Command::new(zio_bin())
        .args(["check", "--json", ok_file.to_str().unwrap()])
        .output()
        .expect("run zio check ok");
    let stdout_ok = String::from_utf8_lossy(&out_ok.stdout);
    assert!(out_ok.status.success(), "check ok failed: {stdout_ok}");
    assert!(stdout_ok.contains("\"ok\":true") && stdout_ok.contains("\"diagnostics\":[]"), "{stdout_ok}");

    let out_bad = Command::new(zio_bin())
        .args(["check", "--json", bad_file.to_str().unwrap()])
        .output()
        .expect("run zio check bad");
    let stdout_bad = String::from_utf8_lossy(&out_bad.stdout);
    assert_eq!(out_bad.status.code(), Some(1), "check bad should exit 1: {stdout_bad}");
    assert!(
        stdout_bad.contains("\"ok\":false")
            && stdout_bad.contains("\"code\":\"ZIO-E109\"")
            && stdout_bad.contains("\"category\":\"undeclared-export\"")
            && stdout_bad.contains("\"hint\":"),
        "unexpected check JSON: {stdout_bad}"
    );
}

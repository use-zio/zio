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
        let dir = std::env::temp_dir().join(format!("zio-test-cli-{label}-{}", std::process::id()));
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
(require [std/test :refer [deftest expect expect-true expect-error with-mock]])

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
(require [std/test :refer [expect]])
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
    assert!(
        stdout.contains("addition-works"),
        "missing addition-works: {stdout}"
    );
    assert!(
        stdout.contains("mock-effect-works"),
        "missing mock-effect-works: {stdout}"
    );
    assert!(
        stdout.contains("error-assertion-works"),
        "missing error-assertion-works: {stdout}"
    );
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
(require [std/test :refer [deftest expect]])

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
    assert_eq!(
        out.status.code(),
        Some(1),
        "failing suite must exit 1: {stdout}"
    );
    assert!(
        stdout.contains("PASS") && stdout.contains("good-one"),
        "{stdout}"
    );
    assert!(
        stdout.contains("FAIL") && stdout.contains("bad-one"),
        "{stdout}"
    );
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
        "(require [std/test :refer [deftest expect]]) (deftest a-ok (expect 1 1))",
    );
    suite.write(
        "b_test.zio",
        "(require [std/test :refer [deftest expect]]) (deftest b-ok (expect 2 2))",
    );
    suite.write(
        "c_test.zio",
        "(require [std/test :refer [deftest expect]]) (deftest c-ok (expect 3 3))",
    );

    let out = Command::new(zio_bin())
        .args(["test", suite.dir.to_str().unwrap(), "--jobs", "2", "--json"])
        .output()
        .expect("run parallel zio test");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "parallel run failed: {stdout}");
    assert!(
        stdout.contains("\"total\":3") && stdout.contains("\"duration_ms\":"),
        "{stdout}"
    );
    // Deterministic sorted order preserved even under --jobs 2.
    let pos_a = stdout.find("a-ok").expect("a-ok");
    let pos_b = stdout.find("b-ok").expect("b-ok");
    let pos_c = stdout.find("c-ok").expect("c-ok");
    assert!(
        pos_a < pos_b && pos_b < pos_c,
        "output order must stay deterministic: {stdout}"
    );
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
    assert!(
        stdout_ok.contains("\"ok\":true") && stdout_ok.contains("\"diagnostics\":[]"),
        "{stdout_ok}"
    );

    let out_bad = Command::new(zio_bin())
        .args(["check", "--json", bad_file.to_str().unwrap()])
        .output()
        .expect("run zio check bad");
    let stdout_bad = String::from_utf8_lossy(&out_bad.stdout);
    assert_eq!(
        out_bad.status.code(),
        Some(1),
        "check bad should exit 1: {stdout_bad}"
    );
    assert!(
        stdout_bad.contains("\"ok\":false")
            && stdout_bad.contains("\"code\":\"ZIO-E109\"")
            && stdout_bad.contains("\"category\":\"undeclared-export\"")
            && stdout_bad.contains("\"hint\":"),
        "unexpected check JSON: {stdout_bad}"
    );

    // Annotated unit without explicit (typecheck ...) defaults to :warn under
    // `zio check`: JSON emits structured warning diagnostic and stays pure JSON;
    // text mode routes warnings to stderr, never stdout.
    let warn_file = suite.write(
        "warn.zio",
        "(defun g () 42)\n(defun f () (declare (effects ())) (g))\n(f)\n",
    );
    let out_warn_json = Command::new(zio_bin())
        .args(["check", "--json", warn_file.to_str().unwrap()])
        .output()
        .expect("run zio check warn json");
    let stdout_wj = String::from_utf8_lossy(&out_warn_json.stdout);
    let stderr_wj = String::from_utf8_lossy(&out_warn_json.stderr);
    assert!(
        out_warn_json.status.success(),
        "warn must exit 0: {stdout_wj} {stderr_wj}"
    );
    assert!(
        stdout_wj.contains("\"ok\":true")
            && stdout_wj.contains("\"severity\":\"warning\"")
            && stdout_wj.contains("\"code\":\"ZIO-E108\""),
        "expected structured JSON warning: {stdout_wj}"
    );
    assert!(
        !stdout_wj.starts_with("warning:"),
        "warnings must never leak raw text before JSON: {stdout_wj}"
    );

    let out_warn_txt = Command::new(zio_bin())
        .args(["check", warn_file.to_str().unwrap()])
        .output()
        .expect("run zio check warn text");
    let stdout_wt = String::from_utf8_lossy(&out_warn_txt.stdout);
    let stderr_wt = String::from_utf8_lossy(&out_warn_txt.stderr);
    assert!(out_warn_txt.status.success());
    assert!(
        !stdout_wt.contains("warning:"),
        "text stdout must stay warning-free: {stdout_wt}"
    );
    assert!(
        stderr_wt.contains("warning[ZIO-E108]"),
        "warnings must go to stderr: {stderr_wt}"
    );

    // ADR-012 Stage 2: type-mismatch routes to ZIO-E110 in both :warn and :strict.
    let tm_warn = suite.write(
        "tm_warn.zio",
        r#"(declare #'need-int (Fn [Int] Int))
(defun need-int (x) x)
(defun bad () (need-int "nope"))
"#,
    );
    let out_tm_wj = Command::new(zio_bin())
        .args(["check", "--json", tm_warn.to_str().unwrap()])
        .output()
        .expect("run zio check tm_warn json");
    let stdout_tm_wj = String::from_utf8_lossy(&out_tm_wj.stdout);
    assert!(out_tm_wj.status.success(), "{stdout_tm_wj}");
    assert!(
        stdout_tm_wj.contains("\"ok\":true")
            && stdout_tm_wj.contains("\"severity\":\"warning\"")
            && stdout_tm_wj.contains("\"code\":\"ZIO-E110\"")
            && stdout_tm_wj.contains("\"category\":\"type-mismatch\""),
        "expected ZIO-E110 warning JSON: {stdout_tm_wj}"
    );

    let out_tm_wt = Command::new(zio_bin())
        .args(["check", tm_warn.to_str().unwrap()])
        .output()
        .expect("run zio check tm_warn text");
    let stderr_tm_wt = String::from_utf8_lossy(&out_tm_wt.stderr);
    assert!(out_tm_wt.status.success());
    assert!(
        stderr_tm_wt.contains("warning[ZIO-E110]"),
        "expected ZIO-E110 warning on stderr: {stderr_tm_wt}"
    );

    let tm_strict = suite.write(
        "tm_strict.zio",
        r#"(module app/tmstrict (edition 1) (typecheck :strict))
(declare #'need-int (Fn [Int] Int))
(defun need-int (x) x)
(defun bad () (need-int "nope"))
"#,
    );
    let out_tm_strict = Command::new(zio_bin())
        .args(["check", "--json", tm_strict.to_str().unwrap()])
        .output()
        .expect("run zio check tm_strict json");
    let stdout_tm_strict = String::from_utf8_lossy(&out_tm_strict.stdout);
    assert_eq!(out_tm_strict.status.code(), Some(1), "{stdout_tm_strict}");
    assert!(
        stdout_tm_strict.contains("\"ok\":false")
            && stdout_tm_strict.contains("\"code\":\"ZIO-E110\"")
            && stdout_tm_strict.contains("\"category\":\"type-mismatch\"")
            && stdout_tm_strict.contains("\"hint\":"),
        "expected ZIO-E110 strict error JSON: {stdout_tm_strict}"
    );
}

#[test]
fn zio_test_isolates_cases_captures_stdout_and_keeps_real_error_codes() {
    let suite = TempSuite::new("isolation");
    let file = suite.write(
        "iso_test.zio",
        r#"
(require [std/test :refer [deftest expect]])

(def counter 0)

(deftest mutates-state
  (println "noisy output that must not break json")
  (set! counter 99)
  (expect counter 99))

(deftest sees-clean-state
  (expect counter 0))

(deftest divides-by-zero
  (/ 1 0))
"#,
    );

    let out = Command::new(zio_bin())
        .args(["test", "--json", file.to_str().unwrap()])
        .output()
        .expect("run isolated zio test");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        out.status.code(),
        Some(1),
        "div-by-zero case must fail: {stdout}"
    );
    assert!(
        stdout.trim_start().starts_with('{') && !stdout.contains("noisy output"),
        "test stdout must be captured and never corrupt --json: {stdout}"
    );
    assert!(
        stdout.contains("\"passed\":2") && stdout.contains("\"failed\":1"),
        "mutates-state and sees-clean-state must both pass (isolated): {stdout}"
    );
    assert!(
        stdout.contains("\"code\":\"ZIO-E008\"")
            && stdout.contains("\"category\":\"division-by-zero\""),
        "runtime error in deftest must keep real ZIO-E008 code: {stdout}"
    );
}

#[test]
fn plain_script_step_limit_and_timeout_opt_in_independently() {
    let suite = TempSuite::new("budgets");
    let spin = suite.write("spin.zio", "(loop ((i 0)) (recur (+ i 1)))");

    // Plain script with --step-limit stops with step ceiling error (plain text, not NDJSON).
    let out_step = Command::new(zio_bin())
        .args(["--step-limit", "5000", spin.to_str().unwrap()])
        .output()
        .expect("run script with step-limit");
    let stderr_step = String::from_utf8_lossy(&out_step.stderr);
    assert!(!out_step.status.success());
    assert!(
        stderr_step.contains("step ceiling") || stderr_step.contains("step limit exhausted"),
        "expected step ceiling error on stderr, got: {stderr_step}"
    );

    // Plain script with --timeout-ms stops with timeout error independently of --step-limit.
    let out_time = Command::new(zio_bin())
        .args(["--timeout-ms", "50", spin.to_str().unwrap()])
        .output()
        .expect("run script with timeout-ms");
    let stderr_time = String::from_utf8_lossy(&out_time.stderr);
    assert!(!out_time.status.success());
    assert!(
        stderr_time.contains("timeout"),
        "expected timeout error on stderr, got: {stderr_time}"
    );
}

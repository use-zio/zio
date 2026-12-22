//! ADR-091 `upgrade-tls` through the production CLI and VM scheduler.

#![cfg(feature = "host-platform")]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

const LOOPBACK: &str = "connect=127.0.0.1:*,listen=127.0.0.1:*,accept=127.0.0.1:*";

/// The committed TEST-ONLY fixtures the host contracts use.
fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../contribs/native/host/tests/fixtures/tls")
}

fn copy_fixtures(dir: &Path) {
    for name in ["ca-cert.pem", "leaf-cert.pem", "leaf-key.pem"] {
        std::fs::copy(fixtures().join(name), dir.join(name)).expect("copy a TLS fixture");
    }
}

fn run(source: &str) -> Output {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let libs = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../libs")
        .canonicalize()
        .expect("workspace libraries");
    let dir = std::env::temp_dir().join(format!(
        "zio-tls-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).expect("fixture directory");
    copy_fixtures(&dir);
    let script = dir.join("test.zio");
    std::fs::write(&script, source).expect("write TLS fixture");
    let output = Command::new(env!("CARGO_BIN_EXE_zio"))
        .arg("--lib-dir")
        .arg(libs)
        .args(["--grant", "net", "--grant-net", LOOPBACK])
        .arg(script)
        .output()
        .expect("run TLS fixture");
    std::fs::remove_dir_all(dir).expect("remove TLS fixture");
    output
}

fn expect_lines(output: Output, expected: &[&str]) {
    let stdout = String::from_utf8(output.stdout).expect("UTF-8 stdout");
    assert!(
        output.status.success(),
        "{stdout}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(stdout.lines().collect::<Vec<_>>(), expected);
}

#[test]
fn scheduler_fibers_run_a_tls_echo_round_trip() {
    expect_lines(
        run(r#"
(require [std/io :refer [tcp-listen tcp-connect tcp-accept tls-accept tls-connect
                         tcp-read-chunk tcp-write-chunk read-bytes close]])
(def listener (tcp-listen "127.0.0.1:0" :timeout-ms 2000))
(def address (slot-value listener :bound))
(def ca (read-bytes "ca-cert.pem"))
(def cert (read-bytes "leaf-cert.pem"))
(def key (read-bytes "leaf-key.pem"))
(def scheduler (scheduler-new))
(def server-value nil)
(def client-value nil)
(scheduler-spawn! scheduler (fn ()
  (let ((server (tls-accept (tcp-accept listener :timeout-ms 2000) cert key)))
    (set! server-value (buffer->string (tcp-read-chunk server 4096)))
    (tcp-write-chunk server (bytes "PONG"))
    (close server))))
(scheduler-spawn! scheduler (fn ()
  (let ((client (tls-connect (tcp-connect address :timeout-ms 2000)
                            :server-name "localhost"
                            :roots ca)))
    (tcp-write-chunk client (bytes "PING"))
    (set! client-value (buffer->string (tcp-read-chunk client 4096)))
    (close client))))
(scheduler-run! scheduler)
(println server-value)
(println client-value)
(close listener)
"#),
        &["PING", "PONG"],
    );
}

#[test]
fn a_stream_read_carries_its_own_deadline() {
    expect_lines(
        run(r#"
(require [std/io :refer [tcp-listen tcp-connect tcp-accept tcp-read-chunk close]])
(def listener (tcp-listen "127.0.0.1:0" :timeout-ms 2000))
(def address (slot-value listener :bound))
(def scheduler (scheduler-new))
(def server-timed-out nil)
(def client-timed-out nil)
(scheduler-spawn! scheduler (fn ()
  (let ((server (tcp-accept listener :timeout-ms 2000)))
    (set! server-timed-out
          (try (do (tcp-read-chunk server 1 :timeout-ms 10) false)
            (catch any e (str-contains? (get e :message) "timeout"))))
    (close server))))
(scheduler-spawn! scheduler (fn ()
  (let ((client (tcp-connect address :timeout-ms 2000)))
    (set! client-timed-out
          (try (do (tcp-read-chunk client 1 :timeout-ms 10) false)
            (catch any e (str-contains? (get e :message) "timeout"))))
    (close client))))
(scheduler-run! scheduler)
(println server-timed-out)
(println client-timed-out)
(close listener)
"#),
        &["true", "true"],
    );
}
#[test]
fn a_wrong_server_name_is_a_verification_failure() {
    expect_lines(
        run(r#"
(require [std/io :refer [tcp-listen tcp-connect tcp-accept tls-accept tls-connect
                         read-bytes close]])
(def listener (tcp-listen "127.0.0.1:0" :timeout-ms 2000))
(def address (slot-value listener :bound))
(def ca (read-bytes "ca-cert.pem"))
(def cert (read-bytes "leaf-cert.pem"))
(def key (read-bytes "leaf-key.pem"))
(def scheduler (scheduler-new))
(scheduler-spawn! scheduler (fn ()
  (try (do (close (tls-accept (tcp-accept listener :timeout-ms 2000) cert key)) nil)
    (catch any _ nil))))
(scheduler-spawn! scheduler (fn ()
  (println (try (do (close (tls-connect (tcp-connect address :timeout-ms 2000)
                                        :server-name "not-the-server.example"
                                        :roots ca))
                    false)
    (catch any e (str-contains? (get e :message) "tls-verification-failed"))))))
(scheduler-run! scheduler)
(close listener)
"#),
        &["true"],
    );
}

//! ADR-091 TCP through the production CLI and VM scheduler.

#![cfg(feature = "host-platform")]

use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

const LOOPBACK: &str = "connect=127.0.0.1:*,listen=127.0.0.1:*,accept=127.0.0.1:*";

fn run(source: &str, grants: &[&str]) -> Output {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let libs = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../libs")
        .canonicalize()
        .expect("workspace libraries");
    let dir = std::env::temp_dir().join(format!(
        "zio-tcp-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).expect("fixture directory");
    let script = dir.join("test.zio");
    std::fs::write(&script, source).expect("write TCP fixture");
    std::fs::write(dir.join("data.txt"), b"disk").expect("write disk fixture");
    let output = Command::new(env!("CARGO_BIN_EXE_zio"))
        .arg("--lib-dir")
        .arg(libs)
        .args(grants)
        .arg(script)
        .output()
        .expect("run TCP fixture");
    std::fs::remove_dir_all(dir).expect("remove TCP fixture");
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
fn loopback_tcp_parks_and_delivers_bytes_eof_and_cancellation() {
    expect_lines(
        run(
            r#"
(require [std/io :refer [tcp-listen tcp-connect tcp-accept tcp-read-chunk tcp-write-chunk
                      open-file read-chunk write-all close]])
(def listener (tcp-listen "127.0.0.1:0" :timeout-ms 2000))
(def address (slot-value listener :bound))
(def scheduler (scheduler-new))
(def adopted false)
(scheduler-spawn! scheduler (fn ()
  (tcp-accept listener :timeout-ms 2000)
  (set! adopted true)))
(scheduler-spawn! scheduler (fn ()
  (println (scheduler-wait-cancel! scheduler (first (scheduler-wait-requests scheduler))))))
(scheduler-run! scheduler)
(println adopted)
(def server-value nil)
(def client-value nil)
(def client-eof nil)
(def progress false)
(def file-value nil)
(scheduler-spawn! scheduler (fn ()
  (let ((server (tcp-accept listener :timeout-ms 2000)))
    (set! server-value (buffer->string (tcp-read-chunk server 4096)))
    (write-all server (bytes "A"))
    (close server))))
(scheduler-spawn! scheduler (fn ()
  (let ((file (open-file "data.txt" :read)))
    (set! file-value (buffer->string (read-chunk file 8)))
    (close file))))
(scheduler-spawn! scheduler (fn ()
  (set! progress true)
  (let ((client (tcp-connect address :timeout-ms 2000)))
    (scheduler-spawn! scheduler (fn () (tcp-write-chunk client (bytes "Q"))))
    (set! client-value (buffer->string (tcp-read-chunk client 4096)))
    (set! client-eof (buffer-length (tcp-read-chunk client 1)))
    (close client))))
(scheduler-run! scheduler)
(println progress)
(println server-value)
(println client-value)
(println client-eof)
(println file-value)
(scheduler-spawn! scheduler (fn ()
  (println (try (do (tcp-accept listener :timeout-ms 5) false)
    (catch any e (str-contains? (get e :message) "timeout"))))))
(scheduler-run! scheduler)
(close listener)
(println (try (do (tcp-accept listener :timeout-ms 100) false)
  (catch any e (str-contains? (get e :message) "stream-closed"))))
"#,
            &["--grant", "net", "--grant-net", LOOPBACK],
        ),
        &[
            "true", "false", "true", "Q", "A", "0", "disk", "true", "true",
        ],
    );
}

#[test]
fn tcp_listen_requires_the_coarse_grant_and_the_bound_endpoint() {
    let source = r#"
(require [std/io :refer [tcp-listen close]])
(println (try (do (close (tcp-listen "127.0.0.1:0" :timeout-ms 500)) false)
  (catch any e (str-contains? (get e :message) "capability-denied"))))
(println (try (do (close (tcp-listen "0.0.0.0:0" :timeout-ms 500)) false)
  (catch any e (str-contains? (get e :message) "capability-denied"))))
"#;
    for grants in [
        vec!["--grant", "net"],
        vec!["--grant-net", LOOPBACK],
        vec!["--grant", "net", "--grant-net", "listen=127.0.0.1:5"],
    ] {
        expect_lines(run(source, &grants), &["true", "true"]);
    }
}

#[test]
fn a_named_endpoint_resolves_and_keeps_the_numeric_grant() {
    expect_lines(
        run(
            r#"
(require [std/io :refer [tcp-listen tcp-connect tcp-accept tcp-read-chunk tcp-write-chunk close]])
(def listener (tcp-listen "127.0.0.1:0" :timeout-ms 2000))
(def port (last (str-split ":" (slot-value listener :bound))))
(def scheduler (scheduler-new))
(def answer nil)
(scheduler-spawn! scheduler (fn ()
  (let ((server (tcp-accept listener :timeout-ms 2000)))
    (tcp-write-chunk server (bytes "M"))
    (close server))))
(scheduler-spawn! scheduler (fn ()
  (let ((client (tcp-connect (str "localhost:" port) :timeout-ms 2000)))
    (tcp-write-chunk client (bytes "N"))
    (set! answer (buffer->string (tcp-read-chunk client 4096)))
    (close client))))
(scheduler-run! scheduler)
(println answer)
(close listener)
"#,
            &["--grant", "net", "--grant-net", LOOPBACK],
        ),
        &["M"],
    );
}

#[test]
fn a_named_endpoint_obeys_the_endpoint_grant() {
    let source = r#"
(require [std/io :refer [tcp-listen tcp-connect close]])
(def listener (tcp-listen "127.0.0.1:0" :timeout-ms 2000))
(def port (last (str-split ":" (slot-value listener :bound))))
(println (try (do (tcp-connect (str "localhost:" port) :timeout-ms 2000) false)
  (catch any e (str-contains? (get e :message) "resolved to"))))
(println (try (do (tcp-connect (str "localhost:" port) :timeout-ms 2000) false)
  (catch any e (and (str-contains? (get e :message) "not granted")
                    (not (str-contains? (get e :message) "resolved to"))))))
(close listener)
"#;
    // The grant covers every port but on an address the name cannot
    // resolve to: the lookup happens, then the resolved address is
    // refused.
    expect_lines(
        run(
            source,
            &[
                "--grant",
                "net",
                "--grant-net",
                "connect=192.0.2.1:*,listen=127.0.0.1:*,accept=127.0.0.1:*",
            ],
        ),
        &["true", "false"],
    );
    // The grant pins another port: no resolved address could ever be
    // granted on this port, so the name never reaches the resolver.
    expect_lines(
        run(
            source,
            &[
                "--grant",
                "net",
                "--grant-net",
                "connect=192.0.2.1:1,listen=127.0.0.1:*,accept=127.0.0.1:*",
            ],
        ),
        &["false", "true"],
    );
}

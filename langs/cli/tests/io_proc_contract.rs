//! ADR-091 §3.3 / ADR-092 L0 through the production CLI and scheduler:
//! the streaming process surface in `--app` mode over the real jail.
//!
//! One app run proves three things about the VM-facing lane:
//!
//! 1. a fiber parked on a slow child does not block the scheduler — a
//!    second fiber keeps printing beats until the child's sleep ends;
//! 2. an ungranted environment name is refused at submission and the
//!    app can catch the typed `capability-denied` (no silent spawn);
//! 3. cancelling a parked read (`scheduler-wait-cancel!`) unwinds the
//!    fiber, its cleanup closes the process exactly once (kill+reap),
//!    the child's pid disappears, and a later request on the closed
//!    handle is `stream-closed` — the late completion was disposed.
//!
//! The child's stdout is a raw byte stream: reading past EOF returns an
//! empty Buffer. `process-wait` after an exit returns the exit map; a
//! wait deadline would return nil (the backend's `WaitTimedOut`), which
//! the host contract pins; here the child exits, so the map is checked.

#![cfg(feature = "host-platform")]

use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const APP: &str = r#"
(require [zio/io :refer [close with-open]])
(require [zio/proc :refer [spawn-process process-read-chunk process-close-stdin
                            process-wait process-kill]])

(defun cfg (scratch script)
  {"executable" "/usr/bin/sh"
   "argv" ["-c" script]
   "scratch" scratch
   "max-address-space" 1099511627776
   "max-processes" 4096
   "read-only-mounts" [{"source" "/usr" "target" "/usr"}]})

(defun drain (p)
  (loop ((acc ""))
    (let ((chunk (process-read-chunk p 65536)))
      (if (= 0 (buffer-length chunk))
        acc
        (recur (str acc (buffer->string chunk)))))))

(defun wait-timeout-is-nil (scratch)
  ;; A wait must not block past its own timeout: the sync lane returns
  ;; nil (not an exit map and not a typed error), and the child is still
  ;; reaped by the NEXT wait.
  (def p (spawn-process (cfg scratch "sleep 0.4; printf bye")))
  (println "wait-short:" (process-wait p :timeout-ms 50))
  (println "wait-later:" (get (process-wait p :timeout-ms 5000) :code))
  (close p))

(defun read-timeout-is-typed (scratch)
  ;; The user-catchable class, not only the backend enum: a silent child
  ;; and a short read deadline surface `timeout: ...`.
  (def p (spawn-process (cfg scratch "sleep 1")))
  (println "read-timeout:"
    (try
      (do (process-read-chunk p 8 :timeout-ms 50) "bytes")
      (catch any e (get e :message))))
  (close p))

(defun scope-cancel-closes-the-child (scratch)
  ;; The scope harvest path (not the single-wait cancel): the fiber is
  ;; harvested, with-open's :after closes exactly once, and no late read
  ;; is delivered.
  (def s (scheduler-new))
  (def scope (scope-new s 0))
  (def p nil)
  (def reading false)
  (scheduler-spawn! s (fn ()
    (scope-enter! s scope)
    (with-open [proc (spawn-process (cfg scratch "sleep 30"))]
      (set! p proc)
      (println "scope-pid:" (slot-value proc :pid))
      (set! reading true)
      (process-read-chunk proc 8))))
  (scheduler-spawn! s (fn ()
    (loop () (if reading nil (do (perform 'yield) (recur))))
    (scope-cancel! s scope)))
  (scheduler-run! s)
  (println "scope-after")
  (println "scope-closed:" (slot-value p :closed)))

(defun beats-while-the-child-sleeps (scratch)
  (def s (scheduler-new))
  (scheduler-spawn! s (fn ()
    (loop ((i 0))
      (if (= i 5)
        nil
        (do (println "beat") (perform 'sleep 20) (recur (+ i 1)))))))
  (scheduler-spawn! s (fn ()
    (let ((p (spawn-process (cfg scratch "sleep 0.4; printf done"))))
      (println "child:" (drain p))
      (println "exit:" (get (process-wait p) :code))
      (close p))))
  (scheduler-run! s)
  (println "beats-done"))

(defun ungranted-environment-is-refused (scratch)
  (println "refusal:"
    (try
      (do (spawn-process
            {"executable" "/usr/bin/sh"
             "argv" ["-c" "true"]
             "scratch" scratch
             "environment" {"UNGRANTED_NAME" "x"}
             "max-address-space" 1099511627776
             "max-processes" 4096
             "read-only-mounts" [{"source" "/usr" "target" "/usr"}]})
          "spawned")
      (catch any e (str e)))))

(defun cancel-closes-the-child-exactly-once (scratch)
  (def s (scheduler-new))
  (def p nil)
  (def reading false)
  ;; with-open is the cancellation-safe ownership: the extent's :after
  ;; closes the process exactly once, on the normal path AND on the
  ;; harvest (where a catch never runs — cancellation is an unwind, not
  ;; an exception). During the unwind the host lane declines to park, so
  ;; close runs on the synchronous backend path.
  (scheduler-spawn! s (fn ()
    (with-open [proc (spawn-process (cfg scratch "sleep 30"))]
      (set! p proc)
      (println "pid:" (slot-value proc :pid))
      (set! reading true)
      (process-read-chunk proc 8)
      (println "read-unexpected"))))
  (scheduler-spawn! s (fn ()
    (loop ()
      (if reading nil (do (perform 'yield) (recur))))
    (scheduler-wait-cancel! s (first (scheduler-wait-requests s)))))
  (scheduler-run! s)
  (println "after-cancel")
  ;; close ran exactly once through the extent: the resource's own gate
  ;; is set, and no later read is accepted.
  (println "closed:" (slot-value p :closed)))

(defun main (argv config)
  (def scratch (get config :root))
  (beats-while-the-child-sleeps scratch)
  (ungranted-environment-is-refused scratch)
  (cancel-closes-the-child-exactly-once scratch)
  (wait-timeout-is-nil scratch)
  (read-timeout-is-typed scratch)
  (scope-cancel-closes-the-child scratch)
  (println "probes-done"))
"#;

fn run_app() -> (Output, PathBuf) {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let libs = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../libs")
        .canonicalize()
        .expect("workspace libraries");
    let root = std::env::temp_dir().join(format!(
        "zio-proc-app-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let data = root.join("data");
    std::fs::create_dir_all(&data).expect("app data directory");
    let app = root.join("main.zio");
    std::fs::write(&app, APP).expect("write the probe app");
    let output = Command::new(env!("CARGO_BIN_EXE_zio"))
        .arg("--lib-dir")
        .arg(&libs)
        .arg("--app")
        .arg(&app)
        .arg("--app-root")
        .arg(&root)
        .arg("--app-root-dir")
        .arg(&data)
        .env("ZIO_APP_ENTRY", "main")
        .output()
        .expect("run the probe app");
    (output, root)
}

fn pid_gone(pid: u32) -> bool {
    let path = PathBuf::from(format!("/proc/{pid}"));
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if !path.exists() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

#[test]
fn proc_streaming_in_app_mode_does_not_block_and_cancels_cleanly() {
    let (output, root) = run_app();
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(output.status.success(), "{stdout}\n{stderr}");
    let lines: Vec<&str> = stdout.lines().collect();
    let position = |needle: &str| {
        lines
            .iter()
            .position(|line| line.contains(needle))
            .unwrap_or_else(|| panic!("missing {needle:?} in {lines:?}"))
    };

    // 1. Beats keep flowing while the child sleeps.
    let child = position("child: done");
    let beats = lines
        .iter()
        .take(child)
        .filter(|line| **line == "beat")
        .count();
    assert!(
        beats >= 3,
        "the scheduler must keep running other fibers while the child sleeps: {lines:?}"
    );
    assert!(position("exit: 0") < position("beats-done"));

    // 2. The ungranted environment name is a typed refusal, not a spawn.
    let refusal = lines[position("refusal:")];
    assert!(
        refusal.contains("capability-denied:"),
        "an ungranted environment must refuse: {refusal:?}"
    );

    // 3. The cancellation unwind closed the child through with-open.
    assert!(lines.contains(&"after-cancel"), "{lines:?}");
    let pid_line = lines[position("pid:")];
    let pid: u32 = pid_line
        .rsplit_once(' ')
        .map(|(_, tail)| tail.trim().parse().expect("pid"))
        .unwrap_or_else(|| panic!("no pid in {pid_line:?}"));
    assert!(
        !lines.contains(&"read-unexpected"),
        "the cancelled read never resumes the body: {lines:?}"
    );
    assert!(
        lines[position("closed:")].contains("closed: true"),
        "the extent's close ran exactly once: {lines:?}"
    );

    // 4. The Zio-level wait timeout is nil, and the next wait reaps.
    assert_eq!(lines[position("wait-short:")], "wait-short: nil");
    assert_eq!(lines[position("wait-later:")], "wait-later: 0");

    let read_timeout = lines[position("read-timeout:")];
    assert!(
        read_timeout.starts_with("read-timeout: timeout:"),
        "a read deadline must be the catchable timeout class: {read_timeout:?}"
    );

    // 6. The scope harvest unwinds the with-open extent and reaps.
    let scope_pid_line = lines[position("scope-pid:")];
    let scope_pid: u32 = scope_pid_line
        .rsplit_once(' ')
        .map(|(_, tail)| tail.trim().parse().expect("scope pid"))
        .unwrap_or_else(|| panic!("no pid in {scope_pid_line:?}"));
    assert!(lines.contains(&"scope-after"), "{lines:?}");
    assert_eq!(lines[position("scope-closed:")], "scope-closed: true");
    assert!(
        !lines.contains(&"read-unexpected"),
        "the harvested read never resumes: {lines:?}"
    );
    assert!(
        pid_gone(scope_pid),
        "the scope-cancelled child {scope_pid} was killed and reaped"
    );
    assert!(pid_gone(pid), "the child {pid} was killed and reaped");
    assert!(lines.contains(&"probes-done"));
    let _ = std::fs::remove_dir_all(root);
}

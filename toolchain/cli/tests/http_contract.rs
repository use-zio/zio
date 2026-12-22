//! HTTP/1.1 streaming client and server (`libs/std/src/http.zio`) through the
//! production CLI: loopback sockets, the VM scheduler, and real fibers.

#![cfg(feature = "host-platform")]

use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

const LOOPBACK: &str = "connect=127.0.0.1:*,listen=127.0.0.1:*,accept=127.0.0.1:*";

/// Test-only TLS fixtures (`contribs/native/host/tests/fixtures/tls/README.md`):
/// a local test CA, a leaf for `localhost`/`127.0.0.1`, and an unrelated CA.
const TLS_FIXTURES: &str = "../../contribs/native/host/tests/fixtures/tls";
const TLS_FILES: [&str; 4] = [
    "ca-cert.pem",
    "leaf-cert.pem",
    "leaf-key.pem",
    "other-ca-cert.pem",
];

fn run(source: &str) -> Output {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let libs = root
        .join("../../libs")
        .canonicalize()
        .expect("workspace libraries");
    assert!(
        libs.join("std/src/http.zio").exists(),
        "std/http user library missing at {}",
        libs.join("std/src/http.zio").display()
    );
    let dir = std::env::temp_dir().join(format!(
        "zio-http-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).expect("fixture directory");
    // The script's authorization root is this directory, so the PEM fixtures
    // must live beside it for `slurp-bytes` to reach them.
    let tls = root.join(TLS_FIXTURES);
    for name in TLS_FILES {
        std::fs::copy(tls.join(name), dir.join(name)).expect("copy TLS fixture");
    }
    let script = dir.join("test.zio");
    std::fs::write(&script, source).expect("write HTTP fixture");
    let output = Command::new(env!("CARGO_BIN_EXE_zio"))
        .arg("--lib-dir")
        .arg(libs)
        .args(["--grant", "net", "--grant-net", LOOPBACK])
        .arg(script)
        .output()
        .expect("run HTTP fixture");
    std::fs::remove_dir_all(dir).expect("remove HTTP fixture");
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

/// Shared script prologue: the io/http imports, the ephemeral loopback port
/// helper, and the scheduler that drives the server and every client fiber.
const PROLOGUE: &str = r#"
(require [std/io :refer [write-all close seek slurp-bytes MemoryStream
                         tcp-connect tcp-listen tcp-accept tls-accept
                         tcp-read-chunk tcp-write-chunk]])
(require [std/http :refer [http-listen http-accept http-respond http-serve http-request]])
;; 正文读取走普通函数面：泛型方法体经嵌套调用时无法在纤程里停车。
(require [std/http :refer [http-read-chunk] :rename {http-read-chunk read-chunk}])
(defun port-of (l) (last (str-split ":" (slot-value l :bound))))
(defun read-all (sock)
  (loop ((acc ""))
    (let ((chunk (tcp-read-chunk sock 4096)))
      (if (= 0 (buffer-length chunk))
        acc
        (recur (str acc (buffer->string chunk)))))))
(def sched (scheduler-new))
"#;

// ── 1. Buffer request body echo: status, header and body round-trip ──────

#[test]
fn buffer_body_echo_round_trips_status_headers_and_body() {
    expect_lines(
        run(&format!(
            r#"{PROLOGUE}
(def listener (http-listen "127.0.0.1:0"))
(def url (str "http://127.0.0.1:" (port-of listener) "/echo"))
(scheduler-spawn! sched (fn ()
  (http-serve listener
    (fn (pair)
      (let* ((req (get pair :request))
             (conn (get pair :connection))
             (body (read-chunk (get req :body) 65536)))
        (http-respond conn 201
                      :headers {{"x-echo" (get (get req :headers) "x-test")
                                "content-type" "text/plain"}}
                      :body body))))))
(scheduler-spawn! sched (fn ()
  (let* ((r (http-request "POST" url
                         :headers {{"x-test" "round-trip"}}
                         :body (bytes "hello http")))
         (b (get r :body)))
    (println (get r :status))
    (println (get r :reason))
    (println (get r :version))
    (println (get (get r :headers) "x-echo" "?"))
    (println (buffer->string (read-chunk b 65536)))
    (println (buffer-length (read-chunk b 65536)))
    (close b)
    (close listener))))
(scheduler-run! sched)
(println "done")
"#
        )),
        &[
            "201",
            "Created",
            "HTTP/1.1",
            "round-trip",
            "hello http",
            "0",
            "done",
        ],
    );
}

// ── 2. Chunked request body and chunked response body ────────────────────

#[test]
fn chunked_request_and_response_bodies_stream_both_ways() {
    expect_lines(
        run(&format!(
            r#"{PROLOGUE}
(def listener (http-listen "127.0.0.1:0"))
(def url (str "http://127.0.0.1:" (port-of listener) "/chunked"))
(def seen nil)
(scheduler-spawn! sched (fn ()
  (http-serve listener
    (fn (pair)
      (let* ((req (get pair :request))
             (conn (get pair :connection))
             (body (get req :body))
             (wire (get (get req :headers) "transfer-encoding" "?"))
             (head (read-chunk body 4))
             (tail (read-chunk body 65536))
             (all (str (buffer->string head) (buffer->string tail)))
             (out (make-instance MemoryStream)))
        (set! seen (str wire "|" all))
        (write-all out (bytes all))
        (seek out 0 :start)
        (http-respond conn 200 :body out))))))
(scheduler-spawn! sched (fn ()
  (let ((src (make-instance MemoryStream)))
    (write-all src (bytes "streamed request body"))
    (seek src 0 :start)
    (let* ((r (http-request "POST" url :body src))
           (b (get r :body))
           (wire (get (get r :headers) "transfer-encoding" "?"))
           (text (buffer->string (read-chunk b 65536)))
           (eof (buffer-length (read-chunk b 65536))))
      (println (get r :status))
      (println (str wire "|" text "|" eof))
      (close b)
      (close listener)))))
(scheduler-run! sched)
(println seen)
(println "done")
"#
        )),
        &[
            "200",
            "chunked|streamed request body|0",
            "chunked|streamed request body",
            "done",
        ],
    );
}

// ── 3. A slow streamed client does not block a concurrent request ────────

#[test]
fn a_slow_streamed_client_does_not_block_a_concurrent_request() {
    expect_lines(
        run(&format!(
            r#"{PROLOGUE}
(def listener (http-listen "127.0.0.1:0"))
(def port (port-of listener))
(def addr (str "127.0.0.1:" port))
(def url (str "http://" addr "/slow"))
(def order [])
(scheduler-spawn! sched (fn ()
  (http-serve listener
    (fn (pair)
      (let* ((req (get pair :request))
             (conn (get pair :connection))
             (total 0))
        (loop ()
          (let ((chunk (read-chunk (get req :body) 4096)))
            (if (= 0 (buffer-length chunk))
              nil
              (do (set! total (+ total (buffer-length chunk))) (recur)))))
        (http-respond conn 200 :body (number->string total)))))))
(scheduler-spawn! sched (fn ()
  (let* ((sock (tcp-connect addr))
         (head (str "POST /slow HTTP/1.1\r\nHost: " addr
                   "\r\nContent-Length: 4096\r\nConnection: close\r\n\r\n")))
    (tcp-write-chunk sock (bytes head))
    (tcp-write-chunk sock (bytes (buffer->string (bytes 2048))))
    (perform 'sleep 80)
    (tcp-write-chunk sock (bytes (buffer->string (bytes 2048))))
    (let ((resp (read-all sock)))
      (set! order (vector-conj order "slow"))
      (println (str-contains? resp "4096")))
    (close sock))))
(scheduler-spawn! sched (fn ()
  (let* ((r (http-request "POST" url :body (bytes "quick")))
         (b (get r :body)))
    (set! order (vector-conj order "fast"))
    (println (get r :status))
    (println (buffer->string (read-chunk b 64)))
    (close b))))
(scheduler-spawn! sched (fn ()
  (perform 'sleep 400)
  (close listener)))
(scheduler-run! sched)
(println (get order 0))
(println (get order 1))
"#
        )),
        &["200", "5", "true", "fast", "slow"],
    );
}

// ── 4. Header and body limits are typed refusals ─────────────────────────

#[test]
fn header_and_body_limits_are_typed_refusals() {
    expect_lines(
        run(&format!(
            r#"{PROLOGUE}
(def listener (http-listen "127.0.0.1:0" :max-header-bytes 256 :max-body-bytes 16))
(def port (port-of listener))
(def addr (str "127.0.0.1:" port))
(scheduler-spawn! sched (fn ()
  (http-serve listener
    (fn (pair)
      (let* ((req (get pair :request))
             (conn (get pair :connection))
             (body (read-chunk (get req :body) 65536)))
        (http-respond conn 200 :body body))))))
(scheduler-spawn! sched (fn ()
  (let* ((sock (tcp-connect addr))
         (big (str "GET / HTTP/1.1\r\nHost: " addr "\r\nX-Pad: "
                  (buffer->string (bytes 400)) "\r\n\r\n")))
    (tcp-write-chunk sock (bytes big))
    (let ((resp (buffer->string (tcp-read-chunk sock 512))))
      (println (str-starts-with? resp "HTTP/1.1 431")))
    (close sock))))
(scheduler-spawn! sched (fn ()
  (let* ((r (http-request "POST" (str "http://" addr "/big")
                         :body (bytes (buffer->string (bytes 64)))))
         (b (get r :body)))
    (println (get r :status))
    (close b)
    (let* ((ok (http-request "POST" (str "http://" addr "/small") :body (bytes "1234")))
           (ob (get ok :body)))
      (println (get ok :status))
      (println (buffer->string (read-chunk ob 16)))
      (close ob)
      (close listener)))))
(scheduler-run! sched)
(println "done")
"#
        )),
        &["true", "413", "200", "1234", "done"],
    );
}

// ── 5. Keep-alive: two requests on one connection, then close ────────────

#[test]
fn keep_alive_serves_two_requests_on_one_connection_then_closes() {
    expect_lines(
        run(&format!(
            r#"{PROLOGUE}
(def listener (http-listen "127.0.0.1:0"))
(def port (port-of listener))
(def addr (str "127.0.0.1:" port))
(def served 0)
(scheduler-spawn! sched (fn ()
  (http-serve listener
    (fn (pair)
      (let* ((req (get pair :request))
             (conn (get pair :connection)))
        (set! served (+ served 1))
        (http-respond conn 200 :body (str "body-" (number->string served))))))))
(scheduler-spawn! sched (fn ()
  (let* ((sock (tcp-connect addr))
         (one (str "GET /a HTTP/1.1\r\nHost: " addr "\r\n\r\n"))
         (two (str "GET /b HTTP/1.1\r\nHost: " addr
                  "\r\nConnection: close\r\n\r\n")))
    (tcp-write-chunk sock (bytes one))
    (tcp-write-chunk sock (bytes two))
    (let ((resp (read-all sock)))
      (println (count (str-split "HTTP/1.1 200" resp)))
      (println (str-contains? resp "body-1"))
      (println (str-contains? resp "body-2")))
    (close sock)
    (close listener))))
(scheduler-run! sched)
(println served)
(println "done")
"#
        )),
        &["3", "true", "true", "2", "done"],
    );
}

// ── 6. Malformed request: a 400 response, the listener keeps serving ─────

#[test]
fn malformed_request_gets_400_and_the_listener_keeps_serving() {
    expect_lines(
        run(&format!(
            r#"{PROLOGUE}
(def listener (http-listen "127.0.0.1:0"))
(def port (port-of listener))
(def addr (str "127.0.0.1:" port))
(scheduler-spawn! sched (fn ()
  (http-serve listener
    (fn (pair)
      (http-respond (get pair :connection) 200 :body "ok")))))
(scheduler-spawn! sched (fn ()
  (let ((sock (tcp-connect addr)))
    (tcp-write-chunk sock (bytes "BOGUS\r\n\r\n"))
    (let ((resp (buffer->string (tcp-read-chunk sock 512))))
      (println (str-starts-with? resp "HTTP/1.1 400")))
    (close sock))))
(scheduler-spawn! sched (fn ()
  (let* ((r (http-request "GET" (str "http://" addr "/ok")))
         (b (get r :body)))
    (println (get r :status))
    (println (buffer->string (read-chunk b 16)))
    (close b)
    (close listener))))
(scheduler-run! sched)
(println "done")
"#
        )),
        &["true", "200", "ok", "done"],
    );
}

// ── 7. https: fixture CA verification, then an untrusted root ────────────

#[test]
fn https_verifies_against_given_roots_and_refuses_untrusted_ones() {
    expect_lines(
        run(&format!(
            r#"{PROLOGUE}
(def listener (tcp-listen "127.0.0.1:0"))
(def addr (str "127.0.0.1:" (port-of listener)))
(def url (str "https://" addr "/tls"))
(def cert (slurp-bytes "leaf-cert.pem"))
(def key (slurp-bytes "leaf-key.pem"))
(def ca (slurp-bytes "ca-cert.pem"))
(def other (slurp-bytes "other-ca-cert.pem"))
;; Hand-rolled TLS server: tcp-accept then tls-accept (http-serve accepts in
;; cleartext). One fixed response per handshake; the refused handshake is
;; swallowed so the accept loop keeps its own contract.
(scheduler-spawn! sched (fn ()
  (loop ((n 0))
    (if (= n 2)
      nil
      (do
        (try
          (let* ((sock (tcp-accept listener))
                 (tls (tls-accept sock cert key)))
            (loop ((acc ""))
              (if (str-contains? acc "\r\n\r\n")
                nil
                (recur (str acc (buffer->string (tcp-read-chunk tls 4096))))))
            (tcp-write-chunk tls (bytes (str "HTTP/1.1 200 OK\r\nContent-Length: 5\r\n"
                                             "Connection: close\r\n\r\nhello")))
            (close tls))
          (catch any e nil))
        (recur (+ n 1)))))))
(scheduler-spawn! sched (fn ()
  (let* ((r (http-request "GET" url :roots ca))
         (b (get r :body)))
    (println (get r :status))
    (println (buffer->string (read-chunk b 64)))
    (close b)
    (let ((message (try (do (http-request "GET" url :roots other) "no-error")
                       (catch any e (get e :message)))))
      (println (str-contains? message "tls-verification-failed")))
    (close listener))))
(scheduler-run! sched)
(println "done")
"#
        )),
        &["200", "hello", "true", "done"],
    );
}

// ── 8. Client body cap: typed refusal, disable, then service continues ───

#[test]
fn client_body_cap_refuses_oversize_and_nil_disables_it() {
    expect_lines(
        run(&format!(
            r#"{PROLOGUE}
(def listener (http-listen "127.0.0.1:0"))
(def url (str "http://127.0.0.1:" (port-of listener)))
(scheduler-spawn! sched (fn ()
  (http-serve listener
    (fn (pair)
      (let* ((req (get pair :request))
             (conn (get pair :connection)))
        (if (= (get req :path) "/big")
          (http-respond conn 200 :body (bytes (buffer->string (bytes 64))))
          (http-respond conn 200 :body "tiny")))))))
(scheduler-spawn! sched (fn ()
  (let ((message (try
                  (do (let ((b (get (http-request "GET" (str url "/big")
                                                 :max-body-bytes 16)
                                   :body)))
                        (buffer->string (read-chunk b 1024)))
                      "no-error")
                  (catch any e (get e :message)))))
    (println (str-contains? message "http-body-too-large")))
  (let* ((r (http-request "GET" (str url "/big") :max-body-bytes nil))
         (b (get r :body)))
    (println (get r :status))
    (println (buffer-length (read-chunk b 1024)))
    (close b))
  (let* ((s (http-request "GET" (str url "/small")))
         (sb (get s :body)))
    (println (get s :status))
    (println (buffer->string (read-chunk sb 16)))
    (close sb)
    (close listener))))
(scheduler-run! sched)
(println "done")
"#
        )),
        &["true", "200", "64", "200", "tiny", "done"],
    );
}

// ── 9. HTTP/1.0 request: the response body is close-delimited ────────────

#[test]
fn http_1_0_response_body_is_close_delimited() {
    expect_lines(
        run(&format!(
            r#"{PROLOGUE}
(def listener (http-listen "127.0.0.1:0"))
(def port (port-of listener))
(def addr (str "127.0.0.1:" port))
(scheduler-spawn! sched (fn ()
  (http-serve listener
    (fn (pair)
      (let* ((conn (get pair :connection))
             (out (make-instance MemoryStream)))
        (write-all out (bytes "body10"))
        (seek out 0 :start)
        (http-respond conn 200 :body out))))))
(scheduler-spawn! sched (fn ()
  (let ((sock (tcp-connect addr)))
    (tcp-write-chunk sock (bytes "GET / HTTP/1.0\r\n\r\n"))
    (let ((resp (read-all sock)))
      (println (str-starts-with? resp "HTTP/1.0 200"))
      (println (str-contains? resp "body10"))
      (println (not (str-contains? resp "content-length")))
      (println (not (str-contains? resp "transfer-encoding"))))
    (close sock)
    (close listener))))
(scheduler-run! sched)
(println "done")
"#
        )),
        &["true", "true", "true", "true", "done"],
    );
}

// ── 10. HEAD and 204 responses carry no body to wait for ─────────────────

#[test]
fn head_and_204_responses_do_not_wait_for_a_body() {
    expect_lines(
        run(&format!(
            r#"{PROLOGUE}
(def listener (http-listen "127.0.0.1:0"))
(def url (str "http://127.0.0.1:" (port-of listener)))
(scheduler-spawn! sched (fn ()
  (http-serve listener
    (fn (pair)
      (let* ((req (get pair :request))
             (conn (get pair :connection)))
        (if (= (get req :path) "/204")
          (http-respond conn 204)
          (http-respond conn 200 :body "ignored")))))))
(scheduler-spawn! sched (fn ()
  (let* ((h (http-request "HEAD" (str url "/head")))
         (hb (get h :body)))
    (println (get h :status))
    (println (buffer-length (read-chunk hb 16)))
    (close hb))
  (let* ((n (http-request "GET" (str url "/204")))
         (nb (get n :body)))
    (println (get n :status))
    (println (buffer-length (read-chunk nb 16)))
    (close nb)
    (close listener))))
(scheduler-run! sched)
(println "done")
"#
        )),
        &["200", "0", "204", "0", "done"],
    );
}

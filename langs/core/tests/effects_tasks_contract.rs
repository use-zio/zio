//! ADR-027 / TASK-31 AC #5 + TASK-31.4 + TASK-31.5 contract tests:
//! - TASK-31.4: No mutual recursion on read-only IOStream (`write-chunk`/`write-all`),
//!   short-write non-resubmission, `finish` terminal state across `MemoryStream`,
//!   `BufferedStream`, `UTF8Stream`, `TCPSocket`, `FileStream`, duplex read independence,
//!   and `StreamFinish` handler observability.
//! - TASK-31.5: Real scheduler (`future-call`) + real independent VM (`vm--run-isolated`)
//!   with separate heap & zero parent globals, rejecting parent closures/sync `chan`/active handles,
//!   capacity-1 `Mailbox` bounded reference compaction, timeout & `nil` vs `:closed`,
//!   reentrant-safe single terminal cancellation ownership, and hygienic `with-tasks`.

use std::path::PathBuf;
use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::bytecode;
use zio_core::value::Value;

struct Ac5Harness {
    ctx: zio_core::context::EvalContext,
}

impl Ac5Harness {
    fn new() -> Self {
        let libs_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../libs");
        let roots = ModuleRoots::new(vec![libs_dir]).expect("libs module roots");
        let ctx = bootstrap::language_context(roots).expect("language context");
        bytecode::run_source(
            &ctx,
            "ac5-init.zio",
            "(require [std/io :refer [IOStream MemoryStream BufferedStream UTF8Stream TCPSocket FileStream StreamFlush StreamFinish with-open read-chunk read-into! write-chunk write-all flush finish close]])\n(require [std/tasks :as tasks])",
        )
        .expect("require std/io and std/tasks");
        Self { ctx }
    }

    fn eval(&self, src: &str) -> Value {
        bytecode::run_source(&self.ctx, "ac5-test.zio", src)
            .unwrap_or_else(|e| panic!("VM eval failed:\n{src}\nerror: {e}"))
    }

    fn eval_err(&self, src: &str) -> String {
        match bytecode::run_source(&self.ctx, "ac5-err.zio", src) {
            Ok(v) => panic!("expected error, got {v:?} for:\n{src}"),
            Err(e) => format!("{e}"),
        }
    }
}

#[test]
fn task31_4_stream_no_mutual_recursion_and_write_terminal_state() {
    let h = Ac5Harness::new();

    // 1. Read-only IOStream subclass: write-chunk & write-all immediately report unsupported (no stack overflow!)
    let e_ro_chunk = h.eval_err(
        r#"
        (defclass ReadOnlyTestStream IOStream ())
        (let ((s (make-instance ReadOnlyTestStream)))
          (write-chunk s (bytes [1 2]) 0 2))
        "#,
    );
    assert!(
        e_ro_chunk.contains("does not support writing"),
        "{e_ro_chunk}"
    );

    let e_ro_all = h.eval_err(
        r#"
        (let ((s (make-instance ReadOnlyTestStream)))
          (write-all s (bytes [1 2])))
        "#,
    );
    assert!(e_ro_all.contains("does not support writing"), "{e_ro_all}");

    // 2. Empty write on read-only stream returns 0 without error
    let empty_w = h.eval(
        r#"
        (let ((s (make-instance ReadOnlyTestStream)))
          [(write-chunk s (bytes [1 2]) 1 1)
           (write-all s (bytes []))])
        "#,
    );
    assert_eq!(format!("{empty_w}"), "[0 0]");

    // 3. MemoryStream, BufferedStream, UTF8Stream: finish drains & locks all write entrypoints,
    //    while duplex MemoryStream read-end stays independently readable!
    let streams_res = h.eval(
        r#"
        (let* ((mem (make-instance MemoryStream))
               (buf (make-instance BufferedStream :inner mem :size 16)))
          (write-all buf (bytes "hello"))
          (flush buf)
          (write-chunk buf (bytes "!") 0 1)
          (finish buf)
          (let* ((w1 (try (write-all buf (bytes "x")) (catch any _ :buf-finished)))
                 (w2 (try (write-chunk buf (bytes "x") 0 1) (catch any _ :buf-chunk-finished)))
                 (w3 (try (write-all mem (bytes "x")) (catch any _ :mem-finished)))
                 (read-back (buffer->string (read-chunk mem 16))))
            [w1 w2 w3 read-back]))
        "#,
    );
    assert_eq!(
        format!("{streams_res}"),
        "[:buf-finished :buf-chunk-finished :mem-finished \"hello!\"]"
    );

    // 4. UTF8Stream finish locks write-all and write-chunk
    let utf8_res = h.eval(
        r#"
        (let* ((mem (make-instance MemoryStream))
               (u (make-instance UTF8Stream :inner mem)))
          (write-all u "ok")
          (finish u)
          [(try (write-all u "more") (catch any _ :utf8-finished))
           (try (write-chunk u (bytes "x") 0 1) (catch any _ :utf8-chunk-finished))
           (buffer->string (read-chunk mem 8))])
        "#,
    );
    assert_eq!(
        format!("{utf8_res}"),
        "[:utf8-finished :utf8-chunk-finished \"ok\"]"
    );

    // 5. TCPSocket and FileStream finish perform observable StreamFinish effect and lock writes
    let tcp_file_res = h.eval(
        r#"
        (let ((events []))
          (handle
            (let ((sock (make-instance TCPSocket :handle :fake-tcp-handle :peer "127.0.0.1:80"))
                  (f (make-instance FileStream :handle :fake-file-handle :path "/tmp/demo")))
              (finish sock)
              (finish f)
              (let ((tw (try (write-all sock (bytes [1])) (catch any _ :tcp-finished)))
                    (fw (try (write-all f (bytes [1])) (catch any _ :file-finished))))
                [events tw fw]))
            (StreamFlush (op)
              (set! events (conj events :flush))
              (resume nil))
            (StreamFinish (op)
              (set! events (conj events :finish))
              (resume nil))))
        "#,
    );
    assert_eq!(
        format!("{tcp_file_res}"),
        "[[:finish :flush :finish] :tcp-finished :file-finished]"
    );
}

#[test]
fn ac5_streams_tasks_isolation_and_mailbox_contract() {
    let h = Ac5Harness::new();

    // 1. read-into!: empty read (0 :ok), short read (2 :ok), EOF (0 :eof), untouched sentinels, OOB rejected before touching stream
    let read_res = h.eval(
        r#"
        (let ((dst (bytes [9 9 9 9 9])))
          (with-open [s (make-instance MemoryStream)]
            (write-all s (bytes [1 2]))
            (let* ((r0 (multiple-value-list (read-into! s dst 1 1)))
                   (r1 (multiple-value-list (read-into! s dst 1 4)))
                   (r2 (multiple-value-list (read-into! s dst 1 4))))
              [r0 r1 r2
               [(buffer-get dst 0) (buffer-get dst 1) (buffer-get dst 2) (buffer-get dst 3) (buffer-get dst 4)]])))
        "#,
    );
    let read_str = format!("{read_res}");
    assert!(read_str.contains("(0 :ok)"), "{read_str}");
    assert!(read_str.contains("(2 :ok)"), "{read_str}");
    assert!(read_str.contains("(0 :eof)"), "{read_str}");
    assert!(read_str.contains("[9 1 2 9 9]"), "{read_str}");

    let e_oob = h.eval_err(
        r#"(with-open [s (make-instance MemoryStream)] (read-into! s (bytes [1 2]) 0 5))"#,
    );
    assert!(e_oob.contains("out-of-bounds"), "{e_oob}");

    let e_ro = h.eval_err(
        r#"(with-open [s (make-instance MemoryStream)] (read-into! s (with-buffer (b) (append! b (bytes [1 2]))) 0 2))"#,
    );
    assert!(e_ro.contains("mutable Buffer"), "{e_ro}");

    // 2. Short-write sink: accepts max 2 bytes/call -> write-all never re-submits already-written prefix;
    //    finish is separate from close; early close + with-open exit only releases once!
    let write_res = h.eval(
        r#"
        (defclass ShortSink IOStream
          ((max-per-write :init 2)
           (received :arg nil :init [])
           (calls :arg nil :init [])
           (release-count :arg nil :init 0)))
        (defmethod write-chunk ((s ShortSink) src start end)
          (if (slot-value s :closed) (error 'StreamClosed "closed") nil)
          (if (slot-value s :finished) (error 'StreamClosed "finished") nil)
          (if (= start end)
            0
            (let* ((avail (- end start))
                   (cap (slot-value s :max-per-write))
                   (n (if (< avail cap) avail cap)))
              (set-slot! s :calls (conj (slot-value s :calls) [start (+ start n)]))
              (let ((chunk (loop ((i 0) (acc (slot-value s :received)))
                             (if (>= i n)
                               acc
                               (recur (+ i 1) (conj acc (decode src :u8 (+ start i))))))))
                (set-slot! s :received chunk)
                n))))
        (defmethod close ((s ShortSink))
          (if (slot-value s :closed)
            nil
            (do (set-slot! s :closed true)
                (set-slot! s :release-count (+ (slot-value s :release-count) 1))
                nil)))

        (let ((sink (make-instance ShortSink :max-per-write 2)))
          (with-open [st sink]
            (let ((written (write-all st (bytes [10 20 30 40 50]))))
              (finish st)
              (let ((fin-before-close (slot-value st :finished))
                    (closed-after-finish (slot-value st :closed)))
                (close st)
                [written
                 (slot-value st :received)
                 (slot-value st :calls)
                 fin-before-close
                 closed-after-finish])))
          [(slot-value sink :received)
           (slot-value sink :calls)
           (slot-value sink :finished)
           (slot-value sink :closed)
           (slot-value sink :release-count)])
        "#,
    );
    let write_str = format!("{write_res}");
    assert!(write_str.contains("[10 20 30 40 50]"), "{write_str}");
    assert!(write_str.contains("[[0 2] [2 4] [4 5]]"), "{write_str}");
    assert!(write_str.contains("true true 1"), "{write_str}");

    // 3. Clocks: now-ms > 0 and monotonic-ms is non-decreasing
    let clk = h.eval(
        r#"
        (let* ((t0 (monotonic-ms))
               (w (now-ms))
               (t1 (monotonic-ms)))
          [(> w 0) (>= t1 t0)])
        "#,
    );
    assert_eq!(
        clk,
        Value::Vector(std::sync::Arc::new(im::vector![
            Value::Boolean(true),
            Value::Boolean(true),
        ]))
    );

    // 4. Mailbox: distinguishes nil vs closed, timeout on empty/full, AND capacity-1 compaction
    //    (repeated send/receive keeps retained items vector bounded to 0/1).
    let mb_res = h.eval(
        r#"
        (let ((mb1 (tasks/make-mailbox 1)))
          (loop ((i 0))
            (if (>= i 200)
              nil
              (do (tasks/send mb1 i)
                  (tasks/receive mb1)
                  (recur (+ i 1)))))
          (let* ((retained (tasks/mailbox-len mb1))
                 (empty-to (multiple-value-list (tasks/receive mb1 {:timeout-ms 1})))
                 (_ (tasks/send mb1 nil))
                 (full-to (tasks/send mb1 99 {:timeout-ms 1}))
                 (_ (tasks/close-mailbox mb1))
                 (r1 (multiple-value-list (tasks/receive mb1)))
                 (r2 (multiple-value-list (tasks/receive mb1))))
            [retained empty-to full-to r1 r2]))
        "#,
    );
    assert_eq!(
        format!("{mb_res}"),
        "[0 (nil :timeout) :timeout (nil :ok) (nil :closed)]"
    );

    // 5. Real scheduler (:same-vm) + real independent VM (:isolation :vm):
    //    isolated VM executes arbitrary Zio code on a separate heap and cannot see parent globals!
    let vm_res = h.eval(
        r#"
        (def *parent-secret* 999)
        (let* ((x 40)
               (same-val (tasks/with-tasks [scope]
                           (tasks/await (tasks/spawn scope (fn () (+ x 2))))))
               (iso-val (tasks/with-tasks [scope :isolation :vm]
                          (tasks/await
                            (tasks/spawn scope
                              {:code "(+ (get *task-payload* :a) (* (get *task-payload* :b) 2))"
                               :payload {:a 10 :b 16}}))))
               (iso-no-parent
                 (tasks/with-tasks [scope :isolation :vm]
                   (tasks/await
                     (tasks/spawn scope
                       {:code "(try *parent-secret* (catch any _ :isolated-heap))"
                        :payload nil})))))
          [same-val iso-val iso-no-parent])
        "#,
    );
    assert_eq!(format!("{vm_res}"), "[42 42 :isolated-heap]");

    // Isolated VM rejects parent closures, sync chan, active IOStream, and foreign handles
    let e_iso_closure = h.eval_err(
        r#"
        (let ((x 1))
          (tasks/with-tasks [scope :isolation :vm]
            (tasks/spawn scope (fn () (+ x 1)))))
        "#,
    );
    assert!(
        e_iso_closure.contains("rejects parent closure"),
        "{e_iso_closure}"
    );

    let e_iso_chan = h.eval_err(
        r#"
        (let ((ch (chan 1)))
          (tasks/with-tasks [scope :isolation :vm]
            (tasks/spawn scope {:code "1" :payload ch})))
        "#,
    );
    assert!(
        e_iso_chan.contains("rejects active concurrency/channel"),
        "{e_iso_chan}"
    );

    let e_iso_stream = h.eval_err(
        r#"
        (with-open [s (make-instance MemoryStream)]
          (tasks/with-tasks [scope :isolation :vm]
            (tasks/spawn scope {:code "1" :payload s})))
        "#,
    );
    assert!(
        e_iso_stream.contains("rejects active IOStream"),
        "{e_iso_stream}"
    );

    let e_iso_fh = h.eval_err(
        r#"
        (tasks/with-tasks [scope :isolation :vm]
          (tasks/spawn scope {:code "1" :payload {:zbw/type :foreign-handle :session-id 1 :slot-id 0 :generation 1}}))
        "#,
    );
    assert!(
        e_iso_fh.contains("rejects active foreign resource"),
        "{e_iso_fh}"
    );

    // 6. Reentrancy-safe single terminal ownership on cancel + hygienic with-tasks surviving (set! scope nil)
    let race_res = h.eval(
        r#"
        (let ((cleanups 0)
              (reentrant-complete-res nil)
              (leaked-scope nil))
          (tasks/with-tasks [scope]
            (set! leaked-scope scope)
            (let* ((t1 (make-instance tasks/TaskHandle
                         :scope scope
                         :isolation :same-vm
                         :cleanup nil)))
              (set-slot! t1 :cleanup
                (fn ()
                  (set! cleanups (+ cleanups 1))
                  (set! reentrant-complete-res (tasks/complete-task! t1 999))
                  (tasks/cancel t1)))
              (let ((c1 (tasks/cancel t1))
                    (r1 (tasks/await t1)))
                (set! scope nil)
                [c1 reentrant-complete-res r1 cleanups (slot-value t1 :deliveries)]))))
        "#,
    );
    assert_eq!(format!("{race_res}"), "[:cancelled false :cancelled 1 1]");

    // Verify hygienic with-tasks closed the scope even after (set! scope nil)
    let scope_closed = h.eval(
        r#"
        (let ((leaked nil))
          (tasks/with-tasks [scope]
            (set! leaked scope)
            (set! scope nil))
          (tasks/scope-closed? leaked))
        "#,
    );
    assert_eq!(scope_closed, Value::Boolean(true));
}

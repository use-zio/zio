//! ADR-027 / TASK-31 AC #5 contract tests:
//! - Bounded `read-into!`, `write-chunk`, short-write-safe `write-all`, `finish` vs `close`
//! - `now-ms` / `monotonic-ms` clocks
//! - `std/tasks`: `Mailbox` (`nil` vs `:closed`), `with-tasks` (`:same-vm` vs `:vm` isolation),
//!   cancellation race delivering at most once, isolated task rejecting parent closures & handles.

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
            "(require [std/io :refer [IOStream MemoryStream with-open read-chunk read-into! write-chunk write-all finish close]])\n(require [std/tasks :as tasks])",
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

    // Writing after finish must fail
    let e_after_fin = h.eval_err(
        r#"(let ((s (make-instance MemoryStream))) (finish s) (write-chunk s (bytes [1]) 0 1))"#,
    );
    assert!(e_after_fin.contains("finished"), "{e_after_fin}");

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

    // 4. Mailbox distinguishes nil message from closed
    let mb_res = h.eval(
        r#"
        (let ((mb (tasks/make-mailbox 4)))
          (tasks/send mb nil)
          (tasks/send mb 42)
          (tasks/close-mailbox mb)
          [(multiple-value-list (tasks/receive mb))
           (multiple-value-list (tasks/receive mb))
           (multiple-value-list (tasks/receive mb))])
        "#,
    );
    assert_eq!(format!("{mb_res}"), "[(nil :ok) (42 :ok) (nil :closed)]");

    let e_mb_closed = h.eval_err(
        r#"(let ((mb (tasks/make-mailbox))) (tasks/close-mailbox mb) (tasks/send mb 1))"#,
    );
    assert!(e_mb_closed.contains("closed"), "{e_mb_closed}");

    // 5. with-tasks: same-vm closure succeeds (42); isolated :vm rejects parent closure & active handles
    let same_vm = h.eval(
        r#"
        (let* ((x 40) (worker (fn () (+ x 2))))
          (tasks/with-tasks [scope]
            (tasks/await (tasks/spawn scope worker))))
        "#,
    );
    assert_eq!(same_vm, Value::Integer(42));

    let iso_ok = h.eval(
        r#"
        (tasks/with-tasks [scope :isolation :vm]
          (tasks/await (tasks/spawn scope {:op :add :args [20 22]})))
        "#,
    );
    assert_eq!(iso_ok, Value::Integer(42));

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

    let e_iso_stream = h.eval_err(
        r#"
        (with-open [s (make-instance MemoryStream)]
          (tasks/with-tasks [scope :isolation :vm]
            (tasks/spawn scope {:op :echo :value s})))
        "#,
    );
    assert!(
        e_iso_stream.contains("rejects active IOStream"),
        "{e_iso_stream}"
    );

    let e_iso_fh = h.eval_err(
        r#"
        (tasks/with-tasks [scope :isolation :vm]
          (tasks/spawn scope {:op :echo :value {:zbw/type :foreign-handle :session-id 1 :slot-id 0 :generation 1}}))
        "#,
    );
    assert!(
        e_iso_fh.contains("rejects active foreign resource"),
        "{e_iso_fh}"
    );

    // 6. Cancellation race delivers AT MOST ONCE (both cancel-wins and complete-wins)
    let race_res = h.eval(
        r#"
        (let ((cleanups 0))
          (tasks/with-tasks [scope :isolation :vm]
            (let* ((t1 (tasks/spawn scope {:op :wait} {:cleanup (fn () (set! cleanups (+ cleanups 1)))}))
                   (c1 (tasks/cancel t1))
                   (late-ok (tasks/complete-task! t1 999))
                   (r1 (tasks/await t1))
                   (t2 (tasks/spawn scope {:op :add :args [19 23]}))
                   (c2 (tasks/cancel t2))
                   (r2 (tasks/await t2)))
              [c1 late-ok r1 cleanups (slot-value t1 :deliveries) c2 r2 (slot-value t2 :deliveries)])))
        "#,
    );
    assert_eq!(
        race_res,
        Value::Vector(std::sync::Arc::new(im::vector![
            Value::Keyword("cancelled".into()),
            Value::Boolean(false),
            Value::Keyword("cancelled".into()),
            Value::Integer(1),
            Value::Integer(1),
            Value::Keyword("completed".into()),
            Value::Integer(42),
            Value::Integer(1),
        ]))
    );
}

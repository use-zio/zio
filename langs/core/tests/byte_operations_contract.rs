//! ADR-027 / TASK-31 AC #1, #2, #3 contract tests for byte operations:
//! `size`, `capacity`, `view`, `count`/`get` on views, `copy`, `copy!`, `fill!`,
//! `with-buffer`, `append!`, `decode`, `encode!`, `index-of`, and `checksum`.

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::bytecode;
use zio_core::value::Value;

fn run_vm(src: &str) -> Value {
    let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("bootstrap");
    bytecode::run_source(&ctx, "byte-ops.zio", src)
        .unwrap_or_else(|e| panic!("VM eval failed:\n{src}\nerror: {e}"))
}

fn run_vm_err(src: &str) -> String {
    let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("bootstrap");
    match bytecode::run_source(&ctx, "byte-ops-err.zio", src) {
        Ok(v) => panic!("expected error, got {v:?} for:\n{src}"),
        Err(e) => format!("{e}"),
    }
}

#[test]
fn ac1_lexical_shadowing_and_function_capture_preserve_bindings() {
    let v = run_vm(
        r#"
        (let* ((orig-size #'size)
               (orig-view #'view)
               (b (bytes [10 20 30 40])))
          (flet ((size (x) (+ 100 (call orig-size x)))
                 (view (x) :shadowed))
            [(size b)
             (call orig-size b)
             (view b)
             (get (call orig-view b :start 1 :end 3) 0)]))
        "#,
    );
    assert_eq!(
        v,
        Value::Vector(std::sync::Arc::new(im::vector![
            Value::Integer(104),
            Value::Integer(4),
            Value::Keyword("shadowed".into()),
            Value::Integer(20),
        ]))
    );
}

#[test]
fn ac2_view_size_count_endian_empty_and_u64_high_bit() {
    let v = run_vm(
        r#"
        (let* ((b (bytes [2 0 65 66 255 255 255 255 255 255 255 255]))
               (le16 (view b :start 0 :end 4 :as :u16 :endian :little))
               (be16 (view b :start 0 :end 4 :as :u16 :endian :big))
               (empty (view b :start 2 :end 2 :as :u16))
               (u64v (view b :start 4 :end 12 :as :u64 :endian :little)))
          [(size le16) (count le16) (get le16 0) (get le16 1)
           (get be16 0) (get be16 1)
           (size empty) (count empty) (get empty 0 :missing)
           (count u64v) (= (get u64v 0) 18446744073709551615) (type (get u64v 0))])
        "#,
    );
    assert_eq!(
        v,
        Value::Vector(std::sync::Arc::new(im::vector![
            Value::Integer(4),
            Value::Integer(2),
            Value::Integer(2),
            Value::Integer(16961),
            Value::Integer(512),
            Value::Integer(16706),
            Value::Integer(0),
            Value::Integer(0),
            Value::Keyword("missing".into()),
            Value::Integer(1),
            Value::Boolean(true),
            Value::Keyword("integer".into()),
        ]))
    );
}

#[test]
fn ac2_view_rejects_oob_non_multiple_width_and_varint() {
    let e1 = run_vm_err("(view (bytes [1 2 3]) :end 4)");
    assert!(e1.contains("out-of-bounds"), "{e1}");

    let e2 = run_vm_err("(view (bytes [1 2 3]) :start -1)");
    assert!(e2.contains("non-negative"), "{e2}");

    let e3 = run_vm_err("(view (bytes [2 0 65 66]) :start 0 :end 3 :as :u16 :endian :little)");
    assert!(e3.contains("invalid-width"), "{e3}");

    let e4 = run_vm_err("(view (bytes [2 0 65 66]) :start 1 :end 4 :as :u16)");
    assert!(e4.contains("invalid-width"), "{e4}");

    let e5 = run_vm_err("(view (bytes [1 2]) :as :leb128-unsigned)");
    assert!(e5.contains("invalid-format"), "{e5}");

    // Nested view out-of-bounds relative to parent view
    let e6 =
        run_vm_err("(let ((v (view (bytes [1 2 3 4]) :start 1 :end 3))) (view v :start 0 :end 3))");
    assert!(e6.contains("out-of-bounds"), "{e6}");
}

#[test]
fn ac2_shared_view_visibility_independent_copy_and_readonly_rejection() {
    let v = run_vm(
        r#"
        (let* ((b (bytes [1 2 3 4]))
               (src (view b :start 0 :end 3))
               (saved (copy (view src :start 0 :end 2))))
          (copy! b 1 src 0 3)
          (fill! b 0 1 0)
          [(buffer-get saved 0) (buffer-get saved 1)
           (get src 0) (get src 1) (get src 2)
           (buffer-get b 3)])
        "#,
    );
    assert_eq!(
        v,
        Value::Vector(std::sync::Arc::new(im::vector![
            Value::Integer(1),
            Value::Integer(2),
            Value::Integer(0),
            Value::Integer(1),
            Value::Integer(2),
            Value::Integer(3),
        ]))
    );

    // Read-only view rejects mutations
    let e_copy = run_vm_err("(let ((v (view (bytes [1 2 3])))) (copy! v 0 (bytes [9]) 0 1))");
    assert!(e_copy.contains("read-only"), "{e_copy}");

    let e_fill = run_vm_err("(let ((v (view (bytes [1 2 3])))) (fill! v 0 1 9))");
    assert!(e_fill.contains("read-only"), "{e_fill}");

    let e_enc = run_vm_err("(let ((v (view (bytes [1 2 3])))) (encode! v :u8 9 :at 0))");
    assert!(e_enc.contains("read-only"), "{e_enc}");
}

#[test]
fn ac2_and_ac3_revocation_on_normal_publish_and_abnormal_exit() {
    // 1. Escaped builder alias & derived view are revoked after normal publish;
    //    independent copy taken inside the scope survives.
    let v = run_vm(
        r#"
        (let ((escaped-out nil)
              (escaped-view nil)
              (saved-copy nil))
          (let ((published
                  (with-buffer [out :capacity 8]
                    (append! out (bytes [10 20 30 40]))
                    (set! escaped-out out)
                    (set! escaped-view (view out :start 0 :end 4 :as :u16))
                    (set! saved-copy (copy out))
                    :ignored-return-value)))
            [(size published)
             (get (view published) 2)
             (buffer-get saved-copy 2)
             (try (size escaped-out) (catch any _ :out-size-revoked))
             (try (capacity escaped-out) (catch any _ :out-cap-revoked))
             (try (append! escaped-out (bytes [1])) (catch any _ :out-append-revoked))
             (try (size escaped-view) (catch any _ :view-size-revoked))
             (try (count escaped-view) (catch any _ :view-count-revoked))
             (try (get escaped-view 0) (catch any _ :view-get-revoked))
             (try (fill! published 0 1 9) (catch any _ :published-readonly))]))
        "#,
    );
    assert_eq!(
        v,
        Value::Vector(std::sync::Arc::new(im::vector![
            Value::Integer(4),
            Value::Integer(30),
            Value::Integer(30),
            Value::Keyword("out-size-revoked".into()),
            Value::Keyword("out-cap-revoked".into()),
            Value::Keyword("out-append-revoked".into()),
            Value::Keyword("view-size-revoked".into()),
            Value::Keyword("view-count-revoked".into()),
            Value::Keyword("view-get-revoked".into()),
            Value::Keyword("published-readonly".into()),
        ]))
    );

    // 2. Abnormal exit discards unwritten result and revokes alias + derived view
    let v2 = run_vm(
        r#"
        (let ((escaped-out nil)
              (escaped-view nil))
          (let ((caught
                  (try
                    (with-buffer [out :capacity 8]
                      (append! out (bytes [1 2 3 4]))
                      (set! escaped-out out)
                      (set! escaped-view (view out))
                      (error "abort-build"))
                    (catch any _ :aborted))))
            [caught
             (try (size escaped-out) (catch any _ :out-revoked))
             (try (size escaped-view) (catch any _ :view-revoked))]))
        "#,
    );
    assert_eq!(
        v2,
        Value::Vector(std::sync::Arc::new(im::vector![
            Value::Keyword("aborted".into()),
            Value::Keyword("out-revoked".into()),
            Value::Keyword("view-revoked".into()),
        ]))
    );
}

#[test]
fn ac3_builder_backfill_capacity_exhaustion_and_no_partial_write() {
    let v = run_vm(
        r#"
        (let ((b (with-buffer [out :capacity 4]
                   (append! out (bytes [1 2 3]))
                   ;; Backfill does not grow size
                   (let ((next-pos (encode! out :u16 513 :at 0)))
                     ;; Capacity exhaustion: appending 2 bytes to len=3 cap=4 must fail
                     ;; and leave prior bytes and size untouched.
                     (let ((cap-err (try (append! out (bytes [9 9]))
                                      (catch any _ :cap-rejected)))
                           (oob-err (try (fill! out 2 5 77)
                                      (catch any _ :fill-oob)))
                           (range-err (try (encode! out :u8 300 :at 2)
                                        (catch any _ :enc-range))))
                       (when (not (and (= next-pos 2)
                                       (= (size out) 3)
                                       (eq? cap-err :cap-rejected)
                                       (eq? oob-err :fill-oob)
                                       (eq? range-err :enc-range)))
                         (error "invariant failed")))))))
          (let ((raw (view b)))
            [(size b) (get raw 0) (get raw 1) (get raw 2)]))
        "#,
    );
    assert_eq!(
        v,
        Value::Vector(std::sync::Arc::new(im::vector![
            Value::Integer(3),
            Value::Integer(1),
            Value::Integer(2),
            Value::Integer(3),
        ]))
    );
}

#[test]
fn ac3_varint_index_of_and_crc32c_frame_roundtrip() {
    let v = run_vm(
        r#"
        (let* ((frame (with-buffer [out :capacity 17]
                        (append! out (bytes [0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0]))
                        (encode! out :u32 1 :at 0)
                        (encode! out :u16 17 :at 4)
                        (encode! out :u16 1 :at 6)
                        (encode! out :u32 42 :at 8)
                        (encode! out :u32 (checksum out :crc32c :start 16 :end 17) :at 12)))
               (varbuf (with-buffer [out :capacity 16]
                         (encode! out :zigzag-leb128 -1)
                         (encode! out :leb128-unsigned 300))))
          (multiple-value-bind (neg1 p1) (decode varbuf :zigzag-leb128 0)
            (multiple-value-bind (u300 p2) (decode varbuf :leb128-unsigned p1)
              [(checksum (bytes "123456789") :crc32c)
               (checksum (bytes "123456789") :crc32c :start 2 :end 2)
               (checksum frame :crc32c :start 16 :end 17)
               (index-of frame (bytes [42 0 0 0]))
               (index-of frame (bytes [99 99]))
               (index-of frame (bytes []) :start 5)
               neg1 p1 u300 p2
               (try (decode (bytes [128 0]) :leb128-unsigned 0)
                 (catch any _ :non-canonical-rejected))])))
        "#,
    );
    assert_eq!(
        v,
        Value::Vector(std::sync::Arc::new(im::vector![
            Value::Integer(0xe306_9283),
            Value::Integer(0),
            Value::Integer(0x527d_5351),
            Value::Integer(8),
            Value::Nil,
            Value::Integer(5),
            Value::Integer(-1),
            Value::Integer(1),
            Value::Integer(300),
            Value::Integer(3),
            Value::Keyword("non-canonical-rejected".into()),
        ]))
    );
}

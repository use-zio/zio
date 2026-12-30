//! ADR-027 / TASK-31 AC #4 contract tests: pure-Zio `std/zbw2` write-side,
//! section pruning, `ZBW-Frame` orchestration, independent golden vectors,
//! cross-implementation round-trip with Rust `zio-zbw`, and fail-closed checks.

use std::path::PathBuf;
use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::bytecode;
use zio_core::value::Value;
use zio_zbw::container::{
    ContainerBuilder, ContainerView, PayloadKind, encode_string_pool, header_flags, section_id,
};
use zio_zbw::frame::{FrameKind, decode_frame, encode_frame, frame_flags};
use zio_zbw::value::{
    ForeignHandle, SeqPayload, ShmView, ValueContext, ZbwValue, decode_value, encode_value,
};
use zio_zbw::varint::Cursor;
use zio_zbw::{DecodeLimits, crc32c};

struct Zbw2Harness {
    ctx: zio_core::context::EvalContext,
}

impl Zbw2Harness {
    fn new() -> Self {
        let libs_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../libs");
        let roots = ModuleRoots::new(vec![libs_dir]).expect("libs module roots");
        let ctx = bootstrap::language_context(roots).expect("language context");
        bytecode::run_source(&ctx, "zbw2-init.zio", "(require [std/zbw2 :as zbw])")
            .expect("require std/zbw2");
        Self { ctx }
    }

    fn eval(&self, src: &str) -> Value {
        bytecode::run_source(&self.ctx, "zbw2-bootstrap.zio", src)
            .unwrap_or_else(|e| panic!("VM eval failed:\n{src}\nerror: {e}"))
    }

    fn eval_err(&self, src: &str) -> String {
        match bytecode::run_source(&self.ctx, "zbw2-bootstrap-err.zio", src) {
            Ok(v) => panic!("expected error, got {v:?} for:\n{src}"),
            Err(e) => format!("{e}"),
        }
    }
}

fn extract_bytes(v: &Value) -> Vec<u8> {
    match v {
        Value::Bytes(b) => (**b).clone(),
        Value::Buffer(b) => b.lock().clone(),
        other => panic!("expected bytes/buffer, got {other:?}"),
    }
}

fn zio_bytes_literal(bytes: &[u8]) -> String {
    let nums: Vec<String> = bytes.iter().map(|b| b.to_string()).collect();
    format!("(bytes [{}])", nums.join(" "))
}

fn check_golden_vectors(h: &Zbw2Harness) {
    // Golden vector 1: -1 -> [0x03, 0x01]
    let v_neg1 = h.eval("(zbw/encode-value -1)");
    assert_eq!(extract_bytes(&v_neg1), vec![0x03, 0x01]);
    let decoded_neg1 = h.eval("(zbw/decode-value (bytes [3 1]))");
    assert_eq!(decoded_neg1, Value::Integer(-1));

    // Golden vector 2: [nil true] -> [0x0f, 0x00, 0x02, 0x00, 0x02]
    let v_vec = h.eval("(zbw/encode-value [nil true])");
    let expected_vec = vec![0x0f, 0x00, 0x02, 0x00, 0x02];
    assert_eq!(extract_bytes(&v_vec), expected_vec);

    let mut cur = Cursor::new(&expected_vec);
    let rust_val = decode_value(
        &mut cur,
        ValueContext::Frame,
        &DecodeLimits::default(),
        None,
    )
    .expect("rust decode golden vec");
    assert_eq!(
        rust_val,
        ZbwValue::Vector(SeqPayload::Inline(vec![
            ZbwValue::Nil,
            ZbwValue::Bool(true)
        ]))
    );

    // Golden vector 3: CRC32C("123456789") = 0xe3069283, CRC32C([0]) = 0x527d5351
    assert_eq!(crc32c::crc32c(b"123456789"), 0xe306_9283);
    assert_eq!(crc32c::crc32c(&[0]), 0x527d_5351);
    let zio_ck =
        h.eval("[(checksum (bytes \"123456789\") :crc32c) (checksum (bytes [0]) :crc32c)]");
    assert_eq!(
        zio_ck,
        Value::Vector(std::sync::Arc::new(im::vector![
            Value::Integer(0xe306_9283),
            Value::Integer(0x527d_5351),
        ]))
    );
}

fn check_container_roundtrip_and_pruning(h: &Zbw2Harness) {
    // 1. Pure Zio builds STRING_POOL + CONST_POOL + SPAN_TABLE + DOC_TABLE -> Rust parses
    let zio_container_val = h.eval(
        r#"
        (let* ((sp (zbw/encode-string-pool ["alpha" "你好" "zbw2"]))
               (cp (zbw/encode-value [nil true -1 "ok"] {:context :container-module}))
               (spans (bytes [1 2 3 4]))
               (docs (bytes "doc payload"))
               (flags (bit-or zbw/*flag-has-checksum*
                              zbw/*flag-has-docs*
                              zbw/*flag-has-spans*)))
          (zbw/encode-container
            {:kind :module
             :abi-epoch 7
             :flags flags
             :sections [{:id zbw/*section-doc-table* :align-pow2 3 :data docs}
                        {:id zbw/*section-string-pool* :align-pow2 3 :data sp}
                        {:id zbw/*section-span-table* :align-pow2 4 :data spans}
                        {:id zbw/*section-const-pool* :align-pow2 3 :data cp}]}))
        "#,
    );
    let zio_bytes = extract_bytes(&zio_container_val);

    let limits = DecodeLimits::default();
    let parsed_rust = ContainerView::parse(&zio_bytes, &limits).expect("Rust parses Zio container");
    assert_eq!(parsed_rust.header().payload_kind, PayloadKind::Module);
    assert_eq!(parsed_rust.header().abi_epoch, 7);
    assert_eq!(
        parsed_rust.header().flags,
        header_flags::HAS_CHECKSUM | header_flags::HAS_DOCS | header_flags::HAS_SPANS
    );
    assert_eq!(parsed_rust.sections().len(), 4);
    let sp_view = parsed_rust
        .string_pool(&limits)
        .expect("string pool parse")
        .expect("string pool present");
    assert_eq!(sp_view.len(), 3);
    assert_eq!(sp_view.get(0), Some("alpha"));
    assert_eq!(sp_view.get(1), Some("你好"));
    assert_eq!(sp_view.get(2), Some("zbw2"));

    // 2. Byte-for-byte determinism vs Rust ContainerBuilder
    let rust_sp = encode_string_pool(&["alpha", "你好", "zbw2"], None).unwrap();
    let mut rust_cp = Vec::new();
    encode_value(
        &mut rust_cp,
        &ZbwValue::Vector(SeqPayload::Inline(vec![
            ZbwValue::Nil,
            ZbwValue::Bool(true),
            ZbwValue::Int64(-1),
            ZbwValue::StringInline("ok".into()),
        ])),
    )
    .unwrap();
    let rust_bytes = ContainerBuilder::new(PayloadKind::Module, 7)
        .with_flags(header_flags::HAS_CHECKSUM | header_flags::HAS_DOCS | header_flags::HAS_SPANS)
        .add_section(section_id::STRING_POOL, 0, 3, rust_sp)
        .unwrap()
        .add_section(section_id::CONST_POOL, 0, 3, rust_cp)
        .unwrap()
        .add_section(section_id::SPAN_TABLE, 0, 4, vec![1, 2, 3, 4])
        .unwrap()
        .add_section(section_id::DOC_TABLE, 0, 3, b"doc payload".to_vec())
        .unwrap()
        .finish()
        .unwrap();
    assert_eq!(
        zio_bytes, rust_bytes,
        "Pure-Zio encode-container must match Rust ContainerBuilder byte-for-byte"
    );

    // 3. Rust-built container -> Pure Zio parse & prune DOC_TABLE -> Rust re-parses pruned container
    let lit = zio_bytes_literal(&rust_bytes);
    let pruned_val = h.eval(&format!(
        r#"
        (let* ((raw {lit})
               (parsed (zbw/parse-container raw))
               (sp-sec (nth (get parsed :sections) 0))
               (strs (zbw/decode-string-pool (get sp-sec :data))))
          (if (not (= strs ["alpha" "你好" "zbw2"]))
            (error 'AssertionError "string pool mismatch")
            (zbw/prune-container raw {{:strip-ids [zbw/*section-doc-table*]}})))
        "#
    ));
    let pruned_bytes = extract_bytes(&pruned_val);
    let pruned_rust =
        ContainerView::parse(&pruned_bytes, &limits).expect("Rust parses Zio-pruned container");
    assert_eq!(pruned_rust.sections().len(), 3);
    assert!(pruned_rust.section_bytes(section_id::DOC_TABLE).is_none());
    assert_eq!(
        pruned_rust.section_bytes(section_id::SPAN_TABLE),
        Some(&[1u8, 2, 3, 4][..])
    );
    assert_eq!(
        pruned_rust.header().flags,
        header_flags::HAS_CHECKSUM | header_flags::HAS_SPANS | header_flags::DOCS_STRIPPED
    );

    // 4. Refusing to prune a critical section (< 0x8000)
    let err = h.eval_err(&format!(
        "(zbw/prune-container {lit} {{:strip-ids [zbw/*section-string-pool*]}})"
    ));
    assert!(err.contains("cannot-prune-critical-section"), "{err}");
}

fn check_frame_roundtrip_and_streaming(h: &Zbw2Harness) {
    // 1. Pure Zio encodes frame with ForeignHandle + ShmView -> Rust decodes
    let zio_frame_val = h.eval(
        r#"
        (zbw/encode-frame :call-req 42
          [{:zbw/type :foreign-handle
            :session-id 7
            :slot-id 11
            :generation 3
            :flags 1
            :type-hint "numpy.ndarray"}
           {:zbw/type :shm-view
            :format-kind 2
            :ownership 1
            :flags 3
            :shm-id 9001
            :byte-offset 128
            :byte-len 4096
            :meta (bytes [10 20 30])}]
          {:flags (bit-or zbw/*frame-flag-has-checksum* zbw/*frame-flag-end-of-stream*)})
        "#,
    );
    let zio_frame_bytes = extract_bytes(&zio_frame_val);

    let limits = DecodeLimits::default();
    let rust_frame = decode_frame(&zio_frame_bytes, &limits).expect("Rust decodes Zio frame");
    assert_eq!(rust_frame.header.kind, FrameKind::CallReq);
    assert_eq!(rust_frame.header.req_id, 42);
    assert_eq!(
        rust_frame.header.flags,
        frame_flags::HAS_CHECKSUM | frame_flags::END_OF_STREAM
    );
    assert_eq!(
        rust_frame.payload,
        ZbwValue::Vector(SeqPayload::Inline(vec![
            ZbwValue::ForeignHandle(ForeignHandle {
                session_id: 7,
                slot_id: 11,
                generation: 3,
                handle_flags: 1,
                type_hint: "numpy.ndarray".into(),
            }),
            ZbwValue::ShmView(ShmView {
                format_kind: 2,
                ownership: 1,
                shm_flags: 3,
                shm_id: 9001,
                byte_offset: 128,
                byte_len: 4096,
                meta_bytes: vec![10, 20, 30],
            }),
        ]))
    );

    // 2. Rust encodes 2 frames -> Pure Zio streaming orchestrator handles split, sticky, EOF, truncated, over-limit
    let f1 = encode_frame(
        FrameKind::CallOk,
        frame_flags::HAS_CHECKSUM,
        100,
        &ZbwValue::Int64(-1),
        &limits,
    )
    .unwrap();
    let f2 = encode_frame(
        FrameKind::Close,
        frame_flags::HAS_CHECKSUM | frame_flags::END_OF_STREAM,
        101,
        &ZbwValue::Nil,
        &limits,
    )
    .unwrap();
    let mut combined = Vec::new();
    combined.extend_from_slice(&f1);
    combined.extend_from_slice(&f2);

    let lit_combined = zio_bytes_literal(&combined);
    let lit_partial_hdr = zio_bytes_literal(&f1[..8]);
    let lit_partial_body = zio_bytes_literal(&f1[..f1.len() - 1]);

    let stream_res = h.eval(&format!(
        r#"
        (let* ((stream {lit_combined})
               (r1 (zbw/decode-frame-stream stream {{:offset 0}}))
               (r2 (zbw/decode-frame-stream stream {{:offset (get r1 :next-offset)}}))
               (r3 (zbw/decode-frame-stream stream {{:offset (get r2 :next-offset) :eof true}}))
               (need-hdr (zbw/decode-frame-stream {lit_partial_hdr} {{:offset 0 :eof false}}))
               (trunc-body (zbw/decode-frame-stream {lit_partial_body} {{:offset 0 :eof true}}))
               (over-lim (zbw/decode-frame-stream stream {{:offset 0 :limits {{:max-frame-bytes 1}}}})))
          [(get r1 :status) (get (get (get r1 :frame) :header) :kind) (get (get r1 :frame) :payload)
           (get r2 :status) (get (get (get r2 :frame) :header) :kind) (get (get r2 :frame) :payload)
           (get r3 :status)
           (get need-hdr :status)
           (get trunc-body :status) (get trunc-body :reason)
           (get over-lim :status) (get over-lim :reason)])
        "#
    ));
    assert_eq!(
        stream_res,
        Value::Vector(std::sync::Arc::new(im::vector![
            Value::Keyword("ready".into()),
            Value::Keyword("call-ok".into()),
            Value::Integer(-1),
            Value::Keyword("ready".into()),
            Value::Keyword("close".into()),
            Value::Nil,
            Value::Keyword("eof".into()),
            Value::Keyword("need".into()),
            Value::Keyword("error".into()),
            Value::Keyword("truncated".into()),
            Value::Keyword("error".into()),
            Value::Keyword("over-limit".into()),
        ]))
    );
}

fn check_negative_fail_closed_matrix(h: &Zbw2Harness) {
    // 1. Non-canonical varint (80 00 for Int64)
    let e_varint = h.eval_err("(zbw/decode-value (bytes [3 128 0]))");
    assert!(
        e_varint.contains("decode-error") || e_varint.contains("non-canonical"),
        "{e_varint}"
    );

    // 2. Truncated container header & truncated frame payload
    let e_trunc_c = h.eval_err("(zbw/parse-container (bytes [90 66 87 50 2 0]))");
    assert!(e_trunc_c.contains("truncated"), "{e_trunc_c}");
    let e_trunc_f = h.eval_err("(zbw/decode-frame (bytes [5 0 0 0 1 0 0 0 1 0 0 0 0 0 0 0 0]))");
    assert!(e_trunc_f.contains("truncated"), "{e_trunc_f}");

    // 3. Corrupted CRC32C in container & frame
    let valid_c = ContainerBuilder::new(PayloadKind::Module, 1)
        .add_section(
            section_id::STRING_POOL,
            0,
            3,
            encode_string_pool(&["hi"], None).unwrap(),
        )
        .unwrap()
        .finish()
        .unwrap();
    let mut bad_crc_c = valid_c.clone();
    *bad_crc_c.last_mut().unwrap() ^= 0xFF;
    let e_crc_c = h.eval_err(&format!(
        "(zbw/parse-container {})",
        zio_bytes_literal(&bad_crc_c)
    ));
    assert!(e_crc_c.contains("checksum-mismatch"), "{e_crc_c}");

    let mut bad_crc_f = encode_frame(
        FrameKind::Hello,
        frame_flags::HAS_CHECKSUM,
        1,
        &ZbwValue::Nil,
        &DecodeLimits::default(),
    )
    .unwrap();
    bad_crc_f[12] ^= 0x01; // flip CRC byte
    let e_crc_f = h.eval_err(&format!(
        "(zbw/decode-frame {})",
        zio_bytes_literal(&bad_crc_f)
    ));
    assert!(e_crc_f.contains("checksum-mismatch"), "{e_crc_f}");

    // 4. Bad directory: unknown critical section (0x00FF) & unsorted section IDs
    let unknown_crit = ContainerBuilder::new(PayloadKind::Module, 1)
        .add_section(0x00FF, 0, 3, vec![1, 2, 3, 4])
        .unwrap()
        .finish()
        .unwrap();
    let e_crit = h.eval_err(&format!(
        "(zbw/parse-container {})",
        zio_bytes_literal(&unknown_crit)
    ));
    assert!(e_crit.contains("unknown-critical-section"), "{e_crit}");

    // Budget limits: max-sections = 0 on a 1-section container, and max-depth = 1 on nested vector
    let e_budget = h.eval_err(&format!(
        "(zbw/parse-container {} {{:limits {{:max-sections 0}}}})",
        zio_bytes_literal(&valid_c)
    ));
    assert!(e_budget.contains("limit-exceeded"), "{e_budget}");

    let e_depth =
        h.eval_err("(zbw/decode-value (zbw/encode-value [[[1]]]) {:limits {:max-depth 1}})");
    assert!(e_depth.contains("depth-exceeded"), "{e_depth}");

    // 5. Container MUST refuse active resources (ForeignHandle 0x15 & ShmView 0x16) on both encode and decode
    let e_fh_enc = h.eval_err(
        r#"(zbw/encode-value {:zbw/type :foreign-handle :session-id 1 :slot-id 2 :generation 1 :type-hint "fd"} {:context :container-module})"#,
    );
    assert!(
        e_fh_enc.contains("forbidden-handle-in-container"),
        "{e_fh_enc}"
    );

    let e_shm_enc = h.eval_err(
        r#"(zbw/encode-value {:zbw/type :shm-view :format-kind 1 :ownership 1 :shm-id 1 :byte-offset 64 :byte-len 64} {:context :container-image})"#,
    );
    assert!(
        e_shm_enc.contains("forbidden-handle-in-container"),
        "{e_shm_enc}"
    );

    let e_fh_dec = h.eval_err(
        r#"(let ((raw (zbw/encode-value {:zbw/type :foreign-handle :session-id 1 :slot-id 2 :generation 1 :type-hint "fd"} {:context :frame})))
             (zbw/decode-value raw {:context :container-module}))"#,
    );
    assert!(
        e_fh_dec.contains("forbidden-handle-in-container"),
        "{e_fh_dec}"
    );

    let e_shm_dec = h.eval_err(
        r#"(let ((raw (zbw/encode-value {:zbw/type :shm-view :format-kind 1 :ownership 1 :shm-id 1 :byte-offset 64 :byte-len 64} {:context :frame})))
             (zbw/decode-value raw {:context :container-image}))"#,
    );
    assert!(
        e_shm_dec.contains("forbidden-handle-in-container"),
        "{e_shm_dec}"
    );

    // 6. Unaligned ShmView (byte_offset = 16, not 64B aligned) rejected
    let e_unaligned = h.eval_err(
        r#"(zbw/encode-value {:zbw/type :shm-view :format-kind 1 :ownership 1 :shm-id 1 :byte-offset 16 :byte-len 64} {:context :frame})"#,
    );
    assert!(e_unaligned.contains("unaligned-shm-view"), "{e_unaligned}");
}

#[test]
fn ac4_zbw2_bootstrap_full_contract() {
    let h = Zbw2Harness::new();
    check_golden_vectors(&h);
    check_container_roundtrip_and_pruning(&h);
    check_frame_roundtrip_and_streaming(&h);
    check_negative_fail_closed_matrix(&h);
}

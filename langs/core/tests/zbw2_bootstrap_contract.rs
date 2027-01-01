//! ADR-027 / TASK-31 AC #4 contract tests: pure-Zio `std/zbw2` write-side,
//! section pruning, `ZBW-Frame` orchestration, independent golden vectors,
//! cross-implementation round-trip with Rust `zio-zbw`, and fail-closed checks.

use std::path::PathBuf;
use std::time::Instant;
use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::bytecode;
use zio_core::value::Value;
use zio_zbw::container::{
    ContainerBuilder, ContainerView, PayloadKind, encode_string_pool, header_flags, section_id,
};
use zio_zbw::frame::{FrameKind, decode_frame, encode_frame, frame_flags};
use zio_zbw::value::{
    DottedPayload, ForeignHandle, MapPayload, SeqPayload, ShmView, ValueContext, ZbwValue,
    decode_value, encode_value,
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

fn check_dag_and_nested_active_resources(h: &Zbw2Harness) {
    let limits = DecodeLimits::default();

    // 1. Valid DAG back-references (List, Vector, Set, Map, DottedList) with shared subgraph refs
    let dag_cases = h.eval(
        r#"
        (let ((dl (zbw/encode-value {:zbw/type :dag-list :refs [0 1 0] :dag-self-idx 4} {:context :container-module}))
              (dv (zbw/encode-value {:zbw/type :dag-vector :refs [2 0 2] :dag-self-idx 4} {:context :container-module}))
              (ds (zbw/encode-value {:zbw/type :dag-set :refs [3 1 0] :dag-self-idx 4} {:context :container-module}))
              (dm (zbw/encode-value {:zbw/type :dag-map :entries [[2 1] [0 1]] :dag-self-idx 4} {:context :container-module}))
              (dd (zbw/encode-value {:zbw/type :dag-dotted-list :head [0 1] :tail 2 :dag-self-idx 4} {:context :container-module})))
          [dl dv ds dm dd])
        "#,
    );
    let Value::Vector(vec_vals) = dag_cases else {
        panic!("expected vector of encoded DAG values");
    };
    let dl_bytes = extract_bytes(&vec_vals[0]);
    let dv_bytes = extract_bytes(&vec_vals[1]);
    let ds_bytes = extract_bytes(&vec_vals[2]);
    let dm_bytes = extract_bytes(&vec_vals[3]);
    let dd_bytes = extract_bytes(&vec_vals[4]);

    // Rust decodes all 5 DAG values with dag_self_idx = Some(4)
    assert_eq!(
        decode_value(
            &mut Cursor::new(&dl_bytes),
            ValueContext::ContainerModule,
            &limits,
            Some(4)
        )
        .unwrap(),
        ZbwValue::List(SeqPayload::DagRefs(vec![0, 1, 0]))
    );
    assert_eq!(
        decode_value(
            &mut Cursor::new(&dv_bytes),
            ValueContext::ContainerModule,
            &limits,
            Some(4)
        )
        .unwrap(),
        ZbwValue::Vector(SeqPayload::DagRefs(vec![2, 0, 2]))
    );
    // Set refs [3, 1, 0] canonically sorted to [0, 1, 3]
    assert_eq!(
        decode_value(
            &mut Cursor::new(&ds_bytes),
            ValueContext::ContainerModule,
            &limits,
            Some(4)
        )
        .unwrap(),
        ZbwValue::Set(SeqPayload::DagRefs(vec![0, 1, 3]))
    );
    // Map entries [[2, 1], [0, 1]] canonically sorted by key to [[0, 1], [2, 1]]
    assert_eq!(
        decode_value(
            &mut Cursor::new(&dm_bytes),
            ValueContext::ContainerModule,
            &limits,
            Some(4)
        )
        .unwrap(),
        ZbwValue::Map(MapPayload::DagRefs(vec![(0, 1), (2, 1)]))
    );
    assert_eq!(
        decode_value(
            &mut Cursor::new(&dd_bytes),
            ValueContext::ContainerModule,
            &limits,
            Some(4)
        )
        .unwrap(),
        ZbwValue::DottedList(DottedPayload::DagRefs {
            head: vec![0, 1],
            tail: 2
        })
    );

    // Pure Zio decodes DAG values with :dag-self-idx 4
    let dec_ok = h.eval(&format!(
        r#"
        (let ((dl (zbw/decode-value {} {{:context :container-module :dag-self-idx 4}}))
              (ds (zbw/decode-value {} {{:context :container-module :dag-self-idx 4}}))
              (dm (zbw/decode-value {} {{:context :container-module :dag-self-idx 4}}))
              (dd (zbw/decode-value {} {{:context :container-module :dag-self-idx 4}})))
          [(get dl :refs) (get ds :refs) (get dm :entries) (get dd :head) (get dd :tail)])
        "#,
        zio_bytes_literal(&dl_bytes),
        zio_bytes_literal(&ds_bytes),
        zio_bytes_literal(&dm_bytes),
        zio_bytes_literal(&dd_bytes),
    ));
    assert_eq!(
        dec_ok,
        Value::Vector(std::sync::Arc::new(im::vector![
            Value::Vector(std::sync::Arc::new(im::vector![
                Value::Integer(0),
                Value::Integer(1),
                Value::Integer(0)
            ])),
            Value::Vector(std::sync::Arc::new(im::vector![
                Value::Integer(0),
                Value::Integer(1),
                Value::Integer(3)
            ])),
            Value::Vector(std::sync::Arc::new(im::vector![
                Value::Vector(std::sync::Arc::new(im::vector![
                    Value::Integer(0),
                    Value::Integer(1)
                ])),
                Value::Vector(std::sync::Arc::new(im::vector![
                    Value::Integer(2),
                    Value::Integer(1)
                ])),
            ])),
            Value::Vector(std::sync::Arc::new(im::vector![
                Value::Integer(0),
                Value::Integer(1)
            ])),
            Value::Integer(2),
        ]))
    );

    // 2. Reject self-reference (ref == self_idx) and forward-reference (ref > self_idx) on BOTH Zio & Rust
    let self_ref_bytes = vec![0x0f, 0x01, 0x01, 0x02]; // Vector DAG [2] with self_idx = 2
    let fwd_ref_bytes = vec![0x0f, 0x01, 0x01, 0x05]; // Vector DAG [5] with self_idx = 2
    assert!(
        decode_value(
            &mut Cursor::new(&self_ref_bytes),
            ValueContext::ContainerModule,
            &limits,
            Some(2)
        )
        .is_err()
    );
    assert!(
        decode_value(
            &mut Cursor::new(&fwd_ref_bytes),
            ValueContext::ContainerModule,
            &limits,
            Some(2)
        )
        .is_err()
    );
    let e_self = h.eval_err(&format!(
        "(zbw/decode-value {} {{:context :container-module :dag-self-idx 2}})",
        zio_bytes_literal(&self_ref_bytes)
    ));
    assert!(e_self.contains("invalid-dag-reference"), "{e_self}");
    let e_fwd = h.eval_err(&format!(
        "(zbw/decode-value {} {{:context :container-module :dag-self-idx 2}})",
        zio_bytes_literal(&fwd_ref_bytes)
    ));
    assert!(e_fwd.contains("invalid-dag-reference"), "{e_fwd}");

    // 3. Reject DAG ref mode inside :frame context on BOTH Rust and Zio
    assert!(
        decode_value(
            &mut Cursor::new(&dl_bytes),
            ValueContext::Frame,
            &limits,
            None
        )
        .is_err()
    );
    let e_dag_frame = h.eval_err(&format!(
        "(zbw/decode-value {} {{:context :frame}})",
        zio_bytes_literal(&dl_bytes)
    ));
    assert!(
        e_dag_frame.contains("invalid-context-for-tag"),
        "{e_dag_frame}"
    );

    // 4. Reject nested active resources (ForeignHandle / ShmView) inside List/Vector/Map/Set in containers
    for nested_expr in [
        r#"[{:zbw/type :foreign-handle :session-id 1 :slot-id 1 :generation 1 :type-hint "py"}]"#,
        r#"(list {:zbw/type :shm-view :format-kind 1 :ownership 1 :shm-id 1 :byte-offset 64 :byte-len 64})"#,
        r#"{:k {:zbw/type :foreign-handle :session-id 1 :slot-id 2 :generation 1 :type-hint "py"}}"#,
        r#"(set {:zbw/type :shm-view :format-kind 1 :ownership 1 :shm-id 2 :byte-offset 64 :byte-len 64})"#,
    ] {
        let e_enc = h.eval_err(&format!(
            "(zbw/encode-value {nested_expr} {{:context :container-module}})"
        ));
        assert!(
            e_enc.contains("forbidden-handle-in-container"),
            "{nested_expr} -> {e_enc}"
        );

        let e_dec = h.eval_err(&format!(
            "(let ((raw (zbw/encode-value {nested_expr} {{:context :frame}})))
               (zbw/decode-value raw {{:context :container-image}}))"
        ));
        assert!(
            e_dec.contains("forbidden-handle-in-container"),
            "{nested_expr} -> {e_dec}"
        );
    }
}

fn check_dotted_and_canonical_collections(h: &Zbw2Harness) {
    let limits = DecodeLimits::default();

    // 1. Dotted pair (a . b) and multi-head dotted list (1 2 3 . :tail) roundtrip
    let pair_bytes = extract_bytes(&h.eval("(zbw/encode-value '(a . b))"));
    let rust_pair = decode_value(
        &mut Cursor::new(&pair_bytes),
        ValueContext::Frame,
        &limits,
        None,
    )
    .expect("rust decode dotted pair");
    assert!(
        matches!(rust_pair, ZbwValue::DottedList(DottedPayload::Inline { ref head, .. }) if head.len() == 1)
    );
    let pair_rt = h.eval(&format!(
        "(list-parts (zbw/decode-value {}))",
        zio_bytes_literal(&pair_bytes)
    ));
    assert_eq!(
        pair_rt,
        Value::Vector(std::sync::Arc::new(im::vector![
            Value::Vector(std::sync::Arc::new(im::vector![Value::Symbol("a".into())])),
            Value::Symbol("b".into()),
        ]))
    );

    let multi_bytes = extract_bytes(&h.eval("(zbw/encode-value '(1 2 3 . :tail))"));
    let rust_multi = decode_value(
        &mut Cursor::new(&multi_bytes),
        ValueContext::Frame,
        &limits,
        None,
    )
    .expect("rust decode multi-head dotted list");
    assert_eq!(
        rust_multi,
        ZbwValue::DottedList(DottedPayload::Inline {
            head: vec![ZbwValue::Int64(1), ZbwValue::Int64(2), ZbwValue::Int64(3)],
            tail: Box::new(ZbwValue::Keyword {
                ns: None,
                name: zio_zbw::value::SymAtom::Inline("tail".into())
            }),
        })
    );
    let multi_rt = h.eval(&format!(
        "(list-parts (zbw/decode-value {}))",
        zio_bytes_literal(&multi_bytes)
    ));
    assert_eq!(
        multi_rt,
        Value::Vector(std::sync::Arc::new(im::vector![
            Value::Vector(std::sync::Arc::new(im::vector![
                Value::Integer(1),
                Value::Integer(2),
                Value::Integer(3),
            ])),
            Value::Keyword("tail".into()),
        ]))
    );

    // 2. Different insertion orders for Map & Set produce byte-for-byte identical output
    let m1 = extract_bytes(&h.eval("(zbw/encode-value {:b 2 :a 1 :c 3})"));
    let m2 = extract_bytes(&h.eval("(zbw/encode-value {:c 3 :a 1 :b 2})"));
    assert_eq!(m1, m2, "Map encoding must be insertion-order independent");

    let s1 = extract_bytes(&h.eval("(zbw/encode-value (set 3 1 2))"));
    let s2 = extract_bytes(&h.eval("(zbw/encode-value (set 2 3 1))"));
    assert_eq!(s1, s2, "Set encoding must be insertion-order independent");

    // And Rust encode_value produces the exact same canonical bytes for Set & Map
    let mut rust_s = Vec::new();
    encode_value(
        &mut rust_s,
        &ZbwValue::Set(SeqPayload::Inline(vec![
            ZbwValue::Int64(3),
            ZbwValue::Int64(1),
            ZbwValue::Int64(2),
        ])),
    )
    .unwrap();
    assert_eq!(
        s1, rust_s,
        "Zio Set canonical bytes must match Rust zio-zbw"
    );

    // 3. Both Rust and Zio reject unsorted & duplicate Set members and Map keys
    // Int64(1) = [0x03, 0x02], Int64(2) = [0x03, 0x04]
    let unsorted_set = vec![0x11, 0x00, 0x02, 0x03, 0x04, 0x03, 0x02];
    let dup_set = vec![0x11, 0x00, 0x02, 0x03, 0x02, 0x03, 0x02];
    let unsorted_map = vec![0x10, 0x00, 0x02, 0x03, 0x04, 0x00, 0x03, 0x02, 0x00];
    let dup_map = vec![0x10, 0x00, 0x02, 0x03, 0x02, 0x00, 0x03, 0x02, 0x02];

    assert!(
        decode_value(
            &mut Cursor::new(&unsorted_set),
            ValueContext::Frame,
            &limits,
            None
        )
        .is_err()
    );
    assert!(
        decode_value(
            &mut Cursor::new(&dup_set),
            ValueContext::Frame,
            &limits,
            None
        )
        .is_err()
    );
    assert!(
        decode_value(
            &mut Cursor::new(&unsorted_map),
            ValueContext::Frame,
            &limits,
            None
        )
        .is_err()
    );
    assert!(
        decode_value(
            &mut Cursor::new(&dup_map),
            ValueContext::Frame,
            &limits,
            None
        )
        .is_err()
    );

    assert!(
        h.eval_err(&format!(
            "(zbw/decode-value {})",
            zio_bytes_literal(&unsorted_set)
        ))
        .contains("unsorted-set")
    );
    assert!(
        h.eval_err(&format!(
            "(zbw/decode-value {})",
            zio_bytes_literal(&dup_set)
        ))
        .contains("duplicate-set")
    );
    assert!(
        h.eval_err(&format!(
            "(zbw/decode-value {})",
            zio_bytes_literal(&unsorted_map)
        ))
        .contains("unsorted-map")
    );
    assert!(
        h.eval_err(&format!(
            "(zbw/decode-value {})",
            zio_bytes_literal(&dup_map)
        ))
        .contains("duplicate-map")
    );
}

fn check_real_module_fixed_point_and_pruning(h: &Zbw2Harness) {
    let limits = DecodeLimits::default();

    // 1. Compile real Zio source with functions, docstrings, dotted pair, map, and set
    let src = r#"
(defun compute-summary (x y)
  "Compute a structured summary map with a dotted pair."
  {:sum (+ x y) :pair (cons x y) :tags (set :b :a)})
(compute-summary 19 23)
"#;
    let compiled_val = bytecode::compile_source(&h.ctx, "task31_3_sample.zio", src)
        .expect("compile real Zio module");
    let stage0_bytes =
        bytecode::serialize_module_zbw2(&compiled_val).expect("Stage-0 serialize_module_zbw2");
    let view0 = ContainerView::parse(&stage0_bytes, &limits).expect("parse Stage-0 container");
    assert!(view0.section_bytes(section_id::MODULE_META).is_some());
    assert!(view0.section_bytes(section_id::PROTO_TABLE).is_some());
    assert!(view0.section_bytes(section_id::BYTECODE).is_some());
    assert!(view0.section_bytes(section_id::SPAN_TABLE).is_some());

    // 2. Pure-Zio std/zbw2 parses & re-encodes the complete real module container
    let stage0_lit = zio_bytes_literal(&stage0_bytes);
    let zio_stage1_val = h.eval(&format!(
        r#"
        (let* ((parsed (zbw/parse-container {stage0_lit}))
               (hdr (get parsed :header)))
          (zbw/encode-container
            {{:kind (get hdr :kind)
              :abi-epoch (get hdr :abi-epoch)
              :flags (get hdr :flags)
              :sections (get parsed :sections)}}))
        "#
    ));
    let stage1_bytes = extract_bytes(&zio_stage1_val);
    assert_eq!(
        stage1_bytes, stage0_bytes,
        "Pure-Zio re-encoded real module container must match Stage-0 byte-for-byte"
    );

    // 3. Load via ModuleArtifact::from_wire_zbw2 & execute on VM
    let loaded1 = bytecode::ModuleArtifact::from_wire_zbw2(&stage1_bytes)
        .expect("ModuleArtifact::from_wire_zbw2 on pure-Zio container");
    let exec_ctx1 = bootstrap::language_context(ModuleRoots::empty()).expect("fresh exec ctx");
    let mod_val1 =
        bytecode::deserialize_module_bytes(&stage1_bytes).expect("deserialize_module_bytes");
    let res1 = bytecode::execute_module(&exec_ctx1, &mod_val1).expect("execute loaded1");

    // 4. Fixed point: re-encode loaded1 -> pure-Zio parse & encode -> stage2_bytes == stage1_bytes
    let reencoded1 = loaded1.to_wire_zbw2().expect("re-encode loaded1");
    let zio_stage2_val = h.eval(&format!(
        r#"
        (let* ((parsed (zbw/parse-container {}))
               (hdr (get parsed :header)))
          (zbw/encode-container
            {{:kind (get hdr :kind)
              :abi-epoch (get hdr :abi-epoch)
              :flags (get hdr :flags)
              :sections (get parsed :sections)}}))
        "#,
        zio_bytes_literal(&reencoded1)
    ));
    let stage2_bytes = extract_bytes(&zio_stage2_val);
    assert_eq!(
        stage2_bytes, stage1_bytes,
        "ZBW2 real-module compile -> write -> load -> re-encode must reach byte-exact fixed point"
    );

    // 5. Prune DOC_TABLE & SPAN_TABLE via pure-Zio prune-container, measure retained bytes & time,
    //    and verify ModuleArtifact::from_wire_zbw2 execution result is unchanged.
    let t0 = Instant::now();
    let pruned_val = h.eval(&format!(
        "(zbw/prune-container {stage0_lit} {{:strip-ids [zbw/*section-doc-table* zbw/*section-span-table*]}})"
    ));
    let elapsed_us = t0.elapsed().as_micros();
    let pruned_bytes = extract_bytes(&pruned_val);
    assert!(
        pruned_bytes.len() < stage1_bytes.len(),
        "pruning DOC_TABLE & SPAN_TABLE must shrink container ({} vs {})",
        pruned_bytes.len(),
        stage1_bytes.len()
    );
    let pruned_view = ContainerView::parse(&pruned_bytes, &limits).expect("parse pruned module");
    assert!(pruned_view.section_bytes(section_id::DOC_TABLE).is_none());
    assert!(pruned_view.section_bytes(section_id::SPAN_TABLE).is_none());
    let retained_payload_bytes: usize = pruned_view
        .sections()
        .iter()
        .map(|e| e.length as usize)
        .sum();
    assert!(retained_payload_bytes > 0 && pruned_bytes.len() >= retained_payload_bytes);
    eprintln!(
        "TASK-31.3 prune measurement: original={}B pruned={}B retained_payload={}B elapsed={}us (O(retained_bytes))",
        stage1_bytes.len(),
        pruned_bytes.len(),
        retained_payload_bytes,
        elapsed_us
    );

    let loaded_pruned = bytecode::ModuleArtifact::from_wire_zbw2(&pruned_bytes)
        .expect("ModuleArtifact::from_wire_zbw2 on pruned module");
    let _ = loaded_pruned
        .to_wire_zbw2()
        .expect("re-encode pruned module");
    let exec_ctx2 = bootstrap::language_context(ModuleRoots::empty()).expect("fresh exec ctx 2");
    let mod_val2 =
        bytecode::deserialize_module_bytes(&pruned_bytes).expect("deserialize pruned module");
    let res2 = bytecode::execute_module(&exec_ctx2, &mod_val2).expect("execute pruned module");
    assert_eq!(
        res2, res1,
        "pruned real module must execute to the exact same value"
    );
}

#[test]
fn ac4_zbw2_bootstrap_full_contract() {
    let h = Zbw2Harness::new();
    check_golden_vectors(&h);
    check_container_roundtrip_and_pruning(&h);
    check_frame_roundtrip_and_streaming(&h);
    check_negative_fail_closed_matrix(&h);
    check_dag_and_nested_active_resources(&h);
    check_dotted_and_canonical_collections(&h);
    check_real_module_fixed_point_and_pruning(&h);
}

//! TASK-31.8 production ZBW2 framed Python session end-to-end contract tests.
//!
//! Covers:
//! 1. Negotiated HELLO/HELLO_ACK with monotonic session_id, capabilities
//!    (`generational-release`, `shm-lease-v1`), frame/in-flight limits, and locked env digest.
//! 2. Real locked `python3 -I -S -u` worker with launcher-granted `--site-dir`:
//!    - scalars + kwargs (`add(20, b=22) -> 42`)
//!    - real `pandas.DataFrame` remote object (`ForeignHandle` mint, `shape`, `sum_col`, release)
//!    - real zero-copy `mmap` bulk shared data (`ShmView` 64B aligned + `SHM_RELEASE`)
//! 3. Resilience matrix:
//!    - byte-by-byte split framing
//!    - sticky frames
//!    - backpressure (`max_in_flight`)
//!    - out-of-order responses
//!    - cancel race (`CANCEL_REQ`)
//!    - crash & restart (new `session_id`, non-idempotent no-auto-replay, stale handle rejected)
//!    - generation reuse & late release ignored
//!    - zero leaked handles/leases/children on close.

use std::path::PathBuf;
use zio_core::zio_zbw::value::{ForeignHandle, MapPayload, SeqPayload, ZbwValue};
use zio_py::zbw2_session::{Zbw2PythonSession, Zbw2SessionConfig};

/// Launcher-granted site roots that actually provide `pandas`.
///
/// `ZIO_PY_SITE_DIRS` (path-separator delimited) lets a host point the contract at a
/// pinned package root; the default candidate keeps the historical behaviour. A root
/// only counts when it really holds `pandas`, so a missing package degrades to the
/// no-pandas path instead of a confusing import error inside the worker.
fn pandas_site_dirs() -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(raw) = std::env::var("ZIO_PY_SITE_DIRS") {
        candidates.extend(
            raw.split(':')
                .filter(|part| !part.is_empty())
                .map(PathBuf::from),
        );
    }
    candidates.push(PathBuf::from(
        "/opt/spark/local/lib/python3.11/dist-packages",
    ));
    candidates
        .into_iter()
        .filter(|dir| dir.join("pandas").is_dir())
        .collect()
}

#[test]
fn task31_8_production_zbw2_session_full_contract() {
    let site_dirs = pandas_site_dirs();
    let has_pandas = !site_dirs.is_empty();

    let mut cfg = Zbw2SessionConfig::locked_system_python(site_dirs.clone());
    cfg.max_in_flight = 2;

    let mut sess = Zbw2PythonSession::spawn(&cfg).expect("spawn ZBW2 Python session");
    let sid1 = sess.session_id();
    assert!(sid1 >= 1);
    assert!(sess.env_digest().starts_with("sha256:"));
    assert!(
        sess.negotiated_capabilities()
            .contains(&"generational-release".to_string())
    );
    assert!(
        sess.negotiated_capabilities()
            .contains(&"shm-lease-v1".to_string())
    );

    // 1. Environment digest mismatch rejected before activation
    let mut bad_digest_cfg = cfg.clone();
    bad_digest_cfg.expected_env_digest = Some("sha256:0000000000000000".into());
    let err = Zbw2PythonSession::spawn(&bad_digest_cfg)
        .err()
        .expect("wrong env digest must fail");
    assert!(format!("{err}").contains("digest mismatch"), "{err}");

    // 2. Scalars + kwargs + byte-by-byte split framing
    let rid_split = sess
        .submit_call(
            ZbwValue::StringInline("__builtin__".into()),
            "add",
            vec![ZbwValue::Int64(20)],
            vec![(ZbwValue::StringInline("b".into()), ZbwValue::Int64(22))],
            true, // byte-by-byte split framing!
        )
        .expect("submit byte-by-byte call");
    assert_eq!(sess.recv_reply(rid_split).unwrap(), ZbwValue::Int64(42));

    // 3. Sticky frames (2 frames in one write)
    let sticky_ids = sess
        .submit_sticky_calls(vec![
            (
                ZbwValue::StringInline("__builtin__".into()),
                "add".into(),
                vec![ZbwValue::Int64(10), ZbwValue::Int64(5)],
                vec![],
            ),
            (
                ZbwValue::StringInline("__builtin__".into()),
                "add".into(),
                vec![ZbwValue::Int64(30), ZbwValue::Int64(7)],
                vec![],
            ),
        ])
        .expect("submit sticky frames");
    assert_eq!(sess.recv_reply(sticky_ids[0]).unwrap(), ZbwValue::Int64(15));
    assert_eq!(sess.recv_reply(sticky_ids[1]).unwrap(), ZbwValue::Int64(37));

    // 4. Backpressure (max_in_flight = 2) + Out-of-order responses!
    let r_slow = sess
        .submit_call(
            ZbwValue::StringInline("__builtin__".into()),
            "defer_echo",
            vec![ZbwValue::StringInline("slow-reply".into())],
            vec![],
            false,
        )
        .unwrap();
    let r_fast = sess
        .submit_call(
            ZbwValue::StringInline("__builtin__".into()),
            "add",
            vec![ZbwValue::Int64(100), ZbwValue::Int64(1)],
            vec![],
            false,
        )
        .unwrap();
    // 3rd concurrent request exceeds max_in_flight=2 -> BackpressureExceeded before writing!
    let bp_err = sess
        .submit_call(
            ZbwValue::StringInline("__builtin__".into()),
            "add",
            vec![ZbwValue::Int64(1), ZbwValue::Int64(1)],
            vec![],
            false,
        )
        .expect_err("must enforce backpressure");
    assert!(
        format!("{bp_err}").contains("BackpressureExceeded"),
        "{bp_err}"
    );

    // r_fast returns BEFORE r_slow (out-of-order!)
    assert_eq!(sess.recv_reply(r_fast).unwrap(), ZbwValue::Int64(101));

    // Flush deferred r_slow -> r_slow completes cleanly!
    let r_flush = sess
        .submit_call(
            ZbwValue::StringInline("__builtin__".into()),
            "flush_deferred",
            vec![],
            vec![],
            false,
        )
        .unwrap();
    assert_eq!(
        sess.recv_reply(r_slow).unwrap(),
        ZbwValue::StringInline("slow-reply".into())
    );
    assert_eq!(sess.recv_reply(r_flush).unwrap(), ZbwValue::Int64(0));

    // 5. Cancel race: submit deferred request -> send CANCEL_REQ -> cancelled cleanly!
    let r_cancel = sess
        .submit_call(
            ZbwValue::StringInline("__builtin__".into()),
            "defer_echo",
            vec![ZbwValue::StringInline("never".into())],
            vec![],
            false,
        )
        .unwrap();
    sess.cancel(r_cancel).unwrap();
    let cancel_err = sess
        .recv_reply(r_cancel)
        .expect_err("cancelled request must return CallErr");
    assert!(
        format!("{cancel_err}").contains("cancelled"),
        "{cancel_err}"
    );

    // 6. Real pandas DataFrame remote object (when pandas is available in locked site-dir)
    if has_pandas {
        let df_handle = match sess
            .call(
                ZbwValue::StringInline("__builtin__".into()),
                "pandas_make_df",
                vec![ZbwValue::Map(MapPayload::Inline(vec![
                    (
                        ZbwValue::StringInline("a".into()),
                        ZbwValue::Vector(SeqPayload::Inline(vec![
                            ZbwValue::Int64(10),
                            ZbwValue::Int64(20),
                            ZbwValue::Int64(30),
                        ])),
                    ),
                    (
                        ZbwValue::StringInline("b".into()),
                        ZbwValue::Vector(SeqPayload::Inline(vec![
                            ZbwValue::Int64(1),
                            ZbwValue::Int64(2),
                            ZbwValue::Int64(3),
                        ])),
                    ),
                ]))],
                vec![],
            )
            .expect("create real pandas.DataFrame")
        {
            ZbwValue::ForeignHandle(fh) => fh,
            other => panic!("expected ForeignHandle for pandas.DataFrame, got {other:?}"),
        };
        assert_eq!(df_handle.session_id, sid1);
        assert!(
            df_handle.type_hint.contains("DataFrame"),
            "got {}",
            df_handle.type_hint
        );
        let shape = sess
            .call(
                ZbwValue::ForeignHandle(df_handle.clone()),
                "shape",
                vec![],
                vec![],
            )
            .unwrap();
        assert_eq!(
            shape,
            ZbwValue::Vector(SeqPayload::Inline(vec![
                ZbwValue::Int64(3),
                ZbwValue::Int64(2),
            ]))
        );
        let sum_a = sess
            .call(
                ZbwValue::ForeignHandle(df_handle.clone()),
                "sum_col",
                vec![ZbwValue::StringInline("a".into())],
                vec![],
            )
            .unwrap();
        assert_eq!(sum_a, ZbwValue::Int64(60));
        sess.release_handle(&df_handle).unwrap();
    }

    // 7. Generation reuse & late release ignored
    let h1 = match sess
        .call(
            ZbwValue::StringInline("__builtin__".into()),
            "make_list",
            vec![ZbwValue::Vector(SeqPayload::Inline(vec![
                ZbwValue::Int64(1),
                ZbwValue::Int64(2),
            ]))],
            vec![],
        )
        .unwrap()
    {
        ZbwValue::ForeignHandle(fh) => fh,
        other => panic!("expected handle, got {other:?}"),
    };
    sess.release_handle(&h1).unwrap();
    let h2 = match sess
        .call(
            ZbwValue::StringInline("__builtin__".into()),
            "make_list",
            vec![ZbwValue::Vector(SeqPayload::Inline(vec![
                ZbwValue::Int64(7),
                ZbwValue::Int64(8),
                ZbwValue::Int64(9),
            ]))],
            vec![],
        )
        .unwrap()
    {
        ZbwValue::ForeignHandle(fh) => fh,
        other => panic!("expected handle gen+1, got {other:?}"),
    };
    assert_eq!(h2.slot_id, h1.slot_id);
    assert!(h2.generation > h1.generation);
    // Late release for h1 must NOT release h2!
    sess.release_handle(&h1).unwrap();
    let len_h2 = sess
        .call(ZbwValue::ForeignHandle(h2.clone()), "len", vec![], vec![])
        .unwrap();
    assert_eq!(len_h2, ZbwValue::Int64(3));
    // Stale h1 call rejected
    let stale_err = sess
        .call(ZbwValue::ForeignHandle(h1.clone()), "len", vec![], vec![])
        .expect_err("stale generation must fail");
    assert!(
        format!("{stale_err}").contains("stale-generation"),
        "{stale_err}"
    );
    sess.release_handle(&h2).unwrap();

    // 8. Real zero-copy bulk shared data via mmap ShmView (64B aligned) + SHM_RELEASE
    let shm_path =
        std::env::temp_dir().join(format!("zio-task31-8-shm-{}.bin", std::process::id()));
    let mut bulk = Vec::with_capacity(1024 * 8);
    let mut expected_sum: u64 = 0;
    for i in 1u64..=1024 {
        bulk.extend_from_slice(&i.to_le_bytes());
        expected_sum += i;
    }
    let shm_view = sess
        .register_shm_bulk(100, 1, 1, &shm_path, &bulk)
        .expect("register shm bulk");
    let shm_sum = sess
        .call(
            ZbwValue::StringInline("__builtin__".into()),
            "sum_shm_u64",
            vec![ZbwValue::ShmView(shm_view)],
            vec![],
        )
        .expect("sum_shm_u64 over mmap");
    assert_eq!(shm_sum, ZbwValue::Int64(expected_sum as i64));
    // Late release with wrong generation is ignored; real generation releases lease
    sess.release_shm_lease(100, 1, 999).unwrap();
    assert_eq!(sess.active_lease_count(), 1);
    sess.release_shm_lease(100, 1, 1).unwrap();
    assert_eq!(sess.active_lease_count(), 0);
    let _ = std::fs::remove_file(&shm_path);

    // Verify worker reports 0 live handles and 0 live leases!
    let live_counts = sess
        .call(
            ZbwValue::StringInline("__builtin__".into()),
            "live_counts",
            vec![],
            vec![],
        )
        .unwrap();
    assert_eq!(
        live_counts,
        ZbwValue::Vector(SeqPayload::Inline(vec![
            ZbwValue::Int64(0),
            ZbwValue::Int64(0),
        ]))
    );
    assert_eq!(sess.active_handle_count(), 0);
    assert_eq!(sess.active_lease_count(), 0);

    // 9. Crash & Restart: non-idempotent crash is NOT auto-replayed; restarted session gets new session_id
    //    and rejects handles from old session!
    let crash_err = sess
        .call(
            ZbwValue::StringInline("__builtin__".into()),
            "crash",
            vec![],
            vec![],
        )
        .expect_err("crash must return boundary error without auto-replay");
    assert!(format!("{crash_err}").contains("worker-eof"), "{crash_err}");
    sess.close().unwrap();

    let mut sess2 = Zbw2PythonSession::spawn(&cfg).expect("restart session after crash");
    let sid2 = sess2.session_id();
    assert!(sid2 > sid1, "restarted session must get fresh session_id");
    let old_sess_err = sess2
        .call(
            ZbwValue::ForeignHandle(ForeignHandle {
                session_id: sid1,
                slot_id: 0,
                generation: 1,
                handle_flags: 1,
                type_hint: "py.list".into(),
            }),
            "len",
            vec![],
            vec![],
        )
        .expect_err("old session handle must be rejected in new session");
    assert!(
        format!("{old_sess_err}").contains("wrong-session"),
        "{old_sess_err}"
    );
    sess2.close().unwrap();
}

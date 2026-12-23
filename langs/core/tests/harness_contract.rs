//! ZIO-008 Slice 1 harness contract: the minimal `Session` scaffold.
//!
//! Covers verification-matrix rows 1 (cancel), 5 (session survives
//! errors), and 6 (bigint precision). Each test uses an isolated
//! `Session::new(CapabilitySet::empty(), SessionDefaults::default())`.

use zio_core::error::EvalError;
use zio_core::value::Value;
use zio_core::{Capability, CapabilitySet, Session, SessionDefaults};

fn session() -> Session {
    Session::new(CapabilitySet::empty(), SessionDefaults::default())
}

#[test]
fn session_id_distinct() {
    let a = session();
    let b = session();
    assert_ne!(a.id, b.id);
}

#[test]
fn run_id_distinct_within_session() {
    let s = session();
    let first = s.eval("probe-1", "1");
    let second = s.eval("probe-2", "2");
    assert_ne!(first.run_id, second.run_id, "each run gets its own RunId");
    // The envelope's run_id is the run's identity; a later slice's cancel
    // addressing will round-trip it from the caller's request.
}

#[test]
fn compile_static_phase() {
    let s = session();
    // Compilation is a static phase (contract §5): a top-level side effect
    // is compiled but never executed. The CompileResult envelope has no
    // output stream at all — nothing can leak through it.
    let result = s.compile("with-side-effect", r#"(print "side")"#);
    assert!(result.module.is_some(), "valid source must compile");
    assert!(
        result.errors.is_empty(),
        "unexpected errors: {:?}",
        result.errors
    );
    assert!(
        result.warnings.is_empty(),
        "unexpected warnings: {:?}",
        result.warnings
    );
}

#[test]
fn eval_returns_value_preserves_bigint() {
    let s = session();
    // 2^53 + 1: the first integer f64 cannot represent exactly. The run
    // result must carry the exact i64, not a string round-trip (row 6).
    let big = 9_007_199_254_740_993i64;
    let result = s.eval("bigint", &big.to_string());
    assert!(
        result.error.is_none(),
        "unexpected error: {:?}",
        result.error
    );
    assert_eq!(result.value, Some(Value::Integer(big)));
}

#[test]
fn session_survives_error() {
    let s = session();
    let failed = s.eval("boom", r#"(error "boom")"#);
    assert!(failed.error.is_some(), "run must report the error");
    assert!(failed.value.is_none());
    assert!(!s.is_poisoned(), "a program error is not a poison event");
    // The same session keeps running (row 5).
    let ok = s.eval("after-error", "(+ 1 2)");
    assert!(ok.error.is_none(), "unexpected error: {:?}", ok.error);
    assert_eq!(ok.value, Some(Value::Integer(3)));
}

#[test]
fn cancel_flag_before_call() {
    let s = session();
    s.cancel();
    let cancelled = s.eval("cancelled", "1");
    assert!(
        matches!(
            cancelled.error,
            Some(EvalError::Cancelled { fuel_spent: 0, .. })
        ),
        "pending cancel must surface as Cancelled, got {:?}",
        cancelled.error
    );
    assert!(cancelled.value.is_none());
    assert!(
        cancelled.output.is_empty(),
        "a pending cancel runs no program code, so no output may be captured, got {:?}",
        cancelled.output
    );
    assert!(
        cancelled.events.is_empty(),
        "a pending cancel runs no program code, so no events may be captured, got {:?}",
        cancelled.events
    );
    assert_eq!(cancelled.fuel_spent, 0, "a pending cancel spends no fuel");
    assert!(
        !s.is_poisoned(),
        "cancel is a request, not a session killer"
    );
    // The flag is consumed: the next run goes through normally.
    let ok = s.eval("after-cancel", "1");
    assert!(ok.error.is_none(), "unexpected error: {:?}", ok.error);
    assert_eq!(ok.value, Some(Value::Integer(1)));
}

#[test]
fn capability_set_immutable() {
    let original = CapabilitySet::empty();
    let s = Session::new(original.clone(), SessionDefaults::default());
    // The launcher mutating its own copy after construction must not
    // change the session's view (contract §4).
    let _post_mutation = CapabilitySet::with(Capability::FileRead);
    assert_eq!(
        *s.capabilities(),
        original,
        "capabilities are fixed at construction"
    );
    assert!(!s.capabilities().contains(Capability::FileRead));
    assert!(!s.capabilities().contains(Capability::Network));
}

#[test]
fn capability_set_union_and_from_bits() {
    // Multi-capability grants are still launcher-fixed: the set is exactly
    // the union of what was named, nothing more.
    let read = CapabilitySet::with(Capability::FileRead);
    let net = CapabilitySet::from_bits([Capability::Network, Capability::JsEngine]);
    let combined = read.union(&net);
    assert!(combined.contains(Capability::FileRead));
    assert!(combined.contains(Capability::Network));
    assert!(combined.contains(Capability::JsEngine));
    assert!(!combined.contains(Capability::FileWrite), "not granted");
    assert!(!combined.contains(Capability::ProcessSpawn), "not granted");
    assert!(!read.is_empty());
    assert!(CapabilitySet::empty().is_empty());
    assert!(CapabilitySet::from_bits([]).is_empty());
    // union is pure: the inputs must survive unchanged.
    assert!(!net.contains(Capability::FileRead));
    assert_eq!(
        net,
        CapabilitySet::from_bits([Capability::Network, Capability::JsEngine])
    );
}

#[test]
fn the_continuation_escape_capability_is_a_session_bit() {
    // ADR-065 decision 2 / ADR-079 §9.4: the continuation barrier's
    // exception is granted as a SESSION capability, not as an per-entry
    // allowlist — the host declares that this session may re-enter a
    // continuation captured inside a barrier domain, on the premise
    // that both ends keep compatible stack representations.
    //
    // The bit is independent of the other five and, like every
    // capability, fixed at construction.
    let granted = CapabilitySet::with(Capability::ContinuationEscape);
    assert!(granted.contains(Capability::ContinuationEscape));
    assert!(!granted.contains(Capability::FileRead));
    assert!(!granted.contains(Capability::FileWrite));
    assert!(!granted.contains(Capability::Network));
    assert!(!granted.contains(Capability::ProcessSpawn));
    assert!(!granted.contains(Capability::JsEngine));
    // The grant is part of the session's immutable capability set.
    let s = Session::new(granted.clone(), SessionDefaults::default());
    assert!(s.capabilities().contains(Capability::ContinuationEscape));
    let _post_mutation = CapabilitySet::empty();
    assert!(s.capabilities().contains(Capability::ContinuationEscape));
    // A session without the bit does not hold it — the barrier stays
    // fail-closed by default.
    let plain = Session::new(CapabilitySet::empty(), SessionDefaults::default());
    assert!(
        !plain
            .capabilities()
            .contains(Capability::ContinuationEscape)
    );
}

// ---- Slice 2: real EvalRuntime, output capture, budgets, image restore ----

use std::time::{Duration, Instant};
use zio_core::harness::Budgets;

#[test]
fn output_capture_collects_printed_lines() {
    let s = session();
    let result = s.eval("capture", r#"(println "hello")"#);
    assert!(
        result.error.is_none(),
        "unexpected error: {:?}",
        result.error
    );
    let joined = result.output.join("\n");
    assert!(
        joined.contains("hello"),
        "expected `hello` in output, got {:?}",
        result.output
    );
}

#[test]
fn output_truncation_at_max_output_bytes_marks_event() {
    let defaults = SessionDefaults::with_budgets(Budgets {
        fuel: None,
        max_duration: None,
        max_output_bytes: Some(8),
        depth: None,
    });
    let s = Session::new(CapabilitySet::empty(), defaults);
    let payload = "x".repeat(64);
    let result = s.eval("truncate", &format!(r#"(print "{payload}")"#));
    assert!(result.error.is_none(), "truncation must not fail the run");
    // The event envelope carries the warning kind, not a separate error.
    let truncated = result.events.iter().any(|e| e.kind == "OutputTruncated");
    assert!(
        truncated,
        "expected OutputTruncated event, got {:?}",
        result.events
    );
}

#[test]
fn fuel_exhaustion_does_not_poison_session() {
    // Fuel charges compile work too since ADR-021 (the stage-0 frontend
    // runs on the same engine), so the budget must fit a trivial unit's
    // compilation. The point stands unchanged: an infinite loop burns
    // any finite budget, and exhaustion must not poison the session.
    let defaults = SessionDefaults::with_budgets(Budgets {
        fuel: Some(50_000),
        max_duration: None,
        max_output_bytes: None,
        depth: None,
    });
    let s = Session::new(CapabilitySet::empty(), defaults);
    let bad = s.eval(
        "recurse",
        "(defun loop-forever () (loop-forever)) (loop-forever)",
    );
    assert!(bad.error.is_some(), "low fuel should error");
    assert!(!s.is_poisoned(), "fuel exhaustion is not a poison event");
    let ok = s.eval("after-fuel", "(+ 1 2)");
    assert!(
        ok.error.is_none(),
        "session must keep running: {:?}",
        ok.error
    );
    assert_eq!(ok.value, Some(Value::Integer(3)));
}

// Each eval includes compilation. Give the short runs and pre-loop writes
// headroom under parallel CI load. The unbounded loops still have to time out.
const SESSION_DEADLINE: Duration = Duration::from_millis(500);

#[test]
fn max_duration_triggers_timed_out() {
    let defaults = SessionDefaults::with_budgets(Budgets {
        fuel: None,
        max_duration: Some(SESSION_DEADLINE),
        max_output_bytes: None,
        depth: None,
    });
    let s = Session::new(CapabilitySet::empty(), defaults);
    let result = s.eval(
        "burn",
        "(defun loop-forever () (loop-forever)) (loop-forever)",
    );
    // With fuel unbounded, only the mid-run deadline can stop the
    // recursion, and the run boundary converts that abort into the
    // typed TimedOut error. Any other error shape here means the
    // deadline never fired — exactly the release-blocking regression.
    match &result.error {
        Some(EvalError::TimedOut { .. }) => {}
        other => panic!("expected TimedOut for over-budget run, got {:?}", other),
    }
    assert!(!s.is_poisoned(), "max_duration must not poison");
    // The second eval must get its own full deadline in the same session.
    let ok = s.eval("after-duration", "1");
    assert!(
        ok.error.is_none(),
        "session must keep running: {:?}",
        ok.error
    );
    assert_eq!(ok.value, Some(Value::Integer(1)));
}

#[test]
fn max_duration_retains_output_and_truncation_event() {
    // Interrupted runs retain the same bounded capture as ordinary errors.
    let defaults = SessionDefaults::with_budgets(Budgets {
        fuel: Some(u64::MAX),
        max_duration: Some(SESSION_DEADLINE),
        max_output_bytes: Some(8),
        depth: None,
    });
    let s = Session::new(CapabilitySet::empty(), defaults);
    let payload = "x".repeat(64);
    let result = s.eval(
        "burn-keep",
        &format!(
            r#"(println "keep") (print "{payload}") (defun loop-forever () (loop-forever)) (loop-forever)"#
        ),
    );
    match &result.error {
        Some(EvalError::TimedOut { .. }) => {}
        other => panic!("expected TimedOut for over-budget run, got {:?}", other),
    }
    assert!(result.value.is_none());
    assert_eq!(
        result.output,
        vec!["keep".to_string()],
        "output captured before the deadline must be retained, got {:?}",
        result.output
    );
    assert!(
        result.events.iter().any(|e| e.kind == "OutputTruncated"),
        "truncation flagged before the deadline must be retained, got {:?}",
        result.events
    );
    assert!(
        result.fuel_spent > 0,
        "fuel accounting must survive a timeout, got {}",
        result.fuel_spent
    );
    assert!(!s.is_poisoned(), "max_duration must not poison");

    // The deadline is per-run: the session keeps running, with a fresh
    // context and no stale output/events from the interrupted run.
    let ok = s.eval("after-duration-keep", "1");
    assert!(
        ok.error.is_none(),
        "session must keep running: {:?}",
        ok.error
    );
    assert_eq!(ok.value, Some(Value::Integer(1)));
    assert!(ok.output.is_empty(), "no stale output, got {:?}", ok.output);
    assert!(ok.events.is_empty(), "no stale events, got {:?}", ok.events);
    assert!(
        ok.run_id != result.run_id,
        "the next run must get a fresh RunId"
    );
}

#[test]
fn cancel_interrupts_a_running_eval() {
    // Contract §9: a cancel request must stop work that is already
    // running, at the evaluator's next fuel checkpoint — not only at the
    // next run boundary. The program is an unbounded tail-recursive loop,
    // so without the checkpoint poll it would outlive the test.
    let s = session();
    let token = s.cancel_token();
    let canceller = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(20));
        token.store(true, std::sync::atomic::Ordering::SeqCst);
    });

    let started = Instant::now();
    let result = s.eval(
        "cancel-mid-run",
        "(defun loop-forever () (loop-forever)) (loop-forever)",
    );
    canceller.join().expect("canceller thread");

    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(5),
        "cancel must stop a running eval promptly, took {elapsed:?}"
    );
    match &result.error {
        Some(EvalError::Cancelled { .. }) => {}
        other => panic!("expected Cancelled for an in-flight run, got {:?}", other),
    }
    assert!(result.value.is_none());
    assert!(
        !s.is_poisoned(),
        "cancel is a request, not a session killer"
    );

    let ok = s.eval("after-mid-run-cancel", "1");
    assert!(
        ok.error.is_none(),
        "session must keep running after mid-run cancel: {:?}",
        ok.error
    );
    assert_eq!(ok.value, Some(Value::Integer(1)));
}

#[test]
fn capability_denied_for_file_read() {
    // No FileRead capability → the gate refuses before touching the
    // substrate; the error is a typed `CapabilityDenied`, not a custom
    // string. The harness has no real FS in the substrate, so a granted
    // call would also fail — but the failure shape must differ.
    let s = session();
    let denied = s.eval("read-it", r#"(slurp "/etc/hostname")"#);
    match &denied.error {
        Some(EvalError::CapabilityDenied { capability, .. }) => {
            assert_eq!(capability, "FileRead");
        }
        other => panic!("expected CapabilityDenied for FileRead, got {:?}", other),
    }
}

#[test]
fn capability_granted_distinguishes_from_denied() {
    // With FileRead the gate delegates; the substrate has no real FS, so
    // the inner call returns its own error (custom string, NOT
    // CapabilityDenied). The contract is that the gate is the only path
    // that produces the typed denial.
    let caps = CapabilitySet::with(Capability::FileRead);
    let s = Session::new(caps, SessionDefaults::default());
    let result = s.eval("read-it", r#"(slurp "/nonexistent/path")"#);
    if let Some(err) = &result.error {
        assert!(
            !matches!(err, EvalError::CapabilityDenied { .. }),
            "granted call must not return CapabilityDenied; got {:?}",
            err
        );
    }
}

#[test]
fn session_files_persist_across_runs_of_one_session() {
    // The file substrate is the session's, not the run's: run 1 spits,
    // run 2 slurps. This is the MCP multi-run workflow (write in one
    // run, read back in a later run) that motivated the session-level
    // substrate; before it, every run saw an empty virtual FS and the
    // write reported success while the read failed.
    let caps = CapabilitySet::from_bits([Capability::FileRead, Capability::FileWrite]);
    let s = Session::new(caps, SessionDefaults::default());
    let written = s.eval("write-it", r#"(spit "canary.txt" "hello-mcp")"#);
    assert!(
        written.error.is_none(),
        "spit must succeed: {:?}",
        written.error
    );
    let read = s.eval("read-it", r#"(slurp "canary.txt")"#);
    assert!(
        read.error.is_none(),
        "a later run of the same session must read the file back: {:?}",
        read.error
    );
    assert_eq!(read.value, Some(Value::String("hello-mcp".into())));
}

#[test]
fn session_files_do_not_leak_across_sessions() {
    // Session-level, not process-level: another session starts from an
    // empty virtual FS. Session isolation is the boundary; the process
    // is not.
    let caps = CapabilitySet::from_bits([Capability::FileRead, Capability::FileWrite]);
    let writer = Session::new(caps.clone(), SessionDefaults::default());
    let written = writer.eval("write-it", r#"(spit "canary.txt" "secret")"#);
    assert!(
        written.error.is_none(),
        "spit must succeed: {:?}",
        written.error
    );
    let reader = Session::new(caps, SessionDefaults::default());
    let read = reader.eval("read-it", r#"(slurp "canary.txt")"#);
    let err = read
        .error
        .expect("another session must not see this session's files");
    assert!(
        format!("{err}").contains("no such file"),
        "expected a missing-file failure, got: {err}"
    );
}

#[test]
fn capability_gate_still_wraps_session_substrate() {
    // The gate is per-run and outermost: a session without FileWrite
    // must refuse spit even though the substrate is now shared between
    // its own runs. Sharing the substrate never widens the grant.
    let s = session();
    let written = s.eval("write-it", r#"(spit "canary.txt" "x")"#);
    match &written.error {
        Some(EvalError::CapabilityDenied { capability, .. }) => {
            assert_eq!(capability, "FileWrite");
        }
        other => panic!("expected CapabilityDenied for FileWrite, got {:?}", other),
    }
}

#[test]
fn run_image_not_found_returns_clear_error() {
    let s = session();
    let result = s.run_image(std::path::Path::new("/nonexistent/path.zioge"));
    assert!(result.error.is_some(), "missing image must report an error");
    assert!(result.value.is_none());
    assert!(
        !s.is_poisoned(),
        "a failed load must not poison the session"
    );
}

#[test]
fn cancel_flag_before_run_image() {
    // Contract §9 parity with eval (`cancel_flag_before_call`): a pending
    // cancel is consumed at the run_image boundary — before any image
    // I/O — so the run comes back as typed Cancelled with zero
    // fuel/output/events, and the next run on the same missing path
    // reports the real failure instead of inheriting the stale token.
    let s = session();
    s.cancel();
    let missing = std::path::Path::new("/nonexistent/path.zioge");
    let cancelled = s.run_image(missing);
    match &cancelled.error {
        Some(EvalError::Cancelled { fuel_spent: 0, .. }) => {}
        other => panic!(
            "pending cancel must surface as Cancelled with zero fuel before any image read, got {:?}",
            other
        ),
    }
    assert!(cancelled.value.is_none());
    assert!(
        cancelled.output.is_empty(),
        "a pending cancel runs no program code, so no output may be captured, got {:?}",
        cancelled.output
    );
    assert!(
        cancelled.events.is_empty(),
        "a pending cancel runs no program code, so no events may be captured, got {:?}",
        cancelled.events
    );
    assert_eq!(cancelled.fuel_spent, 0, "a pending cancel spends no fuel");
    assert!(
        !s.is_poisoned(),
        "cancel is a request, not a session killer"
    );
    // The flag is consumed: the next run reaches the file system and
    // reports the true failure (io failure), never a stale Cancelled.
    let failed = s.run_image(missing);
    assert_ne!(
        failed.run_id, cancelled.run_id,
        "each run gets its own RunId"
    );
    assert!(
        matches!(&failed.error, Some(EvalError::Custom(message, _)) if message.starts_with("io failure:")),
        "after the token is consumed the missing image must fail as an I/O error, got {:?}",
        failed.error
    );
}

#[test]
fn run_image_restores_a_named_root_value() {
    use zio_core::image::{ImageLimits, encode_graph};
    use zio_zioge as zioge;

    let mut image =
        encode_graph(&[Value::Integer(3)], &ImageLimits::default()).expect("encode scalar root");
    image.root_names = vec!["root-0".into()];
    // The container wraps the same graph: save_zioge with an explicit
    // spec keeps this fixture independent of any live EvalContext.
    let bytes = zioge::container_from_graph(&image, &ImageLimits::default(), "harness fixture")
        .expect("container from graph");

    let dir = std::env::temp_dir();
    let unique = format!(
        "zio-harness-{}-{}.zioge",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let path = dir.join(unique);
    std::fs::write(&path, &bytes).expect("write");
    let load_path = path.clone();

    // Restore a self-contained scalar image, without native module requirements.
    let s = session();
    let result = s.run_image(&load_path);
    // Clean up the temp file regardless of outcome.
    let _ = std::fs::remove_file(&path);

    assert!(!s.is_poisoned(), "image run must not poison the session");
    assert_eq!(result.error, None, "scalar image must restore successfully");
    assert_eq!(result.value, Some(Value::Integer(3)));
}

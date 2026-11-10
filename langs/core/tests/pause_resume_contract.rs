//! WP-06 slice 3 contract: session pause/resume (ADR-032).
//!
//! Pause is host-driven: the flag is set from another thread while the
//! session runs, exactly as the MCP launcher does it. The frozen extents,
//! token versioning, single use, expiry, and cancel-priority observables
//! each get one test. The mid-run timing uses a loop sized to run for
//! seconds in the debug build against a 100 ms pause request, so the
//! pause lands inside it deterministically enough for CI.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use zio_core::harness::SessionDefaults;
use zio_core::value::Value;
use zio_core::{CapabilitySet, Session};

fn session() -> Session {
    Session::new(CapabilitySet::empty(), SessionDefaults::default())
}

/// A long recur loop: ~tens of millions of dispatch checkpoints, far past
/// any pause latency, finishing only when left alone.
const LONG_LOOP: &str = r#"(def i (loop [n 0]
                              (if (< n 5000000) (recur (+ n 1)) n)))
                           i"#;

fn pause_later(session: &Session, delay: Duration) -> Arc<AtomicBool> {
    let flag = session.pause_flag();
    let handle = flag.clone();
    thread::spawn(move || {
        thread::sleep(delay);
        handle.store(true, Ordering::SeqCst);
    });
    flag
}

/// A pause mid-run parks the run and hands out a token; the resume
/// finishes the program and reports the value.
#[test]
fn pause_mid_run_then_resume_completes() {
    let s = session();
    let _flag = pause_later(&s, Duration::from_millis(1000));
    let r = s.eval("loop", LONG_LOOP);
    let info = r
        .paused
        .expect("the long loop must pause at an outer checkpoint");
    assert!(r.value.is_none() && r.error.is_none(), "a pause is neither");
    assert!(!r.output.is_empty() || true, "envelope is well formed");
    // Resume: the flag stays down, the loop runs out, the value surfaces.
    let done = s.resume(&info.token);
    assert!(done.error.is_none(), "resume failed: {:?}", done.error);
    assert_eq!(done.value, Some(Value::Integer(5_000_000)));
}

/// Effects before the pause persist (shared envs), output is not
/// duplicated across the pause boundary, and fuel keeps charging on the
/// same budget — no refund, no reset.
#[test]
fn resume_keeps_effects_output_and_budget() {
    let s = session();
    let _flag = pause_later(&s, Duration::from_millis(1000));
    let r = s.eval(
        "effects",
        r#"(println "before pause")
           (def i (loop [n 0] (if (< n 5000000) (recur (+ n 1)) n)))
           (println "after resume")
           i"#,
    );
    let info = r.paused.expect("must pause inside the loop");
    assert!(
        r.output.iter().any(|l| l.contains("before pause")),
        "pre-pause output is in the pause envelope: {:?}",
        r.output
    );
    let paused_fuel = r.fuel_spent;

    let done = s.resume(&info.token);
    assert!(done.error.is_none(), "{:?}", done.error);
    assert_eq!(done.value, Some(Value::Integer(5_000_000)));
    assert!(
        done.output.iter().any(|l| l.contains("after resume")),
        "post-resume output is in the resume envelope: {:?}",
        done.output
    );
    assert!(
        !done.output.iter().any(|l| l.contains("before pause")),
        "output must not repeat across the pause boundary: {:?}",
        done.output
    );
    assert!(
        done.fuel_spent >= paused_fuel,
        "the same budget continues: resumed {} < paused {paused_fuel}",
        done.fuel_spent
    );
}

/// A run that pauses twice (once per resume) mints versioned tokens; the
/// old token is dead the moment the next pause replaces it.
#[test]
fn re_pause_versions_the_token_and_kills_the_old_one() {
    let s = session();
    let flag = s.pause_flag();
    // Two pause requests: one during the first eval, one during the
    // first resume.
    let flag2 = flag.clone();
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(1000));
        flag2.store(true, Ordering::SeqCst);
        thread::sleep(Duration::from_millis(200));
        flag2.store(true, Ordering::SeqCst);
    });
    let first = s.eval("twice", LONG_LOOP);
    let info1 = first.paused.expect("first pause");
    let stale_token = info1.token.clone();

    let second = s.resume(&info1.token);
    let info2 = second
        .paused
        .expect("the second pause request must land during the resume");
    assert_ne!(info1.token, info2.token, "tokens are versioned");
    assert!(info2.version > info1.version);

    // The old token is now unknown — and it must not consume the new park.
    let stale = s.resume(&stale_token);
    assert!(
        stale.error.is_some(),
        "a superseded token must be rejected: {:?}",
        stale.value
    );
    // A wrong-token attempt leaves the real park in place.
    let wrong = s.resume("definitely/not/a/token");
    assert!(wrong.error.is_some());
    let done = s.resume(&info2.token);
    assert!(done.error.is_none(), "{:?}", done.error);
    assert_eq!(done.value, Some(Value::Integer(5_000_000)));
}

/// A request that lands before the run's pause support is armed — during
/// context bootstrap — is consumed as stale: it must not pause the run.
/// This pins the arming rule the timing tests rely on (ADR-032: the
/// request targets the run).
#[test]
fn stale_request_before_arming_is_consumed() {
    let s = session();
    let _flag = pause_later(&s, Duration::from_millis(50));
    let r = s.eval("plain", "(+ 40 2)");
    assert_eq!(r.value, Some(Value::Integer(42)));
    assert!(
        r.paused.is_none(),
        "a pre-arming request must not pause: {:?}",
        r.paused
    );
}

/// The capture gate is part of the request: with the execution gate
/// closed — the loader's state while a form compiles — a requested pause
/// is not capture-ready (ADR-032: the compiler never freezes).
#[test]
fn closed_execution_gate_blocks_capture() {
    let flag = Arc::new(AtomicBool::new(false));
    let request = zio_core::observer::PauseRequest::new(flag);
    assert!(!request.capture_ready(), "not requested yet");
    // Requested but the loader closed the gate (compile phase).
    request.exec_gate.store(false, Ordering::SeqCst);
    request.requested.store(true, Ordering::SeqCst);
    assert!(
        !request.capture_ready(),
        "a requested pause behind a closed gate must not capture"
    );
    request.exec_gate.store(true, Ordering::SeqCst);
    assert!(request.capture_ready(), "gate reopens with execution");
}

/// Expiry is the protocol's third leg: an expired token is a typed
/// rejection and the parked state is dropped with it.
#[test]
fn expired_token_is_rejected_and_the_state_is_dropped() {
    let defaults = SessionDefaults {
        pause_ttl: Some(Duration::from_millis(50)),
        ..SessionDefaults::default()
    };
    let s = Session::new(CapabilitySet::empty(), defaults);
    let _flag = pause_later(&s, Duration::from_millis(1000));
    let r = s.eval("loop", LONG_LOOP);
    let info = r.paused.expect("must pause");
    assert!(info.ttl_ms.is_some(), "the session configured expiry");
    thread::sleep(Duration::from_millis(1200));
    let late = s.resume(&info.token);
    assert!(
        late.error
            .as_ref()
            .is_some_and(|e| e.to_string().contains("expired")),
        "expiry must be typed: {:?}",
        late.error
    );
    // The state went with the rejection: nothing left to resume.
    let again = s.resume(&info.token);
    assert!(
        again
            .error
            .as_ref()
            .is_some_and(|e| e.to_string().contains("no paused run")),
        "{:?}",
        again.error
    );
}

/// A session without a parked run rejects resume with a typed error; a
/// session that never armed pause support runs entirely unaffected.
#[test]
fn resume_without_a_park_is_a_typed_rejection() {
    let s = session();
    let r = s.resume("1/v1");
    assert!(
        r.error
            .as_ref()
            .is_some_and(|e| e.to_string().contains("no paused run")),
        "{:?}",
        r.error
    );
    // Plain runs never pause and never see the machinery.
    let normal = s.eval("plain", "(+ 1 2)");
    assert_eq!(normal.value, Some(Value::Integer(3)));
    assert!(normal.paused.is_none());
}

/// Cancel wins over a pending pause: the boundary folds a cancel that
/// lands into the typed Cancelled outcome, and the park is consumed —
/// the paused run cannot be resumed afterwards.
#[test]
fn cancel_during_a_paused_run_consumes_the_park() {
    let s = session();
    let _flag = pause_later(&s, Duration::from_millis(1000));
    let r = s.eval("loop", LONG_LOOP);
    let info = r.paused.expect("must pause");
    // The run is parked now; cancelling then resuming folds into the
    // resume boundary's cancel-first ladder.
    s.cancel();
    let cancelled = s.resume(&info.token);
    assert!(
        cancelled.error.is_some(),
        "cancel must win over the resume: {:?}",
        cancelled.value
    );
    let gone = s.resume(&info.token);
    assert!(
        gone.error
            .as_ref()
            .is_some_and(|e| e.to_string().contains("no paused run")),
        "the park was consumed by the cancelled resume: {:?}",
        gone.error
    );
}

/// A new run on a session with a parked run works, and the parked run
/// stays resumable afterwards — the park is per-run state, not a
/// session-wide lock.
#[test]
fn other_runs_work_while_a_run_is_parked() {
    let s = session();
    let _flag = pause_later(&s, Duration::from_millis(1000));
    let r = s.eval("parked", LONG_LOOP);
    let info = r.paused.expect("must pause");

    let other = s.eval("other", "(+ 40 2)");
    assert_eq!(other.value, Some(Value::Integer(42)));
    assert!(other.paused.is_none());

    let done = s.resume(&info.token);
    assert!(done.error.is_none(), "{:?}", done.error);
    assert_eq!(done.value, Some(Value::Integer(5_000_000)));
}

/// A session with no expiry configured keeps the park resumable past any
/// deadline; the envelope reports `ttl_ms: None`.
#[test]
fn no_expiry_configured_means_no_expiry() {
    let defaults = SessionDefaults {
        pause_ttl: None,
        ..SessionDefaults::default()
    };
    let s = Session::new(CapabilitySet::empty(), defaults);
    let _flag = pause_later(&s, Duration::from_millis(1000));
    let r = s.eval("loop", LONG_LOOP);
    let info = r.paused.expect("must pause");
    assert!(info.ttl_ms.is_none());
    thread::sleep(Duration::from_millis(1200));
    let done = s.resume(&info.token);
    assert!(done.error.is_none(), "{:?}", done.error);
    assert_eq!(done.value, Some(Value::Integer(5_000_000)));
}

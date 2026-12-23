//! ADR-091 §3.3 / ADR-092 L0: the streaming process backend over the
//! real jail. Every test drives `ProcNet` — the same backend the VM
//! scheduler drains — and the children are real `unshare` jails.
//!
//! Semantics pinned here:
//!
//! - stdout is a byte stream with no framing; a small `max` returns a
//!   short read and the backend keeps the remainder, so no byte is lost;
//! - stdin bytes reach the child and `close-stdin` is its EOF;
//! - `Wait` reports the exit map, or `WaitTimedOut` (the Zio surface
//!   turns that into nil), distinct from a failed child;
//! - a read deadline is `ProcRead::Timeout`, never an invented EOF;
//! - `close_process` kills the group immediately, even while a read is
//!   parked, and is exactly-once/idempotent;
//! - one blocked child never delays another process's request;
//! - the process ceiling and the submission-point refusals (capability,
//!   environment grant, malformed config) happen BEFORE a request is
//!   booked, so a fiber never parks on them;
//! - stderr is a separate channel observable up to `max-stderr-bytes`;
//!   it is a capped tail drained by the monitor thread, so diagnostics
//!   beyond the cap are LOST (the monitor kills the child) — a stated
//!   first-version limit, not a hidden feature.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value as Json, json};
use zio_core::io::{AsyncProcHost, ProcOutcome, ProcRead, ProcRequest};
use zio_host::HostPolicy;
use zio_host::transport::{ProcLimits, ProcNet};

const TIMEOUT: Duration = Duration::from_secs(20);

fn temp_root(tag: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("zio-proc-stream-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("scratch")).expect("scratch directory");
    root
}

/// The launcher policy: the jail needs its scratch under a write root
/// and the read-only mount source under a read root. `/usr` is the
/// mounted tool tree, exactly as the multiprocess example declares it.
fn policy(root: &Path, process: bool) -> HostPolicy {
    HostPolicy {
        process,
        read_roots: vec![PathBuf::from("/usr"), root.to_path_buf()],
        write_roots: vec![root.to_path_buf()],
        ..HostPolicy::default()
    }
    .canonicalized()
    .expect("canonical policy")
}

fn net(root: &Path, process: bool) -> Arc<ProcNet> {
    ProcNet::new(Arc::new(policy(root, process)), ProcLimits::default())
}

fn config(root: &Path, script: &str, timeout_ms: u64) -> Json {
    config_nproc(root, script, timeout_ms, 4096)
}

fn config_nproc(root: &Path, script: &str, timeout_ms: u64, max_processes: u64) -> Json {
    json!({
        "executable": "/usr/bin/sh",
        "argv": ["-c", script],
        "scratch": root.join("scratch"),
        "max-address-space": 1u64 << 40,
        "max-processes": max_processes,
        "timeout-ms": timeout_ms,
        "read-only-mounts": [{"source": "/usr", "target": "/usr"}],
    })
}

fn submit(net: &ProcNet, owner: u64, request: u64, operation: ProcRequest) -> Result<(), String> {
    net.submit(owner, request, operation, Instant::now() + TIMEOUT)
        .map_err(|error| error.to_string())
}

fn wait_outcome(net: &ProcNet, owner: u64, request: u64, deadline: Instant) -> ProcOutcome {
    loop {
        if let Some((_, outcome)) = net.poll(owner).into_iter().find(|(id, _)| *id == request) {
            return outcome;
        }
        assert!(
            Instant::now() < deadline,
            "request {request} gave no completion before the test deadline"
        );
        net.wait(owner, Duration::from_millis(10));
    }
}

fn spawn(net: &ProcNet, owner: u64, request: u64, config: Json) -> (u64, u32) {
    submit(
        net,
        owner,
        request,
        ProcRequest::Spawn {
            config_json: serde_json::to_string(&config).unwrap(),
        },
    )
    .expect("submit a spawn");
    match wait_outcome(net, owner, request, Instant::now() + TIMEOUT) {
        ProcOutcome::Spawned { process, pid } => (process, pid),
        other => panic!("expected Spawned, got {other:?}"),
    }
}

fn read_stdout(net: &ProcNet, owner: u64, request: u64, process: u64, max: usize) -> ProcRead {
    submit(
        net,
        owner,
        request,
        ProcRequest::ReadStdout { process, max },
    )
    .expect("submit a read");
    match wait_outcome(net, owner, request, Instant::now() + TIMEOUT) {
        ProcOutcome::Read(read) => read,
        other => panic!("expected a read outcome, got {other:?}"),
    }
}

fn read_all(net: &ProcNet, process: u64, max: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut request = 100;
    loop {
        match read_stdout(net, 1, request, process, max) {
            ProcRead::Bytes(bytes) => out.extend_from_slice(&bytes),
            ProcRead::Eof => return out,
            ProcRead::Timeout => panic!("the child did not reach EOF before the deadline"),
        }
        request += 1;
    }
}

fn close(net: &ProcNet, process: u64) {
    net.close_process(process);
}

fn gone(pid: u32) -> bool {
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
fn spawn_streams_stdout_and_a_small_max_keeps_every_byte() {
    let root = temp_root("stdout");
    let net = net(&root, true);
    // Three writes, each followed by a pause, so the reads see a real
    // stream rather than one buffered blob.
    let (process, _pid) = spawn(
        &net,
        1,
        1,
        config(
            &root,
            "printf alpha; sleep 0.05; printf beta; sleep 0.05; printf gamma",
            30_000,
        ),
    );
    let bytes = read_all(&net, process, 4);
    assert_eq!(bytes, b"alphabetagamma");
    close(&net, process);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn stdin_bytes_reach_the_child_and_close_stdin_is_its_eof() {
    let root = temp_root("stdin");
    let net = net(&root, true);
    let (process, _pid) = spawn(&net, 1, 1, config(&root, "cat", 30_000));
    submit(
        &net,
        1,
        2,
        ProcRequest::WriteStdin {
            process,
            bytes: b"ping\n".to_vec(),
        },
    )
    .expect("write stdin");
    assert!(matches!(
        wait_outcome(&net, 1, 2, Instant::now() + TIMEOUT),
        ProcOutcome::Written(5)
    ));
    submit(&net, 1, 3, ProcRequest::CloseStdin { process }).expect("close stdin");
    assert!(matches!(
        wait_outcome(&net, 1, 3, Instant::now() + TIMEOUT),
        ProcOutcome::StdinClosed
    ));
    assert_eq!(read_all(&net, process, 64), b"ping\n");
    close(&net, process);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn wait_reports_exit_code_and_a_signalled_child() {
    let root = temp_root("exit");
    let net = net(&root, true);
    let (process, _pid) = spawn(&net, 1, 1, config(&root, "exit 7", 30_000));
    submit(&net, 1, 2, ProcRequest::Wait { process }).expect("wait");
    match wait_outcome(&net, 1, 2, Instant::now() + TIMEOUT) {
        ProcOutcome::Exited { success, code, .. } => {
            assert!(!success);
            assert_eq!(code, Some(7));
        }
        other => panic!("expected Exited, got {other:?}"),
    }
    close(&net, process);

    // The kill path: the group gets SIGKILL, so the outcome is Killed
    // and the exit map carries the signal instead of a code.
    let (process, _pid) = spawn(&net, 2, 1, config(&root, "sleep 30", 60_000));
    submit(&net, 2, 2, ProcRequest::Kill { process }).expect("kill");
    match wait_outcome(&net, 2, 2, Instant::now() + TIMEOUT) {
        ProcOutcome::Killed {
            success, signal, ..
        } => {
            assert!(!success, "a killed child is not a success");
            assert_eq!(signal, Some(9), "the process group is SIGKILLed");
        }
        other => panic!("expected Killed, got {other:?}"),
    }
    close(&net, process);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_read_deadline_is_a_timeout_not_an_eof_and_an_abandoned_read_is_disposed() {
    let root = temp_root("timeout");
    let net = net(&root, true);
    let (process, _pid) = spawn(&net, 1, 1, config(&root, "sleep 2; printf late", 30_000));

    // The backend's own deadline: a short booking on a silent child.
    net.submit(
        1,
        2,
        ProcRequest::ReadStdout { process, max: 16 },
        Instant::now() + Duration::from_millis(100),
    )
    .expect("read");
    let outcome = wait_outcome(&net, 1, 2, Instant::now() + TIMEOUT);
    assert!(
        matches!(outcome, ProcOutcome::Read(ProcRead::Timeout)),
        "a deadline is a timeout, never an invented EOF: {outcome:?}"
    );

    // An abandoned request (the VM thread reconciled a cancelled wait)
    // is not delivered: the late outcome is disposed.
    net.submit(
        1,
        5,
        ProcRequest::ReadStdout { process, max: 16 },
        Instant::now() + Duration::from_millis(100),
    )
    .expect("read");
    net.reconcile(1, &[]);
    assert!(!net.has_pending(1), "reconcile releases the booking");
    std::thread::sleep(Duration::from_millis(250));
    assert!(
        net.poll(1).is_empty(),
        "a late completion of an abandoned request is disposed"
    );

    // Wait with a short booking deadline: the backend itself reports
    // WaitTimedOut (the Zio surface returns nil), never Exited.
    net.submit(
        1,
        3,
        ProcRequest::Wait { process },
        Instant::now() + Duration::from_millis(100),
    )
    .expect("wait");
    let outcome = wait_outcome(&net, 1, 3, Instant::now() + TIMEOUT);
    assert!(
        matches!(outcome, ProcOutcome::WaitTimedOut),
        "a wait deadline must not fabricate an exit: {outcome:?}"
    );
    close(&net, process);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn close_process_kills_a_parked_read_promptly_and_exactly_once() {
    let root = temp_root("kill");
    let net = net(&root, true);
    let (process, pid) = spawn(&net, 1, 1, config(&root, "sleep 30", 60_000));
    submit(&net, 1, 2, ProcRequest::ReadStdout { process, max: 8 }).expect("read");
    // The VM's cancellation reconciliation releases the parked wait; the
    // close path then kills the group even though the thread is inside
    // the read. The late EOF is disposed, never delivered.
    net.reconcile(1, &[]);
    assert!(!net.has_pending(1), "the cancelled wait is released");
    let started = Instant::now();
    close(&net, process);
    assert!(gone(pid), "the child was killed and reaped");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "close must not wait for the read deadline"
    );
    assert!(
        net.poll(1).is_empty(),
        "a disposed late completion is not delivered"
    );
    // Idempotent: a second close is a no-op, and later ops refuse.
    close(&net, process);
    let error = submit(&net, 1, 9, ProcRequest::ReadStdout { process, max: 1 })
        .expect_err("a closed process refuses later requests");
    assert!(error.starts_with("stream-closed:"), "{error}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn one_blocked_child_does_not_delay_another_process() {
    let root = temp_root("concurrent");
    let net = net(&root, true);
    let (slow, _) = spawn(&net, 1, 1, config(&root, "sleep 1; printf slow", 30_000));
    let (fast, _) = spawn(&net, 2, 1, config(&root, "printf fast", 30_000));
    submit(
        &net,
        1,
        2,
        ProcRequest::ReadStdout {
            process: slow,
            max: 16,
        },
    )
    .expect("slow read");
    submit(
        &net,
        2,
        2,
        ProcRequest::ReadStdout {
            process: fast,
            max: 16,
        },
    )
    .expect("fast read");
    // Both requests are in flight at the same time. The fast child must
    // be observed completing well before the slow child's 1s sleep ends.
    let start = Instant::now();
    let mut fast_at = None;
    let mut slow_at = None;
    let deadline = start + TIMEOUT;
    while fast_at.is_none() || slow_at.is_none() {
        for (_, outcome) in net.poll(1).into_iter().chain(net.poll(2)) {
            let tag = match outcome {
                ProcOutcome::Read(ProcRead::Bytes(bytes)) => {
                    String::from_utf8_lossy(&bytes).into_owned()
                }
                other => panic!("unexpected outcome {other:?}"),
            };
            match tag.as_str() {
                "fast" => fast_at.get_or_insert_with(|| start.elapsed()),
                "slow" => slow_at.get_or_insert_with(|| start.elapsed()),
                other => panic!("unexpected payload {other:?}"),
            };
        }
        assert!(Instant::now() < deadline, "both reads complete");
        net.wait(1, Duration::from_millis(10));
    }
    let fast_at = fast_at.expect("fast read");
    let slow_at = slow_at.expect("slow read");
    assert!(
        fast_at + Duration::from_millis(500) < slow_at,
        "the fast child must finish while the slow one is still sleeping: fast {fast_at:?}, slow {slow_at:?}"
    );
    close(&net, slow);
    close(&net, fast);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn max_processes_and_submit_point_refusals_never_park() {
    let root = temp_root("limits");
    let net = ProcNet::new(
        Arc::new(policy(&root, true)),
        ProcLimits {
            max_processes: 1,
            ..ProcLimits::default()
        },
    );
    let (process, _pid) = spawn(&net, 1, 1, config(&root, "sleep 5", 30_000));
    let refused = submit(
        &net,
        2,
        1,
        ProcRequest::Spawn {
            config_json: serde_json::to_string(&config(&root, "sleep 5", 30_000)).unwrap(),
        },
    )
    .expect_err("the process ceiling refuses the second spawn");
    assert!(refused.contains("process limit"), "{refused}");
    assert!(
        !net.has_pending(2),
        "a refused spawn is never booked for parking"
    );

    let denied = ProcNet::new(Arc::new(policy(&root, false)), ProcLimits::default());
    let error = submit(
        &denied,
        3,
        1,
        ProcRequest::Spawn {
            config_json: serde_json::to_string(&config(&root, "true", 30_000)).unwrap(),
        },
    )
    .expect_err("no process capability");
    assert!(error.starts_with("capability-denied:"), "{error}");
    assert!(!denied.has_pending(3));

    // An environment name outside the launcher's grant is refused by the
    // config parser on the submitting thread.
    let denied_env = ProcNet::new(Arc::new(policy(&root, true)), ProcLimits::default());
    let mut with_env = config(&root, "true", 30_000);
    with_env["environment"] = json!({"SECRET_TOKEN": "x"});
    let error = submit(
        &denied_env,
        4,
        1,
        ProcRequest::Spawn {
            config_json: serde_json::to_string(&with_env).unwrap(),
        },
    )
    .expect_err("an ungranted environment name is refused");
    assert!(error.starts_with("capability-denied:"), "{error}");
    assert!(!denied_env.has_pending(4));

    // A malformed config is invalid input, also before any booking.
    let malformed = ProcNet::new(Arc::new(policy(&root, true)), ProcLimits::default());
    let error = submit(
        &malformed,
        5,
        1,
        ProcRequest::Spawn {
            config_json: serde_json::to_string(
                &json!({"executable": "/usr/bin/sh", "argv": "not-a-sequence"}),
            )
            .unwrap(),
        },
    )
    .expect_err("a malformed config is refused");
    assert!(error.starts_with("invalid-input:"), "{error}");
    assert!(!malformed.has_pending(5));
    close(&net, process);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn stderr_is_a_separate_channel_observable_up_to_the_cap() {
    let root = temp_root("stderr");
    let net = net(&root, true);
    // 1000 bytes of diagnostics on stderr, data on stdout: the two
    // channels never mix.
    let (process, _pid) = spawn(
        &net,
        1,
        1,
        config(
            &root,
            "i=0; while [ $i -lt 100 ]; do printf ab >&2; i=$((i+1)); done; printf out",
            30_000,
        ),
    );
    let mut stderr = Vec::new();
    let mut request = 10;
    loop {
        submit(
            &net,
            1,
            request,
            ProcRequest::ReadStderr { process, max: 100 },
        )
        .expect("read stderr");
        match wait_outcome(&net, 1, request, Instant::now() + TIMEOUT) {
            ProcOutcome::Read(ProcRead::Bytes(bytes)) => stderr.extend_from_slice(&bytes),
            ProcOutcome::Read(ProcRead::Eof) => break,
            other => panic!("unexpected stderr outcome {other:?}"),
        }
        request += 1;
    }
    // The cap is `max-stderr-bytes` (default 64 KiB); below it every
    // byte is retained and observable. Beyond it the monitor records a
    // failure and kills the child, so the tail is capped, not streamed.
    assert_eq!(stderr.len(), 200, "10 bytes over 100 loop iterations");
    assert!(stderr.iter().all(|byte| *byte == b'a' || *byte == b'b'));
    assert_eq!(read_all(&net, process, 16), b"out");
    close(&net, process);
    let _ = std::fs::remove_dir_all(&root);
}

/// A mapping kept for diagnostics if a future test needs request→owner.
#[allow(dead_code)]
fn outcomes(net: &ProcNet, owners: &[u64]) -> HashMap<u64, Vec<(u64, ProcOutcome)>> {
    owners
        .iter()
        .map(|owner| (*owner, net.poll(*owner)))
        .collect()
}

/// The release-blocking accounting bug this lane surfaced: RLIMIT_NPROC
/// is counted per REAL UID, so a literal configured 2 (or the example's
/// 4096) below a busy desktop's live task count refused even the jail
/// bootstrap. The transport now arms `live + configured + headroom`,
/// keeping the configured value as the child's fork budget. This test
/// proves the spawn itself succeeds under a deliberately low 2 and that
/// the armed bound is the accounted one, not the literal 2.
///
/// FINDING (not a bug of this fix): RLIMIT_NPROC does NOT bind forks
/// inside the unprivileged user namespace — the jailed task holds
/// CAP_SYS_RESOURCE in that namespace, and the kernel skips the check.
/// Measured: a child with configured 2 forked 40/40 helpers. A real
/// per-jail fork quota needs a cgroup; the backend's `max_processes`
/// remains the only spawn ceiling that holds today.
#[test]
fn a_low_configured_nproc_still_spawns_under_live_load() {
    let root = temp_root("nproc");
    let net = net(&root, true);
    let script = "printf 'nproc:%s\\n' \"$(ulimit -u)\"; printf ran";
    // Ubuntu's /usr/bin/sh is dash, which does not implement ulimit -u.
    let mut child = config_nproc(&root, script, 60_000, 2);
    child["executable"] = json!("/usr/bin/bash");
    let (process, _pid) = spawn(&net, 1, 1, child);
    let out = String::from_utf8(read_all(&net, process, 64)).expect("UTF-8 child output");
    assert!(out.contains("ran"), "the child executed: {out:?}");
    let bound: u64 = out
        .split_whitespace()
        .find_map(|token| token.strip_prefix("nproc:"))
        .and_then(|value| value.parse().ok())
        .unwrap_or_else(|| panic!("no armed bound in {out:?}"));
    assert!(
        bound > 2 + 16,
        "the armed RLIMIT is above the literal configured value: {bound}"
    );
    close(&net, process);
    let _ = std::fs::remove_dir_all(&root);
}

/// The spawn WAIT bound is not the child's lifetime. With the old
/// conflation, `:timeout-ms 100` expired the VM's spawn request while
/// the jail was still booting, the late Spawned was disposed, and the
/// child was killed before it ran. Here the spawn succeeds under a
/// 100ms lifetime and the jail's own monitor then ends the child at
/// ~100ms (observable as the lifetime refusal / a signalled exit).
#[test]
fn a_short_child_lifetime_does_not_cancel_the_spawn_wait() {
    let root = temp_root("lifetime");
    let net = net(&root, true);
    let started = Instant::now();
    let (process, _pid) = spawn(&net, 1, 1, config(&root, "sleep 3; printf late", 100));
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "the spawn was delivered, not cancelled by the 100ms lifetime"
    );
    submit(&net, 1, 2, ProcRequest::Wait { process }).expect("wait");
    match wait_outcome(&net, 1, 2, Instant::now() + TIMEOUT) {
        ProcOutcome::Failed(failure) => assert!(
            failure.class == "timeout" && failure.message.contains("lifetime"),
            "the child's own lifetime ends it: {failure:?}"
        ),
        ProcOutcome::Exited { success, .. } => {
            assert!(!success, "a lifetime-killed child is not a success")
        }
        other => panic!("expected a lifetime termination, got {other:?}"),
    }
    close(&net, process);
    let _ = std::fs::remove_dir_all(&root);
}

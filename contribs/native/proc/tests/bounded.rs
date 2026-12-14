//! The bounded transport exercised end to end on real children: the
//! spawn discipline, the frame contract, the deadlines and the group
//! kill. Everything here runs on `/bin/sh` — the discipline must hold
//! for the plainest child that exists.
//!
//! The contract is a POSIX one: the children are POSIX shells, the
//! kill is a POSIX process-group kill, and the exit status reports a
//! POSIX signal. Windows has no `/bin/sh` and no process group, so the
//! whole file is Unix-only — a Windows run of it would fail on the
//! missing shell, not on a defect.

#![cfg(unix)]

use std::time::Duration;

use serde_json::json;
use zio_proc::{BoundedProcess, BoundedSpawnConfig, ProcBackend, ProcError, ProcessRead, RawRead};

/// Is the process group led by `pid` still alive? A zero signal means
/// "does the group exist"; the answer is what the group-kill contracts
/// below measure. Unix-only: the probe asks about a process group, and
/// Windows has none.
#[cfg(unix)]
fn group_alive(pid: u32) -> bool {
    unsafe { libc::kill(-(pid as i32), 0) == 0 }
}

/// Is the group leader itself still alive?
#[cfg(unix)]
fn leader_alive(pid: u32) -> bool {
    unsafe { libc::kill(pid as i32, 0) == 0 }
}

fn config(argv: &[&str], lifetime: Duration) -> BoundedSpawnConfig {
    BoundedSpawnConfig {
        executable: "/bin/sh".into(),
        argv: argv.iter().map(|argument| argument.to_string()).collect(),
        cwd: "/".into(),
        environment: Default::default(),
        max_frame_bytes: 1 << 20,
        max_output_bytes: Some(1 << 20),
        max_stderr_bytes: 64 << 10,
        lifetime,
        write_timeout: Duration::from_secs(5),
        max_address_space: None,
        max_cpu_seconds: 300,
        max_processes: 64,
        close_inherited_fds: true,
    }
}

/// Drive `read` until it yields a non-timeout outcome, so monitor races
/// (a failure recorded a 5 ms tick later) never flake a test.
fn read_until(process: &mut BoundedProcess, budget: Duration) -> Result<ProcessRead, ProcError> {
    let deadline = std::time::Instant::now() + budget;
    loop {
        match process.read(Duration::from_millis(100)) {
            Ok(ProcessRead::Timeout) if std::time::Instant::now() < deadline => continue,
            outcome => return outcome,
        }
    }
}

fn error_until(process: &mut BoundedProcess, budget: Duration) -> ProcError {
    read_until(process, budget).expect_err("expected a transport failure")
}

#[test]
fn an_ndjson_roundtrip_reaches_eof_and_a_clean_exit() {
    let mut process = BoundedProcess::spawn(&config(
        &["-c", "echo '{\"ok\":true}'"],
        Duration::from_secs(30),
    ))
    .expect("spawn");
    match read_until(&mut process, Duration::from_secs(5)).expect("read") {
        ProcessRead::Frame(frame) => assert_eq!(frame, json!({"ok": true})),
        other => panic!("expected a frame, got {other:?}"),
    }
    match read_until(&mut process, Duration::from_secs(5)).expect("read") {
        ProcessRead::Eof => (),
        other => panic!("expected EOF, got {other:?}"),
    }
    let exit = process.kill().expect("kill");
    assert!(exit.success, "clean child must exit cleanly: {exit:?}");
}

#[test]
fn the_granted_environment_is_all_the_child_sees() {
    let mut config = config(
        &["-c", "printf '%s\\n' \"{\\\"v\\\":\\\"$GRANTED_VAR\\\"}\""],
        Duration::from_secs(30),
    );
    config
        .environment
        .insert("GRANTED_VAR".into(), "present".into());
    let mut process = BoundedProcess::spawn(&config).expect("spawn");
    match read_until(&mut process, Duration::from_secs(5)).expect("read") {
        ProcessRead::Frame(frame) => assert_eq!(frame, json!({"v": "present"})),
        other => panic!("expected a frame, got {other:?}"),
    }
}

#[test]
fn a_read_deadline_returns_timeout_without_killing() {
    let mut process = BoundedProcess::spawn(&config(&["-c", "sleep 30"], Duration::from_secs(30)))
        .expect("spawn");
    match process.read(Duration::from_millis(200)).expect("read") {
        ProcessRead::Timeout => (),
        other => panic!("expected a timeout, got {other:?}"),
    }
    // The session survived the quiet read: the kill reports the signal.
    let exit = process.kill().expect("kill");
    assert_eq!(exit.signal, Some(9));
}

#[test]
fn lifetime_expiry_ends_the_process() {
    let mut process =
        BoundedProcess::spawn(&config(&["-c", "sleep 30"], Duration::from_millis(300)))
            .expect("spawn");
    let error = error_until(&mut process, Duration::from_secs(5));
    assert!(
        matches!(error, ProcError::LifetimeExceeded),
        "expected the lifetime, got {error:?}"
    );
}

#[test]
fn stderr_over_the_cap_ends_the_session() {
    let mut config = config(
        &[
            "-c",
            // `exec sleep` keeps the child fork-free: the NPROC ceiling is
            // part of the discipline, and a plain `; sleep` would need a
            // fork the ceiling may not grant on a busy machine.
            "echo 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa' >&2; exec sleep 30",
        ],
        Duration::from_secs(30),
    );
    config.max_stderr_bytes = 8;
    let mut process = BoundedProcess::spawn(&config).expect("spawn");
    let error = error_until(&mut process, Duration::from_secs(5));
    assert!(
        matches!(error, ProcError::StderrCapExceeded),
        "expected the stderr cap, got {error:?}"
    );
    // The tail kept only what fits, for the diagnosis.
    assert!(
        process.stderr_tail().starts_with(b"aaaaaaaa"),
        "tail: {:?}",
        process.stderr_tail()
    );
}

#[test]
fn an_inbound_frame_over_the_cap_is_refused() {
    let mut config = config(
        &["-c", "awk 'BEGIN{s=\"x\";for(i=0;i<16;i++)s=s s;print s}'"],
        Duration::from_secs(30),
    );
    config.max_frame_bytes = 4096;
    let mut process = BoundedProcess::spawn(&config).expect("spawn");
    let error = error_until(&mut process, Duration::from_secs(5));
    assert!(
        matches!(error, ProcError::FrameTooLarge),
        "expected the frame cap, got {error:?}"
    );
}

#[test]
fn an_outbound_frame_over_the_cap_is_refused_before_a_byte_moves() {
    let mut config = config(&["-c", "sleep 30"], Duration::from_secs(30));
    config.max_frame_bytes = 1024;
    let mut process = BoundedProcess::spawn(&config).expect("spawn");
    let frame = json!({"blob": "x".repeat(4096)});
    let error = process.write(&frame).expect_err("write must refuse");
    assert!(
        matches!(error, ProcError::OutboundFrameTooLarge),
        "expected the outbound cap, got {error:?}"
    );
    // The child never saw anything: the refusal happened first.
    assert!(process.stderr_tail().is_empty());
}

#[test]
fn a_write_deadline_kills_a_child_that_stops_reading() {
    let mut config = config(&["-c", "sleep 30"], Duration::from_secs(30));
    config.write_timeout = Duration::from_millis(300);
    // The frame must fit the cap so the refusal is the deadline, not the
    // byte limit: 2 MiB frame, 4 MiB cap, 64 KiB pipe.
    config.max_frame_bytes = 4 << 20;
    let mut process = BoundedProcess::spawn(&config).expect("spawn");
    let frame = json!({"blob": "x".repeat(1 << 21)});
    let error = process
        .write(&frame)
        .expect_err("write must hit the deadline");
    assert!(
        matches!(error, ProcError::WriteDeadline),
        "expected the write deadline, got {error:?}"
    );
    let exit = process.kill().expect("kill after deadline");
    assert_eq!(exit.signal, Some(9));
}

#[test]
fn wait_reports_the_exit_status() {
    let mut process =
        BoundedProcess::spawn(&config(&["-c", "exit 3"], Duration::from_secs(30))).expect("spawn");
    let exit = loop {
        match process.wait(Duration::from_millis(100)).expect("wait") {
            Some(exit) => break exit,
            None => continue,
        }
    };
    assert_eq!(exit.code, Some(3));
    assert!(!exit.success);
}

#[test]
fn an_unsuccessful_exit_at_eof_is_an_error_not_clean_eof() {
    let mut process =
        BoundedProcess::spawn(&config(&["-c", "exit 7"], Duration::from_secs(30))).expect("spawn");
    // Deterministic synchronization: the child is reaped before the
    // read, so the exit status is known — no sleep, no retry to
    // observe the EOF itself.
    let exit = process
        .wait(Duration::from_secs(5))
        .expect("wait")
        .expect("exit");
    assert_eq!(exit.code, Some(7));
    let error = error_until(&mut process, Duration::from_secs(5));
    match error {
        ProcError::ExitFailure(exit) => assert_eq!(exit.code, Some(7)),
        other => panic!("expected the exit failure, got {other:?}"),
    }
}

#[test]
fn a_closed_pipe_is_eof_at_a_zero_timeout() {
    let mut process =
        BoundedProcess::spawn(&config(&["-c", "exit 0"], Duration::from_secs(30))).expect("spawn");
    // The child is reaped first, so the pipe is certainly closed: the
    // read classifies the result before it consults the clock, and a
    // zero timeout still sees the end of the stream.
    let exit = process
        .wait(Duration::from_secs(5))
        .expect("wait")
        .expect("exit");
    assert!(exit.success, "clean child must exit cleanly: {exit:?}");
    match process.read_stream(Duration::ZERO) {
        Ok(RawRead::Eof) => (),
        other => panic!("expected EOF, got {other:?}"),
    }
    // The framed face reads the same closed pipe as EOF.
    match process.read_raw(Duration::ZERO) {
        Ok(RawRead::Eof) => (),
        other => panic!("expected EOF, got {other:?}"),
    }
}

#[test]
fn a_failed_exit_at_eof_is_an_error_on_the_framed_face_and_eof_on_the_stream_face() {
    let mut process =
        BoundedProcess::spawn(&config(&["-c", "exit 7"], Duration::from_secs(30))).expect("spawn");
    let exit = process
        .wait(Duration::from_secs(5))
        .expect("wait")
        .expect("exit");
    assert_eq!(exit.code, Some(7));
    // The framed face refuses to call a failed child a clean EOF.
    match process.read(Duration::ZERO) {
        Err(ProcError::ExitFailure(exit)) => assert_eq!(exit.code, Some(7)),
        other => panic!("expected the exit failure, got {other:?}"),
    }
    // The stream face keeps the raw EOF: the status is collected with
    // `wait`, never folded into the stream.
    match process.read_stream(Duration::ZERO) {
        Ok(RawRead::Eof) => (),
        other => panic!("expected EOF, got {other:?}"),
    }
}

#[test]
fn a_live_child_at_a_zero_timeout_is_a_timeout_not_eof() {
    let mut process = BoundedProcess::spawn(&config(&["-c", "sleep 30"], Duration::from_secs(30)))
        .expect("spawn");
    // The child is alive and its pipe is open: the zero timeout is a
    // timeout on both faces, and the read returns at once — an open
    // pipe is never mistaken for a closed one.
    match process.read_stream(Duration::ZERO) {
        Ok(RawRead::Timeout) => (),
        other => panic!("expected a timeout, got {other:?}"),
    }
    match process.read(Duration::ZERO) {
        Ok(ProcessRead::Timeout) => (),
        other => panic!("expected a timeout, got {other:?}"),
    }
    let _ = process.kill();
}

#[test]
fn raw_reads_expose_bounded_bytes_for_alternate_framing() {
    let mut process =
        BoundedProcess::spawn(&config(&["-c", "printf 'abc'"], Duration::from_secs(30)))
            .expect("spawn");
    let mut seen = Vec::new();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        match process
            .read_raw(Duration::from_millis(200))
            .expect("raw read")
        {
            RawRead::Bytes(bytes) => seen.extend_from_slice(&bytes),
            RawRead::Timeout if std::time::Instant::now() < deadline => continue,
            RawRead::Timeout => panic!("raw read never reached EOF"),
            RawRead::Eof => break,
        }
    }
    assert_eq!(seen, b"abc");
}

#[test]
fn drop_kills_the_whole_process_group() {
    let pid;
    {
        let mut config = config(
            &["-c", "sleep 30 & sleep 30 & wait"],
            Duration::from_secs(30),
        );
        // The `&` jobs need forks: grant enough processes that the
        // ceiling this machine already runs under cannot starve the
        // discipline the test is exercising.
        config.max_processes = 2048;
        let process = BoundedProcess::spawn(&config).expect("spawn");
        pid = process.pid();
        // The group must still be alive at hand-off, or the test below
        // would pass vacuously.
        assert!(leader_alive(pid), "group leader died early");
    } // Drop: no shutdown call, no kill call.
    let mut gone = false;
    for _ in 0..200 {
        if !group_alive(pid) {
            gone = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(gone, "process group {pid} survived Drop");
}

#[test]
fn kill_reaches_children_in_the_group() {
    let mut config = config(
        &["-c", "sleep 30 & sleep 30 & wait"],
        Duration::from_secs(30),
    );
    // Same as above: the `&` jobs need forks the default ceiling could
    // refuse on a busy machine.
    config.max_processes = 2048;
    let mut process = BoundedProcess::spawn(&config).expect("spawn");
    let pid = process.pid();
    let exit = process.kill().expect("kill");
    assert_eq!(exit.signal, Some(9));
    let mut gone = false;
    for _ in 0..200 {
        if !group_alive(pid) {
            gone = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(gone, "interpreter children survived the group kill");
}

#[test]
fn a_missing_executable_is_a_spawn_error_not_a_panic() {
    let mut config = config(&["-c", "true"], Duration::from_secs(1));
    config.executable = "/nonexistent-zio-proc-probe".into();
    match BoundedProcess::spawn(&config).map(|_process| ()) {
        Err(ProcError::Backend(ProcBackend::Spawn(_))) => (),
        other => panic!("expected a spawn error, got {other:?}"),
    }
}

#[test]
fn a_frame_that_is_not_json_is_a_protocol_error() {
    let mut process =
        BoundedProcess::spawn(&config(&["-c", "echo 'not json'"], Duration::from_secs(30)))
            .expect("spawn");
    let error = error_until(&mut process, Duration::from_secs(5));
    assert!(
        matches!(error, ProcError::InvalidFrame(_)),
        "expected an invalid frame, got {error:?}"
    );
}

//! Sidecar spawn probe: the no-jail spawn path (granted executable,
//! rlimits, frame contract) end to end. On macOS this is the only
//! exercise launch() gets — the jail refuses on non-Linux before spawn.

use std::path::PathBuf;

use zio_host::HostPolicy;
use zio_host::transport::RawRead;
use zio_host::transport::process::{Process, ProcessConfig, ProcessRead};

fn sidecar_policy(executable: &str) -> HostPolicy {
    HostPolicy {
        process: true,
        sidecars: vec![PathBuf::from(executable)],
        read_roots: vec![PathBuf::from("/usr"), PathBuf::from("/bin")],
        ..HostPolicy::default()
    }
}

#[test]
fn sidecar_spawns_python_and_reads_a_frame() {
    let policy = sidecar_policy("/usr/bin/python3");
    // The mock is this crate's own fixture (it used to live under the
    // loom app's tools, and moved here when loom became its own
    // repository): locate it relative to this crate, never an absolute
    // checkout path, so the test runs wherever the repository is cloned.
    let mock_script = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/mock-agent-cli.py")
        .canonicalize()
        .expect("mock-agent-cli.py exists beside this test");
    let config = ProcessConfig::from_json(
        serde_json::json!({
            "executable": "/usr/bin/python3",
            "argv": [mock_script, "--prompt", "hi"],
            "cwd": "/usr",
            "timeout-ms": 10000
        }),
        &policy,
    )
    .expect("config");
    let mut process = Process::start_sidecar(&config, &policy).expect("sidecar spawn");
    // Frame mode and raw mode are exclusive on the same handle.
    assert!(
        process
            .read_bytes(std::time::Duration::ZERO)
            .unwrap_err()
            .to_string()
            .contains("not raw bytes")
    );
    // Drain to EOF: the mock streams a status frame, then the result.
    let mut seen = String::new();
    loop {
        match process
            .read(std::time::Duration::from_millis(500))
            .expect("read")
        {
            ProcessRead::Frame(frame) => seen.push_str(&frame.to_string()),
            ProcessRead::Timeout => continue,
            ProcessRead::Eof => break,
        }
    }
    // The exit carries the child's stderr: an empty frame stream with no
    // diagnosis is undiscoverable, so name why the sidecar said nothing.
    let exit = process.kill().expect("kill");
    assert!(
        seen.contains("mock agent"),
        "frames: {seen} — code {:?} signal {:?} stderr: {}",
        exit.code,
        exit.signal,
        String::from_utf8_lossy(&exit.stderr)
    );
}

#[test]
fn an_ungranted_executable_is_refused_not_run() {
    let mut policy = sidecar_policy("/usr/bin/python3");
    policy.read_roots.push(PathBuf::from("/bin"));
    let config = ProcessConfig::from_json(
        serde_json::json!({
            "executable": "/bin/echo", "argv": ["hi"], "cwd": "/usr",
            "timeout-ms": 10000
        }),
        &policy,
    )
    .expect("config");
    let error = match Process::start_sidecar(&config, &policy) {
        Err(error) => error,
        Ok(_) => panic!("non-granted sidecar must refuse"),
    };
    assert!(
        error.to_string().contains("not a granted sidecar"),
        "{error}"
    );
}

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
        .canonicalize()
        .expect("fixture exists beside this test")
}

fn raw_config(script: &PathBuf, extra_arg: Option<&str>, policy: &HostPolicy) -> ProcessConfig {
    let mut argv = vec![serde_json::json!(script)];
    if let Some(argument) = extra_arg {
        argv.push(serde_json::json!(argument));
    }
    ProcessConfig::from_json(
        serde_json::json!({
            "executable": "/usr/bin/python3",
            "argv": argv,
            "cwd": "/usr",
            "framing": "raw",
            "timeout-ms": 10000,
            "max-stderr-bytes": 4096
        }),
        policy,
    )
    .expect("raw config")
}

#[test]
fn raw_sidecar_roundtrips_bytes_and_separates_timeout_from_eof() {
    let policy = sidecar_policy("/usr/bin/python3");
    let config = raw_config(&fixture("raw-echo.py"), None, &policy);
    let mut process = Process::start_sidecar(&config, &policy).expect("raw sidecar spawn");
    // Byte-exact stdin: NUL, high bytes and a newline must all arrive
    // unchanged, and no frame delimiter may be added.
    let payload: Vec<u8> = vec![0, 0xff, b'r', b'a', b'w', b'\n', 0x80, 0x7f];
    process.write_bytes(&payload).expect("write exact bytes");
    // The fixture blocks until stdin EOF, so a read now must be a
    // timeout — never EOF, which would mistake a slow child for a done
    // one.
    match process
        .read_bytes(std::time::Duration::from_millis(50))
        .expect("timeout read")
    {
        RawRead::Timeout => {}
        other => panic!("expected timeout before stdin EOF, got {other:?}"),
    }
    process.close_stdin();
    let mut echoed = Vec::new();
    loop {
        match process
            .read_bytes(std::time::Duration::from_secs(5))
            .expect("read bytes")
        {
            RawRead::Bytes(bytes) => echoed.extend_from_slice(&bytes),
            RawRead::Timeout => continue,
            RawRead::Eof => break,
        }
    }
    assert_eq!(echoed, payload, "stdout is byte-exact");
    let exit = process
        .wait(std::time::Duration::from_secs(5))
        .expect("wait")
        .expect("exit");
    assert_eq!(exit.code, Some(0));
    assert!(
        String::from_utf8_lossy(&process.stderr_tail()).contains("raw-echo: eof"),
        "bounded stderr tail is readable while the session is open"
    );
    assert_eq!(process.kill().expect("reap").code, Some(0));
}

#[test]
fn raw_sidecar_reports_failed_exit_and_stderr() {
    let policy = sidecar_policy("/usr/bin/python3");
    let config = raw_config(&fixture("raw-echo.py"), Some("--fail"), &policy);
    let mut process = Process::start_sidecar(&config, &policy).expect("raw sidecar spawn");
    process.write_bytes(b"x").expect("write");
    process.close_stdin();
    let mut echoed = Vec::new();
    loop {
        match process.read_bytes(std::time::Duration::from_secs(5)) {
            Ok(RawRead::Bytes(bytes)) => echoed.extend_from_slice(&bytes),
            Ok(RawRead::Timeout) => continue,
            // EOF is EOF even though the child exits 7: the stream never
            // races the monitor's exit record, and the status is read
            // below.
            Ok(RawRead::Eof) => break,
            Err(error) => panic!("stdout EOF must not be an error: {error}"),
        }
    }
    assert_eq!(echoed, b"x", "bytes before EOF are not lost");
    let exit = process
        .wait(std::time::Duration::from_secs(5))
        .expect("wait")
        .expect("exit");
    assert_eq!(exit.code, Some(7));
    assert!(String::from_utf8_lossy(&exit.stderr).contains("raw-echo: eof"));
}

#[test]
fn raw_framing_is_refused_outside_a_granted_sidecar() {
    let policy = sidecar_policy("/usr/bin/python3");
    let config = raw_config(&fixture("raw-echo.py"), None, &policy);
    let error = match Process::start(&config, &policy) {
        Err(error) => error,
        Ok(_) => panic!("the jail path must refuse raw framing"),
    };
    assert!(error.to_string().contains("sidecar-only"), "{error}");
    let config = ProcessConfig::from_json(
        serde_json::json!({
            "executable": "/bin/echo",
            "argv": ["raw"],
            "cwd": "/usr",
            "framing": "raw",
            "timeout-ms": 1000
        }),
        &policy,
    )
    .expect("config");
    let error = match Process::start_sidecar(&config, &policy) {
        Err(error) => error,
        Ok(_) => panic!("non-granted raw sidecar must refuse"),
    };
    assert!(
        error.to_string().contains("not a granted sidecar"),
        "{error}"
    );
}

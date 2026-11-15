//! Sidecar spawn probe: the no-jail spawn path (granted executable,
//! rlimits, frame contract) end to end. On macOS this is the only
//! exercise launch() gets — the jail refuses on non-Linux before spawn.

use std::path::PathBuf;

use zio_host::HostPolicy;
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

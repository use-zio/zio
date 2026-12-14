//! The py/ engine family through the real app launcher: interpreter and
//! bridge are launcher grants (`--app-py-python` / `--app-py-bridge`),
//! the sidecar is a real python3 process speaking NDJSON, and the
//! session persists across evals until `py/close`. A half grant is a
//! launcher mistake, refused before any app code runs.

use std::path::PathBuf;
use std::process::Command;

/// The sidecar must be a real interpreter; macOS and CI runners ship one
/// at one of these fixed locations. No PATH search: the launcher grants
/// an absolute path, so the test grants exactly what it found.
fn python3() -> Option<PathBuf> {
    [
        "/usr/bin/python3",
        "/usr/local/bin/python3",
        "/opt/homebrew/bin/python3",
    ]
    .iter()
    .map(PathBuf::from)
    .find(|p| p.exists())
}

fn write_main(dir: &PathBuf, body: &str) -> PathBuf {
    std::fs::create_dir_all(dir).expect("create app dir");
    let path = dir.join("main.zio");
    std::fs::write(&path, body).expect("write main.zio");
    path
}

#[test]
fn py_sidecar_evals_and_calls_through_app_path() {
    let Some(python) = python3() else {
        eprintln!("skip: no python3 at the known absolute locations");
        return;
    };
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let bridge = root.join("contribs/python/bridge.py");
    assert!(bridge.exists(), "bridge script ships in the repo");
    let dir = std::env::temp_dir().join(format!("zio_py_app_{}", std::process::id()));
    let main = write_main(
        &dir,
        r#"(defun main (argv config)
             (py/start)
             (println "engine:" (get (get (language-capabilities) :engines) :py))
             (println "eval:" (py/eval "1 + 1"))
             (println "call:" (py/call "math" "gcd" [48 18]))
             (println "persist:" (do (py/eval "setattr(__import__('builtins'), 'zio_total', 40)")
                                     (py/eval "zio_total + 2")))
             (py/close)
             nil)"#,
    );
    let output = Command::new(env!("CARGO_BIN_EXE_zio"))
        .arg("--app")
        .arg(&main)
        .arg("--app-root")
        .arg(&dir)
        .arg("--app-py-python")
        .arg(&python)
        .arg("--app-py-bridge")
        .arg(&bridge)
        .env("ZIO_APP_ENTRY", "main")
        .output()
        .expect("run zio app");
    let _ = std::fs::remove_dir_all(&dir);
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(output.status.success(), "app run failed: {stderr}");
    assert!(stdout.contains("engine: true"), "engines probe: {stdout}");
    assert!(stdout.contains("eval: 2"), "py/eval arithmetic: {stdout}");
    assert!(stdout.contains("call: 6"), "py/call math.gcd: {stdout}");
    assert!(stdout.contains("persist: 42"), "session persists: {stdout}");
}

#[test]
fn half_py_grant_is_a_launcher_error() {
    let dir = std::env::temp_dir().join(format!("zio_py_half_{}", std::process::id()));
    let main = write_main(&dir, r#"(defun main (argv config) nil)"#);
    let output = Command::new(env!("CARGO_BIN_EXE_zio"))
        .arg("--app")
        .arg(&main)
        .arg("--app-root")
        .arg(&dir)
        // Only the interpreter is named: a half grant is a launcher
        // mistake, not a default to guess.
        .arg("--app-py-python")
        .arg("/usr/bin/python3")
        .env("ZIO_APP_ENTRY", "main")
        .output()
        .expect("run zio app");
    let _ = std::fs::remove_dir_all(&dir);
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(!output.status.success(), "half grant must refuse");
    assert!(
        stderr.contains("must be granted together"),
        "refusal names the rule: {stderr}"
    );
}

// ── Mature-parity values: the binary envelope and the numeric profile ──

/// The reserved key of the binary envelope; `contribs/python/bridge.py`
/// documents it and the Rust half lives in `zio_py`'s wire module.
const BYTES_KEY: &str = "__zio_bytes__";

fn bridge() -> PathBuf {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../contribs/python/bridge.py");
    assert!(path.exists(), "bridge script ships in the repo");
    path
}

/// Run one batch of NDJSON request frames through the real bridge and
/// return its reply lines, in order. The bridge exits at stdin EOF, so a
/// batch needs no interactive framing.
fn bridge_replies(
    python: &std::path::Path,
    bridge: &std::path::Path,
    site_dir: Option<&std::path::Path>,
    frames: &[String],
) -> Vec<String> {
    use std::io::Write;
    let mut command = Command::new(python);
    command.arg("-I");
    if site_dir.is_some() {
        // Package mode: the launcher's roots are the whole third-party
        // import surface, exactly as `PyPolicy::with_import_roots` spawns.
        command.arg("-S");
    }
    command.arg("-u").arg(bridge);
    if let Some(dir) = site_dir {
        command.arg("--site-dir").arg(dir);
    }
    let mut child = command
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn the bridge");
    {
        let mut stdin = child.stdin.take().expect("bridge stdin");
        for frame in frames {
            writeln!(stdin, "{frame}").expect("write a request frame");
        }
    }
    let output = child.wait_with_output().expect("bridge exits at EOF");
    assert!(
        output.status.success(),
        "bridge failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .expect("bridge stdout is UTF-8")
        .lines()
        .map(str::to_string)
        .collect()
}

fn envelope(payload: &str) -> String {
    format!("{{\"{BYTES_KEY}\": \"{payload}\"}}")
}

fn call_frame(id: u64, module: &str, function: &str, args: &str) -> String {
    format!(
        "{{\"id\": {id}, \"operation\": {{\"op\": \"call\", \"module\": \"{module}\", \
         \"function\": \"{function}\", \"args\": {args}}}}}"
    )
}

fn eval_frame(id: u64, expression: &str) -> String {
    format!("{{\"id\": {id}, \"operation\": {{\"op\": \"eval\", \"expression\": {expression}}}}}")
}

fn error_class(reply: &str) -> String {
    let value = zio_core::builtins::json::parse_str(reply).expect("reply is JSON");
    value
        .get("error")
        .and_then(|error| error.get("class"))
        .and_then(|class| class.as_str())
        .unwrap_or("")
        .to_string()
}

fn result_text(reply: &str) -> String {
    let value = zio_core::builtins::json::parse_str(reply).expect("reply is JSON");
    value
        .get("result")
        .map(|result| result.to_string())
        .unwrap_or_default()
}

fn result_payload(reply: &str) -> String {
    let value = zio_core::builtins::json::parse_str(reply).expect("reply is JSON");
    value
        .get("result")
        .and_then(|result| result.get(BYTES_KEY))
        .and_then(|payload| payload.as_str())
        .unwrap_or("")
        .to_string()
}

/// Run one app whose `main` is `body`, granting the real interpreter and
/// bridge. Returns `(success, stdout, stderr)`.
fn run_app(dir: &PathBuf, body: &str) -> (bool, String, String) {
    let main = write_main(dir, body);
    let python = python3().expect("caller checked python3");
    let output = Command::new(env!("CARGO_BIN_EXE_zio"))
        .arg("--app")
        .arg(&main)
        .arg("--app-root")
        .arg(dir)
        .arg("--app-py-python")
        .arg(&python)
        .arg("--app-py-bridge")
        .arg(bridge())
        .env("ZIO_APP_ENTRY", "main")
        .output()
        .expect("run zio app");
    let _ = std::fs::remove_dir_all(dir);
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// A Buffer is the envelope in both directions: it reaches Python as
/// `bytes`, and a `bytes` result comes back as a Buffer. The empty case and
/// a payload above 100 KiB pin the empty payload and a frame that needs a
/// real length, not a scalar.
#[test]
fn py_sidecar_round_trips_buffers_through_the_envelope() {
    let Some(_python) = python3() else {
        eprintln!("skip: no python3 at the known absolute locations");
        return;
    };
    let dir = std::env::temp_dir().join(format!("zio_py_bytes_{}", std::process::id()));
    let (ok, stdout, stderr) = run_app(
        &dir,
        r#"(defun main (argv config)
             (py/start)
             (println "empty:" (buffer-length (py/call "binascii" "hexlify" [(bytes 0)])))
             (println "small:" (buffer->string (py/call "binascii" "hexlify" [(bytes "hi")])))
             (println "unhex:" (buffer->string (py/call "binascii" "unhexlify" ["68656c6c6f"])))
             (println "big-hex:" (buffer-length (py/call "binascii" "hexlify" [(bytes 131072)])))
             (println "big-crc:" (py/call "zlib" "crc32" [(bytes 131072)]))
             (println "digest:" (buffer-length (py/call "hashlib" "pbkdf2_hmac"
                                                        ["sha256" (bytes "hi") (bytes "salt") 1])))
             (py/close)
             nil)"#,
    );
    assert!(ok, "app run failed: {stderr}");
    for expected in [
        "empty: 0",
        "small: 6869",
        "unhex: hello",
        "big-hex: 262144",
        "big-crc: 2129186253",
        "digest: 32",
    ] {
        assert!(
            stdout.contains(expected),
            "missing {expected:?} in: {stdout}"
        );
    }
}

/// i64 is the JSON integer profile on both sides, and a Python bool is
/// never retyped as `1` (nor `1` as a bool).
#[test]
fn py_sidecar_keeps_i64_exact_and_bool_distinct_from_int() {
    let Some(_python) = python3() else {
        eprintln!("skip: no python3 at the known absolute locations");
        return;
    };
    let dir = std::env::temp_dir().join(format!("zio_py_int_{}", std::process::id()));
    let (ok, stdout, stderr) = run_app(
        &dir,
        r#"(defun main (argv config)
             (py/start)
             (println "max-return:" (py/eval "9223372036854775807"))
             (println "min-return:" (py/eval "-9223372036854775808"))
             (println "max-arg:" (py/call "json" "dumps" [(py/eval "9223372036854775807")]))
             (println "min-arg:" (py/call "json" "dumps" [(py/eval "-9223372036854775808")]))
             (println "bool-return:" (py/eval "True"))
             (println "int-return:" (py/eval "1"))
             (println "bool-arg:" (py/call "json" "dumps" [true]))
             (println "int-arg:" (py/call "json" "dumps" [1]))
             (println "bool-type:" (py/eval "type(True).__name__"))
             (println "int-type:" (py/eval "type(1).__name__"))
             (py/close)
             nil)"#,
    );
    assert!(ok, "app run failed: {stderr}");
    for expected in [
        "max-return: 9223372036854775807",
        "min-return: -9223372036854775808",
        "max-arg: 9223372036854775807",
        "min-arg: -9223372036854775808",
        "bool-return: true",
        "int-return: 1",
        "bool-arg: true",
        "int-arg: 1",
    ] {
        assert!(
            stdout.contains(expected),
            "missing {expected:?} in: {stdout}"
        );
    }
}

/// Non-finite floats are refused by class before any frame is written, a
/// Python exception arrives typed with its class and message, and neither
/// leaves the session unusable.
#[test]
fn py_sidecar_refuses_nonfinite_floats_and_survives_python_errors() {
    let Some(_python) = python3() else {
        eprintln!("skip: no python3 at the known absolute locations");
        return;
    };
    let dir = std::env::temp_dir().join(format!("zio_py_err_{}", std::process::id()));
    let (ok, stdout, stderr) = run_app(
        &dir,
        r#"(defun main (argv config)
             (py/start)
             (println "nan:" (try (py/eval "float('nan')") (catch any e (get e :message))))
             (println "inf:" (try (py/eval "float('inf')") (catch any e (get e :message))))
             (println "boom:" (try (py/call "math" "sqrt" ["nope"])
                                   (catch any e (get e :message))))
             (println "alive:" (py/eval "6 * 7"))
             (py/close)
             nil)"#,
    );
    assert!(ok, "app run failed: {stderr}");
    assert!(
        stdout.contains("nan: nonfinite"),
        "NaN is refused by class: {stdout}"
    );
    assert!(
        stdout.contains("inf: nonfinite"),
        "Infinity is refused by class: {stdout}"
    );
    assert!(
        stdout.contains("boom: python-error: TypeError"),
        "an exception carries its class and message: {stdout}"
    );
    assert!(
        stdout.contains("alive: 42"),
        "the session survives: {stdout}"
    );
}

/// The envelope key is reserved: a Zio map that uses it is refused by
/// name instead of being sent as bytes, and the session stays usable.
#[test]
fn py_sidecar_refuses_the_reserved_envelope_key() {
    let Some(_python) = python3() else {
        eprintln!("skip: no python3 at the known absolute locations");
        return;
    };
    let dir = std::env::temp_dir().join(format!("zio_py_reserved_{}", std::process::id()));
    let (ok, stdout, stderr) = run_app(
        &dir,
        r#"(defun main (argv config)
             (py/start)
             (println "reserved:" (try (py/call "binascii" "hexlify"
                                                [{"__zio_bytes__" "6869"}])
                                       (catch any e (get e :message))))
             (println "alive:" (py/eval "2 + 2"))
             (py/close)
             nil)"#,
    );
    assert!(ok, "app run failed: {stderr}");
    assert!(
        stdout.contains("reserved: invalid-input: reserved JSON object key"),
        "the reserved key is refused by name: {stdout}"
    );
    assert!(
        stdout.contains("alive: 4"),
        "the session survives: {stdout}"
    );
}

/// The bridge is the envelope's validator: malformed base64, a non-string
/// payload, a reserved key with extra members, and a tree nested past the
/// fixed depth are all refused with a class, and the session still answers
/// the next frame.
#[test]
fn py_bridge_refuses_malformed_binary_envelopes() {
    let Some(python) = python3() else {
        eprintln!("skip: no python3 at the known absolute locations");
        return;
    };
    let mut deep = envelope("aGk=");
    for _ in 0..70 {
        deep = format!("[{deep}]");
    }
    let frames = vec![
        call_frame(1, "binascii", "hexlify", &format!("[{}]", envelope("!!!"))),
        call_frame(
            2,
            "binascii",
            "hexlify",
            &format!("[{{\"{BYTES_KEY}\": 5}}]"),
        ),
        call_frame(
            3,
            "binascii",
            "hexlify",
            &format!("[{{\"{BYTES_KEY}\": \"aGk=\", \"x\": 1}}]"),
        ),
        call_frame(4, "binascii", "hexlify", &format!("[{deep}]")),
        call_frame(5, "binascii", "hexlify", &format!("[{}]", envelope("aGk="))),
        eval_frame(6, "\"{'__zio_bytes__': 'aGk='}\""),
        eval_frame(7, "\"1 + 1\""),
    ];
    let replies = bridge_replies(&python, &bridge(), None, &frames);
    assert_eq!(
        replies.len(),
        frames.len(),
        "one reply per frame: {replies:?}"
    );
    for (index, reply) in replies.iter().take(4).enumerate() {
        assert_eq!(
            error_class(reply),
            "invalid-input",
            "frame {}: {reply}",
            index + 1
        );
    }
    assert_eq!(
        result_payload(&replies[4]),
        "Njg2OQ==",
        "bytes reach the callee and come back: {}",
        replies[4]
    );
    assert_eq!(
        error_class(&replies[5]),
        "unserializable",
        "a result map may not use the reserved key: {}",
        replies[5]
    );
    assert_eq!(
        result_text(&replies[6]),
        "2",
        "the session survives every refusal: {}",
        replies[6]
    );
}

/// Package mode (`-I -S` plus one launcher root) carries Buffers through
/// the same envelope: the vendored module sees `bytes`, and its `bytes`
/// result comes back wrapped.
#[test]
fn py_package_mode_carries_buffers_through_the_envelope() {
    let Some(python) = python3() else {
        eprintln!("skip: no python3 at the known absolute locations");
        return;
    };
    let root = std::env::temp_dir().join(format!("zio_py_pkg_bytes_{}", std::process::id()));
    std::fs::create_dir_all(&root).expect("create the package root");
    std::fs::write(
        root.join("probe_bytes.py"),
        "import hashlib\n\n\ndef echo(data):\n    return bytes(data)\n\n\n\
         def digest(data):\n    return hashlib.sha256(data).digest()\n",
    )
    .expect("write the probe module");
    let frames = vec![
        call_frame(1, "probe_bytes", "echo", &format!("[{}]", envelope("aGk="))),
        call_frame(
            2,
            "probe_bytes",
            "digest",
            &format!("[{}]", envelope("YWJj")),
        ),
    ];
    let replies = bridge_replies(&python, &bridge(), Some(&root), &frames);
    let _ = std::fs::remove_dir_all(&root);
    assert_eq!(
        result_payload(&replies[0]),
        "aGk=",
        "package mode echoes bytes: {}",
        replies[0]
    );
    assert_eq!(
        result_payload(&replies[1]),
        "ungWv48Bz+pBQUDeXa4iI7ADYaOWF3qctBD/YfIAFa0=",
        "package mode digests bytes: {}",
        replies[1]
    );
}

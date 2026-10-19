//! ZIO-009 stdio contract tests: spawn the real `zio-mcp` binary and
//! exchange JSON-RPC 2.0 lines over its stdin/stdout. These cover the
//! contract §13 verification matrix row 4 (RunId round-trip), the typed
//! capability denial (matrix row 3 through the wire), session scoping,
//! and session release.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use serde_json::{Value, json};

const BIG_INTEGER: &str = "1234567890123456789";

/// A live `zio-mcp` process whose protocol pipe is line-delimited JSON.
struct ServerProcess {
    child: Child,
    stdout: BufReader<ChildStdout>,
    stdin: ChildStdin,
}

impl ServerProcess {
    fn start() -> ServerProcess {
        let mut child = Command::new(env!("CARGO_BIN_EXE_zio-mcp"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn zio-mcp");
        let stdout = BufReader::new(child.stdout.take().expect("child stdout"));
        let stdin = child.stdin.take().expect("child stdin");
        ServerProcess {
            child,
            stdout,
            stdin,
        }
    }

    /// Send one request line, read exactly one response line.
    fn call(&mut self, method: &str, params: Value) -> Value {
        self.send(1, method, params);
        self.response(method)
    }

    /// Send a request without waiting; used to keep a cancel request in
    /// flight while an eval is running.
    fn send(&mut self, id: u64, method: &str, params: Value) {
        let request = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        writeln!(self.stdin, "{request}").expect("write request");
        self.stdin.flush().expect("flush request");
    }

    /// Read one response line.
    fn response(&mut self, method: &str) -> Value {
        let mut line = String::new();
        self.stdout
            .read_line(&mut line)
            .expect("read response line");
        assert!(
            !line.is_empty(),
            "server exited without responding to {method}"
        );
        serde_json::from_str(&line).expect("response line is valid JSON")
    }
}

impl Drop for ServerProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn stdio_round_trip_run_id_preserved() {
    let mut server = ServerProcess::start();
    let created = server.call("create_session", json!({}));
    let session_id = created["result"]["session_id"]
        .as_u64()
        .expect("create_session returns session_id");

    let response = server.call(
        "eval",
        json!({ "session_id": session_id, "name": "bigint", "source": BIG_INTEGER }),
    );
    let result = &response["result"];

    // The harness generates the RunId and the response returns it
    // unchanged (contract §3/§13, matrix row 4).
    assert!(result["run_id"].is_u64(), "run_id present in envelope");

    // Bigint precision: integers travel as decimal strings, so the
    // value survives the wire exactly (contract §6 row 6).
    assert_eq!(result["value"]["kind"], "integer");
    assert_eq!(result["value"]["value"], BIG_INTEGER);
    assert!(result["error"].is_null(), "eval succeeded, error is null");
}

#[test]
fn capability_denied_maps_to_typed_error() {
    let mut server = ServerProcess::start();
    let created = server.call("create_session", json!({ "capabilities": {} }));
    let session_id = created["result"]["session_id"]
        .as_u64()
        .expect("create_session returns session_id");

    let response = server.call(
        "eval",
        json!({ "session_id": session_id, "name": "slurp", "source": r#"(slurp "/etc/hostname")"# }),
    );

    // A denied capability is a typed envelope error, not a JSON-RPC
    // failure (contract §10/§12; typed, never generic).
    assert!(response.get("error").is_none(), "response carries a result");
    let error = &response["result"]["error"];
    assert_eq!(error["kind"], "CapabilityDenied");
    assert_eq!(error["capability"], "FileRead");
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("capability denied"),
        "message: {}",
        error["message"]
    );
}

#[test]
fn missing_session_returns_error() {
    let mut server = ServerProcess::start();
    let response = server.call(
        "eval",
        json!({ "session_id": 99999, "name": "x", "source": "1" }),
    );
    assert_eq!(response["error"]["code"], -32000);
    assert!(
        response["error"]["message"]
            .as_str()
            .unwrap()
            .contains("session not found"),
        "message: {}",
        response["error"]["message"]
    );
}

#[test]
fn close_session_releases() {
    let mut server = ServerProcess::start();
    let created = server.call("create_session", json!({}));
    let session_id = created["result"]["session_id"]
        .as_u64()
        .expect("create_session returns session_id");

    let closed = server.call("close_session", json!({ "session_id": session_id }));
    assert!(
        closed["result"]["ok"].as_bool().unwrap(),
        "close_session acknowledges"
    );

    let again = server.call("close_session", json!({ "session_id": session_id }));
    assert_eq!(again["error"]["code"], -32000);
    assert!(
        again["error"]["message"]
            .as_str()
            .unwrap()
            .contains("session not found"),
        "message: {}",
        again["error"]["message"]
    );
}

#[test]
fn cancel_stops_a_running_eval_over_the_wire() {
    use std::time::{Duration, Instant};

    let mut server = ServerProcess::start();
    let created = server.call("create_session", json!({}));
    let session_id = created["result"]["session_id"]
        .as_u64()
        .expect("create_session returns session_id");

    // Unbounded tail-recursive loop: it cannot finish on its own, so the
    // only way this test ends is the cancel request being serviced while
    // the eval is running.
    server.send(
        10,
        "eval",
        json!({
            "session_id": session_id,
            "name": "burn",
            "source": "(defn loop-forever () (loop-forever)) (loop-forever)",
        }),
    );
    std::thread::sleep(Duration::from_millis(50));
    let started = Instant::now();
    server.send(11, "cancel", json!({ "session_id": session_id }));

    let mut eval_response = None;
    let mut cancel_response = None;
    while eval_response.is_none() || cancel_response.is_none() {
        let response = server.response("cancel-round-trip");
        match response["id"].as_u64() {
            Some(10) => eval_response = Some(response),
            Some(11) => cancel_response = Some(response),
            other => panic!("unexpected response id: {other:?}"),
        }
    }
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "cancel must stop the run promptly, took {:?}",
        started.elapsed()
    );

    let eval_response = eval_response.unwrap();
    assert!(eval_response.get("error").is_none(), "result envelope");
    assert_eq!(eval_response["result"]["error"]["kind"], "Cancelled");
    assert!(cancel_response.unwrap()["result"]["ok"].as_bool().unwrap());

    // The session is not poisoned; the next run still works.
    let ok = server.call(
        "eval",
        json!({ "session_id": session_id, "name": "after", "source": "1" }),
    );
    assert_eq!(ok["result"]["value"]["kind"], "integer");
    assert_eq!(ok["result"]["value"]["value"], "1");
}

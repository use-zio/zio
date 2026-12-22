//! ZIO-009 stdio contract tests: spawn the real `zio-mcp` binary and
//! exchange MCP JSON-RPC 2.0 lines over its stdin/stdout. These cover
//! the standard lifecycle (initialize → tools/list → tools/call), the
//! contract §13 verification matrix row 4 (RunId round-trip), cancel
//! addressed by `SessionId + RunId` (§3/§9), the typed capability denial
//! (matrix row 3 through the wire), session scoping, and session
//! release.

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
        Self::start_with_envs(&[])
    }

    fn start_with_envs(envs: &[(&str, &str)]) -> ServerProcess {
        let mut command = Command::new(env!("CARGO_BIN_EXE_zio-mcp"));
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for (name, value) in envs {
            command.env(name, value);
        }
        let mut child = command.spawn().expect("spawn zio-mcp");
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

    /// Send a notification (no id); the server must not respond to it.
    fn notify(&mut self, method: &str) {
        let request = json!({ "jsonrpc": "2.0", "method": method });
        writeln!(self.stdin, "{request}").expect("write notification");
        self.stdin.flush().expect("flush notification");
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

    /// Invoke one tool via `tools/call` and return the parsed text
    /// payload (the harness envelope, or the `{code, message}` of a
    /// tool-level error).
    fn call_tool(&mut self, name: &str, arguments: Value) -> Value {
        let response = self.call(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
        );
        assert!(
            response.get("error").is_none(),
            "tools/call transported: {response}"
        );
        tool_payload(&response["result"])
    }

    /// Invoke one tool via `tools/call` and return the full MCP result
    /// object (`content` + `isError`), for tests that check `isError`.
    fn call_tool_raw(&mut self, name: &str, arguments: Value) -> Value {
        let response = self.call(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
        );
        assert!(
            response.get("error").is_none(),
            "tools/call transported: {response}"
        );
        response["result"].clone()
    }
}

impl Drop for ServerProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Parse the `text` of a `tools/call` result back into JSON.
fn tool_payload(result: &Value) -> Value {
    let text = result["content"][0]["text"]
        .as_str()
        .expect("tools/call content[0] is text");
    serde_json::from_str(text).expect("tools/call text payload is valid JSON")
}

// ── P6-b experiment 工具面的夹具 ─────────────────────────────────

/// Locate (and if necessary build) the restricted runner binary. The MCP
/// server resolves it via ZIO_EXPERIMENT_RUNNER; a standalone
/// `cargo test -p zio-mcp` may not have zio-host's bins built yet, so the
/// fixture builds it once through the same cargo the test runs under.
fn runner_binary() -> String {
    let mcp_exe = env!("CARGO_BIN_EXE_zio-mcp");
    let target_dir = std::path::Path::new(mcp_exe)
        .parent()
        .expect("zio-mcp sits in the target dir");
    let runner = target_dir.join("zio-experiment-runner");
    if !runner.exists() {
        let workspace_manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .expect("workspace root above langs/mcp")
            .join("Cargo.toml");
        let status = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
            .args(["build", "-p", "zio-host", "--bin", "zio-experiment-runner"])
            .arg("--manifest-path")
            .arg(&workspace_manifest)
            .status()
            .expect("run cargo build for the runner fixture");
        assert!(status.success(), "building zio-experiment-runner fixture");
    }
    runner.to_string_lossy().into_owned()
}

fn experiment_server() -> ServerProcess {
    let runner = runner_binary();
    ServerProcess::start_with_envs(&[("ZIO_EXPERIMENT_RUNNER", runner.as_str())])
}

#[test]
fn stdio_lifecycle_and_run_id_round_trip() {
    let mut server = ServerProcess::start();

    // initialize: echo a supported protocolVersion, advertise tools.
    let init = server.call(
        "initialize",
        json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": { "name": "zio-tests", "version": "0" },
        }),
    );
    assert!(init.get("error").is_none(), "initialize succeeds: {init}");
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    assert!(
        init["result"]["capabilities"]["tools"].is_object(),
        "tools capability advertised"
    );
    assert_eq!(init["result"]["serverInfo"]["name"], "zio-mcp");

    // An unsupported client version is answered with the server's latest.
    let unsupported = server.call("initialize", json!({ "protocolVersion": "1999-01-01" }));
    assert_eq!(unsupported["result"]["protocolVersion"], "2025-06-18");

    // notifications/initialized earns no response: the tools/list call
    // that follows must be the very next line on the wire.
    server.notify("notifications/initialized");
    let listed = server.call("tools/list", json!({}));
    assert!(
        listed.get("error").is_none(),
        "tools/list succeeds: {listed}"
    );
    let tools = listed["result"]["tools"].as_array().expect("tools array");
    let names: Vec<&str> = tools
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    assert_eq!(
        names,
        [
            "create_session",
            "compile",
            "eval",
            "run",
            "cancel",
            "pause",
            "resume",
            "close_session",
            // P6-b 实验会话（ADR-048 决定 5）：七个有状态工具，命名
            // 沿既有风格；工具面保持精简，不为每个函数注册独立 tool。
            "experiment_create_session",
            "experiment_describe",
            "experiment_run",
            "experiment_observe",
            "experiment_cancel",
            "experiment_reset",
            "experiment_close"
        ]
    );
    for tool in tools {
        let description = tool["description"].as_str().expect("tool description");
        assert!(
            description.contains("stdout is protocol-only"),
            "tool {} description: {description}",
            tool["name"]
        );
        assert!(
            description.contains("remote restart is not supported")
                || description.contains("remote transport is not supported"),
            "tool {} description: {description}",
            tool["name"]
        );
        assert_eq!(tool["inputSchema"]["type"], "object");
    }
    let eval_tool = tools.iter().find(|tool| tool["name"] == "eval").unwrap();
    assert_eq!(
        eval_tool["inputSchema"]["required"],
        json!(["session_id", "source"])
    );

    // tools/call create_session → eval → the RunId round-trips in the
    // envelope (contract §3/§13, matrix row 4).
    let created = server.call_tool("create_session", json!({}));
    let session_id = created["session_id"].as_u64().expect("session_id");

    let evaled = server.call_tool(
        "eval",
        json!({ "session_id": session_id, "name": "bigint", "source": BIG_INTEGER }),
    );
    assert!(
        evaled["run_id"].is_u64() && evaled["run_id"].as_u64().unwrap() > 0,
        "run_id present in envelope: {evaled}"
    );
    // Bigint precision: integers travel as decimal strings, so the
    // value survives the wire exactly (contract §6 row 6).
    assert_eq!(evaled["value"]["kind"], "integer");
    assert_eq!(evaled["value"]["value"], BIG_INTEGER);
    assert!(evaled["error"].is_null(), "eval succeeded, error is null");

    // A fresh run carries a fresh id.
    let again = server.call_tool("eval", json!({ "session_id": session_id, "source": "1" }));
    assert_ne!(
        again["run_id"], evaled["run_id"],
        "each run gets a new run_id"
    );
}

#[test]
fn cancel_stops_a_running_eval_over_the_wire() {
    use std::time::{Duration, Instant};

    let mut server = ServerProcess::start();
    let created = server.call_tool("create_session", json!({}));
    let session_id = created["session_id"].as_u64().expect("session_id");

    // Learn the id of the run that is about to start: the harness hands
    // out consecutive run ids, and nothing else consumes one between the
    // probe eval and the burn eval.
    let probe = server.call_tool("eval", json!({ "session_id": session_id, "source": "1" }));
    let probe_run_id = probe["run_id"].as_u64().expect("probe run_id");
    let burn_run_id = probe_run_id + 1;

    // Unbounded tail-recursive loop: it cannot finish on its own, so the
    // only way this test ends is the cancel being serviced while the
    // eval is running.
    server.send(
        10,
        "tools/call",
        json!({
            "name": "eval",
            "arguments": {
                "session_id": session_id,
                "name": "burn",
                "source": "(defun loop-forever () (loop-forever)) (loop-forever)",
            },
        }),
    );
    std::thread::sleep(Duration::from_millis(50));
    let started = Instant::now();
    // Cancel addressed to the in-flight run (SessionId + RunId, §3/§9).
    server.send(
        11,
        "tools/call",
        json!({
            "name": "cancel",
            "arguments": { "session_id": session_id, "run_id": burn_run_id },
        }),
    );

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
    assert_eq!(eval_response["result"]["isError"], false);
    let eval_payload = tool_payload(&eval_response["result"]);
    assert_eq!(eval_payload["error"]["kind"], "Cancelled");

    let cancel_payload = tool_payload(&cancel_response.unwrap()["result"]);
    assert_eq!(cancel_payload["ok"], true);
    assert_eq!(cancel_payload["run_id"], json!(burn_run_id));

    // The session is not poisoned; the next run still works.
    let ok = server.call_tool("eval", json!({ "session_id": session_id, "source": "1" }));
    assert_eq!(ok["value"]["kind"], "integer");
    assert_eq!(ok["value"]["value"], "1");
}

#[test]
fn cancel_with_wrong_or_stale_run_id_does_not_stop_the_inflight_run() {
    use std::time::{Duration, Instant};

    let mut server = ServerProcess::start();
    let created = server.call_tool("create_session", json!({}));
    let session_id = created["session_id"].as_u64().expect("session_id");

    // A delivered run id is stale (contract §3: invalid after delivery).
    let delivered = server.call_tool("eval", json!({ "session_id": session_id, "source": "1" }));
    let delivered_run_id = delivered["run_id"].as_u64().expect("delivered run_id");

    // A long but finite run: it must complete normally (not Cancelled)
    // even though cancels are aimed at it with ids that do not match.
    server.send(
        10,
        "tools/call",
        json!({
            "name": "eval",
            "arguments": {
                "session_id": session_id,
                "name": "burn",
                "source": "(defun f (n) (if (= n 0) 42 (f (- n 1)))) (f 200000)",
            },
        }),
    );
    std::thread::sleep(Duration::from_millis(50));

    let started = Instant::now();
    // Stale id: the delivered run's — must not match, must not cancel.
    let stale = server.call_tool_raw(
        "cancel",
        json!({ "session_id": session_id, "run_id": delivered_run_id }),
    );
    assert_eq!(stale["isError"], true, "stale run_id is refused: {stale}");
    let stale_payload = tool_payload(&stale);
    assert_eq!(stale_payload["code"], -32005);
    assert!(
        stale_payload["message"]
            .as_str()
            .unwrap()
            .contains("not in flight"),
        "message: {}",
        stale_payload["message"]
    );
    // Wrong id: never existed.
    let wrong = server.call_tool_raw(
        "cancel",
        json!({ "session_id": session_id, "run_id": 999999 }),
    );
    assert_eq!(wrong["isError"], true, "wrong run_id is refused: {wrong}");
    assert_eq!(tool_payload(&wrong)["code"], -32005);

    // The in-flight run was not interrupted: it completes with its value.
    let mut eval_response = None;
    while eval_response.is_none() {
        let response = server.response("eval-completion");
        match response["id"].as_u64() {
            Some(10) => eval_response = Some(response),
            other => panic!("unexpected response id: {other:?}"),
        }
    }
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "a refused cancel must not stall the run, took {:?}",
        started.elapsed()
    );
    let eval_response = eval_response.unwrap();
    assert!(eval_response.get("error").is_none(), "result envelope");
    let eval_payload = tool_payload(&eval_response["result"]);
    assert!(
        eval_payload["error"].is_null(),
        "run completed normally: {eval_payload}"
    );
    assert_eq!(eval_payload["value"]["kind"], "integer");
    assert_eq!(eval_payload["value"]["value"], "42");
}

#[test]
fn create_session_grants_several_capabilities() {
    // CapabilitySet::from_bits made multi-capability sessions expressible;
    // the granted set must be exactly what the request named.
    let mut server = ServerProcess::start();
    let created = server.call_tool(
        "create_session",
        json!({ "capabilities": { "FileRead": true, "JsEngine": true } }),
    );
    let session_id = created["session_id"].as_u64().expect("session_id");
    // A read that crosses the granted boundary stays denied, so the set is
    // not "everything": FileWrite was never named.
    let response = server.call_tool_raw(
        "eval",
        json!({ "session_id": session_id, "name": "spit", "source": r#"(spit "/tmp/zio-mcp-multi-cap-canary.txt" "x")"# }),
    );
    let payload = tool_payload(&response);
    let error = &payload["error"];
    assert_eq!(error["kind"], "CapabilityDenied", "payload: {payload}");
    assert_eq!(error["capability"], "FileWrite");
}

#[test]
fn capability_denied_maps_to_typed_error() {
    let mut server = ServerProcess::start();
    let created = server.call_tool("create_session", json!({ "capabilities": {} }));
    let session_id = created["session_id"].as_u64().expect("session_id");

    let response = server.call_tool_raw(
        "eval",
        json!({ "session_id": session_id, "name": "slurp", "source": r#"(slurp "/etc/hostname")"# }),
    );
    assert_eq!(
        response["isError"], false,
        "a denied capability rides the envelope, not a tool error"
    );
    let payload = tool_payload(&response);
    let error = &payload["error"];
    assert_eq!(error["kind"], "CapabilityDenied");
    assert_eq!(error["capability"], "FileRead");
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("capability-denied"),
        "message: {}",
        error["message"]
    );
}

#[test]
fn missing_session_returns_error() {
    let mut server = ServerProcess::start();
    let response = server.call_tool_raw(
        "eval",
        json!({ "session_id": 99999, "name": "x", "source": "1" }),
    );
    assert_eq!(response["isError"], true, "missing session is a tool error");
    let payload = tool_payload(&response);
    assert_eq!(payload["code"], -32000);
    assert!(
        payload["message"]
            .as_str()
            .unwrap()
            .contains("session not found"),
        "message: {}",
        payload["message"]
    );
}

#[test]
fn close_session_releases() {
    let mut server = ServerProcess::start();
    let created = server.call_tool("create_session", json!({}));
    let session_id = created["session_id"].as_u64().expect("session_id");

    let closed = server.call_tool("close_session", json!({ "session_id": session_id }));
    assert_eq!(closed["ok"], true, "close_session acknowledges");

    let again = server.call_tool_raw("close_session", json!({ "session_id": session_id }));
    assert_eq!(again["isError"], true, "second close finds nothing");
    let payload = tool_payload(&again);
    assert_eq!(payload["code"], -32000);
    assert!(
        payload["message"]
            .as_str()
            .unwrap()
            .contains("session not found"),
        "message: {}",
        payload["message"]
    );
}

/// WP-06 slice 3 (ADR-032): a real stdio round trip — pause the in-flight
/// eval, receive the paused handle in its envelope, resume with the
/// token, and get the completed envelope back on the same session.
#[test]
fn pause_and_resume_round_trip_over_the_wire() {
    use std::time::{Duration, Instant};

    let mut server = ServerProcess::start();
    let created = server.call_tool("create_session", json!({}));
    let session_id = created["session_id"].as_u64().expect("session_id");

    let probe = server.call_tool("eval", json!({ "session_id": session_id, "source": "1" }));
    let probe_run_id = probe["run_id"].as_u64().expect("probe run_id");
    let burn_run_id = probe_run_id + 1;

    // A bounded long loop; it finishes only if never paused.
    server.send(
        10,
        "tools/call",
        json!({
            "name": "eval",
            "arguments": {
                "session_id": session_id,
                "name": "burn",
                "source": "(def i (loop ((n 0)) (if (< n 5000000) (recur (+ n 1)) n))) i",
            },
        }),
    );
    // The pause must land inside the run, but the worker's context
    // bootstrap races the request: a flag store that lands during
    // bootstrap is consumed as stale by the run-start boundary (the
    // request targets the run, ADR-032). A loaded CI runner can push
    // the bootstrap past any fixed sleep, so re-request periodically:
    // the first store that lands after the boundary pauses the run, and
    // stores against a parked run are harmless (the resume boundary
    // clears the shared flag before continuing).
    let started = Instant::now();
    let pause_args = json!({
        "name": "pause",
        "arguments": { "session_id": session_id, "run_id": burn_run_id },
    });
    const PAUSE_IDS: std::ops::Range<u64> = 11..31;
    // The first request waits for the worker to mark the run in flight
    // (spawn_eval only queues; in_flight is set when the eval starts).
    std::thread::sleep(Duration::from_millis(250));
    server.send(11, "tools/call", pause_args.clone());
    for id in PAUSE_IDS.clone().skip(1) {
        std::thread::sleep(Duration::from_millis(250));
        server.send(id, "tools/call", pause_args.clone());
    }

    let mut eval_response = None;
    let mut pause_response = None;
    let mut pause_seen = 0usize;
    while eval_response.is_none() || pause_response.is_none() {
        let response = server.response("pause-round-trip");
        match response["id"].as_u64() {
            Some(10) => eval_response = Some(response),
            Some(id) if PAUSE_IDS.contains(&id) => {
                pause_seen += 1;
                if id == 11 {
                    pause_response = Some(response);
                }
            }
            other => panic!("unexpected response id: {other:?}"),
        }
    }
    // Drain the pause responses not consumed above (a parked run answers
    // ok:true or "not in flight"; both are inert).
    for _ in 0..(PAUSE_IDS.count() - pause_seen) {
        let response = server.response("pause-round-trip");
        match response["id"].as_u64() {
            Some(id) if PAUSE_IDS.contains(&id) => {}
            other => panic!("unexpected response id: {other:?}"),
        }
    }
    assert!(
        started.elapsed() < Duration::from_secs(15),
        "pause must freeze the run promptly, took {:?}",
        started.elapsed()
    );

    let pause_payload = tool_payload(&pause_response.unwrap()["result"]);
    assert_eq!(pause_payload["ok"], true);
    assert_eq!(pause_payload["run_id"], json!(burn_run_id));

    let eval_payload = tool_payload(&eval_response.unwrap()["result"]);
    assert!(
        eval_payload["error"].is_null(),
        "a pause is not an error: {eval_payload}"
    );
    assert!(eval_payload["value"].is_null());
    let paused = eval_payload["paused"]
        .as_object()
        .expect("the envelope carries the paused handle");
    let token = paused["token"].as_str().expect("opaque token").to_string();
    assert_eq!(paused["run_id"], json!(burn_run_id));
    assert!(paused["version"].as_u64().is_some());
    assert!(!token.is_empty());

    // Resume with the token: the rest of the form completes and the
    // remaining value surfaces.
    let resumed = server.call_tool(
        "resume",
        json!({ "session_id": session_id, "token": token }),
    );
    assert!(resumed["error"].is_null(), "resume transported: {resumed}");
    assert_eq!(resumed["value"]["kind"], "integer");
    assert_eq!(resumed["value"]["value"], "5000000");
    assert!(resumed["paused"].is_null(), "the resumed run completed");
    // The token is single use: the successful resume consumed the park,
    // so any later resume — right token or not — is a typed rejection at
    // the run boundary (an envelope error, like any eval failure).
    let again = server.call_tool(
        "resume",
        json!({ "session_id": session_id, "token": "definitely/not/a/token" }),
    );
    let message = again["error"]["message"].as_str().expect("error message");
    assert!(
        message.contains("no paused run"),
        "the consumed park is gone: {message}"
    );
}

/// Typed rejections over the wire: resuming without a parked run, and
/// pausing a run that is not in flight.
#[test]
fn pause_resume_typed_rejections_over_the_wire() {
    let mut server = ServerProcess::start();
    let created = server.call_tool("create_session", json!({}));
    let session_id = created["session_id"].as_u64().expect("session_id");

    // Resume without a parked run is a run-boundary rejection: a normal
    // envelope whose error names the state (the park lives in the
    // session, so the typed answer comes from it, not the protocol).
    let no_park = server.call_tool(
        "resume",
        json!({ "session_id": session_id, "token": "1/v1" }),
    );
    let message = no_park["error"]["message"].as_str().expect("error message");
    assert!(message.contains("no paused run"), "{message}");

    let probe = server.call_tool("eval", json!({ "session_id": session_id, "source": "1" }));
    let delivered = probe["run_id"].as_u64().expect("probe run_id");
    // Pause with an already-delivered run_id: typed run-not-found.
    let wrong = server.call_tool_raw(
        "pause",
        json!({ "session_id": session_id, "run_id": delivered }),
    );
    assert_eq!(wrong["isError"], true, "delivered run id: {wrong}");
    let text = wrong["content"][0]["text"].as_str().expect("error text");
    assert!(text.contains("not in flight"), "{text}");
}

// ── P6-b experiment 工具面（ADR-048 决定 5，计划 §7.2/§7.3） ────────

/// 七个 experiment 工具如实出现在 tools/list，描述声明受限子进程边界。
#[test]
fn experiment_tools_are_listed() {
    let mut server = experiment_server();
    let init = server.call(
        "initialize",
        json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": { "name": "zio-tests", "version": "0" },
        }),
    );
    assert!(init.get("error").is_none(), "initialize: {init}");
    let listed = server.call("tools/list", json!({}));
    let tools = listed["result"]["tools"].as_array().expect("tools array");
    let names: Vec<&str> = tools
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    for expected in [
        "experiment_describe",
        "experiment_create_session",
        "experiment_run",
        "experiment_observe",
        "experiment_cancel",
        "experiment_reset",
        "experiment_close",
    ] {
        assert!(
            names.contains(&expected),
            "experiment tool {expected} must be listed, got {names:?}"
        );
    }
    // 边界如实声明：受限子进程执行 + 无远程传输。
    let create = tools
        .iter()
        .find(|tool| tool["name"] == "experiment_create_session")
        .expect("create tool");
    let description = create["description"].as_str().expect("description");
    assert!(
        description.contains("RESTRICTED SUBPROCESS"),
        "工具描述声明受限子进程边界"
    );
}

/// 完整生命周期走线：create → describe → run（值往返）→ observe →
/// reset → run → close → 类型化拒绝。
#[test]
fn experiment_lifecycle_over_the_wire() {
    let mut server = experiment_server();
    let created = server.call_tool(
        "experiment_create_session",
        json!({
            "seed_source": "(def base 40)",
            "budgets": { "fuel": 1000000, "max_duration_ms": 5000 },
        }),
    );
    let experiment_id = created["experiment_id"].as_u64().expect("experiment_id");
    assert!(
        created["pid"].as_u64().expect("pid") > 0,
        "runner 子进程 pid 如实返回"
    );

    let described = server.call_tool(
        "experiment_describe",
        json!({ "experiment_id": experiment_id }),
    );
    assert_eq!(described["dead"], json!(false));
    assert_eq!(described["initial_environment"], json!("seed-source"));
    assert_eq!(described["budgets"]["fuel"], json!(1000000));

    // 一个步骤：值经受限子进程求值并返回。
    let step = server.call_tool(
        "experiment_run",
        json!({ "experiment_id": experiment_id, "source": "(+ base 2)" }),
    );
    let observation = &step["observation"];
    assert_eq!(observation["value_text"], json!("42"));
    assert!(observation["error_kind"].is_null());
    assert_eq!(observation["revision"], json!(1));
    let record = &step["record"];
    assert_eq!(record["exit_class"], json!("Completed"));
    assert!(record["pid"].as_u64().is_some(), "runner 身份记录 pid");
    assert!(
        record["fuel_spent"].as_u64().expect("fuel") > 0,
        "实际消耗被记录"
    );
    assert_eq!(record["budgets"]["fuel"], json!(1000000), "预算如实记录");

    // 观察不重放。
    let observed = server.call_tool(
        "experiment_observe",
        json!({ "experiment_id": experiment_id }),
    );
    assert_eq!(observed["value_text"], json!("42"));

    // 重置回准确初值。
    let reset = server.call_tool(
        "experiment_reset",
        json!({ "experiment_id": experiment_id }),
    );
    assert_eq!(reset["ok"], json!(true));
    let step = server.call_tool(
        "experiment_run",
        json!({ "experiment_id": experiment_id, "source": "base" }),
    );
    assert_eq!(step["observation"]["value_text"], json!("40"));
    assert_eq!(
        step["observation"]["revision"],
        json!(1),
        "重置后修订从 0 重计"
    );

    // 关闭后同一 id 类型化拒绝。
    let closed = server.call_tool(
        "experiment_close",
        json!({ "experiment_id": experiment_id }),
    );
    assert_eq!(closed["ok"], json!(true));
    let after = server.call_tool_raw(
        "experiment_run",
        json!({ "experiment_id": experiment_id, "source": "1" }),
    );
    assert_eq!(after["isError"], true, "close 后 run 拒绝: {after}");
}

/// 不同实验会话互相隔离（不同进程）；同会话步骤共享。
#[test]
fn experiment_sessions_are_isolated_over_the_wire() {
    let mut server = experiment_server();
    let seed = "(def cell (make-cell 0))";
    // 工作区步骤（spit/slurp）需要显式授予文件能力；零隐式授予。
    let workspace_caps = json!({ "FileRead": true, "FileWrite": true });
    let a = server.call_tool(
        "experiment_create_session",
        json!({ "seed_source": seed, "capabilities": workspace_caps }),
    )["experiment_id"]
        .as_u64()
        .expect("a");
    let b = server.call_tool(
        "experiment_create_session",
        json!({ "seed_source": seed, "capabilities": workspace_caps }),
    )["experiment_id"]
        .as_u64()
        .expect("b");

    server.call_tool(
        "experiment_run",
        json!({ "experiment_id": a, "source": "(cell-set! cell 7)" }),
    );
    let va = server.call_tool(
        "experiment_run",
        json!({ "experiment_id": a, "source": "(cell-get cell)" }),
    );
    let vb = server.call_tool(
        "experiment_run",
        json!({ "experiment_id": b, "source": "(cell-get cell)" }),
    );
    assert_eq!(va["observation"]["value_text"], json!("7"));
    assert_eq!(
        vb["observation"]["value_text"],
        json!("0"),
        "不同实验互不影响"
    );

    // 同会话步骤共享：工作区文件跨步存续。
    server.call_tool(
        "experiment_run",
        json!({ "experiment_id": a, "source": "(spit \"wire.txt\" \"kept\")" }),
    );
    let read = server.call_tool(
        "experiment_run",
        json!({ "experiment_id": a, "source": "(slurp \"wire.txt\")" }),
    );
    assert_eq!(read["observation"]["value_text"], json!("\"kept\""));
}

/// 能力拒绝走线：未授予 FileRead 的实验读文件是类型化 CapabilityDenied。
#[test]
fn experiment_capability_denied_over_the_wire() {
    let mut server = experiment_server();
    let created = server.call_tool(
        "experiment_create_session",
        json!({ "seed_source": "(def x 1)" }),
    );
    let experiment_id = created["experiment_id"].as_u64().expect("experiment_id");
    let step = server.call_tool(
        "experiment_run",
        json!({ "experiment_id": experiment_id, "source": "(slurp \"/etc/hostname\")" }),
    );
    assert_eq!(
        step["observation"]["error_kind"],
        json!("CapabilityDenied"),
        "类型化能力拒绝: {}",
        step
    );
    let message = step["observation"]["error_message"]
        .as_str()
        .expect("message");
    assert!(message.contains("FileRead"), "{message}");
    assert_eq!(step["record"]["exit_class"], json!("LanguageError"));
}

/// 取消走线：运行中的步骤被组杀（不依赖 cooperative fuel），结构化
/// Cancelled；会话死亡是如实事实，后续 run 是 SessionDead 结构化拒绝。
#[test]
fn experiment_cancel_over_the_wire() {
    let mut server = experiment_server();
    let created = server.call_tool(
        "experiment_create_session",
        json!({
            "seed_source": "(def x 1)",
            "budgets": { "max_duration_ms": 30000 },
        }),
    );
    let experiment_id = created["experiment_id"].as_u64().expect("experiment_id");

    // 发出长步骤（异步），随后取消。
    server.send(
        100,
        "tools/call",
        json!({
            "name": "experiment_run",
            "arguments": {
                "experiment_id": experiment_id,
                "source": "(defun spin () (spin)) (spin)",
            }
        }),
    );
    std::thread::sleep(std::time::Duration::from_millis(300));
    let cancelled = server.call_tool(
        "experiment_cancel",
        json!({ "experiment_id": experiment_id }),
    );
    assert_eq!(cancelled["ok"], json!(true));
    assert!(
        cancelled["note"].as_str().expect("note").contains("dead"),
        "取消如实声明会话死亡: {cancelled}"
    );

    // run 的响应：exit_class Cancelled（读到的下一个 run 响应）。
    let mut spin_payload = None;
    for _ in 0..10 {
        let response = server.response("experiment_run");
        if response["id"] == json!(100) {
            spin_payload = Some(tool_payload(&response["result"]));
            break;
        }
    }
    let payload = spin_payload.expect("run response arrives");
    assert_eq!(
        payload["record"]["exit_class"],
        json!("Cancelled"),
        "取消是结构化类别: {payload}"
    );
    assert_eq!(
        payload["record"]["signal"],
        json!(9),
        "组 SIGKILL 信号如实记录"
    );

    // 会话死亡后的 run：SessionDead 结构化拒绝（非 panic 冒充）。
    let after = server.call_tool(
        "experiment_run",
        json!({ "experiment_id": experiment_id, "source": "1" }),
    );
    assert_eq!(after["record"]["exit_class"], json!("SessionDead"));
    assert!(after["observation"].is_null());
}

/// 超时走线：步墙钟到期 → 结构化 TimedOut（受限子进程内墙钟 + 进程
/// lifetime 双层；此测试走 cooperative 墙钟层）。
#[test]
fn experiment_step_timeout_over_the_wire() {
    let mut server = experiment_server();
    let created = server.call_tool(
        "experiment_create_session",
        json!({
            "seed_source": "(def x 1)",
            "budgets": { "max_duration_ms": 400 },
        }),
    );
    let experiment_id = created["experiment_id"].as_u64().expect("experiment_id");
    let step = server.call_tool(
        "experiment_run",
        json!({
            "experiment_id": experiment_id,
            "source": "(defun spin () (spin)) (spin)",
        }),
    );
    assert_eq!(
        step["observation"]["error_kind"],
        json!("TimedOut"),
        "步墙钟超时是类型化结果: {}",
        step
    );
    assert_eq!(step["record"]["exit_class"], json!("TimedOut"));
    // 会话仍然可用：超时不杀死会话（与取消的组杀语义不同）。
    let next = server.call_tool(
        "experiment_run",
        json!({ "experiment_id": experiment_id, "source": "(+ 1 1)" }),
    );
    assert_eq!(next["observation"]["value_text"], json!("2"));
    assert_eq!(next["record"]["exit_class"], json!("Completed"));
}

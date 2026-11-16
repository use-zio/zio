//! Zio MCP basic service (ZIO-009): stdio MCP over the harness
//! (contract: docs/plan/history/specs/2026-10-16-zio-execution-harness-contract.md §5–§15).
//!
//! Wire format: one JSON-RPC 2.0 request per stdin line, one response
//! line per request on stdout, flushed per response. stdout carries the
//! protocol only — the harness captures `print`/`println` into the
//! result envelope `output[]`, so no harness output leaks to real stdout
//! (contract §7/§13).
//!
//! Standard MCP lifecycle on that stream: `initialize` →
//! `notifications/initialized` → `tools/list` → `tools/call`. The eight
//! tools are `create_session`, `compile`, `eval`, `run`, `cancel`,
//! `pause`, `resume`, `close_session` (contract §13); every operation goes through
//! `tools/call`, and each result is the harness envelope serialized as
//! text in the standard `content` array.
//!
//! Sessions live server-side, keyed by the harness-generated `SessionId`;
//! a reconnect within the same server process reuses the id. Remote
//! restart is explicitly out of scope for this slice (contract §13;
//! ZIO-012) and is stated in every tool description.
//!
//! Caveats:
//! - line-delimited JSON, not Content-Length framing;
//! - `eval`/`run` execute on a worker thread so `cancel` can be serviced
//!   while a run is in flight; other tools answer inline;
//! - `cancel` is addressed by `SessionId + RunId` (contract §3/§9): the
//!   token is armed only when the id names the in-flight run; a
//!   mismatched or already-delivered id is a typed error;
//! - `ValueRef`: integers as decimal strings (bigint precision, contract
//!   §6 row 6); every other value is a to-string fallback;
//! - `create_session` grants exactly the capability flags the request
//!   names (zero or several, via `CapabilitySet::from_bits`); the set is
//!   fixed for the session's lifetime, as everywhere in the harness;
//! - the virtual file substrate is the session's, not the run's: files
//!   written by one run are readable by later runs of the same session
//!   and are dropped when the session closes. It is an in-memory FS —
//!   paths are virtual (canonicalize accepts absolute virtual paths
//!   only), nothing touches the real filesystem, and other sessions
//!   never see the files.

use std::collections::HashMap;
use std::io::{self, BufRead, BufWriter, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::thread;
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::{Value as Json, json};

use zio_core::error::EvalError;
use zio_core::harness::Budgets;
use zio_core::span::Span;
use zio_core::value::Value;
use zio_core::{
    Capability, CapabilitySet, CompileResult, Diagnostic, ObserverEvent, RunId, RunResult, Session,
    SessionDefaults,
};

// JSON-RPC 2.0 standard codes.
const CODE_PARSE_ERROR: i64 = -32700;
const CODE_INVALID_REQUEST: i64 = -32600;
const CODE_METHOD_NOT_FOUND: i64 = -32601;
const CODE_INVALID_PARAMS: i64 = -32602;
/// Server-level error for a session worker that has stopped.
const CODE_INTERNAL_ERROR: i64 = -32603;
/// Server-level error for a session the server does not know. Harness
/// errors travel inside result envelopes; the typed harness-error codes
/// (-32001 CapabilityDenied, -32002 Cancelled, -32003 TimedOut, -32004
/// LoadError) are reserved for when a typed error surfaces at the
/// request level instead.
const CODE_SESSION_NOT_FOUND: i64 = -32000;
/// A `cancel` named a `run_id` that is not the in-flight run — it was
/// never assigned to this session, or its result was already delivered
/// (contract §3/§9). The running eval is not interrupted.
const CODE_RUN_NOT_FOUND: i64 = -32005;

// MCP protocol versions this server speaks; `initialize` echoes a
// client's version only when it is one of these, else answers with the
// latest (PROTOCOL_VERSION below).
const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &["2024-11-05", "2025-03-26", "2025-06-18"];
const PROTOCOL_VERSION: &str = "2025-06-18";
const SERVER_NAME: &str = "zio-mcp";
const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");

/// One command for a session's dedicated thread. `Session` and every
/// `Value` it holds are `!Send` (ADR-014), so the session is created and
/// kept on its own thread; only plain data crosses the channel.
enum Command {
    Compile {
        name: String,
        source: String,
        request_id: Json,
        out: Sender<Json>,
    },
    Eval {
        name: String,
        source: String,
        request_id: Json,
        out: Sender<Json>,
    },
    Run {
        image_path: std::path::PathBuf,
        request_id: Json,
        out: Sender<Json>,
    },
    Resume {
        token: String,
        request_id: Json,
        out: Sender<Json>,
    },
    Close,
}

/// A registered session: the queue into its worker, the cancel token
/// the request loop can set without touching the (non-`Send`) session,
/// and the tracker of the run currently in flight (contract §3/§9).
#[derive(Clone)]
struct SessionHandle {
    commands: Sender<Command>,
    cancel: Arc<AtomicBool>,
    pause: Arc<AtomicBool>,
    in_flight: Arc<Mutex<Option<RunId>>>,
}

/// Server state (contract §2/§13): sessions keyed by harness-generated
/// `SessionId`. Each session owns a thread, so `cancel` is serviced while
/// an eval is in flight without moving the `!Send` runtime.
#[derive(Default)]
struct Server {
    sessions: Mutex<HashMap<u64, SessionHandle>>,
}

fn main() {
    // Responses are written by one thread; workers may finish out of
    // order, and JSON-RPC ids let the client match them.
    let (tx, rx) = mpsc::channel::<Json>();
    let writer = thread::spawn(move || {
        let stdout = io::stdout();
        let mut out = BufWriter::new(stdout.lock());
        for response in rx {
            if writeln!(out, "{response}").is_err() || out.flush().is_err() {
                return; // Client went away; stop writing to its pipe.
            }
        }
    });

    let server = Server::default();
    let stdin = io::stdin();
    for line in stdin.lock().lines() {
        let Ok(line) = line else {
            break; // EOF or fatal stdin error: nothing left to serve.
        };
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        server.handle(line, &tx);
    }
    // Stdin is closed, but responses already queued (a one-shot client
    // that sent one request and closed the pipe) must still reach it.
    // Dropping the sender ends the writer's loop; joining waits for the
    // final write+flush instead of letting process exit cut it off.
    drop(tx);
    let _ = writer.join();
    // stdin is closed: no more requests can arrive. Returning exits the
    // process, and any in-flight session threads go with it.
}

/// The dedicated thread for one session. It owns the `Session` for its
/// whole life, so no `Value` ever crosses a thread boundary.
fn session_worker(
    capabilities: CapabilitySet,
    defaults: SessionDefaults,
    ready: Sender<(
        u64,
        Arc<AtomicBool>,
        Arc<AtomicBool>,
        Arc<Mutex<Option<RunId>>>,
    )>,
    commands: mpsc::Receiver<Command>,
) {
    let session = Session::new(capabilities, defaults);
    let session_id = session.id.0;
    if ready
        .send((
            session_id,
            session.cancel_token(),
            session.pause_flag(),
            session.in_flight_tracker(),
        ))
        .is_err()
    {
        return;
    }
    while let Ok(command) = commands.recv() {
        match command {
            Command::Compile {
                name,
                source,
                request_id,
                out,
            } => {
                let result = session.compile(&name, &source);
                let _ = out.send(tool_result(request_id, compile_envelope(&result)));
            }
            Command::Eval {
                name,
                source,
                request_id,
                out,
            } => {
                let result = session.eval(&name, &source);
                let _ = out.send(tool_result(request_id, run_envelope(&result)));
            }
            Command::Run {
                image_path,
                request_id,
                out,
            } => {
                let result = session.run_image(&image_path);
                let _ = out.send(tool_result(request_id, run_envelope(&result)));
            }
            Command::Resume {
                token,
                request_id,
                out,
            } => {
                // Resume executes on the session's own thread (the pause
                // state is !Send and the heap is a thread instance), so it
                // queues behind any in-flight run like every other
                // command (WP-06 slice 3, ADR-032).
                let result = session.resume(&token);
                let _ = out.send(tool_result(request_id, run_envelope(&result)));
            }
            Command::Close => {
                session.close();
                return;
            }
        }
    }
}

impl Server {
    /// Dispatch one JSON-RPC request line to its method; every request
    /// earns exactly one response line (notifications earn none).
    /// `tools/call` for `eval`/`run`/`compile` hands the response to a
    /// worker; everything else answers inline.
    fn handle(&self, line: &str, tx: &Sender<Json>) {
        let request: Json = match serde_json::from_str(line) {
            Ok(value) => value,
            Err(_) => {
                let _ = tx.send(error_response(Json::Null, CODE_PARSE_ERROR, "parse error"));
                return;
            }
        };
        let id = request.get("id").cloned().unwrap_or(Json::Null);
        let Some(method) = request.get("method").and_then(Json::as_str) else {
            let _ = tx.send(error_response(id, CODE_INVALID_REQUEST, "invalid request"));
            return;
        };
        // `notifications/initialized` is accepted silently: a
        // notification carries no id and earns no response.
        if method == "notifications/initialized" {
            return;
        }
        let params = request.get("params").cloned().unwrap_or_else(|| json!({}));
        let response = match method {
            "initialize" => self.initialize(&params, id),
            "tools/list" => self.tools_list(&params, id),
            "tools/call" => {
                self.tools_call(&params, id, tx);
                return;
            }
            _ => error_response(id, CODE_METHOD_NOT_FOUND, "method not found"),
        };
        let _ = tx.send(response);
    }

    /// MCP `initialize`: echo a supported client protocol version, else
    /// answer with the server's latest; advertise the `tools`
    /// capability only.
    fn initialize(&self, params: &Json, id: Json) -> Json {
        let requested = params.get("protocolVersion").and_then(Json::as_str);
        let protocol_version = match requested {
            Some(version) if SUPPORTED_PROTOCOL_VERSIONS.contains(&version) => version.to_string(),
            _ => PROTOCOL_VERSION.to_string(),
        };
        result_response(
            id,
            json!({
                "protocolVersion": protocol_version,
                "capabilities": { "tools": {} },
                "serverInfo": { "name": SERVER_NAME, "version": SERVER_VERSION },
            }),
        )
    }

    /// MCP `tools/list`: the six tools of contract §13 with JSON-Schema
    /// `inputSchema`. Every description states the two hard limits of
    /// this slice: stdout is protocol-only (contract §7) and remote
    /// restart is not supported (ZIO-012 territory).
    fn tools_list(&self, _params: &Json, id: Json) -> Json {
        let session_id_property = json!({
            "type": "integer",
            "description": "Session id returned by create_session.",
        });
        result_response(
            id,
            json!({
                "tools": [
                    {
                        "name": "create_session",
                        "description": "Create a session; returns session_id. Capabilities and budgets are granted at creation and are immutable for the session's lifetime. The virtual file substrate is the session's: files written by one run are readable by later runs of the same session (paths are virtual; nothing touches the real filesystem). stdout is protocol-only; remote restart is not supported.",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "capabilities": {
                                    "type": "object",
                                    "description": "Capability flags to grant; currently at most one of FileRead/FileWrite/Network/ProcessSpawn/JsEngine may be true.",
                                },
                                "budgets": {
                                    "type": "object",
                                    "description": "Optional run budgets: fuel (integer), max_duration_ms (integer), max_output_bytes (integer).",
                                },
                            },
                            "required": [],
                        },
                    },
                    {
                        "name": "compile",
                        "description": "Compile source without executing it (static phase; no user code runs). Result envelope: run_id, module, exports, dependencies, warnings, errors. stdout is protocol-only; remote restart is not supported.",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "session_id": session_id_property.clone(),
                                "name": { "type": "string", "description": "Module name for diagnostics." },
                                "source": { "type": "string", "description": "Source text to compile." },
                            },
                            "required": ["session_id", "source"],
                        },
                    },
                    {
                        "name": "eval",
                        "description": "Evaluate source in a fresh context; returns the result envelope (value/error/output/events/fuel_spent/run_id), with stdout output captured into the envelope. stdout is protocol-only; remote restart is not supported.",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "session_id": session_id_property.clone(),
                                "name": { "type": "string", "description": "Module name for diagnostics." },
                                "source": { "type": "string", "description": "Source text to evaluate." },
                            },
                            "required": ["session_id", "source"],
                        },
                    },
                    {
                        "name": "run",
                        "description": "Run a still image by path in a fresh context (.zioge containers only; legacy zio-image v1 is refused with `zio image convert` guidance); returns the result envelope (value/error/output/events/fuel_spent/run_id), with stdout output captured into the envelope. stdout is protocol-only; remote restart is not supported.",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "session_id": session_id_property.clone(),
                                "image_path": { "type": "string", "description": "Path of the .zioge container to run." },
                            },
                            "required": ["session_id", "image_path"],
                        },
                    },
                    {
                        "name": "cancel",
                        "description": "Cancel the in-flight run addressed by session_id + run_id: the token is armed only when run_id names the run currently executing, so a mismatched or already-delivered run_id is a typed error and does not interrupt the running eval. Without run_id, cancels whatever is in flight. stdout is protocol-only; remote restart is not supported.",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "session_id": session_id_property.clone(),
                                "run_id": {
                                    "type": "integer",
                                    "description": "RunId from a result envelope; must match the in-flight run.",
                                },
                            },
                            "required": ["session_id"],
                        },
                    },
                    {
                        "name": "pause",
                        "description": "Pause the in-flight run addressed by session_id + run_id: the request is armed only when run_id names the run currently executing, and the run freezes at its next outer execution checkpoint (never inside compilation, never inside a nested native call — those defer it). The pause response is the run's envelope with a paused handle (token/version/ttl_ms); frozen extents run no cleanups. stdout is protocol-only; remote restart is not supported.",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "session_id": session_id_property.clone(),
                                "run_id": {
                                    "type": "integer",
                                    "description": "RunId from a result envelope; must match the in-flight run.",
                                },
                            },
                            "required": ["session_id"],
                        },
                    },
                    {
                        "name": "resume",
                        "description": "Resume a paused run on the session's own thread with the paused handle's token: the captured form's rest completes, then the source's remaining forms run under the usual per-form semantics. The token is single-use and versioned; expired, superseded, or unknown tokens are typed rejections. The response is a normal run envelope, which may itself carry a new paused handle. stdout is protocol-only; remote restart is not supported.",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "session_id": session_id_property.clone(),
                                "token": {
                                    "type": "string",
                                    "description": "The paused handle's opaque token.",
                                },
                            },
                            "required": ["session_id", "token"],
                        },
                    },
                    {
                        "name": "close_session",
                        "description": "Release the session and its resources; the session_id becomes invalid. stdout is protocol-only; remote restart is not supported.",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "session_id": session_id_property.clone(),
                            },
                            "required": ["session_id"],
                        },
                    },
                ]
            }),
        )
    }

    /// MCP `tools/call`: the single entry point for every operation —
    /// the raw custom method names are replaced by this surface
    /// (contract §13). `eval`/`run`/`compile` execute on the session's
    /// worker thread so `cancel` stays serviceable mid-run; the rest
    /// answer inline.
    fn tools_call(&self, params: &Json, id: Json, out: &Sender<Json>) {
        let Some(name) = params.get("name").and_then(Json::as_str) else {
            let _ = out.send(tool_error(
                id,
                CODE_INVALID_PARAMS,
                "invalid params: name is a string",
            ));
            return;
        };
        let arguments = params
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));
        match name {
            "create_session" => {
                let _ = out.send(self.create_session(&arguments, id));
            }
            "compile" => self.compile(&arguments, id, out),
            "eval" => self.spawn_eval(&arguments, id, out),
            "run" => self.spawn_run(&arguments, id, out),
            "cancel" => {
                let _ = out.send(self.cancel(&arguments, id));
            }
            "pause" => {
                let _ = out.send(self.pause(&arguments, id));
            }
            "resume" => self.resume(&arguments, id, out),
            "close_session" => {
                let _ = out.send(self.close_session(&arguments, id));
            }
            _ => {
                let _ = out.send(tool_error(
                    id,
                    CODE_METHOD_NOT_FOUND,
                    format!("unknown tool: {name}"),
                ));
            }
        }
    }

    /// Create a session with the requested capabilities and budgets
    /// (contract §2/§4/§8). The session id comes from the harness, and
    /// the server registers it by that id.
    fn create_session(&self, params: &Json, id: Json) -> Json {
        let capabilities = match parse_capabilities(params) {
            Ok(set) => set,
            Err(message) => return tool_error(id, CODE_INVALID_PARAMS, message),
        };
        let budgets = match parse_budgets(params) {
            Ok(budgets) => budgets,
            Err(message) => return tool_error(id, CODE_INVALID_PARAMS, message),
        };
        let session_capabilities = capabilities;
        let session_defaults = SessionDefaults::with_budgets(budgets);
        let (ready_tx, ready_rx) = mpsc::channel();
        let (commands, command_rx) = mpsc::channel();
        thread::spawn(move || {
            session_worker(session_capabilities, session_defaults, ready_tx, command_rx)
        });
        let ready = match ready_rx.recv() {
            Ok(ready) => ready,
            Err(_) => {
                return tool_error(id, CODE_SESSION_NOT_FOUND, "session thread failed to start");
            }
        };
        self.sessions.lock().insert(
            ready.0,
            SessionHandle {
                commands,
                cancel: ready.1,
                pause: ready.2,
                in_flight: ready.3,
            },
        );
        tool_result(id, json!({ "session_id": ready.0 }))
    }

    /// Compile source without executing it (contract §5), on the
    /// session's own thread.
    fn compile(&self, params: &Json, id: Json, out: &Sender<Json>) {
        let handle = match self.with_session(params, id.clone()) {
            Ok(handle) => handle,
            Err(response) => {
                let _ = out.send(response);
                return;
            }
        };
        let Ok((name, source)) = name_and_source(params) else {
            let _ = out.send(tool_error(
                id,
                CODE_INVALID_PARAMS,
                "invalid params: name and source are strings",
            ));
            return;
        };
        let command = Command::Compile {
            name,
            source: source.to_string(),
            request_id: id.clone(),
            out: out.clone(),
        };
        if handle.commands.send(command).is_err() {
            let _ = out.send(tool_error(
                id,
                CODE_INTERNAL_ERROR,
                "session worker stopped",
            ));
        }
    }

    /// Evaluate source in a fresh context (contract §6). Harness errors
    /// are returned inside the result envelope, not as tool errors: the
    /// response is a success carrying `error` (contract §10). The run
    /// executes on the session's thread so `cancel` can be serviced.
    fn spawn_eval(&self, params: &Json, id: Json, out: &Sender<Json>) {
        let handle = match self.with_session(params, id.clone()) {
            Ok(handle) => handle,
            Err(response) => {
                let _ = out.send(response);
                return;
            }
        };
        let Ok((name, source)) = name_and_source(params) else {
            let _ = out.send(tool_error(
                id,
                CODE_INVALID_PARAMS,
                "invalid params: name and source are strings",
            ));
            return;
        };
        let command = Command::Eval {
            name,
            source: source.to_string(),
            request_id: id.clone(),
            out: out.clone(),
        };
        if handle.commands.send(command).is_err() {
            let _ = out.send(tool_error(
                id,
                CODE_INTERNAL_ERROR,
                "session worker stopped",
            ));
        }
    }

    /// Run a still image (contract §14; zioge container) on the session's thread.
    fn spawn_run(&self, params: &Json, id: Json, out: &Sender<Json>) {
        let handle = match self.with_session(params, id.clone()) {
            Ok(handle) => handle,
            Err(response) => {
                let _ = out.send(response);
                return;
            }
        };
        let Some(image_path) = params.get("image_path").and_then(Json::as_str) else {
            let _ = out.send(tool_error(
                id,
                CODE_INVALID_PARAMS,
                "invalid params: image_path is a string",
            ));
            return;
        };
        let command = Command::Run {
            image_path: std::path::PathBuf::from(image_path),
            request_id: id.clone(),
            out: out.clone(),
        };
        if handle.commands.send(command).is_err() {
            let _ = out.send(tool_error(
                id,
                CODE_INTERNAL_ERROR,
                "session worker stopped",
            ));
        }
    }

    /// Cancel via `SessionId + RunId` (contract §3/§9). With `run_id`,
    /// the token is armed only when the id names the run actually in
    /// flight; a mismatched or already-delivered id is a typed error and
    /// leaves the running eval untouched. Without `run_id`, cancels
    /// whatever is in flight (legacy behaviour, kept for the
    /// session-level tests).
    fn cancel(&self, params: &Json, id: Json) -> Json {
        let handle = match self.with_session(params, id.clone()) {
            Ok(handle) => handle,
            Err(response) => return response,
        };
        let Some(run_id) = params.get("run_id").and_then(Json::as_u64) else {
            handle.cancel.store(true, Ordering::SeqCst);
            return tool_result(id, json!({ "ok": true }));
        };
        let in_flight = (*handle.in_flight.lock()).map(|run| run.0);
        if in_flight == Some(run_id) {
            handle.cancel.store(true, Ordering::SeqCst);
            tool_result(id, json!({ "ok": true, "run_id": run_id }))
        } else {
            tool_error(
                id,
                CODE_RUN_NOT_FOUND,
                format!("run {run_id} is not in flight"),
            )
        }
    }

    /// Arm a pause on the in-flight run (WP-06 slice 3, ADR-032),
    /// addressed like cancel: without run_id it arms whatever is in
    /// flight; with run_id only when it names the running eval. The ack
    /// is immediate — the pause itself arrives as the run's envelope with
    /// the paused handle.
    fn pause(&self, params: &Json, id: Json) -> Json {
        let handle = match self.with_session(params, id.clone()) {
            Ok(handle) => handle,
            Err(response) => return response,
        };
        let Some(run_id) = params.get("run_id").and_then(Json::as_u64) else {
            handle.pause.store(true, Ordering::SeqCst);
            return tool_result(id, json!({ "ok": true }));
        };
        let in_flight = (*handle.in_flight.lock()).map(|run| run.0);
        if in_flight == Some(run_id) {
            handle.pause.store(true, Ordering::SeqCst);
            tool_result(id, json!({ "ok": true, "run_id": run_id }))
        } else {
            tool_error(
                id,
                CODE_RUN_NOT_FOUND,
                format!("run {run_id} is not in flight"),
            )
        }
    }

    /// Queue a resume on the session's worker (WP-06 slice 3, ADR-032):
    /// the response is the resumed run's envelope, which may itself carry
    /// a fresh paused handle when the rest of the program pauses again.
    fn resume(&self, params: &Json, id: Json, out: &Sender<Json>) {
        let handle = match self.with_session(params, id.clone()) {
            Ok(handle) => handle,
            Err(response) => {
                let _ = out.send(response);
                return;
            }
        };
        let Some(token) = params.get("token").and_then(Json::as_str) else {
            let _ = out.send(tool_error(
                id,
                CODE_INVALID_PARAMS,
                "invalid params: token is a string",
            ));
            return;
        };
        let command = Command::Resume {
            token: token.to_string(),
            request_id: id.clone(),
            out: out.clone(),
        };
        if handle.commands.send(command).is_err() {
            let _ = out.send(tool_error(
                id,
                CODE_INTERNAL_ERROR,
                "session worker stopped",
            ));
        }
    }

    /// Remove the session from the map and release it (contract §2).
    fn close_session(&self, params: &Json, id: Json) -> Json {
        let Some(session_id) = params.get("session_id").and_then(Json::as_u64) else {
            return tool_error(
                id,
                CODE_INVALID_PARAMS,
                "invalid params: session_id is a non-negative integer",
            );
        };
        match self.sessions.lock().remove(&session_id) {
            None => tool_error(id, CODE_SESSION_NOT_FOUND, "session not found"),
            Some(handle) => {
                // Ask a running eval to stop, then queue the close behind
                // it. The worker owns the session and releases it.
                handle.cancel.store(true, Ordering::SeqCst);
                let _ = handle.commands.send(Command::Close);
                tool_result(id, json!({ "ok": true }))
            }
        }
    }

    /// Look up the session named by `params.session_id`.
    fn with_session(&self, params: &Json, id: Json) -> Result<SessionHandle, Json> {
        let Some(session_id) = params.get("session_id").and_then(Json::as_u64) else {
            return Err(tool_error(
                id,
                CODE_INVALID_PARAMS,
                "invalid params: session_id is a non-negative integer",
            ));
        };
        match self.sessions.lock().get(&session_id).cloned() {
            Some(session) => Ok(session),
            None => Err(tool_error(id, CODE_SESSION_NOT_FOUND, "session not found")),
        }
    }
}

/// The `name` + `source` pair shared by `compile` and `eval`.
fn name_and_source(params: &Json) -> Result<(String, &str), ()> {
    let name = params
        .get("name")
        .and_then(Json::as_str)
        .unwrap_or("eval")
        .to_string();
    let source = params.get("source").and_then(Json::as_str).ok_or(())?;
    Ok((name, source))
}

/// Capability flags → `CapabilitySet` (contract §4). The request grants
/// exactly the flags it names — zero or several, via
/// `CapabilitySet::from_bits` — and the set is fixed for the session's
/// lifetime; nothing is granted implicitly.
fn parse_capabilities(params: &Json) -> Result<CapabilitySet, String> {
    let Some(capabilities) = params.get("capabilities") else {
        return Ok(CapabilitySet::empty());
    };
    let object = capabilities
        .as_object()
        .ok_or_else(|| "capabilities must be an object".to_string())?;
    let mut granted = Vec::new();
    for (name, bit) in [
        ("FileRead", Capability::FileRead),
        ("FileWrite", Capability::FileWrite),
        ("Network", Capability::Network),
        ("ProcessSpawn", Capability::ProcessSpawn),
        ("JsEngine", Capability::JsEngine),
    ] {
        if object.get(name).and_then(Json::as_bool).unwrap_or(false) {
            granted.push(bit);
        }
    }
    Ok(CapabilitySet::from_bits(granted))
}

/// Budget fields → `Budgets` (contract §8). Every item is opt-in.
fn parse_budgets(params: &Json) -> Result<Budgets, String> {
    let Some(budgets) = params.get("budgets") else {
        return Ok(Budgets::default());
    };
    let object = budgets
        .as_object()
        .ok_or_else(|| "budgets must be an object".to_string())?;
    let fuel = opt_u64(object, "fuel")?;
    let max_duration = opt_u64(object, "max_duration_ms")?.map(Duration::from_millis);
    let max_output_bytes = opt_u64(object, "max_output_bytes")?.map(|bytes| bytes as usize);
    let depth = opt_u64(object, "depth")?;
    Ok(Budgets {
        fuel,
        max_duration,
        max_output_bytes,
        depth,
    })
}

fn opt_u64(object: &serde_json::Map<String, Json>, key: &str) -> Result<Option<u64>, String> {
    match object.get(key) {
        None => Ok(None),
        Some(value) => value
            .as_u64()
            .map(Some)
            .ok_or_else(|| format!("budgets.{key} must be a non-negative integer")),
    }
}

// ── Wire serializers ──────────────────────────────────────────────

/// `CompileResult` → the contract §5 envelope.
fn compile_envelope(result: &CompileResult) -> Json {
    json!({
        "run_id": result.run_id.0,
        "module": if result.module.is_some() { json!({ "type": "compiled" }) } else { Json::Null },
        "exports": result.exports,
        "dependencies": result.dependencies,
        "warnings": result.warnings.iter().map(diag_json).collect::<Vec<_>>(),
        "errors": result.errors.iter().map(diag_json).collect::<Vec<_>>(),
    })
}

/// `RunResult` → the contract §6 envelope. Harness errors ride inside
/// the envelope (`error`), so a failed run is still a successful
/// JSON-RPC response.
fn run_envelope(result: &RunResult) -> Json {
    let value = match &result.value {
        Some(value) => value_json(value),
        None => Json::Null,
    };
    let error = match &result.error {
        Some(error) => err_json(error),
        None => Json::Null,
    };
    let paused = match &result.paused {
        Some(info) => json!({
            "token": info.token,
            "run_id": info.run_id.0,
            "version": info.version,
            "ttl_ms": info.ttl_ms,
        }),
        None => Json::Null,
    };
    json!({
        "run_id": result.run_id.0,
        "value": value,
        "error": error,
        "output": result.output,
        "events": result.events.iter().map(event_json).collect::<Vec<_>>(),
        "fuel_spent": result.fuel_spent,
        "paused": paused,
    })
}

/// `ValueRef` wire form (Slice 1). Integers travel as decimal strings so
/// bigint precision survives the wire (contract §6 row 6, §16 open
/// question); every other value is a to-string fallback.
fn value_json(value: &Value) -> Json {
    match value {
        Value::Integer(i) => json!({ "kind": "integer", "value": i.to_string() }),
        // Bigints travel as decimal strings: the wire must not route
        // them through a float parser (contract §6's bigint note).
        Value::BigInt(b) => json!({ "kind": "bigint", "value": b.to_string() }),
        Value::String(s) => json!({ "kind": "string", "value": s }),
        Value::Nil => json!({ "kind": "nil", "value": Json::Null }),
        Value::Boolean(b) => json!({ "kind": "boolean", "value": b }),
        Value::Float(f) => json!({ "kind": "float", "value": f }),
        Value::Symbol(s) => json!({ "kind": "symbol", "value": s }),
        Value::Keyword(k) => json!({ "kind": "keyword", "value": k }),
        Value::List(_) => json!({ "kind": "list", "value": value.to_string() }),
        Value::Vector(_) => json!({ "kind": "vector", "value": value.to_string() }),
        Value::Map(_) => json!({ "kind": "map", "value": value.to_string() }),
        Value::Function(_) => json!({ "kind": "function", "value": value.to_string() }),
        Value::NativeFunction(_) => json!({ "kind": "native", "value": value.to_string() }),
        Value::Object(_) => json!({ "kind": "z_os_object", "value": value.to_string() }),
        // Char/macro/buffer/future/channel have no listed kind; the
        // to-string fallback stands in until the full Value codec.
        _ => json!({ "kind": "atom", "value": value.to_string() }),
    }
}

/// `ErrRef` wire form. The typed harness errors carry structured fields;
/// every other `EvalError` is the `Eval` kind with a to-string message
/// (the location text is embedded in the message; structured span
/// extraction for every variant is a later slice).
fn err_json(error: &EvalError) -> Json {
    match error {
        EvalError::CapabilityDenied { capability, span } => json!({
            "kind": "CapabilityDenied",
            "message": format!("capability denied: {capability}"),
            "span": span_json(span.span),
            "capability": capability,
            "fuel_spent": Json::Null,
            "elapsed_ms": Json::Null,
        }),
        EvalError::Cancelled { fuel_spent, span } => json!({
            "kind": "Cancelled",
            "message": "cancelled",
            "span": span_json(span.span),
            "fuel_spent": fuel_spent,
            "elapsed_ms": Json::Null,
        }),
        EvalError::TimedOut {
            elapsed_ms,
            fuel_spent,
            span,
        } => json!({
            "kind": "TimedOut",
            "message": "timed out",
            "span": span_json(span.span),
            "fuel_spent": fuel_spent,
            "elapsed_ms": elapsed_ms,
        }),
        EvalError::LoadError(message, span) => json!({
            "kind": "LoadError",
            "message": message,
            "span": span_json(span.span),
            "fuel_spent": Json::Null,
            "elapsed_ms": Json::Null,
        }),
        EvalError::Custom(message, span) => json!({
            "kind": "Custom",
            "message": message,
            "span": span_json(span.span),
            "fuel_spent": Json::Null,
            "elapsed_ms": Json::Null,
        }),
        other => json!({
            "kind": "Eval",
            "message": other.to_string(),
            "span": Json::Null,
            "fuel_spent": Json::Null,
            "elapsed_ms": Json::Null,
        }),
    }
}

/// `Diagnostic` → wire form (compile envelope, contract §5).
fn diag_json(diagnostic: &Diagnostic) -> Json {
    json!({
        "message": diagnostic.message,
        "span": span_json(diagnostic.span),
    })
}

/// Observer event → wire form (contract §6/§7).
fn event_json(event: &ObserverEvent) -> Json {
    json!({
        "kind": event.kind,
        "span": span_json(event.span),
    })
}

/// `Option<Span>` → structured location or null.
fn span_json(span: Option<Span>) -> Json {
    match span {
        Some(span) => json!({
            "start": span.start.0,
            "end": span.end.0,
            "line": span.line,
            "col": span.col,
        }),
        None => Json::Null,
    }
}

// ── JSON-RPC envelopes ────────────────────────────────────────────

fn result_response(id: Json, result: Json) -> Json {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn error_response(id: Json, code: i64, message: impl Into<String>) -> Json {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message.into() },
    })
}

/// Standard MCP `tools/call` result: the harness payload serialized as
/// text in a `content` array, `isError: false`. The harness envelope
/// fields (value/error/output/events/fuel_spent/run_id) survive intact
/// inside the text (contract §5/§6/§13).
fn tool_result(id: Json, payload: Json) -> Json {
    result_response(
        id,
        json!({
            "content": [ { "type": "text", "text": payload.to_string() } ],
            "isError": false,
        }),
    )
}

/// Standard MCP `tools/call` error result: a structured `{ code,
/// message }` payload as text, `isError: true`. Same code space as the
/// JSON-RPC errors (session not found -32000, run not in flight -32005).
fn tool_error(id: Json, code: i64, message: impl Into<String>) -> Json {
    let payload = json!({ "code": code, "message": message.into() });
    result_response(
        id,
        json!({
            "content": [ { "type": "text", "text": payload.to_string() } ],
            "isError": true,
        }),
    )
}

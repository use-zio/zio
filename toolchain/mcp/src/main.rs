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
//! harness tools are `create_session`, `compile`, `eval`, `run`, `cancel`,
//! `pause`, `resume`, `close_session` (contract §13); every operation goes through
//! `tools/call`, and each result is the harness envelope serialized as
//! text in the standard `content` array.
//!
//! P6-b experiment tools (ADR-048 决定 5，计划 §7.2/§7.3):
//! `experiment_describe/create_session/run/observe/cancel/reset/close` —
//! 有状态实验会话，执行经 **受限 runner 子进程**（zio-proc 防线：进程
//! 组 setpgid + rlimits + env_clear 零白名单 + 帧帽/输出帽 + lifetime
//! 组杀）。语言代码永远不在 MCP 服务进程里求值；实验会话不继承 SSR
//! 环境或生产资源绑定（子进程环境清零）。步数预算与进程 rlimits 双层
//! 都在；取消 = 进程组 SIGKILL——会话随之死亡是如实可观察事实
//! （后续操作类型化拒绝）。runner 二进制定位：`ZIO_EXPERIMENT_RUNNER`
//! 环境变量优先，其次与 zio-mcp 同目录的 `zio-experiment-runner`。
//! 远程传输（受认证 Streamable HTTP）归 P7A，本文件 stdio 现状即边界。
//!
//! Sessions live server-side, keyed by the harness-generated `SessionId`;
//! a reconnect within the same server process reuses the id. Remote
//! restart is explicitly out of scope for this slice (contract §13;
//! ZIO-012) and is stated in every tool description.
//!
//! Caveats:
//! - line-delimited JSON, not Content-Length framing;
//! - `eval`/`run`/`experiment_run` execute on a worker thread so `cancel`
//!   can be serviced while a run is in flight; other tools answer inline;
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
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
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
use zio_host::runner::{
    CancelHandle, ExitClass, ExperimentRunner, RunnerBudgets, RunnerCapabilities, RunnerLimits,
    RunnerSeed,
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
/// P6-b experiment tool-level error: the experiment session is not
/// known, or the runner refused a typed operation (dead session,
/// no observation yet, protocol violation). Details travel in the
/// message; language-level results ride inside experiment_run payloads.
const CODE_EXPERIMENT_ERROR: i64 = -32006;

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

/// 一个 P6-b 实验会话：受限 runner 进程（Arc 共享——方法全部 &self，
/// 内部 Mutex 护管道；cancel 不需要锁）+ 创建期固化的预算/能力/初始
/// 环境面（describe 如实报告）。
struct ExperimentEntry {
    runner: Arc<ExperimentRunner>,
    budgets: RunnerBudgets,
    capabilities: RunnerCapabilities,
    initial_environment: &'static str,
    cancel: CancelHandle,
}

/// Server state (contract §2/§13): sessions keyed by harness-generated
/// `SessionId`. Each session owns a thread, so `cancel` is serviced while
/// an eval is in flight without moving the `!Send` runtime. Experiment
/// sessions live in their own map, keyed by a server-assigned id.
#[derive(Default)]
struct Server {
    sessions: Mutex<HashMap<u64, SessionHandle>>,
    experiments: Mutex<HashMap<u64, ExperimentEntry>>,
}

static NEXT_EXPERIMENT_ID: AtomicU64 = AtomicU64::new(1);

/// Locate the restricted runner binary: `ZIO_EXPERIMENT_RUNNER` first,
/// then next to this binary. Absent is a typed tool error — never a
/// silent in-process fallback (语言代码不在服务进程求值是硬边界).
fn runner_binary_path() -> Result<PathBuf, String> {
    if let Ok(path) = std::env::var("ZIO_EXPERIMENT_RUNNER") {
        let path = PathBuf::from(path);
        if path.exists() {
            return Ok(path);
        }
        return Err(format!(
            "ZIO_EXPERIMENT_RUNNER points at a missing file: {}",
            path.display()
        ));
    }
    let alongside = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("zio-experiment-runner")));
    match alongside {
        Some(path) if path.exists() => Ok(path),
        other => Err(format!(
            "restricted runner binary not found (looked at {:?}); set ZIO_EXPERIMENT_RUNNER",
            other
        )),
    }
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
        let experiment_id_property = json!({
            "type": "integer",
            "description": "Experiment session id returned by experiment_create_session.",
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
                        "description": "Run a still image by path in a fresh context (.zioge containers only; legacy zio-image is refused with `zio image convert` guidance); returns the result envelope (value/error/output/events/fuel_spent/run_id), with stdout output captured into the envelope. stdout is protocol-only; remote restart is not supported.",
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
                    // ── P6-b 实验会话（ADR-048 决定 5）：受限 runner 子进程。
                    // 语言代码不在服务进程求值；会话不继承 SSR 环境或生产
                    // 资源绑定（子进程 env 清零）；预算与能力在创建期固化。
                    {
                        "name": "experiment_create_session",
                        "description": "Create an experiment session; returns experiment_id and the runner subprocess pid. Execution runs in a RESTRICTED SUBPROCESS (own process group, CPU/process rlimits, environment cleared to nothing) — the MCP server process never evaluates experiment source, and the session inherits no SSR environment or production bindings. Capabilities and budgets are granted at creation and are immutable. Steps share one session (bindings and definitions persist across steps); different experiment sessions are isolated processes. stdout is protocol-only; remote transport is not supported (stdio only).",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "seed_source": {
                                    "type": "string",
                                    "description": "Seed source evaluated once at creation/reset to build the initial environment. Mutually exclusive with seed_image.",
                                },
                                "seed_image": {
                                    "type": "string",
                                    "description": "Path of a .zioge container whose roots are restored as the initial environment (no entry execution). Mutually exclusive with seed_source.",
                                },
                                "capabilities": {
                                    "type": "object",
                                    "description": "Capability flags to grant: FileRead/FileWrite/Network/ProcessSpawn/JsEngine booleans; nothing is granted implicitly.",
                                },
                                "budgets": {
                                    "type": "object",
                                    "description": "Per-step budgets: fuel (integer), max_duration_ms (integer), max_output_bytes (integer), depth (integer), workspace_quota (integer). Process-level rlimits and lifetime apply regardless.",
                                },
                            },
                            "required": [],
                        },
                    },
                    {
                        "name": "experiment_describe",
                        "description": "Describe an experiment session without side effects: experiment_id, runner subprocess pid, whether the session process is dead, the budgets and capabilities fixed at creation, and the initial-environment kind. stdout is protocol-only; remote transport is not supported.",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "experiment_id": experiment_id_property.clone(),
                            },
                            "required": ["experiment_id"],
                        },
                    },
                    {
                        "name": "experiment_run",
                        "description": "Run one experiment step (a source string evaluated on the session's persistent environment; bindings and definitions persist across steps). The response payload carries value_text/output/error_kind/error_message/revision/fuel_spent plus the runner record (pid, budgets, fuel_spent, exit_class, signal). Output and value serialization are bounded at the configured budgets and explicitly flagged when truncated. Cancelling, timeouts, process death and protocol violations are structured exit classes, never fabricated results. stdout is protocol-only; remote transport is not supported.",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "experiment_id": experiment_id_property.clone(),
                                "name": { "type": "string", "description": "Step name for diagnostics." },
                                "source": { "type": "string", "description": "Zio source of this step." },
                            },
                            "required": ["experiment_id", "source"],
                        },
                    },
                    {
                        "name": "experiment_observe",
                        "description": "Return the most recent observation of an experiment session without re-running anything (repeated observation never replays side effects). Typed refusal when no step has run yet. stdout is protocol-only; remote transport is not supported.",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "experiment_id": experiment_id_property.clone(),
                            },
                            "required": ["experiment_id"],
                        },
                    },
                    {
                        "name": "experiment_cancel",
                        "description": "Cancel an experiment session by SIGKILLing its process group: the in-flight step stops immediately (this does not rely on cooperative fuel), and the session process is DEAD afterwards — later operations on the same experiment_id are typed refusals; create a new session to continue. stdout is protocol-only; remote transport is not supported.",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "experiment_id": experiment_id_property.clone(),
                            },
                            "required": ["experiment_id"],
                        },
                    },
                    {
                        "name": "experiment_reset",
                        "description": "Reset an experiment session to its exact initial environment: the old context and workspace are destroyed (bindings, definitions, macros, files dropped), the revision counter returns to zero, and the observation history clears. Failed steps are not rolled back transactionally — reset is the only recovery. stdout is protocol-only; remote transport is not supported.",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "experiment_id": experiment_id_property.clone(),
                            },
                            "required": ["experiment_id"],
                        },
                    },
                    {
                        "name": "experiment_close",
                        "description": "Close an experiment session: the runner subprocess is terminated and reaped, and the experiment_id becomes invalid. stdout is protocol-only; remote transport is not supported.",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "experiment_id": experiment_id_property.clone(),
                            },
                            "required": ["experiment_id"],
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
            // ── P6-b 实验会话 ─────────────────────────────────────
            "experiment_create_session" => {
                let _ = out.send(self.experiment_create_session(&arguments, id));
            }
            "experiment_describe" => {
                let _ = out.send(self.experiment_describe(&arguments, id));
            }
            "experiment_run" => self.experiment_run(&arguments, id, out),
            "experiment_observe" => {
                let _ = out.send(self.experiment_observe(&arguments, id));
            }
            "experiment_cancel" => {
                let _ = out.send(self.experiment_cancel(&arguments, id));
            }
            "experiment_reset" => {
                let _ = out.send(self.experiment_reset(&arguments, id));
            }
            "experiment_close" => {
                let _ = out.send(self.experiment_close(&arguments, id));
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
        if thread::Builder::new()
            .name("zio-mcp-session".to_string())
            .stack_size(64 * 1024 * 1024)
            .spawn(move || {
                session_worker(session_capabilities, session_defaults, ready_tx, command_rx)
            })
            .is_err()
        {
            return tool_error(id, CODE_SESSION_NOT_FOUND, "session thread failed to start");
        }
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

    // ── P6-b 实验会话工具 ─────────────────────────────────────────

    /// Spawn 一次实验会话的受限 runner 进程（预算/能力/初始环境在创建
    /// 期固化）。runner 二进制定位失败是类型化错误——绝不静默回退到
    /// 服务进程内求值。
    fn experiment_create_session(&self, params: &Json, id: Json) -> Json {
        let executable = match runner_binary_path() {
            Ok(path) => path,
            Err(message) => return tool_error(id, CODE_EXPERIMENT_ERROR, message),
        };
        let budgets = parse_experiment_budgets(params);
        let capabilities = parse_experiment_capabilities(params);
        let seed_source = params
            .get("seed_source")
            .and_then(Json::as_str)
            .map(|s| s.to_string());
        let seed_image = params
            .get("seed_image")
            .and_then(Json::as_str)
            .map(PathBuf::from);
        if seed_source.is_some() && seed_image.is_some() {
            return tool_error(
                id,
                CODE_INVALID_PARAMS,
                "invalid params: seed_source and seed_image are mutually exclusive",
            );
        }
        let initial_environment = if seed_image.is_some() {
            "seed-image"
        } else {
            "seed-source"
        };
        let seed = RunnerSeed {
            source: seed_source,
            image: seed_image,
        };
        let runner = match ExperimentRunner::spawn(
            &executable,
            &seed,
            &budgets,
            &capabilities,
            RunnerLimits::default(),
            std::env::temp_dir(),
        ) {
            Ok(runner) => runner,
            Err(error) => {
                return tool_error(
                    id,
                    CODE_EXPERIMENT_ERROR,
                    format!("experiment runner spawn failed: {error}"),
                );
            }
        };
        let experiment_id = NEXT_EXPERIMENT_ID.fetch_add(1, Ordering::SeqCst);
        let pid = runner.pid();
        let cancel = runner.cancel_handle();
        let runner = Arc::new(runner);
        self.experiments.lock().insert(
            experiment_id,
            ExperimentEntry {
                runner,
                budgets,
                capabilities,
                initial_environment,
                cancel,
            },
        );
        tool_result(
            id,
            json!({
                "experiment_id": experiment_id,
                "pid": pid,
                "initial_environment": initial_environment,
                "execution": "restricted subprocess (process group + rlimits + cleared environment)",
            }),
        )
    }

    /// 查询无副作用：runner 进程身份与创建期固化的预算/能力面。
    fn experiment_describe(&self, params: &Json, id: Json) -> Json {
        let Some(entry) = self.with_experiment(params, id.clone()) else {
            return tool_error(id, CODE_EXPERIMENT_ERROR, "experiment not found");
        };
        tool_result(
            id,
            json!({
                "experiment_id": params.get("experiment_id").and_then(Json::as_u64),
                "pid": entry.runner.pid(),
                "dead": entry.runner.is_dead(),
                "initial_environment": entry.initial_environment,
                "budgets": serde_json::to_value(&entry.budgets).unwrap_or(Json::Null),
                "capabilities": serde_json::to_value(entry.capabilities).unwrap_or(Json::Null),
                "execution": "restricted subprocess (process group + rlimits + cleared environment)",
            }),
        )
    }

    /// 一个实验步骤：worker 线程执行（run 持 runner 内部管道锁），使
    /// experiment_cancel 在运行中可达。语言级结果（成功/失败）在载荷
    /// 里；进程级故障是结构化 exit_class，绝无编造结果。
    fn experiment_run(&self, params: &Json, id: Json, out: &Sender<Json>) {
        let entry = match self.with_experiment(params, id.clone()) {
            Some(entry) => entry,
            None => {
                let _ = out.send(tool_error(
                    id,
                    CODE_EXPERIMENT_ERROR,
                    "experiment not found",
                ));
                return;
            }
        };
        let Some(source) = params.get("source").and_then(Json::as_str) else {
            let _ = out.send(tool_error(
                id,
                CODE_INVALID_PARAMS,
                "invalid params: source is a string",
            ));
            return;
        };
        let name = params
            .get("name")
            .and_then(Json::as_str)
            .unwrap_or("experiment-step")
            .to_string();
        let source = source.to_string();
        let runner = entry.runner.clone();
        let out = out.clone();
        let _ = thread::Builder::new()
            .name("zio-mcp-experiment".to_string())
            .stack_size(64 * 1024 * 1024)
            .spawn(move || {
                let outcome = runner.run(&name, &source);
                let payload = experiment_outcome_payload(&outcome);
                let _ = out.send(tool_result(id, payload));
            });
    }

    /// 最近观察：runner 子进程缓存面，不重放求值。
    fn experiment_observe(&self, params: &Json, id: Json) -> Json {
        let entry = match self.with_experiment(params, id.clone()) {
            Some(entry) => entry,
            None => return tool_error(id, CODE_EXPERIMENT_ERROR, "experiment not found"),
        };
        match entry.runner.observe() {
            Ok(Some(observation)) => {
                let payload = serde_json::to_value(&observation).unwrap_or(Json::Null);
                tool_result(id, payload)
            }
            Ok(None) => tool_result(
                id,
                json!({ "observation": Json::Null, "error_kind": "NoObservation" }),
            ),
            Err(error) => tool_error(
                id,
                CODE_EXPERIMENT_ERROR,
                format!("experiment observe failed: {error}"),
            ),
        }
    }

    /// 取消：组 SIGKILL（不依赖 cooperative fuel）；会话死亡是如实
    /// 可观察事实。
    fn experiment_cancel(&self, params: &Json, id: Json) -> Json {
        let entry = match self.with_experiment(params, id.clone()) {
            Some(entry) => entry,
            None => return tool_error(id, CODE_EXPERIMENT_ERROR, "experiment not found"),
        };
        entry.cancel.cancel();
        tool_result(
            id,
            json!({
                "ok": true,
                "pid": entry.runner.pid(),
                "note": "process group killed; the experiment session is dead",
            }),
        )
    }

    /// 重置：销毁旧状态按初始环境重建（旧工作区与外部句柄销毁）。
    fn experiment_reset(&self, params: &Json, id: Json) -> Json {
        let entry = match self.with_experiment(params, id.clone()) {
            Some(entry) => entry,
            None => return tool_error(id, CODE_EXPERIMENT_ERROR, "experiment not found"),
        };
        match entry.runner.reset() {
            Ok(()) => tool_result(id, json!({ "ok": true, "revision": 0 })),
            Err(error) => tool_error(
                id,
                CODE_EXPERIMENT_ERROR,
                format!("experiment reset failed: {error}"),
            ),
        }
    }

    /// 关闭：终止并收尸 runner 进程，experiment_id 失效。
    fn experiment_close(&self, params: &Json, id: Json) -> Json {
        let Some(experiment_id) = params.get("experiment_id").and_then(Json::as_u64) else {
            return tool_error(
                id,
                CODE_INVALID_PARAMS,
                "invalid params: experiment_id is a non-negative integer",
            );
        };
        match self.experiments.lock().remove(&experiment_id) {
            None => tool_error(id, CODE_EXPERIMENT_ERROR, "experiment not found"),
            Some(entry) => {
                entry.runner.close();
                tool_result(id, json!({ "ok": true }))
            }
        }
    }

    /// Look up the experiment named by `params.experiment_id`; returns a
    /// cheap clone of the entry (runner behind an Arc).
    fn with_experiment(&self, params: &Json, _id: Json) -> Option<ExperimentEntry> {
        let experiment_id = params.get("experiment_id").and_then(Json::as_u64)?;
        let guard = self.experiments.lock();
        guard.get(&experiment_id).map(|entry| ExperimentEntry {
            runner: entry.runner.clone(),
            budgets: entry.budgets.clone(),
            capabilities: entry.capabilities,
            initial_environment: entry.initial_environment,
            cancel: entry.cancel.clone(),
        })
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

// ── P6-b 实验工具的线格式助手 ─────────────────────────────────────

/// budgets JSON → runner 预算（缺字段 = 该项不设限；进程防线独立生效）。
fn parse_experiment_budgets(params: &Json) -> RunnerBudgets {
    let Some(object) = params.get("budgets").and_then(Json::as_object) else {
        return RunnerBudgets::none();
    };
    let field = |key: &str| object.get(key).and_then(Json::as_u64);
    RunnerBudgets {
        fuel: field("fuel"),
        max_duration_ms: field("max_duration_ms"),
        max_output_bytes: field("max_output_bytes").map(|bytes| bytes as usize),
        depth: field("depth"),
        workspace_quota: field("workspace_quota"),
    }
}

/// capabilities JSON → runner 能力（零隐式授予）。
fn parse_experiment_capabilities(params: &Json) -> RunnerCapabilities {
    let Some(object) = params.get("capabilities").and_then(Json::as_object) else {
        return RunnerCapabilities::none();
    };
    let flag = |key: &str| object.get(key).and_then(Json::as_bool).unwrap_or(false);
    RunnerCapabilities {
        file_read: flag("FileRead"),
        file_write: flag("FileWrite"),
        network: flag("Network"),
        process_spawn: flag("ProcessSpawn"),
        js_engine: flag("JsEngine"),
    }
}

/// exit_class 的线格式名（结构化类别，不靠消息文本猜）。
fn exit_class_name(class: &ExitClass) -> &'static str {
    match class {
        ExitClass::Completed => "Completed",
        ExitClass::LanguageError => "LanguageError",
        ExitClass::Cancelled => "Cancelled",
        ExitClass::TimedOut => "TimedOut",
        ExitClass::ProcessDied => "ProcessDied",
        ExitClass::OutputCap => "OutputCap",
        ExitClass::ProtocolViolation => "ProtocolViolation",
        ExitClass::SessionDead => "SessionDead",
    }
}

/// 一次实验 run 的响应载荷：观察面（值/输出/错误/修订/消耗/截断标记）
/// + runner 身份记录（pid/预算/实际消耗/退出类别/信号）。
fn experiment_outcome_payload(outcome: &zio_host::runner::ExperimentRunOutcome) -> Json {
    let observation = match &outcome.observation {
        Some(observation) => serde_json::to_value(observation).unwrap_or(Json::Null),
        None => Json::Null,
    };
    let record = &outcome.record;
    json!({
        "observation": observation,
        "record": {
            "pid": record.pid,
            "request_id": record.request_id,
            "budgets": serde_json::to_value(&record.budgets).unwrap_or(Json::Null),
            "fuel_spent": record.fuel_spent,
            "exit_class": exit_class_name(&record.exit_class),
            "signal": record.signal,
            "detail": record.detail,
        },
    })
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
        // Rationals keep their exact reduced text (ADR-053); a complex
        // prints as its read syntax.
        Value::Rational(r) => json!({ "kind": "rational", "value": r.to_string() }),
        Value::Complex(_) => json!({ "kind": "complex", "value": value.to_string() }),
        Value::String(s) => json!({ "kind": "string", "value": s.as_str() }),
        Value::Nil => json!({ "kind": "nil", "value": Json::Null }),
        Value::Boolean(b) => json!({ "kind": "boolean", "value": b }),
        Value::Float(f) => json!({ "kind": "float", "value": f }),
        Value::Symbol(s) => json!({ "kind": "symbol", "value": s.as_str() }),
        Value::Keyword(k) => json!({ "kind": "keyword", "value": k.as_str() }),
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
            "message": format!("capability-denied: {capability}"),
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

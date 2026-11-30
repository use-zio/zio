//! P6-b 受限 runner 子进程入口：NDJSON 帧协议的服务端执行端。
//!
//! stdin 每行一请求帧，stdout 每行一响应帧（flush）；语言代码的
//! `print`/`println` 被 `ExperimentSession` 捕获进观察信封——真 stdout
//! 只承载协议，运行输出不污染通道。环境由父进程 env_clear 到零；执行
//! 在 [`ExperimentSession`]（预算：fuel/墙钟/输出/深度 + 工作区配额）
//! 上，与 core 侧合同同一语义。
//!
//! 协议违约（非 JSON 行、未知 op、未初始化即 run）立即 `exit(2)`——
//! 会话不可信即终止；宿主侧把它结构化为 ProcessDied/ProtocolViolation，
//! 绝不会把违约当正常结果。

use std::io::{BufRead, Write};
use std::time::Duration;

use zio_core::experiment::{ExperimentBudgets, ExperimentConfig, ExperimentSession};
use zio_core::harness::{Capability, CapabilitySet};
use zio_host::runner::{RunnerBudgets, RunnerCapabilities, RunnerObservation, RunnerSeed};

fn main() {
    let stdin = std::io::stdin();
    let mut session: Option<ExperimentSession> = None;
    for line in stdin.lock().lines() {
        let Ok(line) = line else {
            break; // EOF：父进程关流，礼貌退出。
        };
        let request: serde_json::Value = match serde_json::from_str(line.trim()) {
            Ok(value) => value,
            Err(_) => std::process::exit(2), // 协议违约：立即终止。
        };
        let id = request
            .get("id")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        let op = request
            .get("op")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        match op {
            "init" => {
                if session.is_some() {
                    refuse(id, "ProtocolError", "already initialized");
                    continue;
                }
                let seed: RunnerSeed = serde_json::from_value(
                    request
                        .get("seed")
                        .cloned()
                        .unwrap_or(serde_json::Value::Null),
                )
                .unwrap_or_default();
                let budgets: RunnerBudgets = serde_json::from_value(
                    request
                        .get("budgets")
                        .cloned()
                        .unwrap_or(serde_json::Value::Null),
                )
                .unwrap_or_default();
                let capabilities: RunnerCapabilities = serde_json::from_value(
                    request
                        .get("capabilities")
                        .cloned()
                        .unwrap_or(serde_json::Value::Null),
                )
                .unwrap_or_default();
                let config = build_config(&seed, &budgets, &capabilities);
                match ExperimentSession::create(config) {
                    Ok(created) => {
                        session = Some(created);
                        acknowledge(id);
                    }
                    Err(error) => refuse(id, "InitFailed", &error.to_string()),
                }
            }
            "run" => {
                let Some(s) = session.as_ref() else {
                    refuse(id, "ProtocolError", "not initialized");
                    continue;
                };
                let name = request
                    .get("name")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("run");
                let Some(source) = request.get("source").and_then(serde_json::Value::as_str) else {
                    refuse(id, "ProtocolError", "run requires source");
                    continue;
                };
                let observation = s.run(name, source);
                let payload = observation_to_wire(&observation);
                match serde_json::to_value(&payload) {
                    Ok(value) => respond(id, true, None, None, Some(value)),
                    Err(error) => refuse(id, "ProtocolError", &error.to_string()),
                }
            }
            "observe" => {
                let Some(s) = session.as_ref() else {
                    refuse(id, "ProtocolError", "not initialized");
                    continue;
                };
                match s.observe() {
                    Ok(stored) => {
                        let payload = observation_to_wire(&stored);
                        match serde_json::to_value(&payload) {
                            Ok(value) => respond(id, true, None, None, Some(value)),
                            Err(error) => refuse(id, "ProtocolError", &error.to_string()),
                        }
                    }
                    Err(error) => refuse(id, "NoObservation", &error.to_string()),
                }
            }
            "reset" => {
                let Some(s) = session.as_ref() else {
                    refuse(id, "ProtocolError", "not initialized");
                    continue;
                };
                match s.reset() {
                    Ok(()) => acknowledge(id),
                    Err(error) => refuse(id, "ResetRefused", &error.to_string()),
                }
            }
            "cancel" => {
                if let Some(s) = session.as_ref() {
                    s.cancel();
                }
                acknowledge(id);
            }
            "close" => {
                if let Some(s) = session.as_ref() {
                    s.close();
                }
                acknowledge(id);
                std::process::exit(0);
            }
            _ => std::process::exit(2), // 未知 op：协议违约。
        }
    }
    std::process::exit(0);
}

fn build_config(
    seed: &RunnerSeed,
    budgets: &RunnerBudgets,
    capabilities: &RunnerCapabilities,
) -> ExperimentConfig {
    let mut bits = Vec::new();
    for (granted, bit) in [
        (capabilities.file_read, Capability::FileRead),
        (capabilities.file_write, Capability::FileWrite),
        (capabilities.network, Capability::Network),
        (capabilities.process_spawn, Capability::ProcessSpawn),
        (capabilities.js_engine, Capability::JsEngine),
    ] {
        if granted {
            bits.push(bit);
        }
    }
    ExperimentConfig {
        capabilities: CapabilitySet::from_bits(bits),
        budgets: ExperimentBudgets {
            steps: budgets.fuel,
            max_duration: budgets.max_duration_ms.map(Duration::from_millis),
            max_output_bytes: budgets.max_output_bytes,
            depth: budgets.depth,
        },
        workspace_quota: budgets.workspace_quota,
        seed_source: seed.source.clone(),
        seed_image: seed.image.clone(),
    }
}

/// core 观察面 → 线格式（RunnerObservation）。值文本已在会话侧有界
/// 截断；输出行有帽；错误类别名是结构化字段。
fn observation_to_wire(
    observation: &zio_core::experiment::ExperimentObservation,
) -> RunnerObservation {
    RunnerObservation {
        value_text: observation.value_text.clone(),
        output: observation.run.output.clone(),
        error_kind: observation.error_kind.clone(),
        error_message: observation
            .run
            .error
            .as_ref()
            .map(|error| error.to_string()),
        revision: observation.revision,
        fuel_spent: observation.run.fuel_spent,
        output_truncated: observation.output_truncated,
        value_truncated: observation.value_truncated,
        events: observation
            .run
            .events
            .iter()
            .map(|event| event.kind.clone())
            .collect(),
    }
}

fn acknowledge(id: u64) {
    respond(id, true, None, None, None);
}

fn refuse(id: u64, kind: &str, message: &str) {
    respond(id, false, Some(kind), Some(message), None);
}

fn respond(
    id: u64,
    ok: bool,
    error_kind: Option<&str>,
    error_message: Option<&str>,
    payload: Option<serde_json::Value>,
) {
    let mut response = serde_json::json!({ "id": id, "ok": ok });
    if ok {
        response["payload"] = payload.unwrap_or(serde_json::Value::Null);
    } else {
        response["error"] = serde_json::json!({
            "kind": error_kind.unwrap_or("ProtocolError"),
            "message": error_message.unwrap_or("refused"),
        });
    }
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    let _ = writeln!(out, "{response}");
    let _ = out.flush();
}

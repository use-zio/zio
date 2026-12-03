//! P6-b 受限实验 runner（ADR-048 决定 5 / 计划 §7.3）：服务端实验执行
//! 经 **zio-proc 子进程**承载——每次实验会话 spawn 一个专用
//! `zio-experiment-runner` 进程，语言代码永远不在宿主进程里求值。
//!
//! 防线分层（合同 runner_contract 钉住）：
//!
//! * **进程组**（`setpgid`）：宿主取消/超时对组 SIGKILL，interpreter
//!   子进程无孤儿；
//! * **rlimits**：CPU（SIGXCPU）、NPROC、NOFILE、CORE 在 exec 前生效；
//!   RLIMIT_AS 是 Linux-only（Darwin 拒绝有限 RLIMIT_AS，zio-proc 文档
//!   同款平台缺口）；
//! * **env_clear**：子进程环境 = 空 + 启动器白名单（本 runner 传空）——
//!   主进程 SSR 环境与 runner 子进程零共享；
//! * **NDJSON 帧协议**：请求/响应帧双方都有字节帽；观察载荷超帽是
//!   结构化 `OutputCap`，不是无界缓冲；
//! * **预算双层**：cooperative fuel/墙钟/输出预算在子进程内的
//!   `ExperimentSession` 上生效；进程寿限（lifetime）与 CPU rlimit 在
//!   内核侧兜底——fuel 无法约束不可抢占 native 时，进程防线兜住。
//!
//! **结构化失败**：子进程崩溃/OOM/超时/协议违约全部映射为带
//! [`ExitClass`] 的 [`RunRecord`]（pid、预算、实际消耗、退出类别、
//! 信号），绝不 panic 冒充正常结果。runner 身份 = 每次实验 run 的
//! 进程 pid + 预算 + 实际消耗 + 退出类别。
//!
//! 会话语义与 core 侧 [`ExperimentSession`] 一致：runner 进程 = 一次
//! 实验会话（步骤共享在同一进程），不同实验在不同进程（隔离由操作
//! 系统边界承载）。宿主取消 = 组 SIGKILL——会话随之死亡是可观察
//! 事实（后续操作类型化 `SessionDead`），不假装会话还活着。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

use zio_proc::{BoundedProcess, BoundedSpawnConfig, ProcError, ProcessRead};

// ── spawn 配置面 ──────────────────────────────────────────────────

/// 进程级防线参数。全部有默认；合同用显式覆盖收紧以快速注入故障。
#[derive(Clone, Debug)]
pub struct RunnerLimits {
    /// NDJSON 帧帽（双向）。
    pub max_frame_bytes: usize,
    /// 进程级累计 stdout 帽（协议通道；观察载荷经此通道出）。
    pub max_output_bytes: Option<usize>,
    /// 保留的 stderr 尾帽。
    pub max_stderr_bytes: usize,
    /// 整个 runner 进程的寿限；monitor 在到期时组杀。
    pub lifetime: Duration,
    /// 单帧写死的截止。
    pub write_timeout: Duration,
    /// RLIMIT_CPU（秒）。
    pub max_cpu_seconds: u64,
    /// RLIMIT_NPROC。
    pub max_processes: u64,
    /// RLIMIT_AS；Linux-only（Darwin 拒绝有限值），`None` 在 macOS
    /// 不是缺口而是平台事实，合同里可见地挂账。
    pub max_address_space: Option<u64>,
    /// 宿主读响应的宽限：步墙钟（若有）之上再加这么多；无步墙钟时
    /// 单独作为读截止。
    pub step_grace: Duration,
}

impl Default for RunnerLimits {
    fn default() -> Self {
        RunnerLimits {
            max_frame_bytes: 1 << 20,
            max_output_bytes: Some(4 << 20),
            max_stderr_bytes: 64 * 1024,
            lifetime: Duration::from_secs(120),
            write_timeout: Duration::from_secs(5),
            max_cpu_seconds: 30,
            max_processes: 32,
            max_address_space: None,
            step_grace: Duration::from_secs(10),
        }
    }
}

/// 会话预算（子进程内 ExperimentSession 的 cooperative 层）。全空 =
/// cooperative 层缺席；进程防线（lifetime/CPU rlimit/帧帽）独立兜底，
/// 这是「不能仅靠 cooperative fuel 约束不可抢占 native」的机制兑现。
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct RunnerBudgets {
    pub fuel: Option<u64>,
    pub max_duration_ms: Option<u64>,
    pub max_output_bytes: Option<usize>,
    pub depth: Option<u64>,
    pub workspace_quota: Option<u64>,
}

impl RunnerBudgets {
    pub fn none() -> Self {
        RunnerBudgets::default()
    }
}

/// 能力申请：启动器授予范围；runner 不自行扩大。
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct RunnerCapabilities {
    pub file_read: bool,
    pub file_write: bool,
    pub network: bool,
    pub process_spawn: bool,
    pub js_engine: bool,
}

impl RunnerCapabilities {
    pub fn none() -> Self {
        RunnerCapabilities::default()
    }
}

/// 初始环境：种子源码或 zioge 镜像（互斥，与 core 一致；镜像路径由
/// 启动器显式选定——受信镜像集合，客户端不能提供任意路径让服务器加载）。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RunnerSeed {
    pub source: Option<String>,
    pub image: Option<PathBuf>,
}

// ── 结果与身份记录 ────────────────────────────────────────────────

/// 一次观察（子进程 ExperimentObservation 的线格式）。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct RunnerObservation {
    pub value_text: Option<String>,
    pub output: Vec<String>,
    pub error_kind: Option<String>,
    pub error_message: Option<String>,
    pub revision: u64,
    pub fuel_spent: u64,
    pub output_truncated: bool,
    pub value_truncated: bool,
    pub events: Vec<String>,
}

/// 退出类别：结构化失败分类（合同逐类钉住），不靠消息文本猜。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitClass {
    /// 语言级成功步骤。
    Completed,
    /// 语言级失败（CapabilityDenied/TimedOut/SymbolNotFound/...）——
    /// observation 携带细节。
    LanguageError,
    /// 宿主取消（组 SIGKILL）或子进程内取消语义。
    Cancelled,
    /// 步墙钟或进程寿限到期。
    TimedOut,
    /// 进程死亡（崩溃/信号/资源耗尽）。
    ProcessDied,
    /// 响应越过帧帽/输出帽——观察载荷有界的进程级兑现。
    OutputCap,
    /// 对端不讲协议（坏帧/半帧/静默退出）。
    ProtocolViolation,
    /// 会话已死（取消/崩溃/关闭之后）：类型化拒绝，不是 panic。
    SessionDead,
}

impl ExitClass {
    /// 结构化类别的线格式名。MCP 层 `exit_class_name` 的同款映射——
    /// 宿主 natives 与 MCP 工具面输出一致，一个消费者可读两边。
    pub fn name(&self) -> &'static str {
        match self {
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
}

/// runner 身份记录：每次实验 run 的进程 pid、预算、实际消耗、退出类别。
#[derive(Clone, Debug)]
pub struct RunRecord {
    pub pid: u32,
    pub request_id: u64,
    pub budgets: RunnerBudgets,
    pub fuel_spent: u64,
    pub exit_class: ExitClass,
    /// 杀死/终止进程的信号（如 SIGKILL=9、SIGXCPU=24）。
    pub signal: Option<i32>,
    pub detail: Option<String>,
}

/// 一次 run 的完整结果：观察载荷（语言级结果才有）+ 身份记录（必有）。
#[derive(Clone, Debug)]
pub struct ExperimentRunOutcome {
    pub observation: Option<RunnerObservation>,
    pub record: RunRecord,
}

/// 宿主侧协议错误（spawn/init/reset/observe 的类型化失败）。
#[derive(Debug)]
pub enum RunnerError {
    Spawn(ProcError),
    Init(String),
    Dead,
    Protocol(String),
}

impl std::fmt::Display for RunnerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RunnerError::Spawn(error) => write!(f, "runner spawn failed: {error:?}"),
            RunnerError::Init(message) => write!(f, "runner init failed: {message}"),
            RunnerError::Dead => write!(f, "runner session is dead"),
            RunnerError::Protocol(message) => write!(f, "runner protocol violation: {message}"),
        }
    }
}

// ── 取消句柄 ──────────────────────────────────────────────────────

/// 线程安全的取消令牌：置位标志 + 对进程组 SIGKILL（不需要碰被
/// Mutex 护住的管道——run 阻塞在读上时照样可达）。
#[derive(Clone, Debug)]
pub struct CancelHandle {
    flag: Arc<AtomicBool>,
    #[cfg(unix)]
    pid: u32,
    #[cfg(not(unix))]
    proc_cancel: zio_proc::CancelToken,
}

impl CancelHandle {
    pub fn cancel(&self) {
        self.flag.store(true, Ordering::SeqCst);
        #[cfg(unix)]
        unsafe {
            libc::kill(-(self.pid as i32), libc::SIGKILL);
        }
        #[cfg(not(unix))]
        self.proc_cancel.cancel();
    }
}

// ── 宿主侧 runner ─────────────────────────────────────────────────

pub struct ExperimentRunner {
    pid: u32,
    budgets: RunnerBudgets,
    limits: RunnerLimits,
    proc: Mutex<Option<BoundedProcess>>,
    #[cfg(not(unix))]
    proc_cancel: zio_proc::CancelToken,
    next_id: AtomicU64,
    cancel_flag: Arc<AtomicBool>,
    dead: AtomicBool,
}

impl std::fmt::Debug for ExperimentRunner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExperimentRunner")
            .field("pid", &self.pid)
            .field("dead", &self.dead.load(Ordering::Relaxed))
            .finish()
    }
}

impl Drop for ExperimentRunner {
    fn drop(&mut self) {
        // 兜底收尸：正常路径是 close()；Drop 只保证不泄漏进程组。
        if let Some(mut proc) = self.proc.lock().take() {
            let _ = proc.kill();
        }
    }
}

impl ExperimentRunner {
    /// Spawn 一次实验会话的受限进程：进程组 + rlimits + env_clear（零
    /// 白名单）+ 帧帽 + 寿限，随后完成 init 握手（装配初始环境）。
    /// `executable` 是 `zio-experiment-runner` 二进制路径——由调用方
    /// （合同测试用 CARGO_BIN_EXE；MCP 用已安装路径）显式给定。
    pub fn spawn(
        executable: &Path,
        seed: &RunnerSeed,
        budgets: &RunnerBudgets,
        capabilities: &RunnerCapabilities,
        limits: RunnerLimits,
        cwd: impl Into<PathBuf>,
    ) -> Result<Self, RunnerError> {
        let config = BoundedSpawnConfig {
            executable: executable.to_path_buf(),
            argv: Vec::new(),
            cwd: cwd.into(),
            // env_clear + 零白名单：主进程环境对子进程不可见（合同
            // `main_process_env_is_invisible_to_runner` 直接钉机制）。
            environment: BTreeMap::new(),
            max_frame_bytes: limits.max_frame_bytes,
            max_output_bytes: limits.max_output_bytes,
            max_stderr_bytes: limits.max_stderr_bytes,
            lifetime: limits.lifetime,
            write_timeout: limits.write_timeout,
            max_address_space: limits.max_address_space,
            max_cpu_seconds: limits.max_cpu_seconds,
            max_processes: limits.max_processes,
            close_inherited_fds: true,
        };
        let mut proc = BoundedProcess::spawn(&config).map_err(RunnerError::Spawn)?;
        let pid = proc.pid();
        #[cfg(not(unix))]
        let proc_cancel = proc.cancel_token();
        let request = json!({
            "id": 1,
            "op": "init",
            "seed": serde_json::to_value(seed).expect("seed serializes"),
            "budgets": serde_json::to_value(budgets).expect("budgets serialize"),
            "capabilities": serde_json::to_value(capabilities).expect("capabilities serialize"),
        });
        proc.write(&request).map_err(RunnerError::Spawn)?;
        match proc.read(limits.step_grace) {
            Ok(ProcessRead::Frame(response)) => {
                if response.get("ok").and_then(Json::as_bool) != Some(true) {
                    let message = response
                        .get("error")
                        .and_then(|error| error.get("message"))
                        .and_then(Json::as_str)
                        .unwrap_or("init refused");
                    return Err(RunnerError::Init(message.to_string()));
                }
            }
            Ok(_) => {
                let _ = proc.kill();
                return Err(RunnerError::Init("runner did not answer init".into()));
            }
            Err(error) => {
                let _ = proc.kill();
                return Err(RunnerError::Spawn(error));
            }
        }
        Ok(ExperimentRunner {
            pid,
            budgets: budgets.clone(),
            limits,
            proc: Mutex::new(Some(proc)),
            #[cfg(not(unix))]
            proc_cancel,
            next_id: AtomicU64::new(2),
            cancel_flag: Arc::new(AtomicBool::new(false)),
            dead: AtomicBool::new(false),
        })
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// 会话是否已死（取消/崩溃/关闭之后）：describe 与 MCP 工具面的
    /// 如实报告用。
    pub fn is_dead(&self) -> bool {
        self.dead.load(Ordering::SeqCst)
    }

    /// 线程安全取消：run 阻塞在读上时，另一线程经此对组 SIGKILL。
    pub fn cancel_handle(&self) -> CancelHandle {
        CancelHandle {
            flag: self.cancel_flag.clone(),
            #[cfg(unix)]
            pid: self.pid,
            #[cfg(not(unix))]
            proc_cancel: self.proc_cancel.clone(),
        }
    }

    /// 便捷形式：当前线程直接取消。
    pub fn cancel(&self) {
        self.cancel_handle().cancel();
    }

    /// 一个实验步骤：写 run 帧、读响应帧。语言级结果（成功或失败）
    /// 都带 observation；进程级故障（超时/取消/崩溃/帽）只有结构化
    /// record——绝不 panic 冒充。
    pub fn run(&self, name: &str, source: &str) -> ExperimentRunOutcome {
        let request_id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let dead_record = |runner: &ExperimentRunner, class, detail: String| ExperimentRunOutcome {
            observation: None,
            record: runner.record(request_id, 0, class, None, Some(detail)),
        };
        if self.dead.load(Ordering::SeqCst) {
            return dead_record(
                self,
                ExitClass::SessionDead,
                "runner session is dead; create a new experiment session".into(),
            );
        }
        let mut guard = self.proc.lock();
        let Some(proc) = guard.as_mut() else {
            return dead_record(
                self,
                ExitClass::SessionDead,
                "runner process is gone".into(),
            );
        };
        let frame = json!({ "id": request_id, "op": "run", "name": name, "source": source });
        if let Err(error) = proc.write(&frame) {
            let outcome = self.outcome_from_proc_error(proc, request_id, error);
            drop(guard);
            self.mark_dead();
            return outcome;
        }
        match proc.read(self.read_timeout()) {
            Ok(ProcessRead::Frame(response)) => self.outcome_from_response(request_id, response),
            Ok(ProcessRead::Timeout) => {
                let exit = proc.kill().ok();
                let signal = exit.as_ref().and_then(|exit| exit.signal);
                drop(guard);
                self.mark_dead();
                ExperimentRunOutcome {
                    observation: None,
                    record: self.record(
                        request_id,
                        0,
                        ExitClass::TimedOut,
                        signal,
                        Some("step read deadline exceeded; process group killed".into()),
                    ),
                }
            }
            Ok(ProcessRead::Eof) => {
                let outcome = self.outcome_from_eof(proc, request_id);
                drop(guard);
                self.mark_dead();
                outcome
            }
            Err(error) => {
                let outcome = self.outcome_from_proc_error(proc, request_id, error);
                drop(guard);
                self.mark_dead();
                outcome
            }
        }
    }

    /// 最近一次观察（子进程缓存的存储面；不重放求值）。
    pub fn observe(&self) -> Result<Option<RunnerObservation>, RunnerError> {
        if self.dead.load(Ordering::SeqCst) {
            return Err(RunnerError::Dead);
        }
        let payload = self.roundtrip("observe", json!({}))?;
        match serde_json::from_value(payload) {
            Ok(observation) => Ok(Some(observation)),
            Err(_) => Ok(None),
        }
    }

    /// 重置：子进程销毁旧会话状态并按初始环境重建。
    pub fn reset(&self) -> Result<(), RunnerError> {
        if self.dead.load(Ordering::SeqCst) {
            return Err(RunnerError::Dead);
        }
        self.roundtrip("reset", json!({}))?;
        Ok(())
    }

    /// 关闭：礼貌帧（best effort）→ 组杀 → 收尸。返回后进程组不复存在。
    pub fn close(&self) {
        let mut guard = self.proc.lock();
        if let Some(mut proc) = guard.take() {
            let _ = proc.write(
                &json!({ "id": self.next_id.fetch_add(1, Ordering::SeqCst), "op": "close" }),
            );
            let _ = proc.kill();
        }
        self.dead.store(true, Ordering::SeqCst);
    }

    /// 协议违约注入（合同故障面）：往 stdin 写一行非 JSON 文本——
    /// runner 入口对违约立即退出(2)，宿主侧随后的 run 结构化记录
    /// 进程死亡。这不是产品面，是故障注入通道，文档声明如此。
    pub fn inject_garbage_line(&self, text: &str) {
        let mut guard = self.proc.lock();
        if let Some(proc) = guard.as_mut() {
            let _ = proc.write_wire(format!("{text}\n").as_bytes());
        }
    }

    // ── 内部 ─────────────────────────────────────────────────────

    fn read_timeout(&self) -> Duration {
        match self.budgets.max_duration_ms {
            Some(ms) => Duration::from_millis(ms) + self.limits.step_grace,
            None => self.limits.step_grace,
        }
    }

    fn mark_dead(&self) {
        self.dead.store(true, Ordering::SeqCst);
    }

    fn record(
        &self,
        request_id: u64,
        fuel_spent: u64,
        exit_class: ExitClass,
        signal: Option<i32>,
        detail: Option<String>,
    ) -> RunRecord {
        RunRecord {
            pid: self.pid,
            request_id,
            budgets: self.budgets.clone(),
            fuel_spent,
            exit_class,
            signal,
            detail,
        }
    }

    fn roundtrip(&self, op: &str, mut extra: Json) -> Result<Json, RunnerError> {
        let request_id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let mut frame = json!({ "id": request_id, "op": op });
        frame["payload"] = std::mem::take(&mut extra);
        let mut guard = self.proc.lock();
        let Some(proc) = guard.as_mut() else {
            return Err(RunnerError::Dead);
        };
        if let Err(error) = proc.write(&frame) {
            drop(guard);
            self.mark_dead();
            return Err(RunnerError::Spawn(error));
        }
        match proc.read(self.read_timeout()) {
            Ok(ProcessRead::Frame(response)) => {
                if response.get("ok").and_then(Json::as_bool) == Some(true) {
                    Ok(response.get("payload").cloned().unwrap_or(Json::Null))
                } else {
                    let kind = response
                        .get("error")
                        .and_then(|error| error.get("kind"))
                        .and_then(Json::as_str)
                        .unwrap_or("ProtocolError");
                    let message = response
                        .get("error")
                        .and_then(|error| error.get("message"))
                        .and_then(Json::as_str)
                        .unwrap_or("refused");
                    Err(RunnerError::Protocol(format!("{kind}: {message}")))
                }
            }
            Ok(_) => {
                let _ = proc.kill();
                drop(guard);
                self.mark_dead();
                Err(RunnerError::Protocol("runner went silent".into()))
            }
            Err(error) => {
                let _ = proc.kill();
                drop(guard);
                self.mark_dead();
                Err(RunnerError::Spawn(error))
            }
        }
    }

    /// 帧响应 → 结果：语言级类别（Completed/LanguageError/Cancelled/
    /// SessionDead）由 observation 的 error_kind 分类；路由错帧是违约。
    fn outcome_from_response(&self, request_id: u64, response: Json) -> ExperimentRunOutcome {
        let response_id = response.get("id").and_then(Json::as_u64).unwrap_or(0);
        if response_id != request_id {
            let record = self.record(
                request_id,
                0,
                ExitClass::ProtocolViolation,
                None,
                Some(format!(
                    "response id {response_id} does not match request {request_id}"
                )),
            );
            return ExperimentRunOutcome {
                observation: None,
                record,
            };
        }
        let payload = response.get("payload").cloned().unwrap_or(Json::Null);
        let observation: Option<RunnerObservation> = serde_json::from_value(payload).ok();
        let (fuel_spent, class) = match &observation {
            Some(observation) => {
                let class = match observation.error_kind.as_deref() {
                    None => ExitClass::Completed,
                    Some("Cancelled") => ExitClass::Cancelled,
                    Some("TimedOut") => ExitClass::TimedOut,
                    Some("SessionClosed") | Some("SessionDead") => ExitClass::SessionDead,
                    Some(_) => ExitClass::LanguageError,
                };
                (observation.fuel_spent, class)
            }
            None => (0, ExitClass::ProtocolViolation),
        };
        let record = self.record(
            request_id,
            fuel_spent,
            class,
            None,
            observation
                .as_ref()
                .and_then(|observation| observation.error_kind.clone()),
        );
        ExperimentRunOutcome {
            observation,
            record,
        }
    }

    /// EOF：对端关流。宿主取消 = 组 SIGKILL → Cancelled；其余非零
    /// 退出 = 进程死亡；干净退出但无响应 = 违约。
    fn outcome_from_eof(&self, proc: &mut BoundedProcess, request_id: u64) -> ExperimentRunOutcome {
        let exit = proc.wait(Duration::from_secs(2)).ok().flatten();
        let signal = exit.as_ref().and_then(|exit| exit.signal);
        let (class, detail) = if self.cancel_flag.load(Ordering::SeqCst) {
            (
                ExitClass::Cancelled,
                "host cancel killed the process group".to_string(),
            )
        } else {
            match exit {
                Some(exit) if !exit.success => (
                    ExitClass::ProcessDied,
                    format!("runner exited with code {:?} signal {signal:?}", exit.code),
                ),
                Some(_) => (
                    ExitClass::ProtocolViolation,
                    "runner exited cleanly without responding".into(),
                ),
                None => (
                    ExitClass::ProcessDied,
                    "runner closed stdout; exit status unknown".into(),
                ),
            }
        };
        ExperimentRunOutcome {
            observation: None,
            record: self.record(request_id, 0, class, signal, Some(detail)),
        }
    }

    /// 传输层错误 → 结构化类别（zio-proc 的 ProcError 全覆盖）。
    fn outcome_from_proc_error(
        &self,
        proc: &mut BoundedProcess,
        request_id: u64,
        error: ProcError,
    ) -> ExperimentRunOutcome {
        // 宿主取消后的进程死亡无论从哪个面浮出（ExitFailure/EOF/Backend/
        // 写超时），都归 Cancelled——组杀就是原因。死亡面本身仍记进 detail。
        let cancelled = self.cancel_flag.load(Ordering::SeqCst);
        let died = |class_default: ExitClass| {
            if cancelled {
                ExitClass::Cancelled
            } else {
                class_default
            }
        };
        // 先取退出状态（若已死）再统一杀组收尸。
        let (class, signal, detail) = match &error {
            ProcError::OutputCapExceeded => (
                ExitClass::OutputCap,
                None,
                "cumulative stdout exceeded the process output cap".to_string(),
            ),
            ProcError::FrameTooLarge | ProcError::OutboundFrameTooLarge => (
                ExitClass::OutputCap,
                None,
                "frame exceeded the protocol byte cap".to_string(),
            ),
            ProcError::LifetimeExceeded => (
                ExitClass::TimedOut,
                None,
                "process lifetime expired (monitor killed the group)".to_string(),
            ),
            ProcError::ExitFailure(exit) => {
                let signal = exit.signal;
                let class = if self.cancel_flag.load(Ordering::SeqCst) {
                    ExitClass::Cancelled
                } else {
                    ExitClass::ProcessDied
                };
                (
                    class,
                    signal,
                    format!(
                        "runner exited with code {:?} signal {signal:?}; stderr tail: {}",
                        exit.code,
                        String::from_utf8_lossy(&exit.stderr)
                            .chars()
                            .take(200)
                            .collect::<String>()
                    ),
                )
            }
            ProcError::StderrCapExceeded => (
                died(ExitClass::ProcessDied),
                None,
                "stderr exceeded its cap; session killed".to_string(),
            ),
            ProcError::InvalidFrame(message) => (
                ExitClass::ProtocolViolation,
                None,
                format!("unparsable frame: {message}"),
            ),
            ProcError::TruncatedFrame => (
                ExitClass::ProtocolViolation,
                None,
                "stream ended mid-frame".to_string(),
            ),
            ProcError::WriteDeadline => (
                died(ExitClass::ProcessDied),
                None,
                "write deadline passed; session killed".to_string(),
            ),
            ProcError::Backend(backend) => (
                died(ExitClass::ProcessDied),
                None,
                format!("transport backend failure: {backend:?}"),
            ),
        };
        let exit = proc.kill().ok();
        let signal = signal.or(exit.as_ref().and_then(|exit| exit.signal));
        ExperimentRunOutcome {
            observation: None,
            record: self.record(request_id, 0, class, signal, Some(detail)),
        }
    }
}

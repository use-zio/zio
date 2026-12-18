//! P6-b 实验会话（ADR-048 决定 5「Agent 边界」，计划 §7.2/§7.3）。
//!
//! 一个 [`ExperimentSession`] 是一次「显式创建、携带初始环境与预算」的
//! 受限实验环境：
//!
//! - **初始环境**：种子源码（创建期在有界求值下回放）或 zioge 镜像
//!   restore（根绑定到会话环境）。两者互斥。
//! - **预算**：步数（fuel）、墙钟截止、输出字节、深度——每个步骤独立
//!   计量；工作区另有字节配额（ADR-046 会话工作区）。取消/截止在
//!   fuel 检查点生效；不可抢占的 native 不靠 cooperative fuel——那是
//!   host 侧受限进程防线的职责（runner_contract 钉住）。
//! - **步骤共享**：同一实验的步骤序列在同一个持久上下文上求值——
//!   绑定、定义、cell 状态、宏跨步骤存续（与 harness Session 的
//!   每 run 新鲜上下文不同；这是「同一实验步骤共享会话」的语义）。
//! - **隔离**：不同会话零共享——各自的工作区文件表、各自的上下文、
//!   各自的观察历史；observe 只见本会话的最近一次观察。
//! - **重置**：销毁旧上下文与工作区，按初始环境重建；修订归零。
//!   失败步骤不推进修订，其部分副作用不回滚——重置是唯一的环境
//!   恢复手段（如实记录，不冒充事务性）。
//! - **关闭**：close 释放上下文与工作区；close 后 run/observe/reset
//!   是带 `experiment-session-closed` 前缀的类型化拒绝。
//!
//! **观察**在 harness `RunResult`（value/output/events/fuel_spent）之上
//! 补充「来源修订」标记（[`ExperimentObservation::revision`]）与有界
//! 截断：输出超限是 `OutputTruncated` 事件 + 布尔标记（沿 harness
//! 语义），值序列化超限是显式 `value_truncated` 标记并把截断写进文本，
//! 绝不静默。值经由 Display 序列化——不透明 secret 句柄的 Display 只出
//! 安全标识（`#<secret {id}>`），观察面不泄露明文。
//!
//! 会话是同线程对象（ADR-014 所有权纪律）：`Value` 与 `EvalContext`
//! 不可跨线程移动。并发取消经 [`ExperimentSession::cancel_token`] 的
//! 原子标志进入 fuel 检查点，与 harness 相同。

use std::cell::{Cell, RefCell};
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

// ADR-076/077: espidf (riscv32imc) has no AtomicU64 in std.
#[cfg(target_os = "espidf")]
use portable_atomic::AtomicU64;
#[cfg(not(target_os = "espidf"))]
use std::sync::atomic::AtomicU64;
use std::time::{Duration, Instant};

use parking_lot::RwLock;

use crate::context::EvalContext;
use crate::error::EvalError;
use crate::harness::{
    BudgetedIoHost, Capability, CapabilityEnforcingIoHost, CapabilitySet, DEFAULT_RUN_DEPTH,
    ObserverEvent, RunId, RunResult, SessionId,
};
use crate::io::{BufferIoHost, IoHost};
use crate::value::Value;

// ── 配置 ──────────────────────────────────────────────────────────

/// 实验会话的预算面（计划 §7.3：显式指定预算）。`None` = 该项不设限；
/// 深度的 `None` 落到 harness 默认 [`DEFAULT_RUN_DEPTH`]。启动器应当
/// 全部显式给出——受限进程防线（runner）对未给出的项另有服务端下限。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExperimentBudgets {
    /// 每个步骤的 fuel 上限（求值节点数）。`None` = 不设限（计数照记）。
    pub steps: Option<u64>,
    /// 每个步骤的墙钟截止。`None` = 不设限。
    pub max_duration: Option<Duration>,
    /// 观察面字节预算：单步输出捕获与值序列化共用。超限是显式截断
    /// 标记，不是失败。`None` = 不设限。
    pub max_output_bytes: Option<usize>,
    /// 嵌套求值深度上限。`None` = [`DEFAULT_RUN_DEPTH`]。
    pub depth: Option<u64>,
}

/// 实验会话配置。能力由启动器授予且会话期内不可变（沿 harness 纪律）；
/// 本层不自行授予任何位。
#[derive(Clone, Debug, Default)]
pub struct ExperimentConfig {
    pub capabilities: crate::harness::CapabilitySet,
    pub budgets: ExperimentBudgets,
    /// 会话工作区总字节配额（ADR-046 会话工作区）。`None` = 不设限。
    pub workspace_quota: Option<u64>,
    /// 初始环境：种子源码（创建/重置期在有界求值下回放）。
    pub seed_source: Option<String>,
    /// 初始环境：zioge 镜像（restore 根到会话环境，不执行入口）。
    pub seed_image: Option<PathBuf>,
}

impl ExperimentConfig {
    fn validate(&self) -> Result<(), EvalError> {
        if self.seed_source.is_some() && self.seed_image.is_some() {
            return Err(EvalError::invalid_form(
                "experiment config: seed_source and seed_image are mutually exclusive; \
                 pick one initial environment",
            ));
        }
        Ok(())
    }
}

// ── 观察与描述 ────────────────────────────────────────────────────

/// 一次实验观察：harness `RunResult` 之上补充「来源修订」与有界截断
/// 标记（计划 §7.3：结果包含真实值、输出、错误、来源修订与资源消耗）。
#[derive(Debug)]
pub struct ExperimentObservation {
    /// harness 信封：value/error/output/events/fuel_spent/run_id。
    pub run: RunResult,
    /// 来源修订：观察所处的实验环境版本。初始环境是 0；每个成功步骤
    /// 推进一版；失败步骤不推进（部分副作用不回滚）。
    pub revision: u64,
    /// 值的有界序列化（Display）。失败步骤为 `None`。
    pub value_text: Option<String>,
    /// 值序列化被截断。截断同时写进 `value_text` 本身——不静默。
    pub value_truncated: bool,
    /// 输出捕获被截断（与 `run.events` 的 `OutputTruncated` 事件同时
    /// 成立）。保留的字节不超过预算。
    pub output_truncated: bool,
    /// 失败步骤的 `EvalError` 类别名（CapabilityDenied/Cancelled/
    /// TimedOut/SymbolNotFound/...）；成功步骤为 `None`。
    pub error_kind: Option<String>,
}

/// 会话的自描述面（experiment_describe 消费；查询无副作用）。
#[derive(Clone, Debug)]
pub struct ExperimentDescription {
    pub id: SessionId,
    /// 当前来源修订。
    pub revision: u64,
    /// 已执行的步骤数（含失败；重置归零）。
    pub steps_executed: u64,
    pub closed: bool,
    /// 授予的能力名（harness `CapabilitySet` 的字面展开）。
    pub capabilities: Vec<&'static str>,
    /// 预算面（如实携带；None 表示该项不设限）。
    pub budgets: ExperimentBudgets,
    /// 初始环境来源：`seed-source` 或 `seed-image`。
    pub initial_environment: &'static str,
    /// 初始环境装配期（种子回放）捕获的输出。装配是环境动作，不是
    /// 观察；这里如实可见，但不算观察历史。
    pub setup_output: Vec<String>,
}

// ── 会话 ──────────────────────────────────────────────────────────

/// 每步骤可替换的 IoHost 中间层：外层能力门固定，内层每步换一枚新鲜
/// 的 [`BudgetedIoHost`]（新鲜捕获、新鲜字节计数），使每个观察的输出
/// 预算独立、截断标记不跨步粘连。全部方法委托给当前内层。
struct StepIoHost {
    inner: RwLock<Arc<dyn IoHost>>,
}

impl StepIoHost {
    fn new() -> Arc<Self> {
        Arc::new(StepIoHost {
            inner: RwLock::new(Arc::new(BufferIoHost::new())),
        })
    }
    fn swap(&self, inner: Arc<dyn IoHost>) {
        *self.inner.write() = inner;
    }
}

impl IoHost for StepIoHost {
    fn print(&self, msg: &str) -> Result<(), EvalError> {
        self.inner.read().print(msg)
    }
    fn println(&self, msg: &str) -> Result<(), EvalError> {
        self.inner.read().println(msg)
    }
    fn read_line(&self) -> Result<String, EvalError> {
        self.inner.read().read_line()
    }
    fn current_dir(&self) -> Result<String, EvalError> {
        self.inner.read().current_dir()
    }
    fn read_file(&self, path: &str) -> Result<String, EvalError> {
        self.inner.read().read_file(path)
    }
    fn write_file(&self, path: &str, data: &str) -> Result<(), EvalError> {
        self.inner.read().write_file(path, data)
    }
    fn file_exists(&self, path: &str) -> Result<bool, EvalError> {
        self.inner.read().file_exists(path)
    }
    fn canonicalize_path(&self, path: &str) -> Result<String, EvalError> {
        self.inner.read().canonicalize_path(path)
    }
    fn is_directory(&self, path: &str) -> Result<bool, EvalError> {
        self.inner.read().is_directory(path)
    }
    fn read_file_bytes(&self, path: &str) -> Result<Vec<u8>, EvalError> {
        self.inner.read().read_file_bytes(path)
    }
    fn write_file_bytes(&self, path: &str, data: &[u8]) -> Result<(), EvalError> {
        self.inner.read().write_file_bytes(path, data)
    }
    fn read_resource(&self, name: &str) -> Result<Vec<u8>, EvalError> {
        self.inner.read().read_resource(name)
    }
    fn list_resources(&self) -> Result<Vec<String>, EvalError> {
        self.inner.read().list_resources()
    }
}

/// 会话的存活状态。close 即从这里取走并丢弃——上下文（含全部绑定、
/// 宏、调度器状态）与工作区文件表一起释放。
struct ExperimentLive {
    ctx: EvalContext,
    swappable: Arc<StepIoHost>,
    /// 工作区文件表（BufferIoHost 克隆共享同一张表；只作为表的持有者）。
    substrate: BufferIoHost,
    /// 初始环境装配期捕获的输出。
    setup_output: Vec<String>,
}

pub struct ExperimentSession {
    id: SessionId,
    config: ExperimentConfig,
    cancel_flag: Arc<AtomicBool>,
    state: RefCell<Option<ExperimentLive>>,
    last: RefCell<Option<Arc<ExperimentObservation>>>,
    revision: Cell<u64>,
    steps_executed: Cell<u64>,
}

impl std::fmt::Debug for ExperimentSession {
    /// 排障面：会话身份与计数，不触碰活的上下文。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExperimentSession")
            .field("id", &self.id.0)
            .field("revision", &self.revision.get())
            .field("steps_executed", &self.steps_executed.get())
            .field("closed", &self.is_closed())
            .finish()
    }
}

static NEXT_EXPERIMENT: AtomicU64 = AtomicU64::new(1);

impl ExperimentSession {
    /// 显式创建一个实验会话（ADR-048：实验会话显式创建并携带镜像/
    /// profile、预算与能力申请；本层的能力来自启动器给的
    /// `config.capabilities`，不由会话自行扩大）。初始环境在此装配：
    /// 种子源码在有界求值下回放，或 zioge 镜像 restore 根绑定。
    /// 装配失败（语法错误、镜像损坏、配额）是类型化创建失败。
    pub fn create(config: ExperimentConfig) -> Result<Self, EvalError> {
        config.validate()?;
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let live = build_live(&config, &cancel_flag)?;
        Ok(ExperimentSession {
            id: SessionId(NEXT_EXPERIMENT.fetch_add(1, Ordering::Relaxed)),
            config,
            cancel_flag,
            state: RefCell::new(Some(live)),
            last: RefCell::new(None),
            revision: Cell::new(0),
            steps_executed: Cell::new(0),
        })
    }

    pub fn id(&self) -> SessionId {
        self.id
    }

    /// 并发取消的原子标志：另一线程置位后，正在运行的步骤在下一个
    /// fuel 检查点停下，类型化为 `Cancelled`（contract §9 语义）。
    pub fn cancel_token(&self) -> Arc<AtomicBool> {
        self.cancel_flag.clone()
    }

    /// 请求取消正在运行（或下一个尚未开始的）步骤。
    pub fn cancel(&self) {
        self.cancel_flag.store(true, Ordering::SeqCst);
    }

    pub fn is_closed(&self) -> bool {
        self.state.borrow().is_none()
    }

    pub fn revision(&self) -> u64 {
        self.revision.get()
    }

    /// 查询无副作用：返回会话的自描述面。关闭后的会话仍可描述
    /// （如实报告 closed），这是排障面，不是执行面。
    pub fn describe(&self) -> ExperimentDescription {
        let capabilities = capability_names(&self.config.capabilities);
        let initial_environment = if self.config.seed_image.is_some() {
            "seed-image"
        } else {
            "seed-source"
        };
        match self.state.borrow().as_ref() {
            Some(live) => ExperimentDescription {
                id: self.id,
                revision: self.revision.get(),
                steps_executed: self.steps_executed.get(),
                closed: false,
                capabilities,
                budgets: self.config.budgets.clone(),
                initial_environment,
                setup_output: live.setup_output.clone(),
            },
            None => ExperimentDescription {
                id: self.id,
                revision: self.revision.get(),
                steps_executed: self.steps_executed.get(),
                closed: true,
                capabilities,
                budgets: self.config.budgets.clone(),
                initial_environment,
                setup_output: Vec::new(),
            },
        }
    }

    /// 在同一会话上执行一个实验步骤：源码在持久上下文上求值，绑定与
    /// 定义跨步骤存续。返回本次观察（也是随后 `observe` 的对象）。
    ///
    /// 预算按步骤计量：fuel 计数每步清零重置、墙钟每步重新起算、输出
    /// 捕获每步新鲜。取消/截止在 fuel 检查点生效（VM 块边界，延迟有界）；
    /// 步骤边界处的优先级与 harness 相同：取消 > 墙钟 > 程序结果。
    ///
    /// 关闭后的会话是带 `experiment-session-closed:` 前缀的类型化拒绝。
    pub fn run(&self, name: &str, source: &str) -> ExperimentObservation {
        let run_id = RunId::new();
        let mut state = self.state.borrow_mut();
        let live = match state.as_mut() {
            Some(live) => live,
            None => return closed_rejection(run_id, "run"),
        };
        // 边界消费一次待决取消：尚未开始的步骤干净地取消（contract §9）。
        if self.cancel_flag.swap(false, Ordering::SeqCst) {
            return self.record(ExperimentObservation {
                run: RunResult {
                    value: None,
                    error: Some(EvalError::cancelled(0)),
                    output: Vec::new(),
                    events: Vec::new(),
                    fuel_spent: 0,
                    run_id,
                    paused: None,
                    capabilities: self.config.capabilities.clone(),
                },
                revision: self.revision.get(),
                value_text: None,
                value_truncated: false,
                output_truncated: false,
                error_kind: Some("Cancelled".into()),
            });
        }

        // 新鲜的预算层：独立捕获、独立字节计数。能力门在外层固定。
        let probe = BudgetedIoHost::new(
            Arc::new(live.substrate.clone()) as Arc<dyn IoHost>,
            self.config.budgets.max_output_bytes,
        );
        live.swappable.swap(Arc::new(probe.clone()));

        // 每步重置预算：fuel 计数清零（ceiling 0 = 不设限，计数照记）、
        // 深度上限、墙钟截止。取消令牌在上下文创建时已武装。
        live.ctx
            .set_step_ceiling(self.config.budgets.steps.unwrap_or(0));
        live.ctx
            .set_depth_ceiling(self.config.budgets.depth.unwrap_or(DEFAULT_RUN_DEPTH));
        if let Some(limit) = self.config.budgets.max_duration {
            live.ctx.observation.set_deadline(limit);
        }

        let start = Instant::now();
        let result = crate::bytecode::run_source(&live.ctx, name, source);
        let fuel_spent = live.ctx.steps_spent();
        let elapsed = start.elapsed();

        // 结果优先级（沿 harness）：取消 > 墙钟 > 程序结果。
        let result = if self.cancel_flag.swap(false, Ordering::SeqCst) {
            Err(EvalError::cancelled(fuel_spent))
        } else if matches!(
            self.config.budgets.max_duration,
            Some(limit) if elapsed > limit
        ) {
            Err(EvalError::timed_out(elapsed, fuel_spent))
        } else {
            result
        };

        let output = probe.into_output_lines();
        let output_truncated = probe.truncated();
        let mut events = Vec::new();
        if output_truncated {
            events.push(ObserverEvent {
                kind: "OutputTruncated".into(),
                span: None,
            });
        }

        self.steps_executed.set(self.steps_executed.get() + 1);
        let (value, error) = match result {
            Ok(value) => {
                self.revision.set(self.revision.get() + 1);
                (Some(value), None)
            }
            Err(error) => (None, Some(error)),
        };
        let (value_text, value_truncated) = match &value {
            Some(value) => bounded_value_text(value, self.config.budgets.max_output_bytes),
            None => (None, false),
        };
        let error_kind = error
            .as_ref()
            .map(|error| error_kind_name(error).to_string());
        let observation = ExperimentObservation {
            run: RunResult {
                value,
                error,
                output,
                events,
                fuel_spent,
                run_id,
                paused: None,
                capabilities: self.config.capabilities.clone(),
            },
            revision: self.revision.get(),
            value_text,
            value_truncated,
            output_truncated,
            error_kind,
        };
        self.record(observation)
    }

    /// 最近一次观察，不重放任何求值（查询无副作用；重复请求不重放
    /// 副作用）。尚无观察是类型化拒绝。
    pub fn observe(&self) -> Result<Arc<ExperimentObservation>, EvalError> {
        if self.is_closed() {
            return Err(EvalError::custom(format!(
                "experiment-session-closed: session {} is closed; observe is refused",
                self.id.0
            )));
        }
        match self.last.borrow().clone() {
            Some(observation) => Ok(observation),
            None => Err(EvalError::custom(format!(
                "experiment-no-observation: session {} has no observation yet; \
                 run a step first",
                self.id.0
            ))),
        }
    }

    /// 重置：销毁旧上下文与工作区（全部绑定、宏、cell、文件一并丢弃），
    /// 按初始环境重建，修订与步骤计数归零，观察历史清空，待决取消
    /// 消费。这是唯一的环境恢复手段——失败步骤的部分副作用不回滚。
    pub fn reset(&self) -> Result<(), EvalError> {
        let mut state = self.state.borrow_mut();
        if state.is_none() {
            return Err(EvalError::custom(format!(
                "experiment-session-closed: session {} is closed; reset is refused",
                self.id.0
            )));
        }
        let live = build_live(&self.config, &self.cancel_flag)?;
        *state = Some(live);
        self.revision.set(0);
        self.steps_executed.set(0);
        *self.last.borrow_mut() = None;
        self.cancel_flag.store(false, Ordering::SeqCst);
        Ok(())
    }

    /// 关闭：释放上下文与工作区。close 后 run/observe/reset 是类型化
    /// 拒绝；describe 仍如实报告关闭状态。
    pub fn close(&self) {
        *self.state.borrow_mut() = None;
        *self.last.borrow_mut() = None;
    }

    /// 存储为本会话的最近观察（observe 的对象）；原观察原样返回。
    fn record(&self, observation: ExperimentObservation) -> ExperimentObservation {
        let stored = Arc::new(ExperimentObservation {
            run: RunResult {
                value: observation.run.value.clone(),
                error: observation.run.error.clone(),
                output: observation.run.output.clone(),
                events: observation.run.events.clone(),
                fuel_spent: observation.run.fuel_spent,
                run_id: observation.run.run_id,
                paused: None,
                capabilities: observation.run.capabilities.clone(),
            },
            revision: observation.revision,
            value_text: observation.value_text.clone(),
            value_truncated: observation.value_truncated,
            output_truncated: observation.output_truncated,
            error_kind: observation.error_kind.clone(),
        });
        *self.last.borrow_mut() = Some(stored);
        observation
    }
}

fn closed_rejection(run_id: RunId, op: &str) -> ExperimentObservation {
    ExperimentObservation {
        run: RunResult {
            value: None,
            error: Some(EvalError::custom(format!(
                "experiment-session-closed: {op} is refused on a closed session"
            ))),
            output: Vec::new(),
            events: Vec::new(),
            fuel_spent: 0,
            run_id,
            paused: None,
            capabilities: CapabilitySet::empty(),
        },
        revision: 0,
        value_text: None,
        value_truncated: false,
        output_truncated: false,
        error_kind: Some("SessionClosed".into()),
    }
}

// ── 初始环境装配 ──────────────────────────────────────────────────

/// 构建一份活的会话状态：工作区、能力门、持久上下文、初始环境回放。
/// 创建与重置共用同一条装配路径，保证「重置恢复该初始状态」与创建
/// 走的是同一份定义（计划 §7.3）。
fn build_live(
    config: &ExperimentConfig,
    cancel_flag: &Arc<AtomicBool>,
) -> Result<ExperimentLive, EvalError> {
    let substrate = match config.workspace_quota {
        Some(quota) => BufferIoHost::with_quota(quota),
        None => BufferIoHost::new(),
    };
    let swappable = StepIoHost::new();
    let gate = Arc::new(CapabilityEnforcingIoHost::new(
        swappable.clone() as Arc<dyn IoHost>,
        config.capabilities.clone(),
    ));
    let mut ctx = crate::bootstrap::language_context_with_io(
        crate::bootstrap::ModuleRoots::empty(),
        gate as Arc<dyn IoHost>,
    )?;
    // 装配期与步骤期同一套预算机制：种子源码是启动器/主体提供的代码，
    // 装配不是免预算的特权路径。
    arm_budgets(&mut ctx, &config.budgets, cancel_flag);
    let probe = BudgetedIoHost::new(
        Arc::new(substrate.clone()) as Arc<dyn IoHost>,
        config.budgets.max_output_bytes,
    );
    swappable.swap(Arc::new(probe.clone()));

    let mut setup_output = Vec::new();
    if let Some(source) = &config.seed_source {
        let result = crate::bytecode::run_source(&ctx, "experiment-seed", source);
        setup_output = probe.into_output_lines();
        result?;
    }
    if let Some(path) = &config.seed_image {
        #[cfg(feature = "json")]
        {
            let bytes = std::fs::read(path).map_err(|error| {
                EvalError::io_failure(format!(
                    "experiment seed image: cannot read {}: {error}",
                    path.display()
                ))
            })?;
            let product = crate::image::zioge::open_zioge(
                bytes,
                &crate::image::ImageLimits::default(),
                "experiment seed image",
            )?;
            let roots = crate::image::restore::restore_image(
                &ctx,
                &product.graph,
                &crate::image::ImageLimits::default(),
            )
            .map_err(|error| EvalError::load_error(error.to_string()))?;
            // 根按名绑定（root_names 缺失时 root-{i}，与 image run 同约定）；
            // restore 只装配环境，不执行入口——实验的第一步才是实验。
            for (index, value) in roots.iter().enumerate() {
                let name = product
                    .graph
                    .root_names
                    .get(index)
                    .cloned()
                    .unwrap_or_else(|| format!("root-{index}"));
                ctx.env.set(name, value.clone());
            }
            setup_output = probe.into_output_lines();
        }
        #[cfg(not(feature = "json"))]
        {
            let _ = path;
            return Err(EvalError::custom(
                "experiment seed image requires zio-core 'json' and 'archive' features",
            ));
        }
    }
    Ok(ExperimentLive {
        ctx,
        swappable,
        substrate,
        setup_output,
    })
}

fn arm_budgets(ctx: &mut EvalContext, budgets: &ExperimentBudgets, cancel_flag: &Arc<AtomicBool>) {
    ctx.set_step_ceiling(budgets.steps.unwrap_or(0));
    ctx.set_depth_ceiling(budgets.depth.unwrap_or(DEFAULT_RUN_DEPTH));
    ctx.observation.set_cancel_token(cancel_flag.clone());
    if let Some(limit) = budgets.max_duration {
        ctx.observation.set_deadline(limit);
    }
}

// ── 有界值序列化与错误分类 ────────────────────────────────────────

/// 有界 `fmt::Write` 适配器：超出预算即截断并置位标记，UTF-8 边界安全。
struct BoundedWriter {
    buf: String,
    cap: usize,
    truncated: bool,
}

impl std::fmt::Write for BoundedWriter {
    fn write_str(&mut self, piece: &str) -> std::fmt::Result {
        if self.buf.len() >= self.cap {
            if !piece.is_empty() {
                self.truncated = true;
            }
            return Ok(());
        }
        let remaining = self.cap - self.buf.len();
        if piece.len() <= remaining {
            self.buf.push_str(piece);
        } else {
            let mut cut = remaining;
            while !piece.is_char_boundary(cut) {
                cut -= 1;
            }
            self.buf.push_str(&piece[..cut]);
            self.truncated = true;
        }
        Ok(())
    }
}

/// 值的有界序列化：预算内原样 Display，超限截断并把截断写进文本本身
/// （超限截断标记，非静默）。不透明 secret 句柄的 Display 只出安全
/// 标识，观察面不泄露明文。
fn bounded_value_text(value: &Value, cap: Option<usize>) -> (Option<String>, bool) {
    let Some(cap) = cap else {
        return (Some(value.to_string()), false);
    };
    let mut writer = BoundedWriter {
        buf: String::new(),
        cap,
        truncated: false,
    };
    let _ = write!(writer, "{value}");
    if writer.truncated {
        writer
            .buf
            .push_str(&format!("…[value truncated at {cap} bytes]"));
    }
    (Some(writer.buf), writer.truncated)
}

/// `EvalError` 的类别名：观察面与 runner 协议用它区分失败类别，
/// 不靠消息文本猜。
fn error_kind_name(error: &EvalError) -> &'static str {
    match error {
        EvalError::SymbolNotFound(..) | EvalError::UndefinedFunction(..) => "SymbolNotFound",
        EvalError::FunctionHint(..) => "SymbolNotFound",
        EvalError::HeadValueHint(..) => "SymbolNotFound",
        EvalError::SpecialFormHint(..) => "SymbolNotFound",
        EvalError::UnhandledEffect(..) => "UnhandledEffect",
        EvalError::ParkEffect(_) => "Park",
        EvalError::NotAFunction { .. } | EvalError::TypeError { .. } => "TypeError",
        EvalError::WrongArgCount { .. }
        | EvalError::WrongArgCountMin { .. }
        | EvalError::WrongArgCountRange { .. }
        | EvalError::MissingRequiredArg { .. } => "WrongArgCount",
        EvalError::IndexOutOfBounds { .. } => "IndexOutOfBounds",
        EvalError::DivisionByZero { .. } => "DivisionByZero",
        EvalError::InvalidForm(..) => "InvalidForm",
        EvalError::MacroError(..) => "MacroError",
        EvalError::RecurNotTail { .. } => "RecurNotTail",
        EvalError::CapabilityDenied { .. } => "CapabilityDenied",
        EvalError::ContinuationBarrier { .. } => "ContinuationBarrier",
        EvalError::Cancelled { .. } => "Cancelled",
        EvalError::TimedOut { .. } => "TimedOut",
        EvalError::LoadError(..) => "LoadError",
        EvalError::ReadOnlyPath { .. } => "ReadOnlyPath",
        EvalError::QuotaExceeded { .. } => "QuotaExceeded",
        EvalError::EncodingError { .. } => "EncodingError",
        EvalError::Cffi { .. } => "Cffi",
        _ => "Eval",
    }
}

/// 授予能力的字面名（描述面用；与 harness 的门名一致）。
fn capability_names(set: &CapabilitySet) -> Vec<&'static str> {
    Capability::ALL
        .into_iter()
        .filter(|bit| set.contains(*bit))
        .map(Capability::name)
        .collect()
}

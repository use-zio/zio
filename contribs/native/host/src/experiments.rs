//! P7-a 宿主侧实验 natives（ADR-048 决定 5 / 计划 §7.3）：把 P6-b 受限
//! 实验 runner 桥接为 Zio 可调用的 `host/experiment-*` 面，供 SSR 服务
//! 器应用使用。
//!
//! **硬边界：用户代码只在 runner 子进程求值，宿主/SSR 进程不求值。**
//! [`ExperimentRunner::spawn`] 经 zio-proc 承载受限进程（进程组 +
//! rlimits + env_clear + NDJSON 帧帽 + 寿限），natives 只搬运受限数据
//! （spec/outcome 走 JSON 线格式）与不透明句柄——本模块没有任何一条
//! 路径在宿主进程里求值用户源码。
//!
//! 形状纪律：JSON 字段名与 MCP 层（langs/mcp experiment_* 工具，
//! `experiment_outcome_payload`/`parse_experiment_budgets`）保持一致——
//! `seed_source`/`seed_image`/`budgets`/`capabilities`/`exit_class`，
//! 预算键 `fuel`/`max_duration_ms`/`max_output_bytes`/`depth`/
//! `workspace_quota`，能力键 `FileRead`/`FileWrite`/`Network`/
//! `ProcessSpawn`/`JsEngine`。一个消费者可读两侧；runner 二进制定位
//! 与 MCP 同一条次序（`ZIO_EXPERIMENT_RUNNER` 优先，其次二进制旁），
//! 定位失败是类型化错误——绝不静默回退到宿主进程内求值。
//!
//! 句柄面（沿仓库两个先例的组合）：
//!
//! * **不透明**（process handle 先例）：语言代码拿到的是一个
//!   `#<experiment {id}>` 对象，没有任何可调用的内部结构；每个操作
//!   经 `host/experiment-*` natives 显式发起。
//! * **不可序列化**（secret 句柄先例）：handle 是宿主侧
//!   [`ZosObject`] 变体，P1 冻结的镜像编码器对未知 ZOS 对象类型带
//!   对象路径类型化拒绝——handle 试图进 image save 即被拒绝；JSON 化
//!   同样拒绝。
//! * **注册表**（MCP 先例）：install 期创建 handle → runner 的
//!   parking_lot Mutex Map。close 从表移除并组杀+收尸；此后任何操作
//!   对该 handle 是类型化 `SessionDead` 拒绝。runner 进程孤儿防线：
//!   显式 close 组杀收尸，runner 自身的 lifetime monitor 与 stdin EOF
//!   退出兜底（P6-b 合同已钉）。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use parking_lot::Mutex;
use serde_json::Value as Json;

use zio_core::bootstrap::base_env;
use zio_core::context::EvalContext;
use zio_core::error::EvalError;
use zio_core::gc::Gc;
use zio_core::value::{NativeFn, ObjectCell, Value};
use zio_core::zos::object::{Class, ObjectFlags, ObjectHeader, ZosObject};

use crate::runner::{
    ExperimentRunner, RunRecord, RunnerBudgets, RunnerCapabilities, RunnerError, RunnerLimits,
    RunnerObservation, RunnerSeed,
};
use crate::{HostPolicy, values};

const EXPERIMENT_HANDLE_KIND: &str = "host/experiment-handle";

// ── 错误词汇（沿宿主面既有家族：capability-denied / invalid-input /
//    resource-closed / backend-failed） ─────────────────────────────

fn invalid(message: impl AsRef<str>) -> EvalError {
    EvalError::custom(format!("invalid-input: {}", message.as_ref()))
}

fn capability(message: impl AsRef<str>) -> EvalError {
    EvalError::custom(format!("capability-denied: {}", message.as_ref()))
}

/// close 之后（或跨上下文）的 handle 操作：类型化 SessionDead 语义，
/// 不假装会话还活着。
fn session_dead(id: u64) -> EvalError {
    EvalError::custom(format!(
        "resource-closed: experiment session {id} is closed (SessionDead)"
    ))
}

/// runner 协议面错误 → 类型化拒绝。Dead 是会话死亡（取消/崩溃/关闭
/// 之后）；其余是宿主↔runner 协议失败。错误消息只含协议面信息——
/// 种子源码与观察载荷不进错误路径。
fn runner_error(op: &str, error: RunnerError) -> EvalError {
    match error {
        RunnerError::Dead => EvalError::custom(
            "resource-closed: experiment session is dead (SessionDead)".to_string(),
        ),
        other => EvalError::custom(format!("backend-failed: experiment {op} failed: {other}")),
    }
}

// ── 注册表 ───────────────────────────────────────────────────────

/// handle → runner 的注册表（MCP 层 experiments Map 的宿主侧同款）。
/// parking_lot Mutex 而非 RefCell：cancel/observe 可能从另一线程到达。
pub struct ExperimentRegistry {
    next_id: AtomicU64,
    entries: Mutex<HashMap<u64, Arc<ExperimentRunner>>>,
}

impl ExperimentRegistry {
    fn new() -> Self {
        ExperimentRegistry {
            next_id: AtomicU64::new(0),
            entries: Mutex::new(HashMap::new()),
        }
    }

    /// 收编一个 spawn 好的 runner：分配会话 id 并入表。返回 id 与共享
    /// 引用——引用同时进 handle 对象。
    fn insert(&self, runner: ExperimentRunner) -> (u64, Arc<ExperimentRunner>) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let runner = Arc::new(runner);
        self.entries.lock().insert(id, Arc::clone(&runner));
        (id, runner)
    }

    /// 按会话 id 取 runner 共享引用。取不到 = close 过（或从未属于
    /// 本上下文）——类型化 SessionDead。
    pub fn get(&self, id: u64) -> Option<Arc<ExperimentRunner>> {
        self.entries.lock().get(&id).cloned()
    }

    /// close：移出注册表并组杀+收尸。返回后该 id 的任何操作都是
    /// SessionDead 拒绝。
    fn remove(&self, id: u64) -> Option<Arc<ExperimentRunner>> {
        self.entries.lock().remove(&id)
    }
}

// ── 不透明句柄 ───────────────────────────────────────────────────

static NEXT_EXPERIMENT_IDENTITY: AtomicU64 = AtomicU64::new(1);

/// 不透明实验会话句柄（secret 句柄先例的宿主侧 ZosObject）：Display/
/// Debug 只出安全标识 `#<experiment {id}>`；pid 与 runner 引用是宿主
/// 侧 API（语言代码不可触达，消费方显式取用）。类不注册进任何
/// class registry——镜像编码器视其为未知 ZOS 对象类型化拒绝。
pub struct ExperimentHandle {
    header: ObjectHeader,
    /// 会话 id（注册表键）。
    id: u64,
    /// runner 子进程 pid：宿主进程不求值用户代码的可观察身份。
    pid: u32,
    registry: Arc<ExperimentRegistry>,
}

impl ExperimentHandle {
    fn new(id: u64, runner: &ExperimentRunner, registry: Arc<ExperimentRegistry>) -> Self {
        let class_name = format!("experiment {id}");
        let class = Gc::new(Class {
            shared: Default::default(),
            version: None,
            name: class_name.clone(),
            superclasses: Vec::new(),
            slots: Vec::new(),
            cpl: vec![class_name],
            metaclass: Default::default(),
            sealed: false,

            doc: Default::default(),
        });
        ExperimentHandle {
            header: ObjectHeader {
                class,
                flags: ObjectFlags::NONE,
                identity: Some(NEXT_EXPERIMENT_IDENTITY.fetch_add(1, Ordering::Relaxed)),
                persistent_id: None,
            },
            id,
            pid: runner.pid(),
            registry,
        }
    }

    /// 会话 id（注册表键）。
    pub fn id(&self) -> u64 {
        self.id
    }

    /// runner 子进程 pid。
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// runner 共享引用（经注册表）。close 之后是 None——与 natives 的
    /// SessionDead 拒绝同一事实源。
    pub fn runner(&self) -> Option<Arc<ExperimentRunner>> {
        self.registry.get(self.id)
    }

    /// 从一个 Value 里取回句柄。不是句柄的值返回 None。
    pub fn from_value(value: &Value) -> Option<&ExperimentHandle> {
        match value {
            Value::Object(cell) => cell.inner().as_any().downcast_ref::<ExperimentHandle>(),
            _ => None,
        }
    }
}

impl std::fmt::Debug for ExperimentHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "#<experiment {}>", self.id)
    }
}

impl ZosObject for ExperimentHandle {
    fn header(&self) -> &ObjectHeader {
        &self.header
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn clone_box(&self) -> Box<dyn ZosObject> {
        Box::new(ExperimentHandle {
            header: ObjectHeader {
                class: self.header.class.clone(),
                flags: self.header.flags,
                identity: self.header.identity,
                persistent_id: self.header.persistent_id,
            },
            id: self.id,
            pid: self.pid,
            registry: Arc::clone(&self.registry),
        })
    }

    fn trace(&self, _visit: &mut dyn FnMut(usize)) {
        // The class edge is traced by `ObjectCell` once for every heap
        // object; the registry and the runner live outside the handle.
    }
}

// ── runner 二进制定位（与 MCP 层 runner_binary_path 同款） ────────

/// `ZIO_EXPERIMENT_RUNNER` 优先（launcher 显式指定），其次本二进制旁
/// 的已安装 runner。缺席是类型化错误——绝不静默回退到宿主进程内求值
/// （语言代码不在宿主进程求值是硬边界）。该变量是 launcher 侧配置，
/// 与 MCP 层同一读取次序；其值（路径）不进入任何用户可见结果。
fn runner_binary_path() -> Result<PathBuf, EvalError> {
    if let Ok(path) = std::env::var("ZIO_EXPERIMENT_RUNNER") {
        let path = PathBuf::from(path);
        if path.exists() {
            return Ok(path);
        }
        return Err(invalid(format!(
            "ZIO_EXPERIMENT_RUNNER points at a missing file: {}",
            path.display()
        )));
    }
    let alongside = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("zio-experiment-runner")));
    match alongside {
        Some(path) if path.exists() => Ok(path),
        other => Err(invalid(format!(
            "restricted runner binary not found (looked at {other:?}); set ZIO_EXPERIMENT_RUNNER"
        ))),
    }
}

// ── spec 解析（形状 = MCP 层 parse_experiment_budgets/capabilities） ──

/// 一次字段查找：canonical（MCP JSON 字段名）优先，aliases 是 kebab/
/// snake 等价拼写。同名概念给出两个拼写是类型化错误，而不是静默取一。
fn field<'a>(
    object: &'a serde_json::Map<String, Json>,
    canonical: &str,
    aliases: &[&str],
) -> Result<Option<&'a Json>, EvalError> {
    let mut found: Option<(&str, &Json)> = None;
    for key in std::iter::once(canonical).chain(aliases.iter().copied()) {
        if let Some(value) = object.get(key) {
            if let Some((first, _)) = found {
                return Err(invalid(format!(
                    "experiment spec provides both {first:?} and {key:?}; keep one spelling"
                )));
            }
            found = Some((key, value));
        }
    }
    Ok(found.map(|(_, value)| value))
}

fn parse_budgets(spec: &Json) -> Result<RunnerBudgets, EvalError> {
    let Some(object) = spec.get("budgets").and_then(Json::as_object) else {
        return Ok(RunnerBudgets::none());
    };
    let unsigned = |key: &str, aliases: &[&str]| -> Result<Option<u64>, EvalError> {
        match field(object, key, aliases)? {
            None | Some(Json::Null) => Ok(None),
            Some(value) => value
                .as_u64()
                .map(Some)
                .ok_or_else(|| invalid(format!("budgets.{key} must be a non-negative integer"))),
        }
    };
    Ok(RunnerBudgets {
        fuel: unsigned("fuel", &[])?,
        max_duration_ms: unsigned("max_duration_ms", &["max-duration-ms"])?,
        max_output_bytes: unsigned("max_output_bytes", &["max-output-bytes"])?
            .map(|bytes| {
                usize::try_from(bytes)
                    .map_err(|_| invalid("budgets.max_output_bytes exceeds platform range"))
            })
            .transpose()?,
        depth: unsigned("depth", &[])?,
        workspace_quota: unsigned("workspace_quota", &["workspace-quota"])?,
    })
}

fn parse_capabilities(spec: &Json) -> Result<RunnerCapabilities, EvalError> {
    let Some(object) = spec.get("capabilities").and_then(Json::as_object) else {
        return Ok(RunnerCapabilities::none());
    };
    let flag = |key: &str, aliases: &[&str]| -> Result<bool, EvalError> {
        match field(object, key, aliases)? {
            None | Some(Json::Null) => Ok(false),
            Some(value) => value
                .as_bool()
                .ok_or_else(|| invalid(format!("capabilities.{key} must be a boolean"))),
        }
    };
    Ok(RunnerCapabilities {
        file_read: flag("FileRead", &["file_read"])?,
        file_write: flag("FileWrite", &["file_write"])?,
        network: flag("Network", &["network"])?,
        process_spawn: flag("ProcessSpawn", &["process_spawn"])?,
        js_engine: flag("JsEngine", &["js_engine"])?,
    })
}

// ── outcome / observation 的线格式（形状 = MCP experiment_outcome_payload） ──

fn observation_json(observation: &RunnerObservation) -> Json {
    serde_json::to_value(observation).unwrap_or(Json::Null)
}

fn record_json(record: &RunRecord) -> Json {
    serde_json::json!({
        "pid": record.pid,
        "request_id": record.request_id,
        "budgets": serde_json::to_value(&record.budgets).unwrap_or(Json::Null),
        "fuel_spent": record.fuel_spent,
        "exit_class": record.exit_class.name(),
        "signal": record.signal,
        "detail": record.detail,
    })
}

fn outcome_json(outcome: &crate::runner::ExperimentRunOutcome) -> Json {
    serde_json::json!({
        "observation": outcome.observation.as_ref().map(observation_json).unwrap_or(Json::Null),
        "record": record_json(&outcome.record),
    })
}

// ── install ──────────────────────────────────────────────────────

fn bind(
    ctx: &EvalContext,
    name: &'static str,
    function: impl Fn(&[Value], &dyn zio_core::context::EvalEngine) -> Result<Value, EvalError>
    + 'static,
) {
    base_env(ctx).set_fn(
        name.into(),
        Value::NativeFunction(Arc::new(NativeFn::new(name, function))),
    );
}

/// Bind the six `host/experiment-*` primitives. The installer reads
/// `HostPolicy.experiments` at call time（沿 transport::install 先例），
/// so flipping the flag after install changes what the eval side can do
/// without re-binding. 缺省 false（fail-closed）：普通脚本模式没有这个
/// 能力，调用即 capability 错误。
pub fn install(ctx: &EvalContext, policy: &HostPolicy) {
    let policy = Arc::new(policy.clone());
    let registry = Arc::new(ExperimentRegistry::new());

    // create — 能力门 + 互斥种子 + spawn。spawn 失败/互斥/缺字段全部
    // 类型化；错误信息不含种子源码或观察载荷。
    {
        let policy = Arc::clone(&policy);
        let registry = Arc::clone(&registry);
        bind(ctx, "host/experiment-create", move |args, _| {
            if !policy.experiments {
                return Err(capability("experiments"));
            }
            values::arity(&args, 1)?;
            let spec = values::to_json(&args[0])
                .map_err(|_| invalid("experiment spec must be restricted data (a map)"))?;
            let object = spec
                .as_object()
                .ok_or_else(|| invalid("experiment spec must be a map"))?;
            // 种子：source 与 image 互斥（跨拼写一致地检查），恰缺其一。
            let seed_source = field(object, "seed_source", &["seed-source"])?;
            let seed_image = field(object, "seed_image", &["seed-image"])?;
            let seed = match (seed_source, seed_image) {
                (Some(_), Some(_)) => {
                    return Err(invalid("seed_source and seed_image are mutually exclusive"));
                }
                (None, None) => {
                    return Err(invalid(
                        "experiment spec requires exactly one of seed_source or seed_image",
                    ));
                }
                (Some(value), None) => RunnerSeed {
                    source: Some(
                        value
                            .as_str()
                            .ok_or_else(|| invalid("seed_source must be a string"))?
                            .to_string(),
                    ),
                    image: None,
                },
                (None, Some(value)) => RunnerSeed {
                    // 镜像路径只透传给 runner（受信镜像集合由启动器管理；
                    // 白名单收敛是 P6-b 挂账，本切片与 MCP 语义一致）。
                    source: None,
                    image: Some(PathBuf::from(
                        value
                            .as_str()
                            .ok_or_else(|| invalid("seed_image must be a string"))?,
                    )),
                },
            };
            let budgets = parse_budgets(&spec)?;
            let capabilities = parse_capabilities(&spec)?;
            let executable = runner_binary_path()?;
            let runner = ExperimentRunner::spawn(
                &executable,
                &seed,
                &budgets,
                &capabilities,
                RunnerLimits::default(),
                std::env::temp_dir(),
            )
            .map_err(|error| runner_error("spawn", error))?;
            let (id, arc) = registry.insert(runner);
            Ok(Value::Object(Gc::new(ObjectCell::new(Box::new(
                ExperimentHandle::new(id, &arc, Arc::clone(&registry)),
            )))))
        });
    }

    // run — worker 线程执行（MCP 层先例）：run 持 runner 内部管道锁，
    // cancel 必须在另一线程可达；eval 线程阻塞等结果，outcome 结构化
    // 返回（语言级结果带观察面，进程级故障只有 record——绝不 panic
    // 冒充正常结果）。
    {
        let policy = Arc::clone(&policy);
        let registry = Arc::clone(&registry);
        bind(ctx, "host/experiment-run", move |args, _| {
            if !policy.experiments {
                return Err(capability("experiments"));
            }
            values::arity(&args, 3)?;
            let runner = resolve_handle(&args[0], &registry)?;
            let name = values::string(&args[1])?.to_string();
            let source = values::string(&args[2])?.to_string();
            let (sender, receiver) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let outcome = runner.run(&name, &source);
                let _ = sender.send(outcome);
            });
            let outcome = receiver.recv().map_err(|_| {
                EvalError::custom("backend-failed: experiment run worker died".to_string())
            })?;
            values::from_json(outcome_json(&outcome))
                .map_err(|error| EvalError::custom(format!("backend-failed: {error}")))
        });
    }

    // observe — runner 子进程缓存面，不重放求值。尚无观察是 nil
    // （MCP 层 NoObservation 同语义），不是错误。
    {
        let policy = Arc::clone(&policy);
        let registry = Arc::clone(&registry);
        bind(ctx, "host/experiment-observe", move |args, _| {
            if !policy.experiments {
                return Err(capability("experiments"));
            }
            values::arity(&args, 1)?;
            let runner = resolve_handle(&args[0], &registry)?;
            match runner.observe() {
                Ok(Some(observation)) => Ok(values::from_json(observation_json(&observation))
                    .map_err(|error| EvalError::custom(format!("backend-failed: {error}")))?),
                Ok(None) => Ok(Value::Nil),
                Err(RunnerError::Protocol(message)) if message.starts_with("NoObservation") => {
                    Ok(Value::Nil)
                }
                Err(error) => Err(runner_error("observe", error)),
            }
        });
    }

    // cancel — 组 SIGKILL（不依赖 cooperative fuel）；不触碰被 run 持
    // 有的管道锁，阻塞中的 run 照样可达。会话死亡是可观察事实。
    {
        let policy = Arc::clone(&policy);
        let registry = Arc::clone(&registry);
        bind(ctx, "host/experiment-cancel", move |args, _| {
            if !policy.experiments {
                return Err(capability("experiments"));
            }
            values::arity(&args, 1)?;
            let runner = resolve_handle(&args[0], &registry)?;
            runner.cancel();
            Ok(Value::Nil)
        });
    }

    // reset — 销毁旧会话状态按初始环境重建；runner 已死是类型化拒绝。
    {
        let policy = Arc::clone(&policy);
        let registry = Arc::clone(&registry);
        bind(ctx, "host/experiment-reset", move |args, _| {
            if !policy.experiments {
                return Err(capability("experiments"));
            }
            values::arity(&args, 1)?;
            let runner = resolve_handle(&args[0], &registry)?;
            runner
                .reset()
                .map(|_| Value::Nil)
                .map_err(|error| runner_error("reset", error))
        });
    }

    // close — 移出注册表并组杀+收尸；此后该 handle 的任何操作都是
    // SessionDead 拒绝。
    {
        let policy = Arc::clone(&policy);
        let registry = Arc::clone(&registry);
        bind(ctx, "host/experiment-close", move |args, _| {
            if !policy.experiments {
                return Err(capability("experiments"));
            }
            values::arity(&args, 1)?;
            let handle = ExperimentHandle::from_value(&args[0]).ok_or_else(|| {
                invalid(format!("expected opaque {EXPERIMENT_HANDLE_KIND} resource"))
            })?;
            let id = handle.id();
            registry
                .remove(id)
                .map(|runner| runner.close())
                .ok_or_else(|| session_dead(id))?;
            Ok(Value::Nil)
        });
    }
}

/// 把一个 Value 解析为活的实验会话：不是句柄 → invalid-input；句柄
/// 不在本上下文注册表（close 过 / 跨上下文）→ SessionDead。
fn resolve_handle(
    value: &Value,
    registry: &ExperimentRegistry,
) -> Result<Arc<ExperimentRunner>, EvalError> {
    let handle = ExperimentHandle::from_value(value)
        .ok_or_else(|| invalid(format!("expected opaque {EXPERIMENT_HANDLE_KIND} resource")))?;
    registry
        .get(handle.id())
        .ok_or_else(|| session_dead(handle.id()))
}

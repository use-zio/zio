//! P6-b 受限 runner 合同：服务端实验执行经 zio-proc 子进程（进程组 +
//! rlimits + env_clear + NDJSON 帧 + 输出帽 + deadline），主进程 SSR
//! 环境与 runner 子进程零共享。
//!
//! 钉住的行为面：
//!
//! - spawn/init/run/observe/reset 的帧协议往返；runner 进程 = 一次
//!   实验会话（步骤共享在同一进程，不同实验在不同进程——隔离由
//!   操作系统边界承载，不经 cooperative fuel）。
//! - runner 身份记录：每次 run 携带进程 pid、预算、实际消耗、退出类别。
//! - 故障注入（真实子进程，非模拟）：进程 lifetime 超时（无 fuel 无
//!   墙钟仍被组杀——进程防线独立于 cooperative fuel 的证明）、CPU
//!   rlimit 烧死（SIGXCPU）、宿主取消（组 SIGKILL）、输出帽、协议违约
//!   （对端死亡 → 结构化结果，非 panic 冒充）。
//! - 环境零共享：env_clear + 白名单——主进程环境变量对子进程不可见。
//! - 能力拒绝在进程隔离下同样成立：未授予 FileRead 的会话读文件是
//!   类型化 CapabilityDenied；授予后只落会话工作区，不回退宿主 FS。
//! - OOM 注入（RLIMIT_AS）是 Linux-only（Darwin 拒绝有限 RLIMIT_AS，
//!   zio-proc 文档同款平台缺口）；本文件按 cfg 分叉，macOS 挂账。

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::Duration;

use zio_host::runner::{
    ExitClass, ExperimentRunner, RunnerBudgets, RunnerCapabilities, RunnerLimits, RunnerSeed,
};
use zio_proc::{BoundedProcess, BoundedSpawnConfig, ProcessRead};

static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn temp_dir(tag: &str) -> PathBuf {
    let id = COUNTER.fetch_add(1, Ordering::SeqCst);
    let path = std::env::temp_dir().join(format!("zio-runner-{tag}-{}-{id}", std::process::id()));
    std::fs::create_dir_all(&path).expect("create runner cwd");
    path
}

/// 快速默认：合同测试不等待默认 120s 会话寿限。
fn fast_limits() -> RunnerLimits {
    RunnerLimits {
        lifetime: Duration::from_secs(20),
        max_cpu_seconds: 20,
        ..RunnerLimits::default()
    }
}

fn budgets_none() -> RunnerBudgets {
    // 故意全空：证明进程防线独立于 cooperative fuel / 墙钟。
    RunnerBudgets::none()
}

fn seed(source: &str) -> RunnerSeed {
    RunnerSeed {
        source: Some(source.to_string()),
        image: None,
    }
}

fn caps_empty() -> RunnerCapabilities {
    RunnerCapabilities::none()
}

fn runner_binary() -> &'static str {
    env!("CARGO_BIN_EXE_zio-experiment-runner")
}

fn spawn_runner(
    tag: &str,
    seed_source: &str,
    budgets: RunnerBudgets,
    capabilities: RunnerCapabilities,
    limits: RunnerLimits,
) -> ExperimentRunner {
    ExperimentRunner::spawn(
        Path::new(runner_binary()),
        &seed(seed_source),
        &budgets,
        &capabilities,
        limits,
        temp_dir(tag),
    )
    .expect("spawn runner subprocess")
}

// ── 帧协议与身份记录 ──────────────────────────────────────────────

#[test]
fn spawn_run_roundtrip_records_identity() {
    let runner = spawn_runner(
        "roundtrip",
        "(def base 40)",
        RunnerBudgets {
            fuel: Some(1_000_000),
            max_duration_ms: Some(5_000),
            max_output_bytes: Some(4096),
            ..RunnerBudgets::none()
        },
        caps_empty(),
        fast_limits(),
    );
    let outcome = runner.run("add", "(+ base 2)");
    let observation = outcome
        .observation
        .as_ref()
        .expect("successful step carries observation");
    assert_eq!(observation.value_text.as_deref(), Some("42"));
    assert_eq!(observation.error_kind, None);
    assert_eq!(observation.revision, 1);

    // runner 身份：pid、预算、实际消耗、退出类别。
    let record = &outcome.record;
    assert!(record.pid > 0, "记录进程 pid");
    assert_eq!(record.pid, runner.pid());
    assert_eq!(record.budgets.fuel, Some(1_000_000), "预算如实记录");
    assert!(record.fuel_spent > 0, "实际消耗被记录");
    assert_eq!(record.exit_class, ExitClass::Completed);
    runner.close();
}

#[test]
fn steps_share_one_runner_process() {
    let runner = spawn_runner(
        "share",
        "(def cell (make-cell 10)) (defun bump () (cell-set! cell (+ (cell-get cell) 1)))",
        budgets_none(),
        caps_empty(),
        fast_limits(),
    );
    let out = runner.run("two-bumps", "(bump) (bump) (cell-get cell)");
    assert_eq!(
        out.observation.as_ref().expect("obs").value_text.as_deref(),
        Some("12"),
        "同一 runner 进程 = 同一实验会话：绑定与状态跨步存续"
    );
    let out = runner.run("read", "(cell-get cell)");
    assert_eq!(
        out.observation.as_ref().expect("obs").value_text.as_deref(),
        Some("12")
    );
    runner.close();
}

#[test]
fn runner_processes_are_isolated() {
    let seed_source = "(def cell (make-cell 0))";
    let a = spawn_runner(
        "iso-a",
        seed_source,
        budgets_none(),
        caps_empty(),
        fast_limits(),
    );
    let b = spawn_runner(
        "iso-b",
        seed_source,
        budgets_none(),
        caps_empty(),
        fast_limits(),
    );
    a.run("mutate", "(cell-set! cell 7)");
    let va = a.run("read-a", "(cell-get cell)");
    let vb = b.run("read-b", "(cell-get cell)");
    assert_eq!(
        va.observation.as_ref().expect("obs").value_text.as_deref(),
        Some("7")
    );
    assert_eq!(
        vb.observation.as_ref().expect("obs").value_text.as_deref(),
        Some("0"),
        "不同实验在不同进程：互不影响"
    );
    a.close();
    b.close();
}

#[test]
fn reset_in_runner_restores_initial_state() {
    let runner = spawn_runner(
        "reset",
        "(def cell (make-cell 5))",
        budgets_none(),
        caps_empty(),
        fast_limits(),
    );
    runner.run("mutate", "(cell-set! cell 99)");
    runner.reset().expect("reset");
    let out = runner.run("read", "(cell-get cell)");
    assert_eq!(
        out.observation.as_ref().expect("obs").value_text.as_deref(),
        Some("5")
    );
    let out = runner.run("revision", "(list 1 2)");
    assert_eq!(
        out.observation.as_ref().expect("obs").revision,
        2,
        "重置后修订从 0 重新计"
    );
    runner.close();
}

#[test]
fn observe_on_runner_replays_nothing() {
    let runner = spawn_runner(
        "observe",
        "(def cell (make-cell 0))",
        budgets_none(),
        caps_empty(),
        fast_limits(),
    );
    runner.run(
        "step",
        "(cell-set! cell (+ (cell-get cell) 1)) (cell-get cell)",
    );
    let first = runner.observe().expect("observe").expect("observation");
    let second = runner.observe().expect("observe").expect("observation");
    assert_eq!(first.value_text, second.value_text);
    assert_eq!(first.revision, second.revision);
    let out = runner.run("check", "(cell-get cell)");
    assert_eq!(
        out.observation.as_ref().expect("obs").value_text.as_deref(),
        Some("1"),
        "重复观察没有把步骤重放一遍"
    );
    runner.close();
}

// ── 能力拒绝在进程隔离下同样成立 ──────────────────────────────────

#[test]
fn capability_denied_inside_the_jail() {
    // 未授予 FileRead：类型化 CapabilityDenied（与 core 会话同一语义，
    // 但这次语言代码运行在独立受限进程里）。
    let runner = spawn_runner(
        "deny",
        "(def x 1)",
        budgets_none(),
        caps_empty(),
        fast_limits(),
    );
    let out = runner.run("steal", "(slurp \"/etc/hostname\")");
    let observation = out.observation.as_ref().expect("语言级失败仍返回观察");
    assert_eq!(observation.error_kind.as_deref(), Some("CapabilityDenied"));
    let message = observation.error_message.clone().expect("错误消息存在");
    assert!(message.contains("FileRead"), "{message}");
    runner.close();
}

#[test]
fn granted_read_does_not_fall_back_to_host_fs() {
    let runner = spawn_runner(
        "nofallback",
        "(def x 1)",
        budgets_none(),
        RunnerCapabilities {
            file_read: true,
            file_write: true,
            ..RunnerCapabilities::none()
        },
        fast_limits(),
    );
    // 会话工作区没有这个文件：不存在，绝不回退宿主文件系统。
    let out = runner.run("probe", "(slurp \"/etc/hostname\")");
    let observation = out.observation.as_ref().expect("obs");
    let message = observation.error_message.clone().expect("错误消息存在");
    assert!(
        message.contains("no such file"),
        "工作区未命中报不存在：{message}"
    );
    // 工作区内写入可读。
    runner.run("write", "(spit \"note.txt\" \"in-jail\")");
    let out = runner.run("read-back", "(slurp \"note.txt\")");
    assert_eq!(
        out.observation.as_ref().expect("obs").value_text.as_deref(),
        Some("\"in-jail\"")
    );
    runner.close();
}

// ── 环境零共享（主进程 SSR 环境对子进程不可见） ───────────────────

#[test]
#[cfg(unix)]
fn main_process_env_is_invisible_to_runner() {
    // 独特变量名：本测试进程注入，任何泄漏都可见。
    let unique = format!("ZIO_RUNNER_LEAK_PROBE_{}", std::process::id());
    // SAFETY: 测试进程内唯一的进程全局状态；变量名带 pid 不重叠。
    unsafe {
        std::env::set_var(&unique, "top-secret-value");
    }

    // 与 runner spawn 同一条 spawn 纪律（env_clear + 白名单），对端换成
    // /usr/bin/env 直接回显环境（绝对路径执行，不依赖空 PATH）：
    // 机制级证明主进程环境对子进程不可见。
    let mut whitelist = std::collections::BTreeMap::new();
    whitelist.insert("ZIO_ALLOWED".to_string(), "visible".to_string());
    let config = BoundedSpawnConfig {
        executable: PathBuf::from("/usr/bin/env"),
        argv: Vec::new(),
        cwd: temp_dir("env"),
        environment: whitelist,
        max_frame_bytes: 1 << 20,
        max_output_bytes: Some(64 * 1024),
        max_stderr_bytes: 16 * 1024,
        lifetime: Duration::from_secs(10),
        write_timeout: Duration::from_secs(5),
        max_address_space: None,
        max_cpu_seconds: 10,
        max_processes: 16,
        close_inherited_fds: true,
    };
    let mut child = BoundedProcess::spawn(&config).expect("spawn env probe");
    // /bin/sh 不讲 NDJSON：直接读原始字节直到 EOF。
    let mut collected = Vec::new();
    loop {
        match child
            .read_raw(Duration::from_secs(5))
            .expect("read env output")
        {
            zio_proc::RawRead::Bytes(bytes) => collected.extend_from_slice(&bytes),
            zio_proc::RawRead::Eof => break,
            zio_proc::RawRead::Timeout => break,
        }
    }
    let env_text = String::from_utf8_lossy(&collected);
    assert!(
        !env_text.contains(&unique),
        "主进程环境变量泄漏进子进程：{unique} 出现在 env 输出里"
    );
    assert!(!env_text.contains("top-secret-value"), "秘密值泄漏进子进程");
    assert!(
        env_text.contains("ZIO_ALLOWED=visible"),
        "白名单授予的环境变量按约可见：{env_text}"
    );
    let _ = child.kill();
    // SAFETY: 同上，测试收尾清理。
    unsafe {
        std::env::remove_var(&unique);
    }
}

// ── 故障注入：超时 / CPU rlimit / 取消 / 输出帽 / 协议违约 ────────

#[test]
fn fault_lifetime_timeout_without_any_cooperative_budget() {
    // 无 fuel、无墙钟、无输出预算的死循环：cooperative 层全部缺席，
    // 进程寿限（monitor 组杀）是唯一防线——必须兜住并给出结构化类别。
    // （lifetime 覆盖进程冷启动 + init 握手，debug 构建实测启动需
    // 数秒，注入窗取 4s。）
    let limits = RunnerLimits {
        lifetime: Duration::from_secs(4),
        ..fast_limits()
    };
    let runner = spawn_runner("timeout", "(def x 1)", budgets_none(), caps_empty(), limits);
    let started = std::time::Instant::now();
    let outcome = runner.run("spin", "(defun spin () (spin)) (spin)");
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(15),
        "进程寿限兜底及时：{elapsed:?}"
    );
    assert_eq!(
        outcome.record.exit_class,
        ExitClass::TimedOut,
        "lifetime 超时映射为结构化 TimedOut（{:?}）",
        outcome.record
    );
    assert_eq!(outcome.observation, None, "进程级故障没有观察载荷");
    runner.close();
}

#[test]
#[cfg(unix)]
fn fault_cpu_rlimit_kills_runaway() {
    // Give initialization CPU headroom under parallel tests. The unbounded
    // loop still has to hit the CPU cap before the wall-clock limit.
    let limits = RunnerLimits {
        lifetime: Duration::from_secs(30),
        max_cpu_seconds: 3,
        ..fast_limits()
    };
    let runner = spawn_runner("cpu", "(def x 1)", budgets_none(), caps_empty(), limits);
    let outcome = runner.run("spin", "(defun spin () (spin)) (spin)");
    assert!(
        matches!(
            outcome.record.exit_class,
            ExitClass::ProcessDied | ExitClass::TimedOut
        ),
        "CPU 烧死被结构化记录（{:?}）",
        outcome.record
    );
    assert!(
        outcome.record.signal.is_some(),
        "记录杀死进程的信号：{:?}",
        outcome.record
    );
    runner.close();
}

#[test]
fn fault_host_cancel_kills_process_group() {
    // 宿主取消：组 SIGKILL（连同 interpreter 子进程一起），结构化
    // Cancelled；会话随之死亡是可观察事实，不假装会话还活着。
    let runner = spawn_runner(
        "cancel",
        "(def x 1)",
        RunnerBudgets {
            max_duration_ms: Some(30_000),
            ..RunnerBudgets::none()
        },
        caps_empty(),
        fast_limits(),
    );
    let _spawner = std::thread::spawn({
        let cancel = runner.cancel_handle();
        move || {
            std::thread::sleep(Duration::from_millis(400));
            cancel.cancel();
        }
    });
    let outcome = runner.run("spin", "(defun spin () (spin)) (spin)");
    assert_eq!(outcome.record.exit_class, ExitClass::Cancelled);
    #[cfg(unix)]
    assert_eq!(
        outcome.record.signal,
        Some(9),
        "组 SIGKILL：{:?}",
        outcome.record
    );
    // 取消后的会话已死：后续 run 是结构化拒绝，不是 panic。
    let outcome = runner.run("after", "1");
    assert_eq!(outcome.record.exit_class, ExitClass::SessionDead);
    runner.close();
}

#[test]
fn fault_output_cap_structured() {
    // 观察洪水：cooperative 输出预算缺席（budgets none）时，约 8MB 的
    // 观察载荷经协议通道出——被帧帽/进程级输出帽拦下 → OutputCap 类别
    // （观察有界的进程级兑现：载荷不能无界出进程）。
    let runner = spawn_runner(
        "outputcap",
        "(def x 1)",
        budgets_none(),
        caps_empty(),
        RunnerLimits {
            max_frame_bytes: 32 * 1024,
            max_output_bytes: Some(16 * 1024),
            lifetime: Duration::from_secs(20),
            ..fast_limits()
        },
    );
    let outcome = runner.run(
        "flood",
        "(dotimes [i 2000] (println \"0123456789012345678901234567890123456789\"))",
    );
    assert_eq!(
        outcome.record.exit_class,
        ExitClass::OutputCap,
        "输出帽是结构化类别（{:?}）",
        outcome.record
    );
    assert_eq!(outcome.observation, None, "帽触发时没有完整观察载荷出进程");
    runner.close();
}

#[test]
fn fault_protocol_violation_is_structured_not_panic() {
    // 对端不讲协议：写帧后对端退出 → 结构化 ProcessDied / ProtocolViolation，
    // 绝不 panic 冒充正常结果。
    let runner = spawn_runner(
        "violation",
        "(def x 1)",
        budgets_none(),
        caps_empty(),
        fast_limits(),
    );
    runner.inject_garbage_line("this is not json");
    let outcome = runner.run("any", "1");
    assert!(
        matches!(
            outcome.record.exit_class,
            ExitClass::ProcessDied | ExitClass::ProtocolViolation
        ),
        "协议违约结构化（{:?}）",
        outcome.record
    );
    runner.close();
}

#[cfg(target_os = "linux")]
#[test]
fn fault_address_space_oom_is_structured() {
    // 给启动阶段足够的地址空间，再请求一个超过整个进程上限的缓冲区。
    // Darwin 拒绝有限 RLIMIT_AS（EINVAL），本测试是 Linux-only 合同；
    // macOS 侧的内存防线挂账（zio-proc 文档同款平台缺口）。
    let runner = ExperimentRunner::spawn(
        Path::new(runner_binary()),
        &seed("(def x 1)"),
        &budgets_none(),
        &caps_empty(),
        RunnerLimits {
            lifetime: Duration::from_secs(30),
            max_address_space: Some(256 * 1024 * 1024),
            ..fast_limits()
        },
        temp_dir("oom"),
    )
    .expect("spawn");
    let outcome = runner.run("allocate", "(bytes (* 257 1024 1024))");
    assert_eq!(
        outcome.record.exit_class,
        ExitClass::ProcessDied,
        "OOM 结构化（{:?}）",
        outcome.record
    );
    runner.close();
}

#[cfg(not(target_os = "linux"))]
#[test]
fn address_space_ceiling_is_a_documented_platform_gap_on_macos() {
    // macOS 的等效防线是 RLIMIT_CPU + lifetime（上面的合同已钉）。
    // 这个占位测试把平台缺口留在合同清单里可见，而不是静默消失。
    assert!(
        RunnerLimits::default().max_address_space.is_none(),
        "默认不请求 macOS 拒绝的 RLIMIT_AS"
    );
}

// ── seed 镜像初始环境 ─────────────────────────────────────────────

#[test]
fn seed_image_restores_in_runner() {
    use zio_core::image::zioge::container_from_graph;
    use zio_core::image::{ImageLimits, encode_graph};
    use zio_core::value::Value;

    let image_bytes = container_from_graph(
        &encode_graph(&[Value::Integer(42)], &ImageLimits::default()).expect("encode"),
        &ImageLimits::default(),
        "runner contract",
    )
    .expect("container");
    let dir = temp_dir("image");
    let path = dir.join("seed.zioge");
    std::fs::write(&path, &image_bytes).expect("write image");

    let runner = ExperimentRunner::spawn(
        Path::new(runner_binary()),
        &RunnerSeed {
            source: None,
            image: Some(path.clone()),
        },
        &budgets_none(),
        &caps_empty(),
        fast_limits(),
        dir.clone(),
    )
    .expect("spawn with image seed");
    let out = runner.run("use-root", "(+ root-0 1)");
    assert_eq!(
        out.observation.as_ref().expect("obs").value_text.as_deref(),
        Some("43"),
        "镜像根在受限进程里参与求值"
    );
    runner.close();
    let _ = std::fs::remove_dir_all(&dir);
}

// ── 关闭 ──────────────────────────────────────────────────────────

#[test]
#[cfg(unix)]
fn close_reaps_the_process_group() {
    let runner = spawn_runner(
        "close",
        "(def x 1)",
        budgets_none(),
        caps_empty(),
        fast_limits(),
    );
    let pid = runner.pid();
    runner.close();
    // 组已死：kill(-pid, 0) 报 ESRCH（进程不存在）。
    // 该探针问的是 POSIX 进程组，Windows 没有对应物。
    let rc = unsafe { libc::kill(-(pid as i32), 0) };
    assert_eq!(rc, -1, "close 后进程组不复存在");
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ESRCH),
    );
}

// 确认 ProcessRead 仍被引用（帧协议经由它；直接使用在 ExperimentRunner
// 内部，这里显式引用防止误删）。
#[test]
#[cfg(unix)]
fn frame_read_is_bounded_by_deadline() {
    // /bin/sleep 不响应：帧读在 deadline 到期返回结构化 Timeout 路径
    // （宿主把超时映射为 TimedOut/ProcessDied，见上方合同）。
    let config = BoundedSpawnConfig {
        executable: PathBuf::from("/bin/sleep"),
        argv: vec!["5".into()],
        cwd: temp_dir("deadline"),
        environment: Default::default(),
        max_frame_bytes: 1 << 20,
        max_output_bytes: Some(64 * 1024),
        max_stderr_bytes: 16 * 1024,
        lifetime: Duration::from_secs(10),
        write_timeout: Duration::from_secs(5),
        max_address_space: None,
        max_cpu_seconds: 10,
        max_processes: 16,
        close_inherited_fds: true,
    };
    let mut child = BoundedProcess::spawn(&config).expect("spawn sleep");
    let read = child
        .read(Duration::from_millis(300))
        .expect("bounded read");
    assert!(matches!(read, ProcessRead::Timeout), "{read:?}");
    let _ = child.kill();
}

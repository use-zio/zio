//! P6-b 实验会话合同（ADR-048 决定 5「Agent 边界」，计划 §7.2/§7.3）。
//!
//! 钉住的行为面：
//!
//! - 实验会话 = 初始环境（种子源码或 zioge 镜像 restore）+ 预算
//!   （steps/deadline/output bytes）+ 步骤共享：同一实验的步骤序列在
//!   同一会话上求值，绑定与定义跨步骤存续。
//! - 不同实验默认隔离：两个会话的 cell、工作区文件互不可见；
//!   observe 只见本会话的最近一次观察。
//! - 重置 = 销毁旧上下文与工作区，按初始环境重建：cell 回到准确初值，
//!   工作区文件消失，修订归零，宏定义消失。
//! - 观察补充「来源修订」标记与有界截断：输出超限与值序列化超限都带
//!   显式截断标记（OutputTruncated 事件 + 布尔标记），绝不静默。
//! - 能力拒绝：未授予 FileRead 的会话读文件是类型化 CapabilityDenied；
//!   授予后也只落在会话工作区，绝不回退宿主文件系统。
//! - 关闭：close 释放上下文与工作区，close 后 run/observe/reset 是
//!   类型化拒绝（experiment-session-closed）。
//!
//! 进程隔离下的同一批行为由 contribs/native/host 的 runner_contract
//! 另行钉住（受限子进程防线）。

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::Duration;

use zio_core::experiment::{ExperimentBudgets, ExperimentConfig, ExperimentSession};
use zio_core::image::zioge::container_from_graph;
use zio_core::image::{ImageLimits, encode_graph};
use zio_core::value::Value;
use zio_core::{Capability, CapabilitySet};

static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn temp_file(tag: &str, suffix: &str) -> PathBuf {
    let id = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!(
        "zio-experiment-{tag}-{}-{id}{suffix}",
        std::process::id()
    ))
}

/// 有界默认预算：任何实验会话都不该拿到无界默认。
fn bounded_budgets() -> ExperimentBudgets {
    ExperimentBudgets {
        steps: Some(1_000_000),
        max_duration: Some(Duration::from_secs(10)),
        max_output_bytes: Some(4096),
        depth: None,
    }
}

fn config(seed: &str) -> ExperimentConfig {
    ExperimentConfig {
        capabilities: CapabilitySet::empty(),
        budgets: bounded_budgets(),
        workspace_quota: None,
        seed_source: Some(seed.to_string()),
        seed_image: None,
    }
}

/// 取一次观察的值文本；失败即断言失败并打印错误。
fn value_of(observation: &zio_core::experiment::ExperimentObservation) -> String {
    assert!(
        observation.run.error.is_none(),
        "expected a successful step, got {:?}",
        observation.run.error
    );
    observation
        .value_text
        .clone()
        .expect("successful step carries value_text")
}

fn error_message(observation: &zio_core::experiment::ExperimentObservation) -> String {
    observation
        .run
        .error
        .as_ref()
        .expect("expected a failed step")
        .to_string()
}

fn error_kind(observation: &zio_core::experiment::ExperimentObservation) -> String {
    observation
        .error_kind
        .clone()
        .expect("failed step carries error_kind")
}

// ── 初始环境与描述 ────────────────────────────────────────────────

#[test]
fn seed_environment_starts_at_revision_zero() {
    let session = ExperimentSession::create(config("(def answer 42)")).expect("create");
    let d = session.describe();
    assert_eq!(d.revision, 0, "初始环境是修订 0");
    assert_eq!(d.steps_executed, 0);
    assert!(!d.closed);
    assert_eq!(d.initial_environment, "seed-source");
    assert!(d.capabilities.is_empty(), "默认不授予任何能力");
    assert!(d.budgets.max_output_bytes.is_some(), "描述如实携带预算面");
    session.close();
}

#[test]
fn seed_config_conflicts_and_syntax_errors_are_typed() {
    let mut both = config("(def x 1)");
    both.seed_image = Some(PathBuf::from("/nonexistent.zioge"));
    let error = ExperimentSession::create(both).expect_err("seed_source 与 seed_image 互斥");
    assert!(error.to_string().contains("seed"), "{error}");

    let bad = ExperimentConfig {
        budgets: bounded_budgets(),
        ..config("(defun broken (")
    };
    let error = ExperimentSession::create(bad).expect_err("种子语法错误在创建期失败");
    assert!(!error.to_string().is_empty(), "{error}");
}

// ── 步骤共享 ──────────────────────────────────────────────────────

#[test]
fn steps_share_one_session() {
    let session = ExperimentSession::create(config(
        "(def cell (make-cell 10)) (defun bump () (cell-set! cell (+ (cell-get cell) 1)))",
    ))
    .expect("create");
    // 步骤 2 使用步骤 1（种子）里的绑定。
    let obs = session.run("step2", "(bump) (bump) (cell-get cell)");
    assert_eq!(value_of(&obs), "12", "同一会话的步骤共享绑定与状态");
    assert_eq!(obs.revision, 1, "一个成功步骤推进一版来源修订");
    // 步骤 3 继续在同一个环境上。
    let obs = session.run("step3", "(cell-get cell)");
    assert_eq!(value_of(&obs), "12", "定义在步骤之间持续");
    assert_eq!(obs.revision, 2);
    session.close();
}

// ── 隔离 ──────────────────────────────────────────────────────────

#[test]
fn sessions_are_isolated() {
    let seed = "(def cell (make-cell 0))";
    let mk = || {
        let mut c = config(seed);
        c.capabilities = CapabilitySet::with(Capability::FileWrite);
        ExperimentSession::create(c).expect("create")
    };
    let a = mk();
    let b = mk();

    // A 的 cell 变更不影响 B：私有绑定/对象不共享。
    a.run("mutate", "(cell-set! cell 7)");
    let va = value_of(&a.run("read-a", "(cell-get cell)"));
    let vb = value_of(&b.run("read-b", "(cell-get cell)"));
    assert_eq!(va, "7");
    assert_eq!(vb, "0", "不同实验的 cell 互不影响");

    // 工作区独立：A 写的文件 B 看不到。
    a.run("write", "(spit \"only-a.txt\" \"A was here\")");
    let b_sees = value_of(&b.run("probe", "(file-exists? \"only-a.txt\")"));
    assert_eq!(b_sees, "false", "工作区按会话隔离");
    let a_sees = value_of(&a.run("probe", "(file-exists? \"only-a.txt\")"));
    assert_eq!(a_sees, "true");

    // observe 只见本会话：B 的观察历史是 B 自己的步骤（probe 的
    // "false"），不是 A 的最后观察（"true"）。
    let b_last = b.observe().expect("B 有自己的观察历史");
    assert_eq!(value_of(&b_last), "false", "observe 只见本会话");
    let a_last = a.observe().expect("A 有观察历史");
    assert_eq!(value_of(&a_last), "true", "A 的观察是 A 自己的");
    a.close();
    b.close();
}

// ── 重置 ──────────────────────────────────────────────────────────

#[test]
fn reset_restores_exact_initial_state() {
    let mut c = config("(def cell (make-cell 5)) (def marker \"initial\")");
    c.capabilities = CapabilitySet::with(Capability::FileWrite);
    let session = ExperimentSession::create(c).expect("create");

    session.run("mutate", "(cell-set! cell 99)");
    session.run("redefine", "(def marker \"changed\")");
    session.run("write", "(spit \"scratch.txt\" \"junk\")");

    session.reset().expect("reset");
    // 重置即刻可见：修订与步骤计数归零（重建后的运行会再次推进修订，
    // 所以在描述先于后续步骤断言）。
    let d = session.describe();
    assert_eq!(d.revision, 0, "修订随重置归零");
    assert_eq!(d.steps_executed, 0, "步骤计数随重置归零");

    let cell = value_of(&session.run("read-cell", "(cell-get cell)"));
    assert_eq!(cell, "5", "重置后 cell 回到准确初值");
    let marker = value_of(&session.run("read-marker", "marker"));
    assert_eq!(marker, "\"initial\"", "重定义也被重置（Display 序列化）");
    let file = value_of(&session.run("probe", "(file-exists? \"scratch.txt\")"));
    assert_eq!(file, "false", "旧工作区被销毁");
    session.close();
}

#[test]
fn reset_rejects_after_close() {
    let session = ExperimentSession::create(config("(def x 1)")).expect("create");
    session.close();
    let error = session.reset().expect_err("close 后 reset 是类型化拒绝");
    assert!(error.to_string().contains("closed"), "{error}");
}

// ── 宏展开 ────────────────────────────────────────────────────────

#[test]
fn macro_redefinition_takes_effect() {
    // 宏在步骤（而非种子）里定义：种子是初始环境的一部分，重置会把
    // 种子里的定义带回来；步骤定义的宏随重置消失。
    let session = ExperimentSession::create(config("(def base 21)")).expect("create");
    let first = value_of(&session.run(
        "define+expand",
        "(defmacro twice [x] (list '+ x x)) (twice base)",
    ));
    assert_eq!(first, "42", "第一个宏定义生效");

    // 重定义后新的展开生效（同一会话、持久环境）。
    session.run("redefine", "(defmacro twice [x] (list '* x x))");
    let expanded = value_of(&session.run("expand-2", "(macroexpand '(twice base))"));
    assert!(
        expanded.contains('*'),
        "重定义后 macroexpand 看到新规则：{expanded}"
    );
    let second = value_of(&session.run("eval-2", "(twice base)"));
    assert_eq!(second, "441", "重定义后的求值走新展开");

    // 重置后步骤定义的宏消失（回到初始环境；种子里的 base 仍在）。
    session.reset().expect("reset");
    let base = value_of(&session.run("base-survives", "base"));
    assert_eq!(base, "21");
    let obs = session.run("macro-gone", "(twice base)");
    assert_eq!(error_kind(&obs), "SymbolNotFound", "重置后宏定义不存在");
    session.close();
}

// ── 能力拒绝 ──────────────────────────────────────────────────────

#[test]
fn capability_denial_without_file_read() {
    // 未授予 FileRead：读文件是类型化 CapabilityDenied。
    let session = ExperimentSession::create(config("(def x 1)")).expect("create");
    let obs = session.run("steal", "(slurp \"/etc/hostname\")");
    assert_eq!(error_kind(&obs), "CapabilityDenied");
    let message = error_message(&obs);
    assert!(message.contains("FileRead"), "{message}");
    session.close();
}

#[test]
fn read_with_capability_does_not_fall_back_to_host_fs() {
    // 授予 FileRead 后，读取也只落在会话工作区；工作区没有的文件
    // 就是不存在，绝不回退宿主文件系统（ADR-046 决定 2）。
    let mut c = config("(def x 1)");
    c.capabilities = CapabilitySet::with(Capability::FileRead);
    let session = ExperimentSession::create(c).expect("create");
    let obs = session.run("read-host", "(slurp \"/etc/hostname\")");
    let message = error_message(&obs);
    assert!(
        message.contains("no such file"),
        "工作区未命中必须报不存在，不得读到宿主文件：{message}"
    );
    // 会话工作区内的文件可读。
    let mut w = config("(def x 1)");
    w.capabilities = CapabilitySet::from_bits([Capability::FileRead, Capability::FileWrite]);
    let session = ExperimentSession::create(w).expect("create");
    session.run("write", "(spit \"note.txt\" \"hello\")");
    let text = value_of(&session.run("read-back", "(slurp \"note.txt\")"));
    assert_eq!(text, "\"hello\"", "工作区文件可读（Display 序列化）");
    session.close();
}

// ── 观察边界 ──────────────────────────────────────────────────────

#[test]
fn observation_marks_output_truncation() {
    let session = ExperimentSession::create(config("(def x 1)")).expect("create");
    let obs = session.run(
        "flood",
        "(dotimes [i 1000] (println \"0123456789012345678901234567890123456789\"))",
    );
    assert!(
        obs.run.error.is_none(),
        "输出超限不是运行失败：{:?}",
        obs.run.error
    );
    assert!(obs.output_truncated, "超限截断必须显式标记，不得静默");
    assert!(
        obs.run
            .events
            .iter()
            .any(|event| event.kind == "OutputTruncated"),
        "OutputTruncated 事件必须出现在观察里"
    );
    let total: usize = obs.run.output.iter().map(|line| line.len()).sum();
    assert!(total <= 4096, "保留的输出不超过预算：{total} bytes");
    assert!(!obs.run.output.is_empty(), "截断前的输出仍然可见");
    session.close();
}

#[test]
fn observation_marks_value_truncation() {
    let session = ExperimentSession::create(config("(def x 1)")).expect("create");
    let obs = session.run("big-value", "(range 0 5000)");
    assert!(obs.run.error.is_none(), "{:?}", obs.run.error);
    let text = obs.value_text.clone().expect("值文本存在");
    assert!(obs.value_truncated, "值序列化超限必须显式标记");
    assert!(
        text.contains("truncated"),
        "截断标记写进文本本身：…{}",
        text.get(..80).unwrap_or(&text)
    );
    assert!(text.len() < 20000, "值文本有界");
    session.close();
}

#[test]
fn revision_marks_successful_steps_only() {
    let session = ExperimentSession::create(config("(def x 1)")).expect("create");
    let obs = session.run("ok", "(+ x 1)");
    assert_eq!(obs.revision, 1);
    let obs = session.run("boom", "(error \"boom\")");
    assert_eq!(
        obs.revision, 1,
        "失败步骤不推进来源修订（部分副作用不回滚，重置是唯一恢复手段）"
    );
    assert_eq!(error_kind(&obs), "Eval");
    let obs = session.run("ok-again", "(* x 3)");
    assert_eq!(obs.revision, 2);
    session.close();
}

#[test]
fn observe_does_not_replay_side_effects() {
    let session = ExperimentSession::create(config("(def cell (make-cell 0))")).expect("create");
    let obs = session.run(
        "side-effect",
        "(cell-set! cell (+ (cell-get cell) 1)) (println \"ran once\") (cell-get cell)",
    );
    assert_eq!(value_of(&obs), "1");

    // 重复观察不重放副作用：值与输出一致，cell 不再增长。
    let first = session.observe().expect("observe");
    let second = session.observe().expect("observe again");
    assert_eq!(value_of(&first), "1");
    assert_eq!(value_of(&second), "1");
    assert_eq!(first.run.output, second.run.output);
    let counter = value_of(&session.run("check", "(cell-get cell)"));
    assert_eq!(counter, "1", "观察没有把步骤重放一遍");
    session.close();
}

#[test]
fn observe_before_any_run_is_typed_rejection() {
    let session = ExperimentSession::create(config("(def x 1)")).expect("create");
    let error = session.observe().expect_err("尚无观察");
    assert!(error.to_string().contains("observation"), "{error}");
    session.close();
}

// ── 预算：取消 / 截止 / 配额 ──────────────────────────────────────

#[test]
fn cancel_stops_a_running_step() {
    let mut c = config("(def x 1)");
    c.budgets.steps = Some(100_000_000);
    let session = ExperimentSession::create(c).expect("create");
    let token = session.cancel_token();
    let canceller = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(30));
        token.store(true, Ordering::SeqCst);
    });
    let obs = session.run("runaway", "(defun spin () (spin)) (spin)");
    canceller.join().expect("canceller");
    assert_eq!(error_kind(&obs), "Cancelled", "取消是类型化结果");
    assert!(obs.run.fuel_spent > 0, "取消前的真实消耗被记录");
    assert_eq!(obs.revision, 0, "被取消的步骤不推进修订");
    // 取消后的会话仍然可用。
    let obs = session.run("after-cancel", "(+ 1 1)");
    assert_eq!(value_of(&obs), "2");
    session.close();
}

#[test]
fn deadline_bounded_step_times_out() {
    let mut c = config("(def x 1)");
    c.budgets.steps = Some(100_000_000);
    c.budgets.max_duration = Some(Duration::from_millis(300));
    let session = ExperimentSession::create(c).expect("create");
    let obs = session.run("slow", "(defun spin () (spin)) (spin)");
    assert_eq!(error_kind(&obs), "TimedOut", "步数预算与墙钟双层都在");
    session.close();
}

#[test]
fn fuel_bounded_step_stops() {
    let mut c = config("(def x 1)");
    c.budgets.steps = Some(20_000);
    c.budgets.max_duration = Some(Duration::from_secs(30));
    let session = ExperimentSession::create(c).expect("create");
    let obs = session.run("infinite", "(defun spin () (spin)) (spin)");
    assert!(
        obs.run.error.is_some(),
        "步数耗尽是失败：{:?}",
        obs.run.error
    );
    // VM 按块（FUEL_BLOCK=16）计费：计数可能越过上限至多一个块。
    assert!(
        obs.run.fuel_spent <= 20_000 + 16,
        "消耗不超过预算（块计费容差）：{}",
        obs.run.fuel_spent
    );
    session.close();
}

#[test]
fn workspace_quota_bounded() {
    let mut c = config("(def x 1)");
    c.capabilities = CapabilitySet::from_bits([Capability::FileRead, Capability::FileWrite]);
    c.workspace_quota = Some(64);
    let session = ExperimentSession::create(c).expect("create");
    let obs = session.run("small-write", "(spit \"big.txt\" \"0123456789\")");
    assert!(obs.run.error.is_none(), "{:?}", obs.run.error);
    // 70 字节替换 10 字节：越过 64 字节会话配额，写入被类型化拒绝且
    // 表不被破坏（仍是原来的 10 字节）。
    let obs = session.run("over-quota", "(spit \"big.txt\" \"0123456789012345678901234567890123456789012345678901234567890123456789\")");
    assert_eq!(error_kind(&obs), "QuotaExceeded", "工作区配额是会话级预算");
    let kept = value_of(&session.run("intact", "(slurp \"big.txt\")"));
    assert_eq!(kept, "\"0123456789\"", "被拒绝的写入不动原表");
    session.close();
}

// ── 关闭 ──────────────────────────────────────────────────────────

#[test]
fn close_rejects_subsequent_operations() {
    let session = ExperimentSession::create(config("(def x 1)")).expect("create");
    let obs = session.run("before", "(+ 1 1)");
    assert_eq!(value_of(&obs), "2");
    session.close();
    assert!(session.is_closed());
    let error = session.run("after", "(+ 1 1)");
    let message = error_message(&error);
    assert!(message.contains("closed"), "{message}");
    let error = session.observe().expect_err("close 后 observe 拒绝");
    assert!(error.to_string().contains("closed"), "{error}");
    let error = session.reset().expect_err("close 后 reset 拒绝");
    assert!(error.to_string().contains("closed"), "{error}");
    let d = session.describe();
    assert!(d.closed, "描述如实报告关闭状态");
}

#[test]
fn close_releases_workspace_state() {
    // close 之后同进程内的工作区状态随会话销毁：再次创建的会话是
    // 干净的初始环境（这是「关闭=资源释放」的可观察面）。
    let mut c = config("(def cell (make-cell 123))");
    c.capabilities = CapabilitySet::from_bits([Capability::FileWrite]);
    let session = ExperimentSession::create(c).expect("create");
    session.run("write", "(spit \"leak.txt\" \"x\")");
    session.close();

    let mut c2 = config("(def cell (make-cell 0))");
    c2.capabilities = CapabilitySet::from_bits([Capability::FileRead, Capability::FileWrite]);
    let fresh = ExperimentSession::create(c2).expect("create");
    let probe = value_of(&fresh.run("probe", "(file-exists? \"leak.txt\")"));
    assert_eq!(probe, "false", "关闭的会话不留工作区残留");
    fresh.close();
}

// ── 镜像初始环境 ──────────────────────────────────────────────────

#[test]
fn seed_image_restores_initial_environment() {
    // 真实 .zioge 容器：编码一个含单根值 42 的图，写盘，再从它创建
    // 实验会话。restore 绑定根名（无名字段时 root-0），实验在其上运行。
    let image_bytes = container_from_graph(
        &encode_graph(&[Value::Integer(42)], &ImageLimits::default()).expect("encode"),
        &ImageLimits::default(),
        "experiment contract",
    )
    .expect("container");
    let path = temp_file("image", ".zioge");
    std::fs::write(&path, &image_bytes).expect("write image");

    let mut c = config("");
    c.seed_source = None;
    c.seed_image = Some(path.clone());
    let session = ExperimentSession::create(c).expect("create from image");
    assert_eq!(session.describe().initial_environment, "seed-image");

    let obs = session.run("use-root", "(+ root-0 1)");
    assert_eq!(value_of(&obs), "43", "镜像根作为初始环境参与求值");

    // 重置回到镜像初始状态。
    session.run("mutate", "(def override 999)");
    session.reset().expect("reset");
    let obs = session.run("root-again", "(+ root-0 1)");
    assert_eq!(value_of(&obs), "43");
    let obs = session.run("override-gone", "override");
    assert_eq!(error_kind(&obs), "SymbolNotFound");
    session.close();
    let _ = std::fs::remove_file(&path);
}

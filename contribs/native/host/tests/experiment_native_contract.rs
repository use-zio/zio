//! P7-a 宿主侧实验 natives 合同（ADR-048 决定 5 / 计划 §7.3）：
//! `host/experiment-*` 把 P6-b 受限实验 runner 桥接为 Zio 可调用面，
//! **用户代码只在 runner 子进程求值，宿主进程不求值**。
//!
//! 钉住的行为面：
//!
//! - 能力门 fail-closed：`HostPolicy.experiments` 缺省 false，六个
//!   natives 全部 capability 拒绝；只有 launcher 显式授予才可用。
//! - create/run/observe/cancel/reset/close 的形状：outcome JSON 与
//!   MCP 层（langs/mcp experiment_outcome_payload）字段名一致——
//!   seed_source/seed_image/budgets/capabilities/exit_class，一个
//!   消费者可读两边。
//! - 进程隔离：handle 暴露的 runner pid ≠ 宿主 pid（用户代码不在
//!   宿主进程求值的可观察证据）。
//! - 会话语义：同一 handle 的步骤共享同一 runner 进程；观察是缓存
//!   面不是队列（重复 observe 不重放步骤——沿 P6-b runner 合同）；
//!   reset 回初始环境。
//! - 类型化失败：seed_source/seed_image 互斥、缺字段、close 后
//!   SessionDead、cancel 组 SIGKILL（另一线程可达，run 阻塞中）。
//! - 句柄不可序列化：experiment handle 是宿主侧 ZosObject，沿 secret
//!   句柄先例——进入 image save 即被类型化拒绝（P1 冻结的编码器对
//!   未知 ZOS 对象带对象路径拒绝）。

use serde_json::Value as Json;
use zio_core::bootstrap::{ModuleRoots, language_context};
use zio_core::context::EvalContext;
use zio_core::error::EvalError;
use zio_core::value::Value;
use zio_host::experiments::ExperimentHandle;
use zio_host::values;

/// 合同测试经 `ZIO_EXPERIMENT_RUNNER` 把 runner 二进制定位到 cargo
/// 构建产物（与 MCP 层同一条定位次序：环境变量优先，其次二进制旁）。
/// 测试进程内只写一次、写的都是同一个值。
static SET_RUNNER_ENV: std::sync::Once = std::sync::Once::new();

fn ensure_runner_env() {
    SET_RUNNER_ENV.call_once(|| {
        // SAFETY: 进程全局状态，Once 保证只写一次且值恒定。
        unsafe {
            std::env::set_var(
                "ZIO_EXPERIMENT_RUNNER",
                env!("CARGO_BIN_EXE_zio-experiment-runner"),
            );
        }
    });
}

fn context(experiments: bool) -> EvalContext {
    ensure_runner_env();
    let ctx = language_context(ModuleRoots::empty()).expect("language context");
    zio_host::install(
        &ctx,
        zio_host::HostPolicy {
            experiments,
            ..Default::default()
        },
    )
    .expect("host install");
    ctx
}

fn call(ctx: &EvalContext, name: &str, args: Vec<Value>) -> Result<Value, EvalError> {
    let native = ctx
        .env
        .get_fn(name)
        .unwrap_or_else(|| panic!("{name} 未安装——install 必须绑定全部六个 natives"));
    values::invoke(native, args, ctx)
}

fn json_of(value: &Value) -> Json {
    values::to_json(value).expect("outcome/spec 是受限数据，必须可 JSON 化")
}

fn handle_of(value: &Value) -> &ExperimentHandle {
    ExperimentHandle::from_value(value).expect("create 返回不透明 experiment handle")
}

fn create(ctx: &EvalContext, spec: Value) -> Value {
    call(ctx, "host/experiment-create", vec![spec]).expect("create")
}

/// 受限 spec：只含冻结契约的字段（seed_source / seed_image / budgets /
/// capabilities），键名与 MCP 层 JSON 字段名一致。
fn seed_source_spec(source: &str) -> Value {
    values::map([("seed_source", Value::String(source.into()))])
}

fn budgets_spec(source: &str, budgets: Value) -> Value {
    values::map([
        ("seed_source", Value::String(source.into())),
        ("budgets", budgets),
    ])
}

// ── 1. 能力门 fail-closed ─────────────────────────────────────────

#[test]
fn without_the_grant_all_six_natives_refuse_with_capability_denied() {
    let ctx = context(false);
    let dummy = Value::Integer(0);
    for (name, args) in [
        ("host/experiment-create", vec![Value::Nil]),
        (
            "host/experiment-run",
            vec![dummy.clone(), dummy.clone(), dummy.clone()],
        ),
        ("host/experiment-observe", vec![dummy.clone()]),
        ("host/experiment-cancel", vec![dummy.clone()]),
        ("host/experiment-reset", vec![dummy.clone()]),
        ("host/experiment-close", vec![dummy]),
    ] {
        let error =
            call(&ctx, name, args).expect_err(&format!("{name} 在未授予 experiments 时必须拒绝"));
        let text = format!("{error}");
        assert!(
            text.contains("capability-denied"),
            "{name} 的拒绝必须是 capability-denied，得到：{text}"
        );
        assert!(text.contains("experiments"), "拒绝消息指名被拒能力：{text}");
    }
}

// ── 2. create → run：Completed outcome，观察值正确 ────────────────

#[test]
fn create_then_run_returns_a_completed_outcome_with_the_observation() {
    let ctx = context(true);
    let budgets = values::map([
        ("fuel", Value::Integer(1_000_000)),
        ("max_duration_ms", Value::Integer(5_000)),
        ("max_output_bytes", Value::Integer(4096)),
    ]);
    let handle = create(&ctx, budgets_spec("(def base 40)", budgets));
    let outcome = call(
        &ctx,
        "host/experiment-run",
        vec![
            handle.clone(),
            Value::String("add".into()),
            Value::String("(+ base 2)".into()),
        ],
    )
    .expect("run");
    let json = json_of(&outcome);
    let observation = json.get("observation").expect("outcome 带观察面");
    assert_eq!(
        observation.get("value_text").and_then(Json::as_str),
        Some("42"),
        "种子定义在 runner 子进程里生效：(+ base 2) → 42"
    );
    assert_eq!(observation.get("error_kind").and_then(Json::as_str), None);
    assert_eq!(observation.get("revision").and_then(Json::as_u64), Some(1));
    let record = json.get("record").expect("outcome 带 runner 身份记录");
    assert_eq!(
        record.get("exit_class").and_then(Json::as_str),
        Some("Completed")
    );
    assert!(record.get("pid").and_then(Json::as_u64).unwrap_or(0) > 0);
    assert!(
        record.get("fuel_spent").and_then(Json::as_u64).unwrap_or(0) > 0,
        "实际消耗被记录"
    );
    let budgets_json = record.get("budgets").expect("预算如实记录");
    assert_eq!(
        budgets_json.get("fuel").and_then(Json::as_u64),
        Some(1_000_000)
    );
    assert_eq!(
        budgets_json.get("max_duration_ms").and_then(Json::as_u64),
        Some(5_000)
    );
    assert_eq!(
        budgets_json.get("max_output_bytes").and_then(Json::as_u64),
        Some(4096)
    );
    call(&ctx, "host/experiment-close", vec![handle]).expect("close");
}

// ── 3. 子进程隔离：runner pid ≠ 宿主 pid ─────────────────────────

#[test]
fn the_runner_is_a_subprocess_distinct_from_the_host_process() {
    let ctx = context(true);
    let handle = create(&ctx, seed_source_spec("(def x 1)"));
    let runner_pid = handle_of(&handle).pid();
    assert_ne!(
        runner_pid,
        std::process::id(),
        "用户代码必须在 runner 子进程求值，宿主进程不求值"
    );
    // run 的身份记录与 handle 暴露的 pid 一致（同一次会话进程）。
    let outcome = call(
        &ctx,
        "host/experiment-run",
        vec![
            handle.clone(),
            Value::String("step".into()),
            Value::String("1".into()),
        ],
    )
    .expect("run");
    let json = json_of(&outcome);
    assert_eq!(
        json.pointer("/record/pid").and_then(Json::as_u64),
        Some(runner_pid as u64),
        "身份记录的 pid 与 handle 暴露的 pid 一致"
    );
    call(&ctx, "host/experiment-close", vec![handle]).expect("close");
}

// ── 4. 步骤共享：同一 handle 的步骤共享同一会话 ──────────────────

#[test]
fn steps_share_one_session_across_runs() {
    let ctx = context(true);
    let handle = create(&ctx, seed_source_spec("(def cell (make-cell 10))"));
    let first = call(
        &ctx,
        "host/experiment-run",
        vec![
            handle.clone(),
            Value::String("bump".into()),
            Value::String("(cell-set! cell (+ (cell-get cell) 1))".into()),
        ],
    )
    .expect("run 1");
    assert_eq!(
        json_of(&first)
            .pointer("/record/exit_class")
            .and_then(Json::as_str),
        Some("Completed")
    );
    let second = call(
        &ctx,
        "host/experiment-run",
        vec![
            handle.clone(),
            Value::String("read".into()),
            Value::String("(cell-get cell)".into()),
        ],
    )
    .expect("run 2");
    assert_eq!(
        json_of(&second)
            .pointer("/observation/value_text")
            .and_then(Json::as_str),
        Some("11"),
        "同一 runner 进程 = 同一实验会话：绑定与状态跨步存续"
    );
    call(&ctx, "host/experiment-close", vec![handle]).expect("close");
}

// ── 5. 观察面：新鲜会话 observe → nil；重复 observe 不重放 ────────
//
// P6-b runner 合同（observe_on_runner_replays_nothing）钉住观察是
// 缓存面——重复 observe 返回同一观察，不重放步骤。natives 层的
// "nil" 是「尚无观察」的类型化形状（MCP 层同语义：NoObservation）。

#[test]
fn observe_is_a_cached_surface_and_a_fresh_session_observes_nil() {
    let ctx = context(true);
    let handle = create(&ctx, seed_source_spec("(def cell (make-cell 1))"));
    let fresh = call(&ctx, "host/experiment-observe", vec![handle.clone()])
        .expect("新鲜会话的 observe 是 nil，不是错误");
    assert!(
        matches!(fresh, Value::Nil),
        "尚无观察 → nil，得到 {fresh:?}"
    );

    call(
        &ctx,
        "host/experiment-run",
        vec![
            handle.clone(),
            Value::String("step".into()),
            Value::String("(cell-set! cell (+ (cell-get cell) 41)) (cell-get cell)".into()),
        ],
    )
    .expect("run");
    let first = call(&ctx, "host/experiment-observe", vec![handle.clone()]).expect("observe");
    let json = json_of(&first);
    assert_eq!(json.get("value_text").and_then(Json::as_str), Some("42"));
    // 重复 observe：同一缓存观察，步骤没有重放。
    let second = call(&ctx, "host/experiment-observe", vec![handle.clone()]).expect("observe");
    let second_json = json_of(&second);
    assert_eq!(
        second_json.get("revision").and_then(Json::as_u64),
        json.get("revision").and_then(Json::as_u64),
        "重复观察不推进修订"
    );
    let check = call(
        &ctx,
        "host/experiment-run",
        vec![
            handle.clone(),
            Value::String("check".into()),
            Value::String("(cell-get cell)".into()),
        ],
    )
    .expect("run");
    assert_eq!(
        json_of(&check)
            .pointer("/observation/value_text")
            .and_then(Json::as_str),
        Some("42"),
        "重复观察没有把步骤重放一遍"
    );
    call(&ctx, "host/experiment-close", vec![handle]).expect("close");
}

// ── 6. reset 回初始环境 ──────────────────────────────────────────

#[test]
fn reset_restores_the_initial_environment() {
    let ctx = context(true);
    let handle = create(&ctx, seed_source_spec("(def cell (make-cell 5))"));
    call(
        &ctx,
        "host/experiment-run",
        vec![
            handle.clone(),
            Value::String("mutate".into()),
            Value::String("(cell-set! cell 99)".into()),
        ],
    )
    .expect("run");
    let reset =
        call(&ctx, "host/experiment-reset", vec![handle.clone()]).expect("reset 对活会话返回 nil");
    assert!(
        matches!(reset, Value::Nil),
        "reset 返回 nil，得到 {reset:?}"
    );
    let out = call(
        &ctx,
        "host/experiment-run",
        vec![
            handle.clone(),
            Value::String("read".into()),
            Value::String("(cell-get cell)".into()),
        ],
    )
    .expect("run after reset");
    let json = json_of(&out);
    assert_eq!(
        json.pointer("/observation/value_text")
            .and_then(Json::as_str),
        Some("5"),
        "reset 后宏/定义消失，回到初始环境"
    );
    assert_eq!(
        json.pointer("/observation/revision").and_then(Json::as_u64),
        Some(1),
        "重置后修订重新计"
    );
    call(&ctx, "host/experiment-close", vec![handle]).expect("close");
}

// ── 7. close 后任何操作类型化拒绝（SessionDead 语义） ─────────────

#[test]
fn after_close_every_operation_is_a_typed_session_dead_refusal() {
    let ctx = context(true);
    let handle = create(&ctx, seed_source_spec("(def x 1)"));
    let closed =
        call(&ctx, "host/experiment-close", vec![handle.clone()]).expect("close 对活会话返回 nil");
    assert!(
        matches!(closed, Value::Nil),
        "close 返回 nil，得到 {closed:?}"
    );
    let dummy_source = Value::String("1".into());
    for (name, args) in [
        (
            "host/experiment-run",
            vec![handle.clone(), dummy_source.clone(), dummy_source.clone()],
        ),
        ("host/experiment-observe", vec![handle.clone()]),
        ("host/experiment-cancel", vec![handle.clone()]),
        ("host/experiment-reset", vec![handle.clone()]),
        ("host/experiment-close", vec![handle.clone()]),
    ] {
        let error = call(&ctx, name, args).expect_err(&format!("close 后 {name} 必须拒绝"));
        let text = format!("{error}");
        assert!(
            text.contains("resource-closed"),
            "{name} 在 close 后必须类型化拒绝，得到：{text}"
        );
        assert!(
            text.contains("SessionDead"),
            "拒绝消息带 SessionDead 语义：{text}"
        );
    }
}

// ── 8. seed_source / seed_image 互斥与缺字段 ─────────────────────

#[test]
fn seed_source_and_seed_image_are_mutually_exclusive_and_one_is_required() {
    let ctx = context(true);
    let both = values::map([
        ("seed_source", Value::String("(def x 1)".into())),
        ("seed_image", Value::String("/tmp/seed.zioge".into())),
    ]);
    let error = call(&ctx, "host/experiment-create", vec![both]).expect_err("双给必须拒绝");
    let text = format!("{error}");
    assert!(
        text.contains("invalid-input") && text.contains("mutually exclusive"),
        "双给是类型化 invalid-input，得到：{text}"
    );
    let neither = values::map([("budgets", Value::Nil)]);
    let error = call(&ctx, "host/experiment-create", vec![neither]).expect_err("缺种子必须拒绝");
    let text = format!("{error}");
    assert!(
        text.contains("invalid-input") && text.contains("seed_source"),
        "缺字段是类型化 invalid-input，得到：{text}"
    );
}

// ── 9. cancel 另一线程可达：阻塞中的 run → 结构化 Cancelled ──────

#[test]
fn cancel_from_another_thread_reaches_a_blocked_run() {
    let ctx = context(true);
    // 30s 步墙钟：给取消留出到达窗口（worker 线程 400ms 后取消）。
    let budgets = values::map([("max_duration_ms", Value::Integer(30_000))]);
    let handle = create(&ctx, budgets_spec("(def x 1)", budgets));
    let runner = handle_of(&handle)
        .runner()
        .expect("handle 经注册表暴露 runner 引用（cancel_handle 的宿主侧通道）");
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(400));
        runner.cancel_handle().cancel();
    });
    let outcome = call(
        &ctx,
        "host/experiment-run",
        vec![
            handle.clone(),
            Value::String("spin".into()),
            Value::String("(defun spin () (spin)) (spin)".into()),
        ],
    )
    .expect("run 返回结构化结果，不 panic");
    let json = json_of(&outcome);
    assert_eq!(
        json.pointer("/record/exit_class").and_then(Json::as_str),
        Some("Cancelled"),
        "阻塞中的 run 被另一线程取消 → 结构化 Cancelled：{json}"
    );
    assert_eq!(
        json.pointer("/record/signal").and_then(Json::as_i64),
        Some(9),
        "组 SIGKILL 的信号被如实记录"
    );
    // 取消即会话死亡：后续 observe 是类型化拒绝，不假装会话还活着。
    let error = call(&ctx, "host/experiment-observe", vec![handle]).expect_err("observe");
    assert!(
        format!("{error}").contains("SessionDead"),
        "取消后的会话已死：{error}"
    );
}

// ── 9b. cancel native 本体：组杀 + 会话死亡可观察 ─────────────────

#[test]
fn the_cancel_native_kills_the_group_and_the_session_stays_dead() {
    let ctx = context(true);
    let handle = create(&ctx, seed_source_spec("(def x 1)"));
    let cancelled =
        call(&ctx, "host/experiment-cancel", vec![handle.clone()]).expect("cancel 返回 nil");
    assert!(
        matches!(cancelled, Value::Nil),
        "cancel 返回 nil，得到 {cancelled:?}"
    );
    // 组已被杀：第一笔 run 观察到组死亡，结构化 Cancelled（与 P6-b
    // runner 合同一致——死亡事实可观察，不假装会话还活着）。
    let outcome = call(
        &ctx,
        "host/experiment-run",
        vec![
            handle.clone(),
            Value::String("after".into()),
            Value::String("1".into()),
        ],
    )
    .expect("run 对被杀会话返回结构化结果");
    assert_eq!(
        json_of(&outcome)
            .pointer("/record/exit_class")
            .and_then(Json::as_str),
        Some("Cancelled"),
        "取消后的 run 是结构化 Cancelled，不是 panic"
    );
    // 死亡被记录后：再 run 是 SessionDead。
    let outcome = call(
        &ctx,
        "host/experiment-run",
        vec![
            handle.clone(),
            Value::String("again".into()),
            Value::String("1".into()),
        ],
    )
    .expect("run");
    assert_eq!(
        json_of(&outcome)
            .pointer("/record/exit_class")
            .and_then(Json::as_str),
        Some("SessionDead"),
        "死亡记录后的 run 是 SessionDead"
    );
    call(&ctx, "host/experiment-close", vec![handle]).expect("close 收尸");
}

// ── 10. 句柄不可序列化：image save 类型化拒绝 ────────────────────
//
// 沿 secret 句柄先例（providers.rs SecretHandle）：experiment handle
// 是宿主侧 ZosObject，P1 冻结的镜像编码器对未知 ZOS 对象类型带对象
// 路径类型化拒绝——句柄进入 image save 即被拒绝。

#[test]
fn the_handle_is_refused_by_image_save_and_json_conversion() {
    let ctx = context(true);
    let handle = create(&ctx, seed_source_spec("(def x 1)"));
    use zio_core::image::{ImageLimits, encode_graph};
    let error = encode_graph(std::slice::from_ref(&handle), &ImageLimits::default())
        .expect_err("experiment handle 不能进 image save");
    let text = format!("{error}");
    assert!(
        text.contains("unsupported ZOS object"),
        "镜像编码器对未知宿主对象类型化拒绝：{text}"
    );
    // JSON 化同样拒绝：句柄不经过受限数据通道离开宿主。
    let error = values::to_json(&handle).expect_err("handle 不 JSON 化");
    assert!(
        format!("{error}").contains("unsupported"),
        "to_json 对句柄类型化拒绝：{error}"
    );
    call(&ctx, "host/experiment-close", vec![handle]).expect("close");
}

// ── 11. outcome 形状与 MCP 层字段名一致 ──────────────────────────

#[test]
fn outcome_field_names_match_the_mcp_payload_shape() {
    let ctx = context(true);
    let handle = create(&ctx, seed_source_spec("(def x 1)"));
    let outcome = call(
        &ctx,
        "host/experiment-run",
        vec![
            handle.clone(),
            Value::String("step".into()),
            Value::String("1".into()),
        ],
    )
    .expect("run");
    let json = json_of(&outcome);
    // MCP experiment_outcome_payload：observation + record{pid,
    // request_id, budgets, fuel_spent, exit_class, signal, detail}。
    let keys: Vec<&str> = json
        .as_object()
        .expect("outcome 是对象")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        vec!["observation", "record"],
        "outcome 顶层键与 MCP 一致"
    );
    let record = json
        .get("record")
        .and_then(Json::as_object)
        .expect("record 对象");
    for field in [
        "pid",
        "request_id",
        "budgets",
        "fuel_spent",
        "exit_class",
        "signal",
        "detail",
    ] {
        assert!(
            record.contains_key(field),
            "record 缺 MCP 字段 {field}：{record:?}"
        );
    }
    call(&ctx, "host/experiment-close", vec![handle]).expect("close");
}

// ── 12. 形状错误的类型化拒绝 ─────────────────────────────────────

#[test]
fn malformed_spec_and_arguments_are_typed_rejections() {
    let ctx = context(true);
    // budgets 字段类型错误。
    let bad_budgets = budgets_spec(
        "(def x 1)",
        values::map([("fuel", Value::String("many".into()))]),
    );
    let error = call(&ctx, "host/experiment-create", vec![bad_budgets]).expect_err("预算类型错误");
    assert!(
        format!("{error}").contains("invalid-input"),
        "预算类型错误是 invalid-input：{error}"
    );
    // run 的 name/source 必须是字符串（type error 家族，与 process
    // natives 同一参数面纪律）。
    let handle = create(&ctx, seed_source_spec("(def x 1)"));
    let error = call(
        &ctx,
        "host/experiment-run",
        vec![
            handle.clone(),
            Value::String("step".into()),
            Value::Integer(1),
        ],
    )
    .expect_err("source 类型错误");
    assert!(
        format!("{error}").contains("type error"),
        "source 类型错误是 type error：{error}"
    );
    // 不是 experiment handle 的值被类型化拒绝（沿 process handle 先例）。
    let error = call(
        &ctx,
        "host/experiment-observe",
        vec![Value::String("not-a-handle".into())],
    )
    .expect_err("非句柄值");
    assert!(
        format!("{error}").contains("expected opaque"),
        "非句柄值按不透明资源拒绝：{error}"
    );
    call(&ctx, "host/experiment-close", vec![handle]).expect("close");
}

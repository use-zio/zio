//! R-FFI-05 反向嵌入三入口的合同（13 章 FFI 用例补齐）。
//!
//! Rust 嵌入侧的三个公开入口各钉一条：①`language_context_with_io` +
//! `bootstrap::eval_source`（「run this Zio text」）；②harness
//! `Session` 的 compile/eval 信封（不可变 CapabilitySet + 预算）；
//! ③`bytecode::call_value` 直调函数值（vm::engine 的公开再导出，
//! 宿主回调桥——FIX-CONC-1 修复用的同一入口，编译函数走 VM）。

use std::path::PathBuf;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::bytecode;
use zio_core::error::EvalError;
use zio_core::harness::{Budgets, CapabilitySet, ModuleSession, Session, SessionDefaults};
use zio_core::io::BufferIoHost;
use zio_core::value::Value;

/// 入口①：language_context_with_io 装配完整上下文，eval_source 逐
/// 顶层 form 求值返回最后值；嵌入者的 IoHost 决定 I/O 面（不经 CLI）。
#[test]
fn entry_one_language_context_with_io_runs_zio_text() {
    let io = Arc::new(BufferIoHost::new());
    let roots = ModuleRoots::new_with_io(vec![PathBuf::from("/contracts")], io.as_ref())
        .expect("virtual module root");
    let ctx = bootstrap::language_context_with_io(roots, io.clone()).expect("language context");
    let value = bootstrap::eval_source(&ctx, "embed", "(defun add (a b) (+ a b)) (add 20 22)")
        .expect("eval_source must run the text");
    assert_eq!(value, Value::Integer(42));
    // 嵌入者捕获 I/O：print 落在自己的 IoHost，不进宿主 stdout。
    bootstrap::eval_source(&ctx, "embed-print", "(println \"from-embed\")").unwrap();
    assert!(io.get_output().contains("from-embed"));
}

/// 入口②：Session 信封——compile 只编译出模块产物（不执行），eval
/// 运行自含程序返回值；能力集由 launcher 给定且会话内不可变。
#[test]
fn entry_two_session_compile_then_eval() {
    let session = Session::new(CapabilitySet::empty(), SessionDefaults::default());
    let compiled = session.compile("probe", "(defun sq (x) (* x x)) (sq 7)");
    assert!(
        compiled.module.is_some() && compiled.errors.is_empty(),
        "compile 应成功且无错误诊断: {:?}",
        compiled.errors
    );
    // compile 不执行（Session 的 eval 是独立运行面），eval 跑自含程序。
    let run = session.eval("use", "(defun sq (x) (* x x)) (sq 7)");
    assert!(
        run.error.is_none() && run.value.is_some(),
        "eval 应产生值: {:?}",
        run.error
    );
    assert_eq!(run.value.unwrap(), Value::Integer(49));
}

/// 入口③：call_value 直调函数值——解释函数与编译函数都能从宿主侧
/// 直调；编译函数经 invoke_function 上 VM（body 为 Nil 不再是坑）。
#[test]
fn entry_three_call_value_invokes_function_values() {
    let io = Arc::new(BufferIoHost::new());
    let roots = ModuleRoots::new_with_io(vec![PathBuf::from("/contracts")], io.as_ref())
        .expect("virtual module root");
    let ctx = bootstrap::language_context_with_io(roots, io).expect("language context");
    // 解释面函数：用 #' 从函数槽取出函数值。
    bootstrap::eval_source(&ctx, "mk", "(defun inc (x) (+ x 1))").unwrap();
    let f = bootstrap::eval_source(&ctx, "name", "#'inc").expect("inc binding");
    let value = zio_core::bytecode::call_value(f, vec![Value::Integer(41)], &ctx)
        .expect("call_value must invoke the interpreted fn");
    assert_eq!(value, Value::Integer(42));
    // 编译面函数：compile_source 编译一个返回函数值的模块再直调
    let module = zio_core::bytecode::compile_source(&ctx, "mk-compiled", "(fn (x) (* x 2))")
        .and_then(|m| zio_core::bytecode::execute_module(&ctx, &m))
        .expect("compiled factory");
    let value = zio_core::bytecode::call_value(module, vec![Value::Integer(21)], &ctx)
        .expect("call_value must invoke the compiled fn through the VM");
    assert_eq!(value, Value::Integer(42));
}

/// The `.zioc` fixture is compiled once in an independent language
/// context: the artifact is portable text, and every Session below
/// restores it explicitly (no CLI, no file, no generated eval string).
const EMBED_ARTIFACT_SOURCE: &str = r#"
(module embed/demo (export [add read-host loop-forever]))
(defun add (a b) (+ a b))
(defun hidden (x) x)
(defun read-host () (slurp "/etc/hostname"))
(defun loop-forever () (loop-forever))
"#;

fn artifact_text() -> &'static str {
    static ARTIFACT: LazyLock<String> = LazyLock::new(|| {
        let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("compiler context");
        let module = bytecode::compile_source(&ctx, "embed-demo.zio", EMBED_ARTIFACT_SOURCE)
            .expect("compile artifact");
        let text = bytecode::serialize_module(&module).expect("serialize artifact");
        let restored = bytecode::deserialize_module(&text).expect("restore artifact");
        assert_eq!(
            bytecode::serialize_module(&restored).expect("re-serialize"),
            text,
            "the wire form must round-trip byte-for-byte"
        );
        text
    });
    &ARTIFACT
}

fn session() -> Session {
    Session::new(CapabilitySet::empty(), SessionDefaults::default())
}

/// 入口④：Rust 宿主显式供入 `.zioc` 文本或字节，Session 在独立上下文
/// 中执行模块入口并按模块声明表直调导出；调用走 VM 的 `call_value`
/// 宿主桥，不是 CLI，也不是拼出来的 eval 字符串。
#[test]
fn entry_four_session_calls_a_declared_artifact_export() {
    let text = artifact_text();
    let session = session();

    let from_text = session.call_export(
        text,
        "embed.demo",
        "add",
        vec![Value::Integer(20), Value::Integer(22)],
    );
    assert_eq!(
        from_text.error, None,
        "text artifact: {:?}",
        from_text.error
    );
    assert_eq!(from_text.value, Some(Value::Integer(42)));

    let from_bytes = session.call_export(
        text.as_bytes(),
        "embed/demo",
        "add",
        vec![Value::Integer(1), Value::Integer(2)],
    );
    assert_eq!(
        from_bytes.error, None,
        "byte artifact: {:?}",
        from_bytes.error
    );
    assert_eq!(from_bytes.value, Some(Value::Integer(3)));
}

/// 独立上下文自带 `zio/core` 预置模块；无模块制品不得把预置导出
/// 冒充成自己的导出，否则宿主会调到 bootstrap 绑定而不是制品代码。
#[test]
fn call_export_never_presents_bootstrap_exports_as_artifact_exports() {
    static PLAIN: LazyLock<String> = LazyLock::new(|| {
        let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("compiler context");
        let module =
            bytecode::compile_source(&ctx, "plain.zio", "(defun local () 1)").expect("compile");
        bytecode::serialize_module(&module).expect("serialize")
    });
    let session = session();
    let result = session.call_export(&*PLAIN, "zio/core", "identity", vec![Value::Integer(1)]);
    match result.error {
        Some(EvalError::Custom(message, _)) => {
            assert!(message.contains("declares no module zio.core"), "{message}");
        }
        other => panic!("the bootstrap module must not be selectable, got {other:?}"),
    }
    assert!(result.value.is_none());
}

/// 只认模块的声明导出：模块私有的 `hidden` 与未声明的模块都被拒绝，
/// 拒绝之后同一会话仍可继续调用合法导出。
#[test]
fn call_export_refuses_private_exports_and_recovers() {
    let text = artifact_text();
    let session = session();

    let hidden = session.call_export(text, "embed.demo", "hidden", vec![Value::Integer(1)]);
    match hidden.error {
        Some(EvalError::Custom(message, _)) => {
            assert!(message.contains("does not declare hidden"), "{message}");
        }
        other => panic!("a private binding must be refused, got {other:?}"),
    }
    assert!(hidden.value.is_none());

    let missing = session.call_export(text, "embed.nope", "add", vec![]);
    match missing.error {
        Some(EvalError::Custom(message, _)) => {
            assert!(
                message.contains("declares no module embed.nope"),
                "{message}"
            );
        }
        other => panic!("an unknown module must be refused, got {other:?}"),
    }

    let ok = session.call_export(
        text,
        "embed.demo",
        "add",
        vec![Value::Integer(2), Value::Integer(3)],
    );
    assert_eq!(
        ok.error, None,
        "session must survive a refusal: {:?}",
        ok.error
    );
    assert_eq!(ok.value, Some(Value::Integer(5)));
}

/// 参数由宿主按 Value 显式给出，VM 的既有绑定点报类型化错误：参数个数
/// 与类型都不被吞掉，且错误不污染会话。
#[test]
fn call_export_reports_arity_and_type_errors() {
    let text = artifact_text();
    let session = session();

    let short = session.call_export(text, "embed.demo", "add", vec![Value::Integer(1)]);
    match short.error {
        Some(EvalError::WrongArgCount {
            expected: 2,
            got: 1,
            ..
        }) => {}
        other => panic!("wrong arity must stay typed, got {other:?}"),
    }

    let mistyped = session.call_export(
        text,
        "embed.demo",
        "add",
        vec![Value::String("one".into()), Value::Integer(2)],
    );
    assert!(
        matches!(mistyped.error, Some(EvalError::TypeError { .. })),
        "a mistyped argument must surface its type error, got {:?}",
        mistyped.error
    );

    let ok = session.call_export(
        text,
        "embed.demo",
        "add",
        vec![Value::Integer(40), Value::Integer(2)],
    );
    assert_eq!(
        ok.error, None,
        "errors must not poison the session: {:?}",
        ok.error
    );
    assert_eq!(ok.value, Some(Value::Integer(42)));
}

/// 一次调用复用 eval 的整条运行路径：空授权会拦下 `slurp`，墙钟预算
/// 会中止死循环，取消在边界被消费；三种结果之后同一会话仍能继续。
#[test]
fn call_export_shares_grants_budgets_and_cancellation() {
    let text = artifact_text();
    let defaults = SessionDefaults::with_budgets(Budgets {
        max_duration: Some(Duration::from_millis(50)),
        ..Default::default()
    });
    let session = Session::new(CapabilitySet::empty(), defaults);

    let denied = session.call_export(text, "embed.demo", "read-host", vec![]);
    match denied.error {
        Some(EvalError::CapabilityDenied { capability, .. }) => {
            assert_eq!(capability, "FileRead");
        }
        other => panic!("empty default grants must deny FileRead, got {other:?}"),
    }
    assert!(denied.capabilities.is_empty());

    let burned = session.call_export(text, "embed.demo", "loop-forever", vec![]);
    match burned.error {
        Some(EvalError::TimedOut { .. }) => {}
        other => panic!("the session deadline must interrupt the loop, got {other:?}"),
    }
    assert!(
        !session.is_poisoned(),
        "a budget abort is not a poison event"
    );

    session.cancel();
    let cancelled = session.call_export(
        text,
        "embed.demo",
        "add",
        vec![Value::Integer(1), Value::Integer(2)],
    );
    assert!(
        matches!(
            cancelled.error,
            Some(EvalError::Cancelled { fuel_spent: 0, .. })
        ),
        "a pending cancel must be consumed at the boundary, got {:?}",
        cancelled.error
    );

    let ok = session.call_export(
        text,
        "embed.demo",
        "add",
        vec![Value::Integer(2), Value::Integer(3)],
    );
    assert_eq!(
        ok.error, None,
        "the cancel token must not stick: {:?}",
        ok.error
    );
    assert_eq!(ok.value, Some(Value::Integer(5)));
}

// ── ADR-094 §1 Rust face: the persistent module session ───────────────
//
// `Session` runs every operation in a fresh context. `ModuleSession`
// keeps one context alive, so a loaded module's cells and envs survive
// across calls while each operation still gets its own budget. The C ABI
// is a proposal, so this is the only new entry point in this slice.

fn compile_artifact(file: &str, source: &str) -> String {
    let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("compiler context");
    let module = bytecode::compile_source(&ctx, file, source).expect("compile artifact");
    bytecode::serialize_module(&module).expect("serialize artifact")
}

/// A stateful module: the counter cell survives across calls only if the
/// session keeps one context alive. `spin` and `via-sort` are the budget
/// probes (`via-sort` re-enters the VM from the native `sort` callback);
/// `capture`/`resume` are the cross-operation continuation probe.
const STATE_SOURCE: &str = r#"
(module embed/state (export [bump read add spin via-sort capture resume]))
(def counter (make-cell 0))
(defun bump () (cell-set! counter (+ (cell-get counter) 1)))
(defun read () (cell-get counter))
(defun add (a b) (+ a b))
(defun spin () (spin))
(defun via-sort () (sort (fn (a b) (spin)) [2 1]))
(def saved (make-cell nil))
(defun capture () (call-cc (fn (k) (do (cell-set! saved k) :captured))))
(defun resume () (call (cell-get saved) :again))
(defun hidden () :private)
"#;

fn state_artifact() -> &'static str {
    static ARTIFACT: LazyLock<String> =
        LazyLock::new(|| compile_artifact("embed-state.zio", STATE_SOURCE));
    &ARTIFACT
}

/// Registers `embed.partial`, then fails: the registration must be
/// rolled back, not left visible.
const PARTIAL_FAILS_SOURCE: &str = r#"
(module embed/partial (export [ok]))
(defun ok () :never)
(error "after module")
"#;

const PARTIAL_OK_SOURCE: &str = r#"
(module embed/partial (export [ok]))
(defun ok () :ok)
"#;

fn partial_fails_artifact() -> &'static str {
    static ARTIFACT: LazyLock<String> =
        LazyLock::new(|| compile_artifact("embed-partial-fails.zio", PARTIAL_FAILS_SOURCE));
    &ARTIFACT
}

fn partial_ok_artifact() -> &'static str {
    static ARTIFACT: LazyLock<String> =
        LazyLock::new(|| compile_artifact("embed-partial-ok.zio", PARTIAL_OK_SOURCE));
    &ARTIFACT
}

/// Declares the same module name with a different body, then fails.
const RELOAD_BROKEN_SOURCE: &str = r#"
(module embed/state (export [add]))
(defun add (a b) (* a b))
(error "reload failed")
"#;

fn reload_broken_artifact() -> &'static str {
    static ARTIFACT: LazyLock<String> =
        LazyLock::new(|| compile_artifact("embed-state-broken.zio", RELOAD_BROKEN_SOURCE));
    &ARTIFACT
}

fn module_session() -> ModuleSession {
    ModuleSession::new(CapabilitySet::empty(), SessionDefaults::default())
        .expect("module session context")
}

fn bounded_session(fuel: u64) -> ModuleSession {
    ModuleSession::new(
        CapabilitySet::empty(),
        SessionDefaults::with_budgets(Budgets {
            fuel: Some(fuel),
            max_duration: Some(Duration::from_secs(2)),
            ..Default::default()
        }),
    )
    .expect("module session context")
}

#[test]
fn module_session_loads_and_keeps_module_state_across_calls() {
    let session = module_session();
    let loaded = session.load(state_artifact(), "embed.state");
    assert!(loaded.error.is_none(), "load: {:?}", loaded.error);
    assert_eq!(loaded.module.as_deref(), Some("embed.state"));
    assert!(
        loaded.exports.iter().any(|e| e == "bump"),
        "declared exports: {:?}",
        loaded.exports
    );

    let add = session.call(
        "embed.state",
        "add",
        vec![Value::Integer(20), Value::Integer(22)],
    );
    assert_eq!(add.error, None);
    assert_eq!(add.value, Some(Value::Integer(42)));

    // The cell lives in the retained context: the third call observes
    // both writes, which a fresh-context run could not.
    assert_eq!(
        session.call("embed.state", "bump", vec![]).value,
        Some(Value::Integer(1))
    );
    assert_eq!(
        session.call("embed.state", "bump", vec![]).value,
        Some(Value::Integer(2))
    );
    assert_eq!(
        session.call("embed.state", "read", vec![]).value,
        Some(Value::Integer(2))
    );
}

#[test]
fn module_session_failed_load_commits_nothing() {
    let session = module_session();
    session.load(state_artifact(), "embed.state");

    let failed = session.load(partial_fails_artifact(), "embed.partial");
    assert!(failed.error.is_some(), "the body error must fail the load");
    assert!(
        !session
            .loaded_modules()
            .iter()
            .any(|m| m == "embed.partial")
    );

    // The rollback freed the name: a good module with the same name now
    // loads, which it could not if the failed registration were still in
    // the module table (re-registration is refused by name).
    let retry = session.load(partial_ok_artifact(), "embed.partial");
    assert!(
        retry.error.is_none(),
        "a rolled-back load frees the name: {:?}",
        retry.error
    );

    // The earlier module is untouched and still callable.
    assert_eq!(
        session
            .call(
                "embed.state",
                "add",
                vec![Value::Integer(1), Value::Integer(2)]
            )
            .value,
        Some(Value::Integer(3))
    );
}

#[test]
fn module_session_refuses_reload_and_private_exports() {
    let session = module_session();
    session.load(state_artifact(), "embed.state");

    let reload = session.load(reload_broken_artifact(), "embed.state");
    assert!(reload.error.is_some(), "a same-name reload is refused");
    // The visible binding is still the first load: sum, not product.
    assert_eq!(
        session
            .call(
                "embed.state",
                "add",
                vec![Value::Integer(2), Value::Integer(3)]
            )
            .value,
        Some(Value::Integer(5))
    );

    // A module-owned but undeclared binding is never reachable.
    assert!(
        session
            .call("embed.state", "hidden", vec![])
            .error
            .is_some()
    );

    // A module this session never loaded is refused by name, even when
    // the fresh context carries a bootstrap prelude.
    let unloaded = session.call("embed.other", "add", vec![]);
    assert!(
        matches!(&unloaded.error, Some(EvalError::Custom(m, _)) if m.contains("module-session-unloaded")),
        "{:?}",
        unloaded.error
    );
}

#[test]
fn module_sessions_are_isolated() {
    let a = module_session();
    let b = module_session();
    a.load(state_artifact(), "embed.state");
    a.call("embed.state", "bump", vec![]);
    a.call("embed.state", "bump", vec![]);
    assert_eq!(
        a.call("embed.state", "read", vec![]).value,
        Some(Value::Integer(2))
    );

    // B sees neither A's module table nor A's state.
    assert!(b.call("embed.state", "read", vec![]).error.is_some());
    b.load(state_artifact(), "embed.state");
    assert_eq!(
        b.call("embed.state", "read", vec![]).value,
        Some(Value::Integer(0))
    );
}

#[test]
fn module_session_defaults_to_zero_grants() {
    let session = module_session();
    session.load(artifact_text(), "embed.demo");
    let denied = session.call("embed.demo", "read-host", vec![]);
    assert!(
        matches!(&denied.error, Some(EvalError::CapabilityDenied { .. })),
        "an unconfigured session grants nothing: {:?}",
        denied.error
    );
}

#[test]
fn module_session_budget_is_per_operation() {
    let session = bounded_session(2_000);
    session.load(artifact_text(), "embed.demo");

    let first = session.call("embed.demo", "loop-forever", vec![]);
    let second = session.call("embed.demo", "loop-forever", vec![]);
    for (which, run) in [("first", &first), ("second", &second)] {
        let message = format!("{:?}", run.error);
        assert!(
            message.contains("step ceiling") || message.contains("step limit"),
            "{which} run must stop on its own fuel, not a lifted ceiling or the deadline: {message}"
        );
        assert!(
            run.fuel_spent > 0,
            "{which} run must have actually executed: {run:?}"
        );
    }

    // Exhausting fuel twice does not poison the retained context.
    assert_eq!(
        session
            .call(
                "embed.demo",
                "add",
                vec![Value::Integer(20), Value::Integer(22)]
            )
            .value,
        Some(Value::Integer(42))
    );
}

#[test]
fn module_session_native_callback_shares_the_operation_budget() {
    let session = bounded_session(2_000);
    session.load(state_artifact(), "embed.state");
    let run = session.call("embed.state", "via-sort", vec![]);
    let message = format!("{:?}", run.error);
    // `sort` is a native that re-enters the VM through `eval::apply`; the
    // fuel is still the operation's, so the loop inside the callback
    // stops on the step ceiling instead of resetting and running on to
    // the wall-clock deadline.
    assert!(
        message.contains("step ceiling") || message.contains("step limit"),
        "a host callback must not reset the operation's fuel: {message}"
    );
}

#[test]
fn module_session_cross_operation_continuation_is_refused() {
    let session = module_session();
    session.load(state_artifact(), "embed.state");
    let captured = session.call("embed.state", "capture", vec![]);
    assert_eq!(captured.error, None, "capture: {:?}", captured.error);

    let resumed = session.call("embed.state", "resume", vec![]);
    let error = resumed
        .error
        .expect("a continuation from an earlier operation must be refused");
    assert!(
        !format!("{error}").is_empty(),
        "the refusal must be a typed error"
    );

    // The refusal does not poison the retained context.
    assert_eq!(
        session.call("embed.state", "read", vec![]).value,
        Some(Value::Integer(0))
    );
}

#[test]
fn module_session_close_drops_the_context() {
    let session = module_session();
    session.load(state_artifact(), "embed.state");
    let value = session
        .call(
            "embed.state",
            "add",
            vec![Value::Integer(1), Value::Integer(2)],
        )
        .value
        .expect("add");

    assert!(session.close(), "close drops the retained context");
    assert!(session.is_closed());
    assert!(
        session.loaded_modules().is_empty(),
        "close drops the module table"
    );
    // A value handed to the host keeps its own heap alive: the Gc handle
    // outlives the context that created it.
    assert_eq!(value, Value::Integer(3));

    let after = session.call(
        "embed.state",
        "add",
        vec![Value::Integer(1), Value::Integer(2)],
    );
    assert!(
        matches!(&after.error, Some(EvalError::Custom(m, _)) if m.contains("module-session-closed")),
        "{:?}",
        after.error
    );
    assert!(session.close(), "a second close is a no-op success");
}

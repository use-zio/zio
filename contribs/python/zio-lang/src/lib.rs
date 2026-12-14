//! Python 反向绑定 crate（pyo3）：让 Python 侧 `import zio` 求值 zio 代码。
//!
//! 公开面与 wasm 嵌入面（`langs/core/src/wasm.rs` 的 `ZioSession`）对齐，
//! 基座不同：这里直接持有**同一个** `EvalContext` 跨 `eval` 复用，所以
//! `defun` / `defvar` 等顶层定义跨调用保留；`zio_core::harness::Session`
//! 是"每次 run 一个全新 context"的执行契约面，不满足持久会话语义，
//! 故只复用它公开的能力门（`CapabilitySet::empty()` +
//! `CapabilityEnforcingIoHost`）做 fail-closed。
//!
//! 安全默认：`ModuleRoots::empty()`（require 只认内联 module 形式）+
//! 空能力集（`slurp` / `load` / 写文件一律 `capability-denied`），
//! 不授予任何文件、网络或 stdin 能力。
//!
//! 线程模型：`EvalContext` 内含 `Rc` / `RefCell`，不是 `Send`——
//! `Session` 因此声明为 `#[pyclass(unsendable)]`，只能在创建它的线程
//! 上使用（跨线程访问会被 pyo3 拒绝）；单线程 REPL / 脚本驱动是它的
//! 设计场景。
//!
//! 构建形态：rlib（`cargo test` 直测）+ cdylib（maturin 打包成
//! Python 扩展模块 `zio`）。`extension-module` 是显式 feature，
//! default 不开——扩展形态不链接 libpython，测试形态由
//! dev-dependencies 的 `auto-initialize` 起解释器。

use std::io::Write as _;
use std::sync::Arc;

use parking_lot::Mutex;
use pyo3::exceptions::PyException;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList};

use zio_core::bootstrap::{ModuleRoots, language_context_with_io};
use zio_core::error::EvalError;
use zio_core::harness::{CapabilityEnforcingIoHost, CapabilitySet};
use zio_core::io::{BufferIoHost, IoHost};

// 求值失败的 Python 侧异常：消息是 EvalError 的 Display 文本
// （含 span 位置后缀），与 CLI / harness 信封里看到的一致。
pyo3::create_exception!(
    zio,
    ZioError,
    PyException,
    "Zio 求值失败（EvalError 文本）。语法错误、运行时错误、能力拒绝都落在这一个异常类型上。"
);

/// EvalError → PyErr：文本直传，分类信息留在消息里（与 wasm 的
/// js_error / `EvalError::into_eval` 同一形状，不做类型爆炸）。
fn zio_error(error: EvalError) -> PyErr {
    ZioError::new_err(error.to_string())
}

// ── fail-closed 的会话 I/O 面 ─────────────────────────────────────

/// 内部捕获缓冲：`print` 攒 pending，`println` 断行（与 harness 的
/// `BudgetedIoHost` 同一语义——结尾无换行的 print 单独成行）。
#[derive(Default)]
struct CaptureBuffer {
    pending: String,
    lines: Vec<String>,
}

/// 会话 I/O 主机：
///
/// - `print` / `println`：平时直写进程 stdout（对齐 CLI 与 wasm 的
///   console 镜像行为）；`eval_capture` 期间改为入捕获缓冲，绝不外漏。
/// - 其余 IoHost 表面一律委托给空能力集的 [`CapabilityEnforcingIoHost`]，
///   内层 [`BufferIoHost`] 兜底：无真实文件系统、无 CWD、无 stdin。
struct SessionIoHost {
    capture: Mutex<Option<CaptureBuffer>>,
    gated: CapabilityEnforcingIoHost,
}

impl SessionIoHost {
    /// 空能力集 + 空 BufferIoHost：文件读写全是 `CapabilityDenied`，
    /// 连虚拟文件都是空的。
    fn new() -> Self {
        let substrate: Arc<dyn IoHost> = Arc::new(BufferIoHost::new());
        SessionIoHost {
            capture: Mutex::new(None),
            gated: CapabilityEnforcingIoHost::new(substrate, CapabilitySet::empty()),
        }
    }

    fn begin_capture(&self) {
        *self.capture.lock() = Some(CaptureBuffer::default());
    }

    fn end_capture(&self) -> Vec<String> {
        match self.capture.lock().take() {
            Some(mut buffer) => {
                if !buffer.pending.is_empty() {
                    buffer.lines.push(std::mem::take(&mut buffer.pending));
                }
                buffer.lines
            }
            None => Vec::new(),
        }
    }

    fn write_stdout(message: &str) {
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(message.as_bytes());
        let _ = out.flush();
    }
}

impl IoHost for SessionIoHost {
    fn print(&self, msg: &str) -> Result<(), EvalError> {
        let mut capture = self.capture.lock();
        if let Some(buffer) = capture.as_mut() {
            buffer.pending.push_str(msg);
            return Ok(());
        }
        drop(capture);
        Self::write_stdout(msg);
        Ok(())
    }

    fn println(&self, msg: &str) -> Result<(), EvalError> {
        let mut capture = self.capture.lock();
        if let Some(buffer) = capture.as_mut() {
            buffer.pending.push_str(msg);
            buffer.lines.push(std::mem::take(&mut buffer.pending));
            return Ok(());
        }
        drop(capture);
        Self::write_stdout(msg);
        Self::write_stdout("\n");
        Ok(())
    }

    // 下面全部 fail-closed：能被拒绝的被能力门拒绝，查询类交给
    // 空 BufferIoHost 的虚拟回答。
    fn read_line(&self) -> Result<String, EvalError> {
        self.gated.read_line()
    }

    fn current_dir(&self) -> Result<String, EvalError> {
        self.gated.current_dir()
    }

    fn read_file(&self, path: &str) -> Result<String, EvalError> {
        self.gated.read_file(path)
    }

    fn write_file(&self, path: &str, data: &str) -> Result<(), EvalError> {
        self.gated.write_file(path, data)
    }

    fn file_exists(&self, path: &str) -> Result<bool, EvalError> {
        self.gated.file_exists(path)
    }

    fn canonicalize_path(&self, path: &str) -> Result<String, EvalError> {
        self.gated.canonicalize_path(path)
    }

    fn is_directory(&self, path: &str) -> Result<bool, EvalError> {
        self.gated.is_directory(path)
    }
}

// ── Rust 内核（`cargo test` 直测，不经过 pyo3）────────────────────

/// 一次 `eval_capture` 的信封，与 harness `RunResult` 的三件套对齐：
/// 成功时 `value` 是 repr、`error` 为 `None`；失败时 `value` 为 `None`、
/// `error` 携带 EvalError 文本。两种情况下 `output` 都是本次求值
/// `print` / `println` 产生的行。
struct CapturedRun {
    value: Option<String>,
    output: Vec<String>,
    error: Option<String>,
}

/// Session 的 Rust 内核：单一 `EvalContext` + fail-closed I/O 面。
struct SessionCore {
    ctx: zio_core::context::EvalContext,
    host: Arc<SessionIoHost>,
}

/// 传给 `run_source` 的源名，进 SourceMap——求值错误的 span 文本里
/// 会带这个名字，与 wasm 的 `<browser>` 同一惯例。
const SESSION_SOURCE_NAME: &str = "<python>";

impl SessionCore {
    /// 装配一个全新上下文：嵌入式 stdlib + 空模块根 + fail-closed I/O。
    fn new() -> Result<Self, EvalError> {
        let host = Arc::new(SessionIoHost::new());
        let io: Arc<dyn IoHost> = host.clone();
        let ctx = language_context_with_io(ModuleRoots::empty(), io)?;
        Ok(SessionCore { ctx, host })
    }

    /// 求值并返回最后一个值的 repr。状态（顶层定义、模块表）留在
    /// 同一 context 上，跨调用保留。
    fn eval(&self, source: &str) -> Result<String, EvalError> {
        zio_core::bytecode::run_source(&self.ctx, SESSION_SOURCE_NAME, source)
            .map(|value| value.to_string())
    }

    /// 求值并捕获本次求值的输出。捕获期间 print/println 不落 stdout。
    fn eval_capture(&self, source: &str) -> CapturedRun {
        self.host.begin_capture();
        let result = zio_core::bytecode::run_source(&self.ctx, SESSION_SOURCE_NAME, source);
        let output = self.host.end_capture();
        match result {
            Ok(value) => CapturedRun {
                value: Some(value.to_string()),
                output,
                error: None,
            },
            Err(error) => CapturedRun {
                value: None,
                output,
                error: Some(error.to_string()),
            },
        }
    }

    /// 丢弃当前 context，重新装配。全部状态清零，能力面不变。
    fn reset(&mut self) -> Result<(), EvalError> {
        *self = SessionCore::new()?;
        Ok(())
    }
}

// ── Python 面 ─────────────────────────────────────────────────────

/// 持久会话：一个 `EvalContext` 贯穿生命周期，顶层定义跨 eval 保留。
///
/// 只能在创建它的线程上使用（内部状态非 Send，pyo3 强制同线程访问）；
/// 跨线程共享请自行用队列把源码交给会话线程。零能力 fail-closed：
/// 无文件、无网络、无 stdin；没有文件装载面，因此也没有模块（module 头不可用）。
#[pyclass(unsendable)]
struct Session {
    core: SessionCore,
}

#[pymethods]
impl Session {
    /// 装配新会话（嵌入式 stdlib 自动就绪）。
    #[new]
    fn new() -> PyResult<Self> {
        let core = SessionCore::new().map_err(zio_error)?;
        Ok(Session { core })
    }

    /// 求值一段 zio 源码，返回最后一个值的 repr（字符串读作带引号的
    /// 字面量）。求值失败抛 `ZioError`，消息即 EvalError 文本。
    fn eval(&self, source: &str) -> PyResult<String> {
        self.core.eval(source).map_err(zio_error)
    }

    /// 求值并捕获输出，返回 dict：
    /// - `value`: 最后一个值的 repr，失败时为 None
    /// - `output`: 本次求值 print/println 的行列表（分次调用互不串扰）
    /// - `error`: EvalError 文本或 None
    ///
    /// 与 wasm `eval_capture` 同构；错误以数据返回而不抛异常，
    /// 便于 REPL / 笔记本场景展示。
    fn eval_capture(&self, source: &str, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let captured = self.core.eval_capture(source);
        let dict = PyDict::new(py);
        dict.set_item("value", captured.value)?;
        dict.set_item("output", PyList::new(py, captured.output)?)?;
        dict.set_item("error", captured.error)?;
        Ok(dict.into_any().unbind())
    }

    /// 重置会话：丢弃全部定义，重新装配 stdlib。能力面不变
    /// （依旧零能力）。
    fn reset(&mut self) -> PyResult<()> {
        self.core.reset().map_err(zio_error)
    }
}

/// 一次性求值：每次调用新建上下文（重新装配 stdlib），求完即弃——
/// 两次调用之间没有任何状态。输出（print/println）直写进程 stdout。
/// 求值失败抛 `ZioError`。
#[pyfunction]
fn eval(source: &str) -> PyResult<String> {
    let core = SessionCore::new().map_err(zio_error)?;
    core.eval(source).map_err(zio_error)
}

/// Python 模块 `zio`：`eval`、`Session`、`ZioError`。
#[pymodule]
fn zio(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add("ZioError", module.py().get_type::<ZioError>())?;
    module.add_function(wrap_pyfunction!(eval, module)?)?;
    module.add_class::<Session>()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── Rust 内核（无解释器参与）────────────────────────────────

    #[test]
    fn eval_returns_last_value_repr() {
        let core = SessionCore::new().unwrap();
        assert_eq!(core.eval("(+ 1 2)").unwrap(), "3");
        assert_eq!(core.eval(r#""hi""#).unwrap(), r#""hi""#);
    }

    #[test]
    fn eval_error_carries_message_and_span_location() {
        let core = SessionCore::new().unwrap();
        let error = core.eval("\n  (symbol-that-does-not-exist)").unwrap_err();
        let text = error.to_string();
        assert!(text.contains("symbol not found"), "unexpected: {text}");
        // 源名进 SourceMap 供 span 解析，错误文本带行/列上下文
        // （Display 约定：`... at line L, col C`）。
        assert!(
            text.contains("at line"),
            "error text lacks span context: {text}"
        );
    }

    #[test]
    fn eval_capture_collects_output_lines() {
        let core = SessionCore::new().unwrap();
        let run = core.eval_capture(r#"(println "hi")(print "tail-")(println "noeol") 7"#);
        assert_eq!(run.value.as_deref(), Some("7"));
        assert_eq!(run.error, None);
        assert_eq!(run.output, vec!["hi".to_string(), "tail-noeol".to_string()]);
    }

    #[test]
    fn eval_capture_reports_error_as_data_and_keeps_output() {
        let core = SessionCore::new().unwrap();
        // 运行期错误（不是 parse 错误——parse 在求值前整体失败，输出
        // 就一行都不会有了）：前一条 println 的产出保留在信封里。
        let run = core.eval_capture(r#"(println "before")(call-some-missing-fn)"#);
        assert_eq!(run.value, None);
        assert_eq!(run.output, vec!["before".to_string()]);
        let error = run.error.unwrap();
        assert!(
            error.contains("undefined function") || error.contains("symbol not found"),
            "unexpected error text: {error}"
        );
    }

    #[test]
    fn state_persists_across_evals() {
        let core = SessionCore::new().unwrap();
        core.eval("(defun f (x) (* x 2))").unwrap();
        assert_eq!(core.eval("(f 21)").unwrap(), "42");
        core.eval("(defvar answer 42)").unwrap();
        assert_eq!(core.eval("answer").unwrap(), "42");
    }

    #[test]
    fn reset_clears_definitions() {
        let mut core = SessionCore::new().unwrap();
        core.eval("(defvar answer 42)").unwrap();
        assert_eq!(core.eval("answer").unwrap(), "42");
        core.reset().unwrap();
        let error = core.eval("answer").unwrap_err();
        assert!(error.to_string().contains("symbol not found"));
    }

    #[test]
    fn module_roots_empty_blocks_require() {
        let core = SessionCore::new().unwrap();
        let error = core.eval("(require [nonexistent/module])").unwrap_err();
        assert!(error.to_string().contains("module not found"));
    }

    #[test]
    fn file_access_is_capability_denied() {
        let core = SessionCore::new().unwrap();
        let error = core.eval(r#"(slurp "/etc/hostname")"#).unwrap_err();
        assert!(error.to_string().contains("capability-denied: FileRead"));
    }

    #[test]
    fn one_shot_eval_is_stateless() {
        let core = SessionCore::new().unwrap();
        core.eval("(defvar answer 42)").unwrap();
        let fresh = SessionCore::new().unwrap();
        let error = fresh.eval("answer").unwrap_err();
        assert!(error.to_string().contains("symbol not found"));
    }

    // ── Python 面（auto-initialize 起解释器）────────────────────

    #[test]
    fn py_module_eval_raises_zio_error() {
        Python::attach(|py| {
            assert_eq!(eval("(+ 1 2)").unwrap(), "3");
            // 坏语法：parse 在求值前整体失败，ZioError 文本带 parse error。
            let error = eval("(defun broken (x)").unwrap_err();
            assert!(error.is_instance_of::<ZioError>(py));
            assert!(error.to_string().contains("parse error"));
        });
    }

    #[test]
    fn py_session_eval_and_persistence() {
        Python::attach(|py| {
            let _ = py;
            let mut session = Session::new().unwrap();
            session.eval("(defun f (x) (* x 2))").unwrap();
            assert_eq!(session.eval("(f 21)").unwrap(), "42");
            session.eval("(defvar greeting \"hola\")").unwrap();
            assert_eq!(session.eval("greeting").unwrap(), r#""hola""#);
            session.reset().unwrap();
            assert!(
                session
                    .eval("f")
                    .unwrap_err()
                    .to_string()
                    .contains("symbol not found")
            );
        });
    }

    /// 捕获 dict 的键是自己放进去的，取不到就是 bug——unwrap 掉
    /// PyResult 和 Option 两层。
    fn dict_get<'py>(dict: &Bound<'py, PyDict>, key: &str) -> Bound<'py, PyAny> {
        dict.get_item(key).unwrap().expect("capture dict key")
    }

    #[test]
    fn py_session_eval_capture_dict_shape() {
        Python::attach(|py| {
            let session = Session::new().unwrap();
            let captured = session
                .eval_capture(r#"(println "hi")(* 6 7)"#, py)
                .unwrap();
            let dict = captured.bind(py).cast::<PyDict>().unwrap();
            let value: String = dict_get(&dict, "value").extract().unwrap();
            assert_eq!(value, "42");
            let output: Vec<String> = dict_get(&dict, "output").extract().unwrap();
            assert_eq!(output, vec!["hi".to_string()]);
            let error: Option<String> = dict_get(&dict, "error").extract().unwrap();
            assert_eq!(error, None);
        });
    }

    #[test]
    fn py_session_eval_capture_error_entry() {
        Python::attach(|py| {
            let session = Session::new().unwrap();
            let captured = session.eval_capture(r#"(println "go")(f 1)"#, py).unwrap();
            let dict = captured.bind(py).cast::<PyDict>().unwrap();
            let value: Option<String> = dict_get(&dict, "value").extract().unwrap();
            assert_eq!(value, None);
            let output: Vec<String> = dict_get(&dict, "output").extract().unwrap();
            assert_eq!(output, vec!["go".to_string()]);
            let error: String = dict_get(&dict, "error").extract().unwrap();
            assert!(
                error.contains("undefined function") || error.contains("symbol not found"),
                "unexpected error text: {error}"
            );
        });
    }
}

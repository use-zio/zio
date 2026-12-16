//! ADR-091 纯 Zio IOStream 组合合同（真实原生 CLI 面）。
//!
//! `libs/zio/io.zio` 的纯 Zio 部分——IOStream 泛型表与 MemoryStream /
//! BufferedStream / UTF8Stream——经真实 `zio`（编译 VM 面）逐项验收：
//! 字节与 EOF、写读/关闭、缓冲 I/O 次数、UTF-8 边界与错误、with-open
//! 资源宏（正常/抛错/外层中止关闭一次、默认禁止重入、内存重入策略、
//! 独占资源拒绝 :allow、options 文法）与命名面（模块局部 read-line 与
//! stdin 原生 read-line 共存）。
//! 错误恢复走条件系统的已验收形状：`restart-case` + handler 内
//! `invoke-restart`（handler 正常返回是 decline，不是恢复）。
//! 运行期合同覆盖实例效应分派、根级回退、真实文件和资源清理。

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT_DIR: AtomicUsize = AtomicUsize::new(0);

struct Cli {
    libs: PathBuf,
    dir: PathBuf,
}

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("zio package lives at langs/cli below workspace root")
        .to_path_buf()
}

impl Cli {
    fn new() -> Self {
        let libs = workspace_root().join("libs");
        assert!(
            libs.join("zio/io.zio").exists(),
            "zio/io user library missing at {}",
            libs.join("zio/io.zio").display()
        );
        // 每个实例独立临时目录：并行测试互不干扰。
        let id = NEXT_DIR.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "zio_io_stream_contract_{}_{}",
            std::process::id(),
            id
        ));
        std::fs::create_dir_all(&dir).expect("create fixture dir");
        Cli { libs, dir }
    }

    fn run(&self, script: &str) -> (bool, String, String) {
        let path = self.dir.join("script.zio");
        std::fs::write(&path, script).expect("write script");
        let output = Command::new(env!("CARGO_BIN_EXE_zio"))
            .arg("--lib-dir")
            .arg(&self.libs)
            .arg(&path)
            .output()
            .expect("run zio");
        (
            output.status.success(),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    }

    /// 同 `run`，但给脚本一个 stdin（验收裸 `(read-line)` 的原生 stdin 面）。
    fn run_with_stdin(&self, script: &str, input: &str) -> (bool, String, String) {
        use std::io::Write as _;
        use std::process::Stdio;
        let path = self.dir.join("script.zio");
        std::fs::write(&path, script).expect("write script");
        let mut child = Command::new(env!("CARGO_BIN_EXE_zio"))
            .arg("--lib-dir")
            .arg(&self.libs)
            .arg(&path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn zio");
        child
            .stdin
            .as_mut()
            .expect("stdin pipe")
            .write_all(input.as_bytes())
            .expect("write stdin");
        let output = child.wait_with_output().expect("run zio");
        (
            output.status.success(),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    }
}

impl Drop for Cli {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn expect_lines(name: &str, out: &str, expected: &[&str]) {
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(
        lines.len(),
        expected.len(),
        "{name}: expected {} lines, got {}: {out:?}",
        expected.len(),
        lines.len()
    );
    for (got, want) in lines.iter().zip(expected) {
        assert_eq!(got, want, "{name}: unexpected line");
    }
}

// ── MemoryStream：字节、EOF、写读、seek、关闭 ────────────────────────

#[test]
fn memory_stream_bytes_eof_write_read_close() {
    let cli = Cli::new();
    let (ok, out, err) = cli.run(
        r#"(require [zio/io :refer [IOStream MemoryStream read-chunk write-all seek close]])
(def s (make-instance 'MemoryStream))
(println (write-all s (bytes "hello")))
(println (write-all s (bytes " world")))
(println (buffer->string (read-chunk s 5)))
(println (buffer->string (read-chunk s 100)))
(println (= 0 (buffer-length (read-chunk s 10))))
(println (seek s 0 :start))
(println (buffer->string (read-chunk s 5)))
(println (restart-case (with-handlers ((StreamArgument (fn (c) (invoke-restart 'rc :arg-error)))) (seek s -1 :start)) (rc [v] v)))
(println (seek s -6 :end))
(println (buffer->string (read-chunk s 6)))
(println (is-a s IOStream))
(close s)
(println (restart-case (with-handlers ((StreamClosed (fn (c) (invoke-restart 'rc :stream-closed)))) (write-all s (bytes "x"))) (rc [v] v)))
(println (restart-case (with-handlers ((StreamClosed (fn (c) (invoke-restart 'rc :stream-closed)))) (read-chunk s 1)) (rc [v] v)))
(println (restart-case (with-handlers ((StreamClosed (fn (c) (invoke-restart 'rc :stream-closed)))) (seek s 0 :start)) (rc [v] v)))
(println (close s))
"#,
    );
    assert!(ok, "memory stream script failed: {out}{err}");
    expect_lines(
        "memory_stream",
        &out,
        &[
            "5",
            "6",
            "hello",
            " world",
            "true",
            "0",
            "hello",
            ":arg-error",
            "5",
            " world",
            "true",
            ":stream-closed",
            ":stream-closed",
            ":stream-closed",
            "nil",
        ],
    );
}

#[test]
fn memory_stream_write_after_read_appends_and_seek_current() {
    let cli = Cli::new();
    let (ok, out, err) = cli.run(
        r#"(require [zio/io :refer [MemoryStream read-chunk write-all seek]])
(def s (make-instance 'MemoryStream))
(write-all s (bytes "ab"))
(def a (read-chunk s 1))
(write-all s (bytes "cd"))
(seek s 1 :start)
(println (buffer->string (read-chunk s 10)))
(println (buffer->string a))
(seek s 3 :current)
(println (seek s 0 :current))
"#,
    );
    assert!(ok, "append script failed: {out}{err}");
    expect_lines("append", &out, &["bcd", "a", "4"]);
}

// ── BufferedStream：缓冲 I/O 次数 ──────────────────────────────────

#[test]
fn buffered_stream_hits_buffer_without_inner_io() {
    let cli = Cli::new();
    let (ok, out, err) = cli.run(
        r#"(require [zio/io :refer [IOStream MemoryStream BufferedStream read-chunk write-all flush close]])
(defclass CountingStream IOStream
  ((inner :required true)
   (reads :init 0)
   (writes :init 0)))
(defmethod read-chunk ((c CountingStream) n)
  (set-slot! c :reads (+ 1 (slot-value c :reads)))
  (read-chunk (slot-value c :inner) n))
(defmethod write-all ((c CountingStream) buf)
  (set-slot! c :writes (+ 1 (slot-value c :writes)))
  (write-all (slot-value c :inner) buf))
(def ms (make-instance 'MemoryStream))
(write-all ms (bytes "abcdefghijklmnopqrstuvwxyz"))
(def cs (make-instance 'CountingStream :inner ms))
(def bs (make-instance 'BufferedStream :inner cs :size 8))
(def r1 (read-chunk bs 3))
(def r2 (read-chunk bs 3))
(def r3 (read-chunk bs 10))
(println (slot-value cs :reads))
(println (buffer->string r1))
(println (buffer->string r2))
(println (buffer->string r3))
(def w1 (write-all bs (bytes "12345")))
(println (slot-value cs :writes))
(def w2 (write-all bs (bytes "67890")))
(println (slot-value cs :writes))
(flush bs)
(println (slot-value cs :writes))
(write-all bs (bytes "xy"))
(close bs)
(println (slot-value cs :writes))
(println (buffer->string (read-chunk ms 100)))
(println (restart-case (with-handlers ((StreamClosed (fn (c) (invoke-restart 'rc :stream-closed)))) (write-all bs (bytes "z"))) (rc [v] v)))
(println (close bs))
"#,
    );
    assert!(ok, "buffered script failed: {out}{err}");
    expect_lines(
        "buffered",
        &out,
        &[
            "2", // 2 次内层读：第 1 次拉 8 字节，第 2、3 次读命中缓冲
            "abc",
            "def",
            "ghijklmnop",
            "0", // 5 字节写入全部滞留缓冲
            "1", // wbuf 满 8 → 恰好一次底层写
            "1", // flush 空缓冲零底层写
            "2", // close 冲净余量 → 第二次底层写
            "qrstuvwxyz1234567890xy",
            ":stream-closed",
            "nil", // close 幂等
        ],
    );
}

// ── UTF8Stream：UTF-8 边界、错误、文本组合 ─────────────────────────

#[test]
fn utf8_stream_decodes_multibyte_across_chunk_boundaries() {
    let cli = Cli::new();
    let (ok, out, err) = cli.run(
        r#"(require [zio/io :refer [IOStream MemoryStream UTF8Stream BufferedStream read-chunk write-all read-line each-line]])
(defclass OneByteStream IOStream ((inner :required true)))
(defmethod read-chunk ((b OneByteStream) n)
  (read-chunk (slot-value b :inner) 1))
(def ms (make-instance 'MemoryStream))
(write-all ms (bytes "héllo 你好\nsecond\n"))
(def us (make-instance 'UTF8Stream :inner ms))
(println (read-line us))
(println (read-line us))
(println (read-line us))
(def ms2 (make-instance 'MemoryStream))
(write-all ms2 (bytes "xé你好\n尾"))
(def us2 (make-instance 'UTF8Stream :inner (make-instance 'OneByteStream :inner ms2)))
(println (read-line us2))
(println (read-line us2))
(println (read-line us2))
(def ms3 (make-instance 'MemoryStream))
(write-all ms3 (bytes "alpha\nbeta\ngamma\n"))
(def us3 (make-instance 'UTF8Stream :inner (make-instance 'BufferedStream :inner ms3 :size 4)))
(each-line us3 (fn (l) (println (str "L:" l))))
"#,
    );
    assert!(ok, "utf8 boundary script failed: {out}{err}");
    expect_lines(
        "utf8_boundary",
        &out,
        &[
            "héllo 你好",
            "second",
            "nil",
            "xé你好",
            "尾",
            "nil",
            "L:alpha",
            "L:beta",
            "L:gamma",
        ],
    );
}

#[test]
fn utf8_stream_rejects_invalid_sequences_with_encoding_error() {
    let cli = Cli::new();
    let cases: &[(&str, &str)] = &[
        ("bad-leading", "(bytes [255])"),
        ("lone-continuation", "(bytes [128])"),
        ("overlong", "(bytes [192 128])"),
        ("surrogate", "(bytes [237 160 128])"),
        ("out-of-range", "(bytes [245 144 128 128])"),
        ("truncated", "(bytes [228 184])"),
    ];
    for (name, payload) in cases {
        let script = format!(
            r#"(require [zio/io :refer [MemoryStream UTF8Stream write-all read-line]])
(def bad (make-instance 'MemoryStream))
(write-all bad {payload})
(def us (make-instance 'UTF8Stream :inner bad))
        (println (restart-case (with-handlers ((EncodingError (fn (c) (invoke-restart 'rc (if (condition? c) :encoding-error :untyped))))) (read-line us)) (rc [v] v)))
"#
        );
        let (ok, out, err) = cli.run(&script);
        assert!(ok, "{name}: script failed: {out}{err}");
        expect_lines(name, &out, &[":encoding-error"]);
    }
}

#[test]
fn utf8_stream_write_encodes_and_round_trips() {
    let cli = Cli::new();
    let (ok, out, err) = cli.run(
        r#"(require [zio/io :refer [MemoryStream UTF8Stream read-chunk write-all read-line seek]])
(def ms (make-instance 'MemoryStream))
(def uw (make-instance 'UTF8Stream :inner ms))
(println (write-all uw "文本"))
(println (buffer->string (read-chunk ms 64)))
(def back (make-instance 'UTF8Stream :inner ms))
(seek ms 0 :start)
(println (read-line back))
(println (restart-case (with-handlers ((StreamArgument (fn (c) (invoke-restart 'rc :arg-error)))) (write-all uw 42)) (rc [v] v)))
"#,
    );
    assert!(ok, "utf8 write script failed: {out}{err}");
    expect_lines("utf8_write", &out, &["6", "文本", "文本", ":arg-error"]);
}

// ── 泛型表组合：copy-stream 跨流复用 ───────────────────────────────

#[test]
fn copy_stream_composes_across_stream_kinds() {
    let cli = Cli::new();
    let (ok, out, err) = cli.run(
        r#"(require [zio/io :refer [MemoryStream BufferedStream UTF8Stream read-chunk write-all copy-stream close read-line each-line seek flush]])
(def src (make-instance 'MemoryStream))
(write-all src (bytes "alpha\nbeta\n"))
(def dst (make-instance 'MemoryStream))
(println (copy-stream src dst))
(each-line (make-instance 'UTF8Stream :inner dst) (fn (l) (println l)))
(def dst2 (make-instance 'MemoryStream))
(def b2 (make-instance 'BufferedStream :inner dst2 :size 4))
(seek src 0 :start)
(println (copy-stream src b2))
(flush b2)
(println (= (buffer->string (read-chunk dst2 64)) "alpha\nbeta\n"))
(close b2)
(println (restart-case (with-handlers ((StreamClosed (fn (c) (invoke-restart 'rc :stream-closed)))) (read-chunk dst2 1)) (rc [v] v)))
"#,
    );
    assert!(ok, "copy-stream script failed: {out}{err}");
    expect_lines(
        "copy_stream",
        &out,
        &["11", "alpha", "beta", "11", "true", ":stream-closed"],
    );
}

// ── 命名面：模块局部 read-line 与 stdin 原生 read-line 共存 ─────────
// 主代理决策：用户写 (io/read-line stream)（此处以全限定 zio/io/read-line
// 验证模块局部双槽公开）；裸 (read-line) 保持零参 stdin 语义。

#[test]
fn module_read_line_qualified_and_stdin_native_coexist() {
    let cli = Cli::new();
    let (ok, out, err) = cli.run_with_stdin(
        r#"(require [zio/io :refer [IOStream MemoryStream UTF8Stream write-all]])
(def ms (make-instance 'MemoryStream))
(write-all ms (bytes "line1\nline2\n"))
(def us (make-instance 'UTF8Stream :inner ms))
(println (zio/io/read-line us))
(println (zio/io/read-line us))
(println (zio/io/read-line us))
(println (read-line))
"#,
        "stdin-line\n",
    );
    assert!(ok, "naming coexistence script failed: {out}{err}");
    expect_lines(
        "naming_coexistence",
        &out,
        &["line1", "line2", "nil", "stdin-line"],
    );
}

// ── with-open：与 %with-extent 共用的通用资源宏（ADR-091 §2.3）─────

/// 构造带幂等关闭计数的流子类与 with-open 序幕。
fn counting_stream_prelude() -> String {
    String::from(
        "(require [zio/io :refer [IOStream MemoryStream read-chunk write-all close with-open]])\n\
         (defclass CountingStream MemoryStream ((closes :arg nil :init 0)))\n\
         (defmethod close ((s CountingStream))\n\
         \x20 (if (slot-value s :closed)\n\
         \x20   nil\n\
         \x20   (do (set-slot! s :closed true)\n\
         \x20       (set-slot! s :closes (+ 1 (slot-value s :closes)))\n\
         \x20       nil)))\n",
    )
}

#[test]
fn with_open_closes_once_on_normal_exit_error_and_outer_abort() {
    let cli = Cli::new();
    let (ok, out, err) = cli.run(&format!(
        r#"{prelude}
;; 正常退出：关闭恰好一次
(def s1 (make-instance 'CountingStream))
(with-open [r s1] (write-all r (bytes "x")))
(println (slot-value s1 :closes))
;; 体内抛错：仍关闭一次，错误继续传播
(def s2 (make-instance 'CountingStream))
(println (restart-case (with-handlers ((StreamClosed (fn (c) (invoke-restart 'rc :caught))))
                          (with-open [r s2] (do (close r) (error! 'StreamClosed "boom"))))
           (rc [v] v)))
(println (slot-value s2 :closes))
;; 外层 call-cc 中止：extent 清理仍关闭一次。续体的捕获与调用必须在
;; 同一个顶层形式内（ADR-023 L6：run_source 每个顶层形式一个 run，
;; 跨形式调用报 "continuation escaped its run"）。
(def s3 (make-instance 'CountingStream))
(def escape nil)
(def aborted nil)
(do
  (set! aborted (call-cc (fn (c) (do (set! escape c) :no-escape))))
  (if (eq aborted :no-escape)
    (with-open [r s3] (call escape :escaped))
    (println aborted)))
(println (slot-value s3 :closes))
"#,
        prelude = counting_stream_prelude()
    ));
    assert!(ok, "with-open lifecycle script failed: {out}{err}");
    expect_lines(
        "with_open_lifecycle",
        &out,
        &["1", ":caught", "1", ":escaped", "1"],
    );
}

#[test]
fn with_open_denies_reentry_after_release_by_default() {
    let cli = Cli::new();
    let (ok, out, err) = cli.run(
        r#"(require [zio/io :refer [MemoryStream with-open]])
(def esc nil)
(def r1 (with-open [rr (make-instance 'MemoryStream)]
             (call-cc (fn (c) (do (set! esc c) :inside)))))
(println r1)
;; extent 已释放：默认 :reentry :deny 在重入入口拒绝
(call esc :again)
"#,
    );
    assert!(!ok, "deny reentry must fail: {out}");
    assert!(
        err.contains("continuation-reentered-released-resource"),
        "expected continuation-reentered-released-resource, got: {err}"
    );
}

#[test]
fn with_open_allows_memory_reentry_but_closed_stream_refuses_use() {
    let cli = Cli::new();
    let (ok, out, err) = cli.run(&format!(
        r#"{prelude}
;; 续体的捕获与重入调用必须在同一个顶层形式内（ADR-023 L6：
;; run_source 每个顶层形式一个 run，跨形式调用报 escaped its run）。
(def esc nil)
(def saved nil)
(def first-pass nil)
(do
  (set! first-pass
    (with-open [r (make-instance 'CountingStream) (:options :reentry :allow)]
      (do (set! saved r)
          (call-cc (fn (c) (do (set! esc c) :first))))))
  (if (eq first-pass :first)
    (do (println first-pass) (call esc :second))
    (do (println first-pass)
        ;; 重入放行且 :after 至多执行一次：内存资源关闭计数仍为 1
        (println (slot-value saved :closes))
        ;; 内存重入策略：extent 放行，已关闭的流自己拒绝使用
        (println (restart-case
                    (with-handlers ((StreamClosed (fn (c) (invoke-restart 'rc :stream-closed))))
                      (read-chunk saved 1))
                    (rc [v] v))))))
"#,
        prelude = counting_stream_prelude()
    ));
    assert!(ok, "allow reentry script failed: {out}{err}");
    expect_lines(
        "allow_reentry",
        &out,
        &[":first", ":second", "1", ":stream-closed"],
    );
}

#[test]
fn with_open_refuses_allow_on_exclusive_resource() {
    let cli = Cli::new();
    let (ok, out, err) = cli.run(
        r#"(require [zio/io :refer [IOStream BufferedStream ExclusiveResource close with-open exclusive-resource?]])
(defclass CountingExclusive ExclusiveResource ((closes :init 0)))
(defmethod close ((s CountingExclusive))
  (if (slot-value s :closed)
    nil
    (do (set-slot! s :closed true)
        (set-slot! s :closes (+ 1 (slot-value s :closes)))
        nil)))
(def s (make-instance 'CountingExclusive))
;; 独占性由名义类成员资格声明（is-a ExclusiveResource，宿主/open-file 桥
;; 派生它），:reentry :allow 不得绕过。拒绝发生在 extent 内、body 之前：
;; 已打开的资源由 cleanup 恰好关闭一次（同流构造计数），无泄漏。
(println (restart-case
            (with-handlers ((InvalidResourceOption (fn (c) (invoke-restart 'rc :exclusive-refused))))
              (with-open [r s (:options :reentry :allow)] :opened))
            (rc [v] v)))
(println (slot-value s :closes))
(println (slot-value s :closed))
(println (exclusive-resource? s))
;; 装饰流包裹独占资源：独占性沿 :inner 槽透传，包装不得洗掉所有权。
;; 拒绝同样发生在 body 之前，外层 cleanup 经装饰链把独占底层恰好
;; 关闭一次（无泄漏）。
(def wrapped (make-instance 'BufferedStream :inner (make-instance 'CountingExclusive)))
(println (exclusive-resource? wrapped))
(println (restart-case
            (with-handlers ((InvalidResourceOption (fn (c) (invoke-restart 'rc :wrapped-refused))))
              (with-open [r wrapped (:options :reentry :allow)] :opened))
            (rc [v] v)))
(println (slot-value (slot-value wrapped :inner) :closes))
;; 继承包装（判别用例）：不重声明 :inner 的 BufferedStream 子类按类
;; 身份仍识别为装饰流，独占性沿继承的 :inner 槽透传——若只查直接槽
;; 表，:reentry :allow 即可绕过独占底层。拒绝同样发生在 body 之前，
;; 外层 cleanup 沿继承装饰链把独占底层恰好关闭一次。
(defclass FancyBuffered BufferedStream ())
(def fancy (make-instance 'FancyBuffered :inner (make-instance 'CountingExclusive)))
(println (exclusive-resource? fancy))
(println (restart-case
            (with-handlers ((InvalidResourceOption (fn (c) (invoke-restart 'rc :inherited-refused))))
              (with-open [r fancy (:options :reentry :allow)] :opened))
            (rc [v] v)))
(println (slot-value (slot-value fancy :inner) :closes))
"#,
    );
    assert!(ok, "exclusive allow script failed: {out}{err}");
    expect_lines(
        "exclusive_allow",
        &out,
        &[
            ":exclusive-refused",
            "1",
            "true",
            "true",
            "true",
            ":wrapped-refused",
            "1",
            "true",
            ":inherited-refused",
            "1",
        ],
    );
}

#[test]
fn with_open_refuses_invalid_options_at_expansion() {
    let cli = Cli::new();
    // 固定资源宏只接受 :cleanup :once（手册 §3.3.2）
    let (ok, _, err) = cli.run(
        r#"(require [zio/io :refer [MemoryStream with-open]])
(with-open [r (make-instance 'MemoryStream) (:options :cleanup :each-exit)] :x)
"#,
    );
    assert!(!ok, ":cleanup :each-exit must be refused");
    assert!(
        err.contains("invalid-resource-option"),
        "expected invalid-resource-option, got: {err}"
    );
    // :reentry 只接受 :deny / :allow
    let (ok, _, err) = cli.run(
        r#"(require [zio/io :refer [MemoryStream with-open]])
(with-open [r (make-instance 'MemoryStream) (:options :reentry :sometimes)] :x)
"#,
    );
    assert!(!ok, ":reentry :sometimes must be refused");
    assert!(
        err.contains("invalid-resource-option"),
        "expected invalid-resource-option, got: {err}"
    );
}

// ── LimitStream：限长装饰流 ────────────────────────────────────────

#[test]
fn limit_stream_views_end_at_limit_and_inner_stays_usable() {
    let cli = Cli::new();
    let (ok, out, err) = cli.run(
        r#"(require [zio/io :refer [IOStream MemoryStream UTF8Stream LimitStream read-chunk write-all read-line close]])
(def ms (make-instance 'MemoryStream))
(write-all ms (bytes "0123456789"))
(def ls (make-instance 'LimitStream :inner ms :limit 4))
(println (buffer->string (read-chunk ls 8)))
(println (buffer-length (read-chunk ls 8)))
;; 底层流停在限额位置，可继续用于下一段
(println (buffer->string (read-chunk ms 3)))
;; limit 0：立即视图 EOF
(def z (make-instance 'LimitStream :inner (make-instance 'MemoryStream) :limit 0))
(println (buffer-length (read-chunk z 4)))
;; 只读
(def w (make-instance 'LimitStream :inner (make-instance 'MemoryStream) :limit 4))
(println (restart-case (with-handlers ((StreamArgument (fn (c) (invoke-restart 'rc :read-only)))) (write-all w (bytes "x"))) (rc [v] v)))
;; 组合：UTF8Stream 只见限额前缀
(def ms2 (make-instance 'MemoryStream))
(write-all ms2 (bytes "abcdef\nrest\n"))
(def us (make-instance 'UTF8Stream :inner (make-instance 'LimitStream :inner ms2 :limit 3)))
(println (read-line us))
(println (read-line us))
;; close 沿装饰流约定关闭底层流
(def ms3 (make-instance 'MemoryStream))
(def l3 (make-instance 'LimitStream :inner ms3 :limit 2))
(close l3)
(println (slot-value ms3 :closed))
"#,
    );
    assert!(ok, "limit stream script failed: {out}{err}");
    expect_lines(
        "limit_stream",
        &out,
        &["0123", "0", "456", "0", ":read-only", "abc", "nil", "true"],
    );
}

// ── ADR-091 效应面：op 类与 with-file / read-text / write-text ──────

/// 扩展期当场验收（不依赖实例分派）：with-file 的选项文法与形状
/// 错误在宏展开即报，绝不等到运行期。
#[test]
fn with_file_validates_shape_and_options_at_expansion() {
    let cli = Cli::new();
    for (script, needle) in [
        (
            r#"(require [zio/io :refer [with-file]])
(with-file [f "x.txt" :read (:options :reentry :sometimes)] (println f))"#,
            "invalid-resource-option",
        ),
        (
            r#"(require [zio/io :refer [with-file]])
(with-file [f "x.txt" :read (:options :cleanup :each-exit)] (println f))"#,
            "invalid-resource-option",
        ),
        (
            r#"(require [zio/io :refer [with-file]])
(with-file [f "x.txt" :read (:options :bogus 1)] (println f))"#,
            "invalid-resource-option",
        ),
        (
            r#"(require [zio/io :refer [with-file]])
(with-file ["f" "x.txt" :read] (println f))"#,
            "must be a symbol",
        ),
        (
            r#"(require [zio/io :refer [with-file]])
(with-file [f "x.txt" :read])"#,
            "non-empty body",
        ),
    ] {
        let (ok, out, err) = cli.run(script);
        assert!(!ok, "with-file expansion must refuse: {out}{err}");
        let combined = format!("{out}{err}");
        assert!(combined.contains(needle), "expected {needle} in {combined}");
    }
}

/// 宿主后端缺席即拒（验收项「reject if backend unavailable」的最小
/// 真 CLI 形状）：没有 --lib-dir（也没有 ZIO_PATH）时，效应面的库
/// 前提 zio.io 解析失败，运行以非零退出具名拒绝，绝不静默假装有
/// 后端。命令：`zio script.zio`（无 --lib-dir）。
#[test]
fn io_face_rejects_when_library_backend_is_absent() {
    let cli = Cli::new();
    let path = cli.dir.join("script.zio");
    std::fs::write(&path, "(require [zio/io :refer [with-file]])").expect("write script");
    let output = Command::new(env!("CARGO_BIN_EXE_zio"))
        .arg(&path)
        .output()
        .expect("run zio");
    assert!(
        !output.status.success(),
        "io face without its library root must reject the run"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("zio.io"),
        "expected module refusal: {stderr}"
    );
}

// ── 运行期端到端 ──────────────────────────────────────────────────
// 脚本目录是授权根。CLI 经 ScopedFsHost 执行，根级 Handler 按需装配。

/// 授权根内递归建目录，流式和整文件往返，再递归删除该目录。
#[test]
fn native_cli_with_file_write_read_round_trip() {
    let cli = Cli::new();
    let (ok, out, err) = cli.run(
        r#"(require [zio/io :refer [with-file UTF8Stream write-all read-line read-chunk read-text mkdir remove]])
(mkdir "nested/leaf" :recursive true)
(with-file [out "nested/leaf/demo.txt" :write]
  (let ((u (make-instance UTF8Stream :inner out)))
    (write-all u "alpha\nbeta\ngamma\n")))
(with-file [in "nested/leaf/demo.txt" :read]
  (let ((u (make-instance UTF8Stream :inner in)))
    (println (read-line u))
    (println (read-line u))
    (println (read-line u))))
(with-file [in "nested/leaf/demo.txt" :read]
  (println (buffer-length (read-chunk in 9223372036854775807)))
  (println (buffer-length (read-chunk in 9223372036854775807))))
(println (if (= (read-text "nested/leaf/demo.txt") "alpha\nbeta\ngamma\n") "text-ok" "text-mismatch"))
(remove "nested" :recursive true)
"#,
    );
    assert!(ok, "native round trip failed: {out}{err}");
    expect_lines(
        "native_round_trip",
        &out,
        &["alpha", "beta", "gamma", "17", "0", "text-ok"],
    );
    assert!(
        !cli.dir.join("nested").exists(),
        "recursive remove left files"
    );
}

/// 验收 2（自定义 handler 拦截）：FSOpen 子句用 MemoryStream 虚拟化，
/// 业务代码（with-file + UTF8Stream）零改动；真实文件不被创建。
/// 期望 stdout 恰为 "virtual line"，且目录里没有 virtual.txt。
#[test]
fn native_cli_handler_intercepts_fsopen_with_memory_stream() {
    let cli = Cli::new();
    let (ok, out, err) = cli.run(
        r#"(require [zio/io :refer [with-file MemoryStream UTF8Stream write-all read-line seek FSOpen]])
(def backing (make-instance MemoryStream))
(write-all backing (bytes "virtual line\n"))
(seek backing 0 :start)
(println (handle
           (with-file [f "virtual.txt" :read]
             (let ((u (make-instance UTF8Stream :inner f)))
               (read-line u)))
           (FSOpen (ev) (resume backing))))
"#,
    );
    assert!(ok, "interception failed: {out}{err}");
    expect_lines("intercept", &out, &["virtual line"]);
    assert!(
        !cli.dir.join("virtual.txt").exists(),
        "virtualized with-file must not touch the real filesystem"
    );
}

/// 验收 3（冒泡转发）：内层 handler 对 FSOpen 再次 perform，根级
/// HostIOHandler 兜底打开真实文件；内层以 `resume` 把兜底结果提交回
/// 原 with-file 的请求点（规范 §3：裸 perform 会把 FileStream 当成
/// 整个 handle 值丢弃原续体）。写模式在本 handler 虚拟化、读模式
/// 转发。期望 stdout 恰为 "forwarded"。
#[test]
fn native_cli_handler_forwards_to_root_fallback() {
    let cli = Cli::new();
    let (ok, out, err) = cli.run(
        r#"(require [zio/io :refer [with-file UTF8Stream write-all read-line close FSOpen MemoryStream]])
(with-file [w "real.txt" :write]
  (let ((u (make-instance UTF8Stream :inner w)))
    (write-all u "forwarded\n")
    (close u)))
(handle
  (with-file [f "real.txt" :read]
    (println (read-line (make-instance UTF8Stream :inner f))))
  (FSOpen (ev)
    (if (= (slot-value ev :mode) :read)
      (resume (perform (make-instance FSOpen :path (slot-value ev :path) :mode (slot-value ev :mode))))
      (resume (make-instance MemoryStream)))))
"#,
    );
    assert!(ok, "forward failed: {out}{err}");
    expect_lines("forward", &out, &["forwarded"]);
}

#[test]
fn native_cli_default_handler_closes_on_error_and_normal_exit() {
    let cli = Cli::new();
    let (ok, out, err) = cli.run(
        r#"(require [zio/io :refer [with-file write-all close]])
(def held nil)
(defun use-file (path fail?)
  (try
    (with-file [f path :write]
      (set! held f)
      (write-all f (bytes "x"))
      (if fail? (error! 'StreamClosed "body failed") :done))
    (catch any e
      (if (str-contains? (get e :message) "body failed") :caught :wrong-error))))
(defun retained-stream-status ()
  (try (do (write-all held (bytes "y")) :open)
       (catch any e
         (if (str-contains? (get e :message) "stream is closed") :closed :wrong-error))))
(println (use-file "normal.txt" false))
(println (retained-stream-status))
(close held)
(println (use-file "error.txt" true))
(println (retained-stream-status))
(close held)
"#,
    );
    assert!(ok, "default cleanup failed: {out}{err}");
    expect_lines(
        "default_cleanup",
        &out,
        &[":done", ":closed", ":caught", ":closed"],
    );
    assert_eq!(std::fs::read(cli.dir.join("normal.txt")).unwrap(), b"x");
    assert_eq!(std::fs::read(cli.dir.join("error.txt")).unwrap(), b"x");
}

/// 验收 4（精确一次清理）：体内抛错与正常退出两条路径都恰好一次
/// StreamClose。内层 handler 对 StreamClose 计数后转发给根级——
/// 转发本身也是再入 perform，因此计数覆盖整条链路。期望 stdout
/// 恰为 1 / 1。
#[test]
fn native_cli_closes_exactly_once_on_error_and_normal_exit() {
    let cli = Cli::new();
    let (ok, out, err) = cli.run(
        r#"(require [zio/io :refer [with-file write-all close StreamClose FSOpen]])
(def closes 0)
(defun count-close (body)
  (set! closes 0)
  (try
    (handle (call body) (StreamClose (ev)
      (set! closes (+ closes 1))
      (resume (perform (make-instance StreamClose :stream (slot-value ev :stream))))))
    (catch any e 'caught))
  closes)
(println (count-close (fn ()
  (with-file [f "boom.txt" :write]
    (do (write-all f (bytes "x")) (error! 'StreamClosed "boom"))))))
(println (count-close (fn ()
  (with-file [f "calm.txt" :write]
    (write-all f (bytes "y"))))))
"#,
    );
    assert!(ok, "cleanup contract failed: {out}{err}");
    expect_lines("cleanup", &out, &["1", "1"]);
}

/// 验收 5（能力/路径拒绝）：授权根（脚本目录）之外的绝对路径被
/// 具名拒绝，错误类别保持 capability-denied，绝不降级吞并。
#[test]
fn native_cli_denies_path_outside_granted_root() {
    let cli = Cli::new();
    // 临时目标在测试目录（授权根）之外：拒绝在 resolve 处发生，目标
    // 是否存在不影响类别。
    let outside = std::env::temp_dir().join(format!(
        "zio_io_stream_denial_outside_{}",
        std::process::id()
    ));
    let (ok, out, err) = cli.run(&format!(
        r#"(require [zio/io :refer [with-file file-exists?]])
(println (file-exists? "script.zio"))
(println (file-exists? "missing.txt"))
(println
  (try
    (do (with-file [f "{outside}" :read] 'opened) 'no-refusal)
    (catch any e
      (if (str-contains? (get e :message) "capability-denied") "denied" "wrong-category"))))
(println
  (try
    (file-exists? "{outside}")
    (catch any e
      (if (str-contains? (get e :message) "capability-denied") "denied" "wrong-category"))))"#,
        outside = outside.display()
    ));
    assert!(ok, "denial contract failed: {out}{err}");
    expect_lines("denied", &out, &["true", "false", "denied", "denied"]);
}

/// ADR-091 §2.2: a short write reports progress, and `write-all` keeps
/// submitting until the whole buffer is written; zero progress and an
/// out-of-window count are refused; an error after some progress keeps
/// `:written` / `:requested` on the Error payload. A short read is
/// delivered as-is and the caller's loop reaches EOF.
#[test]
fn native_cli_short_read_write_progress_and_structured_errors() {
    let cli = Cli::new();
    let (ok, out, err) = cli.run(
        r#"(require [zio/io :refer [with-file write-all read-chunk StreamRead StreamWrite]])
(def calls 0)

(with-file [w "in.txt" :write] (write-all w (bytes "abcdef")))
(println "short-read:"
  (handle
    (with-file [f "in.txt" :read]
      (loop ((chunks 0) (total 0))
        (let ((c (read-chunk f 16)))
          (if (= 0 (buffer-length c))
            (list chunks total)
            (recur (+ chunks 1) (+ total (buffer-length c)))))))
    (StreamRead (ev)
      (resume (perform (make-instance StreamRead
                       :stream (slot-value ev :stream)
                       :max-bytes 2
                       :timeout-ms (slot-value ev :timeout-ms)))))))

(set! calls 0)
(println "short-write:"
  (handle
    (with-file [f "short.txt" :write]
      (write-all f (bytes "abcdefghij")))
    (StreamWrite (ev)
      (set! calls (+ calls 1))
      (resume (min 3 (buffer-length (slot-value ev :bytes)))))))
(println "short-write-calls:" calls)

(println "zero-progress:"
  (try
    (handle
      (with-file [f "zero.txt" :write]
        (write-all f (bytes "abc")))
      (StreamWrite (ev) (resume 0)))
    (catch any e (get e :message))))

(println "over-report:"
  (try
    (handle
      (with-file [f "over.txt" :write]
        (write-all f (bytes "abc")))
      (StreamWrite (ev) (resume 99)))
    (catch any e (get e :message))))

(set! calls 0)
(println "partial-failure:"
  (try
    (handle
      (with-file [f "partial.txt" :write]
        (write-all f (bytes "abcde")))
      (StreamWrite (ev)
        (set! calls (+ calls 1))
        (if (= calls 1)
          (resume 2)
          (error! 'StreamClosed "disk full"))))
    (catch Error e
      (list (slot-value e :message) (slot-value e :data)))
    (catch any e (list :any (get e :message)))))
"#,
    );
    assert!(ok, "short transfer contract failed: {out}{err}");
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 6, "unexpected output: {out}");
    assert_eq!(
        lines[0], "short-read: (3 6)",
        "short reads kept feeding: {out}"
    );
    assert_eq!(lines[1], "short-write: 10", "write-all wrote all: {out}");
    assert_eq!(
        lines[2], "short-write-calls: 4",
        "progress was submitted: {out}"
    );
    assert!(
        lines[3].contains("stream write made no progress after 0 of 3 bytes"),
        "zero progress is refused: {out}"
    );
    assert!(
        lines[4].contains("stream write reported 99 bytes outside a 3-byte window"),
        "out-of-window progress is refused: {out}"
    );
    assert!(
        lines[5].contains("stream write failed after 2 of 5 bytes")
            && lines[5].contains(":written 2")
            && lines[5].contains(":requested 5"),
        "partial failure keeps progress and the original error: {out}"
    );
}

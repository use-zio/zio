//! Org 源块稳定契约（`docs/book/` 与 `apps/site/content/`）。
//!
//! 语言文档里的当前 Zio 源块（语言 `zio` 或 `lisp`，两种目录都识别）必须紧邻
//! 一行 `#+ZIO_TEST:` 元数据（块头正上方，允许空行间隔；关键字大小写按 Org
//! 约定不敏感）：
//!
//! - `#+ZIO_TEST: stdout [libs]` — 用新 `zio-cli -` 进程从 stdin 运行：退出 0、
//!   stderr 为空（逐字节 `is_empty`）、stdout 与块后期望逐行严格相等（只统一
//!   CRLF/行结尾，不 trim 其他空白）。可选且唯一的额外 token `libs` 让 runner
//!   额外传 `--lib-dir <仓库>/libs`（绝对路径；repo 内文件模块如 std.cl 需要
//!   它），其余授予一概不变（参数序固定 `--lib-dir <…> -`）。期望写在紧随的
//!   `#+RESULTS:` 之后，支持 `#+BEGIN_EXAMPLE`/`#+END_EXAMPLE`、Org `: ` 固定
//!   宽度行与 `#+BEGIN_SRC text` 三种承载，也支持空结果（`#+RESULTS:` 之后
//!   没有可识别的期望内容）。固定宽度行内：物理空行是结果里的空行，结尾的
//!   物理空行属于下一元素，显式独占的 `:` 行是明确的空输出行、始终保留。
//! - `#+ZIO_TEST: stderr [libs]` — 同样需要 `#+RESULTS:` 期望块；子进程必须以
//!   普通失败退出码 1 结束（崩溃码/信号不算通过），且 stderr 包含期望块中
//!   每个非空行（稳定诊断子串）；期望块为空或全空白是违例（stdout 可以
//!   期望空输出，stderr 必须给出可断言的诊断）。
//! - `#+ZIO_TEST: skip <planned|fragment|host|known-gap> <理由>` — 跳过执行，
//!   类别必须是这四个词之一（小写），理由非空可审查。
//!
//! 其余规则：
//! - `:eval never` / `:eval no` 显式禁跑的块同样必须显式 `skip` + 理由
//!   （不允许无注解走例外，每个块都有可审查的处置）；若标了 stdout/stderr
//!   视为冲突，诊断报错。
//! - `#+ZIO_TEST` / `#+RESULTS` 只在真正的块边界解释：EXAMPLE、COMMENT、
//!   EXPORT 与非目标 SRC 是字面块，内部一律惰性文本；QUOTE/CENTER 等普通
//!   块不遮蔽，其内部的 SRC 与指令照常按活语法扫描。孤立或重复的
//!   `#+RESULTS`（未紧随 stdout/stderr 块之后）也是违例。
//! - 源块正文按 Org 约定去一层逗号转义（仅行首 `,*`、`,#+` 及对应多逗号链，
//!   如 `,,*` → `,*`），Zio 宏与正文中的其余逗号保持原样。
//! - 未标注块、无理由 skip、孤立指令、缺期望、重复指令一律诊断报错；
//!   每个文件报首错，聚合所有文件（相对路径 + Org 行号）。
//! - 每个 stdout/stderr 用例在独立临时结构里运行：`create_dir` 保证全新唯一
//!   根，每例 `<根>/case-NNNN/work/` 是空 cwd，stdin/stdout/stderr 写在该例
//!   目录下（cwd 之外），并行用例互不可见，结束后统一清理。子进程环境移除
//!   全部 `ZIO_*`（含 ZIO_PATH），除 `libs` token 的 `--lib-dir <仓库>/libs`
//!   外不传任何授权，语言根只追加这个空目录，没有仓库根授权。这只是工作区
//!   隔离，不是安全沙箱。单用例挂死按 60s 墙钟上限 kill + wait 回收并判
//!   失败。并发 worker 上限 4–8。
//! - 不实现 Babel 执行 / noweb / tangle 展开；普通源块的语言与标题保持原样。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// 单个用例的墙钟上限：挂死的块被 kill 并判失败，不拖死整个 worker。
const PER_CASE_TIMEOUT: Duration = Duration::from_secs(60);

// ── Org 行识别 ───────────────────────────────────────────────────────

fn is_blank(line: &str) -> bool {
    line.trim().is_empty()
}

/// ASCII 前缀比较（按 Org 约定大小写不敏感）；按字节比较，不会在
/// 多字节字符中间切开。
fn ascii_prefix_eq(s: &str, prefix: &str) -> bool {
    s.as_bytes()
        .get(..prefix.len())
        .is_some_and(|b| b.eq_ignore_ascii_case(prefix.as_bytes()))
}

/// `#+KEY: payload`（大小写按 Org 约定不敏感；允许前导空白）。
fn colon_keyword<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let rest = line.trim_start().strip_prefix("#+")?;
    if !ascii_prefix_eq(rest, key) {
        return None;
    }
    let after = rest[key.len()..].trim_start();
    after.strip_prefix(':').map(str::trim)
}

/// `#+RESULTS:`（允许 `#+RESULTS[hash]: name` 变体）。
fn results_marker(line: &str) -> bool {
    let rest = line.trim_start().strip_prefix("#+").unwrap_or("");
    if !ascii_prefix_eq(rest, "RESULTS") {
        return false;
    }
    let after = match rest[7..].strip_prefix('[') {
        Some(bracketed) => match bracketed.find(']') {
            Some(end) => &bracketed[end + 1..],
            None => return false,
        },
        None => &rest[7..],
    };
    after.trim_start().starts_with(':')
}

/// `#+BEGIN_XXX [args]` → (XXX 大写, args)。
fn begin_block(line: &str) -> Option<(String, &str)> {
    let rest = line.trim_start().strip_prefix("#+")?;
    let rest = if ascii_prefix_eq(rest, "BEGIN_") {
        &rest[6..]
    } else {
        return None;
    };
    let name_end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    if name_end == 0 {
        return None;
    }
    Some((
        rest[..name_end].to_ascii_uppercase(),
        rest[name_end..].trim(),
    ))
}

/// `#+END_XXX`（除 XXX 外无其他内容）。
fn end_block(line: &str, kind: &str) -> bool {
    let rest = line.trim_start().strip_prefix("#+").unwrap_or("");
    let rest = if ascii_prefix_eq(rest, "END_") {
        &rest[4..]
    } else {
        return false;
    };
    rest.trim().eq_ignore_ascii_case(kind)
}

/// SRC 头参数里显式禁跑：`:eval never` / `:eval no`。
fn header_eval_disabled(args: &str) -> bool {
    let toks: Vec<&str> = args.split_whitespace().collect();
    toks.iter()
        .enumerate()
        .find(|(_, t)| t.eq_ignore_ascii_case(":eval"))
        .and_then(|(i, _)| toks.get(i + 1))
        .is_some_and(|v| v.eq_ignore_ascii_case("never") || v.eq_ignore_ascii_case("no"))
}

/// Org 固定宽度行内容：`:` + 空白（或行尾）；`: ` 之后的内容原样保留缩进。
fn fixed_width_content(line: &str) -> Option<String> {
    let rest = line.trim_start_matches([' ', '\t']).strip_prefix(':')?;
    match rest.chars().next() {
        None => Some(String::new()),
        Some(c) if c == ' ' || c == '\t' => Some(rest[1..].to_string()),
        Some(_) => None,
    }
}

/// 去一层 Org 源块逗号转义：仅当行首是逗号链且其后紧跟 `*` 或 `#+` 时去掉
/// 一个逗号（`,*` → `*`，`,,*` → `,*`，`,#+` → `#+`），其余逗号（Zio 宏参数、
/// 正文中的一般逗号）保持原样。
fn unescape_org_line(line: &str) -> String {
    let commas = line.len() - line.trim_start_matches(',').len();
    if commas == 0 {
        return line.to_string();
    }
    let rest = &line[commas..];
    if rest.starts_with('*') || rest.starts_with("#+") {
        line[1..].to_string()
    } else {
        line.to_string()
    }
}

// ── ZIO_TEST 注解 ────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq)]
enum TestKind {
    Stdout,
    Stderr,
}

enum Annotation {
    /// bool：`libs` token —— 唯一允许的额外授权 `--lib-dir <仓库>/libs`。
    Run(TestKind, bool),
    Skip {
        class: String,
    },
}

fn classify_payload(payload: &str) -> Result<Annotation, String> {
    let payload = payload.trim();
    if payload.is_empty() {
        return Err("缺参数（stdout [libs] / stderr [libs] / skip <类别> <理由>）".to_string());
    }
    let (head, tail) = match payload.split_once(char::is_whitespace) {
        Some((h, t)) => (h, t.trim()),
        None => (payload, ""),
    };
    match head.to_ascii_lowercase().as_str() {
        "stdout" if tail.is_empty() => Ok(Annotation::Run(TestKind::Stdout, false)),
        "stdout" => libs_token(TestKind::Stdout, tail),
        "stderr" if tail.is_empty() => Ok(Annotation::Run(TestKind::Stderr, false)),
        "stderr" => libs_token(TestKind::Stderr, tail),
        "skip" => {
            let (class, reason) = tail
                .split_once(char::is_whitespace)
                .map_or((tail, ""), |(c, r)| (c, r.trim()));
            match class {
                "planned" | "fragment" | "host" | "known-gap" if !reason.is_empty() => {
                    Ok(Annotation::Skip {
                        class: class.to_string(),
                    })
                }
                "planned" | "fragment" | "host" | "known-gap" => {
                    Err(format!("skip {class} 缺少可审查理由"))
                }
                other => Err(format!(
                    "未知 skip 类别 {other:?}（允许 planned|fragment|host|known-gap）"
                )),
            }
        }
        other => Err(format!("未知 ZIO_TEST 参数 {other:?}")),
    }
}

/// stdout/stderr 之后唯一允许的额外 token；其他 token 一律拒绝，
/// 保持注解面显式且唯一。
fn libs_token(kind: TestKind, tail: &str) -> Result<Annotation, String> {
    match tail {
        "libs" => Ok(Annotation::Run(kind, true)),
        other => Err(format!(
            "stdout/stderr 只接受可选 token libs，遇到 {other:?}"
        )),
    }
}

// ── 单次按行扫描 ─────────────────────────────────────────────────────

/// 正在收集的 zio/lisp 源块。
struct Target {
    eval_disabled: bool,
    /// `#+BEGIN_SRC` 的 1-based 行号。
    line: usize,
    /// 紧邻块头的 `#+ZIO_TEST`（行号，注解）。
    ann: Option<(usize, Annotation)>,
    body: Vec<String>,
}

/// stdout/stderr 块结束后的状态：等紧随的 `#+RESULTS:`。
struct WantResults {
    kind: TestKind,
    libs: bool,
    block_line: usize,
    source: String,
}

struct Case {
    rel: String,
    line: usize,
    source: String,
    libs: bool,
    expected: Expected,
}

#[derive(Debug)]
enum Expected {
    Stdout(Vec<String>),
    Stderr(Vec<String>),
}

#[derive(Default)]
struct Scan {
    blocks: usize,
    /// skip 类别（保持出现次序，供合计统计）。
    skips: Vec<String>,
    cases: Vec<Case>,
    /// 该文件的首个违例："rel:line: 消息"。
    error: Option<String>,
}

fn scan(rel: &str, text: &str) -> Scan {
    let lines: Vec<&str> = text.lines().map(|l| l.trim_end_matches('\r')).collect();
    let mut cases = Vec::new();
    let mut skips = Vec::new();
    let mut blocks = 0usize;
    let mut errors: Vec<(usize, String)> = Vec::new();
    let mut err = |line: usize, msg: String| errors.push((line, msg));
    let mut fenced: Option<String> = None;
    let mut target: Option<Target> = None;
    // 待挂靠的 ZIO_TEST（空行可间隔；遇到目标块头挂靠，其他非空行即孤立）。
    let mut pending: Option<(usize, Annotation)> = None;
    let mut want_results: Option<WantResults> = None;
    let mut i = 0usize;
    while i < lines.len() {
        let line = lines[i];
        // 任意 `#+BEGIN_*` 块内部：目标 SRC 收集正文；其余块（EXAMPLE、
        // COMMENT、其他语言的 SRC…）里的 ZIO_TEST/RESULTS 都是惰性文本。
        if let Some(kind) = fenced.take() {
            if end_block(line, &kind) {
                if kind == "SRC"
                    && let Some(t) = target.take()
                {
                    blocks += 1;
                    match t.ann {
                        Some((dline, Annotation::Run(kind, libs))) => {
                            if t.eval_disabled {
                                err(dline, ":eval never/no 与 stdout/stderr 注解冲突".into());
                            } else {
                                want_results = Some(WantResults {
                                    kind,
                                    libs,
                                    block_line: t.line,
                                    source: t.body.join("\n"),
                                });
                            }
                        }
                        Some((_, Annotation::Skip { class })) => skips.push(class),
                        None => {
                            let msg = if t.eval_disabled {
                                ":eval never/no 禁跑块也必须显式 #+ZIO_TEST: skip <类别> <理由>"
                            } else {
                                "缺 #+ZIO_TEST 注解（stdout [libs] / stderr [libs] / skip <类别> <理由>）"
                            };
                            err(t.line, msg.to_string());
                        }
                    }
                }
            } else {
                if let Some(t) = target.as_mut() {
                    t.body.push(unescape_org_line(line));
                }
                fenced = Some(kind);
            }
            i += 1;
            continue;
        }
        // stdout/stderr 块结束后：下一个非空行必须是 #+RESULTS:（空行可间隔）。
        if let Some(want) = want_results.take() {
            if is_blank(line) {
                want_results = Some(want);
                i += 1;
                continue;
            }
            if results_marker(line) {
                match parse_results(&lines, i) {
                    Ok((expected_lines, next)) => {
                        let empty_stderr = matches!(want.kind, TestKind::Stderr)
                            && expected_lines.iter().all(|l| l.trim().is_empty());
                        if empty_stderr {
                            err(
                                i + 1,
                                "stderr 期望不能为空：须给出稳定诊断子串（或改用 skip 类别）"
                                    .to_string(),
                            );
                        } else {
                            let expected = match want.kind {
                                TestKind::Stdout => Expected::Stdout(expected_lines),
                                TestKind::Stderr => Expected::Stderr(expected_lines),
                            };
                            cases.push(Case {
                                rel: rel.to_string(),
                                line: want.block_line,
                                source: want.source,
                                libs: want.libs,
                                expected,
                            });
                        }
                        i = next;
                        continue;
                    }
                    Err(msg) => {
                        // 期望块没读完，无法继续可靠扫描。
                        err(i + 1, msg);
                        break;
                    }
                }
            }
            err(
                want.block_line,
                "缺期望：stdout/stderr 块之后必须有 #+RESULTS: 期望块".into(),
            );
            // 落到下面按普通行继续处理。
        }
        if results_marker(line) {
            err(
                i + 1,
                "孤立或重复的 #+RESULTS：只允许紧随 stdout/stderr 源块之后".into(),
            );
            i += 1;
            continue;
        }
        if let Some(payload) = colon_keyword(line, "ZIO_TEST") {
            match classify_payload(payload) {
                Ok(ann) => {
                    if let Some((old, _)) = pending.replace((i + 1, ann)) {
                        err(old, "连续多条 #+ZIO_TEST：重复或未挂靠到源块".into());
                    }
                }
                Err(msg) => err(i + 1, msg),
            }
            i += 1;
            continue;
        }
        if let Some((kind, args)) = begin_block(line) {
            let mut toks = args.split_whitespace();
            let lang = toks.next().unwrap_or("");
            let is_target = kind == "SRC"
                && (lang.eq_ignore_ascii_case("zio") || lang.eq_ignore_ascii_case("lisp"));
            if is_target {
                let rest = args.split_once(char::is_whitespace).map_or("", |(_, r)| r);
                target = Some(Target {
                    eval_disabled: header_eval_disabled(rest),
                    line: i + 1,
                    ann: pending.take(),
                    body: Vec::new(),
                });
                fenced = Some("SRC".to_string());
                i += 1;
                continue;
            }
            // 只有字面块对内部指令不透明（EXAMPLE/COMMENT/EXPORT 与非目标
            // SRC）；QUOTE/CENTER 等普通块不遮蔽，落到下方按活语法继续。
            if matches!(kind.as_str(), "EXAMPLE" | "COMMENT" | "EXPORT" | "SRC") {
                if let Some((old, _)) = pending.take() {
                    err(old, "孤立的 #+ZIO_TEST：必须紧邻 zio/lisp 源块".into());
                }
                fenced = Some(kind);
                i += 1;
                continue;
            }
        }
        if !is_blank(line)
            && let Some((old, _)) = pending.take()
        {
            err(old, "孤立的 #+ZIO_TEST：必须紧邻 zio/lisp 源块".into());
        }
        i += 1;
    }
    if let Some((old, _)) = pending {
        err(old, "孤立的 #+ZIO_TEST：必须紧邻 zio/lisp 源块".into());
    }
    if let Some(w) = want_results {
        err(
            w.block_line,
            "缺期望：stdout/stderr 块之后必须有 #+RESULTS: 期望块".into(),
        );
    }
    if let Some(t) = target {
        err(t.line, "源块没有闭合的 #+END_SRC".into());
    }
    Scan {
        blocks,
        skips,
        cases,
        error: errors.first().map(|(l, m)| format!("{rel}:{l}: {m}")),
    }
}

/// 解析 `#+RESULTS:`（0-based 行下标 `marker_idx`）之后的期望内容。
/// 返回 (期望行, 结果元素之后第一个未消费行的 0-based 下标)。
fn parse_results(lines: &[&str], marker_idx: usize) -> Result<(Vec<String>, usize), String> {
    let mut i = marker_idx + 1;
    while i < lines.len() && is_blank(lines[i]) {
        i += 1;
    }
    if i >= lines.len() {
        return Ok((Vec::new(), i));
    }
    if let Some((kind, args)) = begin_block(lines[i]) {
        let close = if kind == "EXAMPLE" {
            "EXAMPLE"
        } else if kind == "SRC" {
            let first = args.split_whitespace().next().unwrap_or("");
            if !first.eq_ignore_ascii_case("text") {
                return Err(format!(
                    "#+RESULTS: 后的 #+BEGIN_SRC {first} 不是期望展示（仅支持 src text）"
                ));
            }
            "SRC"
        } else {
            return Err(format!(
                "#+RESULTS: 后只允许 example、: 固定宽度行或 src text，遇到 {kind}"
            ));
        };
        let mut body = Vec::new();
        let mut j = i + 1;
        loop {
            if j >= lines.len() {
                return Err(format!("#+BEGIN_{close} 没有闭合"));
            }
            if end_block(lines[j], close) {
                return Ok((body, j + 1));
            }
            body.push(lines[j].to_string());
            j += 1;
        }
    }
    if fixed_width_content(lines[i]).is_some() {
        let mut body: Vec<String> = Vec::new();
        let mut pending_blanks = 0usize; // 物理空行
        let mut content_len = 0usize; // 最近一次显式内容行之后的长度
        let mut j = i;
        while j < lines.len() {
            let l = lines[j];
            if is_blank(l) {
                pending_blanks += 1;
            } else if let Some(content) = fixed_width_content(l) {
                body.extend(std::iter::repeat_n(String::new(), pending_blanks));
                pending_blanks = 0;
                body.push(content);
                content_len = body.len();
            } else {
                break;
            }
            j += 1;
        }
        // 结尾的物理空行属于下一个元素；显式独占的 `:` 行是明确的空输出行，
        // 始终保留（println 产生的空行必须可断言）。
        body.truncate(content_len);
        return Ok((body, j - pending_blanks));
    }
    // 其后不是任何可识别的期望承载：空结果。
    Ok((Vec::new(), i))
}

// ── 进程执行 ─────────────────────────────────────────────────────────

/// `case_scratch` 是该用例独有的目录：`work/` 作空 cwd，stdin/stdout/stderr
/// 写在 cwd 之外的 case_scratch 下，并行用例互不可见。
fn run_case(case: &Case, case_scratch: &Path, libs_dir: &Path) -> Result<(), String> {
    let input_path = case_scratch.join("stdin.zio");
    let out_path = case_scratch.join("stdout");
    let err_path = case_scratch.join("stderr");
    std::fs::write(&input_path, format!("{}\n", case.source))
        .map_err(|e| format!("写 stdin 临时文件失败: {e}"))?;
    let stdin =
        std::fs::File::open(&input_path).map_err(|e| format!("打开 stdin 临时文件失败: {e}"))?;
    let stdout_file =
        std::fs::File::create(&out_path).map_err(|e| format!("建 stdout 临时文件失败: {e}"))?;
    let stderr_file =
        std::fs::File::create(&err_path).map_err(|e| format!("建 stderr 临时文件失败: {e}"))?;
    let work = case_scratch.join("work");
    std::fs::create_dir_all(&work).map_err(|e| format!("建立用例 cwd 失败: {e}"))?;

    // 明确参数序：--lib-dir 在前，脚本 `-` 在后。
    let mut command = Command::new(env!("CARGO_BIN_EXE_zio-cli"));
    if case.libs {
        command.arg("--lib-dir").arg(libs_dir);
    }
    command
        .arg("-")
        .current_dir(&work)
        .stdin(Stdio::from(stdin))
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file));
    // 子进程看不到任何 ZIO_* 环境变量（含 ZIO_PATH）；除 libs token 的
    // --lib-dir 外不传任何授权，语言根只追加这个空临时目录，没有仓库根
    // 授权。工作区隔离，不是安全沙箱。
    for key in std::env::vars_os().map(|(k, _)| k) {
        if key.to_string_lossy().starts_with("ZIO_") {
            command.env_remove(&key);
        }
    }
    command.env("RUST_MIN_STACK", "134217728");
    let mut child = command
        .spawn()
        .map_err(|e| format!("spawn zio-cli 失败: {e}"))?;
    let deadline = Instant::now() + PER_CASE_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait(); // 回收，不留僵尸进程
                    break None;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => {
                // 收尾同样要回收：不留一个可能还在跑的子进程。
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("等待 zio-cli 失败: {e}"));
            }
        }
    };
    let stdout =
        std::fs::read_to_string(&out_path).map_err(|e| format!("读 stdout 临时文件失败: {e}"))?;
    let stderr =
        std::fs::read_to_string(&err_path).map_err(|e| format!("读 stderr 临时文件失败: {e}"))?;
    let _ = std::fs::remove_file(&input_path);
    let _ = std::fs::remove_file(&out_path);
    let _ = std::fs::remove_dir_all(&work);
    let _ = std::fs::remove_file(&err_path);

    let Some(status) = status else {
        return Err(format!(
            "挂死：超过 {}s 已终止\nstdout: {stdout}\nstderr: {stderr}",
            PER_CASE_TIMEOUT.as_secs()
        ));
    };
    match &case.expected {
        Expected::Stdout(expected) => {
            if !status.success() {
                return Err(format!("应当成功退出，实际 {status:?}\nstderr: {stderr}"));
            }
            // 空就是空：stderr 里连一个换行都不允许。
            if !stderr.is_empty() {
                return Err(format!("成功用例要求 stderr 为空，实际:\n{stderr}"));
            }
            // lines() 只统一 \r\n 与结尾换行差异；其余逐行严格比较，不 trim 空白。
            if !stdout.lines().eq(expected.iter().map(String::as_str)) {
                return Err(format!(
                    "stdout 逐行不符\n--- 期望 ---\n{}\n--- 实际 ---\n{stdout}",
                    expected.join("\n")
                ));
            }
            Ok(())
        }
        Expected::Stderr(expected) => {
            if status.code() != Some(1) {
                return Err(format!(
                    "应当以普通失败退出 1（崩溃码/信号不算通过），实际 {status:?}\nstdout: {stdout}\nstderr: {stderr}"
                ));
            }
            let missing: Vec<&str> = expected
                .iter()
                .map(String::as_str)
                .filter(|l| !l.is_empty() && !stderr.contains(*l))
                .collect();
            if !missing.is_empty() {
                return Err(format!(
                    "stderr 缺少稳定诊断子串 {missing:?}\nstderr: {stderr}"
                ));
            }
            Ok(())
        }
    }
}

/// create_dir 保证全新唯一根：不复用旧 PID 的残留目录。
fn unique_temp_dir(base: &str) -> std::io::Result<PathBuf> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    for attempt in 0..64u32 {
        let dir =
            std::env::temp_dir().join(format!("{base}-{}-{nanos:x}-{attempt}", std::process::id()));
        match std::fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::other("无法建立唯一临时根目录"))
}

// ── 语料合同 ─────────────────────────────────────────────────────────

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("cli crate lives at langs/cli below workspace root")
        .to_path_buf()
}

/// 递归收集 `.org` 文件。`entry.file_type()` 不跟符号链接：只走真实目录、
/// 只收普通文件，避免遍历逃逸与环；读目录/条目错误向上传播，不静默漏测。
fn org_files(dir: &Path, into: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let path = entry.path();
        if file_type.is_dir() {
            org_files(&path, into)?;
        } else if file_type.is_file() && path.extension().is_some_and(|ext| ext == "org") {
            into.push(path);
        }
    }
    Ok(())
}

#[test]
fn org_corpus_zio_blocks_carry_stable_test_metadata() {
    let root = workspace_root();
    let real_checkout = root.join(".git").exists();
    let corpus_dirs = [root.join("docs/book"), root.join("apps/site/content")];
    let present: Vec<&PathBuf> = corpus_dirs.iter().filter(|d| d.is_dir()).collect();
    if present.is_empty() {
        if real_checkout {
            panic!("真实 checkout 中找不到 docs/book 与 apps/site/content：语料目录缺失");
        }
        eprintln!("打包 crate 不带 Org 语料；跳过 org_syntax_contract");
        return;
    }
    if real_checkout && present.len() < corpus_dirs.len() {
        let missing: Vec<String> = corpus_dirs
            .iter()
            .filter(|d| !d.is_dir())
            .map(|d| d.display().to_string())
            .collect();
        panic!("真实 checkout 缺少语料目录: {missing:?}");
    }

    let mut files = Vec::new();
    for dir in &present {
        org_files(dir, &mut files)
            .unwrap_or_else(|e| panic!("遍历语料目录 {} 失败: {e}", dir.display()));
    }
    files.sort();
    assert!(!files.is_empty(), "语料目录存在但没有任何 .org 文件");

    // 每文件报首错并聚合；干净的文件才产生可执行用例。
    let mut cases = Vec::new();
    let mut file_errors = Vec::new();
    let mut total_blocks = 0usize;
    let mut all_skips = Vec::new();
    for path in &files {
        let rel = path
            .strip_prefix(&root)
            .expect("corpus lives under workspace root")
            .to_string_lossy()
            .replace('\\', "/");
        match std::fs::read_to_string(path) {
            Ok(text) => {
                let scanned = scan(&rel, &text);
                total_blocks += scanned.blocks;
                all_skips.extend(scanned.skips);
                match scanned.error {
                    Some(error) => file_errors.push(error),
                    None => cases.extend(scanned.cases),
                }
            }
            Err(e) => file_errors.push(format!("{rel}: 读取失败: {e}")),
        }
    }

    // ── 合计与 skip 统计 ──
    let mut skip_counts: BTreeMap<&str, usize> = BTreeMap::new();
    for class in &all_skips {
        *skip_counts.entry(class).or_default() += 1;
    }
    let stdout_cases = cases
        .iter()
        .filter(|c| matches!(c.expected, Expected::Stdout(_)))
        .count();
    eprintln!(
        "org-syntax contract: {} 个 .org，{} 个 zio/lisp 源块，待执行 {}（stdout {stdout_cases} / stderr {}），skip {} 条 {:?}，违例文件 {}",
        files.len(),
        total_blocks,
        cases.len(),
        cases.len() - stdout_cases,
        all_skips.len(),
        skip_counts,
        file_errors.len()
    );

    if !file_errors.is_empty() {
        panic!(
            "Org 源块契约未通过：{} 个文件有违例（各报首错）\n{}",
            file_errors.len(),
            file_errors.join("\n")
        );
    }
    assert!(
        !cases.is_empty(),
        "语料没有任何可执行的 stdout/stderr 用例：全部 skip 或目录指向有误"
    );

    // ── 有界 worker 并发执行（cap 4–8；与 conformance 同一索引分发模式）──
    let scratch = unique_temp_dir("zio-org-syntax").expect("建立唯一临时根");
    let libs_dir = root.join("libs");
    let workers = std::thread::available_parallelism()
        .map_or(4, |n| n.get())
        .clamp(4, 8)
        .min(cases.len().max(1));
    let next = AtomicUsize::new(0);
    let failures: Vec<String> = std::thread::scope(|s| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                s.spawn(|| {
                    let mut local = Vec::new();
                    loop {
                        let idx = next.fetch_add(1, Ordering::Relaxed);
                        if idx >= cases.len() {
                            break;
                        }
                        let case = &cases[idx];
                        // 每例独立空目录（create_dir 全新，不复用旧目录）：
                        // 块可能写文件，互不可见。
                        let case_dir = scratch.join(format!("case-{idx:04}"));
                        if let Err(e) = std::fs::create_dir(&case_dir) {
                            local.push(format!(
                                "{}:{}: 建立用例临时目录失败: {e}",
                                case.rel, case.line
                            ));
                            continue;
                        }
                        if let Err(e) = run_case(case, &case_dir, &libs_dir) {
                            local.push(format!("{}:{}: {e}", case.rel, case.line));
                        }
                        let _ = std::fs::remove_dir_all(&case_dir);
                    }
                    local
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|h| h.join().expect("org-syntax worker panicked"))
            .collect()
    });
    let _ = std::fs::remove_dir_all(&scratch);
    assert!(
        failures.is_empty(),
        "{} 个用例失败\n{}",
        failures.len(),
        failures.join("\n")
    );
}

// ── parser 行为回归（合同面，不逐条覆盖内部分支）────────────────────

fn scanned(text: &str) -> Scan {
    scan("doc.org", text)
}

fn scanned_ok(text: &str) -> Scan {
    let s = scanned(text);
    assert!(
        s.error.is_none(),
        "意外诊断: {}",
        s.error.unwrap_or_default()
    );
    s
}

fn scanned_err(text: &str) -> String {
    scanned(text).error.expect("应当有诊断")
}

#[test]
fn adjacent_directive_with_blank_lines_and_case_insensitive_keywords() {
    let s = scanned_ok(
        "#+zio_test: stdout\n\
         #+BEGIN_SRC zio\n\
         (println \"hi\")\n\
         #+END_SRC\n\
         #+RESULTS:\n\
         : hi\n",
    );
    assert_eq!(s.cases.len(), 1);
    assert_eq!(s.blocks, 1);
    assert_eq!(s.cases[0].source, "(println \"hi\")");
    assert!(matches!(
        &s.cases[0].expected,
        Expected::Stdout(lines) if lines == &vec!["hi".to_string()]
    ));
}

#[test]
fn blank_lines_between_directive_block_and_results_are_tolerated() {
    let s = scanned_ok(
        "#+ZIO_TEST: stdout\n\
         \n\
         #+BEGIN_SRC zio\n\
         (println \"a\")\n\
         \n\
         (println \"b\")\n\
         #+END_SRC\n\
         \n\
         #+RESULTS:\n\
         #+BEGIN_EXAMPLE\n\
         a\n\
         \n\
         b\n\
         #+END_EXAMPLE\n",
    );
    assert_eq!(s.cases.len(), 1);
    assert_eq!(s.cases[0].source, "(println \"a\")\n\n(println \"b\")");
    assert!(matches!(
        &s.cases[0].expected,
        Expected::Stdout(lines) if lines == &vec!["a".to_string(), String::new(), "b".to_string()]
    ));
}

#[test]
fn unannotated_block_is_diagnosed() {
    let e = scanned_err("#+BEGIN_SRC zio\n(+ 1 2)\n#+END_SRC\n");
    assert!(e.contains("doc.org:1"), "{e}");
    assert!(e.contains("缺 #+ZIO_TEST"), "{e}");
}

#[test]
fn orphan_directive_is_diagnosed() {
    let e = scanned_err("#+ZIO_TEST: stdout\n某段普通段落。\n");
    assert!(e.contains("孤立"), "{e}");
}

#[test]
fn duplicate_directives_are_diagnosed_and_nearest_wins() {
    let s = scanned(
        "#+ZIO_TEST: stderr\n\
         #+ZIO_TEST: stdout\n\
         #+BEGIN_SRC zio\n\
         (println 1)\n\
         #+END_SRC\n\
         #+RESULTS:\n\
         : 1\n",
    );
    let e = s.error.expect("应当有诊断");
    assert!(e.contains("doc.org:1") && e.contains("连续多条"), "{e}");
    assert_eq!(s.cases.len(), 1);
    assert!(matches!(s.cases[0].expected, Expected::Stdout(_)));
}

#[test]
fn skip_requires_known_class_and_reviewable_reason() {
    let e = scanned_err("#+ZIO_TEST: skip wat whatever\n#+BEGIN_SRC zio\n1\n#+END_SRC\n");
    assert!(e.contains("未知 skip 类别"), "{e}");

    let e = scanned_err("#+ZIO_TEST: skip planned\n#+BEGIN_SRC zio\n1\n#+END_SRC\n");
    assert!(e.contains("缺少可审查理由"), "{e}");

    let e = scanned_err("#+ZIO_TEST:\n#+BEGIN_SRC zio\n1\n#+END_SRC\n");
    assert!(e.contains("缺参数"), "{e}");

    let s = scanned_ok(
        "#+ZIO_TEST: skip known-gap 等 M1 Phase 5 补齐 quot 后再启用\n\
         #+BEGIN_SRC zio\n(quot 7 2)\n#+END_SRC\n",
    );
    assert!(s.cases.is_empty());
    assert_eq!(s.skips, vec!["known-gap"]);
}

#[test]
fn skip_block_may_not_keep_stale_results() {
    let e = scanned_err(
        "#+ZIO_TEST: skip planned 待迁移\n\
         #+BEGIN_SRC zio\n1\n#+END_SRC\n\
         #+RESULTS:\n\
         : 1\n",
    );
    assert!(e.contains("孤立或重复"), "{e}");
}

#[test]
fn eval_disabled_blocks_require_explicit_skip_and_conflict_with_run() {
    // 无注解：不允许走例外，每个块都要有可审查的处置。
    let e = scanned_err("#+BEGIN_SRC zio :eval never\n(error \"不运行\")\n#+END_SRC\n");
    assert!(e.contains("显式 #+ZIO_TEST: skip"), "{e}");

    let e = scanned_err("#+BEGIN_SRC zio :eval no\n1\n#+END_SRC\n");
    assert!(e.contains("显式 #+ZIO_TEST: skip"), "{e}");

    // 显式 skip + 理由：合法，跳过执行。
    let s = scanned_ok(
        "#+ZIO_TEST: skip planned 禁跑展示块\n\
         #+BEGIN_SRC zio :eval never\n1\n#+END_SRC\n",
    );
    assert_eq!(s.skips, vec!["planned"]);
    assert!(s.cases.is_empty());

    // 冲突：禁跑块标 stdout。
    let e = scanned_err(
        "#+ZIO_TEST: stdout\n\
         #+BEGIN_SRC zio :eval never\n(println 1)\n#+END_SRC\n",
    );
    assert!(e.contains("冲突"), "{e}");
}

#[test]
fn unescaping_removes_only_org_comma_escapes() {
    let s = scanned_ok(
        "#+ZIO_TEST: stdout\n\
         #+BEGIN_SRC zio\n\
         ,*强调*,\n\
         ,,*双逗号星\n\
         ,#+结果行\n\
         ,普通逗号\n\
         (f 1, 2)\n\
         #+END_SRC\n\
         #+RESULTS:\n\
         #+BEGIN_EXAMPLE\n\
         .\n\
         #+END_EXAMPLE\n",
    );
    assert_eq!(
        s.cases[0].source,
        "*强调*,\n,*双逗号星\n#+结果行\n,普通逗号\n(f 1, 2)"
    );
}

#[test]
fn results_supports_src_text_fixed_width_and_empty() {
    let s = scanned_ok(
        "#+ZIO_TEST: stdout\n\
         #+BEGIN_SRC zio\n(print \"x\")\n#+END_SRC\n\
         \n\
         #+RESULTS:\n\
         #+BEGIN_SRC text\n\
         x\n\
         #+END_SRC\n",
    );
    assert!(matches!(
        &s.cases[0].expected,
        Expected::Stdout(lines) if lines == &vec!["x".to_string()]
    ));

    // 中间物理空行是结果空行；显式独占 `:` 行也是空输出行且结尾保留。
    let s = scanned_ok(
        "#+ZIO_TEST: stdout\n\
         #+BEGIN_SRC zio\n1\n#+END_SRC\n\
         #+RESULTS:\n\
         : one\n\
         :   indented\n\
         \n\
         : two\n\
         :\n",
    );
    assert!(matches!(
        &s.cases[0].expected,
        Expected::Stdout(lines)
            if lines
                == &vec![
                    "one".to_string(),
                    "  indented".to_string(),
                    String::new(),
                    "two".to_string(),
                    String::new(),
                ]
    ));

    // 结尾的物理空行属于下一元素，不算结果内容。
    let s = scanned_ok(
        "#+ZIO_TEST: stdout\n\
         #+BEGIN_SRC zio\n1\n#+END_SRC\n\
         #+RESULTS:\n\
         : a\n\
         \n\
         后续段落。\n",
    );
    assert!(matches!(
        &s.cases[0].expected,
        Expected::Stdout(lines) if lines == &vec!["a".to_string()]
    ));

    let s = scanned_ok(
        "#+ZIO_TEST: stdout\n\
         #+BEGIN_SRC zio\nnil\n#+END_SRC\n\
         \n\
         #+RESULTS:\n\
         \n\
         下一节正文。\n",
    );
    assert!(matches!(
        &s.cases[0].expected,
        Expected::Stdout(lines) if lines.is_empty()
    ));
}

#[test]
fn missing_and_duplicate_expectations_are_diagnosed() {
    let e =
        scanned_err("#+ZIO_TEST: stdout\n#+BEGIN_SRC zio\n(println 1)\n#+END_SRC\n\n后续段落。\n");
    assert!(e.contains("缺期望"), "{e}");

    let e = scanned_err(
        "#+ZIO_TEST: stdout\n\
         #+BEGIN_SRC zio\n(println 1)\n#+END_SRC\n\
         #+RESULTS:\n\
         : 1\n\
         #+RESULTS:\n\
         : 1\n",
    );
    assert!(e.contains("孤立或重复"), "{e}");
}

#[test]
fn stderr_annotation_parses_to_stderr_expectation() {
    let s = scanned_ok(
        "#+ZIO_TEST: stderr\n\
         #+BEGIN_SRC zio\n(car nil)\n#+END_SRC\n\
         #+RESULTS:\n\
         #+BEGIN_EXAMPLE\n\
         Error: type-error\n\
         #+END_EXAMPLE\n",
    );
    assert!(matches!(
        &s.cases[0].expected,
        Expected::Stderr(lines) if lines == &vec!["Error: type-error".to_string()]
    ));
}

#[test]
fn directives_inside_example_comment_and_other_src_are_inert() {
    let s = scanned(
        "#+BEGIN_EXAMPLE\n\
         #+ZIO_TEST: stdout\n\
         #+RESULTS:\n\
         #+END_EXAMPLE\n\
         \n\
         #+BEGIN_COMMENT\n\
         #+ZIO_TEST: stdout\n\
         #+END_COMMENT\n\
         \n\
         #+BEGIN_SRC python\n\
         #+ZIO_TEST: stdout\n\
         #+END_SRC\n\
         \n\
         #+BEGIN_SRC zio\n\
         (+ 1 2)\n\
         #+END_SRC\n\
         \n\
         #+BEGIN_QUOTE\n\
         #+ZIO_TEST: stdout\n\
         #+BEGIN_SRC zio\n\
         (println 1)\n\
         #+END_SRC\n\
         #+RESULTS:\n\
         : 1\n\
         #+END_QUOTE\n",
    );
    // 字面块内惰性；QUOTE 是普通块，其内的 SRC 与指令按活语法扫描出用例。
    let e = s.error.expect("应当有诊断");
    assert!(
        e.contains("doc.org:14") && e.contains("缺 #+ZIO_TEST"),
        "{e}"
    );
    assert_eq!(s.cases.len(), 1);
    assert_eq!(s.cases[0].source, "(println 1)");
    assert!(matches!(
        &s.cases[0].expected,
        Expected::Stdout(lines) if lines == &vec!["1".to_string()]
    ));
}

#[test]
fn lowercase_block_markers_are_recognized() {
    let s = scanned_ok(
        "#+ZIO_TEST: stdout\n\
         #+begin_src zio\n\
         (println 1)\n\
         #+end_src\n\
         #+RESULTS:\n\
         : 1\n",
    );
    assert_eq!(s.cases.len(), 1);
}

#[test]
fn non_target_languages_are_ignored() {
    let s = scanned_ok(
        "#+BEGIN_SRC text\nhello\n#+END_SRC\n\
         #+BEGIN_SRC python\nprint(1)\n#+END_SRC\n",
    );
    assert!(s.cases.is_empty());
    assert_eq!(s.blocks, 0);
}

#[test]
fn libs_token_is_the_only_extra_runner_authorization() {
    let s = scanned_ok(
        "#+ZIO_TEST: stdout libs\n\
         #+BEGIN_SRC zio\n(println 1)\n#+END_SRC\n\
         #+RESULTS:\n\
         : 1\n",
    );
    assert!(s.cases[0].libs);

    let s = scanned_ok(
        "#+ZIO_TEST: stderr libs\n\
         #+BEGIN_SRC zio\n(car nil)\n#+END_SRC\n\
         #+RESULTS:\n\
         #+BEGIN_EXAMPLE\n\
         Error: type-error\n\
         #+END_EXAMPLE\n",
    );
    assert!(s.cases[0].libs);

    let e = scanned_err("#+ZIO_TEST: stdout network\n#+BEGIN_SRC zio\n1\n#+END_SRC\n");
    assert!(e.contains("只接受可选 token libs"), "{e}");

    let e = scanned_err("#+ZIO_TEST: stdout libs libs\n#+BEGIN_SRC zio\n1\n#+END_SRC\n");
    assert!(e.contains("libs"), "{e}");

    let e = scanned_err("#+ZIO_TEST: skip libs 理由\n#+BEGIN_SRC zio\n1\n#+END_SRC\n");
    assert!(e.contains("未知 skip 类别"), "{e}");
}

#[test]
fn unterminated_target_block_is_diagnosed() {
    let e = scanned_err("#+BEGIN_SRC zio\n(println 1)\n");
    assert!(e.contains("没有闭合"), "{e}");
}

/// 进程级回归：run_case 对真实 zio-cli 的成功/失败/不符三条边界。
#[test]
fn runner_executes_cases_against_the_real_cli() {
    let scratch = unique_temp_dir("zio-org-syntax-runner").expect("建立唯一临时根");
    let case_dir = scratch.join("case");
    std::fs::create_dir(&case_dir).expect("建立用例目录");
    let libs_dir = scratch.join("libs"); // 存在但未被 libs=false 用例引用
    std::fs::create_dir(&libs_dir).expect("建立 libs 目录");
    let case = |source: &str, expected: Expected| Case {
        rel: "t.org".to_string(),
        line: 1,
        source: source.to_string(),
        libs: false,
        expected,
    };
    run_case(
        &case("(println \"hi\")", Expected::Stdout(vec!["hi".to_string()])),
        &case_dir,
        &libs_dir,
    )
    .expect("stdout 用例应通过");
    run_case(
        &case(
            "(car nil)",
            Expected::Stderr(vec!["type error".to_string()]),
        ),
        &case_dir,
        &libs_dir,
    )
    .expect("stderr 用例应通过");
    let err = run_case(
        &case(
            "(println \"hi\")",
            Expected::Stdout(vec!["other".to_string()]),
        ),
        &case_dir,
        &libs_dir,
    )
    .expect_err("stdout 不符应失败");
    assert!(err.contains("stdout 逐行不符"), "{err}");
    let _ = std::fs::remove_dir_all(&scratch);
}

/// 并发回归：两个不同 stdout 的用例并行运行，每例独立 I/O 文件互不截断。
#[test]
fn parallel_cases_have_independent_io_files() {
    let scratch = unique_temp_dir("zio-org-syntax-parallel").expect("建立唯一临时根");
    let libs_dir = scratch.join("libs");
    std::fs::create_dir(&libs_dir).expect("建立 libs 目录");
    let make = |ch: char, dir: &Path| {
        std::fs::create_dir(dir).expect("建立用例目录");
        Case {
            rel: "t.org".to_string(),
            line: 1,
            source: format!("(println \"{ch}\")"),
            libs: false,
            expected: Expected::Stdout(vec![ch.to_string()]),
        }
    };
    let case_a = make('a', &scratch.join("case-a"));
    let case_b = make('b', &scratch.join("case-b"));
    for _ in 0..4 {
        std::thread::scope(|s| {
            let a = s.spawn(|| run_case(&case_a, &scratch.join("case-a"), &libs_dir));
            let b = s.spawn(|| run_case(&case_b, &scratch.join("case-b"), &libs_dir));
            a.join().unwrap().expect("A 用例应通过");
            b.join().unwrap().expect("B 用例应通过");
        });
    }
    let _ = std::fs::remove_dir_all(&scratch);
}

/// cwd 隔离边界：块内写 cwd 的文件必须落在该用例自己的空 `work/` 里——
/// 用例内能读回（证明写入就在 run_case 给的 cwd），而用例根、相邻用例
/// 目录与测试进程自己的 cwd（仓库根）都不得出现该文件；用例收尾后
/// `work/` 连同 I/O 文件一起清空。
#[test]
fn case_file_writes_stay_inside_the_cases_own_work_dir() {
    let scratch = unique_temp_dir("zio-org-syntax-isolation").expect("建立唯一临时根");
    let case_dir = scratch.join("case-0000");
    std::fs::create_dir(&case_dir).expect("建立用例目录");
    let probe_dir = scratch.join("case-0001"); // 相邻用例：不得被写入
    std::fs::create_dir(&probe_dir).expect("建立相邻用例目录");
    let libs_dir = scratch.join("libs"); // 存在但未被 libs=false 用例引用
    std::fs::create_dir(&libs_dir).expect("建立 libs 目录");
    let repo_cwd = std::env::current_dir().expect("读取测试进程 cwd");
    assert!(
        !repo_cwd.join("note.txt").exists(),
        "前置：测试进程 cwd 不应已有 note.txt"
    );
    let case = Case {
        rel: "t.org".to_string(),
        line: 1,
        source: "(spit \"note.txt\" \"hello\")\n(println (slurp \"note.txt\"))".to_string(),
        libs: false,
        expected: Expected::Stdout(vec!["hello".to_string()]),
    };
    // slurp 读回成功本身就钉住「写入落在 run_case 的空 cwd」这一半边界。
    run_case(&case, &case_dir, &libs_dir).expect("写文件的用例应通过");
    // 另一半边界：不得泄漏到用例根、相邻用例或测试进程 cwd；
    // 用例收尾后 case_dir 应被清空（I/O 文件与 work/ 一并删除）。
    for leak in [
        case_dir.join("note.txt"),
        probe_dir.join("note.txt"),
        repo_cwd.join("note.txt"),
    ] {
        assert!(!leak.exists(), "块内 spit 泄漏到 {}", leak.display());
    }
    let leftovers: Vec<_> = std::fs::read_dir(&case_dir)
        .expect("读取用例根")
        .collect::<Result<_, _>>()
        .expect("遍历用例根");
    assert!(
        leftovers.is_empty(),
        "用例收尾后应无残留: {:?}",
        leftovers.iter().map(|e| e.file_name()).collect::<Vec<_>>()
    );
    let _ = std::fs::remove_dir_all(&scratch);
}

/// libs token 端到端（ADR-087 §3 消费迁移）：真实仓库库根下声明
/// `(shape cl)` 的模块经 zio/shape/cl Shape 面展开方言宏并产出确定
/// stdout——原 `(require :std.cl)` 装载随 libs/std/cl.zio 退役。
#[test]
fn libs_token_loads_shape_cl_module_from_repo() {
    let libs_dir = workspace_root().join("libs");
    if !libs_dir.join("zio/shape/cl.zio").is_file() {
        eprintln!("打包 crate 不带 libs/；跳过 libs 加载回归");
        return;
    }
    let scratch = unique_temp_dir("zio-org-syntax-libs").expect("建立唯一临时根");
    let case_dir = scratch.join("case");
    std::fs::create_dir(&case_dir).expect("建立用例目录");
    let case = Case {
        rel: "t.org".to_string(),
        line: 1,
        // 显式 (export) + R-MOD-13 require :as 调用方：不依赖旧根环境直读
        // 模块表。dolist 体保留真实 Shape 方言验收；其展开当前依赖
        // M1 Phase 3 定义处卫生（ModuleShapeJoin/MacroScopeJoin 修复后
        // 此例应产出 1/2/3 三行 stdout）。
        source: "(module zio/demo (edition 1) (shape cl)\n  (export [demo])\n  (defn demo []\n    (dolist [x [1 2 3]] (println x))\n    nil))\n(require [zio/demo :as demo-mod])\n(demo-mod/demo)".to_string(),
        libs: true,
        expected: Expected::Stdout(vec!["1".to_string(), "2".to_string(), "3".to_string()]),
    };
    run_case(&case, &case_dir, &libs_dir).expect("libs 用例应通过");
    let _ = std::fs::remove_dir_all(&scratch);
}

#[test]
fn empty_stderr_expectation_is_a_violation() {
    // RESULTS: 后没有可识别内容 → 期望为空 → 违例。
    let e = scanned_err(
        "#+ZIO_TEST: stderr\n#+BEGIN_SRC zio\n(car nil)\n#+END_SRC\n#+RESULTS:\n\n后续段落。\n",
    );
    assert!(e.contains("stderr 期望不能为空"), "{e}");

    // 期望块里只有空白行 → 同样违例。
    let e = scanned_err(
        "#+ZIO_TEST: stderr\n\
         #+BEGIN_SRC zio\n(car nil)\n#+END_SRC\n\
         #+RESULTS:\n\
         #+BEGIN_EXAMPLE\n\
            \n\
         #+END_EXAMPLE\n",
    );
    assert!(e.contains("stderr 期望不能为空"), "{e}");
}

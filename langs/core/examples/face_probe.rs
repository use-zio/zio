//! 三面执行探针：把同一个 Zio 程序跑在三个 Rust 执行面上，并给出可比较的观察。
//!
//! 两个模式：
//!
//! - `--eval`：从 stdin 读 `{"name": "...", "source": "..."}`，在三个 Rust
//!   执行面（bootstrap AST 求值 / meta 元解释器 / bytecode VM）上各跑一遍，
//!   每面产出 `{ok, value, stdout, error, elapsed_ms}`，整体写成一个 JSON 对象。
//! - `--conformance <workspace_root>`：读
//!   `<workspace_root>/tests/conformance/manifest.tsv`，把全部用例在三个面上
//!   并行跑完，比对口径与
//!   `langs/core/tests/conformance_three_face_contract.rs` 完全一致（同一份
//!   stdout 拼接规则、同一份 `FACE_GAPS` 台账），输出结构化 JSON。
//!
//! 探针不自己发明判定口径：台账直接读那份合同测试的源码，所以台账改动后
//! 探针不会与合同漂移；台账读不出来时探针报错退出，而不是猜一个口径。
//!
//! 用法：
//!
//! ```text
//! cargo run -p zio-core --example face_probe -- --eval
//! cargo run -p zio-core --example face_probe -- --conformance .
//! ```

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde_json::{Map, Value as Json, json};
use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::bytecode;
use zio_core::interpreter;
use zio_core::io::CapturingIoHost;
use zio_core::mvalues;
use zio_core::value::Value;

/// 工作线程栈大小：meta 面是源码定义的求值器，递归深度由调用方给足
/// （与仓库其它地方的 `RUST_MIN_STACK=134217728` 同一口径）。
const WORKER_STACK: usize = 128 * 1024 * 1024;

/// 一个执行面。
#[derive(Clone, Copy, PartialEq, Eq, Debug, PartialOrd, Ord)]
enum Face {
    /// `bootstrap::eval_source`：AST 求值面。
    Bootstrap,
    /// `interpreter::eval_source`：源码定义的元解释器面。
    Meta,
    /// `bytecode::run_source`：指令 VM 面（权威面）。
    Vm,
}

impl Face {
    const ALL: [Face; 3] = [Face::Bootstrap, Face::Meta, Face::Vm];

    fn key(self) -> &'static str {
        match self {
            Face::Bootstrap => "bootstrap",
            Face::Meta => "meta",
            Face::Vm => "vm",
        }
    }
}

/// 单个执行面的观察结果。
#[derive(Clone)]
struct Observation {
    /// 程序是否成功求值。
    ok: bool,
    /// 主值的显示文本（`nil` 就是 `nil`）——与 WASM 面的 `value` 字段同形，
    /// 便于跨面直接比较。
    value: String,
    /// 退出协议在 stdout 上追加的那一行（多值时是 `v1; v2`）；主值为 nil
    /// 时按合同口径不追加，这里是空串。
    exit_text: String,
    /// 主值是否为 nil（决定 CLI 面是否打印最后一行）。
    value_is_nil: bool,
    /// 程序打印到 stdout 的全部文本。
    stdout: String,
    /// 错误文本（成功时为 None）。
    error: Option<String>,
    /// 该面的耗时（毫秒）。
    elapsed_ms: f64,
}

/// 单面单用例的判定。
struct Verdict {
    /// `pass` / `fail`（未通过比对）。
    status: &'static str,
    /// 参与比对的实际文本。
    observed: String,
    /// 失败原因（通过时为 None）。
    detail: Option<String>,
    /// 该面的原始观察。
    observation: Observation,
}

/// 一条用例。
struct Case {
    file: String,
    chapter: String,
    kind: String,
    expected: String,
    source: String,
}

/// 台账里的一条登记分歧。
struct Gap {
    file: String,
    face: Face,
    reason: String,
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    std::process::exit(run(&args));
}

fn run(args: &[String]) -> i32 {
    let mut mode: Option<&str> = None;
    let mut root: Option<PathBuf> = None;
    let mut ledger: Option<PathBuf> = None;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--eval" => mode = Some("eval"),
            "--conformance" => {
                mode = Some("conformance");
                index += 1;
                let Some(value) = args.get(index) else {
                    eprintln!("--conformance 需要一个工作区根路径参数");
                    return 2;
                };
                root = Some(PathBuf::from(value));
            }
            "--ledger" => {
                index += 1;
                let Some(value) = args.get(index) else {
                    eprintln!("--ledger 需要一个台账文件路径参数");
                    return 2;
                };
                ledger = Some(PathBuf::from(value));
            }
            "--help" | "-h" => {
                println!(
                    "usage:\n  face_probe --eval\n  face_probe --conformance <workspace_root> [--ledger <file>]"
                );
                return 0;
            }
            other => {
                eprintln!("未知参数：{other}");
                return 2;
            }
        }
        index += 1;
    }

    match mode {
        Some("eval") => match eval_mode() {
            Ok(report) => {
                println!("{report}");
                0
            }
            Err(message) => {
                eprintln!("{message}");
                1
            }
        },
        Some("conformance") => {
            let Some(root) = root else {
                eprintln!("--conformance 需要一个工作区根路径参数");
                return 2;
            };
            let ledger_path = ledger.unwrap_or_else(|| {
                root.join("langs/core/tests/conformance_three_face_contract.rs")
            });
            match conformance_mode(&root, &ledger_path) {
                Ok(report) => {
                    println!("{report}");
                    0
                }
                Err(message) => {
                    eprintln!("{message}");
                    1
                }
            }
        }
        _ => {
            eprintln!("需要 --eval 或 --conformance <workspace_root>");
            2
        }
    }
}

/// `--eval`：三个 Rust 面各跑一遍 stdin 里的程序。
fn eval_mode() -> Result<String, String> {
    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .map_err(|error| format!("读取 stdin 失败：{error}"))?;
    let request: Json =
        serde_json::from_str(&input).map_err(|error| format!("stdin 不是合法 JSON：{error}"))?;
    let name = request
        .get("name")
        .and_then(Json::as_str)
        .unwrap_or("scratch.zio")
        .to_string();
    let source = request
        .get("source")
        .and_then(Json::as_str)
        .ok_or_else(|| "stdin JSON 缺少 source 字段".to_string())?
        .to_string();

    let roots = RootSpec::Empty;
    let mut faces = Map::new();
    for face in Face::ALL {
        let observation = evaluate(face, &name, &source, &roots, None);
        faces.insert(face.key().to_string(), observation_json(&observation));
    }
    let report = json!({
        "mode": "eval",
        "name": name,
        "faces": Json::Object(faces),
    });
    serde_json::to_string_pretty(&report).map_err(|error| format!("序列化失败：{error}"))
}

/// `--conformance`：全部用例 × 三个面，并行跑完并比对。
fn conformance_mode(root: &Path, ledger_path: &Path) -> Result<String, String> {
    let manifest_path = root.join("tests/conformance/manifest.tsv");
    let manifest = std::fs::read_to_string(&manifest_path)
        .map_err(|error| format!("读取 {} 失败：{error}", manifest_path.display()))?;
    let cases = parse_manifest(&manifest, root)?;
    if cases.is_empty() {
        return Err("conformance 清单为空".to_string());
    }
    let gaps = load_ledger(ledger_path)?;

    let started = Instant::now();
    let results = run_all(root, &cases);
    let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;

    let mut case_reports = Vec::with_capacity(cases.len());
    let mut totals = Totals::default();
    let mut unregistered: Vec<Json> = Vec::new();
    let mut stale: Vec<Json> = Vec::new();

    for (index, case) in cases.iter().enumerate() {
        let mut faces = Map::new();
        let mut case_status = "pass";
        for face in Face::ALL {
            let verdict = &results[index][&face];
            // 台账登记过的分歧是「已知缺口」，不是新分歧；合同测试的台账
            // 与实际失败集互为镜像，两侧都要能看见。
            let registered = gaps
                .iter()
                .any(|gap| gap.file == case.file && gap.face == face);
            let status = match (verdict.status, registered) {
                ("pass", _) => "pass",
                ("fail", true) => "gap",
                _ => "fail",
            };
            match status {
                "pass" => totals.count(face, "pass"),
                "gap" => {
                    totals.count(face, "gap");
                    if case_status == "pass" {
                        case_status = "gap";
                    }
                }
                _ => {
                    totals.count(face, "fail");
                    if case_status != "fail" {
                        case_status = "fail";
                    }
                    unregistered.push(json!({
                        "file": case.file,
                        "face": face.key(),
                        "detail": verdict.detail.clone().unwrap_or_default(),
                    }));
                }
            }
            let mut entry = observation_json(&verdict.observation);
            if let Some(object) = entry.as_object_mut() {
                object.insert("status".to_string(), Json::String(status.to_string()));
                object.insert(
                    "observed".to_string(),
                    Json::String(verdict.observed.clone()),
                );
                if let Some(detail) = &verdict.detail {
                    object.insert("detail".to_string(), Json::String(detail.clone()));
                }
                if status == "gap" {
                    let reason = gaps
                        .iter()
                        .find(|gap| gap.file == case.file && gap.face == face)
                        .map(|gap| gap.reason.clone())
                        .unwrap_or_default();
                    object.insert("gap_reason".to_string(), Json::String(reason));
                }
            }
            faces.insert(face.key().to_string(), entry);
        }
        totals.total += 1;
        match case_status {
            "pass" => totals.pass += 1,
            "gap" => totals.gap += 1,
            _ => totals.fail += 1,
        }
        let elapsed_ms: f64 = Face::ALL
            .iter()
            .map(|face| results[index][face].observation.elapsed_ms)
            .sum();
        case_reports.push(json!({
            "file": case.file,
            "chapter": case.chapter,
            "kind": case.kind,
            "expected": case.expected,
            "source": case.source,
            "status": case_status,
            "elapsed_ms": elapsed_ms,
            "faces": Json::Object(faces),
        }));
    }

    // 台账条目若已闭合（该面现在通过），报 stale：合同测试要求摘除条目。
    for gap in &gaps {
        let still_failing = cases.iter().enumerate().any(|(index, case)| {
            case.file == gap.file && results[index][&gap.face].status == "fail"
        });
        if !still_failing {
            stale.push(json!({
                "file": gap.file,
                "face": gap.face.key(),
                "reason": gap.reason,
            }));
        }
    }

    let report = json!({
        "mode": "conformance",
        "workspace_root": root.to_string_lossy(),
        "ledger": ledger_path.to_string_lossy(),
        "cases": case_reports,
        "summary": {
            "total": totals.total,
            "pass": totals.pass,
            "gap": totals.gap,
            "fail": totals.fail,
            "by_face": totals.by_face_json(),
            "unregistered_failures": unregistered,
            "stale_gaps": stale,
        },
        "total_ms": elapsed_ms,
    });
    serde_json::to_string_pretty(&report).map_err(|error| format!("序列化失败：{error}"))
}

/// 汇总计数。
#[derive(Default)]
struct Totals {
    total: usize,
    pass: usize,
    gap: usize,
    fail: usize,
    by_face: BTreeMap<&'static str, BTreeMap<&'static str, usize>>,
}

impl Totals {
    fn count(&mut self, face: Face, status: &'static str) {
        *self
            .by_face
            .entry(face.key())
            .or_default()
            .entry(status)
            .or_default() += 1;
    }

    fn by_face_json(&self) -> Json {
        let mut map = Map::new();
        for face in Face::ALL {
            let counts = self.by_face.get(face.key());
            let value = json!({
                "pass": counts.and_then(|c| c.get("pass")).copied().unwrap_or(0),
                "gap": counts.and_then(|c| c.get("gap")).copied().unwrap_or(0),
                "fail": counts.and_then(|c| c.get("fail")).copied().unwrap_or(0),
            });
            map.insert(face.key().to_string(), value);
        }
        Json::Object(map)
    }
}

/// 模块根的两种形态：空根（只允许内联 `(module ...)`）与显式目录根。
enum RootSpec<'a> {
    Empty,
    Dirs(&'a [PathBuf]),
}

/// 解析 manifest.tsv，并把每个用例的源码读进来。
///
/// 行的切分口径与合同测试一致：原样按 `|` 切三段，不做额外 trim，
/// `expected` 保留原文（合同比较的是 `stdout.trim_end()` 与原文相等）。
fn parse_manifest(manifest: &str, root: &Path) -> Result<Vec<Case>, String> {
    let mut cases = Vec::new();
    for (number, line) in manifest.lines().enumerate() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = line.split('|').collect();
        if fields.len() != 3 {
            return Err(format!("manifest 第 {} 行不是三段：{line}", number + 1));
        }
        if !matches!(fields[1], "output" | "error") {
            return Err(format!(
                "manifest 第 {} 行的 kind 未知：{:?}（只能是 output 或 error）",
                number + 1,
                fields[1]
            ));
        }
        let path = root.join("tests/conformance").join(fields[0]);
        let source = std::fs::read_to_string(&path)
            .map_err(|error| format!("读取用例 {} 失败：{error}", path.display()))?;
        let chapter = fields[0].split('/').next().unwrap_or("misc").to_string();
        cases.push(Case {
            file: fields[0].to_string(),
            chapter,
            kind: fields[1].to_string(),
            expected: fields[2].to_string(),
            source,
        });
    }
    Ok(cases)
}

/// 读合同测试里的 `FACE_GAPS` 台账：台账的唯一定义处是那份合同，
/// 探针只读不改，因此两边不会漂移。
fn load_ledger(path: &Path) -> Result<Vec<Gap>, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| format!("读取台账 {} 失败：{error}", path.display()))?;
    let start = text
        .find("const FACE_GAPS")
        .ok_or_else(|| format!("{} 里找不到 FACE_GAPS 台账", path.display()))?;
    let body = &text[start..];
    let body = match body.find("= &[") {
        Some(offset) => &body[offset + "= &[".len()..],
        None => body,
    };
    let end = body
        .find("];")
        .ok_or_else(|| format!("{} 里的 FACE_GAPS 台账没有闭合", path.display()))?;
    let block = &body[..end];

    // 台账条目的形状是 `(文件, Face::变体, 理由)`。按字节位置扫描：字符串
    // 字面量与 `Face::` 标记各记自己的位置，再按位置配对（文件在标记之前、
    // 理由在标记之后）。
    let mut literals: Vec<(usize, String)> = Vec::new();
    let mut markers: Vec<(usize, Face)> = Vec::new();
    let mut offset = 0;
    while offset < block.len() {
        let rest = &block[offset..];
        let ch = rest.chars().next().expect("non-empty remainder");
        match ch {
            '"' => {
                let mut literal = String::new();
                let mut cursor = offset + ch.len_utf8();
                while cursor < block.len() {
                    let next = block[cursor..].chars().next().expect("char");
                    match next {
                        '\\' => {
                            let escaped = block[cursor + 1..].chars().next();
                            if let Some(escaped) = escaped {
                                literal.push(escaped);
                            }
                            cursor += 1 + escaped.map(char::len_utf8).unwrap_or(0);
                        }
                        '"' => {
                            cursor += 1;
                            break;
                        }
                        other => {
                            literal.push(other);
                            cursor += other.len_utf8();
                        }
                    }
                }
                literals.push((offset, literal));
                offset = cursor;
            }
            '/' if rest.starts_with("//") => {
                let newline = rest.find('\n').map(|pos| pos + 1).unwrap_or(rest.len());
                offset += newline;
            }
            'F' if rest.starts_with("Face::") => {
                let name: String = rest["Face::".len()..]
                    .chars()
                    .take_while(char::is_ascii_alphanumeric)
                    .collect();
                let face = match name.as_str() {
                    "Bootstrap" => Face::Bootstrap,
                    "Interpreter" => Face::Meta,
                    "Bytecode" => Face::Vm,
                    other => return Err(format!("台账里的 Face 变体未知：{other}")),
                };
                markers.push((offset, face));
                offset += "Face::".len() + name.len();
            }
            _ => offset += ch.len_utf8(),
        }
    }

    let mut gaps = Vec::new();
    for (marker_offset, face) in markers {
        let file = literals
            .iter()
            .rev()
            .find(|(position, _)| *position < marker_offset)
            .map(|(_, literal)| literal.clone())
            .ok_or_else(|| "台账条目缺少用例路径".to_string())?;
        let reason = literals
            .iter()
            .find(|(position, _)| *position > marker_offset)
            .map(|(_, literal)| literal.clone())
            .unwrap_or_default();
        gaps.push(Gap { file, face, reason });
    }
    if gaps.is_empty() {
        return Err(format!("{} 里的 FACE_GAPS 台账是空的", path.display()));
    }
    Ok(gaps)
}

/// 一个待跑的面 × 用例组合。
#[derive(Clone, Copy)]
struct Job {
    case: usize,
    face: Face,
}

/// 并行跑完全部作业。每个作业一个独立上下文（面之间、用例之间都不共享
/// 状态），线程栈按 `WORKER_STACK` 给足。
fn run_all(root: &Path, cases: &[Case]) -> Vec<BTreeMap<Face, Verdict>> {
    let mut jobs = Vec::with_capacity(cases.len() * Face::ALL.len());
    for (case, _) in cases.iter().enumerate() {
        for face in Face::ALL {
            jobs.push(Job { case, face });
        }
    }

    let queue = Arc::new(Mutex::new(jobs));
    let (result_tx, result_rx) = mpsc::channel::<(usize, Face, Verdict)>();
    let workers = std::thread::available_parallelism()
        .map(|count| count.get().min(8))
        .unwrap_or(4)
        .max(2);

    std::thread::scope(|scope| {
        for _ in 0..workers {
            let queue = Arc::clone(&queue);
            let result_tx = result_tx.clone();
            std::thread::Builder::new()
                .stack_size(WORKER_STACK)
                .spawn_scoped(scope, move || {
                    loop {
                        let job = {
                            let mut pending = queue.lock().expect("job queue");
                            match pending.pop() {
                                Some(job) => job,
                                None => break,
                            }
                        };
                        let case = &cases[job.case];
                        let case_dir = root
                            .join("tests/conformance")
                            .join(&case.file)
                            .parent()
                            .map(Path::to_path_buf)
                            .unwrap_or_else(|| root.to_path_buf());
                        let dirs = vec![root.to_path_buf(), case_dir.clone()];
                        let roots = RootSpec::Dirs(&dirs);
                        let observation = evaluate(
                            job.face,
                            &case.file,
                            &case.source,
                            &roots,
                            Some(case_dir.as_path()),
                        );
                        let verdict = judge(&observation, &case.kind, &case.expected);
                        if result_tx.send((job.case, job.face, verdict)).is_err() {
                            break;
                        }
                    }
                })
                .expect("spawn worker");
        }
        drop(result_tx);
        let mut collected: Vec<BTreeMap<Face, Verdict>> =
            (0..cases.len()).map(|_| BTreeMap::new()).collect();
        for (case, face, verdict) in result_rx {
            collected[case].insert(face, verdict);
        }
        collected
    })
}

/// 判定单面单用例：比对口径与合同测试一致。
fn judge(observation: &Observation, kind: &str, expected: &str) -> Verdict {
    match kind {
        "output" => {
            if observation.ok {
                let mut stdout = observation.stdout.clone();
                if !observation.value_is_nil {
                    stdout.push_str(&observation.exit_text);
                    stdout.push('\n');
                }
                if stdout.trim_end() == expected {
                    Verdict {
                        status: "pass",
                        observed: stdout,
                        detail: None,
                        observation: observation.clone(),
                    }
                } else {
                    Verdict {
                        status: "fail",
                        observed: stdout.clone(),
                        detail: Some(format!(
                            "stdout 不匹配：期望 {:?}，实际 {:?}",
                            expected,
                            stdout.trim_end()
                        )),
                        observation: observation.clone(),
                    }
                }
            } else {
                Verdict {
                    status: "fail",
                    observed: observation.stdout.clone(),
                    detail: Some(format!(
                        "应当成功却报错：{}",
                        observation.error.clone().unwrap_or_default()
                    )),
                    observation: observation.clone(),
                }
            }
        }
        "error" => {
            if observation.ok {
                Verdict {
                    status: "fail",
                    observed: observation.stdout.clone(),
                    detail: Some(format!("应当报错却成功，值为 {}", observation.value)),
                    observation: observation.clone(),
                }
            } else {
                let text = observation.error.clone().unwrap_or_default();
                if text.contains(expected) {
                    Verdict {
                        status: "pass",
                        observed: text,
                        detail: None,
                        observation: observation.clone(),
                    }
                } else {
                    Verdict {
                        status: "fail",
                        observed: text.clone(),
                        detail: Some(format!("错误文本缺少 {expected:?}：{text}")),
                        observation: observation.clone(),
                    }
                }
            }
        }
        other => Verdict {
            status: "fail",
            observed: String::new(),
            detail: Some(format!("未知用例种类：{other}")),
            observation: observation.clone(),
        },
    }
}

/// 在一个面上跑一个程序。
fn evaluate(
    face: Face,
    name: &str,
    source: &str,
    roots: &RootSpec<'_>,
    source_dir: Option<&Path>,
) -> Observation {
    // 多值寄存器是线程局部的：上一个作业留下的挂起值会污染下一个作业的
    // 退出显示。作业之间先清空，判定口径才与「一个进程一个用例」一致。
    let _ = mvalues::take();

    let io = Arc::new(CapturingIoHost::new());
    let module_roots = match roots {
        RootSpec::Empty => ModuleRoots::empty(),
        RootSpec::Dirs(dirs) => ModuleRoots::new_with_io(dirs.to_vec(), io.as_ref())
            .unwrap_or_else(|_| ModuleRoots::empty()),
    };
    let ctx = match bootstrap::language_context_with_io(module_roots, io.clone()) {
        Ok(ctx) => ctx,
        Err(error) => {
            return Observation {
                ok: false,
                value: String::new(),
                exit_text: String::new(),
                value_is_nil: true,
                stdout: String::new(),
                error: Some(format!("语言上下文装配失败：{error}")),
                elapsed_ms: 0.0,
            };
        }
    };
    if let Some(dir) = source_dir {
        *ctx.source_dir.borrow_mut() = Some(dir.to_path_buf());
    }
    let started = Instant::now();
    let result = match face {
        Face::Bootstrap => bootstrap::eval_source(&ctx, name, source),
        Face::Meta => interpreter::eval_source(&ctx, name, source),
        Face::Vm => bytecode::run_source(&ctx, name, source),
    };
    let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
    match result {
        Ok(value) => {
            let value_is_nil = value == Value::Nil;
            // 主值的显示文本（与 WASM 面的 `value` 字段同形，便于跨面比较）。
            let primary = value.to_string();
            // 退出协议只在主值非 nil 时参与 stdout 比对（与合同测试同一口径）：
            // 多值寄存器由 `exit_display` 读出并清空。
            let exit_text = if value_is_nil {
                String::new()
            } else {
                mvalues::exit_display(&value)
            };
            Observation {
                ok: true,
                value: primary,
                exit_text,
                value_is_nil,
                stdout: io.text(),
                error: None,
                elapsed_ms,
            }
        }
        Err(error) => Observation {
            ok: false,
            value: String::new(),
            exit_text: String::new(),
            value_is_nil: true,
            stdout: io.text(),
            error: Some(error.to_string()),
            elapsed_ms,
        },
    }
}

/// 观察结果的 JSON 形状。
fn observation_json(observation: &Observation) -> Json {
    json!({
        "ok": observation.ok,
        "value": observation.value,
        "stdout": observation.stdout,
        "error": observation.error,
        "elapsed_ms": observation.elapsed_ms,
    })
}

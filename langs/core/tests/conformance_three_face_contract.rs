//! 三面统一 conformance runner —— 15 章 R-CONF-03 缺口的闭合。
//!
//! 一个 runner、三种执行后端（bootstrap AST 求值 / meta 元解释器 /
//! bytecode VM），逐例执行 `tests/conformance/manifest.tsv` 里的全部
//! 用例，与 CLI 权威面 runner（langs/cli/tests/conformance_contract.rs）
//! 同一比对口径：`output` = 成功且 stdout 去尾空白后逐字相等（println
//! 效果经 CapturingIoHost 捕获 + 最终值按 ADR-050 §7 的 exit 协议补
//! 行，Nil 不打印）；`error` = 报错且文本包含期望子串。
//!
//! 例外纪律：*VM 权威面不允许任何例外*（ADR-021）；bootstrap 与 meta
//! 面的分歧必须逐条登记在下方 FACE_GAPS（用例、面、理由），并且登记
//! 表与实际失败集互为镜像——出现了未登记的新分歧即红，登记的缺口被
//! 闭合后不摘除也红。这样「不声称三面绿」从一句话变成可执行的台账：
//! 台账清零之日，R-CONF-03 的缺口条款即可升级为三面必须级。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::bytecode;
use zio_core::context::EvalContext;
use zio_core::interpreter;
use zio_core::io::CapturingIoHost;
use zio_core::mvalues;
use zio_core::value::Value;

/// 工作区根；夹具不在时跳过（与 CLI 侧 conformance 合同同口径）。
fn workspace_root() -> Option<PathBuf> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("core crate lives at langs/core below workspace root")
        .to_path_buf();
    root.join("tests")
        .join("conformance")
        .join("manifest.tsv")
        .is_file()
        .then_some(root)
}

struct Case<'a> {
    file: &'a str,
    kind: &'a str,
    expected: &'a str,
}

fn parse_manifest(manifest: &str) -> Vec<Case<'_>> {
    manifest
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            let fields: Vec<_> = line.split('|').collect();
            assert_eq!(fields.len(), 3, "invalid conformance row: {line}");
            assert!(
                matches!(fields[1], "output" | "error"),
                "unknown kind {:?} in row: {line}",
                fields[1]
            );
            Case {
                file: fields[0],
                kind: fields[1],
                expected: fields[2],
            }
        })
        .collect()
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Face {
    Bootstrap,
    Interpreter,
    Bytecode,
}

impl Face {
    fn name(self) -> &'static str {
        match self {
            Face::Bootstrap => "bootstrap",
            Face::Interpreter => "interpreter",
            Face::Bytecode => "bytecode",
        }
    }
}

fn context_for(root: &Path, case_dir: &Path) -> (EvalContext, Arc<CapturingIoHost>) {
    let io = Arc::new(CapturingIoHost::new());
    // 模块根与 CLI 的 script_ctx 同构：工作区根 + 用例自身目录，脚本
    // 可能 require 同目录的伴随文件。
    let roots = ModuleRoots::new_with_io(
        vec![root.to_path_buf(), case_dir.to_path_buf()],
        io.as_ref(),
    )
    .expect("virtual module roots");
    let ctx = bootstrap::language_context_with_io(roots, io.clone()).expect("language context");
    // `load` 的相对路径按用例目录解析（与 run_script 的 source_dir 一致）。
    *ctx.source_dir.borrow_mut() = Some(case_dir.to_path_buf());
    (ctx, io)
}

/// 单例单面的观察结果：与 CLI runner 相同的比对口径。
fn observe(root: &Path, case: &Case<'_>, face: Face) -> Result<(), String> {
    let case_path = root.join("tests").join("conformance").join(case.file);
    let source = std::fs::read_to_string(&case_path)
        .unwrap_or_else(|e| panic!("read case {}: {e}", case.file));
    let case_dir = case_path
        .parent()
        .expect("case lives in a chapter directory")
        .to_path_buf();
    let (ctx, io) = context_for(root, &case_dir);

    let name = case.file;
    let result = match face {
        Face::Bootstrap => bootstrap::eval_source(&ctx, name, &source),
        Face::Interpreter => interpreter::eval_source(&ctx, name, &source),
        Face::Bytecode => bytecode::run_source(&ctx, name, &source),
    };
    match (case.kind, result) {
        ("output", Ok(value)) => {
            let mut stdout = io.text();
            if value != Value::Nil {
                stdout.push_str(&mvalues::exit_display(&value));
                stdout.push('\n');
            }
            if stdout.trim_end() == case.expected {
                Ok(())
            } else {
                Err(format!(
                    "stdout mismatch: expected {:?}, got {:?}",
                    case.expected,
                    stdout.trim_end()
                ))
            }
        }
        ("output", Err(e)) => Err(format!("should have succeeded, errored: {e}")),
        ("error", Err(e)) => {
            let text = e.to_string();
            if text.contains(case.expected) {
                Ok(())
            } else {
                Err(format!("error text missing {:?}: {text}", case.expected))
            }
        }
        ("error", Ok(value)) => Err(format!("should have errored, succeeded with {value}")),
        (kind, _) => unreachable!("manifest kind {kind} validated at parse"),
    }
}

/// face 分歧台账：登记的每条都必须仍是实际失败，且实际失败都必须
/// 已登记。理由字段面向人，写清缺口属于哪条已登记的面差异。
const FACE_GAPS: &[(&str, Face, &str)] = &[
    // call/cc 是指令 VM 的机制面专属（ADR-021：AST 求值器是 stage-0
    // 机制，没有可复原的帧链）：AST 两面按设计拒绝，用例只能 VM 面绿。
    (
        "07-control/003-call-cc-vm-surface.zio",
        Face::Bootstrap,
        "call/cc 需要 VM 帧链，AST 面按设计拒绝（ADR-021）",
    ),
    (
        "07-control/003-call-cc-vm-surface.zio",
        Face::Interpreter,
        "call/cc 需要 VM 帧链，meta 面按设计拒绝（ADR-021）",
    ),
    // meta 面 require 的两处挂账：interpreter/module :require op +
    // evaluator.zio zi-e-require 手工安装导出，未经 Env::set_imported
    // 的冲突检测（R-MOD-05），也看不到「正在定义中的内联模块」
    // （R-MOD-01 的 circular require 检测在装载器 begin_loading，而
    // meta 面内联模块注册进表前 require 就先走文件装载器）。修齐
    // 方向：让 zi-e-require 走 do_require 的同一条安装路径。
    (
        "10-modules/003-import-conflict.zio",
        Face::Interpreter,
        "meta 面 require 无 import conflict 检测（R-MOD-05 挂账）",
    ),
    (
        "10-modules/004-circular-require.zio",
        Face::Interpreter,
        "meta 面 require 对定义中的内联模块不可见（R-MOD-01 挂账）",
    ),
];

#[test]
fn all_conformance_cases_run_on_all_three_faces() {
    let Some(root) = workspace_root() else {
        eprintln!("tests/conformance not present; skipping three-face runner");
        return;
    };
    let manifest = std::fs::read_to_string(root.join("tests/conformance/manifest.tsv"))
        .expect("read conformance manifest");
    let cases = parse_manifest(&manifest);
    assert!(!cases.is_empty(), "conformance manifest is empty");

    let faces = [Face::Bootstrap, Face::Interpreter, Face::Bytecode];
    let mut failures: Vec<(Face, &str, String)> = Vec::new();
    for case in &cases {
        for face in faces {
            if let Err(detail) = observe(&root, case, face) {
                failures.push((face, case.file, detail));
            }
        }
    }

    // VM 权威面零例外。
    let vm_failures: Vec<_> = failures
        .iter()
        .filter(|(face, _, _)| *face == Face::Bytecode)
        .collect();
    assert!(
        vm_failures.is_empty(),
        "VM 权威面出现分歧（不允许例外）：{vm_failures:#?}"
    );

    // bootstrap/meta 面与台账互为镜像；两侧违规一次收集齐全再报。
    let mut unregistered: Vec<String> = Vec::new();
    for (face, file, detail) in &failures {
        if *face == Face::Bytecode {
            continue;
        }
        let registered = FACE_GAPS.iter().any(|(f, g, _)| *f == *file && *g == *face);
        if !registered {
            unregistered.push(format!(
                "face {} 分歧未登记：{} — {}",
                face.name(),
                file,
                detail
            ));
        }
    }
    let mut stale: Vec<String> = Vec::new();
    for (file, face, reason) in FACE_GAPS {
        let still_failing = failures
            .iter()
            .any(|(f, fl, _)| *f == *face && *fl == *file);
        if !still_failing {
            stale.push(format!(
                "台账条目已闭合，请摘除（{} on {}：{}）",
                file,
                face.name(),
                reason
            ));
        }
    }
    assert!(
        unregistered.is_empty() && stale.is_empty(),
        "三面台账失衡——\n未登记的分歧：\n{}\n已闭合仍登记的条目：\n{}",
        unregistered.join("\n"),
        stale.join("\n")
    );
    for (file, face, reason) in FACE_GAPS {
        let still_failing = failures
            .iter()
            .any(|(f, fl, _)| *f == *face && *fl == *file);
        assert!(
            still_failing,
            "FACE_GAPS 里登记的缺口已闭合，请摘除台账条目（{} on {}：{}）",
            file,
            face.name(),
            reason
        );
    }
}

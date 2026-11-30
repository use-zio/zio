//! 语言一致性用例合同（conformance）。
//!
//! 用例在 `tests/conformance/<章节>/NNN-*.zio`，登记在 `tests/conformance/manifest.tsv`：
//! 每行 `case|kind|expected`。`kind=output` 要求退出码 0 且 stdout 去尾空白后逐字等于
//! expected；`kind=error` 要求退出码非 0 且 stderr 包含 expected。
//!
//! 章节标题与规则 ID 在 `docs/design/spec/`，本 runner 只认可观察结果，不解释语义。

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

/// 工作区根；发布出去的 crate 不带这些夹具，缺失时跳过而不是失败（与 example 合同同口径）。
fn workspace_root() -> Option<PathBuf> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("cli crate lives at langs/cli below workspace root")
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
                "unknown kind {:?} in row: {line}; expected \"output\" or \"error\"",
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

/// 递归收集 `tests/conformance/` 下的 `.zio` 用例，用来检查"每个用例都被登记"。
fn case_files(root: &Path, dir: &Path, into: &mut Vec<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            case_files(root, &path, into);
        } else if path.extension().is_some_and(|ext| ext == "zio") {
            let rel = path
                .strip_prefix(root.join("tests").join("conformance"))
                .expect("case lives under tests/conformance")
                .to_string_lossy()
                .into_owned();
            into.push(rel);
        }
    }
}

fn run_case(root: &Path, file: &str) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_zio-cli"))
        .arg(root.join("tests").join("conformance").join(file))
        .current_dir(root)
        .env("RUST_MIN_STACK", "134217728")
        .output()
        .expect("run zio conformance case")
}

#[test]
#[should_panic(expected = "unknown kind \"broken\"")]
fn manifest_rejects_unknown_kind() {
    parse_manifest("case.zio|broken|expected");
}

#[test]
#[should_panic(expected = "invalid conformance row")]
fn manifest_rejects_short_row() {
    parse_manifest("case.zio|output");
}

#[test]
fn every_case_file_is_manifested() {
    let Some(root) = workspace_root() else {
        eprintln!("tests/conformance not present; skipping conformance contract");
        return;
    };
    let manifest = std::fs::read_to_string(root.join("tests/conformance/manifest.tsv"))
        .expect("read conformance manifest");
    let listed: Vec<String> = parse_manifest(&manifest)
        .iter()
        .map(|case| case.file.to_string())
        .collect();
    let mut found = Vec::new();
    case_files(&root, &root.join("tests").join("conformance"), &mut found);
    found.sort();
    for file in &found {
        assert!(
            listed.contains(file),
            "{file} 未登记在 tests/conformance/manifest.tsv"
        );
    }
    for file in &listed {
        assert!(found.contains(file), "manifest 登记了不存在的用例 {file}");
    }
}

#[test]
fn conformance_cases_observe_their_expected_behavior() {
    let Some(root) = workspace_root() else {
        eprintln!("tests/conformance not present; skipping conformance contract");
        return;
    };
    let manifest = std::fs::read_to_string(root.join("tests/conformance/manifest.tsv"))
        .expect("read conformance manifest");
    let cases = parse_manifest(&manifest);
    assert!(!cases.is_empty(), "conformance manifest is empty");
    let workers = std::thread::available_parallelism()
        .map_or(4, |n| n.get())
        .min(cases.len())
        .max(1);
    let next = AtomicUsize::new(0);
    let mut outputs: Vec<(usize, &Case<'_>, std::process::Output)> = std::thread::scope(|s| {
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
                        local.push((idx, case, run_case(&root, case.file)));
                    }
                    local
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|h| h.join().expect("conformance worker panicked"))
            .collect()
    });
    outputs.sort_by_key(|(idx, ..)| *idx);
    for (_, case, output) in outputs {
        match case.kind {
            "output" => {
                assert!(
                    output.status.success(),
                    "{} 应当成功退出，实际 {:?}\nstderr: {}",
                    case.file,
                    output.status,
                    String::from_utf8_lossy(&output.stderr)
                );
                let stdout = String::from_utf8_lossy(&output.stdout);
                assert_eq!(
                    stdout.trim_end(),
                    case.expected,
                    "{} 的可观察输出与规范不符",
                    case.file
                );
            }
            _ => {
                assert!(
                    !output.status.success(),
                    "{} 应当以错误退出，实际成功并输出 {:?}",
                    case.file,
                    String::from_utf8_lossy(&output.stdout)
                );
                let stderr = String::from_utf8_lossy(&output.stderr);
                assert!(
                    stderr.contains(case.expected),
                    "{} 的错误文本缺少 {:?}\nstderr: {stderr}",
                    case.file,
                    case.expected
                );
            }
        }
    }
}

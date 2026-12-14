use std::path::PathBuf;
use std::process::{Command, Output};

/// The workspace root, when this crate is built inside one.
///
/// The published crate ships without the checkout this test walks, so a
/// missing manifest is a skip rather than a hard failure: the contract
/// is about in-repo scripts, and the fixtures are read at runtime
/// instead of `include_str!` for the same reason.
fn workspace_root() -> Option<PathBuf> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("zio package lives at langs/cli below workspace root")
        .to_path_buf();
    root.join("examples")
        .join("manifest.tsv")
        .is_file()
        .then_some(root)
}

/// One contract covers both script trees: `examples/` (the product
/// demos) and `tools/zio/` (the self-hosted tooling — the tools ARE
/// examples of scripting zio with zio). Same row convention, same
/// runner, cwd = workspace root so repo-relative paths resolve.
const MANIFEST_DIRS: &[(&str, &str)] =
    &[("examples", "manifest.tsv"), ("tools/zio", "manifest.tsv")];

fn run_example(root: &PathBuf, dir: &str, file: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_zio"))
        .arg("--lib-dir")
        .arg(root.join("libs"))
        .arg(root.join(dir).join(file))
        .env("RUST_MIN_STACK", "134217728")
        .current_dir(root)
        .output()
        .expect("run zio example")
}

fn parse_manifest(manifest: &str) -> Vec<[&str; 3]> {
    manifest
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            let fields: Vec<_> = line.split('|').collect();
            assert_eq!(fields.len(), 3, "invalid manifest row: {line}");
            assert!(
                matches!(fields[1], "runnable" | "documentary"),
                "invalid manifest status {:?} in row: {line}; expected \"runnable\" or \"documentary\"",
                fields[1]
            );
            [fields[0], fields[1], fields[2]]
        })
        .collect()
}

#[test]
#[should_panic(expected = "invalid manifest status \"broken\"")]
fn manifest_rejects_unknown_status() {
    parse_manifest("example.zio|broken|marker");
}

#[test]
fn runnable_examples_exit_successfully_and_print_their_marker() {
    let Some(root) = workspace_root() else {
        eprintln!("examples/ not present; skipping example contract");
        return;
    };
    for (dir, manifest_name) in MANIFEST_DIRS {
        let manifest_path = root.join(dir).join(manifest_name);
        let Ok(manifest) = std::fs::read_to_string(&manifest_path) else {
            eprintln!("{} missing; skipping that tree", manifest_path.display());
            continue;
        };
        for fields in parse_manifest(&manifest) {
            if fields[1] != "runnable" {
                continue;
            }

            let output = run_example(&root, dir, fields[0]);
            assert!(
                output.status.success(),
                "{} failed: {}",
                fields[0],
                String::from_utf8_lossy(&output.stderr)
            );
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                stdout.contains(fields[2]),
                "{} did not print marker {:?}; stdout was {stdout:?}",
                fields[0],
                fields[2]
            );
        }
    }
}

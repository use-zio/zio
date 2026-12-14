//! M1.8 exit gate: the three native acceptance projects, run from the
//! packaged trees (`tools/package.sh`) rather than the checkout.
//!
//! - `cli-tool`: multi-module app, streaming file count, an authorized
//!   subprocess through the jail, and an atomic write whose refused commit
//!   keeps the old target and leaves no temporary.
//! - `service`: HTTP echo, a slow streamed client that does not block a
//!   second request, https against a fixture CA, and a cancelled parked
//!   read that closes exactly once.
//! - `interop`: a real C library (zlib) behind a supervised child, and the
//!   same portable `.zioc` loaded through the versioned C host ABI.
//!
//! Each project's `run.sh` asserts its own markers; this test only proves
//! the three run green from a packaged tree in one pass.

use std::path::{Path, PathBuf};
use std::process::Command;

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("zio package lives at langs/cli below the workspace root")
        .to_path_buf()
}

fn package(root: &Path, component: &str, out: &Path) {
    let _ = std::fs::remove_dir_all(out);
    let status = Command::new("bash")
        .current_dir(root)
        .arg(root.join("tools/package.sh"))
        .arg(component)
        .args(["-o"])
        .arg(out)
        .status()
        .expect("run tools/package.sh");
    assert!(status.success(), "tools/package.sh {component} failed");
}

#[test]
fn the_three_acceptance_projects_run_from_packaged_trees() {
    let root = workspace_root();
    let base = root.join("target/accept");
    std::fs::create_dir_all(&base).expect("acceptance workspace");
    let core = base.join("core");
    let c_embed = base.join("c-embed");
    package(&root, "core", &core);
    package(&root, "c-embed", &c_embed);

    let projects = [
        ("cli-tool", "cli-tool/run.sh", None),
        ("service", "service/run.sh", None),
        ("interop", "interop/run.sh", Some(&c_embed)),
    ];
    for (name, script, extra) in projects {
        let mut command = Command::new("bash");
        command
            .arg(root.join("examples/acceptance").join(script))
            .arg(&core);
        if let Some(extra) = extra {
            command.arg(extra);
        }
        let output = command.output().expect("run acceptance project");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success(),
            "{name} failed\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
        assert!(
            stdout.contains("PASS"),
            "{name} did not report PASS\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
    }
}

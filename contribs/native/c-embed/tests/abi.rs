//! ADR-094 C host embedding: the published header, the produced static
//! library and a real `.zioc` artifact, exercised by a real C program.
//!
//! The C program (`examples/c-embed/main.c`) is compiled twice: once
//! against the current `include/zio.h` and once against the frozen copy in
//! `tests/abi-baseline/zio.h`, both linked against the library built from
//! the current source. That is the cross-build compatibility smoke ADR-094
//! §3 asks for: a published header keeps compiling and linking against a
//! newer runtime.

use std::path::{Path, PathBuf};
use std::process::Command;

const DEMO_SOURCE: &str = include_str!("../../../../examples/c-embed/demo.zio");

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn workspace_root() -> PathBuf {
    manifest_dir().join("../../..")
}

fn build_artifact(dir: &Path) -> PathBuf {
    let ctx = zio_core::bootstrap::language_context(zio_core::bootstrap::ModuleRoots::empty())
        .expect("compiler context");
    let module = zio_core::bytecode::compile_source(&ctx, "embed-demo.zio", DEMO_SOURCE)
        .expect("compile artifact");
    let bytes = zio_core::bytecode::serialize_module_bin(&module).expect("serialize ZBW1 artifact");
    assert!(
        bytes.starts_with(b"ZBW1"),
        "c-embed artifact must be ZBW1 binary"
    );
    let path = dir.join("demo.zioc");
    std::fs::write(&path, bytes).expect("write artifact");
    path
}

/// Locate the static library cargo produced for this build. Cargo places
/// each unit's artifacts under `build/<pkg>/<hash>/out/`, with a hardlink
/// at the profile root for the last `cargo build`. The test profile's copy
/// is a sibling of the test binary's own unit, so collect every candidate
/// and take the newest — that is the one built from the current source.
fn static_library() -> PathBuf {
    let exe = std::env::current_exe().expect("current test executable");
    let name = if cfg!(target_os = "windows") {
        "zio_embed.lib"
    } else {
        "libzio_embed.a"
    };
    let mut candidates: Vec<PathBuf> = Vec::new();
    // <target>/<profile>/build/zio-c-embed/<hash>/out
    if let Some(units) = exe.parent().and_then(Path::parent).and_then(Path::parent) {
        if let Ok(entries) = std::fs::read_dir(units) {
            for entry in entries.flatten() {
                let candidate = entry.path().join("out").join(name);
                if candidate.exists() {
                    candidates.push(candidate);
                }
            }
        }
    }
    // The profile-root hardlink (and older layouts that put it there).
    let mut dir = exe.parent();
    while let Some(current) = dir {
        let candidate = current.join(name);
        if candidate.exists() {
            candidates.push(candidate);
        }
        dir = current.parent();
    }
    candidates.sort_by_key(|path| {
        std::fs::metadata(path)
            .and_then(|meta| meta.modified())
            .ok()
    });
    match candidates.pop() {
        Some(path) => path,
        None => panic!(
            "static library {name} not found near {} (build the crate first: cargo build -p zio-c-embed)",
            exe.display()
        ),
    }
}

fn compile_c(cc: &str, include: &Path, source: &Path, library: &Path, output: &Path) {
    let mut command = Command::new(cc);
    command
        .arg("-std=c11")
        .arg("-Wall")
        .arg("-Wextra")
        .arg("-I")
        .arg(include)
        .arg(source)
        .arg(library)
        .arg("-o")
        .arg(output)
        .arg("-lpthread");
    // libdl is part of libSystem on macOS and absent as a separate library.
    if !cfg!(target_os = "macos") {
        command.arg("-ldl");
    }
    let status = command.arg("-lm").status().expect("spawn the C compiler");
    assert!(
        status.success(),
        "cc failed for include {}",
        include.display()
    );
}

fn run_example(binary: &Path, artifact: &Path) {
    let output = Command::new(binary)
        .arg(artifact)
        .output()
        .expect("run the C program");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "C program failed (status {:?})\nstdout:\n{stdout}\nstderr:\n{stderr}",
        output.status.code()
    );
    assert!(stdout.contains("PASS"), "missing PASS marker:\n{stdout}");
}

#[test]
fn c_abi_contract() {
    let tmp = std::env::var_os("CARGO_TARGET_TMPDIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    std::fs::create_dir_all(&tmp).expect("create temp dir");
    let artifact = build_artifact(&tmp);
    let library = static_library();
    let source = workspace_root().join("examples/c-embed/main.c");
    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".to_string());

    let current = tmp.join("embed-current");
    compile_c(
        &cc,
        &manifest_dir().join("include"),
        &source,
        &library,
        &current,
    );
    run_example(&current, &artifact);

    let baseline = tmp.join("embed-baseline");
    compile_c(
        &cc,
        &manifest_dir().join("tests/abi-baseline"),
        &source,
        &library,
        &baseline,
    );
    run_example(&baseline, &artifact);
}

#[test]
fn published_header_matches_frozen_abi_baseline() {
    let current =
        std::fs::read_to_string(manifest_dir().join("include/zio.h")).expect("read include/zio.h");
    let baseline = std::fs::read_to_string(manifest_dir().join("tests/abi-baseline/zio.h"))
        .expect("read tests/abi-baseline/zio.h");
    assert!(
        current.contains("#define ZIO_EMBED_ABI_MAJOR 0u")
            && current.contains("#define ZIO_EMBED_ABI_MINOR 1u"),
        "published include/zio.h must pin ADR-094 ABI 0.1"
    );
    assert_eq!(
        current, baseline,
        "include/zio.h drifted from frozen tests/abi-baseline/zio.h without an explicit ABI bump"
    );
}

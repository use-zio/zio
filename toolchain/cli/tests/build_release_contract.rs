//! Build & release chapter contract (语言设计「构建与发行」章): reproducing
//! one language world across rebuilds and runners.
//!
//! The chapter plan's three experiments:
//!
//! 1. **Independent-directory rebuild.** The same source, built in two
//!    independent sandboxes (separate working directories AND separate
//!    ZIO_HOMEs), produces byte-identical `.zioge` products — the
//!    snapshot digests match, and `zio image inspect` prints the same
//!    manifest on both. Reinstalling dependencies from a lockfile is
//!    already pinned byte-identical by the package-manager contract;
//!    this closes the artifact half of「比较锁定依赖和产物摘要」.
//! 2. **Compatible vs incompatible runners.** The runner compatibility
//!    rule is same major.minor (zioge contract). Here the rule is
//!    exercised end to end: a manifest carrying a patched runtime
//!    (same major.minor) opens and RESTORES through the real entry,
//!    while a minor-bumped runtime is refused with the named
//!    compatibility error before any graph is read. A repacked manifest
//!    is the only way to make a foreign-runtime product — save stamps
//!    the building runner's version, which is exactly the discipline
//!    the refusal exists to check.
//! 3. **Two real releases in one site** lives in the chapter's
//!    acceptance record (a real apps/server run over real HTTP with
//!    two built `.zioge` app products; see
//!    docs/plan/history/2026-11-21-fourth-batch-acceptance.md).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use zio_core::archive::{ArchiveEntry, sha256_hex, write_archive};
use zio_core::bootstrap::{ModuleRoots, language_context};
use zio_core::image::ImageLimits;
use zio_core::image::restore::restore_image;
use zio_zioge::{SaveSpec, emit_manifest, open_zioge, open_zioge_with_runner, save_zioge};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn sandbox_root() -> (PathBuf, PathBuf) {
    let id = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root =
        std::env::temp_dir().join(format!("zio-build-release-{}-{}", std::process::id(), id));
    let home = root.join("home");
    fs::create_dir_all(&home).expect("sandbox home");
    (root, home)
}

fn run_cli(args: &[&str], cwd: &Path, home: &Path) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_zio"));
    command.args(args).current_dir(cwd);
    command.env_remove("ZIO_PATH");
    command.env("ZIO_HOME", home);
    command.env("RUST_MIN_STACK", "134217728");
    command.output().expect("run zio")
}

fn run_ok(args: &[&str], cwd: &Path, home: &Path) -> String {
    let output = run_cli(args, cwd, home);
    assert!(
        output.status.success(),
        "command {:?} failed:\nstdout: {}\nstderr: {}",
        args,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    String::from_utf8_lossy(&output.stdout).to_string()
}

fn run_err(args: &[&str], cwd: &Path, home: &Path) -> String {
    let output = run_cli(args, cwd, home);
    assert!(
        !output.status.success(),
        "command {:?} unexpectedly succeeded: {}",
        args,
        String::from_utf8_lossy(&output.stdout),
    );
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    )
}

/// The release source both rebuilds use: closures sharing one cell —
/// the graph shape the runner must reproduce byte for byte.
const RELEASE_SOURCE: &str = "\
(defun make-counter (start)
  (let ((count (make-cell start)))
    (fn (step) (cell-set! count (+ (cell-get count) step)) (cell-get count))))
(def shared (make-counter 40))
(def root [shared (fn () (call shared 2))])
";

fn context() -> zio_core::context::EvalContext {
    language_context(ModuleRoots::empty()).expect("bootstrap")
}

// ── 实验一：独立目录重建 ─────────────────────────────────────────

#[test]
fn rebuilding_in_independent_directories_reproduces_the_artifact() {
    let (dir_a, home_a) = sandbox_root();
    let (dir_b, home_b) = sandbox_root();
    fs::write(dir_a.join("main.zio"), RELEASE_SOURCE).expect("source a");
    fs::write(dir_b.join("main.zio"), RELEASE_SOURCE).expect("source b");

    for (dir, home, tag) in [(&dir_a, &home_a, "a"), (&dir_b, &home_b, "b")] {
        run_ok(
            &[
                "image",
                "save",
                "main.zio",
                "--kind",
                "env",
                "--root",
                "root",
                "-o",
                "rel.zioge",
            ],
            dir,
            home,
        );
        let _ = tag;
    }

    let bytes_a = fs::read(dir_a.join("rel.zioge")).expect("product a");
    let bytes_b = fs::read(dir_b.join("rel.zioge")).expect("product b");
    assert_eq!(
        sha256_hex(&bytes_a),
        sha256_hex(&bytes_b),
        "independent rebuilds are byte-identical"
    );

    // The manifest both runners would read: same runtime, same snapshot
    // digest, same content list.
    let inspect_a = run_ok(&["image", "inspect", "rel.zioge"], &dir_a, &home_a);
    let inspect_b = run_ok(&["image", "inspect", "rel.zioge"], &dir_b, &home_b);
    assert_eq!(inspect_a, inspect_b, "inspect prints the same manifest");
    assert!(inspect_a.contains("runtime: "), "{inspect_a}");
    assert!(inspect_a.contains("sha256 "), "{inspect_a}");

    // A third rebuild lands on the same digest too — the reproducibility
    // is a property of the input, not of a lucky pair of runs.
    let (dir_c, home_c) = sandbox_root();
    fs::write(dir_c.join("main.zio"), RELEASE_SOURCE).expect("source c");
    run_ok(
        &[
            "image",
            "save",
            "main.zio",
            "--kind",
            "env",
            "--root",
            "root",
            "-o",
            "rel.zioge",
        ],
        &dir_c,
        &home_c,
    );
    let bytes_c = fs::read(dir_c.join("rel.zioge")).expect("product c");
    assert_eq!(sha256_hex(&bytes_a), sha256_hex(&bytes_c));
}

// ── 实验二：兼容 / 不兼容运行器 ──────────────────────────────────

/// Repack the container as if built by a different runner: rewrite the
/// runtime stamp in BOTH the manifest and the snapshot graph header (the
/// open door checks that they agree), and refresh the snapshot's declared
/// size and digest. Every other entry travels untouched — the runner
/// stamp is the only difference between products.
fn repack_with_runtime(bytes: Vec<u8>, runtime: &str) -> Vec<u8> {
    let product =
        open_zioge(bytes, &ImageLimits::default(), "repack").expect("open the base container");
    let mut graph = product.graph;
    graph.header.runtime = runtime.to_string();
    let snapshot_text = graph.canonical().expect("canonical graph text");
    let snapshot_sha = sha256_hex(snapshot_text.as_bytes());

    let mut manifest = product.manifest.clone();
    manifest.runtime = runtime.to_string();
    manifest.snapshot_sha256 = snapshot_sha.clone();
    for entry in &mut manifest.contents {
        if entry.path == manifest.snapshot_path {
            entry.size = snapshot_text.len() as u64;
            entry.sha256 = snapshot_sha.clone();
        }
    }

    let mut entries = vec![ArchiveEntry::new(
        "manifest.zio",
        emit_manifest(&manifest).into_bytes(),
    )];
    let mut reader = product.archive;
    for name in reader.names() {
        if name == "manifest.zio" {
            continue;
        }
        if name == manifest.snapshot_path {
            entries.push(ArchiveEntry::new(name, snapshot_text.clone().into_bytes()));
        } else {
            let data = reader.read(&name, "repack").expect("entry bytes");
            entries.push(ArchiveEntry::new(name, data));
        }
    }
    write_archive(&entries, "repack").expect("repack")
}

#[test]
fn a_compatible_runner_restores_and_an_incompatible_one_refuses() {
    let ctx = context();
    let root = zio_core::bootstrap::eval_source(&ctx, "main.zio", RELEASE_SOURCE)
        .expect("eval release source");
    let bytes = save_zioge(
        &ctx,
        &[("root".to_string(), root)],
        &ImageLimits::default(),
        &SaveSpec::default(),
    )
    .expect("save");

    let current = env!("CARGO_PKG_VERSION").to_string();
    let patch_bumped = {
        let mut parts: Vec<String> = current.split('.').map(str::to_string).collect();
        parts[2] = "999".into();
        parts.join(".")
    };
    let minor_bumped = {
        let mut parts: Vec<String> = current.split('.').map(str::to_string).collect();
        parts[1] = (parts[1].parse::<u32>().expect("minor") + 1).to_string();
        parts.join(".")
    };

    // Same major.minor with a different patch: the runner is compatible,
    // the container opens AND the world restores — the shared cell is
    // one node and the closure still computes (42 = 40 + 2).
    let patched = repack_with_runtime(bytes.clone(), &patch_bumped);
    let product = open_zioge(patched, &ImageLimits::default(), "compatible").expect("open");
    assert_eq!(product.manifest.runtime, patch_bumped);
    let ctx2 = context();
    let roots = restore_image(&ctx2, &product.graph, &ImageLimits::default()).expect("restore");
    ctx2.env.set("root".to_string(), roots[0].clone());
    let out = zio_core::bootstrap::eval_source(&ctx2, "use.zio", "(call (get root 1))")
        .expect("call restored closure");
    assert_eq!(
        out,
        zio_core::value::Value::Integer(42),
        "restored world computes"
    );

    // A different major.minor: the runner refuses BEFORE reading the
    // graph — the typed compatibility error, not a restore failure.
    let foreign = repack_with_runtime(bytes, &minor_bumped);
    let error = open_zioge(foreign, &ImageLimits::default(), "incompatible").unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("runtime compatibility mismatch"),
        "named refusal: {message}"
    );
    assert!(
        message.contains(&minor_bumped),
        "names the required runtime: {message}"
    );

    // End to end through the real runner entry: `image inspect` is the
    // zero-execution door, and it fails closed on the foreign stamp.
    let (dir, home) = sandbox_root();
    fs::write(dir.join("foreign.zioge"), &{
        let ctx = context();
        let root =
            zio_core::bootstrap::eval_source(&ctx, "main.zio", RELEASE_SOURCE).expect("eval");
        save_zioge(
            &ctx,
            &[("root".to_string(), root)],
            &ImageLimits::default(),
            &SaveSpec::default(),
        )
        .expect("save")
    })
    .expect("write base product");
    // Rewriting the stamp on disk, then letting the CLI read the file —
    // the same bytes the library test accepted at same-major.minor.
    let raw = fs::read(dir.join("foreign.zioge")).expect("read");
    fs::write(
        dir.join("patched.zioge"),
        repack_with_runtime(raw.clone(), &patch_bumped),
    )
    .expect("write patched");
    fs::write(
        dir.join("foreign.zioge"),
        repack_with_runtime(raw, &minor_bumped),
    )
    .expect("write foreign");

    let patched_out = run_ok(&["image", "inspect", "patched.zioge"], &dir, &home);
    assert!(
        patched_out.contains(&format!("runtime: {patch_bumped}")),
        "{patched_out}"
    );

    let foreign_err = run_err(&["image", "inspect", "foreign.zioge"], &dir, &home);
    assert!(
        foreign_err.contains("runtime compatibility mismatch"),
        "the runner door refuses the foreign stamp: {foreign_err}"
    );
}

// ── Issue #74：运行器特性 / 目标门 ─────────────────────────────────

/// A saved RELEASE_SOURCE world carrying `spec`, each in a fresh context.
fn saved_with(spec: SaveSpec) -> Vec<u8> {
    let ctx = context();
    let root = zio_core::bootstrap::eval_source(&ctx, "main.zio", RELEASE_SOURCE).expect("eval");
    save_zioge(
        &ctx,
        &[("root".into(), root)],
        &ImageLimits::default(),
        &spec,
    )
    .expect("save")
}

#[test]
fn runner_features_and_target_gate_the_open_door() {
    let current = zio_zioge::current_target_triple();
    let provenance =
        zio_zioge::parse_zdata("{:source-revision \"abc123\"}", "t").expect("provenance data");

    // Compatible: every required feature is the runner's and the target is
    // its own triple; the manifest round-trips features, target and
    // provenance.
    let ok = saved_with(SaveSpec {
        features: vec!["core".into(), "archive".into()],
        target: Some(current.clone()),
        provenance: Some(provenance.clone()),
        ..SaveSpec::default()
    });
    let product = open_zioge_with_runner(ok, &ImageLimits::default(), "ok", &["core", "archive"])
        .expect("open");
    assert_eq!(product.manifest.features, ["core", "archive"]);
    assert_eq!(product.manifest.target.as_deref(), Some(current.as_str()));
    assert_eq!(product.manifest.provenance, Some(provenance));

    // A feature this runner lacks: refused by name.
    let needy = saved_with(SaveSpec {
        features: vec!["core".into(), "py-bridge".into()],
        ..SaveSpec::default()
    });
    let error = open_zioge_with_runner(
        needy,
        &ImageLimits::default(),
        "needy",
        &["core", "archive"],
    )
    .unwrap_err()
    .to_string();
    assert!(
        error.contains("missing runner feature") && error.contains("\"py-bridge\""),
        "{error}"
    );

    // A foreign target: refused naming both triples — through the plain
    // door too, since the triple is a property of the binary rather than
    // a host declaration.
    let foreign = saved_with(SaveSpec {
        target: Some("sparc-unknown-unknown".into()),
        ..SaveSpec::default()
    });
    let error = open_zioge(foreign, &ImageLimits::default(), "foreign")
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("target mismatch")
            && error.contains("sparc-unknown-unknown")
            && error.contains(&current),
        "{error}"
    );
}

#[test]
fn save_flags_record_features_target_and_provenance_for_inspect() {
    let (dir, home) = sandbox_root();
    fs::write(dir.join("main.zio"), RELEASE_SOURCE).expect("source");
    let current = zio_zioge::current_target_triple();
    run_ok(
        &[
            "image",
            "save",
            "main.zio",
            "--root",
            "root",
            "--feature",
            "archive",
            "--feature",
            "core",
            "--target",
            &current,
            "--provenance-source-revision",
            "abc123",
            "--provenance-build-ref",
            "v1.0.0",
            "--provenance-built-at",
            "2026-12-21T00:00:00Z",
            "-o",
            "out.zioge",
        ],
        &dir,
        &home,
    );
    let out = run_ok(&["image", "inspect", "out.zioge"], &dir, &home);
    assert!(out.contains("features: archive, core"), "{out}");
    assert!(out.contains(&format!("target: {current}")), "{out}");
    assert!(
        out.contains("provenance source-revision: \"abc123\"")
            && out.contains("provenance build-ref: \"v1.0.0\"")
            && out.contains("provenance built-at: \"2026-12-21T00:00:00Z\""),
        "{out}"
    );

    // Through the real runner door: a feature this build lacks and a
    // foreign target are both refused by name.
    run_ok(
        &[
            "image",
            "save",
            "main.zio",
            "--feature",
            "no-such-feature",
            "-o",
            "needy.zioge",
        ],
        &dir,
        &home,
    );
    let error = run_err(&["image", "inspect", "needy.zioge"], &dir, &home);
    assert!(
        error.contains("missing runner feature") && error.contains("no-such-feature"),
        "{error}"
    );
    run_ok(
        &[
            "image",
            "save",
            "main.zio",
            "--target",
            "sparc-unknown-unknown",
            "-o",
            "foreign.zioge",
        ],
        &dir,
        &home,
    );
    let error = run_err(&["image", "inspect", "foreign.zioge"], &dir, &home);
    assert!(
        error.contains("target mismatch") && error.contains("sparc-unknown-unknown"),
        "{error}"
    );
}

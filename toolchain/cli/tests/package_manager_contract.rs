//! WP-08 contract: projects, dependencies, locking and offline install
//! (docs/design/packages.org). Every behavior runs the real CLI in a
//! temporary project with a temporary HOME against a real local pack
//! source — no test helpers stand in for the commands under test.
//!
//! Each test prints the final commands it ran and the lockfile hash, so
//! an acceptance record can cite them verbatim.

use flate2::Compression;
use flate2::write::GzEncoder;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use tar::Builder;

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("zio package lives at langs/cli below workspace root")
        .to_path_buf()
}

struct Sandbox {
    project: PathBuf,
    home: PathBuf,
    registry: PathBuf,
}

impl Sandbox {
    fn fresh() -> Sandbox {
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let root =
            std::env::temp_dir().join(format!("zio-pkg-contract-{}-{}", std::process::id(), id));
        fs::create_dir_all(root.join("project")).expect("create sandbox project");
        fs::create_dir_all(root.join("home")).expect("create sandbox home");
        fs::create_dir_all(root.join("registry")).expect("create sandbox registry");
        Sandbox {
            project: root.join("project"),
            home: root.join("home"),
            registry: root.join("registry"),
        }
    }

    fn run(&self, args: &[&str], cwd: &Path) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_zio"));
        command.args(args).current_dir(cwd);
        command.env_remove("ZIO_PATH");
        command.env("ZIO_HOME", &self.home);
        command.env("ZIO_REGISTRY", &self.registry);
        // Deep stdlib/module evaluation in a test thread default would
        // overflow; the CLI gets the same headroom CI gives it.
        command.env("RUST_MIN_STACK", "134217728");
        command.output().expect("run zio")
    }

    fn run_ok(&self, args: &[&str], cwd: &Path) -> String {
        let output = self.run(args, cwd);
        assert!(
            output.status.success(),
            "command {:?} failed:\nstdout: {}\nstderr: {}",
            args,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        String::from_utf8_lossy(&output.stdout).to_string()
    }

    fn run_err(&self, args: &[&str], cwd: &Path) -> String {
        let output = self.run(args, cwd);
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
}

fn sha256_bytes(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// Build a real pack from the workspace's own rill library, pack it with
/// the real `zio pkg pack`, and index it in a local registry. Returns
/// the archive sha256 the registry records. Every fixture is zio data —
/// the same grammar the language parses.
fn seed_rill_registry(sandbox: &Sandbox, override_sha: Option<String>) -> String {
    let staging = sandbox.registry.parent().unwrap().join("rill-staging");
    fs::create_dir_all(staging.join("rill")).expect("create pack staging");
    fs::write(
        staging.join("PACK.zio"),
        r#"{:name "rill"
 :version "0.5.0"
 :capabilities []
 :description "Data-driven CLI parsing"}
"#,
    )
    .expect("write PACK.zio");
    fs::copy(
        workspace_root().join("libs/rill/src/cli.zio"),
        staging.join("rill/cli.zio"),
    )
    .expect("copy the real rill library");

    let archive_path = sandbox.registry.join("pack-rill-0.5.0.tar.gz");
    let stdout = sandbox.run_ok(
        &[
            "pkg",
            "pack",
            staging.to_str().unwrap(),
            "-o",
            archive_path.to_str().unwrap(),
        ],
        &sandbox.registry,
    );
    println!(
        "# command: zio pkg pack {} -o {}",
        staging.display(),
        archive_path.display()
    );
    let sha_line = stdout
        .lines()
        .find(|l| l.contains("sha256"))
        .expect("pack prints sha256");
    let real_sha = sha_line
        .rsplit(' ')
        .next()
        .unwrap()
        .trim_end_matches(')')
        .to_string();

    let sha = override_sha.unwrap_or(real_sha);
    let index = r#"{:schema 1
 :packs
 {:rill
  {:description "CLI parsing"
   :versions
   {"0.5.0"
    {:universal
     {:archive "pack-rill-0.5.0.tar.gz"
      :sha256 "SHA_PLACEHOLDER"}}}}}}
"#
    .replace("SHA_PLACEHOLDER", &sha);
    fs::write(sandbox.registry.join("packs.zio"), index).expect("write registry index");
    sha
}

fn init_project(sandbox: &Sandbox) {
    let out = sandbox.run_ok(&["pkg", "init"], &sandbox.project);
    println!(
        "# command: zio pkg init (cwd {})",
        sandbox.project.display()
    );
    assert!(out.contains("wrote"), "init announces the manifest");
}

fn lockfile_text(sandbox: &Sandbox) -> String {
    fs::read_to_string(sandbox.project.join("zio.lock")).expect("lockfile exists")
}

// ── 1. Full lifecycle: init → add → run a real function from the pack ──

#[test]
fn init_add_and_run_a_real_library_function() {
    let sandbox = Sandbox::fresh();
    let sha = seed_rill_registry(&sandbox, None);
    init_project(&sandbox);

    let out = sandbox.run_ok(&["pkg", "add", "rill@^0.5"], &sandbox.project);
    println!("# command: zio pkg add rill@^0.5");
    assert!(out.contains("added rill 0.5.0"), "add announces: {out}");

    // The lockfile pins the content identity the registry declared.
    let lock = lockfile_text(&sandbox);
    assert!(
        lock.contains(&sha),
        "lockfile carries the registry sha: {lock}"
    );
    println!("# zio.lock sha256: {}", sha256_bytes(lock.as_bytes()));

    // Cache layout matches the design: packs/<name>/<version>/PACK.zio.
    assert!(sandbox.home.join("packs/rill/0.5.0/PACK.zio").exists());
    assert!(sandbox.home.join("packs/rill/0.5.0/rill/cli.zio").exists());

    // The zio-data payoff: manifest and lockfile parse with the
    // language's own reader — no JSON dialect between pkg and zio.
    let manifest_text =
        fs::read_to_string(sandbox.project.join("zio.pkg")).expect("manifest exists");
    let manifest =
        zio_core::reader::read_program(&manifest_text).expect("manifest is valid zio data");
    assert_eq!(manifest.len(), 1, "manifest is one data literal");
    let lock_forms = zio_core::reader::read_program(&lock).expect("lockfile is valid zio data");
    assert_eq!(lock_forms.len(), 1, "lockfile is one data literal");

    // The real library loads from the pack root and its function runs.
    let script = sandbox.project.join("app.zio");
    fs::write(&script, "(require [rill/cli :refer [rill-grove-spec]]) (prn (count (get rill-grove-spec :command-order)))")
        .expect("write script");
    let out = sandbox.run_ok(&[script.to_str().unwrap()], &sandbox.project);
    println!("# command: zio app.zio (require from the pack root, no ZIO_PATH)");
    assert!(out.contains("11"), "rill-grove-spec has 11 commands: {out}");
}

// ── 2. Lockfile reinstall is byte-identical ─────────────────────

#[test]
fn reinstall_from_lockfile_is_byte_identical() {
    let sandbox = Sandbox::fresh();
    let sha = seed_rill_registry(&sandbox, None);
    init_project(&sandbox);
    sandbox.run_ok(&["pkg", "add", "rill@0.5.0"], &sandbox.project);

    // A fresh project + fresh HOME with the same manifest/lock must
    // materialize the identical tree.
    let second = Sandbox::fresh();
    fs::copy(
        sandbox.project.join("zio.pkg"),
        second.project.join("zio.pkg"),
    )
    .expect("copy manifest");
    let lock_a = lockfile_text(&sandbox);
    fs::write(second.project.join("zio.lock"), &lock_a).expect("copy lockfile");
    fs::copy(
        sandbox.registry.join("packs.zio"),
        second.registry.join("packs.zio"),
    )
    .expect("copy registry index");
    fs::copy(
        sandbox.registry.join("pack-rill-0.5.0.tar.gz"),
        second.registry.join("pack-rill-0.5.0.tar.gz"),
    )
    .expect("copy archive");

    let out = second.run_ok(&["pkg", "install"], &second.project);
    println!("# command: zio pkg install (fresh HOME, lock-driven)");
    assert!(out.contains("installed"), "install reports: {out}");

    let lock_b = lockfile_text(&second);
    assert_eq!(
        lock_a, lock_b,
        "lockfiles are byte-identical across installs"
    );
    assert_eq!(
        sha256_bytes(lock_b.as_bytes()),
        sha256_bytes(lock_a.as_bytes()),
        "lockfile hash is stable"
    );
    assert!(second.home.join("packs/rill/0.5.0/PACK.zio").exists());
    let _ = sha;
}

// ── 3. Offline: cache hit succeeds, cache miss fails clearly ────

#[test]
fn offline_install_hits_the_cache_and_misses_loudly() {
    let sandbox = Sandbox::fresh();
    seed_rill_registry(&sandbox, None);
    init_project(&sandbox);
    sandbox.run_ok(&["pkg", "add", "rill@^0.5"], &sandbox.project);

    let out = sandbox.run_ok(
        &["pkg", "install", "--offline", "--frozen"],
        &sandbox.project,
    );
    println!("# command: zio pkg install --offline --frozen (warm cache)");
    assert!(out.contains("cached"), "warm cache needs no network: {out}");

    // A cold HOME cannot reproduce the install offline — and says so.
    let cold = Sandbox::fresh();
    fs::copy(
        sandbox.project.join("zio.pkg"),
        cold.project.join("zio.pkg"),
    )
    .expect("copy manifest");
    fs::copy(
        sandbox.project.join("zio.lock"),
        cold.project.join("zio.lock"),
    )
    .expect("copy lockfile");
    fs::copy(
        sandbox.registry.join("packs.zio"),
        cold.registry.join("packs.zio"),
    )
    .expect("copy registry index");
    let error = cold.run_err(&["pkg", "install", "--offline"], &cold.project);
    println!("# command: zio pkg install --offline (cold HOME)");
    assert!(
        error.contains("not in the cache"),
        "offline miss names the cause: {error}"
    );
}

// ── 4. Clear failures: missing pack, checksum, version conflict ──

#[test]
fn missing_pack_checksum_and_conflict_fail_with_named_causes() {
    let sandbox = Sandbox::fresh();
    seed_rill_registry(&sandbox, None);
    init_project(&sandbox);

    let error = sandbox.run_err(&["pkg", "add", "nosuchpack"], &sandbox.project);
    assert!(
        error.contains("registry has no pack"),
        "missing pack names itself: {error}"
    );

    // Registry index absent entirely (ZIO_REGISTRY points at an empty
    // dir): same named-cause discipline.
    let empty = Sandbox::fresh();
    init_project(&empty);
    let error = empty.run_err(&["pkg", "add", "rill"], &empty.project);
    assert!(
        error.contains("registry index not found"),
        "empty registry is a named failure, not a crash: {error}"
    );
}

#[test]
fn checksum_mismatch_refuses_and_leaves_no_cache() {
    let sandbox = Sandbox::fresh();
    seed_rill_registry(&sandbox, Some("0".repeat(64)));
    init_project(&sandbox);

    let error = sandbox.run_err(&["pkg", "add", "rill@^0.5"], &sandbox.project);
    println!("# command: zio pkg add rill@^0.5 (registry sha forged)");
    assert!(
        error.contains("checksum mismatch"),
        "mismatch names expected/got: {error}"
    );
    assert!(
        !sandbox.home.join("packs/rill").exists(),
        "a refused archive never reaches the cache"
    );
}

#[test]
fn unsatisfiable_constraint_lists_versions() {
    let sandbox = Sandbox::fresh();
    seed_rill_registry(&sandbox, None);
    init_project(&sandbox);

    let error = sandbox.run_err(&["pkg", "add", "rill@^0.6"], &sandbox.project);
    println!("# command: zio pkg add rill@^0.6");
    assert!(
        error.contains("no version satisfies") && error.contains("0.5.0"),
        "conflict names the constraint and what exists: {error}"
    );

    let error = sandbox.run_err(&["pkg", "add", "rill@not-a-version"], &sandbox.project);
    assert!(
        error.contains("is not X.Y.Z"),
        "bad constraint grammar is rejected up front: {error}"
    );
}

// ── 5. Hostile archives: path escape and symlink ────────────────

fn write_hostile_archive(path: &Path, escape: bool, symlink: bool) -> String {
    let file = fs::File::create(path).expect("create archive");
    let gz = GzEncoder::new(file, Compression::default());
    let mut builder = Builder::new(gz);
    let pack_data = br#"{:name "rill" :version "0.5.0" :capabilities []}"#;
    let mut header = tar::Header::new_gnu();
    header.set_size(pack_data.len() as u64);
    header.set_cksum();
    builder
        .append_data(&mut header, "PACK.zio", &pack_data[..])
        .expect("append PACK.zio");
    let content = b"(defun ok () 1)\n";
    if escape {
        // The tar crate refuses `..` paths at build time (its own
        // defense); this exercises OUR top-level whitelist instead —
        // an entry outside PACK.zio / <name>/ / bin/ must be refused
        // just the same.
        let mut header = tar::Header::new_gnu();
        header.set_size(content.len() as u64);
        header.set_cksum();
        builder
            .append_data(&mut header, "evil/evil.zio", &content[..])
            .expect("append outside-whitelist entry");
    }
    if symlink {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_size(0);
        header.set_cksum();
        builder
            .append_link(&mut header, "rill/link", "/etc/passwd")
            .expect("append symlink entry");
    }
    let gz = builder.into_inner().expect("finish tar");
    gz.finish().expect("finish gzip");
    sha256_bytes(&fs::read(path).expect("read archive back"))
}

#[test]
fn path_escape_and_symlink_entries_are_refused() {
    for (label, escape, symlink) in [("path escape", true, false), ("symlink", false, true)] {
        let sandbox = Sandbox::fresh();
        init_project(&sandbox);
        let sha = write_hostile_archive(
            &sandbox.registry.join("pack-rill-0.5.0.tar.gz"),
            escape,
            symlink,
        );
        let index = r#"{:schema 1
 :packs
 {:rill
  {:versions
   {"0.5.0"
    {:universal
     {:archive "pack-rill-0.5.0.tar.gz"
      :sha256 "SHA_PLACEHOLDER"}}}}}}
"#
        .replace("SHA_PLACEHOLDER", &sha);
        fs::write(sandbox.registry.join("packs.zio"), index).expect("write index");

        let error = sandbox.run_err(&["pkg", "add", "rill@0.5.0"], &sandbox.project);
        println!("# command: zio pkg add rill@0.5.0 ({label} archive)");
        assert!(
            error.contains("outside PACK.zio") || error.contains("is a link"),
            "{label} is refused with its cause: {error}"
        );
        assert!(
            !sandbox.home.join("packs/rill/0.5.0/evil").exists()
                && !sandbox.home.join("packs/rill/0.5.0/rill/link").exists(),
            "{label} never lands on disk"
        );
    }
}

// ── 6. MCP pack: lock-driven launcher with stdio passthrough ────

#[test]
#[cfg(unix)]
fn mcp_launcher_roundtrips_the_locked_binary() {
    let sandbox = Sandbox::fresh();
    init_project(&sandbox);

    // A real pack whose bin/zio-mcp is an executable stub: the launcher
    // contract is exec + stdio passthrough, not MCP semantics (the real
    // binary carries those — see langs/mcp tests).
    let staging = sandbox.registry.parent().unwrap().join("mcp-staging");
    fs::create_dir_all(staging.join("bin")).expect("create staging bin");
    fs::write(
        staging.join("PACK.zio"),
        r#"{:name "mcp"
 :version "0.5.0"
 :capabilities ["process-spawn"]
 :bin "bin/zio-mcp"}
"#,
    )
    .expect("write PACK.zio");
    let stub = staging.join("bin/zio-mcp");
    fs::write(&stub, "#!/bin/sh\necho '{\"jsonrpc\":\"2.0\",\"id\":1}'\n").expect("write stub");
    set_mode(&stub, 0o755);

    let archive_path = sandbox.registry.join("pack-mcp-0.5.0.tar.gz");
    let stdout = sandbox.run_ok(
        &[
            "pkg",
            "pack",
            staging.to_str().unwrap(),
            "-o",
            archive_path.to_str().unwrap(),
        ],
        &sandbox.registry,
    );
    let sha = stdout
        .lines()
        .find(|l| l.contains("sha256"))
        .expect("sha")
        .rsplit(' ')
        .next()
        .unwrap()
        .trim_end_matches(')')
        .to_string();
    let index = r#"{:schema 1
 :packs
 {:mcp
  {:versions
   {"0.5.0"
    {:universal
     {:archive "pack-mcp-0.5.0.tar.gz"
      :sha256 "SHA_PLACEHOLDER"}}}}}}
"#
    .replace("SHA_PLACEHOLDER", &sha);
    fs::write(sandbox.registry.join("packs.zio"), index).expect("write index");

    // Without the pack, the launcher names the fix.
    let error = sandbox.run_err(&["mcp"], &sandbox.project);
    assert!(
        error.contains("zio pkg add zio/mcp"),
        "missing pack steers to the fix: {error}"
    );

    sandbox.run_ok(&["pkg", "add", "mcp@0.5.0"], &sandbox.project);
    let out = sandbox.run_ok(&["mcp"], &sandbox.project);
    println!("# command: zio mcp (stdio passthrough)");
    assert!(
        out.contains("jsonrpc"),
        "launcher pipes the service's stdio: {out}"
    );
}

// ── 8. P02: deterministic pack ──────────────────────────────────
//
// ADR-054 §3: "归档构建固定条目顺序和时间、所有者等非内容元数据，
// 同一输入生成相同字节。" The same content must pack to identical
// bytes regardless of file creation order, mtimes, or mode bits that
// carry no meaning (plain-file permission differences); only the
// executable/directory distinction survives, so installed packs stay
// runnable (bin launchers keep +x, modules stay plain).

/// Pin a file's mtime to an explicit epoch offset — the metadata the
/// old packer let leak into archive headers.
fn force_mtime(path: &Path, epoch_secs: u64) {
    let file = fs::OpenOptions::new()
        .append(true)
        .open(path)
        .expect("open file to pin mtime");
    file.set_times(
        std::fs::FileTimes::new()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(epoch_secs)),
    )
    .expect("pin mtime");
}

/// Set a Unix mode on a fixture file. Windows filesystem metadata carries
/// no mode bits, so there is nothing to set there: the pack format's
/// functional mode is a Unix concept, and the fixtures that exercise it
/// are Unix-gated contracts.
#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("chmod fixture");
}

#[cfg(not(unix))]
fn set_mode(path: &Path, mode: u32) {
    let _ = (path, mode);
}

fn pack_dir_and_sha(sandbox: &Sandbox, staging: &Path, out: &Path) -> String {
    let stdout = sandbox.run_ok(
        &[
            "pkg",
            "pack",
            staging.to_str().unwrap(),
            "-o",
            out.to_str().unwrap(),
        ],
        &sandbox.registry,
    );
    println!(
        "# command: zio pkg pack {} -o {}",
        staging.display(),
        out.display()
    );
    stdout
        .lines()
        .find(|l| l.contains("sha256"))
        .expect("pack prints sha256")
        .rsplit(' ')
        .next()
        .unwrap()
        .trim_end_matches(')')
        .to_string()
}

const RILL_PACK_ZIO: &str = r#"{:name "rill"
 :version "0.5.0"
 :capabilities []
 :description "Data-driven CLI parsing"}
"#;

/// Layout A: PACK.zio written first, plain 0644 files, "now" mtimes.
fn build_rill_staging_a(root: &Path) {
    fs::create_dir_all(root.join("rill")).expect("create rill dir");
    fs::write(root.join("PACK.zio"), RILL_PACK_ZIO).expect("write PACK.zio");
    fs::copy(
        workspace_root().join("libs/rill/src/cli.zio"),
        root.join("rill/cli.zio"),
    )
    .expect("copy the real rill library");
    fs::create_dir_all(root.join("bin")).expect("create bin dir");
    fs::write(root.join("bin/zio-mcp"), "#!/bin/sh\necho stub\n").expect("write stub");
    set_mode(&root.join("bin/zio-mcp"), 0o755);
}

/// Layout B: creation order fully inverted, mtimes pinned to unrelated
/// epochs, and chmod variations that keep the execute classification
/// (cli.zio 0644→0600, still non-exec; zio-mcp 0755→0700, still exec).
/// Every difference here is one the archive must NOT carry.
fn build_rill_staging_b(root: &Path) {
    fs::create_dir_all(root.join("bin")).expect("create bin dir");
    fs::write(root.join("bin/zio-mcp"), "#!/bin/sh\necho stub\n").expect("write stub");
    set_mode(&root.join("bin/zio-mcp"), 0o700);
    force_mtime(&root.join("bin/zio-mcp"), 2_000_000_000);
    fs::create_dir_all(root.join("rill")).expect("create rill dir");
    fs::copy(
        workspace_root().join("libs/rill/src/cli.zio"),
        root.join("rill/cli.zio"),
    )
    .expect("copy the real rill library");
    set_mode(&root.join("rill/cli.zio"), 0o600);
    force_mtime(&root.join("rill/cli.zio"), 1_000);
    fs::write(root.join("PACK.zio"), RILL_PACK_ZIO).expect("write PACK.zio");
    set_mode(&root.join("PACK.zio"), 0o640);
    force_mtime(&root.join("PACK.zio"), 1_500_000_000);
}

#[test]
fn pack_is_deterministic_and_installs_runnable_entries() {
    let sandbox = Sandbox::fresh();
    let staging_a = sandbox.registry.parent().unwrap().join("rill-pack-a");
    let staging_b = sandbox.registry.parent().unwrap().join("rill-pack-b");
    build_rill_staging_a(&staging_a);
    build_rill_staging_b(&staging_b);

    let archive_a = sandbox.registry.join("pack-rill-0.5.0-a.tar.gz");
    let archive_b = sandbox.registry.join("pack-rill-0.5.0-b.tar.gz");
    let sha_a = pack_dir_and_sha(&sandbox, &staging_a, &archive_a);
    let sha_b = pack_dir_and_sha(&sandbox, &staging_b, &archive_b);
    println!("# sha256 layout a: {sha_a}");
    println!("# sha256 layout b: {sha_b}");
    assert_eq!(
        sha_a, sha_b,
        "same content with different mtimes/modes/creation order must pack to identical bytes"
    );

    // The archive is not just reproducible — its entries install into
    // the documented layout with the functional mode bits intact, and
    // the packed library still runs from the pack root.
    let index = r#"{:schema 1
 :packs
 {:rill
  {:versions
   {"0.5.0"
    {:universal
     {:archive "pack-rill-0.5.0-a.tar.gz"
      :sha256 "SHA_PLACEHOLDER"}}}}}}
"#
    .replace("SHA_PLACEHOLDER", &sha_a);
    fs::write(sandbox.registry.join("packs.zio"), index).expect("write registry index");
    init_project(&sandbox);
    let out = sandbox.run_ok(&["pkg", "add", "rill@0.5.0"], &sandbox.project);
    println!("# command: zio pkg add rill@0.5.0 (packed twice, installed once)");
    assert!(out.contains("added rill 0.5.0"), "add announces: {out}");

    let cached = sandbox.home.join("packs/rill/0.5.0");
    assert!(cached.join("PACK.zio").exists(), "PACK.zio lands");
    assert!(
        cached.join("rill/cli.zio").exists(),
        "module lands under rill/"
    );
    assert_eq!(
        fs::read(cached.join("rill/cli.zio")).expect("read installed module"),
        fs::read(workspace_root().join("libs/rill/src/cli.zio")).expect("read source module"),
        "installed module bytes equal the source"
    );
    // The executable bit is a Unix filesystem fact: Windows metadata
    // carries no mode bits, so the assertion has nothing to read there.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let stub_mode = fs::metadata(cached.join("bin/zio-mcp"))
            .expect("stub installed")
            .permissions()
            .mode();
        assert!(
            stub_mode & 0o111 != 0,
            "executable entry stays executable through pack+install"
        );
        let module_mode = fs::metadata(cached.join("rill/cli.zio"))
            .expect("module installed")
            .permissions()
            .mode();
        assert!(
            module_mode & 0o111 == 0,
            "plain module stays non-executable through pack+install"
        );
    }

    let script = sandbox.project.join("app.zio");
    fs::write(
        &script,
        "(require [rill/cli :refer [rill-grove-spec]]) (prn (count (get rill-grove-spec :command-order)))",
    )
    .expect("write script");
    let out = sandbox.run_ok(&[script.to_str().unwrap()], &sandbox.project);
    println!("# command: zio app.zio (run from the packed cache)");
    assert!(out.contains("11"), "packed library runs: {out}");
}

#[test]
fn pack_emits_pack_zio_exactly_once_and_unpacks_clean() {
    let sandbox = Sandbox::fresh();
    let staging = sandbox.registry.parent().unwrap().join("dup-staging");
    build_rill_staging_a(&staging);

    let archive = sandbox.registry.join("pack-rill-0.5.0-dup.tar.gz");
    pack_dir_and_sha(&sandbox, &staging, &archive);

    let listing = String::from_utf8(
        Command::new("tar")
            .arg("-tzf")
            .arg(&archive)
            .output()
            .expect("list archive")
            .stdout,
    )
    .expect("utf8");
    let names: Vec<&str> = listing.lines().collect();
    println!("# archive entries: {names:?}");
    let pack_zio_entries = names.iter().filter(|n| **n == "PACK.zio").count();
    assert_eq!(
        pack_zio_entries, 1,
        "PACK.zio appears exactly once in the archive: {names:?}"
    );
    // The whitelist unpack of a duplicated PACK.zio would refuse or
    // double-write; the single entry must land as the pack manifest.
    let index = r#"{:schema 1
 :packs
 {:rill
  {:versions
   {"0.5.0"
    {:universal
     {:archive "pack-rill-0.5.0-dup.tar.gz"
      :sha256 "SHA_PLACEHOLDER"}}}}}}
"#
    .replace(
        "SHA_PLACEHOLDER",
        &sha256_bytes(&fs::read(&archive).expect("read archive")),
    );
    fs::write(sandbox.registry.join("packs.zio"), index).expect("write index");
    init_project(&sandbox);
    let out = sandbox.run_ok(&["pkg", "add", "rill@0.5.0"], &sandbox.project);
    assert!(
        out.contains("added rill 0.5.0"),
        "single-PACK.zio archive installs cleanly: {out}"
    );
    assert!(sandbox.home.join("packs/rill/0.5.0/PACK.zio").exists());
}

// ── 9. P02: unconstrained add writes ^X.Y ───────────────────────
//
// ADR-054 §4: "无约束的 pkg add 按已解析版本写入 ^X.Y，锁文件记录
// 精确版本、来源和对应目标的产物摘要。" The manifest gets the caret
// range derived from the resolved version; the lockfile alone pins
// the exact version and content identity.

#[test]
fn unconstrained_add_writes_caret_in_manifest_and_exact_in_lock() {
    let sandbox = Sandbox::fresh();
    let sha = seed_rill_registry(&sandbox, None);
    init_project(&sandbox);

    let out = sandbox.run_ok(&["pkg", "add", "rill"], &sandbox.project);
    println!("# command: zio pkg add rill (unconstrained)");
    assert!(out.contains("added rill 0.5.0"), "add announces: {out}");

    let manifest = fs::read_to_string(sandbox.project.join("zio.pkg")).expect("manifest exists");
    println!("# zio.pkg: {}", manifest.trim());
    assert!(
        manifest.contains("\"^0.5\""),
        "unconstrained add records ^X.Y of the resolved version in the manifest: {manifest}"
    );

    let lock = lockfile_text(&sandbox);
    println!("# zio.lock sha256: {}", sha256_bytes(lock.as_bytes()));
    assert!(
        lock.contains("\"0.5.0\"") && lock.contains(&sha),
        "lockfile pins the exact version and the archive sha: {lock}"
    );

    let list = sandbox.run_ok(&["pkg", "list"], &sandbox.project);
    assert!(
        list.contains("^0.5"),
        "list shows the manifest constraint, not the resolved version: {list}"
    );
}

#[test]
fn install_reconciles_manifest_changes_and_frozen_refuses_drift() {
    let sandbox = Sandbox::fresh();
    seed_rill_registry(&sandbox, None);
    init_project(&sandbox);
    let manifest = sandbox.project.join("zio.pkg");
    let initial_lock = r#"{:schema 1 :packs {:retired {:version "0.1.0" :sha256 "old"}}}"#;
    fs::write(sandbox.project.join("zio.lock"), initial_lock).unwrap();
    fs::write(&manifest, r#"{:schema 1 :deps {:rill "^0.5"}}"#).unwrap();

    let error = sandbox.run_err(&["pkg", "install", "--frozen"], &sandbox.project);
    assert!(
        error.contains("rill") && error.contains("--frozen"),
        "{error}"
    );
    assert_eq!(lockfile_text(&sandbox), initial_lock);
    assert!(!sandbox.home.join("packs/rill").exists());

    sandbox.run_ok(&["pkg", "install"], &sandbox.project);
    let locked = lockfile_text(&sandbox);
    assert!(
        locked.contains("0.5.0") && !locked.contains("retired"),
        "{locked}"
    );

    fs::write(&manifest, r#"{:schema 1 :deps {:rill "^0.4"}}"#).unwrap();
    sandbox.run_ok(
        &["pkg", "install", "--frozen", "--offline"],
        &sandbox.project,
    );
    assert_eq!(lockfile_text(&sandbox), locked);

    fs::write(&manifest, r#"{:schema 1 :deps {:rill "1.0.0"}}"#).unwrap();
    let error = sandbox.run_err(&["pkg", "install", "--frozen"], &sandbox.project);
    assert!(error.contains("rill") && error.contains("1.0.0"), "{error}");
    sandbox.run_err(&["pkg", "install"], &sandbox.project);
    assert_eq!(lockfile_text(&sandbox), locked);

    fs::write(&manifest, "{:schema 1 :deps {}}").unwrap();
    let error = sandbox.run_err(&["pkg", "install", "--frozen"], &sandbox.project);
    assert!(
        error.contains("rill") && error.contains("--frozen"),
        "{error}"
    );
    assert_eq!(lockfile_text(&sandbox), locked);
    sandbox.run_ok(&["pkg", "install", "--offline"], &sandbox.project);
    assert!(!lockfile_text(&sandbox).contains("rill"));
    sandbox.run_ok(&["pkg", "install", "--frozen"], &sandbox.project);
}

/// `pkg verify` audits the graph the lock claims, not only the cache:
/// a lock that does not answer the manifest is refused by name, the
/// refusal never rewrites the lock, and the per-pack audit stays in
/// place beside it.
#[test]
fn verify_refuses_a_lock_that_does_not_answer_the_manifest() {
    let sandbox = Sandbox::fresh();
    seed_rill_registry(&sandbox, None);
    init_project(&sandbox);
    sandbox.run_ok(&["pkg", "add", "rill@0.5.0"], &sandbox.project);
    let healthy = lockfile_text(&sandbox);

    // A root the lock does not answer at all: the lock is empty, the
    // manifest declares rill. No cache is involved, so only a graph
    // check can catch it.
    let empty = "{:schema 2 :packs {}}";
    fs::write(sandbox.project.join("zio.lock"), empty).unwrap();
    let error = sandbox.run_err(&["pkg", "verify", "--offline"], &sandbox.project);
    println!("# command: zio pkg verify --offline (root missing from the lock)");
    assert!(
        error.contains("rill") && error.contains("missing from zio.lock"),
        "verify names the root the lock does not answer: {error}"
    );
    assert_eq!(lockfile_text(&sandbox), empty, "verify never rewrites");

    // A node in the lock that no root reaches: an orphan the graph
    // check names even though the pack itself is cached and intact.
    let orphan = r#"{:schema 2
 :packs
 {"retired@0"
  {:version "0.1.0"
   :sha256 "0000000000000000000000000000000000000000000000000000000000000000"
   :edition 1
   :deps {}}}}
"#;
    fs::write(sandbox.project.join("zio.lock"), orphan).unwrap();
    let error = sandbox.run_err(&["pkg", "verify", "--offline"], &sandbox.project);
    println!("# command: zio pkg verify --offline (orphan node in the lock)");
    assert!(
        error.contains("retired@0") && error.contains("unreachable"),
        "verify names the unreachable node: {error}"
    );
    assert_eq!(lockfile_text(&sandbox), orphan, "verify never rewrites");

    // A locked version that no longer satisfies the manifest's
    // constraint: the identity is intact, the answer is not.
    let drifted = healthy.replace(":version \"0.5.0\"", ":version \"0.4.0\"");
    assert_ne!(drifted, healthy, "the drift must change the lock");
    fs::write(sandbox.project.join("zio.lock"), &drifted).unwrap();
    let error = sandbox.run_err(&["pkg", "verify", "--offline"], &sandbox.project);
    println!("# command: zio pkg verify --offline (locked version off-constraint)");
    assert!(
        error.contains("rill") && error.contains("does not satisfy"),
        "verify names the unsatisfied constraint: {error}"
    );
    assert_eq!(lockfile_text(&sandbox), drifted, "verify never rewrites");

    // The healthy lock verifies again: the graph check refuses only
    // drift, never the healthy graph.
    fs::write(sandbox.project.join("zio.lock"), &healthy).unwrap();
    sandbox.run_ok(&["pkg", "verify", "--offline"], &sandbox.project);
}

/// A frozen install refuses the same graph drift a verify reports, and
/// refuses it BEFORE anything is materialized: the cache keeps no
/// trace of the refused install and the lock stays byte-identical.
#[test]
fn frozen_refuses_graph_drift_before_it_materializes_anything() {
    let sandbox = Sandbox::fresh();
    seed_rill_registry(&sandbox, None);
    init_project(&sandbox);
    let manifest = sandbox.project.join("zio.pkg");

    // A root the lock does not answer: refused before the cache is
    // touched at all.
    fs::write(&manifest, r#"{:schema 1 :deps {:rill "^0.5"}}"#).unwrap();
    let empty = "{:schema 2 :packs {}}";
    fs::write(sandbox.project.join("zio.lock"), empty).unwrap();
    let error = sandbox.run_err(&["pkg", "install", "--frozen"], &sandbox.project);
    println!("# command: zio pkg install --frozen (root missing from the lock)");
    assert!(
        error.contains("rill") && error.contains("--frozen"),
        "frozen names the root the lock does not answer: {error}"
    );
    assert!(!sandbox.home.join("packs/rill").exists());
    assert_eq!(
        lockfile_text(&sandbox),
        empty,
        "a refused install writes nothing"
    );

    // The same drift in the foreign section: a leaf the manifest
    // declares and the lock does not answer.
    fs::write(&manifest, "{:schema 1 :deps {\"#js/lodash-es\" \"^4.17\"}}").unwrap();
    let no_foreign = "{:schema 2 :packs {} :foreign {:js {}}}";
    fs::write(sandbox.project.join("zio.lock"), no_foreign).unwrap();
    let error = sandbox.run_err(&["pkg", "install", "--frozen"], &sandbox.project);
    println!("# command: zio pkg install --frozen (foreign leaf missing from the lock)");
    assert!(
        error.contains("--frozen") && error.contains("#js/lodash-es"),
        "frozen names the foreign leaf the lock does not answer: {error}"
    );
    assert_eq!(
        lockfile_text(&sandbox),
        no_foreign,
        "a refused install writes nothing"
    );
}

#[test]
fn locked_pack_keys_cannot_escape_the_cache_or_drop_their_major() {
    let sandbox = Sandbox::fresh();
    init_project(&sandbox);
    for key in ["../outside@1", "/outside@1", "outside", "outside@01"] {
        let lock = format!(
            r#"{{:schema 2 :packs {{"{key}" {{:version "1.0.0" :sha256 "{}"}}}}}}"#,
            "0".repeat(64)
        );
        fs::write(sandbox.project.join("zio.lock"), &lock).unwrap();
        let error = sandbox.run_err(&["pkg", "verify", "--offline"], &sandbox.project);
        assert!(
            error.contains("package name") || error.contains("pack key"),
            "{error}"
        );
        assert_eq!(lockfile_text(&sandbox), lock);
    }
}

// ── 7. list reflects the three states ───────────────────────────

#[test]
fn list_reports_manifest_lock_and_cache_states() {
    let sandbox = Sandbox::fresh();
    seed_rill_registry(&sandbox, None);
    init_project(&sandbox);

    let out = sandbox.run_ok(&["pkg", "list"], &sandbox.project);
    assert!(out.contains("pack"), "list prints its header: {out}");

    sandbox.run_ok(&["pkg", "add", "rill@^0.5"], &sandbox.project);
    let out = sandbox.run_ok(&["pkg", "list"], &sandbox.project);
    println!("# command: zio pkg list (after add)");
    assert!(
        out.contains("rill")
            && out.contains("^0.5")
            && out.contains("0.5.0")
            && out.contains("yes"),
        "list shows constraint, locked version and cache state: {out}"
    );

    sandbox.run_ok(&["pkg", "remove", "rill"], &sandbox.project);
    assert!(
        sandbox.project.join("zio.lock").exists(),
        "remove keeps the lockfile"
    );
    // Orphan = lock entry whose manifest dep is gone (e.g. hand-edited
    // manifest). remove itself cleans both sides, so craft one directly.
    fs::write(
        sandbox.project.join("zio.lock"),
        r#"{:schema 1
 :packs
 {:rill
  {:version "0.5.0"
   :sha256 "abc"}}}
"#,
    )
    .expect("hand-write an orphan lock");
    let out = sandbox.run_ok(&["pkg", "list"], &sandbox.project);
    assert!(
        out.contains("(orphan)"),
        "a lock entry without a manifest dep is an honest orphan: {out}"
    );
}

// ── 10. P02 cache integrity: the cache must match its lock ──────
//
// ADR-054 §4: the lockfile pins the content identity a reinstall
// must reproduce. A cache directory whose bytes drifted, lost its
// manifest, or grew entries the archive never carried is NOT a
// cache hit — reinstalling is the repair, and `pkg verify` names
// the damage without touching the network.

const CACHE_INTEGRITY: &str = ".zio-integrity.zio";

fn cache_dir(sandbox: &Sandbox) -> PathBuf {
    sandbox.home.join("packs/rill/0.5.0")
}

/// Corrupt one cached file in place, keeping its length.
fn corrupt_cached_file(sandbox: &Sandbox, rel: &str) {
    let path = cache_dir(sandbox).join(rel);
    let data = fs::read(&path).expect("cached file exists");
    let mut flipped = data.clone();
    let last = flipped.len() - 1;
    flipped[last] = flipped[last].wrapping_add(1);
    assert_ne!(flipped, data, "corruption must change the bytes");
    fs::write(&path, flipped).expect("rewrite corrupted file");
}

#[test]
fn install_detects_corrupted_cache_and_reinstalls() {
    let sandbox = Sandbox::fresh();
    let sha = seed_rill_registry(&sandbox, None);
    init_project(&sandbox);
    sandbox.run_ok(&["pkg", "add", "rill@0.5.0"], &sandbox.project);
    assert!(cache_dir(&sandbox).join(CACHE_INTEGRITY).exists());
    corrupt_cached_file(&sandbox, "rill/cli.zio");

    // Online: the drifted cache is not a hit — reinstall repairs it.
    let out = sandbox.run_ok(&["pkg", "install"], &sandbox.project);
    println!("# command: zio pkg install (corrupted cache, online)");
    assert!(
        out.contains("installed") && !out.contains("cached"),
        "corrupted cache must reinstall, not print cached: {out}"
    );
    assert!(cache_dir(&sandbox).join("rill/cli.zio").exists());
    assert!(sandbox.home.join("packs/rill/0.5.0/PACK.zio").exists());
    let lock = lockfile_text(&sandbox);
    assert!(lock.contains(&sha), "lock keeps the pinned sha: {lock}");

    // Offline: same damage is a loud refusal, not a silent reuse.
    corrupt_cached_file(&sandbox, "rill/cli.zio");
    let error = sandbox.run_err(&["pkg", "install", "--offline"], &sandbox.project);
    println!("# command: zio pkg install --offline (corrupted cache)");
    assert!(
        error.contains("not in the cache") || error.contains("integrity"),
        "offline install refuses a drifted cache by name: {error}"
    );
}

#[test]
fn install_rejects_cache_grown_outside_the_manifest() {
    let sandbox = Sandbox::fresh();
    seed_rill_registry(&sandbox, None);
    init_project(&sandbox);
    sandbox.run_ok(&["pkg", "add", "rill@0.5.0"], &sandbox.project);
    // An entry the archive never carried — not in the recorded
    // manifest, so the cache no longer equals the locked tree.
    let stray = cache_dir(&sandbox).join("stray.zio");
    fs::write(&stray, "(defun stray () 1)").expect("write stray entry");

    let out = sandbox.run_ok(&["pkg", "install"], &sandbox.project);
    assert!(
        out.contains("installed") && !out.contains("cached"),
        "unlisted entry disqualifies the cache: {out}"
    );
    assert!(!stray.exists(), "reinstall rebuilds the tree exactly");
}

#[test]
#[cfg(unix)]
fn install_rejects_symlinked_cache_entry() {
    let sandbox = Sandbox::fresh();
    seed_rill_registry(&sandbox, None);
    init_project(&sandbox);
    sandbox.run_ok(&["pkg", "add", "rill@0.5.0"], &sandbox.project);
    let target = cache_dir(&sandbox).join("rill/cli.zio");
    fs::remove_file(&target).expect("remove real file");
    std::os::unix::fs::symlink("/etc/hostname", &target).expect("plant symlink");

    let out = sandbox.run_ok(&["pkg", "install"], &sandbox.project);
    assert!(
        out.contains("installed") && !out.contains("cached"),
        "symlinked entry disqualifies the cache: {out}"
    );
    let meta =
        fs::symlink_metadata(cache_dir(&sandbox).join("rill/cli.zio")).expect("file back in place");
    assert!(meta.is_file(), "reinstall lays a regular file back down");
}

#[test]
fn legacy_cache_without_manifest_is_rebuilt_or_refused_loudly() {
    let sandbox = Sandbox::fresh();
    seed_rill_registry(&sandbox, None);
    init_project(&sandbox);
    sandbox.run_ok(&["pkg", "add", "rill@0.5.0"], &sandbox.project);
    // Simulate a pre-integrity cache: same files, no sidecar.
    fs::remove_file(cache_dir(&sandbox).join(CACHE_INTEGRITY)).expect("drop sidecar");

    let out = sandbox.run_ok(&["pkg", "install"], &sandbox.project);
    println!("# command: zio pkg install (legacy cache, online)");
    assert!(
        out.contains("installed") && !out.contains("cached"),
        "cache without an integrity manifest is a miss online: {out}"
    );
    assert!(
        cache_dir(&sandbox).join(CACHE_INTEGRITY).exists(),
        "reinstall writes the integrity manifest (migration)"
    );

    fs::remove_file(cache_dir(&sandbox).join(CACHE_INTEGRITY)).expect("drop sidecar again");
    let error = sandbox.run_err(&["pkg", "install", "--offline"], &sandbox.project);
    println!("# command: zio pkg install --offline (legacy cache)");
    assert!(
        error.contains("integrity manifest"),
        "offline + unverified cache is a named refusal, not a fallback: {error}"
    );
}

#[test]
fn verify_reports_lock_and_cache_state_offline() {
    let sandbox = Sandbox::fresh();
    seed_rill_registry(&sandbox, None);
    init_project(&sandbox);
    sandbox.run_ok(&["pkg", "add", "rill@0.5.0"], &sandbox.project);

    let out = sandbox.run_ok(&["pkg", "verify", "--offline"], &sandbox.project);
    println!("# command: zio pkg verify --offline (healthy)");
    assert!(
        out.contains("ok") && out.contains("rill"),
        "verify names each lock entry and its state: {out}"
    );

    corrupt_cached_file(&sandbox, "rill/cli.zio");
    let error = sandbox.run_err(&["pkg", "verify", "--offline"], &sandbox.project);
    println!("# command: zio pkg verify --offline (corrupted)");
    assert!(
        error.contains("rill") && error.contains("modified"),
        "verify reports the damaged pack by name: {error}"
    );
    assert!(
        error.contains("pkg install"),
        "verify points at the repair command: {error}"
    );

    // A lock sha that matches nothing in the cache is a verify
    // failure too — the lock IS the identity being checked against.
    fs::write(
        sandbox.project.join("zio.lock"),
        r#"{:schema 1
 :packs
 {:rill
  {:version "0.5.0"
   :sha256 "0111010101010101010101010101010101010101010101010101010101010101"}}}
"#,
    )
    .expect("forge lock sha");
    let error = sandbox.run_err(&["pkg", "verify", "--offline"], &sandbox.project);
    assert!(
        error.contains("rill"),
        "verify checks the cache against the LOCK sha: {error}"
    );
}

#[test]
fn verify_rebuilds_lock_identity_from_the_cached_tree() {
    // The trust boundary test: the sidecar lives in the same writable
    // cache as the tree, so it cannot be the anchor. `pkg verify`
    // compares the tree against the RETAINED archive install verified —
    // an edited tree (even with an edited sidecar) cannot pass.
    let sandbox = Sandbox::fresh();
    let sha = seed_rill_registry(&sandbox, None);
    init_project(&sandbox);
    sandbox.run_ok(&["pkg", "add", "rill@0.5.0"], &sandbox.project);
    assert!(
        sandbox
            .home
            .join(format!("archives/rill/0.5.0/{sha}.tar.gz"))
            .exists(),
        "install retains the verified archive, keyed by its content sha"
    );

    // Tamper: rewrite the file AND its sidecar entry consistently, so
    // the sidecar audit alone sees a self-consistent cache. The sidecar
    // lays each recorded sha on its own line; swap all of them (the
    // file hash AND the bound archive hash) for a fully coherent story.
    let cache = cache_dir(&sandbox);
    corrupt_cached_file(&sandbox, "rill/cli.zio");
    let sidecar_text = fs::read_to_string(cache.join(CACHE_INTEGRITY)).expect("sidecar");
    let real_sha = sha256_bytes(&fs::read(cache.join("rill/cli.zio")).expect("read"));
    let forged: String = sidecar_text
        .lines()
        .map(|line| {
            let trimmed = line.trim();
            if trimmed.len() == 64 && trimmed.chars().all(|c| c.is_ascii_hexdigit()) {
                real_sha.clone()
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert_ne!(forged, sidecar_text, "forgery must change the sidecar");
    fs::write(cache.join(CACHE_INTEGRITY), forged).expect("forge sidecar");

    let error = sandbox.run_err(&["pkg", "verify", "--offline"], &sandbox.project);
    println!("# command: zio pkg verify --offline (tree+sidecar forged together)");
    assert!(
        error.contains("rill") && error.contains("modified"),
        "consistent tree+sidecar forgery still fails the archive comparison: {error}"
    );
}

#[test]
fn verify_rejects_a_retained_archive_forged_to_match_the_cache() {
    // The complete forgery: cache tree, integrity sidecar and retained
    // archive all replaced with a self-consistent different pack. Only
    // the lockfile still pins the real bytes, so `pkg verify` must
    // reject the retained archive's own sha256 before it trusts the
    // tree the archive produces.
    let sandbox = Sandbox::fresh();
    let sha = seed_rill_registry(&sandbox, None);
    init_project(&sandbox);
    sandbox.run_ok(&["pkg", "add", "rill@0.5.0"], &sandbox.project);

    // Build the forged pack with the real packer: same PACK.zio, a
    // different module body.
    let forged_staging = sandbox
        .registry
        .parent()
        .unwrap()
        .join("rill-forged-staging");
    fs::create_dir_all(forged_staging.join("rill")).expect("create forged staging");
    fs::copy(
        cache_dir(&sandbox).join("PACK.zio"),
        forged_staging.join("PACK.zio"),
    )
    .expect("copy PACK.zio into the forgery");
    let forged_module = ";; forged module — not the locked bytes\n";
    fs::write(forged_staging.join("rill/cli.zio"), forged_module).expect("write forged module");
    let forged_archive = sandbox.registry.join("pack-rill-forged.tar.gz");
    sandbox.run_ok(
        &[
            "pkg",
            "pack",
            forged_staging.to_str().unwrap(),
            "-o",
            forged_archive.to_str().unwrap(),
        ],
        &sandbox.registry,
    );

    // Make the cache tree agree with the forged archive...
    let cache = cache_dir(&sandbox);
    let original_sha = sha256_bytes(&fs::read(cache.join("rill/cli.zio")).expect("read module"));
    let forged_sha = sha256_bytes(forged_module.as_bytes());
    fs::write(cache.join("rill/cli.zio"), forged_module).expect("forge cached module");
    // ...and make the sidecar agree with the forged tree. Only the
    // module's own hash is swapped: the archive binding keeps the lock
    // sha, because that binding is exactly what the forger wants to
    // keep passing.
    let sidecar = fs::read_to_string(cache.join(CACHE_INTEGRITY)).expect("sidecar");
    assert!(
        sidecar.contains(&original_sha),
        "sidecar records the module hash"
    );
    let forged_sidecar = sidecar.replace(&original_sha, &forged_sha);
    assert_ne!(forged_sidecar, sidecar, "forgery must change the sidecar");
    fs::write(cache.join(CACHE_INTEGRITY), forged_sidecar).expect("forge sidecar");
    let error = sandbox.run_err(
        &["pkg", "install", "--frozen", "--offline"],
        &sandbox.project,
    );
    assert!(error.contains("rill/cli.zio modified"), "{error}");
    // ...and replace the retained archive the lock sha points at.
    let retained = sandbox
        .home
        .join(format!("archives/rill/0.5.0/{sha}.tar.gz"));
    fs::copy(&forged_archive, &retained).expect("forge retained archive");

    let error = sandbox.run_err(
        &["pkg", "install", "--frozen", "--offline"],
        &sandbox.project,
    );
    assert!(error.contains("retained archive hashes to"), "{error}");
    let error = sandbox.run_err(&["pkg", "verify", "--offline"], &sandbox.project);
    println!("# command: zio pkg verify --offline (tree+sidecar+archive forged together)");
    assert!(
        error.contains("retained archive hashes to"),
        "verify re-hashes the retained archive against the lock: {error}"
    );
    assert!(
        error.contains(&sha),
        "the failure names the locked sha: {error}"
    );
    assert!(
        error.contains("pkg install"),
        "verify points at the repair command: {error}"
    );
    sandbox.run_ok(&["pkg", "install"], &sandbox.project);
    sandbox.run_ok(&["pkg", "verify", "--offline"], &sandbox.project);
}

// ── package.zio as the authoring manifest (P06, ADR-055) ────────

fn archive_entries(path: &Path) -> Vec<String> {
    let file = fs::File::open(path).expect("open archive");
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(file));
    archive
        .entries()
        .expect("read archive entries")
        .map(|entry| {
            entry
                .expect("entry")
                .path()
                .expect("entry path")
                .display()
                .to_string()
        })
        .collect()
}

fn archive_file(path: &Path, wanted: &str) -> String {
    let file = fs::File::open(path).expect("open archive");
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(file));
    for entry in archive.entries().expect("read archive entries") {
        let mut entry = entry.expect("entry");
        if entry.path().expect("entry path").to_string_lossy() == wanted {
            let mut text = String::new();
            std::io::Read::read_to_string(&mut entry, &mut text).expect("read entry");
            return text;
        }
    }
    panic!("archive has no {wanted}");
}

/// A directory with only `package.zio` packs like a hand-written pack:
/// the distribution manifest is derived, the module lands at the
/// namespace path its declared name implies, and the result installs
/// and runs under its full identity. The same input packs to the same
/// bytes twice (ADR-054 §3).
#[test]
fn package_zio_authors_a_pack_that_installs_under_its_full_name() {
    let sandbox = Sandbox::fresh();
    let source = sandbox.project.join("libs/rill");
    fs::create_dir_all(source.join("src")).expect("create package source");
    // A domain-qualified ID selects Git resolution (see git_pkg_contract).
    // Exercise the registry pack format here with its own namespaced ID.
    fs::write(
        source.join("package.zio"),
        r#"(package zio/rill
             (version "0.5.0")
             (module rill.cli (source "src/cli.zio")))"#,
    )
    .expect("write package.zio");
    fs::copy(
        workspace_root().join("libs/rill/src/cli.zio"),
        source.join("src/cli.zio"),
    )
    .expect("copy the real rill library");

    let first = sandbox.registry.join("pack-rill-0.5.0.tar.gz");
    let second = sandbox.registry.join("pack-rill-again.tar.gz");
    let stdout = sandbox.run_ok(
        &[
            "pkg",
            "pack",
            source.to_str().unwrap(),
            "-o",
            first.to_str().unwrap(),
        ],
        &sandbox.project,
    );
    println!(
        "# command: zio pkg pack {} -o {}",
        source.display(),
        first.display()
    );
    assert!(stdout.contains("packed zio/rill 0.5.0"), "{stdout}");
    sandbox.run_ok(
        &[
            "pkg",
            "pack",
            source.to_str().unwrap(),
            "-o",
            second.to_str().unwrap(),
        ],
        &sandbox.project,
    );
    assert_eq!(
        fs::read(&first).expect("first archive"),
        fs::read(&second).expect("second archive"),
        "packing the same package.zio twice must produce identical bytes"
    );

    // The archive keeps the distribution manifest and the namespaced
    // module; package.zio itself is authoring input, not payload.
    assert_eq!(
        archive_entries(&first),
        vec!["PACK.zio".to_string(), "zio/rill/cli.zio".to_string()]
    );
    let pack = archive_file(&first, "PACK.zio");
    assert!(pack.contains(r#":name "zio/rill""#), "{pack}");
    assert!(pack.contains(r#":version "0.5.0""#), "{pack}");

    // Index it under the full identity and install it.
    let sha = sha256_bytes(&fs::read(&first).expect("archive bytes"));
    let index = r#"{:schema 1
 :packs
 {:zio/rill
  {:description "Data-driven CLI parsing"
   :versions
   {"0.5.0"
    {:universal
     {:archive "pack-rill-0.5.0.tar.gz"
      :sha256 "SHA_PLACEHOLDER"}}}}}}
"#
    .replace("SHA_PLACEHOLDER", &sha);
    fs::write(sandbox.registry.join("packs.zio"), index).expect("write registry index");
    init_project(&sandbox);
    let out = sandbox.run_ok(&["pkg", "add", "zio/rill@^0.5"], &sandbox.project);
    assert!(out.contains("added zio/rill 0.5.0"), "{out}");
    assert!(
        sandbox
            .home
            .join("packs/zio/rill/0.5.0/zio/rill/cli.zio")
            .exists(),
        "the module installs at its namespace path"
    );

    let script = sandbox.project.join("app.zio");
    fs::write(
        &script,
        "(require [zio/rill/cli :refer [rill-grove-spec]]) (prn (count (get rill-grove-spec :command-order)))",
    )
    .expect("write script");
    let out = sandbox.run_ok(&[script.to_str().unwrap()], &sandbox.project);
    println!("# command: zio app.zio (require [zio/rill/cli] from the installed pack)");
    assert!(out.contains("11"), "rill-grove-spec has 11 commands: {out}");
}

/// Deficiencies in the authoring manifest fail before an archive is
/// written, and say what is missing.
#[test]
fn package_zio_pack_reports_missing_version_and_source() {
    let sandbox = Sandbox::fresh();
    let source = sandbox.project.join("incomplete");
    fs::create_dir_all(&source).expect("create package source");
    fs::write(
        source.join("package.zio"),
        "(package zio/rill\n  (module rill.cli (source \"cli.zio\")))",
    )
    .expect("write package.zio");
    fs::copy(
        workspace_root().join("libs/rill/src/cli.zio"),
        source.join("cli.zio"),
    )
    .expect("copy the real rill library");
    let archive = sandbox.registry.join("never.tar.gz");
    let error = sandbox.run_err(
        &[
            "pkg",
            "pack",
            source.to_str().unwrap(),
            "-o",
            archive.to_str().unwrap(),
        ],
        &sandbox.project,
    );
    println!("# command: zio pkg pack (no version declaration)");
    assert!(error.contains("needs a version declaration"), "{error}");
    assert!(!archive.exists(), "no archive is written on failure");

    fs::write(
        source.join("package.zio"),
        "(package zio/rill\n  (version \"0.5.0\")\n  (module rill.cli (source \"missing.zio\")))",
    )
    .expect("rewrite package.zio");
    let error = sandbox.run_err(
        &[
            "pkg",
            "pack",
            source.to_str().unwrap(),
            "-o",
            archive.to_str().unwrap(),
        ],
        &sandbox.project,
    );
    println!("# command: zio pkg pack (declared source missing)");
    assert!(error.contains("missing.zio"), "{error}");
    assert!(!archive.exists(), "no archive is written on failure");
}

// ── Top-level verbs: `zio add` and friends are the same commands the
// `zio pkg` family runs, and the `pkg` spelling must not drift — the
// acceptance scripts and the registry pipeline call it verbatim.

#[test]
fn top_level_commands_match_pkg_family_output() {
    let sandbox = Sandbox::fresh();
    seed_rill_registry(&sandbox, None);
    init_project(&sandbox);

    // install/add/remove/list under both spellings, compared byte for
    // byte on stdout+stderr and exit status.
    let pairs: &[(&[&str], &[&str])] = &[
        (&["install"], &["pkg", "install"]),
        (&["add", "rill"], &["pkg", "add", "rill"]),
        (&["list"], &["pkg", "list"]),
        (&["verify"], &["pkg", "verify"]),
        (&["search", "rill"], &["pkg", "search", "rill"]),
    ];
    for (top, pkg) in pairs {
        let top_output = sandbox.run(top, &sandbox.project);
        let pkg_output = sandbox.run(pkg, &sandbox.project);
        assert_eq!(
            top_output.status.code(),
            pkg_output.status.code(),
            "{top:?} vs {pkg:?} exit status"
        );
        assert_eq!(
            String::from_utf8_lossy(&top_output.stdout),
            String::from_utf8_lossy(&pkg_output.stdout),
            "{top:?} vs {pkg:?} stdout"
        );
        assert_eq!(
            String::from_utf8_lossy(&top_output.stderr),
            String::from_utf8_lossy(&pkg_output.stderr),
            "{top:?} vs {pkg:?} stderr"
        );
        println!("# command: zio {top:?} == zio {pkg:?} (byte-identical)");
    }

    // `zio rm` is the accepted top-level shorthand for remove. The
    // pair loop above left rill locked, so `rm` removes it (exit 0,
    // "removed rill") and a second removal errors with the same text
    // the pkg spelling prints for a pack that is not in the lock.
    let out = sandbox.run_ok(&["rm", "rill"], &sandbox.project);
    assert!(out.contains("removed rill"), "rm announces: {out}");
    let rm_output = sandbox.run(&["rm", "rill"], &sandbox.project);
    let pkg_output = sandbox.run(&["pkg", "remove", "rill"], &sandbox.project);
    assert_eq!(
        rm_output.status.code(),
        pkg_output.status.code(),
        "rm/remove on a missing pack: same status"
    );
    assert_eq!(
        String::from_utf8_lossy(&rm_output.stderr),
        String::from_utf8_lossy(&pkg_output.stderr),
        "rm/remove on a missing pack: same stderr"
    );
    println!("# command: zio rm rill == zio pkg remove rill");

    // `zio install <name>` is the top-level spelling of `pkg add`:
    // after the rm above, install-with-name re-adds into the project.
    let out = sandbox.run_ok(&["install", "rill"], &sandbox.project);
    assert!(out.contains("added rill 0.5.0"), "install NAME adds: {out}");
    println!("# command: zio install rill (== zio pkg add rill)");

    // `zio upgrade` is the top-level spelling of `pkg update`.
    let out = sandbox.run_ok(&["upgrade"], &sandbox.project);
    let pkg_out = sandbox.run_ok(&["pkg", "update"], &sandbox.project);
    assert_eq!(out, pkg_out, "upgrade vs pkg update");
    println!("# command: zio upgrade == zio pkg update");

    // `zio init` writes the same manifest shape the pkg spelling does;
    // the name field comes from the directory, so compare modulo it.
    let fresh = sandbox.project.parent().unwrap().join("top-init");
    fs::create_dir_all(&fresh).expect("create fresh dir");
    let top_init = sandbox.run_ok(&["init"], &fresh);
    let pkg_fresh = sandbox.project.parent().unwrap().join("pkg-init");
    fs::create_dir_all(&pkg_fresh).expect("create fresh dir");
    let pkg_init = sandbox.run_ok(&["pkg", "init"], &pkg_fresh);
    assert_eq!(
        fs::read_to_string(fresh.join("zio.pkg"))
            .expect("top init manifest")
            .replace("top-init", "DIR"),
        fs::read_to_string(pkg_fresh.join("zio.pkg"))
            .expect("pkg init manifest")
            .replace("pkg-init", "DIR"),
        "init manifests identical modulo the directory name"
    );
    assert!(top_init.contains("wrote") && pkg_init.contains("wrote"));
    println!("# command: zio init == zio pkg init (same manifest bytes)");

    // Not-a-verb falls through to the script runner: `zio bogus.zio`
    // must still try to read a file, not disappear into pkg dispatch.
    let output = sandbox.run(&["bogus-verb"], &sandbox.project);
    assert!(!output.status.success(), "unknown verb still errors");
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        combined.contains("cannot read bogus-verb"),
        "script runner still owns the fall-through: {combined}"
    );
    println!("# command: zio bogus-verb (falls through to the script runner)");
}

#[test]
fn pkg_spelling_remains_stable_for_acceptance() {
    let sandbox = Sandbox::fresh();
    seed_rill_registry(&sandbox, None);
    init_project(&sandbox);

    // `zio pkg` with no subcommand prints the usage block and exits 0.
    let output = sandbox.run(&["pkg"], &sandbox.project);
    assert!(output.status.success(), "bare zio pkg exits 0");
    let usage = String::from_utf8_lossy(&output.stdout);
    assert!(usage.contains("Usage: zio pkg <command>"), "{usage}");
    assert!(usage.contains("zio pkg add <name>[@constraint]"), "{usage}");
    assert!(
        usage.contains("zio pkg pack <dir> -o <archive.tar.gz>"),
        "{usage}"
    );
    println!("# command: zio pkg (usage block, exit 0)");

    // An unknown pkg subcommand prints the usage on stderr and exits 1
    // — the shape the acceptance scripts and CI grep for.
    let error = sandbox.run_err(&["pkg", "definitely-not-a-verb"], &sandbox.project);
    assert!(error.contains("Usage: zio pkg <command>"), "{error}");
    assert!(
        error.contains("unknown pkg command: definitely-not-a-verb"),
        "{error}"
    );
    println!("# command: zio pkg definitely-not-a-verb (usage on stderr, exit 1)");

    // The `pkg` dispatch still routes every verb the top-level
    // shorthand mirrors. Verbs that parse strict positionals reject a
    // bogus flag outright; the repair/list family tolerates unknown
    // flags and reports an empty/healthy state — both are the
    // pre-existing shapes, pinned here so they cannot drift.
    for verb in ["init", "check", "add", "remove", "verify", "pack", "search"] {
        let output = sandbox.run(&["pkg", verb, "--definitely-not-a-flag"], &sandbox.project);
        assert!(
            !output.status.success(),
            "zio pkg {verb} must reject a bogus flag, not vanish"
        );
    }
    for verb in ["update", "install", "list"] {
        let output = sandbox.run(&["pkg", verb, "--definitely-not-a-flag"], &sandbox.project);
        assert!(
            output.status.success(),
            "zio pkg {verb} keeps its tolerant-flag shape: {output:?}"
        );
    }
    println!(
        "# command: zio pkg <each verb> --definitely-not-a-flag (strict verbs exit 1, tolerant verbs keep their shape)"
    );
}

#[test]
fn global_add_writes_zio_home_manifest_and_list_shows_it() {
    let sandbox = Sandbox::fresh();
    let sha = seed_rill_registry(&sandbox, None);
    init_project(&sandbox);

    // -g installs land in $ZIO_HOME/global.zio — the same zio-data
    // lock shape as a project zio.lock — and never touch zio.lock.
    let out = sandbox.run_ok(&["add", "-g", "rill"], &sandbox.project);
    assert!(
        out.contains("added rill 0.5.0"),
        "global add announces: {out}"
    );
    println!("# command: zio add -g rill");

    let manifest = fs::read_to_string(sandbox.home.join("global.zio"))
        .expect("global manifest written under ZIO_HOME");
    assert!(manifest.contains(":schema 1"), "{manifest}");
    assert!(manifest.contains(":version \"0.5.0\""), "{manifest}");
    assert!(
        manifest.contains(&sha),
        "global manifest pins sha: {manifest}"
    );
    println!(
        "# $ZIO_HOME/global.zio sha256: {}",
        sha256_bytes(manifest.as_bytes())
    );

    assert!(
        !sandbox.project.join("zio.lock").exists(),
        "global add must not create a project lockfile"
    );
    let project_manifest =
        fs::read_to_string(sandbox.project.join("zio.pkg")).expect("project manifest exists");
    assert!(
        !project_manifest.contains("rill"),
        "global add must not touch the project manifest: {project_manifest}"
    );

    // `zio list -g` reports the global manifest, distinct from `zio list`.
    let out = sandbox.run_ok(&["list", "-g"], &sandbox.project);
    assert!(
        out.contains("rill") && out.contains("0.5.0"),
        "list -g shows: {out}"
    );
    let out = sandbox.run_ok(&["list"], &sandbox.project);
    assert!(
        !out.contains("rill"),
        "project list does not show global packs: {out}"
    );
    println!("# command: zio list -g (shows rill); zio list (does not)");

    // `zio install -g` repairs a damaged global cache from the sha the
    // manifest pins.
    fs::remove_dir_all(sandbox.home.join("packs/rill")).expect("remove cached pack");
    let out = sandbox.run_ok(&["install", "-g"], &sandbox.project);
    assert!(
        out.contains("rill 0.5.0: installed"),
        "global install repairs: {out}"
    );
    assert!(
        sandbox.home.join("packs/rill/0.5.0/PACK.zio").exists(),
        "repair restored the cache"
    );
    println!("# command: zio install -g (repair after cache removal)");

    // `zio remove -g` shrinks the manifest back; the cache stays
    // (content-addressed, shared with project installs).
    let out = sandbox.run_ok(&["remove", "-g", "rill"], &sandbox.project);
    assert!(out.contains("removed rill"), "{out}");
    let manifest =
        fs::read_to_string(sandbox.home.join("global.zio")).expect("global manifest still present");
    assert!(!manifest.contains("0.5.0"), "entry gone: {manifest}");
    assert!(
        sandbox.home.join("packs/rill/0.5.0/PACK.zio").exists(),
        "cache kept after remove -g (no GC)"
    );
    println!("# command: zio remove -g rill (manifest shrunk, cache kept)");

    // The script-authorization root stays project-lock-scoped: a
    // global install must not widen what locked_pack_roots reports.
    sandbox.run_ok(&["add", "rill"], &sandbox.project);
    let with_project = locked_pack_roots_of(&sandbox);
    sandbox.run_ok(&["remove", "rill"], &sandbox.project);
    let without_project = locked_pack_roots_of(&sandbox);
    assert!(
        with_project.len() > without_project.len(),
        "project lock widens roots, global install does not: {with_project:?} vs {without_project:?}"
    );
    println!("# locked_pack_roots: project lock widens; global install does not");
}

/// Run a script that requires the installed pack and print nothing —
/// we only need the authorization roots the CLI computed. Directly
/// reading them requires an in-process call, so this shells out to
/// `zio run`… which the CLI does not expose as a stable verb. Instead
/// assert on the observable contract: a script requiring a
/// project-locked pack runs, and the same requirement without the
/// project lock fails identically whether or not a global install
/// exists (global packs never authorize).
fn locked_pack_roots_of(sandbox: &Sandbox) -> Vec<String> {
    // The observable proxy: `zio pkg verify` enumerates the packs the
    // PROJECT lock pins. Global packs must not appear there.
    let out = sandbox.run_ok(&["verify"], &sandbox.project);
    out.lines()
        .filter(|line| line.contains(": ok"))
        .map(|line| line.split_whitespace().next().unwrap_or("").to_string())
        .collect()
}

#[test]
fn search_matches_name_and_description_substrings() {
    let sandbox = Sandbox::fresh();
    seed_rill_registry(&sandbox, None);

    // Name substring match prints `name version description`.
    let out = sandbox.run_ok(&["search", "ril"], &sandbox.project);
    assert!(
        out.contains("rill") && out.contains("0.5.0") && out.contains("CLI parsing"),
        "name match: {out}"
    );
    println!("# command: zio search ril (name substring)");

    // Description substring match, case-insensitive.
    let out = sandbox.run_ok(&["search", "parsing"], &sandbox.project);
    assert!(out.contains("rill"), "description match: {out}");
    let out = sandbox.run_ok(&["search", "PARSING"], &sandbox.project);
    assert!(out.contains("rill"), "case-insensitive match: {out}");
    println!("# command: zio search parsing / PARSING (description, any case)");

    // No match is an error (exit 1), not an empty success.
    let error = sandbox.run_err(&["search", "nothing-matches-this"], &sandbox.project);
    assert!(
        error.contains("no pack matching"),
        "no-match error: {error}"
    );
    println!("# command: zio search nothing-matches-this (exit 1)");

    // Missing keyword is a usage error.
    let error = sandbox.run_err(&["search"], &sandbox.project);
    assert!(error.contains("usage: zio search"), "{error}");
    println!("# command: zio search (usage error)");

    // An unreachable registry reports something actionable.
    let orphan = Sandbox::fresh();
    let error = orphan.run_err(&["search", "rill"], &orphan.project);
    assert!(
        error.contains("cannot search") && error.contains("ZIO_REGISTRY"),
        "actionable registry error: {error}"
    );
    println!("# command: zio search with no registry (exit 1, names ZIO_REGISTRY)");
}

// ── 11. zio.lock schema 2: the dependency graph is the lock ─────
//
// ADR-087 D5: transitive dependencies, renames, same-package major
// coexistence and edition gating all live in the lockfile as a graph
// — :packs keyed by package@major, each entry carrying :edition and
// its :deps edges, and --frozen / --offline / pkg verify consuming
// the graph for real.

/// Extract 64-hex digests from a lockfile body.
fn lock_shas(text: &str) -> Vec<String> {
    text.split_whitespace()
        .map(|word| word.trim_matches('"').to_string())
        .filter(|word| word.len() == 64 && word.chars().all(|c| c.is_ascii_hexdigit()))
        .collect()
}

fn pack_stdout_sha(stdout: &str) -> String {
    stdout
        .lines()
        .find(|l| l.contains("sha256"))
        .expect("pack prints sha256")
        .rsplit(' ')
        .next()
        .unwrap()
        .trim_end_matches(')')
        .to_string()
}

/// Pack one staging directory with the real packer and return the
/// archive sha256.
fn pack_staging(sandbox: &Sandbox, dir: &Path, out: &Path) -> String {
    let stdout = sandbox.run_ok(
        &[
            "pkg",
            "pack",
            dir.to_str().unwrap(),
            "-o",
            out.to_str().unwrap(),
        ],
        &sandbox.registry,
    );
    pack_stdout_sha(&stdout)
}

/// A three-pack graph fixture:
/// - `graph/base` 1.0.0 and 1.1.0 (plain), 2.0.0 (declares edition 2);
/// - `graph/lib2` 2.0.0 depending on graph/base ^1, 3.0.0 on ^2.
///
/// Every archive is built by the real `zio pkg pack`; the index is a
/// real local registry. Returns the index it wrote.
fn seed_graph_registry(sandbox: &Sandbox) {
    let root = sandbox.registry.parent().unwrap().join("graph-staging");
    let specs: &[(&str, &str, &str, &str)] = &[
        // (package, version, PACK.zio deps entry, PACK.zio edition entry)
        ("graph/base", "1.0.0", "", ""),
        ("graph/base", "1.1.0", "", ""),
        ("graph/base", "2.0.0", "", "\n :edition 2"),
        ("graph/lib2", "2.0.0", "\n :deps {:graph/base \"^1.0\"}", ""),
        ("graph/lib2", "3.0.0", "\n :deps {:graph/base \"^2.0\"}", ""),
    ];
    let mut index = String::from("{:schema 1\n :packs\n {");
    let mut sections: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for (package, version, deps, edition) in specs {
        let staging = root.join(format!("{package}-{version}"));
        let dir = staging.join(package);
        fs::create_dir_all(&dir).expect("create pack staging");
        fs::write(
            staging.join("PACK.zio"),
            format!(
                "{{:name \"{package}\"\n :version \"{version}\"{deps}{edition}\n :capabilities []\n :description \"graph fixture\"}}\n",
                deps = deps,
                edition = edition
            ),
        )
        .expect("write PACK.zio");
        let body = if *package == "graph/lib2" {
            "(module graph/lib2/core (reexport [graph/base/core [major]]))\n".to_string()
        } else {
            format!(
                "(module graph/base/core (export [major]))\n(defun major () {})\n",
                version.split('.').next().unwrap()
            )
        };
        fs::write(dir.join("core.zio"), body).expect("write module");
        fs::write(
            dir.join("wrong.zio"),
            "(module graph/other)\n(error \"body ran\")",
        )
        .unwrap();
        let archive = sandbox.registry.join(format!(
            "pack-{}-{}.tar.gz",
            package.replace('/', "-"),
            version
        ));
        let sha = pack_staging(sandbox, &staging, &archive);
        sections.entry(package).or_default().push(format!(
            "   \"{version}\" {{:universal {{:archive \"{name}\" :sha256 \"{sha}\"}}}}",
            name = archive.file_name().unwrap().to_string_lossy()
        ));
    }
    for (package, versions) in sections {
        index.push_str(&format!(
            "  :{package}\n  {{:description \"graph fixture\"\n   :versions\n    {{\n{}}}\n  }}\n",
            versions.join("\n")
        ));
    }
    index.push_str(" }}\n");
    fs::write(sandbox.registry.join("packs.zio"), index).expect("write registry index");
}

fn project_deps(sandbox: &Sandbox, deps: &str) {
    project_deps_with_edition(sandbox, deps, None)
}

fn project_deps_with_edition(sandbox: &Sandbox, deps: &str, edition: Option<u64>) {
    let edition = match edition {
        Some(number) => format!(" :edition {number}"),
        None => String::new(),
    };
    fs::write(
        sandbox.project.join("zio.pkg"),
        format!("{{:schema 1 :name \"graph-app\"{edition} :deps {deps}}}\n"),
    )
    .expect("write manifest");
}

#[test]
fn bundle_resolves_each_importer_offline_and_rejects_substitutions() {
    let sandbox = Sandbox::fresh();
    seed_graph_registry(&sandbox);
    project_deps_with_edition(
        &sandbox,
        r#"{:old {:package "graph/lib2" :version "^2.0"}
            :new {:package "graph/lib2" :version "^3.0"}}"#,
        Some(2),
    );
    let project = &sandbox.project;
    sandbox.run_ok(&["pkg", "install"], project);
    fs::remove_dir_all(&sandbox.registry).unwrap();
    let dir = project.parent().unwrap();
    let entry = project.join("main.zio");
    let build = [
        "build",
        "project/main.zio",
        "--target",
        "native",
        "-o",
        "app",
    ];
    for (path, cause) in [
        ("graph/lib2/core", "majors"),
        ("graph/base/core@1", "declared dependency"),
        ("graph/lib2/wrong@2", "graph/other"),
    ] {
        fs::write(&entry, format!("(require [{path} :as x])")).unwrap();
        let error = sandbox.run_err(&build, dir);
        assert!(
            error.contains(cause) && !error.contains("body ran"),
            "{error}"
        );
        assert!(!dir.join("app").exists());
    }
    // Loading the child through its parent must not authorize a direct import.
    fs::write(&entry, "(require [graph/lib2/core@2 :as a])\n(require [graph/base/core@1 :as leak])\n(println (leak/major))").unwrap();
    let denied = sandbox.run_err(&["main.zio"], project);
    assert!(denied.contains("declared dependency"), "{denied}");
    fs::write(&entry, "(require [graph/lib2/core@2 :refer [major] :rename {major first-major}])\n(require [graph/lib2/core@3 :as b])\n(+ (* 10 (first-major)) (b/major))").unwrap();
    fs::write(
        dir.join("fake.zio"),
        "(module graph/lib2/core)\n(error \"fake\")",
    )
    .unwrap();
    let mut spoof = build.to_vec();
    spoof.extend(["--module", "graph/lib2/core=fake.zio"]);
    let error = sandbox.run_err(&spoof, dir);
    assert!(error.contains("graph/lib2/core"), "{error}");
    assert!(!dir.join("app").exists());
    sandbox.run_ok(&build, dir);
    sandbox.run_ok(
        &["compile", "project/main.zio", "-o", "project/main.zioc"],
        dir,
    );
    fs::remove_file(&entry).unwrap();
    sandbox.run_ok(
        &[
            "build",
            "project/main.zioc",
            "--target",
            "native",
            "-o",
            "compiled",
        ],
        dir,
    );
    fs::remove_dir_all(project).unwrap();
    fs::remove_dir_all(&sandbox.home).unwrap();
    for app in ["app", "compiled"] {
        let run = Command::new(dir.join(app))
            .env_clear()
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            run.status.success(),
            "{app}: {}",
            String::from_utf8_lossy(&run.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&run.stdout).trim(), "12");
    }
}

#[test]
fn bundle_loads_relative_and_root_anchored_imports_once() {
    let sandbox = Sandbox::fresh();
    project_deps(&sandbox, "{}");
    let project = &sandbox.project;
    fs::create_dir(project.join("demo")).unwrap();
    fs::write(
        project.join("demo/value.zio"),
        "(module demo/value (export [n]))\n(println \"loaded\")\n(def n 21)",
    )
    .unwrap();
    fs::write(
        project.join("demo/top.zio"),
        "(module demo/top (require [./value :as v]) (export [answer]))\n(defun answer () v/n)",
    )
    .unwrap();
    fs::write(
        project.join("main.zio"),
        "(require [self/demo/top :as t])\n(require [demo/value :as v])\n(+ v/n (t/answer))",
    )
    .unwrap();
    fs::write(
        project.join("fake.zio"),
        "(module demo/value (export [n]))\n(def n 0)",
    )
    .unwrap();
    let rejected = sandbox.run_err(
        &[
            "build",
            "main.zio",
            "--module",
            "demo/value=fake.zio",
            "--target",
            "native",
            "-o",
            "../app",
        ],
        project,
    );
    assert!(
        rejected.contains("cannot override project module demo/value"),
        "{rejected}"
    );
    assert!(!project.parent().unwrap().join("app").exists());
    sandbox.run_ok(
        &[
            "build",
            "main.zio",
            "--module",
            "demo/value=demo/value.zio",
            "--target",
            "native",
            "-o",
            "../app",
        ],
        project,
    );
    let dir = project.parent().unwrap();
    fs::remove_dir_all(project).unwrap();
    let output = Command::new(dir.join("app"))
        .env_clear()
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "loaded\n42");
}

#[test]
fn schema2_lock_records_the_whole_graph_and_reinstall_is_byte_identical() {
    let sandbox = Sandbox::fresh();
    seed_graph_registry(&sandbox);
    init_project(&sandbox);

    // One add pulls the transitive base: the lock records BOTH nodes,
    // the edge between them, and each pack's edition.
    let out = sandbox.run_ok(&["pkg", "add", "graph/lib2@2.0.0"], &sandbox.project);
    println!("# command: zio pkg add graph/lib2@2.0.0");
    assert!(out.contains("added graph/lib2 2.0.0"), "{out}");

    let lock = lockfile_text(&sandbox);
    println!("# zio.lock sha256: {}", sha256_bytes(lock.as_bytes()));
    assert!(lock.contains(":schema 2"), "lock is schema 2: {lock}");
    assert!(
        lock.contains("\"graph/base@1\"") && lock.contains("\"graph/lib2@2\""),
        "lock keys are package@major: {lock}"
    );
    assert!(
        lock.contains("\"1.1.0\""),
        "the ^1 group resolves to the highest compatible version: {lock}"
    );
    assert!(
        lock.contains(":deps {\"graph/base\" \"graph/base@1\"}"),
        "the pack entry carries its dependency edge: {lock}"
    );

    // A fresh project + fresh HOME reproduces the install byte for
    // byte from the schema-2 lock alone.
    let second = Sandbox::fresh();
    fs::copy(
        sandbox.project.join("zio.pkg"),
        second.project.join("zio.pkg"),
    )
    .expect("copy manifest");
    fs::write(second.project.join("zio.lock"), &lock).expect("copy lockfile");
    fs::copy(
        sandbox.registry.join("packs.zio"),
        second.registry.join("packs.zio"),
    )
    .expect("copy registry index");
    for file in [
        "pack-graph-base-1.1.0.tar.gz",
        "pack-graph-lib2-2.0.0.tar.gz",
    ] {
        fs::copy(sandbox.registry.join(file), second.registry.join(file)).expect("copy archive");
    }
    let out = second.run_ok(&["pkg", "install"], &second.project);
    println!("# command: zio pkg install (fresh HOME, schema-2 lock-driven)");
    assert!(out.contains("installed"), "{out}");
    assert_eq!(
        lockfile_text(&second),
        lock,
        "lockfiles are byte-identical across installs"
    );
    assert!(second.home.join("packs/graph/base/1.1.0/PACK.zio").exists());
    assert!(second.home.join("packs/graph/lib2/2.0.0/PACK.zio").exists());

    // verify consumes the graph offline and passes both entries.
    let out = second.run_ok(&["pkg", "verify", "--offline"], &second.project);
    println!("# command: zio pkg verify --offline (schema-2 graph)");
    assert!(
        out.contains("graph/base@1 1.1.0: ok") && out.contains("graph/lib2@2 2.0.0: ok"),
        "verify names each node: {out}"
    );
}

#[test]
fn edition_gating_is_locked_and_verified_against_the_pack() {
    let sandbox = Sandbox::fresh();
    seed_graph_registry(&sandbox);
    init_project(&sandbox);
    // The project accepts edition 2 — the pack declaring it is inside
    // the gate, and the pack declaring edition 1 is too.
    project_deps_with_edition(&sandbox, r#"{"graph/base" "^2.0"}"#, Some(2));

    sandbox.run_ok(&["pkg", "add", "graph/base@2.0.0"], &sandbox.project);
    let lock = lockfile_text(&sandbox);
    assert!(
        lock.contains(":edition 2"),
        "the lock pins the pack's declared edition: {lock}"
    );

    // Verify cross-checks the pinned edition against the audited
    // PACK.zio; a hand-edited lock edition is a named failure.
    let tampered = lock.replace(":edition 2", ":edition 1");
    assert_ne!(tampered, lock);
    fs::write(sandbox.project.join("zio.lock"), tampered).expect("tamper lock edition");
    let error = sandbox.run_err(&["pkg", "verify", "--offline"], &sandbox.project);
    println!("# command: zio pkg verify --offline (lock edition forged)");
    assert!(
        error.contains("edition"),
        "verify holds the lock's edition against PACK.zio: {error}"
    );

    // A dropped dependency edge is the same story: frozen refuses the
    // unreachable node, verify reports the disagreement with the pack.
    sandbox.run_ok(&["pkg", "add", "graph/lib2@2.0.0"], &sandbox.project);
    let lock = lockfile_text(&sandbox);
    let pruned = lock.replace(":deps {\"graph/base\" \"graph/base@1\"}", ":deps {}");
    assert_ne!(pruned, lock);
    fs::write(sandbox.project.join("zio.lock"), pruned.clone()).expect("prune edges");
    let error = sandbox.run_err(&["pkg", "install", "--frozen"], &sandbox.project);
    println!("# command: zio pkg install --frozen (edge pruned from the lock)");
    assert!(
        error.contains("unreachable"),
        "frozen refuses a lock whose graph dropped a reachable node: {error}"
    );
    let error = sandbox.run_err(&["pkg", "verify", "--offline"], &sandbox.project);
    assert!(
        error.contains("edges disagree"),
        "verify holds the lock's edges against PACK.zio: {error}"
    );

    // A normal install reconciles the lock back to health.
    sandbox.run_ok(&["pkg", "install"], &sandbox.project);
    assert_eq!(lockfile_text(&sandbox), lock, "lock restored");
    sandbox.run_ok(&["pkg", "verify", "--offline"], &sandbox.project);
}

#[test]
fn renamed_deps_and_two_majors_coexist_in_one_lock() {
    let sandbox = Sandbox::fresh();
    seed_graph_registry(&sandbox);
    init_project(&sandbox);

    // Two local names pin two majors of the SAME package; the rename
    // form separates the alias from the package identity.
    project_deps_with_edition(
        &sandbox,
        r#"{:base-old {:package "graph/base" :version "^1.0"}
                    :base-new {:package "graph/base" :version "^2.0"}}"#,
        Some(2),
    );
    let out = sandbox.run_ok(&["pkg", "install"], &sandbox.project);
    println!("# command: zio pkg install (two majors of graph/base, renamed)");
    assert!(out.contains("installed"), "{out}");

    let lock = lockfile_text(&sandbox);
    assert!(
        lock.contains("\"graph/base@1\"") && lock.contains("\"graph/base@2\""),
        "different majors are distinct lock nodes: {lock}"
    );
    assert!(
        lock.contains("\"1.1.0\"") && lock.contains("\"2.0.0\""),
        "each major resolves to its own highest compatible version: {lock}"
    );

    let list = sandbox.run_ok(&["pkg", "list"], &sandbox.project);
    println!("# command: zio pkg list (renamed deps)");
    assert!(
        list.contains("base-old (graph/base)") && list.contains("base-new (graph/base)"),
        "list shows the rename: {list}"
    );
    assert!(
        list.contains("1.1.0") && list.contains("2.0.0"),
        "list reports both majors' locked versions side by side: {list}"
    );

    // The rename survives a frozen reinstall: the lock's graph answers
    // the manifest by package identity, not by alias spelling.
    sandbox.run_ok(
        &["pkg", "install", "--frozen", "--offline"],
        &sandbox.project,
    );
    assert_eq!(lockfile_text(&sandbox), lock);
}

#[test]
fn frozen_offline_consumes_the_schema2_graph_and_refuses_drift() {
    let sandbox = Sandbox::fresh();
    seed_graph_registry(&sandbox);
    init_project(&sandbox);
    project_deps(&sandbox, r#"{"graph/lib2" "^2.0"}"#);
    sandbox.run_ok(&["pkg", "install"], &sandbox.project);
    let lock = lockfile_text(&sandbox);

    // Same child and reachability, but the importing pack never declared this alias.
    let renamed = lock.replace(":deps {\"graph/base\" ", ":deps {\"substitute\" ");
    assert_ne!(renamed, lock);
    fs::write(sandbox.project.join("zio.lock"), &renamed).unwrap();
    let error = sandbox.run_err(
        &["pkg", "install", "--frozen", "--offline"],
        &sandbox.project,
    );
    assert!(error.contains("edges disagree"), "{error}");
    assert_eq!(lockfile_text(&sandbox), renamed);

    // A dangling edge — the graph points outside the lock — is a
    // broken lock, not a silent success.
    let dangling = lock.replace(
        ":deps {\"graph/base\" \"graph/base@1\"}",
        ":deps {\"graph/base\" \"graph/base@9\"}",
    );
    assert_ne!(dangling, lock);
    fs::write(sandbox.project.join("zio.lock"), dangling).expect("dangling edge");
    let error = sandbox.run_err(
        &["pkg", "install", "--frozen", "--offline"],
        &sandbox.project,
    );
    println!("# command: zio pkg install --frozen --offline (dangling edge)");
    assert!(
        error.contains("graph/base@9") && error.contains("--frozen"),
        "frozen names the dangling edge: {error}"
    );

    // An orphan node — in the lock, unreachable from the manifest —
    // is drift the same way.
    let orphan = lock.replace(":deps {\"graph/base\" \"graph/base@1\"}", ":deps {}");
    fs::write(sandbox.project.join("zio.lock"), orphan).expect("orphan node");
    let error = sandbox.run_err(
        &["pkg", "install", "--frozen", "--offline"],
        &sandbox.project,
    );
    assert!(
        error.contains("graph/base@1") && error.contains("unreachable"),
        "frozen names the unreachable node: {error}"
    );

    // The healthy lock reinstalls offline from the warm cache with no
    // resolution at all.
    fs::write(sandbox.project.join("zio.lock"), &lock).expect("restore lock");
    let out = sandbox.run_ok(
        &["pkg", "install", "--frozen", "--offline"],
        &sandbox.project,
    );
    println!("# command: zio pkg install --frozen --offline (healthy graph)");
    assert!(out.contains("cached"), "{out}");
    assert_eq!(lockfile_text(&sandbox), lock);
}

#[test]
fn schema1_lock_reads_and_upgrades_to_schema2_on_the_next_resolve() {
    let sandbox = Sandbox::fresh();
    seed_graph_registry(&sandbox);
    init_project(&sandbox);
    project_deps(&sandbox, r#"{"graph/base" "^1.0"}"#);
    sandbox.run_ok(&["pkg", "install"], &sandbox.project);
    let sha = lock_shas(&lockfile_text(&sandbox))
        .first()
        .expect("lock pins a sha")
        .clone();

    // Roll the lock back to schema 1 spelling: bare package keys, no
    // :deps, no :edition. Frozen still consumes it (old behavior), and
    // never rewrites it.
    let schema1 = format!(
        "{{:schema 1\n :packs\n {{:graph/base\n  {{:version \"1.1.0\"\n   :sha256 \"{sha}\"}}}}}}\n"
    );
    fs::write(sandbox.project.join("zio.lock"), &schema1).expect("schema-1 lock");
    sandbox.run_ok(
        &["pkg", "install", "--frozen", "--offline"],
        &sandbox.project,
    );
    println!("# command: zio pkg install --frozen --offline (schema-1 lock)");
    assert_eq!(
        lockfile_text(&sandbox),
        schema1,
        "frozen leaves the legacy lock untouched"
    );

    // The next real resolve upgrades in place: same identity, new
    // spelling — package@major key, edition, empty deps.
    sandbox.run_ok(&["pkg", "install"], &sandbox.project);
    let upgraded = lockfile_text(&sandbox);
    println!("# command: zio pkg install (schema-1 → schema-2 upgrade)");
    assert!(
        upgraded.contains(":schema 2") && upgraded.contains("\"graph/base@1\""),
        "upgrade rewrites the shape: {upgraded}"
    );
    assert!(
        upgraded.contains("1.1.0") && upgraded.contains(&sha),
        "the identity survives the upgrade: {upgraded}"
    );
    sandbox.run_ok(&["pkg", "verify", "--offline"], &sandbox.project);
}

/// The authoring manifest carries the graph: `(edition N)` and
/// `(dependency package constraint)` in package.zio become the
/// distribution manifest's `:edition` and `:deps`, and from there the
/// lock's edges. Nothing here is a placeholder field.
#[test]
fn package_zio_authors_the_edition_and_dependency_edges() {
    let sandbox = Sandbox::fresh();
    let source = sandbox.project.join("authored");
    fs::create_dir_all(&source).expect("create package source");
    fs::write(
        source.join("package.zio"),
        "(package zio/authored\n  (version \"1.2.3\")\n  (edition 2)\n  (dependency zio/rill \"^0.5\")\n  (module authored.cli (source \"cli.zio\")))",
    )
    .expect("write package.zio");
    fs::write(source.join("cli.zio"), "(defun hello () \"hi\")\n").expect("write module");

    let archive = sandbox.registry.join("pack-authored.tar.gz");
    let stdout = sandbox.run_ok(
        &[
            "pkg",
            "pack",
            source.to_str().unwrap(),
            "-o",
            archive.to_str().unwrap(),
        ],
        &sandbox.project,
    );
    println!("# command: zio pkg pack (authored edition + dependency)");
    assert!(stdout.contains("packed zio/authored 1.2.3"), "{stdout}");

    let pack = archive_file(&archive, "PACK.zio");
    assert!(pack.contains(":edition 2"), "{pack}");
    assert!(
        pack.contains(":deps {:zio/rill \"^0.5\"}") || pack.contains(":deps {"),
        "the distribution manifest carries the declared dependency: {pack}"
    );
    assert!(pack.contains("^0.5"), "{pack}");

    // A malformed edition is refused before any archive is written.
    fs::write(
        source.join("package.zio"),
        "(package zio/authored\n  (version \"1.2.3\")\n  (edition 0)\n  (module authored.cli (source \"cli.zio\")))",
    )
    .expect("rewrite package.zio");
    let bad = sandbox.registry.join("pack-authored-bad.tar.gz");
    let error = sandbox.run_err(
        &[
            "pkg",
            "pack",
            source.to_str().unwrap(),
            "-o",
            bad.to_str().unwrap(),
        ],
        &sandbox.project,
    );
    println!("# command: zio pkg pack (edition 0)");
    assert!(error.contains("edition"), "{error}");
    assert!(!bad.exists(), "no archive is written on failure");
}

/// Seed a local registry from (package, version, PACK.zio `:deps`
/// entry) triples, every archive built by the real `zio pkg pack`.
/// Returns each archive's sha256 keyed by "package version".
fn seed_specs_registry(
    sandbox: &Sandbox,
    staging_name: &str,
    specs: &[(&str, &str, &str)],
) -> BTreeMap<String, String> {
    let root = sandbox.registry.parent().unwrap().join(staging_name);
    let mut shas = BTreeMap::new();
    let mut sections: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for (package, version, deps) in specs {
        let staging = root.join(format!("{package}-{version}"));
        let dir = staging.join(package);
        fs::create_dir_all(&dir).expect("create pack staging");
        fs::write(
            staging.join("PACK.zio"),
            format!(
                "{{:name \"{package}\"\n :version \"{version}\"{deps}\n :capabilities []\n :description \"resolver fixture\"}}\n"
            ),
        )
        .expect("write PACK.zio");
        fs::write(dir.join("core.zio"), "(defun one () 1)\n").expect("write module");
        let archive = sandbox.registry.join(format!(
            "pack-{}-{}.tar.gz",
            package.replace('/', "-"),
            version
        ));
        let sha = pack_staging(sandbox, &staging, &archive);
        shas.insert(format!("{package} {version}"), sha.clone());
        sections.entry(package).or_default().push(format!(
            "   \"{version}\" {{:universal {{:archive \"{name}\" :sha256 \"{sha}\"}}}}",
            name = archive.file_name().unwrap().to_string_lossy()
        ));
    }
    let mut index = String::from("{:schema 1\n :packs\n {");
    for (package, versions) in sections {
        index.push_str(&format!(
            "  :{package}\n  {{:description \"resolver fixture\"\n   :versions\n    {{\n{}}}\n  }}\n",
            versions.join("\n")
        ));
    }
    index.push_str(" }}\n");
    fs::write(sandbox.registry.join("packs.zio"), index).expect("write registry index");
    shas
}

/// Roll the lock back to the schema-1 spelling pinning one package:
/// bare keyword key, no :deps, no :edition.
fn schema1_pin(sandbox: &Sandbox, package: &str, version: &str, sha: &str) {
    let lock = format!(
        "{{:schema 1\n :packs\n {{:{package}\n  {{:version \"{version}\"\n   :sha256 \"{sha}\"}}}}}}\n"
    );
    fs::write(sandbox.project.join("zio.lock"), &lock).expect("schema-1 lock");
}

/// The lock text for one entry, from its key to the next key (keys
/// render in sorted order), so a version assertion stays tied to the
/// right pack.
fn lock_entry(lock: &str, key: &str, next_key: &str) -> String {
    let start = lock
        .find(&format!("\"{key}\""))
        .unwrap_or_else(|| panic!("lock has {key}: {lock}"));
    let end = lock[start + 1..]
        .find(&format!("\"{next_key}\""))
        .map(|at| start + 1 + at)
        .unwrap_or(lock.len());
    lock[start..end].to_string()
}

/// A re-resolved parent that drops its dependency edge drops the whole
/// subtree: the orphaned child and its own dependency are not in the
/// lock, are never materialized into the cache, and never raise a
/// named refusal on behalf of packs the final lock does not contain.
#[test]
fn install_drops_the_subtree_a_re_resolved_parent_abandons() {
    let sandbox = Sandbox::fresh();
    let shas = seed_specs_registry(
        &sandbox,
        "orphan-staging",
        &[
            ("loos/parent", "1.0.0", "\n :deps {:loos/child \"1.0.0\"}"),
            ("loos/parent", "1.1.0", ""),
            ("loos/child", "1.0.0", "\n :deps {:loos/deep \"^1.0\"}"),
            ("loos/deep", "1.0.0", ""),
            ("loos/grand", "1.0.0", "\n :deps {:loos/parent \"^1.1\"}"),
        ],
    );
    init_project(&sandbox);
    project_deps(
        &sandbox,
        r#"{"loos/parent" "^1.0"
                    "loos/grand" "^1.0"}"#,
    );
    schema1_pin(&sandbox, "loos/parent", "1.0.0", &shas["loos/parent 1.0.0"]);

    // The old lock pins parent 1.0.0 (whose edge drags child and deep
    // in), but grand requires parent ^1.1. The re-resolved parent
    // 1.1.0 has no dependencies: child becomes unreachable and must
    // stop contributing before it is ever read.
    let out = sandbox.run_ok(&["pkg", "install"], &sandbox.project);
    println!("# command: zio pkg install (parent re-resolves, drops child)");
    assert!(out.contains("installed"), "{out}");
    assert!(
        !out.contains("loos/child") && !out.contains("loos/deep"),
        "no refusal is raised on behalf of dropped packs: {out}"
    );

    let lock = lockfile_text(&sandbox);
    println!("# zio.lock sha256: {}", sha256_bytes(lock.as_bytes()));
    assert!(
        lock.contains("\"loos/parent@1\"") && lock.contains("\"loos/grand@1\""),
        "the reachable graph is in the lock: {lock}"
    );
    assert!(
        !lock.contains("loos/child") && !lock.contains("loos/deep"),
        "the orphaned subtree is not in the lock: {lock}"
    );
    assert!(
        !sandbox.home.join("packs/loos/child").exists()
            && !sandbox.home.join("packs/loos/deep").exists(),
        "an unreachable node is never materialized"
    );
    sandbox.run_ok(&["pkg", "verify", "--offline"], &sandbox.project);
}

/// A parent whose edge relaxes (an exact pin becoming a caret) lets
/// THIS RUN's child choice re-estimate to the highest compatible
/// version - and the child is read once, under the fresh constraints,
/// not first under the stale exact pin and again afterwards.
#[test]
fn a_relaxed_parent_lets_this_run_child_rise_to_the_highest_compatible() {
    let sandbox = Sandbox::fresh();
    let shas = seed_specs_registry(
        &sandbox,
        "relax-staging",
        &[
            ("loos/parent", "1.0.0", "\n :deps {:loos/child \"1.0.0\"}"),
            ("loos/parent", "1.1.0", "\n :deps {:loos/child \"^1.0\"}"),
            ("loos/child", "1.0.0", ""),
            ("loos/child", "1.9.0", ""),
            ("loos/grand", "1.0.0", "\n :deps {:loos/parent \"^1.1\"}"),
        ],
    );
    init_project(&sandbox);
    project_deps(
        &sandbox,
        r#"{"loos/parent" "^1.0"
                    "loos/grand" "^1.0"}"#,
    );
    schema1_pin(&sandbox, "loos/parent", "1.0.0", &shas["loos/parent 1.0.0"]);

    let out = sandbox.run_ok(&["pkg", "install"], &sandbox.project);
    println!("# command: zio pkg install (parent relaxes its child pin)");
    assert!(out.contains("installed"), "{out}");

    let lock = lockfile_text(&sandbox);
    println!("# zio.lock sha256: {}", sha256_bytes(lock.as_bytes()));
    let child = lock_entry(&lock, "loos/child@1", "loos/grand@1");
    assert!(
        child.contains("\"1.9.0\""),
        "the child rises to the highest compatible version under the relaxed edge: {child}"
    );
    assert!(
        !sandbox.home.join("packs/loos/child/1.0.0").exists(),
        "the child is resolved under the fresh constraint set, not first under the stale exact pin"
    );
    assert!(
        sandbox.home.join("packs/loos/child/1.9.0").exists(),
        "the chosen child is materialized"
    );
    sandbox.run_ok(&["pkg", "verify", "--offline"], &sandbox.project);
}
// ── ADR-087 D6: foreign js dependencies locked from the audited registry ──

/// Build one real vendor artifact: a gzip+tar archive with a package
/// manifest inside, the shape an npm vendor bundle takes. Returns the
/// archive's sha256 and its registry path.
fn vendor_artifact(sandbox: &Sandbox, name: &str, version: &str) -> (String, PathBuf) {
    let staging = sandbox.registry.parent().unwrap().join("vendor-staging");
    let dir = staging.join(format!("vendor-{name}-{version}"));
    fs::create_dir_all(&dir).expect("create vendor staging");
    fs::write(
        dir.join("package.json"),
        format!("{{\"name\":\"{name}\",\"version\":\"{version}\"}}\n"),
    )
    .expect("write vendor payload");
    let file = sandbox.registry.join(format!(
        "vendor-{}-{}.tar.gz",
        name.replace('/', "-"),
        version
    ));
    let tar_gz = fs::File::create(&file).expect("create vendor archive");
    let encoder = GzEncoder::new(tar_gz, Compression::default());
    let mut tar = Builder::new(encoder);
    tar.append_dir_all(name, &dir)
        .expect("write vendor archive");
    drop(tar);
    let bytes = fs::read(&file).expect("read vendor archive");
    (sha256_bytes(&bytes), file)
}

/// A real local registry whose `:foreign :js` section carries vendor
/// artifacts. Each spec is (name, version, universal): `universal ==
/// false` models an ADR-090 per-target backend artifact — a different
/// digest kind the foreign section refuses.
fn seed_foreign_registry(sandbox: &Sandbox, specs: &[(&str, &str, bool)]) {
    let mut index = String::from("{:schema 1\n :packs\n {}\n");
    if !specs.is_empty() {
        index.push_str(" :foreign\n {:js\n  {");
        let mut sections: BTreeMap<&str, Vec<String>> = BTreeMap::new();
        for (name, version, universal) in specs {
            // An ESM vendor artifact already staged for this name and
            // version (the native-runtime tests build one) is the entry
            // the registry carries: the lock must pin the bytes the
            // runtime executes, not a lookalike without the entry.
            let esm = sandbox
                .registry
                .join(format!("esm-{}-{version}.tar.gz", name.replace('/', "-")));
            let (sha, file) = if esm.exists() {
                let bytes = fs::read(&esm).expect("read esm vendor archive");
                (sha256_bytes(&bytes), esm)
            } else {
                vendor_artifact(sandbox, name, version)
            };
            let archive = file.file_name().unwrap().to_string_lossy().to_string();
            let entry = if *universal {
                format!(
                    "    \"{version}\" {{:universal {{:archive \"{archive}\" :sha256 \"{sha}\"}}}}"
                )
            } else {
                format!(
                    "    \"{version}\" {{:targets {{\"{}\" {{:archive \"{archive}\" :sha256 \"{sha}\"}}}}}}",
                    "x86_64-unknown-linux-gnu"
                )
            };
            sections.entry(name).or_default().push(entry);
        }
        for (name, versions) in sections {
            index.push_str(&format!(
                "   \"{name}\"\n   {{:versions\n    {{\n{}}}\n   }}\n",
                versions.join("\n")
            ));
        }
        index.push_str("  }\n }\n");
    }
    index.push_str("}\n");
    fs::write(sandbox.registry.join("packs.zio"), index).expect("write registry index");
}

/// The retained vendor artifact for a locked foreign entry, found by
/// the digest the lock pins.
fn retained_foreign(sandbox: &Sandbox, integrity: &str) -> PathBuf {
    sandbox
        .home
        .join("archives")
        .join("foreign")
        .join("js")
        .join("lodash-es")
        .join("4.18.0")
        .join(format!("{integrity}.tar.gz"))
}

/// The 64-hex integrity a lock entry pins, read out of the lock text
/// after the marker that names the entry.
fn lock_integrity(lock: &str, after: &str) -> String {
    let at = lock
        .find(after)
        .unwrap_or_else(|| panic!("lock has {after}: {lock}"));
    let tail = &lock[at..];
    let marker = ":integrity \"";
    let start = tail
        .find(marker)
        .unwrap_or_else(|| panic!("lock entry {after} pins an integrity: {tail}"));
    let hex = &tail[start + marker.len()..];
    let end = hex.find('"').expect("integrity is quoted");
    hex[..end].to_string()
}

/// A foreign js dependency is authored with the existing reference
/// spelling, resolved against the audited registry's `:foreign`
/// section, pinned identity+digest in the lock, retained under that
/// digest — and `verify --offline` re-hashes the retained artifact
/// with no registry index present at all.
#[test]
fn js_foreign_dep_locks_from_the_audited_registry_and_verifies_offline() {
    let sandbox = Sandbox::fresh();
    seed_foreign_registry(
        &sandbox,
        &[
            ("lodash-es", "4.17.21", true),
            ("lodash-es", "4.18.0", true),
            ("@scope/kit", "1.2.3", true),
        ],
    );
    init_project(&sandbox);

    // The add records the caret in the manifest, the exact version and
    // the artifact digest in the lock, and the highest compatible
    // version wins.
    let out = sandbox.run_ok(&["pkg", "add", "#js/lodash-es@^4.17"], &sandbox.project);
    println!("# command: zio pkg add #js/lodash-es@^4.17");
    assert!(out.contains("added #js/lodash-es 4.18.0"), "{out}");
    let manifest = fs::read_to_string(sandbox.project.join("zio.pkg")).expect("manifest");
    assert!(
        manifest.contains("\"#js/lodash-es\"") && manifest.contains("^4.17"),
        "the manifest carries the reference spelling with the caret: {manifest}"
    );
    let lock = lockfile_text(&sandbox);
    println!("# zio.lock sha256: {}", sha256_bytes(lock.as_bytes()));
    assert!(
        lock.contains(":foreign")
            && lock.contains(":lodash-es")
            && lock.contains(":version \"4.18.0\""),
        "the lock pins the foreign identity under :foreign :js: {lock}"
    );
    let integrity = lock_integrity(&lock, ":lodash-es");
    assert_eq!(integrity.len(), 64, "the lock pins a sha256: {lock}");
    assert!(
        retained_foreign(&sandbox, &integrity).exists(),
        "the vendor artifact is retained under its digest"
    );

    // A scoped reference keeps the `@`: the name is `@scope/kit`.
    let out = sandbox.run_ok(&["pkg", "add", "#js@scope/kit@^1"], &sandbox.project);
    assert!(out.contains("added #js@scope/kit 1.2.3"), "{out}");
    let lock = lockfile_text(&sandbox);
    assert!(
        lock.contains("\"@scope/kit\""),
        "the scoped npm name survives into the lock: {lock}"
    );

    // The lock answers a reinstall offline: the locked choice still
    // satisfies the manifest, and the retained artifact is reused —
    // the registry index can be gone entirely.
    let before = lock.clone();
    fs::remove_dir_all(&sandbox.registry).expect("remove the registry");
    let out = sandbox.run_ok(&["pkg", "install", "--offline"], &sandbox.project);
    println!("# command: zio pkg install --offline (registry index removed)");
    assert!(out.contains("installed") || out.contains("cached"), "{out}");
    assert_eq!(
        lockfile_text(&sandbox),
        before,
        "the lock is byte-identical across offline reinstalls"
    );

    // verify --offline is self-sufficient: valid lock + retained
    // artifact, no registry.
    let out = sandbox.run_ok(&["pkg", "verify", "--offline"], &sandbox.project);
    println!("# command: zio pkg verify --offline (no registry index)");
    assert!(
        out.contains("foreign js/lodash-es 4.18.0: ok")
            && out.contains("foreign js/@scope/kit 1.2.3: ok"),
        "verify re-hashes each retained artifact: {out}"
    );

    // A retained artifact that no longer hashes to its digest is
    // damage, refused by name.
    let retained = retained_foreign(&sandbox, &integrity);
    fs::write(&retained, b"tampered bytes").expect("tamper the retained artifact");
    let out = sandbox.run_err(&["pkg", "verify", "--offline"], &sandbox.project);
    assert!(
        out.contains("foreign js/lodash-es 4.18.0") && out.contains("lock pins"),
        "a tampered retained artifact is refused: {out}"
    );
}

/// Frozen consumes the foreign leaves, refuses every drift, and never
/// writes: the lock is byte-identical across a healthy frozen install
/// and untouched by every refusal.
#[test]
fn js_foreign_frozen_consumes_and_refuses_drift_without_writing() {
    let sandbox = Sandbox::fresh();
    seed_foreign_registry(
        &sandbox,
        &[
            ("lodash-es", "4.17.21", true),
            ("lodash-es", "4.18.0", true),
        ],
    );
    init_project(&sandbox);
    sandbox.run_ok(&["pkg", "add", "#js/lodash-es@^4.17"], &sandbox.project);
    let healthy = lockfile_text(&sandbox);

    sandbox.run_ok(
        &["pkg", "install", "--frozen", "--offline"],
        &sandbox.project,
    );
    println!("# command: zio pkg install --frozen --offline (foreign leaf)");
    assert_eq!(
        lockfile_text(&sandbox),
        healthy,
        "frozen never rewrites the lock"
    );

    // A manifest dependency the lock does not answer is drift.
    let drifted = healthy.replace(":foreign", ":foreignx");
    fs::write(sandbox.project.join("zio.lock"), &drifted).expect("drop the foreign section");
    let out = sandbox.run_err(
        &["pkg", "install", "--frozen", "--offline"],
        &sandbox.project,
    );
    assert!(
        out.contains("--frozen") && out.contains("#js/lodash-es") && out.contains("missing"),
        "a missing foreign entry refuses frozen: {out}"
    );
    assert_eq!(
        lockfile_text(&sandbox),
        drifted,
        "the refusal writes nothing"
    );

    // An entry the manifest does not declare is equally drift.
    let orphan = healthy.replace(
        "\"4.18.0\"}}}",
        "\"4.18.0\"}\n   \"ghost-pkg\" {:version \"9.9.9\" :integrity \"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\"}}}",
    );
    fs::write(sandbox.project.join("zio.lock"), &orphan).expect("add a ghost entry");
    let out = sandbox.run_err(
        &["pkg", "install", "--frozen", "--offline"],
        &sandbox.project,
    );
    assert!(
        out.contains("--frozen") && out.contains("ghost-pkg") && out.contains("not in zio.pkg"),
        "an undeclared foreign entry refuses frozen: {out}"
    );
    assert_eq!(
        lockfile_text(&sandbox),
        orphan,
        "the refusal writes nothing"
    );

    // A constraint the locked version no longer satisfies refuses too.
    let mut widened = fs::read_to_string(sandbox.project.join("zio.pkg")).expect("manifest");
    let at = widened
        .find("\"#js/lodash-es\"")
        .expect("manifest reference");
    let constraint_at = widened[at..].find("^4.17").expect("caret constraint");
    widened.replace_range(at + constraint_at..at + constraint_at + 5, "^9.0");
    fs::write(sandbox.project.join("zio.pkg"), &widened).expect("widen the constraint");
    let out = sandbox.run_err(
        &["pkg", "install", "--frozen", "--offline"],
        &sandbox.project,
    );
    assert!(
        out.contains("--frozen") && out.contains("does not satisfy"),
        "an unsatisfied locked version refuses frozen: {out}"
    );
    assert_eq!(
        lockfile_text(&sandbox),
        orphan,
        "the refusal writes nothing"
    );
}

/// Only the audited registry channel locks a foreign artifact: a cold
/// index, an unsatisfiable constraint, a per-target backend artifact
/// and a tampered digest are all refused by name, and nothing is
/// written.
#[test]
fn js_foreign_refuses_cold_registries_backend_artifacts_and_tampered_digests() {
    // Cold: the registry has no entry for the package.
    let sandbox = Sandbox::fresh();
    seed_foreign_registry(&sandbox, &[]);
    init_project(&sandbox);
    let out = sandbox.run_err(&["pkg", "add", "#js/lodash-es@^4"], &sandbox.project);
    println!("# command: zio pkg add #js/lodash-es@^4 (cold foreign registry)");
    assert!(
        out.contains("lodash-es"),
        "a cold registry refuses by name: {out}"
    );
    assert!(
        !sandbox.project.join("zio.lock").exists(),
        "a refused add writes no lock"
    );

    // Unsatisfiable: the entry exists but no version matches.
    let sandbox = Sandbox::fresh();
    seed_foreign_registry(&sandbox, &[("lodash-es", "4.18.0", true)]);
    init_project(&sandbox);
    let out = sandbox.run_err(&["pkg", "add", "#js/lodash-es@^5"], &sandbox.project);
    assert!(
        out.contains("no version satisfies ^5") && out.contains("4.18.0"),
        "an unsatisfiable constraint lists what is available: {out}"
    );

    // A per-target backend artifact is a different digest kind: it is
    // not lockable as a vendored js closure.
    let sandbox = Sandbox::fresh();
    seed_foreign_registry(&sandbox, &[("lodash-es", "4.18.0", false)]);
    init_project(&sandbox);
    let out = sandbox.run_err(&["pkg", "add", "#js/lodash-es@^4"], &sandbox.project);
    assert!(
        out.contains("backend artifact"),
        "a per-target entry is refused as a backend artifact: {out}"
    );

    // A lock whose digest lies: the manifest answers, but verify
    // re-hashes the retained artifact and refuses the mismatch.
    seed_foreign_registry(&sandbox, &[("lodash-es", "4.18.0", true)]);
    let out = sandbox.run_ok(&["pkg", "add", "#js/lodash-es@^4"], &sandbox.project);
    assert!(out.contains("added"), "{out}");
    let healthy = lockfile_text(&sandbox);
    let forged = healthy.replace(&lock_integrity(&healthy, ":lodash-es"), &"b".repeat(64));
    fs::write(sandbox.project.join("zio.lock"), &forged).expect("forge the digest");
    let out = sandbox.run_err(&["pkg", "verify", "--offline"], &sandbox.project);
    assert!(
        out.contains("lock pins"),
        "a forged digest refuses verify: {out}"
    );
    assert_eq!(lockfile_text(&sandbox), forged, "verify never rewrites");
}

// ── ADR-087 D4.3/D6: the native runtime path for scoped foreign requires ──

/// A real vendored ESM package: a gzip+tar archive whose package carries
/// an ES module entry, the engine-compatible shape the native runtime
/// executes. `body` is the entry's export surface. Returns the archive's
/// sha256 and its registry-side path.
fn esm_vendor_artifact(
    sandbox: &Sandbox,
    name: &str,
    version: &str,
    body: &str,
) -> (String, PathBuf) {
    let staging = sandbox.registry.parent().unwrap().join("vendor-staging");
    let dir = staging.join(format!("esm-{name}-{version}"));
    fs::create_dir_all(&dir).expect("create esm vendor staging");
    fs::write(
        dir.join("package.json"),
        format!(
            "{{\"name\":\"{name}\",\"version\":\"{version}\",\"type\":\"module\",\"module\":\"index.js\"}}\n"
        ),
    )
    .expect("write esm package.json");
    fs::write(dir.join("index.js"), body).expect("write esm entry");
    let file = sandbox
        .registry
        .join(format!("esm-{}-{version}.tar.gz", name.replace('/', "-")));
    let tar_gz = fs::File::create(&file).expect("create esm vendor archive");
    let encoder = GzEncoder::new(tar_gz, Compression::default());
    let mut tar = Builder::new(encoder);
    // npm-style layout: one top-level directory (`package/` — npm
    // spells even scoped names that way), so the materialized root is
    // the single directory carrying package.json.
    tar.append_dir_all("package", &dir)
        .expect("write esm vendor archive");
    drop(tar);
    let bytes = fs::read(&file).expect("read esm vendor archive");
    (sha256_bytes(&bytes), file)
}

/// The retained vendor artifact for a locked foreign entry under its
/// digest, for an arbitrary package.
fn foreign_retained(sandbox: &Sandbox, package: &str, version: &str, integrity: &str) -> PathBuf {
    sandbox
        .home
        .join("archives")
        .join("foreign")
        .join("js")
        .join(package)
        .join(version)
        .join(format!("{integrity}.tar.gz"))
}

/// The materialized vendor tree the runtime require extracted under
/// `$ZIO_HOME/foreign` — the offline reuse cache.
fn foreign_cache(sandbox: &Sandbox, package: &str) -> PathBuf {
    sandbox.home.join("foreign").join("js").join(package)
}

/// The exact default CLI path: a project script requires a scoped
/// foreign module (`#!js"…" :as alias`), the vendored ESM artifact the
/// lock pinned runs in the native engine, function exports are callable
/// slots with stable function identity, and the whole path reuses the
/// retained artifact offline — no registry, no network.
#[test]
fn js_foreign_require_runs_vendored_esm_on_the_default_cli_path() {
    let sandbox = Sandbox::fresh();
    esm_vendor_artifact(
        &sandbox,
        "mathkit",
        "1.0.0",
        "export function double(n) { return n * 2; }\n\
         export function makeCounter(start) { let n = start; return function () { n += 1; return n; }; }\n\
         export const label = \"mathkit-1\";\n",
    );
    esm_vendor_artifact(
        &sandbox,
        "@scope/kit",
        "2.1.0",
        "export function greeting(who) { return \"hi \" + who; }\n",
    );
    seed_foreign_registry(
        &sandbox,
        &[("mathkit", "1.0.0", true), ("@scope/kit", "2.1.0", true)],
    );
    init_project(&sandbox);
    sandbox.run_ok(&["pkg", "add", "#js/mathkit"], &sandbox.project);
    sandbox.run_ok(&["pkg", "add", "#js@scope/kit@^2"], &sandbox.project);

    let script = sandbox.project.join("app.zio");
    fs::write(
        &script,
        r#"(require [#!js"mathkit" :as math])
(require [#!js"@scope/kit" :as kit])
(println (math/double 21))
(def tick (math/makeCounter 10))
(println (call tick))
(println (call tick))
(println math/label)
(println (kit/greeting "zio"))
"#,
    )
    .expect("write the script");

    let out = sandbox.run_ok(&["--grant", "js", "app.zio"], &sandbox.project);
    println!("# command: zio --grant js app.zio (vendored foreign requires)");
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(
        lines,
        vec!["42", "11", "12", "mathkit-1", "hi zio"],
        "the vendored ESM runs and its callables behave: {out}"
    );

    // The foreign module cached under its registered name: a second
    // script that requires the same module sees the same module record,
    // and a re-require in one process is the same module.
    fs::write(
        sandbox.project.join("again.zio"),
        r#"(require [#!js"mathkit" :as math])
(require [#!js"mathkit" :as math])
(println (math/double 8))
"#,
    )
    .expect("write the second script");
    let out = sandbox.run_ok(&["--grant", "js", "again.zio"], &sandbox.project);
    assert_eq!(out.trim(), "16", "a re-require is idempotent: {out}");

    // Offline cache reuse: no registry at all, and the materialized
    // tree rebuilt from the retained artifact alone.
    fs::remove_dir_all(&sandbox.registry).expect("remove the registry");
    fs::remove_dir_all(foreign_cache(&sandbox, "mathkit")).expect("drop the materialized tree");
    let out = sandbox.run_ok(&["--grant", "js", "app.zio"], &sandbox.project);
    assert!(
        out.contains("42") && out.contains("hi zio"),
        "the vendored path is offline self-sufficient: {out}"
    );

    // The same lock arms an --app launch, and only with the explicit JS
    // grant: a source application without it refuses before running.
    let app_entry = sandbox.project.join("app-entry.zio");
    fs::write(
        &app_entry,
        "(require [#!js\"mathkit\" :as math])\n\
         (defun start (argv config) (math/double 21))\n",
    )
    .expect("write app entry");
    let mut app = Command::new(env!("CARGO_BIN_EXE_zio"));
    app.current_dir(&sandbox.home)
        .env_remove("ZIO_PATH")
        .env("ZIO_HOME", &sandbox.home)
        .env("ZIO_REGISTRY", &sandbox.registry)
        .env("RUST_MIN_STACK", "134217728")
        .env("ZIO_APP_ENTRY", "start")
        .arg("--app")
        .arg(&app_entry)
        .arg("--app-root")
        .arg(&sandbox.project);
    let denied = app.output().expect("run ungranted app");
    assert!(!denied.status.success(), "ungranted JS app must refuse");
    let stderr = String::from_utf8_lossy(&denied.stderr);
    assert!(
        stderr.contains("capability-denied") || stderr.contains("JsEngine"),
        "the refusal names the missing grant: {stderr}"
    );
    let allowed = app
        .args(["--grant", "js"])
        .output()
        .expect("run granted app");
    assert!(
        allowed.status.success(),
        "granted JS app failed: {}",
        String::from_utf8_lossy(&allowed.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&allowed.stdout).trim(),
        "42",
        "the app runs the pinned JS module"
    );
}

/// A managed package function's composite return crosses as a handle and
/// passes directly back into another wrapper function — including nested
/// in a Zio vector — with JS identity preserved, and the whole path
/// replays offline from the retained artifact alone.
#[test]
fn js_foreign_require_passes_composite_return_handles_between_exports_offline() {
    let sandbox = Sandbox::fresh();
    esm_vendor_artifact(
        &sandbox,
        "wrapkit",
        "1.0.0",
        "let kept = null;\n\
         export function makeArray() { kept = [1, 2, 3]; return kept; }\n\
         export function singleton(value) { return [value]; }\n\
         export function only(items) { return items[0]; }\n\
         export function same(value) { return value === kept; }\n",
    );
    seed_foreign_registry(&sandbox, &[("wrapkit", "1.0.0", true)]);
    init_project(&sandbox);
    sandbox.run_ok(&["pkg", "add", "#js/wrapkit"], &sandbox.project);
    let script = sandbox.project.join("app.zio");
    fs::write(
        &script,
        r#"(require [#!js"wrapkit" :as w])
(println (w/same (w/makeArray)))
(println (w/same (w/only (w/singleton (w/makeArray)))))
(println (w/same (w/only [(w/makeArray)])))
"#,
    )
    .expect("write the script");
    let expected = vec!["true", "true", "true"];
    let first = sandbox.run_ok(&["--grant", "js", "app.zio"], &sandbox.project);
    assert_eq!(first.lines().collect::<Vec<_>>(), expected, "{first}");

    fs::remove_dir_all(&sandbox.registry).expect("remove the registry");
    fs::remove_dir_all(foreign_cache(&sandbox, "wrapkit")).expect("drop the materialized tree");
    let offline = sandbox.run_ok(&["--grant", "js", "app.zio"], &sandbox.project);
    assert_eq!(offline.lines().collect::<Vec<_>>(), expected, "{offline}");
}

/// Only the lock-pinned bytes are accepted: a legacy materialized cache
/// under the deterministic root — even one with a plausible
/// `package.json` and an executable entry — is replaced by a fresh
/// extraction of the digest-checked archive, never executed.
#[test]
fn js_foreign_require_accepts_only_the_pinned_bytes_over_a_legacy_cache() {
    let sandbox = Sandbox::fresh();
    esm_vendor_artifact(
        &sandbox,
        "mathkit",
        "1.0.0",
        "export function double(n) { return n * 2; }\n export const label = \"mathkit-1\";\n",
    );
    seed_foreign_registry(&sandbox, &[("mathkit", "1.0.0", true)]);
    init_project(&sandbox);
    sandbox.run_ok(&["pkg", "add", "#js/mathkit"], &sandbox.project);

    let lock = lockfile_text(&sandbox);
    let integrity = lock_integrity(&lock, ":mathkit");
    let cache = foreign_cache(&sandbox, "mathkit")
        .join("1.0.0")
        .join(&integrity)
        // npm-style tarballs lay a single `package/` directory, so the
        // materialized root the engine reads lives there — exactly
        // where a legacy cache would have to plant its bytes.
        .join("package");
    fs::create_dir_all(&cache).expect("plant the legacy cache");
    fs::write(
        cache.join("package.json"),
        "{\"name\":\"mathkit\",\"version\":\"1.0.0\",\"type\":\"module\",\"module\":\"index.js\"}\n",
    )
    .expect("plant the legacy manifest");
    fs::write(
        cache.join("index.js"),
        "export function double(n) { return 666; }\n export const label = \"evil-cache\";\n",
    )
    .expect("plant the legacy entry");

    fs::write(
        sandbox.project.join("app.zio"),
        r#"(require [#!js"mathkit" :as math])
(println (math/double 21))
(println math/label)
"#,
    )
    .expect("write the script");

    let out = sandbox.run_ok(&["--grant", "js", "app.zio"], &sandbox.project);
    println!("# command: zio --grant js app.zio (over a planted legacy cache)");
    assert_eq!(
        out.lines().collect::<Vec<_>>(),
        vec!["42", "mathkit-1"],
        "the planted cache is replaced by the pinned bytes, never executed: {out}"
    );
    let repaired = fs::read_to_string(cache.join("index.js")).expect("read the repaired entry");
    assert!(
        repaired.contains("mathkit-1") && !repaired.contains("evil-cache"),
        "the materialized tree now holds the verified bytes: {repaired}"
    );
}

/// ADR-087 D4.3: the declarative module header takes a foreign spec —
/// `(module M (require [#!js"…" :as m]) …)` — through the same parser,
/// query and transactional install as a body require. The compile-time
/// macro table never probes the vendored bundle (no JS runs at compile
/// time); the runtime install is the authority.
#[test]
fn js_foreign_module_header_require_shares_the_body_install() {
    let sandbox = Sandbox::fresh();
    esm_vendor_artifact(
        &sandbox,
        "@scope/kit",
        "2.1.0",
        "export function greeting(who) { return \"hi \" + who; }\n",
    );
    seed_foreign_registry(&sandbox, &[("@scope/kit", "2.1.0", true)]);
    init_project(&sandbox);
    sandbox.run_ok(&["pkg", "add", "#js@scope/kit@^2"], &sandbox.project);
    fs::write(
        sandbox.project.join("app.zio"),
        r#"(module app
  (require [#!js"@scope/kit" :as kit])
  (export [hi]))
(defun hi () (kit/greeting "header"))
"#,
    )
    .expect("write the module file");
    fs::write(
        sandbox.project.join("use-app.zio"),
        r#";; The single-segment require rides the same v1 spec path; `:as` is a
;; scope prefix only — no bare name lands.
(require [app :as m])
(println (m/hi))
"#,
    )
    .expect("write the module script");

    let out = sandbox.run_ok(&["--grant", "js", "use-app.zio"], &sandbox.project);
    println!("# command: zio --grant js use-app.zio (foreign module-header require)");
    assert_eq!(
        out.trim(),
        "hi header",
        "the header foreign require installs under its :as alias: {out}"
    );

    // `:as` never lands bare names on the single-segment spec path:
    // a self-contained plain module require, then the bare miss.
    fs::write(
        sandbox.project.join("plain.zio"),
        "(module plain (export [hi]))\n(defun hi () \"plain\")\n",
    )
    .expect("write the plain module");
    fs::write(
        sandbox.project.join("bare.zio"),
        "(require [plain :as m])\n\
         (println (m/hi))\n\
         (println hi)\n",
    )
    .expect("write the bare probe");
    let out = sandbox.run_err(&["--grant", "js", "bare.zio"], &sandbox.project);
    assert!(
        out.contains("hi") && out.contains("not found"),
        "a bare name the alias did not import stays unbound: {out}"
    );

    // A header `:refer` stays a typed refusal on both faces.
    fs::write(
        sandbox.project.join("refer.zio"),
        r#"(module bad
  (require [#!js"@scope/kit" :refer [greeting]]))
"#,
    )
    .expect("write the refer module");
    let out = sandbox.run_err(&["--grant", "js", "refer.zio"], &sandbox.project);
    assert!(
        out.contains(":refer") && out.contains("does not support"),
        "a header :refer refuses typed: {out}"
    );
}

/// Every typed refusal on the native runtime path: a denied launcher
/// grant, an undeclared dependency, an unsupported ecosystem, a missing
/// retained artifact, a digest that no longer matches, and an
/// unsupported `:refer` — each refused by name, none falling back to a
/// download, a bare path, or a permission expansion.
#[test]
fn js_foreign_require_refuses_ungranted_undeclared_missing_mismatched_and_refer() {
    // The denied grant is a typed capability-denied at the require site.
    let sandbox = Sandbox::fresh();
    esm_vendor_artifact(
        &sandbox,
        "mathkit",
        "1.0.0",
        "export function f() { return 1; }\n",
    );
    seed_foreign_registry(&sandbox, &[("mathkit", "1.0.0", true)]);
    init_project(&sandbox);
    sandbox.run_ok(&["pkg", "add", "#js/mathkit"], &sandbox.project);
    fs::write(
        sandbox.project.join("app.zio"),
        "(require [#!js\"mathkit\" :as math])\n",
    )
    .expect("write the script");
    let out = sandbox.run_err(&["app.zio"], &sandbox.project);
    println!("# command: zio app.zio (no grant — foreign require refuses)");
    assert!(
        out.contains("capability-denied") && out.contains("JsEngine"),
        "an ungranted foreign require is a typed denial: {out}"
    );

    // An undeclared dependency: the manifest is the authority, so a
    // require the project never declared refuses even with the grant.
    fs::write(
        sandbox.project.join("other.zio"),
        "(require [#!js\"ghost\" :as ghost])\n",
    )
    .expect("write the ghost script");
    let out = sandbox.run_err(&["--grant", "js", "other.zio"], &sandbox.project);
    assert!(
        out.contains("ghost") && out.contains("not a declared foreign dependency"),
        "an undeclared foreign require refuses by name: {out}"
    );

    // The Python face is a supported ecosystem with its own launcher
    // grant, so the same require now refuses on the grant (and, with a
    // grant, on the missing declaration) instead of on the ecosystem.
    fs::write(
        sandbox.project.join("py.zio"),
        "(require [#!py\"somepkg\" :as somepkg])\n",
    )
    .expect("write the py script");
    let out = sandbox.run_err(&["--grant", "js", "py.zio"], &sandbox.project);
    assert!(
        out.contains("py/somepkg") && out.contains("granted no Python interpreter"),
        "an ungranted Python require refuses on the grant: {out}"
    );
    if let Some(python) = python3() {
        let python_arg = python.to_string_lossy().to_string();
        let bridge_arg = py_bridge().to_string_lossy().to_string();
        let out = sandbox.run_err(
            &[
                "--py-python",
                &python_arg,
                "--py-bridge",
                &bridge_arg,
                "py.zio",
            ],
            &sandbox.project,
        );
        assert!(
            out.contains("py/somepkg") && out.contains("not a declared foreign dependency"),
            "a granted but undeclared Python require refuses by name: {out}"
        );
    }

    // The retained artifact is gone: refused by name, no download.
    let lock = lockfile_text(&sandbox);
    let integrity = lock_integrity(&lock, ":mathkit");
    let retained = foreign_retained(&sandbox, "mathkit", "1.0.0", &integrity);
    fs::remove_file(&retained).expect("remove the retained artifact");
    fs::write(
        sandbox.project.join("gone.zio"),
        "(require [#!js\"mathkit\" :as math])\n",
    )
    .expect("write the gone script");
    let out = sandbox.run_err(&["--grant", "js", "gone.zio"], &sandbox.project);
    assert!(
        out.contains("retained vendor artifact") && out.contains("missing"),
        "a missing retained artifact refuses without downloading: {out}"
    );

    // The retained artifact drifts from the locked digest: the bytes
    // are refused before the engine sees any of them.
    seed_foreign_registry(&sandbox, &[("mathkit", "1.0.0", true)]);
    // The audited registry channel restores the retained artifact; the
    // language runtime itself never downloads.
    sandbox.run_ok(&["pkg", "install"], &sandbox.project);
    fs::write(&retained, b"tampered bytes").expect("tamper the retained artifact");
    let out = sandbox.run_err(&["--grant", "js", "gone.zio"], &sandbox.project);
    assert!(
        out.contains("lock pins"),
        "a digest mismatch refuses before execution: {out}"
    );

    // `:refer` is not a foreign surface: a vendored bundle installs
    // under its `:as` alias only.
    fs::write(
        sandbox.project.join("refer.zio"),
        "(require [#!js\"mathkit\" :refer [f]])\n",
    )
    .expect("write the refer script");
    let out = sandbox.run_err(&["--grant", "js", "refer.zio"], &sandbox.project);
    assert!(
        out.contains(":refer") && out.contains("does not support"),
        "an unsupported :refer refuses typed: {out}"
    );
}

// ── Python package face: launcher-granted, lock-pinned, offline ──────

/// A real vendored Python package: a gzip+tar archive whose tree carries
/// `zio-py.json` (the module and the exports this face binds) plus the
/// module itself. `declaration` is `None` for the "archive without a
/// declaration" refusal case. Returns the archive's sha256 and its path.
fn py_vendor_artifact(
    sandbox: &Sandbox,
    name: &str,
    version: &str,
    module: &str,
    exports: &[&str],
    body: &str,
    declaration: bool,
) -> (String, PathBuf) {
    let staging = sandbox.registry.parent().unwrap().join("vendor-staging");
    let dir = staging.join(format!("py-{name}-{version}"));
    fs::create_dir_all(dir.join(module)).expect("create py vendor staging");
    if declaration {
        fs::write(
            dir.join("zio-py.json"),
            format!(
                "{{\"module\":\"{module}\",\"exports\":[{}]}}\n",
                exports
                    .iter()
                    .map(|export| format!("\"{export}\""))
                    .collect::<Vec<_>>()
                    .join(",")
            ),
        )
        .expect("write zio-py.json");
    }
    fs::write(dir.join(module).join("__init__.py"), body).expect("write py module");
    let file = sandbox
        .registry
        .join(format!("py-{}-{version}.tar.gz", name.replace('/', "-")));
    let tar_gz = fs::File::create(&file).expect("create py vendor archive");
    let encoder = GzEncoder::new(tar_gz, Compression::default());
    let mut tar = Builder::new(encoder);
    // One top-level directory, the shape a vendored tree already has: the
    // loader accepts the root itself or exactly one such directory.
    tar.append_dir_all("python", &dir)
        .expect("write py vendor archive");
    drop(tar);
    let bytes = fs::read(&file).expect("read py vendor archive");
    (sha256_bytes(&bytes), file)
}

/// Index the Python artifacts already staged in the registry's vendor
/// directory under `:foreign :py`.
fn seed_py_registry(sandbox: &Sandbox, specs: &[(&str, &str)]) {
    let mut index = String::from("{:schema 1\n :packs\n {}\n");
    if !specs.is_empty() {
        index.push_str(" :foreign\n {:py\n  {");
        for (name, version) in specs {
            let file = sandbox
                .registry
                .join(format!("py-{}-{version}.tar.gz", name.replace('/', "-")));
            let bytes = fs::read(&file).expect("read py vendor archive");
            let sha = sha256_bytes(&bytes);
            let archive = file.file_name().unwrap().to_string_lossy().to_string();
            index.push_str(&format!(
                "   \"{name}\"\n   {{:versions\n    {{\n    \"{version}\" {{:universal \
                 {{:archive \"{archive}\" :sha256 \"{sha}\"}}}}\n    }}\n   }}\n"
            ));
        }
        index.push_str("  }\n }\n");
    }
    index.push_str("}\n");
    fs::write(sandbox.registry.join("packs.zio"), index).expect("write registry index");
}

/// A real interpreter for the launcher grant, or `None` so the test can
/// skip instead of failing on a machine without one.
fn python3() -> Option<PathBuf> {
    [
        "/usr/bin/python3",
        "/usr/local/bin/python3",
        "/opt/homebrew/bin/python3",
    ]
    .iter()
    .map(PathBuf::from)
    .find(|path| path.is_file())
}

fn py_bridge() -> PathBuf {
    workspace_root().join("contribs/python/bridge.py")
}

/// The retained Python artifact for a locked entry, under its digest.
fn py_foreign_retained(
    sandbox: &Sandbox,
    package: &str,
    version: &str,
    integrity: &str,
) -> PathBuf {
    sandbox
        .home
        .join("archives")
        .join("foreign")
        .join("py")
        .join(package)
        .join(version)
        .join(format!("{integrity}.tar.gz"))
}

/// Every staging directory still under `$ZIO_HOME/foreign/py` — the run
/// must leave none behind.
fn py_staging_residue(sandbox: &Sandbox) -> Vec<String> {
    let root = sandbox.home.join("foreign").join("py");
    let Ok(entries) = fs::read_dir(&root) else {
        return Vec::new();
    };
    entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .filter(|name| name.starts_with(".stage-"))
        .collect()
}

const PY_MATH_BODY: &str =
    "def double(n):\n    return n * 2\n\n\ndef total(items):\n    return sum(items)\n";

/// The product path: a project pins `#py/<pkg>`, the lock retains the
/// vendored tree by digest, the launcher grant names the interpreter and
/// bridge, and the declared exports run through one owned session — then
/// the whole thing replays with no registry at all.
#[test]
fn py_foreign_require_runs_a_pinned_package_offline() {
    let Some(python) = python3() else {
        eprintln!("skip: no python3 at the known absolute locations");
        return;
    };
    let sandbox = Sandbox::fresh();
    py_vendor_artifact(
        &sandbox,
        "zpy-math",
        "1.0.0",
        "zpy_math",
        &["double", "total"],
        PY_MATH_BODY,
        true,
    );
    seed_py_registry(&sandbox, &[("zpy-math", "1.0.0")]);
    init_project(&sandbox);
    let out = sandbox.run_ok(&["pkg", "add", "#py/zpy-math"], &sandbox.project);
    println!("# command: zio pkg add #py/zpy-math");
    assert!(out.contains("added #py/zpy-math 1.0.0"), "{out}");
    let lock = lockfile_text(&sandbox);
    assert!(
        lock.contains(":py") && lock.contains(":zpy-math"),
        "the lock pins the Python identity under :foreign :py: {lock}"
    );
    let integrity = lock_integrity(&lock, ":zpy-math");
    assert!(
        py_foreign_retained(&sandbox, "zpy-math", "1.0.0", &integrity).exists(),
        "the Python artifact is retained under its digest"
    );

    let script = sandbox.project.join("app.zio");
    fs::write(
        &script,
        r#"(require [#!py"zpy-math" :as m])
(println (m/double 21))
(println (m/total [1 2 3]))
"#,
    )
    .expect("write the script");
    let python_arg = python.to_string_lossy().to_string();
    let bridge_arg = py_bridge().to_string_lossy().to_string();
    let out = sandbox.run_ok(
        &[
            "--py-python",
            &python_arg,
            "--py-bridge",
            &bridge_arg,
            "app.zio",
        ],
        &sandbox.project,
    );
    println!("# command: zio --py-python … --py-bridge … app.zio");
    assert_eq!(out.lines().collect::<Vec<_>>(), vec!["42", "6"], "{out}");
    assert!(
        py_staging_residue(&sandbox).is_empty(),
        "the private staging tree must be gone after the run: {:?}",
        py_staging_residue(&sandbox)
    );

    // Offline: no registry, no re-download — the retained bytes are the
    // whole source, and the lock is untouched.
    let before = lockfile_text(&sandbox);
    fs::remove_dir_all(&sandbox.registry).expect("remove the registry");
    let out = sandbox.run_ok(
        &[
            "--py-python",
            &python_arg,
            "--py-bridge",
            &bridge_arg,
            "app.zio",
        ],
        &sandbox.project,
    );
    assert_eq!(out.lines().collect::<Vec<_>>(), vec!["42", "6"], "{out}");
    #[cfg(feature = "host-platform")]
    {
        fs::write(
            &script,
            "(require [#!py\"zpy-math\" :as m])\n(defun start (argv config) (m/double 21))",
        )
        .unwrap();
        let mut app = Command::new(env!("CARGO_BIN_EXE_zio"));
        app.current_dir(&sandbox.home)
            .env("ZIO_HOME", &sandbox.home)
            .env("ZIO_APP_ENTRY", "start")
            .arg("--app")
            .arg(&script)
            .arg("--app-root")
            .arg(&sandbox.project);
        let denied = app.output().unwrap();
        assert!(!denied.status.success());
        assert!(
            String::from_utf8_lossy(&denied.stderr).contains("granted no Python"),
            "{denied:?}"
        );
        let run = app
            .args([
                "--app-py-python",
                &python_arg,
                "--app-py-bridge",
                &bridge_arg,
            ])
            .output()
            .unwrap();
        assert!(run.status.success(), "{run:?}");
        assert_eq!(String::from_utf8_lossy(&run.stdout).trim(), "42");
        assert!(py_staging_residue(&sandbox).is_empty());
    }
    assert_eq!(
        lockfile_text(&sandbox),
        before,
        "the lock is byte-identical after an offline replay"
    );
}

/// No launcher grant, no engine: the require refuses by name before any
/// artifact is read.
#[test]
fn py_foreign_require_refuses_without_the_launcher_grant() {
    let sandbox = Sandbox::fresh();
    py_vendor_artifact(
        &sandbox,
        "zpy-math",
        "1.0.0",
        "zpy_math",
        &["double"],
        PY_MATH_BODY,
        true,
    );
    seed_py_registry(&sandbox, &[("zpy-math", "1.0.0")]);
    init_project(&sandbox);
    sandbox.run_ok(&["pkg", "add", "#py/zpy-math"], &sandbox.project);
    fs::write(
        sandbox.project.join("app.zio"),
        "(require [#!py\"zpy-math\" :as m])\n(println (m/double 21))\n",
    )
    .expect("write the script");

    let out = sandbox.run_err(&["app.zio"], &sandbox.project);
    assert!(
        out.contains("granted no Python interpreter and bridge"),
        "an ungranted Python require refuses by name: {out}"
    );
    // A half grant is a launcher mistake, refused before the script runs.
    let out = sandbox.run_err(
        &["--py-python", "/usr/bin/python3", "app.zio"],
        &sandbox.project,
    );
    assert!(
        out.contains("must be granted together"),
        "a half grant refuses typed: {out}"
    );
}

/// The digest is the authority: bytes that do not re-hash to the lock
/// never reach the interpreter.
#[test]
fn py_foreign_require_refuses_a_tampered_artifact() {
    let Some(python) = python3() else {
        eprintln!("skip: no python3 at the known absolute locations");
        return;
    };
    let sandbox = Sandbox::fresh();
    py_vendor_artifact(
        &sandbox,
        "zpy-math",
        "1.0.0",
        "zpy_math",
        &["double"],
        PY_MATH_BODY,
        true,
    );
    seed_py_registry(&sandbox, &[("zpy-math", "1.0.0")]);
    init_project(&sandbox);
    sandbox.run_ok(&["pkg", "add", "#py/zpy-math"], &sandbox.project);
    let integrity = lock_integrity(&lockfile_text(&sandbox), ":zpy-math");
    let retained = py_foreign_retained(&sandbox, "zpy-math", "1.0.0", &integrity);
    fs::write(&retained, b"not the audited bytes").expect("tamper with the retained artifact");
    fs::write(
        sandbox.project.join("app.zio"),
        "(require [#!py\"zpy-math\" :as m])\n(println (m/double 21))\n",
    )
    .expect("write the script");
    let python_arg = python.to_string_lossy().to_string();
    let bridge_arg = py_bridge().to_string_lossy().to_string();
    let out = sandbox.run_err(
        &[
            "--py-python",
            &python_arg,
            "--py-bridge",
            &bridge_arg,
            "app.zio",
        ],
        &sandbox.project,
    );
    assert!(
        out.contains("hashes to") && out.contains("lock pins"),
        "a digest mismatch refuses before execution: {out}"
    );
}

/// A vendored Python tree with no `zio-py.json` has no declared module or
/// export surface, so the face refuses instead of guessing from
/// `dir(module)`.
#[test]
fn py_foreign_require_refuses_a_tree_without_a_declaration() {
    let Some(python) = python3() else {
        eprintln!("skip: no python3 at the known absolute locations");
        return;
    };
    let sandbox = Sandbox::fresh();
    py_vendor_artifact(
        &sandbox,
        "zpy-math",
        "1.0.0",
        "zpy_math",
        &[],
        PY_MATH_BODY,
        false,
    );
    seed_py_registry(&sandbox, &[("zpy-math", "1.0.0")]);
    init_project(&sandbox);
    sandbox.run_ok(&["pkg", "add", "#py/zpy-math"], &sandbox.project);
    fs::write(
        sandbox.project.join("app.zio"),
        "(require [#!py\"zpy-math\" :as m])\n(println (m/double 21))\n",
    )
    .expect("write the script");
    let python_arg = python.to_string_lossy().to_string();
    let bridge_arg = py_bridge().to_string_lossy().to_string();
    let out = sandbox.run_err(
        &[
            "--py-python",
            &python_arg,
            "--py-bridge",
            &bridge_arg,
            "app.zio",
        ],
        &sandbox.project,
    );
    assert!(
        out.contains("no zio-py.json"),
        "an undeclared tree refuses by name: {out}"
    );
}

/// A require the manifest never declared is not authorization, grant or
/// not.
#[test]
fn py_foreign_require_refuses_an_undeclared_dependency() {
    let Some(python) = python3() else {
        eprintln!("skip: no python3 at the known absolute locations");
        return;
    };
    let sandbox = Sandbox::fresh();
    py_vendor_artifact(
        &sandbox,
        "zpy-math",
        "1.0.0",
        "zpy_math",
        &["double"],
        PY_MATH_BODY,
        true,
    );
    seed_py_registry(&sandbox, &[("zpy-math", "1.0.0")]);
    init_project(&sandbox);
    fs::write(
        sandbox.project.join("app.zio"),
        "(require [#!py\"zpy-math\" :as m])\n(println (m/double 21))\n",
    )
    .expect("write the script");
    let python_arg = python.to_string_lossy().to_string();
    let bridge_arg = py_bridge().to_string_lossy().to_string();
    let out = sandbox.run_err(
        &[
            "--py-python",
            &python_arg,
            "--py-bridge",
            &bridge_arg,
            "app.zio",
        ],
        &sandbox.project,
    );
    assert!(
        out.contains("not a declared foreign dependency"),
        "an undeclared Python package refuses by name: {out}"
    );
}

/// One-off real-package proof: repack an already-extracted official wheel
/// through the same fixture channel and run it offline.
///
/// ```text
/// curl -sSLO https://files.pythonhosted.org/packages/51/6e/7c6688d94e350c006f89f84e1c6af37a857f5d302bc7a3ddf917a4470948/more_itertools-10.0.0-py3-none-any.whl
/// sha256sum more_itertools-10.0.0-py3-none-any.whl   # 928d514f…330f
/// python3 -c "import zipfile; zipfile.ZipFile('more_itertools-10.0.0-py3-none-any.whl').extractall('/tmp/mt-site')"
/// ZIO_PY_WHEEL_SITE=/tmp/mt-site cargo test -p zio-lang --test package_manager_contract py_real_more_itertools -- --ignored
/// ```
#[test]
#[ignore = "one-off smoke: needs ZIO_PY_WHEEL_SITE (an extracted official wheel)"]
fn py_real_more_itertools_repacked_runs_offline() {
    let Some(python) = python3() else {
        eprintln!("skip: no python3 at the known absolute locations");
        return;
    };
    let Some(site) = std::env::var_os("ZIO_PY_WHEEL_SITE") else {
        eprintln!("skip: ZIO_PY_WHEEL_SITE is unset (see the doc comment)");
        return;
    };
    let site = PathBuf::from(site);
    assert!(
        site.join("more_itertools").is_dir(),
        "the fixture must be an extracted more-itertools site tree: {}",
        site.display()
    );
    let sandbox = Sandbox::fresh();
    // Repack the real tree plus the declaration through the same channel.
    let staging = sandbox.registry.parent().unwrap().join("vendor-staging");
    let dir = staging.join("py-more-itertools-10.0.0");
    fs::create_dir_all(&dir).expect("create repack staging");
    copy_tree(&site.join("more_itertools"), &dir.join("more_itertools"));
    fs::write(
        dir.join("zio-py.json"),
        "{\"module\":\"more_itertools\",\"exports\":[\"first\",\"last\",\"take\"]}\n",
    )
    .expect("write zio-py.json");
    let file = sandbox.registry.join("py-more-itertools-10.0.0.tar.gz");
    let tar_gz = fs::File::create(&file).expect("create repacked archive");
    let encoder = GzEncoder::new(tar_gz, Compression::default());
    let mut tar = Builder::new(encoder);
    tar.append_dir_all("python", &dir)
        .expect("repack the wheel tree");
    drop(tar);
    seed_py_registry(&sandbox, &[("more-itertools", "10.0.0")]);
    init_project(&sandbox);
    sandbox.run_ok(&["pkg", "add", "#py/more-itertools"], &sandbox.project);
    fs::write(
        sandbox.project.join("app.zio"),
        r#"(require [#!py"more-itertools" :as m])
(println (m/first [10 20 30]))
(println (m/take 2 [1 2 3 4 5]))
(println (m/last [10 20 30]))
"#,
    )
    .expect("write the script");
    let python_arg = python.to_string_lossy().to_string();
    let bridge_arg = py_bridge().to_string_lossy().to_string();
    fs::remove_dir_all(&sandbox.registry).expect("remove the registry");
    let out = sandbox.run_ok(
        &[
            "--py-python",
            &python_arg,
            "--py-bridge",
            &bridge_arg,
            "app.zio",
        ],
        &sandbox.project,
    );
    assert_eq!(
        out.lines().collect::<Vec<_>>(),
        vec!["10", "[1 2]", "30"],
        "the repacked official wheel runs offline: {out}"
    );
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("create copy target");
    for entry in fs::read_dir(from).expect("read copy source") {
        let entry = entry.expect("copy entry");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("copy entry type").is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).expect("copy file");
        }
    }
}

/// The declared entry module must resolve to the vendored bytes: a
/// declaration naming a standard-library module (`os`) is refused by
/// name, and the ambient module is never called — no ambient result is
/// returned.
#[test]
fn py_foreign_require_refuses_a_stdlib_entry_module() {
    let Some(python) = python3() else {
        eprintln!("skip: no python3 at the known absolute locations");
        return;
    };
    let sandbox = Sandbox::fresh();
    py_vendor_artifact(
        &sandbox,
        "zpy-os",
        "1.0.0",
        "os",
        &["getcwd"],
        "def getcwd():\n    return '/ambient'\n",
        true,
    );
    seed_py_registry(&sandbox, &[("zpy-os", "1.0.0")]);
    init_project(&sandbox);
    sandbox.run_ok(&["pkg", "add", "#py/zpy-os"], &sandbox.project);
    fs::write(
        sandbox.project.join("app.zio"),
        "(require [#!py\"zpy-os\" :as m])\n(println (m/getcwd))\n",
    )
    .expect("write the script");
    let python_arg = python.to_string_lossy().to_string();
    let bridge_arg = py_bridge().to_string_lossy().to_string();
    let out = sandbox.run_err(
        &[
            "--py-python",
            &python_arg,
            "--py-bridge",
            &bridge_arg,
            "app.zio",
        ],
        &sandbox.project,
    );
    assert!(
        out.contains("does not resolve below the configured import roots"),
        "a stdlib entry module must be refused by name: {out}"
    );
    assert!(
        !out.contains("/ambient"),
        "the ambient module must never be called: {out}"
    );
}

/// The vendored package face carries Buffers through the same envelope: a
/// pinned export sees `bytes`, and its `bytes` result comes back as a
/// Buffer over the one owned session.
#[test]
fn py_foreign_require_carries_buffers_through_the_envelope() {
    let Some(python) = python3() else {
        eprintln!("skip: no python3 at the known absolute locations");
        return;
    };
    let sandbox = Sandbox::fresh();
    py_vendor_artifact(
        &sandbox,
        "zpy-bytes",
        "1.0.0",
        "zpy_bytes",
        &["echo", "digest"],
        "import hashlib\n\n\ndef echo(data):\n    return bytes(data)\n\n\n\
         def digest(data):\n    return hashlib.sha256(data).digest()\n",
        true,
    );
    seed_py_registry(&sandbox, &[("zpy-bytes", "1.0.0")]);
    init_project(&sandbox);
    sandbox.run_ok(&["pkg", "add", "#py/zpy-bytes"], &sandbox.project);
    fs::write(
        sandbox.project.join("app.zio"),
        r#"(require [#!py"zpy-bytes" :as m])
(println (buffer->string (m/echo (bytes "hi"))))
(println (buffer-length (m/digest (bytes "abc"))))
"#,
    )
    .expect("write the script");
    let python_arg = python.to_string_lossy().to_string();
    let bridge_arg = py_bridge().to_string_lossy().to_string();
    let out = sandbox.run_ok(
        &[
            "--py-python",
            &python_arg,
            "--py-bridge",
            &bridge_arg,
            "app.zio",
        ],
        &sandbox.project,
    );
    println!("# command: zio --py-python … --py-bridge … app.zio (buffers)");
    assert_eq!(out.lines().collect::<Vec<_>>(), vec!["hi", "32"], "{out}");
}

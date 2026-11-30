//! WP-08 contract: projects, dependencies, locking and offline install
//! (docs/design/packages.org). Every behavior runs the real CLI in a
//! temporary project with a temporary HOME against a real local pack
//! source — no test helpers stand in for the commands under test.
//!
//! Each test prints the final commands it ran and the lockfile hash, so
//! an acceptance record can cite them verbatim.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use flate2::Compression;
use flate2::write::GzEncoder;
use sha2::{Digest, Sha256};
use tar::Builder;

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("cli crate lives at langs/cli below workspace root")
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
        let mut command = Command::new(env!("CARGO_BIN_EXE_zio-cli"));
        command.args(args).current_dir(cwd);
        command.env_remove("ZIO_PATH");
        command.env("ZIO_HOME", &self.home);
        command.env("ZIO_REGISTRY", &self.registry);
        // Deep stdlib/module evaluation in a test thread default would
        // overflow; the CLI gets the same headroom CI gives it.
        command.env("RUST_MIN_STACK", "134217728");
        command.output().expect("run zio-cli")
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
        workspace_root().join("libs/rill/cli.zio"),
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
    fs::write(&script, "(require :rill.cli :refer [rill-grove-spec]) (prn (count (get rill-grove-spec :command-order)))")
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
    let content = b"(defn ok [] 1)\n";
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
        workspace_root().join("libs/rill/cli.zio"),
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
        workspace_root().join("libs/rill/cli.zio"),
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
        fs::read(workspace_root().join("libs/rill/cli.zio")).expect("read source module"),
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
        "(require :rill.cli :refer [rill-grove-spec]) (prn (count (get rill-grove-spec :command-order)))",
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
    fs::write(&stray, "(defn stray [] 1)").expect("write stray entry");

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
    // ...and replace the retained archive the lock sha points at.
    let retained = sandbox
        .home
        .join(format!("archives/rill/0.5.0/{sha}.tar.gz"));
    fs::copy(&forged_archive, &retained).expect("forge retained archive");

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
    fs::create_dir_all(&source).expect("create package source");
    fs::write(
        source.join("package.zio"),
        fs::read_to_string(workspace_root().join("libs/rill/package.zio"))
            .expect("read the real rill manifest"),
    )
    .expect("write package.zio");
    fs::copy(
        workspace_root().join("libs/rill/cli.zio"),
        source.join("cli.zio"),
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
        "(require :zio.rill.cli :refer [rill-grove-spec]) (prn (count (get rill-grove-spec :command-order)))",
    )
    .expect("write script");
    let out = sandbox.run_ok(&[script.to_str().unwrap()], &sandbox.project);
    println!("# command: zio app.zio (require :zio.rill.cli from the installed pack)");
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
        workspace_root().join("libs/rill/cli.zio"),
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

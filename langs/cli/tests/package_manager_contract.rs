//! WP-08 contract: projects, dependencies, locking and offline install
//! (docs/design/packages.org). Every behavior runs the real CLI in a
//! temporary project with a temporary HOME against a real local pack
//! source — no test helpers stand in for the commands under test.
//!
//! Each test prints the final commands it ran and the lockfile hash, so
//! an acceptance record can cite them verbatim.

use std::fs;
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;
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
    let perms = fs::Permissions::from_mode(0o755);
    fs::set_permissions(&stub, perms).expect("make stub executable");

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
        error.contains("zio pkg add mcp"),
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

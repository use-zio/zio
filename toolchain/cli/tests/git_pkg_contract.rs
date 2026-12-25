//! Wave 5 contract: Go-style full-domain Git-source package management
//! (`package.zio` + `zio.lock` schema 3 + content-addressed cache + alias
//! module resolution + `std/*` bundle tree-shaking + Phase 1 read-only registry).
//!
//! Every test runs the real `zio` binary against a hermetic local Git
//! repository (via `ZIO_GIT_MIRROR`) and an isolated `ZIO_HOME`, with zero
//! network access.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("zio-lang lives at toolchain/cli below workspace root")
        .to_path_buf()
}

struct GitSandbox {
    root: PathBuf,
    project: PathBuf,
    home: PathBuf,
    mirror_repo: PathBuf,
}

impl GitSandbox {
    fn fresh() -> Self {
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let root = std::env::temp_dir().join(format!(
            "zio-git-pkg-contract-{}-{}",
            std::process::id(),
            id
        ));
        let _ = fs::remove_dir_all(&root);
        let project = root.join("project");
        let home = root.join("home");
        let mirror_repo = root.join("mirror-zio");
        fs::create_dir_all(&project).expect("create project");
        fs::create_dir_all(&home).expect("create home");
        fs::create_dir_all(&mirror_repo).expect("create mirror");
        GitSandbox {
            root,
            project,
            home,
            mirror_repo,
        }
    }

    /// Seed a real local Git repository containing `libs/rill/{package.zio, src/cli.zio}`
    /// tagged `libs/rill/v0.5.0`.
    fn seed_rill_git_repo(&self) {
        let rill_dir = self.mirror_repo.join("libs/rill/src");
        fs::create_dir_all(&rill_dir).expect("create rill src");
        fs::copy(
            workspace_root().join("libs/rill/package.zio"),
            self.mirror_repo.join("libs/rill/package.zio"),
        )
        .expect("copy rill package.zio");
        fs::copy(
            workspace_root().join("libs/rill/src/cli.zio"),
            rill_dir.join("cli.zio"),
        )
        .expect("copy rill cli.zio");

        for args in [
            &["init", "-b", "main"][..],
            &["config", "user.email", "test@zio.invalid"][..],
            &["config", "user.name", "Zio Test"][..],
            &["add", "."][..],
            &["commit", "-m", "initial rill"][..],
            &["tag", "libs/rill/v0.5.0"][..],
        ] {
            let status = Command::new("git")
                .args(args)
                .current_dir(&self.mirror_repo)
                .status()
                .expect("run git");
            assert!(status.success(), "git {:?} failed", args);
        }
    }

    fn run(&self, args: &[&str], cwd: &Path) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_zio"));
        cmd.args(args).current_dir(cwd);
        cmd.env_remove("ZIO_PATH");
        cmd.env("ZIO_HOME", &self.home);
        cmd.env(
            "ZIO_GIT_MIRROR",
            format!("github.com/use-zio/zio={}", self.mirror_repo.display()),
        );
        cmd.env("RUST_MIN_STACK", "134217728");
        cmd.output().expect("run zio")
    }

    fn run_ok(&self, args: &[&str], cwd: &Path) -> String {
        let output = self.run(args, cwd);
        assert!(
            output.status.success(),
            "command {:?} failed:\nstdout: {}\nstderr: {}",
            args,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).to_string()
    }

    fn run_err(&self, args: &[&str], cwd: &Path) -> String {
        let output = self.run(args, cwd);
        assert!(
            !output.status.success(),
            "command {:?} unexpectedly succeeded:\nstdout: {}",
            args,
            String::from_utf8_lossy(&output.stdout)
        );
        format!(
            "{}{}",
            String::from_utf8_lossy(&output.stderr),
            String::from_utf8_lossy(&output.stdout)
        )
    }
}

impl Drop for GitSandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn git_source_init_add_run_verify_and_tamper_refusal() {
    let sb = GitSandbox::fresh();
    sb.seed_rill_git_repo();

    // 1. Initialize a clean package.zio project with a full-domain package ID.
    let init_out = sb.run_ok(
        &["pkg", "init", "--name", "github.com/acme/demo"],
        &sb.project,
    );
    assert!(init_out.contains("package.zio"), "init output: {init_out}");
    assert!(sb.project.join("package.zio").is_file());
    assert!(!sb.project.join("zio.pkg").exists());

    // 2. Add a monorepo-subdir Git dependency mapped to clean local alias `rill`.
    let add_out = sb.run_ok(
        &[
            "pkg",
            "add",
            "rill",
            "github.com/use-zio/zio/libs/rill@v0.5.0",
        ],
        &sb.project,
    );
    assert!(
        add_out.contains("added rill -> github.com/use-zio/zio/libs/rill"),
        "{add_out}"
    );

    let manifest = fs::read_to_string(sb.project.join("package.zio")).expect("read package.zio");
    assert!(
        manifest.contains("(dep rill \"github.com/use-zio/zio/libs/rill\" \"libs/rill/v0.5.0\")"),
        "unexpected package.zio:\n{manifest}"
    );
    let lock = fs::read_to_string(sb.project.join("zio.lock")).expect("read zio.lock");
    assert!(lock.contains(":schema 3"), "lock must be schema 3:\n{lock}");
    assert!(
        lock.contains(":tree-sha256"),
        "lock must pin tree-sha256:\n{lock}"
    );
    assert!(lock.contains(":commit"), "lock must pin commit:\n{lock}");
    assert!(
        lock.contains(":root {\"rill\" \"github.com/use-zio/zio/libs/rill@0\"}"),
        "lock must record root alias:\n{lock}"
    );

    // 3. Source code imports `rill/cli` with ZERO domain names and ZERO --lib-dir.
    let script = sb.project.join("main.zio");
    fs::write(
        &script,
        r#"(require [rill/cli :as cli])
(def spec {:name "demo"
           :options [{:name "verbose" :key :verbose :short "v" :type :flag}]
           :positionals true})
(def parsed (cli/rill-parse spec ["-v" "world"]))
(println (get (get parsed :options) :verbose) (get (get parsed :args) 0))
"#,
    )
    .expect("write main.zio");

    let run_out = sb.run_ok(&["main.zio"], &sb.project);
    assert_eq!(run_out.trim(), "true world");

    // 4. Frozen offline install & offline verify succeed cleanly from cache.
    let frozen_out = sb.run_ok(&["pkg", "install", "--offline", "--frozen"], &sb.project);
    assert!(
        frozen_out.contains("frozen install verified"),
        "{frozen_out}"
    );
    let verify_out = sb.run_ok(&["pkg", "verify", "--offline"], &sb.project);
    assert!(verify_out.contains(": ok"), "{verify_out}");

    // 5. Tampering with a cached file causes both `pkg verify` and running the script to fail closed.
    let cache_root = sb.home.join("cache/pkg");
    let tree_dir = fs::read_dir(&cache_root)
        .expect("read cache dir")
        .flatten()
        .map(|e| e.path())
        .find(|p| p.is_dir())
        .expect("cached tree dir exists");
    let cached_cli = tree_dir.join("src/cli.zio");
    let orig = fs::read_to_string(&cached_cli).expect("read cached cli.zio");
    fs::write(&cached_cli, format!("{orig}\n;; tampered\n")).expect("tamper cached cli.zio");

    let verify_err = sb.run_err(&["pkg", "verify", "--offline"], &sb.project);
    assert!(
        verify_err.contains("integrity mismatch"),
        "expected integrity mismatch on verify, got:\n{verify_err}"
    );
    let run_err = sb.run_err(&["main.zio"], &sb.project);
    assert!(
        run_err.contains("integrity mismatch"),
        "expected integrity mismatch on run, got:\n{run_err}"
    );

    // Restore file and verify remove cleans up package.zio & zio.lock cleanly.
    fs::write(&cached_cli, orig).expect("restore cached cli.zio");
    let rm_out = sb.run_ok(&["pkg", "remove", "rill"], &sb.project);
    assert!(rm_out.contains("removed rill"), "{rm_out}");
    let manifest_after =
        fs::read_to_string(sb.project.join("package.zio")).expect("read package.zio");
    assert!(
        !manifest_after.contains("(dep rill "),
        "dep not removed:\n{manifest_after}"
    );
}

#[test]
fn std_partial_import_tree_shakes_unused_stdlib_modules() {
    let sb = GitSandbox::fresh();
    let app = sb.project.join("app.zio");
    let out_bin = sb.project.join("app-bin");
    fs::write(
        &app,
        r#"(require [std/json :as json])
(println (json/json-stringify {:ok true}))
"#,
    )
    .expect("write app.zio");

    let build_out = sb.run_ok(
        &[
            "build",
            app.to_str().unwrap(),
            "--target",
            "native",
            "-o",
            out_bin.to_str().unwrap(),
        ],
        &workspace_root(),
    );
    assert!(out_bin.is_file(), "bundle was not produced: {build_out}");

    // Run standalone binary with stripped environment & no checkout.
    let run = Command::new(&out_bin)
        .current_dir(&sb.project)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .output()
        .expect("run standalone bundled app");
    assert!(
        run.status.success(),
        "bundled app failed: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&run.stdout).trim(), "{\"ok\":true}");

    // Verify the appended bundle payload (excluding the host runtime ELF) contains
    // std/json and tree-shook unused stdlib modules (std/http, std/io, std/proc).
    let raw = fs::read(&out_bin).expect("read native bundle");
    let payload = zio_core::bundle::read_payload_bytes(&raw)
        .expect("parse bundle payload")
        .expect("native bundle must carry an appended payload");
    let text = String::from_utf8_lossy(&payload);
    assert!(
        text.contains("std/json") || text.contains("std.json"),
        "bundle payload must include required std/json module"
    );
    assert!(
        !text.contains("std/http") && !text.contains("std.http"),
        "unused std/http must be tree-shaken out of bundle payload"
    );
    assert!(
        !text.contains("std/io") && !text.contains("std.io"),
        "unused std/io must be tree-shaken out of bundle payload"
    );
    assert!(
        !text.contains("std/proc") && !text.contains("std.proc"),
        "unused std/proc must be tree-shaken out of bundle payload"
    );
}

#[test]
fn registry_v1_search_queries_packages_zio_index() {
    let sb = GitSandbox::fresh();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_zio"));
    cmd.args(["pkg", "search", "orm"])
        .current_dir(&sb.project)
        .env("ZIO_HOME", &sb.home)
        .env(
            "ZIO_REGISTRY",
            workspace_root().join("apps/registry/packages.zio"),
        )
        .env("RUST_MIN_STACK", "134217728");
    let out = cmd.output().expect("run zio pkg search");
    assert!(
        out.status.success(),
        "pkg search failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("github.com/use-zio/zio/libs/zdb"),
        "expected zdb in search output:\n{stdout}"
    );
}

#[test]
fn git_source_transitive_deps_list_update_and_remove() {
    let sb = GitSandbox::fresh();

    // Seed a local mirror repo containing two packages: `libs/pkgb` (leaf) and `libs/pkga` -> `libs/pkgb`.
    let pkgb_src = sb.mirror_repo.join("libs/pkgb/src");
    let pkga_src = sb.mirror_repo.join("libs/pkga/src");
    fs::create_dir_all(&pkgb_src).expect("create pkgb src");
    fs::create_dir_all(&pkga_src).expect("create pkga src");

    fs::write(
        sb.mirror_repo.join("libs/pkgb/package.zio"),
        "(package github.com/use-zio/zio/libs/pkgb\n  (version \"1.0.0\")\n  (edition 1)\n  (kind :lib)\n  (runtime \">=0.1 <1.0\"))\n",
    )
    .expect("write pkgb package.zio");
    fs::write(
        pkgb_src.join("core.zio"),
        "(module pkgb/core (export [answer]))\n(defun answer () 42)\n",
    )
    .expect("write pkgb core.zio");

    fs::write(
        sb.mirror_repo.join("libs/pkga/package.zio"),
        "(package github.com/use-zio/zio/libs/pkga\n  (version \"1.0.0\")\n  (edition 1)\n  (kind :lib)\n  (runtime \">=0.1 <1.0\")\n  (dep pkgb \"github.com/use-zio/zio/libs/pkgb\" \"v1.0.0\"))\n",
    )
    .expect("write pkga package.zio");
    fs::write(
        pkga_src.join("core.zio"),
        "(module pkga/core (export [hello]))\n(defun hello () \"v1\")\n",
    )
    .expect("write pkga core.zio");

    for args in [
        &["init", "-b", "main"][..],
        &["config", "user.email", "test@zio.invalid"][..],
        &["config", "user.name", "Zio Test"][..],
        &["add", "."][..],
        &["commit", "-m", "initial pkga and pkgb"][..],
        &["tag", "libs/pkgb/v1.0.0"][..],
        &["tag", "libs/pkga/v1.0.0"][..],
    ] {
        let status = Command::new("git")
            .args(args)
            .current_dir(&sb.mirror_repo)
            .status()
            .expect("run git");
        assert!(status.success(), "git {:?} failed", args);
    }

    sb.run_ok(
        &["pkg", "init", "--name", "github.com/acme/app"],
        &sb.project,
    );

    // Add pkga tracking `main`; pkgb must be resolved transitively.
    sb.run_ok(
        &[
            "pkg",
            "add",
            "pkga",
            "github.com/use-zio/zio/libs/pkga@main",
        ],
        &sb.project,
    );
    let lock_v1 = fs::read_to_string(sb.project.join("zio.lock")).expect("read zio.lock");
    assert!(
        lock_v1.contains("github.com/use-zio/zio/libs/pkga@1"),
        "lock missing pkga:\n{lock_v1}"
    );
    assert!(
        lock_v1.contains("github.com/use-zio/zio/libs/pkgb@1"),
        "lock missing transitive pkgb:\n{lock_v1}"
    );
    assert!(
        lock_v1.contains(":deps {\"pkgb\" \"github.com/use-zio/zio/libs/pkgb@1\"}"),
        "lock missing :deps edge:\n{lock_v1}"
    );

    // `zio pkg list` shows direct and transitive deps.
    let list_out = sb.run_ok(&["pkg", "list"], &sb.project);
    assert!(list_out.contains("pkga"), "list missing pkga:\n{list_out}");
    assert!(
        list_out.contains("(transitive)"),
        "list missing transitive marker:\n{list_out}"
    );

    // Commit a change to pkga on `main` and run `zio pkg update`.
    fs::write(
        pkga_src.join("core.zio"),
        "(module pkga/core (export [hello]))\n(defun hello () \"v2\")\n",
    )
    .expect("update pkga core.zio");
    for args in [
        &["add", "."][..],
        &["commit", "-m", "update pkga to v2"][..],
    ] {
        let status = Command::new("git")
            .args(args)
            .current_dir(&sb.mirror_repo)
            .status()
            .expect("run git");
        assert!(status.success(), "git {:?} failed", args);
    }

    let update_out = sb.run_ok(&["pkg", "update"], &sb.project);
    assert!(
        update_out.contains("updated github.com/use-zio/zio/libs/pkga@1"),
        "expected pkga update:\n{update_out}"
    );
    let lock_v2 = fs::read_to_string(sb.project.join("zio.lock")).expect("read updated zio.lock");
    assert_ne!(
        lock_v1, lock_v2,
        "zio.lock should record new commit/tree-sha256"
    );

    // Removing pkga must also prune the now-unreachable transitive pkgb.
    sb.run_ok(&["pkg", "remove", "pkga"], &sb.project);
    let lock_after_rm = fs::read_to_string(sb.project.join("zio.lock")).expect("read zio.lock");
    assert!(
        !lock_after_rm.contains("libs/pkgb"),
        "unreachable transitive dep was not pruned:\n{lock_after_rm}"
    );
}

#[test]
fn git_source_schema3_foreign_deps_verify_list_tamper_and_require_gate() {
    use sha2::{Digest, Sha256};

    let sb = GitSandbox::fresh();

    // Create a pure v3 `package.zio` declaring both `#py/demo` and `package/js lodash-es`
    // (no legacy `zio.pkg` anywhere in the project).
    fs::write(
        sb.project.join("package.zio"),
        r##"(package github.com/acme/foreign-app
  (version "0.1.0")
  (edition 1)
  (kind :app)
  (runtime ">=0.1 <1.0")
  (dep demo "#py/demo" "^1.0.0")
  (package/js lodash-es "^4.17.21"))
"##,
    )
    .expect("write package.zio");
    assert!(!sb.project.join("zio.pkg").exists());

    // Seed two retained foreign `.tar.gz` artifacts in `$ZIO_HOME/archives/foreign/...`.
    let py_bytes = b"fake-py-demo-tar-gz-payload";
    let py_sha = format!("{:x}", Sha256::digest(py_bytes));
    let py_archive = sb
        .home
        .join("archives/foreign/py/demo/1.0.0")
        .join(format!("{py_sha}.tar.gz"));
    fs::create_dir_all(py_archive.parent().unwrap()).expect("mkdir py archive");
    fs::write(&py_archive, py_bytes).expect("write py archive");

    let js_bytes = b"fake-js-lodash-tar-gz-payload";
    let js_sha = format!("{:x}", Sha256::digest(js_bytes));
    let js_archive = sb
        .home
        .join("archives/foreign/js/lodash-es/4.17.21")
        .join(format!("{js_sha}.tar.gz"));
    fs::create_dir_all(js_archive.parent().unwrap()).expect("mkdir js archive");
    fs::write(&js_archive, js_bytes).expect("write js archive");

    // Write a schema-3 `zio.lock` pinning `:foreign`.
    fs::write(
        sb.project.join("zio.lock"),
        format!(
            "{{:schema 3\n :edition 1\n :roots {{}}\n :packages {{}}\n :foreign {{\"js\" {{\"lodash-es\" {{:version \"4.17.21\" :integrity \"{js_sha}\"}}}}\n           \"py\" {{\"demo\" {{:version \"1.0.0\" :integrity \"{py_sha}\"}}}}}}}}\n"
        ),
    )
    .expect("write schema-3 zio.lock");

    // `zio pkg verify --offline` and `zio pkg install --offline --frozen` succeed.
    let verify_out = sb.run_ok(&["pkg", "verify", "--offline"], &sb.project);
    assert!(
        verify_out.contains("foreign js/lodash-es 4.17.21: ok")
            && verify_out.contains("foreign py/demo 1.0.0: ok"),
        "expected foreign verify ok output:\n{verify_out}"
    );
    sb.run_ok(&["pkg", "install", "--offline", "--frozen"], &sb.project);

    // `zio pkg list` displays the schema-3 `:foreign` pins.
    let list_out = sb.run_ok(&["pkg", "list"], &sb.project);
    assert!(
        list_out.contains("#py/demo") && list_out.contains("1.0.0"),
        "list missing #py/demo:\n{list_out}"
    );
    assert!(
        list_out.contains("#js/lodash-es") && list_out.contains("4.17.21"),
        "list missing #js/lodash-es:\n{list_out}"
    );

    // Runtime `(require [#!py"demo" :as demo])` passes `package.zio` + schema-3 `zio.lock`
    // verification and reaches the Python launcher grant gate (`--py-python` / `--py-bridge`).
    let main_zio = sb.project.join("main.zio");
    fs::write(
        &main_zio,
        "(require [#!py\"demo\" :as demo])\n(println :ok)\n",
    )
    .expect("write main.zio");
    let run_err = sb.run_err(&[main_zio.to_str().unwrap()], &sb.project);
    assert!(
        run_err.contains("--py-python") || run_err.contains("--py-bridge"),
        "expected runtime to pass package.zio/zio.lock gate and hit launcher grant check, got:\n{run_err}"
    );

    // Tampering with the retained foreign archive fails `zio pkg verify --offline`
    // and `zio pkg install --offline --frozen` closed with an integrity mismatch.
    fs::write(&py_archive, b"tampered-payload").expect("tamper py archive");
    let tamper_verify = sb.run_err(&["pkg", "verify", "--offline"], &sb.project);
    assert!(
        tamper_verify.contains("integrity mismatch"),
        "expected integrity mismatch on verify:\n{tamper_verify}"
    );
    let tamper_frozen = sb.run_err(&["pkg", "install", "--offline", "--frozen"], &sb.project);
    assert!(
        tamper_frozen.contains("integrity mismatch"),
        "expected integrity mismatch on install --frozen:\n{tamper_frozen}"
    );
    fs::write(&py_archive, py_bytes).expect("restore py archive");

    // Removing `#py/demo` from `package.zio` causes runtime `require #!py"demo"` to fail
    // closed on manifest drift before any Python engine or grant check runs.
    fs::write(
        sb.project.join("package.zio"),
        r##"(package github.com/acme/foreign-app
  (version "0.1.0")
  (edition 1)
  (kind :app)
  (runtime ">=0.1 <1.0")
  (package/js lodash-es "^4.17.21"))
"##,
    )
    .expect("remove #py/demo from package.zio");
    let drift_err = sb.run_err(
        &[
            "--py-python",
            "/bin/true",
            "--py-bridge",
            "/bin/true",
            main_zio.to_str().unwrap(),
        ],
        &sb.project,
    );
    assert!(
        drift_err.contains("no longer declares demo"),
        "expected manifest drift refusal when #py/demo is undeclared, got:\n{drift_err}"
    );
}

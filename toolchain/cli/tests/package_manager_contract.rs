//! End-to-end CLI contract for the Zio package manager (`package.zio` + `zio.lock` schema 3).
//!
//! Exercises the real `zio` binary against hermetic local Git mirrors
//! (`ZIO_GIT_MIRROR`) with zero network access:
//! - `zio pkg` usage and top-level verb parity (`init`, `check`, `add`, `list`,
//!   `verify`, `upgrade`, `rm`, `install`);
//! - byte-identical reinstall from `zio.lock` into a cold cache;
//! - offline/frozen cache hits, misses, and tamper refusal;
//! - `zio mcp` launcher against a locked schema-3 package binary;
//! - `zio build` standalone bundling of a multi-module project with locked deps;
//! - `#py` foreign dependency verification and execution via schema-3 `:foreign`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

use sha2::{Digest, Sha256};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

struct Sandbox {
    root: PathBuf,
    project: PathBuf,
    home: PathBuf,
    mirrors: PathBuf,
    mirror_env: std::cell::RefCell<String>,
}

impl Sandbox {
    fn fresh() -> Self {
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let root = std::env::temp_dir().join(format!("zio-pkg-v3-{}-{}", std::process::id(), id));
        let _ = fs::remove_dir_all(&root);
        for dir in ["project", "home", "mirrors"] {
            fs::create_dir_all(root.join(dir)).expect("create sandbox dir");
        }
        Self {
            project: root.join("project"),
            home: root.join("home"),
            mirrors: root.join("mirrors"),
            root,
            mirror_env: std::cell::RefCell::new(String::new()),
        }
    }

    fn run(&self, args: &[&str], cwd: &Path) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_zio"));
        cmd.args(args).current_dir(cwd);
        cmd.env_remove("ZIO_PATH");
        cmd.env("ZIO_HOME", &self.home);
        let mirror = self.mirror_env.borrow();
        if !mirror.is_empty() {
            cmd.env("ZIO_GIT_MIRROR", mirror.as_str());
        }
        cmd.env("RUST_MIN_STACK", "134217728");
        cmd.output().expect("run zio")
    }

    fn run_ok(&self, args: &[&str], cwd: &Path) -> String {
        let out = self.run(args, cwd);
        assert!(
            out.status.success(),
            "zio {args:?} failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
        String::from_utf8_lossy(&out.stdout).to_string()
    }

    fn run_err(&self, args: &[&str], cwd: &Path) -> String {
        let out = self.run(args, cwd);
        assert!(
            !out.status.success(),
            "zio {args:?} unexpectedly succeeded:\nstdout: {}",
            String::from_utf8_lossy(&out.stdout),
        );
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stderr),
            String::from_utf8_lossy(&out.stdout)
        )
    }

    fn add_mirror(&self, repo_id: &str, repo_dir: &Path) {
        let mut env = self.mirror_env.borrow_mut();
        if !env.is_empty() {
            env.push(',');
        }
        env.push_str(&format!("{repo_id}={}", repo_dir.display()));
    }

    fn publish_repo(&self, repo_id: &str, version: &str, files: &[(&str, &str, bool)]) -> PathBuf {
        let dir = self.mirrors.join(repo_id.replace('/', "_"));
        fs::create_dir_all(&dir).expect("create repo dir");
        for args in [
            &["init", "-b", "main", "-q"][..],
            &["config", "user.email", "test@zio.invalid"][..],
            &["config", "user.name", "Zio Test"][..],
        ] {
            assert!(
                Command::new("git")
                    .args(args)
                    .current_dir(&dir)
                    .status()
                    .expect("git")
                    .success()
            );
        }
        let manifest = format!(
            "(package {repo_id}\n  (version \"{version}\")\n  (edition 1)\n  (kind :lib)\n  (runtime \">=0.1 <1.0\"))\n"
        );
        fs::write(dir.join("package.zio"), manifest).expect("write package.zio");
        for (rel, body, executable) in files {
            let path = dir.join(rel);
            fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            fs::write(&path, body).expect("write file");
            #[cfg(unix)]
            if *executable {
                use std::os::unix::fs::PermissionsExt;
                let mut perms = fs::metadata(&path).expect("stat").permissions();
                perms.set_mode(0o755);
                fs::set_permissions(&path, perms).expect("chmod");
            }
            #[cfg(not(unix))]
            let _ = executable;
        }
        let tag = format!("v{version}");
        for args in [
            &["add", "-A"][..],
            &["commit", "-q", "-m", &format!("release {version}")][..],
            &["tag", &tag][..],
        ] {
            assert!(
                Command::new("git")
                    .args(args)
                    .current_dir(&dir)
                    .status()
                    .expect("git")
                    .success()
            );
        }
        self.add_mirror(repo_id, &dir);
        dir
    }

    fn locked_tree_sha(&self, key: &str) -> String {
        let lock = fs::read_to_string(self.project.join("zio.lock")).expect("read zio.lock");
        let start = lock.find(&format!("\"{key}\"")).expect("key in lock");
        let rest = &lock[start..];
        let sha_at = rest.find(":tree-sha256 \"").expect("tree-sha256") + 14;
        rest[sha_at..sha_at + 64].to_string()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn pkg_usage_lists_v3_commands_without_legacy_pack() {
    let sb = Sandbox::fresh();
    let usage = sb.run_ok(&["pkg"], &sb.project);
    for cmd in [
        "zio pkg init",
        "zio pkg check",
        "zio pkg add",
        "zio pkg remove",
        "zio pkg update",
        "zio pkg install",
        "zio pkg verify",
        "zio pkg list",
        "zio pkg search",
    ] {
        assert!(usage.contains(cmd), "usage missing {cmd}:\n{usage}");
    }
    assert!(!usage.contains("pkg pack"), "legacy pack leaked:\n{usage}");
    assert!(
        !usage.contains("zio.pkg"),
        "legacy zio.pkg leaked:\n{usage}"
    );
}

#[test]
fn top_level_verbs_match_pkg_family() {
    let sb = Sandbox::fresh();
    sb.publish_repo(
        "github.com/acme/rill",
        "0.5.0",
        &[(
            "src/cli.zio",
            "(module rill/cli (export [greet]))\n(defun greet (who) (str \"hello \" who))\n",
            false,
        )],
    );

    sb.run_ok(&["init", "--name", "github.com/demo/app"], &sb.project);
    assert!(sb.project.join("package.zio").is_file());
    assert!(!sb.project.join("zio.pkg").exists());

    let check_out = sb.run_ok(&["check"], &sb.project);
    assert!(check_out.contains("package ok:"), "{check_out}");

    let add_out = sb.run_ok(&["add", "rill", "github.com/acme/rill@v0.5.0"], &sb.project);
    assert!(add_out.contains("added rill"), "{add_out}");

    let list_top = sb.run_ok(&["list"], &sb.project);
    let list_pkg = sb.run_ok(&["pkg", "list"], &sb.project);
    assert_eq!(list_top, list_pkg);
    assert!(
        list_top.contains("rill") && list_top.contains("0.5.0"),
        "{list_top}"
    );

    let verify_top = sb.run_ok(&["verify", "--offline"], &sb.project);
    let verify_pkg = sb.run_ok(&["pkg", "verify", "--offline"], &sb.project);
    assert_eq!(verify_top, verify_pkg);
    assert!(
        verify_top.contains("github.com/acme/rill@0: ok"),
        "{verify_top}"
    );

    let upgrade_out = sb.run_ok(&["upgrade"], &sb.project);
    assert!(upgrade_out.contains("already up to date"), "{upgrade_out}");

    let app = sb.project.join("app.zio");
    fs::write(
        &app,
        "(require [rill/cli :as rill])\n(println (rill/greet \"zio\"))\n",
    )
    .expect("write app");
    let run_out = sb.run_ok(&[app.to_str().unwrap()], &sb.project);
    assert!(run_out.contains("hello zio"), "{run_out}");

    let rm_out = sb.run_ok(&["rm", "rill"], &sb.project);
    assert!(rm_out.contains("removed rill"), "{rm_out}");
    let list_after = sb.run_ok(&["list"], &sb.project);
    assert!(!list_after.contains("rill"), "{list_after}");
}

#[test]
fn reinstall_from_lockfile_is_byte_identical_and_offline_refuses_cold_cache() {
    let sb = Sandbox::fresh();
    let repo = sb.publish_repo(
        "github.com/acme/math",
        "1.2.0",
        &[(
            "src/calc.zio",
            "(module math/calc (export [add1]))\n(defun add1 (x) (+ x 1))\n",
            false,
        )],
    );

    sb.run_ok(
        &["pkg", "init", "--name", "github.com/demo/one"],
        &sb.project,
    );
    sb.run_ok(
        &["pkg", "add", "math", "github.com/acme/math@v1.2.0"],
        &sb.project,
    );
    let first_lock = fs::read_to_string(sb.project.join("zio.lock")).expect("read lock");

    // Copy manifest + lock into a second sandbox with a completely cold cache.
    let second = Sandbox::fresh();
    second.add_mirror("github.com/acme/math", &repo);
    fs::copy(
        sb.project.join("package.zio"),
        second.project.join("package.zio"),
    )
    .expect("copy package.zio");
    fs::copy(sb.project.join("zio.lock"), second.project.join("zio.lock")).expect("copy zio.lock");

    // Offline frozen install refuses a cold cache.
    let err = second.run_err(
        &["pkg", "install", "--offline", "--frozen"],
        &second.project,
    );
    assert!(err.contains("missing"), "expected cold cache error: {err}");

    // Online frozen install populates the cache and keeps zio.lock byte-identical.
    let out = second.run_ok(&["pkg", "install", "--frozen"], &second.project);
    assert!(
        out.contains("frozen install verified (1 packages)"),
        "{out}"
    );
    let second_lock = fs::read_to_string(second.project.join("zio.lock")).expect("read lock 2");
    assert_eq!(first_lock, second_lock);

    // Offline frozen install now succeeds against the warm cache.
    let out = second.run_ok(
        &["pkg", "install", "--offline", "--frozen"],
        &second.project,
    );
    assert!(out.contains("frozen install verified"), "{out}");

    // Tampering with the cache is refused by both verify and frozen install.
    let sha = second.locked_tree_sha("github.com/acme/math@1");
    fs::write(
        second
            .home
            .join("cache/pkg")
            .join(&sha)
            .join("src/calc.zio"),
        "(module math/calc (export [add1]))\n(defun add1 (x) (+ x 999))\n",
    )
    .expect("tamper cache");
    let v_err = second.run_err(&["pkg", "verify", "--offline"], &second.project);
    assert!(v_err.contains("integrity mismatch"), "{v_err}");
    let f_err = second.run_err(
        &["pkg", "install", "--offline", "--frozen"],
        &second.project,
    );
    assert!(f_err.contains("integrity mismatch"), "{f_err}");
}

#[cfg(unix)]
#[test]
fn mcp_launcher_roundtrips_the_locked_binary() {
    let sb = Sandbox::fresh();
    sb.publish_repo(
        "github.com/use-zio/mcp",
        "1.0.0",
        &[(
            "bin/zio-mcp",
            "#!/bin/sh\necho \"mcp-ok:$*\"\nexit 0\n",
            true,
        )],
    );

    sb.run_ok(
        &["pkg", "init", "--name", "github.com/demo/mcp-user"],
        &sb.project,
    );
    sb.run_ok(
        &["pkg", "add", "mcp", "github.com/use-zio/mcp@v1.0.0"],
        &sb.project,
    );

    let out = sb.run_ok(&["mcp", "--hello", "world"], &sb.project);
    assert_eq!(out.trim(), "mcp-ok:--hello world");
}

#[test]
fn bundle_seals_locked_schema3_dependencies_into_standalone_binary() {
    let sb = Sandbox::fresh();
    sb.publish_repo(
        "github.com/acme/fmt",
        "1.0.0",
        &[(
            "src/wrap.zio",
            "(module fmt/wrap (export [bracket]))\n(defun bracket (s) (str \"[\" s \"]\"))\n",
            false,
        )],
    );

    sb.run_ok(
        &["pkg", "init", "--name", "github.com/demo/bundle"],
        &sb.project,
    );
    sb.run_ok(
        &["pkg", "add", "fmt", "github.com/acme/fmt@v1.0.0"],
        &sb.project,
    );
    let main_zio = sb.project.join("main.zio");
    fs::write(
        &main_zio,
        "(require [fmt/wrap :as fmt])\n(println (fmt/bracket \"sealed\"))\n",
    )
    .expect("write main.zio");

    let binary = sb.root.join("sealed-app");
    sb.run_ok(
        &[
            "build",
            main_zio.to_str().unwrap(),
            "--target",
            "native",
            "-o",
            binary.to_str().unwrap(),
        ],
        &sb.project,
    );

    // Wipe the project and cache completely before running the sealed executable.
    fs::remove_dir_all(&sb.project).expect("drop project");
    fs::remove_dir_all(&sb.home).expect("drop home");
    let out = Command::new(&binary).output().expect("run sealed binary");
    assert!(
        out.status.success(),
        "sealed binary failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "[sealed]");
}

#[test]
fn py_foreign_require_refuses_tampered_and_undeclared_on_schema3() {
    let sb = Sandbox::fresh();
    let payload = b"synthetic-py-tarball";
    let digest = format!("{:x}", Sha256::digest(payload));

    let retained = sb
        .home
        .join("archives/foreign/py/demo/1.0.0")
        .join(format!("{digest}.tar.gz"));
    fs::create_dir_all(retained.parent().unwrap()).expect("mkdir retained");
    fs::write(&retained, payload).expect("write retained");

    fs::write(
        sb.project.join("package.zio"),
        "(package github.com/demo/py-app\n  (version \"0.1.0\")\n  (edition 1)\n  (kind :app)\n  (runtime \">=0.1 <1.0\")\n  (package/py demo \"^1.0.0\"))\n",
    )
    .expect("write package.zio");
    fs::write(
        sb.project.join("zio.lock"),
        format!(
            "{{:schema 3\n :packages {{}}\n :aliases {{:root {{}}}}\n :foreign\n {{:py {{\"demo\" {{:version \"1.0.0\" :integrity \"{digest}\"}}}}}}}}\n"
        ),
    )
    .expect("write zio.lock");

    // Verify passes while retained archive matches lock integrity.
    let ok = sb.run_ok(&["pkg", "verify", "--offline"], &sb.project);
    assert!(ok.contains("foreign py/demo 1.0.0: ok"), "{ok}");

    // Tampering with the retained archive is refused.
    fs::write(&retained, b"corrupted-bytes").expect("corrupt archive");
    let err = sb.run_err(&["pkg", "verify", "--offline"], &sb.project);
    assert!(err.contains("integrity mismatch"), "{err}");

    // Removing the declaration from package.zio while requiring #py"demo" is refused.
    fs::write(&retained, payload).expect("restore archive");
    fs::write(
        sb.project.join("package.zio"),
        "(package github.com/demo/py-app\n  (version \"0.1.0\")\n  (edition 1)\n  (kind :app)\n  (runtime \">=0.1 <1.0\"))\n",
    )
    .expect("write package.zio without py");
    let script = sb.project.join("use_py.zio");
    fs::write(&script, "(require [#!py\"demo\" :as d])\n").expect("write script");
    let err = sb.run_err(&[script.to_str().unwrap()], &sb.project);
    assert!(
        err.contains("not declared") || err.contains("python") || err.contains("foreign"),
        "expected refusal for undeclared foreign dep: {err}"
    );
}

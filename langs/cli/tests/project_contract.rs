//! E01 project/package acceptance (spec:
//! docs/superpowers/specs/2026-11-03-e01-project-package-rfc.md). Every
//! scenario drives the real `zio-cli` binary: two projects consuming one
//! path package, a git dependency pinned to a revision, the offline
//! cache, checksum verification, the data-only manifest refusals, and
//! the no-manifest regression.

use std::path::{Path, PathBuf};
use std::process::Command;

struct Cli {
    cache: PathBuf,
}

impl Cli {
    fn run(&self, cwd: &Path, args: &[&str]) -> (bool, String) {
        let output = Command::new(env!("CARGO_BIN_EXE_zio-cli"))
            .args(args)
            .current_dir(cwd)
            .env("ZIO_CACHE", &self.cache)
            .env_remove("ZIO_PATH")
            .output()
            .expect("spawn zio-cli");
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        (output.status.success(), text)
    }
}

fn unique_dir(tag: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("zio-project-contract-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// Two independent projects consume the same path package: identical
/// checksums in both lockfiles, a script in each project can require the
/// package's module, and editing the package source breaks verification
/// by name.
#[test]
fn two_projects_share_a_path_package() {
    let cli = Cli {
        cache: unique_dir("cache-a"),
    };
    let root = unique_dir("path-pkg");
    // The shared package: one module, one export.
    write(
        &root.join("persist/persist/core.zio"),
        "(module :persist.core :export [double]\n  (defn double [x] (* 2 x)))\n",
    );
    for app in ["app-a", "app-b"] {
        let dir = root.join(app);
        write(
            &dir.join("zio-project.zio"),
            &format!(
                "{{:name \"{app}\"\n :dependencies {{:acme/persist {{:path \"../persist\"}}}}}}\n"
            ),
        );
        write(
            &dir.join("main.zio"),
            "(require :persist.core :refer [double])\n(println (double 4))\n",
        );
    }
    for app in ["app-a", "app-b"] {
        let (ok, out) = cli.run(&root.join(app), &["project", "resolve"]);
        assert!(ok, "resolve {app}: {out}");
    }
    // Identical content → identical checksums in the two lockfiles.
    let lock_a = std::fs::read_to_string(root.join("app-a/zio-lock.zio")).unwrap();
    let lock_b = std::fs::read_to_string(root.join("app-b/zio-lock.zio")).unwrap();
    let checksum_of = |lock: &str| {
        lock.split(":checksum ")
            .nth(1)
            .unwrap()
            .trim()
            .trim_end_matches('}')
            .trim()
            .trim_matches('"')
            .to_string()
    };
    assert_eq!(checksum_of(&lock_a), checksum_of(&lock_b));
    assert!(checksum_of(&lock_a).starts_with("sha256:"));
    // Both projects run against the package.
    for app in ["app-a", "app-b"] {
        let (ok, out) = cli.run(&root.join(app), &["main.zio"]);
        assert!(ok, "run {app}: {out}");
        assert_eq!(out.trim(), "8", "{app}");
    }
    // Editing the package source breaks verification, by name.
    write(
        &root.join("persist/persist/core.zio"),
        "(module :persist.core :export [double]\n  (defn double [x] (* 3 x)))\n",
    );
    let (ok, out) = cli.run(&root.join("app-a"), &["project", "verify"]);
    assert!(!ok, "verify must fail after the package changed: {out}");
    assert!(
        out.contains(":acme/persist") && out.contains("mismatch"),
        "{out}"
    );
}

/// A git dependency pinned to a revision: resolved into the offline
/// cache once, checksum-verified, consumable by require; cache tampering
/// is caught.
#[test]
fn git_dependency_pins_revision() {
    let cli = Cli {
        cache: unique_dir("cache-g"),
    };
    let root = unique_dir("git-pkg");
    let repo = root.join("http-repo");
    write(
        &repo.join("http/api.zio"),
        "(module :http.api :export [status]\n  (defn status [] :ok))\n",
    );
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .args(["-c", "user.email=t@local", "-c", "user.name=t"])
            .args(args)
            .current_dir(&repo)
            .output()
            .expect("git");
        assert!(
            output.status.success(),
            "git {:?}: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
    };
    git(&["init", "-b", "main"]);
    git(&["add", "."]);
    git(&["commit", "-m", "api"]);
    let rev = String::from_utf8(
        Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(&repo)
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_string();

    let app = root.join("app");
    write(
        &app.join("zio-project.zio"),
        &format!(
            "{{:name \"app\"\n :dependencies {{:acme/http {{:git \"file://{}\" :rev \"{rev}\"}}}}}}\n",
            repo.display()
        ),
    );
    write(
        &app.join("main.zio"),
        "(require :http.api :refer [status])\n(println (status))\n",
    );
    let (ok, out) = cli.run(&app, &["project", "resolve"]);
    assert!(ok, "resolve: {out}");
    // The cache holds the checkout at the pinned revision.
    let (ok, out) = cli.run(&app, &["project", "verify"]);
    assert!(ok, "verify: {out}");
    let (ok, out) = cli.run(&app, &["main.zio"]);
    assert!(ok, "run: {out}");
    assert_eq!(out.trim(), ":ok", "status returns the keyword");
    // Resolve again rides the cache (marker hit), still verified.
    let (ok, out) = cli.run(&app, &["project", "resolve"]);
    assert!(ok, "re-resolve: {out}");
    // Tampering with the checkout breaks verification.
    let checkout = cli.cache.join("deps").join("acme_http").join(&rev);
    write(
        &checkout.join("http/api.zio"),
        "(module :http.api :export [status])\n",
    );
    let (ok, out) = cli.run(&app, &["project", "verify"]);
    assert!(!ok, "tampered checkout must fail verify: {out}");
    assert!(out.contains("mismatch"), "{out}");
}

/// Manifests are data: unknown keys refuse, and executable-looking
/// shapes (symbols anywhere) refuse without being evaluated.
#[test]
fn manifest_refuses_code_and_unknown_keys() {
    let cli = Cli {
        cache: unique_dir("cache-c"),
    };
    let root = unique_dir("manifests");
    write(&root.join("a/zio-project.zio"), "{:name \"a\" :boom 1}\n");
    let (ok, out) = cli.run(&root.join("a"), &["project", "resolve"]);
    assert!(!ok, "{out}");
    assert!(out.contains("unknown key :boom"), "{out}");

    write(
        &root.join("b/zio-project.zio"),
        "{:name (+ 1 2) :dependencies {}}\n",
    );
    let (ok, out) = cli.run(&root.join("b"), &["project", "resolve"]);
    assert!(!ok, "{out}");
    assert!(out.contains("data, not code"), "{out}");

    write(
        &root.join("c/zio-project.zio"),
        "{:name \"c\" :dependencies {:d {:path \"../d\" :git \"x\" :rev \"y\"}}}\n",
    );
    let (ok, out) = cli.run(&root.join("c"), &["project", "resolve"]);
    assert!(!ok, "{out}");
    assert!(out.contains("exclusive"), "{out}");
}

/// A manifest without a lockfile names the fix; a directory without a
/// manifest keeps the plain script behavior (script dir + --lib-dir
/// roots) untouched.
#[test]
fn manifest_without_lockfile_and_no_manifest_regression() {
    let cli = Cli {
        cache: unique_dir("cache-d"),
    };
    let root = unique_dir("no-lock");
    write(
        &root.join("app/zio-project.zio"),
        "{:name \"app\" :dependencies {}}\n",
    );
    write(&root.join("app/main.zio"), "(println :hi)\n");
    let (ok, out) = cli.run(&root.join("app"), &["main.zio"]);
    assert!(!ok, "{out}");
    assert!(out.contains("zio project resolve"), "{out}");

    // No manifest anywhere: the script + sibling module path works as before.
    let plain = root.join("plain");
    write(
        &plain.join("helper.zio"),
        "(module :helper :export [seven] (defn seven [] 7))\n",
    );
    write(
        &plain.join("main.zio"),
        "(require :helper :refer [seven])\n(println (seven))\n",
    );
    let (ok, out) = cli.run(&plain, &["main.zio"]);
    assert!(ok, "{out}");
    assert_eq!(out.trim(), "7");

    // resolve/verify without a manifest refuse by name.
    let (ok, out) = cli.run(&plain, &["project", "resolve"]);
    assert!(!ok, "{out}");
    assert!(out.contains("no zio-project.zio"), "{out}");
}

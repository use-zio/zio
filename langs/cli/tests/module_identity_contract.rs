//! ADR-087 D4/D5 contract: module identity and package-scoped
//! resolution through the real CLI. Every case runs `zio` in a
//! temporary project whose `zio.lock` pins two majors of one pack, and
//! prints the commands it ran so an acceptance record can cite them.
//!
//! Covered here end to end:
//! - two majors of one package load side by side; their functions and
//!   caches never cross (identity = package@major + sha256 + path);
//! - a re-require of the same identity is a cache hit, not a reload;
//! - requiring a locked pack the scope never declared is refused even
//!   though its cache root is granted;
//! - a package-relative require cannot escape the package root;
//! - `./util` and `self/config` resolve inside the project;
//! - an old schema-1 lock keeps working; a bare script without deps is
//!   never handed a guessed package root.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct Sandbox {
    /// Temporary root; NOT a project (no manifest here — bare-script
    /// cases run from it).
    root: PathBuf,
    project: PathBuf,
    home: PathBuf,
}

impl Sandbox {
    fn fresh() -> Sandbox {
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let root =
            std::env::temp_dir().join(format!("zio-module-id-{}-{}", std::process::id(), id));
        fs::create_dir_all(root.join("project")).expect("create project dir");
        fs::create_dir_all(root.join("home")).expect("create home dir");
        Sandbox {
            root: root.clone(),
            project: root.join("project"),
            home: root.join("home"),
        }
    }

    /// Materialize one pack cache the way `zio pkg install` would:
    /// packs/<package>/<version>/PACK.zio + the zero-mapping module
    /// tree under the pack's own package path.
    fn seed_pack(&self, package: &str, version: &str, files: &[(&str, &str)]) {
        let pack_root = self.home.join("packs").join(package).join(version);
        fs::create_dir_all(&pack_root).expect("create pack root");
        fs::write(
            pack_root.join("PACK.zio"),
            format!(
                "{{:name \"{package}\"\n :version \"{version}\"\n :capabilities []\n :description \"fixture\"}}\n"
            ),
        )
        .expect("write PACK.zio");
        for (path, content) in files {
            let target = pack_root.join(path);
            fs::create_dir_all(target.parent().expect("parent")).expect("create module dir");
            fs::write(target, content).expect("write module file");
        }
    }

    fn write(&self, path: &Path, content: &str) {
        fs::create_dir_all(path.parent().expect("parent")).expect("create parent");
        fs::write(path, content).expect("write file");
    }

    fn run(&self, script: &Path, cwd: &Path) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_zio"));
        command.arg(script).current_dir(cwd);
        command.env_remove("ZIO_PATH");
        command.env("ZIO_HOME", &self.home);
        command.env("RUST_MIN_STACK", "134217728");
        command.output().expect("run zio")
    }

    fn run_ok(&self, script: &Path, cwd: &Path) -> String {
        let output = self.run(script, cwd);
        assert!(
            output.status.success(),
            "script {:?} failed:\nstdout: {}\nstderr: {}",
            script,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        String::from_utf8_lossy(&output.stdout).to_string()
    }

    fn run_err(&self, script: &Path, cwd: &Path) -> String {
        let output = self.run(script, cwd);
        assert!(
            !output.status.success(),
            "script {:?} unexpectedly succeeded:\nstdout: {}",
            script,
            String::from_utf8_lossy(&output.stdout),
        );
        format!(
            "{}{}",
            String::from_utf8_lossy(&output.stderr),
            String::from_utf8_lossy(&output.stdout)
        )
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

const CLIENT_V2: &str = "(module vendor/http/client (export [fetch major]))\n\
                         (println \"load:http-client-v2\")\n\
                         (defun fetch (url) (str \"http2/\" url))\n\
                         (defun major () 2)\n";
const CLIENT_V1: &str = "(module vendor/http/client (export [fetch major]))\n\
                         (println \"load:http-client-v1\")\n\
                         (defun fetch (url) (str \"http1/\" url))\n\
                         (defun major () 1)\n";
const CODEC: &str = "(module vendor/json/codec (export [encode]))\n\
                     (println \"load:json-codec\")\n\
                     (defun encode (x) (str \"json<\" x \">\"))\n";

/// A project declaring vendor/http ^2 with its own tree and a schema-2
/// lock that also carries vendor/json as a transitive pack dep.
fn seed_project(sandbox: &Sandbox) {
    sandbox.seed_pack(
        "vendor/http",
        "2.0.0",
        &[
            ("vendor/http/client.zio", CLIENT_V2),
            (
                "vendor/http/util.zio",
                "(module vendor/http/util (export [u-tag]))\n(defun u-tag () \"pack-util\")\n",
            ),
        ],
    );
    sandbox.seed_pack("vendor/json", "1.0.0", &[("vendor/json/codec.zio", CODEC)]);
    sandbox.write(
        &sandbox.project.join("zio.pkg"),
        "{:schema 1\n :name \"demo/app\"\n :deps {:http {:package \"vendor/http\" :version \"^2.0.0\"}}}\n",
    );
    sandbox.write(
        &sandbox.project.join("zio.lock"),
        "{:schema 2\n :packs\n {\"vendor/http@2\"\n\
         \x20 {:version \"2.0.0\" :sha256 \"aaa2\" :edition 1\n\
         \x20  :deps {\"json\" \"vendor/json@1\"}}\n\
         \x20 \"vendor/json@1\" {:version \"1.0.0\" :sha256 \"bbb1\" :edition 1}}}\n",
    );
    // Project-tree modules the relative/self cases reach.
    sandbox.write(
        &sandbox.project.join("demo/util.zio"),
        "(module demo/util (export [tag]))\n(println \"load:demo-util\")\n(defun tag () \"util-ok\")\n",
    );
    sandbox.write(
        &sandbox.project.join("config.zio"),
        "(module config (export [cfg-name]))\n(println \"load:demo-config\")\n(def cfg-name \"cfg-ok\")\n",
    );
    // The declarative module file: its header requires resolve through
    // the package-aware loader (relative, self-anchored and pack edges).
    sandbox.write(
        &sandbox.project.join("demo/cli.zio"),
        "(module demo/cli\n\
        \x20 (edition 1)\n\
        \x20 (require [./util :as u]\n\
        \x20          [self/config :as cfg]\n\
        \x20          [vendor/http/client :as http])\n\
        \x20 (export [run]))\n\
        \x20(defun run () (str (u/tag) \"|\" cfg/cfg-name \"|\" (http/fetch \"x\")))\n",
    );
}

#[test]
fn declared_pack_runs_and_module_identity_caches() {
    let sandbox = Sandbox::fresh();
    seed_project(&sandbox);
    let script = sandbox.project.join("app.zio");
    sandbox.write(
        &script,
        "(require [vendor/http/client :as http])\n\
         (println (http/fetch \"a\"))\n",
    );
    println!(
        "# command: zio app.zio  (cwd {})",
        sandbox.project.display()
    );
    let out = sandbox.run_ok(&script, &sandbox.project);
    // Exactly one load marker: the identity (vendor/http, 2, sha, path)
    // cached the module; the flat root grant never decides anything.
    assert_eq!(out.matches("load:http-client-v2").count(), 1, "{out}");
    assert!(out.contains("http2/a"), "{out}");

    // A second script run is a fresh process — same marker once.
    let out = sandbox.run_ok(&script, &sandbox.project);
    assert_eq!(out.matches("load:http-client-v2").count(), 1, "{out}");

    // Re-require inside one process: the cache answers, no reload.
    sandbox.write(
        &script,
        "(require [vendor/http/client :as http])\n\
         (require [vendor/http/client@2 :as http2])\n\
         (println (http/fetch \"b\") (http2/fetch \"b\"))\n",
    );
    let out = sandbox.run_ok(&script, &sandbox.project);
    assert_eq!(out.matches("load:http-client-v2").count(), 1, "{out}");
    assert!(out.contains("http2/b http2/b"), "{out}");
}

#[test]
fn two_majors_coexist_without_crossing() {
    let sandbox = Sandbox::fresh();
    // Same content, same sha256, different majors: the identity tuple
    // keeps them apart.
    sandbox.seed_pack(
        "vendor/http",
        "2.0.0",
        &[("vendor/http/client.zio", CLIENT_V2)],
    );
    sandbox.seed_pack(
        "vendor/http",
        "1.0.0",
        &[("vendor/http/client.zio", CLIENT_V1)],
    );
    sandbox.write(
        &sandbox.project.join("zio.pkg"),
        "{:schema 1\n :name \"demo/app\"\n :deps {:http {:package \"vendor/http\" :version \"^2.0.0\"}\n\
         \x20       :old-http {:package \"vendor/http\" :version \"^1.0.0\"}}}\n",
    );
    sandbox.write(
        &sandbox.project.join("zio.lock"),
        "{:schema 2\n :packs\n {\"vendor/http@2\" {:version \"2.0.0\" :sha256 \"same\" :edition 1}\n\
         \x20 \"vendor/http@1\" {:version \"1.0.0\" :sha256 \"same\" :edition 1}}}\n",
    );
    let script = sandbox.project.join("app.zio");
    sandbox.write(
        &script,
        "(require [vendor/http/client@2 :as http2])\n\
         (require [vendor/http/client@1 :as http1])\n\
         (println (http2/fetch \"x\"))\n\
         (println (http1/fetch \"x\"))\n\
         (println (+ (http2/major) (http1/major)))\n",
    );
    println!(
        "# command: zio app.zio  (cwd {}, both majors pinned at one sha)",
        sandbox.project.display()
    );
    let out = sandbox.run_ok(&script, &sandbox.project);
    assert_eq!(out.matches("load:http-client-v2").count(), 1, "{out}");
    assert_eq!(out.matches("load:http-client-v1").count(), 1, "{out}");
    assert!(out.contains("http2/x"), "{out}");
    assert!(out.contains("http1/x"), "{out}");
    assert!(out.contains("3"), "{out}");

    // The unversioned spelling is ambiguous with both majors declared.
    sandbox.write(&script, "(require [vendor/http/client])\n");
    let error = sandbox.run_err(&script, &sandbox.project);
    println!("# command: zio app.zio  (unversioned require of two majors)");
    assert!(
        error.contains("majors") && error.contains("write the major explicitly"),
        "unexpected error: {error}"
    );
}

#[test]
fn undeclared_dependency_is_refused() {
    let sandbox = Sandbox::fresh();
    seed_project(&sandbox);
    let script = sandbox.project.join("app.zio");
    // vendor/json is locked (a transitive dep of vendor/http@2) and its
    // cache root is granted — but the project never declared it.
    sandbox.write(&script, "(require [vendor/json/codec :as json])\n");
    println!(
        "# command: zio app.zio  (require of a locked-but-undeclared pack, cwd {})",
        sandbox.project.display()
    );
    let error = sandbox.run_err(&script, &sandbox.project);
    assert!(
        error.contains("not a declared dependency"),
        "unexpected error: {error}"
    );
}

#[test]
fn relative_requires_cannot_escape_the_package_root() {
    let sandbox = Sandbox::fresh();
    seed_project(&sandbox);
    // A file outside the project that the escape would reach.
    sandbox.write(&sandbox.root.join("outside.zio"), "(def stolen 1)\n");
    sandbox.write(
        &sandbox.project.join("demo/escape.zio"),
        "(module demo/escape\n\
        \x20 (edition 1)\n\
        \x20 (require [../../outside :as out])\n\
        \x20 (export [run]))\n\
        \x20(defun run () 1)\n",
    );
    let script = sandbox.project.join("app.zio");
    sandbox.write(&script, "(require [demo/escape :as e])\n");
    println!(
        "# command: zio app.zio  (module header requiring ../../outside, cwd {})",
        sandbox.project.display()
    );
    let error = sandbox.run_err(&script, &sandbox.project);
    assert!(
        error.contains("outside the package root"),
        "unexpected error: {error}"
    );
}

#[test]
fn declarative_module_header_resolves_relative_self_and_pack_paths() {
    let sandbox = Sandbox::fresh();
    seed_project(&sandbox);
    let script = sandbox.project.join("app.zio");
    sandbox.write(
        &script,
        "(require [demo/cli :as cli])\n(println (cli/run))\n",
    );
    println!(
        "# command: zio app.zio  (demo/cli header: ./util, self/config, vendor/http/client, cwd {})",
        sandbox.project.display()
    );
    let out = sandbox.run_ok(&script, &sandbox.project);
    assert!(out.contains("util-ok|cfg-ok|http2/x"), "{out}");
    // Each dependency loaded exactly once under its own identity.
    assert_eq!(out.matches("load:demo-util").count(), 1, "{out}");
    assert_eq!(out.matches("load:demo-config").count(), 1, "{out}");
    assert_eq!(out.matches("load:http-client-v2").count(), 1, "{out}");
}

#[test]
fn schema1_lock_still_runs_and_bare_scripts_get_no_package_root() {
    let sandbox = Sandbox::fresh();
    sandbox.seed_pack(
        "vendor/http",
        "2.0.0",
        &[("vendor/http/client.zio", CLIENT_V2)],
    );
    // Schema-1 lock: bare package key, no :deps edges, no :foreign.
    sandbox.write(
        &sandbox.project.join("zio.pkg"),
        "{:schema 1 :name \"legacy/app\" :deps {:http {:package \"vendor/http\" :version \"^2.0.0\"}}}\n",
    );
    sandbox.write(
        &sandbox.project.join("zio.lock"),
        "{:schema 1 :packs {\"vendor/http\" {:version \"2.0.0\" :sha256 \"aaa2\"}}}\n",
    );
    let script = sandbox.project.join("app.zio");
    sandbox.write(
        &script,
        "(require [vendor/http/client :as http])\n(println (http/fetch \"s\"))\n",
    );
    println!(
        "# command: zio app.zio  (schema-1 lock, cwd {})",
        sandbox.project.display()
    );
    let out = sandbox.run_ok(&script, &sandbox.project);
    assert!(out.contains("http2/s"), "{out}");

    // A bare script outside any project: no package root is granted or
    // guessed — relative and self-anchored requires are typed refusals.
    let bare = sandbox.root.join("bare.zio");
    sandbox.write(&bare, "(require [./util :as u])\n");
    println!("# command: zio bare.zio  (no project at the cwd)");
    let error = sandbox.run_err(&bare, &sandbox.root);
    assert!(
        error.contains("package-relative") && error.contains("module file"),
        "unexpected error: {error}"
    );
    sandbox.write(&bare, "(require [self/config :as cfg])\n");
    let error = sandbox.run_err(&bare, &sandbox.root);
    assert!(
        error.contains("does not guess"),
        "unexpected error: {error}"
    );

    // The same bare spellings work from inside the project: self
    // anchors the project root (a script run from the project is part
    // of it).
    sandbox.write(
        &sandbox.project.join("config.zio"),
        "(module config (export [cfg-name]))\n(def cfg-name \"cfg-ok\")\n",
    );
    sandbox.write(
        &script,
        "(require [self/config :as cfg])\n(println cfg/cfg-name)\n",
    );
    let out = sandbox.run_ok(&script, &sandbox.project);
    assert!(out.contains("cfg-ok"), "{out}");
}

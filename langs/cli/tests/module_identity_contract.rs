//! ADR-087 D4/D5 contract: module identity and package-scoped
//! resolution through the real CLI, on the script face and on the
//! application face (R2).
//!
//! Every case runs the real `zio` against a temporary project whose
//! lock and cache the real package manager produced — a real local
//! registry, real pack archives built by the real `zio pkg pack`, a
//! real `zio pkg install`. No fixture hand-writes a digest: the
//! identity under test is the one the tools make.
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
//!   never handed a guessed package root;
//! - the application face assembles the SAME lock graph, from an
//!   unrelated working directory: it loads a transitive pack edge
//!   through the pack's own module header, keeps two majors apart,
//!   and refuses a broken lock before the application's entry runs.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

/// One pack the registry publishes: its identity, the module tree it
/// ships, and the dependency edges its PACK.zio declares.
struct Pack {
    name: String,
    version: String,
    /// (path under the pack root, module source)
    files: Vec<(String, String)>,
    /// (alias, package, constraint) — the PACK.zio `:deps` section.
    deps: Vec<(String, String, String)>,
}

impl Pack {
    fn new(name: &str, version: &str) -> Pack {
        Pack {
            name: name.to_string(),
            version: version.to_string(),
            files: Vec::new(),
            deps: Vec::new(),
        }
    }

    fn file(mut self, path: &str, source: &str) -> Pack {
        self.files.push((path.to_string(), source.to_string()));
        self
    }

    fn dep(mut self, alias: &str, package: &str, constraint: &str) -> Pack {
        self.deps.push((
            alias.to_string(),
            package.to_string(),
            constraint.to_string(),
        ));
        self
    }

    /// The archive name the registry index records.
    fn archive(&self) -> String {
        format!(
            "pack-{}-{}.tar.gz",
            self.name.replace('/', "-"),
            self.version
        )
    }
}

struct Sandbox {
    /// Temporary root; NOT a project (no manifest here — bare-script
    /// cases run from it).
    root: PathBuf,
    project: PathBuf,
    home: PathBuf,
    registry: PathBuf,
    staging: PathBuf,
}

impl Sandbox {
    fn fresh() -> Sandbox {
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let root =
            std::env::temp_dir().join(format!("zio-module-id-{}-{}", std::process::id(), id));
        for directory in ["project", "home", "registry", "staging"] {
            fs::create_dir_all(root.join(directory)).expect("create sandbox directory");
        }
        Sandbox {
            root: root.clone(),
            project: root.join("project"),
            home: root.join("home"),
            registry: root.join("registry"),
            staging: root.join("staging"),
        }
    }

    fn write(&self, path: &Path, content: &str) {
        fs::create_dir_all(path.parent().expect("parent")).expect("create parent");
        fs::write(path, content).expect("write file");
    }

    fn run_args(&self, args: &[&str], cwd: &Path) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_zio"));
        command.args(args).current_dir(cwd);
        command.env_remove("ZIO_PATH");
        command.env("ZIO_HOME", &self.home);
        command.env("ZIO_REGISTRY", &self.registry);
        command.env("ZIO_APP_ENTRY", "main");
        command.env("RUST_MIN_STACK", "134217728");
        command.output().expect("run zio")
    }

    fn run_ok_args(&self, args: &[&str], cwd: &Path) -> String {
        let output = self.run_args(args, cwd);
        assert!(
            output.status.success(),
            "command {args:?} failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        String::from_utf8_lossy(&output.stdout).to_string()
    }

    fn run(&self, script: &Path, cwd: &Path) -> Output {
        self.run_args(&[script.to_str().expect("script path")], cwd)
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

    /// Pack one pack for real (`zio pkg pack`) and return the archive
    /// sha256 the registry records.
    fn pack_archive(&self, pack: &Pack) -> String {
        let dir = self
            .staging
            .join(format!("{}-{}", pack.name.replace('/', "-"), pack.version));
        fs::create_dir_all(&dir).expect("create pack staging");
        let mut manifest = format!(
            "{{:name \"{}\"\n :version \"{}\"\n :edition 1\n :capabilities []\n \
             :description \"fixture\"",
            pack.name, pack.version
        );
        if !pack.deps.is_empty() {
            manifest.push_str("\n :deps {");
            for (index, (alias, package, constraint)) in pack.deps.iter().enumerate() {
                if index > 0 {
                    manifest.push(' ');
                }
                manifest.push_str(&format!(
                    ":{alias} {{:package \"{package}\" :version \"{constraint}\"}}"
                ));
            }
            manifest.push('}');
        }
        manifest.push_str("\n}\n");
        fs::write(dir.join("PACK.zio"), manifest).expect("write PACK.zio");
        for (path, source) in &pack.files {
            let target = dir.join(path);
            fs::create_dir_all(target.parent().expect("parent")).expect("create module dir");
            fs::write(target, source).expect("write module file");
        }
        let archive = self.registry.join(pack.archive());
        let out = self.run_ok_args(
            &[
                "pkg",
                "pack",
                dir.to_str().expect("staging path"),
                "-o",
                archive.to_str().expect("archive path"),
            ],
            &self.registry,
        );
        println!(
            "# command: zio pkg pack {} -o {}",
            dir.display(),
            archive.display()
        );
        out.lines()
            .find(|line| line.contains("sha256"))
            .expect("pack prints sha256")
            .rsplit(' ')
            .next()
            .expect("sha256 field")
            .trim_end_matches(')')
            .to_string()
    }

    /// Publish the packs in a local registry index: one section per
    /// package, one version entry per published version.
    fn write_registry(&self, packs: &[(Pack, String)]) {
        let mut sections: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (pack, sha256) in packs {
            sections.entry(pack.name.clone()).or_default().push(format!(
                "    \"{}\" {{:universal {{:archive \"{}\" :sha256 \"{}\"}}}}",
                pack.version,
                pack.archive(),
                sha256
            ));
        }
        let mut index = String::from("{:schema 1\n :packs\n {\n");
        for (package, versions) in sections {
            index.push_str(&format!(
                "  :{package}\n  {{:description \"fixture\"\n   :versions\n    {{\n{}}}\n  }}\n",
                versions.join("\n")
            ));
        }
        index.push_str(" }\n}\n");
        fs::write(self.registry.join("packs.zio"), index).expect("write registry index");
    }

    /// Write the project manifest and let the real package manager
    /// resolve and install it: the lock and the cache this project
    /// runs against are the ones the tools produced.
    fn install(&self, manifest: &str) {
        self.write(&self.project.join("zio.pkg"), manifest);
        let out = self.run_ok_args(&["pkg", "install"], &self.project);
        println!(
            "# command: zio pkg install (cwd {})",
            self.project.display()
        );
        assert!(out.contains("installed"), "install reports: {out}");
    }

    /// The sha256 the lock pinned for one pack.
    fn locked_sha(&self, key: &str) -> String {
        let lock = fs::read_to_string(self.project.join("zio.lock")).expect("lockfile exists");
        let section = format!("\"{key}\"");
        let start = lock.find(&section).expect("lock names the pack");
        let rest = &lock[start..];
        let sha_at = rest.find(":sha256").expect("lock records the digest");
        let rest = &rest[sha_at..];
        let open = rest.find('"').expect("digest string") + 1;
        let close = rest[open..].find('"').expect("digest string end") + open;
        rest[open..close].to_string()
    }

    /// The lock's digest for one pack, replaced by another of the same
    /// length. Only that pack's digest changes.
    fn replace_locked_digest(&self, key: &str, digest: &str) -> String {
        let lock = fs::read_to_string(self.project.join("zio.lock")).expect("lockfile exists");
        let section = format!("\"{key}\"");
        let start = lock.find(&section).expect("lock names the pack");
        let rest = &lock[start..];
        let sha_at = rest.find(":sha256 \"").expect("lock records the digest") + 9;
        let end = sha_at + 64;
        let mut tampered = String::with_capacity(lock.len());
        tampered.push_str(&lock[..start + sha_at]);
        tampered.push_str(digest);
        tampered.push_str(&lock[start + end..]);
        assert_ne!(tampered, lock, "the digest was not replaced");
        tampered
    }

    /// Run the application from `cwd`, granting only the project as the
    /// app root. No `--lib-dir`, no `ZIO_PATH`: the lock graph is the
    /// only source of the dependency.
    fn run_app(&self, cwd: &Path) -> Output {
        let app = self.project.join("app.zio");
        self.run_args(
            &[
                "--app",
                app.to_str().expect("app path"),
                "--app-root",
                self.project.to_str().expect("project path"),
            ],
            cwd,
        )
    }

    fn app_stdout(&self, cwd: &Path) -> String {
        let output = self.run_app(cwd);
        assert!(
            output.status.success(),
            "the app failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        String::from_utf8_lossy(&output.stdout).to_string()
    }

    /// The app must be refused, and its entry must not have run.
    fn app_refused(&self, cwd: &Path) -> String {
        let output = self.run_app(cwd);
        assert!(
            !output.status.success(),
            "the app unexpectedly succeeded:\nstdout: {}",
            String::from_utf8_lossy(&output.stdout),
        );
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stderr),
            String::from_utf8_lossy(&output.stdout)
        );
        assert!(
            !text.contains("app-fetch:"),
            "the app entry ran despite the refusal: {text}"
        );
        println!("# refusal: {}", text.lines().next().unwrap_or_default());
        text
    }

    /// A directory that is not the project — the working directory of
    /// a launcher that knows nothing about the project's location.
    fn unrelated_cwd(&self) -> PathBuf {
        let elsewhere = self.root.join("elsewhere");
        fs::create_dir_all(&elsewhere).expect("create unrelated directory");
        elsewhere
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
    let http = Pack::new("vendor/http", "2.0.0")
        .file("vendor/http/client.zio", CLIENT_V2)
        .file(
            "vendor/http/util.zio",
            "(module vendor/http/util (export [u-tag]))\n(defun u-tag () \"pack-util\")\n",
        )
        .dep("json", "vendor/json", "^1.0.0");
    let json = Pack::new("vendor/json", "1.0.0").file("vendor/json/codec.zio", CODEC);
    let http_sha = sandbox.pack_archive(&http);
    let json_sha = sandbox.pack_archive(&json);
    sandbox.write_registry(&[(http, http_sha), (json, json_sha)]);
    sandbox.install(
        "{:schema 1\n :name \"demo/app\"\n :deps {:http {:package \"vendor/http\" :version \"^2.0.0\"}}}\n",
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
    // Same package, two majors: the identity tuple keeps them apart.
    let v2 = Pack::new("vendor/http", "2.0.0").file("vendor/http/client.zio", CLIENT_V2);
    let v1 = Pack::new("vendor/http", "1.0.0").file("vendor/http/client.zio", CLIENT_V1);
    let v2_sha = sandbox.pack_archive(&v2);
    let v1_sha = sandbox.pack_archive(&v1);
    sandbox.write_registry(&[(v2, v2_sha), (v1, v1_sha)]);
    // Two aliases, one package, two majors — the alias is the local
    // name, the major is the identity.
    sandbox.install(
        "{:schema 1\n :name \"demo/app\"\n\
         \x20 :deps {:http {:package \"vendor/http\" :version \"^2.0.0\"}\n\
         \x20       :old-http {:package \"vendor/http\" :version \"^1.0.0\"}}}\n",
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
    let http = Pack::new("vendor/http", "2.0.0").file("vendor/http/client.zio", CLIENT_V2);
    let http_sha = sandbox.pack_archive(&http);
    sandbox.write_registry(&[(http, http_sha)]);
    sandbox.install(
        "{:schema 1 :name \"legacy/app\" :deps {:http {:package \"vendor/http\" :version \"^2.0.0\"}}}\n",
    );
    // Schema-1 lock: bare package key, no :deps edges, no :foreign. The
    // digest is the one the install pinned — only the schema changes.
    let sha = sandbox.locked_sha("vendor/http@2");
    sandbox.write(
        &sandbox.project.join("zio.lock"),
        &format!(
            "{{:schema 1 :packs {{\"vendor/http\" {{:version \"2.0.0\" :sha256 \"{sha}\"}}}}}}\n"
        ),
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

// ── The application face (R2) ────────────────────────────────────

/// The packs the application-face cases publish: vendor/http@2 (whose
/// own client module requires its declared vendor/json child through
/// a module header), vendor/http@1, and vendor/json@1.
fn publish_app_packs(sandbox: &Sandbox) {
    let http2 = Pack::new("vendor/http", "2.0.0")
        .file(
            "vendor/http/client.zio",
            "(module vendor/http/client\n\
            \x20 (require [vendor/json/codec :as json])\n\
            \x20 (export [fetch]))\n\
             (println \"load:http-client-v2\")\n\
             (defun fetch (url) (str \"http2/\" url (json/encode \"\")))\n",
        )
        .dep("json", "vendor/json", "^1.0.0");
    let http1 = Pack::new("vendor/http", "1.0.0").file(
        "vendor/http/client.zio",
        "(module vendor/http/client (export [fetch]))\n\
         (println \"load:http-client-v1\")\n\
         (defun fetch (url) (str \"http1/\" url))\n",
    );
    let json = Pack::new("vendor/json", "1.0.0").file("vendor/json/codec.zio", CODEC);
    let http2_sha = sandbox.pack_archive(&http2);
    let http1_sha = sandbox.pack_archive(&http1);
    let json_sha = sandbox.pack_archive(&json);
    sandbox.write_registry(&[(http2, http2_sha), (http1, http1_sha), (json, json_sha)]);
}

/// A project with one locked dependency, installed for real, whose
/// application entry lives inside the project and reaches the pack
/// through a module header.
fn seed_app_project(sandbox: &Sandbox) {
    publish_app_packs(sandbox);
    sandbox.install(
        "{:schema 1\n :name \"demo/app\"\n :deps {:http {:package \"vendor/http\" :version \"^2.0.0\"}}}\n",
    );
    // The project's own module: its header requires the pack, and its
    // relative and self-anchored siblings.
    sandbox.write(
        &sandbox.project.join("demo/util.zio"),
        "(module demo/util (export [tag]))\n(println \"load:demo-util\")\n(defun tag () \"util-ok\")\n",
    );
    sandbox.write(
        &sandbox.project.join("config.zio"),
        "(module config (export [cfg-name]))\n(println \"load:demo-config\")\n(def cfg-name \"cfg-ok\")\n",
    );
    sandbox.write(
        &sandbox.project.join("demo/entry.zio"),
        "(module demo/entry\n\
        \x20 (require [./util :as u]\n\
        \x20          [self/config :as cfg]\n\
        \x20          [vendor/http/client@2 :as http])\n\
        \x20 (export [run]))\n\
        \x20(defun run () (str (u/tag) \"|\" cfg/cfg-name \"|\" (http/fetch \"x\")))\n",
    );
    sandbox.write(
        &sandbox.project.join("app.zio"),
        "(require [demo/entry :as e])\n\
         (defun main (argv config)\n\
         \x20 (println \"app-fetch:\" (e/run)))\n",
    );
}

/// The same project, declaring both majors of vendor/http.
fn seed_two_major_app_project(sandbox: &Sandbox) {
    publish_app_packs(sandbox);
    sandbox.install(
        "{:schema 1\n :name \"demo/app\"\n\
         \x20 :deps {:http {:package \"vendor/http\" :version \"^2.0.0\"}\n\
         \x20       :old {:package \"vendor/http\" :version \"^1.0.0\"}}}\n",
    );
    sandbox.write(
        &sandbox.project.join("demo/entry.zio"),
        "(module demo/entry\n\
        \x20 (require [vendor/http/client@2 :as http2]\n\
        \x20          [vendor/http/client@1 :as http1])\n\
        \x20 (export [run]))\n\
        \x20(defun run () (str (http2/fetch \"x\") \"|\" (http1/fetch \"x\")))\n",
    );
    sandbox.write(
        &sandbox.project.join("app.zio"),
        "(require [demo/entry :as e])\n\
         (defun main (argv config)\n\
         \x20 (println \"app-fetch:\" (e/run)))\n",
    );
}

#[test]
fn app_resolves_the_locked_dependency_from_an_unrelated_directory() {
    let sandbox = Sandbox::fresh();
    seed_app_project(&sandbox);
    // The working directory is unrelated: the project root comes from
    // the application's own tree, never from the shell's location.
    let elsewhere = sandbox.unrelated_cwd();
    println!(
        "# command: zio --app app.zio --app-root PROJECT  (cwd {})",
        elsewhere.display()
    );
    let out = sandbox.app_stdout(&elsewhere);
    assert!(out.contains("app-fetch: util-ok|cfg-ok|http2/x"), "{out}");
    assert_eq!(out.matches("load:http-client-v2").count(), 1, "{out}");
}

#[test]
fn app_loads_a_transitive_pack_edge_from_an_unrelated_directory() {
    let sandbox = Sandbox::fresh();
    seed_app_project(&sandbox);
    let elsewhere = sandbox.unrelated_cwd();
    println!(
        "# command: zio --app app.zio --app-root PROJECT  (cwd {}; the pack requires its own declared child)",
        elsewhere.display()
    );
    let out = sandbox.app_stdout(&elsewhere);
    // vendor/http@2's client module requires vendor/json/codec through
    // its own module header: the transitive edge is authorized by the
    // pack's declared deps, not by the project's manifest.
    assert!(out.contains("load:json-codec"), "{out}");
    assert_eq!(out.matches("load:json-codec").count(), 1, "{out}");
    assert!(out.contains("json<>"), "{out}");
}

#[test]
fn app_face_keeps_two_majors_apart() {
    let sandbox = Sandbox::fresh();
    seed_two_major_app_project(&sandbox);
    let elsewhere = sandbox.unrelated_cwd();
    println!(
        "# command: zio --app app.zio --app-root PROJECT  (cwd {}; both majors declared)",
        elsewhere.display()
    );
    let out = sandbox.app_stdout(&elsewhere);
    assert!(out.contains("app-fetch: http2/xjson<>|http1/x"), "{out}");
    assert_eq!(out.matches("load:http-client-v2").count(), 1, "{out}");
    assert_eq!(out.matches("load:http-client-v1").count(), 1, "{out}");
}

#[test]
fn an_unversioned_require_of_two_majors_is_refused_on_the_app_face() {
    let sandbox = Sandbox::fresh();
    seed_two_major_app_project(&sandbox);
    sandbox.write(
        &sandbox.project.join("demo/entry.zio"),
        "(module demo/entry\n\
        \x20 (require [vendor/http/client :as http])\n\
        \x20 (export [run]))\n\
        \x20(defun run () (http/fetch \"x\"))\n",
    );
    let elsewhere = sandbox.unrelated_cwd();
    println!(
        "# command: zio --app app.zio --app-root PROJECT  (cwd {}; unversioned require of two majors)",
        elsewhere.display()
    );
    let error = sandbox.app_refused(&elsewhere);
    assert!(
        error.contains("majors") && error.contains("write the major explicitly"),
        "unexpected error: {error}"
    );
}

#[test]
fn a_missing_lock_is_refused_before_the_app_runs() {
    let sandbox = Sandbox::fresh();
    seed_app_project(&sandbox);
    fs::remove_file(sandbox.project.join("zio.lock")).expect("remove the lock");
    println!("# command: zio --app app.zio  (the project lost its lock)");
    let error = sandbox.app_refused(&sandbox.root);
    assert!(
        error.contains("zio.lock") || error.contains("lock"),
        "the refusal names the lock: {error}"
    );
}

#[test]
fn a_missing_pack_is_refused_before_the_app_runs() {
    let sandbox = Sandbox::fresh();
    seed_app_project(&sandbox);
    fs::remove_dir_all(sandbox.home.join("packs/vendor/http/2.0.0"))
        .expect("remove the cached pack");
    println!("# command: zio --app app.zio  (the locked pack is not in the cache)");
    let error = sandbox.app_refused(&sandbox.root);
    assert!(
        error.contains("vendor/http") && error.contains("cache"),
        "the refusal names the missing pack: {error}"
    );
}

#[test]
fn a_digest_the_cache_does_not_match_is_refused() {
    let sandbox = Sandbox::fresh();
    seed_app_project(&sandbox);
    // The lock now pins a digest the cache was not extracted from.
    let tampered = sandbox.replace_locked_digest("vendor/http@2", &"0".repeat(64));
    fs::write(sandbox.project.join("zio.lock"), tampered).expect("write the tampered lock");
    println!("# command: zio --app app.zio  (the lock pins another digest)");
    let error = sandbox.app_refused(&sandbox.root);
    assert!(
        error.contains("vendor/http") && error.contains(&"0".repeat(64)),
        "the refusal names the pinned digest: {error}"
    );
}

#[test]
fn a_polluted_cache_is_refused() {
    let sandbox = Sandbox::fresh();
    seed_app_project(&sandbox);
    // An extra file in the cached tree: the cache is no longer the
    // locked bytes.
    fs::write(
        sandbox
            .home
            .join("packs/vendor/http/2.0.0/vendor/http/extra.zio"),
        "(def smuggled 1)\n",
    )
    .expect("pollute the cache");
    println!("# command: zio --app app.zio  (the cache holds an unlisted file)");
    let error = sandbox.app_refused(&sandbox.root);
    assert!(
        error.contains("vendor/http") && error.contains("extra.zio"),
        "the refusal names the pollution: {error}"
    );
}

#[test]
fn a_dangling_edge_is_refused() {
    let sandbox = Sandbox::fresh();
    seed_app_project(&sandbox);
    // The lock's vendor/http@2 edge now points at a pack the lock does
    // not carry.
    let lock = fs::read_to_string(sandbox.project.join("zio.lock")).expect("lockfile exists");
    let tampered = lock.replace(
        ":deps {:json \"vendor/json@1\"}",
        ":deps {:json \"vendor/ghost@1\"}",
    );
    assert_ne!(tampered, lock, "the edge was not replaced");
    fs::write(sandbox.project.join("zio.lock"), tampered).expect("write the tampered lock");
    println!("# command: zio --app app.zio  (the lock carries a dangling edge)");
    let error = sandbox.app_refused(&sandbox.root);
    assert!(
        error.contains("ghost") && error.contains("edge"),
        "the refusal names the dangling edge: {error}"
    );
}

#[test]
fn an_undeclared_pack_is_refused_before_the_app_runs() {
    let sandbox = Sandbox::fresh();
    seed_app_project(&sandbox);
    // vendor/json is locked and cached, but only as vendor/http@2's
    // transitive child: the application's own scope declares no edge to
    // it, so the granted cache root is not authorization.
    sandbox.write(
        &sandbox.project.join("app.zio"),
        "(require [vendor/json/codec :as json])\n\
         (defun main (argv config)\n\
         \x20 (println \"app-fetch:\" (json/encode \"x\")))\n",
    );
    println!("# command: zio --app app.zio  (the app requires an undeclared pack)");
    let error = sandbox.app_refused(&sandbox.root);
    assert!(
        error.contains("not a declared dependency"),
        "unexpected error: {error}"
    );
}

#[test]
fn a_wrong_identity_is_refused_before_the_app_runs() {
    let sandbox = Sandbox::fresh();
    seed_app_project(&sandbox);
    // The project declares vendor/http ^2; the app asks for a major the
    // lock does not carry.
    sandbox.write(
        &sandbox.project.join("app.zio"),
        "(require [vendor/http/client@7 :as http])\n\
         (defun main (argv config)\n\
         \x20 (println \"app-fetch:\" (http/fetch \"x\")))\n",
    );
    println!("# command: zio --app app.zio  (the app asks for a major the lock does not pin)");
    let error = sandbox.app_refused(&sandbox.root);
    assert!(
        error.contains("vendor/http/client@7") && error.contains("no declared dependency"),
        "unexpected error: {error}"
    );
}

#[test]
fn an_app_outside_any_project_still_runs() {
    let sandbox = Sandbox::fresh();
    // A standalone app: no manifest, no lock, no cache, no project.
    let app = sandbox.root.join("standalone.zio");
    sandbox.write(
        &app,
        "(defun main (argv config)\n\
         \x20 (println \"standalone-ok\"))\n",
    );
    println!("# command: zio --app standalone.zio  (no project anywhere)");
    let output = sandbox.run_args(
        &[
            "--app",
            app.to_str().expect("app path"),
            "--app-root",
            sandbox.root.to_str().expect("root path"),
        ],
        &sandbox.root,
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "the standalone app failed:\nstdout: {stdout}\nstderr: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    assert!(stdout.contains("standalone-ok"), "{stdout}");
}

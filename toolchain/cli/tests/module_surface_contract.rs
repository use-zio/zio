//! ADR-098 / R-MOD-14 module-surface contract: the unique literal file
//! header, the script and REPL boundaries, static shape refusal, and
//! import isolation. Every case runs the real `zio` binary in a
//! temporary tree and prints the command it ran, so an acceptance
//! record can cite it.
//!
//! Target shape (the ADR-096/097/098 one-shot switch): an importable
//! file's first form is the unique literal module header
//! `(module M (require [...]) (export [...]))`; the same-level top-level
//! forms after it are the module body. Headerless source is a script or
//! interactive input, never an importable module. A shape error is
//! refused before the body runs, so a body side effect must never
//! appear next to the diagnostic.
//!
//! Before the switch this file is expected red: the current runtime
//! accepts the wrapped `(module M … body …)` form and rejects
//! header-form modules whose body is a sibling form. The assertions
//! describe the post-switch contract, not today's behavior.

use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// A module fixture: the header is the only first form, the body is
/// the sibling forms after it.
const UTIL: &str = "\
(module app/util (export [helper]))
(println \"LOAD:util\")
(def helper \"util-helper\")
";

/// The ADR-098 worked example: the header's require clause gates the
/// qualified access the body uses from its first form on.
const SERVER: &str = "\
(module app/server (require [app/util :as u]) (export [run]))
(def run (str \"server-\" u/helper))
";

struct Sandbox {
    root: PathBuf,
    home: PathBuf,
}

impl Sandbox {
    fn fresh() -> Sandbox {
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let root =
            std::env::temp_dir().join(format!("zio-module-surface-{}-{}", std::process::id(), id));
        let home = root.join("home");
        fs::create_dir_all(root.join("app")).expect("create sandbox tree");
        fs::create_dir_all(&home).expect("create sandbox home");
        Sandbox { root, home }
    }

    fn write(&self, rel: &str, source: &str) -> PathBuf {
        let path = self.root.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create fixture dir");
        }
        fs::write(&path, source).expect("write fixture");
        path
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_zio"));
        command
            .current_dir(&self.root)
            .env_remove("ZIO_PATH")
            .env("ZIO_HOME", &self.home)
            .env("RUST_MIN_STACK", "134217728");
        command
    }

    fn run_file(&self, rel: &str) -> Output {
        println!("# command: zio {rel}  (cwd {})", self.root.display());
        self.command()
            .arg(self.root.join(rel))
            .output()
            .expect("run zio")
    }

    fn script(&self, rel: &str, source: &str) -> Output {
        self.write(rel, source);
        self.run_file(rel)
    }

    /// Feed one REPL session; stdout and stderr are both kept because a
    /// rejected input reports on stderr and the session goes on.
    fn repl(&self, inputs: &[&str]) -> Output {
        println!("# command: zio  (REPL pipe, cwd {})", self.root.display());
        let mut child = self
            .command()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn zio REPL");
        {
            let stdin = child.stdin.as_mut().expect("piped stdin");
            for input in inputs {
                writeln!(stdin, "{input}").expect("write REPL input");
            }
        }
        child.wait_with_output().expect("REPL run")
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn stdout_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// The values a REPL printed: strip every `zio> ` prompt prefix and keep
/// the non-empty remainder (a rejected turn leaves the next prompt on
/// the same stdout line).
fn repl_values(stdout: &str) -> Vec<String> {
    stdout
        .lines()
        .flat_map(|line| line.split("zio> "))
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .collect()
}

/// A refusal: non-zero exit, a typed diagnostic, and no side effect.
fn assert_refused(output: &Output, markers: &[&str], what: &str) {
    let stdout = stdout_of(output);
    let stderr = stderr_of(output);
    assert!(
        !output.status.success(),
        "{what}: expected a refusal.\nstdout: {stdout}\nstderr: {stderr}"
    );
    for marker in markers {
        assert!(
            !stdout.contains(marker),
            "{what}: the refused load must not reach {marker:?}.\nstdout: {stdout}"
        );
    }
    assert!(
        !stderr.trim().is_empty(),
        "{what}: a refusal must carry a diagnostic.\nstderr: {stderr}"
    );
    assert!(
        !stderr.contains("panicked"),
        "{what}: refusal must be a typed diagnostic, not a panic.\nstderr: {stderr}"
    );
}

/// A module-surface shape refusal: refused before the body runs, so
/// none of the body markers may appear, and the diagnostic names the
/// module surface.
fn assert_shape_refusal(output: &Output, markers: &[&str], what: &str) {
    assert_refused(output, markers, what);
    let stderr = stderr_of(output);
    let lower = stderr.to_lowercase();
    assert!(
        ["module", "header", "declaration"]
            .iter()
            .any(|word| lower.contains(word)),
        "{what}: the diagnostic must name the module surface.\nstderr: {stderr}"
    );
}

// ── Positive: the header form and the script face ──────────────────

#[test]
fn header_form_is_the_only_module_surface() {
    let sandbox = Sandbox::fresh();
    sandbox.write("app/util.zio", UTIL);
    sandbox.write("app/server.zio", SERVER);

    // The module body is the sibling form after the header.
    let out = sandbox.script(
        "use-util.zio",
        "(require [app/util :as u])\n(println u/helper)\n",
    );
    let stdout = stdout_of(&out);
    assert!(
        out.status.success(),
        "a header-form module must be importable:\nstdout: {stdout}\nstderr: {}",
        stderr_of(&out)
    );
    assert!(stdout.contains("util-helper"), "{stdout}");
    assert_eq!(stdout.matches("LOAD:util").count(), 1, "{stdout}");

    // The header's require clause gates qualified access from the first
    // body form on; the caller only needs the module itself.
    let out = sandbox.script(
        "use-server.zio",
        "(require [app/server :as s])\n(println s/run)\n",
    );
    let stdout = stdout_of(&out);
    assert!(
        out.status.success(),
        "a header require must gate the body's qualified access:\nstdout: {stdout}\nstderr: {}",
        stderr_of(&out)
    );
    assert!(stdout.contains("server-util-helper"), "{stdout}");
    assert_eq!(stdout.matches("LOAD:util").count(), 1, "{stdout}");
}

#[test]
fn repeated_require_loads_the_module_body_once() {
    let sandbox = Sandbox::fresh();
    sandbox.write("app/util.zio", UTIL);
    let out = sandbox.script(
        "twice.zio",
        "(require [app/util :as u])\n\
         (require [app/util :as u])\n\
         (println u/helper)\n",
    );
    let stdout = stdout_of(&out);
    assert!(
        out.status.success(),
        "a repeated require is idempotent:\nstdout: {stdout}\nstderr: {}",
        stderr_of(&out)
    );
    assert_eq!(
        stdout.matches("LOAD:util").count(),
        1,
        "the module body must run once, not per require: {stdout}"
    );
    assert!(stdout.contains("util-helper"), "{stdout}");
}

#[test]
fn header_without_clauses_is_a_module_with_an_empty_export_surface() {
    let sandbox = Sandbox::fresh();
    // No require/export clauses: the header is still the whole header
    // and the sibling forms are the body.
    sandbox.write("app/bare.zio", "(module app/bare)\n(def x \"bare-ok\")\n");

    let out = sandbox.script(
        "require-bare.zio",
        "(require [app/bare :as b])\n(println \"REQUIRED-BARE\")\n",
    );
    let stdout = stdout_of(&out);
    assert!(
        out.status.success(),
        "a clause-free header is a valid module:\nstdout: {stdout}\nstderr: {}",
        stderr_of(&out)
    );
    assert!(stdout.contains("REQUIRED-BARE"), "{stdout}");

    // Default private: the body binding is not exported without a clause.
    let out = sandbox.script("refer-bare.zio", "(require [app/bare :refer [x]])\n");
    assert_refused(&out, &[], "a clause-free module exports nothing");
    assert!(
        stderr_of(&out).contains("x"),
        "the diagnostic must name the private binding.\nstderr: {}",
        stderr_of(&out)
    );
}

#[test]
fn quoted_module_form_is_data_not_a_declaration() {
    let sandbox = Sandbox::fresh();
    let out = sandbox.script(
        "quote.zio",
        "(println '(module ghost (require [x :as y])))\n",
    );
    let stdout = stdout_of(&out);
    assert!(
        out.status.success(),
        "quoted data is not a module declaration:\nstdout: {stdout}\nstderr: {}",
        stderr_of(&out)
    );
    assert!(stdout.contains("(module ghost"), "{stdout}");

    // The quoted form registered nothing: there is no importable module.
    let out = sandbox.script(
        "import-ghost.zio",
        "(require [ghost :as g])\n(println \"IMPORTED-GHOST\")\n",
    );
    assert_refused(
        &out,
        &["IMPORTED-GHOST"],
        "a quoted module form builds no module",
    );
}

// ── Negative: header shape errors are static ───────────────────────

#[test]
fn wrapped_module_form_is_rejected_statically() {
    let sandbox = Sandbox::fresh();
    // Old wrapped shape: declaration and body inside one form.
    sandbox.write(
        "app/wrapped.zio",
        "(module app/wrapped (export [run]) (println \"WRAPPED-BODY-RAN\") (def run 1))\n",
    );

    let out = sandbox.run_file("app/wrapped.zio");
    assert_shape_refusal(&out, &["WRAPPED-BODY-RAN"], "wrapped module form");

    // The refused file is not importable either.
    let out = sandbox.script(
        "import-wrapped.zio",
        "(require [app/wrapped :as w])\n(println \"IMPORTED-WRAPPED\")\n",
    );
    assert_shape_refusal(&out, &["IMPORTED-WRAPPED"], "wrapped module form, imported");
}

#[test]
fn second_module_header_is_rejected_statically() {
    let sandbox = Sandbox::fresh();
    // Both headers are shape-correct on their own; only the second one
    // is the offense.
    sandbox.write(
        "app/two-head.zio",
        "(module app/two-head)\n\
         (println \"BODY-BEFORE-SECOND-HEADER\")\n\
         (module app/second)\n\
         (println \"BODY-AFTER-SECOND-HEADER\")\n",
    );
    let out = sandbox.run_file("app/two-head.zio");
    assert_shape_refusal(
        &out,
        &["BODY-BEFORE-SECOND-HEADER", "BODY-AFTER-SECOND-HEADER"],
        "second module header",
    );
}

#[test]
fn nested_module_header_is_rejected_statically() {
    let sandbox = Sandbox::fresh();
    sandbox.write(
        "app/nested.zio",
        "(module app/nested)\n\
         (println \"BODY-BEFORE-NESTED-HEADER\")\n\
         (do (module app/innermost) (println \"NESTED-RAN\"))\n",
    );
    let out = sandbox.run_file("app/nested.zio");
    assert_shape_refusal(
        &out,
        &["BODY-BEFORE-NESTED-HEADER", "NESTED-RAN"],
        "nested module header",
    );
}

#[test]
fn module_declarations_in_the_body_are_rejected_statically() {
    // Decision 2: require/export/reexport declarations belong to the
    // header only. Each file keeps a marker before the declaration so a
    // runtime that executes the body first is caught.
    let cases = [
        (
            "app/body-require.zio",
            "(module app/body-require)\n\
             (println \"BODY-BEFORE-REQUIRE\")\n\
             (require [app/util :as u])\n",
            "BODY-BEFORE-REQUIRE",
            "require",
        ),
        (
            "app/body-export.zio",
            "(module app/body-export)\n\
             (println \"BODY-BEFORE-EXPORT\")\n\
             (export helper)\n",
            "BODY-BEFORE-EXPORT",
            "export",
        ),
        (
            "app/body-reexport.zio",
            "(module app/body-reexport)\n\
             (println \"BODY-BEFORE-REEXPORT\")\n\
             (reexport [app/util])\n",
            "BODY-BEFORE-REEXPORT",
            "reexport",
        ),
    ];
    for (file, source, marker, declaration) in cases {
        let sandbox = Sandbox::fresh();
        sandbox.write("app/util.zio", UTIL);
        sandbox.write(file, source);
        let out = sandbox.run_file(file);
        assert_shape_refusal(&out, &[marker], &format!("({declaration} …) in the body"));
    }
}

#[test]
fn macro_generated_module_header_is_rejected_statically() {
    let sandbox = Sandbox::fresh();
    // Decision 1: a module declaration produced by macro expansion is
    // not a module header — only the literal first form is.
    sandbox.write(
        "app/macro.zio",
        "(defmacro mkmod () '(module app/mk))\n\
         (println \"BODY-BEFORE-MACRO\")\n\
         (mkmod)\n",
    );
    let out = sandbox.run_file("app/macro.zio");
    assert_shape_refusal(
        &out,
        &["BODY-BEFORE-MACRO"],
        "macro-generated module header",
    );
}

#[test]
fn module_declaration_inside_an_expression_is_rejected() {
    let sandbox = Sandbox::fresh();
    // Decision 1: a module declaration cannot be embedded in an
    // expression; the body may contain ordinary expressions only.
    sandbox.write(
        "app/embedded.zio",
        "(println \"BODY-BEFORE-EMBED\")\n\
         (let ((m (module app/embedded))) (println \"EMBEDDED-RAN\"))\n",
    );
    let out = sandbox.run_file("app/embedded.zio");
    assert_shape_refusal(
        &out,
        &["BODY-BEFORE-EMBED", "EMBEDDED-RAN"],
        "module form embedded in an expression",
    );
}

// ── Negative: headerless source and path identity ──────────────────

#[test]
fn headerless_file_is_not_an_importable_module() {
    let sandbox = Sandbox::fresh();
    sandbox.write("app/plain.zio", "(def plain-value 1)\n");

    // Not importable, even though the file exists under a granted root.
    let out = sandbox.script(
        "import-plain.zio",
        "(require [app/plain :as p])\n(println \"IMPORTED-HEADERLESS\")\n",
    );
    assert_shape_refusal(
        &out,
        &["IMPORTED-HEADERLESS"],
        "headerless file is not a module",
    );

    // `load` is text concatenation and stays legal.
    let out = sandbox.script(
        "load-plain.zio",
        "(load \"app/plain.zio\")\n(println plain-value)\n",
    );
    let stdout = stdout_of(&out);
    assert!(
        out.status.success(),
        "load of a headerless script stays legal:\nstdout: {stdout}\nstderr: {}",
        stderr_of(&out)
    );
    assert!(stdout.contains('1'), "{stdout}");

    // load does not establish a module identity: the same file is still
    // not importable afterwards.
    let out = sandbox.script(
        "load-then-import.zio",
        "(load \"app/plain.zio\")\n\
         (require [app/plain :as p])\n\
         (println \"IMPORTED-AFTER-LOAD\")\n",
    );
    assert_shape_refusal(
        &out,
        &["IMPORTED-AFTER-LOAD"],
        "load does not create a module",
    );
}

#[test]
fn module_file_must_match_its_declared_name() {
    let sandbox = Sandbox::fresh();
    // Decision 4: `/` is a path, and the file path must match the
    // declared name.
    sandbox.write(
        "app/mismatch.zio",
        "(module app/other (export [v]))\n(def v \"mismatch-ok\")\n",
    );
    let out = sandbox.script(
        "use-mismatch.zio",
        "(require [app/mismatch :as m])\n(println m/v)\n",
    );
    assert_shape_refusal(&out, &["mismatch-ok"], "declared name vs file path");
}

// ── Import isolation and the explicit export surface ───────────────

#[test]
fn import_surface_is_explicit() {
    let sandbox = Sandbox::fresh();
    sandbox.write("app/util.zio", UTIL);

    // `:as` registers the alias only; no bare name lands.
    let out = sandbox.script(
        "as-no-bare.zio",
        "(require [app/util :as u])\n\
         (println u/helper)\n\
         (println \"BARE-VISIBLE:\" helper)\n",
    );
    assert_refused(&out, &["BARE-VISIBLE:"], ":as lands no bare name");

    // `:refer` of a private name is refused.
    let out = sandbox.script(
        "refer-private.zio",
        "(require [app/util :refer [hidden]])\n",
    );
    assert_refused(&out, &[], ":refer of a private name");
    assert!(
        stderr_of(&out).contains("hidden"),
        "the diagnostic must name the private binding.\nstderr: {}",
        stderr_of(&out)
    );

    // A fully-qualified name still needs a prior require.
    let out = sandbox.script("qualified-no-require.zio", "(println app/util/helper)\n");
    assert_refused(&out, &["util-helper"], "qualified name without require");
}

#[test]
fn module_does_not_capture_the_requiring_script_bindings() {
    let sandbox = Sandbox::fresh();
    // Decision 3 / R-MOD-14: a module sees the prelude, its explicit
    // deps and itself — never the requiring script's private bindings.
    sandbox.write(
        "app/capture.zio",
        "(module app/capture (export [peek]))\n(def peek leak-name)\n",
    );
    let out = sandbox.script(
        "leak-script.zio",
        "(def leak-name \"leaked\")\n\
         (require [app/capture :as c])\n\
         (println \"AFTER-REQUIRE\")\n",
    );
    assert_refused(&out, &["AFTER-REQUIRE"], "module captures script binding");
    assert!(
        stderr_of(&out).contains("leak-name"),
        "the diagnostic must name the captured binding.\nstderr: {}",
        stderr_of(&out)
    );
}

#[test]
fn module_does_not_see_undeclared_modules() {
    let sandbox = Sandbox::fresh();
    sandbox.write("app/util.zio", UTIL);
    // No implicit sibling/parent import: `helper` is only reachable
    // through an explicit require.
    sandbox.write(
        "app/sibling.zio",
        "(module app/sibling (export [peek]))\n(def peek helper)\n",
    );
    let out = sandbox.script(
        "use-sibling.zio",
        "(require [app/sibling :as s])\n(println s/peek)\n",
    );
    assert_refused(&out, &["util-helper"], "implicit sibling module import");
}

// ── REPL boundaries ────────────────────────────────────────────────

#[test]
fn repl_require_loads_a_module_file() {
    let sandbox = Sandbox::fresh();
    sandbox.write("app/util.zio", UTIL);
    let out = sandbox.repl(&["(require [app/util :as u])", "(println u/helper)"]);
    let stdout = stdout_of(&out);
    assert!(
        out.status.success(),
        "the REPL must accept an explicit file require:\nstdout: {stdout}\nstderr: {}",
        stderr_of(&out)
    );
    assert!(stdout.contains("LOAD:util"), "{stdout}");
    assert!(stdout.contains("util-helper"), "{stdout}");
}

#[test]
fn repl_bare_module_form_is_rejected_and_session_unchanged() {
    let sandbox = Sandbox::fresh();
    // The header itself is shape-correct; the offense is that a bare
    // module form may not open or switch a REPL session.
    let out = sandbox.repl(&["(module M)", "(println \"alive\")", "(println M/x)"]);
    let stdout = stdout_of(&out);
    let stderr = stderr_of(&out);
    assert!(
        stderr.to_lowercase().contains("module"),
        "a bare module form must be refused with a module diagnostic.\nstderr: {stderr}"
    );
    assert!(stdout.contains("alive"), "{stdout}");
    // The refused declaration did not register a module: the qualified
    // access after it fails, so no value `1` is printed.
    assert!(
        stderr.to_lowercase().contains("m/x"),
        "the rejected bare module must not be reachable afterwards.\nstderr: {stderr}"
    );
    assert!(
        !repl_values(&stdout).iter().any(|value| value == "1"),
        "a rejected bare module must not register M: {stdout}"
    );
}

#[test]
fn repl_module_does_not_capture_repl_bindings() {
    let sandbox = Sandbox::fresh();
    sandbox.write(
        "app/capture.zio",
        "(module app/capture (export [peek]))\n(def peek repl-secret)\n",
    );
    let out = sandbox.repl(&[
        "(def repl-secret 9)",
        "(require [app/capture :as c])",
        "(println \"alive\")",
    ]);
    let stdout = stdout_of(&out);
    let stderr = stderr_of(&out);
    assert!(
        stderr.to_lowercase().contains("repl-secret"),
        "a module loaded from the REPL must not see REPL-private bindings.\nstderr: {stderr}"
    );
    assert!(stdout.contains("alive"), "{stdout}");
}

// Bounded mode must keep a single NDJSON frame even when a dependency prints.
fn bounded(tree: &Sandbox, args: &[&str], source: &str, success: bool) -> String {
    let script = tree.write("candidate.zio", source);
    let output = tree
        .command()
        .env("ZIO_PATH", &tree.root)
        .args(["--step-limit", "300000"])
        .args(args)
        .arg(script)
        .output()
        .expect("run bounded candidate");
    let stdout = stdout_of(&output);
    assert_eq!(
        output.status.success(),
        success,
        "{stdout} {}",
        stderr_of(&output)
    );
    assert_eq!(stdout.lines().count(), 1, "{stdout}");
    stdout
}

#[test]
fn bounded_entry_loads_only_explicit_roots_in_order() {
    let tree = Sandbox::fresh();
    tree.write(
        "app/util.zio",
        "(module app/util (export [helper])) (def helper 0)",
    );
    tree.write("first/app/util.zio", UTIL);
    tree.write(
        "second/app/util.zio",
        "(module app/util (export [helper])) (def helper 1)",
    );
    tree.write("second/app/server.zio", SERVER);
    let source = "(require [app/server :as s]) (defun main () s/run)";
    let text = bounded(
        &tree,
        &[
            "--entry",
            "main",
            "--lib-dir",
            "first",
            "--lib-dir",
            "second",
        ],
        source,
        true,
    );
    let frame = zio_core::builtins::json::parse_str(&text).unwrap();
    assert_eq!(frame["status"], "completed");
    assert_eq!(frame["result"], "server-util-helper");
    assert_eq!(frame["output"], "LOAD:util\n");
    assert!(frame["steps"].as_u64().unwrap() > 0);
}

#[test]
fn bounded_ignores_ambient_roots_and_rejects_invalid_grants_before_execution() {
    let tree = Sandbox::fresh();
    tree.write("app/util.zio", UTIL);
    let text = bounded(&tree, &["--emit-framed"], "(require [app/util])", false);
    let frame = zio_core::builtins::json::parse_str(&text).unwrap();
    assert!(
        frame["error"]
            .as_str()
            .unwrap()
            .contains("module not found")
    );
    assert_eq!(frame["output"], "");
    for flag in [["--lib-dir", "missing"], ["--timeout-ms", "0"]] {
        let text = bounded(
            &tree,
            &["--emit-framed", flag[0], flag[1]],
            "(println :unexpected)",
            false,
        );
        let frame = zio_core::builtins::json::parse_str(&text).unwrap();
        assert_eq!(frame["status"], "refused", "{text}");
        assert_eq!(frame["steps"], 0);
        assert_eq!(frame["output"], "");
    }
}

#[test]
fn bounded_module_root_does_not_grant_load() {
    let tree = Sandbox::fresh();
    tree.write("lib/extra.zio", "(println :unexpected)");
    for source in ["(load \"lib/extra.zio\")", "(require [app/run])"] {
        tree.write(
            "lib/app/run.zio",
            "(module app/run) (load \"lib/extra.zio\")",
        );
        let text = bounded(&tree, &["--emit-framed", "--lib-dir", "lib"], source, false);
        let frame = zio_core::builtins::json::parse_str(&text).unwrap();
        assert!(
            frame["error"].as_str().unwrap().contains("FileRead"),
            "{text}"
        );
        assert_eq!(frame["output"], "");
    }
}

#[test]
fn bounded_nested_initialization_spends_the_candidate_budget() {
    let tree = Sandbox::fresh();
    tree.write("lib/app/run.zio", "(module app/run (require [app/work]))");
    tree.write(
        "lib/app/work.zio",
        "(module app/work) (println :start)
        (loop ((x 0)) (if (< x 200000) (recur (+ x 1)) x)) (println :end)",
    );
    let text = bounded(
        &tree,
        &["--emit-framed", "--lib-dir", "lib"],
        "(require [app/run])",
        false,
    );
    let frame = zio_core::builtins::json::parse_str(&text).unwrap();
    assert_eq!(frame["status"], "failed");
    assert!(
        frame["error"].as_str().unwrap().contains("step ceiling"),
        "{text}"
    );
    assert_eq!(frame["output"], ":start\n");
    assert!(frame["steps"].as_u64().unwrap() >= 300000);
}

#[cfg(unix)]
#[test]
fn bounded_refuses_module_symlink_outside_explicit_root() {
    let tree = Sandbox::fresh();
    let target = tree.write("other/util.zio", UTIL);
    fs::create_dir_all(tree.root.join("lib/app")).unwrap();
    std::os::unix::fs::symlink(target, tree.root.join("lib/app/util.zio")).unwrap();
    let text = bounded(
        &tree,
        &["--emit-framed", "--lib-dir", "lib"],
        "(require [app/util])",
        false,
    );
    let frame = zio_core::builtins::json::parse_str(&text).unwrap();
    assert!(
        frame["error"]
            .as_str()
            .unwrap()
            .contains("outside the granted roots"),
        "{text}"
    );
    assert_eq!(frame["output"], "");
}

#[test]
fn bounded_module_depth_is_independent_of_fuel() {
    let tree = Sandbox::fresh();
    tree.write(
        "lib/app/work.zio",
        "(module app/work) (println :start)
        (defun nested (x) (if (= x 0) 1 (+ 1 (nested (- x 1)))))
        (println (nested 200))",
    );
    let text = bounded(
        &tree,
        &["--emit-framed", "--lib-dir", "lib", "--depth-limit", "60"],
        "(require [app/work])",
        false,
    );
    let frame = zio_core::builtins::json::parse_str(&text).unwrap();
    assert!(
        frame["error"].as_str().unwrap().contains("depth ceiling"),
        "{text}"
    );
    assert_eq!(frame["output"], ":start\n");
    assert!(frame["steps"].as_u64().unwrap() < 300000);
}

#[test]
fn bounded_deadline_stops_work_without_exhausting_fuel() {
    let tree = Sandbox::fresh();
    let text = bounded(
        &tree,
        &["--emit-framed", "--timeout-ms", "1"],
        "(loop ((x 0)) (if (< x 200000) (recur (+ x 1)) x))",
        false,
    );
    let frame = zio_core::builtins::json::parse_str(&text).unwrap();
    assert_eq!(frame["status"], "failed");
    assert!(
        frame["error"].as_str().unwrap().contains("timeout"),
        "{text}"
    );
    assert!(frame["steps"].as_u64().unwrap() < 300000);
}

#[test]
fn bounded_invalid_result_preserves_output_and_fails_process() {
    let tree = Sandbox::fresh();
    let text = bounded(
        &tree,
        &["--entry", "main"],
        "(defun main () (println :entered) (fn (x) x))",
        false,
    );
    let frame = zio_core::builtins::json::parse_str(&text).unwrap();
    assert_eq!(frame["status"], "failed");
    assert_eq!(frame["output"], ":entered\n");
    assert_eq!(frame["error"], "result not representable as JSON");
    assert!(frame["steps"].as_u64().unwrap() > 0);
}

#[test]
fn bounded_file_write_is_denied_and_output_is_a_utf8_prefix() {
    let tree = Sandbox::fresh();
    let file = tree.write("lib/keep.txt", "original");
    let source = format!(
        "(loop ((i 0)) (if (< i 257) (do (print \"{}\") (recur (+ i 1))) nil))
         (println \"界\") (println :later) (spit {:?} \"changed\")",
        "x".repeat(255),
        file.to_string_lossy()
    );
    let text = bounded(
        &tree,
        &["--emit-framed", "--lib-dir", "lib"],
        &source,
        false,
    );
    let frame = zio_core::builtins::json::parse_str(&text).unwrap();
    assert_eq!(frame["status"], "refused");
    assert!(frame["error"].as_str().unwrap().contains("FileWrite"));
    assert_eq!(frame["output-truncated"], true);
    assert_eq!(frame["output"].as_str().unwrap(), "x".repeat(65535));
    assert_eq!(fs::read_to_string(file).unwrap(), "original");
}

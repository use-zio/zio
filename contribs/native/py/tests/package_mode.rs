//! Package mode: the launcher's pinned import roots and one owned session
//! per module, against the real interpreter and this repository's bridge.
//!
//! Everything here is offline and deterministic: the temp roots are built
//! by the test itself, so no network and no ambient site-packages are
//! involved. The real third-party wheel (`more-itertools`) is the separate
//! ignored test at the bottom — a one-off smoke, never a cargo-test fetch.
//!
//! What is asserted, in the substrate's own terms:
//!
//! * package mode runs `-I -S` and the launcher's roots are the only import
//!   source, so an ambient site-packages cannot satisfy an import;
//! * one session serves several exports of the same module and module-level
//!   state survives between them (no process per export);
//! * the eval-string route does not exist on this path — not in the Rust
//!   type, and refused by the bridge even for a hand-written frame;
//! * `PyPolicy::new` + `install` keep the `--app` / `py/eval` semantics
//!   exactly as before.

// Language values are `!Send` by design (ADR-014 same-thread discipline).
#![allow(clippy::arc_with_non_send_sync)]

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::json;
use zio_core::context::EvalContext;
use zio_core::env::Env;
use zio_core::error::EvalError;
use zio_core::gc::Gc;
use zio_core::io::StdIoHost;
use zio_core::value::Value;
use zio_py::{PyPackage, PyPolicy, export_name, install, module_name};

static NEXT_DIR: AtomicU64 = AtomicU64::new(1);

fn python3() -> Option<PathBuf> {
    let path = PathBuf::from("/usr/bin/python3");
    path.is_file().then_some(path)
}

fn bridge() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../python/bridge.py")
        .canonicalize()
        .expect("bridge.py exists beside this crate")
}

/// A private temp root for one test, holding the probe module.
fn probe_root(tag: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "zio_py_pkg_{tag}_{}_{}",
        std::process::id(),
        NEXT_DIR.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).expect("create probe root");
    root
}

/// The probe package: path/flag introspection, a stateful counter and a
/// variadic echo — enough to pin "roots only", "one session, many exports"
/// and the strict JSON value shape in one module.
fn write_probe_module(root: &Path) {
    fs::write(
        root.join("zpm_probe.py"),
        r#"import sys

STATE = {"count": 0}


def paths():
    return list(sys.path)


def flags():
    return [sys.flags.isolated, sys.flags.no_site, sys.flags.ignore_environment]


def bump():
    STATE["count"] += 1
    return STATE["count"]


def echo(*args):
    return list(args)


def pack(n):
    return {"n": n, "blob": bytes([n % 256]) * 2, "items": [n, n + 1]}


def unpack(payload):
    return [payload["n"], len(payload["blob"]), payload["blob"][0], payload["items"][1]]
"#,
    )
    .expect("write probe module");
}

fn policy_with_root(root: &Path) -> PyPolicy {
    PyPolicy::new(
        python3().expect("package mode probe needs /usr/bin/python3"),
        bridge(),
    )
    .with_import_roots([root.to_path_buf()])
}

fn value(json: serde_json::Value) -> Value {
    zio_core::builtins::json::from_json(json).expect("probe value is representable")
}

fn require_python() -> bool {
    if python3().is_none() {
        eprintln!("skipping package-mode probe: no /usr/bin/python3 on this machine");
        return false;
    }
    true
}

/// `-I -S` is the whole ambient question: isolated from `PYTHONPATH`, the
/// user site and the script directory, and with the interpreter's own
/// site-packages absent. The launcher root is the only entry added, in the
/// position site-packages would have held — so the standard library still
/// wins over a package of the same name.
#[test]
fn package_mode_imports_only_the_launcher_root() {
    if !require_python() {
        return;
    }
    let root = probe_root("roots");
    write_probe_module(&root);
    let package = PyPackage::start(policy_with_root(&root), "zpm_probe").expect("package session");

    let flags = package.call("flags", vec![]).expect("flags call");
    assert_eq!(
        flags,
        value(json!([1, 1, 1])),
        "package mode must run isolated (-I) with no site (-S) and no environment (-E)"
    );

    let paths = package.call("paths", vec![]).expect("paths call");
    let entries: Vec<String> = match paths {
        Value::Vector(items) => items
            .iter()
            .map(|item| match item {
                Value::String(text) => text.to_string(),
                other => panic!("sys.path entry must be a string, got {other:?}"),
            })
            .collect(),
        other => panic!("paths() must return a vector, got {other:?}"),
    };
    assert!(
        entries.iter().any(|entry| entry == &root.to_string_lossy()),
        "the launcher root must be on sys.path: {entries:?}"
    );
    assert!(
        !entries.iter().any(|entry| entry.contains("site-packages")),
        "no ambient site-packages may satisfy an import: {entries:?}"
    );
    // The standard library itself still imports (the probe module's own
    // `import sys` proves it, and the stdlib directory stays on the path).
    assert!(
        entries.iter().any(|entry| entry.contains("lib-dynload")),
        "the standard library path must survive package mode: {entries:?}"
    );
    let _ = fs::remove_dir_all(&root);
}

/// One process per module, not per export: module-level state built by the
/// first export is visible to the next call on the same session.
#[test]
fn one_session_serves_several_exports_with_module_state() {
    if !require_python() {
        return;
    }
    let root = probe_root("state");
    write_probe_module(&root);
    let package = PyPackage::start(policy_with_root(&root), "zpm_probe").expect("package session");

    assert_eq!(package.call("bump", vec![]).unwrap(), value(json!(1)));
    assert_eq!(
        package.call("bump", vec![]).unwrap(),
        value(json!(2)),
        "module state must survive between exports of one session"
    );
    assert_eq!(
        package
            .call(
                "echo",
                vec![value(json!(7)), value(json!("x")), value(json!(true))]
            )
            .unwrap(),
        value(json!([7, "x", true])),
        "arguments cross as strict JSON, exactly like py/call"
    );
    assert_eq!(package.module(), "zpm_probe");
    let _ = fs::remove_dir_all(&root);
}

/// The eval-string route does not exist in package mode — not on the Rust
/// type (there is no such method) and not at the bridge, which refuses the
/// op even when a hand-written frame names it.
#[test]
fn package_mode_refuses_the_eval_route() {
    if !require_python() {
        return;
    }
    let root = probe_root("evalref");
    write_probe_module(&root);
    let mut child = Command::new(python3().unwrap())
        .arg("-I")
        .arg("-S")
        .arg("-u")
        .arg(bridge())
        .arg("--site-dir")
        .arg(&root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn bridge in package mode");
    {
        let stdin = child.stdin.as_mut().expect("bridge stdin");
        writeln!(
            stdin,
            "{}",
            json!({"id": 1, "operation": {"op": "eval", "expression": "1 + 1"}})
        )
        .expect("write eval frame");
    }
    let output = child.wait_with_output().expect("bridge output");
    assert!(output.status.success(), "bridge must exit 0: {output:?}");
    let line = String::from_utf8_lossy(&output.stdout)
        .lines()
        .next()
        .expect("one reply line")
        .to_string();
    let reply: serde_json::Value = serde_json::from_str(&line).expect("reply is JSON");
    assert_eq!(reply["ok"], json!(false), "eval must be refused: {reply}");
    assert_eq!(
        reply["error"]["class"],
        json!("invalid-input"),
        "the refusal must be a typed input refusal: {reply}"
    );
    assert!(
        reply["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("import roots"),
        "the refusal must name the package-mode rule: {reply}"
    );
    let _ = fs::remove_dir_all(&root);
}

/// Names are validated where the host names them: a module is a dotted
/// identifier, an export is one segment, and neither can address a path.
#[test]
fn module_and_export_names_are_typed_rejections() {
    assert_eq!(module_name("zpm_probe").unwrap(), "zpm_probe");
    assert_eq!(module_name("pkg.sub.mod").unwrap(), "pkg.sub.mod");
    assert_eq!(export_name("echo").unwrap(), "echo");
    for bad in [
        "", "pkg/sub", "../mod", ".mod", "pkg.", "pkg..sub", "pkg-mod", "pkg mod",
    ] {
        let error = module_name(bad).expect_err("a non-identifier module must be refused");
        assert!(
            format!("{error}").contains("invalid-input"),
            "module {bad:?} must be a typed refusal: {error}"
        );
    }
    for bad in ["", "a.b", "with-dash", "with space", "9lives"] {
        let error = export_name(bad).expect_err("a non-identifier export must be refused");
        assert!(
            format!("{error}").contains("invalid-input"),
            "export {bad:?} must be a typed refusal: {error}"
        );
    }
}

/// Package mode never falls back to ambient imports: a session without a
/// launcher root, or with a root that is not a directory, is refused before
/// any interpreter starts.
#[test]
fn package_mode_requires_launcher_roots() {
    // `PyPackage` holds a live sidecar, so it is not `Debug`; the refusal is
    // extracted through a match instead of `expect_err`.
    fn refused(start: Result<PyPackage, EvalError>) -> EvalError {
        match start {
            Ok(_) => panic!("package mode must be refused without launcher roots"),
            Err(error) => error,
        }
    }

    let python = PathBuf::from("/usr/bin/python3");
    let no_roots = PyPolicy::new(python.clone(), bridge());
    let error = refused(PyPackage::start(no_roots, "zpm_probe"));
    assert!(
        format!("{error}").contains("invalid-input"),
        "the refusal must be typed: {error}"
    );
    assert!(
        format!("{error}").contains("import root"),
        "the refusal must name the root requirement: {error}"
    );

    let missing = PyPolicy::new(python, bridge())
        .with_import_roots([std::env::temp_dir().join("zio_py_pkg_absent_root")]);
    let error = refused(PyPackage::start(missing, "zpm_probe"));
    assert!(
        format!("{error}").contains("not reachable"),
        "the refusal must name the root: {error}"
    );
}

/// Close ends the one owned lifecycle: a later call is a typed refusal, and
/// `Drop` closes a session the caller left open.
#[test]
fn closed_package_session_refuses_further_calls() {
    if !require_python() {
        return;
    }
    let root = probe_root("closed");
    write_probe_module(&root);
    let package = PyPackage::start(policy_with_root(&root), "zpm_probe").expect("package session");
    assert_eq!(package.call("bump", vec![]).unwrap(), value(json!(1)));
    package.close().expect("close");
    let error = package
        .call("bump", vec![])
        .expect_err("a closed session must refuse");
    assert!(
        format!("{error}").contains("resource-closed"),
        "the refusal must name the closed resource: {error}"
    );
    let _ = fs::remove_dir_all(&root);
}

/// The existing `--app` mode is untouched: `PyPolicy::new` carries no roots,
/// `install` binds the same natives, and `py/eval` still round-trips.
#[test]
fn existing_install_keeps_the_app_mode_semantics() {
    if !require_python() {
        return;
    }
    let policy = PyPolicy::new(python3().unwrap(), bridge());
    assert!(
        policy.import_roots.is_empty(),
        "the app mode grants no roots"
    );

    let env = Gc::new(Env::new(None));
    zio_core::builtins::setup_env(&env);
    let ctx = EvalContext::with_io(env, Arc::new(StdIoHost));
    install(&ctx, policy);

    for name in ["py/start", "py/eval", "py/call", "py/close"] {
        assert!(
            ctx.env.get_fn(name).is_some(),
            "install must keep binding {name}"
        );
    }
    let start = ctx.env.get_fn("py/start").expect("py/start bound");
    let Value::NativeFunction(start) = start else {
        panic!("py/start must be a native function");
    };
    start
        .call(&[], &ctx)
        .expect("py/start still spawns the sidecar");
    let eval = ctx.env.get_fn("py/eval").expect("py/eval bound");
    let Value::NativeFunction(eval) = eval else {
        panic!("py/eval must be a native function");
    };
    let result = eval
        .call(&[Value::String("1 + 1".into())], &ctx)
        .expect("py/eval still evaluates");
    assert_eq!(result, Value::Integer(2), "py/eval arithmetic unchanged");
    let close = ctx.env.get_fn("py/close").expect("py/close bound");
    let Value::NativeFunction(close) = close else {
        panic!("py/close must be a native function");
    };
    close.call(&[], &ctx).expect("py/close still closes");
}

/// A composite result carrying a binary envelope and an exact i64 crosses
/// back as a Zio map and can be handed straight to another export on the
/// same session without flattening or rounding.
#[test]
fn a_composite_result_with_bytes_and_i64_passes_back_into_another_export() {
    if !require_python() {
        return;
    }
    let root = probe_root("composite");
    write_probe_module(&root);
    let package = PyPackage::start(policy_with_root(&root), "zpm_probe").expect("package session");
    let big = 1_i64 << 60;
    let packed = package
        .call("pack", vec![Value::Integer(big)])
        .expect("composite call");
    assert!(
        matches!(&packed, Value::Map(entries)
            if matches!(entries.get(&Value::String("blob".into())), Some(Value::Buffer(_)))),
        "the nested bytes result is a Buffer, got {packed:?}"
    );
    let unpacked = package
        .call("unpack", vec![packed])
        .expect("pass composite back");
    assert_eq!(
        unpacked,
        Value::Vector(Arc::new(
            [
                Value::Integer(big),
                Value::Integer(2),
                Value::Integer((big % 256) as i64),
                Value::Integer(big + 1),
            ]
            .into_iter()
            .collect()
        )),
        "the i64 and nested bytes survive the round trip"
    );
    package.close().expect("close");
    let _ = fs::remove_dir_all(&root);
}

/// One-off real-package smoke, never run by `cargo test` by default:
///
/// ```text
/// curl -sSLO https://files.pythonhosted.org/packages/51/6e/7c6688d94e350c006f89f84e1c6af37a857f5d302bc7a3ddf917a4470948/more_itertools-10.0.0-py3-none-any.whl
/// sha256sum more_itertools-10.0.0-py3-none-any.whl   # 928d514ffd22b5b0a8fce326d57f423a55d2ff783b093bab217eda71e732330f
/// python3 -c "import zipfile; zipfile.ZipFile('more_itertools-10.0.0-py3-none-any.whl').extractall('/tmp/mt-site')"
/// ZIO_PY_PACKAGE_FIXTURE=/tmp/mt-site cargo test -p zio-py --test package_mode -- --ignored real_more_itertools
/// ```
///
/// The wheel is MIT-licensed and reproducible from the pinned digest; the
/// test keeps no vendored bytes, and with the variable unset it reports a
/// skip instead of fetching anything.
#[test]
#[ignore = "one-off smoke: needs ZIO_PY_PACKAGE_FIXTURE (see the doc comment)"]
fn real_more_itertools_wheel_first_and_chunked() {
    if !require_python() {
        return;
    }
    let Some(fixture) = std::env::var_os("ZIO_PY_PACKAGE_FIXTURE") else {
        eprintln!("skipping real-package smoke: ZIO_PY_PACKAGE_FIXTURE is unset");
        return;
    };
    let fixture = PathBuf::from(fixture);
    assert!(
        fixture.join("more_itertools").is_dir(),
        "the fixture must be an extracted more-itertools site tree: {}",
        fixture.display()
    );

    let policy = policy_with_root(&fixture);
    let package = PyPackage::start(policy, "more_itertools").expect("package session");
    assert_eq!(
        package
            .call("first", vec![value(json!([10, 20, 30]))])
            .expect("first([10,20,30])"),
        value(json!(10)),
        "more_itertools.first"
    );
    // `chunked` is lazy (a `callable_iterator`), so the strict JSON
    // boundary refuses it by name instead of stringifying a surrogate —
    // and the refusal leaves the session usable, so one lifecycle serves
    // the next export.
    let error = package
        .call(
            "chunked",
            vec![value(json!([1, 2, 3, 4, 5])), value(json!(2))],
        )
        .expect_err("a lazy result has no JSON counterpart");
    assert!(
        format!("{error}").contains("unserializable"),
        "a lazy result must be refused by name: {error}"
    );
    assert_eq!(
        package
            .call("take", vec![value(json!(2)), value(json!([1, 2, 3, 4, 5]))])
            .expect("take(2, [1..5])"),
        value(json!([1, 2])),
        "more_itertools.take after a refused result"
    );
    // A second export on the same session: the module object is the one the
    // first call imported, no second process.
    assert_eq!(
        package
            .call("last", vec![value(json!([10, 20, 30]))])
            .expect("last([10,20,30])"),
        value(json!(30)),
        "more_itertools.last"
    );
}

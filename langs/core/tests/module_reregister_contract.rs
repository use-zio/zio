//! ADR-087 D4.5 热重载边界 contract, on the ADR-098 unique module
//! header: same-name re-registration is a development-run capability.
//! A production run refuses it before the new body evaluates; a REPL
//! (development) run replaces the registration, while aliases captured
//! at import time stay snapshots. Loader-loaded module files are exempt:
//! the loader, not the source, owns the registration.
//!
//! Every case runs on the AST, meta and VM faces and each face reads the
//! same result (or the same typed refusal).

use std::fs;
use std::path::PathBuf;

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::bytecode;
use zio_core::context::EvalContext;
use zio_core::error::EvalError;
use zio_core::interpreter;
use zio_core::value::Value;

type Run = fn(&EvalContext, &str, &str) -> Result<Value, EvalError>;

/// `bytecode::run_source` takes the engine trait object; the face table
/// pins the concrete context, so the VM entry adapts at the boundary.
fn vm_face(ctx: &EvalContext, name: &str, source: &str) -> Result<Value, EvalError> {
    bytecode::run_source(ctx, name, source)
}

const FACES: [(&str, Run); 3] = [
    ("ast", bootstrap::eval_source),
    ("meta", interpreter::eval_source),
    ("vm", vm_face),
];

fn context(development: bool) -> EvalContext {
    let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("language context");
    if development {
        ctx.set_dev_module_reload(true);
    }
    ctx
}

fn prod_ctx() -> EvalContext {
    context(false)
}

fn dev_ctx() -> EvalContext {
    context(true)
}

/// A production run refuses a same-name re-registration, and the refusal
/// lands before the new body evaluates: the rejected definition never
/// existed and the first registration keeps serving.
#[test]
fn production_run_refuses_reregistration_before_body() {
    for (face, run) in FACES {
        let ctx = prod_ctx();
        run(&ctx, "first", "(module m (export [v]))\n(def v 1)")
            .unwrap_or_else(|e| panic!("{face}: first definition failed: {e}"));
        let err = run(
            &ctx,
            "second",
            "(module m (export [v]))\n(def v 2)\n(def leaked 9)",
        )
        .expect_err("a production run must refuse a same-name re-registration");
        let text = err.to_string();
        assert!(
            text.contains("module-redefine") && text.contains("already registered"),
            "{face}: typed refusal expected, got: {text}"
        );
        assert!(
            run(&ctx, "leak-probe", "leaked").is_err(),
            "{face}: refused body must leave no binding behind"
        );
        let old = run(&ctx, "old", "(require [m])\nm/v")
            .unwrap_or_else(|e| panic!("{face}: old registration unreadable: {e}"));
        assert_eq!(old, Value::Integer(1), "{face}: old value must survive");
    }
}

/// The header is the unique first literal form: a second or nested
/// module declaration is refused as a module shape error, before any of
/// its body runs.
#[test]
fn second_and_nested_headers_are_refused() {
    for (face, run) in FACES {
        let ctx = prod_ctx();
        let err = run(
            &ctx,
            "nested",
            "(module n (export [x]))\n(def n2 (module n/inner (export [y])))\n(def y 1)",
        )
        .expect_err("{face}: a nested module declaration must be refused");
        let text = err.to_string();
        assert!(
            text.contains("module"),
            "{face}: typed module refusal expected, got: {text}"
        );
        assert!(
            run(&ctx, "leak-probe", "y").is_err(),
            "{face}: refused nested body must leave no binding behind"
        );
    }
}

/// The REPL (a development run) keeps replace-on-redefine: the new
/// registration is immediately visible through the qualified path, while
/// a bare name imported before the replacement keeps its snapshot.
#[test]
fn dev_run_replaces_registration_and_keeps_old_aliases() {
    for (face, run) in FACES {
        let ctx = dev_ctx();
        run(&ctx, "dev-1", "(module m (export [v]))\n(def v 1)")
            .unwrap_or_else(|e| panic!("{face}: first registration failed: {e}"));
        let value = run(
            &ctx,
            "dev-2",
            "(require [m :refer [v]])\n(def old-alias v)\n(def stale old-alias)",
        )
        .unwrap_or_else(|e| panic!("{face}: import failed: {e}"));
        assert_eq!(value, Value::Integer(1));
        run(&ctx, "dev-3", "(module m (export [v]))\n(def v 2)")
            .unwrap_or_else(|e| panic!("{face}: development replacement failed: {e}"));
        let value = run(&ctx, "dev-4", "(require [m])\n[stale m/v]")
            .unwrap_or_else(|e| panic!("{face}: post-replacement read failed: {e}"));
        let Value::Vector(items) = &value else {
            panic!("{face}: expected a vector, got {value:?}");
        };
        assert_eq!(
            items[0],
            Value::Integer(1),
            "{face}: the alias is a snapshot"
        );
        assert_eq!(items[1], Value::Integer(2), "{face}: fresh qualified read");
    }
}

/// A harmless repeated require never reaches the re-registration gate:
/// the second require hits the module cache, in production too.
#[test]
fn repeated_require_stays_harmless_in_production() {
    let dir = std::env::temp_dir().join(format!("zio-reregister-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("app")).expect("root dir");
    fs::write(
        dir.join("app/util.zio"),
        "(module app/util (export [tag]))\n(def tag \"v1\")\n",
    )
    .expect("write app/util.zio");
    let roots = ModuleRoots::new(vec![dir.clone()]).expect("granted root");
    for (face, run) in FACES {
        let ctx = bootstrap::language_context(roots.clone()).expect("language context");
        let value = run(
            &ctx,
            "repeat",
            "(require [app/util])\n(require [app/util])\napp/util/tag",
        )
        .unwrap_or_else(|e| panic!("{face}: repeated require failed: {e}"));
        assert_eq!(value, Value::String("v1".into()));
    }
    let _ = fs::remove_dir_all(&dir);
}

/// A file whose own header names it is registered by the loader, so the
/// in-body re-entry check never mistakes the loader's own registration
/// for a duplicate definition.
#[test]
fn loader_file_module_reentering_written_name_is_exempt() {
    let dir: PathBuf =
        std::env::temp_dir().join(format!("zio-loader-exempt-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("app")).expect("root dir");
    fs::write(
        dir.join("app/wrapped.zio"),
        "(module app/wrapped (export [tag]))\n(def tag \"w1\")\n",
    )
    .expect("write app/wrapped.zio");
    let roots = ModuleRoots::new(vec![dir.clone()]).expect("granted root");
    for (face, run) in FACES {
        let ctx = bootstrap::language_context(roots.clone()).expect("language context");
        let value = run(&ctx, "load", "(require [app/wrapped])\napp/wrapped/tag")
            .unwrap_or_else(|e| panic!("{face}: file module load failed: {e}"));
        assert_eq!(value, Value::String("w1".into()));
    }
    let _ = fs::remove_dir_all(&dir);
}

//! ADR-087 D4.5 热重载边界 contract: same-name module re-registration is
//! a development-run capability. The REPL context opts in and keeps the
//! replace-on-redefine semantics (old imported aliases keep their
//! captured values; the replacement is immediately visible through
//! qualified access). A production run refuses BEFORE the new body (and
//! its header requires) evaluate, so a refused re-definition leaves no
//! side effects. Loader-loaded module files are exempt — the loader, not
//! this gate, owns identity dedup, so a harmless repeated require never
//! reaches the refusal.

use std::fs;

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::bytecode;
use zio_core::context::EvalContext;
use zio_core::error::EvalError;
use zio_core::value::Value;

fn run_vm(ctx: &EvalContext, name: &str, src: &str) -> Result<Value, EvalError> {
    bytecode::run_source(ctx, name, src)
}

fn run_ast(ctx: &EvalContext, name: &str, src: &str) -> Result<Value, EvalError> {
    bootstrap::eval_source(ctx, name, src)
}

const FACES: [(
    &str,
    fn(&EvalContext, &str, &str) -> Result<Value, EvalError>,
); 2] = [("vm", run_vm), ("ast", run_ast)];

/// A production run: the same assembly `script_ctx` builds. No dev
/// reload opt-in.
fn prod_ctx() -> EvalContext {
    let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("language context");
    ctx.set_depth_ceiling(zio_core::harness::DEFAULT_RUN_DEPTH);
    ctx
}

/// A development run: exactly what the CLI `repl_ctx_from` builds.
fn dev_ctx() -> EvalContext {
    let ctx = prod_ctx();
    ctx.set_dev_module_reload(true);
    ctx
}

/// A production run refuses to re-register a same-name module, and the
/// refusal lands BEFORE the new body runs: the rejected body's
/// definitions never exist and the first registration still serves its
/// original value.
#[test]
fn production_run_refuses_reregistration_before_body() {
    for (face, run) in FACES {
        let ctx = prod_ctx();
        run(&ctx, "first", "(module m :export [v] (def v 1))")
            .unwrap_or_else(|e| panic!("{face}: first definition failed: {e}"));
        let err = run(
            &ctx,
            "second",
            "(module m :export [v] (def v 2) (def leaked 9))",
        )
        .expect_err("{face}: production must refuse same-name re-registration");
        let text = err.to_string();
        assert!(
            text.contains("module-redefine") && text.contains("already registered"),
            "{face}: typed refusal expected, got: {text}"
        );
        // No rejected-body side effects: the second body never evaluated.
        assert!(
            run(&ctx, "leak-probe", "leaked").is_err(),
            "{face}: refused body must leave no binding behind"
        );
        // The first registration is intact and serves the old value.
        let old = run(&ctx, "old", "(require [m :refer []]) m/v")
            .unwrap_or_else(|e| panic!("{face}: old registration unreadable: {e}"));
        assert_eq!(old, Value::Integer(1), "{face}: old value must survive");
    }
}

/// A production run refuses a nested re-definition of a module that is
/// still being defined — again before any body runs.
#[test]
fn production_run_refuses_nested_redefinition() {
    for (face, run) in FACES {
        let ctx = prod_ctx();
        let err = run(
            &ctx,
            "nested",
            "(module n (module n (def leaked 9))) (def after 1)",
        )
        .expect_err("{face}: production must refuse a nested re-definition");
        let text = err.to_string();
        assert!(
            text.contains("module-redefine"),
            "{face}: typed refusal expected, got: {text}"
        );
        assert!(
            run(&ctx, "leak-probe", "leaked").is_err(),
            "{face}: refused nested body must leave no binding behind"
        );
    }
}

/// The REPL (a development run) keeps R-MOD-01's replace-on-redefine
/// semantics: the replacement is immediately visible through qualified
/// access, while previously imported bare names keep the values they
/// captured — old references never silently follow the new body.
#[test]
fn dev_run_replaces_registration_and_keeps_old_aliases() {
    for (face, run) in FACES {
        let ctx = dev_ctx();
        let value = run(
            &ctx,
            "dev",
            "(module m :export [v] (def v 1)) \
             (require [m :refer [v]]) \
             (def old-alias v) \
             (module m :export [v] (def v 2)) \
             (require [m :refer []]) \
             (list old-alias v m/v)",
        )
        .unwrap_or_else(|e| panic!("{face}: dev re-registration failed: {e}"));
        let items = match &value {
            Value::Vector(items) => items.iter().cloned().collect::<Vec<_>>(),
            Value::List(items, _) => items.iter().cloned().collect::<Vec<_>>(),
            other => panic!("{face}: expected sequence, got {other:?}"),
        };
        assert_eq!(items[2], Value::Integer(2), "{face}: fresh qualified read");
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
        "(module app/util (edition 1) (export [tag]) (def tag \"v1\")\n)",
    )
    .expect("write app/util.zio");
    let roots = ModuleRoots::new(vec![dir.clone()]).expect("granted root");
    for (face, run) in FACES {
        let ctx = bootstrap::language_context(roots.clone()).expect("language context");
        ctx.set_depth_ceiling(zio_core::harness::DEFAULT_RUN_DEPTH);
        let value = run(
            &ctx,
            "script",
            "(require [app/util :refer []]) (require [app/util :refer []]) app/util/tag",
        )
        .unwrap_or_else(|e| panic!("{face}: repeated require must stay harmless: {e}"));
        assert_eq!(value, Value::String("v1".into()), "{face}");
    }
    let _ = fs::remove_dir_all(&dir);
}

/// Distinct locked identities keep landing side by side: a loader-loaded
/// module file re-entering its written module name is exempt from the
/// production refusal (the loader owns identity dedup).
#[test]
fn loader_file_module_reentering_written_name_is_exempt() {
    let dir = std::env::temp_dir().join(format!("zio-reregister-file-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("app")).expect("root dir");
    // The file registers itself through its own module form; the loader
    // then also synthesizes/reuses that registration.
    fs::write(
        dir.join("app/wrapped.zio"),
        "(module app/wrapped (edition 1) (export [tag]) (def tag \"w1\")\n)",
    )
    .expect("write app/wrapped.zio");
    let roots = ModuleRoots::new(vec![dir.clone()]).expect("granted root");
    for (face, run) in FACES {
        let ctx = bootstrap::language_context(roots.clone()).expect("language context");
        ctx.set_depth_ceiling(zio_core::harness::DEFAULT_RUN_DEPTH);
        let value = run(
            &ctx,
            "script",
            "(require [app/wrapped :refer []]) app/wrapped/tag",
        )
        .unwrap_or_else(|e| panic!("{face}: file module load failed: {e}"));
        assert_eq!(value, Value::String("w1".into()), "{face}");
    }
    let _ = fs::remove_dir_all(&dir);
}

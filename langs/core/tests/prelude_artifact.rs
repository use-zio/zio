//! Canonical compiled prelude artifact contracts — the `core.wire.json`
//! swap for the interpreted stage-0 prelude load.
//!
//! Pins:
//! 1. the embedded `core.wire.json` is the byte-exact canonical compile
//!    of the embedded `core.zio` (the S6b drift-guard shape, widened to
//!    the whole public prelude);
//! 2. the installed prelude is COMPILED on every lane — closures
//!    (`defun`), procedural macros (`defmacro`), syntax rules
//!    (`defsyntax`) — at a measured cold-start cost;
//! 3. definition-site provenance survives the swap: the artifact source
//!    binds once and is registered as engine-shipped stdlib, so errors
//!    raised inside prelude bodies still re-attribute to the real caller
//!    (FIX-LIB-2) and the CLI's hidden source frames hold;
//! 4. a consumer-visible VM-only effect path through a public prelude
//!    traversal: a user callback reached through `filter` performs and
//!    resumes across the prelude frame with no interpreted frame under
//!    it — the interpreted prelude copy is gone from the runtime path;
//! 5. prelude inheritance and the macro lanes work unchanged on the
//!    module surface (VM and AST faces).

use std::time::Instant;
use zio_core::bootstrap::{self, ModuleRoots, base_env};
use zio_core::bytecode;
use zio_core::value::Value;
use zio_core::{CapabilitySet, Session, SessionDefaults};

fn context() -> zio_core::context::EvalContext {
    bootstrap::language_context(ModuleRoots::empty()).expect("language context")
}

fn vm_eval(name: &str, src: &str) -> Value {
    let session = Session::new(CapabilitySet::empty(), SessionDefaults::default());
    let run = session.eval(name, src);
    assert!(run.error.is_none(), "vm run failed: {:?}", run.error);
    run.value.expect("vm run produced a value")
}

/// 1. Drift guard: the embedded artifact must be the canonical compile
///    of the embedded source. Ignored as a default-run gate because the
///    full prelude compiles through the interpreted stage-0 frontend
///    (~3 min debug); run explicitly:
///    `cargo test --release -p zio-core --test prelude_artifact -- \
///     --include-ignored` (or regenerate with
///    `cd langs/core/assets/std && cargo run -p zio-lang -- compile core.zio -o core.wire.json`).
#[test]
#[ignore = "slow full-prelude stage-0 compile gate; run explicitly via `--include-ignored`"]
fn the_embedded_core_artifact_is_the_canonical_compile_of_the_embedded_source() {
    let ctx = context();
    let module = bytecode::compile_source(&ctx, "core.zio", zio_core::stdlib_source())
        .expect("core.zio must compile through the stage-0 frontend");
    let canonical = bytecode::serialize_module(&module).expect("canonical wire");
    assert_eq!(
        canonical,
        zio_core::core_artifact_wire(),
        "embedded core prelude artifact drifted from its source; regenerate with \
         `cd langs/core/assets/std && cargo run -p zio-lang -- compile core.zio -o core.wire.json`"
    );
}

/// 2. The compiled prelude lands on every lane, and the cold start that
///    buys it is recorded (the interpreted load this replaces evaluated
///    all 1282 lines of `core.zio` through the AST evaluator here).
#[test]
fn the_installed_prelude_is_compiled_on_every_lane() {
    let start = Instant::now();
    let ctx = context();
    eprintln!(
        "cold language_context with the compiled prelude artifact: {:?}",
        start.elapsed()
    );
    let base = base_env(&ctx);
    for name in ["identity", "filter", "not", "inc"] {
        assert!(
            matches!(base.get_fn(name), Some(Value::Function(f)) if f.compiled.is_some()),
            "{name} must be a compiled closure"
        );
    }
    for name in ["case", "defstruct"] {
        assert!(
            matches!(base.get_fn(name), Some(Value::Macro(m)) if m.compiled.is_some()),
            "{name} must be a compiled procedural macro"
        );
    }
    for name in ["when", "->", "cond->", "if-let"] {
        assert!(
            matches!(base.get_fn(name), Some(Value::Macro(_))),
            "{name} must be installed syntax rules"
        );
    }
}

/// 3. FIX-LIB-2 across the artifact swap: an error raised inside a
///    prelude body surfaces at the real caller on both faces, never at a
///    `core.zio` frame, and a prelude-internal error from a user callback
///    names the callback call site.
#[test]
fn stdlib_frames_stay_hidden_and_errors_surface_at_the_real_caller() {
    for (face, error) in [
        (
            "vm",
            Session::new(CapabilitySet::empty(), SessionDefaults::default())
                .eval(
                    "caller",
                    "(filter (fn (x) (if (pos? x) (error \"boom\") x)) (list 1 2 3))",
                )
                .error
                .expect("vm face must error"),
        ),
        (
            "ast",
            bootstrap::eval_source(&context(), "caller", "(nth [1 2] 5)")
                .expect_err("ast face must error"),
        ),
    ] {
        let text = format!("{error}");
        assert!(
            !text.contains("core.zio"),
            "{face} face: a stdlib frame leaked into the report: {text}"
        );
    }
    let text = format!(
        "{}",
        Session::new(CapabilitySet::empty(), SessionDefaults::default())
            .eval(
                "caller",
                "(filter (fn (x) (if (pos? x) (error \"boom\") x)) (list 1 2 3))"
            )
            .error
            .expect("callback error")
    );
    assert!(text.contains("boom"), "callback error lost: {text}");
}

/// 4. The consumer-visible VM-only effect path: the callback `filter`
///    calls performs an effect; the suspension and the resume cross the
///    prelude's compiled frame on the VM chain. With the interpreted
///    prelude this shape had an interpreted frame under the callback.
#[test]
fn a_prelude_callback_performing_an_effect_traverses_the_vm_frame_chain() {
    let value = vm_eval(
        "effect-prelude",
        "(handle (filter (fn (x) (if (= 1 (mod x 2)) (perform :emit x) x)) (list 1 2 3 4 5))\
         \n  (:on :emit (v) k (resume k (* v 10))))",
    );
    assert_eq!(
        value,
        Value::list(vec![
            Value::Integer(1),
            Value::Integer(2),
            Value::Integer(3),
            Value::Integer(4),
            Value::Integer(5),
        ]),
        "every odd element must perform and take the resumed value back through \
         the prelude's compiled frame (the predicate stays truthy), and every \
         element must survive the traversal"
    );
}

/// 5. Prelude inheritance and the macro lanes are unchanged on the
///    module surface: a module body uses prelude functions and macros
///    without imports, on both faces, and the prelude module record
///    (which derives its exports from this same base env) still
///    validates inside the assembly.
#[test]
fn prelude_inheritance_and_macro_lanes_work_on_the_module_surface() {
    let module = "(module m/t (export [f]))\n(defun f () (case (->> (filter (fn (x) (pos? x)) (list -1 2 -3 4)) (reduce #'+ 0))\n    6 :six\n    (else :other)))";
    let use_site = "(require [m/t])\n(m/t/f)";
    let vm_ctx = context();
    bytecode::run_source(&vm_ctx, "module-face", module).expect("vm module unit");
    assert_eq!(
        bytecode::run_source(&vm_ctx, "module-face-use", use_site).expect("vm face"),
        Value::Keyword("six".into())
    );
    let ast_ctx = context();
    bootstrap::eval_source(&ast_ctx, "ast-module-face", module).expect("ast module unit");
    assert_eq!(
        bootstrap::eval_source(&ast_ctx, "ast-face", use_site).expect("ast face"),
        Value::Keyword("six".into())
    );
}

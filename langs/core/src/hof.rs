//! ADR-087 §2.3 补丁 6 (S6b): the compiled higher-order traversal install.
//!
//! `assets/std/hof.zio` is the single readable authority for
//! `map`/`reduce`/`mapcar`; `assets/std/hof.zbw1.b64` (materialized to
//! `$OUT_DIR/hof.zbw1` at build time) is its canonical zero-dependency `ZBW1`
//! compiled artifact. The install decodes and binds — no compiler and no
//! `serde_json` run at bootstrap — so the Rust natives never exist on the
//! runtime path and a user callback is dispatched in the caller's VM frame
//! chain (`dispatch_call_primitive`), letting perform/resume traverse
//! an outer handle (the ADR-043 S1 native-callback boundary is gone).

use crate::error::EvalError;
use crate::value::Value;

use crate::context::EvalContext;

/// Install the compiled `map`/`reduce`/`mapcar` into the context's base
/// env function slots, replacing nothing (the Rust natives are deleted)
/// and shadowing no user binding (the base env sits below the user
/// root, WP-02). Fail-closed: all three must land as compiled closures,
/// or the bootstrap fails — a half-installed traversal would make every
/// later higher-order call a guess.
pub fn install(ctx: &EvalContext) -> Result<(), EvalError> {
    let base = crate::bootstrap::base_env(ctx);
    static HOF_WIRE: std::sync::OnceLock<Result<crate::vm::WireModule, String>> =
        std::sync::OnceLock::new();
    let wire = HOF_WIRE
        .get_or_init(|| {
            crate::vm::wire_bin::decode_wire_bin(
                crate::hof_artifact_zbw1(),
                &crate::vm::wire_bin::DecodeLimits::default(),
            )
            .map_err(|error| {
                format!(
                    "hof artifact (assets/std/hof.zbw1): {error}. Regenerate it from the \
                     embedded source: `cd langs/core/assets/std && \
                     cargo run -p zio-lang -- compile hof.zio -o hof.wire.json`"
                )
            })
        })
        .as_ref()
        .map_err(|msg| EvalError::custom(msg.clone()))?;
    let mut artifact = crate::vm::ModuleArtifact::from_wire(wire).map_err(|error| {
        EvalError::custom(format!(
            "hof artifact (assets/std/hof.zbw1): {error}. Regenerate it from the \
             embedded source: `cd langs/core/assets/std && \
             cargo run -p zio-lang -- compile hof.zio -o hof.wire.json`"
        ))
    })?;
    // The execution clone strips `source`: the VM binds provenance
    // eagerly on every entry of a module that carries one (engine.rs),
    // which would pay a per-call bind and need an installed reader
    // before `bootstrap_compiler`. Stripped, the traversal frames
    // re-attribute errors to the caller like the rest of the base env
    // (FIX-LIB-2).
    artifact.source = None;
    crate::vm::frontend::run_artifact_in(ctx, &artifact, &base)?;
    for name in [
        "map",
        "reduce",
        "mapcar",
        "core--method-chain",
        "core--combine-methods",
    ] {
        if !matches!(base.get_fn(name), Some(Value::Function(f)) if f.compiled.is_some()) {
            return Err(EvalError::custom(format!(
                "hof artifact did not install a compiled {name}"
            )));
        }
    }
    Ok(())
}

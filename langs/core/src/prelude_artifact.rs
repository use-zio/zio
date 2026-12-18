//! The canonical compiled prelude install (ADR-087 S6b generalized to the
//! whole public runtime prelude).
//!
//! `assets/std/core.zio` is the single readable authority for the public
//! prelude; `assets/std/core.wire.json` is its canonical compiled
//! artifact, generated once with `zio compile core.zio -o core.wire.json`
//! from `assets/std`. The install deserializes and binds — no compiler
//! run and no interpreted prelude evaluation happens at startup — so the
//! public runtime prelude is bytecode from the first call: every public
//! invocation dispatches on the VM, a user callback reached through a
//! prelude traversal stays in the caller's VM frame chain (perform/resume
//! traverse it), and no interpreted prelude copy runs alongside.
//!
//! Stage 0 stays trustworthy and minimal: the interpreted evaluation of
//! `core.zio` is gone from the runtime path, and the only remaining
//! interpreted lane is the compiler bootstrap itself
//! (`bytecode::bootstrap_compiler`, which compiles the compiler source —
//! the same trust boundary `hof::install` already established for
//! `map`/`reduce`/`mapcar`).

use crate::context::{EvalContext, EvalRuntime};
use crate::error::EvalError;
use crate::value::Value;

/// Install the compiled core prelude into the context's base env,
/// replacing the interpreted `core.zio` evaluation.
///
/// Fail-closed: the wire must deserialize, bind its definition-site
/// provenance, run and land representative definitions on every install
/// lane — compiled closures (`defun`), compiled macros (`defmacro`) and
/// syntax rules (`defsyntax`) — or the bootstrap fails. A half-installed
/// prelude makes every later symbol resolution a guess.
pub fn install(ctx: &EvalContext) -> Result<(), EvalError> {
    let base = crate::bootstrap::base_env(ctx);
    // Direct wire → artifact. The `deserialize_module` façade hop would
    // rebuild the whole module as a Value map only to convert it straight
    // back to an artifact here; the loader façade stays untouched.
    static CORE_WIRE: std::sync::OnceLock<Result<crate::vm::WireModule, String>> =
        std::sync::OnceLock::new();
    let wire = CORE_WIRE
        .get_or_init(|| {
            crate::vm::wire_bin::decode_wire_bin(
                crate::core_artifact_zbw1(),
                &crate::vm::wire_bin::DecodeLimits::default(),
            )
            .map_err(|error| {
                format!(
                    "core prelude wire (assets/std/core.zbw1): {error}. Regenerate it from the                      embedded source: `cd langs/core/assets/std &&                      cargo run -p zio-lang -- compile core.zio -o core.wire.json`"
                )
            })
        })
        .as_ref()
        .map_err(|msg| EvalError::custom(msg.clone()))?;
    let mut artifact = crate::vm::ModuleArtifact::from_wire(wire).map_err(|error| {
        EvalError::custom(format!(
            "core prelude wire (assets/std/core.wire.json): {error}. Regenerate it from the \
             embedded source: `cd langs/core/assets/std && \
             cargo run -p zio-lang -- compile core.zio -o core.wire.json`"
        ))
    })?;
    // Definition-site provenance binds ONCE here, and the registration is
    // marked engine-shipped stdlib so the FIX-LIB-2 gate keeps
    // re-attributing stdlib frames to the real caller — the CLI's hidden
    // source frames survive the artifact swap. Bound up front, the VM's
    // eager per-entry provenance bind reuses this registration instead of
    // paying it per call.
    //
    // The install deliberately does NOT decode the span table. Decoding
    // runs the Rust reader over the full embedded `core.zio` text on
    // every process — measured 7.2 ms of a 16.5 ms install, the dominant
    // cold-start cost of the swap — for a table no runtime path reads:
    // error attribution filters stdlib frames before any span lookup
    // (`engine::attach_instruction_span` receives the prelude's source id
    // stripped by FIX-LIB-2), and core.zio compiles no `signal` form, so
    // `span_at` is unreachable for it. `stdlib_span_contract` pins the
    // intent: stdlib internals never claim a span. Seeding the OnceCell
    // empty keeps that fail-closed — later binds skip the decode, and any
    // span lookup for a stdlib frame resolves to no span, exactly what
    // the filter mandates — while the registration itself (the id the
    // embedded-span remap and per-entry binds reuse) stays real.
    if let Some(source) = &artifact.source {
        let source_map = ctx.source_map();
        let id = source_map.register(artifact.name.clone(), source.text.clone());
        source_map.mark_stdlib(id);
        // Prime the provenance's registration list: the VM's per-entry
        // bind finds this map already registered and reuses the id —
        // no second register, no hidden decode.
        source
            .registrations
            .borrow_mut()
            .push((std::sync::Arc::downgrade(source_map), id));
        let _ = source.spans.set(std::collections::BTreeMap::new());
        // The embedded syntax-node spans (defsyntax definition bodies,
        // their origins and call sites) carry the GENERATION context's
        // SourceId for `core.zio`; this context knows the same text under
        // the registration above. Rebinding `:source` on every embedded
        // span keeps definition-site provenance valid here without a
        // second read of the source and without touching the wire form.
        remap_span_sources(&mut artifact.constants, id);
    }
    crate::vm::run_artifact_in(ctx, &artifact, &base)?;
    for name in ["identity", "filter", "not"] {
        if !matches!(base.get_fn(name), Some(Value::Function(f)) if f.compiled.is_some()) {
            return Err(EvalError::custom(format!(
                "core prelude artifact did not install a compiled {name}"
            )));
        }
    }
    for name in ["case", "defstruct"] {
        match base.get_fn(name) {
            Some(Value::Macro(macro_)) if macro_.compiled.is_some() => {}
            _ => {
                return Err(EvalError::custom(format!(
                    "core prelude artifact did not install a compiled macro {name}"
                )));
            }
        }
    }
    for name in ["when", "->"] {
        if !matches!(base.get_fn(name), Some(Value::Macro(_))) {
            return Err(EvalError::custom(format!(
                "core prelude artifact did not install the syntax rules {name}"
            )));
        }
    }
    Ok(())
}

/// Rebind every embedded span's `:source` to `id`: the artifact's
/// constants graph stores syntax nodes whose span maps name the source
/// the GENERATION process registered `core.zio` under. This context
/// registered the same text under `id` (the provenance bind above), so
/// rewriting the integer constants keeps definition-site spans valid —
/// `defsyntax` rules, their origins and call sites — without re-reading
/// the source. Span-shaped maps only; synthetic ids (`0`) stay as they
/// are, and the wire form itself is never touched.
fn remap_span_sources(constants: &mut Box<[crate::vm::Constant]>, id: crate::span::SourceId) {
    if id.0 == 0 {
        return;
    }
    // `into_vec` MOVES the allocation out of the boxed slice — the walk
    // below mutates in place instead of deep-cloning every constant
    // (the prelude ships ~18k constants; the clone was per process).
    let mut all = std::mem::replace(constants, Vec::new().into_boxed_slice()).into_vec();
    let target_id = id.0 as i64;
    let target = match all
        .iter()
        .position(|c| matches!(c, crate::vm::Constant::Integer(n) if *n == target_id))
    {
        Some(index) => index,
        None => {
            all.push(crate::vm::Constant::Integer(target_id));
            all.len() - 1
        }
    };
    let mut plan: Vec<(usize, usize, usize)> = Vec::new();
    for (map_index, constant) in all.iter().enumerate() {
        if let crate::vm::Constant::Map(pairs) = constant {
            for (position, (key_index, value_index)) in pairs.iter().enumerate() {
                let is_span_source = matches!(
                    (&all[*key_index], &all[*value_index]),
                    (crate::vm::Constant::Keyword(name), crate::vm::Constant::Integer(source))
                        if name == "source" && *source != 0 && *source != target_id
                );
                if is_span_source {
                    plan.push((map_index, position, target));
                }
            }
        }
    }
    for (map_index, position, target) in plan {
        if let crate::vm::Constant::Map(pairs) = &mut all[map_index] {
            pairs[position].1 = target;
        }
    }
    *constants = all.into_boxed_slice();
}

#[cfg(test)]
mod cold_start_probe {
    use super::*;
    use std::time::Instant;

    fn bare_context() -> EvalContext {
        let base = crate::gc::Gc::new(crate::env::Env::new(None));
        crate::builtins::setup_env(&base);
        let env = crate::gc::Gc::new(crate::env::Env::new(Some(base)));
        EvalContext::with_io(env, std::sync::Arc::new(crate::io::StdIoHost))
    }

    #[test]
    fn isolate_cold_start_costs() {
        // (c) the old interpreted core.zio load, same host/session.
        let interpreted = bare_context();
        crate::interpreter::register(&interpreted);
        let base = crate::bootstrap::base_env(&interpreted);
        crate::zos::class::install_meta_protocol(&base);
        crate::zos::class::install_effect_roots(&base);
        let start = Instant::now();
        crate::bootstrap::bootstrap_source(&interpreted, "core.zio", crate::stdlib_source())
            .expect("interpreted load");
        let interpreted_load = start.elapsed();

        // (a) JSON decode + from_wire, then provenance, then (b) the run.
        let start = Instant::now();
        let wire: crate::vm::WireModule = crate::vm::wire_bin::decode_wire_bin(
            crate::core_artifact_zbw1(),
            &crate::vm::wire_bin::DecodeLimits::default(),
        )
        .expect("zbw1 decode");
        let json_decode = start.elapsed();
        let start = Instant::now();
        let mut artifact = crate::vm::ModuleArtifact::from_wire(&wire).expect("from_wire");
        let from_wire = start.elapsed();
        let start = Instant::now();
        if let Some(source) = &artifact.source {
            let id = source.bind(&artifact.name, &interpreted).expect("bind");
            interpreted.source_map().mark_stdlib(id);
            remap_span_sources(&mut artifact.constants, id);
        }
        let provenance = start.elapsed();
        let ctx = bare_context();
        let base = crate::bootstrap::base_env(&ctx);
        crate::zos::class::install_meta_protocol(&base);
        crate::zos::class::install_effect_roots(&base);
        let start = Instant::now();
        crate::vm::run_artifact_in(&ctx, &artifact, &base).expect("artifact run");
        let artifact_run = start.elapsed();
        println!(
            "interpreted core.zio load: {interpreted_load:?}\n\
             json decode: {json_decode:?}\n\
             from_wire: {from_wire:?}\n\
             provenance bind + span remap: {provenance:?}\n\
             artifact run: {artifact_run:?}\n\
             artifact install total: {:?}",
            json_decode + from_wire + provenance + artifact_run
        );
    }
}

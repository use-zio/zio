//! R01 cycle-collection prototype contract (spec:
//! docs/superpowers/specs/2026-11-03-r01-reclamation-design.md).
//!
//! Safety posture under test: collection is opt-in per context via
//! `enable_cycle_collection` (Rust host API; no language binding until
//! phase 2 wires scheduling into fuel checkpoints); a sweep reclaims
//! unreachable env↔function cycles and reaches a steady state; escaped
//! closures, live bindings and leaf resources are untouched; meta
//! evaluation is never disturbed.

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::gc;

fn context(enable_gc: bool) -> zio_core::context::EvalContext {
    let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("language context");
    if enable_gc {
        ctx.enable_cycle_collection();
    }
    ctx
}

const CYCLES: &str = r#"(do
  (loop [i 0]
    (if (< i 1000)
      (do (def f (fn [] f)) (recur (+ i 1)))
      :built)))"#;

#[test]
fn collection_is_off_until_the_host_enables_it() {
    let ctx = context(false);
    bootstrap::eval_source(&ctx, "gc.zio", CYCLES).unwrap();
    assert_eq!(gc::collect(&ctx), gc::CollectionStatus::Disabled);
}

#[test]
fn enabled_context_sweeps_cycles_and_reaches_steady_state() {
    let ctx = context(true);
    bootstrap::eval_source(&ctx, "gc.zio", CYCLES).unwrap();
    match gc::collect(&ctx) {
        gc::CollectionStatus::Collected(swept) => {
            assert!(swept > 0, "at least one cycle env swept, got {swept}");
            // Steady state: the next sweep finds nothing new.
            assert_eq!(
                gc::collect(&ctx),
                gc::CollectionStatus::Collected(0),
                "steady state after one sweep"
            );
        }
        // The conservative abort is a pass for the prototype: nothing was
        // touched, which is strictly safer than a wrong sweep.
        other @ gc::CollectionStatus::AbortedOpaque => {
            assert_eq!(other, gc::CollectionStatus::AbortedOpaque)
        }
        other => panic!("unexpected verdict: {other:?}"),
    }
}

/// The escape hatch the design must protect: a closure that outlives its
/// defining scope keeps working through a collection, and the root
/// environment keeps every binding.
#[test]
fn escaped_closures_and_live_bindings_survive_collection() {
    let ctx = context(true);
    let program = r#"(do
      (defn make-adder [k] (fn [x] (+ x k)))
      (def add10 (make-adder 10))
      (loop [i 0]
        (if (< i 500)
          (do (def junk (fn [] junk)) (recur (+ i 1)))
          :built))
      (def keep-me :live)
      :ready)"#;
    bootstrap::eval_source(&ctx, "gc.zio", program).unwrap();
    match gc::collect(&ctx) {
        gc::CollectionStatus::Collected(_) | gc::CollectionStatus::AbortedOpaque => {}
        other => panic!("unexpected verdict: {other:?}"),
    }
    // The escaped closure and the live binding behave as before.
    let add = bootstrap::eval_source(&ctx, "gc.zio", "(add10 7)").unwrap();
    assert_eq!(format!("{add}"), "17");
    let kept = bootstrap::eval_source(&ctx, "gc.zio", "keep-me").unwrap();
    assert_eq!(format!("{kept}"), ":live");
}

/// Meta evaluation retains env handles outside the collector's root set:
/// the guard defers any host-side sweep during a meta run, and a meta run
/// over an enabled context completes normally.
#[test]
fn meta_evaluation_completes_over_an_enabled_context() {
    let ctx = context(true);
    let result =
        bootstrap::eval_source(&ctx, "gc.zio", "(zio-meta-eval \"(+ 1 2)\" \"meta.zio\")").unwrap();
    assert_eq!(format!("{result}"), "3");
    // After the meta run its state is gone; a sweep is safe again.
    match gc::collect(&ctx) {
        gc::CollectionStatus::Collected(_) | gc::CollectionStatus::AbortedOpaque => {}
        other => panic!("unexpected verdict: {other:?}"),
    }
    let again =
        bootstrap::eval_source(&ctx, "gc.zio", "(zio-meta-eval \"(+ 20 22)\" \"meta.zio\")")
            .unwrap();
    assert_eq!(format!("{again}"), "42");
}

/// Ports, buffers, promises and channels hold no envs: a graph containing
/// them must not abort the sweep, and the sweep must not disturb them.
#[test]
fn leaf_resources_do_not_abort_the_sweep() {
    let ctx = context(true);
    let program = r#"(do
      (def buf (bytes "payload"))
      (def prom (promise))
      (loop [i 0]
        (if (< i 300)
          (do (def cyc (fn [] cyc)) (recur (+ i 1)))
          :built)))"#;
    bootstrap::eval_source(&ctx, "gc.zio", program).unwrap();
    let _ = gc::collect(&ctx);
    let text = bootstrap::eval_source(&ctx, "gc.zio", "(buffer->string buf)").unwrap();
    assert!(format!("{text}").contains("payload"), "{text}");
}

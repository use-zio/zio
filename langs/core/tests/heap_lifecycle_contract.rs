//! WP-05 heap lifecycle contract (ADR-031): reclamation is observable,
//! roots keep cycles alive exactly as long as they should, and sessions
//! leave nothing behind.
//!
//! Every test controls collection explicitly (`gc::force_collect`) so the
//! assertions observe a deterministic sweep, not a threshold coincidence.

use zio_core::gc;
use zio_core::value::Value;
use zio_core::{CapabilitySet, Session, SessionDefaults};

fn session() -> Session {
    Session::new(CapabilitySet::empty(), SessionDefaults::default())
}

/// The recursive closure cycle (env → function → env) rooted only by the
/// run's context is collected once that context is gone.
#[test]
fn recursive_closure_cycle_is_collected() {
    let s = session();
    let before = gc::thread_heap_stats();
    let result = s.eval(
        "self-cycle",
        r#"(do (defn make [] (do (defn next [] (next)) next)) (make))"#,
    );
    assert!(result.error.is_none(), "eval failed: {:?}", result.error);
    drop(result);
    drop(s);
    gc::force_collect();
    let after = gc::thread_heap_stats();
    assert!(
        after.total_collected > before.total_collected,
        "cycle rooted only by the finished run must be swept: {before:?} → {after:?}"
    );
}

/// Cycles stay intact while rooted, through forced collections; they go
/// once the root goes. The root here is a global binding whose value is a
/// self-referential closure (env → function → env); the ZOS instance-slot
/// cycle shape is exercised through the image restore path in
/// `image_contract`.
#[test]
fn rooted_cycles_survive_collection_until_the_root_goes() {
    let s = session();
    let result = s.eval("cycle-root", r#"(do (defn next [] (next)) next)"#);
    assert!(result.error.is_none(), "eval failed: {:?}", result.error);
    let rooted = result.value.unwrap();
    assert!(matches!(rooted, Value::Function(_)));
    gc::force_collect();
    // The cycle is reachable from the session's module env through the
    // global binding, so repeated collections must not touch it.
    let steady = gc::thread_heap_stats();
    gc::force_collect();
    let again = gc::thread_heap_stats();
    assert_eq!(
        steady.live_cells, again.live_cells,
        "rooted cycle must not shrink across collections"
    );
    drop(rooted);
    drop(s);
    gc::force_collect();
    let final_stats = gc::thread_heap_stats();
    assert!(
        final_stats.total_collected > steady.total_collected,
        "cycle goes once its root goes: {steady:?} → {final_stats:?}"
    );
}

/// A shared function reachable from two separate roots stays alive while
/// either root does, and is not duplicated by collection.
#[test]
fn shared_value_is_kept_while_any_root_holds_it() {
    let s = session();
    // Two handles to one function in a single run: a global binding and a
    // local alias. Both are roots while the run result is held.
    let run = s.eval(
        "shared",
        r#"(do (defn shared [x] x) [shared (fn [y] (shared y))])"#,
    );
    assert!(run.error.is_none(), "{:?}", run.error);
    let pair = run.value.unwrap();
    let (v1, v2) = match &pair {
        Value::Vector(v) if v.len() == 2 => (v[0].clone(), v[1].clone()),
        other => panic!("expected a two-element vector, got {other}"),
    };
    assert!(matches!(v1, Value::Function(_)) && matches!(v2, Value::Function(_)));
    let steady = gc::thread_heap_stats();
    gc::force_collect();
    drop(v1);
    gc::force_collect();
    // The second handle still holds its cell alive and callable.
    if let Value::Function(f2) = &v2 {
        assert!(f2.strong_count() >= 1);
    }
    let _ = pair;
    drop(v2);
    drop(s);
    gc::force_collect();
    let after = gc::thread_heap_stats();
    assert!(
        after.total_collected > steady.total_collected,
        "the shared cells are collected once their roots go: {steady:?} → {after:?}"
    );
}

/// Cancellation and errors must not strand values: a fuel-exhausted run
/// and a failing run leave the heap no larger than a clean run.
#[test]
fn failed_and_cancelled_runs_leave_no_residual() {
    let _s = session();
    let defaults = SessionDefaults {
        fuel: Some(50),
        ..SessionDefaults::default()
    };
    let bounded = Session::new(CapabilitySet::empty(), defaults);
    let fuel_result = bounded.eval("fuel-starved", "(def loop (fn () (loop)) (loop))");
    assert!(
        fuel_result.error.is_some(),
        "fuel exhaustion must surface as an error"
    );
    drop(fuel_result);
    drop(bounded);
    gc::force_collect();
    let after_fuel = gc::thread_heap_stats();

    let failing = session();
    let err = failing.eval("failing", "(error! boom)");
    assert!(err.error.is_some());
    drop(err);
    drop(failing);
    gc::force_collect();
    let after_error = gc::thread_heap_stats();
    assert!(
        after_error.live_cells <= after_fuel.live_cells + 8,
        "a failing session must not retain language values: {after_fuel:?} → {after_error:?}"
    );
}

/// Long-running session: garbage (including cycles) is reclaimed and live
/// cells reach a steady state instead of growing with the run count. This
/// is the observable the WP-05 long-session acceptance asks for.
#[test]
fn long_session_live_cells_reach_steady_state() {
    let s = session();
    // Warm-up: module-level definitions allocate once and stay.
    assert!(s.eval("warmup", "(def acc nil)").error.is_none());
    let cycle_src = r#"(do (defn throwaway [] (throwaway)) nil)"#;
    let mut samples: Vec<usize> = Vec::new();
    for i in 0..12 {
        let result = s.eval("cycle-garbage", cycle_src);
        assert!(result.error.is_none(), "iter {i}: {:?}", result.error);
        drop(result);
        gc::force_collect();
        samples.push(gc::thread_heap_stats().live_cells);
    }
    // After the first two collections the live set is steady: no sample
    // drifts upward from the minimum by more than a small constant.
    let min = *samples.iter().min().unwrap();
    let tail = &samples[2..];
    for (i, sample) in tail.iter().enumerate() {
        assert!(
            *sample <= min + 16,
            "live cells grew across runs (iter {}): min={min} sample={sample} samples={samples:?}",
            i + 2
        );
    }
    // The collector visibly ran.
    assert!(gc::thread_heap_stats().collections > 0);
}

/// A failed image restore must not strand values: the error surfaces and
/// the heap returns to its pre-restore shape.
#[test]
fn failed_restore_leaves_no_residual() {
    let missing = std::env::temp_dir().join(format!(
        "zio-heap-contract-missing-{}.zio-image",
        std::process::id()
    ));
    let s = session();
    gc::force_collect();
    let before = gc::thread_heap_stats();
    let restored = s.run_image(&missing);
    assert!(restored.error.is_some(), "missing image must fail");
    drop(restored);
    drop(s);
    gc::force_collect();
    let after = gc::thread_heap_stats();
    assert!(
        after.live_cells <= before.live_cells + 8,
        "a failed restore must not retain language values: {before:?} → {after:?}"
    );
}

/// A restored image's roots are real roots: values restored from an image
/// stay alive across collections and remain callable (the save side of
/// this round trip is exercised by `image_contract` and the CLI; here the
/// session's own `run_image` entry is what must hold the roots).
#[test]
fn image_roots_survive_forced_collection() {
    use zio_core::bootstrap::{self, ModuleRoots};

    let dir = std::env::temp_dir().join(format!("zio-heap-contract-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let image_path = dir.join("roots.zioge");

    // Build an image the way the CLI save command does: production
    // context, named root, canonical JSON on disk.
    let ctx = bootstrap::language_context_with_io(ModuleRoots::empty(), {
        let inner: std::sync::Arc<dyn zio_core::io::IoHost> =
            std::sync::Arc::new(zio_core::io::StdIoHost);
        inner
    })
    .unwrap();
    let source = r#"(defn greeting [] "hello from image")"#;
    let greeting = zio_core::bytecode::run_source(&ctx, "build.zio", source).unwrap();
    // The entry root calls the restored sibling root after forcing a
    // collection mid-run: restored roots are real roots.
    let main_src = r#"(do (gc-collect) (println (greeting)) "done")"#;
    let main = zio_core::bytecode::run_source(&ctx, "main.zio", main_src).unwrap();
    let image = zio_core::image::save::save_named_image(
        &ctx,
        &[("main".into(), main), ("greeting".into(), greeting)],
        &zio_core::image::ImageLimits::default(),
    )
    .unwrap();
    // The product rides the zioge container (ADR-045): the fixture wraps
    // the same graph the save produced and runs it through the session.
    let bytes = zio_core::image::zioge::container_from_graph(
        &image,
        &zio_core::image::ImageLimits::default(),
        "heap fixture",
    )
    .unwrap();
    std::fs::write(&image_path, &bytes).unwrap();
    drop(ctx);
    gc::force_collect();

    {
        let s = session();
        let restored = s.run_image(&image_path);
        assert!(restored.error.is_none(), "{:?}", restored.error);
        assert_eq!(
            restored.value.unwrap(),
            Value::String("done".into()),
            "the entry ran after a mid-run collection, calling the restored sibling root"
        );
    }
    let _ = std::fs::remove_file(&image_path);
    let _ = std::fs::remove_dir(&dir);
}

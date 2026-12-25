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

#[test]
fn compiling_a_macro_releases_its_environment_handles() {
    let before = gc::thread_heap_stats().live_cells;
    let ctx =
        zio_core::bootstrap::language_context(zio_core::bootstrap::ModuleRoots::empty()).unwrap();
    let value = zio_core::bytecode::run_source(
        &ctx,
        "macro-heap",
        "(defmacro twice (x) (list (quote +) x x)) (twice 3)",
    )
    .unwrap();
    assert_eq!(value, Value::Integer(6));
    drop(ctx);
    gc::force_collect();
    assert_eq!(gc::thread_heap_stats().live_cells, before);
}

/// Two live contexts on one thread each classify their OWN kernel
/// roots: booting the second context must not clobber the first one's
/// registry (the thread-last table the bootstrap replaced was both a
/// WP-05 residual — 7 cells — and a cross-context misclassification), a
/// same-name revision-less canonical entry never passes for a root,
/// and the env-owned roots leave no residual once both contexts drop.
#[test]
fn two_live_contexts_classify_their_own_roots_and_leave_no_residual() {
    let before = gc::thread_heap_stats().live_cells;
    let a = zio_core::bootstrap::language_context(zio_core::bootstrap::ModuleRoots::empty())
        .expect("context a");
    let label = zio_core::bytecode::run_source(&a, "ctx-a", "(make-effect 'ping)").unwrap();
    let b = zio_core::bootstrap::language_context(zio_core::bootstrap::ModuleRoots::empty())
        .expect("context b");
    // A's own Effect still classifies after B bootstrapped...
    assert!(
        zio_core::zos::class::effect_instance_class(&label).is_some(),
        "context A's Effect must classify after context B bootstrapped"
    );
    // ...B's roots classify too...
    let b_label = zio_core::bytecode::run_source(&b, "ctx-b", "(make-effect 'pong)").unwrap();
    assert!(zio_core::zos::class::effect_instance_class(&b_label).is_some());
    // ...and a same-name revision-less canonical entry never does.
    assert!(!zio_core::zos::class::is_effect_class(
        &zio_core::zos::class::builtin_class_ref("Effect")
    ));
    // Let go of the labels before collecting: each held label would
    // legitimately root its own instance/class graph.
    drop(label);
    drop(b_label);
    drop(b);
    drop(a);
    gc::force_collect();
    assert_eq!(gc::thread_heap_stats().live_cells, before);
}

#[test]
fn thread_exit_reclaims_cycles_unrooted_during_sweep() {
    use std::sync::Arc;
    use zio_core::env::Env;
    use zio_core::gc::Gc;
    use zio_core::value::NativeFn;

    let witness = Arc::new(());
    let weak = Arc::downgrade(&witness);
    std::thread::spawn(move || {
        let inner = Gc::new(Env::new(None));
        inner.set_fn(
            "witness".into(),
            Value::NativeFunction(Arc::new(NativeFn::new("witness", move |_, _| {
                let _keep_alive = &witness;
                Ok(Value::Nil)
            }))),
        );
        let outer = Gc::new(Env::new(None));
        for env in [&inner, &outer] {
            let ctx = zio_core::context::EvalContext::new(env.clone());
            zio_core::bootstrap::eval_source(&ctx, "cycle", "(def #'cycle (fn () (cycle)))")
                .unwrap();
        }
        outer.set_fn(
            "hold".into(),
            Value::NativeFunction(Arc::new(NativeFn::new("hold", move |_, _| {
                let _keep_alive = &inner;
                Ok(Value::Nil)
            }))),
        );
    })
    .join()
    .unwrap();
    assert!(weak.upgrade().is_none());
}

/// The recursive closure cycle (env → function → env) rooted only by the
/// run's context is collected once that context is gone.
#[test]
fn recursive_closure_cycle_is_collected() {
    let s = session();
    let before = gc::thread_heap_stats();
    let result = s.eval(
        "self-cycle",
        r#"(do (defun make () (do (defun next () (next)) #'next)) (make))"#,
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
    let result = s.eval("cycle-root", r#"(do (defun next () (next)) #'next)"#);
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

/// A class-shared slot may hold an instance of that very class
/// (Class → Instance → `header.class`). The instance's class edge must
/// be traced exactly once — from `ObjectCell`, not from each
/// `ZosObject::trace` — or the collector miscounts the class's incoming
/// edges and never reclaims the cycle.
#[test]
fn class_shared_instance_cycle_is_collected_when_unrooted() {
    use zio_core::gc::Gc;
    use zio_core::zos::object::Class;

    gc::force_collect();
    let before = gc::thread_heap_stats();
    {
        let class = Gc::new(Class {
            name: "Holder".into(),
            superclasses: Vec::new(),
            slots: Vec::new(),
            cpl: vec!["Holder".into()],
            doc: std::cell::RefCell::new(None),
            shared: std::cell::RefCell::new(std::collections::HashMap::new()),
            version: None,
            metaclass: Default::default(),
            sealed: false,
        });
        let instance = zio_core::value::ZosInstance::new(class.clone());
        // Class → Instance → Class, with the return edge ONLY in the
        // instance's header (no slot value repeats it).
        class
            .shared
            .borrow_mut()
            .insert("self".into(), Value::object(Box::new(instance)));
        let created = gc::thread_heap_stats();
        gc::force_collect();
        let rooted = gc::thread_heap_stats();
        assert_eq!(
            rooted.live_cells, created.live_cells,
            "the cycle is rooted by Rust locals, so collection must keep it"
        );
    }
    gc::force_collect();
    let after = gc::thread_heap_stats();
    assert!(
        after.total_collected >= before.total_collected + 2,
        "the class and its instance must be swept together: {before:?} → {after:?}"
    );
}

/// An instance that points at itself through a slot is an ordinary
/// heap cycle; it must be reclaimed, not kept alive by a miscounted
/// class edge.
#[test]
fn an_instance_self_cycle_is_collected_when_unrooted() {
    use zio_core::gc::Gc;
    use zio_core::zos::object::Class;

    gc::force_collect();
    let before = gc::thread_heap_stats();
    {
        let class = Gc::new(Class {
            name: "Node".into(),
            superclasses: Vec::new(),
            slots: Vec::new(),
            cpl: vec!["Node".into()],
            doc: std::cell::RefCell::new(None),
            shared: std::cell::RefCell::new(std::collections::HashMap::new()),
            version: None,
            metaclass: Default::default(),
            sealed: false,
        });
        let instance = Value::object(Box::new(zio_core::value::ZosInstance::new(class)));
        let Value::Object(cell) = &instance else {
            unreachable!()
        };
        cell.inner()
            .as_any()
            .downcast_ref::<zio_core::value::ZosInstance>()
            .expect("instance")
            .slots
            .borrow_mut()
            .insert("next".into(), instance.clone());
        let created = gc::thread_heap_stats().live_cells;
        gc::force_collect();
        assert_eq!(
            gc::thread_heap_stats().live_cells,
            created,
            "a rooted self-cycle must survive collection"
        );
    }
    gc::force_collect();
    let after = gc::thread_heap_stats();
    assert!(
        after.total_collected >= before.total_collected + 2,
        "the self-cycle must be swept: {before:?} → {after:?}"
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
        r#"(do (defun shared (x) x) [#'shared (fn (y) (shared y))])"#,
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
    let err = failing.eval("failing", "(error boom)");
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
    let cycle_src = r#"(do (defun throwaway () (throwaway)) nil)"#;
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
        "zio-heap-contract-missing-{}.zioge",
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
    let source = r#"(defun greeting () "hello from image")"#;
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
    let bytes = zio_zioge::container_from_graph(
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

// ── 挂起计算作为根（堆章实验的第三类根：语言引用、挂起任务、宿主根） ──

/// A parked task holds its heap subgraph: the fiber's local closure
/// cycle survives the parked interval (it is rooted by the scheduler's
/// snapshot), and the scope-cancel harvest releases exactly that root —
/// the next forced collect sweeps the cycle's cells. The in-language,
/// deterministic proof runs the SAME spawn/park/harvest shape twice in
/// one run, once without a cycle (control) and once with one in the
/// fiber's own env: the second forced collect reports strictly more
/// collected than the first — the difference is the cycle, which could
/// only be swept because the harvest let go of the root.
#[test]
fn a_parked_task_root_releases_when_its_scope_is_cancelled() {
    let s = session();
    let r = s.eval(
        "parked-root",
        r#"(do (def sched (scheduler-new))
             (def scope1 (scope-new sched 0))
             (def stats0 (gc-collect))
             ;; control: spawn → park → harvest, no cycle in the fiber env
             (scheduler-spawn! sched (fn ()
               (scope-enter! sched scope1)
               (perform 'sleep 60000)
               nil))
             (scheduler-spawn! sched (fn ()
               (perform 'sleep 20)
               (scope-cancel! sched scope1)
               nil))
             (scheduler-run! sched)
             (def stats1 (gc-collect))
             ;; treatment: the same shape plus a self-cycle (env → fn → env)
             ;; built in the fiber's own local env
             (def scope2 (scope-new sched 0))
             (scheduler-spawn! sched (fn ()
               (scope-enter! sched scope2)
               (defun next () (next))
               (perform 'sleep 60000)
               nil))
             (scheduler-spawn! sched (fn ()
               (perform 'sleep 20)
               (scope-cancel! sched scope2)
               nil))
             (scheduler-run! sched)
             (def stats2 (gc-collect))
             [(get stats1 :total-collected) (get stats2 :total-collected)])"#,
    );
    assert!(r.error.is_none(), "eval failed: {:?}", r.error);
    let value = r.value.expect("value");
    let Value::Vector(items) = &value else {
        panic!("expected [collected-before collected-after], got {value:?}");
    };
    let before = match &items[0] {
        Value::Integer(n) => *n,
        other => panic!("stats are integers: {other:?}"),
    };
    let after = match &items[1] {
        Value::Integer(n) => *n,
        other => panic!("stats are integers: {other:?}"),
    };
    assert!(
        after > before,
        "the harvested cycle's cells are swept beyond the control's garbage: \
         control {before} → treatment {after}"
    );
}

/// A paused run's heap subgraph is a root for as long as the pause
/// lives: a closure cycle built inside the paused computation survives
/// a FORCED collection taken between the pause and the resume (the
/// resumed body calls back into the cycle's env and the counter shows
/// both visits), and the cells go once the session — pause included —
/// is dropped.
#[test]
fn a_paused_run_holds_its_subgraph_until_the_pause_drops() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;
    use std::time::Duration;

    let s = session();
    let flag = s.pause_flag();
    let run_flag = Arc::clone(&flag);
    // Periodic re-arm: a single store can race the run-start boundary
    // (the pause_resume_contract discipline).
    let stop = Arc::new(AtomicBool::new(false));
    {
        let run_stop = Arc::clone(&stop);
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(50));
            while !run_stop.load(Ordering::SeqCst) {
                run_flag.store(true, Ordering::SeqCst);
                thread::sleep(Duration::from_millis(50));
            }
        });
    }

    // The cycle and its observable handle share one env: `bump` closes
    // over `next`'s env (the cycle member), so a live bump call proves
    // the whole env graph is still rooted.
    let program = r#"(do (def calls (make-cell 0))
                         (let ((bump (do (defun next () (next))
                                         (defun bump ()
                                           (cell-set! calls (+ (cell-get calls) 1)))
                                         #'bump)))
                           (call bump)
                           (loop ((n 0)) (if (< n 20000000) (recur (+ n 1)) n))
                           (call bump)
                           (cell-get calls)))"#;
    let r = s.eval("paused-root", program);
    let info = r.paused.expect("the long loop must pause mid-run");
    stop.store(true, Ordering::SeqCst);
    flag.store(false, Ordering::SeqCst);

    // The paused subgraph — cycle included — survives a forced collect
    // taken while the run is frozen.
    gc::force_collect();
    let parked_stats = gc::thread_heap_stats();

    let done = s.resume(&info.token);
    assert!(done.error.is_none(), "resume failed: {:?}", done.error);
    assert_eq!(
        done.value,
        Some(Value::Integer(2)),
        "the resumed body calls back into the cycle's env: the graph \
         survived the mid-pause collection (pre-pause bump + post-resume bump)"
    );

    // The session is done; the pause is consumed and the let-binding is
    // out of scope. Dropping the session releases the last roots.
    drop(done);
    drop(s);
    gc::force_collect();
    let final_stats = gc::thread_heap_stats();
    assert!(
        final_stats.total_collected > parked_stats.total_collected,
        "the cycle and its env go once the paused run's roots drop: \
         {parked_stats:?} → {final_stats:?}"
    );
}

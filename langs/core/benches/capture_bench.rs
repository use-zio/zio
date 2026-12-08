//! Continuation capture cost anchors (ADR-079 条文 2).
//!
//! The capture-cost envelope of the "capture is a copy" contract is
//! O(depth) — the frame chain is cloned at the capture site — but until
//! now no measurement pinned it. This bench target is the implementation
//! contract piece: two anchors plus one depth scan.
//!
//! - `capture_callcc` — a user `call-cc` capture at a controlled call
//!   depth. The capture clones the live frame chain, so the measured
//!   curve must grow with the depth.
//! - `capture_pause` — an ADR-032 pause capture (a freeze of the same
//!   chain) at the same depths. The pause is armed from *inside* the
//!   measured program (a native that raises the request flag), so the
//!   capture lands at a known depth instead of at whatever depth a
//!   cross-thread arm happened to catch.
//! - `capture_baseline` — the same recursion with no capture at all, so
//!   the capture cost is the *difference* between the curves rather than
//!   the recursion cost.
//!
//! Everything is measured on the VM path (`bytecode::execute_module`):
//! both capture sites under measurement are VM captures, and the AST
//! face has no pause capture at all.
//!
//! Every measured program is checked BEFORE its timing is believed, and
//! again on EVERY timed iteration: a program that short-circuited with
//! an error would otherwise look very fast, and a state that drifts
//! across iterations would silently become a cheap error path. Both
//! checks FAIL FAST — they panic, so a broken case cannot hide behind
//! a skipped benchmark and a zero exit code.
//!
//! Run it explicitly — `cargo bench -p zio-core --bench capture_bench` —
//! so the general benchmark target stays fast. The recorded numbers live
//! in `benchmarks/history/`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use criterion::{Criterion, black_box, criterion_group, criterion_main};

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::bytecode;
use zio_core::context::EvalContext;
use zio_core::error::EvalError;
use zio_core::value::{NativeFn, Value};

/// The depths the scan walks. The envelope is O(depth), so the shape of
/// the curve is the evidence — not any single number.
const DEPTHS: [usize; 4] = [1, 10, 100, 1000];

/// The name the measured program calls to raise the pause request.
const ARM: &str = "bench-arm-pause";

fn language_ctx() -> EvalContext {
    bootstrap::language_context(ModuleRoots::empty()).expect("language context")
}

/// The recursion that bottoms out in a `call-cc` capture. The capture
/// happens at the bottom, so the captured chain is `depth` frames deep.
/// The recursion is deliberately NOT in tail position (`(+ 0 …)`): a tail
/// call would reuse the frame and the captured chain would stay one
/// frame deep, which would make the scan meaningless.
fn callcc_source(depth: usize) -> String {
    format!(
        "(defn deep [n] (if (= n 0) (call-cc (fn [k] (funcall k 0))) (+ 0 (deep (- n 1)))))\n(deep {depth})"
    )
}

/// The same recursion with no capture — the baseline curve.
fn baseline_source(depth: usize) -> String {
    format!("(defn deep [n] (if (= n 0) 0 (+ 0 (deep (- n 1)))))\n(deep {depth})")
}

/// The same recursion, bottoming out in the pause arm instead. The run
/// ends with the pause capture, so the measured window is the capture.
fn pause_source(depth: usize) -> String {
    format!("(defn deep [n] (if (= n 0) ({ARM}) (+ 0 (deep (- n 1)))))\n(deep {depth})")
}

/// A context whose pause request is armed by a flag the measured program
/// can raise from the inside.
///
/// The arm goes into the FUNCTION slot (`set_fn`), not the value slot:
/// ADR-087 split the env into a value tier and a function tier, and a
/// head-position call resolves the function tier. A value-slot binding
/// is unreachable from `({ARM})`, so the measured window would be the
/// "names no function" error fast-path rather than a capture.
fn pause_ctx() -> (EvalContext, Arc<AtomicBool>) {
    let mut ctx = language_ctx();
    let flag = Arc::new(AtomicBool::new(false));
    ctx.observation.arm_pause(flag.clone());
    let arm_flag = flag.clone();
    let native = NativeFn::new(ARM, move |_args, _engine| {
        arm_flag.store(true, Ordering::SeqCst);
        Ok(Value::Nil)
    });
    ctx.env
        .set_fn(ARM.to_string(), Value::NativeFunction(Arc::new(native)));
    (ctx, flag)
}

/// Compile once, outside the timed loop: the hot window must measure the
/// capture, not the compilation.
fn compile(ctx: &EvalContext, source: &str) -> Value {
    bytecode::compile_source(ctx, "capture_bench.zio", source).expect("compile")
}

/// What the measured program must produce. The three capture kinds have
/// three different observable outcomes, and each is checked ONCE before
/// any timing is believed: a program that short-circuits with an error
/// would otherwise look very fast.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Expect {
    /// The `call-cc` and the no-capture baseline: the recursion
    /// evaluates to 0.
    Zero,
    /// The pause capture: the run ends suspended.
    Paused,
}

/// Execute the program once and ASSERT its outcome, BEFORE any timing.
///
/// Fail-fast, not a boolean: a benchmark that skipped a failing case
/// would still exit 0, and the missing case would be invisible in the
/// output. A wrong result must stop the run.
fn verify(ctx: &EvalContext, module: &Value, expect: Expect, label: &str) {
    match bytecode::execute_module(ctx, module) {
        Ok(v) => {
            assert!(
                expect == Expect::Zero && matches!(v, Value::Integer(0)),
                "{label}: expected Ok(Integer(0)), got Ok({v:?})"
            );
        }
        Err(e) => {
            assert!(
                expect == Expect::Paused && matches!(e, EvalError::Paused { .. }),
                "{label}: expected Err(Paused), got Err({e})"
            );
        }
    }
}

/// The timed body for the `call-cc` and the baseline: the run must
/// succeed and evaluate to 0 on EVERY iteration.
///
/// The pre-check proves the program is sound; this proves it stayed
/// sound — a state that accumulates across iterations could drift, and
/// a drifted run would silently become a cheap error path.
fn timed_zero(ctx: &EvalContext, module: &Value, label: &str) -> Value {
    let value = bytecode::execute_module(ctx, module).expect("measured run must succeed");
    assert!(
        matches!(value, Value::Integer(0)),
        "{label}: measured run returned {value:?}, expected Integer(0)"
    );
    value
}

/// The timed body for the pause capture: the run must END SUSPENDED on
/// every iteration.
fn timed_paused(ctx: &EvalContext, module: &Value, label: &str) {
    match bytecode::execute_module(ctx, module) {
        Err(e) => assert!(
            matches!(e, EvalError::Paused { .. }),
            "{label}: measured run returned Err({e}), expected Err(Paused)"
        ),
        Ok(v) => panic!("{label}: measured run returned Ok({v:?}), expected Err(Paused)"),
    }
}

fn bench_capture_callcc(c: &mut Criterion) {
    let ctx = language_ctx();
    let mut group = c.benchmark_group("capture_callcc");
    for depth in DEPTHS {
        let module = compile(&ctx, &callcc_source(depth));
        let label = format!("capture_callcc depth_{depth}");
        // The measured program must provably evaluate to 0 before its
        // timing is believed.
        verify(&ctx, &module, Expect::Zero, &label);
        group.bench_function(format!("depth_{depth}"), |b| {
            b.iter(|| black_box(timed_zero(&ctx, &module, &label)))
        });
    }
    group.finish();
}

fn bench_capture_pause(c: &mut Criterion) {
    let mut group = c.benchmark_group("capture_pause");
    for depth in DEPTHS {
        let (ctx, flag) = pause_ctx();
        let module = compile(&ctx, &pause_source(depth));
        let label = format!("capture_pause depth_{depth}");
        // The measured program must provably END SUSPENDED before its
        // timing is believed: any other outcome means the pause never
        // happened and the window is not a capture at all.
        flag.store(false, Ordering::SeqCst);
        verify(&ctx, &module, Expect::Paused, &label);
        group.bench_function(format!("depth_{depth}"), |b| {
            // Each sample must arm from the bottom of the recursion again;
            // otherwise the request left by the prior sample captures at
            // the first dispatch checkpoint and hides the depth cost.
            b.iter(|| {
                flag.store(false, Ordering::SeqCst);
                timed_paused(&ctx, &module, &label)
            })
        });
    }
    group.finish();
}

fn bench_capture_baseline(c: &mut Criterion) {
    let ctx = language_ctx();
    let mut group = c.benchmark_group("capture_baseline");
    for depth in DEPTHS {
        let module = compile(&ctx, &baseline_source(depth));
        let label = format!("capture_baseline depth_{depth}");
        // The control program must provably evaluate to 0 too, so the
        // capture cost is a difference against a working baseline.
        verify(&ctx, &module, Expect::Zero, &label);
        group.bench_function(format!("depth_{depth}"), |b| {
            b.iter(|| black_box(timed_zero(&ctx, &module, &label)))
        });
    }
    group.finish();
}

criterion_group!(
    benches,
    bench_capture_callcc,
    bench_capture_pause,
    bench_capture_baseline,
);
criterion_main!(benches);

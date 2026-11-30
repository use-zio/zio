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
//! Run it explicitly — `cargo bench -p zio-core --bench capture_bench` —
//! so the general benchmark target stays fast. The recorded numbers live
//! in `benchmarks/history/`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use criterion::{Criterion, black_box, criterion_group, criterion_main};

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::bytecode;
use zio_core::context::EvalContext;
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
        .set(ARM.to_string(), Value::NativeFunction(Arc::new(native)));
    (ctx, flag)
}

/// Compile once, outside the timed loop: the hot window must measure the
/// capture, not the compilation.
fn compile(ctx: &EvalContext, source: &str) -> Value {
    bytecode::compile_source(ctx, "capture_bench.zio", source).expect("compile")
}

fn bench_capture_callcc(c: &mut Criterion) {
    let ctx = language_ctx();
    let mut group = c.benchmark_group("capture_callcc");
    for depth in DEPTHS {
        let module = compile(&ctx, &callcc_source(depth));
        group.bench_function(format!("depth_{depth}"), |b| {
            b.iter(|| black_box(bytecode::execute_module(&ctx, &module)))
        });
    }
    group.finish();
}

fn bench_capture_pause(c: &mut Criterion) {
    let mut group = c.benchmark_group("capture_pause");
    for depth in DEPTHS {
        let (ctx, flag) = pause_ctx();
        let module = compile(&ctx, &pause_source(depth));
        group.bench_function(format!("depth_{depth}"), |b| {
            // Each sample must arm from the bottom of the recursion again;
            // otherwise the request left by the prior sample captures at
            // the first dispatch checkpoint and hides the depth cost.
            b.iter(|| {
                flag.store(false, Ordering::SeqCst);
                black_box(bytecode::execute_module(&ctx, &module))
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
        group.bench_function(format!("depth_{depth}"), |b| {
            b.iter(|| black_box(bytecode::execute_module(&ctx, &module)))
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

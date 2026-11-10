//! Criterion groups are prefixed by execution engine so no number can
//! masquerade as another surface's cost (WP-03 measurement contract):
//!
//! - `stage0_ast/<name>` — the AST evaluator with reader time included.
//!   Stage-0 machinery only: NOT the production semantic authority.
//! - `vm_compile/<name>` — the Zio compiler compiling fixed sources to a
//!   module artifact (excludes context bootstrap).
//! - `vm_execute_precompiled/<name>` — hot VM: executing a module
//!   artifact that was compiled once outside the timed loop.
//! - `production_run_source/<name>` — the default script entry: read,
//!   per-form compile and execute in one call (bootstrap excluded).

use criterion::{Criterion, black_box, criterion_group, criterion_main};
use std::path::PathBuf;
use std::sync::Arc;

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::builtins;
use zio_core::bytecode;
use zio_core::context::EvalContext;
use zio_core::env::Env;
use zio_core::eval;
use zio_core::gc::Gc;
use zio_core::reader;
use zio_core::value::Value;

fn make_ctx() -> EvalContext {
    let env = Gc::new(Env::new(None));
    builtins::setup_env(&env);
    EvalContext::new(env)
}

/// A full language context with the stdlib and the compiled frontend
/// installed — the assembly every VM-path measurement runs against.
fn make_language_ctx() -> EvalContext {
    bootstrap::language_context(ModuleRoots::empty()).expect("language context")
}

fn eval_str(ctx: &EvalContext, input: &str) -> Value {
    let sexp = reader::read(input).unwrap();
    eval::eval_in_context(&sexp, ctx).unwrap()
}

fn load_stdlib(ctx: &EvalContext) {
    let source = zio_core::stdlib_source();
    let wrapped = format!("(do\n{source}\n)");
    let sexp = reader::read(&wrapped).unwrap();
    eval::eval_in_context(&sexp, ctx).unwrap();
}

fn define_helpers(ctx: &EvalContext) {
    eval_str(ctx, "(defn zero? [n] (= n 0))");
    eval_str(ctx, "(defn dec [n] (- n 1))");
    eval_str(ctx, "(defn inc [n] (+ n 1))");
}

// ── Arithmetic ───────────────────────────────────────────────────────

fn bench_arithmetic(c: &mut Criterion) {
    let ctx = make_ctx();

    c.bench_function("stage0_ast/add_10_ints", |b| {
        b.iter(|| black_box(eval_str(&ctx, "(+ 1 2 3 4 5 6 7 8 9 10)")))
    });

    define_helpers(&ctx);
    eval_str(
        &ctx,
        "(defn countdown [n] (if (zero? n) n (countdown (dec n))))",
    );

    // Recursive countdown exercises the AST evaluator's function-call
    // machinery (per-frame cost, tail self-call) — a different axis from
    // the `loop`/`recur` special form below. Same sum shape as the VM
    // group's sum_loop_unit, so the two engines can be compared.
    c.bench_function("stage0_ast/countdown_1k", |b| {
        b.iter(|| black_box(eval_str(&ctx, "(countdown 1000)")))
    });

    c.bench_function("stage0_ast/countdown_10k", |b| {
        b.iter(|| black_box(eval_str(&ctx, "(countdown 10000)")))
    });

    c.bench_function("stage0_ast/loop_1k", |b| {
        b.iter(|| {
            black_box(eval_str(
                &ctx,
                "(loop [i 0 total 0] (if (< i 1000) (recur (inc i) (+ total i)) total))",
            ))
        })
    });

    c.bench_function("stage0_ast/loop_10k", |b| {
        b.iter(|| {
            black_box(eval_str(
                &ctx,
                "(loop [i 0 total 0] (if (< i 10000) (recur (inc i) (+ total i)) total))",
            ))
        })
    });
}

// ── Function calls ──────────────────────────────────────────────────

fn bench_function_call(c: &mut Criterion) {
    let ctx = make_ctx();
    eval_str(&ctx, "(defn add [a b] (+ a b))");

    c.bench_function("stage0_ast/fn_call", |b| {
        b.iter(|| black_box(eval_str(&ctx, "(add 1 2)")))
    });

    eval_str(&ctx, "(defn make-add [x] (fn [y] (+ x y)))");
    eval_str(&ctx, "(def add5 (make-add 5))");

    c.bench_function("stage0_ast/closure_call", |b| {
        b.iter(|| black_box(eval_str(&ctx, "(add5 3)")))
    });
}

// ── List operations ─────────────────────────────────────────────────

fn bench_list_ops(c: &mut Criterion) {
    let ctx = make_ctx();
    eval_str(&ctx, "(def lst (list 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15))");
    eval_str(&ctx, "(defn double [x] (* x 2))");

    c.bench_function("stage0_ast/map_over_15", |b| {
        b.iter(|| black_box(eval_str(&ctx, "(map double lst)")))
    });

    c.bench_function("stage0_ast/filter_over_15", |b| {
        eval_str(&ctx, "(defn even-check [x] (= (mod x 2) 0))");
        b.iter(|| black_box(eval_str(&ctx, "(filter even-check lst)")))
    });

    c.bench_function("stage0_ast/cons_chain_5", |b| {
        b.iter(|| {
            black_box(eval_str(
                &ctx,
                "(cons 1 (cons 2 (cons 3 (cons 4 (cons 5 nil)))))",
            ))
        })
    });
}

// ── Macro expansion ─────────────────────────────────────────────────

fn bench_macro_expansion(c: &mut Criterion) {
    let ctx = make_ctx();
    eval_str(
        &ctx,
        "(defmacro unless [test body] (list 'if test nil body))",
    );

    c.bench_function("stage0_ast/macro_expand", |b| {
        b.iter(|| black_box(eval_str(&ctx, "(unless false 42)")))
    });
}

// ── GF Dispatch ─────────────────────────────────────────────────────

fn bench_gf_dispatch(c: &mut Criterion) {
    let ctx = make_ctx();
    eval_str(&ctx, "(defclass shape nil ())");
    eval_str(&ctx, "(defclass circle (shape) ())");
    eval_str(&ctx, "(defclass square (shape) ())");
    eval_str(&ctx, "(defgeneric draw (x))");
    eval_str(&ctx, "(defmethod draw ((x shape)) (str \"shape\"))");
    eval_str(&ctx, "(defmethod draw ((x circle)) (str \"circle\"))");
    eval_str(&ctx, "(defmethod draw ((x square)) (str \"square\"))");
    eval_str(&ctx, "(def ci (make-instance circle))");
    eval_str(&ctx, "(def si (make-instance square))");

    c.bench_function("stage0_ast/gf_dispatch_circle", |b| {
        b.iter(|| black_box(eval_str(&ctx, "(draw ci)")))
    });

    c.bench_function("stage0_ast/gf_dispatch_square", |b| {
        b.iter(|| black_box(eval_str(&ctx, "(draw si)")))
    });

    // Multi-dispatch
    eval_str(&ctx, "(defclass vehicle nil ())");
    eval_str(&ctx, "(defclass car (vehicle) ())");
    eval_str(&ctx, "(defclass truck (vehicle) ())");
    eval_str(&ctx, "(defgeneric collide (a b))");
    eval_str(
        &ctx,
        "(defmethod collide ((a vehicle) (b vehicle)) (str \"generic\"))",
    );
    eval_str(
        &ctx,
        "(defmethod collide ((a car) (b truck)) (str \"car-truck\"))",
    );
    eval_str(&ctx, "(def ci2 (make-instance car))");
    eval_str(&ctx, "(def ti (make-instance truck))");

    c.bench_function("stage0_ast/gf_multi_dispatch", |b| {
        b.iter(|| black_box(eval_str(&ctx, "(collide ci2 ti)")))
    });
}

// ── defstruct ───────────────────────────────────────────────────────

fn bench_defstruct(c: &mut Criterion) {
    let ctx = make_ctx();
    load_stdlib(&ctx);
    eval_str(&ctx, "(defstruct point [x y])");
    eval_str(&ctx, "(def p (point 10 20))");

    c.bench_function("stage0_ast/defstruct_construction", |b| {
        b.iter(|| black_box(eval_str(&ctx, "(point 1 2)")))
    });

    c.bench_function("stage0_ast/defstruct_access", |b| {
        b.iter(|| black_box(eval_str(&ctx, "(point-x p)")))
    });
}

// ── Error handling ──────────────────────────────────────────────────

fn bench_error_handling(c: &mut Criterion) {
    let ctx = make_ctx();

    c.bench_function("stage0_ast/try_catch_no_error", |b| {
        b.iter(|| black_box(eval_str(&ctx, "(try 42)")))
    });
}

// ── VM path: compile, hot precompiled execution, production entry ───

// Sums 0..=9999 via loop/recur; the program must print 49995000. The
// `recur` arm must sit in the true branch: with it in the false branch
// the loop body never runs and the benchmark measures an empty program
// (the AR-01 P2 defect this source replaced).
const VM_SOURCE_SUM: &str = "(def total (loop [i 0 total 0] (if (< i 10000) (recur (inc i) (+ total i)) total))) (println total)";
const VM_SOURCE_CALLS: &str = "(defn add [a b] (+ a b)) (defn drive [n] (if (zero? n) 0 (add (drive (- n 1)) 1))) (drive 500)";
const VM_SOURCE_MACRO: &str =
    "(defmacro unless [test body] (list 'if test nil body)) (unless false 42)";

fn bench_vm_compile(c: &mut Criterion) {
    let ctx = make_language_ctx();
    let mut group = c.benchmark_group("vm_compile");
    for (name, source) in [
        ("sum_loop_unit", VM_SOURCE_SUM),
        ("recursion_unit", VM_SOURCE_CALLS),
        ("macro_unit", VM_SOURCE_MACRO),
    ] {
        group.bench_function(name, |b| {
            b.iter(|| black_box(bytecode::compile_source(&ctx, "bench.zio", source).unwrap()))
        });
    }
    group.finish();
}

fn bench_vm_execute_precompiled(c: &mut Criterion) {
    let ctx = make_language_ctx();
    let mut group = c.benchmark_group("vm_execute_precompiled");
    for (name, source) in [
        ("sum_loop_unit", VM_SOURCE_SUM),
        ("recursion_unit", VM_SOURCE_CALLS),
        ("macro_unit", VM_SOURCE_MACRO),
    ] {
        // Compile once outside the timed loop: the hot-VM window must not
        // include reading, macro expansion or compilation.
        let module = bytecode::compile_source(&ctx, "bench.zio", source).unwrap();
        group.bench_function(name, |b| {
            b.iter(|| black_box(bytecode::execute_module(&ctx, &module).unwrap()))
        });
    }
    group.finish();
}

fn bench_production_run_source(c: &mut Criterion) {
    let ctx = make_language_ctx();
    let mut group = c.benchmark_group("production_run_source");
    for (name, source) in [
        ("sum_loop_unit", VM_SOURCE_SUM),
        ("recursion_unit", VM_SOURCE_CALLS),
        ("macro_unit", VM_SOURCE_MACRO),
    ] {
        group.bench_function(name, |b| {
            b.iter(|| black_box(bytecode::run_source(&ctx, "bench.zio", source).unwrap()))
        });
    }
    group.finish();
}

criterion_group!(
    benches,
    bench_arithmetic,
    bench_function_call,
    bench_list_ops,
    bench_macro_expansion,
    bench_gf_dispatch,
    bench_defstruct,
    bench_error_handling,
    bench_vm_compile,
    bench_vm_execute_precompiled,
    bench_production_run_source,
);
criterion_main!(benches);

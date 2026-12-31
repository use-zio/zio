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

use zio_core::io::{CapturingIoHost, IoHost};

fn make_ctx() -> EvalContext {
    let env = Gc::new(Env::new(None));
    builtins::setup_env(&env);
    let ctx = EvalContext::new(env);
    load_stdlib(&ctx);
    ctx
}

/// A language context whose stdout is CAPTURED instead of written to
/// the terminal.
///
/// The VM programs below PRINT their result (`sum_loop_unit` prints
/// `total`), so the correctness check must read what the program
/// printed — not only its return value, which is `println`'s nil.
fn make_capturing_ctx() -> (EvalContext, Arc<CapturingIoHost>) {
    let io = CapturingIoHost::new();
    let ctx = bootstrap::language_context_with_io(
        ModuleRoots::empty(),
        Arc::new(io.clone()) as Arc<dyn IoHost>,
    )
    .expect("language context");
    (ctx, Arc::new(io))
}

/// Execute a VM program ONCE and ASSERT its shape, before its timing
/// is believed. Fail-fast: a skipped case would still exit 0 and the
/// missing case would be invisible.
fn verify_vm(ctx: &EvalContext, module: &Value, expected: &str, label: &str) {
    let value = bytecode::execute_module(ctx, module)
        .unwrap_or_else(|e| panic!("{label}: measured program failed: {e}"));
    assert!(
        matches!(value, Value::Integer(_) | Value::Nil),
        "{label}: measured program returned {value:?}"
    );
    if expected == "printed" {
        // The caller checks the captured stdout separately.
        return;
    }
    assert_eq!(
        format!("{value:?}"),
        format!("Integer({expected})"),
        "{label}: measured program returned {value:?}, expected Integer({expected})"
    );
}

/// The timed body: the VM program must SUCCEED on every iteration. A
/// state that drifts across iterations would silently become a cheap
/// error path, so the shape is asserted every time.
fn timed_vm(ctx: &EvalContext, module: &Value, label: &str) -> Value {
    bytecode::execute_module(ctx, module)
        .unwrap_or_else(|e| panic!("{label}: measured run failed: {e}"))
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

/// An AST-level context that carries the HOF traversal as SOURCE.
///
/// `map`/`reduce`/`mapcar` are the ADR-087 §2.3 COMPILED artifact: the
/// bootstrap installs them as VM-backed closures, so calling `map` from
/// the AST face dispatches INTO the VM (`eval.rs` routes a compiled
/// callee through `bytecode::invoke_function`). A `stage0_ast/*`
/// measurement must not mix VM execution into an AST timing.
///
/// Loading `hof.zio` through the ordinary source entry installs the
/// SAME traversal as plain Zio source, so its body runs on the AST
/// evaluator (`compiled = false`) — the AST-level face this group
/// measures. `core.zio` comes along because `hof.zio` uses its
/// helpers.
fn make_ast_hof_ctx() -> EvalContext {
    let ctx = make_ctx();
    let source = zio_core::hof_source();
    let wrapped = format!("(do\n{source}\n)");
    let sexp = reader::read(&wrapped).unwrap();
    eval::eval_in_context(&sexp, &ctx).unwrap();
    ctx
}

fn define_helpers(ctx: &EvalContext) {
    eval_str(ctx, "(defun zero? (n) (= n 0))");
    eval_str(ctx, "(defun dec (n) (- n 1))");
    eval_str(ctx, "(defun inc (n) (+ n 1))");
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
        "(defun countdown (n) (if (zero? n) n (countdown (dec n))))",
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
                "(loop ((i 0) (total 0)) (if (< i 1000) (recur (inc i) (+ total i)) total))",
            ))
        })
    });

    c.bench_function("stage0_ast/loop_10k", |b| {
        b.iter(|| {
            black_box(eval_str(
                &ctx,
                "(loop ((i 0) (total 0)) (if (< i 10000) (recur (inc i) (+ total i)) total))",
            ))
        })
    });
}

// ── Function calls ──────────────────────────────────────────────────

fn bench_function_call(c: &mut Criterion) {
    let ctx = make_ctx();
    eval_str(&ctx, "(defun add (a b) (+ a b))");

    c.bench_function("stage0_ast/fn_call", |b| {
        b.iter(|| black_box(eval_str(&ctx, "(add 1 2)")))
    });

    eval_str(&ctx, "(defun make-add (x) (fn (y) (+ x y)))");
    // `def` binds the VALUE slot, and ADR-087 made a head-position call
    // resolve the FUNCTION slot: `(add5 3)` is refused with "names no
    // function". The value is called explicitly with `funcall`, which
    // is the in-frame Lisp-2 call primitive.
    eval_str(&ctx, "(def add5 (make-add 5))");

    c.bench_function("stage0_ast/closure_call", |b| {
        b.iter(|| black_box(eval_str(&ctx, "(call add5 3)")))
    });
}

// ── List operations ─────────────────────────────────────────────────

fn bench_list_ops(c: &mut Criterion) {
    // The AST-level context carries the HOF traversal as SOURCE, so
    // `map`/`filter` run on the AST evaluator and the timing stays
    // pure-AST (no VM compile/execute in the measured window).
    let ctx = make_ast_hof_ctx();
    eval_str(&ctx, "(def lst (list 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15))");
    // `double` is a `defn` — a FUNCTION-slot binding. ADR-087 makes a
    // function-slot name in VALUE position a reference error ("use
    // #'double to reference it"), so the callback is passed as the
    // function reference `#'double`.
    eval_str(&ctx, "(defun double (x) (* x 2))");

    c.bench_function("stage0_ast/map_over_15", |b| {
        b.iter(|| black_box(eval_str(&ctx, "(map #'double lst)")))
    });

    c.bench_function("stage0_ast/filter_over_15", |b| {
        eval_str(&ctx, "(defun even-check (x) (= (mod x 2) 0))");
        b.iter(|| black_box(eval_str(&ctx, "(filter #'even-check lst)")))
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
        "(defmacro unless (test body) (list 'if test nil body))",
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
    // `defstruct` EXPANDS to a form that calls `map` (one accessor per
    // field), so the context must carry the traversal. The AST-level
    // context supplies it as source, keeping this an AST measurement.
    let ctx = make_ast_hof_ctx();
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
const VM_SOURCE_SUM: &str = "(def total (loop ((i 0) (total 0)) (if (< i 10000) (recur (inc i) (+ total i)) total))) (println total)";
const VM_SOURCE_CALLS: &str = "(defun add (a b) (+ a b)) (defun drive (n) (if (zero? n) 0 (add (drive (- n 1)) 1))) (drive 500)";
const VM_SOURCE_MACRO: &str =
    "(defmacro unless (test body) (list 'if test nil body)) (unless false 42)";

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
    let mut group = c.benchmark_group("vm_execute_precompiled");
    for (name, source, expected) in [
        // `sum_loop_unit` PRINTS its total (49995000); the correctness
        // check reads the captured stdout, because the module's own
        // value is `println`'s nil.
        ("sum_loop_unit", VM_SOURCE_SUM, "printed"),
        ("recursion_unit", VM_SOURCE_CALLS, "500"),
        ("macro_unit", VM_SOURCE_MACRO, "42"),
    ] {
        let (ctx, io) = make_capturing_ctx();
        // Compile once outside the timed loop: the hot-VM window must not
        // include reading, macro expansion or compilation.
        let module = bytecode::compile_source(&ctx, "bench.zio", source).unwrap();
        let label = format!("vm_execute_precompiled/{name}");
        verify_vm(&ctx, &module, expected, &label);
        if expected == "printed" {
            let printed = io.text().trim().to_string();
            assert_eq!(
                printed, "49995000",
                "{label}: the program must print 49995000, printed {printed:?}"
            );
        }
        group.bench_function(name, |b| {
            b.iter(|| black_box(timed_vm(&ctx, &module, &label)))
        });
    }
    group.finish();
}

/// Focused ADR-088 stateless-prompt cost: each loop iteration evaluates
/// a `(handle ...)` with NONEMPTY clauses (a fresh stateless install —
/// the pair table moves off the operand stack, no state cells) plus
/// exactly ONE perform dispatch; `decline` returns from the clause
/// without resuming, `resume` delivers through the delimited slice back
/// into the body. The totals pin both paths (Σi = 499500,
/// Σ(2i+1) = 1000000) before any timing is believed.
const VM_SOURCE_EFFECT_DECLINE: &str = "\
(defun decline-once (x) (handle (perform 'tick x) ('tick (y) y))) \
(loop ((i 0) (total 0)) (if (< i 1000) (recur (inc i) (+ total (decline-once i))) total))";
const VM_SOURCE_EFFECT_RESUME: &str = "\
(defun resume-once (x) (handle (+ 1 (perform 'tick x)) ('tick (y) (resume (* y 2))))) \
(loop ((i 0) (total 0)) (if (< i 1000) (recur (inc i) (+ total (resume-once i))) total))";

fn bench_vm_effect_stateless(c: &mut Criterion) {
    let ctx = make_language_ctx();
    let mut group = c.benchmark_group("vm_execute_precompiled");
    for (name, source, expected) in [
        (
            "effect_stateless_decline",
            VM_SOURCE_EFFECT_DECLINE,
            "499500",
        ),
        (
            "effect_stateless_resume",
            VM_SOURCE_EFFECT_RESUME,
            "1000000",
        ),
    ] {
        let module = bytecode::compile_source(&ctx, "bench.zio", source).unwrap();
        let label = format!("vm_execute_precompiled/{name}");
        verify_vm(&ctx, &module, expected, &label);
        group.bench_function(name, |b| {
            b.iter(|| black_box(timed_vm(&ctx, &module, &label)))
        });
    }
    group.finish();
}
/// Focused tail-recursion hot loop (PerfReview P3): the self `recur`
/// compiles to TailCall, so every iteration takes the exec_call tail
/// path — the D2 single dyn-chain scan and the D4 boundary stamp both
/// live there. The paired baseline is the SAME per-iteration work as
/// bounded plain self-recursion (Outcome::Call push/pop, 1000-deep
/// chunks so the depth ceiling never fires). The two cases share one
/// group function, so their samples run adjacently in the same process
/// — an interleaved pair, not a cold-process comparison. Totals are
/// pinned (Σ = 100000) before any timing is believed.
const VM_SOURCE_TAIL_LOOP: &str = "(defun spin (i) (if (< i 100000) (spin (inc i)) i)) (spin 0)";
const VM_SOURCE_PLAIN_LOOP: &str = "(defun chunk (i) (if (< i 1000) (chunk (inc i)) i)) \
 (loop ((i 0) (acc 0)) (if (< i 100) (recur (inc i) (+ acc (chunk 0))) acc))";

fn bench_vm_tail_loop(c: &mut Criterion) {
    let ctx = make_language_ctx();
    let mut group = c.benchmark_group("vm_execute_precompiled");
    for (name, source, expected) in [
        ("tail_loop_unit", VM_SOURCE_TAIL_LOOP, "100000"),
        ("plain_loop_baseline", VM_SOURCE_PLAIN_LOOP, "100000"),
    ] {
        let module = bytecode::compile_source(&ctx, "bench.zio", source).unwrap();
        let label = format!("vm_execute_precompiled/{name}");
        verify_vm(&ctx, &module, expected, &label);
        group.bench_function(name, |b| {
            b.iter(|| black_box(timed_vm(&ctx, &module, &label)))
        });
    }
    group.finish();
}

fn bench_production_run_source(c: &mut Criterion) {
    let mut group = c.benchmark_group("production_run_source");
    for (name, source, expected) in [
        ("sum_loop_unit", VM_SOURCE_SUM, "printed"),
        ("recursion_unit", VM_SOURCE_CALLS, "500"),
        ("macro_unit", VM_SOURCE_MACRO, "42"),
    ] {
        let (ctx, io) = make_capturing_ctx();
        let label = format!("production_run_source/{name}");
        // The production entry is read + per-form compile + execute, so
        // the correctness check runs the SAME entry once, before the
        // timing is believed.
        let value = bytecode::run_source(&ctx, "bench.zio", source)
            .unwrap_or_else(|e| panic!("{label}: measured program failed: {e}"));
        assert!(
            matches!(value, Value::Integer(_) | Value::Nil),
            "{label}: measured program returned {value:?}"
        );
        if expected == "printed" {
            let printed = io.text().trim().to_string();
            assert_eq!(
                printed, "49995000",
                "{label}: the program must print 49995000, printed {printed:?}"
            );
        } else {
            assert_eq!(
                format!("{value:?}"),
                format!("Integer({expected})"),
                "{label}: measured program returned {value:?}, expected Integer({expected})"
            );
        }
        group.bench_function(name, |b| {
            b.iter(|| {
                black_box(
                    bytecode::run_source(&ctx, "bench.zio", source)
                        .unwrap_or_else(|e| panic!("{label}: measured run failed: {e}")),
                )
            })
        });
    }
    group.finish();
}

fn bench_vm_amop(c: &mut Criterion) {
    let mut group = c.benchmark_group("vm_execute_precompiled");

    let cases: &[(&str, &str, &str, &str)] = &[
        (
            "amop_slot_read_open_fastpath",
            r#"
(defclass OpenPoint () ((x :initarg :x) (y :initarg :y)))
(def *p* (make-instance OpenPoint :x 7 :y 11))
"#,
            r#"
(loop ((i 0) (acc 0))
  (if (< i 1000)
    (recur (+ i 1) (+ acc (slot-value *p* :x)))
    acc))
"#,
            "7000",
        ),
        (
            "amop_slot_read_sealed_dense",
            r#"
(defclass SealedPoint () ((x :initarg :x) (y :initarg :y)) (:sealed true))
(def *sp* (make-instance SealedPoint :x 7 :y 11))
"#,
            r#"
(loop ((i 0) (acc 0))
  (if (< i 1000)
    (recur (+ i 1) (+ acc (slot-value *sp* :x)))
    acc))
"#,
            "7000",
        ),
        (
            "amop_slot_read_custom_metaclass",
            r#"
(defclass CountedMeta (StandardClass) ())
(defmethod slot-value-using-class ((cls CountedMeta) inst slot)
  (+ (call-next-method) 1))
(defclass CustomPoint () ((x :initarg :x)) (:metaclass CountedMeta))
(def *cp* (make-instance CustomPoint :x 6))
"#,
            r#"
(loop ((i 0) (acc 0))
  (if (< i 1000)
    (recur (+ i 1) (+ acc (slot-value *cp* :x)))
    acc))
"#,
            "7000",
        ),
        (
            "amop_gf_dispatch_hot",
            r#"
(defclass Item () ((v :initarg :v)))
(defgeneric score (x))
(defmethod score ((x Item)) (slot-value x :v))
(def *item* (make-instance Item :v 7))
"#,
            r#"
(loop ((i 0) (acc 0))
  (if (< i 1000)
    (recur (+ i 1) (+ acc (score *item*)))
    acc))
"#,
            "7000",
        ),
        (
            "amop_layer_dispatch_hot",
            r#"
(defclass LItem () ((v :initarg :v)))
(defgeneric lscore (x))
(defmethod lscore ((x LItem)) (slot-value x :v))
(deflayer Boost)
(defmethod lscore ((x LItem)) :in Boost (+ (call-next-method) 1))
(def *litem* (make-instance LItem :v 6))
"#,
            r#"
(with-layers [Boost]
  (loop ((i 0) (acc 0))
    (if (< i 1000)
      (recur (+ i 1) (+ acc (lscore *litem*)))
      acc)))
"#,
            "7000",
        ),
        (
            "amop_epoch_invalidation_cycle",
            r#"
(defclass InvItem () ((v :initarg :v)))
(defgeneric iscore (x))
(defmethod iscore ((x InvItem)) (slot-value x :v))
(def *iitem* (make-instance InvItem :v 7))
(def *extra-m* (fn (x) (+ (slot-value x :v) 3)))
"#,
            r#"
(loop ((i 0) (acc 0))
  (if (< i 100)
    (let* ((_ (add-method! #'iscore :around '(InvItem) (fn (x) (+ (call-next-method) 3))))
           (a (iscore *iitem*))
           (_ (remove-method! #'iscore :around '(InvItem)))
           (b (iscore *iitem*)))
      (recur (+ i 1) (+ acc a b)))
    acc))
"#,
            "1700",
        ),
    ];

    for (name, setup, body, expected) in cases {
        let ctx = make_language_ctx();
        let label = format!("vm_execute_precompiled/{name}");
        bytecode::run_source(&ctx, "amop_setup.zio", setup)
            .unwrap_or_else(|e| panic!("{label}: setup failed: {e}"));
        let module = bytecode::compile_source(&ctx, "amop_body.zio", body)
            .unwrap_or_else(|e| panic!("{label}: compile failed: {e}"));
        verify_vm(&ctx, &module, expected, &label);
        group.bench_function(*name, |b| {
            b.iter(|| black_box(timed_vm(&ctx, &module, &label)))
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
    bench_vm_effect_stateless,
    bench_vm_tail_loop,
    bench_vm_amop,
);
criterion_main!(benches);

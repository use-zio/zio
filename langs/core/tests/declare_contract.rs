//! ADR-093 §3/§4 contract: the compile-time declaration pass running for
//! real on the VM face (bytecode::run_source — the CLI production path).
//!
//! Pinned here: the module modes are truly consumed (typecheck/safety),
//! the position discipline (block-head only, non-empty body, plain `do`
//! refused), the top-level single-target sugar normalizing into the same
//! clause structure, the Fn signature conflict rule (top level vs defun
//! body), the let*/let scope attribution, the atomic recur re-binding
//! validation, the runtime check policy per safety mode, and the closed
//! `:effects` gate that never mistakes an open callee for the empty set.
//!
//! Every declare-derived runtime check is an ordinary `check-type` call
//! (L1) — no new wire opcode; source declarations and
//! `Instruction::Declare` (forward-slot reservation) stay independent.
//! The AST/meta faces do not carry `declare` yet; this contract pins the
//! compiled face only.

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::bytecode;
use zio_core::context::EvalContext;
use zio_core::error::EvalError;
use zio_core::io::CapturingIoHost;
use zio_core::value::Value;

fn context() -> EvalContext {
    bootstrap::language_context(ModuleRoots::empty()).expect("language context")
}

fn context_with_output(host: CapturingIoHost) -> EvalContext {
    bootstrap::language_context_with_io(ModuleRoots::empty(), std::sync::Arc::new(host))
        .expect("language context with io")
}

fn run(src: &str) -> Result<Value, EvalError> {
    bytecode::run_source(&context(), "declare-contract", src)
}

fn compile_error(src: &str) -> (String, String) {
    let err = run(src).expect_err("source must fail to compile");
    match err {
        EvalError::CompilerDiagnostic {
            category, message, ..
        } => (category.as_str().to_string(), message),
        other => panic!("expected a compiler diagnostic, got: {other:?}"),
    }
}

fn expect_category(src: &str, category: &str) {
    let (got, message) = compile_error(src);
    assert_eq!(got, category, "wrong diagnostic category for: {message}");
}

/// A block-head declare constrains the parameter at the call boundary
/// (default modes: typecheck :warn, safety :boundary — ADR-012).
#[test]
fn parameter_declaration_is_checked_at_entry() {
    let ok =
        run("(defun f (x) (declare (type Integer x)) (+ x 1))\n(f 41)").expect("declared param");
    assert_eq!(ok, Value::Integer(42));
    let err = run("(defun f (x) (declare (type Integer x)) x)\n(f \"s\")
")
    .expect_err("bad param type must raise type-error at entry");
    assert!(matches!(err, EvalError::TypeCheck { .. }), "{err:?}");
}

/// `safety :trust` skips the declaration-derived checks entirely.
#[test]
fn trust_skips_parameter_checks() {
    let v = run("(module app/trust (edition 1) (safety :trust))\n\
         (defun f (x) (declare (type Integer x)) x)\n\
         (def main (f \"s\"))
")
    .expect("trust must skip the entry check");
    assert_eq!(v, Value::String("s".into()));
}

/// Under the default :boundary safety the call-boundary checks stay. The
/// module-internal binding checks stay too: ADR-093 §4.4 drops a
/// redundant internal check only for a value the static checker
/// ACTUALLY verified — a typecheck :strict mode declaration alone is
/// policy, never proof, and the compile pass has no integrated static
/// verifier yet.
#[test]
fn boundary_checks_require_static_proof_to_drop() {
    // Parameter check stays (call boundary) for dynamic/unproven arguments.
    let src = "(module app/strict (edition 1) (typecheck :strict) (export [f]))\n\
               (declare #'f (Fn (Integer) Integer))\n\
               (defun f (x) (declare (type Integer x)) x)\n\
               (def dyn (if (> 2 1) \"s\" 0))\n\
               (def main (f dyn))\n";
    let err = run(src).expect_err("boundary keeps the call-boundary check");
    assert!(matches!(err, EvalError::TypeCheck { .. }), "{err:?}");
    // Internal let binding check stays: :strict is not evidence.
    let src = "(module app/strict2 (edition 1) (typecheck :strict) (export [f]))\n\
               (declare #'f (Fn () Integer))\n\
               (defun f () (let ((y \"s\")) (declare (type Integer y)) 1))\
               (def main (f))\n";
    let err = run(src).expect_err("mode declaration is not static proof");
    assert!(matches!(err, EvalError::TypeCheck { .. }), "{err:?}");
}

/// let/let*/loop binding checks run under the default modes.
#[test]
fn binding_declarations_are_checked() {
    run("(let ((a 1) (b 2)) (declare (type Integer a b)) (+ a b))").expect("declared let bindings");
    let err = run("(let ((a 1) (b \"s\")) (declare (type Integer a b)) a)")
        .expect_err("bad let binding type");
    assert!(matches!(err, EvalError::TypeCheck { .. }), "{err:?}");
    let err = run("(loop ((i 0)) (declare (type Integer i)) (if (< i 3) (recur \"s\") i))")
        .expect_err("bad loop binding type at entry");
    assert!(matches!(err, EvalError::TypeCheck { .. }), "{err:?}");
    // let* final-binding attribution: only the body-visible binding.
    run("(let* ((x 1) (x (+ x 1))) (declare (type Integer x)) x)").expect("final binding matches");
    let err = run("(let* ((x 1) (x \"s\")) (declare (type Integer x)) x)")
        .expect_err("final binding mismatch");
    assert!(matches!(err, EvalError::TypeCheck { .. }), "{err:?}");
    // A destructured binding is a new binding of this block.
    let err = run("(let (([a b] [1 \"s\"])) (declare (type Integer a b)) a)")
        .expect_err("destructured binding check");
    assert!(matches!(err, EvalError::TypeCheck { .. }), "{err:?}");
}

/// recur re-binding is atomic: all arguments are validated before any
/// loop slot commits (ADR-093 §3.4).
#[test]
fn recur_validates_all_arguments_before_committing() {
    let err = run("(loop ((i 0) (acc 0))\n\
         (declare (type Integer i acc))\n\
         (if (< i 3)\n\
         (recur (+ i 1) (if (= i 1) \"bad\" (+ acc i)))\n\
         acc))")
    .expect_err("second-round bad acc must raise at the recur site");
    assert!(matches!(err, EvalError::TypeCheck { .. }), "{err:?}");
    // A fully valid recursion still runs to completion.
    let v = run("(loop ((i 0) (acc 0)) (declare (type Integer i acc)) (if (< i 4) (recur (+ i 1) (+ acc i)) acc))")
        .expect("valid recur loop");
    assert_eq!(v, Value::Integer(6));
}

/// Top-level declarations constrain the value at the definition site.
#[test]
fn top_level_declaration_checks_global_definitions() {
    run("(declare *g* Integer)\n(def *g* 5)\n(def h *g*)").expect("declared def");
    let err =
        run("(declare *g* Integer)\n(def *g* \"s\")").expect_err("bad global definition value");
    assert!(matches!(err, EvalError::TypeCheck { .. }), "{err:?}");
}

/// Position discipline: contiguous block head only, non-empty body, and
/// never inside a plain `do` block.
#[test]
fn position_discipline_is_typed() {
    expect_category(
        "(defun f () 1 (declare (type Integer x)) 2)",
        "invalid-declare-clause",
    );
    expect_category(
        "(do (declare (type Integer x)) 1)",
        "invalid-declare-clause",
    );
    expect_category(
        "(defun f () (declare (type Integer x)))",
        "invalid-declare-clause",
    );
    expect_category(
        "(let ((x 1)) (declare (type Integer x)))",
        "invalid-declare-clause",
    );
    // Multiple contiguous declares are legal; the sugar form too. The
    // declared global is defined before use: a declare never creates a
    // binding (deleting every declare must leave legal dynamic Zio).
    run("(declare *v* Integer)\n\
         (def *v* 1)\n\
         (defun f (x)\n\
         (declare (type Integer x))\n\
         (declare (returns Integer))\n\
         x)\n\
         (def main (f *v*))")
    .expect("contiguous declares and sugar");
}

/// Clause position table (ADR-093 §3.1) is enforced.
#[test]
fn clause_position_table_is_enforced() {
    expect_category(
        "(defun f () (declare (ftype (Fn () Integer) #'g)) 1)",
        "invalid-declare-clause",
    );
    expect_category("(declare (effects ()) ) 1", "invalid-declare-clause");
    run("(defun f () 1)").expect("should compile");
}

/// Top-level sugar normalizes into the same clause structure.
#[test]
fn single_target_sugar_normalizes() {
    let v = run("(declare #'inc (Fn (Integer) Integer))\n\
         (defun inc (x) (+ x 1))\n\
         (def main (inc 1))")
    .expect("ftype sugar");
    assert_eq!(v, Value::Integer(2));
}

/// Fn common signature: top level vs defun body must agree.
#[test]
fn signature_conflicts_are_compile_errors() {
    expect_category(
        "(declare #'f (Fn (Integer) Integer))\n\
         (defun f (x) (declare (returns String)) x)\n\
         (def main (f 1))",
        "declare-conflict",
    );
    expect_category(
        "(declare #'f (Fn (Integer) Integer))\n\
         (defun f (x) (declare (type Integer x)) x)\n\
         (declare #'f (Fn (String) String))\n\
         (def main (f 1))",
        "declare-conflict",
    );
    // The same declaration twice is idempotent, not a conflict.
    run("(declare #'f (Fn (Integer) Integer))\n\
         (declare #'f (Fn (Integer) Integer))\n\
         (defun f (x) (declare (type Integer x)) x)\n\
         (def main (f 1))")
    .expect("idempotent declarations");
}

/// typecheck :strict requires a signature declaration for every exported
/// function; exported values stay free of the requirement.
#[test]
fn strict_modules_require_exported_function_declarations() {
    expect_category(
        "(module app/gate (edition 1) (typecheck :strict) (export [f]))\n\
         (defun f (x) x)
",
        "undeclared-export",
    );
    run(
        "(module app/gate-ok (edition 1) (typecheck :strict) (export [f tag]))\n\
         (declare #'f (Fn (Integer) Integer))\n\
         (defun f (x) (declare (type Integer x)) x)\n\
         (def tag \"v\")\n\
         (def main (f 1))
",
    )
    .expect("declared export passes the gate");
    // Non-strict modules do not gate.
    run(
        "(module app/loose (edition 1) (export [f]))\n(defun f (x) x)
",
    )
    .expect("loose module does not gate");
}

/// Closed `:effects` gate: an undeclared callee is OPEN, never the empty
/// set; :strict rejects at compile time, :warn reports without blocking,
/// :off never checks.
#[test]
fn closed_effects_gate_unknown_open_callees() {
    expect_category(
        "(module app/eff (edition 1) (typecheck :strict))\n\
         (declare #'g (Fn () Integer))\n\
         (defun g () 1)\n\
         (defun f () (declare (effects ())) (g))\n\
         (def main (f))
",
        "open-effect-call",
    );
    // Declared closed effects that are a subset pass.
    run("(module app/eff-ok (edition 1) (typecheck :strict))\n\
         (declare #'g (Fn () Integer :effects ()))\n\
         (defun g () 1)\n\
         (defun f () (declare (effects ())) (g))\n\
         (def main (f))
")
    .expect("declared pure callee passes");
    // A callee with effects outside the declared set is rejected.
    expect_category(
        "(module app/eff-esc (edition 1) (typecheck :strict))\n\
         (declare #'g (Fn () Integer :effects (NetEffect)))\n\
         (defun g () 1)\n\
         (defun f () (declare (effects ()) ) (g))\n\
         (def main (f))
",
        "open-effect-call",
    );
    // Off modules never check: the unknown callee must NOT surface as
    // the effect gate's compile-time open-effect-call refusal. The
    // call still fails later (runtime unbound, or the loader's global
    // resolution refusal) — that is the point, the gate was off.
    let err = run("(module app/eff-off (edition 1) (typecheck :off))\n\
         (defun f () (declare (effects ())) (unknown-fn))\n\
         (def main (f))
")
    .expect_err("effect gate is off without typecheck");
    assert!(
        !format!("{err:?}").contains("open-effect-call"),
        "the closed-:effects gate must be off: {err:?}"
    );
    run("(module app/eff-open (edition 1) (typecheck :strict))\n\
         (defun g () 1)\n\
         (defun f () (g))\n\
         (def main (f))
")
    .expect("functions without a closed :effects declaration are not gated");
}

/// The pure-primitive exemption is identity-proven, never spelling-only:
/// a whitelisted, live-native primitive passes inside a closed
/// :effects body (including the desugar's own `(apply #'native …)`
/// shape); a host/unannotated native and a same-name rebinding stay
/// open (ADR-093 §4.3).
#[test]
fn effect_gate_exempts_only_proven_pure_primitives() {
    // Whitelisted pure primitives pass.
    run("(module app/pure (edition 1) (typecheck :strict))\n\
         (defun f () (declare (effects ())) (+ 1 (count [1 2])))\n\
         (def main (f))
")
    .expect("proven pure primitives pass the closed gate");
    // The desugar's own generated shape: a &rest paren lambda list
    // builds %tail through (apply #'list (slice …)) inside the closed
    // body — the invoked identity is a literal on the form.
    run("(module app/applylit (edition 1) (typecheck :strict))\n\
         (defun f (&rest xs) (declare (effects ())) (count xs))\n\
         (def main (f 1 2))
")
    .expect("desugar apply with a literal native ref passes");
    // An unannotated native stays open even when factually pure.
    expect_category(
        "(module app/str (edition 1) (typecheck :strict))\n\
         (defun f () (declare (effects ())) (str 1))\n\
         (def main (f))
",
        "open-effect-call",
    );
    // A same-name rebinding is the user's own function: never exempted.
    expect_category(
        "(module app/shadow (edition 1) (typecheck :strict))\n\
         (defun > (a b) (perform 'NetEffect 1))\n\
         (defun f () (declare (effects ())) (> 1 2))\n\
         (def main (f))
",
        "open-effect-call",
    );
}

/// :warn reports the open-effect diagnostic without blocking the run.
#[test]
fn warn_mode_reports_without_blocking() {
    let host = CapturingIoHost::new();
    let ctx = context_with_output(host);
    let src = "(module app/warn (edition 1) (typecheck :warn))\n\
               (defun g () 1)\n\
               (defun f () (declare (effects ())) (g))\n\
               (def main (f))
";
    let v =
        bytecode::run_source(&ctx, "declare-warn", src).expect("warn mode must not block the run");
    assert_eq!(v, Value::Integer(1));
}

/// perform inside a closed :effects body must belong to the set, unless
/// an enclosing handle covers the op.
#[test]
fn perform_gating_and_handle_deduction() {
    expect_category(
        "(module app/perf (edition 1) (typecheck :strict))\n\
         (defun f () (declare (effects ())) (perform 'Read 1))\n\
         (def main (f))
",
        "open-effect-call",
    );
    run(
        "(module app/perf-covered (edition 1) (typecheck :strict))\n\
         (defun f () (declare (effects ()))\n\
         (handle (perform 'Read 1) ('Read (n) n)))\n\
         (def main (f))
",
    )
    .expect("handle-covered perform is deducted");
    run("(module app/perf-set (edition 1) (typecheck :strict))\n\
         (defun f () (declare (effects (Read))) (perform 'Read 1))\n\
         (def main (handle (f) ('Read (n) n)))
")
    .expect("perform within the declared set passes");
}

/// Declarations are lexical: a let's block-head declare neither touches
/// the outer variable nor outlives the block.
#[test]
fn declaration_scope_is_lexical() {
    let v = run("(def x \"outer\")\n\
         (let ((x 1)) (declare (type Integer x)) x)")
    .expect("inner binding declared");
    assert_eq!(v, Value::Integer(1));
    let v = run("(def x \"outer\") (let ((x 1)) (declare (type Integer x)) x) (def main x)")
        .expect("outer variable untouched");
    assert_eq!(v, Value::String("outer".into()));
    // Free-variable declaration: an entry assertion on the outer cell.
    run("(def s \"a\") (let () (declare (type String s)) s)").expect("free variable assertion");
    let err = run("(def s 1) (let () (declare (type String s)) s)")
        .expect_err("free variable assertion mismatch");
    assert!(matches!(err, EvalError::TypeCheck { .. }), "{err:?}");
}

/// ADR-012 D4: plain scripts default to `typecheck :off`; `zio check` /
/// `zio test` / REPL opt into default `:warn` via `set_default_typecheck_mode`;
/// explicit `(typecheck :warn)` warns through the structured warning channel
/// (never stdout!), and `(typecheck :off)` silences warnings explicitly.
#[test]
fn default_typecheck_mode_is_off_for_plain_scripts_and_warn_routes_off_stdout() {
    // 1. Plain top-level script defaults to :off (zero warnings, silent stdout).
    let host_top = CapturingIoHost::new();
    let ctx_top = bootstrap::language_context_with_io(
        ModuleRoots::empty(),
        std::sync::Arc::new(host_top.clone()),
    )
    .expect("ctx");
    ctx_top.set_capture_warnings_only(true);
    let v = bytecode::run_source(
        &ctx_top,
        "plain-script",
        "(defun g () 42)\n(defun f () (declare (effects ())) (g))\n(f)",
    )
    .expect("plain script runs cleanly");
    assert_eq!(v, Value::Integer(42));
    assert!(
        ctx_top.take_compile_warnings().is_empty(),
        "plain script defaults to :off and emits zero warnings"
    );
    assert!(host_top.text().is_empty(), "stdout must stay clean");

    // 2. Opt-in default `:warn` (used by zio check / zio test / REPL) warns
    // via the structured warning channel and NEVER writes to stdout.
    let host_warn = CapturingIoHost::new();
    let ctx_warn = bootstrap::language_context_with_io(
        ModuleRoots::empty(),
        std::sync::Arc::new(host_warn.clone()),
    )
    .expect("ctx");
    ctx_warn.set_default_typecheck_mode(Some("warn"));
    ctx_warn.set_capture_warnings_only(true);
    let v = bytecode::run_source(
        &ctx_warn,
        "repl-warn",
        "(defun g () 42)\n(defun f () (declare (effects ())) (g))\n(f)",
    )
    .expect(":warn must not block execution");
    assert_eq!(v, Value::Integer(42));
    assert!(
        !ctx_warn.take_compile_warnings().is_empty(),
        "opt-in :warn on annotated unit must record compile warning"
    );
    assert!(
        host_warn.text().is_empty(),
        "warnings must NEVER leak into stdout, got: {:?}",
        host_warn.text()
    );

    // 3. Module with explicit `(typecheck :warn)` warns off stdout.
    let host_mod = CapturingIoHost::new();
    let ctx_mod = bootstrap::language_context_with_io(
        ModuleRoots::empty(),
        std::sync::Arc::new(host_mod.clone()),
    )
    .expect("ctx");
    ctx_mod.set_capture_warnings_only(true);
    let v = bytecode::run_source(
        &ctx_mod,
        "mod-explicit-warn",
        "(module app/explicit-warn (edition 1) (typecheck :warn))\n\
         (defun g () 7)\n\
         (defun f () (declare (effects ())) (g))\n\
         (def main (f))",
    )
    .expect("module :warn must not block execution");
    assert_eq!(v, Value::Integer(7));
    assert!(
        !ctx_mod.take_compile_warnings().is_empty(),
        "module with (typecheck :warn) must record warning"
    );
    assert!(host_mod.text().is_empty(), "stdout must stay clean");

    // 4. Explicit (typecheck :off) overrides opt-in default :warn.
    let host_off = CapturingIoHost::new();
    let ctx_off = bootstrap::language_context_with_io(
        ModuleRoots::empty(),
        std::sync::Arc::new(host_off.clone()),
    )
    .expect("ctx");
    ctx_off.set_default_typecheck_mode(Some("warn"));
    ctx_off.set_capture_warnings_only(true);
    let v = bytecode::run_source(
        &ctx_off,
        "mod-explicit-off",
        "(module app/explicit-off (edition 1) (typecheck :off))\n\
         (defun g () 11)\n\
         (defun f () (declare (effects ())) (g))\n\
         (def main (f))",
    )
    .expect("explicit :off runs cleanly");
    assert_eq!(v, Value::Integer(11));
    assert!(
        ctx_off.take_compile_warnings().is_empty(),
        "explicit (typecheck :off) must silence warnings"
    );
}

// ── ADR-012 Stage 2: shallow-handle conservatism & occurrence typing ──

#[test]
fn stage2_shallow_handler_allows_single_perform_and_rejects_second_or_loop_trigger() {
    // Deep handler covers repeated performs and loop performs.
    let deep_ok = "(module app/deep-ok (edition 1) (typecheck :strict) (export [f]))\n\
                   (declare #'f (Fn () Integer :effects ()))\n\
                   (defun f ()\n\
                     (declare (effects ()))\n\
                     (handle (do (perform 'Ask 1) (perform 'Ask 2)\n\
                                 (loop ((i 0)) (if (< i 2) (do (perform 'Ask i) (recur (+ i 1))) 42)))\n\
                       ('Ask (v) (resume v))))\n\
                   (def main (f))\n";
    assert_eq!(
        run(deep_ok).expect("deep handler covers repeated performs"),
        Value::Integer(42)
    );

    // Shallow handler covers a SINGLE straight-line perform.
    let shallow_once = "(module app/sh-once (edition 1) (typecheck :strict) (export [f]))\n\
                        (declare #'f (Fn () Integer :effects ()))\n\
                        (defun f ()\n\
                          (declare (effects ()))\n\
                          (handle (perform 'Ask 7)\n\
                            (&shallow)\n\
                            ('Ask (v) (resume v))))\n\
                        (def main (f))\n";
    assert_eq!(
        run(shallow_once).expect("shallow handler covers single perform"),
        Value::Integer(7)
    );

    // Shallow handler REJECTS a second sequential perform (may escape).
    let shallow_twice = "(module app/sh-twice (edition 1) (typecheck :strict) (export [f]))\n\
                         (declare #'f (Fn () Integer :effects ()))\n\
                         (defun f ()\n\
                           (declare (effects ()))\n\
                           (handle (do (perform 'Ask 1) (perform 'Ask 2))\n\
                             (&shallow)\n\
                             ('Ask (v) (resume v))))\n";
    expect_category(shallow_twice, "open-effect-call");

    // Shallow handler REJECTS a perform inside a loop (may execute >1 time).
    let shallow_loop = "(module app/sh-loop (edition 1) (typecheck :strict) (export [f]))\n\
                        (declare #'f (Fn () Integer :effects ()))\n\
                        (defun f ()\n\
                          (declare (effects ()))\n\
                          (handle (loop ((i 0)) (if (< i 2) (do (perform 'Ask i) (recur (+ i 1))) 0))\n\
                            (&shallow)\n\
                            ('Ask (v) (resume v))))\n";
    expect_category(shallow_loop, "open-effect-call");

    // Mutually exclusive if branches may each perform once under &shallow,
    // but a subsequent perform after the if is rejected.
    let shallow_if_ok = "(module app/sh-if-ok (edition 1) (typecheck :strict) (export [f]))\n\
                         (declare #'f (Fn (Boolean) Integer :effects ()))\n\
                         (defun f (b)\n\
                           (declare (effects ()))\n\
                           (handle (if b (perform 'Ask 1) (perform 'Ask 2))\n\
                             (&shallow)\n\
                             ('Ask (v) (resume v))))\n\
                         (def main (f true))\n";
    assert_eq!(
        run(shallow_if_ok).expect("mutually exclusive shallow branches ok"),
        Value::Integer(1)
    );

    let shallow_if_leak = "(module app/sh-if-leak (edition 1) (typecheck :strict) (export [f]))\n\
                           (declare #'f (Fn (Boolean) Integer :effects ()))\n\
                           (defun f (b)\n\
                             (declare (effects ()))\n\
                             (handle (do (if b (perform 'Ask 1) (perform 'Ask 2))\n\
                                         (perform 'Ask 3))\n\
                               (&shallow)\n\
                               ('Ask (v) (resume v))))\n";
    expect_category(shallow_if_leak, "open-effect-call");
}

#[test]
fn stage2_handler_clause_and_result_clause_cannot_leak_undeclared_effects() {
    // Performing an op inside a handler clause runs outside the handler's own coverage.
    let clause_leak = "(module app/clause-leak (edition 1) (typecheck :strict) (export [f]))\n\
                       (declare #'f (Fn () Integer :effects ()))\n\
                       (defun f ()\n\
                         (declare (effects ()))\n\
                         (handle (perform 'Ask 1)\n\
                           ('Ask (v) (do (perform 'Ask v) (resume v)))))\n";
    expect_category(clause_leak, "open-effect-call");

    // Performing an op inside &result runs outside the handler's own coverage.
    let result_leak = "(module app/result-leak (edition 1) (typecheck :strict) (export [f]))\n\
                       (declare #'f (Fn () Integer :effects ()))\n\
                       (defun f ()\n\
                         (declare (effects ()))\n\
                         (handle (perform 'Ask 1)\n\
                           ('Ask (v) (resume v))\n\
                           (&result (x) (do (perform 'Ask x) x))))\n";
    expect_category(result_leak, "open-effect-call");
}

#[test]
fn stage2_occurrence_typing_narrows_in_if_and_invalidates_on_set() {
    // Unnarrowed (Or Integer String) passed to (Fn (Integer) Integer) fails statically.
    let unnarrowed = "(module app/occ-fail (edition 1) (typecheck :strict) (export [take-int use-v]))\n\
                      (declare #'take-int (Fn (Integer) Integer))\n\
                      (defun take-int (n) (+ n 1))\n\
                      (declare #'use-v (Fn ((Or Integer String)) Integer))\n\
                      (defun use-v (x)\n\
                        (declare (type (Or Integer String) x))\n\
                        (take-int x))\n";
    expect_category(unnarrowed, "type-mismatch");

    // Narrowed via (integer? x) succeeds in the then-branch.
    let narrowed_ok = "(module app/occ-ok (edition 1) (typecheck :strict) (export [take-int use-v]))\n\
                       (declare #'take-int (Fn (Integer) Integer))\n\
                       (defun take-int (n) (+ n 1))\n\
                       (declare #'use-v (Fn ((Or Integer String)) Integer))\n\
                       (defun use-v (x)\n\
                         (declare (type (Or Integer String) x))\n\
                         (if (integer? x) (take-int x) 0))\n\
                       (def main [(use-v 41) (use-v \"nope\")])\n";
    assert_eq!(
        run(narrowed_ok).expect("narrowed branch compiles and runs"),
        Value::Vector(std::sync::Arc::new(im::vector![
            Value::Integer(42),
            Value::Integer(0)
        ]))
    );

    // Narrowed via (type? x 'Integer) also succeeds.
    let narrowed_type_q = "(module app/occ-typeq (edition 1) (typecheck :strict) (export [take-int use-v]))\n\
                           (declare #'take-int (Fn (Integer) Integer))\n\
                           (defun take-int (n) (+ n 1))\n\
                           (declare #'use-v (Fn ((Or Integer String)) Integer))\n\
                           (defun use-v (x)\n\
                             (declare (type (Or Integer String) x))\n\
                             (if (type? x 'Integer) (take-int x) 0))\n\
                           (def main (use-v 9))\n";
    assert_eq!(
        run(narrowed_type_q).expect("type? narrowing"),
        Value::Integer(10)
    );

    // set! inside the narrowed branch invalidates the narrowing on x.
    let invalidated = "(module app/occ-set (edition 1) (typecheck :strict) (export [take-int use-v]))\n\
                       (declare #'take-int (Fn (Integer) Integer))\n\
                       (defun take-int (n) (+ n 1))\n\
                       (declare #'use-v (Fn ((Or Integer String)) Integer))\n\
                       (defun use-v (x)\n\
                         (declare (type (Or Integer String) x))\n\
                         (if (integer? x)\n\
                           (do (set! x \"mutated\") (take-int x))\n\
                           0))\n";
    expect_category(invalidated, "type-mismatch");
}

#[test]
fn stage2_static_call_type_mismatch_strict_vs_warn_vs_off() {
    // :strict rejects literal String passed to (Fn (Integer) Integer) with ZIO-E110.
    let strict_src = "(module app/tm-strict (edition 1) (typecheck :strict) (export [f]))\n\
                      (declare #'f (Fn (Integer) Integer))\n\
                      (defun f (x) x)\n\
                      (def main (f \"bad\"))\n";
    let err = run(strict_src).expect_err("strict must reject static type mismatch");
    match &err {
        EvalError::CompilerDiagnostic { category, .. } => {
            assert_eq!(category.as_str(), "type-mismatch");
            assert_eq!(category.code(), "ZIO-E110");
        }
        other => panic!("expected TypeMismatch diagnostic, got {other:?}"),
    }

    // :warn emits a warning without blocking compilation (runtime check still runs if invoked).
    let warn_src = "(module app/tm-warn (edition 1) (typecheck :warn) (safety :trust) (export [f]))\n\
                    (declare #'f (Fn (Integer) Integer))\n\
                    (defun f (x) 99)\n\
                    (def main (f \"bad\"))\n";
    let host = CapturingIoHost::new();
    let ctx = context_with_output(host.clone());
    ctx.set_capture_warnings_only(true);
    let val = bytecode::run_source(&ctx, "tm_warn.zio", warn_src)
        .expect("warn mode should not block compile");
    assert_eq!(val, Value::Integer(99));
    let warnings = ctx.take_compile_warnings();
    assert!(
        warnings.iter().any(|w| w.contains("type-mismatch")),
        "warn mode should record type-mismatch warning, got: {warnings:?}"
    );
    assert!(host.text().is_empty(), "warnings must stay off stdout");
}

#[test]
fn stage2_complement_narrowing_in_if_else_and_cond_clauses() {
    // (Or Integer String) narrowed in both if-then and if-else.
    let if_else_ok = "(module app/comp-if (edition 1) (typecheck :strict) (export [take-int take-str dispatch]))\n\
                      (declare #'take-int (Fn (Integer) Integer))\n\
                      (defun take-int (n) (+ n 1))\n\
                      (declare #'take-str (Fn (String) Integer))\n\
                      (defun take-str (s) (count s))\n\
                      (declare #'dispatch (Fn ((Or Integer String)) Integer))\n\
                      (defun dispatch (x)\n\
                        (declare (type (Or Integer String) x))\n\
                        (if (integer? x) (take-int x) (take-str x)))\n\
                      (def main [(dispatch 10) (dispatch \"abcd\")])\n";
    assert_eq!(
        run(if_else_ok).expect("if-else complement narrowing"),
        Value::Vector(std::sync::Arc::new(im::vector![
            Value::Integer(11),
            Value::Integer(4)
        ]))
    );

    // (? Integer) + (if (nil? x) 0 (take-int x)) narrows else-branch to Integer.
    let opt_ok = "(module app/comp-opt (edition 1) (typecheck :strict) (export [take-int unwrap]))\n\
                  (declare #'take-int (Fn (Integer) Integer))\n\
                  (defun take-int (n) (+ n 5))\n\
                  (declare #'unwrap (Fn ((? Integer)) Integer))\n\
                  (defun unwrap (x)\n\
                    (declare (type (? Integer) x))\n\
                    (if (nil? x) 0 (take-int x)))\n\
                  (def main [(unwrap nil) (unwrap 7)])\n";
    assert_eq!(
        run(opt_ok).expect("optional complement narrowing"),
        Value::Vector(std::sync::Arc::new(im::vector![
            Value::Integer(0),
            Value::Integer(12)
        ]))
    );

    // cond sequentially narrows across 3-way union (Or Integer String Boolean).
    let cond_ok = "(module app/comp-cond (edition 1) (typecheck :strict) (export [take-int take-str take-bool f]))\n\
                   (declare #'take-int (Fn (Integer) Integer))\n\
                   (defun take-int (n) n)\n\
                   (declare #'take-str (Fn (String) Integer))\n\
                   (defun take-str (s) (count s))\n\
                   (declare #'take-bool (Fn (Boolean) Integer))\n\
                   (defun take-bool (b) (if b 1 0))\n\
                   (declare #'f (Fn ((Or Integer String Boolean)) Integer))\n\
                   (defun f (x)\n\
                     (declare (type (Or Integer String Boolean) x))\n\
                     (cond\n\
                       ((integer? x) (take-int x))\n\
                       ((string? x) (take-str x))\n\
                       (else (take-bool x))))\n\
                   (def main [(f 9) (f \"hi\") (f true)])\n";
    assert_eq!(
        run(cond_ok).expect("cond 3-way complement narrowing"),
        Value::Vector(std::sync::Arc::new(im::vector![
            Value::Integer(9),
            Value::Integer(2),
            Value::Integer(1),
        ]))
    );

    // Negative: (Or Integer String Boolean) minus Integer is still (Or String Boolean),
    // so passing x to take-str in else MUST still fail with type-mismatch.
    let partial_fail = "(module app/comp-fail (edition 1) (typecheck :strict) (export [take-int take-str f]))\n\
                        (declare #'take-int (Fn (Integer) Integer))\n\
                        (defun take-int (n) n)\n\
                        (declare #'take-str (Fn (String) Integer))\n\
                        (defun take-str (s) (count s))\n\
                        (declare #'f (Fn ((Or Integer String Boolean)) Integer))\n\
                        (defun f (x)\n\
                          (declare (type (Or Integer String Boolean) x))\n\
                          (if (integer? x) (take-int x) (take-str x)))\n";
    expect_category(partial_fail, "type-mismatch");
}

#[test]
fn stage2_static_return_type_checking_catches_literal_var_and_callee_mismatches() {
    // Literal return mismatch.
    let lit_fail = "(module app/ret-lit (edition 1) (typecheck :strict) (export [f]))\n\
                    (declare #'f (Fn () Integer))\n\
                    (defun f () \"not-an-int\")\n";
    expect_category(lit_fail, "type-mismatch");

    // Callee return type mismatch propagated statically.
    let callee_fail = "(module app/ret-callee (edition 1) (typecheck :strict) (export [mk-str f]))\n\
                       (declare #'mk-str (Fn () String))\n\
                       (defun mk-str () \"hi\")\n\
                       (declare #'f (Fn () Integer))\n\
                       (defun f () (mk-str))\n";
    expect_category(callee_fail, "type-mismatch");

    // Subtype widening (Integer -> Number) passes cleanly.
    let widen_ok = "(module app/ret-ok (edition 1) (typecheck :strict) (export [f]))\n\
                    (declare #'f (Fn () Number))\n\
                    (defun f () 42)\n\
                    (def main (f))\n";
    assert_eq!(
        run(widen_ok).expect("Integer compatible with Number return"),
        Value::Integer(42)
    );
}

#[test]
fn stage2_once_clause_static_linearity_check() {
    // Positive: mutually exclusive branches may each call resume once.
    let branch_ok = "(module app/once-ok (edition 1) (typecheck :strict) (export [f]))\n\
                     (declare #'f (Fn (Integer) Integer :effects ()))\n\
                     (defun f (x)\n\
                       (declare (effects ()))\n\
                       (handle (perform 'Ask x)\n\
                         (&once 'Ask (v) (if (> v 0) (resume v) (resume 0)))))\n\
                     (def main [(f 5) (f -2)])\n";
    assert_eq!(
        run(branch_ok).expect("&once with single resume per branch passes"),
        Value::Vector(std::sync::Arc::new(im::vector![
            Value::Integer(5),
            Value::Integer(0)
        ]))
    );

    // Positive: aborting (0 calls to resume) is affine/one-shot valid.
    let abort_ok = "(module app/once-abort (edition 1) (typecheck :strict) (export [f]))\n\
                    (declare #'f (Fn () Integer :effects ()))\n\
                    (defun f ()\n\
                      (declare (effects ()))\n\
                      (handle (perform 'Ask 1)\n\
                        (&once 'Ask (v) 99)))\n\
                    (def main (f))\n";
    assert_eq!(
        run(abort_ok).expect("&once abort passes"),
        Value::Integer(99)
    );

    // Negative: two resume calls in the same expression fail statically with type-mismatch.
    let double_resume = "(module app/once-double (edition 1) (typecheck :strict) (export [f]))\n\
                         (declare #'f (Fn () Integer :effects ()))\n\
                         (defun f ()\n\
                           (declare (effects ()))\n\
                           (handle (perform 'Ask 1)\n\
                             (&once 'Ask (v) (+ (resume v) (resume v)))))\n";
    expect_category(double_resume, "type-mismatch");

    // Negative: resume inside a loop may fire >1 time and fails statically.
    let loop_resume = "(module app/once-loop (edition 1) (typecheck :strict) (export [f]))\n\
                       (declare #'f (Fn () Integer :effects ()))\n\
                       (defun f ()\n\
                         (declare (effects ()))\n\
                         (handle (perform 'Ask 1)\n\
                           (&once 'Ask (v)\n\
                             (loop ((i 0)) (if (< i 2) (do (resume v) (recur (+ i 1))) 0)))))\n";
    expect_category(loop_resume, "type-mismatch");

    // Negative: two resume calls in one branch of if fail statically.
    let branch_double = "(module app/once-br-double (edition 1) (typecheck :strict) (export [f]))\n\
                         (declare #'f (Fn (Boolean) Integer :effects ()))\n\
                         (defun f (b)\n\
                           (declare (effects ()))\n\
                           (handle (perform 'Ask 1)\n\
                             (&once 'Ask (v) (if b (do (resume v) (resume v)) 0))))\n";
    expect_category(branch_double, "type-mismatch");
}

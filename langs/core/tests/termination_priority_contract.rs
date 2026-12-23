//! Termination-priority contract (ADR-064).
//!
//! The fuel/time budget is the host's hard resource contract: when it
//! is exhausted, TERMINATION WINS. Cleanups (unwind-protect handlers,
//! dynamic-wind afters) still run on the unwind path but consume only
//! the REMAINING budget — never a fresh grant — so a host can state a
//! worst-case termination latency. Consequences pinned here:
//!
//! 1. Budget exhausted at/inside a cleanup: the cleanup fails with the
//!    budget error, the failure folds ONE layer into WithCleanupError
//!    (cause stays the ORIGINAL error, cleanup is the budget failure —
//!    nested cleanup-of-cleanup failures fold into the same field),
//!    and the folded double report reaches the host (the fuel ceiling
//!    is not re-checked at the envelope, so nothing replaces it).
//! 2. A wall-clock deadline armed mid-run: the envelope ladder turns
//!    the run into the typed `TimedOut` — the termination signal
//!    reaches the host directly, superseding any cleanup-error fold.
//! 3. Without cleanups, termination forms are unchanged: the budget
//!    error reaches the host bare, no WithCleanupError wrapper.

use std::sync::Arc;
use zio_core::{CapabilitySet, Session, SessionDefaults};

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::bytecode;
use zio_core::error::EvalError;
use zio_core::io::BufferIoHost;
use zio_core::value::Value;

fn eval_with(defaults: SessionDefaults, source: &str) -> Result<String, String> {
    let session = Session::new(CapabilitySet::empty(), defaults);
    let r = session.eval("termination", source);
    if let Some(error) = r.error {
        return Err(format!("{error}"));
    }
    Ok(r.value
        .map(|v| v.to_string())
        .unwrap_or_else(|| "nil".to_string()))
}

fn fuel(cap: u64) -> SessionDefaults {
    SessionDefaults {
        fuel: Some(cap),
        ..SessionDefaults::default()
    }
}

// ── budget-boundary measurement: compile and run are metered SEPARATELY ──

/// The VM dispatch meter charges in blocks of `FUEL_BLOCK` instructions
/// (`langs/core/src/vm/engine.rs`: `pub const FUEL_BLOCK: u64 = 16`); a
/// refused run lands on a whole block PAST the ceiling. The exact first
/// INSTRUCTION of a cleanup is therefore not observable — the observable
/// boundary is the cleanup's first fuel BLOCK.
const FUEL_BLOCK: u64 = 16;

/// Compile `source` on an UNARMED context, then execute the compiled
/// module on a FRESH context armed with `fuel`. The meter then holds the
/// RUN's charges alone: the meta-face compile is not charged against a
/// budget meant for the program's unwind path. This is the repo's existing
/// budget-boundary method (`vm::tests::fuel_refusal_lands_on_a_block_boundary`,
/// `reduction_preempt_contract::metered_execute`).
///
/// Returns the run's outcome, its meter reading, and captured output. A
/// cleanup marker in `output` is the observable separating "the cleanup's
/// first charge was refused" from "the budget died inside the cleanup".
fn run_budgeted(source: &str, fuel: u64) -> (Result<Value, EvalError>, u64, String) {
    let compile_ctx = bootstrap::language_context(ModuleRoots::empty()).expect("bootstrap");
    let module = bytecode::compile_source(&compile_ctx, "termination", source).expect("compile");
    let io = Arc::new(BufferIoHost::new());
    let ctx =
        bootstrap::language_context_with_io(ModuleRoots::empty(), io.clone()).expect("bootstrap");
    ctx.set_step_ceiling(fuel);
    let outcome = bytecode::execute_module(&ctx, &module);
    let spent = ctx.steps_spent();
    let output = io.get_output();
    (outcome, spent, output)
}

/// The typed ADR-064 double report: ONE `WithCleanupError` layer whose
/// cause is the ORIGINAL condition and whose cleanup leaf is the budget
/// failure. The layer is destructured, not string-matched — the
/// `Display` form of `WithCleanupError` renders as
/// `{cause}; during cleanup: {cleanup}` and never mentions the variant
/// name, so a Display check cannot see a nested layer.
///
/// Returns the cause's condition name and the cleanup's message.
fn assert_one_budget_fold(error: EvalError, label: &str) -> (String, String) {
    let (cause, cleanup) = match error {
        EvalError::WithCleanupError { cause, cleanup, .. } => (*cause, *cleanup),
        other => panic!("{label}: expected one WithCleanupError layer, got {other:?}"),
    };
    // No nesting: the cause is the ORIGINAL condition, not another fold.
    let condition = match cause {
        EvalError::Condition { condition, .. } => *condition,
        other => panic!("{label}: cause must be the original condition, got {other:?}"),
    };
    let condition = match condition {
        Value::Condition(condition) => condition,
        other => panic!("{label}: cause must carry a condition value, got {other:?}"),
    };
    let cause_name = condition.name().to_string();
    let cause_payload: Vec<String> = condition
        .payload()
        .iter()
        .map(|value| format!("{value}"))
        .collect();
    assert!(
        cause_payload
            .iter()
            .any(|item| item.contains("original-failure")),
        "{label}: cause must stay the original error: {cause_name} {cause_payload:?}"
    );
    // The cleanup leaf is the budget failure — the VM's own step-ceiling
    // refusal, not a program error.
    let message = match cleanup {
        EvalError::Custom(message, _) => message,
        other => panic!("{label}: cleanup must be the budget error, got {other:?}"),
    };
    assert!(
        message.contains("step ceiling reached"),
        "{label}: cleanup must report the VM's step-ceiling refusal: {message}"
    );
    (cause_name, message)
}

const SPIN_DEF: &str = "(defun spin (n) (if (= n 0) :done (spin (- n 1)))) ";

// ── 1. budget exhausted at/inside the cleanup folds one layer ──────

#[test]
fn budget_exhausted_in_cleanup_folds_under_the_original_error() {
    // The body fails with the original condition; the cleanup ENTERS
    // (observable marker) and then spins past the remaining fuel. The
    // host sees the double report: original cause first, budget failure
    // as the cleanup — never a nested WithCleanupError inside another.
    //
    // Meter the RUN only: a `Session::eval` ceiling also charges the
    // meta-face compile (~103k steps for this source today), which would
    // refuse DURING COMPILATION, before the unwind — the old 100k fixture
    // went red for that reason, not because ADR-064's fold broke.
    let source = format!(
        "{SPIN_DEF}(unwind-protect (error 'boom \"original-failure\") \
         (do (println \"cleanup-entered\") (spin 5000)))"
    );
    let (outcome, spent, output) = run_budgeted(&source, 2_000);
    let error = outcome.expect_err("budget must stop the cleanup spin");
    let (cause_name, cleanup_message) = assert_one_budget_fold(error, "unwind-protect cleanup");
    assert_eq!(
        cause_name, "boom",
        "the cause must be the original condition"
    );
    assert!(
        cleanup_message.contains("step ceiling reached"),
        "the cleanup must be the VM's budget refusal: {cleanup_message}"
    );
    // The marker separates this boundary from a refusal at the cleanup's
    // first charge: here the cleanup got past its first block.
    assert!(
        output.contains("cleanup-entered"),
        "the cleanup must have started before the budget ran out: {output}"
    );
    assert!(
        spent <= 2_000 + FUEL_BLOCK,
        "refusal must land within one block of the ceiling: {spent}"
    );
}

#[test]
fn budget_refuses_the_cleanups_first_fuel_block_folds_the_same_way() {
    // The ceiling lands at the body/cleanup boundary: the cleanup's FIRST
    // fuel BLOCK charge is refused. Block charging (FUEL_BLOCK = 16) makes
    // the exact first INSTRUCTION unobservable — the observable boundary
    // is the first block, so the cleanup runs ~16 dispatches and no more.
    // A marker placed AFTER those dispatches is the witness: absent here,
    // present when the budget dies inside the cleanup (pinned above).
    //
    // Same observable contract as the mid-cleanup case: one fold, original
    // cause first, budget failure as cleanup, no nesting. Renamed from
    // "...exactly_before_the_cleanup_starts..." because with block fuel
    // the first instruction is not a measurable boundary.
    let source = format!(
        "{SPIN_DEF}(unwind-protect (error 'boom \"original-failure\") \
         (do (spin 1000) (println \"cleanup-entered\") (spin 5000)))"
    );
    let (outcome, spent, output) = run_budgeted(&source, 1);
    let error = outcome.expect_err("the cleanup's first fuel block must be refused");
    let (cause_name, cleanup_message) = assert_one_budget_fold(error, "unwind-protect cleanup");
    assert_eq!(
        cause_name, "boom",
        "the cause must be the original condition"
    );
    assert!(
        cleanup_message.contains("step ceiling reached"),
        "the cleanup must be the VM's budget refusal: {cleanup_message}"
    );
    assert!(
        !output.contains("cleanup-entered"),
        "the cleanup got only its first fuel block, never the marker: {output}"
    );
    assert!(
        spent <= 1 + FUEL_BLOCK,
        "refusal must land on the first block: {spent}"
    );
}

#[test]
fn dynamic_wind_after_consumes_only_the_remaining_budget() {
    // Same rule for dynamic-wind afters, on the contract-aligned escape
    // shape (restart-case × with-handlers — the shape
    // dynamic_wind_contract::error_escape_runs_exit_hooks_innermost_first
    // pins): the unwind runs the after thunk on the REMAINING fuel with
    // no re-grant, and the budget error is what terminates the run.
    // (The uncaught-escape shape skips extent hooks entirely — a
    // pre-existing engine gap registered separately, not part of this
    // ruling's surface.)
    //
    // The body is `(fn () (error ...))` so the extent actually OPENS:
    // with the condition as the body's VALUE the extent never opens and
    // the after thunk never runs — the old fixture was green for the
    // wrong reason (it measured the compile, not the after).
    //
    // Meter the RUN only, like the two cases above: the meta-face compile
    // of this shape costs more than the old 100k fixture, so a
    // `Session::eval` ceiling refused during COMPILATION.
    let source = format!(
        "{SPIN_DEF}(def r (restart-case \
         (with-handlers ((boom (fn (c) (invoke-restart 'rec 42)))) \
           (dynamic-wind (fn () nil) \
             (fn () (error 'boom \"original-failure\")) \
             (fn () (do (println \"after-entered\") (spin 100000))))) \
         (rec (v) [v :recovered])))"
    );
    let (outcome, spent, output) = run_budgeted(&source, 10_000);
    let error = outcome.expect_err("budget must stop the after thunk");
    let (cause_name, cleanup_message) = assert_one_budget_fold(error, "dynamic-wind after");
    assert_eq!(
        cause_name, "boom",
        "the cause must be the original condition"
    );
    assert!(
        cleanup_message.contains("step ceiling reached"),
        "the cleanup must be the VM's budget refusal: {cleanup_message}"
    );
    // The after thunk really ran: the marker separates this from a
    // refusal that never reached the cleanup.
    assert!(
        output.contains("after-entered"),
        "the after thunk must have started before the budget ran out: {output}"
    );
    assert!(
        spent <= 10_000 + FUEL_BLOCK,
        "refusal must land within one block of the ceiling: {spent}"
    );
}

// ── 2. the typed termination signal reaches the host directly ──────

#[test]
fn deadline_during_cleanup_supersedes_the_fold_with_timed_out() {
    // Give compilation time to finish, then force a real unwind. A short
    // spin can finish before the deadline on optimized builds. Keep a
    // finite upper bound so a broken deadline still fails the test.
    let session = Session::new(
        CapabilitySet::empty(),
        SessionDefaults {
            max_duration: Some(std::time::Duration::from_millis(500)),
            ..SessionDefaults::default()
        },
    );
    let result = session.eval(
        "termination-cleanup",
        &format!(
            "{SPIN_DEF}(unwind-protect (error 'boom \"original-failure\") \
             (do (println \"cleanup-entered\") (spin 100000000)))"
        ),
    );
    assert_eq!(result.output, ["cleanup-entered"]);
    assert!(
        matches!(result.error, Some(EvalError::TimedOut { .. })),
        "deadline must supersede the cleanup fold: {:?}",
        result.error
    );
}

#[test]
fn cancel_flag_beats_everything_at_the_envelope() {
    // The envelope ladder checks the cancel flag first; a run cancelled
    // mid-cleanup reports Cancelled with the fuel it spent.
    let session = Session::new(CapabilitySet::empty(), SessionDefaults::default());
    session.cancel();
    let r = session.eval(
        "termination-cancel",
        &format!("{SPIN_DEF}(unwind-protect (spin 10) (spin 10))"),
    );
    let error = r
        .error
        .map(|e| format!("{e}"))
        .expect("a pre-set cancel must stop the run");
    assert!(
        error.contains("cancel") || error.contains("cancelled"),
        "cancel must surface as typed Cancelled: {error}"
    );
}

// ── 3. without cleanups the termination forms are unchanged ────────

#[test]
fn fuel_ceiling_without_cleanups_reaches_the_host_bare() {
    let error = eval_with(fuel(300), &format!("{SPIN_DEF}(spin 100000)"))
        .expect_err("fuel ceiling must stop the run");
    assert!(
        error.contains("step limit") || error.contains("execution stopped"),
        "bare budget stop stays a bare budget error: {error}"
    );
    assert!(
        !error.contains("original"),
        "no cleanup means no fold: {error}"
    );
}

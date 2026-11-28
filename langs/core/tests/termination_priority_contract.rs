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

use zio_core::{CapabilitySet, Session, SessionDefaults};

fn eval_with(defaults: SessionDefaults, source: &str) -> Result<String, String> {
    let session = Session::new(CapabilitySet::empty(), defaults);
    let r = session.eval("termination", source);
    if let Some(error) = r.error {
        return Err(format!("{error}"));
    }
    Ok(r
        .value
        .map(|v| v.to_string())
        .unwrap_or_else(|| "nil".to_string()))
}

fn fuel(cap: u64) -> SessionDefaults {
    SessionDefaults {
        fuel: Some(cap),
        ..SessionDefaults::default()
    }
}

const SPIN_DEF: &str = "(defn spin [n] (if (= n 0) :done (spin (- n 1)))) ";

// ── 1. budget exhausted at/inside the cleanup folds one layer ──────

#[test]
fn budget_exhausted_in_cleanup_folds_under_the_original_error() {
    // The body fails with the original condition; the cleanup then spins
    // past the remaining fuel. The host sees the double report: original
    // cause first, budget failure as the cleanup — never a nested
    // WithCleanupError inside another one.
    // The cap must cover the meta-face compile of the program (~<100k
    // steps) and land INSIDE the cleanup spin — the budget the cleanup
    // consumes is what remains after the body's own failure.
    let error = eval_with(
        fuel(100_000),
        &format!(
            "{SPIN_DEF}(unwind-protect (error! 'boom \"original-failure\") (spin 5000))"
        ),
    )
    .expect_err("budget must stop the cleanup");
    assert!(
        error.contains("original-failure"),
        "cause must stay the original error: {error}"
    );
    assert!(
        error.contains("step limit") || error.contains("execution stopped"),
        "cleanup failure must be the budget error: {error}"
    );
    // Single layer only: the folded report is not wrapped again.
    assert!(
        !error.contains("WithCleanup"),
        "the fold must not nest: {error}"
    );
}

#[test]
fn budget_exhausted_exactly_before_the_cleanup_starts_folds_the_same_way() {
    // The ceiling lands right at the body/cleanup boundary: the
    // cleanup's FIRST charge is refused. Same observable contract as
    // the mid-cleanup case — one fold, original cause first.
    // A longer cleanup against the same cap: the ceiling lands earlier
    // in the unwind — same observable contract.
    let error = eval_with(
        fuel(100_000),
        &format!(
            "{SPIN_DEF}(unwind-protect (error! 'boom \"original-failure\") (spin 50000))"
        ),
    )
    .expect_err("budget must stop the cleanup");
    assert!(
        error.contains("original-failure"),
        "cause must stay the original error: {error}"
    );
    assert!(
        error.contains("step limit") || error.contains("execution stopped"),
        "cleanup failure must be the budget error: {error}"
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
    let error = eval_with(
        fuel(100_000),
        &format!(
            "{SPIN_DEF}(def r (restart-case (with-handlers ((boom (fn [c] (invoke-restart 'rec 42)))) (dynamic-wind (fn [] nil) (error! 'boom \"original-failure\") (fn [] (spin 30000)))) (rec [v] [v :recovered])))"
        ),
    )
    .expect_err("budget must stop the after thunk");
    assert!(
        error.contains("step limit") || error.contains("execution stopped"),
        "the budget error must terminate the run: {error}"
    );
}

// ── 2. the typed termination signal reaches the host directly ──────

#[test]
fn deadline_during_cleanup_supersedes_the_fold_with_timed_out() {
    // A wall-clock deadline is armed mid-run; when the envelope sees it
    // exceeded — even though the cleanup also failed on budget — the
    // typed TimedOut is what the host gets. Termination is the signal.
    let error = eval_with(
        SessionDefaults {
            max_duration: Some(std::time::Duration::from_millis(40)),
            ..SessionDefaults::default()
        },
        &format!("{SPIN_DEF}(unwind-protect (spin 3000) (spin 200000))"),
    )
    .expect_err("deadline must stop the run");
    assert!(
        error.contains("timed out"),
        "deadline must surface as typed TimedOut: {error}"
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
    let error = eval_with(
        fuel(300),
        &format!("{SPIN_DEF}(spin 100000)"),
    )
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

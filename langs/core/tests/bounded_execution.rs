//! Bounded execution: recursion depth is a budgeted resource.
//!
//! Before this contract, a self-recursive program overflowed the native
//! stack and aborted the host process — with `--step-limit` and a
//! deadline armed, the abort still won. The contract here: runaway
//! recursion is refused with a structured error the host can act on,
//! deep-but-legitimate recursion completes on grown stack segments, and
//! tail loops never consume depth at all.

use std::time::Duration;

use zio_core::bootstrap::language_context;
use zio_core::error::EvalError;
use zio_core::harness::{Budgets, CapabilitySet, Session, SessionDefaults};
use zio_core::reader;
use zio_core::value::Value;

fn session_with(budgets: Budgets) -> Session {
    Session::new(
        CapabilitySet::empty(),
        SessionDefaults::with_budgets(budgets),
    )
}

const DEEP: &str = "(defn deep [n] (if (zero? n) 0 (+ 1 (deep (- n 1))))) (deep 500)";

#[test]
fn runaway_recursion_is_a_structured_error_not_an_abort() {
    let s = session_with(Budgets {
        depth: Some(100),
        ..Default::default()
    });
    let result = s.eval("deep", DEEP);
    let error = result.error.expect("over-ceiling recursion must error");
    let message = error.to_string();
    assert!(
        message.contains("depth ceiling"),
        "expected a depth-budget error, got: {message}"
    );
    // A budget fact, not a program defect: the session must survive so
    // the caller can retry with a bigger ceiling.
    assert!(!s.is_poisoned(), "depth exhaustion must not poison");
    let ok = s.eval("after", "(+ 1 2)");
    assert_eq!(ok.value, Some(Value::Integer(3)));
}

#[test]
fn default_run_depth_is_armed_without_an_explicit_budget() {
    // No `depth` named: the harness default (100_000) is the ceiling.
    let s = session_with(Budgets::default());
    let result = s.eval("wild", "(defn spin [n] (+ 1 (spin n))) (spin 0)");
    let error = result.error.expect("unbounded recursion must be refused");
    assert!(
        error.to_string().contains("depth ceiling"),
        "default ceiling must be armed, got: {error}"
    );
}

#[test]
fn deep_legitimate_recursion_completes_on_grown_segments() {
    // 5_000 interpreted frames exceed the 64 KiB red zone, so the
    // segment grower must have engaged; the ceiling (default 100_000
    // call frames) stays far above.
    let s = session_with(Budgets::default());
    let result = s.eval(
        "deep-5k",
        "(defn deep [n] (if (zero? n) 0 (+ 1 (deep (- n 1))))) (deep 5000)",
    );
    assert!(
        result.error.is_none(),
        "legitimate depth must complete: {:?}",
        result.error
    );
    assert_eq!(result.value, Some(Value::Integer(5000)));
}

#[test]
fn tail_loop_consumes_no_depth() {
    // 200k iterations through the trampoline with a ceiling of 10: the
    // guard must count nesting, not crossings.
    let s = session_with(Budgets {
        depth: Some(10),
        ..Default::default()
    });
    let result = s.eval("loop", "(loop [i 0] (if (< i 200000) (recur (+ i 1)) i))");
    assert!(
        result.error.is_none(),
        "tail loop must not consume depth: {:?}",
        result.error
    );
    assert_eq!(result.value, Some(Value::Integer(200000)));
}

#[test]
fn explicit_zero_depth_lifts_the_ceiling_only_on_purpose() {
    // `None` = harness default; `Some(0)` = the caller explicitly
    // unbounded. The distinction is the host's trust decision, so the
    // Some(0) run below must NOT report a depth error (it reports the
    // fuel error instead, which this budget also arms).
    let s = session_with(Budgets {
        fuel: Some(500),
        depth: Some(0),
        ..Default::default()
    });
    let result = s.eval("wild", "(defn spin [n] (+ 1 (spin n))) (spin 0)");
    let error = result.error.expect("fuel must stop the spin");
    assert!(
        !error.to_string().contains("depth ceiling"),
        "Some(0) must lift the depth ceiling, got: {error}"
    );
}

#[test]
fn reader_refuses_pathological_nesting() {
    let deep = format!("{}0{}", "(".repeat(5_000), ")".repeat(5_000));
    let error = reader::read(&deep).expect_err("pathological nesting must be refused");
    assert!(
        error.to_string().contains("nesting deeper than"),
        "expected a nesting error, got: {error}"
    );
    // Ordinary nesting still reads.
    let ok = reader::read("(+ 1 (+ 2 (+ 3 4)))").expect("ordinary nesting must read");
    assert!(matches!(ok, zio_core::sexp::Sexp::List(_, _)));
}

#[test]
fn debug_of_cyclic_scope_does_not_recurse_unbounded() {
    // `(defn f [x] (f x))` makes f's closure env contain f itself: the
    // derived Debug once followed Function → Env → Function until the
    // stack died, so a panic message on a cyclic scope aborted the host.
    let ctx =
        language_context(zio_core::bootstrap::ModuleRoots::empty()).expect("language context");
    zio_core::bootstrap::bootstrap_source(&ctx, "cyclic.zio", "(defn f [x] (f x))")
        .expect("definition evaluates");
    let rendered = format!("{:?}", ctx.env);
    assert!(
        rendered.contains("Env"),
        "env debug must render, got: {rendered}"
    );
}

#[test]
fn depth_budget_survives_alongside_fuel_and_deadline() {
    // All three budgets armed at once: the depth error wins for a
    // shallow-but-wide runaway, and the session keeps serving.
    let s = session_with(Budgets {
        fuel: Some(1_000_000),
        max_duration: Some(Duration::from_secs(30)),
        max_output_bytes: None,
        depth: Some(50),
        ..Default::default()
    });
    let result = s.eval("deep", DEEP);
    assert!(
        result
            .error
            .as_ref()
            .is_some_and(|e| e.to_string().contains("depth ceiling")),
        "depth must fire with all budgets armed: {:?}",
        result.error
    );
    let ok = s.eval("after", "(* 6 7)");
    assert_eq!(ok.value, Some(Value::Integer(42)));
}

#[test]
fn depth_error_carries_source_location() {
    let s = session_with(Budgets {
        depth: Some(100),
        ..Default::default()
    });
    let result = s.eval("deep.zio", DEEP);
    let error = result.error.expect("must error");
    assert!(
        error.to_string().contains("line"),
        "structured depth error should carry a location, got: {error}"
    );
    let _ = EvalError::custom("shape reference");
}

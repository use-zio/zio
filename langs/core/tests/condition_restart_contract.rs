//! ZIO-006 Slice 1: condition / restart / cleanup contract on the AST
//! executor (docs/plan/history/specs/2026-10-16-zio-condition-restart-contract.md,
//! §13 verification matrix rows 1–6, 8, 11).
//!
//! Each check is a consumer-visible outcome: a final value, an error
//! report, or a cleanup trace. Sources use only `error!` signalling plus
//! arithmetic — no host natives beyond the trace sink below.

use std::sync::{Arc, Mutex};

use zio_core::bootstrap::{ModuleRoots, eval_source, language_context};
use zio_core::error::EvalError;
use zio_core::value::{NativeFn, Value};

/// Evaluate `src` with a `log-cleanup!` native that records its string
/// arg into the returned trace list.
fn run(src: &str) -> (Result<Value, EvalError>, Vec<String>) {
    let ctx = language_context(ModuleRoots::empty()).expect("bootstrap");
    let trace: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let t = Arc::clone(&trace);
    ctx.env.set_fn(
        "log-cleanup!".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("log-cleanup!", move |args, _| {
            let msg = match args.first() {
                Some(Value::String(s)) => s.clone(),
                Some(other) => other.to_string(),
                None => String::new(),
            };
            t.lock().unwrap().push(msg);
            Ok(Value::Nil)
        }))),
    );
    let result = eval_source(&ctx, "probe", src);
    let trace = trace.lock().unwrap().clone();
    (result, trace)
}

// ── row 1: §6 example — handler recovers via restart ───────────────

#[test]
fn row1_handler_invokes_fallback_restart_and_continues() {
    let src = r#"
(defun read-failure-source () (error! 'read-failure "input source unavailable"))
(with-handlers ((read-failure (fn (c) (invoke-restart 'use-fallback c))))
  (unwind-protect
    (+ 1 (restart-case (read-failure-source)
           (use-fallback (c) 10)))
    (log-cleanup! "reads done")))"#;
    let (result, trace) = run(src);
    let value = result.unwrap_or_else(|e| panic!("row 1 must not error: {e}"));
    assert_eq!(value.to_string(), "11", "continued with the fallback value");
    assert_eq!(trace, vec!["reads done"], "cleanup ran exactly once");
}

// ── row 2: handler removed — uncaught + cleanup still ran ──────────

#[test]
fn row2_unhandled_condition_reports_uncaught_and_cleans_up() {
    let src = r#"
(defun read-failure-source () (error! 'read-failure "input source unavailable"))
(unwind-protect
  (restart-case (read-failure-source)
    (use-fallback (c) 10))
  (log-cleanup! "reads done"))"#;
    let (result, trace) = run(src);
    let err = result.expect_err("no handler: the condition must escape");
    let msg = err.to_string();
    assert!(
        msg.contains("uncaught-condition: read-failure"),
        "uncaught report: {msg}"
    );
    assert!(
        msg.contains("input source unavailable"),
        "payload attached: {msg}"
    );
    assert_eq!(trace, vec!["reads done"], "cleanup ran before delivery");
}

// ── row 3: handler declines — propagates to outer handler ──────────

#[test]
fn row3_declining_handler_propagates_to_outer() {
    let src = r#"
(defun read-failure-source () (error! 'read-failure "input source unavailable"))
(with-handlers ((read-failure (fn (c) (invoke-restart 'use-fallback c))))
  (with-handlers ((read-failure (fn (c) 'declined)))
    (unwind-protect
      (restart-case (read-failure-source)
        (use-fallback (c) 20))
      (log-cleanup! "inner done"))))"#;
    let (result, trace) = run(src);
    let value = result.unwrap_or_else(|e| panic!("outer restart must recover: {e}"));
    assert_eq!(value.to_string(), "20", "outer restart applied");
    assert_eq!(trace, vec!["inner done"], "inner cleanup ran");
}

// ── row 4: nested with-handlers — innermost wins ───────────────────

#[test]
fn row4_innermost_matching_handler_wins() {
    let src = r#"
(defun read-failure-source () (error! 'read-failure "input source unavailable"))
(with-handlers ((read-failure (fn (c) (log-cleanup! "outer-called") (invoke-restart 'fallback-a 1))))
  (with-handlers ((read-failure (fn (c) (log-cleanup! "inner-called") (invoke-restart 'fallback-b 2))))
    (restart-case (read-failure-source)
      (fallback-a (v) v)
      (fallback-b (v) v))))"#;
    let (result, trace) = run(src);
    let value = result.unwrap_or_else(|e| panic!("must recover: {e}"));
    assert_eq!(value.to_string(), "2", "innermost restart applied");
    assert!(
        trace.contains(&"inner-called".to_string()),
        "inner handler ran: {trace:?}"
    );
    assert!(
        !trace.contains(&"outer-called".to_string()),
        "outer handler must not run: {trace:?}"
    );
}

// ── row 5: nested unwind-protect — innermost-first, every direction ─

#[test]
fn row5_cleanup_order_on_normal_exit() {
    let (result, trace) = run(
        "(unwind-protect (unwind-protect 5 (log-cleanup! \"inner\")) (log-cleanup! \"outer\"))",
    );
    assert_eq!(result.unwrap().to_string(), "5");
    assert_eq!(trace, vec!["inner", "outer"]);
}

#[test]
fn row5_cleanup_order_on_condition_exit() {
    let (result, trace) = run(
        "(unwind-protect (unwind-protect (error! 'read-failure \"x\") (log-cleanup! \"inner\")) (log-cleanup! \"outer\"))",
    );
    assert!(result.is_err(), "condition must escape");
    assert_eq!(trace, vec!["inner", "outer"]);
}

#[test]
fn row5_cleanup_order_on_restart_transfer() {
    let src = r#"
(with-handlers ((read-failure (fn (c) (invoke-restart 'use-fallback c))))
  (unwind-protect
    (unwind-protect
      (restart-case (error! 'read-failure "x")
        (use-fallback (c) 99))
      (log-cleanup! "inner"))
    (log-cleanup! "outer")))"#;
    let (result, trace) = run(src);
    let value = result.unwrap_or_else(|e| panic!("must recover: {e}"));
    assert_eq!(value.to_string(), "99");
    assert_eq!(trace, vec!["inner", "outer"]);
}

// ── row 6: cleanup failure — original first, attached, no resume ───

#[test]
fn row6_cleanup_failure_reports_original_first_and_does_not_resume() {
    let (result, _trace) = run(
        "(unwind-protect (error! 'read-failure \"input source unavailable\") (error! 'cleanup-broken \"boom\"))",
    );
    let err = result.expect_err("both failures must be reported");
    let msg = err.to_string();
    assert!(
        msg.starts_with("uncaught-condition: read-failure"),
        "original cause reported first: {msg}"
    );
    assert!(msg.contains("during cleanup"), "cleanup attached: {msg}");
    assert!(msg.contains("cleanup-broken"), "cleanup error shown: {msg}");
}

// ── row 8: restart arity mismatch — contract error, cleanups run ───

#[test]
fn row8_invoke_restart_arity_mismatch_is_contract_error() {
    let src = r#"
(with-handlers ((read-failure (fn (c) (invoke-restart 'use-fallback c 42))))
  (unwind-protect
    (restart-case (error! 'read-failure "x")
      (use-fallback (c) 10))
    (log-cleanup! "reads done")))"#;
    let (result, trace) = run(src);
    let err = result.expect_err("arity mismatch is a contract error");
    assert!(
        err.to_string().contains("arity mismatch"),
        "contract error: {err}"
    );
    assert_eq!(trace, vec!["reads done"], "cleanups still run");
}

// ── row 11: handler lexical bindings do not leak ───────────────────

#[test]
fn row11_handler_lexical_bindings_do_not_leak_into_protected_body() {
    let src = r#"
(with-handlers ((read-failure (fn (c) (let ((x 1)) (invoke-restart 'use-fallback x)))))
  (restart-case x
    (use-fallback (v) v)))"#;
    let (result, _trace) = run(src);
    let err = result.expect_err("x must not resolve from the handler body");
    assert!(
        err.to_string().contains("symbol not found: x"),
        "name resolution error: {err}"
    );
}

#[test]
fn restart_frames_do_not_outlive_their_scope() {
    for src in [
        "(do (restart-case 5 (r () 1) (s () 2)) (find-restart 'r))",
        "(do (restart-case (invoke-restart 'r 7) (r (v) v) (s (v) v)) (find-restart 'r))",
        "(do (try (restart-case (error! 'x) (r () 1) (s () 2)) (catch any 0)) (find-restart 'r))",
    ] {
        let (result, _) = run(src);
        assert_eq!(result.unwrap(), Value::Nil, "{src}");
    }
}

#[test]
fn zero_clause_restart_scope_does_not_remove_outer_restart() {
    let (result, _) =
        run("(restart-case (do (restart-case 5) (invoke-restart 'outer 42)) (outer (v) v))");
    assert_eq!(result.unwrap(), Value::Integer(42));
}

#[test]
fn tail_position_with_handlers_keeps_handlers_active() {
    let (result, _) = run("(defun raiser () (error! 'x))
         (restart-case
           (do (defun guarded () (with-handlers ((x (fn (c) (invoke-restart 'use 42)))) (raiser)))
               (guarded))
           (use (v) v))");
    assert_eq!(result.unwrap(), Value::Integer(42));
}

#[test]
fn tail_position_restart_case_keeps_restarts_active() {
    let (result, _) = run("(defun raiser () (invoke-restart 'use 5))
         (defun guarded () (restart-case (raiser) (use (v) (* v 2))))
         (guarded)");
    assert_eq!(result.unwrap(), Value::Integer(10));
}

#[test]
fn tail_position_unwind_protect_runs_cleanup_after_body() {
    let (result, trace) = run("(defun body () (log-cleanup! \"body\") 7)
         (defun guarded () (unwind-protect (body) (log-cleanup! \"cleanup\")))
         (guarded)");
    assert_eq!(result.unwrap(), Value::Integer(7));
    assert_eq!(trace, vec!["body", "cleanup"]);
}

#[test]
fn tail_position_full_recovery_pipeline() {
    let (result, trace) = run(
        "(defun read-input () (error! 'read-failure \"unavailable\"))
         (defun guarded ()
           (with-handlers ((read-failure (fn (c) (invoke-restart 'use 42))))
             (unwind-protect
               (restart-case (read-input) (use (v) v))
               (log-cleanup! \"done\"))))
         (guarded)",
    );
    assert_eq!(result.unwrap(), Value::Integer(42));
    assert_eq!(trace, vec!["done"]);
}

#[test]
fn duplicate_restart_names_select_nearest_binding() {
    let (result, _) = run("(restart-case (invoke-restart 'same) (same () 1) (same () 2))");
    assert_eq!(result.unwrap(), Value::Integer(2));
}

#[test]
fn protected_tail_positions_preserve_recur() {
    for body in [
        "(with-handlers () (if (= n 0) n (recur (- n 1))))",
        "(restart-case (if (= n 0) n (recur (- n 1))))",
        "(unwind-protect (if (= n 0) n (recur (- n 1))) (log-cleanup! \"step\"))",
    ] {
        let (result, trace) = run(&format!("(loop ((n 2)) {body})"));
        assert_eq!(result.unwrap(), Value::Integer(0), "{body}");
        if body.starts_with("(unwind-protect") {
            assert_eq!(trace, vec!["step", "step", "step"]);
        }
    }
}

#[test]
fn protected_loop_tail_call_finishes_inside_scope() {
    let (result, trace) = run("(defun body () (log-cleanup! \"body\") (error! 'x))
         (defun guarded ()
           (with-handlers ((x (fn (c) (invoke-restart 'use 42))))
             (restart-case
               (unwind-protect (loop ((n 0)) (body)) (log-cleanup! \"cleanup\"))
               (use (v) v))))
         (guarded)");
    assert_eq!(result.unwrap(), Value::Integer(42));
    assert_eq!(trace, vec!["body", "cleanup"]);
}

#[test]
fn protected_calls_cannot_recur_into_the_callers_loop() {
    for body in [
        "(with-handlers () (callee))",
        "(restart-case (callee))",
        "(unwind-protect (callee) (log-cleanup! \"cleanup\"))",
    ] {
        let (result, trace) = run(&format!(
            "(defun callee () (recur 0)) (loop ((n 1)) (if (= n 0) 99 {body}))"
        ));
        assert!(
            matches!(result, Err(EvalError::Custom(_, _))),
            "{body}: {result:?}"
        );
        if body.starts_with("(unwind-protect") {
            assert_eq!(trace, vec!["cleanup"]);
        }
    }
}

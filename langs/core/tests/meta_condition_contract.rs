//! Observable AST/metacircular parity for synchronous recovery, not VM parity.
use std::sync::Arc;
use zio_core::{bootstrap, error::EvalError, io::BufferIoHost, value::Value};
fn run(source: &str, meta: bool) -> (Result<Value, EvalError>, String, Option<String>) {
    let io = Arc::new(BufferIoHost::default());
    let ctx = bootstrap::language_context_with_io(bootstrap::ModuleRoots::empty(), io.clone())
        .expect("bootstrap");
    // The meta arm drives `zio-meta-eval` from Zio source; the public
    // reference aliases are opt-in now.
    zio_core::interpreter::register(&ctx);
    let result = if meta {
        let driver = format!(
            "(zio-meta-eval {} \"target.zio\")",
            serde_json::to_string(source).unwrap()
        );
        bootstrap::eval_source(&ctx, "driver.zio", &driver)
    } else {
        bootstrap::eval_source(&ctx, "target.zio", source)
    };
    let error_source = result
        .as_ref()
        .err()
        .and_then(|e| e.span_context().span)
        .map(|s| ctx.source_map.source_name(s.source_id));
    (result, io.get_output(), error_source)
}

#[test]
fn meta_recovery_matches_ast_values_and_cleanup() {
    let cases = [
        (
            "(restart-case (with-handlers ((oops (fn (c) (if (condition? c) (invoke-restart 'fallback 42) nil)))) (error! 'oops)) (fallback [v] v))",
            42,
            "",
        ),
        (
            "(with-handlers ((oops (fn (c) (invoke-restart 'fallback 42)))) (restart-case (with-handlers ((oops (fn (c) nil))) (signal-condition! 'oops)) (fallback [v] v)))",
            42,
            "",
        ),
        ("(unwind-protect 42 (println \"cleanup\"))", 42, "cleanup\n"),
        (
            "(do (defun read-input () (error! 'oops)) (restart-case (with-handlers ((oops (fn (c) (invoke-restart 'fallback 42)))) (unwind-protect (read-input) (println \"cleanup\"))) (fallback [v] v)))",
            42,
            "cleanup\n",
        ),
        (
            "(restart-case (invoke-restart 'same) (same [] 1) (same [] 2))",
            2,
            "",
        ),
        (
            "(restart-case (do (restart-case 0) (invoke-restart 'outer)) (outer [] 42))",
            42,
            "",
        ),
        (
            "(restart-case (unwind-protect (invoke-restart 'fallback) (println \"inner\") (println \"last\")) (fallback [] 42))",
            42,
            "inner\nlast\n",
        ),
        (
            // The restart procedure from `find-restart` is a protocol
            // *function value*; ADR-072's strict Lisp-2 requires an
            // explicit `funcall` to invoke it (CL invokes restart
            // functions the same way).
            "(restart-case (let ((r (find-restart 'fallback))) (call r 42)) (fallback [v] v))",
            42,
            "",
        ),
        (
            "(let ((n 0)) (loop ((i 0)) (if (= i 2) n (do (restart-case (with-handlers ((oops (fn (c) (invoke-restart 'retry)))) (unwind-protect (error! 'oops) (set! n (+ n 1)))) (retry [] nil)) (recur (+ i 1))))))",
            2,
            "",
        ),
        (
            "(restart-case (with-handlers ((oops (fn (c) (invoke-restart 'abandon)))) (error! 'oops)) (abandon [] 0))",
            0,
            "",
        ),
        (
            "(do (restart-case 1 (gone [] 2) (also-gone [] 3)) (if (find-restart 'gone) 1 0))",
            0,
            "",
        ),
    ];
    for (source, expected, output) in cases {
        let ast = run(source, false);
        let meta = run(source, true);
        assert_eq!(meta.1, output, "meta output: {source}");
        assert_eq!(meta.1, ast.1, "executor cleanup parity: {source}");
        assert_eq!(ast.0, Ok(Value::Integer(expected)), "AST fixture: {source}");
        assert_eq!(meta.0, ast.0, "meta recovery: {source}");
    }
}

#[test]
fn meta_cleanup_preserves_original_error_and_runs_remaining_cleanup() {
    let source = "(unwind-protect (error! 'original) (/ 1 0) (println \"remaining\"))";
    for meta in [false, true] {
        let (result, output, _) = run(source, meta);
        assert_eq!(output, "remaining\n", "remaining cleanup, meta={meta}");
        assert!(
            matches!(result, Err(EvalError::WithCleanupError { .. })),
            "meta={meta}: {result:?}"
        );
        let message = result.unwrap_err().to_string();
        assert!(message.find("original").unwrap() < message.find("during cleanup").unwrap());
    }
}

#[test]
fn meta_uncaught_condition_has_target_source_span() {
    for meta in [false, true] {
        let (result, _, error_source) = run("\n(error! 'oops 7)", meta);
        assert!(
            matches!(result, Err(EvalError::Condition { .. })),
            "meta={meta}: {result:?}"
        );
        assert_eq!(error_source.as_deref(), Some("target.zio"));
        assert_eq!(result.unwrap_err().span_context().span.unwrap().line, 2);
    }
}

#[test]
fn meta_protected_recur_runs_cleanup_before_next_iteration() {
    let source = "(loop ((i 0)) (unwind-protect (if (= i 2) i (recur (+ i 1))) (println i)))";
    for meta in [false, true] {
        let (result, output, _) = run(source, meta);
        assert_eq!(result, Ok(Value::Integer(2)), "meta={meta}");
        assert_eq!(output, "0\n1\n2\n", "meta={meta}");
    }
}

#[test]
fn meta_restart_validation_matches_ast_error_categories() {
    for source in [
        "(restart-case (invoke-restart 'r) (r [v] v))",
        "(restart-case 0 (r [x & xs] x))",
        "(invoke-restart 'missing)",
        "(with-handlers ((oops (fn (c) (let ((private 7)) nil)))) (error! 'oops))",
    ] {
        let ast = run(source, false).0.expect_err("AST rejection");
        let meta = run(source, true).0.expect_err("meta rejection");
        assert_eq!(
            std::mem::discriminant(&meta),
            std::mem::discriminant(&ast),
            "typed error category: {source}: {meta}"
        );
    }
}

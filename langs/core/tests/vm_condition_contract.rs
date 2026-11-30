//! Synchronous condition/restart semantics must survive explicit compilation and wire transport.
use std::sync::Arc;
use zio_core::{bootstrap, bytecode, error::EvalError, io::BufferIoHost, value::Value};

#[derive(Clone, Copy, Debug)]
enum Engine {
    Ast,
    Meta,
    Vm,
}
const ENGINES: [Engine; 3] = [Engine::Ast, Engine::Meta, Engine::Vm];

fn run(
    source: &str,
    engine: Engine,
) -> (
    Result<Value, EvalError>,
    String,
    Option<(String, usize, usize)>,
) {
    let io = Arc::new(BufferIoHost::default());
    let ctx = bootstrap::language_context_with_io(bootstrap::ModuleRoots::empty(), io.clone())
        .expect("bootstrap");
    let result = match engine {
        Engine::Ast => bootstrap::eval_source(&ctx, "recovery.zio", source),
        Engine::Meta => zio_core::interpreter::eval_source(&ctx, "recovery.zio", source),
        Engine::Vm => {
            let compiler = bootstrap::language_context(bootstrap::ModuleRoots::empty())
                .expect("compiler bootstrap");
            let compiled = bytecode::compile_source(&compiler, "recovery.zio", source)
                .expect("recovery source must compile");
            let wire = bytecode::serialize_module(&compiled).expect("portable module");
            let module = bytecode::deserialize_module(&wire).expect("wire roundtrip");
            io.clear_output();
            bytecode::execute_module(&ctx, &module)
        }
    };
    let location = result
        .as_ref()
        .err()
        .and_then(|e| e.span_context().span)
        .map(|span| {
            (
                ctx.source_map.source_name(span.source_id),
                span.line,
                span.col,
            )
        });
    (result, io.get_output(), location)
}

#[test]
fn recovery_and_dynamic_handler_selection_match_all_executors() {
    let cases = [
        (
            "(defn read-input [] (error! 'oops)) (restart-case (with-handlers ((oops (fn [c] (if (condition? c) (invoke-restart 'fallback 42) nil)))) (unwind-protect (read-input) (println \"cleanup\"))) (fallback [v] v))",
            42,
            "cleanup\n",
        ),
        (
            "(with-handlers ((oops (fn [c] (invoke-restart 'r 42)))) (restart-case (with-handlers ((oops (fn [c] nil))) (signal-condition! 'oops)) (r [v] v)))",
            42,
            "",
        ),
        (
            "(restart-case (with-handlers ((oops (fn [c] (invoke-restart 'r 1)))) (with-handlers ((oops (fn [c] (invoke-restart 'r 2)))) (error! 'oops))) (r [v] v))",
            2,
            "",
        ),
        (
            "(let [offset 40] (restart-case (invoke-restart 'r 2) (r [v] (+ offset v))))",
            42,
            "",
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
            // ADR-072: the restart procedure is a protocol-provided value —
            // it lives in the value namespace, so it is invoked with
            // funcall, never in head position.
            "(restart-case (let [r (find-restart 'fallback)] (funcall r 42)) (fallback [v] v))",
            42,
            "",
        ),
        (
            "(restart-case (with-handlers ((oops (fn [c] (invoke-restart 'abandon)))) (error! 'oops)) (abandon [] 0))",
            0,
            "",
        ),
        (
            "(restart-case (with-handlers ((oops (fn [c] (invoke-restart 'fallback 42)))) (map (fn [v] (error! 'oops v)) [1 2])) (fallback [v] v))",
            42,
            "",
        ),
        (
            "(restart-case (with-handlers ((oops (fn [c] (invoke-restart 'r 42)))) (signal-condition! (do (println \"name\") 'oops) (do (println \"payload\") 7))) (r [v] v))",
            42,
            "name\npayload\n",
        ),
        (
            "(try (unwind-protect (/ 1 0) (println \"cleanup\")) (catch division-by-zero 42))",
            42,
            "cleanup\n",
        ),
        (
            "(let [n 0] (restart-case (with-handlers ((oops (fn [c] (invoke-restart 'r n)))) (unwind-protect (error! 'oops) (set! n 1))) (r [v] v)))",
            0,
            "",
        ),
        (
            "(unwind-protect (try (/ 1 0) (catch division-by-zero 42)) (println \"cleanup\"))",
            42,
            "cleanup\n",
        ),
        (
            "(restart-case (try (invoke-restart 'r 42) (catch any 7)) (r [v] v))",
            42,
            "",
        ),
        ("(let [] (restart-case (def x 42)) x)", 42, ""),
        (
            "(let [] (restart-case (do (def x 40) (invoke-restart 'r 2)) (r [v] (+ x v))))",
            42,
            "",
        ),
        (
            "(let [n 0] (with-handlers ((oops (fn [c] (invoke-restart 'again)))) (loop [i 0] (if (= i 2) n (do (restart-case (error! 'oops) (again [] (set! n (+ n 1)))) (recur (+ i 1)))))))",
            2,
            "",
        ),
        (
            "(try (restart-case (try (invoke-restart 'r) (catch any 7)) (r [] (/ 1 0))) (catch division-by-zero 42))",
            42,
            "",
        ),
        (
            "(unwind-protect 0 (def cleanup-value 42)) cleanup-value",
            42,
            "",
        ),
        ("(let [] (unwind-protect 0 (def x 42)) x)", 42, ""),
        (
            "(let [x 1] (let [] (unwind-protect 0 (def x 42))) x)",
            1,
            "",
        ),
        (
            "(let [] (unwind-protect (def x 40) (set! x (+ x 2))) x)",
            42,
            "",
        ),
        (
            // ADR-072: a name bound in a lexical frame is a VALUE binding
            // (`defn` binds the value slot; ADR-059 决定 1 moves defn into
            // the function namespace as a separate acceptance), so the
            // calls to it go through funcall — same discipline as the
            // protocol-provided callables.
            "(let [] (unwind-protect 0 (defn f [] (funcall g)) (defn g [] 42)) (funcall f))",
            42,
            "",
        ),
    ];
    for (source, expected, output) in cases {
        for engine in ENGINES {
            let actual = run(source, engine);
            assert_eq!(
                actual.0,
                Ok(Value::Integer(expected)),
                "{engine:?}: {source}"
            );
            assert_eq!(actual.1, output, "{engine:?}: {source}");
        }
    }
}

#[test]
fn cleanup_runs_once_in_order_on_value_transfer_and_recur() {
    let cases = [
        (
            "(unwind-protect (unwind-protect 5 (println \"inner\")) (println \"outer\"))",
            5,
            "inner\nouter\n",
        ),
        (
            "(restart-case (unwind-protect (unwind-protect (invoke-restart 'r 42) (println \"inner\")) (println \"outer\")) (r [v] v))",
            42,
            "inner\nouter\n",
        ),
        (
            "(loop [i 0] (unwind-protect (if (= i 2) i (recur (+ i 1))) (println i)))",
            2,
            "0\n1\n2\n",
        ),
        (
            "(let [n 0] (loop [i 0] (if (= i 2) n (do (restart-case (with-handlers ((oops (fn [c] (invoke-restart 'retry)))) (unwind-protect (error! 'oops) (set! n (+ n 1)))) (retry [] nil)) (recur (+ i 1))))))",
            2,
            "",
        ),
        (
            "(loop [i 0] (restart-case (if (= i 2) i (invoke-restart 'again)) (again [] (recur (+ i 1)))))",
            2,
            "",
        ),
    ];
    for (source, expected, output) in cases {
        for engine in ENGINES {
            let actual = run(source, engine);
            assert_eq!(
                actual.0,
                Ok(Value::Integer(expected)),
                "{engine:?}: {source}"
            );
            assert_eq!(actual.1, output, "{engine:?}: {source}");
        }
    }
}

#[test]
fn original_error_survives_failed_cleanup_and_remaining_cleanup_runs() {
    for engine in ENGINES {
        let actual = run(
            "(unwind-protect (error! 'original) (/ 1 0) (println \"remaining\"))",
            engine,
        );
        assert_eq!(actual.1, "remaining\n", "{engine:?}");
        let error = actual.0.expect_err("both errors escape");
        match error {
            EvalError::WithCleanupError { cause, cleanup, .. } => {
                assert!(
                    matches!(*cause, EvalError::Condition { .. }),
                    "{engine:?}: {cause}"
                );
                assert!(
                    matches!(*cleanup, EvalError::DivisionByZero { .. }),
                    "{engine:?}: {cleanup}"
                );
            }
            other => panic!("{engine:?}: expected original plus cleanup error, got {other:?}"),
        }
    }
}

#[test]
fn uncaught_condition_keeps_target_source_location_and_payload() {
    for engine in ENGINES {
        let actual = run("\n(error! 'oops 7)", engine);
        assert_eq!(actual.2, Some(("recovery.zio".into(), 2, 9)), "{engine:?}");
        match actual.0.expect_err("uncaught") {
            EvalError::Condition { condition, .. } => match *condition {
                Value::Condition(condition) => {
                    assert_eq!(condition.name, "oops");
                    assert_eq!(
                        condition.payload,
                        vec![Value::Integer(7)].into_iter().collect()
                    );
                }
                other => panic!("{engine:?}: not a condition: {other:?}"),
            },
            other => panic!("{engine:?}: wrong error category: {other:?}"),
        }
    }
}

#[test]
fn dynamic_scopes_and_restart_callable_expire_after_exit() {
    for engine in ENGINES {
        let actual = run(
            "(do (restart-case 0 (gone [] 1) (also-gone [] 2)) (if (find-restart 'gone) 1 0))",
            engine,
        );
        assert_eq!(actual.0, Ok(Value::Integer(0)), "{engine:?}");
        let stale = run(
            "(let [saved nil] (restart-case (set! saved (find-restart 'gone)) (gone [] 42)) (saved))",
            engine,
        );
        assert!(
            stale.0.is_err(),
            "{engine:?}: stale restart must not recover"
        );
        let arity = run(
            "(unwind-protect (restart-case (invoke-restart 'r) (r [v] v)) (println \"cleanup\"))",
            engine,
        );
        assert!(arity.0.is_err(), "{engine:?}: wrong restart arity");
        assert_eq!(arity.1, "cleanup\n", "{engine:?}");
    }
}

#[test]
fn failed_cleanup_on_normal_exit_does_not_skip_remaining_cleanup() {
    for engine in ENGINES {
        let actual = run(
            "(unwind-protect 42 (/ 1 0) (println \"remaining\"))",
            engine,
        );
        assert!(
            matches!(actual.0, Err(EvalError::DivisionByZero { .. })),
            "{engine:?}: {:?}",
            actual.0
        );
        assert_eq!(actual.1, "remaining\n", "{engine:?}");
    }
}

#[test]
fn malformed_recovery_instructions_are_refused_at_artifact_boundary() {
    for instruction in [
        serde_json::json!({"op": "restart-case", "arg": [["r", 0, 999]]}),
        serde_json::json!({"op": "unwind-protect", "arg": [999]}),
        serde_json::json!({"op": "with-handlers", "arg": u64::MAX}),
        serde_json::json!({"op": "signal", "arg": u64::MAX}),
        serde_json::json!({"op": "invoke-restart", "arg": u64::MAX}),
        serde_json::json!({"op": "restart-case", "arg": [["r", u64::MAX, 0]]}),
    ] {
        let wire = serde_json::json!({
            "version": 1, "name": "invalid-recovery", "entry": 0, "entry-name": null,
            "constants": [],
            "functions": [{
                "name": null, "params": [], "rest": null, "locals": 0, "captures": [],
                "code": [instruction.clone(), {"op": "return"}], "debug": [null, null]
            }]
        });
        assert!(
            bytecode::deserialize_module(&wire.to_string()).is_err(),
            "malformed recovery instruction accepted: {instruction}"
        );
    }
}

#[test]
fn native_callback_into_another_context_does_not_inherit_dynamic_frames() {
    use zio_core::value::NativeFn;
    let compiler = bootstrap::language_context(bootstrap::ModuleRoots::empty()).unwrap();
    let inner = bytecode::compile_source(&compiler, "inner.zio", "(error! 'oops)").unwrap();
    let outer = bytecode::compile_source(
        &compiler,
        "outer.zio",
        "(restart-case (with-handlers ((oops (fn [c] (invoke-restart 'r)))) (isolated)) (r [] 42))",
    )
    .unwrap();
    let ctx = bootstrap::language_context(bootstrap::ModuleRoots::empty()).unwrap();
    ctx.env.set(
        "isolated".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("isolated", move |_, _| {
            let isolated = bootstrap::language_context(bootstrap::ModuleRoots::empty())?;
            let result = bytecode::execute_module(&isolated, &inner);
            Ok(Value::Boolean(matches!(
                result,
                Err(EvalError::Condition { .. })
            )))
        }))),
    );
    assert_eq!(
        bytecode::execute_module(&ctx, &outer),
        Ok(Value::Boolean(true))
    );
}

#[test]
fn compiled_protected_calls_keep_control_frames_on_the_vm_stack() {
    let actual = run(
        "(def cleaned 0) (defn descend [n] (unwind-protect (if (= n 0) 0 (+ 1 (descend (- n 1)))) (set! cleaned (+ cleaned 1)))) [(descend 1000) cleaned]",
        Engine::Vm,
    );
    assert_eq!(
        actual.0,
        Ok(Value::Vector(Arc::new(
            vec![Value::Integer(1000), Value::Integer(1001)]
                .into_iter()
                .collect()
        )))
    );
}

#[test]
fn unbalanced_dynamic_scopes_fail_without_leaking_into_the_next_run() {
    let ctx = bootstrap::language_context(bootstrap::ModuleRoots::empty()).unwrap();
    for code in [
        serde_json::json!([{"op": "end-with-handlers"}, {"op": "return"}]),
        serde_json::json!([{"op": "end-restart-case"}, {"op": "return"}]),
        serde_json::json!([{"op": "end-unwind-protect"}, {"op": "return"}]),
        serde_json::json!([{"op": "with-handlers", "arg": 0}, {"op": "return"}]),
    ] {
        let wire = serde_json::json!({
            "version": 1, "name": "unbalanced-recovery", "entry": 0, "entry-name": null,
            "constants": [],
            "functions": [{
                "name": null, "params": [], "rest": null, "locals": 0, "captures": [],
                "code": code, "debug": [null, null]
            }]
        });
        let module = bytecode::deserialize_module(&wire.to_string()).unwrap();
        assert!(matches!(
            bytecode::execute_module(&ctx, &module),
            Err(EvalError::InvalidForm(..))
        ));
        let good = bytecode::compile_source(&ctx, "after-error.zio", "(+ 40 2)").unwrap();
        assert_eq!(
            bytecode::execute_module(&ctx, &good),
            Ok(Value::Integer(42))
        );
    }
}

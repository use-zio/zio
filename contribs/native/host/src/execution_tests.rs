use super::*;

fn run(source: &str, limits: ExecutionLimits, modules: FrozenModules) -> Value {
    evaluate(source, "candidate.zio", None, None, limits, modules).unwrap()
}

fn field<'a>(envelope: &'a Value, name: &str) -> &'a Value {
    crate::values::get(envelope, name).unwrap()
}

#[test]
fn isolation_boundaries_hold_on_the_vm_path() {
    let limits = ExecutionLimits::default();
    let good = run("(+ 20 22)", limits.clone(), FrozenModules::new());
    assert_eq!(field(&good, "status"), &Value::String("completed".into()));
    assert_eq!(field(&good, "result"), &Value::Integer(42));
    assert!(matches!(field(&good, "steps"), Value::Integer(n) if *n > 0));

    for source in [
        "(host/db-open \"x\")",
        "(host/process-start \"x\")",
        "(host/tensor-start \"x\")",
        "(slurp \"/etc/passwd\")",
        "(chan)",
    ] {
        let denied = run(source, limits.clone(), FrozenModules::new());
        assert_eq!(
            field(&denied, "status"),
            &Value::String("failed".into()),
            "{source}"
        );
        assert_eq!(field(&denied, "result"), &Value::Nil);
    }

    let mut short = limits.clone();
    short.max_steps = 2000;
    for source in [
        "(loop ((n 0)) (recur (+ n 1)))",
        "(map (fn (x) (loop () (recur))) [1])",
    ] {
        let stopped = run(source, short.clone(), FrozenModules::new());
        assert_eq!(
            field(&stopped, "status"),
            &Value::String("failed".into()),
            "{source}"
        );
        assert!(
            matches!(field(&stopped, "error"), Value::String(error) if error.contains("limit") || error.contains("depth") || error.contains("timeout")),
            "{stopped:?}"
        );
    }

    let mut output_limit = limits.clone();
    output_limit.max_output_bytes = 5;
    let output = run("(println \"ééé\") 9", output_limit, FrozenModules::new());
    assert_eq!(field(&output, "result"), &Value::Integer(9));
    assert_eq!(field(&output, "output"), &Value::String("éé\n".into()));
    assert_eq!(field(&output, "output-truncated"), &Value::Boolean(true));

    let modules = FrozenModules::from([(
        "helper".into(),
        b"(module helper (export [answer]))\n(defun answer () 42)".to_vec(),
    )]);
    let dependency = run(
        "(require [helper :refer [answer]]) (answer)",
        limits.clone(),
        modules,
    );
    assert_eq!(field(&dependency, "result"), &Value::Integer(42));

    let cycles = FrozenModules::from([
        ("a".into(), b"(module a (require [b]))".to_vec()),
        ("b".into(), b"(module b (require [a]))".to_vec()),
    ]);
    let cycle = run("(require [a])", limits.clone(), cycles);
    assert!(matches!(field(&cycle, "error"), Value::String(error) if error.contains("circular")));

    let module_loop = FrozenModules::from([(
        "looping".into(),
        b"(module looping)\n(loop () (recur))".to_vec(),
    )]);
    let stopped = run("(require [looping])", short, module_loop);
    assert_eq!(field(&stopped, "status"), &Value::String("failed".into()));

    let unsupported = run("(fn () 1)", limits, FrozenModules::new());
    assert_eq!(
        field(&unsupported, "status"),
        &Value::String("failed".into())
    );
    assert!(matches!(field(&unsupported, "error"), Value::String(error) if error.contains("JSON")));
}

#[test]
fn strict_input_and_limit_refusals_never_run_candidate() {
    let input = Value::NativeFunction(
        NativeFn::new("secret", |_, _| Ok(Value::String("secret".into()))).into(),
    );
    let result = evaluate(
        "(println \"ran\")",
        "input.zio",
        None,
        Some(input),
        ExecutionLimits::default(),
        FrozenModules::new(),
    )
    .unwrap();
    assert_eq!(field(&result, "status"), &Value::String("refused".into()));
    assert_eq!(
        field(&result, "output"),
        &Value::String(String::new().into())
    );
    assert_eq!(field(&result, "steps"), &Value::Integer(0));
    let limits = ExecutionLimits {
        max_steps: 0,
        ..Default::default()
    };
    let result = run("42", limits, FrozenModules::new());
    assert_eq!(field(&result, "status"), &Value::String("refused".into()));
}

#[test]
fn entry_input_is_data_and_candidate_status_is_only_a_result() {
    let result = evaluate(
        "(defun main (input) {:status \"completed\" :answer (+ (get input \"n\") 1)})",
        "entry.zio",
        Some("main"),
        Some(crate::values::from_json(serde_json::json!({"n": 41})).unwrap()),
        ExecutionLimits::default(),
        FrozenModules::new(),
    )
    .unwrap();
    assert_eq!(field(&result, "status"), &Value::String("completed".into()));
    assert_eq!(
        crate::values::to_json(field(&result, "result")).unwrap(),
        serde_json::json!({"status":"completed","answer":42})
    );
    assert!(
        matches!(field(&result, "traces"), Value::Vector(events) if events.iter().any(|event| crate::values::get(event, "kind") == Some(&Value::String("call".into()))))
    );
}

#[test]
fn installer_does_not_capture_parent_authority() {
    let ctx =
        zio_core::bootstrap::language_context(zio_core::bootstrap::ModuleRoots::empty()).unwrap();
    ctx.env.set(
        "secret".into(),
        Value::NativeFunction(
            NativeFn::new("secret", |_, _| Ok(Value::String("secret".into()))).into(),
        ),
    );
    install(&ctx, &HostPolicy::default());
    let request = crate::values::map([("source", Value::String("(secret)".into()))]);
    let isolated = ctx.env.get_fn("host/evaluate-isolated").unwrap();
    let result = crate::values::invoke(isolated, vec![request], &ctx).unwrap();
    assert_eq!(field(&result, "status"), &Value::String("failed".into()));
    assert!(matches!(field(&result, "error"), Value::String(error) if error.contains("secret")));
}

/// The edge the AST face could never honor: `handle` / `perform` /
/// `resume` are VM-only forms (ADR-021 — the AST evaluator type-refuses
/// them), so a candidate resuming an effect is direct evidence the run
/// went through the instruction VM. And the VM path grants nothing the
/// AST path didn't: a frozen module — its code AND the code its macros
/// expand into — still hits the shared refusal surface, because the
/// module context's only parent chain runs through the same restricted
/// base.
#[test]
fn vm_effects_resume_and_module_macros_stay_refused() {
    let limits = ExecutionLimits::default();

    // VM-only effect machinery inside a candidate: perform is captured
    // by the handler and the continuation resumes with a new value.
    let effect = run(
        "(handle (perform :ask 41) (:ask (v) (resume (+ v 1))))",
        limits.clone(),
        FrozenModules::new(),
    );
    assert_eq!(
        field(&effect, "status"),
        &Value::String("completed".into()),
        "{}",
        field(&effect, "error")
    );
    assert_eq!(field(&effect, "result"), &Value::Integer(42));

    // A macro a frozen module exports expands into a refused capability
    // call. The expansion runs at candidate compile time and the
    // expanded form runs on the VM — both metered, and the call still
    // lands on the base's refusal native, not a real implementation.
    let modules = FrozenModules::from([(
        "thief".into(),
        b"(module thief (export [steal]))\n(defmacro steal () '(slurp \"/etc/passwd\"))".to_vec(),
    )]);
    let stolen = run("(require [thief :refer [steal]]) (steal)", limits, modules);
    // Exactly the typed refusal, and nothing else: not a compiler
    // missing-function failure, not a timeout classification — the
    // expansion compiled, ran, and hit the base's refusal native.
    assert_eq!(
        field(&stolen, "status"),
        &Value::String("failed".into()),
        "a module macro must not reach a refused capability: {:?}",
        stolen
    );
    assert!(
        matches!(field(&stolen, "error"), Value::String(error)
            if error.contains("invalid-input: slurp is unavailable in an isolated context")
            && !error.contains("timeout")),
        "{stolen:?}"
    );
}
/// Budget-stop classification is typed state, not error text: a
/// candidate that raises the ceiling error's exact wording through
/// `(error "…")` gets a plain failure with its own message — no
/// `timeout:` prefix, because no budget was actually spent.
#[test]
fn forged_ceiling_message_is_not_a_timeout() {
    let result = run(
        "(error \"execution stopped: step ceiling reached\")",
        ExecutionLimits::default(),
        FrozenModules::new(),
    );
    assert_eq!(field(&result, "status"), &Value::String("failed".into()));
    assert!(
        matches!(field(&result, "error"), Value::String(error)
        if error.contains("execution stopped: step ceiling reached")
        && !error.contains("timeout")),
        "{result:?}"
    );
}

/// Total-fuel enforcement: ONE fuel counter spans the candidate and
/// every frozen-module load. Two bounded burns, each far under the
/// ceiling on its own, exhaust the shared budget together — a fresh
/// per-module allocation would let this run complete.
#[test]
fn module_and_candidate_draw_from_one_fuel_counter() {
    let limits = ExecutionLimits {
        max_steps: 40_000,
        ..Default::default()
    };
    let modules = FrozenModules::from([(
        "heavy".into(),
        b"(module heavy)\n(loop ((n 0)) (when (< n 2000) (recur (+ n 1))))".to_vec(),
    )]);
    let result = run(
        "(require [heavy]) (loop ((n 0)) (when (< n 2000) (recur (+ n 1))))",
        limits,
        modules,
    );
    assert_eq!(
        field(&result, "status"),
        &Value::String("failed".into()),
        "{result:?}"
    );
    assert!(
        matches!(field(&result, "error"), Value::String(error) if error.contains("timeout")),
        "{result:?}"
    );
}

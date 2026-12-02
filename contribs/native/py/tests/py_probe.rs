//! Python sidecar probe: the `py/` natives against the real interpreter
//! (`/usr/bin/python3` plus this repository's own bridge.py), end to end.
//! Arithmetic, module calls, typed error paths, and the close/refuse
//! lifecycle — the same live-sidecar mode as zio-host's sidecar_probe.
//! Without a system python3 the probe skips instead of failing: the
//! contract it exercises needs a real interpreter, not a mock.

// Language values are `!Send` by design (ADR-014 same-thread discipline;
// `Value::Vector` wraps `Arc<im::Vector<Value>>` and a vector may hold a
// native). Tests build such values exactly the way zio code does.
#![allow(clippy::arc_with_non_send_sync)]

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::json;
use zio_core::context::EvalContext;
use zio_core::env::Env;
use zio_core::error::EvalError;
use zio_core::gc::Gc;
use zio_core::io::StdIoHost;
use zio_core::value::Value;
use zio_py::PyPolicy;

fn python3() -> Option<PathBuf> {
    let path = PathBuf::from("/usr/bin/python3");
    path.is_file().then_some(path)
}

fn bridge() -> PathBuf {
    // The bridge is a repository-level fixture, not a crate asset: locate
    // it relative to this crate so the test runs wherever the repository
    // is cloned, never from an absolute checkout path.
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../python/bridge.py")
        .canonicalize()
        .expect("bridge.py exists beside this crate")
}

fn policy() -> PyPolicy {
    PyPolicy::new(
        python3().expect("probe requires /usr/bin/python3"),
        bridge(),
    )
}

fn context() -> EvalContext {
    let env = Gc::new(Env::new(None));
    zio_core::builtins::setup_env(&env);
    EvalContext::with_io(env, Arc::new(StdIoHost))
}

fn call(name: &str, args: &[Value], ctx: &EvalContext) -> Result<Value, EvalError> {
    match ctx.env.get_fn(name) {
        Some(Value::NativeFunction(function)) => function.call(args, ctx),
        Some(other) => panic!("{name} must be a native function, got {other:?}"),
        None => panic!("{name} must be installed"),
    }
}

/// Build a zio value through the same strict JSON profile the sidecar
/// boundary uses, so expectations are written in the boundary's terms.
fn value(json: serde_json::Value) -> Value {
    zio_core::builtins::json::from_json(json).expect("probe value is representable")
}

fn require_python() {
    if python3().is_none() {
        eprintln!("skipping py probe: no /usr/bin/python3 on this machine");
        std::process::exit(0);
    }
}

#[test]
fn py_eval_round_trips_arithmetic_and_structures() {
    require_python();
    let ctx = context();
    zio_py::install(&ctx, policy());
    call("py/start", &[], &ctx).expect("session start");

    let answer = call("py/eval", &[Value::String("40 + 2".into())], &ctx).expect("eval");
    assert_eq!(answer, Value::Integer(42));

    // Structures arrive through the strict JSON profile: vectors, floats,
    // booleans, nil, string-keyed maps.
    let structure = call(
        "py/eval",
        &[Value::String(
            "{\"a\": [1, 2.5, True, None], \"b\": \"text\"}".into(),
        )],
        &ctx,
    )
    .expect("eval structure");
    assert_eq!(
        structure,
        value(json!({"a": [1, 2.5, true, null], "b": "text"}))
    );

    // The eval namespace persists across calls in one session. eval only
    // accepts expressions, so state is set through one: setattr is a call
    // expression, and the name resolves on later evals.
    call(
        "py/eval",
        &[Value::String(
            "setattr(__import__('builtins'), 'probe_x', 7)".into(),
        )],
        &ctx,
    )
    .expect("set state");
    let seven = call("py/eval", &[Value::String("probe_x * 6".into())], &ctx).expect("recall");
    assert_eq!(seven, Value::Integer(42));
}

#[test]
fn py_call_invokes_module_functions_with_json_args() {
    require_python();
    let ctx = context();
    zio_py::install(&ctx, policy());
    call("py/start", &[], &ctx).expect("session start");

    let gcd = call(
        "py/call",
        &[
            Value::String("math".into()),
            Value::String("gcd".into()),
            value(json!([48, 18])),
        ],
        &ctx,
    )
    .expect("call math.gcd");
    assert_eq!(gcd, Value::Integer(6));

    let dumped = call(
        "py/call",
        &[
            Value::String("json".into()),
            Value::String("dumps".into()),
            value(json!([[1, 2, 3]])),
        ],
        &ctx,
    )
    .expect("call json.dumps");
    assert_eq!(dumped, Value::String("[1, 2, 3]".into()));
}

#[test]
fn python_exceptions_and_bad_requests_arrive_as_typed_errors() {
    require_python();
    let ctx = context();
    zio_py::install(&ctx, policy());
    call("py/start", &[], &ctx).expect("session start");

    // An exception escaping the expression keeps its type name and keeps
    // the session: the next call still works.
    let error = call("py/eval", &[Value::String("1 / 0".into())], &ctx)
        .expect_err("division by zero must fail");
    assert!(
        error
            .to_string()
            .contains("python-error: ZeroDivisionError"),
        "{error}"
    );
    let alive = call("py/eval", &[Value::String("6 * 7".into())], &ctx).expect("session survives");
    assert_eq!(alive, Value::Integer(42));

    // A syntax error is a malformed request, not a runtime failure.
    let error = call("py/eval", &[Value::String("x ==".into())], &ctx)
        .expect_err("syntax error must be invalid-input");
    assert!(error.to_string().contains("invalid-input"), "{error}");

    // A missing module or attribute is refused without invoking anything.
    let error = call(
        "py/call",
        &[
            Value::String("no_such_module_probe".into()),
            Value::String("f".into()),
            value(json!([])),
        ],
        &ctx,
    )
    .expect_err("missing module must be invalid-input");
    assert!(error.to_string().contains("invalid-input"), "{error}");
    let error = call(
        "py/call",
        &[
            Value::String("math".into()),
            Value::String("no_such_function_probe".into()),
            value(json!([])),
        ],
        &ctx,
    )
    .expect_err("missing attribute must be invalid-input");
    assert!(error.to_string().contains("invalid-input"), "{error}");

    // An argument with no JSON counterpart is refused before a frame is
    // written, and the session stays consistent. The opaque argument is
    // an existing native handle — the one value kind JSON can never carry.
    let opaque = ctx.env.get_fn("py/eval").expect("py/eval is installed");
    let error = call(
        "py/call",
        &[
            Value::String("math".into()),
            Value::String("gcd".into()),
            Value::Vector(Arc::new([opaque].into_iter().collect())),
        ],
        &ctx,
    )
    .expect_err("unconvertible argument must be refused");
    assert!(
        error.to_string().contains("unsupported JSON value"),
        "{error}"
    );
    let alive = call("py/eval", &[Value::String("2 + 2".into())], &ctx).expect("session survives");
    assert_eq!(alive, Value::Integer(4));
}

#[test]
fn unserializable_results_are_refused_by_name() {
    require_python();
    let ctx = context();
    zio_py::install(&ctx, policy());
    call("py/start", &[], &ctx).expect("session start");

    let error = call("py/eval", &[Value::String("object()".into())], &ctx)
        .expect_err("a bare object has no JSON counterpart");
    assert!(error.to_string().contains("unserializable"), "{error}");

    let error = call("py/eval", &[Value::String("float('nan')".into())], &ctx)
        .expect_err("NaN has no JSON counterpart");
    assert!(error.to_string().contains("nonfinite"), "{error}");
}

#[test]
fn close_refuses_further_calls_and_a_restart_runs_fresh() {
    require_python();
    let ctx = context();
    zio_py::install(&ctx, policy());
    call("py/start", &[], &ctx).expect("session start");
    call(
        "py/eval",
        &[Value::String(
            "setattr(__import__('builtins'), 'marker', 11)".into(),
        )],
        &ctx,
    )
    .expect("state set");

    let closed = call("py/close", &[], &ctx).expect("close");
    assert_eq!(closed, Value::Nil);

    let error = call("py/eval", &[Value::String("marker".into())], &ctx)
        .expect_err("closed session must refuse");
    assert!(error.to_string().contains("resource-closed"), "{error}");

    // Closing twice is idempotent.
    let closed = call("py/close", &[], &ctx).expect("second close");
    assert_eq!(closed, Value::Nil);

    // A restart runs a fresh interpreter: the old namespace is gone.
    call("py/start", &[], &ctx).expect("restart");
    let error = call("py/eval", &[Value::String("marker".into())], &ctx)
        .expect_err("fresh interpreter must not carry old state");
    assert!(
        error.to_string().contains("python-error: NameError"),
        "{error}"
    );
    let fresh = call("py/eval", &[Value::String("1 + 1".into())], &ctx).expect("fresh eval");
    assert_eq!(fresh, Value::Integer(2));
    call("py/close", &[], &ctx).expect("final close");
}

#[test]
fn py_start_returns_a_handle_whose_close_ends_the_session() {
    require_python();
    let ctx = context();
    zio_py::install(&ctx, policy());

    let handle = call("py/start", &[], &ctx).expect("session start");
    let alive = call("py/eval", &[Value::String("2 + 2".into())], &ctx).expect("eval");
    assert_eq!(alive, Value::Integer(4));

    // The handle is opaque and its one action is "close".
    let Value::NativeFunction(function) = &handle else {
        panic!("py/start must return an opaque handle, got {handle:?}");
    };
    assert_eq!(function.name(), "py/session");
    let closed = function
        .call(&[Value::String("close".into())], &ctx)
        .expect("handle close");
    assert_eq!(closed, Value::Nil);
    let error = call("py/eval", &[Value::String("2 + 2".into())], &ctx)
        .expect_err("closed session must refuse");
    assert!(error.to_string().contains("resource-closed"), "{error}");
}

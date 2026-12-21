//! Runtime code-data reentry — `eval`, `load` and the Where predicate
//! positions run the ONE compiled VM path (ADR-021). The datum converts
//! through the trusted syntax bridge (`SyntaxNode::from_sexp` — no
//! print/reparse), then compiles and executes exactly like a
//! `run_source` unit: VM-only mechanism heads (`handler`, `dynamic-wind`,
//! `call-cc`) that the stage-0 AST evaluator refuses typed must WORK
//! through the reentry, and a compiler-less host must refuse with the
//! typed `CompilerFrontend` capability denial instead of falling back to
//! the AST evaluator.
//!
//! Covered:
//! * `(eval …)` re-enters the compiled VM — VM-only handler/call-cc run,
//!   top-level defs land in the ambient environment, global (not
//!   lexical) evaluation.
//! * Nested `(load …)` runs the loaded file on the same compiled path.
//! * A quoted `Where` predicate form evaluates on the compiled path at
//!   judgment time (`types.rs::call_predicate`).
//! * A context whose bootstrap never installed the frontend refuses
//!   `eval`/`load`/Where with `capability-denied: CompilerFrontend` —
//!   no AST execution.

use zio_core::bootstrap::{ModuleRoots, eval_source, language_context};
use zio_core::error::EvalError;
use zio_core::harness::{Capability, CapabilitySet, Session, SessionDefaults};
use zio_core::io::IoHost;
use zio_core::value::Value;

fn vm_value(name: &str, src: &str) -> Value {
    let s = Session::new(CapabilitySet::empty(), SessionDefaults::default());
    let r = s.eval(name, src);
    if let Some(error) = r.error {
        panic!("{name}: {error}");
    }
    r.value.unwrap_or_else(|| panic!("{name}: no value"))
}

fn assert_frontend_denied(name: &str, error: EvalError) {
    match &error {
        EvalError::CapabilityDenied { capability, .. } => {
            assert_eq!(
                capability, "CompilerFrontend",
                "{name}: wrong capability bit"
            );
        }
        other => panic!("{name}: expected capability-denied: CompilerFrontend, got {other}"),
    }
}

// ── 1. eval re-enters the compiled VM ────────────────────────────────

#[test]
fn eval_runs_vm_only_handler_and_call_cc() {
    // `(handler …)` and `call-cc` are VM-only mechanism heads: the
    // stage-0 AST evaluator refuses them typed, so a PASS here proves
    // the reentry compiled and executed on the instruction VM. The
    // handler's params use the `[]` spelling: code data round-trips
    // through the runtime Value model, where the reader's `()` and
    // `nil` are one value — the compiled reentry preserves everything
    // the Value model carries.
    let value = vm_value(
        "eval-vm-handler",
        "(with-handler (eval '(handler (:ping [] :pong))) (fn () (perform :ping)))",
    );
    assert!(
        matches!(&value, Value::Keyword(k) if k == "pong"),
        "the eval'd handler value must install and serve the perform, got {value}"
    );
    let value = vm_value("eval-vm-callcc", "(eval '(call-cc (fn (k) 42)))");
    assert_eq!(value.to_string(), "42");
}

#[test]
fn eval_defs_land_in_the_ambient_environment() {
    // Top-level defs of the eval'd unit share the ambient environment the
    // same way a loaded file's do — and evaluation is global (a call-site
    // lexical binding is NOT visible).
    let value = vm_value("eval-def", "(def x 41)\n(eval '(def y (+ x 1)))\ny");
    assert_eq!(value.to_string(), "42");
    let value = vm_value("eval-global", "(def g 1)\n(let ((g 100)) (eval 'g))");
    assert_eq!(value.to_string(), "1");
}

// ── 2. nested load runs the compiled path ────────────────────────────

#[test]
fn nested_load_runs_vm_only_mechanism() {
    // The loaded file is parsed by the frontend reader from its text —
    // no Value roundtrip — so its literal `()` survives intact, exactly
    // like any other loaded source unit. The session workspace is the
    // in-memory substrate the session's IoHost exposes.
    let workspace = zio_core::io::BufferIoHost::new();
    workspace
        .write_file_bytes(
            "/vm_only_unit.zio",
            b"(def h (handler (:ping () :pong)))\n\
              (with-handler h (fn () (perform :ping)))\n",
        )
        .expect("seed workspace file");
    let s = Session::new(
        CapabilitySet::from_bits([Capability::FileRead]),
        SessionDefaults::default(),
    )
    .with_workspace(workspace);
    let r = s.eval("load-vm-only", "(load \"/vm_only_unit.zio\")");
    if let Some(error) = r.error {
        panic!("load-vm-only: {error}");
    }
    let value = r.value.expect("load must produce the last value");
    assert!(
        matches!(&value, Value::Keyword(k) if k == "pong"),
        "the loaded file must run on the VM, got {value}"
    );
}

// ── 3. Where predicate forms evaluate on the compiled path ──────────

#[test]
fn quoted_where_predicate_form_evaluates_on_the_vm() {
    // `dynamic-wind` is VM-only; a quoted `Where` predicate form is
    // interpreted structurally and its predicate position evaluates at
    // judgment time — on the compiled reentry, never the AST evaluator.
    let predicate = "(fn (n) (dynamic-wind (fn () nil) (fn () (> n 2)) (fn () nil)))";
    let value = vm_value(
        "where-vm",
        &format!("(type? 3 '(Where Integer {predicate}))"),
    );
    assert_eq!(value.to_string(), "true", "the VM-only predicate must run");
    let value = vm_value(
        "where-vm-false",
        &format!("(type? 1 '(Where Integer {predicate}))"),
    );
    assert_eq!(value.to_string(), "false");
}

// ── 4. compiler-less host refuses typed — no AST fallback ───────────

fn compiler_less_context() -> zio_core::context::EvalContext {
    let env = zio_core::gc::Gc::new(zio_core::env::Env::new(None));
    // Only the builtins under test register; no bootstrap_compiler, no
    // frontend bundle — the bytecode-only restricted-host shape.
    zio_core::builtins::macroexpand::register(&env);
    zio_core::builtins::io::register(&env);
    zio_core::builtins::types::register(&env);
    zio_core::context::EvalContext::new(env)
}

#[test]
fn eval_without_frontend_refuses_capability_typed() {
    let ctx = compiler_less_context();
    let form = Value::list(vec![
        Value::Symbol("+".into()),
        Value::Integer(1),
        Value::Integer(2),
    ]);
    let error = zio_core::builtins::macroexpand::eval_fn(&[form], &ctx)
        .expect_err("a compiler-less host must not evaluate code data");
    assert_frontend_denied("eval", error);
}

#[test]
fn load_without_frontend_refuses_capability_typed() {
    let dir = std::env::temp_dir().join("zio-vm-reentry-nofe");
    std::fs::create_dir_all(&dir).expect("create fixture dir");
    let file = dir.join("plain.zio");
    std::fs::write(&file, "(+ 1 2)\n").expect("write fixture");
    let ctx = compiler_less_context();
    let error = zio_core::builtins::io::do_load(
        &[Value::String((file.display().to_string()).into())],
        &ctx,
    )
    .expect_err("a compiler-less host must not run loaded source");
    assert_frontend_denied("load", error);
}

#[test]
fn where_predicate_without_frontend_refuses_capability_typed() {
    let ctx = compiler_less_context();
    let predicate = Value::list(vec![
        Value::Symbol("fn".into()),
        Value::Vector(std::sync::Arc::new(
            [Value::Symbol("n".into())].into_iter().collect(),
        )),
        Value::Symbol("n".into()),
    ]);
    let form = Value::list(vec![
        Value::Symbol("Where".into()),
        Value::Symbol("Integer".into()),
        predicate,
    ]);
    let error = zio_core::builtins::types::type_q_fn(&[Value::Integer(3), form], &ctx)
        .expect_err("a compiler-less host must not evaluate a predicate form");
    assert_frontend_denied("where", error);
}

// The bootstrap face still routes `(load …)` through the same compiled
// path (do_load is the shared native), and sibling resolution keeps the
// loaded file's own directory — pinned in depth by runtime_contract.rs.

#[test]
fn load_on_the_bootstrap_face_still_resolves_siblings() {
    let dir = std::env::temp_dir().join("zio-vm-reentry-sibling");
    std::fs::create_dir_all(&dir).expect("create fixture dir");
    std::fs::write(
        dir.join("outer.zio"),
        "(load \"inner.zio\")\n(defun tagged () vector--tag)\n",
    )
    .expect("write outer");
    std::fs::write(dir.join("inner.zio"), "(def vector--tag \"sibling\")\n").expect("write inner");
    let ctx = language_context(ModuleRoots::empty()).expect("bootstrap");
    let value = eval_source(
        &ctx,
        "script.zio",
        &format!(
            "(load {:?})\n(tagged)",
            dir.join("outer.zio").display().to_string()
        ),
    )
    .expect("loaded sibling must resolve against the loaded file's dir");
    assert_eq!(value.to_string(), "\"sibling\"");
}

// ── nested reentry depth accounting ──────────────────────────────────
//
// `run_forms` suspends the depth ceiling only at a fresh run boundary;
// a nested reentry (`eval`, `load`, a Where predicate) compiles under
// the USER's ceiling, so the reentry recursion is bounded by the same
// typed depth error that bounds ordinary frames — and the counter it
// charges is left balanced (no underflow wrap, which would make every
// later frame fail). These tests pin both halves.

fn session_with_depth(depth: u64) -> Session {
    Session::new(
        CapabilitySet::empty(),
        SessionDefaults {
            depth: Some(depth),
            ..SessionDefaults::default()
        },
    )
}

/// The message's `call depth` figure must be a sane counter reading —
/// a `u64` wrap from an unbalanced guard would surface here as an
/// astronomical depth on the FIRST frame of any later work.
fn assert_sane_depth_reading(name: &str, error: EvalError) {
    let text = error.to_string();
    assert!(
        text.contains("depth ceiling"),
        "{name}: expected the typed depth exhaustion, got: {text}"
    );
    let depth: u64 = text
        .split("call depth ")
        .nth(1)
        .and_then(|rest| rest.split(' ').next())
        .and_then(|figure| figure.parse().ok())
        .unwrap_or_else(|| panic!("{name}: no depth figure in: {text}"));
    assert!(
        depth < 1_000_000,
        "{name}: depth counter reads {depth} — guard underflow wrap"
    );
}

#[test]
fn nested_eval_recursion_charges_the_user_depth_ceiling() {
    // Plain recursion of the same shape stays under the ceiling; the
    // nested `eval` chain — each level a reentry whose compile and
    // execute frames charge the user's ceiling — trips it, typed. This
    // is the safety property: runaway reentry recursion is refused at
    // the ceiling long before it can exhaust the host's Rust stack.
    let plain = session_with_depth(64);
    let ok = plain
        .eval(
            "plain-depth",
            "(defun walk (n) (if (= n 0) :ok (walk (- n 1)))) (walk 6)",
        )
        .error;
    assert!(ok.is_none(), "plain recursion must fit: {ok:?}");

    let nested = session_with_depth(64);
    let error = nested
        .eval(
            "eval-depth",
            "(defun nest (n) (if (= n 0) :ok (eval (list 'nest (- n 1))))) (nest 100)",
        )
        .error
        .unwrap_or_else(|| panic!("nested eval recursion must charge the user depth ceiling"));
    assert_sane_depth_reading("eval-depth", error);
}

#[test]
fn nested_eval_leaves_the_depth_counter_balanced() {
    // After a completed nested-eval chain the counter must read its
    // ordinary baseline again: subsequent work still fits a modest
    // ceiling (a wrapped counter would refuse the very first frame).
    let s = session_with_depth(10_000);
    let r = s.eval(
        "eval-balance",
        "(defun nest (n) (if (= n 0) :ok (eval (list 'nest (- n 1)))))\n\
         (nest 3)\n\
         (defun spin (n acc) (if (= n 0) acc (spin (- n 1) (+ acc 1))))\n\
         (spin 500 0)",
    );
    if let Some(error) = r.error {
        panic!("eval-balance: {error}");
    }
    assert_eq!(
        r.value.expect("eval-balance value").to_string(),
        "500",
        "plain recursion after nested evals must run unaffected"
    );
}

#[test]
fn nested_load_leaves_the_depth_counter_balanced() {
    // A load inside a load inside a run — two reentries deep — must
    // charge honestly and return the counter to baseline: the plain
    // recursion after the loads still fits the same modest ceiling.
    let workspace = zio_core::io::BufferIoHost::new();
    workspace
        .write_file_bytes("/inner_unit.zio", b"(def inner 2)\n")
        .expect("seed inner");
    workspace
        .write_file_bytes(
            "/outer_unit.zio",
            b"(def outer 1)\n(load \"/inner_unit.zio\")\n(+ outer inner)\n",
        )
        .expect("seed outer");
    let s = Session::new(
        CapabilitySet::from_bits([Capability::FileRead]),
        SessionDefaults {
            depth: Some(10_000),
            ..SessionDefaults::default()
        },
    )
    .with_workspace(workspace);
    let r = s.eval(
        "load-balance",
        "(def total (load \"/outer_unit.zio\"))\n\
         (defun spin (n acc) (if (= n 0) acc (spin (- n 1) (+ acc 1))))\n\
         (spin 500 0)",
    );
    if let Some(error) = r.error {
        panic!("load-balance: {error}");
    }
    assert_eq!(
        r.value.expect("load-balance value").to_string(),
        "500",
        "plain recursion after nested loads must run unaffected"
    );
}

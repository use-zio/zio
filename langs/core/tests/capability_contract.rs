//! ADR-084 §8 contract: capability grants and name bindings are separate.
//!
//! Six contracts, one mechanism:
//!
//! ① `CapabilitySet` is the only grant mechanism — the script
//!    `--grant` vocabulary (`argv`/`exit`) maps onto the same bitset.
//! ② A capability-gated name is always bound; an ungranted call is a
//!    typed `capability-denied` caught as `error`, never
//!    `symbol-not-found`.
//! ③ Unknown grant names are refused by the launcher before the script
//!    runs (the name mapping has no entry to install).
//! ④ `require`/`import` does not grant anything implicitly.
//! ⑤ The session's capability set is introspectable — on the session,
//!    the run context, and the run envelope.
//! ⑥ The default capability set is empty.
//!
//! Scenarios that execute programs use the bytecode face, the same
//! consumer contract `try_catch_category_contract.rs` pins.

use std::sync::Arc;

use zio_core::bootstrap::{ModuleRoots, base_env, language_context};
use zio_core::bytecode;
use zio_core::context::EvalContext;
use zio_core::error::EvalError;
use zio_core::value::{NativeFn, Value};
use zio_core::{Capability, CapabilitySet, Session, SessionDefaults};

fn context_with(capabilities: CapabilitySet) -> EvalContext {
    let ctx = language_context(ModuleRoots::empty()).expect("bootstrap context");
    ctx.set_capabilities(capabilities);
    ctx
}

/// Bind the script face's `host/argv` exactly like the launcher does:
/// installed unconditionally, granted or not (ADR-084 decision 3). The
/// call-site check is the only gate.
fn install_host_argv(ctx: &EvalContext) {
    let granted = ctx.has_capability(Capability::Argv);
    base_env(ctx).set_fn(
        "host/argv".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("host/argv", move |args, _| {
            if !granted {
                return Err(EvalError::capability_denied(Capability::Argv.name()));
            }
            if !args.is_empty() {
                return Err(EvalError::wrong_arg_count(0, args.len()));
            }
            Ok(Value::Vector(Arc::new(zio_core::im::Vector::new())))
        }))),
    );
}

/// ① The bitset is the single mechanism: `Argv`/`Exit` are ordinary
/// session bits with fixed wire positions, and set algebra treats them
/// like every other capability.
#[test]
fn capability_set_is_the_single_grant_mechanism() {
    assert_eq!(Capability::FileRead as u8, 0);
    assert_eq!(Capability::FileWrite as u8, 1);
    assert_eq!(Capability::Network as u8, 2);
    assert_eq!(Capability::ProcessSpawn as u8, 3);
    assert_eq!(Capability::JsEngine as u8, 4);
    assert_eq!(Capability::ContinuationEscape as u8, 5);
    assert_eq!(Capability::Argv as u8, 6);
    assert_eq!(Capability::Exit as u8, 7);
    assert_eq!(Capability::ALL.len(), 8, "every bit is declared once");

    let script_surface = CapabilitySet::from_bits([Capability::Argv, Capability::Exit]);
    assert!(script_surface.contains(Capability::Argv));
    assert!(script_surface.contains(Capability::Exit));
    for other in Capability::ALL {
        if !matches!(other, Capability::Argv | Capability::Exit) {
            assert!(
                !script_surface.contains(other),
                "{} must not ride along with the script grants",
                other.name()
            );
        }
    }
    // The same set-building path as every other capability — no second
    // script-only mechanism.
    let composed =
        CapabilitySet::with(Capability::Argv).union(&CapabilitySet::with(Capability::Exit));
    assert_eq!(composed, script_surface);
}

/// ② An ungranted gated name is bound; the call is `capability-denied`
/// and catchable as `error` — never `symbol-not-found`.
#[test]
fn ungranted_binding_is_capability_denied_not_symbol_not_found() {
    let ctx = context_with(CapabilitySet::empty());
    install_host_argv(&ctx);

    let denied = bytecode::run_source(&ctx, "probe", "(host/argv)")
        .expect_err("an ungranted call must be refused");
    match &denied {
        EvalError::CapabilityDenied { capability, .. } => assert_eq!(capability, "Argv"),
        other => panic!("expected CapabilityDenied, got {other:?}"),
    }
    let message = denied.to_string();
    assert!(
        message.contains("capability-denied: Argv"),
        "wrong message: {message}"
    );
    assert!(
        !message.contains("symbol not found"),
        "the name exists; only the authority is missing: {message}"
    );

    // Catch categories: `error` matches, `symbol-not-found` does not.
    // The clause order makes a misclassification observable — the
    // symbol-not-found clause would win if the denial were reported as
    // a missing symbol.
    let category = bytecode::run_source(
        &ctx,
        "probe",
        "(try (host/argv)\n\
           (catch symbol-not-found e :symbol-not-found)\n\
           (catch error e :error))",
    )
    .expect("the denial is catchable");
    assert_eq!(category, Value::Keyword("error".into()));

    // With the grant, the same binding returns instead of refusing.
    let granted = context_with(CapabilitySet::with(Capability::Argv));
    install_host_argv(&granted);
    let value = bytecode::run_source(&granted, "probe", "(host/argv)")
        .expect("a granted call must succeed");
    assert_eq!(value, Value::Vector(Arc::new(zio_core::im::Vector::new())));
}

/// ③ The launcher's grant vocabulary is the capability name mapping;
/// an unknown name has no bit, so the launcher refuses the run before
/// the script executes (the CLI test pins the refusal itself).
#[test]
fn unknown_grant_name_has_no_capability() {
    assert_eq!(
        Capability::from_script_grant("argv"),
        Some(Capability::Argv)
    );
    assert_eq!(
        Capability::from_script_grant("exit"),
        Some(Capability::Exit)
    );
    for unknown in ["fs", "Argv", "", "file-read,s"] {
        assert_eq!(
            Capability::from_script_grant(unknown),
            None,
            "{unknown:?} must not name a capability"
        );
    }
}

/// ④ Requiring a module that calls a gated binding neither binds the
/// capability nor widens the session's set: authority comes from the
/// launcher only (decision 5).
#[test]
fn require_does_not_grant_capabilities() {
    let ctx = context_with(CapabilitySet::empty());
    install_host_argv(&ctx);

    // ADR-098: the module is a header-first unit of its own; the consumer
    // requires it in a separate unit against the same context.
    bytecode::run_source(
        &ctx,
        "capmod.zio",
        "(module app/capmod (export [run]))\n(defun run () (host/argv))",
    )
    .expect("the module unit registers");
    let denied = bytecode::run_source(&ctx, "probe", "(require [app/capmod :refer [run]])\n(run)")
        .expect_err("the module's call is still ungranted");
    assert!(
        matches!(denied, EvalError::CapabilityDenied { .. }),
        "expected CapabilityDenied, got {denied:?}"
    );
    assert!(
        ctx.capabilities().is_empty(),
        "require must not add authority: {:?}",
        ctx.capabilities()
    );
    assert!(
        !ctx.has_capability(Capability::Argv),
        "the module did not implicitly grant Argv"
    );
}

/// ⑤ The session's set is introspectable on the session, the run
/// context, and the run envelope — the same authority in all three.
#[test]
fn session_capabilities_are_introspectable() {
    let granted = CapabilitySet::from_bits([Capability::Argv, Capability::Exit]);

    let ctx = context_with(granted.clone());
    assert_eq!(ctx.capabilities(), granted);
    assert!(ctx.has_capability(Capability::Argv));

    let session = Session::new(granted.clone(), SessionDefaults::default());
    assert_eq!(*session.capabilities(), granted);
    let run = session.eval("introspect", "1");
    assert!(run.error.is_none(), "unexpected error: {:?}", run.error);
    assert_eq!(
        run.capabilities, granted,
        "the run envelope carries the session's authority"
    );

    // A refused run carries it too: introspection does not depend on the
    // program succeeding.
    let refused = session.eval("refused", "(error \"boom\")");
    assert!(refused.error.is_some());
    assert_eq!(refused.capabilities, granted);
}

/// ⑥ A fresh session and a fresh context hold no authority. The script
/// launcher's default path is this empty set (the CLI contract pins the
/// user-visible consequence).
#[test]
fn default_capability_set_is_empty() {
    assert!(CapabilitySet::default().is_empty());
    assert!(CapabilitySet::empty().is_empty());

    let session = Session::new(CapabilitySet::empty(), SessionDefaults::default());
    assert!(session.capabilities().is_empty());
    let run = session.eval("default", "1");
    assert!(run.capabilities.is_empty());

    let ctx = language_context(ModuleRoots::empty()).expect("bootstrap context");
    assert!(
        ctx.capabilities().is_empty(),
        "a context built without a launcher grant holds nothing"
    );
    for bit in Capability::ALL {
        assert!(!ctx.has_capability(bit), "{} must be absent", bit.name());
    }
}

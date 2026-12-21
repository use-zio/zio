//! ADR-087 prelude 定制 contract: the `(prelude :none | :exclude […])`
//! module header clause running for real on both faces (AST and VM).
//!
//! Pins: the mask hides only the prelude tier (module definitions and
//! landed imports keep winning; the mask is a filter, never a claim),
//! special forms survive `:none` (table-driven, not env-driven), the
//! exclusion surface is validated (special forms, mechanism names and
//! unknown names are typed errors), and the mask rides the module scope
//! through the image lifecycle.
//!
//! ADR-098 决定 1: a module header is the FIRST AND ONLY form of its
//! source unit — one module per unit, the body follows as sibling
//! top-level forms, and a script's own forms are a DIFFERENT unit. So
//! every case below runs its units in sequence on ONE context per face
//! (the same discipline `lisp2_pure_contract.rs` uses): the module unit
//! first, then the script unit that explicitly requires it
//! (`(require [m/t])`) and calls the qualified name — ADR-098 决定 5: a
//! fully qualified name resolves only after a require.
//!
//! ADR-098 决定 3: a module sees the prelude, its explicit requires and
//! its own definitions — never the requiring scope's private bindings.
//! The mask cases are mirrored by their explicit-`:refer` counterparts:
//! the mask filters the prelude tier, an explicit import wins over it.

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::bytecode;
use zio_core::context::EvalContext;
use zio_core::error::EvalError;
use zio_core::image::{self, ImageLimits};
use zio_core::value::Value;

fn int(n: i64) -> Value {
    Value::Integer(n)
}

/// One face's run of a unit sequence: each unit is its own source unit
/// on ONE shared context, so a module unit and the script unit that
/// requires it share the context's module table — the session discipline
/// the CLI and the REPL use.
fn run_units_ast(ctx: &EvalContext, units: &[&str]) -> Result<Value, EvalError> {
    let mut value = Value::Nil;
    for (index, unit) in units.iter().enumerate() {
        value = bootstrap::eval_source(ctx, &format!("unit-{index}"), unit)?;
    }
    Ok(value)
}

/// The VM face of [`run_units_ast`] — the CLI production path.
fn run_units_vm(ctx: &EvalContext, units: &[&str]) -> Result<Value, EvalError> {
    let mut value = Value::Nil;
    for (index, unit) in units.iter().enumerate() {
        value = bytecode::run_source(ctx, &format!("unit-{index}"), unit)?;
    }
    Ok(value)
}

/// Run a unit sequence on both faces, each face on a FRESH context:
/// registering the same module twice in one context is the ADR-087 D4.5
/// redefinition error, so the two faces must not share one.
fn run_units(units: &[&str]) -> [(&'static str, Result<Value, EvalError>); 2] {
    let ast = {
        let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("language context");
        run_units_ast(&ctx, units)
    };
    let vm = {
        let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("language context");
        run_units_vm(&ctx, units)
    };
    [("ast", ast), ("vm", vm)]
}

/// An expected typed failure: the Err side of a directed probe.
fn expect_err(face: &str, value: Result<Value, EvalError>) -> EvalError {
    match value {
        Ok(v) => panic!("{face} face should fail, got {v:?}"),
        Err(e) => e,
    }
}

/// An excluded prelude name does not resolve in the module body's head
/// position on either face — the walk stops at the module env that owns
/// the mask.
#[test]
fn excluded_prelude_head_misses_on_both_faces() {
    let units = [
        "(module m/t (prelude :exclude [count]) (export [f]))\n(defun f () (count '(a b)))",
        "(require [m/t])\n(m/t/f)",
    ];
    for (face, value) in run_units(&units) {
        let err = expect_err(face, value);
        assert!(
            err.to_string().contains("symbol not found: count"),
            "{face} face: typed miss, got: {err}"
        );
    }
}

/// The mask is a filter, never a claim: a module top-level definition of
/// an excluded name wins without any `(shadow …)` registration.
#[test]
fn excluded_name_local_definition_wins() {
    let units = [
        "(module m/t (prelude :exclude [count]) (export [f]))\n(defun count (x) 42)\n(defun f () (count '(a b)))",
        "(require [m/t])\n(m/t/f)",
    ];
    for (face, value) in run_units(&units) {
        assert_eq!(
            value.unwrap_or_else(|e| panic!("{face} face failed: {e}")),
            int(42)
        );
    }
}

/// `:exclude` is not a claim: after excluding the prelude `count`, an
/// explicit `:refer [count]` from another module lands normally — the
/// mirror of the masked miss above.
#[test]
fn excluded_name_explicit_refer_wins() {
    let units = [
        "(module m/s (export [count]))\n(defun count (x) 7)",
        "(module m/t (prelude :exclude [count]) (require [m/s :refer [count]]) (export [f]))\n(defun f () (count '(a b)))",
        "(require [m/t])\n(m/t/f)",
    ];
    for (face, value) in run_units(&units) {
        assert_eq!(
            value.unwrap_or_else(|e| panic!("{face} face failed: {e}")),
            int(7)
        );
    }
}

/// `(prelude :none)` hides the prelude tier but NOT the table-driven
/// special forms: the module body still runs `if`/`quote` fine.
#[test]
fn prelude_none_keeps_special_forms() {
    let units = [
        "(module m/t (prelude :none) (export [run]))\n(def run (fn (x) (if x 'yes 'no)))",
        "(require [m/t])\n(call m/t/run true)",
    ];
    for (face, value) in run_units(&units) {
        assert_eq!(
            value.unwrap_or_else(|e| panic!("{face} face failed: {e}")),
            Value::Symbol("yes".into())
        );
    }
}

/// The discriminating compile-face test: under `(prelude :none)` a
/// prelude MACRO must not expand. The compiler consults the header mask
/// before its live-env expansion fallback, so `when` stays an ordinary
/// call head and misses at runtime — a runtime-only mask would expand it
/// to `(if true 1)` and return 1.
#[test]
fn prelude_none_blocks_prelude_macro_expansion() {
    let units = [
        "(module m/t (prelude :none) (export [run]))\n(def run (fn () (when true 1)))",
        "(require [m/t])\n(call m/t/run)",
    ];
    for (face, value) in run_units(&units) {
        let err = expect_err(face, value);
        assert!(
            err.to_string().contains("symbol not found: when"),
            "{face} face: prelude macro must not expand, got: {err}"
        );
    }
}

/// Special-form names are not env names at all: excluding one is a typed
/// header parse error, never a silent no-op.
#[test]
fn excluding_a_special_form_is_a_typed_error() {
    let units = ["(module m/t (prelude :exclude [if]) (export [f]))\n(defun f () 1)"];
    for (face, value) in run_units(&units) {
        let err = expect_err(face, value);
        assert!(
            err.to_string().contains("cannot name the special form"),
            "{face} face: got: {err}"
        );
    }
}

/// Mechanism names are the trusted route compiled syntax and generated
/// code resolve through — excluding one is a typed error.
#[test]
fn excluding_a_mechanism_name_is_a_typed_error() {
    let units = ["(module m/t (prelude :exclude [core--dot]) (export [f]))\n(defun f () 1)"];
    for (face, value) in run_units(&units) {
        let err = expect_err(face, value);
        assert!(
            err.to_string().contains("mechanism binding"),
            "{face} face: got: {err}"
        );
    }
}

/// The exclusion surface is the published prelude: a name the base env
/// does not own is a typed error, not a silent no-op.
#[test]
fn excluding_an_unknown_name_is_a_typed_error() {
    let units =
        ["(module m/t (prelude :exclude [no-such-prelude-binding]) (export [f]))\n(defun f () 1)"];
    for (face, value) in run_units(&units) {
        let err = expect_err(face, value);
        assert!(
            err.to_string().contains("names no prelude binding"),
            "{face} face: got: {err}"
        );
    }
}

/// A prelude clause may appear at most once per module header.
#[test]
fn duplicate_prelude_clause_is_a_parse_error() {
    let units =
        ["(module m/t (prelude :none) (prelude :exclude [count]) (export [f]))\n(defun f () 1)"];
    for (face, value) in run_units(&units) {
        let err = expect_err(face, value);
        assert!(
            err.to_string().contains("duplicate module header clause"),
            "{face} face: got: {err}"
        );
    }
}

/// The mask rides the module scope through the image lifecycle: a
/// restored module env keeps its prelude filter (and the mechanism tier
/// stays visible).
#[test]
fn prelude_mask_persists_through_image() {
    let units = [
        "(module m/t (prelude :exclude [count]) (export [mk]))\n(defun mk () (fn (x) x))",
        "(require [m/t])\n(m/t/mk)",
    ];
    let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("language context");
    let closure = run_units_ast(&ctx, &units).expect("module with mask");
    let image = image::save::save_image(&ctx, &[closure], &ImageLimits::default()).expect("encode");

    let restored = image::restore::restore_image(&ctx, &image, &ImageLimits::default())
        .expect("restore")
        .pop()
        .expect("root value");
    let Value::Function(function) = restored else {
        panic!("expected the restored closure");
    };
    // The root closure's own env is a call frame; the module scope
    // lives on the module env further up the captured chain.
    let mut holder = function.env.clone();
    let scope = loop {
        if let Some(scope) = holder.module_scope() {
            break (*scope).clone();
        }
        match holder.parent() {
            Some(parent) => holder = parent,
            None => panic!("the module scope restores with the env chain"),
        }
    };
    assert!(
        scope.prelude_hides("count"),
        "the prelude mask must survive the image lifecycle"
    );
    assert!(
        !scope.prelude_hides("core--dot"),
        "the mechanism tier stays visible"
    );
    assert_eq!(scope.module.as_deref(), Some("m.t"));
}

/// The mask filters ONLY the prelude tier — and the module body never
/// inherits the requiring script's private binding (ADR-098 决定 3): the
/// script's own `count` is not an intervening tier the module may see,
/// so with the prelude `count` masked the module's call is a typed miss.
#[test]
fn masked_module_does_not_capture_the_script_binding() {
    let units = [
        "(defun count (x) 99)",
        "(module m/t (prelude :exclude [count]) (export [f]))\n(defun f () (count '(a b)))",
        "(require [m/t])\n(m/t/f)",
    ];
    // Both faces run before either is asserted, so a failure reports
    // the whole picture instead of the first face that leaked.
    let mut failures = Vec::new();
    for (face, value) in run_units(&units) {
        match value {
            Ok(v) => failures.push(format!(
                "{face} face returned {v:?} instead of a typed miss"
            )),
            Err(e) if e.to_string().contains("symbol not found: count") => {}
            Err(e) => failures.push(format!("{face} face: unexpected error {e}")),
        }
    }
    assert!(
        failures.is_empty(),
        "the module must not capture the script's binding: {}",
        failures.join("; ")
    );
}

/// The isolation runs one way only: the SCRIPT keeps its own binding
/// after the masked module ran — ADR-098 决定 3 protects the module from
/// the requiring scope, never the other way round.
#[test]
fn the_script_keeps_its_own_binding() {
    let units = [
        "(defun count (x) 99)",
        "(module m/t (prelude :exclude [count]) (export [f]))\n(defun f () 1)",
        "(count '(a b))",
    ];
    for (face, value) in run_units(&units) {
        assert_eq!(
            value.unwrap_or_else(|e| panic!("{face} face failed: {e}")),
            int(99)
        );
    }
}

/// The `zio/core` surface keeps special forms and mechanism primitives
/// out of the public exports: neither is referable, on any face.
#[test]
fn zio_core_surface_refuses_special_forms_and_mechanism_names() {
    for (name, spelling) in [("special", "if"), ("mechanism", "core--dot")] {
        let source = format!(
            "(module m/t (require [zio/core :refer [{spelling}]]) (export [f]))\n(defun f () 1)"
        );
        let units = [source.as_str()];
        for (face, value) in run_units(&units) {
            let err = expect_err(face, value);
            assert!(
                err.to_string().contains("does not export owned binding"),
                "{name} on the {face} face: typed export miss, got: {err}"
            );
        }
    }
}

/// A nested module header is refused (ADR-098 决定 1: one module per
/// source unit), so an enclosing module's own `count` reaches the masked
/// module ONLY through an explicit `:refer` — the explicit import wins
/// over the mask, exactly like the prelude tier never does.
#[test]
fn an_explicit_refer_reaches_the_masked_module() {
    let units = [
        "(module m/a (export [count]))\n(defun count (x) 5)",
        "(module n/b (prelude :exclude [count]) (require [m/a :refer [count]]) (export [f]))\n(defun f () (count '(a b)))",
        "(require [n/b])\n(n/b/f)",
    ];
    for (face, value) in run_units(&units) {
        assert_eq!(
            value.unwrap_or_else(|e| panic!("{face} face failed: {e}")),
            int(5)
        );
    }
}

/// A plain module (no prelude clause) sharing the session with a masked
/// one compiles and calls in its own env: the mask never leaks past the
/// module env that owns it, so the full prelude stays visible there.
#[test]
fn no_prelude_module_keeps_full_prelude() {
    let units = [
        "(module m/x (prelude :exclude [count]) (export [f]))\n(defun f () 1)",
        "(module m/y (export [g]))\n(defun g () (count '(a b)))",
        "(require [m/y])\n(m/y/g)",
    ];
    for (face, value) in run_units(&units) {
        assert_eq!(
            value.unwrap_or_else(|e| panic!("{face} face failed: {e}")),
            int(2)
        );
    }
}

/// `(prelude :none)` + an explicit `:refer` from the `zio/core` prelude
/// module: the named export lands in the module's own slots and wins
/// over the mask — explicit imports are independent of the mask.
#[test]
fn prelude_none_explicit_refer_from_zio_core() {
    let units = [
        "(module m/t (prelude :none) (require [zio/core :refer [count]]) (export [f]))\n(def f (fn () (count '(a b))))",
        "(require [m/t])\n(call m/t/f)",
    ];
    for (face, value) in run_units(&units) {
        assert_eq!(
            value.unwrap_or_else(|e| panic!("{face} face failed: {e}")),
            int(2)
        );
    }
}

/// Role separation under `:none`: the qualified alias route into the
/// `zio/core` prelude works while the bare spelling stays hidden.
#[test]
fn prelude_none_alias_route_and_bare_miss_roles() {
    let alias = [
        "(module m/t (prelude :none) (require [zio/core :as prelude]) (export [f]))\n(def f (fn () (prelude/count '(a b))))",
        "(require [m/t])\n(call m/t/f)",
    ];
    for (face, value) in run_units(&alias) {
        assert_eq!(
            value.unwrap_or_else(|e| panic!("{face} face failed: {e}")),
            int(2)
        );
    }
    let bare = [
        "(module m/u (prelude :none) (export [g]))\n(def g (fn () (count '(a b))))",
        "(require [m/u])\n(call m/u/g)",
    ];
    for (face, value) in run_units(&bare) {
        let err = expect_err(face, value);
        assert!(
            err.to_string().contains("symbol not found: count"),
            "{face} face: bare spelling must stay hidden, got: {err}"
        );
    }
}

/// A masked module's explicit `zio/core` import rides the image beside
/// the mask: the restored env keeps both the prelude filter and the
/// landed binding's provenance.
#[test]
fn prelude_mask_and_refer_persist_through_image() {
    let units = [
        "(module m/t (prelude :none) (require [zio/core :refer [count]]) (export [mk]))\n(def mk (fn () (fn (x) x)))",
        "(require [m/t])\n(call m/t/mk)",
    ];
    let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("language context");
    let closure = run_units_ast(&ctx, &units).expect("module with mask");
    let image = image::save::save_image(&ctx, &[closure], &ImageLimits::default()).expect("encode");

    let restored = image::restore::restore_image(&ctx, &image, &ImageLimits::default())
        .expect("restore")
        .pop()
        .expect("root value");
    let Value::Function(function) = restored else {
        panic!("expected the restored closure");
    };
    let mut holder = function.env.clone();
    let scope = loop {
        if let Some(scope) = holder.module_scope() {
            break (*scope).clone();
        }
        match holder.parent() {
            Some(parent) => holder = parent,
            None => panic!("the module scope restores with the env chain"),
        }
    };
    assert!(
        scope.prelude_hides("count"),
        "the prelude mask must survive the image lifecycle"
    );
    assert_eq!(
        holder.import_source("count").as_deref(),
        Some("zio.core"),
        "the explicit zio/core import keeps its provenance through the image"
    );
}

/// A script-level macro is the SCRIPT's private binding, not an
/// intervening tier the module may inherit (ADR-098 决定 3): a masked
/// module body must not expand it, on either face — the compile face's
/// live-env fallback and the runtime's engine-root walk must both stop
/// at the module's own visible face (the prelude tier, the explicit
/// requires and the module's own definitions).
#[test]
fn masked_module_does_not_capture_the_script_macro() {
    let units = [
        "(defmacro ten () 10)",
        "(module m/t (prelude :none) (export [f]))\n(def f (fn () (ten)))",
        "(require [m/t])\n(call m/t/f)",
    ];
    // Both faces run before either is asserted, so a failure reports
    // the whole picture instead of the first face that leaked.
    let mut failures = Vec::new();
    for (face, value) in run_units(&units) {
        match value {
            Ok(v) => failures.push(format!(
                "{face} face returned {v:?} instead of a typed miss"
            )),
            Err(e) if e.to_string().contains("symbol not found: ten") => {}
            Err(e) => failures.push(format!("{face} face: unexpected error {e}")),
        }
    }
    assert!(
        failures.is_empty(),
        "the module must not capture the script's macro: {}",
        failures.join("; ")
    );
}

/// The script's own macro keeps expanding after the masked module ran —
/// the isolation protects the module, not the script.
#[test]
fn the_script_keeps_its_own_macro() {
    let units = [
        "(defmacro ten () 10)",
        "(module m/t (prelude :none) (export [f]))\n(def f (fn () 1))",
        "(ten)",
    ];
    for (face, value) in run_units(&units) {
        assert_eq!(
            value.unwrap_or_else(|e| panic!("{face} face failed: {e}")),
            int(10)
        );
    }
}

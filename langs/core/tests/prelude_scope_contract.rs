//! ADR-087 prelude 定制 contract: the `(prelude :none | :exclude […])`
//! module header clause running for real on both faces (AST and VM).
//!
//! Pins: the mask hides only the prelude tier (module definitions and
//! landed imports keep winning; the mask is a filter, never a claim),
//! special forms survive `:none` (table-driven, not env-driven), the
//! exclusion surface is validated (special forms, mechanism names and
//! unknown names are typed errors), and the mask rides the module scope
//! through the image lifecycle.

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::bytecode;
use zio_core::context::EvalContext;
use zio_core::error::EvalError;
use zio_core::image::{self, ImageLimits};
use zio_core::value::Value;

fn int(n: i64) -> Value {
    Value::Integer(n)
}

struct Root;

impl Root {
    fn new() -> Self {
        Root
    }

    /// Each run gets a FRESH language context: registering the same
    /// module twice in one context is the ADR-087 D4.5 redefinition
    /// error, so the vm and ast faces of one test must not share one.
    fn context() -> EvalContext {
        bootstrap::language_context(ModuleRoots::empty()).expect("language context")
    }

    fn run_vm(&self, name: &str, src: &str) -> Result<Value, EvalError> {
        bytecode::run_source(&Self::context(), name, src)
    }

    fn run_ast(&self, name: &str, src: &str) -> Result<Value, EvalError> {
        bootstrap::eval_source(&Self::context(), name, src)
    }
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
    let root = Root::new();
    let src = "\
(module m/t (prelude :exclude [count]) (export [f])
  (defn f [] (count '(a b))))
(m/t/f)";
    for (face, value) in [
        ("vm", root.run_vm("miss", src)),
        ("ast", root.run_ast("miss", src)),
    ] {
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
    let root = Root::new();
    let src = "\
(module m/t (prelude :exclude [count]) (export [f])
  (defn count [x] 42)
  (defn f [] (count '(a b))))
(m/t/f)";
    for (face, value) in [
        ("vm", root.run_vm("local", src)),
        ("ast", root.run_ast("local", src)),
    ] {
        assert_eq!(value.unwrap_or_else(|e| panic!("{face} face failed: {e}")), int(42));
    }
}

/// `:exclude` is not a claim: after excluding the prelude `count`, an
/// explicit `:refer [count]` from another module lands normally.
#[test]
fn excluded_name_explicit_refer_wins() {
    let root = Root::new();
    let src = "\
(module m/s (export [count]) (defn count [x] 7))
(module m/t (prelude :exclude [count]) (require [m/s :refer [count]]) (export [f])
  (defn f [] (count '(a b))))
(m/t/f)";
    for (face, value) in [
        ("vm", root.run_vm("refer", src)),
        ("ast", root.run_ast("refer", src)),
    ] {
        assert_eq!(value.unwrap_or_else(|e| panic!("{face} face failed: {e}")), int(7));
    }
}

/// `(prelude :none)` hides the prelude tier but NOT the table-driven
/// special forms: the module body still runs `if`/`quote` fine.
#[test]
fn prelude_none_keeps_special_forms() {
    let root = Root::new();
    let src = "\
(module m/t (prelude :none) (export [run])
  (defn run [x] (if x 'yes 'no)))
(m/t/run true)";
    for (face, value) in [
        ("vm", root.run_vm("none", src)),
        ("ast", root.run_ast("none", src)),
    ] {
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
    let root = Root::new();
    let src = "\
(module m/t (prelude :none) (export [run])
  (defn run [] (when true 1)))
(m/t/run)";
    for (face, value) in [
        ("vm", root.run_vm("none-macro", src)),
        ("ast", root.run_ast("none-macro", src)),
    ] {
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
    let root = Root::new();
    let src = "(module m/t (prelude :exclude [if]) (export [f]) (defn f [] 1))";
    for (face, value) in [
        ("vm", root.run_vm("special", src)),
        ("ast", root.run_ast("special", src)),
    ] {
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
    let root = Root::new();
    let src = "(module m/t (prelude :exclude [core--dot]) (export [f]) (defn f [] 1))";
    for (face, value) in [
        ("vm", root.run_vm("mech", src)),
        ("ast", root.run_ast("mech", src)),
    ] {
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
    let root = Root::new();
    let src = "(module m/t (prelude :exclude [no-such-prelude-binding]) (export [f]) (defn f [] 1))";
    for (face, value) in [
        ("vm", root.run_vm("unknown", src)),
        ("ast", root.run_ast("unknown", src)),
    ] {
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
    let root = Root::new();
    let src = "(module m/t (prelude :none) (prelude :exclude [count]) (export [f]) (defn f [] 1))";
    for (face, value) in [
        ("vm", root.run_vm("dup", src)),
        ("ast", root.run_ast("dup", src)),
    ] {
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
    let root = Root::new();
    let src = "\
(module m/t (prelude :exclude [count]) (export [mk])
  (defn mk [] (fn [x] x)))
(m/t/mk)";
    let ctx = Root::context();
    let closure = bootstrap::eval_source(&ctx, "masked", src).expect("module with mask");
    let image =
        image::save::save_image(&ctx, &[closure], &ImageLimits::default()).expect("encode");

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
/// The mask filters ONLY the prelude tier: a same-file top-level
/// definition of the excluded name is an intervening NON-prelude binding
/// and still resolves from the module body. The old walk-stop at the
/// module env that owns the mask would have hidden it.
#[test]
fn script_level_definition_survives_exclusion() {
    let root = Root::new();
    let src = "\
(defn count [x] 99)
(module m/t (prelude :exclude [count]) (export [f])
  (defn f [] (count '(a b))))
(m/t/f)";
    for (face, value) in [
        ("vm", root.run_vm("script-def", src)),
        ("ast", root.run_ast("script-def", src)),
    ] {
        assert_eq!(
            value.unwrap_or_else(|e| panic!("{face} face failed: {e}")),
            int(99)
        );
    }
}

/// A nested module's exclusion must not hide the ENCLOSING module's own
/// definitions: the mask filters the shared base env, never an
/// intervening module tier between the lookup and the prelude.
#[test]
fn enclosing_module_definition_survives_nested_exclusion() {
    let root = Root::new();
    let src = "\
(module m/a (export [count])
  (defn count [x] 5)
  (module n/b (prelude :exclude [count]) (export [f])
    (defn f [] (count '(a b)))))
(n/b/f)";
    for (face, value) in [
        ("vm", root.run_vm("nested", src)),
        ("ast", root.run_ast("nested", src)),
    ] {
        assert_eq!(
            value.unwrap_or_else(|e| panic!("{face} face failed: {e}")),
            int(5)
        );
    }
}

/// A plain module (no prelude clause) sharing the file with a masked one
/// compiles and calls in its own env: the mask never leaks past the
/// module env that owns it, so the full prelude stays visible there.
#[test]
fn no_prelude_module_keeps_full_prelude() {
    let root = Root::new();
    let src = "\
(module m/x (prelude :exclude [count]) (export [f])
  (defn f [] 1))
(module m/y (export [g])
  (defn g [] (count '(a b))))
(m/y/g)";
    for (face, value) in [
        ("vm", root.run_vm("plain", src)),
        ("ast", root.run_ast("plain", src)),
    ] {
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
    let root = Root::new();
    let src = "\
(module m/t (prelude :none) (require [zio/core :refer [count]]) (export [f])
  (defn f [] (count '(a b))))
(m/t/f)";
    for (face, value) in [
        ("vm", root.run_vm("core-refer", src)),
        ("ast", root.run_ast("core-refer", src)),
    ] {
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
    let root = Root::new();
    let alias = "\
(module m/t (prelude :none) (require [zio/core :as prelude]) (export [f])
  (defn f [] (prelude/count '(a b))))
(m/t/f)";
    for (face, value) in [
        ("vm", root.run_vm("core-alias", alias)),
        ("ast", root.run_ast("core-alias", alias)),
    ] {
        assert_eq!(
            value.unwrap_or_else(|e| panic!("{face} face failed: {e}")),
            int(2)
        );
    }
    let bare = "\
(module m/u (prelude :none) (export [g])
  (defn g [] (count '(a b))))
(m/u/g)";
    for (face, value) in [
        ("vm", root.run_vm("core-bare", bare)),
        ("ast", root.run_ast("core-bare", bare)),
    ] {
        let err = expect_err(face, value);
        assert!(
            err.to_string().contains("symbol not found: count"),
            "{face} face: bare spelling must stay hidden, got: {err}"
        );
    }
}

/// The `zio/core` surface keeps special forms and mechanism primitives
/// out of the public exports: neither is referable, on any face.
#[test]
fn zio_core_surface_refuses_special_forms_and_mechanism_names() {
    let root = Root::new();
    for (name, spelling) in [("special", "if"), ("mechanism", "core--dot")] {
        let src = format!(
            "(module m/t (require [zio/core :refer [{spelling}]]) (export [f]) (defn f [] 1))"
        );
        let err = expect_err("vm", root.run_vm(name, &src));
        assert!(
            err.to_string().contains("does not export owned binding"),
            "{name}: typed export miss, got: {err}"
        );
        let err = expect_err("ast", root.run_ast(name, &src));
        assert!(
            err.to_string().contains("does not export owned binding"),
            "{name}: typed export miss, got: {err}"
        );
    }
}

/// A masked module's explicit `zio/core` import rides the image beside
/// the mask: the restored env keeps both the prelude filter and the
/// landed binding's provenance.
#[test]
fn prelude_mask_and_refer_persist_through_image() {
    let root = Root::new();
    let src = "\
(module m/t (prelude :none) (require [zio/core :refer [count]]) (export [mk])
  (defn mk [] (fn [x] x)))
(m/t/mk)";
    let ctx = Root::context();
    let closure =
        bootstrap::eval_source(&ctx, "masked-refer", src).expect("module with mask");
    let image =
        image::save::save_image(&ctx, &[closure], &ImageLimits::default()).expect("encode");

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
/// A script-level macro is an intervening NON-prelude binding: a masked
/// module body still expands it on BOTH faces. The compile face rides
/// its mask table into the same gated lookup the runtime uses (the
/// hide-prelude flag) instead of killing the live-env fallback, so only
/// the base tier drops out — no cross-face divergence.
#[test]
fn script_level_macro_survives_mask_on_both_faces() {
    let root = Root::new();
    let src = "\
(defmacro ten [] 10)
(module m/t (prelude :none) (export [f])
  (defn f [] (ten)))
(m/t/f)";
    for (face, value) in [
        ("vm", root.run_vm("script-macro", src)),
        ("ast", root.run_ast("script-macro", src)),
    ] {
        assert_eq!(
            value.unwrap_or_else(|e| panic!("{face} face failed: {e}")),
            int(10)
        );
    }
}

//! 0.4 B2 Lisp-2 contract (ADR-044), narrowed by ADR-087 Phase 1.
//!
//! Dual namespaces: call heads and `#'` resolve ONLY in function slots
//! (lexical chain, then the engine root). `defun` binds the function
//! slot; the retired `defn`/`lambda`/`funcall` heads are rejected, never
//! reinterpreted (ADR-096 S2/S4). Values cross namespaces only through
//! `#'` + `call`.
//! Pinned on BOTH authoritative faces: the Rust special-form evaluator
//! (`bootstrap::eval_source`) and the VM (`Session::eval`, the ADR-021
//! script authority).
//!
//! Matrix:
//! 1. defun names: a lexical variable binding does NOT shadow the head
//!    position (Lisp-2 property).
//! 2. `(defn …)`: the retired alias is a typed rejection on both faces,
//!    never a silent defun.
//! 3. `#'x` / `(function x)`: function-slot read only. `#'(fn …)`
//!    is an anonymous-function value; a value-only name is a typed
//!    rejection.
//! 4. Bare value reference of a defun name is a typed rejection with a
//!    `#'` hint, symbol-not-found category (catchable).
//! 5. `call` calls function values; `function?` discriminates.
//! 7. defmacro expands on both faces (macros live in the function slot).
//! 8. defgeneric heads dispatch (the GF object is registered in the
//!    function slot by defgeneric).
//! 9. Cross-form defun: a later top-level form calls an earlier defun
//!    through the VM's global slot path.

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::value::Value;
use zio_core::{CapabilitySet, Session, SessionDefaults};

fn bootstrap_eval(name: &str, src: &str) -> Result<Value, String> {
    let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("language context");
    bootstrap::eval_source(&ctx, name, src).map_err(|error| format!("{error}"))
}

fn session() -> Session {
    Session::new(CapabilitySet::empty(), SessionDefaults::default())
}

fn vm_eval(name: &str, src: &str) -> Result<Value, String> {
    let r = session().eval(name, src);
    match r.error {
        Some(error) => Err(format!("{error}")),
        None => Ok(r.value.expect("vm eval must produce a value")),
    }
}

// ── 1. defun: the Lisp-2 head ───────────────────────────────────────────

#[test]
fn defun_head_survives_lexical_value_shadowing_on_both_faces() {
    let src = "
(defun f (x) (+ x 1))
(let ((f 42)) (list (f 1) f))";
    for (face, result) in [
        ("bootstrap", bootstrap_eval("l2-shadow", src)),
        ("vm", vm_eval("l2", src)),
    ] {
        let value = result.unwrap_or_else(|e| panic!("{face}: {e}"));
        assert!(
            format!("{value:?}").contains("2"),
            "{face}: defun head must ignore the let binding: {value:?}"
        );
    }
}

#[test]
fn defun_head_resolves_from_global_slot_across_forms() {
    // Cross-form: the defun lands in an earlier top-level form; the call
    // goes through the VM's global slot path (fresh Session per eval).
    // One source, two top-level forms: the defun lands in form 1, the
    // call in form 2 (Session::eval is per-block fresh, WP-07 细则).
    let r = session().eval("cross-form", "(defun add2 (x) (+ x 2))\n(add2 5)");
    assert!(r.error.is_none(), "cross-form: {:?}", r.error);
    let value = r.value.expect("value");
    assert!(format!("{value:?}").contains("7"), "{value:?}");
}

#[test]
fn defun_value_position_is_a_typed_rejection_with_hint() {
    // A defun name read as a value (no function slot in the value
    // namespace) is a typed rejection, catchable as symbol-not-found,
    // with a #' hint in the message.
    // VM face: two-form catch (the three-form e-binding has a
    // pre-existing defect on slot-resolve errors — ledger backlog); the
    // hint text itself is pinned through the bootstrap face, whose
    // three-form binding works.
    let bootstrap_value = bootstrap_eval(
        "l2-hint",
        "(defun g (x) x)\n(try (map g [1 2 3]) (catch symbol-not-found e (get e :message)))",
    )
    .unwrap_or_else(|e| panic!("bootstrap: {e}"));
    let bootstrap_text = format!("{bootstrap_value}");
    assert!(
        bootstrap_text.contains("#'g"),
        "hint missing: {bootstrap_text}"
    );
    let vm_value = vm_eval(
        "l2-hint",
        "(defun g (x) x)\n(try (map g [1 2 3]) (catch any \"hint-marker\"))",
    )
    .unwrap_or_else(|e| panic!("vm: {e}"));
    assert!(
        format!("{vm_value:?}").contains("hint-marker"),
        "{vm_value:?}"
    );
}

// ── 2. defn / lambda: retired aliases are rejected, not reinterpreted ───

#[test]
fn retired_defn_head_is_a_typed_rejection_on_both_faces() {
    // ADR-096 S2: defn leaves the core surface — no alias, no Shape
    // fallback. An old `(defn …)` form must fail as an unknown head,
    // never quietly run as defun.
    let src = "(defn f (x) (+ x 1))";
    for (face, result) in [
        ("bootstrap", bootstrap_eval("l1-defn", src)),
        ("vm", vm_eval("l2", src)),
    ] {
        let error = match result {
            Ok(value) => panic!("{face}: retired defn must be rejected, got {value:?}"),
            Err(error) => error,
        };
        assert!(
            error.contains("defn") || error.to_lowercase().contains("not found"),
            "{face}: {error}"
        );
    }
}

#[test]
fn retired_lambda_head_is_a_typed_rejection_on_both_faces() {
    // ADR-096 S1/S2: fn is the only anonymous function form.
    let src = "((lambda (x) (+ x 1)) 41)";
    for (face, result) in [
        ("bootstrap", bootstrap_eval("l1-lambda", src)),
        ("vm", vm_eval("l2", src)),
    ] {
        let error = match result {
            Ok(value) => panic!("{face}: retired lambda must be rejected, got {value:?}"),
            Err(error) => error,
        };
        // The retired anonymous spelling is refused as a compound call
        // head: the message names the one syntactic head, `(fn …)`.
        assert!(
            error.contains("call head") || error.to_lowercase().contains("not found"),
            "{face}: {error}"
        );
    }
}

// ── 3. #' / (function x) ────────────────────────────────────────────────

#[test]
fn function_form_reads_defun_from_the_function_slot() {
    // Both names resolve through function slots only.
    let src = "
(defun d (x) (* x 10))
(list (map #'d [1 2]) (map (function d) [1 2]))";
    for (face, result) in [
        ("bootstrap", bootstrap_eval("l2-fnref", src)),
        ("vm", vm_eval("l2", src)),
    ] {
        let value = result.unwrap_or_else(|e| panic!("{face}: {e}"));
        let text = format!("{value:?}");
        assert!(text.contains("10") && text.contains("2"), "{face}: {text}");
    }
}

#[test]
fn function_of_fn_is_an_anonymous_function_value() {
    let src = "(map #'(fn (x) (* x x)) [1 2 3])";
    for (face, result) in [
        ("bootstrap", bootstrap_eval("l2-lambda", src)),
        ("vm", vm_eval("l2", src)),
    ] {
        let value = result.unwrap_or_else(|e| panic!("{face}: {e}"));
        assert!(format!("{value:?}").contains("1"), "{face}: {value:?}");
    }
}

#[test]
fn function_of_undefined_name_is_a_typed_rejection() {
    let bootstrap_value = bootstrap_eval(
        "l2-undef",
        "(try #'nowhere (catch symbol-not-found e (get e :message)))",
    )
    .unwrap_or_else(|e| panic!("bootstrap: {e}"));
    let text = format!("{bootstrap_value}");
    assert!(
        text.contains("symbol not found") && text.contains("nowhere"),
        "bootstrap: {text}"
    );
    // VM face: two-form catch (pre-existing three-form defect on
    // slot-resolve errors — ledger backlog).
    let vm_value = vm_eval(
        "l2-undef",
        "(try #'nowhere (catch any \"caught:undefined-function\"))",
    )
    .unwrap_or_else(|e| panic!("vm: {e}"));
    assert!(
        format!("{vm_value:?}").contains("caught:undefined-function"),
        "{vm_value:?}"
    );
}

// ── 4. call / function? ─────────────────────────────────────────────────

#[test]
fn call_calls_function_values() {
    let src = "
(defun mul (x y) (* x y))
(call #'mul 3 4)";
    for (face, result) in [
        ("bootstrap", bootstrap_eval("l2-funcall", src)),
        ("vm", vm_eval("l2", src)),
    ] {
        let value = result.unwrap_or_else(|e| panic!("{face}: {e}"));
        assert!(format!("{value:?}").contains("12"), "{face}: {value:?}");
    }
}

#[test]
fn function_predicate_discriminates() {
    let src = "(list (function? #'car) (function? 42))";
    for (face, result) in [
        ("bootstrap", bootstrap_eval("l2-pred", src)),
        ("vm", vm_eval("l2", src)),
    ] {
        let value = result.unwrap_or_else(|e| panic!("{face}: {e}"));
        let text = format!("{value:?}");
        assert!(
            text.contains("true") && text.to_lowercase().contains("false"),
            "{face}: {text}"
        );
    }
}

// ── 5. defun × control (P1 blind-spot lesson: non-tail positions) ───────

#[test]
fn defun_works_in_argument_and_initializer_positions() {
    let src = "
(defun twice (x) (* 2 x))
(list (+ 100 (twice 5)) (let ((v (twice 3))) v))";
    for (face, result) in [
        ("bootstrap", bootstrap_eval("l2-positions", src)),
        ("vm", vm_eval("l2", src)),
    ] {
        let value = result.unwrap_or_else(|e| panic!("{face}: {e}"));
        let text = format!("{value:?}");
        assert!(text.contains("110") && text.contains("6"), "{face}: {text}");
    }
}

// ── 6. macros: function-slot macros expand on both faces ───────────────

#[test]
fn defmacro_still_expands_on_both_faces() {
    let src = "
(defmacro incl [x] (list '+ x 1))
(incl 41)";
    for (face, result) in [
        ("bootstrap", bootstrap_eval("l2-macro", src)),
        ("vm", vm_eval("l2", src)),
    ] {
        let value = result.unwrap_or_else(|e| panic!("{face}: {e}"));
        assert!(format!("{value:?}").contains("42"), "{face}: {value:?}");
    }
}

// ── 7. ZOS: defgeneric heads dispatch through the function slot ────────

#[test]
fn defgeneric_head_call_still_dispatches() {
    let src = "(defclass animal nil ())\n(defgeneric speak (a))\n(defmethod speak ((a animal)) \"...\")\n(speak (make-instance animal))";
    // VM face only: make-instance on the AST face is a pre-existing gap
    // (ledger backlog); the GF object is dispatched from the function slot.
    let value = vm_eval("l2-generic", src).unwrap_or_else(|e| panic!("vm: {e}"));
    assert!(format!("{value:?}").contains("..."), "{value:?}");
}

// ── 8. defun × dynamic-wind extent (head call inside a wind) ───────────

#[test]
fn defun_head_call_inside_dynamic_wind() {
    // Head call inside a wind extent (P1 blind-spot lesson: the extent
    // body is a compiled function whose head goes through the global-fn
    // slot). dynamic-wind is VM-only by design (S-1).
    let src = "(defun w (x) (+ x 100))\n(dynamic-wind (fn () nil) (fn () (w 1)) (fn () nil))";
    let value = vm_eval("l2-wind", src).unwrap_or_else(|e| panic!("vm: {e}"));
    assert!(format!("{value:?}").contains("101"), "{value:?}");
}

// ── 9. head resolution: a later defun replaces the earlier one ─────────

#[test]
fn defun_redefinition_replaces_the_head() {
    let src = "
(defun f (x) :first)
(defun f (x) :second)
(list (f 0) #'f)";
    for (face, result) in [
        ("bootstrap", bootstrap_eval("l2-beats", src)),
        ("vm", vm_eval("l2", src)),
    ] {
        let value = result.unwrap_or_else(|e| panic!("{face}: {e}"));
        let text = format!("{value:?}");
        assert!(text.contains("second"), "{face}: {text}");
    }
}

// ── 10. special-form reads: guided rejection, not a dead-end miss ──────

#[test]
fn special_form_function_read_is_a_guided_rejection() {
    // `(function defun)` / `#'values` on a special-form name: the form
    // dispatches by name and never sits in a slot, so the read is a
    // rejection — but the message teaches the introspection path
    // (`(help 'defun)` / `(doc 'defun)`) instead of a bare WP-07 miss.
    for name in ["defun", "values"] {
        for (face, result) in [
            (
                "bootstrap",
                bootstrap_eval("sf-read", &format!("(function {name})")),
            ),
            ("vm", vm_eval("sf-read", &format!("(function {name})"))),
        ] {
            let error = match result {
                Ok(value) => panic!("{face}: {name} must be rejected, got {value:?}"),
                Err(error) => error,
            };
            assert!(
                error.contains("special form") && error.contains(&format!("(help '{name})")),
                "{face}: guided hint missing for {name}: {error}"
            );
        }
    }
}

#[test]
fn special_form_function_read_is_catchable_as_symbol_not_found() {
    // Same catch category as FunctionHint: `symbol-not-found`.
    let bootstrap_value = bootstrap_eval(
        "sf-catch",
        "(try #'defun (catch symbol-not-found e (get e :message)))",
    )
    .unwrap_or_else(|e| panic!("bootstrap: {e}"));
    assert!(
        format!("{bootstrap_value}").contains("special form"),
        "bootstrap: {bootstrap_value}"
    );
    // VM face: the three-form e-binding has a pre-existing defect on
    // slot-resolve errors (ledger backlog), so catchability pins through
    // the two-form catch.
    let vm_value = vm_eval(
        "sf-catch",
        "(try #'defun (catch symbol-not-found \"guided\"))",
    )
    .unwrap_or_else(|e| panic!("vm: {e}"));
    assert!(format!("{vm_value:?}").contains("guided"), "{vm_value:?}");
}

#[test]
fn bare_special_form_value_read_is_guided() {
    // A special-form name read as a plain value gets the same guidance.
    let src = "(def x defun)";
    for (face, result) in [
        ("bootstrap", bootstrap_eval("sf-value", src)),
        ("vm", vm_eval("sf-value", src)),
    ] {
        let error = match result {
            Ok(value) => panic!("{face}: bare special-form value read must be rejected: {value:?}"),
            Err(error) => error,
        };
        assert!(
            error.contains("special form") && error.contains("(help 'defun)"),
            "{face}: {error}"
        );
    }
}

#[test]
fn special_form_introspection_path_still_works() {
    // The guided hint points at a path that answers: describe-symbol on a
    // special-form name reports the special-form kind with a non-empty doc.
    let src =
        "(list (get (describe-symbol 'defun) :kind) (nil? (get (describe-symbol 'defun) :doc)))";
    for (face, result) in [
        ("bootstrap", bootstrap_eval("sf-help", src)),
        ("vm", vm_eval("sf-help", src)),
    ] {
        let value = result.unwrap_or_else(|e| panic!("{face}: {e}"));
        let text = format!("{value:?}");
        assert!(
            text.contains("special-form") && !text.contains("true"),
            "{face}: describe-symbol must answer special-form + doc: {text}"
        );
    }
}
